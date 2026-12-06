# PCManFM Rust rewrite foundation

A safe, dependency-free Rust foundation extracted from a review of the uploaded PCManFM 1.4.0 source snapshot.

This is intentionally not mislabeled as a complete file manager: it provides tested core contracts while the GTK/libfm-dependent application is migrated in staged phases.

## Build and test
```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Safety policy
- `#![forbid(unsafe_code)]`
- no C source or FFI in this crate
- no background polling
- explicit bounded work budget
- hidden-file toggle is reversible and has one state source
- generated feh command quotes filenames safely

See `docs/PORT_PLAN.md` for source inventory, rewrite gates, and performance acceptance criteria.
