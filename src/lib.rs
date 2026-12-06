#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

pub mod config;
pub mod filter;
pub mod scheduler;
pub mod wallpaper;

pub use config::{AppConfig, ConfigError};
pub use filter::HiddenFilter;
