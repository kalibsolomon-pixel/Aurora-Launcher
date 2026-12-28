use std::{ffi::OsStr, io::Cursor, path::{Path, PathBuf}, sync::Arc};

use base64::Engine;
use bridge::{handle::FrontendHandle, message::MessageToFrontend, modal_action::ModalAction};
use reqwest::StatusCode;
use schema::pandora_update::{UpdateInstallType, UpdateManifest, UpdatePrompt};
use sha1::{Digest, Sha1};
use rand::RngCore;

use crate::directories::LauncherDirectories;

const AURORA_REPOSITORY_URL: &str = "https://github.com/kalibsolomon-pixel/Aurora-Launcher";

/// Check the launcher first. The restarted copy handles instance updates, so a relaunch
/// can never interrupt one of our own JAR transactions.
pub async fn startup(state: Arc<crate::BackendState>, manual: bool) {
    let root = &state.directories.root_launcher_dir;
    if let Ok(exe) = executable_path() {
        crate::handoff::reap(root, &exe);
    }
    if std::env::var_os("AURORA_UPDATE_FAILED").is_some() {
        state.send.send_warning("Aurora could not start the update. The previous launcher was restored.");
    } else if std::env::var_os("AURORA_UPDATE_TOKEN").is_some() {
        state.send.send_updated("Aurora Launcher updated. See What’s new for details.");
    }
    if option_env!("PANDORA_UPDATE_PUBKEY").is_some() && std::env::var_os("AURORA_JUST_UPDATED").is_none() {
        match check_for_updates_manual(state.http_client_provider.redirecting()).await {
            Ok(Some(update)) if manual => state.send.send(MessageToFrontend::UpdateAvailable { update }),
            Ok(Some(update)) => {
                if let Err(error) = install_automatically(&state, update).await {
                    state.send.send_warning(format!("Could not update Aurora Launcher. {error}"));
                }
            },
            Ok(None) => {},
            Err(error) => log::warn!("Aurora Launcher update check failed: {error}"),
        }
    }
    if !manual {
        state.update_instances_at_startup().await;
    }
}

fn executable_path() -> Result<PathBuf, String> {
    match determine_update_install_type() {
        Some(UpdateInstallType::Executable) => std::env::current_exe().map_err(|err| err.to_string()),
        Some(UpdateInstallType::AppImage(path)) => path.canonicalize().map_err(|err| err.to_string()),
        _ => Err("This installation requires a manual launcher update.".into()),
    }
}

fn recently_attempted(path: &Path, version: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|v| v == version)
        && path.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < std::time::Duration::from_secs(24 * 3600))
}

fn rejected(root: &Path, version: &str) -> bool {
    std::fs::read_to_string(root.join("launcher-update-rejected")).is_ok_and(|v| v == version)
}

fn cached_bytes(cache: &Path, update: &UpdatePrompt) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(cache).ok()?;
    if !meta.is_file() || meta.len() != update.exe.size as u64 {
        return None;
    }
    let bytes = std::fs::read(cache).ok()?;
    (hex::encode(Sha1::digest(&bytes)) == *update.exe.sha1).then_some(bytes)
}

/// Before consuming a shortcut, revalidate a deferred download against the current official manifest.
/// A slow or unavailable server must not prevent ordinary startup.
pub async fn prepare_deferred(root: &Path) -> bool {
    let cache = root.join("launcher-update.cache");
    if !cache.is_file() || std::env::var_os("AURORA_JUST_UPDATED").is_some()
        || option_env!("PANDORA_UPDATE_PUBKEY").is_none() {
        return false;
    }
    match std::fs::read(root.join("interface.json")) {
        Ok(data) => {
            let Ok(config) = serde_json::from_slice::<serde_json::Value>(&data) else { return false };
            if config.get("manual_updates").is_some_and(|value| value.as_bool() != Some(false)) {
                return false;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let Ok(client) = reqwest::Client::builder().user_agent("Aurora Launcher").build() else { return false };
    let Ok(Ok(Some(update))) = tokio::time::timeout(
        std::time::Duration::from_secs(4), check_for_updates_manual(client)
    ).await else { return false };
    if rejected(root, &update.new_version) || recently_attempted(&root.join("launcher-update-attempt"), &update.new_version) {
        return false;
    }
    let Some(bytes) = cached_bytes(&cache, &update) else { return false };
    let dirs = LauncherDirectories::new(root.to_owned());
    validate_and_install_update(bytes, update, &dirs, true).is_ok()
}

async fn install_automatically(state: &Arc<crate::BackendState>, update: UpdatePrompt) -> Result<(), Arc<str>> {
    let root = &state.directories.root_launcher_dir;
    let attempt = root.join("launcher-update-attempt");
    let cache = root.join("launcher-update.cache");
    let exe = executable_path()?;
    if rejected(root, &update.new_version) || recently_attempted(&attempt, &update.new_version) || !state.wait_for_update_idle().await {
        return Ok(());
    }
    let probe = match stage_executable(&exe, &[]) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            let _ = std::fs::write(&attempt, update.new_version.as_bytes());
            state.send.send(MessageToFrontend::AddNotification {
                notification_type: bridge::message::BridgeNotificationType::InstallerRequired,
                message: "Aurora can't write to its installation folder. Click to download the latest installer or Debian package.".into(),
            });
            return Ok(());
        }
        Err(error) => return Err(error.to_string().into()),
    };
    std::fs::remove_file(probe).map_err(|err| err.to_string())?;
    let expected = update.clone();
    let bytes = tokio::task::spawn_blocking(move || cached_bytes(&cache, &expected))
        .await.map_err(|err| err.to_string())?;
    let bytes = match bytes {
        Some(data) => data,
        None => download_update(&state.http_client_provider, &update, &ModalAction::default(), &state.gameplay).await?,
    };
    if !state.wait_for_update_idle().await {
        let _ = std::fs::remove_file(attempt);
        return Ok(());
    }
    let Some(vote) = state.quit_coordinator.try_fork() else { return Ok(()) };
    let _vote = scopeguard::guard(vote, |vote| vote.set_can_quit(true));
    let dirs = state.directories.clone();
    tokio::task::spawn_blocking(move || validate_and_install_update(bytes, update, &dirs, true))
        .await.map_err(|err| format!("Launcher update worker failed: {err}"))??;
    state.send.send(MessageToFrontend::RestartForUpdate);
    Ok(())
}

fn official_package(version: &str, url: &str, size: usize) -> bool {
    let prefix = format!("{AURORA_REPOSITORY_URL}/releases/download/v{version}/");
    (1..=512 * 1024 * 1024).contains(&size)
        && aurora::github::is_canonical_release_version(version)
        && url.strip_prefix(&prefix).is_some_and(|file| {
            file.starts_with("Aurora")
                && file.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// Explicit user-triggered update check returning either an available `UpdatePrompt`, `None` when up to date,
/// or a human-readable error message.
pub async fn check_for_updates_manual(http_client: reqwest::Client) -> Result<Option<UpdatePrompt>, String> {
    if option_env!("PANDORA_UPDATE_PUBKEY").is_none() {
        return Err("Launcher updates require a configured release signing key.".into());
    }
    let Some(version) = option_env!("PANDORA_RELEASE_VERSION") else {
        return Err("Unable to check for updates: build release version is not configured.".into());
    };
    let Some(repository_url) = option_env!("GITHUB_REPOSITORY_URL") else {
        return Err("Unable to check for updates: release repository URL is not configured.".into());
    };

    if !repository_url.trim_end_matches('/').eq_ignore_ascii_case(AURORA_REPOSITORY_URL) {
        return Err("Launcher updates require the official Aurora Launcher repository.".into());
    }
    let current_version = schema::forge::VersionFragment::string_to_parts(version);
    let url = format!("{AURORA_REPOSITORY_URL}/releases/latest/download/update_manifest_{}.json", std::env::consts::OS);
    let mut response = http_client
        .get(url)
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .map_err(|err| format!("Could not reach update server: {err}"))?;
    if response.status() != StatusCode::OK {
        return Err(format!("Update server returned HTTP {}.", response.status().as_u16()));
    }
    let mut manifest_bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| format!("Could not read update manifest: {err}"))? {
        if manifest_bytes.len() + chunk.len() > 64 * 1024 {
            return Err("Update manifest exceeds the size limit.".into());
        }
        manifest_bytes.extend_from_slice(&chunk);
    }
    let manifest = serde_json::from_slice::<UpdateManifest>(&manifest_bytes)
        .map_err(|err| format!("Update manifest is malformed: {err}"))?;

    if !aurora::github::is_canonical_release_version(&manifest.version) {
        return Err("Update manifest has an invalid release version.".into());
    }
    let update_version = schema::forge::VersionFragment::string_to_parts(&manifest.version);
    if current_version >= update_version {
        return Ok(None);
    }

    let exes = if let Some(universal) = manifest.downloads.archs.get("universal") {
        universal
    } else if let Some(exes) = manifest.downloads.archs.get(std::env::consts::ARCH) {
        exes
    } else {
        return Err(format!("No update package published for architecture '{}'.", std::env::consts::ARCH));
    };

    let Some(install_type) = determine_update_install_type() else {
        return Err("Could not determine how Aurora Launcher is installed.".into());
    };
    let install_type_key = install_type.key();
    let Some(executable) = exes.exes.get(install_type_key) else {
        return Err(format!("No update package published for install type '{install_type_key}'."));
    };

    if !official_package(&manifest.version, &executable.download, executable.size) {
        return Err("Update package does not match the official release.".into());
    }
    Ok(Some(UpdatePrompt {
        old_version: version.into(),
        new_version: manifest.version.clone(),
        install_type,
        exe: executable.clone(),
    }))
}

fn determine_update_install_type() -> Option<UpdateInstallType> {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Some(UpdateInstallType::AppImage(appimage.into()));
    }

    let current_exe = std::env::current_exe().ok()?;

    if cfg!(target_os = "macos") && let Some(app) = determine_macos_app_path(&current_exe) {
        return Some(UpdateInstallType::App(app.to_path_buf()));
    }

    return Some(UpdateInstallType::Executable);
}

fn determine_macos_app_path(current_exe: &Path) -> Option<&Path> {
    let parent = current_exe.parent()?;

    if parent.file_name()? != OsStr::new("MacOS") {
        return None;
    }

    let parent2 = parent.parent()?;

    if parent2.file_name()? != OsStr::new("Contents") {
        return None;
    }

    let parent3 = parent2.parent()?;

    if parent3.extension()? != OsStr::new("app") {
        return None;
    }

    Some(parent3)
}

pub async fn install_update(
    http_client: crate::HttpClientProvider,
    dirs: Arc<LauncherDirectories>,
    send: FrontendHandle,
    update: UpdatePrompt,
    modal_action: ModalAction,
    gameplay: Arc<aurora::gameplay::Gameplay>,
) {
    if let Err(error) =
        install_update_inner(http_client, dirs, send.clone(), update, modal_action.clone(), gameplay).await
    {
        modal_action.set_finished_with_error(error);
    }

    modal_action.set_finished();
    send.send(MessageToFrontend::Refresh);
}

async fn install_update_inner(
    http_client: impl aurora::gameplay::DownloadClient,
    dirs: Arc<LauncherDirectories>,
    send: FrontendHandle,
    update: UpdatePrompt,
    modal_action: ModalAction,
    gameplay: Arc<aurora::gameplay::Gameplay>,
) -> Result<(), Arc<str>> {
    let download = download_update(&http_client, &update, &modal_action, &gameplay);
    let Some(bytes) = modal_action.cancellable_download(download).await else {
        return Ok(());
    };
    let bytes = bytes?;
    // Once replacement starts it must run to completion.
    if modal_action.has_requested_cancel() {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        validate_and_install_update(bytes, update, &dirs, false)
    }).await.map_err(|err| format!("Launcher update worker failed: {err}"))??;
    send.send_success("Aurora Launcher update successful. Restart to apply changes");
    Ok(())
}

async fn download_update(
    clients: &dyn aurora::gameplay::DownloadClient,
    update: &UpdatePrompt,
    modal_action: &ModalAction,
    gameplay: &aurora::gameplay::Gameplay,
) -> Result<Vec<u8>, Arc<str>> {
    let title = format!("Downloading Aurora Launcher {}", update.new_version);
    let tracker = modal_action.push_download_tracker(title.into());

    let mut expected_hash = [0u8; 20];
    let Ok(_) = hex::decode_to_slice(&*update.exe.sha1, &mut expected_hash) else {
        return Err("Unable to decode sha1 hash".into());
    };

    tracker.set_total(update.exe.size);
    let progress_cb = |n: usize| {
        tracker.add_count(n);
    };
    let bytes = aurora::download::download_bytes(
        clients,
        &update.exe.download,
        aurora::download::DownloadOptions {
            expected_size: Some(update.exe.size as u64),
            headers: &[],
            timeout: None,
            enforce_https: true,
            on_progress: Some(&progress_cb),
        },
        gameplay,
    )
    .await
    .map_err(|err| -> Arc<str> {
        match err {
            aurora::download::StreamDownloadError::HttpStatus(_) => "Download URL returned non-200 status code".into(),
            aurora::download::StreamDownloadError::SizeMismatch { .. } => "Size of downloaded file does not match".into(),
            _ => "Error while downloading update".into(),
        }
    })?;

    if bytes.len() != update.exe.size {
        return Err("Size of downloaded file does not match".into());
    }
    let actual_hash: [u8; 20] = Sha1::digest(&bytes).into();
    if actual_hash != expected_hash {
        return Err("Hash of downloaded file does not match".into());
    }

    tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Normal);
    Ok(bytes.to_vec())
}

fn validate_and_install_update(
    bytes: Vec<u8>,
    update: UpdatePrompt,
    dirs: &LauncherDirectories,
    restart: bool,
) -> Result<(), String> {
    let pubkey = option_env!("PANDORA_UPDATE_PUBKEY")
        .ok_or("Unable to update without a configured launcher signing key.")?;
    let engine = base64::engine::general_purpose::STANDARD;
    let pubkey = engine.decode(pubkey).map_err(|_| "The launcher signing key is malformed.")?;
    let sig = engine.decode(&*update.exe.sig).map_err(|_| "The update signature is malformed.")?;
    let pk = std::str::from_utf8(&pubkey).ok().and_then(|key| minisign_verify::PublicKey::decode(key).ok())
        .ok_or("The launcher signing key is malformed.")?;
    let signature = std::str::from_utf8(&sig).ok().and_then(|sig| minisign_verify::Signature::decode(sig).ok())
        .ok_or("The update signature is malformed.")?;
    pk.verify(&bytes, &signature, false)
        .map_err(|err| format!("Could not validate the launcher update signature: {err}"))?;

    if restart {
        let exe = executable_path()?;
        let token = uuid::Uuid::new_v4();
        std::fs::write(dirs.root_launcher_dir.join("staged-launcher"), token.to_string())
            .map_err(|err| err.to_string())?;
        let staged = stage_with_token(&exe, &bytes, token).map_err(|err| err.to_string())?;
        let staged = scopeguard::guard(staged, |path| { let _ = std::fs::remove_file(path); });
        crate::handoff::prepare(exe, staged.to_path_buf(), &bytes, &dirs.root_launcher_dir, update.new_version.to_string())?;
        let _ = scopeguard::ScopeGuard::into_inner(staged);
        return Ok(());
    }
    match update.install_type {
        UpdateInstallType::AppImage(appimage) => replace_exe(appimage, &bytes, dirs)?,
        UpdateInstallType::Executable => {
            let current_exe = std::env::current_exe().map_err(|_| "Could not determine the launcher path.")?;
            replace_exe(current_exe, &bytes, dirs)?;
        },
        UpdateInstallType::App(current_app_folder) => {
            let mut temp_extract = dirs.temp_dir.join(format!("app_unpack_{}", rand::thread_rng().next_u64()));
            while temp_extract.exists() {
                log::warn!("Randomly generated app_unpack folder exists... what are the chances? ({:?})", temp_extract);
                temp_extract = dirs.temp_dir.join(format!("app_unpack_{}", rand::thread_rng().next_u64()));
            }

            let mut temp_backup = dirs.temp_dir.join(format!("app_backup_{}", rand::thread_rng().next_u64()));
            while temp_backup.exists() {
                log::warn!("Randomly generated app_backup folder exists... what are the chances? ({:?})", temp_backup);
                temp_backup = dirs.temp_dir.join(format!("app_backup_{}", rand::thread_rng().next_u64()));
            }

            let result = install_app_update(current_app_folder, &bytes, &temp_extract, &temp_backup);

            _ = std::fs::remove_dir_all(temp_backup);
            _ = std::fs::remove_dir_all(temp_extract);

            if let Err(err) = result {
                return Err(err.to_string());
            }
        },
    }

    Ok(())
}

fn stage_executable(exe: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    stage_with_token(exe, data, uuid::Uuid::new_v4())
}

fn stage_with_token(exe: &Path, data: &[u8], token: uuid::Uuid) -> std::io::Result<PathBuf> {
    use std::io::Write;

    let path = exe.with_added_extension(format!("{token}.new"));
    let mut file = std::fs::File::create_new(&path)?;
    let staged = scopeguard::guard(path, |path| {
        let _ = std::fs::remove_file(path);
    });
    file.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    file.sync_all()?;
    Ok(scopeguard::ScopeGuard::into_inner(staged))
}

fn replace_exe(exe: PathBuf, data: &[u8], dirs: &LauncherDirectories) -> Result<(), String> {
    #[cfg(unix)]
    let exe = exe.canonicalize().map_err(|error| error.to_string())?;
    let staged = match stage_executable(&exe, data) {
        Ok(path) => path,
        #[cfg(unix)]
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            stage_executable(&dirs.temp_dir.join("launcher"), data).map_err(|error| error.to_string())?
        },
        Err(error) => return Err(format!("Could not write to the launcher installation folder: {error}")),
    };
    let staged = scopeguard::guard(staged, |path| {
        let _ = std::fs::remove_file(path);
    });
    #[cfg(windows)]
    {
        crate::handoff::install_manual(&exe, &staged, &dirs.root_launcher_dir)
            .map_err(|error| format!("Could not replace Aurora Launcher: {error}"))?;
    }
    #[cfg(unix)]
    if let Err(error) = std::fs::rename(&*staged, &exe) {
        if error.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(format!("Could not replace Aurora Launcher: {error}"));
        }
        // Elevation is reserved for a user-initiated update.
        let result = if cfg!(target_os = "linux") {
            std::process::Command::new("pkexec").arg("mv").arg("--").arg(&*staged).arg(&exe).status()
        } else {
            runas::Command::new("mv").arg("--").arg(&*staged).arg(&exe).gui(true).status()
        };
        if !result.is_ok_and(|status| status.success()) {
            return Err("Could not replace Aurora Launcher with elevated permissions.".into());
        }
    }
    Ok(())
}

fn install_app_update(current_app_folder: PathBuf, bytes: &[u8], temp_extract: &Path, temp_backup: &Path) -> Result<(), Arc<str>> {
    let gz_decoder = flate2::bufread::GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(gz_decoder);

    if let Err(err) = archive.unpack(&temp_extract) {
        log::error!("Unable to unpack .app.tar.gz: {}", err);
        return Err("Error while unpacking .app.tar.gz archive, see logs for more details".into());
    }

    let app_dir = match find_child_with_extension(&temp_extract, OsStr::new("app")) {
        Ok(None) => {
            return Err("Unable to find .app folder in extracted archive".into());
        },
        Err(err) => {
            log::error!("Unable to find .app folder: {}", err);
            return Err("I/O error while finding .app folder, see logs for more details".into());
        },
        Ok(Some(app_dir)) => app_dir,
    };

    // Backup current .app folder
    let needs_authorization = match std::fs::rename(&current_app_folder, &temp_backup) {
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => true,
        Err(err) => {
            log::error!("Unable to backup current .app: {}", err);
            return Err("I/O error while backing up current .app, see logs for more details".into());
        }
    };

    if needs_authorization && temp_backup.exists() {
        _ = std::fs::rename(&temp_backup, &current_app_folder);
        return Err("Rename from current .app to temp backup errored, but then succeeded".into());
    }

    if needs_authorization {
        // Move current -> backup, then app -> current in single elevated command
        // Paths are passed as positional parameters, never interpolated into the script
        let result = runas::Command::new("sh")
            .arg("-c")
            .arg(r#"mv -f -- "$1" "$2" && mv -f -- "$3" "$1""#)
            .arg("sh")
            .arg(&current_app_folder)
            .arg(temp_backup)
            .arg(&app_dir)
            .gui(true)
            .status();

        let success = match result {
            Ok(status) if status.success() => true,
            Ok(status) => {
                log::error!("Error completing elevated .app install: {}", status);
                false
            },
            Err(err) => {
                log::error!("Error completing elevated .app install: {}", err);
                false
            },
        };

        if !success {
            if temp_backup.exists() {
                _ = runas::Command::new("sh")
                    .arg("-c")
                    .arg(r#"mv -f -- "$1" "$2""#)
                    .arg("sh")
                    .arg(temp_backup)
                    .arg(&current_app_folder)
                    .gui(true)
                    .status();
            }

            return Err("Error completing elevated .app installation, see logs for more details".into());
        }
    } else {
        if let Err(err) = std::fs::rename(&app_dir, &current_app_folder) {
            _ = std::fs::rename(&temp_backup, &current_app_folder);
            log::error!("Error renaming new .app to old .app: {}", err);
            return Err("Error completing elevated .app installation, see logs for more details".into());
        }
    }

    Ok(())
}

fn find_child_with_extension(folder: &Path, extension: &OsStr) -> std::io::Result<Option<PathBuf>> {
    let read_dir = std::fs::read_dir(folder)?;

    for entry in read_dir {
        let entry = entry?;
        let path = entry.path();
        if path.extension() == Some(extension) {
            return Ok(Some(path));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora::gameplay::{Gameplay, Limits};
    use schema::pandora_update::UpdateManifestExe;
    use std::{num::NonZeroU32, time::Duration};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_failed_start_only_blocks_that_version_and_a_changed_cache_is_rejected() {
        let root = std::env::temp_dir().join(format!("aurora-rejected-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let _cleanup = scopeguard::guard(&root, |p| { let _ = std::fs::remove_dir_all(p); });
        let cache = root.join("launcher-update.cache");
        let update = fixture("unused".into(), 4);
        std::fs::write(&cache, b"data").unwrap();
        assert_eq!(cached_bytes(&cache, &update).unwrap(), b"data");
        std::fs::write(&cache, b"edit").unwrap();
        assert!(cached_bytes(&cache, &update).is_none());
        assert!(!rejected(&root, "3.4.0"));
        std::fs::write(root.join("launcher-update-rejected"), "3.4.0").unwrap();
        assert!(rejected(&root, "3.4.0"));
        assert!(!rejected(&root, "3.4.1"));
    }

    #[test]
    fn retry_delay_is_specific_to_one_version_and_expires() {
        let path = std::env::temp_dir().join(format!("aurora-attempt-{}", uuid::Uuid::new_v4()));
        let cleanup = scopeguard::guard(path.as_path(), |p| { let _ = std::fs::remove_file(p); });
        assert!(!recently_attempted(&cleanup, "3.1.2"));
        std::fs::write(&path, "3.1.2").unwrap();
        assert!(recently_attempted(&path, "3.1.2"));
        assert!(!recently_attempted(&path, "3.1.3"));
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 3600)).unwrap();
        assert!(!recently_attempted(&path, "3.1.2"));
    }

    #[test]
    fn only_accepts_bounded_packages_from_the_exact_official_release() {
        let url = format!("{AURORA_REPOSITORY_URL}/releases/download/v3.4.0/Aurora.Launcher_3.4.0_x64-portable.exe");
        assert!(official_package("3.4.0", &url, 80_000_000));
        assert!(!official_package("3.4.1", &url, 100));
        assert!(!official_package("3.4.0", &url.replace("github.com", "other.example"), 100));
        assert!(!official_package("3.4.0", &format!("{url}/../file"), 100));
        assert!(!official_package("3.4.0", &url, 0));
        assert!(!official_package("3.4.0", &url, usize::MAX));
    }

    fn fixture(url: String, size: usize) -> UpdatePrompt {
        UpdatePrompt {
            old_version: "old".into(),
            new_version: "new".into(),
            install_type: UpdateInstallType::Executable,
            exe: UpdateManifestExe {
                download: url.into(),
                size,
                sha1: hex::encode(Sha1::digest(b"data")).into(),
                sig: "".into(),
            },
        }
    }

    #[tokio::test]
    async fn cancelling_a_queued_update_never_starts_a_request() {
        let gameplay = Arc::new(Gameplay::default());
        gameplay.set_limits(Limits {
            download_kbps: NonZeroU32::new(250),
            ..Default::default()
        });
        let _other_download = gameplay.begin_download().await;
        let action = ModalAction::default();
        let notify = action.get_notify();
        let (_, _, _, send) = bridge::handle::create_pair();
        let directories = Arc::new(LauncherDirectories::new(PathBuf::new()));
        let task = tokio::spawn(install_update_inner(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            directories,
            send,
            fixture("http://127.0.0.1:0/unused".into(), 4),
            action.clone(),
            gameplay.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(2), notify.notified()).await.unwrap();
        action.request_cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap();
    }

    #[tokio::test]
    async fn update_download_checks_size_before_accepting_matching_hash() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/data", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 512];
                socket.read(&mut request).await.unwrap();
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata")
                    .await
                    .unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for size in [3, 4, 5] {
            let update = fixture(url.clone(), size);
            let action = ModalAction::default();
            let result = download_update(&client, &update, &action, &Gameplay::default()).await;
            assert_eq!(result.is_ok(), size == 4);
        }
        server.await.unwrap();
    }
}
