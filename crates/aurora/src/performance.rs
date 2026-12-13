//! Performance tuning for launches, carried over from Aurora Launcher 2.x (`core/src/launch/gc_preset.rs` and
//! `core/src/instances/performance.rs`), where it was measured against Ephemera.
//!
//! Ephemera's JFR attribution showed heavy chunk and world generation allocating about 450 to 570 MB/s, with G1
//! evacuation pauses of 4 to 20.7 ms that stop every thread, the render thread included. Two levers smooth frame
//! times, and Performance mode pulls both:
//!
//! 1. Equal heap and pre-touch (`-Xms` = `-Xmx`, `-XX:+AlwaysPreTouch`), when the machine has at least 2 GiB available
//!    above the heap and the heap is at most 16 GiB.
//! 2. A low-latency collector: Generational ZGC on Java 21 and newer when the machine has at least 6 GiB and the heap
//!    at least 4 GiB, otherwise a tuned G1 on Java 17 and newer. Older Java gets nothing, so an older game never
//!    meets an option its Java does not know.
//!
//! The launcher never adds a collector when the user's own arguments choose one. Memory advice is only advice: it is
//! shown with an explicit apply, never written by itself.

/// Minimum Java major version eligible for any collector preset.
pub const MIN_PRESET_JAVA_MAJOR: u32 = 17;
/// Minimum Java major version with Generational ZGC (21 and 22 need `-XX:+ZGenerational`).
pub const ZGC_MIN_JAVA_MAJOR: u32 = 21;
/// First Java major version where `-XX:+UseZGC` is generational by default (JEP 474).
pub const ZGC_DEFAULT_GENERATIONAL_JAVA_MAJOR: u32 = 23;
/// Minimum machine memory (MiB) for Generational ZGC, which needs concurrent headroom.
pub const ZGC_MIN_TOTAL_RAM_MIB: u32 = 6 * 1024;
/// Minimum heap (MiB) for Generational ZGC, to avoid allocation stalls.
pub const ZGC_MIN_HEAP_MIB: u32 = 4 * 1024;
/// Minimum machine memory (MiB) for the G1 low-latency preset.
pub const G1_MIN_TOTAL_RAM_MIB: u32 = 3 * 1024;
/// Minimum heap (MiB) for the G1 low-latency preset.
pub const G1_MIN_HEAP_MIB: u32 = 1536;
/// Memory (MiB) the machine must have to spare above the heap before pre-touching it.
pub const PRETOUCH_HEADROOM_MIB: u32 = 2 * 1024;
/// The largest heap (MiB) pre-touched, so very large heaps never stall the launch.
pub const PRETOUCH_MAX_HEAP_MIB: u32 = 16 * 1024;

/// The collector family a preset selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcCollector {
    /// Generational ZGC on Java 23+ (`-XX:+UseZGC`).
    GenerationalZgc,
    /// Generational ZGC on Java 21 and 22 (`-XX:+UseZGC -XX:+ZGenerational`).
    GenerationalZgcExplicit,
    /// The tuned G1 on Java 17+.
    G1LowLatency,
}

/// The low-latency collector preset for one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcPreset {
    pub collector: GcCollector,
    pub pin_initial_heap_and_pretouch: bool,
}

/// Picks the preset from the machine's memory, the heap and the Java major version. None on Java older than 17,
/// unknown machine memory, or a machine or heap below the G1 floor.
pub fn select_gc_preset(total_ram_mib: Option<u32>, memory_mib: u32, java_major: u32) -> Option<GcPreset> {
    let total = total_ram_mib?;
    if java_major < MIN_PRESET_JAVA_MAJOR {
        return None;
    }
    let collector =
        if total >= ZGC_MIN_TOTAL_RAM_MIB && memory_mib >= ZGC_MIN_HEAP_MIB && java_major >= ZGC_MIN_JAVA_MAJOR {
            if java_major >= ZGC_DEFAULT_GENERATIONAL_JAVA_MAJOR {
                GcCollector::GenerationalZgc
            } else {
                GcCollector::GenerationalZgcExplicit
            }
        } else if total >= G1_MIN_TOTAL_RAM_MIB && memory_mib >= G1_MIN_HEAP_MIB {
            GcCollector::G1LowLatency
        } else {
            return None;
        };
    let pin_initial_heap_and_pretouch =
        memory_mib <= PRETOUCH_MAX_HEAP_MIB && memory_mib.saturating_add(PRETOUCH_HEADROOM_MIB) <= total;
    Some(GcPreset {
        collector,
        pin_initial_heap_and_pretouch,
    })
}

/// Whether any argument chooses or disables a collector (HotSpot `-XX:+/-Use*GC` or OpenJ9 `-Xgcpolicy:`).
pub fn has_conflicting_collector_flag<'a>(arguments: impl IntoIterator<Item = &'a str>) -> bool {
    arguments.into_iter().any(|arg| {
        ((arg.starts_with("-XX:+Use") || arg.starts_with("-XX:-Use")) && arg.ends_with("GC"))
            || arg.starts_with("-Xgcpolicy:")
    })
}

/// Whether any argument already sets an initial or minimum heap size.
pub fn has_initial_heap_flag<'a>(arguments: impl IntoIterator<Item = &'a str>) -> bool {
    arguments.into_iter().any(|arg| {
        arg.starts_with("-Xms")
            || arg.starts_with("-XX:InitialHeapSize=")
            || arg.starts_with("-XX:MinHeapSize=")
            || arg.starts_with("-XX:InitialRAMPercentage=")
            || arg.starts_with("-XX:InitialRAMFraction=")
    })
}

/// The preset's JVM arguments for a heap of `memory_mib`.
pub fn gc_preset_arguments(preset: GcPreset, memory_mib: u32) -> Vec<String> {
    let mut arguments = Vec::with_capacity(6);
    if preset.pin_initial_heap_and_pretouch {
        arguments.push(format!("-Xms{memory_mib}m"));
        arguments.push("-XX:+AlwaysPreTouch".to_owned());
    }
    match preset.collector {
        GcCollector::GenerationalZgc => arguments.push("-XX:+UseZGC".to_owned()),
        GcCollector::GenerationalZgcExplicit => {
            arguments.push("-XX:+UseZGC".to_owned());
            arguments.push("-XX:+ZGenerational".to_owned());
        },
        GcCollector::G1LowLatency => arguments.extend([
            "-XX:+UseG1GC".to_owned(),
            "-XX:G1HeapRegionSize=4m".to_owned(),
            "-XX:MaxGCPauseMillis=12".to_owned(),
            "-XX:G1ReservePercent=15".to_owned(),
        ]),
    }
    arguments
}

/// The machine's memory, in MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub total_mib: u64,
    pub available_mib: u64,
}

/// HotSpot heap sizes are bytes with an optional binary suffix. Round down for collector eligibility.
fn heap_mib(value: &str) -> Option<u32> {
    let (digits, shift) = match value.as_bytes().last()? {
        b'k' | b'K' => (&value[..value.len() - 1], 10),
        b'm' | b'M' => (&value[..value.len() - 1], 20),
        b'g' | b'G' => (&value[..value.len() - 1], 30),
        b't' | b'T' => (&value[..value.len() - 1], 40),
        _ => (value, 0),
    };
    let bytes = digits.parse::<u64>().ok()?.checked_mul(1u64 << shift)?;
    u32::try_from(bytes >> 20).ok()
}

fn maximum_value(arg: &str) -> Option<&str> {
    arg.strip_prefix("-Xmx").or_else(|| arg.strip_prefix("-XX:MaxHeapSize="))
}

fn custom_maximum(flags: &[String]) -> Option<&str> {
    flags.iter().rev().find_map(|arg| maximum_value(arg))
}

fn relative_maximum(arg: &str) -> bool {
    arg.starts_with("-XX:MaxRAMPercentage=") || arg.starts_with("-XX:MaxRAMFraction=")
}

// Estimate for collector selection only. Leave the actual heap and its alignment to Java.
fn ergonomic_heap_mib(total: u32, flags: &[String]) -> Option<u32> {
    let last = |prefix: &str| flags.iter().rev().find_map(|arg| arg.strip_prefix(prefix));
    let ram = match last("-XX:MaxRAM=") {
        Some(value) => heap_mib(value)?,
        None => total,
    };
    if let Some(value) = last("-XX:MaxRAMPercentage=") {
        let percent = value.parse::<f64>().ok()?;
        return (0.0..=100.0).contains(&percent).then(|| (f64::from(ram) * percent / 100.0) as u32);
    }
    let fraction = last("-XX:MaxRAMFraction=").unwrap_or("4").parse().ok()?;
    ram.checked_div(fraction)
}

/// Use the same quoting and malformed-input fallback as the launch command.
pub fn overrides_heap_maximum(input: &str) -> bool {
    match crate::args::split_command_args(input) {
        Ok(flags) => flags.iter().any(|arg| maximum_value(arg).is_some() || relative_maximum(arg)),
        Err(_) => input.split_whitespace().any(|arg| maximum_value(arg).is_some() || relative_maximum(arg)),
    }
}

/// Launcher-generated arguments only. The caller appends the user's arguments verbatim.
/// Keep a compatible saved minimum, but never force it above a manual maximum or let
/// -Xms set a minimum that conflicts with a manual -XX:InitialHeapSize.
pub fn memory_arguments(
    configured: Option<(u32, u32)>,
    performance: Option<(HostMemory, u32)>,
    flags: &[String],
) -> Vec<String> {
    let configured = configured.map(|(min, max)| (min, max.max(min).max(128)));
    let preset = performance.map_or_else(Vec::new, |(host, java)| {
        launch_gc_arguments(host, configured.map(|(_, max)| max), java, flags)
    });
    let Some((min, max)) = configured else {
        return preset;
    };
    let custom_max = custom_maximum(flags);
    // A launcher-supplied -Xmx overrides relative sizing regardless of argument order.
    if custom_max.is_none() && flags.iter().any(|arg| relative_maximum(arg)) {
        return preset;
    }
    let mut arguments = Vec::with_capacity(2 + preset.len());
    let min_fits = custom_max.is_none_or(|value| heap_mib(value).is_some_and(|size| min <= size));
    if min_fits && !has_initial_heap_flag(flags.iter().chain(&preset).map(String::as_str)) {
        arguments.push(format!("-Xms{min}m"));
    }
    if custom_max.is_none() {
        arguments.push(format!("-Xmx{max}m"));
    }
    arguments.extend(preset);
    arguments
}

/// Resolve the effective heap before picking a collector. User flags follow launcher arguments on
/// the command line, so the last explicit maximum wins. Never pin a custom or JVM-sized heap.
pub fn launch_gc_arguments(
    host: HostMemory,
    configured_mib: Option<u32>,
    java_major: u32,
    flags: &[String],
) -> Vec<String> {
    let args = flags.iter().map(String::as_str);
    if has_conflicting_collector_flag(args.clone()) {
        return Vec::new();
    }
    let custom_max = custom_maximum(flags);
    let configured_mib = configured_mib.filter(|_| !flags.iter().any(|arg| relative_maximum(arg)));
    let total = host.total_mib.min(u32::MAX as u64) as u32;
    let heap = match custom_max {
        Some(value) => heap_mib(value).unwrap_or(0),
        None => configured_mib.or_else(|| ergonomic_heap_mib(total, flags)).unwrap_or(0),
    };
    let Some(mut preset) = select_gc_preset(Some(total), heap, java_major) else {
        return Vec::new();
    };
    preset.pin_initial_heap_and_pretouch &= configured_mib.is_some()
        && custom_max.is_none()
        && host.available_mib >= u64::from(heap) + u64::from(PRETOUCH_HEADROOM_MIB)
        && !has_initial_heap_flag(args.clone())
        // Equal Xms and Xmx prevent ZGC from returning memory below the hard maximum.
        && !args.into_iter().any(|arg| {
            matches!(arg, "-XX:-AlwaysPreTouch" | "-XX:+AlwaysPreTouch" | "-XX:+ZUncommit")
                || arg.starts_with("-XX:SoftMaxHeapSize=")
                || arg.starts_with("-XX:ZUncommitDelay=")
        });
    gc_preset_arguments(preset, heap)
}

/// Reads the machine's total and available memory, or None where that is not possible.
pub fn host_memory() -> Option<HostMemory> {
    read_memory()
}

#[cfg(windows)]
fn read_memory() -> Option<HostMemory> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(HostMemory {
        total_mib: status.ullTotalPhys / 1_048_576,
        available_mib: status.ullAvailPhys / 1_048_576,
    })
}

#[cfg(target_os = "linux")]
fn read_memory() -> Option<HostMemory> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let mut parts = line.strip_prefix(key)?.split_whitespace();
            let kib = parts.next()?.parse::<u64>().ok()?;
            (parts.next()? == "kB").then_some(kib / 1024)
        })
    };
    Some(HostMemory {
        total_mib: value("MemTotal:")?,
        available_mib: value("MemAvailable:")?,
    })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_memory() -> Option<HostMemory> {
    None
}

/// A conservative heap for this machine, capped at `target_mib` (the mode's ceiling). It keeps 4 GiB of the
/// machine's memory and 2 GiB of what is free right now for the system, Java's own memory and shared graphics
/// memory. None when that leaves less than 512 MiB, or on a 32-bit or unknown architecture.
pub fn recommend_heap(host: HostMemory, target_mib: u32, architecture: &str) -> Option<u32> {
    if host.total_mib == 0 || host.available_mib > host.total_mib {
        return None;
    }
    let cap = match architecture {
        "x86" | "i686" => 1024,
        "x86_64" | "aarch64" => 32768,
        _ => return None,
    };
    let budget = host.total_mib.saturating_sub(4096).min(host.available_mib.saturating_sub(2048)).min(cap);
    // Rounded down to a whole 256 MiB, which is how people size heaps.
    let heap = budget.min(target_mib as u64) / 256 * 256;
    (heap >= 512).then_some(heap as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_advice_only_yields_to_actual_maximum_flags() {
        assert!(overrides_heap_maximum(r#"-Dname="test world" "-Xmx2g""#));
        assert!(overrides_heap_maximum("-XX:MaxHeapSize=2048M"));
        assert!(overrides_heap_maximum("-XX:MaxRAMPercentage=12.5"));
        assert!(overrides_heap_maximum("-XX:MaxRAMFraction=8"));
        assert!(!overrides_heap_maximum(r#"-Dlabel="example -XX:MaxRAMPercentage=25" -XX:MaxRAM=8g"#));
        assert!(overrides_heap_maximum("-Xmx2g \"unclosed"));
        assert!(!overrides_heap_maximum(r#"-Dlabel="example -Xmx2g" -Xms512m"#));
        assert!(!overrides_heap_maximum("-XX:+UseZGC"));
    }

    #[test]
    fn relative_limits_select_a_collector_without_pinning_the_heap() {
        let host = HostMemory {
            total_mib: 32768,
            available_mib: 16384,
        };
        let launch = |flags: &[&str]| {
            let flags: Vec<_> = flags.iter().map(|flag| flag.to_string()).collect();
            memory_arguments(Some((512, 8192)), Some((host, 25)), &flags)
        };
        assert_eq!(launch(&["-XX:MaxRAMPercentage=12.5"]), ["-XX:+UseZGC"]);
        assert_eq!(launch(&["-XX:MaxRAMPercentage=25", "-XX:MaxRAMPercentage=6.25"])[0], "-XX:+UseG1GC");
        assert_eq!(launch(&["-Xmx4g", "-XX:MaxRAMPercentage=5"]), ["-Xms512m", "-XX:+UseZGC"]);
        for flag in [
            "-XX:MaxRAMPercentage=NaN",
            "-XX:MaxRAMFraction=0",
            "-XX:MaxRAMPercentage=3",
        ] {
            assert!(launch(&[flag]).is_empty());
        }
        assert_eq!(launch_gc_arguments(host, None, 25, &["-XX:MaxRAM=8g".into()])[0], "-XX:+UseG1GC");
    }

    #[test]
    fn java_older_than_17_never_gets_a_preset() {
        for java_major in [8, 11, 16] {
            assert_eq!(select_gc_preset(Some(16 * 1024), 4096, java_major), None);
        }
    }

    #[test]
    fn preset_selection_respects_java_memory_and_heap_floors() {
        assert_eq!(select_gc_preset(None, 4096, 25), None);
        assert_eq!(select_gc_preset(Some(2048), 1536, 25), None);
        assert_eq!(select_gc_preset(Some(16 * 1024), 1024, 25), None);
        assert_eq!(
            select_gc_preset(Some(16 * 1024), 2048, 25),
            Some(GcPreset {
                collector: GcCollector::G1LowLatency,
                pin_initial_heap_and_pretouch: true
            })
        );
        for java_major in [17, 20] {
            assert_eq!(
                select_gc_preset(Some(16 * 1024), 4096, java_major).unwrap().collector,
                GcCollector::G1LowLatency
            );
        }
        assert_eq!(
            select_gc_preset(Some(16 * 1024), 4096, 21).unwrap().collector,
            GcCollector::GenerationalZgcExplicit
        );
        assert_eq!(
            select_gc_preset(Some(16 * 1024), 4096, 25).unwrap().collector,
            GcCollector::GenerationalZgc
        );
        // Too little to spare above the heap, or too large a heap: no pre-touch.
        assert!(!select_gc_preset(Some(5 * 1024), 4096, 25).unwrap().pin_initial_heap_and_pretouch);
        assert!(!select_gc_preset(Some(64 * 1024), 20 * 1024, 25).unwrap().pin_initial_heap_and_pretouch);
    }

    #[test]
    fn preset_arguments_match_the_collector() {
        let zgc = select_gc_preset(Some(16 * 1024), 4096, 25).unwrap();
        assert_eq!(gc_preset_arguments(zgc, 4096), ["-Xms4096m", "-XX:+AlwaysPreTouch", "-XX:+UseZGC"]);
        let explicit = select_gc_preset(Some(16 * 1024), 4096, 21).unwrap();
        assert_eq!(gc_preset_arguments(explicit, 4096)[2..], ["-XX:+UseZGC", "-XX:+ZGenerational"]);
        let g1 = GcPreset {
            collector: GcCollector::G1LowLatency,
            pin_initial_heap_and_pretouch: false,
        };
        assert_eq!(gc_preset_arguments(g1, 2048)[0], "-XX:+UseG1GC");
    }

    #[test]
    fn user_choices_are_recognised() {
        assert!(has_conflicting_collector_flag(["-Xmx4g", "-XX:+UseShenandoahGC"]));
        assert!(has_conflicting_collector_flag(["-XX:-UseG1GC"]));
        assert!(has_conflicting_collector_flag(["-Xgcpolicy:gencon"]));
        assert!(!has_conflicting_collector_flag(["-XX:+AlwaysPreTouch", "-XX:MaxGCPauseMillis=5"]));
        assert!(has_initial_heap_flag(["-Xms2g"]));
        assert!(has_initial_heap_flag(["-XX:InitialHeapSize=1g"]));
        assert!(!has_initial_heap_flag(["-Xmx2g"]));
    }

    #[test]
    fn pretouch_checks_current_memory_and_respects_explicit_flags() {
        let host = |available_mib| HostMemory {
            total_mib: 32768,
            available_mib,
        };
        assert_eq!(launch_gc_arguments(host(6143), Some(4096), 25, &[]), ["-XX:+UseZGC"]);
        assert_eq!(launch_gc_arguments(host(6144), Some(4096), 25, &[])[0], "-Xms4096m");
        for arg in ["-XX:-AlwaysPreTouch", "-XX:+AlwaysPreTouch", "-Xmx4294967296", "-Xmx4G"] {
            assert_eq!(launch_gc_arguments(host(8192), Some(4096), 25, &[arg.into()]), ["-XX:+UseZGC"]);
        }
        for arg in ["-Xmx1024m", "-Xmxinvalid", "-XX:MaxHeapSize=18446744073709551615G"] {
            assert!(launch_gc_arguments(host(8192), Some(4096), 25, &[arg.into()]).is_empty());
        }
    }

    #[test]
    fn heap_advice_keeps_room_for_the_system() {
        let host = |total, available| HostMemory {
            total_mib: total,
            available_mib: available,
        };
        assert_eq!(recommend_heap(host(32768, 24000), 4096, "x86_64"), Some(4096));
        assert_eq!(recommend_heap(host(32768, 24000), 2048, "x86_64"), Some(2048));
        // 8 GiB with 4.5 GiB free: limited by what is free now.
        assert_eq!(recommend_heap(host(8192, 4608), 4096, "x86_64"), Some(2560));
        assert_eq!(recommend_heap(host(6144, 5120), 4096, "x86_64"), Some(2048));
        assert_eq!(recommend_heap(host(8192, 2400), 4096, "x86_64"), None);
        assert_eq!(recommend_heap(host(8192, 8192), 4096, "x86"), Some(1024));
        assert_eq!(recommend_heap(host(8192, 8192), 4096, "sparc"), None);
        assert_eq!(recommend_heap(host(4096, 8192), 4096, "x86_64"), None);
    }
}
