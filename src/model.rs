//! Directory model: preserves native path bytes, identifies symlink targets for
//! navigation/sorting without traversing them, and supports cancellable scans.

use std::{
    cmp::Ordering,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc,
    },
    time::SystemTime,
};

use crate::filter::HiddenFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: std::ffi::OsString,
    pub kind: EntryKind,
    /// True for real directories and symlinks whose current target is a directory.
    /// `kind` remains `Symlink` so copy/delete operations still preserve link semantics.
    pub is_directory: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub readonly: bool,
}

impl FileEntry {
    fn from_dir_entry(entry: fs::DirEntry) -> io::Result<Self> {
        Self::from_path_and_name(entry.path(), entry.file_name())
    }

    /// Build an entry for an arbitrary path.  This is used by recursive search
    /// results, which do not originate from a single `read_dir` iterator.
    pub fn from_path(path: PathBuf) -> io::Result<Self> {
        let name = path
            .file_name()
            .map(std::ffi::OsStr::to_os_string)
            .unwrap_or_else(|| path.as_os_str().to_os_string());
        Self::from_path_and_name(path, name)
    }

    fn from_path_and_name(path: PathBuf, name: std::ffi::OsString) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();
        let kind = if file_type.is_symlink() {
            EntryKind::Symlink
        } else if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let is_directory = match kind {
            EntryKind::Directory => true,
            EntryKind::Symlink => fs::metadata(&path)
                .map(|target| target.is_dir())
                .unwrap_or(false),
            EntryKind::File | EntryKind::Other => false,
        };
        let is_hidden = name.to_string_lossy().starts_with('.');
        Ok(Self {
            path,
            name,
            kind,
            is_directory,
            is_hidden,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            readonly: metadata.permissions().readonly(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Name,
    Size,
    Modified,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortOptions {
    pub field: SortField,
    pub ascending: bool,
    pub directories_first: bool,
}

impl Default for SortOptions {
    fn default() -> Self {
        Self {
            field: SortField::Name,
            ascending: true,
            directories_first: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScanCancellation(Arc<AtomicBool>);

impl ScanCancellation {
    pub fn cancel(&self) {
        self.0.store(true, AtomicOrdering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(AtomicOrdering::Acquire)
    }
}

#[derive(Debug)]
pub enum ScanError {
    Io(io::Error),
    Cancelled,
}

impl From<io::Error> for ScanError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug)]
pub struct DirectoryScan {
    pub directory: PathBuf,
    pub entries: Vec<FileEntry>,
}

pub fn scan_directory(
    directory: &Path,
    hidden: HiddenFilter,
    sort: SortOptions,
    cancellation: &ScanCancellation,
) -> Result<DirectoryScan, ScanError> {
    let mut entries = Vec::new();

    for item in fs::read_dir(directory)? {
        if cancellation.is_cancelled() {
            return Err(ScanError::Cancelled);
        }
        let item = item?;
        let entry = FileEntry::from_dir_entry(item)?;
        if !hidden.should_show(entry.name.to_string_lossy().as_ref()) {
            continue;
        }
        entries.push(entry);
    }

    if cancellation.is_cancelled() {
        return Err(ScanError::Cancelled);
    }

    entries.sort_by(|a, b| compare_entries(a, b, sort));
    Ok(DirectoryScan {
        directory: directory.to_path_buf(),
        entries,
    })
}

pub(crate) fn compare_entries(a: &FileEntry, b: &FileEntry, options: SortOptions) -> Ordering {
    if options.directories_first {
        let a_dir = a.is_directory;
        let b_dir = b.is_directory;
        if a_dir != b_dir {
            return if a_dir {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
    }

    let ordering = match options.field {
        // `OsString` ordering avoids allocating lowercase/lossy strings on
        // every comparator invocation in large directories.
        SortField::Name => a.name.cmp(&b.name),
        SortField::Size => a.size.cmp(&b.size),
        SortField::Modified => a.modified.cmp(&b.modified),
        SortField::Type => kind_rank(a.kind).cmp(&kind_rank(b.kind)),
    };

    let ordering = if options.ascending {
        ordering
    } else {
        ordering.reverse()
    };

    if ordering == Ordering::Equal {
        a.name.cmp(&b.name)
    } else {
        ordering
    }
}

/// Index at which `entry` belongs in `entries` (already sorted by
/// `compare_entries`), optionally ignoring the element at `exclude` (its
/// current position when re-inserting an updated entry).
pub(crate) fn insertion_index(
    entries: &[FileEntry],
    entry: &FileEntry,
    sort: SortOptions,
    exclude: Option<usize>,
) -> usize {
    let mut index = 0;
    for (position, existing) in entries.iter().enumerate() {
        if exclude == Some(position) {
            continue;
        }
        if compare_entries(existing, entry, sort) == Ordering::Less {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn kind_rank(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Directory => 0,
        EntryKind::File => 1,
        EntryKind::Symlink => 2,
        EntryKind::Other => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_dir() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("pcmanfm-rs-model-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn insertion_index_respects_sort_and_exclude() {
        let dir = temp_dir();
        let make = |name: &str, size: u64, dir: bool| FileEntry {
            path: dir_path(name),
            name: name.into(),
            kind: if dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            is_directory: dir,
            is_hidden: false,
            size,
            modified: None,
            readonly: false,
        };
        fn dir_path(name: &str) -> PathBuf {
            PathBuf::from(name)
        }
        let entries = vec![
            make("docs", 0, true),
            make("a.txt", 10, false),
            make("b.txt", 20, false),
        ];

        let by_name = SortOptions::default();
        assert_eq!(
            insertion_index(&entries, &make("aa.txt", 0, false), by_name, None),
            2
        );
        assert_eq!(
            insertion_index(&entries, &make("0.txt", 0, false), by_name, None),
            1
        );
        assert_eq!(
            insertion_index(&entries, &make("z-dir", 0, true), by_name, None),
            1
        );
        // Re-inserting b.txt (index 2) after a size change keeps it last.
        assert_eq!(
            insertion_index(&entries, &make("b.txt", 99, false), by_name, Some(2)),
            2
        );

        let by_size = SortOptions {
            field: SortField::Size,
            ..SortOptions::default()
        };
        assert_eq!(
            insertion_index(&entries, &make("big.bin", 99, false), by_size, None),
            3
        );
        assert_eq!(
            insertion_index(&entries, &make("tiny", 1, false), by_size, None),
            1
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hides_dotfiles_and_sorts_directories_first() {
        let dir = temp_dir();
        fs::create_dir(dir.join("z-dir")).unwrap();
        fs::write(dir.join("a-file"), b"x").unwrap();
        fs::write(dir.join(".secret"), b"x").unwrap();

        let result = scan_directory(
            &dir,
            HiddenFilter::default(),
            SortOptions::default(),
            &ScanCancellation::default(),
        )
        .unwrap();

        assert_eq!(result.entries.len(), 2);
        assert_eq!(result.entries[0].name.to_string_lossy(), "z-dir");
        assert_eq!(result.entries[1].name.to_string_lossy(), "a-file");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancellation_is_observed_before_scan() {
        let dir = temp_dir();
        let token = ScanCancellation::default();
        token.cancel();
        assert!(matches!(
            scan_directory(
                &dir,
                HiddenFilter::default(),
                SortOptions::default(),
                &token
            ),
            Err(ScanError::Cancelled)
        ));
        fs::remove_dir_all(dir).unwrap();
    }
}
