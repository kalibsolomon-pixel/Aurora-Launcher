use std::sync::Arc;

use parking_lot::Mutex;

struct QuitCoordinatorInner {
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

impl QuitCoordinator {
    pub fn new(on_quit: Box<dyn FnOnce() + Send + Sync>) -> Self {
        let inner = QuitCoordinatorInner {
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
        let mut guard = self.shared.lock();
        let index = guard.mask.trailing_ones();
        if index >= u32::BITS {
            panic!("QuitCoordinator only supports up to 32 forks");
        }
        guard.mask |= 1 << index;
        guard.can_quit_state &= !(1 << index);
        drop(guard);
        Self {
            index,
            shared: self.shared.clone()
        }
    }

    pub fn set_can_quit(&self, can_quit: bool) {
        let mut guard = self.shared.lock();
        if can_quit {
            guard.can_quit_state |= 1 << self.index;
            if (guard.can_quit_state & guard.mask) == guard.mask {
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
