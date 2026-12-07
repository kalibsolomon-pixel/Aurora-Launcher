//! Aurora design tokens (docs/aurora/UI_DESIGN.md). Every gap, padding and size on an Aurora screen comes from
//! here, on one 4 px grid, so spacing and alignment stay consistent; screens never use ad-hoc numbers.

use gpui::{Pixels, px};

/// Icon to label, chip padding, gaps inside tight rows.
pub const SPACE_1: Pixels = px(4.0);
/// Gaps between controls in a row, list row and sidebar item padding.
pub const SPACE_2: Pixels = px(8.0);
/// Card padding, gaps between cards, page inset, header to body.
pub const SPACE_3: Pixels = px(12.0);
/// Gaps between page sections.
pub const SPACE_4: Pixels = px(16.0);
/// Large separations: empty states and dialogs.
pub const SPACE_6: Pixels = px(24.0);

/// Inline row buttons, chips and toggles.
pub const CONTROL_SM: Pixels = px(24.0);
/// Toolbar buttons, search fields and tab strip items.
pub const CONTROL_MD: Pixels = px(28.0);
/// The primary Play button.
pub const CONTROL_LG: Pixels = px(40.0);

/// Short text fields, such as a `#RRGGBB` color.
pub const FIELD_SM: Pixels = px(120.0);

/// Instance icon in the sidebar and world or server icon in a Quick play row.
pub const ICON_ROW: Pixels = px(32.0);
/// Content icon beside two lines of text (mods, resource packs, shaders).
pub const ICON_LIST: Pixels = px(48.0);
/// Height of the playtime chart.
pub const CHART_HEIGHT: Pixels = px(64.0);

/// Instance icon in a page header.
pub const ICON_HERO: Pixels = px(56.0);
/// Instance art in Home's hero card.
pub const ICON_FEATURE: Pixels = px(72.0);

/// Bevel band of controls up to `CONTROL_MD`, list icons, chips and swatches (shared with gpui-component).
pub const BEVEL_SM: Pixels = gpui_component::bevel::BAND_SM;
/// Bevel band of cards, primary buttons and header icons (shared with gpui-component).
pub const BEVEL_MD: Pixels = gpui_component::bevel::BAND_MD;
/// Bevel band of the window frame.
pub const BEVEL_FRAME: Pixels = px(6.0);

/// The groove between rows: a dark line over a light line.
pub const GROOVE: Pixels = px(2.0);

/// Width of a scrollbar, equal to `SPACE_3` so it sits inside a page's or well's padding (shared with
/// gpui-component).
pub const SCROLLBAR_GUTTER: Pixels = gpui_component::bevel::SCROLLBAR_GUTTER;
