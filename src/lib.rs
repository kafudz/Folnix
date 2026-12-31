#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod apps;
pub mod archive;
pub mod batch_rename;
pub mod bookmarks;
pub mod checksum;
pub mod cli;
pub mod config;
pub mod custom_actions;
pub mod dialogs;
pub mod dnd;
pub mod filemanager1;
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
pub use config::{AppConfig, ConfigError, Session, SidePaneMode, ViewMode, WallpaperMode};
pub use filter::HiddenFilter;
pub use model::{
    scan_directory, DirectoryScan, EntryKind, FileEntry, ScanCancellation, ScanError, SortField,
    SortOptions,
};
pub use search::{search, SearchOptions, SearchOutcome};
pub use trash::{TrashContext, TrashEntry};
