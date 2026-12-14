#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod archive;
pub mod bookmarks;
pub mod cli;
pub mod config;
pub mod dialogs;
pub mod dnd;
pub mod filter;
pub mod format;
pub mod i18n;
pub mod ipc;
pub mod model;
pub mod ops;
pub mod process;
pub mod properties;
pub mod scheduler;
pub mod search;
pub mod thumbs;
pub mod transfer;
pub mod trash;
pub mod ui;
pub mod wallpaper;

pub use bookmarks::{Bookmark, Bookmarks};
pub use config::{AppConfig, ConfigError, SidePaneMode, ViewMode, WallpaperMode};
pub use filter::HiddenFilter;
pub use model::{
    scan_directory, DirectoryScan, EntryKind, FileEntry, ScanCancellation, ScanError, SortField,
    SortOptions,
};
pub use search::{search, SearchOptions, SearchOutcome};
pub use trash::{TrashContext, TrashEntry};

/// Serializes the few tests that initialise GTK: gtk-rs panics if
/// GTK is initialised from two different threads, and the test
/// harness runs tests on separate threads. Use together:
/// `let _guard = crate::GTK_TEST_LOCK.lock()...;` then
/// `if !crate::gtk_test_claim() { return; }` — the first test to
/// claim initialises GTK on its thread, later ones skip.
#[cfg(test)]
pub(crate) static GTK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
static GTK_TEST_CLAIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn gtk_test_claim() -> bool {
    use std::sync::atomic::Ordering;
    !GTK_TEST_CLAIMED.swap(true, Ordering::SeqCst)
}
