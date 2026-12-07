//! GTK bookmark-file compatibility.
//!
//! PCManFM integrates with the GTK bookmarks file at
//! `$XDG_CONFIG_HOME/gtk-3.0/bookmarks`.  Each line is a `file://` URI followed
//! by an optional human-readable label.  Reading and writing this shared format
//! makes places added in this file manager visible to other GTK applications.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub path: PathBuf,
    pub label: Option<String>,
}

impl Bookmark {
    pub fn new(path: PathBuf, label: Option<String>) -> Self {
        Self { path, label }
    }

    pub fn display_label(&self) -> String {
        self.label
            .clone()
            .or_else(|| {
                self.path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub fn uri(&self) -> String {
        path_to_uri(&self.path)
    }

    pub fn from_uri(uri: &str, label: Option<String>) -> Option<Self> {
        uri_to_path(uri).map(|path| Self { path, label })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bookmarks {
    pub entries: Vec<Bookmark>,
}

impl Bookmarks {
    pub fn load() -> io::Result<Self> {
        Self::load_from(&bookmarks_path())
    }

    pub fn load_from(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        Ok(Self::parse(&text))
    }

    pub fn parse(text: &str) -> Self {
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (uri, label) = match line.split_once(char::is_whitespace) {
                Some((uri, rest)) => (uri, Some(rest.trim().to_owned())),
                None => (line, None),
            };
            if let Some(bookmark) = Bookmark::from_uri(uri, label.filter(|label| !label.is_empty()))
            {
                if !entries
                    .iter()
                    .any(|existing: &Bookmark| existing.path == bookmark.path)
                {
                    entries.push(bookmark);
                }
            }
        }
        Self { entries }
    }

    pub fn add(&mut self, path: PathBuf, label: Option<String>) -> bool {
        if self.entries.iter().any(|entry| entry.path == path) {
            return false;
        }
        self.entries.push(Bookmark::new(path, label));
        true
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.path != path);
        before != self.entries.len()
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&bookmarks_path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let temp = parent.join(format!(
            ".{}.{}.tmp",
            path.file_name()
                .unwrap_or(OsStr::new("bookmarks"))
                .to_string_lossy(),
            std::process::id()
        ));
        let mut text = String::new();
        for entry in &self.entries {
            text.push_str(&entry.uri());
            if let Some(label) = &entry.label {
                text.push(' ');
                text.push_str(label);
            }
            text.push('\n');
        }
        let result = (|| {
            let mut file = fs::File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

pub fn bookmarks_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("gtk-3.0/bookmarks")
}

pub fn path_to_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut output = String::from("file://");
    for byte in absolute.as_os_str().as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                output.push(*byte as char);
            }
            byte => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    if path_part.is_empty() || !path_part.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(percent_decode(
        path_part.as_bytes(),
    ))))
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' && index + 2 < input.len() {
            if let (Some(high), Some(low)) = (hex(input[index + 1]), hex(input[index + 2])) {
                output.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        output.push(input[index]);
        index += 1;
    }
    output
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_gtk_bookmark_lines() {
        let bookmarks = Bookmarks::parse(
            "file:///home/user/Documents Documents\nfile:///tmp/a%20b\n# comment\n",
        );
        assert_eq!(bookmarks.entries.len(), 2);
        assert_eq!(
            bookmarks.entries[0].path,
            PathBuf::from("/home/user/Documents")
        );
        assert_eq!(bookmarks.entries[0].label.as_deref(), Some("Documents"));
        assert_eq!(bookmarks.entries[1].path, PathBuf::from("/tmp/a b"));
    }

    #[test]
    fn round_trips_non_utf8_paths() {
        let path = PathBuf::from(OsString::from_vec(vec![b'/', b't', b'm', b'p', 0xff]));
        let uri = path_to_uri(&path);
        assert_eq!(uri_to_path(&uri).unwrap(), path);
    }

    #[test]
    fn deduplicates_and_persists() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pcmanfm-rs-bookmarks-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bookmarks");
        let mut bookmarks = Bookmarks::default();
        assert!(bookmarks.add(PathBuf::from("/tmp"), Some("Temp".into())));
        assert!(!bookmarks.add(PathBuf::from("/tmp"), None));
        bookmarks.save_to(&file).unwrap();
        assert_eq!(Bookmarks::load_from(&file).unwrap(), bookmarks);
        assert!(bookmarks.remove(Path::new("/tmp")));
        fs::remove_dir_all(dir).unwrap();
    }
}
