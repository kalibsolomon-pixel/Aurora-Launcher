//! Exercise both real release streams in a throwaway launcher directory without starting GPUI.
use std::{fs, io::Write, time::Duration};

use aurora::{
    Product,
    download::JarCache,
    github::{Source, fetch_releases},
};
use bridge::{
    handle::create_pair,
    message::{MessageToBackend, MessageToFrontend},
    quit::QuitCoordinator,
};

struct Logger;
impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, event: &log::Record<'_>) {
        if event.level() <= log::Level::Warn {
            eprintln!("{}", event.args());
        }
    }
    fn flush(&self) {}
}

#[test]
#[ignore = "downloads public GitHub releases and Minecraft metadata"]
fn updates_both_managed_products_and_keeps_rollback_copies() {
    assert!(option_env!("PANDORA_UPDATE_PUBKEY").is_none(), "requires an unsigned development build");
    log::set_logger(&Logger).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    let root = std::env::temp_dir().join(format!("aurora-startup-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let _cleanup = scopeguard::guard(&root, |path| {
        let _ = fs::remove_dir_all(path);
    });
    let instance = root.join("instances/test");
    let mods = instance.join(".minecraft/mods");
    fs::create_dir_all(&mods).unwrap();
    fs::write(
        instance.join("info_v1.json"),
        r#"{"minecraft_version":"26.3","loader":"fabric","preferred_loader_version":"0.11.0"}"#,
    )
    .unwrap();
    let mut api = zip::ZipWriter::new(fs::File::create_new(mods.join("api.jar")).unwrap());
    api.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    api.write_all(br#"{"schemaVersion":1,"id":"fabric-api","version":"0.200.0","name":"Fabric API"}"#)
        .unwrap();
    drop(api.finish().unwrap());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let handle = runtime.handle().clone();
    let old_paths = runtime.block_on(async {
        let client = reqwest::Client::builder().user_agent("AuroraLauncher/test").build().unwrap();
        let cache = JarCache::new(root.join("aurora/jars"));
        let mut old_paths = Vec::new();
        for product in Product::ALL {
            let releases = fetch_releases(&client, &Source::official(product)).await.unwrap();
            let previous = releases.iter().filter(|r| r.asset_for("26.3").is_some()).nth(1).unwrap();
            let jar = cache.acquire(&client, previous.asset_for("26.3").unwrap()).await.unwrap();
            let path = mods.join(format!("{}-{}.jar", product.mod_id(), previous.version));
            fs::copy(jar.path, &path).unwrap();
            old_paths.push(path);
        }
        old_paths
    });
    let second = root.join("instances/disabled");
    let second_mods = second.join(".minecraft/mods");
    fs::create_dir_all(&second_mods).unwrap();
    fs::write(second.join("info_v1.json"), r#"{"minecraft_version":"26.3","loader":"fabric"}"#).unwrap();
    let disabled = second_mods.join(old_paths[0].file_name().unwrap()).with_added_extension("disabled");
    fs::copy(&old_paths[0], &disabled).unwrap();
    fs::copy(mods.join("api.jar"), second_mods.join("api.jar")).unwrap();
    let (recv, backend, mut frontend, send) = create_pair();
    backend::start(runtime, root.clone(), send, backend.clone(), recv, QuitCoordinator::new(Box::new(|| {})));
    backend.send(MessageToBackend::ConfigureUpdates {
        manual: false,
        startup: true,
    });
    handle.block_on(async {
        let (channel, rx) = tokio::sync::oneshot::channel();
        backend.send(MessageToBackend::ReleaseNotes { channel, refresh: false });
        let notes = rx.await.unwrap();
        assert_eq!(notes.len(),3);
        for product in notes {
            let releases = product.releases.unwrap();
            assert!(!releases[0].bullets.is_empty());
            eprintln!("{} {} ({} bullets)",product.name,releases[0].version,releases[0].bullets.len());
        }
        tokio::time::timeout(Duration::from_secs(90),async {
            loop {
                if old_paths.iter().all(|p| !p.exists()) && !disabled.exists()
                    && aurora::rollback::load(&instance).unwrap_or_default().len() == 2
                    && aurora::rollback::load(&second).unwrap_or_default().len() == 1 {
                    break;
                }
                tokio::select! {
                    msg = frontend.recv() => if let Some(MessageToFrontend::AddNotification { message, .. }) = msg { eprintln!("{message}"); },
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            backend.send(MessageToBackend::Quit);
            while let Some(msg) = frontend.recv().await {
                if matches!(msg, MessageToFrontend::Quit) { break; }
            }
        }).await.unwrap();
    });
    for entry in aurora::rollback::load(&instance).unwrap() {
        eprintln!("{} -> {}", entry.previous_file_name, entry.updated_file_name);
        assert!(mods.join(entry.updated_file_name).is_file());
    }
    let backup = aurora::rollback::load(&second).unwrap().pop().unwrap();
    assert!(backup.updated_file_name.ends_with(".jar.disabled"));
    assert!(second_mods.join(backup.updated_file_name).is_file());
    assert!(
        !fs::read_dir(second_mods)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("ephemera-"))
    );
    assert!(mods.join("api.jar").is_file());
    assert!(!fs::read_to_string(instance.join("info_v1.json")).unwrap().contains("0.11.0"));
}
