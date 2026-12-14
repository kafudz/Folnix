# pcmanfm-rs

A fast, memory-safe file manager for Linux, written in Rust with GTK 3.
Safe Rust throughout (`#![forbid(unsafe_code)]`); no C components of its
own and no shelling out to a shell for file operations.

pcmanfm-rs uses [PCManFM](https://github.com/lxde/pcmanfm) as its
role model: upstream's feature set and user-visible behaviour are
the reference we track, reimplemented independently in safe Rust
(no upstream code is copied). Our current parity status and the
roadmap toward upstream are recorded in
[`docs/PARITY.md`](docs/PARITY.md); deliberate divergences are
listed there too.

## Features

- Tabs with Back/Forward/Up history, editable location bar, and
  single-instance forwarding (`--new-win` over a Unix socket)
- Dual-pane mode: “Open in New Pane” in file/sidebar context menus
  opens a folder side-by-side in a second tabbed pane (drag between
  panes works as usual), toggled from the main menu as “Dual Pane”.
  Selected items can be copied or moved straight across with
  “Copy/Move to Other Pane”. Close the second pane from its tab-bar
  × or “Close Pane”; the divider keeps its proportion when the
  window is resized
- Icon / Compact / Detailed / Thumbnail views, zoom, remembered
  per-folder view modes, and HEIF/AVIF/TIFF/WebP thumbnails
  (external converters used only when gdk-pixbuf has no loader)
- Places sidebar: XDG directories, Trash (empty/full icon), GTK
  bookmarks, and mounted volumes (mount on click, unmount / safely
  remove, live updates)
- Live folder watching: external creates, deletes, renames, and edits
  update just the affected entries, preserving selection and scroll
- Status bar with a disk-usage slider for the current folder's
  filesystem next to the free-space readout
- Full keyboard and context-menu operations: open / Open With
  (terminal-aware), copy/cut/paste, Copy Path / Copy Path as URI,
  rename (extension-preserving), new file/folder, Trash and permanent
  delete, and Properties (folder size/count, executable toggle,
  filesystem free space)
- Drag & drop, including XDS direct-save (`XdndDirectSave0`),
  cross-device copy semantics, conflict prompts, and a floating
  transfer card with progress and **Cancel** for copy, paste,
  compress, and extract
- Archives: compress `.zip` / `.7z` / `.tar` / `.tar.gz`; extract
  those plus `.tgz` and `.rar` (via installed `unrar`/`7z`/`bsdtar`).
  Extraction is traversal-safe with entry, total-size, and
  compression-ratio limits enforced **during** extraction
  (overridable with `PCMANFM_RS_EXTRACT_*` environment variables)
- freedesktop Trash covering the home trash and per-volume
  `.Trash-$uid` / `.Trash/$uid` directories, with restore and empty
  (including orphaned items)
- Desktop mode with sorted Desktop icons and a right-click menu
  (Open in Terminal, Reload, Change Wallpaper, Preferences)
- Localisation for menu/toolbar strings via the standard locale
  environment (`LANG`/`LC_ALL`); Indonesian and German catalogs ship
  in-tree — unknown locales fall back to English

## Build and install

Requires Rust 1.88+ and GTK 3.24+ on an X11 or Wayland session.

```sh
cargo build --release
./target/release/pcmanfm-rs .
cargo test --all-targets
```

Arch Linux (builds the current tagged release):

```sh
makepkg -si
```

Runtime dependencies: `gtk3`. Optional external helpers, used only
when present: `heif-convert`, ImageMagick or `ffmpeg` (thumbnails),
`unrar` / `7z` / `bsdtar` (RAR extraction).

## Usage notes

Run `pcmanfm-rs --help` for options. Common ones: `--new-win`,
`--new-instance`, `--desktop` / `--desktop-off`, `--profile <name>`,
`--set-wallpaper <file>`, `--show-pref`, and directory arguments.

Configuration lives in `$XDG_CONFIG_HOME/pcmanfm/<profile>/pcmanfm.conf`
(unknown keys are preserved). View mode, sort order, window geometry,
pane/toolbar visibility, delete confirmation, wallpaper, and the
terminal command are persisted.

## Limitations (parity gaps vs. PCManFM)

Tracked in detail in [`docs/PARITY.md`](docs/PARITY.md). The main
ones today:

- Remote filesystems are mounted via GIO and then browsed through
  their local FUSE path (e.g. Android MTP via `gvfs-mtp`, iPhone AFC
  via `gvfs-afc`); seamless `sftp://`/`smb://` browsing and remote
  trash are not there yet
- No custom context-menu actions, no `computer://`/`trash://`/
  `applications://` virtual places, no folder-tree sidebar
- Desktop mode has no saved icon positions or per-monitor wallpapers
- Translation coverage is menu/toolbar strings, not every dialog

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo deny check          # advisories, licences, bans
cargo fuzz run extract_zip # fuzz targets need nightly + cargo-fuzz
```

CI (Codeberg/Woodpecker and GitHub) runs formatting, tests, Clippy,
the window smoke and dual-pane tests under Xvfb, `cargo deny`, a fuzz-target build,
and an MSRV (1.88) job. Releases are git tags; the PKGBUILD tracks
the latest tag.

Version numbers restart at 0.1.0: this is a new version line for a
new codebase, so 0.1.x is *not* older than the 2.5.1 used by an
earlier, unrelated line of development — the numbers simply start
over and increase from here.

License: GPL-2.0-or-later (see `COPYING`).
