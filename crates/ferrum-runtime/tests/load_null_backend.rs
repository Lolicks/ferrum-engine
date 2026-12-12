//! End-to-end dynamic loading of the null backend cdylib (stage 6):
//! priority probing (vulkan missing → null selected), real frame through
//! the loaded vtable, stats readback.
//!
//! The cdylib must exist under target/debug (built by
//! `cargo build -p ferrum-backend-null` or a workspace build). When absent
//! the test skips with a diagnostic instead of failing — CI builds the
//! backend explicitly before this test (stage 9 workflow).

use std::path::PathBuf;

use ferrum_facade::*;
use ferrum_runtime::{library_filename, select_backend};

fn backend_debug_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("FERRUM_BACKEND_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug")
}

#[test]
fn loads_null_backend_and_renders_a_frame() {
    let dir = backend_debug_dir();
    let so = dir.join(library_filename(KIND_NULL));
    if !so.exists() {
        eprintln!(
            "skipping: {} not built (run: cargo build -p ferrum-backend-null)",
            so.display()
        );
        return;
    }

    // Hermetic selection dir: ONLY the null cdylib (copied), so the
    // test is deterministic even when other backend dlls (vulkan/dx11)
    // have been built into target/debug for GPU demos. Vulkan is then
    // genuinely absent from the search dir and the selector must record
    // its probe failure in attempts before falling through to null.
    let tmp_dir = std::env::temp_dir().join(format!(
        "ferrum_runtime_null_test_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    std::fs::copy(&so, tmp_dir.join(library_filename(KIND_NULL))).unwrap();
    let selection = select_backend(&[tmp_dir.clone()], &[KIND_VULKAN, KIND_NULL])
        .expect("null backend must be selectable");
    assert!(
        selection.attempts.iter().any(|a| a.contains("vulkan")),
        "attempts should record the vulkan probe failure: {:?}",
        selection.attempts
    );
    let backend = &selection.backend;
    assert_eq!(backend.info().kind, KIND_NULL);
    assert_eq!(backend.info().abi_version, ABI_VERSION);

    let surface = backend.create_surface(&SurfaceDesc::default()).unwrap();
    let buffer = backend
        .create_buffer(&BufferDesc {
            size: 4096,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        })
        .unwrap();
    let mut pipeline = 0u64;
    let code =
        unsafe { (backend.vtable().create_pipeline)(&PipelineDesc::default(), &mut pipeline) };
    assert_eq!(code, ERR_OK);

    backend.begin_frame(surface).unwrap();
    backend.clear(surface, [0.0, 0.5, 1.0, 1.0]).unwrap();
    backend.bind_pipeline(pipeline).unwrap();
    backend.bind_vertex_buffer(buffer).unwrap();
    backend.draw_arrays(surface, 0, 3).unwrap();
    backend.end_frame(surface).unwrap();

    let stats = backend.stats().unwrap();
    assert_eq!(stats.frames, 1);
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(stats.vertices_drawn, 3);

    // Unload before removing the temp dll dir (Windows locks loaded dlls).
    drop(selection);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
