//! High-level application runtime (Level 1): the reusable window +
//! backend + surface lifecycle every Ferrum game otherwise re-implements.
//!
//! - [`AppConfig`]: title, size, backend preference, frame limit.
//! - [`Frame`]: per-frame context handed to the user callback (backend,
//!   surface, viewport, delta time, frame index).
//! - [`App::run`]: windowed run (winit event loop), or a backend-only
//!   loop when `AppConfig.headless` is set (CI, servers, tests).
//! - [`App::run_headless`]: always headless, handy for integration tests.
//!
//! The application owns resource lifetime: backend selection by
//! preference, surface creation, resize handling, redraw scheduling,
//! optional frame limiting with an exit summary, and error propagation
//! to the caller. Games only implement their per-frame drawing.
//!
//! Every [`Frame`] also carries a CPU [`SoftwareRenderer`] sized to the
//! viewport, so a game can draw real pixels without any GPU backend
//! (`Frame::software`) and upload them as a texture if it wants them on
//! screen, plus the frame's [`InputState`] (`Frame::input`) fed from
//! window events (keys, mouse, wheel, focus loss).

use std::time::{Duration, Instant};

use ferrum_facade::{FacadeError, KIND_DX11, KIND_DX12, KIND_NULL, SurfaceDesc};
use ferrum_input::{InputMap, InputState};
use ferrum_render::SoftwareRenderer;
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowAttributes, WindowId};

/// Backend preference: tried in order until one loads.
pub fn preferred_kinds() -> Vec<u32> {
    match std::env::var("FERRUM_GAME_BACKEND").as_deref() {
        Ok("dx12") => vec![KIND_DX12],
        Ok("dx11") => vec![KIND_DX11],
        Ok("null") => vec![KIND_NULL],
        Ok(_) => vec![KIND_NULL],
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
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title: "Ferrum Engine".into(),
            width: 800,
            height: 600,
            backends: Vec::new(),
            backend_dirs: Vec::new(),
            target_frames: 0,
            headless: false,
            timeout: Duration::from_secs(30),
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

    pub fn with_backend_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.backend_dirs.push(dir.into());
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
    pub backend: &'a LoadedBackend,
    pub surface: u64,
    pub viewport: (u32, u32),
    /// Seconds since the previous frame.
    pub dt: f32,
    /// Seconds since the app started.
    pub elapsed: f32,
    /// Zero-based frame index.
    pub index: u64,
    /// Metrics from previous frames (updated after the callback).
    pub metrics: FrameMetrics,
    /// CPU software renderer sized to the viewport: draw here when no
    /// GPU backend is available (headless CI, servers, tests).
    pub software: &'a mut SoftwareRenderer,
    /// Keyboard/mouse/gamepad state for this frame (edges already
    /// cleared; window events were applied before the callback).
    pub input: &'a InputState,
}

impl Frame<'_> {
    pub fn begin(&self) -> Result<(), FacadeError> {
        self.backend.begin_frame(self.surface)
    }

    pub fn clear(&self, color: [f32; 4]) -> Result<(), FacadeError> {
        self.backend.clear(self.surface, color)
    }

    pub fn end(&self) -> Result<(), FacadeError> {
        self.backend.end_frame(self.surface)
    }
}

/// Summary printed when a frame-limited run finishes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSummary {
    pub frames: u64,
    pub backend_kind: u32,
    pub elapsed: Duration,
    /// Final rolling metrics (CPU time, draw calls, vertices).
    pub metrics: FrameMetrics,
}

/// Per-frame user callback: draw into [`Frame`] or return an error
/// string (which fails the run).
pub type FrameCallback = dyn FnMut(&mut Frame<'_>) -> Result<(), String> + Send;

/// The application runner. `run` consumes it.
pub struct App {
    config: AppConfig,
    on_frame: Box<FrameCallback>,
    window: Option<Window>,
    backend: Option<LoadedBackend>,
    surface: u64,
    viewport: (u32, u32),
    frames: u64,
    started: Instant,
    last_frame: Instant,
    failure: Option<String>,
    user_quit: bool,
    summary: Option<RunSummary>,
    metrics: FrameMetrics,
    input: InputState,
}

impl App {
    pub fn new<F>(config: AppConfig, on_frame: F) -> Self
    where
        F: FnMut(&mut Frame<'_>) -> Result<(), String> + Send + 'static,
    {
        Self {
            config,
            on_frame: Box::new(on_frame),
            window: None,
            backend: None,
            surface: 0,
            viewport: (0, 0),
            frames: 0,
            started: Instant::now(),
            last_frame: Instant::now(),
            failure: None,
            user_quit: false,
            summary: None,
            metrics: FrameMetrics::default(),
            input: InputState::new(InputMap::new()),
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

    /// Run with a window, or headless when configured so.
    pub fn run(mut self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
        if self.config.headless {
            return self.run_headless();
        }
        let event_loop = EventLoop::new()?;
        event_loop.run_app(&mut self)?;
        self.finish()
    }

    /// Run without a window: the null backend drives the frame loop.
    pub fn run_headless(mut self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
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
        self.summary = Some(RunSummary {
            frames: self.frames,
            backend_kind: kind,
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

    fn select(&self) -> Result<LoadedBackend, String> {
        let kinds = if self.config.backends.is_empty() {
            // Headless runs have no window/surface: the null backend is
            // the only one that can create an offscreen surface, so it
            // must win over GPU backends that may also be present.
            if self.config.headless {
                vec![KIND_NULL]
            } else {
                preferred_kinds()
            }
        } else {
            self.config.backends.clone()
        };
        select_backend(&self.search_dirs(), &kinds)
            .map(|s| s.backend)
            .map_err(|e| format!("backend selection failed: {e}"))
    }

    fn setup_headless(&mut self) -> Result<(), String> {
        let backend = self.select()?;
        let desc = SurfaceDesc {
            width: self.config.width,
            height: self.config.height,
            ..Default::default()
        };
        let surface = backend
            .create_surface(&desc)
            .map_err(|e| format!("create_surface failed: {e:?}"))?;
        self.surface = surface;
        self.viewport = (self.config.width.max(1), self.config.height.max(1));
        self.backend = Some(backend);
        Ok(())
    }

    fn setup_window(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        if info.width > 0 && info.height > 0 {
            self.viewport = (info.width, info.height);
        }
        if info.native_kind == 0 || info.window_handle == 0 {
            self.window = Some(window);
            self.fail(event_loop, "window has no native handle".into());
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
        let surface = match backend.create_surface(&info.to_surface_desc()) {
            Ok(s) => s,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, format!("create_surface failed: {e:?}"));
                return;
            }
        };
        self.surface = surface;
        self.backend = Some(backend);
        self.window = Some(window);
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("ferrum-app: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    fn step(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        let Some(backend) = &self.backend else {
            return Ok(());
        };
        let frame_start = Instant::now();
        let (w, h) = (self.viewport.0.max(1), self.viewport.1.max(1));
        let mut software = SoftwareRenderer::new(w, h);
        // Edges (just pressed/released) live for exactly one frame.
        self.input.begin_frame();
        let mut frame = Frame {
            backend,
            surface: self.surface,
            viewport: self.viewport,
            dt,
            elapsed: self.started.elapsed().as_secs_f32(),
            index: self.frames,
            metrics: self.metrics,
            software: &mut software,
            input: &self.input,
        };
        if let Err(message) = (self.on_frame)(&mut frame) {
            return Err(message.into());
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
        let attrs = WindowAttributes::default()
            .with_title(self.config.title.clone())
            .with_inner_size(PhysicalSize::new(self.config.width, self.config.height));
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
        assert_eq!(config.backend_dirs.len(), 1);
        assert_eq!(config.timeout, Duration::from_secs(30));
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
    fn headless_run_uses_null_backend_and_counts_frames() {
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let config = AppConfig::new("headless-test", 64, 64)
            .with_frames(3)
            .headless();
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
    }

    #[test]
    fn backend_selection_error_is_reported() {
        // An impossible backend kind in a missing directory forces the
        // load-failure path without needing any built cdylib.
        let mut config = AppConfig::new("fail", 64, 64).with_frames(5).headless();
        config.backends = vec![u32::MAX];
        config.backend_dirs = vec!["definitely/missing/dir".into()];
        let app = App::new(config, |_| Ok(()));
        let err = app.run_headless().expect_err("missing backend must fail");
        assert!(
            err.to_string().contains("backend selection failed"),
            "{err}"
        );
    }

    #[test]
    fn callback_errors_propagate() {
        if !null_backend_available() {
            eprintln!("skipping: null backend not built");
            return;
        }
        let config = AppConfig::new("fail", 64, 64).with_frames(5).headless();
        let app = App::new(config, |_| Err("boom".into()));
        let err = app
            .run_headless()
            .expect_err("callback error must fail the run");
        assert!(err.to_string().contains("boom"), "{err}");
    }
}
