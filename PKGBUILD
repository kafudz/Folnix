# Maintainer: kafudz
pkgname=pcmanfm-rs
pkgver=0.1.15
pkgrel=2
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://github.com/kafudz/RustFM'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/refs/tags/${pkgver}.tar.gz")
sha256sums=('0073355a32733fd6804decfde74960c30745b1b98183a058bb5dd154930b4eb1')

# GitHub's archive tarball's top-level directory is "RustFM-<version>"
# (verified with `tar tzf`). There is no .git directory in it, so there
# is intentionally no pkgver(): the version is pinned by the tag.
_srcdir="RustFM-${pkgver}"

prepare() {
  cd "$_srcdir"
  cargo fetch --locked
}

build() {
  cd "$_srcdir"
  cargo build --release --locked --offline
}

check() {
  cd "$_srcdir"
  cargo test --release --locked --offline
}

package() {
  cd "$_srcdir"
  install -Dm755 target/release/pcmanfm-rs "$pkgdir/usr/bin/pcmanfm-rs"
  install -Dm644 data/pcmanfm-rs.desktop "$pkgdir/usr/share/applications/pcmanfm-rs.desktop"
  install -Dm644 data/pcmanfm-rs.1 "$pkgdir/usr/share/man/man1/pcmanfm-rs.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
