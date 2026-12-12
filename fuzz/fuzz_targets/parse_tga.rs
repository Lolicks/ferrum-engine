//! Fuzz: TGA parser must never panic on arbitrary bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ferrum_assets::parse_tga(data);
});
