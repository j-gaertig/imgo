use std::env::consts::ARCH;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{
    download, naming,
    source::{Channel, Source},
    ui,
};

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    pub digest: Option<String>,
    pub size: Option<u64>,
    id: Option<u64>,
    #[serde(skip)]
    pub gh_path: Option<String>,
}

impl Asset {
    pub fn small_file(&self) -> Result<Vec<u8>> {
        match &self.gh_path {
            Some(endpoint) => download::github_small_asset(endpoint),
            None => download::small_file(&self.url),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Release {
    #[serde(rename = "tag_name")]
    pub tag: String,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
    #[serde(default)]
    draft: bool,
    published_at: Option<String>,
}

#[derive(Deserialize)]
struct GitLabRelease {
    tag_name: String,
    released_at: String,
    #[serde(default)]
    upcoming_release: bool,
    assets: Links,
}

#[derive(Deserialize)]
struct Links {
    links: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    name: String,
    url: String,
    direct_asset_url: Option<String>,
}

impl From<GitLabRelease> for Release {
    fn from(release: GitLabRelease) -> Self {
        let lower = release.tag_name.to_ascii_lowercase();
        let prerelease = ["alpha", "beta", "-rc", ".rc", "-pre", "nightly", "-dev"]
            .iter()
            .any(|s| lower.contains(s));
        let assets = release
            .assets
            .links
            .into_iter()
            .map(|link| {
                let url = link.direct_asset_url.unwrap_or(link.url);
                let name = download::filename(&url)
                    .filter(|s| s.to_ascii_lowercase().contains(".appimage"))
                    .unwrap_or(link.name);
                Asset {
                    name,
                    url,
                    digest: None,
                    size: None,
                    id: None,
                    gh_path: None,
                }
            })
            .collect();
        Self {
            tag: release.tag_name,
            prerelease,
            assets,
            draft: release.upcoming_release,
            published_at: Some(release.released_at),
        }
    }
}

impl Release {
    pub fn select(&self, channel: &Channel) -> Result<Option<&Asset>> {
        let filter = channel.asset.as_deref().unwrap_or("").to_ascii_lowercase();
        let mut candidates: Vec<_> = self
            .assets
            .iter()
            .filter(|asset| {
                let name = asset.name.to_ascii_lowercase();
                name.ends_with(".appimage")
                    && name.contains(&filter)
                    && naming::architecture(&name).is_none_or(|a| a == ARCH)
            })
            .collect();
        if candidates
            .iter()
            .any(|a| naming::architecture(&a.name).is_some())
        {
            candidates.retain(|a| naming::architecture(&a.name).is_some());
        }
        match candidates.as_slice() {
            [] => Ok(None),
            [asset] => Ok(Some(asset)),
            _ => bail!(
                "Multiple AppImages in {}. Use --asset to filter: {}",
                self.tag,
                candidates
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn github_page(repo: &str, query: &str) -> Result<Vec<Release>> {
    let endpoint = format!("repos/{repo}/releases?{query}");
    // The releases request itself checks gh's access. Public repos also work without gh.
    let data = match download::github_json(&endpoint) {
        Ok(data) => data,
        Err(error) => {
            let url = format!("https://api.github.com/{endpoint}");
            let public = download::small_file(&url).with_context(|| {
                format!("Cannot access {repo}. For private repos, run 'gh auth login' and check permissions. {error}")
            })?;
            return Ok(serde_json::from_slice(&public)?);
        }
    };
    let mut releases: Vec<Release> = serde_json::from_slice(&data)?;
    for asset in releases.iter_mut().flat_map(|r| &mut r.assets) {
        // Only send authenticated requests to GitHub, never to a URL from an asset.
        let id = asset.id.context("Missing GitHub release asset ID")?;
        asset.gh_path = Some(format!("repos/{repo}/releases/assets/{id}"));
    }
    Ok(releases)
}

fn page(source: &Source, number: usize) -> Result<(Vec<Release>, bool)> {
    const PAGE_SIZE: usize = 30;
    let query = format!("per_page={PAGE_SIZE}&page={number}");
    let mut releases: Vec<Release> = match source {
        Source::GitHub { repo } => github_page(repo, &query)?,
        Source::GitLab { repo } => {
            let id = repo.replace('/', "%2F");
            let url = format!("https://gitlab.com/api/v4/projects/{id}/releases?{query}");
            serde_json::from_slice::<Vec<GitLabRelease>>(&download::small_file(&url)?)?
                .into_iter()
                .map(Into::into)
                .collect()
        }
        _ => bail!("Only projects have a release history"),
    };
    let more = releases.len() == PAGE_SIZE;
    releases.retain(|r| !r.draft);
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    Ok((releases, more))
}

fn choose(releases: Vec<Release>, channel: &Channel, tag: Option<&str>) -> Result<Option<Release>> {
    for release in releases {
        let eligible = match tag {
            Some(tag) => tag == release.tag,
            None => channel.prerelease || !release.prerelease,
        };
        if eligible && release.select(channel)?.is_some() {
            return Ok(Some(release));
        }
    }
    Ok(None)
}

pub fn latest(source: &Source, channel: &Channel, tag: Option<&str>) -> Result<Release> {
    for number in 1.. {
        let (releases, more) = page(source, number)?;
        if let Some(release) = choose(releases, channel, tag)? {
            return Ok(release);
        }
        if !more {
            break;
        }
    }
    bail!("No matching AppImage for {ARCH}. Try --pre, --asset or 'imgo list --versions'.")
}

pub fn versions(source: &Source, channel: &Channel, limit: usize) -> Result<()> {
    let mut remaining = limit;
    for number in 1.. {
        let (releases, more) = page(source, number)?;
        for release in releases {
            if remaining == 0 {
                return Ok(());
            }
            let status = match release.select(channel) {
                Ok(Some(a)) => a.name.as_str(),
                Ok(None) => "no matching AppImage",
                Err(_) => "multiple AppImages (use --asset)",
            };
            let kind = if release.prerelease { "pre" } else { "stable" };
            ui::row(&format!("  {:<20}  {kind:6}  {status}", release.tag));
            remaining -= 1;
        }
        if !more || remaining == 0 {
            break;
        }
    }
    if remaining == limit {
        ui::note("No releases found.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_selects_compatible_releases_and_respects_exact_tags() {
        let releases = || {
            serde_json::from_str(
                r#"[
            {"tag_name":"v3","prerelease":false,"assets":[
                {"name":"demo.AppImage.zsync","browser_download_url":"https://example.org/z"}]},
            {"tag_name":"v2-rc","prerelease":true,"assets":[
                {"name":"demo.AppImage","browser_download_url":"https://example.org/2"}]},
            {"tag_name":"v1","prerelease":false,"assets":[
                {"name":"demo.AppImage","browser_download_url":"https://example.org/1"}]}
        ]"#,
            )
            .unwrap()
        };
        let mut channel = Channel::default();
        assert_eq!(
            choose(releases(), &channel, None).unwrap().unwrap().tag,
            "v1"
        );
        channel.prerelease = true;
        assert_eq!(
            choose(releases(), &channel, None).unwrap().unwrap().tag,
            "v2-rc"
        );
        assert_eq!(
            choose(releases(), &channel, Some("v1"))
                .unwrap()
                .unwrap()
                .tag,
            "v1"
        );
        assert!(choose(releases(), &channel, Some("v3")).unwrap().is_none());
    }

    #[test]
    fn gitlab_uses_asset_links_and_requires_unambiguous_selection() {
        let release = Release::from(
            serde_json::from_str::<GitLabRelease>(
                r#"{
            "tag_name":"v1.2-beta","released_at":"2026-02-01T00:00:00Z",
            "assets":{"links":[
                {"name":"Download","url":"https://example.org/editor.AppImage"},
                {"name":"Tools.AppImage","url":"https://example.org/downloads/123"}
            ]}
        }"#,
            )
            .unwrap(),
        );
        assert!(release.prerelease);
        let mut channel = Channel::default();
        assert!(release.select(&channel).is_err());
        channel.asset = Some("tools".into());
        assert_eq!(
            release.select(&channel).unwrap().unwrap().url,
            "https://example.org/downloads/123"
        );
    }
}
