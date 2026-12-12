//! Game logic shared by Windows and iOS: the same code, the same
//! components and systems, independent of the graphics backend.

use ferrum_ecs::{Component, World};
use ferrum_input::InputState;
use ferrum_math::Vec3;

use crate::save::SaveFile;
use crate::ui::Hud;

#[derive(Debug, Clone, Component)]
pub struct Position(pub Vec3);

#[derive(Debug, Clone, Component)]
pub struct Velocity(pub Vec3);

#[derive(Debug, Clone, Component)]
pub struct Player;

#[derive(Debug, Clone, Component)]
pub struct Collectible {
    pub score: u32,
}

#[derive(Debug, Clone)]
pub struct GameConfig {
    pub entry_scene: String,
    pub max_frames: u64,
}

impl Default for GameConfig {
    fn default() -> Self {
        Self {
            entry_scene: "scenes/main.json".to_string(),
            max_frames: 600,
        }
    }
}

impl GameConfig {
    /// Reads `[app]`/`[build]` keys from the project `ferrum.toml`.
    /// Missing keys fall back to defaults; a malformed file is reported.
    pub fn from_project_file(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        parse_project_toml(&text)
    }
}

/// Minimal, dependency-free reader for the keys the template needs.
pub fn parse_project_toml(text: &str) -> Result<GameConfig, String> {
    let mut config = GameConfig::default();
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));
        match key {
            "entry_scene" => config.entry_scene = value.to_string(),
            "max_frames" => {
                config.max_frames = value
                    .parse()
                    .map_err(|_| format!("ferrum.toml:{}: max_frames is not a number", line_no + 1))?;
            }
            _ => {}
        }
    }
    Ok(config)
}

pub struct Game {
    pub world: World,
    pub player: ferrum_ecs::Entity,
    pub score: u32,
    pub elapsed: f32,
}

impl Game {
    /// Spawns the player and a few collectibles in a fresh world.
    pub fn load(_entry_scene: &str) -> Result<Self, String> {
        let mut world = World::new();
        let player = world.spawn();
        world.insert(player, Player);
        world.insert(player, Position(Vec3::ZERO));
        world.insert(player, Velocity(Vec3::ZERO));
        for i in 0..4 {
            let e = world.spawn();
            world.insert(e, Position(Vec3::new(i as f32 * 2.0, 0.0, 0.0)));
            world.insert(e, Collectible { score: 10 });
        }
        Ok(Self {
            world,
            player,
            score: 0,
            elapsed: 0.0,
        })
    }

    /// Fixed-step simulation (physics, movement).
    pub fn fixed_update(&mut self, dt: f32) {
        let player = self.player;
        if let Some(v) = self.world.get::<Velocity>(player) {
            let v = v.0;
            if let Some(p) = self.world.get_mut::<Position>(player) {
                p.0 += v * dt;
            }
        }
    }

    /// Per-frame update: reads input, collects pickups, updates the HUD.
    pub fn update(&mut self, dt: f32, input: &InputState, hud: &mut Hud) {
        self.elapsed += dt;
        let (x, _y) = input.mouse_position();
        if let Some(v) = self.world.get_mut::<Velocity>(self.player) {
            v.0 = Vec3::new(x.clamp(-1.0, 1.0) * 5.0, 0.0, 0.0);
        }
        let player_pos = self
            .world
            .get::<Position>(self.player)
            .map(|p| p.0)
            .unwrap_or(Vec3::ZERO);
        let mut picked = Vec::new();
        for (entity, pos) in (self.world.query::<(&Position, &Collectible)>()).into_iter() {
            if (pos.0 - player_pos).length() < 1.0 {
                picked.push((entity, pos.1.score));
            }
        }
        for (entity, score) in picked {
            self.score += score;
            self.world.despawn(entity);
        }
        hud.update(self.score, self.elapsed);
    }

    pub fn restore(&mut self, save: &SaveFile) {
        self.score = save.score;
        if let Some(p) = self.world.get_mut::<Position>(self.player) {
            p.0 = Vec3::new(save.player[0], save.player[1], save.player[2]);
        }
    }
}
