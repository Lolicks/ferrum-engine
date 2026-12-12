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
    buffers: Vec<(u64, u64)>, // handle -> size
    pipelines: Vec<u64>,
    next_handle: u64,
    stats: BackendStats,
    current_surface: Option<u64>,
    in_frame: bool,
    current_pipeline: Option<u64>,
    current_vertex_buffer: Option<u64>,
    last_clear: [f32; 4],
}

impl NullState {
    const fn new() -> Self {
        Self {
            surfaces: Vec::new(),
            buffers: Vec::new(),
            pipelines: Vec::new(),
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
            caps: CAP_HEADLESS | CAP_SWAPCHAIN | CAP_INSTANCING,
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
    let size = unsafe { (*desc).size };
    let mut st = lock();
    let handle = st.alloc_handle();
    st.buffers.push((handle, size));
    st.stats.buffers_created += 1;
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    match st.buffers.iter().position(|(h, _)| *h == buffer) {
        Some(pos) => {
            st.buffers.remove(pos);
            if st.current_vertex_buffer == Some(buffer) {
                st.current_vertex_buffer = None;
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
    match st.buffers.iter().find(|(h, _)| *h == buffer) {
        Some(&(_, size)) if offset.saturating_add(len) <= size => ERR_OK,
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
    let mut st = lock();
    let handle = st.alloc_handle();
    st.pipelines.push(handle);
    st.stats.pipelines_created += 1;
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_pipeline_impl(pipeline: u64) -> i32 {
    let mut st = lock();
    match st.pipelines.iter().position(|h| *h == pipeline) {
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
    if !st.pipelines.contains(&pipeline) {
        return ERR_INVALID_HANDLE;
    }
    st.current_pipeline = Some(pipeline);
    ERR_OK
}

pub fn bind_vertex_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    if !st.buffers.iter().any(|(h, _)| *h == buffer) {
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

pub fn shutdown_impl() -> i32 {
    let mut st = lock();
    st.surfaces.clear();
    st.buffers.clear();
    st.pipelines.clear();
    st.current_surface = None;
    st.in_frame = false;
    st.current_pipeline = None;
    st.current_vertex_buffer = None;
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
        assert_eq!(unsafe { (vt.end_frame)(surface) }, ERR_OK);

        let mut stats = BackendStats::default();
        assert_eq!(unsafe { (vt.get_stats)(&mut stats) }, ERR_OK);
        assert_eq!(stats.frames, 1);
        assert_eq!(stats.draw_calls, 2);
        assert_eq!(stats.vertices_drawn, 3 + 600);

        assert_eq!(unsafe { (vt.draw_arrays)(surface, 0, 3) }, ERR_INTERNAL);
        assert_eq!(unsafe { (vt.destroy_buffer)(999_999) }, ERR_INVALID_HANDLE);
        assert_eq!(unsafe { (vt.destroy_pipeline)(pipeline) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_buffer)(buffer) }, ERR_OK);
        assert_eq!(unsafe { (vt.destroy_surface)(surface) }, ERR_OK);
        assert_eq!(unsafe { (vt.shutdown)() }, ERR_OK);
    }
}
