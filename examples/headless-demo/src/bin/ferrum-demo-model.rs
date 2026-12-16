//! ferrum-demo-model — loads a 3D model file through the engine asset
//! pipeline (`ferrum_assets::import_asset`) and draws it rotating in a
//! window with the CPU software renderer: no GPU or backend DLL needed.
//!
//! Supported model formats (routed by `import_asset`): OBJ, FBX
//! (binary v7000+ and ASCII, Model transforms baked in, per-polygon
//! diffuse materials), GLB, text glTF (external `.bin` resolved
//! relative to the file), PLY (ASCII/binary) and STL (ASCII/binary).
//! The parsed `MeshData` is converted to render meshes here: corners
//! become vertices grouped by material, missing normals are computed
//! per face, and the model is centered and scaled to fit the camera.
//!
//! Run: cargo run --bin ferrum-demo-model -p ferrum-example-headless -- <model> [--headless] [--frames=N]
//! Fixture models live in `examples/headless-demo/fixtures/`;
//! `--headless` draws through the null backend (CI-friendly).

use std::collections::BTreeMap;

use ferrum_app::{App, AppConfig, Frame};
use ferrum_assets::{LoadedAsset, MeshData, import_asset};
use ferrum_core::math::Mat4;
use ferrum_render::{
    Camera3D, DrawState, LightSample, Mesh, MeshDraw, MeshVertex, Shading, Texture,
};

struct Model {
    /// (mesh, solid tint texture) per material present in the model.
    parts: Vec<(Mesh, Texture)>,
}

fn face_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len > 1e-12 {
        [n[0] / len, n[1] / len, n[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Convert imported `MeshData` to render meshes grouped by material:
/// one vertex per corner (no dedupe — simple and correct), missing
/// normals replaced by the face normal, model centered on its bounds
/// and scaled to ~2 units. Materials default to the single diffuse
/// color when the source carries none.
fn to_render_parts(data: &MeshData) -> Result<Vec<(Mesh, [f32; 4])>, String> {
    if data.corners.is_empty() {
        return Err("model has no triangles".into());
    }
    let center = [
        (data.bounds_min[0] + data.bounds_max[0]) * 0.5,
        (data.bounds_min[1] + data.bounds_max[1]) * 0.5,
        (data.bounds_min[2] + data.bounds_max[2]) * 0.5,
    ];
    let extent = (0..3)
        .map(|i| data.bounds_max[i] - data.bounds_min[i])
        .fold(0.0f32, f32::max)
        .max(1e-6);
    let scale = 2.0 / extent;
    let material_of = |corner_index: usize| -> u32 {
        let m = data
            .corner_materials
            .get(corner_index)
            .copied()
            .unwrap_or(0);
        if data.materials.is_empty() {
            0
        } else {
            m.min(data.materials.len() as u32 - 1)
        }
    };
    let mut groups: BTreeMap<u32, Vec<MeshVertex>> = BTreeMap::new();
    for (tri_start, tri) in data.corners.chunks_exact(3).enumerate() {
        let mat = material_of(tri_start * 3);
        let pa = data.positions[tri[0][0] as usize];
        let pb = data.positions[tri[1][0] as usize];
        let pc = data.positions[tri[2][0] as usize];
        let flat = face_normal(pa, pb, pc);
        let verts = groups.entry(mat).or_default();
        for corner in tri {
            let p = data.positions[corner[0] as usize];
            let normal = if corner[2] != u32::MAX {
                data.normals
                    .get(corner[2] as usize)
                    .copied()
                    .unwrap_or(flat)
            } else {
                flat
            };
            let uv = if corner[1] != u32::MAX {
                data.uvs
                    .get(corner[1] as usize)
                    .copied()
                    .unwrap_or([0.0, 0.0])
            } else {
                [0.0, 0.0]
            };
            verts.push(MeshVertex::new(
                [
                    (p[0] - center[0]) * scale,
                    (p[1] - center[1]) * scale,
                    (p[2] - center[2]) * scale,
                ],
                normal,
                uv,
            ));
        }
    }
    Ok(groups
        .into_iter()
        .map(|(mat, vertices)| {
            let color = data
                .materials
                .get(mat as usize)
                .copied()
                .unwrap_or(data.diffuse);
            let indices: Vec<u32> = (0..vertices.len() as u32).collect();
            (Mesh::new(vertices, indices), color)
        })
        .collect())
}

fn draw(model: &Model, frame: &mut Frame<'_>) -> Result<(), String> {
    let (w, h) = (frame.software.width(), frame.software.height());
    let t = frame.elapsed;
    frame.software.clear([18, 20, 34, 255]);
    let camera = Camera3D::perspective(
        [3.2, 2.4, 4.2],
        [0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        std::f32::consts::FRAC_PI_4,
        w as f32 / h.max(1) as f32,
        0.1,
        100.0,
    );
    for (mesh, texture) in &model.parts {
        let draw = MeshDraw {
            model: Mat4::from_rotation_y(t) * Mat4::from_rotation_x(t * 0.7),
            texture: Some(texture),
            state: DrawState {
                shading: Shading::Phong,
                ..DrawState::default()
            },
            light: LightSample {
                dir_to_light: [0.4, 1.0, 0.3],
                ambient: [0.25, 0.25, 0.3],
                dir_color: [0.9, 0.85, 0.8],
                specular: 0.5,
                shininess: 24.0,
                ..LightSample::default()
            },
            ..MeshDraw::default()
        };
        frame.software.draw_mesh(mesh, &camera, &draw);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let headless = args.iter().any(|a| a == "--headless");
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| {
            eprintln!(
                "usage: ferrum-demo-model <model.obj|fbx|glb|gltf|ply|stl> [--headless] [--frames=N]"
            );
            std::process::exit(2);
        });
    let mut frames = ferrum_app::parse_target_frames();
    if frames == 0 {
        frames = 120;
    }

    let data = match import_asset(std::path::Path::new(&path))? {
        LoadedAsset::Mesh(m) => m,
        other => {
            return Err(format!(
                "{path}: expected a mesh asset, got {}",
                match other {
                    LoadedAsset::Texture(_) => "texture",
                    LoadedAsset::Audio(_) => "audio",
                    LoadedAsset::Glb(_) => "glb info",
                    LoadedAsset::Data(_) => "data",
                    LoadedAsset::Mesh(_) => unreachable!(),
                }
            )
            .into());
        }
    };
    let parts = to_render_parts(&data)?;
    println!(
        "ferrum-demo-model: {} positions={} normals={} uvs={} corners={} materials={} bounds_min={:?} bounds_max={:?}",
        path,
        data.positions.len(),
        data.normals.len(),
        data.uvs.len(),
        data.corners.len(),
        data.materials.len(),
        data.bounds_min,
        data.bounds_max
    );
    let model = Model {
        parts: parts
            .into_iter()
            .map(|(mesh, color)| {
                let tint = [
                    (color[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (color[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (color[2].clamp(0.0, 1.0) * 255.0) as u8,
                    (color[3].clamp(0.0, 1.0) * 255.0) as u8,
                ];
                (mesh, Texture::solid(4, 4, tint))
            })
            .collect(),
    };

    let config = AppConfig::new("Ferrum model viewer", 640, 480).with_frames(frames);
    let config = if headless {
        config.headless()
    } else {
        config.with_software_renderer()
    };
    let summary = App::new(config, move |frame| draw(&model, frame)).run()?;
    if let Some(summary) = summary {
        println!(
            "ferrum-demo-model: OK frames={} renderer={:?} cpu_ms_avg={:.2}",
            summary.frames, summary.renderer, summary.metrics.cpu_ms_avg
        );
    }
    Ok(())
}
