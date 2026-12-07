# PCManFM Rust rewrite: migration plan

## Source baseline (uploaded snapshot)
- Project reports PCManFM 1.4.0 in `configure.ac`.
- Build currently uses Autotools, GTK (GTK2 default or GTK3 option), GLib/GIO, X11, libfm and libfm-gtk.
- C subsystems in this snapshot include app config, desktop UI/desktop, main window/UI, tab pages, preferences, volume manager, single-instance IPC and connect-server handling.

## Rust-only acceptance gate
A release is not a Rust-only rewrite while the application links to libfm/libfm-gtk or includes C application modules. The end state requires Rust implementations or Rust-native dependencies for:
1. GTK application/window/menu/preferences UI and localization
2. File metadata, directory enumeration, sorting, thumbnails and view models
3. Desktop icon placement, desktop actions and wallpaper configuration
4. Mount/unmount, removable media, GIO/VFS integrations
5. Profile/config migration, single-instance IPC, command-line compatibility
6. Search, network locations and permissions/error UX

## Safe incremental sequence
- Phase 0 (this archive): dependency-free safe core contracts and tests.
- Phase 1: establish observable compatibility tests against current PCManFM behavior.
- Phase 2: port config/profile, hidden-file state, path and command-line models.
- Phase 3: port file enumeration and metadata using bounded, cancellable workers.
- Phase 4: implement UI with a Rust-native GTK binding; avoid FFI wrappers to C app logic.
- Phase 5: desktop, volume, IPC, search and plugin replacement.
- Phase 6: parity, accessibility, packaging and performance gate; remove C source/build entirely.

## CPU and memory performance gates
- No busy-waiting or unbounded periodic refresh.
- Event-driven filesystem updates; coalesce bursts.
- Bounded worker queue and bounded per-frame UI work (default budget is 128 items / 8 ms).
- Cancel stale directory scans when navigation changes.
- Avoid duplicate metadata/stat calls; cache with explicit invalidation.
- Benchmark idle CPU, cold directory open, 10k/100k entries, memory at idle and after navigation churn.
- Compare to baseline on same machine and dataset; do not claim performance wins without measurements.

## Status
Phases 0–4 are represented in the tree: the safe core, config/profile model,
cancellable directory model, GTK 3 application shell, tabs, views, local file
operations, search, Trash, bookmarks, preferences, and single-instance IPC.
Phase 5 is partially complete (minimal desktop and wallpaper); volume management,
full desktop behavior, remote VFS, DnD/XDS, and localization remain open. This is
a usable local file manager, not yet a full PCManFM replacement.
