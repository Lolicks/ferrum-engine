//! Renderer core logic (Level 1, Phase 4).
//!
//! Scope honesty: this crate implements the CPU-side rendering model —
//! render-graph planning with barrier generation, PBR material registry
//! with shader-permutation caching, a CPU reference lighting evaluation,
//! LOD selection, frustum-culled draw submission sorted by material, and
//! tone-mapping math. Actual GPU execution still goes through the existing
//! facade backends (Vulkan/GL/DX), whose programs are builtins; full
//! PBR/shadow/post GPU pipelines require GPU verification that the
//! development environment cannot provide, so they are **not** claimed.
//!
//! [`software`] is the exception: a complete CPU rasterizer (depth buffer,
//! clipping, mipmapped texturing, lighting, shadows, 2D sprites, fonts,
//! tilemaps, particles and post-processing) that draws real frames without
//! any GPU, used for headless output, tests and reference images.

use std::collections::{BTreeSet, HashMap};

use ferrum_assets::AssetId;
use ferrum_core::ecs::Entity;
use ferrum_core::math::{Aabb, Frustum, Vec3};
use ferrum_facade::FacadeError;

pub mod dynamic;
pub mod relief;
pub mod software;

pub use software::{
    BitmapFont, Blend, Camera2D, Camera3D, ClipVertex, DrawState, Framebuffer, LightSample, Mesh,
    MeshDraw, MeshVertex, Particle, ParticleSystem, PostFx, QualityProfile, QualitySettings,
    Rasterizer, Sampler, Shading, ShadowMap, SkinnedMesh, SkinnedVertex, SoftwareLodLevel,
    SoftwareLodSet, SoftwareRenderer, SoftwareSprite, SoftwareSpriteBatch, SoftwareStats,
    SpriteAnimation, TEXADDR_CLAMP, TEXADDR_WRAP, TEXFILTER_LINEAR, TEXFILTER_NEAREST, Texture,
    TileMap, ToneMap, Viewport, clip_polygon, draw_mesh_shadowed,
};

/// Text shaping/rasterization re-exported for [`SoftwareRenderer::draw_shaped_text`]
/// and HUD text in games (see `ferrum-text`).
pub use ferrum_text::{
    FontFace, FontFamily, GlyphAtlas, TextFormat, TextLayout, layout_rich, layout_text,
};

// ---------------------------------------------------------------------------
// Render graph
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceFormat {
    Rgba8Srgb,
    Bgra8Srgb,
    Depth32,
    Rgba16Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Color,
    Depth,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderTargetDesc {
    pub width: u32,
    pub height: u32,
    pub format: SurfaceFormat,
    pub kind: ResourceKind,
    pub initial_state: ResourceState,
    /// True for swapchain/presentation targets: the graph ends the
    /// frame by transitioning them back to [`ResourceState::Present`].
    /// Offscreen resources (gbuffer, shadow maps…) stay false.
    pub present: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceState {
    Present,
    RenderTarget,
    DepthWrite,
    ShaderRead,
    CopySrc,
    CopyDst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceBarrier {
    pub resource: String,
    pub from: ResourceState,
    pub to: ResourceState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassDesc {
    pub name: String,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
}

#[derive(Debug)]
pub enum GraphError {
    DuplicateResource(String),
    UnknownResource(String),
    Cycle(Vec<String>),
}

impl std::fmt::Display for GraphError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateResource(n) => write!(f, "duplicate render resource '{n}'"),
            Self::UnknownResource(n) => write!(f, "unknown render resource '{n}'"),
            Self::Cycle(names) => {
                write!(f, "render graph cycle among passes: {}", names.join(" -> "))
            }
        }
    }
}

impl std::error::Error for GraphError {}

#[derive(Debug, Default)]
pub struct RenderGraphBuilder {
    resources: HashMap<String, RenderTargetDesc>,
    passes: Vec<PassDesc>,
}

impl RenderGraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_resource(&mut self, name: &str, desc: RenderTargetDesc) -> Result<(), GraphError> {
        if self.resources.contains_key(name) {
            return Err(GraphError::DuplicateResource(name.to_string()));
        }
        self.resources.insert(name.to_string(), desc);
        Ok(())
    }

    pub fn add_pass(&mut self, pass: PassDesc) -> Result<(), GraphError> {
        for r in pass.reads.iter().chain(pass.writes.iter()) {
            if !self.resources.contains_key(r) {
                return Err(GraphError::UnknownResource(r.clone()));
            }
        }
        self.passes.push(pass);
        Ok(())
    }

    /// Topologically sort passes (writer → reader and writer → writer edges,
    /// stable by registration order) and emit per-pass resource barriers.
    pub fn build(self) -> Result<RenderGraph, GraphError> {
        let n = self.passes.len();
        let mut successors: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        let mut indegree = vec![0usize; n];
        let add_edge =
            |edges: &mut Vec<BTreeSet<usize>>, indeg: &mut Vec<usize>, a: usize, b: usize| {
                if a != b && edges[a].insert(b) {
                    indeg[b] += 1;
                }
            };
        for i in 0..n {
            for j in 0..n {
                if i == j {
                    continue;
                }
                let writer_i = &self.passes[i].writes;
                let depends = writer_i
                    .iter()
                    .any(|w| self.passes[j].reads.contains(w) || self.passes[j].writes.contains(w));
                if depends {
                    add_edge(&mut successors, &mut indegree, i, j);
                }
            }
        }
        // Kahn с выбором минимального индекса (детерминированно).
        let mut ready: BTreeSet<usize> = indegree
            .iter()
            .enumerate()
            .filter(|(_, d)| **d == 0)
            .map(|(i, _)| i)
            .collect();
        let mut order = Vec::with_capacity(n);
        while let Some(&next) = ready.iter().next() {
            ready.remove(&next);
            order.push(next);
            for &succ in &successors[next].clone() {
                indegree[succ] -= 1;
                if indegree[succ] == 0 {
                    ready.insert(succ);
                }
            }
        }
        if order.len() != n {
            let remaining: Vec<String> = (0..n)
                .filter(|i| !order.contains(i))
                .map(|i| self.passes[i].name.clone())
                .collect();
            return Err(GraphError::Cycle(remaining));
        }

        let mut states: HashMap<String, ResourceState> = self
            .resources
            .iter()
            .map(|(name, desc)| (name.clone(), desc.initial_state))
            .collect();
        let mut scheduled = Vec::with_capacity(n);
        for &idx in &order {
            let pass = &self.passes[idx];
            let mut barriers = Vec::new();
            for name in &pass.writes {
                let want = match self.resources[name].kind {
                    ResourceKind::Color => ResourceState::RenderTarget,
                    ResourceKind::Depth => ResourceState::DepthWrite,
                };
                let cur = states.get_mut(name).expect("resource exists (validated)");
                if *cur != want {
                    barriers.push(ResourceBarrier {
                        resource: name.clone(),
                        from: *cur,
                        to: want,
                    });
                    *cur = want;
                }
            }
            for name in &pass.reads {
                if pass.writes.contains(name) {
                    continue;
                }
                let cur = states.get_mut(name).expect("resource exists (validated)");
                if *cur != ResourceState::ShaderRead {
                    barriers.push(ResourceBarrier {
                        resource: name.clone(),
                        from: *cur,
                        to: ResourceState::ShaderRead,
                    });
                    *cur = ResourceState::ShaderRead;
                }
            }
            scheduled.push(ScheduledPass {
                desc: pass.clone(),
                barriers_before: barriers,
            });
        }
        Ok(RenderGraph {
            resources: self.resources,
            passes: scheduled,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledPass {
    pub desc: PassDesc,
    pub barriers_before: Vec<ResourceBarrier>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderGraph {
    pub resources: HashMap<String, RenderTargetDesc>,
    pub passes: Vec<ScheduledPass>,
}

impl RenderGraph {
    pub fn pass_names(&self) -> Vec<&str> {
        self.passes.iter().map(|p| p.desc.name.as_str()).collect()
    }

    /// Resource states after the last scheduled pass, computed by
    /// replaying every pass's `barriers_before` over the declared
    /// initial states (deterministic: sorted by resource name).
    pub fn final_states(&self) -> Vec<(String, ResourceState)> {
        let mut states: HashMap<String, ResourceState> = self
            .resources
            .iter()
            .map(|(name, desc)| (name.clone(), desc.initial_state))
            .collect();
        for pass in &self.passes {
            for barrier in &pass.barriers_before {
                states.insert(barrier.resource.clone(), barrier.to);
            }
        }
        let mut out: Vec<(String, ResourceState)> = states.into_iter().collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// End-of-frame transitions into [`ResourceState::Present`] for
    /// presentation targets (`RenderTargetDesc.present`): exactly the
    /// resources whose final state is not `Present` yet, each once,
    /// sorted by name. Resources that are already `Present` (never
    /// touched this frame) and offscreen resources get no barrier.
    pub fn present_barriers(&self) -> Vec<ResourceBarrier> {
        let final_list = self.final_states();
        let finals: HashMap<&str, ResourceState> = final_list
            .iter()
            .map(|(name, state)| (name.as_str(), *state))
            .collect();
        let mut present: Vec<&String> = self
            .resources
            .iter()
            .filter(|(name, desc)| {
                desc.present && finals.get(name.as_str()) != Some(&ResourceState::Present)
            })
            .map(|(name, _)| name)
            .collect();
        present.sort();
        present
            .into_iter()
            .map(|name| ResourceBarrier {
                resource: name.clone(),
                from: finals[name.as_str()],
                to: ResourceState::Present,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Materials & shader permutations
// ---------------------------------------------------------------------------

/// Alpha handling of a material (mirrors glTF `alphaMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    /// Alpha-tested: fragments below `alpha_cutoff` are discarded.
    Mask,
    /// Alpha-blended.
    Blend,
}

/// Full PBR material description. Texture slots are asset ids resolved
/// through the asset system; the CPU reference shader uses the scalar
/// factors, the GPU pipelines sample the bound textures.
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    pub albedo: Vec3,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: Vec3,
    pub alpha: f32,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub albedo_texture: Option<AssetId>,
    pub normal_texture: Option<AssetId>,
    pub metallic_roughness_texture: Option<AssetId>,
    pub occlusion_texture: Option<AssetId>,
    pub emissive_texture: Option<AssetId>,
}

impl Material {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            albedo: Vec3::ONE,
            metallic: 0.0,
            roughness: 1.0,
            emissive: Vec3::ZERO,
            alpha: 1.0,
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            albedo_texture: None,
            normal_texture: None,
            metallic_roughness_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
        }
    }

    pub fn with_albedo(mut self, albedo: Vec3) -> Self {
        self.albedo = albedo;
        self
    }

    pub fn with_pbr(mut self, metallic: f32, roughness: f32) -> Self {
        self.metallic = metallic.clamp(0.0, 1.0);
        self.roughness = roughness.clamp(0.0, 1.0);
        self
    }

    pub fn with_alpha(mut self, alpha: f32, mode: AlphaMode) -> Self {
        self.alpha = alpha.clamp(0.0, 1.0);
        self.alpha_mode = mode;
        self
    }

    pub fn with_emissive(mut self, emissive: Vec3) -> Self {
        self.emissive = emissive;
        self
    }

    /// Whether a fragment with `alpha` survives this material's mode.
    pub fn alpha_passes(&self, alpha: f32) -> bool {
        match self.alpha_mode {
            AlphaMode::Opaque => true,
            AlphaMode::Mask => alpha >= self.alpha_cutoff,
            AlphaMode::Blend => true,
        }
    }

    /// Convert an imported glTF material. Texture references stay `None`
    /// when the caller cannot map glTF texture indices to asset ids;
    /// `resolve_texture` supplies that mapping (index -> AssetId).
    pub fn from_gltf(
        glb: &ferrum_assets::GlbMaterial,
        mut resolve_texture: impl FnMut(usize) -> Option<AssetId>,
    ) -> Self {
        let mut tex = |r: &Option<ferrum_assets::GlbTextureRef>| {
            r.as_ref().and_then(|t| resolve_texture(t.texture))
        };
        let mut mat = Self::new(glb.name.clone())
            .with_albedo(Vec3::new(
                glb.base_color[0],
                glb.base_color[1],
                glb.base_color[2],
            ))
            .with_pbr(glb.metallic, glb.roughness)
            .with_emissive(Vec3::new(glb.emissive[0], glb.emissive[1], glb.emissive[2]));
        mat.alpha = glb.base_color[3].clamp(0.0, 1.0);
        mat.alpha_mode = match glb.alpha_mode {
            ferrum_assets::GlbAlphaMode::Opaque => AlphaMode::Opaque,
            ferrum_assets::GlbAlphaMode::Mask => AlphaMode::Mask,
            ferrum_assets::GlbAlphaMode::Blend => AlphaMode::Blend,
        };
        mat.alpha_cutoff = glb.alpha_cutoff;
        mat.double_sided = glb.double_sided;
        mat.albedo_texture = tex(&glb.base_color_texture);
        mat.normal_texture = tex(&glb.normal_texture);
        mat.metallic_roughness_texture = tex(&glb.metallic_roughness_texture);
        mat.occlusion_texture = tex(&glb.occlusion_texture);
        mat.emissive_texture = tex(&glb.emissive_texture);
        mat
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct MaterialOverrides {
    pub albedo: Option<Vec3>,
    pub metallic: Option<f32>,
    pub roughness: Option<f32>,
    pub emissive: Option<Vec3>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialInstance {
    pub material_id: u32,
    pub overrides: MaterialOverrides,
}

/// Shader permutation key: sorted set of preprocessor defines.
#[derive(Debug, Default, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShaderPermutation {
    pub defines: BTreeSet<String>,
}

impl ShaderPermutation {
    pub fn new() -> Self {
        Self {
            defines: BTreeSet::new(),
        }
    }

    pub fn with(mut self, define: impl Into<String>) -> Self {
        self.defines.insert(define.into());
        self
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PermutationStats {
    pub programs: u32,
    pub hits: u32,
    pub misses: u32,
}

#[derive(Debug, Default)]
pub struct MaterialRegistry {
    materials: HashMap<u32, Material>,
    next_material: u32,
    programs: HashMap<(u32, ShaderPermutation), u32>,
    next_program: u32,
    hits: u32,
    misses: u32,
}

impl MaterialRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, material: Material) -> u32 {
        let id = self.next_material;
        self.next_material += 1;
        self.materials.insert(id, material);
        id
    }

    pub fn get(&self, id: u32) -> Option<&Material> {
        self.materials.get(&id)
    }

    pub fn instance(&self, material_id: u32, overrides: MaterialOverrides) -> MaterialInstance {
        MaterialInstance {
            material_id,
            overrides,
        }
    }

    /// Merge instance overrides over the base material.
    pub fn resolve(&self, instance: &MaterialInstance) -> Option<Material> {
        let mut mat = self.materials.get(&instance.material_id)?.clone();
        if let Some(v) = instance.overrides.albedo {
            mat.albedo = v;
        }
        if let Some(v) = instance.overrides.metallic {
            mat.metallic = v.clamp(0.0, 1.0);
        }
        if let Some(v) = instance.overrides.roughness {
            mat.roughness = v.clamp(0.0, 1.0);
        }
        if let Some(v) = instance.overrides.emissive {
            mat.emissive = v;
        }
        Some(mat)
    }

    /// Cached program id for (material, permutation); assigns a new id on miss.
    pub fn program_for(&mut self, material_id: u32, permutation: &ShaderPermutation) -> u32 {
        let key = (material_id, permutation.clone());
        if let Some(id) = self.programs.get(&key) {
            self.hits += 1;
            return *id;
        }
        self.misses += 1;
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(key, id);
        id
    }

    pub fn permutation_stats(&self) -> PermutationStats {
        PermutationStats {
            programs: self.programs.len() as u32,
            hits: self.hits,
            misses: self.misses,
        }
    }
}

// ---------------------------------------------------------------------------
// Lighting (CPU reference evaluation)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Light {
    Directional {
        color: Vec3,
        intensity: f32,
        /// Direction the light travels.
        direction: Vec3,
    },
    Point {
        color: Vec3,
        intensity: f32,
        position: Vec3,
        range: f32,
    },
    Spot {
        color: Vec3,
        intensity: f32,
        position: Vec3,
        direction: Vec3,
        inner_cos: f32,
        outer_cos: f32,
        range: f32,
    },
}

#[derive(Debug, Default)]
pub struct LightingScene {
    pub lights: Vec<Light>,
    pub ambient: Vec3,
}

fn attenuation(distance: f32, range: f32) -> f32 {
    if range <= 0.0 {
        return 0.0;
    }
    let t = (1.0 - (distance / range).clamp(0.0, 1.0)).clamp(0.0, 1.0);
    t * t
}

/// CPU reference shading for one surface point:
/// ambient + diffuse + Blinn specular per light + emissive.
/// Not a GPU pipeline — the evaluable specification tests are written against.
pub fn illuminate(
    scene: &LightingScene,
    point: Vec3,
    normal: Vec3,
    view_dir: Vec3,
    material: &Material,
) -> Vec3 {
    illuminate_inner(scene, point, normal, view_dir, material, 1.0)
}

/// Like [`illuminate`], but the directional light's contribution is scaled
/// by `directional_shadow` visibility in [0, 1] (1 = fully lit, 0 = umbra),
/// as produced by [`pcf_visibility`] from a shadow map.
pub fn illuminate_shadowed(
    scene: &LightingScene,
    point: Vec3,
    normal: Vec3,
    view_dir: Vec3,
    material: &Material,
    directional_shadow: f32,
) -> Vec3 {
    illuminate_inner(
        scene,
        point,
        normal,
        view_dir,
        material,
        directional_shadow.clamp(0.0, 1.0),
    )
}

fn illuminate_inner(
    scene: &LightingScene,
    point: Vec3,
    normal: Vec3,
    view_dir: Vec3,
    material: &Material,
    directional_shadow: f32,
) -> Vec3 {
    let n = normal.normalize();
    let v = view_dir.normalize();
    let mut color = scene.ambient * material.albedo + material.emissive;
    let spec_strength = 0.04 + 0.96 * material.metallic;
    let shininess = (1.0 - material.roughness).powi(2) * 126.0 + 2.0;
    for light in &scene.lights {
        let (light_dir, light_color, atten) = match light {
            Light::Directional {
                color,
                intensity,
                direction,
            } => (*direction * -1.0, *color * *intensity, directional_shadow),
            Light::Point {
                color,
                intensity,
                position,
                range,
            } => {
                let to_light = *position - point;
                let dist = to_light.length();
                (
                    to_light.normalize(),
                    *color * *intensity,
                    attenuation(dist, *range),
                )
            }
            Light::Spot {
                color,
                intensity,
                position,
                direction,
                inner_cos,
                outer_cos,
                range,
            } => {
                let to_light = *position - point;
                let dist = to_light.length();
                let l = to_light.normalize();
                let cone = (-*direction).normalize().dot(l);
                let factor = if cone >= *inner_cos {
                    1.0
                } else if cone <= *outer_cos {
                    0.0
                } else {
                    // Линейная мягкая граница конуса.
                    (cone - outer_cos) / (inner_cos - outer_cos).max(1e-5)
                };
                (l, *color * *intensity, attenuation(dist, *range) * factor)
            }
        };
        if atten <= 0.0 {
            continue;
        }
        let diffuse = n.dot(light_dir).max(0.0);
        let half = (light_dir + v).normalize();
        let specular = n.dot(half).max(0.0).powf(shininess) * spec_strength;
        color += (light_color * atten) * (material.albedo * diffuse + Vec3::splat(specular));
    }
    color
}

// ---------------------------------------------------------------------------
// LOD & post-processing math
// ---------------------------------------------------------------------------

/// Distance thresholds: index 0 is the finest LOD (nearest).
#[derive(Debug, Clone, PartialEq)]
pub struct LodSet {
    pub thresholds: Vec<f32>,
}

impl LodSet {
    pub fn new(thresholds: Vec<f32>) -> Self {
        Self { thresholds }
    }

    /// LOD index for a camera distance (0 = highest detail).
    pub fn select(&self, distance: f32) -> usize {
        self.thresholds
            .iter()
            .take_while(|&&t| distance > t)
            .count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonemapMode {
    Reinhard,
    Aces,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostProcessSettings {
    pub exposure: f32,
    pub tonemap: TonemapMode,
}

impl Default for PostProcessSettings {
    fn default() -> Self {
        Self {
            exposure: 1.0,
            tonemap: TonemapMode::Aces,
        }
    }
}

/// Narkowicz ACES fitted approximation (per channel, input >= 0).
pub fn aces_tonemap(x: f32) -> f32 {
    let x = x.max(0.0);
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

pub fn reinhard_tonemap(x: f32) -> f32 {
    let x = x.max(0.0);
    x / (1.0 + x)
}

impl PostProcessSettings {
    pub fn apply(&self, hdr: Vec3) -> Vec3 {
        let exposed = hdr * self.exposure;
        match self.tonemap {
            TonemapMode::None => exposed.clamp(Vec3::ZERO, Vec3::ONE),
            TonemapMode::Reinhard => Vec3::new(
                reinhard_tonemap(exposed.x),
                reinhard_tonemap(exposed.y),
                reinhard_tonemap(exposed.z),
            ),
            TonemapMode::Aces => Vec3::new(
                aces_tonemap(exposed.x),
                aces_tonemap(exposed.y),
                aces_tonemap(exposed.z),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Directional shadows: cascade planning, texel snapping, PCF (CPU model)
// ---------------------------------------------------------------------------

/// Cascaded-shadow split distances for a camera frustum: exponential
/// (log) spacing blended with linear spacing by `lambda` (0 = linear,
/// 1 = logarithmic). Returns exactly `count` splits, the last always
/// `far`; splits are strictly increasing for valid inputs
/// (`0 < near < far`, `count >= 1`). Invalid inputs collapse to `[far]`.
pub fn cascade_splits(near: f32, far: f32, count: usize, lambda: f32) -> Vec<f32> {
    if count == 0 || near <= 0.0 || far <= near {
        return vec![far];
    }
    let lambda = lambda.clamp(0.0, 1.0);
    (1..=count)
        .map(|i| {
            let t = i as f32 / count as f32;
            let log = near * (far / near).powf(t);
            let lin = near + (far - near) * t;
            lambda * log + (1.0 - lambda) * lin
        })
        .collect()
}

/// One planned shadow cascade: camera-distance slice [prev_split, split]
/// covered by an ortho shadow box centred at `center` with world
/// `radius` (bounding sphere of the slice, snapped — see
/// [`texel_snapped_center`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowCascade {
    pub split_distance: f32,
    pub center: Vec3,
    pub radius: f32,
}

/// Bounding sphere (AABB centre + max corner distance + `padding`) of a
/// set of frustum-slice corners. Empty input yields `(ZERO, 0)`.
pub fn fit_shadow_bounds(corners: &[Vec3], padding: f32) -> (Vec3, f32) {
    let Some(first) = corners.first() else {
        return (Vec3::ZERO, 0.0);
    };
    let mut min = *first;
    let mut max = *first;
    for c in corners {
        min = min.min(*c);
        max = max.max(*c);
    }
    let center = (min + max) * 0.5;
    let radius = corners
        .iter()
        .map(|c| (*c - center).length())
        .fold(0.0f32, f32::max)
        + padding.max(0.0);
    (center, radius)
}

/// Snap a shadow-box centre to the shadow-map texel grid in light space
/// (right/up axes of the light basis), so the box does not swim between
/// frames. The along-light component is left untouched.
pub fn texel_snapped_center(center: Vec3, light_dir: Vec3, radius: f32, map_size: u32) -> Vec3 {
    let texel = 2.0 * radius / map_size.max(1) as f32;
    if texel <= 0.0 {
        return center;
    }
    let forward = light_dir.normalize();
    let up_ref = if forward.y.abs() > 0.9 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let right = up_ref.cross(forward).normalize();
    let up = forward.cross(right).normalize();
    let snap = |v: f32| (v / texel).floor() * texel;
    let along_right = snap(center.dot(right));
    let along_up = snap(center.dot(up));
    let along_fwd = center.dot(forward);
    right * along_right + up * along_up + forward * along_fwd
}

/// Parameters for [`plan_cascades`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CascadePlanParams {
    pub near: f32,
    pub far: f32,
    pub count: usize,
    /// Log/linear blend for splits (see [`cascade_splits`]).
    pub lambda: f32,
    pub light_dir: Vec3,
    pub map_size: u32,
    /// Extra world-unit padding added to each fitted cascade radius.
    pub padding: f32,
}

impl Default for CascadePlanParams {
    fn default() -> Self {
        Self {
            near: 0.5,
            far: 100.0,
            count: 4,
            lambda: 0.5,
            light_dir: Vec3::new(0.0, -1.0, 0.0),
            map_size: 2048,
            padding: 0.0,
        }
    }
}

/// Plan all cascades for a directional light. `slice_corners(near, far)`
/// supplies the frustum-slice corner points for a camera-distance band
/// (the caller owns camera/frustum math). Each cascade is sphere-fitted
/// and texel-snapped at `map_size` resolution.
pub fn plan_cascades(
    params: &CascadePlanParams,
    slice_corners: &dyn Fn(f32, f32) -> Vec<Vec3>,
) -> Vec<ShadowCascade> {
    let splits = cascade_splits(params.near, params.far, params.count, params.lambda);
    let mut cascades = Vec::with_capacity(splits.len());
    let mut band_near = params.near.max(0.0);
    for split in splits {
        let corners = slice_corners(band_near, split);
        let (center, radius) = fit_shadow_bounds(&corners, params.padding);
        let center = texel_snapped_center(center, params.light_dir, radius, params.map_size);
        cascades.push(ShadowCascade {
            split_distance: split,
            center,
            radius,
        });
        band_near = split;
    }
    cascades
}

/// Slope-scaled depth bias in world units: zero when the surface faces
/// the light, growing towards grazing angles (classic normal-bias term,
/// `scale * texel * (1 - N·L)`).
pub fn shadow_bias(normal: Vec3, to_light: Vec3, scale: f32, texel_world_size: f32) -> f32 {
    let ndl = normal.normalize().dot(to_light.normalize()).clamp(0.0, 1.0);
    scale.max(0.0) * texel_world_size.max(0.0) * (1.0 - ndl)
}

/// Percentage-closer filtering over already-sampled shadow-map depths:
/// fraction of samples whose depth is at least `receiver_depth - bias`
/// (i.e. the receiver is not occluded by that sample). Empty sample set
/// is fully lit (1.0).
pub fn pcf_visibility(depth_samples: &[f32], receiver_depth: f32, bias: f32) -> f32 {
    if depth_samples.is_empty() {
        return 1.0;
    }
    let threshold = receiver_depth - bias;
    let lit = depth_samples.iter().filter(|&&d| d >= threshold).count();
    lit as f32 / depth_samples.len() as f32
}

// ---------------------------------------------------------------------------
// Post-processing chain (CPU reference for the pass graph + per-pixel math)
// ---------------------------------------------------------------------------

/// Unreal-style bloom knobs for the CPU reference (real GPU bloom is a
/// downsample/blur pyramid executed by the backend passes below).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BloomSettings {
    pub threshold: f32,
    pub strength: f32,
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            threshold: 1.0,
            strength: 0.5,
        }
    }
}

/// Full post chain applied per pixel in this order:
/// bloom add (HDR) → saturation (HDR) → exposure/tonemap → vignette (LDR).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostChain {
    pub tonemap: PostProcessSettings,
    pub bloom: BloomSettings,
    /// 0 = off, 1 = corners fully black.
    pub vignette: f32,
    /// 1 = unchanged, 0 = grayscale.
    pub saturation: f32,
}

impl Default for PostChain {
    fn default() -> Self {
        Self {
            tonemap: PostProcessSettings::default(),
            bloom: BloomSettings::default(),
            vignette: 0.0,
            saturation: 1.0,
        }
    }
}

/// Soft-threshold HDR excess added by bloom for one pixel.
pub fn bloom_add(hdr: Vec3, settings: &BloomSettings) -> Vec3 {
    let luminance = hdr.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let soft = (luminance - settings.threshold).max(0.0);
    if soft <= 0.0 || settings.strength <= 0.0 {
        return Vec3::ZERO;
    }
    // Scale the whole pixel so bright pixels glow proportionally.
    hdr.normalize_or_zero() * soft * settings.strength
}

/// Saturation adjustment preserving Rec.709 luma (saturation clamped [0, ..]).
pub fn adjust_saturation(color: Vec3, saturation: f32) -> Vec3 {
    let sat = saturation.max(0.0);
    let luma = color.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    Vec3::splat(luma).lerp(color, sat)
}

/// Vignette multiplier for a UV point: 1 at the centre, `1 - strength`
/// at the corners, smooth falloff (`1 - strength * d^4`, d in [0, 1]
/// from centre to corner after normalisation).
pub fn vignette_factor(uv: (f32, f32), strength: f32) -> f32 {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.0 {
        return 1.0;
    }
    let dx = uv.0 - 0.5;
    let dy = uv.1 - 0.5;
    // Centre->corner distance squared is 0.5; normalise into [0, 1].
    let d = ((dx * dx + dy * dy) * 2.0).clamp(0.0, 1.0);
    (1.0 - s * d * d).clamp(0.0, 1.0)
}

impl PostChain {
    /// Per-pixel CPU reference application of the whole chain.
    pub fn apply_pixel(&self, hdr: Vec3, uv: (f32, f32)) -> Vec3 {
        let with_bloom = hdr + bloom_add(hdr, &self.bloom);
        let saturated = adjust_saturation(with_bloom, self.saturation);
        let tonemapped = self.tonemap.apply(saturated);
        tonemapped * vignette_factor(uv, self.vignette)
    }

    /// Render-graph passes for this chain. Resource-name contract: the
    /// caller registers `hdr` and `swap` always, plus `bloom_a`/`bloom_b`
    /// when bloom is enabled (strength > 0).
    pub fn pass_descs(&self) -> Vec<PassDesc> {
        if self.bloom.strength > 0.0 {
            vec![
                PassDesc {
                    name: "bloom_down".into(),
                    reads: vec!["hdr".into()],
                    writes: vec!["bloom_a".into()],
                },
                PassDesc {
                    name: "bloom_blur".into(),
                    reads: vec!["bloom_a".into()],
                    writes: vec!["bloom_b".into()],
                },
                PassDesc {
                    name: "composite".into(),
                    reads: vec!["hdr".into(), "bloom_b".into()],
                    writes: vec!["swap".into()],
                },
            ]
        } else {
            vec![PassDesc {
                name: "composite".into(),
                reads: vec!["hdr".into()],
                writes: vec!["swap".into()],
            }]
        }
    }
}

// ---------------------------------------------------------------------------
// Draw submission (frustum culling + material sorting + LOD)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct DrawItemInput {
    pub entity: Entity,
    pub material_id: u32,
    pub bounds: Aabb,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    pub entity: Entity,
    pub material_id: u32,
    pub lod: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedFrame {
    pub draws: Vec<DrawItem>,
    pub culled: usize,
}

#[derive(Default)]
pub struct Renderer {
    pub materials: MaterialRegistry,
    pub lod_sets: HashMap<u32, LodSet>,
    pub clear_color: [f32; 4],
}

impl Renderer {
    pub fn new() -> Self {
        Self {
            clear_color: [0.05, 0.05, 0.08, 1.0],
            ..Default::default()
        }
    }

    pub fn set_lod_set(&mut self, material_id: u32, lod: LodSet) {
        self.lod_sets.insert(material_id, lod);
    }

    /// Frustum-cull, assign LOD by camera distance, and sort draws by
    /// (material, lod, entity id) for state-change-minimal submission.
    pub fn prepare(
        &self,
        items: &[DrawItemInput],
        frustum: &Frustum,
        camera_pos: Vec3,
    ) -> PreparedFrame {
        let mut draws: Vec<DrawItem> = Vec::with_capacity(items.len());
        let mut culled = 0usize;
        for item in items {
            if !frustum.intersects_aabb(&item.bounds) {
                culled += 1;
                continue;
            }
            let distance = (item.bounds.center() - camera_pos).length();
            let lod = self
                .lod_sets
                .get(&item.material_id)
                .map(|set| set.select(distance))
                .unwrap_or(0);
            draws.push(DrawItem {
                entity: item.entity,
                material_id: item.material_id,
                lod,
            });
        }
        draws.sort_by(|a, b| {
            (a.material_id, a.lod, a.entity.id, a.entity.generation).cmp(&(
                b.material_id,
                b.lod,
                b.entity.id,
                b.entity.generation,
            ))
        });
        PreparedFrame { draws, culled }
    }

    /// Submit a prepared frame through a loaded backend via the facade.
    /// Geometry contract for this MVP path: `vertex_buffer` contains a unit
    /// triangle (3 vertices); every draw item issues one `draw_arrays`.
    /// Returns the backend's cumulative stats after the frame.
    pub fn submit(
        &self,
        frame: &PreparedFrame,
        backend: &ferrum_runtime::LoadedBackend,
        surface: u64,
        pipeline: u64,
        vertex_buffer: u64,
    ) -> Result<ferrum_facade::BackendStats, FacadeError> {
        backend.begin_frame(surface)?;
        backend.clear(surface, self.clear_color)?;
        backend.bind_pipeline(pipeline)?;
        backend.bind_vertex_buffer(vertex_buffer)?;
        for _ in &frame.draws {
            backend.draw_arrays(surface, 0, 3)?;
        }
        backend.end_frame(surface)?;
        backend.stats()
    }
}

// ---------------------------------------------------------------------------
// 2D sprites (facade ABI 3 textured path)
// ---------------------------------------------------------------------------
//
// CPU-batched textured quads on the stride-32 vertex layout
// (`POSITION f32x2, TEXCOORD f32x2, COLOR f32x4`, see
// `ferrum_facade::PipelineDesc::vertex_stride`). Sprites are grouped by
// texture handle, so each used texture costs exactly one bind + one
// indexed draw per frame. Coordinates are pixels with the origin at the
// viewport's top-left corner, y growing downward; `prepare` maps them to
// NDC (y flipped), optionally rotating each sprite around its center.

use ferrum_facade::{ADDR_CLAMP, BUFFER_INDEX, BUFFER_VERTEX, FILTER_LINEAR, MEMORY_CPU};

/// Byte stride of [`SpriteVertex`] — the textured layout backends expect.
pub const SPRITE_VERTEX_STRIDE: u32 = 32;

/// One textured quad corner (8 × f32 = 32 bytes, little-endian on upload).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteVertex {
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

impl SpriteVertex {
    pub const fn new(position: [f32; 2], uv: [f32; 2], color: [f32; 4]) -> Self {
        Self {
            position,
            uv,
            color,
        }
    }
}

/// Serialize vertices to the tightly packed little-endian byte layout the
/// facade buffers expect.
pub fn sprite_vertices_to_bytes(vertices: &[SpriteVertex]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vertices.len() * SPRITE_VERTEX_STRIDE as usize);
    for v in vertices {
        for component in v.position.iter().chain(v.uv.iter()).chain(v.color.iter()) {
            out.extend_from_slice(&component.to_le_bytes());
        }
    }
    out
}

fn indices_to_bytes(indices: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(indices.len() * 4);
    for index in indices {
        out.extend_from_slice(&index.to_le_bytes());
    }
    out
}

/// A single textured quad in pixel coordinates (origin top-left, y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sprite {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// UV rectangle: `[u0, v0, u1, v1]`; `(0,0)` is the texture's first
    /// texel row (top of the uploaded image).
    pub uv: [f32; 4],
    pub color: [f32; 4],
    /// Rotation in radians around the sprite center (positive = clockwise
    /// in screen space, since y grows downward).
    pub rotation: f32,
}

impl Sprite {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            uv: [0.0, 0.0, 1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            rotation: 0.0,
        }
    }

    pub const fn with_uv(mut self, u0: f32, v0: f32, u1: f32, v1: f32) -> Self {
        self.uv = [u0, v0, u1, v1];
        self
    }

    pub const fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }

    pub const fn with_rotation(mut self, rotation: f32) -> Self {
        self.rotation = rotation;
        self
    }
}

/// One contiguous indexed draw: `index_count` indices starting at
/// `first_index` in [`PreparedSprites::indices`], sampling `texture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchRun {
    pub texture: u64,
    pub first_index: u32,
    pub index_count: u32,
}

/// CPU-side geometry produced by [`SpriteBatch::prepare`].
#[derive(Debug, Default)]
pub struct PreparedSprites {
    pub vertices: Vec<SpriteVertex>,
    pub indices: Vec<u32>,
    pub runs: Vec<BatchRun>,
}

/// Accumulates sprites tagged with facade texture handles. `prepare`
/// groups them by texture (first-appearance order, insertion order kept
/// within a group) so submission needs one bind per texture.
#[derive(Debug, Default)]
pub struct SpriteBatch {
    items: Vec<(u64, Sprite)>,
}

impl SpriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, texture: u64, sprite: Sprite) {
        self.items.push((texture, sprite));
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Build vertex/index geometry for a viewport of the given pixel size.
    /// A non-positive or non-finite viewport yields an empty result.
    pub fn prepare(&self, viewport_width: f32, viewport_height: f32) -> PreparedSprites {
        let mut out = PreparedSprites::default();
        if !(viewport_width > 0.0 && viewport_height > 0.0)
            || !viewport_width.is_finite()
            || !viewport_height.is_finite()
        {
            return out;
        }
        // Group by texture, first appearance wins the run order.
        let mut groups: Vec<(u64, Vec<Sprite>)> = Vec::new();
        for &(texture, sprite) in &self.items {
            match groups.iter_mut().find(|(t, _)| *t == texture) {
                Some((_, sprites)) => sprites.push(sprite),
                None => groups.push((texture, vec![sprite])),
            }
        }
        for (texture, sprites) in groups {
            let first_index = out.indices.len() as u32;
            for sprite in &sprites {
                let base = out.vertices.len() as u32;
                let center_x = sprite.x + sprite.width * 0.5;
                let center_y = sprite.y + sprite.height * 0.5;
                let (sin, cos) = sprite.rotation.sin_cos();
                let hw = sprite.width * 0.5;
                let hh = sprite.height * 0.5;
                // TL, TR, BR, BL in pixel space (y down), rotated about center.
                let corners = [
                    (-hw, -hh, sprite.uv[0], sprite.uv[1]),
                    (hw, -hh, sprite.uv[2], sprite.uv[1]),
                    (hw, hh, sprite.uv[2], sprite.uv[3]),
                    (-hw, hh, sprite.uv[0], sprite.uv[3]),
                ];
                for (dx, dy, u, v) in corners {
                    let px = center_x + dx * cos - dy * sin;
                    let py = center_y + dx * sin + dy * cos;
                    out.vertices.push(SpriteVertex::new(
                        [
                            px / viewport_width * 2.0 - 1.0,
                            1.0 - py / viewport_height * 2.0,
                        ],
                        [u, v],
                        sprite.color,
                    ));
                }
                out.indices.extend_from_slice(&[
                    base,
                    base + 1,
                    base + 2,
                    base,
                    base + 2,
                    base + 3,
                ]);
            }
            out.runs.push(BatchRun {
                texture,
                first_index,
                index_count: out.indices.len() as u32 - first_index,
            });
        }
        out
    }
}

/// GPU-side sprite submission over a loaded backend: owns the textured
/// pipeline, a linear-clamp sampler and growable vertex/index buffers.
/// Call [`SpriteRenderer::draw`] between `begin_frame`/`end_frame`, and
/// [`SpriteRenderer::destroy`] (with the same backend) before unloading it.
pub struct SpriteRenderer {
    pipeline: u64,
    sampler: u64,
    vertex_buffer: u64,
    index_buffer: u64,
    capacity_vertices: usize,
    capacity_indices: usize,
}

impl SpriteRenderer {
    pub fn new(
        backend: &ferrum_runtime::LoadedBackend,
        capacity_sprites: usize,
    ) -> Result<Self, FacadeError> {
        let pipeline = backend.create_pipeline(&ferrum_facade::PipelineDesc {
            vertex_stride: SPRITE_VERTEX_STRIDE,
            ..Default::default()
        })?;
        let sampler = match backend.create_sampler(&ferrum_facade::SamplerDesc {
            filter: FILTER_LINEAR,
            address: ADDR_CLAMP,
            reserved: [0; 2],
        }) {
            Ok(sampler) => sampler,
            Err(e) => {
                let _ = backend.destroy_pipeline(pipeline);
                return Err(e);
            }
        };
        let mut renderer = Self {
            pipeline,
            sampler,
            vertex_buffer: 0,
            index_buffer: 0,
            capacity_vertices: 0,
            capacity_indices: 0,
        };
        if let Err(e) = renderer.ensure_capacity(
            backend,
            capacity_sprites.saturating_mul(4),
            capacity_sprites.saturating_mul(6),
        ) {
            renderer.destroy_resources(backend);
            return Err(e);
        }
        Ok(renderer)
    }

    fn create_buffers(
        &mut self,
        backend: &ferrum_runtime::LoadedBackend,
        vertices: usize,
        indices: usize,
    ) -> Result<(), FacadeError> {
        let vertex_buffer = backend.create_buffer(&ferrum_facade::BufferDesc {
            size: (vertices.max(4) as u64) * SPRITE_VERTEX_STRIDE as u64,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        })?;
        let index_buffer = match backend.create_buffer(&ferrum_facade::BufferDesc {
            size: (indices.max(6) as u64) * 4,
            usage: BUFFER_INDEX,
            memory: MEMORY_CPU,
        }) {
            Ok(buffer) => buffer,
            Err(e) => {
                let _ = backend.destroy_buffer(vertex_buffer);
                return Err(e);
            }
        };
        self.vertex_buffer = vertex_buffer;
        self.index_buffer = index_buffer;
        self.capacity_vertices = vertices.max(4);
        self.capacity_indices = indices.max(6);
        Ok(())
    }

    fn ensure_capacity(
        &mut self,
        backend: &ferrum_runtime::LoadedBackend,
        vertices: usize,
        indices: usize,
    ) -> Result<(), FacadeError> {
        if vertices <= self.capacity_vertices && indices <= self.capacity_indices {
            return Ok(());
        }
        let needed_vertices = vertices.max(self.capacity_vertices.saturating_mul(2));
        let needed_indices = indices.max(self.capacity_indices.saturating_mul(2));
        if self.vertex_buffer != 0 {
            let _ = backend.destroy_buffer(self.vertex_buffer);
            self.vertex_buffer = 0;
        }
        if self.index_buffer != 0 {
            let _ = backend.destroy_buffer(self.index_buffer);
            self.index_buffer = 0;
        }
        self.capacity_vertices = 0;
        self.capacity_indices = 0;
        self.create_buffers(backend, needed_vertices, needed_indices)
    }

    /// Upload and draw the batch (one indexed draw per texture run).
    /// Returns the number of runs drawn. Must be called inside a frame.
    pub fn draw(
        &mut self,
        backend: &ferrum_runtime::LoadedBackend,
        surface: u64,
        viewport_width: f32,
        viewport_height: f32,
        batch: &SpriteBatch,
    ) -> Result<usize, FacadeError> {
        let prepared = batch.prepare(viewport_width, viewport_height);
        if prepared.runs.is_empty() {
            return Ok(0);
        }
        self.ensure_capacity(backend, prepared.vertices.len(), prepared.indices.len())?;
        let vertex_bytes = sprite_vertices_to_bytes(&prepared.vertices);
        backend.buffer_upload(self.vertex_buffer, &vertex_bytes, 0)?;
        let index_bytes = indices_to_bytes(&prepared.indices);
        backend.buffer_upload(self.index_buffer, &index_bytes, 0)?;
        backend.bind_pipeline(self.pipeline)?;
        backend.bind_vertex_buffer(self.vertex_buffer)?;
        backend.bind_index_buffer(self.index_buffer)?;
        let mut calls = 0usize;
        for run in &prepared.runs {
            backend.bind_texture(run.texture, self.sampler)?;
            backend.draw_indexed(surface, run.index_count, run.first_index)?;
            calls += 1;
        }
        Ok(calls)
    }

    fn destroy_resources(&mut self, backend: &ferrum_runtime::LoadedBackend) {
        if self.vertex_buffer != 0 {
            let _ = backend.destroy_buffer(self.vertex_buffer);
            self.vertex_buffer = 0;
        }
        if self.index_buffer != 0 {
            let _ = backend.destroy_buffer(self.index_buffer);
            self.index_buffer = 0;
        }
        if self.pipeline != 0 {
            let _ = backend.destroy_pipeline(self.pipeline);
            self.pipeline = 0;
        }
        if self.sampler != 0 {
            let _ = backend.destroy_sampler(self.sampler);
            self.sampler = 0;
        }
    }

    /// Release GPU resources (call before unloading the backend; the
    /// backend's own shutdown also drops them, this is the clean path).
    pub fn destroy(&mut self, backend: &ferrum_runtime::LoadedBackend) {
        self.destroy_resources(backend);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::ecs::World;

    fn sample_desc(kind: ResourceKind, initial: ResourceState) -> RenderTargetDesc {
        RenderTargetDesc {
            width: 64,
            height: 64,
            format: SurfaceFormat::Rgba8Srgb,
            kind,
            initial_state: initial,
            present: false,
        }
    }

    #[test]
    fn material_alpha_modes_and_mask_cutoff() {
        let opaque = Material::new("opaque");
        assert!(opaque.alpha_passes(0.0));
        let mask = Material::new("mask").with_alpha(0.4, AlphaMode::Mask);
        assert!(!mask.alpha_passes(0.4), "0.4 < cutoff 0.5");
        assert!(mask.alpha_passes(0.6));
        let blend = Material::new("blend").with_alpha(0.1, AlphaMode::Blend);
        assert!(blend.alpha_passes(0.1));
        assert_eq!(blend.alpha, 0.1);
        // Clamping.
        assert_eq!(
            Material::new("x").with_alpha(2.0, AlphaMode::Blend).alpha,
            1.0
        );
    }

    #[test]
    fn material_from_gltf_maps_pbr_fields_and_textures() {
        let glb = ferrum_assets::GlbMaterial {
            name: "Gold".into(),
            base_color: [1.0, 0.8, 0.2, 0.75],
            base_color_texture: Some(ferrum_assets::GlbTextureRef {
                texture: 2,
                tex_coord: 0,
            }),
            metallic: 0.9,
            roughness: 0.3,
            normal_texture: None,
            metallic_roughness_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            emissive: [0.1, 0.2, 0.3],
            alpha_mode: ferrum_assets::GlbAlphaMode::Mask,
            alpha_cutoff: 0.25,
            double_sided: true,
        };
        let mat = Material::from_gltf(&glb, |tex| (tex == 2).then_some(AssetId(7)));
        assert_eq!(mat.name, "Gold");
        assert_eq!(mat.albedo, Vec3::new(1.0, 0.8, 0.2));
        assert!((mat.metallic - 0.9).abs() < 1e-6);
        assert!((mat.roughness - 0.3).abs() < 1e-6);
        assert_eq!(mat.emissive, Vec3::new(0.1, 0.2, 0.3));
        assert_eq!(mat.alpha, 0.75);
        assert_eq!(mat.alpha_mode, AlphaMode::Mask);
        assert!((mat.alpha_cutoff - 0.25).abs() < 1e-6);
        assert!(mat.double_sided);
        assert_eq!(mat.albedo_texture, Some(AssetId(7)));
        assert_eq!(mat.normal_texture, None);
    }

    #[test]
    fn render_graph_orders_writers_before_readers_and_emits_barriers() {
        let mut b = RenderGraphBuilder::new();
        b.add_resource(
            "gbuffer",
            sample_desc(ResourceKind::Color, ResourceState::Present),
        )
        .unwrap();
        let mut swap_desc = sample_desc(ResourceKind::Color, ResourceState::Present);
        swap_desc.present = true;
        b.add_resource("swap", swap_desc).unwrap();
        // Регистрация в обратном порядке зависимостей.
        b.add_pass(PassDesc {
            name: "composite".into(),
            reads: vec!["gbuffer".into()],
            writes: vec!["swap".into()],
        })
        .unwrap();
        b.add_pass(PassDesc {
            name: "geometry".into(),
            reads: vec![],
            writes: vec!["gbuffer".into()],
        })
        .unwrap();
        let graph = b.build().unwrap();
        assert_eq!(graph.pass_names(), vec!["geometry", "composite"]);
        // Внутрикадровые переходы живут в barriers_before запланированных пассов.
        let frame_barriers: Vec<&ResourceBarrier> = graph
            .passes
            .iter()
            .flat_map(|p| p.barriers_before.iter())
            .collect();
        assert!(
            frame_barriers
                .iter()
                .any(|b| b.resource == "gbuffer" && b.to == ResourceState::RenderTarget)
        );
        assert!(
            frame_barriers
                .iter()
                .any(|b| b.resource == "gbuffer" && b.to == ResourceState::ShaderRead)
        );
        assert!(
            frame_barriers
                .iter()
                .any(|b| b.resource == "swap" && b.to == ResourceState::RenderTarget)
        );
        // Present-переход — только финальный, только для swapchain-ресурса.
        assert_eq!(
            graph.present_barriers(),
            vec![ResourceBarrier {
                resource: "swap".to_string(),
                from: ResourceState::RenderTarget,
                to: ResourceState::Present,
            }]
        );
        assert_eq!(
            graph.final_states(),
            vec![
                ("gbuffer".to_string(), ResourceState::ShaderRead),
                ("swap".to_string(), ResourceState::RenderTarget),
            ]
        );
    }

    #[test]
    fn present_barriers_skip_already_present_and_offscreen() {
        let mut b = RenderGraphBuilder::new();
        let mut untouched = sample_desc(ResourceKind::Color, ResourceState::Present);
        untouched.present = true;
        b.add_resource("untouched", untouched).unwrap();
        let mut read_only = sample_desc(ResourceKind::Color, ResourceState::RenderTarget);
        read_only.present = true;
        b.add_resource("read_only", read_only).unwrap();
        b.add_resource(
            "depth",
            sample_desc(ResourceKind::Depth, ResourceState::Present),
        )
        .unwrap();
        b.add_pass(PassDesc {
            name: "copy".into(),
            reads: vec!["read_only".into()],
            writes: vec!["depth".into()],
        })
        .unwrap();
        let graph = b.build().unwrap();
        // untouched уже в Present — барьера нет; depth — не present-ресурс.
        assert_eq!(
            graph.present_barriers(),
            vec![ResourceBarrier {
                resource: "read_only".to_string(),
                from: ResourceState::ShaderRead,
                to: ResourceState::Present,
            }]
        );
    }

    #[test]
    fn render_graph_detects_cycles_and_unknown_resources() {
        let mut b = RenderGraphBuilder::new();
        b.add_resource(
            "a",
            sample_desc(ResourceKind::Color, ResourceState::Present),
        )
        .unwrap();
        b.add_resource(
            "b",
            sample_desc(ResourceKind::Color, ResourceState::Present),
        )
        .unwrap();
        assert!(matches!(
            b.add_resource(
                "a",
                sample_desc(ResourceKind::Color, ResourceState::Present)
            ),
            Err(GraphError::DuplicateResource(_))
        ));
        b.add_pass(PassDesc {
            name: "p1".into(),
            reads: vec!["b".into()],
            writes: vec!["a".into()],
        })
        .unwrap();
        b.add_pass(PassDesc {
            name: "p2".into(),
            reads: vec!["a".into()],
            writes: vec!["b".into()],
        })
        .unwrap();
        assert!(matches!(b.build(), Err(GraphError::Cycle(_))));

        let mut b2 = RenderGraphBuilder::new();
        assert!(matches!(
            b2.add_pass(PassDesc {
                name: "x".into(),
                reads: vec!["missing".into()],
                writes: vec![],
            }),
            Err(GraphError::UnknownResource(_))
        ));
    }

    #[test]
    fn material_instances_override_and_permutations_cache() {
        let mut reg = MaterialRegistry::new();
        let id = reg.register(
            Material::new("hero")
                .with_albedo(Vec3::ONE)
                .with_pbr(0.0, 1.0),
        );
        let plain = reg.instance(id, MaterialOverrides::default());
        let fancy = reg.instance(
            id,
            MaterialOverrides {
                metallic: Some(0.9),
                roughness: Some(0.2),
                ..Default::default()
            },
        );
        assert_eq!(reg.resolve(&plain).unwrap().metallic, 0.0);
        assert_eq!(reg.resolve(&fancy).unwrap().metallic, 0.9);
        assert_eq!(reg.resolve(&fancy).unwrap().roughness, 0.2);

        let p0 = ShaderPermutation::new();
        let p_shadows = ShaderPermutation::new().with("SHADOWS").with("CSM");
        let a = reg.program_for(id, &p0);
        let a2 = reg.program_for(id, &p0);
        let b = reg.program_for(id, &p_shadows);
        assert_eq!(a, a2);
        assert_ne!(a, b);
        let stats = reg.permutation_stats();
        assert_eq!((stats.programs, stats.hits, stats.misses), (2, 1, 2));
    }

    #[test]
    fn lighting_directional_and_point_attenuation() {
        let mat = Material::new("m").with_albedo(Vec3::ONE);
        let scene = LightingScene {
            lights: vec![Light::Directional {
                color: Vec3::ONE,
                intensity: 1.0,
                direction: Vec3::new(0.0, -1.0, 0.0),
            }],
            ambient: Vec3::splat(0.1),
        };
        let lit = illuminate(&scene, Vec3::ZERO, Vec3::Y, Vec3::Y, &mat);
        assert!(
            lit.x > 1.0,
            "diffuse+specular+ambient > 1 expected, got {lit:?}"
        );
        let back = illuminate(&scene, Vec3::ZERO, -Vec3::Y, Vec3::Y, &mat);
        assert!(
            (back.x - 0.1).abs() < 1e-6,
            "обратная нормаль — только ambient: {back:?}"
        );

        let near_scene = LightingScene {
            lights: vec![Light::Point {
                color: Vec3::ONE,
                intensity: 1.0,
                position: Vec3::new(0.0, 1.0, 0.0),
                range: 10.0,
            }],
            ambient: Vec3::ZERO,
        };
        let far_scene = LightingScene {
            lights: vec![Light::Point {
                color: Vec3::ONE,
                intensity: 1.0,
                position: Vec3::new(0.0, 9.0, 0.0),
                range: 10.0,
            }],
            ambient: Vec3::ZERO,
        };
        let near = illuminate(&near_scene, Vec3::ZERO, Vec3::Y, Vec3::Y, &mat);
        let far = illuminate(&far_scene, Vec3::ZERO, Vec3::Y, Vec3::Y, &mat);
        assert!(
            near.x > far.x && far.x > 0.0,
            "near={} far={}",
            near.x,
            far.x
        );
    }

    #[test]
    fn lod_and_tonemap_math() {
        let lod = LodSet::new(vec![10.0, 30.0, 100.0]);
        assert_eq!(lod.select(5.0), 0);
        assert_eq!(lod.select(15.0), 1);
        assert_eq!(lod.select(50.0), 2);
        assert_eq!(lod.select(500.0), 3);

        assert_eq!(reinhard_tonemap(0.0), 0.0);
        assert!((reinhard_tonemap(1.0) - 0.5).abs() < 1e-7);
        assert_eq!(aces_tonemap(0.0), 0.0);
        assert!(aces_tonemap(10.0) <= 1.0 && aces_tonemap(10.0) > aces_tonemap(1.0));
        let post = PostProcessSettings {
            exposure: 2.0,
            tonemap: TonemapMode::Reinhard,
        };
        // hdr 0.5 * exposure 2 = 1 -> reinhard 0.5
        assert!((post.apply(Vec3::splat(0.5)).x - 0.5).abs() < 1e-6);
    }

    #[test]
    fn prepare_culls_sorts_and_assigns_lods() {
        let mut world = World::new();
        let e1 = world.spawn();
        let e2 = world.spawn();
        let e3 = world.spawn();
        let proj = ferrum_core::math::Mat4::perspective_rh(1.0, 1.0, 0.1, 100.0);
        let frustum = Frustum::from_view_projection(&proj);
        let mut renderer = Renderer::new();
        renderer.set_lod_set(7, LodSet::new(vec![10.0]));
        let items = vec![
            DrawItemInput {
                entity: e2,
                material_id: 7,
                bounds: Aabb::new(Vec3::new(-1.0, -1.0, -30.0), Vec3::new(1.0, 1.0, -25.0)),
            },
            DrawItemInput {
                entity: e1,
                material_id: 7,
                bounds: Aabb::new(Vec3::new(-1.0, -1.0, -5.0), Vec3::new(1.0, 1.0, -2.0)),
            },
            DrawItemInput {
                entity: e3,
                material_id: 3,
                // Позади камеры — отсекается.
                bounds: Aabb::new(Vec3::new(-1.0, -1.0, 5.0), Vec3::new(1.0, 1.0, 10.0)),
            },
        ];
        let frame = renderer.prepare(&items, &frustum, Vec3::ZERO);
        assert_eq!(frame.culled, 1);
        assert_eq!(frame.draws.len(), 2);
        // Сортировка по материалу: оба 7, внутри — по lod (ближний e1 lod0 первым).
        assert_eq!(frame.draws[0].entity, e1);
        assert_eq!(frame.draws[0].lod, 0);
        assert_eq!(frame.draws[1].entity, e2);
        assert_eq!(frame.draws[1].lod, 1);
    }

    #[test]
    fn cascade_splits_are_monotonic_and_end_at_far() {
        let splits = cascade_splits(1.0, 101.0, 4, 0.5);
        assert_eq!(splits.len(), 4);
        assert_eq!(*splits.last().unwrap(), 101.0);
        assert!(splits.windows(2).all(|w| w[1] > w[0]), "{splits:?}");
        assert!(splits[0] > 1.0);
        // lambda=1 must be pure geometric spacing.
        let log_splits = cascade_splits(1.0, 100.0, 2, 1.0);
        assert!((log_splits[0] - 10.0).abs() < 1e-4, "{log_splits:?}");
        assert_eq!(cascade_splits(0.0, 10.0, 3, 0.5), vec![10.0]);
    }

    #[test]
    fn shadow_bounds_snap_and_pcf() {
        let corners = vec![
            Vec3::new(-1.0, -1.0, -2.0),
            Vec3::new(1.0, 1.0, -2.0),
            Vec3::new(-1.0, -1.0, -4.0),
            Vec3::new(1.0, 1.0, -4.0),
        ];
        let (center, radius) = fit_shadow_bounds(&corners, 0.5);
        assert_eq!(center, Vec3::new(0.0, 0.0, -3.0));
        // Farthest corner distance sqrt(1+1+1)=1.732 + padding 0.5.
        assert!((radius - 2.232).abs() < 1e-3, "radius={radius}");
        assert_eq!(fit_shadow_bounds(&[], 1.0), (Vec3::ZERO, 0.0));

        let light_dir = Vec3::new(0.0, -1.0, 0.0);
        let snapped = texel_snapped_center(
            Vec3::new(0.3, 5.0, -3.2),
            light_dir,
            2.0,
            4, // texel = 1.0 world unit
        );
        // Snapping moves right/up components by < 1 texel, forward untouched.
        assert!((snapped - Vec3::new(0.3, 5.0, -3.2)).length() <= 1.5);
        assert_eq!(snapped.y, 5.0);

        assert_eq!(shadow_bias(Vec3::Y, Vec3::Y, 2.0, 0.1), 0.0);
        assert!((shadow_bias(Vec3::X, Vec3::Y, 2.0, 0.1) - 0.2).abs() < 1e-6);

        let samples = [0.5, 0.5, 0.9];
        assert!((pcf_visibility(&samples, 0.6, 0.05) - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(pcf_visibility(&samples, 0.4, 0.05), 1.0);
        assert_eq!(pcf_visibility(&[], 0.9, 0.0), 1.0);
    }

    #[test]
    fn plan_cascades_fits_each_band() {
        // Synthetic camera looking down -Z: slice corners span a box.
        let slice = |near: f32, far: f32| {
            vec![
                Vec3::new(-near, -near, -far),
                Vec3::new(near, near, -far),
                Vec3::new(-near, -near, -near),
                Vec3::new(near, near, -near),
            ]
        };
        let cascades = plan_cascades(
            &CascadePlanParams {
                near: 1.0,
                far: 100.0,
                count: 3,
                lambda: 0.0,
                light_dir: Vec3::new(0.0, -1.0, 0.0),
                map_size: 256,
                padding: 0.0,
            },
            &slice,
        );
        assert_eq!(cascades.len(), 3);
        assert_eq!(cascades[2].split_distance, 100.0);
        assert!(cascades.windows(2).all(|w| w[1].radius > w[0].radius));
        assert!(cascades.iter().all(|c| c.radius > 0.0));
    }

    #[test]
    fn shadowed_lighting_scales_directional_only() {
        let mat = Material::new("m").with_albedo(Vec3::ONE);
        let scene = LightingScene {
            lights: vec![Light::Directional {
                color: Vec3::ONE,
                intensity: 1.0,
                direction: Vec3::new(0.0, -1.0, 0.0),
            }],
            ambient: Vec3::splat(0.1),
        };
        let in_shadow = illuminate_shadowed(&scene, Vec3::ZERO, Vec3::Y, Vec3::Y, &mat, 0.0);
        assert!(
            (in_shadow.x - 0.1).abs() < 1e-6,
            "только ambient: {in_shadow:?}"
        );
        let lit = illuminate_shadowed(&scene, Vec3::ZERO, Vec3::Y, Vec3::Y, &mat, 1.0);
        assert!(lit.x > in_shadow.x);
    }

    #[test]
    fn post_chain_bloom_vignette_saturation() {
        assert_eq!(vignette_factor((0.5, 0.5), 0.8), 1.0);
        assert!((vignette_factor((0.0, 0.0), 0.8) - 0.2).abs() < 1e-6);
        assert_eq!(vignette_factor((0.0, 0.0), 0.0), 1.0);

        let gray = adjust_saturation(Vec3::new(1.0, 0.0, 0.0), 0.0);
        assert!((gray.x - gray.y).abs() < 1e-6 && (gray.y - gray.z).abs() < 1e-6);
        assert!((gray.x - 0.2126).abs() < 1e-6);
        assert_eq!(adjust_saturation(Vec3::X, 1.0), Vec3::X);

        let bloom = BloomSettings {
            threshold: 1.0,
            strength: 0.5,
        };
        assert_eq!(bloom_add(Vec3::splat(0.5), &bloom), Vec3::ZERO);
        let added = bloom_add(Vec3::splat(2.0), &bloom);
        assert!(added.x > 0.0 && added.x < 2.0, "мягкий порог: {added:?}");

        let chain = PostChain::default();
        assert_eq!(chain.apply_pixel(Vec3::ZERO, (0.5, 0.5)), Vec3::ZERO);
        let descs = chain.pass_descs();
        let names: Vec<&str> = descs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["bloom_down", "bloom_blur", "composite"]);
        let flat = PostChain {
            bloom: BloomSettings {
                threshold: 1.0,
                strength: 0.0,
            },
            ..Default::default()
        };
        assert_eq!(flat.pass_descs().len(), 1);
        assert_eq!(flat.pass_descs()[0].name, "composite");
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn sprite_prepare_empty_and_bad_viewport() {
        let batch = SpriteBatch::new();
        let prepared = batch.prepare(800.0, 600.0);
        assert!(prepared.vertices.is_empty() && prepared.runs.is_empty());
        let mut batch = SpriteBatch::new();
        batch.push(7, Sprite::new(0.0, 0.0, 10.0, 10.0));
        assert!(batch.prepare(0.0, 100.0).vertices.is_empty());
        assert!(batch.prepare(100.0, f32::NAN).vertices.is_empty());
        assert_eq!(batch.len(), 1);
        batch.clear();
        assert!(batch.is_empty());
    }

    #[test]
    fn sprite_prepare_fullscreen_quad_ndc() {
        let mut batch = SpriteBatch::new();
        batch.push(
            7,
            Sprite::new(0.0, 0.0, 200.0, 100.0).with_uv(0.25, 0.5, 0.75, 1.0),
        );
        let prepared = batch.prepare(200.0, 100.0);
        assert_eq!(prepared.vertices.len(), 4);
        assert_eq!(prepared.indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(
            prepared.runs,
            vec![BatchRun {
                texture: 7,
                first_index: 0,
                index_count: 6
            }]
        );
        // TL, TR, BR, BL — y flipped from pixel space, uv preserved.
        let expected_pos = [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]];
        let expected_uv = [[0.25, 0.5], [0.75, 0.5], [0.75, 1.0], [0.25, 1.0]];
        for ((vertex, pos), uv) in prepared
            .vertices
            .iter()
            .zip(expected_pos.iter())
            .zip(expected_uv.iter())
        {
            assert!(approx(vertex.position[0], pos[0]) && approx(vertex.position[1], pos[1]));
            assert_eq!(vertex.uv, *uv);
            assert_eq!(vertex.color, [1.0, 1.0, 1.0, 1.0]);
        }
    }

    #[test]
    fn sprite_prepare_rotation_quarter_turn() {
        let mut batch = SpriteBatch::new();
        batch.push(
            3,
            Sprite::new(40.0, 40.0, 20.0, 10.0).with_rotation(std::f32::consts::FRAC_PI_2),
        );
        let prepared = batch.prepare(100.0, 100.0);
        // TL local (-10,-5) rotated +90° -> (5,-10); center pixel (50,45)
        // -> pixel (55,35) -> NDC (0.1, 0.3).
        let tl = prepared.vertices[0].position;
        assert!(approx(tl[0], 0.1) && approx(tl[1], 0.3), "tl={tl:?}");
    }

    #[test]
    fn sprite_prepare_groups_by_texture() {
        let mut batch = SpriteBatch::new();
        batch.push(10, Sprite::new(0.0, 0.0, 8.0, 8.0));
        batch.push(20, Sprite::new(8.0, 0.0, 8.0, 8.0));
        batch.push(10, Sprite::new(16.0, 0.0, 8.0, 8.0));
        let prepared = batch.prepare(64.0, 64.0);
        assert_eq!(prepared.vertices.len(), 12);
        assert_eq!(prepared.indices.len(), 18);
        assert_eq!(
            prepared.runs,
            vec![
                BatchRun {
                    texture: 10,
                    first_index: 0,
                    index_count: 12
                },
                BatchRun {
                    texture: 20,
                    first_index: 12,
                    index_count: 6
                },
            ]
        );
        // Texture 10's second sprite follows its first in the vertex buffer.
        assert_eq!(prepared.indices[6], 4);
    }

    #[test]
    fn sprite_vertex_bytes_layout() {
        let bytes = sprite_vertices_to_bytes(&[SpriteVertex::new(
            [1.0, -2.0],
            [0.5, 0.25],
            [1.0, 0.0, 0.0, 1.0],
        )]);
        assert_eq!(bytes.len(), SPRITE_VERTEX_STRIDE as usize);
        let first = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let second = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
        assert_eq!((first, second), (1.0, -2.0));
    }
}
