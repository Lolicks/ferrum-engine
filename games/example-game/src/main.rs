//! example-game binary: one runtime loop — game systems (via extension
//! host) + null graphics backend through ferrum-runtime (CI-friendly).
//!
//! Usage: example-game [--frames=N]
//! The null backend cdylib is found via FERRUM_BACKEND_DIR, the game
//! target dir, or the monorepo root target dir (`../../target/debug`)
//! when run from inside the Ferrum repository.

use std::time::Duration;

use example_game::systems::{GameState, Score, setup_host};
use ferrum_core::{FixedLoop, Transform};
use ferrum_ext_telemetry::{FrameTick, PerfStats};
use ferrum_facade::*;
use ferrum_runtime::select_backend;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut frames: u64 = 60;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("--frames=") {
            frames = v.parse().unwrap_or(frames);
        }
    }

    let (mut host, hero) = setup_host()?;
    eprintln!(
        "extensions: {:?}",
        host.extension_infos()
            .iter()
            .map(|i| i.name)
            .collect::<Vec<_>>()
    );
    eprintln!(
        "systems (run order): {:?}",
        host.systems().iter().map(|s| s.name).collect::<Vec<_>>()
    );

    // Null backend через динамическую загрузку (CI-режим игры).
    let mut dirs = ferrum_runtime::default_search_dirs();
    dirs.push(std::path::PathBuf::from("target/debug"));
    dirs.push(std::path::PathBuf::from("../../target/debug"));
    let selection = select_backend(&dirs, &[KIND_NULL])
        .map_err(|e| format!("backend selection failed: {e}"))?;
    let backend = &selection.backend;

    let surface = backend.create_surface(&SurfaceDesc::default())?;
    let buffer = backend.create_buffer(&BufferDesc {
        size: 4096,
        usage: BUFFER_VERTEX,
        memory: MEMORY_CPU,
    })?;
    let triangle: [f32; 6] = [-0.5, -0.5, 0.5, -0.5, 0.0, 0.5];
    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(
            triangle.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&triangle),
        )
    };
    let upload_code =
        unsafe { (backend.vtable().buffer_upload)(buffer, bytes.as_ptr(), 0, bytes.len() as u64) };
    assert_eq!(upload_code, ERR_OK);
    let mut pipeline = 0u64;
    let code =
        unsafe { (backend.vtable().create_pipeline)(&PipelineDesc::default(), &mut pipeline) };
    assert_eq!(code, ERR_OK);
    backend.bind_pipeline(pipeline)?;
    backend.bind_vertex_buffer(buffer)?;

    let mut fixed = FixedLoop::new(Duration::from_millis(16), Duration::from_millis(250));
    for _ in 0..frames {
        // Симуляция: один фикс-шаг на кадр по умолчанию (16 мс ≈ 1/60);
        // advance возвращает шаги для демонстрации детерминированного цикла.
        let advance = fixed.advance(Duration::from_millis(16));
        for _ in 0..advance.steps.max(1) {
            host.run_systems(1.0 / 60.0);
        }
        backend.begin_frame(surface)?;
        backend.clear(surface, [0.05, 0.1, 0.2, 1.0])?;
        backend.draw_arrays(surface, 0, 3)?;
        backend.end_frame(surface)?;
    }

    let hero_pos = host.world().get::<Transform>(hero).map(|t| t.0.translation);
    let tick = host.world().get::<FrameTick>(hero).map(|t| t.0);
    let score = host.world().resource::<Score>().map(|s| s.0);
    let game_frames = host.world().resource::<GameState>().map(|g| g.frames);
    let perf = host.world().resource::<PerfStats>();
    let stats = backend.stats()?;
    println!(
        "example-game: frames={frames} hero_pos={hero_pos:?} tick={tick:?} score={score:?} game_frames={game_frames:?} perf={perf:?} backend_frames={} draw_calls={}",
        stats.frames, stats.draw_calls
    );
    Ok(())
}
