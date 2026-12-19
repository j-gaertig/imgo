use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

const TEMPLATE: &str = "\
# Directory for managed AppImages
install_dir: ~/Documents/imgo

# Include pre-releases for new GitHub and GitLab packages
prerelease: false

# Show download progress in the terminal
progress: true
";

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub install_dir: Option<PathBuf>,
    pub prerelease: bool,
    pub progress: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            install_dir: None,
            prerelease: false,
            progress: true,
        }
    }
}

impl Config {
    pub fn package_root(&self, override_path: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(path) = override_path.or_else(|| self.install_dir.clone()) {
            return Ok(path);
        }
        // Older configurations use null for the default directory.
        Ok(env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("Invalid HOME. Specify a package directory with --root.")?
            .join("Documents/imgo"))
    }

    pub fn load() -> Result<Self> {
        let home = env::var_os("HOME").map(PathBuf::from);
        let dir = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home.as_ref().map(|p| p.join(".config")))
            .context("Set HOME or XDG_CONFIG_HOME")?
            .join("imgo");
        let path = dir.join("config.yaml");
        Self::read(&path, home.as_deref())
            .with_context(|| format!("Configuration: {}", path.display()))
    }

    fn read(path: &Path, home: Option<&Path>) -> Result<Self> {
        let dir = path.parent().unwrap();
        if !path.try_exists()? {
            fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(TEMPLATE.as_bytes())?;
            if let Err(error) = file.persist_noclobber(path)
                && error.error.kind() != ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        let text = fs::read_to_string(path)?;
        let mut config = serde_yaml_ng::from_str::<Option<Self>>(&text)?.unwrap_or_default();
        if let Some(root) = &mut config.install_dir {
            ensure!(!root.as_os_str().is_empty(), "install_dir cannot be empty");
            if let Ok(rest) = root.strip_prefix("~") {
                *root = home
                    .context("HOME is required to expand install_dir")?
                    .join(rest);
            } else if root.is_relative() {
                *root = dir.join(&*root);
            }
        }
        Ok(config)
    }
}
