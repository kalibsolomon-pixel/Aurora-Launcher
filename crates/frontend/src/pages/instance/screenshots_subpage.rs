use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    notification::{Notification, NotificationType},
    scroll::ScrollableElement,
    spinner::Spinner,
    v_flex,
};

use crate::{
    aurora_ui::{
        bevel::{self, Bevel},
        components,
        tokens::{BEVEL_SM, SPACE_1, SPACE_2, SPACE_3, SPACE_4},
    },
    component::responsive_grid::ResponsiveGrid,
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
};

const MAX_SCREENSHOTS: usize = 200;

#[derive(Clone)]
struct ScreenshotEntry {
    path: PathBuf,
    file_name: SharedString,
    modified_ms: i64,
    size_bytes: u64,
}

pub struct InstanceScreenshotsSubpage {
    screenshots_dir: Arc<Path>,
    entries: Option<Vec<ScreenshotEntry>>,
    _load_task: Task<()>,
}

impl InstanceScreenshotsSubpage {
    pub fn new(instance: &Entity<InstanceEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let screenshots_dir: Arc<Path> = instance.read(cx).dot_minecraft_folder.join("screenshots").into();
        let mut this = Self {
            screenshots_dir,
            entries: None,
            _load_task: Task::ready(()),
        };
        this.refresh(window, cx);
        this
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.entries = None;
        let dir = self.screenshots_dir.clone();
        let bg = cx.background_executor().spawn(async move { scan_screenshots(&dir) });
        self._load_task = cx.spawn_in(window, async move |this, cx| {
            let list = bg.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.entries = Some(list);
                cx.notify();
            });
        });
    }

    fn open_preview(&self, entry: ScreenshotEntry, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.entity().downgrade();
        let screenshots_dir = self.screenshots_dir.clone();
        let confirm_delete = cx.new(|_| false);

        window.open_dialog(cx, move |dialog, _, cx| {
            let confirming = *confirm_delete.read(cx);
            let muted = cx.theme().muted_foreground;
            let path = entry.path.clone();
            let file_name = entry.file_name.clone();
            let subtitle = format!("{} \u{b7} {}", format_timestamp(entry.modified_ms), format_size(entry.size_bytes));
            let open_path = path.clone();
            let copy_path = path.clone();
            let folder_path = screenshots_dir.clone();
            let delete_path = path.clone();
            let confirm_entity_toggle = confirm_delete.clone();
            let confirm_entity_cancel = confirm_delete.clone();
            let entity_after_delete = entity.clone();

            let mut footer = h_flex()
                .w_full()
                .gap(SPACE_2)
                .items_center()
                .child(
                    Button::new("screenshot_open")
                        .small()
                        .icon(PandoraIcon::ExternalLink)
                        .label(t::aurora::screenshots_open_file())
                        .on_click(move |_, _, _| {
                            let _ = open::that_detached(&open_path);
                        }),
                )
                .child(
                    Button::new("screenshot_copy")
                        .small()
                        .icon(PandoraIcon::Copy)
                        .label(t::aurora::screenshots_copy_path())
                        .on_click(move |_, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.to_string_lossy().into_owned()));
                            let note: Notification =
                                (NotificationType::Info, SharedString::from(t::aurora::screenshots_copied_path()))
                                    .into();
                            window.push_notification(note.autohide(true), cx);
                        }),
                )
                .child(
                    Button::new("screenshot_folder")
                        .small()
                        .icon(PandoraIcon::FolderOpen)
                        .label(t::aurora::screenshots_open_folder())
                        .on_click(move |_, window, cx| {
                            crate::open_folder(&folder_path, window, cx);
                        }),
                )
                .child(div().flex_1());

            if confirming {
                footer = footer
                    .child(Button::new("screenshot_cancel_delete").small().label(t::common::cancel()).on_click(
                        move |_, _, cx| {
                            confirm_entity_cancel.update(cx, |v, cx| {
                                *v = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        Button::new("screenshot_confirm_delete")
                            .danger()
                            .small()
                            .label(t::aurora::world_backups_delete())
                            .on_click(move |_, window, cx| {
                                if let Err(err) = fs::remove_file(&delete_path) {
                                    let note: Notification = (
                                        NotificationType::Warning,
                                        SharedString::from(format!("Could not delete screenshot: {err}")),
                                    )
                                        .into();
                                    window.push_notification(note.autohide(true), cx);
                                } else {
                                    let _ = entity_after_delete.update(cx, |page, cx| page.refresh(window, cx));
                                }
                                window.close_dialog(cx);
                            }),
                    );
            } else {
                footer = footer.child(
                    Button::new("screenshot_delete")
                        .ghost()
                        .danger()
                        .small()
                        .icon(PandoraIcon::Trash2)
                        .on_click(move |_, _, cx| {
                            confirm_entity_toggle.update(cx, |v, cx| {
                                *v = true;
                                cx.notify();
                            });
                        }),
                );
            }

            let mut body = v_flex().gap(SPACE_2).child(div().text_xs().text_color(muted).child(subtitle)).child(
                components::well(cx)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(SPACE_2)
                    .child(gpui::img(path).max_w_full().max_h(px(480.0)).object_fit(ObjectFit::Contain)),
            );
            if confirming {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(t::aurora::screenshots_delete_confirm(&file_name)),
                );
            }

            dialog.overlay_closable(true).w(px(760.0)).title(file_name).child(body).footer(footer)
        });
    }
}

impl Render for InstanceScreenshotsSubpage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let screenshots_dir = self.screenshots_dir.clone();

        let header = h_flex()
            .gap(SPACE_2)
            .items_center()
            .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(t::aurora::screenshots()))
            .child(
                Button::new("screenshots_refresh")
                    .compact()
                    .small()
                    .icon(PandoraIcon::RefreshCcw)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("screenshots_open_folder")
                    .compact()
                    .small()
                    .icon(PandoraIcon::FolderOpen)
                    .label(t::aurora::screenshots_open_folder())
                    .on_click(move |_, window, cx| crate::open_folder(&screenshots_dir, window, cx)),
            );

        let body: AnyElement = match &self.entries {
            None => h_flex()
                .size_full()
                .justify_center()
                .items_center()
                .p(SPACE_4)
                .child(Spinner::new().color(muted))
                .into_any_element(),
            Some(list) if list.is_empty() => components::well(cx)
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .p(SPACE_4)
                .text_sm()
                .text_color(muted)
                .child(t::aurora::screenshots_empty())
                .into_any_element(),
            Some(list) => {
                let cards = list.iter().enumerate().map(|(idx, entry)| {
                    let entry_for_click = entry.clone();
                    let subtitle =
                        format!("{} \u{b7} {}", format_timestamp(entry.modified_ms), format_size(entry.size_bytes));
                    div()
                        .id(("screenshot-tile", idx))
                        .relative()
                        .flex()
                        .flex_col()
                        .w(px(220.0))
                        .bg(cx.theme().sidebar)
                        .p(SPACE_2)
                        .gap(SPACE_1)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.92))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_preview(entry_for_click.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .w_full()
                                .h(px(124.0))
                                .overflow_hidden()
                                .bg(cx.theme().background)
                                .child(gpui::img(entry.path.clone()).size_full().object_fit(ObjectFit::Cover)),
                        )
                        .child(
                            div().text_xs().font_weight(FontWeight::MEDIUM).truncate().child(entry.file_name.clone()),
                        )
                        .child(div().text_xs().text_color(muted).truncate().child(subtitle))
                        .child(bevel::overlay(Bevel::Raised, BEVEL_SM))
                });
                let cell = Size::new(AvailableSpace::MinContent, AvailableSpace::MinContent);
                div()
                    .id("screenshots-scroll")
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(ResponsiveGrid::new(cell).size_full().gap(SPACE_3).children(cards))
                    .into_any_element()
            },
        };

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn scan_screenshots(dir: &Path) -> Vec<ScreenshotEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "webp")) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(|n| SharedString::from(n.to_owned()))
        else {
            continue;
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        items.push(ScreenshotEntry {
            path,
            file_name,
            modified_ms,
            size_bytes: meta.len(),
        });
    }
    items.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms).then_with(|| b.file_name.cmp(&a.file_name)));
    items.truncate(MAX_SCREENSHOTS);
    items
}

fn format_timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_owned())
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
