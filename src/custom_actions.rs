//! User-defined context-menu actions, in the file-manager actions
//! format PCManFM reads (`~/.local/share/file-manager/actions/*.desktop`).
//!
//! Commands are run directly, never through a shell, so no file name can
//! become part of a command. An action using a condition Folnix does not
//! understand is not shown, rather than offered on the wrong files.

use std::{
    ffi::OsString,
    fs, io,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Command,
};

const MAX_FILES: usize = 100;
const MAX_BYTES: u64 = 64 * 1024;

/// One command and the selections it applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub name: String,
    exec: Vec<String>,
    mime_types: Vec<String>,
    basenames: Vec<String>,
    count: (std::cmp::Ordering, usize),
}

/// A selected item and its content type.
#[derive(Debug)]
pub struct Selected {
    pub path: PathBuf,
    pub mime: String,
}

/// The folder actions are read from.
pub fn actions_dir(data_home: &Path) -> PathBuf {
    data_home.join("file-manager/actions")
}

/// All usable actions in `dir`, sorted by name.
pub fn load(dir: &Path) -> Vec<Action> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
        .collect();
    files.sort();
    let mut actions: Vec<Action> = files
        .iter()
        .take(MAX_FILES)
        // Only regular files: a FIFO would block the menu.
        .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.is_file()))
        .filter_map(|path| {
            let mut text = String::new();
            fs::File::open(path)
                .ok()?
                .take(MAX_BYTES)
                .read_to_string(&mut text)
                .ok()?;
            parse(&text)
        })
        .collect();
    actions.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    actions
}

/// Parse one action file; `None` if it is disabled or not supported.
pub fn parse(text: &str) -> Option<Action> {
    let mut group = String::new();
    let mut entry = std::collections::HashMap::new();
    let mut profiles = std::collections::HashMap::<String, Vec<(String, String)>>::new();
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = header.to_owned();
        } else if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim().to_owned(), value.trim().to_owned());
            if group == "Desktop Entry" {
                entry.insert(key, value);
            } else if let Some(profile) = group.strip_prefix("X-Action-Profile ") {
                profiles
                    .entry(profile.to_owned())
                    .or_default()
                    .push((key, value));
            }
        }
    }
    let get = |key: &str| entry.get(key).map(String::as_str);
    if get("Type").is_some_and(|kind| kind != "Action")
        || get("Hidden") == Some("true")
        || get("Enabled") == Some("false")
    {
        return None;
    }
    let name = get("Name").filter(|name| !name.is_empty())?.to_owned();
    // The first listed profile is used.
    let first = get("Profiles")?.split(';').find(|p| !p.is_empty())?;
    let profile = profiles.get(first)?;

    let mut action = Action {
        name,
        exec: Vec::new(),
        mime_types: Vec::new(),
        basenames: Vec::new(),
        count: (std::cmp::Ordering::Greater, 0),
    };
    let list = |value: &str| -> Vec<String> {
        value
            .split(';')
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    };
    // Conditions may sit on the entry or the profile.
    let conditions = entry
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(profile.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    for (key, value) in conditions {
        match key {
            "Exec" => action.exec = split_exec(value)?,
            "MimeTypes" => action.mime_types = list(value),
            "Basenames" => action.basenames = list(value),
            "SelectionCount" => action.count = parse_count(value)?,
            "Schemes" if list(value).iter().any(|s| s == "file" || s == "*") => {}
            "Schemes" | "Folders" | "Capabilities" | "TryExec" | "OnlyShowIn" | "NotShowIn"
            | "ShowIfRegistered" | "ShowIfTrue" | "ShowIfRunning" => return None,
            _ => {}
        }
    }
    (!action.exec.is_empty()).then_some(action)
}

fn parse_count(value: &str) -> Option<(std::cmp::Ordering, usize)> {
    use std::cmp::Ordering;
    let order = match value.chars().next()? {
        '<' => Ordering::Less,
        '=' => Ordering::Equal,
        '>' => Ordering::Greater,
        _ => return None,
    };
    Some((order, value[1..].trim().parse().ok()?))
}

/// Split an `Exec` line into arguments, honouring double quotes and
/// backslashes inside them.
fn split_exec(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut started) = (false, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => current.push(chars.next()?),
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    // An unterminated quote means the line is not what it seems.
    (!quoted).then_some(out)
}

/// `*` matches any run of characters, ignoring ASCII case.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t, mut star, mut mark) = (0, 0, None, 0);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if p < pattern.len() && pattern[p].eq_ignore_ascii_case(&text[t]) {
            p += 1;
            t += 1;
        } else if let Some(at) = star {
            p = at + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Positive patterns must include the value and no `!` pattern may.
fn allowed(patterns: &[String], matches: impl Fn(&str) -> bool) -> bool {
    let mut positive = patterns.iter().filter(|p| !p.starts_with('!')).peekable();
    let included = positive.peek().is_none() || positive.any(|p| matches(p));
    included
        && !patterns
            .iter()
            .filter_map(|p| p.strip_prefix('!'))
            .any(matches)
}

impl Action {
    /// Whether to offer the action for this selection.
    pub fn applies_to(&self, selection: &[Selected]) -> bool {
        let (order, number) = self.count;
        if selection.is_empty() || selection.len().cmp(&number) != order {
            return false;
        }
        selection.iter().all(|item| {
            let is_dir = item.mime == "inode/directory";
            let mime_ok = allowed(&self.mime_types, |pattern| match pattern {
                "*" | "*/*" | "all/all" => true,
                "all/allfiles" => !is_dir,
                _ => glob(pattern.as_bytes(), item.mime.as_bytes()),
            });
            let name = item.path.file_name().unwrap_or_default().as_bytes();
            mime_ok && allowed(&self.basenames, |pattern| glob(pattern.as_bytes(), name))
        })
    }

    /// The argument lists to run: one, or one per item when the command
    /// takes a single file.
    pub fn commands(&self, paths: &[PathBuf]) -> Vec<Vec<OsString>> {
        let takes_list = self
            .exec
            .iter()
            .any(|arg| matches!(arg.as_str(), "%F" | "%U" | "%B" | "%D"));
        let takes_one = !takes_list
            && self
                .exec
                .iter()
                .any(|arg| ["%f", "%u", "%b"].iter().any(|code| arg.contains(code)));
        let groups: Vec<&[PathBuf]> = if takes_one {
            paths.chunks(1).collect()
        } else {
            vec![paths]
        };
        groups.into_iter().map(|group| self.expand(group)).collect()
    }

    fn expand(&self, paths: &[PathBuf]) -> Vec<OsString> {
        let first = paths.first().map_or(Path::new("/"), PathBuf::as_path);
        let base = |path: &Path| path.file_name().unwrap_or_default().to_owned();
        let dir = |path: &Path| {
            path.parent()
                .unwrap_or(Path::new("/"))
                .as_os_str()
                .to_owned()
        };
        let uri = |path: &Path| OsString::from(crate::bookmarks::path_to_uri(path));
        let mut out = Vec::new();
        for argument in &self.exec {
            match argument.as_str() {
                "%F" => out.extend(paths.iter().map(|p| p.as_os_str().to_owned())),
                "%U" => out.extend(paths.iter().map(|p| uri(p))),
                "%B" => out.extend(paths.iter().map(|p| base(p))),
                "%D" => out.extend(paths.iter().map(|p| dir(p))),
                _ => {
                    // Codes inside an argument are replaced byte for byte.
                    let mut built = Vec::new();
                    let mut bytes = argument.bytes();
                    while let Some(byte) = bytes.next() {
                        if byte != b'%' {
                            built.push(byte);
                            continue;
                        }
                        let value = match bytes.next() {
                            Some(b'f') => first.as_os_str().to_owned(),
                            Some(b'u') => uri(first),
                            Some(b'b') => base(first),
                            Some(b'd') => dir(first),
                            Some(b'c') => paths.len().to_string().into(),
                            Some(b'%') => "%".into(),
                            _ => OsString::new(),
                        };
                        built.extend_from_slice(value.as_bytes());
                    }
                    out.push(OsString::from_vec(built));
                }
            }
        }
        out
    }

    /// Start the action for `paths`, in the folder of the first one.
    pub fn run(&self, paths: &[PathBuf]) -> io::Result<()> {
        for arguments in self.commands(paths) {
            let Some((program, rest)) = arguments.split_first() else {
                continue;
            };
            let mut command = Command::new(program);
            command.args(rest);
            if let Some(folder) = paths.first().and_then(|path| path.parent()) {
                command.current_dir(folder);
            }
            let mut child = command.spawn()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Ok(())
    }
}

/// Create the actions folder with an example, if it does not exist yet.
pub fn ensure_example(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    fs::write(dir.join("example.desktop"), EXAMPLE)
}

const EXAMPLE: &str = "\
# A custom right-click action. Edit it, or copy it to add more.
[Desktop Entry]
Type=Action
Name=Open in Text Editor
Profiles=main;

[X-Action-Profile main]
# %f = one file, %F = all files, %d = folder, %b = name
Exec=xdg-open %f
MimeTypes=text/*;
SelectionCount==1
";

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(path: &str, mime: &str) -> Selected {
        Selected {
            path: path.into(),
            mime: mime.into(),
        }
    }

    fn action(profile: &str) -> Option<Action> {
        parse(&format!(
            "[Desktop Entry]\nName=A\nProfiles=p;\n[X-Action-Profile p]\n{profile}\n"
        ))
    }

    #[test]
    fn hostile_names_stay_single_arguments() {
        let a = action("Exec=tool \"--out=%f.bak\" %F").unwrap();
        let paths = vec![PathBuf::from("/t/a b;rm -rf ~"), PathBuf::from("/t/$(x)")];
        assert_eq!(
            a.commands(&paths),
            vec![vec![
                OsString::from("tool"),
                "--out=/t/a b;rm -rf ~.bak".into(),
                "/t/a b;rm -rf ~".into(),
                "/t/$(x)".into(),
            ]]
        );
        // A single-file command runs once per item.
        assert_eq!(action("Exec=tool %f").unwrap().commands(&paths).len(), 2);
    }

    #[test]
    fn conditions_limit_where_actions_appear() {
        let a = action("Exec=x %f\nMimeTypes=image/*;!image/gif;\nSelectionCount==1").unwrap();
        assert!(a.applies_to(&[selected("/a.png", "image/png")]));
        assert!(!a.applies_to(&[selected("/a.gif", "image/gif")]));
        assert!(!a.applies_to(&[selected("/a.txt", "text/plain")]));
        assert!(!a.applies_to(&[
            selected("/a.png", "image/png"),
            selected("/b.png", "image/png")
        ]));
        let b = action("Exec=x\nBasenames=*.ISO;\nMimeTypes=all/allfiles;").unwrap();
        assert!(b.applies_to(&[selected("/d/os.iso", "application/x-cd-image")]));
        assert!(!b.applies_to(&[selected("/d/dir.iso", "inode/directory")]));
    }

    #[test]
    fn unsupported_or_broken_actions_are_hidden() {
        assert!(action("Exec=x %f\nFolders=/only/here;").is_none());
        assert!(action("Exec=x \"unterminated").is_none());
        assert!(action("MimeTypes=text/*;").is_none());
        assert!(parse("[Desktop Entry]\nType=Menu\nName=m\n").is_none());
        let example = parse(EXAMPLE).unwrap();
        assert!(example.applies_to(&[selected("/n.txt", "text/plain")]));
    }
}
