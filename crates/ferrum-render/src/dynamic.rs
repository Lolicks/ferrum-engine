//! DX11 orthographic point-light pass for two spherical objects and a relief plane.
//! See docs/DYNAMIC_LIGHT.md for the coordinate system and bounds.

use ferrum_facade::PipelineDesc;

/// XYZ and power for the light, XYZ and radius for each sphere.
#[derive(Clone, Copy, Debug)]
pub struct Scene {
    pub lamp: [f32; 4],
    pub objects: [[f32; 4]; 2],
}

/// Both 12-bit fields fit exactly into the 24-bit significand of a float.
fn pair(a: f32, b: f32) -> f32 {
    let encode = |x: f32| ((x + 2.0) * 1024.0).round().min(4095.0);
    encode(a) * 4096.0 + encode(b)
}

impl Scene {
    /// Returns one textured fullscreen triangle. Invalid input is rejected.
    /// The returned buffer can be compared with the previous frame to skip uploads.
    pub fn vertices(&self) -> Option<[f32; 24]> {
        let mut result = [0.0; 24];
        let mut params = [0.0; 6];
        for (i, v) in [self.lamp, self.objects[0], self.objects[1]]
            .into_iter()
            .enumerate()
        {
            if !v.iter().all(|x| (-2.0..2.0).contains(x)) || v[3] < 0.0 {
                return None;
            }
            if i > 0 && (v[3] < 1.0 / 1024.0 || v[2] < v[3]) {
                return None;
            }
            params[i * 2] = pair(v[0], v[1]);
            params[i * 2 + 1] = pair(v[2], v[3]);
        }
        for (vertex, xy) in result
            .chunks_exact_mut(8)
            .zip([[-1.0, 1.0], [3.0, 1.0], [-1.0, -3.0]])
        {
            vertex[..2].copy_from_slice(&xy);
            vertex[2..].copy_from_slice(&params);
        }
        Some(result)
    }
}

/// Bind a linear UNORM relief texture and wrapping sampler at slot zero.
pub fn pipeline() -> PipelineDesc {
    const SRC: &[u8] = include_bytes!("dynamic.hlsl");
    PipelineDesc {
        vertex_stride: 32,
        vertex_shader: SRC.as_ptr(),
        vertex_shader_len: SRC.len() as u64,
        fragment_shader: SRC.as_ptr(),
        fragment_shader_len: SRC.len() as u64,
        ..PipelineDesc::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_coordinates_round_trip() {
        for i in 0..4096 {
            let a = i as f32 / 1024.0 - 2.0;
            let b = (4095 - i) as f32 / 1024.0 - 2.0;
            let p = pair(a, b);
            let hi = (p / 4096.0).floor();
            assert_eq!(hi / 1024.0 - 2.0, a);
            assert_eq!((p - hi * 4096.0) / 1024.0 - 2.0, b);
        }
    }

    #[test]
    fn movement_updates_all_vertices_and_rejects_invalid_input() {
        let mut scene = Scene {
            lamp: [0.0, 0.0, 1.5, 1.0],
            objects: [[0.0, 0.0, 0.3, 0.2], [0.6, 0.0, 0.4, 0.3]],
        };
        let before = scene.vertices().unwrap();
        scene.lamp[0] = 0.5;
        let after = scene.vertices().unwrap();
        for i in [2, 10, 18] {
            assert_ne!(before[i], after[i]);
            assert_eq!(after[i], after[2]);
        }
        scene.objects[0][3] = 0.0;
        assert!(scene.vertices().is_none());
        scene.objects[0][3] = f32::NAN;
        assert!(scene.vertices().is_none());
    }
}
