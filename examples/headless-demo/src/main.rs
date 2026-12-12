//! ferrum-example-headless — end-to-end demo without a window/GPU.
//!
//! Loads the null backend through `ferrum-runtime`, renders N frames
//! through the facade, serves the debug protocol (so `engine-mcp` /
//! Claude Code can inspect and drive it), and prints backend stats.
//!
//! Usage: ferrum-example-headless [--frames N] [--serve]
//! Env:   FERRUM_DEBUG_ADDR (default 127.0.0.1:8765), FERRUM_BACKEND_DIR

use std::sync::Arc;
use std::time::Duration;

use ferrum_alloc::TrackingAllocator;
use ferrum_core::FixedLoop;
use ferrum_debug_protocol::{DebugSource, StaticSource, start};
use ferrum_facade::*;
use ferrum_runtime::select_backend;

#[global_allocator]
static GLOBAL: TrackingAllocator = TrackingAllocator::new();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut frames: u64 = 60;
    let mut serve = false;
    for arg in &args[1..] {
        if let Some(v) = arg.strip_prefix("--frames=") {
            frames = v.parse().unwrap_or(frames);
        } else if arg == "--serve" {
            serve = true;
        }
    }

    // 1) Debug protocol (MCP-цель): статический источник с реальным счётчиком аллокаций.
    let source = Arc::new(StaticSource::new().with_allocator(&GLOBAL));
    let addr = std::env::var("FERRUM_DEBUG_ADDR").unwrap_or_else(|_| "127.0.0.1:8765".to_string());
    let (bound, _handle) = start(Arc::clone(&source), &addr)?;
    eprintln!("debug protocol listening on http://{bound}");

    // 2) Динамическая загрузка null-backend'а (каталог — target/debug по умолчанию).
    let mut dirs = ferrum_runtime::default_search_dirs();
    dirs.push(std::path::PathBuf::from("target/debug"));
    dirs.push(std::path::PathBuf::from("../../target/debug"));
    let selection = select_backend(&dirs, &[KIND_VULKAN, KIND_OPENGL, KIND_NULL])
        .map_err(|e| format!("backend selection failed: {e}"))?;
    let backend = &selection.backend;
    eprintln!(
        "backend: {} (kind {})",
        backend.info().kind,
        ferrum_facade::kind_name(backend.info().kind)
    );

    // 3) Поверхность + треугольник через фасад, фикс-шаг через FixedLoop.
    let surface = backend.create_surface(&SurfaceDesc::default())?;
    let buffer = backend.create_buffer(&BufferDesc {
        size: 4096,
        usage: BUFFER_VERTEX,
        memory: MEMORY_CPU,
    })?;
    let triangle: [f32; 6] = [-0.5, -0.5, 0.5, -0.5, 0.0, 0.5];
    let bytes: &[u8] = bytemuck_cast(&triangle);
    // SAFETY: bytes живёт дольше вызова, буфер создан выше через runtime.
    let upload_code =
        unsafe { (backend.vtable().buffer_upload)(buffer, bytes.as_ptr(), 0, bytes.len() as u64) };
    debug_assert_eq!(upload_code, ERR_OK);
    let mut pipeline = 0u64;
    let code =
        unsafe { (backend.vtable().create_pipeline)(&PipelineDesc::default(), &mut pipeline) };
    if code != ERR_OK {
        return Err(format!("create_pipeline failed: {code}").into());
    }
    backend.bind_pipeline(pipeline)?;
    backend.bind_vertex_buffer(buffer)?;

    let mut fixed = FixedLoop::new(Duration::from_millis(16), Duration::from_millis(250));
    let mut simulated_steps: u64 = 0;
    for _ in 0..frames {
        let advance = fixed.advance(Duration::from_millis(16));
        simulated_steps += advance.steps as u64;
        backend.begin_frame(surface)?;
        backend.clear(surface, [0.05, 0.1, 0.2, 1.0])?;
        backend.draw_arrays(surface, 0, 3)?;
        backend.end_frame(surface)?;
    }

    let stats = backend.stats()?;
    println!(
        "frames_rendered={} simulated_fixed_steps={} draw_calls={} vertices={}",
        stats.frames, simulated_steps, stats.draw_calls, stats.vertices_drawn
    );
    println!("debug_stats={}", source.stats().to_json());

    if serve {
        eprintln!("serving debug protocol; Ctrl-C to exit");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    Ok(())
}

fn bytemuck_cast(values: &[f32; 6]) -> &[u8] {
    // SAFETY: [f32;6] в памяти — валидные байты той же длины, жизнь входа — на время вызова.
    unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
    }
}
