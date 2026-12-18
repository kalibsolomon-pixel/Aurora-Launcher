//! Aurora design tokens (docs/aurora/UI_DESIGN.md). Every gap, padding and size on an Aurora screen comes from
//! here, on one 4 px grid, so spacing and alignment stay consistent; screens never use ad-hoc numbers.
//!
//! Spacing and sizes are in rems, so they grow with the launcher's font size (one rem is the font size, 16 px by
//! default, where every value below lands on the 4 px grid). Borders, dividers and the scrollbar gutter are
//! edges, not layout, and stay in pixels.

use gpui::{Pixels, Rems, px, rems};

/// Half a `SPACE_1`: the vertical padding of chips.
pub const SPACE_HALF: Rems = rems(0.125);
/// Icon to label, chip padding, gaps inside tight rows.
pub const SPACE_1: Rems = rems(0.25);
/// Gaps between controls in a row, list row and sidebar item padding.
pub const SPACE_2: Rems = rems(0.5);
/// Card padding, gaps between cards, page inset, header to body.
pub const SPACE_3: Rems = rems(0.75);
/// Gaps between page sections.
pub const SPACE_4: Rems = rems(1.0);
/// Large separations: empty states and dialogs.
pub const SPACE_6: Rems = rems(1.5);

/// Inline row buttons, chips and toggles.
pub const CONTROL_SM: Rems = rems(1.5);
/// Toolbar buttons, search fields and tab strip items.
pub const CONTROL_MD: Rems = rems(1.75);
/// The primary Play button and the page tab bar.
pub const CONTROL_LG: Rems = rems(2.5);
/// A segmented choice inside a strip with two pixels of padding on each side.
pub const TAB_HEIGHT: Rems = rems(1.5);

/// Short text fields, such as a `#RRGGBB` color.
pub const FIELD_SM: Rems = rems(7.5);
/// Aligned dropdowns and numeric fields in the settings inspector.
pub const SETTINGS_FIELD: Rems = rems(13.0);
/// Search fields in page toolbars.
pub const SEARCH_WIDTH: Rems = rems(13.75);
/// A stacked setting control with a full-width slider.
pub const SLIDER_FIELD_WIDTH: Rems = rems(22.0);
/// A skin library tile and its texture preview.
pub const SKIN_TILE: Rems = rems(9.0);
pub const SKIN_TEXTURE: Rems = rems(8.0);

/// Icons inline with text, such as the Settings sidebar symbols.
pub const ICON_INLINE: Rems = rems(1.25);
/// Instance icon in the sidebar and world or server icon in a Quick play row.
pub const ICON_ROW: Rems = rems(2.0);
/// Content icon beside two lines of text (mods, resource packs, shaders).
pub const ICON_LIST: Rems = rems(3.0);
/// Least height of the playtime chart; it grows to fill its card.
pub const CHART_HEIGHT: Rems = rems(10.0);
/// Room above a chart bar for its time label.
pub const CHART_LABEL: Rems = rems(1.25);

/// Instance icon and account picture in the sidebar, and Aurora's mark.
pub const ICON_SIDEBAR: Rems = rems(2.25);
/// The widest a page's content gets; wider windows centre it.
pub const CONTENT_MAX: Rems = rems(84.0);
/// Below this window width the full sidebar would crowd the play controls.
pub const COMPACT_WINDOW: Rems = rems(46.0);
/// Preferred widths before adjacent cards flow onto separate lines.
pub const PLAYTIME_WIDTH: Rems = rems(22.5);
/// A title and two lines of help keep the Worlds and Servers empty states level.
pub const QUICK_PLAY_EMPTY_HEIGHT: Rems = rems(4.25);
/// Two full lists with their actions, plus the widest sidebar and the page insets.
pub const WORLD_LISTS_WINDOW: Rems = rems(72.0);
/// Keep a usable pane below the instance header and tabs in short windows.
pub const INSTANCE_PAGE_MIN_HEIGHT: Rems = rems(30.0);
pub const INSTANCE_TILE_WIDTH: Rems = rems(17.0);

/// Instance icon in a page header.
pub const ICON_HERO: Rems = rems(3.5);
/// Instance art in Home's hero card.
pub const ICON_FEATURE: Rems = rems(4.5);

/// The split window, recessed groups and small fields use progressively tighter corners.
pub const FRAME_RADIUS: Pixels = px(10.0);
pub const CARD_RADIUS: Pixels = px(7.0);
pub const FIELD_RADIUS: Pixels = px(4.0);
pub const FRAME_STROKE: Pixels = px(3.0);
pub const SELECTION_MARK: Pixels = px(3.0);

/// Width of a scrollbar, equal to `SPACE_3` at the default font size so it sits inside a page's or well's padding
/// (shared with gpui-component).
pub const SCROLLBAR_GUTTER: Pixels = gpui_component::bevel::SCROLLBAR_GUTTER;

#[cfg(test)]
mod tests {
    use gpui_component::Size;

    #[test]
    fn library_input_padding_aligns_with_token_grid() {
        for size in [Size::XSmall, Size::Small, Size::Medium, Size::Large] {
            let px_val = size.input_px().as_f32();
            let py_val = size.input_py().as_f32();
            assert_eq!(px_val % 4.0, 0.0, "{size:?} input_px {px_val} is not on the 4 px grid");
            assert_eq!(py_val % 4.0, 0.0, "{size:?} input_py {py_val} is not on the 4 px grid");
        }
    }

    #[test]
    fn embedded_aurora_mark_has_antialiased_edges() {
        let asset = crate::Assets::get(crate::ui::AURORA_MARK_PATH).expect("missing Aurora mark");
        let renderer = gpui::SvgRenderer::new(std::sync::Arc::new(crate::Assets));
        let mark = renderer.parse_svg(&asset.data).unwrap();
        for side in [36, 45, 54, 72] {
            let size = gpui::size(side.into(), side.into());
            let image = renderer.render_parsed(&mark, gpui::SvgSize::Size(size)).unwrap();
            assert_eq!(image.size(0), size);
            let pixels = image.as_bytes(0).unwrap().chunks_exact(4);
            assert!(pixels.clone().any(|p| p[3] == 255));
            assert!(pixels.filter(|p| (1..255).contains(&p[3])).count() >= side as usize);
        }
    }
}
