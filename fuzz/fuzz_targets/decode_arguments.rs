#![no_main]

use libfuzzer_sys::fuzz_target;

// The IPC argument decoder must never panic on arbitrary bytes:
// every malformed input is a typed `IpcError`.
fuzz_target!(|data: &[u8]| {
    let _ = pcmanfm_rs::ipc::decode_arguments(data);
});
