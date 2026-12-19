#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../target"
export GNUPGHOME
GNUPGHOME=$(mktemp -d "${RUNNER_TEMP:?Set RUNNER_TEMP to an ephemeral directory}/imgo.XXXXXXXX")
trap 'gpgconf --kill all' EXIT
printf '%s\n' "${IMGO_SIGNING_KEY:?Missing repository signing key}" | gpg --batch --import
unset IMGO_SIGNING_KEY
fingerprint=$(gpg --batch --with-colons --list-secret-keys | awk -F: '$1 == "fpr" && !key {key=$10} END {print key}')
[[ -n $fingerprint ]]
gpg --batch --export "$fingerprint" > site/imgo.gpg
sign=(gpg --batch --local-user "$fingerprint" --digest-algo SHA256)

"${sign[@]}" --clearsign -o site/apt/InRelease site/apt/Release
"${sign[@]}" --armor --detach-sign -o site/apt/Release.gpg site/apt/Release
for file in site/arch/*/{imgo.db,imgo.files,*.pkg.tar.zst} site/apt/*.deb; do
    "${sign[@]}" --detach-sign "$file"
    gpgv --keyring "$PWD/site/imgo.gpg" "$file.sig" "$file"
done
gpgv --keyring "$PWD/site/imgo.gpg" site/apt/InRelease

mkdir assets
cp site/imgo.gpg site/arch/*/*.pkg.tar.zst{,.sig} site/apt/*.deb{,.sig} assets/
printf 'Repository signing key fingerprint: `%s`\n' "$fingerprint" > notes.md
cd assets
sha256sum *.deb *.pkg.tar.zst imgo.gpg > SHA256SUMS
"${sign[@]}" --detach-sign SHA256SUMS
