//! ferrum-demo-software-window — a real game loop in a real Windows
//! window, drawn entirely by the CPU software renderer and presented
//! through GDI (`StretchDIBits`): no DirectX, Vulkan, OpenGL or wgpu is
//! loaded, and no backend DLL is required.
//!
//! Uses the same `ferrum-app` API as GPU games (`App`, `Frame`,
//! `Frame::software`, `Frame::input`): the renderer choice changes, the
//! game code does not. A moving, rotating cube is drawn each frame.
//!
//! Run: cargo run --bin ferrum-demo-software-window -p ferrum-example-headless
//!      [-- --frames=N]   (or FERRUM_GAME_FRAMES=N; default runs until closed)

use ferrum_app::{App, AppConfig, Frame};
use ferrum_core::math::{Mat4, Vec3};
use ferrum_render::{
    Camera3D, DrawState, LightSample, Mesh, MeshDraw, MeshVertex, Particle, ParticleSystem, Shading,
    Texture,
};

/// Axis-aligned cube mesh centered at the origin.
fn cube_mesh(half: f32) -> Mesh {
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, -1.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, 0.0, 1.0],
            [
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-1.0, 1.0, -1.0],
                [1.0, 1.0, -1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
    ];
    for (normal, corners) in faces {
        let base = vertices.len() as u32;
        for corner in corners {
            vertices.push(MeshVertex::new(
                [corner[0] * half, corner[1] * half, corner[2] * half],
                normal,
                [0.0, 0.0],
            ));
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Mesh::new(vertices, indices)
}

/// State that must survive between frames (the point of the app owning one
/// renderer: textures and particles are created once, not per frame).
struct Demo {
    mesh: Mesh,
    cube_texture: Texture,
    particle_texture: Texture,
    particles: ParticleSystem,
}

impl Demo {
    fn new() -> Self {
        let mut particles = ParticleSystem::new(256);
        particles.gravity = [0.0, 40.0];
        Self {
            mesh: cube_mesh(1.0),
            cube_texture: Texture::solid(4, 4, [200, 120, 60, 255]),
            particle_texture: Texture::solid(2, 2, [255, 255, 255, 255]),
            particles,
        }
    }
}

fn draw(demo: &mut Demo, frame: &mut Frame<'_>) -> Result<(), String> {
    let (w, h) = (frame.software.width(), frame.software.height());
    let t = frame.elapsed;
    frame.software.clear([18, 20, 34, 255]);
    let camera = Camera3D::perspective(
        [3.2, 2.4, 4.2],
        [0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        std::f32::consts::FRAC_PI_4,
        w as f32 / h as f32,
        0.1,
        100.0,
    );
    let draw = MeshDraw {
        model: Mat4::from_rotation_y(t) * Mat4::from_rotation_x(t * 0.7),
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
    frame.software.draw_mesh(
        &demo.mesh,
        &camera,
        &MeshDraw {
            texture: Some(&demo.cube_texture),
            ..draw
        },
    );
    // 2D overlay: a moving particle burst alongside the 3D mesh.
    demo.particles.update(frame.dt);
    for i in 0..8 {
        let angle = i as f32 * 0.79 + t;
        demo.particles.emit(Particle {
            position: [w as f32 * 0.5, h as f32 * 0.4],
            velocity: [angle.cos() * 120.0, angle.sin() * 120.0 - 60.0],
            life: 0.9,
            max_life: 0.9,
            size: 4.0,
            color: [1.0, 0.7, 0.25, 0.9],
        });
    }
    frame
        .software
        .draw_particles(&demo.particles, &demo.particle_texture);
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = ferrum_app::parse_target_frames();
    let config = AppConfig::new("Ferrum Software Renderer (GDI, no GPU)", 640, 480)
        .with_software_renderer()
        .with_frames(frames);
    let mut demo = Demo::new();
    let summary = App::new(config, move |frame| draw(&mut demo, frame)).run()?;
    if let Some(summary) = summary {
        println!(
            "demo-software-window: OK frames={} renderer={:?} cpu_ms_avg={:.2}",
            summary.frames, summary.renderer, summary.metrics.cpu_ms_avg
        );
    }
    Ok(())
}
