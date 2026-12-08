use std::{path::Path, sync::Arc};

use bridge::{handle::BackendHandle, import::{ImportFromOtherLauncherJob, OtherLauncher}, message::MessageToBackend, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, button::{Button, ButtonVariants}, checkbox::Checkbox, h_flex, scroll::ScrollableElement, spinner::Spinner, v_flex
};
use rustc_hash::FxHashSet;
use crate::aurora_ui::{bevel::{self, Bevel}, components, tokens::{BEVEL_SM, ICON_ROW, SPACE_1, SPACE_2, SPACE_3, SPACE_4}};
use crate::{component::path_label::PathLabel, entity::{DataEntities, instance::InstanceEntries}, icon::PandoraIcon, pages::page::Page};

pub struct ImportPage {
    backend_handle: BackendHandle,
    instances: Entity<InstanceEntries>,
    import_from: Option<OtherLauncher>,
    import_from_path: Option<PathLabel>,
    import_job: Option<ImportFromOtherLauncherJob>,
    disabled_due_to_name_conflict: FxHashSet<Arc<Path>>,
    disabled_manually: FxHashSet<Arc<Path>>,
    import_accounts: bool,
    import_instances: bool,
    _get_import_job_task: Task<()>,
    _open_file_task: Task<()>,
}

impl ImportPage {
    pub fn new(data: &DataEntities, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            backend_handle: data.backend_handle.clone(),
            instances: data.instances.clone(),
            import_from: None,
            import_from_path: None,
            import_job: None,
            disabled_due_to_name_conflict: FxHashSet::default(),
            disabled_manually: FxHashSet::default(),
            import_accounts: true,
            import_instances: true,
            _get_import_job_task: Task::ready(()),
            _open_file_task: Task::ready(()),
        }
    }

    /// Selects `launcher` and detects its data at `path`, as clicking its button does.
    pub fn open_import_job(&mut self, launcher: OtherLauncher, path: Arc<Path>, cx: &mut Context<Self>) {
        self.import_from = Some(launcher);
        self.import_from_path = Some(PathLabel::new(path.clone(), true));
        self.import_job = None;
        self.get_import_job(launcher, path, cx);
    }

    pub fn get_import_job(&mut self, launcher: OtherLauncher, path: Arc<Path>, cx: &mut Context<Self>) {
        let (send, recv) = tokio::sync::oneshot::channel();
        self._get_import_job_task = cx.spawn(async move |page, cx| {
            let result: Option<ImportFromOtherLauncherJob> = recv.await.unwrap_or_default();
            let _ = page.update(cx, move |page, cx| {
                page.import_job = result;
                page.disabled_due_to_name_conflict.clear();
                page.disabled_manually.clear();

                if let Some(import_job) = &page.import_job {
                    let instances = page.instances.read(cx);
                    let mut instance_file_names = FxHashSet::default();
                    for entry in instances.entries.values() {
                        let entry = entry.read(cx);
                        if let Some(file_name) = entry.root_path.file_name() {
                            instance_file_names.insert(file_name.to_os_string());
                        }
                    }

                    for path in &import_job.paths {
                        // Aurora Launcher 2.x folders are opaque ids, so its instances are matched by display name.
                        let file_name = match import_job.display_names.get(path) {
                            Some(name) => std::ffi::OsString::from(&**name),
                            None => {
                                let Some(file_name) = path.file_name() else {
                                    continue;
                                };
                                file_name.to_os_string()
                            },
                        };
                        if instance_file_names.contains(&file_name) {
                            page.disabled_due_to_name_conflict.insert(path.clone());
                        }
                    }
                }

                cx.notify();
            });
        });

        self.backend_handle.send(MessageToBackend::GetImportFromOtherLauncherJob {
            channel: send,
            launcher,
            path,
        });
    }
}

/// Where instances can come from, most likely first.
const SOURCES: [OtherLauncher; 6] = [
    OtherLauncher::Aurora2,
    OtherLauncher::Prism,
    OtherLauncher::Modrinth,
    OtherLauncher::CurseForge,
    OtherLauncher::MultiMC,
    OtherLauncher::ATLauncher,
];

/// Stands in for a Material Symbol: Aurora's own sources show the Aurora mark.
const AURORA_MARK: &str = "aurora";

/// A source's Material Symbol, its name and what importing from it brings in.
fn source_details(launcher: OtherLauncher) -> (&'static str, &'static str, SharedString) {
    match launcher {
        OtherLauncher::Aurora2 => (AURORA_MARK, "Aurora Launcher 2.x", t::aurora::import_detail_aurora2().into()),
        OtherLauncher::Prism => ("diamond", "Prism Launcher", t::aurora::import_detail_prism().into()),
        OtherLauncher::Modrinth => ("package_2", "Modrinth App", t::aurora::import_detail_app().into()),
        OtherLauncher::CurseForge => ("local_fire_department", "CurseForge App", t::aurora::import_detail_app().into()),
        OtherLauncher::MultiMC => ("stacks", "MultiMC", t::aurora::import_detail_multimc().into()),
        OtherLauncher::ATLauncher => ("rocket_launch", "ATLauncher", t::aurora::import_detail_app().into()),
    }
}

/// One import source: a sunken tile, raised with its symbol in the theme color when chosen.
fn source_tile(
    id: impl Into<ElementId>,
    symbol: &'static str,
    title: SharedString,
    detail: SharedString,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let (muted, hover) = (theme.muted_foreground, theme.secondary);
    let satin = || bevel::overlay_glazed(Bevel::Raised, BEVEL_SM, bevel::Glaze::Satin, theme.secondary_hover);
    let face = if selected {
        components::raised_face(cx).child(satin())
    } else {
        components::raised_face(cx).child(satin()).hover(move |style| style.bg(hover))
    };
    face.id(id)
        .relative()
        .flex()
        .items_center()
        .gap(SPACE_3)
        .p(SPACE_3)
        .cursor_pointer()
        .child(
            components::well(cx)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(ICON_ROW)
                .p(SPACE_1)
                .map(|this| {
                    if symbol == AURORA_MARK {
                        this.child(
                            gpui::img(ImageSource::Resource(Resource::Embedded("images/aurora-mark.png".into())))
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                    } else {
                        this.child(symbols::icon(Some(symbol), if selected { theme.primary } else { theme.foreground }))
                    }
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().truncate().text_sm().text_color(muted).child(detail)),
        )
        .child(div().flex_none().text_color(muted).child(PandoraIcon::ChevronRight))
}

impl ImportPage {
    /// Asks for a modpack file and creates an instance from it.
    fn pick_modpack_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t::import::from::modrinth::select().into()),
        });
        let page_entity = cx.entity();
        self._open_file_task = window.spawn(cx, async move |cx| {
            let Ok(Ok(Some(result))) = receiver.await else {
                return;
            };
            let Some(path) = result.first() else {
                return;
            };
            _ = page_entity.update_in(cx, |page, window, cx| {
                let modal_action = ModalAction::default();

                page.backend_handle.send(MessageToBackend::CreateInstanceFromFile {
                    file: path.clone(),
                    modal_action: modal_action.clone(),
                });

                crate::modals::generic::show_notification(window, cx, t::instance::content::install::error().into(), modal_action);
            });
        });
    }
}

impl Page for ImportPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for ImportPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.import_from;
        let mut sources: Vec<AnyElement> = SOURCES
            .iter()
            .map(|&launcher| {
                let (symbol, title, detail) = source_details(launcher);
                source_tile(
                    SharedString::from(format!("import-{}", launcher.name())),
                    symbol,
                    title.into(),
                    detail,
                    selected.is_some_and(|selected| selected.name() == launcher.name()),
                    cx,
                )
                .on_click(cx.listener(move |page, _, _, cx| {
                    page.import_from = Some(launcher);

                    let Some(base_dirs) = directories::BaseDirs::new() else {
                        page.import_from_path = None;
                        page.import_job = None;
                        page._get_import_job_task = Task::ready(());
                        return;
                    };

                    page.open_import_job(launcher, launcher.default_path(&base_dirs), cx);
                }))
                .into_any_element()
            })
            .collect();
        sources.push(
            source_tile(
                "import-modpack",
                "folder_zip",
                t::aurora::import_modpack().into(),
                t::aurora::import_modpack_detail().into(),
                false,
                cx,
            )
            .col_span(2)
            .on_click(cx.listener(|page, _, window, cx| page.pick_modpack_file(window, cx)))
            .into_any_element(),
        );

        let muted = cx.theme().muted_foreground;
        let sources_card = components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .child(
                v_flex()
                    .gap(SPACE_1)
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t::aurora::import_heading()))
                    .child(div().text_sm().text_color(muted).child(t::aurora::import_help())),
            )
            .child(div().grid().grid_cols(2).gap(SPACE_2).children(sources));

        let mut content = v_flex().w_full().p(SPACE_4).gap(SPACE_4).child(sources_card);

        if let Some(import_from) = self.import_from {
            let label = t::import::from::label(import_from.name());

            let mut import_box = components::card(cx)
                .flex()
                .flex_col()
                .w_full()
                .gap(SPACE_2);

            let pick_folder = cx.listener(move |_, _: &ClickEvent, _, cx| {
                let receiver = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(t::import::pick_folder().into()),
                });
                cx.spawn(async move |page, cx| {
                    let Ok(Ok(Some(mut paths))) = receiver.await else {
                        return;
                    };
                    if paths.is_empty() {
                        return;
                    }
                    let path: Arc<Path> = paths.remove(0).into();
                    _ = page.update(cx, |page, cx| {
                        page.import_from_path = Some(PathLabel::new(path.clone(), true));
                        page.import_job = None;
                        page.get_import_job(import_from, path, cx);
                    });
                }).detach();
            });

            if let Some(path) = &self.import_from_path {
                import_box = import_box
                    .child(path.button("select-folder").on_click(pick_folder));
            } else {
                import_box = import_box
                    .child(Button::new("select-folder").primary().label(t::import::select_folder::label()).on_click(pick_folder));
            }

            if let Some(import_job) = &self.import_job {
                import_box = import_box.child(h_flex()
                    .gap_2()
                    .text_color(cx.theme().button_success_foreground)
                    .child(PandoraIcon::Check)
                    .child(t::import::detected_files())
                );
                if import_job.import_accounts {
                    import_box = import_box.child(Checkbox::new("accounts").label(t::import::import_accounts())
                        .checked(self.import_accounts)
                        .on_click(cx.listener(|page, checked, _, _| {
                            page.import_accounts = *checked;
                        }))
                    );
                }
                import_box = import_box.child(Checkbox::new("instances").label(t::import::import_instances())
                    .checked(self.import_instances)
                    .on_click(cx.listener(|page, checked, _, _| {
                    page.import_instances = *checked;
                })));
                if self.import_instances {
                    import_box = import_box.child(components::well(cx)
                        .w_full()
                        .p(SPACE_2)
                        .max_h_64()
                        .child(v_flex().overflow_y_scrollbar().gap_2().children(
                            import_job.paths.iter().enumerate().map(|(index, path)| {
                                let label: SharedString = match import_job.display_names.get(path) {
                                    Some(name) => name.to_string().into(),
                                    None => path.to_string_lossy().to_string().into(),
                                };
                                if self.disabled_due_to_name_conflict.contains(&*path) {
                                    h_flex()
                                        .gap_4()
                                        .child(Checkbox::new(index).checked(false).disabled(true).label(label.clone()))
                                        .child(h_flex()
                                            .gap_2()
                                            .line_height(rems(1.0))
                                            .text_color(cx.theme().button_warning_foreground)
                                            .child(PandoraIcon::TriangleAlert)
                                            .child(t::import::already_exists())
                                        ).into_any_element()
                                } else {
                                    Checkbox::new(index)
                                        .checked(!self.disabled_manually.contains(&*path))
                                        .label(label.clone())
                                        .on_click({
                                            let path = path.clone();
                                            cx.listener(move |page, value, _, _| {
                                                if *value {
                                                    page.disabled_manually.remove(&*path);
                                                } else {
                                                    page.disabled_manually.insert(path.clone());
                                                }
                                            })
                                        })
                                        .into_any_element()
                                }
                            })
                        )))
                }
                let import_accounts = import_job.import_accounts && self.import_accounts;
                let can_import = import_accounts ||
                	(self.import_instances && self.disabled_due_to_name_conflict.len() + self.disabled_manually.len() != import_job.paths.len());
                import_box = import_box.child(Button::new("doimport")
                    .tooltip(match can_import {
                        true => t::import::enabled(import_from.name()),
                        false => t::import::disabled(import_from.name()),
                    })
                    .disabled(!can_import)
                    .primary()
                    .label(label.clone())
                    .on_click(cx.listener(move |page, _, window, cx| {
                        let Some(import_job) = &page.import_job else {
                            return;
                        };

                        let modal_action = ModalAction::default();

                        page.backend_handle.send(MessageToBackend::ImportFromOtherLauncher {
                            launcher: import_from,
                            import_job: ImportFromOtherLauncherJob {
                                import_accounts,
                                root: import_job.root.clone(),
                                paths: import_job.paths.iter().cloned().filter(|path| {
                                    !page.disabled_due_to_name_conflict.contains(&*path)
                                        && !page.disabled_manually.contains(&*path)
                                }).collect(),
                                display_names: import_job.display_names.clone(),
                            },
                            modal_action: modal_action.clone()
                        });

                        // Back to the launcher choice, so the same job can't be imported twice by another click.
                        page.import_from = None;
                        page.import_job = None;
                        page.import_from_path = None;

                        let title = SharedString::new(label.clone());
                        crate::modals::generic::show_modal(window, cx, title, t::import::error_importing().into(), modal_action);
                    }))
                );
            } else if self._get_import_job_task.is_ready() {
                import_box = import_box.child(h_flex()
                    .gap_2()
                    .text_color(cx.theme().button_danger_foreground)
                    .child(PandoraIcon::TriangleAlert)
                    .child(t::import::no_detected_files())
                );
            } else {
                import_box = import_box.child(h_flex()
                    .gap_2()
                    .child(Spinner::new())
                    .child(t::import::loading_launcher_data())
                );
            }

            content = content.child(import_box);
        }

        content
    }
}
