//! Real-font integration tests: Arial (TTF, licensed font shipped as a
//! base64 fixture) covers Latin, Cyrillic and Greek, so shaping, kerning,
//! wrapping and the glyph atlas are exercised against real outlines.

use ferrum_text::{
    Align, Direction, FontFace, FontFamily, FontWeight, GlyphAtlas, Rgba, TextFormat, layout_rich,
    layout_text, parse_rich_text,
};

fn arial() -> Vec<u8> {
    let b64 = include_str!("fixtures/arial.ttf.b64");
    let table: Vec<i8> = (0..128)
        .map(|c| match c as u8 {
            b'A'..=b'Z' => (c as u8 - b'A') as i8,
            b'a'..=b'z' => (c as u8 - b'a' + 26) as i8,
            b'0'..=b'9' => (c as u8 - b'0' + 52) as i8,
            b'+' => 62,
            b'/' => 63,
            _ => -1,
        })
        .collect();
    let bytes = b64.as_bytes();
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &c in bytes {
        if c == b'=' {
            break;
        }
        let v = table[c as usize];
        if v < 0 {
            continue;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn family() -> FontFamily {
    let mut family = FontFamily::new("Arial");
    let face = FontFace::from_bytes(arial(), 0).expect("Arial parses");
    family.add_face(face);
    family
}

#[test]
fn loads_real_ttf_and_reports_metrics() {
    let family = family();
    let face = family
        .face_for(FontWeight::Regular, ferrum_text::FontStyle::Regular)
        .unwrap();
    let m = face.metrics();
    assert!(m.units_per_em > 0);
    assert!(m.ascender > 0);
    assert!(m.descender < 0);
    assert!(face.family().contains("Arial"), "family: {}", face.family());
}

#[test]
fn covers_latin_cyrillic_and_unicode() {
    let family = family();
    let face = family
        .face_for(FontWeight::Regular, ferrum_text::FontStyle::Regular)
        .unwrap();
    for ch in ['A', 'z', '0', 'Ж', 'я', 'Ё', '😀'] {
        println!("{ch}: {}", face.has_glyph(ch));
    }
    // Arial has Latin and Cyrillic; the emoji is not covered.
    assert!(face.has_glyph('A'));
    assert!(face.has_glyph('Ж'));
    assert!(!face.has_glyph('😀'));
}

#[test]
fn layouts_latin_and_cyrillic_text() {
    let family = family();
    let latin = layout_text(&family, "Hello", &TextFormat::default());
    assert_eq!(latin.glyphs.len(), 5);
    assert_eq!(latin.lines.len(), 1);
    assert!(latin.width > 0.0);
    // Advances are strictly increasing positions.
    for pair in latin.glyphs.windows(2) {
        assert!(pair[1].x > pair[0].x);
    }

    let cyrillic = layout_text(&family, "Привет, мир!", &TextFormat::default());
    assert_eq!(cyrillic.glyphs.len(), "Привет, мир!".chars().count());
    assert!(cyrillic.width > 0.0);
    assert!(
        cyrillic.glyphs.iter().all(|g| g.glyph_id != 0),
        "all Cyrillic glyphs resolve"
    );
}

#[test]
fn wraps_long_lines_at_spaces() {
    let family = family();
    let format = TextFormat {
        size: 16.0,
        max_width: Some(80.0),
        ..TextFormat::default()
    };
    let layout = layout_text(&family, "the quick brown fox jumps", &format);
    assert!(layout.lines.len() > 1, "text must wrap: {:?}", layout.lines);
    for line in &layout.lines {
        assert!(line.width <= 80.5, "line exceeds max width: {}", line.width);
    }
    // No glyph was lost in wrapping.
    assert_eq!(
        layout.glyphs.len(),
        "the quick brown fox jumps".chars().count()
    );
}

#[test]
fn explicit_newlines_and_line_height() {
    let family = family();
    let format = TextFormat {
        size: 20.0,
        line_height: 2.0,
        ..TextFormat::default()
    };
    let layout = layout_text(&family, "one\ntwo\nthree", &format);
    assert_eq!(layout.lines.len(), 3);
    let y: Vec<f32> = layout.lines.iter().map(|l| l.baseline).collect();
    assert!(y[0] < y[1] && y[1] < y[2]);
    // line_height scales the font's natural line spacing.
    let natural = layout_text(
        &family,
        "one\ntwo\nthree",
        &TextFormat {
            line_height: 1.0,
            ..format.clone()
        },
    );
    let ny: Vec<f32> = natural.lines.iter().map(|l| l.baseline).collect();
    let step = y[1] - y[0];
    let natural_step = ny[1] - ny[0];
    assert!(
        (step - natural_step * 2.0).abs() < 0.5,
        "line height applied: {y:?} vs {ny:?}"
    );
}

#[test]
fn alignment_center_right_and_rtl() {
    let family = family();
    let left = layout_text(&family, "abc", &TextFormat::default());
    let centered = layout_text(
        &family,
        "abc\na",
        &TextFormat {
            align: Align::Center,
            ..TextFormat::default()
        },
    );
    assert!(
        centered.glyphs[3].x > left.glyphs[0].x,
        "second line centered"
    );
    let right = layout_text(
        &family,
        "abc\na",
        &TextFormat {
            align: Align::Right,
            ..TextFormat::default()
        },
    );
    assert!(right.glyphs[3].x >= centered.glyphs[3].x);
    let rtl = layout_text(
        &family,
        "abc\na",
        &TextFormat {
            direction: Direction::RightToLeft,
            ..TextFormat::default()
        },
    );
    assert!(rtl.glyphs[3].x > 0.0, "rtl flips default alignment");
}

#[test]
fn letter_spacing_and_size_change_advances() {
    let family = family();
    let plain = layout_text(&family, "ab", &TextFormat::default());
    let spaced = layout_text(
        &family,
        "ab",
        &TextFormat {
            letter_spacing: 5.0,
            ..TextFormat::default()
        },
    );
    assert!((spaced.glyphs[1].x - plain.glyphs[1].x - 5.0).abs() < 0.01);
    let big = layout_text(
        &family,
        "ab",
        &TextFormat {
            size: 64.0,
            ..TextFormat::default()
        },
    );
    assert!(big.width > plain.width * 3.0);
}

#[test]
fn rich_text_parses_styles() {
    let spans = parse_rich_text("a[b]B[/b][color=#FF0000]red[/color][size=30]big[/size]");
    assert_eq!(spans.len(), 4);
    assert_eq!(spans[0].style.weight, FontWeight::Regular);
    assert_eq!(spans[1].style.weight, FontWeight::Bold);
    assert_eq!(spans[2].style.color, Rgba(255, 0, 0, 255));
    assert_eq!(spans[3].style.size, 30.0);
    // Unknown tags stay literal.
    let spans = parse_rich_text("x[unknown]y");
    assert_eq!(spans[0].text, "x[unknown]y");
    let family = family();
    let layout = layout_rich(&family, &spans, &TextFormat::default());
    assert!(!layout.glyphs.is_empty());
}

#[test]
fn glyph_atlas_packs_and_grows_dirty() {
    let family = family();
    let mut atlas = GlyphAtlas::new(128, 128);
    assert!(atlas.is_empty());
    let face_idx = 0;
    let g = family.face(face_idx).unwrap().glyph('A').unwrap();
    let entry = atlas.glyph(&family, face_idx, g, 24.0).expect("glyph fits");
    assert!(entry.width > 0 && entry.height > 0);
    assert!(atlas.is_dirty());
    atlas.clear_dirty();
    // Cached: same entry, not dirty again.
    let again = atlas.glyph(&family, face_idx, g, 24.0).unwrap();
    assert_eq!(entry, again);
    assert!(!atlas.is_dirty());
    // The mask has actual coverage (not an empty rectangle).
    let covered = (0..entry.height)
        .flat_map(|row| (0..entry.width).map(move |col| (row, col)))
        .filter(|&(row, col)| atlas.pixels[((entry.y + row) * 128 + entry.x + col) as usize] > 0)
        .count();
    assert!(
        covered > 10,
        "rasterized 'A' should have coverage, got {covered}"
    );
    // A tiny atlas reports full instead of silently dropping the glyph.
    let mut tiny = GlyphAtlas::new(4, 4);
    assert!(tiny.glyph(&family, face_idx, g, 24.0).is_none());
}
