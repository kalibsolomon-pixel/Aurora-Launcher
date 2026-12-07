use std::{fs, io, path::{Path, PathBuf}};

#[cfg(target_os = "linux")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if !has_extension(&path, "desktop") {
        path.add_extension("desktop");
    }
    let bin = bin.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let exec = std::iter::once(bin).chain(args.iter().copied())
        .map(desktop_exec_arg).collect::<io::Result<Vec<_>>>()?.join(" ");
    let name = name.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r");
    let data = format!("[Desktop Entry]\nType=Application\nVersion=1.0\nName={name}\nExec={exec}\nCategories=Games;Minecraft;Launcher;\n");
    write_shortcut_file(&path, |staging| {
        fs::write(staging, data)?;
        fs::set_permissions(staging, fs::Permissions::from_mode(0o755))
    })
}

#[cfg(target_os = "linux")]
fn desktop_exec_arg(arg: &str) -> io::Result<String> {
    if arg.chars().any(char::is_control) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut quoted = String::from("\"");
    for character in arg.chars() {
        match character {
            '\\' => quoted.push_str("\\\\\\\\"),
            '"' | '$' | '`' => {
                quoted.push_str("\\\\");
                quoted.push(character);
            },
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

#[cfg(target_os = "windows")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) -> io::Result<()> {
    if !has_extension(&path, "lnk") {
        path.add_extension("lnk");
    }
    let mut link = mslnk::ShellLink::new(bin).map_err(|err| io::Error::other(err.to_string()))?;
    link.set_arguments(Some(crate::join_windows_shell(args)));
    link.set_name(Some(name.into()));
    write_shortcut_file(&path, |staging| {
        link.create_lnk(staging).map_err(|err| io::Error::other(err.to_string()))
    })
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn write_shortcut_file(path: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let temporary = path.with_file_name(format!(".aurora-shortcut-{}.tmp", uuid::Uuid::new_v4()));
    fs::File::create_new(&temporary)?;
    let temporary = scopeguard::guard(temporary, |path| { let _ = fs::remove_file(path); });
    write(&temporary)?;
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (!metadata.is_file() || crate::storage::is_reparse_or_symlink(&metadata))
    {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "The shortcut path is occupied."));
    }
    fs::rename(&*temporary, path)
}

#[cfg(target_os = "macos")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if !has_extension(&path, "app") {
        path.add_extension("app");
    }
    let bin = bin.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let exec = shell_words::join(std::iter::once(bin).chain(args.iter().copied()));
    let name = name.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let contents = path.join("Contents");
    let macos = contents.join("MacOS");
    // Claim the bundle root without following or replacing a pre-existing bundle.
    fs::create_dir(&path)?;
    let result = (|| {
        fs::create_dir(&contents)?;
        fs::create_dir(&macos)?;
        fs::write(contents.join("Info.plist"), format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>run.sh</string>
    <key>CFBundleIdentifier</key>
    <string>com.aurora.AuroraLauncher.Shortcut</string>
    <key>CFBundleName</key>
    <string>{name}</string>
    <key>CFBundleDisplayName</key>
    <string>{name}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
</dict>
</plist>"#))?;
        let script = macos.join("run.sh");
        fs::write(&script, format!("#!/bin/sh\nexec {exec}\n"))?;
        fs::set_permissions(script, fs::Permissions::from_mode(0o755))
    })();
    if result.is_err() {
        let _ = fs::remove_file(macos.join("run.sh"));
        let _ = fs::remove_file(contents.join("Info.plist"));
        let _ = fs::remove_dir(macos);
        let _ = fs::remove_dir(contents);
        let _ = fs::remove_dir(path);
    }
    result
}

fn has_extension(path: &Path, extension: &str) -> bool {
    let Some(path_extension) = path.extension() else {
        return false;
    };

    path_extension.as_encoded_bytes() == extension.as_bytes()
}

/// Creates a Desktop or Start Menu shortcut pointing to the running Aurora Launcher executable.
pub fn create_launcher_shortcut(location: bridge::message::LauncherShortcutLocation) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|err| format!("Could not locate the Aurora Launcher executable: {err}"))?;
    let target_dir = resolve_shortcut_dir(location)?;
    if !target_dir.is_absolute() {
        return Err("The shortcut directory is not an absolute path.".into());
    }
    fs::create_dir_all(&target_dir)
        .map_err(|err| format!("Could not prepare shortcut directory '{}': {err}", target_dir.display()))?;

    #[cfg(target_os = "windows")]
    let file_path = target_dir.join("Aurora Launcher.lnk");
    #[cfg(target_os = "linux")]
    let file_path = target_dir.join("aurora-launcher.desktop");
    #[cfg(target_os = "macos")]
    let file_path = target_dir.join("Aurora Launcher.app");

    create_shortcut(file_path.clone(), "Aurora Launcher", &exe, &[])
        .map_err(|err| format!("Could not create shortcut at '{}': {err}", file_path.display()))?;
    Ok(file_path.to_string_lossy().into_owned())
}

fn resolve_shortcut_dir(location: bridge::message::LauncherShortcutLocation) -> Result<PathBuf, String> {
    use bridge::message::LauncherShortcutLocation;

    match location {
        LauncherShortcutLocation::Desktop => {
            #[cfg(target_os = "windows")]
            {
                known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let home = std::env::var_os("HOME")
                    .ok_or_else(|| "Could not locate your Desktop folder.".to_owned())?;
                Ok(PathBuf::from(home).join("Desktop"))
            }
        },
        LauncherShortcutLocation::StartMenu => {
            #[cfg(target_os = "windows")]
            {
                known_folder(&windows::Win32::UI::Shell::FOLDERID_Programs)
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
                    Ok(PathBuf::from(xdg).join("applications"))
                } else {
                    let home = std::env::var_os("HOME")
                        .ok_or_else(|| "Could not locate your applications menu folder.".to_owned())?;
                    Ok(PathBuf::from(home).join(".local").join("share").join("applications"))
                }
            }
            #[cfg(target_os = "macos")]
            {
                let home = std::env::var_os("HOME")
                    .ok_or_else(|| "Could not locate your Applications folder.".to_owned())?;
                Ok(PathBuf::from(home).join("Applications"))
            }
        },
    }
}


#[cfg(target_os = "windows")]
fn known_folder(id: &windows::core::GUID) -> Result<PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::{System::Com::CoTaskMemFree, UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath}};

    // The shell owns the returned null-terminated buffer until CoTaskMemFree.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
            .map_err(|err| format!("Could not locate the Windows shortcut folder: {err}"))?;
        let result = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(result)
    }
}
