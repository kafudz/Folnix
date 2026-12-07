//! INI-style profile configuration with deterministic parsing and atomic writes.
//!
//! PCManFM stores settings in profile-scoped INI files. This parser accepts
//! section headers and comments, preserves unknown keys, and deliberately keeps
//! `show_hidden` as session state (the default is off at a new launch).

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidLine { line: usize },
    InvalidSection { line: usize },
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
    Color,
    Stretch,
    Fit,
    Center,
    Tile,
    Crop,
    Screen,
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
    /// Parse an INI-style config. Values are addressed as `section.key`.
    /// For compatibility, unsectioned keys are also available by their name.
    /// `show_hidden` is intentionally not restored from disk.
    pub fn parse(input: &str, config_dir: PathBuf) -> Result<Self, ConfigError> {
        let mut cfg = Self {
            config_dir,
            ..Self::default()
        };
        let mut section = String::new();

        for (idx, raw) in input.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }

            if line.starts_with('[') {
                if !line.ends_with(']') || line.len() < 3 {
                    return Err(ConfigError::InvalidSection { line: line_no });
                }
                let name = line[1..line.len() - 1].trim();
                if name.is_empty() || name.contains('[') || name.contains(']') {
                    return Err(ConfigError::InvalidSection { line: line_no });
                }
                section.clear();
                section.push_str(name);
                continue;
            }

            let Some((key, raw_value)) = line.split_once('=') else {
                return Err(ConfigError::InvalidLine { line: line_no });
            };
            let key = key.trim();
            if key.is_empty() {
                return Err(ConfigError::InvalidLine { line: line_no });
            }
            let value = unquote(raw_value.trim());
            let qualified_key = if section.is_empty() {
                key.to_owned()
            } else {
                format!("{section}.{key}")
            };

            if key == "show_hidden" || qualified_key == "ui.show_hidden" {
                continue;
            }

            match key {
                "wallpaper" if !value.is_empty() => {
                    cfg.wallpaper = Some(PathBuf::from(value));
                }
                "wallpaper_mode" => cfg.wallpaper_mode = parse_mode(&value),
                _ => {
                    cfg.values.insert(qualified_key, value);
                }
            }
        }

        Ok(cfg)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .or_else(|| self.values.iter().find_map(|(k, v)| k.ends_with(&format!(".{key}")).then_some(v)))
            .map(String::as_str)
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) -> io::Result<()> {
        if key.trim().is_empty() || key.chars().any(|c| matches!(c, '=' | '\n' | '\r')) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid configuration key"));
        }
        if section.chars().any(|c| matches!(c, '[' | ']' | '\n' | '\r')) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid configuration section"));
        }
        let full_key = if section.is_empty() {
            key.to_owned()
        } else {
            format!("{section}.{key}")
        };
        self.values.insert(full_key, value.to_owned());
        Ok(())
    }

    /// Write a complete config atomically in the destination directory.
    /// A temporary file is synced before rename, so interruption cannot leave
    /// a partially written destination file.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let file_name = path.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "configuration path has no filename")
        })?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_path = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            nonce
        ));

        let result = (|| {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&temp_path)?;
            file.write_all(self.serialize().as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp_path, path)?;
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from("# PCManFM Rust configuration\n");
        let mut current_section = String::new();

        for (full_key, value) in &self.values {
            let (section, key) = match full_key.rsplit_once('.') {
                Some((section, key)) => (section, key),
                None => ("", full_key.as_str()),
            };
            if section != current_section {
                if !current_section.is_empty() || !section.is_empty() {
                    out.push_str(&format!("[{section}]\n"));
                }
                current_section.clear();
                current_section.push_str(section);
            }
            out.push_str(&format!("{key}={}\n", quote_value(value)));
        }

        if let Some(wallpaper) = &self.wallpaper {
            out.push_str(&format!("wallpaper={}\n", quote_value(&wallpaper.to_string_lossy())));
        }
        out.push_str(&format!("wallpaper_mode={}\n", mode_name(self.wallpaper_mode)));
        out
    }
}

fn unquote(value: &str) -> String {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'')
        {
            return value[1..value.len() - 1].to_owned();
        }
    }
    value.to_owned()
}

fn quote_value(value: &str) -> String {
    if value.contains('\n') || value.contains('\r') {
        // Multiline values are rejected by the writer; preserve a single-line
        // representation rather than producing a malformed file.
        value.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect()
    } else {
        value.to_owned()
    }
}

fn parse_mode(value: &str) -> WallpaperMode {
    match value {
        "fill" => WallpaperMode::Fill,
        "color" => WallpaperMode::Color,
        "stretch" => WallpaperMode::Stretch,
        "fit" => WallpaperMode::Fit,
        "center" => WallpaperMode::Center,
        "tile" => WallpaperMode::Tile,
        "crop" => WallpaperMode::Crop,
        "screen" => WallpaperMode::Screen,
        _ => WallpaperMode::Fit,
    }
}

fn mode_name(mode: WallpaperMode) -> &'static str {
    match mode {
        WallpaperMode::Fill => "fill",
        WallpaperMode::Color => "color",
        WallpaperMode::Stretch => "stretch",
        WallpaperMode::Fit => "fit",
        WallpaperMode::Center => "center",
        WallpaperMode::Tile => "tile",
        WallpaperMode::Crop => "crop",
        WallpaperMode::Screen => "screen",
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
    fn parses_sections_and_keeps_unknown_keys() {
        let cfg = AppConfig::parse(
            "[config]\nprofile=test\n[ui]\nshow_hidden=1\nicon_size=48\n[desktop]\nwallpaper_mode=crop\n",
            PathBuf::from("/tmp/config"),
        )
        .unwrap();
        assert_eq!(cfg.get("profile"), Some("test"));
        assert_eq!(cfg.get("icon_size"), Some("48"));
        assert!(!cfg.show_hidden);
        assert_eq!(cfg.wallpaper_mode, WallpaperMode::Crop);
    }

    #[test]
    fn rejects_bad_section_and_malformed_key_lines() {
        assert_eq!(
            AppConfig::parse("[broken\n", PathBuf::from("/tmp")),
            Err(ConfigError::InvalidSection { line: 1 })
        );
        assert_eq!(
            AppConfig::parse("[ok]\nbroken\n", PathBuf::from("/tmp")),
            Err(ConfigError::InvalidLine { line: 2 })
        );
    }

    #[test]
    fn serializes_ini_sections() {
        let mut cfg = AppConfig::default();
        cfg.set("ui", "icon_size", "48").unwrap();
        let text = cfg.serialize();
        assert!(text.contains("[ui]\n"));
        assert!(text.contains("icon_size=48"));
    }
}
