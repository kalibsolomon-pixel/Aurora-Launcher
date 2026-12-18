use bridge::{handle::BackendHandle, message::MessageToBackend, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, IndexPath, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    notification::{Notification, NotificationType},
    select::{Select, SelectDelegate, SelectEvent, SelectItem, SelectState},
    table::{DataTable, TableState},
    v_flex,
};
use strum::IntoEnumIterator;

use crate::{
    aurora_ui::{
        components,
        tokens::{SEARCH_WIDTH, SPACE_2, SPACE_3},
    },
    component::{
        instance_list::{InstanceList, InstanceTagFilter},
        named_dropdown::{NamedDropdown, NamedDropdownItem},
    },
    entity::{DataEntities, instance::InstanceEntries, metadata::FrontendMetadata},
    icon::PandoraIcon,
    interface_config::{InstancesViewMode, InterfaceConfig},
    pages::page::Page,
};

pub struct InstancesPage {
    instance_table: Entity<TableState<InstanceList>>,
    view_dropdown: Entity<SelectState<NamedDropdown<InstancesViewMode>>>,
    search_input: Entity<InputState>,
    tag_filter: InstanceTagFilter,

    metadata: Entity<FrontendMetadata>,
    instances: Entity<InstanceEntries>,

    backend_handle: BackendHandle,
    _subscriptions: Vec<Subscription>,
}

impl InstancesPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instance_table = InstanceList::create_table(data, window, cx);
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t::aurora::instances_search_placeholder())
                .clean_on_escape()
        });
        let view_dropdown = cx.new(|cx| {
            let items = InstancesViewMode::iter().map(|view| {
                NamedDropdownItem { name: view.name(), item: view }
            }).collect::<Vec<_>>();
            let current_view = InterfaceConfig::get(cx).instances_view_mode;
            let row = items.iter().position(|v| v.item == current_view).unwrap_or(0);
            let delegate = NamedDropdown::new(items);
            SelectState::new(delegate, Some(IndexPath::new(row)), window, cx)
        });
        let view_sub = cx.subscribe(&view_dropdown, |_, _, event: &SelectEvent<NamedDropdown<InstancesViewMode>>, cx| {
            let SelectEvent::Confirm(Some(view)) = event else {
                return;
            };
            InterfaceConfig::get_mut(cx).instances_view_mode = *view;
            cx.notify();
        });
        let table_sub = cx.observe(&instance_table, |_, _, cx| cx.notify());
        let search_sub = cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let query = input.read(cx).value().to_string();
                let tag_filter = this.tag_filter.clone();
                this.instance_table.update(cx, |table, cx| {
                    table.delegate_mut().set_filter(query, tag_filter, cx);
                    cx.notify();
                });
                cx.notify();
            }
        });

        Self {
            instance_table,
            view_dropdown,
            search_input,
            tag_filter: InterfaceConfig::get(cx).instances_tag_filter.clone(),
            metadata: data.metadata.clone(),
            instances: data.instances.clone(),
            backend_handle: data.backend_handle.clone(),
            _subscriptions: vec![view_sub, search_sub, table_sub],
        }
    }

    fn set_tag_filter(&mut self, filter: InstanceTagFilter, cx: &mut Context<Self>) {
        self.tag_filter = filter.clone();
        InterfaceConfig::get_mut(cx).instances_tag_filter = filter.clone();
        let query = self.search_input.read(cx).value().to_string();
        self.instance_table.update(cx, |table, cx| {
            table.delegate_mut().set_filter(query, filter, cx);
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn is_modpack_path(path: &std::path::Path) -> bool {
        path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
            extension.eq_ignore_ascii_case("mrpack") || extension.eq_ignore_ascii_case("zip")
        })
    }

    pub(super) fn handle_dropped_files(backend: &BackendHandle, paths: &[std::path::PathBuf], window: &mut Window, cx: &mut App) {
        let mut accepted = 0usize;
        for path in paths {
            if Self::is_modpack_path(path) {
                let modal_action = ModalAction::default();
                backend.send(MessageToBackend::CreateInstanceFromFile {
                    file: path.clone(),
                    modal_action: modal_action.clone(),
                });
                crate::modals::generic::show_notification(
                    window,
                    cx,
                    t::instance::content::install::error().into(),
                    modal_action,
                );
                accepted += 1;
            }
        }
        if accepted == 0 && !paths.is_empty() {
            let note: Notification = (
                NotificationType::Warning,
                SharedString::from(t::aurora::mrpack_drop_unsupported()),
            )
                .into();
            window.push_notification(note.autohide(true), cx);
        }
    }
}

impl Page for InstancesPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, cx: &App) -> bool {
        match InterfaceConfig::get(cx).instances_view_mode {
            InstancesViewMode::Cards => true,
            InstancesViewMode::List => false,
        }
    }
}

impl InstancesPage {
    /// Search, view and Create instance in the page, like every other page's controls, rather than the title bar.
    fn toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let search = div()
            .flex_grow(1.0)
            .flex_basis(SEARCH_WIDTH)
            .min_w_0()
            .child(Input::new(&self.search_input).prefix(PandoraIcon::Search).cleanable(true));
        let create_instance = Button::new("create_instance")
            .small()
            .h(crate::aurora_ui::tokens::CONTROL_MD + crate::aurora_ui::tokens::SPACE_1)
            .rounded(crate::aurora_ui::tokens::FIELD_RADIUS)
            .primary()
            .icon(PandoraIcon::Plus)
            .label(t::instance::create())
            .on_click(cx.listener(|this, _, window, cx| {
                crate::modals::create_instance::open_create_instance(this.metadata.clone(), this.instances.clone(),
                    this.backend_handle.clone(), window, cx);
            }));
        let select_view = div()
            .child(Select::new(&self.view_dropdown).title_prefix(format!("{}: ", t::instance::view_mode())));

        h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(SPACE_3)
            .pt(SPACE_3)
            .gap(SPACE_2)
            .items_center()
            .child(search)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(SPACE_2)
                    .child(select_view)
                    .child(create_instance),
            )
    }
}

impl Render for InstancesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (all_tags, has_pinned, has_matches) = self.instance_table.read_with(cx, |table, _| {
            let list = table.delegate();
            (list.all_tags().to_vec(), list.has_pinned(), list.has_matches())
        });

        let filter_strip = if has_pinned || !all_tags.is_empty() || self.tag_filter != InstanceTagFilter::All {
            let mut strip = components::tab_strip(cx).flex_wrap().h_auto().min_w_0()
                .child(
                    components::tab(
                        "instances-filter-all",
                        t::aurora::instances_filter_all(),
                        self.tag_filter == InstanceTagFilter::All,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set_tag_filter(InstanceTagFilter::All, cx))),
                );
            if has_pinned || self.tag_filter == InstanceTagFilter::Pinned {
                strip = strip.child(
                    components::tab(
                        "instances-filter-pinned",
                        t::aurora::instances_filter_pinned(),
                        self.tag_filter == InstanceTagFilter::Pinned,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set_tag_filter(InstanceTagFilter::Pinned, cx))),
                );
            }
            for tag in all_tags {
                let selected = matches!(&self.tag_filter, InstanceTagFilter::Tag(active) if active.eq_ignore_ascii_case(&tag));
                let tag_clone = tag.clone();
                strip = strip.child(
                    components::tab(SharedString::from(format!("instances-filter-tag-{tag}")), tag, selected, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_tag_filter(InstanceTagFilter::Tag(tag_clone.clone()), cx);
                        })),
                );
            }
            Some(div().px(SPACE_3).pt(SPACE_2).child(strip))
        } else {
            None
        };

        let filtered =
            self.tag_filter != InstanceTagFilter::All || !self.search_input.read(cx).value().trim().is_empty();
        let mode = InterfaceConfig::get(cx).instances_view_mode;
        let opacity = crate::aurora_ui::motion::reveal(&(mode, self.tag_filter.clone()), window, cx);
        let body = match mode {
            _ if !has_matches && filtered => {
                let reset =
                    Button::new("reset-instance-filters")
                        .label(t::aurora::clear_filters())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search_input.update(cx, |state, cx| state.set_value("", window, cx));
                            this.set_tag_filter(InstanceTagFilter::All, cx);
                        }));
                components::filter_empty(t::aurora::no_matching_instances(), reset, cx).into_any_element()
            },
            _ if !has_matches => {
                let import = Button::new("import-first-instance")
                    .icon(PandoraIcon::Download)
                    .label(t::import::label())
                    .on_click(|_, window, cx| crate::root::switch_page(crate::ui::PageType::Import, &[], window, cx));
                v_flex()
                    .items_center()
                    .text_center()
                    .p(SPACE_3)
                    .gap(SPACE_3)
                    .child(t::aurora::welcome_desc())
                    .child(import)
                    .into_any_element()
            },
            InstancesViewMode::Cards => {
                let cards = self.instance_table.update(cx, |table, cx| {
                    table.delegate().render_cards(cx)
                });
                div().size_full().opacity(opacity).p(SPACE_3).child(cards).into_any_element()
            },
            InstancesViewMode::List => {
                div().flex_1().min_h_0().opacity(opacity).child(DataTable::new(&self.instance_table).bordered(false)).into_any_element()
            },
        };

        v_flex()
            .id("instances-drop-target")
            .size_full()
            .drag_over(|style, paths: &ExternalPaths, _, cx| {
                if paths.paths().iter().any(|path| Self::is_modpack_path(path)) {
                    style.bg(cx.theme().accent.opacity(0.15))
                } else {
                    style
                }
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                Self::handle_dropped_files(&this.backend_handle, paths.paths(), window, cx);
            }))
            .child(self.toolbar(cx))
            .when_some(filter_strip, |this, strip| this.child(strip))
            .child(body)
    }
}

#[derive(Default)]
pub struct VersionList {
    pub versions: Vec<SharedString>,
    pub matched_versions: Vec<SharedString>,
}

impl SelectDelegate for VersionList {
    type Item = SharedString;

    fn items_count(&self, _section: usize) -> usize {
        self.matched_versions.len()
    }

    fn item(&self, ix: IndexPath) -> Option<&Self::Item> {
        self.matched_versions.get(ix.row)
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        Self::Item: gpui_component::select::SelectItem<Value = V>,
        V: PartialEq,
    {
        for (ix, item) in self.matched_versions.iter().enumerate() {
            if item.value() == value {
                return Some(IndexPath::default().row(ix));
            }
        }

        None
    }

    fn perform_search(&mut self, query: &str, _window: &mut Window, _: &mut App) -> Task<()> {
        let lower_query = query.to_lowercase();

        self.matched_versions = self
            .versions
            .iter()
            .filter(|item| item.to_lowercase().starts_with(&lower_query))
            .cloned()
            .collect();

        Task::ready(())
    }
}
