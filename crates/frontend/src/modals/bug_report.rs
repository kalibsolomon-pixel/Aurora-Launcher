//! Report a bug: a short form that files a prefilled issue in Aurora's private bug tracker and keeps a full copy of
//! the report on disk and on the clipboard.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Disableable, WindowExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    notification::{Notification, NotificationType},
    v_flex,
};

use crate::labelled;

/// Aurora's private bug tracker. A build can point elsewhere with `AURORA_BUG_REPORT_URL`.
const DEFAULT_BUG_TRACKER: &str = "https://github.com/kalibsolomon-pixel/Aurora-Launcher-Bugs";
/// Labels a launcher report opens with (the tracker defines them).
const LABELS: &str = "bug,from-launcher,needs-triage";
/// GitHub refuses new-issue URLs much past 8 KB, so the prefilled body stays under this.
const MAX_URL_LEN: usize = 7_500;
/// Log lines kept in the saved report, and the most the prefilled issue tries to carry.
const SAVED_LOG_LINES: usize = 200;
const ISSUE_LOG_LINES: usize = 40;

fn tracker_url() -> &'static str {
    option_env!("AURORA_BUG_REPORT_URL").unwrap_or(DEFAULT_BUG_TRACKER)
}

struct BugReportState {
    launcher_dir: Arc<Path>,
    title: Entity<InputState>,
    what_happened: Entity<TextareaState>,
    steps: Entity<TextareaState>,
    include_diagnostics: bool,
}

impl BugReportState {
    fn new(launcher_dir: Arc<Path>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            launcher_dir,
            title: cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::bug_report_title_placeholder())),
            what_happened: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 8)
                    .placeholder(t::aurora::bug_report_what_placeholder())
            }),
            steps: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 6)
                    .placeholder(t::aurora::bug_report_steps_placeholder())
            }),
            include_diagnostics: true,
        }
    }

    fn render(
        &mut self,
        dialog: gpui_component::dialog::Dialog,
        cx: &mut Context<Self>,
    ) -> gpui_component::dialog::Dialog {
        let ready = !self.what_happened.read(cx).value().trim().is_empty();
        let content = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t::aurora::bug_report_intro()),
            )
            .child(labelled(t::aurora::bug_report_title(), Input::new(&self.title)))
            .child(labelled(t::aurora::bug_report_what(), Textarea::new(&self.what_happened)))
            .child(labelled(t::aurora::bug_report_steps(), Textarea::new(&self.steps)))
            .child(
                Checkbox::new("bug-report-diagnostics")
                    .checked(self.include_diagnostics)
                    .label(t::aurora::bug_report_include_diagnostics())
                    .on_click(cx.listener(|this, value, _, cx| {
                        this.include_diagnostics = *value;
                        cx.notify();
                    })),
            );

        dialog.overlay_closable(false).title(t::system::report_bug()).child(content).footer(
            h_flex()
                .gap_2()
                .w_full()
                .child(
                    Button::new("cancel")
                        .flex_1()
                        .label(t::common::cancel())
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("open-report")
                        .flex_1()
                        .primary()
                        .disabled(!ready)
                        .label(t::aurora::bug_report_submit())
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
        )
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_string();
        let what = self.what_happened.read(cx).value().trim().to_string();
        let steps = self.steps.read(cx).value().trim().to_string();
        if what.is_empty() {
            return;
        }
        let title = if title.is_empty() { first_line(&what, 80) } else { title };

        let environment = if self.include_diagnostics {
            Some(environment())
        } else {
            None
        };
        let log = if self.include_diagnostics {
            log_tail(&self.launcher_dir.join("launcher.log"), SAVED_LOG_LINES)
        } else {
            Vec::new()
        };

        let full = report_body(&what, &steps, environment.as_deref(), &log, None);
        let saved = save_report(&self.launcher_dir, &title, &full);
        cx.write_to_clipboard(ClipboardItem::new_string(format!("# {title}\n\n{full}")));

        let url = issue_url(&title, &what, &steps, environment.as_deref(), &log, saved.as_deref());
        cx.open_url(&url);
        window.close_dialog(cx);

        let message: SharedString = match &saved {
            Some(path) => t::aurora::bug_report_opened_saved(&path.display().to_string()).into(),
            None => t::aurora::bug_report_opened().into(),
        };
        window.push_notification(Notification::from((NotificationType::Success, message)), cx);
    }
}

pub fn open_bug_report(launcher_dir: Arc<Path>, window: &mut Window, cx: &mut App) {
    let state = cx.new(|cx| BugReportState::new(launcher_dir, window, cx));
    window.open_dialog(cx, move |dialog, _window, cx| {
        cx.update_entity(&state, |state, cx| state.render(dialog, cx))
    });
}

/// The new-issue URL, shrinking the log excerpt (then dropping it) until GitHub will accept the URL. The saved copy
/// always keeps everything.
fn issue_url(
    title: &str,
    what: &str,
    steps: &str,
    environment: Option<&str>,
    log: &[String],
    saved: Option<&Path>,
) -> String {
    let note = saved.map(|path| {
        format!(
            "The full report, with a longer log, was saved to `{}` and copied to the clipboard.",
            redact(&path.display().to_string())
        )
    });
    let build = |log: &[String]| {
        let body = report_body(what, steps, environment, log, note.as_deref());
        format!(
            "{}/issues/new?labels={}&title={}&body={}",
            tracker_url(),
            urlencoding::encode(LABELS),
            urlencoding::encode(title),
            urlencoding::encode(&body)
        )
    };
    let mut lines = log.len().min(ISSUE_LOG_LINES);
    loop {
        let url = build(&log[log.len() - lines..]);
        if url.len() <= MAX_URL_LEN || lines == 0 {
            return url;
        }
        lines /= 2;
    }
}

fn report_body(what: &str, steps: &str, environment: Option<&str>, log: &[String], note: Option<&str>) -> String {
    let mut body = String::new();
    _ = writeln!(body, "## What happened\n\n{what}\n");
    if !steps.is_empty() {
        _ = writeln!(body, "## Steps to reproduce\n\n{steps}\n");
    }
    if let Some(environment) = environment {
        _ = writeln!(body, "## Environment\n\n{environment}");
    }
    if !log.is_empty() {
        _ = writeln!(body, "## Launcher log (last {} lines)\n\n```text\n{}\n```\n", log.len(), log.join("\n"));
    }
    if let Some(note) = note {
        _ = writeln!(body, "{note}");
    }
    body
}

fn environment() -> String {
    let mut env = String::new();
    let version = option_env!("PANDORA_RELEASE_VERSION")
        .map_or_else(|| t::aurora::settings_dev_build().to_string(), str::to_string);
    _ = writeln!(env, "- Version: {version}");
    if let Some(revision) = option_env!("GIT_REVISION") {
        _ = writeln!(env, "- Revision: {revision}");
    }
    if let Some(distribution) = option_env!("PANDORA_DISTRIBUTION") {
        _ = writeln!(env, "- Distribution: {distribution}");
    }
    _ = writeln!(env, "- OS: {} ({})", std::env::consts::OS, std::env::consts::ARCH);
    env
}

/// The last `count` lines of the launcher log, with the user's home folder replaced by `~`.
fn log_tail(path: &Path, count: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].iter().map(|line| redact(line)).collect()
}

fn redact(text: &str) -> String {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    let mut text = text.to_string();
    if home.len() > 3 {
        for variant in [home.clone(), home.replace('\\', "/"), home.replace('\\', "\\\\")] {
            text = text.replace(&variant, "~");
        }
    }
    text
}

/// Saves the full report under `bug-reports/` in the launcher folder. Never overwrites an earlier report.
fn save_report(launcher_dir: &Path, title: &str, body: &str) -> Option<PathBuf> {
    let dir = launcher_dir.join("bug-reports");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let path = (0..100)
        .map(|n| {
            dir.join(if n == 0 {
                format!("bug-{stamp}.md")
            } else {
                format!("bug-{stamp}-{n}.md")
            })
        })
        .find(|path| !path.exists())?;
    std::fs::write(&path, format!("# {title}\n\n{body}")).ok()?;
    Some(path)
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max_chars).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `gpui::*` brings gpui's own `test` attribute into scope, so name the standard one.
    #[::core::prelude::v1::test]
    fn issue_url_shrinks_the_log_to_fit() {
        let log: Vec<String> = (0..200).map(|i| format!("[INFO] line {i} {}", "x".repeat(80))).collect();
        let url = issue_url("Crash", "It crashed", "1. Play", Some("- OS: windows\n"), &log, None);
        assert!(url.len() <= MAX_URL_LEN, "url was {} bytes", url.len());
        assert!(url.starts_with(tracker_url()));
        assert!(url.contains("labels=bug%2Cfrom-launcher%2Cneeds-triage"));
        // The newest lines are the ones kept.
        assert!(url.contains("line%20199"));
    }

    #[::core::prelude::v1::test]
    fn report_body_omits_empty_sections() {
        let body = report_body("Broke", "", None, &[], None);
        assert!(body.contains("## What happened"));
        assert!(!body.contains("Steps to reproduce"));
        assert!(!body.contains("Launcher log"));
    }
}
