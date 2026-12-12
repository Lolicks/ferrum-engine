//! Probe-loading the Vulkan cdylib through the runtime loader (stage 6).
//! `get_info` is static and must succeed even without an ICD/display;
//! actual surface creation is only exercised on GPU machines.

use std::path::PathBuf;

use ferrum_facade::*;
use ferrum_runtime::{library_filename, load_backend};

#[test]
fn vulkan_cdylib_probes_successfully() {
    let dir = if let Ok(d) = std::env::var("FERRUM_BACKEND_DIR") {
        PathBuf::from(d)
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug")
    };
    let so = dir.join(library_filename(KIND_VULKAN));
    if !so.exists() {
        eprintln!("skipping: {} not built", so.display());
        return;
    }
    let backend = load_backend(&so).expect("vulkan backend must probe");
    assert_eq!(backend.info().kind, KIND_VULKAN);
    assert_eq!(backend.info().abi_version, ABI_VERSION);
    assert!(backend.info().caps & CAP_INSTANCING != 0);
    // Drop вызывает shutdown на неинициализированном состоянии — не должно паниковать.
    drop(backend);
}
