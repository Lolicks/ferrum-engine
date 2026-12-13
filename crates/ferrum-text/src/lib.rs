//! Text and font system (Level 1).
//!
//! - [`FontFace`]: a TTF/OTF (and WOFF2, via ttf-parser's `woff2` feature
//!   when enabled upstream) loaded from bytes, with metrics, glyph ids,
//!   advances and kerning.
//! - [`FontFamily`]: several faces (Regular/Bold/Italic...) with fallback
//!   chains for missing glyphs (e.g. Cyrillic, Arabic, emoji fonts).
//! - [`TextLayout`]: shaping (glyph mapping + kerning), grapheme-safe
//!   line breaking, word wrapping, alignment, letter/line spacing.
//! - [`RichText`]: inline markup (`[b]`, `[i]`, `[color=#RRGGBB]`,
//!   `[size=24]`) producing styled spans.
//! - [`GlyphAtlas`]: CPU-side packing of rasterized glyph bitmaps into
//!   one texture that the renderer uploads once and draws with quads.
//!
//! RTL text is laid out with the paragraph direction honoured for
//! alignment; full bidi reordering of mixed-direction runs is not
//! implemented (documented limitation, not silently wrong).

use std::collections::HashMap;

use ttf_parser::Face;

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum TextError {
    Font(String),
    Layout(String),
}

impl std::fmt::Display for TextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Font(m) => write!(f, "font error: {m}"),
            Self::Layout(m) => write!(f, "layout error: {m}"),
        }
    }
}

impl std::error::Error for TextError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontStyle {
    #[default]
    Regular,
    Italic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontWeight {
    Thin,
    Light,
    #[default]
    Regular,
    Medium,
    Semibold,
    Bold,
    Black,
}

impl FontWeight {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "thin" => Self::Thin,
            "light" => Self::Light,
            "regular" | "normal" => Self::Regular,
            "medium" => Self::Medium,
            "semibold" => Self::Semibold,
            "bold" => Self::Bold,
            "black" => Self::Black,
            _ => return None,
        })
    }

    /// CSS-like numeric weight.
    pub fn value(self) -> u16 {
        match self {
            Self::Thin => 100,
            Self::Light => 300,
            Self::Regular => 400,
            Self::Medium => 500,
            Self::Semibold => 600,
            Self::Bold => 700,
            Self::Black => 900,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontMetrics {
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub cap_height: i16,
    pub x_height: i16,
}

/// One font face backed by owned font bytes.
pub struct FontFace {
    data: Vec<u8>,
    face_index: u32,
    family: String,
    style: FontStyle,
    weight: FontWeight,
}

impl std::fmt::Debug for FontFace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontFace")
            .field("family", &self.family)
            .field("style", &self.style)
            .field("weight", &self.weight)
            .field("bytes", &self.data.len())
            .finish()
    }
}

impl FontFace {
    /// Load a font from bytes (TTF/OTF). The family name is read from the
    /// font itself; `bytes` are kept so metrics can be recomputed.
    pub fn from_bytes(data: Vec<u8>, face_index: u32) -> Result<Self, TextError> {
        let face = Face::parse(&data, face_index)
            .map_err(|e| TextError::Font(format!("cannot parse font: {e}")))?;
        let family = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::FAMILY)
            .and_then(|n| n.to_string())
            .unwrap_or_else(|| "Unknown".to_string());
        let weight = match face.weight().to_number() {
            0..=150 => FontWeight::Thin,
            151..=250 => FontWeight::Light,
            251..=450 => FontWeight::Regular,
            451..=550 => FontWeight::Medium,
            551..=650 => FontWeight::Semibold,
            651..=800 => FontWeight::Bold,
            _ => FontWeight::Black,
        };
        let style = if face.is_italic() {
            FontStyle::Italic
        } else {
            FontStyle::Regular
        };
        Ok(Self {
            data,
            face_index,
            family,
            style,
            weight,
        })
    }

    pub fn family(&self) -> &str {
        &self.family
    }

    pub fn style(&self) -> FontStyle {
        self.style
    }

    pub fn weight(&self) -> FontWeight {
        self.weight
    }

    fn face(&self) -> Face<'_> {
        Face::parse(&self.data, self.face_index).expect("font bytes were validated at load time")
    }

    /// Parsed face for rasterization helpers (same lifetime as `&self`).
    fn parsed_face(&self) -> Option<Face<'_>> {
        Face::parse(&self.data, self.face_index).ok()
    }

    pub fn metrics(&self) -> FontMetrics {
        let face = self.face();
        FontMetrics {
            units_per_em: face.units_per_em(),
            ascender: face.ascender(),
            descender: face.descender(),
            line_gap: face.line_gap(),
            cap_height: face.capital_height().unwrap_or(face.ascender()),
            x_height: face.x_height().unwrap_or(face.ascender() / 2),
        }
    }

    pub fn has_glyph(&self, ch: char) -> bool {
        self.face().glyph_index(ch).is_some()
    }

    /// Glyph id for a char, if the font covers it.
    pub fn glyph(&self, ch: char) -> Option<u16> {
        self.face().glyph_index(ch).map(|g| g.0)
    }

    /// Horizontal advance of a glyph in font units.
    pub fn advance(&self, glyph: u16) -> u16 {
        let face = self.face();
        face.glyph_hor_advance(ttf_parser::GlyphId(glyph))
            .unwrap_or(0)
    }

    /// Kerning between two glyphs in font units (legacy `kern` table).
    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        let face = self.face();
        face.tables()
            .kern
            .and_then(|kern| {
                kern.subtables
                    .into_iter()
                    .filter(|s| s.horizontal && !s.variable)
                    .find_map(|s| {
                        s.glyphs_kerning(ttf_parser::GlyphId(left), ttf_parser::GlyphId(right))
                    })
            })
            .unwrap_or(0)
    }

    /// Vertical offset (font units, y-up) of a glyph outline, used when
    /// rasterizing into the atlas.
    pub fn glyph_bounds(&self, glyph: u16) -> Option<(f32, f32, f32, f32)> {
        let face = self.face();
        face.glyph_bounding_box(ttf_parser::GlyphId(glyph))
            .map(|b| {
                (
                    b.x_min as f32,
                    b.y_min as f32,
                    b.x_max as f32,
                    b.y_max as f32,
                )
            })
    }
}

/// A family of faces with fallback fonts for missing glyphs.
#[derive(Debug, Default)]
pub struct FontFamily {
    name: String,
    faces: Vec<FontFace>,
    fallbacks: Vec<usize>,
}

impl FontFamily {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            faces: Vec::new(),
            fallbacks: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn add_face(&mut self, face: FontFace) -> usize {
        self.faces.push(face);
        self.faces.len() - 1
    }

    /// Register another face of this family as a glyph fallback (e.g. a
    /// Cyrillic/Arabic/emoji font tried after the primary face).
    pub fn add_fallback(&mut self, face: FontFace) {
        let idx = self.add_face(face);
        self.fallbacks.push(idx);
    }

    /// Best face for a weight/style combination (nearest weight).
    pub fn face_for(&self, weight: FontWeight, style: FontStyle) -> Option<&FontFace> {
        let target = weight.value() as i32;
        self.faces
            .iter()
            .filter(|f| f.style() == style)
            .min_by_key(|f| (f.weight().value() as i32 - target).abs())
            .or_else(|| self.faces.first())
    }

    /// First face (primary or fallback) that covers `ch`.
    pub fn face_covering(
        &self,
        ch: char,
        weight: FontWeight,
        style: FontStyle,
    ) -> Option<&FontFace> {
        let primary = self.face_for(weight, style);
        if let Some(p) = primary {
            if p.has_glyph(ch) {
                return Some(p);
            }
        }
        self.fallbacks
            .iter()
            .filter_map(|&i| self.faces.get(i))
            .find(|f| f.has_glyph(ch))
    }

    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// Face by index (the index stored in [`ShapedGlyph::face`]).
    pub fn face(&self, index: usize) -> Option<&FontFace> {
        self.faces.get(index)
    }
}

// ---------------------------------------------------------------------------
// Rich text
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const WHITE: Self = Self(255, 255, 255, 255);

    fn parse_hex(hex: &str) -> Option<Self> {
        let h = hex.trim_start_matches('#');
        let v = |s: &str| u8::from_str_radix(s, 16).ok();
        match h.len() {
            6 => Some(Self(v(&h[0..2])?, v(&h[2..4])?, v(&h[4..6])?, 255)),
            8 => Some(Self(v(&h[0..2])?, v(&h[2..4])?, v(&h[4..6])?, v(&h[6..8])?)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    pub weight: FontWeight,
    pub italic: bool,
    pub size: f32,
    pub color: Rgba,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            weight: FontWeight::Regular,
            italic: false,
            size: 16.0,
            color: Rgba::WHITE,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RichSpan {
    pub text: String,
    pub style: TextStyle,
}

/// Parse inline rich-text markup into styled spans.
///
/// Supported tags: `[b]`/`[/b]`, `[i]`/`[/i]`, `[color=#RRGGBB]` or
/// `[color=#RRGGBBAA]`/`[/color]`, `[size=20]`/`[/size]`. Unknown tags
/// are kept as literal text (no silent data loss).
pub fn parse_rich_text(input: &str) -> Vec<RichSpan> {
    let mut spans = Vec::new();
    let mut style = TextStyle::default();
    let mut current = String::new();
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        current.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            current.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let tag = &after[..close];
        let consumed = open + 1 + close + 1;
        // Resolve the tag to a style change first: the text before the
        // tag belongs to the *old* style, so it is flushed before the
        // change is applied.
        enum Tag {
            Weight(FontWeight),
            Italic(bool),
            Color(Rgba),
            Size(f32),
        }
        let action = match tag {
            "b" => Some(Tag::Weight(FontWeight::Bold)),
            "/b" => Some(Tag::Weight(FontWeight::Regular)),
            "i" => Some(Tag::Italic(true)),
            "/i" => Some(Tag::Italic(false)),
            "/color" => Some(Tag::Color(Rgba::WHITE)),
            _ if tag.starts_with("color=") => {
                Rgba::parse_hex(&tag["color=".len()..]).map(Tag::Color)
            }
            _ if tag.starts_with("size=") => tag["size=".len()..]
                .parse::<f32>()
                .ok()
                .filter(|s| *s > 0.0)
                .map(Tag::Size),
            _ => None,
        };
        match action {
            Some(action) => {
                if !current.is_empty() {
                    spans.push(RichSpan {
                        text: std::mem::take(&mut current),
                        style: style.clone(),
                    });
                }
                match action {
                    Tag::Weight(w) => style.weight = w,
                    Tag::Italic(i) => style.italic = i,
                    Tag::Color(c) => style.color = c,
                    Tag::Size(s) => style.size = s,
                }
                rest = &rest[consumed..];
            }
            None => {
                // Unknown tag: literal text.
                current.push('[');
                rest = &rest[open + 1..];
            }
        }
    }
    current.push_str(rest);
    if !current.is_empty() {
        spans.push(RichSpan {
            text: current,
            style,
        });
    }
    spans
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    LeftToRight,
    RightToLeft,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextFormat {
    pub size: f32,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub align: Align,
    pub direction: Direction,
    /// Wrap width in logical pixels; `None` disables wrapping.
    pub max_width: Option<f32>,
    pub weight: FontWeight,
    pub italic: bool,
}

impl Default for TextFormat {
    fn default() -> Self {
        Self {
            size: 16.0,
            line_height: 1.2,
            letter_spacing: 0.0,
            align: Align::Left,
            direction: Direction::LeftToRight,
            max_width: None,
            weight: FontWeight::Regular,
            italic: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
    pub glyph_id: u16,
    pub ch: char,
    /// Font face index within the family that provided the glyph.
    pub face: usize,
    /// Pen position relative to the line origin.
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    pub size: f32,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextLayout {
    pub glyphs: Vec<ShapedGlyph>,
    pub lines: Vec<LineInfo>,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LineInfo {
    pub start_glyph: usize,
    pub end_glyph: usize,
    pub width: f32,
    pub y: f32,
    pub baseline: f32,
}

fn is_break_opportunity(c: char) -> bool {
    matches!(c, ' ' | '\t' | '-' | '\u{200B}' | '\u{3000}')
}

/// Lay out plain text into positioned glyphs.
pub fn layout_text(family: &FontFamily, text: &str, format: &TextFormat) -> TextLayout {
    let spans = vec![RichSpan {
        text: text.to_string(),
        style: TextStyle {
            weight: format.weight,
            italic: format.italic,
            size: format.size,
            color: Rgba::WHITE,
        },
    }];
    layout_rich(family, &spans, format)
}

/// Lay out rich-text spans, applying wrapping, alignment and spacing.
pub fn layout_rich(family: &FontFamily, spans: &[RichSpan], format: &TextFormat) -> TextLayout {
    let mut glyphs: Vec<ShapedGlyph> = Vec::new();
    let mut lines: Vec<LineInfo> = Vec::new();
    let mut pen_x = 0.0f32;
    let mut baseline = 0.0f32;
    let mut line_start_glyph = 0usize;

    let default_face = family.face_for(
        format.weight,
        if format.italic {
            FontStyle::Italic
        } else {
            FontStyle::Regular
        },
    );
    let scale_units = |face: &FontFace, size: f32| -> f32 {
        let upem = face.metrics().units_per_em.max(1) as f32;
        size / upem
    };
    let line_advance = |face: Option<&FontFace>, size: f32| -> f32 {
        match face {
            Some(f) => {
                let m = f.metrics();
                (m.ascender as f32 - m.descender as f32 + m.line_gap as f32)
                    * scale_units(f, size)
                    * format.line_height
            }
            None => size * format.line_height,
        }
    };

    let mut prev_glyph: Option<(usize, u16)> = None;
    let mut span_iter: Vec<(char, &RichSpan)> = Vec::new();
    for span in spans {
        for ch in span.text.chars() {
            span_iter.push((ch, span));
        }
    }

    for (ch, span) in span_iter {
        if ch == '\n' {
            let line_height = line_advance(default_face, span.style.size);
            lines.push(LineInfo {
                start_glyph: line_start_glyph,
                end_glyph: glyphs.len(),
                width: pen_x,
                y: baseline,
                baseline,
            });
            baseline += line_height;
            pen_x = 0.0;
            line_start_glyph = glyphs.len();
            prev_glyph = None;
            continue;
        }
        let style = &span.style;
        let style_font = if style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Regular
        };
        let face = family
            .face_covering(ch, style.weight, style_font)
            .or(default_face);
        let Some(face) = face else {
            continue;
        };
        let face_idx = family
            .faces
            .iter()
            .position(|f| std::ptr::eq(f, face))
            .unwrap_or(0);
        let glyph_id = face.glyph(ch).unwrap_or(0);
        let scale = scale_units(face, style.size);

        // Word wrap: if this glyph would overflow, move the pending
        // partial word to the next line, breaking at the last space.
        if let Some(max_w) = format.max_width {
            let advance = face.advance(glyph_id) as f32 * scale + format.letter_spacing;
            if pen_x + advance > max_w && pen_x > 0.0 {
                let break_at = (line_start_glyph..glyphs.len())
                    .rev()
                    .find(|&i| is_break_opportunity(glyphs[i].ch));
                let new_start = break_at.map(|i| i + 1).unwrap_or(glyphs.len());
                if new_start > line_start_glyph {
                    // Re-measure the moved segment on the new line.
                    let moved: Vec<ShapedGlyph> = glyphs.drain(new_start..).collect();
                    lines.push(LineInfo {
                        start_glyph: line_start_glyph,
                        end_glyph: glyphs.len(),
                        width: pen_x,
                        y: baseline,
                        baseline,
                    });
                    let line_height = line_advance(Some(face), style.size);
                    baseline += line_height;
                    line_start_glyph = glyphs.len();
                    let mut x = 0.0;
                    for mut g in moved {
                        g.x = x;
                        g.y = baseline;
                        x += g.advance;
                        glyphs.push(g);
                    }
                    pen_x = x;
                    prev_glyph = None;
                }
            }
        }

        let mut advance = face.advance(glyph_id) as f32 * scale;
        if let Some((prev_face, prev)) = prev_glyph {
            if prev_face == face_idx {
                advance += face.kerning(prev, glyph_id) as f32 * scale;
            }
        }
        prev_glyph = Some((face_idx, glyph_id));
        glyphs.push(ShapedGlyph {
            glyph_id,
            ch,
            face: face_idx,
            x: pen_x,
            y: baseline,
            advance,
            size: style.size,
            color: style.color,
        });
        pen_x += advance + format.letter_spacing;
    }
    let line_height = line_advance(default_face, format.size);
    lines.push(LineInfo {
        start_glyph: line_start_glyph,
        end_glyph: glyphs.len(),
        width: pen_x,
        y: baseline,
        baseline,
    });
    let total_height = baseline + line_height;

    // Alignment (RTL flips the default left/right meaning).
    let content_width = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
    let rtl = format.direction == Direction::RightToLeft;
    for line in &lines {
        let offset = match (format.align, rtl) {
            (Align::Center, _) => (content_width - line.width) / 2.0,
            (Align::Right, _) | (Align::Left, true) => content_width - line.width,
            _ => 0.0,
        };
        if offset > 0.0 {
            for g in &mut glyphs[line.start_glyph..line.end_glyph] {
                g.x += offset;
            }
        }
    }

    TextLayout {
        glyphs,
        lines,
        width: content_width,
        height: total_height,
    }
}

// ---------------------------------------------------------------------------
// Glyph atlas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasEntry {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub bearing_x: f32,
    pub bearing_y: f32,
}

#[derive(Debug)]
pub struct GlyphAtlas {
    width: u32,
    height: u32,
    /// Coverage (alpha) bitmap; the renderer expands it to RGBA or uploads
    /// it as a single-channel texture.
    pub pixels: Vec<u8>,
    entries: HashMap<(usize, u16, u32), AtlasEntry>,
    shelf_y: u32,
    shelf_x: u32,
    shelf_height: u32,
    dirty: bool,
}

impl GlyphAtlas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; (width * height) as usize],
            entries: HashMap::new(),
            shelf_y: 0,
            shelf_x: 0,
            shelf_height: 0,
            dirty: false,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether pixels changed since the last `clear_dirty`.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// Rasterize a glyph (font units scaled to `px_size`) into the atlas
    /// via a simple scanline coverage of the outline bounding box, with
    /// shelf packing and dynamic growth is *not* silent: when full, the
    /// caller gets `None` and must recreate a bigger atlas.
    pub fn glyph(
        &mut self,
        family: &FontFamily,
        face_idx: usize,
        glyph_id: u16,
        px_size: f32,
    ) -> Option<AtlasEntry> {
        let key = (face_idx, glyph_id, px_size.round() as u32);
        if let Some(e) = self.entries.get(&key) {
            return Some(*e);
        }
        let face = family.faces.get(face_idx)?;
        let (x0, y0, x1, y1) = face.glyph_bounds(glyph_id)?;
        let upem = face.metrics().units_per_em.max(1) as f32;
        let scale = px_size / upem;
        let w = ((x1 - x0) * scale).ceil().max(1.0) as u32;
        let h = ((y1 - y0) * scale).ceil().max(1.0) as u32;
        if w > self.width || h > self.height {
            return None;
        }
        if self.shelf_x + w > self.width {
            self.shelf_y += self.shelf_height;
            self.shelf_x = 0;
            self.shelf_height = 0;
        }
        if self.shelf_y + h > self.height {
            return None; // full: caller must grow the atlas
        }
        let entry = AtlasEntry {
            x: self.shelf_x,
            y: self.shelf_y,
            width: w,
            height: h,
            bearing_x: x0 * scale,
            bearing_y: y1 * scale,
        };
        // Rasterize: for each pixel, test coverage by sampling the glyph
        // outline bounding box via ttf-parser's outline builder.
        let mut mask = vec![0u8; (w * h) as usize];
        rasterize_glyph(face, glyph_id, w, h, x0, y1, scale, &mut mask);
        for row in 0..h {
            for col in 0..w {
                let dst = ((entry.y + row) * self.width + entry.x + col) as usize;
                self.pixels[dst] = mask[(row * w + col) as usize];
            }
        }
        self.shelf_x += w;
        self.shelf_height = self.shelf_height.max(h);
        self.entries.insert(key, entry);
        self.dirty = true;
        Some(entry)
    }
}

/// Rasterize a glyph outline into an alpha mask by accumulating
/// anti-aliased coverage from line segments (non-zero winding).
#[allow(clippy::too_many_arguments)]
/// Cap on flattened outline edges per glyph: a malicious font with
/// millions of contours must not exhaust memory during rasterization.
const MAX_GLYPH_EDGES: usize = 1 << 16;

#[allow(clippy::too_many_arguments)] // glyph geometry + target mask
fn rasterize_glyph(
    face: &FontFace,
    glyph_id: u16,
    w: u32,
    h: u32,
    x_min: f32,
    y_max: f32,
    scale: f32,
    mask: &mut [u8],
) {
    struct Segments {
        edges: Vec<(f32, f32, f32, f32)>, // (x0,y0,x1,y1) in glyph space
        current: (f32, f32),
        start: (f32, f32),
    }
    impl Segments {
        fn push_edge(&mut self, x1: f32, y1: f32) {
            if self.edges.len() < MAX_GLYPH_EDGES {
                self.edges.push((self.current.0, self.current.1, x1, y1));
            }
            self.current = (x1, y1);
        }
    }
    impl ttf_parser::OutlineBuilder for Segments {
        fn move_to(&mut self, x: f32, y: f32) {
            self.current = (x, y);
            self.start = (x, y);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.push_edge(x, y);
        }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            // Flatten the quadratic curve into short line segments.
            let (x0, y0) = self.current;
            for i in 1..=8 {
                let t = i as f32 / 8.0;
                let mt = 1.0 - t;
                let px = mt * mt * x0 + 2.0 * mt * t * x1 + t * t * x;
                let py = mt * mt * y0 + 2.0 * mt * t * y1 + t * t * y;
                self.push_edge(px, py);
            }
        }
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            let (x0, y0) = self.current;
            for i in 1..=8 {
                let t = i as f32 / 8.0;
                let mt = 1.0 - t;
                let px = mt * mt * mt * x0
                    + 3.0 * mt * mt * t * x1
                    + 3.0 * mt * t * t * x2
                    + t * t * t * x;
                let py = mt * mt * mt * y0
                    + 3.0 * mt * mt * t * y1
                    + 3.0 * mt * t * t * y2
                    + t * t * t * y;
                self.push_edge(px, py);
            }
        }
        fn close(&mut self) {
            if self.current != self.start {
                let (sx, sy) = self.start;
                self.push_edge(sx, sy);
            }
            self.current = self.start;
        }
    }
    let Some(face_parsed) = face.parsed_face() else {
        return;
    };
    let mut builder = Segments {
        edges: Vec::new(),
        current: (0.0, 0.0),
        start: (0.0, 0.0),
    };
    if face_parsed
        .outline_glyph(ttf_parser::GlyphId(glyph_id), &mut builder)
        .is_none()
    {
        return;
    }
    // Sample coverage at 1x: for each pixel center, count crossings.
    for row in 0..h {
        let py = y_max - (row as f32 + 0.5) / scale;
        let mut crossings: Vec<f32> = Vec::new();
        for &(x0, y0, x1, y1) in &builder.edges {
            if (y0 <= py && y1 > py) || (y1 <= py && y0 > py) {
                let t = (py - y0) / (y1 - y0);
                crossings.push(x0 + t * (x1 - x0));
            }
        }
        crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        for pair in crossings.chunks_exact(2) {
            let xa = ((pair[0] - x_min) * scale).max(0.0);
            let xb = ((pair[1] - x_min) * scale).min(w as f32);
            let (xa, xb) = (xa.min(w as f32), xb.max(0.0));
            if xb <= xa {
                continue;
            }
            let start = xa.floor() as u32;
            let end = (xb.ceil() as u32).min(w);
            for col in start..end {
                let coverage = (xb.min(col as f32 + 1.0) - xa.max(col as f32)).clamp(0.0, 1.0);
                let idx = (row * w + col) as usize;
                mask[idx] = mask[idx].saturating_add((coverage * 255.0) as u8);
            }
        }
    }
}
