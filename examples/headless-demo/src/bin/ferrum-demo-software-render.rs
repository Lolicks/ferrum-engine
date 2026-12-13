//! ferrum-demo-software-render — real 3D frame rendered by the CPU
//! software rasterizer (`ferrum-render::SoftwareRenderer`) with no GPU,
//! written out as a PPM image.
//!
//! Exercises the full raster path: perspective camera, indexed meshes,
//! z-buffered triangles, per-pixel Phong lighting, textured and tinted
//! draws, mip chains and post-processing (ACES tone map + vignette).
//!
//! Run: cargo run --bin ferrum-demo-software-render -p ferrum-example-headless
//! Output: `software-render.ppm` in the current directory.

use std::io::Write;

use ferrum_core::math::{Mat4, Vec3};
use ferrum_render::{
    Camera3D, LightSample, Mesh, MeshDraw, MeshVertex, PostFx, Sampler, Shading, SoftwareRenderer,
    Texture, ToneMap,
};

/// One cube face: normal plus three corners `a`, `b`, `c` (the fourth is
/// `a + c - b`).
type Face = ([f32; 3], [f32; 3], [f32; 3], [f32; 3]);

/// Axis-aligned cube mesh centered at the origin.
fn cube_mesh(half: f32) -> Mesh {
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    let faces: [Face; 6] = [
        (
            [0.0, 0.0, -1.0],
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
        ),
        (
            [0.0, 0.0, 1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
        ),
        (
            [-1.0, 0.0, 0.0],
            [-1.0, -1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ),
        (
            [1.0, 0.0, 0.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
        ),
        (
            [0.0, -1.0, 0.0],
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
        ),
        (
            [0.0, 1.0, 0.0],
            [-1.0, 1.0, -1.0],
            [1.0, 1.0, -1.0],
            [1.0, 1.0, 1.0],
        ),
    ];
    for (normal, a, b, c) in faces {
        let base = vertices.len() as u32;
        for (i, corner) in [
            a,
            b,
            c,
            a,
            c,
            [a[0] + c[0] - b[0], a[1] + c[1] - b[1], a[2] + c[2] - b[2]],
        ]
        .into_iter()
        .enumerate()
        {
            let _ = i;
            let uv = [
                if corner[0] != 0.0 {
                    (corner[0] + 1.0) * 0.5
                } else {
                    (corner[2] + 1.0) * 0.5
                },
                (corner[1] + 1.0) * 0.5,
            ];
            vertices.push(MeshVertex::new(
                [corner[0] * half, corner[1] * half, corner[2] * half],
                normal,
                uv,
            ));
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base + 3, base + 4, base + 5]);
    }
    Mesh::new(vertices, indices)
}

/// Checkerboard texture so the texture path is visibly exercised.
fn checker(width: u32, height: u32) -> Texture {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let on = ((x / 8) + (y / 8)) % 2 == 0;
            let c = if on { 220 } else { 60 };
            rgba.extend_from_slice(&[c, (c as u16 * 2 / 3) as u8, 255 - c, 255]);
        }
    }
    Texture::new(width, height, rgba)
}

fn write_ppm(path: &str, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    let mut out = Vec::with_capacity((width * height * 3) as usize + 32);
    out.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for px in rgba.chunks_exact(4) {
        out.extend_from_slice(&px[..3]);
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(&out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = (320u32, 240u32);
    let mut renderer = SoftwareRenderer::new(width, height);
    renderer.clear([20, 24, 40, 255]);

    let camera = Camera3D::perspective(
        [4.5, 3.5, 6.0],
        [0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        std::f32::consts::FRAC_PI_4,
        width as f32 / height as f32,
        0.1,
        100.0,
    );

    // Ground quad.
    let ground = Mesh::quad([-6.0, -6.0], [6.0, 6.0], [0.0, 0.0], [4.0, 4.0]);
    let ground_draw = MeshDraw {
        model: Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2)
            * Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0)),
        sampler: Sampler::default(),
        light: LightSample {
            dir_to_light: [0.4, 1.0, 0.3],
            ambient: [0.25, 0.25, 0.3],
            dir_color: [0.8, 0.8, 0.75],
            specular: 0.2,
            shininess: 32.0,
            ..LightSample::default()
        },
        ..MeshDraw::default()
    };
    let ground_tex = Texture::solid(4, 4, [90, 130, 90, 255]);
    renderer.draw_mesh(
        &ground,
        &camera,
        &MeshDraw {
            texture: Some(&ground_tex),
            ..ground_draw
        },
    );

    // Spinning cube with the checker texture bound as a mipmapped handle.
    let cube = cube_mesh(1.2);
    let cube_tex_handle = renderer.create_texture(checker(64, 64));
    let angle = std::f32::consts::PI / 5.0;
    let cube_draw = MeshDraw {
        model: Mat4::from_rotation_y(angle)
            * Mat4::from_rotation_x(0.35)
            * Mat4::from_translation(Vec3::new(0.0, 0.2, 0.0)),
        sampler: Sampler {
            filter: ferrum_render::TEXFILTER_LINEAR,
            address: ferrum_render::TEXADDR_WRAP,
        },
        state: ferrum_render::DrawState {
            shading: Shading::Phong,
            ..Default::default()
        },
        light: LightSample {
            dir_to_light: [0.4, 1.0, 0.3],
            ambient: [0.2, 0.2, 0.25],
            dir_color: [0.9, 0.9, 0.85],
            specular: 0.6,
            shininess: 24.0,
            ..LightSample::default()
        },
        ..MeshDraw::default()
    };
    renderer.draw_mesh_textured(&cube, &camera, &cube_draw, cube_tex_handle);

    renderer.apply_post(&PostFx {
        tone_map: ToneMap::Aces,
        exposure: 1.1,
        vignette: 0.35,
        ..PostFx::default()
    });

    let stats = renderer.stats();
    assert!(stats.triangles > 0, "the rasterizer must draw triangles");
    assert!(
        renderer
            .pixels()
            .chunks_exact(4)
            .any(|p| p[..3] != [20, 24, 40]),
        "the frame must not stay at the clear color"
    );

    let path = "software-render.ppm";
    write_ppm(path, width, height, renderer.pixels())?;
    println!(
        "demo-software-render: OK {}x{} triangles={} draw_calls={} -> {path}",
        width, height, stats.triangles, stats.draw_calls
    );
    Ok(())
}
