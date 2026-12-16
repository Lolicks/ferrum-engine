//! High-level application runtime (Level 1): the reusable window +
//! backend + surface lifecycle every Ferrum game otherwise re-implements.
//!
//! - [`AppConfig`]: title, size, renderer choice, backend preference,
//!   frame limit.
//! - [`Frame`]: per-frame context handed to the user callback (backend,
//!   surface, viewport, delta time, frame index, software renderer).
//! - [`App::run`]: windowed run (winit event loop), or a backend-only
//!   loop when `AppConfig.headless` is set (CI, servers, tests).
//! - [`App::run_headless`]: always headless, handy for integration tests.
//!
//! Two renderer modes, one game API:
//! - [`RendererChoice::Gpu`] (default): a dynamically loaded backend draws.
//! - [`RendererChoice::Software`]: no GPU backend is required. The CPU
//!   [`SoftwareRenderer`] owns the frame; a windowed run opens a normal
//!   window without loading any graphics backend and presents the
//!   framebuffer through GDI ([`gdi::GdiPresenter`], Windows-only, no
//!   DirectX/Vulkan/OpenGL). The renderer is created once per run and
//!   resized only when the viewport really changes.
//!
//! The application owns resource lifetime: one software renderer for the
//! whole run (resized only when the viewport really changes, so its
//! framebuffer, texture and mip caches survive between frames), backend
//! selection by preference, surface creation, resize handling, redraw
//! scheduling, optional frame limiting with an exit summary, and error
//! propagation to the caller. Games only implement their per-frame drawing.
//!
//! Every [`Frame`] also carries the frame's [`InputState`]
//! (`Frame::input`) fed from window events (keys, mouse, wheel, focus
//! loss).

use std::time::{Duration, Instant};

pub mod gdi;
pub mod present;

use ferrum_facade::{FacadeError, KIND_DX11, KIND_DX12, KIND_NULL, SurfaceDesc};
use ferrum_input::{InputMap, InputState};
use ferrum_render::SoftwareRenderer;
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use gdi::GdiPresenter;
use present::{GpuPresenter, Presenter};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowAttributes, WindowId};

/// Renderer the game asks for. Explicit: the app never silently switches
/// between CPU and GPU rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RendererChoice {
    /// Pick from what is available: the software frame is presented through
    /// the GPU backend when one is configured, otherwise through GDI (or
    /// the plain GPU path when the game draws through `Frame::backend`).
    #[default]
    Auto,
    /// Dynamically loaded GPU backend (DX11/DX12/... or null headless).
    Gpu,
    /// CPU software renderer; works without any GPU backend.
    Software,
}

/// Effective renderer after applying `FERRUM_GAME_BACKEND` on top of the
/// configured choice (env wins; unknown values were rejected earlier).
fn effective_renderer(
    configured: RendererChoice,
    from_env: Option<RendererChoice>,
) -> RendererChoice {
    from_env.unwrap_or(configured)
}

/// Backend preference: tried in order until one loads.
///
/// `FERRUM_GAME_BACKEND` accepts `dx12`, `dx11`, `null` (GPU modes) and
/// `software` (CPU renderer, no backend needed). An unknown value yields
/// an empty preference list, so backend selection fails with `NoBackend`
/// and the attempted kinds (a clear error, never a silent null fallback);
/// [`renderer_from_env`] reports it as an error too.
pub fn preferred_kinds() -> Vec<u32> {
    match std::env::var("FERRUM_GAME_BACKEND") {
        Ok(value) => kinds_for_backend_value(&value),
        Err(_) => default_kinds(),
    }
}

/// Backend kinds for one `FERRUM_GAME_BACKEND` value (pure, testable).
fn kinds_for_backend_value(value: &str) -> Vec<u32> {
    match value {
        "dx12" => vec![KIND_DX12],
        "dx11" => vec![KIND_DX11],
        // Explicit "no backend" for CPU rendering.
        "null" | "software" => vec![KIND_NULL],
        _ => Vec::new(),
    }
}

fn default_kinds() -> Vec<u32> {
    #[cfg(windows)]
    {
        vec![KIND_DX12, KIND_DX11, KIND_NULL]
    }
    #[cfg(not(windows))]
    {
        vec![KIND_NULL]
    }
}

/// Renderer choice requested through `FERRUM_GAME_BACKEND` (explicit
/// values only; the automatic default is GPU).
pub fn renderer_from_env() -> Result<Option<RendererChoice>, String> {
    match std::env::var("FERRUM_GAME_BACKEND") {
        Ok(value) => renderer_for_backend_value(&value),
        Err(_) => Ok(None),
    }
}

fn renderer_for_backend_value(value: &str) -> Result<Option<RendererChoice>, String> {
    match value {
        "software" => Ok(Some(RendererChoice::Software)),
        "dx12" | "dx11" | "null" => Ok(Some(RendererChoice::Gpu)),
        other => Err(format!(
            "FERRUM_GAME_BACKEND='{other}' is not a renderer: use dx12|dx11|null|software"
        )),
    }
}

/// Clamp a render scale into the supported range (NaN/inf -> 1.0).
pub fn clamp_render_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.25, 1.0)
    } else {
        1.0
    }
}

/// Parse a render-scale value (`FERRUM_RENDER_SCALE`, builder config):
/// finite floats only, clamped to `0.25..=1.0` via [`clamp_render_scale`].
pub fn parse_render_scale(value: &str) -> Option<f32> {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(clamp_render_scale)
}

/// Render scale requested through `FERRUM_RENDER_SCALE` (wins over
/// [`AppConfig::render_scale`], like the backend env var wins over
/// the configured renderer). Invalid values are ignored (None).
pub fn render_scale_from_env() -> Option<f32> {
    std::env::var("FERRUM_RENDER_SCALE")
        .ok()
        .and_then(|v| parse_render_scale(&v))
}

/// Internal software-framebuffer size for a surface size and scale:
/// the weak-laptop lever — render less, present scaled up.
pub fn scaled_size(width: u32, height: u32, scale: f32) -> (u32, u32) {
    let s = clamp_render_scale(scale);
    (
        ((width as f32 * s).round() as u32).max(1),
        ((height as f32 * s).round() as u32).max(1),
    )
}

/// Parse `--frames=N` or `FERRUM_GAME_FRAMES` (0 = unlimited).
pub fn parse_target_frames() -> u32 {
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

/// App configuration.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    /// CPU or GPU rendering (see [`RendererChoice`]).
    pub renderer: RendererChoice,
    /// Backend kinds in preference order; empty = [`preferred_kinds`].
    pub backends: Vec<u32>,
    /// Extra directories searched for backend libraries.
    pub backend_dirs: Vec<std::path::PathBuf>,
    /// Exit after this many frames (0 = run until the window closes).
    pub target_frames: u32,
    /// Run without a window (backend only); used by CI and servers.
    pub headless: bool,
    /// Hard timeout for frame-limited runs (guards CI hangs).
    pub timeout: Duration,
    /// Fixed simulation step in seconds; <= 0 disables fixed steps
    /// (`Frame::fixed_steps` stays 0).
    pub fixed_dt: f32,
    /// Create the window borderless-fullscreen.
    pub fullscreen: bool,
    /// Internal render scale for the software renderer (1.0 = native
    /// resolution). Lower values render fewer pixels and present
    /// scaled up — the main lever on weak hardware. Clamped to
    /// `0.25..=1.0`; `FERRUM_RENDER_SCALE` wins when set.
    pub render_scale: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title: "Ferrum Engine".into(),
            width: 800,
            height: 600,
            renderer: RendererChoice::Auto,
            backends: Vec::new(),
            backend_dirs: Vec::new(),
            target_frames: 0,
            headless: false,
            timeout: Duration::from_secs(30),
            fixed_dt: 0.0,
            fullscreen: false,
            render_scale: 1.0,
        }
    }
}

impl AppConfig {
    pub fn new(title: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            title: title.into(),
            width,
            height,
            ..Self::default()
        }
    }

    pub fn with_frames(mut self, frames: u32) -> Self {
        self.target_frames = frames;
        self
    }

    pub fn headless(mut self) -> Self {
        self.headless = true;
        self
    }

    /// Render with the CPU software renderer (no GPU backend required).
    pub fn with_software_renderer(mut self) -> Self {
        self.renderer = RendererChoice::Software;
        self
    }

    /// Force the GPU renderer (the default `Auto` already picks it when a
    /// backend is available).
    pub fn with_gpu_renderer(mut self) -> Self {
        self.renderer = RendererChoice::Gpu;
        self
    }

    /// Restrict backend selection to one kind (`dx11`, `dx12`, `null`).
    /// Switching renderer is then just this value or the env variable.
    pub fn with_backend_kind(mut self, kind: u32) -> Self {
        self.backends = vec![kind];
        self
    }

    pub fn with_backend_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.backend_dirs.push(dir.into());
        self
    }

    /// Fixed-step simulation: each frame reports whole steps of
    /// `step_secs` seconds in `Frame::fixed_steps`/`Frame::fixed_dt`
    /// (capped per frame to avoid a spiral of death).
    pub fn with_fixed_step(mut self, step_secs: f32) -> Self {
        self.fixed_dt = step_secs;
        self
    }

    /// Create the window borderless-fullscreen.
    pub fn with_fullscreen(mut self, fullscreen: bool) -> Self {
        self.fullscreen = fullscreen;
        self
    }

    /// Internal render scale for the software renderer (clamped to
    /// `0.25..=1.0`): lower values trade sharpness for frame rate on
    /// weak hardware. `FERRUM_RENDER_SCALE` overrides this.
    pub fn with_render_scale(mut self, scale: f32) -> Self {
        self.render_scale = scale;
        self
    }
}

/// Rolling frame metrics (CPU time + backend counters).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameMetrics {
    /// CPU time spent in the frame callback, milliseconds.
    pub cpu_ms: f64,
    /// Exponentially averaged CPU time per frame, milliseconds.
    pub cpu_ms_avg: f64,
    pub draw_calls: u64,
    pub vertices_drawn: u64,
    pub frames: u64,
}

impl FrameMetrics {
    /// Fold one frame sample into the running average (alpha = 1/8).
    pub fn push(&mut self, cpu_ms: f64, draw_calls: u64, vertices_drawn: u64) {
        const ALPHA: f64 = 0.125;
        if self.frames == 0 {
            self.cpu_ms_avg = cpu_ms;
        } else {
            self.cpu_ms_avg += (cpu_ms - self.cpu_ms_avg) * ALPHA;
        }
        self.cpu_ms = cpu_ms;
        self.draw_calls = draw_calls;
        self.vertices_drawn = vertices_drawn;
        self.frames += 1;
    }
}

/// Per-frame context for the user callback.
pub struct Frame<'a> {
    /// GPU backend, when one was selected. In [`RendererChoice::Software`]
    /// mode the game must not draw through it: it is present only to
    /// present the software framebuffer (or is `None` without a backend).
    pub backend: Option<&'a LoadedBackend>,
    /// Backend surface handle (0 without a backend).
    pub surface: u64,
    pub viewport: (u32, u32),
    /// Seconds since the previous frame.
    pub dt: f32,
    /// Seconds since the app started.
    pub elapsed: f32,
    /// Zero-based frame index.
    pub index: u64,
    /// Window scale factor (DPI): logical size * dpi = physical pixels.
    pub dpi: f32,
    /// Metrics from previous frames (updated after the callback).
    pub metrics: FrameMetrics,
    /// CPU software renderer, created once per run and resized only when
    /// the viewport changes: draw here in Software mode (or headless).
    pub software: &'a mut SoftwareRenderer,
    /// Input state for this frame. Key and button edges and wheel deltas
    /// include events received since the previous callback.
    pub input: &'a InputState,
    /// Set when the game draws through the GPU backend this frame; the
    /// app then does not present the software frame on top.
    pub gpu_drawn: &'a mut bool,
    /// Whole fixed simulation steps accumulated for this frame
    /// (0 when fixed stepping is disabled; see `AppConfig::with_fixed_step`).
    pub fixed_steps: u32,
    /// The configured fixed step in seconds (0 when disabled).
    pub fixed_dt: f32,
    cursor_visible: &'a mut Option<bool>,
    cursor_grabbed: &'a mut Option<bool>,
}

impl Frame<'_> {
    /// Begin a GPU frame (no-op without a backend).
    pub fn begin(&mut self) -> Result<(), FacadeError> {
        match self.backend {
            Some(backend) => {
                *self.gpu_drawn = true;
                backend.begin_frame(self.surface)
            }
            None => Ok(()),
        }
    }

    /// Clear the GPU surface (no-op without a backend).
    pub fn clear(&self, color: [f32; 4]) -> Result<(), FacadeError> {
        match self.backend {
            Some(backend) => backend.clear(self.surface, color),
            None => Ok(()),
        }
    }

    /// End/present a GPU frame (no-op without a backend).
    pub fn end(&self) -> Result<(), FacadeError> {
        match self.backend {
            Some(backend) => backend.end_frame(self.surface),
            None => Ok(()),
        }
    }

    /// Hide or show the OS cursor; applied by the app after the
    /// callback (no-op without a window).
    pub fn set_cursor_visible(&mut self, visible: bool) {
        *self.cursor_visible = Some(visible);
    }

    /// Lock (grab) or release the cursor for pointer-lock controls
    /// (FPS cameras); applied by the app after the callback.
    pub fn set_cursor_grabbed(&mut self, grabbed: bool) {
        *self.cursor_grabbed = Some(grabbed);
    }
}

/// Summary printed when a frame-limited run finishes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSummary {
    pub frames: u64,
    pub backend_kind: u32,
    pub renderer: RendererChoice,
    pub elapsed: Duration,
    /// Final rolling metrics (CPU time, draw calls, vertices).
    pub metrics: FrameMetrics,
}

/// Per-frame user callback: draw into [`Frame`] or return an error
/// string (which fails the run).
pub type FrameCallback = dyn FnMut(&mut Frame<'_>) -> Result<(), String> + Send;

/// Fixed-step accumulator (pure logic): converts variable frame
/// dt into whole fixed steps, capped per frame so a long stall
/// cannot spiral into unbounded catch-up work.
#[derive(Debug, Clone, Copy)]
struct FixedAccumulator {
    step: f32,
    acc: f32,
}

impl FixedAccumulator {
    fn new(step: f32) -> Self {
        Self { step, acc: 0.0 }
    }

    fn advance(&mut self, dt: f32) -> u32 {
        if self.step <= 0.0 {
            return 0;
        }
        self.acc += dt.max(0.0);
        let mut steps = 0u32;
        while self.acc >= self.step && steps < 8 {
            self.acc -= self.step;
            steps += 1;
        }
        if steps == 8 {
            self.acc = 0.0;
        }
        steps
    }
}

/// The application runner. `run` consumes it.
pub struct App {
    config: AppConfig,
    on_frame: Box<FrameCallback>,
    window: Option<Window>,
    /// Window presentation of the software frame (GDI or GPU quad).
    presenter: Option<Presenter>,
    backend: Option<LoadedBackend>,
    surface: u64,
    viewport: (u32, u32),
    /// One software renderer per run: its framebuffer, depth buffer,
    /// textures, mip and sampler caches survive between frames.
    software: SoftwareRenderer,
    software_size: (u32, u32),
    frames: u64,
    started: Instant,
    last_frame: Instant,
    failure: Option<String>,
    user_quit: bool,
    summary: Option<RunSummary>,
    metrics: FrameMetrics,
    input: InputState,
    /// Latest window scale factor (DPI), 1.0 until the window reports one.
    dpi: f32,
    /// Whether the game issued any GPU draw this frame (begin/clear/end
    /// through the backend). If not, the software frame is presented.
    gpu_drawn: bool,
    fixed: FixedAccumulator,
    render_scale: f32,
    cursor_visible_req: Option<bool>,
    cursor_grabbed_req: Option<bool>,
}

impl App {
    pub fn new<F>(config: AppConfig, on_frame: F) -> Self
    where
        F: FnMut(&mut Frame<'_>) -> Result<(), String> + Send + 'static,
    {
        let render_scale =
            render_scale_from_env().unwrap_or_else(|| clamp_render_scale(config.render_scale));
        let (sw, sh) = scaled_size(config.width.max(1), config.height.max(1), render_scale);
        let software = SoftwareRenderer::new(sw, sh);
        let fixed = FixedAccumulator::new(config.fixed_dt);
        Self {
            config,
            on_frame: Box::new(on_frame),
            window: None,
            presenter: None,
            backend: None,
            surface: 0,
            viewport: (0, 0),
            software,
            // Уже создан с этим размером: первый кадр не должен ресайзить.
            software_size: (sw, sh),
            frames: 0,
            started: Instant::now(),
            last_frame: Instant::now(),
            failure: None,
            user_quit: false,
            summary: None,
            metrics: FrameMetrics::default(),
            input: InputState::new(InputMap::new()),
            dpi: 1.0,
            gpu_drawn: false,
            fixed,
            render_scale,
            cursor_visible_req: None,
            cursor_grabbed_req: None,
        }
    }

    /// Input state the app feeds from window events; bind actions here
    /// before running.
    pub fn input_mut(&mut self) -> &mut InputState {
        &mut self.input
    }

    /// Last run summary (frame-limited runs).
    pub fn summary(&self) -> Option<&RunSummary> {
        self.summary.as_ref()
    }

    /// The choice in effect: `FERRUM_GAME_BACKEND` (when set) wins over the
    /// configured [`RendererChoice`], so games switch renderers by one value.
    fn effective_renderer(&self) -> RendererChoice {
        let from_env = renderer_from_env().ok().flatten();
        effective_renderer(self.config.renderer, from_env)
    }

    fn software_mode(&self) -> bool {
        self.effective_renderer() == RendererChoice::Software
    }

    /// Run with a window, or headless when configured so.
    pub fn run(mut self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
        if self.config.headless {
            return self.run_headless();
        }
        renderer_from_env()?;
        let event_loop = EventLoop::new()?;
        event_loop.run_app(&mut self)?;
        self.finish()
    }

    /// Run without a window: the null backend drives the frame loop.
    pub fn run_headless(mut self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
        renderer_from_env()?;
        self.config.headless = true;
        self.setup_headless()?;
        let target = self.config.target_frames;
        loop {
            if self.failure.is_some() {
                break;
            }
            self.step()?;
            if target > 0 && self.frames >= target as u64 {
                break;
            }
            if target == 0 && self.frames >= 1 {
                // Headless without a frame limit runs a single frame.
                break;
            }
            if self.started.elapsed() > self.config.timeout {
                return Err("headless run timed out".into());
            }
        }
        self.finish()
    }

    fn finish(mut self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
        let kind = self.backend.as_ref().map(|b| b.info().kind).unwrap_or(0);
        let renderer = match self.effective_renderer() {
            RendererChoice::Auto if self.backend.is_some() => RendererChoice::Gpu,
            renderer => renderer,
        };
        self.summary = Some(RunSummary {
            frames: self.frames,
            backend_kind: kind,
            renderer,
            elapsed: self.started.elapsed(),
            metrics: self.metrics,
        });
        if let Some(failure) = self.failure.take() {
            return Err(failure.into());
        }
        if self.config.target_frames > 0
            && self.frames < self.config.target_frames as u64
            && !self.user_quit
        {
            return Err(format!(
                "event loop ended after {} of {} frames",
                self.frames, self.config.target_frames
            )
            .into());
        }
        Ok(self.summary)
    }

    fn search_dirs(&self) -> Vec<std::path::PathBuf> {
        let mut dirs = ferrum_runtime::default_search_dirs();
        dirs.extend(self.config.backend_dirs.iter().cloned());
        if let Ok(dir) = std::env::var("FERRUM_BACKEND_DIR") {
            dirs.push(dir.into());
        }
        dirs.push("target/debug".into());
        dirs.push("../../target/debug".into());
        dirs
    }

    /// GPU backend selection.
    ///
    /// - Gpu mode: the configured preference (or [`preferred_kinds`]);
    ///   a missing backend is an error.
    /// - Software mode: only an *explicitly configured* backend is loaded
    ///   (to present the framebuffer); without one the app runs fully on
    ///   the CPU with no backend at all.
    fn select(&self) -> Result<Option<LoadedBackend>, String> {
        let kinds: Vec<u32> = if self.config.headless {
            vec![KIND_NULL]
        } else if self.software_mode() {
            if !self.config.backends.is_empty() {
                self.config.backends.clone()
            } else {
                return Ok(None);
            }
        } else if !self.config.backends.is_empty() {
            self.config.backends.clone()
        } else {
            preferred_kinds()
        };
        // Never switch silently: a requested backend that fails to load
        // is a clear error with the selector's reason, not a fallback.
        select_backend(&self.search_dirs(), &kinds)
            .map(|selection| Some(selection.backend))
            .map_err(|e| format!("backend selection failed: {e}"))
    }

    fn setup_headless(&mut self) -> Result<(), String> {
        let backend = self.select()?;
        if let Some(backend) = &backend {
            let desc = SurfaceDesc {
                width: self.config.width,
                height: self.config.height,
                ..Default::default()
            };
            let surface = backend
                .create_surface(&desc)
                .map_err(|e| format!("create_surface failed: {e:?}"))?;
            self.surface = surface;
            if !self.software_mode() {
                let handle = backend.try_clone().map_err(|e| e.to_string())?;
                self.presenter = Some(Presenter::Gpu(GpuPresenter::new(
                    handle,
                    surface,
                    self.config.width,
                    self.config.height,
                )?));
            }
        }
        self.viewport = (self.config.width.max(1), self.config.height.max(1));
        self.backend = backend;
        Ok(())
    }

    fn setup_window(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        self.dpi = window.scale_factor() as f32;
        if info.width > 0 && info.height > 0 {
            self.viewport = (info.width, info.height);
        }
        if info.native_kind == 0 || info.window_handle == 0 {
            self.window = Some(window);
            self.fail(event_loop, "window has no native handle".into());
            return;
        }
        if self.software_mode() && self.config.backends.is_empty() {
            // CPU rendering in a real window: no graphics backend is
            // loaded at all (no hidden GPU dependency); the framebuffer is
            // presented through GDI.
            self.backend = None;
            self.presenter = Some(Presenter::Gdi(GdiPresenter::new(info.window_handle)));
            self.window = Some(window);
            return;
        }
        let backend = match self.select() {
            Ok(b) => b,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, e);
                return;
            }
        };
        if let Some(backend) = &backend {
            match backend.create_surface(&info.to_surface_desc()) {
                Ok(surface) => self.surface = surface,
                Err(e) => {
                    self.window = Some(window);
                    self.fail(event_loop, format!("create_surface failed: {e:?}"));
                    return;
                }
            }
        }
        // With a backend, the software frame is presented through it as a
        // textured full-screen quad whenever the game does not draw through
        // the backend itself (see `step`). The backend is shared: the
        // presenter holds a second load of the same library.
        if let Some(backend) = &backend {
            let (w, h) = (self.viewport.0.max(1), self.viewport.1.max(1));
            let presenter = backend
                .try_clone()
                .map_err(|e| format!("reload backend for presentation failed: {e}"))
                .and_then(|handle| GpuPresenter::new(handle, self.surface, w, h));
            match presenter {
                Ok(gpu) => self.presenter = Some(Presenter::Gpu(gpu)),
                Err(e) => {
                    self.window = Some(window);
                    self.fail(event_loop, e);
                    return;
                }
            }
        }
        self.backend = backend;
        self.window = Some(window);
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("ferrum-app: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    /// Keep the software renderer at the viewport size: resize (which
    /// reuses the framebuffer allocation) only when it really changed.
    fn sync_software_size(&mut self) {
        let size = scaled_size(
            self.viewport.0.max(1),
            self.viewport.1.max(1),
            self.render_scale,
        );
        if size != self.software_size {
            self.software.resize(size.0, size.1);
            self.software_size = size;
        }
    }

    fn step(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        self.sync_software_size();
        self.gpu_drawn = false;
        let fixed_steps = self.fixed.advance(dt);
        let frame_start = Instant::now();
        let backend = self.backend.as_ref();
        let mut frame = Frame {
            backend,
            surface: self.surface,
            viewport: self.viewport,
            dt,
            elapsed: self.started.elapsed().as_secs_f32(),
            index: self.frames,
            dpi: self.dpi,
            metrics: self.metrics,
            software: &mut self.software,
            input: &self.input,
            gpu_drawn: &mut self.gpu_drawn,
            fixed_steps,
            fixed_dt: self.fixed.step,
            cursor_visible: &mut self.cursor_visible_req,
            cursor_grabbed: &mut self.cursor_grabbed_req,
        };
        let result = (self.on_frame)(&mut frame);
        // Consume events only after the callback has seen them. Winit
        // delivers them between redraws, not inside the frame callback.
        self.input.begin_frame();
        result?;
        let visible_req = self.cursor_visible_req.take();
        let grabbed_req = self.cursor_grabbed_req.take();
        if let Some(window) = &self.window {
            if let Some(visible) = visible_req {
                window.set_cursor_visible(visible);
            }
            if let Some(grabbed) = grabbed_req {
                let mode = if grabbed {
                    CursorGrabMode::Locked
                } else {
                    CursorGrabMode::None
                };
                if let Err(e) = window.set_cursor_grab(mode) {
                    eprintln!("ferrum-app: cursor grab failed: {e}");
                }
            }
        }
        // A game that drew through the GPU backend owns the frame; otherwise
        // (a pure software renderer) the app presents the software image.
        if !self.gpu_drawn {
            if let Some(presenter) = &mut self.presenter {
                if let Err(e) = presenter.present(&self.software, self.viewport) {
                    self.failure = Some(format!("present failed: {e}"));
                    return Err(e.into());
                }
            }
        }
        let cpu_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        let (draw_calls, vertices_drawn) = self
            .backend
            .as_ref()
            .and_then(|b| b.stats().ok())
            .map(|s| (s.draw_calls, s.vertices_drawn))
            .unwrap_or((0, 0));
        self.metrics.push(cpu_ms, draw_calls, vertices_drawn);
        self.frames += 1;
        Ok(())
    }

    fn draw(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(e) = self.step() {
            self.fail(event_loop, e.to_string());
            return;
        }
        if self.config.target_frames > 0 && self.frames >= self.config.target_frames as u64 {
            event_loop.exit();
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() || self.backend.is_some() {
            return;
        }
        let mut attrs = WindowAttributes::default()
            .with_title(self.config.title.clone())
            .with_inner_size(PhysicalSize::new(self.config.width, self.config.height));
        if self.config.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        match event_loop.create_window(attrs) {
            Ok(window) => self.setup_window(event_loop, window),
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
            WindowEvent::Resized(size) => {
                // Minimize присылает 0x0: сохраняем последний размер, чтобы
                // restore продолжил с него, а не с нуля.
                if size.width > 0 && size.height > 0 {
                    self.viewport = (size.width, size.height);
                    if self.surface != 0 {
                        if let Some(backend) = &self.backend {
                            if let Err(e) =
                                backend.resize_surface(self.surface, size.width, size.height)
                            {
                                eprintln!("ferrum-app: resize_surface failed: {e:?}");
                            }
                        }
                    }
                }
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.dpi = scale_factor as f32;
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                if let PhysicalKey::Code(code) = key.physical_key {
                    self.input
                        .on_key_event(code, key.state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.input
                    .on_mouse_button(button, state == ElementState::Pressed);
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.input
                    .on_cursor_moved(position.x as f32, position.y as f32);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32, p.y as f32),
                };
                self.input.on_mouse_wheel(dx, dy);
            }
            WindowEvent::Focused(false) => self.input.on_focus_lost(),
            WindowEvent::RedrawRequested => self.draw(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.config.target_frames > 0 && self.started.elapsed() > self.config.timeout {
            eprintln!("ferrum-app: FAIL: timeout");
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

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_input::KeyCode;

    // The null DLL stores frame state and statistics at module scope.
    static NULL_BACKEND_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn frame_consumes_input_edges_and_resets_gpu_draw_flag() {
        let mut app = App::new(AppConfig::new("frame-test", 1, 1), |frame| {
            assert!(!*frame.gpu_drawn);
            assert!(frame.input.key_down(KeyCode::KeyW));
            assert_eq!(
                frame.input.key_just_pressed(KeyCode::KeyW),
                frame.index == 0
            );
            assert_eq!(
                frame.input.mouse_wheel().1,
                if frame.index == 0 { 1.0 } else { 0.0 }
            );
            *frame.gpu_drawn = true;
            Ok(())
        });
        app.input.on_key_event(KeyCode::KeyW, true);
        app.input.on_mouse_wheel(0.0, 1.0);
        app.step().unwrap();
        app.step().unwrap();
    }

    #[test]
    fn fixed_accumulator_steps_caps_and_disabled() {
        let mut acc = FixedAccumulator::new(0.5);
        assert_eq!(acc.advance(0.2), 0);
        assert_eq!(acc.advance(0.4), 1);
        assert_eq!(acc.advance(1.6), 3);
        assert_eq!(acc.advance(100.0), 8);
        assert_eq!(acc.advance(0.0), 0);
        let mut off = FixedAccumulator::new(0.0);
        assert_eq!(off.advance(10.0), 0);
    }

    #[test]
    fn fixed_step_and_fullscreen_config_builders() {
        let config = AppConfig::new("demo", 320, 240)
            .with_fixed_step(0.016)
            .with_fullscreen(true);
        assert_eq!(config.fixed_dt, 0.016);
        assert!(config.fullscreen);
        let default = AppConfig::default();
        assert_eq!(default.fixed_dt, 0.0);
        assert!(!default.fullscreen);
    }

    #[test]
    fn cursor_requests_are_consumed_by_step() {
        let mut app = App::new(AppConfig::new("cursor", 1, 1), |frame| {
            frame.set_cursor_visible(false);
            frame.set_cursor_grabbed(true);
            Ok(())
        });
        app.step().unwrap();
        assert!(app.cursor_visible_req.is_none());
        assert!(app.cursor_grabbed_req.is_none());
    }

    #[test]
    fn render_scale_clamps_parses_and_scales() {
        assert_eq!(clamp_render_scale(0.1), 0.25);
        assert_eq!(clamp_render_scale(2.0), 1.0);
        assert_eq!(clamp_render_scale(f32::NAN), 1.0);
        assert_eq!(clamp_render_scale(f32::INFINITY), 1.0);
        assert_eq!(parse_render_scale("0.5"), Some(0.5));
        assert_eq!(parse_render_scale(" 0.75 "), Some(0.75));
        assert_eq!(parse_render_scale("2"), Some(1.0));
        assert_eq!(parse_render_scale("abc"), None);
        assert_eq!(scaled_size(1920, 1080, 0.5), (960, 540));
        assert_eq!(scaled_size(1919, 1079, 0.5), (960, 540));
        assert_eq!(scaled_size(800, 600, 0.0), (200, 150));
        assert_eq!(scaled_size(1, 1, 0.25), (1, 1));
        let config = AppConfig::new("demo", 320, 240).with_render_scale(0.6);
        assert_eq!(config.render_scale, 0.6);
        assert_eq!(AppConfig::default().render_scale, 1.0);
    }

    #[test]
    fn frame_metrics_average_and_counters() {
        let mut m = FrameMetrics::default();
        assert_eq!(m.frames, 0);
        m.push(10.0, 3, 300);
        assert_eq!(m.frames, 1);
        assert!(
            (m.cpu_ms_avg - 10.0).abs() < 1e-9,
            "first sample seeds the average"
        );
        m.push(18.0, 4, 400);
        // avg = 10 + (18 - 10) / 8 = 11
        assert!((m.cpu_ms_avg - 11.0).abs() < 1e-9, "{}", m.cpu_ms_avg);
        assert_eq!(m.cpu_ms, 18.0);
        assert_eq!(m.draw_calls, 4);
        assert_eq!(m.vertices_drawn, 400);
    }

    #[test]
    fn app_config_builders() {
        let config = AppConfig::new("demo", 320, 240)
            .with_frames(10)
            .with_backend_dir("target/debug")
            .headless();
        assert_eq!(config.title, "demo");
        assert_eq!((config.width, config.height), (320, 240));
        assert_eq!(config.target_frames, 10);
        assert!(config.headless);
        // Auto is the default: the renderer is chosen from what is available.
        assert_eq!(config.renderer, RendererChoice::Auto);
        assert_eq!(
            AppConfig::new("gpu", 1, 1).with_gpu_renderer().renderer,
            RendererChoice::Gpu
        );
        assert_eq!(
            AppConfig::new("dx11", 1, 1)
                .with_backend_kind(ferrum_facade::KIND_DX11)
                .backends,
            vec![ferrum_facade::KIND_DX11]
        );
        assert_eq!(config.backend_dirs.len(), 1);
        assert_eq!(config.timeout, Duration::from_secs(30));
        let soft = AppConfig::new("demo", 320, 240).with_software_renderer();
        assert_eq!(soft.renderer, RendererChoice::Software);
    }

    #[test]
    fn renderer_choice_env_wins_over_config() {
        // Чистая функция: env-значение перекрывает конфиг, отсутствие env
        // оставляет конфиг.
        assert_eq!(
            effective_renderer(RendererChoice::Gpu, Some(RendererChoice::Software)),
            RendererChoice::Software
        );
        assert_eq!(
            effective_renderer(RendererChoice::Software, Some(RendererChoice::Gpu)),
            RendererChoice::Gpu
        );
        assert_eq!(
            effective_renderer(RendererChoice::Auto, None),
            RendererChoice::Auto
        );
    }

    #[test]
    fn default_config_is_windowed_and_unlimited() {
        let config = AppConfig::default();
        assert!(!config.headless);
        assert_eq!(config.target_frames, 0);
        assert_eq!(config.backends, Vec::<u32>::new());
    }

    /// Headless runs need the null backend cdylib; skip gracefully when
    /// it is not present (CI builds it explicitly).
    fn null_backend_available() -> bool {
        let dir = if let Ok(d) = std::env::var("FERRUM_BACKEND_DIR") {
            std::path::PathBuf::from(d)
        } else {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug")
        };
        dir.join(ferrum_runtime::library_filename(ferrum_facade::KIND_NULL))
            .exists()
    }

    #[test]
    fn gpu_mode_without_backend_draws_presents_the_software_frame() {
        // Gpu mode, null backend, the game never calls frame.begin(): the
        // software frame must still be presented (null presenter counts a
        // textured draw), instead of an empty white window.
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let _backend_guard = NULL_BACKEND_TEST.lock().unwrap();
        let config = AppConfig::new("present-test", 32, 24)
            .with_frames(2)
            .headless()
            .with_gpu_renderer();
        let app = App::new(config, |frame| {
            frame.software.clear([200, 100, 50, 255]);
            Ok(())
        });
        let summary = app.run_headless().expect("run").expect("summary");
        assert_eq!(summary.frames, 2);
        assert_eq!(summary.renderer, RendererChoice::Gpu);
        assert_eq!(summary.metrics.draw_calls, 2);
    }

    #[test]
    fn headless_run_uses_null_backend_and_counts_frames() {
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let config = AppConfig::new("headless-test", 64, 64)
            .with_frames(3)
            .with_backend_kind(KIND_DX11);
        let _backend_guard = NULL_BACKEND_TEST.lock().unwrap();
        let clears = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = clears.clone();
        let app = App::new(config, move |frame| {
            frame.begin().map_err(|e| format!("{e:?}"))?;
            frame
                .clear([0.1, 0.2, 0.3, 1.0])
                .map_err(|e| format!("{e:?}"))?;
            frame.end().map_err(|e| format!("{e:?}"))?;
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        let summary = app.run_headless().expect("headless run").expect("summary");
        assert_eq!(summary.frames, 3);
        assert_eq!(clears.load(std::sync::atomic::Ordering::SeqCst), 3);
        // Headless runs always use the null backend (kind 0).
        assert_eq!(summary.backend_kind, KIND_NULL);
        // Auto resolves to Gpu when a backend drove the headless run.
        assert_eq!(summary.renderer, RendererChoice::Gpu);
    }

    #[test]
    fn software_headless_run_draws_without_recreating_the_renderer() {
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let _backend_guard = NULL_BACKEND_TEST.lock().unwrap();
        let config = AppConfig::new("software-test", 64, 48)
            .with_frames(3)
            .with_software_renderer()
            .headless();
        // Память framebuffer'а обязана переиспользоваться между кадрами:
        // первый кадр запоминает адрес, остальные сверяют.
        let first_ptr = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ptr = first_ptr.clone();
        let app = App::new(config, move |frame| {
            let addr = frame.software.pixels().as_ptr() as usize;
            match ptr.load(std::sync::atomic::Ordering::SeqCst) {
                0 => ptr.store(addr, std::sync::atomic::Ordering::SeqCst),
                prev => assert_eq!(prev, addr, "software framebuffer reallocated per frame"),
            }
            assert_eq!(frame.software.width(), 64);
            assert_eq!(frame.software.height(), 48);
            frame.software.clear([1, 2, 3, 255]);
            assert!(frame.backend.is_some(), "headless keeps the null backend");
            Ok(())
        });
        let summary = app.run_headless().expect("software run").expect("summary");
        assert_eq!(summary.frames, 3);
        assert_eq!(summary.renderer, RendererChoice::Software);
    }

    #[test]
    fn software_resize_only_on_real_viewport_change() {
        let mut app = App::new(AppConfig::new("resize", 32, 32), |_| Ok(()));
        app.viewport = (32, 32);
        app.sync_software_size();
        assert_eq!(app.software_size, (32, 32));
        let first = app.software.pixels().as_ptr() as usize;
        // Тот же размер: без resize, память та же.
        app.sync_software_size();
        assert_eq!(app.software.pixels().as_ptr() as usize, first);
        // Ноль кадров ресайза: рендерер создан сразу нужного размера.
        assert_eq!(app.software_size, (32, 32));
        // Новый размер: реальный resize.
        app.viewport = (48, 40);
        app.sync_software_size();
        assert_eq!((app.software.width(), app.software.height()), (48, 40));
        assert_eq!(app.software_size, (48, 40));
    }

    #[test]
    fn software_resize_keeps_renderer_and_caches() {
        let mut app = App::new(
            AppConfig::new("resize", 64, 64).with_software_renderer(),
            |_| Ok(()),
        );
        app.sync_software_size();
        let tex = app
            .software
            .create_texture(ferrum_render::Texture::solid(2, 2, [1, 2, 3, 255]));
        // Смена разрешения туда-обратно: текстура и кэши живут в рендерере,
        // resize трогает только framebuffer.
        for (w, h) in [(128, 96), (64, 64)] {
            app.viewport = (w, h);
            app.sync_software_size();
            assert_eq!((app.software.width(), app.software.height()), (w, h));
            assert!(
                app.software.texture(tex).is_some(),
                "texture lost on resize"
            );
        }
    }

    #[test]
    fn backend_selection_error_is_reported() {
        // An impossible backend kind in a missing directory forces the
        // load-failure path without needing any built cdylib.
        let mut config = AppConfig::new("fail", 64, 64).with_frames(5);
        config.backends = vec![u32::MAX];
        config.backend_dirs = vec!["definitely/missing/dir".into()];
        let app = App::new(config, |_| Ok(()));
        let err = app.select().err().expect("missing backend must fail");
        assert!(
            err.to_string().contains("backend selection failed"),
            "{err}"
        );
    }

    #[test]
    fn unknown_backend_env_is_not_a_silent_null_fallback() {
        // Чистая функция: разбор значения без global env (тесты идут
        // параллельно и не должны трогать переменные окружения).
        let kinds = kinds_for_backend_value("definitely-not-a-renderer");
        let renderer = renderer_for_backend_value("definitely-not-a-renderer");
        assert!(kinds.is_empty(), "unknown value must not map to KIND_NULL");
        assert!(renderer.is_err(), "unknown value must be an error");
        assert_eq!(kinds_for_backend_value("dx12"), vec![KIND_DX12]);
        assert_eq!(
            renderer_for_backend_value("software"),
            Ok(Some(RendererChoice::Software))
        );
    }

    #[test]
    fn callback_errors_propagate() {
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let _backend_guard = NULL_BACKEND_TEST.lock().unwrap();
        let config = AppConfig::new("fail", 64, 64).with_frames(5).headless();
        let app = App::new(config, |_| Err("boom".into()));
        let err = app
            .run_headless()
            .expect_err("callback error must fail the run");
        assert!(err.to_string().contains("boom"), "{err}");
    }
}
