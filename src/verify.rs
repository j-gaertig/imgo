use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{download, source::Package};

#[derive(Args, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Checks {
    /// Pin the expected SHA-256 for this and future versions
    #[arg(long, value_name = "HEX", conflicts_with = "checksum", value_parser = parse_hash)]
    pub sha256: Option<String>,
    /// SHA-256 checksum file
    #[arg(long, value_name = "PATH/URL")]
    checksum: Option<String>,
    /// OpenPGP keyring for gpgv
    #[arg(long, value_name = "PATH")]
    keyring: Option<PathBuf>,
    /// Detached OpenPGP signature
    #[arg(long, value_name = "PATH/URL")]
    signature: Option<String>,
}

fn parse_hash(value: &str) -> Result<String> {
    ensure!(
        value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "SHA-256 must contain 64 hexadecimal digits"
    );
    Ok(value.to_ascii_lowercase())
}

fn is_url(value: &str) -> bool {
    value.starts_with("https://") || value.starts_with("http://")
}

fn read_reference(value: &str) -> Result<Vec<u8>> {
    if is_url(value) {
        download::small_file(value)
    } else {
        Ok(fs::read(value).with_context(|| format!("Could not read verification file {value}"))?)
    }
}

fn checksum(data: &[u8], filename: &str) -> Result<String> {
    let text = std::str::from_utf8(data)?.trim();
    if !text.contains(char::is_whitespace) {
        return parse_hash(text);
    }
    for line in text.lines() {
        if let Some((hash, name)) = line.trim().split_once(char::is_whitespace) {
            let name = name
                .trim_start()
                .trim_start_matches('*')
                .trim_start_matches("./");
            if name == filename {
                return parse_hash(hash);
            }
        }
    }
    anyhow::bail!("No SHA-256 checksum found for {filename}")
}

fn verify_signature(keyring: &Path, signature: &[u8], path: &Path) -> Result<()> {
    let mut file = tempfile::tempfile_in(path.parent().unwrap())?;
    file.write_all(signature)?;
    file.rewind()?;
    let result = Command::new("gpgv")
        .env("LC_ALL", "C")
        .arg("--keyring")
        .arg(keyring)
        .args(["--", "-"])
        .arg(path)
        .stdin(file)
        .output()
        .context("Could not start gpgv")?;
    ensure!(
        result.status.success(),
        "Invalid OpenPGP signature: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

impl Checks {
    pub fn merge(&mut self, options: &Self) -> Result<()> {
        if options.sha256.is_some() || options.checksum.is_some() {
            self.sha256.clone_from(&options.sha256);
            self.checksum.clone_from(&options.checksum);
        }
        if let Some(keyring) = &options.keyring {
            self.keyring = Some(keyring.canonicalize().context("Keyring not found")?);
        }
        if options.signature.is_some() {
            self.signature.clone_from(&options.signature);
        }
        ensure!(
            self.signature.is_none() || self.keyring.is_some(),
            "--signature requires --keyring"
        );
        for reference in [&mut self.signature, &mut self.checksum]
            .into_iter()
            .flatten()
        {
            if !is_url(reference) {
                *reference = Path::new(reference)
                    .canonicalize()
                    .with_context(|| format!("Verification file not found: {reference}"))?
                    .to_str()
                    .context("Invalid path")?
                    .to_owned();
            }
        }
        Ok(())
    }

    pub fn verify(&self, package: &Package, path: &Path, actual: &str) -> Result<Vec<String>> {
        let mut verified = Vec::new();
        let companion = |extensions: &[&str]| {
            package.companions.iter().find(|a| {
                a.name
                    .strip_prefix(&package.filename)
                    .is_some_and(|ext| extensions.contains(&ext))
            })
        };
        if let Some(expected) = &self.sha256 {
            ensure!(expected == actual, "SHA-256 does not match --sha256");
            verified.push("SHA-256".into());
        }
        if let Some(digest) = &package.digest {
            let expected = digest
                .strip_prefix("sha256:")
                .context("Unknown release hash")?;
            ensure!(parse_hash(expected)? == actual, "GitHub SHA-256 mismatch");
            verified.push("GitHub SHA-256".into());
        }
        let reference = |explicit: &Option<String>, extensions: &[&str]| {
            match explicit {
                Some(value) => Some(match package.companions.iter().find(|a| a.url == *value) {
                    Some(asset) => asset.small_file(),
                    None => read_reference(value),
                }),
                None => companion(extensions).map(|asset| asset.small_file()),
            }
            .transpose()
        };
        if let Some(data) = reference(&self.checksum, &[".sha256", ".sha256sum", ".sha256.txt"])? {
            let expected = checksum(&data, &package.filename)?;
            ensure!(
                expected == actual,
                "SHA-256 does not match the checksum file"
            );
            verified.push("Checksum file".into());
        }
        if let Some(keyring) = &self.keyring {
            let signature = reference(&self.signature, &[".asc", ".sig"])?
                .context("No matching signature in this release. Use --signature.")?;
            verify_signature(keyring, &signature, path)?;
            verified.push("OpenPGP".into());
        }
        Ok(verified)
    }
}

pub fn read_header(mut input: impl Read) -> Result<[u8; 64]> {
    let mut buf = [0; 64];
    input
        .read_exact(&mut buf)
        .context("Incomplete AppImage header")?;
    ensure!(
        &buf[..4] == b"\x7fELF" && &buf[8..10] == b"AI" && matches!(buf[10], 1 | 2),
        "Not an AppImage (missing ELF/AI magic)"
    );
    Ok(buf)
}

pub fn copy_image(mut input: impl Read, mut output: impl Write) -> Result<String> {
    let header = read_header(&mut input)?;
    let mut hash = Sha256::new();
    hash.update(header);
    output.write_all(&header)?;
    let mut buf = [0u8; 65536];
    loop {
        let count = input.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hash.update(&buf[..count]);
        output.write_all(&buf[..count])?;
    }
    Ok(hex::encode(hash.finalize()))
}

pub fn installed(path: &Path, expected: &str) -> Result<()> {
    let actual = copy_image(File::open(path)?, std::io::sink())?;
    ensure!(
        actual == expected,
        "Local SHA-256 does not match metadata.json"
    );
    Ok(())
}
