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
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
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
    /// Extra volume top directories to scan (in addition to mounted
    /// filesystems discovered at runtime). Tests inject fake volumes here
    /// because a real mount is not available in a unit test.
    volumes: Vec<PathBuf>,
}

impl Default for TrashContext {
    fn default() -> Self {
        Self {
            data_home: default_data_home(),
            uid: current_uid(),
            volumes: Vec::new(),
        }
    }
}

/// The set of paths one empty operation may delete, captured before
/// any deletion (see [`TrashContext::snapshot`]).
#[derive(Debug, Clone)]
pub struct TrashSnapshot {
    pub entries: Vec<TrashEntry>,
    /// Orphan payloads/infos present when the snapshot was taken.
    pub orphans: Vec<PathBuf>,
}

impl TrashContext {
    pub fn new(data_home: impl Into<PathBuf>) -> Self {
        Self {
            data_home: data_home.into(),
            uid: current_uid(),
            volumes: Vec::new(),
        }
    }

    pub fn data_home(&self) -> &Path {
        &self.data_home
    }

    /// Add a volume top directory whose trash should be listed/handled
    /// alongside the home trash. Mounted volumes are also discovered
    /// automatically; this exists for callers (and tests) that know about a
    /// volume the mount table scan missed.
    pub fn with_volume(mut self, topdir: impl Into<PathBuf>) -> Self {
        self.volumes.push(topdir.into());
        self
    }

    /// Every trash root this context covers: the home trash plus, for each
    /// mounted (or injected) volume, its shared `.Trash/$uid` when usable
    /// and its private `.Trash-$uid`. Each root is paired with the volume
    /// top directory it belongs to (`None` for the home trash) so relative
    /// `.trashinfo` paths can be resolved against it.
    pub fn trash_roots(&self) -> Vec<(PathBuf, Option<PathBuf>)> {
        let mut roots: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        let push = |roots: &mut Vec<(PathBuf, Option<PathBuf>)>,
                    root: PathBuf,
                    topdir: Option<PathBuf>| {
            if !roots.iter().any(|(existing, _)| existing == &root) {
                roots.push((root, topdir));
            }
        };
        push(&mut roots, self.home_trash(), None);
        let mut topdirs = self.volumes.clone();
        for topdir in discovered_topdirs() {
            if !topdirs.contains(&topdir) {
                topdirs.push(topdir);
            }
        }
        for topdir in topdirs {
            if let Some(shared) = usable_shared_trash(&topdir, self.uid) {
                push(&mut roots, shared, Some(topdir.clone()));
            }
            push(
                &mut roots,
                topdir.join(format!(".Trash-{}", self.uid)),
                Some(topdir),
            );
        }
        roots
    }

    /// `files/` directory of every trash root covered by this context.
    pub fn files_dirs(&self) -> Vec<PathBuf> {
        self.trash_roots()
            .into_iter()
            .map(|(root, _)| root.join("files"))
            .collect()
    }

    /// True when `path` is the `files/` directory of any covered trash
    /// (home or per-volume). Comparison falls back to canonical paths so
    /// symlinked spellings of the same directory still match.
    pub fn is_files_dir(&self, path: &Path) -> bool {
        self.files_dirs().iter().any(|candidate| {
            candidate == path
                || matches!(
                    (fs::canonicalize(candidate), fs::canonicalize(path)),
                    (Ok(a), Ok(b)) if a == b
                )
        })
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
        let mut entries = Vec::new();
        for (root, topdir) in self.trash_roots() {
            // A broken/unreadable volume trash skips that volume only; it
            // must never hide the home trash (or vice versa).
            entries.extend(self.list_root(&root, topdir.as_deref()));
        }
        entries.sort_by(|a, b| {
            b.deletion_date
                .cmp(&a.deletion_date)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(entries)
    }

    fn list_root(&self, root: &Path, topdir: Option<&Path>) -> Vec<TrashEntry> {
        let info_dir = root.join("info");
        let files_dir = root.join("files");
        let mut entries = Vec::new();

        let Ok(read_dir) = fs::read_dir(&info_dir) else {
            return entries;
        };

        for item in read_dir {
            // One bad entry must not abort the whole listing: skip it.
            let Ok(item) = item else { continue };
            let name = item.file_name();
            // Byte-based suffix check so non-UTF-8 trash names are listed
            // instead of being silently skipped.
            let Some(base_bytes) = name.as_bytes().strip_suffix(b".trashinfo") else {
                continue;
            };
            let base_name = OsString::from_vec(base_bytes.to_vec());
            let info_path = item.path();
            let Ok(Some((original, deletion_date))) = parse_trashinfo(&info_path) else {
                continue;
            };
            // Per-volume trash may store paths relative to the volume's
            // top directory; resolve those. Home trash paths are absolute.
            let original = if original.is_absolute() {
                original
            } else if let Some(topdir) = topdir {
                topdir.join(&original)
            } else {
                absolute_path(&original)
            };
            let trash_path = files_dir.join(&base_name);
            let Ok(metadata) = fs::symlink_metadata(&trash_path) else {
                // Payload missing: skip the row, but NEVER delete the info
                // file here. trash() writes the info file before moving
                // the payload, so a listing racing an in-flight trash
                // would delete live bookkeeping and orphan the item.
                continue;
            };
            entries.push(TrashEntry {
                name: base_name,
                original,
                info_path,
                trash_path,
                deletion_date,
                size: metadata.len(),
                is_directory: metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
            });
        }
        entries
    }

    /// Move `path` into the trash and return the created entry.
    pub fn trash(&self, path: &Path) -> io::Result<TrashEntry> {
        let metadata = fs::symlink_metadata(path)?;
        let absolute = absolute_path(path);
        let (trash_root, files_dir, info_dir) = self.destination_dirs(path, &metadata)?;
        ensure_private_dir(&trash_root)?;
        ensure_private_dir(&files_dir)?;
        ensure_private_dir(&info_dir)?;

        let name = allocate_name(
            &files_dir,
            &info_dir,
            path.file_name().unwrap_or(OsStr::new("item")),
        )?;
        let mut info_name = name.clone();
        info_name.push(".trashinfo");
        let info_path = info_dir.join(info_name);
        let trash_path = files_dir.join(&name);
        let deletion_date = format_deletion_date(SystemTime::now());

        let info = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode_path(&absolute),
            deletion_date
        );
        write_new(&info_path, info.as_bytes())?;

        match rename_with_retry(path, &trash_path) {
            Ok(()) => {}
            Err(error) if crate::ops::is_exdev(&error) => {
                // Cross-device rename can still happen if the filesystem
                // id was misleading. Fall back to copy-then-delete, and
                // keep the info file on success: it is the only record
                // linking the payload back to its original location.
                if let Err(copy_error) = copy_then_remove(path, &trash_path, &metadata) {
                    let _ = fs::remove_file(&info_path);
                    return Err(copy_error);
                }
            }
            Err(error) => {
                let _ = fs::remove_file(&info_path);
                return Err(error);
            }
        }

        Ok(TrashEntry {
            name,
            original: absolute,
            info_path,
            trash_path,
            deletion_date: Some(deletion_date),
            size: metadata.len(),
            is_directory: metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
        })
    }

    pub fn restore(&self, entry: &TrashEntry) -> io::Result<PathBuf> {
        // Atomically claim the destination: renameat2(RENAME_NOREPLACE)
        // fails instead of overwriting if another process creates the
        // name between the existence check and the rename, and the
        // loop then retries with the next unique name. (Plain rename
        // would silently overwrite the racer's file.)
        let mut destination = if crate::ops::path_exists(&entry.original)? {
            unique_path(&entry.original)?
        } else {
            entry.original.clone()
        };
        for _ in 0..10_000 {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            match rename_with_retry(&entry.trash_path, &destination) {
                Ok(()) => {
                    let _ = fs::remove_file(&entry.info_path);
                    return Ok(destination);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    destination = unique_path(&entry.original)?;
                }
                Err(error) if crate::ops::is_exdev(&error) => {
                    let metadata = fs::symlink_metadata(&entry.trash_path)?;
                    match copy_then_remove(&entry.trash_path, &destination, &metadata) {
                        Ok(()) => {
                            let _ = fs::remove_file(&entry.info_path);
                            return Ok(destination);
                        }
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            destination = unique_path(&entry.original)?;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "unable to allocate a unique restore name",
        ))
    }

    pub fn remove_permanently(&self, entry: &TrashEntry) -> io::Result<()> {
        crate::ops::remove_path(&entry.trash_path)?;
        match fs::remove_file(&entry.info_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Capture everything `empty_snapshot` may delete: the listed
    /// entries plus the orphan payloads/infos (invisible to `list()`)
    /// present right now. Anything trashed after this point is not in
    /// the snapshot and survives the empty, even if it reuses a name
    /// freed by a deletion earlier in the same empty operation.
    pub fn snapshot(&self) -> io::Result<TrashSnapshot> {
        let entries = self.list()?;
        let known: std::collections::HashSet<PathBuf> = entries
            .iter()
            .flat_map(|entry| [entry.trash_path.clone(), entry.info_path.clone()])
            .collect();
        let mut orphans = Vec::new();
        for (root, _) in self.trash_roots() {
            for sub in ["files", "info"] {
                let dir = root.join(sub);
                if let Ok(read_dir) = fs::read_dir(&dir) {
                    for item in read_dir.flatten() {
                        let path = item.path();
                        if !known.contains(&path) {
                            orphans.push(path);
                        }
                    }
                }
            }
        }
        Ok(TrashSnapshot { entries, orphans })
    }

    /// Permanently delete exactly the snapshot's entries and orphans.
    /// Attempt every path; report the first failure afterwards instead
    /// of leaving the remaining paths behind.
    pub fn empty_snapshot(&self, snapshot: &TrashSnapshot) -> io::Result<()> {
        let mut first_error: Option<io::Error> = None;
        let mut note = |result: io::Result<()>| {
            if first_error.is_none() {
                first_error = result.err();
            }
        };
        for entry in &snapshot.entries {
            note(self.remove_permanently(entry));
        }
        for path in &snapshot.orphans {
            // Shared removal handles read-only trees (chmods dirs as
            // it descends) instead of dying with EACCES on them.
            match crate::ops::remove_path(path) {
                Ok(()) => {}
                // Already gone (restored or removed concurrently): the
                // goal state is reached, so that is not an error.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => note(Err(error)),
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn empty(&self) -> io::Result<()> {
        let snapshot = self.snapshot()?;
        self.empty_snapshot(&snapshot)
    }

    fn destination_dirs(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let home_trash = self.home_trash();
        let use_home = metadata.dev() == self.home_device()?;
        if use_home {
            return Ok((
                home_trash.clone(),
                home_trash.join("files"),
                home_trash.join("info"),
            ));
        }

        let topdir = find_topdir(path)?;
        // Shared `$topdir/.Trash/$uid` is only usable when `.Trash` is a
        // real (non-symlink) directory with the sticky bit set, so one user
        // cannot redirect another user's trash. Otherwise fall back to the
        // private `$topdir/.Trash-$uid`.
        if let Some(shared) = usable_shared_trash(&topdir, self.uid) {
            return Ok((shared.clone(), shared.join("files"), shared.join("info")));
        }
        let private = topdir.join(format!(".Trash-{}", self.uid));
        Ok((private.clone(), private.join("files"), private.join("info")))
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
    // Single shared implementation in ops (no unsafe, no env fallback).
    // Trash needs a concrete uid for `.Trash-$uid` paths, so on the
    // (already warned) fallback we use 0 and say so once, loudly.
    crate::ops::current_uid().unwrap_or_else(|| {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            eprintln!(
                "folnix: warning: could not determine current uid (no /proc/self); trash paths may be wrong"
            );
        });
        0
    })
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

/// Create `path` (and missing parents) with mode 0700, or verify an
/// existing directory is usable. Per the trash specification the trash
/// directories are private to the user; a symlinked directory is refused
/// so a planted link cannot redirect trashed files elsewhere.
fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("trash directory {} is not a real directory", path.display()),
                ));
            }
            // Tighten a directory we manage; best-effort when an admin
            // pre-created it with different ownership.
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700).recursive(true);
            builder.create(path)
        }
        Err(error) => Err(error),
    }
}

/// The shared trash `$topdir/.Trash/$uid` is usable only when `.Trash` is
/// a real directory (not a symlink) with the sticky bit set, and the
/// per-user subdirectory is not a symlink. Returns the per-user directory.
fn usable_shared_trash(topdir: &Path, uid: u32) -> Option<PathBuf> {
    let shared_root = topdir.join(".Trash");
    let metadata = fs::symlink_metadata(&shared_root).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return None;
    }
    if metadata.mode() & 0o1000 == 0 {
        return None;
    }
    let uid_dir = shared_root.join(uid.to_string());
    if let Ok(metadata) = fs::symlink_metadata(&uid_dir) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return None;
        }
    }
    Some(uid_dir)
}

/// Mount points from `/proc/mounts`, de-duplicated. These are the volume
/// top directories that may carry a `.Trash-$uid` / `.Trash/$uid`.
fn discovered_topdirs() -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let mut topdirs: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(_device) = fields.next() else {
            continue;
        };
        let Some(mountpoint) = fields.next() else {
            continue;
        };
        let topdir = PathBuf::from(unescape_mount_field(mountpoint));
        if !topdirs.contains(&topdir) {
            topdirs.push(topdir);
        }
    }
    topdirs
}

fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &field[index + 1..index + 4];
            if let Ok(value) = u8::from_str_radix(digits, 8) {
                out.push(value);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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

/// Move `source` to `destination` without ever overwriting an
/// existing destination: files/symlinks claim the name with an
/// atomic hard link (EEXIST if a racer got there first), dirs
/// claim it with a placeholder directory that the rename then
/// replaces. Cross-device moves fail with EXDEV for the caller's
/// copy fallback.
fn rename_no_replace(source: &Path, destination: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        // Claim the name atomically with a placeholder directory
        // (EEXIST if a racer got there first), then rename over
        // our own placeholder.
        fs::create_dir(destination)?;
        match fs::rename(source, destination) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_dir(destination);
                Err(error)
            }
        }
    } else {
        // hard_link fails atomically with EEXIST instead of
        // overwriting, and the destination is complete from the
        // moment it appears; then drop the trash-side name.
        fs::hard_link(source, destination)?;
        if let Err(error) = fs::remove_file(source) {
            let _ = fs::remove_file(destination);
            return Err(error);
        }
        Ok(())
    }
}

/// Rename, retrying once after making a read-only directory
/// owner-writable: renaming a directory rewrites its `..` entry,
/// which the kernel requires write permission on the directory
/// itself for, so a 0555 directory otherwise fails with EACCES
/// (os error 13) even though both parents are writable. The chmod
/// goes through a no-follow descriptor (never through a swapped-in
/// symlink) and the directory's original mode is restored after a
/// successful rename, so a trashed-then-restored read-only folder
/// comes back with its original permissions.
fn rename_with_retry(source: &Path, destination: &Path) -> io::Result<()> {
    match rename_no_replace(source, destination) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let is_dir = fs::symlink_metadata(source)
                .map(|meta| meta.file_type().is_dir())
                .unwrap_or(false);
            if !is_dir {
                return Err(error);
            }
            let original = crate::ops::chmod_dir_owner_writable(source);
            let result = rename_no_replace(source, destination);
            if result.is_ok() {
                if let Some(mode) = original {
                    crate::ops::restore_dir_mode(destination, mode);
                }
            }
            result
        }
        result => result,
    }
}

/// Fuzz-harness surface: parse a `.trashinfo` file's contents,
/// returning the parsed entry or `None` for malformed input.
#[doc(hidden)]
pub fn fuzz_parse_trashinfo_file(path: &Path) -> Option<(PathBuf, Option<String>)> {
    parse_trashinfo(path).ok().flatten()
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
                // A NUL in the decoded path can never name a real
                // file; treat it as malformed rather than handing a
                // poisoned path to restore/display callers.
                let decoded = percent_decode(value.trim());
                if !decoded.contains(&0) {
                    original = Some(PathBuf::from(OsString::from_vec(decoded)));
                }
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
        let mut info_name = name.clone();
        info_name.push(".trashinfo");
        if !crate::ops::path_exists(&files_dir.join(&name))?
            && !crate::ops::path_exists(&info_dir.join(info_name))?
        {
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
        if !crate::ops::path_exists(&candidate)? {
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
    crate::ops::remove_path(source)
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
        fs::set_permissions(destination, crate::ops::sanitized_permissions(metadata))?;
        crate::ops::apply_metadata_times(destination, metadata);
        Ok(())
    } else {
        // create_new (not fs::copy): a destination created by a
        // racing process since the restore check must fail with
        // EEXIST instead of being truncated/overwritten.
        let mut input = fs::File::open(source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        io::copy(&mut input, &mut output)?;
        drop(output);
        fs::set_permissions(destination, crate::ops::sanitized_permissions(metadata))?;
        crate::ops::apply_metadata_times(destination, metadata);
        Ok(())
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
            std::env::temp_dir().join(format!("folnix-trash-{}-{stamp}", std::process::id()));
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

    fn fake_volume_entry(
        context: &TrashContext,
        volume: &Path,
        shared: bool,
        name: &str,
        original: &Path,
        payload: &[u8],
    ) -> PathBuf {
        let root = if shared {
            volume.join(".Trash").join(context.uid.to_string())
        } else {
            volume.join(format!(".Trash-{}", context.uid))
        };
        fs::create_dir_all(root.join("info")).unwrap();
        fs::create_dir_all(root.join("files")).unwrap();
        fs::write(root.join("files").join(name), payload).unwrap();
        let info = format!(
            "[Trash Info]\nPath={}\nDeletionDate=2026-01-01T00:00:00\n",
            percent_encode_path(original)
        );
        let info_path = root.join("info").join(format!("{name}.trashinfo"));
        fs::write(&info_path, info).unwrap();
        info_path
    }

    #[test]
    fn per_volume_trash_is_listed_restored_and_emptied() {
        let root = temp_dir();
        let volume = root.join("volume");
        fs::create_dir_all(&volume).unwrap();
        let context = TrashContext {
            data_home: root.join("data"),
            uid: current_uid(),
            volumes: vec![volume.clone()],
        };
        // One entry in the home trash, one in the private volume trash.
        let home_file = root.join("home-file.txt");
        fs::write(&home_file, b"home").unwrap();
        context.trash(&home_file).unwrap();
        let original = volume.join("usb-file.txt");
        fake_volume_entry(&context, &volume, false, "usb-file.txt", &original, b"usb");

        let listed = context.list().unwrap();
        assert_eq!(listed.len(), 2, "home and volume entries both listed");
        let volume_entry = listed
            .iter()
            .find(|entry| entry.original == original)
            .expect("volume entry listed");
        let restored = context.restore(volume_entry).unwrap();
        assert_eq!(restored, original);
        assert_eq!(fs::read(&original).unwrap(), b"usb");

        // Re-trash into the volume and empty everything via the context.
        fake_volume_entry(&context, &volume, false, "usb-file.txt", &original, b"usb");
        assert_eq!(context.list().unwrap().len(), 2);
        context.empty().unwrap();
        assert!(context.list().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_trash_requires_sticky_bit() {
        let root = temp_dir();
        let volume = root.join("volume");
        fs::create_dir_all(volume.join(".Trash")).unwrap();
        let context = TrashContext {
            data_home: root.join("data"),
            uid: current_uid(),
            volumes: vec![volume.clone()],
        };
        // Unusable while .Trash lacks the sticky bit.
        fake_volume_entry(
            &context,
            &volume,
            true,
            "shared.txt",
            &volume.join("shared.txt"),
            b"s",
        );
        assert!(context.list().unwrap().is_empty());
        assert_eq!(usable_shared_trash(&volume, context.uid), None);
        // With the sticky bit it becomes usable and its entries appear.
        fs::set_permissions(volume.join(".Trash"), fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(usable_shared_trash(&volume, context.uid).is_some());
        assert_eq!(context.list().unwrap().len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_trashinfo_skips_only_that_entry() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let good = root.join("good.txt");
        fs::write(&good, b"good").unwrap();
        context.trash(&good).unwrap();
        // Plant unreadable/binary garbage and a Path-less info file.
        let info_dir = context.info_dir();
        fs::write(info_dir.join("junk.trashinfo"), b"\xff\xfe not ini").unwrap();
        fs::write(
            info_dir.join("nopath.trashinfo"),
            "[Trash Info]\nDeletionDate=x\n",
        )
        .unwrap();
        let listed = context.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original, good);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trash_directories_are_created_private() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let source = root.join("file.txt");
        fs::write(&source, b"x").unwrap();
        context.trash(&source).unwrap();
        for dir in [
            context.home_trash(),
            context.files_dir(),
            context.info_dir(),
        ] {
            let mode = fs::metadata(&dir).unwrap().mode();
            assert_eq!(mode & 0o777, 0o700, "{} mode {:o}", dir.display(), mode);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relative_paths_resolve_against_cwd_once() {
        let root = temp_dir();
        let previous = std::env::current_dir().unwrap();
        fs::write(root.join("file.txt"), b"x").unwrap();
        std::env::set_current_dir(&root).unwrap();
        let result = absolute_path(Path::new("file.txt"));
        let topdir = find_topdir(Path::new("file.txt")).ok();
        std::env::set_current_dir(previous).unwrap();
        assert_eq!(result, root.join("file.txt"));
        assert!(topdir.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ghost_info_file_is_not_deleted_by_listing() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        fs::create_dir_all(context.info_dir()).unwrap();
        fs::create_dir_all(context.files_dir()).unwrap();
        let info = context.info_dir().join("ghost.trashinfo");
        fs::write(
            &info,
            "[Trash Info]\nPath=/x/ghost.txt\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();
        assert!(context.list().unwrap().is_empty());
        // A racing trash() writes info before moving the payload; listing
        // must not delete that bookkeeping.
        assert!(info.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_utf8_names_round_trip() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let source = root.join(OsString::from_vec(vec![b'a', 0xff, b'.', b't', b'x', b't']));
        fs::write(&source, b"bytes").unwrap();
        let entry = context.trash(&source).unwrap();
        assert_eq!(
            entry.name.as_bytes(),
            vec![b'a', 0xff, b'.', b't', b'x', b't']
        );
        let listed = context.list().unwrap();
        assert_eq!(listed.len(), 1);
        let restored = context.restore(&listed[0]).unwrap();
        assert_eq!(fs::read(&restored).unwrap(), b"bytes");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_removes_orphaned_payloads_and_infos() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let source = root.join("normal.txt");
        fs::write(&source, b"n").unwrap();
        context.trash(&source).unwrap();
        // Orphans: a payload with no info and an info with no payload.
        fs::write(context.files_dir().join("orphan-payload"), b"o").unwrap();
        fs::write(
            context.info_dir().join("orphan-info.trashinfo"),
            "[Trash Info]\nPath=/x/o\n",
        )
        .unwrap();
        context.empty().unwrap();
        assert!(context.list().unwrap().is_empty());
        assert_eq!(fs::read_dir(context.files_dir()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(context.info_dir()).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_snapshot_spares_items_trashed_after_the_snapshot() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let first = root.join("first.txt");
        fs::write(&first, b"1").unwrap();
        context.trash(&first).unwrap();
        let snapshot = context.snapshot().unwrap();

        // Trashed after the snapshot (e.g. while the confirm dialog was
        // up): must survive the empty that uses the snapshot.
        let second = root.join("second.txt");
        fs::write(&second, b"2").unwrap();
        context.trash(&second).unwrap();
        // An orphan created after the snapshot must survive too.
        fs::write(context.files_dir().join("late-orphan"), b"o").unwrap();

        context.empty_snapshot(&snapshot).unwrap();
        let remaining = context.list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].original, second);
        assert!(context.files_dir().join("late-orphan").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn trashinfo_with_nul_in_path_is_rejected() {
        let root = temp_dir();
        let info = root.join("nul.trashinfo");
        fs::write(
            &info,
            b"[Trash Info]\nPath=/tmp/a\x00b.txt\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();
        assert!(parse_trashinfo(&info).unwrap().is_none());
        // Percent-encoded NUL decodes to the same poisoned path.
        fs::write(&info, b"[Trash Info]\nPath=/tmp/a%00b.txt\n").unwrap();
        assert!(parse_trashinfo(&info).unwrap().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn trash_and_restore_readonly_dir_preserves_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        let source = root.join("readonly-dir");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("data.txt"), b"x").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o555)).unwrap();

        // Trashing a 0555 dir needs the rename retry; restoring it
        // must hand back the original mode, not the temporary 0700.
        let entry = context.trash(&source).unwrap();
        let restored = context.restore(&entry).unwrap();
        assert_eq!(
            fs::metadata(&restored).unwrap().permissions().mode() & 0o7777,
            0o555
        );
        assert!(restored.join("data.txt").exists());
        fs::set_permissions(&restored, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_removes_readonly_trees() {
        let root = temp_dir();
        let context = TrashContext::new(root.join("data"));
        // A trashed read-only tree (e.g. extracted archive content
        // with 0555/0500 dirs): unlinking its entries needs write
        // permission on the directories, which empty must grant.
        let source = root.join("readonly-tree");
        let sub = source.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("data.txt"), b"x").unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o555)).unwrap();
        context.trash(&source).unwrap();
        // Orphan read-only payload with no info file.
        let orphan = context.files_dir().join("orphan-ro");
        fs::create_dir(&orphan).unwrap();
        fs::write(orphan.join("junk.txt"), b"j").unwrap();
        fs::set_permissions(&orphan, fs::Permissions::from_mode(0o555)).unwrap();

        context.empty().unwrap();
        assert!(context.list().unwrap().is_empty());
        assert_eq!(fs::read_dir(context.files_dir()).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rename_no_replace_never_overwrites() {
        let root = temp_dir();
        let source = root.join("src.txt");
        let dest = root.join("dst.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&dest, b"existing").unwrap();
        let err = rename_no_replace(&source, &dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
        assert!(source.exists());

        let dir_source = root.join("srcdir");
        fs::create_dir(&dir_source).unwrap();
        let dir_dest = root.join("dstdir");
        fs::create_dir(&dir_dest).unwrap();
        let err = rename_no_replace(&dir_source, &dir_dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(dir_source.exists());

        let free = root.join("free.txt");
        rename_no_replace(&source, &free).unwrap();
        assert_eq!(fs::read(&free).unwrap(), b"new");
        assert!(!source.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn percent_encoding_handles_non_utf8_bytes() {
        let path = PathBuf::from(OsString::from_vec(vec![b'/', b'a', 0xff]));
        let encoded = percent_encode_path(&path);
        assert_eq!(percent_decode(&encoded), vec![b'/', b'a', 0xff]);
    }
}
