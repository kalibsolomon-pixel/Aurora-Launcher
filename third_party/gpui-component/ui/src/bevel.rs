//! Aurora's gem-facet bevel for square controls (Aurora addition). Each edge is a flat 45° chamfer made of four
//! trapezoid facets, lit from the upper left (top brightest, then left, right, bottom), with crisp creases on the
//! corner diagonals. Components paint it when [`crate::Theme::bevel`] is on.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use gpui::{
    AnyElement, App, Background, BoxShadow, Bounds, Corners, Hsla, IntoElement, ParentElement, PathBuilder, Pixels,
    RenderImage, Styled, Window, canvas, div, fill, hsla, linear_color_stop, linear_gradient, point, px, size,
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

/// Tiered ceramic glaze, shared with Aurora Client (`MaterialLighting.Glaze`, owner 2026-12-07). Gloss marks
/// emphasis, so it is tiered rather than uniform. It paints over the bevel, so pair it with [`Bevel::Raised`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glaze {
    /// Pressed, inset, disabled and flat faces, and panels.
    None,
    /// Neutral raised controls, their hover, and overlays: only a crisp lip on the edges facing the light.
    Satin,
    /// Primary actions, ON tiles and rows, and knobs: the lip, a sheen pooled toward the light, and a faint bounce
    /// on the bottom edge.
    Ceramic,
}

impl Glaze {
    /// Lip, sheen and bounce, in HSL lightness points.
    fn points(self) -> (f32, f32, f32) {
        match self {
            Glaze::None => (0.0, 0.0, 0.0),
            Glaze::Satin => (7.0, 0.0, 0.0),
            Glaze::Ceramic => (10.0, 8.0, 4.0),
        }
    }
}

/// How squarely the top and left edges face the upper-left light (the client's normalised `(.35, .75)` shadow
/// direction). The right and bottom edges face away and get no lip.
const LIP_TOP: f32 = 0.906;
const LIP_LEFT: f32 = 0.423;
/// The sheen pool: centre as a share of the width along the top edge, and radii as shares of the face.
const SHEEN_X: f32 = 0.38;
const SHEEN_RX: f32 = 0.75;
const SHEEN_RY: f32 = 0.62;

/// [`overlay`] plus a glaze. `face` is the face's top color; the glaze adds lightness points to it, so the white
/// it paints is scaled to the face's headroom, exactly as the client bakes it.
pub fn overlay_glazed(kind: Bevel, band: Pixels, glaze: Glaze, face: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            paint(bounds, kind, band, window);
            paint_glaze(bounds, glaze, face, window);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// [`wrap`] plus a glaze.
pub fn wrap_glazed(element: impl IntoElement, kind: Bevel, band: Pixels, glaze: Glaze, face: Hsla) -> AnyElement {
    div().relative().flex_none().child(element).child(overlay_glazed(kind, band, glaze, face)).into_any_element()
}

/// Paints `glaze` over `bounds`. The lip and bounce are a line half a pixel thick (at least one device pixel) that
/// fades over the next line; the sheen is a smoothstep pool that is nearly gone by the face's vertical middle, so
/// centred labels keep their contrast.
pub fn paint_glaze(bounds: Bounds<Pixels>, glaze: Glaze, face: Hsla, window: &mut Window) {
    let (lip, sheen, bounce) = glaze.points();
    if lip == 0.0 && sheen == 0.0 && bounce == 0.0 {
        return;
    }
    // Blending white at alpha `a` raises HSL lightness by `a * (1 - l)`, so `points` need `a = points / (1 - l)`.
    let headroom = (1.0 - face.l).max(0.02);
    let alpha = |points: f32| (points / 100.0 / headroom).clamp(0.0, 0.6);
    let white = |points: f32| hsla(0.0, 0.0, 1.0, alpha(points));

    let scale = window.scale_factor();
    let line = px((scale * 0.5).round().max(1.0) / scale);
    let (x, y, w, h) = (bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height);
    if w <= line * 4.0 || h <= line * 4.0 {
        return;
    }
    let mut quad = |origin_x, origin_y, width, height, points: f32| {
        if points > 0.0 {
            window.paint_quad(fill(Bounds::new(point(origin_x, origin_y), size(width, height)), white(points)));
        }
    };
    // Each edge: a full-strength line, then the next line at the average of its fade. Corners belong to the top
    // and bottom edges, as on the client's square medial diagonal.
    quad(x, y, w, line, lip * LIP_TOP);
    quad(x + line, y + line, w - line * 2.0, line, lip * LIP_TOP * 0.5);
    quad(x, y + line, line, h - line * 2.0, lip * LIP_LEFT);
    quad(x + line, y + line * 2.0, line, h - line * 4.0, lip * LIP_LEFT * 0.5);
    quad(x + line, y + h - line, w - line * 2.0, line, bounce);
    quad(x + line * 2.0, y + h - line * 2.0, w - line * 4.0, line, bounce * 0.5);

    if sheen > 0.0 {
        // The pool is defined in face-relative coordinates, so one texture stretched to the face is exact.
        let _ = window.paint_image(bounds, bounds, Corners::default(), sheen_texture(alpha(sheen)), 0, false);
    }
}

/// A white sheen pool at `peak` alpha, quantised so a handful of textures serve every face.
fn sheen_texture(peak: f32) -> Arc<RenderImage> {
    const W: u32 = 64;
    const H: u32 = 32;
    static TEXTURES: OnceLock<Mutex<HashMap<u8, Arc<RenderImage>>>> = OnceLock::new();
    let level = (peak * 255.0).round().clamp(1.0, 255.0) as u8;
    let mut textures = TEXTURES.get_or_init(Default::default).lock().unwrap_or_else(|err| err.into_inner());
    textures
        .entry(level)
        .or_insert_with(|| {
            let peak = f32::from(level) / 255.0;
            let mut image = image::RgbaImage::new(W, H);
            for (column, row, pixel) in image.enumerate_pixels_mut() {
                let u = (column as f32 + 0.5) / W as f32;
                let v = (row as f32 + 0.5) / H as f32;
                let (ex, ey) = ((u - SHEEN_X) / SHEEN_RX, v / SHEEN_RY);
                let e = (ex * ex + ey * ey).sqrt();
                let s = (1.0 - e).max(0.0);
                let a = (peak * s * s * (3.0 - 2.0 * s) * 255.0).round() as u8;
                // BGRA, straight alpha: the colour is white everywhere, so sampling never fringes.
                *pixel = image::Rgba([255, 255, 255, a]);
            }
            Arc::new(RenderImage::new([image::Frame::new(image)]))
        })
        .clone()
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
