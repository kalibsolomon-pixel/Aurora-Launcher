//! Aurora surfaces built only from tokens, so every screen gets the same spacing, padding and bevel.

use gpui::{
    AnyElement, App, BoxShadow, Div, Hsla, IntoElement, ParentElement, SharedString, Styled, div, hsla,
    linear_color_stop, linear_gradient, point, px,
};
use gpui_component::{ActiveTheme, h_flex};

use super::{
    bevel::{self, Bevel},
    theme::lifted,
    tokens::{BEVEL_MD, BEVEL_SM, GROOVE, SPACE_1, SPACE_2, SPACE_3},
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
