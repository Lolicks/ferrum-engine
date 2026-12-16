//! `SoftwareRenderer::draw_shaped_text` over a real TTF (Arial fixture
//! from ferrum-text, base64) — Latin + Cyrillic glyphs must land in
//! the framebuffer and populate the atlas.

use ferrum_render::{
    FontFace, FontFamily, GlyphAtlas, SoftwareRenderer, TextFormat, layout_text,
};

fn arial() -> Vec<u8> {
    let b64 = include_str!("../../ferrum-text/tests/fixtures/arial.ttf.b64");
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

#[test]
fn shaped_text_draws_pixels_and_populates_atlas() {
    let mut family = FontFamily::new("Arial");
    family.add_face(FontFace::from_bytes(arial(), 0).expect("Arial parses"));
    let format = TextFormat {
        size: 32.0,
        ..TextFormat::default()
    };
    let layout = layout_text(&family, "Привет Hi", &format);
    assert!(!layout.glyphs.is_empty(), "layout produced no glyphs");

    let mut renderer = SoftwareRenderer::new(320, 64);
    renderer.clear([0, 0, 0, 255]);
    let mut atlas = GlyphAtlas::new(512, 512);
    renderer.draw_shaped_text(&family, &mut atlas, &layout, [8.0, 40.0]);

    assert!(!atlas.is_empty(), "atlas rasterized no glyphs");
    let lit = renderer
        .pixels()
        .chunks_exact(4)
        .filter(|p| p[0] > 0 || p[1] > 0 || p[2] > 0)
        .count();
    assert!(lit > 20, "expected visible glyph pixels, got {lit}");
}
