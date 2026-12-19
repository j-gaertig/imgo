#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
tag=${1:?Expected a release tag such as v0.1.0}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
version=${tag#v}
[[ $(dpkg --print-architecture) == amd64 ]]

cargo build --locked --release
cargo test --frozen --release
[[ $(target/release/imgo --version) == "imgo $version" ]]

root=$(mktemp -d target/deb.XXXXXXXX)
chmod 755 "$root"
install -Dm755 target/release/imgo "$root/usr/bin/imgo"
strip "$root/usr/bin/imgo"
install -Dm644 LICENSE "$root/usr/share/doc/imgo/copyright"
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<EOF
Package: imgo
Version: $version-1
Architecture: amd64
Maintainer: J. Gae. <262263607+j-gaertig@users.noreply.github.com>
Section: utils
Priority: optional
Depends: libc6 (>= 2.35), libgcc-s1
Suggests: gpgv, gh
Homepage: https://github.com/j-gaertig/imgo
Description: Command-line AppImage manager for Linux
EOF

mkdir -p target/site/apt
dpkg-deb --root-owner-group -Zxz --build "$root" "target/site/apt/imgo_${version}-1_amd64.deb"
cd target/site/apt
apt-ftparchive packages . > Packages
gzip -kn Packages
apt-ftparchive -o APT::FTPArchive::Release::Origin=imgo \
    -o APT::FTPArchive::Release::Label=imgo release . > ../Release
mv ../Release .
