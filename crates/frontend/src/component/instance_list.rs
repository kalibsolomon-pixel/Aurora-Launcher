use std::sync::Arc;

use bridge::{instance::InstanceStatus, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Selectable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    separator::Separator,
    table::{Column, ColumnSort, TableDelegate, TableState},
    v_flex,
};
use indexmap::IndexMap;

use crate::{
    aurora_ui::{components, tokens::{CONTROL_LG, FIELD_RADIUS, ICON_HERO, SPACE_1, SPACE_2, SPACE_3}},
    component::{clipped_element::AnimatedClippedElement, reorderable::{Reorderable, ReorderableDragInfo, ReorderableState, SimpleDragPreview}, responsive_grid::ResponsiveGrid}, entity::{
        DataEntities, instance::{InstanceAddedEvent, InstanceEntry, InstanceModifiedEvent, InstanceRemovedEvent}
    }, icon::PandoraIcon, interface_config::InterfaceConfig, root, ui
};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceTagFilter {
    #[default]
    All,
    Pinned,
    Tag(String),
}

pub struct InstanceList {
    columns: Vec<Column>,
    items: Vec<InstanceEntry>,
    filtered_indices: Vec<usize>,
    all_tags: Vec<String>,
    has_pinned: bool,
    search_query: String,
    tag_filter: InstanceTagFilter,
    reorderable_state: Entity<ReorderableState>,
    data: DataEntities,
    _instance_added_subscription: Subscription,
    _instance_removed_subscription: Subscription,
    _instance_modified_subscription: Subscription,
}

impl InstanceList {
    pub fn create_table(data: &DataEntities, window: &mut Window, cx: &mut App) -> Entity<TableState<Self>> {
        let instances = data.instances.clone();
        let items = instances.read(cx).entries.values().filter_map(|i| {
            let entry = i.read(cx).clone();
            if entry.name == schema::quickplay::INSTANCE_NAME {
                None
            } else {
                Some(entry)
            }
        }).collect();
        cx.new(|cx| {
            let _instance_added_subscription = cx.subscribe::<_, InstanceAddedEvent>(&instances, |table: &mut TableState<InstanceList>, _, event, cx| {
                if event.instance.name == schema::quickplay::INSTANCE_NAME {
                    return;
                }
                table.delegate_mut().items.insert(0, event.instance.clone());
                table.delegate_mut().refresh_metadata(cx);
                cx.notify();
            });
            let _instance_removed_subscription = cx.subscribe::<_, InstanceRemovedEvent>(&instances, |table, _, event, cx| {
                table.delegate_mut().items.retain(|instance| {
                    instance.id != event.id
                });
                table.delegate_mut().refresh_metadata(cx);
                cx.notify();
            });
            let _instance_modified_subscription = cx.subscribe::<_, InstanceModifiedEvent>(&instances, |table, _, event, cx| {
                if let Some(entry) = table.delegate_mut().items.iter_mut().find(|entry| entry.id == event.instance.id) {
                    let renamed = entry.name != event.instance.name;
                    *entry = event.instance.clone();
                    if renamed {
                        // The shell transfers saved metadata in its handler for the same event.
                        let table = cx.weak_entity();
                        cx.defer(move |cx| {
                            let _ = table.update(cx, |table, cx| {
                                table.delegate_mut().refresh_metadata(cx);
                                cx.notify();
                            });
                        });
                    } else {
                        table.delegate_mut().rebuild_filtered(cx);
                        cx.notify();
                    }
                }
            });
            let mut instance_list = Self {
                columns: vec![
                    Column::new("controls", "")
                        .width(150.)
                        .fixed_left()
                        .movable(false)
                        .resizable(false),
                    Column::new("name", t::instance::name())
                        .width(220.)
                        .fixed_left()
                        .sortable()
                        .resizable(true),
                    Column::new("version", t::instance::version())
                        .width(150.)
                        .fixed_left()
                        .sortable()
                        .resizable(true),
                    Column::new("loader", t::instance::modloader())
                        .width(150.)
                        .fixed_left()
                        .resizable(true),
                ],
                items,
                filtered_indices: Vec::new(),
                all_tags: Vec::new(),
                has_pinned: false,
                search_query: String::new(),
                tag_filter: InterfaceConfig::get(cx).instances_tag_filter.clone(),
                reorderable_state: ReorderableState::new(window, cx),
                data: data.clone(),
                _instance_added_subscription,
                _instance_removed_subscription,
                _instance_modified_subscription,
            };
            instance_list.refresh_metadata(cx);
            TableState::new(instance_list, window, cx)
        })
    }

    pub fn set_filter(&mut self, query: String, tag_filter: InstanceTagFilter, cx: &App) {
        self.search_query = query;
        self.tag_filter = tag_filter;
        self.rebuild_filtered(cx);
    }

    pub fn all_tags(&self) -> &[String] {
        &self.all_tags
    }

    pub fn has_pinned(&self) -> bool {
        self.has_pinned
    }

    pub fn has_matches(&self) -> bool {
        !self.filtered_indices.is_empty()
    }

    fn refresh_metadata(&mut self, cx: &App) {
        let config = InterfaceConfig::get(cx);
        let mut tags = std::collections::BTreeMap::new();
        self.has_pinned = false;
        for item in &self.items {
            self.has_pinned |= config.is_instance_pinned(&item.name);
            for tag in config.tags_for_instance(&item.name) {
                tags.entry(tag.to_ascii_lowercase()).or_insert(tag);
            }
        }
        self.all_tags = tags.into_values().cloned().collect();
        self.rebuild_filtered(cx);
    }

    fn rebuild_filtered(&mut self, cx: &App) {
        let config = InterfaceConfig::get(cx);
        let query = self.search_query.trim().to_lowercase();
        let indices = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let pinned = config.is_instance_pinned(&item.name);
                let tags = config.tags_for_instance(&item.name);
                let passes_tag = match &self.tag_filter {
                    InstanceTagFilter::All => true,
                    InstanceTagFilter::Pinned => pinned,
                    InstanceTagFilter::Tag(wanted) => tags.iter().any(|t| t.eq_ignore_ascii_case(wanted)),
                };
                if !passes_tag {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                item.name.to_lowercase().contains(&query)
                    || item.configuration.minecraft_version.to_ascii_lowercase().contains(&query)
                    || item.configuration.loader.pretty_name().to_ascii_lowercase().contains(&query)
                    || item
                        .configuration
                        .group
                        .as_deref()
                        .is_some_and(|g| g.to_lowercase().contains(&query))
                    || tags.iter().any(|t| t.to_lowercase().contains(&query))
            })
            .map(|(idx, _)| idx);
        // Float pinned instances first while preserving existing order inside each group.
        let (mut pinned, unpinned): (Vec<_>, Vec<_>) =
            indices.partition(|&idx| config.is_instance_pinned(&self.items[idx].name));
        pinned.extend(unpinned);
        self.filtered_indices = pinned;
    }

    pub fn render_cards(&self, cx: &mut Context<TableState<Self>>) -> AnyElement {
        let featured = crate::pages::home::home_instance(&self.data, cx);
        let mut pinned = Vec::new();
        let mut by_group = IndexMap::<Option<Arc<str>>, Vec<Div>>::default();
        for &idx in &self.filtered_indices {
            let item = &self.items[idx];
            let rendered = self.render_card(item, featured == Some(item.id), cx);
            if InterfaceConfig::get(cx).is_instance_pinned(&item.name) {
                pinned.push(rendered);
            } else {
                by_group.entry(item.configuration.group.clone()).or_default().push(rendered);
            }
        }
        let size = Size::new(gpui::AvailableSpace::MinContent, gpui::AvailableSpace::MinContent);
        let pinned_grid = (!pinned.is_empty()).then(|| ResponsiveGrid::new(size).w_full().gap(SPACE_3).children(pinned));
        let has_groups = !by_group.is_empty();
        v_flex().w_full().gap(SPACE_3)
            .when_some(pinned_grid, |page, grid| {
                page.when(has_groups, |page| page.child(components::section_title(t::aurora::instances_filter_pinned(), cx)))
                    .child(grid)
            })
            .when(has_groups, |page| page.child(self.render_card_groups(by_group, size, cx)))
            .into_any_element()
    }

    fn render_card_groups(
        &self,
        mut by_group: IndexMap<Option<Arc<str>>, Vec<Div>>,
        size: Size<AvailableSpace>,
        cx: &mut App,
    ) -> AnyElement {
        if by_group.len() == 1 {
            ResponsiveGrid::new(size).size_full().gap(SPACE_3).children(by_group.into_iter().next().unwrap().1).into_any_element()
        } else {
            let size_without_no_group = if by_group.contains_key(&None) {
                by_group.len() - 1
            } else {
                by_group.len()
            };

            let ordering = &InterfaceConfig::get(cx).instance_group_order;

            by_group.sort_by_cached_key(|group_name, _| if let Some(group_name) = group_name {
                ordering.iter().position(|ordering_name| ordering_name == group_name).map(|v| v+1).unwrap_or(0)
            } else {
                std::usize::MAX
            });

            if size_without_no_group == 1 || !self.search_query.trim().is_empty() || self.tag_filter != InstanceTagFilter::All {
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(by_group.into_iter().map(|(group_name, children)| {
                        let group_name = group_name.clone().map(SharedString::from).unwrap_or("No Group".into());
                        Self::render_card_group(group_name, children, cx, None)
                    }))
                    .into_any_element()
            } else {
                if !cx.has_active_drag() {
                    self.reorderable_state.update(cx, |state, cx| {
                        let Some((from, to)) = state.take_reorder() else {
                            return;
                        };

                        // Move element
                        let Some((key, value)) = by_group.shift_remove_index(from) else {
                            return
                        };
                        by_group.shift_insert(to, key, value);

                        // Update ordering
                        let order = &mut InterfaceConfig::get_mut(cx).instance_group_order;
                        let mut visible = by_group.keys().flatten().cloned();
                        for key in order.iter_mut() {
                            if by_group.contains_key(&Some(key.clone())) && let Some(next) = visible.next() {
                                *key = next;
                            }
                        }
                        order.extend(visible);
                    });
                }

                let no_group_children = by_group.shift_remove(&None);

                let reorderable = Reorderable::new(&self.reorderable_state, by_group.len(), cx, move |render_index, info, _, cx| {
                    let Some((group_name, children)) = by_group.get_index_mut(render_index) else {
                        return div().into_any_element();
                    };
                    let Some(group_name) = group_name.clone().map(SharedString::from) else {
                        return div().into_any_element();
                    };
                    Self::render_card_group(group_name, std::mem::take(children), cx, Some(info))
                }).w_full().v_flex().gap_2().into_any_element();

                v_flex()
                    .w_full()
                    .gap_2()
                    .child(reorderable)
                    .when_some(no_group_children, |this, no_group_children| {
                        this.child(Self::render_card_group("No Group".into(), no_group_children, cx, None))
                    })
                    .into_any_element()
            }
        }
    }

    fn render_card_group(group_name: SharedString, children: Vec<Div>, cx: &mut App, drag_info: Option<ReorderableDragInfo>) -> AnyElement {
        let size = Size::new(
            gpui::AvailableSpace::MinContent,
            gpui::AvailableSpace::MinContent
        );

        let open = !InterfaceConfig::get(cx).instance_groups_closed.contains(&group_name);

        v_flex()
            .child(h_flex()
                .pb_1()
                .gap_2()
                .when_some(drag_info, |this, drag_info| {
                    this.child(drag_info.create_grip(cx, {
                        let group_name = group_name.clone();
                        move |_: &ReorderableDragInfo, _, _, cx| {
                            cx.new(|_| SimpleDragPreview {
                                name: group_name.clone()
                            })
                        }
                    }))
                })
                .child(group_name.clone())
                .child(h_flex()
                    .child(Button::new((group_name.clone(), 0x23B40E18))
                        .ghost()
                        .small()
                        .icon(if open { PandoraIcon::ChevronDown } else { PandoraIcon::ChevronLeft })
                        .on_click({
                            let group_name = group_name.clone();
                            move |_, _, cx| {
                                if open {
                                    InterfaceConfig::get_mut(cx).instance_groups_closed.insert(group_name.clone());
                                } else {
                                    InterfaceConfig::get_mut(cx).instance_groups_closed.remove(&group_name);
                                }
                                cx.refresh_windows();
                            }
                        })))
            )
            .child(Separator::horizontal().pb_2())
            .child(AnimatedClippedElement::new(
                (group_name, 0x23B40E17).into(),
                open,
                move |amount| {
                    ResponsiveGrid::new(size).size_full().gap(SPACE_3).children(children).opacity(amount).into_any_element()
                }
            ))
            .into_any_element()
    }

    fn render_card(&self, item: &InstanceEntry, featured: bool, cx: &mut Context<TableState<Self>>) -> Div {
        let index = item.id.index;
        // Version first, as in the sidebar and on Home.
        let loader_and_version = format!(
            "{} \u{b7} {}",
            item.configuration.minecraft_version.as_str(),
            item.configuration.loader.pretty_name(),
        );

        let icon = crate::ui::instance_icon(item, ICON_HERO, cx);
        let played_line: SharedString = match item.playtime.last_played_unix_ms {
            Some(last) if item.playtime.total_secs > 0 => format!(
                "{} \u{b7} {}",
                t::aurora::world_played(&crate::component::quick_play::format_last_played(last).to_lowercase()),
                t::aurora::instance_played(&crate::component::quick_play::format_hours_minutes(item.playtime.total_secs)),
            )
            .into(),
            _ => SharedString::default(),
        };

        let play_button = render_play_button(item, index, self.data.clone())
            .when(matches!(item.status, InstanceStatus::NotRunning), |button| {
                button
                    .when(!featured, |button| button.outline())
                    .accessibility_label(format!("{}: {}", t::aurora::play(), item.name))
            });

        let is_pinned = InterfaceConfig::get(cx).is_instance_pinned(&item.name);
        let tags: Vec<String> = InterfaceConfig::get(cx).tags_for_instance(&item.name).to_vec();
        let muted = cx.theme().muted_foreground;
        let name = item.name.clone();
        let pin_button = Button::new(("pin-instance", index))
            .ghost()
            .compact()
            .selected(is_pinned)
            .icon(PandoraIcon::favourite(is_pinned, cx))
            .accessibility_label(format!("{}: {}", pin_label(is_pinned), name))
            .tooltip(pin_label(is_pinned))
            .on_click(cx.listener(move |table, _, _, cx| toggle_pin(table, &name, cx)));
        let menu = self.instance_menu(item, cx);

        let name = item.name.clone();
        let ink = cx.theme().link;
        let details = v_flex()
            .id(("view", index))
            .role(Role::Button)
            .aria_label(format!("{}: {}", t::aurora::view_details(), name))
            .focusable()
            .tab_stop(true)
            .rounded(FIELD_RADIUS)
            .focus_visible(move |style| style.bg(ink.opacity(0.14)))
            .flex_1()
            .min_w_0()
            .gap(SPACE_3)
            .cursor_pointer()
            .hover(move |row| row.text_color(ink))
            .justify_between()
            .child(
                h_flex()
                    .gap(SPACE_3)
                    .child(icon)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(SPACE_1)
                            .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(item.name.clone()))
                            .child(div().text_sm().text_color(muted).truncate().child(loader_and_version))
                            .when(!played_line.is_empty(), |details| {
                                details.child(div().text_sm().text_color(muted).truncate().child(played_line))
                            })
                            .when(!tags.is_empty(), |details| {
                                details.child(
                                    h_flex().flex_wrap().gap(SPACE_1)
                                        .children(tags.iter().map(|tag| components::chip(tag.clone(), false, cx))),
                                )
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_1)
                    .justify_between()
                    .child(
                        h_flex()
                            .gap(SPACE_1)
                            .text_sm()
                            .text_color(ink)
                            .child(t::aurora::view_details())
                            .child(PandoraIcon::ChevronRight),
                    )
                    .when(featured, |row| row.child(components::chip(t::aurora::selected_on_home(), true, cx))),
            )
            .on_click(move |_, window, cx| {
                root::switch_page(ui::PageType::InstancePage { name: name.clone() }, &[ui::PageType::Instances], window, cx);
            });

        components::card(cx)
            .flex()
            .flex_col()
            .gap(SPACE_3)
            .size_full()
            .min_w(rems(17.0))
            .when(featured, |card| card.border_color(ink.opacity(0.65)).bg(cx.theme().secondary.blend(ink.opacity(0.05))))
            .child(details)
            .child(
                h_flex()
                    .gap(SPACE_2)
                    .child(play_button.h(CONTROL_LG).rounded(FIELD_RADIUS).px(SPACE_3).flex_1())
                    .child(pin_button)
                    .child(menu),
            )
    }

    fn instance_menu(&self, item: &InstanceEntry, cx: &Context<TableState<Self>>) -> impl IntoElement {
        let table = cx.weak_entity();
        let instance = item.clone();
        let data = self.data.clone();
        Button::new(("instance-menu", item.id.index))
            .ghost()
            .compact()
            .accessibility_label(format!("{}: {}", t::aurora::instance_actions(), item.name))
            .tooltip(t::aurora::instance_actions())
            .icon(PandoraIcon::EllipsisVertical)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let pinned = InterfaceConfig::get(cx).is_instance_pinned(&instance.name);
                let pin_name = instance.name.clone();
                let tag_name = instance.name.clone();
                let pin_table = table.clone();
                let tags_table = table.clone();
                let id = instance.id;
                let name = instance.name.clone();
                let instances = data.instances.clone();
                let backend = data.backend_handle.clone();
                menu
                    .item(PopupMenuItem::new(pin_label(pinned)).on_click(move |_, _, cx| {
                        let _ = pin_table.update(cx, |table, cx| toggle_pin(table, &pin_name, cx));
                    }))
                    .item(PopupMenuItem::new(t::aurora::instance_edit_tags()).on_click(move |_, window, cx| {
                        open_edit_tags_dialog(tag_name.clone(), tags_table.clone(), window, cx);
                    }))
                    .item(PopupMenuItem::new("Move to group").on_click(move |_, window, cx| {
                        crate::modals::move_instance_to_group::open_move_instance_to_group_modal(
                            id, name.clone(), instances.clone(), backend.clone(), window, cx,
                        );
                    }))
            })
    }
}

fn pin_label(pinned: bool) -> &'static str {
    if pinned { t::aurora::instance_unpin() } else { t::aurora::instance_pin() }
}

fn toggle_pin(table: &mut TableState<InstanceList>, name: &str, cx: &mut Context<TableState<InstanceList>>) {
    InterfaceConfig::get_mut(cx).toggle_instance_pinned(name);
    table.delegate_mut().refresh_metadata(cx);
    cx.notify();
}

impl TableDelegate for InstanceList {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.filtered_indices.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> gpui_component::table::Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: gpui_component::table::ColumnSort,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(col) = self.columns.get_mut(col_ix) {
            match col.key.as_ref() {
                "name" => self.items.sort_by(|a, b| match sort {
                    ColumnSort::Descending => lexical_sort::natural_lexical_cmp(&a.name, &b.name).reverse(),
                    _ => lexical_sort::natural_lexical_cmp(&a.name, &b.name),
                }),
                "version" => self.items.sort_by(|a, b| match sort {
                    ColumnSort::Descending => lexical_sort::natural_lexical_cmp(&a.configuration.minecraft_version, &b.configuration.minecraft_version).reverse(),
                    _ => lexical_sort::natural_lexical_cmp(&a.configuration.minecraft_version, &b.configuration.minecraft_version),
                }),
                _ => {},
            }
            self.rebuild_filtered(cx);
        }
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, _window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let Some(&item_ix) = self.filtered_indices.get(row_ix) else {
            return div().into_any_element();
        };
        let item = &self.items[item_ix];
        if let Some(col) = self.columns.get(col_ix) {
            match col.key.as_ref() {
                "name" => {
                    let is_pinned = InterfaceConfig::get(cx).is_instance_pinned(&item.name);
                    let tags = InterfaceConfig::get(cx).tags_for_instance(&item.name).to_vec();
                    h_flex()
                        .gap(SPACE_2)
                        .items_center()
                        .when(is_pinned, |this| this.child(PandoraIcon::favourite(true, cx)))
                        .child(item.name.clone())
                        .children(tags.into_iter().map(|tag| components::chip(tag, false, cx)))
                        .into_any_element()
                },
                "version" => item.configuration.minecraft_version.as_str().into_any_element(),
                "controls" => {
                    let play_button = render_play_button(item, row_ix, self.data.clone());

                    h_flex()
                        .size_full()
                        .gap_2()
                        .border_r_4()
                        .child(play_button.flex_1().min_w_0().small())
                        .child(Button::new("view").flex_1().min_w_0().small().label(t::instance::view()).on_click({
                            let name = item.name.clone();
                            move |_, window, cx| {
                                root::switch_page(ui::PageType::InstancePage { name: name.clone() },
                                    &[ui::PageType::Instances], window, cx);
                            }
                        }))
                        .child(self.instance_menu(item, cx))
                        .into_any_element()
                },
                "loader" => item.configuration.loader.pretty_name().into_any_element(),
                _ => t::common::unknown().into_any_element(),
            }
        } else {
            t::common::unknown().into_any_element()
        }
    }
}

fn render_play_button(item: &InstanceEntry, index: usize, data: DataEntities) -> Button {
    let name = item.name.clone();
    let id = item.id;
    match item.status {
        InstanceStatus::NotRunning => {
            Button::new(("start_instance", index))
                .primary()
                .icon(PandoraIcon::PlayFilled)
                .label(t::aurora::play())
                .on_click(
                move |_, window, cx| {
                    root::start_instance(id, name.clone(), None, &data, window, cx);
                },
            )
        },
        InstanceStatus::Launching => {
            Button::new(("launching", index))
                .warning()
                .label("...")
        },
        InstanceStatus::Stopping => {
            Button::new(("launching", index))
                .danger()
                .label("...")
        },
        InstanceStatus::Running => {
            Button::new(("kill_instance", index))
                .danger()
                .label(t::instance::kill())
                .on_click({
                    let backend_handle = data.backend_handle.clone();
                    move |_, _, _| {
                        backend_handle.send(MessageToBackend::KillInstance { id });
                    }
                })
        },
    }
}

fn open_edit_tags_dialog(
    instance_name: SharedString, table: WeakEntity<TableState<InstanceList>>, window: &mut Window, cx: &mut App,
) {
    let existing = InterfaceConfig::get(cx).tags_for_instance(&instance_name).join(", ");
    let input_state = cx.new(|cx| {
        let mut state = InputState::new(window, cx)
            .placeholder(t::aurora::instance_tags_placeholder())
            .clean_on_escape();
        state.set_value(existing, window, cx);
        state
    });

    window.open_dialog(cx, move |dialog, _, cx| {
        let input_state = input_state.clone();
        let save_name = instance_name.to_string();
        let save_input = input_state.clone();
        let table = table.clone();
        let muted = cx.theme().muted_foreground;
        dialog
            .overlay_closable(true)
            .title(t::aurora::instance_tags_title(&instance_name))
            .child(
                v_flex()
                    .gap(SPACE_2)
                    .child(div().text_xs().text_color(muted).child(t::aurora::instance_tags_help()))
                    .child(Input::new(&input_state).small()),
            )
            .footer(
                h_flex()
                    .gap(SPACE_2)
                    .w_full()
                    .justify_end()
                    .child(
                        Button::new("cancel_tags")
                            .label(t::common::cancel())
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save_tags")
                            .primary()
                            .label(t::aurora::sync_save())
                            .on_click(move |_, window, cx| {
                                let raw = save_input.read(cx).value().to_string();
                                let tags: Vec<String> = raw.split(',').map(|s| s.trim().to_owned()).collect();
                                InterfaceConfig::get_mut(cx).set_instance_tags(&save_name, tags);
                                let _ = table.update(cx, |table, cx| {
                                    table.delegate_mut().refresh_metadata(cx);
                                    cx.notify();
                                });
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}
