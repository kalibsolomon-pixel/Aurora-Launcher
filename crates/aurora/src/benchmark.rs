//! A/B benchmarks compare frame times on the same instance with different Ephemera, performance
//! preset or Java worker settings.
//!
//! [`run_ab`] owns the instance's state for the whole comparison. It captures the original state before run A and
//! restores it when the comparison ends, whether both runs succeed, a run fails, the comparison is cancelled (its
//! future is dropped) or a run panics: the restore lives in [`StateGuard`]'s `Drop`.
//!
//! Metrics come from a structured report (`aurora-benchmark.json`, the frame benchmark Aurora Client and Ephemera
//! measure) or, failing that, from the same figures in the game log's diagnostics output. Recent comparisons are kept
//! in a small JSON history in the launcher's data directory.

use std::{fs, future::Future, io::Write, path::Path};

use serde::{Deserialize, Serialize};

use crate::mutation_id;

/// The report file, relative to the game directory, that Aurora Client or Ephemera writes after a benchmark run.
pub const METRICS_REPORT_FILE: &str = "aurora-benchmark.json";
/// Comparisons kept in the history file.
pub const MAX_HISTORY: usize = 20;
/// Allowed run lengths, in seconds (after the game has loaded the target).
pub const MIN_RUN_SECONDS: u32 = 15;
pub const MAX_RUN_SECONDS: u32 = 600;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BenchmarkError {
    #[error("Benchmark cancelled.")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

/// The launch preset a run uses, mirroring the launcher's performance modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PerformancePreset {
    Efficient,
    Balanced,
    Performance,
}

impl PerformancePreset {
    pub const fn display_name(self) -> &'static str {
        match self {
            PerformancePreset::Efficient => "Efficient",
            PerformancePreset::Balanced => "Balanced",
            PerformancePreset::Performance => "Performance",
        }
    }
}

/// What one side of a comparison changes. `None` keeps the instance's own setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BenchmarkConfig {
    pub ephemera_enabled: Option<bool>,
    pub preset: Option<PerformancePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduce_java_workers: Option<bool>,
}

impl BenchmarkConfig {
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        match self.ephemera_enabled {
            Some(true) => parts.push("Ephemera on".to_owned()),
            Some(false) => parts.push("Ephemera off".to_owned()),
            None => {},
        }
        if let Some(preset) = self.preset {
            parts.push(preset.display_name().to_owned());
        }
        if let Some(reduced) = self.reduce_java_workers {
            parts.push(
                if reduced {
                    "Fewer Java workers"
                } else {
                    "Default Java workers"
                }
                .to_owned(),
            );
        }
        if parts.is_empty() {
            "Current settings".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// When either run specifies workers, resolve Keep against the same pre-run preference.
/// Two Keep choices leave ordinary launch fallback rules in place for both runs.
pub fn worker_choices(choices: [Option<bool>; 2], saved: bool) -> [Option<bool>; 2] {
    if choices == [None, None] {
        choices
    } else {
        choices.map(|choice| choice.or(Some(saved)))
    }
}

/// Rejects comparisons that would measure the same thing twice or a run length outside the allowed range.
pub fn validate_request(a: &BenchmarkConfig, b: &BenchmarkConfig, run_seconds: u32) -> Result<(), BenchmarkError> {
    if !(MIN_RUN_SECONDS..=MAX_RUN_SECONDS).contains(&run_seconds) {
        return Err(BenchmarkError::Failed(format!(
            "Choose a run length between {MIN_RUN_SECONDS} and {MAX_RUN_SECONDS} seconds."
        )));
    }
    if a == b {
        return Err(BenchmarkError::Failed("Configurations A and B are the same.".into()));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricsSource {
    Report,
    GameLog,
}

/// Frame-time figures for one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameMetrics {
    pub avg_fps: f64,
    pub one_percent_low_fps: f64,
    pub p99_frame_ms: f64,
    #[serde(default)]
    pub frames: Option<u64>,
    /// Total stop-the-world GC pause during the run, when known.
    #[serde(default)]
    pub gc_pause_ms: Option<f64>,
    #[serde(default)]
    pub gc_pauses: Option<u32>,
    /// Allocation rate, when the report includes it.
    #[serde(default)]
    pub alloc_mb_per_sec: Option<f64>,
    pub source: MetricsSource,
}

impl FrameMetrics {
    fn is_plausible(&self) -> bool {
        let finite_positive = |value: f64| value.is_finite() && value > 0.0;
        finite_positive(self.avg_fps)
            && finite_positive(self.one_percent_low_fps)
            && finite_positive(self.p99_frame_ms)
            && self.avg_fps < 100_000.0
            && self.one_percent_low_fps <= self.avg_fps * 1.0001
            && self.gc_pause_ms.is_none_or(|ms| ms.is_finite() && ms >= 0.0)
            && self.alloc_mb_per_sec.is_none_or(|rate| rate.is_finite() && rate >= 0.0)
    }
}

/// The structured report. Field names follow Aurora Client's `FrameBenchmark.Stats` record; snake_case aliases are
/// accepted for other writers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetricsReport {
    #[serde(alias = "avgFps", alias = "avg_fps", alias = "average_fps")]
    average_fps: f64,
    #[serde(alias = "one_percent_low_fps")]
    one_percent_low_fps: f64,
    #[serde(alias = "p99_ms", alias = "p99FrameMs", alias = "p99_frame_ms")]
    p99_ms: f64,
    #[serde(default)]
    frames: Option<u64>,
    #[serde(default, alias = "gc_pause_ms", alias = "gcPauseTotalMs")]
    gc_pause_ms: Option<f64>,
    #[serde(default, alias = "gc_pauses", alias = "gcPauseCount")]
    gc_pauses: Option<u32>,
    #[serde(default, alias = "alloc_mb_per_sec", alias = "allocationMbPerSec")]
    alloc_mb_per_sec: Option<f64>,
}

/// Parses a structured metrics report. A report may wrap the figures in a `stats` object.
pub fn parse_metrics_report(json: &str) -> Result<FrameMetrics, BenchmarkError> {
    let invalid = |reason: String| BenchmarkError::Failed(format!("The benchmark report is invalid: {reason}"));
    let value: serde_json::Value = serde_json::from_str(json).map_err(|err| invalid(err.to_string()))?;
    let stats = value.get("stats").cloned().unwrap_or(value);
    let report: MetricsReport = serde_json::from_value(stats).map_err(|err| invalid(err.to_string()))?;
    let metrics = FrameMetrics {
        avg_fps: report.average_fps,
        one_percent_low_fps: report.one_percent_low_fps,
        p99_frame_ms: report.p99_ms,
        frames: report.frames,
        gc_pause_ms: report.gc_pause_ms,
        gc_pauses: report.gc_pauses,
        alloc_mb_per_sec: report.alloc_mb_per_sec,
        source: MetricsSource::Report,
    };
    if !metrics.is_plausible() {
        return Err(invalid("the figures are out of range".into()));
    }
    Ok(metrics)
}

fn number_before(text: &str, marker: &str) -> Option<f64> {
    let end = text.find(marker)?;
    let head = text[..end].trim_end();
    let start = head.rfind(|c: char| !(c.is_ascii_digit() || c == '.')).map_or(0, |index| index + 1);
    head[start..].parse().ok()
}

/// Parses frame figures from a game log: the last frame-benchmark result in Aurora's diagnostics output
/// (`... fps average, ... fps 1% low` followed by `frame time: ... ms p99`), plus unified JVM GC pause lines
/// (`GC(n) Pause ... 4.123ms`) logged during the session.
pub fn parse_log_metrics(log: &str) -> Option<FrameMetrics> {
    let mut found: Option<(f64, f64, Option<u64>)> = None;
    let mut p99 = None;
    let mut gc_pause_ms = 0.0;
    let mut gc_pauses = 0u32;
    for line in log.lines() {
        if let (Some(avg), Some(low)) = (number_before(line, "fps average"), number_before(line, "fps 1% low")) {
            let frames = number_before(line, "frames").map(|frames| frames as u64);
            found = Some((avg, low, frames));
            p99 = None;
        } else if found.is_some()
            && line.contains("frame time:")
            && let Some(value) = number_before(line, "ms p99")
        {
            p99 = Some(value);
        }
        if line.contains("GC(")
            && line.contains(" Pause ")
            && let Some(ms) = line
                .split_whitespace()
                .last()
                .and_then(|token| token.strip_suffix("ms"))
                .and_then(|value| value.parse::<f64>().ok())
        {
            gc_pause_ms += ms;
            gc_pauses += 1;
        }
    }
    let (avg_fps, one_percent_low_fps, frames) = found?;
    let metrics = FrameMetrics {
        avg_fps,
        one_percent_low_fps,
        p99_frame_ms: p99?,
        frames,
        gc_pause_ms: (gc_pauses > 0).then_some(gc_pause_ms),
        gc_pauses: (gc_pauses > 0).then_some(gc_pauses),
        alloc_mb_per_sec: None,
        source: MetricsSource::GameLog,
    };
    metrics.is_plausible().then_some(metrics)
}

/// One metric on both sides. `percent` is B's change relative to A.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MetricDelta {
    pub a: f64,
    pub b: f64,
    pub percent: f64,
    pub higher_is_better: bool,
}

impl MetricDelta {
    pub fn new(a: f64, b: f64, higher_is_better: bool) -> Self {
        let percent = if a.abs() > f64::EPSILON {
            (b - a) / a * 100.0
        } else {
            0.0
        };
        Self {
            a,
            b,
            percent,
            higher_is_better,
        }
    }

    /// Whether B is better than A by more than `threshold_percent`.
    pub fn b_improves(&self, threshold_percent: f64) -> bool {
        if self.higher_is_better {
            self.percent > threshold_percent
        } else {
            self.percent < -threshold_percent
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricComparison {
    pub avg_fps: MetricDelta,
    pub one_percent_low_fps: MetricDelta,
    pub p99_frame_ms: MetricDelta,
    #[serde(default)]
    pub gc_pause_ms: Option<MetricDelta>,
}

pub fn compare(a: &FrameMetrics, b: &FrameMetrics) -> MetricComparison {
    MetricComparison {
        avg_fps: MetricDelta::new(a.avg_fps, b.avg_fps, true),
        one_percent_low_fps: MetricDelta::new(a.one_percent_low_fps, b.one_percent_low_fps, true),
        p99_frame_ms: MetricDelta::new(a.p99_frame_ms, b.p99_frame_ms, false),
        gc_pause_ms: a.gc_pause_ms.zip(b.gc_pause_ms).map(|(a, b)| MetricDelta::new(a, b, false)),
    }
}

/// A finished comparison, as kept in the history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkRecord {
    pub id: String,
    pub instance_name: String,
    pub created_at_ms: u64,
    pub run_seconds: u32,
    #[serde(default)]
    pub target: Option<String>,
    pub config_a: BenchmarkConfig,
    pub config_b: BenchmarkConfig,
    pub metrics_a: FrameMetrics,
    pub metrics_b: FrameMetrics,
    pub comparison: MetricComparison,
}

impl BenchmarkRecord {
    pub fn new(
        instance_name: String,
        run_seconds: u32,
        target: Option<String>,
        config_a: BenchmarkConfig,
        config_b: BenchmarkConfig,
        metrics_a: FrameMetrics,
        metrics_b: FrameMetrics,
    ) -> Self {
        let created_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            id: format!("{created_at_ms}-{}", mutation_id()),
            instance_name,
            created_at_ms,
            run_seconds,
            target,
            config_a,
            config_b,
            comparison: compare(&metrics_a, &metrics_b),
            metrics_a,
            metrics_b,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    #[serde(default)]
    records: Vec<BenchmarkRecord>,
}

/// Recent comparisons, newest first. A missing or unreadable history is empty.
pub fn load_history(path: &Path) -> Vec<BenchmarkRecord> {
    let Ok(Some(meta)) = crate::checked_metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return Vec::new();
    }
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<History>(&bytes).ok())
        .map(|history| history.records)
        .unwrap_or_default()
}

/// Adds `record` to the front of the history, keeping at most `max` records, and writes it atomically.
pub fn append_history(
    path: &Path,
    record: BenchmarkRecord,
    max: usize,
) -> Result<Vec<BenchmarkRecord>, BenchmarkError> {
    let failed = |err: std::io::Error| BenchmarkError::Failed(format!("Could not save the benchmark history: {err}"));
    let mut records = load_history(path);
    records.retain(|existing| existing.id != record.id);
    records.insert(0, record);
    records.truncate(max);
    let parent = path.parent().ok_or_else(|| BenchmarkError::Failed("Invalid history path.".into()))?;
    if !crate::checked_directory(parent).map_err(failed)? {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    let bytes = serde_json::to_vec_pretty(&History {
        records: records.clone(),
    })
    .map_err(|err| BenchmarkError::Failed(err.to_string()))?;
    let staging = parent.join(format!(".benchmarks-{}.tmp", mutation_id()));
    let result = (|| {
        let mut file = fs::File::create_new(&staging)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, path)
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&staging);
        return Err(failed(err));
    }
    Ok(records)
}

/// Which side of the comparison is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    A,
    B,
}

/// The instance a comparison runs on.
pub trait BenchmarkTarget {
    type Snapshot;

    /// Records everything [`BenchmarkTarget::apply`] can change.
    fn capture(&mut self) -> Result<Self::Snapshot, BenchmarkError>;
    /// Apply a run relative to the original settings, including when B keeps a setting changed by A.
    fn apply(&mut self, config: &BenchmarkConfig, original: &Self::Snapshot) -> Result<(), BenchmarkError>;
    /// Puts the captured state back. Must make sure the game is no longer running first.
    fn restore(&mut self, snapshot: &Self::Snapshot) -> Result<(), BenchmarkError>;
    /// Launches the game, measures one run and stops the game.
    fn run(
        &mut self,
        side: Side,
        config: &BenchmarkConfig,
    ) -> impl Future<Output = Result<FrameMetrics, BenchmarkError>>;
}

/// Owns the target while a comparison runs and restores the captured state when dropped.
pub struct StateGuard<T: BenchmarkTarget> {
    target: T,
    snapshot: Option<T::Snapshot>,
}

impl<T: BenchmarkTarget> StateGuard<T> {
    pub fn new(mut target: T) -> Result<Self, BenchmarkError> {
        let snapshot = target.capture()?;
        Ok(Self {
            target,
            snapshot: Some(snapshot),
        })
    }

    fn apply(&mut self, config: &BenchmarkConfig) -> Result<(), BenchmarkError> {
        let original = self.snapshot.as_ref().expect("snapshot is present until finish consumes the guard");
        self.target.apply(config, original)
    }

    pub fn target(&mut self) -> &mut T {
        &mut self.target
    }

    /// Restores now and reports the result; dropping afterwards does nothing more.
    pub fn finish(mut self) -> Result<(), BenchmarkError> {
        match self.snapshot.take() {
            Some(snapshot) => self.target.restore(&snapshot),
            None => Ok(()),
        }
    }
}

impl<T: BenchmarkTarget> Drop for StateGuard<T> {
    fn drop(&mut self) {
        if let Some(snapshot) = self.snapshot.take()
            && let Err(err) = self.target.restore(&snapshot)
        {
            log::error!("Could not restore the instance after a benchmark: {err}");
        }
    }
}

/// The result of both runs.
#[derive(Debug, Clone, PartialEq)]
pub struct AbOutcome {
    pub metrics_a: FrameMetrics,
    pub metrics_b: FrameMetrics,
    pub comparison: MetricComparison,
}

/// Runs A then B on `target` and always restores the state captured before A. A failed restore is reported even when
/// both runs succeeded.
pub async fn run_ab<T: BenchmarkTarget>(
    target: T,
    a: &BenchmarkConfig,
    b: &BenchmarkConfig,
    is_cancelled: impl Fn() -> bool,
) -> Result<AbOutcome, BenchmarkError> {
    let mut guard = StateGuard::new(target)?;
    let result = async {
        let mut results = Vec::with_capacity(2);
        for (side, config) in [(Side::A, a), (Side::B, b)] {
            if is_cancelled() {
                return Err(BenchmarkError::Cancelled);
            }
            guard.apply(config)?;
            results.push(guard.target().run(side, config).await?);
        }
        let metrics_b = results.pop().expect("two runs");
        let metrics_a = results.pop().expect("two runs");
        Ok(AbOutcome {
            comparison: compare(&metrics_a, &metrics_b),
            metrics_a,
            metrics_b,
        })
    }
    .await;
    let restored = guard.finish();
    match (result, restored) {
        (Ok(outcome), Ok(())) => Ok(outcome),
        (Ok(_), Err(err)) => Err(BenchmarkError::Failed(format!(
            "Both runs finished, but the instance's original settings could not be restored: {err}"
        ))),
        (Err(err), Ok(())) => Err(err),
        (Err(err), Err(restore_err)) => Err(BenchmarkError::Failed(format!(
            "{err} The instance's original settings could not be restored either: {restore_err}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        rc::Rc,
        task::{Context, Poll, Waker},
    };

    use super::*;
    use crate::download::tests::temp_dir;

    #[derive(Debug, Clone, PartialEq)]
    struct State {
        ephemera: bool,
        preset: PerformancePreset,
    }

    #[derive(Default)]
    struct Log {
        applied: Vec<BenchmarkConfig>,
        restores: usize,
    }

    struct FakeTarget {
        state: Rc<RefCell<State>>,
        log: Rc<RefCell<Log>>,
        fail_on: Option<Side>,
        panic_on: Option<Side>,
        pending_on: Option<Side>,
    }

    impl FakeTarget {
        fn new(state: &Rc<RefCell<State>>, log: &Rc<RefCell<Log>>) -> Self {
            Self {
                state: state.clone(),
                log: log.clone(),
                fail_on: None,
                panic_on: None,
                pending_on: None,
            }
        }
    }

    fn metrics(avg: f64, low: f64, p99: f64) -> FrameMetrics {
        FrameMetrics {
            avg_fps: avg,
            one_percent_low_fps: low,
            p99_frame_ms: p99,
            frames: None,
            gc_pause_ms: None,
            gc_pauses: None,
            alloc_mb_per_sec: None,
            source: MetricsSource::Report,
        }
    }

    impl BenchmarkTarget for FakeTarget {
        type Snapshot = State;

        fn capture(&mut self) -> Result<State, BenchmarkError> {
            Ok(self.state.borrow().clone())
        }

        fn apply(&mut self, config: &BenchmarkConfig, original: &State) -> Result<(), BenchmarkError> {
            let mut state = self.state.borrow_mut();
            state.ephemera = config.ephemera_enabled.unwrap_or(original.ephemera);
            state.preset = config.preset.unwrap_or(original.preset);
            self.log.borrow_mut().applied.push(*config);
            Ok(())
        }

        fn restore(&mut self, snapshot: &State) -> Result<(), BenchmarkError> {
            *self.state.borrow_mut() = snapshot.clone();
            self.log.borrow_mut().restores += 1;
            Ok(())
        }

        fn run(
            &mut self,
            side: Side,
            _config: &BenchmarkConfig,
        ) -> impl Future<Output = Result<FrameMetrics, BenchmarkError>> {
            let fail = self.fail_on == Some(side);
            let panic = self.panic_on == Some(side);
            let pending = self.pending_on == Some(side);
            let ephemera = self.state.borrow().ephemera;
            std::future::poll_fn(move |_| {
                if panic {
                    panic!("run crashed");
                }
                if pending {
                    return Poll::Pending;
                }
                Poll::Ready(if fail {
                    Err(BenchmarkError::Failed("Minecraft exited during the run.".into()))
                } else if ephemera {
                    Ok(metrics(150.0, 90.0, 12.0))
                } else {
                    Ok(metrics(120.0, 60.0, 20.0))
                })
            })
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    fn original() -> Rc<RefCell<State>> {
        Rc::new(RefCell::new(State {
            ephemera: true,
            preset: PerformancePreset::Balanced,
        }))
    }

    const EPHEMERA_ON: BenchmarkConfig = BenchmarkConfig {
        ephemera_enabled: Some(true),
        preset: None,
        reduce_java_workers: None,
    };
    const EPHEMERA_OFF: BenchmarkConfig = BenchmarkConfig {
        ephemera_enabled: Some(false),
        preset: Some(PerformancePreset::Performance),
        reduce_java_workers: None,
    };

    #[test]
    fn keep_workers_only_uses_the_saved_value_in_an_explicit_comparison() {
        for saved in [true, false] {
            assert_eq!(worker_choices([None, None], saved), [None, None]);
            assert_eq!(worker_choices([None, Some(false)], saved), [Some(saved), Some(false)]);
            assert_eq!(worker_choices([Some(true), None], saved), [Some(true), Some(saved)]);
            assert_eq!(worker_choices([Some(false); 2], saved), [Some(false); 2]);
        }
    }

    #[test]
    fn worker_comparisons_have_distinct_labels_and_read_old_history() {
        let legacy: BenchmarkConfig = serde_json::from_str(r#"{"ephemera_enabled":true,"preset":null}"#).unwrap();
        assert_eq!(legacy, EPHEMERA_ON);
        let default = BenchmarkConfig {
            reduce_java_workers: Some(false),
            ..Default::default()
        };
        let fewer = BenchmarkConfig {
            reduce_java_workers: Some(true),
            ..Default::default()
        };
        assert!(validate_request(&default, &fewer, 60).is_ok());
        assert_eq!(default.describe(), "Default Java workers");
        assert_eq!(fewer.describe(), "Fewer Java workers");
        assert_eq!(
            serde_json::from_str::<BenchmarkConfig>(&serde_json::to_string(&fewer).unwrap()).unwrap(),
            fewer
        );
    }

    #[test]
    fn keep_in_run_b_refers_to_the_pre_benchmark_settings() {
        let state = original();
        let log = Rc::new(RefCell::new(Log::default()));
        let outcome =
            block_on(run_ab(FakeTarget::new(&state, &log), &EPHEMERA_OFF, &BenchmarkConfig::default(), || {
                false
            }))
            .unwrap();
        assert_eq!(outcome.metrics_a.avg_fps, 120.0);
        assert_eq!(outcome.metrics_b.avg_fps, 150.0);
        assert_eq!(log.borrow().restores, 1);
    }

    #[test]
    fn runs_a_then_b_and_restores_the_original_state() {
        let state = original();
        let log = Rc::new(RefCell::new(Log::default()));
        let outcome = block_on(run_ab(FakeTarget::new(&state, &log), &EPHEMERA_OFF, &EPHEMERA_ON, || false)).unwrap();
        assert_eq!(log.borrow().applied, vec![EPHEMERA_OFF, EPHEMERA_ON]);
        assert_eq!(log.borrow().restores, 1);
        assert_eq!(*state.borrow(), *original().borrow());
        assert_eq!(outcome.metrics_a.avg_fps, 120.0);
        assert_eq!(outcome.metrics_b.avg_fps, 150.0);
        assert!((outcome.comparison.avg_fps.percent - 25.0).abs() < 1e-9);
        assert!(outcome.comparison.one_percent_low_fps.b_improves(1.0));
        assert!(outcome.comparison.p99_frame_ms.b_improves(1.0));
    }

    #[test]
    fn a_failed_run_still_restores_the_original_state() {
        for side in [Side::A, Side::B] {
            let state = original();
            let log = Rc::new(RefCell::new(Log::default()));
            let mut target = FakeTarget::new(&state, &log);
            target.fail_on = Some(side);
            let error = block_on(run_ab(target, &EPHEMERA_OFF, &EPHEMERA_ON, || false)).unwrap_err();
            assert_eq!(error, BenchmarkError::Failed("Minecraft exited during the run.".into()));
            assert_eq!(log.borrow().restores, 1);
            assert_eq!(*state.borrow(), *original().borrow());
        }
    }

    #[test]
    fn cancel_panic_and_dropped_futures_restore_the_original_state() {
        let state = original();
        let log = Rc::new(RefCell::new(Log::default()));
        let cancelled = std::cell::Cell::new(false);
        let target = FakeTarget::new(&state, &log);
        // Cancelled before B starts.
        let result = block_on(run_ab(target, &EPHEMERA_OFF, &EPHEMERA_ON, || {
            let was = cancelled.get();
            cancelled.set(true);
            was
        }));
        assert_eq!(result.unwrap_err(), BenchmarkError::Cancelled);
        assert_eq!(*state.borrow(), *original().borrow());

        // The comparison future is dropped mid-run (the launcher cancels the task).
        let log = Rc::new(RefCell::new(Log::default()));
        let mut target = FakeTarget::new(&state, &log);
        target.pending_on = Some(Side::B);
        {
            let b = BenchmarkConfig {
                ephemera_enabled: Some(false),
                ..Default::default()
            };
            let mut future = Box::pin(run_ab(target, &EPHEMERA_OFF, &b, || false));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(future.as_mut().poll(&mut cx).is_pending());
            // B keeps the original preset and still needs its Ephemera change undone on drop.
            assert!(!state.borrow().ephemera);
            assert_eq!(state.borrow().preset, PerformancePreset::Balanced);
            assert_eq!(log.borrow().applied.len(), 2);
        }
        assert_eq!(log.borrow().restores, 1);
        assert_eq!(*state.borrow(), *original().borrow());

        // A run panics.
        let log = Rc::new(RefCell::new(Log::default()));
        let mut target = FakeTarget::new(&state, &log);
        target.panic_on = Some(Side::A);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            block_on(run_ab(target, &EPHEMERA_OFF, &EPHEMERA_ON, || false))
        }));
        assert!(panicked.is_err());
        assert_eq!(log.borrow().restores, 1);
        assert_eq!(*state.borrow(), *original().borrow());
    }

    #[test]
    fn parses_reports_in_client_and_snake_case_forms() {
        let client = r#"{"frames":4210,"seconds":30.0,"averageFps":140.3,"onePercentLowFps":71.9,
            "medianMs":6.9,"p95Ms":9.1,"p99Ms":14.25,"maxMs":40.0}"#;
        let metrics = parse_metrics_report(client).unwrap();
        assert_eq!(metrics.avg_fps, 140.3);
        assert_eq!(metrics.one_percent_low_fps, 71.9);
        assert_eq!(metrics.p99_frame_ms, 14.25);
        assert_eq!(metrics.frames, Some(4210));
        assert_eq!(metrics.source, MetricsSource::Report);

        let wrapped = r#"{"stats":{"avg_fps":90,"one_percent_low_fps":45,"p99_ms":25,"gc_pause_ms":120.5,"gc_pauses":14,"alloc_mb_per_sec":480}}"#;
        let metrics = parse_metrics_report(wrapped).unwrap();
        assert_eq!(metrics.gc_pause_ms, Some(120.5));
        assert_eq!(metrics.gc_pauses, Some(14));
        assert_eq!(metrics.alloc_mb_per_sec, Some(480.0));

        assert!(parse_metrics_report("{}").is_err());
        assert!(parse_metrics_report("not json").is_err());
        assert!(parse_metrics_report(r#"{"averageFps":-1,"onePercentLowFps":1,"p99Ms":1}"#).is_err());
        assert!(parse_metrics_report(r#"{"averageFps":60,"onePercentLowFps":90,"p99Ms":1}"#).is_err());
    }

    #[test]
    fn parses_the_last_benchmark_and_gc_pauses_from_a_game_log() {
        let log = "\
[12:00:01] [Render thread/INFO]: Aurora diagnostics
- 3000 frames, 100.0 fps average, 50.0 fps 1% low
- frame time: 9.00 ms median, 12.00 ms p95, 30.00 ms p99, 60.00 ms worst
[0.512s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 24M->4M(256M) 3.250ms
[1.204s][info][gc] GC(1) Pause Young (Normal) (G1 Evacuation Pause) 40M->6M(256M) 4.750ms
[12:01:00] [Render thread/INFO]: Aurora diagnostics
- 4500 frames, 150.5 fps average, 80.2 fps 1% low
- frame time: 6.50 ms median, 8.00 ms p95, 14.10 ms p99, 22.00 ms worst
";
        let metrics = parse_log_metrics(log).unwrap();
        assert_eq!(metrics.avg_fps, 150.5);
        assert_eq!(metrics.one_percent_low_fps, 80.2);
        assert_eq!(metrics.p99_frame_ms, 14.1);
        assert_eq!(metrics.frames, Some(4500));
        assert_eq!(metrics.gc_pauses, Some(2));
        assert!((metrics.gc_pause_ms.unwrap() - 8.0).abs() < 1e-9);
        assert_eq!(metrics.source, MetricsSource::GameLog);

        assert_eq!(parse_log_metrics("[12:00] Loading world\n"), None);
        // A result without its frame-time line is incomplete.
        assert_eq!(parse_log_metrics("- 10 frames, 60.0 fps average, 30.0 fps 1% low\n"), None);
    }

    #[test]
    fn deltas_respect_metric_direction() {
        let a = FrameMetrics {
            gc_pause_ms: Some(200.0),
            ..metrics(100.0, 50.0, 20.0)
        };
        let b = FrameMetrics {
            gc_pause_ms: Some(50.0),
            ..metrics(90.0, 60.0, 25.0)
        };
        let comparison = compare(&a, &b);
        assert!((comparison.avg_fps.percent + 10.0).abs() < 1e-9);
        assert!(!comparison.avg_fps.b_improves(1.0));
        assert!((comparison.one_percent_low_fps.percent - 20.0).abs() < 1e-9);
        assert!(comparison.one_percent_low_fps.b_improves(1.0));
        assert!((comparison.p99_frame_ms.percent - 25.0).abs() < 1e-9);
        assert!(!comparison.p99_frame_ms.b_improves(1.0));
        let gc = comparison.gc_pause_ms.unwrap();
        assert!((gc.percent + 75.0).abs() < 1e-9);
        assert!(gc.b_improves(1.0));
        assert_eq!(MetricDelta::new(0.0, 5.0, true).percent, 0.0);
        assert_eq!(compare(&metrics(1.0, 1.0, 1.0), &a).gc_pause_ms, None);
    }

    #[test]
    fn validates_requests_and_keeps_a_bounded_history() {
        assert!(validate_request(&EPHEMERA_ON, &EPHEMERA_OFF, 60).is_ok());
        assert!(validate_request(&EPHEMERA_ON, &EPHEMERA_ON, 60).is_err());
        assert!(validate_request(&EPHEMERA_ON, &EPHEMERA_OFF, MIN_RUN_SECONDS - 1).is_err());
        assert!(validate_request(&EPHEMERA_ON, &EPHEMERA_OFF, MAX_RUN_SECONDS + 1).is_err());
        assert_eq!(EPHEMERA_OFF.describe(), "Ephemera off, Performance");
        assert_eq!(BenchmarkConfig::default().describe(), "Current settings");

        let dir = temp_dir("benchmark-history");
        let path = dir.join("aurora").join("benchmarks.json");
        assert!(load_history(&path).is_empty());
        for index in 0..5 {
            let record = BenchmarkRecord::new(
                format!("Instance {index}"),
                60,
                Some("World".into()),
                EPHEMERA_OFF,
                EPHEMERA_ON,
                metrics(100.0, 50.0, 20.0),
                metrics(110.0 + index as f64, 55.0, 18.0),
            );
            append_history(&path, record, 3).unwrap();
        }
        let history = load_history(&path);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].instance_name, "Instance 4");
        assert!((history[0].comparison.avg_fps.percent - 14.0).abs() < 1e-9);
        fs::write(&path, b"corrupt").unwrap();
        assert!(load_history(&path).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
