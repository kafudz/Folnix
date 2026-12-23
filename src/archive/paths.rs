//! Archive entry path safety: traversal and symlink-target validation.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::{Component, Path, PathBuf},
};

use rustix::{
    fs::{AtFlags, FileType, Mode, OFlags},
    io::Errno,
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

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// A directory tree that extraction writes into.
///
/// Every operation walks from an open handle on the root, one component
/// at a time, with `O_NOFOLLOW`, and then acts relative to the parent's
/// handle (`openat`, `mkdirat`, ...). There is no window between a
/// symlink check and the write: swapping a parent for a link after it
/// was opened cannot redirect anything.
pub(crate) struct Root {
    dir: OwnedFd,
}

impl Root {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let dir = rustix::fs::open(path, DIR_FLAGS, Mode::empty())?;
        Ok(Self { dir })
    }

    /// Open the directory `relative`, optionally creating missing levels.
    fn walk(&self, relative: &Path, create: bool) -> io::Result<OwnedFd> {
        let mut current = self.dir.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(invalid("unsafe path component in archive"));
            };
            if create {
                match rustix::fs::mkdirat(&current, name, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            current = match rustix::fs::openat(&current, name, DIR_FLAGS, Mode::empty()) {
                Ok(next) => next,
                Err(error) => {
                    return Err(match entry_stat(&current, name)? {
                        Some(stat) if FileType::from_raw_mode(stat.st_mode).is_symlink() => {
                            invalid(format!(
                                "refusing to extract through symlink {}",
                                relative.display()
                            ))
                        }
                        _ => error.into(),
                    });
                }
            };
        }
        Ok(current)
    }

    /// Parent handle (created as needed) and final name of `relative`.
    fn parent<'a>(&self, relative: &'a Path) -> io::Result<(OwnedFd, &'a OsStr)> {
        let name = relative
            .file_name()
            .ok_or_else(|| invalid("archive entry has no file name"))?;
        let parent = relative.parent().unwrap_or_else(|| Path::new(""));
        Ok((self.walk(parent, true)?, name))
    }

    /// Create a directory, replacing a file or symlink left by an earlier
    /// entry. Returns the size of anything removed.
    pub(crate) fn create_dir(&self, relative: &Path) -> io::Result<Option<u64>> {
        let (parent, name) = self.parent(relative)?;
        let removed = match entry_stat(&parent, name)? {
            Some(stat) if FileType::from_raw_mode(stat.st_mode).is_dir() => return Ok(None),
            Some(stat) => {
                rustix::fs::unlinkat(&parent, name, AtFlags::empty())?;
                Some(u64::try_from(stat.st_size).unwrap_or(0))
            }
            None => None,
        };
        rustix::fs::mkdirat(&parent, name, Mode::from_raw_mode(0o777))?;
        Ok(removed)
    }

    /// A duplicate entry name in one archive replaces the earlier file,
    /// as in standard tar extraction. An existing directory is an error.
    fn clear(parent: &OwnedFd, name: &OsStr, relative: &Path) -> io::Result<Option<u64>> {
        match entry_stat(parent, name)? {
            Some(stat) if FileType::from_raw_mode(stat.st_mode).is_dir() => Err(invalid(format!(
                "duplicate archive entry conflicts with directory: {}",
                relative.display()
            ))),
            Some(stat) => {
                rustix::fs::unlinkat(parent, name, AtFlags::empty())?;
                Ok(Some(u64::try_from(stat.st_size).unwrap_or(0)))
            }
            None => Ok(None),
        }
    }

    /// Create a new file for writing; also returns the size of any
    /// earlier entry it replaced.
    pub(crate) fn create_file(&self, relative: &Path) -> io::Result<(File, Option<u64>)> {
        let (parent, name) = self.parent(relative)?;
        let removed = Self::clear(&parent, name, relative)?;
        let fd = rustix::fs::openat(
            &parent,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o666),
        )?;
        Ok((File::from(fd), removed))
    }

    pub(crate) fn symlink(&self, target: &Path, relative: &Path) -> io::Result<Option<u64>> {
        let (parent, name) = self.parent(relative)?;
        let removed = Self::clear(&parent, name, relative)?;
        rustix::fs::symlinkat(target, &parent, name)?;
        Ok(removed)
    }

    /// Hard-link `relative` to the already extracted regular file
    /// `target`. Returns the target's size and any replaced size.
    pub(crate) fn hard_link(
        &self,
        target: &Path,
        relative: &Path,
    ) -> io::Result<(u64, Option<u64>)> {
        let target_name = target
            .file_name()
            .ok_or_else(|| invalid("hard link target has no file name"))?;
        let target_parent = self.walk(target.parent().unwrap_or_else(|| Path::new("")), false)?;
        let stat = match entry_stat(&target_parent, target_name)? {
            Some(stat) if FileType::from_raw_mode(stat.st_mode).is_file() => stat,
            _ => {
                return Err(invalid(format!(
                    "hard-link target is not a regular extracted file: {}",
                    target.display()
                )));
            }
        };
        let (parent, name) = self.parent(relative)?;
        let removed = Self::clear(&parent, name, relative)?;
        rustix::fs::linkat(&target_parent, target_name, &parent, name, AtFlags::empty())?;
        Ok((u64::try_from(stat.st_size).unwrap_or(0), removed))
    }

    /// Set a directory's mode without following links anywhere.
    pub(crate) fn set_dir_mode(&self, relative: &Path, mode: u32) -> io::Result<()> {
        let dir = self.walk(relative, false)?;
        File::from(dir).set_permissions(fs::Permissions::from_mode(mode))
    }
}

/// `lstat` of `name` inside `dir`; `None` if it does not exist.
fn entry_stat(dir: &OwnedFd, name: &OsStr) -> io::Result<Option<rustix::fs::Stat>> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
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

#[cfg(test)]
mod tests {
    use super::Root;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        path::{Path, PathBuf},
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folnix-root-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("staging")).unwrap();
        fs::create_dir_all(dir.join("outside")).unwrap();
        dir
    }

    #[test]
    fn nothing_is_written_through_a_symlinked_parent() {
        let dir = scratch("link");
        let staging = dir.join("staging");
        let outside = dir.join("outside");
        fs::write(outside.join("victim"), b"safe").unwrap();
        symlink(&outside, staging.join("sub")).unwrap();
        let root = Root::open(&staging).unwrap();

        assert!(root.create_file(Path::new("sub/new")).is_err());
        assert!(root.create_dir(Path::new("sub/newdir")).is_err());
        assert!(root.symlink(Path::new("x"), Path::new("sub/link")).is_err());
        assert!(root
            .hard_link(Path::new("sub/victim"), Path::new("copy"))
            .is_err());
        assert!(root.set_dir_mode(Path::new("sub"), 0o700).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn final_symlink_is_replaced_not_followed() {
        let dir = scratch("final");
        let staging = dir.join("staging");
        let victim = dir.join("outside/victim");
        fs::write(&victim, b"safe").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&victim, staging.join("name")).unwrap();
        let root = Root::open(&staging).unwrap();

        let (_file, removed) = root.create_file(Path::new("name")).unwrap();
        assert!(removed.is_some());
        assert_eq!(fs::read(&victim).unwrap(), b"safe");
        assert!(fs::symlink_metadata(staging.join("name"))
            .unwrap()
            .is_file());
        fs::remove_dir_all(dir).unwrap();
    }
}
