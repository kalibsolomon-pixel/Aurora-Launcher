use super::ScrollbarHandle;
use gpui::{App, EntityId, Pixels, ScrollDelta, ScrollWheelEvent, Window, px};
use std::{cell::Cell, rc::Rc, time::Instant};

/// Share one destination across every visible row of a scrolling surface.
#[derive(Clone, Default)]
pub struct WheelScroll(Rc<WheelState>);

#[derive(Default)]
struct WheelState {
    glide: Cell<Option<Glide>>,
    scheduled: Cell<bool>,
}

const DURATION_SECONDS: f32 = 0.125;

#[derive(Clone, Copy)]
struct Glide {
    start: Instant,
    from: Pixels,
    last: Pixels,
    to: Pixels,
}

impl Glide {
    fn target(previous: Option<Self>, current: Pixels, delta: Pixels, limit: Pixels) -> Pixels {
        // Reversing the wheel discards unconsumed travel immediately.
        let base = previous
            .filter(|g| (g.last - current).abs() <= px(0.01) && (g.to > current) == (delta > px(0.)))
            .map_or(current, |g| g.to);
        (base + delta).clamp(-limit, px(0.))
    }

    fn sample(self, elapsed: f32, scale: f32) -> Pixels {
        let remaining = (1. - elapsed / DURATION_SECONDS).clamp(0., 1.);
        let y = self.to + (self.from - self.to) * remaining.powi(3);
        // Snap intermediate positions to device pixels, preserving the exact endpoint.
        let rounded = (y * scale).round() / scale;
        rounded.clamp(self.from.min(self.to), self.from.max(self.to))
    }
}

impl WheelScroll {
    pub fn cancel(&self) {
        self.0.glide.set(None);
    }

    /// Attach to the content inside the native scroll area so child controls get first refusal.
    pub fn listener<H: ScrollbarHandle + Clone>(
        &self,
        handle: &H,
        view: EntityId,
        line_height: Pixels,
    ) -> impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static + use<H> {
        let motion = self.clone();
        let handle = handle.clone();
        move |event, window, cx| {
            // Leave pixel gestures, high-resolution fractional lines and horizontal input native.
            let ScrollDelta::Lines(lines) = event.delta else {
                motion.cancel();
                return;
            };
            if cx.reduce_motion() || lines.x != 0. || lines.y == 0. || lines.y.fract() != 0. {
                motion.cancel();
                return;
            }
            let current = handle.offset().y;
            let limit = (handle.content_size().height - handle.viewport_bounds().size.height).max(px(0.));
            let previous = motion.0.glide.get();
            let to = Glide::target(previous, current, line_height * lines.y, limit);
            if to == current {
                motion.cancel();
                return;
            }
            cx.stop_propagation();
            motion.0.glide.set(Some(Glide {
                start: Instant::now(),
                from: current,
                last: current,
                to,
            }));
            if !motion.0.scheduled.replace(true) {
                motion.schedule(handle.clone(), view, window);
            }
        }
    }

    fn schedule<H: ScrollbarHandle>(&self, handle: H, view: EntityId, window: &Window) {
        let weak = Rc::downgrade(&self.0);
        window.on_next_frame(move |window, cx| {
            let Some(state) = weak.upgrade() else { return };
            state.scheduled.set(false);
            let Some(mut glide) = state.glide.take() else { return };
            let mut offset = handle.offset();
            // A scrollbar drag, keyboard selection or layout adjustment takes precedence.
            if (offset.y - glide.last).abs() > px(0.01) {
                return;
            }
            let elapsed = glide.start.elapsed().as_secs_f32();
            offset.y = if cx.reduce_motion() || elapsed >= DURATION_SECONDS {
                glide.to
            } else {
                glide.sample(elapsed, window.scale_factor())
            };
            if (offset.y - glide.last).abs() > px(0.01) {
                handle.set_offset(offset);
                cx.notify(view);
            }
            if offset.y != glide.to {
                glide.last = offset.y;
                state.glide.set(Some(glide));
                state.scheduled.set(true);
                Self(state).schedule(handle, view, window);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving() -> Glide {
        Glide {
            start: Instant::now(),
            from: px(0.),
            last: px(-30.),
            to: px(-60.),
        }
    }

    #[test]
    fn wheel_accumulates_until_reversed_or_interrupted() {
        let next = |current, delta| Glide::target(Some(moving()), px(current), px(delta), px(150.));
        assert_eq!(next(-30., -60.), px(-120.));
        assert_eq!(next(-30., 20.), px(-10.));
        assert_eq!(next(-10., -60.), px(-70.));
        assert_eq!(next(-30., -240.), px(-150.));
        assert_eq!(next(-30., 60.), px(0.));
    }

    #[test]
    fn wheel_settles_without_overshoot_at_different_scales() {
        for scale in [1., 1.25, 1.5, 2.] {
            let glide = moving();
            let mut last = glide.from;
            for frame in 1..=20 {
                let y = glide.sample(frame as f32 * DURATION_SECONDS / 20., scale);
                assert!(y <= last && y >= glide.to);
                assert_eq!((y * scale).round(), y * scale);
                last = y;
            }
            assert_eq!(last, glide.to);
        }
    }
}
