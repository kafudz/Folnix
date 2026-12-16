# Maintainer: kafudz
pkgname=pcmanfm-rs
pkgver=0.1.14
pkgrel=3
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://codeberg.org/kafudz/pcmanfm-rs'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/${pkgver}.tar.gz")
sha256sums=('9ce88768fe1f3cc221cec9d32a9ed1d09caa0fb68a3c6b29a51a44f3bfc52aac')

# Codeberg's archive endpoint names the downloaded file as requested, but
# the tarball's top-level directory is the repository name with no version
# suffix (verified with `tar tzf`). There is no .git directory in it, so
# there is intentionally no pkgver(): the version is pinned by the tag.
_srcdir='pcmanfm-rs'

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
