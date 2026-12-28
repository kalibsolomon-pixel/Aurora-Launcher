//! Read-only release history using the same public sections as the Discord announcements.
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{Product, github::is_canonical_release_version};

#[derive(Debug)]
pub struct ProductNews {
    pub name: &'static str,
    /// A failed request is distinct from a repository with no published releases.
    pub releases: Option<Vec<ReleaseNote>>,
}

#[derive(Clone, Debug)]
pub struct ReleaseNote {
    pub version: String,
    pub published_at: String,
    pub bullets: Vec<String>,
    pub url: String,
}

#[derive(Deserialize)]
struct Record {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
}

type NewsCache = HashMap<&'static str, (Instant, Vec<ReleaseNote>)>;
static CACHE: LazyLock<Mutex<NewsCache>> = LazyLock::new(Mutex::default);

pub async fn fetch(client: &reqwest::Client, refresh: bool) -> Vec<ProductNews> {
    let products = [
        ("Aurora Launcher", "kalibsolomon-pixel/Aurora-Launcher"),
        (Product::Client.display_name(), Product::Client.repository()),
        (Product::Ephemera.display_name(), Product::Ephemera.repository()),
    ];
    futures::future::join_all(products.map(|(name, repo)| async move {
        ProductNews {
            name,
            releases: recent(client, repo, refresh).await,
        }
    }))
    .await
}

async fn recent(client: &reqwest::Client, repo: &'static str, refresh: bool) -> Option<Vec<ReleaseNote>> {
    if !refresh
        && let Ok(cache) = CACHE.lock()
        && let Some((time, notes)) = cache.get(repo)
        && time.elapsed() < Duration::from_secs(15 * 60)
    {
        return Some(notes.clone());
    }
    let mut response = client
        .get(format!("https://api.github.com/repos/{repo}/releases?per_page=10"))
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    cache_response(repo, &bytes)
}

/// The update check already fetched these records. News is independent of JAR eligibility.
pub(crate) fn cache_response(repo: &'static str, bytes: &[u8]) -> Option<Vec<ReleaseNote>> {
    let notes = parse(repo, bytes)?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(repo, (Instant::now(), notes.clone()));
    }
    Some(notes)
}

fn parse(repo: &str, bytes: &[u8]) -> Option<Vec<ReleaseNote>> {
    let records: Vec<Record> = serde_json::from_slice(bytes).ok()?;
    let mut notes = Vec::new();
    for record in records {
        let Some(version) = record.tag_name.strip_prefix('v').filter(|v| is_canonical_release_version(v)) else {
            continue;
        };
        let Some(published_at) = record.published_at.filter(|s| !s.is_empty() && s.len() <= 40) else {
            continue;
        };
        if record.draft || record.prerelease {
            continue;
        }
        notes.push(ReleaseNote {
            version: version.to_owned(),
            published_at,
            bullets: summary(record.body.as_deref().unwrap_or_default()),
            url: format!("https://github.com/{repo}/releases/tag/v{version}"),
        });
    }
    notes.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    notes.truncate(4);
    Some(notes)
}

fn summary(body: &str) -> Vec<String> {
    let mut lines = body.lines();
    if !lines.any(|line| {
        let title = line.trim().trim_start_matches('#').trim().trim_end_matches(':');
        let title = title.replace('’', "'").to_ascii_lowercase();
        title == "what's new" || title.starts_with("what's new in ")
    }) {
        lines = body.lines();
    }
    let mut bullets: Vec<String> = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if line.starts_with(['#', '|']) || line.starts_with("```") || line.starts_with("<!--") {
            break;
        }
        let item = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        let mut text = item.unwrap_or(line).to_owned();
        // Retain human-readable link labels. Only the fixed release link is clickable.
        while let Some((start, end, label)) = text.find("](").and_then(|mid| {
            let start = text[..mid].rfind('[')?;
            let end = mid + 2 + text[mid + 2..].find(')')?;
            Some((start, end, text[start + 1..mid].to_owned()))
        }) {
            text.replace_range(start..=end, &label);
        }
        if text.is_empty() || text.contains("://") || text.to_ascii_lowercase().starts_with("sha256") {
            continue;
        }
        if item.is_none()
            && raw.starts_with(char::is_whitespace)
            && let Some(previous) = bullets.pop()
        {
            text = format!("{previous} {text}");
        }
        let mut clean: String = text
            .replace("**", "")
            .replace('`', "")
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .take(320)
            .collect();
        if clean.chars().count() == 320 {
            clean.push('…');
        }
        if !clean.is_empty() {
            bullets.push(clean);
        }
        if bullets.len() == 6 {
            break;
        }
    }
    bullets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_only_published_stable_releases_and_links_to_the_official_repo() {
        let record = |tag: &str, draft: bool, prerelease: bool, date: Option<&str>| {
            serde_json::json!({
                "tag_name": tag, "draft": draft, "prerelease": prerelease, "published_at": date,
                "html_url": "https://example.org"
            })
        };
        let bytes = serde_json::to_vec(&[
            record("v1.0.0", false, false, Some("2026-12-10")),
            record("v1.0.1", false, false, Some("2026-12-11")),
            record("v1.0.2", true, false, Some("2026-12-12")),
            record("v1.0.3", false, true, Some("2026-12-13")),
            record("v1.0.4", false, false, None),
            record("v../bad", false, false, Some("2026-12-14")),
        ])
        .unwrap();
        let notes = parse("owner/project", &bytes).unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].url, "https://github.com/owner/project/releases/tag/v1.0.1");
    }

    #[test]
    fn uses_announcement_copy_without_downloads_or_developer_notes() {
        assert_eq!(
            summary("Intro\n## What’s new\n- **More** options\n* Faster startup\n## Downloads\n- Technical details"),
            ["More options", "Faster startup"]
        );
        assert_eq!(summary("A small fix.\n\n| sha |\nNot shown"), ["A small fix."]);
        assert_eq!(
            summary("- View [updates](https://example.com)\n  in the sidebar"),
            ["View updates in the sidebar"]
        );
        assert_eq!(summary("## What’s new in 3.4\n- Faster start"), ["Faster start"]);
        assert!(summary("## Downloads\nFile").is_empty());
        assert_eq!(summary(&"界".repeat(500)).first().unwrap().chars().count(), 321);
    }
}
