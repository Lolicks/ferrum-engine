//! Minimal HUD model. Rendering goes through the engine's text system
//! (`ferrum-text`) and UI layer; this struct only holds state so the
//! game logic stays renderer-independent.

use ferrum_text::{FontFamily, TextFormat, TextLayout, layout_text};

#[derive(Debug, Clone, Default)]
pub struct Hud {
    pub score: u32,
    pub time: f32,
    pub visible: bool,
}

impl Hud {
    pub fn update(&mut self, score: u32, time: f32) {
        self.score = score;
        self.time = time;
        self.visible = true;
    }

    /// Text lines to draw, in draw order.
    pub fn lines(&self) -> Vec<String> {
        if !self.visible {
            return Vec::new();
        }
        vec![
            format!("Счёт: {}", self.score),
            format!("Время: {:.1} с", self.time),
        ]
    }

    /// Shapes the HUD lines into positioned glyphs for the renderer.
    pub fn layout(&self, font: &FontFamily, format: &TextFormat) -> Vec<TextLayout> {
        self.lines()
            .iter()
            .map(|line| layout_text(font, line, format))
            .collect()
    }
}
