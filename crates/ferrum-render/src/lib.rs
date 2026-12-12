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

use std::collections::{BTreeSet, HashMap};

use ferrum_assets::AssetId;
use ferrum_core::ecs::Entity;
use ferrum_core::math::{Aabb, Frustum, Vec3};
use ferrum_facade::FacadeError;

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

#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    pub albedo: Vec3,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: Vec3,
    pub alpha: f32,
    pub albedo_texture: Option<AssetId>,
    pub normal_texture: Option<AssetId>,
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
            albedo_texture: None,
            normal_texture: None,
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
}
