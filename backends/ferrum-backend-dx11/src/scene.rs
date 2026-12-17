//! Indexed mesh rendering, SM4 deferred lighting and depth shadows.
//! Matrices use column-major order. All meshes and targets live on the device.
use super::platform::compile_hlsl;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
    D3D_SRV_DIMENSION_TEXTURE2D, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{BOOL, PCSTR, Result};

pub type Matrix = [[f32; 4]; 4];
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub color: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Frame {
    pub camera: Matrix,
    pub inverse_camera: Matrix,
    pub sun_camera: Matrix,
    pub eye: [f32; 4],
    pub sun: [f32; 4],
    pub size: [f32; 4],
    pub lamp: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Object {
    pub model: Matrix,
    pub normal: Matrix,
    /// Metal, roughness, surface (negative water, zero solid, positive unlit), bump.
    pub material: [f32; 4],
}
/// A tighter orthographic sun projection with the same light direction as Frame.
#[derive(Clone, Copy)]
pub struct Cascade {
    pub camera: Matrix,
    pub distance: f32,
    pub fade: f32,
}

/// Both passes are opt-in. World units are shared with the camera.
#[derive(Clone, Copy, Default)]
pub struct Effects {
    pub cascade: Option<Cascade>,
    pub ao_radius: f32,
    pub ao_strength: f32,
}

/// Optional SM4 shading. Bounce needs AO, scattering needs a sun depth pass.
#[derive(Clone, Copy, Default)]
pub struct Environment {
    pub seconds: f32,
    pub bounce: f32,
    pub pbr: bool,
    pub haze: f32,
}

#[repr(C)]
struct Uniforms {
    frame: Frame,
    near: Matrix,
    environment: [f32; 4],
    quality: [f32; 4],
}

pub struct Mesh {
    cacheable: bool,
    vb: ID3D11Buffer,
    ib: ID3D11Buffer,
    count: u32,
    camera_start: u32,
    min: [f32; 3],
    max: [f32; 3],
}
pub struct Draw<'a> {
    pub mesh: &'a Mesh,
    pub object: Object,
    pub casts_shadow: bool,
}
#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub visible: u32,
    pub culled: u32,
    pub triangles: u64,
    pub shadow_triangles: u64,
}
struct Color {
    view: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
}
struct Depth {
    texture: ID3D11Texture2D,
    view: ID3D11DepthStencilView,
    srv: ID3D11ShaderResourceView,
}
impl Mesh {
    /// Skip a permanently occluded triangle prefix only in camera draws.
    /// All indices remain available to shadow casters. Zero restores full rendering.
    pub fn set_hidden_prefix(&mut self, triangles: u32) -> Result<()> {
        if triangles > self.count / 3 {
            return Err(invalid());
        }
        self.camera_start = triangles * 3;
        Ok(())
    }

    /// Mark a normally stationary caster. Transform changes still invalidate the map.
    pub fn set_static_caster(&mut self, enabled: bool) {
        self.cacheable = enabled;
    }
}

struct CachedDepth {
    previous: std::cell::Cell<Option<D3D11_VIEWPORT>>,
    map: Depth,
    vp: Matrix,
    // Holding the immutable vertex buffer prevents identity reuse after mesh deletion.
    keys: Vec<(ID3D11Buffer, Matrix)>,
}

#[derive(Clone, Copy)]
enum Pass {
    Geometry,
    All,
    Stationary,
    Moving,
}

pub struct Scene {
    cache_enabled: bool,
    cached: [Option<CachedDepth>; 2],
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    chain: Option<IDXGISwapChain>,
    target: ID3D11Texture2D,
    output: ID3D11RenderTargetView,
    width: u32,
    height: u32,
    res: u32,
    albedo: Color,
    normal: Color,
    lit: Color,
    depth: Depth,
    shadow: Depth,
    near: Option<Depth>,
    contact: Option<Color>,
    contact_ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    mesh_vs: ID3D11VertexShader,
    depth_vs: ID3D11VertexShader,
    restore_ps: ID3D11PixelShader,
    overwrite: ID3D11DepthStencilState,
    screen_vs: ID3D11VertexShader,
    mesh_ps: ID3D11PixelShader,
    light_ps: ID3D11PixelShader,
    display_ps: ID3D11PixelShader,
    frame: ID3D11Buffer,
    object: ID3D11Buffer,
    front_to_back: bool,
    opaque_order: Vec<(f32, usize)>,
    raster: ID3D11RasterizerState,
    linear: ID3D11SamplerState,
    compare: ID3D11SamplerState,
}
fn desc(w: u32, h: u32, format: DXGI_FORMAT, bind: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        Format: format,
        MipLevels: 1,
        ArraySize: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BindFlags: bind,
        ..Default::default()
    }
}
fn tex(dev: &ID3D11Device, d: D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
    let mut t = None;
    unsafe {
        dev.CreateTexture2D(&d, None, Some(&mut t))?;
    }
    Ok(t.unwrap())
}
fn rtv(dev: &ID3D11Device, t: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
    let mut out = None;
    unsafe {
        dev.CreateRenderTargetView(t, None, Some(&mut out))?;
    }
    Ok(out.unwrap())
}
fn color(dev: &ID3D11Device, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<Color> {
    let t = tex(
        dev,
        desc(
            w,
            h,
            fmt,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ),
    )?;
    let mut srv = None;
    unsafe {
        dev.CreateShaderResourceView(&t, None, Some(&mut srv))?;
    }
    Ok(Color {
        view: rtv(dev, &t)?,
        srv: srv.unwrap(),
    })
}
fn depth(dev: &ID3D11Device, w: u32, h: u32) -> Result<Depth> {
    let t = tex(
        dev,
        desc(
            w,
            h,
            DXGI_FORMAT_R32_TYPELESS,
            (D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ),
    )?;
    let ds = D3D11_DEPTH_STENCIL_VIEW_DESC {
        Format: DXGI_FORMAT_D32_FLOAT,
        ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    let mut view = None;
    let mut srv = None;
    let sd = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_FLOAT,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    unsafe {
        dev.CreateDepthStencilView(&t, Some(&ds), Some(&mut view))?;
        dev.CreateShaderResourceView(&t, Some(&sd), Some(&mut srv))?;
    }
    Ok(Depth {
        texture: t,
        view: view.unwrap(),
        srv: srv.unwrap(),
    })
}
fn invalid() -> windows::core::Error {
    windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG)
}
fn buffer<T>(
    dev: &ID3D11Device,
    bind: D3D11_BIND_FLAG,
    data: Option<&[T]>,
) -> Result<ID3D11Buffer> {
    let bytes = data.map_or(size_of::<T>(), std::mem::size_of_val);
    let d = D3D11_BUFFER_DESC {
        ByteWidth: bytes.try_into().map_err(|_| invalid())?,
        BindFlags: bind.0 as u32,
        Usage: if data.is_some() {
            D3D11_USAGE_IMMUTABLE
        } else {
            D3D11_USAGE_DEFAULT
        },
        ..Default::default()
    };
    let init = data.map(|v| D3D11_SUBRESOURCE_DATA {
        pSysMem: v.as_ptr().cast(),
        ..Default::default()
    });
    let mut out = None;
    unsafe {
        dev.CreateBuffer(&d, init.as_ref().map(std::ptr::from_ref), Some(&mut out))?;
    }
    Ok(out.unwrap())
}
fn project(m: &Matrix, p: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| m[0][i] * p[0] + m[1][i] * p[1] + m[2][i] * p[2] + m[3][i] * p[3])
}
fn visible(d: &Draw<'_>, vp: &Matrix) -> bool {
    let mut shared = 63u8;
    for i in 0..8 {
        let mut p = [1.; 4];
        for (k, x) in p[..3].iter_mut().enumerate() {
            *x = if i & (1 << k) == 0 {
                d.mesh.min[k]
            } else {
                d.mesh.max[k]
            };
        }
        let [x, y, z, w] = project(vp, project(&d.object.model, p));
        shared &= (x < -w) as u8
            | ((x > w) as u8) << 1
            | ((y < -w) as u8) << 2
            | ((y > w) as u8) << 3
            | ((z < 0.) as u8) << 4
            | ((z > w) as u8) << 5;
        if shared == 0 {
            return true;
        }
    }
    false
}
// The input index makes equal depth keys stable even with an in-place sort.
fn sort_opaque(order: &mut [(f32, usize)]) {
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
}

#[test]
fn opaque_sort_preserves_depth_ties() {
    let mut order = [(0.8, 0), (0.3, 1), (0.8, 2), (0.1, 3), (0.3, 4)];
    sort_opaque(&mut order);
    assert_eq!(order.map(|entry| entry.1), [3, 1, 4, 0, 2]);
}

impl Scene {
    /// Enable approximate front-to-back ordering for opaque camera draws.
    /// Leave disabled for coplanar overlays that rely on submission order.
    /// The scratch buffer grows only when the visible draw count increases.
    pub fn set_front_to_back(&mut self, enabled: bool) {
        self.front_to_back = enabled;
    }

    fn prepare_opaque(&mut self, draws: &[Draw<'_>], vp: &Matrix, stats: &mut Stats) {
        self.opaque_order.clear();
        for (index, d) in draws.iter().enumerate() {
            if !visible(d, vp) {
                stats.culled += 1;
                continue;
            }
            let mut center = [1.; 4];
            for (k, x) in center[..3].iter_mut().enumerate() {
                *x = 0.5 * (d.mesh.min[k] + d.mesh.max[k]);
            }
            let [_, _, z, w] = project(vp, project(&d.object.model, center));
            let depth = if w > 0. { (z / w).clamp(0., 1.) } else { 0. };
            self.opaque_order.push((depth.abs(), index));
        }
        sort_opaque(&mut self.opaque_order);
    }

    /// Offscreen SM4 reference device for CI. Never chosen automatically on hardware.
    pub fn warp(w: u32, h: u32, res: u32) -> Result<Self> {
        Self::new(None, w, h, res)
    }
    /// # Safety
    /// The HWND must belong to the caller and outlive the renderer.
    pub unsafe fn window(hwnd: HWND, w: u32, h: u32, res: u32) -> Result<Self> {
        Self::new(Some(hwnd), w, h, res)
    }
    fn new(hwnd: Option<HWND>, w: u32, h: u32, res: u32) -> Result<Self> {
        if w == 0 || h == 0 || res == 0 || w > 8192 || h > 8192 || res > 4096 {
            return Err(invalid());
        }
        let mut dev = None;
        let mut ctx = None;
        unsafe {
            let driver = if hwnd.is_some() {
                D3D_DRIVER_TYPE_HARDWARE
            } else {
                D3D_DRIVER_TYPE_WARP
            };
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&[D3D_FEATURE_LEVEL_10_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let dev = dev.unwrap();
            let ctx = ctx.unwrap();
            let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
            let mut chain: Option<IDXGISwapChain> = None;
            let target = if let Some(window) = hwnd {
                let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
                let swap = DXGI_SWAP_CHAIN_DESC {
                    BufferDesc: DXGI_MODE_DESC {
                        Width: w,
                        Height: h,
                        Format: fmt,
                        ..Default::default()
                    },
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    OutputWindow: window,
                    Windowed: BOOL(1),
                    SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
                    ..Default::default()
                };
                factory.CreateSwapChain(&dev, &swap, &mut chain).ok()?;
                chain.as_ref().unwrap().GetBuffer(0)?
            } else {
                tex(&dev, desc(w, h, fmt, D3D11_BIND_RENDER_TARGET.0 as u32))?
            };
            let source = include_str!("scene.hlsl").replace(
                "// ENVIRONMENT_MODULES",
                concat!(
                    include_str!("water.hlsl"),
                    "\n",
                    include_str!("pbr.hlsl"),
                    "\n",
                    include_str!("atmosphere.hlsl")
                ),
            );
            let vs = |entry: &'static [u8]| -> Result<_> {
                let code = compile_hlsl(&source, entry, b"vs_4_0\0").map_err(|_| invalid())?;
                let mut out = None;
                dev.CreateVertexShader(&code, None, Some(&mut out))?;
                Ok((out.unwrap(), code))
            };
            let ps = |entry: &'static [u8]| -> Result<_> {
                let code = compile_hlsl(&source, entry, b"ps_4_0\0").map_err(|_| invalid())?;
                let mut out = None;
                dev.CreatePixelShader(&code, None, Some(&mut out))?;
                Ok(out.unwrap())
            };
            let (mesh_vs, code) = vs(b"MeshVS\0")?;
            let depth_vs = vs(b"DepthVS\0")?.0;
            let screen_vs = vs(b"ScreenVS\0")?.0;
            let mesh_ps = ps(b"MeshPS\0")?;
            let light_ps = ps(b"LightPS\0")?;
            let display_ps = ps(b"DisplayPS\0")?;
            let mut layout = None;
            let elements = [
                (c"POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT),
                (c"NORMAL", 12, DXGI_FORMAT_R32G32B32_FLOAT),
                (c"COLOR", 24, DXGI_FORMAT_R32G32B32A32_FLOAT),
            ]
            .map(|(name, offset, format)| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                Format: format,
                AlignedByteOffset: offset,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                ..Default::default()
            });
            dev.CreateInputLayout(&elements, &code, Some(&mut layout))?;
            let mut overwrite = None;
            dev.CreateDepthStencilState(
                &D3D11_DEPTH_STENCIL_DESC {
                    DepthEnable: BOOL(1),
                    DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D11_COMPARISON_ALWAYS,
                    ..Default::default()
                },
                Some(&mut overwrite),
            )?;
            let mut raster = None;
            dev.CreateRasterizerState(
                &D3D11_RASTERIZER_DESC {
                    FillMode: D3D11_FILL_SOLID,
                    CullMode: D3D11_CULL_NONE,
                    DepthClipEnable: BOOL(1),
                    ..Default::default()
                },
                Some(&mut raster),
            )?;
            let sampler = |filter| -> Result<_> {
                let mut out = None;
                dev.CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: filter,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        ComparisonFunc: D3D11_COMPARISON_LESS_EQUAL,
                        MaxAnisotropy: 1,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    Some(&mut out),
                )?;
                Ok(out.unwrap())
            };
            Ok(Self {
                output: rtv(&dev, &target)?,
                target,
                chain,
                width: w,
                height: h,
                res,
                albedo: color(&dev, w, h, fmt)?,
                normal: color(&dev, w, h, fmt)?,
                lit: color(&dev, w, h, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
                depth: depth(&dev, w, h)?,
                shadow: depth(&dev, res, res)?,
                near: None,
                cache_enabled: false,
                cached: [None, None],
                contact: None,
                contact_ps: ps(b"ContactPS\0")?,
                frame: buffer::<Uniforms>(&dev, D3D11_BIND_CONSTANT_BUFFER, None)?,
                object: buffer::<Object>(&dev, D3D11_BIND_CONSTANT_BUFFER, None)?,
                mesh_vs,
                depth_vs,
                restore_ps: ps(b"RestoreDepthPS\0")?,
                screen_vs,
                mesh_ps,
                light_ps,
                display_ps,
                front_to_back: false,
                opaque_order: Vec::new(),
                raster: raster.unwrap(),
                overwrite: overwrite.unwrap(),
                layout: layout.unwrap(),
                linear: sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
                compare: sampler(D3D11_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT)?,
                dev,
                ctx,
            })
        }
    }
    pub fn upload(&self, v: &[Vertex], i: &[u32]) -> Result<Mesh> {
        if v.is_empty()
            || i.is_empty()
            || i.len() % 3 != 0
            || i.iter().any(|&x| x as usize >= v.len())
        {
            return Err(invalid());
        }
        let mut min = v[0].position;
        let mut max = min;
        for p in v {
            for k in 0..3 {
                min[k] = min[k].min(p.position[k]);
                max[k] = max[k].max(p.position[k]);
            }
        }
        Ok(Mesh {
            cacheable: false,
            vb: buffer(&self.dev, D3D11_BIND_VERTEX_BUFFER, Some(v))?,
            ib: buffer(&self.dev, D3D11_BIND_INDEX_BUFFER, Some(i))?,
            count: i.len() as u32,
            camera_start: 0,
            min,
            max,
        })
    }
    /// Optional lower detail for a single contiguous material. Build on load,
    /// never in the frame loop. A cell retains its first vertex attributes.
    pub fn clustered(&self, v: &[Vertex], i: &[u32], cell: f32) -> Result<Option<Mesh>> {
        if !cell.is_finite() || cell <= 0. || i.len() % 3 != 0 {
            return Err(invalid());
        }
        let mut cells = std::collections::HashMap::new();
        let mut vertices = Vec::new();
        let mut indices = Vec::with_capacity(i.len());
        for tri in i.chunks_exact(3) {
            let mut remap = [0; 3];
            for (slot, &index) in remap.iter_mut().zip(tri) {
                let vertex = *v.get(index as usize).ok_or_else(invalid)?;
                let key = vertex.position.map(|x| (x / cell).floor() as i32);
                *slot = *cells.entry(key).or_insert_with(|| {
                    vertices.push(vertex);
                    (vertices.len() - 1) as u32
                });
            }
            let [a, b, c] = remap;
            if a != b && b != c && a != c {
                indices.extend_from_slice(&remap);
            }
        }
        if indices.is_empty() || indices.len() == i.len() {
            return Ok(None);
        }
        self.upload(&vertices, &indices).map(Some)
    }

    fn viewport(&self, w: u32, h: u32) {
        unsafe {
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: w as f32,
                Height: h as f32,
                MaxDepth: 1.,
                ..Default::default()
            }]));
        }
    }
    /// Opt in to one extra D32 surface per active cascade. Disable to release them.
    pub fn set_shadow_cache(&mut self, enabled: bool) {
        self.cache_enabled = enabled;
        if !enabled {
            self.cached = [None, None];
        }
    }

    fn prepare_depth(&mut self, slot: usize, vp: Matrix, draws: &[Draw<'_>]) -> Result<bool> {
        let stationary = || draws.iter().filter(|d| d.casts_shadow && d.mesh.cacheable);
        if !self.cache_enabled || stationary().next().is_none() {
            self.cached[slot] = None;
            return Ok(false);
        }
        if let Some(cache) = &self.cached[slot] {
            let current = stationary().map(|d| (&d.mesh.vb, d.object.model));
            let saved = cache.keys.iter().map(|(vb, m)| (vb, *m));
            if cache.vp == vp && current.eq(saved) {
                return Ok(false);
            }
        }
        if self.cached[slot].is_none() {
            self.cached[slot] = Some(CachedDepth {
                previous: std::cell::Cell::new(None),
                map: depth(&self.dev, self.res, self.res)?,
                vp,
                keys: Vec::new(),
            });
        }
        let cache = self.cached[slot].as_mut().unwrap();
        cache.vp = vp;
        cache.keys.clear();
        let keys = stationary().map(|d| (d.mesh.vb.clone(), d.object.model));
        cache.keys.extend(keys);
        Ok(true)
    }

    // Bound the region that moving casters can overwrite. Near the projection
    // singularity the only conservative answer is the entire surface.
    fn damage(&self, draws: &[Draw<'_>], vp: &Matrix) -> Option<D3D11_VIEWPORT> {
        let r = self.res as f32;
        let (mut left, mut top, mut right, mut bottom) = (r, r, 0.0_f32, 0.0_f32);
        for d in draws.iter().filter(|d| d.casts_shadow && !d.mesh.cacheable) {
            for i in 0..8 {
                let mut p = [1.; 4];
                for (k, v) in p[..3].iter_mut().enumerate() {
                    *v = if i & (1 << k) == 0 {
                        d.mesh.min[k]
                    } else {
                        d.mesh.max[k]
                    };
                }
                let [x, y, _, w] = project(vp, project(&d.object.model, p));
                if w <= 0.0001 || !w.is_finite() || !x.is_finite() || !y.is_finite() {
                    return Some(self.full_shadow());
                }
                let x = (1. + x / w) * (0.5 * r);
                let y = (1. - y / w) * (0.5 * r);
                left = left.min(x.floor() - 2.).max(0.);
                top = top.min(y.floor() - 2.).max(0.);
                right = right.max(x.ceil() + 2.).min(r);
                bottom = bottom.max(y.ceil() + 2.).min(r);
            }
        }
        (right > left && bottom > top).then_some(D3D11_VIEWPORT {
            TopLeftX: left,
            TopLeftY: top,
            Width: right - left,
            Height: bottom - top,
            MaxDepth: 1.,
            ..Default::default()
        })
    }

    fn full_shadow(&self) -> D3D11_VIEWPORT {
        D3D11_VIEWPORT {
            Width: self.res as f32,
            Height: self.res as f32,
            MaxDepth: 1.,
            ..Default::default()
        }
    }

    fn sun_pass(
        &self,
        slot: usize,
        dirty: bool,
        draws: &[Draw<'_>],
        vp: &Matrix,
        stats: &mut Stats,
    ) {
        let c = &self.ctx;
        let target = if slot == 0 {
            &self.shadow
        } else {
            self.near.as_ref().unwrap()
        };
        unsafe {
            if let Some(cache) = &self.cached[slot] {
                if dirty {
                    let view = &cache.map.view;
                    c.OMSetRenderTargets(None, view);
                    c.ClearDepthStencilView(view, D3D11_CLEAR_DEPTH.0 as u32, 1., 0);
                    self.geometry(draws, vp, Pass::Stationary, stats);
                }
                // Feature level 10 cannot use a depth-stencil surface as a copy destination.
                c.OMSetRenderTargets(None, &target.view);
                let previous = cache.previous.replace(self.damage(draws, vp));
                let region = if dirty {
                    Some(self.full_shadow())
                } else {
                    previous
                };
                if let Some(rect) = region {
                    c.RSSetViewports(Some(&[rect]));
                    c.OMSetDepthStencilState(&self.overwrite, 0);
                    c.IASetInputLayout(None);
                    c.VSSetShader(&self.screen_vs, None);
                    c.PSSetShader(&self.restore_ps, None);
                    c.PSSetShaderResources(0, Some(&[Some(cache.map.srv.clone())]));
                    c.Draw(3, 0);
                    c.PSSetShaderResources(0, Some(&[None]));
                    c.PSSetShader(None, None);
                    c.VSSetShader(&self.depth_vs, None);
                    c.IASetInputLayout(&self.layout);
                    c.OMSetDepthStencilState(None, 0);
                    self.viewport(self.res, self.res);
                }
                self.geometry(draws, vp, Pass::Moving, stats);
            } else {
                c.OMSetRenderTargets(None, &target.view);
                c.ClearDepthStencilView(&target.view, D3D11_CLEAR_DEPTH.0 as u32, 1., 0);
                self.geometry(draws, vp, Pass::All, stats);
            }
        }
    }

    fn geometry(&self, draws: &[Draw<'_>], vp: &Matrix, pass: Pass, stats: &mut Stats) {
        let shadow = !matches!(pass, Pass::Geometry);
        let c = &self.ctx;
        let sorted = !shadow && self.front_to_back;
        let count = if sorted {
            self.opaque_order.len()
        } else {
            draws.len()
        };
        for i in 0..count {
            let index = if sorted { self.opaque_order[i].1 } else { i };
            let d = &draws[index];
            if matches!(pass, Pass::Moving) && d.mesh.cacheable {
                continue;
            }
            if matches!(pass, Pass::Stationary) && !d.mesh.cacheable {
                continue;
            }
            if shadow && !d.casts_shadow {
                continue;
            }
            if !sorted && !visible(d, vp) {
                if !shadow {
                    stats.culled += 1;
                }
                continue;
            }
            let start = if shadow { 0 } else { d.mesh.camera_start };
            if start == d.mesh.count {
                stats.culled += 1;
                continue;
            }
            unsafe {
                c.UpdateSubresource(
                    &self.object,
                    0,
                    None,
                    std::ptr::from_ref(&d.object).cast(),
                    0,
                    0,
                );
                c.IASetVertexBuffers(
                    0,
                    1,
                    Some([Some(d.mesh.vb.clone())].as_ptr()),
                    Some([size_of::<Vertex>() as u32].as_ptr()),
                    Some([0].as_ptr()),
                );
                c.IASetIndexBuffer(&d.mesh.ib, DXGI_FORMAT_R32_UINT, 0);
                c.DrawIndexed(d.mesh.count - start, start, 0);
            }
            if shadow {
                stats.shadow_triangles += u64::from(d.mesh.count / 3)
            } else {
                stats.triangles += u64::from((d.mesh.count - start) / 3);
                stats.visible += 1;
            }
        }
    }
    /// 1: albedo, 2: lighting, 3: shadowed, 4: post. No CPU readback.
    pub fn render(&mut self, f: Frame, draws: &[Draw<'_>], mode: u8) -> Result<Stats> {
        self.render_with(f, draws, mode, Effects::default())
    }

    /// Allocate optional targets on first use only. A plain render skips both passes.
    pub fn render_with(
        &mut self,
        f: Frame,
        draws: &[Draw<'_>],
        mode: u8,
        effects: Effects,
    ) -> Result<Stats> {
        self.render_environment(f, draws, mode, effects, Environment::default())
    }

    pub fn render_environment(
        &mut self,
        mut f: Frame,
        draws: &[Draw<'_>],
        mode: u8,
        effects: Effects,
        env: Environment,
    ) -> Result<Stats> {
        let mut cascade = effects.cascade.filter(|_| mode >= 3);
        if let Some(split) = &mut cascade {
            if !split.distance.is_finite() || split.distance <= 0. || !split.fade.is_finite() {
                return Err(invalid());
            }
            split.fade = split.fade.clamp(split.distance * 0.001, split.distance);
            if self.near.is_none() {
                self.near = Some(depth(&self.dev, self.res, self.res)?);
            }
        }
        let ao = mode >= 2 && effects.ao_radius > 0. && effects.ao_strength > 0.;
        let (aw, ah) = (self.width.div_ceil(2), self.height.div_ceil(2));
        if ao && self.contact.is_none() {
            self.contact = Some(color(&self.dev, aw, ah, DXGI_FORMAT_R16G16B16A16_FLOAT)?);
        }
        let far_dirty = mode >= 3 && self.prepare_depth(0, f.sun_camera, draws)?;
        let near_dirty = if let Some(split) = cascade {
            self.prepare_depth(1, split.camera, draws)?
        } else {
            false
        };
        let mut stats = Stats::default();
        if self.front_to_back {
            self.prepare_opaque(draws, &f.camera, &mut stats);
        }
        f.size = [
            1. / self.width as f32,
            1. / self.height as f32,
            1. / self.res as f32,
            mode.clamp(1, 4) as f32,
        ];
        let mut uniforms = Uniforms {
            frame: f,
            near: cascade.map_or(f.sun_camera, |s| s.camera),
            environment: [
                env.seconds,
                if ao { env.bounce } else { 0. },
                if env.pbr { 1. } else { 0. },
                if mode >= 3 { env.haze } else { 0. },
            ],
            quality: [
                if ao { effects.ao_radius } else { 0. },
                effects.ao_strength,
                cascade.map_or(0., |s| s.distance),
                cascade.map_or(0., |s| s.fade),
            ],
        };
        let c = &self.ctx;
        unsafe {
            let buffers = [Some(self.frame.clone()), Some(self.object.clone())];
            let update = |data: &Uniforms| {
                let ptr = std::ptr::from_ref(data).cast();
                c.UpdateSubresource(&self.frame, 0, None, ptr, 0, 0);
            };
            update(&uniforms);
            c.VSSetConstantBuffers(0, Some(&buffers));
            c.PSSetConstantBuffers(0, Some(&buffers));
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.IASetInputLayout(&self.layout);
            c.RSSetState(&self.raster);
            if mode >= 3 {
                self.viewport(self.res, self.res);
                c.VSSetShader(&self.depth_vs, None);
                c.PSSetShader(None, None);
                self.sun_pass(0, far_dirty, draws, &f.sun_camera, &mut stats);
                if let Some(split) = cascade {
                    uniforms.frame.sun_camera = split.camera;
                    update(&uniforms);
                    self.sun_pass(1, near_dirty, draws, &split.camera, &mut stats);
                    uniforms.frame.sun_camera = f.sun_camera;
                    update(&uniforms);
                }
            }
            self.viewport(self.width, self.height);
            c.OMSetRenderTargets(
                Some(&[
                    Some(self.albedo.view.clone()),
                    Some(self.normal.view.clone()),
                ]),
                &self.depth.view,
            );
            c.ClearDepthStencilView(&self.depth.view, D3D11_CLEAR_DEPTH.0 as u32, 1., 0);
            c.ClearRenderTargetView(&self.albedo.view, &[0.08, 0.12, 0.2, 1.]);
            c.ClearRenderTargetView(&self.normal.view, &[0.5, 0.5, 1., 1.]);
            c.VSSetShader(&self.mesh_vs, None);
            c.PSSetShader(&self.mesh_ps, None);
            self.geometry(draws, &f.camera, Pass::Geometry, &mut stats);
            c.IASetInputLayout(None);
            c.VSSetShader(&self.screen_vs, None);
            c.PSSetSamplers(
                0,
                Some(&[Some(self.linear.clone()), Some(self.compare.clone())]),
            );
            let contact = self.contact.as_ref().filter(|_| ao);
            if let Some(target) = contact {
                self.viewport(aw, ah);
                c.OMSetRenderTargets(Some(&[Some(target.view.clone())]), None);
                let sources = [
                    Some(self.albedo.srv.clone()),
                    Some(self.normal.srv.clone()),
                    Some(self.depth.srv.clone()),
                    Some(self.shadow.srv.clone()),
                ];
                c.PSSetShaderResources(0, Some(&sources));
                c.PSSetShader(&self.contact_ps, None);
                c.Draw(3, 0);
                self.viewport(self.width, self.height);
            }
            c.OMSetRenderTargets(Some(&[Some(self.lit.view.clone())]), None);
            c.PSSetShaderResources(
                0,
                Some(&[
                    Some(self.albedo.srv.clone()),
                    Some(self.normal.srv.clone()),
                    Some(self.depth.srv.clone()),
                    Some(self.shadow.srv.clone()),
                    cascade.map(|_| self.near.as_ref().unwrap().srv.clone()),
                    contact.map(|t| t.srv.clone()),
                ]),
            );
            c.PSSetShader(&self.light_ps, None);
            c.Draw(3, 0);
            c.OMSetRenderTargets(Some(&[Some(self.output.clone())]), None);
            let display = [Some(self.lit.srv.clone()), None, None, None, None, None];
            c.PSSetShaderResources(0, Some(&display));
            c.PSSetShader(&self.display_ps, None);
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
            if let Some(chain) = &self.chain {
                chain.Present(0, DXGI_PRESENT(0)).ok()?;
            }
        }
        Ok(stats)
    }
    /// Read back the far shadow depth for diagnostics, never on the frame path.
    pub fn shadow_pixels(&self) -> Result<Vec<u8>> {
        self.read_pixels(
            &self.shadow.texture,
            self.res,
            self.res,
            DXGI_FORMAT_R32_TYPELESS,
        )
    }
    fn read_pixels(
        &self,
        texture: &ID3D11Texture2D,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
    ) -> Result<Vec<u8>> {
        let mut d = desc(w, h, format, 0);
        d.Usage = D3D11_USAGE_STAGING;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let stage = tex(&self.dev, d)?;
        let row = w as usize * 4;
        let mut out = vec![0; row * h as usize];
        unsafe {
            self.ctx.CopyResource(&stage, texture);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            for (y, dst) in out.chunks_exact_mut(row).enumerate() {
                let src = m.pData.cast::<u8>().add(y * m.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row);
            }
            self.ctx.Unmap(&stage, 0);
        }
        Ok(out)
    }
    /// Diagnostic readback; stalls the GPU. Never called during interactive rendering.
    pub fn pixels(&self) -> Result<Vec<u8>> {
        self.read_pixels(
            &self.target,
            self.width,
            self.height,
            DXGI_FORMAT_R8G8B8A8_UNORM,
        )
    }
}
#[test]
fn warp_indexed_and_culled() {
    let mut s = Scene::warp(64, 64, 64).unwrap();
    let identity = [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [0., 0., 0., 1.],
    ];
    let vertices = [[-0.9, -0.9, 0.5], [0.9, -0.9, 0.5], [0., 0.9, 0.5]].map(|position| Vertex {
        position,
        normal: [0., 0., 1.],
        color: [1., 0., 0., 1.],
    });
    let mut mesh = s.upload(&vertices, &[0, 1, 2]).unwrap();
    mesh.set_static_caster(true);
    let frame = Frame {
        camera: identity,
        inverse_camera: identity,
        sun_camera: identity,
        eye: [0., 0., 2., 1.],
        sun: [0., 0., 1., 0.],
        size: [0.; 4],
        lamp: [1., 1., 1., 0.],
    };
    let mut draw = Draw {
        mesh: &mesh,
        object: Object {
            model: identity,
            normal: identity,
            material: [0., 1., 0., 0.],
        },
        casts_shadow: true,
    };
    for mode in 1..=4 {
        let st = s.render(frame, std::slice::from_ref(&draw), mode).unwrap();
        assert_eq!(st.triangles, 1);
        assert_eq!(st.shadow_triangles, u64::from(mode >= 3));
        let p = s.pixels().unwrap();
        assert!(p[(32 * 64 + 32) * 4] > 150);
    }
    let quality = Effects {
        cascade: Some(Cascade {
            camera: identity,
            distance: 3.,
            fade: 0.4,
        }),
        ao_radius: 0.5,
        ao_strength: 2.,
    };
    s.set_front_to_back(true);
    let list = std::slice::from_ref(&draw);
    let reference = s.pixels().unwrap();
    let enhanced = s.render_with(frame, list, 4, quality).unwrap();
    assert_eq!(enhanced.shadow_triangles, 2);
    assert!(s.near.is_some() && s.contact.is_some());
    assert_eq!(s.render(frame, list, 4).unwrap().shadow_triangles, 1);
    assert_eq!(s.pixels().unwrap(), reference);
    s.set_shadow_cache(true);
    let cold = s.render_with(frame, list, 4, quality).unwrap();
    let warm = s.render_with(frame, list, 4, quality).unwrap();
    assert_eq!((cold.shadow_triangles, warm.shadow_triangles), (2, 0));
    let mut changed = frame;
    changed.sun_camera[3][0] = 0.05;
    let refreshed = s.render_with(changed, list, 4, quality).unwrap();
    assert_eq!(refreshed.shadow_triangles, 1);
    draw.object.model[3][0] = 0.1;
    let moved = s.render(changed, std::slice::from_ref(&draw), 4).unwrap();
    assert_eq!(moved.shadow_triangles, 1);
    s.set_shadow_cache(false);
    assert!(s.cached.iter().all(Option::is_none));
    draw.object.model[3][0] = 4.;
    assert_eq!(s.render(frame, &[draw], 4).unwrap().culled, 1);
}
