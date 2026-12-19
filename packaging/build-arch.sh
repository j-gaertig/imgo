#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"
tag=${1:?Expected a release tag such as v0.1.0}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
package=$(makepkg --packagelist)
[[ ${package##*/} == "imgo-${tag#v}-"*".pkg.tar.zst" ]]
makepkg --nocolor

arch=$(uname -m)
dest="../target/site/arch/$arch"
mkdir -p "$dest" ../target/repo
repo-add ../target/repo/imgo.db.tar.gz "$package"
# Pages serves regular files, not repo-add's symlinks.
cp "$package" "$dest/"
cp ../target/repo/imgo.db.tar.gz "$dest/imgo.db"
cp ../target/repo/imgo.files.tar.gz "$dest/imgo.files"
