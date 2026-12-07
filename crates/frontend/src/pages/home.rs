//! Home: the Home instance's overview (header, tabs, playtime and quick play), as in Aurora's design. It replaces
//! Pandora's Quickplay page. The Home instance is the one last chosen in the sidebar, otherwise the most recently
//! played one.

use bridge::instance::InstanceID;
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::{
    aurora_ui::{
        components::{self, ActionKind, action_button},
        tokens::*,
    },
    entity::{DataEntities, instance::InstanceEntries},
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::{instance::instance_page::InstancePage, page::Page},
    root,
    ui::PageType,
};

pub struct HomePage {
    data: DataEntities,
    current: Option<(InstanceID, Entity<InstancePage>)>,
    _instances_subscription: Subscription,
}

impl HomePage {
    pub fn new(data: &DataEntities, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _instances_subscription = cx.observe(&data.instances, |_, _, cx| cx.notify());
        Self {
            data: data.clone(),
            current: None,
            _instances_subscription,
        }
    }
}

/// The instance Home shows: the one last chosen in the sidebar if it still exists, otherwise the most recently
/// played one. Pandora's hidden quick-launch instance never counts.
pub fn home_instance(data: &DataEntities, cx: &App) -> Option<InstanceID> {
    if let Some(name) = &InterfaceConfig::get(cx).home_instance
        && let Some(id) = InstanceEntries::find_id_by_name(&data.instances, name, cx)
    {
        return Some(id);
    }
    data.instances
        .read(cx)
        .entries
        .values()
        .map(|entry| entry.read(cx))
        .filter(|entry| entry.name != schema::quickplay::INSTANCE_NAME)
        .max_by_key(|entry| entry.playtime.last_played_unix_ms.unwrap_or(i64::MIN))
        .map(|entry| entry.id)
}

impl Page for HomePage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }

    fn scrollable(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(id) = home_instance(&self.data, cx) else {
            self.current = None;
            return self.welcome(cx).into_any_element();
        };
        if self.current.as_ref().map(|(current, _)| *current) != Some(id) {
            let data = self.data.clone();
            let page = cx.new(|cx| InstancePage::new(id, &data, window, cx));
            self.current = Some((id, page));
        }
        self.current
            .as_ref()
            .map(|(_, page)| page.clone().into_any_element())
            .unwrap_or_else(|| gpui::Empty.into_any_element())
    }
}

impl HomePage {
    /// Shown before the first instance exists: create one with Aurora Client, or import.
    fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.clone();
        let create = action_button("home-create", ActionKind::Primary, CONTROL_LG, cx)
            .child(PandoraIcon::Plus)
            .child(t::instance::create())
            .on_click(move |_, window, cx| {
                crate::modals::create_instance::open_create_instance(
                    data.metadata.clone(),
                    data.instances.clone(),
                    data.backend_handle.clone(),
                    window,
                    cx,
                );
            });
        let import = action_button("home-import", ActionKind::Neutral, CONTROL_LG, cx)
            .child(PandoraIcon::Download)
            .child(t::import::label())
            .on_click(|_, window, cx| root::switch_page(PageType::Import, &[], window, cx));

        v_flex().size_full().p(SPACE_3).items_center().justify_center().child(
            components::card(cx)
                .flex()
                .flex_col()
                .items_center()
                .gap(SPACE_3)
                .p(SPACE_6)
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t::aurora::welcome()))
                .child(div().text_color(cx.theme().muted_foreground).child(t::aurora::welcome_desc()))
                .child(h_flex().pt(SPACE_3).gap(SPACE_2).child(create).child(import)),
        )
    }
}
