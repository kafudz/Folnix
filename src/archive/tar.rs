//! Tar (and tar.gz) extraction.
use super::limits::*;
use super::paths::*;
use super::{invalid, ExtractLimits};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(super) fn extract_tar<R: Read>(
    reader: R,
    staging: &Path,
    compressed_bytes: u64,
    limits: &ExtractLimits,
    cancel: Option<&crate::scheduler::CancellationToken>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<Vec<(PathBuf, u32)>> {
    let mut archive = tar::Archive::new(reader);
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    let mut budget = ExtractBudget::with_compressed(compressed_bytes, *limits);
    budget.cancel = cancel.cloned();
    let mut done = 0u64;
    // Directory modes are deferred until after the staged tree is
    // renamed into place: applying a 0o555 mode immediately would block
    // extracting the directory's own children, and the kernel refuses
    // to rename a read-only directory afterwards.
    let mut deferred_dir_modes: Vec<(PathBuf, u32)> = Vec::new();
    let root = Root::open(staging)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        budget.count_entry()?;
        let raw_name = entry.path()?.into_owned();
        let entry_size = entry.header().size().unwrap_or(0);
        check_entry_size(entry_size, limits)?;
        let relative = safe_relative(&raw_name)
            .ok_or_else(|| invalid(format!("unsafe path in archive: {}", raw_name.display())))?;
        match entry.header().entry_type() {
            // PAX metadata headers: 'g' (global, e.g. GitHub/git archive
            // tarballs carry a pax_global_header entry) and 'x' (per-file
            // extended attributes). The tar crate applies them to the
            // following entries itself; there is nothing to write here.
            tar::EntryType::XGlobalHeader
            | tar::EntryType::XHeader
            | tar::EntryType::GNULongName
            | tar::EntryType::GNULongLink => {}
            tar::EntryType::Directory => {
                if let Some(removed) = root.create_dir(&relative)? {
                    budget.sub_bytes(removed);
                }
                if let Ok(mode) = entry.header().mode() {
                    deferred_dir_modes.push((relative.clone(), mode & 0o777));
                }
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let (mut file, removed) = root.create_file(&relative)?;
                if let Some(removed) = removed {
                    budget.sub_bytes(removed);
                }
                let mut entry_bytes = 0u64;
                let name = raw_name.to_string_lossy().into_owned();
                copy_entry_capped(
                    &mut entry,
                    &mut file,
                    &mut budget,
                    &mut entry_bytes,
                    |chunk| {
                        done = done.saturating_add(chunk);
                        progress(done, None, &name);
                    },
                )?;
                if let Ok(mode) = entry.header().mode() {
                    let _ = file.set_permissions(fs::Permissions::from_mode(mode & 0o777));
                }
            }
            tar::EntryType::GNUSparse => {
                return Err(invalid(format!(
                    "sparse tar entries are not supported: {}",
                    raw_name.display()
                )));
            }
            tar::EntryType::Symlink => {
                let target = entry.link_name()?.ok_or_else(|| {
                    invalid(format!("symlink has no target: {}", raw_name.display()))
                })?;
                validate_symlink_target(&relative, &target).map_err(|_| {
                    invalid(format!(
                        "invalid or unsafe symlink target for {}",
                        raw_name.display()
                    ))
                })?;
                if let Some(removed) = root.symlink(&target, &relative)? {
                    budget.sub_bytes(removed);
                }
            }
            tar::EntryType::Link => {
                let target_name = entry.link_name()?.ok_or_else(|| {
                    invalid(format!("hard link has no target: {}", raw_name.display()))
                })?;
                let target_relative = safe_relative(&target_name).ok_or_else(|| {
                    invalid(format!("unsafe path in archive: {}", target_name.display()))
                })?;
                let (target_len, removed) = root.hard_link(&target_relative, &relative)?;
                if let Some(removed) = removed {
                    budget.sub_bytes(removed);
                }
                // A hard link shares the target's inode: it adds no new
                // bytes to the budget (verify_extracted_total likewise
                // counts each inode once).
                check_entry_size(target_len, limits)?;
            }
            _ => {
                return Err(invalid(format!(
                    "unsupported tar entry type for {}",
                    raw_name.display()
                )));
            }
        }
        progress(done, None, &raw_name.to_string_lossy());
    }
    // The ratio guard ran on every chunk via the budget (compressed size
    // is the archive file size), so a tar.gz bomb stops mid-stream.
    verify_extracted_total(staging, budget.total_bytes)?;
    Ok(deferred_dir_modes)
}

/// Apply deferred tar directory modes under `base` (deepest paths last
/// collected applied first, so parents go read-only after children).
pub(super) fn apply_deferred_dir_modes(base: &Path, modes: &[(PathBuf, u32)]) {
    let Ok(root) = Root::open(base) else {
        return;
    };
    for (relative, mode) in modes.iter().rev() {
        let _ = root.set_dir_mode(relative, *mode);
    }
}
