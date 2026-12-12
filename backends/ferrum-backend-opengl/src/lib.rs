//! OpenGL Core 3.3+ / GLES backend (glow).
//!
//! The GL context itself is owned by the windowing layer (glutin on
//! desktop, EGL surfaceless where available): it passes a
//! `glGetProcAddress`-compatible loader and an optional swap callback in
//! `SurfaceDesc`. This backend builds a `glow::Context` from that loader,
//! compiles GLSL 330 programs (built-in triangle/sprite programs when the
//! pipeline desc carries no shader source), and presents via the swap
//! callback at `end_frame`. One context per backend instance.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::Mutex;

use ferrum_facade::*;
use glow::HasContext;

/// Shared fragment shader: varies `v_color` straight through.
const FRAGMENT_SRC: &str = r#"#version 330 core
in vec4 v_color;
out vec4 out_color;
void main() { out_color = v_color; }
"#;

const TRIANGLE_VERTEX_SRC: &str = r#"#version 330 core
layout(location = 0) in vec2 position;
out vec4 v_color;
void main() {
    gl_Position = vec4(position, 0.0, 1.0);
    v_color = vec4(position * 0.5 + vec2(0.5), 0.0, 1.0);
}
"#;

const SPRITE_VERTEX_SRC: &str = r#"#version 330 core
layout(location = 0) in vec2 corner;
layout(location = 1) in vec2 offset;
layout(location = 2) in vec2 scale;
layout(location = 3) in vec4 tint;
out vec4 v_color;
void main() {
    vec2 world = offset + corner * scale;
    gl_Position = vec4(world, 0.0, 1.0);
    v_color = tint;
}
"#;

type GlLoader = unsafe extern "C" fn(*const c_char) -> *mut std::ffi::c_void;
type GlSwap = unsafe extern "C" fn(*mut std::ffi::c_void);

struct SurfaceState {
    #[allow(dead_code)]
    width: u32,
    #[allow(dead_code)]
    height: u32,
    context_handle: usize,
    swap_buffers: Option<GlSwap>,
}

struct GlBuffer {
    buffer: glow::Buffer,
    size: u64,
    target: u32,
    #[allow(dead_code)]
    facade_usage: u32,
}

struct GlPipeline {
    program: glow::Program,
    instanced: bool,
    vertex_stride: u32,
    instance_data_offset: u64,
    instance_stride: u32,
}

struct BackendState {
    context: Option<glow::Context>,
    vao: Option<glow::VertexArray>,
    surfaces: HashMap<u64, SurfaceState>,
    buffers: HashMap<u64, GlBuffer>,
    pipelines: HashMap<u64, GlPipeline>,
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
            context: None,
            vao: None,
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
        .expect("opengl backend state poisoned")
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
            kind: KIND_OPENGL,
            api_version_major: 3,
            api_version_minor: 3,
            name: c"ferrum-backend-opengl".as_ptr(),
            caps: CAP_SWAPCHAIN | CAP_INSTANCING,
            perf_score: 500,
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

#[allow(unused_unsafe)] // вложенные unsafe в замыкании загрузчика нужны по существу; clippy видит внешний блок
fn ensure_context(st: &mut BackendState, loader: GlLoader) -> Result<(), i32> {
    if st.context.is_some() {
        return Ok(());
    }
    let ctx = unsafe {
        glow::Context::from_loader_function(move |name| {
            let c_name = unsafe { CStr::from_ptr(name.as_ptr().cast::<std::ffi::c_char>()) };
            let ptr = unsafe { loader(c_name.as_ptr()) };
            ptr.cast_const()
        })
    };
    st.context = Some(ctx);
    // Один VAO на всё: атрибуты переназначаются на каждый draw.
    if let Some(gl) = &st.context {
        match unsafe { gl.create_vertex_array() } {
            Ok(vao) => st.vao = Some(vao),
            Err(e) => {
                eprintln!("ferrum opengl: VAO creation failed: {e}");
                return Err(ERR_INTERNAL);
            }
        }
    }
    Ok(())
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_surface_impl(desc: *const SurfaceDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    let (width, height, context_handle, loader, swap) = unsafe {
        (
            (*desc).width,
            (*desc).height,
            (*desc).context_handle as usize,
            (*desc).gl_get_proc_address,
            (*desc).swap_buffers,
        )
    };
    let Some(loader) = loader else {
        // Без загрузчика контекст создать нельзя — это работа оконного слоя.
        return ERR_UNAVAILABLE;
    };
    let mut st = lock();
    if let Err(code) = ensure_context(&mut st, loader) {
        return code;
    }
    let handle = st.alloc_handle();
    st.surfaces.insert(
        handle,
        SurfaceState {
            width,
            height,
            context_handle,
            swap_buffers: swap,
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
    let Some(gl) = st.context.as_ref() else {
        return ERR_UNAVAILABLE;
    };
    let target = if usage & BUFFER_UNIFORM != 0 {
        glow::UNIFORM_BUFFER
    } else if usage & BUFFER_INDEX != 0 {
        glow::ELEMENT_ARRAY_BUFFER
    } else {
        glow::ARRAY_BUFFER
    };
    let buffer = match unsafe { gl.create_buffer() } {
        Ok(b) => b,
        Err(e) => {
            eprintln!("ferrum opengl: create_buffer failed: {e}");
            return ERR_INTERNAL;
        }
    };
    unsafe { gl.bind_buffer(target, Some(buffer)) };
    unsafe { gl.buffer_data_u8_slice(target, &vec![0u8; size as usize], glow::STATIC_DRAW) };
    let handle = st.alloc_handle();
    st.buffers.insert(
        handle,
        GlBuffer {
            buffer,
            size,
            target,
            facade_usage: usage,
        },
    );
    st.stats.buffers_created += 1;
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

pub fn destroy_buffer_impl(buffer: u64) -> i32 {
    let mut st = lock();
    let Some(buf) = st.buffers.remove(&buffer) else {
        return ERR_INVALID_HANDLE;
    };
    if let Some(gl) = &st.context {
        unsafe { gl.delete_buffer(buf.buffer) };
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
    let Some(gl) = st.context.as_ref() else {
        return ERR_UNAVAILABLE;
    };
    let Some(buf) = st.buffers.get(&buffer) else {
        return ERR_INVALID_HANDLE;
    };
    if offset.saturating_add(len) > buf.size {
        return ERR_INTERNAL;
    }
    if len == 0 {
        return ERR_OK;
    }
    // SAFETY: вызывающий гарантирует валидность data[0..len].
    let slice = unsafe { std::slice::from_raw_parts(data, len as usize) };
    unsafe { gl.bind_buffer(buf.target, Some(buf.buffer)) };
    unsafe { gl.buffer_sub_data_u8_slice(buf.target, offset as i32, slice) };
    ERR_OK
}

fn compile_shader(gl: &glow::Context, ty: u32, src: &str) -> Result<glow::Shader, i32> {
    let shader = unsafe { gl.create_shader(ty) }.map_err(|_| ERR_INTERNAL)?;
    unsafe { gl.shader_source(shader, src) };
    unsafe { gl.compile_shader(shader) };
    if !unsafe { gl.get_shader_compile_status(shader) } {
        eprintln!("ferrum opengl: shader compile failed: {}", unsafe {
            gl.get_shader_info_log(shader)
        });
        unsafe { gl.delete_shader(shader) };
        return Err(ERR_INTERNAL);
    }
    Ok(shader)
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_pipeline_impl(desc: *const PipelineDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    let (vs_src, fs_src, stride, instanced, inst_off, inst_stride) = unsafe {
        let d = &*desc;
        let decode = |ptr: *const u8, len: u64| -> String {
            if len == 0 || ptr.is_null() {
                return String::new();
            }
            let bytes = std::slice::from_raw_parts(ptr, len as usize);
            String::from_utf8_lossy(bytes).into_owned()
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
    let Some(gl) = st.context.as_ref() else {
        return ERR_UNAVAILABLE;
    };
    let vs_src = if vs_src.is_empty() {
        if instanced {
            SPRITE_VERTEX_SRC.to_string()
        } else {
            TRIANGLE_VERTEX_SRC.to_string()
        }
    } else {
        vs_src
    };
    let fs_src = if fs_src.is_empty() {
        FRAGMENT_SRC.to_string()
    } else {
        fs_src
    };
    let vs = match compile_shader(gl, glow::VERTEX_SHADER, &vs_src) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let fs = match compile_shader(gl, glow::FRAGMENT_SHADER, &fs_src) {
        Ok(s) => s,
        Err(c) => {
            unsafe { gl.delete_shader(vs) };
            return c;
        }
    };
    let program = match unsafe { gl.create_program() } {
        Ok(p) => p,
        Err(_) => {
            unsafe { gl.delete_shader(vs) };
            unsafe { gl.delete_shader(fs) };
            return ERR_INTERNAL;
        }
    };
    unsafe { gl.attach_shader(program, vs) };
    unsafe { gl.attach_shader(program, fs) };
    unsafe { gl.link_program(program) };
    let linked = unsafe { gl.get_program_link_status(program) };
    unsafe { gl.delete_shader(vs) };
    unsafe { gl.delete_shader(fs) };
    if !linked {
        eprintln!("ferrum opengl: program link failed: {}", unsafe {
            gl.get_program_info_log(program)
        });
        unsafe { gl.delete_program(program) };
        return ERR_INTERNAL;
    }
    let handle = st.alloc_handle();
    st.pipelines.insert(
        handle,
        GlPipeline {
            program,
            instanced,
            vertex_stride: if stride == 0 { 8 } else { stride },
            instance_data_offset: inst_off,
            instance_stride: if inst_stride == 0 && instanced {
                32
            } else {
                inst_stride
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
    let Some(p) = st.pipelines.remove(&pipeline) else {
        return ERR_INVALID_HANDLE;
    };
    if let Some(gl) = &st.context {
        unsafe { gl.delete_program(p.program) };
    }
    if st.current_pipeline == Some(pipeline) {
        st.current_pipeline = None;
    }
    ERR_OK
}

pub fn begin_frame_impl(surface: u64) -> i32 {
    let mut st = lock();
    if !st.surfaces.contains_key(&surface) {
        return ERR_INVALID_HANDLE;
    }
    if st.in_frame {
        return ERR_INTERNAL;
    }
    if let (Some(gl), Some(vao)) = (st.context.as_ref(), st.vao.as_ref()) {
        unsafe { gl.bind_vertex_array(Some(*vao)) };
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
    let swap = st.surfaces.get(&surface).and_then(|s| s.swap_buffers);
    let ctx_handle = st
        .surfaces
        .get(&surface)
        .map(|s| s.context_handle)
        .unwrap_or(0);
    if let Some(gl) = &st.context {
        unsafe { gl.flush() };
    }
    if let Some(swap_fn) = swap {
        // SAFETY: callback и контекст принадлежат оконному слою по контракту desc.
        unsafe { swap_fn(ctx_handle as *mut std::ffi::c_void) };
    }
    st.current_surface = None;
    st.in_frame = false;
    st.stats.frames += 1;
    ERR_OK
}

pub fn clear_impl(surface: u64, r: f32, g: f32, b: f32, a: f32) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    st.clear_color = [r, g, b, a];
    if let Some(gl) = &st.context {
        unsafe { gl.clear_color(r, g, b, a) };
        unsafe { gl.clear(glow::COLOR_BUFFER_BIT) };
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
    let pipeline = st
        .pipelines
        .get(&pipeline_handle)
        .ok_or(ERR_INVALID_HANDLE)?;
    let (program, instanced, stride, inst_off, inst_stride) = (
        pipeline.program,
        pipeline.instanced,
        pipeline.vertex_stride,
        pipeline.instance_data_offset,
        pipeline.instance_stride,
    );
    let buffer_handle = st.current_vertex_buffer.ok_or(ERR_INTERNAL)?;
    let (buffer, buffer_size) = {
        let b = st.buffers.get(&buffer_handle).ok_or(ERR_INVALID_HANDLE)?;
        (b.buffer, b.size)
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
    let gl = st.context.as_ref().ok_or(ERR_UNAVAILABLE)?;
    unsafe { gl.use_program(Some(program)) };
    if instanced {
        // Каждый attrib-pointer захватывает текущий ARRAY_BUFFER: перебиндиваем перед каждым.
        unsafe { gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer)) };
        unsafe { gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0) };
        unsafe { gl.enable_vertex_attrib_array(0) };
        unsafe { gl.vertex_attrib_divisor(0, 0) };
        unsafe { gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer)) };
        unsafe {
            gl.vertex_attrib_pointer_f32(
                1,
                2,
                glow::FLOAT,
                false,
                inst_stride as i32,
                inst_off as i32,
            )
        };
        unsafe { gl.enable_vertex_attrib_array(1) };
        unsafe { gl.vertex_attrib_divisor(1, 1) };
        unsafe { gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer)) };
        unsafe {
            gl.vertex_attrib_pointer_f32(
                2,
                2,
                glow::FLOAT,
                false,
                inst_stride as i32,
                (inst_off + 8) as i32,
            )
        };
        unsafe { gl.enable_vertex_attrib_array(2) };
        unsafe { gl.vertex_attrib_divisor(2, 1) };
        unsafe { gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer)) };
        unsafe {
            gl.vertex_attrib_pointer_f32(
                3,
                4,
                glow::FLOAT,
                false,
                inst_stride as i32,
                (inst_off + 16) as i32,
            )
        };
        unsafe { gl.enable_vertex_attrib_array(3) };
        unsafe { gl.vertex_attrib_divisor(3, 1) };
        unsafe {
            gl.draw_arrays_instanced(
                glow::TRIANGLES,
                first as i32,
                count as i32,
                instances as i32,
            )
        };
        unsafe { gl.disable_vertex_attrib_array(0) };
        unsafe { gl.disable_vertex_attrib_array(1) };
        unsafe { gl.disable_vertex_attrib_array(2) };
        unsafe { gl.disable_vertex_attrib_array(3) };
    } else {
        unsafe { gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer)) };
        unsafe { gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride as i32, 0) };
        unsafe { gl.enable_vertex_attrib_array(0) };
        unsafe { gl.vertex_attrib_divisor(0, 0) };
        unsafe { gl.draw_arrays(glow::TRIANGLES, first as i32, count as i32) };
        unsafe { gl.disable_vertex_attrib_array(0) };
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
    // Сначала вынимаем объекты (иначе &st.context конфликтует с drain).
    let buffers: Vec<GlBuffer> = st.buffers.drain().map(|(_, b)| b).collect();
    let pipelines: Vec<GlPipeline> = st.pipelines.drain().map(|(_, p)| p).collect();
    let vao = st.vao.take();
    if let Some(gl) = &st.context {
        for b in &buffers {
            unsafe { gl.delete_buffer(b.buffer) };
        }
        for p in &pipelines {
            unsafe { gl.delete_program(p.program) };
        }
        if let Some(vao) = vao {
            unsafe { gl.delete_vertex_array(vao) };
        }
    }
    st.surfaces.clear();
    st.context = None;
    st.current_surface = None;
    st.current_pipeline = None;
    st.current_vertex_buffer = None;
    st.in_frame = false;
    ERR_OK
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
    // ABI 3: textures/indexed/resize not implemented on this legacy
    // backend (non-target platform per project spec) — honest stubs.
    create_texture_2d: stub_create_texture_2d,
    destroy_texture: stub_destroy_texture,
    create_sampler: stub_create_sampler,
    destroy_sampler: stub_destroy_sampler,
    bind_texture: stub_bind_texture,
    bind_index_buffer: stub_bind_index_buffer,
    draw_indexed: stub_draw_indexed,
    draw_indexed_instanced: stub_draw_indexed_instanced,
    resize_surface: stub_resize_surface,
    set_viewport: stub_set_viewport,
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
    fn get_info_reports_opengl() {
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { get_info_impl(&mut info) }, ERR_OK);
        assert_eq!(info.kind, KIND_OPENGL);
        assert_eq!((info.api_version_major, info.api_version_minor), (3, 3));
    }

    #[test]
    fn surface_without_loader_is_unavailable() {
        let mut out = 0u64;
        assert_eq!(
            unsafe { create_surface_impl(&SurfaceDesc::default(), &mut out) },
            ERR_UNAVAILABLE
        );
    }

    #[test]
    fn draw_outside_frame_is_internal_error() {
        assert_eq!(draw_arrays_impl(9, 0, 3), ERR_INTERNAL);
    }
}
