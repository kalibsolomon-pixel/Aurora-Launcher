//! Aurora surfaces built only from tokens, so every screen gets the same spacing, padding and bevel.

use gpui::{
    AnyElement, App, BoxShadow, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement, Stateful, Styled, div, hsla, linear_color_stop, linear_gradient,
    point, prelude::FluentBuilder, px, white,
};
use gpui_component::{ActiveTheme, h_flex};

use super::{
    bevel::{self, Bevel},
    theme::lifted,
    tokens::{BEVEL_MD, BEVEL_SM, CONTROL_LG, CONTROL_MD, GROOVE, SPACE_1, SPACE_2, SPACE_3, SPACE_4},
};

/// The soft shadow raised cards and primary buttons cast down and to the right.
pub fn drop_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0.0, 0.0, 0.0, 0.45),
        offset: point(px(3.0), px(4.0)),
        blur_radius: px(7.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Top and bottom of a raised face's vertical gradient; the lighter tone is always on top.
fn face_colors(cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    if theme.is_dark() { (theme.secondary_hover, theme.secondary) } else { (theme.secondary, theme.secondary_hover) }
}

/// A raised face with the Aurora vertical gradient, without padding or bevel.
pub fn raised_face(cx: &App) -> Div {
    let (top, bottom) = face_colors(cx);
    div().bg(linear_gradient(180.0, linear_color_stop(top, 0.0), linear_color_stop(bottom, 1.0)))
}

/// The theme-color face of primary controls: the color lifted toward white at the top.
pub fn accent_face(cx: &App) -> Div {
    let color = cx.theme().primary;
    div()
        .bg(linear_gradient(180.0, linear_color_stop(lifted(color), 0.0), linear_color_stop(color, 1.0)))
        .text_color(cx.theme().primary_foreground)
}

/// A raised card: gradient face, `BEVEL_MD` edges, drop shadow and `SPACE_3` padding. Content stays inside the
/// padding, so the bevel overlay can be the first child.
pub fn card(cx: &App) -> Div {
    raised_face(cx).relative().p(SPACE_3).shadow(drop_shadow()).child(bevel::overlay(Bevel::Raised, BEVEL_MD))
}

/// A sunken well for fields, tab strips, charts and chips. Its padding is the caller's, from the tokens.
pub fn well(cx: &App) -> Div {
    div().relative().bg(cx.theme().tab_bar).child(bevel::overlay(Bevel::Inset, BEVEL_SM))
}

/// The groove between rows: a dark line over a light line, together `GROOVE` tall.
pub fn groove() -> Div {
    div()
        .w_full()
        .h(GROOVE)
        .flex_none()
        .child(div().h(GROOVE / 2.0).bg(hsla(0.0, 0.0, 0.0, 0.45)))
        .child(div().h(GROOVE / 2.0).bg(hsla(0.0, 0.0, 1.0, 0.06)))
}

/// A small label: sunken for plain facts (versions), tinted with the theme color for Aurora-managed facts.
pub fn chip(label: impl Into<SharedString>, accent: bool, cx: &App) -> AnyElement {
    let label = label.into();
    if accent {
        let color = cx.theme().primary;
        h_flex()
            .flex_none()
            .px(SPACE_2)
            .py(SPACE_1 / 2.0)
            .text_xs()
            .bg(color.opacity(0.18))
            .text_color(lifted(lifted(color)))
            .child(label)
            .into_any_element()
    } else {
        well(cx).flex().flex_none().px(SPACE_2).py(SPACE_1 / 2.0).text_xs().child(label).into_any_element()
    }
}

/// An uppercase section heading such as "INSTANCES".
pub fn section_title(label: impl Into<SharedString>, cx: &App) -> Div {
    div().px(SPACE_2).pt(SPACE_3).pb(SPACE_1).text_xs().text_color(cx.theme().muted_foreground).child(label.into())
}

/// A row that can be selected (sidebar items, list rows): raised when selected, a subtle hover otherwise. Callers
/// add padding and height from the tokens.
pub fn selectable(selected: bool, cx: &App) -> Div {
    if selected {
        raised_face(cx).relative().child(bevel::overlay(Bevel::Raised, BEVEL_SM))
    } else {
        let hover = cx.theme().sidebar_accent;
        div().relative().hover(move |style| style.bg(hover))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// The theme color: Play and other main actions.
    Primary,
    /// Stop, kill and other destructive actions.
    Danger,
    /// Everything else.
    Neutral,
}

/// A bevelled button face. `height` is one of the `CONTROL_*` tokens, which also picks the bevel band and padding;
/// callers add the icon, label and click handler.
pub fn action_button(id: impl Into<ElementId>, kind: ActionKind, height: Pixels, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let (face, text) = match kind {
        ActionKind::Primary => (accent_face(cx), theme.primary_foreground),
        ActionKind::Danger => {
            let color = theme.danger;
            let face = div().bg(linear_gradient(
                180.0,
                linear_color_stop(lifted(color), 0.0),
                linear_color_stop(color, 1.0),
            ));
            (face, white())
        },
        ActionKind::Neutral => (raised_face(cx), theme.foreground),
    };
    let large = height >= CONTROL_LG;
    face.id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(SPACE_2)
        .h(height)
        .px(if large { SPACE_4 } else { SPACE_3 })
        .text_color(text)
        .when(large, |this| this.font_weight(FontWeight::BOLD))
        .when(kind != ActionKind::Neutral, |this| this.shadow(drop_shadow()))
        .cursor_pointer()
        .hover(|style| style.opacity(0.9))
        .active(|style| style.opacity(0.75))
        .child(bevel::overlay(Bevel::Raised, if large { BEVEL_MD } else { BEVEL_SM }))
}

/// A sunken strip that holds `tab`s. It is `CONTROL_MD` tall.
pub fn tab_strip(cx: &App) -> Div {
    well(cx).flex().flex_row().flex_none().items_center().gap(SPACE_1).p(SPACE_1)
}

/// One tab in a `tab_strip`: raised in the theme color when selected, muted text otherwise.
pub fn tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let base = if selected {
        accent_face(cx).relative().child(bevel::overlay(Bevel::Raised, BEVEL_SM))
    } else {
        let hover = theme.foreground;
        div().relative().text_color(theme.muted_foreground).hover(move |style| style.text_color(hover))
    };
    base.id(id)
        .flex()
        .items_center()
        .h(CONTROL_MD - SPACE_1 * 2.0)
        .px(SPACE_3)
        .text_sm()
        .cursor_pointer()
        .child(label.into())
}

/// Gives any control (for example a gpui-component `Button`) Aurora's raised edge.
pub fn raised(element: impl IntoElement) -> AnyElement {
    bevel::wrap(element, Bevel::Raised, BEVEL_SM)
}

/// Gives a primary control the stronger raised edge and drop shadow.
pub fn raised_primary(element: impl IntoElement) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .shadow(drop_shadow())
        .child(element)
        .child(bevel::overlay(Bevel::Raised, BEVEL_MD))
        .into_any_element()
}
