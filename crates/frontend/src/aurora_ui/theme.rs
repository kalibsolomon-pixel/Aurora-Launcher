//! Aurora's built-in themes (Graphite and Light) and the user's theme color, applied on top of whichever base theme
//! is active. Geometry is always square.

use std::rc::Rc;

use gpui::{Hsla, black, px, white};
use gpui_component::{Theme, ThemeConfig, ThemeMode, ThemeSet};

/// Aurora Client's factory accent, so the launcher and the Client match out of the box.
pub const DEFAULT_THEME_COLOR: &str = "#5C6BC0";

/// Swatches offered on the Customization page, in display order.
pub const THEME_COLOR_PRESETS: [(&str, &str); 9] = [
    ("Indigo", "#5C6BC0"),
    ("Blue", "#3B82F6"),
    ("Teal", "#2FB7A3"),
    ("Grass", "#5AA63A"),
    ("Gold", "#E8B923"),
    ("Redstone", "#D9452B"),
    ("Rose", "#C2497F"),
    ("Amethyst", "#8F4FD6"),
    ("Iron", "#C9CCD6"),
];

thread_local! {
    static BUILTIN_THEMES: Vec<Rc<ThemeConfig>> = serde_json::from_str::<ThemeSet>(include_str!("themes.json"))
        .expect("the bundled Aurora themes are valid")
        .themes
        .into_iter()
        .map(Rc::new)
        .collect();
}

/// Aurora Graphite for dark mode, Aurora Light for light mode.
pub fn builtin_theme(mode: ThemeMode) -> Rc<ThemeConfig> {
    BUILTIN_THEMES.with(|themes| {
        themes.iter().find(|theme| theme.mode == mode).cloned().expect("both Aurora theme modes are bundled")
    })
}

/// Parses a `#RRGGBB` theme color. Anything else is rejected so a saved value can never become an odd color.
pub fn parse_theme_color(hex: &str) -> Option<Hsla> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    gpui_component::try_parse_color(hex).ok()
}

/// The theme color lifted 15% toward white: hover states and the top of accent gradients. Only lightness changes,
/// so the hue never drifts (an HSL mix with white would pull it toward red).
pub fn lifted(color: Hsla) -> Hsla {
    Hsla { l: color.l + (1.0 - color.l) * 0.15, ..color }
}

/// The theme color deepened 25% toward black: pressed states.
pub fn deepened(color: Hsla) -> Hsla {
    Hsla { l: color.l * 0.75, ..color }
}

/// Relative luminance in linear sRGB. HSL lightness alone treats vivid blue and yellow alike.
fn luminance(color: Hsla) -> f32 {
    let rgb = color.to_rgb();
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn on_accent(color: Hsla) -> Hsla {
    let face = luminance(color);
    if contrast(face, 1.0) >= contrast(face, 0.0) {
        white()
    } else {
        black()
    }
}

/// Keep the accent hue for small links and badges, adjusting only as far as the surface needs.
pub fn accent_text(mut color: Hsla, surface: Hsla) -> Hsla {
    let background = luminance(surface);
    let step = if contrast(background, 1.0) >= contrast(background, 0.0) {
        0.04
    } else {
        -0.04
    };
    for _ in 0..=25 {
        if contrast(luminance(color), background) >= 4.5 {
            break;
        }
        color.l = (color.l + step).clamp(0.0, 1.0);
    }
    color
}

/// Forces square geometry and tints every accent role with `color`.
pub fn apply(theme: &mut Theme, color: Hsla) {
    theme.radius = px(0.0);
    theme.radius_lg = px(0.0);
    theme.tile_radius = px(0.0);
    // gpui-component's own controls paint the gem-facet bevel too.
    theme.bevel = true;

    let hover = lifted(color);
    let active = deepened(color);
    let on_color = on_accent(color);

    theme.primary = color;
    theme.primary_hover = hover;
    theme.primary_active = active;
    theme.primary_foreground = on_color;
    theme.button_primary = color;
    theme.button_primary_hover = hover;
    theme.button_primary_active = active;
    theme.button_primary_foreground = on_color;
    theme.ring = color;
    theme.selection = color.opacity(0.4);
    theme.list_active = color.opacity(0.2);
    theme.list_active_border = color;
    theme.sidebar_primary = color;
    theme.sidebar_primary_foreground = on_color;
    theme.progress_bar = color;
    theme.slider_bar = color;
    theme.drag_border = color;
    theme.drop_target = color.opacity(0.12);
    theme.chart_2 = color;
    theme.chart_1 = hover;
    theme.chart_3 = active;

    // Buttons, switches and other gpui-component controls read the token copy, so rebuild it from the tinted colors.
    theme.tokens = gpui_component::ThemeTokens::from(&theme.colors);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_themes_cover_both_modes_with_square_geometry() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let theme = builtin_theme(mode);
            assert_eq!(theme.mode, mode);
            assert_eq!(theme.radius, Some(0));
        }
    }

    #[test]
    fn accent_labels_are_readable_on_buttons_cards_and_badges() {
        for (_, hex) in THEME_COLOR_PRESETS {
            let accent = parse_theme_color(hex).unwrap();
            assert!(contrast(luminance(accent), luminance(on_accent(accent))) >= 4.5, "{hex}");
            for face in ["#2D303C", "#F4F5F9"] {
                let card = parse_theme_color(face).unwrap();
                for surface in [card, card.blend(accent.opacity(0.18))] {
                    let text = accent_text(accent, surface);
                    assert!(contrast(luminance(text), luminance(surface)) >= 4.5, "{hex} on {face}");
                }
            }
        }
        assert_eq!(on_accent(parse_theme_color(DEFAULT_THEME_COLOR).unwrap()), white());
    }

    #[test]
    fn only_hex_theme_colors_parse() {
        for (_, hex) in THEME_COLOR_PRESETS {
            assert!(parse_theme_color(hex).is_some(), "{hex}");
        }
        for bad in ["5C6BC0", "#5C6BC", "#5C6BC0FF", "red", "#GGGGGG", ""] {
            assert!(parse_theme_color(bad).is_none(), "{bad}");
        }
    }
}
