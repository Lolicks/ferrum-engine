//! Probe-loading the OpenGL cdylib (static get_info; no context here).

use std::path::PathBuf;

use ferrum_facade::*;
use ferrum_runtime::{library_filename, load_backend};

#[test]
fn opengl_cdylib_probes_successfully() {
    let dir = if let Ok(d) = std::env::var("FERRUM_BACKEND_DIR") {
        PathBuf::from(d)
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug")
    };
    let so = dir.join(library_filename(KIND_OPENGL));
    if !so.exists() {
        eprintln!("skipping: {} not built", so.display());
        return;
    }
    let backend = load_backend(&so).expect("opengl backend must probe");
    assert_eq!(backend.info().kind, KIND_OPENGL);
    drop(backend);
}
