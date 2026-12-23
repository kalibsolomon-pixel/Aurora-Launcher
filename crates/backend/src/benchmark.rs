//! Benchmark runs use temporary launch settings. Only comparisons that toggle Ephemera need to
//! inspect and restore its JARs. The state guard also stops the game on a failed or cancelled run.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use aurora::{
    Product,
    benchmark::{
        self, BenchmarkConfig, BenchmarkError, BenchmarkRecord, BenchmarkTarget, FrameMetrics, PerformancePreset, Side,
    },
    conflicts,
};
use bridge::{
    instance::{ContentFolder, InstanceID, InstanceStatus},
    message::{
        BenchmarkComparison, BenchmarkMetricDelta, BenchmarkMetrics, BenchmarkRequest, BenchmarkVariant,
        MessageToFrontend, QuickPlayLaunch,
    },
    modal_action::{ModalAction, ProgressTrackerFinishType},
};
use schema::{
    backend_config::BackendConfig,
    instance::{InstanceConfiguration, PerformanceMode},
    loader::Loader,
};

use crate::{
    BackendState,
    aurora_mods::{set_mod_enabled_in_dir, strip_disabled_suffix},
    instance::Instance,
};

/// How long the game gets to close after the run before it is killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(45);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const MAX_LOG_TAIL_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOAD_SECONDS: u32 = 300;

pub(crate) fn to_preset(mode: PerformanceMode) -> PerformancePreset {
    match mode {
        PerformanceMode::Efficient => PerformancePreset::Efficient,
        PerformanceMode::Balanced => PerformancePreset::Balanced,
        PerformanceMode::Performance => PerformancePreset::Performance,
    }
}

pub(crate) fn from_preset(preset: PerformancePreset) -> PerformanceMode {
    match preset {
        PerformancePreset::Efficient => PerformanceMode::Efficient,
        PerformancePreset::Balanced => PerformanceMode::Balanced,
        PerformancePreset::Performance => PerformanceMode::Performance,
    }
}

pub(crate) fn to_config(variant: BenchmarkVariant) -> BenchmarkConfig {
    BenchmarkConfig {
        ephemera_enabled: variant.ephemera_enabled,
        preset: variant.performance_mode.map(to_preset),
        reduce_java_workers: variant.reduce_java_workers,
    }
}

/// A default-worker run only needs the extra Java checks if the other side requests fewer workers.
pub(crate) struct BenchmarkLaunch {
    pub config: BenchmarkConfig,
    pub require_worker_support: bool,
    /// Ephemera on against off. Both runs then get the same Java settings, so the result shows only the mod.
    pub compares_ephemera: bool,
}

fn check_worker_request(
    configs: [BenchmarkConfig; 2],
    saved: &InstanceConfiguration,
    global: &BackendConfig,
    available: usize,
    inherited: bool,
) -> Result<bool, Arc<str>> {
    if !configs.iter().any(|config| config.reduce_java_workers == Some(true)) {
        return Ok(false);
    }
    if aurora::performance::reduced_processor_count(available).is_none() {
        return Err(Arc::from("Reducing Java workers requires at least six available logical CPUs."));
    }
    let mut launch = saved.clone();
    crate::launch::apply_global_launch_defaults(&mut launch, global);
    if inherited
        || launch
            .jvm_flags
            .is_some_and(|flags| flags.enabled && aurora::performance::custom_worker_options(&flags.flags))
    {
        return Err(Arc::from(
            "Check custom thread counts and options files in the instance, launcher defaults and Java environment before comparing Java workers.",
        ));
    }
    Ok(true)
}

fn to_bridge_metrics(metrics: &FrameMetrics) -> BenchmarkMetrics {
    BenchmarkMetrics {
        avg_fps: metrics.avg_fps,
        one_percent_low_fps: metrics.one_percent_low_fps,
        p99_frame_ms: metrics.p99_frame_ms,
        gc_pause_ms: metrics.gc_pause_ms,
        from_game_log: metrics.source == benchmark::MetricsSource::GameLog,
    }
}

fn to_bridge_delta(delta: benchmark::MetricDelta) -> BenchmarkMetricDelta {
    BenchmarkMetricDelta {
        a: delta.a,
        b: delta.b,
        percent: delta.percent,
        higher_is_better: delta.higher_is_better,
    }
}

pub(crate) fn to_bridge_comparison(record: &BenchmarkRecord) -> BenchmarkComparison {
    BenchmarkComparison {
        id: Arc::from(record.id.as_str()),
        instance_name: Arc::from(record.instance_name.as_str()),
        created_at_ms: record.created_at_ms,
        run_seconds: record.run_seconds,
        target: record.target.as_deref().map(Arc::from),
        label_a: Arc::from(record.config_a.describe()),
        label_b: Arc::from(record.config_b.describe()),
        metrics_a: to_bridge_metrics(&record.metrics_a),
        metrics_b: to_bridge_metrics(&record.metrics_b),
        avg_fps: to_bridge_delta(record.comparison.avg_fps),
        one_percent_low_fps: to_bridge_delta(record.comparison.one_percent_low_fps),
        p99_frame_ms: to_bridge_delta(record.comparison.p99_frame_ms),
        gc_pause_ms: record.comparison.gc_pause_ms.map(to_bridge_delta),
    }
}

fn quick_play_label(quick_play: &Option<QuickPlayLaunch>) -> Option<String> {
    quick_play.as_ref().map(|target| match target {
        QuickPlayLaunch::Singleplayer(world) => format!("World {}", world.to_string_lossy()),
        QuickPlayLaunch::Multiplayer(server) => format!("Server {}", server.to_string_lossy()),
        QuickPlayLaunch::Realms(realm) => format!("Realm {}", realm.to_string_lossy()),
    })
}

/// Reads the newest metrics written after `since`: the structured report first, then the game log.
pub(crate) fn read_run_metrics(game_dir: &Path, since: SystemTime) -> Result<FrameMetrics, BenchmarkError> {
    let fresh = |path: &Path| {
        std::fs::symlink_metadata(path).ok().filter(|meta| {
            meta.is_file()
                && !crate::storage::is_reparse_or_symlink(meta)
                && meta.modified().is_ok_and(|modified| modified >= since)
        })
    };
    let report = game_dir.join(benchmark::METRICS_REPORT_FILE);
    let mut report_error = None;
    if let Some(meta) = fresh(&report) {
        if meta.len() > 1024 * 1024 {
            report_error = Some("The benchmark report is too large.".to_owned());
        } else {
            match std::fs::read_to_string(&report).map_err(|err| BenchmarkError::Failed(err.to_string())) {
                Ok(json) => match benchmark::parse_metrics_report(&json) {
                    Ok(metrics) => return Ok(metrics),
                    Err(err) => report_error = Some(err.to_string()),
                },
                Err(err) => report_error = Some(err.to_string()),
            }
        }
    }
    let log = game_dir.join("logs").join("latest.log");
    if fresh(&log).is_some()
        && let Some(metrics) = benchmark::parse_log_metrics(&aurora::crash::read_bounded_tail(&log, MAX_LOG_TAIL_BYTES))
    {
        return Ok(metrics);
    }
    Err(BenchmarkError::Failed(match report_error {
        Some(error) => error,
        None => "No frame metrics were recorded. Run Aurora's frame benchmark (diagnostics) while the game is \
                 running so it writes aurora-benchmark.json or its result to the game log."
            .to_owned(),
    }))
}

/// The original state a comparison restores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceSnapshot {
    /// Ephemera JARs by their enabled file name, with whether each was enabled.
    ephemera: Option<BTreeMap<String, bool>>,
}

/// Puts each Ephemera JAR in `mods_dir` back to its state in `original`. JARs not in the snapshot are left alone.
fn restore_ephemera(mods_dir: &Path, original: &BTreeMap<String, bool>) -> Result<(), String> {
    let mut problems = Vec::new();
    for entry in conflicts::scan_mods_dir(mods_dir) {
        if Product::from_mod_id(&entry.info.id) != Some(Product::Ephemera) {
            continue;
        }
        let base = strip_disabled_suffix(&entry.file_name).unwrap_or(&entry.file_name);
        if let Some(&enabled) = original.get(base)
            && enabled != entry.enabled
            && let Err(err) = set_mod_enabled_in_dir(mods_dir, &entry.file_name, enabled)
        {
            problems.push(err);
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

fn capture_ephemera(mods_dir: &Path) -> BTreeMap<String, bool> {
    conflicts::scan_mods_dir(mods_dir)
        .into_iter()
        .filter(|entry| Product::from_mod_id(&entry.info.id) == Some(Product::Ephemera))
        .map(|entry| {
            let base = strip_disabled_suffix(&entry.file_name).unwrap_or(&entry.file_name).to_owned();
            (base, entry.enabled)
        })
        .collect()
}

/// Asks the game to close, then waits (blocking) until it has stopped and its mods folder is back in place.
fn stop_game_blocking(backend: &BackendState, id: InstanceID) -> Result<(), BenchmarkError> {
    let status = || {
        let state = backend.instance_state.read();
        state.instances.get(id).map(|instance| (instance.status(), instance.frozen_mods_folder))
    };
    let deadline = Instant::now() + STOP_TIMEOUT;
    let mut asked = false;
    loop {
        match status() {
            None | Some((InstanceStatus::NotRunning, false)) => return Ok(()),
            Some((InstanceStatus::Running | InstanceStatus::Stopping, _)) if !asked => {
                backend.kill_instance(id);
                asked = true;
            },
            _ => {},
        }
        if Instant::now() >= deadline {
            return Err(BenchmarkError::Failed("Minecraft did not close after the benchmark run.".into()));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

struct InstanceBenchmark {
    backend: Arc<BackendState>,
    id: InstanceID,
    require_worker_support: bool,
    compare_ephemera: bool,
    mods_dir: PathBuf,
    game_dir: PathBuf,
    quick_play: Option<QuickPlayLaunch>,
    run_seconds: u32,
    load_seconds: u32,
    modal_action: ModalAction,
}

impl InstanceBenchmark {
    fn status(&self) -> Option<(InstanceStatus, bool)> {
        let state = self.backend.instance_state.read();
        state
            .instances
            .get(self.id)
            .map(|instance| (instance.status(), instance.frozen_mods_folder))
    }

    fn is_stopped(&self) -> bool {
        self.status()
            .is_none_or(|(status, frozen)| status == InstanceStatus::NotRunning && !frozen)
    }

    fn track(&self, title: String) -> bridge::modal_action::ProgressTracker {
        self.modal_action.push_tracker(Arc::from(title))
    }
}

impl BenchmarkTarget for InstanceBenchmark {
    type Snapshot = InstanceSnapshot;

    fn capture(&mut self) -> Result<InstanceSnapshot, BenchmarkError> {
        if self.status().is_none() {
            return Err(BenchmarkError::Failed("The instance no longer exists.".into()));
        }
        Ok(InstanceSnapshot {
            ephemera: self.compare_ephemera.then(|| capture_ephemera(&self.mods_dir)),
        })
    }

    fn apply(&mut self, config: &BenchmarkConfig, original: &InstanceSnapshot) -> Result<(), BenchmarkError> {
        if !self.is_stopped() {
            return Err(BenchmarkError::Failed(
                "Close Minecraft before the benchmark changes the instance.".into(),
            ));
        }
        let Some(ephemera) = &original.ephemera else {
            return Ok(());
        };
        if ephemera.is_empty() {
            return Err(BenchmarkError::Failed("Ephemera isn't installed on this instance.".into()));
        }
        let target = ephemera
            .iter()
            .map(|(name, original)| (name.clone(), config.ephemera_enabled.unwrap_or(*original)))
            .collect();
        restore_ephemera(&self.mods_dir, &target).map_err(BenchmarkError::Failed)?;
        tokio::task::spawn(Instance::load_content(self.backend.clone(), self.id, ContentFolder::Mods));
        Ok(())
    }

    fn restore(&mut self, snapshot: &InstanceSnapshot) -> Result<(), BenchmarkError> {
        let stopped = stop_game_blocking(&self.backend, self.id);
        let Some(ephemera) = &snapshot.ephemera else {
            return stopped;
        };
        let mods = restore_ephemera(&self.mods_dir, ephemera).map_err(BenchmarkError::Failed);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(Instance::load_content(self.backend.clone(), self.id, ContentFolder::Mods));
        }
        let problems: Vec<String> =
            [stopped, mods].into_iter().filter_map(Result::err).map(|err| err.to_string()).collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(BenchmarkError::Failed(problems.join(" ")))
        }
    }

    fn run(
        &mut self,
        side: Side,
        config: &BenchmarkConfig,
    ) -> impl Future<Output = Result<FrameMetrics, BenchmarkError>> {
        let label = match side {
            Side::A => "A",
            Side::B => "B",
        };
        let description = config.describe();
        async move {
            let tracker = self.track(format!("Run {label}: {description}"));
            let total = (self.load_seconds + self.run_seconds) as usize;
            tracker.set_total(total);
            let result = async {
                let started_at = SystemTime::now();
                if self.modal_action.has_requested_cancel() {
                    return Err(BenchmarkError::Cancelled);
                }
                let launch = self.modal_action.child_with_shared_progress();
                let settings = BenchmarkLaunch {
                    config: *config,
                    require_worker_support: self.require_worker_support,
                    compares_ephemera: self.compare_ephemera,
                };
                self.backend
                    .start_instance(self.id, self.quick_play.clone(), false, None, launch.clone(), Some(settings))
                    .await;
                if self.modal_action.has_requested_cancel() {
                    return Err(BenchmarkError::Cancelled);
                }
                if let Some(error) = launch.get_error_message() {
                    return Err(BenchmarkError::Failed(format!("Run {label} could not launch: {error}")));
                }
                if self.status().is_none_or(|(status, _)| status == InstanceStatus::NotRunning) {
                    return Err(BenchmarkError::Failed(format!("Run {label} did not start Minecraft.")));
                }
                let begin = Instant::now();
                loop {
                    if self.modal_action.has_requested_cancel() {
                        return Err(BenchmarkError::Cancelled);
                    }
                    let elapsed = begin.elapsed().as_secs() as usize;
                    tracker.set_count(elapsed.min(total));
                    if elapsed >= total {
                        break;
                    }
                    if self.status().is_none_or(|(status, _)| status == InstanceStatus::NotRunning) {
                        return Err(BenchmarkError::Failed(format!("Minecraft closed during run {label}.")));
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                // This runs on the benchmark's own blocking thread, so waiting here blocks nothing else.
                stop_game_blocking(&self.backend, self.id)?;
                read_run_metrics(&self.game_dir, started_at)
            }
            .await;
            tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
            result
        }
    }
}

impl BackendState {
    /// Runs an A/B comparison. Only one benchmark runs per instance, and nothing else may change its mods meanwhile.
    pub async fn run_benchmark(
        self: &Arc<Self>,
        id: InstanceID,
        request: BenchmarkRequest,
        modal_action: ModalAction,
    ) -> Result<BenchmarkComparison, Arc<str>> {
        let mut config_a = to_config(request.config_a);
        let mut config_b = to_config(request.config_b);
        if request.load_seconds > MAX_LOAD_SECONDS {
            return Err(Arc::from(format!("Allow at most {MAX_LOAD_SECONDS} seconds for loading.")));
        }
        let (name, root_path, game_dir, require_worker_support) = {
            let _maintenance = self
                .maintenance
                .try_acquire()
                .map_err(|_| Arc::from("Another maintenance operation is active."))?;
            let mut state = self.instance_state.write();
            let instance = state.instances.get_mut(id).ok_or_else(|| Arc::<str>::from("Instance not found."))?;
            if instance.is_running_or_launching() || instance.frozen_mods_folder {
                return Err(Arc::from("Close Minecraft before starting a benchmark."));
            }
            let saved = instance.configuration.get();
            if saved.loader != Loader::Fabric {
                return Err(Arc::from("Benchmarks need a Fabric instance."));
            }
            // Resolve Keep against the same saved choices for both runs before checking for duplicates.
            if config_a.preset.is_some() || config_b.preset.is_some() {
                let current = to_preset(saved.performance_mode);
                config_a.preset.get_or_insert(current);
                config_b.preset.get_or_insert(current);
            }
            [config_a.reduce_java_workers, config_b.reduce_java_workers] = benchmark::worker_choices(
                [config_a.reduce_java_workers, config_b.reduce_java_workers],
                saved.reduce_java_workers,
            );
            benchmark::validate_request(&config_a, &config_b, request.run_seconds)
                .map_err(|err| Arc::from(err.to_string()))?;
            let require_worker_support = check_worker_request(
                [config_a, config_b],
                saved,
                self.config.lock().get(),
                std::thread::available_parallelism().map_or(0, |count| count.get()),
                aurora::performance::inherited_worker_options(),
            )?;
            (
                instance.name.to_string(),
                instance.root_path.clone(),
                instance.dot_minecraft_path.clone(),
                require_worker_support,
            )
        };
        if *game_dir != *root_path.join(".minecraft") {
            return Err(Arc::from("The game folder is outside the instance's folder."));
        }
        if !self.benchmarking.lock().insert(id) {
            return Err(Arc::from("A benchmark is already running on this instance."));
        }
        let this = self.clone();
        // The backend can be idle between runs. Keep Aurora alive through the final restore.
        let _benchmarking = scopeguard::guard(self.quit_coordinator.fork(), move |hold| {
            this.benchmarking.lock().remove(&id);
            hold.set_can_quit(true);
        });

        let target = InstanceBenchmark {
            backend: self.clone(),
            id,
            require_worker_support,
            compare_ephemera: config_a.ephemera_enabled.is_some() || config_b.ephemera_enabled.is_some(),
            mods_dir: game_dir.join("mods"),
            game_dir: game_dir.to_path_buf(),
            quick_play: request.quick_play.clone(),
            run_seconds: request.run_seconds,
            load_seconds: request.load_seconds,
            modal_action: modal_action.clone(),
        };
        // The runner blocks while restoring (waiting for the game to close), so it runs on a blocking thread.
        let handle = tokio::runtime::Handle::current();
        let cancel = modal_action.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            handle.block_on(benchmark::run_ab(target, &config_a, &config_b, || cancel.has_requested_cancel()))
        })
        .await
        .map_err(|err| Arc::<str>::from(format!("The benchmark stopped unexpectedly: {err}")))?
        .map_err(|err| Arc::<str>::from(err.to_string()))?;

        let record = BenchmarkRecord::new(
            name,
            request.run_seconds,
            quick_play_label(&request.quick_play),
            config_a,
            config_b,
            outcome.metrics_a,
            outcome.metrics_b,
        );
        let comparison = to_bridge_comparison(&record);
        let history = self.benchmark_history_path();
        let saved =
            tokio::task::spawn_blocking(move || benchmark::append_history(&history, record, benchmark::MAX_HISTORY))
                .await;
        if let Ok(Err(err)) | Err(err) = saved.map_err(|err| BenchmarkError::Failed(err.to_string())) {
            log::warn!("{err}");
        }
        self.send.send(MessageToFrontend::Refresh);
        Ok(comparison)
    }

    fn benchmark_history_path(&self) -> PathBuf {
        self.directories.root_launcher_dir.join("aurora").join("benchmarks.json")
    }

    pub fn benchmark_history(&self, id: InstanceID) -> Vec<BenchmarkComparison> {
        let Some(name) = self.instance_state.read().instances.get(id).map(|instance| instance.name.to_string()) else {
            return Vec::new();
        };
        benchmark::load_history(&self.benchmark_history_path())
            .iter()
            .filter(|record| record.instance_name == name)
            .map(to_bridge_comparison)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aurora-backend-benchmark-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ephemera_jar() -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(
            &mut writer,
            br#"{"schemaVersion":1,"id":"ephemera","version":"0.9.0","name":"Ephemera"}"#,
        )
        .unwrap();
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn ephemera_state_round_trips_through_toggles() {
        let dir = temp_dir("toggle");
        fs::write(dir.join("ephemera-0.9.0.jar"), ephemera_jar()).unwrap();
        fs::write(dir.join("lithium.jar"), b"not a fabric jar").unwrap();
        let original = capture_ephemera(&dir);
        assert_eq!(original, BTreeMap::from([("ephemera-0.9.0.jar".to_owned(), true)]));

        // Benchmark side A turns it off...
        let off = original.keys().map(|name| (name.clone(), false)).collect();
        restore_ephemera(&dir, &off).unwrap();
        assert!(dir.join("ephemera-0.9.0.jar.disabled").is_file());
        assert!(!dir.join("ephemera-0.9.0.jar").exists());
        // ...and restoring puts the original back, leaving other mods untouched.
        restore_ephemera(&dir, &original).unwrap();
        assert!(dir.join("ephemera-0.9.0.jar").is_file());
        assert!(!dir.join("ephemera-0.9.0.jar.disabled").exists());
        assert_eq!(fs::read(dir.join("lithium.jar")).unwrap(), b"not a fabric jar");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn worker_checks_only_apply_when_either_side_requests_fewer_workers() {
        let mut saved = InstanceConfiguration::new("1.21.11".into(), Loader::Fabric);
        saved.reduce_java_workers = true;
        let mut global = BackendConfig::default();
        let default = BenchmarkConfig {
            reduce_java_workers: Some(false),
            ..Default::default()
        };
        let fewer = BenchmarkConfig {
            reduce_java_workers: Some(true),
            ..Default::default()
        };
        let other_preset = BenchmarkConfig {
            preset: Some(PerformancePreset::Balanced),
            ..default
        };
        assert!(!check_worker_request([default, other_preset], &saved, &global, 4, true).unwrap());
        for configs in [[default, fewer], [fewer, default], [fewer, fewer]] {
            assert!(check_worker_request(configs, &saved, &global, 4, false).is_err());
            assert!(check_worker_request(configs, &saved, &global, 8, true).is_err());
            assert!(check_worker_request(configs, &saved, &global, 8, false).unwrap());
        }
        saved.jvm_flags = Some(schema::instance::InstanceJvmFlagsConfiguration {
            enabled: true,
            flags: "-Dlabel=demo".into(),
        });
        global.jvm_flags = Some(schema::instance::InstanceJvmFlagsConfiguration {
            enabled: true,
            flags: "-XX:ParallelGCThreads=3".into(),
        });
        assert!(check_worker_request([default, fewer], &saved, &global, 8, false).is_err());
        global.jvm_flags.as_mut().unwrap().enabled = false;
        assert!(check_worker_request([default, fewer], &saved, &global, 8, false).unwrap());
        assert_eq!(&*saved.jvm_flags.as_ref().unwrap().flags, "-Dlabel=demo");
        assert!(saved.reduce_java_workers);
    }

    #[test]
    fn maps_presets_and_variants() {
        for mode in PerformanceMode::ALL {
            assert_eq!(from_preset(to_preset(mode)), mode);
        }
        let config = to_config(BenchmarkVariant {
            ephemera_enabled: Some(false),
            performance_mode: Some(PerformanceMode::Performance),
            reduce_java_workers: Some(true),
        });
        assert_eq!(config.reduce_java_workers, Some(true));
        assert_eq!(config.ephemera_enabled, Some(false));
        assert_eq!(config.preset, Some(PerformancePreset::Performance));
        assert_eq!(
            quick_play_label(&Some(QuickPlayLaunch::Singleplayer("New World".into()))).as_deref(),
            Some("World New World")
        );
    }

    #[test]
    fn reads_fresh_report_then_log_and_ignores_stale_files() {
        let dir = temp_dir("metrics");
        fs::create_dir_all(dir.join("logs")).unwrap();
        let before = SystemTime::now() - Duration::from_secs(5);
        assert!(read_run_metrics(&dir, before).is_err());

        fs::write(
            dir.join("logs").join("latest.log"),
            "- 600 frames, 120.0 fps average, 60.0 fps 1% low\n- frame time: 8.00 ms median, 9.00 ms p95, 16.00 ms p99, 20.00 ms worst\n",
        )
        .unwrap();
        let metrics = read_run_metrics(&dir, before).unwrap();
        assert_eq!(metrics.source, benchmark::MetricsSource::GameLog);
        assert_eq!(metrics.avg_fps, 120.0);

        fs::write(
            dir.join(benchmark::METRICS_REPORT_FILE),
            r#"{"averageFps":200,"onePercentLowFps":100,"p99Ms":9}"#,
        )
        .unwrap();
        let metrics = read_run_metrics(&dir, before).unwrap();
        assert_eq!(metrics.source, benchmark::MetricsSource::Report);
        assert_eq!(metrics.avg_fps, 200.0);

        // Files older than the run are from an earlier session.
        let later = SystemTime::now() + Duration::from_secs(60);
        assert!(read_run_metrics(&dir, later).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn converts_records_with_labels_and_deltas() {
        let metrics = |avg: f64| FrameMetrics {
            avg_fps: avg,
            one_percent_low_fps: avg / 2.0,
            p99_frame_ms: 1000.0 / avg,
            frames: None,
            gc_pause_ms: Some(10.0),
            gc_pauses: Some(1),
            alloc_mb_per_sec: None,
            source: benchmark::MetricsSource::Report,
        };
        let record = BenchmarkRecord::new(
            "Survival".into(),
            60,
            Some("World A".into()),
            BenchmarkConfig {
                ephemera_enabled: Some(false),
                preset: None,
                reduce_java_workers: None,
            },
            BenchmarkConfig {
                ephemera_enabled: Some(true),
                preset: None,
                reduce_java_workers: None,
            },
            metrics(100.0),
            metrics(125.0),
        );
        let comparison = to_bridge_comparison(&record);
        assert_eq!(&*comparison.label_a, "Ephemera off");
        assert_eq!(&*comparison.label_b, "Ephemera on");
        assert!((comparison.avg_fps.percent - 25.0).abs() < 1e-9);
        assert!(!comparison.p99_frame_ms.higher_is_better);
        assert_eq!(comparison.gc_pause_ms.unwrap().percent, 0.0);
        assert!(!comparison.metrics_a.from_game_log);
    }
}
