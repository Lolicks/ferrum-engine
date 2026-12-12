//! Platform implementation: real Direct3D 12 on Windows, stub elsewhere.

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
float4 PSMain() : SV_Target { return float4(1.0, 0.3, 0.2, 1.0); }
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
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        D3D_FEATURE_LEVEL_11_0, D3D10_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
    };
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows::core::{BOOL, Interface, PCSTR};

    struct Dx12Device {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        fence_event: HANDLE,
        factory: IDXGIFactory2,
    }

    struct SurfaceState {
        swapchain: IDXGISwapChain1,
        swapchain_base: IDXGISwapChain,
        backbuffers: Vec<ID3D12Resource>,
        #[allow(dead_code)]
        rtv_heap: ID3D12DescriptorHeap,
        rtv_handles: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
        width: u32,
        height: u32,
        current_index: u32,
    }

    struct BufferState {
        resource: ID3D12Resource,
        gpu_address: u64,
        size: u64,
    }

    struct PipelineState {
        #[allow(dead_code)]
        root_signature: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        instanced: bool,
        vertex_stride: u32,
        instance_data_offset: u64,
        instance_stride: u32,
    }

    struct BackendState {
        dx: Option<Dx12Device>,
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
        next_fence_value: u64,
        last_signaled_value: u64,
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
                next_fence_value: 1,
                last_signaled_value: 0,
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
            .expect("dx12 backend state poisoned")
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
                kind: KIND_DX12,
                api_version_major: 12,
                api_version_minor: 0,
                name: c"ferrum-backend-dx12".as_ptr(),
                caps: CAP_SWAPCHAIN | CAP_INSTANCING,
                perf_score: 1000,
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

    fn wait_for_fence(dx: &Dx12Device, value: u64) -> Result<(), i32> {
        if value == 0 {
            return Ok(());
        }
        unsafe {
            dx.fence
                .SetEventOnCompletion(value, dx.fence_event)
                .map_err(|_| ERR_INTERNAL)?;
            let wait = WaitForSingleObject(dx.fence_event, u32::MAX);
            let _ = ResetEvent(dx.fence_event);
            if wait.0 != 0 {
                return Err(ERR_INTERNAL);
            }
        }
        Ok(())
    }

    /// Drain D3D12 info-queue validation messages to stderr (call after
    /// a failed creation API). No-op when the debug layer/device do not
    /// expose an info queue (the common production case).
    fn dump_info_queue(device: &ID3D12Device) {
        let Ok(queue) = device.cast::<ID3D12InfoQueue>() else {
            return;
        };
        let num = unsafe { queue.GetNumStoredMessages() };
        for i in 0..num {
            let msg: *mut D3D12_MESSAGE = std::ptr::null_mut();
            let mut len = 0usize;
            if unsafe { queue.GetMessage(i, Some(msg), &mut len) }.is_ok() {
                // NOTE: GetMessage with a null out-param first writes the
                // required length; allocate then fetch for real.
                let mut buf = vec![0u8; len];
                let real = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if unsafe { queue.GetMessage(i, Some(real), &mut len) }.is_ok() {
                    let severity = unsafe { (*real).Severity };
                    let text = {
                        let p = unsafe { (*real).pDescription };
                        if p.is_null() {
                            String::new()
                        } else {
                            unsafe { std::ffi::CStr::from_ptr(p.cast::<std::ffi::c_char>()) }
                                .to_string_lossy()
                                .into_owned()
                        }
                    };
                    eprintln!("ferrum dx12 validation [{severity:?}]: {text}");
                }
            }
        }
        unsafe { queue.ClearStoredMessages() };
    }

    fn ensure_device(st: &mut BackendState) -> Result<(), i32> {
        if st.dx.is_some() {
            return Ok(());
        }
        let factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0)) }.map_err(
                |e| {
                    eprintln!("ferrum dx12: CreateDXGIFactory2 failed: {e:?}");
                    ERR_UNAVAILABLE
                },
            )?;
        let mut device_opt: Option<ID3D12Device> = None;
        let mut hr = unsafe {
            D3D12CreateDevice(
                None::<&windows::core::IUnknown>,
                D3D_FEATURE_LEVEL_11_0,
                &mut device_opt,
            )
        };
        if hr.is_err() {
            // No hardware D3D12 adapter (VMs, RDP, basic display
            // drivers): fall back to the WARP software adapter, which
            // supports D3D12 feature level 11_0 on Windows.
            eprintln!("ferrum dx12: default adapter failed ({hr:?}); trying WARP");
            match factory
                .cast::<IDXGIFactory4>()
                .and_then(|f4| unsafe { f4.EnumWarpAdapter::<IDXGIAdapter1>() })
            {
                Ok(warp) => match warp.cast::<windows::core::IUnknown>() {
                    Ok(unknown) => {
                        hr = unsafe {
                            D3D12CreateDevice(
                                Some(&unknown),
                                D3D_FEATURE_LEVEL_11_0,
                                &mut device_opt,
                            )
                        };
                    }
                    Err(e) => eprintln!("ferrum dx12: WARP adapter cast failed: {e:?}"),
                },
                Err(e) => eprintln!("ferrum dx12: EnumWarpAdapter failed: {e:?}"),
            }
        }
        if hr.is_err() {
            eprintln!("ferrum dx12: D3D12CreateDevice failed: {hr:?}");
            return Err(ERR_UNAVAILABLE);
        }
        let device = device_opt.ok_or(ERR_INTERNAL)?;
        if std::env::var_os("FERRUM_DX12_DEBUG_LAYER").is_some() {
            let mut debug_opt: Option<ID3D12Debug> = None;
            match unsafe {
                D3D12GetDebugInterface::<ID3D12Debug>(std::ptr::addr_of_mut!(debug_opt))
            } {
                Ok(()) if debug_opt.is_some() => {
                    unsafe { debug_opt.unwrap().EnableDebugLayer() };
                    eprintln!("ferrum dx12: debug layer enabled");
                }
                Ok(()) => eprintln!("ferrum dx12: debug layer unavailable: null interface"),
                Err(e) => eprintln!("ferrum dx12: debug layer unavailable: {e:?}"),
            }
        }
        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        let queue: ID3D12CommandQueue =
            unsafe { device.CreateCommandQueue(&queue_desc) }.map_err(|_| ERR_INTERNAL)?;
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|_| ERR_INTERNAL)?;
        let list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
        }
        .map_err(|_| ERR_INTERNAL)?;
        unsafe { list.Close() }.map_err(|_| ERR_INTERNAL)?;
        let fence: ID3D12Fence =
            unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(|_| ERR_INTERNAL)?;
        let fence_event =
            unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }
                .map_err(|_| ERR_INTERNAL)?;
        st.dx = Some(Dx12Device {
            device,
            queue,
            allocator,
            list,
            fence,
            fence_event,
            factory,
        });
        Ok(())
    }

    /// COM-объект как поле windows-структуры вида `ManuallyDrop<Option<T>>`:
    /// layout — один указатель (niche у Interface), копия сырого указателя
    /// без изменения refcount; владение остаётся у исходного объекта.
    fn com_ptr_field<T: Interface>(obj: &T) -> std::mem::ManuallyDrop<Option<T>> {
        let raw = obj.as_raw();
        debug_assert_eq!(
            std::mem::size_of::<std::mem::ManuallyDrop<Option<T>>>(),
            std::mem::size_of::<*mut std::ffi::c_void>()
        );
        // SAFETY: размер проверен debug_assert'ом; raw — валидный указатель
        // на интерфейс, ManuallyDrop не даст «уронить» фиктивный Option,
        // а настоящий владелец (obj) живёт дольше дескрипторов.
        unsafe { std::mem::transmute_copy(&raw) }
    }

    // SAFETY: Dx12Device используется только под Mutex<BackendState>
    // (HANDLE события не Send сам по себе).
    unsafe impl Send for Dx12Device {}

    fn transition_barrier(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: com_ptr_field(resource),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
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
                (*desc).window_handle,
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
        let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swapchain: IDXGISwapChain1 = match unsafe {
            dx.factory.CreateSwapChainForHwnd(
                &dx.queue,
                HWND(window),
                &swap_desc,
                None,
                None::<&IDXGIOutput>,
            )
        } {
            Ok(s) => s,
            Err(_) => return ERR_INTERNAL,
        };
        let swapchain_base: IDXGISwapChain = match swapchain.cast() {
            Ok(s) => s,
            Err(_) => return ERR_INTERNAL,
        };
        let mut backbuffers = Vec::new();
        for i in 0..2u32 {
            match unsafe { swapchain_base.GetBuffer::<ID3D12Resource>(i) } {
                Ok(r) => backbuffers.push(r),
                Err(_) => return ERR_INTERNAL,
            }
        }
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: backbuffers.len() as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        let rtv_heap: ID3D12DescriptorHeap =
            match unsafe { dx.device.CreateDescriptorHeap(&heap_desc) } {
                Ok(h) => h,
                Err(_) => return ERR_INTERNAL,
            };
        let increment = unsafe {
            dx.device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
        } as usize;
        let mut handle = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        let mut rtv_handles = Vec::new();
        for resource in &backbuffers {
            unsafe {
                dx.device.CreateRenderTargetView(resource, None, handle);
            }
            rtv_handles.push(handle);
            handle.ptr += increment;
        }
        let handle_id = st.alloc_handle();
        st.surfaces.insert(
            handle_id,
            SurfaceState {
                swapchain,
                swapchain_base,
                backbuffers,
                rtv_heap,
                rtv_handles,
                width: width.max(1),
                height: height.max(1),
                current_index: 0,
            },
        );
        // SAFETY: out проверен на null.
        unsafe { *out = handle_id };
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

    fn buffer_resource_desc(size: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        }
    }

    /// # Safety
    /// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
    pub unsafe fn create_buffer_impl(desc: *const BufferDesc, out: *mut u64) -> i32 {
        if desc.is_null() || out.is_null() {
            return ERR_INTERNAL;
        }
        let size = unsafe { (*desc).size };
        let mut st = lock();
        if let Err(code) = ensure_device(&mut st) {
            return code;
        }
        let dx = st.dx.as_ref().unwrap();
        let heap_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let res_desc = buffer_resource_desc(size.max(16));
        let mut resource: Option<ID3D12Resource> = None;
        let hr = unsafe {
            dx.device.CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &res_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
        };
        if hr.is_err() {
            return ERR_INTERNAL;
        }
        let resource = resource.expect("resource created");
        let gpu_address = unsafe { resource.GetGPUVirtualAddress() };
        let handle = st.alloc_handle();
        st.buffers.insert(
            handle,
            BufferState {
                resource,
                gpu_address,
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
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { buf.resource.Map(0, None, Some(&mut ptr)) };
        if hr.is_err() || ptr.is_null() {
            return ERR_INTERNAL;
        }
        // SAFETY: UPLOAD heap, картеж размером >= offset+len (проверено), data валиден по контракту.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data,
                (ptr as *mut u8).add(offset as usize),
                len as usize,
            );
            buf.resource.Unmap(0, None);
        }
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
                    "ferrum dx12: HLSL compile failed: {}",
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
        let vs_blob = match compile_hlsl(&vs_src, b"VSMain\0", b"vs_5_0\0") {
            Ok(b) => b,
            Err(c) => return c,
        };
        let ps_blob = match compile_hlsl(&fs_src, b"PSMain\0", b"ps_5_0\0") {
            Ok(b) => b,
            Err(c) => return c,
        };

        // Корневая сигнатура без параметров (шейдеры не используют CBV/SRV).
        let root_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 0,
            pParameters: std::ptr::null(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut root_blob: Option<ID3DBlob> = None;
        let mut root_err: Option<ID3DBlob> = None;
        if unsafe {
            D3D12SerializeRootSignature(
                &root_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &mut root_blob,
                Some(&mut root_err),
            )
        }
        .is_err()
        {
            return ERR_INTERNAL;
        }
        let root_blob = match root_blob {
            Some(b) => b,
            None => return ERR_INTERNAL,
        };
        let root_bytes = unsafe {
            std::slice::from_raw_parts(
                root_blob.GetBufferPointer() as *const u8,
                root_blob.GetBufferSize(),
            )
        }
        .to_vec();
        let root_signature: ID3D12RootSignature =
            match unsafe { dx.device.CreateRootSignature(0, &root_bytes) } {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("ferrum dx12: CreateRootSignature failed: {e:?}");
                    return ERR_INTERNAL;
                }
            };

        let pos = c"POSITION";
        let off_name = c"OFFSET";
        let scale_name = c"SCALE";
        let tint_name = c"TINT";
        let elements: Vec<D3D12_INPUT_ELEMENT_DESC> = if instanced {
            vec![
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(pos.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(off_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(scale_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(tint_name.as_ptr() as *const u8),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
            ]
        } else {
            vec![D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(pos.as_ptr() as *const u8),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            }]
        };

        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: com_ptr_field(&root_signature),
            ..Default::default()
        };
        pso_desc.VS = D3D12_SHADER_BYTECODE {
            pShaderBytecode: vs_blob.as_ptr().cast::<std::ffi::c_void>(),
            BytecodeLength: vs_blob.len(),
        };
        pso_desc.PS = D3D12_SHADER_BYTECODE {
            pShaderBytecode: ps_blob.as_ptr().cast::<std::ffi::c_void>(),
            BytecodeLength: ps_blob.len(),
        };
        if instanced {
            pso_desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
                BlendEnable: BOOL(1),
                SrcBlend: D3D12_BLEND_SRC_ALPHA,
                DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D12_BLEND_OP_ADD,
                SrcBlendAlpha: D3D12_BLEND_ONE,
                DestBlendAlpha: D3D12_BLEND_ZERO,
                BlendOpAlpha: D3D12_BLEND_OP_ADD,
                LogicOpEnable: BOOL(0),
                LogicOp: D3D12_LOGIC_OP_NOOP,
                RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
        }
        // Zeroed defaults are invalid for PSO creation on strict
        // drivers: sample mask 0 and a zero write mask both yield
        // E_INVALIDARG. Opaque single-target defaults are explicit here.
        pso_desc.SampleMask = u32::MAX;
        if !instanced {
            pso_desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
                BlendEnable: BOOL(0),
                SrcBlend: D3D12_BLEND_ONE,
                DestBlend: D3D12_BLEND_ZERO,
                BlendOp: D3D12_BLEND_OP_ADD,
                SrcBlendAlpha: D3D12_BLEND_ONE,
                DestBlendAlpha: D3D12_BLEND_ZERO,
                BlendOpAlpha: D3D12_BLEND_OP_ADD,
                LogicOpEnable: BOOL(0),
                LogicOp: D3D12_LOGIC_OP_NOOP,
                RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
        }
        pso_desc.DepthStencilState = D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: BOOL(0),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
            DepthFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            StencilEnable: BOOL(0),
            StencilReadMask: 0,
            StencilWriteMask: 0,
            FrontFace: D3D12_DEPTH_STENCILOP_DESC {
                StencilFailOp: D3D12_STENCIL_OP_KEEP,
                StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
                StencilPassOp: D3D12_STENCIL_OP_KEEP,
                StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            },
            BackFace: D3D12_DEPTH_STENCILOP_DESC {
                StencilFailOp: D3D12_STENCIL_OP_KEEP,
                StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
                StencilPassOp: D3D12_STENCIL_OP_KEEP,
                StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            },
        };
        pso_desc.RasterizerState = D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            FrontCounterClockwise: BOOL(0),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: BOOL(1),
            MultisampleEnable: BOOL(0),
            AntialiasedLineEnable: BOOL(0),
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
            ForcedSampleCount: 0,
        };
        pso_desc.InputLayout = D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: elements.as_ptr(),
            NumElements: elements.len() as u32,
        };
        pso_desc.SampleDesc = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        pso_desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        pso_desc.NumRenderTargets = 1;
        pso_desc.RTVFormats = [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
            DXGI_FORMAT_UNKNOWN,
        ];
        let pso: ID3D12PipelineState =
            match unsafe { dx.device.CreateGraphicsPipelineState(&pso_desc) } {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("ferrum dx12: CreateGraphicsPipelineState failed: {e:?}");
                    dump_info_queue(&dx.device);
                    return ERR_INTERNAL;
                }
            };

        let handle = st.alloc_handle();
        st.pipelines.insert(
            handle,
            PipelineState {
                root_signature,
                pso,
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
        if let Err(code) = wait_for_fence(dx, st.last_signaled_value) {
            return code;
        }
        let current_index = {
            let Some(surf) = st.surfaces.get(&surface) else {
                return ERR_INVALID_HANDLE;
            };
            let swap3: IDXGISwapChain3 = match surf.swapchain.cast() {
                Ok(s) => s,
                Err(_) => return ERR_INTERNAL,
            };
            unsafe { swap3.GetCurrentBackBufferIndex() }
        };
        unsafe {
            if dx.allocator.Reset().is_err() {
                return ERR_INTERNAL;
            }
            if dx
                .list
                .Reset(&dx.allocator, None::<&ID3D12PipelineState>)
                .is_err()
            {
                return ERR_INTERNAL;
            }
        }
        let command_list = dx.list.clone();
        let surf = st.surfaces.get_mut(&surface).unwrap();
        surf.current_index = current_index;
        let resource = &surf.backbuffers[current_index as usize];
        let rtv = surf.rtv_handles[current_index as usize];
        let (w, h) = (surf.width, surf.height);
        unsafe {
            command_list.ResourceBarrier(&[transition_barrier(
                resource,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            command_list.OMSetRenderTargets(1, Some(&rtv), true, None);
            command_list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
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
        let Some(dx) = st.dx.as_ref() else {
            return ERR_UNAVAILABLE;
        };
        let (idx, present_base) = {
            let Some(surf) = st.surfaces.get(&surface) else {
                return ERR_INVALID_HANDLE;
            };
            (surf.current_index, surf.swapchain_base.clone())
        };
        let resource = st.surfaces[&surface].backbuffers[idx as usize].clone();
        unsafe {
            dx.list.ResourceBarrier(&[transition_barrier(
                &resource,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            if dx.list.Close().is_err() {
                st.current_surface = None;
                st.in_frame = false;
                return ERR_INTERNAL;
            }
            let lists = [Some(dx.list.clone().cast::<ID3D12CommandList>().unwrap())];
            dx.queue.ExecuteCommandLists(&lists);
        }
        let (queue_clone, fence_clone) = (dx.queue.clone(), dx.fence.clone());
        let value = st.next_fence_value;
        st.next_fence_value += 1;
        let signal_result = unsafe { queue_clone.Signal(&fence_clone, value) };
        st.last_signaled_value = value;
        let present_hr = unsafe { present_base.Present(0, DXGI_PRESENT(0)) };
        st.current_surface = None;
        st.in_frame = false;
        if signal_result.is_err() {
            return ERR_INTERNAL;
        }
        if present_hr.is_ok() {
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
        let rtv = surf.rtv_handles[surf.current_index as usize];
        unsafe {
            dx.list.ClearRenderTargetView(rtv, &[r, g, b, a], None);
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
        let (root_sig, pso, instanced, stride, inst_off, inst_stride) = {
            let p = st
                .pipelines
                .get(&pipeline_handle)
                .ok_or(ERR_INVALID_HANDLE)?;
            (
                p.root_signature.clone(),
                p.pso.clone(),
                p.instanced,
                p.vertex_stride,
                p.instance_data_offset,
                p.instance_stride,
            )
        };
        let buffer_handle = st.current_vertex_buffer.ok_or(ERR_INTERNAL)?;
        let (gpu_address, buffer_size) = {
            let b = st.buffers.get(&buffer_handle).ok_or(ERR_INVALID_HANDLE)?;
            (b.gpu_address, b.size)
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
        let view = |offset: u64, stride: u32| D3D12_VERTEX_BUFFER_VIEW {
            BufferLocation: gpu_address + offset,
            SizeInBytes: (buffer_size.saturating_sub(offset)) as u32,
            StrideInBytes: stride,
        };
        let views: Vec<D3D12_VERTEX_BUFFER_VIEW> = if instanced {
            vec![view(0, 8), view(inst_off, inst_stride)]
        } else {
            vec![view(0, stride)]
        };
        unsafe {
            dx.list.SetGraphicsRootSignature(&root_sig);
            dx.list.SetPipelineState(&pso);
            dx.list
                .IASetPrimitiveTopology(D3D10_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            dx.list.IASetVertexBuffers(0, Some(&views));
            dx.list.DrawInstanced(count, instances, first, 0);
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
        if let Some(dx) = st.dx.as_ref() {
            let _ = wait_for_fence(dx, st.last_signaled_value);
        }
        st.surfaces.clear();
        st.buffers.clear();
        st.pipelines.clear();
        if let Some(dx) = st.dx.take() {
            unsafe {
                let _ = CloseHandle(dx.fence_event);
            }
        }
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
            .expect("dx12 stub state poisoned")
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
                kind: KIND_DX12,
                api_version_major: 12,
                api_version_minor: 0,
                name: c"ferrum-backend-dx12".as_ptr(),
                caps: CAP_SWAPCHAIN | CAP_INSTANCING,
                perf_score: 1000,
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
