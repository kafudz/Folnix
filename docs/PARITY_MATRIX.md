# PCManFM parity matrix

Behavioral reference: [`kafudz/pcmanfm`](https://github.com/kafudz/pcmanfm),
a fork of `lxde/pcmanfm`. The reference build currently declares C modules for
the main process, settings, window/UI, tabs, desktop, volumes, preferences,
single-instance IPC, and server connection. The reference manual additionally
documents the CLI, desktop manager, wallpapers, and profile files.

Status legend: **Core** = Rust behavior exists but not integrated into a UI;
**Partial** = only part of the contract exists; **Open** = not implemented.

| Reference subsystem | Rust target | Status | Remaining parity work |
|---|---|---:|---|
| `pcmanfm.c` | `main.rs`, `cli.rs` | Partial | daemon lifecycle, dispatch, X screen/role integration |
| `app-config.c` | `config.rs` | Partial | full profile schema, migration, GKeyFile compatibility |
| `main-win.c` | `ui/window.rs` (planned) | Open | GTK application, windows, actions, lifecycle |
| `modern-ui.c` | `ui/theme.rs` (planned) | Open | GTK 3 compact presentation and theme-adaptive styling |
| `tab-page.c` | `model.rs`, `ui/tab.rs` (planned) | Core | tab lifecycle, view state, selection/status plugins |
| `desktop.c` | `desktop/` (planned) | Open | desktop icons, position persistence, multi-monitor support |
| `volume-manager.c` | `volume/` (planned) | Open | mount/unmount/eject, removable media monitoring |
| `pref.c` | `ui/preferences.rs` (planned) | Open | preferences pages and persistent settings |
| `single-inst.c` | `ipc.rs`, `ipc/server.rs` (planned) | Partial | Unix socket, nonblocking clients, dispatch, peer lifecycle |
| `connect-server.c` | `vfs/remote.rs` (planned) | Open | SFTP/SMB/FTP credentials and network locations |
| File view / libfm | `model.rs`, `ops.rs` | Partial | thumbnails, MIME, icon/list views, DnD/XDS, permissions |
| Search | `search/` (planned) | Open | recursive search, cancellation, UI and result activation |
| Trash | `trash/` (planned) | Open | freedesktop.org Trash spec, cross-filesystem rules, restore |
| Packaging/resources | `PKGBUILD`, `data/` (planned) | Partial | desktop files, icons, man page, translations, schemas |

## Reference-specific hardening that must be retained

The current C fork's `PATCH-NOTES.md` documents these requirements:

1. IPC must handle split newline-framed reads; use nonblocking clients and
   bounded records/requests/argument counts; malformed requests must not abort
   the application.
2. Closing a tab or window must disconnect callbacks for every view, including
   secondary split panes, and release active-view ownership.
3. Selection/status code must tolerate null or empty snapshots during model
   updates, avoid running plugins without a selection, and guard aggregate
   size arithmetic against overflow.
4. GTK 3 styling must remain theme-adaptive and scoped so GTK 2 compatibility
   is not unintentionally changed.

The current Rust IPC module implements only the encoding/validation limits.
The UI lifecycle and dispatch work are still open.

## Implementation sequence

1. **Safe core** (current): profile parsing, filters, directory model, operations,
   CLI parsing, bounded IPC records.
2. **File-operation correctness**: trash/restore, conflict resolution,
   recursive search, metadata caching/invalidation, operation cancellation.
3. **GTK application shell**: windows, tabs, split panes, selection ownership,
   keyboard actions, menus and toolbar.
4. **File-view parity**: icon/details modes, thumbnails, MIME associations,
   drag-and-drop/XDS, bookmarks and non-UTF-8 paths.
5. **Desktop and devices**: desktop icon manager, independent monitor layouts,
   wallpaper behavior, volume monitoring and mount/eject.
6. **Integration and release**: remote VFS, preferences, translations,
   single-instance socket server, desktop entries, man page, Arch package.

## Performance and safety gates

- No polling loop or idle wakeups when no work is pending.
- Directory scans are cancellable; stale scans must be discarded after navigation.
- Directory reads and metadata work must not block the GTK main thread.
- All asynchronous result queues must be bounded and coalesce redundant updates.
- No file operation may overwrite an existing path without an explicit policy.
- Symlinks must be classified with `symlink_metadata`; traversal must not
  accidentally follow links.
- Before claiming parity, compare cold-open latency, 10k/100k-entry folders,
  idle CPU, memory after repeated navigation, selection updates, and lifecycle
  behavior against the same target machine and dataset.
