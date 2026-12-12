//! Direct3D 11 backend (Windows only; stub elsewhere so the facade loader
//! can probe it and report `ERR_UNAVAILABLE` for surface creation).
//!
//! Built-in HLSL programs (triangle / instanced sprites) are compiled with
//! D3DCompile at pipeline creation; custom pipeline descs carry HLSL source
//! in the shader slots. Buffers are DYNAMIC + Map(WRITE_DISCARD) uploads —
//! a staging-copy optimization is a later, benchmark-gated step.

mod platform;

use ferrum_facade::*;

/// Последний цвет clear (диагностика).
pub fn last_clear_color() -> [f32; 4] {
    platform::last_clear_color()
}

macro_rules! wrap {
    ($name:ident, $impl_name:ident, ($($arg:ident : $ty:ty),* $(,)?)) => {
        /// # Safety
        /// Caller must uphold the facade pointer/handle contracts (see `ferrum-facade`).
        #[allow(unused_unsafe)]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> i32 {
            match std::panic::catch_unwind(|| unsafe { platform::$impl_name($($arg),*) }) {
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

/// Доступ к таблице из Rust (тесты без загрузки cdylib).
pub fn vtable() -> &'static BackendVTable {
    // SAFETY: статическая таблица живёт весь срок жизни процесса.
    unsafe { &*ferrum_backend_get_vtable() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_info_reports_dx11() {
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { platform::get_info_impl(&mut info) }, ERR_OK);
        assert_eq!(info.kind, KIND_DX11);
        assert_eq!((info.api_version_major, info.api_version_minor), (11, 0));
    }

    #[test]
    fn surface_creation_never_crashes_without_valid_hwnd() {
        let mut out = 0u64;
        let code = unsafe { platform::create_surface_impl(&SurfaceDesc::default(), &mut out) };
        assert!(
            matches!(code, ERR_UNAVAILABLE | ERR_UNSUPPORTED | ERR_INTERNAL),
            "unexpected code {code}"
        );
    }

    #[test]
    fn draw_outside_frame_is_internal_error() {
        assert_eq!(platform::draw_arrays_impl(9, 0, 3), ERR_INTERNAL);
    }
}
