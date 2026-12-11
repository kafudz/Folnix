# Maintainer: kafudz
pkgname=pcmanfm-rs
pkgver=2.5.0
pkgrel=1
pkgdesc='Memory-safe pcmanfm-rs file manager'
arch=('x86_64' 'aarch64')
url='https://codeberg.org/kafudz/pcmanfm-rs'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('git' 'rust' 'cargo' 'pkgconf')
provides=('pcmanfm-rust')
conflicts=('pcmanfm-rust' 'pcmanfm-rust-git')
source=("${pkgname}-${pkgver}.tar.gz::${url}/archive/${pkgver}.tar.gz")
sha256sums=('982f51d3f6562dfb6f5d37ad9ceba5e6ec6d35f56cc06a66cec692d30f67aeab')

_gitname='pcmanfm-rs'

pkgver() {
  cd "$_gitname"
  local describe
  if describe=$(git describe --tags --long 2>/dev/null); then
    printf '%s\n' "$describe" | sed -E 's/^v//; s/([^-]+)-([0-9]+)-g([0-9a-f]+)/\1.r\2.\3/'
  else
    printf '%s.r%s.%s' "$pkgver" "$(git rev-list --count HEAD)" "$(git rev-parse --short HEAD)"
  fi
}

prepare() {
  cd "$_gitname"
  cargo fetch --locked
}

build() {
  cd "$_gitname"
  cargo build --release --locked --offline
}

check() {
  cd "$_gitname"
  cargo test --release --locked --offline
}

package() {
  cd "$_gitname"
  install -Dm755 target/release/pcmanfm-rs "$pkgdir/usr/bin/pcmanfm-rs"
  install -Dm644 data/pcmanfm-rs.desktop "$pkgdir/usr/share/applications/pcmanfm-rs.desktop"
  install -Dm644 data/pcmanfm-rs.1 "$pkgdir/usr/share/man/man1/pcmanfm-rs.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
