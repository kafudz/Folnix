#![no_main]

use libfuzzer_sys::fuzz_target;
use std::path::Path;

// Feed arbitrary bytes to the `7z l -slt` listing parser. The listing
// is untrusted text from an external tool describing an archive whose
// entry names can be arbitrary bytes; a panic or a forged entry block
// slipping past the parser is a fuzzer find. Parsed symlink targets
// are additionally run through the same validation the pre-audit
// applies.
fuzz_target!(|data: &[u8]| {
    let entries = pcmanfm_rs::archive::fuzz_parse_7z_listing(data);
    for (name, _size, target) in &entries {
        // Empty names are possible from garbage input; the caller
        // rejects them via safe_relative, so no invariant to assert.
        if let Some(target) = target {
            let _ =
                pcmanfm_rs::archive::fuzz_validate_symlink_target(Path::new(name), Path::new(target));
        }
    }
});
