# PCManFM Rs

A memory-safe Rust file manager (GTK 3) aiming for behavioral compatibility
with [`kafudz/pcmanfm`](https://github.com/kafudz/pcmanfm), a hardened fork of
PCManFM 1.4. Safe Rust only (`unsafe_code` forbidden; GTK via `gtk-rs`).

Usable for everyday local browsing. Remote VFS, translations, and a full
desktop manager are not there yet.

Features:

- Tabs, history, editable location bar, single-instance forwarding
  (`--new-win` over a Unix socket)
- Icon / Compact / Detailed / Thumbnail views; HEIF/AVIF/TIFF thumbnails via
  `heif-convert` / ImageMagick / `ffmpeg` when gdk-pixbuf lacks a loader
- Places sidebar: XDG dirs, Trash (distinct full icon), GTK bookmarks, and
  volumes (mount on click, unmount / safely remove, live updates)
- Live folder watching: external creates/deletes/renames/edits update just
  the affected entries, preserving selection and scroll
- Context menus and shortcuts: open, open with, copy/cut/paste (incl. copy
  path/URI), rename, new file/folder, Trash/permanent delete, properties
  (folder size/count, executable toggle, drive free space), configurable
  default terminal
- Drag & drop incl. XDS direct-save (`XdndDirectSave0`), cross-device copy
  semantics, Replace/Skip/Cancel conflicts, and a floating progress card for
  transfers, compress, and extract
- Archives: compress `.zip` / `.7z` / `.tar.gz` / `.tar`; extract those plus
  `.tgz` and `.rar` (RAR via installed `unrar`/`7z`/`bsdtar`); traversal-safe
- freedesktop Trash (home and per-volume `.Trash-`/`.Trash/`, `.trashinfo`, restore, empty)

Build:

```sh
cargo build --release
./target/release/pcmanfm-rs .
cargo test --all-targets
```

Arch Linux: `makepkg -si` (runtime dep: `gtk3`). Requires GTK 3.24+ and an
X11 or Wayland session.

Command line follows PCManFM's manual: `--profile`, `--new-win`, `--desktop`,
`--desktop-off`, `--desktop-pref`, `--one-screen`, `--set-wallpaper`,
`--wallpaper-mode`, `--show-pref`, `--find-files`, plus directory arguments.
`--role` and `--daemon-mode` are parsed for compatibility.

Configuration lives in `$XDG_CONFIG_HOME/pcmanfm/<profile>/pcmanfm.conf`
(upstream-compatible layout; unknown keys preserved). View mode, sort, window
geometry, pane/toolbar visibility, delete confirmation, Trash usage,
wallpaper, and the terminal command are persisted; `show_hidden` resets at
startup.

Limitations:

- Local paths only, plus devices exposed by GVFS as FUSE mounts (Android MTP
  via `gvfs-mtp`, iPhone AFC via `gvfs-afc`; phone must be unlocked/trusted,
  mounts without a local path aren't shown)
- Desktop mode is minimal (no icon positions, multi-monitor, or desktop ops)
- MIME handling via `Gtk::show_uri`; no translations or GSettings schemas

License: GPL-2.0-or-later (see `COPYING`).
