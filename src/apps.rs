//! Installed applications, backing the `applications://` view.
//!
//! Reads `.desktop` files from the XDG data directories. The first
//! directory that provides a file id wins, so a user's copy (including
//! a `Hidden=true` one) overrides the system's.

use std::{
    collections::HashSet,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub path: PathBuf,
    pub name: String,
}

/// Desktop files larger than this are skipped.
const MAX_DESKTOP_BYTES: u64 = 256 * 1024;

/// `applications` directories in XDG precedence order.
pub fn application_dirs() -> Vec<PathBuf> {
    let home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    let system = env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(env::split_paths(&system).filter(|path| path.is_absolute()))
        .map(|path| path.join("applications"))
        .collect()
}

/// Visible applications, sorted by name. `locale` is a language code
/// such as `fr`, used for `Name[fr]`.
pub fn list_applications(dirs: &[PathBuf], locale: &str) -> Vec<Application> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for dir in dirs {
        let mut pending = vec![(dir.clone(), 0u8)];
        while let Some((current, depth)) = pending.pop() {
            let Ok(entries) = fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if depth < 4 {
                        pending.push((path, depth + 1));
                    }
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "desktop") {
                    continue;
                }
                // The file id is the relative path with `/` as `-`.
                let Ok(relative) = path.strip_prefix(dir) else {
                    continue;
                };
                if !seen.insert(relative.to_string_lossy().replace('/', "-")) {
                    continue;
                }
                if let Some(name) = read_name(&path, locale) {
                    found.push(Application { path, name });
                }
            }
        }
    }
    found.sort_by_cached_key(|app| (app.name.to_lowercase(), app.path.clone()));
    found
}

fn read_name(path: &Path, locale: &str) -> Option<String> {
    // Follow symlinks (common in these directories), but only ever read
    // a bounded regular file, so a FIFO cannot stall the listing.
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_DESKTOP_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    parse_name(&text, locale)
}

/// Display name of a visible application entry, else `None`.
pub fn parse_name(text: &str, locale: &str) -> Option<String> {
    let localized = format!("Name[{locale}]");
    let mut in_main = false;
    let (mut name, mut local, mut is_app) = (None, None, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_main {
            continue;
        }
        let (key, value) = (key.trim_end(), value.trim_start());
        match key {
            "Type" => is_app = value == "Application",
            "NoDisplay" | "Hidden" if value == "true" => return None,
            "Name" => name = Some(value),
            _ if key == localized => local = Some(value),
            _ => {}
        }
    }
    local
        .or(name)
        .filter(|value| is_app && !value.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "[Desktop Entry]\nType=Application\nName=Editor\nName[fr]=Éditeur\n\
                         [Desktop Action new]\nName=Other\n";

    #[test]
    fn parses_names_and_visibility() {
        assert_eq!(parse_name(ENTRY, "en").as_deref(), Some("Editor"));
        assert_eq!(parse_name(ENTRY, "fr").as_deref(), Some("Éditeur"));
        assert_eq!(parse_name("[Desktop Entry]\nType=Link\nName=x", "en"), None);
        assert_eq!(
            parse_name(
                "[Desktop Entry]\nType=Application\nName=x\nNoDisplay=true",
                "en"
            ),
            None
        );
    }

    #[test]
    fn earlier_directory_overrides_later() {
        let base = env::temp_dir().join(format!("folnix-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (user, system) = (base.join("user"), base.join("system"));
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("a.desktop"), ENTRY).unwrap();
        fs::write(system.join("b.desktop"), ENTRY).unwrap();
        fs::write(user.join("a.desktop"), "[Desktop Entry]\nHidden=true\n").unwrap();
        let apps = list_applications(&[user, system.clone()], "en");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].path, system.join("b.desktop"));
        fs::remove_dir_all(base).unwrap();
    }
}
