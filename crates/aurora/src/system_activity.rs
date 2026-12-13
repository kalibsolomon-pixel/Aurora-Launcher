//! Local Windows counter samples and adapter identification for user-requested pre-game checks.
//! No network requests, adapter names or polling in the background. App names are sampled
//! only by the separate, explicit app CPU check.

pub mod apps;

use std::{
    net::IpAddr,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIfEntry2Ex, GetIfTable2, GetUnicastIpAddressTable, IF_TYPE_ETHERNET_CSMACD,
            IF_TYPE_IEEE80211, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
            MibIfEntryNormal,
        },
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC},
    System::Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessTimes, GetSystemTimes},
};

use crate::performance::{HostMemory, host_memory};

// One process-wide byte total for launcher content. No file names, URLs or history.
static DOWNLOADED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_download(bytes: usize) {
    DOWNLOADED.fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Resolve the Windows utility independently of the working directory, PATH and environment.
/// Only the UI's explicit button press is allowed to start it.
pub fn task_manager_command() -> std::io::Result<std::process::Command> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, process::Stdio};
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buffer = vec![0u16; 32_768];
    // SAFETY: The Windows binding passes the writable slice and its exact capacity.
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if length == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(std::io::Error::other("Windows system directory path is too long"));
    }
    let system = PathBuf::from(OsString::from_wide(&buffer[..length]));
    if !system.is_absolute() {
        return Err(std::io::Error::other("Missing absolute Windows system directory"));
    }
    let mut command = std::process::Command::new(system.join("Taskmgr.exe"));
    command
        .current_dir(system)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

pub struct Counters {
    at: Instant,
    downloaded: u64,
    cpu: Option<CpuTimes>,
    traffic: Vec<Adapter>,
}

pub struct Activity {
    pub busy_percent: Option<u32>,
    /// Launcher CPU time as a percentage of all available CPU time, excluding child processes.
    pub launcher_percent: Option<f64>,
    /// Content bytes read from HTTP responses, independent of adapter and protocol overhead.
    pub content_mbps: Option<f64>,
    pub memory: Option<HostMemory>,
    pub network: Option<NetworkActivity>,
}

/// Active physical interfaces only. This does not identify the route to a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Ethernet,
    Wifi,
    Other,
    Multiple,
}

fn connection_kind(interface_type: u32) -> Connection {
    match interface_type {
        IF_TYPE_ETHERNET_CSMACD => Connection::Ethernet,
        IF_TYPE_IEEE80211 => Connection::Wifi,
        _ => Connection::Other,
    }
}

fn source_row(rows: &[MIB_UNICASTIPADDRESS_ROW], local: IpAddr) -> Option<&MIB_UNICASTIPADDRESS_ROW> {
    let mut matches = rows.iter().filter(|row| {
        // SAFETY: Windows tags each SOCKADDR_INET with the family of its active member.
        let ip = unsafe {
            match row.Address.si_family {
                AF_INET => IpAddr::from(row.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()),
                AF_INET6 => IpAddr::from(row.Address.Ipv6.sin6_addr.u.Byte),
                _ => return false,
            }
        };
        ip == local
    });
    let row = matches.next()?;
    matches.next().is_none().then_some(row)
}

/// Temporary counters for a saved-server check. No address or adapter identifier
/// leaves the check. Only compare readings from the same active physical adapter.
pub struct ConnectionSample {
    at: Instant,
    adapter: Adapter,
}

impl ConnectionSample {
    pub fn read(local: IpAddr) -> Option<Self> {
        let adapter = source_adapter(local)?;
        Some(Self {
            at: Instant::now(),
            adapter,
        })
    }

    pub fn connection(&self) -> Connection {
        connection_kind(self.adapter.interface_type)
    }

    pub fn same_adapter(&self, other: &Self) -> bool {
        self.adapter.id == other.adapter.id && self.adapter.interface_type == other.adapter.interface_type
    }

    pub fn traffic_since(&self, start: &Self) -> Option<NetworkActivity> {
        let seconds = self.at.duration_since(start.at).as_secs_f64();
        network_activity(&[start.adapter], &[self.adapter], seconds)
    }
}

/// Never infer a physical transport for a VPN, loopback or ambiguous address.
fn source_adapter(local: IpAddr) -> Option<Adapter> {
    let local = local.to_canonical();
    if local.is_loopback() || local.is_unspecified() {
        return None;
    }
    let mut table = ptr::null_mut();
    // SAFETY: The call initializes the output pointer on success.
    if unsafe { GetUnicastIpAddressTable(AF_UNSPEC, &mut table) }.is_err() || table.is_null() {
        return None;
    }
    let table = Table::<MIB_UNICASTIPADDRESS_TABLE>(table);
    // SAFETY: The guard owns the variable-sized table throughout this slice's lifetime.
    let rows = unsafe {
        let first = ptr::addr_of!((*table.0).Table).cast::<MIB_UNICASTIPADDRESS_ROW>();
        std::slice::from_raw_parts(first, (*table.0).NumEntries as usize)
    };
    let mut interface = MIB_IF_ROW2 {
        InterfaceLuid: source_row(rows, local)?.InterfaceLuid,
        ..Default::default()
    };
    // SAFETY: The copied interface identifier selects a single row in the writable buffer.
    if unsafe { GetIfEntry2Ex(MibIfEntryNormal, &mut interface) }.is_err() {
        return None;
    }
    physical_adapter(&interface)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetworkActivity {
    pub connection: Connection,
    pub received_mbps: f64,
    pub sent_mbps: f64,
    pub errors: u64,
    pub discards: u64,
}

impl Counters {
    pub fn read() -> Self {
        Self {
            at: Instant::now(),
            downloaded: DOWNLOADED.load(Ordering::Relaxed),
            cpu: cpu_times(),
            traffic: adapter_counters(),
        }
    }

    pub fn activity_since(&self, start: &Self) -> Activity {
        let seconds = self.at.duration_since(start.at).as_secs_f64();
        Activity {
            busy_percent: self.cpu.zip(start.cpu).and_then(|(end, start)| end.busy_since(start)),
            launcher_percent: self.cpu.zip(start.cpu).and_then(|(end, start)| end.launcher_since(start)),
            memory: host_memory(),
            content_mbps: self.downloaded.checked_sub(start.downloaded).and_then(|bytes| mbps(bytes, seconds)),
            network: network_activity(&start.traffic, &self.traffic, seconds),
        }
    }
}

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
    launcher: Option<u64>,
}

impl CpuTimes {
    fn busy_since(self, start: Self) -> Option<u32> {
        let total = self.total.checked_sub(start.total)?;
        let idle = self.idle.checked_sub(start.idle)?;
        let busy = total.checked_sub(idle)?;
        (total != 0).then(|| (100.0 * busy as f64 / total as f64).round() as u32)
    }

    fn launcher_since(self, start: Self) -> Option<f64> {
        let total = self.total.checked_sub(start.total)?;
        let used = self.launcher?.checked_sub(start.launcher?)?;
        (total > 0 && used <= total).then(|| 100.0 * used as f64 / total as f64)
    }
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn process_ticks(process: HANDLE) -> Option<(u64, u64)> {
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: Callers keep the process handle alive. All four buffers are distinct.
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some((ticks(created), ticks(kernel).checked_add(ticks(user))?))
}

fn cpu_times() -> Option<CpuTimes> {
    // GetSystemTimes only covers the calling thread's processor group.
    if unsafe { GetActiveProcessorGroupCount() } != 1 {
        return None;
    }
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: All three pointers refer to live, distinct output buffers.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let total = ticks(kernel).checked_add(ticks(user))?;
    // SAFETY: The current process pseudo-handle is valid here and must not be closed.
    let launcher = process_ticks(unsafe { GetCurrentProcess() }).map(|(_, used)| used);
    Some(CpuTimes {
        idle: ticks(idle),
        total, // System kernel time includes idle time.
        launcher,
    })
}

#[derive(Clone, Copy, Default)]
struct Adapter {
    id: windows::core::GUID,
    interface_type: u32,
    received: u64,
    sent: u64,
    in_errors: u64,
    out_errors: u64,
    in_discards: u64,
    out_discards: u64,
}

struct Table<T>(*mut T);
impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        // SAFETY: Each guard owns exactly one table allocated by IP Helper.
        unsafe { FreeMibTable(self.0.cast()) };
    }
}

fn adapter_counters() -> Vec<Adapter> {
    let mut table = ptr::null_mut();
    // SAFETY: GetIfTable2 initializes the pointer on success. Keep the table alive while reading its rows.
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return Vec::new();
    }
    let table = Table::<MIB_IF_TABLE2>(table);
    // SAFETY: Windows provides NumEntries consecutive rows beginning at the flexible Table member.
    let rows = unsafe {
        let first = ptr::addr_of!((*table.0).Table).cast::<windows::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2>();
        std::slice::from_raw_parts(first, (*table.0).NumEntries as usize)
    };
    rows.iter().filter_map(physical_adapter).collect()
}

fn physical_adapter(row: &MIB_IF_ROW2) -> Option<Adapter> {
    // HardwareInterface is the low bit. Counting virtual adapters as well can double-count VPN traffic.
    (row.OperStatus == IfOperStatusUp && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0).then(|| Adapter {
        id: row.InterfaceGuid,
        interface_type: row.Type,
        received: row.InOctets,
        sent: row.OutOctets,
        in_errors: row.InErrors,
        out_errors: row.OutErrors,
        in_discards: row.InDiscards,
        out_discards: row.OutDiscards,
    })
}

fn mbps(bytes: u64, seconds: f64) -> Option<f64> {
    (seconds > 0.0).then(|| bytes as f64 / seconds / 125_000.0)
}

fn network_activity(before: &[Adapter], after: &[Adapter], seconds: f64) -> Option<NetworkActivity> {
    if after.is_empty() || before.len() != after.len() {
        return None;
    }
    let mut down = 0u64;
    let mut up = 0u64;
    let mut errors = 0u64;
    let mut discards = 0u64;
    // A disconnected or reset adapter makes the sample inconclusive.
    for end in after {
        let start = before.iter().find(|a| a.id == end.id && a.interface_type == end.interface_type)?;
        down = down.checked_add(end.received.checked_sub(start.received)?)?;
        up = up.checked_add(end.sent.checked_sub(start.sent)?)?;
        errors = errors.checked_add(end.in_errors.checked_sub(start.in_errors)?)?;
        errors = errors.checked_add(end.out_errors.checked_sub(start.out_errors)?)?;
        discards = discards.checked_add(end.in_discards.checked_sub(start.in_discards)?)?;
        discards = discards.checked_add(end.out_discards.checked_sub(start.out_discards)?)?;
    }
    let connection = match after {
        [single] => connection_kind(single.interface_type),
        _ => Connection::Multiple,
    };
    Some(NetworkActivity {
        connection,
        received_mbps: mbps(down, seconds)?,
        sent_mbps: mbps(up, seconds)?,
        errors,
        discards,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_manager_uses_the_system_directory_without_a_shell_or_arguments() {
        let command = task_manager_command().unwrap();
        let program = std::path::Path::new(command.get_program());
        assert!(program.is_absolute());
        assert_eq!(program.file_name().unwrap(), "Taskmgr.exe");
        assert_eq!(program.parent(), command.get_current_dir());
        assert_eq!(command.get_args().count(), 0);
    }

    #[test]
    fn socket_source_matches_network_order_and_rejects_ambiguous_addresses() {
        use windows::Win32::Networking::WinSock::{
            IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET,
        };

        let v4 = [192, 0, 2, 9];
        let v6 = "2001:db8::42".parse::<std::net::Ipv6Addr>().unwrap().octets();
        let ipv4 = MIB_UNICASTIPADDRESS_ROW {
            InterfaceIndex: 10,
            Address: SOCKADDR_INET {
                Ipv4: SOCKADDR_IN {
                    sin_family: AF_INET,
                    sin_addr: IN_ADDR {
                        S_un: IN_ADDR_0 {
                            S_addr: u32::from_ne_bytes(v4),
                        },
                    },
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        let ipv6 = MIB_UNICASTIPADDRESS_ROW {
            InterfaceIndex: 11,
            Address: SOCKADDR_INET {
                Ipv6: SOCKADDR_IN6 {
                    sin6_family: AF_INET6,
                    sin6_addr: IN6_ADDR {
                        u: IN6_ADDR_0 { Byte: v6 },
                    },
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        let rows = [ipv4, ipv6];
        assert_eq!(source_row(&rows, v4.into()).unwrap().InterfaceIndex, 10);
        assert_eq!(source_row(&rows, v6.into()).unwrap().InterfaceIndex, 11);
        assert!(source_row(&rows, [9, 2, 0, 192].into()).is_none());
        assert!(source_row(&[ipv4, ipv4], v4.into()).is_none());
        assert!(ConnectionSample::read([127, 0, 0, 1].into()).is_none());
        assert!(ConnectionSample::read("::1".parse().unwrap()).is_none());
    }

    #[test]
    fn server_traffic_requires_the_same_physical_adapter_even_if_both_are_wifi() {
        let first = ConnectionSample {
            at: Instant::now(),
            adapter: Adapter {
                id: windows::core::GUID::from_u128(1),
                interface_type: IF_TYPE_IEEE80211,
                received: 500,
                sent: 200,
                ..Default::default()
            },
        };
        let mut last = ConnectionSample {
            at: first.at + std::time::Duration::from_secs(2),
            adapter: Adapter {
                received: 250_500,
                sent: 125_200,
                ..first.adapter
            },
        };
        let traffic = last.traffic_since(&first).unwrap();
        assert_eq!(traffic.connection, Connection::Wifi);
        assert_eq!((traffic.received_mbps, traffic.sent_mbps), (1.0, 0.5));
        last.adapter.id = windows::core::GUID::from_u128(2);
        assert!(!first.same_adapter(&last));
        assert_eq!(last.traffic_since(&first), None);
    }

    #[test]
    fn usage_excludes_idle_and_rejects_reset_counters() {
        let start = CpuTimes {
            idle: 40,
            total: 100,
            launcher: Some(10),
        };
        let end = CpuTimes {
            idle: 115,
            total: 200,
            launcher: Some(12),
        };
        assert_eq!(end.busy_since(start), Some(25));
        assert_eq!(start.busy_since(end), None);
        assert_eq!(start.busy_since(start), None);
        assert_eq!(end.launcher_since(start), Some(2.0));
        assert_eq!(start.launcher_since(start), None);
        assert_eq!(
            CpuTimes {
                launcher: Some(1),
                ..end
            }
            .launcher_since(start),
            None
        );
        let unavailable = CpuTimes { launcher: None, ..end };
        assert_eq!(unavailable.launcher_since(start), None);
        assert_eq!(unavailable.busy_since(start), Some(25));
    }

    #[test]
    fn content_rate_uses_the_sample_interval_even_if_the_network_adapter_changes() {
        let mut start = Counters {
            at: Instant::now(),
            downloaded: 1_000_000,
            cpu: None,
            traffic: vec![Adapter::default()],
        };
        let mut end = Counters {
            at: start.at + std::time::Duration::from_millis(2_500),
            downloaded: 1_156_250,
            cpu: None,
            traffic: Vec::new(),
        };
        let sample = end.activity_since(&start);
        assert_eq!(sample.network, None);
        assert_eq!(sample.content_mbps, Some(0.5));
        end.downloaded = 0;
        assert_eq!(end.activity_since(&start).content_mbps, None);
        start.downloaded = 0;
        assert_eq!(end.activity_since(&start).content_mbps, Some(0.0));
        assert_eq!(end.activity_since(&end).content_mbps, None);
    }

    #[test]
    fn traffic_follows_each_adapter_across_reordering_and_rejects_changes() {
        let adapter = |id, received, sent| Adapter {
            id: windows::core::GUID::from_u128(id),
            received,
            sent,
            ..Default::default()
        };
        let before = [adapter(1, 10, 200), adapter(2, 20, 300)];
        let after = [adapter(2, 125_020, 300), adapter(1, 125_010, 500_200)];
        let result = network_activity(&before, &after, 2.0).unwrap();
        assert_eq!(result.connection, Connection::Multiple);
        assert_eq!((result.received_mbps, result.sent_mbps), (1.0, 2.0));
        assert_eq!(network_activity(&after, &before, 2.0), None);
        assert_eq!(network_activity(&before, &after[..1], 2.0), None);
        assert_eq!(network_activity(&[], &[], 2.0), None);
        assert_eq!(network_activity(&before, &after, 0.0), None);
    }

    #[test]
    fn adapter_counts_only_new_events_and_rejects_a_single_reset_counter() {
        let start = Adapter {
            interface_type: IF_TYPE_IEEE80211,
            in_errors: 50,
            out_discards: 2,
            ..Default::default()
        };
        let mut end = Adapter {
            in_errors: 51,
            out_errors: 3,
            in_discards: 5,
            out_discards: 4,
            ..start
        };
        let result = network_activity(&[start], &[end], 2.0).unwrap();
        assert_eq!(result.connection, Connection::Wifi);
        assert_eq!((result.errors, result.discards), (4, 7));
        end.out_discards = 0;
        assert_eq!(network_activity(&[start], &[end], 2.0), None);
    }
}
