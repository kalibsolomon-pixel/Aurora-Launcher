use std::{collections::HashMap, path::Path, sync::Arc};
use strum::EnumIter;

#[derive(Debug)]
pub struct ImportFromOtherLauncherJob {
    pub import_accounts: bool,
    pub root: Arc<Path>,
    pub paths: Vec<Arc<Path>>,
    /// Labels for paths whose folder names are opaque ids (Aurora Launcher 2.x).
    pub display_names: HashMap<Arc<Path>, Arc<str>>,
}

#[derive(Debug, Clone, Copy, enum_map::Enum, EnumIter)]
pub enum OtherLauncher {
    Prism,
    CurseForge,
    Modrinth,
    MultiMC,
    ATLauncher,
    Aurora2,
}

impl OtherLauncher {
    pub fn name(self) -> &'static str {
        match self {
            OtherLauncher::Prism => "Prism",
            OtherLauncher::CurseForge => "CurseForge",
            OtherLauncher::Modrinth => "Modrinth",
            OtherLauncher::MultiMC => "MultiMC",
            OtherLauncher::ATLauncher => "ATLauncher",
            OtherLauncher::Aurora2 => "Aurora Launcher 2.x",
        }
    }

    pub fn default_path(&self, directories: &directories::BaseDirs) -> Arc<Path> {
        let data_dir = directories.data_dir();
        let document_dir = directories.home_dir().join("Documents");
        match self {
            OtherLauncher::Prism => data_dir.join("PrismLauncher").into(),
            OtherLauncher::CurseForge => document_dir.join("curseforge").join("minecraft").into(),
            OtherLauncher::Modrinth => data_dir.join("ModrinthApp").into(),
            OtherLauncher::MultiMC => data_dir.join("multimc").into(),
            OtherLauncher::ATLauncher => data_dir.join("atlauncher").into(),
            OtherLauncher::Aurora2 => directories.data_local_dir().join("com.aurora.launcher.native-preview").into(),
        }
    }
}
