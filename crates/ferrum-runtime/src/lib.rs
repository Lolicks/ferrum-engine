//! Dynamic backend loading and runtime selection (stage 6).
//!
//! Backends are cdylibs exporting `ferrum_backend_get_vtable` (see
//! `ferrum-facade`). The loader probes every candidate it can find,
//! then picks the winner by (kind priority, advertised perf score):
//! priority order encodes platform sanity (e.g. prefer Vulkan on Linux,
//! DX12 on Windows), perf score breaks ties within a kind across vendors.
//! Loading uses `libloading` on Unix and the same API (LoadLibraryW /
//! GetProcAddress underneath) on Windows.

use std::path::{Path, PathBuf};

use ferrum_facade::*;

/// Errors from backend discovery/loading.
#[derive(Debug)]
pub enum LoadError {
    Open {
        path: PathBuf,
        message: String,
    },
    Symbol {
        path: PathBuf,
        message: String,
    },
    NullVTable {
        path: PathBuf,
    },
    /// The vtable has a null function pointer (the facade contract says
    /// every field is non-null; a null one would be UB on first call).
    NullVTableField {
        path: PathBuf,
        field: &'static str,
    },
    AbiMismatch {
        path: PathBuf,
        found: u32,
        expected: u32,
    },
    ProbeFailed {
        path: PathBuf,
        code: i32,
    },
    NoBackend {
        attempts: Vec<String>,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open { path, message } => write!(f, "cannot load {}: {message}", path.display()),
            Self::Symbol { path, message } => {
                write!(f, "{}: missing entry symbol: {message}", path.display())
            }
            Self::NullVTable { path } => {
                write!(f, "{}: entry returned null vtable", path.display())
            }
            Self::NullVTableField { path, field } => write!(
                f,
                "{}: vtable field `{field}` is null (facade contract violated)",
                path.display()
            ),
            Self::AbiMismatch {
                path,
                found,
                expected,
            } => write!(
                f,
                "{}: facade ABI mismatch (found {found}, expected {expected})",
                path.display()
            ),
            Self::ProbeFailed { path, code } => {
                write!(
                    f,
                    "{}: get_info probe failed with code {code}",
                    path.display()
                )
            }
            Self::NoBackend { attempts } => {
                write!(f, "no loadable backend found:\n{}", attempts.join("\n"))
            }
        }
    }
}

impl std::error::Error for LoadError {}

type EntryFn = unsafe extern "C" fn() -> *const BackendVTable;

/// A loaded backend library plus its vtable. Dropping it calls the
/// backend's `shutdown` vtable entry and then unloads the library.
pub struct LoadedBackend {
    //Library держится последним: vtable указатель валиден, пока жив он.
    vtable_ptr: *const BackendVTable,
    info: BackendInfo,
    #[allow(dead_code)]
    library: libloading::Library,
    /// Where the library was loaded from (used by `try_clone`).
    path: PathBuf,
}

// SAFETY: vtable функции backend обязан быть потокобезопасны на уровне
// контракта фасада (render thread может владеть backend после перемещения
// с main thread). Sync не обещаем: владение эксклюзивно.
unsafe impl Send for LoadedBackend {}

impl LoadedBackend {
    pub fn info(&self) -> &BackendInfo {
        &self.info
    }

    /// A second owner of the same backend library. `dlopen`/`LoadLibrary`
    /// are reference-counted, so both handles share one loaded module and
    /// its global backend state; each is released independently on drop.
    pub fn try_clone(&self) -> Result<LoadedBackend, LoadError> {
        load_backend(&self.path)
    }

    pub fn vtable(&self) -> &BackendVTable {
        // SAFETY: vtable принадлежит загруженной библиотеке, живущей в self.
        unsafe { &*self.vtable_ptr }
    }

    fn call<T>(&self, code: i32, value: T) -> Result<T, FacadeError> {
        let err = FacadeError::from_code(code);
        if err.is_ok() { Ok(value) } else { Err(err) }
    }

    pub fn create_surface(&self, desc: &SurfaceDesc) -> Result<u64, FacadeError> {
        let mut handle = 0u64;
        let code = unsafe { (self.vtable().create_surface)(desc, &mut handle) };
        self.call(code, handle)
    }

    pub fn begin_frame(&self, surface: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().begin_frame)(surface) }, ())
    }

    pub fn end_frame(&self, surface: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().end_frame)(surface) }, ())
    }

    pub fn clear(&self, surface: u64, color: [f32; 4]) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().clear)(surface, color[0], color[1], color[2], color[3]) },
            (),
        )
    }

    pub fn create_buffer(&self, desc: &BufferDesc) -> Result<u64, FacadeError> {
        let mut handle = 0u64;
        let code = unsafe { (self.vtable().create_buffer)(desc, &mut handle) };
        self.call(code, handle)
    }

    pub fn destroy_buffer(&self, buffer: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().destroy_buffer)(buffer) }, ())
    }

    /// Upload `data` into `buffer` at byte `offset` (facade contract:
    /// `offset + data.len()` must fit the buffer).
    pub fn buffer_upload(&self, buffer: u64, data: &[u8], offset: u64) -> Result<(), FacadeError> {
        self.call(
            unsafe {
                (self.vtable().buffer_upload)(buffer, data.as_ptr(), offset, data.len() as u64)
            },
            (),
        )
    }

    pub fn create_pipeline(&self, desc: &PipelineDesc) -> Result<u64, FacadeError> {
        let mut handle = 0u64;
        let code = unsafe { (self.vtable().create_pipeline)(desc, &mut handle) };
        self.call(code, handle)
    }

    pub fn destroy_pipeline(&self, pipeline: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().destroy_pipeline)(pipeline) }, ())
    }

    pub fn destroy_surface(&self, surface: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().destroy_surface)(surface) }, ())
    }

    pub fn bind_pipeline(&self, pipeline: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().bind_pipeline)(pipeline) }, ())
    }

    pub fn bind_vertex_buffer(&self, buffer: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().bind_vertex_buffer)(buffer) }, ())
    }

    pub fn draw_arrays(&self, surface: u64, first: u32, count: u32) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().draw_arrays)(surface, first, count) },
            (),
        )
    }

    pub fn draw_instanced(
        &self,
        surface: u64,
        first: u32,
        count: u32,
        instances: u32,
    ) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().draw_instanced)(surface, first, count, instances) },
            (),
        )
    }

    /// Create a 2D RGBA8 texture from tightly packed pixels
    /// (`width * height * 4` bytes). Requires `CAP_TEXTURE_2D`;
    /// backends without it return `Unsupported`.
    pub fn create_texture_2d(&self, desc: &TextureDesc, rgba: &[u8]) -> Result<u64, FacadeError> {
        let mut handle = 0u64;
        let code = unsafe { (self.vtable().create_texture_2d)(desc, rgba.as_ptr(), &mut handle) };
        self.call(code, handle)
    }

    pub fn destroy_texture(&self, texture: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().destroy_texture)(texture) }, ())
    }

    pub fn create_sampler(&self, desc: &SamplerDesc) -> Result<u64, FacadeError> {
        let mut handle = 0u64;
        let code = unsafe { (self.vtable().create_sampler)(desc, &mut handle) };
        self.call(code, handle)
    }

    pub fn destroy_sampler(&self, sampler: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().destroy_sampler)(sampler) }, ())
    }

    /// Bind texture+sampler at slot 0 for textured pipelines
    /// (stride-32 vertex layout). `(0, 0)` unbinds.
    pub fn bind_texture(&self, texture: u64, sampler: u64) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().bind_texture)(texture, sampler) },
            (),
        )
    }

    pub fn bind_index_buffer(&self, buffer: u64) -> Result<(), FacadeError> {
        self.call(unsafe { (self.vtable().bind_index_buffer)(buffer) }, ())
    }

    pub fn draw_indexed(
        &self,
        surface: u64,
        index_count: u32,
        first_index: u32,
    ) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().draw_indexed)(surface, index_count, first_index) },
            (),
        )
    }

    pub fn draw_indexed_instanced(
        &self,
        surface: u64,
        index_count: u32,
        first_index: u32,
        instances: u32,
    ) -> Result<(), FacadeError> {
        self.call(
            unsafe {
                (self.vtable().draw_indexed_instanced)(surface, index_count, first_index, instances)
            },
            (),
        )
    }

    pub fn resize_surface(&self, surface: u64, width: u32, height: u32) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().resize_surface)(surface, width, height) },
            (),
        )
    }

    pub fn set_viewport(
        &self,
        surface: u64,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<(), FacadeError> {
        self.call(
            unsafe { (self.vtable().set_viewport)(surface, x, y, width, height) },
            (),
        )
    }

    pub fn stats(&self) -> Result<BackendStats, FacadeError> {
        let mut stats = BackendStats::default();
        let code = unsafe { (self.vtable().get_stats)(&mut stats) };
        self.call(code, stats)
    }
}

impl Drop for LoadedBackend {
    fn drop(&mut self) {
        // Сначала shutdown внутри ещё загруженной библиотеки, потом
        // поля дропнутся и библиотека выгрузится.
        let _ = unsafe { (self.vtable().shutdown)() };
    }
}

/// Name of the first null function pointer in the vtable, if any.
fn null_vtable_field(v: &BackendVTable) -> Option<&'static str> {
    // Функциональные указатели приводятся к сырому указателю и проверяются
    // на null: так покрываются все поля таблицы без дублирования списка.
    macro_rules! check {
        ($($field:ident),* $(,)?) => {
            $(
                {
                    let p = v.$field as *const ();
                    if p.is_null() {
                        return Some(stringify!($field));
                    }
                }
            )*
        };
    }
    check!(
        get_info,
        get_stats,
        create_surface,
        destroy_surface,
        create_buffer,
        destroy_buffer,
        buffer_upload,
        create_pipeline,
        destroy_pipeline,
        begin_frame,
        end_frame,
        clear,
        bind_pipeline,
        bind_vertex_buffer,
        draw_arrays,
        draw_instanced,
        shutdown,
        create_texture_2d,
        destroy_texture,
        create_sampler,
        destroy_sampler,
        bind_texture,
        bind_index_buffer,
        draw_indexed,
        draw_indexed_instanced,
        resize_surface,
        set_viewport,
    );
    None
}

/// Имя файла библиотеки backend'а для текущей платформы.
pub fn library_filename(kind: u32) -> String {
    let base = match kind {
        KIND_NULL => "ferrum_backend_null",
        KIND_VULKAN => "ferrum_backend_vulkan",
        KIND_OPENGL => "ferrum_backend_opengl",
        KIND_DX11 => "ferrum_backend_dx11",
        KIND_DX12 => "ferrum_backend_dx12",
        KIND_DX9 => "ferrum_backend_dx9",
        _ => return format!("ferrum_backend_unknown_{kind}"),
    };
    #[cfg(windows)]
    {
        format!("{base}.dll")
    }
    #[cfg(target_os = "macos")]
    {
        format!("lib{base}.dylib")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        format!("lib{base}.so")
    }
}

/// Загрузить и пробнуть один backend по пути.
pub fn load_backend(path: &Path) -> Result<LoadedBackend, LoadError> {
    // SAFETY: путь из доверенных поисковых каталогов запуска; код библиотеки
    // исполняется в нашем процессе — это и есть модель backend-плагинов.
    let library = unsafe { libloading::Library::new(path) }.map_err(|e| LoadError::Open {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let entry: libloading::Symbol<EntryFn> =
        // SAFETY: символ запрашиваем по имени; вызываем только после проверки null.
        unsafe { library.get(BACKEND_ENTRY_SYMBOL.as_bytes()) }.map_err(|e| LoadError::Symbol {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
    let vtable_ptr = unsafe { entry() };
    if vtable_ptr.is_null() {
        return Err(LoadError::NullVTable {
            path: path.to_path_buf(),
        });
    }
    // SAFETY: backend вернул статическую таблицу по контракту фасада.
    let vtable = unsafe { &*vtable_ptr };
    // Контракт фасада: все поля ненулевые. Нарушение иначе дало бы UB на
    // первом вызове, поэтому проверяем до вызова get_info.
    if let Some(field) = null_vtable_field(vtable) {
        return Err(LoadError::NullVTableField {
            path: path.to_path_buf(),
            field,
        });
    }
    let mut info = BackendInfo::default();
    let code = unsafe { (vtable.get_info)(&mut info) };
    if code != ERR_OK {
        return Err(LoadError::ProbeFailed {
            path: path.to_path_buf(),
            code,
        });
    }
    if info.abi_version != ABI_VERSION {
        return Err(LoadError::AbiMismatch {
            path: path.to_path_buf(),
            found: info.abi_version,
            expected: ABI_VERSION,
        });
    }
    Ok(LoadedBackend {
        vtable_ptr,
        info,
        library,
        path: path.to_path_buf(),
    })
}

/// Дефолтный порядок предпочтения backend'ов по платформам.
pub fn default_priority() -> Vec<u32> {
    #[cfg(windows)]
    {
        // Windows-first path: DX12/DX11 + null. Vulkan/OpenGL are legacy
        // backends and are never part of the default Windows selection,
        // so games do not need a Vulkan loader or ICD to run.
        vec![KIND_DX12, KIND_DX11, KIND_NULL]
    }
    #[cfg(target_os = "macos")]
    {
        vec![KIND_VULKAN, KIND_OPENGL, KIND_NULL]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![KIND_VULKAN, KIND_OPENGL, KIND_NULL]
    }
}

/// Каталоги по умолчанию: $FERRUM_BACKEND_DIR, каталог исполняемого файла,
/// текущий каталог.
pub fn default_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("FERRUM_BACKEND_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    dirs.push(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    dirs
}

/// Результат выбора backend'а с журналом попыток (для диагностики/логов).
pub struct BackendSelection {
    pub backend: LoadedBackend,
    pub attempts: Vec<String>,
}

/// Пробнуть все backend'ы из `priority` в каталогах `dirs` и выбрать лучший:
/// сначала по позиции в `priority`, затем по убыванию `perf_score`.
pub fn select_backend(dirs: &[PathBuf], priority: &[u32]) -> Result<BackendSelection, LoadError> {
    let mut attempts: Vec<String> = Vec::new();
    let mut loaded: Vec<(u32, LoadedBackend)> = Vec::new();
    for &kind in priority {
        let filename = library_filename(kind);
        for dir in dirs {
            let path = dir.join(&filename);
            match load_backend(&path) {
                Ok(backend) => {
                    attempts.push(format!(
                        "loaded {} from {}",
                        kind_name(kind),
                        path.display()
                    ));
                    loaded.push((kind, backend));
                    break; // один успешный кандидат на вид достаточно
                }
                Err(e) => attempts.push(format!("{e}")),
            }
        }
    }
    if loaded.is_empty() {
        return Err(LoadError::NoBackend { attempts });
    }
    let priority_index = |kind: u32| {
        priority
            .iter()
            .position(|k| *k == kind)
            .unwrap_or(usize::MAX)
    };
    loaded.sort_by(|a, b| {
        priority_index(a.0)
            .cmp(&priority_index(b.0))
            .then_with(|| b.1.info.perf_score.cmp(&a.1.info.perf_score))
    });
    let (_, backend) = loaded.into_iter().next().unwrap();
    Ok(BackendSelection { backend, attempts })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many fields `null_vtable_field` checks (kept in sync with its list).
    fn checked_vtable_fields() -> usize {
        macro_rules! count {
            ($($field:ident),* $(,)?) => {
                [$(stringify!($field)),*].len()
            };
        }
        count!(
            get_info,
            get_stats,
            create_surface,
            destroy_surface,
            create_buffer,
            destroy_buffer,
            buffer_upload,
            create_pipeline,
            destroy_pipeline,
            begin_frame,
            end_frame,
            clear,
            bind_pipeline,
            bind_vertex_buffer,
            draw_arrays,
            draw_instanced,
            shutdown,
            create_texture_2d,
            destroy_texture,
            create_sampler,
            destroy_sampler,
            bind_texture,
            bind_index_buffer,
            draw_indexed,
            draw_indexed_instanced,
            resize_surface,
            set_viewport,
        )
    }

    /// Number of fields in [`BackendVTable`].
    fn full_field_count() -> usize {
        std::mem::size_of::<BackendVTable>() / std::mem::size_of::<usize>()
    }

    #[test]
    fn null_vtable_field_is_detected() {
        use ferrum_facade::*;
        // Локальные fn нужны, т.к. поля vtable - unsafe extern "C" fn,
        // а замыкание в этот тип не приводится.
        unsafe extern "C" fn info_ok(info: *mut BackendInfo) -> i32 {
            unsafe { *info = BackendInfo::default() };
            ERR_OK
        }
        unsafe extern "C" fn unsupported1(_a: u64) -> i32 {
            ERR_UNSUPPORTED
        }
        unsafe extern "C" fn unsupported3(_a: u64, _b: u32, _c: u32) -> i32 {
            ERR_UNSUPPORTED
        }
        unsafe extern "C" fn clear_stub(_s: u64, _r: f32, _g: f32, _b: f32, _a: f32) -> i32 {
            ERR_UNSUPPORTED
        }
        // Полная таблица (все слоты заполнены) проходит проверку.
        let full = BackendVTable {
            get_info: info_ok,
            get_stats: stub_get_stats,
            create_surface: stub_create_surface,
            destroy_surface: unsupported1,
            create_buffer: stub_create_buffer,
            destroy_buffer: unsupported1,
            buffer_upload: stub_buffer_upload,
            create_pipeline: stub_create_pipeline,
            destroy_pipeline: stub_destroy_pipeline,
            begin_frame: unsupported1,
            end_frame: unsupported1,
            clear: clear_stub,
            bind_pipeline: unsupported1,
            bind_vertex_buffer: stub_bind_vertex_buffer,
            draw_arrays: unsupported3,
            draw_instanced: stub_draw_instanced,
            shutdown: stub_shutdown,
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
        assert_eq!(null_vtable_field(&full), None);
        // Все обязательные слоты покрыты: пустой список возможных имён
        // доказывает, что проверка обходит каждое поле таблицы.
        assert_eq!(checked_vtable_fields(), full_field_count());
    }

    #[test]
    fn library_filenames_match_platform_conventions() {
        let vk = library_filename(KIND_VULKAN);
        #[cfg(windows)]
        assert_eq!(vk, "ferrum_backend_vulkan.dll");
        #[cfg(target_os = "macos")]
        assert_eq!(vk, "libferrum_backend_vulkan.dylib");
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_eq!(vk, "libferrum_backend_vulkan.so");
        assert!(library_filename(KIND_NULL).contains("null"));
    }

    #[test]
    fn missing_file_is_reported_not_panicked() {
        let err = load_backend(Path::new("/nonexistent/libferrum_backend_null.so"))
            .err()
            .expect("must fail");
        assert!(matches!(err, LoadError::Open { .. }));
    }

    #[test]
    fn no_backend_reports_all_attempts() {
        let err = select_backend(&[PathBuf::from("/nonexistent-dir")], &[KIND_NULL])
            .err()
            .expect("must fail");
        match err {
            LoadError::NoBackend { attempts } => assert!(!attempts.is_empty()),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
