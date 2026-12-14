//! ferrum-demo-quad - minimal GPU repro: one full-screen textured quad.
//!
//! Opens a winit window, loads a backend (DX11 by default; override with
//! `FERRUM_QUAD_BACKEND=dx11|dx12|null`), uploads a checkerboard texture and
//! draws a full-screen quad through the engine's own sprite path
//! (`SpriteBatch` + `SpriteRenderer`). It never draws a second frame on top,
//! so the window shows exactly what the GPU produced - the smallest case of
//! the "software frame presented through a GPU backend" look.
//!
//! Run: cargo run -p ferrum-example-headless --bin ferrum-demo-quad
//! Optional: `FERRUM_QUAD_FRAMES=N` (default 120).

use std::time::{Duration, Instant};

use ferrum_facade::*;
use ferrum_render::{Sprite, SpriteBatch, SpriteRenderer};
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;

fn preferred_kinds() -> Vec<u32> {
    match std::env::var("FERRUM_QUAD_BACKEND").as_deref() {
        Ok("dx12") => vec![KIND_DX12],
        Ok("null") => vec![KIND_NULL],
        _ => vec![KIND_DX11],
    }
}

/// Checkerboard RGBA texture, 64x64, 8-pixel cells.
fn checker() -> Vec<u8> {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let on = (x / 8 + y / 8) % 2 == 0;
            let c = if on { 230u8 } else { 40 };
            rgba.extend_from_slice(&[c, c / 2, 255 - c, 255]);
        }
    }
    rgba
}

struct App {
    window: Option<Window>,
    backend: Option<LoadedBackend>,
    surface: u64,
    sprite_renderer: Option<SpriteRenderer>,
    texture: u64,
    batch: SpriteBatch,
    frames_done: u32,
    target_frames: u32,
    started: Instant,
    failure: Option<String>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("ferrum-demo-quad: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    fn setup(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        eprintln!(
            "window: {}x{} native_kind={}",
            info.width, info.height, info.native_kind
        );
        if info.native_kind == 0 || info.window_handle == 0 {
            self.window = Some(window);
            self.fail(event_loop, "window has no native handle".into());
            return;
        }
        let mut dirs = ferrum_runtime::default_search_dirs();
        if let Ok(dir) = std::env::var("FERRUM_BACKEND_DIR") {
            dirs.push(dir.into());
        }
        dirs.push("target/debug".into());
        dirs.push("../../target/debug".into());
        let backend = match select_backend(&dirs, &preferred_kinds()) {
            Ok(s) => s.backend,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, format!("backend selection failed: {e}"));
                return;
            }
        };
        let surface = match backend.create_surface(&info.to_surface_desc()) {
            Ok(s) => s,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_surface failed: {e:?}"));
                return;
            }
        };
        let desc = TextureDesc {
            width: 64,
            height: 64,
            format: TEXFMT_RGBA8_UNORM,
            mip_levels: 1,
        };
        let texture = match backend.create_texture_2d(&desc, &checker()) {
            Ok(t) => t,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_texture_2d failed: {e:?}"));
                return;
            }
        };
        let sprite_renderer = match SpriteRenderer::new(&backend, 1) {
            Ok(r) => r,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("SpriteRenderer failed: {e:?}"));
                return;
            }
        };
        self.batch
            .push(texture, Sprite::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32));
        self.texture = texture;
        self.sprite_renderer = Some(sprite_renderer);
        self.surface = surface;
        self.backend = Some(backend);
        self.window = Some(window);
    }

    fn render_frame(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(backend), Some(sprite_renderer)) = (&self.backend, &mut self.sprite_renderer)
        else {
            return;
        };
        let frame = (|| -> Result<(), FacadeError> {
            backend.begin_frame(self.surface)?;
            backend.clear(self.surface, [0.0, 0.0, 0.0, 1.0])?;
            sprite_renderer.draw(
                backend,
                self.surface,
                WIDTH as f32,
                HEIGHT as f32,
                &self.batch,
            )?;
            backend.end_frame(self.surface)?;
            Ok(())
        })();
        if let Err(e) = frame {
            self.fail(event_loop, format!("render failed: {e:?}"));
            return;
        }
        self.frames_done += 1;
        if self.frames_done >= self.target_frames
            || self.started.elapsed() > Duration::from_secs(60)
        {
            event_loop.exit();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("ferrum-demo-quad (textured quad)")
            .with_inner_size(PhysicalSize::new(WIDTH, HEIGHT));
        match event_loop.create_window(attrs) {
            Ok(window) => self.setup(event_loop, window),
            Err(e) => self.fail(event_loop, format!("create_window failed: {e}")),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.render_frame(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target_frames = std::env::var("FERRUM_QUAD_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let mut app = App {
        window: None,
        backend: None,
        surface: 0,
        sprite_renderer: None,
        texture: 0,
        batch: SpriteBatch::new(),
        frames_done: 0,
        target_frames,
        started: Instant::now(),
        failure: None,
    };
    let event_loop = EventLoop::new()?;
    event_loop.run_app(&mut app)?;
    if let Some(failure) = app.failure {
        return Err(failure.into());
    }
    println!("ferrum-demo-quad: OK frames={}", app.frames_done);
    Ok(())
}
