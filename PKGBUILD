# Maintainer: kafudz
pkgname=pcmanfm-rs
pkgver=2.5.0
pkgrel=2
pkgdesc='Fast, memory-safe file manager written in Rust'
arch=('x86_64' 'aarch64')
url='https://codeberg.org/kafudz/pcmanfm-rs'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('rust' 'cargo' 'pkgconf')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/${pkgver}.tar.gz")
sha256sums=('982f51d3f6562dfb6f5d37ad9ceba5e6ec6d35f56cc06a66cec692d30f67aeab')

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
