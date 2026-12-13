//! Game logic shared by Windows and iOS: the same code, the same
//! components and systems, independent of the graphics backend.

use ferrum_ecs::{Component, World};
use ferrum_input::InputState;
use ferrum_math::Vec3;
use ferrum_serialization::{
    BinReader, BinWriter, ComponentRegistry, LoadError, ReadError, load_scene,
};

use crate::save::SaveFile;
use crate::ui::Hud;

/// Explicit stable IDs (256..=65535): auto IDs are runtime-only and must
/// never reach a scene/save file (ADR-0003).
#[derive(Debug, Clone, Component)]
#[component(id = 9201)]
pub struct Position(pub Vec3);

#[derive(Debug, Clone, Component)]
#[component(id = 9202)]
pub struct Velocity(pub Vec3);

#[derive(Debug, Clone, Component)]
#[component(id = 9203)]
pub struct Player;

#[derive(Debug, Clone, Component)]
#[component(id = 9204)]
pub struct Collectible {
    pub score: u32,
}

fn register_scene_components(reg: &mut ComponentRegistry) {
    reg.register::<Position>();
    reg.register::<Velocity>();
    reg.register::<Player>();
    reg.register::<Collectible>();
}

macro_rules! scene_component {
    ($ty:ty, $ser:expr, $de:expr) => {
        impl ferrum_serialization::SerializableComponent for $ty {
            fn serialize(&self, w: &mut BinWriter) {
                $ser(self, w);
            }

            fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
                $de(r)
            }
        }
    };
}

scene_component!(
    Position,
    |c: &Position, w: &mut BinWriter| {
        w.write_f32(c.0.x);
        w.write_f32(c.0.y);
        w.write_f32(c.0.z);
    },
    |r: &mut BinReader| Ok(Position(Vec3::new(
        r.read_f32()?,
        r.read_f32()?,
        r.read_f32()?
    )))
);
scene_component!(
    Velocity,
    |c: &Velocity, w: &mut BinWriter| {
        w.write_f32(c.0.x);
        w.write_f32(c.0.y);
        w.write_f32(c.0.z);
    },
    |r: &mut BinReader| Ok(Velocity(Vec3::new(
        r.read_f32()?,
        r.read_f32()?,
        r.read_f32()?
    )))
);
scene_component!(
    Player,
    |_c: &Player, _w: &mut BinWriter| {},
    |_r: &mut BinReader| Ok(Player)
);
scene_component!(
    Collectible,
    |c: &Collectible, w: &mut BinWriter| w.write_u32(c.score),
    |r: &mut BinReader| Ok(Collectible {
        score: r.read_u32()?
    })
);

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
                config.max_frames = value.parse().map_err(|_| {
                    format!("ferrum.toml:{}: max_frames is not a number", line_no + 1)
                })?;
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
    /// Loads `entry_scene` in one of two formats, dispatched by content:
    /// the editor text format (`ferrum-scene 1`, JSON-free lines) or the
    /// binary `FERSCENE` written by `save_scene`. A missing file boots the
    /// procedural starter world; a malformed one is a hard error, never a
    /// silent empty level.
    pub fn load(entry_scene: &str) -> Result<Self, String> {
        let path = std::path::Path::new(entry_scene);
        if !path.exists() {
            return Self::starter_world();
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{entry_scene}: {e}"))?;
        let world = if bytes.starts_with(b"ferrum-scene 1") {
            let text = std::str::from_utf8(&bytes).map_err(|e| format!("{entry_scene}: {e}"))?;
            let document = ferrum_core::editor::SceneDocument::from_text(text)
                .map_err(|e| format!("{entry_scene}: {e:?}"))?;
            let mut world = World::new();
            document.apply_to_world(&mut world);
            world
        } else {
            let mut registry = ComponentRegistry::new();
            register_scene_components(&mut registry);
            let (_name, world) = load_scene(&bytes, &registry)
                .map_err(|e: LoadError| format!("{entry_scene}: {e:?}"))?;
            world
        };
        let player = world.iter_component::<Player>().next().ok_or_else(|| {
            format!("{entry_scene}: scene has no Player entity (spawn a starter world instead)")
        })?;
        Ok(Self {
            world,
            player,
            score: 0,
            elapsed: 0.0,
        })
    }

    /// Spawns the player and a few collectibles in a fresh world.
    pub fn starter_world() -> Result<Self, String> {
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
