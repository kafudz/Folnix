//! 7z extraction via the in-tree format reader (no external crate).
use super::limits::*;
use super::paths::*;
use super::sevenz_format;
use super::ExtractLimits;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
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
    let (info, mut file) = sevenz_format::read_archive(archive)?;
    // Validate every entry's declared size against the budget before
    // decoding any folder: a solid folder is decoded whole for its
    // first entry, so its total size must be vetted up front.
    {
        let mut validation = ExtractBudget::with_compressed(compressed_bytes, *limits);
        for entry in &info.entries {
            validation.count_entry()?;
            check_entry_size(entry.size, limits)?;
            validation.add_bytes(entry.size)?;
        }
        if info.entries.len() > limits.max_entries {
            return Err(super::invalid("archive exceeds the maximum entry count"));
        }
    }
    let mut budget = ExtractBudget::with_compressed(compressed_bytes, *limits);
    budget.cancel = cancel.cloned();
    let mut done = 0u64;
    // Decode folders in order; entries reference folder payloads by
    // offset within the folder's unpacked stream.
    let mut folder_offsets: std::collections::HashMap<usize, u64> =
        std::collections::HashMap::new();
    let mut folder_cache: std::collections::HashMap<usize, Vec<u8>> =
        std::collections::HashMap::new();
    for entry in &info.entries {
        if let Some(cancel) = &budget.cancel {
            if cancel.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "extraction cancelled",
                ));
            }
        }
        budget.count_entry()?;
        check_entry_size(entry.size, limits)?;
        let relative = safe_relative(Path::new(&entry.name))
            .ok_or_else(|| super::invalid(format!("unsafe path in archive: {}", entry.name)))?;
        ensure_no_symlink_ancestors(staging, &relative)?;
        let output = staging.join(&relative);
        if entry.anti {
            continue; // deletion marker, not a file to create
        }
        if entry.is_dir {
            fs::create_dir_all(&output)?;
            continue;
        }
        let Some(folder_index) = entry.folder_index else {
            // Streamless file entry: create empty file.
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Some(removed) = clear_for_file(&output)? {
                budget.sub_bytes(removed);
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&output)?;
            continue;
        };
        let offset = *folder_offsets.get(&folder_index).unwrap_or(&0);
        let decoded = match folder_cache.get(&folder_index) {
            Some(data) => data.clone(),
            None => {
                let mut data = Vec::new();
                info.decode_folder_at(&mut file, folder_index, &mut data)?;
                folder_cache.insert(folder_index, data.clone());
                data
            }
        };
        let start = offset as usize;
        let end = start.saturating_add(entry.size as usize);
        if end > decoded.len() {
            return Err(super::invalid(format!(
                "7z entry {} exceeds its folder stream",
                entry.name
            )));
        }
        let slice = &decoded[start..end];
        if let Some(crc) = entry.crc {
            if sevenz_format::crc32(slice) != crc {
                return Err(super::invalid(format!(
                    "7z CRC mismatch for {}",
                    entry.name
                )));
            }
        }
        folder_offsets.insert(folder_index, offset + entry.size);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Some(removed) = clear_for_file(&output)? {
            budget.sub_bytes(removed);
        }
        let mut file_out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)?;
        budget.add_bytes(slice.len() as u64)?;
        file_out.write_all(slice)?;
        file_out.flush()?;
        done = done.saturating_add(slice.len() as u64);
        progress(done, None, &entry.name);
    }
    check_compression_ratios(budget.total_bytes, compressed_bytes, limits)?;
    verify_extracted_total(staging, budget.total_bytes)?;
    Ok(())
}

/// Write a stored (Copy) 7z archive from already-collected
/// (name, is_dir, bytes) entries via the in-tree writer.
pub(super) fn write_7z<W: std::io::Write + std::io::Seek>(
    writer: &mut W,
    entries: Vec<(String, bool, Vec<u8>)>,
) -> io::Result<()> {
    sevenz_format::write_archive(writer, entries)
}
