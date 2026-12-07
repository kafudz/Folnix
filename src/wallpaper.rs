//! Safe wallpaper startup-script generation. This emits data only; callers must
//! explicitly choose an installed backend and launch it via a process API.

use std::{io, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Feh,
}

pub fn render_restore_script(image: &Path, mode: &str, backend: Backend) -> io::Result<String> {
    let image = image.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "wallpaper path is not UTF-8")
    })?;
    let option = match mode {
        "fit" => "--bg-max",
        "stretch" | "screen" => "--bg-scale",
        "center" => "--bg-center",
        "tile" => "--bg-tile",
        "color" => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "solid-color wallpaper requires a color value and is not supported by this script backend",
            ));
        }
        "crop" => "--bg-fill",
        _ => "--bg-fill",
    };
    match backend {
        Backend::Feh => Ok(format!(
            "#!/bin/sh\nexec feh {option} {}\n",
            shell_quote(image)
        )),
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_shell_metacharacters_and_maps_modes() {
        let script = render_restore_script(
            Path::new("/tmp/a b;$(touch nope).png"),
            "crop",
            Backend::Feh,
        )
        .unwrap();
        assert!(script.contains("--bg-fill"));
        assert!(script.contains("'/tmp/a b;$(touch nope).png'"));
    }

    #[test]
    fn color_mode_is_not_silently_mapped_to_an_image_mode() {
        assert_eq!(
            render_restore_script(Path::new("/tmp/wall.png"), "color", Backend::Feh)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
    }
}
