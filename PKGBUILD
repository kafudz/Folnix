# Maintainer: kafudz
# Arch Linux package for https://codeberg.org/kafudz/pcmanfm-rust

pkgname=pcmanfm-rust
pkgver=0.1.0
pkgrel=1
pkgdesc='Rust implementation of the PCManFM file manager'
arch=('x86_64' 'aarch64')
url='https://codeberg.org/kafudz/pcmanfm-rust'
license=('GPL-3.0-or-later')
depends=('glibc')
makedepends=('git' 'rust' 'cargo')
provides=('pcmanfm-rust')
conflicts=('pcmanfm-rust-git')

source=("git+${url}.git")
sha256sums=('SKIP')

_gitname=pcmanfm-rust

pkgver() {
  cd "$_gitname"
  # Prefer the latest annotated/lightweight tag; fall back to commit count/hash.
  git describe --tags --long 2>/dev/null | sed 's/^v//;s/\\([^-]*\\)-\\([0-9]*\\)-g\\([0-9a-f]*\\)/\\1.r\\2.\\3/' ||
    printf '0.1.0.r%s.%s' "$(git rev-list --count HEAD)" "$(git rev-parse --short HEAD)"
}

prepare() {
  cd "$_gitname"

  # Cache crates under the build directory so makepkg does not modify the user's
  # global Cargo cache. Fetching occurs here; compilation below is offline.
  export CARGO_HOME="$srcdir/cargo-home"
  cargo fetch --locked
}

build() {
  cd "$_gitname"
  export CARGO_HOME="$srcdir/cargo-home"
  cargo build --release --locked --offline
}

check() {
  cd "$_gitname"
  export CARGO_HOME="$srcdir/cargo-home"
  cargo test --release --locked --offline
}

package() {
  cd "$_gitname"
  export CARGO_HOME="$srcdir/cargo-home"

  # Cargo installs the binary target(s) declared by Cargo.toml.
  cargo install --path . --root "$pkgdir/usr" --locked --offline

  install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE" 2>/dev/null ||
    install -Dm644 COPYING "$pkgdir/usr/share/licenses/$pkgname/LICENSE" 2>/dev/null ||
    install -Dm644 /dev/null "$pkgdir/usr/share/licenses/$pkgname/LICENSE"

  if [[ -f README.md ]]; then
    install -Dm644 README.md "$pkgdir/usr/share/doc/$pkgname/README.md"
  fi
}
