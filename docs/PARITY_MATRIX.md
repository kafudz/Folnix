# PCManFM parity matrix

Behavioral reference: [`kafudz/pcmanfm`](https://github.com/kafudz/pcmanfm), a
hardened fork of `lxde/pcmanfm`. The reference build declares C modules for the
main process, settings, window/UI, tabs, desktop, volumes, preferences,
single-instance IPC, and server connection. The reference manual additionally
documents the CLI, desktop manager, wallpapers, and profile files.

Status legend: **Core** = Rust behavior exists and is integrated into the GTK
application; **Partial** = a useful subset exists; **Open** = not implemented.

| Reference subsystem | Rust target | Status | Remaining parity work |
|---|---|---:|---|
| `pcmanfm.c` | `main.rs`, `cli.rs`, `ui.rs` | Partial | daemon lifecycle, X screen/role handling, exact activation policy |
| `app-config.c` | `config.rs` | Partial | full upstream key set, migration, exact GKeyFile quirks |
| `main-win.c` | `ui.rs` | Partial | split panes, full action/menu surface, window roles |
| `modern-ui.c` | `ui.rs` | Partial | theme-adaptive compact mode and exact spacing/toolbar layout |
| `tab-page.c` | `model.rs`, `ui.rs` | Partial | split views, per-tab sort/view state, selection plugins |
| `desktop.c` | `ui.rs` (`create_desktop_window`) | Partial | icon positions, desktop file actions, multi-monitor, proper wallpaper scaling |
| `volume-manager.c` | volume module (planned) | Open | mount/unmount/eject, removable-media monitoring |
| `pref.c` | `ui.rs` (`show_preferences_dialog`) | Partial | tabbed preference pages and desktop preferences |
| `single-inst.c` | `ipc.rs`, `ui.rs` | Core | peer lifecycle parity and broader request coverage |
| `connect-server.c` | remote VFS module (planned) | Open | SFTP/SMB/FTP credentials and network locations |
| File view / libfm | `model.rs`, `ops.rs`, `ui.rs` | Partial | DnD/XDS, libfm MIME actions, full permissions editor, full thumbnail cache |
| Search | `search.rs`, `ui.rs` | Core | recursive search UI, cancellation, result activation |
| Trash | `trash.rs`, `ui.rs` | Core | freedesktop.org Trash, cross-filesystem moves, restore, empty |
| Bookmarks | `bookmarks.rs`, `ui.rs` | Core | GTK bookmark file read/write and sidebar integration |
| Packaging/resources | `PKGBUILD`, `data/` | Partial | desktop entry, man page, icons, translations, schemas |

## Reference-specific hardening retained

`PATCH-NOTES.md` in the reference fork documents these requirements:

1. IPC handles split newline-framed reads, nonblocking clients, bounded
   records/requests/argument counts, and malformed requests without aborting.
2. Closing a tab or window disconnects callbacks for every view and releases
   active-view ownership.
3. Selection/status code tolerates empty snapshots during model updates, avoids
   plugins without a selection, and guards aggregate size arithmetic.
4. GTK 3 styling remains theme-adaptive and scoped.

The current Rust implementation addresses the first three points and uses
scoped CSS for the fourth.

## Implemented GTK surface

- Header navigation, search revealer, and application menu.
- Tabbed browsing with close buttons and editable location bar.
- Icon, compact (list-backed), detailed-list, and image-thumbnail views.
- Sidebar places and GTK bookmarks, with distinct empty/full Trash icons.
- Mounted volumes shown via `Gio::VolumeMonitor` (GVFS local mounts such as MTP
  when exposed as a FUSE path are browsable).
- Asynchronous scans with stale-result rejection and idle batching.
- Copy, cut, paste, rename, new folder, Trash, restore, permanent delete,
  properties (including an executable-bit toggle for scripts and AppImages),
  empty Trash, hidden-file toggle, sorting, and preferences.
- Item and empty-space context menus, including new file/folder, open in
  terminal, select all, sort, hidden files, paste, and folder properties.
- Application menu with an About dialog listing the application name, version,
  credits, and license.
- Single-instance forwarding for paths, `--new-win`, `--find-files`,
  `--desktop`, `--desktop-off`, `--desktop-pref`, and wallpaper options.
- Minimal desktop window with `~/Desktop` items and a wallpaper background.

## Implementation sequence

1. **Safe core** — complete: profile parsing, filters, directory model,
   operations, CLI parsing, bounded IPC records.
2. **File-operation correctness** — complete for local files: trash/restore,
   conflict-safe copy/move, recursive search, cancellation.
3. **GTK application shell** — current: windows, tabs, selection ownership,
   keyboard actions, menus, toolbar, preferences.
4. **File-view parity** — in progress: icon/details/thumbnail modes done;
   DnD with replace/skip conflict prompts and drop-target marking done; XDS,
   MIME actions, a full permissions editor, and a thumbnail cache remain.
5. **Desktop and devices** — partial: basic desktop window and wallpaper;
   icon positions, monitor layouts, volume monitoring remain.
6. **Integration and release** — in progress: local single-instance dispatch
   done; remote VFS, translations, desktop entry, man page, and packaging
   polish remain.

## Performance and safety gates

- No polling loop or idle wakeups when no work is pending.
- Directory scans are cancellable; stale scans are discarded after navigation.
- Directory reads and metadata work do not block the GTK main thread.
- Asynchronous result queues are bounded and inserted into views in batches.
- No file operation overwrites an existing path without an explicit policy.
- Symlinks are classified with `symlink_metadata`; recursive traversal does not
  follow links.
- Before claiming full parity, compare cold-open latency, 10k/100k-entry
  folders, idle CPU, memory after repeated navigation, selection updates, and
  lifecycle behavior against the same target machine and dataset.
