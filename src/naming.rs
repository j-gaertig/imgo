use std::sync::LazyLock;

use anyhow::{Result, ensure};
use regex::Regex;

static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[-_. ])v?(\d+(?:\.\d+)+(?:[-.]?(?:alpha|beta|rc|pre|dev|nightly)[-.\d]*)?)",
    )
    .unwrap()
});
static ARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[-_. ])(x86_64|x86-64|amd64|x64|i[3-6]86|x86|aarch64|arm64|armv[67]l?|armhf|arm|riscv64|ppc64le|s390x)(?:$|[-_. ])").unwrap()
});

pub fn architecture(filename: &str) -> Option<&'static str> {
    let found = ARCH.captures(filename)?;
    Some(match found[1].to_ascii_lowercase().as_str() {
        "x86_64" | "x86-64" | "amd64" | "x64" => "x86_64",
        "x86" | "i386" | "i486" | "i586" | "i686" => "x86",
        "aarch64" | "arm64" => "aarch64",
        "riscv64" => "riscv64",
        "ppc64le" => "powerpc64",
        "s390x" => "s390x",
        _ => "arm",
    })
}

pub fn version(filename: &str) -> Option<String> {
    Some(VERSION.captures(filename)?[1].to_owned())
}

pub fn infer_name(filename: &str) -> Result<String> {
    let lower = filename.to_ascii_lowercase();
    let stem = lower.trim_end_matches(".appimage");
    let mut end = stem.len();
    for pattern in [&*VERSION, &*ARCH] {
        if let Some(m) = pattern.find(stem) {
            end = end.min(m.start());
        }
    }
    let prefix = &stem[..end];
    let name = ["-linux", "_linux", ".linux"]
        .iter()
        .find_map(|suffix| prefix.strip_suffix(suffix))
        .unwrap_or(prefix)
        .replace(' ', "-");
    validate_name(&name)?;
    Ok(name)
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            && name.len() <= 200,
        "Invalid package name {name:?}. Use --name with a name like 'my-app'."
    );
    Ok(())
}
