use crate::PandoraExitStatus;
#[cfg(unix)]
use crate::unix::unix_helpers::cvt_r;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ProcessTerminateState {
    Running,
    Closed,
    Killed,
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GamePriority {
    Unmanaged,
    Normal,
    Raised,
}

#[derive(Debug)]
pub struct PandoraProcess {
    #[cfg(unix)]
    pub(crate) pid: libc::pid_t,
    #[cfg(windows)]
    pub(crate) process_handle: windows::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    game_priority: GamePriority,

    terminate_state: ProcessTerminateState,
    exit_status: Option<PandoraExitStatus>,
}

unsafe impl Send for PandoraProcess {}
unsafe impl Sync for PandoraProcess {}

#[cfg(windows)]
impl Drop for PandoraProcess {
    fn drop(&mut self) {
        use windows::core::Free;
        if self.exit_status.is_none() && self.game_priority == GamePriority::Raised {
            // The launcher can detach from a live child, for example on instance removal.
            let _ = self.set_game_priority(false);
        }
        unsafe {
            std::mem::take(&mut self.process_handle).free();
        }
    }
}

impl PandoraProcess {
    #[cfg(unix)]
    pub(crate) fn new(pid: libc::pid_t) -> Self {
        Self {
            pid,
            terminate_state: ProcessTerminateState::Running,
            exit_status: None,
        }
    }

    #[cfg(windows)]
    pub(crate) fn new(
        process_handle: windows::Win32::Foundation::HANDLE,
    ) -> Self {
        Self {
            process_handle,
            game_priority: GamePriority::Unmanaged,
            terminate_state: ProcessTerminateState::Running,
            exit_status: None,
        }
    }

    // Try to kill the process nicely (SIGTERM / WM_CLOSE)
    pub fn close(&mut self) -> std::io::Result<()> {
        if self.terminate_state >= ProcessTerminateState::Closed {
            return Ok(());
        }
        self.terminate_state = ProcessTerminateState::Closed;

        #[cfg(unix)]
        unsafe { cvt_r(|| libc::kill(self.pid, libc::SIGTERM))? };

        #[cfg(windows)]
        unsafe {
            use windows::Win32::{Foundation::LPARAM, System::Threading::GetProcessId, UI::WindowsAndMessaging::EnumWindows};

            let process = GetProcessId(self.process_handle);

            if process == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::Other, "stop: unable to get process id for handle"));
            }

            let mut data = CloseWindowData {
                match_process: process,
                found: false,
            };

            EnumWindows(Some(close_window_matching), LPARAM(&mut data as *mut _ as isize))?;

            if !data.found {
                // Unable to find a window to send WM_CLOSE, send TerminateProcess instead
                self.terminate_state = ProcessTerminateState::Killed;
                windows::Win32::System::Threading::TerminateProcess(self.process_handle, 1)?;
            }
        }

        Ok(())
    }

    pub fn id(&self) -> u32 {
        #[cfg(unix)]
        return self.pid as u32;
        #[cfg(windows)]
        return unsafe {
            windows::Win32::System::Threading::GetProcessId(self.process_handle)
        };
    }

    /// The caller identifies direct game launches once. Wrappers and helpers stay unmanaged.
    #[cfg(windows)]
    pub fn mark_direct_game(&mut self) {
        self.game_priority = GamePriority::Normal;
    }

    /// Only change a normal-priority game, and only undo a change we still own.
    #[cfg(windows)]
    pub fn set_game_priority(&mut self, enabled: bool) -> windows::core::Result<()> {
        use windows::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, GetPriorityClass, NORMAL_PRIORITY_CLASS, SetPriorityClass,
        };
        let (expected, requested, next) = match (self.game_priority, enabled) {
            (GamePriority::Normal, true) => (NORMAL_PRIORITY_CLASS, ABOVE_NORMAL_PRIORITY_CLASS, GamePriority::Raised),
            (GamePriority::Raised, false) => (ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, GamePriority::Normal),
            _ => return Ok(()),
        };
        // SAFETY: The original process handle stays open for the entire call, including during Drop.
        let current = unsafe { GetPriorityClass(self.process_handle) };
        if current == 0 {
            return Err(windows::core::Error::from_thread());
        }
        if current != expected.0 {
            // Another program or the player chose a different priority. Leave this session alone.
            self.game_priority = GamePriority::Unmanaged;
            return Ok(());
        }
        unsafe { SetPriorityClass(self.process_handle, requested)? };
        self.game_priority = next;
        Ok(())
    }

    /// Opts the process out of Windows power throttling (EcoQoS), so a game that loses focus or runs on battery keeps
    /// full CPU speed. Best effort: returns whether Windows accepted it (older Windows 10 builds lack the setting).
    #[cfg(windows)]
    pub fn opt_out_of_power_throttling(&self) -> bool {
        use windows::Win32::System::Threading::{
            PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
        };
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        unsafe {
            SetProcessInformation(
                self.process_handle,
                ProcessPowerThrottling,
                (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .is_ok()
    }

    // Kill the process forcefully (SIGKILL / TerminateProcess())
    pub fn kill(mut self) -> std::io::Result<()> {
        if self.terminate_state >= ProcessTerminateState::Killed {
            return Ok(());
        }
        self.terminate_state = ProcessTerminateState::Killed;

        #[cfg(unix)]
        unsafe { cvt_r(|| libc::kill(self.pid, libc::SIGKILL))? };

        #[cfg(windows)]
        unsafe { windows::Win32::System::Threading::TerminateProcess(self.process_handle, 1)?; }

        Ok(())
    }

    pub fn wait(self) -> std::io::Result<PandoraExitStatus> {
        // Need to remember the exit status due to waitpid at-most-once semantics
        if let Some(exit_status) = self.exit_status {
            return Ok(exit_status);
        }

        #[cfg(unix)]
        {
            let mut status = 0 as libc::c_int;
            cvt_r(|| unsafe { libc::waitpid(self.pid, &mut status, 0) })?;
            return Ok(PandoraExitStatus(status));
        }

        #[cfg(windows)]
        unsafe {
            let wait = windows::Win32::System::Threading::WaitForSingleObject(self.process_handle, windows::Win32::System::Threading::INFINITE);
            if wait == windows::Win32::Foundation::WAIT_FAILED {
                return Err(windows::core::Error::from_thread().into());
            }

            let mut code = 0;
            windows::Win32::System::Threading::GetExitCodeProcess(self.process_handle, &mut code)?;
            return Ok(PandoraExitStatus(code));
        }
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<PandoraExitStatus>> {
        // Need to remember the exit status due to waitpid at-most-once semantics
        if let Some(exit_status) = self.exit_status {
            return Ok(Some(exit_status));
        }

        #[cfg(unix)]
        {
            let mut status = 0 as libc::c_int;
            let pid = cvt_r(|| unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) })?;
            if pid == 0 {
                return Ok(None);
            } else {
                self.exit_status = Some(PandoraExitStatus(status));
                return Ok(self.exit_status);
            }
        }

        #[cfg(windows)]
        unsafe {
            let wait = windows::Win32::System::Threading::WaitForSingleObject(self.process_handle, 0);
            if wait == windows::Win32::Foundation::WAIT_FAILED {
                return Err(windows::core::Error::from_thread().into());
            } else if wait == windows::Win32::Foundation::WAIT_TIMEOUT {
                return Ok(None);
            }

            let mut code = 0;
            windows::Win32::System::Threading::GetExitCodeProcess(self.process_handle, &mut code)?;
            self.exit_status = Some(PandoraExitStatus(code));
            return Ok(self.exit_status);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use crate::{PandoraCommand, PandoraStdioReadMode, PandoraStdioWriteMode};
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass,
        NORMAL_PRIORITY_CLASS, SetPriorityClass,
    };

    #[tokio::test]
    async fn priority_applies_only_to_the_spawned_child() {
        // The child runs this test alone and exits when the parent closes the input pipe.
        if std::env::var_os("AURORA_PRIORITY_TEST_CHILD").is_some() {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            return;
        }

        let parent = unsafe { GetPriorityClass(GetCurrentProcess()) };
        let mut command = PandoraCommand::new(std::env::current_exe().unwrap().into_os_string());
        command.arg("--exact");
        command.arg("process::tests::priority_applies_only_to_the_spawned_child");
        command.env("AURORA_PRIORITY_TEST_CHILD", "1");
        command.stdin(PandoraStdioWriteMode::Pipe);
        command.stdout(PandoraStdioReadMode::Null);
        let mut child = command.spawn().await.unwrap();
        let handle = child.process.process_handle;
        // Use a known baseline even if the test runner is itself running at reduced priority.
        unsafe { SetPriorityClass(handle, NORMAL_PRIORITY_CLASS) }.unwrap();
        child.process.set_game_priority(true).unwrap();
        assert_eq!(unsafe { GetPriorityClass(handle) }, NORMAL_PRIORITY_CLASS.0);

        child.process.mark_direct_game();
        child.process.set_game_priority(true).unwrap();
        assert_eq!(unsafe { GetPriorityClass(handle) }, ABOVE_NORMAL_PRIORITY_CLASS.0);
        child.process.set_game_priority(false).unwrap();
        assert_eq!(unsafe { GetPriorityClass(handle) }, NORMAL_PRIORITY_CLASS.0);

        child.process.set_game_priority(true).unwrap();
        unsafe { SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS) }.unwrap();
        child.process.set_game_priority(false).unwrap();
        child.process.set_game_priority(true).unwrap();
        assert_eq!(unsafe { GetPriorityClass(handle) }, BELOW_NORMAL_PRIORITY_CLASS.0);
        drop(child.stdin);
        assert!(child.process.wait().unwrap().success());
        assert_eq!(unsafe { GetPriorityClass(GetCurrentProcess()) }, parent);
    }
}

#[cfg(windows)]
struct CloseWindowData {
    match_process: u32,
    found: bool,
}

#[cfg(windows)]
extern "system" fn close_window_matching(hwnd: windows::Win32::Foundation::HWND, lparam: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
    use windows::Win32::{Foundation::{LPARAM, TRUE, WPARAM}, UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_CLOSE}};

    let data = unsafe { (lparam.0 as *mut CloseWindowData).as_mut().unwrap() };

    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)); }

    if process_id != 0 && process_id == data.match_process {
        _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM::default(), LPARAM::default()) };
        data.found = true;
    }

    TRUE
}
