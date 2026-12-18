//! Work that can yield to a running game. One shared budget covers concurrent content transfers.
//! This paces response consumption. Socket buffers and requests already in flight can still burst.

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use tokio::{
    sync::{Mutex, OwnedMutexGuard, Semaphore, SemaphorePermit, watch},
    time::Instant,
};

/// Choose the connection pool when a download leaves the queue. The cap may have
/// changed since the caller started preparing an instance or looking up releases.
pub trait DownloadClient: Sync {
    fn for_download(&self, limited: bool) -> reqwest::Client;
}

impl DownloadClient for reqwest::Client {
    fn for_download(&self, _limited: bool) -> reqwest::Client {
        self.clone()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Active even with unlimited downloads, for example when only launch options are selected.
    pub competitive_active: bool,
    pub quiet_launcher: bool,
    pub defer_network: bool,
    pub pause_new_downloads: bool,
    pub download_kbps: Option<NonZeroU32>,
}

// Each permit represents one HTTP request, including retries and individual ranges.
// A separate file limit bounds out-of-order buffers without reducing small-file concurrency.
const MAX_REQUESTS: u32 = 48;
const MAX_LARGE_FILES: usize = 8;

#[derive(Debug)]
pub struct Gameplay {
    limits: watch::Sender<Limits>,
    file_worker: Arc<Mutex<()>>,
    launch_files: Semaphore,
    transfers: Semaphore,
    large_files: Semaphore,
    last_read: Mutex<Option<PacedRead>>,
}

/// An install can cancel its wait for a worker, then finish writing as one operation.
pub struct FileWorker(Option<OwnedMutexGuard<()>>);

impl FileWorker {
    pub async fn run<T: Send + 'static>(
        self,
        work: impl FnOnce(bool) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        tokio::task::spawn_blocking(move || self.execute(work)).await
    }

    fn execute<T>(self, work: impl FnOnce(bool) -> T) -> T {
        #[cfg(windows)]
        if self.0.is_some() {
            return background_scan(|| work(false));
        }
        work(self.0.is_none())
    }
}

#[derive(Clone, Copy, Debug)]
struct PacedRead {
    rate: NonZeroU32,
    deadline: Instant,
    completed: Instant,
}

/// A late timer and the next HTTP request can both consume time from the same budget.
/// Recover that time only for consecutive reads, up to one 16 KiB frame or 32 ms.
/// Idle connections and new rates always start without credit.
fn read_baseline(previous: Option<PacedRead>, now: Instant, rate: NonZeroU32) -> Instant {
    const MAX_GAP: Duration = Duration::from_millis(32);
    let Some(previous) = previous.filter(|last| last.rate == rate && now.duration_since(last.completed) <= MAX_GAP)
    else {
        return now;
    };
    let frame_time = Duration::from_secs_f64(16_384.0 / (f64::from(rate.get()) * 125.0));
    previous.deadline.max(now - MAX_GAP.min(frame_time))
}

impl Default for Gameplay {
    fn default() -> Self {
        Self {
            limits: watch::Sender::new(Limits::default()),
            file_worker: Arc::new(Mutex::new(())),
            launch_files: Semaphore::new(2),
            transfers: Semaphore::new(MAX_REQUESTS as usize),
            large_files: Semaphore::new(MAX_LARGE_FILES),
            last_read: Mutex::new(None),
        }
    }
}

/// Scope the Windows scheduling change to synchronous disk work on one blocking worker.
/// Neither the UI nor a later job reusing the thread should inherit it.
#[cfg(windows)]
fn background_scan<T>(scan: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    };

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: The guard stays on the thread that entered background mode, even during unwinding.
            if let Err(error) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) } {
                log::warn!("Could not restore file scan worker priority: {error}");
            }
        }
    }

    // SAFETY: GetCurrentThread yields a pseudo-handle valid for this thread. Only restore on success,
    // since Windows also rejects this call when the worker is already in background mode.
    let _restore = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
        .ok()
        .map(|_| Restore);
    scan()
}

impl Gameplay {
    pub fn set_limits(&self, limits: Limits) -> bool {
        self.limits.send_if_modified(|current| {
            let changed = *current != limits;
            *current = limits;
            changed
        })
    }

    pub fn quiet(&self) -> bool {
        self.limits.borrow().quiet_launcher
    }

    pub fn network_deferred(&self) -> bool {
        self.limits.borrow().defer_network
    }

    pub fn downloads_limited(&self) -> bool {
        self.limits.borrow().download_kbps.is_some()
    }

    /// Keep jobs queued without polling or treating a pause as a failed request.
    pub async fn wait_for_background(&self) {
        if self.network_deferred() {
            let mut limits = self.limits.subscribe();
            let _ = limits.wait_for(|state| !state.defer_network).await;
        }
    }

    /// Drop a cancellable request when play starts, including any queued permits or retries.
    /// Check the current limit before polling the request so a pending pause wins a tie.
    pub async fn until_network_paused<T>(&self, request: impl Future<Output = T>) -> Option<T> {
        let mut limits = self.limits.subscribe();
        tokio::select! {
            biased;
            _ = limits.wait_for(|state| state.defer_network) => None,
            result = request => Some(result),
        }
    }

    /// Allow a second file to download while the worker processes the first. Hold the
    /// slot through the write so a slow disk cannot queue dozens of full bodies in RAM.
    /// Requests that started before quiet mode can finish without acquiring a slot.
    pub async fn begin_launch_file(&self) -> Option<SemaphorePermit<'_>> {
        if !self.quiet() {
            return None;
        }
        let mut limits = self.limits.subscribe();
        tokio::select! {
            permit = self.launch_files.acquire() => permit.ok(),
            _ = limits.wait_for(|state| !state.quiet_launcher) => None,
        }
    }

    pub async fn reserve_file_worker(&self) -> FileWorker {
        let permit = if self.quiet() {
            let mut limits = self.limits.subscribe();
            tokio::select! {
                guard = self.file_worker.clone().lock_owned() => Some(guard),
                _ = limits.wait_for(|state| !state.quiet_launcher) => None,
            }
        } else {
            None
        };
        FileWorker(permit)
    }

    /// Wait outside the blocking pool. A cancelled caller may leave an active scan running,
    /// so the worker owns the permit until the actual filesystem work ends.
    pub async fn run_file_work<T: Send + 'static>(
        &self,
        scan: impl FnOnce(bool) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        self.reserve_file_worker().await.run(scan).await
    }

    /// Schedule a background refresh without occupying a blocking thread while another scan runs.
    pub fn spawn_file_work(self: &Arc<Self>, work: impl FnOnce() + Send + 'static) {
        let gameplay = self.clone();
        tokio::spawn(async move {
            if let Err(error) = gameplay.run_file_work(move |_| work()).await {
                log::warn!("Background file work stopped: {error}");
            }
        });
    }

    /// For a mutation that must finish before the caller can restore a directory on cancellation.
    /// Only the wait for the shared worker is interruptible. Never detach the mutation.
    pub async fn run_file_work_in_place<T>(&self, work: impl FnOnce(bool) -> T) -> T {
        let worker = self.reserve_file_worker().await;
        let job = || worker.execute(work);
        if tokio::runtime::Handle::current().runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(job)
        } else {
            job()
        }
    }

    pub async fn begin_request(&self, clients: &dyn DownloadClient) -> (SemaphorePermit<'_>, reqwest::Client) {
        let permit = self.begin_download().await;
        (permit, clients.for_download(self.downloads_limited()))
    }

    pub(crate) async fn begin_large_file(&self) -> SemaphorePermit<'_> {
        self.large_files.acquire().await.expect("file budget never closes")
    }

    pub(crate) fn spare_download_capacity(&self) -> bool {
        self.large_files.available_permits() == MAX_LARGE_FILES - 1
            && self.transfers.available_permits() >= MAX_REQUESTS as usize / 2
    }

    /// A capped request waits for all older requests to drain. Keep one permit so that
    /// lifting the cap can admit other readers immediately, even while this one is open.
    pub async fn begin_download(&self) -> SemaphorePermit<'_> {
        let mut limits = self.limits.subscribe();
        loop {
            let current = *limits.borrow_and_update();
            if current.pause_new_downloads {
                let _ = limits.changed().await;
                continue;
            }
            let count = if current.download_kbps.is_some() {
                MAX_REQUESTS
            } else {
                1
            };
            tokio::select! {
                biased;
                _ = limits.changed() => continue,
                result = self.transfers.acquire_many(count) => {
                    let mut permit = result.expect("download budget never closes");
                    if count > 1 {
                        drop(permit.split(count as usize - 1));
                    }
                    return permit;
                }
            }
        }
    }

    /// Call once per received content chunk, including when the speed limit is off.
    pub async fn pace(&self, bytes: usize) {
        #[cfg(windows)]
        crate::system_activity::record_download(bytes);
        if bytes == 0 || !self.downloads_limited() {
            return;
        }
        // FIFO across streams. No future slots are reserved by cancelled downloads.
        let mut last_read = self.last_read.lock().await;
        let mut limits = self.limits.subscribe();
        let mut remaining = bytes as f64;
        loop {
            let Some(rate) = limits.borrow_and_update().download_kbps else {
                return;
            };
            let bytes_per_second = f64::from(rate.get()) * 125.0;
            let start = Instant::now();
            let baseline = read_baseline(*last_read, start, rate);
            let deadline = baseline + Duration::from_secs_f64(remaining / bytes_per_second);
            if deadline > start {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => {},
                    _ = limits.changed() => {
                        remaining = (remaining - baseline.elapsed().as_secs_f64() * bytes_per_second).max(0.0);
                        *last_read = None;
                        continue;
                    },
                }
            }
            *last_read = Some(PacedRead {
                rate,
                deadline,
                completed: Instant::now(),
            });
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::Poll;

    fn limited() -> Limits {
        Limits {
            competitive_active: true,
            quiet_launcher: true,
            defer_network: true,
            pause_new_downloads: false,
            download_kbps: NonZeroU32::new(1_000),
        }
    }

    #[tokio::test]
    async fn quiet_scans_queue_before_spawning_and_resume_when_quiet_mode_ends() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        assert!(!mode.run_file_work(|parallel| parallel).await.unwrap());
        let _busy = mode.file_worker.lock().await;
        let mut waiting = std::pin::pin!(mode.run_file_work(|parallel| parallel));
        std::future::poll_fn(|cx| {
            assert!(waiting.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        mode.set_limits(Limits {
            quiet_launcher: false,
            ..limited()
        });
        assert!(tokio::time::timeout(Duration::from_secs(1), waiting).await.unwrap().unwrap());
        assert!(mode.downloads_limited());
    }

    #[cfg(windows)]
    #[test]
    fn windows_scan_restores_only_the_background_mode_it_started() {
        use windows::Win32::{
            Foundation::ERROR_THREAD_MODE_ALREADY_BACKGROUND,
            System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
            },
        };

        std::thread::spawn(|| {
            let begin = || unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            let end = || unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
            let assert_background = || {
                assert_eq!(begin().unwrap_err().code(), ERROR_THREAD_MODE_ALREADY_BACKGROUND.to_hresult());
            };
            background_scan(assert_background);
            begin().unwrap(); // The worker can enter background mode again.
            background_scan(|| {});
            assert_background(); // A scan must preserve background mode entered by its caller.
            end().unwrap();
            let _ = std::panic::catch_unwind(|| background_scan(|| panic!("scan failed")));
            begin().unwrap();
            end().unwrap();
        })
        .join()
        .unwrap();
    }

    #[tokio::test]
    async fn queued_mutations_cancel_before_changes_and_share_the_scan_worker() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let busy = mode.file_worker.lock().await;
        let mut changed = false;
        {
            let mut waiting = std::pin::pin!(mode.run_file_work_in_place(|_| changed = true));
            std::future::poll_fn(|cx| {
                assert!(waiting.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        drop(busy);
        mode.run_file_work_in_place(|parallel| {
            assert!(!parallel);
            assert!(mode.file_worker.try_lock().is_err());
        })
        .await;
        assert!(!changed);
        mode.set_limits(Limits::default());
        assert!(mode.run_file_work_in_place(|parallel| parallel).await);
    }

    #[tokio::test]
    async fn cancelling_the_caller_keeps_the_scan_slot_until_disk_work_finishes() {
        let mode = Arc::new(Gameplay::default());
        mode.set_limits(limited());
        let (started, ready) = tokio::sync::oneshot::channel();
        let (finish, wait) = std::sync::mpsc::channel();
        let worker = mode.clone();
        let caller = tokio::spawn(async move {
            worker
                .run_file_work(move |parallel| {
                    started.send(parallel).unwrap();
                    let _ = wait.recv_timeout(Duration::from_secs(5));
                })
                .await
        });
        assert!(!ready.await.unwrap());
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(mode.file_worker.try_lock().is_err());
        finish.send(()).unwrap();
        let _permit = tokio::time::timeout(Duration::from_secs(2), mode.file_worker.lock()).await.unwrap();
    }

    #[tokio::test]
    async fn quiet_launch_files_are_bounded_even_with_unlimited_bandwidth() {
        let mode = Gameplay::default();
        assert!(mode.begin_launch_file().await.is_none());
        mode.set_limits(Limits {
            quiet_launcher: true,
            ..Limits::default()
        });
        let writing = mode.begin_launch_file().await.unwrap();
        let _downloading = mode.begin_launch_file().await.unwrap();
        let mut next = std::pin::pin!(mode.begin_launch_file());
        assert!(std::future::poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx).is_pending())).await);
        drop(writing);
        let _third = tokio::time::timeout(Duration::from_secs(1), next).await.unwrap().unwrap();
        let mut waiting = std::pin::pin!(mode.begin_launch_file());
        assert!(std::future::poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx).is_pending())).await);
        mode.set_limits(Limits::default());
        assert!(tokio::time::timeout(Duration::from_secs(1), waiting).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn aggregate_request_and_large_file_limits_apply_across_callers() {
        let mode = Gameplay::default();
        let mut open = Vec::new();
        for _ in 0..MAX_REQUESTS {
            open.push(mode.begin_download().await);
        }
        let mut next = std::pin::pin!(mode.begin_download());
        assert!(futures::poll!(&mut next).is_pending());
        open.pop();
        drop(next.await);
        drop(open);
        let mut large = vec![mode.begin_large_file().await];
        assert!(mode.spare_download_capacity());
        for _ in 1..MAX_LARGE_FILES {
            large.push(mode.begin_large_file().await);
        }
        assert!(!mode.spare_download_capacity());
        let mut waiting = std::pin::pin!(mode.begin_large_file());
        assert!(futures::poll!(&mut waiting).is_pending());
        large.pop();
        drop(waiting.await);
    }

    #[tokio::test]
    async fn entering_play_does_not_open_an_extra_connection_alongside_previous_transfers() {
        let mode = Gameplay::default();
        let first = mode.begin_download().await;
        let second = mode.begin_download().await;
        mode.set_limits(limited());
        let mut next = std::pin::pin!(mode.begin_download());
        for active in [first, second] {
            std::future::poll_fn(|cx| {
                assert!(next.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            drop(active);
        }
        let _transfer = tokio::time::timeout(Duration::from_secs(1), next).await.unwrap();
    }

    #[tokio::test]
    async fn after_play_stops_queued_and_new_downloads_but_allows_existing_files_to_finish() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let open = mode.begin_download().await;
        let mut queued = std::pin::pin!(mode.begin_download());
        assert!(std::future::poll_fn(|cx| Poll::Ready(queued.as_mut().poll(cx).is_pending())).await);
        mode.set_limits(Limits {
            pause_new_downloads: true,
            ..limited()
        });
        tokio::time::timeout(Duration::from_secs(1), mode.pace(1_250)).await.unwrap();
        drop(open);
        assert!(std::future::poll_fn(|cx| Poll::Ready(queued.as_mut().poll(cx).is_pending())).await);
        assert!(tokio::time::timeout(Duration::from_millis(20), mode.begin_download()).await.is_err());
        mode.set_limits(limited());
        let resumed = tokio::time::timeout(Duration::from_secs(1), queued).await.unwrap();
        assert!(mode.network_deferred());
        mode.set_limits(Limits {
            pause_new_downloads: true,
            ..limited()
        });
        let mut pending = std::pin::pin!(mode.begin_download());
        assert!(std::future::poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx).is_pending())).await);
        mode.set_limits(Limits::default());
        let _next = tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap();
        drop(resumed);
    }

    #[tokio::test]
    async fn exiting_play_releases_queued_work_and_current_download() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let _first = mode.begin_download().await;
        let mut pending = std::pin::pin!(async {
            tokio::join!(mode.wait_for_background(), mode.begin_download(), mode.pace(1_250_000))
        });
        std::future::poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        mode.set_limits(Limits::default());
        let (_, _permit, _) = tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap();
        assert!(!mode.quiet());
    }

    #[tokio::test]
    async fn concurrent_transfers_share_megabits_per_second() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let start = Instant::now();
        tokio::join!(mode.pace(6250), mode.pace(6250));
        // The initial read receives no credit. 12,500 bytes at 1 Mbit/s takes 100 ms.
        assert!(start.elapsed() >= Duration::from_millis(99));
    }

    #[test]
    fn late_timers_recover_bounded_credit_only_for_consecutive_reads() {
        let now = Instant::now();
        let rate = NonZeroU32::new(1_000).unwrap();
        let fast = NonZeroU32::new(10_000).unwrap();
        let previous = PacedRead {
            rate,
            deadline: now - Duration::from_millis(24),
            completed: now - Duration::from_millis(10),
        };
        assert_eq!(read_baseline(None, now, rate), now);
        assert_eq!(read_baseline(Some(previous), now, fast), now);
        assert_eq!(read_baseline(Some(previous), now, rate), previous.deadline);
        let idle = now + Duration::from_secs(1);
        assert_eq!(read_baseline(Some(previous), idle, rate), idle);
        let late = PacedRead {
            deadline: now - Duration::from_secs(1),
            ..previous
        };
        assert_eq!(now - read_baseline(Some(late), now, rate), Duration::from_millis(32));
        let fast_read = PacedRead { rate: fast, ..late };
        assert!(now - read_baseline(Some(fast_read), now, fast) <= Duration::from_micros(13_108));
    }

    #[tokio::test]
    async fn raising_the_limit_retimes_an_in_flight_chunk() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let mut chunk = std::pin::pin!(mode.pace(125_000));
        std::future::poll_fn(|cx| {
            assert!(chunk.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        mode.set_limits(Limits {
            download_kbps: NonZeroU32::new(10_000),
            ..limited()
        });
        tokio::time::timeout(Duration::from_millis(750), chunk).await.unwrap();
        assert!(mode.network_deferred());
    }

    #[tokio::test]
    async fn cancelling_a_download_does_not_reserve_future_bandwidth() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let download = async {
            let _permit = mode.begin_download().await;
            mode.pace(1_250_000).await;
        };
        assert!(tokio::time::timeout(Duration::from_millis(10), download).await.is_err());
        tokio::time::timeout(Duration::from_secs(1), async {
            let _permit = mode.begin_download().await;
            mode.pace(1250).await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn paused_requests_never_start_and_unrelated_limits_do_not_cancel_them() {
        let mode = Gameplay::default();
        mode.set_limits(limited());
        let blocked = mode.until_network_paused(async { panic!("request started during play") }).await;
        assert_eq!(blocked, None::<()>);
        mode.set_limits(Limits::default());
        let reply = mode
            .until_network_paused(async {
                mode.set_limits(Limits {
                    defer_network: false,
                    ..limited()
                });
                tokio::task::yield_now().await;
                42
            })
            .await;
        assert_eq!(reply, Some(42));
    }

    #[tokio::test]
    async fn disabling_only_the_cap_does_not_resume_background_jobs() {
        let mode = Gameplay::default();
        mode.set_limits(Limits {
            download_kbps: None,
            ..limited()
        });
        let _first = mode.begin_download().await;
        let _second = tokio::time::timeout(Duration::from_secs(1), mode.begin_download()).await.unwrap();
        mode.pace(1_250_000).await;
        assert!(tokio::time::timeout(Duration::from_millis(10), mode.wait_for_background()).await.is_err());
        mode.set_limits(Limits::default());
        mode.wait_for_background().await;
    }
}
