//! Fuzz: FER1 cooked-container decoder must never panic on arbitrary bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ferrum_assets::decode_cooked(data);
});
