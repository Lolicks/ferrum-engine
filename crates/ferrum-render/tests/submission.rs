//! Submission through the real facade into the null backend (Phase 4).
//! Requires the null cdylib built first (`cargo build -p ferrum-backend-null`);
//! skips gracefully when absent (CI builds it explicitly).

use std::path::PathBuf;

use ferrum_core::ecs::World;
use ferrum_core::math::{Aabb, Frustum, Mat4, Vec3};
use ferrum_facade::*;
use ferrum_render::{DrawItemInput, Material, Renderer};
use ferrum_runtime::{library_filename, select_backend};

#[test]
fn renderer_submits_culled_sorted_draws_to_null_backend() {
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
    let buffer = backend
        .create_buffer(&BufferDesc {
            size: 4096,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        })
        .unwrap();
    let triangle: [f32; 6] = [-0.5, -0.5, 0.5, -0.5, 0.0, 0.5];
    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            triangle.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&triangle),
        )
    };
    let code =
        unsafe { (backend.vtable().buffer_upload)(buffer, bytes.as_ptr(), 0, bytes.len() as u64) };
    assert_eq!(code, ERR_OK);
    let mut pipeline = 0u64;
    let code =
        unsafe { (backend.vtable().create_pipeline)(&PipelineDesc::default(), &mut pipeline) };
    assert_eq!(code, ERR_OK);

    let mut world = World::new();
    let e1 = world.spawn();
    let e2 = world.spawn();
    let e3 = world.spawn();
    let mut renderer = Renderer::new();
    let mat = renderer.materials.register(Material::new("hero"));
    let frustum = Frustum::from_view_projection(&Mat4::perspective_rh(1.0, 1.0, 0.1, 100.0));
    let items = vec![
        DrawItemInput {
            entity: e1,
            material_id: mat,
            bounds: Aabb::new(Vec3::new(-1.0, -1.0, -5.0), Vec3::new(1.0, 1.0, -2.0)),
        },
        DrawItemInput {
            entity: e2,
            material_id: mat,
            bounds: Aabb::new(Vec3::new(2.0, -1.0, -5.0), Vec3::new(4.0, 1.0, -2.0)),
        },
        DrawItemInput {
            entity: e3,
            material_id: mat,
            bounds: Aabb::new(Vec3::new(-1.0, -1.0, 5.0), Vec3::new(1.0, 1.0, 10.0)),
        },
    ];
    let frame = renderer.prepare(&items, &frustum, Vec3::ZERO);
    assert_eq!(frame.draws.len(), 2);
    assert_eq!(frame.culled, 1);

    let stats = renderer
        .submit(&frame, backend, surface, pipeline, buffer)
        .expect("submit succeeds");
    assert_eq!(stats.frames, 1);
    assert_eq!(stats.draw_calls, 2);
    assert_eq!(stats.vertices_drawn, 6);
}
