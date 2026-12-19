use std::{
    env,
    fs::{self, File},
    io::{BufReader, Read, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use backhand::{FilesystemReader, InnerNode};
use elf::{
    endian::AnyEndian,
    file::{FileHeader, parse_ident},
};
use rustix::fs::{Access, access};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::ui;

#[derive(Default)]
struct Details {
    title: Option<String>,
    version: Option<String>,
    icon: Option<Vec<u8>>,
    game: bool,
}

pub fn embedded_version(image: &Path) -> Option<String> {
    details(image).ok()?.version
}

fn version_value(value: &str) -> Option<String> {
    let value = value.trim();
    (value.len() <= 100
        && value.contains(|c: char| c.is_ascii_digit())
        && !value.contains(char::is_control))
    .then(|| value.to_owned())
}

fn appstream_version(data: &[u8]) -> Option<String> {
    let xml = roxmltree::Document::parse(std::str::from_utf8(data).ok()?).ok()?;
    let releases = xml.descendants().find(|n| n.has_tag_name("releases"))?;
    // AppStream lists the most recent release first.
    releases
        .children()
        .find(|n| n.has_tag_name("release"))?
        .attribute("version")
        .and_then(version_value)
}

// Read the embedded filesystem directly. Even --appimage-extract runs the downloaded ELF.
fn details(image: &Path) -> Result<Details> {
    let mut file = File::open(image)?;
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let ident = parse_ident::<AnyEndian>(&header[..16])?;
    let elf = FileHeader::parse_tail(ident, &header[16..])?;
    let offset = elf
        .e_shoff
        .checked_add(u64::from(elf.e_shentsize) * u64::from(elf.e_shnum))
        .context("Invalid ELF header")?;
    let end = file.metadata()?.len();
    ensure!(offset < end, "No embedded filesystem");
    let archive = FilesystemReader::from_reader_with_offset(BufReader::new(file), offset)?;
    let read = |name: &str, limit: u64| -> Option<Vec<u8>> {
        let mut path = Path::new("/").join(name);
        for _ in 0..5 {
            let node = archive.files().find(|node| node.fullpath == path)?;
            if let InnerNode::Symlink(target) = &node.inner {
                path = path.parent()?.join(&target.link);
                continue;
            }
            let InnerNode::File(file) = &node.inner else {
                return None;
            };
            if file.file_len() as u64 > limit {
                return None;
            }
            let mut data = Vec::new();
            archive
                .file(file)
                .reader_checked()
                .ok()?
                .take(limit)
                .read_to_end(&mut data)
                .ok()?;
            return Some(data);
        }
        None
    };
    let mut details = Details::default();
    let mut icons = vec![".DirIcon".to_owned()];
    for entry in archive
        .files()
        .filter(|e| e.fullpath.parent() == Some(Path::new("/")))
    {
        let Some(filename) = entry.fullpath.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if filename.ends_with(".png") {
            icons.push(filename.to_owned());
        }
        if !filename.ends_with(".desktop") || details.title.is_some() {
            continue;
        }
        let Some(data) = read(filename, 128 * 1024) else {
            continue;
        };
        let text = String::from_utf8_lossy(&data);
        // Never copy Exec, actions or other commands from the embedded launcher.
        for line in text
            .lines()
            .map(str::trim)
            .skip_while(|l| *l != "[Desktop Entry]")
            .skip(1)
            .take_while(|l| !l.starts_with('['))
        {
            if let Some(title) = line.strip_prefix("Name=").filter(|s| !s.is_empty()) {
                details.title = Some(title.to_owned());
            } else if let Some(version) = line
                .strip_prefix("X-AppImage-Version=")
                .or_else(|| line.strip_prefix("X-App-Version="))
            {
                // Plain Version= is the desktop entry specification, not the app version.
                details.version = version_value(version);
            } else if let Some(icon) = line.strip_prefix("Icon=") {
                icons.insert(0, format!("{}.png", icon.trim_end_matches(".png")));
            } else if let Some(categories) = line.strip_prefix("Categories=") {
                details.game = categories.split(';').any(|c| c == "Game");
            }
        }
    }
    if details.version.is_none() {
        details.version = archive
            .files()
            .filter_map(|node| node.fullpath.to_str())
            .filter(|p| {
                (p.starts_with("/usr/share/metainfo/") || p.starts_with("/usr/share/appdata/"))
                    && (p.ends_with(".metainfo.xml") || p.ends_with(".appdata.xml"))
            })
            .take(8)
            .find_map(|path| appstream_version(&read(path, 1024 * 1024)?));
    }
    if details.version.is_none() {
        details.version = ["/resources/app/package.json", "/package.json"]
            .iter()
            .find_map(|path| {
                let data = read(path, 256 * 1024)?;
                let manifest: serde_json::Value = serde_json::from_slice(&data).ok()?;
                version_value(manifest.get("version")?.as_str()?)
            });
    }
    details.icon = icons
        .iter()
        .take(8)
        .filter_map(|s| read(s, 4 * 1024 * 1024))
        .find(|data| data.starts_with(b"\x89PNG\r\n\x1a\n"));
    Ok(details)
}

fn data_home() -> Option<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/share"))
        })
}

fn value(s: &str) -> String {
    s.replace(char::is_control, " ").replace('\\', "\\\\")
}

fn exec(path: &str) -> String {
    let quoted = path
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    format!("\"{}\"", value(&quoted))
}

fn marker(image: &Path) -> String {
    format!(
        "X-Imgo-Target={}",
        hex::encode(Sha256::digest(image.as_os_str().as_encoded_bytes()))
    )
}

fn owned(entry: &Path, image: &Path) -> Result<bool> {
    if entry.is_symlink() || !entry.is_file() {
        return Ok(false);
    }
    let target = marker(image);
    Ok(fs::read_to_string(entry)?
        .lines()
        .any(|line| line == target))
}

fn write(path: &Path, data: &[u8], replace: bool) -> Result<()> {
    let dir = path.parent().context("Invalid menu entry path")?;
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

fn command(name: &str) -> Result<PathBuf> {
    Ok(env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("HOME must be an absolute path")?
        .join(".local/bin")
        .join(name))
}

fn linked(link: &Path, image: &Path) -> bool {
    fs::read_link(link).is_ok_and(|target| target == image)
}

pub fn sync(name: &str, image: &Path, filename: &str) -> Result<()> {
    access(image, Access::EXEC_OK | Access::READ_OK).with_context(|| {
        format!(
            "{} is not executable. Check the noexec mount option.",
            image.display()
        )
    })?;
    let link = command(name)?;
    let bin = link.parent().unwrap();
    let created = !linked(&link, image);
    if created {
        fs::create_dir_all(bin).with_context(|| format!("Could not create {}", bin.display()))?;
        symlink(image, &link).with_context(|| {
            format!(
                "Could not create command {}. Use --name to avoid name conflicts",
                link.display()
            )
        })?;
    }
    let result = (|| {
        ensure!(
            link.canonicalize()? == image,
            "Command {name} points to a different target"
        );
        let path = env::var_os("PATH").unwrap_or_default();
        let found = env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file() && access(p, Access::EXEC_OK).is_ok());
        if let Some(found) = found {
            ensure!(
                found.canonicalize()? == image,
                "Command {name} is already used by {}. Choose another name with --name.",
                found.display()
            );
        } else {
            ui::warning(&format!(
                "{} is not in PATH. Run {} directly.",
                bin.display(),
                link.display()
            ));
        }
        register(name, image, filename)
    })();
    if result.is_err() && created && linked(&link, image) {
        fs::remove_file(link)?;
    }
    result
}

fn register(name: &str, image: &Path, filename: &str) -> Result<()> {
    let home = data_home().context("Set XDG_DATA_HOME or HOME")?;
    let entry = home.join(format!("applications/imgo-{name}.desktop"));
    let replace = owned(&entry, image)?;
    ensure!(
        replace || (!entry.is_symlink() && !entry.try_exists()?),
        "Menu entry belongs to another application: {}",
        entry.display()
    );
    let path = image.to_str().context("Menu path must be UTF-8")?;
    ensure!(
        !path.contains(char::is_control),
        "Menu path contains control characters"
    );
    let details = details(image).unwrap_or_default();
    let fallback = filename
        .strip_suffix(".AppImage")
        .unwrap_or(name)
        .trim_end_matches("-x86_64")
        .trim_end_matches("-aarch64");
    let title = value(details.title.as_deref().unwrap_or(fallback));
    let category = if details.game { "Game" } else { "Utility" };
    let icon_path = home.join(format!("imgo/{name}.png"));
    let icon_value = value(icon_path.to_str().context("Icon path must be UTF-8")?);
    let old = if replace {
        fs::read_to_string(&entry)?
    } else {
        String::new()
    };
    let had_icon = old.lines().any(|line| line == format!("Icon={icon_value}"));
    let icon = if details.icon.is_some() {
        icon_value
    } else {
        "application-x-executable".to_owned()
    };
    let contents = format!(
        "[Desktop Entry]\nType=Application\nName={title}\nExec={}\nIcon={icon}\nTerminal=false\nCategories={category};\n{}\n",
        exec(path),
        marker(image)
    );
    let mut created_icon = false;
    if let Some(bytes) = details.icon {
        created_icon = !icon_path.try_exists()?;
        if created_icon || !had_icon || fs::read(&icon_path)? != bytes {
            write(&icon_path, &bytes, had_icon).context("Could not save the menu icon")?;
        }
    }
    if old != contents
        && let Err(error) = write(&entry, contents.as_bytes(), replace)
    {
        if created_icon {
            fs::remove_file(icon_path)?;
        }
        return Err(error).context("Could not save the menu entry");
    }
    ensure!(
        fs::read_to_string(&entry)? == contents,
        "Could not read the menu entry"
    );
    if had_icon && icon == "application-x-executable" && icon_path.is_file() {
        fs::remove_file(icon_path)?;
    }
    Ok(())
}

pub fn remove(name: &str, image: &Path) -> Result<()> {
    let link = command(name)?;
    if linked(&link, image) {
        fs::remove_file(link)?;
    }
    let Some(home) = data_home() else {
        return Ok(());
    };
    let entry = home.join(format!("applications/imgo-{name}.desktop"));
    if owned(&entry, image)? {
        let icon = home.join(format!("imgo/{name}.png"));
        let icon_line = format!("Icon={}", value(&icon.to_string_lossy()));
        if fs::read_to_string(&entry)?.lines().any(|l| l == icon_line) && icon.is_file() {
            fs::remove_file(icon)?;
        }
        fs::remove_file(&entry)?;
    }
    Ok(())
}
