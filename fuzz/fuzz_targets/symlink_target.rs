#![no_main]

use libfuzzer_sys::fuzz_target;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

// Feed arbitrary bytes to symlink-target validation. The input is
// split at the first newline: left side is the link's path inside the
// extraction root, right side its target. Escaping targets must be
// rejected; panics on weird components are fuzzer finds.
fuzz_target!(|data: &[u8]| {
    let Some(split) = data.iter().position(|byte| *byte == b'\n') else {
        return;
    };
    let link = Path::new(OsStr::from_bytes(&data[..split]));
    let target = Path::new(OsStr::from_bytes(&data[split + 1..]));
    let _ = pcmanfm_rs::archive::fuzz_validate_symlink_target(link, target);
});
