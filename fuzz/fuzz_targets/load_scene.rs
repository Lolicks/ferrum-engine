//! Fuzz: scene loader must never panic on arbitrary bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let registry = ferrum_serialization::ComponentRegistry::new();
    let _ = ferrum_serialization::load_scene(data, &registry);
    let _ = ferrum_serialization::load_world(data, &registry);
});
