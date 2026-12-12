//! Asset pipeline (Level 1, Phase 3 MVP).
//!
//! - [`AssetRegistry`]: path ↔ [`AssetId`] (deterministic GUID from kind+path),
//!   reference counting, dependency edges, loaded-cache eviction.
//! - Importers: PNG (rgba8 via the `png` decoder), WAV (PCM16, hand parser),
//!   OBJ (positions/uvs/normals/faces), GLB (container JSON header).
//!   OGG/FLAC and FBX are explicitly **unsupported** in this MVP and return
//!   [`AssetError::UnsupportedFormat`] instead of pretending to parse.
//! - Cooked format `FER1`: versioned, kind-tagged, optionally zlib-compressed.
//! - Loading: sync `load_sync`, or `request_load` on the job system
//!   (scoped jobs complete before the call returns — poll afterwards).
//! - Hot reload: `reload_if_changed` compares file stamp (len+mtime).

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
            "png" | "jpg" | "jpeg" | "webp" | "tga" | "svg" => Self::Texture2d,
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
}

impl std::fmt::Display for AssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(m) => write!(f, "asset io error: {m}"),
            Self::UnsupportedFormat(m) => write!(f, "unsupported asset format: {m}"),
            Self::Decode(m) => write!(f, "asset decode error: {m}"),
            Self::Cooked(m) => write!(f, "cooked asset error: {m}"),
            Self::UnknownAsset(id) => write!(f, "unknown asset id {id:?}"),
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

/// Parse OBJ text (v/vt/vn/f, fan triangulation, negative relative indices).
/// Materials (mtllib/usemtl) are ignored in this MVP.
pub fn parse_obj_text(text: &str) -> Result<MeshData, AssetError> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut corners: Vec<[u32; 3]> = Vec::new();
    let decode = |m: &str| AssetError::Decode(m.to_string());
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
                positions.push([v[0], v[1], v[2]]);
            }
            Some("vt") => {
                let nums: Result<Vec<f32>, _> = parts.take(2).map(|t| t.parse()).collect();
                let v = nums.map_err(|_| decode(&format!("line {}: bad uv", lineno + 1)))?;
                if v.len() < 2 {
                    return Err(decode(&format!("line {}: uv needs 2 floats", lineno + 1)));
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
    if magic != 0x4654_4C67 {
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

/// Import by file extension. Formats not listed/decodable in this MVP
/// (fbx, jpeg, webp, tga, svg, ogg, flac) return UnsupportedFormat honestly.
pub fn import_asset(path: &Path) -> Result<LoadedAsset, AssetError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Ok(LoadedAsset::Texture(import_png(path)?)),
        "wav" => Ok(LoadedAsset::Audio(import_wav(path)?)),
        "obj" => Ok(LoadedAsset::Mesh(import_obj(path)?)),
        "glb" => Ok(LoadedAsset::Glb(import_glb(path)?)),
        "fbx" | "gltf" | "jpg" | "jpeg" | "webp" | "tga" | "svg" | "ogg" | "flac" => {
            Err(AssetError::UnsupportedFormat(format!(
                "format .{ext} is not imported in this MVP (convert to png/wav/obj/glb)"
            )))
        }
        _ => Ok(LoadedAsset::Data(std::fs::read(path).map_err(io_err)?)),
    }
}

// ---------------------------------------------------------------------------
// Cooked format (FER1)
// ---------------------------------------------------------------------------

const COOKED_MAGIC: &[u8; 4] = b"FER1";
const COOKED_VERSION: u32 = 1;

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

fn decode_payload(kind: AssetKind, payload: &[u8]) -> Result<LoadedAsset, AssetError> {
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
    if version != COOKED_VERSION {
        return Err(AssetError::Cooked(format!(
            "unsupported cooked version {version}"
        )));
    }
    let kind = AssetKind::from_u8(bytes[8]).ok_or_else(|| err("unknown cooked kind"))?;
    let compressed = bytes[9] & 1 != 0;
    let payload_len = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    if bytes.len() < 14 + payload_len {
        return Err(err("cooked payload truncated"));
    }
    let stored = &bytes[14..14 + payload_len];
    let payload: Vec<u8> = if compressed {
        let mut decoder = flate2::read::ZlibDecoder::new(stored);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| AssetError::Cooked(format!("zlib decode: {e}")))?;
        out
    } else {
        stored.to_vec()
    };
    Ok((kind, decode_payload(kind, &payload)?))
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
    /// The parameter exists so loading work stays off the calling thread
    /// preparation path and can grow into true async streaming later.
    pub fn request_load(
        &mut self,
        path: &str,
        jobs: &ferrum_jobs::JobSystem,
    ) -> Result<AssetId, AssetError> {
        let id = self.register_path(path);
        let path_buf = Path::new(path).to_path_buf();
        let slot: std::sync::Arc<std::sync::Mutex<Option<Result<LoadedAsset, AssetError>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        {
            let slot = std::sync::Arc::clone(&slot);
            jobs.scope(|s| {
                s.spawn(move || {
                    *slot.lock().unwrap() = Some(import_asset(&path_buf));
                });
            });
        }
        let result = slot
            .lock()
            .unwrap()
            .take()
            .expect("job must produce a result");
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
    fn glb_header_parses_json_chunk() {
        let json = r#"{"asset":{"version":"2.0"},"meshes":[{"name":"Body"},{"name":"Wheel"}],"nodes":[{},{}],"images":[{}],"accessors":[{},{},{}]}"#;
        let mut bytes = Vec::new();
        let total_len = 12 + 8 + json.len();
        bytes.extend_from_slice(&0x4654_4C67u32.to_le_bytes());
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
        let match_err = import_asset(Path::new("x.fbx"));
        assert!(matches!(match_err, Err(AssetError::UnsupportedFormat(_))));
        let match_err = import_asset(Path::new("x.ogg"));
        assert!(matches!(match_err, Err(AssetError::UnsupportedFormat(_))));
    }
}
