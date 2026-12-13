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

/// Audit for externally extracted archives (RAR): the external tool
/// writes unsupervised into the private staging tree, so before that
/// tree is published verify entry/total caps, the compression ratio,
/// and that no created symlink is absolute or escapes the staging root.
/// (For 7z listings the symlink targets are additionally validated
/// before extraction starts; see `pre_audit_7z_symlinks`.)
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
        } else {
            // Strip setuid/setgid/sticky bits the external tool may have
            // applied, matching the pure-Rust extractors (mode & 0o777).
            if metadata.mode() & 0o7000 != 0 {
                let _ =
                    fs::set_permissions(&path, fs::Permissions::from_mode(metadata.mode() & 0o777));
            }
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
#[derive(Clone, Copy)]
enum ListParse {
    Lines,
    SevenZ,
}

/// One entry parsed from `7z l -slt` output.
struct SevenZEntry {
    name: String,
    size: Option<u64>,
    symlink_target: Option<String>,
}

/// Parse `7z l -slt` output into entries (dropping the archive
/// header block). Entries are separated by blank lines and each block
/// starts with its `Path = ...` line; the remaining `Key = Value`
/// lines carry the declared size and, for symlink entries, the
/// `Symbolic Link` target. (Block-splitting rather than "Type follows
/// Path" heuristics: tar listings have no Type line near the top of
/// each block, and a file's *name* can contain "Path = " without
/// forging a block boundary, because it sits after the real Path line
/// of its own block.)
fn listed_entries_7z(output: &[u8]) -> Vec<SevenZEntry> {
    let text = String::from_utf8_lossy(output);
    let mut entries = Vec::new();
    for block in text.split("\n\n") {
        let block_lines: Vec<&str> = block.lines().collect();
        // The Path line heads entry blocks; in the preamble block it is
        // the archive-name line a few lines down. Either way it is the
        // first Path line of the block, and its fields follow it.
        let Some(path_pos) = block_lines
            .iter()
            .position(|line| line.starts_with("Path = "))
        else {
            continue;
        };
        let name = block_lines[path_pos]
            .strip_prefix("Path = ")
            .unwrap_or_default();
        let (mut size, mut symlink_target) = (None, None);
        let mut has_fields = false;
        for line in &block_lines[path_pos + 1..] {
            has_fields |= line.contains(" = ");
            if let Some(value) = line.strip_prefix("Size = ") {
                size = value.trim().parse::<u64>().ok();
            } else if let Some(value) = line.strip_prefix("Symbolic Link = ") {
                let target = value.trim_end();
                if !target.is_empty() {
                    symlink_target = Some(target.to_owned());
                }
            }
        }
        if has_fields {
            entries.push(SevenZEntry {
                name: name.to_owned(),
                size,
                symlink_target,
            });
        }
    }
    // The first accepted block is the archive header itself.
    if !entries.is_empty() {
        entries.remove(0);
    }
    entries
}

/// Reject symlink entries whose targets are absolute or escape the
/// extraction root, using only the 7z *listing* — before the
/// external tool has written anything at all.
fn pre_audit_7z_symlinks(entries: &[SevenZEntry]) -> io::Result<()> {
    for entry in entries {
        if let Some(target) = &entry.symlink_target {
            validate_symlink_target(Path::new(&entry.name), Path::new(target))?;
        }
    }
    Ok(())
}

fn listed_names(output: &[u8], parse: ListParse) -> Vec<String> {
    match parse {
        ListParse::Lines => {
            let text = String::from_utf8_lossy(output);
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        }
        // Names from the structured parser; see listed_entries_7z.
        ListParse::SevenZ => listed_entries_7z(output)
            .iter()
            .map(|entry| entry.name.clone())
            .collect(),
    }
}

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

    let archive_arg = archive.as_os_str().to_owned();
    let staging_arg = staging.as_os_str().to_owned();
    let staging_slash = OsString::from(format!("{}/", staging.display()));
    let sevenz_out = OsString::from(format!("-o{}", staging.display()));
    // 7z first: only its listing carries sizes and symlink targets,
    // which enables the pre-extraction audit. unrar/bsdtar listings
    // are names-only, so for them the staging-tree audit is the check.
    let tools: Vec<(&str, Vec<OsString>, ListParse, Vec<OsString>)> = vec![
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
        // Where the listing carries declared sizes and symlink targets
        // (7z -slt), enforce the entry/total caps and symlink safety
        // BEFORE the external tool writes anything.
        if matches!(parse, ListParse::SevenZ) {
            let entries = listed_entries_7z(&listed.stdout);
            pre_audit_7z_symlinks(&entries)?;
            let sizes: Vec<u64> = entries.iter().filter_map(|entry| entry.size).collect();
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
    fn escaping_symlink_is_rejected_from_the_listing_before_extraction() {
        // The pre-audit needs 7z's structured listing.
        let has_7z = std::process::Command::new("7z")
            .arg("--help")
            .output()
            .is_ok_and(|out| out.status.success());
        if !has_7z {
            return;
        }
        let root = temp_dir("preaudit");
        // A tar payload under a .rar name: 7z lists it fine, and the
        // symlink target is visible in the listing alone.
        let archive = root.join("evil.rar");
        {
            let file = fs::File::create(&archive).unwrap();
            let mut builder = tar::Builder::new(file);
            let mut header = tar::Header::new_gnu();
            header.set_path("badlink").unwrap();
            header.set_link_name("/etc/passwd").unwrap();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_cksum();
            builder
                .append_link(&mut header, "badlink", "/etc/passwd")
                .unwrap();
            builder.finish().unwrap();
        }
        let staging = root.join("staging");
        fs::create_dir(&staging).unwrap();
        let result = extract_rar(
            &archive,
            &staging,
            &ExtractLimits::default(),
            &mut |_, _, _| {},
        );
        assert!(result.is_err(), "escaping symlink must be rejected");
        assert!(
            !staging.join("badlink").exists(),
            "rejection happened before the tool wrote anything"
        );
        let _ = fs::remove_dir_all(root);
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
    fn sevenz_listing_parses_sizes_and_symlink_targets() {
        let listing = "7z Archive\n----------\nPath = probe.rar\nType = Rar\nPhysical Size = 99\n\nPath = badlink\nType = symlink\nFolder = -\nSize = 11\nSymbolic Link = /etc/passwd\n\nPath = goodlink\nType = symlink\nFolder = -\nSize = 8\nSymbolic Link = real.txt\n\nPath = real.txt\nType = File\nFolder = -\nSize = 2\nSymbolic Link = \n";
        let entries = listed_entries_7z(listing.as_bytes());
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "badlink");
        assert_eq!(entries[0].size, Some(11));
        assert_eq!(entries[0].symlink_target.as_deref(), Some("/etc/passwd"));
        assert_eq!(entries[1].symlink_target.as_deref(), Some("real.txt"));
        assert_eq!(entries[2].name, "real.txt");
        assert_eq!(entries[2].symlink_target, None);
    }

    #[test]
    fn sevenz_symlink_preaudit_rejects_escapes_before_extraction() {
        let escaping = vec![SevenZEntry {
            name: "dir/link".to_owned(),
            size: Some(1),
            symlink_target: Some("../../etc/passwd".to_owned()),
        }];
        assert!(pre_audit_7z_symlinks(&escaping).is_err());
        let absolute = vec![SevenZEntry {
            name: "link".to_owned(),
            size: Some(1),
            symlink_target: Some("/etc/passwd".to_owned()),
        }];
        assert!(pre_audit_7z_symlinks(&absolute).is_err());
        let inside = vec![SevenZEntry {
            name: "dir/link".to_owned(),
            size: Some(1),
            symlink_target: Some("../real.txt".to_owned()),
        }];
        assert!(pre_audit_7z_symlinks(&inside).is_ok());
    }

    #[test]
    fn audit_rejects_escaping_symlink() {
        let staging = temp_dir("symlink");
        std::os::unix::fs::symlink("/etc/passwd", staging.join("bad")).unwrap();
        assert!(verify_external_tree(&staging, 1024, &ExtractLimits::default()).is_err());
        let _ = fs::remove_dir_all(staging);
    }
}
