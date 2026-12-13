use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn temp_dir(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "pcmanfm-rs-archive-{tag}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn sample_tree(root: &Path) -> PathBuf {
    let project = root.join("project");
    fs::create_dir_all(project.join("sub/deeper")).unwrap();
    fs::write(project.join("hello.txt"), b"hello world").unwrap();
    fs::write(project.join("sub/deeper/data.bin"), vec![7u8; 100_000]).unwrap();
    fs::write(project.join("run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(project.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("hello.txt", project.join("link")).unwrap();
    project
}

fn assert_tree(extracted: &Path, unix_metadata: bool) {
    assert_eq!(
        fs::read(extracted.join("hello.txt")).unwrap(),
        b"hello world"
    );
    assert_eq!(
        fs::read(extracted.join("sub/deeper/data.bin")).unwrap(),
        vec![7u8; 100_000]
    );
    if unix_metadata {
        let mode = fs::metadata(extracted.join("run.sh")).unwrap().mode();
        assert_eq!(mode & 0o111, 0o111, "executable bit lost: {mode:o}");
        assert_eq!(
            fs::read_link(extracted.join("link")).unwrap(),
            PathBuf::from("hello.txt")
        );
    }
}

fn roundtrip(format: ArchiveFormat) {
    let root = temp_dir("rt");
    let project = sample_tree(&root);
    let archive = root.join(format!("project{}", format.extension()));
    compress(std::slice::from_ref(&project), &archive, format).unwrap();
    assert!(archive.is_file());
    assert!(!root
        .join(format!("project{}.partial", format.extension()))
        .exists());

    let out = temp_dir("rt-out");
    let extracted = extract(&archive, &out).unwrap();
    // Single top-level folder is extracted directly, not nested twice.
    assert_eq!(extracted, out.join("project"));
    assert_tree(&extracted, format != ArchiveFormat::SevenZ);
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn compress_and_extract_report_progress() {
    let root = temp_dir("progress");
    let project = sample_tree(&root);
    let expected: u64 = [
        PathBuf::from("hello.txt"),
        PathBuf::from("sub/deeper/data.bin"),
        PathBuf::from("run.sh"),
    ]
    .iter()
    .map(|rel| fs::metadata(project.join(rel)).unwrap().len())
    .sum();

    let archive = root.join("project.zip");
    let mut compress_done = 0u64;
    let mut compress_reports = 0usize;
    compress_with_progress(
        std::slice::from_ref(&project),
        &archive,
        ArchiveFormat::Zip,
        &mut |done, _total, _name| {
            compress_done = done;
            compress_reports += 1;
        },
    )
    .unwrap();
    assert!(compress_reports > 0);
    assert_eq!(compress_done, expected);

    let out = temp_dir("progress-out");
    let mut extract_done = 0u64;
    let mut extract_total: Option<u64> = None;
    let mut extract_reports = 0usize;
    extract_with_progress(&archive, &out, &mut |done, total, _name| {
        extract_done = done;
        extract_total = total;
        extract_reports += 1;
    })
    .unwrap();
    assert!(extract_reports > 0);
    assert_eq!(extract_done, expected);
    // Zip totals include the symlink entry (its 9-byte target path).
    assert_eq!(extract_total, Some(expected + 9));

    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn zip_roundtrip() {
    roundtrip(ArchiveFormat::Zip);
}

#[test]
fn tar_readonly_directory_still_extracts_children() {
    use std::io::Write as _;
    let root = temp_dir("tar-dir-mode");
    let archive_path = root.join("ro.tar");
    {
        let file = fs::File::create(&archive_path).unwrap();
        let mut builder = ::tar::Builder::new(file);
        let mut dir_header = ::tar::Header::new_gnu();
        dir_header.set_size(0);
        dir_header.set_mode(0o555);
        dir_header.set_entry_type(::tar::EntryType::Directory);
        builder
            .append_data(&mut dir_header, "proj", io::empty())
            .unwrap();
        let mut file_header = ::tar::Header::new_gnu();
        file_header.set_size(3);
        file_header.set_mode(0o644);
        file_header.set_entry_type(::tar::EntryType::Regular);
        builder
            .append_data(&mut file_header, "proj/inner.txt", b"abc".as_slice())
            .unwrap();
        builder.finish().unwrap();
    }
    let out = temp_dir("tar-dir-mode-out");
    let extracted = extract(&archive_path, &out).unwrap();
    assert_eq!(fs::read(extracted.join("inner.txt")).unwrap(), b"abc");
    let mode = fs::metadata(&extracted).unwrap().mode();
    assert_eq!(mode & 0o777, 0o555, "dir mode applied after children");
    // Restore writability so cleanup can remove it.
    fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
    let _ = io::stdout().flush();
}

#[test]
fn tar_hardlink_counts_inode_once() {
    let root = temp_dir("tar-hardlink");
    let archive_path = root.join("links.tar");
    {
        let file = fs::File::create(&archive_path).unwrap();
        let mut builder = ::tar::Builder::new(file);
        let mut header = ::tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_entry_type(::tar::EntryType::Regular);
        builder
            .append_data(&mut header, "a.txt", b"hello".as_slice())
            .unwrap();
        let mut link = ::tar::Header::new_gnu();
        link.set_size(0);
        link.set_entry_type(::tar::EntryType::Link);
        link.set_link_name("a.txt").unwrap();
        builder
            .append_data(&mut link, "b.txt", io::empty())
            .unwrap();
        builder.finish().unwrap();
    }
    let out = temp_dir("tar-hardlink-out");
    // Budget of exactly the file size: double-counting the hard link
    // would exceed it and fail extraction.
    let limits = ExtractLimits {
        max_total_bytes: 5,
        ..ExtractLimits::default()
    };
    let extracted = extract_with_limits(&archive_path, &out, &limits, &mut |_, _, _| {}).unwrap();
    assert_eq!(fs::read(extracted.join("b.txt")).unwrap(), b"hello");
    let a = fs::metadata(extracted.join("a.txt")).unwrap();
    let b = fs::metadata(extracted.join("b.txt")).unwrap();
    assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn tar_with_pax_global_header_extracts() {
    // GitHub/git-archive tarballs start with a 'g' pax global header
    // entry; the tar crate surfaces it from entries(), and it must
    // be skipped rather than rejected as an unsupported type.
    let root = temp_dir("tar-pax-global");
    let archive_path = root.join("gh.tar");
    {
        let file = fs::File::create(&archive_path).unwrap();
        let mut builder = ::tar::Builder::new(file);
        let mut global = ::tar::Header::new_gnu();
        let payload = b"52 comment=0123abc\n";
        global.set_size(payload.len() as u64);
        global.set_mode(0o644);
        global.set_entry_type(::tar::EntryType::XGlobalHeader);
        builder
            .append_data(&mut global, "pax_global_header", payload.as_slice())
            .unwrap();
        let mut header = ::tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_entry_type(::tar::EntryType::Regular);
        builder
            .append_data(&mut header, "repo-abc/file.txt", b"hello".as_slice())
            .unwrap();
        builder.finish().unwrap();
    }
    let out = temp_dir("tar-pax-global-out");
    let extracted = extract(&archive_path, &out).unwrap();
    assert_eq!(fs::read(extracted.join("file.txt")).unwrap(), b"hello");
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn staging_dir_is_private() {
    let root = temp_dir("staging-mode");
    let staging = super::create_staging_dir(&root, "x").unwrap();
    let mode = fs::metadata(&staging).unwrap().mode();
    assert_eq!(mode & 0o777, 0o700);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tar_duplicate_entries_last_wins() {
    let root = temp_dir("tar-dup");
    let archive_path = root.join("dup.tar");
    {
        let file = fs::File::create(&archive_path).unwrap();
        let mut builder = ::tar::Builder::new(file);
        for payload in [b"first".as_slice(), b"second!".as_slice()] {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(::tar::EntryType::Regular);
            builder
                .append_data(&mut header, "dir/a.txt", payload)
                .unwrap();
        }
        builder.finish().unwrap();
    }
    let out = temp_dir("tar-dup-out");
    let extracted = extract(&archive_path, &out).unwrap();
    assert_eq!(fs::read(extracted.join("a.txt")).unwrap(), b"second!");
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn cancelled_extraction_aborts_and_leaves_no_output() {
    let root = temp_dir("cancel-extract");
    let project = sample_tree(&root);
    let archive = root.join("project.zip");
    compress(std::slice::from_ref(&project), &archive, ArchiveFormat::Zip).unwrap();
    let out = temp_dir("cancel-extract-out");
    let token = crate::scheduler::CancellationToken::new();
    token.cancel();
    let err = extract_with_limits_and_cancel(
        &archive,
        &out,
        &ExtractLimits::default(),
        &token,
        &mut |_, _, _| {},
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "staging cleaned up");
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn tar_roundtrip() {
    roundtrip(ArchiveFormat::Tar);
}

#[test]
fn tar_gz_roundtrip() {
    roundtrip(ArchiveFormat::TarGz);
}

#[test]
fn extraction_budgets_enforce_caps() {
    let mut budget = ExtractBudget::default();
    assert!(budget.add_bytes(MAX_EXTRACT_TOTAL_BYTES).is_ok());
    assert!(budget.add_bytes(1).is_err());

    let mut budget = ExtractBudget::default();
    for _ in 0..MAX_EXTRACT_ENTRIES {
        budget.count_entry().unwrap();
    }
    assert!(budget.count_entry().is_err());

    let limits = ExtractLimits::default();
    assert!(check_entry_size(MAX_EXTRACT_ENTRY_BYTES, &limits).is_ok());
    assert!(check_entry_size(MAX_EXTRACT_ENTRY_BYTES + 1, &limits).is_err());

    assert!(check_compression_ratios(100, 10, &limits).is_ok());
    assert!(check_compression_ratios(10_000, 1, &limits).is_ok()); // under the 1 MiB floor
    assert!(check_compression_ratios(0, 0, &limits).is_ok());
    assert!(check_compression_ratios(1, 0, &limits).is_ok()); // under the floor
    let bomb_expanded = MAX_EXTRACT_TOTAL_BYTES / 2;
    assert!(check_compression_ratios(bomb_expanded, 1024, &limits).is_err());

    // The ratio guard fires inside add_bytes, i.e. during extraction.
    let mut guarded = ExtractBudget::with_compressed(1024, limits);
    assert!(guarded.add_bytes(limits.ratio_limit(1024)).is_ok());
    assert!(guarded.add_bytes(1).is_err());
}

#[test]
fn extract_limits_env_overrides_and_fallbacks() {
    let get = |name: &str| -> Option<String> {
        match name {
            "PCMANFM_RS_EXTRACT_MAX_TOTAL_BYTES" => Some("12345".into()),
            "PCMANFM_RS_EXTRACT_MAX_RATIO" => Some("7".into()),
            "PCMANFM_RS_EXTRACT_MAX_ENTRIES" => Some("not-a-number".into()),
            "PCMANFM_RS_EXTRACT_MAX_ENTRY_BYTES" => Some("0".into()),
            _ => None,
        }
    };
    let limits = ExtractLimits::from_env_with(get);
    assert_eq!(limits.max_total_bytes, 12345);
    assert_eq!(limits.max_ratio, 7);
    // Invalid and zero values keep the defaults.
    assert_eq!(limits.max_entries, MAX_EXTRACT_ENTRIES);
    assert_eq!(limits.max_entry_bytes, MAX_EXTRACT_ENTRY_BYTES);
}

#[test]
fn custom_limits_reject_oversized_extraction() {
    let root = temp_dir("limits");
    fs::write(root.join("a.txt"), b"hello world hello").unwrap();
    let archive = root.join("a.zip");
    compress(&[root.join("a.txt")], &archive, ArchiveFormat::Zip).unwrap();
    let out = temp_dir("limits-out");
    let strict = ExtractLimits {
        max_total_bytes: 4,
        ..ExtractLimits::default()
    };
    assert!(extract_with_limits(&archive, &out, &strict, &mut |_, _, _| {}).is_err());
    assert!(extract(&archive, &out).is_ok());
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn symlink_target_validation_rejects_escapes() {
    let link = Path::new("sub/dir/link");
    assert!(validate_symlink_target(link, Path::new("file.txt")).is_ok());
    assert!(validate_symlink_target(link, Path::new("../other.txt")).is_ok());
    assert!(validate_symlink_target(link, Path::new("../../other.txt")).is_ok());
    assert!(validate_symlink_target(link, Path::new("/etc/passwd")).is_err());
    assert!(validate_symlink_target(link, Path::new("../../../escape")).is_err());
    assert!(validate_symlink_target(Path::new("link"), Path::new("../escape")).is_err());
    assert!(validate_symlink_target(link, Path::new("")).is_err());
    // Oversized zip symlink targets are rejected, not silently truncated.
    let oversized = vec![b'a'; 4097];
    let mut slice: &[u8] = &oversized;
    assert!(read_zip_symlink_target(&mut slice).is_err());
    let mut exact: &[u8] = &vec![b'a'; 4096];
    assert!(read_zip_symlink_target(&mut exact).is_ok());
}

#[cfg(unix)]
#[test]
fn zip_symlink_escaping_root_is_rejected() {
    let root = temp_dir("zip-symlink-escape");
    let archive = root.join("evil.zip");
    {
        let file = fs::File::create(&archive).unwrap();
        let mut writer = ::zip::ZipWriter::new(file);
        let options = ::zip::write::SimpleFileOptions::default().unix_permissions(0o777);
        writer
            .add_symlink("link", "../../escape-target", options)
            .unwrap();
        writer.finish().unwrap();
    }
    let out = temp_dir("zip-symlink-escape-out");
    assert!(extract(&archive, &out).is_err());
    assert!(!out.join("link").exists());
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn detects_rar_by_name_and_magic() {
    assert_eq!(
        ArchiveFormat::from_name(Path::new("backup.RAR")),
        Some(ArchiveFormat::Rar)
    );
    assert!(looks_like_archive(Path::new("backup.rar")));
    assert_eq!(ArchiveFormat::Rar.extension(), ".rar");

    let dir = temp_dir("rar-detect");
    let magic = dir.join("no-extension");
    fs::write(&magic, b"Rar!\x1a\x07\x01\x00rest").unwrap();
    assert_eq!(
        ArchiveFormat::detect(&magic).unwrap(),
        Some(ArchiveFormat::Rar)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn seven_z_roundtrip() {
    roundtrip(ArchiveFormat::SevenZ);
}

#[test]
fn multiple_sources_extract_into_named_folder() {
    let root = temp_dir("multi");
    fs::write(root.join("a.txt"), b"a").unwrap();
    fs::write(root.join("b.txt"), b"b").unwrap();
    let archive = root.join("bundle.zip");
    compress(
        &[root.join("a.txt"), root.join("b.txt")],
        &archive,
        ArchiveFormat::Zip,
    )
    .unwrap();
    let out = temp_dir("multi-out");
    let extracted = extract(&archive, &out).unwrap();
    assert_eq!(extracted, out.join("bundle"));
    assert_eq!(fs::read(extracted.join("a.txt")).unwrap(), b"a");
    assert_eq!(fs::read(extracted.join("b.txt")).unwrap(), b"b");
    // Extracting again never overwrites.
    let second = extract(&archive, &out).unwrap();
    assert_eq!(second, out.join("bundle (1)"));
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn refuses_to_overwrite_and_names_are_unique() {
    let root = temp_dir("names");
    fs::write(root.join("note.txt"), b"x").unwrap();
    let first = default_archive_path(&root, &[root.join("note.txt")], ArchiveFormat::Zip).unwrap();
    assert_eq!(first, root.join("note.zip"));
    compress(&[root.join("note.txt")], &first, ArchiveFormat::Zip).unwrap();
    assert!(compress(&[root.join("note.txt")], &first, ArchiveFormat::Zip).is_err());
    let second = default_archive_path(&root, &[root.join("note.txt")], ArchiveFormat::Zip).unwrap();
    assert_eq!(second, root.join("note (1).zip"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn archive_does_not_include_itself() {
    let root = temp_dir("self");
    fs::write(root.join("a.txt"), b"a").unwrap();
    let archive = root.join("self.tar");
    // Compressing the folder that will contain the archive.
    let sources = [root.join("a.txt")];
    compress(&sources, &archive, ArchiveFormat::Tar).unwrap();
    let out = temp_dir("self-out");
    let extracted = extract(&archive, &out).unwrap();
    assert_eq!(extracted, out.join("a.txt"));
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn rejects_zip_path_traversal() {
    let root = temp_dir("zipslip");
    let archive = root.join("evil.zip");
    {
        let mut writer = ::zip::ZipWriter::new(File::create(&archive).unwrap());
        writer
            .start_file("../escaped.txt", ::zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"pwned").unwrap();
        writer.finish().unwrap();
    }
    let out = temp_dir("zipslip-out");
    assert!(extract(&archive, &out).is_err());
    assert!(!out.parent().unwrap().join("escaped.txt").exists());
    assert!(!out.join("escaped.txt").exists());
    // Failed extraction leaves nothing behind.
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn rejects_tar_path_traversal() {
    let root = temp_dir("tarslip");
    let archive = root.join("evil.tar");
    {
        let mut bytes = Vec::new();
        let mut header = ::tar::Header::new_gnu();
        let name = b"../escaped.txt";
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        bytes.extend_from_slice(header.as_bytes());
        let mut body = b"pwned".to_vec();
        body.resize(512, 0);
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(&[0u8; 1024]);
        fs::write(&archive, bytes).unwrap();
    }
    let out = temp_dir("tarslip-out");
    assert!(extract(&archive, &out).is_err());
    assert!(!out.parent().unwrap().join("escaped.txt").exists());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
}

#[test]
fn refuses_writing_through_planted_symlink() {
    let root = temp_dir("symlink");
    let victim = temp_dir("symlink-victim");
    let archive = root.join("link.zip");
    {
        let mut writer = ::zip::ZipWriter::new(File::create(&archive).unwrap());
        writer
            .add_symlink(
                "pivot",
                victim.to_string_lossy(),
                ::zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer
            .start_file(
                "pivot/owned.txt",
                ::zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.write_all(b"pwned").unwrap();
        writer.finish().unwrap();
    }
    let out = temp_dir("symlink-out");
    assert!(extract(&archive, &out).is_err());
    assert!(!victim.join("owned.txt").exists());
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
    let _ = fs::remove_dir_all(victim);
}

#[test]
fn detects_by_magic_when_extension_missing() {
    let root = temp_dir("magic");
    fs::write(root.join("a.txt"), b"a").unwrap();
    let archive = root.join("download");
    compress(
        &[root.join("a.txt")],
        &root.join("x.zip"),
        ArchiveFormat::Zip,
    )
    .unwrap();
    fs::rename(root.join("x.zip"), &archive).unwrap();
    assert_eq!(
        ArchiveFormat::detect(&archive).unwrap(),
        Some(ArchiveFormat::Zip)
    );
    assert!(!looks_like_archive(&archive));
    assert!(looks_like_archive(Path::new("a.TAR.GZ")));
    assert!(looks_like_archive(Path::new("a.tgz")));
    assert!(looks_like_archive(Path::new("a.7z")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn zip_timestamp_conversion() {
    // 2021-03-04 05:06:08 UTC
    let stamp = zip_datetime(1_614_834_368).unwrap();
    assert_eq!((stamp.year(), stamp.month(), stamp.day()), (2021, 3, 4));
    assert!(zip_datetime(0).is_none());
}
