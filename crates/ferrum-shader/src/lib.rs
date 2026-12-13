//! Shader system (Level 1): source preprocessing with `#include`,
//! permutation handling, content-addressed compilation cache and
//! constant-buffer reflection.
//!
//! This crate is backend-agnostic and CPU-only: it produces the final
//! source text + defines handed to the platform compiler (D3DCompile on
//! DX12, MSL on Metal) and describes the reflected interface the CPU
//! side must upload. Actual bytecode compilation stays with the backend.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Source and includes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderError {
    pub message: String,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
}

impl ShaderError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            file: None,
            line: None,
        }
    }

    fn at(file: &Path, line: usize, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            file: Some(file.to_path_buf()),
            line: Some(line),
        }
    }
}

impl std::fmt::Display for ShaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => write!(f, "{}:{}: {}", file.display(), line, self.message),
            (Some(file), None) => write!(f, "{}: {}", file.display(), self.message),
            _ => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for ShaderError {}

/// Resolved shader source: expanded text plus the files it came from
/// (dependency tracking for hot reload and cache invalidation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderSource {
    pub text: String,
    pub dependencies: Vec<PathBuf>,
}

/// Expand `#include "path"` directives recursively, guarding against
/// cycles and duplicate inclusion (each file included once, like
/// `#pragma once`). Includes are resolved relative to the including
/// file, then against `search_dirs`. `#include <path>` searches only
/// the search dirs. Other lines pass through unchanged, keeping line
/// correspondence useful for compiler errors.
pub fn expand_includes(path: &Path, search_dirs: &[PathBuf]) -> Result<ShaderSource, ShaderError> {
    let mut deps = Vec::new();
    let mut included: BTreeSet<PathBuf> = BTreeSet::new();
    let mut stack: Vec<PathBuf> = Vec::new();
    let text = expand_file(path, search_dirs, &mut included, &mut stack, &mut deps)?;
    Ok(ShaderSource {
        text,
        dependencies: deps,
    })
}

/// Nesting cap: a long include chain (a -> b -> c -> ...) is legal but
/// recursive, so it must not overflow the stack.
const MAX_INCLUDE_DEPTH: usize = 64;

fn expand_file(
    path: &Path,
    search_dirs: &[PathBuf],
    included: &mut BTreeSet<PathBuf>,
    stack: &mut Vec<PathBuf>,
    deps: &mut Vec<PathBuf>,
) -> Result<String, ShaderError> {
    if stack.len() >= MAX_INCLUDE_DEPTH {
        return Err(ShaderError::new(format!(
            "include nesting deeper than {MAX_INCLUDE_DEPTH} at {}",
            path.display()
        )));
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&canonical) {
        return Err(ShaderError::new(format!(
            "include cycle: {} -> {}",
            stack
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" -> "),
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| ShaderError::new(format!("cannot read {}: {e}", path.display())))?;
    stack.push(canonical);
    let mut out = String::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let include = trimmed
            .strip_prefix("#include")
            .map(str::trim)
            .filter(|rest| rest.starts_with('"') || rest.starts_with('<'));
        let Some(rest) = include else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        let (name, quoted) = if let Some(r) = rest.strip_prefix('"') {
            match r.find('"') {
                Some(end) => (&r[..end], true),
                None => {
                    return Err(ShaderError::at(path, idx + 1, "unterminated include"));
                }
            }
        } else {
            let r = rest.trim_start_matches('<');
            match r.find('>') {
                Some(end) => (&r[..end], false),
                None => {
                    return Err(ShaderError::at(path, idx + 1, "unterminated include"));
                }
            }
        };
        let mut candidates: Vec<PathBuf> = Vec::new();
        if quoted {
            if let Some(dir) = path.parent() {
                candidates.push(dir.join(name));
            }
        }
        for dir in search_dirs {
            candidates.push(dir.join(name));
        }
        let Some(resolved) = candidates.iter().find(|c| c.is_file()) else {
            return Err(ShaderError::at(
                path,
                idx + 1,
                format!("include not found: {name}"),
            ));
        };
        let key = resolved.canonicalize().unwrap_or_else(|_| resolved.clone());
        if included.insert(key) {
            deps.push(resolved.clone());
            let nested = expand_file(resolved, search_dirs, included, stack, deps)?;
            out.push_str(&nested);
        } else {
            out.push_str(&format!("// include {name} (already included)\n"));
        }
    }
    stack.pop();
    Ok(out)
}

// ---------------------------------------------------------------------------
// Defines and permutations
// ---------------------------------------------------------------------------

/// Preprocessor environment: `#define` values injected at the top and
/// `#if NAME` / `#ifndef NAME` blocks resolved in the source.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DefineSet {
    pub values: BTreeMap<String, String>,
}

impl DefineSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.values.insert(name.into(), value.into());
        self
    }

    pub fn is_set(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    /// Stable key for caching (sorted by construction).
    pub fn key(&self) -> String {
        self.values
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Prepend `#define` lines for the compiler.
    pub fn preamble(&self) -> String {
        let mut out = String::new();
        for (k, v) in &self.values {
            if v.is_empty() {
                out.push_str(&format!("#define {k}\n"));
            } else {
                out.push_str(&format!("#define {k} {v}\n"));
            }
        }
        out
    }
}

/// Strip `#if NAME` / `#ifdef NAME` / `#ifndef NAME` blocks that the
/// define set disables (only the simple `#if NAME` form is resolved;
/// complex expressions are left to the platform compiler).
pub fn apply_conditionals(text: &str, defines: &DefineSet) -> String {
    let mut out = String::new();
    // Stack of (enabled, saw_else).
    let mut stack: Vec<(bool, bool)> = Vec::new();
    let active = |stack: &Vec<(bool, bool)>| stack.iter().all(|(e, _)| *e);
    for line in text.lines() {
        let t = line.trim();
        if let Some(name) = t.strip_prefix("#ifdef ") {
            stack.push((defines.is_set(name.trim()), false));
            continue;
        }
        if let Some(name) = t.strip_prefix("#ifndef ") {
            stack.push((!defines.is_set(name.trim()), false));
            continue;
        }
        if let Some(name) = t.strip_prefix("#if ") {
            let name = name.trim();
            // Only plain identifiers are evaluated here.
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                stack.push((defines.is_set(name), false));
                continue;
            }
            // Unknown expression: keep the block (compiler decides).
            stack.push((true, false));
            continue;
        }
        if t == "#else" {
            if let Some(top) = stack.last_mut() {
                if !top.1 {
                    top.0 = !top.0;
                    top.1 = true;
                }
            }
            continue;
        }
        if t == "#endif" {
            stack.pop();
            continue;
        }
        if active(&stack) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Reflection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    Float,
    Float2,
    Float3,
    Float4,
    Int,
    Int2,
    Int3,
    Int4,
    Uint,
    Uint4,
    Float4x4,
    Float3x3,
}

impl ScalarType {
    pub fn size(self) -> u32 {
        match self {
            Self::Float | Self::Int | Self::Uint => 4,
            Self::Float2 | Self::Int2 => 8,
            Self::Float3 | Self::Int3 => 12,
            Self::Float4 | Self::Int4 | Self::Uint4 => 16,
            Self::Float3x3 => 48, // 3 rows padded to float4
            Self::Float4x4 => 64,
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "float" => Self::Float,
            "float2" => Self::Float2,
            "float3" => Self::Float3,
            "float4" => Self::Float4,
            "int" => Self::Int,
            "int2" => Self::Int2,
            "int3" => Self::Int3,
            "int4" => Self::Int4,
            "uint" => Self::Uint,
            "uint4" => Self::Uint4,
            "float4x4" => Self::Float4x4,
            "float3x3" => Self::Float3x3,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: ScalarType,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantBuffer {
    pub name: String,
    pub size: u32,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reflection {
    pub constant_buffers: Vec<ConstantBuffer>,
    /// Texture/sampler register bindings (`Texture2D name : register(t0)`).
    pub resources: Vec<(String, String)>,
}

/// Minimal HLSL reflection: parse `cbuffer Name : register(bN)` blocks
/// with scalar/vector/matrix fields using HLSL packing rules (each
/// field aligned to its component size, vectors never straddle a
/// 16-byte boundary, matrices align to 16).
pub fn reflect_hlsl(src: &str) -> Reflection {
    let mut out = Reflection::default();
    let mut current: Option<(String, Vec<Field>, u32)> = None;
    for raw in src.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if let Some(rest) = line.strip_prefix("cbuffer ") {
            let name = rest
                .split(':')
                .next()
                .unwrap_or(rest)
                .split_whitespace()
                .next()
                .unwrap_or("cbuffer")
                .to_string();
            current = Some((name, Vec::new(), 0));
            continue;
        }
        if line.starts_with('}') {
            if let Some((name, fields, size)) = current.take() {
                out.constant_buffers.push(ConstantBuffer {
                    name,
                    size: size.max(16),
                    fields,
                });
            }
            continue;
        }
        if let Some((_, fields, size)) = current.as_mut() {
            if line.starts_with('{') || line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(ty), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            let Some(ty) = ScalarType::parse(ty) else {
                continue;
            };
            let field_name = name.trim_end_matches(';').split(':').next().unwrap_or(name);
            // HLSL packing: scalars/vectors align to their component
            // (4 bytes) but a vector must not straddle a 16-byte
            // register boundary; matrices align to a 16-byte row.
            let mut offset = *size;
            match ty {
                ScalarType::Float4x4 | ScalarType::Float3x3 => {
                    offset = offset.div_ceil(16) * 16;
                }
                _ => {
                    if offset % 16 + ty.size() > 16 {
                        offset = (offset / 16 + 1) * 16;
                    }
                }
            }
            fields.push(Field {
                name: field_name.to_string(),
                ty,
                offset,
            });
            *size = offset + ty.size();
        } else {
            // Track texture/sampler registrations outside cbuffers.
            if let Some(reg) = line.split("register(").nth(1) {
                let reg = reg.trim_end_matches([')', ';']).trim();
                let name = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("resource")
                    .split(':')
                    .next()
                    .unwrap_or("resource")
                    .to_string();
                out.resources.push((name, reg.to_string()));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Compilation cache
// ---------------------------------------------------------------------------

/// Content-addressed cache of compiled shader artifacts. The key folds
/// the expanded source, the define set and the compiler target, so any
/// change (source, include, define, backend) misses the cache.
#[derive(Debug, Default)]
pub struct ShaderCache {
    entries: HashMap<String, Vec<u8>>,
    hits: u64,
    misses: u64,
}

impl ShaderCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(source: &ShaderSource, defines: &DefineSet, target: &str) -> String {
        // FNV-1a 64 over the source text + defines + target.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |bytes: &[u8]| {
            for b in bytes {
                hash ^= *b as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(source.text.as_bytes());
        mix(b"//defines//");
        mix(defines.key().as_bytes());
        mix(b"//target//");
        mix(target.as_bytes());
        // splitmix64 finalizer
        let mut z = hash.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        format!("{:016x}", z ^ (z >> 31))
    }

    /// Get a cached artifact or compile it with `compile`.
    pub fn get_or_compile(
        &mut self,
        source: &ShaderSource,
        defines: &DefineSet,
        target: &str,
        compile: impl FnOnce(&str) -> Result<Vec<u8>, ShaderError>,
    ) -> Result<Vec<u8>, ShaderError> {
        let key = Self::key(source, defines, target);
        if let Some(bytes) = self.entries.get(&key) {
            self.hits += 1;
            return Ok(bytes.clone());
        }
        self.misses += 1;
        let full = format!("{}{}", defines.preamble(), source.text);
        let bytes = compile(&full)?;
        self.entries.insert(key, bytes.clone());
        Ok(bytes)
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Shader library
// ---------------------------------------------------------------------------

/// A shader program definition: entry points, stage targets and the
/// file it lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderProgram {
    pub name: String,
    pub path: PathBuf,
    pub vertex_entry: String,
    pub fragment_entry: String,
    /// e.g. "vs_5_0"/"ps_5_0" (DX) or "metal-msl" for the Metal backend.
    pub vertex_target: String,
    pub fragment_target: String,
}

impl ShaderProgram {
    pub fn new(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            vertex_entry: "VSMain".into(),
            fragment_entry: "PSMain".into(),
            vertex_target: "vs_5_0".into(),
            fragment_target: "ps_5_0".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferrum-shader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn includes_expand_recursively_and_dedupe() {
        let dir = temp_dir("inc");
        std::fs::write(dir.join("common.hlsl"), "float4 tint;\n").unwrap();
        std::fs::write(
            dir.join("lib.hlsl"),
            "#include \"common.hlsl\"\nfloat4 helper() { return tint; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("main.hlsl"),
            "#include \"common.hlsl\"\n#include \"lib.hlsl\"\nfloat4 VSMain() { return helper(); }\n",
        )
        .unwrap();
        let src = expand_includes(&dir.join("main.hlsl"), &[]).unwrap();
        // common.hlsl appears exactly once.
        assert_eq!(src.text.matches("float4 tint;").count(), 1, "{}", src.text);
        assert!(src.text.contains("already included"), "{}", src.text);
        assert!(src.text.contains("helper()"));
        assert_eq!(src.dependencies.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_cycle_and_missing_include_are_errors() {
        let dir = temp_dir("cycle");
        std::fs::write(dir.join("a.hlsl"), "#include \"b.hlsl\"\n").unwrap();
        std::fs::write(dir.join("b.hlsl"), "#include \"a.hlsl\"\n").unwrap();
        let err = expand_includes(&dir.join("a.hlsl"), &[]).unwrap_err();
        assert!(err.message.contains("cycle"), "{err}");
        std::fs::write(dir.join("c.hlsl"), "#include \"nope.hlsl\"\n").unwrap();
        let err = expand_includes(&dir.join("c.hlsl"), &[]).unwrap_err();
        assert!(err.message.contains("not found"), "{err}");
        assert_eq!(err.line, Some(1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_depth_is_capped() {
        let dir = temp_dir("depth");
        // A chain longer than the cap: f0 includes f1 includes f2 ...
        let n = MAX_INCLUDE_DEPTH + 5;
        for i in 0..n {
            let body = if i + 1 < n {
                format!("#include \"f{}.hlsl\"\n", i + 1)
            } else {
                "// end\n".to_string()
            };
            std::fs::write(dir.join(format!("f{i}.hlsl")), body).unwrap();
        }
        let err = expand_includes(&dir.join("f0.hlsl"), &[]).unwrap_err();
        assert!(err.message.contains("nesting"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn include_search_dirs_used_for_angle_includes() {
        let dir = temp_dir("search");
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("shared.hlsl"), "// shared\n").unwrap();
        std::fs::write(dir.join("m.hlsl"), "#include <shared.hlsl>\n").unwrap();
        let src = expand_includes(&dir.join("m.hlsl"), &[lib]).unwrap();
        assert!(src.text.contains("// shared"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn conditionals_resolve_simple_defines() {
        let text =
            "#if A\nint a;\n#endif\n#ifndef B\nint not_b;\n#endif\n#else_ignore\nint always;\n";
        let defines = DefineSet::new().set("A", "1");
        let out = apply_conditionals(text, &defines);
        assert!(out.contains("int a;"));
        assert!(out.contains("int not_b;"));
        assert!(out.contains("int always;"));
        let none = apply_conditionals(text, &DefineSet::new());
        assert!(!none.contains("int a;"));
        assert!(none.contains("int not_b;"));
        // #else flips the branch.
        let text = "#ifdef X\nint x;\n#else\nint no_x;\n#endif\n";
        let out = apply_conditionals(text, &DefineSet::new());
        assert!(!out.contains("int x;"));
        assert!(out.contains("int no_x;"));
    }

    #[test]
    fn define_set_preamble_and_key() {
        let d = DefineSet::new().set("HAS_NORMAL", "1").set("DEBUG", "");
        assert_eq!(d.preamble(), "#define DEBUG\n#define HAS_NORMAL 1\n");
        assert_eq!(d.key(), "DEBUG=;HAS_NORMAL=1");
        assert!(d.is_set("DEBUG"));
        assert!(!d.is_set("OTHER"));
    }

    #[test]
    fn reflects_cbuffer_layout_with_hlsl_packing() {
        let src = r#"
cbuffer Frame : register(b0)
{
    float4x4 view_proj;
    float3 camera_pos;
    float time;
    float2 resolution;
    float4 tint;
};

Texture2D albedo : register(t0);
SamplerState samp : register(s0);
"#;
        let r = reflect_hlsl(src);
        assert_eq!(r.constant_buffers.len(), 1);
        let cb = &r.constant_buffers[0];
        assert_eq!(cb.name, "Frame");
        assert_eq!(cb.fields[0].name, "view_proj");
        assert_eq!(cb.fields[0].offset, 0);
        // float3 at offset 64; the following float fits in the same register.
        assert_eq!(cb.fields[1].offset, 64);
        assert_eq!(cb.fields[2].offset, 76);
        // float2 aligns to 8: 80 is already aligned.
        assert_eq!(cb.fields[3].offset, 80);
        // float4 aligns to 16 -> 96.
        assert_eq!(cb.fields[4].offset, 96);
        assert_eq!(cb.size, 112);
        assert_eq!(
            r.resources,
            vec![
                ("albedo".to_string(), "t0".to_string()),
                ("samp".to_string(), "s0".to_string())
            ]
        );
    }

    #[test]
    fn cache_hits_on_identical_input_and_misses_on_change() {
        let src = ShaderSource {
            text: "float4 main() { return 0; }".into(),
            dependencies: vec![],
        };
        let defines = DefineSet::new().set("DEBUG", "1");
        let mut cache = ShaderCache::new();
        let mut compiles = 0;
        let compile = |s: &str| {
            compiles += 1;
            Ok(s.as_bytes().to_vec())
        };
        let a = cache
            .get_or_compile(&src, &defines, "ps_5_0", compile)
            .unwrap();
        let b = cache
            .get_or_compile(&src, &defines, "ps_5_0", |_| panic!("must be cached"))
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(compiles, 1);
        assert_eq!(cache.stats(), (1, 1));
        // Different target -> miss.
        cache
            .get_or_compile(&src, &defines, "vs_5_0", |_| Ok(vec![1]))
            .unwrap();
        assert_eq!(cache.stats(), (1, 2));
        // Different defines -> miss.
        let other = DefineSet::new();
        cache
            .get_or_compile(&src, &other, "ps_5_0", |_| Ok(vec![2]))
            .unwrap();
        assert_eq!(cache.stats(), (1, 3));
        assert_eq!(cache.len(), 3);
        // Compiled text includes the define preamble.
        let compiled = cache
            .get_or_compile(&src, &defines, "ps_5_0", |_| Ok(vec![]))
            .unwrap();
        assert_eq!(compiled, a);
    }

    #[test]
    fn cache_propagates_compile_errors_without_storing() {
        let src = ShaderSource {
            text: "bad".into(),
            dependencies: vec![],
        };
        let mut cache = ShaderCache::new();
        let err = cache
            .get_or_compile(&src, &DefineSet::new(), "ps_5_0", |_| {
                Err(ShaderError::new("syntax error"))
            })
            .unwrap_err();
        assert_eq!(err.message, "syntax error");
        assert!(cache.is_empty());
        assert_eq!(cache.stats(), (0, 1));
        // A later successful compile is cached.
        cache
            .get_or_compile(&src, &DefineSet::new(), "ps_5_0", |_| Ok(vec![7]))
            .unwrap();
        assert_eq!(cache.len(), 1);
    }
}
