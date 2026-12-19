use std::{
    fs::{self, File, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::{
    Options,
    cache::Download,
    menu, naming, releases,
    source::{Channel, Package, Payload, Source},
    ui::{self, Action},
    verify::{self, Checks},
};

const METADATA: &str = "metadata.json";

pub enum Target {
    Online,
    One(String, Option<Source>),
}

enum Contents {
    Staged(TempDir),
    Release(Box<Package>),
}

struct Pending {
    meta: Metadata,
    contents: Contents,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Metadata {
    name: String,
    version: String,
    source: Source,
    filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    channel: Channel,
    sha256: String,
    checks: Checks,
    verified_by: Vec<String>,
}

impl Metadata {
    fn source_label(&self) -> String {
        match &self.source {
            Source::File { .. } => "Local file".to_owned(),
            Source::Url { url } => url.clone(),
            Source::GitHub { repo } | Source::GitLab { repo } => {
                format!("{}: {repo}", self.source.kind())
            }
        }
    }

    fn summary(&self) {
        ui::heading(&format!("{}  {}", self.name, self.label()));
    }

    fn show_source(&self) {
        ui::field("Source", &self.source_label());
        if self.source.repo().is_some() {
            ui::field(
                "Channel",
                if self.channel.prerelease {
                    "including pre-releases"
                } else {
                    "stable"
                },
            );
        }
    }

    fn label(&self) -> String {
        if self.version.starts_with("sha256:") {
            self.version.clone()
        } else {
            let version = self.version.replace(char::is_control, "");
            format!("{version} (sha256:{:.12})", self.sha256)
        }
    }

    fn preview(&self, new: &Self, width: usize) {
        let note = if self.channel.prerelease != new.channel.prerelease {
            if new.channel.prerelease {
                "  [including pre-releases]"
            } else {
                "  [stable]"
            }
        } else if self.source != new.source {
            "  [new source]"
        } else if self.checks != new.checks {
            "  [new verification rules]"
        } else if self == new {
            "  [repair]"
        } else {
            ""
        };
        ui::row(&format!(
            "{:<width$}  {} -> {}{note}",
            self.name,
            self.label(),
            new.label()
        ));
    }
}

pub struct Store {
    root: PathBuf,
    quiet: bool,
    prerelease: bool,
    progress: bool,
}

impl Store {
    pub fn new(root: PathBuf, quiet: bool, prerelease: bool, progress: bool) -> Self {
        Self {
            root,
            quiet,
            prerelease,
            progress,
        }
    }

    fn image(&self, name: &str) -> PathBuf {
        self.root.join(name).join(format!("{name}.AppImage"))
    }

    fn lock(&self) -> Result<File> {
        fs::create_dir_all(&self.root)?;
        let lock = File::open(&self.root)?;
        lock.try_lock()
            .context("Another imgo process is using this directory")?;
        Ok(lock)
    }

    fn metadata(&self, name: &str) -> Result<Metadata> {
        naming::validate_name(name)?;
        let dir = self.root.join(name);
        let json = dir.join(METADATA);
        ensure!(
            dir.is_dir() && !dir.is_symlink() && json.is_file() && !json.is_symlink(),
            "{name} is not installed or its package directory is invalid"
        );
        let meta: Metadata = serde_json::from_slice(&fs::read(json)?)
            .with_context(|| format!("Invalid metadata for {name}"))?;
        ensure!(
            meta.name == name,
            "Package name does not match the metadata"
        );
        Ok(meta)
    }

    fn load(&self, name: &str) -> Result<Metadata> {
        self.validate(self.metadata(name)?)
    }

    fn validate(&self, mut meta: Metadata) -> Result<Metadata> {
        let image = self.image(&meta.name);
        ensure!(
            image.is_file() && !image.is_symlink(),
            "{} is missing or invalid",
            image.display()
        );
        if meta.version.starts_with("sha256:")
            && meta.source.repo().is_none()
            && let Some(version) = menu::embedded_version(&image)
        {
            meta.version = version;
        }
        Ok(meta)
    }

    fn names(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        if self.root.try_exists()? {
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.')
                    && entry.file_type()?.is_dir()
                    && entry.path().join(METADATA).try_exists()?
                {
                    names.push(name);
                }
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn list(
        &self,
        name: Option<String>,
        versions: bool,
        paths: bool,
        limit: usize,
    ) -> Result<()> {
        let names = match name {
            Some(name) if versions && name.contains('/') => {
                ui::heading(&name);
                return releases::versions(&Source::parse(&name)?, &Channel::default(), limit);
            }
            Some(name) => vec![name],
            None => self.names()?,
        };
        if names.is_empty() {
            ui::empty();
            return Ok(());
        }
        let width = names
            .iter()
            .map(String::len)
            .max()
            .unwrap()
            .max("Package".len());
        let heading = if paths { "  Path" } else { "" };
        let mut header = true;
        let single = names.len() == 1;
        let mut failed = 0;
        for name in names {
            let result = self.load(&name).and_then(|meta| {
                if header {
                    ui::heading(&format!(
                        "  {:<width$}  {:<19}  Source{heading}",
                        "Package", "Version"
                    ));
                    header = false;
                }
                let path = if paths {
                    format!("  {}", self.image(&name).canonicalize()?.display())
                } else {
                    String::new()
                };
                let version = &meta.version;
                ui::row(&format!(
                    "{name:<width$}  {version:<19}  {:<6}{path}",
                    meta.source.kind()
                ));
                if versions {
                    if meta.source.repo().is_some() {
                        releases::versions(&meta.source, &meta.channel, limit)?;
                    } else {
                        ui::note("  No release history for this source.");
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                if single {
                    return Err(error);
                }
                ui::error(&format!("{error:#}"));
                failed += 1;
            }
        }
        ensure!(failed == 0, "Unreadable packages: {failed}");
        Ok(())
    }

    pub fn info(&self, name: &str, json: bool) -> Result<()> {
        let meta = self.load(name)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&meta)?);
            return Ok(());
        }
        let verified = if meta.verified_by.is_empty() {
            "local SHA-256 only".to_owned()
        } else {
            meta.verified_by.join(", ")
        };
        ui::heading(name);
        if !meta.version.starts_with("sha256:") {
            ui::field("Version", &meta.version);
        }
        meta.show_source();
        ui::field(
            "Path",
            &self.image(name).canonicalize()?.display().to_string(),
        );
        ui::field("Checks", &verified);
        ui::field("SHA-256", &meta.sha256);
        Ok(())
    }

    pub fn update(&self, target: Target, options: &Options, check: bool, yes: bool) -> Result<()> {
        let bulk = !matches!(target, Target::One(..));
        let (names, override_source) = match target {
            Target::One(name, source) => (vec![name], source),
            Target::Online => (self.names()?, None),
        };
        let empty = names.is_empty();
        let mut failed = 0;
        let mut updates = Vec::new();
        let mut current = Vec::new();
        for name in names {
            let result = self.metadata(&name).and_then(|meta| {
                if matches!(meta.source, Source::File { .. }) && override_source.is_none() {
                    ensure!(
                        bulk,
                        "Local package. Provide a new file: imgo update {name} FILE"
                    );
                    return Ok(());
                }
                let meta = self.validate(meta)?;
                let source = override_source.as_ref().unwrap_or(&meta.source).clone();
                let pending = self.prepare(Some(name.clone()), source, Some(&meta), options)?;
                match pending {
                    Some(package) => updates.push((meta, package)),
                    None => current.push(meta),
                }
                Ok(())
            });
            if let Err(e) = result {
                if !bulk {
                    return Err(e);
                }
                ui::error(&format!("{name}: {e:#}"));
                failed += 1;
            }
        }
        let preview = || {
            let width = updates
                .iter()
                .map(|(old, _)| old.name.len())
                .max()
                .unwrap_or_default();
            ui::heading(&format!("Updates  {}", updates.len()));
            for (old, package) in &updates {
                old.preview(&package.meta, width);
            }
        };
        if updates.is_empty() {
            if failed == 0 && (!self.quiet || check) {
                if empty {
                    ui::empty();
                } else if current.is_empty() {
                    ui::heading("No online packages installed.");
                } else {
                    ui::heading("Up to date. No updates available.");
                }
            }
        } else if check {
            preview();
        }
        if check || (!updates.is_empty() && !Action::Update.confirm(yes, preview)?) {
            ensure!(failed == 0, "Failed checks: {failed}");
            return Ok(());
        }
        // Never hold the store lock while waiting for input or downloading.
        for (old, package) in updates {
            let name = old.name.clone();
            if let Err(error) = self.publish(package, Some(old)) {
                if !bulk {
                    return Err(error);
                }
                ui::error(&format!("{name}: {error:#}"));
                failed += 1;
            }
        }
        for meta in current {
            if let Err(error) = self.sync_current(&meta) {
                ui::error(&format!("{}: {error:#}", meta.name));
                failed += 1;
            }
        }
        ensure!(failed == 0, "Failed updates: {failed}");
        Ok(())
    }

    pub fn repair(&self, name: Option<String>) -> Result<()> {
        let names = match name {
            Some(name) => vec![name],
            None => self.names()?,
        };
        if names.is_empty() && !self.quiet {
            ui::empty();
        }
        let mut failed = 0;
        for name in names {
            let result = self.load(&name).and_then(|meta| {
                verify::installed(&self.image(&name), &meta.sha256)?;
                self.sync_current(&meta)
            });
            match result {
                Ok(()) if !self.quiet => ui::row(&format!("Refreshed shortcuts for {name}")),
                Ok(()) => {}
                Err(error) => {
                    ui::error(&format!("{name}: {error:#}"));
                    failed += 1;
                }
            }
        }
        ensure!(failed == 0, "Failed repairs: {failed}");
        Ok(())
    }

    fn integrate(&self, meta: &Metadata) -> Result<()> {
        let image = self.image(&meta.name).canonicalize()?;
        menu::sync(&meta.name, &image, &meta.filename)
    }

    fn sync_current(&self, meta: &Metadata) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(
            self.load(&meta.name)? == *meta,
            "{} changed during the update",
            meta.name
        );
        self.integrate(meta)
    }

    pub fn install(
        &self,
        name: Option<String>,
        source: Source,
        options: &Options,
        yes: bool,
    ) -> Result<()> {
        let package = self
            .prepare(name, source, None, options)?
            .context("No installation file found")?;
        if Action::Install.confirm(yes, || {
            package.meta.summary();
            package.meta.show_source();
            ui::field(
                "Target",
                &self.image(&package.meta.name).display().to_string(),
            );
        })? {
            self.publish(package, None)?;
        }
        Ok(())
    }

    fn prepare(
        &self,
        name: Option<String>,
        mut source: Source,
        previous: Option<&Metadata>,
        options: &Options,
    ) -> Result<Option<Pending>> {
        let mut channel = Channel {
            prerelease: source.repo().is_some() && self.prerelease,
            asset: None,
        };
        let mut checks = Checks::default();
        if let Some(old) = previous {
            checks = old.checks.clone();
            if old.source == source {
                channel = old.channel.clone();
            }
        }
        checks.merge(&options.checks)?;
        if options.pre || options.stable {
            channel.prerelease = options.pre;
        }
        if let Some(filter) = &options.asset {
            channel.asset = Some(filter.clone());
        }
        let etag = previous
            .as_ref()
            .filter(|old| old.source == source && checks == Checks::default())
            .and_then(|old| old.etag.as_deref());
        let tag = options.tag.as_deref();
        let pin = checks.sha256.as_deref();
        let mut package = match source.open(&channel, tag, etag, pin, previous.is_none())? {
            Some(package) => package,
            None => {
                let old = previous
                    .as_ref()
                    .context("Server reported no changes, but no local copy exists")?;
                if verify::installed(&self.image(&old.name), &old.sha256).is_ok() {
                    return Ok(None);
                }
                source
                    .open(&channel, tag, None, pin, false)?
                    .context("Download retry failed")?
            }
        };
        let name = match name {
            Some(name) => name,
            None => match source.repo() {
                Some(repo) => repo.rsplit('/').next().unwrap().to_ascii_lowercase(),
                None => naming::infer_name(&package.filename)?,
            },
        };
        naming::validate_name(&name)?;
        let dir = self.root.join(&name);
        if let Some(old) = previous {
            // Rolling releases may change their binary without changing the tag.
            if old.source == source
                && old.channel == channel
                && old.checks == checks
                && package.version.as_ref() == Some(&old.version)
                && package.filename == old.filename
                && package
                    .digest
                    .as_deref()
                    .and_then(|d| d.strip_prefix("sha256:"))
                    == Some(&old.sha256)
                && verify::installed(&self.image(&name), &old.sha256).is_ok()
            {
                checks.verify(&package, &self.image(&name), &old.sha256)?;
                return Ok(None);
            }
            self.check_contents(&name)?;
        } else {
            ensure!(
                !dir.try_exists()?,
                "{name} already exists. Use 'imgo update {name}'."
            );
        }
        // A release digest pins the exact asset shown in the preview. Other sources
        // must be fetched once now so confirmation applies to the bytes we checked.
        let digest = package
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(sha256) = digest {
            let sha256 = sha256.to_ascii_lowercase();
            if let Some(expected) = &checks.sha256 {
                ensure!(
                    expected == &sha256,
                    "GitHub SHA-256 does not match --sha256"
                );
            }
            let meta = Metadata {
                name,
                source,
                channel,
                checks,
                sha256,
                etag: None,
                filename: package.filename.clone(),
                version: package.version.clone().context("Missing release tag")?,
                verified_by: Vec::new(),
            };
            return Ok(Some(Pending {
                meta,
                contents: Contents::Release(Box::new(package)),
            }));
        }
        let (stage, sha256, verified_by) =
            self.stage(&name, &mut package, &checks, previous.is_none())?;
        let version = if source.repo().is_some() {
            package.version
        } else {
            menu::embedded_version(&stage.path().join(format!("{name}.AppImage")))
                .or(package.version)
        };
        let meta = Metadata {
            name,
            version: version.unwrap_or_else(|| format!("sha256:{}", &sha256[..12])),
            source,
            filename: package.filename,
            etag: package.etag,
            channel,
            sha256,
            checks,
            verified_by,
        };
        if let Some(old) = previous
            && old == &meta
            && verify::installed(&self.image(&meta.name), &old.sha256).is_ok()
        {
            return Ok(None);
        }
        Ok(Some(Pending {
            meta,
            contents: Contents::Staged(stage),
        }))
    }

    fn stage(
        &self,
        name: &str,
        package: &mut Package,
        checks: &Checks,
        installing: bool,
    ) -> Result<(TempDir, String, Vec<String>)> {
        fs::create_dir_all(&self.root)?;
        if let Payload::Release(asset) = &package.payload {
            package.payload = Payload::Download(Box::new(Download::asset(asset, installing)?));
        }
        // Keep interrupted transfers out of the installation directory.
        let input = match &mut package.payload {
            Payload::Local(file) => file.try_clone()?,
            Payload::Download(download) => {
                download.fetch(name, self.progress && !self.quiet, &self.root)?
            }
            Payload::Release(_) => unreachable!(),
        };
        let stage = tempfile::Builder::new()
            .prefix(".imgo-")
            .tempdir_in(&self.root)?;
        let path = stage.path().join(format!("{name}.AppImage"));
        let mut output = File::create_new(&path)?;
        let sha256 = verify::copy_image(input, &mut output)?;
        if let Payload::Download(download) = &mut package.payload {
            download.finish(&sha256)?;
        }
        let verified_by = checks.verify(package, &path, &sha256)?;
        output.set_permissions(Permissions::from_mode(0o755))?;
        output.sync_all()?;
        Ok((stage, sha256, verified_by))
    }

    fn publish(&self, pending: Pending, previous: Option<Metadata>) -> Result<()> {
        let Pending { mut meta, contents } = pending;
        let name = meta.name.clone();
        let dir = self.root.join(&name);
        let stage = match contents {
            Contents::Staged(stage) => stage,
            Contents::Release(mut package) => {
                let (stage, _, verified_by) =
                    self.stage(&name, &mut package, &meta.checks, previous.is_none())?;
                meta.verified_by = verified_by;
                stage
            }
        };
        fs::write(
            stage.path().join(METADATA),
            serde_json::to_vec_pretty(&meta)?,
        )?;

        // Lock only for publication. Reject a stale download if another update won the race.
        let _lock = self.lock()?;
        let action = if previous.is_some() {
            Action::Update
        } else {
            Action::Install
        };
        if let Some(old) = previous {
            ensure!(self.load(&name)? == old, "{name} changed during the update");
            self.check_contents(&name)?;
            renameat_with(CWD, stage.path(), CWD, &dir, RenameFlags::EXCHANGE)
                .context("Could not atomically replace the package directory")?;
            if let Err(error) = self.integrate(&meta) {
                // Retain the backup even if the filesystem refuses the rollback.
                let backup = stage.keep();
                renameat_with(CWD, &backup, CWD, &dir, RenameFlags::EXCHANGE)
                    .with_context(|| format!("Rollback failed. Backup: {}", backup.display()))?;
                Self::remove_pair(&backup, &name)?;
                return Err(error);
            }
            // Never recursively remove a directory that may contain user files.
            Self::remove_pair(&stage.keep(), &name)?;
        } else {
            renameat_with(CWD, stage.path(), CWD, &dir, RenameFlags::NOREPLACE)?;
            let _ = stage.keep();
            if let Err(error) = self.integrate(&meta) {
                Self::remove_pair(&dir, &name)?;
                return Err(error);
            }
        }
        action.success(self.quiet, &name, &meta.version);
        Ok(())
    }

    fn check_contents(&self, name: &str) -> Result<()> {
        let dir = self.root.join(name);
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            ensure!(
                path == self.image(name) || path == dir.join(METADATA),
                "Extra file in the package directory: {}. Move it before updating.",
                path.display()
            );
        }
        Ok(())
    }

    fn remove_pair(dir: &Path, name: &str) -> Result<()> {
        fs::remove_file(dir.join(format!("{name}.AppImage")))?;
        fs::remove_file(dir.join(METADATA))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    pub fn uninstall(&self, name: &str, yes: bool) -> Result<()> {
        let meta = self.load(name)?;
        let dir = self.root.join(name).canonicalize()?;
        if !Action::Uninstall.confirm(yes, || {
            meta.summary();
            ui::field("Folder", &dir.display().to_string());
            ui::row("Deletes all contents, the menu entry and the command.");
        })? {
            return Ok(());
        }
        let _lock = self.lock()?;
        ensure!(
            self.load(name)? == meta && self.root.join(name).canonicalize()? == dir,
            "{name} changed since the preview. Review it again."
        );
        menu::remove(name, &self.image(name).canonicalize()?)?;
        fs::remove_dir_all(self.root.join(name))
            .with_context(|| format!("Could not remove the package directory for {name}"))?;
        Action::Uninstall.success(self.quiet, name, &meta.version);
        Ok(())
    }
}
