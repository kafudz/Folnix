//! Minimal, dependency-free configuration foundation.
//! Production port should add versioned schema migration and atomic persistence.

use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidLine { line: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub config_dir: PathBuf,
    pub show_hidden: bool,
    pub wallpaper: Option<PathBuf>,
    pub wallpaper_mode: WallpaperMode,
    values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperMode {
    Fill,
    Fit,
    Stretch,
    Center,
    Tile,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_dir: default_config_dir(),
            show_hidden: false,
            wallpaper: None,
            wallpaper_mode: WallpaperMode::Fill,
            values: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// Parse simple `key=value` records; malformed non-comment lines are errors.
    /// Hidden-file state is session state by design and is not loaded from disk.
    pub fn parse(input: &str, config_dir: PathBuf) -> Result<Self, ConfigError> {
        let mut cfg = Self { config_dir, ..Self::default() };
        for (idx, raw) in input.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(ConfigError::InvalidLine { line: idx + 1 });
            };
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() {
                return Err(ConfigError::InvalidLine { line: idx + 1 });
            }
            match key {
                "wallpaper" if !value.is_empty() => cfg.wallpaper = Some(PathBuf::from(value)),
                "wallpaper_mode" => cfg.wallpaper_mode = parse_mode(value),
                // Intentionally ignore persisted show_hidden to avoid surprise
                // hidden-file visibility across fresh launches.
                "show_hidden" => {}
                _ => { cfg.values.insert(key.to_owned(), value.to_owned()); }
            }
        }
        Ok(cfg)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }
}

fn parse_mode(s: &str) -> WallpaperMode {
    match s {
        "fit" => WallpaperMode::Fit,
        "stretch" => WallpaperMode::Stretch,
        "center" => WallpaperMode::Center,
        "tile" => WallpaperMode::Tile,
        _ => WallpaperMode::Fill,
    }
}

fn default_config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_files_default_off_even_if_old_config_says_on() {
        let cfg = AppConfig::parse("show_hidden=1\nwallpaper_mode=fit\n", PathBuf::from("/tmp/config"))
            .expect("valid config");
        assert!(!cfg.show_hidden);
        assert_eq!(cfg.wallpaper_mode, WallpaperMode::Fit);
    }

    #[test]
    fn rejects_malformed_lines_with_line_number() {
        assert_eq!(
            AppConfig::parse("ok=1\nbroken", PathBuf::from("/tmp")),
            Err(ConfigError::InvalidLine { line: 2 })
        );
    }
}
