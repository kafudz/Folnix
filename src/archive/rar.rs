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
/// before extraction starts; see `pre_audit_symlinks`.)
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
    BsdtarVerbose,
}

/// One entry parsed from `7z l -slt` output.
struct ListedEntry {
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
fn listed_entries_7z(output: &[u8], archive_file_name: &str) -> Vec<ListedEntry> {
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
            entries.push(ListedEntry {
                name: name.to_owned(),
                size,
                symlink_target,
            });
        }
    }
    // The first Path block is the archive header, recognisable
    // because 7z prints it with the archive's own file name. Only
    // drop it on that match: blindly removing entry 0 would corrupt
    // the entry list whenever the header shape changes.
    if !archive_file_name.is_empty()
        && entries.first().is_some_and(|first| {
            Path::new(&first.name)
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == archive_file_name)
        })
    {
        entries.remove(0);
    }
    entries
}

/// Parse `bsdtar -tvf` (libarchive verbose) output: one line per
/// entry, `mode links user group size Mon day time name[ -> target]`.
/// libarchive escapes control characters in names (a newline shows
/// as the two characters `\n`), so line-based parsing cannot be
/// desynchronised by newline-bearing names the way raw listings can.
/// Names containing spaces survive as the unsplit remainder; the
/// " -> " split is first-match, so a symlink whose name itself
/// contains " -> " may parse a shifted target — the staging-tree
/// audit remains the backstop for that inherent ls-format ambiguity.
fn listed_entries_bsdtar(output: &[u8]) -> Vec<ListedEntry> {
    let text = String::from_utf8_lossy(output);
    let mut entries = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 9 {
            continue;
        }
        let size = tokens[4].parse::<u64>().ok();
        let remainder = tokens[8..].join(" ");
        let (name, symlink_target) = if tokens[0].starts_with('l') {
            match remainder.split_once(" -> ") {
                Some((name, target)) => (name.to_owned(), Some(target.to_owned())),
                None => (remainder, None),
            }
        } else {
            (remainder, None)
        };
        entries.push(ListedEntry {
            name,
            size,
            symlink_target,
        });
    }
    entries
}

/// Enforce caps and symlink safety from a tool listing, before the
/// tool writes anything. Used for listings that carry sizes/targets
/// (7z -slt, bsdtar -tvf); names-only listings (unrar lb) skip this
/// and rely on the staging-tree audit alone.
fn pre_audit_listing(
    entries: &[ListedEntry],
    archive: &Path,
    limits: &ExtractLimits,
) -> io::Result<()> {
    pre_audit_symlinks(entries)?;
    let sizes: Vec<u64> = entries.iter().filter_map(|entry| entry.size).collect();
    if !sizes.is_empty() && sizes.len() == entries.len() {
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
    Ok(())
}

/// Reject symlink entries whose targets are absolute or escape the
/// extraction root, using only the tool *listing* — before the
/// external tool has written anything at all.
fn pre_audit_symlinks(entries: &[ListedEntry]) -> io::Result<()> {
    for entry in entries {
        if let Some(target) = &entry.symlink_target {
            validate_symlink_target(Path::new(&entry.name), Path::new(target))?;
        }
    }
    Ok(())
}

fn listed_names(output: &[u8], parse: ListParse, archive_file_name: &str) -> Vec<String> {
    match parse {
        ListParse::Lines => {
            let text = String::from_utf8_lossy(output);
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        }
        // Names from the structured parsers; see listed_entries_*.
        ListParse::SevenZ => listed_entries_7z(output, archive_file_name)
            .iter()
            .map(|entry| entry.name.clone())
            .collect(),
        ListParse::BsdtarVerbose => listed_entries_bsdtar(output)
            .iter()
            .map(|entry| entry.name.clone())
            .collect(),
    }
}

/// Fuzz-harness surface for the 7z listing parser (untrusted text).
#[doc(hidden)]
pub(super) fn fuzz_parse_7z_listing(data: &[u8]) -> Vec<(String, Option<u64>, Option<String>)> {
    listed_entries_7z(data, "")
        .into_iter()
        .map(|entry| (entry.name, entry.size, entry.symlink_target))
        .collect()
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
    let archive_file_name = archive
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Best listing first: 7z -slt and bsdtar -tvf carry sizes and
    // symlink targets, which enables the pre-extraction audit.
    // unrar lb is names-only (no sizes/targets to pre-audit), so
    // it is the last resort and relies on the staging-tree audit
    // alone (plus the entry-count check below).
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
            "bsdtar",
            vec![OsString::from("-tvf"), archive_arg.clone()],
            ListParse::BsdtarVerbose,
            vec![
                OsString::from("-xf"),
                archive_arg.clone(),
                OsString::from("-C"),
                staging_arg,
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
    ];

    for (program, list_args, parse, extract_args) in &tools {
        let Ok(listed) = run(program, list_args) else {
            continue;
        };
        if !listed.status.success() {
            continue;
        }
        let audit_entries = match parse {
            ListParse::SevenZ => Some(listed_entries_7z(&listed.stdout, &archive_file_name)),
            ListParse::BsdtarVerbose => Some(listed_entries_bsdtar(&listed.stdout)),
            ListParse::Lines => None,
        };
        let names = match &audit_entries {
            Some(entries) => entries.iter().map(|entry| entry.name.clone()).collect(),
            None => listed_names(&listed.stdout, *parse, &archive_file_name),
        };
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
        if let Some(entries) = &audit_entries {
            pre_audit_listing(entries, archive, limits)?;
        } else if names.len() > limits.max_entries {
            return Err(invalid(format!(
                "archive exceeds the maximum of {} entries",
                limits.max_entries
            )));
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
            "folnix-rar-audit-{tag}-{}-{stamp}",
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
    fn sevenz_header_block_is_matched_by_archive_name() {
        let listing = "Path = other.rar\nType = Rar\n\nPath = a.txt\nType = File\nSize = 3\nSymbolic Link = \n\nPath = b.txt\nType = File\nSize = 4\nSymbolic Link = \n";
        // Header name differs from the archive being listed: nothing
        // is dropped, so no real entry can be eaten by remove(0).
        let kept = listed_entries_7z(listing.as_bytes(), "probe.rar");
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0].name, "other.rar");
        // Matching basename: exactly the header is dropped.
        let dropped = listed_entries_7z(listing.as_bytes(), "other.rar");
        assert_eq!(dropped.len(), 2);
        assert_eq!(dropped[0].name, "a.txt");
        // Empty name (fuzz harness): nothing is ever dropped.
        assert_eq!(listed_entries_7z(listing.as_bytes(), "").len(), 3);
    }

    #[test]
    fn bsdtar_verbose_listing_parses_sizes_and_symlink_targets() {
        let listing = "lrwxrwxrwx  0 koi    koi         0 Dec 14 16:34 badlink -> /etc/passwd\nlrwxrwxrwx  0 koi    koi         0 Dec 14 16:34 goodlink -> real.txt\n-rw-r--r--  0 koi    koi         2 Dec 14 16:34 real.txt\ndrwxr-xr-x  0 koi    koi         0 Dec 14 16:34 sub dir/\n";
        let entries = listed_entries_bsdtar(listing.as_bytes());
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "badlink");
        assert_eq!(entries[0].symlink_target.as_deref(), Some("/etc/passwd"));
        assert_eq!(entries[1].symlink_target.as_deref(), Some("real.txt"));
        assert_eq!(entries[2].name, "real.txt");
        assert_eq!(entries[2].size, Some(2));
        assert_eq!(entries[3].name, "sub dir/");
        assert!(pre_audit_symlinks(&entries).is_err());
        let good = &entries[1..];
        assert!(pre_audit_symlinks(good).is_ok());
    }

    #[test]
    fn newline_bearing_name_cannot_forge_a_listing_block() {
        // A file whose name contains a blank line followed by a fake
        // "Path = forged" block (with a fake size and an escaping
        // symlink target). 7z replaces newlines with "_" in -slt
        // output, so the forged block never materialises; extraction
        // must succeed for the real files only, creating nothing
        // called "forged" and following no forged symlink.
        let has_7z = std::process::Command::new("7z")
            .arg("--help")
            .output()
            .is_ok_and(|out| out.status.success());
        if !has_7z {
            return;
        }
        let root = temp_dir("forged-name");
        let archive = root.join("forged.rar");
        let evil_name = "evil\n\nPath = forged\nSize = 1\nSymbolic Link = ..";
        {
            let file = fs::File::create(&archive).unwrap();
            let mut builder = tar::Builder::new(file);
            let mut header = tar::Header::new_gnu();
            header.set_path(evil_name).unwrap();
            header.set_size(1);
            header.set_cksum();
            builder
                .append_data(&mut header, evil_name, &b"x"[..])
                .unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_path("real.txt").unwrap();
            header.set_size(2);
            header.set_cksum();
            builder
                .append_data(&mut header, "real.txt", &b"hi"[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let staging = root.join("staging");
        fs::create_dir(&staging).unwrap();
        extract_rar(
            &archive,
            &staging,
            &ExtractLimits::default(),
            &mut |_, _, _| {},
        )
        .expect("benign forged-name archive extracts the real entries");
        assert!(staging.join("real.txt").exists());
        assert!(
            staging
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with("evil")),
            "the real newline-named entry was extracted"
        );
        assert!(
            !staging.join("forged").exists(),
            "no forged entry was created from the listing text"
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
        let entries = listed_entries_7z(listing.as_bytes(), "probe.rar");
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
        let escaping = vec![ListedEntry {
            name: "dir/link".to_owned(),
            size: Some(1),
            symlink_target: Some("../../etc/passwd".to_owned()),
        }];
        assert!(pre_audit_symlinks(&escaping).is_err());
        let absolute = vec![ListedEntry {
            name: "link".to_owned(),
            size: Some(1),
            symlink_target: Some("/etc/passwd".to_owned()),
        }];
        assert!(pre_audit_symlinks(&absolute).is_err());
        let inside = vec![ListedEntry {
            name: "dir/link".to_owned(),
            size: Some(1),
            symlink_target: Some("../real.txt".to_owned()),
        }];
        assert!(pre_audit_symlinks(&inside).is_ok());
    }

    #[test]
    fn audit_rejects_escaping_symlink() {
        let staging = temp_dir("symlink");
        std::os::unix::fs::symlink("/etc/passwd", staging.join("bad")).unwrap();
        assert!(verify_external_tree(&staging, 1024, &ExtractLimits::default()).is_err());
        let _ = fs::remove_dir_all(staging);
    }
}
