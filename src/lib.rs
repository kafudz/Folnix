#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod archive;
pub mod bookmarks;
pub mod cli;
pub mod config;
pub mod filter;
pub mod ipc;
pub mod model;
pub mod ops;
pub mod scheduler;
pub mod search;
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
