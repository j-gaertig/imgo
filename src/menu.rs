use std::{
    env,
    fs::{self, File},
    io::{BufReader, Read, Write},
    os::unix::fs::{FileExt, symlink},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use backhand::{FilesystemReader, InnerNode};
use dwarfs::{Archive, AsChunks, InodeKind, positioned_io::Slice};
use elf::{
    endian::AnyEndian,
    file::{FileHeader, parse_ident},
};
use resvg::{tiny_skia, usvg};
use rustix::fs::{Access, access};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{naming, ui};

#[derive(Default)]
struct Details {
    title: Option<String>,
    desktop_id: Option<String>,
    wm_class: Option<String>,
    version: Option<String>,
    icon: Option<Vec<u8>>,
    game: bool,
}

impl Details {
    fn window_class(&self) -> Option<&str> {
        // COSMIC also matches Name. When it already covers the X11 class,
        // use the free slot for the Wayland app ID without changing pinned IDs.
        let class = self.wm_class.as_deref();
        let id = self.desktop_id.as_deref();
        if let (Some(class), Some(title)) = (class, &self.title)
            && title.eq_ignore_ascii_case(class)
        {
            return id.or(Some(class));
        }
        class.or(id)
    }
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
    let mut magic = [0; 6];
    file.read_exact_at(&mut magic, offset)?;
    if &magic == b"DWARFS" {
        return dwarfs_details(Slice::new(file, offset, Some(end - offset)));
    }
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
    let paths = archive.files().filter_map(|entry| entry.fullpath.to_str());
    Ok(parse_details(paths, read))
}

fn dwarfs_details(file: Slice<File>) -> Result<Details> {
    let mut config = dwarfs::archive::Config::default();
    config.block_cache_size_limit(128 * 1024 * 1024);
    let (index, mut archive) = Archive::new_with_config(file, &config)?;
    let mut paths = Vec::new();
    for dir in ["/", "/usr/share/metainfo/", "/usr/share/appdata/"] {
        let Some(folder) = index
            .get_path(dir.split('/').filter(|s| !s.is_empty()))
            .and_then(|n| n.as_dir())
        else {
            continue;
        };
        paths.extend(folder.entries().map(|e| format!("{dir}{}", e.name())));
    }
    let read = |name: &str, limit: u64| {
        let mut path = Path::new("/").join(name);
        for _ in 0..5 {
            let node = index.get_path(
                path.to_str()?
                    .split('/')
                    .filter(|s| !s.is_empty() && *s != "."),
            )?;
            match node.classify() {
                InodeKind::Symlink(link) => path = path.parent()?.join(link.target()),
                InodeKind::File(file) if file.as_chunks().total_size() <= limit => {
                    return file.read_to_vec(&mut archive).ok();
                }
                _ => return None,
            }
        }
        None
    };
    Ok(parse_details(paths.iter().map(String::as_str), read))
}

fn icon_png(data: Vec<u8>) -> Option<Vec<u8>> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(data);
    }
    // Rasterize untrusted SVGs without resolving external files or nested images.
    let mut resolvers = usvg::Resolvers::default();
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    resolvers.image_href.resolve_data = Box::new(|_, _, _, _| None);
    let tree = usvg::Tree::from_str(
        std::str::from_utf8(&data).ok()?,
        &usvg::Options::default(),
        &resolvers,
    )
    .ok()?;
    let size = tree.size();
    let scale = 512.0 / size.width().max(size.height());
    let mut pixels = tiny_skia::Pixmap::new(512, 512)?;
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
        (512.0 - size.width() * scale) / 2.0,
        (512.0 - size.height() * scale) / 2.0,
    );
    resvg::render(&tree, transform, &mut pixels.as_mut());
    if pixels.pixels().iter().all(|p| p.alpha() == 0) {
        return None;
    }
    pixels.encode_png().ok()
}

fn desktop_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .skip_while(|l| *l != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
}

fn parse_details<'a>(
    paths: impl Iterator<Item = &'a str>,
    mut read: impl FnMut(&str, u64) -> Option<Vec<u8>>,
) -> Details {
    let mut details = Details::default();
    let mut icons = vec![".DirIcon".to_owned()];
    let mut metainfo = Vec::new();
    for path in paths {
        if (path.starts_with("/usr/share/metainfo/") || path.starts_with("/usr/share/appdata/"))
            && (path.ends_with(".metainfo.xml") || path.ends_with(".appdata.xml"))
            && metainfo.len() < 8
        {
            metainfo.push(path);
        }
        let Some(filename) = path.strip_prefix('/').filter(|s| !s.contains('/')) else {
            continue;
        };
        if (filename.ends_with(".png") || filename.ends_with(".svg")) && icons.len() < 8 {
            icons.push(filename.to_owned());
        }
        let Some(id) = filename.strip_suffix(".desktop") else {
            continue;
        };
        if details.title.is_some() {
            continue;
        }
        let Some(data) = read(filename, 128 * 1024) else {
            continue;
        };
        let text = String::from_utf8_lossy(&data);
        details.desktop_id = naming::validate_name(id).is_ok().then(|| id.to_owned());
        details.wm_class = None;
        // Never copy Exec, actions or other commands from the embedded launcher.
        for line in desktop_lines(&text) {
            if let Some(title) = line.strip_prefix("Name=").filter(|s| !s.is_empty()) {
                details.title = Some(title.to_owned());
            } else if let Some(class) = line.strip_prefix("StartupWMClass=").map(str::trim)
                && !class.is_empty()
                && class.len() <= 255
                && !class.contains(char::is_control)
            {
                details.wm_class = Some(class.to_owned());
            } else if let Some(version) = line
                .strip_prefix("X-AppImage-Version=")
                .or_else(|| line.strip_prefix("X-App-Version="))
            {
                // Plain Version= is the desktop entry specification, not the app version.
                details.version = version_value(version);
            } else if let Some(icon) = line.strip_prefix("Icon=") {
                if icon.ends_with(".png") || icon.ends_with(".svg") {
                    icons.insert(0, icon.to_owned());
                } else {
                    icons.insert(0, format!("{icon}.svg"));
                    icons.insert(0, format!("{icon}.png"));
                }
            } else if let Some(categories) = line.strip_prefix("Categories=") {
                details.game = categories.split(';').any(|c| c == "Game");
            }
        }
    }
    if details.version.is_none() {
        details.version = metainfo
            .into_iter()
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
        .find_map(icon_png);
    details
}

fn xdg_home(var: &str, fallback: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
}

// Autostart belongs to the app or the user. Only diagnose simple, stale paths.
fn check_autostart(id: &str, name: &str) {
    let Some(home) = xdg_home("XDG_CONFIG_HOME", ".config") else {
        return;
    };
    let entry = home.join(format!("autostart/{id}.desktop"));
    if entry.is_symlink() || !entry.is_file() {
        return;
    }
    let Ok(text) = fs::read_to_string(&entry) else {
        return;
    };
    let mut command = None;
    for line in desktop_lines(&text) {
        if matches!(line, "Hidden=true" | "X-GNOME-Autostart-enabled=false") {
            return;
        }
        if let Some(exec) = line.strip_prefix("Exec=") {
            command = if let Some(quoted) = exec.strip_prefix('"') {
                quoted.split_once('"').map(|(path, _)| path)
            } else {
                exec.split_ascii_whitespace().next()
            };
        }
    }
    if let Some(path) = command
        && path.ends_with(".AppImage")
        && !path.contains(['\\', '%'])
        && Path::new(path).is_absolute()
        && matches!(Path::new(path).try_exists(), Ok(false))
    {
        ui::warning(&format!(
            "{name}: {} still points to missing {path}. Launch the app once or update its autostart settings.",
            entry.display()
        ));
    }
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
    let home = xdg_home("XDG_DATA_HOME", ".local/share").context("Set XDG_DATA_HOME or HOME")?;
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
    let window_class = details
        .window_class()
        .map(|class| format!("StartupWMClass={}\n", value(class)))
        .unwrap_or_default();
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
        "[Desktop Entry]\nType=Application\nName={title}\nExec={}\nIcon={icon}\n{window_class}Terminal=false\nCategories={category};\n{}\n",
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
    if let Some(id) = &details.desktop_id {
        check_autostart(id, name);
    }
    Ok(())
}

pub fn remove(name: &str, image: &Path) -> Result<()> {
    let link = command(name)?;
    if linked(&link, image) {
        fs::remove_file(link)?;
    }
    let Some(home) = xdg_home("XDG_DATA_HOME", ".local/share") else {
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
