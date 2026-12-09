# PCManFM Rust — parity work

This repository is a memory-safe Rust file manager targeting behavioral
compatibility with [`kafudz/pcmanfm`](https://github.com/kafudz/pcmanfm), a
hardened fork of PCManFM 1.4. The project is developed in parity milestones;
the current milestone is the first usable GTK 3 build.

## Current status

The application launches a GTK 3 file-manager window and is usable for everyday
local browsing. It is not yet a complete replacement for PCManFM: remote VFS,
translation, and the full desktop-manager feature set remain open.

Implemented:

- GTK 3 application shell with a header bar, side pane, tabs, icon view,
  detailed list view, thumbnails for common image formats (including HEIF,
  AVIF, and TIFF via `heif-convert` / ImageMagick / `ffmpeg` fallbacks when
  gdk-pixbuf lacks a loader), and a status bar
  that shows free space for the current filesystem. Folders inside the
  Pictures directory (or containing mostly images) open in thumbnail view
  automatically.
- Back/forward/up/home navigation, editable location entry, history, and
  `--new-win` dispatch through a single-instance Unix socket.
- Places sidebar with `$HOME`, XDG user directories, filesystem root, Trash,
  GTK bookmarks, and volumes reported by `Gio::VolumeMonitor` (including GVFS
  mounts such as Android MTP phones and iPhones when available at a local FUSE
  path). The sidebar refreshes when mounts change. Unmounted removable volumes
  are listed too and mount on click. Bookmarks are read and written in the
  standard GTK format. Right-clicking a place offers open, open in new tab/window,
  paste into the folder, copy path, properties, safely remove/unmount for
  removable media and phones, and Empty Trash where applicable. The Trash
  entry uses a distinct full icon whenever it contains items.
- Item context menus and keyboard actions for open, open with (default app
  first, then every app supporting the file's type, plus the system app
  chooser), open in new tab/window,
  copy, cut, copy path / copy path as URI (also `Ctrl+Shift+C` / `Ctrl+Alt+C`),
  paste into the clicked folder, rename, new folder, move to Trash,
  delete permanently, restore/empty Trash when inside Trash, properties, reload,
  hidden files, sorting, view mode, zoom in/out/normal, search, and preferences.
  Properties shows the recursive size and item count of folders.
  Pasting a name that already exists replaces the destination. Copy, paste,
  and drag-and-drop transfers show live progress in a compact floating card
  (operation, current item, percentage, and progress bar) while running. For shell scripts
  and AppImages the Properties dialog offers an “Allow executing file as program”
  checkbox that applies the executable bit immediately.
- Right-clicking empty space opens folder actions: new file, new folder, open
  a terminal in the folder, select all, sort by name/type/size/modified, show
  hidden files, paste, and folder properties.
- Application menu with hidden-files and side-pane toggles, view modes, zoom,
  sorting, bookmarks, preferences, an About dialog (name, version, credits,
  and license with a Close button), Find Files, Reload, and Quit.
- Drag and drop: drag files or folders onto a folder in the view or a Places
  entry to move them; drop onto Trash to move them into Trash. The folder under
  the drag pointer is marked as the drop target. Files dragged in from other
  applications are copied, as are drags between different devices (e.g. PC to
  USB drive or phone and back), so sources there are never deleted by a drag;
  dropping onto an unmounted drive mounts it first. If a destination name
  already exists, a prompt offers Replace, Skip, or Cancel; nothing is
  overwritten unless the user confirms, and invalid destinations are rejected.
  Right-clicking an item marks it before the context menu opens.
- Asynchronous, cancellable directory scans and recursive search. Results are
  delivered to the GTK main loop in batches so large directories remain
  responsive. The open folder is watched live: external file/folder
  creations, deletions, renames, and modifications update just the affected
  entries in place (preserving selection and scroll), with a full reload only
  as a fallback for bulk or ambiguous changes.
- Archives: right-click → Compress (`.zip`, `.7z`, `.tar.gz`, `.tar`) and
  Extract Here / Extract To… for `.zip`, `.7z`, `.tar`, `.tar.gz`, `.tgz` and
  `.rar`. Everything except RAR is pure Rust (no external `zip`/`unzip`/`tar`/
  `7z` binaries); RAR extraction uses an installed `unrar`, `7z`, or `bsdtar`
  (RAR creation is not supported). Runs in the
  background with live progress in a floating card (current entry and
  percentage), never overwrites existing
  files, and rejects path-traversal and symlink-escape entries on extraction.
- freedesktop.org Trash support, including cross-filesystem moves, `.trashinfo`
  metadata, collision handling, restore, and empty.
- Profile-compatible configuration under
  `$XDG_CONFIG_HOME/pcmanfm/<profile>/pcmanfm.conf`, with atomic writes and
  preservation of unknown keys.
- Safe-Rust-only implementation: the crate forbids `unsafe_code` and uses GTK
  through the `gtk-rs` bindings rather than C FFI written in this repository.

## Build

Runtime requirements: GTK 3.24 or newer and a working X11 or Wayland session.

```sh
cargo build --release
cargo run --release -- --help
cargo run --release -- .
```

On Arch Linux the runtime package is `gtk3`; `pkgconf` is needed at build time.

```sh
cargo fmt --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

## Command line

The option set follows PCManFM's manual: `--profile`, `--new-win`, `--desktop`,
`--desktop-off`, `--desktop-pref`, `--one-screen`, `--set-wallpaper`,
`--wallpaper-mode`, `--show-pref`, `--find-files`, and directory arguments.
`--role` and `--daemon-mode` are parsed for compatibility. A second invocation
forwards its working directory and arguments to the running instance over a
bounded, hardened Unix socket.

## Configuration

Configuration uses the upstream-compatible layout:

```text
$XDG_CONFIG_HOME/pcmanfm/<profile>/pcmanfm.conf
```

Unknown sections and keys are preserved. View mode, sort order, window size,
side-pane width, toolbar/location/status-bar visibility, tab visibility,
single-click behavior, delete confirmation, Trash usage, wallpaper, and
wallpaper mode are persisted. The `show_hidden` key is intentionally reset at
startup, following the hardened reference behavior.

## Important limitations

- No libfm integration and no remote protocol backends of its own (SFTP/SMB/FTP).
  File operations work on local paths. Devices are handled through
  `Gio::VolumeMonitor` and GVFS: Android phones (`gvfs-mtp`, MTP) and iPhones
  (`gvfs-afc`, AFC via libimobiledevice) appear in the sidebar when GVFS exposes
  them as a local FUSE path, and can be browsed, mounted, unmounted, and safely
  removed (eject, or unmount for phone mounts) from there; the sidebar updates
  live as devices are plugged, mounted, and removed, and a mount root's
  Properties show total/free space. This is not a native
  MTP/AFC implementation: the phone must be unlocked/trusted and the GVFS
  backends installed on the system. Mounts without a local path are not shown.
- Drag and drop is XDND (`text/uri-list`) plus XDS direct-save destination
  support (`XdndDirectSave0`): dragging a file being saved by another app
  (GIMP, Emacs, ...) onto a folder writes it there directly, under a
  collision-free name we choose. Dragging between application windows moves
  local files, dragging in from other applications copies them, and copying
  inside the app uses URI text plus an internal clipboard.
- The desktop manager is intentionally minimal: it displays items from
  `~/Desktop` behind other windows and supports a basic wallpaper, but does not
  persist icon positions, support multiple monitors, or handle desktop file
  operations.
- MIME handling is delegated to `Gtk::show_uri`; there is no `libfm` MIME
  action configuration or custom application chooser.
- No translations or GSettings schemas yet.
