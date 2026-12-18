//! Shared surfaces and controls for the split Aurora window.

use gpui::{
    AnimationExt, AnyElement, App, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Rems,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, hsla, prelude::FluentBuilder,
};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use super::{motion, theme::accent_text, tokens::*};

pub fn link_color(cx: &App) -> Hsla {
    cx.theme().link
}

/// A single quiet outline separates related controls from the window canvas.
pub fn card(cx: &App) -> Div {
    div()
        .relative()
        .rounded(CARD_RADIUS)
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .p(SPACE_4)
}

pub fn card_title(label: impl Into<SharedString>, cx: &App) -> Div {
    div().text_lg().text_color(cx.theme().foreground).font_weight(FontWeight::SEMIBOLD).child(label.into())
}

pub fn well(cx: &App) -> Div {
    div().relative().rounded(FIELD_RADIUS).bg(cx.theme().tab_bar)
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
        .rounded(CARD_RADIUS)
        .bg(warning.opacity(0.07))
        .border_1()
        .border_color(warning.opacity(0.5))
        .text_sm()
        .child(div().flex_none().text_color(warning).child(icon))
        .child(div().flex_1().min_w_0().child(text))
}

/// A single hairline between rows.
pub fn groove() -> Div {
    div().w_full().h_px().flex_none().bg(hsla(0.6, 0.24, 0.74, 0.16))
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
            .text_sm()
            .rounded(FIELD_RADIUS)
            .bg(color.opacity(0.18))
            .text_color(accent_text(color, cx.theme().secondary_hover.blend(color.opacity(0.18))))
            .child(label)
            .into_any_element()
    } else {
        well(cx)
            .border_1()
            .border_color(cx.theme().input)
            .bg(cx.theme().secondary)
            .flex()
            .flex_none()
            .px(SPACE_2)
            .py(SPACE_HALF)
            .text_sm()
            .child(label)
            .into_any_element()
    }
}

/// A heading for related controls.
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

/// A constant inset leaves the row in place when its marker appears.
pub fn selectable(selected: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let hover = theme.sidebar_accent;
    let text = theme.foreground;
    let ink = accent_text(theme.primary, theme.sidebar.blend(theme.primary.opacity(0.12)));
    div()
        .relative()
        .rounded(CARD_RADIUS)
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(CARD_RADIUS)
                .bg(theme.primary.opacity(0.12))
                .border_1()
                .border_color(ink.opacity(0.32))
                .child(
                    div()
                        .absolute()
                        .left(SPACE_HALF)
                        .top(SPACE_2)
                        .bottom(SPACE_2)
                        .w(SELECTION_MARK)
                        .rounded_full()
                        .bg(ink),
                )
                .with_spring("row-highlight", motion::highlight(selected), |face, amount| face.opacity(amount)),
        )
        .when_else(
            selected,
            |row| row.text_color(ink),
            |row| row.hover(move |style| style.bg(hover).text_color(text)),
        )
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

/// Shared action face and interaction states for launcher controls.
pub fn action_button(id: impl Into<ElementId>, kind: ActionKind, height: Rems, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let (face, text, hover, pressed) = match kind {
        ActionKind::Primary => (theme.primary, theme.primary_foreground, theme.primary_hover, theme.primary_active),
        ActionKind::Danger => (
            theme.button_danger,
            theme.button_danger_foreground,
            theme.button_danger_hover,
            theme.button_danger_active,
        ),
        ActionKind::Neutral => (theme.background, theme.foreground, theme.secondary_hover, theme.tab_bar),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(FIELD_RADIUS)
        .bg(face)
        .when(kind == ActionKind::Neutral, |this| this.border_1().border_color(theme.input))
        .gap(SPACE_2)
        .h(height)
        .px(if height.0 >= CONTROL_LG.0 { SPACE_4 } else { SPACE_3 })
        .text_color(text)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
}

/// A segmented choice changes content in place.
pub fn tab_strip(cx: &App) -> Div {
    well(cx).rounded_full().flex().flex_row().flex_none().items_center().p(SPACE_HALF)
}

pub fn tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let hover = theme.foreground;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .h(TAB_HEIGHT)
        .px(SPACE_3)
        .text_sm()
        .whitespace_nowrap()
        .relative()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(theme.tab_bar.blend(theme.primary.opacity(0.24)))
                .with_spring("tab-highlight", motion::highlight(selected), |face, amount| face.opacity(amount)),
        )
        .when_else(
            selected,
            |tab| tab.text_color(theme.link).font_weight(FontWeight::MEDIUM),
            |tab| tab.text_color(theme.muted_foreground).hover(move |style| style.text_color(hover)),
        )
        .cursor_pointer()
        .child(label.into())
}

/// Preserve the square pixel grid of pack and instance artwork.
pub fn icon_frame(art: impl IntoElement, size: Rems, cx: &App) -> AnyElement {
    well(cx)
        .border_1()
        .border_color(cx.theme().border)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .overflow_hidden()
        .child(art)
        .into_any_element()
}

/// Page navigation can wrap independently of the content below it.
pub fn page_tab_bar(_cx: &App) -> Div {
    h_flex().w_full().flex_none().flex_wrap().gap(SPACE_1)
}

pub fn page_tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let hover = theme.foreground;
    let ink = link_color(cx);
    div()
        .id(id)
        .flex()
        .flex_grow(1.0)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .h(CONTROL_LG)
        .px(SPACE_2)
        .cursor_pointer()
        .whitespace_nowrap()
        .when_else(
            selected,
            |tab| tab.text_color(ink),
            |tab| tab.text_color(theme.muted_foreground).hover(move |style| style.text_color(hover)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .h_full()
                .relative()
                .border_b(SELECTION_MARK)
                .border_color(gpui::transparent_black())
                .child(label.into())
                .child(
                    div()
                        .absolute()
                        .bottom(-SELECTION_MARK)
                        .h(SELECTION_MARK)
                        .bg(ink)
                        .with_spring("tab-marker", motion::highlight(selected), |line, amount| {
                            let inset = gpui::px(3.0 * (1.0 - amount));
                            line.left(inset).right(inset).opacity(amount)
                        }),
                ),
        )
}
