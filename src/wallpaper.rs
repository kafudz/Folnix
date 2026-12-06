//! Safe wallpaper startup-script generation. This emits data only; callers must
//! explicitly choose an installed backend and launch it via a process API.

use std::{path::Path, io};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend { Feh }

pub fn render_restore_script(image: &Path, mode: &str, backend: Backend) -> io::Result<String> {
    let image = image.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "wallpaper path is not UTF-8"))?;
    let option = match mode {
        "fit" => "--bg-max",
        "stretch" => "--bg-scale",
        "center" => "--bg-center",
        "tile" => "--bg-tile",
        _ => "--bg-fill",
    };
    match backend {
        Backend::Feh => Ok(format!("#!/bin/sh\\nexec feh {option} {}\\n", shell_quote(image))),
    }
}

fn shell_quote(s: &str) -> String {
    // POSIX single-quote escaping: ' becomes '\''
    format!("'{}'", s.replace('\\'', "'\\\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_spaces_and_shell_metacharacters() {
        let script = render_restore_script(Path::new("/tmp/a b;$(touch nope).png"), "fill", Backend::Feh).unwrap();
        assert!(script.contains("'/tmp/a b;$(touch nope).png'"));
        assert!(script.contains("--bg-fill"));
    }
}
