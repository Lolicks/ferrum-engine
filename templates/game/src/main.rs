//! Entry point: loads the project configuration and save file, then runs
//! a fixed-step game loop. The windowed runtime (`ferrum-runtime`) drives
//! the same `Game` when a window is available; this binary runs headless.

mod game;
mod save;
mod ui;

use std::time::Duration;

use ferrum_core::fixed_loop::FixedLoop;
use ferrum_input::{InputMap, InputState};

use crate::game::GameConfig;
use crate::ui::Hud;

fn main() {
    let config = GameConfig::from_project_file("ferrum.toml").unwrap_or_default();
    let mut game = game::Game::load(&config.entry_scene).expect("scene loads");
    let save_path = save::default_save_path();
    game.restore(&save::SaveFile::load(&save_path));

    let mut input = InputState::new(InputMap::new());
    let mut fixed = FixedLoop::new(
        Duration::from_secs_f64(1.0 / 60.0),
        Duration::from_millis(250),
    )
    .with_max_steps(8);
    let frame_dt = Duration::from_secs_f64(1.0 / 60.0);
    let mut hud = Hud::default();

    for frame in 0..config.max_frames {
        input.begin_frame();
        let advance = fixed.advance(frame_dt);
        for _ in 0..advance.steps {
            game.fixed_update(fixed.fixed_dt().as_secs_f32());
        }
        game.update(frame_dt.as_secs_f32(), &input, &mut hud);
        if hud.visible {
            for line in hud.lines() {
                let _ = line; // drawn by the text/UI layer in a windowed build
            }
        }
        if frame % 60 == 0 {
            // Autosave: a failure must be visible, not silently dropped.
            if let Err(e) = save::SaveFile::from_game(&game).save(&save_path) {
                eprintln!("autosave failed: {e}");
            }
        }
    }
    if let Err(e) = save::SaveFile::from_game(&game).save(&save_path) {
        eprintln!("save failed: {e}");
    }
    println!("final score: {} after {:.1}s", game.score, game.elapsed);
}
