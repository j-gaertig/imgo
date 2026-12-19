# imgo

Install AppImages from GitHub, GitLab, URLs or local files. Updates keep your paths and shortcuts intact.

## Usage
- `imgo install AppImage/appimagetool` installs an app from GitHub.
- `imgo list` shows installed apps and versions.
- `imgo update` lets you review updates before installing them.
- `imgo repair` refreshes menu entries, icons and commands for all installed apps.
- `imgo uninstall appimagetool` removes the app and its shortcuts.
- `imgo help` lists all commands.

### Desktop integration
If an app appears in search but has no dock icon, run `imgo repair` after upgrading
imgo, then reopen the app. Use `imgo repair NAME` for just one app. Repair checks
the installed files against their saved SHA-256 hashes and works offline, including
for local installs. It does not run the apps or change their versions.

Autostart is managed by the app or your desktop. If a matching autostart entry
still points to a missing AppImage, imgo warns you but leaves the entry alone.
Launch the app once from its new shortcut or update its autostart settings.

### Retrying downloads
Repeat the same install or update command after an interruption. imgo keeps downloads
in a private `/tmp/imgo-<uid>` directory (or under `$TMPDIR` if set). It resumes partial
downloads when the server supports byte ranges and a strong ETag or SHA-256 identifies
the file. Otherwise it starts over.

imgo verifies completed downloads before reuse. It still checks release metadata and
revalidates direct links with ETags. For links without a validator, only install retries
within 15 minutes reuse the cached file. Updates check those links again.
The cache is disposable and may be cleared by the system, for example at reboot.

### Private GitHub repositories
Install the [GitHub CLI](https://cli.github.com/) and run `gh auth login` for `github.com`
with an account that can read the repository's releases. Use the same commands as for public repositories:
```sh
imgo list --versions owner/repo
imgo install owner/repo
imgo update repo
```
imgo checks access by requesting releases through `gh api`. It also uses `gh` to download
release assets, including checksums and signatures. Credentials stay with `gh`.
Public repositories still work without `gh`. Use `owner/repo` or the repository URL
for private releases, not a direct download link.

## Installation
Download the [latest release](https://github.com/j-gaertig/imgo/releases/latest) for Linux (x86-64).
<details><summary>Install with pacman or APT</summary>

Download [imgo.gpg](https://j-gaertig.github.io/imgo/imgo.gpg) and run `gpg --show-keys --fingerprint imgo.gpg`. Only continue if the fingerprint matches the release notes.

**Arch Linux / CachyOS** (replace `FINGERPRINT` with the verified fingerprint without spaces)
```sh
sudo pacman-key --add imgo.gpg && sudo pacman-key --lsign-key FINGERPRINT
printf '%s\n' '[imgo]' 'SigLevel = Required' 'Server = https://j-gaertig.github.io/imgo/arch/$arch' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu imgo
```
**Debian 12+ / Ubuntu 22.04+**
```sh
sudo install -Dm644 imgo.gpg /etc/apt/keyrings/imgo.gpg
echo 'deb [arch=amd64 signed-by=/etc/apt/keyrings/imgo.gpg] https://j-gaertig.github.io/imgo/apt ./' | sudo tee /etc/apt/sources.list.d/imgo.list
sudo apt update && sudo apt install imgo
```
</details>
