//! FBX import, rewritten from the format specification.
//!
//! Two front-ends produce the same node tree, one scene assembly
//! consumes it:
//!
//! - **Binary** (FBX 7000+): node records with version-dependent
//!   headers (u32 fields below 7500, u64 from 7500), typed
//!   properties and optionally zlib-compressed arrays.
//! - **ASCII** (FBX 7.x text export): line-oriented recursive
//!   parser (headers, `P:` property lines, `a:` array bodies).
//!
//! Scene assembly subset (documented, honest): geometry of every
//! `Geometry` node merged into one [`MeshData`] with normals/UVs
//! in all FBX mapping modes, Model-node TRS transforms (hierarchy
//! via `Connections`) baked into vertices, diffuse materials
//! (per-polygon assignment via `LayerElementMaterial`). Skins,
//! skeletons, animations and embedded textures are not imported.

use std::collections::HashMap;
use std::path::Path;

use crate::{AssetError, MeshData, fbx_bounds};

const MAX_DEPTH: usize = 64;
const MAX_ARRAY_BYTES: usize = 256 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Node tree (shared by the binary and ASCII front-ends)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Prop {
    Int(i64),
    Float(f64),
    Text(String),
    #[allow(dead_code)]
    Raw(Vec<u8>),
    F64s(Vec<f64>),
    I32s(Vec<i32>),
    I64s(Vec<i64>),
}

#[derive(Debug, Clone, Default)]
struct Node {
    name: String,
    props: Vec<Prop>,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    fn id(&self) -> Option<i64> {
        self.props.iter().find_map(|p| match p {
            Prop::Int(v) => Some(*v),
            _ => None,
        })
    }

    /// First text property of a child node (mapping/reference lines).
    fn child_text(&self, child_name: &str) -> Option<&str> {
        let node = self.child(child_name)?;
        node.props.iter().find_map(|p| match p {
            Prop::Text(s) => Some(s.as_str()),
            _ => None,
        })
    }

    fn f64s_of(&self, child_name: &str) -> Option<&[f64]> {
        let node = self.child(child_name)?;
        node.props.iter().find_map(|p| match p {
            Prop::F64s(v) => Some(v.as_slice()),
            _ => None,
        })
    }

    fn i64s_of(&self, child_name: &str) -> Option<Vec<i64>> {
        let node = self.child(child_name)?;
        node.props.iter().find_map(|p| match p {
            Prop::I32s(v) => Some(v.iter().map(|x| *x as i64).collect()),
            Prop::I64s(v) => Some(v.clone()),
            _ => None,
        })
    }

    /// `Properties70` lookup: values of the `P:` entry whose first
    /// text property equals `name` (binary `D`/`F` and ASCII numbers
    /// both arrive as `Prop::Float`; integer-typed values count too).
    fn prop70(&self, name: &str) -> Option<Vec<f64>> {
        let props70 = self.child("Properties70")?;
        for p in &props70.children {
            if p.name != "P" {
                continue;
            }
            let pname = p.props.iter().find_map(|x| match x {
                Prop::Text(s) => Some(s.as_str()),
                _ => None,
            });
            if pname == Some(name) {
                return Some(
                    p.props
                        .iter()
                        .filter_map(|x| match x {
                            Prop::Float(v) => Some(*v),
                            Prop::Int(v) => Some(*v as f64),
                            _ => None,
                        })
                        .collect(),
                );
            }
        }
        None
    }

    fn prop70_vec3(&self, name: &str, fallback: [f32; 3]) -> [f32; 3] {
        self.prop70(name)
            .filter(|v| v.len() >= 3)
            .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32])
            .unwrap_or(fallback)
    }
}

fn decode_err(m: &str) -> AssetError {
    AssetError::Decode(m.to_string())
}

// ---------------------------------------------------------------------------
// Binary front-end
// ---------------------------------------------------------------------------

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    wide: bool,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AssetError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| decode_err("FBX size overflow"))?;
        if end > self.buf.len() {
            return Err(decode_err("FBX data truncated"));
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, AssetError> {
        Ok(self.take(1)?[0])
    }
    fn i16(&mut self) -> Result<i16, AssetError> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, AssetError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32, AssetError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, AssetError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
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

/// One typed array property body: count, encoding, compressed
/// length, then raw or zlib-deflated element bytes.
fn read_array(r: &mut Reader<'_>, elem_size: usize) -> Result<Vec<u8>, AssetError> {
    use std::io::Read as _;
    let count = r.u32()? as usize;
    let encoding = r.u32()?;
    let compressed_len = r.u32()? as usize;
    let stored = r.take(compressed_len)?.to_vec();
    let raw_len = count
        .checked_mul(elem_size)
        .ok_or_else(|| decode_err("FBX array size overflow"))?;
    if raw_len > MAX_ARRAY_BYTES {
        return Err(decode_err("FBX array too large"));
    }
    match encoding {
        0 => {
            if stored.len() != raw_len {
                return Err(decode_err("FBX raw array length mismatch"));
            }
            Ok(stored)
        }
        1 => {
            let decoder = flate2::read::ZlibDecoder::new(&stored[..]);
            let mut out = Vec::with_capacity(raw_len);
            decoder
                .take((raw_len as u64).saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| decode_err(&format!("FBX zlib array: {e}")))?;
            if out.len() != raw_len {
                return Err(decode_err("FBX decompressed array length mismatch"));
            }
            Ok(out)
        }
        other => Err(decode_err(&format!(
            "FBX array encoding {other} unsupported"
        ))),
    }
}

fn read_prop(r: &mut Reader<'_>) -> Result<Prop, AssetError> {
    let code = r.u8()? as char;
    Ok(match code {
        'Y' => Prop::Int(r.i16()? as i64),
        'C' => Prop::Int(i64::from(r.u8()?)),
        'I' => Prop::Int(r.i32()? as i64),
        'L' => Prop::Int(r.i64()?),
        'F' => Prop::Float(r.f32()? as f64),
        'D' => Prop::Float(r.f64()?),
        'S' => {
            let len = r.u32()? as usize;
            Prop::Text(String::from_utf8_lossy(r.take(len)?).into_owned())
        }
        'R' => {
            let len = r.u32()? as usize;
            Prop::Raw(r.take(len)?.to_vec())
        }
        'f' => Prop::F64s(
            read_array(r, 4)?
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes(c.try_into().unwrap()) as f64)
                .collect(),
        ),
        'd' => Prop::F64s(
            read_array(r, 8)?
                .chunks_exact(8)
                .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
                .collect(),
        ),
        'i' => Prop::I32s(
            read_array(r, 4)?
                .chunks_exact(4)
                .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
                .collect(),
        ),
        'l' => Prop::I64s(
            read_array(r, 8)?
                .chunks_exact(8)
                .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
                .collect(),
        ),
        'b' => Prop::Raw(read_array(r, 1)?),
        other => {
            return Err(AssetError::UnsupportedFormat(format!(
                "FBX property code '{other}' unsupported"
            )));
        }
    })
}

fn read_node(r: &mut Reader<'_>, depth: usize) -> Result<Option<Node>, AssetError> {
    if depth > MAX_DEPTH {
        return Err(decode_err("FBX node nesting too deep"));
    }
    let start = r.pos;
    let (end_offset, num_props, _prop_bytes, name_len) = if r.wide {
        (
            r.u64()? as usize,
            r.u64()? as usize,
            r.u64()?,
            r.u8()? as usize,
        )
    } else {
        (
            r.u32()? as usize,
            r.u32()? as usize,
            r.u32()? as u64,
            r.u8()? as usize,
        )
    };
    if end_offset == 0 && num_props == 0 && name_len == 0 {
        return Ok(None); // null terminator record
    }
    if end_offset <= start || end_offset > r.buf.len() {
        return Err(decode_err("FBX node end offset out of range"));
    }
    let name = String::from_utf8_lossy(r.take(name_len)?).into_owned();
    let mut props = Vec::with_capacity(num_props.min(1024));
    for _ in 0..num_props {
        props.push(read_prop(r)?);
    }
    let mut children = Vec::new();
    while r.pos < end_offset {
        match read_node(r, depth + 1)? {
            Some(child) => children.push(child),
            None => break,
        }
    }
    r.pos = end_offset;
    Ok(Some(Node {
        name,
        props,
        children,
    }))
}

fn parse_binary(bytes: &[u8]) -> Result<Vec<Node>, AssetError> {
    if bytes.len() < 27 {
        return Err(decode_err("FBX binary too small"));
    }
    let version = u32::from_le_bytes(bytes[23..27].try_into().unwrap());
    if version < 7000 {
        return Err(AssetError::UnsupportedFormat(format!(
            "binary FBX version {version} unsupported (need >= 7000; export a newer binary or ASCII FBX instead)"
        )));
    }
    let mut r = Reader {
        buf: bytes,
        pos: 27,
        wide: version >= 7500,
    };
    let mut roots = Vec::new();
    while r.pos < bytes.len() {
        match read_node(&mut r, 0)? {
            Some(node) => roots.push(node),
            None => break,
        }
    }
    Ok(roots)
}

// ---------------------------------------------------------------------------
// ASCII front-end (structural, line-oriented)
// ---------------------------------------------------------------------------

struct AsciiParser {
    lines: Vec<String>,
    pos: usize,
}

fn ascii_is_array_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("a:") {
        return true;
    }
    let mut chars = t.chars();
    match chars.next() {
        Some(c) if c.is_ascii_digit() || c == '.' => true,
        Some('-') => chars.next().is_some_and(|c| c.is_ascii_digit() || c == '.'),
        _ => false,
    }
}

/// Split a header rest (`100, "Geometry::Mesh", "Mesh"`) into
/// top-level comma tokens, respecting quoted strings.
fn split_header_tokens(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in rest.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                tokens.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_header_props(rest: &str) -> Vec<Prop> {
    let mut props = Vec::new();
    for token in split_header_tokens(rest) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if token.starts_with('"') && token.ends_with('"') && token.len() >= 2 {
            props.push(Prop::Text(token[1..token.len() - 1].to_string()));
        } else if let Ok(v) = token.parse::<i64>() {
            props.push(Prop::Int(v));
        } else if let Ok(v) = token.parse::<f64>() {
            props.push(Prop::Float(v));
        }
        // Anything else (array counts like `*24`) is structural noise.
    }
    props
}

fn parse_array_numbers(line: &str, out: &mut Vec<f64>) {
    let body = line.trim().strip_prefix("a:").unwrap_or(line.trim());
    for token in body.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Ok(v) = token.parse::<f64>() {
            out.push(v);
        }
    }
}

impl AsciiParser {
    fn new(text: &str) -> Self {
        let lines = text
            .lines()
            .map(|l| l.trim_end().to_string())
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with(';')
            })
            .collect();
        Self { lines, pos: 0 }
    }

    fn peek(&self) -> Option<&str> {
        self.lines.get(self.pos).map(|s| s.as_str())
    }

    fn next(&mut self) -> Option<String> {
        let line = self.lines.get(self.pos).cloned();
        if line.is_some() {
            self.pos += 1;
        }
        line
    }

    /// Parse nodes until a closing `}` (consumed) or EOF.
    fn parse_level(&mut self) -> Vec<Node> {
        let mut nodes = Vec::new();
        while let Some(raw) = self.next() {
            let line = raw.trim();
            if line == "}" {
                return nodes;
            }
            if line == "{" {
                continue; // stray opener, handled by array lookahead below
            }
            let Some(colon) = line.find(':') else {
                continue;
            };
            let name = line[..colon].trim().to_string();
            let rest_full = &line[colon + 1..];
            let opens = rest_full.trim_end().ends_with('{');
            let rest = if opens {
                rest_full.trim_end().trim_end_matches('{')
            } else {
                rest_full
            };
            let mut node = Node {
                name: name.clone(),
                props: parse_header_props(rest),
                children: Vec::new(),
            };
            if opens {
                // Array body or nested children? Decide by first line.
                let is_array = self.peek().is_some_and(ascii_is_array_line);
                if is_array {
                    let mut values = Vec::new();
                    while let Some(l) = self.next() {
                        if l.trim() == "}" {
                            break;
                        }
                        parse_array_numbers(&l, &mut values);
                    }
                    push_array_prop(&mut node, values);
                } else {
                    node.children = self.parse_level();
                }
            } else if let Some(brace) = rest.find('{') {
                // Single-line array: `Vertices: *12 { a: 0,0,0, ... }`.
                let inner = &rest[brace + 1..];
                let inner = inner.rsplit_once('}').map_or(inner, |(i, _)| i);
                let mut values = Vec::new();
                parse_array_numbers(inner, &mut values);
                push_array_prop(&mut node, values);
            } else if self.peek().is_some_and(|l| l.trim() == "{") {
                // `Name: *N` on one line, `{` opener on the next.
                self.next();
                let mut values = Vec::new();
                while let Some(l) = self.next() {
                    if l.trim() == "}" {
                        break;
                    }
                    parse_array_numbers(&l, &mut values);
                }
                push_array_prop(&mut node, values);
            }
            nodes.push(node);
        }
        nodes
    }
}

fn push_array_prop(node: &mut Node, values: Vec<f64>) {
    const INT_NODES: &[&str] = &[
        "PolygonVertexIndex",
        "UVIndex",
        "Materials",
        "NormalsIndex",
        "NormalIndex",
    ];
    if INT_NODES.contains(&node.name.as_str()) {
        node.props
            .push(Prop::I32s(values.iter().map(|v| *v as i32).collect()));
    } else {
        node.props.push(Prop::F64s(values));
    }
}

fn parse_ascii(text: &str) -> Result<Vec<Node>, AssetError> {
    let mut parser = AsciiParser::new(text);
    let roots = parser.parse_level();
    if roots.is_empty() {
        return Err(decode_err("ASCII FBX has no nodes"));
    }
    Ok(roots)
}

// ---------------------------------------------------------------------------
// Attribute mapping + triangulation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum AttrMap<'a> {
    None,
    ByVertex,
    Direct,
    Indexed(&'a [i64]),
}

impl AttrMap<'_> {
    fn resolve(self, vertex: u32, ordinal: u32) -> u32 {
        match self {
            Self::None => u32::MAX,
            Self::ByVertex => vertex,
            Self::Direct => ordinal,
            Self::Indexed(ix) => ix.get(ordinal as usize).map_or(u32::MAX, |v| *v as u32),
        }
    }
}

fn resolve_attr_map<'a>(
    mapping: Option<&str>,
    reference: Option<&str>,
    array_len: usize,
    positions_len: usize,
    total_poly_vertices: usize,
    index_array: Option<&'a [i64]>,
) -> AttrMap<'a> {
    let indexed_ok = |ix: &[i64]| ix.iter().all(|v| *v >= 0 && (*v as usize) < array_len);
    match (mapping, reference) {
        (Some("ByPolygonVertex"), Some("IndexToDirect")) => {
            if let Some(ix) = index_array.filter(|ix| indexed_ok(ix)) {
                return AttrMap::Indexed(ix);
            }
            if array_len >= total_poly_vertices && total_poly_vertices > 0 {
                return AttrMap::Direct;
            }
        }
        (Some("ByPolygonVertex"), _)
            if array_len >= total_poly_vertices && total_poly_vertices > 0 =>
        {
            return AttrMap::Direct;
        }
        (Some("ByVertex"), _) if array_len == positions_len && positions_len > 0 => {
            return AttrMap::ByVertex;
        }
        _ => {}
    }
    if array_len == positions_len && positions_len > 0 {
        AttrMap::ByVertex
    } else if total_poly_vertices > 0 && array_len >= total_poly_vertices {
        AttrMap::Direct
    } else {
        AttrMap::None
    }
}

#[derive(Clone, Copy)]
enum MatMap<'a> {
    None,
    AllSame(i64),
    ByPolygon(&'a [i64]),
}

fn triangulate(
    indices: &[i64],
    normal_map: AttrMap<'_>,
    uv_map: AttrMap<'_>,
    mat_map: MatMap<'_>,
    corners: &mut Vec<[u32; 3]>,
    corner_materials: &mut Vec<u32>,
) -> Result<(), AssetError> {
    // (vertex index, polygon-vertex ordinal) per polygon vertex.
    let mut polygon: Vec<(u32, u32)> = Vec::new();
    let mut ordinal: u32 = 0;
    let mut polygon_index: usize = 0;
    let emit = |poly: &[(u32, u32)],
                corners: &mut Vec<[u32; 3]>,
                corner_materials: &mut Vec<u32>,
                polygon_index: usize| {
        if poly.len() < 3 {
            return;
        }
        let material = match mat_map {
            MatMap::None => 0,
            MatMap::AllSame(i) => i,
            MatMap::ByPolygon(ix) => ix.get(polygon_index).copied().unwrap_or(0),
        };
        let corner = |entry: (u32, u32)| -> [u32; 3] {
            [
                entry.0,
                uv_map.resolve(entry.0, entry.1),
                normal_map.resolve(entry.0, entry.1),
            ]
        };
        for i in 1..poly.len() - 1 {
            corners.push(corner(poly[0]));
            corner_materials.push(material as u32);
            corners.push(corner(poly[i]));
            corner_materials.push(material as u32);
            corners.push(corner(poly[i + 1]));
            corner_materials.push(material as u32);
        }
    };
    for &raw in indices {
        if raw < 0 {
            // FBX negative index: bitwise NOT = last vertex of polygon.
            polygon.push(((!raw) as u32, ordinal));
            emit(&polygon, corners, corner_materials, polygon_index);
            polygon_index += 1;
            polygon.clear();
        } else {
            polygon.push((raw as u32, ordinal));
        }
        ordinal = ordinal.saturating_add(1);
    }
    if !polygon.is_empty() {
        return Err(decode_err("FBX polygon indices end mid-polygon"));
    }
    Ok(())
}

fn geometry_to_mesh(geometry: &Node) -> Result<MeshData, AssetError> {
    let vertices = geometry
        .f64s_of("Vertices")
        .ok_or_else(|| decode_err("FBX Geometry without Vertices array"))?;
    let indices = geometry
        .i64s_of("PolygonVertexIndex")
        .ok_or_else(|| decode_err("FBX Geometry without PolygonVertexIndex"))?;
    let positions: Vec<[f32; 3]> = vertices
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();

    let normal_layer = geometry.child("LayerElementNormal");
    let normals3: Vec<[f32; 3]> = normal_layer
        .and_then(|l| l.f64s_of("Normals"))
        .unwrap_or(&[])
        .chunks_exact(3)
        .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
        .collect();
    let normal_index = normal_layer.and_then(|l| {
        l.i64s_of("NormalsIndex")
            .or_else(|| l.i64s_of("NormalIndex"))
    });
    let normal_map = resolve_attr_map(
        normal_layer.and_then(|l| l.child_text("MappingInformationType")),
        normal_layer.and_then(|l| l.child_text("ReferenceInformationType")),
        normals3.len(),
        positions.len(),
        indices.len(),
        normal_index.as_deref(),
    );

    let uv_layer = geometry.child("LayerElementUV");
    let uvs: Vec<[f32; 2]> = uv_layer
        .and_then(|l| l.f64s_of("UV"))
        .unwrap_or(&[])
        .chunks_exact(2)
        .map(|c| [c[0] as f32, c[1] as f32])
        .collect();
    let uv_index = uv_layer.and_then(|l| l.i64s_of("UVIndex"));
    let uv_map = resolve_attr_map(
        uv_layer.and_then(|l| l.child_text("MappingInformationType")),
        uv_layer.and_then(|l| l.child_text("ReferenceInformationType")),
        uvs.len(),
        positions.len(),
        indices.len(),
        uv_index.as_deref(),
    );

    let mat_layer = geometry.child("LayerElementMaterial");
    let mat_assignment: Vec<i64> = mat_layer
        .and_then(|l| l.i64s_of("Materials"))
        .unwrap_or_default();
    let mat_mapping = mat_layer.and_then(|l| l.child_text("MappingInformationType"));
    let mat_map = match mat_mapping {
        Some("AllSame") => mat_assignment
            .first()
            .map_or(MatMap::None, |i| MatMap::AllSame(*i)),
        Some("ByPolygon") => MatMap::ByPolygon(&mat_assignment),
        _ => MatMap::None,
    };

    let mut corners = Vec::new();
    let mut corner_materials = Vec::new();
    triangulate(
        &indices,
        normal_map,
        uv_map,
        mat_map,
        &mut corners,
        &mut corner_materials,
    )?;
    let (bounds_min, bounds_max) = fbx_bounds(&positions);
    Ok(MeshData {
        positions,
        uvs,
        normals: normals3,
        corners,
        diffuse: [1.0, 1.0, 1.0, 1.0],
        materials: vec![[1.0, 1.0, 1.0, 1.0]],
        corner_materials,
        bounds_min,
        bounds_max,
    })
}

// ---------------------------------------------------------------------------
// Scene assembly: objects, connections, transforms, materials
// ---------------------------------------------------------------------------

struct Connection {
    kind: String,
    child: i64,
    parent: i64,
}

fn collect_objects(roots: &[Node]) -> HashMap<i64, &Node> {
    let mut map = HashMap::new();
    for root in roots {
        if root.name == "Objects" {
            for child in &root.children {
                if let Some(id) = child.id() {
                    map.insert(id, child);
                }
            }
        }
    }
    map
}

fn collect_connections(roots: &[Node]) -> Vec<Connection> {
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
                Prop::Text(s) => Some(s.clone()),
                _ => None,
            });
            let mut ids = c.props.iter().filter_map(|p| match p {
                Prop::Int(v) => Some(*v),
                _ => None,
            });
            if let (Some(kind), Some(child), Some(parent)) = (kind, ids.next(), ids.next()) {
                out.push(Connection {
                    kind,
                    child,
                    parent,
                });
            }
        }
    }
    out
}

fn collect_geometries<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
    if node.name == "Geometry" {
        out.push(node);
    }
    for child in &node.children {
        collect_geometries(child, out);
    }
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn euler_xyz_quat(e: [f32; 3]) -> [f32; 4] {
    let (hx, hy, hz) = (
        e[0].to_radians() * 0.5,
        e[1].to_radians() * 0.5,
        e[2].to_radians() * 0.5,
    );
    let qx = [hx.sin(), 0.0, 0.0, hx.cos()];
    let qy = [0.0, hy.sin(), 0.0, hy.cos()];
    let qz = [0.0, 0.0, hz.sin(), hz.cos()];
    quat_mul(quat_mul(qz, qy), qx)
}

fn model_local_matrix(model: &Node) -> [f32; 16] {
    let t = model.prop70_vec3("Lcl Translation", [0.0, 0.0, 0.0]);
    let r = model.prop70_vec3("Lcl Rotation", [0.0, 0.0, 0.0]);
    let s = model.prop70_vec3("Lcl Scaling", [1.0, 1.0, 1.0]);
    crate::gltf::mat4_trs(t, euler_xyz_quat(r), s)
}

fn world_matrix(geom_id: i64, objects: &HashMap<i64, &Node>, conns: &[Connection]) -> [f32; 16] {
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
    let mut world = crate::gltf::mat4_identity();
    for mid in chain.iter().rev() {
        world = crate::gltf::mat4_mul(world, model_local_matrix(objects[mid]));
    }
    world
}

fn apply_matrix(mesh: &mut MeshData, m: [f32; 16]) {
    for p in &mut mesh.positions {
        let [x, y, z] = *p;
        *p = [
            m[0] * x + m[4] * y + m[8] * z + m[12],
            m[1] * x + m[5] * y + m[9] * z + m[13],
            m[2] * x + m[6] * y + m[10] * z + m[14],
        ];
    }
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

fn material_diffuse(mat: &Node) -> [f32; 4] {
    let rgb = mat.prop70("Diffuse").or_else(|| mat.prop70("DiffuseColor"));
    let alpha = mat
        .prop70("Opacity")
        .and_then(|v| v.first().copied())
        .unwrap_or(1.0);
    match rgb {
        Some(v) if v.len() >= 3 => [v[0] as f32, v[1] as f32, v[2] as f32, alpha as f32],
        _ => [1.0, 1.0, 1.0, 1.0],
    }
}

/// Materials connected to a geometry (OO connections, in document
/// order). Falls back to a single opaque-white material.
fn geometry_materials(
    geom_id: i64,
    objects: &HashMap<i64, &Node>,
    conns: &[Connection],
) -> Vec<[f32; 4]> {
    let mut mats = Vec::new();
    for c in conns {
        if c.kind == "OO" && c.parent == geom_id {
            if let Some(node) = objects.get(&c.child) {
                if node.name == "Material" {
                    mats.push(material_diffuse(node));
                }
            }
        }
    }
    if mats.is_empty() {
        mats.push([1.0, 1.0, 1.0, 1.0]);
    }
    mats
}

fn assemble(roots: &[Node]) -> Result<MeshData, AssetError> {
    let mut geometries: Vec<&Node> = Vec::new();
    for root in roots {
        collect_geometries(root, &mut geometries);
    }
    if geometries.is_empty() {
        return Err(decode_err("FBX has no Geometry nodes"));
    }
    let objects = collect_objects(roots);
    let conns = collect_connections(roots);

    let mut merged = MeshData {
        positions: Vec::new(),
        uvs: Vec::new(),
        normals: Vec::new(),
        corners: Vec::new(),
        diffuse: [1.0, 1.0, 1.0, 1.0],
        materials: Vec::new(),
        corner_materials: Vec::new(),
        bounds_min: [0.0; 3],
        bounds_max: [0.0; 3],
    };
    for geometry in geometries {
        let mut mesh = geometry_to_mesh(geometry)?;
        let geom_materials = match geometry.id() {
            Some(geom_id) => {
                let world = world_matrix(geom_id, &objects, &conns);
                if world != crate::gltf::mat4_identity() {
                    apply_matrix(&mut mesh, world);
                }
                geometry_materials(geom_id, &objects, &conns)
            }
            None => vec![[1.0, 1.0, 1.0, 1.0]],
        };
        let v_offset = merged.positions.len() as u32;
        let n_offset = merged.normals.len() as u32;
        let uv_offset = merged.uvs.len() as u32;
        let mat_base = merged.materials.len() as u32;
        for cm in &mut mesh.corner_materials {
            let local = (*cm as usize).min(geom_materials.len().saturating_sub(1));
            *cm = mat_base + local as u32;
        }
        for corner in &mesh.corners {
            merged.corners.push([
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
        merged
            .corner_materials
            .extend_from_slice(&mesh.corner_materials);
        merged.positions.extend_from_slice(&mesh.positions);
        merged.normals.extend_from_slice(&mesh.normals);
        merged.uvs.extend_from_slice(&mesh.uvs);
        merged.materials.extend_from_slice(&geom_materials);
    }
    if let Some(first) = merged.materials.first() {
        merged.diffuse = *first;
    }
    let (bounds_min, bounds_max) = fbx_bounds(&merged.positions);
    merged.bounds_min = bounds_min;
    merged.bounds_max = bounds_max;
    Ok(merged)
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse an FBX mesh: binary (v7000+; 32-bit node headers below
/// 7500, 64-bit from 7500) or ASCII FBX text. See the module docs
/// for the imported subset (geometry, transforms, diffuse
/// materials; no skins/animations/textures).
pub fn parse_fbx(bytes: &[u8]) -> Result<MeshData, AssetError> {
    let roots = if bytes.starts_with(b"Kaydara FBX Binary") {
        parse_binary(bytes)?
    } else {
        let text = String::from_utf8_lossy(bytes);
        parse_ascii(&text)?
    };
    assemble(&roots)
}

pub fn import_fbx(path: &Path) -> Result<MeshData, AssetError> {
    let bytes = std::fs::read(path).map_err(crate::io_err)?;
    parse_fbx(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_transform_material_and_multi_material() {
        // Model TRS + two materials assigned per polygon.
        let text = "\
Objects: {\n\
Model: 100, \"Model::Quad\", \"Mesh\" {\n\
Properties70: {\n\
P: \"Lcl Translation\", \"Lcl Translation\", \"\", \"A\", 10, 0, 0\n\
P: \"Lcl Scaling\", \"Lcl Scaling\", \"\", \"A\", 2, 2, 2\n\
}\n\
}\n\
Geometry: 200, \"Geometry::Mesh\", \"Mesh\" {\n\
Vertices: *8 { a: 0,0,0, 1,0,0, 1,1,0, 0,1,0 }\n\
PolygonVertexIndex: *8 { a: 0,1,2,-4, 0,3,2,-4 }\n\
LayerElementMaterial: 0 {\n\
Materials: *2 { a: 0, 1 }\n\
MappingInformationType: \"ByPolygon\"\n\
ReferenceInformationType: \"IndexToDirect\"\n\
}\n\
}\n\
Material: 300, \"Material::Red\", \"\" {\n\
Properties70: {\n\
P: \"Diffuse\", \"DiffuseColor\", \"\", \"A\", 1, 0, 0\n\
}\n\
}\n\
Material: 301, \"Material::Blue\", \"\" {\n\
Properties70: {\n\
P: \"Diffuse\", \"DiffuseColor\", \"\", \"A\", 0, 0, 1\n\
}\n\
}\n\
}\n\
Connections: {\n\
C: \"OO\", 200, 100\n\
C: \"OO\", 300, 200\n\
C: \"OO\", 301, 200\n\
C: \"OO\", 100, 0\n\
}\n";
        let mesh = parse_fbx(text.as_bytes()).unwrap();
        assert_eq!(mesh.positions[1], [12.0, 0.0, 0.0]);
        assert_eq!(
            mesh.materials,
            vec![[1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]]
        );
        assert_eq!(mesh.diffuse, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(mesh.corner_materials.len(), mesh.corners.len());
        assert!(mesh.corner_materials[..6].iter().all(|m| *m == 0));
        assert!(mesh.corner_materials[6..].iter().all(|m| *m == 1));
    }

    #[test]
    fn binary_zlib_compressed_vertices_7400() {
        use std::io::Write as _;

        // Минимальный 32-битный (7400) билдер для одного Geometry.
        #[derive(Clone)]
        struct Spec {
            name: &'static str,
            props: Vec<u8>,
            nprops: usize,
            children: Vec<Spec>,
        }
        fn spec_size(spec: &Spec) -> usize {
            13 + spec.name.len()
                + spec.props.len()
                + spec.children.iter().map(spec_size).sum::<usize>()
                + 13
        }
        fn emit(spec: &Spec, out: &mut Vec<u8>) {
            let start = out.len();
            out.extend_from_slice(&((start + spec_size(spec)) as u32).to_le_bytes());
            out.extend_from_slice(&(spec.nprops as u32).to_le_bytes());
            out.extend_from_slice(&(spec.props.len() as u32).to_le_bytes());
            out.push(spec.name.len() as u8);
            out.extend_from_slice(spec.name.as_bytes());
            out.extend_from_slice(&spec.props);
            for child in &spec.children {
                emit(child, out);
            }
            out.extend_from_slice(&[0u8; 13]);
        }
        fn f64_array(values: &[f64], compress: bool) -> Vec<u8> {
            let mut raw = Vec::new();
            for x in values {
                raw.extend_from_slice(&x.to_le_bytes());
            }
            let (encoding, stored) = if compress {
                let mut enc =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(&raw).unwrap();
                (1u32, enc.finish().unwrap())
            } else {
                (0u32, raw)
            };
            let mut out = vec![b'd'];
            out.extend_from_slice(&(values.len() as u32).to_le_bytes());
            out.extend_from_slice(&encoding.to_le_bytes());
            out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
            out.extend_from_slice(&stored);
            out
        }
        fn i32_array(values: &[i32]) -> Vec<u8> {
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
        let leaf = |name: &'static str, props: Vec<u8>| Spec {
            name,
            props,
            nprops: 1,
            children: vec![],
        };
        let geometry = Spec {
            name: "Geometry",
            props: vec![],
            nprops: 0,
            children: vec![
                leaf(
                    "Vertices",
                    f64_array(
                        &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0],
                        true,
                    ),
                ),
                leaf("PolygonVertexIndex", i32_array(&[0, 1, 2, -4])),
            ],
        };
        let objects = Spec {
            name: "Objects",
            props: vec![],
            nprops: 0,
            children: vec![geometry],
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Kaydara FBX Binary  \x00\x1a\x00");
        bytes.extend_from_slice(&7400u32.to_le_bytes());
        emit(&objects, &mut bytes);
        let mesh = parse_fbx(&bytes).unwrap();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.positions[2], [1.0, 1.0, 0.0]);
        assert_eq!(mesh.corners.len(), 6);
    }
}
