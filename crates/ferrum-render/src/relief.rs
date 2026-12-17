//! One-fetch relief materials for the DX11 textured vertex layout.
//! Bake once when the height field changes. All distances are in texels.

use ferrum_facade::PipelineDesc;

/// Use on DX11 with a linear RGBA8_UNORM texture and a wrapping linear sampler.
/// Vertices contain clip XY, UV, linear albedo RGB and roughness (0..1).
pub fn pipeline() -> PipelineDesc {
    const PS: &[u8] = include_bytes!("relief.hlsl");
    PipelineDesc {
        vertex_stride: 32,
        fragment_shader: PS.as_ptr(),
        fragment_shader_len: PS.len() as u64,
        ..PipelineDesc::default()
    }
}

/// Pack tangent normal XY, local ambient visibility and soft directional
/// self-shadow into RGBA. White is high. The tile repeats in both axes.
/// The light rises 0.75 texel per diagonal step towards the upper left.
/// Invalid dimensions, storage length or height range return None.
pub fn bake(width: u32, height: u32, heights: &[u8], depth: f32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let count = w.checked_mul(h)?;
    if count == 0 || heights.len() != count || !depth.is_finite() || depth < 0.0 {
        return None;
    }
    let mut packed = Vec::with_capacity(count.checked_mul(4)?);
    let scale = depth / 255.0;
    let sample = |x: usize, y: usize| heights[y * w + x] as f32 * scale;
    let encode = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    for y in 0..h {
        for x in 0..w {
            let z = sample(x, y);
            let l = sample((x + w - 1) % w, y);
            let r = sample((x + 1) % w, y);
            let u = sample(x, (y + h - 1) % h);
            let d = sample(x, (y + 1) % h);
            let nx = (l - r) * 0.5;
            let ny = (u - d) * 0.5;
            let inv = 127.0 / (1.0 + nx * nx + ny * ny).sqrt();
            let cavity = [l, r, u, d].iter().map(|v| (v - z).max(0.0)).sum::<f32>();
            let ambient = 1.0 / (1.0 + 0.125 * cavity);
            let mut sun = 1.0f32;
            let (mut sx, mut sy) = (x, y);
            for step in 1..=16 {
                let rise = 0.75 * step as f32;
                if z + rise >= depth {
                    break;
                }
                sx = if sx == 0 { w - 1 } else { sx - 1 };
                sy = if sy == 0 { h - 1 } else { sy - 1 };
                let blocker = sample(sx, sy) - z - rise;
                sun = sun.min(1.0 - blocker / (0.5 + 0.12 * step as f32));
                if sun <= 0.0 {
                    break;
                }
            }
            packed.extend_from_slice(&[
                (128.0 + nx * inv).round() as u8,
                (128.0 + ny * inv).round() as u8,
                encode(ambient),
                encode(sun),
            ]);
        }
    }
    Some(packed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_tile_has_no_occlusion() {
        assert_eq!(bake(1, 1, &[77], 6.0).unwrap(), [128, 128, 255, 255]);
        assert_eq!(pipeline().vertex_stride, 32);
        assert!(pipeline().fragment_shader_len > 0);
    }

    #[test]
    fn ridge_casts_across_wrapped_corner() {
        let mut field = [0; 25];
        field[24] = 255;
        let map = bake(5, 5, &field, 2.0).unwrap();
        assert_eq!(map[3], 0);
        assert_eq!(map[4 * 24 + 3], 255);
        assert!(map[4 * 23] < 128);
        assert!(map[4 * 23 + 2] < 255);
        assert_eq!(map[4 * 12 + 3], 255);
    }

    #[test]
    fn reject_invalid_data() {
        assert!(bake(0, 1, &[], 1.0).is_none());
        assert!(bake(2, 1, &[1], 1.0).is_none());
        assert!(bake(1, 1, &[1], f32::NAN).is_none());
        assert!(bake(1, 1, &[1], -1.0).is_none());
    }
}
