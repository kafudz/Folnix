//! RAR extraction via an external tool, audited in the staging tree.
use super::limits::*;
use super::paths::*;
use super::{invalid, ExtractLimits};
use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::Command,
    time::Duration,
};

/// External extraction of a legitimate large archive can take far
/// longer than the 120 s default used for listings/thumbnails.
const RAR_EXTRACT_TIMEOUT: Duration = Duration::from_secs(600);

/// Post-extraction audit for externally extracted archives (RAR): the
/// external tool writes unsupervised, so before the staging tree is
/// published verify entry/total caps, the compression ratio, and that no
/// created symlink is absolute or escapes the staging root.
fn verify_external_tree(
    staging: &Path,
    compressed_bytes: u64,
    limits: &ExtractLimits,
) -> io::Result<()> {
    let mut total = 0u64;
    let mut entries = 0usize;
    let mut stack = vec![staging.to_path_buf()];
    while let Some(path) = stack.pop() {
        let metadata = fs::symlink_metadata(&path)?;
        if path != staging {
            entries += 1;
            if entries > limits.max_entries {
                return Err(invalid(format!(
                    "archive exceeds the maximum of {} entries",
                    limits.max_entries
                )));
            }
        }
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let relative = path.strip_prefix(staging).unwrap_or(&path);
            validate_symlink_target(relative, &target)?;
        } else if metadata.mode() & 0o7000 != 0 {
            // Strip setuid/setgid/sticky bits the external tool may have
            // applied, matching the pure-Rust extractors (mode & 0o777).
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(metadata.mode() & 0o777));
            if metadata.is_dir() {
                for child in fs::read_dir(&path)? {
                    stack.push(child?.path());
                }
            } else {
                total = total.checked_add(metadata.len()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "extracted size overflow")
                })?;
                if metadata.len() > limits.max_entry_bytes {
                    return Err(invalid(format!(
                        "archive entry exceeds the maximum entry size of {} bytes",
                        limits.max_entry_bytes
                    )));
                }
            }
        } else if metadata.is_dir() {
            for child in fs::read_dir(&path)? {
                stack.push(child?.path());
            }
        } else {
            total = total.checked_add(metadata.len()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "extracted size overflow")
            })?;
            if metadata.len() > limits.max_entry_bytes {
                return Err(invalid(format!(
                    "archive entry exceeds the maximum entry size of {} bytes",
                    limits.max_entry_bytes
                )));
            }
        }
    }
    check_compression_ratios(total, compressed_bytes, limits)?;
    if total > limits.max_total_bytes {
        return Err(invalid(format!(
            "archive exceeds the maximum expanded size of {} bytes",
            limits.max_total_bytes
        )));
    }
    Ok(())
}

/// Extract a RAR archive with whichever external tool is available
/// (`unrar`, then `7z`, then `bsdtar`). Entry names are listed and validated
/// with the same traversal rules as the pure-Rust extractors before
/// anything is written into the staging directory.
pub(super) fn extract_rar(
    archive: &Path,
    staging: &Path,
    limits: &ExtractLimits,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    // External tools report nothing while running; at least show the
    // archive name with a pulsing bar for the duration.
    let label = archive
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| archive.display().to_string());
    progress(0, None, &label);

    #[derive(Clone, Copy)]
    enum ListParse {
        Lines,
        SevenZ,
    }

    fn run(program: &str, args: &[OsString]) -> io::Result<crate::process::Output> {
        crate::process::run_program(program, args)
    }

    fn run_extraction(program: &str, args: &[OsString]) -> io::Result<crate::process::Output> {
        let mut command = Command::new(program);
        command.args(args);
        crate::process::run_bounded(
            &mut command,
            RAR_EXTRACT_TIMEOUT,
            crate::process::MAX_CAPTURED_OUTPUT,
        )
    }

    /// Declared entry sizes from `7z l -slt` output (one per accepted
    /// entry block, in listing order), when present.
    fn listed_sizes_7z(output: &[u8]) -> Vec<u64> {
        let text = String::from_utf8_lossy(output);
        let lines: Vec<&str> = text.lines().collect();
        let mut sizes = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            if let Some(_path) = lines[i].strip_prefix("Path = ") {
                let followed_by_type = lines
                    .iter()
                    .skip(i + 1)
                    .take(3)
                    .any(|line| line.starts_with("Type = "));
                if followed_by_type {
                    if let Some(size_line) = lines[i + 1..]
                        .iter()
                        .take_while(|line| !line.starts_with("Path = "))
                        .find_map(|line| line.strip_prefix("Size = "))
                    {
                        if let Ok(size) = size_line.trim().parse::<u64>() {
                            sizes.push(size);
                        }
                    }
                }
            }
            i += 1;
        }
        // The first accepted block is the archive header itself.
        if !sizes.is_empty() {
            sizes.remove(0);
        }
        sizes
    }

    fn listed_names(output: &[u8], parse: ListParse) -> Vec<String> {
        let text = String::from_utf8_lossy(output);
        match parse {
            ListParse::Lines => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            ListParse::SevenZ => {
                // `7z l -slt` prints header fields, then for each entry a
                // block starting with `Path = ...` followed by `Type = ...`
                // (and more fields). A file *named* "Path = ..." also
                // contains that text, so only accept a Path line when the
                // following record really starts a new entry block.
                let lines: Vec<&str> = text.lines().collect();
                let mut names = Vec::new();
                let mut i = 0;
                while i < lines.len() {
                    if let Some(path) = lines[i].strip_prefix("Path = ") {
                        let followed_by_type = lines
                            .iter()
                            .skip(i + 1)
                            .take(3)
                            .any(|line| line.starts_with("Type = "));
                        if followed_by_type {
                            names.push(path.to_owned());
                        }
                    }
                    i += 1;
                }
                // The first accepted block is the archive header itself.
                if !names.is_empty() {
                    names.remove(0);
                }
                names
            }
        }
    }

    let archive_arg = archive.as_os_str().to_owned();
    let staging_arg = staging.as_os_str().to_owned();
    let staging_slash = OsString::from(format!("{}/", staging.display()));
    let sevenz_out = OsString::from(format!("-o{}", staging.display()));
    let tools: Vec<(&str, Vec<OsString>, ListParse, Vec<OsString>)> = vec![
        (
            "unrar",
            vec![
                OsString::from("lb"),
                OsString::from("--"),
                archive_arg.clone(),
            ],
            ListParse::Lines,
            vec![
                OsString::from("x"),
                OsString::from("-o+"),
                OsString::from("-y"),
                OsString::from("--"),
                archive_arg.clone(),
                staging_slash,
            ],
        ),
        (
            "7z",
            vec![
                OsString::from("l"),
                OsString::from("-slt"),
                OsString::from("--"),
                archive_arg.clone(),
            ],
            ListParse::SevenZ,
            vec![
                OsString::from("x"),
                OsString::from("-y"),
                sevenz_out,
                OsString::from("--"),
                archive_arg.clone(),
            ],
        ),
        (
            "bsdtar",
            vec![OsString::from("-tf"), archive_arg.clone()],
            ListParse::Lines,
            vec![
                OsString::from("-xf"),
                archive_arg.clone(),
                OsString::from("-C"),
                staging_arg,
            ],
        ),
    ];

    for (program, list_args, parse, extract_args) in &tools {
        let Ok(listed) = run(program, list_args) else {
            continue;
        };
        if !listed.status.success() {
            continue;
        }
        let names = listed_names(&listed.stdout, *parse);
        if names.is_empty() {
            // Some tools (bsdtar/libarchive) "successfully" list garbage
            // as empty; treating that as a failed listing keeps a corrupt
            // archive from producing a bogus empty extraction.
            continue;
        }
        for name in &names {
            if safe_relative(Path::new(name)).is_none() {
                return Err(invalid(format!("unsafe path in archive: {name}")));
            }
        }
        // Where the listing carries declared sizes (7z -slt), enforce the
        // entry/total caps BEFORE the external tool writes anything.
        if matches!(parse, ListParse::SevenZ) {
            let sizes = listed_sizes_7z(&listed.stdout);
            if !sizes.is_empty() && sizes.len() == names.len() {
                if sizes.len() > limits.max_entries {
                    return Err(invalid(format!(
                        "archive exceeds the maximum of {} entries",
                        limits.max_entries
                    )));
                }
                for size in &sizes {
                    check_entry_size(*size, limits)?;
                }
                let declared_total: u64 = sizes.iter().sum();
                check_compression_ratios(declared_total, fs::metadata(archive)?.len(), limits)?;
                if declared_total > limits.max_total_bytes {
                    return Err(invalid(format!(
                        "archive exceeds the maximum expanded size of {} bytes",
                        limits.max_total_bytes
                    )));
                }
            }
        }
        let extracted = run_extraction(program, extract_args)?;
        if extracted.status.success() {
            verify_external_tree(staging, fs::metadata(archive)?.len(), limits)?;
            return Ok(());
        }
        let message = String::from_utf8_lossy(&extracted.stderr).trim().to_owned();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{program} failed to extract {}: {message}",
                archive.display()
            ),
        ));
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no working RAR extractor found: install unrar, 7zip or libarchive (bsdtar)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pcmanfm-rs-rar-audit-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn audit_strips_setuid_bits() {
        let staging = temp_dir("suid");
        let file = staging.join("tool");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o4755)).unwrap();
        let dir = staging.join("sub");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o2755)).unwrap();
        verify_external_tree(&staging, 1024, &ExtractLimits::default()).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o755);
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o7777, 0o755);
        let _ = fs::remove_dir_all(staging);
    }

    #[test]
    fn audit_rejects_escaping_symlink() {
        let staging = temp_dir("symlink");
        std::os::unix::fs::symlink("/etc/passwd", staging.join("bad")).unwrap();
        assert!(verify_external_tree(&staging, 1024, &ExtractLimits::default()).is_err());
        let _ = fs::remove_dir_all(staging);
    }
}
