#![no_main]

use libfuzzer_sys::fuzz_target;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

// Feed arbitrary bytes to the .trashinfo parser. The file format is
// attacker-controlled whenever a trash directory is shared or an
// archive/volume is mounted read-write; malformed input must parse
// to None or a harmless entry, never panic.
fuzz_target!(|data: &[u8]| {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "pcmanfm-rs-fuzz-trashinfo-{}-{n}.trashinfo",
        std::process::id()
    ));
    fs::write(&path, data).expect("write fuzz input");
    let parsed = pcmanfm_rs::trash::fuzz_parse_trashinfo_file(&path);
    if let Some((original, _date)) = parsed {
        // The parser must never hand back a path with a NUL byte.
        assert_matches_no_nul(&original);
    }
    let _ = fs::remove_file(&path);
});

fn assert_matches_no_nul(path: &PathBuf) {
    use std::os::unix::ffi::OsStrExt;
    assert!(!path.as_os_str().as_bytes().contains(&0));
}
