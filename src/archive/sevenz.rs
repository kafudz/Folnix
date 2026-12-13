//! 7z extraction.
use super::limits::*;
use super::paths::*;
use super::{sevenz_error, ExtractLimits};
use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
};

pub(super) fn extract_7z(
    archive: &Path,
    staging: &Path,
    compressed_bytes: u64,
    limits: &ExtractLimits,
    cancel: Option<&crate::scheduler::CancellationToken>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut budget = ExtractBudget::with_compressed(compressed_bytes, *limits);
    budget.cancel = cancel.cloned();
    let mut done = 0u64;
    sevenz_rust::decompress_file_with_extract_fn(archive, staging, |entry, reader, _dest| {
        budget.count_entry().map_err(sevenz_rust::Error::io)?;
        let declared_size = entry.size();
        check_entry_size(declared_size, limits).map_err(sevenz_rust::Error::io)?;
        let raw_name = entry.name().to_owned();
        let relative = safe_relative(Path::new(&raw_name)).ok_or_else(|| {
            sevenz_rust::Error::other(format!("unsafe path in archive: {raw_name}"))
        })?;
        ensure_no_symlink_ancestors(staging, &relative).map_err(sevenz_rust::Error::io)?;
        let output = staging.join(&relative);
        if entry.is_directory() {
            fs::create_dir_all(&output).map_err(sevenz_rust::Error::io)?;
            return Ok(true);
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(sevenz_rust::Error::io)?;
        }
        if let Some(removed) = clear_for_file(&output)? {
            budget.sub_bytes(removed);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(sevenz_rust::Error::io)?;
        let mut entry_bytes = 0u64;
        let mut reader = reader;
        copy_entry_capped(
            &mut reader,
            &mut file,
            &mut budget,
            &mut entry_bytes,
            |_| {},
        )
        .map_err(sevenz_rust::Error::io)?;
        done = done.saturating_add(entry_bytes);
        progress(done, None, &raw_name);
        Ok(true)
    })
    .map_err(sevenz_error)?;
    check_compression_ratios(budget.total_bytes, fs::metadata(archive)?.len(), limits)?;
    verify_extracted_total(staging, budget.total_bytes)?;
    Ok(())
}
