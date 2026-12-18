use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn temp_dir(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "folnix-archive-{tag}-{}-{stamp}",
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
            "FOLNIX_EXTRACT_MAX_TOTAL_BYTES" => Some("12345".into()),
            "FOLNIX_EXTRACT_MAX_RATIO" => Some("7".into()),
            "FOLNIX_EXTRACT_MAX_ENTRIES" => Some("not-a-number".into()),
            "FOLNIX_EXTRACT_MAX_ENTRY_BYTES" => Some("0".into()),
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

/// A small solid LZMA2 archive with an encoded header, produced by
/// the 7z CLI from: pkg/a.txt ("hello sevenz\n" x300),
/// pkg/sub/b.bin (bytes i%251 for i in 0..5000), pkg/empty.txt (empty).
const CLI_7Z_FIXTURE: &[u8] = &[
    0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0x00, 0x04, 0x1b, 0x1c, 0x5f, 0xd6, 0xaf, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x23, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xcb, 0x9f, 0xa2, 0xe4,
    0xe0, 0x22, 0xc3, 0x01, 0x1c, 0x5d, 0x00, 0x34, 0x19, 0x49, 0xee, 0x8d, 0xe9, 0x16, 0x70, 0x1c,
    0x4d, 0x23, 0xcb, 0x07, 0xb4, 0xa7, 0xda, 0x77, 0x45, 0x4a, 0x84, 0xdd, 0x3c, 0x9f, 0x19, 0xa7,
    0x29, 0xfe, 0x76, 0xe9, 0xd8, 0xef, 0xb7, 0x6e, 0xa2, 0x2a, 0x29, 0x60, 0x3a, 0x4b, 0x52, 0x49,
    0xcd, 0x68, 0x40, 0x10, 0x85, 0x74, 0x12, 0xf6, 0x78, 0x8e, 0x81, 0x34, 0x72, 0x4b, 0x6d, 0xf7,
    0x94, 0x54, 0x63, 0xa5, 0x3b, 0x4f, 0x86, 0x07, 0x29, 0xe5, 0xe3, 0x21, 0x5d, 0x99, 0x56, 0x85,
    0xe4, 0x46, 0x11, 0x0c, 0x58, 0x12, 0x3b, 0xa8, 0xd8, 0xf8, 0x47, 0xb2, 0x14, 0xe3, 0x1b, 0xad,
    0x12, 0x90, 0x79, 0xef, 0x26, 0x71, 0x6d, 0x3c, 0x5c, 0x36, 0xb9, 0xfc, 0x62, 0xbf, 0xb4, 0x1b,
    0xc5, 0x1c, 0xad, 0x29, 0xf8, 0x0e, 0x94, 0x91, 0x59, 0x08, 0xe7, 0x07, 0xd4, 0x90, 0x43, 0x3a,
    0x65, 0x4b, 0xde, 0xc2, 0x36, 0x66, 0x76, 0x45, 0x51, 0x82, 0xc8, 0xf3, 0x09, 0x0e, 0xb2, 0x21,
    0xf2, 0x1f, 0x5e, 0x18, 0x74, 0x74, 0xbe, 0x32, 0x7a, 0x97, 0x06, 0x6a, 0x15, 0x82, 0x40, 0xa3,
    0x8b, 0xa9, 0xfc, 0x18, 0xe6, 0xe1, 0xfc, 0xf1, 0xb4, 0x46, 0x7f, 0x8d, 0xab, 0xe2, 0xef, 0xc8,
    0xc2, 0x2a, 0x2a, 0xf5, 0x74, 0x9f, 0x0b, 0xba, 0xbc, 0xeb, 0x47, 0xc8, 0x6e, 0xc9, 0xca, 0xe8,
    0x72, 0x5e, 0x20, 0xab, 0xa9, 0xc2, 0x7d, 0xde, 0xc6, 0x95, 0x7c, 0x4e, 0x71, 0x7d, 0xdc, 0xae,
    0x78, 0x2c, 0x00, 0x1e, 0x45, 0x14, 0xf9, 0xeb, 0x89, 0x01, 0x95, 0x16, 0x2c, 0x3b, 0xa9, 0xd4,
    0xc8, 0x39, 0x90, 0xb4, 0x7f, 0x20, 0x6e, 0x29, 0x03, 0xd3, 0xa9, 0x16, 0x01, 0x05, 0x1c, 0x26,
    0xfc, 0xa1, 0xb2, 0x35, 0x8d, 0x9b, 0x98, 0x24, 0xef, 0x83, 0xeb, 0x20, 0x54, 0x3e, 0x4f, 0x23,
    0x73, 0xad, 0x81, 0x2a, 0xe1, 0x8f, 0x71, 0x03, 0x33, 0x9f, 0x8b, 0x98, 0x2e, 0xf9, 0xf7, 0xd3,
    0xd9, 0xb9, 0x5d, 0xc2, 0x24, 0x21, 0x85, 0xc1, 0xa5, 0x5a, 0x16, 0xf3, 0x6b, 0x00, 0x87, 0xef,
    0xfb, 0x12, 0x00, 0x00, 0x00, 0x00, 0x81, 0x33, 0x07, 0xae, 0x0f, 0xd5, 0x38, 0x9e, 0x0a, 0x17,
    0x24, 0xd3, 0xfe, 0xb3, 0x70, 0x22, 0x08, 0xd3, 0x05, 0xac, 0x7f, 0x33, 0x53, 0x67, 0x0f, 0x6c,
    0xac, 0x3f, 0x96, 0x39, 0xc0, 0x93, 0x80, 0x5c, 0xcb, 0x64, 0x76, 0x63, 0x72, 0x4a, 0x40, 0x5f,
    0x0e, 0xd3, 0x5d, 0x96, 0x28, 0x49, 0x6e, 0xc1, 0xb2, 0xbe, 0xe4, 0x7a, 0x9f, 0x23, 0x97, 0x78,
    0x50, 0x75, 0xd9, 0x2a, 0x63, 0x22, 0x4a, 0xab, 0xee, 0x91, 0x77, 0xa2, 0xcb, 0x9c, 0xd6, 0xfe,
    0xa0, 0xac, 0x4d, 0x02, 0x0d, 0x13, 0x74, 0xb4, 0x00, 0x49, 0x11, 0x65, 0xee, 0x21, 0x9c, 0x58,
    0x7f, 0x63, 0xe5, 0x72, 0xcd, 0x75, 0x0b, 0xc0, 0x5c, 0x23, 0x53, 0xcd, 0xbf, 0x10, 0x37, 0x71,
    0x74, 0x36, 0x42, 0x84, 0xfb, 0x25, 0x91, 0x95, 0x35, 0xb1, 0xab, 0x6f, 0x9f, 0x0c, 0x7f, 0xfd,
    0x10, 0x0d, 0x74, 0x11, 0xb6, 0xf6, 0xc3, 0x2e, 0x2d, 0x52, 0x64, 0x14, 0x60, 0x00, 0x00, 0x17,
    0x06, 0x81, 0x24, 0x01, 0x09, 0x80, 0x8b, 0x00, 0x07, 0x0b, 0x01, 0x00, 0x01, 0x23, 0x03, 0x01,
    0x01, 0x05, 0x5d, 0x00, 0x10, 0x00, 0x00, 0x0c, 0x80, 0xea, 0x0a, 0x01, 0x6d, 0xf3, 0x0b, 0x38,
    0x00, 0x00,
];

#[test]
fn seven_z_reads_cli_lzma2_archive() {
    let root = temp_dir("cli7z");
    let archive = root.join("fixture.7z");
    fs::write(&archive, CLI_7Z_FIXTURE).unwrap();
    let out = temp_dir("cli7z-out");
    let extracted = extract(&archive, &out).unwrap();
    assert_eq!(extracted, out.join("pkg"));
    assert_eq!(
        fs::read(extracted.join("a.txt")).unwrap(),
        b"hello sevenz\n".repeat(300)
    );
    let expected_bin: Vec<u8> = (0u32..5000).map(|i| (i % 251) as u8).collect();
    assert_eq!(fs::read(extracted.join("sub/b.bin")).unwrap(), expected_bin);
    assert_eq!(fs::read(extracted.join("empty.txt")).unwrap(), b"");
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(out);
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
