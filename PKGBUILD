# Maintainer: kafudz
pkgname=rustfm
pkgver=0.2.9
pkgrel=1
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://github.com/kafudz/RustFM'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git' 'pcmanfm-rs')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/refs/tags/${pkgver}.tar.gz")
sha256sums=('831d0369485698b68afba916592222ba5d4c6fe0e9ebec286ec9c0d8f6fd2fc8')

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
  install -Dm755 target/release/rustfm "$pkgdir/usr/bin/rustfm"
  install -Dm644 data/rustfm.desktop "$pkgdir/usr/share/applications/rustfm.desktop"
  install -Dm644 data/rustfm.1 "$pkgdir/usr/share/man/man1/rustfm.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
