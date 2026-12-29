use std::{collections::HashMap, path::Path, sync::Arc};
use strum::EnumIter;

#[derive(Debug)]
pub struct ImportFromOtherLauncherJob {
    pub import_accounts: bool,
    pub root: Arc<Path>,
    pub paths: Vec<Arc<Path>>,
    /// Instance names when the source folder name alone isn't suitable for display.
    pub display_names: HashMap<Arc<Path>, Arc<str>>,
}

#[derive(Debug, Clone, Copy, enum_map::Enum, EnumIter)]
pub enum OtherLauncher {
    Prism,
    CurseForge,
    Modrinth,
    MultiMC,
    ATLauncher,
    Lunar,
    Dawn,
    OneClient,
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
            OtherLauncher::Lunar => "Lunar Client",
            OtherLauncher::Dawn => "Dawn Client",
            OtherLauncher::OneClient => "OneClient",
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
            OtherLauncher::Lunar => directories.home_dir().join(".lunarclient").into(),
            OtherLauncher::Dawn => {
                let dawn = data_dir.join(".dawn");
                let feather = data_dir.join(".feather");
                let candidates = [
                    dawn.clone(),
                    #[cfg(target_os = "linux")]
                    directories.home_dir().join(".dawn"),
                    #[cfg(target_os = "linux")]
                    directories.home_dir().join(".var/app/gg.dawn.Launcher/data/dawn/.dawn"),
                    feather,
                ];
                candidates.into_iter().find(|path| path.is_dir()).unwrap_or(dawn).into()
            },
            OtherLauncher::OneClient => data_dir.join("Polyfrost").join("OneClient").into(),
            OtherLauncher::Aurora2 => directories.data_local_dir().join("com.aurora.launcher.native-preview").into(),
        }
    }
}
