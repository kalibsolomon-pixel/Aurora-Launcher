use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use aurora::{
    bisect::{BisectStatus, BisectView},
    crash::{CrashCategory, CrashDiagnosis, CrashSuggestedAction},
};
use bridge::{
    instance::{ContentFolder, InstanceID},
    message::{BisectState, BisectStatusKind, CrashDiagnosisAction, CrashDiagnosisSummary},
};

use crate::{BackendState, instance::Instance};

const MAX_TAIL_BYTES: usize = 1024 * 1024;
const MAX_GZIP_READ_BYTES: usize = 16 * 1024 * 1024;
/// Maximum time gap between a crash report and `latest.log` for them to be treated as the same session.
const CRASH_REPORT_FRESHNESS_WINDOW: Duration = Duration::from_secs(300);

fn read_log_tail(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || crate::storage::is_reparse_or_symlink(&metadata) {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let head = reader.fill_buf().ok()?;
    let is_gzip = head.len() >= 2 && head[0] == 0x1F && head[1] == 0x8B;
    if !is_gzip {
        drop(reader);
        return Some(aurora::crash::read_bounded_tail(path, MAX_TAIL_BYTES));
    }

    let mut decoder = flate2::bufread::GzDecoder::new(reader);
    let mut ring = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut total_read = 0usize;
    loop {
        if total_read >= MAX_GZIP_READ_BYTES {
            break;
        }
        let n = match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        total_read += n;
        ring.extend_from_slice(&chunk[..n]);
        if ring.len() > MAX_TAIL_BYTES * 2 {
            let drain = ring.len() - MAX_TAIL_BYTES;
            ring.drain(..drain);
        }
    }
    if ring.len() > MAX_TAIL_BYTES {
        let drain = ring.len() - MAX_TAIL_BYTES;
        ring.drain(..drain);
    }
    Some(String::from_utf8_lossy(&ring).into_owned())
}

fn is_path_within(root: &Path, candidate: &Path) -> bool {
    let Ok(canonical_root) = root.canonicalize() else {
        return false;
    };
    let Ok(canonical_candidate) = candidate.canonicalize() else {
        return false;
    };
    canonical_candidate.starts_with(&canonical_root)
}

fn crash_report_matches_latest_log(crash_path: &Path, latest_log_path: &Path) -> bool {
    let Ok(crash_mtime) = std::fs::metadata(crash_path).and_then(|m| m.modified()) else {
        return false;
    };
    let Ok(log_mtime) = std::fs::metadata(latest_log_path).and_then(|m| m.modified()) else {
        return true;
    };
    match log_mtime.duration_since(crash_mtime) {
        // Crash report is newer than or equal to latest.log.
        Err(_) => true,
        // Crash report was written slightly before latest.log finished flushing.
        Ok(delta) => delta <= CRASH_REPORT_FRESHNESS_WINDOW,
    }
}

fn to_bridge_action(action: CrashSuggestedAction) -> CrashDiagnosisAction {
    match action {
        CrashSuggestedAction::OpenMods => CrashDiagnosisAction::OpenMods,
        CrashSuggestedAction::OpenSettings => CrashDiagnosisAction::OpenSettings,
        CrashSuggestedAction::OpenConfigFolder => CrashDiagnosisAction::OpenConfigFolder,
        CrashSuggestedAction::StartModBisect => CrashDiagnosisAction::StartModBisect,
    }
}

fn to_bridge_diagnosis(diagnosis: CrashDiagnosis, crash_report_path: Option<PathBuf>) -> CrashDiagnosisSummary {
    CrashDiagnosisSummary {
        category: Arc::from(diagnosis.category.as_str()),
        title: Arc::from(diagnosis.title.as_str()),
        message: Arc::from(diagnosis.message.as_str()),
        is_known_cause: diagnosis.category.is_known_cause(),
        implicated_mod_ids: diagnosis.implicated_mod_ids.into_iter().map(Arc::from).collect(),
        suggested_action: diagnosis.suggested_action.map(to_bridge_action),
        crash_report_path: crash_report_path.map(Arc::from),
    }
}

pub(crate) fn diagnose_from_paths(
    dot_minecraft: &Path,
    log_path: Option<&Path>,
    unexpected_exit: Option<Option<i32>>,
) -> Option<CrashDiagnosisSummary> {
    let logs_dir = dot_minecraft.join("logs");
    let crash_dir = dot_minecraft.join("crash-reports");
    let latest_log_path = logs_dir.join("latest.log");

    let mut log_text = String::new();
    let mut crash_text: Option<String> = None;
    let mut crash_report_path: Option<PathBuf> = None;

    match log_path {
        Some(selected) => {
            if !is_path_within(dot_minecraft, selected) {
                return None;
            }
            let is_crash_report = selected.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "crash-reports");
            let is_latest = selected.file_name().is_some_and(|n| n == "latest.log");

            if is_crash_report {
                crash_text = read_log_tail(selected);
                crash_report_path = Some(selected.to_path_buf());
            } else {
                if let Some(text) = read_log_tail(selected) {
                    log_text = text;
                }
                if is_latest
                    && let Some(newest) = aurora::crash::newest_crash_report(&crash_dir)
                    && crash_report_matches_latest_log(&newest, selected)
                {
                    crash_text = read_log_tail(&newest);
                    crash_report_path = Some(newest);
                }
            }
        },
        None => {
            if let Some(text) = read_log_tail(&latest_log_path) {
                log_text = text;
            }
            if let Some(newest) = aurora::crash::newest_crash_report(&crash_dir)
                && crash_report_matches_latest_log(&newest, &latest_log_path)
            {
                crash_text = read_log_tail(&newest);
                crash_report_path = Some(newest);
            }
        },
    }

    if log_text.is_empty() && crash_text.is_none() && unexpected_exit.is_none() {
        return None;
    }

    let mut diagnosis = aurora::crash::diagnose(&log_text, crash_text.as_deref().unwrap_or(""), None);
    if let Some(code) = unexpected_exit
        && diagnosis.category == CrashCategory::NoKnownProblem
    {
        diagnosis.category = CrashCategory::UnknownCrash;
        diagnosis.title = CrashCategory::UnknownCrash.title().into();
        let reason = code.map_or_else(String::new, |code| format!(" (exit code {code})"));
        diagnosis.message = format!(
            "Minecraft exited unexpectedly{reason}. Review the latest log or run Mod Bisect to isolate a crashing mod."
        );
        diagnosis.suggested_action = Some(CrashSuggestedAction::StartModBisect);
    }
    Some(to_bridge_diagnosis(diagnosis, crash_report_path))
}

fn bisect_view_to_state(view: BisectView) -> BisectState {
    BisectState {
        status: match view.status {
            BisectStatus::InProgress => BisectStatusKind::InProgress,
            BisectStatus::FoundCulprit => BisectStatusKind::FoundCulprit,
            BisectStatus::NoCulpritFound => BisectStatusKind::NoCulpritFound,
        },
        step: view.step,
        estimated_total_steps: view.estimated_total_steps,
        remaining_suspects: view.remaining_suspects,
        active_test_count: view.active_test_count,
        can_undo: view.can_undo,
        culprit_file: view.culprit_file.map(Arc::from),
        culprit_name: view.culprit_name.map(Arc::from),
        active_test_names: view.active_test_names.into_iter().map(Arc::from).collect(),
    }
}

impl BackendState {
    pub fn diagnose_instance_crash(
        &self,
        id: InstanceID,
        log_path: Option<Arc<Path>>,
    ) -> Option<CrashDiagnosisSummary> {
        let dot_minecraft = {
            let state = self.instance_state.read();
            state.instances.get(id)?.dot_minecraft_path.clone()
        };
        diagnose_from_paths(&dot_minecraft, log_path.as_deref(), None)
    }

    fn bisect_paths_checked(&self, id: InstanceID, require_stopped: bool) -> Result<(Arc<Path>, PathBuf), Arc<str>> {
        let state = self.instance_state.read();
        let Some(instance) = state.instances.get(id) else {
            return Err(Arc::from("Instance not found."));
        };
        if require_stopped && instance.is_running_or_launching() {
            return Err(Arc::from("Close Minecraft before changing Mod Bisect."));
        }
        Ok((instance.root_path.clone(), instance.dot_minecraft_path.join("mods")))
    }

    pub fn get_bisect_state(&self, id: InstanceID) -> Result<Option<BisectState>, Arc<str>> {
        let (root_path, _) = self.bisect_paths_checked(id, false)?;
        let session = aurora::bisect::load(&root_path).map_err(|e| Arc::<str>::from(e.to_string()))?;
        Ok(session.map(|s| bisect_view_to_state(s.to_view())))
    }

    pub fn start_mod_bisect(self: &Arc<Self>, id: InstanceID) -> Result<BisectState, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, mods_dir) = self.bisect_paths_checked(id, true)?;
        if self.benchmarking.lock().contains(&id) {
            return Err(Arc::from("A benchmark is running on this instance."));
        }
        if aurora::bisect::load(&root_path).map_err(|e| Arc::<str>::from(e.to_string()))?.is_none() {
            self.create_automatic_restore_point(id, aurora::restore_points::RestoreReason::BeforeModBisect)
                .map_err(Arc::<str>::from)?;
        }
        let session = aurora::bisect::start(&root_path, &mods_dir).map_err(|e| Arc::<str>::from(e.to_string()))?;
        tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        Ok(bisect_view_to_state(session.to_view()))
    }

    pub fn record_mod_bisect_outcome(self: &Arc<Self>, id: InstanceID, crashed: bool) -> Result<BisectState, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, mods_dir) = self.bisect_paths_checked(id, true)?;
        let session = aurora::bisect::record_outcome(&root_path, &mods_dir, crashed)
            .map_err(|e| Arc::<str>::from(e.to_string()))?;
        tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        Ok(bisect_view_to_state(session.to_view()))
    }

    pub fn undo_mod_bisect(self: &Arc<Self>, id: InstanceID) -> Result<BisectState, Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, mods_dir) = self.bisect_paths_checked(id, true)?;
        let session = aurora::bisect::undo(&root_path, &mods_dir).map_err(|e| Arc::<str>::from(e.to_string()))?;
        tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        Ok(bisect_view_to_state(session.to_view()))
    }

    pub fn finish_mod_bisect(self: &Arc<Self>, id: InstanceID, keep_culprit_disabled: bool) -> Result<(), Arc<str>> {
        let _maintenance = self
            .maintenance
            .try_acquire()
            .map_err(|_| Arc::from("Another maintenance operation is active."))?;
        let (root_path, mods_dir) = self.bisect_paths_checked(id, true)?;
        aurora::bisect::finish(&root_path, &mods_dir, keep_culprit_disabled)
            .map_err(|e| Arc::<str>::from(e.to_string()))?;
        tokio::task::spawn(Instance::load_content(self.clone(), id, ContentFolder::Mods));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-backend-crash-{label}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn diagnoses_plain_gzip_and_crash_report_files() {
        let root = temp_dir("logs");
        let logs = root.join("logs");
        let crashes = root.join("crash-reports");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&crashes).unwrap();

        let latest = logs.join("latest.log");
        std::fs::write(&latest, "[main/ERROR]: java.lang.OutOfMemoryError: Java heap space\n").unwrap();

        let diag = diagnose_from_paths(&root, None, Some(Some(1))).unwrap();
        assert_eq!(diag.category.as_ref(), "outOfMemory");
        assert!(diag.is_known_cause);
        assert_eq!(diag.suggested_action, Some(CrashDiagnosisAction::OpenSettings));

        let gz_path = logs.join("2026-10-20-1.log.gz");
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(b"Caused by: org.spongepowered.asm.mixin.transformer.throwables.MixinTransformerError: Mixin failed from mod badmod\n")
            .unwrap();
        let gz_bytes = encoder.finish().unwrap();
        std::fs::write(&gz_path, gz_bytes).unwrap();

        let gz_diag = diagnose_from_paths(&root, Some(&gz_path), None).unwrap();
        assert_eq!(gz_diag.category.as_ref(), "mixinInitialization");
        assert_eq!(gz_diag.suggested_action, Some(CrashDiagnosisAction::StartModBisect));

        let crash_path = crashes.join("crash-2026-10-20_12.00.00-client.txt");
        std::fs::write(&crash_path, "Incompatible mods found!\nMod 'aurora' requires 'fabric-api'\n").unwrap();
        let crash_diag = diagnose_from_paths(&root, Some(&crash_path), None).unwrap();
        assert_eq!(crash_diag.category.as_ref(), "fabricDependencyResolution");
        assert_eq!(crash_diag.crash_report_path.as_deref(), Some(crash_path.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }
}
