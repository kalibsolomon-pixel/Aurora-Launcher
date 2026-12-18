//! Fast stat-validated SHA-1 verification cache for launcher-managed files.
//!
//! Every download is still cryptographically verified before being written to disk.
//! On subsequent launches, unchanged files whose `(len, modified)` metadata match
//! a previously verified SHA-1 avoid re-reading and re-hashing hundreds of megabytes.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::UNIX_EPOCH,
};

use parking_lot::RwLock;
use rustc_hash::FxHashMap;

const CACHE_MAGIC: &[u8; 4] = b"AVFC";
const CACHE_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VerifiedEntry {
    len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    sha1: [u8; 20],
}

pub struct VerifiedFileCache {
    path: PathBuf,
    entries: RwLock<FxHashMap<PathBuf, VerifiedEntry>>,
    dirty: AtomicBool,
    saving: AtomicBool,
    write_lock: parking_lot::Mutex<()>,
}

static CACHE_PATH: OnceLock<PathBuf> = OnceLock::new();
static GLOBAL_CACHE: OnceLock<Arc<VerifiedFileCache>> = OnceLock::new();

pub fn init(cache_path: PathBuf) {
    let _ = CACHE_PATH.set(cache_path);
}

fn global_cache() -> Option<&'static Arc<VerifiedFileCache>> {
    if let Some(cache) = GLOBAL_CACHE.get() {
        return Some(cache);
    }
    let path = CACHE_PATH.get()?;
    Some(GLOBAL_CACHE.get_or_init(|| Arc::new(VerifiedFileCache::load(path.clone()))))
}

pub fn is_dirty() -> bool {
    GLOBAL_CACHE.get().is_some_and(|cache| cache.dirty.load(Ordering::Acquire))
}

pub fn flush_if_dirty_background(gameplay: &Arc<aurora::gameplay::Gameplay>) {
    if let Some(cache) = GLOBAL_CACHE.get() {
        cache.flush_if_dirty_background(gameplay);
    }
}

pub fn flush_sync() {
    if let Some(cache) = GLOBAL_CACHE.get() {
        cache.flush_sync();
    }
}

/// Checks whether `path` matches `expected_hash` (and optional `expected_size`),
/// using the `(len, modified)` cache before falling back to a full SHA-1 read.
pub fn check_verified_sha1(path: &Path, expected_hash: [u8; 20], expected_size: Option<u64>) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let len = meta.len();
    if let Some(expected_size) = expected_size
        && len != expected_size
    {
        return false;
    }
    let mtime = file_mtime(&meta);

    if let Some((mtime_secs, mtime_nanos)) = mtime
        && let Some(cache) = global_cache()
        && cache.matches(path, len, mtime_secs, mtime_nanos, expected_hash)
    {
        return true;
    }

    let ok = crate::fs::check_sha1_hash(path, expected_hash).unwrap_or(false);
    if ok
        && let Some((mtime_secs, mtime_nanos)) = mtime
        && let Some(cache) = global_cache()
    {
        cache.insert(
            path.to_path_buf(),
            VerifiedEntry {
                len,
                mtime_secs,
                mtime_nanos,
                sha1: expected_hash,
            },
        );
    }
    ok
}

/// Records `path` as verified with `sha1` using metadata already read from the open file handle.
pub fn record_verified_sha1_from_meta(path: &Path, meta: &std::fs::Metadata, sha1: [u8; 20]) {
    let Some(cache) = global_cache() else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    if let Some((mtime_secs, mtime_nanos)) = file_mtime(meta) {
        cache.insert(
            path.to_path_buf(),
            VerifiedEntry {
                len: meta.len(),
                mtime_secs,
                mtime_nanos,
                sha1,
            },
        );
    }
}

/// Records `path` as verified with `sha1` using its current on-disk `(len, modified)`.
pub fn record_verified_sha1(path: &Path, sha1: [u8; 20]) {
    let Some(cache) = global_cache() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    if let Some((mtime_secs, mtime_nanos)) = file_mtime(&meta) {
        cache.insert(
            path.to_path_buf(),
            VerifiedEntry {
                len: meta.len(),
                mtime_secs,
                mtime_nanos,
                sha1,
            },
        );
    }
}

fn file_mtime(meta: &std::fs::Metadata) -> Option<(u64, u32)> {
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs(), dur.subsec_nanos()))
}

impl VerifiedFileCache {
    fn load(path: PathBuf) -> Self {
        let mut entries = FxHashMap::default();
        if let Ok(bytes) = std::fs::read(&path) {
            Self::decode(&bytes, &mut entries);
        }
        Self {
            path,
            entries: RwLock::new(entries),
            dirty: AtomicBool::new(false),
            saving: AtomicBool::new(false),
            write_lock: parking_lot::Mutex::new(()),
        }
    }

    fn matches(&self, path: &Path, len: u64, mtime_secs: u64, mtime_nanos: u32, expected_hash: [u8; 20]) -> bool {
        let guard = self.entries.read();
        guard.get(path).is_some_and(|entry| {
            entry.len == len
                && entry.mtime_secs == mtime_secs
                && entry.mtime_nanos == mtime_nanos
                && entry.sha1 == expected_hash
        })
    }

    fn insert(&self, path: PathBuf, entry: VerifiedEntry) {
        let mut guard = self.entries.write();
        if guard.len() >= MAX_ENTRIES && !guard.contains_key(&path) {
            // Simple bounded reset when exceeding 50k entries to prevent unbounded growth.
            let target = MAX_ENTRIES / 2;
            let mut count = 0;
            guard.retain(|_, _| {
                count += 1;
                count <= target
            });
        }
        if guard.insert(path, entry) != Some(entry) {
            self.dirty.store(true, Ordering::Release);
        }
    }

    fn encode_snapshot(&self) -> Vec<u8> {
        let guard = self.entries.read();
        let mut out = Vec::with_capacity(12 + guard.len() * 88);
        out.extend_from_slice(CACHE_MAGIC);
        out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // CRC32 placeholder

        for (path, entry) in guard.iter() {
            let Some(path_str) = path.to_str() else {
                continue;
            };
            let path_bytes = path_str.as_bytes();
            if path_bytes.len() > u16::MAX as usize {
                continue;
            }
            out.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(path_bytes);
            out.extend_from_slice(&entry.len.to_le_bytes());
            out.extend_from_slice(&entry.mtime_secs.to_le_bytes());
            out.extend_from_slice(&entry.mtime_nanos.to_le_bytes());
            out.extend_from_slice(&entry.sha1);
        }

        let crc = crc32fast::hash(&out[12..]);
        out[8..12].copy_from_slice(&crc.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8], out: &mut FxHashMap<PathBuf, VerifiedEntry>) {
        if bytes.len() < 12 || &bytes[0..4] != CACHE_MAGIC {
            return;
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != CACHE_VERSION {
            return;
        }
        let expected_crc = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if crc32fast::hash(&bytes[12..]) != expected_crc {
            return;
        }

        let mut cursor = 12usize;
        while cursor + 2 <= bytes.len() && out.len() < MAX_ENTRIES {
            let path_len = u16::from_le_bytes(bytes[cursor..cursor + 2].try_into().unwrap()) as usize;
            cursor += 2;
            let record_tail = path_len + 8 + 8 + 4 + 20;
            if cursor + record_tail > bytes.len() {
                break;
            }
            let path_bytes = &bytes[cursor..cursor + path_len];
            cursor += path_len;
            let len = u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().unwrap());
            cursor += 8;
            let mtime_secs = u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().unwrap());
            cursor += 8;
            let mtime_nanos = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap());
            cursor += 4;
            let mut sha1 = [0u8; 20];
            sha1.copy_from_slice(&bytes[cursor..cursor + 20]);
            cursor += 20;

            if let Ok(path_str) = std::str::from_utf8(path_bytes) {
                out.insert(
                    PathBuf::from(path_str),
                    VerifiedEntry {
                        len,
                        mtime_secs,
                        mtime_nanos,
                        sha1,
                    },
                );
            }
        }
    }

    fn flush_if_dirty_background(self: &Arc<Self>, gameplay: &Arc<aurora::gameplay::Gameplay>) {
        if !self.dirty.load(Ordering::Acquire) {
            return;
        }
        if self.saving.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        // Leave dirty set until the worker starts. Shutdown can flush a queued save itself.
        let cache = scopeguard::guard(self.clone(), |cache| {
            cache.saving.store(false, Ordering::Release);
        });
        gameplay.spawn_file_work(move || cache.flush_sync());
    }

    fn flush_sync(&self) {
        // A slower background snapshot must never replace a newer one during shutdown.
        let _writer = self.write_lock.lock();
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let data = self.encode_snapshot();
        if crate::fs::write_atomic(&self.path, &data).is_err() {
            self.dirty.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use sha1::{Digest, Sha1};

    use super::*;

    #[tokio::test]
    async fn shutdown_captures_the_latest_changes_while_a_quiet_save_is_queued() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("aurora-save-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("cache.bin");
        let _cleanup = scopeguard::guard((), |_| {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_dir(&dir);
        });
        let mode = Arc::new(aurora::gameplay::Gameplay::default());
        mode.set_limits(aurora::gameplay::Limits {
            quiet_launcher: true,
            ..Default::default()
        });
        let busy = mode.reserve_file_worker().await;
        let cache = Arc::new(VerifiedFileCache::load(path.clone()));
        let file = dir.join("asset");
        let entry = VerifiedEntry {
            len: 32,
            mtime_secs: 5,
            mtime_nanos: 0,
            sha1: [1; 20],
        };
        cache.insert(file.clone(), entry);
        cache.flush_if_dirty_background(&mode);
        tokio::task::yield_now().await;
        assert!(cache.saving.load(Ordering::Acquire));
        assert!(cache.dirty.load(Ordering::Acquire));
        assert!(!path.exists());

        cache.insert(file.clone(), VerifiedEntry { sha1: [2; 20], ..entry });
        cache.flush_if_dirty_background(&mode);
        cache.flush_sync();
        let latest = || VerifiedFileCache::load(path.clone()).matches(&file, 32, 5, 0, [2; 20]);
        assert!(latest());
        assert!(!cache.dirty.load(Ordering::Acquire));
        drop(busy);
        tokio::time::timeout(Duration::from_secs(3), async {
            while cache.saving.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(latest());
    }

    #[test]
    fn round_trips_verified_entries_and_detects_tampering() {
        let dir = std::env::temp_dir().join(format!("aurora-verify-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("sample.jar");
        let payload = b"hello verified world";
        std::fs::write(&file, payload).unwrap();
        let sha1: [u8; 20] = Sha1::digest(payload).into();

        let cache_path = dir.join("verified_sha1.bin");
        let cache = VerifiedFileCache::load(cache_path.clone());
        let meta = std::fs::metadata(&file).unwrap();
        let (secs, nanos) = file_mtime(&meta).unwrap();
        cache.insert(
            file.clone(),
            VerifiedEntry {
                len: meta.len(),
                mtime_secs: secs,
                mtime_nanos: nanos,
                sha1,
            },
        );
        assert!(cache.matches(&file, meta.len(), secs, nanos, sha1));
        assert!(!cache.matches(&file, meta.len() + 1, secs, nanos, sha1));
        cache.flush_sync();

        let reloaded = VerifiedFileCache::load(cache_path);
        assert!(reloaded.matches(&file, meta.len(), secs, nanos, sha1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_corrupted_cache_file() {
        let mut entries = FxHashMap::default();
        VerifiedFileCache::decode(b"AVFC\x01\x00\x00\x00\xde\xad\xbe\xefgarbage", &mut entries);
        assert!(entries.is_empty());
    }

    #[test]
    #[ignore]
    fn bench_warm_asset_verification_4000_files() {
        use rayon::prelude::*;

        let dir = std::env::temp_dir().join(format!("aurora-verify-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let count = 4000usize;
        let payload = vec![0x5Au8; 16 * 1024]; // 16 KiB each = 64 MiB total
        let mut files = Vec::with_capacity(count);
        for i in 0..count {
            let p = dir.join(format!("obj_{i:04}.dat"));
            let mut data = payload.clone();
            data[0..4].copy_from_slice(&(i as u32).to_le_bytes());
            let sha1: [u8; 20] = Sha1::digest(&data).into();
            std::fs::write(&p, &data).unwrap();
            files.push((p, data.len() as u64, sha1));
        }

        // Baseline: sequential full SHA-1 re-hash (previous launcher behavior).
        let t0 = std::time::Instant::now();
        let mut baseline_ok = 0usize;
        for (path, _, sha1) in &files {
            if let Ok(mut f) = std::fs::File::open(path)
                && crate::fs::hash_reader_sha1(&mut f).ok() == Some(*sha1)
            {
                baseline_ok += 1;
            }
        }
        let baseline_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(baseline_ok, count);

        // Warm cache populated from prior launch / download.
        let cache = VerifiedFileCache::load(dir.join("verified_sha1.bin"));
        for (path, _, sha1) in &files {
            if let Ok(meta) = std::fs::metadata(path)
                && let Some((secs, nanos)) = file_mtime(&meta)
            {
                cache.insert(
                    path.clone(),
                    VerifiedEntry {
                        len: meta.len(),
                        mtime_secs: secs,
                        mtime_nanos: nanos,
                        sha1: *sha1,
                    },
                );
            }
        }

        // Optimized: parallel rayon stat + verified-file cache fast path.
        let t1 = std::time::Instant::now();
        let fast_ok: usize = files
            .par_iter()
            .filter(|(path, expected_len, sha1)| {
                let Ok(meta) = std::fs::metadata(path) else {
                    return false;
                };
                if meta.len() != *expected_len {
                    return false;
                }
                if let Some((secs, nanos)) = file_mtime(&meta)
                    && cache.matches(path, meta.len(), secs, nanos, *sha1)
                {
                    return true;
                }
                false
            })
            .count();
        let fast_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(fast_ok, count);

        let _ = std::fs::remove_dir_all(&dir);
        println!(
            "BENCH warm_verify (4,000 files, 64 MiB): baseline_sha1={baseline_ms:.2}ms optimized_cache_rayon={fast_ms:.2}ms speedup={:.2}x",
            baseline_ms / fast_ms.max(0.001)
        );
    }
}
