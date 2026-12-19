# imgo

Install AppImages from GitHub, GitLab, URLs or local files. Updates keep your paths and shortcuts intact.

## Usage
- `imgo install AppImage/appimagetool` installs an app from GitHub.
- `imgo list` shows installed apps and versions.
- `imgo update` lets you review updates before installing them.
- `imgo uninstall appimagetool` removes the app and its shortcuts.
- `imgo help` lists all commands.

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
