use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui_util::ResultExt;
use parking_lot::{Condvar, Mutex};
use smallvec::SmallVec;
use windows::Win32::{
    Foundation::HWND,
    Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
    System::Performance::QueryPerformanceFrequency,
};

use crate::SafeHwnd;

pub(crate) enum VsyncWake {
    Redraw {
        windows: SmallVec<[SafeHwnd; 4]>,
        invalidate_devices: bool,
    },
    Closed,
}

struct VsyncDemand {
    pending: SmallVec<[SafeHwnd; 4]>,
    active_gestures: SmallVec<[SafeHwnd; 4]>,
    invalidate_requested: bool,
    closed: bool,
}

/// Park between frames until a redraw, gesture or device change needs attention.
/// Minimized windows release their GPU intermediates in the size handler.
pub(crate) struct VsyncCoordinator {
    state: Mutex<VsyncDemand>,
    condvar: Condvar,
}

impl VsyncCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(VsyncDemand {
                pending: SmallVec::new(),
                active_gestures: SmallVec::new(),
                invalidate_requested: false,
                closed: false,
            }),
            condvar: Condvar::new(),
        }
    }

    pub(crate) fn request_frame(&self, hwnd: SafeHwnd) {
        let mut guard = self.state.lock();
        if !guard.pending.contains(&hwnd) {
            guard.pending.push(hwnd);
        }
        self.condvar.notify_one();
    }

    pub(crate) fn set_gesture_active(&self, hwnd: SafeHwnd, active: bool) {
        let mut guard = self.state.lock();
        if active {
            if !guard.active_gestures.contains(&hwnd) {
                guard.active_gestures.push(hwnd);
            }
            self.condvar.notify_one();
        } else {
            guard.active_gestures.retain(|h| *h != hwnd);
        }
    }

    pub(crate) fn request_device_invalidation(&self) {
        let mut guard = self.state.lock();
        guard.invalidate_requested = true;
        self.condvar.notify_one();
    }

    pub(crate) fn remove_window(&self, hwnd: SafeHwnd) {
        let mut guard = self.state.lock();
        guard.pending.retain(|h| *h != hwnd);
        guard.active_gestures.retain(|h| *h != hwnd);
    }

    pub(crate) fn close(&self) {
        let mut guard = self.state.lock();
        guard.closed = true;
        self.condvar.notify_all();
    }

    pub(crate) fn wait_for_demand(&self) -> VsyncWake {
        let mut guard = self.state.lock();
        loop {
            if guard.closed {
                return VsyncWake::Closed;
            }
            if !guard.pending.is_empty()
                || !guard.active_gestures.is_empty()
                || guard.invalidate_requested
            {
                let mut windows = std::mem::take(&mut guard.pending);
                for &hwnd in &guard.active_gestures {
                    if !windows.contains(&hwnd) {
                        windows.push(hwnd);
                    }
                }
                let invalidate_devices = std::mem::take(&mut guard.invalidate_requested);
                return VsyncWake::Redraw {
                    windows,
                    invalidate_devices,
                };
            }
            self.condvar.wait(&mut guard);
        }
    }
}

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // On systems that run Windows XP or later, the function will always succeed and
    // will thus never return zero.
    unsafe { QueryPerformanceFrequency(&mut frequency).unwrap() };
    frequency as u64
});

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz

pub(crate) struct VSyncProvider {
    interval: Duration,
    f: Box<dyn Fn() -> bool>,
}

impl VSyncProvider {
    pub(crate) fn new() -> Self {
        let interval = get_dwm_interval()
            .context("Failed to get DWM interval")
            .log_err()
            .unwrap_or(DEFAULT_VSYNC_INTERVAL);
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        Self { interval, f }
    }

    pub(crate) fn interval(&self) -> Duration {
        self.interval
    }

    pub(crate) fn wait_for_vsync(&self) {
        let vsync_start = Instant::now();
        let wait_succeeded = (self.f)();
        let elapsed = vsync_start.elapsed();
        // DwmFlush and DCompositionWaitForCompositorClock returns very early
        // instead of waiting until vblank when the monitor goes to sleep or is
        // unplugged (nothing to present due to desktop occlusion). We use 1ms as
        // a threshold for the duration of the wait functions and fallback to
        // Sleep() if it returns before that. This could happen during normal
        // operation for the first call after the vsync thread becomes non-idle,
        // but it shouldn't happen often.
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            std::thread::sleep(self.interval);
        }
    }
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    let interval = retrieve_duration(timing_info.qpcRefreshPeriod, *QPC_TICKS_PER_SECOND);
    // Check for interval values that are impossibly low. A 29 microsecond
    // interval was seen (from a qpcRefreshPeriod of 60).
    if interval < VSYNC_INTERVAL_THRESHOLD {
        Ok(retrieve_duration(
            timing_info.rateRefresh.uiDenominator as u64,
            timing_info.rateRefresh.uiNumerator as u64,
        ))
    } else {
        Ok(interval)
    }
}

#[inline]
fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Duration {
    let ticks_per_microsecond = ticks_per_second / 1_000_000;
    Duration::from_micros(counts / ticks_per_microsecond)
}
