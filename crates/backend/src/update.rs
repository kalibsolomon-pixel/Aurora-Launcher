use std::{ffi::{OsStr, OsString}, io::Cursor, path::{Path, PathBuf}, sync::Arc};

use base64::Engine;
use bridge::{handle::FrontendHandle, message::MessageToFrontend, modal_action::ModalAction};
use reqwest::StatusCode;
use schema::pandora_update::{UpdateInstallType, UpdateManifest, UpdatePrompt};
use sha1::{Digest, Sha1};
use rand::RngCore;

use crate::directories::LauncherDirectories;

const AURORA_REPOSITORY_URL: &str = "https://github.com/kalibsolomon-pixel/Aurora-Launcher";

pub async fn check_for_updates(http_client: reqwest::Client, send: FrontendHandle) {
    if option_env!("PANDORA_UPDATE_PUBKEY").is_none() {
        return;
    }
    match check_for_updates_manual(http_client).await {
        Ok(Some(update)) => send.send(MessageToFrontend::UpdateAvailable { update }),
        Ok(None) => {},
        Err(err) => {
            log::warn!("Aurora Launcher update check failed: {err}");
            #[cfg(not(debug_assertions))]
            send.send_warning(err);
        },
    }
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
    let response = http_client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("Could not reach update server: {err}"))?;
    if response.status() != StatusCode::OK {
        return Err(format!("Update server returned HTTP {}.", response.status().as_u16()));
    }
    let manifest_bytes = response
        .bytes()
        .await
        .map_err(|err| format!("Could not read update manifest: {err}"))?;
    let manifest = serde_json::from_slice::<UpdateManifest>(&manifest_bytes)
        .map_err(|err| format!("Update manifest is malformed: {err}"))?;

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

    Ok(Some(UpdatePrompt {
        old_version: version.into(),
        new_version: manifest.version.clone(),
        install_type,
        exe: executable.clone(),
    }))
}

fn determine_update_install_type() -> Option<UpdateInstallType> {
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
        validate_and_install_update(bytes, update, &dirs)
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

    let (transfer, http_client) = gameplay.begin_request(clients).await;
    let Ok(response) = http_client.get(&*update.exe.download).send().await else {
        return Err("Error making download request".into());
    };

    if response.status() != StatusCode::OK {
        return Err("Download URL returned non-200 status code".into());
    }

    tracker.set_total(update.exe.size);

    use futures::StreamExt;
    let mut stream = response.bytes_stream();

    let mut bytes = Vec::with_capacity(update.exe.size.min(256 * 1024 * 1024));
    let mut hasher = Sha1::new();

    while let Some(item) = stream.next().await {
        let Ok(item) = item else {
            return Err("Error while downloading update".into());
        };

        if item.len() > update.exe.size.saturating_sub(bytes.len()) {
            return Err("Launcher update is larger than expected".into());
        }
        gameplay.pace(item.len()).await;
        hasher.update(&*item);
        bytes.extend_from_slice(&*item);
        tracker.add_count(item.len());
    }

    drop(transfer);
    if bytes.len() != update.exe.size {
        return Err("Size of downloaded file does not match".into());
    }
    let actual_hash: [u8; 20] = hasher.finalize().into();
    if actual_hash != expected_hash {
        return Err("Hash of downloaded file does not match".into());
    }

    tracker.set_finished(bridge::modal_action::ProgressTrackerFinishType::Normal);
    Ok(bytes)
}

fn validate_and_install_update(
    bytes: Vec<u8>,
    update: UpdatePrompt,
    dirs: &LauncherDirectories,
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

    match update.install_type {
        UpdateInstallType::AppImage(appimage) => {
            let Some(filename) = appimage.file_name() else {
                return Err("Appimage path has no filename".into());
            };

            // This is temporary to address pre-3.3.0 including the version inside the filename
            // This should be removed at some point in the near future
            let new_filename = replace_os_str(filename, &format!("-{}", &update.old_version), "");
            let new_appimage = appimage.with_file_name(new_filename);

            replace_exe(appimage, new_appimage, &bytes, dirs)?;
        },
        UpdateInstallType::Executable => {
            let Ok(current_exe) = std::env::current_exe() else {
                return Err("Unable to determine current exe path".into());
            };

            let Some(filename) = current_exe.file_name() else {
                return Err("Current exe path has no filename".into());
            };

            // This is temporary to address pre-3.3.0 including the version inside the filename
            // This should be removed at some point in the near future
            let new_filename = replace_os_str(filename, &format!("-{}", &update.old_version), "");
            let new_exe = current_exe.with_file_name(new_filename);

            replace_exe(current_exe, new_exe, &bytes, dirs)?;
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

fn add_new_extension(path: &Path) -> PathBuf {
    let mut new_exe_data = path.with_added_extension(format!("{}.new", rand::thread_rng().next_u64()));
    while new_exe_data.exists() {
        log::warn!("Randomly generated new_exe_data file exists... what are the chances? ({:?})", new_exe_data);
        new_exe_data = path.with_added_extension(format!("{}.new", rand::thread_rng().next_u64()));
    }
    return new_exe_data;
}

fn write_new_exe_temp(new_exe: &Path, data: &[u8], dirs: &LauncherDirectories) -> Result<PathBuf, String> {
    let new_exe_data = add_new_extension(new_exe);

    let Err(err) = std::fs::write(&new_exe_data, data) else {
        return Ok(new_exe_data);
    };

    if err.kind() != std::io::ErrorKind::PermissionDenied {
        log::error!("Error while writing new executable: {}", err);
        return Err("Error while writing new executable, see logs for more details".into());
    }

    let new_exe_data = add_new_extension(&dirs.temp_dir.join("new_exe_data"));

    if let Err(err) = std::fs::write(&new_exe_data, data) {
        log::error!("Error while writing new executable: {}", err);
        return Err("Error while writing new executable, see logs for more details".into());
    }

    Ok(new_exe_data)
}

fn replace_exe(old_exe: PathBuf, new_exe: PathBuf, data: &[u8], dirs: &LauncherDirectories) -> Result<(), String> {
    let new_exe_temp = write_new_exe_temp(&new_exe, data, dirs)?;

    #[cfg(unix)]
    {
        let result = move_new_exe_into(old_exe, new_exe, &new_exe_temp);
        _ = std::fs::remove_file(new_exe_temp);
        return result;
    }
    #[cfg(windows)]
    {
        let result = launch_update_helper(old_exe, new_exe, &new_exe_temp);
        if result.is_err() {
            _ = std::fs::remove_file(new_exe_temp);
        }
        return result;
    }
}

fn try_canonicalize(path: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;

    if cfg!(windows) {
        let path_bytes = path.as_os_str().as_encoded_bytes();
        let canonical_bytes = canonical.as_os_str().as_encoded_bytes();
        if canonical_bytes.len() == path_bytes.len()+4
            && &canonical_bytes[..4] == b"\\\\?\\"
            && &canonical_bytes[4..] == path_bytes
        {
            None
        } else {
            Some(canonical)
        }
    } else {
        Some(canonical)
    }
}

// Windows doesn't like replacing currently running executables, so we spawn a powershell script that waits for the
// program to exit. Paths are passed through environment variables, never interpolated into the script.
//
// The launcher may already have exited by the time powershell starts, which makes Wait-Process fail, so its result
// is ignored. The move is retried for a while because the executable can stay locked briefly after exit.
#[cfg(windows)]
fn launch_update_helper(old_exe_path: PathBuf, new_exe_path: PathBuf, new_exe_data: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut script = format!(
        "Wait-Process -Id {} -ErrorAction SilentlyContinue; \
         $moved = $false; \
         for ($i = 0; $i -lt 60; $i++) {{ \
             try {{ Move-Item -LiteralPath $env:AURORA_UPDATE_SOURCE -Destination $env:AURORA_UPDATE_DEST -Force -ErrorAction Stop; $moved = $true; break }} \
             catch {{ Start-Sleep -Milliseconds 500 }} \
         }}",
        std::process::id()
    );
    if old_exe_path != new_exe_path {
        script.push_str("; if ($moved) { Remove-Item -LiteralPath $env:AURORA_UPDATE_OLD -Force }");
    }

    log::info!(
        "Running update helper with powershell.exe: {} (source {:?}, destination {:?}, old {:?})",
        script, new_exe_data, new_exe_path, old_exe_path
    );

    let mut command = std::process::Command::new("powershell.exe");
    command
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(script)
        .creation_flags(CREATE_NO_WINDOW)
        .env("AURORA_UPDATE_SOURCE", new_exe_data)
        .env("AURORA_UPDATE_DEST", &new_exe_path);
    if old_exe_path != new_exe_path {
        command.env("AURORA_UPDATE_OLD", &old_exe_path);
    }

    match command.spawn() {
        Ok(_) => Ok(()),
        Err(err) => {
            log::error!("Unable to start the update helper: {}", err);
            Err("Unable to start the update helper, see logs for more details".into())
        },
    }
}

#[cfg(unix)]
fn move_new_exe_into(old_exe_path: PathBuf, new_exe_path: PathBuf, new_exe_data: &Path) -> Result<(), String> {
    let old_exe_path = try_canonicalize(&old_exe_path).unwrap_or(old_exe_path);
    let new_exe_path = try_canonicalize(&new_exe_path).unwrap_or(new_exe_path);

    if let Err(err) = std::fs::rename(&new_exe_data, &new_exe_path) {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            log::info!("Permission denied while trying to update executable, need to elevate");

            // Paths are passed as positional parameters, never interpolated into the script
            let mut script = String::from(r#"mv -f -- "$1" "$2" && chmod +x -- "$2""#);
            let mut args: Vec<&OsStr> = vec![new_exe_data.as_os_str(), new_exe_path.as_os_str()];
            if old_exe_path != new_exe_path {
                script.push_str(r#" && rm -f -- "$3""#);
                args.push(old_exe_path.as_os_str());
            }

            // todo: replace runas with workspace command crate
            let result = if cfg!(target_os = "linux") {
                log::info!("Running with pkexec: {} {:?}", script, args);
                std::process::Command::new("pkexec").arg("sh").arg("-c").arg(&script).arg("sh").args(&args).status()
            } else {
                log::info!("Running with runas: {} {:?}", script, args);
                runas::Command::new("sh").arg("-c").arg(&script).arg("sh").args(&args).gui(true).status()
            };

            match result {
                Ok(status) if status.success() => {
                    return Ok(())
                },
                Ok(status) => {
                    log::error!("Error completing elevated executable install: {}", status);
                    return Err("Error completing elevated executable installation, see logs for more details".into());
                },
                Err(err) => {
                    log::error!("Error completing elevated executable install: {}", err);
                    return Err("Error completing elevated executable installation, see logs for more details".into());
                },
            }
        }

        return Err(format!("Error while updating executable file: {:?}", err).into());
    }

    if old_exe_path != new_exe_path {
        _ = std::fs::remove_file(&old_exe_path);
    }

    use std::os::unix::fs::PermissionsExt;
    _ = std::fs::set_permissions(&new_exe_path, std::fs::Permissions::from_mode(0o755));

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

fn replace_os_str(input: &OsStr, from: &str, to: &str) -> OsString {
    let encoded = input.as_encoded_bytes();

    let from_bytes = from.as_bytes();
    let to_bytes = to.as_bytes();

    let mut new_encoded = Vec::new();
    let mut index = 0;
    while index < encoded.len() {
        if encoded[index..].starts_with(from_bytes) {
            new_encoded.extend_from_slice(to_bytes);
            index += from_bytes.len();
        } else {
            new_encoded.push(encoded[index]);
            index += 1;
        }
    }

    // SAFETY: We construct new_encoded from a mixture of encoded and valid utf-8
    unsafe { OsString::from_encoded_bytes_unchecked(new_encoded) }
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
