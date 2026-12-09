use std::{path::Path, sync::Arc};

use bridge::{
    handle::BackendHandle,
    instance::InstanceID,
    message::{CrashDiagnosisAction, CrashDiagnosisSummary, LogFiles, MessageToBackend},
};
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants}, h_flex, select::{Select, SelectEvent, SelectState}, spinner::Spinner, v_flex, ActiveTheme as _, Disableable, Sizable
};

use crate::{
    aurora_ui::{
        components,
        tokens::{SPACE_1, SPACE_2, SPACE_3},
    },
    component::{
        named_dropdown::{DropdownName, NamedDropdown, NamedDropdownItem},
        readonly_text_field::{ReadonlyTextField, ReadonlyTextFieldWithControls},
    },
    entity::{DataEntities, instance::InstanceEntry},
    icon::PandoraIcon,
    root,
};

pub struct InstanceLogsSubpage {
    instance: InstanceID,
    logs_dir: Arc<Path>,
    crash_reports_dir: Arc<Path>,
    data: DataEntities,
    backend_handle: BackendHandle,
    log_content: Option<Entity<ReadonlyTextFieldWithControls>>,
    no_available_logs: bool,
    available_logs: Option<Entity<SelectState<NamedDropdown<Arc<Path>>>>>,
    clean_old_logs_text: Option<SharedString>,
    last_selected_path: Option<Arc<Path>>,
    diagnosis: Option<CrashDiagnosisSummary>,
    diagnosis_explicit: bool,
    diagnosis_dismissed: bool,
    _diagnose_task: Task<()>,
    _read_log_task: Option<Task<()>>,
    _get_log_files_task: Task<()>,
    _dropdown_change_subscrption: Option<Subscription>,
}

impl InstanceLogsSubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        backend_handle: BackendHandle,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let instance = instance.read(cx);
        let instance_id = instance.id;
        let logs_dir: Arc<Path> = instance.dot_minecraft_folder.join("logs").into();
        let crash_reports_dir: Arc<Path> = instance.dot_minecraft_folder.join("crash-reports").into();

        let mut this = Self {
            instance: instance_id,
            logs_dir,
            crash_reports_dir,
            data: data.clone(),
            backend_handle,
            log_content: None,
            no_available_logs: false,
            available_logs: None,
            clean_old_logs_text: None,
            last_selected_path: None,
            diagnosis: None,
            diagnosis_explicit: false,
            diagnosis_dismissed: false,
            _diagnose_task: Task::ready(()),
            _read_log_task: None,
            _get_log_files_task: Task::ready(()),
            _dropdown_change_subscrption: None,
        };

        this.get_log_files(window, cx);

        this
    }

    fn diagnose_log(&mut self, log_path: Option<Arc<Path>>, explicit: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.diagnosis_explicit = explicit;
        self.diagnosis_dismissed = false;
        self.diagnosis = None;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DiagnoseInstanceCrash {
            id: self.instance,
            log_path,
            channel: tx,
        });
        self._diagnose_task = cx.spawn_in(window, async move |page, cx| {
            let diagnosis = rx.await;
            let _ = page.update_in(cx, |page, window, cx| {
                match diagnosis {
                    Ok(Some(diagnosis)) => page.diagnosis = Some(diagnosis),
                    Ok(None) if explicit => {
                        crate::readiness::push_action_error(t::instance::logs::none(), window, cx);
                    },
                    Ok(None) => {},
                    Err(_) if explicit => {
                        crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx);
                    },
                    Err(_) => {},
                }
                cx.notify();
            });
        });
    }
}

impl InstanceLogsSubpage {
    pub fn get_log_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.no_available_logs = false;
        self.log_content = None;
        self.available_logs = None;
        self.clean_old_logs_text = None;
        self.last_selected_path = None;
        self._read_log_task = None;
        self._dropdown_change_subscrption = None;

        let (send, recv) = tokio::sync::oneshot::channel();
        self._get_log_files_task = cx.spawn_in(window, async move |page, cx| {
            let result: LogFiles = recv.await.unwrap_or_else(|_| LogFiles { paths: Vec::new(), total_gzipped_size: 0 });
            let _ = page.update_in(cx, move |page, window, cx| {
                if result.paths.is_empty() {
                    page.no_available_logs = true;
                } else {
                    let items = result.paths.into_iter().filter_map(|path| {
                        let raw_name = path.file_name()?.to_string_lossy();
                        let is_crash = path
                            .parent()
                            .and_then(|p| p.file_name())
                            .is_some_and(|n| n == "crash-reports");
                        let label: Arc<str> = if is_crash {
                            Arc::from(format!("[Crash] {raw_name}"))
                        } else {
                            Arc::from(raw_name)
                        };
                        Some(NamedDropdownItem {
                            name: DropdownName::new(label),
                            item: path,
                        })
                    }).collect();

                    let dropdown = NamedDropdown::create(items, window, cx);

                    let _dropdown_change_subscrption = cx.subscribe_in(&dropdown, window, move |page, entity, _: &SelectEvent<NamedDropdown<Arc<Path>>>, window, cx| {
                        let selected = entity.read(cx).selected_value().cloned();

                        if selected == page.last_selected_path {
                            return;
                        }
                        page.last_selected_path = selected.clone();

                        if let Some(selected) = selected {
                            let (send, mut recv) = tokio::sync::mpsc::channel::<Arc<str>>(256);

                            let text_field = cx.new(move |_| ReadonlyTextField::default());

                            let text_field2 = text_field.clone();
                            page._read_log_task = Some(cx.spawn(async move |_, cx| {
                                while let Some(message) = recv.recv().await {
                                    let _ = cx.update_entity(&text_field2, |text_field, _| {
                                        text_field.add(message);
                                    });
                                }
                                let _ = cx.update_entity(&text_field2, |text_field, _| {
                                    text_field.shrink_to_fit();
                                });
                            }));

                            page.backend_handle.send(MessageToBackend::ReadLog {
                                path: selected.clone(),
                                send,
                            });
                            page.diagnose_log(Some(selected.clone()), false, window, cx);

                            let backend_handle = page.backend_handle.clone();
                            page.log_content = Some(cx.new(move |cx| {
                                ReadonlyTextFieldWithControls::new(text_field, Box::new(move |div| {
                                    let backend_handle = backend_handle.clone();
                                    let selected = selected.clone();
                                    div.child(Button::new("upload").label(t::instance::logs::upload::label()).on_click(move |_, window, cx| {
                                        root::upload_log_file(selected.clone(), &backend_handle, window, cx);
                                    }))
                                }), window, cx)
                            }));
                        } else {
                            page._read_log_task = None;
                            page.log_content = None;
                        }

                        cx.notify();
                    });

                    page._dropdown_change_subscrption = Some(_dropdown_change_subscrption);
                    page.available_logs = Some(dropdown);

                    if result.total_gzipped_size > 0 {
                        let bytes = result.total_gzipped_size;
                        let string = if bytes < 1000*10 {
                            t::instance::logs::cleanup::bytes(bytes)
                        } else if bytes < 1000*1000*10 {
                            t::instance::logs::cleanup::kb(bytes/1000)
                        } else if bytes < 1000*1000*1000*10 {
                            t::instance::logs::cleanup::mb(bytes/1000/1000)
                        } else {
                            t::instance::logs::cleanup::gb(bytes/1000/1000/1000)
                        };
                        page.clean_old_logs_text = Some(string.into());
                    }
                }
                cx.notify();
            });
        });

        self.backend_handle.send(MessageToBackend::GetLogFiles {
            instance: self.instance,
            channel: send,
        });
        self.diagnose_log(None, false, window, cx);
    }

    fn render_diagnosis_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.diagnosis_dismissed {
            return None;
        }
        let diagnosis = self.diagnosis.as_ref()?;
        if !diagnosis.is_known_cause && !self.diagnosis_explicit {
            return None;
        }

        let theme = cx.theme();
        let accent_color = if diagnosis.is_known_cause {
            theme.warning
        } else {
            theme.muted_foreground
        };
        let muted = theme.muted_foreground;

        let mut body = v_flex()
            .flex_1()
            .gap(SPACE_1)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(diagnosis.title.to_string()))
                    .child(div().text_xs().text_color(muted).child(t::aurora::crash_diagnosis_heading())),
            )
            .child(div().text_sm().child(diagnosis.message.to_string()));

        if !diagnosis.implicated_mod_ids.is_empty() {
            let mut chips = h_flex()
                .flex_wrap()
                .gap(SPACE_1)
                .items_center()
                .child(div().text_xs().text_color(muted).child(t::aurora::crash_implicated_mods()));
            for mod_id in &diagnosis.implicated_mod_ids {
                chips = chips.child(components::chip(mod_id.to_string(), false, cx));
            }
            body = body.child(chips);
        }

        let mut actions = h_flex().gap(SPACE_2).items_center().flex_none();
        if let Some(action) = diagnosis.suggested_action {
            let id = self.instance;
            let data = self.data.clone();
            actions = actions.child(
                Button::new("crash_diagnosis_action")
                    .primary()
                    .compact()
                    .small()
                    .label(crate::readiness::crash_action_label(action))
                    .disabled(matches!(action, CrashDiagnosisAction::StartModBisect) && !root::instance_is_stopped(id, cx))
                    .on_click(move |_, window, cx| {
                        crate::readiness::execute_crash_action(id, action, &data, window, cx);
                    }),
            );
        }
        if let Some(crash_report_path) = diagnosis.crash_report_path.clone() {
            actions = actions.child(
                Button::new("crash_open_report")
                    .compact()
                    .small()
                    .label(t::aurora::crash_open_report())
                    .on_click(move |_, window, cx| {
                        if let Err(error) = open::that_detached(crash_report_path.as_ref()) {
                            crate::readiness::push_action_error(format!("Could not open the crash report. {error}"), window, cx);
                        }
                    }),
            );
        }
        actions = actions.child(
            Button::new("dismiss_crash_diagnosis")
                .ghost()
                .small()
                .icon(PandoraIcon::Close)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.diagnosis_dismissed = true;
                    cx.notify();
                })),
        );

        Some(
            h_flex()
                .w_full()
                .mb(SPACE_2)
                .px(SPACE_3)
                .py(SPACE_2)
                .gap(SPACE_3)
                .items_center()
                .border_1()
                .border_color(accent_color.opacity(0.6))
                .bg(accent_color.opacity(0.10))
                .child(body)
                .child(actions)
                .into_any_element(),
        )
    }
}

impl Render for InstanceLogsSubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let mut header = h_flex()
            .flex_wrap()
            .gap(SPACE_2)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t::instance::logs::title()))
            // Actions sit on the right, as on the other tabs.
            .child(div().flex_1());

        let mut content = components::well(cx).size_full().overflow_hidden();

        if self.no_available_logs {
            // An empty state that says when logs appear.
            content = content.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(crate::aurora_ui::tokens::SPACE_2)
                    .child(div().size(crate::aurora_ui::tokens::ICON_HERO).child(symbols::icon(Some("description"), cx.theme().muted_foreground)))
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t::instance::logs::none()))
                    .child(div().text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::logs_empty_hint())),
            );
        } else {
            if let Some(available_logs) = self.available_logs.as_ref() {
                header = header.child(Select::new(available_logs).small().placeholder(t::instance::logs::select_file()));
            } else {
                content = content.child(h_flex().justify_center().size_full().text_lg().gap_3().child(t::instance::logs::loading()).child(Spinner::new()));
            }

            if let Some(log_content) = self.log_content.clone() {
                content = content.child(log_content);
            } else if self.available_logs.is_some() {
                content = content.child(h_flex().justify_center().size_full().text_lg()
                    .gap_2()
                    .child(PandoraIcon::ArrowUp)
                    .child(t::instance::logs::select_file())
                    .child(PandoraIcon::ArrowUp));
            }
        }

        header = header
            .when(!self.no_available_logs, |header| {
                header.child(
                    Button::new("diagnose_crash")
                        .label(t::aurora::crash_diagnose_button())
                        .compact()
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            let selected = this.last_selected_path.clone();
                            this.diagnose_log(selected, true, window, cx);
                        })),
                )
            })
            .child(
                Button::new("open_logs_folder")
                    .icon(PandoraIcon::FolderOpen)
                    .label(t::aurora::logs_open_logs_folder())
                    .compact()
                    .small()
                    .on_click({
                        let dir = self.logs_dir.clone();
                        move |_, window, cx| crate::open_folder(&dir, window, cx)
                    }),
            )
            .child(
                Button::new("open_crash_folder")
                    .icon(PandoraIcon::FolderOpen)
                    .label(t::aurora::logs_open_crash_folder())
                    .compact()
                    .small()
                    .on_click({
                        let dir = self.crash_reports_dir.clone();
                        move |_, window, cx| crate::open_folder(&dir, window, cx)
                    }),
            );

        if let Some(clean_old_logs_text) = self.clean_old_logs_text.clone() {
            header = header.child(Button::new("cleanold").label(clean_old_logs_text).compact().small().on_click({
                let backend_handle = self.backend_handle.clone();
                let instance = self.instance;
                let entity = cx.entity().downgrade();
                move |_, window, cx| {
                    let backend_handle = backend_handle.clone();
                    let entity = entity.clone();
                    crate::modals::add_aurora::confirm_action(
                        t::aurora::logs_clean_confirm_title(),
                        t::aurora::logs_clean_confirm_body(),
                        t::aurora::logs_clean_confirm_button(),
                        move |window, cx| {
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            backend_handle.send(MessageToBackend::CleanupOldLogFiles { instance, channel: tx });
                            let entity = entity.clone();
                            window
                                .spawn(cx, async move |cx| {
                                    let _ = rx.await;
                                    let _ = entity.update_in(cx, |this, window, cx| {
                                        this.get_log_files(window, cx);
                                    });
                                })
                                .detach();
                        },
                        window,
                        cx,
                    );
                }
            }));
        }

        let diagnosis_card = self.render_diagnosis_card(cx);

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .size_full()
            .child(header)
            .when_some(diagnosis_card, |this, card| this.child(card))
            .child(div().flex_1().min_h_0().child(content))
    }
}
