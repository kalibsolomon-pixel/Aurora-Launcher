//! User-requested, read-only CPU samples for the current Windows desktop session.

use std::{collections::HashMap, path::Path, ptr};

use windows::{
    Win32::System::{
        RemoteDesktop::{
            ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    core::Owned,
};

use super::{Counters, process_ticks};

pub struct BusyApp {
    pub name: String,
    pub percent: f64,
}

pub enum Reading {
    Unavailable,
    Measured(Vec<BusyApp>),
}

struct Process {
    created: u64,
    used: u64,
    name: String,
}

/// The two snapshots live only on the sampling task. Never serialize or log process information.
pub struct Snapshot(Option<HashMap<u32, Process>>);

impl Snapshot {
    pub fn read() -> Self {
        Self(read_session())
    }

    pub fn compare(self, before: Self, start: &Counters, end: &Counters) -> Reading {
        let total = end.cpu.zip(start.cpu).and_then(|(end, start)| end.total.checked_sub(start.total));
        match (before.0, self.0, total) {
            (Some(before), Some(after), Some(total)) if total > 0 => busiest(before, after, total),
            _ => Reading::Unavailable,
        }
    }
}

fn busiest(before: HashMap<u32, Process>, after: HashMap<u32, Process>, total: u64) -> Reading {
    let mut groups = HashMap::new();
    for (pid, process) in after {
        let Some(old) = before.get(&pid) else { continue };
        if old.created != process.created || old.name != process.name {
            continue;
        }
        let Some(delta) = process.used.checked_sub(old.used).filter(|delta| *delta <= total) else {
            continue;
        };
        let entry = groups.entry(process.name.to_lowercase()).or_insert((process.name, 0u64));
        entry.1 = entry.1.saturating_add(delta);
    }
    if groups.is_empty() {
        return Reading::Unavailable;
    }
    let mut rows: Vec<_> = groups
        .into_values()
        .filter_map(|(name, used)| {
            let percent = 100.0 * used as f64 / total as f64;
            (0.1..=100.0).contains(&percent).then_some(BusyApp { name, percent })
        })
        .collect();
    rows.sort_by(|a, b| b.percent.total_cmp(&a.percent).then_with(|| a.name.cmp(&b.name)));
    rows.truncate(3);
    Reading::Measured(rows)
}

struct Processes(*mut WTS_PROCESS_INFOW);

impl Drop for Processes {
    fn drop(&mut self) {
        // SAFETY: Only a successful local enumeration creates this owner.
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

fn read_session() -> Option<HashMap<u32, Process>> {
    let current = std::process::id();
    let mut session = 0;
    let mut count = 0;
    let mut buffer = ptr::null_mut();
    // SAFETY: All output pointers are valid. The current server handle selects the local PC.
    unsafe {
        ProcessIdToSessionId(current, &mut session).ok()?;
        WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut buffer, &mut count).ok()?;
    }
    if buffer.is_null() {
        return None;
    }
    let table = Processes(buffer);
    // SAFETY: Windows returns count entries. The table owns their names until it is dropped.
    let rows = unsafe { std::slice::from_raw_parts(table.0, count as usize) };
    let mut samples = HashMap::new();
    for row in rows {
        let pid = row.ProcessId;
        if row.SessionId != session || pid == current || pid == 0 || row.pProcessName.is_null() {
            continue;
        }
        // SAFETY: A non-null process name is a terminated UTF-16 string in the live table.
        let Ok(name) = (unsafe { row.pProcessName.to_string() }) else {
            continue;
        };
        let Some(name) = Path::new(&name).file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.chars().any(char::is_control) {
            continue;
        }
        // SAFETY: Request read-only timing access and close the handle before the next row.
        // Exited and inaccessible processes are expected and skipped.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            continue;
        };
        let handle = unsafe { Owned::new(handle) };
        if let Some((created, used)) = process_ticks(*handle) {
            samples.insert(
                pid,
                Process {
                    created,
                    used,
                    name: name.into(),
                },
            );
        }
    }
    Some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str, used: u64) -> Process {
        Process {
            created: 10,
            used,
            name: name.into(),
        }
    }

    #[test]
    fn app_cpu_groups_names_and_ignores_restarts_resets_and_tiny_samples() {
        let names = [
            "one", "two", "one", "three", "four", "tiny", "reset", "reused", "exited",
        ];
        let before = names.iter().enumerate().map(|(i, name)| (i as u32, process(name, 10))).collect();
        let after = HashMap::from([
            (0, process("one", 110)),
            (1, process("two", 180)),
            (2, process("one", 110)),
            (3, process("three", 90)),
            (4, process("four", 22)),
            (5, process("tiny", 11)),
            (6, process("reset", 8)),
            (
                7,
                Process {
                    created: 11,
                    ..process("reused", 300)
                },
            ),
            (9, process("new", 400)),
        ]);
        let Reading::Measured(apps) = busiest(before, after, 10_000) else {
            panic!()
        };
        let values: Vec<_> = apps.iter().map(|app| (app.name.as_str(), app.percent)).collect();
        assert_eq!(values, [("one", 2.0), ("two", 1.7), ("three", 0.8)]);
    }

    #[test]
    fn unavailable_and_idle_are_distinct() {
        assert!(matches!(busiest(HashMap::new(), HashMap::new(), 100), Reading::Unavailable));
        let sample = || HashMap::from([(1, process("idle", 5))]);
        assert!(matches!(busiest(sample(), sample(), 100), Reading::Measured(rows) if rows.is_empty()));
    }
}
