//! Transitions follow selection changes, never data refreshes or remounts.

use std::time::{Duration, Instant};

use gpui::{App, SpringAnimation, SpringConfig, Window};

const REVEAL: Duration = Duration::from_millis(135);

struct Selection<T> {
    value: T,
    started: Option<Instant>,
}

impl<T: Clone + PartialEq> Selection<T> {
    fn opacity(&mut self, value: &T, now: Instant, reduced: bool) -> f32 {
        if self.value != *value {
            self.value.clone_from(value);
            self.started = Some(now);
        }
        let Some(started) = self.started else {
            return 1.0;
        };
        let elapsed = now.duration_since(started);
        if reduced || elapsed >= REVEAL {
            self.started = None;
            return 1.0;
        }

        // Keep the new content readable from the first frame. No old view is retained.
        let remaining = 1.0 - elapsed.as_secs_f32() / REVEAL.as_secs_f32();
        1.0 - 0.32 * remaining * remaining
    }
}

/// Call once per changing pane, outside loops. The caller location scopes the state.
#[track_caller]
pub fn reveal<T: Clone + PartialEq + 'static>(value: &T, window: &mut Window, cx: &mut App) -> f32 {
    let selection = window.use_state(cx, |_, _| Selection {
        value: value.clone(),
        started: None,
    });
    let state = selection.read(cx);
    if state.started.is_none() && state.value == *value {
        return 1.0;
    }
    let opacity = selection.update(cx, |state, cx| state.opacity(value, Instant::now(), cx.reduce_motion()));
    if opacity < 1.0 {
        window.request_animation_frame();
    }
    opacity
}

/// Critically damped, so rapid reversals continue from the current highlight.
pub fn highlight(selected: bool) -> SpringAnimation<f32> {
    SpringAnimation::new(SpringConfig::new(2500.0, 100.0, 1.0))
        .to(if selected { 1.0 } else { 0.0 })
        .with_epsilon(0.01)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraws_do_not_start_or_extend_a_reveal() {
        let now = Instant::now();
        let mut pane = Selection {
            value: 0,
            started: None,
        };
        assert_eq!(pane.opacity(&0, now, false), 1.0);
        let initial = pane.opacity(&1, now, false);
        let middle = pane.opacity(&1, now + REVEAL / 2, false);
        assert!(initial > 0.5 && initial < middle && middle < 1.0);
        assert_eq!(pane.opacity(&1, now + REVEAL, false), 1.0);
        assert!(pane.started.is_none());
    }

    #[test]
    fn interruption_selects_immediately_and_reduced_motion_cancels() {
        let now = Instant::now();
        let mut pane = Selection {
            value: 0,
            started: None,
        };
        pane.opacity(&1, now, false);
        assert!(pane.opacity(&2, now + REVEAL / 2, false) < 1.0);
        assert_eq!(pane.value, 2);
        assert_eq!(pane.opacity(&2, now + REVEAL, true), 1.0);
        assert_eq!(pane.opacity(&0, now + REVEAL, true), 1.0);
        assert!(pane.started.is_none());
    }
}
