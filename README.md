# folnix

A fast, memory-safe file manager for Linux, written in Rust with GTK 3.
Safe Rust throughout (`#![forbid(unsafe_code)]`); no C components of its
own and no shelling out to a shell for file operations.

folnix uses [PCManFM](https://github.com/lxde/pcmanfm) as its
role model: upstream's feature set and user-visible behaviour are
the reference we track, reimplemented independently in safe Rust
(no upstream code is copied). Our current parity status and the
roadmap toward upstream are recorded in
[`docs/PARITY.md`](docs/PARITY.md); deliberate divergences are
listed there too.

## Features

- Tabs with Back/Forward/Up history, editable location bar, a
  navigation row (Back/Forward/Up/Reload/Add Bookmark/Menu), and
  single-instance forwarding (`--new-win` over a Unix socket)
- Dual-pane mode: “Open in New Pane” in file/sidebar context menus
  opens a folder side-by-side in a second tabbed pane (drag between
  panes works as usual), or enable it in Preferences (“Dual Pane”).
  Selected items can be copied or moved straight across with
  “Copy/Move to Other Pane”. Close the second pane from its tab-bar
  × or “Close Pane”; the divider keeps its proportion when the
  window is resized
- Icon / Compact / Detailed / Thumbnail views, zoom, remembered
  per-folder view modes, and HEIF/AVIF/TIFF/WebP thumbnails
  (external converters used only when gdk-pixbuf has no loader)
- Places sidebar: XDG directories, Trash (empty/full icon), GTK
  bookmarks, and mounted volumes (mount on click, unmount / safely
  remove, live updates); optionally a lazily expanded Folder Tree
  instead (Preferences → side pane mode)
- `applications://` (sidebar: Applications): installed programs from
  the XDG `applications` directories, with their icons and localised
  names; open one to launch it. The view is read-only, as is
  `computer://`
- Live folder watching: external creates, deletes, renames, and edits
  update just the affected entries, preserving selection and scroll
- "Set as Wallpaper" on pictures (Folnix desktop, or `feh`)
- Toolbar button for New Pane (F3)
- Toolbar buttons for Home (Alt+Home), New Tab, New Window and Show Side Pane
- Status bar with an icon size slider, and a disk-usage bar for the
  current folder's filesystem next to the free-space readout
- “Remember last state” (Preferences, on by default): reopens the
  last tabs, second pane, hidden-file setting and window size
- Full keyboard and context-menu operations: open / Open With
  (terminal-aware), copy/cut/paste, Copy Path / Copy Path as URI,
  F9 toggles the side pane,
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
  (overridable with `FOLNIX_EXTRACT_*` environment variables).
  The built-in zip, tar and 7z extractors write through directory
  handles (`openat` with `O_NOFOLLOW`), so a parent swapped for a
  symlink mid-extraction cannot redirect a write
- 7z extraction reads Copy, LZMA, LZMA2, Deflate, BZip2, PPMd and
  Zstandard, chains with the Delta, BCJ (x86, ARM, ARM-Thumb, ARM64,
  PowerPC, IA-64, SPARC, RISC-V) and BCJ2 filters, and AES-256
  encrypted archives, including encrypted file names (you are asked for
  the password when extracting)
- freedesktop Trash covering the home trash and per-volume
  `.Trash-$uid` / `.Trash/$uid` directories, with restore and empty
  (including orphaned items)
- Desktop mode with sorted Desktop icons and a right-click menu
  (Open in Terminal, Reload, Change Wallpaper, Preferences)
- Localisation for menu/toolbar strings via the standard locale
  environment (`LANG`/`LC_ALL`): Indonesian, German, Spanish, French,
  Portuguese (Brazilian wording) and Japanese ship in-tree; unknown
  locales fall back to English

Bookmarks in the side pane have a right-click menu (open here, in a new
tab, window or pane, paste into, remove), and the toolbar has Cut, Copy
and Paste buttons.

The window has no title bar. Move and resize it with your window
manager (or drag the toolbar row). Set `FOLNIX_WM_DECORATIONS=1` to get
the window manager's normal frame.

## File safety

- A copy is built under a `*.folnix-partial.N` name and takes the real
  name only when complete. A failed or cancelled copy leaves nothing
  behind and never damages an existing item. If Folnix or the computer
  stops mid-copy, the partial item keeps that name; it is safe to delete
  while the original still exists.
- Replacing swaps the new item in first and removes the old one after.
- A move to another drive deletes the source only after the copy is
  flushed to disk.
- Paste and drag-and-drop ask before replacing: Cancel, Skip, Keep Both
  or Replace. Replacing a folder deletes its current contents (there is
  no merge yet).

When an item cannot be copied or moved, Folnix names it and the reason
and offers Retry, Skip, Skip All or Cancel. A move with skipped items
keeps the originals, and an incomplete copy never replaces an existing
folder. Delete and Trash do not offer these choices yet.

File operations (copy, move, delete, Trash, restore, compress and
extract) run one at a time in the order you start them, so two of them
never work on the same files at once. Waiting transfers can be
cancelled. Closing the window lets the queue finish in the background;
Quit asks first, then stops it cleanly. There is no pause and resume.

Permanent delete never follows symlinks, and leaves drives or folders
mounted inside the deleted tree untouched. Names typed for new or renamed
items cannot contain `/`. Files whose names are not valid UTF-8 can be
copied, moved, renamed and deleted, but must be renamed before they can
be compressed.

## Large folders

Folders with more than 20,000 entries are shown as a list, because the
GTK 3 icon grid freezes on that many; your view setting is not changed.
Image and video thumbnails are generated on background threads and
appear as they finish.

## Batch rename and duplicate

Select several items and press F2 to rename them together, by find and
replace or by a numbered pattern such as `Holiday ###`, with a preview.
Either every item is renamed or none is. Duplicate (Ctrl+D or the
right-click menu) copies items beside themselves as `name (2)`.

## Properties: permissions and checksums

For items you own, Properties lets you tick read, write and execute for
owner, group and others. It can calculate a file's SHA-256 and check it
(or a SHA-512) against the value a download page publishes. Changing
ownership and applying permissions to a whole folder tree are not
supported.

## Custom actions

Add your own right-click entries as `.desktop` files in
`~/.local/share/file-manager/actions/` (the format PCManFM reads). The
menu button's "Custom Actions…" opens that folder and creates an
example. For instance:

```ini
[Desktop Entry]
Type=Action
Name=Set as Wallpaper
Profiles=main;

[X-Action-Profile main]
Exec=feh --bg-fill %f
MimeTypes=image/*;
SelectionCount==1
```

Codes: `%f` file, `%F` all files, `%u`/`%U` URIs, `%d` folder, `%b`
name, `%c` count. Commands run without a shell, so pipes and `&&` need a
script. Supported conditions are `MimeTypes`, `Basenames` and
`SelectionCount`; actions using others, and submenus, are not shown.

## Look and feel

Items get a rounded card when the pointer is over them, and the folder a
drag would drop into is highlighted. Videos show a frame as their
thumbnail in the icon views (needs `ffmpegthumbnailer` or `ffmpeg`).
The Properties dialog shows a preview, size, times, owner and
permissions.

## Default file manager

After installing, run once as your own user:

```
folnix --set-default
```

Folders then open in Folnix, including "Show in folder" from web
browsers (the `org.freedesktop.FileManager1` D-Bus interface). Log out
and back in afterwards. Folnix opens the containing folder; it does not
highlight the downloaded file.

## Arch Linux packages

| Directory | Builds | Command |
|-----------|--------|---------|
| `package/local/` | this checkout, including uncommitted changes | `cd package/local && makepkg -si` |
| `package/git/` | the latest commit on GitHub (`folnix-git`) | `cd package/git && makepkg -si` |
| `package/release/` | the tagged release source archive | `cd package/release && makepkg -si` |

The `PKGBUILD` in `package/release/` builds tagged releases.

## Build and install

Requires Rust 1.89+ and GTK 3.24+ on an X11 or Wayland session.

```sh
cargo build --release
./target/release/folnix .
cargo test --all-targets
```

Arch Linux — install the prebuilt package attached to the
[GitHub Release](https://github.com/kafudz/Folnix/releases):

```sh
sudo pacman -U folnix-*-1-x86_64.pkg.tar.zst
```

or build the current tagged release from a checkout of this repo
with the release PKGBUILD:

```sh
cd package/release && makepkg -si
```

Runtime dependencies: `gtk3`. Optional external helpers (declared
as `optdepends` in the PKGBUILD), used only when present:
`heif-convert` (`libheif`), ImageMagick or `ffmpeg` (thumbnails),
`unrar` / `7z` (`7zip`) / `bsdtar` (`libarchive`) (RAR extraction),
and a terminal such as `xterm` for "Open in Terminal" (or set
`$TERMINAL` / configure a terminal command).

Package builds remap cargo registry and source paths via
`--remap-path-prefix`, so binaries do not embed builder-specific
`/home/.../.cargo` paths.

## Usage notes

Run `folnix --help` for options. Common ones: `--new-win`,
`--new-instance`, `--desktop` / `--desktop-off`, `--profile <name>`,
`--set-wallpaper <file>`, `--show-pref`, and directory arguments.

Configuration lives in `$XDG_CONFIG_HOME/folnix/<profile>/folnix.conf`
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
- 7z passwords apply to extraction only: Folnix cannot create
  encrypted archives, and encrypted zip or RAR archives are not handled
  by the password prompt. Deflate64 and other 7z coders are rejected
  with an error. PPMd archives needing more than 256 MiB of model
  memory are refused
- Desktop mode has no saved icon positions or per-monitor wallpapers
- Translations cover menus, dialogs, Properties, Preferences, the side
  pane and item counts; progress and most other status messages are
  still English, and no native speaker has reviewed the non-English
  text

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo deny check          # advisories, licences, bans
cargo fuzz run extract_7z  # fuzz targets need nightly + cargo-fuzz
cargo llvm-cov --summary-only --lib --bins  # coverage (cargo-llvm-cov)
```

GTK 3 bindings are tied to glib 0.18, so `vendor/glib` carries that
release with the fix for RUSTSEC-2024-0429 backported (see
[`vendor/README.md`](vendor/README.md)).

The UI lives in `src/ui/`: `state.rs` (application state),
`main_window.rs`, `window.rs`, `tabs/`, `sidebar.rs`, and `style.css`.

CI (Codeberg/Woodpecker and GitHub) runs formatting, tests, Clippy,
the window smoke and dual-pane tests under Xvfb, `cargo deny`, a fuzz-target build,
and an MSRV (1.89) job. GitHub also reports test coverage in a separate
job (about 58% of lines when last measured; dialogs and preferences are
untested).

Releases are git version tags (e.g. `0.3.8`). Pushing a tag runs
the release workflow, which builds the Arch Linux package from
the tag's source archive and attaches it to the GitHub Release;
`package/release/PKGBUILD` tracks the latest tag.

License: GPL-2.0-or-later (see `COPYING`).

## Credits

Dadang Mahfud aka kafudz.
