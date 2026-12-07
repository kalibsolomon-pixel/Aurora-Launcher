//! Aurora Launcher's own behavior on top of Pandora: discovering, verifying, bundling and updating the Aurora
//! Client and Ephemera mods.
//!
//! Releases come from the products' GitHub repositories. GitHub's published SHA-256 is the only trust anchor: a JAR
//! is verified against it before its `fabric.mod.json` is read, and only verified JARs are handed to the launcher.

pub mod bisect;
pub mod compat;
pub mod conflicts;
pub mod crash;
pub mod discover;
pub mod download;
pub mod github;
pub mod jar;
pub mod performance;
pub mod readiness;
pub mod rollback;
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
