//! Bounded recursive file search.
//!
//! Search never follows symbolic links and stops after a configurable result
//! count.  Permission errors below the root are counted and skipped instead of
//! aborting the whole search, which matches the usability expectation of a file
//! manager while still keeping the operation bounded and cancellable.

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    filter::HiddenFilter,
    model::{compare_entries, FileEntry, ScanCancellation, SortOptions},
};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub pattern: String,
    pub case_sensitive: bool,
    pub show_hidden: bool,
    pub max_depth: usize,
    pub max_results: usize,
    pub sort: SortOptions,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            case_sensitive: false,
            show_hidden: false,
            max_depth: 64,
            max_results: 20_000,
            sort: SortOptions::default(),
        }
    }
}

#[derive(Debug)]
pub struct SearchOutcome {
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
    pub skipped_errors: usize,
}

#[derive(Debug)]
pub enum SearchError {
    InvalidPattern,
    Io(std::io::Error),
    Cancelled,
}

impl From<std::io::Error> for SearchError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn search(
    root: &Path,
    options: &SearchOptions,
    cancellation: &ScanCancellation,
) -> Result<SearchOutcome, SearchError> {
    if options.pattern.trim().is_empty() {
        return Err(SearchError::InvalidPattern);
    }
    let root_metadata = fs::symlink_metadata(root)?;
    if !root_metadata.is_dir() {
        return Err(SearchError::Io(std::io::Error::other(
            "search root is not a directory",
        )));
    }

    let hidden = {
        let mut filter = HiddenFilter::default();
        filter.set(options.show_hidden);
        filter
    };
    let mut entries = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut skipped_errors = 0usize;
    let mut truncated = false;

    while let Some((directory, depth)) = pending.pop() {
        if cancellation.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        let read_dir = match fs::read_dir(&directory) {
            Ok(read_dir) => read_dir,
            Err(_) => {
                skipped_errors += 1;
                continue;
            }
        };

        for item in read_dir {
            if cancellation.is_cancelled() {
                return Err(SearchError::Cancelled);
            }
            let Ok(item) = item else {
                skipped_errors += 1;
                continue;
            };
            let path = item.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                skipped_errors += 1;
                continue;
            };
            let file_type = metadata.file_type();
            let name = item.file_name();
            let name_lossy = name.to_string_lossy();
            if !hidden.should_show(name_lossy.as_ref()) {
                continue;
            }

            if name_matches(
                name_lossy.as_ref(),
                &options.pattern,
                options.case_sensitive,
            ) {
                match FileEntry::from_path(path.clone()) {
                    Ok(entry) => entries.push(entry),
                    Err(_) => skipped_errors += 1,
                }
                if entries.len() >= options.max_results {
                    truncated = true;
                    break;
                }
            }

            if file_type.is_dir()
                && !file_type.is_symlink()
                && depth < options.max_depth
                && !is_dot_directory(&name)
            {
                pending.push((path, depth + 1));
            }
        }

        if truncated {
            break;
        }
    }

    if cancellation.is_cancelled() {
        return Err(SearchError::Cancelled);
    }

    entries.sort_by(|a, b| compare_entries(a, b, options.sort));
    Ok(SearchOutcome {
        entries,
        truncated,
        skipped_errors,
    })
}

fn is_dot_directory(name: &std::ffi::OsStr) -> bool {
    name == "." || name == ".."
}

/// Match a file name using shell-style `*` and `?` wildcards.  A pattern
/// without wildcards is treated as a case-aware substring, which is what users
/// generally expect from a file-manager search box.
pub fn name_matches(name: &str, pattern: &str, case_sensitive: bool) -> bool {
    let (name, pattern) = if case_sensitive {
        (name.to_owned(), pattern.to_owned())
    } else {
        (name.to_lowercase(), pattern.to_lowercase())
    };
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_matches(name.as_bytes(), pattern.as_bytes())
    } else {
        name.contains(&pattern)
    }
}

fn wildcard_matches(name: &[u8], pattern: &[u8]) -> bool {
    let mut previous = vec![false; name.len() + 1];
    previous[0] = true;
    for &token in pattern {
        let mut current = vec![false; name.len() + 1];
        match token {
            b'*' => {
                current[0] = previous[0];
                for index in 1..=name.len() {
                    current[index] = previous[index] || current[index - 1];
                }
            }
            b'?' => {
                current[1..=name.len()].copy_from_slice(&previous[..name.len()]);
            }
            literal => {
                for index in 1..=name.len() {
                    current[index] = previous[index - 1] && name[index - 1] == literal;
                }
            }
        }
        previous = current;
    }
    previous[name.len()]
}

pub fn search_paths(
    root: &Path,
    options: &SearchOptions,
    cancellation: &ScanCancellation,
) -> Result<Vec<PathBuf>, SearchError> {
    Ok(search(root, options, cancellation)?
        .entries
        .into_iter()
        .map(|entry| entry.path)
        .collect())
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
            std::env::temp_dir().join(format!("pcmanfm-rs-search-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn wildcard_and_substring_matching() {
        assert!(name_matches("Hello.TXT", "*.txt", false));
        assert!(name_matches("report-2024.pdf", "report-????.pdf", true));
        assert!(!name_matches("report.pdf", "report-????.pdf", true));
        assert!(name_matches("notes", "ote", true));
    }

    #[test]
    fn finds_nested_entries_and_respects_hidden() {
        let root = temp_dir();
        fs::create_dir_all(root.join("nested/deeper")).unwrap();
        fs::write(root.join("a.txt"), b"x").unwrap();
        fs::write(root.join("nested/b.txt"), b"x").unwrap();
        fs::write(root.join("nested/.hidden.txt"), b"x").unwrap();
        fs::write(root.join("nested/deeper/c.txt"), b"x").unwrap();

        let outcome = search(
            &root,
            &SearchOptions {
                pattern: "*.txt".into(),
                ..Default::default()
            },
            &ScanCancellation::default(),
        )
        .unwrap();
        let mut names: Vec<_> = outcome
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.txt", "b.txt", "c.txt"]);

        let hidden = search(
            &root,
            &SearchOptions {
                pattern: "*.txt".into(),
                show_hidden: true,
                ..Default::default()
            },
            &ScanCancellation::default(),
        )
        .unwrap();
        assert_eq!(hidden.entries.len(), 4);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_is_honoured() {
        let root = temp_dir();
        let token = ScanCancellation::default();
        token.cancel();
        assert!(matches!(
            search(
                &root,
                &SearchOptions {
                    pattern: "*".into(),
                    ..Default::default()
                },
                &token
            ),
            Err(SearchError::Cancelled)
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn result_limit_is_bounded() {
        let root = temp_dir();
        for index in 0..20 {
            fs::write(root.join(format!("item-{index}.txt")), b"x").unwrap();
        }
        let outcome = search(
            &root,
            &SearchOptions {
                pattern: "*".into(),
                max_results: 5,
                ..Default::default()
            },
            &ScanCancellation::default(),
        )
        .unwrap();
        assert_eq!(outcome.entries.len(), 5);
        assert!(outcome.truncated);
        fs::remove_dir_all(root).unwrap();
    }
}
