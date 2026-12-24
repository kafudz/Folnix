//! 7z extraction via the in-tree format reader (no external crate).
use super::limits::*;
use super::paths::*;
use super::sevenz_codecs::Keys;
use super::sevenz_format;
use super::ExtractLimits;
use std::{
    collections::hash_map::Entry,
    io::{self, Write},
    path::Path,
};

pub(super) fn extract_7z(
    archive: &Path,
    staging: &Path,
    compressed_bytes: u64,
    limits: &ExtractLimits,
    cancel: Option<&crate::scheduler::CancellationToken>,
    password: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut keys = Keys::new(password);
    let (info, mut file) = sevenz_format::read_archive(archive, &mut keys)?;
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
    let root = Root::open(staging)?;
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
        if entry.anti {
            continue; // deletion marker, not a file to create
        }
        if entry.is_dir {
            root.create_dir(&relative)?;
            continue;
        }
        let Some(folder_index) = entry.folder_index else {
            // Streamless file entry: create empty file.
            if let (_, Some(removed)) = root.create_file(&relative)? {
                budget.sub_bytes(removed);
            }
            continue;
        };
        let offset = *folder_offsets.get(&folder_index).unwrap_or(&0);
        // Borrow from the cache: copying a solid folder per entry would
        // be quadratic.
        let decoded = match folder_cache.entry(folder_index) {
            Entry::Occupied(cached) => cached.into_mut(),
            Entry::Vacant(slot) => {
                let mut data = Vec::new();
                info.decode_folder_at(&mut file, folder_index, &mut data, &mut keys)?;
                slot.insert(data)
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
                let hint = if info.folder_is_encrypted(folder_index) {
                    " (wrong password or damaged archive)"
                } else {
                    ""
                };
                return Err(super::invalid(format!(
                    "7z CRC mismatch{hint} for {}",
                    entry.name
                )));
            }
        }
        folder_offsets.insert(folder_index, offset + entry.size);
        let (mut file_out, removed) = root.create_file(&relative)?;
        if let Some(removed) = removed {
            budget.sub_bytes(removed);
        }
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

/// Whether extracting `archive` needs a password.
pub(super) fn needs_password(archive: &Path) -> io::Result<bool> {
    match sevenz_format::read_archive(archive, &mut Keys::new(None)) {
        Ok((info, _)) => Ok(info.is_encrypted()),
        // Encrypted headers: not even the file list is readable.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(true),
        Err(error) => Err(error),
    }
}
