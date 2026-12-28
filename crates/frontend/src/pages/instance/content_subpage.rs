use std::{path::{Path, PathBuf}, sync::Arc};

use bridge::{
    handle::BackendHandle,
    install::{ContentDownload, ContentInstall, ContentInstallFile, InstallTarget},
    instance::{ContentFolder, InstanceContentSummary, InstanceID, InstanceStatus},
    message::{AuroraInstanceStatus, AuroraProduct, BisectState, BisectStatusKind, MessageToBackend},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, IndexPath, Selectable, Sizable, WindowExt, button::{Button, ButtonVariants, DropdownButton}, h_flex, input::SelectAll, list::{List, ListState}, menu::PopupMenuItem, notification::{Notification, NotificationType}, select::{Select, SelectEvent, SelectState}
};
use parking_lot::Mutex;
use rustc_hash::FxHashSet;
use schema::{content::{ContentInstallReason, ContentSource}, curseforge::CurseforgeClassId, loader::Loader, modrinth::ModrinthProjectType};
use ustr::Ustr;

use crate::{component::{content_list::ContentListDelegate, named_dropdown::{NamedDropdown, NamedDropdownItem}}, entity::{DataEntities, instance::{ContentStates, InstanceEntry}}, icon::PandoraIcon, interface_config::{InstanceContentSortKey, InterfaceConfig, PreferredAddContentSource}, root, ui::PageType};

pub struct InstanceContentSubpage {
    content_type: ContentType,
    instance: InstanceID,
    instance_entry: Entity<InstanceEntry>,
    instance_loader: Loader,
    instance_version: Ustr,
    instance_name: SharedString,
    data: DataEntities,
    backend_handle: BackendHandle,
    content_states: ContentStates,
    content_list: Entity<ListState<ContentListDelegate>>,
    updating: Arc<Mutex<FxHashSet<u64>>>,
    content: Entity<Option<Arc<[InstanceContentSummary]>>>,
    sort_dropdown: Entity<SelectState<NamedDropdown<InstanceContentSortKey>>>,

    // Calculate once per content change. Toggling update mode only switches the displayed count.
    update_counts: UpdateCounts,
    aurora_status: Option<AuroraInstanceStatus>,
    _aurora_status_task: Task<()>,
    bisect_state: Option<BisectState>,
    bisect_loading: bool,
    bisect_busy: bool,
    _bisect_task: Task<()>,
    _add_from_file_task: Option<Task<()>>,
}

#[derive(Clone, Copy)]
pub enum ContentType {
    Mods,
    ResourcePacks,
    Shaders,
}

impl ContentType {
    fn content_folder(self) -> ContentFolder {
        match self {
            ContentType::Mods => ContentFolder::Mods,
            ContentType::ResourcePacks => ContentFolder::ResourcePacks,
            ContentType::Shaders => ContentFolder::Shaders,
        }
    }

    fn title(self) -> &'static str {
        match self {
            ContentType::Mods => t::instance::content::mods(),
            ContentType::ResourcePacks => t::instance::content::resourcepacks(),
            ContentType::Shaders => t::instance::content::shaders(),
        }
    }

    fn install_select(self) -> &'static str {
        match self {
            ContentType::Mods => t::instance::content::install::select_mods(),
            ContentType::ResourcePacks => t::instance::content::install::select_resourcepacks(),
            ContentType::Shaders => t::instance::content::install::select_shaders(),
        }
    }

    fn modrinth_project_type(self) -> ModrinthProjectType {
        match self {
            ContentType::Mods => ModrinthProjectType::Mod,
            ContentType::ResourcePacks => ModrinthProjectType::Resourcepack,
            ContentType::Shaders => ModrinthProjectType::Shader,
        }
    }

    fn curseforge_class_id(self) -> CurseforgeClassId {
        match self {
            ContentType::Mods => CurseforgeClassId::Mod,
            ContentType::ResourcePacks => CurseforgeClassId::Resourcepack,
            ContentType::Shaders => CurseforgeClassId::Shader,
        }
    }

    fn valid_sort_modes(self) -> &'static [InstanceContentSortKey] {
        match self {
            ContentType::Mods => &[
                InstanceContentSortKey::Name,
                InstanceContentSortKey::ModId,
                InstanceContentSortKey::Filename,
                InstanceContentSortKey::ModifiedTime,
                InstanceContentSortKey::FileSize,
            ],
            ContentType::ResourcePacks | ContentType::Shaders => &[
                InstanceContentSortKey::Filename,
                InstanceContentSortKey::ModifiedTime,
                InstanceContentSortKey::FileSize,
            ],
        }
    }

    fn sort_key(self, config: &InterfaceConfig) -> InstanceContentSortKey {
        match self {
            ContentType::Mods => config.instance_mods_sort_key,
            ContentType::ResourcePacks => config.instance_resourcepacks_sort_key,
            ContentType::Shaders => config.instance_shaders_sort_key,
        }
    }

    fn sort_enabled_first(self, config: &InterfaceConfig) -> bool {
        match self {
            ContentType::Mods => config.instance_mods_sort_enabled_first,
            ContentType::ResourcePacks => config.instance_resourcepacks_sort_enabled_first,
            ContentType::Shaders => config.instance_shaders_sort_enabled_first,
        }
    }

    fn set_sort_key(self, config: &mut InterfaceConfig, value: InstanceContentSortKey) {
        match self {
            ContentType::Mods => config.instance_mods_sort_key = value,
            ContentType::ResourcePacks => config.instance_resourcepacks_sort_key = value,
            ContentType::Shaders => config.instance_shaders_sort_key = value,
        }
    }

    fn set_sort_enabled_first(self, config: &mut InterfaceConfig, value: bool) {
        match self {
            ContentType::Mods => config.instance_mods_sort_enabled_first = value,
            ContentType::ResourcePacks => config.instance_resourcepacks_sort_enabled_first = value,
            ContentType::Shaders => config.instance_shaders_sort_enabled_first = value,
        }
    }
}

impl InstanceContentSubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        content_type: ContentType,
        data: &DataEntities,
        backend_handle: BackendHandle,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let instance_entry = instance.clone();
        let instance = instance.read(cx);
        let instance_loader = instance.configuration.loader;
        let instance_version = instance.configuration.minecraft_version;
        let instance_id = instance.id;
        let instance_name = instance.name.clone();
        let content_states = instance.content_states.clone();

        let content_folder = content_type.content_folder();
        let content = instance.content[content_folder].clone();

        let config = InterfaceConfig::get(cx);
        let mut sort_key = content_type.sort_key(config);
        let enabled_first = content_type.sort_enabled_first(config);

        let valid_sort_modes = content_type.valid_sort_modes();
        if !valid_sort_modes.contains(&sort_key) {
            sort_key = valid_sort_modes[0];
        }

        let updating = Arc::new(Mutex::new(FxHashSet::default()));
        let mut content_list_delegate = ContentListDelegate::new(
            instance_id,
            data,
            instance_loader,
            instance_version,
            sort_key,
            enabled_first,
            updating.clone(),
            content_folder,
        );

        let update_counts = if let Some(new_content) = content.read(cx) {
            content_list_delegate.set_content(new_content, cx);
            UpdateCounts::for_content(instance_loader, instance_version, new_content)
        } else {
            UpdateCounts::default()
        };

        let sort_dropdown = cx.new(|cx| {
            let items = valid_sort_modes.iter().map(|key| {
                NamedDropdownItem { name: key.name(), item: *key }
            }).collect::<Vec<_>>();

            let row = items.iter().position(|v| v.item == sort_key).unwrap_or(0);
            SelectState::new(NamedDropdown::new(items), Some(IndexPath::new(row)), window, cx)
        });

        let content_list = cx.new(|cx| {
            ListState::new(content_list_delegate, window, cx).selectable(false).searchable(true)
        });

        cx.observe(&instance_entry, |_, _, cx| cx.notify()).detach();

        cx.observe_in(&content, window, |page, content, window, cx| {
            page.update_counts = UpdateCounts::for_content(
                page.instance_loader,
                page.instance_version,
                content.read(cx).as_deref().unwrap_or_default(),
            );
            page.content_list.update(cx, |list, cx| {
                if let Some(new_content) = content.read(cx) {
                    list.delegate_mut().set_content(new_content, cx);
                }
                cx.notify();
            });

            page.refresh_aurora_status(window, cx);
            page.refresh_bisect_state(window, cx);
            cx.notify();
        }).detach();

        cx.subscribe(&sort_dropdown, |this, _, event: &SelectEvent<NamedDropdown<InstanceContentSortKey>>, cx| {
            let SelectEvent::Confirm(Some(sort_key)) = event else {
                return;
            };

            let sort_key = *sort_key;
            let config = InterfaceConfig::get_mut(cx);

            if this.content_type.sort_key(config) == sort_key {
                return;
            }

            let enabled_first = this.content_type.sort_enabled_first(config);
            this.content_type.set_sort_key(config, sort_key);

            let content = this.content.read(cx).clone();
            let content_list = this.content_list.clone();
            cx.update_entity(&content_list, |list, cx| {
                list.delegate_mut().set_sort_options(sort_key, enabled_first);
                if let Some(content) = &content {
                    list.delegate_mut().set_content(content, cx);
                }
                cx.notify();
            });
            cx.notify();
        }).detach();

        let mut page = Self {
            content_type,
            instance: instance_id,
            instance_entry,
            instance_loader,
            instance_version,
            instance_name,
            data: data.clone(),
            backend_handle,
            content_states,
            content_list,
            updating,
            content,
            sort_dropdown,
            update_counts,
            aurora_status: None,
            _aurora_status_task: Task::ready(()),
            bisect_state: None,
            bisect_loading: false,
            bisect_busy: false,
            _bisect_task: Task::ready(()),
            _add_from_file_task: None,
        };
        page.refresh_aurora_status(window, cx);
        page.refresh_bisect_state(window, cx);
        page
    }

    fn refresh_aurora_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.content_type, ContentType::Mods) || self.instance_loader != Loader::Fabric {
            self.aurora_status = None;
            self._aurora_status_task = Task::ready(());
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::GetAuroraInstanceStatus {
            id: self.instance,
            channel: tx,
        });
        self._aurora_status_task = cx.spawn_in(window, async move |this, cx| {
            let Ok(status) = rx.await else {
                return;
            };
            _ = this.update_in(cx, |this, _, cx| {
                this.aurora_status = status;
                cx.notify();
            });
        });
    }

    fn refresh_bisect_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.content_type, ContentType::Mods) {
            self.bisect_state = None;
            self._bisect_task = Task::ready(());
            return;
        }
        if self.bisect_busy {
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.bisect_loading = self.bisect_state.is_none();
        self.backend_handle.send(MessageToBackend::GetBisectState {
            id: self.instance,
            channel: tx,
        });
        self._bisect_task = cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.bisect_loading = false;
                match result {
                    Ok(Ok(state)) => this.bisect_state = state,
                    Ok(Err(err)) => crate::readiness::push_action_error(err.to_string(), window, cx),
                    Err(_) => crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn run_bisect_update(
        &mut self,
        rx: tokio::sync::oneshot::Receiver<Result<BisectState, Arc<str>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bisect_busy = true;
        cx.notify();
        self._bisect_task = cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.bisect_busy = false;
                match result {
                    Ok(Ok(state)) => this.bisect_state = Some(state),
                    Ok(Err(err)) => crate::readiness::push_action_error(err.to_string(), window, cx),
                    Err(_) => crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn instance_stopped(&self, cx: &App) -> bool {
        self.instance_entry.read(cx).status == InstanceStatus::NotRunning
    }

    fn start_bisect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bisect_loading || self.bisect_busy || self.bisect_state.is_some() || !self.instance_stopped(cx) {
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::StartModBisect {
            id: self.instance,
            channel: tx,
        });
        self.run_bisect_update(rx, window, cx);
    }

    fn record_bisect_outcome(&mut self, crashed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.bisect_busy || !self.instance_stopped(cx) {
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::RecordModBisectOutcome {
            id: self.instance,
            crashed,
            channel: tx,
        });
        self.run_bisect_update(rx, window, cx);
    }

    fn undo_bisect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bisect_busy || !self.instance_stopped(cx) {
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::UndoModBisect {
            id: self.instance,
            channel: tx,
        });
        self.run_bisect_update(rx, window, cx);
    }

    fn finish_bisect(&mut self, keep_culprit_disabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.bisect_busy || !self.instance_stopped(cx) {
            return;
        }
        self.bisect_busy = true;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::FinishModBisect {
            id: self.instance,
            keep_culprit_disabled,
            channel: tx,
        });
        self._bisect_task = cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.bisect_busy = false;
                match result {
                    Ok(Ok(())) => this.bisect_state = None,
                    Ok(Err(err)) => crate::readiness::push_action_error(err.to_string(), window, cx),
                    Err(_) => crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn render_bisect_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::aurora_ui::tokens::{SPACE_1, SPACE_2, SPACE_3};

        if !matches!(self.content_type, ContentType::Mods) {
            return None;
        }
        let state = self.bisect_state.as_ref()?;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let busy = self.bisect_busy || !self.instance_stopped(cx);

        let mut panel = crate::aurora_ui::components::well(cx)
            .flex()
            .flex_col()
            .w_full()
            .px(SPACE_3)
            .py(SPACE_2)
            .gap(SPACE_2);

        match state.status {
            BisectStatusKind::InProgress => {
                let step_label = t::aurora::bisect_step(
                    &state.step.to_string(),
                    &state.estimated_total_steps.to_string(),
                );
                let remaining_label = t::aurora::bisect_remaining(
                    &state.remaining_suspects.to_string(),
                    &state.active_test_count.to_string(),
                );
                panel = panel.child(
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t::aurora::bisect_title()))
                        .child(div().text_xs().text_color(muted).child(step_label))
                        .child(div().flex_1().text_xs().text_color(muted).child(remaining_label)),
                );

                if !state.active_test_names.is_empty() {
                    let mut preview = state
                        .active_test_names
                        .iter()
                        .map(|n| n.as_ref())
                        .collect::<Vec<_>>()
                        .join(", ");
                    if state.active_test_count > state.active_test_names.len() {
                        preview.push_str(&format!(
                            " (+{} more)",
                            state.active_test_count - state.active_test_names.len()
                        ));
                    }
                    panel = panel.child(
                        h_flex()
                            .gap(SPACE_1)
                            .items_baseline()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(t::aurora::bisect_testing_mods()))
                            .child(div().flex_1().text_xs().text_color(muted).child(preview)),
                    );
                }

                let mut actions = h_flex().flex_wrap().gap(SPACE_2).items_center();
                actions = actions
                    .child(
                        Button::new("bisect_play")
                            .primary()
                            .compact()
                            .small()
                            .icon(PandoraIcon::Play)
                            .label(t::aurora::play())
                            .disabled(busy)
                            .on_click({
                                let id = self.instance;
                                let name = self.instance_name.clone();
                                let data = self.data.clone();
                                move |_, window, cx| {
                                    root::start_instance(id, name.clone(), None, &data, window, cx);
                                }
                            }),
                    )
                    .child(
                        Button::new("bisect_crashed")
                            .danger()
                            .compact()
                            .small()
                            .label(t::aurora::bisect_crashed())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.record_bisect_outcome(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("bisect_worked")
                            .compact()
                            .small()
                            .label(t::aurora::bisect_worked())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.record_bisect_outcome(false, window, cx);
                            })),
                    );
                if state.can_undo {
                    actions = actions.child(
                        Button::new("bisect_undo")
                            .compact()
                            .small()
                            .label(t::aurora::bisect_undo())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.undo_bisect(window, cx);
                            })),
                    );
                }
                actions = actions.child(
                    Button::new("bisect_cancel")
                        .ghost()
                        .compact()
                        .small()
                        .label(t::aurora::bisect_cancel())
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.finish_bisect(false, window, cx);
                        })),
                );
                panel = panel.child(actions);
            },
            BisectStatusKind::FoundCulprit => {
                let culprit = state
                    .culprit_name
                    .as_deref()
                    .or(state.culprit_file.as_deref())
                    .unwrap_or("unknown");
                panel = panel
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t::aurora::bisect_found_title(culprit)),
                    )
                    .child(div().text_xs().text_color(muted).child(t::aurora::bisect_found_body()));

                let mut actions = h_flex().flex_wrap().gap(SPACE_2).items_center();
                actions = actions
                    .child(
                        Button::new("bisect_verify_play")
                            .compact()
                            .small()
                            .icon(PandoraIcon::Play)
                            .label(t::aurora::play())
                            .disabled(busy)
                            .on_click({
                                let id = self.instance;
                                let name = self.instance_name.clone();
                                let data = self.data.clone();
                                move |_, window, cx| {
                                    root::start_instance(id, name.clone(), None, &data, window, cx);
                                }
                            }),
                    )
                    .child(
                        Button::new("bisect_keep_disabled")
                            .primary()
                            .compact()
                            .small()
                            .label(t::aurora::bisect_keep_disabled())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_bisect(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("bisect_restore_all")
                            .compact()
                            .small()
                            .label(t::aurora::bisect_restore_all())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_bisect(false, window, cx);
                            })),
                    );
                if state.can_undo {
                    actions = actions.child(
                        Button::new("bisect_undo_found")
                            .ghost()
                            .compact()
                            .small()
                            .label(t::aurora::bisect_undo())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.undo_bisect(window, cx);
                            })),
                    );
                }
                panel = panel.child(actions);
            },
            BisectStatusKind::NoCulpritFound => {
                panel = panel
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t::aurora::bisect_no_culprit_title()),
                    )
                    .child(div().text_xs().text_color(muted).child(t::aurora::bisect_no_culprit_body()));

                let mut actions = h_flex().flex_wrap().gap(SPACE_2).items_center();
                if state.can_undo {
                    actions = actions.child(
                        Button::new("bisect_undo_none")
                            .compact()
                            .small()
                            .label(t::aurora::bisect_undo())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.undo_bisect(window, cx);
                            })),
                    );
                }
                actions = actions.child(
                    Button::new("bisect_close_none")
                        .primary()
                        .compact()
                        .small()
                        .label(t::aurora::bisect_close())
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.finish_bisect(false, window, cx);
                        })),
                );
                panel = panel.child(actions);
            },
        }

        Some(panel.into_any_element())
    }

    fn install_paths(&self, paths: &[PathBuf], window: &mut Window, cx: &mut App) {
        let content_folder = self.content_type.content_folder().folder_name();

        let content_install = ContentInstall {
            target: InstallTarget::Instance(self.instance),
            loader: self.instance_loader,
            minecraft_version: self.instance_version,
            files: paths.into_iter().filter_map(|path| {
                Some(ContentInstallFile {
                    replace_old: None,
                    path: bridge::install::ContentInstallPath::Raw(Path::new(content_folder).join(path.file_name()?).into()),
                    download: ContentDownload::File { path: path.clone() },
                    content_source: ContentSource::Manual,
                    reason: ContentInstallReason::Standalone,
                })
            }).collect(),
        };
        crate::root::start_install(content_install, &self.backend_handle, window, cx);
    }
}

#[derive(Default)]
struct UpdateCounts {
    other: usize,
    aurora: usize,
    aurora_unchecked: bool,
}

impl UpdateCounts {
    fn for_content(loader: Loader, version: Ustr, content: &[InstanceContentSummary]) -> Self {
        use bridge::instance::ContentUpdateStatus;
        let mut counts = Self::default();
        for item in content {
            let managed = item.content_summary.id.as_deref().and_then(aurora::Product::from_mod_id).is_some();
            match item.update.status_if_matches(loader, version.as_str()) {
                ContentUpdateStatus::Unknown if managed => counts.aurora_unchecked = true,
                ContentUpdateStatus::Unknown => return Self::default(),
                ContentUpdateStatus::Aurora => counts.aurora += 1,
                ContentUpdateStatus::Modrinth | ContentUpdateStatus::Curseforge => counts.other += 1,
                _ => {},
            }
        }
        counts
    }

    fn visible(&self, manual: bool) -> usize {
        if !manual {
            self.other
        } else if self.aurora_unchecked {
            0
        } else {
            self.aurora + self.other
        }
    }
}

impl Render for InstanceContentSubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let (source, sort_enabled_first) = {
            let config = InterfaceConfig::get(cx);
            (config.preferred_add_content_source, self.content_type.sort_enabled_first(config))
        };
        let source = match source {
            PreferredAddContentSource::CurseForge if !schema::curseforge::curseforge_enabled() => {
                PreferredAddContentSource::Modrinth
            },
            source => source,
        };

        self.content_states.observe(self.content_type.content_folder());

        use crate::aurora_ui::{components, tokens::*};

        let update_count = self.update_counts.visible(InterfaceConfig::get(cx).manual_updates);
        let self_entity = cx.entity();
        let mods_locked = matches!(self.content_type, ContentType::Mods)
            && (!self.instance_stopped(cx) || self.bisect_busy || self.bisect_state.is_some());
        let header = h_flex()
            .flex_wrap()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .flex_1()
                    .gap(SPACE_2)
                    .items_baseline()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(self.content_type.title()))
                    .when_some(self.content.read(cx).as_ref().map(|items| items.len()), |row, count| {
                        row.child(div().text_sm().text_color(cx.theme().muted_foreground).child(count.to_string()))
                    }),
            )
            .when(update_count > 0, |this| {
                this.child(Button::new("update_all")
                    .label(match self.content_type {
                        ContentType::Mods => t::instance::content::update_all_mods(update_count),
                        ContentType::ResourcePacks => t::instance::content::update_all_resourcepacks(update_count),
                        ContentType::Shaders => t::instance::content::update_all_shaders(update_count),
                    })
                    .primary()
                    .compact()
                    .small()
                    .disabled(mods_locked)
                    .on_click({
                        cx.listener(move |page, _, window, cx| {
                            if let Some(content) = page.content.read(cx).clone() {
                                let mut first_aurora_update = None;
                                for summary in content.iter() {
                                    let status = summary.update.status_if_matches(page.instance_loader, page.instance_version.as_str());
                                    if status == bridge::instance::ContentUpdateStatus::Aurora {
                                        if InterfaceConfig::get(cx).manual_updates {
                                            first_aurora_update.get_or_insert(summary.id);
                                        }
                                    } else if summary.update.can_update(page.instance_loader, page.instance_version.as_str()) {
                                        crate::root::update_single_mod(page.instance, summary.id, summary.filename_hash, &page.updating, &page.backend_handle, window, cx);
                                    }
                                }
                                if let Some(aurora_id) = first_aurora_update {
                                    crate::modals::add_aurora::open_review_aurora_update(
                                        page.instance,
                                        aurora_id,
                                        page.backend_handle.clone(),
                                        window,
                                        cx,
                                    );
                                }
                                page.content_list.update(cx, |_, cx| cx.notify());
                            }
                        })
                    }))
            })
            .when(matches!(self.content_type, ContentType::Mods) && self.bisect_state.is_none(), |this| {
                this.child(
                    Button::new("mod_bisect_start")
                        .icon(PandoraIcon::GitBranch)
                        .label(t::aurora::bisect_start())
                        .tooltip(t::aurora::bisect_tooltip())
                        .compact()
                        .small()
                        .disabled(self.bisect_loading || self.bisect_busy || !self.instance_stopped(cx))
                        .on_click(cx.listener(|_, _, window, cx| {
                            let page = cx.entity().downgrade();
                            crate::readiness::confirm_mod_bisect(
                                move |window, cx| {
                                    let _ = page.update(cx, |page, cx| page.start_bisect(window, cx));
                                },
                                window,
                                cx,
                            );
                        })),
                )
            })
            .child(Button::new("update_check").label(t::instance::content::update::check::label(false)).icon(PandoraIcon::RefreshCcw).compact().small().on_click({
                let backend_handle = self.backend_handle.clone();
                let instance_id = self.instance;
                move |_, window, cx| {
                    crate::root::start_update_check(instance_id, &backend_handle, window, cx);
                }
            }))
            // Neutral: the instance's Play stays the one solid accent on the page.
            .child(DropdownButton::new("addcontent")
                .disabled(mods_locked)
                .small()
                .button(match source {
                    PreferredAddContentSource::Modrinth => {
                        Button::new("addmr")
                            .compact()
                            .label(t::instance::content::install::from_modrinth())
                            .on_click(cx.listener(InstanceContentSubpage::add_from_modrinth))
                    },
                    PreferredAddContentSource::CurseForge => {
                        Button::new("addcf")
                            .compact()
                            .label(t::instance::content::install::from_curseforge())
                            .on_click(cx.listener(InstanceContentSubpage::add_from_curseforge))
                    },
                    PreferredAddContentSource::File => {
                        Button::new("addfile")
                            .compact()
                            .label(t::instance::content::install::from_file())
                            .on_click(cx.listener(InstanceContentSubpage::add_from_file))
                    },
                })
                .dropdown_menu({
                    let status = self.aurora_status.as_ref();
                    let show_aurora_items = !mods_locked && status.is_some_and(|status| status.is_fabric);
                    let client_installed = status.is_some_and(|status| status.client_installed.is_some());
                    let ephemera_installed = status.is_some_and(|status| status.ephemera_installed.is_some());
                    let backend_client = self.backend_handle.clone();
                    let backend_ephemera = self.backend_handle.clone();
                    let instance_id = self.instance;

                    move |this, window, _| {
                        let mr = PopupMenuItem::new(t::instance::content::install::from_modrinth())
                            .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_modrinth));
                        let cf = PopupMenuItem::new(t::instance::content::install::from_curseforge())
                            .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_curseforge));
                        let file = PopupMenuItem::new(t::instance::content::install::from_file())
                            .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_file));

                        let mut menu = this
                            .item(mr)
                            .when(schema::curseforge::curseforge_enabled(), |this| this.item(cf))
                            .item(file);
                        if show_aurora_items && (!client_installed || !ephemera_installed) {
                            menu = menu.separator();
                            if !client_installed {
                                let backend = backend_client.clone();
                                menu = menu.item(PopupMenuItem::new(t::aurora::add_client()).on_click(
                                    move |_, window, cx| {
                                        crate::modals::add_aurora::open_add_aurora_product(
                                            instance_id,
                                            AuroraProduct::Client,
                                            backend.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                ));
                            }
                            if !ephemera_installed {
                                let backend = backend_ephemera.clone();
                                menu = menu.item(PopupMenuItem::new(t::aurora::add_ephemera()).on_click(
                                    move |_, window, cx| {
                                        crate::modals::add_aurora::open_add_aurora_product(
                                            instance_id,
                                            AuroraProduct::Ephemera,
                                            backend.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                ));
                            }
                        }
                        menu
                    }
                }));

        // The sort controls get their own row under the header's actions, right-aligned with them.
        let filter_bar_controls = h_flex()
            .w_full()
            .justify_end()
            .gap(SPACE_2)
            .items_center()
            .child(div().child(
                Select::new(&self.sort_dropdown)
                    .small()
                    .title_prefix(t::instance::content::sort_prefix()),
            ))
            // A sort option, so a clear toggle button beside the sort menu rather than a switch that reads as
            // "turn everything on".
            .child({
                let mut btn = Button::new("enabled_first")
                    .small()
                    .compact()
                    .selected(sort_enabled_first)
                    .icon(if sort_enabled_first { PandoraIcon::Check } else { PandoraIcon::ArrowUp })
                    .label(t::instance::content::enabled_first())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let config = InterfaceConfig::get_mut(cx);
                        let enabled_first = !sort_enabled_first;

                        if this.content_type.sort_enabled_first(config) == enabled_first {
                            return;
                        }

                        let sort_key = this.content_type.sort_key(config);
                        this.content_type.set_sort_enabled_first(config, enabled_first);

                        let content = this.content.read(cx).clone();
                        let content_list = this.content_list.clone();
                        cx.update_entity(&content_list, |list, cx| {
                            list.delegate_mut().set_sort_options(sort_key, enabled_first);
                            if let Some(content) = &content {
                                list.delegate_mut().set_content(content, cx);
                            }
                            cx.notify();
                        });
                        cx.notify();
                    }));
                if sort_enabled_first {
                    btn = btn.primary();
                }
                btn
            });

        let conflict_banner = self.aurora_status.as_ref().and_then(|status| {
            crate::modals::add_aurora::render_conflict_banners(self.instance, status, &self.backend_handle, mods_locked, cx)
        });
        let rollback_banner = self.aurora_status.as_ref().and_then(|status| {
            let weak = cx.entity().downgrade();
            let on_done: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync> = Arc::new(move |window, cx| {
                let _ = weak.update(cx, |page, cx| page.refresh_aurora_status(window, cx));
            });
            crate::modals::add_aurora::render_rollback_banners(
                self.instance,
                status,
                &self.backend_handle,
                on_done,
                mods_locked,
                cx,
            )
        });
        let bisect_panel = self.render_bisect_panel(cx);

        components::card(cx).flex().flex_col().gap(SPACE_2).size_full()
            .child(header)
            .child(filter_bar_controls)
            .when_some(conflict_banner, |this, banner| this.child(banner))
            .when_some(rollback_banner, |this, banner| this.child(banner))
            .when_some(bisect_panel, |this, panel| this.child(panel))
            .child(div()
                .id("content-list-area")
                .relative()
                .when(!mods_locked, |area| {
                    area.drag_over(|style, _: &ExternalPaths, _, cx| style.bg(cx.theme().accent))
                        .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                            this.install_paths(paths.paths(), window, cx);
                        }))
                })
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(cx.theme().tab_bar)
                .child(List::new(&self.content_list).search_placeholder(match self.content_type {
                    ContentType::Mods => t::aurora::search_mods(),
                    ContentType::ResourcePacks => t::aurora::search_resource_packs(),
                    ContentType::Shaders => t::aurora::search_shaders(),
                }).boxed_search())
                .rounded(CARD_RADIUS)
                .on_click({
                    let content_list = self.content_list.clone();
                    move |_, _, cx| {
                        cx.update_entity(&content_list, |list, cx| {
                            list.delegate_mut().clear_selection();
                            cx.notify();
                        })
                    }
                })
                .key_context("Input")
                .on_action({
                    let content_list = self.content_list.clone();
                    move |_: &SelectAll, _, cx| {
                        cx.update_entity(&content_list, |list, cx| {
                            list.delegate_mut().select_all();
                            cx.notify();
                        })
                    }
                }),
        )
    }

}

impl InstanceContentSubpage {
    fn add_from_modrinth(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<'_, InstanceContentSubpage>) {
        let config = InterfaceConfig::get_mut(cx);
        config.modrinth_page_project_type = self.content_type.modrinth_project_type();
        config.preferred_add_content_source = PreferredAddContentSource::Modrinth;

        let path = &[PageType::Instances, PageType::InstancePage { name: self.instance_name.clone() }];
        let page = crate::ui::PageType::Modrinth { installing_for: Some(self.instance_name.clone()) };
        root::switch_page(page, path, window, cx);
    }

    fn add_from_curseforge(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<'_, InstanceContentSubpage>) {
        let config = InterfaceConfig::get_mut(cx);
        config.curseforge_page_class_id = self.content_type.curseforge_class_id();
        config.preferred_add_content_source = PreferredAddContentSource::CurseForge;

        let path = &[PageType::Instances, PageType::InstancePage { name: self.instance_name.clone() }];
        let page = crate::ui::PageType::Curseforge { installing_for: Some(self.instance_name.clone()) };
        root::switch_page(page, path, window, cx);
    }

    fn add_from_file(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<'_, InstanceContentSubpage>) {
        let config = InterfaceConfig::get_mut(cx);
        config.preferred_add_content_source = PreferredAddContentSource::File;

        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(self.content_type.install_select().into())
        });

        let entity = cx.entity();
        let add_from_file_task = window.spawn(cx, async move |cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            _ = cx.update_window_entity(&entity, move |this, window, cx| {
                match result {
                    Ok(Some(paths)) => {
                        this.install_paths(&paths, window, cx);
                    },
                    Ok(None) => {},
                    Err(error) => {
                        let error = format!("{}", error);
                        let notification = Notification::new()
                            .autohide(false)
                            .with_type(NotificationType::Error)
                            .title(error);
                        window.push_notification(notification, cx);
                    },
                }
            });
        });
        self._add_from_file_task = Some(add_from_file_task);
    }
}
