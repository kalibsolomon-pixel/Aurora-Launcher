use std::sync::Arc;

use parking_lot::Mutex;

static USER_ACTIVITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Once the user has begun work, only an explicit restart may close this session.
pub fn mark_activity() {
    USER_ACTIVITY.store(true, std::sync::atomic::Ordering::Release);
}

pub fn has_user_activity() -> bool {
    USER_ACTIVITY.load(std::sync::atomic::Ordering::Acquire)
}

static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn restart_requested() -> bool {
    RESTART.load(std::sync::atomic::Ordering::Acquire)
}

pub fn request_restart() {
    RESTART.store(true, std::sync::atomic::Ordering::Release);
}

struct QuitCoordinatorInner {
    jobs: usize,
    mask: u32,
    can_quit_state: u32,
    on_quit: Option<Box<dyn FnOnce() + Send + Sync>>,
}

/// One shutdown vote. Share it through an Arc so dropping a listener cannot release a live vote.
pub struct QuitCoordinator {
    index: u32,
    shared: Arc<Mutex<QuitCoordinatorInner>>,
}

impl Drop for QuitCoordinator {
    fn drop(&mut self) {
        self.shared.lock().mask &= !(1 << self.index);
    }
}

/// A background job owns its shutdown hold even if its dialog closes.
pub struct JobGuard(Arc<Mutex<QuitCoordinatorInner>>);

impl Drop for JobGuard {
    fn drop(&mut self) {
        let mut guard = self.0.lock();
        guard.jobs -= 1;
        if guard.jobs == 0 && guard.can_quit_state & guard.mask == guard.mask {
            let callback = guard.on_quit.take();
            drop(guard);
            if let Some(quit) = callback {
                quit();
            }
        }
    }
}

impl QuitCoordinator {
    pub fn start_job(&self) -> Option<JobGuard> {
        let mut guard = self.shared.lock();
        guard.on_quit.as_ref()?;
        guard.jobs += 1;
        Some(JobGuard(self.shared.clone()))
    }

    pub fn new(on_quit: Box<dyn FnOnce() + Send + Sync>) -> Self {
        let inner = QuitCoordinatorInner {
            jobs: 0,
            mask: 1,
            can_quit_state: 0,
            on_quit: Some(on_quit),
        };
        Self {
            index: 0,
            shared: Arc::new(Mutex::new(inner)),
        }
    }

    /// Register an idle participant. It must block shutdown before starting work.
    pub fn fork_idle(&self) -> Self {
        let participant = self.fork();
        participant.set_can_quit(true);
        participant
    }

    /// Register work that must finish before shutdown, even between game sessions.
    pub fn fork(&self) -> Self {
        self.register(false).unwrap()
    }

    /// Claim a file transaction only if the last shutdown vote has not already been cast.
    pub fn try_fork(&self) -> Option<Self> {
        self.register(true)
    }

    fn register(&self, require_running: bool) -> Option<Self> {
        let mut guard = self.shared.lock();
        if require_running && guard.on_quit.is_none() {
            return None;
        }
        let index = guard.mask.trailing_ones();
        if index >= u32::BITS {
            panic!("QuitCoordinator only supports up to 32 forks");
        }
        guard.mask |= 1 << index;
        guard.can_quit_state &= !(1 << index);
        drop(guard);
        Some(Self {
            index,
            shared: self.shared.clone(),
        })
    }

    pub fn set_can_quit(&self, can_quit: bool) {
        let mut guard = self.shared.lock();
        if can_quit {
            guard.can_quit_state |= 1 << self.index;
            if guard.jobs == 0 && (guard.can_quit_state & guard.mask) == guard.mask {
                if let Some(on_quit) = guard.on_quit.take() {
                    drop(guard);
                    on_quit();
                }
            }
        } else {
            guard.can_quit_state &= !(1 << self.index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::QuitCoordinator;
    use std::sync::mpsc::channel;

    #[test]
    fn jobs_hold_shutdown_until_the_last_worker_finishes() {
        let (tx, rx) = std::sync::mpsc::channel();
        let coordinator = QuitCoordinator::new(Box::new(move || tx.send(()).unwrap()));
        let first = coordinator.start_job().unwrap();
        let second = coordinator.start_job().unwrap();
        coordinator.set_can_quit(true);
        drop(first);
        assert!(rx.try_recv().is_err());
        drop(second);
        rx.try_recv().unwrap();
        assert!(coordinator.start_job().is_none());
    }

    #[test]
    fn dropping_a_window_listener_keeps_the_main_window_vote() {
        let (send, recv) = channel();
        let frontend = std::sync::Arc::new(QuitCoordinator::new(Box::new(move || send.send(()).unwrap())));
        let listener = frontend.clone();
        let backend = frontend.fork_idle();
        backend.set_can_quit(false);
        drop(listener);
        backend.set_can_quit(true);
        assert!(recv.try_recv().is_err());
        frontend.set_can_quit(true);
        assert_eq!(recv.try_recv(), Ok(()));
    }

    #[test]
    fn shutdown_waits_for_a_transaction_and_rejects_new_ones_afterwards() {
        let (send, recv) = channel();
        let frontend = QuitCoordinator::new(Box::new(move || send.send(()).unwrap()));
        let transaction = frontend.try_fork().unwrap();
        frontend.set_can_quit(true);
        assert!(recv.try_recv().is_err());
        transaction.set_can_quit(true);
        assert_eq!(recv.try_recv(), Ok(()));
        assert!(frontend.try_fork().is_none());
    }

    #[test]
    fn closing_the_last_window_before_any_launch_quits() {
        let (send, recv) = channel();
        let frontend = QuitCoordinator::new(Box::new(move || send.send(()).unwrap()));
        let _backend = frontend.fork_idle();
        frontend.set_can_quit(true);
        assert_eq!(recv.try_recv(), Ok(()));
    }

    #[test]
    fn closing_between_benchmark_runs_waits_for_restoration() {
        let (send, recv) = channel();
        let frontend = QuitCoordinator::new(Box::new(move || send.send(()).unwrap()));
        let backend = frontend.fork_idle();
        let benchmark = backend.fork();
        backend.set_can_quit(false);
        frontend.set_can_quit(true);
        backend.set_can_quit(true);
        assert!(recv.try_recv().is_err());
        backend.set_can_quit(false);
        backend.set_can_quit(true);
        assert!(recv.try_recv().is_err());
        benchmark.set_can_quit(true);
        assert_eq!(recv.try_recv(), Ok(()));
    }

    #[test]
    fn a_pending_launch_or_game_keeps_the_backend_alive_until_it_finishes() {
        let (send, recv) = channel();
        let frontend = QuitCoordinator::new(Box::new(move || send.send(()).unwrap()));
        let backend = frontend.fork_idle();
        backend.set_can_quit(false);
        frontend.set_can_quit(true);
        assert!(recv.try_recv().is_err());
        backend.set_can_quit(true);
        assert_eq!(recv.try_recv(), Ok(()));
    }
}
