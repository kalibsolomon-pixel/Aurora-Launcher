use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use rand::Rng;

use crate::{aurora_ui::tokens::CARD_RADIUS, png_render_cache::BoundedImageCache};

const INTERVAL: Duration = Duration::from_secs(30);
const FADE: Duration = Duration::from_millis(900);

// Horizontal faces from Aurora Client. The second value positions the vertical
// crop so the lights and horizon share the narrow banner (0.5 is centered).
const SCENES: &[(&str, f32)] = &[
    ("images/frozen-inlet.jpg", 0.45),
    ("images/violet-mesa.jpg", 0.50),
    ("images/alpine-ridge.jpg", 0.50),
    ("images/rose-savanna.jpg", 0.50),
    ("images/coral-dunes.jpg", 0.41),
    ("images/cherry-grove.jpg", 0.44),
    ("images/polar-ocean.jpg", 0.44),
    ("images/starlit-shore.jpg", 0.50),
];

// Keep the position across visits without keeping images or a timer alive.
struct Rotation(usize);

impl Global for Rotation {}

impl Default for Rotation {
    fn default() -> Self {
        Self(rand::thread_rng().gen_range(0..SCENES.len()))
    }
}

impl Rotation {
    fn next(&mut self) -> usize {
        let index = self.0;
        self.0 = (index + 1) % SCENES.len();
        index
    }
}

struct Backdrop {
    cache: AnyImageCache,
    current: usize,
    incoming: Option<usize>,
    started: Option<Instant>,
    _timer: Task<()>,
}

impl Backdrop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let timer = cx.spawn_in(window, async |this, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                let result = this.update_in(cx, |this, window, cx| {
                    if window.is_window_active() && !cx.reduce_motion() && this.incoming.is_none() {
                        this.incoming = Some(cx.default_global::<Rotation>().next());
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        });
        Self {
            cache: BoundedImageCache::new(2, cx).into(),
            current: cx.default_global::<Rotation>().next(),
            incoming: None,
            started: None,
            _timer: timer,
        }
    }

    fn draw(&mut self, window: &mut Window, cx: &mut App) -> Div {
        let layer = div().absolute().inset_0().size_full();
        let load = |index: usize, window: &mut Window, cx: &mut App| {
            self.cache.load(&Resource::Embedded(SCENES[index].0.into()), window, cx)
        };
        let current = load(self.current, window, cx).and_then(Result::ok);
        let base = layer.children(current.map(|image| scene(image, SCENES[self.current].1)));
        let Some(next) = self.incoming else {
            return base;
        };
        // Loading schedules a redraw. Start the fade only once the JPEG is decoded.
        let Some(result) = load(next, window, cx) else {
            return base;
        };
        let Ok(image) = result else {
            self.incoming = None;
            return base;
        };
        let elapsed = self.started.get_or_insert_with(Instant::now).elapsed();
        let incoming = scene(image, SCENES[next].1);
        if elapsed >= FADE || cx.reduce_motion() || !window.is_window_active() {
            self.current = next;
            self.incoming = None;
            self.started = None;
            return incoming;
        }
        window.request_animation_frame();
        let t = elapsed.as_secs_f32() / FADE.as_secs_f32();
        base.child(incoming.opacity(t * t * (3.0 - 2.0 * t)))
    }
}

fn scene(image: Arc<RenderImage>, position: f32) -> Div {
    let photo = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mut crop = ObjectFit::Cover.get_bounds(bounds, image.size(0));
            crop.origin.y = bounds.origin.y + (bounds.size.height - crop.size.height) * position;
            let _ = window.paint_image(bounds, crop, Corners::all(CARD_RADIUS), image, 0, false);
        },
    );
    div().absolute().inset_0().size_full().child(photo.size_full())
}

pub(super) fn background(window: &mut Window, cx: &mut App) -> Div {
    let state = window.use_state(cx, Backdrop::new);
    state.update(cx, |state, cx| state.draw(window, cx))
}

#[cfg(test)]
mod tests {
    use super::{Rotation, SCENES};

    #[test]
    fn rotation_visits_each_embedded_scene_once_before_repeating() {
        let mut rotation = Rotation::default();
        let start = rotation.0;
        let mut seen = std::collections::HashSet::new();
        for _ in SCENES {
            let (path, position) = SCENES[rotation.next()];
            assert!(seen.insert(path));
            assert!((0.0..=1.0).contains(&position));
            let asset = crate::Assets::get(path).unwrap_or_else(|| panic!("missing {path}"));
            image::load_from_memory(&asset.data).unwrap();
        }
        assert_eq!(rotation.next(), start);
    }
}
