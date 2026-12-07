//! Local, deterministic crash cause classification for Minecraft logs and crash reports.
//!
//! Operates strictly on bounded local text; never sends data over the network.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use crate::{checked_directory, checked_metadata, is_link};

const MAX_SCAN_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashCategory {
    ModConfigurationConflict,
    JavaCompatibility,
    FabricDependencyResolution,
    ForgeDependencyResolution,
    CorruptConfig,
    MixinInitialization,
    OutOfMemory,
    GraphicsDriver,
    NativeCrash,
    DiskFull,
    UnknownCrash,
    NoKnownProblem,
}

impl CrashCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModConfigurationConflict => "modConfigurationConflict",
            Self::JavaCompatibility => "javaCompatibility",
            Self::FabricDependencyResolution => "fabricDependencyResolution",
            Self::ForgeDependencyResolution => "forgeDependencyResolution",
            Self::CorruptConfig => "corruptConfig",
            Self::MixinInitialization => "mixinInitialization",
            Self::OutOfMemory => "outOfMemory",
            Self::GraphicsDriver => "graphicsDriver",
            Self::NativeCrash => "nativeCrash",
            Self::DiskFull => "diskFull",
            Self::UnknownCrash => "unknownCrash",
            Self::NoKnownProblem => "noKnownProblem",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::ModConfigurationConflict => "Mod configuration conflict",
            Self::JavaCompatibility => "Java compatibility error",
            Self::FabricDependencyResolution => "Fabric dependency error",
            Self::ForgeDependencyResolution => "Forge / NeoForge mod error",
            Self::CorruptConfig => "Corrupt mod config file",
            Self::MixinInitialization => "Mixin error",
            Self::OutOfMemory => "Out of memory",
            Self::GraphicsDriver => "Graphics driver crash",
            Self::NativeCrash => "Native crash",
            Self::DiskFull => "Disk full",
            Self::UnknownCrash => "Game crashed",
            Self::NoKnownProblem => "No known problem detected",
        }
    }

    pub const fn is_known_cause(self) -> bool {
        !matches!(self, Self::UnknownCrash | Self::NoKnownProblem)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashSuggestedAction {
    OpenMods,
    OpenSettings,
    OpenConfigFolder,
    StartModBisect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashDiagnosis {
    pub category: CrashCategory,
    pub title: String,
    pub implicated_mod_ids: Vec<String>,
    pub requirement: Option<String>,
    pub message: String,
    pub suggested_action: Option<CrashSuggestedAction>,
}

fn diagnostic_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| {
        let line = line.trim_start();
        !line.starts_with("WARN ")
            && !line.starts_with("INFO ")
            && !line
                .split_once("]: ")
                .is_some_and(|(prefix, _)| prefix.ends_with("/WARN") || prefix.ends_with("/INFO"))
    })
}

fn tail_slice(output: &str) -> &str {
    if output.len() > MAX_SCAN_BYTES {
        let mut start = output.len() - MAX_SCAN_BYTES;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        &output[start..]
    } else {
        output
    }
}

/// Classifies high-confidence fatal crash causes from one log or crash-report text.
pub fn classify(output: &str, java_major: Option<u32>) -> CrashDiagnosis {
    let output = tail_slice(output);
    for line in diagnostic_lines(output) {
        if let Some((_, rest)) = line.split_once("Multiple overrides for option '") {
            if !line.contains("Exception") && !line.contains("ERROR") {
                continue;
            }
            if let Some((option, after)) = rest.split_once("'!") {
                let sources = after.split_once("Sources:").map(|(_, s)| s).unwrap_or("");
                let ids: Vec<_> = sources
                    .split([',', ' '])
                    .filter(|s| !s.is_empty() && *s != "and")
                    .filter(|s| {
                        s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                    })
                    .take(8)
                    .map(str::to_owned)
                    .collect();
                if ids.len() >= 2
                    && !option.is_empty()
                    && option.len() <= 160
                    && option
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
                {
                    let option_clean = option.to_owned();
                    return CrashDiagnosis {
                        category: CrashCategory::ModConfigurationConflict,
                        title: CrashCategory::ModConfigurationConflict.title().into(),
                        implicated_mod_ids: ids.clone(),
                        requirement: Some(option_clean.clone()),
                        message: format!(
                            "{} both attempted to override option '{option_clean}'. Disable or remove one of the implicated mods and retry.",
                            ids.join(" and ")
                        ),
                        suggested_action: Some(CrashSuggestedAction::OpenMods),
                    };
                }
            }
        }
        if (line.contains("compatibility level") || line.contains("Compatibility level"))
            && (line.contains("not supported") || line.contains("could not be set") || line.contains("incompatible"))
            && let Some(level) = line
                .split_once("JAVA_")
                .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| (6..=99).contains(n))
        {
            return CrashDiagnosis {
                category: CrashCategory::JavaCompatibility,
                title: CrashCategory::JavaCompatibility.title().into(),
                implicated_mod_ids: Vec::new(),
                requirement: Some(format!("JAVA_{level}")),
                message: format!(
                    "A mod's Mixin configuration requires JAVA_{level}{}. Check your Java setting or disable the incompatible mod.",
                    java_major.map_or(String::new(), |n| format!(", but this instance uses Java {n}"))
                ),
                suggested_action: Some(CrashSuggestedAction::OpenSettings),
            };
        }
        if line.contains("Incompatible mods found!")
            || line.contains("Mod resolution encountered an incompatible mod set")
        {
            return CrashDiagnosis {
                category: CrashCategory::FabricDependencyResolution,
                title: CrashCategory::FabricDependencyResolution.title().into(),
                implicated_mod_ids: Vec::new(),
                requirement: None,
                message: "Fabric rejected the active mod set due to missing dependencies or incompatible versions. Review the log and update or disable the listed mods.".into(),
                suggested_action: Some(CrashSuggestedAction::OpenMods),
            };
        }
        if line.contains("Missing or unsupported mandatory dependencies:") {
            return CrashDiagnosis {
                category: CrashCategory::ForgeDependencyResolution,
                title: CrashCategory::ForgeDependencyResolution.title().into(),
                implicated_mod_ids: Vec::new(),
                requirement: None,
                message: "One or more mods have missing dependencies or incompatible versions. Inspect the log and update or disable the implicated mods.".into(),
                suggested_action: Some(CrashSuggestedAction::OpenMods),
            };
        }
        if line.contains("UnsupportedClassVersionError:") {
            return CrashDiagnosis {
                category: CrashCategory::JavaCompatibility,
                title: CrashCategory::JavaCompatibility.title().into(),
                implicated_mod_ids: Vec::new(),
                requirement: None,
                message: "A mod or library requires a newer Java version than this instance is running. Check Java settings or disable the incompatible mod.".into(),
                suggested_action: Some(CrashSuggestedAction::OpenSettings),
            };
        }
        if (line.contains("ParsingException")
            || line.contains("JsonSyntaxException")
            || line.contains("ConfigLoadingException"))
            && (line.contains("config/")
                || line.contains("config\\")
                || line.contains(".toml")
                || line.contains(".json"))
        {
            return CrashDiagnosis {
                category: CrashCategory::CorruptConfig,
                title: CrashCategory::CorruptConfig.title().into(),
                implicated_mod_ids: Vec::new(),
                requirement: None,
                message: "A mod configuration file could not be parsed. Open the instance config folder, repair or remove the damaged file named in the log, and retry.".into(),
                suggested_action: Some(CrashSuggestedAction::OpenConfigFolder),
            };
        }
    }

    if diagnostic_lines(output).any(|line| {
        line.contains("MixinApplyError:")
            || line.contains("MixinInitialisationError:")
            || line.contains("MixinTransformerError:")
    }) {
        return CrashDiagnosis {
            category: CrashCategory::MixinInitialization,
            title: CrashCategory::MixinInitialization.title().into(),
            implicated_mod_ids: Vec::new(),
            requirement: None,
            message:
                "A mod Mixin transformation failed. Check the log for the failing mod, or use Mod Bisect to isolate it."
                    .into(),
            suggested_action: Some(CrashSuggestedAction::StartModBisect),
        };
    }

    CrashDiagnosis {
        category: CrashCategory::UnknownCrash,
        title: CrashCategory::UnknownCrash.title().into(),
        implicated_mod_ids: Vec::new(),
        requirement: None,
        message: "Minecraft exited unexpectedly. Review the log or run Mod Bisect to isolate a crashing mod.".into(),
        suggested_action: Some(CrashSuggestedAction::StartModBisect),
    }
}

/// Diagnoses a crash from the latest log and newest crash report (if any).
pub fn diagnose(output: &str, crash_report: &str, java_major: Option<u32>) -> CrashDiagnosis {
    for text in [crash_report, output].map(tail_slice) {
        let known = classify(text, java_major);
        if known.category != CrashCategory::UnknownCrash {
            return known;
        }
        for (pattern, category, message, action) in [
            (
                "OutOfMemoryError",
                CrashCategory::OutOfMemory,
                "The game ran out of memory. Increase the instance memory limit in Settings if your computer has enough free RAM, or reduce resource packs and mods.",
                Some(CrashSuggestedAction::OpenSettings),
            ),
            (
                "nvoglv64.dll",
                CrashCategory::GraphicsDriver,
                "The NVIDIA OpenGL driver (nvoglv64.dll) crashed. Update your NVIDIA graphics driver or test disabling shader/rendering mods.",
                Some(CrashSuggestedAction::OpenMods),
            ),
            (
                "atio6axx.dll",
                CrashCategory::GraphicsDriver,
                "The AMD OpenGL driver (atio6axx.dll) crashed. Update your AMD Radeon graphics driver or test disabling shader/rendering mods.",
                Some(CrashSuggestedAction::OpenMods),
            ),
            (
                "igxelpicd64.dll",
                CrashCategory::GraphicsDriver,
                "The Intel OpenGL driver (igxelpicd64.dll) crashed. Update your Intel graphics driver or test disabling shader/rendering mods.",
                Some(CrashSuggestedAction::OpenMods),
            ),
            (
                "EXCEPTION_ACCESS_VIOLATION",
                CrashCategory::NativeCrash,
                "A native library or graphics driver crashed. Update your graphics driver and review rendering mods or use Mod Bisect.",
                Some(CrashSuggestedAction::StartModBisect),
            ),
            (
                "GLFW error 65542",
                CrashCategory::GraphicsDriver,
                "OpenGL is unavailable. Install or update the graphics driver supplied by your GPU manufacturer.",
                None,
            ),
            (
                "No space left on device",
                CrashCategory::DiskFull,
                "The disk is full. Free up space on the instance drive before retrying.",
                None,
            ),
        ] {
            let found = if pattern.ends_with(".dll") {
                diagnostic_lines(text)
                    .skip_while(|line| !line.trim_start().starts_with("# Problematic frame:"))
                    .nth(1)
                    .is_some_and(|line| line.to_ascii_lowercase().contains(pattern))
            } else {
                diagnostic_lines(text).any(|line| line.contains(pattern))
            };
            if found {
                return CrashDiagnosis {
                    category,
                    title: category.title().into(),
                    implicated_mod_ids: Vec::new(),
                    requirement: None,
                    message: message.into(),
                    suggested_action: action,
                };
            }
        }
    }

    CrashDiagnosis {
        category: CrashCategory::NoKnownProblem,
        title: CrashCategory::NoKnownProblem.title().into(),
        implicated_mod_ids: Vec::new(),
        requirement: None,
        message: "No specific crash pattern was detected in the log. You can upload the log to get help or run Mod Bisect to test your mods.".into(),
        suggested_action: Some(CrashSuggestedAction::StartModBisect),
    }
}

/// Reads up to the last `max_bytes` of a UTF-8/lossy text file without loading oversized logs into memory.
pub fn read_bounded_tail(path: &Path, max_bytes: usize) -> String {
    let max_bytes = max_bytes.min(MAX_SCAN_BYTES);
    let Ok(Some(meta)) = checked_metadata(path) else {
        return String::new();
    };
    if !meta.is_file() {
        return String::new();
    }
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(meta) = file.metadata() else {
        return String::new();
    };
    let len = meta.len();
    if len > max_bytes as u64 && file.seek(SeekFrom::End(-(max_bytes as i64))).is_err() {
        return String::new();
    }
    let mut bytes = Vec::with_capacity((len.min(max_bytes as u64)) as usize);
    if file.take(max_bytes as u64).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Finds the newest crash report (`crash-*.txt`) in the given crash reports directory.
pub fn newest_crash_report(crash_dir: &Path) -> Option<PathBuf> {
    if !checked_directory(crash_dir).ok()? {
        return None;
    }
    let entries = std::fs::read_dir(crash_dir).ok()?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || is_link(&meta) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("crash-") || !name.ends_with(".txt") {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(best_time, _)| modified > *best_time) {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_common_crash_causes_and_ignores_harmless_warnings() {
        assert_eq!(diagnose("INFO ready", "", None).category, CrashCategory::NoKnownProblem);
        assert_eq!(
            diagnose("WARN harmless", "java.lang.OutOfMemoryError: heap space", None).category,
            CrashCategory::OutOfMemory
        );
        assert_eq!(
            diagnose("UnsupportedClassVersionError: class version 69.0", "", Some(21)).category,
            CrashCategory::JavaCompatibility
        );
        assert_eq!(
            classify("Incompatible mods found!", None).category,
            CrashCategory::FabricDependencyResolution
        );
        assert_eq!(
            classify("MixinApplyError: failed to apply foo.mixins.json", None).category,
            CrashCategory::MixinInitialization
        );
        assert_eq!(
            classify("WARN Multiple overrides for option 'thing'! Sources: alpha and beta", Some(21)).category,
            CrashCategory::UnknownCrash
        );
    }

    #[test]
    fn extracts_implicated_mods_and_handles_large_unicode_tails() {
        let output = format!(
            "{}\nException: Multiple overrides for option 'sodium:general.fullscreen'! Sources: chloride and cubes-without-borders",
            "é".repeat(MAX_SCAN_BYTES)
        );
        let result = classify(&output, Some(21));
        assert_eq!(result.category, CrashCategory::ModConfigurationConflict);
        assert_eq!(result.implicated_mod_ids, vec!["chloride", "cubes-without-borders"]);
    }

    #[test]
    fn does_not_infer_a_crash_from_driver_inventory_or_old_log_text() {
        assert_eq!(diagnose("Loaded nvoglv64.dll", "", None).category, CrashCategory::NoKnownProblem);
        assert_eq!(
            diagnose("DEBUG loading mods", "# Problematic frame:\n# C  [nvoglv64.dll+0x1]", None).category,
            CrashCategory::GraphicsDriver
        );
        assert_eq!(
            diagnose("ERROR MixinApplyError: failed", "java.lang.OutOfMemoryError: heap space", None).category,
            CrashCategory::OutOfMemory
        );
        let log = format!("java.lang.OutOfMemoryError: heap space\n{}", "x".repeat(MAX_SCAN_BYTES));
        assert_eq!(diagnose(&log, "", None).category, CrashCategory::NoKnownProblem);
    }

    #[test]
    fn searches_the_reports_directory_directly() {
        let root = crate::download::tests::temp_dir("crash-reports");
        let reports = root.join("crash-reports");
        std::fs::create_dir_all(&reports).unwrap();
        let report = reports.join("crash-2026-12-07.txt");
        std::fs::write(&report, b"test report").unwrap();
        assert_eq!(newest_crash_report(&reports), Some(report));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
