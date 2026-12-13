//! simple-2d — самая простая 2D-демка на Ferrum Engine.
//!
//! Что показывает (Level 3, поверх публичного Core):
//! - окно (winit через `ferrum-window`), backend через `ferrum-runtime`
//!   (env `FERRUM_GAME_BACKEND=dx12|dx11|null`, по умолчанию DX12 → DX11 →
//!   null) с текстурированным pipeline (facade ABI 3);
//! - две процедурные текстуры (шахматка и градиент), загруженные через
//!   `create_texture_2d`;
//! - CPU-батчинг спрайтов из `ferrum-render` (`SpriteBatch` →
//!   `SpriteRenderer`): спрайты группируются по текстуре, каждый кадр —
//!   по одному indexed draw на текстуру;
//! - анимированные спрайты (движение по Лиссажу, вращение, кольцо мелких
//!   спрайтов), UV-подпрямоугольники и тинты;
//! - resize окна → `resize_surface` фасада.
//!
//! Запуск: `cargo run --manifest-path games/simple-2d/Cargo.toml`
//! Автопрогон для проверки: `--frames=120` (выйти после N кадров с ОК).

use std::time::{Duration, Instant};

use ferrum_facade::*;
use ferrum_render::{Sprite, SpriteBatch, SpriteRenderer};
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

fn preferred_kinds() -> Vec<u32> {
    match std::env::var("FERRUM_GAME_BACKEND").as_deref() {
        Ok("dx12") => vec![KIND_DX12],
        Ok("dx11") => vec![KIND_DX11],
        Ok("null") => vec![KIND_NULL],
        // Explicitly requested backend is never silently swapped for null.
        _ => {
            #[cfg(windows)]
            {
                vec![KIND_DX12, KIND_DX11, KIND_NULL]
            }
            #[cfg(not(windows))]
            {
                vec![KIND_NULL]
            }
        }
    }
}

/// 64×64 шахматка с пурпурной рамкой — хорошо видно flip/UV-ошибки.
fn checker_rgba() -> Vec<u8> {
    let (w, h) = (64u32, 64u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let border = x < 2 || y < 2 || x >= w - 2 || y >= h - 2;
            let cell = ((x / 8) + (y / 8)) % 2 == 0;
            let (r, g, b) = if border {
                (255, 0, 255)
            } else if cell {
                (240, 240, 240)
            } else {
                (30, 30, 60)
            };
            px.extend_from_slice(&[r, g, b, 255]);
        }
    }
    px
}

/// 32×32 RGB-градиент.
fn gradient_rgba() -> Vec<u8> {
    let (w, h) = (32u32, 32u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, 128, 255]);
        }
    }
    px
}

struct App {
    window: Option<Window>,
    backend: Option<LoadedBackend>,
    surface: u64,
    renderer: Option<SpriteRenderer>,
    checker: u64,
    gradient: u64,
    viewport_w: f32,
    viewport_h: f32,
    frames_done: u32,
    target_frames: u32,
    last_draws: usize,
    started: Instant,
    user_quit: bool,
    failure: Option<String>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("simple-2d: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    fn setup(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        if info.width > 0 && info.height > 0 {
            self.viewport_w = info.width as f32;
            self.viewport_h = info.height as f32;
        }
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
        dirs.push("games/simple-2d/../../target/debug".into());
        let selection = match select_backend(&dirs, &preferred_kinds()) {
            Ok(s) => s,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, format!("backend selection failed: {e}"));
                return;
            }
        };
        self.backend = Some(selection.backend);
        eprintln!(
            "backend: {} (kind {})",
            self.backend.as_ref().unwrap().info().kind,
            kind_name(self.backend.as_ref().unwrap().info().kind)
        );

        let setup_result: Result<(), String> = (|| {
            let backend = self.backend.as_ref().unwrap();
            let surface = backend
                .create_surface(&info.to_surface_desc())
                .map_err(|e| format!("create_surface failed: {e:?}"))?;
            self.surface = surface;

            let checker_px = checker_rgba();
            let checker = backend
                .create_texture_2d(
                    &TextureDesc {
                        width: 64,
                        height: 64,
                        format: TEXFMT_RGBA8_SRGB,
                        mip_levels: 1,
                    },
                    &checker_px,
                )
                .map_err(|e| format!("create checker texture failed: {e:?}"))?;
            self.checker = checker;

            let gradient_px = gradient_rgba();
            let gradient = backend
                .create_texture_2d(
                    &TextureDesc {
                        width: 32,
                        height: 32,
                        format: TEXFMT_RGBA8_SRGB,
                        mip_levels: 1,
                    },
                    &gradient_px,
                )
                .map_err(|e| format!("create gradient texture failed: {e:?}"))?;
            self.gradient = gradient;

            let renderer = SpriteRenderer::new(backend, 256)
                .map_err(|e| format!("SpriteRenderer::new failed: {e:?}"))?;
            self.renderer = Some(renderer);
            Ok(())
        })();
        self.window = Some(window);
        if let Err(message) = setup_result {
            self.fail(event_loop, message);
        }
    }

    fn build_batch(&self, t: f32) -> SpriteBatch {
        let (vw, vh) = (self.viewport_w, self.viewport_h);
        let mut batch = SpriteBatch::new();
        // Фон — вся шахматка, приглушённая тинтом.
        batch.push(
            self.checker,
            Sprite::new(0.0, 0.0, vw, vh).with_color([0.35, 0.4, 0.65, 1.0]),
        );
        // Чередование текстур A/B/A специально: батчер сгруппирует их в
        // два draw call (порядок внутри группы сохраняется).
        let orbit_r = (vw.min(vh) * 0.32).max(24.0);
        for i in 0..8 {
            let a = t * 0.9 + i as f32 * (std::f32::consts::TAU / 8.0);
            let cx = vw * 0.5 + orbit_r * a.cos();
            let cy = vh * 0.5 + orbit_r * 0.7 * a.sin();
            batch.push(
                self.gradient,
                Sprite::new(cx - 16.0, cy - 16.0, 32.0, 32.0)
                    .with_rotation(a * 1.7)
                    .with_color([1.0, 1.0, 1.0, 0.9]),
            );
            if i % 2 == 0 {
                batch.push(
                    self.checker,
                    Sprite::new(cx - 10.0, cy - 10.0, 20.0, 20.0)
                        .with_uv(0.0, 0.0, 0.25, 0.25)
                        .with_rotation(-a),
                );
            }
        }
        // Главный спрайт: движение по Лиссажу + вращение.
        let cx = vw * 0.5 + (vw * 0.28) * (t * 0.7).sin();
        let cy = vh * 0.5 + (vh * 0.22) * (t * 1.3 + 1.0).sin();
        batch.push(
            self.checker,
            Sprite::new(cx - 64.0, cy - 64.0, 128.0, 128.0).with_rotation(t * 1.2),
        );
        batch
    }

    fn draw_frame(&mut self, event_loop: &ActiveEventLoop) {
        let t = self.started.elapsed().as_secs_f32();
        let batch = self.build_batch(t);
        let surface = self.surface;
        let (viewport_w, viewport_h) = (self.viewport_w, self.viewport_h);
        let (Some(backend), Some(renderer)) = (&self.backend, &mut self.renderer) else {
            return;
        };
        let frame = (|| -> Result<usize, FacadeError> {
            backend.begin_frame(surface)?;
            backend.clear(surface, [0.05, 0.05, 0.1, 1.0])?;
            let calls = renderer.draw(backend, surface, viewport_w, viewport_h, &batch)?;
            backend.end_frame(surface)?;
            Ok(calls)
        })();
        match frame {
            Ok(calls) => {
                self.last_draws = calls;
                self.frames_done += 1;
                if self.target_frames > 0 && self.frames_done >= self.target_frames {
                    self.print_summary();
                    event_loop.exit();
                }
            }
            Err(e) => self.fail(event_loop, format!("render failed: {e:?}")),
        }
    }

    fn print_summary(&self) {
        let (kind_name_str, stats_line) = match &self.backend {
            Some(b) => (
                kind_name(b.info().kind).to_string(),
                b.stats()
                    .map(|s| {
                        format!(
                            "draw_calls={} vertices={}",
                            s.draw_calls, s.vertices_drawn
                        )
                    })
                    .unwrap_or_else(|_| "stats=n/a".into()),
            ),
            None => ("none".into(), "stats=n/a".into()),
        };
        println!(
            "simple-2d: OK frames={} backend={} {} draws_last_frame={}",
            self.frames_done, kind_name_str, stats_line, self.last_draws
        );
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("Ferrum simple-2d — textured sprites (Esc quit)")
            .with_inner_size(PhysicalSize::new(800, 600));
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
            WindowEvent::CloseRequested => {
                self.user_quit = true;
                event_loop.exit();
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                if key.state == ElementState::Pressed
                    && matches!(key.physical_key, PhysicalKey::Code(KeyCode::Escape))
                {
                    self.user_quit = true;
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.viewport_w = size.width as f32;
                    self.viewport_h = size.height as f32;
                    if self.surface != 0 {
                        if let Some(backend) = &self.backend {
                            if let Err(e) =
                                backend.resize_surface(self.surface, size.width, size.height)
                            {
                                eprintln!("simple-2d: resize_surface failed: {e:?}");
                            }
                        }
                    }
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.draw_frame(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.target_frames > 0 && self.started.elapsed() > Duration::from_secs(30) {
            // Страховочный таймаут только для автопрогонов --frames.
            eprintln!("simple-2d: FAIL: timeout");
            if self.failure.is_none() {
                self.failure = Some("timeout".into());
            }
            event_loop.exit();
            return;
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

fn parse_target_frames() -> u32 {
    if let Ok(v) = std::env::var("FERRUM_GAME_FRAMES") {
        if let Ok(n) = v.parse() {
            return n;
        }
    }
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("--frames=") {
            if let Ok(n) = v.parse() {
                return n;
            }
        }
    }
    0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target_frames = parse_target_frames();
    let event_loop = EventLoop::new()?;
    let mut app = App {
        window: None,
        backend: None,
        surface: 0,
        renderer: None,
        checker: 0,
        gradient: 0,
        viewport_w: 800.0,
        viewport_h: 600.0,
        frames_done: 0,
        target_frames,
        last_draws: 0,
        started: Instant::now(),
        user_quit: false,
        failure: None,
    };
    event_loop.run_app(&mut app)?;
    if let Some(failure) = &app.failure {
        return Err(failure.clone().into());
    }
    if app.target_frames > 0 && app.frames_done < app.target_frames && !app.user_quit {
        return Err(format!(
            "event loop ended after {} of {} frames",
            app.frames_done, app.target_frames
        )
        .into());
    }
    Ok(())
}
