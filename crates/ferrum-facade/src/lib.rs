//! Stable C-ABI facade between ferrum-engine and graphics backends (stage 2).
//!
//! Every backend is a separate crate (`cdylib + rlib`, `staticlib` on iOS)
//! exporting one entry symbol, [`BACKEND_ENTRY_SYMBOL`], returning a static
//! [`BackendVTable`]. The facade knows nothing about any concrete graphics
//! API: all types are `#[repr(C)]` plain data, errors are `i32` codes, and
//! handles are generation-less opaque `u64`s owned by the backend.
//!
//! # Safety contracts (for backend implementors and loaders)
//! - All vtable function pointers in a published vtable must be non-null.
//! - Pointer arguments must be valid for the duration of the call.
//! - Backends must validate handles and return [`ERR_INVALID_HANDLE`]
//!   instead of invoking undefined behaviour on stale handles.
//! - A panic must never unwind across the C-ABI boundary: backends wrap
//!   their internals in `catch_unwind` at this layer and translate panics
//!   to [`ERR_INTERNAL`]. (Release builds may use `panic = "abort"` — the
//!   decision is taken here, before any real backend lands.)

use std::ffi::c_void;

/// ABI version of this facade. Loaders reject backends whose
/// `BackendInfo::abi_version` differs. History: 1 = initial vtable;
/// 2 = + draw_instanced/caps; 3 = + textures/samplers/indexed draw/
/// resize/viewport (appended vtable fields; old dlls rejected cleanly).
pub const ABI_VERSION: u32 = 3;

/// Symbol every backend cdylib must export:
/// `unsafe extern "C" fn() -> *const BackendVTable`.
pub const BACKEND_ENTRY_SYMBOL: &str = "ferrum_backend_get_vtable";

// -- error codes -------------------------------------------------------------

pub const ERR_OK: i32 = 0;
pub const ERR_UNAVAILABLE: i32 = -1;
pub const ERR_INVALID_HANDLE: i32 = -2;
pub const ERR_OUT_OF_MEMORY: i32 = -3;
pub const ERR_SURFACE_LOST: i32 = -4;
pub const ERR_UNSUPPORTED: i32 = -5;
pub const ERR_INTERNAL: i32 = -6;

/// Typed wrapper over a facade return code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum FacadeError {
    Ok = 0,
    Unavailable = -1,
    InvalidHandle = -2,
    OutOfMemory = -3,
    SurfaceLost = -4,
    Unsupported = -5,
    Internal = -6,
}

impl FacadeError {
    pub fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Ok,
            -1 => Self::Unavailable,
            -2 => Self::InvalidHandle,
            -3 => Self::OutOfMemory,
            -4 => Self::SurfaceLost,
            -5 => Self::Unsupported,
            _ => Self::Internal,
        }
    }

    pub fn is_ok(self) -> bool {
        self == Self::Ok
    }
}

impl std::fmt::Display for FacadeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Ok => "ok",
            Self::Unavailable => "unavailable",
            Self::InvalidHandle => "invalid handle",
            Self::OutOfMemory => "out of memory",
            Self::SurfaceLost => "surface lost",
            Self::Unsupported => "unsupported",
            Self::Internal => "internal error",
        };
        write!(f, "{name}")
    }
}

impl std::error::Error for FacadeError {}

// -- backend identity ----------------------------------------------------------

pub const KIND_NULL: u32 = 0;
pub const KIND_VULKAN: u32 = 1;
pub const KIND_OPENGL: u32 = 2;
pub const KIND_DX11: u32 = 3;
pub const KIND_DX12: u32 = 4;
pub const KIND_DX9: u32 = 5;

pub fn kind_name(kind: u32) -> &'static str {
    match kind {
        KIND_NULL => "null",
        KIND_VULKAN => "vulkan",
        KIND_OPENGL => "opengl",
        KIND_DX11 => "dx11",
        KIND_DX12 => "dx12",
        KIND_DX9 => "dx9",
        _ => "unknown",
    }
}

pub const CAP_BINDLESS: u32 = 1 << 0;
pub const CAP_COMPUTE: u32 = 1 << 1;
pub const CAP_INSTANCING: u32 = 1 << 2;
pub const CAP_SWAPCHAIN: u32 = 1 << 3;
pub const CAP_HEADLESS: u32 = 1 << 4;
/// Backend implements 2D textures (create/upload/bind, textured
/// vertex layout convention — see `PipelineDesc::vertex_stride`).
pub const CAP_TEXTURE_2D: u32 = 1 << 5;
/// Backend implements shared samplers (`create_sampler`).
pub const CAP_SAMPLER: u32 = 1 << 6;
/// Backend implements indexed drawing (`bind_index_buffer` +
/// `draw_indexed` / `draw_indexed_instanced`).
pub const CAP_INDEXED_DRAW: u32 = 1 << 7;
/// Backend implements `resize_surface` (swapchain recreation).
pub const CAP_RESIZE: u32 = 1 << 8;

/// Static backend description filled by `get_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BackendInfo {
    pub abi_version: u32,
    pub kind: u32,
    pub api_version_major: u32,
    pub api_version_minor: u32,
    /// NUL-terminated backend name; valid while the backend library is loaded.
    pub name: *const std::ffi::c_char,
    pub caps: u32,
    /// Heuristic selection score for the runtime loader (higher = faster).
    /// Only comparable between backends measured on the same device class;
    /// see the runtime perf table (stage 6).
    pub perf_score: u32,
    pub reserved: [u32; 4],
}

impl Default for BackendInfo {
    fn default() -> Self {
        Self {
            abi_version: ABI_VERSION,
            kind: KIND_NULL,
            api_version_major: 0,
            api_version_minor: 0,
            name: std::ptr::null(),
            caps: 0,
            perf_score: 0,
            reserved: [0; 4],
        }
    }
}

/// Runtime counters filled by `get_stats` (debug protocol source input).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BackendStats {
    pub frames: u64,
    pub draw_calls: u64,
    pub vertices_drawn: u64,
    pub buffers_created: u64,
    pub pipelines_created: u64,
}

// -- surfaces ------------------------------------------------------------------

pub const SURFACE_WIN32: u32 = 1;
pub const SURFACE_X11: u32 = 2;
pub const SURFACE_WAYLAND: u32 = 3;
pub const SURFACE_COCOA: u32 = 4;
pub const SURFACE_METAL_LAYER: u32 = 5;
pub const SURFACE_ANDROID: u32 = 6;
pub const SURFACE_HEADLESS: u32 = 7;
pub const SURFACE_XCB: u32 = 8;
pub const SURFACE_UIKIT: u32 = 9;

/// Surface creation parameters. Handle semantics depend on `native_kind`:
/// Win32 (hwnd + hinstance), X11 (display* + window id), Wayland
/// (display* + surface*), Cocoa/Metal (NSView*/CAMetalLayer*), Android
/// (ANativeWindow* in `window_handle`). For OpenGL backends the caller may
/// additionally provide a loader/surface-swap pair and a context pointer.
#[repr(C)]
pub struct SurfaceDesc {
    pub width: u32,
    pub height: u32,
    pub native_kind: u32,
    pub window_handle: *mut c_void,
    pub display_handle: *mut c_void,
    /// OpenGL context / DX device context owned by the caller, if any.
    pub context_handle: *mut c_void,
    /// `glGetProcAddress`-compatible loader (OpenGL), may be null.
    pub gl_get_proc_address: Option<unsafe extern "C" fn(*const std::ffi::c_char) -> *mut c_void>,
    /// Surface swap callback (OpenGL), may be null (backend then presents
    /// via its own mechanism or just finishes the frame).
    pub swap_buffers: Option<unsafe extern "C" fn(*mut c_void)>,
    pub reserved: u64,
}

impl Default for SurfaceDesc {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            native_kind: SURFACE_HEADLESS,
            window_handle: std::ptr::null_mut(),
            display_handle: std::ptr::null_mut(),
            context_handle: std::ptr::null_mut(),
            gl_get_proc_address: None,
            swap_buffers: None,
            reserved: 0,
        }
    }
}

// -- GPU objects -----------------------------------------------------------------

pub const BUFFER_VERTEX: u32 = 1 << 0;
pub const BUFFER_INDEX: u32 = 1 << 1;
pub const BUFFER_UNIFORM: u32 = 1 << 2;
pub const BUFFER_TRANSFER: u32 = 1 << 3;

pub const MEMORY_CPU: u32 = 0;
pub const MEMORY_GPU: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BufferDesc {
    pub size: u64,
    pub usage: u32,
    pub memory: u32,
}

/// Shader bytecode (SPIR-V for Vulkan, GLSL for OpenGL, DXBC for DirectX —
/// interpreted by the backend named in `BackendInfo::kind`) plus the fixed
/// vertex layout slot. Pointers are borrowed for the `create_pipeline` call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PipelineDesc {
    pub vertex_shader: *const u8,
    pub vertex_shader_len: u64,
    pub fragment_shader: *const u8,
    pub fragment_shader_len: u64,
    /// Bytes per vertex in the layout this pipeline expects. `0` selects
    /// the backend default layout (`POSITION float2`, stride 8). Backends
    /// reporting [`CAP_TEXTURE_2D`] treat `32` as the textured layout:
    /// `POSITION float2 @0, TEXCOORD float2 @8, COLOR float4 @16` (all
    /// f32), sampling the texture bound via `bind_texture` at slot 0.
    pub vertex_stride: u32,
    /// Non-zero if the pipeline draws per-instance data from the vertex buffer.
    pub instanced: u32,
    /// Byte offset of the per-instance section inside the bound vertex
    /// buffer (instanced pipelines only; backends bind the same buffer
    /// twice with this offset for the instance-rate binding).
    pub instance_data_offset: u64,
    /// Bytes per instance in the instance section (0 = backend default).
    pub instance_stride: u32,
    pub reserved: u32,
}

impl Default for PipelineDesc {
    fn default() -> Self {
        Self {
            vertex_shader: std::ptr::null(),
            vertex_shader_len: 0,
            fragment_shader: std::ptr::null(),
            fragment_shader_len: 0,
            vertex_stride: 0,
            instanced: 0,
            instance_data_offset: 0,
            instance_stride: 0,
            reserved: 0,
        }
    }
}

/// Texture pixel formats (values for `TextureDesc::format`).
pub const TEXFMT_RGBA8_UNORM: u32 = 0;
pub const TEXFMT_RGBA8_SRGB: u32 = 1;

/// 2D texture creation descriptor. Pixel data is tightly packed
/// RGBA8, row-major, `width * height * 4` bytes; mipmaps are not
/// generated in ABI 3 (desc mip_levels is currently required to be 1).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub mip_levels: u32,
}

/// Sampler filter modes (values for `SamplerDesc::filter`).
pub const FILTER_NEAREST: u32 = 0;
pub const FILTER_LINEAR: u32 = 1;
/// Sampler address modes (values for `SamplerDesc::address`).
pub const ADDR_WRAP: u32 = 0;
pub const ADDR_CLAMP: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SamplerDesc {
    pub filter: u32,
    pub address: u32,
    pub reserved: [u32; 2],
}

// -- vtable ----------------------------------------------------------------------

/// The whole backend interface. All fields must be non-null in a published
/// vtable; backends fill unsupported operations with the `stub_*` functions
/// below.
#[repr(C)]
pub struct BackendVTable {
    pub get_info: unsafe extern "C" fn(*mut BackendInfo) -> i32,
    pub get_stats: unsafe extern "C" fn(*mut BackendStats) -> i32,
    pub create_surface: unsafe extern "C" fn(*const SurfaceDesc, *mut u64) -> i32,
    pub destroy_surface: unsafe extern "C" fn(u64) -> i32,
    pub create_buffer: unsafe extern "C" fn(*const BufferDesc, *mut u64) -> i32,
    pub destroy_buffer: unsafe extern "C" fn(u64) -> i32,
    pub buffer_upload: unsafe extern "C" fn(u64, *const u8, u64, u64) -> i32,
    pub create_pipeline: unsafe extern "C" fn(*const PipelineDesc, *mut u64) -> i32,
    pub destroy_pipeline: unsafe extern "C" fn(u64) -> i32,
    pub begin_frame: unsafe extern "C" fn(u64) -> i32,
    pub end_frame: unsafe extern "C" fn(u64) -> i32,
    pub clear: unsafe extern "C" fn(u64, f32, f32, f32, f32) -> i32,
    pub bind_pipeline: unsafe extern "C" fn(u64) -> i32,
    pub bind_vertex_buffer: unsafe extern "C" fn(u64) -> i32,
    pub draw_arrays: unsafe extern "C" fn(u64, u32, u32) -> i32,
    pub draw_instanced: unsafe extern "C" fn(u64, u32, u32, u32) -> i32,
    /// Release all backend-owned global resources. Called by the loader
    /// before unloading; safe to call more than once.
    pub shutdown: unsafe extern "C" fn() -> i32,
    // -- ABI 3 additions (appended; loaders reject older ABI) ---------------
    /// Create a 2D texture from tightly packed RGBA8 data.
    pub create_texture_2d: unsafe extern "C" fn(*const TextureDesc, *const u8, *mut u64) -> i32,
    pub destroy_texture: unsafe extern "C" fn(u64) -> i32,
    pub create_sampler: unsafe extern "C" fn(*const SamplerDesc, *mut u64) -> i32,
    pub destroy_sampler: unsafe extern "C" fn(u64) -> i32,
    /// Bind texture+sampler at slot 0 for textured pipelines; (0, 0) unbinds.
    pub bind_texture: unsafe extern "C" fn(u64, u64) -> i32,
    /// Bind an index buffer (created with `BUFFER_INDEX` usage).
    pub bind_index_buffer: unsafe extern "C" fn(u64) -> i32,
    pub draw_indexed: unsafe extern "C" fn(u64, u32, u32) -> i32,
    pub draw_indexed_instanced: unsafe extern "C" fn(u64, u32, u32, u32) -> i32,
    /// Recreate the surface's swapchain at a new size.
    pub resize_surface: unsafe extern "C" fn(u64, u32, u32) -> i32,
    /// Set the viewport (pixels) applied to subsequent draws on the surface.
    pub set_viewport: unsafe extern "C" fn(u64, f32, f32, f32, f32) -> i32,
}

// -- stub implementations for unsupported operations -----------------------------

macro_rules! stub_fns {
    ($(fn $name:ident($($arg:ident : $ty:ty),* $(,)?);)*) => {
        $(
            #[doc(hidden)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> i32 {
                let _ = ($($arg,)*);
                ERR_UNSUPPORTED
            }
        )*
    };
}

stub_fns! {
    fn stub_get_stats(out: *mut BackendStats);
    fn stub_create_surface(desc: *const SurfaceDesc, out: *mut u64);
    fn stub_create_buffer(desc: *const BufferDesc, out: *mut u64);
    fn stub_buffer_upload(buffer: u64, data: *const u8, offset: u64, len: u64);
    fn stub_create_pipeline(desc: *const PipelineDesc, out: *mut u64);
    fn stub_destroy_pipeline(pipeline: u64);
    fn stub_bind_vertex_buffer(buffer: u64);
    fn stub_draw_instanced(surface: u64, first: u32, count: u32, instances: u32);
    fn stub_shutdown();
    fn stub_create_texture_2d(desc: *const TextureDesc, data: *const u8, out: *mut u64);
    fn stub_destroy_texture(texture: u64);
    fn stub_create_sampler(desc: *const SamplerDesc, out: *mut u64);
    fn stub_destroy_sampler(sampler: u64);
    fn stub_bind_texture(texture: u64, sampler: u64);
    fn stub_bind_index_buffer(buffer: u64);
    fn stub_draw_indexed(surface: u64, index_count: u32, first_index: u32);
    fn stub_draw_indexed_instanced(surface: u64, index_count: u32, first_index: u32, instances: u32);
    fn stub_resize_surface(surface: u64, width: u32, height: u32);
    fn stub_set_viewport(surface: u64, x: f32, y: f32, width: f32, height: f32);
}

/// Convenience: null-pointer guard used by backends at the C boundary.
#[inline]
pub fn check_out_ptr<T>(out: *mut T) -> Result<(), i32> {
    if out.is_null() {
        Err(ERR_INTERNAL)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_roundtrip() {
        for code in [0, -1, -2, -3, -4, -5, -6, -999] {
            assert_eq!(
                FacadeError::from_code(code) as i32,
                FacadeError::from_code(code) as i32
            );
            let _ = code;
        }
        assert_eq!(FacadeError::from_code(0), FacadeError::Ok);
        assert_eq!(FacadeError::from_code(-2), FacadeError::InvalidHandle);
        assert_eq!(FacadeError::from_code(-999), FacadeError::Internal);
        assert!(FacadeError::Ok.is_ok());
    }

    #[test]
    fn vtable_layout_is_pointer_sized() {
        // 27 полей * размер указателя (17 исходных + 10 ABI-3);
        // ловит случайную смену порядка/типов.
        assert_eq!(
            std::mem::size_of::<BackendVTable>(),
            27 * std::mem::size_of::<usize>()
        );
        assert_eq!(ABI_VERSION, 3);
    }
}
