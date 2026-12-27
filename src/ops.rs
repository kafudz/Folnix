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

/// What to do about one item that could not be copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Retry,
    Skip,
    Cancel,
}

/// Asked about each item inside a folder that fails.
pub type OnError<'a> = &'a mut dyn FnMut(&Path, &io::Error) -> Resolution;

/// Copy or move one item, asking `on_error` about failures inside a
/// folder. Returns how many items were skipped.
///
/// Skipping never costs data: an incomplete copy does not replace an
/// existing item, and a move with skips keeps the original.
pub fn transfer_path(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    copy: bool,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
    on_error: OnError<'_>,
) -> io::Result<usize> {
    let mut job = CopyJob {
        progress,
        cancel,
        durable: false,
        on_error: Some(on_error),
        skipped: 0,
    };
    if copy {
        job.copy(source, destination, policy)?;
    } else {
        move_with(source, destination, policy, &mut job)?;
    }
    Ok(job.skipped)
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
/// when `cancel` is set (checked between chunks and entries).
///
/// The copy is built under a `*.folnix-partial.N` sibling name and only
/// takes the destination name once complete, so a failure, cancellation
/// or crash never leaves a half-written item under the real name, and
/// never damages an existing one.
pub fn copy_path_with_progress_and_cancel(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let mut job = CopyJob {
        progress,
        cancel,
        durable: false,
        on_error: None,
        skipped: 0,
    };
    job.copy(source, destination, policy)
}

/// Check whether `destination` may be written at all under `policy`.
fn check_destination(source: &Path, destination: &Path, policy: ExistingTarget) -> io::Result<()> {
    if !path_exists(destination)? {
        return Ok(());
    }
    match policy {
        ExistingTarget::Refuse => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination exists",
        )),
        ExistingTarget::Replace => {
            reject_same_entry(source, destination)?;
            reject_replacing_ancestor(source, destination)
        }
    }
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

/// Replacing a folder that contains the source would delete the source
/// and its siblings along with it.
fn reject_replacing_ancestor(source: &Path, destination: &Path) -> io::Result<()> {
    if fs::symlink_metadata(destination)?.is_dir() {
        let parent = source.parent().unwrap_or(Path::new("."));
        if fs::canonicalize(parent)?.starts_with(fs::canonicalize(destination)?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot replace a folder with an item from inside it",
            ));
        }
    }
    Ok(())
}

/// Rename without overwriting, atomically where the filesystem supports
/// `RENAME_NOREPLACE` (some FUSE and network filesystems do not).
pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    use rustix::{fs::RenameFlags, io::Errno};
    match rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        destination,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => Ok(()),
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            if path_exists(destination)? {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            fs::rename(source, destination)
        }
        Err(error) => Err(error.into()),
    }
}

/// Put `new` at `destination`, replacing what is there. The old item is
/// only removed once the new one is in place; if that is impossible the
/// old item stays where it was.
///
/// The outer error means nothing was replaced. The inner one means the
/// new item is in place but the old one could not be fully removed.
fn swap_into_place(new: &Path, destination: &Path) -> io::Result<io::Result<()>> {
    use rustix::fs::RenameFlags;
    if !path_exists(destination)? {
        return rename_noreplace(new, destination).map(Ok);
    }
    // Atomic: afterwards `new` names the old item.
    if rustix::fs::renameat_with(
        rustix::fs::CWD,
        new,
        rustix::fs::CWD,
        destination,
        RenameFlags::EXCHANGE,
    )
    .is_ok()
    {
        return Ok(remove_replaced(new));
    }
    let aside = unique_sibling_path(destination, "folnix-replaced")?;
    rename_noreplace(destination, &aside)?;
    if let Err(error) = rename_noreplace(new, destination) {
        rename_noreplace(&aside, destination).map_err(|restore| {
            io::Error::new(
                restore.kind(),
                format!("{error}; the original item is kept at {}", aside.display()),
            )
        })?;
        return Err(error);
    }
    Ok(remove_replaced(&aside))
}

fn remove_replaced(old: &Path) -> io::Result<()> {
    remove_path(old).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "replaced, but the old item could not be removed and is left at {}: {error}",
                old.display()
            ),
        )
    })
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

struct CopyJob<'a> {
    progress: &'a mut dyn FnMut(u64),
    cancel: Option<&'a crate::scheduler::CancellationToken>,
    /// Flush to disk before reporting success; set when the source will
    /// be deleted afterwards.
    durable: bool,
    on_error: Option<OnError<'a>>,
    skipped: usize,
}

impl CopyJob<'_> {
    fn copy(
        &mut self,
        source: &Path,
        destination: &Path,
        policy: ExistingTarget,
    ) -> io::Result<()> {
        let metadata = fs::symlink_metadata(source)?;
        ensure_not_nested_copy(source, destination, &metadata)?;
        check_destination(source, destination, policy)?;

        let temp = unique_sibling_path(destination, "folnix-partial")?;
        let skipped_before = self.skipped;
        let committed = self
            .entry(source, &temp, &metadata)
            .and_then(|()| {
                if self.skipped > skipped_before
                    && policy == ExistingTarget::Replace
                    && path_exists(destination)?
                {
                    return Err(io::Error::other(
                        "some items could not be copied, so the existing item was kept",
                    ));
                }
                Ok(())
            })
            .and_then(|()| match policy {
                ExistingTarget::Refuse => rename_noreplace(&temp, destination).map(Ok),
                ExistingTarget::Replace => swap_into_place(&temp, destination),
            });
        // Only an uncommitted partial copy of our own is removed here.
        let old_item = committed.inspect_err(|_| {
            let _ = remove_path(&temp);
        })?;
        if self.durable {
            sync_parent(destination)?;
        }
        old_item
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancel.is_some_and(|token| token.is_cancelled()) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "copy cancelled"));
        }
        Ok(())
    }

    fn entry(
        &mut self,
        source: &Path,
        destination: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        self.check_cancelled()?;
        let file_type = metadata.file_type();

        if file_type.is_symlink() {
            let target = fs::read_link(source)?;
            create_symlink(&target, destination)
        } else if file_type.is_dir() {
            // Private until the real mode is applied.
            fs::DirBuilder::new().mode(0o700).create(destination)?;
            for child in fs::read_dir(source)? {
                let child = child?;
                self.child(&child.path(), &destination.join(child.file_name()))?;
            }
            apply_metadata_times(destination, metadata);
            if self.durable {
                fs::File::open(destination)?.sync_all()?;
            }
            fs::set_permissions(destination, sanitized_permissions(metadata))
        } else if file_type.is_file() {
            self.file(source, destination, metadata)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported filesystem entry type",
            ))
        }
    }

    /// Copy one item of a folder, letting `on_error` retry or skip it.
    fn child(&mut self, source: &Path, destination: &Path) -> io::Result<()> {
        loop {
            let result = fs::symlink_metadata(source)
                .and_then(|metadata| self.entry(source, destination, &metadata));
            let Err(error) = result else {
                return Ok(());
            };
            if error.kind() == io::ErrorKind::Interrupted {
                return Err(error);
            }
            let Some(on_error) = self.on_error.as_mut() else {
                return Err(error);
            };
            let resolution = on_error(source, &error);
            // Drop the partial item inside our own staging folder.
            if path_exists(destination)? {
                remove_path(destination)?;
            }
            match resolution {
                Resolution::Retry => {}
                Resolution::Skip => {
                    self.skipped += 1;
                    return Ok(());
                }
                Resolution::Cancel => {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
                }
            }
        }
    }

    /// `fs::copy` with byte-count reporting for transfer progress.
    fn file(
        &mut self,
        source: &Path,
        destination: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        // The source may have been swapped since it was inspected: do not
        // follow a new symlink, and do not block on a new FIFO.
        let mut reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(source)?;
        if !reader.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source changed while it was being copied",
            ));
        }
        // create_new: never follow a symlink or truncate an existing file.
        // Mode 0600 keeps private data private while it is being written.
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(destination)?;
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            self.check_cancelled()?;
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
            (self.progress)(read as u64);
        }
        if self.durable {
            writer.sync_all()?;
        }
        drop(writer);
        apply_metadata_times(destination, metadata);
        fs::set_permissions(destination, sanitized_permissions(metadata))
    }
}

fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::File::open(parent)?.sync_all()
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
/// honours `cancel`. The source is only deleted after the copy is
/// complete and flushed to disk.
pub fn move_path_with_progress_and_cancel(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let mut job = CopyJob {
        progress,
        cancel,
        durable: false,
        on_error: None,
        skipped: 0,
    };
    move_with(source, destination, policy, &mut job)
}

fn move_with(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    job: &mut CopyJob<'_>,
) -> io::Result<()> {
    check_destination(source, destination, policy)?;
    let renamed = match policy {
        ExistingTarget::Refuse => rename_noreplace(source, destination),
        ExistingTarget::Replace => fs::rename(source, destination),
    };
    let Err(error) = renamed else {
        let bytes = tree_bytes(destination);
        if bytes > 0 {
            (job.progress)(bytes);
        }
        return Ok(());
    };
    if is_exdev(&error) {
        return copy_then_remove_with(source, destination, policy, job);
    }
    // rename(2) will not replace a non-empty folder, or swap a file and a
    // folder. Anything else (permissions, read-only) is a real failure.
    let wrong_kind = matches!(
        error.kind(),
        io::ErrorKind::DirectoryNotEmpty
            | io::ErrorKind::AlreadyExists
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::NotADirectory
    );
    if policy == ExistingTarget::Replace && wrong_kind && path_exists(destination)? {
        return swap_into_place(source, destination)?;
    }
    Err(error)
}

/// Move across filesystems: the source is deleted only after a complete
/// copy has been flushed to disk and given its final name.
pub(crate) fn copy_then_remove(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    progress: &mut dyn FnMut(u64),
    cancel: Option<&crate::scheduler::CancellationToken>,
) -> io::Result<()> {
    let mut job = CopyJob {
        progress,
        cancel,
        durable: false,
        on_error: None,
        skipped: 0,
    };
    copy_then_remove_with(source, destination, policy, &mut job)
}

fn copy_then_remove_with(
    source: &Path,
    destination: &Path,
    policy: ExistingTarget,
    job: &mut CopyJob<'_>,
) -> io::Result<()> {
    job.durable = true;
    job.copy(source, destination, policy)?;
    // Something was skipped: the original is the only complete copy.
    if job.skipped > 0 {
        return Ok(());
    }
    remove_path(source).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("copied, but the original could not be removed: {error}"),
        )
    })
}

/// Rename in place. Never overwrites, even if the name appears between
/// the user choosing it and the rename.
pub fn rename_path(source: &Path, destination: &Path) -> io::Result<()> {
    rename_noreplace(source, destination).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(error.kind(), "destination exists")
        } else {
            error
        }
    })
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
    options.read(true).custom_flags(libc::O_NOFOLLOW);
    let file = options.open(dir).ok()?;
    let original = file.metadata().ok()?.permissions().mode() & 0o7777;
    let _ = file.set_permissions(fs::Permissions::from_mode(0o700));
    Some(original)
}

/// Restore a mode previously returned by [`chmod_dir_owner_writable`],
/// again through a no-follow descriptor.
#[cfg(unix)]
pub(crate) fn restore_dir_mode(dir: &Path, mode: u32) {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = fs::OpenOptions::new();
    options.read(true).custom_flags(libc::O_NOFOLLOW);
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

/// Permanently delete `path` without following symlinks.
///
/// Folders are walked through open directory handles, so swapping a
/// subfolder for a link while deleting cannot redirect the deletion.
/// Mounted drives and bind mounts inside the tree are left untouched.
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
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot delete this folder"))?;
    let real = fs::canonicalize(parent)?.join(name);
    remove_tree(&real, &mount_points())
}

/// Mount points, from `/proc/self/mountinfo`.
fn mount_points() -> std::collections::HashSet<PathBuf> {
    fs::read("/proc/self/mountinfo")
        .map(|text| parse_mount_points(&text))
        .unwrap_or_default()
}

fn parse_mount_points(text: &[u8]) -> std::collections::HashSet<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    text.split(|&byte| byte == b'\n')
        .filter_map(|line| line.split(|&byte| byte == b' ').nth(4))
        .map(|field| {
            // Spaces and similar are written as three octal digits.
            let mut out = Vec::with_capacity(field.len());
            let mut rest = field;
            while let Some((&byte, tail)) = rest.split_first() {
                let octal = tail
                    .get(..3)
                    .filter(|_| byte == b'\\')
                    .and_then(|digits| std::str::from_utf8(digits).ok())
                    .and_then(|digits| u8::from_str_radix(digits, 8).ok());
                match octal {
                    Some(value) => {
                        out.push(value);
                        rest = &tail[3..];
                    }
                    None => {
                        out.push(byte);
                        rest = tail;
                    }
                }
            }
            PathBuf::from(std::ffi::OsString::from_vec(out))
        })
        .collect()
}

/// An open folder being emptied.
struct Level {
    fd: std::os::fd::OwnedFd,
    path: PathBuf,
    /// Subfolders still to visit.
    folders: Vec<std::ffi::CString>,
}

fn open_level(
    parent: &std::os::fd::OwnedFd,
    name: &std::ffi::CStr,
    path: PathBuf,
    mounts: &std::collections::HashSet<PathBuf>,
    first_error: &mut Option<io::Error>,
) -> io::Result<Level> {
    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
    use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
    if mounts.contains(&path) {
        return Err(io::Error::other(format!(
            "{} is a mounted drive or folder; unmount it first",
            path.display()
        )));
    }
    // A handle that needs no read permission and never follows a link,
    // used to make our own read-only folder writable.
    let handle = rustix::fs::openat(
        parent,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let link = format!("/proc/self/fd/{}", handle.as_raw_fd());
    if let Ok(metadata) = fs::metadata(&link) {
        let mode = metadata.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = fs::set_permissions(&link, fs::Permissions::from_mode(mode | 0o700));
        }
    }
    let fd = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;

    let mut names = Vec::new();
    for entry in Dir::read_from(&fd)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push((name.to_owned(), entry.file_type()));
        }
    }
    let mut folders = Vec::new();
    for (name, mut kind) in names {
        if kind == FileType::Unknown {
            kind = rustix::fs::statat(&fd, &name, AtFlags::SYMLINK_NOFOLLOW)
                .map(|stat| FileType::from_raw_mode(stat.st_mode))?;
        }
        if kind == FileType::Directory {
            folders.push(name);
        } else if let Err(error) = rustix::fs::unlinkat(&fd, &name, AtFlags::empty()) {
            first_error.get_or_insert(error.into());
        }
    }
    Ok(Level { fd, path, folders })
}

fn remove_tree(path: &Path, mounts: &std::collections::HashSet<PathBuf>) -> io::Result<()> {
    use rustix::fs::{AtFlags, Mode, OFlags};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let parent_fd = rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let name = std::ffi::CString::new(name.as_bytes())?;
    let mut first_error = None;
    // Explicit stack: deep trees must not overflow the call stack.
    let mut stack = vec![open_level(
        &parent_fd,
        &name,
        path.to_path_buf(),
        mounts,
        &mut first_error,
    )?];
    while let Some(level) = stack.last_mut() {
        if let Some(child) = level.folders.pop() {
            let child_path = level
                .path
                .join(std::ffi::OsString::from_vec(child.to_bytes().to_vec()));
            match open_level(&level.fd, &child, child_path, mounts, &mut first_error) {
                Ok(next) => stack.push(next),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
            continue;
        }
        let Some(done) = stack.pop() else {
            break;
        };
        let above = stack.last().map_or(&parent_fd, |level| &level.fd);
        if let Some(own_name) = done.path.file_name() {
            if let Err(error) = rustix::fs::unlinkat(above, own_name, AtFlags::REMOVEDIR) {
                first_error.get_or_insert(error.into());
            }
        }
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
        // Leave room for the suffix within the 255-byte name limit.
        let bytes = name.as_encoded_bytes();
        let kept = &bytes[..bytes.len().min(200)];
        let mut candidate_name = std::os::unix::ffi::OsStringExt::from_vec(kept.to_vec());
        std::ffi::OsString::push(&mut candidate_name, format!(".{suffix}.{index}"));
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
        let path = std::env::temp_dir().join(format!("folnix-ops-{}-{stamp}", std::process::id()));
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

    #[test]
    fn failed_copy_leaves_nothing_and_keeps_the_target() {
        let dir = temp_dir();
        let source = dir.join("tree");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a"), b"new").unwrap();
        // A socket cannot be copied, so the copy fails part-way.
        let _socket = std::os::unix::net::UnixListener::bind(source.join("sock")).unwrap();
        let target = dir.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"old").unwrap();

        assert!(copy_path(&source, &target, ExistingTarget::Replace).is_err());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"old");
        assert!(copy_path(&source, &dir.join("fresh"), ExistingTarget::Refuse).is_err());
        assert!(!dir.join("fresh").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "no partial left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacing_folders_swaps_without_leftovers() {
        let dir = temp_dir();
        let (source, target) = (dir.join("src"), dir.join("dst"));
        for (path, text) in [(&source, "new"), (&target, "old")] {
            fs::create_dir(path).unwrap();
            fs::write(path.join(text), text).unwrap();
        }
        move_path(&source, &target, ExistingTarget::Replace).unwrap();
        assert_eq!(fs::read(target.join("new")).unwrap(), b"new");
        assert!(!target.join("old").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_to_replace_a_folder_containing_the_source() {
        let dir = temp_dir();
        let outer = dir.join("x");
        fs::create_dir_all(outer.join("x")).unwrap();
        fs::write(outer.join("sibling"), b"keep").unwrap();
        for result in [
            move_path(&outer.join("x"), &outer, ExistingTarget::Replace),
            copy_path(&outer.join("x"), &outer, ExistingTarget::Replace),
        ] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert!(outer.join("sibling").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rename_never_overwrites_and_long_names_copy() {
        let dir = temp_dir();
        let long = dir.join("n".repeat(250));
        fs::write(&long, b"long").unwrap();
        fs::write(dir.join("other"), b"other").unwrap();
        assert!(rename_path(&long, &dir.join("other")).is_err());
        assert_eq!(fs::read(dir.join("other")).unwrap(), b"other");
        let copy = dir.join("m".repeat(250));
        copy_path(&long, &copy, ExistingTarget::Refuse).unwrap();
        assert_eq!(fs::read(copy).unwrap(), b"long");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn moves_across_filesystems_keep_content_and_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = temp_dir();
        let other = PathBuf::from("/dev/shm").join(format!("folnix-x-{}", std::process::id()));
        // Skip where there is no second filesystem to test against.
        if fs::create_dir(&other).is_err()
            || fs::metadata(&other).unwrap().dev() == fs::metadata(&dir).unwrap().dev()
        {
            let _ = fs::remove_dir(&other);
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        let source = dir.join("tree");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("secret"), b"data").unwrap();
        fs::set_permissions(source.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
        let target = other.join("tree");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("old"), b"old").unwrap();

        move_path(&source, &target, ExistingTarget::Replace).unwrap();

        assert!(!source.exists());
        assert_eq!(fs::read(target.join("secret")).unwrap(), b"data");
        let mode = fs::metadata(target.join("secret"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1, "no leftovers");
        fs::remove_dir_all(other).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn skipping_keeps_the_original_and_never_replaces() {
        let dir = temp_dir();
        let source = dir.join("tree");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("good"), b"good").unwrap();
        // A socket cannot be copied.
        let _socket = std::os::unix::net::UnixListener::bind(source.join("sock")).unwrap();
        let mut asked = 0;
        let mut answer = |_: &Path, _: &io::Error| {
            asked += 1;
            if asked == 1 {
                Resolution::Retry
            } else {
                Resolution::Skip
            }
        };
        let fresh = dir.join("fresh");
        let skipped = transfer_path(
            &source,
            &fresh,
            ExistingTarget::Refuse,
            true,
            &mut |_| {},
            None,
            &mut answer,
        )
        .unwrap();
        assert_eq!((skipped, asked), (1, 2));
        assert_eq!(fs::read(fresh.join("good")).unwrap(), b"good");
        assert!(!fresh.join("sock").exists());

        let existing = dir.join("existing");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("keep"), b"old").unwrap();
        let mut skip = |_: &Path, _: &io::Error| Resolution::Skip;
        assert!(transfer_path(
            &source,
            &existing,
            ExistingTarget::Replace,
            true,
            &mut |_| {},
            None,
            &mut skip,
        )
        .is_err());
        assert_eq!(fs::read(existing.join("keep")).unwrap(), b"old");
        assert!(source.join("good").exists());

        let mut cancel = |_: &Path, _: &io::Error| Resolution::Cancel;
        let error = transfer_path(
            &source,
            &dir.join("cancelled"),
            ExistingTarget::Refuse,
            true,
            &mut |_| {},
            None,
            &mut cancel,
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!dir.join("cancelled").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "no partial left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_removes_links_not_their_targets() {
        let dir = temp_dir();
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"keep").unwrap();
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("a/b")).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("a/b/link")).unwrap();
        std::os::unix::fs::symlink("nowhere", tree.join("broken")).unwrap();
        remove_path(&tree).unwrap();
        assert!(!tree.exists());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"keep");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mount_table_escapes_are_decoded() {
        let points = parse_mount_points(b"36 35 98:0 / /mnt/My\\040Disk rw - ext4 /dev/sda1 rw\n");
        assert!(points.contains(Path::new("/mnt/My Disk")));
    }

    #[test]
    fn delete_leaves_a_mounted_folder_alone() {
        let dir = temp_dir();
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("drive")).unwrap();
        fs::write(tree.join("plain"), b"x").unwrap();
        // Needs the right to mount; skipped otherwise.
        let mounted = std::process::Command::new("mount")
            .args(["-t", "tmpfs", "none"])
            .arg(tree.join("drive"))
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if mounted {
            fs::write(tree.join("drive/precious"), b"precious").unwrap();
            let error = remove_path(&tree).unwrap_err();
            assert!(error.to_string().contains("mounted"), "{error}");
            assert_eq!(fs::read(tree.join("drive/precious")).unwrap(), b"precious");
            assert!(!tree.join("plain").exists());
            assert!(std::process::Command::new("umount")
                .arg(tree.join("drive"))
                .status()
                .unwrap()
                .success());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_only_filesystems_fail_cleanly() {
        let dir = temp_dir();
        let disk = dir.join("disk");
        fs::create_dir(&disk).unwrap();
        let mount = |args: &[&str]| {
            std::process::Command::new("mount")
                .args(args)
                .arg(&disk)
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        // Needs the right to mount; skipped otherwise.
        if !mount(&["-t", "tmpfs", "none"]) {
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        fs::write(disk.join("file"), b"data").unwrap();
        assert!(mount(&["-o", "remount,ro"]));
        let local = dir.join("local");
        fs::write(&local, b"local").unwrap();

        assert!(copy_path(&local, &disk.join("file"), ExistingTarget::Replace).is_err());
        assert!(rename_path(&disk.join("file"), &disk.join("other")).is_err());
        assert!(remove_path(&disk.join("file")).is_err());
        // Moving off a read-only disk copies, then says the original stays.
        let error = move_path(
            &disk.join("file"),
            &dir.join("moved"),
            ExistingTarget::Refuse,
        )
        .unwrap_err();
        assert!(error.to_string().contains("original"), "{error}");
        assert_eq!(fs::read(dir.join("moved")).unwrap(), b"data");
        assert_eq!(fs::read(disk.join("file")).unwrap(), b"data");

        assert!(std::process::Command::new("umount")
            .arg(&disk)
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(dir).unwrap();
    }
}
