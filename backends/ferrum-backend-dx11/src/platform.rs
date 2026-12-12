//! Platform implementation: real Direct3D 11 on Windows, stub elsewhere.

#[allow(dead_code)]
pub const TRIANGLE_HLSL_VS: &str = r#"
struct VSOut { float4 pos : SV_Position; float4 color : COLOR; };
VSOut VSMain(float2 p : POSITION)
{
    VSOut o;
    o.pos = float4(p, 0.0, 1.0);
    o.color = float4(p * 0.5 + 0.5, 0.0, 1.0);
    return o;
}
"#;

#[allow(dead_code)]
pub const FRAGMENT_HLSL: &str = r#"
float4 PSMain(float4 c : COLOR) : SV_Target { return c; }
"#;

#[allow(dead_code)]
pub const SPRITE_HLSL_VS: &str = r#"
struct VSOut { float4 pos : SV_Position; float4 color : COLOR; };
VSOut VSMain(float2 corner : POSITION, float2 offset : OFFSET, float2 scale : SCALE, float4 tint : TINT)
{
    VSOut o;
    float2 world = offset + corner * scale;
    o.pos = float4(world, 0.0, 1.0);
    o.color = tint;
    return o;
}
"#;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use ferrum_facade::*;
    use windows::Win32::Foundation::{HMODULE, HWND};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_11_0, D3D10_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
    };
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::{BOOL, PCSTR};

    struct DxDevice {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        factory: IDXGIFactory2,
    }

    struct SurfaceState {
        swapchain: IDXGISwapChain,
        rtv: ID3D11RenderTargetView,
        width: u32,
        height: u32,
    }

    struct BufferState {
        buffer: ID3D11Buffer,
        size: u64,
    }

    struct PipelineState {
        vs: ID3D11VertexShader,
        ps: ID3D11PixelShader,
        layout: ID3D11InputLayout,
        blend: ID3D11BlendState,
        rasterizer: ID3D11RasterizerState,
        instanced: bool,
        vertex_stride: u32,
        instance_data_offset: u64,
        instance_stride: u32,
    }

    struct BackendState {
        dx: Option<DxDevice>,
        surfaces: HashMap<u64, SurfaceState>,
        buffers: HashMap<u64, BufferState>,
        pipelines: HashMap<u64, PipelineState>,
        next_handle: u64,
        stats: BackendStats,
        current_surface: Option<u64>,
        in_frame: bool,
        current_pipeline: Option<u64>,
        current_vertex_buffer: Option<u64>,
        clear_color: [f32; 4],
    }

    impl BackendState {
        fn new() -> Self {
            Self {
                dx: None,
                surfaces: HashMap::new(),
                buffers: HashMap::new(),
                pipelines: HashMap::new(),
                next_handle: 1,
                stats: BackendStats {
                    frames: 0,
                    draw_calls: 0,
                    vertices_drawn: 0,
                    buffers_created: 0,
                    pipelines_created: 0,
                },
                current_surface: None,
                in_frame: false,
                current_pipeline: None,
                current_vertex_buffer: None,
                clear_color: [0.0, 0.0, 0.0, 1.0],
            }
        }
        fn alloc_handle(&mut self) -> u64 {
            let h = self.next_handle;
            self.next_handle += 1;
            h
        }
    }

    static STATE: std::sync::OnceLock<Mutex<BackendState>> = std::sync::OnceLock::new();

    fn lock() -> std::sync::MutexGuard<'static, BackendState> {
        STATE
            .get_or_init(|| Mutex::new(BackendState::new()))
            .lock()
            .expect("dx11 backend state poisoned")
    }

    pub fn last_clear_color() -> [f32; 4] {
        lock().clear_color
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn get_info_impl(info: *mut BackendInfo) -> i32 {
        if info.is_null() {
            return ERR_INTERNAL;
        }
        // SAFETY: контракт фасада.
        unsafe {
            *info = BackendInfo {
                abi_version: ABI_VERSION,
                kind: KIND_DX11,
                api_version_major: 11,
                api_version_minor: 0,
                name: c"ferrum-backend-dx11".as_ptr(),
                caps: CAP_SWAPCHAIN | CAP_INSTANCING,
                perf_score: 700,
                reserved: [0; 4],
            };
        }
        ERR_OK
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn get_stats_impl(out: *mut BackendStats) -> i32 {
        if out.is_null() {
            return ERR_INTERNAL;
        }
        let st = lock();
        // SAFETY: контракт фасада.
        unsafe { *out = st.stats };
        ERR_OK
    }

    fn ensure_device(st: &mut BackendState) -> Result<(), i32> {
        if st.dx.is_some() {
            return Ok(());
        }
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL::default();
        let levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let hr = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut feature_level),
                Some(&mut context),
            )
        };
        if hr.is_err() {
            return Err(ERR_UNAVAILABLE);
        }
        let device = device.ok_or(ERR_INTERNAL)?;
        let context = context.ok_or(ERR_INTERNAL)?;
        let factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0)) }
                .map_err(|_| ERR_UNAVAILABLE)?;
        st.dx = Some(DxDevice {
            device,
            context,
            factory,
        });
        Ok(())
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_surface_impl(desc: *const SurfaceDesc, out: *mut u64) -> i32 {
        if desc.is_null() || out.is_null() {
            return ERR_INTERNAL;
        }
        let (kind, width, height, window) = unsafe {
            (
                (*desc).native_kind,
                (*desc).width,
                (*desc).height,
                (*desc).window_handle as *mut std::ffi::c_void,
            )
        };
        if kind != SURFACE_WIN32 || window.is_null() {
            return ERR_UNAVAILABLE;
        }
        let mut st = lock();
        if let Err(code) = ensure_device(&mut st) {
            return code;
        }
        let dx = st.dx.as_ref().unwrap();
        let swap_desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width.max(1),
                Height: height.max(1),
                RefreshRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            OutputWindow: HWND(window),
            Windowed: BOOL(1),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: 0,
        };
        let mut swapchain: Option<IDXGISwapChain> = None;
        let hr = unsafe {
            dx.factory
                .CreateSwapChain(&dx.device, &swap_desc, &mut swapchain)
        };
        if hr.is_err() {
            return ERR_INTERNAL;
        }
        let swapchain = swapchain.expect("swapchain created");
        let backbuffer: ID3D11Texture2D = match unsafe { swapchain.GetBuffer(0) } {
            Ok(t) => t,
            Err(_) => return ERR_INTERNAL,
        };
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        let hr = unsafe {
            dx.device
                .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
        };
        if hr.is_err() {
            return ERR_INTERNAL;
        }
        let handle = st.alloc_handle();
        st.surfaces.insert(
            handle,
            SurfaceState {
                swapchain,
                rtv: rtv.expect("rtv created"),
                width: width.max(1),
                height: height.max(1),
            },
        );
        // SAFETY: out проверен на null.
        unsafe { *out = handle };
        ERR_OK
    }

    pub fn destroy_surface_impl(surface: u64) -> i32 {
        let mut st = lock();
        if st.surfaces.remove(&surface).is_none() {
            return ERR_INVALID_HANDLE;
        }
        if st.current_surface == Some(surface) {
            st.current_surface = None;
            st.in_frame = false;
        }
        ERR_OK
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_buffer_impl(desc: *const BufferDesc, out: *mut u64) -> i32 {
        if desc.is_null() || out.is_null() {
            return ERR_INTERNAL;
        }
        let (size, usage) = unsafe { ((*desc).size, (*desc).usage) };
        let mut st = lock();
        if let Err(code) = ensure_device(&mut st) {
            return code;
        }
        let dx = st.dx.as_ref().unwrap();
        let mut bind_flags = D3D11_BIND_FLAG(0);
        if usage & BUFFER_VERTEX != 0 || usage == 0 {
            bind_flags |= D3D11_BIND_VERTEX_BUFFER;
        }
        if usage & BUFFER_INDEX != 0 {
            bind_flags |= D3D11_BIND_INDEX_BUFFER;
        }
        if usage & BUFFER_UNIFORM != 0 {
            bind_flags |= D3D11_BIND_CONSTANT_BUFFER;
        }
        let buf_desc = D3D11_BUFFER_DESC {
            ByteWidth: (size.max(16)) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: bind_flags.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut buffer: Option<ID3D11Buffer> = None;
        let hr = unsafe { dx.device.CreateBuffer(&buf_desc, None, Some(&mut buffer)) };
        if hr.is_err() {
            return ERR_INTERNAL;
        }
        let handle = st.alloc_handle();
        st.buffers.insert(
            handle,
            BufferState {
                buffer: buffer.expect("buffer created"),
                size,
            },
        );
        st.stats.buffers_created += 1;
        // SAFETY: out проверен на null.
        unsafe { *out = handle };
        ERR_OK
    }

    pub fn destroy_buffer_impl(buffer: u64) -> i32 {
        let mut st = lock();
        if st.buffers.remove(&buffer).is_none() {
            return ERR_INVALID_HANDLE;
        }
        if st.current_vertex_buffer == Some(buffer) {
            st.current_vertex_buffer = None;
        }
        ERR_OK
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn buffer_upload_impl(buffer: u64, data: *const u8, offset: u64, len: u64) -> i32 {
        if len > 0 && data.is_null() {
            return ERR_INTERNAL;
        }
        let st = lock();
        let Some(buf) = st.buffers.get(&buffer) else {
            return ERR_INVALID_HANDLE;
        };
        if offset.saturating_add(len) > buf.size {
            return ERR_INTERNAL;
        }
        if len == 0 {
            return ERR_OK;
        }
        let Some(dx) = st.dx.as_ref() else {
            return ERR_UNAVAILABLE;
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let hr = unsafe {
            dx.context.Map(
                &buf.buffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )
        };
        if hr.is_err() {
            return ERR_INTERNAL;
        }
        // SAFETY: mapped.pData указывает на буфер размером >= offset+len (проверено),
        // data валиден на время вызова по контракту фасада.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data,
                (mapped.pData as *mut u8).add(offset as usize),
                len as usize,
            );
        }
        unsafe { dx.context.Unmap(&buf.buffer, 0) };
        ERR_OK
    }

    fn pcstr(s: &'static [u8]) -> PCSTR {
        PCSTR(s.as_ptr())
    }

    fn compile_hlsl(
        src: &str,
        entry: &'static [u8],
        target: &'static [u8],
    ) -> Result<Vec<u8>, i32> {
        let mut blob: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let hr = unsafe {
            D3DCompile(
                src.as_ptr().cast::<std::ffi::c_void>(),
                src.len(),
                PCSTR::null(),
                None,
                None,
                pcstr(entry),
                pcstr(target),
                0,
                0,
                &mut blob,
                Some(&mut errors),
            )
        };
        if hr.is_err() {
            if let Some(err_blob) = &errors {
                let ptr = unsafe { err_blob.GetBufferPointer() } as *const u8;
                let size = unsafe { err_blob.GetBufferSize() };
                let text = unsafe { std::slice::from_raw_parts(ptr, size) };
                eprintln!(
                    "ferrum dx11: HLSL compile failed: {}",
                    String::from_utf8_lossy(text)
                );
            }
            return Err(ERR_INTERNAL);
        }
        let blob = blob.ok_or(ERR_INTERNAL)?;
        let ptr = unsafe { blob.GetBufferPointer() } as *const u8;
        let size = unsafe { blob.GetBufferSize() };
        Ok(unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec())
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_pipeline_impl(desc: *const PipelineDesc, out: *mut u64) -> i32 {
        if desc.is_null() || out.is_null() {
            return ERR_INTERNAL;
        }
        let (vs_bytes, fs_bytes, stride, instanced, inst_off, inst_stride_u32) = unsafe {
            let d = &*desc;
            let decode = |ptr: *const u8, len: u64| -> Vec<u8> {
                if len == 0 || ptr.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ptr, len as usize).to_vec()
                }
            };
            (
                decode(d.vertex_shader, d.vertex_shader_len),
                decode(d.fragment_shader, d.fragment_shader_len),
                d.vertex_stride,
                d.instanced != 0,
                d.instance_data_offset,
                d.instance_stride,
            )
        };
        let mut st = lock();
        if let Err(code) = ensure_device(&mut st) {
            return code;
        }
        let dx = st.dx.as_ref().unwrap();
        let vs_src = if vs_bytes.is_empty() {
            (if instanced {
                super::SPRITE_HLSL_VS
            } else {
                super::TRIANGLE_HLSL_VS
            })
            .to_string()
        } else {
            String::from_utf8_lossy(&vs_bytes).into_owned()
        };
        let fs_src = if fs_bytes.is_empty() {
            super::FRAGMENT_HLSL.to_string()
        } else {
            String::from_utf8_lossy(&fs_bytes).into_owned()
        };
        let vs_blob = match compile_hlsl(&vs_src, b"VSMain\0", b"vs_4_0\0") {
            Ok(b) => b,
            Err(c) => return c,
        };
        let ps_blob = match compile_hlsl(&fs_src, b"PSMain\0", b"ps_4_0\0") {
            Ok(b) => b,
            Err(c) => return c,
        };

        let mut vs: Option<ID3D11VertexShader> = None;
        if unsafe { dx.device.CreateVertexShader(&vs_blob, None, Some(&mut vs)) }.is_err() {
            return ERR_INTERNAL;
        }
        let mut ps: Option<ID3D11PixelShader> = None;
        if unsafe { dx.device.CreatePixelShader(&ps_blob, None, Some(&mut ps)) }.is_err() {
            return ERR_INTERNAL;
        }

        let pos = c"POSITION";
        let off_name = c"OFFSET";
        let scale_name = c"SCALE";
        let tint_name = c"TINT";
        let elements: Vec<D3D11_INPUT_ELEMENT_DESC> = if instanced {
            vec![
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(pos.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(off_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(scale_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(tint_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
            ]
        } else {
            vec![D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(pos.as_ptr() as *const u8),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            }]
        };
        let mut layout: Option<ID3D11InputLayout> = None;
        if unsafe {
            dx.device
                .CreateInputLayout(&elements, &vs_blob, Some(&mut layout))
        }
        .is_err()
        {
            return ERR_INTERNAL;
        }

        let blend_desc = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: BOOL(0),
            IndependentBlendEnable: BOOL(0),
            RenderTarget: [
                D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: BOOL(if instanced { 1 } else { 0 }),
                    SrcBlend: D3D11_BLEND_SRC_ALPHA,
                    DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_ZERO,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                },
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
            ],
        };
        let mut blend: Option<ID3D11BlendState> = None;
        if unsafe { dx.device.CreateBlendState(&blend_desc, Some(&mut blend)) }.is_err() {
            return ERR_INTERNAL;
        }
        let raster_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: BOOL(0),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: BOOL(1),
            ScissorEnable: BOOL(0),
            MultisampleEnable: BOOL(0),
            AntialiasedLineEnable: BOOL(0),
        };
        let mut rasterizer: Option<ID3D11RasterizerState> = None;
        if unsafe {
            dx.device
                .CreateRasterizerState(&raster_desc, Some(&mut rasterizer))
        }
        .is_err()
        {
            return ERR_INTERNAL;
        }

        let handle = st.alloc_handle();
        st.pipelines.insert(
            handle,
            PipelineState {
                vs: vs.expect("vs created"),
                ps: ps.expect("ps created"),
                layout: layout.expect("layout created"),
                blend: blend.expect("blend created"),
                rasterizer: rasterizer.expect("rasterizer created"),
                instanced,
                vertex_stride: if stride == 0 { 8 } else { stride },
                instance_data_offset: inst_off,
                instance_stride: if inst_stride_u32 == 0 && instanced {
                    32
                } else {
                    inst_stride_u32
                },
            },
        );
        st.stats.pipelines_created += 1;
        // SAFETY: out проверен на null.
        unsafe { *out = handle };
        ERR_OK
    }

    pub fn destroy_pipeline_impl(pipeline: u64) -> i32 {
        let mut st = lock();
        if st.pipelines.remove(&pipeline).is_none() {
            return ERR_INVALID_HANDLE;
        }
        if st.current_pipeline == Some(pipeline) {
            st.current_pipeline = None;
        }
        ERR_OK
    }

    pub fn begin_frame_impl(surface: u64) -> i32 {
        let mut st = lock();
        if st.in_frame {
            return ERR_INTERNAL;
        }
        let Some(dx) = st.dx.as_ref() else {
            return ERR_UNAVAILABLE;
        };
        let Some(surf) = st.surfaces.get(&surface) else {
            return ERR_INVALID_HANDLE;
        };
        let rtv = surf.rtv.clone();
        let (w, h) = (surf.width, surf.height);
        let views = [Some(rtv)];
        unsafe {
            dx.context.OMSetRenderTargets(Some(&views), None);
            dx.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
        }
        st.current_surface = Some(surface);
        st.in_frame = true;
        ERR_OK
    }

    pub fn end_frame_impl(surface: u64) -> i32 {
        let mut st = lock();
        if st.current_surface != Some(surface) || !st.in_frame {
            return ERR_INTERNAL;
        }
        let Some(_dx) = st.dx.as_ref() else {
            return ERR_UNAVAILABLE;
        };
        let Some(surf) = st.surfaces.get(&surface) else {
            return ERR_INVALID_HANDLE;
        };
        let hr = unsafe { surf.swapchain.Present(0, DXGI_PRESENT(0)) };
        st.current_surface = None;
        st.in_frame = false;
        if hr.is_ok() {
            st.stats.frames += 1;
            ERR_OK
        } else if hr.0 == 0x087A_0001 {
            // Окклюзия не фатальна: следующий begin_frame перерисует.
            st.stats.frames += 1;
            ERR_OK
        } else {
            ERR_SURFACE_LOST
        }
    }

    pub fn clear_impl(surface: u64, r: f32, g: f32, b: f32, a: f32) -> i32 {
        let mut st = lock();
        if st.current_surface != Some(surface) || !st.in_frame {
            return ERR_INTERNAL;
        }
        st.clear_color = [r, g, b, a];
        let Some(dx) = st.dx.as_ref() else {
            return ERR_UNAVAILABLE;
        };
        let Some(surf) = st.surfaces.get(&surface) else {
            return ERR_INVALID_HANDLE;
        };
        unsafe {
            dx.context.ClearRenderTargetView(&surf.rtv, &[r, g, b, a]);
        }
        ERR_OK
    }

    pub fn bind_pipeline_impl(pipeline: u64) -> i32 {
        let mut st = lock();
        if !st.pipelines.contains_key(&pipeline) {
            return ERR_INVALID_HANDLE;
        }
        st.current_pipeline = Some(pipeline);
        ERR_OK
    }

    pub fn bind_vertex_buffer_impl(buffer: u64) -> i32 {
        let mut st = lock();
        if !st.buffers.contains_key(&buffer) {
            return ERR_INVALID_HANDLE;
        }
        st.current_vertex_buffer = Some(buffer);
        ERR_OK
    }

    fn draw_common(
        st: &mut BackendState,
        surface: u64,
        first: u32,
        count: u32,
        instances: u32,
    ) -> Result<(), i32> {
        if st.current_surface != Some(surface) || !st.in_frame {
            return Err(ERR_INTERNAL);
        }
        let pipeline_handle = st.current_pipeline.ok_or(ERR_INTERNAL)?;
        let (vs, ps, layout, blend, rasterizer, instanced, stride, inst_off, inst_stride) = {
            let p = st
                .pipelines
                .get(&pipeline_handle)
                .ok_or(ERR_INVALID_HANDLE)?;
            (
                p.vs.clone(),
                p.ps.clone(),
                p.layout.clone(),
                p.blend.clone(),
                p.rasterizer.clone(),
                p.instanced,
                p.vertex_stride,
                p.instance_data_offset,
                p.instance_stride,
            )
        };
        let buffer_handle = st.current_vertex_buffer.ok_or(ERR_INTERNAL)?;
        let (buffer, buffer_size) = {
            let b = st.buffers.get(&buffer_handle).ok_or(ERR_INVALID_HANDLE)?;
            (b.buffer.clone(), b.size)
        };
        let needed: u64 = if instanced {
            (first as u64 * 8)
                .saturating_add(count as u64 * 8)
                .max(inst_off.saturating_add(instances as u64 * inst_stride as u64))
        } else {
            (first as u64 * stride as u64).saturating_add(count as u64 * stride as u64)
        };
        if needed > buffer_size {
            return Err(ERR_INTERNAL);
        }
        let dx = st.dx.as_ref().ok_or(ERR_UNAVAILABLE)?;
        let buffers = [Some(buffer.clone())];
        unsafe {
            dx.context.VSSetShader(&vs, None);
            dx.context.PSSetShader(&ps, None);
            dx.context.IASetInputLayout(Some(&layout));
            dx.context
                .IASetPrimitiveTopology(D3D10_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            dx.context
                .OMSetBlendState(Some(&blend), Some(&[0.0f32; 4]), u32::MAX);
            dx.context.RSSetState(Some(&rasterizer));
            if instanced {
                dx.context.IASetVertexBuffers(
                    0,
                    1,
                    Some(buffers.as_ptr()),
                    Some([8u32].as_ptr()),
                    Some([0u32].as_ptr()),
                );
                dx.context.IASetVertexBuffers(
                    1,
                    1,
                    Some(buffers.as_ptr()),
                    Some([inst_stride].as_ptr()),
                    Some([inst_off as u32].as_ptr()),
                );
                dx.context.DrawInstanced(count, instances, first, 0);
            } else {
                dx.context.IASetVertexBuffers(
                    0,
                    1,
                    Some(buffers.as_ptr()),
                    Some([stride].as_ptr()),
                    Some([0u32].as_ptr()),
                );
                dx.context.Draw(count, first);
            }
        }
        st.stats.draw_calls += 1;
        st.stats.vertices_drawn += count as u64 * instances.max(1) as u64;
        Ok(())
    }

    pub fn draw_arrays_impl(surface: u64, first: u32, count: u32) -> i32 {
        let mut st = lock();
        draw_common(&mut st, surface, first, count, 1).map_or_else(|c| c, |_| ERR_OK)
    }

    pub fn draw_instanced_impl(surface: u64, first: u32, count: u32, instances: u32) -> i32 {
        let mut st = lock();
        draw_common(&mut st, surface, first, count, instances).map_or_else(|c| c, |_| ERR_OK)
    }

    pub fn shutdown_impl() -> i32 {
        let mut st = lock();
        if let Some(dx) = &st.dx {
            unsafe { dx.context.Flush() };
        }
        st.surfaces.clear();
        st.buffers.clear();
        st.pipelines.clear();
        st.dx = None;
        st.current_surface = None;
        st.current_pipeline = None;
        st.current_vertex_buffer = None;
        st.in_frame = false;
        ERR_OK
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::Mutex;

    use ferrum_facade::*;

    struct BackendState {
        stats: BackendStats,
        clear_color: [f32; 4],
    }

    static STATE: std::sync::OnceLock<Mutex<BackendState>> = std::sync::OnceLock::new();

    fn lock() -> std::sync::MutexGuard<'static, BackendState> {
        STATE
            .get_or_init(|| {
                Mutex::new(BackendState {
                    stats: BackendStats::default(),
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                })
            })
            .lock()
            .expect("dx11 stub state poisoned")
    }

    pub fn last_clear_color() -> [f32; 4] {
        lock().clear_color
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn get_info_impl(info: *mut BackendInfo) -> i32 {
        if info.is_null() {
            return ERR_INTERNAL;
        }
        // SAFETY: контракт фасада.
        unsafe {
            *info = BackendInfo {
                abi_version: ABI_VERSION,
                kind: KIND_DX11,
                api_version_major: 11,
                api_version_minor: 0,
                name: c"ferrum-backend-dx11".as_ptr(),
                caps: CAP_SWAPCHAIN | CAP_INSTANCING,
                perf_score: 700,
                reserved: [0; 4],
            };
        }
        ERR_OK
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn get_stats_impl(out: *mut BackendStats) -> i32 {
        if out.is_null() {
            return ERR_INTERNAL;
        }
        let st = lock();
        // SAFETY: контракт фасада.
        unsafe { *out = st.stats };
        ERR_OK
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_surface_impl(_desc: *const SurfaceDesc, _out: *mut u64) -> i32 {
        ERR_UNAVAILABLE
    }
    pub fn destroy_surface_impl(_surface: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_buffer_impl(_desc: *const BufferDesc, _out: *mut u64) -> i32 {
        ERR_UNAVAILABLE
    }
    pub fn destroy_buffer_impl(_buffer: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn buffer_upload_impl(_b: u64, _d: *const u8, _o: u64, _l: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_pipeline_impl(_desc: *const PipelineDesc, _out: *mut u64) -> i32 {
        ERR_UNAVAILABLE
    }
    pub fn destroy_pipeline_impl(_pipeline: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    pub fn begin_frame_impl(_surface: u64) -> i32 {
        ERR_UNAVAILABLE
    }
    pub fn end_frame_impl(_surface: u64) -> i32 {
        ERR_INTERNAL
    }
    pub fn clear_impl(_s: u64, _r: f32, _g: f32, _b: f32, _a: f32) -> i32 {
        ERR_INTERNAL
    }
    pub fn bind_pipeline_impl(_pipeline: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    pub fn bind_vertex_buffer_impl(_buffer: u64) -> i32 {
        ERR_INVALID_HANDLE
    }
    pub fn draw_arrays_impl(_s: u64, _f: u32, _c: u32) -> i32 {
        ERR_INTERNAL
    }
    pub fn draw_instanced_impl(_s: u64, _f: u32, _c: u32, _i: u32) -> i32 {
        ERR_INTERNAL
    }
    pub fn shutdown_impl() -> i32 {
        ERR_OK
    }
}

pub use imp::*;
