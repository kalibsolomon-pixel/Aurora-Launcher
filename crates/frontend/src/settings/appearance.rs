use std::rc::Rc;

use gpui::*;
use gpui_component::{
    ActiveTheme, ThemeRegistry,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent},
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};

use crate::{component::named_dropdown::{DropdownName, NamedDropdownItem, SearchableNamedDropdown}, entity::DataEntities, icon::PandoraIcon, interface_config::InterfaceConfig, settings::{SettingGroup, SettingItem, SettingItemWidget, SettingPage, SettingsRoot}};

pub(super) fn hide_main_window(advanced: bool) -> SettingItem {
    SettingItem {
        title: t::settings::appearance::window::hide_main_window,
        description: t::settings::appearance::window::hide_main_window_desc,
        widget: SettingItemWidget::Switch(
            |cfg| cfg.hide_main_window_on_launch,
            |cfg, value| cfg.hide_main_window_on_launch = value,
        ),
        advanced,
        ..Default::default()
    }
}

pub(super) fn create_page(data: &DataEntities, window: &mut Window, cx: &mut App) -> SettingPage {
    SettingPage {
        id: "appearance",
        title: t::aurora::customization,
        symbol: "palette",
        groups: vec![
            SettingGroup {
                title: Some(t::aurora::colors),
                items: vec![
                    SettingItem {
                        title: t::aurora::theme_color,
                        description: t::aurora::theme_color_desc,
                        widget: SettingItemWidget::Any(Rc::new(|_, cx| theme_color_swatches(cx))),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::aurora::custom_color,
                        description: t::aurora::custom_color_desc,
                        widget: SettingItemWidget::Any(Rc::new(custom_color_input)),
                        align_top: true,
                        ..Default::default()
                    },
                ].into(),
                searched_items: None
            },
            SettingGroup {
                title: Some(t::aurora::advanced),
                items: vec![
                    SettingItem {
                        title: t::aurora::advanced_options,
                        description: t::aurora::advanced_desc,
                        widget: SettingItemWidget::Any(Rc::new(|_, cx| advanced_toggle(cx))),
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::base_theme,
                        description: t::settings::appearance::theme::base_theme_desc,
                        widget: create_theme_dropdown(window, cx),
                        advanced: true,
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::open_theme_folder,
                        description: t::settings::appearance::theme::open_theme_folder_desc,
                        widget: SettingItemWidget::Any(Rc::new({
                            let theme_folder = data.theme_folder.clone();
                            move |_, _| {
                                Button::new("open-theme-folder").icon(PandoraIcon::FolderOpen).label(t::settings::appearance::theme::open_theme_folder()).on_click({
                                    let theme_folder = theme_folder.clone();
                                    move |_, window, cx| {
                                        if let Err(err) = crate::aurora_ui::theme::ensure_theme_guide(&theme_folder) {
                                            log::warn!("Could not create the theme guide: {err}");
                                        }
                                        // The watcher is skipped at startup when there are no custom themes.
                                        gpui_component::ThemeRegistry::ensure_watching(cx);
                                        crate::open_folder(&theme_folder, window, cx);
                                    }
                                }).into_any_element()
                            }
                        })),
                        advanced: true,
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::font,
                        description: t::settings::appearance::theme::font_desc,
                        widget: create_font_dropdown(window, cx),
                        advanced: true,
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::theme::font_size,
                        description: t::settings::appearance::theme::font_size_desc,
                        widget: SettingItemWidget::Integer {
                            get: |cx| cx.theme().font_size.as_f32().round() as i32,
                            set: |val, cx| {
                                InterfaceConfig::get_mut(cx).set_font_size(val);
                                InterfaceConfig::apply_theme(cx, true);
                            },
                            min: Some(8),
                            max: Some(32),
                        },
                        advanced: true,
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::sidebar::show_sidebar_icons,
                        description: t::settings::appearance::sidebar::show_sidebar_icons_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.show_sidebar_icons, |cfg, val| cfg.show_sidebar_icons = val),
                        advanced: true,
                        ..Default::default()
                    },
                    SettingItem {
                        title: t::settings::appearance::window::use_os_titlebar,
                        description: t::settings::appearance::window::use_os_titlebar_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.use_os_titlebar, |cfg, val| cfg.use_os_titlebar = val),
                        advanced: true,
                        ..Default::default()
                    },
                    hide_main_window(true),
                    SettingItem {
                        title: t::settings::appearance::window::quit_when_main_window_closed,
                        description: t::settings::appearance::window::quit_when_main_window_closed_desc,
                        widget: SettingItemWidget::Switch(|cfg| cfg.quit_on_main_closed, |cfg, val| cfg.quit_on_main_closed = val),
                        advanced: true,
                        ..Default::default()
                    },
                ].into(),
                searched_items: None
            },
        ].into(),
        searched_groups: None
    }
}

/// The saved theme color, or Aurora's default.
fn current_theme_color(cx: &App) -> SharedString {
    InterfaceConfig::get(cx).theme_color.clone()
        .unwrap_or(SharedString::new_static(crate::aurora_ui::theme::DEFAULT_THEME_COLOR))
}

fn set_theme_color(hex: SharedString, cx: &mut App) {
    if current_theme_color(cx) == hex {
        return;
    }
    InterfaceConfig::get_mut(cx).theme_color = Some(hex);
    InterfaceConfig::apply_theme(cx, true);
}

/// Circular swatches. Every swatch keeps the same 2 px frame, drawn only when selected, so none shift.
fn theme_color_swatches(cx: &mut Context<SettingsRoot>) -> AnyElement {
    use crate::aurora_ui::{theme::{THEME_COLOR_PRESETS, parse_theme_color}, tokens::{CONTROL_SM, SPACE_1}};

    let current = current_theme_color(cx);
    let selected_frame = cx.theme().foreground;
    let swatches = h_flex()
        .w(crate::aurora_ui::tokens::SLIDER_FIELD_WIDTH)
        .max_w_full()
        .justify_between()
        .flex_wrap()
        .gap(SPACE_1)
        .children(THEME_COLOR_PRESETS.iter().map(|(name, hex)| {
            let color = parse_theme_color(hex).expect("presets are valid colors");
            let selected = current.eq_ignore_ascii_case(hex);
            div()
                .id(*name)
                .rounded_full()
                .flex_none()
                .p(px(2.0))
                .border_2()
                .border_color(if selected { selected_frame } else { gpui::transparent_black() })
                .cursor_pointer()
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(*name).build(window, cx))
                .on_click(move |_, _, cx| set_theme_color(SharedString::new_static(hex), cx))
                .child(div().size(CONTROL_SM).rounded_full().bg(color))
        }));
    swatches.into_any_element()
}

pub(super) fn preset_name(cx: &App) -> &'static str {
    let current = current_theme_color(cx);
    crate::aurora_ui::theme::THEME_COLOR_PRESETS.iter()
        .find(|(_, hex)| current.eq_ignore_ascii_case(hex))
        .map(|(name, _)| *name)
        .unwrap_or_else(|| t::aurora::custom_color())
}

/// Sample the chosen accent on the same image used by the Home banner.
pub(super) fn accent_preview(cx: &App) -> Div {
    use crate::aurora_ui::{tokens::{CARD_RADIUS, ICON_LIST, SPACE_2, SPACE_3}};

    let theme = cx.theme();
    let shade = theme.background.opacity(0.56);
    v_flex()
        .relative()
        .w_full()
        .min_h(rems(10.0))
        .self_stretch()
        .rounded(CARD_RADIUS)
        .border_1()
        .border_color(theme.border)
        .items_center()
        .justify_center()
        .gap(SPACE_2)
        .child(crate::pages::home::panorama())
        .child(div().absolute().inset_0().rounded(CARD_RADIUS).bg(shade))
        .child(crate::ui::aurora_mark().size(ICON_LIST))
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t::aurora::accent_preview()))
        .child(
            h_flex()
                .gap(SPACE_2)
                .child(div().size(SPACE_3).rounded_full().bg(theme.primary).border_1().border_color(theme.foreground))
                .text_color(theme.foreground)
                .font_weight(FontWeight::MEDIUM)
                .child(current_theme_color(cx)),
        )
}

/// Full HSV accent picker paired with a `#RRGGBB` input field and live color preview swatch.
fn custom_color_input(window: &mut Window, cx: &mut Context<SettingsRoot>) -> AnyElement {
    use crate::aurora_ui::{
        theme::parse_theme_color,
        components,
        tokens::{CONTROL_MD, SLIDER_FIELD_WIDTH, SPACE_1, SPACE_2},
    };
    use gpui_component::{WindowExt, notification::{Notification, NotificationType}};

    let current = current_theme_color(cx);
    let (cur_h, cur_s, cur_v) = hex_to_hsv(&current)
        .or_else(|| hex_to_hsv(crate::aurora_ui::theme::DEFAULT_THEME_COLOR))
        .expect("valid default accent");

    let mut hex_init = false;
    let hex_state = window.use_keyed_state("aurora-custom-theme-color", cx, |window, cx| {
        hex_init = true;
        let mut state = InputState::new(window, cx).placeholder(crate::aurora_ui::theme::DEFAULT_THEME_COLOR);
        state.set_value(current.clone(), window, cx);
        state
    });

    let mut sliders_init = false;
    let hsv_states = window.use_keyed_state("aurora-hsv-sliders", cx, |_, cx| {
        sliders_init = true;
        let h = cx.new(|_| SliderState::new().min(0.0).max(360.0).step(1.0).default_value(cur_h));
        let s = cx.new(|_| SliderState::new().min(0.0).max(100.0).step(1.0).default_value(cur_s));
        let v = cx.new(|_| SliderState::new().min(0.0).max(100.0).step(1.0).default_value(cur_v));
        (h, s, v, current.clone())
    });

    let (h_slider, s_slider, v_slider, last_synced) = hsv_states.read(cx).clone();

    if !hex_init && !hex_state.read(cx).focus_handle(cx).is_focused(window) && hex_state.read(cx).value() != current {
        hex_state.update(cx, |state, cx| state.set_value(current.clone(), window, cx));
    }
    if !sliders_init && last_synced != current {
        h_slider.update(cx, |s, cx| s.set_value(cur_h, window, cx));
        s_slider.update(cx, |s, cx| s.set_value(cur_s, window, cx));
        v_slider.update(cx, |s, cx| s.set_value(cur_v, window, cx));
        hsv_states.update(cx, |tuple, _| tuple.3 = current.clone());
    }

    if hex_init {
        cx.subscribe_in(&hex_state, window, |_, input, event: &InputEvent, _, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let value = input.read(cx).value().trim().to_uppercase();
            if parse_theme_color(&value).is_some() {
                set_theme_color(value.into(), cx);
            }
        })
        .detach();
    }

    if sliders_init {
        for slider in [&h_slider, &s_slider, &v_slider] {
            let hsv_tracker = hsv_states.downgrade();
            cx.subscribe_in(slider, window, move |_, _, event: &SliderEvent, _, cx| {
                let SliderEvent::Change(_) = event else {
                    return;
                };
                let Some(hsv_tracker) = hsv_tracker.upgrade() else { return };
                let (h, s, v, _) = hsv_tracker.read(cx);
                let hex: SharedString = hsv_to_hex(
                    h.read(cx).value().start(),
                    s.read(cx).value().start(),
                    v.read(cx).value().start(),
                ).into();
                hsv_tracker.update(cx, |tuple, _| tuple.3 = hex.clone());
                set_theme_color(hex, cx);
            })
            .detach();
        }
    }

    let preview_color = parse_theme_color(&current).unwrap_or(cx.theme().primary);
    let muted = cx.theme().muted_foreground;
    let h_val = h_slider.read(cx).value().start().round() as i32;
    let s_val = s_slider.read(cx).value().start().round() as i32;
    let v_val = v_slider.read(cx).value().start().round() as i32;
    // Each track shows the colors it picks between, so the sliders read as a color picker.
    let (hf, sf, vf) = (h_val as f32, s_val as f32, v_val as f32);
    let (spectrum_s, spectrum_v) = (100.0, vf.max(50.0));
    let hue_track: Vec<(Hsla, Hsla)> = (0..6)
        .map(|k| {
            let from = k as f32 * 60.0;
            (hsv_color(from, spectrum_s, spectrum_v), hsv_color(from + 60.0, spectrum_s, spectrum_v))
        })
        .collect();
    let saturation_track = vec![(hsv_color(hf, 0.0, vf), hsv_color(hf, 100.0, vf))];
    let brightness_track = vec![(hsv_color(hf, sf, 0.0), hsv_color(hf, sf, 100.0))];

    let sliders = v_flex()
        .w_full()
        .min_w_0()
        .gap(crate::aurora_ui::tokens::SPACE_3)
        .child(
            v_flex()
                .gap(SPACE_1)
                .child(
                    h_flex()
                        .justify_between()
                        .text_sm()
                        .child(t::aurora::hsv_hue())
                        .child(div().text_sm().text_color(muted).child(format!("{h_val}°"))),
                )
                .child(Slider::new(&h_slider).track_gradient(hue_track).text_color(gpui::white())),
        )
        .child(
            v_flex()
                .gap(SPACE_1)
                .child(
                    h_flex()
                        .justify_between()
                        .text_sm()
                        .child(t::aurora::hsv_saturation())
                        .child(div().text_sm().text_color(muted).child(format!("{s_val}%"))),
                )
                .child(Slider::new(&s_slider).track_gradient(saturation_track).text_color(gpui::white())),
        )
        .child(
            v_flex()
                .gap(SPACE_1)
                .child(
                    h_flex()
                        .justify_between()
                        .text_sm()
                        .child(t::aurora::hsv_brightness())
                        .child(div().text_sm().text_color(muted).child(format!("{v_val}%"))),
                )
                .child(Slider::new(&v_slider).track_gradient(brightness_track).text_color(gpui::white())),
        );

    let swatch = div().size(SPACE_2 * 2.0).rounded_full().bg(preview_color);
    v_flex()
        .w(SLIDER_FIELD_WIDTH)
        .max_w_full()
        .gap(SPACE_2)
        .child(
            h_flex()
                .gap(SPACE_2)
                .child(div().flex_1().min_w_0().child(Input::new(&hex_state).w_full().suffix(swatch)))
                .child(
                    components::action_button("copy-accent", components::ActionKind::Neutral, CONTROL_MD, cx)
                        .text_sm()
                        .child(PandoraIcon::Copy)
                        .child(t::aurora::copy_color())
                        .on_click(|_, window, cx| {
                            let hex = current_theme_color(cx).to_string();
                            cx.write_to_clipboard(ClipboardItem::new_string(hex));
                            let note: Notification = (NotificationType::Success, SharedString::from(t::aurora::color_copied())).into();
                            window.push_notification(note.autohide(true), cx);
                        }),
                ),
        )
        .child(sliders)
        .into_any_element()
}

fn hex_to_hsv(hex: &str) -> Option<(f32, f32, f32)> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&digits[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&digits[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&digits[4..6], 16).ok()? as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let h = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    let s = if max <= 1e-6 { 0.0 } else { (delta / max) * 100.0 };
    let v = max * 100.0;
    Some((h.clamp(0.0, 360.0), s.clamp(0.0, 100.0), v.clamp(0.0, 100.0)))
}

/// `hsv_to_hex` as a color. Hue in degrees, saturation and value in percent.
fn hsv_color(h: f32, s: f32, v: f32) -> Hsla {
    gpui_component::try_parse_color(&hsv_to_hex(h, s, v)).unwrap_or_default()
}

fn hsv_to_hex(h: f32, s: f32, v: f32) -> String {
    let h = h.rem_euclid(360.0);
    let s = (s / 100.0).clamp(0.0, 1.0);
    let v = (v / 100.0).clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let r = ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Expands or collapses every advanced option.
fn advanced_toggle(cx: &mut Context<SettingsRoot>) -> AnyElement {
    let expanded = InterfaceConfig::get(cx).show_advanced_customization;
    gpui_component::switch::Switch::new("aurora-advanced-toggle")
        .checked(expanded)
        .on_click(|value: &bool, _, cx| {
            InterfaceConfig::get_mut(cx).show_advanced_customization = *value;
            cx.refresh_windows();
        })
        .into_any_element()
}

fn create_theme_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    let aurora = SharedString::new_static(crate::interface_config::DEFAULT_THEME);
    let themes: Vec<_> = std::iter::once(NamedDropdownItem { name: DropdownName::Literal(aurora.clone()), item: aurora.clone() })
        .chain(ThemeRegistry::global(cx).sorted_themes()
            .iter()
            .filter(|theme| theme.mode.is_dark())
            .map(|theme| NamedDropdownItem {
                name: DropdownName::Literal(theme.name.clone()),
                item: theme.name.clone()
            }))
        .collect();

    let initial = InterfaceConfig::get(cx).active_theme.clone()
        .filter(|name| themes.iter().any(|entry| entry.item == *name))
        .unwrap_or(aurora);
    let dropdown = SearchableNamedDropdown::create_and_select(themes, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(theme_name)) = event else {
            return
        };
        InterfaceConfig::get_mut(cx).set_active_theme(theme_name.clone());
        InterfaceConfig::apply_theme(cx, true);
    }).detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        super::settings_field(Select::new(&dropdown))
    }))
}

fn create_font_dropdown(window: &mut Window, cx: &mut App) -> SettingItemWidget {
    crate::ensure_extra_fonts_loaded(cx);
    let fonts = cx.text_system().all_font_names()
        .iter().filter(|name| !name.starts_with('.')).map(|font_name| {
            let font_name = SharedString::from(font_name);
            NamedDropdownItem { name: font_name.clone().into(), item: font_name }
        }).collect();

    let initial = cx.theme().font_family.clone();
    let dropdown = SearchableNamedDropdown::create_and_select(fonts, initial, window, cx);

    cx.subscribe(&dropdown, |_, event: &SelectEvent<_>, cx| {
        let SelectEvent::Confirm(Some(font_family)) = event else {
            return
        };

        InterfaceConfig::get_mut(cx).set_font_family(font_family.clone());
        InterfaceConfig::apply_theme(cx, true);
    }).detach();

    SettingItemWidget::Any(Rc::new(move |_, _| {
        super::settings_field(Select::new(&dropdown))
    }))
}

#[cfg(test)]
mod tests {
    use super::{hex_to_hsv, hsv_to_hex};

    #[::core::prelude::v1::test]
    fn hsv_hex_round_trips_presets() {
        for (_, preset) in crate::aurora_ui::theme::THEME_COLOR_PRESETS {
            let (h, s, v) = hex_to_hsv(preset).expect("preset parses");
            let round = hsv_to_hex(h, s, v);
            let (h2, s2, v2) = hex_to_hsv(&round).expect("round-trip parses");
            assert!((h - h2).abs() <= 2.0, "hue drift for {preset} -> {round}");
            assert!((s - s2).abs() <= 2.0, "sat drift for {preset} -> {round}");
            assert!((v - v2).abs() <= 2.0, "val drift for {preset} -> {round}");
        }
        assert_eq!(hsv_to_hex(0.0, 100.0, 100.0), "#FF0000");
        assert_eq!(hsv_to_hex(120.0, 100.0, 100.0), "#00FF00");
        assert_eq!(hsv_to_hex(240.0, 100.0, 100.0), "#0000FF");
    }
}
