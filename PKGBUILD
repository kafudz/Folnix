# Maintainer: kafudz
pkgname=pcmanfm-rs
pkgver=0.1.13
pkgrel=2
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://gitlab.com/kafudz/pcmanfm-rs'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git')
source=("${pkgname}-${pkgver}.tar.gz::${url}/-/archive/${pkgver}/${pkgname}-${pkgver}.tar.gz")
sha256sums=('11823c9b98b37f4368e09d2779fa7c3d5bb156f8298295d91f1da0d02cd80bd6')

# GitLab's archive tarball's top-level directory is
# "pcmanfm-rs-<version>" (verified with `tar tzf`). There is no .git
# directory in it, so there is intentionally no pkgver(): the
# version is pinned by the tag.
_srcdir="${pkgname}-${pkgver}"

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
