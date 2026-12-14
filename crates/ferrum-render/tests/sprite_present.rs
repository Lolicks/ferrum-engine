//! SpriteRenderer through the real facade into the null backend: the
//! full-screen quad path used to present a software frame on a GPU
//! surface must issue exactly one indexed draw per texture with valid
//! buffers. Requires the null cdylib (`cargo build -p ferrum-backend-null`);
//! skips gracefully when absent (CI builds it).

use std::path::PathBuf;

use ferrum_facade::*;
use ferrum_render::{Sprite, SpriteBatch, SpriteRenderer};
use ferrum_runtime::{library_filename, select_backend};

#[test]
fn fullscreen_sprite_quad_draws_once_through_the_facade() {
    let dir = if let Ok(d) = std::env::var("FERRUM_BACKEND_DIR") {
        PathBuf::from(d)
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug")
    };
    if !dir.join(library_filename(KIND_NULL)).exists() {
        eprintln!("skipping: null backend not built in {}", dir.display());
        return;
    }
    let selection = select_backend(&[dir], &[KIND_NULL]).expect("null backend loads");
    let backend = &selection.backend;
    let surface = backend.create_surface(&SurfaceDesc::default()).unwrap();

    let desc = TextureDesc {
        width: 8,
        height: 8,
        format: TEXFMT_RGBA8_UNORM,
        mip_levels: 1,
    };
    let pixels = [200u8; 8 * 8 * 4];
    let texture = backend.create_texture_2d(&desc, &pixels).unwrap();

    let mut renderer = SpriteRenderer::new(backend, 1).expect("sprite renderer");
    let mut batch = SpriteBatch::new();
    batch.push(texture, Sprite::new(0.0, 0.0, 800.0, 600.0));

    backend.begin_frame(surface).unwrap();
    let before = backend.stats().unwrap().draw_calls;
    let runs = renderer
        .draw(backend, surface, 800.0, 600.0, &batch)
        .expect("draw");
    backend.end_frame(surface).unwrap();
    let after = backend.stats().unwrap();

    assert_eq!(runs, 1, "one texture run for one texture");
    assert_eq!(
        after.draw_calls,
        before + 1,
        "exactly one indexed draw for the full-screen quad"
    );
    assert_eq!(
        after.vertices_drawn, 6,
        "six indices: two triangles of the quad"
    );

    renderer.destroy(backend);
}
