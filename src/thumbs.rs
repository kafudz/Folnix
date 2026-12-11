//! Image thumbnail detection and external-converter fallback.

use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use gtk::gdk_pixbuf;

pub fn convert_thumbnail(path: &Path, px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    use std::process::{Command, Stdio};

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "pcmanfm-rs-thumb-{}-{stamp}.png",
        std::process::id()
    ));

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
