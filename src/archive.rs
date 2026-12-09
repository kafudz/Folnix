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
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use sevenz_rust::{SevenZArchiveEntry, SevenZWriter};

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
    writer: zip::ZipWriter<BufWriter<File>>,
}

impl ZipSink {
    fn options(meta: &fs::Metadata) -> zip::write::SimpleFileOptions {
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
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
            .add_symlink(name, target.to_string_lossy(), Self::options(meta))
            .map_err(io::Error::from)
    }
}

struct TarSink<W: Write> {
    builder: tar::Builder<W>,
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
fn zip_datetime(unix: i64) -> Option<zip::DateTime> {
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
    zip::DateTime::from_date_and_time(
        year as u16,
        month as u8,
        day as u8,
        (secs / 3_600) as u8,
        (secs % 3_600 / 60) as u8,
        (secs % 60) as u8,
    )
    .ok()
}

fn sevenz_error(error: sevenz_rust::Error) -> io::Error {
    match error {
        sevenz_rust::Error::Io(error, _) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

fn add_tree_7z<W: Write + Seek>(
    writer: &mut SevenZWriter<W>,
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
        // The 7z crate has no portable symlink representation; skip links.
        return Ok(());
    }
    let entry = SevenZArchiveEntry::from_path(path, name.to_owned());
    if kind.is_dir() {
        writer
            .push_archive_entry::<&[u8]>(entry, None)
            .map_err(sevenz_error)?;
        let mut children = fs::read_dir(path)?
            .map(|child| child.map(|child| child.file_name()))
            .collect::<io::Result<Vec<OsString>>>()?;
        children.sort();
        for child in children {
            let child_name = format!("{name}/{}", child.to_string_lossy());
            add_tree_7z(
                writer,
                &path.join(&child),
                &child_name,
                skip,
                progress,
                done,
            )?;
        }
        Ok(())
    } else if kind.is_file() {
        let input = File::open(path)?;
        writer
            .push_archive_entry(entry, Some(input))
            .map_err(sevenz_error)?;
        *done = done.saturating_add(meta.len());
        progress(*done, None, name);
        Ok(())
    } else {
        Ok(())
    }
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
            let child_name = format!("{name}/{}", child.to_string_lossy());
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
                .ok_or_else(|| invalid(format!("{} has no file name", source.display())))?
                .to_string_lossy()
                .into_owned();
            add_tree(sink, source, &name, temp, progress, done)?;
        }
        Ok(())
    }

    let mut done = 0u64;

    match format {
        ArchiveFormat::Zip => {
            let mut sink = ZipSink {
                writer: zip::ZipWriter::new(output),
            };
            run(&mut sink, sources, temp, progress, &mut done)?;
            let mut inner = sink.writer.finish().map_err(io::Error::from)?;
            inner.flush()
        }
        ArchiveFormat::Tar => {
            let mut sink = TarSink {
                builder: tar::Builder::new(output),
            };
            sink.builder.follow_symlinks(false);
            run(&mut sink, sources, temp, progress, &mut done)?;
            let mut inner = sink.builder.into_inner()?;
            inner.flush()
        }
        ArchiveFormat::TarGz => {
            let encoder = GzEncoder::new(output, Compression::default());
            let mut sink = TarSink {
                builder: tar::Builder::new(encoder),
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
            let mut writer = SevenZWriter::new(output).map_err(sevenz_error)?;
            for source in sources {
                let name = source
                    .file_name()
                    .ok_or_else(|| invalid(format!("{} has no file name", source.display())))?
                    .to_string_lossy()
                    .into_owned();
                add_tree_7z(&mut writer, source, &name, temp, progress, &mut done)?;
            }
            let mut inner = writer.finish()?;
            inner.flush()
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

/// Reject absolute paths and `..`; return the normalised relative path.
fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Fail if any existing ancestor of `relative` (below `root`) is a symlink, so
/// nothing is ever written through a link planted by the archive.
fn ensure_no_symlink_ancestors(root: &Path, relative: &Path) -> io::Result<()> {
    let mut current = root.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(invalid(format!(
                        "refusing to extract through symlink {}",
                        relative.display()
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

fn extract_zip(
    archive: &Path,
    staging: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut zip =
        zip::ZipArchive::new(BufReader::new(File::open(archive)?)).map_err(io::Error::from)?;
    let total: u64 = (0..zip.len())
        .filter_map(|index| zip.by_index(index).ok().map(|entry| entry.size()))
        .sum();
    let mut done = 0u64;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(io::Error::from)?;
        let raw_name = entry.name().to_owned();
        let relative = entry
            .enclosed_name()
            .and_then(|path| safe_relative(&path))
            .ok_or_else(|| invalid(format!("unsafe path in archive: {raw_name}")))?;
        ensure_no_symlink_ancestors(staging, &relative)?;
        let output = staging.join(&relative);

        if entry.is_dir() {
            fs::create_dir_all(&output)?;
            progress(done, Some(total), &raw_name);
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = entry.unix_mode();
        if mode.is_some_and(|mode| mode & 0o170_000 == 0o120_000) {
            let mut target = String::new();
            entry.read_to_string(&mut target)?;
            symlink(target, &output)?;
            continue;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)?;
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
            done = done.saturating_add(read as u64);
            progress(done, Some(total), &raw_name);
        }
        drop(file);
        if let Some(mode) = mode {
            fs::set_permissions(&output, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    Ok(())
}

fn extract_tar<R: Read>(
    reader: R,
    staging: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut archive = tar::Archive::new(reader);
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    let mut done = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let raw_name = entry.path()?.into_owned();
        let entry_size = entry.header().size().unwrap_or(0);
        let relative = safe_relative(&raw_name)
            .ok_or_else(|| invalid(format!("unsafe path in archive: {}", raw_name.display())))?;
        ensure_no_symlink_ancestors(staging, &relative)?;
        if !entry.unpack_in(staging)? {
            return Err(invalid(format!(
                "unsafe path in archive: {}",
                raw_name.display()
            )));
        }
        done = done.saturating_add(entry_size);
        progress(done, None, &raw_name.to_string_lossy());
    }
    Ok(())
}

fn extract_7z(
    archive: &Path,
    staging: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    let mut done = 0u64;
    sevenz_rust::decompress_file_with_extract_fn(archive, staging, |entry, reader, _dest| {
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
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .map_err(sevenz_rust::Error::io)?;
        let copied = io::copy(reader, &mut file).map_err(sevenz_rust::Error::io)?;
        done = done.saturating_add(copied);
        progress(done, None, &raw_name);
        Ok(true)
    })
    .map_err(sevenz_error)?;
    Ok(())
}

/// Extract a RAR archive with whichever external tool is available
/// (`unrar`, then `7z`, then `bsdtar`). Entry names are listed and validated
/// with the same traversal rules as the pure-Rust extractors before
/// anything is written into the staging directory.
fn extract_rar(
    archive: &Path,
    staging: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>, &str),
) -> io::Result<()> {
    use std::process::{Command, Stdio};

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

    fn run(program: &str, args: &[OsString]) -> io::Result<std::process::Output> {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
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
                // `7z l -slt` prints a `Path = <archive>` header first,
                // then one `Path = <entry>` per file or folder.
                text.lines()
                    .filter_map(|line| line.strip_prefix("Path = "))
                    .skip(1)
                    .map(str::to_owned)
                    .collect()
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
        for name in names {
            if safe_relative(Path::new(&name)).is_none() {
                return Err(invalid(format!("unsafe path in archive: {name}")));
            }
        }
        let extracted = run(program, extract_args)?;
        if extracted.status.success() {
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
    // so the final step is an atomic rename).
    let staging = {
        let mut chosen = None;
        for index in 0..1_000u32 {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let candidate = destination_dir.join(format!(
                ".{stem}.extracting-{}-{stamp}-{index}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    chosen = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        chosen.ok_or_else(|| io::Error::other("unable to create staging directory"))?
    };

    let result = (|| -> io::Result<PathBuf> {
        match format {
            ArchiveFormat::Zip => extract_zip(archive, &staging, progress)?,
            ArchiveFormat::Tar => {
                extract_tar(BufReader::new(File::open(archive)?), &staging, progress)?;
            }
            ArchiveFormat::TarGz => {
                extract_tar(
                    GzDecoder::new(BufReader::new(File::open(archive)?)),
                    &staging,
                    progress,
                )?;
            }
            ArchiveFormat::SevenZ => {
                extract_7z(archive, &staging, progress)?;
            }
            ArchiveFormat::Rar => {
                extract_rar(archive, &staging, progress)?;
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
            fs::rename(staging.join(&child), &target)?;
            Ok(target)
        } else {
            let target = free_name(destination_dir, &stem, "")?;
            fs::rename(&staging, &target)?;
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
mod tests {
    use super::*;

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
    fn tar_roundtrip() {
        roundtrip(ArchiveFormat::Tar);
    }

    #[test]
    fn tar_gz_roundtrip() {
        roundtrip(ArchiveFormat::TarGz);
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
        let first =
            default_archive_path(&root, &[root.join("note.txt")], ArchiveFormat::Zip).unwrap();
        assert_eq!(first, root.join("note.zip"));
        compress(&[root.join("note.txt")], &first, ArchiveFormat::Zip).unwrap();
        assert!(compress(&[root.join("note.txt")], &first, ArchiveFormat::Zip).is_err());
        let second =
            default_archive_path(&root, &[root.join("note.txt")], ArchiveFormat::Zip).unwrap();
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
            let mut writer = zip::ZipWriter::new(File::create(&archive).unwrap());
            writer
                .start_file("../escaped.txt", zip::write::SimpleFileOptions::default())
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
            let mut header = tar::Header::new_gnu();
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
            let mut writer = zip::ZipWriter::new(File::create(&archive).unwrap());
            writer
                .add_symlink(
                    "pivot",
                    victim.to_string_lossy(),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer
                .start_file("pivot/owned.txt", zip::write::SimpleFileOptions::default())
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
}
