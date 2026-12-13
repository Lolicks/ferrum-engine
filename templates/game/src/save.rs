//! Save games: versioned JSON with an explicit format version, so old
//! saves can be migrated instead of silently misparsed.

use serde_json::json;

use crate::game::Game;

pub const SAVE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SaveFile {
    pub version: u32,
    pub score: u32,
    pub player: [f32; 3],
}

pub fn default_save_path() -> std::path::PathBuf {
    std::env::var_os("FERRUM_SAVE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("save.json")
}

impl SaveFile {
    pub fn from_game(game: &Game) -> Self {
        let player = game
            .world
            .get::<crate::game::Position>(game.player)
            .map(|p| [p.0.x, p.0.y, p.0.z])
            .unwrap_or([0.0; 3]);
        Self {
            version: SAVE_VERSION,
            score: game.score,
            player,
        }
    }

    /// Missing file is a new game; corrupt files are reported and ignored.
    pub fn load(path: &std::path::Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self {
                version: SAVE_VERSION,
                ..Self::default()
            };
        };
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => {
                let version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                if version == 0 || version > SAVE_VERSION {
                    eprintln!(
                        "save {} has unsupported version {version}; starting fresh",
                        path.display()
                    );
                    return Self {
                        version: SAVE_VERSION,
                        ..Self::default()
                    };
                }
                let player = v
                    .get("player")
                    .and_then(|p| p.as_array())
                    .map(|a| {
                        let mut out = [0.0; 3];
                        for (i, x) in a.iter().take(3).enumerate() {
                            out[i] = x.as_f64().unwrap_or(0.0) as f32;
                        }
                        out
                    })
                    .unwrap_or([0.0; 3]);
                Self {
                    version,
                    score: v.get("score").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                    player,
                }
            }
            Err(e) => {
                eprintln!("save {} is corrupt ({e}); starting fresh", path.display());
                Self {
                    version: SAVE_VERSION,
                    ..Self::default()
                }
            }
        }
    }

    /// Atomic save: write a temp file, fsync it, then rename over the
    /// target, so a crash never leaves a half-written save.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(&json!({
            "version": self.version,
            "score": self.score,
            "player": self.player,
        }))
        .expect("save payload is serializable");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}
