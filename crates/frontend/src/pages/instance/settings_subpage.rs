use std::{path::Path, sync::Arc};

use bridge::{
    handle::BackendHandle,
    instance::{ContentFolder, InstanceID, InstanceStatus},
    message::{AuroraInstanceStatus, AuroraProduct, EmbeddedOrRaw, InstanceRecoveryReport, MessageToBackend},
    meta::MetadataRequest,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, IndexPath, Sizable, WindowExt, button::{Button, ButtonVariants}, switch::Switch, h_flex, input::{Input, InputEvent, InputState, NumberInput, NumberInputEvent, Textarea, TextareaState}, notification::{Notification, NotificationType}, scroll::ScrollableElement, select::{SearchableVec, Select, SelectEvent, SelectState}, skeleton::Skeleton, v_flex
};
use schema::{fabric_loader_manifest::FabricLoaderManifest, forge::{ForgeMavenManifest, NeoforgeMavenManifest}, instance::{AUTO_LIBRARY_PATH_GLFW, AUTO_LIBRARY_PATH_OPENAL, InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceLinuxWrapperConfiguration, InstanceMemoryConfiguration, InstanceSystemLibrariesConfiguration, InstanceWindowConfiguration, InstanceWrapperCommandConfiguration, LwjglLibraryPath, PerformanceMode, UpdateChannel}, loader::Loader, version_manifest::MinecraftVersionManifest};
use strum::IntoEnumIterator;
use uuid::Uuid;

use crate::{
    aurora_ui::{components, tokens::{SPACE_3, SPACE_4, SPACE_6}},
	component::{named_dropdown::{DropdownName, NamedDropdown, NamedDropdownItem}, path_label::PathLabel},
	entity::{DataEntities, account::{AccountEntries, AccountExt}, instance::{InstanceEntry, InstanceModifiedEvent}, metadata::{AsMetadataResult, FrontendMetadata, FrontendMetadataResult, FrontendMetadataState, TypelessFrontendMetadataResult}},
	icon::PandoraIcon, interface_config::InterfaceConfig, pages::instances_page::VersionList,
};

#[derive(PartialEq, Eq)]
enum NewNameChangeState {
    NoChange,
    InvalidName,
    Pending,
}

pub struct InstanceSettingsSubpage {
    data: DataEntities,
    instance: Entity<InstanceEntry>,
    instance_id: InstanceID,
    new_name_input_state: Entity<InputState>,
    version_state: TypelessFrontendMetadataResult,
    version_select_state: Entity<SelectState<VersionList>>,
    account_items: Entity<SelectState<NamedDropdown<Uuid>>>,
    loader: Loader,
    loader_select_state: Entity<SelectState<Vec<&'static str>>>,
    loader_versions_state: TypelessFrontendMetadataResult,
    loader_version_select_state: Entity<SelectState<SearchableVec<&'static str>>>,
    loader_version_latest_string: &'static str,
    update_channel_select_state: Entity<SelectState<NamedDropdown<UpdateChannel>>>,
    disable_file_syncing: bool,
    sandbox_available: bool,
    sandbox: bool,

    performance_mode: PerformanceMode,
    reduce_java_workers: bool,
    custom_worker_options: bool,
    custom_gc_options: bool,
    host_memory: Option<aurora::performance::HostMemory>,
    window_width_input_state: Entity<InputState>,
    window_height_input_state: Entity<InputState>,
    window_fullscreen: bool,
    memory_override_enabled: bool,
    memory_min_input_state: Entity<InputState>,
    memory_max_input_state: Entity<InputState>,
    wrapper_command_enabled: bool,
    wrapper_command_input_state: Entity<TextareaState>,
    jvm_flags_enabled: bool,
    jvm_overrides_heap: bool,
    jvm_flags_input_state: Entity<TextareaState>,
    jvm_binary_enabled: bool,
    jvm_binary_path: Option<PathLabel>,

    instance_root_label: PathLabel,

    override_glfw_enabled: bool,
    override_glfw_path: Option<PathLabel>,
    override_openal_enabled: bool,
    override_openal_path: Option<PathLabel>,

    #[cfg(target_os = "linux")]
    use_mangohud: bool,
    #[cfg(target_os = "linux")]
    use_gamemode: bool,
    #[cfg(target_os = "linux")]
    use_discrete_gpu: bool,
    #[cfg(target_os = "linux")]
    disable_gl_threaded_optimizations: bool,
    #[cfg(target_os = "linux")]
    mangohud_available: bool,
    #[cfg(target_os = "linux")]
    gamemode_available: bool,
    new_name_change_state: NewNameChangeState,
    icon: Option<EmbeddedOrRaw>,
    backend_handle: BackendHandle,
    _observe_minecraft_version_subscription: Option<Subscription>,
    _minecraft_version_retry_task: Task<()>,
    _observe_loader_version_subscription: Option<Subscription>,
    _loader_version_retry_task: Task<()>,
    _select_file_task: Task<()>,
    aurora_status: Option<AuroraInstanceStatus>,
    _aurora_status_task: Task<()>,
    recovery_report: Option<InstanceRecoveryReport>,
    recovery_busy: bool,
    _recovery_task: Task<()>,
    _memory_save_task: Task<()>,
    _window_save_task: Task<()>,
    _wrapper_command_save_task: Task<()>,
    _jvm_flags_save_task: Task<()>,
}

impl InstanceSettingsSubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        data: &DataEntities,
        backend_handle: BackendHandle,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let entry = instance.read(cx);
        let instance_id = entry.id;
        let instance_name = entry.name.clone();
        let loader = entry.configuration.loader;
        let loader_version_latest_string = t::common::latest();
        let preferred_loader_version = entry.configuration.preferred_loader_version.map(|s| s.as_str()).unwrap_or(loader_version_latest_string);
        let update_channel = entry.configuration.update_channel;
        let account = entry.configuration.preferred_account;
        let disable_file_syncing = entry.configuration.disable_file_syncing;
        let sandbox = entry.configuration.sandbox;

        let sandbox_available = if cfg!(target_os = "linux") {
            command::is_command_available("bwrap") && command::is_command_available("xdg-dbus-proxy")
        } else {
            true
        };

        let memory = entry.configuration.memory.unwrap_or_default();
        let game_window = entry.configuration.window.unwrap_or_default();
        let performance_mode = entry.configuration.performance_mode;
        let reduce_java_workers = entry.configuration.reduce_java_workers;
        let wrapper_command = entry.configuration.wrapper_command.clone().unwrap_or_default();
        let jvm_flags = entry.configuration.jvm_flags.clone().unwrap_or_default();
        let jvm_binary = entry.configuration.jvm_binary.clone().unwrap_or_default();
        #[cfg(target_os = "linux")]
        let linux_wrapper = entry.configuration.linux_wrapper.unwrap_or_default();
        let system_libraries = entry.configuration.system_libraries.clone().unwrap_or_default();

        let instance_root_label = PathLabel::new(entry.root_path.clone(), true);

        let mods_content = entry.content[ContentFolder::Mods].clone();
        entry.content_states.observe(ContentFolder::Mods);

        let icon = if let Some(raw) = entry.icon.clone() {
            Some(EmbeddedOrRaw::Raw(raw))
        } else if let Some(embedded) = entry.configuration.instance_fallback_icon {
            Some(EmbeddedOrRaw::Embedded(embedded.as_str().into()))
        } else {
            None
        };

        let glfw_path = system_libraries.glfw.get_or_auto(&*AUTO_LIBRARY_PATH_GLFW);
        let openal_path = system_libraries.openal.get_or_auto(&*AUTO_LIBRARY_PATH_OPENAL);

        let new_name_input_state = cx.new(|cx| {
            InputState::new(window, cx).default_value(instance_name)
        });
        cx.subscribe(&new_name_input_state, Self::on_new_name_input).detach();

        let version_select_state = cx.new(|cx| SelectState::new(VersionList::default(), None, window, cx).searchable(true));
        cx.subscribe(&version_select_state, Self::on_minecraft_version_selected).detach();

        let hide_usernames = InterfaceConfig::get(cx).hide_usernames;

        let account_items = cx.new(|cx| {
            let accounts = &data.accounts.read(cx).accounts;
            let mut account_items = Vec::with_capacity(accounts.len());
            let mut selected = None;
            for (index, loop_account) in accounts.iter().enumerate() {
                account_items.push(NamedDropdownItem {
                    name: DropdownName::new(loop_account.username(hide_usernames)),
                    item: loop_account.uuid,
                });
                if let Some(preferred_account) = account && loop_account.uuid == preferred_account {
                    selected = Some(IndexPath::new(index));
                }
           	}

            SelectState::new(NamedDropdown::new(account_items), selected, window, cx).searchable(true)
        });
        cx.observe_in(&data.accounts, window, |page, accounts, window, cx| {
            page.update_account_list(accounts, window, cx);
        }).detach();
        cx.subscribe(&account_items, Self::on_account_selected).detach();

        let loader_select_state = cx.new(|cx| {
            let loaders = Loader::iter()
                .map(|l| l.pretty_name())
                .collect();
            let mut state = SelectState::new(loaders, None, window, cx);
            state.set_selected_value(&loader.pretty_name(), window, cx);
            state
        });
        cx.subscribe_in(&loader_select_state, window, Self::on_loader_selected).detach();

        cx.observe_in(instance, window, |page, instance, window, cx| {
            let entry = instance.read(cx);
            if entry.name == page.new_name_input_state.read(cx).value() {
                page.new_name_change_state = NewNameChangeState::NoChange;
            }
            page.instance_root_label = PathLabel::new(entry.root_path.clone(), true);
            page.icon = if let Some(raw) = entry.icon.clone() {
                Some(EmbeddedOrRaw::Raw(raw))
            } else if let Some(embedded) = entry.configuration.instance_fallback_icon {
                Some(EmbeddedOrRaw::Embedded(embedded.as_str().into()))
            } else {
                None
            };
            let version = entry.configuration.preferred_loader_version.map(|s| s.as_str()).unwrap_or(loader_version_latest_string);
            if page.loader_version_select_state.read(cx).selected_value().copied() != Some(version) {
                page.loader_version_select_state.update(cx, |select_state, cx| {
                    select_state.set_selected_value(&version, window, cx);
                });
            }
            cx.notify();
        }).detach();

        cx.subscribe(&data.instances, |_, _, _: &InstanceModifiedEvent, cx| cx.notify()).detach();

        cx.observe_in(&mods_content, window, |page, _, window, cx| {
            page.refresh_aurora_status(window, cx);
        })
        .detach();

        let loader_version_select_state = cx.new(|cx| {
            let mut select_state = SelectState::new(SearchableVec::new(vec![]), None, window, cx).searchable(true);
            select_state.set_selected_value(&preferred_loader_version, window, cx);
            select_state
        });
        cx.subscribe(&loader_version_select_state, Self::on_loader_version_selected).detach();

        let update_channel_items = vec![
            NamedDropdownItem { name: DropdownName::translated(t::instance::update_channel::release), item: UpdateChannel::Release },
            NamedDropdownItem { name: DropdownName::translated(t::instance::update_channel::beta), item: UpdateChannel::Beta },
            NamedDropdownItem { name: DropdownName::translated(t::instance::update_channel::alpha), item: UpdateChannel::Alpha },
        ];
        let update_channel_select_state = NamedDropdown::create_and_select(update_channel_items, update_channel, window, cx);
        cx.subscribe(&update_channel_select_state, Self::on_update_channel_selected).detach();

        let memory_min_input_state = cx.new(|cx| {
            InputState::new(window, cx).default_value(memory.min.to_string())
        });
        cx.subscribe_in(&memory_min_input_state, window, Self::on_memory_step).detach();
        cx.subscribe(&memory_min_input_state, Self::on_memory_changed).detach();
        let memory_max_input_state = cx.new(|cx| {
            InputState::new(window, cx).default_value(memory.max.to_string())
        });
        cx.subscribe_in(&memory_max_input_state, window, Self::on_memory_step).detach();
        cx.subscribe(&memory_max_input_state, Self::on_memory_changed).detach();

        let window_width_input_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("854")
                .default_value(game_window.width.map(|width| width.to_string()).unwrap_or_default())
        });
        cx.subscribe(&window_width_input_state, Self::on_window_size_changed).detach();
        let window_height_input_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("480")
                .default_value(game_window.height.map(|height| height.to_string()).unwrap_or_default())
        });
        cx.subscribe(&window_height_input_state, Self::on_window_size_changed).detach();

        let wrapper_command_input_state = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 8).default_value(wrapper_command.flags)
        });
        cx.subscribe(&wrapper_command_input_state, Self::on_wrapper_command_changed).detach();

        let jvm_overrides_heap = aurora::performance::overrides_heap_maximum(&jvm_flags.flags);
        let custom_worker_options = aurora::performance::custom_worker_options(&jvm_flags.flags);
        let custom_gc_options = aurora::performance::custom_gc_options(&jvm_flags.flags);
        let jvm_flags_input_state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .placeholder("-XX:+UseZGC")
                .default_value(jvm_flags.flags)
        });
        cx.subscribe(&jvm_flags_input_state, Self::on_jvm_flags_changed).detach();

        let mut page = Self {
            data: data.clone(),
            instance: instance.clone(),
            instance_id,
            new_name_input_state,
            version_state: TypelessFrontendMetadataResult::Loading,
            version_select_state,
            account_items,
            loader,
            loader_select_state,
            loader_version_select_state,
            loader_version_latest_string,
            update_channel_select_state,
            disable_file_syncing,
            sandbox_available,
            sandbox,
            performance_mode,
            reduce_java_workers,
            custom_worker_options,
            custom_gc_options,
            host_memory: aurora::performance::host_memory(),
            window_width_input_state,
            window_height_input_state,
            window_fullscreen: game_window.fullscreen,
            memory_override_enabled: memory.enabled,
            memory_min_input_state,
            memory_max_input_state,
            wrapper_command_enabled: wrapper_command.enabled,
            wrapper_command_input_state,
            jvm_flags_enabled: jvm_flags.enabled,
            jvm_overrides_heap,
            jvm_flags_input_state,
            jvm_binary_enabled: jvm_binary.enabled,
            jvm_binary_path: jvm_binary.path.clone().map(|path| PathLabel::new(path, false)),
            override_glfw_enabled: system_libraries.override_glfw,
            override_glfw_path: glfw_path.map(|path| PathLabel::new(path, false)),
            override_openal_enabled: system_libraries.override_openal,
            override_openal_path: openal_path.map(|path| PathLabel::new(path, false)),
            instance_root_label,
            #[cfg(target_os = "linux")]
            use_mangohud: linux_wrapper.use_mangohud,
            #[cfg(target_os = "linux")]
            use_gamemode: linux_wrapper.use_gamemode,
            #[cfg(target_os = "linux")]
            use_discrete_gpu: linux_wrapper.use_discrete_gpu,
            #[cfg(target_os = "linux")]
            disable_gl_threaded_optimizations: linux_wrapper.disable_gl_threaded_optimizations,
            #[cfg(target_os = "linux")]
            mangohud_available: command::is_command_available("mangohud"),
            #[cfg(target_os = "linux")]
            gamemode_available: command::is_command_available("gamemoderun"),
            new_name_change_state: NewNameChangeState::NoChange,
            icon,
            backend_handle,
            loader_versions_state: TypelessFrontendMetadataResult::Loading,
            _observe_minecraft_version_subscription: None,
            _minecraft_version_retry_task: Task::ready(()),
            _observe_loader_version_subscription: None,
            _loader_version_retry_task: Task::ready(()),
            _select_file_task: Task::ready(()),
            aurora_status: None,
            _aurora_status_task: Task::ready(()),
            recovery_report: None,
            recovery_busy: false,
            _recovery_task: Task::ready(()),
            _memory_save_task: Task::ready(()),
            _window_save_task: Task::ready(()),
            _wrapper_command_save_task: Task::ready(()),
            _jvm_flags_save_task: Task::ready(()),
        };
        page.update_minecraft_versions(window, cx);
        page.update_loader_versions(window, cx);
        page.refresh_aurora_status(window, cx);
        page
    }
}

impl InstanceSettingsSubpage {
    fn update_minecraft_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let minecraft_versions = FrontendMetadata::request(&self.data.metadata, MetadataRequest::MinecraftVersionManifest, cx);

        self._observe_minecraft_version_subscription = Some(cx.observe_in(&minecraft_versions, window, |page,minecraft_versions, window, cx| {
            page.process_minecraft_version_metadata(minecraft_versions, window, cx);
            cx.notify();
        }));
        self.process_minecraft_version_metadata(minecraft_versions, window, cx);
    }

    fn process_minecraft_version_metadata(&mut self, minecraft_versions: Entity<FrontendMetadataState>, window: &mut Window, cx: &mut Context<Self>) {
        self._minecraft_version_retry_task = Task::ready(());

        let result: FrontendMetadataResult<MinecraftVersionManifest> = minecraft_versions.read(cx).result();
        let versions = match &result {
            FrontendMetadataResult::Loading => {
                Vec::new()
            },
            FrontendMetadataResult::Error(_, alive) => {
                if let Some(alive) = alive.clone() {
                    self._minecraft_version_retry_task = cx.spawn_in(window, async move |page, cx| {
                        alive.await_notification().await;
                        _ = page.update_in(cx, |page, window, cx| {
                            page.update_minecraft_versions(window, cx);
                            cx.notify();
                        });
                    });
                }
                Vec::new()
            },
            FrontendMetadataResult::Loaded(manifest) => {
                manifest.versions.iter().map(|v| SharedString::from(v.id.as_str())).collect()
            },
        };
        self.version_state = result.as_typeless();

        let current_version = self.instance.read(cx).configuration.minecraft_version;

        self.version_select_state.update(cx, |dropdown, cx| {
            let mut to_select = None;

            if let Some(last_selected) = dropdown.selected_value().cloned()
                && versions.contains(&last_selected)
            {
                to_select = Some(last_selected);
            }

            if to_select.is_none()
                && versions.contains(&SharedString::new_static(current_version.as_str()))
            {
                to_select = Some(SharedString::new_static(current_version.as_str()));
            }

            dropdown.set_items(
                VersionList {
                    versions: versions.clone(),
                    matched_versions: versions,
                },
                window,
                cx,
            );

            if let Some(to_select) = to_select {
                dropdown.set_selected_value(&to_select, window, cx);
            }

            cx.notify();
        });
    }

    fn update_loader_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._observe_loader_version_subscription = None;
        self.loader_versions_state = TypelessFrontendMetadataResult::Loaded;
        self._loader_version_retry_task = Task::ready(());

        let latest_str = self.loader_version_latest_string;
        let loader_versions = match self.loader {
            Loader::Vanilla => {
                vec![""]
            },
            Loader::Fabric => {
                self.update_loader_versions_for_loader(MetadataRequest::FabricLoaderManifest, move |manifest: &FabricLoaderManifest| {
                    std::iter::once(latest_str)
                        .chain(manifest.0.iter().map(|s| s.version.as_str()))
                        .collect()
                }, window, cx)
            },
            Loader::Forge => {
                self.update_loader_versions_for_loader(MetadataRequest::ForgeMavenManifest, move |manifest: &ForgeMavenManifest| {
                    std::iter::once(latest_str)
                        .chain(manifest.0.iter().map(|s| s.as_str()))
                        .collect()
                }, window, cx)
            },
            Loader::NeoForge => {
                self.update_loader_versions_for_loader(MetadataRequest::NeoforgeMavenManifest, move |manifest: &NeoforgeMavenManifest| {
                    std::iter::once(latest_str)
                        .chain(manifest.0.iter().map(|s| s.as_str()))
                        .collect()
                }, window, cx)
            },
        };

        let preferred_loader_version = self.instance.read(cx).configuration.preferred_loader_version
            .map(|s| s.as_str())
            .unwrap_or(latest_str);
        self.loader_version_select_state.update(cx, move |select_state, cx| {
            select_state.set_items(SearchableVec::new(loader_versions), window, cx);
            select_state.set_selected_value(&preferred_loader_version, window, cx);
        });
    }

    fn update_loader_versions_for_loader<T>(
        &mut self,
        request: MetadataRequest,
        items_fn: impl Fn(&T) -> Vec<&'static str> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Vec<&'static str>
    where
        FrontendMetadataState: AsMetadataResult<T>,
    {
        let request = FrontendMetadata::request(&self.data.metadata, request, cx);

        let result: FrontendMetadataResult<T> = request.read(cx).result();
        let items = match &result {
            FrontendMetadataResult::Loading => vec![],
            FrontendMetadataResult::Loaded(manifest) => (items_fn)(&manifest),
            FrontendMetadataResult::Error(_, alive) => {
                if let Some(alive) = alive.clone() {
                    self._loader_version_retry_task = cx.spawn_in(window, async move |page, cx| {
                        alive.await_notification().await;
                        _ = page.update_in(cx, |page, window, cx| {
                            page.update_loader_versions(window, cx);
                            cx.notify();
                        });
                    });
                }
                vec![]
            },
        };
        self.loader_versions_state = result.as_typeless();
        self._observe_loader_version_subscription = Some(cx.observe_in(&request, window, move |page, _, window, cx| {
            page.update_loader_versions(window, cx);
        }));
        items
    }

    fn update_account_list(&mut self, accounts: Entity<AccountEntries>, window: &mut Window, cx: &mut Context<Self>) {
        let hide_usernames = InterfaceConfig::get(cx).hide_usernames;

        let list = accounts.read(cx).accounts
            .iter().map(|account| NamedDropdownItem {
                name: DropdownName::new(account.username(hide_usernames)),
                item: account.uuid,
            }).collect::<Vec<NamedDropdownItem<Uuid>>>();

        self.account_items.update(cx, move |items, cx| {
            items.set_items(NamedDropdown::new(list), window, cx);
        })
    }

    pub fn on_new_name_input(
        &mut self,
        state: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::Change = event {
            let new_name = state.read(cx).value();
            if new_name.is_empty() {
                self.new_name_change_state = NewNameChangeState::NoChange;
                return;
            }

            let instance = self.instance.read(cx);
            if instance.name == new_name {
                self.new_name_change_state = NewNameChangeState::NoChange;
                return;
            }

            if !crate::is_valid_instance_name(new_name.as_str()) {
                self.new_name_change_state = NewNameChangeState::InvalidName;
                return;
            }

            self.new_name_change_state = NewNameChangeState::Pending;
        }
    }

    pub fn on_minecraft_version_selected(
        &mut self,
        _state: Entity<SelectState<VersionList>>,
        event: &SelectEvent<VersionList>,
        _cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(value) = event;

        let Some(value) = value else {
            return;
        };

        self.backend_handle.send(MessageToBackend::SetInstanceMinecraftVersion {
            id: self.instance_id,
            version: value.as_str().into(),
        });
    }

    pub fn on_account_selected(
    	&mut self,
     	_state: Entity<SelectState<NamedDropdown<Uuid>>>,
     	event: &SelectEvent<NamedDropdown<Uuid>>,
       	_cx: &mut Context<Self>,
    ) {
	   	let SelectEvent::Confirm(value) = event;

		self.backend_handle.send(MessageToBackend::SetInstancePreferredAccount {
			id: self.instance_id,
			account: value.clone(),
		});
    }

    pub fn on_update_channel_selected(
        &mut self,
        _state: Entity<SelectState<NamedDropdown<UpdateChannel>>>,
        event: &SelectEvent<NamedDropdown<UpdateChannel>>,
        _cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(value) = event;

        let Some(update_channel) = value else {
            return;
        };

        self.backend_handle.send(MessageToBackend::SetInstanceUpdateChannel {
            id: self.instance_id,
            update_channel: *update_channel,
        });
    }

    pub fn on_loader_selected(
        &mut self,
        _state: &Entity<SelectState<Vec<&'static str>>>,
        event: &SelectEvent<Vec<&'static str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(value) = event;
        let Some(value) = value else {
            return;
        };

        let Some(loader) = Loader::from_name(value) else {
            return;
        };

        if self.loader != loader {
            self.loader = loader;
            self.backend_handle.send(MessageToBackend::SetInstanceLoader {
                id: self.instance_id,
                loader: self.loader,
            });
            self.update_loader_versions(window, cx);
            self.refresh_aurora_status(window, cx);
            cx.notify();
        }
    }

    pub fn on_loader_version_selected(
        &mut self,
        _state: Entity<SelectState<SearchableVec<&'static str>>>,
        event: &SelectEvent<SearchableVec<&'static str>>,
        _cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(value) = event;

        let value = if value == &Some(self.loader_version_latest_string) {
            None
        } else {
            value.clone()
        };

        self.backend_handle.send(MessageToBackend::SetInstancePreferredLoaderVersion {
            id: self.instance_id,
            loader_version: value,
        });
    }

    fn refresh_aurora_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loader != Loader::Fabric {
            self.aurora_status = None;
            self._aurora_status_task = Task::ready(());
            return;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::GetAuroraInstanceStatus {
            id: self.instance_id,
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

    fn inspect_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery_busy {
            return;
        }
        self.recovery_busy = true;
        self.recovery_report = None;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::InspectInstanceRecovery {
            id: self.instance_id,
            channel: tx,
        });
        self._recovery_task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.recovery_busy = false;
                match received {
                    Ok(Ok(report)) => this.recovery_report = Some(report),
                    Ok(Err(err)) => {
                        let note: Notification =
                            (NotificationType::Warning, SharedString::from(err.to_string())).into();
                        window.push_notification(note.autohide(true), cx);
                    },
                    Err(_) => crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx),
                }
                cx.notify();
            });
        });
    }

    fn all_instances_stopped(&self, cx: &App) -> bool {
        self.data.instances.read(cx).entries.values().all(|entry| entry.read(cx).status == InstanceStatus::NotRunning)
    }

    fn run_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery_busy || !self.all_instances_stopped(cx) {
            return;
        }
        self.recovery_busy = true;
        cx.notify();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::RunInstanceRecovery {
            id: self.instance_id,
            reset_metadata: true,
            clean_corrupt_shared_files: true,
            channel: tx,
        });
        self._recovery_task = cx.spawn_in(window, async move |this, cx| {
            let received = rx.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.recovery_busy = false;
                match received {
                    Ok(Ok(report)) => {
                        let size_str = if report.reclaimed_bytes < 1024 {
                            format!("{} B", report.reclaimed_bytes)
                        } else if report.reclaimed_bytes < 1024 * 1024 {
                            format!("{:.1} KiB", report.reclaimed_bytes as f64 / 1024.0)
                        } else {
                            format!("{:.2} MiB", report.reclaimed_bytes as f64 / (1024.0 * 1024.0))
                        };
                        let note: Notification = (
                            NotificationType::Success,
                            SharedString::from(t::aurora::recovery_done_toast(&size_str)),
                        )
                            .into();
                        window.push_notification(note.autohide(true), cx);
                        this.inspect_recovery(window, cx);
                    },
                    Ok(Err(err)) => {
                        let note: Notification =
                            (NotificationType::Warning, SharedString::from(err.to_string())).into();
                        window.push_notification(note.autohide(true), cx);
                        cx.notify();
                    },
                    Err(_) => {
                        crate::readiness::push_action_error(t::aurora::launcher_no_response(), window, cx);
                        cx.notify();
                    },
                }
            });
        });
    }

    fn render_recovery_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::aurora_ui::{components, tokens::{SPACE_1, SPACE_2}};

        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        let busy = self.recovery_busy;
        let stopped = self.all_instances_stopped(cx);

        let mut content = v_flex()
            .gap(SPACE_2)
            .child(div().text_xs().text_color(muted).child(t::aurora::recovery_help()))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_2)
                    .child(
                        Button::new("recovery_inspect")
                            .small()
                            .compact()
                            .icon(PandoraIcon::RefreshCcw)
                            .label(t::aurora::recovery_inspect())
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| this.inspect_recovery(window, cx))),
                    )
                    .child(
                        Button::new("recovery_repair")
                            .small()
                            .compact()
                            .label(t::aurora::recovery_repair())
                            .disabled(busy || !stopped)
                            .when(!stopped, |button| button.tooltip("Close all Minecraft instances before repairing the shared game files."))
                            .on_click(cx.listener(|this, _, window, cx| this.run_recovery(window, cx))),
                    ),
            );

        if let Some(report) = &self.recovery_report {
            let size_str = if report.total_bytes < 1024 * 1024 {
                format!("{:.1} KiB", report.total_bytes as f64 / 1024.0)
            } else if report.total_bytes < 1024 * 1024 * 1024 {
                format!("{:.2} MiB", report.total_bytes as f64 / (1024.0 * 1024.0))
            } else {
                format!("{:.2} GiB", report.total_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
            };
            let has_issues = !report.corrupt_mod_jars.is_empty()
                || report.stale_temp_entries > 0
                || !report.warnings.is_empty();
            let mut box_el = components::well(cx).flex().flex_col().p(SPACE_2).gap(SPACE_1);
            if !has_issues {
                box_el = box_el.child(div().text_xs().child(t::aurora::recovery_healthy(&size_str)));
            } else {
                if !report.corrupt_mod_jars.is_empty() {
                    let names = report
                        .corrupt_mod_jars
                        .iter()
                        .map(|s| s.as_ref())
                        .collect::<Vec<_>>()
                        .join(", ");
                    box_el = box_el.child(
                        div()
                            .text_xs()
                            .text_color(warning)
                            .child(t::aurora::recovery_corrupt_mods(&names)),
                    );
                }
                if report.stale_temp_entries > 0 {
                    box_el = box_el.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(t::aurora::recovery_stale_temp(&report.stale_temp_entries.to_string())),
                    );
                }
                for w in &report.warnings {
                    box_el = box_el.child(div().text_xs().text_color(warning).child(w.to_string()));
                }
            }
            content = content.child(box_el);
        }

        crate::labelled(t::aurora::recovery_section(), content)
    }

    fn render_aurora_mods(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::aurora_ui::{components, tokens::{SPACE_1, SPACE_2}};

        if self.loader != Loader::Fabric {
            return None;
        }
        let Some(status) = &self.aurora_status else {
            return Some(crate::labelled(
                t::aurora::mods_section(),
                div().text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::aurora_status_loading()),
            ).into_any_element());
        };
        let mods_locked = self.instance.read(cx).status != InstanceStatus::NotRunning;
        let muted = cx.theme().muted_foreground;
        let instance_id = self.instance_id;

        let client_row = match status.client_installed.as_ref() {
            Some(installed) if installed.enabled => h_flex()
                .gap(SPACE_2)
                .items_center()
                .child(components::chip(
                    format!("{} {}", t::aurora::client_name(), installed.version.trim_start_matches('v')),
                    true,
                    cx,
                ))
                .into_any_element(),
            Some(installed) => {
                let file_name = installed.file_name.clone();
                let backend = self.backend_handle.clone();
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .flex_wrap()
                    .child(div().text_sm().text_color(muted).child(t::aurora::product_disabled(
                        t::aurora::client_name(),
                        installed.version.trim_start_matches('v'),
                    )))
                    .child(
                        Button::new("enable_aurora_client")
                            .small()
                            .compact()
                            .label(t::aurora::enable())
                            .disabled(mods_locked)
                            .on_click(move |_, _, _| {
                                backend.send(MessageToBackend::SetModsEnabledByFilename {
                                    id: instance_id,
                                    file_names: vec![file_name.clone()],
                                    enabled: true,
                                });
                            }),
                    )
                    .into_any_element()
            },
            None => {
                let backend = self.backend_handle.clone();
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .flex_wrap()
                    .child(
                        Button::new("add_aurora_client")
                            .min_w(rems(11.5))
                            .small()
                            .icon(PandoraIcon::Plus)
                            .label(t::aurora::add_client())
                            .disabled(mods_locked)
                            .on_click(move |_, window, cx| {
                                crate::modals::add_aurora::open_add_aurora_product(
                                    instance_id,
                                    AuroraProduct::Client,
                                    backend.clone(),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(div().text_xs().text_color(muted).child(t::aurora::aurora_not_installed()))
                    .into_any_element()
            },
        };

        let ephemera_row = match status.ephemera_installed.as_ref() {
            Some(installed) if installed.enabled => h_flex()
                .gap(SPACE_2)
                .items_center()
                .child(components::chip(
                    format!("{} {}", t::aurora::ephemera_name(), installed.version.trim_start_matches('v')),
                    true,
                    cx,
                ))
                .into_any_element(),
            Some(installed) => {
                let file_name = installed.file_name.clone();
                let renderer_conflicts = status.renderer_conflicts.clone();
                let backend = self.backend_handle.clone();
                h_flex()
                    .gap(SPACE_2)
                    .items_center()
                    .flex_wrap()
                    .child(div().text_sm().text_color(muted).child(t::aurora::product_disabled(
                        t::aurora::ephemera_name(),
                        installed.version.trim_start_matches('v'),
                    )))
                    .child(
                        Button::new("enable_ephemera")
                            .small()
                            .compact()
                            .label(t::aurora::enable())
                            .disabled(mods_locked)
                            .on_click(move |_, window, cx| {
                                if renderer_conflicts.is_empty() {
                                    backend.send(MessageToBackend::SetModsEnabledByFilename {
                                        id: instance_id,
                                        file_names: vec![file_name.clone()],
                                        enabled: true,
                                    });
                                } else {
                                    crate::modals::add_aurora::open_enable_ephemera_conflict_dialog(
                                        instance_id,
                                        file_name.clone(),
                                        renderer_conflicts.clone(),
                                        backend.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .into_any_element()
            },
            None => {
                let backend = self.backend_handle.clone();
                let mut col = v_flex().w_full().gap(SPACE_1).items_start().child(
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .flex_wrap()
                        .child(
                            Button::new("add_ephemera")
                                .min_w(rems(11.5))
                                .small()
                                .icon(PandoraIcon::Plus)
                                .label(t::aurora::add_ephemera())
                                .disabled(mods_locked)
                                .on_click(move |_, window, cx| {
                                    crate::modals::add_aurora::open_add_aurora_product(
                                        instance_id,
                                        AuroraProduct::Ephemera,
                                        backend.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                        .child(div().text_xs().text_color(muted).child(t::aurora::aurora_not_installed())),
                );
                if !status.renderer_conflicts.is_empty() {
                    let mut names = Vec::new();
                    for conflict in &status.renderer_conflicts {
                        if !names.iter().any(|n: &String| n == conflict.display_name.as_ref()) {
                            names.push(conflict.display_name.to_string());
                        }
                    }
                    col = col.child(components::warning_callout(
                        PandoraIcon::TriangleAlert,
                        t::aurora::ephemera_conflict_hint(&names.join(", ")),
                        cx,
                    ));
                }
                col.into_any_element()
            },
        };

        let mut section = v_flex().w_full().gap(SPACE_2).items_start().child(client_row).child(ephemera_row);
        if let Some(banner) = crate::modals::add_aurora::render_conflict_banners(
            instance_id, status, &self.backend_handle, mods_locked, cx,
        ) {
            section = section.child(banner);
        }
        let weak = cx.entity().downgrade();
        let on_done: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync> = Arc::new(move |window, cx| {
            let _ = weak.update(cx, |page, cx| page.refresh_aurora_status(window, cx));
        });
        if let Some(rollback) = crate::modals::add_aurora::render_rollback_banners(
            instance_id,
            status,
            &self.backend_handle,
            on_done,
            mods_locked,
            cx,
        ) {
            section = section.child(rollback);
        }

        Some(crate::labelled(t::aurora::mods_section(), section).into_any_element())
    }

    pub fn on_memory_step(
        &mut self,
        state: &Entity<InputState>,
        event: &NumberInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            NumberInputEvent::Step(step_action) => match step_action {
                gpui_component::input::StepAction::Decrement => {
                    if let Ok(mut value) = state.read(cx).value().parse::<u32>() {
                        value = value.saturating_div(256).saturating_sub(1).saturating_mul(256).max(128);
                        state.update(cx, |input, cx| {
                            input.set_value(value.to_string(), window, cx);
                        })
                    }
                },
                gpui_component::input::StepAction::Increment => {
                    if let Ok(mut value) = state.read(cx).value().parse::<u32>() {
                        value = value.saturating_div(256).saturating_add(1).saturating_mul(256).max(128);
                        state.update(cx, |input, cx| {
                            input.set_value(value.to_string(), window, cx);
                        })
                    }
                },
            },
        }
    }

    pub fn on_memory_changed(
        &mut self,
        _: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self._memory_save_task = cx.spawn(async move |page, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let _ = page.update(cx, |page, cx| {
                        page.backend_handle.send(MessageToBackend::SetInstanceMemory {
                            id: page.instance_id,
                            memory: page.get_memory_configuration(cx),
                        });
                    });
                });
                cx.notify();
            },
            InputEvent::Blur | InputEvent::PressEnter { .. } => {
                self._memory_save_task = Task::ready(());
                self.backend_handle.send(MessageToBackend::SetInstanceMemory {
                    id: self.instance_id,
                    memory: self.get_memory_configuration(cx),
                });
                cx.notify();
            },
            _ => {},
        }
    }

    pub fn on_window_size_changed(&mut self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                self._window_save_task = cx.spawn(async move |page, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let _ = page.update(cx, |page, cx| {
                        page.send_window_configuration(cx);
                    });
                });
            },
            InputEvent::Blur | InputEvent::PressEnter { .. } => {
                self._window_save_task = Task::ready(());
                self.send_window_configuration(cx);
            },
            _ => {},
        }
    }

    fn send_window_configuration(&self, cx: &App) {
        let dimension = |state: &Entity<InputState>| state.read(cx).value().trim().parse::<u32>().ok();
        self.backend_handle.send(MessageToBackend::SetInstanceWindow {
            id: self.instance_id,
            window: InstanceWindowConfiguration {
                width: dimension(&self.window_width_input_state),
                height: dimension(&self.window_height_input_state),
                fullscreen: self.window_fullscreen,
            },
        });
    }

    /// The memory size suggested for this machine and the chosen mode, in MiB.
    fn memory_advice(&self) -> Option<u32> {
        let host = self.host_memory?;
        aurora::performance::recommend_heap(host, self.performance_mode.heap_target_mib(), std::env::consts::ARCH)
    }

    /// Turns the memory override on with the suggested maximum.
    fn apply_memory_advice(&mut self, advice: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.memory_override_enabled = true;
        let min = self.memory_min_input_state.read(cx).value().parse::<u32>().ok();
        if min.is_none_or(|min| min > advice) {
            self.memory_min_input_state.update(cx, |input, cx| {
                input.set_value(InstanceMemoryConfiguration::DEFAULT_MIN.min(advice).to_string(), window, cx)
            });
        }
        self.memory_max_input_state.update(cx, |input, cx| input.set_value(advice.to_string(), window, cx));
        self.backend_handle.send(MessageToBackend::SetInstanceMemory {
            id: self.instance_id,
            memory: self.get_memory_configuration(cx),
        });
        cx.notify();
    }

    fn render_performance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::aurora_ui::{components, tokens::SPACE_2};

        let mut modes = components::tab_strip(cx);
        for mode in PerformanceMode::ALL {
            let label = match mode {
                PerformanceMode::Efficient => t::aurora::performance_efficient(),
                PerformanceMode::Balanced => t::aurora::performance_balanced(),
                PerformanceMode::Performance => t::aurora::performance_performance(),
            };
            let id = SharedString::from(format!("performance-{mode:?}"));
            modes = modes.child(
                components::tab(id, label, mode == self.performance_mode, cx).on_click(cx.listener(
                    move |page, _, _, cx| {
                        if page.performance_mode != mode {
                            page.performance_mode = mode;
                            page.host_memory = aurora::performance::host_memory();
                            page.backend_handle.send(MessageToBackend::SetInstancePerformanceMode {
                                id: page.instance_id,
                                mode,
                            });
                            cx.notify();
                        }
                    },
                )),
            );
        }
        let defaults = cx.global::<crate::entity::JavaLaunchDefaults>();
        let manual_gc = defaults.manual_gc || (self.jvm_flags_enabled && self.custom_gc_options);
        let has_ephemera = self
            .aurora_status
            .as_ref()
            .and_then(|status| status.ephemera_installed.as_ref())
            .is_some_and(|ephemera| ephemera.enabled);
        let help = match self.performance_mode {
            PerformanceMode::Efficient => t::aurora::performance_efficient_help(),
            PerformanceMode::Balanced if has_ephemera && !manual_gc && !self.jvm_binary_enabled => {
                t::aurora::performance_balanced_ephemera_help()
            },
            PerformanceMode::Balanced => t::aurora::performance_balanced_help(),
            PerformanceMode::Performance if manual_gc => {
                t::aurora::performance_manual_gc()
            }
            PerformanceMode::Performance => t::aurora::performance_performance_help(),
        };
        let muted = cx.theme().muted_foreground;
        let advice = match self.memory_advice() {
            _ if defaults.manual_heap || (self.jvm_flags_enabled && self.jvm_overrides_heap) => {
                div().text_sm().text_color(muted).child(t::aurora::memory_advice_custom()).into_any_element()
            },
            Some(advice) => {
                let memory = self.get_memory_configuration(cx);
                let applied = memory.enabled && memory.max == advice && memory.min <= advice;
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_2)
                    .child(div().text_sm().child(t::aurora::memory_advice(&advice.to_string())))
                    .when(!applied, |row| {
                        row.child(
                            Button::new("apply_memory_advice")
                                .small()
                                .label(t::aurora::memory_advice_apply())
                                .on_click(cx.listener(move |page, _, window, cx| {
                                    page.apply_memory_advice(advice, window, cx)
                                })),
                        )
                    })
                    .into_any_element()
            },
            None => div().text_sm().text_color(muted).child(t::aurora::memory_advice_none()).into_any_element(),
        };

        let workers = defaults.worker_count(self.jvm_flags_enabled && self.custom_worker_options);
        crate::labelled(
            t::aurora::performance(),
            v_flex()
                .gap(SPACE_2)
                .child(h_flex().child(modes))
                .child(div().text_sm().text_color(muted).child(help))
                .child(advice)
                .child(
                    Switch::new("reduce-java-workers")
                        .label_leading()
                        .label(t::aurora::reduce_java_workers())
                        .checked(self.reduce_java_workers)
                        .disabled(workers.is_err() && !self.reduce_java_workers)
                        .on_click(cx.listener(|page, enabled, _, cx| {
                            page.reduce_java_workers = *enabled;
                            page.backend_handle.send(MessageToBackend::SetInstanceReduceJavaWorkers {
                                id: page.instance_id,
                                enabled: *enabled,
                            });
                            cx.notify();
                        })),
                )
                .child(div().text_sm().text_color(muted).child(match workers {
                    Ok(count) => t::aurora::reduce_java_workers_help(&count.to_string()).to_string(),
                    Err(reason) => reason.to_string(),
                })),
        )
    }

    fn render_game_window(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::aurora_ui::tokens::{FIELD_SM, SPACE_2};

        let muted = cx.theme().muted_foreground;
        let dimension = |label, input: &Entity<InputState>| {
            v_flex()
                .gap(crate::aurora_ui::tokens::SPACE_1)
                .w(FIELD_SM)
                .child(div().text_sm().child(label))
                .child(Input::new(input).small())
        };
        crate::labelled(
            t::aurora::window(),
            v_flex()
                .gap(SPACE_2)
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(SPACE_2)
                        .child(dimension(t::aurora::window_width(), &self.window_width_input_state))
                        .child(dimension(t::aurora::window_height(), &self.window_height_input_state)),
                )
                .child(div().text_sm().text_color(muted).child(t::aurora::window_help()))
                .child(
                    Switch::new("window_fullscreen")
                        .label_leading()
                        .label(t::aurora::window_fullscreen())
                        .checked(self.window_fullscreen)
                        .on_click(cx.listener(|page, value, _, cx| {
                            if page.window_fullscreen != *value {
                                page.window_fullscreen = *value;
                                page.send_window_configuration(cx);
                                cx.notify();
                            }
                        })),
                ),
        )
    }

    fn get_memory_configuration(&self, cx: &App) -> InstanceMemoryConfiguration {
        let min = self.memory_min_input_state.read(cx).value().parse::<u32>().unwrap_or(0);
        let max = self.memory_max_input_state.read(cx).value().parse::<u32>().unwrap_or(0);

        InstanceMemoryConfiguration {
            enabled: self.memory_override_enabled,
            min,
            max
        }
    }

    pub fn on_wrapper_command_changed(
        &mut self,
        _: Entity<TextareaState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self._wrapper_command_save_task = cx.spawn(async move |page, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let _ = page.update(cx, |page, cx| {
                        page.backend_handle.send(MessageToBackend::SetInstanceWrapperCommand {
                            id: page.instance_id,
                            wrapper_command: page.get_wrapper_command_configuration(cx),
                        });
                    });
                });
                cx.notify();
            },
            InputEvent::Blur => {
                self._wrapper_command_save_task = Task::ready(());
                self.backend_handle.send(MessageToBackend::SetInstanceWrapperCommand {
                    id: self.instance_id,
                    wrapper_command: self.get_wrapper_command_configuration(cx),
                });
            },
            _ => {},
        }
    }

    fn get_wrapper_command_configuration(&self, cx: &App) -> InstanceWrapperCommandConfiguration {
        let flags = self.wrapper_command_input_state.read(cx).value();

        InstanceWrapperCommandConfiguration {
            enabled: self.wrapper_command_enabled,
            flags: flags.into(),
        }
    }

    pub fn on_jvm_flags_changed(
        &mut self,
        _: Entity<TextareaState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let flags = self.jvm_flags_input_state.read(cx).value();
                self.jvm_overrides_heap = aurora::performance::overrides_heap_maximum(&flags);
                self.custom_worker_options = aurora::performance::custom_worker_options(&flags);
                self.custom_gc_options = aurora::performance::custom_gc_options(&flags);
                self._jvm_flags_save_task = cx.spawn(async move |page, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let _ = page.update(cx, |page, cx| {
                        page.backend_handle.send(MessageToBackend::SetInstanceJvmFlags {
                            id: page.instance_id,
                            jvm_flags: page.get_jvm_flags_configuration(cx),
                        });
                    });
                });
                cx.notify();
            },
            InputEvent::Blur => {
                self._jvm_flags_save_task = Task::ready(());
                self.backend_handle.send(MessageToBackend::SetInstanceJvmFlags {
                    id: self.instance_id,
                    jvm_flags: self.get_jvm_flags_configuration(cx),
                });
            },
            _ => {},
        }
    }

    fn get_jvm_flags_configuration(&self, cx: &App) -> InstanceJvmFlagsConfiguration {
        let flags = self.jvm_flags_input_state.read(cx).value();

        InstanceJvmFlagsConfiguration {
            enabled: self.jvm_flags_enabled,
            flags: flags.into(),
        }
    }

    fn get_jvm_binary_configuration(&self) -> InstanceJvmBinaryConfiguration {
        InstanceJvmBinaryConfiguration {
            enabled: self.jvm_binary_enabled,
            path: self.jvm_binary_path.as_ref().map(PathLabel::path),
        }
    }

    fn get_system_libraries_configuration(&self) -> InstanceSystemLibrariesConfiguration {
        InstanceSystemLibrariesConfiguration {
            override_glfw: self.override_glfw_enabled,
            glfw: Self::create_lwjgl_library_path(&self.override_glfw_path.as_ref().map(PathLabel::path), &*AUTO_LIBRARY_PATH_GLFW),
            override_openal: self.override_openal_enabled,
            openal: Self::create_lwjgl_library_path(&self.override_openal_path.as_ref().map(PathLabel::path), &*AUTO_LIBRARY_PATH_OPENAL),
        }
    }

    fn create_lwjgl_library_path(path: &Option<Arc<Path>>, auto: &Option<Arc<Path>>) -> LwjglLibraryPath {
        if let Some(path) = path {
            if let Some(auto) = auto && path == auto {
                LwjglLibraryPath::AutoPreferred(path.clone())
            } else {
                LwjglLibraryPath::Explicit(path.clone())
            }
        } else {
            LwjglLibraryPath::Auto
        }
    }

    #[cfg(target_os = "linux")]
    fn get_linux_wrapper_configuration(&self) -> InstanceLinuxWrapperConfiguration {
        InstanceLinuxWrapperConfiguration {
            use_mangohud: self.use_mangohud,
            use_gamemode: self.use_gamemode,
            use_discrete_gpu: self.use_discrete_gpu,
            disable_gl_threaded_optimizations: self.disable_gl_threaded_optimizations
        }
    }

    pub fn select_file(&mut self, message: &'static str, handle: impl FnOnce(&mut Self, Option<Arc<Path>>) + 'static, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(message.into())
        });

        let this_entity = cx.entity();
        self._select_file_task = window.spawn(cx, async move |cx| {
            let Ok(result) = receiver.await else {
                return;
            };
            _ = cx.update_window_entity(&this_entity, move |this, window, cx| {
                match result {
                    Ok(Some(paths)) => {
                        (handle)(this, paths.first().map(|v| v.as_path().into()));
                        cx.notify();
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
    }
}

impl Render for InstanceSettingsSubpage {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {

        let memory_override_enabled = self.memory_override_enabled;
        let wrapper_command_enabled = self.wrapper_command_enabled;
        let jvm_flags_enabled = self.jvm_flags_enabled;
        let jvm_binary_enabled = self.jvm_binary_enabled;

        let icon_element: Option<AnyElement> = self
            .icon
            .clone()
            .map(|icon| crate::ui::icon_choice_preview(&icon, crate::aurora_ui::tokens::ICON_ROW, cx));

        let mut basic_content = div()
            .grid()
            .grid_cols(2)
            .gap_x(SPACE_6)
            .gap_y(SPACE_4)
            .w_full()
            .child(crate::labelled(
                t::instance::instance_name(),
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.new_name_input_state)))
                    .when(self.new_name_change_state != NewNameChangeState::NoChange, |this| {
                        if self.new_name_change_state == NewNameChangeState::InvalidName {
                            this.child(t::instance::invalid_name())
                        } else {
                            this.child(Button::new("setname").label(t::common::update()).on_click({
                                let instance = self.instance.clone();
                                let backend_handle = self.backend_handle.clone();
                                let new_name = self.new_name_input_state.read(cx).value();
                                move |_, _, cx| {
                                    let instance = instance.read(cx);
                                    let id = instance.id;
                                    backend_handle.send(MessageToBackend::RenameInstance {
                                        id,
                                        name: new_name.as_str().into(),
                                    });
                                }
                            }))
                        }
                    })
                )
            )
            .child(crate::labelled(
                t::common::icon(),
                {
                    let mut row = h_flex().gap_2()
                        .child(Button::new("icon").icon(crate::icon::PandoraIcon::Image).label(t::aurora::change_icon()).on_click({
                            let entity = cx.entity();
                            move |_, window, cx| {
                                let entity = entity.clone();
                                crate::modals::select_icon::open_select_icon(Box::new(move |icon, cx| {
                                    cx.update_entity(&entity, |this, _| {
                                        this.icon = icon.clone();
                                        this.backend_handle.send(MessageToBackend::SetInstanceIcon {
                                            id: this.instance_id,
                                            icon,
                                        });
                                    });
                                }), window, cx);
                            }
                        }));
                    if let Some(el) = icon_element {
                        row = row.child(el);
                    }
                    row
                }
            ));

        let mut version_content = v_flex().gap_2();

        match self.version_state {
            TypelessFrontendMetadataResult::Loading => {
                version_content = version_content.child(Skeleton::new().w_full().min_h_8().max_h_8().rounded_md());
            },
            TypelessFrontendMetadataResult::Loaded => {
                version_content = version_content.child(
                    Select::new(&self.version_select_state).search_placeholder(t::common::search()).w_full()
                );
            },
            TypelessFrontendMetadataResult::Error(ref error, ..) => {
                version_content = version_content.child(format!("{}: {}", t::instance::versions_loading::error(), error))
            },
        }

        version_content = version_content.child(
            Select::new(&self.loader_select_state)
                .title_prefix(format!("{}: ", t::instance::modloader()))
                .search_placeholder(t::common::search())
                .w_full()
        );

        if self.loader != Loader::Vanilla {
            match self.loader_versions_state {
                TypelessFrontendMetadataResult::Loading => {
                    version_content = version_content.child(Skeleton::new().w_full().min_h_8().max_h_8().rounded_md())
                },
                TypelessFrontendMetadataResult::Loaded => {
                    version_content = version_content.child(
                        Select::new(&self.loader_version_select_state).search_placeholder(t::common::search()).title_prefix(match self.loader {
                            Loader::Fabric => format!("{}: ", t::instance::loader_version(t::modrinth::category::fabric())),
                            Loader::Forge => format!("{}: ", t::instance::loader_version(t::modrinth::category::forge())),
                            Loader::NeoForge => format!("{}: ", t::instance::loader_version(t::modrinth::category::neoforge())),
                            Loader::Vanilla => format!("{}: ", t::instance::loader_version(t::instance::loader())),
                        }).w_full()
                    )
                },
                TypelessFrontendMetadataResult::Error(ref error, ..) => {
                    version_content = version_content.child(format!("{}: {}", t::instance::versions_loading::possible_loader_error(), error))
                },
            }
        }

        basic_content = basic_content
            .child(crate::labelled(
                t::instance::version(),
                version_content,
            ))
            .when_some(self.render_aurora_mods(cx), |this, section| this.child(section))
            .child(crate::labelled(
                t::instance::update_channel::label(),
                Select::new(&self.update_channel_select_state).w_full()
            ))
            .child(crate::labelled(
                t::account::override_account(),
                h_flex()
                .gap_2()
                .child(Select::new(&self.account_items).placeholder(t::common::no_override()).search_placeholder(t::common::search()).cleanable(true))
            ))
            .child(div().pt(crate::aurora_ui::tokens::SPACE_2).child(
                // Stated positively: on means this instance takes part in syncing.
                Switch::new("syncing").label_leading().label(t::aurora::sync_this_instance()).checked(!self.disable_file_syncing).on_click(cx.listener(|page, value: &bool, _, _| {
                    page.disable_file_syncing = !*value;
                    page.backend_handle.send(MessageToBackend::SetInstanceDisableFileSyncing {
                        id: page.instance_id,
                        disable_file_syncing: !*value
                    });
                }))
            ))
            .child(div().pt(crate::aurora_ui::tokens::SPACE_2).child(
                v_flex().gap(crate::aurora_ui::tokens::SPACE_1).child(Switch::new("sandbox")
                    .label_leading()
                    .label(t::instance::security::sandbox())
                    .disabled(!self.sandbox && !self.sandbox_available)
                    .tooltip(if self.sandbox_available {
                        t::instance::security::sandbox::tooltip()
                    } else {
                        t::instance::security::sandbox::not_available()
                    })
                    .checked(self.sandbox)
                    .on_click(cx.listener(|page, value, _, _| {
                    page.sandbox = *value;
                    page.backend_handle.send(MessageToBackend::SetInstanceSandboxing {
                        id: page.instance_id,
                        sandbox: *value
                    });
                })))
                .child(div().text_sm().text_color(cx.theme().muted_foreground).child(if self.sandbox_available {
                    t::instance::security::sandbox::tooltip()
                } else {
                    t::instance::security::sandbox::not_available()
                }))
            ));

        let runtime_content = div()
            .grid()
            .grid_cols(2)
            .gap_x(SPACE_6)
            .gap_y(SPACE_3)
            .w_full()
            .child(self.render_performance(cx))
            .child(v_flex()
                .gap_1()
                .child(Switch::new("memory").label_leading().label(t::instance::memory()).checked(memory_override_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.memory_override_enabled != *value {
                        page.memory_override_enabled = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceMemory {
                            id: page.instance_id,
                            memory: page.get_memory_configuration(cx)
                        });
                        cx.notify();
                    }
                })))
                .child(v_flex()
                    .gap_1()
                    .opacity(if memory_override_enabled { 1.0 } else { 0.7 })
                    .child(h_flex()
                        .gap(SPACE_3)
                        .child(div().w(rems(4.5)).text_sm().child(t::aurora::memory_minimum()))
                        .child(div().w(rems(14.0)).child(NumberInput::new(&self.memory_min_input_state).small().suffix(t::common::size::mib()).disabled(!memory_override_enabled))))
                    .child(h_flex()
                        .gap(SPACE_3)
                        .child(div().w(rems(4.5)).text_sm().child(t::aurora::memory_maximum()))
                        .child(div().w(rems(14.0)).child(NumberInput::new(&self.memory_max_input_state).small().suffix(t::common::size::mib()).disabled(!memory_override_enabled))))
                )
            )
            .child(self.render_game_window(cx))
            .child(v_flex()
                .gap_1()
                .child(Switch::new("jvm_flags").label_leading().label(t::instance::jvm_flags()).checked(jvm_flags_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.jvm_flags_enabled != *value {
                        page.jvm_flags_enabled = *value;
                        page.host_memory = aurora::performance::host_memory();
                        page.backend_handle.send(MessageToBackend::SetInstanceJvmFlags {
                            id: page.instance_id,
                            jvm_flags: page.get_jvm_flags_configuration(cx)
                        });
                        cx.notify();
                    }
                })))
                .child(div().opacity(if jvm_flags_enabled { 1.0 } else { 0.7 }).child(Textarea::new(&self.jvm_flags_input_state).disabled(!jvm_flags_enabled)))
                .when_some(
                    jvm_flags_enabled
                        .then(|| aurora::args::split_command_args(&self.jvm_flags_input_state.read(cx).value()).err())
                        .flatten(),
                    |el, err| el.child(div().text_xs().text_color(cx.theme().warning).child(err.to_string())),
                )
            )
            .child(v_flex()
                .gap_1()
                .child(Switch::new("jvm_binary").label_leading().label(t::instance::jvm_binary()).checked(jvm_binary_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.jvm_binary_enabled != *value {
                        page.jvm_binary_enabled = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceJvmBinary {
                            id: page.instance_id,
                            jvm_binary: page.get_jvm_binary_configuration()
                        });
                        cx.notify();
                    }
                })))
                .child(PathLabel::button_opt(&self.jvm_binary_path, "select_jvm_binary").disabled(!jvm_binary_enabled).on_click(cx.listener(|this, _, window, cx| {
                    this.select_file(t::instance::select_jvm_binary(), |this, path| {
                        this.jvm_binary_path = path.map(|path| PathLabel::new(path, false));
                        this.backend_handle.send(MessageToBackend::SetInstanceJvmBinary {
                            id: this.instance_id,
                            jvm_binary: this.get_jvm_binary_configuration()
                        });
                    }, window, cx);
                })))
            )
            .child(v_flex()
                .gap_1()
                .child(Switch::new("system_glfw").label_leading().label(t::instance::glfw_lib()).checked(self.override_glfw_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.override_glfw_enabled != *value {
                        page.override_glfw_enabled = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceSystemLibraries {
                            id: page.instance_id,
                            system_libraries: page.get_system_libraries_configuration()
                        });
                        cx.notify();
                    }
                })))
                .child(PathLabel::button_opt(&self.override_glfw_path, "select_glfw").disabled(!self.override_glfw_enabled).on_click(cx.listener(|this, _, window, cx| {
                    this.select_file(t::instance::select_glfw_lib(), |this, path| {
                        this.override_glfw_path = path.map(|path| PathLabel::new(path, false));
                        this.backend_handle.send(MessageToBackend::SetInstanceSystemLibraries {
                            id: this.instance_id,
                            system_libraries: this.get_system_libraries_configuration()
                        });
                    }, window, cx);
                })))
            ).child(v_flex()
                .gap_1()
                .child(Switch::new("system_openal").label_leading().label(t::instance::openal_lib()).checked(self.override_openal_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.override_openal_enabled != *value {
                        page.override_openal_enabled = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceSystemLibraries {
                            id: page.instance_id,
                            system_libraries: page.get_system_libraries_configuration()
                        });
                        cx.notify();

                    }
                })))
                .child(PathLabel::button_opt(&self.override_openal_path, "select_openal").disabled(!self.override_openal_enabled).on_click(cx.listener(|this, _, window, cx| {
                    this.select_file(t::instance::select_openal_lib(), |this, path| {
                        this.override_openal_path = path.map(|path| PathLabel::new(path, false));
                        this.backend_handle.send(MessageToBackend::SetInstanceSystemLibraries {
                            id: this.instance_id,
                            system_libraries: this.get_system_libraries_configuration()
                        });
                    }, window, cx);
                })))
            ).child(v_flex()
                .gap_1()
                .child(Switch::new("wrapper_command").label_leading().label(t::instance::wrapper_command()).checked(wrapper_command_enabled).on_click(cx.listener(|page, value, _, cx| {
                    if page.wrapper_command_enabled != *value {
                        page.wrapper_command_enabled = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceWrapperCommand {
                            id: page.instance_id,
                            wrapper_command: page.get_wrapper_command_configuration(cx)
                        });
                        cx.notify();
                    }
                })))
                .child(div().opacity(if wrapper_command_enabled { 1.0 } else { 0.7 }).child(Textarea::new(&self.wrapper_command_input_state).disabled(!wrapper_command_enabled)))
                .when_some(
                    wrapper_command_enabled
                        .then(|| aurora::args::split_command_args(&self.wrapper_command_input_state.read(cx).value()).err())
                        .flatten(),
                    |el, err| el.child(div().text_xs().text_color(cx.theme().warning).child(err.to_string())),
                )
            );

        #[cfg(target_os = "linux")]
        let runtime_content = runtime_content.child(v_flex()
            .gap_1()
            .child(t::instance::linux::label())
            .child(Switch::new("use_mangohud")
                .label_leading()
                .label(t::instance::linux::use_mangohud())
                .checked(self.use_mangohud && self.mangohud_available)
                .disabled(!self.mangohud_available)
                .on_click(cx.listener(|page, value, _, cx| {
                    if page.use_mangohud != *value {
                        page.use_mangohud = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceLinuxWrapper {
                            id: page.instance_id,
                            linux_wrapper: page.get_linux_wrapper_configuration()
                        });
                        cx.notify();
                    }
                })))
            .child(Switch::new("use_gamemode")
                .label_leading()
                .label(t::instance::linux::use_gamemode())
                .checked(self.use_gamemode && self.gamemode_available)
                .disabled(!self.gamemode_available)
                .on_click(cx.listener(|page, value, _, cx| {
                    if page.use_gamemode != *value {
                        page.use_gamemode = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceLinuxWrapper {
                            id: page.instance_id,
                            linux_wrapper: page.get_linux_wrapper_configuration()
                        });
                        cx.notify();
                    }
                })))
            .child(Switch::new("use_discrete_gpu")
                .label(t::instance::linux::use_discrete_gpu())
                .checked(self.use_discrete_gpu)
                .on_click(cx.listener(|page, value, _, cx| {
                    if page.use_discrete_gpu != *value {
                        page.use_discrete_gpu = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceLinuxWrapper {
                            id: page.instance_id,
                            linux_wrapper: page.get_linux_wrapper_configuration()
                        });
                        cx.notify();
                    }
                })))
            .child(Switch::new("disable_gl_threaded_optimizations")
                .label(t::instance::linux::disable_gl_threaded_optimizations())
                .checked(self.disable_gl_threaded_optimizations)
                .on_click(cx.listener(|page, value, _, cx| {
                    if page.disable_gl_threaded_optimizations != *value {
                        page.disable_gl_threaded_optimizations = *value;
                        page.backend_handle.send(MessageToBackend::SetInstanceLinuxWrapper {
                            id: page.instance_id,
                            linux_wrapper: page.get_linux_wrapper_configuration()
                        });
                        cx.notify();
                    }
                })))
        );

        let actions_content = div()
            .grid()
            .grid_cols(2)
            .gap_x(SPACE_6)
            .gap_y(SPACE_3)
            .w_full()
            .child(crate::labelled(
                t::instance::folder(),
                self.instance_root_label.button("relocate").on_click({
                    let instance = self.instance.clone();
                    let backend_handle = self.backend_handle.clone();
                    move |_: &ClickEvent, _, cx| {
                        let instance = instance.read(cx);
                        let id = instance.id;

                        let receiver = cx.prompt_for_paths(PathPromptOptions {
                            files: false,
                            directories: true,
                            multiple: false,
                            prompt: Some(t::instance::select_empty_directory().into()),
                        });
                        let backend_handle = backend_handle.clone();
                        cx.spawn(async move |_| {
                            let Ok(Ok(Some(mut paths))) = receiver.await else {
                                return;
                            };
                            if paths.is_empty() {
                                return;
                            }
                            backend_handle.send(MessageToBackend::RelocateInstance { id, path: paths.swap_remove(0) });
                        }).detach();
                    }
                })
            ))
            .child(Button::new("shortcut").label(t::instance::create_shortcut()).icon(PandoraIcon::ExternalLink).overflow_x_hidden().on_click({
                let instance = self.instance.clone();
                let backend_handle = self.backend_handle.clone();
                move |_: &ClickEvent, _, cx| {
                    let user_dirs = directories::UserDirs::new();
                    let directory = user_dirs.as_ref()
                        .and_then(directories::UserDirs::desktop_dir).unwrap_or(Path::new("."));
                    let instance = instance.read(cx);
                    let id = instance.id;
                    let name = instance.name.clone();

                    #[cfg(target_os = "linux")]
                    let suggested_name = format!("{name}.desktop");
                    #[cfg(target_os = "windows")]
                    let suggested_name = format!("{name}.lnk");
                    #[cfg(target_os = "macos")]
                    let suggested_name = format!("{name}.app");

                    let receiver = cx.prompt_for_new_path(directory, Some(&suggested_name));
                    let backend_handle = backend_handle.clone();
                    cx.spawn(async move |_| {
                        let Ok(Ok(Some(path))) = receiver.await else {
                            return;
                        };
                        backend_handle.send(MessageToBackend::CreateInstanceShortcut { id, path });
                    }).detach();
                }
            }))
            .child(Button::new("duplicate")
                .label(t::instance::duplicate::action())
                .icon(PandoraIcon::Copy)
                .overflow_x_hidden()
                .on_click({
                    let instance = self.instance.clone();
                    let instances = self.data.instances.clone();
                    let backend_handle = self.backend_handle.clone();
                    move |_: &ClickEvent, window, cx| {
                        let instance = instance.read(cx);
                        crate::modals::duplicate_instance::open_duplicate_instance(instance.id, instance.name.clone(), instances.clone(), backend_handle.clone(), window, cx);
                    }
                })
            )
            .child(Button::new("export")
                .label(t::instance::export::action())
                .icon(PandoraIcon::Archive)
                .overflow_x_hidden()
                .on_click({
                    let instance = self.instance.clone();
                    let backend_handle = self.backend_handle.clone();
                    move |_: &ClickEvent, window, cx| {
                        let instance = instance.read(cx);
                        crate::modals::export_instance::open_export_instance(instance.id, instance.name.clone(), backend_handle.clone(), window, cx);
                    }
                })
            )
            .child(self.render_recovery_section(cx))
            .child(Button::new("delete").label(t::instance::delete()).icon(PandoraIcon::Trash2).overflow_x_hidden().danger().on_click({
                let instance = self.instance.clone();
                let backend_handle = self.backend_handle.clone();
                move |click: &ClickEvent, window, cx| {
                    let instance = instance.read(cx);
                    let id = instance.id;
                    let name = instance.name.clone();

                    if InterfaceConfig::get(cx).quick_delete_instance && click.modifiers().shift {
                        backend_handle.send(bridge::message::MessageToBackend::DeleteInstance {
                            id
                        });
                    } else {
                        crate::modals::delete_instance::open_delete_instance(id, name, backend_handle.clone(), window, cx);
                    }

                }
            }));

        // Three cards stacked in one scrolling column, each under a short heading with its fields in two columns,
        // like the Settings window's one-column flow.
        let column = |title: &'static str, content, cx: &App| {
            components::card(cx)
                .flex()
                .flex_col()
                .gap(SPACE_3)
                .pr(SPACE_6)
                .w_full()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(content)
        };
        div().id("instance-settings-scroll").size_full().overflow_y_scrollbar().child(
            v_flex()
                .w_full()
                .gap(SPACE_3)
                .pb(SPACE_6)
                .pr(SPACE_6)
                .child(column(t::aurora::settings_column_instance(), basic_content, cx))
                .child(column(t::aurora::settings_column_game(), runtime_content, cx))
                .child(column(t::aurora::settings_column_manage(), actions_content, cx)),
        )
    }
}
