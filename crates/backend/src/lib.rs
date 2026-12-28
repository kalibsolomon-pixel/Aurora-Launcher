#![deny(unused_must_use)]

use std::ffi::{OsStr, OsString};

mod backend;
pub use backend::*;

mod backend_filesystem;
mod backend_handler;
mod account;
mod arcfactory;
mod content_artwork;
mod aurora_mods;
mod automatic_updates;
mod benchmark;
mod crash_bisect;
mod curseforge_manual_download;
mod directories;
mod discord_rpc;
mod duplicate;
mod export;
mod fs;
mod install_content;
mod instance;
mod java_manifest;
mod launch;
mod launch_wrapper;
mod launcher_import;
mod log_reader;
mod metadata;
mod mod_metadata;
mod id_slab;
mod persistent;
mod playtime_history;
mod quickplay_presets;
mod readiness;
mod restore_points;
mod server_list_pinger;
mod shortcut;
mod skin_manager;
mod storage;
mod syncing;
mod update;
pub use update::prepare_deferred;
mod handoff;
pub use handoff::restart_if_updated;
mod update_center;
mod verify_cache;
mod world_backups;

#[cfg(test)]
mod download_bench;

pub const KNOWN_SHADER_MODS: &[&'static str] = &["iris", "oculus", "optifine"];

/// Lazily initializes Rayon's global thread pool with a bounded thread count (2-3)
/// so idle startup never spawns Rayon worker threads until a parallel workload runs.
pub(crate) fn ensure_rayon_pool() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let threads = cpus.clamp(2, 3);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("aurora-worker-{i}"))
            .build_global();
    });
}

pub fn join_windows_shell(args: &[&str]) -> String {
    let mut string = String::new();

    let mut first = true;
    for arg in args {
        let mut backslashes = 0;

        if first {
            first = false;
        } else {
            string.push(' ');
        }

        if arg.is_empty() {
            string.push_str("\"\"");
            continue;
        }

        let quoted = arg.contains(&[' ', '\t']);
        if quoted {
            string.push('"');
        }

        for char in arg.chars() {
            if char == '\\' {
                backslashes += 1;
            } else if char == '"' {
                for _ in 0..backslashes {
                    string.push_str("\\\\");
                }
                string.push_str("\\\"");
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    string.push('\\');
                }
                backslashes = 0;
                string.push(char);
            }
        }

        if quoted {
            for _ in 0..backslashes {
                string.push_str("\\\\");
            }
        } else {
            for _ in 0..backslashes {
                string.push('\\');
            }
        }

        if quoted {
            string.push('"');
        }
    }

    string
}

pub fn join_windows_shell_os(args: &[&OsStr]) -> OsString {
    let mut string = Vec::new();

    let mut first = true;
    for arg in args {
        let mut backslashes = 0;

        if first {
            first = false;
        } else {
            string.push(b' ');
        }

        if arg.is_empty() {
            string.extend(b"\"\"");
            continue;
        }

        let arg_raw = arg.as_encoded_bytes();
        let quoted = arg_raw.contains(&b' ') || arg_raw.contains(&b'\t');
        if quoted {
            string.push(b'"');
        }

        for byte in arg_raw {
            if *byte == b'\\' {
                backslashes += 1;
            } else if *byte == b'"' {
                for _ in 0..backslashes*2 {
                    string.push(b'\\');
                }
                string.push(b'\\');
                string.push(b'"');
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    string.push(b'\\');
                }
                backslashes = 0;
                string.push(*byte);
            }
        }

        if quoted {
            for _ in 0..backslashes*2 {
                string.push(b'\\');
            }
        } else {
            for _ in 0..backslashes {
                string.push(b'\\');
            }
        }

        if quoted {
            string.push(b'"');
        }
    }

    unsafe {
        OsString::from_encoded_bytes_unchecked(string)
    }
}
