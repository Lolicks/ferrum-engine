//! Fuzz: OBJ text parser must never panic on arbitrary (lossy UTF-8) input.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = ferrum_assets::parse_obj_text(&text);
});
