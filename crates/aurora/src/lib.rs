//! Aurora Launcher's own behavior on top of Pandora: discovering, verifying, bundling and updating the Aurora
//! Client and Ephemera mods.
//!
//! Releases come from the products' GitHub repositories. GitHub's published SHA-256 is the only trust anchor: a JAR
//! is verified against it before its `fabric.mod.json` is read, and only verified JARs are handed to the launcher.

pub mod args;
pub mod benchmark;
pub mod bisect;
pub mod compat;
pub mod conflicts;
pub mod crash;
pub mod discover;
pub mod download;
pub mod gameplay;
pub mod github;
pub mod jar;
pub mod news;
pub mod performance;
pub mod readiness;
pub mod restore_points;
pub mod rollback;
#[cfg(windows)]
pub mod system_activity;
pub mod update_center;
pub mod versions;
pub mod world_backups;

/// A mod that Aurora Launcher manages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Product {
    Client,
    Ephemera,
}

impl Product {
    pub const ALL: [Product; 2] = [Product::Client, Product::Ephemera];

    /// The Fabric mod id, which is also the release JAR name prefix.
    pub const fn mod_id(self) -> &'static str {
        match self {
            Product::Client => "aurora",
            Product::Ephemera => "ephemera",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Product::Client => "Aurora Client",
            Product::Ephemera => "Ephemera",
        }
    }

    pub const fn repository(self) -> &'static str {
        match self {
            Product::Client => "kalibsolomon-pixel/Aurora-Client",
            Product::Ephemera => "kalibsolomon-pixel/Ephemera",
        }
    }

    /// Ephemera has always published one JAR per Minecraft version; early Aurora Client releases had one generic JAR.
    const fn requires_minecraft_suffix(self) -> bool {
        matches!(self, Product::Ephemera)
    }

    pub fn from_mod_id(mod_id: &str) -> Option<Product> {
        Product::ALL.into_iter().find(|product| product.mod_id() == mod_id)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub(crate) fn invalid(reason: impl Into<String>) -> Error {
    Error::Invalid(reason.into())
}

/// A short, user-facing reason a request failed, so a timeout, a refused connection and a TLS failure read differently.
pub(crate) fn request_failure_cause(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        return "the connection timed out";
    }
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        let text = cause.to_string().to_ascii_lowercase();
        if ["certificate", "tls", "ssl", "handshake"].iter().any(|needle| text.contains(needle)) {
            return "a secure connection could not be established";
        }
        if cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut) {
            return "the connection timed out";
        }
        source = cause.source();
    }
    if error.is_connect() {
        "the server could not be reached"
    } else if error.is_body() || error.is_decode() {
        "the connection was interrupted"
    } else if error.is_redirect() {
        "the server redirected too many times"
    } else {
        "a network error occurred"
    }
}

fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

/// Reject links and Windows reparse points in both the target and its ancestors.
fn checked_metadata(path: &std::path::Path) -> std::io::Result<Option<std::fs::Metadata>> {
    use std::{io, path::Component};

    if path.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Parent path components are unsafe"));
    }
    let mut ancestors: Vec<_> = path.ancestors().filter(|part| !part.as_os_str().is_empty()).collect();
    while let Some(part) = ancestors.pop() {
        match std::fs::symlink_metadata(part) {
            Ok(meta) if is_link(&meta) => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Unsafe link: {}", part.display())));
            },
            Ok(meta) if ancestors.is_empty() => return Ok(Some(meta)),
            Ok(meta) if meta.is_dir() => {},
            Ok(_) => return Err(io::Error::new(io::ErrorKind::NotADirectory, part.display().to_string())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

fn checked_directory(path: &std::path::Path) -> std::io::Result<bool> {
    match checked_metadata(path)? {
        Some(meta) if meta.is_dir() => Ok(true),
        Some(_) => Err(std::io::Error::new(std::io::ErrorKind::NotADirectory, path.display().to_string())),
        None => Ok(false),
    }
}

fn safe_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    #[cfg(windows)]
    {
        let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(|suffix| {
                matches!(suffix, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            })
        {
            return false;
        }
    }
    true
}

fn mutation_id() -> String {
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{}-{time}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}
