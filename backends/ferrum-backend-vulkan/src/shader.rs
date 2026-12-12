//! Built-in WGSL shaders compiled to SPIR-V at pipeline creation (naga),
//! plus the CPU sprite packing helper shared with games using this backend
//! through its rlib.

/// Triangle pipeline shaders (positions from the vertex buffer, gradient).
pub const TRIANGLE_WGSL: &str = r#"
struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec3<f32>,
};

@vertex
fn vs(@location(0) p: vec2<f32>) -> VSOut {
    var o: VSOut;
    o.pos = vec4<f32>(p, 0.0, 1.0);
    o.color = vec3<f32>(p * 0.5 + vec2<f32>(0.5), 0.0);
    return o;
}

@fragment
fn fs(i: VSOut) -> @location(0) vec4<f32> {
    return vec4<f32>(i.color, 1.0);
}
"#;

/// Instanced sprite shaders. Location 0 is the per-vertex unit-quad corner,
/// locations 1..3 are per-instance (offset, scale, tint) — see
/// [`pack_sprites`] for the packed buffer layout.
pub const SPRITE_WGSL: &str = r#"
struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) tint: vec4<f32>,
};

@vertex
fn vs(
    @location(0) corner: vec2<f32>,
    @location(1) offset: vec2<f32>,
    @location(2) scale: vec2<f32>,
    @location(3) tint: vec4<f32>,
) -> VSOut {
    var o: VSOut;
    let world = offset + corner * scale;
    o.pos = vec4<f32>(world, 0.0, 1.0);
    o.tint = tint;
    return o;
}

@fragment
fn fs(i: VSOut) -> @location(0) vec4<f32> {
    return i.tint;
}
"#;

/// Compile one WGSL module containing `vs`/`fs` entry points to SPIR-V words.
pub fn compile_wgsl_to_spirv(source: &str) -> Result<Vec<u32>, String> {
    let module =
        naga::front::wgsl::parse_str(source).map_err(|e| format!("WGSL parse error: {e}"))?;
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .map_err(|e| format!("WGSL validation error: {e}"))?;
    let options = naga::back::spv::Options::default();
    naga::back::spv::write_vec(&module, &info, &options, None)
        .map_err(|e| format!("SPIR-V generation error: {e}"))
}

/// Built-in shader words for the triangle (`instanced == false`) or sprite
/// (`instanced == true`) pipeline.
pub fn builtin_spirv(instanced: bool) -> Result<Vec<u32>, String> {
    if instanced {
        compile_wgsl_to_spirv(SPRITE_WGSL)
    } else {
        compile_wgsl_to_spirv(TRIANGLE_WGSL)
    }
}

/// One sprite instance in the packed instance section.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteInstance {
    pub offset: [f32; 2],
    pub scale: [f32; 2],
    pub tint: [f32; 4],
}

/// Bytes per instance: offset(8) + scale(8) + tint(16).
pub const SPRITE_INSTANCE_STRIDE: u32 = 32;

/// Unit quad corners (two triangles), counter-clockwise.
pub const SPRITE_QUAD_CORNERS: [[f32; 2]; 6] = [
    [-0.5, -0.5],
    [0.5, -0.5],
    [0.5, 0.5],
    [-0.5, -0.5],
    [0.5, 0.5],
    [-0.5, 0.5],
];

/// Pack the shared quad vertex section followed by per-instance data into
/// one buffer image for an instanced pipeline created with
/// `instance_data_offset` set to the returned offset.
pub fn pack_sprites(sprites: &[SpriteInstance]) -> (Vec<u8>, u64) {
    let mut out: Vec<u8> = Vec::with_capacity(
        SPRITE_QUAD_CORNERS.len() * 8 + sprites.len() * SPRITE_INSTANCE_STRIDE as usize,
    );
    for corner in SPRITE_QUAD_CORNERS {
        out.extend_from_slice(&corner[0].to_le_bytes());
        out.extend_from_slice(&corner[1].to_le_bytes());
    }
    let instance_offset = out.len() as u64;
    for s in sprites {
        for v in s.offset.iter().chain(s.scale.iter()).chain(s.tint.iter()) {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    (out, instance_offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_shaders_compile_to_spirv() {
        for instanced in [false, true] {
            let words = builtin_spirv(instanced).expect("builtin shader must compile");
            assert!(!words.is_empty());
            assert_eq!(words[0], 0x0723_0203, "SPIR-V magic");
        }
    }

    #[test]
    fn pack_sprites_layout() {
        let sprites = [
            SpriteInstance {
                offset: [1.0, 2.0],
                scale: [3.0, 4.0],
                tint: [1.0, 0.0, 0.0, 1.0],
            },
            SpriteInstance {
                offset: [-1.0, 0.0],
                scale: [1.0, 1.0],
                tint: [0.0, 1.0, 0.0, 0.5],
            },
        ];
        let (bytes, instance_offset) = pack_sprites(&sprites);
        assert_eq!(instance_offset, 48); // 6 corners * 8 bytes
        assert_eq!(bytes.len(), 48 + 2 * 32);
        let read_f32 = |off: usize| f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        assert_eq!(read_f32(0), -0.5); // first corner x
        assert_eq!(read_f32(48), 1.0); // instance0 offset.x
        assert_eq!(read_f32(48 + 8), 3.0); // instance0 scale.x
        assert_eq!(read_f32(48 + 16), 1.0); // instance0 tint.r
        assert_eq!(read_f32(48 + 32 + 4), 0.0); // instance1 offset.y
    }
}
