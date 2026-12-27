//! Archive creation and extraction: `.zip`, `.tar`, `.tar.gz` / `.tgz` and
//! `.7z` (pure Rust), plus `.rar` *extraction* via an external tool
//! (`unrar`, `7z`, or `bsdtar`) when one is installed — RAR creation is not
//! supported by free tools, so nothing writes `.rar` files.
//!
//! Everything is pure Rust (no external `zip`/`unzip`/`tar`/`7z` binaries).
//!
//! Safety properties:
//! * Archives are written to `<name>.partial` and renamed on success, so a
//!   failed or interrupted run never leaves a truncated archive behind.
//! * Existing files are never overwritten; names are de-duplicated.
//! * Extraction goes to a private staging directory first.  Entries with
//!   absolute paths or `..` components are rejected, and nothing is ever
//!   written through a symlink created by the archive itself (zip-slip /
//!   symlink-traversal protection).  setuid/setgid/sticky bits are dropped.
//! * If an archive contains exactly one top-level entry it is extracted
//!   directly; otherwise everything lands in a new folder named after the
//!   archive, so a "tarbomb" cannot litter the current directory.

use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
mod limits;
mod lzma;
mod paths;
mod rar;
mod sevenz;
mod sevenz_codecs;
mod sevenz_filters;
mod sevenz_format;
mod tar;
mod zip;

#[cfg(test)]
use limits::{check_compression_ratios, check_entry_size, ExtractBudget};
pub use limits::{
    ExtractLimits, MAX_EXTERNAL_OUTPUT_BYTES, MAX_EXTRACT_ENTRIES, MAX_EXTRACT_ENTRY_BYTES,
    MAX_EXTRACT_RATIO, MAX_EXTRACT_TOTAL_BYTES, MIN_RATIO_ALLOWANCE_BYTES,
};
#[cfg(test)]
use paths::{read_zip_symlink_target, validate_symlink_target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    SevenZ,
    Rar,
}

impl ArchiveFormat {
    /// File name suffix including the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::Tar => ".tar",
            Self::TarGz => ".tar.gz",
            Self::SevenZ => ".7z",
            Self::Rar => ".rar",
        }
    }

    /// Detect the format from a file name only (no I/O).
    pub fn from_name(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if name.ends_with(".7z") {
            Some(Self::SevenZ)
        } else if name.ends_with(".rar") {
            Some(Self::Rar)
        } else if name.ends_with(".tar") {
            Some(Self::Tar)
        } else {
            None
        }
    }

    /// Detect by file name, falling back to magic bytes.
    pub fn detect(path: &Path) -> io::Result<Option<Self>> {
        if let Some(format) = Self::from_name(path) {
            return Ok(Some(format));
        }
        let mut head = [0u8; 512];
        let mut file = File::open(path)?;
        let mut filled = 0;
        while filled < head.len() {
            let read = file.read(&mut head[filled..])?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        let head = &head[..filled];
        Ok(
            if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
                Some(Self::Zip)
            } else if head.starts_with(&[0x1f, 0x8b]) {
                Some(Self::TarGz)
            } else if head.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
                Some(Self::SevenZ)
            } else if head.starts_with(b"Rar!\x1a\x07") {
                Some(Self::Rar)
            } else if head.len() >= 262 && &head[257..262] == b"ustar" {
                Some(Self::Tar)
            } else {
                None
            },
        )
    }
}

/// Fuzz-harness surface: parse external `7z l -slt` output. The
/// parser is a pure function over untrusted tool output.
#[doc(hidden)]
pub fn fuzz_parse_7z_listing(data: &[u8]) -> Vec<(String, Option<u64>, Option<String>)> {
    rar::fuzz_parse_7z_listing(data)
}

/// Fuzz-harness surface: symlink-target validation.
#[doc(hidden)]
pub fn fuzz_validate_symlink_target(link: &Path, target: &Path) -> bool {
    paths::validate_symlink_target(link, target).is_ok()
}

/// Cheap, name-based check used when building menus.
pub fn looks_like_archive(path: &Path) -> bool {
    ArchiveFormat::from_name(path).is_some()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `base`, then `base (1)`, `base (2)`… until a free name is found.
fn free_name(dir: &Path, stem: &str, suffix: &str) -> io::Result<PathBuf> {
    let first = dir.join(format!("{stem}{suffix}"));
    if !exists(&first) {
        return Ok(first);
    }
    for index in 1..=10_000u32 {
        let candidate = dir.join(format!("{stem} ({index}){suffix}"));
        if !exists(&candidate) {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate a unique name",
    ))
}

/// Pick a non-existing archive path inside `dir` for the given sources.
pub fn default_archive_path(
    dir: &Path,
    sources: &[PathBuf],
    format: ArchiveFormat,
) -> io::Result<PathBuf> {
    let stem = match sources {
        [single] => {
            let is_dir = fs::symlink_metadata(single)
                .map(|meta| meta.is_dir())
                .unwrap_or(false);
            let name = if is_dir {
                single.file_name()
            } else {
                single.file_stem().or_else(|| single.file_name())
            };
            name.map(|name| name.to_string_lossy().into_owned())
        }
        _ => dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
    }
    .filter(|name| !name.is_empty())
    .unwrap_or_else(|| "archive".to_owned());
    free_name(dir, &stem, format.extension())
}

// ---------------------------------------------------------------------------
// Compression
// ---------------------------------------------------------------------------

trait Sink {
    fn directory(&mut self, name: &str, path: &Path, meta: &fs::Metadata) -> io::Result<()>;
    fn file(
        &mut self,
        name: &str,
        path: &Path,
        meta: &fs::Metadata,
        progress: &mut dyn FnMut(u64, Option<u64>, &str),
        done: &mut u64,
    ) -> io::Result<()>;
    fn symlink(&mut self, name: &str, path: &Path, meta: &fs::Metadata) -> io::Result<()>;
}

struct ZipSink {
    writer: ::zip::ZipWriter<BufWriter<File>>,
}

impl ZipSink {
    fn options(meta: &fs::Metadata) -> ::zip::write::SimpleFileOptions {
        let mut options = ::zip::write::SimpleFileOptions::default()
            .compression_method(::zip::CompressionMethod::Deflated)
            .unix_permissions(meta.mode() & 0o777);
        if let Some(stamp) = zip_datetime(meta.mtime()) {
            options = options.last_modified_time(stamp);
        }
        if meta.len() >= u64::from(u32::MAX) {
            options = options.large_file(true);
        }
        options
    }
}

impl Sink for ZipSink {
    fn directory(&mut self, name: &str, _path: &Path, meta: &fs::Metadata) -> io::Result<()> {
        self.writer
            .add_directory(name, Self::options(meta))
            .map_err(io::Error::from)
    }

    fn file(
        &mut self,
        name: &str,
        path: &Path,
        meta: &fs::Metadata,
        progress: &mut dyn FnMut(u64, Option<u64>, &str),
        done: &mut u64,
    ) -> io::Result<()> {
        let mut input = File::open(path)?;
        self.writer
            .start_file(name, Self::options(meta))
            .map_err(io::Error::from)?;
        // Counted copy so a single large file still reports progress.
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            self.writer.write_all(&buffer[..read])?;
            *done = done.saturating_add(read as u64);
            progress(*done, None, name);
        }
        Ok(())
    }

    fn symlink(&mut self, name: &str, path: &Path, meta: &fs::Metadata) -> io::Result<()> {
        let target = fs::read_link(path)?;
        self.writer
            .add_symlink(name, entry_name(target.as_os_str())?, Self::options(meta))
            .map_err(io::Error::from)
    }
}

struct TarSink<W: Write> {
    builder: ::tar::Builder<W>,
}

impl<W: Write> Sink for TarSink<W> {
    fn directory(&mut self, name: &str, path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
        self.builder.append_path_with_name(path, name)
    }

    fn file(
        &mut self,
        name: &str,
        path: &Path,
        meta: &fs::Metadata,
        progress: &mut dyn FnMut(u64, Option<u64>, &str),
        done: &mut u64,
    ) -> io::Result<()> {
        self.builder.append_path_with_name(path, name)?;
        *done = done.saturating_add(meta.len());
        progress(*done, None, name);
        Ok(())
    }

    fn symlink(&mut self, name: &str, path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
        self.builder.append_path_with_name(path, name)
    }
}

/// Convert a unix timestamp to a zip (DOS) timestamp; `None` outside 1980..2107.
fn zip_datetime(unix: i64) -> Option<::zip::DateTime> {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    if !(1980..=2107).contains(&year) {
        return None;
    }
    ::zip::DateTime::from_date_and_time(
        year as u16,
        month as u8,
        day as u8,
        (secs / 3_600) as u8,
        (secs % 3_600 / 60) as u8,
        (secs % 60) as u8,
    )
    .ok()
}

/// Archive entry names are text. Converting an undecodable name lossily
/// could give two files the same name and lose one of them.
fn entry_name(name: &std::ffi::OsStr) -> io::Result<&str> {
    name.to_str().ok_or_else(|| {
        invalid(format!(
            "\"{}\" has a name that is not valid UTF-8; rename it before compressing",
            name.to_string_lossy()
        ))
    })
}

fn add_tree(
    sink: &mut dyn Sink,
    path: &Path,
    name: &str,
    skip: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
    done: &mut u64,
) -> io::Result<()> {
    if path == skip {
        return Ok(());
    }
    let meta = fs::symlink_metadata(path)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        sink.symlink(name, path, &meta)
    } else if kind.is_dir() {
        sink.directory(name, path, &meta)?;
        let mut children = fs::read_dir(path)?
            .map(|child| child.map(|child| child.file_name()))
            .collect::<io::Result<Vec<OsString>>>()?;
        children.sort();
        for child in children {
            let child_name = format!("{name}/{}", entry_name(&child)?);
            add_tree(sink, &path.join(&child), &child_name, skip, progress, done)?;
        }
        Ok(())
    } else if kind.is_file() {
        sink.file(name, path, &meta, progress, done)
    } else {
        // Sockets, FIFOs and device nodes are not archived.
        Ok(())
    }
}

fn write_archive(
    sources: &[PathBuf],
    temp: &Path,
    format: ArchiveFormat,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let output = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(temp)?);

    fn run(
        sink: &mut dyn Sink,
        sources: &[PathBuf],
        temp: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>, &str),
        done: &mut u64,
    ) -> io::Result<()> {
        for source in sources {
            let name = source
                .file_name()
                .ok_or_else(|| invalid(format!("{} has no file name", source.display())))?;
            let name = entry_name(name)?.to_owned();
            add_tree(sink, source, &name, temp, progress, done)?;
        }
        Ok(())
    }

    let mut done = 0u64;

    match format {
        ArchiveFormat::Zip => {
            let mut sink = ZipSink {
                writer: ::zip::ZipWriter::new(output),
            };
            run(&mut sink, sources, temp, progress, &mut done)?;
            let mut inner = sink.writer.finish().map_err(io::Error::from)?;
            inner.flush()
        }
        ArchiveFormat::Tar => {
            let mut sink = TarSink {
                builder: ::tar::Builder::new(output),
            };
            sink.builder.follow_symlinks(false);
            run(&mut sink, sources, temp, progress, &mut done)?;
            let mut inner = sink.builder.into_inner()?;
            inner.flush()
        }
        ArchiveFormat::TarGz => {
            let encoder = GzEncoder::new(output, Compression::default());
            let mut sink = TarSink {
                builder: ::tar::Builder::new(encoder),
            };
            sink.builder.follow_symlinks(false);
            run(&mut sink, sources, temp, progress, &mut done)?;
            let encoder = sink.builder.into_inner()?;
            let mut inner = encoder.finish()?;
            inner.flush()
        }
        ArchiveFormat::Rar => Err(invalid(
            "creating RAR archives is not supported (no free RAR encoder)",
        )),
        ArchiveFormat::SevenZ => {
            // Collect entries (files read fully; archives here are
            // user-sized selections, and the stored format keeps the
            // writer simple) then emit via the in-tree writer.
            let mut entries: Vec<(String, bool, Vec<u8>)> = Vec::new();
            fn collect(
                path: &Path,
                name: &str,
                skip: &Path,
                entries: &mut Vec<(String, bool, Vec<u8>)>,
                progress: &mut dyn FnMut(u64, Option<u64>, &str),
                done: &mut u64,
            ) -> io::Result<()> {
                if path == skip {
                    return Ok(());
                }
                let meta = fs::symlink_metadata(path)?;
                let kind = meta.file_type();
                if kind.is_symlink() {
                    return Ok(()); // no portable 7z symlink type here
                }
                if kind.is_dir() {
                    entries.push((name.to_owned(), true, Vec::new()));
                    let mut children = fs::read_dir(path)?
                        .map(|c| c.map(|c| c.file_name()))
                        .collect::<io::Result<Vec<OsString>>>()?;
                    children.sort();
                    for child in children {
                        let child_name = format!("{name}/{}", entry_name(&child)?);
                        collect(
                            &path.join(&child),
                            &child_name,
                            skip,
                            entries,
                            progress,
                            done,
                        )?;
                    }
                } else if kind.is_file() {
                    let data = fs::read(path)?;
                    *done = done.saturating_add(data.len() as u64);
                    progress(*done, None, name);
                    entries.push((name.to_owned(), false, data));
                }
                Ok(())
            }
            for source in sources {
                let name = source
                    .file_name()
                    .ok_or_else(|| invalid(format!("{} has no file name", source.display())))?;
                let name = entry_name(name)?.to_owned();
                collect(source, &name, temp, &mut entries, progress, &mut done)?;
            }
            let mut out = output;
            sevenz::write_7z(&mut out, entries)?;
            out.flush()
        }
    }
}

/// Create `destination` containing `sources` (each stored under its own file
/// name).  Refuses to overwrite an existing destination.
pub fn compress(sources: &[PathBuf], destination: &Path, format: ArchiveFormat) -> io::Result<()> {
    compress_with_progress(sources, destination, format, &mut |_, _, _| {})
}

/// Like [`compress`], reporting `(done_bytes, total=None, current_name)`
/// after each file is stored, for progress display.
pub fn compress_with_progress(
    sources: &[PathBuf],
    destination: &Path,
    format: ArchiveFormat,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    if sources.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "nothing to compress",
        ));
    }
    if exists(destination) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", destination.display()),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for source in sources {
        fs::symlink_metadata(source).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", source.display()))
        })?;
        let name = source
            .file_name()
            .ok_or_else(|| invalid(format!("{} has no file name", source.display())))?;
        if !seen.insert(name.to_os_string()) {
            return Err(invalid(format!(
                "two selected items are both named {}",
                name.to_string_lossy()
            )));
        }
    }

    let mut temp_name = destination
        .file_name()
        .ok_or_else(|| invalid("destination has no file name"))?
        .to_os_string();
    temp_name.push(".partial");
    let temp = destination.with_file_name(temp_name);

    match write_archive(sources, &temp, format, progress) {
        Ok(()) => {
            let result = fs::rename(&temp, destination);
            if result.is_err() {
                let _ = fs::remove_file(&temp);
            }
            result
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

fn strip_archive_suffix(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for suffix in [".tar.gz", ".tgz", ".zip", ".7z", ".tar", ".rar"] {
        if lower.ends_with(suffix) {
            return &name[..name.len() - suffix.len()];
        }
    }
    name
}

/// Extract `archive` into `destination_dir`.  Returns the path of the new
/// file or folder that now holds the contents.
pub fn extract(archive: &Path, destination_dir: &Path) -> io::Result<PathBuf> {
    extract_with_progress(archive, destination_dir, &mut |_, _, _| {})
}

/// Like [`extract`], reporting `(done_bytes, total_bytes_if_known, name)`
/// per entry for progress display.
pub fn extract_with_progress(
    archive: &Path,
    destination_dir: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<PathBuf> {
    extract_inner(
        archive,
        destination_dir,
        &ExtractLimits::from_env(),
        None,
        None,
        progress,
    )
}

/// Like [`extract_with_progress`] but with explicit extraction limits
/// instead of the defaults/environment overrides.
pub fn extract_with_limits(
    archive: &Path,
    destination_dir: &Path,
    limits: &ExtractLimits,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<PathBuf> {
    extract_inner(archive, destination_dir, limits, None, None, progress)
}

/// Like [`extract_with_limits`], but aborts with `Interrupted` when
/// `cancel` is set (checked between chunks; external-tool RAR
/// extraction can only honour this between phases).
pub fn extract_with_limits_and_cancel(
    archive: &Path,
    destination_dir: &Path,
    limits: &ExtractLimits,
    cancel: &crate::scheduler::CancellationToken,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<PathBuf> {
    extract_inner(
        archive,
        destination_dir,
        limits,
        Some(cancel),
        None,
        progress,
    )
}

/// Like [`extract_with_limits_and_cancel`], with the password for an
/// encrypted 7z archive. The password is ignored for other formats.
pub fn extract_with_password(
    archive: &Path,
    destination_dir: &Path,
    limits: &ExtractLimits,
    cancel: &crate::scheduler::CancellationToken,
    password: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<PathBuf> {
    extract_inner(
        archive,
        destination_dir,
        limits,
        Some(cancel),
        password,
        progress,
    )
}

/// Whether `archive` is an encrypted 7z archive.
pub fn needs_password(archive: &Path) -> io::Result<bool> {
    match ArchiveFormat::detect(archive)? {
        Some(ArchiveFormat::SevenZ) => sevenz::needs_password(archive),
        _ => Ok(false),
    }
}

/// Create a private (0700) staging directory for an extraction.
fn create_staging_dir(destination_dir: &Path, stem: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    for index in 0..1_000u32 {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let candidate = destination_dir.join(format!(
            ".{stem}.extracting-{}-{stamp}-{index}",
            std::process::id()
        ));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("unable to create staging directory"))
}

fn extract_inner(
    archive: &Path,
    destination_dir: &Path,
    limits: &ExtractLimits,
    cancel: Option<&crate::scheduler::CancellationToken>,
    password: Option<&str>,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<PathBuf> {
    let format = ArchiveFormat::detect(archive)?
        .ok_or_else(|| invalid(format!("{} is not a supported archive", archive.display())))?;
    if !destination_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not a directory", destination_dir.display()),
        ));
    }

    let file_name = archive
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_owned());
    let stem = match strip_archive_suffix(&file_name) {
        "" => "extracted",
        stem => stem,
    }
    .to_owned();

    // Private staging directory next to the final location (same filesystem,
    // so the final step is an atomic rename), created mode 0700 so other
    // local users cannot inspect or tamper with in-progress extractions.
    let staging = create_staging_dir(destination_dir, &stem)?;

    let result = (|| -> io::Result<PathBuf> {
        let mut deferred_dir_modes: Vec<(PathBuf, u32)> = Vec::new();
        match format {
            ArchiveFormat::Zip => {
                let size = fs::metadata(archive)?.len();
                zip::extract_zip(archive, &staging, size, limits, cancel, progress)?;
            }
            ArchiveFormat::Tar => {
                let size = fs::metadata(archive)?.len();
                deferred_dir_modes = tar::extract_tar(
                    BufReader::new(File::open(archive)?),
                    &staging,
                    size,
                    limits,
                    cancel,
                    progress,
                )?;
            }
            ArchiveFormat::TarGz => {
                let size = fs::metadata(archive)?.len();
                deferred_dir_modes = tar::extract_tar(
                    GzDecoder::new(BufReader::new(File::open(archive)?)),
                    &staging,
                    size,
                    limits,
                    cancel,
                    progress,
                )?;
            }
            ArchiveFormat::SevenZ => {
                let size = fs::metadata(archive)?.len();
                sevenz::extract_7z(archive, &staging, size, limits, cancel, password, progress)?;
            }
            ArchiveFormat::Rar => {
                rar::extract_rar(archive, &staging, limits, progress)?;
            }
        }

        let mut children = fs::read_dir(&staging)?
            .map(|child| child.map(|child| child.file_name()))
            .collect::<io::Result<Vec<OsString>>>()?;
        if children.len() == 1 {
            // Single top-level entry: put it straight into the destination.
            let child = children.remove(0);
            let child_str = child.to_string_lossy().into_owned();
            let (stem, suffix) = match Path::new(&child).extension() {
                Some(ext) if child_str.len() > ext.len() + 1 && !child_str.starts_with('.') => {
                    let suffix = format!(".{}", ext.to_string_lossy());
                    (
                        child_str[..child_str.len() - suffix.len()].to_owned(),
                        suffix,
                    )
                }
                _ => (child_str, String::new()),
            };
            let target = free_name(destination_dir, &stem, &suffix)?;
            crate::ops::rename_noreplace(&staging.join(&child), &target)?;
            if !deferred_dir_modes.is_empty() {
                let mapped: Vec<(PathBuf, u32)> = deferred_dir_modes
                    .iter()
                    .map(|(relative, mode)| {
                        (
                            relative
                                .strip_prefix(&child)
                                .unwrap_or(relative)
                                .to_path_buf(),
                            *mode,
                        )
                    })
                    .collect();
                tar::apply_deferred_dir_modes(&target, &mapped);
            }
            Ok(target)
        } else {
            let target = free_name(destination_dir, &stem, "")?;
            crate::ops::rename_noreplace(&staging, &target)?;
            tar::apply_deferred_dir_modes(&target, &deferred_dir_modes);
            Ok(target)
        }
    })();

    // After success the staging dir is empty (single entry) or already moved.
    if exists(&staging) {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

#[cfg(test)]
mod tests;
