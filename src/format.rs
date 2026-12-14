//! Pure formatting helpers (sizes, times, clipboard text) with no GTK
//! widget construction, so they are unit-testable without a display.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use gtk::{gio, glib, prelude::*};

use crate::bookmarks;

/// Human-readable size with the exact byte count appended, for the
/// Properties dialog (e.g. `1.5 KiB (1536 bytes)`).
pub fn format_size_detailed(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else {
        format!("{} ({size} bytes)", format_size(size))
    }
}

/// Total size and item count of a folder tree. Symlinks are counted by their
/// own length and never followed, so a linked folder cannot inflate (or loop)
/// the total. Unreadable entries are skipped rather than failing the walk.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FolderSize {
    pub bytes: u64,
    pub items: u64,
}

/// Bytes a transfer of `path` will move: recursive total for folders,
/// own length for files and symlinks.
pub fn transfer_source_bytes(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => folder_size(path).bytes,
        Ok(metadata) => metadata.len(),
        Err(_) => 0,
    }
}

pub fn folder_size(root: &Path) -> FolderSize {
    let mut total = FolderSize::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            total.items = total.items.saturating_add(1);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => stack.push(path),
                Ok(metadata) => {
                    total.bytes = total.bytes.saturating_add(metadata.len());
                }
                Err(_) => {}
            }
        }
    }
    total
}

/// Clipboard text for `paths`: plain paths for pasting into a terminal or
/// editor, or `file://` URIs (the form internal Copy already used).
pub fn copy_path_text(paths: &[PathBuf], as_uri: bool) -> String {
    if as_uri {
        paths
            .iter()
            .map(|path| bookmarks::path_to_uri(path))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn format_size(size: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = size as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

/// Disk space is shown in decimal gigabytes.
pub fn format_gb(size: u64) -> String {
    format!("{:.1} GB", size as f64 / 1_000_000_000.0)
}

/// Return `(free, total)` bytes for the filesystem containing `path`.
/// `(free, total)` when `path` is exactly a mount root (drive, phone,
/// filesystem root), so Properties can report volume usage instead of a
/// recursive folder walk.
pub fn mount_filesystem_info(path: &Path) -> Option<(u64, u64)> {
    let monitor = gio::VolumeMonitor::get();
    let is_root = monitor
        .mounts()
        .iter()
        .any(|mount| mount.root().path().as_deref() == Some(path));
    if is_root {
        disk_space(path)
    } else {
        None
    }
}

pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let file = gtk::gio::File::for_path(path);
    let info = file
        .query_filesystem_info(
            "filesystem::size,filesystem::free",
            gtk::gio::Cancellable::NONE,
        )
        .ok()?;
    let total = info.attribute_uint64("filesystem::size");
    let free = info.attribute_uint64("filesystem::free");
    if total == 0 {
        return None;
    }
    Some((free, total))
}

/// Fraction of a filesystem in use, for the disk-usage slider.
/// Clamped to 0..=1; a zero total (unknown) reads as empty.
pub fn disk_used_fraction(free: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let used = total.saturating_sub(free);
    (used as f64 / total as f64).clamp(0.0, 1.0)
}

pub fn format_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs() as i64);
    let Some(seconds) = seconds else {
        return "—".to_owned();
    };
    match glib::DateTime::from_unix_local(seconds) {
        Ok(date) => date
            .format("%Y-%m-%d %H:%M")
            .map(|value| value.to_string())
            .unwrap_or_else(|_| "—".into()),
        Err(_) => "—".to_owned(),
    }
}
