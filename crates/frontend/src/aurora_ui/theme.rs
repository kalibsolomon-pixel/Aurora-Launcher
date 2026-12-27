//! Aurora's dark base theme and user-selected accent.

use std::{fs, io::Write, path::Path, rc::Rc};

use gpui::{Hsla, black, white};
use gpui_component::{Theme, ThemeConfig, ThemeSet};

/// Pale green on the launcher's gray-blue canvas.
pub const DEFAULT_THEME_COLOR: &str = "#B4E8BA";

/// Swatches offered on the Customization page, in display order.
pub const THEME_COLOR_PRESETS: [(&str, &str); 10] = [
    ("Pale green", DEFAULT_THEME_COLOR),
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
    static BUILTIN_THEME: Rc<ThemeConfig> = {
        let set: ThemeSet = serde_json::from_str(include_str!("themes.json")).expect("valid bundled theme");
        Rc::new(set.themes.into_iter().find(|theme| theme.mode.is_dark()).expect("bundled dark theme"))
    };
}

pub fn builtin_theme() -> Rc<ThemeConfig> {
    BUILTIN_THEME.with(Rc::clone)
}

/// Install the bundled example without replacing a user's existing guide.
pub(crate) fn ensure_theme_guide(folder: &Path) -> std::io::Result<()> {
    fs::create_dir_all(folder)?;
    match fs::File::create_new(folder.join("README.txt")) {
        Ok(mut file) => file.write_all(include_bytes!("theme-guide.txt")),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

/// Parses a `#RRGGBB` theme color. Anything else is rejected so a saved value can never become an odd color.
pub fn parse_theme_color(hex: &str) -> Option<Hsla> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    gpui_component::try_parse_color(hex).ok()
}

/// Lift lightness 15% toward white on hover, preserving the accent hue.
fn lifted(color: Hsla) -> Hsla {
    Hsla {
        l: color.l + (1.0 - color.l) * 0.15,
        ..color
    }
}

/// Lower lightness 25% on press.
fn deepened(color: Hsla) -> Hsla {
    Hsla {
        l: color.l * 0.75,
        ..color
    }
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

/// Use the same geometry for built-in and custom themes.
pub fn apply(theme: &mut Theme, color: Hsla) {
    theme.radius = super::tokens::FIELD_RADIUS;
    theme.radius_lg = super::tokens::FRAME_RADIUS;
    theme.tile_radius = super::tokens::CARD_RADIUS;
    theme.bevel = false;
    theme.shadow = false;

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
    let ink = accent_text(color, theme.secondary_hover);
    theme.link = ink;
    theme.link_hover = accent_text(hover, theme.secondary_hover);
    theme.link_active = accent_text(active, theme.secondary_hover);
    theme.ring = ink;
    theme.sidebar_border = theme.sidebar.blend(ink.opacity(0.28));
    theme.window_border = theme.background.blend(ink.opacity(0.30));
    theme.selection = color.opacity(0.4);
    theme.list_active = color.opacity(0.2);
    theme.list_active_border = ink;
    theme.sidebar_primary = color;
    theme.sidebar_primary_foreground = on_color;
    theme.progress_bar = color;
    theme.slider_bar = ink;
    theme.slider_thumb = ink;
    theme.switch = theme.secondary.blend(theme.foreground.opacity(0.42));
    theme.switch_thumb = theme.foreground;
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
    fn theme_folder_guide_has_a_loadable_example_and_preserves_edits() {
        let root = std::env::temp_dir().join(format!("aurora-themes-{}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        let folder = root.join("themes");
        let path = folder.join("README.txt");
        ensure_theme_guide(&folder).unwrap();
        let guide = fs::read_to_string(&path).unwrap();
        fs::write(&path, "My notes").unwrap();
        ensure_theme_guide(&folder).unwrap();
        let edited = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(folder).unwrap();
        fs::remove_dir(root).unwrap();
        assert_eq!(edited, "My notes");

        let example = &guide[guide.find('{').unwrap()..=guide.rfind('}').unwrap()];
        let mut registry = gpui_component::ThemeRegistry::default();
        registry.load_themes_from_str(example).unwrap();
        let config = &registry.themes()["Midnight"];
        assert!(config.mode.is_dark());
        let mut theme = Theme::default();
        theme.apply_config(config);
        apply(&mut theme, parse_theme_color(DEFAULT_THEME_COLOR).unwrap());
        assert_eq!(theme.background, parse_theme_color("#101525").unwrap());
        assert_eq!(theme.secondary, parse_theme_color("#202B43").unwrap());
    }

    #[test]
    fn launcher_ships_one_dark_theme_with_client_geometry() {
        let set: ThemeSet = serde_json::from_str(include_str!("themes.json")).unwrap();
        assert_eq!(set.themes.len(), 1);
        let config = builtin_theme();
        assert!(config.mode.is_dark());
        let mut theme = Theme::default();
        theme.apply_config(&config);
        let accent = parse_theme_color(DEFAULT_THEME_COLOR).unwrap();
        assert_eq!(theme.primary, accent);
        assert_eq!(theme.background, parse_theme_color("#1B2330").unwrap());
        apply(&mut theme, accent);
        assert!(!theme.bevel);
        assert_eq!(theme.radius, gpui::px(4.0));
        assert_eq!(theme.tile_radius, gpui::px(7.0));
        assert_eq!(theme.radius_lg, gpui::px(10.0));
        assert_eq!(theme.tokens.primary.color, accent);
    }

    #[test]
    fn accent_labels_are_readable_on_buttons_cards_and_badges() {
        for (_, hex) in THEME_COLOR_PRESETS {
            let accent = parse_theme_color(hex).unwrap();
            assert!(contrast(luminance(accent), luminance(on_accent(accent))) >= 4.5, "{hex}");
            for face in ["#1B2330", "#263140", "#334155", "#111924"] {
                let card = parse_theme_color(face).unwrap();
                for surface in [card, card.blend(accent.opacity(0.18))] {
                    let text = accent_text(accent, surface);
                    assert!(contrast(luminance(text), luminance(surface)) >= 4.5, "{hex} on {face}");
                }
            }
        }
        assert_eq!(on_accent(parse_theme_color(DEFAULT_THEME_COLOR).unwrap()), black());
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
