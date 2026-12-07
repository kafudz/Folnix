//! freedesktop.org Trash implementation.
//!
//! The trash location follows the specification: files on the same filesystem
//! as the user's home are moved to `$XDG_DATA_HOME/Trash`, while files on other
//! filesystems use `$topdir/.Trash/$uid` or `$topdir/.Trash-$uid`.  Trash
//! metadata is written before the file is moved, and removed again if the move
//! fails, so a partial operation never leaves a dangling entry.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone)]
pub struct TrashEntry {
    /// Name used inside the trash `files` directory.
    pub name: OsString,
    /// Absolute path where the item originally lived.
    pub original: PathBuf,
    pub info_path: PathBuf,
    pub trash_path: PathBuf,
    pub deletion_date: Option<String>,
    pub size: u64,
    pub is_directory: bool,
}

#[derive(Debug, Clone)]
pub struct TrashContext {
    data_home: PathBuf,
    uid: u32,
}

impl Default for TrashContext {
    fn default() -> Self {
        Self {
            data_home: default_data_home(),
            uid: current_uid(),
        }
    }
}

impl TrashContext {
    pub fn new(data_home: impl Into<PathBuf>) -> Self {
        Self {
            data_home: data_home.into(),
            uid: current_uid(),
        }
    }

    pub fn data_home(&self) -> &Path {
        &self.data_home
    }

    pub fn home_trash(&self) -> PathBuf {
        self.data_home.join("Trash")
    }

    pub fn files_dir(&self) -> PathBuf {
        self.home_trash().join("files")
    }

    pub fn info_dir(&self) -> PathBuf {
        self.home_trash().join("info")
    }

    pub fn list(&self) -> io::Result<Vec<TrashEntry>> {
        let info_dir = self.info_dir();
        let files_dir = self.files_dir();
        let mut entries = Vec::new();

        let read_dir = match fs::read_dir(&info_dir) {
            Ok(iter) => iter,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(entries),
            Err(error) => return Err(error),
        };

        for item in read_dir {
            let item = item?;
            let name = item.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(base_name) = name_str.strip_suffix(".trashinfo") else {
                continue;
            };
            let info_path = item.path();
            let Some((original, deletion_date)) = parse_trashinfo(&info_path)? else {
                continue;
            };
            let trash_path = files_dir.join(base_name);
            let Ok(metadata) = fs::symlink_metadata(&trash_path) else {
                // The information file outlived its payload. Removing it keeps
                // the trash listing useful instead of showing ghost rows.
                let _ = fs::remove_file(&info_path);
                continue;
            };
            entries.push(TrashEntry {
                name: OsString::from(base_name),
                original,
                info_path,
                trash_path,
                deletion_date,
                size: metadata.len(),
                is_directory: metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
            });
        }

        entries.sort_by(|a, b| {
            b.deletion_date
                .cmp(&a.deletion_date)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    /// Move `path` into the trash and return the created entry.
    pub fn trash(&self, path: &Path) -> io::Result<TrashEntry> {
        let metadata = fs::symlink_metadata(path)?;
        let (files_dir, info_dir) = self.destination_dirs(path, &metadata)?;
        fs::create_dir_all(&files_dir)?;
        fs::create_dir_all(&info_dir)?;

        let name = allocate_name(
            &files_dir,
            &info_dir,
            path.file_name().unwrap_or(OsStr::new("item")),
        )?;
        let info_path = info_dir.join(format!("{}.trashinfo", name.to_string_lossy()));
        let trash_path = files_dir.join(&name);
        let deletion_date = format_deletion_date(SystemTime::now());

        let info = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode_path(path),
            deletion_date
        );
        write_new(&info_path, info.as_bytes())?;

        if let Err(error) = fs::rename(path, &trash_path) {
            let _ = fs::remove_file(&info_path);
            // A cross-device rename can still happen if the filesystem id was
            // misleading. Fall back to a conservative copy-then-delete.
            if error.raw_os_error() == Some(18) {
                if let Err(copy_error) = copy_then_remove(path, &trash_path, &metadata) {
                    let _ = fs::remove_file(&info_path);
                    return Err(copy_error);
                }
            } else {
                return Err(error);
            }
        }

        Ok(TrashEntry {
            name,
            original: absolute_path(path),
            info_path,
            trash_path,
            deletion_date: Some(deletion_date),
            size: metadata.len(),
            is_directory: metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
        })
    }

    pub fn restore(&self, entry: &TrashEntry) -> io::Result<PathBuf> {
        let destination = if path_exists(&entry.original)? {
            unique_path(&entry.original)?
        } else {
            entry.original.clone()
        };
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::rename(&entry.trash_path, &destination) {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(18) => {
                let metadata = fs::symlink_metadata(&entry.trash_path)?;
                copy_then_remove(&entry.trash_path, &destination, &metadata)?;
            }
            Err(error) => return Err(error),
        }
        let _ = fs::remove_file(&entry.info_path);
        Ok(destination)
    }

    pub fn remove_permanently(&self, entry: &TrashEntry) -> io::Result<()> {
        remove_path(&entry.trash_path)?;
        match fs::remove_file(&entry.info_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub fn empty(&self) -> io::Result<()> {
        for entry in self.list()? {
            self.remove_permanently(&entry)?;
        }
        Ok(())
    }

    fn destination_dirs(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<(PathBuf, PathBuf)> {
        let home_trash = self.home_trash();
        let use_home = metadata.dev() == self.home_device()?;
        if use_home {
            return Ok((home_trash.join("files"), home_trash.join("info")));
        }

        let topdir = find_topdir(path)?;
        let shared = topdir.join(".Trash").join(self.uid.to_string());
        if shared.is_dir() {
            return Ok((shared.join("files"), shared.join("info")));
        }
        let private = topdir.join(format!(".Trash-{}", self.uid));
        Ok((private.join("files"), private.join("info")))
    }

    fn home_device(&self) -> io::Result<u64> {
        match fs::metadata(&self.data_home) {
            Ok(metadata) => Ok(metadata.dev()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&self.data_home)?;
                Ok(fs::metadata(&self.data_home)?.dev())
            }
            Err(error) => Err(error),
        }
    }
}

/// Convenience wrapper used by the GUI.
pub fn list() -> io::Result<Vec<TrashEntry>> {
    TrashContext::default().list()
}

pub fn trash(path: &Path) -> io::Result<TrashEntry> {
    TrashContext::default().trash(path)
}

pub fn restore(entry: &TrashEntry) -> io::Result<PathBuf> {
    TrashContext::default().restore(entry)
}

pub fn empty() -> io::Result<()> {
    TrashContext::default().empty()
}

fn default_data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"))
}

fn current_uid() -> u32 {
    // Metadata is a safe way to obtain the effective uid without unsafe code.
    fs::metadata("/proc/self")
        .map(|metadata| metadata.uid())
        .or_else(|_| {
            std::env::var("HOME")
                .ok()
                .and_then(|home| fs::metadata(home).ok())
                .map(|metadata| metadata.uid())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "home directory unavailable")
                })
        })
        .unwrap_or(0)
}

fn find_topdir(path: &Path) -> io::Result<PathBuf> {
    let absolute = absolute_path(path);
    let device = fs::metadata(&absolute)?.dev();
    let mut current = absolute.as_path();
    loop {
        let Some(parent) = current.parent() else {
            return Ok(PathBuf::from("/"));
        };
        if fs::metadata(parent).map(|metadata| metadata.dev())? != device {
            return Ok(current.to_path_buf());
        }
        current = parent;
    }
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn parse_trashinfo(path: &Path) -> io::Result<Option<(PathBuf, Option<String>)>> {
    let text = fs::read_to_string(path)?;
    let mut original = None;
    let mut date = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Path" => {
                original = Some(PathBuf::from(OsString::from_vec(percent_decode(
                    value.trim(),
                ))))
            }
            "DeletionDate" => date = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    Ok(original.map(|original| (original, date)))
}

fn allocate_name(files_dir: &Path, info_dir: &Path, original: &OsStr) -> io::Result<OsString> {
    for index in 0..=100_000u32 {
        let mut name = original.to_os_string();
        if index > 0 {
            name.push(format!(".{index}"));
        }
        let info_name = format!("{}.trashinfo", name.to_string_lossy());
        if !path_exists(&files_dir.join(&name))? && !path_exists(&info_dir.join(info_name))? {
            return Ok(name);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "trash contains too many name collisions",
    ))
}

fn unique_path(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or(OsStr::new("item"));
    for index in 1..=100_000u32 {
        let mut candidate = name.to_os_string();
        candidate.push(format!(".{index}"));
        let candidate = parent.join(candidate);
        if !path_exists(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate a unique restore name",
    ))
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(data)?;
    file.sync_all()
}

fn copy_then_remove(source: &Path, destination: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    copy_entry(source, destination, metadata)?;
    remove_path(source)
}

fn copy_entry(source: &Path, destination: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(source)?;
        std::os::unix::fs::symlink(target, destination)
    } else if file_type.is_dir() {
        fs::create_dir(destination)?;
        for child in fs::read_dir(source)? {
            let child = child?;
            let child_source = child.path();
            let child_destination = destination.join(child.file_name());
            let child_metadata = fs::symlink_metadata(&child_source)?;
            copy_entry(&child_source, &child_destination, &child_metadata)?;
        }
        fs::set_permissions(destination, metadata.permissions())
    } else {
        fs::copy(source, destination)?;
        fs::set_permissions(destination, metadata.permissions())
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn percent_encode_path(path: &Path) -> String {
    let mut output = String::new();
    for byte in path.as_os_str().as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                output.push(*byte as char);
            }
            byte => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

fn percent_decode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                output.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Minimal civil-time formatter. The trash spec only requires a readable
/// timestamp; using UTC avoids a locale/timezone dependency.
fn format_deletion_date(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3600;
    let minute = day_seconds % 3600 / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("pcmanfm-rs-trash-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn trash_list_restore_and_empty_round_trip() {
        let root = temp_dir();
        let home = root.join("home");
        let work = root.join("work");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work).unwrap();
        let context = TrashContext::new(home.join(".local/share"));
        let source = work.join("hello world.txt");
        fs::write(&source, b"payload").unwrap();

        let entry = context.trash(&source).unwrap();
        assert!(!source.exists());
        assert!(entry.trash_path.exists());
        let listed = context.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original, source);

        let restored = context.restore(&listed[0]).unwrap();
        assert_eq!(restored, source);
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        assert!(context.list().unwrap().is_empty());

        let entry = context.trash(&source).unwrap();
        assert!(entry.info_path.exists());
        context.empty().unwrap();
        assert!(context.list().unwrap().is_empty());
        assert!(!entry.trash_path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trashing_a_name_collision_allocates_new_name() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let source = root.join("same");
        fs::write(&source, b"one").unwrap();
        let first = context.trash(&source).unwrap();
        fs::write(&source, b"two").unwrap();
        let second = context.trash(&source).unwrap();
        assert_ne!(first.name, second.name);
        assert_eq!(context.list().unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn percent_encoding_handles_non_utf8_bytes() {
        let path = PathBuf::from(OsString::from_vec(vec![b'/', b'a', 0xff]));
        let encoded = percent_encode_path(&path);
        assert_eq!(percent_decode(&encoded), vec![b'/', b'a', 0xff]);
    }
}
