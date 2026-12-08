//! Syncing: groups of instances that share folders and files. Each group is a card with its members and a grid of
//! what it shares; instances outside every group are listed at the end. The backend owns every file decision
//! (`backend::syncing`); this page shows its state and sends one change at a time.

use std::sync::Arc;

use bridge::{
    handle::BackendHandle,
    instance::InstanceID,
    message::{MessageToBackend, SyncGroupState, SyncState},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    aurora_ui::{
        bevel,
        components::{self, ActionKind, action_button},
        tokens::*,
    },
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::page::Page,
};

/// What a group can share, with its label and icon. Anything else a group shares is listed after these.
struct Known {
    path: &'static str,
    is_file: bool,
    label: fn() -> &'static str,
    icon: PandoraIcon,
}

const KNOWN: &[Known] = &[
    Known {
        path: "saves",
        is_file: false,
        label: t::aurora::sync_saves,
        icon: PandoraIcon::Mountain,
    },
    Known {
        path: "config",
        is_file: false,
        label: t::aurora::sync_config,
        icon: PandoraIcon::SlidersVertical,
    },
    Known {
        path: "resourcepacks",
        is_file: false,
        label: t::aurora::resource_packs,
        icon: PandoraIcon::Layers,
    },
    Known {
        path: "shaderpacks",
        is_file: false,
        label: t::aurora::sync_shaderpacks,
        icon: PandoraIcon::Sun,
    },
    Known {
        path: "screenshots",
        is_file: false,
        label: t::aurora::sync_screenshots,
        icon: PandoraIcon::Camera,
    },
    Known {
        path: "downloads",
        is_file: false,
        label: t::aurora::sync_downloads,
        icon: PandoraIcon::Download,
    },
    Known {
        path: "schematics",
        is_file: false,
        label: t::aurora::sync_schematics,
        icon: PandoraIcon::Frame,
    },
    Known {
        path: "flashback",
        is_file: false,
        label: t::aurora::sync_flashback,
        icon: PandoraIcon::Film,
    },
    Known {
        path: "xaero",
        is_file: false,
        label: t::aurora::sync_xaero,
        icon: PandoraIcon::Map,
    },
    Known {
        path: "journeymap",
        is_file: false,
        label: t::aurora::sync_journeymap,
        icon: PandoraIcon::Compass,
    },
    Known {
        path: "Distant_Horizons_server_data",
        is_file: false,
        label: t::aurora::sync_dh,
        icon: PandoraIcon::TreePine,
    },
    Known {
        path: ".voxy",
        is_file: false,
        label: t::aurora::sync_voxy,
        icon: PandoraIcon::Grid2x2,
    },
    Known {
        path: ".bobby",
        is_file: false,
        label: t::aurora::sync_bobby,
        icon: PandoraIcon::HardDrive,
    },
    Known {
        path: "options.txt",
        is_file: true,
        label: t::aurora::sync_options,
        icon: PandoraIcon::Settings,
    },
    Known {
        path: "servers.dat",
        is_file: true,
        label: t::aurora::sync_servers,
        icon: PandoraIcon::Server,
    },
    Known {
        path: "hotbar.nbt",
        is_file: true,
        label: t::aurora::sync_hotbars,
        icon: PandoraIcon::Box,
    },
    Known {
        path: "command_history.txt",
        is_file: true,
        label: t::aurora::sync_commands,
        icon: PandoraIcon::SquareTerminal,
    },
];

pub struct SyncingPage {
    data: DataEntities,
    backend_handle: BackendHandle,
    sync_state: Option<SyncState>,
    /// Changes sent but not yet reflected in `sync_state`, by `group/target` or `group`.
    busy: FxHashSet<String>,
    /// The group whose members are being edited.
    editing_members: Option<Arc<str>>,
    /// The group being renamed.
    renaming: Option<Arc<str>>,
    rename_input: Entity<InputState>,
    new_group_input: Entity<InputState>,
    custom_inputs: FxHashMap<Arc<str>, Entity<InputState>>,
    /// Groups the user opened or closed; others are open when they have members.
    expanded: FxHashMap<Arc<str>, bool>,
    _get_sync_state_task: Task<()>,
}

impl SyncingPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            data: data.clone(),
            backend_handle: data.backend_handle.clone(),
            sync_state: None,
            busy: FxHashSet::default(),
            editing_members: None,
            renaming: None,
            rename_input: cx.new(|cx| InputState::new(window, cx)),
            new_group_input: cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::sync_new_group_name())),
            custom_inputs: FxHashMap::default(),
            expanded: InterfaceConfig::get(cx).sync_groups_expanded.clone(),
            _get_sync_state_task: Task::ready(()),
        };
        page.update_sync_state(cx);
        page
    }

    pub fn update_sync_state(&mut self, cx: &mut Context<Self>) {
        let (send, recv) = tokio::sync::oneshot::channel();
        self._get_sync_state_task = cx.spawn(async move |page, cx| {
            let Ok(result): Result<SyncState, _> = recv.await else {
                return;
            };
            let _ = page.update(cx, move |page, cx| {
                page.busy.clear();
                page.sync_state = Some(result);
                cx.notify();
            });
        });
        self.backend_handle.send(MessageToBackend::GetSyncState { channel: send });
    }

    /// Sends a change, marks `busy_key` until the backend's new state arrives, and asks for that state.
    fn send(&mut self, message: MessageToBackend, busy_key: String, cx: &mut Context<Self>) {
        self.backend_handle.send(message);
        self.busy.insert(busy_key);
        self.update_sync_state(cx);
        cx.notify();
    }

    fn create_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_group_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.new_group_input.update(cx, |input, cx| input.set_value("", window, cx));
        self.send(MessageToBackend::CreateSyncGroup { name: name.into() }, "new-group".into(), cx);
    }

    fn header(&self, sync_state: &SyncState, cx: &mut Context<Self>) -> impl IntoElement {
        let sync_folder = sync_state.sync_folder.clone();
        let open_folder = action_button("open-sync-folder", ActionKind::Neutral, CONTROL_MD, cx)
            .child(PandoraIcon::FolderOpen)
            .child(t::instance::sync::open_folder())
            .on_click(move |_, window, cx| crate::open_folder(&sync_folder, window, cx));
        let create = action_button("create-sync-group", ActionKind::Primary, CONTROL_MD, cx)
            .child(PandoraIcon::Plus)
            .child(t::aurora::sync_new_group())
            .on_click(cx.listener(|page, _, window, cx| page.create_group(window, cx)));

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_2)
            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t::aurora::sync_title()))
            .child(div().max_w(rems(48.0)).text_sm().text_color(cx.theme().muted_foreground).child(t::aurora::sync_intro()))
            .child(
                h_flex()
                    .pt(SPACE_2)
                    .gap(SPACE_2)
                    .child(div().w(rems(16.0)).child(Input::new(&self.new_group_input).small()))
                    .child(create)
                    .child(div().flex_1())
                    .child(open_folder),
            )
    }

    fn group_card(
        &mut self,
        group: &SyncGroupState,
        sync_state: &SyncState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let group_id = group.id.clone();
        let busy = self.busy.contains(&*group.id);

        // Name, or the rename field.
        let title = if self.renaming.as_ref() == Some(&group.id) {
            let save_id = group_id.clone();
            h_flex()
                .gap(SPACE_2)
                .child(div().w(rems(16.0)).child(Input::new(&self.rename_input).small()))
                .child(
                    Button::new(("rename-save", group_index(&group.id)))
                        .small()
                        .label(t::aurora::sync_save())
                        .on_click(cx.listener(move |page, _, _, cx| {
                            let name = page.rename_input.read(cx).value().trim().to_string();
                            page.renaming = None;
                            if !name.is_empty() {
                                let message = MessageToBackend::RenameSyncGroup {
                                    group: save_id.clone(),
                                    name: name.into(),
                                };
                                page.send(message, save_id.to_string(), cx);
                            }
                        })),
                )
                .into_any_element()
        } else {
            h_flex()
                .gap(SPACE_2)
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(group.name.to_string())),
                )
                .when(busy, |this| this.child(Spinner::new().small()))
                .into_any_element()
        };

        let rename_id = group_id.clone();
        let rename_name = group.name.clone();
        let rename = Button::new(("rename", group_index(&group.id)))
            .ghost()
            .small()
            .icon(PandoraIcon::Pencil)
            .tooltip(t::aurora::sync_rename())
            .on_click(cx.listener(move |page, _, window, cx| {
                page.renaming = Some(rename_id.clone());
                let name = rename_name.clone();
                page.rename_input.update(cx, |input, cx| input.set_value(name, window, cx));
                cx.notify();
            }));
        let delete_id = group_id.clone();
        let delete = Button::new(("delete", group_index(&group.id)))
            .ghost()
            .small()
            .icon(PandoraIcon::Trash2)
            .tooltip(t::aurora::sync_delete())
            .on_click(cx.listener(move |page, _, _, cx| {
                let message = MessageToBackend::DeleteSyncGroup {
                    group: delete_id.clone(),
                };
                page.send(message, delete_id.to_string(), cx);
            }));
        let join_id = group_id.clone();
        let join_new = h_flex().gap(SPACE_2).text_sm().text_color(muted).child(t::aurora::sync_new_join()).child(
            Switch::new(("join-new", group_index(&group.id)))
                .checked(group.join_new)
                .on_click(cx.listener(move |page, value: &bool, _, cx| {
                    let message = MessageToBackend::SetSyncGroupJoinNew {
                        group: join_id.clone(),
                        value: *value,
                    };
                    page.send(message, join_id.to_string(), cx);
                })),
        );

        let expanded = self.expanded.get(&group.id).copied().unwrap_or(!group.members.is_empty());
        let toggle_id = group_id.clone();
        let toggle = Button::new(("expand", group_index(&group.id)))
            .ghost()
            .small()
            .icon(if expanded { PandoraIcon::ChevronDown } else { PandoraIcon::ChevronRight })
            .tooltip(if expanded { t::aurora::sync_collapse() } else { t::aurora::sync_expand() })
            .on_click(cx.listener(move |page, _, _, cx| {
                page.expanded.insert(toggle_id.clone(), !expanded);
                InterfaceConfig::get_mut(cx).sync_groups_expanded.insert(toggle_id.clone(), !expanded);
                cx.notify();
            }));

        let header = h_flex()
            .gap(SPACE_2)
            .child(toggle)
            .child(title)
            .child(div().flex_1())
            .child(join_new)
            .child(rename)
            .child(div().ml(SPACE_2).child(delete));

        if !expanded {
            // Closed: who is in the group and what it shares, in one line.
            let mut shared: Vec<String> = group
                .targets
                .iter()
                .filter(|(_, state)| state.enabled)
                .map(|(path, _)| match KNOWN.iter().find(|known| known.path == &**path) {
                    Some(known) => (known.label)().to_owned(),
                    None => path.to_string(),
                })
                .collect();
            shared.sort();
            let shares = if shared.is_empty() {
                t::aurora::sync_shares_nothing().to_string()
            } else {
                t::aurora::sync_shares(&shared.join(", ")).to_string()
            };
            let summary = format!(
                "{} \u{b7} {shares}",
                t::aurora::sync_member_count(&group.members.len().to_string())
            );
            return v_flex()
                .gap(SPACE_2)
                .child(header)
                .child(div().pl(SPACE_6).text_sm().text_color(muted).truncate().child(summary))
                .into_any_element();
        }

        v_flex()
            .gap(SPACE_3)
            .child(header)
            .child(components::groove())
            .child(self.members_section(group, sync_state, cx))
            .child(components::groove())
            .child(self.shared_section(group, window, cx))
            .into_any_element()
    }

    fn members_section(
        &self,
        group: &SyncGroupState,
        sync_state: &SyncState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let editing = self.editing_members.as_ref() == Some(&group.id);
        let edit_id = group.id.clone();
        let edit = Button::new(("edit-members", group_index(&group.id)))
            .small()
            .when(!editing, |this| this.icon(PandoraIcon::Users))
            .label(if editing {
                t::aurora::sync_done()
            } else {
                t::aurora::sync_edit_members()
            })
            .on_click(cx.listener(move |page, _, _, cx| {
                page.editing_members = if page.editing_members.as_ref() == Some(&edit_id) {
                    None
                } else {
                    Some(edit_id.clone())
                };
                cx.notify();
            }));

        let heading = h_flex()
            .gap(SPACE_2)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::sync_members()))
            .child(div().text_sm().text_color(muted).child(group.members.len().to_string()))
            .child(div().flex_1())
            .child(edit);

        let body = if editing {
            // Every instance, switched on when it is in this group.
            let rows = sync_state.instances.iter().map(|instance| {
                let in_group = instance.group.as_ref() == Some(&group.id);
                let elsewhere = instance.group.as_ref().filter(|other| **other != group.id).and_then(|other| {
                    sync_state
                        .groups
                        .iter()
                        .find(|candidate| candidate.id == *other)
                        .map(|candidate| candidate.name.clone())
                });
                let (id, group_id) = (instance.id, group.id.clone());
                let detail: SharedString = match elsewhere {
                    Some(other) => t::aurora::sync_in_group(&other).into(),
                    None if instance.group.is_none() => t::aurora::sync_not_syncing().into(),
                    None => SharedString::default(),
                };
                h_flex()
                    .gap(SPACE_3)
                    .py(SPACE_1)
                    .pr(SPACE_3)
                    .child(self.instance_icon(id, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(SharedString::from(instance.name.to_string())))
                            .child(div().text_xs().text_color(muted).child(detail)),
                    )
                    .child(Switch::new(("member", instance_index(id, &group.id))).checked(in_group).on_click(
                        cx.listener(move |page, value: &bool, _, cx| {
                            let group = value.then(|| group_id.clone());
                            let message = MessageToBackend::SetInstanceSyncGroup { id, group };
                            page.send(message, group_id.to_string(), cx);
                        }),
                    ))
            });
            v_flex()
                .gap(SPACE_1)
                .child(div().text_sm().text_color(muted).child(t::aurora::sync_members_help()))
                .children(rows)
                .into_any_element()
        } else if group.members.is_empty() {
            div().text_sm().text_color(muted).child(t::aurora::sync_no_members()).into_any_element()
        } else {
            let chips = group.members.iter().map(|name| {
                let id = sync_state
                    .instances
                    .iter()
                    .find(|instance| &instance.name == name)
                    .map(|instance| instance.id);
                components::well(cx)
                    .flex()
                    .items_center()
                    .gap(SPACE_2)
                    .p(SPACE_1)
                    .pr(SPACE_3)
                    .when_some(id, |this, id| this.child(self.instance_icon(id, cx)))
                    .child(div().text_sm().child(SharedString::from(name.to_string())))
            });
            h_flex().flex_wrap().gap(SPACE_2).children(chips).into_any_element()
        };

        v_flex().gap(SPACE_2).child(heading).child(body)
    }

    fn shared_section(
        &mut self,
        group: &SyncGroupState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let minecraft_paths = [
            "saves",
            "options.txt",
            "servers.dat",
            "resourcepacks",
            "shaderpacks",
            "screenshots",
            "downloads",
            "hotbar.nbt",
            "command_history.txt",
        ];
        let mut minecraft_tiles: Vec<AnyElement> = minecraft_paths
            .iter()
            .filter_map(|path| KNOWN.iter().find(|k| k.path == *path))
            .map(|known| {
                self.target_tile(
                    group,
                    known.path.into(),
                    known.is_file,
                    (known.label)().into(),
                    known.icon.clone(),
                    cx,
                )
            })
            .collect();
        let mut mod_tiles: Vec<AnyElement> = KNOWN
            .iter()
            .filter(|known| !minecraft_paths.contains(&known.path))
            .map(|known| {
                self.target_tile(
                    group,
                    known.path.into(),
                    known.is_file,
                    (known.label)().into(),
                    known.icon.clone(),
                    cx,
                )
            })
            .collect();
        for (path, state) in &group.targets {
            if !KNOWN.iter().any(|known| known.path == &**path) {
                let icon = if state.is_file {
                    PandoraIcon::File
                } else {
                    PandoraIcon::Folder
                };
                mod_tiles.push(self.target_tile(group, path.clone(), state.is_file, path.to_string().into(), icon, cx));
            }
        }
        let _ = &mut minecraft_tiles;

        let input = self
            .custom_inputs
            .entry(group.id.clone())
            .or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder(t::aurora::sync_custom_placeholder()))
            })
            .clone();
        let custom_button = |is_file: bool, cx: &mut Context<Self>| {
            let (group_id, input) = (group.id.clone(), input.clone());
            Button::new((if is_file { "share-file" } else { "share-folder" }, group_index(&group.id)))
                .small()
                .label(if is_file {
                    t::instance::sync::sync_file()
                } else {
                    t::instance::sync::sync_folder()
                })
                .on_click(cx.listener(move |page, _, window, cx| {
                    let target = input.read(cx).value().trim().replace('\\', "/");
                    if target.is_empty() {
                        return;
                    }
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    let message = MessageToBackend::SetSyncing {
                        group: group_id.clone(),
                        target: target.as_str().into(),
                        is_file,
                        value: true,
                    };
                    page.send(message, format!("{group_id}/{target}"), cx);
                }))
        };

        // Instances that could not link yet, once for the whole group.
        let mut waiting: Vec<Arc<str>> = Vec::new();
        for state in group.targets.values().filter(|state| state.enabled) {
            for name in &state.cannot_sync_instances {
                if !waiting.contains(name) {
                    waiting.push(name.clone());
                }
            }
        }

        v_flex()
            .gap(SPACE_2)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::sync_shared()))
                    .child(div().text_sm().text_color(muted).child(t::aurora::sync_shared_help())),
            )
            .when(!waiting.is_empty() && !group.members.is_empty(), |this| {
                this.child(components::warning_callout(
                    PandoraIcon::Clock,
                    t::aurora::sync_waiting_banner(&waiting.join(", ")),
                    cx,
                ))
            })
            .child(
                v_flex()
                    .gap(SPACE_2)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(cx.theme().foreground.opacity(0.85)).child(t::aurora::sync_section_minecraft()))
                    .child(div().grid().grid_cols(3).gap(SPACE_2).children(minecraft_tiles)),
            )
            .child(
                v_flex()
                    .pt(SPACE_2)
                    .gap(SPACE_2)
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(cx.theme().foreground.opacity(0.85)).child(t::aurora::sync_section_mods()))
                    .child(div().grid().grid_cols(3).gap(SPACE_2).children(mod_tiles)),
            )
            .child(
                h_flex()
                    .pt(SPACE_1)
                    .gap(SPACE_2)
                    .child(div().w(rems(20.0)).child(Input::new(&input).small()))
                    .child(custom_button(false, cx))
                    .child(custom_button(true, cx)),
            )
    }

    /// One shareable file or folder: its switch, name and how it stands across the group's members.
    fn target_tile(
        &self,
        group: &SyncGroupState,
        path: Arc<str>,
        is_file: bool,
        label: SharedString,
        icon: PandoraIcon,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let state = group.targets.get(&path).filter(|state| state.is_file == is_file);
        let enabled = state.is_some_and(|state| state.enabled);
        let busy_key = format!("{}/{path}", group.id);
        let busy = self.busy.contains(&busy_key);

        // A group without members has nothing to report yet.
        let status: Option<(SharedString, bool)> = state.filter(|_| enabled && !group.members.is_empty()).map(|state| {
            let total = group.members.len();
            if state.cannot_sync_count > 0 {
                (t::aurora::sync_waiting_short(&state.cannot_sync_count.to_string()).into(), true)
            } else if is_file {
                (t::aurora::sync_file_status(&total.to_string()).into(), false)
            } else {
                (
                    t::aurora::sync_folder_status(&state.sync_count.to_string(), &total.to_string()).into(),
                    false,
                )
            }
        });

        let (group_id, target) = (group.id.clone(), path.clone());
        let switch =
            Switch::new(SharedString::from(format!("share-{busy_key}")))
                .checked(enabled)
                .on_click(cx.listener(move |page, value: &bool, _, cx| {
                    let message = MessageToBackend::SetSyncing {
                        group: group_id.clone(),
                        target: target.clone(),
                        is_file,
                        value: *value,
                    };
                    page.send(message, format!("{group_id}/{target}"), cx);
                }));

        // Like Aurora Client's feature tiles, a shared target is raised and ceramic-glazed; an unshared one stays sunken.
        let tile = if enabled {
            components::raised_face(cx).child(bevel::overlay_glazed(
                bevel::Bevel::Raised,
                BEVEL_SM,
                bevel::Glaze::Ceramic,
                if theme.is_dark() { theme.secondary_hover } else { theme.secondary },
            ))
        } else {
            components::well(cx)
        };
        tile.relative()
            .flex()
            .items_center()
            .gap(SPACE_2)
            .py(SPACE_2)
            .pl(SPACE_2)
            .pr(SPACE_3)
            .child(div().flex_none().text_color(if enabled { theme.primary } else { muted }).child(icon))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap(SPACE_1)
                            .child(div().truncate().text_sm().child(label))

                    )
                    .child(div().truncate().text_xs().text_color(muted).font_family(cx.theme().mono_font_family.clone()).child(
                        match status.filter(|(_, is_warning)| !is_warning) {
                            Some((status, _)) => SharedString::from(format!("{path} \u{b7} {status}")),
                            None => SharedString::from(path.to_string()),
                        },
                    )),
            )
            .child(if busy {
                Spinner::new().small().into_any_element()
            } else {
                switch.into_any_element()
            })
            .into_any_element()
    }

    fn instance_icon(&self, id: InstanceID, cx: &mut Context<Self>) -> AnyElement {
        let entry = self.data.instances.read(cx).entries.get(&id).map(|entry| entry.read(cx).clone());
        match entry {
            Some(entry) => crate::ui::instance_icon(&entry, CONTROL_SM, cx),
            None => div().size(CONTROL_SM).into_any_element(),
        }
    }
}

/// A stable number for a group's element ids.
fn group_index(id: &str) -> usize {
    id.bytes().fold(0usize, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte as usize))
}

/// A stable number for an instance's member switch in a group.
fn instance_index(id: InstanceID, group: &str) -> usize {
    group_index(group).wrapping_mul(1_000_003).wrapping_add(id.index)
}

impl Page for SyncingPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SyncingPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(sync_state) = self.sync_state.take() else {
            return v_flex()
                .size_full()
                .p(SPACE_3)
                .items_center()
                .justify_center()
                .child(Spinner::new().with_size(gpui_component::Size::Large))
                .into_any_element();
        };

        let muted = cx.theme().muted_foreground;
        let header = self.header(&sync_state, cx).into_any_element();
        let mut cards = Vec::new();
        for group in &sync_state.groups {
            let card = self.group_card(group, &sync_state, window, cx);
            cards.push(components::card(cx).child(card).into_any_element());
        }

        let outside: Vec<&bridge::message::SyncInstanceState> =
            sync_state.instances.iter().filter(|instance| instance.group.is_none()).collect();
        let outside_card = (!outside.is_empty()).then(|| {
            let names: Vec<String> = outside.iter().map(|instance| instance.name.to_string()).collect();
            components::card(cx)
                .flex()
                .flex_col()
                .gap(SPACE_1)
                .child(div().font_weight(FontWeight::SEMIBOLD).child(t::aurora::sync_outside()))
                .child(div().text_sm().text_color(muted).child(names.join(", ")))
                .child(div().text_xs().text_color(muted).child(t::aurora::sync_outside_help()))
        });

        let content = v_flex()
            .w_full()
            .p(SPACE_3)
            .pr(SPACE_6)
            .pb(SPACE_6)
            .gap(SPACE_3)
            .child(header)
            .children(cards)
            .children(outside_card)
            .into_any_element();
        self.sync_state = Some(sync_state);
        content
    }
}
