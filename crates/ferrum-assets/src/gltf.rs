//! Full glTF 2.0 / GLB scene importer (spec P8): geometry attributes,
//! PBR materials, textures and embedded images, node graph with local and
//! world transforms, skins, morph targets and animation tracks.
//!
//! Supported subset, documented honestly:
//! - GLB container (JSON + BIN chunks), data-URI buffers and, for
//!   [`import_glb_scene`], external buffers/images next to the file.
//! - Accessors: every glTF component type (normalized integers included),
//!   strided buffer views and sparse accessors.
//! - Primitive modes TRIANGLES (4) and TRIANGLE_STRIP (5).
//! - Compression extensions (Draco, Meshopt, KTX2) are rejected loudly
//!   with `UnsupportedFormat` instead of silently producing wrong data.

use std::borrow::Cow;
use std::path::Path;

use crate::AssetError;

// ---------------------------------------------------------------------------
// Public data model
// ---------------------------------------------------------------------------

/// Full imported glTF scene: graph, meshes, materials, textures, skins and
/// animation tracks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbModel {
    pub scenes: Vec<GlbScene>,
    pub default_scene: Option<usize>,
    pub nodes: Vec<GlbNode>,
    pub meshes: Vec<GlbMesh>,
    pub materials: Vec<GlbMaterial>,
    pub textures: Vec<GlbTexture>,
    pub images: Vec<GlbImage>,
    pub samplers: Vec<GlbSampler>,
    pub skins: Vec<GlbSkin>,
    pub animations: Vec<GlbAnimation>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbScene {
    pub name: String,
    pub roots: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlbNode {
    pub name: String,
    pub children: Vec<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub matrix: Option<[f32; 16]>,
}

impl Default for GlbNode {
    fn default() -> Self {
        Self {
            name: String::new(),
            children: Vec::new(),
            mesh: None,
            skin: None,
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            matrix: None,
        }
    }
}

impl GlbNode {
    /// Local transform: the explicit matrix when present, TRS otherwise.
    pub fn local_transform(&self) -> [f32; 16] {
        match self.matrix {
            Some(m) => m,
            None => mat4_trs(self.translation, self.rotation, self.scale),
        }
    }
}

impl GlbModel {
    /// World transform (column-major mat4) of every node reachable from
    /// `scene` roots, indexed by node. Unreachable nodes get identity.
    /// Cycles in a malformed graph are cut instead of recursing forever.
    pub fn node_world_transforms(&self, scene: usize) -> Vec<[f32; 16]> {
        let mut world = vec![mat4_identity(); self.nodes.len()];
        let Some(scene) = self.scenes.get(scene) else {
            return world;
        };
        let mut visited = vec![false; self.nodes.len()];
        let mut stack: Vec<(usize, [f32; 16])> = scene
            .roots
            .iter()
            .rev()
            .map(|&r| (r, mat4_identity()))
            .collect();
        while let Some((idx, parent)) = stack.pop() {
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            if visited[idx] {
                continue;
            }
            visited[idx] = true;
            let local = mat4_mul(parent, node.local_transform());
            world[idx] = local;
            for &child in node.children.iter().rev() {
                stack.push((child, local));
            }
        }
        world
    }
}

// ---------------------------------------------------------------------------
// Meshes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbMesh {
    pub name: String,
    pub primitives: Vec<GlbPrimitive>,
    /// Default morph weights for the mesh targets.
    pub weights: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbPrimitive {
    pub material: Option<usize>,
    pub mode: u32,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub uvs1: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 4]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub targets: Vec<GlbMorphTarget>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbMorphTarget {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 3]>,
}
// ---------------------------------------------------------------------------
// Materials and textures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlbAlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbMaterial {
    pub name: String,
    pub base_color: [f32; 4],
    pub base_color_texture: Option<GlbTextureRef>,
    pub metallic: f32,
    pub roughness: f32,
    pub metallic_roughness_texture: Option<GlbTextureRef>,
    pub normal_texture: Option<GlbTextureRef>,
    pub occlusion_texture: Option<GlbTextureRef>,
    pub emissive_texture: Option<GlbTextureRef>,
    pub emissive: [f32; 3],
    pub alpha_mode: GlbAlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
}

/// texture index plus the UV set it samples (glTF `texCoord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlbTextureRef {
    pub texture: usize,
    pub tex_coord: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbTexture {
    pub name: String,
    pub sampler: Option<usize>,
    pub source: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbImage {
    pub name: String,
    pub mime_type: String,
    /// Decoded image bytes (PNG/JPEG as stored in the file).
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GlbSampler {
    pub mag_filter: u32,
    pub min_filter: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
}

// ---------------------------------------------------------------------------
// Skins and animation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbSkin {
    pub name: String,
    pub joints: Vec<usize>,
    /// Inverse bind matrices (column-major mat4 each).
    pub inverse_bind_matrices: Vec<[f32; 16]>,
    pub skeleton: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlbAnimation {
    pub name: String,
    pub channels: Vec<GlbAnimationChannel>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlbAnimationChannel {
    pub node: Option<usize>,
    pub path: GlbAnimationPath,
    pub interpolation: GlbInterpolation,
    pub times: Vec<f32>,
    /// Translation (VEC3), scale (VEC3) or rotation (VEC4) keyframes,
    /// flattened; morph weights are `VECn` scalars.
    pub values: Vec<f32>,
    /// Number of components per keyframe (3, 4 or the morph count).
    pub components: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlbAnimationPath {
    Translation,
    Rotation,
    Scale,
    Weights,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlbInterpolation {
    #[default]
    Linear,
    Step,
    CubicSpline,
}

// ---------------------------------------------------------------------------
// Small mat4 helpers (column-major, glTF convention)
// ---------------------------------------------------------------------------

pub fn mat4_identity() -> [f32; 16] {
    let mut m = [0.0; 16];
    m[0] = 1.0;
    m[5] = 1.0;
    m[10] = 1.0;
    m[15] = 1.0;
    m
}

/// `a * b` for column-major mat4.
pub fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

/// Translation * Rotation * Scale composition.
pub fn mat4_trs(t: [f32; 3], r: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let [x, y, z, w] = r;
    let (x2, y2, z2) = (x + x, y + y, z + z);
    let (xx, xy, xz) = (x * x2, x * y2, x * z2);
    let (yy, yz, zz) = (y * y2, y * z2, z * z2);
    let (wx, wy, wz) = (w * x2, w * y2, w * z2);
    [
        (1.0 - (yy + zz)) * s[0],
        (xy + wz) * s[0],
        (xz - wy) * s[0],
        0.0,
        (xy - wz) * s[1],
        (1.0 - (xx + zz)) * s[1],
        (yz + wx) * s[1],
        0.0,
        (xz + wy) * s[2],
        (yz - wx) * s[2],
        (1.0 - (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}
// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse an in-memory GLB (or bare glTF JSON with data-URI buffers).
/// External buffers/images cannot be resolved without a file path and are
/// rejected with `UnsupportedFormat`; use [`import_glb_scene`] for files.
pub fn parse_glb_scene(bytes: &[u8]) -> Result<GlbModel, AssetError> {
    Doc::from_bytes(bytes, None)?.build()
}

/// Import a `.glb` (or `.gltf`) scene from disk, resolving external
/// buffers and images relative to the file's directory.
pub fn import_glb_scene(path: &Path) -> Result<GlbModel, AssetError> {
    let bytes = std::fs::read(path).map_err(io_err)?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    Doc::from_bytes(&bytes, Some(base_dir))?.build()
}

fn io_err<E: std::fmt::Display>(e: E) -> AssetError {
    AssetError::Io(e.to_string())
}

fn decode_err(m: impl Into<String>) -> AssetError {
    AssetError::Decode(m.into())
}

fn unsupported(m: impl Into<String>) -> AssetError {
    AssetError::UnsupportedFormat(m.into())
}

// ---------------------------------------------------------------------------
// Parsed document (JSON pointers + resolved buffers)
// ---------------------------------------------------------------------------

struct Doc {
    root: serde_json::Value,
    buffers: Vec<Vec<u8>>,
    base_dir: Option<std::path::PathBuf>,
}

impl Doc {
    fn from_bytes(bytes: &[u8], base_dir: Option<&Path>) -> Result<Self, AssetError> {
        let json_text: Cow<str> = if bytes.len() >= 20 && &bytes[0..4] == b"glTF" {
            let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
            if version != 2 {
                return Err(unsupported(format!("GLB version {version} (only 2)")));
            }
            let length = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
            if length > bytes.len() {
                return Err(decode_err("GLB length exceeds file"));
            }
            let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
            let json_type = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
            if json_type != 0x4E4F_534A {
                return Err(decode_err("first GLB chunk is not JSON"));
            }
            let json_end = 20usize
                .checked_add(json_len)
                .ok_or_else(|| decode_err("GLB chunk overflow"))?;
            if json_end > bytes.len() {
                return Err(decode_err("GLB JSON chunk extends past file"));
            }
            Cow::Borrowed(
                std::str::from_utf8(&bytes[20..json_end])
                    .map_err(|_| decode_err("GLB JSON is not UTF-8"))?,
            )
        } else {
            Cow::Borrowed(
                std::str::from_utf8(bytes).map_err(|_| decode_err("glTF JSON is not UTF-8"))?,
            )
        };
        let root: serde_json::Value =
            serde_json::from_str(&json_text).map_err(|e| decode_err(format!("glTF JSON: {e}")))?;
        if let Some(v) = root.pointer("/asset/version").and_then(|v| v.as_str()) {
            if !v.starts_with("2.") {
                return Err(unsupported(format!("glTF asset version {v} (only 2.x)")));
            }
        }
        check_extensions(&root)?;

        // Binary chunk (GLB) is buffer 0 when buffer 0 has no uri.
        let bin_chunk: &[u8] = if bytes.len() >= 20 && &bytes[0..4] == b"glTF" {
            let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
            let bin_start = 20 + json_len;
            if bin_start + 8 <= bytes.len() {
                let bin_len =
                    u32::from_le_bytes(bytes[bin_start..bin_start + 4].try_into().unwrap())
                        as usize;
                let bin_type =
                    u32::from_le_bytes(bytes[bin_start + 4..bin_start + 8].try_into().unwrap());
                if bin_type == 0x004E_4942 {
                    let bin_end = (bin_start + 8)
                        .checked_add(bin_len)
                        .ok_or_else(|| decode_err("BIN chunk overflow"))?;
                    if bin_end > bytes.len() {
                        return Err(decode_err("BIN chunk extends past file"));
                    }
                    &bytes[bin_start + 8..bin_end]
                } else {
                    &[]
                }
            } else {
                &[]
            }
        } else {
            &[]
        };

        let base_dir_buf = base_dir.map(Path::to_path_buf);
        let mut buffers = Vec::new();
        for (idx, b) in array(&root, "buffers").iter().enumerate() {
            let len = b.get("byteLength").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let data = match b.get("uri").and_then(|v| v.as_str()) {
                None => {
                    if idx != 0 || bin_chunk.is_empty() {
                        return Err(decode_err("glTF buffer without uri and no BIN chunk"));
                    }
                    bin_chunk.to_vec()
                }
                Some(uri) => load_uri(uri, base_dir_buf.as_deref(), "buffer")?,
            };
            if len > data.len() {
                return Err(decode_err(format!(
                    "glTF buffer {idx} shorter than byteLength ({}/{len})",
                    data.len()
                )));
            }
            buffers.push(data);
        }

        Ok(Self {
            root,
            buffers,
            base_dir: base_dir_buf,
        })
    }

    fn build(self) -> Result<GlbModel, AssetError> {
        let root = &self.root;
        let mut model = GlbModel::default();
        let accessors = array(root, "accessors");
        let views = array(root, "bufferViews");

        // -- nodes ---------------------------------------------------------
        for n in array(root, "nodes") {
            let f32s = |k: &str| -> Option<Vec<f32>> {
                n.get(k)
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())
            };
            let mut node = GlbNode {
                name: name_of(n),
                children: usize_array(n, "children"),
                mesh: n.get("mesh").and_then(|v| v.as_u64()).map(|v| v as usize),
                skin: n.get("skin").and_then(|v| v.as_u64()).map(|v| v as usize),
                ..GlbNode::default()
            };
            if let Some(t) = f32s("translation") {
                if t.len() == 3 {
                    node.translation = [t[0], t[1], t[2]];
                }
            }
            if let Some(r) = f32s("rotation") {
                if r.len() == 4 {
                    node.rotation = [r[0], r[1], r[2], r[3]];
                }
            }
            if let Some(s) = f32s("scale") {
                if s.len() == 3 {
                    node.scale = [s[0], s[1], s[2]];
                }
            }
            node.matrix = f32s("matrix").and_then(|m| <[f32; 16]>::try_from(m.as_slice()).ok());
            model.nodes.push(node);
        }

        // -- scenes --------------------------------------------------------
        for s in array(root, "scenes") {
            model.scenes.push(GlbScene {
                name: name_of(s),
                roots: usize_array(s, "nodes"),
            });
        }
        model.default_scene = root
            .get("scene")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize);

        // -- images --------------------------------------------------------
        for img in array(root, "images") {
            let mime_type = img
                .get("mimeType")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_default();
            let data = match img.get("uri").and_then(|v| v.as_str()) {
                Some(uri) => load_uri(uri, self.base_dir.as_deref(), "image")?,
                None => {
                    let view = img
                        .get("bufferView")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| decode_err("glTF image without uri or bufferView"))?
                        as usize;
                    view_bytes(&self.buffers, views, view)?.to_vec()
                }
            };
            model.images.push(GlbImage {
                name: name_of(img),
                mime_type,
                data,
            });
        }

        // -- samplers / textures -------------------------------------------
        for s in array(root, "samplers") {
            let u = |k: &str, d: u32| {
                s.get(k)
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .unwrap_or(d)
            };
            model.samplers.push(GlbSampler {
                mag_filter: u("magFilter", 0),
                min_filter: u("minFilter", 0),
                wrap_s: u("wrapS", 10497),
                wrap_t: u("wrapT", 10497),
            });
        }
        for t in array(root, "textures") {
            model.textures.push(GlbTexture {
                name: name_of(t),
                sampler: t
                    .get("sampler")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                source: t.get("source").and_then(|v| v.as_u64()).map(|v| v as usize),
            });
        }

        // -- materials -----------------------------------------------------
        for m in array(root, "materials") {
            model.materials.push(parse_material(m));
        }

        // -- meshes --------------------------------------------------------
        let reader = AccessorReader {
            accessors,
            views,
            buffers: &self.buffers,
        };
        for m in array(root, "meshes") {
            let mut mesh = GlbMesh {
                name: name_of(m),
                weights: numbers(m, "weights"),
                ..GlbMesh::default()
            };
            for prim in m
                .get("primitives")
                .and_then(|p| p.as_array())
                .ok_or_else(|| decode_err("glTF mesh without primitives"))?
            {
                mesh.primitives.push(parse_primitive(prim, &reader)?);
            }
            model.meshes.push(mesh);
        }

        // -- skins ---------------------------------------------------------
        for s in array(root, "skins") {
            let mut skin = GlbSkin {
                name: name_of(s),
                joints: usize_array(s, "joints"),
                skeleton: s
                    .get("skeleton")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                ..GlbSkin::default()
            };
            if let Some(idx) = s.get("inverseBindMatrices").and_then(|v| v.as_u64()) {
                let flat = reader.read_f32(idx as usize)?;
                if flat.len() % 16 != 0 {
                    return Err(decode_err("skin inverse bind matrices not MAT4"));
                }
                skin.inverse_bind_matrices = flat
                    .chunks_exact(16)
                    .map(|c| {
                        let mut m = [0.0f32; 16];
                        m.copy_from_slice(c);
                        m
                    })
                    .collect();
            }
            model.skins.push(skin);
        }

        // -- animations ----------------------------------------------------
        for a in array(root, "animations") {
            let samplers = a
                .get("samplers")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut anim = GlbAnimation {
                name: name_of(a),
                ..GlbAnimation::default()
            };
            for ch in array(a, "channels") {
                let target = ch.get("target").cloned().unwrap_or_default();
                let sampler_idx = ch
                    .get("sampler")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| decode_err("animation channel without sampler"))?
                    as usize;
                let sampler = samplers
                    .get(sampler_idx)
                    .ok_or_else(|| decode_err("animation sampler index out of range"))?;
                let input = sampler
                    .get("input")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| decode_err("animation sampler without input"))?
                    as usize;
                let output = sampler
                    .get("output")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| decode_err("animation sampler without output"))?
                    as usize;
                let path = match target.get("path").and_then(|v| v.as_str()) {
                    Some("translation") => GlbAnimationPath::Translation,
                    Some("rotation") => GlbAnimationPath::Rotation,
                    Some("scale") => GlbAnimationPath::Scale,
                    Some("weights") => GlbAnimationPath::Weights,
                    other => {
                        return Err(unsupported(format!(
                            "animation path {:?} unsupported",
                            other.unwrap_or("")
                        )));
                    }
                };
                let interpolation = match sampler.get("interpolation").and_then(|v| v.as_str()) {
                    Some("STEP") => GlbInterpolation::Step,
                    Some("CUBICSPLINE") => GlbInterpolation::CubicSpline,
                    _ => GlbInterpolation::Linear,
                };
                let times = reader.read_f32(input)?;
                let values = reader.read_f32(output)?;
                let components = match path {
                    GlbAnimationPath::Translation | GlbAnimationPath::Scale => 3,
                    GlbAnimationPath::Rotation => 4,
                    GlbAnimationPath::Weights => {
                        if times.is_empty() {
                            0
                        } else {
                            values.len() / times.len()
                        }
                    }
                };
                anim.channels.push(GlbAnimationChannel {
                    node: target
                        .get("node")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize),
                    path,
                    interpolation,
                    times,
                    values,
                    components,
                });
            }
            model.animations.push(anim);
        }
        Ok(model)
    }
}

fn name_of(v: &serde_json::Value) -> String {
    v.get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string()
}

fn array<'a>(root: &'a serde_json::Value, key: &str) -> &'a [serde_json::Value] {
    root.get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

fn usize_array(v: &serde_json::Value, key: &str) -> Vec<usize> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_u64())
                .map(|x| x as usize)
                .collect()
        })
        .unwrap_or_default()
}

fn numbers(v: &serde_json::Value, key: &str) -> Vec<f32> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())
        .unwrap_or_default()
}

fn check_extensions(root: &serde_json::Value) -> Result<(), AssetError> {
    const SUPPORTED: &[&str] = &["KHR_materials_emissive_strength"];
    let check = |obj: &serde_json::Value| -> Result<(), AssetError> {
        for ext in obj
            .get("extensions")
            .and_then(|e| e.as_object())
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            if !SUPPORTED.contains(&ext.as_str()) {
                return Err(unsupported(format!(
                    "glTF extension {ext} unsupported (would import wrong data)"
                )));
            }
        }
        Ok(())
    };
    check(root)?;
    for key in ["meshes", "materials", "textures", "images", "nodes"] {
        for item in array(root, key) {
            check(item)?;
            for prim in array(item, "primitives") {
                check(prim)?;
            }
        }
    }
    Ok(())
}

fn load_uri(uri: &str, base_dir: Option<&Path>, what: &str) -> Result<Vec<u8>, AssetError> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (_, payload) = rest
            .split_once(',')
            .ok_or_else(|| decode_err(format!("malformed data URI for {what}")))?;
        if rest.contains(";base64") {
            base64_decode(payload).ok_or_else(|| decode_err(format!("bad base64 {what} data URI")))
        } else {
            Ok(percent_decode(payload))
        }
    } else if let Some(dir) = base_dir {
        let rel = percent_decode_str(uri);
        std::fs::read(dir.join(rel)).map_err(io_err)
    } else {
        Err(unsupported(format!(
            "external {what} uri '{uri}' needs a file path (use import_glb_scene)"
        )))
    }
}

fn view_bytes<'a>(
    buffers: &'a [Vec<u8>],
    views: &[serde_json::Value],
    view: usize,
) -> Result<&'a [u8], AssetError> {
    let bv = views
        .get(view)
        .ok_or_else(|| decode_err("bufferView index out of range"))?;
    let buffer = bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let len = bv
        .get("byteLength")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| decode_err("bufferView without byteLength"))? as usize;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| decode_err("bufferView range overflow"))?;
    buffers
        .get(buffer)
        .and_then(|b| b.get(offset..end))
        .ok_or_else(|| decode_err("bufferView extends past buffer"))
}
// ---------------------------------------------------------------------------
// Accessor reading (strided, normalized, sparse)
// ---------------------------------------------------------------------------

struct AccessorReader<'a> {
    accessors: &'a [serde_json::Value],
    views: &'a [serde_json::Value],
    buffers: &'a [Vec<u8>],
}

fn component_info(component_type: u64) -> Option<(usize, bool)> {
    // (byte size, is float)
    Some(match component_type {
        5120 | 5121 => (1, false),
        5122 | 5123 => (2, false),
        5125 | 5126 => (4, component_type == 5126),
        _ => return None,
    })
}

fn type_components(ty: &str) -> Option<usize> {
    Some(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => return None,
    })
}

fn read_component(raw: &[u8], component_type: u64, normalized: bool) -> f32 {
    let v = match component_type {
        5120 => raw[0] as i8 as f32,
        5121 => raw[0] as f32,
        5122 => i16::from_le_bytes(raw[..2].try_into().unwrap()) as f32,
        5123 => u16::from_le_bytes(raw[..2].try_into().unwrap()) as f32,
        5125 => u32::from_le_bytes(raw[..4].try_into().unwrap()) as f32,
        _ => f32::from_le_bytes(raw[..4].try_into().unwrap()),
    };
    if !normalized {
        return v;
    }
    match component_type {
        5120 => (v / 127.0).max(-1.0),
        5121 => v / 255.0,
        5122 => (v / 32767.0).max(-1.0),
        5123 => v / 65535.0,
        _ => v,
    }
}

impl AccessorReader<'_> {
    /// Read an accessor as f32 components (count * components values).
    fn read_f32(&self, idx: usize) -> Result<Vec<f32>, AssetError> {
        let acc = self
            .accessors
            .get(idx)
            .ok_or_else(|| decode_err("accessor index out of range"))?;
        let count = acc.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let component_type = acc
            .get("componentType")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| decode_err("accessor without componentType"))?;
        let (comp_size, _) = component_info(component_type)
            .ok_or_else(|| unsupported(format!("accessor componentType {component_type}")))?;
        let ncomp = type_components(acc.get("type").and_then(|v| v.as_str()).unwrap_or(""))
            .ok_or_else(|| unsupported("accessor type"))?;
        let normalized = acc
            .get("normalized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut out = vec![0.0f32; count * ncomp];
        if let Some(view) = acc.get("bufferView").and_then(|v| v.as_u64()) {
            let data = view_bytes(self.buffers, self.views, view as usize)?;
            let bv = &self.views[view as usize];
            let tight = comp_size * ncomp;
            let stride = bv
                .get("byteStride")
                .and_then(|v| v.as_u64())
                .map(|s| s as usize)
                .unwrap_or(tight);
            if stride < tight {
                return Err(decode_err("bufferView byteStride smaller than element"));
            }
            let base = acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            for i in 0..count {
                let off = base
                    .checked_add(
                        i.checked_mul(stride)
                            .ok_or_else(|| decode_err("accessor offset overflow"))?,
                    )
                    .ok_or_else(|| decode_err("accessor offset overflow"))?;
                let elem = data
                    .get(off..off + tight)
                    .ok_or_else(|| decode_err("accessor data extends past bufferView"))?;
                for c in 0..ncomp {
                    out[i * ncomp + c] = read_component(
                        &elem[c * comp_size..(c + 1) * comp_size],
                        component_type,
                        normalized,
                    );
                }
            }
        }

        // Sparse substitution: { count, indices: {bufferView, byteOffset,
        // componentType}, values: {bufferView, byteOffset} }.
        if let Some(sparse) = acc.get("sparse") {
            let s_count = sparse.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let indices = sparse
                .get("indices")
                .ok_or_else(|| decode_err("sparse accessor without indices"))?;
            let values = sparse
                .get("values")
                .ok_or_else(|| decode_err("sparse accessor without values"))?;
            let i_view = indices
                .get("bufferView")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| decode_err("sparse indices without bufferView"))?
                as usize;
            let i_off = indices
                .get("byteOffset")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let i_type = indices
                .get("componentType")
                .and_then(|v| v.as_u64())
                .unwrap_or(5123);
            let (i_size, _) = component_info(i_type)
                .ok_or_else(|| unsupported("sparse indices componentType"))?;
            let v_view = values
                .get("bufferView")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| decode_err("sparse values without bufferView"))?
                as usize;
            let v_off = values
                .get("byteOffset")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let i_data = view_bytes(self.buffers, self.views, i_view)?;
            let v_data = view_bytes(self.buffers, self.views, v_view)?;
            for s in 0..s_count {
                let io = i_off
                    .checked_add(
                        s.checked_mul(i_size)
                            .ok_or_else(|| decode_err("sparse index overflow"))?,
                    )
                    .ok_or_else(|| decode_err("sparse index overflow"))?;
                let raw_i = i_data
                    .get(io..io + i_size)
                    .ok_or_else(|| decode_err("sparse index past bufferView"))?;
                let target = match i_type {
                    5121 => raw_i[0] as usize,
                    5123 => u16::from_le_bytes(raw_i.try_into().unwrap()) as usize,
                    _ => u32::from_le_bytes(raw_i.try_into().unwrap()) as usize,
                };
                if target >= count {
                    return Err(decode_err("sparse index out of range"));
                }
                let vo = v_off
                    .checked_add(
                        s.checked_mul(comp_size * ncomp)
                            .ok_or_else(|| decode_err("sparse value overflow"))?,
                    )
                    .ok_or_else(|| decode_err("sparse value overflow"))?;
                let elem = v_data
                    .get(vo..vo + comp_size * ncomp)
                    .ok_or_else(|| decode_err("sparse value past bufferView"))?;
                for c in 0..ncomp {
                    out[target * ncomp + c] = read_component(
                        &elem[c * comp_size..(c + 1) * comp_size],
                        component_type,
                        normalized,
                    );
                }
            }
        }
        Ok(out)
    }

    /// Read a SCALAR accessor as u32 indices.
    fn read_u32(&self, idx: usize) -> Result<Vec<u32>, AssetError> {
        Ok(self.read_f32(idx)?.into_iter().map(|v| v as u32).collect())
    }
}

// ---------------------------------------------------------------------------
// Primitives and materials
// ---------------------------------------------------------------------------

fn vec3s(flat: &[f32]) -> Vec<[f32; 3]> {
    flat.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()
}

fn parse_primitive(
    prim: &serde_json::Value,
    r: &AccessorReader<'_>,
) -> Result<GlbPrimitive, AssetError> {
    let mode = prim.get("mode").and_then(|v| v.as_u64()).unwrap_or(4) as u32;
    if mode != 4 && mode != 5 {
        return Err(unsupported(format!(
            "primitive mode {mode} unsupported (triangles/strip only)"
        )));
    }
    let attrs = prim
        .get("attributes")
        .and_then(|a| a.as_object())
        .ok_or_else(|| decode_err("primitive without attributes"))?;
    let attr = |k: &str| attrs.get(k).and_then(|v| v.as_u64()).map(|v| v as usize);
    let pos_idx = attr("POSITION").ok_or_else(|| decode_err("primitive without POSITION"))?;
    let mut out = GlbPrimitive {
        material: prim
            .get("material")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize),
        mode,
        positions: vec3s(&r.read_f32(pos_idx)?),
        bounds_min: [f32::INFINITY; 3],
        bounds_max: [f32::NEG_INFINITY; 3],
        ..GlbPrimitive::default()
    };
    if let Some(i) = attr("NORMAL") {
        out.normals = vec3s(&r.read_f32(i)?);
    }
    if let Some(i) = attr("TANGENT") {
        out.tangents = r
            .read_f32(i)?
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
    }
    if let Some(i) = attr("TEXCOORD_0") {
        out.uvs = r
            .read_f32(i)?
            .chunks_exact(2)
            .map(|c| [c[0], c[1]])
            .collect();
    }
    if let Some(i) = attr("TEXCOORD_1") {
        out.uvs1 = r
            .read_f32(i)?
            .chunks_exact(2)
            .map(|c| [c[0], c[1]])
            .collect();
    }
    if let Some(i) = attr("COLOR_0") {
        let flat = r.read_f32(i)?;
        let n = flat.len() / out.positions.len().max(1);
        out.colors = flat
            .chunks_exact(n.max(1))
            .map(|c| match n {
                3 => [c[0], c[1], c[2], 1.0],
                4 => [c[0], c[1], c[2], c[3]],
                _ => [c[0], 1.0, 1.0, 1.0],
            })
            .collect();
    }
    if let (Some(j), Some(w)) = (attr("JOINTS_0"), attr("WEIGHTS_0")) {
        out.joints = r
            .read_f32(j)?
            .chunks_exact(4)
            .map(|c| [c[0] as u16, c[1] as u16, c[2] as u16, c[3] as u16])
            .collect();
        out.weights = r
            .read_f32(w)?
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
    }
    if let Some(i) = prim.get("indices").and_then(|v| v.as_u64()) {
        out.indices = r.read_u32(i as usize)?;
    }
    let vert_count = out.positions.len() as u32;
    for &i in &out.indices {
        if i >= vert_count {
            return Err(decode_err("primitive index out of range"));
        }
    }
    for t in prim
        .get("targets")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        let mut target = GlbMorphTarget::default();
        if let Some(i) = t.get("POSITION").and_then(|v| v.as_u64()) {
            target.positions = vec3s(&r.read_f32(i as usize)?);
        }
        if let Some(i) = t.get("NORMAL").and_then(|v| v.as_u64()) {
            target.normals = vec3s(&r.read_f32(i as usize)?);
        }
        if let Some(i) = t.get("TANGENT").and_then(|v| v.as_u64()) {
            target.tangents = vec3s(&r.read_f32(i as usize)?);
        }
        out.targets.push(target);
    }
    for p in &out.positions {
        for i in 0..3 {
            out.bounds_min[i] = out.bounds_min[i].min(p[i]);
            out.bounds_max[i] = out.bounds_max[i].max(p[i]);
        }
    }
    if out.positions.is_empty() {
        out.bounds_min = [0.0; 3];
        out.bounds_max = [0.0; 3];
    }
    Ok(out)
}

fn texture_ref(v: Option<&serde_json::Value>) -> Option<GlbTextureRef> {
    let info = v?;
    Some(GlbTextureRef {
        texture: info.get("index").and_then(|x| x.as_u64())? as usize,
        tex_coord: info.get("texCoord").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
    })
}

fn parse_material(m: &serde_json::Value) -> GlbMaterial {
    let pbr = m.get("pbrMetallicRoughness");
    let f = |v: Option<&serde_json::Value>, d: f32| {
        v.and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(d)
    };
    let mut mat = GlbMaterial {
        name: name_of(m),
        base_color: [1.0, 1.0, 1.0, 1.0],
        metallic: 1.0,
        roughness: 1.0,
        alpha_cutoff: 0.5,
        ..GlbMaterial::default()
    };
    if let Some(bc) = pbr.and_then(|p| p.get("baseColorFactor")) {
        let arr: Vec<f32> = bc
            .as_array()
            .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())
            .unwrap_or_default();
        if arr.len() == 4 {
            mat.base_color = [arr[0], arr[1], arr[2], arr[3]];
        }
    }
    mat.metallic = f(pbr.and_then(|p| p.get("metallicFactor")), 1.0);
    mat.roughness = f(pbr.and_then(|p| p.get("roughnessFactor")), 1.0);
    mat.base_color_texture = texture_ref(pbr.and_then(|p| p.get("baseColorTexture")));
    mat.metallic_roughness_texture =
        texture_ref(pbr.and_then(|p| p.get("metallicRoughnessTexture")));
    mat.normal_texture = texture_ref(m.get("normalTexture"));
    mat.occlusion_texture = texture_ref(m.get("occlusionTexture"));
    mat.emissive_texture = texture_ref(m.get("emissiveTexture"));
    if let Some(e) = m.get("emissiveFactor").and_then(|v| v.as_array()) {
        let arr: Vec<f32> = e.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect();
        if arr.len() == 3 {
            mat.emissive = [arr[0], arr[1], arr[2]];
        }
    }
    mat.alpha_mode = match m.get("alphaMode").and_then(|v| v.as_str()) {
        Some("MASK") => GlbAlphaMode::Mask,
        Some("BLEND") => GlbAlphaMode::Blend,
        _ => GlbAlphaMode::Opaque,
    };
    mat.alpha_cutoff = f(m.get("alphaCutoff"), 0.5);
    mat.double_sided = m
        .get("doubleSided")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    mat
}

// ---------------------------------------------------------------------------
// Percent / base64 decoding (data URIs)
// ---------------------------------------------------------------------------

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn percent_decode_str(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode(s)).into_owned()
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a GLB from JSON text and a BIN chunk padded to 4 bytes.
    fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut json_bytes = json.as_bytes().to_vec();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin.to_vec();
        while bin_bytes.len() % 4 != 0 {
            bin_bytes.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin_bytes.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin_bytes);
        out
    }

    /// One triangle with positions, normals, uv0, joints/weights and a
    /// skin of two joints with inverse bind matrices.
    #[test]
    fn full_scene_imports_skin_material_and_animation() {
        let mut bin = Vec::new();
        let push_f32 = |bin: &mut Vec<u8>, vals: &[f32]| {
            for v in vals {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        };
        // POSITION (3 verts * 3)
        push_f32(&mut bin, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        // NORMAL (3 * 3)
        for _ in 0..3 {
            push_f32(&mut bin, &[0.0, 0.0, 1.0]);
        }
        // TEXCOORD_0 (3 * 2)
        push_f32(&mut bin, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        // JOINTS_0 (3 * 4, u8) -> padded to 16 bytes per accessor region below
        let joints_start = bin.len();
        for _ in 0..3 {
            bin.extend_from_slice(&[0u8, 1, 0, 0]);
        }
        // WEIGHTS_0 (3 * 4)
        for _ in 0..3 {
            push_f32(&mut bin, &[0.75, 0.25, 0.0, 0.0]);
        }
        // indices (3 * u16)
        let idx_start = bin.len();
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        // inverse bind matrices (2 * 16)
        let ibm_start = bin.len();
        for _ in 0..2 {
            push_f32(&mut bin, &mat4_identity());
        }
        // animation input (times) and output (translations)
        let times_start = bin.len();
        push_f32(&mut bin, &[0.0, 1.0]);
        let trans_start = bin.len();
        push_f32(&mut bin, &[0.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
        // a tiny PNG-like byte payload for the embedded image
        let img_start = bin.len();
        bin.extend_from_slice(b"\x89PNG\r\n\x1a\nFAKE");

        let json = format!(
            "{{\"asset\":{{\"version\":\"2.0\"}},\"scene\":0,\
             \"scenes\":[{{\"name\":\"Main\",\"nodes\":[0]}}],\
             \"nodes\":[{{\"name\":\"Root\",\"children\":[1],\"translation\":[1,2,3]}},\
               {{\"name\":\"Bone\",\"mesh\":0,\"skin\":0,\"scale\":[2,2,2]}}],\
             \"buffers\":[{{\"byteLength\":{}}}],\
             \"bufferViews\":[\
               {{\"buffer\":0,\"byteOffset\":0,\"byteLength\":36}},\
               {{\"buffer\":0,\"byteOffset\":36,\"byteLength\":36}},\
               {{\"buffer\":0,\"byteOffset\":72,\"byteLength\":24}},\
               {{\"buffer\":0,\"byteOffset\":{joints_start},\"byteLength\":12}},\
               {{\"buffer\":0,\"byteOffset\":{},\"byteLength\":48}},\
               {{\"buffer\":0,\"byteOffset\":{idx_start},\"byteLength\":6}},\
               {{\"buffer\":0,\"byteOffset\":{ibm_start},\"byteLength\":128}},\
               {{\"buffer\":0,\"byteOffset\":{times_start},\"byteLength\":8}},\
               {{\"buffer\":0,\"byteOffset\":{trans_start},\"byteLength\":24}},\
               {{\"buffer\":0,\"byteOffset\":{img_start},\"byteLength\":12}}],\
             \"accessors\":[\
               {{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},\
               {{\"bufferView\":1,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},\
               {{\"bufferView\":2,\"componentType\":5126,\"count\":3,\"type\":\"VEC2\"}},\
               {{\"bufferView\":3,\"componentType\":5121,\"count\":3,\"type\":\"VEC4\"}},\
               {{\"bufferView\":4,\"componentType\":5126,\"count\":3,\"type\":\"VEC4\"}},\
               {{\"bufferView\":5,\"componentType\":5123,\"count\":3,\"type\":\"SCALAR\"}},\
               {{\"bufferView\":6,\"componentType\":5126,\"count\":2,\"type\":\"MAT4\"}},\
               {{\"bufferView\":7,\"componentType\":5126,\"count\":2,\"type\":\"SCALAR\"}},\
               {{\"bufferView\":8,\"componentType\":5126,\"count\":2,\"type\":\"VEC3\"}}],\
             \"meshes\":[{{\"name\":\"Tri\",\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"TEXCOORD_0\":2,\"JOINTS_0\":3,\"WEIGHTS_0\":4}},\"indices\":5,\"material\":0,\"mode\":4}}]}}],\
             \"materials\":[{{\"name\":\"Gold\",\"pbrMetallicRoughness\":{{\"baseColorFactor\":[1,0.8,0.2,1],\"metallicFactor\":0.9,\"roughnessFactor\":0.3,\"baseColorTexture\":{{\"index\":0}}}},\"alphaMode\":\"MASK\",\"alphaCutoff\":0.25,\"doubleSided\":true,\"emissiveFactor\":[0.1,0.2,0.3]}}],\
             \"textures\":[{{\"source\":0,\"sampler\":0}}],\
             \"samplers\":[{{\"magFilter\":9729,\"wrapS\":33071}}],\
             \"images\":[{{\"name\":\"Tex\",\"mimeType\":\"image/png\",\"bufferView\":9}}],\
             \"skins\":[{{\"name\":\"Arm\",\"joints\":[1],\"inverseBindMatrices\":6}}],\
             \"animations\":[{{\"name\":\"Move\",\"channels\":[{{\"sampler\":0,\"target\":{{\"node\":0,\"path\":\"translation\"}}}}],\
               \"samplers\":[{{\"input\":7,\"output\":8,\"interpolation\":\"LINEAR\"}}]}}]}}",
            bin.len(),
            joints_start + 12
        );
        let model = parse_glb_scene(&glb(&json, &bin)).unwrap();

        // Scene graph.
        assert_eq!(model.scenes[0].name, "Main");
        assert_eq!(model.scenes[0].roots, vec![0]);
        assert_eq!(model.default_scene, Some(0));
        assert_eq!(model.nodes[1].children, Vec::<usize>::new());
        assert_eq!(model.nodes[0].children, vec![1]);

        // World transforms: child inherits parent translation, own scale.
        let world = model.node_world_transforms(0);
        assert_eq!(world[0][12..15], [1.0, 2.0, 3.0]);
        assert_eq!([world[1][0], world[1][5], world[1][10]], [2.0, 2.0, 2.0]);
        assert_eq!(world[1][12..15], [1.0, 2.0, 3.0]);

        // Geometry and skin attributes.
        let prim = &model.meshes[0].primitives[0];
        assert_eq!(prim.positions.len(), 3);
        assert_eq!(prim.normals.len(), 3);
        assert_eq!(prim.uvs[1], [1.0, 0.0]);
        assert_eq!(prim.joints[0], [0, 1, 0, 0]);
        assert_eq!(prim.weights[0], [0.75, 0.25, 0.0, 0.0]);
        assert_eq!(prim.indices, vec![0, 1, 2]);
        assert_eq!(prim.bounds_max, [1.0, 1.0, 0.0]);
        assert_eq!(prim.material, Some(0));

        // Material with PBR factors, texture ref and alpha mode.
        let mat = &model.materials[0];
        assert_eq!(mat.base_color, [1.0, 0.8, 0.2, 1.0]);
        assert_eq!(mat.metallic, 0.9);
        assert_eq!(mat.roughness, 0.3);
        assert_eq!(mat.alpha_mode, GlbAlphaMode::Mask);
        assert_eq!(mat.alpha_cutoff, 0.25);
        assert!(mat.double_sided);
        assert_eq!(
            mat.base_color_texture,
            Some(GlbTextureRef {
                texture: 0,
                tex_coord: 0
            })
        );
        assert_eq!(model.textures[0].source, Some(0));
        assert_eq!(model.samplers[0].wrap_s, 33071);
        assert_eq!(model.images[0].data, b"\x89PNG\r\n\x1a\nFAKE");

        // Skin: joints and inverse bind matrices.
        assert_eq!(model.skins[0].joints, vec![1]);
        assert_eq!(model.skins[0].inverse_bind_matrices.len(), 2);
        assert_eq!(model.skins[0].inverse_bind_matrices[0], mat4_identity());

        // Animation track.
        let ch = &model.animations[0].channels[0];
        assert_eq!(ch.path, GlbAnimationPath::Translation);
        assert_eq!(ch.times, vec![0.0, 1.0]);
        assert_eq!(ch.values, vec![0.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
        assert_eq!(ch.components, 3);
    }

    #[test]
    fn sparse_accessor_overrides_base_values() {
        let mut bin = Vec::new();
        for v in [1.0f32, 1.0, 1.0, 2.0, 2.0, 2.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        let sparse_idx = bin.len();
        bin.extend_from_slice(&1u16.to_le_bytes()); // replace element 1
        let sparse_val = bin.len();
        for v in [9.0f32, 9.0, 9.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        let json = format!(
            "{{\"asset\":{{\"version\":\"2.0\"}},\"buffers\":[{{\"byteLength\":{}}}],\
             \"bufferViews\":[{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":24}},\
               {{\"buffer\":0,\"byteOffset\":{sparse_idx},\"byteLength\":2}},\
               {{\"buffer\":0,\"byteOffset\":{sparse_val},\"byteLength\":12}}],\
             \"accessors\":[{{\"bufferView\":0,\"componentType\":5126,\"count\":2,\"type\":\"VEC3\",\
               \"sparse\":{{\"count\":1,\"indices\":{{\"bufferView\":1,\"componentType\":5123}},\
               \"values\":{{\"bufferView\":2}}}}}}]}}",
            bin.len()
        );
        let bytes = glb(&json, &bin);
        let doc = Doc::from_bytes(&bytes, None).unwrap();
        let reader = AccessorReader {
            accessors: array(&doc.root, "accessors"),
            views: array(&doc.root, "bufferViews"),
            buffers: &doc.buffers,
        };
        let flat = reader.read_f32(0).unwrap();
        assert_eq!(flat, vec![1.0, 1.0, 1.0, 9.0, 9.0, 9.0]);
    }

    #[test]
    fn data_uri_buffer_and_normalized_attributes() {
        let positions: Vec<u8> = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let colors: Vec<u8> = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255];
        let mut bin = positions.clone();
        bin.extend_from_slice(&colors);
        let b64 = |data: &[u8]| -> String {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for chunk in data.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                s.push(T[(n >> 18) as usize & 63] as char);
                s.push(T[(n >> 12) as usize & 63] as char);
                if chunk.len() > 1 {
                    s.push(T[(n >> 6) as usize & 63] as char);
                } else {
                    s.push('=');
                }
                if chunk.len() > 2 {
                    s.push(T[n as usize & 63] as char);
                } else {
                    s.push('=');
                }
            }
            s
        };
        let json = format!(
            "{{\"asset\":{{\"version\":\"2.0\"}},\"buffers\":[{{\"byteLength\":{},\"uri\":\"data:application/octet-stream;base64,{}\"}}],\
             \"bufferViews\":[{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":36}},\
               {{\"buffer\":0,\"byteOffset\":36,\"byteLength\":12}}],\
             \"accessors\":[{{\"bufferView\":0,\"componentType\":5126,\"count\":3,\"type\":\"VEC3\"}},\
               {{\"bufferView\":1,\"componentType\":5121,\"normalized\":true,\"count\":3,\"type\":\"VEC4\"}}],\
             \"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"COLOR_0\":1}}}}]}}]}}",
            bin.len(),
            b64(&bin)
        );
        // Bare glTF JSON (not GLB): parse via the same entry point.
        let model = parse_glb_scene(json.as_bytes()).unwrap();
        let prim = &model.meshes[0].primitives[0];
        assert_eq!(prim.positions.len(), 3);
        assert_eq!(prim.colors[0], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(prim.colors[2], [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn unsupported_extensions_and_modes_are_rejected() {
        let json = r#"{"asset":{"version":"2.0"},"extensionsUsed":["KHR_draco_mesh_compression"],
            "meshes":[{"extensions":{"KHR_draco_mesh_compression":{}},"primitives":[{"attributes":{"POSITION":0}}]}],
            "accessors":[{"componentType":5126,"count":0,"type":"VEC3"}]}"#;
        match parse_glb_scene(json.as_bytes()) {
            Err(AssetError::UnsupportedFormat(m)) => assert!(m.contains("KHR_draco")),
            other => panic!("expected UnsupportedFormat, got {other:?}"),
        }
        let json = r#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":4}],
            "bufferViews":[{"buffer":0,"byteLength":4}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3"}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"mode":0}]}]}"#;
        let bytes = glb(json, &[0u8; 32]);
        match parse_glb_scene(&bytes) {
            Err(AssetError::UnsupportedFormat(m)) => assert!(m.contains("mode 0")),
            other => panic!("expected UnsupportedFormat, got {other:?}"),
        }
    }

    #[test]
    fn cyclic_node_graph_terminates() {
        // Node 0 -> 1 -> 0: world transform pass must not loop forever.
        let json = r#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[0]}],
            "nodes":[{"children":[1],"translation":[1,0,0]},{"children":[0],"translation":[0,1,0]}]}"#;
        let model = parse_glb_scene(json.as_bytes()).unwrap();
        let world = model.node_world_transforms(0);
        assert_eq!(world[1][12..15], [1.0, 1.0, 0.0]);
    }
}

