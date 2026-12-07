//! Aurora's gem-facet bevel for square controls (Aurora addition). Each edge is a flat 45° chamfer made of four
//! trapezoid facets, lit from the upper left (top brightest, then left, right, bottom), with crisp creases on the
//! corner diagonals. Components paint it when [`crate::Theme::bevel`] is on.

use gpui::{
    AnyElement, App, Bounds, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Styled, Window, canvas, div,
    hsla, point, px,
};

use crate::ActiveTheme;

/// Band of controls up to 28 px tall, chips, checkboxes and switch parts.
pub const BAND_SM: Pixels = px(2.0);
/// Band of cards, panels, menus, dialogs and primary buttons.
pub const BAND_MD: Pixels = px(3.0);
/// A bevel never takes more than this share of an element's shorter side, so small controls keep a flat face.
pub const MAX_SHARE: f32 = 0.22;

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
            Bevel::Raised => [white(0.17), white(0.09), black(0.30), black(0.46)],
            Bevel::Inset => [black(0.50), black(0.34), white(0.07), white(0.13)],
        }
    }
}

/// Whether the active theme draws bevels.
pub fn enabled(cx: &App) -> bool {
    cx.theme().bevel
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
