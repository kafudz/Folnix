//! Background transfer plumbing: drop planning and progress events.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// Events from a background transfer: throttled byte progress, then the
/// final result.
#[derive(Debug)]
pub enum TransferEvent {
    /// The operation reached the front of the queue.
    Started,
    Progress(u64, Option<u64>, String),
    Done(Result<String, String>),
    /// The worker is blocked until the answer arrives.
    Problem(String, std::sync::mpsc::SyncSender<Answer>),
}

/// The user's answer about an item that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Retry,
    Skip,
    SkipAll,
    Cancel,
}

/// A validated drag-and-drop transfer waiting to run on a worker thread.
#[derive(Debug)]
pub struct DropTransfer {
    pub source: PathBuf,
    pub target: PathBuf,
    /// The target already existed when the drop was planned.
    pub exists: bool,
    /// Overwrite an existing target; only set after the user confirms.
    pub replace: bool,
}

/// A free name next to `target` for "Keep Both": `photo (2).jpg`.
/// `taken` holds names already promised to earlier items of the batch.
pub fn keep_both_name(target: &Path, taken: &HashSet<PathBuf>) -> Option<PathBuf> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let name = target.file_name()?.as_bytes();
    // Folders have no extension, and a leading dot is not one.
    let is_dir = fs::symlink_metadata(target).is_ok_and(|meta| meta.is_dir());
    let split = name
        .iter()
        .rposition(|&byte| byte == b'.')
        .filter(|&at| at > 0 && !is_dir && name.len() - at <= 16)
        .unwrap_or(name.len());
    let (stem, extension) = name.split_at(split);
    (2..10_000u32).find_map(|number| {
        // Stay within the 255-byte limit for one name.
        let kept = &stem[..stem.len().min(230)];
        let mut candidate = kept.to_vec();
        candidate.extend_from_slice(format!(" ({number})").as_bytes());
        candidate.extend_from_slice(extension);
        let path = target.with_file_name(std::ffi::OsString::from_vec(candidate));
        (!taken.contains(&path) && fs::symlink_metadata(&path).is_err()).then_some(path)
    })
}

/// Resolve drop sources into destination paths without modifying anything.
/// Keeping this on the caller's thread lets the UI ask about conflicts before
/// a background worker starts copying or moving files.
/// Whether `source` lives on a different filesystem than the destination
/// directory, by comparing device ids. Unknown on error (treated as same).
pub fn cross_device(source: &Path, destination_dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let source_dir = source.parent().unwrap_or(source);
    match (fs::metadata(source_dir), fs::metadata(destination_dir)) {
        (Ok(source_meta), Ok(destination_meta)) => source_meta.dev() != destination_meta.dev(),
        _ => false,
    }
}

pub fn plan_drop(
    destination: &Path,
    paths: Vec<PathBuf>,
    copy: bool,
) -> Result<Vec<DropTransfer>, String> {
    let mut transfers = Vec::new();
    let mut seen = HashSet::new();
    for source in paths {
        // Dropping an item back into its own folder is a no-op, and duplicate
        // URIs in the drag payload must not be processed twice.
        if source.parent() == Some(destination) || source == destination {
            continue;
        }
        if !seen.insert(source.clone()) {
            continue;
        }
        if !copy {
            if let (Ok(canonical_source), Ok(canonical_destination)) =
                (fs::canonicalize(&source), fs::canonicalize(destination))
            {
                if canonical_destination.starts_with(&canonical_source) {
                    return Err(format!("Cannot move {} into itself", source.display()));
                }
            }
        }
        let name = source
            .file_name()
            .ok_or_else(|| format!("{} has no file name", source.display()))?;
        let target = destination.join(name);
        let exists = fs::symlink_metadata(&target).is_ok();
        transfers.push(DropTransfer {
            source,
            target,
            exists,
            replace: false,
        });
    }
    Ok(transfers)
}

#[cfg(test)]
mod keep_both_tests {
    use super::*;

    #[test]
    fn numbers_before_the_extension_and_avoids_taken_names() {
        let target = Path::new("/nonexistent/photo.jpg");
        let mut taken = HashSet::new();
        let first = keep_both_name(target, &taken).unwrap();
        assert_eq!(first, Path::new("/nonexistent/photo (2).jpg"));
        taken.insert(first);
        assert_eq!(
            keep_both_name(target, &taken).unwrap(),
            Path::new("/nonexistent/photo (3).jpg")
        );
        assert_eq!(
            keep_both_name(Path::new("/nonexistent/.profile"), &taken).unwrap(),
            Path::new("/nonexistent/.profile (2)")
        );
    }
}
