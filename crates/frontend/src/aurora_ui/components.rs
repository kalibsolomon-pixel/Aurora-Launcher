//! Aurora surfaces built only from tokens, so every screen gets the same spacing, padding and bevel.

use gpui::{
    AnyElement, App, BoxShadow, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Rems,
    SharedString, StatefulInteractiveElement, Stateful, Styled, div, hsla, linear_color_stop, linear_gradient,
    prelude::FluentBuilder, white,
};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use super::{
    bevel::{self, Bevel, Glaze},
    theme::{accent_text, lifted},
    tokens::{BEVEL_MD, BEVEL_SM, CONTROL_LG, GROOVE, ICON_HERO, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_HALF, TAB_HEIGHT},
};

/// The soft shadow raised cards and primary buttons cast down and to the right (shared with gpui-component).
pub fn drop_shadow() -> Vec<BoxShadow> {
    bevel::drop_shadow()
}

/// A raised face with the Aurora vertical gradient, without padding or bevel (shared with gpui-component).
pub fn raised_face(cx: &App) -> Div {
    div().bg(bevel::raised_face(cx))
}

/// The top color of `raised_face`, which a glaze brightens.
fn raised_face_top(cx: &App) -> Hsla {
    let theme = cx.theme();
    if theme.is_dark() { theme.secondary_hover } else { theme.secondary }
}

pub fn link_color(cx: &App) -> Hsla {
    accent_text(cx.theme().primary, cx.theme().secondary_hover)
}

/// A satin raised edge for a neutral raised control (tiered glaze, as in Aurora Client).
fn satin(band: gpui::Pixels, cx: &App) -> impl IntoElement {
    bevel::overlay_glazed(Bevel::Raised, band, Glaze::Satin, raised_face_top(cx))
}

/// The theme-color face of primary controls: the color lifted toward white at the top.
pub fn accent_face(cx: &App) -> Div {
    let color = cx.theme().primary;
    div()
        .bg(linear_gradient(180.0, linear_color_stop(lifted(color), 0.0), linear_color_stop(color, 1.0)))
        .text_color(cx.theme().primary_foreground)
}

/// A raised card: gradient face, `BEVEL_MD` edges, drop shadow and `SPACE_4` padding. Content stays inside the
/// padding, so the bevel overlay can be the first child.
pub fn card(cx: &App) -> Div {
    raised_face(cx).relative().p(SPACE_4).shadow(drop_shadow()).child(bevel::overlay(Bevel::Raised, BEVEL_MD))
}

/// A sunken well for fields, tab strips, charts and chips. Its padding is the caller's, from the tokens.
pub fn well(cx: &App) -> Div {
    div().relative().bg(cx.theme().tab_bar).child(bevel::overlay(Bevel::Inset, BEVEL_SM))
}

pub fn filter_empty(message: &'static str, reset: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .flex_grow(1.0)
        .items_center()
        .justify_center()
        .text_center()
        .py(super::tokens::SPACE_6)
        .gap(SPACE_3)
        .child(div().text_color(cx.theme().muted_foreground).child(crate::icon::PandoraIcon::Search))
        .child(div().font_weight(FontWeight::MEDIUM).child(message))
        .child(reset)
}

/// A warning the user should read before acting: an icon and text on a faint warning-tinted panel.
pub fn warning_callout(icon: impl IntoElement, text: impl IntoElement, cx: &App) -> Div {
    let warning = cx.theme().warning;
    h_flex()
        .w_full()
        .gap(SPACE_2)
        .items_start()
        .px(SPACE_3)
        .py(SPACE_2)
        .bg(warning.opacity(0.07))
        .border_1()
        .border_color(warning.opacity(0.5))
        .text_sm()
        .child(div().flex_none().text_color(warning).child(icon))
        .child(div().flex_1().min_w_0().child(text))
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
            .py(SPACE_HALF)
            .text_xs()
            .bg(color.opacity(0.18))
            .text_color(accent_text(color, cx.theme().secondary_hover.blend(color.opacity(0.18))))
            .child(label)
            .into_any_element()
    } else {
        well(cx).flex().flex_none().px(SPACE_2).py(SPACE_HALF).text_xs().child(label).into_any_element()
    }
}

/// An uppercase section heading such as "INSTANCES".
pub fn section_title(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .px(SPACE_2)
        .pt(SPACE_3)
        .pb(SPACE_1)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(label.into())
}

/// A row that can be selected (sidebar items, list rows): raised when selected, a subtle hover otherwise. Callers
/// add padding and height from the tokens.
pub fn selectable(selected: bool, cx: &App) -> Div {
    if selected {
        raised_face(cx).relative().child(satin(BEVEL_SM, cx))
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
pub fn action_button(id: impl Into<ElementId>, kind: ActionKind, height: Rems, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    // Tiered glaze: main and destructive actions are ceramic, everything else satin.
    let glaze_face = match kind {
        ActionKind::Primary => lifted(theme.primary),
        ActionKind::Danger => lifted(theme.danger),
        ActionKind::Neutral => raised_face_top(cx),
    };
    let glaze = if kind == ActionKind::Neutral { Glaze::Satin } else { Glaze::Ceramic };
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
    let large = height.0 >= CONTROL_LG.0;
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
        .child(bevel::overlay_glazed(Bevel::Raised, if large { BEVEL_MD } else { BEVEL_SM }, glaze, glaze_face))
}

/// A sunken strip that holds `tab`s. It is `CONTROL_MD` tall.
pub fn tab_strip(cx: &App) -> Div {
    well(cx).flex().flex_row().flex_none().items_center().gap(SPACE_1).p(SPACE_1)
}

/// One tab in a `tab_strip`: raised with its label in the theme color when selected, muted text otherwise. Solid
/// theme color is kept for a page's main action.
pub fn tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let base = if selected {
        raised_face(cx)
            .relative()
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .child(satin(BEVEL_SM, cx))
    } else {
        let hover = theme.foreground;
        div().relative().text_color(theme.muted_foreground).hover(move |style| style.text_color(hover))
    };
    base.id(id)
        .flex()
        .items_center()
        .h(TAB_HEIGHT)
        .px(SPACE_3)
        .text_sm()
        .cursor_pointer()
        .child(label.into())
}

/// A square, raised frame for artwork (mod, pack, world and instance icons) `size` wide. The art fills the space
/// inside the bevel band (callers size it with `size_full`), so it never runs under or past the border.
pub fn icon_frame(art: impl IntoElement, size: Rems, cx: &App) -> AnyElement {
    let band = if size.0 >= ICON_HERO.0 { BEVEL_MD } else { BEVEL_SM };
    raised_face(cx)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .p(band)
        .overflow_hidden()
        .child(art)
        .child(bevel::overlay(Bevel::Raised, band))
        .into_any_element()
}

/// Allow an extra line before adjacent tab labels run into one another.
pub fn page_tab_bar(cx: &App) -> Div {
    tab_strip(cx).w_full().flex_wrap()
}

/// One tab in a `page_tab_bar`: raised with bright, heavier text when selected, a raised hover otherwise.
pub fn page_tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let base = if selected {
        raised_face(cx)
            .relative()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.foreground)
            .child(satin(BEVEL_SM, cx))
    } else {
        let (hover_face, hover_text) = (theme.secondary, theme.foreground);
        div()
            .relative()
            .text_color(theme.muted_foreground)
            .hover(move |style| style.bg(hover_face).text_color(hover_text))
    };
    // Each tab is its label plus an equal share of the spare width, so the gaps between labels look even.
    base.id(id)
        .flex()
        .flex_grow(1.0)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .h(CONTROL_LG - SPACE_2)
        .px(SPACE_2)
        .cursor_pointer()
        .whitespace_nowrap()
        .child(label.into())
}

/// Gives any control (for example a gpui-component `Button`) Aurora's raised, satin edge.
pub fn raised(element: impl IntoElement, cx: &App) -> AnyElement {
    bevel::wrap_glazed(element, Bevel::Raised, BEVEL_SM, Glaze::Satin, raised_face_top(cx))
}

/// Gives a primary control the stronger raised edge, a ceramic glaze and drop shadow.
pub fn raised_primary(element: impl IntoElement, cx: &App) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .shadow(drop_shadow())
        .child(element)
        .child(bevel::overlay_glazed(Bevel::Raised, BEVEL_MD, Glaze::Ceramic, lifted(cx.theme().primary)))
        .into_any_element()
}
