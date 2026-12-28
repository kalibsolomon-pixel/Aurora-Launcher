//! The existing process supervises the replacement after normal launcher shutdown.
//! A successful spawn alone is insufficient: wait for a rendered window and backend readiness.
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Pending {
    exe: PathBuf,
    staged: PathBuf,
    digest: [u8; 32],
    root: PathBuf,
    version: String,
}

static PENDING: OnceLock<Pending> = OnceLock::new();

pub(crate) fn prepare(exe: PathBuf, staged: PathBuf, bytes: &[u8], root: &Path, version: String) -> Result<(), String> {
    PENDING
        .set(Pending {
            exe,
            staged,
            version,
            digest: Sha256::digest(bytes).into(),
            root: root.to_owned(),
        })
        .map_err(|_| "An update is already ready.".to_string())
}

fn marker(root: &Path, token: Uuid) -> PathBuf {
    root.join(format!("update-{token}.ready"))
}

pub(crate) fn window_ready(root: &Path) {
    let Some(token) = std::env::var("AURORA_UPDATE_TOKEN").ok().and_then(|s| Uuid::parse_str(&s).ok()) else {
        return;
    };
    let _ = fs::File::create_new(marker(root, token));
}

fn replace(exe: &Path, staged: &Path, backup: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows::{
            Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW},
            core::HSTRING,
        };
        // All three names belong to the same local installation directory.
        unsafe {
            ReplaceFileW(
                &HSTRING::from(exe.as_os_str()),
                &HSTRING::from(staged.as_os_str()),
                &HSTRING::from(backup.as_os_str()),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        }
        .map_err(io::Error::other)
    }
    #[cfg(unix)]
    {
        fs::hard_link(exe, backup)?;
        if let Err(err) = fs::rename(staged, exe) {
            let _ = fs::remove_file(backup);
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) fn install_manual(exe: &Path, staged: &Path, root: &Path) -> io::Result<()> {
    let token = Uuid::new_v4();
    let backup = exe.with_added_extension(format!("{token}.previous"));
    replace(exe, staged, &backup)?;
    retire(root, &backup, token);
    Ok(())
}

fn retire(root: &Path, backup: &Path, token: Uuid) {
    if fs::remove_file(backup).is_err() {
        let _ = fs::write(root.join("retired-launcher"), token.to_string());
    }
}

fn supervise(
    command: &mut Command,
    root: &Path,
    token: Uuid,
    timeout: Duration,
    retry_instance: &mut Option<&str>,
) -> io::Result<std::process::Child> {
    let ready = marker(root, token);
    let _cleanup = scopeguard::guard(&ready, |path| {
        let _ = fs::remove_file(path);
    });
    let mut child = command
        .env("AURORA_UPDATE_TOKEN", token.to_string())
        .env("AURORA_JUST_UPDATED", "1")
        .spawn()?;
    let start = Instant::now();
    loop {
        if ready.is_file() {
            // Once the new UI is up, the shortcut may have started Minecraft already.
            *retry_instance = None;
        }
        if let Some(status) = child.try_wait()? {
            if status.success() && ready.is_file() {
                return Ok(child);
            }
            return Err(io::Error::other("The replacement exited during startup"));
        }
        if ready.is_file() && start.elapsed() >= Duration::from_secs(30) {
            return Ok(child);
        }
        if start.elapsed() >= timeout {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other("The replacement did not finish startup"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The running Windows image may remain locked until this process exits.
/// Only reap uniquely named staged images and backups retired after a successful handoff.
pub(crate) fn reap(root: &Path, exe: &Path) {
    for (name, extension) in [("retired-launcher", "previous"), ("staged-launcher", "new")] {
        let record = root.join(name);
        let Ok(value) = fs::read_to_string(&record) else {
            continue;
        };
        let Ok(token) = Uuid::parse_str(&value) else { continue };
        let image = exe.with_added_extension(format!("{token}.{extension}"));
        if let Err(error) = fs::remove_file(image)
            && error.kind() != io::ErrorKind::NotFound
        {
            continue;
        }
        let _ = fs::remove_file(record);
    }
}

pub fn restart_if_updated(instance: Option<&str>) -> io::Result<()> {
    let Some(pending) = PENDING.get() else { return Ok(()) };
    let Pending {
        exe,
        staged,
        digest,
        version,
        root,
    } = pending;
    let _cleanup = scopeguard::guard(staged, |path| {
        let _ = fs::remove_file(path);
    });
    if !bridge::quit::restart_requested() {
        // The next startup checks the current manifest and signature again before using this cache.
        let cache = root.join("launcher-update.cache");
        if fs::rename(staged, &cache).is_err() {
            let _ = fs::remove_file(&cache);
            // A portable binary and the data directory can be on different drives.
            let mut source = fs::File::open(staged)?;
            let mut target = fs::File::create_new(&cache)?;
            io::copy(&mut source, &mut target)?;
            target.sync_all()?;
        }
        let _ = fs::remove_file(root.join("launcher-update-attempt"));
        return Ok(());
    }
    let token = Uuid::new_v4();
    let backup = exe.with_added_extension(format!("{token}.previous"));
    let mut retry_instance = instance;
    let outcome = (|| {
        if !fs::symlink_metadata(staged)?.is_file() || <[u8; 32]>::from(Sha256::digest(fs::read(staged)?)) != *digest {
            return Err(io::Error::other("Staged launcher changed"));
        }
        replace(exe, staged, &backup)?;
        let mut command = Command::new(exe);
        if let Some(name) = instance {
            command.arg("--run-instance").arg(name);
        }
        if let Err(error) = supervise(&mut command, root, token, Duration::from_secs(90), &mut retry_instance) {
            let _ = fs::write(root.join("launcher-update-rejected"), version);
            let _ = fs::remove_file(root.join("launcher-update.cache"));
            log::warn!("Restoring previous Aurora Launcher: {error}");
            if let Err(restore) = fs::rename(&backup, exe) {
                return Err(io::Error::other(format!("Could not restore {}: {restore}", backup.display())));
            }
            return Err(error);
        }
        retire(root, &backup, token);
        let _ = fs::remove_file(root.join("launcher-update-attempt"));
        let _ = fs::remove_file(root.join("launcher-update.cache"));
        Ok(())
    })();
    if let Err(error) = outcome {
        log::error!("Launcher update failed: {error}");
        if backup.is_file() {
            fs::rename(&backup, exe)?;
        }
        let mut fallback = Command::new(exe);
        if let Some(name) = retry_instance {
            fallback.arg("--run-instance").arg(name);
        }
        fallback.env("AURORA_JUST_UPDATED", "1").env("AURORA_UPDATE_FAILED", "1").spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &Path, mode: &str) -> Command {
        let mut child = Command::new(path);
        child.args(["--exact", "handoff::tests::child_fixture"]).env("AURORA_TEST_HANDOFF", mode);
        child
    }

    #[test]
    fn child_fixture() {
        let Ok(mode) = std::env::var("AURORA_TEST_HANDOFF") else {
            return;
        };
        match mode.as_str() {
            "hang" => std::thread::sleep(Duration::from_secs(15)),
            "exit" => (),
            "late-crash" => {
                window_ready(&std::env::current_dir().unwrap());
                std::thread::sleep(Duration::from_secs(4));
                std::process::exit(1);
            },
            "ready" => {
                window_ready(&std::env::current_dir().unwrap());
                std::thread::sleep(Duration::from_millis(100));
            },
            "swap" => {
                let exe = std::env::current_exe().unwrap();
                let root = std::env::current_dir().unwrap();
                assert_eq!(exe.canonicalize().unwrap(), root.join("disposable.exe").canonicalize().unwrap());
                let staged = root.join("staged");
                let backup = root.join("backup");
                fs::File::create_new(&staged).unwrap();
                replace(&exe, &staged, &backup).unwrap();
                assert_eq!(exe.metadata().unwrap().len(), 0);
                fs::rename(backup, &exe).unwrap();
                assert!(exe.metadata().unwrap().len() > 0);
                fs::File::create_new(root.join("restored")).unwrap();
            },
            _ => panic!("Unknown fixture"),
        }
    }

    fn scratch() -> scopeguard::ScopeGuard<PathBuf, impl FnOnce(PathBuf)> {
        let dir = std::env::temp_dir().join(format!("aurora-handoff-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        scopeguard::guard(dir, |path| fs::remove_dir_all(path).unwrap())
    }

    #[test]
    fn cleanup_only_removes_recorded_staged_images() {
        let root = scratch();
        let exe = root.join("launcher");
        let token = Uuid::new_v4();
        let staged = exe.with_added_extension(format!("{token}.new"));
        let backup = exe.with_added_extension(format!("{token}.previous"));
        fs::write(&staged, []).unwrap();
        fs::write(&backup, []).unwrap();
        fs::write(root.join("staged-launcher"), token.to_string()).unwrap();
        fs::write(root.join("retired-launcher"), "../untrusted").unwrap();
        reap(&root, &exe);
        assert!(!staged.exists());
        assert!(backup.exists());
    }

    #[test]
    fn restores_running_image_after_swap() {
        let root = scratch();
        let copy = root.join("disposable.exe");
        fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        assert!(fixture(&copy, "swap").current_dir(&*root).status().unwrap().success());
        assert!(root.join("restored").exists());
    }

    #[test]
    fn startup_requires_a_live_process_and_window_acknowledgement() {
        let root = scratch();
        let exe = std::env::current_exe().unwrap();
        for (mode, seconds, expected) in [
            ("exit", 5, false),
            ("hang", 1, false),
            ("ready", 7, true),
            ("late-crash", 8, false),
        ] {
            let token = Uuid::new_v4();
            let mut child = fixture(&exe, mode);
            child.current_dir(&*root);
            let result = supervise(&mut child, &root, token, Duration::from_secs(seconds), &mut None);
            assert_eq!(result.is_ok(), expected, "{mode}: {result:?}");
            if let Ok(mut process) = result {
                process.wait().unwrap();
            }
            assert!(!marker(&root, token).exists());
        }
    }
}
