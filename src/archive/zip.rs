//! ZIP extraction.
use super::limits::*;
use super::paths::*;
use super::{invalid, ExtractLimits};
use std::{
    fs::{self, File},
    io::{self, BufReader},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub(super) fn extract_zip(
    archive: &Path,
    staging: &Path,
    compressed_bytes: u64,
    limits: &ExtractLimits,
    cancel: Option<&crate::scheduler::CancellationToken>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut zip =
        zip::ZipArchive::new(BufReader::new(File::open(archive)?)).map_err(io::Error::from)?;
    if zip.len() > limits.max_entries {
        return Err(invalid(format!(
            "archive exceeds the maximum of {} entries",
            limits.max_entries
        )));
    }
    let declared_sizes: Vec<u64> = (0..zip.len())
        .map(|index| {
            zip.by_index(index)
                .map(|entry| entry.size())
                .map_err(io::Error::from)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let total: u64 = declared_sizes.iter().copied().sum();
    // Declared sizes are never trusted, but a manifest that already
    // busts the caps or ratio is rejected before writing anything.
    if total > limits.max_total_bytes {
        return Err(invalid(format!(
            "archive exceeds the maximum expanded size of {} bytes",
            limits.max_total_bytes
        )));
    }
    check_compression_ratios(total, compressed_bytes, limits)?;
    let mut budget = ExtractBudget::with_compressed(compressed_bytes, *limits);
    budget.cancel = cancel.cloned();
    let mut done = 0u64;
    let root = Root::open(staging)?;
    for (index, &declared_size) in declared_sizes.iter().enumerate() {
        let mut entry = zip.by_index(index).map_err(io::Error::from)?;
        let raw_name = match entry.name() {
            Ok(name) => name.into_owned(),
            Err(_) => String::from_utf8_lossy(entry.name_raw()).into_owned(),
        };
        let relative = entry
            .enclosed_name()
            .and_then(|path| safe_relative(&path))
            .ok_or_else(|| invalid(format!("unsafe path in archive: {raw_name}")))?;
        budget.count_entry()?;
        check_entry_size(declared_size, limits)?;

        if entry.is_dir() {
            if let Some(removed) = root.create_dir(&relative)? {
                budget.sub_bytes(removed);
            }
            progress(done, Some(total), &raw_name);
            continue;
        }
        let mode = entry.unix_mode();
        if mode.is_some_and(|mode| mode & 0o170_000 == 0o120_000) {
            let target = read_zip_symlink_target(&mut entry)?;
            validate_symlink_target(&relative, &target)?;
            if let Some(removed) = root.symlink(&target, &relative)? {
                budget.sub_bytes(removed);
            }
            continue;
        }
        let (mut file, removed) = root.create_file(&relative)?;
        if let Some(removed) = removed {
            budget.sub_bytes(removed);
        }
        let mut entry_bytes = 0u64;
        copy_entry_capped(
            &mut entry,
            &mut file,
            &mut budget,
            &mut entry_bytes,
            |chunk| {
                done = done.saturating_add(chunk);
                progress(done, Some(total), &raw_name);
            },
        )?;
        if let Some(mode) = mode {
            file.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    check_compression_ratios(budget.total_bytes, fs::metadata(archive)?.len(), limits)?;
    verify_extracted_total(staging, budget.total_bytes)?;
    Ok(())
}
