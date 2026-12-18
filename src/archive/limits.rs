//! Extraction limits and budget accounting shared by all extractors.

use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

use super::invalid;

/// Extraction safety limits. These guard the whole operation and every
/// individual entry, so a crafted archive cannot expand without bound.
/// The defaults are deliberately far below a typical free disk: an
/// extraction that legitimately needs more than a few GiB is outside what
/// a file manager should unpack in one go without explicit confirmation.
pub const MAX_EXTRACT_ENTRIES: usize = 100_000;
pub const MAX_EXTRACT_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const MAX_EXTRACT_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_EXTRACT_RATIO: u64 = 100;
/// Compressed archives smaller than this may expand up to this floor
/// regardless of ratio, so tiny highly-compressible entries (a few KiB of
/// zeros) are not rejected over header overhead arithmetic.
pub const MIN_RATIO_ALLOWANCE_BYTES: u64 = 1024 * 1024;
pub const MAX_EXTERNAL_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Configurable extraction limits (see the `MAX_EXTRACT_*` defaults).
/// Callers may supply their own via `extract_with_limits`; the GUI uses
/// `from_env`, so `FOLNIX_EXTRACT_MAX_ENTRIES`,
/// `FOLNIX_EXTRACT_MAX_TOTAL_BYTES`, `FOLNIX_EXTRACT_MAX_ENTRY_BYTES`
/// and `FOLNIX_EXTRACT_MAX_RATIO` override the defaults without a
/// recompile. Invalid or zero values fall back to the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractLimits {
    pub max_entries: usize,
    pub max_total_bytes: u64,
    pub max_entry_bytes: u64,
    pub max_ratio: u64,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_EXTRACT_ENTRIES,
            max_total_bytes: MAX_EXTRACT_TOTAL_BYTES,
            max_entry_bytes: MAX_EXTRACT_ENTRY_BYTES,
            max_ratio: MAX_EXTRACT_RATIO,
        }
    }
}

impl ExtractLimits {
    pub fn from_env() -> Self {
        Self::from_env_with(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut limits = Self::default();
        let parse = |name: &str| -> Option<u64> {
            // Accept the pre-rename RUSTFM_* spelling as a fallback.
            let legacy = name.replacen("FOLNIX", "RUSTFM", 1);
            get(name)
                .or_else(|| get(&legacy))
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|v| *v > 0)
        };
        if let Some(v) = parse("FOLNIX_EXTRACT_MAX_ENTRIES") {
            limits.max_entries = usize::try_from(v).unwrap_or(limits.max_entries);
        }
        if let Some(v) = parse("FOLNIX_EXTRACT_MAX_TOTAL_BYTES") {
            limits.max_total_bytes = v;
        }
        if let Some(v) = parse("FOLNIX_EXTRACT_MAX_ENTRY_BYTES") {
            limits.max_entry_bytes = v;
        }
        if let Some(v) = parse("FOLNIX_EXTRACT_MAX_RATIO") {
            limits.max_ratio = v;
        }
        limits
    }

    pub(crate) fn ratio_limit(&self, compressed_bytes: u64) -> u64 {
        compressed_bytes
            .saturating_mul(self.max_ratio)
            .max(MIN_RATIO_ALLOWANCE_BYTES)
    }
}

#[derive(Default)]
pub(crate) struct ExtractBudget {
    limits: ExtractLimits,
    pub(crate) entries: usize,
    pub(crate) total_bytes: u64,
    /// Maximum expanded bytes implied by the compression ratio, when the
    /// compressed size is known up front. Checked on every chunk so a
    /// bomb is aborted during extraction, not after it filled the disk.
    ratio_limit_bytes: Option<u64>,
    pub(crate) cancel: Option<crate::scheduler::CancellationToken>,
}

impl ExtractBudget {
    pub(crate) fn count_entry(&mut self) -> io::Result<()> {
        self.entries = self.entries.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "archive entry count overflow")
        })?;
        if self.entries > self.limits.max_entries {
            return Err(invalid(format!(
                "archive exceeds the maximum of {} entries",
                self.limits.max_entries
            )));
        }
        Ok(())
    }

    pub(crate) fn with_compressed(compressed_bytes: u64, limits: ExtractLimits) -> Self {
        Self {
            ratio_limit_bytes: Some(limits.ratio_limit(compressed_bytes)),
            limits,
            ..Self::default()
        }
    }

    /// Credit back bytes of an earlier duplicate entry that a later
    /// entry overwrites in the staging tree.
    pub(crate) fn sub_bytes(&mut self, bytes: u64) {
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
    }

    pub(crate) fn add_bytes(&mut self, bytes: u64) -> io::Result<()> {
        self.total_bytes = self.total_bytes.checked_add(bytes).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "archive expanded size overflow")
        })?;
        if self.total_bytes > self.limits.max_total_bytes {
            return Err(invalid(format!(
                "archive exceeds the maximum expanded size of {} bytes",
                self.limits.max_total_bytes
            )));
        }
        if let Some(limit) = self.ratio_limit_bytes {
            if self.total_bytes > limit {
                return Err(invalid(format!(
                    "archive exceeds the maximum compression ratio of {}:1",
                    self.limits.max_ratio
                )));
            }
        }
        Ok(())
    }
}

pub(crate) fn check_entry_size(declared: u64, limits: &ExtractLimits) -> io::Result<()> {
    if declared > limits.max_entry_bytes {
        return Err(invalid(format!(
            "archive entry exceeds the maximum entry size of {} bytes",
            limits.max_entry_bytes
        )));
    }
    Ok(())
}

pub(crate) fn check_compression_ratios(
    expanded: u64,
    compressed: u64,
    limits: &ExtractLimits,
) -> io::Result<()> {
    if compressed > 0 {
        if expanded > limits.ratio_limit(compressed) {
            return Err(invalid(format!(
                "archive exceeds the maximum compression ratio of {}:1",
                limits.max_ratio
            )));
        }
    } else if expanded > MIN_RATIO_ALLOWANCE_BYTES {
        return Err(invalid(
            "archive declares expanded content for a zero-byte compressed archive",
        ));
    }
    Ok(())
}

pub(crate) fn copy_entry_capped<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    budget: &mut ExtractBudget,
    entry_bytes: &mut u64,
    mut on_chunk: impl FnMut(u64),
) -> io::Result<u64> {
    let mut buffer = vec![0u8; 128 * 1024];
    let mut written = 0u64;
    loop {
        if budget
            .cancel
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "extraction cancelled",
            ));
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        let read = read as u64;
        written = written
            .checked_add(read)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "entry size overflow"))?;
        if written > budget.limits.max_entry_bytes {
            return Err(invalid(format!(
                "archive entry exceeds the maximum entry size of {} bytes",
                budget.limits.max_entry_bytes
            )));
        }
        *entry_bytes = written;
        budget.add_bytes(read)?;
        writer.write_all(&buffer[..read as usize])?;
        on_chunk(read);
    }
    Ok(written)
}

pub(crate) fn verify_extracted_total(root: &Path, expected: u64) -> io::Result<()> {
    let mut actual = 0u64;
    let mut seen_inodes = std::collections::HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            for child in fs::read_dir(&path)? {
                stack.push(child?.path());
            }
        } else if !metadata.file_type().is_symlink() {
            // Hard-linked entries share an inode and are counted once,
            // matching the budget accounting in extract_tar.
            if seen_inodes.insert((metadata.dev(), metadata.ino())) {
                actual = actual.checked_add(metadata.len()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "extracted size overflow")
                })?;
            }
        }
    }
    if actual != expected {
        return Err(invalid(format!(
            "extracted size mismatch: expected {expected} bytes, found {actual} bytes"
        )));
    }
    Ok(())
}
