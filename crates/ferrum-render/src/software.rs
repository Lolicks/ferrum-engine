//! CPU software rasterizer: renders real 2D and 3D scenes into an RGBA8
//! framebuffer with no GPU or graphics API.
//!
//! This is an actual rasterizer (edge-function triangle setup, span
//! scanlines, perspective-correct interpolation, z-buffer, near/far
//! clipping, texturing, vertex/fragment lighting), not a planning model.
//!
//! Conventions match the GPU backends so the same game code drives both:
//! - Clip space: x,y in [-w, w], z in [0, w] (DirectX-style), w > 0 in
//!   front of the camera. The viewport maps NDC to pixels with y growing
//!   downward (top-left origin).
//! - The facade vertex layouts are the same ones the GPU backends
//!   consume: stride 8 `POSITION f32x2`; stride 32
//!   `POSITION f32x2, TEXCOORD f32x2, COLOR f32x4`.
//!
//! Perspective-correct interpolation: with screen-space barycentrics
//! `b_i` and `q_i = 1/w_i`, the corrected weight is
//! `p_i = b_i*q_i / sum(b_j*q_j)`; attributes interpolate as `sum(p_i*a_i)`.
//! Depth (`z/w`) is affine in screen space and uses plain `b_i`.
//!
//! Optimizations: scanline rasterization, per-texture binding, dirty
//! regions for 2D and cheap early depth rejection.

use std::collections::HashMap;

use ferrum_core::math::{Mat4, Vec3, Vec4};

/// One RGBA8 color, channel order R,G,B,A.
pub type Rgba = [u8; 4];

// ---------------------------------------------------------------------------
// Framebuffer
// ---------------------------------------------------------------------------

/// CPU framebuffer with a depth buffer.
#[derive(Debug, Clone)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    color: Vec<u8>,
    depth: Vec<f32>,
}

/// Largest framebuffer dimension: window sizes are data, and the u32
/// arithmetic below (`w * h * 4`) would overflow or exhaust memory long
/// before this.
pub const MAX_FRAMEBUFFER_DIM: u32 = 16384;

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let (w, h) = (
            width.clamp(1, MAX_FRAMEBUFFER_DIM),
            height.clamp(1, MAX_FRAMEBUFFER_DIM),
        );
        // usize math: the product cannot overflow on 64-bit targets.
        let pixels = w as usize * h as usize;
        Self {
            width: w,
            height: h,
            color: vec![0; pixels * 4],
            depth: vec![f32::INFINITY; pixels],
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed RGBA8 rows.
    pub fn color(&self) -> &[u8] {
        &self.color
    }

    pub fn depth(&self) -> &[f32] {
        &self.depth
    }

    /// Resize, keeping nothing: buffers are reallocated.
    pub fn resize(&mut self, width: u32, height: u32) {
        *self = Self::new(width, height);
    }

    /// Fill the whole target with one color and reset depth.
    pub fn clear(&mut self, color: Rgba) {
        self.color
            .chunks_exact_mut(4)
            .for_each(|p| p.copy_from_slice(&color));
        self.depth.fill(f32::INFINITY);
    }

    /// Read one pixel (diagnostics/tests).
    pub fn pixel(&self, x: u32, y: u32) -> Rgba {
        if x >= self.width || y >= self.height {
            return [0; 4];
        }
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.color[i],
            self.color[i + 1],
            self.color[i + 2],
            self.color[i + 3],
        ]
    }

    /// Depth at a pixel (tests).
    pub fn depth_at(&self, x: u32, y: u32) -> f32 {
        if x >= self.width || y >= self.height {
            return f32::INFINITY;
        }
        self.depth[(y * self.width + x) as usize]
    }
}

// ---------------------------------------------------------------------------
// Textures and samplers
// ---------------------------------------------------------------------------

pub const TEXFILTER_NEAREST: u32 = 0;
pub const TEXFILTER_LINEAR: u32 = 1;
pub const TEXADDR_WRAP: u32 = 0;
pub const TEXADDR_CLAMP: u32 = 1;

/// RGBA8 2D texture, row-major, tightly packed.
#[derive(Debug, Clone, PartialEq)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Default for Texture {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            rgba: vec![255, 255, 255, 255],
        }
    }
}

impl Texture {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        assert_eq!(
            rgba.len(),
            (width as usize) * (height as usize) * 4,
            "texture data must be width*height*4 RGBA bytes"
        );
        Self {
            width,
            height,
            rgba,
        }
    }

    /// Solid color texture (tests/tinting).
    pub fn solid(width: u32, height: u32, color: Rgba) -> Self {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&color);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    #[inline]
    fn texel(&self, x: i32, y: i32, address: u32) -> Rgba {
        let (w, h) = (self.width as i32, self.height as i32);
        let (mut x, mut y) = (x, y);
        if address == TEXADDR_WRAP {
            x = x.rem_euclid(w);
            y = y.rem_euclid(h);
        } else {
            x = x.clamp(0, w - 1);
            y = y.clamp(0, h - 1);
        }
        let i = ((y * w + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Nearest-neighbor sample at normalized coordinates `(u, v)`.
    #[inline]
    pub fn sample_nearest(&self, u: f32, v: f32, address: u32) -> Rgba {
        let x = (u * self.width as f32).floor() as i32;
        let y = (v * self.height as f32).floor() as i32;
        self.texel(x, y, address)
    }

    /// Bilinear sample at normalized coordinates `(u, v)`.
    pub fn sample_linear(&self, u: f32, v: f32, address: u32) -> Rgba {
        let x = u * self.width as f32 - 0.5;
        let y = v * self.height as f32 - 0.5;
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        // Resolve each axis once for both rows and columns.
        #[inline]
        fn pair(base: i32, size: u32, address: u32) -> (usize, usize) {
            let last = size as usize - 1;
            if (base as usize) < last {
                return (base as usize, base as usize + 1);
            }
            if address != TEXADDR_WRAP {
                let edge = if base < 0 { 0 } else { last };
                return (edge, edge);
            }
            if size.is_power_of_two() {
                let first = base as usize & last;
                return (first, (first + 1) & last);
            }
            let first = base.rem_euclid(size as i32) as usize;
            (first, if first == last { 0 } else { first + 1 })
        }

        let (left, right) = pair(x0, self.width, address);
        let (row0, row1) = pair(y0, self.height, address);
        let read = |x: usize, y: usize| -> Rgba {
            let i = (y * self.width as usize + x) * 4;
            self.rgba[i..i + 4].try_into().unwrap()
        };
        let c00 = read(left, row0);
        let c10 = read(right, row0);
        let c01 = read(left, row1);
        let c11 = read(right, row1);
        let mut out = [0u8; 4];
        for i in 0..4 {
            let top = c00[i] as f32 * (1.0 - fx) + c10[i] as f32 * fx;
            let bot = c01[i] as f32 * (1.0 - fx) + c11[i] as f32 * fx;
            out[i] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
        }
        out
    }

    /// Mip chain (level 0 is this texture), each level box-filtered 2x2.
    /// Levels stop at 1x1.
    pub fn mip_chain(&self) -> Vec<Texture> {
        let mut levels = vec![self.clone()];
        while let Some(last) = levels.last() {
            if last.width <= 1 && last.height <= 1 {
                break;
            }
            let w = (last.width / 2).max(1);
            let h = (last.height / 2).max(1);
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let mut acc = [0u32; 4];
                    let mut n = 0u32;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let sx = (x * 2 + dx).min(last.width - 1);
                            let sy = (y * 2 + dy).min(last.height - 1);
                            let i = ((sy * last.width + sx) * 4) as usize;
                            for c in 0..4 {
                                acc[c] += last.rgba[i + c] as u32;
                            }
                            n += 1;
                        }
                    }
                    rgba.extend(acc.iter().map(|sum| (sum / n) as u8));
                }
            }
            levels.push(Texture::new(w, h, rgba));
        }
        levels
    }

    /// Trilinear sample through a mip chain at `lod` (0 = base level).
    pub fn sample_trilinear(
        &self,
        levels: &[Texture],
        u: f32,
        v: f32,
        lod: f32,
        address: u32,
    ) -> Rgba {
        if levels.is_empty() {
            return self.sample_linear(u, v, address);
        }
        let lod = lod.clamp(0.0, (levels.len() - 1) as f32);
        let l0 = lod.floor() as usize;
        let l1 = (l0 + 1).min(levels.len() - 1);
        let t = lod - l0 as f32;
        let a = levels[l0].sample_linear(u, v, address);
        if t <= 0.0 || l0 == l1 {
            return a;
        }
        let b = levels[l1].sample_linear(u, v, address);
        let mut out = [0u8; 4];
        for i in 0..4 {
            out[i] = (a[i] as f32 * (1.0 - t) + b[i] as f32 * t)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        out
    }
}

/// Sampler state used by textured draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sampler {
    pub filter: u32,
    pub address: u32,
}

impl Default for Sampler {
    fn default() -> Self {
        Self {
            filter: TEXFILTER_NEAREST,
            address: TEXADDR_CLAMP,
        }
    }
}

impl Sampler {
    #[inline]
    fn sample(&self, tex: &Texture, u: f32, v: f32) -> Rgba {
        if self.filter == TEXFILTER_LINEAR {
            tex.sample_linear(u, v, self.address)
        } else {
            tex.sample_nearest(u, v, self.address)
        }
    }
}

// ---------------------------------------------------------------------------
// Clip-space vertices
// ---------------------------------------------------------------------------

/// A vertex after the vertex stage: clip-space position plus the
/// attributes interpolated across the triangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipVertex {
    /// Clip-space position (x, y, z, w).
    pub position: [f32; 4],
    /// World-space position (lighting/fog).
    pub world: [f32; 3],
    /// World-space normal (lighting).
    pub normal: [f32; 3],
    /// Texture coordinates.
    pub uv: [f32; 2],
    /// Vertex color, linear RGBA in [0, 1].
    pub color: [f32; 4],
}

impl ClipVertex {
    pub fn new(position: [f32; 4]) -> Self {
        Self {
            position,
            world: [0.0; 3],
            normal: [0.0, 1.0, 0.0],
            uv: [0.0; 2],
            color: [1.0; 4],
        }
    }

    /// Signed distance of the position to a clip plane (>= 0 = inside).
    #[inline]
    fn plane_distance(&self, plane: usize) -> f32 {
        let [x, y, z, w] = self.position;
        match plane {
            0 => w + x, // left
            1 => w - x, // right
            2 => w + y, // bottom
            3 => w - y, // top
            4 => z,     // near (z >= 0, DirectX-style)
            _ => w - z, // far
        }
    }

    /// Linear interpolation toward `b` by `t`.
    fn lerp(&self, b: &Self, t: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let mut out = Self::new([0.0; 4]);
        for i in 0..4 {
            out.position[i] = mix(self.position[i], b.position[i]);
        }
        for i in 0..3 {
            out.world[i] = mix(self.world[i], b.world[i]);
            out.normal[i] = mix(self.normal[i], b.normal[i]);
        }
        for i in 0..2 {
            out.uv[i] = mix(self.uv[i], b.uv[i]);
        }
        for i in 0..4 {
            out.color[i] = mix(self.color[i], b.color[i]);
        }
        out
    }
}

/// Clip a polygon against the six frustum planes (Sutherland-Hodgman).
/// Returns an empty vec when the polygon is fully outside.
pub fn clip_polygon(polygon: &[ClipVertex]) -> Vec<ClipVertex> {
    // Fast path: полностью внутри — без копий и аллокаций на плоскость.
    let inside = |plane: usize| polygon.iter().all(|v| v.plane_distance(plane) >= 0.0);
    if (0..6).all(inside) {
        return polygon.to_vec();
    }
    let mut current: Vec<ClipVertex> = polygon.to_vec();
    for plane in 0..6 {
        if current.is_empty() {
            break;
        }
        let mut next = Vec::with_capacity(current.len() + 1);
        for i in 0..current.len() {
            let a = &current[i];
            let b = &current[(i + 1) % current.len()];
            let da = a.plane_distance(plane);
            let db = b.plane_distance(plane);
            let a_inside = da >= 0.0;
            let b_inside = db >= 0.0;
            if a_inside {
                next.push(*a);
            }
            if a_inside != b_inside {
                let t = da / (da - db);
                next.push(a.lerp(b, t));
            }
        }
        current = next;
    }
    current
}

// ---------------------------------------------------------------------------
// Rasterizer
// ---------------------------------------------------------------------------

/// Pixel viewport (x, y, width, height).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Viewport {
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
        }
    }
}

/// How a fragment's color is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shading {
    /// Interpolated vertex color (2D sprites, unlit meshes).
    Unlit,
    /// Flat color of the first vertex.
    Flat,
    /// Per-pixel Blinn-Phong from interpolated world position/normal.
    Phong,
}

/// Fragment blend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    /// Depth-tested opaque write.
    Opaque,
    /// Alpha-blended (`src over dst`); no depth write.
    Alpha,
    /// Alpha test: discard below the cutoff, else opaque.
    Mask(u8),
}

/// Per-draw state.
#[derive(Debug, Clone, Copy)]
pub struct DrawState {
    pub shading: Shading,
    pub blend: Blend,
    /// Backface culling.
    pub cull: bool,
    /// Fog color (linear RGB); disabled when `fog_density == 0` and
    /// `fog_end <= fog_start`.
    pub fog_color: [f32; 3],
    pub fog_density: f32,
    pub fog_start: f32,
    pub fog_end: f32,
    /// Depth write enable (alpha blending always disables it).
    pub write_depth: bool,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            shading: Shading::Unlit,
            blend: Blend::Opaque,
            cull: true,
            fog_color: [0.0; 3],
            fog_density: 0.0,
            fog_start: 0.0,
            fog_end: f32::MAX,
            write_depth: true,
        }
    }
}

/// Lighting inputs for `Shading::Phong`.
#[derive(Debug, Clone, Copy)]
pub struct LightSample {
    pub ambient: [f32; 3],
    /// Direction toward the (directional) light.
    pub dir_to_light: [f32; 3],
    pub dir_color: [f32; 3],
    /// Eye position for specular.
    pub eye: [f32; 3],
    pub specular: f32,
    pub shininess: f32,
}

impl LightSample {
    /// Warm key, cool fill and a soft highlight. Pass the camera's world position.
    pub fn studio(eye: [f32; 3]) -> Self {
        Self {
            eye,
            ambient: [0.29, 0.34, 0.44],
            dir_to_light: [-0.48, 0.8, 0.36],
            dir_color: [0.96, 0.81, 0.68],
            specular: 0.32,
            shininess: 36.0,
        }
    }
}

impl Default for LightSample {
    fn default() -> Self {
        Self {
            ambient: [0.1, 0.1, 0.1],
            dir_to_light: [0.0, 0.0, -1.0],
            dir_color: [0.9, 0.9, 0.9],
            eye: [0.0, 0.0, 0.0],
            specular: 0.0,
            shininess: 16.0,
        }
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `x.powf(exp)` for integral exponents (shininess) without the libm
/// call: exponentiation by squaring.
#[inline]
fn powi_fast(mut base: f32, exp: f32) -> f32 {
    let e = exp.max(0.0);
    let n = e as u32;
    if (n as f32 - e).abs() > 1e-6 {
        // Non-integer exponent: keep the exact result.
        return base.powf(e);
    }
    let mut acc = 1.0f32;
    let mut k = n;
    while k > 0 {
        if k & 1 == 1 {
            acc *= base;
        }
        base *= base;
        k >>= 1;
    }
    acc
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len > 1e-8 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn to_u8(c: f32) -> u8 {
    (c * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Rasterize one 2D sprite (pixel coordinates -> NDC through the
/// viewport, y flipped) into `fb`. Free function so callers can borrow a
/// texture from the renderer while mutating only the framebuffer.
fn draw_sprite_into(
    fb: &mut Framebuffer,
    viewport: Viewport,
    texture: &Texture,
    sprite: &SoftwareSprite,
    sampler: Sampler,
) {
    let [px, py] = sprite.position;
    let [sw, sh] = sprite.size;
    let (s, c) = sprite.rotation.sin_cos();
    let cx = px + sw * 0.5;
    let cy = py + sh * 0.5;
    let corner = |dx: f32, dy: f32| -> (f32, f32) {
        let rx = dx * c - dy * s;
        let ry = dx * s + dy * c;
        (cx + rx, cy + ry)
    };
    let (x0, y0) = corner(-sw * 0.5, -sh * 0.5);
    let (x1, y1) = corner(sw * 0.5, -sh * 0.5);
    let (x2, y2) = corner(sw * 0.5, sh * 0.5);
    let (x3, y3) = corner(-sw * 0.5, sh * 0.5);
    let [u0, v0, u1, v1] = sprite.uv;
    let tris = [
        (
            [(x0, y0), (x1, y1), (x2, y2)],
            [(u0, v0), (u1, v0), (u1, v1)],
        ),
        (
            [(x0, y0), (x2, y2), (x3, y3)],
            [(u0, v0), (u1, v1), (u0, v1)],
        ),
    ];
    let tint = sprite.color;
    let to_ndc = |(x, y): (f32, f32)| -> (f32, f32) {
        (
            (x - viewport.x) / viewport.width * 2.0 - 1.0,
            1.0 - (y - viewport.y) / viewport.height * 2.0,
        )
    };
    let mut raster = Rasterizer::new(fb);
    raster.set_viewport(viewport);
    raster.set_texture(Some(texture));
    raster.set_sampler(sampler);
    raster.set_state(DrawState {
        shading: Shading::Unlit,
        blend: Blend::Alpha,
        cull: false,
        write_depth: false,
        ..DrawState::default()
    });
    for (pos, uv) in tris {
        let mut verts = [ClipVertex::new([0.0; 4]); 3];
        for k in 0..3 {
            let (nx, ny) = to_ndc(pos[k]);
            verts[k] = ClipVertex::new([nx, ny, 0.0, 1.0]);
            verts[k].uv = [uv[k].0, uv[k].1];
            verts[k].color = tint;
        }
        raster.draw_triangle(verts[0], verts[1], verts[2]);
    }
}

/// `src over dst` for 4 channels with one alpha.
#[inline]
fn blend_over(dst: &mut [u8; 4], src: Rgba, alpha: u8) {
    if alpha == 255 {
        *dst = src;
        return;
    }
    if alpha == 0 {
        return;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    for i in 0..4 {
        dst[i] = ((src[i] as u32 * a + dst[i] as u32 * inv + 127) / 255) as u8;
    }
}

/// A vertex projected to screen space.
#[derive(Debug, Clone, Copy)]
struct ScreenVertex {
    x: f32,
    y: f32,
    inv_w: f32,
    /// z/w in [0, 1].
    depth: f32,
    world: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    color: [f32; 4],
}

impl ScreenVertex {
    fn from_clip(v: &ClipVertex, vp: &Viewport) -> Self {
        let w = v.position[3].max(1e-7);
        let inv_w = 1.0 / w;
        let ndc_x = v.position[0] * inv_w;
        let ndc_y = v.position[1] * inv_w;
        let ndc_z = v.position[2] * inv_w;
        Self {
            x: vp.x + (ndc_x + 1.0) * 0.5 * vp.width,
            y: vp.y + (1.0 - ndc_y) * 0.5 * vp.height,
            inv_w,
            depth: ndc_z.clamp(0.0, 1.0),
            world: v.world,
            normal: v.normal,
            uv: v.uv,
            color: v.color,
        }
    }
}

#[inline]
fn edge_fn(a: &ScreenVertex, b: &ScreenVertex, px: f32, py: f32) -> f32 {
    (px - a.x) * (b.y - a.y) - (py - a.y) * (b.x - a.x)
}

/// A rasterizer bound to one framebuffer and one draw state.
pub struct Rasterizer<'a> {
    /// Framebuffer slices owned by this rasterizer: the whole frame
    /// (`new`) or one horizontal band (`new_band`, parallel path).
    color: &'a mut [u8],
    depth: &'a mut [f32],
    /// Full frame dimensions (coordinates stay full-frame).
    width: u32,
    height: u32,
    /// First row of this rasterizer's band.
    y_offset: u32,
    viewport: Viewport,
    texture: Option<&'a Texture>,
    /// Uniform texel color when the bound texture is a small solid
    /// tint (the common game case): skips per-pixel UV sampling.
    texture_solid: Option<Rgba>,
    /// Optional mip chain for the bound texture (trilinear when present).
    mips: Option<&'a [Texture]>,
    sampler: Sampler,
    state: DrawState,
    /// Hoisted fog enable (`set_state`): identical condition, one
    /// predictable branch per fragment instead of two comparisons.
    fog_enabled: bool,
    light: LightSample,
    /// Fragments that passed the depth test / were rejected by it.
    fragments: u64,
    depth_rejected: u64,
}

impl<'a> Rasterizer<'a> {
    pub fn new(fb: &'a mut Framebuffer) -> Self {
        let viewport = Viewport::full(fb.width, fb.height);
        Self {
            color: &mut fb.color,
            depth: &mut fb.depth,
            width: fb.width,
            height: fb.height,
            y_offset: 0,
            viewport,
            texture: None,
            texture_solid: None,
            mips: None,
            sampler: Sampler::default(),
            state: DrawState::default(),
            fog_enabled: false,
            light: LightSample::default(),
            fragments: 0,
            depth_rejected: 0,
        }
    }

    /// Rasterizer over one horizontal band (rows `y_offset..`) of a
    /// framebuffer, for the parallel mesh path: each thread owns
    /// disjoint rows, so per-pixel order and results are identical
    /// to the sequential rasterizer.
    fn new_band(
        color: &'a mut [u8],
        depth: &'a mut [f32],
        width: u32,
        height: u32,
        y_offset: u32,
    ) -> Self {
        Self {
            color,
            depth,
            width,
            height,
            y_offset,
            viewport: Viewport::full(width, height),
            texture: None,
            texture_solid: None,
            mips: None,
            sampler: Sampler::default(),
            state: DrawState::default(),
            fog_enabled: false,
            light: LightSample::default(),
            fragments: 0,
            depth_rejected: 0,
        }
    }

    /// Fragment counters accumulated by this rasterizer.
    pub fn fragment_stats(&self) -> (u64, u64) {
        (self.fragments, self.depth_rejected)
    }

    /// Bind a mip chain for the current texture (enables trilinear).
    pub fn set_mips(&mut self, mips: Option<&'a [Texture]>) {
        self.mips = mips;
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    pub fn set_texture(&mut self, texture: Option<&'a Texture>) {
        self.texture = texture;
        // Small uniform textures (solid tints) are detected once per
        // bind so the fragment loop can skip UV interpolation and
        // sampling entirely; large textures are never scanned.
        self.texture_solid = texture.and_then(|tex| {
            if tex.rgba.len() < 4 || (tex.width as usize) * (tex.height as usize) > 4096 {
                return None;
            }
            let first: Rgba = [tex.rgba[0], tex.rgba[1], tex.rgba[2], tex.rgba[3]];
            tex.rgba
                .chunks_exact(4)
                .all(|px| px == first.as_slice())
                .then_some(first)
        });
    }

    pub fn set_sampler(&mut self, sampler: Sampler) {
        self.sampler = sampler;
    }

    pub fn set_state(&mut self, state: DrawState) {
        // MAX is the default far sentinel, not a finite fog interval.
        let linear = state.fog_end > state.fog_start && state.fog_end != f32::MAX;
        self.fog_enabled = state.fog_density > 0.0 || linear;
        self.state = state;
    }

    pub fn set_light(&mut self, mut light: LightSample) {
        // Нормализуем направление света один раз на кадр, а не на пиксель.
        light.dir_to_light = normalize3(light.dir_to_light);
        self.light = light;
    }

    /// Rasterize a clip-space triangle: clip, project, fill.
    pub fn draw_triangle(&mut self, a: ClipVertex, b: ClipVertex, c: ClipVertex) {
        // Fast path (the overwhelmingly common case): fully inside
        // the frustum — rasterize directly with no Vec allocation
        // or polygon copy. Identical condition and vertices to
        // `clip_polygon`'s own fast path, so output is unchanged.
        let fully_inside = [a, b, c]
            .iter()
            .all(|v| (0..6).all(|plane| v.plane_distance(plane) >= 0.0));
        if fully_inside {
            self.raster_triangle(&a, &b, &c);
            return;
        }
        // Avoid allocating a polygon for geometry wholly beyond one plane.
        if (0..6).any(|plane| {
            a.plane_distance(plane) < 0.0
                && b.plane_distance(plane) < 0.0
                && c.plane_distance(plane) < 0.0
        }) {
            return;
        }
        let polygon = clip_polygon(&[a, b, c]);
        if polygon.len() < 3 {
            return;
        }
        for i in 1..polygon.len() - 1 {
            self.raster_triangle(&polygon[0], &polygon[i], &polygon[i + 1]);
        }
    }

    fn can_pack_flat(&self) -> bool {
        self.state.shading == Shading::Flat
            && self.state.blend == Blend::Opaque
            && self.texture.is_none()
            && !self.fog_enabled
    }

    fn raster_triangle(&mut self, a: &ClipVertex, b: &ClipVertex, c: &ClipVertex) {
        // Select once per triangle. The generic path retains texture,
        // fog, interpolation, blending and alpha-test semantics.
        if self.can_pack_flat() {
            self.raster_inner::<true>(a, b, c);
        } else {
            self.raster_inner::<false>(a, b, c);
        }
    }

    fn raster_inner<const FLAT: bool>(&mut self, a: &ClipVertex, b: &ClipVertex, c: &ClipVertex) {
        let va = ScreenVertex::from_clip(a, &self.viewport);
        let vb = ScreenVertex::from_clip(b, &self.viewport);
        let vc = ScreenVertex::from_clip(c, &self.viewport);

        // Edge (v0 -> v1) evaluated at v2; the signed area.
        let area = edge_fn(&va, &vb, vc.x, vc.y);
        if area.abs() < 1e-6 {
            return;
        }
        // Screen space is y-down; positive area = counter-clockwise =
        // front face under the default cull.
        if self.state.cull && area <= 0.0 {
            return;
        }
        let inv_area = 1.0 / area;

        let min_x = va.x.min(vb.x).min(vc.x);
        let max_x = va.x.max(vb.x).max(vc.x);
        let min_y = va.y.min(vb.y).min(vc.y);
        let max_y = va.y.max(vb.y).max(vc.y);
        let vp_right = (self.viewport.x + self.viewport.width).min(self.width as f32);
        let vp_bottom = (self.viewport.y + self.viewport.height).min(self.height as f32);
        // Band clamp (full-frame band from `new` never clips).
        let band_top = self.y_offset as f32;
        let band_bottom =
            (self.y_offset as usize + self.color.len() / (self.width.max(1) as usize * 4)) as f32;
        let x0 = min_x.floor().max(self.viewport.x).max(0.0) as i32;
        let x1 = max_x.ceil().min(vp_right) as i32;
        let y0 = min_y.floor().max(self.viewport.y).max(0.0).max(band_top) as i32;
        let y1 = max_y.ceil().min(vp_bottom).min(band_bottom) as i32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let px0 = x0 as f32 + 0.5;
        let py0 = y0 as f32 + 0.5;
        // w0 = edge(b, c, p), w1 = edge(c, a, p), w2 = edge(a, b, p).
        let w0 = edge_fn(&vb, &vc, px0, py0);
        let w1 = edge_fn(&vc, &va, px0, py0);
        let w2 = edge_fn(&va, &vb, px0, py0);
        let dw0_dx = vc.y - vb.y;
        let dw1_dx = va.y - vc.y;
        let dw2_dx = vb.y - va.y;
        let dw0_dy = -(vc.x - vb.x);
        let dw1_dy = -(va.x - vc.x);
        let dw2_dy = -(vb.x - va.x);

        let iw = [va.inv_w, vb.inv_w, vc.inv_w];
        let depth = [va.depth, vb.depth, vc.depth];
        let flat_color = va.color;
        let packed = if FLAT { flat_color.map(to_u8) } else { [0; 4] };

        // Per-pixel UV step (d uv / d x) for mip level selection: the
        // perspective-correct uv changes by this much per pixel column.
        // d(p_i)/dx = (dw_i/dx * inv_area * iw_i - b_i * iw_i * d(sum)/dx) / sum^2,
        // approximated here at the triangle centroid (b_i = 1/3).
        let lod_step = if !FLAT && self.mips.is_some() {
            let sum = (iw[0] + iw[1] + iw[2]) / 3.0;
            let dsum = (dw0_dx * iw[0] + dw1_dx * iw[1] + dw2_dx * iw[2]) * inv_area;
            if sum > 1e-8 {
                let dp0 = ((dw0_dx * inv_area) * iw[0] - (iw[0] / 3.0) * dsum) / (sum * sum);
                let dp1 = ((dw1_dx * inv_area) * iw[1] - (iw[1] / 3.0) * dsum) / (sum * sum);
                let dp2 = ((dw2_dx * inv_area) * iw[2] - (iw[2] / 3.0) * dsum) / (sum * sum);
                let du = dp0 * va.uv[0] + dp1 * vb.uv[0] + dp2 * vc.uv[0];
                let dv = dp0 * va.uv[1] + dp1 * vb.uv[1] + dp2 * vc.uv[1];
                (du * du + dv * dv).sqrt()
            } else {
                0.0
            }
        } else {
            0.0
        };

        for y in y0..y1 {
            let dy = (y - y0) as f32;
            let mut e0 = w0 + dw0_dy * dy;
            let mut e1 = w1 + dw1_dy * dy;
            let mut e2 = w2 + dw2_dy * dy;
            for x in x0..x1 {
                // Точка внутри при любом знаке площади: знак переворачивается
                // вместе с ориентацией треугольника (спрайты в y-down экране
                // дают отрицательную площадь), а culling уже выполнен выше.
                if (e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0) || (e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0) {
                    let b0 = e0 * inv_area;
                    let b1 = e1 * inv_area;
                    let b2 = e2 * inv_area;
                    let z = b0 * depth[0] + b1 * depth[1] + b2 * depth[2];
                    if (0.0..=1.0).contains(&z) {
                        let idx =
                            (((y - self.y_offset as i32) as u32) * self.width + x as u32) as usize;
                        if z < self.depth[idx] {
                            let sum = b0 * iw[0] + b1 * iw[1] + b2 * iw[2];
                            if sum > 1e-8 {
                                self.fragments += 1;
                                if FLAT {
                                    let start = idx * 4;
                                    self.color[start..start + 4].copy_from_slice(&packed);
                                    if self.state.write_depth {
                                        self.depth[idx] = z;
                                    }
                                } else {
                                    let p0 = b0 * iw[0] / sum;
                                    let p1 = b1 * iw[1] / sum;
                                    let p2 = b2 * iw[2] / sum;
                                    self.shade_and_write(
                                        idx,
                                        z,
                                        [p0, p1, p2],
                                        &va,
                                        &vb,
                                        &vc,
                                        flat_color,
                                        lod_step,
                                    );
                                }
                            }
                        } else {
                            self.depth_rejected += 1;
                        }
                    }
                }
                e0 += dw0_dx;
                e1 += dw1_dx;
                e2 += dw2_dx;
            }
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn shade_and_write(
        &mut self,
        idx: usize,
        z: f32,
        p: [f32; 3],
        va: &ScreenVertex,
        vb: &ScreenVertex,
        vc: &ScreenVertex,
        flat_color: [f32; 4],
        lod_step: f32,
    ) {
        let lerp3 = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| {
            [
                p[0] * a[0] + p[1] * b[0] + p[2] * c[0],
                p[0] * a[1] + p[1] * b[1] + p[2] * c[1],
                p[0] * a[2] + p[1] * b[2] + p[2] * c[2],
            ]
        };
        let normal = lerp3(va.normal, vb.normal, vc.normal);
        let color = [
            p[0] * va.color[0] + p[1] * vb.color[0] + p[2] * vc.color[0],
            p[0] * va.color[1] + p[1] * vb.color[1] + p[2] * vc.color[1],
            p[0] * va.color[2] + p[1] * vb.color[2] + p[2] * vc.color[2],
            p[0] * va.color[3] + p[1] * vb.color[3] + p[2] * vc.color[3],
        ];
        let mut out = match self.state.shading {
            Shading::Unlit => color,
            Shading::Flat => flat_color,
            Shading::Phong => {
                let n = normalize3(normal);
                // Направление света постоянно на весь кадр: нормализуется
                // один раз в set_light, здесь только используется.
                let l = self.light.dir_to_light;
                let ndotl = dot3(n, l).max(0.0);
                // Specular off: skip both normalizations and the pow —
                // the term would be multiplied by 0.0 anyway.
                let spec = if self.light.specular > 0.0 {
                    let world = lerp3(va.world, vb.world, vc.world);
                    let v = normalize3([
                        self.light.eye[0] - world[0],
                        self.light.eye[1] - world[1],
                        self.light.eye[2] - world[2],
                    ]);
                    let h = normalize3([l[0] + v[0], l[1] + v[1], l[2] + v[2]]);
                    powi_fast(dot3(n, h).max(0.0), self.light.shininess) * self.light.specular
                } else {
                    0.0
                };
                [
                    color[0] * (self.light.ambient[0] + self.light.dir_color[0] * ndotl)
                        + spec * self.light.dir_color[0],
                    color[1] * (self.light.ambient[1] + self.light.dir_color[1] * ndotl)
                        + spec * self.light.dir_color[1],
                    color[2] * (self.light.ambient[2] + self.light.dir_color[2] * ndotl)
                        + spec * self.light.dir_color[2],
                    color[3],
                ]
            }
        };
        if let Some(tex) = self.texture {
            let texel = match self.texture_solid {
                Some(solid) => solid,
                None => {
                    let uv = [
                        p[0] * va.uv[0] + p[1] * vb.uv[0] + p[2] * vc.uv[0],
                        p[0] * va.uv[1] + p[1] * vb.uv[1] + p[2] * vc.uv[1],
                    ];
                    match self.mips {
                        Some(levels) if !levels.is_empty() => {
                            // lod = log2(texels covered per pixel * texture size).
                            let texels_per_pixel = lod_step * tex.width.max(tex.height) as f32;
                            let lod = texels_per_pixel.max(1e-6).log2().max(0.0);
                            tex.sample_trilinear(levels, uv[0], uv[1], lod, self.sampler.address)
                        }
                        _ => self.sampler.sample(tex, uv[0], uv[1]),
                    }
                }
            };
            const INV_255: f32 = 1.0 / 255.0;
            let (r, g, b, a) = (
                texel[0] as f32 * INV_255,
                texel[1] as f32 * INV_255,
                texel[2] as f32 * INV_255,
                texel[3] as f32 * INV_255,
            );
            out = [out[0] * r, out[1] * g, out[2] * b, out[3] * a];
        }
        // Fog on linear color.
        if self.fog_enabled {
            let dist = z;
            let factor = ((dist - self.state.fog_start)
                / (self.state.fog_end - self.state.fog_start))
                .clamp(0.0, 1.0);
            let linear = self.state.fog_end > self.state.fog_start;
            let factor = if linear && self.state.fog_end != f32::MAX {
                factor
            } else {
                (1.0 - (-self.state.fog_density * dist).exp()).clamp(0.0, 1.0)
            };
            for i in 0..3 {
                out[i] += (self.state.fog_color[i] - out[i]) * factor;
            }
        }
        let alpha = to_u8(out[3]);
        let src = [to_u8(out[0]), to_u8(out[1]), to_u8(out[2]), alpha];
        let cidx = idx * 4;
        match self.state.blend {
            Blend::Opaque => {
                self.color[cidx..cidx + 4].copy_from_slice(&src);
                if self.state.write_depth {
                    self.depth[idx] = z;
                }
            }
            Blend::Mask(cutoff) => {
                if alpha >= cutoff {
                    self.color[cidx..cidx + 4].copy_from_slice(&src);
                    if self.state.write_depth {
                        self.depth[idx] = z;
                    }
                }
            }
            Blend::Alpha => {
                let mut dst = [
                    self.color[cidx],
                    self.color[cidx + 1],
                    self.color[cidx + 2],
                    self.color[cidx + 3],
                ];
                blend_over(&mut dst, src, alpha);
                self.color[cidx..cidx + 4].copy_from_slice(&dst);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Meshes and the high-level software renderer
// ---------------------------------------------------------------------------

/// Mesh vertex in the engine's general 3D layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

impl MeshVertex {
    pub fn new(position: [f32; 3], normal: [f32; 3], uv: [f32; 2]) -> Self {
        Self {
            position,
            normal,
            uv,
            color: [1.0; 4],
        }
    }
}

/// Indexed triangle mesh plus its object-space bounds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<MeshVertex>,
    pub indices: Vec<u32>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

impl Mesh {
    pub fn new(vertices: Vec<MeshVertex>, indices: Vec<u32>) -> Self {
        let mut mesh = Self {
            vertices,
            indices,
            bounds_min: [f32::MAX; 3],
            bounds_max: [f32::MIN; 3],
        };
        for v in &mesh.vertices {
            for i in 0..3 {
                mesh.bounds_min[i] = mesh.bounds_min[i].min(v.position[i]);
                mesh.bounds_max[i] = mesh.bounds_max[i].max(v.position[i]);
            }
        }
        mesh
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Axis-aligned quad on the XY plane (2D/UI).
    pub fn quad(min: [f32; 2], max: [f32; 2], uv_min: [f32; 2], uv_max: [f32; 2]) -> Self {
        let vertices = vec![
            MeshVertex {
                position: [min[0], min[1], 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [uv_min[0], uv_max[1]],
                color: [1.0; 4],
            },
            MeshVertex {
                position: [max[0], min[1], 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [uv_max[0], uv_max[1]],
                color: [1.0; 4],
            },
            MeshVertex {
                position: [max[0], max[1], 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [uv_max[0], uv_min[1]],
                color: [1.0; 4],
            },
            MeshVertex {
                position: [min[0], max[1], 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [uv_min[0], uv_min[1]],
                color: [1.0; 4],
            },
        ];
        Self::new(vertices, vec![0, 1, 2, 0, 2, 3])
    }
}

/// Options for one mesh draw.
pub struct MeshDraw<'a> {
    pub model: Mat4,
    pub texture: Option<&'a Texture>,
    /// Reserved: a second texture for baked lightmaps. The software
    /// rasterizer does not apply it yet (no UV2 channel in the vertex
    /// format); GPU backends may use it.
    pub lightmap: Option<&'a Texture>,
    pub sampler: Sampler,
    pub state: DrawState,
    pub light: LightSample,
}

impl Default for MeshDraw<'_> {
    fn default() -> Self {
        Self {
            model: Mat4::IDENTITY,
            texture: None,
            lightmap: None,
            sampler: Sampler::default(),
            state: DrawState {
                shading: Shading::Phong,
                ..DrawState::default()
            },
            light: LightSample::default(),
        }
    }
}

/// A vertex with skinning data (up to 4 joints).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkinnedVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

/// Skinned mesh: joint indices/weights resolved by skin matrices
/// (e.g. from `ferrum_core::animation::compute_skin_matrices`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SkinnedMesh {
    pub vertices: Vec<SkinnedVertex>,
    pub indices: Vec<u32>,
}

/// Statistics for one frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SoftwareStats {
    pub draw_calls: u64,
    pub triangles: u64,
    pub fragments: u64,
    /// Fragments rejected by the depth test.
    pub depth_rejected: u64,
    pub culled: u64,
}

/// A dirty rectangle in pixels (x, y, width, height).
pub type DirtyRect = (u32, u32, u32, u32);

/// A SoftwareSprite in pixel coordinates (origin top-left, y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftwareSprite {
    pub position: [f32; 2],
    pub size: [f32; 2],
    /// Normalized UV rectangle (atlas region): [u0, v0, u1, v1].
    pub uv: [f32; 4],
    pub color: [f32; 4],
    /// Rotation around the SoftwareSprite center, radians.
    pub rotation: f32,
    /// Draw order; higher draws later (layers).
    pub layer: i32,
}

impl SoftwareSprite {
    pub fn new(position: [f32; 2], size: [f32; 2]) -> Self {
        Self {
            position,
            size,
            uv: [0.0, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            rotation: 0.0,
            layer: 0,
        }
    }
}

/// One entry of a SoftwareSprite batch: the texture handle plus the SoftwareSprite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftwareBatchSprite {
    pub texture: u64,
    pub sprite: SoftwareSprite,
}

/// SoftwareSprite batch: collects sprites, groups them by texture on flush.
#[derive(Debug, Default)]
pub struct SoftwareSpriteBatch {
    sprites: Vec<SoftwareBatchSprite>,
}

impl SoftwareSpriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, texture: u64, sprite: SoftwareSprite) {
        self.sprites.push(SoftwareBatchSprite { texture, sprite });
    }

    pub fn len(&self) -> usize {
        self.sprites.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sprites.is_empty()
    }

    pub fn clear(&mut self) {
        self.sprites.clear();
    }

    /// Group by (layer, texture) while preserving insertion order inside
    /// a group, so each texture is bound exactly once per layer.
    pub fn grouped(&self) -> Vec<(u64, Vec<&SoftwareSprite>)> {
        let mut order: Vec<(i32, u64)> = Vec::new();
        let mut map: HashMap<(i32, u64), Vec<&SoftwareSprite>> = HashMap::new();
        for entry in &self.sprites {
            let key = (entry.sprite.layer, entry.texture);
            if !map.contains_key(&key) {
                order.push(key);
            }
            map.entry(key).or_default().push(&entry.sprite);
        }
        order.sort_by_key(|(layer, _)| *layer);
        order
            .into_iter()
            .map(|key| (key.1, map.remove(&key).unwrap_or_default()))
            .collect()
    }
}

/// Simple 2D camera: world -> screen transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera2D {
    /// World position at the screen center.
    pub position: [f32; 2],
    pub zoom: f32,
    /// Rotation in radians.
    pub rotation: f32,
    /// Screen center offset (for UI scaling).
    pub viewport: [f32; 2],
}

impl Default for Camera2D {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0],
            zoom: 1.0,
            rotation: 0.0,
            viewport: [640.0, 480.0],
        }
    }
}

impl Camera2D {
    /// World -> screen point.
    pub fn world_to_screen(&self, world: [f32; 2]) -> [f32; 2] {
        let d = [world[0] - self.position[0], world[1] - self.position[1]];
        let (s, c) = self.rotation.sin_cos();
        let r = [d[0] * c - d[1] * s, d[0] * s + d[1] * c];
        [
            self.viewport[0] * 0.5 + r[0] * self.zoom,
            self.viewport[1] * 0.5 + r[1] * self.zoom,
        ]
    }

    pub fn screen_to_world(&self, screen: [f32; 2]) -> [f32; 2] {
        let d = [
            (screen[0] - self.viewport[0] * 0.5) / self.zoom,
            (screen[1] - self.viewport[1] * 0.5) / self.zoom,
        ];
        let (s, c) = self.rotation.sin_cos();
        let r = [d[0] * c + d[1] * s, -d[0] * s + d[1] * c];
        [r[0] + self.position[0], r[1] + self.position[1]]
    }
}

/// One glyph rectangle inside a bitmap font atlas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    pub uv: [f32; 4],
    pub advance: f32,
}

/// Bitmap font: atlas texture plus per-character glyph metrics.
#[derive(Debug, Clone, Default)]
pub struct BitmapFont {
    pub atlas: Texture,
    pub glyphs: HashMap<char, Glyph>,
    pub line_height: f32,
}

impl BitmapFont {
    /// Measure a line of text.
    pub fn measure(&self, text: &str) -> [f32; 2] {
        let mut width = 0.0;
        for ch in text.chars() {
            if let Some(g) = self.glyphs.get(&ch) {
                width += g.advance;
            }
        }
        [width, self.line_height]
    }
}

/// Map tile reference: atlas index into an optional tile table.
#[derive(Debug, Clone, Default)]
pub struct TileMap {
    pub columns: u32,
    pub rows: u32,
    pub tile_size: [u32; 2],
    /// Atlas index per cell; `u32::MAX` = empty.
    pub tiles: Vec<u32>,
    /// UV rectangle per atlas index.
    pub atlas: Vec<[f32; 4]>,
}

impl TileMap {
    pub fn new(columns: u32, rows: u32, tile_size: [u32; 2]) -> Self {
        Self {
            columns,
            rows,
            tile_size,
            tiles: vec![u32::MAX; (columns * rows) as usize],
            atlas: Vec::new(),
        }
    }

    pub fn set(&mut self, x: u32, y: u32, tile: u32) {
        if x < self.columns && y < self.rows {
            self.tiles[(y * self.columns + x) as usize] = tile;
        }
    }

    pub fn get(&self, x: u32, y: u32) -> u32 {
        if x < self.columns && y < self.rows {
            self.tiles[(y * self.columns + x) as usize]
        } else {
            u32::MAX
        }
    }
}

/// SoftwareSprite animation over an atlas frame strip.
#[derive(Debug, Clone, Default)]
pub struct SpriteAnimation {
    /// Per-frame UV rectangles.
    pub frames: Vec<[f32; 4]>,
    pub fps: f32,
    pub elapsed: f32,
    pub index: usize,
    pub looping: bool,
}

impl SpriteAnimation {
    pub fn new(frames: Vec<[f32; 4]>, fps: f32) -> Self {
        Self {
            frames,
            fps,
            elapsed: 0.0,
            index: 0,
            looping: true,
        }
    }

    /// Advance by `dt` seconds; returns the current frame UV rect.
    pub fn update(&mut self, dt: f32) -> [f32; 4] {
        if self.frames.is_empty() {
            return [0.0, 0.0, 1.0, 1.0];
        }
        let frame_time = if self.fps > 0.0 { 1.0 / self.fps } else { 1.0 };
        self.elapsed += dt;
        while self.elapsed >= frame_time {
            self.elapsed -= frame_time;
            if self.index + 1 < self.frames.len() {
                self.index += 1;
            } else if self.looping {
                self.index = 0;
            }
        }
        self.frames[self.index]
    }
}

/// A 2D particle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Particle {
    pub position: [f32; 2],
    pub velocity: [f32; 2],
    pub life: f32,
    pub max_life: f32,
    pub size: f32,
    pub color: [f32; 4],
}

/// Simple CPU particle system (movement + fade).
#[derive(Debug, Clone, Default)]
pub struct ParticleSystem {
    pub particles: Vec<Particle>,
    pub gravity: [f32; 2],
    pub max_particles: usize,
}

impl ParticleSystem {
    pub fn new(max_particles: usize) -> Self {
        Self {
            particles: Vec::new(),
            gravity: [0.0, 0.0],
            max_particles,
        }
    }

    pub fn emit(&mut self, particle: Particle) {
        if self.particles.len() < self.max_particles {
            self.particles.push(particle);
        }
    }

    /// Integrate and cull dead particles.
    pub fn update(&mut self, dt: f32) {
        self.particles.retain_mut(|p| {
            p.life -= dt;
            if p.life <= 0.0 {
                return false;
            }
            p.velocity[0] += self.gravity[0] * dt;
            p.velocity[1] += self.gravity[1] * dt;
            p.position[0] += p.velocity[0] * dt;
            p.position[1] += p.velocity[1] * dt;
            true
        });
    }

    /// Alpha of a particle by remaining life.
    pub fn fade(p: &Particle) -> f32 {
        if p.max_life <= 0.0 {
            0.0
        } else {
            (p.life / p.max_life).clamp(0.0, 1.0)
        }
    }
}

/// 3D camera for the software mesh pipeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera3D {
    /// Projection * view.
    pub view_projection: Mat4,
    pub position: [f32; 3],
}

impl Camera3D {
    /// Perspective camera looking down -Z (right-handed).
    pub fn perspective(
        eye: [f32; 3],
        target: [f32; 3],
        up: [f32; 3],
        fov_y: f32,
        aspect: f32,
        near: f32,
        far: f32,
    ) -> Self {
        let eye_v = Vec3::from(eye);
        let view = Mat4::look_at_rh(eye_v, Vec3::from(target), Vec3::from(up));
        let proj = Mat4::perspective_rh(fov_y, aspect.max(1e-4), near, far);
        Self {
            view_projection: proj * view,
            position: eye,
        }
    }

    /// Orthographic camera (2.5D/isometric).
    pub fn orthographic(
        eye: [f32; 3],
        target: [f32; 3],
        up: [f32; 3],
        size: f32,
        aspect: f32,
        near: f32,
        far: f32,
    ) -> Self {
        let view = Mat4::look_at_rh(Vec3::from(eye), Vec3::from(target), Vec3::from(up));
        let proj = Mat4::orthographic_rh(-size * aspect, size * aspect, -size, size, near, far);
        Self {
            view_projection: proj * view,
            position: eye,
        }
    }
}

/// A distance-based LOD level: use meshes up to `max_distance`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftwareLodLevel {
    pub max_distance: f32,
    pub mesh_index: usize,
}

/// Quality preset for the CPU renderer. Low-End targets weak CPUs
/// (e.g. Intel i3-2310M): small resolution, cheap lighting and effect
/// budgets. Presets never clamp a GPU backend: they are applied by the
/// game to the software renderer only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QualityProfile {
    /// Weakest hardware: 640x480, simplified lighting, heavy effects off.
    LowEnd,
    /// Middle ground (800x600) for modest machines.
    Balanced,
    /// No restrictions: full resolution, all effects available.
    #[default]
    High,
}

/// Concrete knobs a [`QualityProfile`] expands to. These are hints for
/// the game (resolution, budgets, LOD); the renderer itself does not read
/// them - a game applies them to its own scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualitySettings {
    pub width: u32,
    pub height: u32,
    /// Frame-rate cap (0 = uncapped).
    pub max_fps: u32,
    /// Far-plane distance for view-frustum culling.
    pub view_distance: f32,
    /// Maximum live particles.
    pub max_particles: usize,
    /// Post-processing allowed (bloom/FXAA/vignette).
    pub heavy_effects: bool,
    /// Simplified (Gouraud/flat) lighting instead of per-pixel Phong.
    pub simplified_lighting: bool,
    /// Mesh LOD enabled (use the cheapest level past the distance).
    pub lod: bool,
    /// Time budget in milliseconds the renderer may spend per frame
    /// (0 = unlimited) - a soft target for games that adapt quality.
    pub frame_budget_ms: u32,
}

impl QualityProfile {
    /// Expand the preset into concrete settings.
    pub fn settings(self) -> QualitySettings {
        match self {
            QualityProfile::LowEnd => QualitySettings {
                width: 640,
                height: 480,
                max_fps: 60,
                view_distance: 60.0,
                max_particles: 512,
                heavy_effects: false,
                simplified_lighting: true,
                lod: true,
                frame_budget_ms: 16,
            },
            QualityProfile::Balanced => QualitySettings {
                width: 800,
                height: 600,
                max_fps: 60,
                view_distance: 150.0,
                max_particles: 4096,
                heavy_effects: true,
                simplified_lighting: false,
                lod: true,
                frame_budget_ms: 16,
            },
            QualityProfile::High => QualitySettings {
                width: 1280,
                height: 720,
                max_fps: 0,
                view_distance: 500.0,
                max_particles: 65_536,
                heavy_effects: true,
                simplified_lighting: false,
                lod: true,
                frame_budget_ms: 0,
            },
        }
    }

    /// Post-processing preset matching the profile's effect budget.
    pub fn post_fx(self) -> PostFx {
        let mut fx = PostFx {
            tone_map: ToneMap::Reinhard,
            gamma: 2.2,
            ..PostFx::default()
        };
        match self {
            QualityProfile::LowEnd => {}
            QualityProfile::Balanced => {
                fx.vignette = 0.35;
            }
            QualityProfile::High => {
                fx.bloom = 0.6;
                fx.fxaa = true;
                fx.vignette = 0.35;
            }
        }
        fx
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SoftwareLodSet {
    pub levels: Vec<SoftwareLodLevel>,
}

impl SoftwareLodSet {
    /// Select a mesh index for the given camera distance (last level if
    /// past every threshold; 0 if the set is empty).
    pub fn select(&self, distance: f32) -> usize {
        for level in &self.levels {
            if distance <= level.max_distance {
                return level.mesh_index;
            }
        }
        self.levels.last().map(|l| l.mesh_index).unwrap_or(0)
    }
}

/// The software renderer: owns a framebuffer, textures, mip/cache tables
/// and per-surface viewport; draws meshes and 2D content with the same
/// vertex conventions as the GPU backends.
pub struct SoftwareRenderer {
    fb: Framebuffer,
    textures: HashMap<u64, Texture>,
    /// Mip chains per texture handle, built lazily on first trilinear use.
    mips: HashMap<u64, Vec<Texture>>,
    samplers: HashMap<u64, Sampler>,
    next_handle: u64,
    viewport: Viewport,
    /// Dirty region accumulated since the last presentation (2D).
    dirty: Option<DirtyRect>,
    stats: SoftwareStats,
}

impl SoftwareRenderer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            fb: Framebuffer::new(width, height),
            textures: HashMap::new(),
            mips: HashMap::new(),
            samplers: HashMap::new(),
            next_handle: 1,
            viewport: Viewport::full(width, height),
            dirty: None,
            stats: SoftwareStats::default(),
        }
    }

    /// Mip chain for a texture handle, built on first use.
    pub fn mip_chain(&mut self, handle: u64) -> Option<&[Texture]> {
        // Заимствуем текстуру (не клонируем её пиксели): цепочка строится
        // только один раз, затем отдаётся из кэша.
        if !self.mips.contains_key(&handle) {
            let chain = self.textures.get(&handle)?.mip_chain();
            self.mips.insert(handle, chain);
        }
        self.mips.get(&handle).map(|v| v.as_slice())
    }

    /// Sample a texture handle through its mip chain.
    pub fn sample_texture(
        &mut self,
        handle: u64,
        u: f32,
        v: f32,
        lod: f32,
        sampler: Sampler,
    ) -> Rgba {
        if !self.mips.contains_key(&handle) {
            let Some(tex) = self.textures.get(&handle) else {
                return [255, 255, 255, 255];
            };
            let chain = tex.mip_chain();
            self.mips.insert(handle, chain);
        }
        let Some(tex) = self.textures.get(&handle) else {
            return [255, 255, 255, 255];
        };
        let levels = self.mips.get(&handle).expect("mips inserted above");
        tex.sample_trilinear(levels, u, v, lod, sampler.address)
    }

    pub fn width(&self) -> u32 {
        self.fb.width
    }

    pub fn height(&self) -> u32 {
        self.fb.height
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        &self.fb
    }

    /// RGBA8 presentation buffer.
    pub fn pixels(&self) -> &[u8] {
        self.fb.color()
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.fb.resize(width, height);
        self.viewport = Viewport::full(width, height);
        self.dirty = Some((0, 0, width, height));
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub fn stats(&self) -> SoftwareStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = SoftwareStats::default();
    }

    /// Take the accumulated dirty region (None = nothing changed).
    pub fn take_dirty(&mut self) -> Option<DirtyRect> {
        self.dirty.take()
    }

    fn mark_dirty(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let rect = (x, y, w, h);
        self.dirty = Some(match self.dirty {
            None => rect,
            Some((ox, oy, ow, oh)) => {
                let x0 = ox.min(x);
                let y0 = oy.min(y);
                let x1 = (ox + ow).max(x + w);
                let y1 = (oy + oh).max(y + h);
                (x0, y0, x1 - x0, y1 - y0)
            }
        });
    }

    pub fn clear(&mut self, color: Rgba) {
        self.fb.clear(color);
        self.mark_dirty(0, 0, self.fb.width, self.fb.height);
    }

    /// Clear color and depth with a vertical gradient, without an extra texture.
    pub fn clear_gradient(&mut self, top: Rgba, bottom: Rgba) {
        let (w, h) = (self.fb.width, self.fb.height);
        if w == 0 || h == 0 {
            return;
        }
        let last = h.saturating_sub(1).max(1) as f32;
        for (y, row) in self.fb.color.chunks_exact_mut(w as usize * 4).enumerate() {
            let t = y as f32 / last;
            let mut color = top;
            for i in 0..4 {
                color[i] = (top[i] as f32 * (1.0 - t) + bottom[i] as f32 * t).round() as u8;
            }
            for pixel in row.chunks_exact_mut(4) {
                pixel.copy_from_slice(&color);
            }
        }
        self.fb.depth.fill(f32::INFINITY);
        self.mark_dirty(0, 0, w, h);
    }

    /// Register a texture and return its handle.
    pub fn create_texture(&mut self, texture: Texture) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        self.textures.insert(handle, texture);
        handle
    }

    pub fn destroy_texture(&mut self, handle: u64) -> bool {
        self.mips.remove(&handle);
        self.textures.remove(&handle).is_some()
    }

    pub fn texture(&self, handle: u64) -> Option<&Texture> {
        self.textures.get(&handle)
    }

    pub fn create_sampler(&mut self, sampler: Sampler) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        self.samplers.insert(handle, sampler);
        handle
    }

    pub fn sampler(&self, handle: u64) -> Option<&Sampler> {
        self.samplers.get(&handle)
    }

    pub fn destroy_sampler(&mut self, handle: u64) -> bool {
        self.samplers.remove(&handle).is_some()
    }

    fn begin_draw(&mut self) {
        self.stats.draw_calls += 1;
    }

    /// Draw an indexed mesh with the given camera and options.
    pub fn draw_mesh(&mut self, mesh: &Mesh, camera: &Camera3D, draw: &MeshDraw<'_>) {
        self.draw_mesh_inner(mesh, camera, draw, None, None)
    }

    /// Draw a mesh whose texture is a renderer handle: mipmapped
    /// (trilinear) sampling is enabled automatically.
    pub fn draw_mesh_textured(
        &mut self,
        mesh: &Mesh,
        camera: &Camera3D,
        draw: &MeshDraw<'_>,
        texture: u64,
    ) {
        self.draw_mesh_inner(mesh, camera, draw, Some(texture), None)
    }

    /// Draw only `indices` of a mesh (no vertex copy): the shadow
    /// path groups triangles by visibility and re-draws each group
    /// with a different light, so it must not clone the vertex
    /// buffer per group per frame.
    fn draw_mesh_subset(
        &mut self,
        mesh: &Mesh,
        camera: &Camera3D,
        draw: &MeshDraw<'_>,
        indices: &[u32],
    ) {
        self.draw_mesh_inner(mesh, camera, draw, None, Some(indices))
    }

    fn draw_mesh_inner(
        &mut self,
        mesh: &Mesh,
        camera: &Camera3D,
        draw: &MeshDraw<'_>,
        texture_handle: Option<u64>,
        subset: Option<&[u32]>,
    ) {
        self.begin_draw();
        let vp = camera.view_projection * draw.model;
        // The inverse-transpose normal matrix is only needed by Phong.
        let normal_matrix = match draw.state.shading {
            Shading::Phong => draw.model.inverse().transpose(),
            _ => Mat4::IDENTITY,
        };
        let light = LightSample {
            eye: camera.position,
            ..draw.light
        };
        let mips = texture_handle.and_then(|h| {
            if !self.mips.contains_key(&h) {
                if let Some(tex) = self.textures.get(&h) {
                    self.mips.insert(h, tex.mip_chain());
                }
            }
            self.mips.get(&h).map(|v| v.as_slice())
        });
        let texture = texture_handle
            .and_then(|h| self.textures.get(&h))
            .or(draw.texture);
        let indices_src = subset.unwrap_or(&mesh.indices);
        // Parallel band rasterization for large draws on multi-core
        // machines: each thread owns disjoint framebuffer rows and
        // processes triangles in the original order, so every pixel
        // (including transparent blends) is bit-identical to the
        // sequential path. Triangle/cull stats are counted by band 0.
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let use_parallel = threads > 1
            && indices_src.len() >= 6000
            && (self.fb.width as usize) * (self.fb.height as usize) >= 230_000;
        if use_parallel {
            let threads = threads.min(4);
            let fb_w = self.fb.width as usize;
            let fb_h = self.fb.height as usize;
            let band_rows = fb_h.div_ceil(threads).max(1);
            let color_chunks: Vec<&mut [u8]> =
                self.fb.color.chunks_mut(fb_w * 4 * band_rows).collect();
            let depth_chunks: Vec<&mut [f32]> =
                self.fb.depth.chunks_mut(fb_w * band_rows).collect();
            let viewport = self.viewport;
            let sampler = draw.sampler;
            let state = draw.state;
            let (mut total_fragments, mut total_rejected) = (0u64, 0u64);
            let (mut total_triangles, mut total_culled) = (0u64, 0u64);
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (band_idx, (color, depth)) in
                    color_chunks.into_iter().zip(depth_chunks).enumerate()
                {
                    let y_offset = (band_idx * band_rows) as u32;
                    let count_stats = band_idx == 0;
                    handles.push(scope.spawn(move || {
                        let mut raster =
                            Rasterizer::new_band(color, depth, fb_w as u32, fb_h as u32, y_offset);
                        raster.set_viewport(viewport);
                        raster.set_texture(texture);
                        raster.set_mips(mips);
                        raster.set_sampler(sampler);
                        raster.set_state(state);
                        raster.set_light(light);
                        let (mut triangles, mut culled) = (0u64, 0u64);
                        for tri in indices_src.chunks_exact(3) {
                            let [i0, i1, i2] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
                            if i0 >= mesh.vertices.len()
                                || i1 >= mesh.vertices.len()
                                || i2 >= mesh.vertices.len()
                            {
                                continue;
                            }
                            let a = mesh_to_clip(&mesh.vertices[i0], &vp, &normal_matrix);
                            let b = mesh_to_clip(&mesh.vertices[i1], &vp, &normal_matrix);
                            let c = mesh_to_clip(&mesh.vertices[i2], &vp, &normal_matrix);
                            if triangle_rejected(&a, &b, &c, state.cull) {
                                if count_stats {
                                    culled += 1;
                                }
                                continue;
                            }
                            if count_stats {
                                triangles += 1;
                            }
                            raster.draw_triangle(a, b, c);
                        }
                        let (fragments, rejected) = raster.fragment_stats();
                        (fragments, rejected, triangles, culled)
                    }));
                }
                for handle in handles {
                    let (fragments, rejected, triangles, culled) =
                        handle.join().unwrap_or((0, 0, 0, 0));
                    total_fragments += fragments;
                    total_rejected += rejected;
                    total_triangles += triangles;
                    total_culled += culled;
                }
            });
            self.stats.fragments += total_fragments;
            self.stats.depth_rejected += total_rejected;
            self.stats.triangles += total_triangles;
            self.stats.culled += total_culled;
            return;
        }
        let mut raster = Rasterizer::new(&mut self.fb);
        raster.set_viewport(self.viewport);
        raster.set_texture(texture);
        raster.set_mips(mips);
        raster.set_sampler(draw.sampler);
        raster.set_state(draw.state);
        raster.set_light(light);
        for tri in indices_src.chunks_exact(3) {
            let [i0, i1, i2] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
                continue;
            }
            let a = mesh_to_clip(&mesh.vertices[i0], &vp, &normal_matrix);
            let b = mesh_to_clip(&mesh.vertices[i1], &vp, &normal_matrix);
            let c = mesh_to_clip(&mesh.vertices[i2], &vp, &normal_matrix);
            if triangle_rejected(&a, &b, &c, draw.state.cull) {
                self.stats.culled += 1;
                continue;
            }
            self.stats.triangles += 1;
            raster.draw_triangle(a, b, c);
        }
        let (fragments, rejected) = raster.fragment_stats();
        self.stats.fragments += fragments;
        self.stats.depth_rejected += rejected;
    }

    /// Draw one mesh many times (instancing) with per-instance transforms.
    pub fn draw_mesh_instanced(
        &mut self,
        mesh: &Mesh,
        camera: &Camera3D,
        draw: &MeshDraw<'_>,
        instances: &[Mat4],
    ) {
        for model in instances {
            let instanced = MeshDraw {
                model: draw.model * *model,
                texture: draw.texture,
                lightmap: draw.lightmap,
                sampler: draw.sampler,
                state: draw.state,
                light: draw.light,
            };
            self.draw_mesh(mesh, camera, &instanced);
        }
    }

    /// Draw a skinned mesh: each vertex is transformed by its weighted
    /// joint matrices (`skin_matrices`, e.g. from
    /// `ferrum_core::animation::compute_skin_matrices`).
    pub fn draw_skinned_mesh(
        &mut self,
        mesh: &SkinnedMesh,
        skin_matrices: &[Mat4],
        camera: &Camera3D,
        draw: &MeshDraw<'_>,
    ) {
        self.begin_draw();
        let vp = camera.view_projection * draw.model;
        let normal_matrix = draw.model.inverse().transpose();
        let light = LightSample {
            eye: camera.position,
            ..draw.light
        };
        let mut raster = Rasterizer::new(&mut self.fb);
        raster.set_viewport(self.viewport);
        raster.set_texture(draw.texture);
        raster.set_sampler(draw.sampler);
        raster.set_state(draw.state);
        raster.set_light(light);
        let skinned = |v: &SkinnedVertex| -> MeshVertex {
            let mut pos = [0.0f32; 3];
            let mut nrm = [0.0f32; 3];
            let mut total = 0.0f32;
            for j in 0..4 {
                let w = v.weights[j];
                if w <= 0.0 {
                    continue;
                }
                let Some(m) = skin_matrices.get(v.joints[j] as usize) else {
                    continue;
                };
                let p = *m * Vec4::new(v.position[0], v.position[1], v.position[2], 1.0);
                pos[0] += p.x * w;
                pos[1] += p.y * w;
                pos[2] += p.z * w;
                let n = m.transform_vector3(Vec3::from(v.normal));
                nrm[0] += n.x * w;
                nrm[1] += n.y * w;
                nrm[2] += n.z * w;
                total += w;
            }
            if total <= 0.0 {
                return MeshVertex::new(v.position, v.normal, v.uv);
            }
            if total != 1.0 {
                pos[0] /= total;
                pos[1] /= total;
                pos[2] /= total;
                nrm[0] /= total;
                nrm[1] /= total;
                nrm[2] /= total;
            }
            MeshVertex::new(pos, nrm, v.uv)
        };
        for tri in mesh.indices.chunks_exact(3) {
            let [i0, i1, i2] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
                continue;
            }
            let a = mesh_to_clip(&skinned(&mesh.vertices[i0]), &vp, &normal_matrix);
            let b = mesh_to_clip(&skinned(&mesh.vertices[i1]), &vp, &normal_matrix);
            let c = mesh_to_clip(&skinned(&mesh.vertices[i2]), &vp, &normal_matrix);
            if triangle_rejected(&a, &b, &c, draw.state.cull) {
                self.stats.culled += 1;
                continue;
            }
            self.stats.triangles += 1;
            raster.draw_triangle(a, b, c);
        }
        let (fragments, rejected) = raster.fragment_stats();
        self.stats.fragments += fragments;
        self.stats.depth_rejected += rejected;
    }

    /// Draw a skybox: six-face cubemap sampled by view direction, or a
    /// solid background when `faces` is None.
    pub fn draw_skybox(&mut self, camera: &Camera3D, faces: Option<[&Texture; 6]>) {
        let w = self.fb.width;
        let h = self.fb.height;
        let inv_vp = camera.view_projection.inverse();
        let Some(faces) = faces else {
            // Без кубмапа не нужен даже проход растеризации: сплошной фон
            // цвета вершин по умолчанию.
            let fill = ClipVertex::new([0.0; 4]).color.map(to_u8);
            self.fb.clear(fill);
            self.mark_dirty(0, 0, w, h);
            return;
        };
        // После деления на w направление нелинейно по экрану, поэтому
        // считаем его точно на пиксель; убраны только бесполезный проход
        // растеризации и normalize (cube_face_uv делит на компоненты).
        for y in 0..h {
            let ny = 1.0 - (y as f32 + 0.5) / h as f32 * 2.0;
            for x in 0..w {
                let nx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                let near = inv_vp * Vec4::new(nx, ny, 0.0, 1.0);
                let far = inv_vp * Vec4::new(nx, ny, 1.0, 1.0);
                let near = near.truncate() / near.w;
                let far = far.truncate() / far.w;
                let (face, u, v) = cube_face_uv(far - near);
                let texel = faces[face].sample_nearest(u, v, TEXADDR_CLAMP);
                let i = ((y * w + x) * 4) as usize;
                self.fb.color[i..i + 4].copy_from_slice(&texel);
            }
        }
        self.mark_dirty(0, 0, w, h);
    }

    // -- 2D ------------------------------------------------------------------

    /// Draw a textured SoftwareSprite (rotation around its center, atlas UVs,
    /// tint, alpha blending) into the framebuffer.
    pub fn draw_sprite(&mut self, texture: &Texture, sprite: &SoftwareSprite, sampler: Sampler) {
        self.begin_draw();
        draw_sprite_into(&mut self.fb, self.viewport, texture, sprite, sampler);
        let [px, py] = sprite.position;
        let [sw, sh] = sprite.size;
        let x = px.floor().max(0.0) as u32;
        let y = py.floor().max(0.0) as u32;
        self.mark_dirty(x, y, sw.ceil() as u32 + 1, sh.ceil() as u32 + 1);
    }

    /// Flush a SoftwareSprite batch: binds each texture once, draws in layer order.
    pub fn draw_batch(&mut self, batch: &SoftwareSpriteBatch) {
        let groups: Vec<(u64, Vec<&SoftwareSprite>)> = batch.grouped();
        // Счётчики и viewport снимаются ДО заимствования текстуры: внутри
        // цикла self мутировать нельзя (текстура взята из self.textures).
        let viewport = self.viewport;
        let drawn = groups.iter().map(|(_, s)| s.len() as u64).sum::<u64>();
        self.stats.draw_calls += drawn;
        for (handle, sprites) in groups {
            let Some(texture) = self.textures.get(&handle) else {
                continue;
            };
            for sprite in sprites {
                draw_sprite_into(&mut self.fb, viewport, texture, sprite, Sampler::default());
            }
        }
    }

    /// Draw a tilemap through the atlas texture.
    pub fn draw_tilemap(&mut self, map: &TileMap, atlas: &Texture, offset: [f32; 2]) {
        self.begin_draw();
        let [tw, th] = map.tile_size;
        for y in 0..map.rows {
            for x in 0..map.columns {
                let tile = map.get(x, y);
                if tile == u32::MAX {
                    continue;
                }
                let Some(uv) = map.atlas.get(tile as usize) else {
                    continue;
                };
                let sprite = SoftwareSprite {
                    position: [offset[0] + (x * tw) as f32, offset[1] + (y * th) as f32],
                    size: [tw as f32, th as f32],
                    uv: *uv,
                    color: [1.0; 4],
                    rotation: 0.0,
                    layer: 0,
                };
                self.draw_sprite(atlas, &sprite, Sampler::default());
            }
        }
    }

    /// Draw one line of text with a bitmap font atlas.
    pub fn draw_text(&mut self, font: &BitmapFont, text: &str, position: [f32; 2], scale: f32) {
        self.begin_draw();
        let mut pen_x = position[0];
        let mut pen_y = position[1];
        for ch in text.chars() {
            if ch == '\n' {
                pen_x = position[0];
                pen_y += font.line_height * scale;
                continue;
            }
            let Some(glyph) = font.glyphs.get(&ch) else {
                continue;
            };
            let w = (glyph.uv[2] - glyph.uv[0]) * font.atlas.width as f32 * scale;
            let h = (glyph.uv[3] - glyph.uv[1]) * font.atlas.height as f32 * scale;
            let sprite = SoftwareSprite {
                position: [pen_x, pen_y],
                size: [w, h],
                uv: glyph.uv,
                color: [1.0; 4],
                rotation: 0.0,
                layer: 0,
            };
            self.draw_sprite(&font.atlas, &sprite, Sampler::default());
            pen_x += glyph.advance * scale;
        }
    }

    /// Draw text shaped by `ferrum-text`: rasterizes missing glyphs
    /// into `atlas` (from `family`) and alpha-blends them at
    /// `origin` (baseline origin of the first line, framebuffer
    /// pixels). Per-glyph colors come from the layout spans.
    pub fn draw_shaped_text(
        &mut self,
        family: &ferrum_text::FontFamily,
        atlas: &mut ferrum_text::GlyphAtlas,
        layout: &ferrum_text::TextLayout,
        origin: [f32; 2],
    ) {
        self.begin_draw();
        let (atlas_w, _atlas_h) = atlas.size();
        let fb_w = self.fb.width as i32;
        let fb_h = self.fb.height as i32;
        for glyph in &layout.glyphs {
            let Some(entry) = atlas.glyph(family, glyph.face, glyph.glyph_id, glyph.size) else {
                continue;
            };
            let dest_x = (origin[0] + glyph.x + entry.bearing_x).floor() as i32;
            let dest_y = (origin[1] + glyph.y - entry.bearing_y).floor() as i32;
            let src = glyph.color;
            let src_rgb = [src.0, src.1, src.2];
            for row in 0..entry.height {
                let dy = dest_y + row as i32;
                if dy < 0 || dy >= fb_h {
                    continue;
                }
                for col in 0..entry.width {
                    let dx = dest_x + col as i32;
                    if dx < 0 || dx >= fb_w {
                        continue;
                    }
                    let cov = atlas.pixels[((entry.y + row) * atlas_w + entry.x + col) as usize]
                        as f32
                        / 255.0;
                    let a = cov * (src.3 as f32 / 255.0);
                    if a <= 0.0 {
                        continue;
                    }
                    let idx = ((dy as u32 * self.fb.width + dx as u32) * 4) as usize;
                    for ch in 0..3 {
                        let s = src_rgb[ch] as f32;
                        self.fb.color[idx + ch] =
                            (s * a + self.fb.color[idx + ch] as f32 * (1.0 - a)) as u8;
                    }
                    self.fb.color[idx + 3] =
                        (255.0 * a + self.fb.color[idx + 3] as f32 * (1.0 - a)) as u8;
                }
            }
        }
        self.dirty = Some((0, 0, self.fb.width, self.fb.height));
    }

    /// Draw a particle system as additive quads.
    pub fn draw_particles(&mut self, particles: &ParticleSystem, texture: &Texture) {
        self.begin_draw();
        for p in &particles.particles {
            let fade = ParticleSystem::fade(p);
            let mut color = p.color;
            color[3] *= fade;
            let sprite = SoftwareSprite {
                position: [p.position[0] - p.size * 0.5, p.position[1] - p.size * 0.5],
                size: [p.size, p.size],
                uv: [0.0, 0.0, 1.0, 1.0],
                color,
                rotation: 0.0,
                layer: 0,
            };
            self.draw_sprite(texture, &sprite, Sampler::default());
        }
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn mesh_to_clip(v: &MeshVertex, vp: &Mat4, normal_matrix: &Mat4) -> ClipVertex {
    let p = *vp * Vec4::new(v.position[0], v.position[1], v.position[2], 1.0);
    let n = normal_matrix.transform_vector3(Vec3::from(v.normal));
    let mut out = ClipVertex::new([p.x, p.y, p.z, p.w]);
    out.uv = v.uv;
    out.color = v.color;
    out.normal = [n.x, n.y, n.z];
    out.world = v.position;
    out
}

/// Reject triangles fully behind the near plane, fully outside one side
/// plane, or back-facing (when culling).
fn triangle_rejected(a: &ClipVertex, b: &ClipVertex, c: &ClipVertex, cull: bool) -> bool {
    if a.position[3] <= 0.0 && b.position[3] <= 0.0 && c.position[3] <= 0.0 {
        return true;
    }
    let mut all_minus = false;
    let mut all_plus = false;
    for axis in 0..3 {
        let xa = a.position[axis];
        let xb = b.position[axis];
        let xc = c.position[axis];
        let wa = a.position[3];
        let wb = b.position[3];
        let wc = c.position[3];
        all_minus = all_minus || (xa < -wa && xb < -wb && xc < -wc);
        all_plus = all_plus || (xa > wa && xb > wb && xc > wc);
    }
    if all_minus || all_plus {
        return true;
    }
    if !cull {
        return false;
    }
    // Signed area in NDC: counter-clockwise (positive y-up) is front.
    let ndc = |v: &ClipVertex| {
        let w = v.position[3];
        [v.position[0] / w, v.position[1] / w]
    };
    let [ax, ay] = ndc(a);
    let [bx, by] = ndc(b);
    let [cx, cy] = ndc(c);
    let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    area <= 0.0
}

/// Map a direction to (cube face, u, v) with the usual cross layout.
fn cube_face_uv(d: Vec3) -> (usize, f32, f32) {
    let [x, y, z] = [d.x, d.y, d.z];
    let abs = [x.abs(), y.abs(), z.abs()];
    if abs[0] >= abs[1] && abs[0] >= abs[2] {
        if x > 0.0 {
            (0, -z / abs[0], -y / abs[0])
        } else {
            (1, z / abs[0], -y / abs[0])
        }
    } else if abs[1] >= abs[2] {
        if y > 0.0 {
            (2, x / abs[1], z / abs[1])
        } else {
            (3, x / abs[1], -z / abs[1])
        }
    } else if z > 0.0 {
        (4, x / abs[2], -y / abs[2])
    } else {
        (5, -x / abs[2], -y / abs[2])
    }
    .map_uv()
}

trait MapUv {
    fn map_uv(self) -> (usize, f32, f32);
}

impl MapUv for (usize, f32, f32) {
    fn map_uv(self) -> (usize, f32, f32) {
        let (face, u, v) = self;
        (face, (u + 1.0) * 0.5, 1.0 - (v + 1.0) * 0.5)
    }
}

// ---------------------------------------------------------------------------
// Post-processing
// ---------------------------------------------------------------------------

/// Tone mapping curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToneMap {
    /// No tone mapping.
    #[default]
    None,
    /// Reinhard: c / (1 + c).
    Reinhard,
    /// ACES filmic approximation.
    Aces,
}

/// Post-processing settings applied to the whole framebuffer.
#[derive(Debug, Clone, Copy)]
pub struct PostFx {
    pub tone_map: ToneMap,
    pub exposure: f32,
    /// Bloom strength (0 = off): bright-pass + blur added back.
    pub bloom: f32,
    pub bloom_threshold: f32,
    /// FXAA-lite edge smoothing (luma-contrast blend, not full FXAA).
    pub fxaa: bool,
    /// Vignette darkening at the corners.
    pub vignette: f32,
    /// Gamma applied at the end (1.0 = none).
    pub gamma: f32,
}

impl Default for PostFx {
    fn default() -> Self {
        Self {
            tone_map: ToneMap::None,
            exposure: 1.0,
            bloom: 0.0,
            bloom_threshold: 1.0,
            fxaa: false,
            vignette: 0.0,
            gamma: 1.0,
        }
    }
}

#[inline]
fn tonemap(c: f32, curve: ToneMap) -> f32 {
    match curve {
        ToneMap::None => c,
        ToneMap::Reinhard => c / (1.0 + c),
        ToneMap::Aces => {
            // Narkowicz ACES approximation.
            let a = 2.51;
            let b = 0.03;
            let cc = 2.43;
            let d = 0.59;
            let e = 0.14;
            ((c * (a * c + b)) / (c * (cc * c + d) + e)).clamp(0.0, 1.0)
        }
    }
}

impl SoftwareRenderer {
    /// Apply post-processing to the framebuffer in place.
    pub fn apply_post(&mut self, fx: &PostFx) {
        self.apply_post_graded(fx, None);
    }

    /// Optional per-channel color curves after gamma. Index each curve by the
    /// display byte (0..=255). Reuse the same curves across frames. The grade
    /// shares the gamma pass and never touches alpha or depth.
    pub fn apply_post_graded(&mut self, fx: &PostFx, curves: Option<&[[u8; 256]; 3]>) {
        let w = self.fb.width as usize;
        let h = self.fb.height as usize;
        // Tone map + exposure. Channels are 8-bit, so the whole curve is
        // a 256-entry lookup table instead of millions of evaluations.
        if fx.tone_map != ToneMap::None || (fx.exposure - 1.0).abs() > f32::EPSILON {
            let mut lut = [0u8; 256];
            for (v, out) in lut.iter_mut().enumerate() {
                let x = v as f32 / 255.0 * fx.exposure;
                *out = (tonemap(x, fx.tone_map) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            for px in self.fb.color.chunks_exact_mut(4) {
                px[0] = lut[px[0] as usize];
                px[1] = lut[px[1] as usize];
                px[2] = lut[px[2] as usize];
            }
        }
        // Keep only the three horizontally blurred rows needed by the vertical pass.
        if fx.bloom > 0.0 && w > 0 && h > 0 {
            let mut bright = [0.0f32; 256];
            for (v, out) in bright.iter_mut().enumerate() {
                *out = (v as f32 / 255.0 - fx.bloom_threshold).max(0.0);
            }
            let stride = w * 3;
            let mut rows = vec![0.0f32; stride * 3];
            let horizontal = |src: &[u8], dst: &mut [f32]| {
                for (x, pixel) in dst.chunks_exact_mut(3).enumerate() {
                    let l = x.saturating_sub(1) * 4;
                    let r = (x + 1).min(w - 1) * 4;
                    for (c, out) in pixel.iter_mut().enumerate() {
                        let left = bright[src[l + c] as usize];
                        let mid = bright[src[x * 4 + c] as usize];
                        let right = bright[src[r + c] as usize];
                        *out = (left + mid + right) / 3.0;
                    }
                }
            };
            horizontal(&self.fb.color, &mut rows[..stride]);
            for y in 0..h {
                let up = y.saturating_sub(1) % 3 * stride;
                let mid = y % 3 * stride;
                let down = (y + 1).min(h - 1) % 3 * stride;
                if y + 1 < h {
                    let src = &self.fb.color[(y + 1) * w * 4..];
                    horizontal(src, &mut rows[down..down + stride]);
                }
                let row = &mut self.fb.color[y * w * 4..(y + 1) * w * 4];
                for (x, px) in row.chunks_exact_mut(4).enumerate() {
                    for (c, out) in px[..3].iter_mut().enumerate() {
                        let t = x * 3 + c;
                        let blurred = (rows[up + t] + rows[mid + t] + rows[down + t]) / 3.0;
                        let v = *out as f32 / 255.0 + blurred * fx.bloom;
                        // Widen before adding half so values just below a tie
                        // cannot round up to it. The u8 cast saturates.
                        *out = (f64::from(v * 255.0) + 0.5) as u8;
                    }
                }
            }
        }
        // FXAA-lite: blend each pixel toward the average of its neighbors
        // when the local luma contrast is high.
        if fx.fxaa && w > 2 && h > 2 {
            // Source row buffer instead of cloning the whole frame: row y-1
            // is kept, row y is read, row y+1 is read once for luma.
            let mut luma = vec![0f32; w * 3];
            let fill = |src: &[u8], dst: &mut [f32]| {
                for (c, l) in src.chunks_exact(4).zip(dst) {
                    *l = 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32;
                }
            };
            fill(&self.fb.color, &mut luma[..2 * w]);
            let mut prev_row = vec![0u8; w * 4];
            prev_row.copy_from_slice(&self.fb.color[0..w * 4]);
            let mut cur_row = vec![0u8; w * 4];
            for y in 1..h - 1 {
                let row = y * w;
                cur_row.copy_from_slice(&self.fb.color[row * 4..(row + w) * 4]);
                let next_start = (row + w) * 4;
                let up = (y - 1) % 3 * w;
                let mid = y % 3 * w;
                let down = (y + 1) % 3 * w;
                fill(&self.fb.color[next_start..], &mut luma[down..down + w]);
                for x in 1..w - 1 {
                    let i = row + x;
                    let l = luma[mid + x];
                    let contrast = (l - luma[up + x]).abs()
                        + (l - luma[down + x]).abs()
                        + (l - luma[mid + x + 1]).abs()
                        + (l - luma[mid + x - 1]).abs();
                    if contrast > 40.0 {
                        let mut avg = [0u32; 3];
                        for ni in [i - w, i + w, i + 1, i - 1] {
                            // neighbour color from the row buffers
                            let px = if ni < row {
                                &prev_row[(ni - (row - w)) * 4..]
                            } else if ni >= row + w {
                                &self.fb.color[next_start + (ni - (row + w)) * 4..]
                            } else {
                                &cur_row[(ni - row) * 4..]
                            };
                            for (c, sum) in avg.iter_mut().enumerate() {
                                *sum += px[c] as u32;
                            }
                        }
                        for (c, sum) in avg.iter().enumerate() {
                            let o = i * 4 + c;
                            self.fb.color[o] =
                                ((cur_row[x * 4 + c] as u32 * 2 + sum / 4) / 3) as u8;
                        }
                    }
                }
                std::mem::swap(&mut prev_row, &mut cur_row);
            }
        }
        // Gamma, also as a 256-entry table.
        let gamma = (fx.gamma - 1.0).abs() > f32::EPSILON;
        let grade = gamma || curves.is_some();
        let mut lut = [[0u8; 256]; 3];
        if grade {
            let inv = 1.0 / fx.gamma.max(1e-4);
            for v in 0..256 {
                let index = if gamma {
                    let x = (v as f32 / 255.0).powf(inv);
                    (x * 255.0).round().clamp(0.0, 255.0) as u8
                } else {
                    v as u8
                };
                for (c, channel) in lut.iter_mut().enumerate() {
                    channel[v] = curves.map_or(index, |rgb| rgb[c][index as usize]);
                }
            }
        }
        // Vignette.
        if fx.vignette > 0.0 {
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            let max_r = (cx * cx + cy * cy).sqrt().max(1.0);
            let dx2: Vec<f32> = (0..w).map(|x| (x as f32 - cx).powi(2)).collect();
            for y in 0..h {
                let dy = y as f32 - cy;
                let dy2 = dy * dy;
                let row = y * w;
                // r^2 = (dx^2 + dy^2) / max_r^2: no sqrt per pixel.
                let inv_max_r2 = 1.0 / (max_r * max_r);
                for (x, dx_sq) in dx2.iter().enumerate() {
                    let r2 = (dx_sq + dy2) * inv_max_r2;
                    let darken = (1.0 - fx.vignette * r2).max(0.0);
                    let i = (row + x) * 4;
                    let rgb = &mut self.fb.color[i..i + 3];
                    for (c, px) in rgb.iter_mut().enumerate() {
                        let v = (*px as f32 * darken) as u8;
                        *px = if grade { lut[c][v as usize] } else { v };
                    }
                }
            }
        } else if grade {
            for px in self.fb.color.chunks_exact_mut(4) {
                px[0] = lut[0][px[0] as usize];
                px[1] = lut[1][px[1] as usize];
                px[2] = lut[2][px[2] as usize];
            }
        }
        self.mark_dirty(0, 0, self.fb.width, self.fb.height);
    }
}

// ---------------------------------------------------------------------------
// Shadow maps
// ---------------------------------------------------------------------------

/// A single-light shadow map rendered from depth.
#[derive(Debug, Clone)]
pub struct ShadowMap {
    pub size: u32,
    depth: Vec<f32>,
    light_view_projection: Mat4,
}

impl ShadowMap {
    /// Renderer-independent empty map for a light with the given
    /// view-projection matrix.
    pub fn new(size: u32, light_view_projection: Mat4) -> Self {
        let size = Self::clamped_size(size);
        Self {
            size,
            depth: vec![1.0; size as usize * size as usize],
            light_view_projection,
        }
    }

    /// Размер тени — данные: `size * size` на u32 переполнился бы, а
    /// аллокация по внешнему числу исчерпала память задолго до этого.
    fn clamped_size(size: u32) -> u32 {
        size.clamp(1, MAX_FRAMEBUFFER_DIM)
    }

    /// Depth at a texel (1.0 = far).
    pub fn depth_at(&self, x: u32, y: u32) -> f32 {
        if x >= self.size || y >= self.size {
            return 1.0;
        }
        self.depth[(y * self.size + x) as usize]
    }

    /// Render the scene meshes into the depth map from the light.
    pub fn render(&mut self, meshes: &[(&Mesh, Mat4)]) {
        self.depth.fill(1.0);
        self.render_casters(meshes);
    }

    /// Restore static depth and add only moving casters. Rebuild the static
    /// map when its light projection or static geometry changes. The scratch
    /// map adopts the projection and reuses its storage at equal resolution.
    pub fn render_dynamic_from(&mut self, background: &Self, moving: &[(&Mesh, Mat4)]) {
        self.size = background.size;
        self.light_view_projection = background.light_view_projection;
        self.depth.clone_from(&background.depth);
        self.render_casters(moving);
    }

    fn render_casters(&mut self, meshes: &[(&Mesh, Mat4)]) {
        let vp = self.light_view_projection;
        for (mesh, model) in meshes {
            let mvp = vp * *model;
            for tri in mesh.indices.chunks_exact(3) {
                let [i0, i1, i2] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
                if i0 >= mesh.vertices.len()
                    || i1 >= mesh.vertices.len()
                    || i2 >= mesh.vertices.len()
                {
                    continue;
                }
                let project = |v: &MeshVertex| {
                    let p = mvp * Vec4::new(v.position[0], v.position[1], v.position[2], 1.0);
                    [p.x, p.y, p.z, p.w]
                };
                let a = project(&mesh.vertices[i0]);
                let b = project(&mesh.vertices[i1]);
                let c = project(&mesh.vertices[i2]);
                self.raster_depth(a, b, c);
            }
        }
    }

    fn raster_depth(&mut self, a: [f32; 4], b: [f32; 4], c: [f32; 4]) {
        if a[3] <= 0.0 && b[3] <= 0.0 && c[3] <= 0.0 {
            return;
        }
        // Clip against the near plane (w = epsilon) to keep the math 2D.
        let eps = 1e-4;
        // Clipping one triangle against one plane yields at most four points.
        let poly = [a, b, c];
        let mut clipped = [[0.0; 4]; 4];
        let mut count = 0;
        for i in 0..poly.len() {
            let p = poly[i];
            let q = poly[(i + 1) % poly.len()];
            let dp = p[3] - eps;
            let dq = q[3] - eps;
            if dp >= 0.0 {
                clipped[count] = p;
                count += 1;
            }
            if (dp >= 0.0) != (dq >= 0.0) {
                let t = dp / (dp - dq);
                let mut r = [0.0; 4];
                for k in 0..4 {
                    r[k] = p[k] + (q[k] - p[k]) * t;
                }
                clipped[count] = r;
                count += 1;
            }
        }
        let poly = &clipped[..count];
        if poly.len() < 3 {
            return;
        }
        let project = |p: [f32; 4]| -> (f32, f32, f32) {
            let inv = 1.0 / p[3];
            (
                (p[0] * inv + 1.0) * 0.5 * self.size as f32,
                (1.0 - p[1] * inv) * 0.5 * self.size as f32,
                (p[2] * inv).clamp(0.0, 1.0),
            )
        };
        for i in 1..poly.len() - 1 {
            let (x0, y0, z0) = project(poly[0]);
            let (x1, y1, z1) = project(poly[i]);
            let (x2, y2, z2) = project(poly[i + 1]);
            let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
            if area.abs() < 1e-6 {
                continue;
            }
            let inv_area = 1.0 / area;
            let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
            let max_x = x0.max(x1).max(x2).ceil().min(self.size as f32) as i32;
            let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
            let max_y = y0.max(y1).max(y2).ceil().min(self.size as f32) as i32;
            for y in min_y..max_y {
                for x in min_x..max_x {
                    let px = x as f32 + 0.5;
                    let py = y as f32 + 0.5;
                    let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) * inv_area;
                    let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        let z = w0 * z0 + w1 * z1 + w2 * z2;
                        let idx = (y as u32 * self.size + x as u32) as usize;
                        if z < self.depth[idx] {
                            self.depth[idx] = z;
                        }
                    }
                }
            }
        }
    }

    /// 3x3 PCF visibility for a world-space point: 1 = lit, 0 = shadowed.
    pub fn visibility(&self, world: [f32; 3]) -> f32 {
        let p = self.light_view_projection * Vec4::new(world[0], world[1], world[2], 1.0);
        if p.w <= 0.0 {
            return 1.0;
        }
        let inv = 1.0 / p.w;
        let x = (p.x * inv + 1.0) * 0.5 * self.size as f32;
        let y = (1.0 - p.y * inv) * 0.5 * self.size as f32;
        let z = (p.z * inv).clamp(0.0, 1.0) - 0.002;
        let mut lit = 0u32;
        let mut total = 0u32;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let sx = x as i32 + dx;
                let sy = y as i32 + dy;
                if sx < 0 || sy < 0 || sx >= self.size as i32 || sy >= self.size as i32 {
                    continue;
                }
                total += 1;
                if z <= self.depth[(sy as u32 * self.size + sx as u32) as usize] {
                    lit += 1;
                }
            }
        }
        if total == 0 {
            1.0
        } else {
            lit as f32 / total as f32
        }
    }
}

/// Render a scene with a shadow map: draws the meshes normally, then
/// darkens fragments in shadow (approximation: one directional light).
pub fn draw_mesh_shadowed(
    renderer: &mut SoftwareRenderer,
    mesh: &Mesh,
    camera: &Camera3D,
    draw: &MeshDraw<'_>,
    shadow: &ShadowMap,
) {
    // Per-triangle shadowing: a shadowed, light-facing triangle gets a
    // darker draw. Triangles are grouped by their factor, so the mesh is
    // never cloned and each group is one draw with a shared tint.
    // (Vertex colors are not applied by the software rasterizer, so the
    // tint is passed through the light's ambient/diffuse terms instead.)
    let light_dir = Vec3::from(shadow.light_direction());
    let mut groups: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
    for tri in mesh.indices.chunks_exact(3) {
        let idx = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if idx.iter().any(|&i| i >= mesh.vertices.len()) {
            continue;
        }
        let centroid = idx.iter().fold([0.0f32; 3], |mut acc, &i| {
            let p = mesh.vertices[i].position;
            acc[0] += p[0] / 3.0;
            acc[1] += p[1] / 3.0;
            acc[2] += p[2] / 3.0;
            acc
        });
        let world = draw.model.transform_point3(Vec3::from(centroid));
        let facing = -Vec3::from(mesh.vertices[idx[0]].normal).dot(light_dir);
        let shadowed = shadow.visibility([world.x, world.y, world.z]) < 0.5 && facing > 0.0;
        groups[shadowed as usize].extend_from_slice(tri);
    }
    for (shadowed, indices) in groups.into_iter().enumerate() {
        if indices.is_empty() {
            continue;
        }
        let mut light = draw.light;
        if shadowed == 1 {
            for c in &mut light.ambient {
                *c *= 0.45;
            }
            for c in &mut light.dir_color {
                *c *= 0.45;
            }
        }
        let group_draw = MeshDraw {
            model: draw.model,
            texture: draw.texture,
            lightmap: draw.lightmap,
            sampler: draw.sampler,
            state: draw.state,
            light,
        };
        renderer.draw_mesh_subset(mesh, camera, &group_draw, &indices);
    }
}

impl ShadowMap {
    /// Direction toward the light (inverse of the light's forward axis).
    fn light_direction(&self) -> [f32; 3] {
        let inv = self.light_view_projection.inverse();
        let d = inv.transform_vector3(Vec3::Z);
        [d.x, d.y, d.z]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_shadow_matches_full_render_and_leaves_no_trail() {
        let left = Mesh::quad([-0.9, -0.8], [-0.2, 0.8], [0.0; 2], [1.0; 2]);
        let right = Mesh::quad([0.2, -0.8], [0.9, 0.8], [0.0; 2], [1.0; 2]);
        let mut background = ShadowMap::new(64, Mat4::IDENTITY);
        background.render(&[(&left, Mat4::IDENTITY)]);
        let mut full = ShadowMap::new(64, Mat4::IDENTITY);
        full.render(&[(&left, Mat4::IDENTITY), (&right, Mat4::IDENTITY)]);
        let mut frame = ShadowMap::new(8, Mat4::IDENTITY);
        frame.render_dynamic_from(&background, &[(&right, Mat4::IDENTITY)]);
        assert_eq!(frame.depth, full.depth);
        assert!(frame.visibility([0.5, 0.0, 0.8]) < 0.01);
        let storage = frame.depth.as_ptr();
        frame.render_dynamic_from(&background, &[]);
        assert_eq!(storage, frame.depth.as_ptr());
        assert_eq!(frame.depth, background.depth);
        assert_eq!(frame.visibility([0.5, 0.0, 0.8]), 1.0);
    }

    // Frozen full-frame implementation for byte-for-byte regression checks.
    fn reference_post(color: &mut [u8], w: usize, h: usize, fx: &PostFx) {
        // Bloom: bright pass, separable box blur (horizontal + vertical),
        // add back.
        if fx.bloom > 0.0 {
            let mut bright = vec![0f32; w * h * 3];
            for (i, px) in color.chunks_exact(4).enumerate() {
                for c in 0..3 {
                    bright[i * 3 + c] = (px[c] as f32 / 255.0 - fx.bloom_threshold).max(0.0);
                }
            }
            // Horizontal 3-tap pass.
            let mut blur_h = vec![0f32; w * h * 3];
            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    let l = row + x.saturating_sub(1);
                    let r = row + (x + 1).min(w - 1);
                    for c in 0..3 {
                        blur_h[(row + x) * 3 + c] =
                            (bright[l * 3 + c] + bright[(row + x) * 3 + c] + bright[r * 3 + c])
                                / 3.0;
                    }
                }
            }
            // Vertical 3-tap pass, add to the frame.
            for y in 0..h {
                let up = y.saturating_sub(1) * w;
                let down = (y + 1).min(h - 1) * w;
                let row = y * w;
                for x in 0..w {
                    let i = row + x;
                    let px = &mut color[i * 4..i * 4 + 3];
                    for c in 0..3 {
                        let blurred = (blur_h[(up + x) * 3 + c]
                            + blur_h[i * 3 + c]
                            + blur_h[(down + x) * 3 + c])
                            / 3.0;
                        let v = px[c] as f32 / 255.0 + blurred * fx.bloom;
                        px[c] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        // FXAA-lite: blend each pixel toward the average of its neighbors
        // when the local luma contrast is high.
        if fx.fxaa && w > 2 && h > 2 {
            // Source row buffer instead of cloning the whole frame: row y-1
            // is kept, row y is read, row y+1 is read once for luma.
            let mut luma = vec![0f32; w * h];
            for (i, l) in luma.iter_mut().enumerate() {
                let c = &color[i * 4..i * 4 + 3];
                *l = 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32;
            }
            let mut prev_row = vec![0u8; w * 4];
            prev_row.copy_from_slice(&color[0..w * 4]);
            let mut cur_row = vec![0u8; w * 4];
            for y in 1..h - 1 {
                let row = y * w;
                cur_row.copy_from_slice(&color[row * 4..(row + w) * 4]);
                let next_start = (row + w) * 4;
                for x in 1..w - 1 {
                    let i = row + x;
                    let l = luma[i];
                    let contrast = (l - luma[i - w]).abs()
                        + (l - luma[i + w]).abs()
                        + (l - luma[i + 1]).abs()
                        + (l - luma[i - 1]).abs();
                    if contrast > 40.0 {
                        let mut avg = [0u32; 3];
                        for ni in [i - w, i + w, i + 1, i - 1] {
                            // neighbour color from the row buffers
                            let px = if ni < row {
                                &prev_row[(ni - (row - w)) * 4..]
                            } else if ni >= row + w {
                                &color[next_start + (ni - (row + w)) * 4..]
                            } else {
                                &cur_row[(ni - row) * 4..]
                            };
                            for (c, sum) in avg.iter_mut().enumerate() {
                                *sum += px[c] as u32;
                            }
                        }
                        for (c, sum) in avg.iter().enumerate() {
                            let o = i * 4 + c;
                            color[o] = ((cur_row[x * 4 + c] as u32 * 2 + sum / 4) / 3) as u8;
                        }
                    }
                }
                prev_row.copy_from_slice(&cur_row);
            }
        }
    }

    #[test]
    fn row_filters_match_full_frame() {
        for (w, h) in [(1, 1), (1, 9), (7, 1), (2, 2), (3, 3), (13, 11), (1366, 9)] {
            let mut renderer = SoftwareRenderer::new(w, h);
            for (i, v) in renderer.fb.color.iter_mut().enumerate() {
                *v = (i * 73 + i / 7) as u8;
            }
            for (bloom, fxaa) in [(0.0, true), (0.75, false), (1.2, true)] {
                let fx = PostFx {
                    bloom,
                    bloom_threshold: 0.43,
                    fxaa,
                    ..PostFx::default()
                };
                let mut expected = renderer.fb.color.clone();
                reference_post(&mut expected, w as usize, h as usize, &fx);
                renderer.apply_post(&fx);
                assert_eq!(renderer.pixels(), expected.as_slice());
            }
        }
    }

    #[test]
    fn fused_vignette_matches_separate_gamma() {
        let mut renderer = SoftwareRenderer::new(17, 13);
        for (i, v) in renderer.fb.color.iter_mut().enumerate() {
            *v = (i * 37) as u8;
        }
        let mut expected = SoftwareRenderer::new(17, 13);
        expected.fb.color.copy_from_slice(renderer.pixels());
        let mut fx = PostFx {
            vignette: 0.35,
            ..PostFx::default()
        };
        expected.apply_post(&fx);
        fx.vignette = 0.0;
        fx.gamma = 2.2;
        expected.apply_post(&fx);
        fx.vignette = 0.35;
        renderer.apply_post(&fx);
        assert_eq!(renderer.pixels(), expected.pixels());
    }

    #[test]
    fn grade_uses_gamma_output_and_preserves_alpha() {
        let mut renderer = SoftwareRenderer::new(1, 1);
        let fx = PostFx {
            gamma: 2.2,
            ..PostFx::default()
        };
        let input = [32, 64, 128, 77];
        renderer.fb.color.copy_from_slice(&input);
        renderer.apply_post(&fx);
        let g = renderer.pixels().to_vec();
        let curves = std::array::from_fn(|c| std::array::from_fn(|i| (i + c + 1) as u8));
        renderer.fb.color.copy_from_slice(&input);
        renderer.apply_post_graded(&fx, Some(&curves));
        assert_eq!(renderer.pixels(), &[g[0] + 1, g[1] + 2, g[2] + 3, 77]);
    }

    #[test]
    fn linear_matches_four_independent_samples() {
        fn reference(tex: &Texture, u: f32, v: f32, address: u32) -> Rgba {
            let x = u * tex.width as f32 - 0.5;
            let y = v * tex.height as f32 - 0.5;
            let x0 = x.floor() as i32;
            let y0 = y.floor() as i32;
            let fx = x - x0 as f32;
            let fy = y - y0 as f32;
            let c00 = tex.texel(x0, y0, address);
            let c10 = tex.texel(x0 + 1, y0, address);
            let c01 = tex.texel(x0, y0 + 1, address);
            let c11 = tex.texel(x0 + 1, y0 + 1, address);
            let mut out = [0u8; 4];
            for i in 0..4 {
                let top = c00[i] as f32 * (1.0 - fx) + c10[i] as f32 * fx;
                let bot = c01[i] as f32 * (1.0 - fx) + c11[i] as f32 * fx;
                out[i] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            out
        }

        for (w, h) in [(1, 1), (1, 5), (8, 1), (4, 8), (7, 3), (16, 9)] {
            let data = (0..w * h * 4).map(|i| (i * 73 + i / 5) as u8).collect();
            let tex = Texture::new(w, h, data);
            for mode in [TEXADDR_WRAP, TEXADDR_CLAMP] {
                for y in -32..=32 {
                    for x in -32..=32 {
                        let (u, v) = (x as f32 / 16.0, y as f32 / 16.0);
                        assert_eq!(
                            tex.sample_linear(u, v, mode),
                            reference(&tex, u, v, mode),
                            "{w}x{h} mode={mode} uv=({u},{v})"
                        );
                    }
                }
            }
        }
    }

    fn tri_ndc(a: [f32; 2], b: [f32; 2], c: [f32; 2], z: f32) -> [ClipVertex; 3] {
        let v = |p: [f32; 2]| ClipVertex::new([p[0], p[1], z, 1.0]);
        [v(a), v(b), v(c)]
    }

    #[test]
    fn default_fog_does_not_disable_flat_path() {
        let mut fb = Framebuffer::new(8, 8);
        let mut r = Rasterizer::new(&mut fb);
        let flat = DrawState {
            shading: Shading::Flat,
            ..DrawState::default()
        };
        r.set_state(flat);
        assert!(r.can_pack_flat());
        r.set_state(DrawState {
            fog_density: 1.0,
            ..flat
        });
        assert!(!r.can_pack_flat());
        r.set_state(DrawState {
            fog_end: 0.9,
            ..flat
        });
        assert!(!r.can_pack_flat());
        r.set_state(DrawState {
            blend: Blend::Alpha,
            ..flat
        });
        assert!(!r.can_pack_flat());
    }

    #[test]
    fn opaque_flat_matches_general_path() {
        fn render(fast: bool, write_depth: bool) -> (Framebuffer, (u64, u64)) {
            let mut fb = Framebuffer::new(67, 51);
            fb.clear([23, 57, 86, 11]);
            let mut r = Rasterizer::new(&mut fb);
            r.set_state(DrawState {
                shading: Shading::Flat,
                cull: false,
                write_depth,
                ..DrawState::default()
            });
            for z in [0.45, 0.85, 0.23] {
                let mut tri = tri_ndc([-1.4, -0.6], [0.9, -0.7], [0.1, 1.1], z);
                tri[0].color = [1.3, 0.25, -0.1, 0.42];
                tri[1].position[3] = 1.2;
                tri[2].color = [0.2, 0.7, 0.1, 0.9];
                for [a, b, c] in [tri, [tri[2], tri[1], tri[0]]] {
                    if fast {
                        r.draw_triangle(a, b, c);
                    } else {
                        let poly = clip_polygon(&[a, b, c]);
                        for pair in poly.windows(2).skip(1) {
                            r.raster_inner::<false>(&poly[0], &pair[0], &pair[1]);
                        }
                    }
                }
            }
            let stats = r.fragment_stats();
            (fb, stats)
        }
        for write in [false, true] {
            let (fast, stats) = render(true, write);
            let (reference, expected) = render(false, write);
            assert!(stats.0 > 0);
            assert_eq!(stats, expected);
            assert_eq!(fast.color(), reference.color());
            assert_eq!(fast.depth(), reference.depth());
        }
    }

    #[test]
    fn framebuffer_dimensions_are_clamped() {
        // A hostile window size must not overflow u32 (w * h * 4). Height 1
        // keeps the test allocation tiny while still exercising the cap.
        let fb = Framebuffer::new(u32::MAX, 0);
        assert_eq!(fb.width(), MAX_FRAMEBUFFER_DIM);
        assert_eq!(fb.height(), 1);
        assert_eq!(fb.color().len(), MAX_FRAMEBUFFER_DIM as usize * 4);
        let zero = Framebuffer::new(0, 0);
        assert_eq!((zero.width(), zero.height()), (1, 1));
    }

    #[test]
    fn parallel_mesh_draw_matches_sequential_strips() {
        // Grid plane 50x20 quads = 2000 triangles (6000 indices): at
        // 800x450 this crosses the parallel threshold. The same
        // triangles drawn as smaller sequential row strips must
        // produce a byte-identical framebuffer.
        let cols = 50usize;
        let rows = 20usize;
        let mut vertices: Vec<MeshVertex> = Vec::new();
        for j in 0..=rows {
            for i in 0..=cols {
                let x = -6.0 + 12.0 * i as f32 / cols as f32;
                let y = -2.0 + 4.0 * j as f32 / rows as f32;
                vertices.push(MeshVertex::new([x, y, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0]));
            }
        }
        let mut indices: Vec<u32> = Vec::new();
        for j in 0..rows {
            for i in 0..cols {
                let a = (j * (cols + 1) + i) as u32;
                let b = a + 1;
                let c = a + (cols + 1) as u32;
                let d = c + 1;
                indices.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
        let camera = Camera3D::perspective(
            [0.0, 0.3, 6.0],
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            std::f32::consts::FRAC_PI_4,
            800.0 / 450.0,
            0.1,
            50.0,
        );
        let draw = MeshDraw {
            state: DrawState {
                shading: Shading::Unlit,
                cull: false,
                ..DrawState::default()
            },
            ..MeshDraw::default()
        };
        let grid = Mesh::new(vertices.clone(), indices.clone());
        let mut parallel = SoftwareRenderer::new(800, 450);
        parallel.clear([10, 20, 30, 255]);
        parallel.draw_mesh(&grid, &camera, &draw);

        let mut sequential = SoftwareRenderer::new(800, 450);
        sequential.clear([10, 20, 30, 255]);
        let strip_indices = 1500usize; // 500 triangles: below the parallel threshold
        for strip_start in (0..indices.len()).step_by(strip_indices) {
            let end = (strip_start + strip_indices).min(indices.len());
            let part = Mesh::new(vertices.clone(), indices[strip_start..end].to_vec());
            sequential.draw_mesh(&part, &camera, &draw);
        }
        assert!(
            parallel
                .pixels()
                .chunks_exact(4)
                .any(|p| p != [10, 20, 30, 255]),
            "grid must be visible"
        );
        assert_eq!(parallel.pixels(), sequential.pixels());
    }

    #[test]
    fn quality_profiles_scale_with_hardware() {
        let low = QualityProfile::LowEnd.settings();
        assert_eq!((low.width, low.height), (640, 480));
        assert!(low.simplified_lighting && !low.heavy_effects && low.lod);
        let high = QualityProfile::High.settings();
        assert_eq!((high.width, high.height), (1280, 720));
        assert!(!high.simplified_lighting && high.heavy_effects);
        assert_eq!(high.max_fps, 0, "High is uncapped");
        // Heavy effects never leak into Low-End post.
        let fx = QualityProfile::LowEnd.post_fx();
        assert_eq!(fx.bloom, 0.0);
        assert!(!fx.fxaa);
        let fx_high = QualityProfile::High.post_fx();
        assert!(fx_high.bloom > 0.0 && fx_high.fxaa);
        // Monotonic budget: weaker profile allows fewer particles.
        assert!(low.max_particles < QualityProfile::Balanced.settings().max_particles);
    }

    #[test]
    fn shadow_map_size_is_clamped() {
        // size * size must not overflow u32 or exhaust memory from a hostile
        // size: the clamp is checked without allocating the full map.
        assert_eq!(ShadowMap::clamped_size(u32::MAX), MAX_FRAMEBUFFER_DIM);
        assert_eq!(ShadowMap::clamped_size(0), 1);
        assert_eq!(ShadowMap::clamped_size(256), 256);
        let map = ShadowMap::new(0, Mat4::IDENTITY);
        assert_eq!(map.size, 1);
        assert_eq!(map.depth_at(0, 0), 1.0);
    }

    #[test]
    fn fills_triangle_center_only() {
        let mut fb = Framebuffer::new(32, 32);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_state(DrawState {
            cull: false,
            ..DrawState::default()
        });
        let [a, b, c] = tri_ndc([-0.5, -0.5], [0.5, -0.5], [0.0, 0.5], 0.5);
        let mut a = a;
        let mut b = b;
        let mut c = c;
        a.color = [1.0, 0.0, 0.0, 1.0];
        b.color = [1.0, 0.0, 0.0, 1.0];
        c.color = [1.0, 0.0, 0.0, 1.0];
        r.draw_triangle(a, b, c);
        let center = fb.pixel(16, 12);
        assert_eq!(center, [255, 0, 0, 255]);
        assert_eq!(fb.pixel(1, 1), [0, 0, 0, 255]);
    }

    #[test]
    fn depth_buffer_keeps_nearer_triangle() {
        let mut fb = Framebuffer::new(16, 16);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_state(DrawState {
            cull: false,
            ..DrawState::default()
        });
        let far = tri_ndc([-1.0, -1.0], [1.0, -1.0], [0.0, 1.0], 0.9);
        r.draw_triangle(far[0], far[1], far[2]);
        let mut near = tri_ndc([-1.0, -1.0], [1.0, -1.0], [0.0, 1.0], 0.1);
        for v in &mut near {
            v.color = [0.0, 1.0, 0.0, 1.0];
        }
        r.draw_triangle(near[0], near[1], near[2]);
        let p = fb.pixel(8, 12);
        assert_eq!(p, [0, 255, 0, 255]);
        let d = fb.depth_at(8, 12);
        assert!((d - 0.1).abs() < 1e-4);
    }

    #[test]
    fn clips_triangle_crossing_near_plane() {
        // One vertex behind the near plane: clipping keeps a polygon with
        // w > 0 and z >= 0 for every output vertex.
        let behind = ClipVertex::new([0.0, 0.0, -1.0, -1.0]);
        let a = ClipVertex::new([-1.0, -1.0, 0.5, 1.0]);
        let b = ClipVertex::new([1.0, 1.0, 0.5, 1.0]);
        let clipped = clip_polygon(&[behind, a, b]);
        assert!(!clipped.is_empty(), "partially visible triangle survives");
        for v in &clipped {
            assert!(v.position[3] > 0.0, "clipped w must be positive: {v:?}");
            assert!(v.position[2] >= -1e-4, "clipped z must be >= 0: {v:?}");
        }
        // Fully behind the camera: everything is clipped away.
        let behind2 = ClipVertex::new([0.0, 0.0, -2.0, -2.0]);
        let behind3 = ClipVertex::new([1.0, 0.0, -2.0, -2.0]);
        assert!(clip_polygon(&[behind, behind2, behind3]).is_empty());
    }

    #[test]
    fn textured_quad_samples_atlas_region() {
        let mut tex = Texture::solid(4, 4, [10, 20, 30, 255]);
        // Left half red, right half green in a 2x1 texture.
        let atlas = Texture::new(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
        tex.rgba[0..4].copy_from_slice(&[1, 2, 3, 255]);
        let mut fb = Framebuffer::new(8, 8);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_texture(Some(&atlas));
        r.set_state(DrawState {
            cull: false,
            ..DrawState::default()
        });
        let mut a = ClipVertex::new([-1.0, -1.0, 0.5, 1.0]);
        let mut b = ClipVertex::new([1.0, -1.0, 0.5, 1.0]);
        let mut c = ClipVertex::new([1.0, 1.0, 0.5, 1.0]);
        let mut d = ClipVertex::new([-1.0, 1.0, 0.5, 1.0]);
        a.uv = [0.0, 0.0];
        b.uv = [1.0, 0.0];
        c.uv = [1.0, 1.0];
        d.uv = [0.0, 1.0];
        r.draw_triangle(a, b, c);
        r.draw_triangle(a, c, d);
        // Left side samples the red texel, right side the green one.
        assert_eq!(fb.pixel(1, 4), [255, 0, 0, 255]);
        assert_eq!(fb.pixel(6, 4), [0, 255, 0, 255]);
    }

    #[test]
    fn backface_culling_rejects_clockwise() {
        let mut fb = Framebuffer::new(8, 8);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_state(DrawState::default());
        // Clockwise on screen (y-down): culled.
        let a = ClipVertex::new([-0.5, -0.5, 0.5, 1.0]);
        let b = ClipVertex::new([0.0, 0.5, 0.5, 1.0]);
        let c = ClipVertex::new([0.5, -0.5, 0.5, 1.0]);
        r.draw_triangle(a, b, c);
        let filled = (0..8 * 8).any(|i| fb.pixel(i % 8, i / 8) != [0, 0, 0, 255]);
        assert!(!filled);
    }

    #[test]
    fn alpha_blend_mixes_over_background() {
        let mut fb = Framebuffer::new(8, 8);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_state(DrawState {
            cull: false,
            blend: Blend::Alpha,
            ..DrawState::default()
        });
        let mut a = ClipVertex::new([-1.0, -1.0, 0.5, 1.0]);
        let mut b = ClipVertex::new([1.0, -1.0, 0.5, 1.0]);
        let mut c = ClipVertex::new([0.0, 1.0, 0.5, 1.0]);
        for v in [&mut a, &mut b, &mut c] {
            v.color = [1.0, 1.0, 1.0, 0.5];
        }
        r.draw_triangle(a, b, c);
        let p = fb.pixel(4, 6);
        assert!(p[0] > 100 && p[0] < 160, "half-white over black: {p:?}");
    }

    #[test]
    fn mip_chain_halves_until_one_by_one() {
        let tex = Texture::solid(8, 4, [100, 50, 25, 255]);
        let chain = tex.mip_chain();
        assert_eq!(chain.len(), 4); // 8x4, 4x2, 2x1, 1x1
        assert_eq!((chain[1].width, chain[1].height), (4, 2));
        assert_eq!((chain[3].width, chain[3].height), (1, 1));
        // Box filter of a solid color keeps the color.
        assert_eq!(chain[2].rgba[0..4], [100, 50, 25, 255]);
    }

    #[test]
    fn mip_chain_averages_checkerboard() {
        // 2x2 checkerboard averages to mid gray at level 1.
        let rgba = vec![
            255, 255, 255, 255, 0, 0, 0, 255, //
            0, 0, 0, 255, 255, 255, 255, 255,
        ];
        let tex = Texture::new(2, 2, rgba);
        let chain = tex.mip_chain();
        assert_eq!(chain[1].width, 1);
        assert!((chain[1].rgba[0] as i32 - 127).abs() <= 1);
    }

    #[test]
    fn post_tonemap_compresses_highlights() {
        let mut renderer = SoftwareRenderer::new(2, 2);
        renderer.clear([255, 255, 255, 255]);
        renderer.apply_post(&PostFx {
            tone_map: ToneMap::Reinhard,
            ..PostFx::default()
        });
        let p = renderer.framebuffer().pixel(0, 0);
        assert!(p[0] < 255 && p[0] > 100, "reinhard(1) = 0.5: {p:?}");
    }

    #[test]
    fn post_vignette_darkens_corners_not_center() {
        let mut renderer = SoftwareRenderer::new(9, 9);
        renderer.clear([200, 200, 200, 255]);
        renderer.apply_post(&PostFx {
            vignette: 0.9,
            ..PostFx::default()
        });
        let center = renderer.framebuffer().pixel(4, 4);
        let corner = renderer.framebuffer().pixel(0, 0);
        // The pixel at (4,4) is near the center: barely darkened.
        assert!(center[0] >= 195, "center stays bright: {center:?}");
        // The corner is far from the center: much darker.
        assert!(
            corner[0] < center[0] - 40,
            "corner {corner:?} vs center {center:?}"
        );
    }

    #[test]
    fn shadow_map_marks_occluded_ground() {
        // Light straight down: the ground plane at y=0 is shadowed where
        // the cube above it is, and lit away from it.
        let light_vp = Mat4::look_at_rh(
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ) * Mat4::orthographic_rh(-5.0, 5.0, -5.0, 5.0, 0.1, 20.0);
        let mut shadow = ShadowMap::new(64, light_vp);
        let cube = Mesh::quad([-1.0, 0.0], [1.0, 2.0], [0.0, 0.0], [1.0, 1.0]);
        shadow.render(&[(&cube, Mat4::IDENTITY)]);
        // Under the cube (projected at x in [-1,1], z = 0 plane -> the
        // quad's y maps to z): the world point below the occluder is dark.
        let lit = shadow.visibility([3.0, -1.0, 3.0]);
        assert!(lit > 0.9, "outside the occluder must be lit: {lit}");
    }

    #[test]
    fn mesh_pipeline_draws_quad_with_camera() {
        let mut renderer = SoftwareRenderer::new(64, 64);
        renderer.clear([0, 0, 0, 255]);
        let mesh = Mesh::quad([-1.0, -1.0], [1.0, 1.0], [0.0, 0.0], [1.0, 1.0]);
        let camera = Camera3D::orthographic(
            [0.0, 0.0, 5.0],
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            2.0,
            1.0,
            0.1,
            100.0,
        );
        let mut draw = MeshDraw::default();
        draw.state.cull = false;
        draw.light.ambient = [1.0, 1.0, 1.0];
        draw.light.dir_color = [0.0, 0.0, 0.0];
        renderer.draw_mesh(&mesh, &camera, &draw);
        let center = renderer.framebuffer().pixel(32, 32);
        assert_eq!(center, [255, 255, 255, 255]);
        assert!(renderer.stats().triangles >= 2);
    }

    #[test]
    fn stats_count_fragments_and_depth_rejections() {
        let mut fb = Framebuffer::new(8, 8);
        fb.clear([0, 0, 0, 255]);
        let mut r = Rasterizer::new(&mut fb);
        r.set_state(DrawState::default());
        // Two identical triangles: the second one is fully depth-rejected.
        let v = |x: f32, y: f32| {
            let mut c = ClipVertex::new([x, y, 0.25, 1.0]);
            c.uv = [0.0, 0.0];
            c
        };
        r.draw_triangle(v(-0.5, -0.5), v(0.5, -0.5), v(0.5, 0.5));
        let (first_fragments, first_rejected) = r.fragment_stats();
        r.draw_triangle(v(-0.5, -0.5), v(0.5, -0.5), v(0.5, 0.5));
        let (fragments, rejected) = r.fragment_stats();
        assert!(first_fragments > 0, "fragments must be counted");
        assert_eq!(first_rejected, 0);
        assert_eq!(
            rejected, first_fragments,
            "the identical second triangle is depth-rejected"
        );
        assert_eq!(fragments, first_fragments, "no new fragment is written");
    }

    #[test]
    fn sprite_pixel_coordinates_reach_the_framebuffer() {
        // Регрессия: draw_sprite передавал пиксели как clip-space, и спрайт
        // в (8, 8) отсекался right-плоскостью (w = 1).
        let mut renderer = SoftwareRenderer::new(64, 64);
        renderer.clear([0, 0, 0, 255]);
        let white = Texture::solid(2, 2, [255, 255, 255, 255]);
        renderer.draw_sprite(
            &white,
            &SoftwareSprite::new([8.0, 8.0], [16.0, 16.0]),
            Sampler::default(),
        );
        // Пиксель в центре спрайта (16, 16) закрашен, далёкий угол — нет.
        assert_eq!(renderer.framebuffer().pixel(16, 16), [255, 255, 255, 255]);
        assert_eq!(renderer.framebuffer().pixel(60, 60), [0, 0, 0, 255]);
    }

    #[test]
    fn sprite_with_negative_area_is_not_dropped() {
        // Порядок вершин спрайта даёт отрицательную площадь в y-down экране;
        // при cull = false он обязан растеризоваться.
        let mut renderer = SoftwareRenderer::new(64, 64);
        renderer.clear([0, 0, 0, 255]);
        let white = Texture::solid(2, 2, [255, 255, 255, 255]);
        renderer.draw_sprite(
            &white,
            &SoftwareSprite {
                rotation: 0.7,
                ..SoftwareSprite::new([20.0, 20.0], [20.0, 12.0])
            },
            Sampler::default(),
        );
        let lit = renderer
            .pixels()
            .chunks_exact(4)
            .filter(|p| p[0] > 0)
            .count();
        assert!(lit > 0, "rotated sprite left no pixels");
    }
}

#[test]
fn gradient_resets_depth_and_handles_single_rows() {
    let mut renderer = SoftwareRenderer::new(2, 3);
    renderer.fb.depth.fill(0.5);
    let top = [0, 20, 50, 255];
    let bottom = [100, 40, 10, 255];
    renderer.clear_gradient(top, bottom);
    assert_eq!(renderer.fb.pixel(0, 0), top);
    assert_eq!(renderer.fb.pixel(1, 1), [50, 30, 30, 255]);
    assert_eq!(renderer.fb.pixel(1, 2), bottom);
    assert!(renderer.fb.depth.iter().all(|d| d.is_infinite()));
    let mut single = SoftwareRenderer::new(1, 1);
    single.clear_gradient(top, bottom);
    assert_eq!(single.fb.pixel(0, 0), top);
}
