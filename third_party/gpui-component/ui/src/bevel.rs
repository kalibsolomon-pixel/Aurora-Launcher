//! Aurora's gem-facet bevel for square controls (Aurora addition). Each edge is a flat 45° chamfer made of four
//! trapezoid facets, lit from the upper left (top brightest, then left, right, bottom), with crisp creases on the
//! corner diagonals. Components paint it when [`crate::Theme::bevel`] is on.

use gpui::{
    AnyElement, App, Background, BoxShadow, Bounds, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Styled,
    Window, canvas, div, hsla, linear_color_stop, linear_gradient, point, px,
};

use crate::ActiveTheme;

/// Band of controls up to 28 px tall, chips, checkboxes and switch parts.
pub const BAND_SM: Pixels = px(2.0);
/// Band of cards, panels, menus, dialogs and primary buttons.
pub const BAND_MD: Pixels = px(3.0);
/// A bevel never takes more than this share of an element's shorter side, so small controls keep a flat face.
pub const MAX_SHARE: f32 = 0.22;

/// Width of the scrollbar gutter: one 12 px padding step, so a scrollbar sits inside a container's padding instead
/// of over its content.
pub const SCROLLBAR_GUTTER: Pixels = px(12.0);
/// Resting scrollbar thumb, centred in the gutter.
pub const SCROLLBAR_THUMB: Pixels = px(4.0);
/// Hovered or dragged scrollbar thumb, centred in the gutter.
pub const SCROLLBAR_THUMB_ACTIVE: Pixels = px(6.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bevel {
    /// Buttons, panels, knobs and selected items stand out of the surface.
    Raised,
    /// Fields, wells and tracks are pressed into it.
    Inset,
}

impl Bevel {
    /// Facet colors in top, left, right, bottom order.
    fn facets(self) -> [Hsla; 4] {
        let white = |alpha| hsla(0.0, 0.0, 1.0, alpha);
        let black = |alpha| hsla(0.0, 0.0, 0.0, alpha);
        match self {
            // Fine facets: the gem-facet edge reads without heavy outlines.
            Bevel::Raised => [white(0.11), white(0.06), black(0.20), black(0.32)],
            Bevel::Inset => [black(0.36), black(0.24), white(0.05), white(0.09)],
        }
    }
}

/// Whether the active theme draws bevels.
pub fn enabled(cx: &App) -> bool {
    cx.theme().bevel
}

/// The face of a raised panel or selected item: a vertical gradient with the lighter tone on top.
pub fn raised_face(cx: &App) -> Background {
    let theme = cx.theme();
    let (top, bottom) =
        if theme.is_dark() { (theme.secondary_hover, theme.secondary) } else { (theme.secondary, theme.secondary_hover) };
    linear_gradient(180.0, linear_color_stop(top, 0.0), linear_color_stop(bottom, 1.0))
}

/// The soft shadow raised panels cast down and to the right.
pub fn drop_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0.0, 0.0, 0.0, 0.30),
        offset: point(px(0.0), px(3.0)),
        blur_radius: px(8.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// An overlay that paints the bevel over its parent's edges. The parent must be `relative()`; add the overlay as the
/// last child so it paints above the face. It has no hitbox, so it never takes clicks from what it covers.
pub fn overlay(kind: Bevel, band: Pixels) -> impl IntoElement {
    canvas(|_, _, _| {}, move |bounds, (), window, _| paint(bounds, kind, band, window))
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// Wraps any element so it carries a bevel without changing its behaviour.
pub fn wrap(element: impl IntoElement, kind: Bevel, band: Pixels) -> AnyElement {
    div().relative().flex_none().child(element).child(overlay(kind, band)).into_any_element()
}

/// Paints the four facets of `bounds`, clamping the band so small elements keep a flat face for their content.
pub fn paint(bounds: Bounds<Pixels>, kind: Bevel, band: Pixels, window: &mut Window) {
    let shorter = bounds.size.width.min(bounds.size.height);
    let band = band.min(shorter * MAX_SHARE);
    if band <= Pixels::ZERO {
        return;
    }
    let (x0, y0) = (bounds.origin.x, bounds.origin.y);
    let (x1, y1) = (x0 + bounds.size.width, y0 + bounds.size.height);
    let (ix0, iy0, ix1, iy1) = (x0 + band, y0 + band, x1 - band, y1 - band);
    let [top, left, right, bottom] = kind.facets();
    let facets = [
        (top, [point(x0, y0), point(x1, y0), point(ix1, iy0), point(ix0, iy0)]),
        (left, [point(x0, y0), point(ix0, iy0), point(ix0, iy1), point(x0, y1)]),
        (right, [point(x1, y0), point(x1, y1), point(ix1, iy1), point(ix1, iy0)]),
        (bottom, [point(x0, y1), point(ix0, iy1), point(ix1, iy1), point(x1, y1)]),
    ];
    for (color, corners) in facets {
        let mut builder = PathBuilder::fill();
        builder.move_to(corners[0]);
        for corner in &corners[1..] {
            builder.line_to(*corner);
        }
        builder.close();
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}
