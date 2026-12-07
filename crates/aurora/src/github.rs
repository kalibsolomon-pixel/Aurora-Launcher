//! Published GitHub releases of Aurora products. Only stable, published releases whose JAR assets carry a GitHub
//! SHA-256 digest are eligible; anything else is skipped and never downloaded.

use std::cmp::Ordering;

use serde::Deserialize;

use crate::{Error, Product, invalid};

const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_RELEASES: usize = 30;
pub(crate) const MAX_JAR_BYTES: u64 = 32 * 1024 * 1024;

/// Where releases are read from. Production always uses [`Source::official`].
#[derive(Clone, Debug)]
pub struct Source {
    product: Product,
    api_url: String,
    repository_url: String,
}

impl Source {
    pub fn official(product: Product) -> Self {
        Self {
            product,
            api_url: format!("https://api.github.com/repos/{}/releases?per_page={MAX_RELEASES}", product.repository()),
            repository_url: format!("https://github.com/{}", product.repository()),
        }
    }

    /// A loopback GitHub stand-in for deterministic tests.
    #[cfg(test)]
    pub(crate) fn loopback(product: Product, base: &str) -> Self {
        Self {
            product,
            api_url: format!("{base}/api/releases"),
            repository_url: format!("{base}/{}", product.repository()),
        }
    }

    pub fn product(&self) -> Product {
        self.product
    }
}

/// A stable published release with at least one eligible JAR.
#[derive(Clone, Debug)]
pub struct Release {
    pub product: Product,
    pub version: String,
    /// Plain-text release notes, stripped of control characters and bounded.
    pub notes: String,
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub file_name: String,
    /// The Minecraft version named by the file (`<mod id>-<version>-mc<minecraft>.jar`), or `None` for a generic JAR.
    pub minecraft: Option<String>,
    pub url: String,
    pub sha256: [u8; 32],
    pub size: u64,
}

impl Release {
    /// The asset intended for `minecraft`: its exact suffixed JAR, else a generic one. Compatibility is still decided
    /// by the verified JAR's metadata.
    pub fn asset_for(&self, minecraft: &str) -> Option<&ReleaseAsset> {
        self.assets
            .iter()
            .find(|asset| asset.minecraft.as_deref() == Some(minecraft))
            .or_else(|| self.assets.iter().find(|asset| asset.minecraft.is_none()))
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
    state: String,
}

/// Fetches the newest releases, newest first.
pub async fn fetch_releases(client: &reqwest::Client, source: &Source) -> Result<Vec<Release>, Error> {
    let name = source.product.display_name();
    let unavailable = |what: &str| Error::Unavailable(format!("{what} {name} releases from GitHub"));

    let mut response = client
        .get(&source.api_url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| unavailable("Could not reach"))?;
    if !response.status().is_success() {
        return Err(Error::Unavailable(format!(
            "GitHub answered HTTP {} for {name} releases",
            response.status().as_u16()
        )));
    }
    if response.content_length().is_some_and(|size| size > MAX_METADATA_BYTES as u64) {
        return Err(invalid(format!("{name} release metadata exceeds the size limit")));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable("Could not read"))? {
        if bytes.len() + chunk.len() > MAX_METADATA_BYTES {
            return Err(invalid(format!("{name} release metadata exceeds the size limit")));
        }
        bytes.extend_from_slice(&chunk);
    }
    parse_releases(source, &bytes)
}

/// Parses GitHub's release list into eligible releases, newest first. Ineligible releases are skipped.
pub fn parse_releases(source: &Source, bytes: &[u8]) -> Result<Vec<Release>, Error> {
    let name = source.product.display_name();
    let records: Vec<GithubRelease> =
        serde_json::from_slice(bytes).map_err(|_| invalid(format!("{name} release metadata is malformed")))?;
    if records.len() > MAX_RELEASES {
        return Err(invalid(format!("Too many {name} release records")));
    }

    let mut releases = Vec::new();
    for record in records {
        if record.draft || record.prerelease {
            continue;
        }
        match eligible_release(source, record) {
            Ok(Some(release)) => releases.push(release),
            Ok(None) => {},
            Err(reason) => log::warn!("Skipping a {name} release: {reason}"),
        }
    }
    releases.sort_by(|a, b| crate::versions::compare(&b.version, &a.version).unwrap_or(Ordering::Equal));
    Ok(releases)
}

fn eligible_release(source: &Source, record: GithubRelease) -> Result<Option<Release>, String> {
    let product = source.product;
    let version = record.tag_name.strip_prefix('v').ok_or("the tag does not name a version")?;
    if !is_canonical_release_version(version) {
        return Err(format!("tag {} is not a stable release version", record.tag_name));
    }
    if record.published_at.as_deref().is_none_or(str::is_empty) {
        return Err(format!("{} is not published", record.tag_name));
    }
    if record.html_url != format!("{}/releases/tag/{}", source.repository_url, record.tag_name) {
        return Err(format!("{} does not belong to {}", record.tag_name, product.repository()));
    }

    let mut assets: Vec<ReleaseAsset> = Vec::new();
    for asset in &record.assets {
        let Some(minecraft) = artifact_minecraft(product, &asset.name, version) else {
            continue;
        };
        let duplicate = assets.iter().any(|existing| existing.minecraft.as_deref() == minecraft);
        let mixed = assets.iter().any(|existing| existing.minecraft.is_none() != minecraft.is_none());
        if duplicate || mixed {
            return Err(format!("{} has ambiguous JARs for one Minecraft version", record.tag_name));
        }
        let expected_url = format!("{}/releases/download/{}/{}", source.repository_url, record.tag_name, asset.name);
        if asset.state != "uploaded"
            || asset.size == 0
            || asset.size > MAX_JAR_BYTES
            || asset.browser_download_url != expected_url
        {
            return Err(format!("{} has an invalid asset {}", record.tag_name, asset.name));
        }
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .and_then(parse_sha256)
            .ok_or_else(|| format!("GitHub published no SHA-256 for {}", asset.name))?;
        assets.push(ReleaseAsset {
            file_name: asset.name.clone(),
            minecraft: minecraft.map(str::to_owned),
            url: asset.browser_download_url.clone(),
            sha256,
            size: asset.size,
        });
    }
    if assets.is_empty() {
        // Releases without runtime JARs (for example metadata-only releases) are simply not installable.
        return Ok(None);
    }

    // Untrusted release copy is shown as plain text, bounded independently of the API.
    let notes = record
        .body
        .as_deref()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .take(2000)
        .collect();
    Ok(Some(Release {
        product,
        version: version.to_owned(),
        notes,
        assets,
    }))
}

/// `MAJOR.MINOR.PATCH` with no leading zeros, pre-release or build metadata.
fn is_canonical_release_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 9
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
}

/// `Some(None)` for `<id>-<version>.jar`, `Some(Some(mc))` for `<id>-<version>-mc<mc>.jar`, `None` for anything else.
/// The suffix only asserts identity; verified Fabric metadata decides compatibility.
fn artifact_minecraft<'a>(product: Product, name: &'a str, version: &str) -> Option<Option<&'a str>> {
    let suffix = name.strip_prefix(product.mod_id())?.strip_prefix('-')?.strip_prefix(version)?;
    if suffix == ".jar" {
        return (!product.requires_minecraft_suffix()).then_some(None);
    }
    let minecraft = suffix.strip_prefix("-mc")?.strip_suffix(".jar")?;
    let parts: Vec<&str> = minecraft.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some(Some(minecraft))
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    let mut digest = [0u8; 32];
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex::decode_to_slice(hex, &mut digest).ok())
        .flatten()
        .map(|()| digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "https://github.com/kalibsolomon-pixel/Aurora-Client";

    fn asset(tag: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "browser_download_url": format!("{REPO}/releases/download/{tag}/{name}"),
            "size": 1000,
            "digest": format!("sha256:{}", "ab".repeat(32)),
            "state": "uploaded",
        })
    }

    fn release(tag: &str, assets: Vec<serde_json::Value>) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag,
            "html_url": format!("{REPO}/releases/tag/{tag}"),
            "draft": false,
            "prerelease": false,
            "published_at": "2026-11-24T00:00:00Z",
            "body": "Notes\u{0007}",
            "assets": assets,
        })
    }

    fn parse(records: Vec<serde_json::Value>) -> Vec<Release> {
        let source = Source::official(Product::Client);
        parse_releases(&source, &serde_json::to_vec(&records).unwrap()).unwrap()
    }

    #[test]
    fn jar_names() {
        let client = Product::Client;
        assert_eq!(artifact_minecraft(client, "aurora-3.1.0.jar", "3.1.0"), Some(None));
        assert_eq!(artifact_minecraft(client, "aurora-3.10.0-mc26.1.2.jar", "3.10.0"), Some(Some("26.1.2")));
        for bad in [
            "aurora-3.1.0-mc.jar",
            "aurora-3.1.0-mc26..3.jar",
            "aurora-3.1.0-mc26.jar",
            "aurora-3.1.0-sources.jar",
            "aurora-3.1.0.jar.exe",
            "../aurora-3.1.0.jar",
            "aurora-3.1.00.jar",
            "ephemera-3.1.0-mc26.3.jar",
        ] {
            assert_eq!(artifact_minecraft(client, bad, "3.1.0"), None, "{bad}");
        }
        assert_eq!(artifact_minecraft(Product::Ephemera, "ephemera-1.6.0.jar", "1.6.0"), None);
        assert_eq!(
            artifact_minecraft(Product::Ephemera, "ephemera-1.6.0-mc26.3.jar", "1.6.0"),
            Some(Some("26.3"))
        );
    }

    #[test]
    fn selects_stable_published_releases_newest_first() {
        let mut draft = release("release-manifest", vec![asset("release-manifest", "aurora-releases.json")]);
        draft["draft"] = true.into();
        let mut pre = release("v3.11.0", vec![asset("v3.11.0", "aurora-3.11.0-mc26.3.jar")]);
        pre["prerelease"] = true.into();
        let releases = parse(vec![
            draft,
            pre,
            release("v3.9.0", vec![asset("v3.9.0", "aurora-3.9.0-mc26.3.jar")]),
            release(
                "v3.10.0",
                vec![
                    asset("v3.10.0", "aurora-3.10.0-mc26.2.jar"),
                    asset("v3.10.0", "aurora-3.10.0-mc26.3.jar"),
                ],
            ),
            release("v3.0.0", vec![asset("v3.0.0", "aurora-3.0.0.jar")]),
        ]);
        let versions: Vec<_> = releases.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["3.10.0", "3.9.0", "3.0.0"]);
        assert_eq!(releases[0].notes, "Notes");
        assert_eq!(releases[0].asset_for("26.2").unwrap().file_name, "aurora-3.10.0-mc26.2.jar");
        assert!(releases[0].asset_for("26.1.2").is_none());
        assert_eq!(releases[2].asset_for("26.1.2").unwrap().file_name, "aurora-3.0.0.jar");
        assert_eq!(releases[0].assets[0].sha256, [0xab; 32]);
    }

    #[test]
    fn skips_ineligible_releases() {
        let good = || release("v3.9.0", vec![asset("v3.9.0", "aurora-3.9.0-mc26.3.jar")]);
        let mut cases = Vec::new();
        let mut unpublished = good();
        unpublished["published_at"] = serde_json::Value::Null;
        cases.push(unpublished);
        let mut foreign = good();
        foreign["html_url"] = "https://github.com/someone/Aurora-Client/releases/tag/v3.9.0".into();
        cases.push(foreign);
        let mut no_digest = good();
        no_digest["assets"][0]["digest"] = serde_json::Value::Null;
        cases.push(no_digest);
        let mut bad_digest = good();
        bad_digest["assets"][0]["digest"] = "sha256:abc".into();
        cases.push(bad_digest);
        let mut wrong_url = good();
        wrong_url["assets"][0]["browser_download_url"] = "https://example.com/aurora-3.9.0-mc26.3.jar".into();
        cases.push(wrong_url);
        let mut too_big = good();
        too_big["assets"][0]["size"] = (MAX_JAR_BYTES + 1).into();
        cases.push(too_big);
        let mut not_uploaded = good();
        not_uploaded["assets"][0]["state"] = "starter".into();
        cases.push(not_uploaded);
        cases.push(release(
            "v3.9.0",
            vec![
                asset("v3.9.0", "aurora-3.9.0-mc26.3.jar"),
                asset("v3.9.0", "aurora-3.9.0-mc26.3.jar"),
            ],
        ));
        cases.push(release(
            "v3.9.0",
            vec![
                asset("v3.9.0", "aurora-3.9.0.jar"),
                asset("v3.9.0", "aurora-3.9.0-mc26.3.jar"),
            ],
        ));
        cases.push(release("v3.9.0-rc.1", vec![asset("v3.9.0-rc.1", "aurora-3.9.0-rc.1.jar")]));
        cases.push(release("v03.9.0", vec![asset("v03.9.0", "aurora-03.9.0.jar")]));
        for case in cases {
            assert!(parse(vec![case.clone()]).is_empty(), "{case}");
        }
    }

    #[test]
    fn rejects_malformed_or_oversized_listings() {
        let source = Source::official(Product::Client);
        assert!(parse_releases(&source, b"{}").is_err());
        let many: Vec<_> = (0..31).map(|i| release(&format!("v1.0.{i}"), vec![])).collect();
        assert!(parse_releases(&source, &serde_json::to_vec(&many).unwrap()).is_err());
    }
}
