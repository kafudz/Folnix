# PCManFM Rust — parity work

This repository is an incremental Rust implementation targeting behavioral
compatibility with [`kafudz/pcmanfm`](https://github.com/kafudz/pcmanfm).

**This is not yet a GUI file manager.** The current release is a safe-core
milestone. It does not claim full PCManFM parity and deliberately reports
unimplemented GUI operations instead of silently doing nothing.

## Included in this milestone

- Rust 2021 crate with `#![forbid(unsafe_code)]`.
- INI-style configuration sections, unknown-key preservation, wallpaper modes,
  and atomic config writes.
- Reversible hidden-file filtering.
- Native `PathBuf`/`OsString` directory model, hidden-file filtering, stable
  sorting, symlink-aware classification, and cancellable directory scans.
- Conservative file copy/move/rename/remove primitives. Copy preserves symlinks
  and refuses existing destinations by default.
- Upstream-style command-line option parsing and help/version entry point.
- Bounded newline-framed IPC argument codec (1 MiB record, 16 MiB request,
  4,096 arguments).

## Build and test

```sh
cargo fmt --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run -- --help
```

No `unsafe` blocks or C FFI are permitted. The project currently has no
third-party crate dependencies.

## Important limitations

The following PCManFM systems are not implemented yet: GTK windows and tabs,
split panes, drag-and-drop/XDS, MIME associations and thumbnails, trash
specification, desktop icons and multi-monitor wallpapers, volume management,
GVFS/SFTP/SMB/FTP, preferences UI, search UI, translations, and live Unix-socket
single-instance dispatch. The IPC module in this milestone validates bounded
framing only; it is not yet a socket server.

See [`docs/PARITY_MATRIX.md`](docs/PARITY_MATRIX.md) for the subsystem mapping,
priority order, and test gates.
