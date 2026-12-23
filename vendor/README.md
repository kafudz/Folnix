# Vendored crates

`glib/` is glib 0.18.5 (MIT, see `glib/LICENSE`) with one change: the
upstream fix for RUSTSEC-2024-0429 in `src/variant_iter.rs`
(`VariantStrIter::impl_get` now passes `&mut p`). The GTK 3 bindings
cannot move past glib 0.18. Benches and tests are omitted.

Remove this directory and the `[patch.crates-io]` entry once the
project leaves gtk-rs 0.18.
Its crate root also has `#![allow(warnings)]`, matching how Cargo treats registry crates.
