#[path = "../../../examples/editor-gui/src/editor.rs"]
mod editor;
use editor::EditorApp;
use egui_directx11::{split_output, Renderer};
use windows::core::{Result as DxResult, BOOL};
use windows::Win32::{
    Foundation::{HMODULE, HWND},
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0},
        Direct3D11::*,
        Dxgi::{Common::*, *},
    },
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window, WindowId},
};

struct Graphics {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain,
    renderer: Renderer,
    size: (u32, u32),
}

impl Graphics {
    fn new(window: &Window) -> DxResult<Self> {
        let RawWindowHandle::Win32(handle) = window.window_handle().unwrap().as_raw() else {
            unreachable!()
        };
        let size = window.inner_size();
        let (mut dev, mut ctx, mut swap) = (None, None, None);
        // The window outlives the swap chain. Use the same SM4 device profile as Ferrum scenes.
        unsafe {
            D3D11CreateDevice(
                None,
                if smoke() {
                    D3D_DRIVER_TYPE_WARP
                } else {
                    D3D_DRIVER_TYPE_HARDWARE
                },
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&[D3D_FEATURE_LEVEL_10_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let dev = dev.unwrap();
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: size.width,
                    Height: size.height,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                OutputWindow: HWND(handle.hwnd.get() as *mut _),
                Windowed: BOOL(1),
                SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
                ..Default::default()
            };
            factory.CreateSwapChain(&dev, &desc, &mut swap).ok()?;
            let renderer = Renderer::new(&dev)?;
            Ok(Self {
                dev,
                ctx: ctx.unwrap(),
                swap: swap.unwrap(),
                renderer,
                size: size.into(),
            })
        }
    }

    fn draw(
        &mut self,
        window: &Window,
        gui: &egui::Context,
        output: egui_directx11::RendererOutput,
    ) -> DxResult<()> {
        let size = window.inner_size();
        unsafe {
            if self.size != (size.width, size.height) {
                self.ctx.ClearState();
                self.swap.ResizeBuffers(
                    2,
                    size.width,
                    size.height,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.size = size.into();
            }
            let target: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut view = None;
            self.dev
                .CreateRenderTargetView(&target, None, Some(&mut view))?;
            let view = view.unwrap();
            self.ctx
                .ClearRenderTargetView(&view, &[0.04, 0.04, 0.04, 1.]);
            self.renderer
                .render(&self.ctx, &view, gui, output, window.scale_factor() as f32)?;
            self.ctx.OMSetRenderTargets(None, None);
            self.swap.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
}

struct Desktop {
    graphics: Option<Graphics>,
    input: Option<egui_winit::State>,
    window: Option<Window>,
    gui: egui::Context,
    editor: EditorApp,
    first: bool,
}

impl ApplicationHandler for Desktop {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let window = events
            .create_window(
                Window::default_attributes()
                    .with_title("Ferrum Editor | DX11")
                    .with_inner_size(winit::dpi::LogicalSize::new(1080., 660.)),
            )
            .unwrap();
        self.graphics = Some(Graphics::new(&window).expect("DX11 initialization"));
        self.input = Some(egui_winit::State::new(
            self.gui.clone(),
            egui::ViewportId::ROOT,
            &window,
            None,
            None,
            None,
        ));
        window.request_redraw();
        self.window = Some(window);
    }
    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (Some(window), Some(input)) = (&self.window, &mut self.input) else {
            return;
        };
        let response = input.on_window_event(window, &event);
        if response.repaint {
            window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::RedrawRequested => {
                let size = window.inner_size();
                if size.width == 0 || size.height == 0 {
                    return;
                }
                let raw = input.take_egui_input(window);
                let full = self.gui.run(raw, |ctx| self.editor.update(ctx));
                let (output, platform, views) = split_output(full);
                input.handle_platform_output(window, platform);
                self.graphics
                    .as_mut()
                    .unwrap()
                    .draw(window, &self.gui, output)
                    .expect("DX11 frame");
                if smoke() {
                    if self.first {
                        self.first = false;
                        let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(800, 540));
                        window.request_redraw();
                    } else {
                        eprintln!("DX11 WARP presented both frames");
                        events.exit();
                    }
                    return;
                }
                if self.first {
                    eprintln!("DX11 hardware FL10_0: first frame presented");
                    self.first = false;
                }
                if let Some(root) = views.get(&egui::ViewportId::ROOT) {
                    if root.repaint_delay.is_zero() {
                        window.request_redraw();
                    } else if let Some(deadline) =
                        std::time::Instant::now().checked_add(root.repaint_delay)
                    {
                        events
                            .set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
                    } else {
                        events.set_control_flow(winit::event_loop::ControlFlow::Wait);
                    }
                }
            }
            _ => (),
        }
    }
    fn new_events(&mut self, events: &ActiveEventLoop, cause: winit::event::StartCause) {
        if matches!(cause, winit::event::StartCause::ResumeTimeReached { .. }) {
            events.set_control_flow(winit::event_loop::ControlFlow::Wait);
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
    }
}

fn smoke() -> bool {
    std::env::args().any(|a| a == "--smoke-warp")
}
fn main() {
    let mut desktop = Desktop {
        graphics: None,
        input: None,
        window: None,
        gui: Default::default(),
        editor: EditorApp::new(),
        first: true,
    };
    EventLoop::new().unwrap().run_app(&mut desktop).unwrap();
}
