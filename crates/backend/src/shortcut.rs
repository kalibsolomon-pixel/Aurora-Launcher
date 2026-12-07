use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) {
    log::info!("Creating linux shortcut at {:?}", path);

    if !has_extension(&path, "desktop") {
        path.add_extension("desktop");
    }

    let Some(bin) = bin.to_str() else {
        return;
    };
    let exec = shell_words::join(std::iter::once(bin).chain(args.iter().map(|s| *s)));

    _ = std::fs::write(&path, format!(r#"[Desktop Entry]
Type=Application
Version=1.0
Name={name}
Exec=sh -c "{exec}"
Categories=Games;Minecraft;Launcher;
"#).as_bytes());

    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
}

#[cfg(target_os = "windows")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) {
    log::info!("Creating windows shortcut at {:?}", path);

    if !has_extension(&path, "lnk") {
        path.add_extension("lnk");
    }
    let Ok(mut sl) = mslnk::ShellLink::new(bin) else {
        return;
    };
    let args_str = crate::join_windows_shell(args);
    sl.set_arguments(Some(args_str));
    sl.set_name(Some(name.into()));
    _ = sl.create_lnk(path);

}

#[cfg(target_os = "macos")]
pub fn create_shortcut(mut path: PathBuf, name: &str, bin: &Path, args: &[&str]) {
    log::info!("Creating macos shortcut at {:?}", path);

    if !has_extension(&path, "app") {
        path.add_extension("app");
    }

    path.push("Contents");

    _ = std::fs::create_dir_all(&path);

    let info_plist = path.join("Info.plist");
    _ = std::fs::write(&info_plist, format!(r#"<?xml version="1.0" encoding="UTF-8"?>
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
    <key>CFBundleSignature</key>
    <string>????</string>
    <key>CFBundleSupportedPlatforms</key>
    <array>
        <string>MacOSX</string>
    </array>
    <key>CFBundleVersion</key>
    <string>0</string>
</dict>
</plist>"#).as_bytes());

    let macos = path.join("MacOS");
    _ = std::fs::create_dir_all(&macos);

    let Some(bin) = bin.to_str() else {
        return;
    };
    let exec = shell_words::join(std::iter::once(bin).chain(args.iter().map(|s| *s)));

    let script_path = path.join("run.sh");
    _ = std::fs::write(&script_path, format!(r#"#!/bin/sh
{}"#, exec).as_bytes());

    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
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
    std::fs::create_dir_all(&target_dir)
        .map_err(|err| format!("Could not prepare shortcut directory '{}': {err}", target_dir.display()))?;

    #[cfg(target_os = "windows")]
    let file_path = target_dir.join("Aurora Launcher.lnk");
    #[cfg(target_os = "linux")]
    let file_path = target_dir.join("aurora-launcher.desktop");
    #[cfg(target_os = "macos")]
    let file_path = target_dir.join("Aurora Launcher.app");

    create_shortcut(file_path.clone(), "Aurora Launcher", &exe, &[]);
    if !file_path.exists() {
        return Err(format!("Could not create shortcut at '{}'.", file_path.display()));
    }
    Ok(file_path.to_string_lossy().into_owned())
}

fn resolve_shortcut_dir(location: bridge::message::LauncherShortcutLocation) -> Result<PathBuf, String> {
    use bridge::message::LauncherShortcutLocation;

    match location {
        LauncherShortcutLocation::Desktop => {
            #[cfg(target_os = "windows")]
            {
                let profile = std::env::var_os("USERPROFILE")
                    .ok_or_else(|| "Could not locate your Desktop folder.".to_owned())?;
                Ok(PathBuf::from(profile).join("Desktop"))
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
                let appdata = std::env::var_os("APPDATA")
                    .ok_or_else(|| "Could not locate your Start Menu Programs folder.".to_owned())?;
                Ok(PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"))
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
