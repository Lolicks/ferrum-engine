//! Asset pipeline (Level 1, Phase 3 MVP).
//!
//! - [`AssetRegistry`]: path ↔ [`AssetId`] (deterministic GUID from kind+path),
//!   reference counting, dependency edges, loaded-cache eviction.
//! - Importers: PNG (rgba8 via the `png` decoder), WAV (PCM16, hand parser),
//!   OBJ (positions/uvs/normals/faces), GLB (container JSON header),
//!   TGA (truecolor/colormapped/grayscale, uncompressed + RLE), BMP
//!   (24/32 bpp uncompressed), PPM/PGM (binary P6/P5) and an SVG subset
//!   (rect/circle/ellipse fills rasterized — see [`parse_svg_subset`]),
//!   JPEG/WebP (via the `image` crate), FLAC/OGG-Vorbis (via `symphonia`)
//!   FBX meshes (binary v7500+ node tree + ASCII subset, see
//!   [`parse_fbx`]), text glTF manifests (external buffers resolved
//!   relative to the file, see [`import_gltf_mesh`]), PLY (ASCII/
//!   binary) and STL (ASCII/binary) meshes.
//! - Cooked format `FER1`: versioned, kind-tagged, optionally zlib-compressed.
//! - Loading: sync `load_sync`, or `request_load` on the job system
//!   (scoped jobs complete before the call returns — poll afterwards).
//! - Hot reload: `reload_if_changed` compares file stamp (len+mtime).

pub mod gltf;
pub use gltf::{
    GlbAlphaMode, GlbAnimation, GlbAnimationChannel, GlbAnimationPath, GlbImage, GlbMaterial,
    GlbMesh, GlbModel, GlbMorphTarget, GlbNode, GlbPrimitive, GlbSampler, GlbScene, GlbSkin,
    GlbTexture, GlbTextureRef, import_glb_scene, parse_glb_scene,
};

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::time::SystemTime;

// ---------------------------------------------------------------------------
// IDs and kinds
// ---------------------------------------------------------------------------

/// Deterministic asset identifier derived from (kind, canonical path string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId(pub u64);

impl AssetId {
    pub fn for_path(path: &str, kind: AssetKind) -> Self {
        // FNV-1a 64 over kind discriminant byte + path bytes, splitmix64 финал.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |byte: u8| {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(kind as u8);
        for b in path.bytes() {
            mix(b);
        }
        // splitmix64 finalizer
        let mut z = hash.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        AssetId(z ^ (z >> 31))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AssetKind {
    Texture2d = 1,
    Mesh = 2,
    Audio = 3,
    Scene = 4,
    Shader = 5,
    Data = 6,
}

impl AssetKind {
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "tga" | "bmp" | "ppm" | "pgm" | "svg" => {
                Self::Texture2d
            }
            "obj" | "fbx" | "gltf" | "glb" => Self::Mesh,
            "wav" | "ogg" | "flac" => Self::Audio,
            "ferscene" | "scene" => Self::Scene,
            "wgsl" | "glsl" | "hlsl" | "vert" | "frag" => Self::Shader,
            _ => Self::Data,
        }
    }

    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Texture2d),
            2 => Some(Self::Mesh),
            3 => Some(Self::Audio),
            4 => Some(Self::Scene),
            5 => Some(Self::Shader),
            6 => Some(Self::Data),
            _ => None,
        }
    }
}

fn kind_of_path(path: &str) -> AssetKind {
    let ext = path.rsplit('.').next().unwrap_or("");
    AssetKind::from_extension(ext)
}

// ---------------------------------------------------------------------------
// Loaded asset payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub normals: Vec<[f32; 3]>,
    /// Per-corner (position, uv, normal) indices, triangulated fan order;
    /// uv/normal use u32::MAX when absent in the source face.
    pub corners: Vec<[u32; 3]>,
    /// Diffuse material color (RGBA, linear-ish as authored).
    /// Opaque white when the source carries no material; FBX binary
    /// import fills it from the material connected to the geometry.
    pub diffuse: [f32; 4],
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioClipData {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

impl AudioClipData {
    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 || self.channels == 0 {
            return 0.0;
        }
        self.samples.len() as f64 / (self.sample_rate as f64 * self.channels as f64)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlbInfo {
    pub version: u32,
    pub meshes: Vec<String>,
    pub nodes: usize,
    pub images: usize,
    pub accessors: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LoadedAsset {
    Texture(RawImage),
    Mesh(MeshData),
    Audio(AudioClipData),
    Glb(GlbInfo),
    Data(Vec<u8>),
}

#[derive(Debug)]
pub enum AssetError {
    Io(String),
    UnsupportedFormat(String),
    Decode(String),
    Cooked(String),
    UnknownAsset(AssetId),
    /// A streaming/background load was cancelled before completion.
    Cancelled,
}

impl std::fmt::Display for AssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(m) => write!(f, "asset io error: {m}"),
            Self::UnsupportedFormat(m) => write!(f, "unsupported asset format: {m}"),
            Self::Decode(m) => write!(f, "asset decode error: {m}"),
            Self::Cooked(m) => write!(f, "cooked asset error: {m}"),
            Self::UnknownAsset(id) => write!(f, "unknown asset id {id:?}"),
            Self::Cancelled => write!(f, "asset load cancelled"),
        }
    }
}

impl std::error::Error for AssetError {}

fn io_err<E: std::fmt::Display>(e: E) -> AssetError {
    AssetError::Io(e.to_string())
}

// ---------------------------------------------------------------------------
// Importers
// ---------------------------------------------------------------------------

pub fn import_png(path: &Path) -> Result<RawImage, AssetError> {
    let file = std::fs::File::open(path).map_err(io_err)?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|e| AssetError::Decode(e.to_string()))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| AssetError::Decode(e.to_string()))?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(AssetError::Decode(format!(
            "PNG decoded to {:?}/{:?}, expected Rgba/Eight after EXPAND",
            info.color_type, info.bit_depth
        )));
    }
    buf.truncate(info.width as usize * info.height as usize * 4);
    Ok(RawImage {
        width: info.width,
        height: info.height,
        rgba: buf,
    })
}

pub fn import_wav(path: &Path) -> Result<AudioClipData, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_wav(&bytes)
}

pub fn parse_wav(bytes: &[u8]) -> Result<AudioClipData, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(err("not a RIFF/WAVE file"));
    }
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // format, channels, rate, bits
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let start = pos + 8;
        let end = start
            .checked_add(size)
            .ok_or_else(|| err("chunk size overflow"))?;
        if end > bytes.len() {
            return Err(err("chunk extends past file"));
        }
        match id {
            b"fmt " => {
                if size < 16 {
                    return Err(err("fmt chunk too small"));
                }
                let format = u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap());
                let channels = u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap());
                let rate = u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap());
                let bits = u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap());
                fmt = Some((format, channels, rate, bits));
            }
            b"data" => data = Some(&bytes[start..end]),
            _ => {}
        }
        pos = end + (size % 2);
    }
    let (format, channels, rate, bits) = fmt.ok_or_else(|| err("missing fmt chunk"))?;
    if format != 1 || bits != 16 {
        return Err(AssetError::UnsupportedFormat(format!(
            "only PCM16 WAV supported (format={format}, bits={bits})"
        )));
    }
    let data = data.ok_or_else(|| err("missing data chunk"))?;
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes(c.try_into().unwrap()))
        .collect();
    Ok(AudioClipData {
        sample_rate: rate,
        channels,
        samples,
    })
}

fn resolve_obj_index(token: &str, count: usize) -> Result<u32, AssetError> {
    let parsed: i64 = token
        .parse()
        .map_err(|_| AssetError::Decode(format!("invalid OBJ index '{token}'")))?;
    if parsed == 0 {
        return Err(AssetError::Decode(
            "OBJ indices are 1-based/relative, got 0".into(),
        ));
    }
    let resolved = if parsed > 0 {
        parsed - 1
    } else {
        count as i64 + parsed
    };
    if resolved < 0 || resolved as usize >= count {
        return Err(AssetError::Decode(format!(
            "OBJ index {token} out of range (count {count})"
        )));
    }
    Ok(resolved as u32)
}

/// Element cap for text meshes (OBJ): a hostile file with billions of
/// lines must fail cleanly instead of exhausting memory.
pub const MAX_OBJ_ELEMENTS: usize = 16 * 1024 * 1024;

/// Parse OBJ text (v/vt/vn/f, fan triangulation, negative relative indices).
/// Materials (mtllib/usemtl) are ignored in this MVP.
pub fn parse_obj_text(text: &str) -> Result<MeshData, AssetError> {
    parse_obj_text_limited(text, MAX_OBJ_ELEMENTS)
}

/// [`parse_obj_text`] with an explicit element cap (tests use small caps).
pub fn parse_obj_text_limited(text: &str, max_elements: usize) -> Result<MeshData, AssetError> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut corners: Vec<[u32; 3]> = Vec::new();
    let decode = |m: &str| AssetError::Decode(m.to_string());
    let over_limit = |what: &str| {
        AssetError::Decode(format!(
            "OBJ {what} exceeds the {max_elements}-element limit"
        ))
    };
    for (lineno, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("v") => {
                let nums: Result<Vec<f32>, _> = parts.take(3).map(|t| t.parse()).collect();
                let v = nums.map_err(|_| decode(&format!("line {}: bad vertex", lineno + 1)))?;
                if v.len() < 3 {
                    return Err(decode(&format!(
                        "line {}: vertex needs 3 floats",
                        lineno + 1
                    )));
                }
                if positions.len() >= max_elements {
                    return Err(over_limit("positions"));
                }
                positions.push([v[0], v[1], v[2]]);
            }
            Some("vt") => {
                let nums: Result<Vec<f32>, _> = parts.take(2).map(|t| t.parse()).collect();
                let v = nums.map_err(|_| decode(&format!("line {}: bad uv", lineno + 1)))?;
                if v.len() < 2 {
                    return Err(decode(&format!("line {}: uv needs 2 floats", lineno + 1)));
                }
                if uvs.len() >= max_elements {
                    return Err(over_limit("uvs"));
                }
                uvs.push([v[0], v[1]]);
            }
            Some("vn") => {
                let nums: Result<Vec<f32>, _> = parts.take(3).map(|t| t.parse()).collect();
                let v = nums.map_err(|_| decode(&format!("line {}: bad normal", lineno + 1)))?;
                if v.len() < 3 {
                    return Err(decode(&format!(
                        "line {}: normal needs 3 floats",
                        lineno + 1
                    )));
                }
                if normals.len() >= max_elements {
                    return Err(over_limit("normals"));
                }
                normals.push([v[0], v[1], v[2]]);
            }
            Some("f") => {
                let mut face: Vec<[u32; 3]> = Vec::new();
                for token in parts {
                    let mut segs = token.split('/');
                    let p = resolve_obj_index(segs.next().unwrap_or(""), positions.len())?;
                    let vt = match segs.next() {
                        Some("") | None => u32::MAX,
                        Some(t) => resolve_obj_index(t, uvs.len())?,
                    };
                    let vn = match segs.next() {
                        Some("") | None => u32::MAX,
                        Some(t) => resolve_obj_index(t, normals.len())?,
                    };
                    face.push([p, vt, vn]);
                }
                if face.len() < 3 {
                    return Err(decode(&format!(
                        "line {}: face needs >= 3 vertices",
                        lineno + 1
                    )));
                }
                // A polygon with N corners produces N-2 triangles: check
                // before pushing so a single huge face cannot overflow.
                if corners.len() + (face.len() - 2) * 3 > max_elements {
                    return Err(over_limit("triangle corners"));
                }
                for i in 1..face.len() - 1 {
                    corners.push(face[0]);
                    corners.push(face[i]);
                    corners.push(face[i + 1]);
                }
            }
            _ => {}
        }
    }
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];
    for p in &positions {
        for i in 0..3 {
            bounds_min[i] = bounds_min[i].min(p[i]);
            bounds_max[i] = bounds_max[i].max(p[i]);
        }
    }
    if positions.is_empty() {
        bounds_min = [0.0; 3];
        bounds_max = [0.0; 3];
    }
    Ok(MeshData {
        positions,
        uvs,
        normals,
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min,
        bounds_max,
    })
}

pub fn import_obj(path: &Path) -> Result<MeshData, AssetError> {
    let text = std::fs::read_to_string(path).map_err(io_err)?;
    parse_obj_text(&text)
}

pub fn parse_glb(bytes: &[u8]) -> Result<GlbInfo, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    if bytes.len() < 20 {
        return Err(err("GLB too small"));
    }
    let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let length = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if magic != 0x4654_6C67 {
        return Err(err("bad GLB magic"));
    }
    if version != 2 {
        return Err(AssetError::UnsupportedFormat(format!(
            "GLB version {version} unsupported (only 2)"
        )));
    }
    if length > bytes.len() {
        return Err(err("GLB length exceeds file"));
    }
    let chunk_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let chunk_type = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    if chunk_type != 0x4E4F_534A {
        return Err(err("first GLB chunk is not JSON"));
    }
    let json_end = 20usize
        .checked_add(chunk_len)
        .ok_or_else(|| err("chunk overflow"))?;
    if json_end > bytes.len() {
        return Err(err("JSON chunk extends past file"));
    }
    let json_text =
        std::str::from_utf8(&bytes[20..json_end]).map_err(|_| err("GLB JSON is not UTF-8"))?;
    let value: serde_json::Value = serde_json::from_str(json_text)
        .map_err(|e| AssetError::Decode(format!("GLB JSON: {e}")))?;
    let meshes = value
        .get("meshes")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .map(|m| {
                    m.get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let count = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0)
    };
    Ok(GlbInfo {
        version,
        meshes,
        nodes: count("nodes"),
        images: count("images"),
        accessors: count("accessors"),
    })
}

pub fn import_glb(path: &Path) -> Result<GlbInfo, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_glb(&bytes)
}

/// Extract real geometry from a GLB container: every mesh primitive
/// (all meshes merged into one [`MeshData`] with per-primitive index
/// offsets) from the embedded BIN chunk. Supported subset: buffer 0
/// embedded in the BIN chunk; float32 POSITION/NORMAL/TEXCOORD_0
/// accessors (strided bufferViews allowed); u8/u16/u32 SCALAR indices;
/// triangle (mode 4) and triangle-strip (mode 5) primitives. Materials,
/// textures, node transforms, skins and animations are not imported —
/// geometry only. External buffers return `UnsupportedFormat`.
pub fn parse_glb_mesh(bytes: &[u8]) -> Result<MeshData, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let unsupported = |m: &str| AssetError::UnsupportedFormat(m.to_string());
    if bytes.len() < 20 {
        return Err(err("GLB too small"));
    }
    let magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let length = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if magic != 0x4654_6C67 {
        return Err(err("bad GLB magic"));
    }
    if version != 2 {
        return Err(unsupported("GLB version != 2"));
    }
    if length > bytes.len() {
        return Err(err("GLB length exceeds file"));
    }
    let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let json_type = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    if json_type != 0x4E4F_534A {
        return Err(err("first GLB chunk is not JSON"));
    }
    let json_end = 20usize
        .checked_add(json_len)
        .ok_or_else(|| err("chunk overflow"))?;
    if json_end > bytes.len() {
        return Err(err("JSON chunk extends past file"));
    }
    let json_text =
        std::str::from_utf8(&bytes[20..json_end]).map_err(|_| err("GLB JSON is not UTF-8"))?;
    let root: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| err(&format!("GLB JSON: {e}")))?;

    // Embedded binary chunk (buffer 0), when present.
    let mut bin: &[u8] = &[];
    if json_end + 8 <= bytes.len() {
        let bin_len =
            u32::from_le_bytes(bytes[json_end..json_end + 4].try_into().unwrap()) as usize;
        let bin_type = u32::from_le_bytes(bytes[json_end + 4..json_end + 8].try_into().unwrap());
        if bin_type == 0x004E_4942 {
            let bin_end = (json_end + 8)
                .checked_add(bin_len)
                .ok_or_else(|| err("BIN chunk overflow"))?;
            if bin_end > bytes.len() {
                return Err(err("BIN chunk extends past file"));
            }
            bin = &bytes[json_end + 8..bin_end];
        }
    }

    let array = |key: &str| -> Vec<&serde_json::Value> {
        root.get(key)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };
    let buffer_views = array("bufferViews");
    let accessors = array("accessors");
    if accessors.is_empty() {
        return Err(err("GLB contains no accessors (no mesh geometry)"));
    }

    // (bufferView index, absolute byte offset in BIN, stride, count)
    let accessor_layout = |idx: usize| -> Result<(usize, usize, usize, usize, u32), AssetError> {
        let acc = accessors
            .get(idx)
            .ok_or_else(|| err("GLB accessor index out of range"))?;
        let get = |k: &str| acc.get(k).and_then(|v| v.as_u64());
        let buffer_view =
            get("bufferView").ok_or_else(|| err("GLB accessor without bufferView"))? as usize;
        let byte_offset = get("byteOffset").unwrap_or(0) as usize;
        let count = get("count").ok_or_else(|| err("GLB accessor without count"))? as usize;
        let comp_type =
            get("componentType").ok_or_else(|| err("GLB accessor without componentType"))? as u32;
        let bv = buffer_views
            .get(buffer_view)
            .ok_or_else(|| err("GLB bufferView index out of range"))?;
        if bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) != 0 {
            return Err(unsupported("GLB external buffers are not supported"));
        }
        let bv_offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let elem_size = match comp_type {
            5126 => 4,
            5123 => 2,
            5121 => 1,
            5125 => 4,
            other => {
                return Err(unsupported(&format!(
                    "GLB componentType {other} unsupported"
                )));
            }
        };
        let ty = acc.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let ncomp: usize = match ty {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => {
                return Err(unsupported(&format!(
                    "GLB accessor type '{ty}' unsupported"
                )));
            }
        };
        // Normalized integer attributes are not converted to float —
        // geometry accessors in real exporters are float32; reject loudly.
        if comp_type != 5126 && acc.get("normalized").and_then(|v| v.as_bool()) == Some(true) {
            return Err(unsupported("GLB normalized integer attributes unsupported"));
        }
        let tight = elem_size * ncomp;
        let stride = bv
            .get("byteStride")
            .and_then(|v| v.as_u64())
            .map(|s| s as usize)
            .unwrap_or(tight);
        if stride < tight {
            return Err(err("GLB bufferView byteStride smaller than element"));
        }
        let base = bv_offset
            .checked_add(byte_offset)
            .ok_or_else(|| err("GLB accessor offset overflow"))?;
        // `count` is attacker-controlled JSON: every element must fit in
        // the BIN chunk, otherwise callers would preallocate gigabytes
        // before the first bounds check fails.
        let span = count
            .checked_mul(stride)
            .ok_or_else(|| err("GLB accessor size overflow"))?;
        if base.checked_add(span).is_none_or(|end| end > bin.len()) {
            return Err(err("GLB accessor data extends past BIN chunk"));
        }
        Ok((base, stride, count, tight, comp_type))
    };

    let read_f32s = |idx: usize, expect_ty: &str| -> Result<Vec<f32>, AssetError> {
        let (base, stride, count, tight, comp_type) = accessor_layout(idx)?;
        if comp_type != 5126 {
            return Err(unsupported("GLB float attribute is not float32"));
        }
        let want = match expect_ty {
            "VEC2" => 2,
            "VEC3" => 3,
            _ => 1,
        };
        if tight != want * 4 {
            return Err(err("GLB accessor element size mismatch"));
        }
        let mut out = Vec::with_capacity(count * want);
        for i in 0..count {
            let off = base
                .checked_add(
                    i.checked_mul(stride)
                        .ok_or_else(|| err("GLB element overflow"))?,
                )
                .ok_or_else(|| err("GLB element overflow"))?;
            let raw = bin
                .get(off..off + tight)
                .ok_or_else(|| err("GLB accessor data extends past BIN chunk"))?;
            for c in raw.chunks_exact(4) {
                out.push(f32::from_le_bytes(c.try_into().unwrap()));
            }
        }
        Ok(out)
    };

    let read_indices = |idx: usize| -> Result<Vec<u32>, AssetError> {
        let (base, stride, count, tight, comp_type) = accessor_layout(idx)?;
        if stride != tight {
            return Err(unsupported("GLB strided index accessor unsupported"));
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let off = base
                .checked_add(
                    i.checked_mul(tight)
                        .ok_or_else(|| err("GLB index overflow"))?,
                )
                .ok_or_else(|| err("GLB index overflow"))?;
            let raw = bin
                .get(off..off + tight)
                .ok_or_else(|| err("GLB index data extends past BIN chunk"))?;
            let v = match comp_type {
                5121 => raw[0] as u32,
                5123 => u16::from_le_bytes(raw.try_into().unwrap()) as u32,
                _ => u32::from_le_bytes(raw.try_into().unwrap()),
            };
            out.push(v);
        }
        Ok(out)
    };

    let u64_field = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64());

    let mut mesh = MeshData {
        positions: Vec::new(),
        uvs: Vec::new(),
        normals: Vec::new(),
        corners: Vec::new(),
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min: [0.0; 3],
        bounds_max: [0.0; 3],
    };
    let mut any_primitive = false;
    for mesh_val in array("meshes") {
        let primitives = mesh_val
            .get("primitives")
            .and_then(|p| p.as_array())
            .ok_or_else(|| err("GLB mesh without primitives"))?;
        for prim in primitives {
            any_primitive = true;
            let mode = u64_field(prim, "mode").unwrap_or(4);
            if mode != 4 && mode != 5 {
                return Err(unsupported(&format!(
                    "GLB primitive mode {mode} unsupported (triangles/strip only)"
                )));
            }
            let attrs = prim
                .get("attributes")
                .and_then(|a| a.as_object())
                .ok_or_else(|| err("GLB primitive without attributes"))?;
            let pos_idx = attrs
                .get("POSITION")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| err("GLB primitive without POSITION"))?
                as usize;
            let flat = read_f32s(pos_idx, "VEC3")?;
            let base = mesh.positions.len() as u32;
            for tri in flat.chunks_exact(3) {
                mesh.positions.push([tri[0], tri[1], tri[2]]);
            }
            let vert_count = (flat.len() / 3) as u32;
            let normal_base = match attrs.get("NORMAL").and_then(|v| v.as_u64()) {
                Some(nidx) => {
                    let nflat = read_f32s(nidx as usize, "VEC3")?;
                    if nflat.len() != flat.len() {
                        return Err(err("GLB NORMAL count differs from POSITION"));
                    }
                    let b = mesh.normals.len() as u32;
                    for tri in nflat.chunks_exact(3) {
                        mesh.normals.push([tri[0], tri[1], tri[2]]);
                    }
                    Some(b)
                }
                None => None,
            };
            let uv_base = match attrs.get("TEXCOORD_0").and_then(|v| v.as_u64()) {
                Some(tidx) => {
                    let tflat = read_f32s(tidx as usize, "VEC2")?;
                    if tflat.len() != vert_count as usize * 2 {
                        return Err(err("GLB TEXCOORD_0 count differs from POSITION"));
                    }
                    let b = mesh.uvs.len() as u32;
                    for pair in tflat.chunks_exact(2) {
                        mesh.uvs.push([pair[0], pair[1]]);
                    }
                    Some(b)
                }
                None => None,
            };
            let seq: Vec<u32> = match prim.get("indices").and_then(|v| v.as_u64()) {
                Some(iidx) => read_indices(iidx as usize)?,
                None => (0..vert_count).collect(),
            };
            let check = |i: u32| -> Result<[u32; 3], AssetError> {
                if i >= vert_count {
                    return Err(err("GLB index out of range for primitive"));
                }
                Ok([
                    base + i,
                    uv_base.map_or(u32::MAX, |b| b + i),
                    normal_base.map_or(u32::MAX, |b| b + i),
                ])
            };
            if mode == 4 {
                if seq.len() % 3 != 0 {
                    return Err(err("GLB triangle index count not multiple of 3"));
                }
                for tri in seq.chunks_exact(3) {
                    mesh.corners.push(check(tri[0])?);
                    mesh.corners.push(check(tri[1])?);
                    mesh.corners.push(check(tri[2])?);
                }
            } else {
                // Triangle strip: alternating winding keeps faces outward.
                for i in 0..seq.len().saturating_sub(2) {
                    let (a, b, c) = if i % 2 == 0 {
                        (seq[i], seq[i + 1], seq[i + 2])
                    } else {
                        (seq[i + 1], seq[i], seq[i + 2])
                    };
                    mesh.corners.push(check(a)?);
                    mesh.corners.push(check(b)?);
                    mesh.corners.push(check(c)?);
                }
            }
        }
    }
    if !any_primitive {
        return Err(err("GLB contains no mesh primitives"));
    }
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for i in 0..3 {
            bounds_min[i] = bounds_min[i].min(p[i]);
            bounds_max[i] = bounds_max[i].max(p[i]);
        }
    }
    if mesh.positions.is_empty() {
        bounds_min = [0.0; 3];
        bounds_max = [0.0; 3];
    }
    mesh.bounds_min = bounds_min;
    mesh.bounds_max = bounds_max;
    Ok(mesh)
}

pub fn import_glb_mesh(path: &Path) -> Result<MeshData, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_glb_mesh(&bytes)
}

/// Merge every primitive of a parsed glTF/GLB scene into one
/// [`MeshData`] (geometry only: node transforms, materials, skins
/// and animations are not baked in — same subset as
/// [`parse_glb_mesh`], plus external buffers/images resolved by
/// [`gltf::import_glb_scene`]).
pub fn merge_glb_model(model: &gltf::GlbModel) -> Result<MeshData, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let unsupported = |m: &str| AssetError::UnsupportedFormat(m.to_string());
    let mut mesh = MeshData {
        positions: Vec::new(),
        uvs: Vec::new(),
        normals: Vec::new(),
        corners: Vec::new(),
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min: [0.0; 3],
        bounds_max: [0.0; 3],
    };
    let mut any_primitive = false;
    for gltf_mesh in &model.meshes {
        for prim in &gltf_mesh.primitives {
            if prim.positions.is_empty() {
                continue;
            }
            any_primitive = true;
            let vert_count = prim.positions.len() as u32;
            let base = mesh.positions.len() as u32;
            mesh.positions.extend_from_slice(&prim.positions);
            let normal_base = if !prim.normals.is_empty() && prim.normals.len() as u32 == vert_count
            {
                let b = mesh.normals.len() as u32;
                mesh.normals.extend_from_slice(&prim.normals);
                Some(b)
            } else {
                None
            };
            let uv_base = if !prim.uvs.is_empty() && prim.uvs.len() as u32 == vert_count {
                let b = mesh.uvs.len() as u32;
                mesh.uvs.extend_from_slice(&prim.uvs);
                Some(b)
            } else {
                None
            };
            let check = |i: u32| -> Result<[u32; 3], AssetError> {
                if i >= vert_count {
                    return Err(err("glTF index out of range for primitive"));
                }
                Ok([
                    base + i,
                    uv_base.map_or(u32::MAX, |b| b + i),
                    normal_base.map_or(u32::MAX, |b| b + i),
                ])
            };
            let seq: Vec<u32> = if prim.indices.is_empty() {
                (0..vert_count).collect()
            } else {
                prim.indices.clone()
            };
            match prim.mode {
                4 => {
                    if seq.len() % 3 != 0 {
                        return Err(err("glTF triangle index count not multiple of 3"));
                    }
                    for tri in seq.chunks_exact(3) {
                        mesh.corners.push(check(tri[0])?);
                        mesh.corners.push(check(tri[1])?);
                        mesh.corners.push(check(tri[2])?);
                    }
                }
                5 => {
                    for i in 0..seq.len().saturating_sub(2) {
                        let (a, b, c) = if i % 2 == 0 {
                            (seq[i], seq[i + 1], seq[i + 2])
                        } else {
                            (seq[i + 1], seq[i], seq[i + 2])
                        };
                        mesh.corners.push(check(a)?);
                        mesh.corners.push(check(b)?);
                        mesh.corners.push(check(c)?);
                    }
                }
                other => {
                    return Err(unsupported(&format!(
                        "glTF primitive mode {other} unsupported (triangles/strip only)"
                    )));
                }
            }
        }
    }
    if !any_primitive {
        return Err(err("glTF contains no mesh primitives"));
    }
    let (bounds_min, bounds_max) = fbx_bounds(&mesh.positions);
    mesh.bounds_min = bounds_min;
    mesh.bounds_max = bounds_max;
    Ok(mesh)
}

/// Import a text `.gltf` (or `.glb`) file as one merged [`MeshData`],
/// resolving external `.bin` buffers relative to the file — the
/// text counterpart of [`import_glb_mesh`].
pub fn import_gltf_mesh(path: &Path) -> Result<MeshData, AssetError> {
    let model = gltf::import_glb_scene(path)?;
    merge_glb_model(&model)
}

// ---------------------------------------------------------------------------
// TGA / BMP / PPM importers (hand parsers, bounds-checked)
// ---------------------------------------------------------------------------

fn decode_pc_pixel(bytes: &[u8], bpp: u8) -> Result<[u8; 4], AssetError> {
    // BGR(A)/ARGB1555/gray sample -> RGBA, per TGA/BMP conventions.
    let err = |m: &str| AssetError::Decode(m.to_string());
    match bpp {
        32 => Ok([bytes[2], bytes[1], bytes[0], bytes[3]]),
        24 => Ok([bytes[2], bytes[1], bytes[0], 255]),
        16 => {
            let v = u16::from_le_bytes([bytes[0], bytes[1]]);
            let expand = |c: u16| -> u8 { ((c << 3) | (c >> 2)) as u8 };
            Ok([
                expand((v >> 10) & 0x1F),
                expand((v >> 5) & 0x1F),
                expand(v & 0x1F),
                if v & 0x8000 != 0 { 255 } else { 0 },
            ])
        }
        8 => Ok([bytes[0], bytes[0], bytes[0], 255]),
        other => Err(err(&format!("unsupported bits-per-pixel {other}"))),
    }
}

/// Parse a TGA image: types 1/2/3 (colormapped/truecolor/grayscale) and
/// their RLE counterparts 9/10/11; 8/16/24/32 bpp; both vertical origins
/// and right-origin flipping honoured. Output is always top-left RGBA8.
pub fn parse_tga(bytes: &[u8]) -> Result<RawImage, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    if bytes.len() < 18 {
        return Err(err("TGA too small"));
    }
    let id_len = bytes[0] as usize;
    let cmap_type = bytes[1];
    let img_type = bytes[2];
    let cmap_start = u16::from_le_bytes([bytes[3], bytes[4]]) as usize;
    let cmap_len = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;
    let cmap_depth = bytes[7];
    let width = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let height = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
    let bpp = bytes[16];
    let descriptor = bytes[17];
    if width == 0 || height == 0 {
        return Err(err("TGA has zero dimensions"));
    }
    if !matches!(img_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return Err(AssetError::UnsupportedFormat(format!(
            "TGA image type {img_type} unsupported"
        )));
    }
    if !matches!(bpp, 8 | 16 | 24 | 32) {
        return Err(AssetError::UnsupportedFormat(format!(
            "TGA bpp {bpp} unsupported (8/16/24/32)"
        )));
    }
    let colormapped = matches!(img_type, 1 | 9);
    let rle = img_type >= 9;
    let mut pos = 18usize
        .checked_add(id_len)
        .ok_or_else(|| err("TGA overflow"))?;
    if pos > bytes.len() {
        return Err(err("TGA id field extends past file"));
    }
    // Color map palette (decoded to RGBA entries). Slots before
    // cmap_start are implicit transparent entries.
    if cmap_type != 0 && cmap_start > 0 {
        // A crafted header could claim 65535 implicit entries with no
        // palette data behind it; require at least one byte per entry.
        if cmap_start > bytes.len() {
            return Err(err("TGA colormap start extends past file"));
        }
    }
    let mut palette: Vec<[u8; 4]> = if cmap_type != 0 {
        vec![[0, 0, 0, 0]; cmap_start]
    } else {
        Vec::new()
    };
    if cmap_type != 0 {
        if !matches!(cmap_depth, 15 | 16 | 24 | 32) {
            return Err(AssetError::UnsupportedFormat(format!(
                "TGA colormap depth {cmap_depth} unsupported"
            )));
        }
        let entry_bytes = (cmap_depth as usize).div_ceil(8);
        let pal_bpp: u8 = if cmap_depth == 15 { 16 } else { cmap_depth };
        for i in 0..cmap_len {
            let s = pos + i * entry_bytes;
            let e = s
                .checked_add(entry_bytes)
                .ok_or_else(|| err("TGA colormap overflow"))?;
            if e > bytes.len() {
                return Err(err("TGA colormap extends past file"));
            }
            let px = if pal_bpp == 15 || pal_bpp == 16 {
                decode_pc_pixel(&bytes[s..e], 16)?
            } else {
                decode_pc_pixel(&bytes[s..e], pal_bpp)?
            };
            palette.push(px);
        }
        pos += cmap_len * entry_bytes;
    }
    let index_bytes = (bpp as usize).div_ceil(8);
    let total = width
        .checked_mul(height)
        .ok_or_else(|| err("TGA dimensions overflow"))?;
    let read_pixel = |data: &[u8], at: usize| -> Result<[u8; 4], AssetError> {
        let e = at
            .checked_add(index_bytes)
            .ok_or_else(|| err("TGA pixel overflow"))?;
        if e > data.len() {
            return Err(err("TGA pixel data extends past file"));
        }
        if colormapped {
            let idx = match index_bytes {
                1 => data[at] as usize,
                2 => u16::from_le_bytes([data[at], data[at + 1]]) as usize,
                _ => {
                    return Err(AssetError::UnsupportedFormat(
                        "TGA colormapped index wider than 16 bits".into(),
                    ));
                }
            };
            palette
                .get(idx)
                .copied()
                .ok_or_else(|| err("TGA palette index out of range"))
        } else {
            decode_pc_pixel(&data[at..e], bpp)
        }
    };
    let mut pixels: Vec<[u8; 4]> = Vec::with_capacity(total);
    if rle {
        while pixels.len() < total {
            if pos >= bytes.len() {
                return Err(err("TGA RLE data truncated"));
            }
            let header = bytes[pos];
            pos += 1;
            let count = (header & 0x7F) as usize + 1;
            if header & 0x80 != 0 {
                let px = read_pixel(bytes, pos)?;
                pos += index_bytes;
                for _ in 0..count {
                    if pixels.len() >= total {
                        return Err(err("TGA RLE packet overruns image"));
                    }
                    pixels.push(px);
                }
            } else {
                for _ in 0..count {
                    if pixels.len() >= total {
                        return Err(err("TGA RLE packet overruns image"));
                    }
                    pixels.push(read_pixel(bytes, pos)?);
                    pos += index_bytes;
                }
            }
        }
    } else {
        for i in 0..total {
            pixels.push(read_pixel(bytes, pos + i * index_bytes)?);
        }
    }
    // File order is bottom-left unless descriptor bit 5 (top) / bit 4 (right).
    let top_origin = descriptor & 0x20 != 0;
    let right_origin = descriptor & 0x10 != 0;
    let mut rgba = vec![0u8; total * 4];
    for y in 0..height {
        let src_y = if top_origin { y } else { height - 1 - y };
        for x in 0..width {
            let src_x = if right_origin { width - 1 - x } else { x };
            let px = pixels[src_y * width + src_x];
            let dst = (y * width + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&px);
        }
    }
    Ok(RawImage {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

pub fn import_tga(path: &Path) -> Result<RawImage, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_tga(&bytes)
}

/// Parse an uncompressed 24/32 bpp BMP (BITMAPINFOHEADER family).
/// Bottom-up and top-down (negative height) row orders are supported.
/// Checked RGBA byte length for a decoded image, capped at 512 MiB.
/// Header-only crafted files (claiming gigantic dimensions but carrying
/// no pixel data) must fail with `Decode`, not abort on allocation.
fn rgba_alloc_len(width: usize, height: usize) -> Result<usize, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let px = width
        .checked_mul(height)
        .ok_or_else(|| err("image dimensions overflow"))?;
    let bytes = px
        .checked_mul(4)
        .ok_or_else(|| err("image dimensions overflow"))?;
    if bytes > 512 * 1024 * 1024 {
        return Err(err("image dimensions too large (rgba > 512 MiB)"));
    }
    Ok(bytes)
}

pub fn parse_bmp(bytes: &[u8]) -> Result<RawImage, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err(err("not a BMP file"));
    }
    let data_offset = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let header_size = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
    if header_size < 40 {
        return Err(AssetError::UnsupportedFormat(format!(
            "BMP header size {header_size} unsupported (need >= 40)"
        )));
    }
    let width_i = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height_i = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
    let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
    if width_i <= 0 || height_i == 0 {
        return Err(err("BMP has invalid dimensions"));
    }
    if compression != 0 || !matches!(bpp, 24 | 32) {
        return Err(AssetError::UnsupportedFormat(format!(
            "only uncompressed 24/32bpp BMP supported (bpp={bpp}, compression={compression})"
        )));
    }
    let (width, height, top_down) = (
        width_i as usize,
        height_i.unsigned_abs() as usize,
        height_i < 0,
    );
    let row_stride = ((width * bpp as usize / 8) + 3) & !3;
    let bytes_per_px = (bpp / 8) as usize;
    let mut rgba = vec![0u8; rgba_alloc_len(width, height)?];
    for row in 0..height {
        let src_row = if top_down { row } else { height - 1 - row };
        let row_start = data_offset
            .checked_add(src_row * row_stride)
            .ok_or_else(|| err("BMP offset overflow"))?;
        for x in 0..width {
            let s = row_start + x * bytes_per_px;
            let e = s + bytes_per_px;
            if e > bytes.len() {
                return Err(err("BMP pixel data extends past file"));
            }
            let px = decode_pc_pixel(&bytes[s..e], bpp as u8)?;
            let d = (row * width + x) * 4;
            rgba[d..d + 4].copy_from_slice(&px);
        }
    }
    Ok(RawImage {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

pub fn import_bmp(path: &Path) -> Result<RawImage, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_bmp(&bytes)
}

/// Parse binary PPM (P6) / PGM (P5). `maxval` below 255 is rescaled.
pub fn parse_ppm(bytes: &[u8]) -> Result<RawImage, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0usize;
    // Header tokens are ASCII whitespace separated, '#' comments allowed.
    while tokens.len() < 4 && i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b.is_ascii_whitespace() {
            i += 1;
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'#' {
                i += 1;
            }
            tokens.push(String::from_utf8_lossy(&bytes[start..i]).into_owned());
        }
    }
    if tokens.len() < 4 {
        return Err(err("PPM/PGM header truncated"));
    }
    // Exactly one whitespace byte separates header from raster.
    if i < bytes.len() && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    let magic = tokens[0].as_str();
    let width: usize = tokens[1].parse().map_err(|_| err("bad PPM width"))?;
    let height: usize = tokens[2].parse().map_err(|_| err("bad PPM height"))?;
    let maxval: u32 = tokens[3].parse().map_err(|_| err("bad PPM maxval"))?;
    if width == 0 || height == 0 || maxval == 0 || maxval > 65535 {
        return Err(err("PPM/PGM header values out of range"));
    }
    let channels = match magic {
        "P6" => 3usize,
        "P5" => 1usize,
        other => {
            return Err(AssetError::UnsupportedFormat(format!(
                "only binary P6/P5 supported, got {other}"
            )));
        }
    };
    let sample_bytes = if maxval > 255 { 2 } else { 1 };
    let needed = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(channels * sample_bytes))
        .ok_or_else(|| err("PPM size overflow"))?;
    if i + needed > bytes.len() {
        return Err(err("PPM/PGM raster truncated"));
    }
    let scale = |v: u32| -> u8 { ((v * 255 + maxval / 2) / maxval).min(255) as u8 };
    let read_sample = |at: usize| -> u32 {
        if sample_bytes == 1 {
            bytes[at] as u32
        } else {
            u16::from_be_bytes([bytes[at], bytes[at + 1]]) as u32
        }
    };
    let mut rgba = vec![0u8; width * height * 4];
    for px in 0..width * height {
        let s = i + px * channels * sample_bytes;
        let d = px * 4;
        if channels == 3 {
            rgba[d] = scale(read_sample(s));
            rgba[d + 1] = scale(read_sample(s + sample_bytes));
            rgba[d + 2] = scale(read_sample(s + 2 * sample_bytes));
        } else {
            let g = scale(read_sample(s));
            rgba[d] = g;
            rgba[d + 1] = g;
            rgba[d + 2] = g;
        }
        rgba[d + 3] = 255;
    }
    Ok(RawImage {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

pub fn import_ppm(path: &Path) -> Result<RawImage, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_ppm(&bytes)
}

fn svg_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    // Naive `name="value"` / `name='value'` extraction inside one tag slice.
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if tag[i..].starts_with(name) {
            let after = i + name.len();
            let rest = tag[after..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                let quote = rest.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &rest[1..];
                    let end = inner.find(quote)?;
                    return Some(&inner[..end]);
                }
                return None;
            }
            i = after.max(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

fn svg_num(tag: &str, name: &str, default: f32) -> f32 {
    svg_attr(tag, name)
        .and_then(|v| {
            let v = v.trim().trim_end_matches("px");
            v.parse::<f32>().ok()
        })
        .unwrap_or(default)
}

fn svg_color(value: Option<&str>) -> [u8; 4] {
    let Some(v) = value else {
        return [0, 0, 0, 255];
    };
    let v = v.trim();
    if let Some(hex) = v.strip_prefix('#') {
        let parse2 = |s: &str| u8::from_str_radix(s, 16).unwrap_or(0);
        return match hex.len() {
            3 => [
                parse2(&hex[0..1].repeat(2)),
                parse2(&hex[1..2].repeat(2)),
                parse2(&hex[2..3].repeat(2)),
                255,
            ],
            6 => [
                parse2(&hex[0..2]),
                parse2(&hex[2..4]),
                parse2(&hex[4..6]),
                255,
            ],
            8 => [
                parse2(&hex[0..2]),
                parse2(&hex[2..4]),
                parse2(&hex[4..6]),
                parse2(&hex[6..8]),
            ],
            _ => [0, 0, 0, 255],
        };
    }
    match v.to_ascii_lowercase().as_str() {
        "white" => [255, 255, 255, 255],
        "red" => [255, 0, 0, 255],
        "green" => [0, 128, 0, 255],
        "blue" => [0, 0, 255, 255],
        "yellow" => [255, 255, 0, 255],
        "cyan" => [0, 255, 255, 255],
        "magenta" => [255, 0, 255, 255],
        "orange" => [255, 165, 0, 255],
        "gray" | "grey" => [128, 128, 128, 255],
        "transparent" | "none" => [0, 0, 0, 0],
        _ => [0, 0, 0, 255],
    }
}

/// Rasterize the supported SVG subset: a root `width`/`height` (or
/// `viewBox`) canvas plus `<rect>`/`<circle>`/`<ellipse>` elements with
/// `fill` (hex or a small named-color set) and `opacity`/`fill-opacity`.
/// Other elements (path/text/image/gradients/transforms/CSS) are ignored —
/// convert those sources to PNG in an external tool. Shapes paint in
/// document order with simple alpha compositing over a transparent canvas.
pub fn parse_svg_subset(text: &str) -> Result<RawImage, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let Some(svg_start) = text.find("<svg") else {
        return Err(err("SVG: no <svg> root element"));
    };
    let root_end = text[svg_start..]
        .find('>')
        .map(|e| svg_start + e)
        .ok_or_else(|| err("SVG: unterminated <svg> tag"))?;
    let root = &text[svg_start..=root_end];
    let (mut width, mut height) = (svg_num(root, "width", 0.0), svg_num(root, "height", 0.0));
    if width <= 0.0 || height <= 0.0 {
        if let Some(view_box) = svg_attr(root, "viewBox") {
            let parts: Vec<&str> = view_box.split_whitespace().collect();
            if parts.len() == 4 {
                width = parts[2].parse().unwrap_or(0.0);
                height = parts[3].parse().unwrap_or(0.0);
            }
        }
    }
    if width <= 0.0 || height <= 0.0 || width > 16384.0 || height > 16384.0 {
        return Err(err(
            "SVG: positive width/height (or viewBox) <= 16384 required",
        ));
    }
    // Canvas is ceil(width) x ceil(height); viewBox units map 1:1 onto
    // pixels when width/height came from the viewBox itself.
    let (w, h) = (width.ceil() as usize, height.ceil() as usize);
    let mut rgba = vec![0u8; rgba_alloc_len(w, h)?];
    let blend = |rgba: &mut [u8], px: usize, py: usize, color: [u8; 4], alpha_scale: f32| {
        let d = (py * w + px) * 4;
        let a = (color[3] as f32 / 255.0 * alpha_scale).clamp(0.0, 1.0);
        for c in 0..3 {
            rgba[d + c] = (color[c] as f32 * a + rgba[d + c] as f32 * (1.0 - a)).round() as u8;
        }
        let dst_a = rgba[d + 3] as f32 / 255.0;
        rgba[d + 3] = ((a + dst_a * (1.0 - a)) * 255.0).round() as u8;
    };
    let mut pos = root_end + 1;
    while let Some(rel) = text[pos..].find('<') {
        let start = pos + rel;
        let Some(end_rel) = text[start..].find('>') else {
            break;
        };
        let end = start + end_rel;
        let tag = &text[start..=end];
        let body = tag.trim_start_matches('<').trim_start_matches('/');
        let elem = body
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let fill = svg_color(svg_attr(tag, "fill"));
        let alpha = svg_num(tag, "fill-opacity", svg_num(tag, "opacity", 1.0));
        match elem {
            "rect" => {
                let (x, y) = (svg_num(tag, "x", 0.0), svg_num(tag, "y", 0.0));
                let (rw, rh) = (svg_num(tag, "width", 0.0), svg_num(tag, "height", 0.0));
                for py in 0..h {
                    for px in 0..w {
                        let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                        if fx >= x && fx < x + rw && fy >= y && fy < y + rh {
                            blend(&mut rgba, px, py, fill, alpha);
                        }
                    }
                }
            }
            "circle" => {
                let (cx, cy, r) = (
                    svg_num(tag, "cx", 0.0),
                    svg_num(tag, "cy", 0.0),
                    svg_num(tag, "r", 0.0),
                );
                for py in 0..h {
                    for px in 0..w {
                        let dx = px as f32 + 0.5 - cx;
                        let dy = py as f32 + 0.5 - cy;
                        if dx * dx + dy * dy <= r * r {
                            blend(&mut rgba, px, py, fill, alpha);
                        }
                    }
                }
            }
            "ellipse" => {
                let (cx, cy, rx, ry) = (
                    svg_num(tag, "cx", 0.0),
                    svg_num(tag, "cy", 0.0),
                    svg_num(tag, "rx", 0.0),
                    svg_num(tag, "ry", 0.0),
                );
                if rx > 0.0 && ry > 0.0 {
                    for py in 0..h {
                        for px in 0..w {
                            let dx = (px as f32 + 0.5 - cx) / rx;
                            let dy = (py as f32 + 0.5 - cy) / ry;
                            if dx * dx + dy * dy <= 1.0 {
                                blend(&mut rgba, px, py, fill, alpha);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        pos = end + 1;
    }
    Ok(RawImage {
        width: w as u32,
        height: h as u32,
        rgba,
    })
}

pub fn import_svg(path: &Path) -> Result<RawImage, AssetError> {
    let text = std::fs::read_to_string(path).map_err(io_err)?;
    parse_svg_subset(&text)
}

// ---------------------------------------------------------------------------
// FBX mesh import (binary v7500+ node tree + ASCII subset)
// ---------------------------------------------------------------------------

fn fbx_bounds(positions: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];
    for p in positions {
        for i in 0..3 {
            bounds_min[i] = bounds_min[i].min(p[i]);
            bounds_max[i] = bounds_max[i].max(p[i]);
        }
    }
    if positions.is_empty() {
        bounds_min = [0.0; 3];
        bounds_max = [0.0; 3];
    }
    (bounds_min, bounds_max)
}

/// How an FBX layer element (normals/UVs) maps onto polygon corners.
#[derive(Debug, Clone, Copy)]
enum FbxAttrMap<'a> {
    None,
    /// One attribute per vertex: index = vertex index.
    ByVertex,
    /// One attribute per polygon vertex, in stream order: index = ordinal.
    Direct,
    /// Index array into the attribute array, per polygon vertex.
    Indexed(&'a [i32]),
}

impl FbxAttrMap<'_> {
    fn resolve(self, vertex: u32, ordinal: u32) -> u32 {
        match self {
            Self::None => u32::MAX,
            Self::ByVertex => vertex,
            Self::Direct => ordinal,
            Self::Indexed(ix) => ix.get(ordinal as usize).map_or(u32::MAX, |v| *v as u32),
        }
    }
}

fn fbx_resolve_attr_map<'a>(
    mapping: Option<&str>,
    reference: Option<&str>,
    array_len: usize,
    positions_len: usize,
    total_poly_vertices: usize,
    index_array: Option<&'a [i32]>,
) -> FbxAttrMap<'a> {
    let indexed_ok = |ix: &[i32]| ix.iter().all(|v| *v >= 0 && (*v as usize) < array_len);
    match (mapping, reference) {
        (Some("ByPolygonVertex"), Some("IndexToDirect")) => {
            if let Some(ix) = index_array.filter(|ix| indexed_ok(ix)) {
                return FbxAttrMap::Indexed(ix);
            }
            if array_len >= total_poly_vertices && total_poly_vertices > 0 {
                return FbxAttrMap::Direct;
            }
        }
        (Some("ByPolygonVertex"), _)
            if array_len >= total_poly_vertices && total_poly_vertices > 0 =>
        {
            return FbxAttrMap::Direct;
        }
        (Some("ByVertex"), _) if array_len == positions_len && positions_len > 0 => {
            return FbxAttrMap::ByVertex;
        }
        _ => {}
    }
    // No (usable) mapping info: fall back to the only consistent reading.
    if array_len == positions_len && positions_len > 0 {
        FbxAttrMap::ByVertex
    } else if total_poly_vertices > 0 && array_len >= total_poly_vertices {
        FbxAttrMap::Direct
    } else {
        FbxAttrMap::None
    }
}

fn fbx_triangulate(
    indices: &[i64],
    vertex_offset: u32,
    normal_map: FbxAttrMap<'_>,
    uv_map: FbxAttrMap<'_>,
    corners: &mut Vec<[u32; 3]>,
) -> Result<(), AssetError> {
    let decode = |m: &str| AssetError::Decode(m.to_string());
    // (vertex index, polygon-vertex ordinal) per polygon vertex.
    let mut polygon: Vec<(u32, u32)> = Vec::new();
    let mut ordinal: u32 = 0;
    let emit = |poly: &[(u32, u32)], corners: &mut Vec<[u32; 3]>| {
        if poly.len() < 3 {
            return;
        }
        let corner = |entry: (u32, u32)| -> [u32; 3] {
            [
                entry.0 + vertex_offset,
                uv_map.resolve(entry.0, entry.1),
                normal_map.resolve(entry.0, entry.1),
            ]
        };
        for i in 1..poly.len() - 1 {
            corners.push(corner(poly[0]));
            corners.push(corner(poly[i]));
            corners.push(corner(poly[i + 1]));
        }
    };
    for &raw in indices {
        if raw < 0 {
            // FBX negative index: bitwise NOT = last vertex of polygon.
            polygon.push(((!raw) as u32, ordinal));
            emit(&polygon, corners);
            polygon.clear();
        } else {
            polygon.push((raw as u32, ordinal));
        }
        ordinal = ordinal.saturating_add(1);
    }
    if !polygon.is_empty() {
        return Err(decode("FBX polygon indices end mid-polygon"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum FbxProp {
    #[allow(dead_code)]
    Int(i64),
    #[allow(dead_code)]
    F64(f64),
    #[allow(dead_code)]
    Text(String),
    #[allow(dead_code)]
    Raw(Vec<u8>),
    ArrayF64(Vec<f64>),
    ArrayI32(Vec<i32>),
}

#[derive(Debug, Clone)]
struct FbxNode {
    name: String,
    props: Vec<FbxProp>,
    children: Vec<FbxNode>,
}

struct FbxCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> FbxCursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AssetError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| AssetError::Decode("FBX size overflow".into()))?;
        if end > self.buf.len() {
            return Err(AssetError::Decode("FBX data truncated".into()));
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, AssetError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, AssetError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, AssetError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn i16(&mut self) -> Result<i16, AssetError> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, AssetError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64, AssetError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, AssetError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> Result<f64, AssetError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

fn fbx_read_array(cur: &mut FbxCursor, elem_size: usize) -> Result<Vec<u8>, AssetError> {
    let decode = |m: &str| AssetError::Decode(m.to_string());
    let count = cur.u32()? as usize;
    let encoding = cur.u32()?;
    let compressed_len = cur.u32()? as usize;
    let stored = cur.take(compressed_len)?.to_vec();
    let raw_len = count
        .checked_mul(elem_size)
        .ok_or_else(|| decode("FBX array size overflow"))?;
    // Attacker-controlled count must not drive a preallocation or an
    // unbounded decompression: cap per-array raw size (256 MiB) and
    // stop the zlib reader one byte past the expected length — the
    // exact-length check below rejects anything else.
    const MAX_FBX_ARRAY_BYTES: usize = 256 * 1024 * 1024;
    if raw_len > MAX_FBX_ARRAY_BYTES {
        return Err(decode("FBX array too large"));
    }
    match encoding {
        0 => {
            if stored.len() != raw_len {
                return Err(decode("FBX raw array length mismatch"));
            }
            Ok(stored)
        }
        1 => {
            let decoder = flate2::read::ZlibDecoder::new(&stored[..]);
            let mut out = Vec::with_capacity(raw_len);
            decoder
                .take((raw_len as u64).saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| decode(&format!("FBX zlib array: {e}")))?;
            if out.len() != raw_len {
                return Err(decode("FBX decompressed array length mismatch"));
            }
            Ok(out)
        }
        other => Err(decode(&format!("FBX array encoding {other} unsupported"))),
    }
}

/// Maximum FBX node nesting depth. Real files nest <20 deep; the cap
/// turns a crafted deeply-nested file (stack overflow via recursion)
/// into a controlled Decode error.
const MAX_FBX_NODE_DEPTH: usize = 64;

fn fbx_parse_node(
    cur: &mut FbxCursor,
    depth: usize,
    wide: bool,
) -> Result<Option<FbxNode>, AssetError> {
    if depth > MAX_FBX_NODE_DEPTH {
        return Err(AssetError::Decode("FBX node nesting too deep".into()));
    }
    let start = cur.pos;
    // Node headers: FBX < 7500 uses three u32 fields + u8 name length;
    // FBX >= 7500 widens the three numeric fields to u64.
    let (end_offset, num_props) = if wide {
        (cur.u64()? as usize, cur.u64()? as usize)
    } else {
        (cur.u32()? as usize, cur.u32()? as usize)
    };
    let _prop_bytes = if wide { cur.u64()? } else { cur.u32()? as u64 };
    let name_len = cur.u8()? as usize;
    if end_offset == 0 && num_props == 0 && name_len == 0 {
        return Ok(None); // null terminator record
    }
    if end_offset <= start || end_offset > cur.buf.len() {
        return Err(AssetError::Decode(
            "FBX node end offset out of range".into(),
        ));
    }
    let name = String::from_utf8_lossy(cur.take(name_len)?).into_owned();
    let mut props = Vec::with_capacity(num_props.min(1024));
    for _ in 0..num_props {
        let code = cur.u8()? as char;
        let prop = match code {
            'Y' => FbxProp::Int(cur.i16()? as i64),
            'I' => FbxProp::Int(cur.i32()? as i64),
            'L' => FbxProp::Int(cur.i64()?),
            'F' => FbxProp::F64(cur.f32()? as f64),
            'D' => FbxProp::F64(cur.f64()?),
            'S' => {
                let len = cur.u32()? as usize;
                FbxProp::Text(String::from_utf8_lossy(cur.take(len)?).into_owned())
            }
            'R' => {
                let len = cur.u32()? as usize;
                FbxProp::Raw(cur.take(len)?.to_vec())
            }
            'c' => FbxProp::Int(i64::from(cur.u8()?)),
            'f' => {
                let raw = fbx_read_array(cur, 4)?;
                FbxProp::ArrayF64(
                    raw.chunks_exact(4)
                        .map(|c| f32::from_le_bytes(c.try_into().unwrap()) as f64)
                        .collect(),
                )
            }
            'd' => {
                let raw = fbx_read_array(cur, 8)?;
                FbxProp::ArrayF64(
                    raw.chunks_exact(8)
                        .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
                        .collect(),
                )
            }
            'i' => {
                let raw = fbx_read_array(cur, 4)?;
                FbxProp::ArrayI32(
                    raw.chunks_exact(4)
                        .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
                        .collect(),
                )
            }
            'l' => {
                let raw = fbx_read_array(cur, 8)?;
                FbxProp::ArrayI32(
                    raw.chunks_exact(8)
                        .map(|c| i64::from_le_bytes(c.try_into().unwrap()) as i32)
                        .collect(),
                )
            }
            'b' => {
                let raw = fbx_read_array(cur, 1)?;
                FbxProp::Raw(raw)
            }
            other => {
                return Err(AssetError::UnsupportedFormat(format!(
                    "FBX property code '{other}' unsupported"
                )));
            }
        };
        props.push(prop);
    }
    let mut children = Vec::new();
    while cur.pos < end_offset {
        match fbx_parse_node(cur, depth + 1, wide)? {
            Some(child) => children.push(child),
            None => break,
        }
    }
    cur.pos = end_offset;
    Ok(Some(FbxNode {
        name,
        props,
        children,
    }))
}

fn fbx_collect_geometry<'a>(node: &'a FbxNode, out: &mut Vec<&'a FbxNode>) {
    if node.name == "Geometry" {
        out.push(node);
    }
    for child in &node.children {
        fbx_collect_geometry(child, out);
    }
}

fn fbx_child_array_f64<'a>(node: &'a FbxNode, name: &str) -> Option<&'a [f64]> {
    let child = node.children.iter().find(|c| c.name == name)?;
    child.props.iter().find_map(|p| match p {
        FbxProp::ArrayF64(values) => Some(values.as_slice()),
        _ => None,
    })
}

fn fbx_child_array_i32<'a>(node: &'a FbxNode, name: &str) -> Option<&'a [i32]> {
    let child = node.children.iter().find(|c| c.name == name)?;
    child.props.iter().find_map(|p| match p {
        FbxProp::ArrayI32(values) => Some(values.as_slice()),
        _ => None,
    })
}

fn fbx_layer_text<'a>(layer: Option<&'a FbxNode>, name: &str) -> Option<&'a str> {
    let layer = layer?;
    let node = layer.children.iter().find(|c| c.name == name)?;
    node.props.iter().find_map(|p| match p {
        FbxProp::Text(s) => Some(s.as_str()),
        _ => None,
    })
}

fn fbx_layer_i32<'a>(layer: Option<&'a FbxNode>, names: &[&str]) -> Option<&'a [i32]> {
    let layer = layer?;
    names.iter().find_map(|n| fbx_child_array_i32(layer, n))
}

fn fbx_geometry_to_mesh(geometry: &FbxNode) -> Result<MeshData, AssetError> {
    let decode = |m: &str| AssetError::Decode(m.to_string());
    let vertices = fbx_child_array_f64(geometry, "Vertices")
        .ok_or_else(|| decode("FBX Geometry without Vertices array"))?;
    let indices = fbx_child_array_i32(geometry, "PolygonVertexIndex")
        .ok_or_else(|| decode("FBX Geometry without PolygonVertexIndex"))?;
    let normal_layer = geometry
        .children
        .iter()
        .find(|c| c.name == "LayerElementNormal");
    let normals: &[f64] = normal_layer
        .and_then(|layer| fbx_child_array_f64(layer, "Normals"))
        .unwrap_or(&[]);
    let uv_layer = geometry
        .children
        .iter()
        .find(|c| c.name == "LayerElementUV");
    let uv_flat: &[f64] = uv_layer
        .and_then(|layer| fbx_child_array_f64(layer, "UV"))
        .unwrap_or(&[]);
    let positions: Vec<[f32; 3]> = vertices
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();
    let normals3: Vec<[f32; 3]> = normals
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();
    let uvs: Vec<[f32; 2]> = uv_flat
        .chunks_exact(2)
        .map(|c| [c[0] as f32, c[1] as f32])
        .collect();
    let total_poly_vertices = indices.len();
    let normal_map = fbx_resolve_attr_map(
        fbx_layer_text(normal_layer, "MappingInformationType"),
        fbx_layer_text(normal_layer, "ReferenceInformationType"),
        normals3.len(),
        positions.len(),
        total_poly_vertices,
        fbx_layer_i32(normal_layer, &["NormalsIndex", "NormalIndex"]),
    );
    let uv_map = fbx_resolve_attr_map(
        fbx_layer_text(uv_layer, "MappingInformationType"),
        fbx_layer_text(uv_layer, "ReferenceInformationType"),
        uvs.len(),
        positions.len(),
        total_poly_vertices,
        fbx_layer_i32(uv_layer, &["UVIndex"]),
    );
    let indices_i64: Vec<i64> = indices.iter().map(|v| *v as i64).collect();
    let mut corners = Vec::new();
    fbx_triangulate(&indices_i64, 0, normal_map, uv_map, &mut corners)?;
    let (bounds_min, bounds_max) = fbx_bounds(&positions);
    Ok(MeshData {
        positions,
        uvs,
        normals: normals3,
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min,
        bounds_max,
    })
}

struct FbxConnection {
    kind: String,
    child: i64,
    parent: i64,
}

fn fbx_node_id(node: &FbxNode) -> Option<i64> {
    node.props.iter().find_map(|p| match p {
        FbxProp::Int(v) => Some(*v),
        _ => None,
    })
}

fn fbx_objects<'a>(roots: &'a [FbxNode]) -> HashMap<i64, &'a FbxNode> {
    let mut map = HashMap::new();
    for root in roots {
        if root.name == "Objects" {
            for child in &root.children {
                if let Some(id) = fbx_node_id(child) {
                    map.insert(id, child);
                }
            }
        }
    }
    map
}

fn fbx_connections(roots: &[FbxNode]) -> Vec<FbxConnection> {
    let mut out = Vec::new();
    for root in roots {
        if root.name != "Connections" {
            continue;
        }
        for c in &root.children {
            if c.name != "C" {
                continue;
            }
            let kind = c.props.iter().find_map(|p| match p {
                FbxProp::Text(s) => Some(s.clone()),
                _ => None,
            });
            let mut ids = c.props.iter().filter_map(|p| match p {
                FbxProp::Int(v) => Some(*v),
                _ => None,
            });
            if let (Some(kind), Some(child), Some(parent)) = (kind, ids.next(), ids.next()) {
                out.push(FbxConnection {
                    kind,
                    child,
                    parent,
                });
            }
        }
    }
    out
}

fn fbx_prop70_values(node: &FbxNode, name: &str) -> Option<Vec<f64>> {
    let props70 = node.children.iter().find(|c| c.name == "Properties70")?;
    for p in &props70.children {
        if p.name != "P" {
            continue;
        }
        let pname = p.props.iter().find_map(|x| match x {
            FbxProp::Text(s) => Some(s.as_str()),
            _ => None,
        });
        if pname == Some(name) {
            return Some(
                p.props
                    .iter()
                    .filter_map(|x| match x {
                        FbxProp::F64(v) => Some(*v),
                        _ => None,
                    })
                    .collect(),
            );
        }
    }
    None
}

fn fbx_quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Euler XYZ (degrees, intrinsic) to quaternion, matching FBX
/// `Lcl Rotation` with the default rotation order.
fn fbx_euler_xyz_quat(e: [f32; 3]) -> [f32; 4] {
    let (hx, hy, hz) = (
        e[0].to_radians() * 0.5,
        e[1].to_radians() * 0.5,
        e[2].to_radians() * 0.5,
    );
    let qx = [hx.sin(), 0.0, 0.0, hx.cos()];
    let qy = [0.0, hy.sin(), 0.0, hy.cos()];
    let qz = [0.0, 0.0, hz.sin(), hz.cos()];
    fbx_quat_mul(fbx_quat_mul(qz, qy), qx)
}

fn fbx_prop70_vec3(node: &FbxNode, name: &str, fallback: [f32; 3]) -> [f32; 3] {
    fbx_prop70_values(node, name)
        .filter(|v| v.len() >= 3)
        .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32])
        .unwrap_or(fallback)
}

fn fbx_model_local_matrix(model: &FbxNode) -> [f32; 16] {
    let t = fbx_prop70_vec3(model, "Lcl Translation", [0.0, 0.0, 0.0]);
    let r = fbx_prop70_vec3(model, "Lcl Rotation", [0.0, 0.0, 0.0]);
    let s = fbx_prop70_vec3(model, "Lcl Scaling", [1.0, 1.0, 1.0]);
    gltf::mat4_trs(t, fbx_euler_xyz_quat(r), s)
}

/// World matrix for a geometry: walk Model parents through OO
/// connections (geometry → model → parent model → … → root) and
/// compose local TRS matrices root-first.
fn fbx_world_matrix(
    geom_id: i64,
    objects: &HashMap<i64, &FbxNode>,
    conns: &[FbxConnection],
) -> [f32; 16] {
    let mut chain: Vec<i64> = Vec::new();
    let mut cur = conns
        .iter()
        .find(|c| c.kind == "OO" && c.child == geom_id)
        .map(|c| c.parent);
    let mut guard = 0usize;
    while let Some(mid) = cur {
        guard += 1;
        if guard > 64 {
            break;
        }
        let Some(node) = objects.get(&mid) else {
            break;
        };
        if node.name != "Model" {
            break;
        }
        chain.push(mid);
        cur = conns
            .iter()
            .find(|c| c.kind == "OO" && c.child == mid)
            .map(|c| c.parent);
    }
    let mut world = gltf::mat4_identity();
    for mid in chain.iter().rev() {
        world = gltf::mat4_mul(world, fbx_model_local_matrix(objects[mid]));
    }
    world
}

fn fbx_apply_matrix(mesh: &mut MeshData, m: [f32; 16]) {
    for p in &mut mesh.positions {
        let [x, y, z] = *p;
        *p = [
            m[0] * x + m[4] * y + m[8] * z + m[12],
            m[1] * x + m[5] * y + m[9] * z + m[13],
            m[2] * x + m[6] * y + m[10] * z + m[14],
        ];
    }
    // Normal matrix: inverse-transpose of the upper 3x3 (cofactor
    // matrix divided by the determinant), renormalized.
    let (a, b, c) = (m[0], m[4], m[8]);
    let (d, e, f) = (m[1], m[5], m[9]);
    let (g, h, i) = (m[2], m[6], m[10]);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-12 {
        return;
    }
    let inv = 1.0 / det;
    let n = [
        [
            (e * i - f * h) * inv,
            -(d * i - f * g) * inv,
            (d * h - e * g) * inv,
        ],
        [
            -(b * i - c * h) * inv,
            (a * i - c * g) * inv,
            -(a * h - b * g) * inv,
        ],
        [
            (b * f - c * e) * inv,
            -(a * f - c * d) * inv,
            (a * e - b * d) * inv,
        ],
    ];
    for nrm in &mut mesh.normals {
        let [x, y, z] = *nrm;
        let v = [
            n[0][0] * x + n[0][1] * y + n[0][2] * z,
            n[1][0] * x + n[1][1] * y + n[1][2] * z,
            n[2][0] * x + n[2][1] * y + n[2][2] * z,
        ];
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        if len > 1e-12 {
            *nrm = [v[0] / len, v[1] / len, v[2] / len];
        }
    }
}

fn fbx_material_diffuse(mat: &FbxNode) -> [f32; 4] {
    let rgb = fbx_prop70_values(mat, "Diffuse").or_else(|| fbx_prop70_values(mat, "DiffuseColor"));
    let alpha = fbx_prop70_values(mat, "Opacity")
        .and_then(|v| v.first().copied())
        .unwrap_or(1.0);
    match rgb {
        Some(v) if v.len() >= 3 => [v[0] as f32, v[1] as f32, v[2] as f32, alpha as f32],
        _ => [1.0, 1.0, 1.0, 1.0],
    }
}

fn fbx_geometry_diffuse(
    geom_id: i64,
    objects: &HashMap<i64, &FbxNode>,
    conns: &[FbxConnection],
) -> [f32; 4] {
    for c in conns {
        if c.kind == "OO" && c.parent == geom_id {
            if let Some(node) = objects.get(&c.child) {
                if node.name == "Material" {
                    return fbx_material_diffuse(node);
                }
            }
        }
    }
    [1.0, 1.0, 1.0, 1.0]
}

fn parse_fbx_binary(bytes: &[u8]) -> Result<MeshData, AssetError> {
    if bytes.len() < 27 {
        return Err(AssetError::Decode("FBX binary too small".into()));
    }
    let version = u32::from_le_bytes(bytes[23..27].try_into().unwrap());
    if version < 7000 {
        return Err(AssetError::UnsupportedFormat(format!(
            "binary FBX version {version} unsupported (need >= 7000; export a newer binary or ASCII FBX instead)"
        )));
    }
    // FBX >= 7500 widens node header fields to u64; older binaries
    // (7000..=7499, e.g. Blender's default 7.4) use u32 headers.
    let wide = version >= 7500;
    let mut cur = FbxCursor {
        buf: bytes,
        pos: 27,
    };
    let mut roots = Vec::new();
    while cur.pos < bytes.len() {
        match fbx_parse_node(&mut cur, 0, wide)? {
            Some(node) => roots.push(node),
            None => break,
        }
    }
    let mut geometries: Vec<&FbxNode> = Vec::new();
    for root in &roots {
        fbx_collect_geometry(root, &mut geometries);
    }
    if geometries.is_empty() {
        return Err(AssetError::Decode(
            "FBX binary has no Geometry nodes".into(),
        ));
    }
    let objects = fbx_objects(&roots);
    let conns = fbx_connections(&roots);
    // Merge all geometries, offsetting indices (OBJ importer semantics:
    // one MeshData out). Model node transforms are baked into the
    // vertices; the merged diffuse is the first connected material's
    // color (per-geometry materials are a documented subset limit).
    let mut merged_positions = Vec::new();
    let mut merged_normals = Vec::new();
    let mut merged_uvs = Vec::new();
    let mut merged_corners = Vec::new();
    let mut merged_diffuse: Option<[f32; 4]> = None;
    for geometry in geometries {
        let mut mesh = fbx_geometry_to_mesh(geometry)?;
        if let Some(geom_id) = fbx_node_id(geometry) {
            let world = fbx_world_matrix(geom_id, &objects, &conns);
            if world != gltf::mat4_identity() {
                fbx_apply_matrix(&mut mesh, world);
            }
            let gdiffuse = fbx_geometry_diffuse(geom_id, &objects, &conns);
            if merged_diffuse.is_none() && gdiffuse != [1.0, 1.0, 1.0, 1.0] {
                merged_diffuse = Some(gdiffuse);
            }
        }
        let v_offset = merged_positions.len() as u32;
        let n_offset = merged_normals.len() as u32;
        let uv_offset = merged_uvs.len() as u32;
        merged_positions.extend_from_slice(&mesh.positions);
        merged_normals.extend_from_slice(&mesh.normals);
        merged_uvs.extend_from_slice(&mesh.uvs);
        for corner in &mesh.corners {
            merged_corners.push([
                corner[0] + v_offset,
                if corner[1] == u32::MAX {
                    u32::MAX
                } else {
                    corner[1] + uv_offset
                },
                if corner[2] == u32::MAX {
                    u32::MAX
                } else {
                    corner[2] + n_offset
                },
            ]);
        }
    }
    let (bounds_min, bounds_max) = fbx_bounds(&merged_positions);
    Ok(MeshData {
        positions: merged_positions,
        uvs: merged_uvs,
        normals: merged_normals,
        corners: merged_corners,
        diffuse: merged_diffuse.unwrap_or([1.0, 1.0, 1.0, 1.0]),
        bounds_min,
        bounds_max,
    })
}

fn fbx_ascii_array(text: &str, key: &str) -> Option<Vec<f64>> {
    let start = text.find(key)?;
    let rest = &text[start..];
    let a_pos = rest.find("a:")?;
    let after = &rest[a_pos + 2..];
    let end = after.find('}')?;
    let body = &after[..end];
    let mut values = Vec::new();
    for token in body.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        values.push(token.parse::<f64>().ok()?);
    }
    Some(values)
}

fn fbx_ascii_quoted(text: &str, layer_marker: &str, key: &str) -> Option<String> {
    let start = text.find(layer_marker)?;
    let rest = &text[start..];
    let pos = rest.find(key)?;
    let after = &rest[pos + key.len()..];
    let q1 = after.find('"')?;
    let q2 = after[q1 + 1..].find('"')?;
    Some(after[q1 + 1..q1 + 1 + q2].to_string())
}

fn parse_fbx_ascii(text: &str) -> Result<MeshData, AssetError> {
    let decode = |m: &str| AssetError::Decode(m.to_string());
    let vertices = fbx_ascii_array(text, "Vertices:")
        .ok_or_else(|| decode("ASCII FBX without Vertices array"))?;
    let indices_f = fbx_ascii_array(text, "PolygonVertexIndex:")
        .ok_or_else(|| decode("ASCII FBX without PolygonVertexIndex"))?;
    let indices: Vec<i64> = indices_f.iter().map(|v| *v as i64).collect();
    let positions: Vec<[f32; 3]> = vertices
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();
    if positions.is_empty() {
        return Err(decode("ASCII FBX Vertices is empty"));
    }
    let normals_f = fbx_ascii_array(text, "Normals:").unwrap_or_default();
    let normals3: Vec<[f32; 3]> = normals_f
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();
    let uv_f = fbx_ascii_array(text, "UV:").unwrap_or_default();
    let uvs: Vec<[f32; 2]> = uv_f
        .chunks_exact(2)
        .map(|c| [c[0] as f32, c[1] as f32])
        .collect();
    let uv_index_f = fbx_ascii_array(text, "UVIndex:").unwrap_or_default();
    let uv_index: Vec<i32> = uv_index_f.iter().map(|v| *v as i32).collect();
    let total_poly_vertices = indices.len();
    let normal_map = fbx_resolve_attr_map(
        fbx_ascii_quoted(text, "LayerElementNormal", "MappingInformationType:").as_deref(),
        fbx_ascii_quoted(text, "LayerElementNormal", "ReferenceInformationType:").as_deref(),
        normals3.len(),
        positions.len(),
        total_poly_vertices,
        None,
    );
    let uv_map = fbx_resolve_attr_map(
        fbx_ascii_quoted(text, "LayerElementUV", "MappingInformationType:").as_deref(),
        fbx_ascii_quoted(text, "LayerElementUV", "ReferenceInformationType:").as_deref(),
        uvs.len(),
        positions.len(),
        total_poly_vertices,
        if uv_index.is_empty() {
            None
        } else {
            Some(uv_index.as_slice())
        },
    );
    let mut corners = Vec::new();
    fbx_triangulate(&indices, 0, normal_map, uv_map, &mut corners)?;
    let (bounds_min, bounds_max) = fbx_bounds(&positions);
    Ok(MeshData {
        positions,
        uvs,
        normals: normals3,
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min,
        bounds_max,
    })
}

/// Parse an FBX mesh: binary (v7000+, node tree: Geometry →
/// Vertices/PolygonVertexIndex/LayerElementNormal/LayerElementUV;
/// 32-bit node headers below 7500, 64-bit from 7500) or ASCII FBX
/// text with the same arrays. Multiple geometries merge into one
/// [`MeshData`]. Normals and UVs are imported with their FBX
/// mapping modes (ByVertex, or ByPolygonVertex Direct /
/// IndexToDirect); layers without consistent mapping data degrade
/// to absent attributes (`u32::MAX` in corners), never to garbage.
/// Binary files also bake in Model node TRS transforms (hierarchy
/// via Connections) and take the diffuse color of the first
/// material connected to each geometry.
pub fn parse_fbx(bytes: &[u8]) -> Result<MeshData, AssetError> {
    if bytes.starts_with(b"Kaydara FBX Binary") {
        parse_fbx_binary(bytes)
    } else {
        let text = String::from_utf8_lossy(bytes);
        parse_fbx_ascii(&text)
    }
}

pub fn import_fbx(path: &Path) -> Result<MeshData, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_fbx(&bytes)
}

// ---------------------------------------------------------------------------
// PLY / STL importers (hand parsers, bounds-checked)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum PlyTy {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl PlyTy {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "char" | "int8" => Self::I8,
            "uchar" | "uint8" => Self::U8,
            "short" | "int16" => Self::I16,
            "ushort" | "uint16" => Self::U16,
            "int" | "int32" => Self::I32,
            "uint" | "uint32" => Self::U32,
            "float" | "float32" => Self::F32,
            "double" | "float64" => Self::F64,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

fn ply_read_scalar(
    ty: PlyTy,
    bytes: &[u8],
    pos: &mut usize,
    little: bool,
) -> Result<f64, AssetError> {
    let decode = |m: &str| AssetError::Decode(m.to_string());
    let end = pos
        .checked_add(ty.size())
        .ok_or_else(|| decode("PLY offset overflow"))?;
    let raw = bytes
        .get(*pos..end)
        .ok_or_else(|| decode("PLY binary body truncated"))?;
    *pos = end;
    let u16v = |b: &[u8]| {
        if little {
            u16::from_le_bytes(b.try_into().unwrap())
        } else {
            u16::from_be_bytes(b.try_into().unwrap())
        }
    };
    let u32v = |b: &[u8]| {
        if little {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        }
    };
    let u64v = |b: &[u8]| {
        if little {
            u64::from_le_bytes(b.try_into().unwrap())
        } else {
            u64::from_be_bytes(b.try_into().unwrap())
        }
    };
    Ok(match ty {
        PlyTy::I8 => raw[0] as i8 as f64,
        PlyTy::U8 => raw[0] as f64,
        PlyTy::I16 => u16v(raw) as i16 as f64,
        PlyTy::U16 => u16v(raw) as f64,
        PlyTy::I32 => u32v(raw) as i32 as f64,
        PlyTy::U32 => u32v(raw) as f64,
        PlyTy::F32 => {
            let bits = u32v(raw);
            f32::from_bits(bits) as f64
        }
        PlyTy::F64 => {
            let bits = u64v(raw);
            f64::from_bits(bits)
        }
    })
}

#[derive(Debug, Clone)]
struct PlyProp {
    name: String,
    /// Scalar type, or `list=(count_ty, item_ty)` for list properties.
    kind: PlyKind,
}

#[derive(Debug, Clone, Copy)]
enum PlyKind {
    Scalar(PlyTy),
    List(PlyTy, PlyTy),
}

#[derive(Debug, Clone)]
struct PlyElement {
    name: String,
    count: usize,
    props: Vec<PlyProp>,
}

/// Parse a PLY mesh: ASCII or binary (little/big endian) 1.0, with
/// per-vertex `x/y/z`, optional `nx/ny/nz` normals, optional `s/t`
/// (or `u/v`) texcoords, and `vertex_indices` faces fan-triangulated.
/// Other elements are consumed and ignored.
pub fn parse_ply(bytes: &[u8]) -> Result<MeshData, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());

    // Header: ASCII lines up to and including `end_header`.
    let mut elements: Vec<PlyElement> = Vec::new();
    let mut format: Option<String> = None;
    let mut body_start: Option<usize> = None;
    let mut pos = 0usize;
    let mut first_line = true;
    while pos < bytes.len() {
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| pos + i)
            .unwrap_or(bytes.len());
        let line = String::from_utf8_lossy(&bytes[pos..line_end]);
        let line = line.trim_end_matches('\r');
        pos = line_end + 1;
        if first_line {
            first_line = false;
            if line.trim() != "ply" {
                return Err(err("PLY file must start with `ply`"));
            }
            continue;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("format") => {
                let kind = parts.next().unwrap_or("");
                if !matches!(kind, "ascii" | "binary_little_endian" | "binary_big_endian") {
                    return Err(AssetError::UnsupportedFormat(format!(
                        "PLY format '{kind}' unsupported"
                    )));
                }
                format = Some(kind.to_string());
            }
            Some("element") => {
                let name = parts.next().unwrap_or("").to_string();
                let count: usize = parts
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| err("PLY element without count"))?;
                elements.push(PlyElement {
                    name,
                    count,
                    props: Vec::new(),
                });
            }
            Some("property") => {
                let element = elements
                    .last_mut()
                    .ok_or_else(|| err("PLY property before element"))?;
                let toks: Vec<&str> = parts.collect();
                let prop = match toks.first() {
                    Some(&"list") if toks.len() == 4 => {
                        let count_ty =
                            PlyTy::parse(toks[1]).ok_or_else(|| err("PLY bad list count type"))?;
                        let item_ty =
                            PlyTy::parse(toks[2]).ok_or_else(|| err("PLY bad list item type"))?;
                        PlyProp {
                            name: toks[3].to_string(),
                            kind: PlyKind::List(count_ty, item_ty),
                        }
                    }
                    Some(&ty) if toks.len() == 2 => PlyProp {
                        name: toks[1].to_string(),
                        kind: PlyKind::Scalar(
                            PlyTy::parse(ty).ok_or_else(|| err("PLY bad property type"))?,
                        ),
                    },
                    _ => return Err(err("PLY malformed property line")),
                };
                element.props.push(prop);
            }
            Some("end_header") => {
                body_start = Some(pos);
                break;
            }
            _ => {}
        }
    }
    let format = format.ok_or_else(|| err("PLY without format line"))?;
    let body_start = body_start.ok_or_else(|| err("PLY without end_header"))?;
    let little = format != "binary_big_endian";
    let ascii = format == "ascii";

    let vertex_el = elements
        .iter()
        .find(|e| e.name == "vertex")
        .ok_or_else(|| err("PLY without vertex element"))?;
    let scalar_index = |el: &PlyElement, name: &str| -> Option<usize> {
        let mut idx = 0usize;
        for p in &el.props {
            if let PlyKind::Scalar(_) = p.kind {
                if p.name == name {
                    return Some(idx);
                }
                idx += 1;
            }
        }
        None
    };
    let (ix, iy, iz) = (
        scalar_index(vertex_el, "x").ok_or_else(|| err("PLY vertex without x"))?,
        scalar_index(vertex_el, "y").ok_or_else(|| err("PLY vertex without y"))?,
        scalar_index(vertex_el, "z").ok_or_else(|| err("PLY vertex without z"))?,
    );
    let inormal = (
        scalar_index(vertex_el, "nx"),
        scalar_index(vertex_el, "ny"),
        scalar_index(vertex_el, "nz"),
    );
    let has_normals = inormal.0.is_some() && inormal.1.is_some() && inormal.2.is_some();
    let iuv = (
        scalar_index(vertex_el, "s").or_else(|| scalar_index(vertex_el, "u")),
        scalar_index(vertex_el, "t").or_else(|| scalar_index(vertex_el, "v")),
    );
    let has_uv = iuv.0.is_some() && iuv.1.is_some();

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut corners: Vec<[u32; 3]> = Vec::new();
    let vertex_count = vertex_el.count;

    let mut push_vertex = |row: &[f64]| {
        positions.push([row[ix] as f32, row[iy] as f32, row[iz] as f32]);
        if has_normals {
            normals.push([
                row[inormal.0.unwrap()] as f32,
                row[inormal.1.unwrap()] as f32,
                row[inormal.2.unwrap()] as f32,
            ]);
        }
        if has_uv {
            uvs.push([row[iuv.0.unwrap()] as f32, row[iuv.1.unwrap()] as f32]);
        }
    };
    let mut push_face = |indices: &[i64]| -> Result<(), AssetError> {
        if indices.len() < 3 {
            return Ok(());
        }
        let corner = |i: i64| -> Result<[u32; 3], AssetError> {
            if i < 0 || i as usize >= vertex_count {
                return Err(err("PLY face index out of range"));
            }
            let v = i as u32;
            Ok([
                v,
                if has_uv { v } else { u32::MAX },
                if has_normals { v } else { u32::MAX },
            ])
        };
        for k in 1..indices.len() - 1 {
            corners.push(corner(indices[0])?);
            corners.push(corner(indices[k])?);
            corners.push(corner(indices[k + 1])?);
        }
        Ok(())
    };

    if ascii {
        let text = String::from_utf8_lossy(&bytes[body_start..]).into_owned();
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        for element in &elements {
            let is_vertex = element.name == "vertex";
            let face_prop = element.props.iter().position(|p| {
                matches!(p.kind, PlyKind::List(_, _))
                    && (p.name == "vertex_indices" || p.name == "vertex_index")
            });
            for _ in 0..element.count {
                let line = lines
                    .next()
                    .ok_or_else(|| err("PLY ascii body truncated"))?;
                let mut toks = line.split_whitespace();
                let mut row: Vec<f64> = Vec::new();
                let mut face_indices: Vec<i64> = Vec::new();
                for (pi, prop) in element.props.iter().enumerate() {
                    match prop.kind {
                        PlyKind::Scalar(_) => {
                            let tok = toks.next().ok_or_else(|| err("PLY ascii row too short"))?;
                            row.push(
                                tok.parse::<f64>()
                                    .map_err(|_| err("PLY ascii bad number"))?,
                            );
                        }
                        PlyKind::List(_, _) => {
                            let count_tok =
                                toks.next().ok_or_else(|| err("PLY ascii row too short"))?;
                            let count: usize = count_tok
                                .parse()
                                .map_err(|_| err("PLY ascii bad list count"))?;
                            let items: Vec<i64> = (0..count)
                                .map(|_| {
                                    toks.next()
                                        .and_then(|t| t.parse::<i64>().ok())
                                        .ok_or_else(|| err("PLY ascii bad list item"))
                                })
                                .collect::<Result<_, _>>()?;
                            // List properties on vertices are consumed, not stored.
                            if !is_vertex && Some(pi) == face_prop {
                                face_indices = items;
                            }
                        }
                    }
                }
                if is_vertex {
                    push_vertex(&row);
                } else if face_prop.is_some() {
                    push_face(&face_indices)?;
                }
            }
        }
    } else {
        let mut cur = body_start;
        for element in &elements {
            let is_vertex = element.name == "vertex";
            let face_prop = element.props.iter().position(|p| {
                matches!(p.kind, PlyKind::List(_, _))
                    && (p.name == "vertex_indices" || p.name == "vertex_index")
            });
            for _ in 0..element.count {
                let mut row: Vec<f64> = Vec::new();
                let mut face_indices: Vec<i64> = Vec::new();
                for (pi, prop) in element.props.iter().enumerate() {
                    match prop.kind {
                        PlyKind::Scalar(ty) => {
                            row.push(ply_read_scalar(ty, bytes, &mut cur, little)?);
                        }
                        PlyKind::List(count_ty, item_ty) => {
                            let count_f = ply_read_scalar(count_ty, bytes, &mut cur, little)?;
                            let count = count_f as usize;
                            let need = count
                                .checked_mul(item_ty.size())
                                .ok_or_else(|| err("PLY list size overflow"))?;
                            if cur.checked_add(need).is_none_or(|e| e > bytes.len()) {
                                return Err(err("PLY list extends past file"));
                            }
                            let mut items = Vec::with_capacity(count);
                            for _ in 0..count {
                                items.push(
                                    ply_read_scalar(item_ty, bytes, &mut cur, little)? as i64,
                                );
                            }
                            if !is_vertex && Some(pi) == face_prop {
                                face_indices = items;
                            }
                        }
                    }
                }
                if is_vertex {
                    push_vertex(&row);
                } else if face_prop.is_some() {
                    push_face(&face_indices)?;
                }
            }
        }
    }

    if positions.is_empty() {
        return Err(err("PLY has no vertices"));
    }
    let (bounds_min, bounds_max) = fbx_bounds(&positions);
    Ok(MeshData {
        positions,
        uvs,
        normals,
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min,
        bounds_max,
    })
}

pub fn import_ply(path: &Path) -> Result<MeshData, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_ply(&bytes)
}

/// Parse an STL mesh: binary (80-byte header + triangle count +
/// 50-byte triangles) or ASCII (`solid`/`facet`/`vertex` lines).
/// Facet normals are ignored; positions are kept per-corner and
/// normals/uvs are absent (`u32::MAX` in corners).
pub fn parse_stl(bytes: &[u8]) -> Result<MeshData, AssetError> {
    let err = |m: &str| AssetError::Decode(m.to_string());
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let binary_count = if bytes.len() >= 84 {
        u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize
    } else {
        0
    };
    let binary_size_ok = bytes.len() >= 84
        && binary_count
            .checked_mul(50)
            .and_then(|n| n.checked_add(84))
            .is_some_and(|expected| expected == bytes.len());
    if binary_size_ok {
        let mut cur = 84usize;
        for _ in 0..binary_count {
            cur += 12; // facet normal, recomputed on use
            for _ in 0..3 {
                let mut v = [0f32; 3];
                for c in &mut v {
                    let raw = bytes
                        .get(cur..cur + 4)
                        .ok_or_else(|| err("STL binary body truncated"))?;
                    *c = f32::from_le_bytes(raw.try_into().unwrap());
                    cur += 4;
                }
                positions.push(v);
            }
            cur += 2; // attribute byte count
        }
    } else {
        let mut start = 0usize;
        while start < bytes.len() && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        if !bytes[start..].starts_with(b"solid") {
            if bytes.len() >= 84 {
                return Err(err("STL binary size does not match triangle count"));
            }
            return Err(err("STL too small / unrecognized"));
        }
        let text = String::from_utf8_lossy(bytes);
        for line in text.lines() {
            let mut toks = line.split_whitespace();
            if toks.next() == Some("vertex") {
                let mut v = [0f32; 3];
                for c in &mut v {
                    let tok = toks
                        .next()
                        .ok_or_else(|| err("STL ascii vertex too short"))?;
                    *c = tok
                        .parse::<f32>()
                        .map_err(|_| err("STL ascii bad number"))?;
                }
                positions.push(v);
            }
        }
    }
    if positions.is_empty() {
        return Err(err("STL has no vertices"));
    }
    if positions.len() % 3 != 0 {
        return Err(err("STL vertex count is not a multiple of 3"));
    }
    let corners: Vec<[u32; 3]> = (0..positions.len() as u32)
        .map(|i| [i, u32::MAX, u32::MAX])
        .collect();
    let (bounds_min, bounds_max) = fbx_bounds(&positions);
    Ok(MeshData {
        positions,
        uvs: Vec::new(),
        normals: Vec::new(),
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        bounds_min,
        bounds_max,
    })
}

pub fn import_stl(path: &Path) -> Result<MeshData, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_stl(&bytes)
}

// ---------------------------------------------------------------------------
// JPEG/WebP (image crate) and FLAC/OGG-Vorbis (symphonia) codec importers
// ---------------------------------------------------------------------------

fn decode_image_bytes(bytes: &[u8], what: &str) -> Result<RawImage, AssetError> {
    let img = image::load_from_memory(bytes)
        .map_err(|e| AssetError::Decode(format!("{what} decode: {e}")))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(RawImage {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Decode a JPEG byte stream to RGBA8 (via the `image` crate's
/// pure-Rust JPEG decoder).
pub fn parse_jpeg(bytes: &[u8]) -> Result<RawImage, AssetError> {
    decode_image_bytes(bytes, "jpeg")
}

pub fn import_jpeg(path: &Path) -> Result<RawImage, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_jpeg(&bytes)
}

/// Decode a WebP byte stream to RGBA8 (via the `image` crate).
pub fn parse_webp(bytes: &[u8]) -> Result<RawImage, AssetError> {
    decode_image_bytes(bytes, "webp")
}

pub fn import_webp(path: &Path) -> Result<RawImage, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_webp(&bytes)
}

/// Decode a FLAC or OGG-Vorbis byte stream to PCM16 interleaved samples
/// (via symphonia). `ext` is "flac" or "ogg" and steers format probing.
pub fn parse_audio_codec(bytes: &[u8], ext: &str) -> Result<AudioClipData, AssetError> {
    use std::io;

    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let err = |m: String| AssetError::Decode(format!("{ext} decode: {m}"));
    let source = MediaSourceStream::new(
        Box::new(io::Cursor::new(bytes.to_vec())),
        Default::default(),
    );
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| err(e.to_string()))?;
    let track_id;
    let sample_rate;
    let channels;
    let mut decoder = {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| err("no audio track".into()))?;
        track_id = track.id;
        let audio_params = track
            .codec_params
            .as_ref()
            .and_then(|c| c.audio())
            .ok_or_else(|| err("track has no audio codec params".into()))?
            .clone();
        sample_rate = audio_params
            .sample_rate
            .ok_or_else(|| err("missing sample rate".into()))?;
        channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .filter(|&c| c > 0)
            .ok_or_else(|| err("missing channel count".into()))? as u16;
        symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| err(e.to_string()))?
    };

    let mut samples: Vec<i16> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => return Err(err(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                // Generic interleaved copy converts any source sample
                // format straight to PCM16 (symphonia 0.6 API).
                let mut chunk = vec![0i16; audio_buf.samples_interleaved()];
                audio_buf.copy_to_slice_interleaved(&mut chunk);
                samples.extend_from_slice(&chunk);
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(err(e.to_string())),
        }
    }
    if samples.is_empty() {
        return Err(err("decoded no audio samples".into()));
    }
    Ok(AudioClipData {
        sample_rate,
        channels,
        samples,
    })
}

pub fn import_audio_codec(path: &Path) -> Result<AudioClipData, AssetError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = std::fs::read(path).map_err(io_err)?;
    parse_audio_codec(&bytes, &ext)
}

/// Import by file extension.
///
/// `.glb` goes through the lightweight mesh path ([`import_glb_mesh`]):
/// every primitive's geometry merged into one [`MeshData`]. For the full
/// scene (node graph, PBR materials, textures, skins, morphs, animations)
/// call [`gltf::import_glb_scene`] directly — it returns a
/// [`gltf::GlbModel`] and is intentionally not part of the registry path,
/// which stores a single [`LoadedAsset`].
///
/// Text `.gltf` manifests are imported through the scene importer
/// (external `.bin` buffers resolved relative to the file); `.ply`
/// and `.stl` meshes are imported by their dedicated parsers.
pub fn import_asset(path: &Path) -> Result<LoadedAsset, AssetError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Ok(LoadedAsset::Texture(import_png(path)?)),
        "tga" => Ok(LoadedAsset::Texture(import_tga(path)?)),
        "bmp" => Ok(LoadedAsset::Texture(import_bmp(path)?)),
        "ppm" | "pgm" => Ok(LoadedAsset::Texture(import_ppm(path)?)),
        "svg" => Ok(LoadedAsset::Texture(import_svg(path)?)),
        "jpg" | "jpeg" => Ok(LoadedAsset::Texture(import_jpeg(path)?)),
        "webp" => Ok(LoadedAsset::Texture(import_webp(path)?)),
        "wav" => Ok(LoadedAsset::Audio(import_wav(path)?)),
        "ogg" | "flac" => Ok(LoadedAsset::Audio(import_audio_codec(path)?)),
        "obj" => Ok(LoadedAsset::Mesh(import_obj(path)?)),
        "fbx" => Ok(LoadedAsset::Mesh(import_fbx(path)?)),
        "glb" => Ok(LoadedAsset::Mesh(import_glb_mesh(path)?)),
        "gltf" => Ok(LoadedAsset::Mesh(import_gltf_mesh(path)?)),
        "ply" => Ok(LoadedAsset::Mesh(import_ply(path)?)),
        "stl" => Ok(LoadedAsset::Mesh(import_stl(path)?)),
        _ => Ok(LoadedAsset::Data(std::fs::read(path).map_err(io_err)?)),
    }
}

// ---------------------------------------------------------------------------
// Cooked format (FER1)
// ---------------------------------------------------------------------------

const COOKED_MAGIC: &[u8; 4] = b"FER1";
const COOKED_VERSION: u32 = 2; // v2: mesh payload appends diffuse RGBA (v1 decodes as opaque white)

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AssetError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| AssetError::Cooked("overflow".into()))?;
        if end > self.buf.len() {
            return Err(AssetError::Cooked("truncated cooked payload".into()));
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u32(&mut self) -> Result<u32, AssetError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u16(&mut self) -> Result<u16, AssetError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, AssetError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

fn kind_of_asset(asset: &LoadedAsset) -> AssetKind {
    match asset {
        LoadedAsset::Texture(_) => AssetKind::Texture2d,
        LoadedAsset::Mesh(_) | LoadedAsset::Glb(_) => AssetKind::Mesh,
        LoadedAsset::Audio(_) => AssetKind::Audio,
        LoadedAsset::Data(_) => AssetKind::Data,
    }
}

fn encode_payload(asset: &LoadedAsset) -> Vec<u8> {
    let mut out = Vec::new();
    match asset {
        LoadedAsset::Texture(img) => {
            out.extend_from_slice(&img.width.to_le_bytes());
            out.extend_from_slice(&img.height.to_le_bytes());
            out.extend_from_slice(&img.rgba);
        }
        LoadedAsset::Mesh(mesh) => {
            // Каждый массив: счётчик ЭЛЕМЕНТОВ (не плоских float), затем сами float.
            let mut w = |items: &[&[f32]]| {
                out.extend_from_slice(&(items.len() as u32).to_le_bytes());
                for item in items {
                    for f in *item {
                        out.extend_from_slice(&f.to_le_bytes());
                    }
                }
            };
            w(&mesh.positions.iter().map(|p| &p[..]).collect::<Vec<_>>());
            w(&mesh.uvs.iter().map(|p| &p[..]).collect::<Vec<_>>());
            w(&mesh.normals.iter().map(|p| &p[..]).collect::<Vec<_>>());
            out.extend_from_slice(&(mesh.corners.len() as u32).to_le_bytes());
            for c in &mesh.corners {
                for v in c {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            for f in &mesh.diffuse {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        LoadedAsset::Audio(clip) => {
            out.extend_from_slice(&clip.sample_rate.to_le_bytes());
            out.extend_from_slice(&clip.channels.to_le_bytes());
            out.extend_from_slice(&(clip.samples.len() as u32).to_le_bytes());
            for s in &clip.samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
        LoadedAsset::Glb(info) => {
            let text = serde_json::json!({
                "version": info.version,
                "meshes": info.meshes,
                "nodes": info.nodes,
                "images": info.images,
                "accessors": info.accessors,
            })
            .to_string();
            out.extend_from_slice(text.as_bytes());
        }
        LoadedAsset::Data(bytes) => out.extend_from_slice(bytes),
    }
    out
}

fn decode_payload(
    kind: AssetKind,
    payload: &[u8],
    version: u32,
) -> Result<LoadedAsset, AssetError> {
    let mut cur = Cursor {
        buf: payload,
        pos: 0,
    };
    match kind {
        AssetKind::Texture2d => {
            let width = cur.u32()?;
            let height = cur.u32()?;
            let rgba = cur.take(width as usize * height as usize * 4)?.to_vec();
            Ok(LoadedAsset::Texture(RawImage {
                width,
                height,
                rgba,
            }))
        }
        AssetKind::Mesh => {
            // Mesh и Glb делят kind=Mesh: различаем по первому байту '{' JSON payload Glb.
            if payload.first() == Some(&b'{') {
                let value: serde_json::Value = serde_json::from_slice(payload)
                    .map_err(|e| AssetError::Cooked(format!("glb json in cooked: {e}")))?;
                let get = |k: &str| value.get(k).cloned().unwrap_or(serde_json::Value::Null);
                let meshes = get("meshes")
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m.as_str().map(|s| s.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                return Ok(LoadedAsset::Glb(GlbInfo {
                    version: get("version").as_u64().unwrap_or(2) as u32,
                    meshes,
                    nodes: get("nodes").as_u64().unwrap_or(0) as usize,
                    images: get("images").as_u64().unwrap_or(0) as usize,
                    accessors: get("accessors").as_u64().unwrap_or(0) as usize,
                }));
            }
            let read_f32s = |cur: &mut Cursor, groups_of: usize| -> Result<Vec<f32>, AssetError> {
                let count = cur.u32()? as usize;
                let mut v = Vec::with_capacity(count * groups_of);
                for _ in 0..count * groups_of {
                    v.push(cur.f32()?);
                }
                Ok(v)
            };
            let flat_pos = read_f32s(&mut cur, 3)?;
            let flat_uv = read_f32s(&mut cur, 2)?;
            let flat_norm = read_f32s(&mut cur, 3)?;
            let corner_count = cur.u32()? as usize;
            let mut corners = Vec::with_capacity(corner_count);
            for _ in 0..corner_count {
                corners.push([cur.u32()?, cur.u32()?, cur.u32()?]);
            }
            let diffuse = if version >= 2 {
                [cur.f32()?, cur.f32()?, cur.f32()?, cur.f32()?]
            } else {
                [1.0, 1.0, 1.0, 1.0]
            };
            let positions: Vec<[f32; 3]> = flat_pos
                .chunks_exact(3)
                .map(|c| [c[0], c[1], c[2]])
                .collect();
            let mut bounds_min = [f32::INFINITY; 3];
            let mut bounds_max = [f32::NEG_INFINITY; 3];
            for p in &positions {
                for i in 0..3 {
                    bounds_min[i] = bounds_min[i].min(p[i]);
                    bounds_max[i] = bounds_max[i].max(p[i]);
                }
            }
            if positions.is_empty() {
                bounds_min = [0.0; 3];
                bounds_max = [0.0; 3];
            }
            Ok(LoadedAsset::Mesh(MeshData {
                positions,
                uvs: flat_uv.chunks_exact(2).map(|c| [c[0], c[1]]).collect(),
                normals: flat_norm
                    .chunks_exact(3)
                    .map(|c| [c[0], c[1], c[2]])
                    .collect(),
                corners,
                diffuse,
                bounds_min,
                bounds_max,
            }))
        }
        AssetKind::Audio => {
            let sample_rate = cur.u32()?;
            let channels = cur.u16()?;
            let count = cur.u32()? as usize;
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                samples.push(i16::from_le_bytes(cur.take(2)?.try_into().unwrap()));
            }
            Ok(LoadedAsset::Audio(AudioClipData {
                sample_rate,
                channels,
                samples,
            }))
        }
        _ => Ok(LoadedAsset::Data(payload.to_vec())),
    }
}

/// Serialize an asset into the cooked FER1 container.
pub fn cook(asset: &LoadedAsset, compress: bool) -> Vec<u8> {
    let kind = kind_of_asset(asset);
    let payload = encode_payload(asset);
    let stored: Vec<u8> = if compress {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        let _ = encoder.write_all(&payload);
        encoder.finish().unwrap_or_default()
    } else {
        payload
    };
    let mut out = Vec::new();
    out.extend_from_slice(COOKED_MAGIC);
    out.extend_from_slice(&COOKED_VERSION.to_le_bytes());
    out.push(kind as u8);
    out.push(if compress { 1 } else { 0 });
    out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
    out.extend_from_slice(&stored);
    out
}

/// Parse a cooked FER1 container back into (kind, asset).
pub fn decode_cooked(bytes: &[u8]) -> Result<(AssetKind, LoadedAsset), AssetError> {
    let err = |m: &str| AssetError::Cooked(m.to_string());
    if bytes.len() < 14 || &bytes[0..4] != COOKED_MAGIC {
        return Err(err("bad cooked magic"));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version != 1 && version != COOKED_VERSION {
        return Err(AssetError::Cooked(format!(
            "unsupported cooked version {version}"
        )));
    }
    let kind = AssetKind::from_u8(bytes[8]).ok_or_else(|| err("unknown cooked kind"))?;
    let compressed = bytes[9] & 1 != 0;
    let payload_len = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let end = 14usize
        .checked_add(payload_len)
        .ok_or_else(|| err("cooked payload size overflow"))?;
    if bytes.len() < end {
        return Err(err("cooked payload truncated"));
    }
    let stored = &bytes[14..end];
    let payload: Vec<u8> = if compressed {
        // Zip-bomb guard: decompressed payload is capped (512 MiB);
        // read one byte past the cap to detect overflow definitively.
        const MAX_COOKED_DECOMPRESSED: usize = 512 * 1024 * 1024;
        let decoder = flate2::read::ZlibDecoder::new(stored);
        let mut out = Vec::new();
        decoder
            .take((MAX_COOKED_DECOMPRESSED + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|e| AssetError::Cooked(format!("zlib decode: {e}")))?;
        if out.len() > MAX_COOKED_DECOMPRESSED {
            return Err(err("cooked payload decompressed size exceeds limit"));
        }
        out
    } else {
        stored.to_vec()
    };
    Ok((kind, decode_payload(kind, &payload, version)?))
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

struct AssetEntry {
    path: String,
    kind: AssetKind,
    refcount: u32,
    loaded: Option<LoadedAsset>,
    stamp: Option<(u64, SystemTime)>,
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

#[derive(Default)]
pub struct AssetRegistry {
    entries: HashMap<AssetId, AssetEntry>,
    by_path: HashMap<String, AssetId>,
    dependencies: HashMap<AssetId, HashSet<AssetId>>,
}

impl AssetRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register (or look up) the GUID for a path string.
    pub fn register_path(&mut self, path: &str) -> AssetId {
        if let Some(id) = self.by_path.get(path) {
            return *id;
        }
        let kind = kind_of_path(path);
        let id = AssetId::for_path(path, kind);
        self.by_path.insert(path.to_string(), id);
        self.entries.insert(
            id,
            AssetEntry {
                path: path.to_string(),
                kind,
                refcount: 0,
                loaded: None,
                stamp: None,
            },
        );
        id
    }

    pub fn id_for_path(&self, path: &str) -> Option<AssetId> {
        self.by_path.get(path).copied()
    }

    pub fn path_of(&self, id: AssetId) -> Option<&str> {
        self.entries.get(&id).map(|e| e.path.as_str())
    }

    pub fn kind_of(&self, id: AssetId) -> Option<AssetKind> {
        self.entries.get(&id).map(|e| e.kind)
    }

    pub fn is_loaded(&self, id: AssetId) -> bool {
        self.entries
            .get(&id)
            .map(|e| e.loaded.is_some())
            .unwrap_or(false)
    }

    pub fn loaded(&self, id: AssetId) -> Option<&LoadedAsset> {
        self.entries.get(&id).and_then(|e| e.loaded.as_ref())
    }

    pub fn ref_count(&self, id: AssetId) -> Option<u32> {
        self.entries.get(&id).map(|e| e.refcount)
    }

    /// Increment refcount; returns the new count (None for unknown id).
    pub fn acquire(&mut self, id: AssetId) -> Option<u32> {
        self.entries.get_mut(&id).map(|e| {
            e.refcount += 1;
            e.refcount
        })
    }

    /// Decrement refcount (saturating); returns the new count.
    pub fn release(&mut self, id: AssetId) -> Option<u32> {
        self.entries.get_mut(&id).map(|e| {
            e.refcount = e.refcount.saturating_sub(1);
            e.refcount
        })
    }

    /// Add a dependency edge asset → depends_on. Both must be registered.
    pub fn add_dependency(&mut self, asset: AssetId, depends_on: AssetId) -> bool {
        if !self.entries.contains_key(&asset) || !self.entries.contains_key(&depends_on) {
            return false;
        }
        self.dependencies
            .entry(asset)
            .or_default()
            .insert(depends_on);
        true
    }

    pub fn dependencies_of(&self, id: AssetId) -> Vec<AssetId> {
        let mut deps: Vec<AssetId> = self
            .dependencies
            .get(&id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        deps.sort_by_key(|a| a.0);
        deps
    }

    pub fn dependents_of(&self, id: AssetId) -> Vec<AssetId> {
        let mut out: Vec<AssetId> = self
            .dependencies
            .iter()
            .filter(|(_, deps)| deps.contains(&id))
            .map(|(a, _)| *a)
            .collect();
        out.sort_by_key(|a| a.0);
        out
    }

    /// Synchronous import from disk; stores the loaded asset.
    pub fn load_sync(&mut self, path: &str) -> Result<AssetId, AssetError> {
        let id = self.register_path(path);
        let asset = import_asset(Path::new(path))?;
        let stamp = file_stamp(Path::new(path));
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.loaded = Some(asset);
            entry.stamp = stamp;
        }
        Ok(id)
    }

    /// Import on the job system. Ferrum jobs are scoped: the import runs
    /// before this call returns (possibly on a worker), after which the
    /// asset is immediately pollable via [`AssetRegistry::loaded`].
    pub fn request_load(
        &mut self,
        path: &str,
        jobs: &ferrum_jobs::JobSystem,
    ) -> Result<AssetId, AssetError> {
        self.request_load_inner(path, jobs, ferrum_jobs::JobPriority::Normal, None)
    }

    /// Like [`AssetRegistry::request_load`] but submitted at the given job
    /// priority (High drains before Normal/Low on worker threads).
    pub fn request_load_priority(
        &mut self,
        path: &str,
        jobs: &ferrum_jobs::JobSystem,
        priority: ferrum_jobs::JobPriority,
    ) -> Result<AssetId, AssetError> {
        self.request_load_inner(path, jobs, priority, None)
    }

    /// Like [`AssetRegistry::request_load`], cooperatively cancelled via
    /// `token`: if the token is cancelled before the import starts, the
    /// load fails with [`AssetError::Cancelled`] instead of importing.
    pub fn request_load_cancellable(
        &mut self,
        path: &str,
        jobs: &ferrum_jobs::JobSystem,
        token: ferrum_jobs::CancellationToken,
    ) -> Result<AssetId, AssetError> {
        self.request_load_inner(path, jobs, ferrum_jobs::JobPriority::Normal, Some(token))
    }

    fn request_load_inner(
        &mut self,
        path: &str,
        jobs: &ferrum_jobs::JobSystem,
        priority: ferrum_jobs::JobPriority,
        token: Option<ferrum_jobs::CancellationToken>,
    ) -> Result<AssetId, AssetError> {
        let id = self.register_path(path);
        let path_buf = Path::new(path).to_path_buf();
        let slot: std::sync::Arc<std::sync::Mutex<Option<Result<LoadedAsset, AssetError>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        {
            let slot = std::sync::Arc::clone(&slot);
            jobs.scope(|s| {
                s.spawn_priority(priority, move || {
                    let result = match &token {
                        Some(t) if t.is_cancelled() => Err(AssetError::Cancelled),
                        _ => import_asset(&path_buf),
                    };
                    *slot.lock().unwrap() = Some(result);
                });
            });
        }
        // Задача гарантированно завершилась до выхода из scope, но паника
        // внутри импорта не должна ронять вызывающего: это данные с диска,
        // а не инвариант движка.
        let result = slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .unwrap_or_else(|| Err(AssetError::Decode("asset import job panicked".into())));
        let asset = result?;
        let stamp = file_stamp(Path::new(path));
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.loaded = Some(asset);
            entry.stamp = stamp;
        }
        Ok(id)
    }

    /// Re-import if the file changed since load (len+mtime stamp).
    /// Returns Ok(true) when reloaded, Ok(false) when unchanged.
    pub fn reload_if_changed(&mut self, id: AssetId) -> Result<bool, AssetError> {
        let (path, old_stamp) = {
            let entry = self.entries.get(&id).ok_or(AssetError::UnknownAsset(id))?;
            (entry.path.clone(), entry.stamp)
        };
        let now = file_stamp(Path::new(&path));
        if now == old_stamp && old_stamp.is_some() {
            return Ok(false);
        }
        let asset = import_asset(Path::new(&path))?;
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.loaded = Some(asset);
            entry.stamp = now;
        }
        Ok(true)
    }

    /// Drop loaded payloads with refcount 0 (registry entries stay).
    pub fn evict_unreferenced(&mut self) -> usize {
        let mut evicted = 0;
        for entry in self.entries.values_mut() {
            if entry.refcount == 0 && entry.loaded.take().is_some() {
                evicted += 1;
            }
        }
        evicted
    }
}

// ---------------------------------------------------------------------------
// Streaming (true background) loader
// ---------------------------------------------------------------------------

/// Ticket identifying one submitted streaming load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LoadTicket(pub u64);

/// Lifecycle state of one streaming load.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadState {
    /// Submitted, waiting in the loader queue.
    Queued,
    /// Worker picked it up; import in progress.
    Loading,
    /// Import finished and payload stored in the registry.
    Ready(AssetId),
    /// Import failed (message is the importer's error display).
    Failed(String),
    /// Cancelled via [`StreamingAssetLoader::cancel`] before completion.
    Cancelled,
}

impl LoadState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            LoadState::Ready(_) | LoadState::Failed(_) | LoadState::Cancelled
        )
    }
}

enum WorkMsg {
    Load {
        ticket: LoadTicket,
        path: String,
        priority: ferrum_jobs::JobPriority,
        token: ferrum_jobs::CancellationToken,
    },
}

enum DoneMsg {
    Started(LoadTicket),
    Finished(LoadTicket, Result<LoadedAsset, AssetError>),
    Cancelled(LoadTicket),
}

/// Background streaming loader: one worker thread imports assets off the
/// game thread while the game keeps running. The registry stays on the
/// calling thread — [`StreamingAssetLoader::poll`] applies finished imports
/// into it. Queued loads are picked by priority (High first) whenever the
/// worker becomes idle; individual loads can be cancelled cooperatively.
///
/// This is the streaming path to prefer for level/object streaming;
/// `request_load*` (scoped jobs) remains the deterministic/testing path.
pub struct StreamingAssetLoader {
    registry: AssetRegistry,
    work_tx: Option<std::sync::mpsc::Sender<WorkMsg>>,
    done_rx: std::sync::mpsc::Receiver<DoneMsg>,
    worker: Option<std::thread::JoinHandle<()>>,
    states: HashMap<LoadTicket, LoadState>,
    tokens: HashMap<LoadTicket, ferrum_jobs::CancellationToken>,
    ticket_asset: HashMap<LoadTicket, AssetId>,
    /// Terminal state of released tickets (bounded ring of the last few),
    /// so `state()` still answers right after a ticket is released.
    finished: HashMap<LoadTicket, LoadState>,
    finished_order: std::collections::VecDeque<LoadTicket>,
    next_ticket: u64,
}

impl StreamingAssetLoader {
    pub fn new() -> Self {
        let (work_tx, work_rx) = std::sync::mpsc::channel::<WorkMsg>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<DoneMsg>();
        let worker = std::thread::spawn(move || {
            while let Ok(first) = work_rx.recv() {
                let mut queue = vec![first];
                while let Ok(msg) = work_rx.try_recv() {
                    queue.push(msg);
                }
                // Highest priority first (High < Normal < Low by Ord).
                queue.sort_by_key(|m| match m {
                    WorkMsg::Load { priority, .. } => *priority,
                });
                for msg in queue {
                    let WorkMsg::Load {
                        ticket,
                        path,
                        token,
                        ..
                    } = msg;
                    if token.is_cancelled() {
                        let _ = done_tx.send(DoneMsg::Cancelled(ticket));
                        continue;
                    }
                    let _ = done_tx.send(DoneMsg::Started(ticket));
                    let result = import_asset(Path::new(&path));
                    let _ = done_tx.send(DoneMsg::Finished(ticket, result));
                }
            }
        });
        Self {
            registry: AssetRegistry::new(),
            work_tx: Some(work_tx),
            done_rx,
            worker: Some(worker),
            states: HashMap::new(),
            tokens: HashMap::new(),
            ticket_asset: HashMap::new(),
            finished: HashMap::new(),
            finished_order: std::collections::VecDeque::new(),
            next_ticket: 1,
        }
    }

    /// Record a terminal state and release the ticket's bookkeeping.
    /// The last [`FINISHED_MEMORY`] terminal states stay queryable.
    fn finish(&mut self, ticket: LoadTicket, state: LoadState) {
        const FINISHED_MEMORY: usize = 64;
        self.states.remove(&ticket);
        self.tokens.remove(&ticket);
        self.ticket_asset.remove(&ticket);
        self.finished.insert(ticket, state);
        self.finished_order.push_back(ticket);
        while self.finished_order.len() > FINISHED_MEMORY {
            if let Some(old) = self.finished_order.pop_front() {
                self.finished.remove(&old);
            }
        }
    }

    pub fn registry(&self) -> &AssetRegistry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut AssetRegistry {
        &mut self.registry
    }

    /// Queue a load at normal priority; call [`StreamingAssetLoader::submit_priority`] for High/Low.
    pub fn submit(&mut self, path: &str) -> (LoadTicket, AssetId) {
        self.submit_priority(path, ferrum_jobs::JobPriority::Normal)
    }

    /// Queue a background import. The path is registered immediately, so
    /// the returned [`AssetId`] is stable before the import finishes.
    pub fn submit_priority(
        &mut self,
        path: &str,
        priority: ferrum_jobs::JobPriority,
    ) -> (LoadTicket, AssetId) {
        let asset = self.registry.register_path(path);
        let ticket = LoadTicket(self.next_ticket);
        self.next_ticket += 1;
        let token = ferrum_jobs::CancellationToken::new();
        self.tokens.insert(ticket, token.clone());
        self.ticket_asset.insert(ticket, asset);
        self.states.insert(ticket, LoadState::Queued);
        if let Some(tx) = &self.work_tx {
            let _ = tx.send(WorkMsg::Load {
                ticket,
                path: path.to_string(),
                priority,
                token,
            });
        }
        (ticket, asset)
    }

    /// State of a ticket. Terminal tickets are released from the internal
    /// maps after `poll`; the returned terminal state is remembered here
    /// so it is still reported once after release.
    pub fn state(&self, ticket: LoadTicket) -> Option<LoadState> {
        if let Some(token) = self.tokens.get(&ticket) {
            if token.is_cancelled() {
                return Some(LoadState::Cancelled);
            }
        }
        if let Some(state) = self.states.get(&ticket) {
            return Some(state.clone());
        }
        self.finished.get(&ticket).cloned()
    }

    /// Request cancellation of a queued/loading ticket. Returns false for
    /// unknown or already-terminal tickets. The worker skips imports whose
    /// token is cancelled before it starts them; an import already running
    /// is reported as cancelled on completion instead of being stored if
    /// cancellation arrived first.
    pub fn cancel(&mut self, ticket: LoadTicket) -> bool {
        let Some(token) = self.tokens.get(&ticket) else {
            return false;
        };
        if self.states.get(&ticket).is_some_and(|s| s.is_terminal()) {
            return false;
        }
        token.cancel();
        true
    }

    /// Apply all completed imports to the registry. Returns how many loads
    /// reached a terminal state during this poll.
    pub fn poll(&mut self) -> usize {
        let mut completed = 0usize;
        while let Ok(msg) = self.done_rx.try_recv() {
            match msg {
                DoneMsg::Started(ticket) => {
                    if matches!(self.states.get(&ticket), Some(LoadState::Queued)) {
                        self.states.insert(ticket, LoadState::Loading);
                    }
                }
                DoneMsg::Cancelled(ticket) => {
                    self.finish(ticket, LoadState::Cancelled);
                    completed += 1;
                }
                DoneMsg::Finished(ticket, result) => {
                    let cancelled = self.tokens.get(&ticket).is_some_and(|t| t.is_cancelled());
                    if cancelled {
                        self.finish(ticket, LoadState::Cancelled);
                        completed += 1;
                        continue;
                    }
                    let state = match (result, self.ticket_asset.get(&ticket).copied()) {
                        (Ok(asset), Some(asset_id)) => {
                            if let Some(path) = self.registry.path_of(asset_id).map(str::to_string)
                            {
                                let stamp = file_stamp(Path::new(&path));
                                if let Some(entry) = self.registry.entries.get_mut(&asset_id) {
                                    entry.loaded = Some(asset);
                                    entry.stamp = stamp;
                                }
                            }
                            LoadState::Ready(asset_id)
                        }
                        (Ok(_), None) => LoadState::Failed("unknown ticket".into()),
                        (Err(e), _) => LoadState::Failed(e.to_string()),
                    };
                    self.finish(ticket, state);
                    completed += 1;
                }
            }
        }
        completed
    }

    /// Number of non-terminal tickets currently tracked.
    pub fn pending_count(&self) -> usize {
        self.states.values().filter(|s| !s.is_terminal()).count()
    }

    /// Stop the worker thread (queued unstarted loads are dropped; poll
    /// states for them stay Queued — call this only at shutdown).
    pub fn shutdown(mut self) {
        self.work_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Default for StreamingAssetLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for StreamingAssetLoader {
    fn drop(&mut self) {
        self.work_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        // pid — перед расширением, иначе Path::extension() не узнаёт формат.
        let file = match name.rsplit_once('.') {
            Some((stem, ext)) => format!("ferrum_assets_{stem}_{}.{}", std::process::id(), ext),
            None => format!("ferrum_assets_{name}_{}", std::process::id()),
        };
        std::env::temp_dir().join(file)
    }

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = temp_path(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn encode_png_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(pixels).unwrap();
        }
        out
    }

    fn encode_wav_synthetic() -> Vec<u8> {
        // PCM16 mono 8000 Hz, samples [0, 1000, -1000, 32767]
        let samples: [i16; 4] = [0, 1000, -1000, 32767];
        let mut data = Vec::new();
        for s in samples {
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // channels
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&16000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn guid_is_deterministic_and_kind_sensitive() {
        let a = AssetId::for_path("textures/hero.png", AssetKind::Texture2d);
        let b = AssetId::for_path("textures/hero.png", AssetKind::Texture2d);
        assert_eq!(a, b);
        assert_ne!(a, AssetId::for_path("textures/hero.png", AssetKind::Mesh));
        assert_ne!(
            a,
            AssetId::for_path("textures/villain.png", AssetKind::Texture2d)
        );
    }

    #[test]
    fn registry_refcount_dependencies_and_eviction() {
        let mut reg = AssetRegistry::new();
        let scene = reg.register_path("scenes/level1.ferscene");
        let tex = reg.register_path("textures/hero.png");
        assert_eq!(reg.register_path("textures/hero.png"), tex);
        assert_eq!(reg.kind_of(tex), Some(AssetKind::Texture2d));
        assert!(reg.add_dependency(scene, tex));
        assert!(!reg.add_dependency(scene, AssetId(42)));
        assert_eq!(reg.dependencies_of(scene), vec![tex]);
        assert_eq!(reg.dependents_of(tex), vec![scene]);

        let path = write_temp("refcount.png", &encode_png_rgba(1, 1, &[9, 8, 7, 255]));
        let id = reg.load_sync(path.to_str().unwrap()).unwrap();
        assert!(reg.is_loaded(id));
        assert_eq!(reg.evict_unreferenced(), 1);
        assert!(!reg.is_loaded(id));
        assert_eq!(reg.acquire(id), Some(1));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn png_import_roundtrip() {
        let pixels: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ];
        let path = write_temp("roundtrip.png", &encode_png_rgba(2, 2, &pixels));
        let img = import_png(&path).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.rgba, pixels.to_vec());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wav_import_parses_pcm16() {
        let path = write_temp("tone.wav", &encode_wav_synthetic());
        let clip = import_wav(&path).unwrap();
        assert_eq!(clip.sample_rate, 8000);
        assert_eq!(clip.channels, 1);
        assert_eq!(clip.samples, vec![0, 1000, -1000, 32767]);
        assert!((clip.duration_secs() - 0.0005).abs() < 1e-9);
        let _ = std::fs::remove_file(&path);
        assert!(matches!(
            import_wav(Path::new("/nonexistent/nope.wav")),
            Err(AssetError::Io(_))
        ));
    }

    #[test]
    fn obj_parser_handles_faces_and_relative_indices() {
        let text = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n\
                    vt 0 0\nvt 1 0\nvt 1 1\nvt 0 1\n\
                    vn 0 0 1\n\
                    f 1/1/1 2/2/1 3/3/1 4/4/1\n\
                    f -4/-4/-1 -3/-3/-1 -2/-2/-1\n";
        let mesh = parse_obj_text(text).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.corners.len(), 6 + 3);
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);
        assert_eq!(mesh.corners[0], [0, 0, 0]);
        assert_eq!(mesh.corners[5], [3, 3, 0]);
        // Относительные индексы второй грани: -4 -> 0, -3 -> 1, -2 -> 2
        assert_eq!(mesh.corners[6], [0, 0, 0]);
        assert_eq!(mesh.corners[7], [1, 1, 0]);
        assert!(parse_obj_text("v 0 0\n").is_err());
        assert!(parse_obj_text("f 1 2 3\n").is_err());
    }

    #[test]
    fn obj_parser_enforces_element_limit() {
        // Small caps: the limit logic is identical, the test stays fast
        // (the parser runs unoptimized in the test profile).
        let err = parse_obj_text_limited("v 0 0 0\nv 1 0 0\nv 1 1 0\n", 2).unwrap_err();
        assert!(format!("{err}").contains("limit"), "{err}");
        // A quad expands to 2 triangles = 6 corners; cap 5 trips it.
        let err = parse_obj_text_limited("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n", 5)
            .unwrap_err();
        assert!(format!("{err}").contains("limit"), "{err}");
        // Under the cap everything parses.
        let mesh =
            parse_obj_text_limited("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n", 6).unwrap();
        assert_eq!(mesh.corners.len(), 6);
    }

    #[test]
    fn parsers_never_panic_on_random_input() {
        // Deterministic fuzz-lite (xorshift): the real cargo-fuzz targets
        // need nightly, this keeps a regression net on stable CI.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for len in [0usize, 1, 4, 16, 64, 256, 1024] {
            for _ in 0..40 {
                let data: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
                let text = String::from_utf8_lossy(&data);
                let _ = parse_wav(&data);
                let _ = parse_obj_text(&text);
                let _ = parse_tga(&data);
                let _ = parse_svg_subset(&text);
                let _ = parse_glb_mesh(&data);
            }
        }
    }

    #[test]
    fn glb_header_parses_json_chunk() {
        let json = r#"{"asset":{"version":"2.0"},"meshes":[{"name":"Body"},{"name":"Wheel"}],"nodes":[{},{}],"images":[{}],"accessors":[{},{},{}]}"#;
        let mut bytes = Vec::new();
        let total_len = 12 + 8 + json.len();
        bytes.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total_len as u32).to_le_bytes());
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        bytes.extend_from_slice(json.as_bytes());
        let info = parse_glb(&bytes).unwrap();
        assert_eq!(info.version, 2);
        assert_eq!(info.meshes, vec!["Body", "Wheel"]);
        assert_eq!((info.nodes, info.images, info.accessors), (2, 1, 3));
        assert!(matches!(
            parse_glb(&bytes[..10]),
            Err(AssetError::Decode(_))
        ));
    }

    #[test]
    fn cooked_roundtrip_compressed_and_corrupt_rejected() {
        let asset = LoadedAsset::Texture(RawImage {
            width: 2,
            height: 1,
            rgba: vec![1, 2, 3, 4, 5, 6, 7, 8],
        });
        for compress in [false, true] {
            let cooked = cook(&asset, compress);
            let (kind, decoded) = decode_cooked(&cooked).unwrap();
            assert_eq!(kind, AssetKind::Texture2d);
            assert_eq!(decoded, asset);
        }
        // Mesh roundtrip (регрессия: счётчик элементов, не плоских float).
        let mesh = LoadedAsset::Mesh(MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            normals: vec![[0.0, 0.0, 1.0]],
            corners: vec![[0, 0, 0], [1, 1, 0], [2, 2, 0]],
            diffuse: [1.0, 1.0, 1.0, 1.0],
            bounds_min: [0.0, 0.0, 0.0],
            bounds_max: [1.0, 1.0, 0.0],
        });
        let (_, decoded_mesh) = decode_cooked(&cook(&mesh, true)).unwrap();
        assert_eq!(decoded_mesh, mesh);

        assert!(decode_cooked(b"NOPE..............").is_err());
        assert!(decode_cooked(&cook(&asset, true)[..10]).is_err());
    }

    #[test]
    fn request_load_and_hot_reload() {
        let obj_v1 = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
        let path = write_temp("hot.mesh.obj", obj_v1.as_bytes());
        // request_load через jobs (current-thread детерминированно).
        let jobs = ferrum_jobs::JobSystem::current_thread_only();
        let mut reg = AssetRegistry::new();
        let id = reg.request_load(path.to_str().unwrap(), &jobs).unwrap();
        match reg.loaded(id) {
            Some(LoadedAsset::Mesh(m)) => assert_eq!(m.positions.len(), 3),
            other => panic!("expected mesh, got {other:?}"),
        }
        assert!(!reg.reload_if_changed(id).unwrap());
        // Переписываем другим размером — штамп меняется.
        let obj_v2 = "v 0 0 0\nv 2 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 2 4\n";
        std::fs::write(&path, obj_v2.as_bytes()).unwrap();
        assert!(reg.reload_if_changed(id).unwrap());
        match reg.loaded(id) {
            Some(LoadedAsset::Mesh(m)) => {
                assert_eq!(m.positions.len(), 4);
                assert_eq!(m.bounds_max, [2.0, 1.0, 1.0]);
            }
            other => panic!("expected reloaded mesh, got {other:?}"),
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unsupported_formats_are_honest_errors() {
        // Text glTF manifests are imported now (see
        // `gltf_text_imports_external_bin`); missing files of every
        // supported format honestly report Io instead of
        // UnsupportedFormat.
        let match_err = import_asset(Path::new("does-not-exist.gltf"));
        assert!(matches!(match_err, Err(AssetError::Io(_))));
        assert!(matches!(
            import_asset(Path::new("does-not-exist.fbx")),
            Err(AssetError::Io(_))
        ));
        assert!(matches!(
            import_asset(Path::new("does-not-exist.ogg")),
            Err(AssetError::Io(_))
        ));
    }

    #[test]
    fn jpeg_and_webp_fixtures_decode() {
        let jpg = include_bytes!("../tests/fixtures/tiny.jpg");
        let img = parse_jpeg(jpg).unwrap();
        assert_eq!((img.width, img.height), (16, 16));
        assert_eq!(img.rgba.len(), 16 * 16 * 4);
        assert!(
            img.rgba[0] > 180 && img.rgba[1] < 100,
            "lossy red pixel: {:?}",
            &img.rgba[0..4]
        );

        let webp = include_bytes!("../tests/fixtures/tiny.webp");
        let img = parse_webp(webp).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(&img.rgba[0..4], &[255, 0, 0, 255], "lossless first pixel");

        assert!(parse_jpeg(b"not a jpeg").is_err());
        assert!(parse_webp(b"not webp").is_err());
    }

    #[test]
    fn flac_and_ogg_fixtures_decode() {
        let flac = include_bytes!("../tests/fixtures/tone.flac");
        let clip = parse_audio_codec(flac, "flac").unwrap();
        assert_eq!(clip.sample_rate, 8000);
        assert_eq!(clip.channels, 1);
        assert!(
            clip.samples.len() > 1500,
            "flac frames: {}",
            clip.samples.len()
        );
        assert!(clip.samples.iter().map(|s| s.abs()).max().unwrap_or(0) > 10000);
        assert!(clip.duration_secs() > 0.15);

        let ogg = include_bytes!("../tests/fixtures/tone.ogg");
        let clip = parse_audio_codec(ogg, "ogg").unwrap();
        assert_eq!(clip.sample_rate, 8000);
        assert_eq!(clip.channels, 1);
        assert!(
            clip.samples.len() > 1000,
            "ogg frames: {}",
            clip.samples.len()
        );
        assert!(clip.samples.iter().map(|s| s.abs()).max().unwrap_or(0) > 8000);

        assert!(parse_audio_codec(b"garbage", "flac").is_err());
    }

    #[test]
    fn fbx_ascii_mesh_parses() {
        let text = "; FBX 7.4.0 project file\n\
                    Objects: {\n\
                    \x20 Geometry: 1, \"Geometry::Mesh\", \"Mesh\" {\n\
                    \x20  Vertices: *12 { a: 0,0,0, 1,0,0, 1,1,0, 0,1,0 }\n\
                    \x20  PolygonVertexIndex: *6 { a: 0,1,-3,0,2,-4 }\n\
                    \x20 }\n}\n";
        let mesh = parse_fbx(text.as_bytes()).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.corners.len(), 6);
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);
        assert!(parse_fbx(b"garbage").is_err());
    }

    #[test]
    fn fbx_ascii_uv_and_normals_map_to_corners() {
        // Один квад: нормали ByVertex, UV ByPolygonVertex/Direct —
        // веерная триангуляция обязана пронести ordinal обоих слоёв.
        let text = "Geometry: 1, \"Geometry::Mesh\", \"Mesh\" {\n\
                    Vertices: *12 { a: 0,0,0, 1,0,0, 1,1,0, 0,1,0 }\n\
                    PolygonVertexIndex: *4 { a: 0,1,2,-4 }\n\
                    LayerElementNormal: 0 {\n\
                    Normals: *12 { a: 0,0,1, 0,0,1, 0,0,1, 0,0,1 }\n\
                    MappingInformationType: \"ByVertex\"\n\
                    ReferenceInformationType: \"Direct\"\n\
                    }\n\
                    LayerElementUV: 0 {\n\
                    UV: *8 { a: 0,0, 1,0, 1,1, 0,1 }\n\
                    MappingInformationType: \"ByPolygonVertex\"\n\
                    ReferenceInformationType: \"Direct\"\n\
                    }\n\
                    }\n";
        let mesh = parse_fbx(text.as_bytes()).unwrap();
        assert_eq!(mesh.uvs.len(), 4);
        assert_eq!(mesh.normals.len(), 4);
        assert_eq!(
            mesh.corners,
            vec![
                [0, 0, 0],
                [1, 1, 1],
                [2, 2, 2],
                [0, 0, 0],
                [2, 2, 2],
                [3, 3, 3]
            ]
        );
    }

    #[test]
    fn ply_ascii_quad_with_normals_and_uvs() {
        let text = "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nproperty float nx\nproperty float ny\nproperty float nz\nproperty float s\nproperty float t\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0 0 0 1 0 0\n1 0 0 0 0 1 1 0\n1 1 0 0 0 1 1 1\n0 1 0 0 0 1 0 1\n4 0 1 2 3\n";
        let mesh = parse_ply(text.as_bytes()).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.normals.len(), 4);
        assert_eq!(
            mesh.uvs,
            vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
        );
        assert_eq!(
            mesh.corners,
            vec![
                [0, 0, 0],
                [1, 1, 1],
                [2, 2, 2],
                [0, 0, 0],
                [2, 2, 2],
                [3, 3, 3]
            ]
        );
        assert!(parse_ply(b"not a ply").is_err());
    }

    #[test]
    fn ply_binary_triangle_parses() {
        let mut bytes: Vec<u8> = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.push(3u8);
        for i in [0i32, 1, 2] {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        let mesh = parse_ply(&bytes).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(
            mesh.corners,
            vec![
                [0, u32::MAX, u32::MAX],
                [1, u32::MAX, u32::MAX],
                [2, u32::MAX, u32::MAX]
            ]
        );
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn stl_ascii_and_binary_parse() {
        let ascii = "solid tri\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid tri\n";
        let mesh = parse_stl(ascii.as_bytes()).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.corners.len(), 3);
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);

        let mut bin = vec![0u8; 80];
        bin.extend_from_slice(&1u32.to_le_bytes());
        for v in [
            0.0f32, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&0u16.to_le_bytes());
        let mesh = parse_stl(&bin).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.positions[1], [1.0, 0.0, 0.0]);
        assert!(parse_stl(b"junk").is_err());
    }

    #[test]
    fn gltf_text_imports_external_bin() {
        let dir = std::env::temp_dir().join(format!("ferrum_gltf_mesh_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bin: Vec<u8> = Vec::new();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for _ in 0..3 {
            bin.extend_from_slice(&0.0f32.to_le_bytes());
            bin.extend_from_slice(&0.0f32.to_le_bytes());
            bin.extend_from_slice(&1.0f32.to_le_bytes());
        }
        for v in [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        std::fs::write(dir.join("tri.bin"), &bin).unwrap();
        let json = format!(
            "{{\"asset\":{{\"version\":\"2.0\"}},\"buffers\":[{{\"uri\":\"tri.bin\",\"byteLength\":{}}}],\"bufferViews\":[{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":36}},{{\"buffer\":0,\"byteOffset\":36,\"byteLength\":36}},{{\"buffer\":0,\"byteOffset\":72,\"byteLength\":24}},{{\"buffer\":0,\"byteOffset\":96,\"byteLength\":6}}],\"accessors\":[{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},{{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},{{\"bufferView\":2,\"componentType\":5126,\"count\":3,\"type\":\"VEC2\"}},{{\"bufferView\":3,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}],\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2}},\"indices\":3,\"mode\":4}}]}}]}}",
            bin.len()
        );
        let path = dir.join("tri.gltf");
        std::fs::write(&path, json).unwrap();
        let mesh = import_gltf_mesh(&path).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.corners, vec![[0, 0, 0], [1, 1, 1], [2, 2, 2]]);
        assert!(matches!(import_asset(&path).unwrap(), LoadedAsset::Mesh(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fbx_binary_mesh_parses() {
        // Minimal spec-tree builder emitting absolute end offsets.
        enum Spec {
            Node {
                name: &'static str,
                props: Vec<u8>,
                nprops: usize,
                children: Vec<Spec>,
            },
        }
        fn spec_size(spec: &Spec) -> usize {
            let Spec::Node {
                name,
                props,
                children,
                ..
            } = spec;
            13 + name.len() + props.len() + children.iter().map(spec_size).sum::<usize>() + 13
        }
        fn emit(spec: &Spec, out: &mut Vec<u8>) {
            let Spec::Node {
                name,
                props,
                nprops,
                children,
            } = spec;
            let abs_start = out.len();
            let end = (abs_start + spec_size(spec)) as u32;
            out.extend_from_slice(&end.to_le_bytes());
            out.extend_from_slice(&(*nprops as u32).to_le_bytes());
            out.extend_from_slice(&(props.len() as u32).to_le_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(props);
            for child in children {
                emit(child, out);
            }
            out.extend_from_slice(&[0u8; 13]); // null terminator
        }
        fn prop_f64_array(values: &[f64]) -> Vec<u8> {
            let mut v = vec![b'd'];
            v.extend_from_slice(&(values.len() as u32).to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes()); // encoding raw
            v.extend_from_slice(&((values.len() * 8) as u32).to_le_bytes());
            for x in values {
                v.extend_from_slice(&x.to_le_bytes());
            }
            v
        }
        fn prop_i32_array(values: &[i32]) -> Vec<u8> {
            let mut v = vec![b'i'];
            v.extend_from_slice(&(values.len() as u32).to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&((values.len() * 4) as u32).to_le_bytes());
            for x in values {
                v.extend_from_slice(&x.to_le_bytes());
            }
            v
        }
        let spec = Spec::Node {
            name: "Objects",
            props: vec![],
            nprops: 0,
            children: vec![Spec::Node {
                name: "Geometry",
                props: vec![],
                nprops: 0,
                children: vec![
                    Spec::Node {
                        name: "Vertices",
                        props: prop_f64_array(&[
                            0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0,
                        ]),
                        nprops: 1,
                        children: vec![],
                    },
                    Spec::Node {
                        name: "PolygonVertexIndex",
                        props: prop_i32_array(&[0, 1, -3, 0, 2, -4]),
                        nprops: 1,
                        children: vec![],
                    },
                ],
            }],
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
        bytes.extend_from_slice(&7400u32.to_le_bytes()); // 32-bit node headers (pre-7500)
        assert_eq!(bytes.len(), 27);
        emit(&spec, &mut bytes);
        let mesh = parse_fbx(&bytes).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.corners.len(), 6);
        assert_eq!(mesh.corners[0], [0, u32::MAX, u32::MAX]);
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);
        // Truncated binary is a Decode error, not a panic.
        assert!(parse_fbx(&bytes[..bytes.len() - 5]).is_err());
    }

    #[test]
    fn fbx_deeply_nested_nodes_are_rejected() {
        // Аудит-регрессия: рекурсия парсера обязана иметь кап глубины —
        // crafted-вложенность не должна давать stack overflow (abort).
        fn level_size(depth: u32) -> usize {
            // header(13) + name(1) + children + null terminator(13)
            if depth <= 1 {
                27
            } else {
                14 + level_size(depth - 1) + 13
            }
        }
        fn emit_level(out: &mut Vec<u8>, depth: u32) {
            let start = out.len();
            let end = (start + level_size(depth)) as u32;
            out.extend_from_slice(&end.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // num props
            out.extend_from_slice(&0u32.to_le_bytes()); // prop bytes
            out.push(1); // name len
            out.extend_from_slice(b"X");
            if depth > 1 {
                emit_level(out, depth - 1);
            }
            out.extend_from_slice(&[0u8; 13]);
        }
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
        bytes.extend_from_slice(&7400u32.to_le_bytes()); // 32-bit node headers (pre-7500)
        emit_level(&mut bytes, 100);
        match parse_fbx(&bytes) {
            Err(AssetError::Decode(msg)) => {
                assert!(msg.contains("too deep"), "expected depth error, got: {msg}");
            }
            other => panic!("expected depth Decode error, got {other:?}"),
        }
    }

    #[test]
    fn fbx_binary_wide_headers_transform_and_material() {
        // FBX >= 7500: 64-bit node headers. Model TRS (translation
        // + uniform scale) baked in via Connections; diffuse taken
        // from the Material connected to the geometry.
        #[derive(Clone)]
        struct Spec {
            name: &'static str,
            props: Vec<u8>,
            nprops: usize,
            children: Vec<Spec>,
        }
        fn spec_size(spec: &Spec) -> usize {
            25 + spec.name.len()
                + spec.props.len()
                + spec.children.iter().map(spec_size).sum::<usize>()
                + 25
        }
        fn emit(spec: &Spec, out: &mut Vec<u8>) {
            let start = out.len();
            out.extend_from_slice(&((start + spec_size(spec)) as u64).to_le_bytes());
            out.extend_from_slice(&(spec.nprops as u64).to_le_bytes());
            out.extend_from_slice(&(spec.props.len() as u64).to_le_bytes());
            out.push(spec.name.len() as u8);
            out.extend_from_slice(spec.name.as_bytes());
            out.extend_from_slice(&spec.props);
            for child in &spec.children {
                emit(child, out);
            }
            out.extend_from_slice(&[0u8; 25]);
        }
        fn p_i64(v: i64) -> Vec<u8> {
            let mut v8 = vec![b'L'];
            v8.extend_from_slice(&v.to_le_bytes());
            v8
        }
        fn p_text(s: &str) -> Vec<u8> {
            let mut v = vec![b'S'];
            v.extend_from_slice(&(s.len() as u32).to_le_bytes());
            v.extend_from_slice(s.as_bytes());
            v
        }
        fn p_f64(v: f64) -> Vec<u8> {
            let mut out = vec![b'D'];
            out.extend_from_slice(&v.to_le_bytes());
            out
        }
        fn p_f64_array(values: &[f64]) -> Vec<u8> {
            let mut raw = Vec::new();
            for x in values {
                raw.extend_from_slice(&x.to_le_bytes());
            }
            let mut out = vec![b'd'];
            out.extend_from_slice(&(values.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&raw);
            out
        }
        fn p_i32_array(values: &[i32]) -> Vec<u8> {
            let mut raw = Vec::new();
            for x in values {
                raw.extend_from_slice(&x.to_le_bytes());
            }
            let mut out = vec![b'i'];
            out.extend_from_slice(&(values.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&raw);
            out
        }
        fn join(parts: &[Vec<u8>]) -> Vec<u8> {
            parts.iter().flatten().copied().collect()
        }
        fn leaf(name: &'static str, props: Vec<u8>, nprops: usize) -> Spec {
            Spec {
                name,
                props,
                nprops,
                children: vec![],
            }
        }
        fn p_node(label: &str, values: &[f64]) -> Spec {
            let mut props = join(&[p_text(label), p_text(label), p_text(""), p_text("A")]);
            for v in values {
                props.extend_from_slice(&p_f64(*v));
            }
            leaf("P", props, 4 + values.len())
        }
        let model = Spec {
            name: "Model",
            props: join(&[p_i64(100), p_text("Model::Cube"), p_text("Mesh")]),
            nprops: 3,
            children: vec![Spec {
                name: "Properties70",
                props: vec![],
                nprops: 0,
                children: vec![
                    p_node("Lcl Translation", &[10.0, 0.0, 0.0]),
                    p_node("Lcl Scaling", &[2.0, 2.0, 2.0]),
                ],
            }],
        };
        let geometry = Spec {
            name: "Geometry",
            props: join(&[p_i64(200), p_text("Geometry::Mesh"), p_text("Mesh")]),
            nprops: 3,
            children: vec![
                leaf(
                    "Vertices",
                    p_f64_array(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]),
                    1,
                ),
                leaf("PolygonVertexIndex", p_i32_array(&[0, 1, 2, -4]), 1),
            ],
        };
        let material = Spec {
            name: "Material",
            props: join(&[p_i64(300), p_text("Material::Red"), p_text("")]),
            nprops: 3,
            children: vec![Spec {
                name: "Properties70",
                props: vec![],
                nprops: 0,
                children: vec![p_node("Diffuse", &[1.0, 0.0, 0.0])],
            }],
        };
        let objects = Spec {
            name: "Objects",
            props: vec![],
            nprops: 0,
            children: vec![model, geometry, material],
        };
        let connections = Spec {
            name: "Connections",
            props: vec![],
            nprops: 0,
            children: vec![
                leaf("C", join(&[p_text("OO"), p_i64(200), p_i64(100)]), 3),
                leaf("C", join(&[p_text("OO"), p_i64(300), p_i64(200)]), 3),
                leaf("C", join(&[p_text("OO"), p_i64(100), p_i64(0)]), 3),
            ],
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
        bytes.extend_from_slice(&7500u32.to_le_bytes());
        emit(&objects, &mut bytes);
        emit(&connections, &mut bytes);
        let mesh = parse_fbx(&bytes).unwrap();
        assert_eq!(
            mesh.positions,
            vec![
                [10.0, 0.0, 0.0],
                [12.0, 0.0, 0.0],
                [12.0, 2.0, 0.0],
                [10.0, 2.0, 0.0]
            ]
        );
        assert_eq!(mesh.diffuse, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(mesh.bounds_max, [12.0, 2.0, 0.0]);
    }

    #[test]
    fn glb_mesh_extracts_real_geometry() {
        // Минимальный GLB: один треугольник, позиции/нормали/UV float32,
        // индексы u16 — парсер обязан вернуть настоящую геометрию.
        let mut bin: Vec<u8> = Vec::new();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for _ in 0..3 {
            bin.extend_from_slice(&0.0f32.to_le_bytes());
            bin.extend_from_slice(&0.0f32.to_le_bytes());
            bin.extend_from_slice(&1.0f32.to_le_bytes());
        }
        for v in [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = format!(
            "{{\"asset\":{{\"version\":\"2.0\"}},\
             \"buffers\":[{{\"byteLength\":{}}}],\
             \"bufferViews\":[{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":36}},\
             {{\"buffer\":0,\"byteOffset\":36,\"byteLength\":36}},\
             {{\"buffer\":0,\"byteOffset\":72,\"byteLength\":24}},\
             {{\"buffer\":0,\"byteOffset\":96,\"byteLength\":6}}],\
             \"accessors\":[{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},\
             {{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},\
             {{\"bufferView\":2,\"componentType\":5126,\"count\":3,\"type\":\"VEC2\"}},\
             {{\"bufferView\":3,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}}],\
             \"meshes\":[{{\"name\":\"Tri\",\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2}},\"indices\":3,\"mode\":4}}]}}]}}",
            bin.len()
        );
        let mut json_bytes = json.into_bytes();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // JSON
        bytes.extend_from_slice(&json_bytes);
        bytes.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // BIN\0
        bytes.extend_from_slice(&bin);

        let mesh = parse_glb_mesh(&bytes).unwrap();
        assert_eq!(
            mesh.positions,
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        );
        assert_eq!(mesh.normals.len(), 3);
        assert_eq!(mesh.normals[0], [0.0, 0.0, 1.0]);
        assert_eq!(mesh.uvs, vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
        assert_eq!(mesh.corners, vec![[0, 0, 0], [1, 1, 1], [2, 2, 2]]);
        assert_eq!(mesh.bounds_min, [0.0, 0.0, 0.0]);
        assert_eq!(mesh.bounds_max, [1.0, 1.0, 0.0]);
        // Информационный парсер продолжает работать как раньше.
        assert_eq!(parse_glb(&bytes).unwrap().meshes, vec!["Tri".to_string()]);
    }

    fn tga_header(w: u16, h: u16, bpp: u8, img_type: u8, descriptor: u8) -> Vec<u8> {
        let mut v = vec![0u8; 18];
        v[2] = img_type;
        v[12..14].copy_from_slice(&w.to_le_bytes());
        v[14..16].copy_from_slice(&h.to_le_bytes());
        v[16] = bpp;
        v[17] = descriptor;
        v
    }

    #[test]
    fn tga_truecolor_bottom_origin_flips_rows() {
        // 1x2, 32bpp, descriptor 0 = bottom-left origin: bottom pixel first.
        let mut bytes = tga_header(1, 2, 32, 2, 0);
        bytes.extend_from_slice(&[255, 0, 0, 255]); // bottom: blue (BGRA)
        bytes.extend_from_slice(&[0, 0, 255, 255]); // top: red
        let img = parse_tga(&bytes).unwrap();
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!(&img.rgba[0..4], &[255u8, 0, 0, 255][..], "top row first");
        assert_eq!(&img.rgba[4..8], &[0u8, 0, 255, 255][..]);
    }

    #[test]
    fn tga_rle_run_packet_expands() {
        // RLE truecolor 3x1: run packet of 3 red (BGR) pixels.
        let mut bytes = tga_header(3, 1, 24, 10, 0);
        bytes.push(0x82);
        bytes.extend_from_slice(&[0, 0, 255]);
        let img = parse_tga(&bytes).unwrap();
        assert_eq!(img.rgba.len(), 12);
        assert!(img.rgba.chunks_exact(4).all(|p| p == [255, 0, 0, 255]));
        assert!(parse_tga(&bytes[..5]).is_err());
    }

    #[test]
    fn bmp_24bpp_bottom_up_decodes() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"BM");
        bytes.extend_from_slice(&[0u8; 8]); // file size + reserved (unused)
        bytes.extend_from_slice(&54u32.to_le_bytes()); // pixel offset
        bytes.extend_from_slice(&40u32.to_le_bytes()); // info header size
        bytes.extend_from_slice(&1i32.to_le_bytes());
        bytes.extend_from_slice(&1i32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // planes
        bytes.extend_from_slice(&24u16.to_le_bytes()); // bpp
        bytes.extend_from_slice(&[0u8; 24]); // compression..rest of 40-byte header
        assert_eq!(bytes.len(), 54);
        bytes.extend_from_slice(&[10, 20, 30, 0]); // BGR + row padding
        let img = parse_bmp(&bytes).unwrap();
        assert_eq!(img.rgba, vec![30, 20, 10, 255]);
        assert!(parse_bmp(b"NO").is_err());
    }

    #[test]
    fn ppm_binary_p6_decodes_and_scales() {
        let mut bytes = b"P6\n2 1\n255\n".to_vec();
        bytes.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
        let img = parse_ppm(&bytes).unwrap();
        assert_eq!(img.rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
        // maxval 15 rescale: 15 -> 255, 0 -> 0.
        let mut bytes = b"P5 2 1 15\n".to_vec();
        bytes.extend_from_slice(&[15, 0]);
        let img = parse_ppm(&bytes).unwrap();
        assert_eq!(img.rgba, vec![255, 255, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn svg_subset_rasterizes_rect_and_circle() {
        let svg = r##"<svg width="5" height="2"><rect x="0" y="0" width="2" height="2" fill="#ff0000"/><circle cx="3" cy="1" r="1" fill="blue"/></svg>"##;
        let img = parse_svg_subset(svg).unwrap();
        assert_eq!((img.width, img.height), (5, 2));
        let px = |x: usize, y: usize| &img.rgba[(y * 5 + x) * 4..(y * 5 + x) * 4 + 4];
        assert_eq!(px(0, 0), &[255, 0, 0, 255]);
        assert_eq!(px(3, 0), &[0, 0, 255, 255]);
        assert_eq!(px(4, 1), &[0, 0, 0, 0], "outside shapes stays transparent");
        assert!(parse_svg_subset("<svg></svg>").is_err());
        assert!(parse_svg_subset("not svg").is_err());
    }

    #[test]
    fn parsers_never_panic_on_random_bytes() {
        // Deterministic fuzz-lite (LCG): identical inputs on every run,
        // no nightly/cargo-fuzz needed. Parsers must return Ok/Err,
        // never panic, on arbitrary or truncated input.
        let mut state: u64 = 0x853c_49e6_748f_ea9b;
        let mut next_byte = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        };
        for _case in 0..200 {
            let len = (next_byte() as usize) * 2;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                *b = next_byte();
            }
            let _ = parse_tga(&buf);
            let _ = parse_bmp(&buf);
            let _ = parse_ppm(&buf);
            let _ = parse_jpeg(&buf);
            let _ = parse_webp(&buf);
            let _ = parse_wav(&buf);
            let _ = parse_fbx(&buf);
            let _ = parse_glb_mesh(&buf);
            let _ = decode_cooked(&buf);
            let _ = parse_obj_text(&String::from_utf8_lossy(&buf));
            let _ = parse_svg_subset(&String::from_utf8_lossy(&buf));
            let _ = parse_audio_codec(&buf, "flac");
            let _ = parse_audio_codec(&buf, "ogg");
        }
        let flac = include_bytes!("../tests/fixtures/tone.flac");
        for end in (0..flac.len()).step_by(7) {
            let _ = parse_audio_codec(&flac[..end], "flac");
        }
        let jpg = include_bytes!("../tests/fixtures/tiny.jpg");
        for end in 0..jpg.len() {
            let _ = parse_jpeg(&jpg[..end]);
        }
    }

    #[test]
    fn streaming_loader_completes_in_background() {
        let path = write_temp("stream.mesh.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n");
        let mut loader = StreamingAssetLoader::new();
        let (ticket, id) = loader.submit(path.to_str().unwrap());
        assert!(matches!(
            loader.state(ticket),
            Some(LoadState::Queued) | Some(LoadState::Loading)
        ));
        assert!(!loader.cancel(LoadTicket(9999)));
        let mut done = false;
        for _ in 0..2000 {
            loader.poll();
            if matches!(loader.state(ticket), Some(LoadState::Ready(_))) {
                done = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            done,
            "streaming load did not finish: {:?}",
            loader.state(ticket)
        );
        match loader.registry().loaded(id) {
            Some(LoadedAsset::Mesh(m)) => assert_eq!(m.positions.len(), 3),
            other => panic!("expected streamed mesh, got {other:?}"),
        }
        assert_eq!(loader.pending_count(), 0);
        // Bookkeeping of the finished ticket is released, but its terminal
        // state stays queryable (short memory of finished tickets).
        assert_eq!(loader.states.len(), 0);
        assert_eq!(loader.tokens.len(), 0);
        assert!(matches!(loader.state(ticket), Some(LoadState::Ready(_))));
        loader.shutdown();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn request_load_priority_and_cancellable() {
        let path = write_temp("prio.mesh.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n");
        let jobs = ferrum_jobs::JobSystem::current_thread_only();
        let mut reg = AssetRegistry::new();
        let id = reg
            .request_load_priority(
                path.to_str().unwrap(),
                &jobs,
                ferrum_jobs::JobPriority::High,
            )
            .unwrap();
        assert!(reg.is_loaded(id));
        let token = ferrum_jobs::CancellationToken::new();
        token.cancel();
        let err = reg.request_load_cancellable(path.to_str().unwrap(), &jobs, token);
        assert!(matches!(err, Err(AssetError::Cancelled)), "got {err:?}");
        let _ = std::fs::remove_file(&path);
    }
}
