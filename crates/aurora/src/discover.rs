//! Finds the newest published release of a product that verifies and fits an instance.

use std::cmp::Ordering;

use crate::{
    Error, Product,
    compat::{self, Environment, Incompatibility},
    download::{JarCache, VerifiedJar},
    github::{self, Release, ReleaseAsset, Source},
    invalid,
    jar::{self, ModInfo},
    versions,
};

/// A verified release JAR that fits the requested environment.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub product: Product,
    pub version: String,
    pub notes: String,
    pub asset: ReleaseAsset,
    pub jar: VerifiedJar,
    pub info: ModInfo,
}

#[derive(Debug)]
pub enum Discovery {
    Found(Box<Candidate>),
    /// No release newer than the installed version exists.
    UpToDate,
    /// Newer releases exist, but none fits the environment; the reason belongs to the newest one examined.
    Incompatible {
        version: String,
        reason: Incompatibility,
    },
    /// No published release targets this Minecraft version.
    NoRelease,
}

/// Downloads candidates newest first, verifying each against GitHub's SHA-256 before reading its metadata.
///
/// `newer_than` restricts the search to updates of an installed version. Only the JAR cache is written.
pub async fn latest_compatible(
    client: &reqwest::Client,
    download_client: &dyn crate::gameplay::DownloadClient,
    cache: &JarCache,
    product: Product,
    environment: &Environment<'_>,
    newer_than: Option<&str>,
) -> Result<Discovery, Error> {
    let releases = github::fetch_releases(client, &Source::official(product)).await?;
    select(download_client, cache, &releases, environment, newer_than).await
}

pub(crate) async fn select(
    download_client: &dyn crate::gameplay::DownloadClient,
    cache: &JarCache,
    releases: &[Release],
    environment: &Environment<'_>,
    newer_than: Option<&str>,
) -> Result<Discovery, Error> {
    let mut first_incompatible = None;
    for release in releases {
        if let Some(installed) = newer_than
            && versions::compare(&release.version, installed).is_none_or(|order| order != Ordering::Greater)
        {
            break;
        }
        let Some(asset) = release.asset_for(environment.minecraft) else {
            continue;
        };
        let jar = cache.acquire(download_client, asset).await?;
        let jar_path = jar.path.clone();
        let info = tokio::task::spawn_blocking(move || jar::inspect(&jar_path))
            .await
            .map_err(|_| invalid("Inspecting verified JAR metadata failed"))??;
        if info.id != release.product.mod_id() || info.version != release.version {
            return Err(invalid(format!(
                "The verified {} {} JAR does not identify itself as that release",
                release.product.display_name(),
                release.version
            )));
        }
        match compat::check(&info, environment) {
            Ok(()) => {
                return Ok(Discovery::Found(Box::new(Candidate {
                    product: release.product,
                    version: release.version.clone(),
                    notes: release.notes.clone(),
                    asset: asset.clone(),
                    jar,
                    info,
                })));
            },
            Err(reason) => {
                log::info!("{} {} does not fit: {reason}", release.product.display_name(), release.version);
                first_incompatible.get_or_insert((release.version.clone(), reason));
            },
        }
    }
    Ok(match (first_incompatible, newer_than) {
        (Some((version, reason)), _) => Discovery::Incompatible { version, reason },
        (None, Some(_)) => Discovery::UpToDate,
        (None, None) => Discovery::NoRelease,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        download::tests::{serve, temp_dir},
        jar::tests::client_jar,
    };

    const REPO: &str = "/kalibsolomon-pixel/Aurora-Client";

    /// Publishes Client releases (`version`, `[(minecraft, jar bytes)]`) on a loopback GitHub stand-in.
    fn publish(releases: &[(&str, Vec<(&str, Vec<u8>)>)]) -> Vec<Release> {
        use sha2::Digest;
        let mut routes = Vec::new();
        let mut records = Vec::new();
        for (version, jars) in releases {
            let tag = format!("v{version}");
            let mut assets = Vec::new();
            for (minecraft, bytes) in jars {
                let name = format!("aurora-{version}-mc{minecraft}.jar");
                routes.push((format!("{REPO}/releases/download/{tag}/{name}"), bytes.clone()));
                assets.push(serde_json::json!({
                    "name": name, "size": bytes.len(), "state": "uploaded",
                    "digest": format!("sha256:{}", hex::encode(sha2::Sha256::digest(bytes))),
                    "browser_download_url": format!("BASE{REPO}/releases/download/{tag}/{name}"),
                }));
            }
            records.push(serde_json::json!({
                "tag_name": tag, "html_url": format!("BASE{REPO}/releases/tag/{tag}"), "draft": false,
                "prerelease": false, "published_at": "2026-11-24T00:00:00Z", "assets": assets,
            }));
        }
        let base = serve(routes);
        let json = serde_json::to_string(&records).unwrap().replace("BASE", &base);
        github::parse_releases(&Source::loopback(Product::Client, &base), json.as_bytes()).unwrap()
    }

    /// Checks the real GitHub releases. Run explicitly: `cargo test -p aurora -- --ignored live`.
    #[tokio::test]
    #[ignore = "uses the public internet"]
    async fn live_github_releases() {
        let dir = temp_dir("live");
        let cache = JarCache::new(&dir);
        let client = reqwest::Client::builder().user_agent("AuroraLauncher/dev").build().unwrap();
        for product in Product::ALL {
            let env = Environment {
                minecraft: "26.3",
                java_major: 25,
                fabric_loader: None,
                fabric_api: None,
            };
            let result = latest_compatible(&client, &client, &cache, product, &env, None).await.unwrap();
            let Discovery::Found(found) = result else {
                panic!("{product:?}: {result:?}")
            };
            println!(
                "{} {} {} fabricloader {:?}",
                product.display_name(),
                found.version,
                found.asset.file_name,
                found.info.requirement("fabricloader")
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn environment(minecraft: &str) -> Environment<'_> {
        Environment {
            minecraft,
            java_major: 25,
            fabric_loader: Some("0.20.1"),
            fabric_api: None,
        }
    }

    #[tokio::test]
    async fn picks_the_newest_release_built_for_the_instance() {
        let releases = publish(&[
            ("3.10.0", vec![("26.3", client_jar("3.10.0", "26.3"))]),
            (
                "3.9.0",
                vec![
                    ("26.2", client_jar("3.9.0", "26.2")),
                    ("26.3", client_jar("3.9.0", "26.3")),
                ],
            ),
        ]);
        let dir = temp_dir("discover-newest");
        let cache = JarCache::new(&dir);
        let client = reqwest::Client::new();

        let Discovery::Found(found) = select(&client, &cache, &releases, &environment("26.2"), None).await.unwrap()
        else {
            panic!("expected a 26.2 release");
        };
        assert_eq!(found.version, "3.9.0");
        assert_eq!(found.asset.file_name, "aurora-3.9.0-mc26.2.jar");

        let Discovery::Found(found) =
            select(&client, &cache, &releases, &environment("26.3"), Some("3.9.0")).await.unwrap()
        else {
            panic!("expected an update");
        };
        assert_eq!(found.version, "3.10.0");
        assert!(matches!(
            select(&client, &cache, &releases, &environment("26.3"), Some("3.10.0")).await.unwrap(),
            Discovery::UpToDate
        ));
        assert!(matches!(
            select(&client, &cache, &releases, &environment("26.2"), Some("3.9.0")).await.unwrap(),
            Discovery::UpToDate
        ));
        assert!(matches!(
            select(&client, &cache, &releases, &environment("1.21.11"), None).await.unwrap(),
            Discovery::NoRelease
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn reports_incompatibility_and_rejects_foreign_identity() {
        let releases = publish(&[
            ("3.10.0", vec![("26.3", client_jar("3.10.0", "26.3"))]),
            ("3.9.0", vec![("26.2", client_jar("3.9.1", "26.2"))]),
        ]);
        let dir = temp_dir("discover-incompatible");
        let cache = JarCache::new(&dir);
        let client = reqwest::Client::new();

        let mut old_loader = environment("26.3");
        old_loader.fabric_loader = Some("0.15.0");
        let result = select(&client, &cache, &releases, &old_loader, None).await.unwrap();
        assert!(
            matches!(result, Discovery::Incompatible { ref version, reason: Incompatibility::FabricLoader(_) } if version == "3.10.0")
        );

        // The 3.9.0 asset's JAR claims to be 3.9.1.
        assert!(select(&client, &cache, &releases, &environment("26.2"), None).await.is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
