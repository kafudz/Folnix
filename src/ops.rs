//! Conservative filesystem operations.
//!
//! Copy does not follow symlinks. Existing destinations are rejected by default.
//! Cross-filesystem move falls back to copy-then-remove only for EXDEV.

use std::{
    fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingTarget {
    Refuse,
    Replace,
}

/// True when `error` is EXDEV ("cross-device link"): rename(2) refused
/// because source and destination live on different filesystems, so the
/// caller should fall back to copy-then-remove. EXDEV is 18 on every
/// supported Unix (Linux, the BSDs, macOS); named here instead of a magic
/// number at each call site.
pub fn is_exdev(error: &io::Error) -> bool {
    #[cfg(unix)]
    const EXDEV: i32 = 18;
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(EXDEV)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

pub fn copy_path(source: &Path, destination: &Path, policy: ExistingTarget) -> io::Result<()> {
    copy_path_with_progress(source, destination, policy, &mut |_| {})
}

/// Like [`copy_path`], but reports cumulative bytes copied via `progress`
/// (delta per call) so callers can show transfer progress.
pub fn copy_path_with_progress(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    copy_path_with_progress_and_cancel(source, destination, policy, progress, None)
}

/// Like [`copy_path_with_progress`], but aborts with `Interrupted`
/// when `cancel` is set (checked between chunks).
pub fn copy_path_with_progress_and_cancel(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let source_meta = fs::symlink_metadata(source)?;
    ensure_not_nested_copy(source, destination, &source_meta)?;

    if path_exists(destination)? {
        match policy {
            ExistingTarget::Refuse => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination exists",
                ))
            }
            ExistingTarget::Replace => {
                reject_same_entry(source, destination)?;
                // Copy to a sibling temp first; only rename over the
                // destination once the copy fully succeeded, so a failed
                // copy never destroys the existing file.
                let temp = unique_sibling_path(destination, "pcmanfm-rs-partial")?;
                let result = (|| {
                    copy_entry_with_progress(source, &temp, &source_meta, progress, cancel)?;
                    rename_replace(&temp, destination)
                })();
                if result.is_err() {
                    let _ = remove_path(&temp);
                }
                return result;
            }
        }
    }

    copy_entry_with_progress(source, destination, &source_meta, progress, cancel)
}

/// Reject when both paths resolve to the same entry. Broken symlinks are
/// legitimate sources/targets and must not make canonicalization abort.
fn reject_same_entry(source: &Path, destination: &Path) -> io::Result<()> {
    if let (Ok(canonical_source), Ok(canonical_destination)) =
        (fs::canonicalize(source), fs::canonicalize(destination))
    {
        if canonical_source == canonical_destination {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source and destination refer to the same path",
            ));
        }
    }
    Ok(())
}

/// Rename `temp` over `destination`, replacing it atomically where the
/// filesystem permits (same-directory rename). Falls back to
/// remove-then-rename only if the atomic rename is refused because the
/// destination is a non-empty directory.
fn rename_replace(temp: &Path, destination: &Path) -> io::Result<()> {
    match fs::rename(temp, destination) {
        Ok(()) => Ok(()),
        Err(error) => {
            // rename(2) replaces files atomically, but refuses to replace a
            // non-empty directory with a file (and vice versa). Only in that
            // specific case is remove-then-rename acceptable.
            let dest_meta = fs::symlink_metadata(destination);
            let temp_meta = fs::symlink_metadata(temp);
            let dest_is_dir = dest_meta
                .as_ref()
                .map(|m| m.is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            let temp_is_dir = temp_meta
                .as_ref()
                .map(|m| m.is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            if dest_is_dir && temp_is_dir {
                // Directory over a non-empty directory: the temp copy is
                // complete, so removing the old tree and renaming the new
                // one in is the only way to swap them.
                remove_path(destination)?;
                return match fs::rename(temp, destination) {
                    Ok(()) => Ok(()),
                    Err(retry_error) => Err(retry_error),
                };
            }
            if dest_is_dir == temp_is_dir {
                // Same kind (files): rename should have worked; surface
                // the error rather than deleting the destination blindly.
                return Err(error);
            }
            remove_path(destination)?;
            match fs::rename(temp, destination) {
                Ok(()) => Ok(()),
                Err(retry_error) => Err(retry_error),
            }
        }
    }
}

/// Effective uid from /proc/self ownership (no FFI/unsafe), or None when
/// /proc is unavailable. Callers must fail closed on None; there is
/// deliberately no environment-variable fallback ($UID is supplied by
/// whoever launched the process and cannot be trusted for ownership).
pub(crate) fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata("/proc/self").ok().map(|meta| meta.uid())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Process umask parsed from /proc/self/status (no FFI), defaulting to
/// 022 when unavailable. Cached: the umask cannot change under us
/// through any safe std API we use.
pub(crate) fn current_umask() -> u32 {
    static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UMASK.get_or_init(|| {
        #[cfg(unix)]
        {
            if let Ok(status) = fs::read_to_string("/proc/self/status") {
                for line in status.lines() {
                    if let Some(rest) = line.strip_prefix("Umask:") {
                        if let Ok(value) = u32::from_str_radix(rest.trim(), 8) {
                            return value;
                        }
                    }
                }
            }
        }
        0o022
    })
}

/// Permissions for a copied entry: source mode with setuid/setgid/sticky
/// bits stripped and the process umask applied, so copies neither gain
/// privileges nor ignore the user's umask.
pub(crate) fn sanitized_permissions(metadata: &fs::Metadata) -> fs::Permissions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::Permissions::from_mode(metadata.permissions().mode() & 0o777 & !current_umask())
    }
    #[cfg(not(unix))]
    {
        metadata.permissions()
    }
}

/// Best-effort copy of access/modification times (cross-device moves
/// otherwise lose both). Failures are ignored: timestamps are metadata,
/// not worth failing a completed copy over.
pub(crate) fn apply_metadata_times(path: &Path, metadata: &fs::Metadata) {
    if let Ok(file) = fs::File::open(path) {
        let mut times = fs::FileTimes::new();
        if let Ok(modified) = metadata.modified() {
            times = times.set_modified(modified);
        }
        if let Ok(accessed) = metadata.accessed() {
            times = times.set_accessed(accessed);
        }
        let _ = file.set_times(times);
    }
}

fn copy_entry_with_progress(
    source: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let file_type = metadata.file_type();

    if file_type.is_symlink() {
        let target = fs::read_link(source)?;
        create_symlink(&target, destination)
    } else if file_type.is_dir() {
        fs::create_dir(destination)?;
        for child in fs::read_dir(source)? {
            let child = child?;
            let child_destination = destination.join(child.file_name());
            let child_meta = fs::symlink_metadata(child.path())?;
            copy_entry_with_progress(
                &child.path(),
                &child_destination,
                &child_meta,
                progress,
                cancel,
            )?;
        }
        fs::set_permissions(destination, sanitized_permissions(metadata))?;
        apply_metadata_times(destination, metadata);
        Ok(())
    } else if file_type.is_file() {
        copy_file_counted(source, destination, progress, cancel)?;
        fs::set_permissions(destination, sanitized_permissions(metadata))?;
        apply_metadata_times(destination, metadata);
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported filesystem entry type",
        ))
    }
}

/// `fs::copy` with byte-count reporting for transfer progress.
fn copy_file_counted(
    source: &Path,
    destination: &Path,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let mut reader = fs::File::open(source)?;
    // create_new: never follow a symlink planted at the destination, and
    // never truncate an existing file in the Refuse path.
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        if cancel.is_some_and(|token| token.is_cancelled()) {
            drop(writer);
            let _ = fs::remove_file(destination);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "copy cancelled"));
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        progress(read as u64);
    }
    Ok(())
}

/// Total file bytes under `root` (symlinks contribute 0), for reporting a
/// completed rename as progress.
fn tree_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                if let Ok(entries) = fs::read_dir(&path) {
                    for entry in entries.flatten() {
                        stack.push(entry.path());
                    }
                }
            }
            Ok(metadata) if !metadata.file_type().is_symlink() => {
                total = total.saturating_add(metadata.len());
            }
            _ => {}
        }
    }
    total
}

#[cfg(unix)]
fn create_symlink(target: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, destination)
}

#[cfg(not(unix))]
fn create_symlink(_target: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlink copy is only implemented on Unix",
    ))
}

pub(crate) fn path_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn ensure_not_nested_copy(
    source: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
) -> io::Result<()> {
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Ok(());
    }

    let canonical_source = fs::canonicalize(source)?;
    let destination_parent = destination.parent().unwrap_or(Path::new("."));
    let canonical_parent = fs::canonicalize(destination_parent)?;
    let destination_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination has no final path component",
        )
    })?;
    let canonical_destination = canonical_parent.join(destination_name);

    if canonical_destination == canonical_source
        || canonical_destination.starts_with(&canonical_source)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot copy a directory into itself",
        ));
    }
    Ok(())
}

pub fn move_path(source: &Path, destination: &Path, policy: ExistingTarget) -> io::Result<()> {
    move_path_with_progress(source, destination, policy, &mut |_| {})
}

/// Like [`move_path`], but reports copied bytes via `progress` when the move
/// falls back to copy-then-remove, and the entry's full size after an
/// instant rename.
pub fn move_path_with_progress(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    move_path_with_progress_and_cancel(source, destination, policy, progress, None)
}

/// Like [`move_path_with_progress`], but the copy fallback (cross-device)
/// honours `cancel`.
pub fn move_path_with_progress_and_cancel(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    if path_exists(destination)? {
        match policy {
            ExistingTarget::Refuse => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination exists",
                ))
            }
            ExistingTarget::Replace => {
                reject_same_entry(source, destination)?;
                // Do not delete first: rename(2) atomically replaces an
                // existing file on the same filesystem. Directory targets
                // are handled by rename_replace after the copy fallback.
            }
        }
    }
    match fs::rename(source, destination) {
        Ok(()) => {
            let bytes = tree_bytes(destination);
            if bytes > 0 {
                progress(bytes);
            }
            Ok(())
        }
        Err(error) if is_exdev(&error) => {
            copy_path_with_progress_and_cancel(
                source,
                destination,
                ExistingTarget::Replace,
                progress,
                cancel,
            )?;
            remove_path(source)
        }
        Err(error) => {
            // rename onto an existing empty directory (or a directory with
            // a file source) is refused by the OS; fall back to the atomic
            // temp-copy replace so the destination survives failures.
            if path_exists(destination)? {
                copy_path_with_progress_and_cancel(
                    source,
                    destination,
                    ExistingTarget::Replace,
                    progress,
                    cancel,
                )?;
                remove_path(source)
            } else {
                Err(error)
            }
        }
    }
}

pub fn rename_path(source: &Path, destination: &Path) -> io::Result<()> {
    if path_exists(destination)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination exists",
        ));
    }
    fs::rename(source, destination)
}

/// Make a directory owner-writable (0700) via a file descriptor, so
/// the chmod can never land outside the directory even if the path
/// is swapped for a symlink meanwhile: `OpenOptions::open` with
/// O_NOFOLLOW refuses symlinks outright, and `File::set_permissions`
/// is `fchmod` on the descriptor. Returns the directory's original
/// mode (permission bits including setuid/setgid/sticky) so callers
/// that keep the directory can restore it -- deleting inside a
/// directory must not permanently widen or narrow its permissions.
#[cfg(unix)]
pub(crate) fn chmod_dir_owner_writable(dir: &Path) -> Option<u32> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(libc_flags_o_nofollow());
    let file = options.open(dir).ok()?;
    let original = file.metadata().ok()?.permissions().mode() & 0o7777;
    let _ = file.set_permissions(fs::Permissions::from_mode(0o700));
    Some(original)
}

/// libc O_NOFOLLOW value on Linux (40); 0x200 on macOS/BSD. Only the
/// value matters for the custom_flags call; on non-Unix this is dead.
#[cfg(unix)]
fn libc_flags_o_nofollow() -> i32 {
    #[cfg(target_os = "linux")]
    {
        0o400000
    }
    #[cfg(not(target_os = "linux"))]
    {
        0x200
    }
}

/// Restore a mode previously returned by [`chmod_dir_owner_writable`],
/// again through a no-follow descriptor.
#[cfg(unix)]
pub(crate) fn restore_dir_mode(dir: &Path, mode: u32) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(libc_flags_o_nofollow());
    if let Ok(file) = options.open(dir) {
        let _ = file.set_permissions(fs::Permissions::from_mode(mode));
    }
}

#[cfg(not(unix))]
pub(crate) fn chmod_dir_owner_writable(_dir: &Path) -> Option<u32> {
    None
}

#[cfg(not(unix))]
pub(crate) fn restore_dir_mode(_dir: &Path, _mode: u32) {}

/// Rename a file or symlink, deleting nothing. On EACCES the caller
/// decides whether chmodding anything is appropriate (single-file
/// deletion never chmods its parent -- see `remove_path`).
fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

/// Delete a file, symlink, or directory tree. Directories are made
/// owner-writable as the walk descends, so read-only trees delete
/// instead of failing with EACCES (os error 13); symlinks are
/// unlinked, never followed. Deletion is best-effort across the
/// tree: every entry is attempted and the first failure is returned.
pub fn remove_path(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        // A lone file in a read-only directory cannot be unlinked,
        // but chmodding the *parent* would silently change a
        // directory the caller did not ask to delete. Report the
        // EACCES instead; callers deleting whole trees chmod the
        // directories inside the tree themselves below.
        return remove_file(path);
    }
    let mut first_error: Option<io::Error> = None;
    let mut note = |result: io::Result<()>| {
        if first_error.is_none() {
            first_error = result.err();
        }
    };
    // Iterative post-order walk (deep trees must not overflow the
    // stack): collect directories parent-first, remove in reverse.
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let _ = chmod_dir_owner_writable(&dir);
        dirs.push(dir.clone());
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            note(Err(error));
                            continue;
                        }
                    };
                    let child = entry.path();
                    match fs::symlink_metadata(&child) {
                        Ok(meta) if meta.file_type().is_dir() => stack.push(child),
                        Ok(_) => note(fs::remove_file(&child)),
                        Err(error) => note(Err(error)),
                    }
                }
            }
            Err(error) => note(Err(error)),
        }
    }
    for dir in dirs.iter().rev() {
        note(fs::remove_dir(dir));
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub fn unique_sibling_path(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no filename"))?;
    for index in 1..=10_000u32 {
        let mut candidate_name = name.to_os_string();
        candidate_name.push(format!(".{suffix}.{index}"));
        let candidate = parent.join(candidate_name);
        if !path_exists(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate a unique destination name",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_dir() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("pcmanfm-rs-ops-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn copies_file_and_refuses_existing_destination() {
        let dir = temp_dir();
        let src = dir.join("source.txt");
        let dst = dir.join("copy.txt");
        fs::write(&src, b"safe copy").unwrap();
        copy_path(&src, &dst, ExistingTarget::Refuse).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"safe copy");
        assert_eq!(
            copy_path(&src, &dst, ExistingTarget::Refuse)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            copy_path(&src, &src, ExistingTarget::Replace)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(&src).unwrap(), b"safe copy");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_progress_reports_all_bytes() {
        let dir = temp_dir();
        let source = dir.join("tree");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.bin"), vec![7u8; 300_000]).unwrap();
        let sub = source.join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("b.txt"), b"hello").unwrap();

        let destination = dir.join("tree-copy");
        let mut reported = 0u64;
        copy_path_with_progress(
            &source,
            &destination,
            ExistingTarget::Refuse,
            &mut |bytes| reported += bytes,
        )
        .unwrap();
        assert_eq!(reported, 300_005);
        assert_eq!(fs::read(destination.join("a.bin")).unwrap().len(), 300_000);

        let mut reported = 0u64;
        move_path_with_progress(
            &destination,
            &dir.join("tree-moved"),
            ExistingTarget::Refuse,
            &mut |bytes| reported += bytes,
        )
        .unwrap();
        assert_eq!(reported, 300_005);
        assert!(dir.join("tree-moved").join("sub/b.txt").exists());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_copying_directory_into_itself() {
        let dir = temp_dir();
        let source = dir.join("source");
        fs::create_dir(&source).unwrap();
        let nested = source.join("nested");
        fs::create_dir(&nested).unwrap();
        let error = copy_path(&source, &nested.join("copy"), ExistingTarget::Refuse).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn moves_and_replaces_existing_destination() {
        let dir = temp_dir();
        let source = dir.join("source.txt");
        let destination = dir.join("destination.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&destination, b"old").unwrap();
        move_path(&source, &destination, ExistingTarget::Replace).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert!(!source.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copies_symlink_without_following_it() {
        use std::os::unix::fs::symlink;
        let dir = temp_dir();
        let target = dir.join("target");
        fs::write(&target, b"payload").unwrap();
        let source_link = dir.join("source-link");
        let destination_link = dir.join("destination-link");
        symlink("target", &source_link).unwrap();
        copy_path(&source_link, &destination_link, ExistingTarget::Refuse).unwrap();
        assert_eq!(
            fs::read_link(&destination_link).unwrap(),
            PathBuf::from("target")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replace_overwrites_files_and_directories_atomically() {
        let dir = temp_dir();
        // file over file
        let src_file = dir.join("new.txt");
        let dst_file = dir.join("dst.txt");
        fs::write(&src_file, b"new content").unwrap();
        fs::write(&dst_file, b"old content").unwrap();
        copy_path(&src_file, &dst_file, ExistingTarget::Replace).unwrap();
        assert_eq!(fs::read(&dst_file).unwrap(), b"new content");

        // directory over directory (via move with replace)
        let src_dir = dir.join("src-dir");
        fs::create_dir(&src_dir).unwrap();
        fs::write(src_dir.join("a.txt"), b"A").unwrap();
        let dst_dir = dir.join("dst-dir");
        fs::create_dir(&dst_dir).unwrap();
        fs::write(dst_dir.join("stale.txt"), b"stale").unwrap();
        move_path(&src_dir, &dst_dir, ExistingTarget::Replace).unwrap();
        assert_eq!(fs::read(dst_dir.join("a.txt")).unwrap(), b"A");
        assert!(!dst_dir.join("stale.txt").exists());
        assert!(!src_dir.exists());

        // refuse copy must not truncate an existing destination symlink
        #[cfg(unix)]
        {
            let link = dir.join("link-dst2");
            std::os::unix::fs::symlink("nowhere", &link).unwrap();
            let err = copy_path(&src_file, &link, ExistingTarget::Refuse).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        }

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_preserves_times_strips_setuid_and_applies_umask() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let source = dir.join("tool.sh");
        fs::write(&source, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o4755)).unwrap();
        // Pin a known mtime in the past.
        let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past))
            .unwrap();
        let destination = dir.join("copy.sh");
        copy_path(&source, &destination, ExistingTarget::Refuse).unwrap();
        let mode = fs::metadata(&destination).unwrap().permissions().mode();
        assert_eq!(mode & 0o7000, 0, "setuid stripped: {mode:o}");
        assert_eq!(
            mode & 0o777,
            0o755 & !current_umask(),
            "umask applied: {mode:o}"
        );
        let modified = fs::metadata(&destination).unwrap().modified().unwrap();
        assert_eq!(modified, past, "mtime preserved");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelled_copy_aborts_and_removes_partial_file() {
        let dir = temp_dir();
        let source = dir.join("big.bin");
        fs::write(&source, vec![7u8; 300_000]).unwrap();
        let destination = dir.join("big-copy.bin");
        let token = crate::scheduler::CancellationToken::new();
        token.cancel();
        let err = copy_path_with_progress_and_cancel(
            &source,
            &destination,
            ExistingTarget::Refuse,
            &mut |_| {},
            Some(&token),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!destination.exists(), "partial destination removed");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copies_broken_symlinks_and_can_replace_existing_entries() {
        use std::os::unix::fs::symlink;
        let dir = temp_dir();
        let source_link = dir.join("broken-source");
        symlink("missing-target", &source_link).unwrap();
        let destination_link = dir.join("broken-destination");
        copy_path(&source_link, &destination_link, ExistingTarget::Refuse).unwrap();
        assert_eq!(
            fs::read_link(&destination_link).unwrap(),
            PathBuf::from("missing-target")
        );

        let file_destination = dir.join("regular-file");
        fs::write(&file_destination, b"old").unwrap();
        copy_path(&source_link, &file_destination, ExistingTarget::Replace).unwrap();
        assert_eq!(
            fs::read_link(&file_destination).unwrap(),
            PathBuf::from("missing-target")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn remove_single_file_leaves_readonly_parent_alone() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir();
        let parent = root.join("locked");
        fs::create_dir_all(&parent).unwrap();
        let file = parent.join("precious.txt");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();

        // Deleting a lone file must not chmod its parent: the EACCES
        // is reported and the directory keeps its original mode.
        let result = remove_path(&file);
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::metadata(&parent).unwrap().permissions().mode() & 0o7777,
            0o555
        );
        assert!(file.exists());
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn chmod_dir_owner_writable_never_follows_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir();
        let target = root.join("target-dir");
        fs::create_dir_all(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // O_NOFOLLOW refuses the link outright; the target's mode
        // must be untouched (no chmod through the symlink).
        assert!(chmod_dir_owner_writable(&link).is_none());
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o555);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_path_deletes_readonly_tree() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir();
        // Build the tree writable, then lock it down: a 0555
        // directory cannot have its entries unlinked (EACCES), and
        // a 0500 subdirectory cannot even be listed for deletion
        // without first making it writable.
        let tree = root.join("readonly-tree");
        let sub = tree.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("data.txt"), b"x").unwrap();
        fs::write(tree.join("top.txt"), b"y").unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(&tree, fs::Permissions::from_mode(0o555)).unwrap();

        remove_path(&tree).unwrap();
        assert!(!tree.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
