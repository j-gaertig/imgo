use std::{
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    download, naming,
    releases::{self, Asset},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Source {
    File {
        // An import path belongs to this invocation, never to the installed package.
        #[serde(skip)]
        path: Option<PathBuf>,
    },
    Url {
        url: String,
    },
    GitHub {
        repo: String,
    },
    GitLab {
        repo: String,
    },
}

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub prerelease: bool,
    pub asset: Option<String>,
}

pub struct Package {
    pub filename: String,
    pub etag: Option<String>,
    pub version: Option<String>,
    pub payload: Payload,
    pub digest: Option<String>,
    pub companions: Vec<Asset>,
}

pub enum Payload {
    Local(File),
    Download(Box<ureq::Body>),
    Release(String),
}

impl Source {
    pub fn parse(input: &str) -> Result<Self> {
        let path = Path::new(input);
        if path.is_file() {
            return Ok(Self::File {
                path: Some(path.to_owned()),
            });
        }
        if let Some(repo) = input.strip_prefix("gitlab:") {
            return Self::project(repo, true);
        }
        if let Some(repo) = input.strip_prefix("github:") {
            return Self::project(repo, false);
        }
        if input.starts_with("https://") || input.starts_with("http://") {
            let url = Url::parse(input)?;
            let p = url.path().trim_matches('/');
            if url.host_str() == Some("github.com") {
                let repo = p
                    .trim_end_matches("/releases/latest")
                    .trim_end_matches("/releases");
                if repo.split('/').count() == 2 {
                    return Self::project(repo, false);
                }
            }
            if url.host_str() == Some("gitlab.com")
                && !p.contains("/-/")
                && !p.to_ascii_lowercase().ends_with(".appimage")
            {
                return Self::project(p, true);
            }
            return Ok(Self::Url { url: url.into() });
        }
        if !input.starts_with(['.', '/', '~'])
            && input.split('/').count() == 2
            && !input.to_ascii_lowercase().ends_with(".appimage")
        {
            return Self::project(input, false);
        }
        bail!("File not found or invalid source: {input}")
    }

    fn project(repo: &str, gitlab: bool) -> Result<Self> {
        let repo = repo.trim_end_matches('/').trim_end_matches(".git");
        let count = repo.split('/').count();
        ensure!(
            count >= 2
                && (gitlab || count == 2)
                && repo.split('/').all(|part| {
                    !matches!(part, "" | "." | "..")
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                }),
            "Invalid project path: {repo}"
        );
        Ok(if gitlab {
            Self::GitLab { repo: repo.into() }
        } else {
            Self::GitHub { repo: repo.into() }
        })
    }

    pub fn repo(&self) -> Option<&str> {
        match self {
            Self::GitHub { repo } | Self::GitLab { repo } => Some(repo),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::File { .. } => "Local",
            Self::Url { .. } => "URL",
            Self::GitHub { .. } => "GitHub",
            Self::GitLab { .. } => "GitLab",
        }
    }

    pub fn open(
        &mut self,
        channel: &Channel,
        tag: Option<&str>,
        etag: Option<&str>,
    ) -> Result<Option<Package>> {
        if self.repo().is_none() {
            ensure!(
                channel == &Channel::default() && tag.is_none(),
                "--pre, --asset and --tag only apply to projects"
            );
        }
        let mut new_etag = None;
        let (filename, payload) = match self {
            Self::File { path } => {
                let path = path.take().context("Provide a file for a local update")?;
                let name = path
                    .file_name()
                    .context("Missing filename")?
                    .to_string_lossy()
                    .into_owned();
                let file = File::open(&path)
                    .with_context(|| format!("Could not open {}", path.display()))?;
                (name, Payload::Local(file))
            }
            Self::Url { url } => {
                let Some((filename, response)) = download::direct(url, etag)? else {
                    return Ok(None);
                };
                new_etag = response
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .filter(|v| v.starts_with('"') && v.ends_with('"'))
                    .map(str::to_owned);
                (filename, Payload::Download(Box::new(response.into_body())))
            }
            _ => {
                let release = releases::latest(self, channel, tag)?;
                let asset = release.select(channel)?.context("No matching AppImage")?;
                return Ok(Some(Package {
                    filename: asset.name.clone(),
                    etag: None,
                    version: Some(release.tag.clone()),
                    digest: asset.digest.clone(),
                    payload: Payload::Release(asset.url.clone()),
                    companions: release.assets,
                }));
            }
        };
        Ok(Some(Package {
            version: naming::version(&filename),
            filename,
            etag: new_etag,
            payload,
            digest: None,
            companions: vec![],
        }))
    }
}
