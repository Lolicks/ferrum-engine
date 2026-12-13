//! Direct3D 12 backend (Windows only; stub elsewhere so the facade loader
//! can probe it and report `ERR_UNAVAILABLE` for surface creation).
//!
//! Built-in HLSL programs are compiled with D3DCompile at pipeline creation.
//! Buffers live in UPLOAD heaps (simple, always-mapped) — a DEFAULT-heap +
//! staging-copy path with explicit resource barriers is a later,
//! benchmark-gated optimization (PIX profiling on Windows hardware).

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

/// Доступ к таблице из Rust (тесты без загрузки cdylib).
pub fn vtable() -> &'static BackendVTable {
    // SAFETY: статическая таблица живёт весь срок жизни процесса.
    unsafe { &*ferrum_backend_get_vtable() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_info_reports_dx12() {
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { platform::get_info_impl(&mut info) }, ERR_OK);
        assert_eq!(info.kind, KIND_DX12);
        assert_eq!((info.api_version_major, info.api_version_minor), (12, 0));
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

    // Эти тесты проверяют РЕАЛЬНУЮ D3D12-реализацию (капы ABI-3, валидация
    // дескрипторов, коды ошибок биндингов). На не-Windows собирается заглушка
    // с другим контрактом, поэтому тесты гейтятся по платформе.
    #[cfg(windows)]
    #[test]
    fn caps_include_abi3_features() {
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { platform::get_info_impl(&mut info) }, ERR_OK);
        for cap in [CAP_TEXTURE_2D, CAP_SAMPLER, CAP_INDEXED_DRAW, CAP_RESIZE] {
            assert_ne!(info.caps & cap, 0, "missing cap {cap}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn texture_and_sampler_validation() {
        let pixels = [255u8; 16];
        let mut out = 0u64;
        assert_eq!(
            unsafe {
                platform::create_texture_2d_impl(std::ptr::null(), pixels.as_ptr(), &mut out)
            },
            ERR_INTERNAL
        );
        let desc = |width: u32, height: u32, format: u32, mip_levels: u32| TextureDesc {
            width,
            height,
            format,
            mip_levels,
        };
        assert_eq!(
            unsafe {
                platform::create_texture_2d_impl(
                    &desc(2, 0, TEXFMT_RGBA8_UNORM, 1),
                    pixels.as_ptr(),
                    &mut out,
                )
            },
            ERR_INTERNAL
        );
        assert_eq!(
            unsafe {
                platform::create_texture_2d_impl(&desc(2, 2, 99, 1), pixels.as_ptr(), &mut out)
            },
            ERR_UNSUPPORTED
        );
        assert_eq!(
            unsafe {
                platform::create_texture_2d_impl(
                    &desc(2, 2, TEXFMT_RGBA8_UNORM, 4),
                    pixels.as_ptr(),
                    &mut out,
                )
            },
            ERR_UNSUPPORTED
        );
        let sdesc = SamplerDesc {
            filter: 99,
            address: ADDR_WRAP,
            reserved: [0; 2],
        };
        assert_eq!(
            unsafe { platform::create_sampler_impl(&sdesc, &mut out) },
            ERR_UNSUPPORTED
        );
    }

    #[cfg(windows)]
    #[test]
    fn binding_unknown_handles_is_invalid() {
        assert_eq!(
            platform::bind_texture_impl(999_999, 888_888),
            ERR_INVALID_HANDLE
        );
        assert_eq!(platform::bind_texture_impl(0, 0), ERR_OK);
        assert_eq!(
            platform::bind_index_buffer_impl(999_999),
            ERR_INVALID_HANDLE
        );
        assert_eq!(platform::bind_index_buffer_impl(0), ERR_OK);
        assert_eq!(platform::destroy_texture_impl(999_999), ERR_INVALID_HANDLE);
        assert_eq!(platform::destroy_sampler_impl(999_999), ERR_INVALID_HANDLE);
    }

    #[test]
    fn indexed_draw_outside_frame_is_internal_error() {
        assert_eq!(platform::draw_indexed_impl(9, 3, 0), ERR_INTERNAL);
        assert_eq!(
            platform::draw_indexed_instanced_impl(9, 3, 0, 2),
            ERR_INTERNAL
        );
    }

    #[cfg(windows)]
    #[test]
    fn viewport_validation() {
        assert_eq!(
            platform::set_viewport_impl(999_999, 0.0, 0.0, 100.0, 100.0),
            ERR_INVALID_HANDLE
        );
        assert_eq!(
            platform::set_viewport_impl(999_999, 0.0, 0.0, f32::NAN, 100.0),
            ERR_INTERNAL
        );
        assert_eq!(platform::resize_surface_impl(999_999, 0, 100), ERR_INTERNAL);
    }

    #[test]
    fn textured_pipeline_regression() {
        // Regression: the built-in textured PSO must be created on every
        // D3D12 device. WARP rejects it with E_INVALIDARG when the PS
        // interstage inputs are not declared in the same register order
        // as the VS outputs (SV_Position occupies register 0 on both
        // stages; TEXCOORD/COLOR then follow in registers 1/2).
        let desc = PipelineDesc {
            vertex_stride: 32,
            ..Default::default()
        };
        let mut out = 0u64;
        let code = unsafe { platform::create_pipeline_impl(&desc, &mut out) };
        if code == ERR_UNAVAILABLE {
            return; // no D3D12 device on this machine
        }
        assert_eq!(code, ERR_OK, "textured PSO rejected");
        assert_eq!(platform::destroy_pipeline_impl(out), ERR_OK);
    }

    #[test]
    fn texture_and_sampler_smoke() {
        let pixels = [200u8; 16];
        let desc = TextureDesc {
            width: 2,
            height: 2,
            format: TEXFMT_RGBA8_SRGB,
            mip_levels: 1,
        };
        let mut tex = 0u64;
        let code = unsafe { platform::create_texture_2d_impl(&desc, pixels.as_ptr(), &mut tex) };
        if code == ERR_UNAVAILABLE {
            return; // no D3D12 device (incl. WARP) on this machine
        }
        assert_eq!(code, ERR_OK);
        let sdesc = SamplerDesc {
            filter: FILTER_LINEAR,
            address: ADDR_CLAMP,
            reserved: [0; 2],
        };
        let mut samp = 0u64;
        assert_eq!(
            unsafe { platform::create_sampler_impl(&sdesc, &mut samp) },
            ERR_OK
        );
        assert_eq!(platform::bind_texture_impl(tex, samp), ERR_OK);
        assert_eq!(platform::bind_texture_impl(0, 0), ERR_OK);
        assert_eq!(platform::destroy_texture_impl(tex), ERR_OK);
        assert_eq!(platform::destroy_sampler_impl(samp), ERR_OK);
    }
}
