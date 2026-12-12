//! Facade call overhead (stage 2 target: < 50 ns per draw command).
//!
//! Method: a hot loop of draw calls in a presented frame, measured once
//! through the vtable function pointer (what a real cdylib backend costs)
//! and once as a direct call into the same implementation (what the
//! compiler can inline). The difference is the facade overhead estimate;
//! the vtable absolute number is the budget-relevant one.

#![allow(unused_unsafe)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_backend_null::{
    begin_frame_impl, bind_pipeline_impl, bind_vertex_buffer_impl, create_buffer_impl,
    create_pipeline_impl, create_surface_impl, draw_arrays_impl, end_frame_impl, vtable,
};
use ferrum_facade::{BUFFER_VERTEX, BufferDesc, PipelineDesc, SurfaceDesc};

fn setup() -> (u64, u64, u64) {
    let mut surface = 0u64;
    assert_eq!(
        unsafe { create_surface_impl(&SurfaceDesc::default(), &mut surface) },
        0
    );
    let mut buffer = 0u64;
    assert_eq!(
        unsafe {
            create_buffer_impl(
                &BufferDesc {
                    size: 4096,
                    usage: BUFFER_VERTEX,
                    memory: 0,
                },
                &mut buffer,
            )
        },
        0
    );
    let mut pipeline = 0u64;
    assert_eq!(
        unsafe { create_pipeline_impl(&PipelineDesc::default(), &mut pipeline) },
        0
    );
    (surface, buffer, pipeline)
}

fn bench_overhead(c: &mut Criterion) {
    let (surface, buffer, pipeline) = setup();
    assert_eq!(begin_frame_impl(surface), 0);
    assert_eq!(bind_pipeline_impl(pipeline), 0);
    assert_eq!(bind_vertex_buffer_impl(buffer), 0);
    let vt = vtable();

    c.bench_function("facade/draw_arrays_direct", |b| {
        b.iter(|| black_box(draw_arrays_impl(surface, 0, 3)));
    });
    c.bench_function("facade/draw_arrays_vtable", |b| {
        b.iter(|| black_box(unsafe { (vt.draw_arrays)(surface, 0, 3) }));
    });
    assert_eq!(end_frame_impl(surface), 0);
}

criterion_group!(benches, bench_overhead);
criterion_main!(benches);
