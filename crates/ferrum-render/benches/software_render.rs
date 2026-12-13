//! CPU software rasterizer hot paths: mesh draw and post-processing.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use ferrum_math::{Mat4, Vec3};
use ferrum_render::{
    Camera3D, DrawState, LightSample, Mesh, MeshDraw, MeshVertex, PostFx, Sampler, Shading,
    SoftwareRenderer, ToneMap,
};

/// Grid of quads covering the view, so the rasterizer has real coverage.
fn grid_mesh(cells: u32) -> Mesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let step = 2.0 / cells as f32;
    for y in 0..cells {
        for x in 0..cells {
            let x0 = -1.0 + x as f32 * step;
            let y0 = -1.0 + y as f32 * step;
            let base = vertices.len() as u32;
            for (dx, dy) in [(0.0, 0.0), (step, 0.0), (step, step), (0.0, step)] {
                vertices.push(MeshVertex::new(
                    [x0 + dx, y0 + dy, 0.0],
                    [0.0, 0.0, 1.0],
                    [dx / step, dy / step],
                ));
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }
    Mesh::new(vertices, indices)
}

fn bench_mesh_draw(c: &mut Criterion) {
    let camera = Camera3D::perspective(
        [0.0, 0.0, 3.0],
        [0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        std::f32::consts::FRAC_PI_3,
        16.0 / 9.0,
        0.1,
        100.0,
    );
    let draw = MeshDraw {
        model: Mat4::IDENTITY,
        sampler: Sampler::default(),
        state: DrawState {
            shading: Shading::Phong,
            ..Default::default()
        },
        light: LightSample {
            dir_to_light: [0.4, 1.0, 0.3],
            ambient: [0.2, 0.2, 0.25],
            dir_color: [0.9, 0.9, 0.85],
            specular: 0.5,
            shininess: 24.0,
            ..LightSample::default()
        },
        ..MeshDraw::default()
    };
    for (size, cells) in [(640u32, 8u32), (1280, 16)] {
        let mesh = grid_mesh(cells);
        c.bench_with_input(
            BenchmarkId::new(
                "render/software_mesh_draw",
                format!("{size}px_{cells}x{cells}"),
            ),
            &(mesh, size),
            |b, (mesh, size)| {
                let mut renderer = SoftwareRenderer::new(*size, *size);
                b.iter(|| {
                    renderer.clear([0, 0, 0, 255]);
                    renderer.draw_mesh(black_box(mesh), &camera, &draw);
                    black_box(renderer.stats().triangles);
                });
            },
        );
    }
}

fn bench_post(c: &mut Criterion) {
    let mut renderer = SoftwareRenderer::new(1280, 720);
    renderer.clear([120, 140, 200, 255]);
    let fx = PostFx {
        tone_map: ToneMap::Aces,
        exposure: 1.1,
        bloom: 0.4,
        bloom_threshold: 0.7,
        fxaa: true,
        vignette: 0.35,
        gamma: 2.2,
    };
    c.bench_function("render/software_post_full_720p", |b| {
        b.iter(|| {
            renderer.clear([120, 140, 200, 255]);
            renderer.apply_post(&fx);
            black_box(renderer.pixels()[0]);
        });
    });
}

fn bench_shadow(c: &mut Criterion) {
    let light_vp = Mat4::look_at_rh(Vec3::new(4.0, 8.0, 4.0), Vec3::ZERO, Vec3::Y)
        * Mat4::orthographic_rh(-6.0, 6.0, -6.0, 6.0, 0.1, 30.0);
    let mesh = grid_mesh(8);
    c.bench_function("render/software_shadow_map_render_1024", |b| {
        let mut shadow = ferrum_render::ShadowMap::new(1024, light_vp);
        b.iter(|| {
            shadow.render(&[(&mesh, Mat4::IDENTITY)]);
            black_box(shadow.depth_at(512, 512));
        });
    });
}

criterion_group!(benches, bench_mesh_draw, bench_post, bench_shadow);
criterion_main!(benches);
