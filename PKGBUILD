# Maintainer: kafudz
# Builds the tagged source archive; the release workflow rewrites
# sha256sums to the freshly downloaded tag archive's checksum.
pkgname=folnix
pkgver=0.3.13
pkgrel=1
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://github.com/kafudz/Folnix'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
checkdepends=('xorg-server-xvfb')
optdepends=(
  'libheif: HEIF/AVIF thumbnails (heif-convert)'
  'imagemagick: image thumbnails and format fallback (magick/convert)'
  'ffmpeg: video thumbnails'
  'ffmpegthumbnailer: faster video thumbnails'
  'unrar: RAR extraction'
  '7zip: RAR extraction fallback (7z)'
  'libarchive: RAR extraction fallback (bsdtar)'
  'xterm: fallback terminal for "Open in Terminal" (or set $TERMINAL)'
)
conflicts=('folnix-git' 'rustfm' 'pcmanfm-rust' 'pcmanfm-rust-git' 'pcmanfm-rs')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/refs/tags/${pkgver}.tar.gz")
sha256sums=('2e2227ee4a371ac90a1cdb67cbe2209bf0bee624ba1afcde405a40fcc18fb831')

# GitHub's archive tarball's top-level directory is "Folnix-<version>"
# (verified with `tar tzf`). There is no .git directory in it, so there
# is intentionally no pkgver(): the version is pinned by the tag.
_srcdir="Folnix-${pkgver}"

prepare() {
  cd "$_srcdir"
  cargo fetch --locked
}

# Remap build-time absolute paths so the binary is reproducible
# regardless of where makepkg ran (dependency paths from the cargo
# registry would otherwise leak into panic-location strings).
_remap_flags() {
  export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/build/folnix"
}

build() {
  cd "$_srcdir"
  _remap_flags
  cargo build --release --locked --offline
}

check() {
  cd "$_srcdir"
  _remap_flags
  # The GTK tests need a display; use a throwaway X server.
  xvfb-run -a cargo test --release --locked --offline -- --test-threads=1
}

package() {
  cd "$_srcdir"
  install -Dm755 target/release/folnix "$pkgdir/usr/bin/folnix"
  install -Dm644 data/folnix.desktop "$pkgdir/usr/share/applications/folnix.desktop"
  install -Dm644 data/org.folnix.FileManager1.service \
    "$pkgdir/usr/share/dbus-1/services/org.folnix.FileManager1.service"
  install -Dm644 data/folnix.1 "$pkgdir/usr/share/man/man1/folnix.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
