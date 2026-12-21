//! Archive entry path safety: traversal and symlink-target validation.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

use super::invalid;

/// Reject absolute paths and `..`; return the normalised relative path.
pub(crate) fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Create a new extraction file without following a symlink at
/// the final component if one appeared since the ancestor check
/// (defense in depth against check-then-create races; the staging
/// tree is also private, 0700).
pub(crate) fn open_new_no_follow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Fail if any existing ancestor of `relative` (below `root`) is a symlink, so
/// nothing is ever written through a link planted by the archive.
pub(crate) fn ensure_no_symlink_ancestors(root: &Path, relative: &Path) -> io::Result<()> {
    let mut current = root.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(invalid(format!(
                        "refusing to extract through symlink {}",
                        relative.display()
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Prepare `output` for a file/symlink entry: a previous entry at the
/// same path (duplicate names in one archive) is removed first so the
/// later entry wins, as in standard tar extraction, instead of
/// aborting the whole extraction with EEXIST. An existing directory
/// is an error (the entry types genuinely conflict).
pub(crate) fn clear_for_file(output: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(output) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            Err(invalid(format!(
                "duplicate archive entry conflicts with directory: {}",
                output.display()
            )))
        }
        Ok(metadata) => {
            let len = metadata.len();
            fs::remove_file(output)?;
            Ok(Some(len))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Prepare `output` for a directory entry: keep an existing directory,
/// remove an existing file/symlink from an earlier entry.
pub(crate) fn clear_for_dir(output: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(output) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(None),
        Ok(metadata) => {
            let len = metadata.len();
            fs::remove_file(output)?;
            Ok(Some(len))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reject symlink targets that are absolute or escape the extraction
/// root when resolved against the link's own directory. Relative targets
/// that stay inside (including `../sibling` within the tree) are fine.
pub(crate) fn validate_symlink_target(link_relative: &Path, target: &Path) -> io::Result<()> {
    if target.as_os_str().is_empty() || target.as_os_str().len() > 4096 {
        return Err(invalid("invalid or oversized symlink target"));
    }
    if target.is_absolute() {
        return Err(invalid(format!(
            "unsafe symlink target in archive: {}",
            target.display()
        )));
    }
    // Depth of the link's parent directory below the extraction root.
    let mut depth = link_relative
        .parent()
        .map(|parent| parent.components().count())
        .unwrap_or(0);
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return Err(invalid(format!(
                        "unsafe symlink target in archive: {}",
                        target.display()
                    )));
                }
                depth -= 1;
            }
            _ => {
                return Err(invalid(format!(
                    "unsafe symlink target in archive: {}",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

/// Read a zip symlink entry: at most 4096 bytes are accepted. Reading one
/// byte past the limit makes the oversize check actually reachable.
pub(crate) fn read_zip_symlink_target<R: Read>(reader: &mut R) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = Vec::new();
    reader.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(invalid("archive symlink target is too long"));
    }
    if bytes.is_empty() {
        return Err(invalid("archive symlink target is empty"));
    }
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}
