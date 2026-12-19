use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{OFlags, fstatvfs},
    process::geteuid,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{download, releases::Asset, ui, verify};

const RETRY_WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Default, Deserialize, Serialize)]
struct State {
    filename: String,
    etag: Option<String>,
    size: Option<u64>,
    // Only written after a successful transfer, including the gh exit status.
    sha256: Option<String>,
}

struct Entry {
    file: File,
    metadata: PathBuf,
    state: State,
}

impl Entry {
    fn open(key: &str) -> Result<Self> {
        let uid = geteuid().as_raw();
        let dir = env::temp_dir().join(format!("imgo-{uid}"));
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let info = dir.symlink_metadata()?;
        ensure!(
            info.is_dir() && info.uid() == uid && info.mode() & 0o077 == 0,
            "Unsafe download cache"
        );
        let path = dir.join(hex::encode(Sha256::digest(key.as_bytes())));
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(path.with_extension("part"))?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.nlink() == 1 && info.uid() == uid,
            "Invalid cache file"
        );
        file.lock()?;
        let metadata = path.with_extension("json");
        let state = fs::read(&metadata)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Ok(Self {
            file,
            metadata,
            state,
        })
    }

    fn save(&self) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(self.metadata.parent().unwrap())?;
        serde_json::to_writer(&mut tmp, &self.state)?;
        tmp.persist(&self.metadata)?;
        Ok(())
    }

    fn complete(&self, pin: Option<&str>) -> bool {
        // A pinned file can also be recovered if imgo stopped during staging.
        let Some(hash) = pin.or(self.state.sha256.as_deref()) else {
            return false;
        };
        if self.state.filename.is_empty()
            || self
                .state
                .size
                .is_some_and(|size| !self.file.metadata().is_ok_and(|m| m.len() == size))
        {
            return false;
        }
        verify::installed(
            &self.metadata.with_extension("part"),
            &hash.to_ascii_lowercase(),
        )
        .is_ok()
    }

    fn recent(&self) -> bool {
        self.metadata
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < RETRY_WINDOW)
    }

    fn fits(&self, size: u64) -> bool {
        let Ok(stats) = fstatvfs(&self.file) else {
            return true;
        };
        let available = stats.f_bavail.saturating_mul(stats.f_frsize);
        let allocated = self.file.metadata().map_or(0, |m| m.blocks() * 512);
        size.saturating_sub(allocated)
            .saturating_add(64 * 1024 * 1024)
            <= available
    }

    fn offset(&self, pinned: bool) -> u64 {
        let len = self.file.metadata().map_or(0, |m| m.len());
        if self.state.sha256.is_none()
            && (pinned || self.state.etag.is_some())
            && self.state.size.is_some_and(|size| len < size)
        {
            len
        } else {
            0
        }
    }
}

enum Body {
    Http(Box<ureq::Body>),
    Github(String),
    Cached,
}

pub struct Download {
    entry: Option<Entry>,
    body: Body,
    offset: u64,
    size: Option<u64>,
}

impl Download {
    fn cached(entry: Entry) -> (String, Option<String>, Self) {
        let size = entry.state.size;
        (
            entry.state.filename.clone(),
            entry.state.etag.clone(),
            Self {
                entry: Some(entry),
                body: Body::Cached,
                offset: 0,
                size,
            },
        )
    }

    pub fn direct(
        url: &str,
        installed: Option<&str>,
        pin: Option<&str>,
        installing: bool,
    ) -> Result<Option<(String, Option<String>, Self)>> {
        let mut entry = Entry::open(&format!("{url}\n{}", pin.unwrap_or_default())).ok();
        let mut tag = installed;
        let mut offset = 0;
        let mut size = None;
        let mut revalidate = false;
        if let Some(cache) = &entry {
            size = cache.state.size;
            offset = cache.offset(pin.is_some());
            if offset > 0 {
                tag = cache.state.etag.as_deref();
            } else if pin.is_some() || (installing && cache.state.etag.is_none() && cache.recent())
            {
                // A mutable URL with no validator is only reusable for a short install retry.
                if cache.complete(pin) {
                    return Ok(entry.map(Self::cached));
                }
            } else if let Some(cached_tag) = cache.state.etag.as_deref()
                && installed != Some(cached_tag)
                && cache.complete(None)
            {
                tag = Some(cached_tag);
                revalidate = true;
            }
        }
        let Some(response) = download::request(url, tag, offset, size)? else {
            return Ok(entry.filter(|_| revalidate).map(Self::cached));
        };
        let (filename, etag) = if response.status() == 206 {
            let state = &entry.as_ref().unwrap().state;
            (state.filename.clone(), state.etag.clone())
        } else {
            offset = 0;
            size = response.body().content_length();
            let filename = download::response_filename(url, &response);
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.starts_with('"') && v.ends_with('"'))
                .map(str::to_owned);
            if let Some(cache) = &mut entry {
                cache.state = State {
                    filename: filename.clone(),
                    etag: etag.clone(),
                    size,
                    sha256: None,
                };
            }
            (filename, etag)
        };
        let body = Body::Http(Box::new(response.into_body()));
        Ok(Some((
            filename,
            etag,
            Self {
                entry,
                body,
                offset,
                size,
            },
        )))
    }

    pub fn asset(asset: &Asset, installing: bool) -> Result<Self> {
        let pin = asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"));
        let Some(endpoint) = &asset.gh_path else {
            return Ok(Self::direct(&asset.url, None, pin, installing)?
                .context("Unexpected empty asset response")?
                .2);
        };
        let mut entry = Entry::open(&format!("{endpoint}\n{}", pin.unwrap_or_default())).ok();
        let size = asset.size;
        let mut offset = 0;
        if let Some(cache) = &mut entry {
            if cache.state.size == size && cache.complete(pin) {
                return Ok(Self {
                    entry,
                    body: Body::Cached,
                    offset,
                    size,
                });
            }
            if cache.state.size == size && pin.is_some() {
                offset = cache.offset(true);
            }
            cache.state = State {
                filename: asset.name.clone(),
                size,
                ..State::default()
            };
        }
        Ok(Self {
            entry,
            body: Body::Github(endpoint.clone()),
            offset,
            size,
        })
    }

    pub fn fetch(&mut self, name: &str, progress: bool, root: &Path) -> Result<File> {
        if matches!(self.body, Body::Cached) {
            if progress {
                ui::note(&format!("{name}: using cached download"));
            }
            return Ok(self.entry.as_ref().unwrap().file.try_clone()?);
        }
        // A small tmpfs should not prevent installing a large AppImage.
        if let (Some(cache), Some(size)) = (&self.entry, self.size)
            && !cache.fits(size)
        {
            let mut fallback = tempfile::tempfile_in(root)?;
            if self.offset > 0 {
                io::copy(&mut &cache.file, &mut fallback)?;
            }
            self.entry = None;
            return self.receive(name, progress, fallback);
        }
        let file = match &self.entry {
            Some(cache) => {
                if self.offset == 0 {
                    cache.file.set_len(0)?;
                    cache.save()?;
                }
                cache.file.try_clone()?
            }
            None => tempfile::tempfile_in(root)?,
        };
        self.receive(name, progress, file)
    }

    fn receive(&mut self, name: &str, progress: bool, mut file: File) -> Result<File> {
        let mut receive = |input: &mut dyn Read, start: u64| -> Result<()> {
            file.seek(SeekFrom::Start(start))?;
            let bar = ui::download(name, self.size, progress);
            bar.set_position(start);
            let mut input = bar.wrap_read(input);
            if start == 0 {
                file.set_len(0)?;
                file.write_all(&verify::read_header(&mut input)?)?;
            }
            io::copy(&mut input, &mut file)?;
            if let Some(size) = self.size {
                ensure!(file.stream_position()? == size, "Incomplete download");
            }
            Ok(())
        };
        match &mut self.body {
            Body::Http(body) => receive(&mut body.as_reader(), self.offset)?,
            Body::Github(endpoint) => {
                download::github_asset(endpoint, self.offset, self.size, receive)?
            }
            Body::Cached => unreachable!(),
        }
        file.rewind()?;
        Ok(file)
    }

    pub fn finish(&mut self, hash: &str) -> Result<()> {
        if let Some(mut cache) = self.entry.take() {
            if let Some(expected) = &cache.state.sha256 {
                ensure!(expected == hash, "Cached download changed");
            } else {
                cache.state.sha256 = Some(hash.to_owned());
                cache.save()?;
            }
        }
        Ok(())
    }
}
