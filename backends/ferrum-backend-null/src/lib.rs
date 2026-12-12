//! Null graphics backend: validates facade behaviour without a GPU.
//!
//! Used for headless CI, overhead measurement (< 50 ns per facade call,
//! stage 2 target) and loader tests. Handles are validated against live
//! registries; draw calls are counted, nothing is rendered.

use std::ffi::c_void;
use std::sync::Mutex;

use ferrum_facade::*;

struct NullState {
    surfaces: Vec<u64>,
    buffers: Vec<(u64, u64, u32)>,  // handle -> size, usage
    pipelines: Vec<(u64, u32)>,     // handle -> vertex_stride
    textures: Vec<(u64, u32, u32)>, // handle -> width, height
    samplers: Vec<u64>,
    viewports: Vec<(u64, [f32; 4])>,
    next_handle: u64,
    stats: BackendStats,
    current_surface: Option<u64>,
    in_frame: bool,
    current_pipeline: Option<u64>,
    current_vertex_buffer: Option<u64>,
    current_index_buffer: Option<u64>,
    current_texture: Option<(u64, u64)>,
    last_clear: [f32; 4],
}

impl NullState {
    const fn new() -> Self {
        Self {
            surfaces: Vec::new(),
            buffers: Vec::new(),
            pipelines: Vec::new(),
            textures: Vec::new(),
            samplers: Vec::new(),
            viewports: Vec::new(),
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
            current_index_buffer: None,
            current_texture: None,
            last_clear: [0.0; 4],
        }
    }

    fn alloc_handle(&mut self) -> u64 {
        let h = self.next_handle;
        self.next_handle += 1;
        h
    }
}

static STATE: Mutex<NullState> = Mutex::new(NullState::new());

fn lock() -> std::sync::MutexGuard<'static, NullState> {
    // Отравленный мьютекс после паники внутри критической секции прячем
    // в ERR_INTERNAL на уровне врапперов; здесь — в явный panic с контекстом,
    // который врапперы и перехватывают.
    STATE.lock().expect("null backend state poisoned")
}

// Логика вынесена в обычные функции: их дёргают и vtable-врапперы, и бенчмарк
// прямого вызова — разница замеров и есть overhead фасада.

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn get_info_impl(info: *mut BackendInfo) -> i32 {
    if info.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: вызывающий гарантировал валидный *mut BackendInfo (контракт фасада).
    unsafe {
        *info = BackendInfo {
            abi_version: ABI_VERSION,
            kind: KIND_NULL,
            api_version_major: 0,
            api_version_minor: 0,
            name: c"ferrum-backend-null".as_ptr(),
            caps: CAP_HEADLESS
                | CAP_SWAPCHAIN
                | CAP_INSTANCING
                | CAP_TEXTURE_2D
                | CAP_SAMPLER
                | CAP_INDEXED_DRAW
                | CAP_RESIZE,
            perf_score: 100,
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
pub unsafe fn create_surface_impl(desc: *const SurfaceDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    let mut st = lock();
    let handle = st.alloc_handle();
    st.surfaces.push(handle);
    // SAFETY: out проверен на null выше.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_surface_impl(surface: u64) -> i32 {
    let mut st = lock();
    match st.surfaces.iter().position(|h| *h == surface) {
        Some(pos) => {
            st.surfaces.remove(pos);
            st.viewports.retain(|(h, _)| *h != surface);
            if st.current_surface == Some(surface) {
                st.current_surface = None;
                st.in_frame = false;
            }
            ERR_OK
        }
        None => ERR_INVALID_HANDLE,
    }
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_buffer_impl(desc: *const BufferDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: desc валиден по контракту вызова.
    let (size, usage) = unsafe { ((*desc).size, (*desc).usage) };
    let mut st = lock();
    let handle = st.alloc_handle();
    st.buffers.push((handle, size, usage));
    st.stats.buffers_created += 1;
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    match st.buffers.iter().position(|(h, _, _)| *h == buffer) {
        Some(pos) => {
            st.buffers.remove(pos);
            if st.current_vertex_buffer == Some(buffer) {
                st.current_vertex_buffer = None;
            }
            if st.current_index_buffer == Some(buffer) {
                st.current_index_buffer = None;
            }
            ERR_OK
        }
        None => ERR_INVALID_HANDLE,
    }
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn buffer_upload_impl(buffer: u64, data: *const u8, offset: u64, len: u64) -> i32 {
    if len > 0 && data.is_null() {
        return ERR_INTERNAL;
    }
    let st = lock();
    match st.buffers.iter().find(|(h, _, _)| *h == buffer) {
        Some(&(_, size, _)) if offset.saturating_add(len) <= size => ERR_OK,
        Some(_) => ERR_INTERNAL,
        None => ERR_INVALID_HANDLE,
    }
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_pipeline_impl(desc: *const PipelineDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: desc валиден по контракту вызова.
    let stride = unsafe { (*desc).vertex_stride };
    let mut st = lock();
    let handle = st.alloc_handle();
    st.pipelines.push((handle, stride));
    st.stats.pipelines_created += 1;
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_pipeline_impl(pipeline: u64) -> i32 {
    let mut st = lock();
    match st.pipelines.iter().position(|(h, _)| *h == pipeline) {
        Some(pos) => {
            st.pipelines.remove(pos);
            if st.current_pipeline == Some(pipeline) {
                st.current_pipeline = None;
            }
            ERR_OK
        }
        None => ERR_INVALID_HANDLE,
    }
}

pub fn begin_frame_impl(surface: u64) -> i32 {
    let mut st = lock();
    if !st.surfaces.contains(&surface) {
        return ERR_INVALID_HANDLE;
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
    st.in_frame = false;
    st.stats.frames += 1;
    ERR_OK
}

pub fn clear_impl(surface: u64, r: f32, g: f32, b: f32, a: f32) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    st.last_clear = [r, g, b, a];
    ERR_OK
}

pub fn bind_pipeline_impl(pipeline: u64) -> i32 {
    let mut st = lock();
    if !st.pipelines.iter().any(|(h, _)| *h == pipeline) {
        return ERR_INVALID_HANDLE;
    }
    st.current_pipeline = Some(pipeline);
    ERR_OK
}

pub fn bind_vertex_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    if !st.buffers.iter().any(|(h, _, _)| *h == buffer) {
        return ERR_INVALID_HANDLE;
    }
    st.current_vertex_buffer = Some(buffer);
    ERR_OK
}

pub fn draw_arrays_impl(surface: u64, first: u32, count: u32) -> i32 {
    let _ = first;
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    if st.current_pipeline.is_none() || st.current_vertex_buffer.is_none() {
        return ERR_INTERNAL;
    }
    st.stats.draw_calls += 1;
    st.stats.vertices_drawn += count as u64;
    ERR_OK
}

pub fn draw_instanced_impl(surface: u64, first: u32, count: u32, instances: u32) -> i32 {
    let _ = first;
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    if st.current_pipeline.is_none() || st.current_vertex_buffer.is_none() {
        return ERR_INTERNAL;
    }
    st.stats.draw_calls += 1;
    st.stats.vertices_drawn += count as u64 * instances as u64;
    ERR_OK
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`):
/// `data` must point to `width * height * 4` readable bytes (not read here).
pub unsafe fn create_texture_2d_impl(
    desc: *const TextureDesc,
    data: *const u8,
    out: *mut u64,
) -> i32 {
    if desc.is_null() || out.is_null() || data.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: desc валиден по контракту вызова.
    let (width, height, format, mip_levels) = unsafe {
        (
            (*desc).width,
            (*desc).height,
            (*desc).format,
            (*desc).mip_levels,
        )
    };
    if width == 0 || height == 0 {
        return ERR_INTERNAL;
    }
    if mip_levels > 1 {
        return ERR_UNSUPPORTED;
    }
    if format != TEXFMT_RGBA8_UNORM && format != TEXFMT_RGBA8_SRGB {
        return ERR_UNSUPPORTED;
    }
    let mut st = lock();
    let handle = st.alloc_handle();
    st.textures.push((handle, width, height));
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_texture_impl(texture: u64) -> i32 {
    let mut st = lock();
    match st.textures.iter().position(|(h, _, _)| *h == texture) {
        Some(pos) => {
            st.textures.remove(pos);
            if matches!(st.current_texture, Some((t, _)) if t == texture) {
                st.current_texture = None;
            }
            ERR_OK
        }
        None => ERR_INVALID_HANDLE,
    }
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_sampler_impl(desc: *const SamplerDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: desc валиден по контракту вызова.
    let (filter, address) = unsafe { ((*desc).filter, (*desc).address) };
    if filter != FILTER_NEAREST && filter != FILTER_LINEAR {
        return ERR_UNSUPPORTED;
    }
    if address != ADDR_WRAP && address != ADDR_CLAMP {
        return ERR_UNSUPPORTED;
    }
    let mut st = lock();
    let handle = st.alloc_handle();
    st.samplers.push(handle);
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_sampler_impl(sampler: u64) -> i32 {
    let mut st = lock();
    match st.samplers.iter().position(|h| *h == sampler) {
        Some(pos) => {
            st.samplers.remove(pos);
            if matches!(st.current_texture, Some((_, s)) if s == sampler) {
                st.current_texture = None;
            }
            ERR_OK
        }
        None => ERR_INVALID_HANDLE,
    }
}

pub fn bind_texture_impl(texture: u64, sampler: u64) -> i32 {
    let mut st = lock();
    if texture == 0 && sampler == 0 {
        st.current_texture = None;
        return ERR_OK;
    }
    if !st.textures.iter().any(|(h, _, _)| *h == texture) || !st.samplers.contains(&sampler) {
        return ERR_INVALID_HANDLE;
    }
    st.current_texture = Some((texture, sampler));
    ERR_OK
}

pub fn bind_index_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    if buffer == 0 {
        st.current_index_buffer = None;
        return ERR_OK;
    }
    match st.buffers.iter().find(|(h, _, _)| *h == buffer) {
        Some(&(_, _, usage)) if usage & BUFFER_INDEX != 0 => {
            st.current_index_buffer = Some(buffer);
            ERR_OK
        }
        _ => ERR_INVALID_HANDLE,
    }
}

pub fn draw_indexed_impl(surface: u64, index_count: u32, _first_index: u32) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    if st.current_pipeline.is_none()
        || st.current_vertex_buffer.is_none()
        || st.current_index_buffer.is_none()
    {
        return ERR_INTERNAL;
    }
    st.stats.draw_calls += 1;
    st.stats.vertices_drawn += index_count as u64;
    ERR_OK
}

pub fn draw_indexed_instanced_impl(
    surface: u64,
    index_count: u32,
    _first_index: u32,
    instances: u32,
) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    if st.current_pipeline.is_none()
        || st.current_vertex_buffer.is_none()
        || st.current_index_buffer.is_none()
    {
        return ERR_INTERNAL;
    }
    st.stats.draw_calls += 1;
    st.stats.vertices_drawn += index_count as u64 * instances as u64;
    ERR_OK
}

pub fn resize_surface_impl(surface: u64, width: u32, height: u32) -> i32 {
    if width == 0 || height == 0 {
        return ERR_INTERNAL;
    }
    let mut st = lock();
    if !st.surfaces.contains(&surface) {
        return ERR_INVALID_HANDLE;
    }
    if st.in_frame && st.current_surface == Some(surface) {
        return ERR_INTERNAL;
    }
    st.viewports.retain(|(h, _)| *h != surface);
    ERR_OK
}

pub fn set_viewport_impl(surface: u64, x: f32, y: f32, width: f32, height: f32) -> i32 {
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite())
        || width <= 0.0
        || height <= 0.0
    {
        return ERR_INTERNAL;
    }
    let mut st = lock();
    if !st.surfaces.contains(&surface) {
        return ERR_INVALID_HANDLE;
    }
    match st.viewports.iter_mut().find(|(h, _)| *h == surface) {
        Some(entry) => entry.1 = [x, y, width, height],
        None => st.viewports.push((surface, [x, y, width, height])),
    }
    ERR_OK
}

pub fn shutdown_impl() -> i32 {
    let mut st = lock();
    st.surfaces.clear();
    st.buffers.clear();
    st.pipelines.clear();
    st.textures.clear();
    st.samplers.clear();
    st.viewports.clear();
    st.current_surface = None;
    st.in_frame = false;
    st.current_pipeline = None;
    st.current_vertex_buffer = None;
    st.current_index_buffer = None;
    st.current_texture = None;
    ERR_OK
}

/// Последний цвет clear (диагностика тестов/debug-протокола).
pub fn last_clear_color() -> [f32; 4] {
    lock().last_clear
}

macro_rules! wrap {
    ($name:ident, $impl_name:ident, ($($arg:ident : $ty:ty),* $(,)?)) => {
        /// # Safety
        /// Caller must uphold the facade pointer/handle contracts (see `ferrum-facade`).
        #[allow(unused_unsafe)]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> i32 {
            match std::panic::catch_unwind(|| unsafe { $impl_name($($arg),*) }) {
                Ok(code) => code,
                Err(_) => ERR_INTERNAL,
            }
        }
    };
}

wrap!(v_get_info, get_info_impl, (info: *mut BackendInfo));
wrap!(v_get_stats, get_stats_impl, (out: *mut BackendStats));
wrap!(
    v_create_surface,
    create_surface_impl,
    (desc: *const SurfaceDesc, out: *mut u64)
);
wrap!(v_destroy_surface, destroy_surface_impl, (surface: u64));
wrap!(
    v_create_buffer,
    create_buffer_impl,
    (desc: *const BufferDesc, out: *mut u64)
);
wrap!(v_destroy_buffer, destroy_buffer_impl, (buffer: u64));
wrap!(
    v_buffer_upload,
    buffer_upload_impl,
    (buffer: u64, data: *const u8, offset: u64, len: u64)
);
wrap!(
    v_create_pipeline,
    create_pipeline_impl,
    (desc: *const PipelineDesc, out: *mut u64)
);
wrap!(v_destroy_pipeline, destroy_pipeline_impl, (pipeline: u64));
wrap!(v_begin_frame, begin_frame_impl, (surface: u64));
wrap!(v_end_frame, end_frame_impl, (surface: u64));
wrap!(
    v_clear,
    clear_impl,
    (surface: u64, r: f32, g: f32, b: f32, a: f32)
);
wrap!(v_bind_pipeline, bind_pipeline_impl, (pipeline: u64));
wrap!(v_bind_vertex_buffer, bind_vertex_buffer_impl, (buffer: u64));
wrap!(
    v_draw_arrays,
    draw_arrays_impl,
    (surface: u64, first: u32, count: u32)
);
wrap!(
    v_draw_instanced,
    draw_instanced_impl,
    (surface: u64, first: u32, count: u32, instances: u32)
);
wrap!(v_shutdown, shutdown_impl, ());
wrap!(
    v_create_texture_2d,
    create_texture_2d_impl,
    (desc: *const TextureDesc, data: *const u8, out: *mut u64)
);
wrap!(v_destroy_texture, destroy_texture_impl, (texture: u64));
wrap!(
    v_create_sampler,
    create_sampler_impl,
    (desc: *const SamplerDesc, out: *mut u64)
);
wrap!(v_destroy_sampler, destroy_sampler_impl, (sampler: u64));
wrap!(
    v_bind_texture,
    bind_texture_impl,
    (texture: u64, sampler: u64)
);
wrap!(v_bind_index_buffer, bind_index_buffer_impl, (buffer: u64));
wrap!(
    v_draw_indexed,
    draw_indexed_impl,
    (surface: u64, index_count: u32, first_index: u32)
);
wrap!(
    v_draw_indexed_instanced,
    draw_indexed_instanced_impl,
    (surface: u64, index_count: u32, first_index: u32, instances: u32)
);
wrap!(
    v_resize_surface,
    resize_surface_impl,
    (surface: u64, width: u32, height: u32)
);
wrap!(
    v_set_viewport,
    set_viewport_impl,
    (surface: u64, x: f32, y: f32, width: f32, height: f32)
);

static VTABLE: BackendVTable = BackendVTable {
    get_info: v_get_info,
    get_stats: v_get_stats,
    create_surface: v_create_surface,
    destroy_surface: v_destroy_surface,
    create_buffer: v_create_buffer,
    destroy_buffer: v_destroy_buffer,
    buffer_upload: v_buffer_upload,
    create_pipeline: v_create_pipeline,
    destroy_pipeline: v_destroy_pipeline,
    begin_frame: v_begin_frame,
    end_frame: v_end_frame,
    clear: v_clear,
    bind_pipeline: v_bind_pipeline,
    bind_vertex_buffer: v_bind_vertex_buffer,
    draw_arrays: v_draw_arrays,
    draw_instanced: v_draw_instanced,
    shutdown: v_shutdown,
    create_texture_2d: v_create_texture_2d,
    destroy_texture: v_destroy_texture,
    create_sampler: v_create_sampler,
    destroy_sampler: v_destroy_sampler,
    bind_texture: v_bind_texture,
    bind_index_buffer: v_bind_index_buffer,
    draw_indexed: v_draw_indexed,
    draw_indexed_instanced: v_draw_indexed_instanced,
    resize_surface: v_resize_surface,
    set_viewport: v_set_viewport,
};

/// Экспортируемая точка таблицы (символ [`BACKEND_ENTRY_SYMBOL`]).
#[unsafe(no_mangle)]
/// # Safety
/// The returned pointer targets a static vtable that stays valid while
/// this library is loaded.
pub unsafe extern "C" fn ferrum_backend_get_vtable() -> *const BackendVTable {
    &VTABLE
}

/// Доступ к таблице из Rust (тесты/бенчмарки без загрузки cdylib).
pub fn vtable() -> &'static BackendVTable {
    // SAFETY: статическая таблица живёт весь срок жизни процесса.
    unsafe { &*ferrum_backend_get_vtable() }
}

// Неиспользуемые импорты c_void нужны для будущих расширений SurfaceDesc
// без изменения сигнатур; глушим явно, а не молча.
#[allow(dead_code)]
fn _unused(_: *mut c_void) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_frame_lifecycle_through_vtable() {
        let vt = vtable();
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { (vt.get_info)(&mut info) }, ERR_OK);
        assert_eq!(info.kind, KIND_NULL);
        assert_eq!(info.abi_version, ABI_VERSION);

        let mut surface = 0u64;
        let desc = SurfaceDesc::default();
        assert_eq!(unsafe { (vt.create_surface)(&desc, &mut surface) }, ERR_OK);

        let mut buffer = 0u64;
        let bdesc = BufferDesc {
            size: 1024,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        };
        assert_eq!(unsafe { (vt.create_buffer)(&bdesc, &mut buffer) }, ERR_OK);
        let data = [7u8; 16];
        assert_eq!(
            unsafe { (vt.buffer_upload)(buffer, data.as_ptr(), 0, 16) },
            ERR_OK
        );
        assert_eq!(
            unsafe { (vt.buffer_upload)(buffer, data.as_ptr(), 1020, 16) },
            ERR_INTERNAL,
            "upload past the end must be rejected"
        );

        let mut pipeline = 0u64;
        assert_eq!(
            unsafe { (vt.create_pipeline)(&PipelineDesc::default(), &mut pipeline) },
            ERR_OK
        );

        assert_eq!(unsafe { (vt.begin_frame)(surface) }, ERR_OK);
        assert_eq!(unsafe { (vt.clear)(surface, 0.1, 0.2, 0.3, 1.0) }, ERR_OK);
        assert_eq!(last_clear_color(), [0.1, 0.2, 0.3, 1.0]);
        assert_eq!(unsafe { (vt.bind_pipeline)(pipeline) }, ERR_OK);
        assert_eq!(unsafe { (vt.bind_vertex_buffer)(buffer) }, ERR_OK);
        assert_eq!(unsafe { (vt.draw_arrays)(surface, 0, 3) }, ERR_OK);
        assert_eq!(unsafe { (vt.draw_instanced)(surface, 0, 6, 100) }, ERR_OK);

        // ABI 3: index buffer + texture + sampler + indexed draws.
        let mut ibuffer = 0u64;
        let idesc = BufferDesc {
            size: 64,
            usage: BUFFER_INDEX,
            memory: MEMORY_CPU,
        };
        assert_eq!(unsafe { (vt.create_buffer)(&idesc, &mut ibuffer) }, ERR_OK);
        let indices = [0u32, 1, 2];
        assert_eq!(
            unsafe { (vt.buffer_upload)(ibuffer, indices.as_ptr().cast::<u8>(), 0, 12,) },
            ERR_OK
        );
        assert_eq!(unsafe { (vt.bind_index_buffer)(ibuffer) }, ERR_OK);
        assert_eq!(
            unsafe { (vt.bind_index_buffer)(buffer) },
            ERR_INVALID_HANDLE
        );

        let mut texture = 0u64;
        let tdesc = TextureDesc {
            width: 2,
            height: 2,
            format: TEXFMT_RGBA8_SRGB,
            mip_levels: 1,
        };
        let texels = [255u8; 16];
        assert_eq!(
            unsafe { (vt.create_texture_2d)(&tdesc, texels.as_ptr(), &mut texture) },
            ERR_OK
        );
        let mut sampler = 0u64;
        let sdesc = SamplerDesc {
            filter: FILTER_LINEAR,
            address: ADDR_CLAMP,
            reserved: [0; 2],
        };
        assert_eq!(unsafe { (vt.create_sampler)(&sdesc, &mut sampler) }, ERR_OK);
        assert_eq!(unsafe { (vt.bind_texture)(texture, sampler) }, ERR_OK);
        assert_eq!(
            unsafe { (vt.set_viewport)(surface, 0.0, 0.0, 640.0, 480.0) },
            ERR_OK
        );
        assert_eq!(unsafe { (vt.draw_indexed)(surface, 3, 0) }, ERR_OK);
        assert_eq!(
            unsafe { (vt.draw_indexed_instanced)(surface, 3, 0, 2) },
            ERR_OK
        );
        assert_eq!(unsafe { (vt.end_frame)(surface) }, ERR_OK);

        let mut stats = BackendStats::default();
        assert_eq!(unsafe { (vt.get_stats)(&mut stats) }, ERR_OK);
        assert_eq!(stats.frames, 1);
        assert_eq!(stats.draw_calls, 4);
        assert_eq!(stats.vertices_drawn, 3 + 600 + 3 + 6);

        assert_eq!(unsafe { (vt.draw_arrays)(surface, 0, 3) }, ERR_INTERNAL);
        assert_eq!(
            unsafe { (vt.bind_texture)(999_999, sampler) },
            ERR_INVALID_HANDLE
        );
        assert_eq!(
            unsafe { (vt.resize_surface)(999_999, 10, 10) },
            ERR_INVALID_HANDLE
        );
        assert_eq!(
            unsafe { (vt.set_viewport)(surface, 0.0, 0.0, f32::NAN, 10.0) },
            ERR_INTERNAL
        );
        assert_eq!(unsafe { (vt.resize_surface)(surface, 800, 600) }, ERR_OK);
        let bad_tex = TextureDesc {
            width: 2,
            height: 2,
            format: 99,
            mip_levels: 1,
        };
        assert_eq!(
            unsafe { (vt.create_texture_2d)(&bad_tex, texels.as_ptr(), &mut texture) },
            ERR_UNSUPPORTED
        );
        assert_eq!(unsafe { (vt.destroy_texture)(texture) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_sampler)(sampler) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_buffer)(999_999) }, ERR_INVALID_HANDLE);
        assert_eq!(unsafe { (vt.destroy_pipeline)(pipeline) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_buffer)(buffer) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_surface)(surface) }, ERR_OK);
        assert_eq!(unsafe { (vt.shutdown)() }, ERR_OK);
    }
}
