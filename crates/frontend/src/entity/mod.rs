use std::{path::Path, sync::Arc};

use bridge::{handle::BackendHandle, message::{MessageToBackend, SkinLibrary}, serial::AtomicOptionSerial};
use gpui::{App, Entity, Global};
use parking_lot::RwLock;

use crate::entity::{
    account::AccountEntries, instance::InstanceEntries, metadata::FrontendMetadata
};

pub mod account;
pub mod instance;
pub mod metadata;

#[derive(Clone)]
pub struct DataEntities {
    pub instances: Entity<InstanceEntries>,
    pub metadata: Entity<FrontendMetadata>,
    pub accounts: Entity<AccountEntries>,
    pub backend_handle: BackendHandle,
    pub theme_folder: Arc<Path>,
    /// The launcher's data folder (for example, where bug reports are saved).
    pub launcher_dir: Arc<Path>,
    pub panic_messages: Arc<PanicMessages>,
}

pub struct PanicMessages {
    pub panic_message: Arc<RwLock<Option<String>>>,
    pub deadlock_message: Arc<RwLock<Option<String>>>,
}

struct SkinLibraryWrapper {
    skin_library: Option<SkinLibrary>,
    serial: AtomicOptionSerial,
}

impl Global for SkinLibraryWrapper {}

#[derive(Default, PartialEq, Eq)]
pub(crate) struct JavaLaunchDefaults {
    pub manual_workers: bool,
    pub manual_heap: bool,
    pub manual_gc: bool,
    pub reduced_count: Option<usize>,
}

impl Global for JavaLaunchDefaults {}

impl JavaLaunchDefaults {
    pub fn worker_count(&self, instance_override: bool) -> Result<usize, &'static str> {
        if self.manual_workers || instance_override {
            Err(t::aurora::reduce_java_workers_custom())
        } else {
            self.reduced_count.ok_or_else(t::aurora::reduce_java_workers_unavailable)
        }
    }
}

#[derive(Default)]
pub(crate) struct GameplayActivity {
    pub session: Option<bridge::message::DownloadSession>,
    pub quiet_launcher: bool,
    pub defer_network: bool,
}

pub(crate) fn download_rate_label(kbps: std::num::NonZeroU32) -> String {
    if kbps.get().is_multiple_of(1_000) {
        format!("{} Mbps", kbps.get() / 1_000)
    } else {
        format!("{kbps} kbps")
    }
}

impl Global for GameplayActivity {}

pub(crate) fn traffic_rate_label(mbps: f64) -> String {
    if mbps > 0.0 && mbps < 0.01 {
        "<0.01 Mbps".to_string()
    } else {
        format!("{mbps:.2} Mbps")
    }
}

impl DataEntities {
    pub fn use_skin_library<'a>(&self, cx: &'a mut App) -> Option<&'a SkinLibrary> {
        let wrapper = cx.global::<SkinLibraryWrapper>();

        let load = if let Some(skin_library) = &wrapper.skin_library {
            skin_library.state.set_observed();
            skin_library.state.should_load()
        } else {
            true
        };
        if load {
            self.backend_handle.send_with_serial(MessageToBackend::RequestSkinLibrary, &wrapper.serial);
        }

        wrapper.skin_library.as_ref()
    }

    pub fn set_skin_library(&self, skin_library: SkinLibrary, cx: &mut App) {
        let wrapper = cx.global_mut::<SkinLibraryWrapper>();
        wrapper.skin_library = Some(skin_library);
        cx.refresh_windows();
    }

    pub fn init_globals(cx: &mut App) {
        cx.set_global(SkinLibraryWrapper {
            skin_library: None,
            serial: AtomicOptionSerial::default(),
        });
    }
}
