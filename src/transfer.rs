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
    Progress(u64, Option<u64>, String),
    Done(Result<String, String>),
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
