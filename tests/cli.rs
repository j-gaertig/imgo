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
    let mut header = image(0);
    header.truncate(64);
    header[20] = 1;
    header[40] = 64;
    let mut file = Cursor::new(header);
    let mut archive = FilesystemWriter::default();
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
    archive.write_with_offset(&mut file, 64).unwrap();
    file.into_inner()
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
fn unchanged_direct_link_skips_download_but_repairs_damaged_file() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let dir = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/Tool.AppImage", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for conditional in [false, true, true, false] {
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
