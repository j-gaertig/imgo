use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    thread,
};

use backhand::{FilesystemWriter, NodeHeader};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn run(dir: &Path, args: &[&str], success: bool) -> String {
    answer(dir, args, "", success)
}

fn answer(dir: &Path, args: &[&str], input: &str, success: bool) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_imgo"))
        .current_dir(dir)
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env_remove("IMGO_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env("PATH", dir.join(".local/bin"))
        .env("XDG_DATA_HOME", dir.join("user data"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.success(), success, "{args:?}: {text}");
    assert!(!text.contains("panicked"), "{text}");
    assert!(
        !text.contains('\x1b'),
        "Unexpected control sequence in non-interactive output: {text}"
    );
    text
}

fn image(marker: u8) -> Vec<u8> {
    let mut bytes = vec![marker; 100_000];
    bytes[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\0AI\x02");
    bytes
}

fn with_metadata(desktop: &str, xml: Option<&str>) -> Vec<u8> {
    with_archive(|archive| {
        archive
            .push_file(desktop.as_bytes(), "/tool.desktop", NodeHeader::default())
            .unwrap();
        if let Some(xml) = xml {
            archive
                .push_dir_all("/usr/share/metainfo", NodeHeader::default())
                .unwrap();
            archive
                .push_file(
                    xml.as_bytes(),
                    "/usr/share/metainfo/tool.metainfo.xml",
                    NodeHeader::default(),
                )
                .unwrap();
        }
    })
}

fn with_archive<'a>(populate: impl FnOnce(&mut FilesystemWriter<'a, 'a, 'a>)) -> Vec<u8> {
    let mut header = image(0);
    header.truncate(64);
    header[20] = 1;
    header[40] = 64;
    let mut file = Cursor::new(header);
    let mut archive = FilesystemWriter::default();
    populate(&mut archive);
    archive.write_with_offset(&mut file, 64).unwrap();
    file.into_inner()
}

#[test]
fn svg_shortcuts_are_rasterized_and_follow_the_package_lifecycle() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "Tool.AppImage";
    let app = with_archive(|archive| {
        let desktop = "[Desktop Entry]\nName=Tool\nIcon=org.example.Tool\n";
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        archive
            .push_file(desktop.as_bytes(), "/tool.desktop", NodeHeader::default())
            .unwrap();
        archive
            .push_file(
                svg.as_bytes(),
                "/org.example.Tool.svg",
                NodeHeader::default(),
            )
            .unwrap();
    });
    fs::write(dir.join(file), app).unwrap();
    run(dir, &["install", file, "-y"], true);
    let icon = dir.join("user data/imgo/tool.png");
    let entry = dir.join("user data/applications/imgo-tool.desktop");
    assert!(
        fs::read_to_string(entry)
            .unwrap()
            .contains(&format!("Icon={}\n", icon.display()))
    );
    let png = resvg::tiny_skia::Pixmap::load_png(&icon).unwrap();
    assert_eq!(png.pixel(256, 256).unwrap().red(), 255);
    run(dir, &["uninstall", "tool", "-y"], true);
    assert!(!icon.exists());
}

#[test]
fn repair_restores_wayland_matching_without_changing_the_package() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "OpenWhispr.AppImage";
    let app = with_archive(|archive| {
        let desktop = "[Desktop Entry]\nName=OpenWhispr\nStartupWMClass=OpenWhispr\nExec=AppRun --no-sandbox %U\n\
                       [Desktop Action Settings]\nName=Control Panel\nStartupWMClass=Other\n";
        archive
            .push_file(
                desktop.as_bytes(),
                "/open-whispr.desktop",
                NodeHeader::default(),
            )
            .unwrap();
    });
    fs::write(dir.join(file), &app).unwrap();
    run(dir, &["install", file, "-y"], true);
    let entry = dir.join("user data/applications/imgo-openwhispr.desktop");
    let current = fs::read_to_string(&entry).unwrap();
    assert!(current.contains("\nName=OpenWhispr\n"));
    assert!(current.contains("\nStartupWMClass=open-whispr\n"));
    assert!(!current.contains("AppRun") && !current.contains("Control Panel"));

    let old = current.replace("StartupWMClass=open-whispr\n", "");
    fs::write(&entry, &old).unwrap();
    fs::remove_file(dir.join(file)).unwrap();
    let link = dir.join(".local/bin/openwhispr");
    fs::remove_file(&link).unwrap();
    let package = dir.join("Documents/imgo/openwhispr");
    let meta = fs::read(package.join("metadata.json")).unwrap();
    run(dir, &["repair", "openwhispr"], true);
    assert_eq!(fs::read_to_string(&entry).unwrap(), current);
    assert_eq!(fs::read(&link).unwrap(), app);
    assert_eq!(fs::read(package.join("metadata.json")).unwrap(), meta);

    fs::write(&entry, &old).unwrap();
    fs::write(&link, image(1)).unwrap();
    assert!(run(dir, &["repair"], false).contains("SHA-256"));
    assert_eq!(fs::read_to_string(&entry).unwrap(), old);
}

#[test]
fn distinct_window_classes_survive_and_stale_autostart_is_only_reported() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "Tool.AppImage";
    let entry = dir.join("user data/applications/imgo-tool.desktop");
    let startup = dir.join(".config/autostart/tool.desktop");
    fs::create_dir_all(startup.parent().unwrap()).unwrap();
    let stale = format!(
        "[Desktop Entry]\nExec=\"{}/Old Tool.AppImage\" --background\nNoDisplay=true\n",
        dir.display()
    );
    fs::write(&startup, &stale).unwrap();
    fs::write(
        dir.join(file),
        with_metadata(
            "[Desktop Entry]\nName=Tool\nStartupWMClass=Tool Window\n",
            None,
        ),
    )
    .unwrap();
    let output = run(dir, &["install", file, "-y"], true);
    assert!(output.contains("Old Tool.AppImage") && output.contains("autostart"));
    assert!(
        fs::read_to_string(&entry)
            .unwrap()
            .contains("\nStartupWMClass=Tool Window\n")
    );
    assert_eq!(fs::read_to_string(&startup).unwrap(), stale);

    fs::write(
        dir.join(file),
        with_metadata("[Desktop Entry]\nName=New Tool\n", None),
    )
    .unwrap();
    fs::write(&startup, format!("{stale}Hidden=true\n")).unwrap();
    let output = run(dir, &["update", file, "-y"], true);
    assert!(!output.contains("Warning"));
    assert!(
        fs::read_to_string(&entry)
            .unwrap()
            .contains("\nStartupWMClass=tool\n")
    );
    fs::write(&startup, stale.replace("Old Tool.AppImage", file)).unwrap();
    assert_eq!(run(dir, &["repair", "-q"], true), "");
    run(dir, &["uninstall", "tool", "-y"], true);
    assert_eq!(
        fs::read_to_string(&startup).unwrap(),
        stale.replace("Old Tool.AppImage", file)
    );
}

#[test]
fn yaml_defaults_and_embedded_versions_work_without_executing_the_app() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let config = dir.join(".config/imgo/config.yaml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        "install_dir: ~/Apps\nprerelease: true\nprogress: false\n",
    )
    .unwrap();
    let source = dir.join("Tool.AppImage");
    let desktop = "[Desktop Entry]\nName=Tool\nVersion=1.0\n";
    fs::write(
        &source,
        with_metadata(&format!("{desktop}X-AppImage-Version=3.2.1\n"), None),
    )
    .unwrap();
    run(dir, &["install", "Tool.AppImage", "-y"], true);
    let meta = dir.join("Apps/tool/metadata.json");
    let old = fs::read(&meta).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&old).unwrap()["version"],
        "3.2.1"
    );
    let xml = r#"<component><releases><release version="4.2.0"/><release version="3.0"/></releases></component>"#;
    fs::write(&source, with_metadata(desktop, Some(xml))).unwrap();
    let check = run(dir, &["update", "tool", "Tool.AppImage", "--check"], true);
    assert!(
        check.contains("3.2.1") && check.contains("4.2.0") && check.contains("sha256:"),
        "{check}"
    );
    assert!(!check.contains("[Y/n]"));
    assert_eq!(fs::read(&meta).unwrap(), old);
    run(dir, &["update", "tool", "Tool.AppImage"], true);
    assert_eq!(fs::read(&meta).unwrap(), old);
    answer(dir, &["update", "tool", "Tool.AppImage"], "y\n", true);
    assert!(run(dir, &["list"], true).contains("4.2.0"));
    assert!(!run(dir, &["list", "--root", "Elsewhere"], true).contains("4.2.0"));
    fs::write(&config, "prereleaze: true\n").unwrap();
    assert!(run(dir, &["list"], false).contains("prereleaze"));
}

#[test]
fn install_and_uninstall_require_confirmation_even_when_quiet() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let source = "Tool-2.0.AppImage";
    let package = dir.join("Documents/imgo/tool");
    let entry = dir.join("user data/applications/imgo-tool.desktop");
    let link = dir.join(".local/bin/tool");
    fs::write(dir.join(source), image(1)).unwrap();

    for input in ["n\n", "?\n", ""] {
        let output = answer(dir, &["install", source, "-q"], input, true);
        assert_eq!(output.matches("[Y/n]").count(), 1);
        assert!(output.contains("2.0") && output.contains("Cancelled"));
        assert!(!package.exists() && !entry.exists() && !link.is_symlink());
    }
    let output = answer(dir, &["install", source], "\n", true);
    assert!(output.contains("Installed"));
    fs::write(package.join("notes"), "extra").unwrap();
    for input in ["N\n", " \n", ""] {
        let output = answer(dir, &["uninstall", "tool", "--quiet"], input, true);
        assert_eq!(output.matches("[Y/n]").count(), 1);
        assert!(output.contains(package.to_str().unwrap()) && output.contains("Cancelled"));
        assert!(entry.is_file() && link.is_symlink() && package.join("notes").exists());
    }
    answer(dir, &["uninstall", "tool"], "\n", true);
    assert!(!package.exists() && !entry.exists() && !link.is_symlink());
    assert_eq!(run(dir, &["install", source, "-qy"], true), "");
    assert_eq!(
        run(dir, &["uninstall", "tool", "--yes", "--quiet"], true),
        ""
    );
    assert!(!package.exists());
    assert_eq!(fs::read(dir.join(source)).unwrap(), image(1));
}

#[test]
fn automatic_shortcuts_survive_updates_and_are_removed_on_uninstall() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "Editor.AppImage";
    let entry = dir.join("user data/applications/imgo-editor.desktop");
    fs::write(dir.join(file), image(1)).unwrap();
    let root = "Apps with spaces";
    run(dir, &["--root", root, "install", file, "-y"], true);
    let link = dir.join(".local/bin/editor");
    let desktop = fs::read_to_string(&entry).unwrap();
    let target = dir
        .join(root)
        .join("editor/editor.AppImage")
        .canonicalize()
        .unwrap();
    assert!(desktop.contains(&format!("Exec=\"{}\"\n", target.display())));
    assert!(desktop.contains("\nName=Editor\n"));
    assert_eq!(link.canonicalize().unwrap(), target);
    assert!(
        run(dir, &["--root", root, "list", "--paths"], true).contains(target.to_str().unwrap())
    );
    fs::remove_file(&link).unwrap();
    fs::remove_file(&entry).unwrap();
    assert_eq!(run(dir, &["--root", root, "update", "--quiet"], true), "");
    assert!(!link.is_symlink() && !entry.exists());
    fs::write(dir.join(file), image(2)).unwrap();
    run(dir, &["--root", root, "update", file, "-y"], true);
    assert_eq!(link.canonicalize().unwrap(), target);
    assert_eq!(fs::read_to_string(&entry).unwrap(), desktop);
    assert_eq!(fs::read(&target).unwrap(), image(2));
    run(dir, &["install", file, "-y"], false);
    assert!(!dir.join("Documents/imgo/editor").exists());
    assert_eq!(link.canonicalize().unwrap(), target);
    run(dir, &["--root", root, "uninstall", "editor", "-y"], true);
    assert!(!entry.exists());
    assert!(!link.is_symlink());
    assert!(!target.parent().unwrap().exists());
}

#[test]
fn conflicting_menu_entry_rolls_back_and_foreign_commands_are_preserved() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let entry = dir.join("user data/applications/imgo-tool.desktop");
    let link = dir.join(".local/bin/tool");
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    fs::write(&entry, "foreign").unwrap();
    fs::write(dir.join("Tool.AppImage"), image(1)).unwrap();
    run(dir, &["install", "Tool.AppImage", "-y"], false);
    assert!(!link.is_symlink());
    assert!(!dir.join("Documents/imgo/tool").exists());
    assert_eq!(fs::read_to_string(&entry).unwrap(), "foreign");
    fs::remove_file(&entry).unwrap();
    run(dir, &["install", "Tool.AppImage", "-y"], true);
    fs::remove_file(&link).unwrap();
    fs::write(&link, "keep").unwrap();
    fs::write(dir.join("Tool.AppImage"), image(2)).unwrap();
    run(dir, &["update", "tool", "Tool.AppImage", "--yes"], false);
    assert_eq!(
        fs::read(dir.join("Documents/imgo/tool/tool.AppImage")).unwrap(),
        image(1)
    );
    run(dir, &["uninstall", "tool", "-y"], true);
    assert_eq!(fs::read_to_string(link).unwrap(), "keep");
    assert!(!entry.exists());
}

fn server(responses: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest", listener.local_addr().unwrap());
    thread::spawn(move || {
        for (index, body) in responses.iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&stream);
            let mut line = String::new();
            while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"Editor-{}.0.AppImage\"\r\nConnection: close\r\n\r\n", body.len(), index + 1).unwrap();
            stream.write_all(body).unwrap();
        }
    });
    url
}

#[test]
fn interrupted_http_resumes_and_revalidates_before_reusing_a_cancelled_install() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let body = image(1);
        for request in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            match request {
                0 => {
                    write!(stream, "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Disposition: attachment; filename=\"Tool.AppImage\"\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n").unwrap();
                    stream.write_all(&body[..20000]).unwrap();
                }
                1 => {
                    assert!(headers.contains("range: bytes=20000-"), "{headers}");
                    assert!(headers.contains("if-range: \"v1\""));
                    write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 20000-99999/100000\r\nContent-Length: 80000\r\nConnection: close\r\n\r\n").unwrap();
                    stream.write_all(&body[20000..]).unwrap();
                }
                _ => {
                    assert!(headers.contains("if-none-match: \"v1\""));
                    write!(
                        stream,
                        "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                }
            }
        }
    });
    run(dir, &["install", &url, "-y"], false);
    assert!(answer(dir, &["install", &url], "n\n", true).contains("Cancelled"));
    let installed = dir.join("Documents/imgo/tool/tool.AppImage");
    assert!(!installed.exists());
    run(dir, &["install", &url, "-y"], true);
    assert_eq!(fs::read(installed).unwrap(), image(1));
    server.join().unwrap();
}

#[test]
fn changed_content_replaces_a_partial_and_a_damaged_cache_is_not_installed() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/Tool.AppImage", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for request in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase();
            assert_eq!(headers.contains("range: bytes=20000-"), request == 1);
            assert!(!headers.contains("if-none-match"));
            let version = if request == 0 { 1 } else { 2 };
            write!(stream, "HTTP/1.1 200 OK\r\nETag: \"v{version}\"\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n").unwrap();
            let len = if request == 0 { 20000 } else { 100000 };
            stream.write_all(&image(version)[..len]).unwrap();
        }
    });
    run(dir, &["install", &url, "-y"], false);
    run(dir, &["install", &url, "-y"], true);
    let installed = dir.join("Documents/imgo/tool/tool.AppImage");
    assert_eq!(fs::read(&installed).unwrap(), image(2));
    run(dir, &["uninstall", "tool", "-y"], true);
    let cache = dir.join(format!("imgo-{}", rustix::process::geteuid().as_raw()));
    assert_eq!(
        cache.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    let cached = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().unwrap() == "part")
        .unwrap();
    fs::write(cached, image(3)).unwrap();
    run(dir, &["install", &url, "-y"], true);
    assert_eq!(fs::read(installed).unwrap(), image(2));
    server.join().unwrap();
}

#[test]
fn completed_install_retry_does_not_need_another_download() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let url = server(vec![image(1)]);
    answer(dir, &["install", &url], "n\n", true);
    run(dir, &["install", &url, "-y"], true);
    assert_eq!(
        fs::read(dir.join("Documents/imgo/editor/editor.AppImage")).unwrap(),
        image(1)
    );
}

#[test]
fn private_releases_use_gh_for_metadata_assets_and_checksums() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let gh = dir.join(".local/bin/gh");
    fs::create_dir_all(gh.parent().unwrap()).unwrap();
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
[ "$1 $2 $3 $4" = 'api --hostname github.com -H' ]
case "$5 $6" in
    'Accept: application/vnd.github+json repos/org/tool/releases?per_page=30&page=1')
        /bin/cat releases.json ;;
    'Accept: application/octet-stream repos/org/tool/releases/assets/42')
        if [ -f interrupted ]; then
            /bin/head -c 30000 app
            exit 1
        elif [ "$#" = 9 ]; then
            [ "$7 $8 $9" = '--include -H Range: bytes=30000-' ]
            printf 'HTTP/2.0 206 Partial Content\r\nContent-Range: bytes 30000-99999/100000\r\n\r\n'
            /bin/tail -c +30001 app
        else
            [ ! -f require_resume ]
            /bin/cat app
        fi
        [ ! -f failed ] ;;
    'Accept: application/octet-stream repos/org/tool/releases/assets/43')
        /bin/cat checksum ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(gh, fs::Permissions::from_mode(0o755)).unwrap();
    let release = |version: &str, marker: u8| {
        let bytes = image(marker);
        let hash = hex::encode(Sha256::digest(&bytes));
        let json = serde_json::json!([{
            "tag_name": version, "prerelease": false, "assets": [
                {"id":42, "name":"Tool.AppImage", "size":bytes.len(), "browser_download_url":"https://example.invalid/app",
                 "digest": format!("sha256:{hash}")},
                {"id":43, "name":"Tool.AppImage.sha256", "browser_download_url":"https://example.invalid/checksum"}
            ]
        }]);
        fs::write(dir.join("releases.json"), json.to_string()).unwrap();
        fs::write(dir.join("app"), bytes).unwrap();
        fs::write(dir.join("checksum"), hash).unwrap();
    };
    release("v1", 1);
    assert!(run(dir, &["list", "--versions", "org/tool"], true).contains("Tool.AppImage"));
    fs::write(dir.join("interrupted"), "").unwrap();
    run(dir, &["install", "org/tool", "-y"], false);
    fs::remove_file(dir.join("interrupted")).unwrap();
    fs::write(dir.join("require_resume"), "").unwrap();
    run(dir, &["install", "https://github.com/org/tool", "-y"], true);
    run(dir, &["uninstall", "tool", "-y"], true);
    fs::write(dir.join("failed"), "").unwrap();
    run(dir, &["install", "org/tool", "-y"], true);
    fs::remove_file(dir.join("require_resume")).unwrap();
    let info = run(dir, &["info", "tool"], true);
    assert!(info.contains("GitHub SHA-256") && info.contains("Checksum file"));
    let installed = dir.join("Documents/imgo/tool/tool.AppImage");
    release("v2", 2);
    fs::write(dir.join("failed"), "").unwrap();
    assert!(run(dir, &["update", "tool", "-y"], false).contains("gh api failed"));
    assert_eq!(fs::read(&installed).unwrap(), image(1));
    fs::remove_file(dir.join("failed")).unwrap();
    run(dir, &["update", "--all", "-y"], true);
    assert_eq!(fs::read(installed).unwrap(), image(2));
    fs::write(dir.join("checksum"), "0".repeat(64)).unwrap();
    assert!(run(dir, &["update", "tool", "--check"], false).contains("checksum file"));
}

#[test]
fn unchanged_direct_link_skips_download_but_repairs_damaged_file() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/Tool.AppImage", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for conditional in [false, true, true, true] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert_eq!(
                headers
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case("If-None-Match: \"v1\"")),
                conditional
            );
            if conditional {
                write!(
                    stream,
                    "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            } else {
                let body = image(1);
                write!(stream, "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(&body).unwrap();
            }
        }
    });
    run(dir, &["install", &url, "-y"], true);
    assert!(run(dir, &["update"], true).contains("Up to date"));
    let installed = dir.join("Documents/imgo/tool/tool.AppImage");
    fs::write(&installed, image(2)).unwrap();
    assert_eq!(run(dir, &["update", "-qy"], true), "");
    assert_eq!(fs::read(installed).unwrap(), image(1));
    server.join().unwrap();
}

#[test]
fn file_lifecycle_preserves_path_and_user_data() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let first = "My-Editor-v1.2.3-linux-x86_64.AppImage";
    let second = "New Name-2.0.AppImage";
    fs::write(dir.join(first), image(1)).unwrap();
    fs::write(dir.join(second), image(2)).unwrap();
    run(dir, &["install", first, "-y"], true);
    let package = dir.join("Documents/imgo/my-editor");
    let installed = package.join("my-editor.AppImage");
    assert_ne!(
        fs::metadata(&installed).unwrap().permissions().mode() & 0o100,
        0
    );
    assert!(run(dir, &["list"], true).contains("1.2.3"));
    run(dir, &["install", second, "--name", "my-editor"], false);
    run(dir, &["update", "my-editor", second, "-y"], true);
    assert_eq!(fs::read(&installed).unwrap(), image(2));
    let meta: Value =
        serde_json::from_slice(&fs::read(package.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(meta["version"], "2.0");
    assert_eq!(meta["filename"], second);
    assert!(run(dir, &["list", "--versions", "my-editor"], true).contains("2.0"));
    let info: Value =
        serde_json::from_str(&run(dir, &["info", "my-editor", "--json"], true)).unwrap();
    assert_eq!(info, meta);
    fs::write(&installed, image(3)).unwrap();
    run(dir, &["update", "my-editor", second, "-y"], true);
    assert_eq!(fs::read(&installed).unwrap(), image(2));
    fs::create_dir(package.join("data")).unwrap();
    fs::write(package.join("data/notes"), "package data").unwrap();
    std::os::unix::fs::symlink(dir, package.join("outside")).unwrap();
    run(dir, &["uninstall", "my-editor", "-y"], true);
    assert!(!package.exists());
    assert_eq!(fs::read(dir.join(first)).unwrap(), image(1));
    assert_eq!(fs::read(dir.join(second)).unwrap(), image(2));
}

#[test]
fn failed_checks_never_replace_the_installed_pair() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "Demo.AppImage";
    fs::write(dir.join(file), image(1)).unwrap();
    let hash = hex::encode(Sha256::digest(image(1)));
    run(dir, &["install", file, "--name", "../outside"], false);
    run(dir, &["install", file, "--sha256", &hash, "-y"], true);
    let json = dir.join("Documents/imgo/demo/metadata.json");
    let metadata = fs::read(&json).unwrap();
    fs::write(dir.join(file), image(2)).unwrap();
    assert!(run(dir, &["update", "demo", file], false).contains("SHA-256"));
    fs::write(dir.join(file), "<html>invalid</html>".repeat(10)).unwrap();
    assert!(run(dir, &["update", "demo", file], false).contains("Not an AppImage"));
    assert_eq!(fs::read(&json).unwrap(), metadata);
    assert_eq!(
        fs::read(dir.join("Documents/imgo/demo/demo.AppImage")).unwrap(),
        image(1)
    );
    let new_hash = hex::encode(Sha256::digest(image(2)));
    fs::write(dir.join(file), image(2)).unwrap();
    fs::write(
        dir.join("SHA256SUMS"),
        format!("{hash}  other\n{new_hash} *{file}\n"),
    )
    .unwrap();
    run(
        dir,
        &["update", "demo", file, "--checksum", "SHA256SUMS", "-y"],
        true,
    );
    assert_eq!(
        fs::read(dir.join("Documents/imgo/demo/demo.AppImage")).unwrap(),
        image(2)
    );
}

#[test]
fn bulk_update_uses_saved_links_and_continues_after_failure() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let bad = server(vec![image(1), b"not an AppImage".to_vec()]);
    let good = server(vec![image(1), image(2)]);
    run(dir, &["install", &bad, "--name", "broken", "-y"], true);
    run(dir, &["install", &good, "-y"], true);
    fs::write(dir.join("Local.AppImage"), image(1)).unwrap();
    run(dir, &["install", "Local.AppImage", "-y"], true);
    fs::write(dir.join("Local.AppImage"), image(3)).unwrap();
    assert!(run(dir, &["update", "--all", "--tag", "v1"], false).contains("--tag"));
    let output = answer(dir, &["update"], "y\n", false);
    assert!(output.contains("Failed updates: 1"));
    assert!(output.contains("editor 2.0"));
    for (name, marker) in [("broken", 1), ("editor", 2), ("local", 1)] {
        let path = dir.join(format!("Documents/imgo/{name}/{name}.AppImage"));
        assert_eq!(fs::read(path).unwrap(), image(marker));
    }
}

#[test]
fn one_confirmation_covers_all_changes_and_no_rejects_the_entire_batch() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    for name in ["alpha", "beta"] {
        let url = server(vec![image(1), image(2), image(3)]);
        run(dir, &["install", &url, "--name", name, "-y"], true);
    }
    fs::write(dir.join("Local.AppImage"), image(1)).unwrap();
    run(dir, &["install", "Local.AppImage", "-y"], true);
    fs::write(dir.join("Local.AppImage"), image(3)).unwrap();
    for (input, expected) in [("n\n", 1), ("\n", 3)] {
        let text = answer(dir, &["update", "--all"], input, true);
        assert_eq!(text.matches("[Y/n]").count(), 1, "{text}");
        let preview = text.split("[Y/n]").next().unwrap();
        assert!(preview.contains("sha256:") && preview.contains(" -> "));
        assert!(!preview.contains("local"));
        assert_eq!(
            fs::read(dir.join("Documents/imgo/local/local.AppImage")).unwrap(),
            image(1)
        );
        for name in ["alpha", "beta"] {
            assert!(preview.contains(name));
            let path = dir.join(format!("Documents/imgo/{name}/{name}.AppImage"));
            assert_eq!(fs::read(path).unwrap(), image(expected));
        }
        assert_eq!(fs::read_dir(dir.join("Documents/imgo")).unwrap().count(), 3);
    }
}

#[test]
fn local_imports_never_reuse_a_path_even_from_old_metadata() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let file = "Editor.AppImage";
    let original = dir.join(file);
    let package = dir.join("Documents/imgo/editor");
    let json = package.join("metadata.json");
    let installed = package.join("editor.AppImage");
    fs::write(&original, image(1)).unwrap();
    run(dir, &["install", file, "-y"], true);
    let mut meta: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    assert_eq!(meta["source"], serde_json::json!({"type":"file"}));
    meta["source"]["path"] = serde_json::json!(original);
    fs::write(&json, serde_json::to_vec(&meta).unwrap()).unwrap();
    fs::write(&original, image(2)).unwrap();
    fs::write(&installed, image(3)).unwrap();
    for args in [
        &["update", "-y"][..],
        &["update", "--all", "-y"],
        &["update", "--all", "--check"],
    ] {
        let text = run(dir, args, true);
        assert!(
            !text.contains("editor") && !text.contains("[Y/n]"),
            "{text}"
        );
        assert_eq!(fs::read(&installed).unwrap(), image(3));
    }
    assert!(run(dir, &["update", "editor"], false).contains("imgo update editor FILE"));
    assert!(!run(dir, &["info", "editor", "--json"], true).contains("path"));
    run(dir, &["update", "editor", file, "-y"], true);
    assert_eq!(fs::read(&installed).unwrap(), image(2));
    assert!(!fs::read_to_string(json).unwrap().contains("path"));
}
