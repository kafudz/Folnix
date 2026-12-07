# Maintainer: kafudz
pkgname=pcmanfm-rust
pkgver=0.2.0
pkgrel=1
pkgdesc='Memory-safe Rust implementation of PCManFM (parity work in progress)'
arch=('x86_64' 'aarch64')
url='https://codeberg.org/kafudz/pcmanfm-rust'
license=('GPL-2.0-or-later')
depends=('glibc' 'gtk3')
makedepends=('git' 'rust' 'cargo' 'pkgconf')
provides=('pcmanfm-rust')
conflicts=('pcmanfm-rust-git')
source=("git+${url}.git")
sha256sums=('SKIP')

_gitname='pcmanfm-rust'

pkgver() {
  cd "$_gitname"
  local describe
  if describe=$(git describe --tags --long 2>/dev/null); then
    printf '%s\n' "$describe" | sed -E 's/^v//; s/([^-]+)-([0-9]+)-g([0-9a-f]+)/\\1.r\\2.\\3/'
  else
    printf '0.2.0.r%s.%s' "$(git rev-list --count HEAD)" "$(git rev-parse --short HEAD)"
  fi
}

prepare() {
  cd "$_gitname"
  cargo fetch --locked
}

build() {
  cd "$_gitname"
  # Emit DWARF for this crate so makepkg can build a useful debug package and
  # gdb-add-index succeeds. Dependencies stay lean and local release builds
  # are unaffected.
  cargo build --release --locked --offline \
    --config 'profile.release.package.pcmanfm-rust.debug=true'
}

check() {
  cd "$_gitname"
  cargo test --release --locked --offline \
    --config 'profile.release.package.pcmanfm-rust.debug=true'
}

package() {
  cd "$_gitname"
  install -Dm755 target/release/pcmanfm-rust "$pkgdir/usr/bin/pcmanfm-rust"
  install -Dm644 data/pcmanfm-rust.desktop "$pkgdir/usr/share/applications/pcmanfm-rust.desktop"
  install -Dm644 data/pcmanfm-rust.1 "$pkgdir/usr/share/man/man1/pcmanfm-rust.1"
  install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  install -Dm644 docs/PARITY_MATRIX.md "$pkgdir/usr/share/doc/$pkgname/PARITY_MATRIX.md"
  install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/COPYING"
}
