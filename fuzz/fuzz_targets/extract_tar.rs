#![no_main]

use libfuzzer_sys::fuzz_target;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("pcmanfm-rs-fuzz-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).expect("create fuzz scratch dir");
    dir
}

// Feed arbitrary bytes to the TAR extractor. Malformed archives must
// return Err (or extract within limits); a panic is a fuzzer find.
// Limits are small so a hostile archive cannot fill the disk.
fuzz_target!(|data: &[u8]| {
    let root = scratch("tar");
    let archive = root.join("fuzz.tar");
    let out = root.join("out");
    fs::create_dir_all(&out).expect("create out dir");
    fs::write(&archive, data).expect("write fuzz input");
    let limits = pcmanfm_rs::archive::ExtractLimits {
        max_entries: 1_000,
        max_total_bytes: 16 * 1024 * 1024,
        max_entry_bytes: 16 * 1024 * 1024,
        max_ratio: 1_000,
    };
    let _ = pcmanfm_rs::archive::extract_with_limits(&archive, &out, &limits, &mut |_, _, _| {});
    let _ = fs::remove_dir_all(&root);
});
