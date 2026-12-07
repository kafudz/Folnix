#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod cli;
pub mod config;
pub mod filter;
pub mod ipc;
pub mod model;
pub mod ops;
pub mod scheduler;
pub mod wallpaper;

pub use config::{AppConfig, ConfigError};
pub use filter::HiddenFilter;
pub use model::{scan_directory, DirectoryScan, EntryKind, FileEntry, ScanCancellation, ScanError, SortField, SortOptions};
