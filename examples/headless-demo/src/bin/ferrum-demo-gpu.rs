//! ferrum-demo-gpu — REAL windowed GPU frame verification (manual/local).
//!
//! Opens a winit window, loads a backend through `ferrum-runtime`
//! (preference: DX11 → Vulkan → OpenGL → null; override with
//! `FERRUM_GPU_BACKEND=dx11|vulkan|opengl|null`), creates a surface
//! from the live HWND/native handle, renders `FERRUM_GPU_FRAMES`
//! (default 30) frames of a triangle, prints backend stats and exits.
//! Exit code is non-zero unless all frames presented through the
//! backend without error.
//!
//! Prereqs: build backend cdylibs first, e.g.
//!   cargo build -p ferrum-backend-dx11 -p ferrum-backend-vulkan -p ferrum-backend-null
//! then `cargo run -p ferrum-example-headless --bin ferrum-demo-gpu`.
//! Backend search dirs: $FERRUM_BACKEND_DIR, target/debug, ../../target/debug.
//! This demo is intentionally NOT part of CI (runners have no display/GPU).

use std::time::{Duration, Instant};

use ferrum_facade::*;
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

fn bytemuck_cast(values: &[f32]) -> &[u8] {
    // SAFETY: [f32] в памяти — валидные байты той же длины, жизнь входа — на время вызова.
    unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
    }
}

fn dynamic_enabled() -> bool {
    std::env::var("FERRUM_GPU_DYNAMIC").as_deref() == Ok("1")
}

fn moving_scene(t: f32) -> [f32; 24] {
    let (s, c) = t.sin_cos();
    ferrum_render::dynamic::Scene {
        lamp: [1.53 * c, 0.74 * s, 1.18, 1.78],
        objects: [
            [-0.38, 0.12 * c, 0.38, 0.33],
            [0.36 + 0.14 * s, -0.08, 0.54, 0.25],
        ],
    }
    .vertices()
    .expect("demo coordinates stay within the light volume")
}

fn relief_enabled() -> bool {
    if dynamic_enabled() {
        return true;
    }
    std::env::var("FERRUM_GPU_RELIEF").as_deref() == Ok("1")
}

fn bind_relief(backend: &LoadedBackend) -> Result<(), FacadeError> {
    let mut heights = Vec::with_capacity(128 * 128);
    for y in 0..128u32 {
        for x in 0..128u32 {
            let col = (x + 32 * ((y / 32) % 2)) % 64;
            let row = y % 32;
            let edge = col.min(63 - col).min(row.min(31 - row));
            let grain = (x * 31 + y * 19 + x * y) % 13;
            heights.push((edge.min(4) * 60 + grain) as u8);
        }
    }
    let map = ferrum_render::relief::bake(128, 128, &heights, 5.0).unwrap();
    let texture = backend.create_texture_2d(
        &TextureDesc {
            width: 128,
            height: 128,
            format: TEXFMT_RGBA8_UNORM,
            mip_levels: 1,
        },
        &map,
    )?;
    let sampler = backend.create_sampler(&SamplerDesc {
        filter: FILTER_LINEAR,
        address: ADDR_WRAP,
        reserved: [0; 2],
    })?;
    backend.bind_texture(texture, sampler)
}

fn preferred_kinds() -> Vec<u32> {
    if relief_enabled() {
        return vec![KIND_DX11];
    }
    match std::env::var("FERRUM_GPU_BACKEND").as_deref() {
        Ok("vulkan") => vec![KIND_VULKAN],
        Ok("opengl") => vec![KIND_OPENGL],
        Ok("dx11") => vec![KIND_DX11],
        Ok("dx12") => vec![KIND_DX12],
        Ok("null") => vec![KIND_NULL],
        _ => vec![KIND_DX11, KIND_VULKAN, KIND_OPENGL, KIND_NULL],
    }
}

struct App {
    window: Option<Window>,
    backend: Option<LoadedBackend>,
    surface: u64,
    motion: Option<(u64, [f32; 24])>,
    target_frames: u32,
    frames_done: u32,
    started: Instant,
    failure: Option<String>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("ferrum-demo-gpu: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    fn setup(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        eprintln!(
            "window: native_kind={} {}x{} handles=({:#x},{:#x})",
            info.native_kind, info.width, info.height, info.window_handle, info.display_handle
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
        let kinds = preferred_kinds();
        let selection = match select_backend(&dirs, &kinds) {
            Ok(s) => s,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, format!("backend selection failed: {e}"));
                return;
            }
        };
        let backend = selection.backend;
        eprintln!(
            "backend: {} (kind {})",
            backend.info().kind,
            kind_name(backend.info().kind)
        );
        let desc = info.to_surface_desc();
        let surface = match backend.create_surface(&desc) {
            Ok(s) => s,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_surface failed: {e:?}"));
                return;
            }
        };
        let buffer = match backend.create_buffer(&BufferDesc {
            size: 4096,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        }) {
            Ok(b) => b,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_buffer failed: {e:?}"));
                return;
            }
        };
        let triangle: [f32; 6] = [-0.5, -0.5, 0.5, -0.5, 0.0, 0.5];
        // Oversized triangle covers the viewport without a diagonal seam.
        #[rustfmt::skip]
        let wall: [f32; 24] = [
            -1.0,  1.0,  0.0, 0.0, 0.52, 0.22, 0.11, 0.65,
             3.0,  1.0, 12.0, 0.0, 0.52, 0.22, 0.11, 0.65,
            -1.0, -3.0,  0.0, 8.0, 0.52, 0.22, 0.11, 0.65,
        ];
        let relief = relief_enabled();
        let initial = moving_scene(0.0);
        let bytes = if dynamic_enabled() {
            self.motion = Some((buffer, initial));
            bytemuck_cast(&initial)
        } else if relief {
            bytemuck_cast(&wall)
        } else {
            bytemuck_cast(&triangle)
        };
        // SAFETY: bytes живёт дольше вызова, буфер создан выше через runtime.
        let upload_code = unsafe {
            (backend.vtable().buffer_upload)(buffer, bytes.as_ptr(), 0, bytes.len() as u64)
        };
        if upload_code != ERR_OK {
            self.backend = Some(backend);
            self.window = Some(window);
            self.fail(
                event_loop,
                format!("buffer_upload failed: code {upload_code}"),
            );
            return;
        }
        let pipeline_desc = if relief {
            if backend.info().kind != KIND_DX11 {
                self.fail(event_loop, "relief requires DX11".into());
                return;
            }
            if let Err(e) = bind_relief(&backend) {
                self.fail(event_loop, format!("relief texture failed: {e:?}"));
                return;
            }
            if self.motion.is_some() {
                ferrum_render::dynamic::pipeline()
            } else {
                ferrum_render::relief::pipeline()
            }
        } else {
            PipelineDesc::default()
        };
        let mut pipeline = 0u64;
        // SAFETY: desc живёт дольше вызова, out указывает на инициализированный слот.
        let code = unsafe { (backend.vtable().create_pipeline)(&pipeline_desc, &mut pipeline) };
        if code != ERR_OK {
            self.backend = Some(backend);
            self.window = Some(window);
            self.fail(event_loop, format!("create_pipeline failed: code {code}"));
            return;
        }
        if let Err(e) = backend
            .bind_pipeline(pipeline)
            .and_then(|_| backend.bind_vertex_buffer(buffer))
        {
            self.backend = Some(backend);
            self.window = Some(window);
            self.fail(event_loop, format!("bind failed: {e:?}"));
            return;
        }
        eprintln!("GPU surface {surface} ready (pipeline {pipeline}, buffer {buffer})");
        self.surface = surface;
        self.backend = Some(backend);
        self.window = Some(window);
    }

    fn render_frame(&mut self, event_loop: &ActiveEventLoop) {
        let Some(backend) = &self.backend else { return };
        if self.surface == 0 {
            return;
        }
        if let Some((buffer, last)) = &mut self.motion {
            let next = moving_scene(self.started.elapsed().as_secs_f32() * 1.4);
            if next != *last {
                let bytes = bytemuck_cast(&next);
                // SAFETY: next owns a full triangle until the synchronous upload returns.
                let rc = unsafe {
                    (backend.vtable().buffer_upload)(*buffer, bytes.as_ptr(), 0, bytes.len() as u64)
                };
                if rc != ERR_OK {
                    self.fail(event_loop, format!("dynamic upload failed: {rc}"));
                    return;
                }
                *last = next;
            }
        }
        let frame = (|| -> Result<(), FacadeError> {
            backend.begin_frame(self.surface)?;
            backend.clear(self.surface, [0.05, 0.1, 0.2, 1.0])?;
            backend.draw_arrays(self.surface, 0, 3)?;
            backend.end_frame(self.surface)?;
            Ok(())
        })();
        if let Err(e) = frame {
            self.fail(
                event_loop,
                format!("render frame {} failed: {e:?}", self.frames_done),
            );
            return;
        }
        self.frames_done += 1;
        if self.frames_done >= self.target_frames {
            match backend.stats() {
                Ok(stats) => {
                    println!(
                        "demo-gpu: OK backend={} frames={} draw_calls={} vertices={}",
                        kind_name(backend.info().kind),
                        stats.frames,
                        stats.draw_calls,
                        stats.vertices_drawn
                    );
                }
                Err(e) => {
                    println!(
                        "demo-gpu: OK frames_rendered={} (stats unavailable: {e:?})",
                        self.frames_done
                    );
                }
            }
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
            .with_title("ferrum-demo-gpu")
            .with_inner_size(if dynamic_enabled() {
                PhysicalSize::new(1366, 768)
            } else {
                PhysicalSize::new(640, 480)
            });
        match event_loop.create_window(attrs) {
            Ok(window) => self.setup(event_loop, window),
            Err(e) => self.fail(event_loop, format!("create_window failed: {e}")),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::RedrawRequested => self.render_frame(event_loop),
            WindowEvent::CloseRequested => {
                if self.frames_done < self.target_frames && self.failure.is_none() {
                    self.failure = Some("window closed before all frames rendered".into());
                }
                event_loop.exit();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.started.elapsed() > Duration::from_secs(20) && self.frames_done < self.target_frames
        {
            self.fail(
                event_loop,
                format!(
                    "timeout after 20s with {}/{} frames",
                    self.frames_done, self.target_frames
                ),
            );
            return;
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target_frames: u32 = std::env::var("FERRUM_GPU_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30)
        .max(1);
    let event_loop = EventLoop::new()?;
    let mut app = App {
        window: None,
        backend: None,
        surface: 0,
        motion: None,
        target_frames,
        frames_done: 0,
        started: Instant::now(),
        failure: None,
    };
    event_loop.run_app(&mut app)?;
    if let Some(failure) = &app.failure {
        return Err(failure.clone().into());
    }
    if app.frames_done < target_frames {
        return Err(format!(
            "only {} of {} frames rendered",
            app.frames_done, target_frames
        )
        .into());
    }
    Ok(())
}
