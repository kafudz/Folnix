//! Image thumbnail detection and external-converter fallback.

use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use gtk::gdk_pixbuf;

/// Private per-process directory for converter scratch files:
/// `$TMPDIR/.folnix-thumbs-<pid>` created with mode 0700 and reused
/// for the life of the process (one directory, removed by the OS temp
/// cleaner eventually). Scratch files in the shared temp dir under
/// guessable names would let another local user pre-plant a symlink at
/// the output path and trick a converter (or the pixbuf loader) into
/// following it; a 0700 directory only we can enter removes that class.
fn private_thumb_dir() -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(".folnix-thumbs-{}", std::process::id()));
    for _ in 0..3 {
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if !metadata.file_type().is_symlink()
                    && metadata.is_dir()
                    && metadata.mode() & 0o777 == 0o700
                {
                    return Ok(dir);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "thumbnail directory exists but is not a private directory",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&dir) {
                    Ok(()) => return Ok(dir),
                    // Lost a creation race with another thread: re-check.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private thumbnail directory",
    ))
}

/// A not-yet-existing scratch path inside the private directory.
fn unique_thumb_path(dir: &Path) -> io::Result<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..100u32 {
        let candidate = dir.join(format!("thumb-{stamp}-{attempt}.png"));
        if fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a thumbnail scratch file",
    ))
}

pub fn convert_thumbnail(path: &Path, px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    use std::process::{Command, Stdio};

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let tmp = match private_thumb_dir().and_then(|dir| unique_thumb_path(&dir)) {
        Ok(path) => path,
        Err(_) => return None,
    };

    let mut attempts: Vec<Command> = Vec::new();
    if matches!(
        extension.as_str(),
        "heic" | "heif" | "heics" | "heifs" | "avif" | "avifs"
    ) {
        let mut command = Command::new("heif-convert");
        command
            .arg("--quiet")
            .arg(path)
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        attempts.push(command);
    }
    for program in ["magick", "convert"] {
        let mut command = Command::new(program);
        command
            .arg(format!("{}[0]", path.display()))
            .arg("-resize")
            .arg(format!("{px}x{px}"))
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        attempts.push(command);
    }
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={px}:{px}:force_original_aspect_ratio=decrease"),
        ])
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    attempts.push(ffmpeg);

    for mut command in attempts {
        let ok = crate::process::run_bounded(
            &mut command,
            crate::process::THUMBNAIL_TIMEOUT,
            crate::process::MAX_CAPTURED_OUTPUT,
        )
        .map(|output| output.status.success() && tmp.exists())
        .unwrap_or(false);
        if !ok {
            let _ = fs::remove_file(&tmp);
            continue;
        }
        let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(&tmp, px, px, true).ok();
        let _ = fs::remove_file(&tmp);
        if pixbuf.is_some() {
            return pixbuf;
        }
    }
    None
}

pub fn is_video(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "mp4"
            | "m4v"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "mpg"
            | "mpeg"
            | "wmv"
            | "flv"
            | "ogv"
            | "3gp"
            | "ts"
            | "m2ts"
    )
}

/// A PNG frame of the video, at most `px` wide or high, made with
/// `ffmpegthumbnailer` or `ffmpeg`. Slow: call from a worker thread.
pub fn video_png(path: &Path, px: i32) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};

    // TypeScript sources share the `.ts` extension with MPEG streams.
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ts"))
        && !is_mpeg_ts(path)
    {
        return None;
    }
    let tmp = private_thumb_dir()
        .and_then(|dir| unique_thumb_path(&dir))
        .ok()?;
    let mut thumbnailer = Command::new("ffmpegthumbnailer");
    thumbnailer
        .arg("-i")
        .arg(path)
        .arg("-o")
        .arg(&tmp)
        .args(["-s", &px.to_string(), "-f"]);
    let mut attempts = vec![thumbnailer];
    // Three seconds in skips black intros; short clips need the start.
    for seek in ["3", "0"] {
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg
            // A "video" that is really a playlist must not reach the network.
            .args([
                "-v",
                "error",
                "-y",
                "-protocol_whitelist",
                "file",
                "-ss",
                seek,
                "-i",
            ])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &format!("scale={px}:{px}:force_original_aspect_ratio=decrease"),
            ])
            .arg(&tmp);
        attempts.push(ffmpeg);
    }
    for mut command in attempts {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let ok = crate::process::run_bounded(
            &mut command,
            crate::process::THUMBNAIL_TIMEOUT,
            crate::process::MAX_CAPTURED_OUTPUT,
        )
        .is_ok_and(|output| output.status.success());
        let bytes = ok.then(|| fs::read(&tmp).ok()).flatten();
        let _ = fs::remove_file(&tmp);
        if bytes.as_ref().is_some_and(|bytes| !bytes.is_empty()) {
            return bytes;
        }
    }
    None
}

fn is_mpeg_ts(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 189];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && header[0] == 0x47
        && header[188] == 0x47
}

pub fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "svg"
            | "tif"
            | "tiff"
            | "ico"
            | "heic"
            | "heif"
            | "heics"
            | "heifs"
            | "avif"
            | "avifs"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_detection_covers_expected_extensions() {
        for name in ["a.png", "b.JPG", "c.webp", "d.heic", "e.tiff", "f.svg"] {
            assert!(is_image(Path::new(name)), "{name}");
        }
        for name in ["a.txt", "noext", "archive.tar.gz", "photo.png.exe"] {
            assert!(!is_image(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn video_detection_covers_expected_extensions() {
        for name in ["a.mp4", "b.MKV", "c.webm"] {
            assert!(is_video(Path::new(name)), "{name}");
        }
        for name in ["a.mp3", "b.png", "noext"] {
            assert!(!is_video(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn thumbnail_dir_is_private() {
        let dir = private_thumb_dir().unwrap();
        assert_eq!(
            private_thumb_dir().unwrap(),
            dir,
            "one directory is reused per process"
        );
        let metadata = fs::symlink_metadata(&dir).unwrap();
        assert!(metadata.is_dir());
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(metadata.mode() & 0o777, 0o700);
        assert!(dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".folnix-thumbs-"));
        let _ = fs::remove_dir_all(&dir);
    }
}
