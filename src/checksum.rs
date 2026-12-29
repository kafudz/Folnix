//! File checksums, for verifying downloads.

use sha2::{Digest, Sha256, Sha512};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

/// Lower-case hexadecimal digests of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub sha256: String,
    pub sha512: String,
}

impl Digests {
    /// Whether `expected`, as copied from a web page or a `sha256sum`
    /// line, is one of these digests.
    pub fn matches(&self, expected: &str) -> bool {
        expected.split_whitespace().next().is_some_and(|word| {
            word.eq_ignore_ascii_case(&self.sha256) || word.eq_ignore_ascii_case(&self.sha512)
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Read `path` once and digest it. Stops with `Interrupted` when
/// `cancel` is set.
pub fn digest_file(path: &Path, cancel: &AtomicBool) -> io::Result<Digests> {
    // O_NONBLOCK: a FIFO must not hang the reader.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only regular files have checksums",
        ));
    }
    let (mut sha256, mut sha512) = (Sha256::new(), Sha512::new());
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
    }
    Ok(Digests {
        sha256: hex(&sha256.finalize()),
        sha512: hex(&sha512.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests_and_matching() {
        let path = std::env::temp_dir().join(format!("folnix-sum-{}", std::process::id()));
        fs::write(&path, b"abc").unwrap();
        let digests = digest_file(&path, &AtomicBool::new(false)).unwrap();
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(digests.sha256, expected);
        assert!(digests.sha512.starts_with("ddaf35a193617aba"));
        assert!(digests.matches(&format!("{}  abc.iso\n", expected.to_uppercase())));
        assert!(!digests.matches("abc"));
        assert!(!digests.matches(""));
        assert!(digest_file(&path, &AtomicBool::new(true)).is_err());
        assert!(digest_file(&std::env::temp_dir(), &AtomicBool::new(false)).is_err());
        fs::remove_file(path).unwrap();
    }
}
