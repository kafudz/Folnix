# Maintainer: kafudz
pkgname=folnix
pkgver=0.3.10
pkgrel=1
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://github.com/kafudz/Folnix'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('folnix-git' 'rustfm' 'pcmanfm-rust' 'pcmanfm-rust-git' 'pcmanfm-rs')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/refs/tags/${pkgver}.tar.gz")
sha256sums=('f7622252175c8cb5e919c899dec4f4a75b85bc4f86172a001b2708f1ee9070a0')

# GitHub's archive tarball's top-level directory is "Folnix-<version>"
# (verified with `tar tzf`). There is no .git directory in it, so there
# is intentionally no pkgver(): the version is pinned by the tag.
_srcdir="Folnix-${pkgver}"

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
  install -Dm755 target/release/folnix "$pkgdir/usr/bin/folnix"
  install -Dm644 data/folnix.desktop "$pkgdir/usr/share/applications/folnix.desktop"
  install -Dm644 data/folnix.1 "$pkgdir/usr/share/man/man1/folnix.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
