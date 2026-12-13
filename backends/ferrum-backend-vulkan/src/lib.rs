//! Vulkan 1.1+ backend (ash, dynamic loading via `Entry::load()`).
//!
//! Lifecycle: `create_surface` (windowed kinds only; HEADLESS returns
//! ERR_UNSUPPORTED — use the null backend for GPU-less tests) lazily
//! creates instance/device/swapchain. Frames are immediate-mode:
//! `begin_frame` acquires and begins a command buffer, `clear`/`draw_*`
//! record into it (renderpass begins lazily on first clear/draw so the
//! clear color is already known), `end_frame` submits and presents.
//! One frame in flight. Triple-buffered presentation prefers MAILBOX
//! when the surface offers it, FIFO otherwise.

pub mod shader;

use std::collections::HashMap;
use std::sync::Mutex;

use ash::vk;
use ferrum_facade::*;
use raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, AppKitDisplayHandle, AppKitWindowHandle,
    RawDisplayHandle, RawWindowHandle, UiKitDisplayHandle, UiKitWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle, Win32WindowHandle, WindowsDisplayHandle, XcbDisplayHandle,
    XcbWindowHandle, XlibDisplayHandle, XlibWindowHandle,
};

pub use shader::{SPRITE_INSTANCE_STRIDE, SpriteInstance, pack_sprites};

// ---------------------------------------------------------------------------
// GPU-объекты
// ---------------------------------------------------------------------------

struct Gpu {
    entry: ash::Entry,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    queue_family: u32,
    /// native_kind поверхности, с которой создан instance (None — headless-инициализация путей буферов).
    surface_kind: Option<u32>,
    render_passes: Vec<(vk::Format, vk::RenderPass)>,
    upload_pool: vk::CommandPool,
}

impl Gpu {
    fn surface_loader(&self) -> ash::khr::surface::Instance {
        ash::khr::surface::Instance::new(&self.entry, &self.instance)
    }

    fn swapchain_loader(&self) -> ash::khr::swapchain::Device {
        ash::khr::swapchain::Device::new(&self.instance, &self.device)
    }

    fn render_pass_for(&mut self, format: vk::Format) -> Result<vk::RenderPass, i32> {
        if let Some(&(_, rp)) = self.render_passes.iter().find(|(f, _)| *f == format) {
            return Ok(rp);
        }
        let attachment = vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::PRESENT_SRC_KHR);
        let reference = vk::AttachmentReference::default()
            .attachment(0)
            .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        let subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(std::slice::from_ref(&reference));
        let dependency = vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .dst_subpass(0)
            .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags::empty())
            .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE);
        let info = vk::RenderPassCreateInfo::default()
            .attachments(std::slice::from_ref(&attachment))
            .subpasses(std::slice::from_ref(&subpass))
            .dependencies(std::slice::from_ref(&dependency));
        let rp =
            unsafe { self.device.create_render_pass(&info, None) }.map_err(|_| ERR_INTERNAL)?;
        self.render_passes.push((format, rp));
        Ok(rp)
    }

    fn find_memory_type(&self, type_bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        let props = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical)
        };
        (0..props.memory_type_count).find(|i| {
            let t = props.memory_types[*i as usize];
            type_bits & (1 << i) != 0 && t.property_flags.contains(flags)
        })
    }
}

struct VkBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    facade_usage: u32,
    mapped: *mut u8, // non-null только для CPU-памяти
}

// SAFETY: доступ к VkBuffer сериализован Mutex<BackendState>; mapped
// используется только под этим мьютексом.
unsafe impl Send for VkBuffer {}

#[derive(Clone, Copy)]
struct VkPipeline {
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    instanced: bool,
    vertex_stride: u32,
    instance_data_offset: u64,
    instance_stride: u32,
}

struct SurfaceState {
    width: u32,
    height: u32,
    native_kind: u32,
    surface: vk::SurfaceKHR,
    swapchain_loader: ash::khr::swapchain::Device,
    resources: SwapchainResources,
    render_pass: vk::RenderPass,
    current_image: Option<u32>,
    renderpass_active: bool,
}

struct SwapchainResources {
    swapchain: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
    // Владеет изображениями свопчейна (уничтожаем через swapchain, поле нужно для жизни)
    #[allow(dead_code)]
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
    command_pool: vk::CommandPool,
    command_buffers: Vec<vk::CommandBuffer>,
    acquire_semaphore: vk::Semaphore,
    present_semaphore: vk::Semaphore,
    fence: vk::Fence,
}

impl SwapchainResources {
    unsafe fn destroy(&self, gpu: &Gpu) {
        // SAFETY: вызывающий гарантирует завершённость GPU-работы и то,
        // что ресурсы ещё не уничтожены (swapchain пересоздаётся целиком).
        unsafe {
            for fb in &self.framebuffers {
                gpu.device.destroy_framebuffer(*fb, None);
            }
            for view in &self.views {
                gpu.device.destroy_image_view(*view, None);
            }
            gpu.device.destroy_command_pool(self.command_pool, None);
            gpu.device.destroy_semaphore(self.acquire_semaphore, None);
            gpu.device.destroy_semaphore(self.present_semaphore, None);
            gpu.device.destroy_fence(self.fence, None);
            gpu.swapchain_loader()
                .destroy_swapchain(self.swapchain, None);
        }
    }
}

struct BackendState {
    gpu: Option<Box<Gpu>>,
    surfaces: HashMap<u64, SurfaceState>,
    buffers: HashMap<u64, VkBuffer>,
    pipelines: HashMap<u64, VkPipeline>,
    next_handle: u64,
    stats: BackendStats,
    current_surface: Option<u64>,
    in_frame: bool,
    current_pipeline: Option<u64>,
    current_vertex_buffer: Option<u64>,
    clear_color: [f32; 4],
    builtin_triangle: Option<Vec<u32>>,
    builtin_sprite: Option<Vec<u32>>,
}

impl BackendState {
    fn new() -> Self {
        Self {
            gpu: None,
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
            builtin_triangle: None,
            builtin_sprite: None,
        }
    }

    fn alloc_handle(&mut self) -> u64 {
        let h = self.next_handle;
        self.next_handle += 1;
        h
    }

    /// Сырой указатель на Gpu: Box неподвижен, а вызывающие методы держат
    /// Mutex<BackendState>, поэтому одновременного доступа к Gpu извне нет.
    fn gpu_ptr(&self) -> Option<*mut Gpu> {
        self.gpu
            .as_ref()
            .map(|g| g.as_ref() as *const Gpu as *mut Gpu)
    }
}

static STATE: std::sync::OnceLock<Mutex<BackendState>> = std::sync::OnceLock::new();

fn lock() -> std::sync::MutexGuard<'static, BackendState> {
    STATE
        .get_or_init(|| Mutex::new(BackendState::new()))
        .lock()
        .expect("vulkan backend state poisoned")
}

// ---------------------------------------------------------------------------
// Raw window handles (фасад -> raw-window-handle -> ash-window)
// ---------------------------------------------------------------------------

fn raw_handles(
    native_kind: u32,
    window_handle: usize,
    display_handle: usize,
) -> Result<(RawDisplayHandle, RawWindowHandle), i32> {
    use std::num::NonZeroIsize;
    use std::ptr::NonNull;
    let nn = |p: usize| NonNull::new(p as *mut std::ffi::c_void).ok_or(ERR_INTERNAL);
    match native_kind {
        SURFACE_WIN32 => {
            let hwnd = NonZeroIsize::new(window_handle as isize).ok_or(ERR_INTERNAL)?;
            let mut window = Win32WindowHandle::new(hwnd);
            // Конвенция фасада: для Win32 display_handle несёт HINSTANCE.
            window.hinstance = NonZeroIsize::new(display_handle as isize);
            Ok((
                RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
                RawWindowHandle::Win32(window),
            ))
        }
        SURFACE_X11 => Ok((
            RawDisplayHandle::Xlib(XlibDisplayHandle::new(
                NonNull::new(display_handle as *mut std::ffi::c_void),
                0,
            )),
            RawWindowHandle::Xlib(XlibWindowHandle::new(
                window_handle as std::os::raw::c_ulong,
            )),
        )),
        SURFACE_WAYLAND => Ok((
            RawDisplayHandle::Wayland(WaylandDisplayHandle::new(nn(display_handle)?)),
            RawWindowHandle::Wayland(WaylandWindowHandle::new(nn(window_handle)?)),
        )),
        SURFACE_ANDROID => Ok((
            RawDisplayHandle::Android(AndroidDisplayHandle::new()),
            RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(nn(window_handle)?)),
        )),
        SURFACE_XCB => Ok((
            RawDisplayHandle::Xcb(XcbDisplayHandle::new(
                NonNull::new(display_handle as *mut std::ffi::c_void),
                0,
            )),
            RawWindowHandle::Xcb(XcbWindowHandle::new(
                std::num::NonZeroU32::new(window_handle as u32).ok_or(ERR_INTERNAL)?,
            )),
        )),
        SURFACE_COCOA => Ok((
            RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
            RawWindowHandle::AppKit(AppKitWindowHandle::new(nn(window_handle)?)),
        )),
        SURFACE_UIKIT => Ok((
            RawDisplayHandle::UiKit(UiKitDisplayHandle::new()),
            RawWindowHandle::UiKit(UiKitWindowHandle::new(nn(window_handle)?)),
        )),
        _ => Err(ERR_UNSUPPORTED),
    }
}

// ---------------------------------------------------------------------------
// Инициализация Gpu
// ---------------------------------------------------------------------------

fn pick_physical(
    instance: &ash::Instance,
    surface_loader: Option<&ash::khr::surface::Instance>,
    surface: Option<vk::SurfaceKHR>,
) -> Option<(vk::PhysicalDevice, u32)> {
    let devices = unsafe { instance.enumerate_physical_devices() }.ok()?;
    let mut best: Option<(i32, vk::PhysicalDevice, u32)> = None;
    for physical in devices {
        let props = unsafe { instance.get_physical_device_properties(physical) };
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        for (idx, fam) in families.iter().enumerate() {
            if !fam.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                continue;
            }
            if let (Some(loader), Some(surf)) = (surface_loader, surface) {
                let supported = unsafe {
                    loader.get_physical_device_surface_support(physical, idx as u32, surf)
                }
                .unwrap_or(false);
                if !supported {
                    continue;
                }
            }
            let score = match props.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 100,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 10,
                _ => 1,
            };
            if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                best = Some((score, physical, idx as u32));
            }
            break; // первое подходящее графическое семейство этого устройства
        }
    }
    best.map(|(_, p, f)| (p, f))
}

fn init_gpu(
    surf_desc: Option<(u32, usize, usize)>, // (native_kind, window, display)
) -> Result<(Box<Gpu>, Option<vk::SurfaceKHR>), i32> {
    // Динамическая загрузка Vulkan (обязательное требование этапа 3).
    // SAFETY: Entry::load динамически загружает системную Vulkan-библиотеку;
    // отсутствие загрузчика/ICD корректно превращается в ERR_UNAVAILABLE.
    let entry = unsafe { ash::Entry::load() }.map_err(|_| ERR_UNAVAILABLE)?;
    let app_name = c"ferrum-engine";
    let app_info = vk::ApplicationInfo::default()
        .application_name(app_name)
        .application_version(vk::make_api_version(0, 0, 1, 0))
        .engine_name(c"ferrum")
        .api_version(vk::make_api_version(0, 1, 1, 0));

    let mut ext_ptrs: Vec<*const std::ffi::c_char> = Vec::new();
    let mut surface_khr = None;
    if let Some((kind, window, display)) = surf_desc {
        let (raw_display, _) = raw_handles(kind, window, display)?;
        let required =
            ash_window::enumerate_required_extensions(raw_display).map_err(|_| ERR_UNSUPPORTED)?;
        ext_ptrs.extend_from_slice(required);
    }
    #[cfg(target_os = "macos")]
    {
        // MoltenVK: портирование обязательно для перечисления устройств.
        ext_ptrs.push(c"VK_KHR_portability_enumeration".as_ptr());
    }
    #[allow(unused_mut)]
    let mut create_info = vk::InstanceCreateInfo::default()
        .application_info(&app_info)
        .enabled_extension_names(&ext_ptrs);
    #[cfg(target_os = "macos")]
    {
        create_info = create_info.flags(vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR);
    }
    let instance =
        unsafe { entry.create_instance(&create_info, None) }.map_err(|_| ERR_UNAVAILABLE)?;

    // Поверхность создаём до выбора устройства (нужна проверка present).
    if let Some((kind, window, display)) = surf_desc {
        let (raw_display, raw_window) = match raw_handles(kind, window, display) {
            Ok(h) => h,
            Err(code) => {
                unsafe { instance.destroy_instance(None) };
                return Err(code);
            }
        };
        match unsafe {
            ash_window::create_surface(&entry, &instance, raw_display, raw_window, None)
        } {
            Ok(s) => surface_khr = Some(s),
            Err(_) => {
                unsafe { instance.destroy_instance(None) };
                return Err(ERR_UNAVAILABLE);
            }
        }
    }

    let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
    let (physical, queue_family) =
        match pick_physical(&instance, surface_khr.map(|_| &surface_loader), surface_khr) {
            Some(v) => v,
            None => {
                if let Some(s) = surface_khr {
                    unsafe { surface_loader.destroy_surface(s, None) };
                }
                unsafe { instance.destroy_instance(None) };
                return Err(ERR_UNAVAILABLE);
            }
        };

    let priorities = [1.0f32];
    let queue_info = vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family)
        .queue_priorities(&priorities);
    let device_create =
        vk::DeviceCreateInfo::default().queue_create_infos(std::slice::from_ref(&queue_info));
    let device = match unsafe { instance.create_device(physical, &device_create, None) } {
        Ok(d) => d,
        Err(_) => {
            if let Some(s) = surface_khr {
                unsafe { surface_loader.destroy_surface(s, None) };
            }
            unsafe { instance.destroy_instance(None) };
            return Err(ERR_UNAVAILABLE);
        }
    };
    let queue = unsafe { device.get_device_queue(queue_family, 0) };
    let upload_pool = unsafe {
        device.create_command_pool(
            &vk::CommandPoolCreateInfo::default()
                .queue_family_index(queue_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
            None,
        )
    }
    .map_err(|_| ERR_INTERNAL)?;

    Ok((
        Box::new(Gpu {
            entry,
            instance,
            physical,
            device,
            queue,
            queue_family,
            surface_kind: surf_desc.map(|d| d.0),
            render_passes: Vec::new(),
            upload_pool,
        }),
        surface_khr,
    ))
}

fn build_swapchain(
    gpu: &mut Gpu,
    surface: vk::SurfaceKHR,
    width: u32,
    height: u32,
    old_swapchain: vk::SwapchainKHR,
) -> Result<SwapchainResources, i32> {
    let loader = gpu.surface_loader();
    let caps = unsafe { loader.get_physical_device_surface_capabilities(gpu.physical, surface) }
        .map_err(|_| ERR_INTERNAL)?;
    let formats = unsafe { loader.get_physical_device_surface_formats(gpu.physical, surface) }
        .map_err(|_| ERR_INTERNAL)?;
    if formats.is_empty() {
        return Err(ERR_UNSUPPORTED);
    }
    let format = formats
        .iter()
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_SRGB
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        .or_else(|| {
            formats
                .iter()
                .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
        })
        .copied()
        .unwrap_or(formats[0]);
    let present_modes =
        unsafe { loader.get_physical_device_surface_present_modes(gpu.physical, surface) }
            .map_err(|_| ERR_INTERNAL)?;
    // Mailbox предпочтителен (тройная буферизация без ожидания vsync-дрожания).
    let present_mode = if present_modes.contains(&vk::PresentModeKHR::MAILBOX) {
        vk::PresentModeKHR::MAILBOX
    } else {
        vk::PresentModeKHR::FIFO
    };
    let extent = if caps.current_extent.width != u32::MAX {
        caps.current_extent
    } else {
        vk::Extent2D {
            width: width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
            height: height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
        }
    };
    let mut image_count = caps.min_image_count + 1;
    if caps.max_image_count > 0 {
        image_count = image_count.min(caps.max_image_count);
    }
    let swapchain_info = vk::SwapchainCreateInfoKHR::default()
        .surface(surface)
        .min_image_count(image_count)
        .image_format(format.format)
        .image_color_space(format.color_space)
        .image_extent(extent)
        .image_array_layers(1)
        .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
        .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
        .pre_transform(caps.current_transform)
        .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
        .present_mode(present_mode)
        .clipped(true)
        .old_swapchain(old_swapchain);
    let swap_loader = gpu.swapchain_loader();
    let swapchain =
        unsafe { swap_loader.create_swapchain(&swapchain_info, None) }.map_err(|_| ERR_INTERNAL)?;
    let images =
        unsafe { swap_loader.get_swapchain_images(swapchain) }.map_err(|_| ERR_INTERNAL)?;

    let mut views = Vec::with_capacity(images.len());
    for image in &images {
        let view_info = vk::ImageViewCreateInfo::default()
            .image(*image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format.format)
            .components(vk::ComponentMapping::default())
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .base_mip_level(0)
                    .level_count(1)
                    .base_array_layer(0)
                    .layer_count(1),
            );
        match unsafe { gpu.device.create_image_view(&view_info, None) } {
            Ok(v) => views.push(v),
            Err(_) => return Err(ERR_INTERNAL),
        }
    }

    let render_pass = gpu.render_pass_for(format.format)?;
    let mut framebuffers = Vec::with_capacity(views.len());
    for view in &views {
        let fb_info = vk::FramebufferCreateInfo::default()
            .render_pass(render_pass)
            .attachments(std::slice::from_ref(view))
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        match unsafe { gpu.device.create_framebuffer(&fb_info, None) } {
            Ok(fb) => framebuffers.push(fb),
            Err(_) => return Err(ERR_INTERNAL),
        }
    }

    let command_pool = unsafe {
        gpu.device.create_command_pool(
            &vk::CommandPoolCreateInfo::default()
                .queue_family_index(gpu.queue_family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
            None,
        )
    }
    .map_err(|_| ERR_INTERNAL)?;
    let alloc_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(images.len() as u32);
    let command_buffers =
        unsafe { gpu.device.allocate_command_buffers(&alloc_info) }.map_err(|_| ERR_INTERNAL)?;

    let semaphore_info = vk::SemaphoreCreateInfo::default();
    let acquire_semaphore =
        unsafe { gpu.device.create_semaphore(&semaphore_info, None) }.map_err(|_| ERR_INTERNAL)?;
    let present_semaphore =
        unsafe { gpu.device.create_semaphore(&semaphore_info, None) }.map_err(|_| ERR_INTERNAL)?;
    let fence = unsafe {
        gpu.device.create_fence(
            &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
            None,
        )
    }
    .map_err(|_| ERR_INTERNAL)?;

    Ok(SwapchainResources {
        swapchain,
        format: format.format,
        extent,
        images,
        views,
        framebuffers,
        command_pool,
        command_buffers,
        acquire_semaphore,
        present_semaphore,
        fence,
    })
}

// ---------------------------------------------------------------------------
// Буферы
// ---------------------------------------------------------------------------

struct AllocBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    mapped: *mut u8,
}

fn alloc_vk_buffer(
    gpu: &Gpu,
    size: u64,
    usage: vk::BufferUsageFlags,
    cpu_memory: bool,
) -> Result<AllocBuffer, i32> {
    let alloc_size = size.max(1);
    let info = vk::BufferCreateInfo::default()
        .size(alloc_size)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let buffer = unsafe { gpu.device.create_buffer(&info, None) }.map_err(|_| ERR_INTERNAL)?;
    let req = unsafe { gpu.device.get_buffer_memory_requirements(buffer) };
    let wanted = if cpu_memory {
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
    } else {
        vk::MemoryPropertyFlags::DEVICE_LOCAL
    };
    let mem_type = gpu
        .find_memory_type(req.memory_type_bits, wanted)
        .or_else(|| {
            if cpu_memory {
                None
            } else {
                // Fallback: host-visible, чтобы хотя бы работало на экзотических драйверах.
                gpu.find_memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE)
            }
        })
        .ok_or(ERR_INTERNAL)?;
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(mem_type);
    let memory = match unsafe { gpu.device.allocate_memory(&alloc_info, None) } {
        Ok(m) => m,
        Err(_) => {
            unsafe { gpu.device.destroy_buffer(buffer, None) };
            return Err(ERR_OUT_OF_MEMORY);
        }
    };
    let bind_result = unsafe { gpu.device.bind_buffer_memory(buffer, memory, 0) };
    if bind_result.is_err() {
        unsafe {
            gpu.device.destroy_buffer(buffer, None);
            gpu.device.free_memory(memory, None);
        }
        return Err(ERR_INTERNAL);
    }
    let mapped = if cpu_memory {
        match unsafe {
            gpu.device
                .map_memory(memory, 0, alloc_size, vk::MemoryMapFlags::empty())
        } {
            Ok(p) => p as *mut u8,
            Err(_) => std::ptr::null_mut(),
        }
    } else {
        std::ptr::null_mut()
    };
    Ok(AllocBuffer {
        buffer,
        memory,
        size,
        mapped,
    })
}

fn destroy_vk_buffer(gpu: &Gpu, b: &AllocBuffer) {
    if !b.mapped.is_null() {
        unsafe { gpu.device.unmap_memory(b.memory) };
    }
    unsafe {
        gpu.device.destroy_buffer(b.buffer, None);
        gpu.device.free_memory(b.memory, None);
    }
}

/// Загрузка данных в device-local буфер через staging (холодный путь создания ресурсов).
fn upload_to_gpu_buffer(
    gpu: &Gpu,
    dst: vk::Buffer,
    dst_size: u64,
    dst_usage: u32,
    data: &[u8],
    offset: u64,
) -> Result<(), i32> {
    if offset + data.len() as u64 > dst_size {
        return Err(ERR_INTERNAL);
    }
    let staging = alloc_vk_buffer(
        gpu,
        data.len() as u64,
        vk::BufferUsageFlags::TRANSFER_SRC,
        true,
    )?;
    if staging.mapped.is_null() {
        destroy_vk_buffer(gpu, &staging);
        return Err(ERR_INTERNAL);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), staging.mapped, data.len());
    }

    let cmd_alloc = vk::CommandBufferAllocateInfo::default()
        .command_pool(gpu.upload_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    let cmds =
        unsafe { gpu.device.allocate_command_buffers(&cmd_alloc) }.map_err(|_| ERR_INTERNAL)?;
    let cmd = cmds[0];
    let result = (|| -> Result<(), i32> {
        unsafe {
            gpu.device.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
        }
        .map_err(|_| ERR_INTERNAL)?;
        let barrier_src = vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(staging.buffer)
            .offset(0)
            .size(staging.size.max(1));
        unsafe {
            gpu.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::HOST,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[barrier_src],
                &[],
            );
        }
        let copy = vk::BufferCopy::default()
            .src_offset(0)
            .dst_offset(offset)
            .size(data.len() as u64);
        unsafe {
            gpu.device
                .cmd_copy_buffer(cmd, staging.buffer, dst, &[copy]);
        }
        let dst_stage = if dst_usage & BUFFER_UNIFORM != 0 {
            vk::PipelineStageFlags::FRAGMENT_SHADER
        } else {
            vk::PipelineStageFlags::VERTEX_SHADER
        };
        let barrier_dst = vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(dst)
            .offset(offset)
            .size(data.len() as u64);
        unsafe {
            gpu.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[barrier_dst],
                &[],
            );
            gpu.device.end_command_buffer(cmd)
        }
        .map_err(|_| ERR_INTERNAL)?;
        let fence = unsafe {
            gpu.device
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
        .map_err(|_| ERR_INTERNAL)?;
        let submit_cmds = [cmd];
        let submit = vk::SubmitInfo::default().command_buffers(&submit_cmds);
        let submit_result = unsafe { gpu.device.queue_submit(gpu.queue, &[submit], fence) };
        let wait_result = submit_result.map_err(|_| ERR_INTERNAL).and_then(|_| {
            unsafe { gpu.device.wait_for_fences(&[fence], true, u64::MAX) }
                .map_err(|_| ERR_INTERNAL)
        });
        unsafe {
            gpu.device.destroy_fence(fence, None);
            gpu.device.free_command_buffers(gpu.upload_pool, &cmds);
        }
        wait_result
    })();
    destroy_vk_buffer(gpu, &staging);
    result
}

// ---------------------------------------------------------------------------
// Публичная реализация операций (для vtable-врапперов и тестов)
// ---------------------------------------------------------------------------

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
            kind: KIND_VULKAN,
            api_version_major: 1,
            api_version_minor: 1,
            name: c"ferrum-backend-vulkan".as_ptr(),
            caps: CAP_SWAPCHAIN | CAP_INSTANCING,
            perf_score: 900,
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

fn ensure_gpu_for_surface(
    st: &mut BackendState,
    desc: &SurfaceDesc,
) -> Result<(*mut Gpu, vk::SurfaceKHR), i32> {
    if let Some(gpu) = &st.gpu {
        if gpu.surface_kind != Some(desc.native_kind) {
            return Err(ERR_UNSUPPORTED);
        }
        // Instance уже создан с нужными расширениями, но surface для этого
        // дескриптора ещё не создан — создаём здесь по сохранённым полям desc.
        // (Путь повторного surface на живом Gpu нужен только при нескольких
        // окнах одного kind; создаём через те же raw handles.)
        let (raw_display, raw_window) = raw_handles(
            desc.native_kind,
            desc.window_handle as usize,
            desc.display_handle as usize,
        )?;
        let surface = unsafe {
            ash_window::create_surface(&gpu.entry, &gpu.instance, raw_display, raw_window, None)
        }
        .map_err(|_| ERR_UNAVAILABLE)?;
        let ptr = st.gpu_ptr().unwrap();
        return Ok((ptr, surface));
    }
    let (mut gpu, surface) = init_gpu(Some((
        desc.native_kind,
        desc.window_handle as usize,
        desc.display_handle as usize,
    )))?;
    let surface = surface.ok_or(ERR_INTERNAL)?;
    let ptr = gpu.as_mut() as *mut Gpu;
    st.gpu = Some(gpu);
    Ok((ptr, surface))
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_surface_impl(desc: *const SurfaceDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    // SAFETY: desc валиден по контракту вызова; копируем значения полей.
    let (kind, width, height, window, display) = unsafe {
        (
            (*desc).native_kind,
            (*desc).width,
            (*desc).height,
            (*desc).window_handle,
            (*desc).display_handle,
        )
    };
    if kind == SURFACE_HEADLESS {
        return ERR_UNSUPPORTED;
    }
    let desc_copy = SurfaceDesc {
        width,
        height,
        native_kind: kind,
        window_handle: window,
        display_handle: display,
        ..Default::default()
    };
    let mut st = lock();
    let (gpu_ptr, surface_khr) = match ensure_gpu_for_surface(&mut st, &desc_copy) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let gpu: &mut Gpu = unsafe { &mut *gpu_ptr };
    let render_pass_format;
    let resources = match build_swapchain(gpu, surface_khr, width, height, vk::SwapchainKHR::null())
    {
        Ok(r) => {
            render_pass_format = r.format;
            r
        }
        Err(code) => {
            let loader = gpu.surface_loader();
            unsafe { loader.destroy_surface(surface_khr, None) };
            return code;
        }
    };
    let render_pass = match gpu.render_pass_for(render_pass_format) {
        Ok(rp) => rp,
        Err(code) => {
            unsafe { resources.destroy(gpu) };
            let loader = gpu.surface_loader();
            unsafe { loader.destroy_surface(surface_khr, None) };
            return code;
        }
    };
    let swapchain_loader = gpu.swapchain_loader();
    let handle = st.alloc_handle();
    st.surfaces.insert(
        handle,
        SurfaceState {
            width,
            height,
            native_kind: kind,
            surface: surface_khr,
            swapchain_loader,
            resources,
            render_pass,
            current_image: None,
            renderpass_active: false,
        },
    );
    // SAFETY: out проверен на null.
    unsafe { *out = handle };
    ERR_OK
}

fn destroy_surface_locked(st: &mut BackendState, surface: u64) -> i32 {
    let Some(surf) = st.surfaces.remove(&surface) else {
        return ERR_INVALID_HANDLE;
    };
    if let Some(gpu_ptr) = st.gpu_ptr() {
        let gpu: &Gpu = unsafe { &*gpu_ptr };
        let _ = unsafe { gpu.device.device_wait_idle() };
        unsafe { surf.resources.destroy(gpu) };
        let loader = gpu.surface_loader();
        unsafe { loader.destroy_surface(surf.surface, None) };
    }
    if st.current_surface == Some(surface) {
        st.current_surface = None;
        st.in_frame = false;
    }
    ERR_OK
}

pub fn destroy_surface_impl(surface: u64) -> i32 {
    let mut st = lock();
    destroy_surface_locked(&mut st, surface)
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_buffer_impl(desc: *const BufferDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    let (size, usage, memory) = unsafe { ((*desc).size, (*desc).usage, (*desc).memory) };
    let mut st = lock();
    if st.gpu.is_none() {
        match init_gpu(None) {
            Ok((gpu, _)) => st.gpu = Some(gpu),
            Err(code) => return code,
        }
    }
    let gpu_ptr = st.gpu_ptr().unwrap();
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    let mut vk_usage = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
    if usage & BUFFER_VERTEX != 0 {
        vk_usage |= vk::BufferUsageFlags::VERTEX_BUFFER;
    }
    if usage & BUFFER_INDEX != 0 {
        vk_usage |= vk::BufferUsageFlags::INDEX_BUFFER;
    }
    if usage & BUFFER_UNIFORM != 0 {
        vk_usage |= vk::BufferUsageFlags::UNIFORM_BUFFER;
    }
    let alloc = match alloc_vk_buffer(gpu, size, vk_usage, memory == MEMORY_CPU) {
        Ok(a) => a,
        Err(code) => return code,
    };
    let handle = st.alloc_handle();
    st.buffers.insert(
        handle,
        VkBuffer {
            buffer: alloc.buffer,
            memory: alloc.memory,
            size: alloc.size,
            facade_usage: usage,
            mapped: alloc.mapped,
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
    if let Some(gpu_ptr) = st.gpu_ptr() {
        let gpu: &Gpu = unsafe { &*gpu_ptr };
        let ab = AllocBuffer {
            buffer: buf.buffer,
            memory: buf.memory,
            size: buf.size,
            mapped: buf.mapped,
        };
        destroy_vk_buffer(gpu, &ab);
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
    // SAFETY: вызывающий гарантирует валидность data[0..len] на время вызова.
    let slice = unsafe { std::slice::from_raw_parts(data, len as usize) };
    if !buf.mapped.is_null() {
        // SAFETY: mapped указывает на host-visible память размером >= offset+len (проверено выше).
        unsafe {
            std::ptr::copy_nonoverlapping(
                slice.as_ptr(),
                buf.mapped.add(offset as usize),
                slice.len(),
            );
        }
        return ERR_OK;
    }
    let Some(gpu_ptr) = st.gpu_ptr() else {
        return ERR_UNAVAILABLE;
    };
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    match upload_to_gpu_buffer(gpu, buf.buffer, buf.size, buf.facade_usage, slice, offset) {
        Ok(()) => ERR_OK,
        Err(code) => code,
    }
}

fn bytes_to_words(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.len() % 4 != 0 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect(),
    )
}

/// # Safety
/// Pointer arguments must uphold the facade contracts (see `ferrum-facade`).
pub unsafe fn create_pipeline_impl(desc: *const PipelineDesc, out: *mut u64) -> i32 {
    if desc.is_null() || out.is_null() {
        return ERR_INTERNAL;
    }
    let (vs_bytes, fs_bytes, stride, instanced, inst_off, inst_stride) = unsafe {
        let d = &*desc;
        let vs = if d.vertex_shader_len > 0 && !d.vertex_shader.is_null() {
            std::slice::from_raw_parts(d.vertex_shader, d.vertex_shader_len as usize).to_vec()
        } else {
            Vec::new()
        };
        let fs = if d.fragment_shader_len > 0 && !d.fragment_shader.is_null() {
            std::slice::from_raw_parts(d.fragment_shader, d.fragment_shader_len as usize).to_vec()
        } else {
            Vec::new()
        };
        (
            vs,
            fs,
            d.vertex_stride,
            d.instanced != 0,
            d.instance_data_offset,
            d.instance_stride,
        )
    };

    let mut st = lock();
    // RenderPass берём у живой поверхности (формат кадра).
    let (render_pass, gpu_ptr) = {
        let Some(surf) = st.surfaces.values().next() else {
            return ERR_UNAVAILABLE;
        };
        let Some(ptr) = st.gpu_ptr() else {
            return ERR_UNAVAILABLE;
        };
        (surf.render_pass, ptr)
    };
    let gpu: &mut Gpu = unsafe { &mut *gpu_ptr };

    let vs_words = if vs_bytes.is_empty() {
        let cache = if instanced {
            &mut st.builtin_sprite
        } else {
            &mut st.builtin_triangle
        };
        if cache.is_none() {
            match shader::builtin_spirv(instanced) {
                Ok(w) => *cache = Some(w),
                Err(_) => return ERR_INTERNAL,
            }
        }
        cache.clone().unwrap()
    } else {
        match bytes_to_words(&vs_bytes) {
            Some(w) => w,
            None => return ERR_INVALID_HANDLE,
        }
    };
    let fs_words = if fs_bytes.is_empty() {
        vs_words.clone()
    } else {
        match bytes_to_words(&fs_bytes) {
            Some(w) => w,
            None => return ERR_INVALID_HANDLE,
        }
    };

    let vs_module = match unsafe {
        gpu.device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vs_words), None)
    } {
        Ok(m) => m,
        Err(_) => return ERR_INTERNAL,
    };
    let fs_module = match unsafe {
        gpu.device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fs_words), None)
    } {
        Ok(m) => m,
        Err(_) => {
            unsafe { gpu.device.destroy_shader_module(vs_module, None) };
            return ERR_INTERNAL;
        }
    };

    let stride = if stride == 0 { 8 } else { stride };
    let instance_stride = if instanced {
        if inst_stride == 0 {
            shader::SPRITE_INSTANCE_STRIDE
        } else {
            inst_stride
        }
    } else {
        0
    };
    let bindings: Vec<vk::VertexInputBindingDescription>;
    let attributes: Vec<vk::VertexInputAttributeDescription>;
    if instanced {
        bindings = vec![
            vk::VertexInputBindingDescription::default()
                .binding(0)
                .stride(8)
                .input_rate(vk::VertexInputRate::VERTEX),
            vk::VertexInputBindingDescription::default()
                .binding(1)
                .stride(instance_stride)
                .input_rate(vk::VertexInputRate::INSTANCE),
        ];
        attributes = vec![
            vk::VertexInputAttributeDescription::default()
                .location(0)
                .binding(0)
                .format(vk::Format::R32G32_SFLOAT)
                .offset(0),
            vk::VertexInputAttributeDescription::default()
                .location(1)
                .binding(1)
                .format(vk::Format::R32G32_SFLOAT)
                .offset(0),
            vk::VertexInputAttributeDescription::default()
                .location(2)
                .binding(1)
                .format(vk::Format::R32G32_SFLOAT)
                .offset(8),
            vk::VertexInputAttributeDescription::default()
                .location(3)
                .binding(1)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(16),
        ];
    } else {
        bindings = vec![
            vk::VertexInputBindingDescription::default()
                .binding(0)
                .stride(stride)
                .input_rate(vk::VertexInputRate::VERTEX),
        ];
        attributes = vec![
            vk::VertexInputAttributeDescription::default()
                .location(0)
                .binding(0)
                .format(vk::Format::R32G32_SFLOAT)
                .offset(0),
        ];
    }
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&bindings)
        .vertex_attribute_descriptions(&attributes);
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vs_module)
            .name(c"vs"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fs_module)
            .name(c"fs"),
    ];
    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .scissor_count(1)
        .viewport_count(1);
    let dynamic_state = vk::PipelineDynamicStateCreateInfo::default()
        .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
    let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blend_attachment = vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(instanced)
        .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ZERO)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA);
    let blend_state = vk::PipelineColorBlendStateCreateInfo::default()
        .attachments(std::slice::from_ref(&blend_attachment));
    let layout = match unsafe {
        gpu.device
            .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None)
    } {
        Ok(l) => l,
        Err(_) => {
            unsafe {
                gpu.device.destroy_shader_module(vs_module, None);
                gpu.device.destroy_shader_module(fs_module, None);
            }
            return ERR_INTERNAL;
        }
    };
    let pipeline_info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport_state)
        .dynamic_state(&dynamic_state)
        .rasterization_state(&rasterizer)
        .multisample_state(&multisample)
        .color_blend_state(&blend_state)
        .layout(layout)
        .render_pass(render_pass)
        .subpass(0);
    let result = unsafe {
        gpu.device
            .create_graphics_pipelines(vk::PipelineCache::null(), &[pipeline_info], None)
    };
    unsafe {
        gpu.device.destroy_shader_module(vs_module, None);
        gpu.device.destroy_shader_module(fs_module, None);
    }
    let pipeline = match result {
        Ok(mut pipelines) if !pipelines.is_empty() => pipelines.remove(0),
        Ok(_) => {
            unsafe { gpu.device.destroy_pipeline_layout(layout, None) };
            return ERR_INTERNAL;
        }
        Err((created, _)) => {
            for p in created {
                unsafe { gpu.device.destroy_pipeline(p, None) };
            }
            unsafe { gpu.device.destroy_pipeline_layout(layout, None) };
            return ERR_INTERNAL;
        }
    };
    let handle = st.alloc_handle();
    st.pipelines.insert(
        handle,
        VkPipeline {
            pipeline,
            layout,
            instanced,
            vertex_stride: stride,
            instance_data_offset: inst_off,
            instance_stride,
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
    if let Some(gpu_ptr) = st.gpu_ptr() {
        let gpu: &Gpu = unsafe { &*gpu_ptr };
        unsafe {
            gpu.device.destroy_pipeline(p.pipeline, None);
            gpu.device.destroy_pipeline_layout(p.layout, None);
        }
    }
    if st.current_pipeline == Some(pipeline) {
        st.current_pipeline = None;
    }
    ERR_OK
}

fn ensure_renderpass_begun(st: &mut BackendState) -> Result<(), i32> {
    let surface_handle = st.current_surface.ok_or(ERR_INTERNAL)?;
    let image_idx = st
        .surfaces
        .get(&surface_handle)
        .and_then(|s| s.current_image)
        .ok_or(ERR_INTERNAL)?;
    if st
        .surfaces
        .get(&surface_handle)
        .map(|s| s.renderpass_active)
        .unwrap_or(false)
    {
        return Ok(());
    }
    let gpu_ptr = st.gpu_ptr().ok_or(ERR_UNAVAILABLE)?;
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    let [r, g, b, a] = st.clear_color;
    let surf = st
        .surfaces
        .get_mut(&surface_handle)
        .ok_or(ERR_INVALID_HANDLE)?;
    let cmd = surf.resources.command_buffers[image_idx as usize];
    let fb = surf.resources.framebuffers[image_idx as usize];
    let extent = surf.resources.extent;
    unsafe {
        gpu.device.cmd_begin_render_pass(
            cmd,
            &vk::RenderPassBeginInfo::default()
                .render_pass(surf.render_pass)
                .framebuffer(fb)
                .render_area(
                    vk::Rect2D::default()
                        .offset(vk::Offset2D { x: 0, y: 0 })
                        .extent(extent),
                )
                .clear_values(&[vk::ClearValue {
                    color: vk::ClearColorValue {
                        float32: [r, g, b, a],
                    },
                }]),
            vk::SubpassContents::INLINE,
        );
        gpu.device.cmd_set_viewport(
            cmd,
            0,
            &[vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        gpu.device.cmd_set_scissor(
            cmd,
            0,
            &[vk::Rect2D::default()
                .offset(vk::Offset2D { x: 0, y: 0 })
                .extent(extent)],
        );
    }
    surf.renderpass_active = true;
    Ok(())
}

pub fn begin_frame_impl(surface: u64) -> i32 {
    let mut st = lock();
    if st.in_frame {
        return ERR_INTERNAL;
    }
    let gpu_ptr = match st.gpu_ptr() {
        Some(p) => p,
        None => return ERR_UNAVAILABLE,
    };
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    // Ожидание завершения предыдущего кадра (fence сигнал);
    // затем сброс — submit в end_frame его снова выставит.
    {
        let Some(surf) = st.surfaces.get(&surface) else {
            return ERR_INVALID_HANDLE;
        };
        let fence = surf.resources.fence;
        if unsafe { gpu.device.wait_for_fences(&[fence], true, u64::MAX) }.is_err() {
            return ERR_INTERNAL;
        }
        if unsafe { gpu.device.reset_fences(&[fence]) }.is_err() {
            return ERR_INTERNAL;
        }
    }
    let acquire = |st: &mut BackendState| -> Result<u32, i32> {
        let surf = st.surfaces.get(&surface).ok_or(ERR_INVALID_HANDLE)?;
        let loader = &surf.swapchain_loader;
        let sc = surf.resources.swapchain;
        let sema = surf.resources.acquire_semaphore;
        match unsafe { loader.acquire_next_image(sc, u64::MAX, sema, vk::Fence::null()) } {
            Ok((idx, _suboptimal)) => Ok(idx),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Err(ERR_SURFACE_LOST),
            Err(_) => Err(ERR_INTERNAL),
        }
    };
    let image_idx = match acquire(&mut st) {
        Ok(i) => i,
        Err(ERR_SURFACE_LOST) => {
            // Пересоздаём свопчейн тем же экстентом и повторяем один раз.
            let (w, h, kind, old_sc) = {
                let surf = st.surfaces.get(&surface).unwrap();
                (
                    surf.width,
                    surf.height,
                    surf.native_kind,
                    surf.resources.swapchain,
                )
            };
            let surf_khr = st.surfaces.get(&surface).unwrap().surface;
            let gpu_mut: &mut Gpu = unsafe { &mut *gpu_ptr };
            let new_res = match build_swapchain(gpu_mut, surf_khr, w, h, old_sc) {
                Ok(r) => r,
                Err(code) => return code,
            };
            {
                let surf = st.surfaces.get_mut(&surface).unwrap();
                let old = std::mem::replace(&mut surf.resources, new_res);
                unsafe { old.destroy(gpu) };
                let _ = kind;
            }
            // Новый fence создан в SIGNALED состоянии — повторный acquire без wait корректен.
            match acquire(&mut st) {
                Ok(i) => i,
                Err(code) => return code,
            }
        }
        Err(code) => return code,
    };
    let Some(surf) = st.surfaces.get_mut(&surface) else {
        return ERR_INVALID_HANDLE;
    };
    let Some(&cmd) = surf.resources.command_buffers.get(image_idx as usize) else {
        // Image index from a swapchain that was just recreated.
        return ERR_SURFACE_LOST;
    };
    if unsafe {
        gpu.device
            .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
    }
    .is_err()
    {
        return ERR_INTERNAL;
    }
    if unsafe {
        gpu.device.begin_command_buffer(
            cmd,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )
    }
    .is_err()
    {
        return ERR_INTERNAL;
    }
    surf.current_image = Some(image_idx);
    surf.renderpass_active = false;
    st.current_surface = Some(surface);
    st.in_frame = true;
    ERR_OK
}

pub fn end_frame_impl(surface: u64) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    if let Err(code) = ensure_renderpass_begun(&mut st) {
        return code;
    }
    let gpu_ptr = st.gpu_ptr().ok_or(ERR_UNAVAILABLE).unwrap_or_else(|c| {
        // gpu не может пропасть в середине кадра; внутренняя инварианта.
        unreachable!("gpu missing in frame: {c}")
    });
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    let surf = st.surfaces.get_mut(&surface).expect("surface must exist");
    let image_idx = surf.current_image.expect("image acquired");
    let cmd = surf.resources.command_buffers[image_idx as usize];
    unsafe {
        gpu.device.cmd_end_render_pass(cmd);
    }
    surf.renderpass_active = false;
    surf.current_image = None;
    if unsafe { gpu.device.end_command_buffer(cmd) }.is_err() {
        st.current_surface = None;
        st.in_frame = false;
        return ERR_INTERNAL;
    }
    let wait_semaphores = [surf.resources.acquire_semaphore];
    let wait_stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
    let command_buffers = [cmd];
    let signal_semaphores = [surf.resources.present_semaphore];
    let submit = vk::SubmitInfo::default()
        .wait_semaphores(&wait_semaphores)
        .wait_dst_stage_mask(&wait_stages)
        .command_buffers(&command_buffers)
        .signal_semaphores(&signal_semaphores);
    let fence = surf.resources.fence;
    let sc = surf.resources.swapchain;
    let present_sema = surf.resources.present_semaphore;
    if unsafe { gpu.device.queue_submit(gpu.queue, &[submit], fence) }.is_err() {
        st.current_surface = None;
        st.in_frame = false;
        return ERR_INTERNAL;
    }
    let loader = &surf.swapchain_loader;
    let present_wait = [present_sema];
    let present_swapchains = [sc];
    let present_images = [image_idx];
    let present_info = vk::PresentInfoKHR::default()
        .wait_semaphores(&present_wait)
        .swapchains(&present_swapchains)
        .image_indices(&present_images);
    let present_result = unsafe { loader.queue_present(gpu.queue, &present_info) };
    st.current_surface = None;
    st.in_frame = false;
    match present_result {
        Ok(_) => {
            st.stats.frames += 1;
            ERR_OK
        }
        Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => ERR_SURFACE_LOST,
        Err(_) => ERR_INTERNAL,
    }
}

pub fn clear_impl(surface: u64, r: f32, g: f32, b: f32, a: f32) -> i32 {
    let mut st = lock();
    if st.current_surface != Some(surface) || !st.in_frame {
        return ERR_INTERNAL;
    }
    st.clear_color = [r, g, b, a];
    match ensure_renderpass_begun(&mut st) {
        Ok(()) => ERR_OK,
        Err(code) => code,
    }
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
    let pipeline = *st
        .pipelines
        .get(&pipeline_handle)
        .ok_or(ERR_INVALID_HANDLE)?;
    let buffer_handle = st.current_vertex_buffer.ok_or(ERR_INTERNAL)?;
    let buffer_size = st
        .buffers
        .get(&buffer_handle)
        .ok_or(ERR_INVALID_HANDLE)?
        .size;
    let needed: u64 = if pipeline.instanced {
        let vertex_bytes = (first as u64 * 8).saturating_add(count as u64 * 8);
        let instance_bytes = pipeline
            .instance_data_offset
            .saturating_add(instances as u64 * pipeline.instance_stride as u64);
        vertex_bytes.max(instance_bytes)
    } else {
        (first as u64 * pipeline.vertex_stride as u64)
            .saturating_add(count as u64 * pipeline.vertex_stride as u64)
    };
    if needed > buffer_size {
        return Err(ERR_INTERNAL);
    }
    ensure_renderpass_begun(st)?;
    let gpu_ptr = st.gpu_ptr().ok_or(ERR_UNAVAILABLE)?;
    let gpu: &Gpu = unsafe { &*gpu_ptr };
    let surf = st.surfaces.get(&surface).ok_or(ERR_INVALID_HANDLE)?;
    let image_idx = surf.current_image.ok_or(ERR_INTERNAL)?;
    let cmd = surf.resources.command_buffers[image_idx as usize];
    let vk_buffer = st.buffers.get(&buffer_handle).unwrap().buffer;
    unsafe {
        gpu.device
            .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline.pipeline);
        if pipeline.instanced {
            gpu.device.cmd_bind_vertex_buffers(
                cmd,
                0,
                &[vk_buffer, vk_buffer],
                &[0, pipeline.instance_data_offset],
            );
            gpu.device.cmd_draw(cmd, count, instances, first, 0);
        } else {
            gpu.device
                .cmd_bind_vertex_buffers(cmd, 0, &[vk_buffer], &[0]);
            gpu.device.cmd_draw(cmd, count, 1, first, 0);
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
    // draw_instanced на не-инстансовом pipeline трактуем как обычный draw
    // с instanceCount — Vulkan запретит, если pipeline не instanced layout;
    // проверяет draw_common через pipeline.instanced в расчёте needed.
    draw_common(&mut st, surface, first, count, instances).map_or_else(|c| c, |_| ERR_OK)
}

pub fn shutdown_impl() -> i32 {
    let mut st = lock();
    // Сначала поверхности (они ссылаются на device), затем объекты, затем Gpu.
    let surface_handles: Vec<u64> = st.surfaces.keys().copied().collect();
    for h in surface_handles {
        let _ = destroy_surface_locked(&mut st, h);
    }
    if let Some(gpu_ptr) = st.gpu_ptr() {
        let gpu: &Gpu = unsafe { &*gpu_ptr };
        for (_, p) in st.pipelines.drain() {
            unsafe {
                gpu.device.destroy_pipeline(p.pipeline, None);
                gpu.device.destroy_pipeline_layout(p.layout, None);
            }
        }
        let buffers: Vec<VkBuffer> = st.buffers.drain().map(|(_, b)| b).collect();
        for buf in &buffers {
            let ab = AllocBuffer {
                buffer: buf.buffer,
                memory: buf.memory,
                size: buf.size,
                mapped: buf.mapped,
            };
            destroy_vk_buffer(gpu, &ab);
        }
    } else {
        st.pipelines.clear();
        st.buffers.clear();
    }
    if let Some(mut gpu) = st.gpu.take() {
        unsafe {
            let _ = gpu.device.device_wait_idle();
            gpu.device.destroy_command_pool(gpu.upload_pool, None);
            for (_, rp) in gpu.render_passes.drain(..) {
                gpu.device.destroy_render_pass(rp, None);
            }
            gpu.device.destroy_device(None);
            gpu.instance.destroy_instance(None);
        }
        gpu.render_passes.clear();
    }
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
    fn get_info_reports_vulkan() {
        let mut info = BackendInfo::default();
        assert_eq!(unsafe { get_info_impl(&mut info) }, ERR_OK);
        assert_eq!(info.kind, KIND_VULKAN);
        assert_eq!(info.abi_version, ABI_VERSION);
        assert!(info.caps & CAP_INSTANCING != 0);
    }

    #[test]
    fn headless_surface_is_unsupported_not_a_crash() {
        // На хосте без Vulkan ICD любая GPU-инициализация возвращает
        // ERR_UNAVAILABLE; headless-поверхность — детерминированно UNSUPPORTED.
        let mut out = 0u64;
        let code = unsafe { create_surface_impl(&SurfaceDesc::default(), &mut out) };
        assert!(
            code == ERR_UNSUPPORTED || code == ERR_UNAVAILABLE,
            "unexpected code {code}"
        );
    }

    #[test]
    fn hardcoded_draw_outside_frame_is_internal_error() {
        assert_eq!(draw_arrays_impl(4242, 0, 3), ERR_INTERNAL);
    }
}
