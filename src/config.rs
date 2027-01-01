//! INI-style profile configuration with deterministic parsing and atomic writes.
//!
//! Settings are stored in profile-scoped INI files. This parser accepts
//! section headers and comments, preserves unknown keys, and deliberately keeps
//! `show_hidden` as session state (the default is off at a new launch).
//!
//! Profile layout: `$XDG_CONFIG_HOME/folnix/<name>/folnix.conf`.
//! Earlier layouts are read as fallbacks when the new path does not
//! exist: `rustfm/<name>/rustfm.conf` (pre-Folnix name) and
//! `pcmanfm/<name>/pcmanfm.conf` (the original project name). The
//! legacy flat `<name>.conf` file is also accepted, so existing
//! installations keep working.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::bookmarks;
use crate::model::{SortField, SortOptions};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidLine { line: usize },
    InvalidSection { line: usize },
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub config_dir: PathBuf,
    pub show_hidden: bool,
    pub wallpaper: Option<PathBuf>,
    pub wallpaper_mode: WallpaperMode,
    pub view_mode: ViewMode,
    /// Icon zoom step. Zero is the default size; negative values shrink and
    /// positive values enlarge icons in the icon, thumbnail, and list views.
    pub icon_zoom: i32,
    pub sort: SortOptions,
    pub window_width: i32,
    pub window_height: i32,
    pub window_x: i32,
    pub window_y: i32,
    pub window_position_saved: bool,
    pub window_maximized: bool,
    pub side_pane_mode: SidePaneMode,
    pub side_pane_width: i32,
    pub show_side_pane: bool,
    pub show_toolbar: bool,
    pub show_location_bar: bool,
    pub show_statusbar: bool,
    pub show_tabs: bool,
    pub single_click: bool,
    pub use_trash: bool,
    pub confirm_delete: bool,
    /// User-chosen terminal command for "Open in Terminal" (empty = auto-detect).
    pub terminal_command: String,
    /// Reopen the last tabs, panes, hidden-file setting and window size
    /// at the next launch. Off means a fresh window on the home folder.
    pub remember_state: bool,
    values: BTreeMap<String, String>,
}

/// Open tabs and panes, restored at launch when "Remember last state"
/// is on. Index 0 is the main pane, 1 the second pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    pub tabs: [Vec<PathBuf>; 2],
    pub active: [usize; 2],
    pub dual: bool,
    pub show_hidden: bool,
    /// Divider position between the panes, in thousandths of the width.
    pub split_permille: u32,
}

impl Session {
    /// Cap on restored tabs per pane, so a hand-edited file cannot
    /// make startup open thousands of folders.
    pub const MAX_TABS: usize = 32;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Icon,
    Compact,
    Detailed,
    Thumbnail,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Icon => "icon",
            Self::Compact => "compact",
            Self::Detailed => "detailed",
            Self::Thumbnail => "thumbnail",
        }
    }

    pub fn from_config(value: &str) -> Self {
        match value {
            "compact" => Self::Compact,
            "detailed" | "list" => Self::Detailed,
            "thumbnail" | "thumbnails" => Self::Thumbnail,
            _ => Self::Icon,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidePaneMode {
    Places,
    DirectoryTree,
    None,
}

impl SidePaneMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Places => "places",
            Self::DirectoryTree => "directory-tree",
            Self::None => "none",
        }
    }

    pub fn from_config(value: &str) -> Self {
        match value {
            "directory-tree" | "tree" => Self::DirectoryTree,
            "none" => Self::None,
            _ => Self::Places,
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut config = Self {
            config_dir: default_profile_dir("default"),
            show_hidden: false,
            wallpaper: None,
            wallpaper_mode: WallpaperMode::Fill,
            view_mode: ViewMode::Icon,
            icon_zoom: 0,
            sort: SortOptions::default(),
            window_width: 960,
            window_height: 620,
            window_x: 0,
            window_y: 0,
            window_position_saved: false,
            window_maximized: false,
            side_pane_mode: SidePaneMode::Places,
            side_pane_width: 180,
            show_side_pane: true,
            show_toolbar: true,
            show_location_bar: true,
            show_statusbar: true,
            show_tabs: true,
            single_click: false,
            use_trash: true,
            confirm_delete: true,
            terminal_command: String::new(),
            remember_state: true,
            values: BTreeMap::new(),
        };
        config.write_defaults();
        config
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

            cfg.apply_known(&section, key, &value);
            if !matches!(key, "wallpaper" | "wallpaper_mode") {
                cfg.values.insert(qualified_key, value);
            }
        }

        Ok(cfg)
    }

    pub fn load_profile(profile: Option<&OsStr>) -> Result<Self, ConfigError> {
        let name = profile_name(profile);
        let path = profile_config_path(&name);
        let mut config = if path.exists() {
            let text =
                fs::read_to_string(&path).map_err(|error| ConfigError::Io(error.to_string()))?;
            Self::parse(&text, path.parent().unwrap_or(Path::new(".")).to_path_buf())?
        } else if let Some(legacy_named) = legacy_named_profile_config_paths(&name)
            .into_iter()
            .find(|candidate| candidate.exists())
        {
            let text = fs::read_to_string(&legacy_named)
                .map_err(|error| ConfigError::Io(error.to_string()))?;
            let mut config = Self::parse(
                &text,
                legacy_named
                    .parent()
                    .unwrap_or(Path::new("."))
                    .to_path_buf(),
            )?;
            config.config_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
            config
        } else {
            let legacy = legacy_profile_config_path(&name);
            if legacy.exists() {
                let text = fs::read_to_string(&legacy)
                    .map_err(|error| ConfigError::Io(error.to_string()))?;
                let mut config = Self::parse(
                    &text,
                    legacy.parent().unwrap_or(Path::new(".")).to_path_buf(),
                )?;
                config.config_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
                config
            } else {
                Self {
                    config_dir: path.parent().unwrap_or(Path::new(".")).to_path_buf(),
                    ..Self::default()
                }
            }
        };
        config.write_defaults();
        Ok(config)
    }

    pub fn save_profile(&self, profile: Option<&OsStr>) -> io::Result<()> {
        let path = profile_config_path(&profile_name(profile));
        self.write_atomic(&path)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .or_else(|| {
                self.values
                    .iter()
                    .find_map(|(k, v)| k.ends_with(&format!(".{key}")).then_some(v))
            })
            .map(String::as_str)
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) -> io::Result<()> {
        if key.trim().is_empty() || key.chars().any(|c| matches!(c, '=' | '\n' | '\r')) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid configuration key",
            ));
        }
        if section
            .chars()
            .any(|c| matches!(c, '[' | ']' | '\n' | '\r'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid configuration section",
            ));
        }
        let full_key = if section.is_empty() {
            key.to_owned()
        } else {
            format!("{section}.{key}")
        };
        self.apply_known(section, key, value);
        self.values.insert(full_key, value.to_owned());
        Ok(())
    }

    /// Write a complete config atomically in the destination directory.
    /// A temporary file is synced before rename, so interruption cannot leave
    /// a partially written destination file.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let file_name = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "configuration path has no filename",
            )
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
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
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
        let mut values = self.values.clone();
        values.insert("ui.view_mode".into(), self.view_mode.as_str().into());
        values.insert("ui.icon_zoom".into(), self.icon_zoom.to_string());
        values.insert("ui.sort".into(), sort_to_config(self.sort));
        values.insert("ui.win_width".into(), self.window_width.to_string());
        values.insert("ui.win_height".into(), self.window_height.to_string());
        values.insert("ui.win_x".into(), self.window_x.to_string());
        values.insert("ui.win_y".into(), self.window_y.to_string());
        values.insert(
            "ui.win_pos_saved".into(),
            bool_int(self.window_position_saved).to_string(),
        );
        values.insert(
            "ui.maximized".into(),
            bool_int(self.window_maximized).to_string(),
        );
        values.insert(
            "ui.side_pane_mode".into(),
            self.side_pane_mode.as_str().into(),
        );
        values.insert(
            "ui.side_pane_width".into(),
            self.side_pane_width.to_string(),
        );
        values.insert(
            "ui.show_side_pane".into(),
            bool_int(self.show_side_pane).to_string(),
        );
        values.insert(
            "ui.show_toolbar".into(),
            bool_int(self.show_toolbar).to_string(),
        );
        values.insert(
            "ui.show_location_bar".into(),
            bool_int(self.show_location_bar).to_string(),
        );
        values.insert(
            "ui.show_statusbar".into(),
            bool_int(self.show_statusbar).to_string(),
        );
        values.insert("ui.show_tabs".into(), bool_int(self.show_tabs).to_string());
        values.insert(
            "ui.single_click".into(),
            bool_int(self.single_click).to_string(),
        );
        values.insert("ui.use_trash".into(), bool_int(self.use_trash).to_string());
        values.insert(
            "ui.confirm_delete".into(),
            bool_int(self.confirm_delete).to_string(),
        );
        values.insert("ui.terminal".into(), self.terminal_command.clone());
        values.insert(
            "ui.remember_state".into(),
            bool_int(self.remember_state).to_string(),
        );

        let mut out = String::from("# Folnix configuration\n");
        let mut current_section: Option<String> = None;

        for (full_key, value) in &values {
            let (section, key) = match full_key.rsplit_once('.') {
                Some((section, key)) => (section, key),
                None => ("", full_key.as_str()),
            };
            if current_section.as_deref() != Some(section) {
                if current_section.is_some() || !section.is_empty() {
                    out.push_str(&format!("[{section}]\n"));
                }
                current_section = Some(section.to_owned());
            }
            out.push_str(&format!("{key}={}\n", quote_value(value)));
        }

        if let Some(wallpaper) = &self.wallpaper {
            out.push_str(&format!(
                "wallpaper={}\n",
                quote_value(&wallpaper.to_string_lossy())
            ));
        }
        out.push_str(&format!(
            "wallpaper_mode={}\n",
            mode_name(self.wallpaper_mode)
        ));
        out
    }

    /// The tabs and panes saved by [`AppConfig::set_session`].
    pub fn session(&self) -> Session {
        let read = |key: &str| self.values.get(&format!("session.{key}"));
        let number = |key: &str| read(key).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let mut session = Session {
            dual: read("dual").is_some_and(|v| v == "1"),
            show_hidden: read("show_hidden_files").is_some_and(|v| v == "1"),
            split_permille: read("split").and_then(|v| v.parse().ok()).unwrap_or(500),
            ..Session::default()
        };
        for pane in 0..2 {
            let count = number(&format!("pane{pane}_count")).min(Session::MAX_TABS);
            session.tabs[pane] = (0..count)
                .filter_map(|tab| read(&format!("pane{pane}_tab{tab}")))
                .map(|value| bookmarks::uri_to_path(value).unwrap_or_else(|| PathBuf::from(value)))
                .collect();
            session.active[pane] = number(&format!("pane{pane}_active"));
        }
        session
    }

    /// Replace the saved tabs and panes. Folders are stored as
    /// `file://` URIs so any path, spaces and newlines included,
    /// survives the line-based file format.
    pub fn set_session(&mut self, session: &Session) {
        self.clear_session();
        let mut put = |key: String, value: String| {
            self.values.insert(format!("session.{key}"), value);
        };
        put("dual".into(), bool_int(session.dual).to_string());
        put(
            "show_hidden_files".into(),
            bool_int(session.show_hidden).to_string(),
        );
        put("split".into(), session.split_permille.to_string());
        for pane in 0..2 {
            let tabs = &session.tabs[pane];
            let count = tabs.len().min(Session::MAX_TABS);
            put(format!("pane{pane}_count"), count.to_string());
            put(
                format!("pane{pane}_active"),
                session.active[pane].to_string(),
            );
            for (index, path) in tabs.iter().take(count).enumerate() {
                // Virtual places (trash://) look relative; keep as is.
                let value = if path.is_absolute() {
                    bookmarks::path_to_uri(path)
                } else {
                    path.to_string_lossy().into_owned()
                };
                put(format!("pane{pane}_tab{index}"), value);
            }
        }
    }

    pub fn clear_session(&mut self) {
        self.values.retain(|key, _| !key.starts_with("session."));
    }

    fn apply_known(&mut self, section: &str, key: &str, value: &str) {
        match (section, key) {
            ("", "wallpaper") if !value.is_empty() => self.wallpaper = Some(PathBuf::from(value)),
            ("", "wallpaper_mode") | ("desktop", "wallpaper_mode") => {
                self.wallpaper_mode = parse_mode(value);
            }
            ("ui", "view_mode") => self.view_mode = ViewMode::from_config(value),
            ("ui", "icon_zoom") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.icon_zoom = value.clamp(-4, 4);
                }
            }
            ("ui", "sort") => self.sort = sort_from_config(value),
            ("ui", "win_width") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.window_width = value.clamp(320, 16_384);
                }
            }
            ("ui", "win_height") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.window_height = value.clamp(240, 16_384);
                }
            }
            ("ui", "win_x") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.window_x = value.clamp(-16_384, 16_384);
                }
            }
            ("ui", "win_y") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.window_y = value.clamp(-16_384, 16_384);
                }
            }
            ("ui", "win_pos_saved") => {
                self.window_position_saved = parse_bool(value).unwrap_or(self.window_position_saved)
            }
            ("ui", "maximized") => {
                self.window_maximized = parse_bool(value).unwrap_or(self.window_maximized)
            }
            ("ui", "side_pane_mode") => self.side_pane_mode = SidePaneMode::from_config(value),
            ("ui", "side_pane_width") | ("ui", "splitter_pos") => {
                if let Ok(value) = value.parse::<i32>() {
                    self.side_pane_width = value.clamp(80, 4096);
                }
            }
            ("ui", "show_side_pane") => {
                self.show_side_pane = parse_bool(value).unwrap_or(self.show_side_pane)
            }
            ("ui", "show_toolbar") => {
                self.show_toolbar = parse_bool(value).unwrap_or(self.show_toolbar)
            }
            ("ui", "show_location_bar") => {
                self.show_location_bar = parse_bool(value).unwrap_or(self.show_location_bar)
            }
            ("ui", "show_statusbar") => {
                self.show_statusbar = parse_bool(value).unwrap_or(self.show_statusbar)
            }
            ("ui", "show_tabs") | ("ui", "always_show_tabs") => {
                self.show_tabs = parse_bool(value).unwrap_or(self.show_tabs)
            }
            ("ui", "single_click") => {
                self.single_click = parse_bool(value).unwrap_or(self.single_click)
            }
            ("ui", "use_trash") => self.use_trash = parse_bool(value).unwrap_or(self.use_trash),
            ("ui", "confirm_delete") => {
                self.confirm_delete = parse_bool(value).unwrap_or(self.confirm_delete)
            }
            ("ui", "remember_state") => {
                self.remember_state = parse_bool(value).unwrap_or(self.remember_state)
            }
            ("ui", "terminal") => {
                self.terminal_command = value.trim().to_owned();
            }
            _ => {}
        }
    }

    fn write_defaults(&mut self) {
        self.set("ui", "view_mode", self.view_mode.as_str()).ok();
        self.set("ui", "icon_zoom", &self.icon_zoom.to_string())
            .ok();
        self.set("ui", "sort", &sort_to_config(self.sort)).ok();
        self.set("ui", "win_width", &self.window_width.to_string())
            .ok();
        self.set("ui", "win_height", &self.window_height.to_string())
            .ok();
        self.set("ui", "win_x", &self.window_x.to_string()).ok();
        self.set("ui", "win_y", &self.window_y.to_string()).ok();
        self.set(
            "ui",
            "win_pos_saved",
            &bool_int(self.window_position_saved).to_string(),
        )
        .ok();
        self.set(
            "ui",
            "maximized",
            &bool_int(self.window_maximized).to_string(),
        )
        .ok();
        self.set("ui", "side_pane_mode", self.side_pane_mode.as_str())
            .ok();
        self.set("ui", "side_pane_width", &self.side_pane_width.to_string())
            .ok();
        self.set(
            "ui",
            "show_side_pane",
            &bool_int(self.show_side_pane).to_string(),
        )
        .ok();
        self.set(
            "ui",
            "show_toolbar",
            &bool_int(self.show_toolbar).to_string(),
        )
        .ok();
        self.set(
            "ui",
            "show_location_bar",
            &bool_int(self.show_location_bar).to_string(),
        )
        .ok();
        self.set(
            "ui",
            "show_statusbar",
            &bool_int(self.show_statusbar).to_string(),
        )
        .ok();
        self.set("ui", "show_tabs", &bool_int(self.show_tabs).to_string())
            .ok();
        self.set(
            "ui",
            "single_click",
            &bool_int(self.single_click).to_string(),
        )
        .ok();
        self.set("ui", "use_trash", &bool_int(self.use_trash).to_string())
            .ok();
        self.set(
            "ui",
            "confirm_delete",
            &bool_int(self.confirm_delete).to_string(),
        )
        .ok();
        self.set("ui", "terminal", &self.terminal_command.clone())
            .ok();
    }
}

fn profile_name(profile: Option<&OsStr>) -> String {
    profile
        .and_then(OsStr::to_str)
        .filter(|name| !name.trim().is_empty())
        .map(sanitize_profile_name)
        .unwrap_or_else(|| "default".to_owned())
}

fn sanitize_profile_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn named_config_root(app_dir: &str) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join(app_dir)
}

fn default_config_root() -> PathBuf {
    named_config_root("folnix")
}

pub fn default_profile_dir(profile: &str) -> PathBuf {
    default_config_root().join(sanitize_profile_name(profile))
}

pub fn profile_config_path(profile: &str) -> PathBuf {
    default_profile_dir(profile).join("folnix.conf")
}

/// Pre-rename locations, still read as fallbacks when the new path
/// does not exist (existing users' preferences carry over), most
/// recent name first.
fn legacy_named_profile_config_paths(profile: &str) -> Vec<PathBuf> {
    let profile = sanitize_profile_name(profile);
    vec![
        named_config_root("rustfm")
            .join(&profile)
            .join("rustfm.conf"),
        named_config_root("pcmanfm")
            .join(&profile)
            .join("pcmanfm.conf"),
    ]
}

fn legacy_profile_config_path(profile: &str) -> PathBuf {
    default_config_root().join(format!("{profile}.conf"))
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
        value
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect()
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

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn bool_int(value: bool) -> u8 {
    u8::from(value)
}

fn sort_to_config(sort: SortOptions) -> String {
    let field = match sort.field {
        SortField::Name => "name",
        SortField::Size => "size",
        SortField::Modified => "mtime",
        SortField::Type => "type",
    };
    format!(
        "{field};{};",
        if sort.ascending {
            "ascending"
        } else {
            "descending"
        }
    )
}

fn sort_from_config(value: &str) -> SortOptions {
    let mut parts = value.split(';');
    let field = match parts.next().unwrap_or("name") {
        "size" => SortField::Size,
        "mtime" | "modified" => SortField::Modified,
        "type" => SortField::Type,
        _ => SortField::Name,
    };
    let ascending = !matches!(parts.next(), Some("descending") | Some("desc"));
    SortOptions {
        field,
        ascending,
        directories_first: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_and_keeps_unknown_keys() {
        let cfg = AppConfig::parse(
            "[config]\nprofile=test\n[ui]\nshow_hidden=1\nicon_size=48\nview_mode=detailed\nsort=mtime;descending;\n[desktop]\nwallpaper_mode=crop\n",
            PathBuf::from("/tmp/config"),
        )
        .unwrap();
        assert_eq!(cfg.get("profile"), Some("test"));
        assert_eq!(cfg.get("icon_size"), Some("48"));
        assert!(!cfg.show_hidden);
        assert_eq!(cfg.wallpaper_mode, WallpaperMode::Crop);
        assert_eq!(cfg.view_mode, ViewMode::Detailed);
        assert_eq!(cfg.sort.field, SortField::Modified);
        assert!(!cfg.sort.ascending);
    }

    #[test]
    fn parses_upstream_geometry_and_tab_aliases() {
        let cfg = AppConfig::parse(
            "[ui]\nwin_width=1000\nwin_height=700\nsplitter_pos=227\nalways_show_tabs=0\nside_pane_mode=places\nview_mode=thumbnail\nicon_zoom=2\nsort=size;descending;\n",
            PathBuf::from("/tmp/config"),
        )
        .unwrap();
        assert_eq!(cfg.window_width, 1000);
        assert_eq!(cfg.window_height, 700);
        assert_eq!(cfg.side_pane_width, 227);
        assert!(!cfg.show_tabs);
        assert_eq!(cfg.side_pane_mode, SidePaneMode::Places);
        assert_eq!(cfg.view_mode, ViewMode::Thumbnail);
        assert_eq!(cfg.icon_zoom, 2);
        assert_eq!(cfg.sort.field, SortField::Size);
        assert!(!cfg.sort.ascending);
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
    fn serializes_ini_sections_and_round_trips_known_fields() {
        let mut cfg = AppConfig::default();
        cfg.set("ui", "icon_size", "48").unwrap();
        cfg.view_mode = ViewMode::Compact;
        cfg.icon_zoom = -2;
        cfg.sort = SortOptions {
            field: SortField::Size,
            ascending: false,
            directories_first: true,
        };
        cfg.window_width = 1234;
        let text = cfg.serialize();
        assert!(text.contains("[ui]\n"));
        assert!(text.contains("icon_size=48"));
        assert!(text.contains("view_mode=compact"));
        assert!(text.contains("icon_zoom=-2"));
        assert!(text.contains("sort=size;descending;"));
        let parsed = AppConfig::parse(&text, PathBuf::from("/tmp")).unwrap();
        assert_eq!(parsed.view_mode, ViewMode::Compact);
        assert_eq!(parsed.icon_zoom, -2);
        assert_eq!(parsed.window_width, 1234);
        assert_eq!(parsed.sort.field, SortField::Size);
        assert!(!parsed.sort.ascending);
    }

    #[test]
    fn profile_names_cannot_escape_the_config_directory() {
        assert_eq!(sanitize_profile_name("../etc/passwd"), ".._etc_passwd");
    }

    #[test]
    fn session_round_trips_through_the_file_format() {
        let mut cfg = AppConfig::default();
        let session = Session {
            tabs: [
                vec![
                    PathBuf::from("/tmp/a folder "),
                    PathBuf::from("/tmp/\"quoted\""),
                    PathBuf::from("trash://"),
                ],
                vec![PathBuf::from("/tmp/two\nlines")],
            ],
            active: [2, 0],
            dual: true,
            show_hidden: true,
            split_permille: 640,
        };
        cfg.set_session(&session);
        let parsed = AppConfig::parse(&cfg.serialize(), PathBuf::from("/tmp")).unwrap();
        assert_eq!(parsed.session(), session);
        assert!(!parsed.show_hidden);
    }

    #[test]
    fn clearing_the_session_drops_every_saved_tab() {
        let mut cfg = AppConfig::default();
        cfg.set_session(&Session {
            tabs: [vec![PathBuf::from("/tmp")], Vec::new()],
            ..Session::default()
        });
        cfg.clear_session();
        assert!(!cfg.serialize().contains("[session]"));
        assert_eq!(cfg.session().tabs[0].len(), 0);
    }

    #[test]
    fn window_geometry_round_trips() {
        let mut cfg = AppConfig::default();
        cfg.write_defaults();
        cfg.window_x = 150;
        cfg.window_y = 90;
        cfg.window_width = 800;
        cfg.window_height = 500;
        cfg.window_position_saved = true;
        cfg.window_maximized = true;
        let parsed = AppConfig::parse(&cfg.serialize(), PathBuf::new()).unwrap();
        assert_eq!((parsed.window_x, parsed.window_y), (150, 90));
        assert_eq!((parsed.window_width, parsed.window_height), (800, 500));
        assert!(parsed.window_position_saved && parsed.window_maximized);
    }

    #[test]
    fn remember_state_defaults_on_and_persists_off() {
        let mut cfg = AppConfig::default();
        assert!(cfg.remember_state);
        cfg.remember_state = false;
        let parsed = AppConfig::parse(&cfg.serialize(), PathBuf::from("/tmp")).unwrap();
        assert!(!parsed.remember_state);
    }
}
