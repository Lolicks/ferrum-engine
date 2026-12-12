//! Windowing layer (winit): turns native window handles into the facade's
//! `SurfaceDesc` ingredient values (native kind + raw pointer pair).
//!
//! The layer owns no rendering: games call [`run_with_window`] with a
//! callback receiving [`WindowInfo`] on creation and every resize, then
//! hand those values to ferrum-runtime/backend surface creation.
//! Wayland and X11/XCB are both first-class (modern winit on X11 yields
//! XCB handles); unsupported platforms report kind 0.

use ferrum_facade::*;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::{Window, WindowAttributes, WindowId};

/// Native surface ingredients extracted from a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowInfo {
    pub native_kind: u32,
    pub window_handle: usize,
    pub display_handle: usize,
    pub width: u32,
    pub height: u32,
}

/// Pure mapping from raw handles (unit-testable without a display server).
pub fn info_from_raw(
    window: RawWindowHandle,
    display: RawDisplayHandle,
    width: u32,
    height: u32,
) -> WindowInfo {
    let (native_kind, window_handle, display_handle) = match (window, display) {
        (RawWindowHandle::Win32(w), _) => (
            SURFACE_WIN32,
            w.hwnd.get() as usize,
            // Конвенция фасада для Win32: display_handle несёт HINSTANCE.
            w.hinstance.map(|h| h.get() as usize).unwrap_or(0),
        ),
        (RawWindowHandle::Xlib(w), RawDisplayHandle::Xlib(d)) => (
            SURFACE_X11,
            w.window as usize,
            d.display.map(|p| p.as_ptr() as usize).unwrap_or(0),
        ),
        (RawWindowHandle::Xcb(w), RawDisplayHandle::Xcb(d)) => (
            SURFACE_XCB,
            w.window.get() as usize,
            d.connection.map(|p| p.as_ptr() as usize).unwrap_or(0),
        ),
        (RawWindowHandle::Wayland(w), RawDisplayHandle::Wayland(d)) => (
            SURFACE_WAYLAND,
            w.surface.as_ptr() as usize,
            d.display.as_ptr() as usize,
        ),
        (RawWindowHandle::AppKit(w), _) => (SURFACE_COCOA, w.ns_view.as_ptr() as usize, 0),
        (RawWindowHandle::UiKit(w), _) => (SURFACE_UIKIT, w.ui_view.as_ptr() as usize, 0),
        (RawWindowHandle::AndroidNdk(w), _) => {
            (SURFACE_ANDROID, w.a_native_window.as_ptr() as usize, 0)
        }
        _ => (0, 0, 0),
    };
    WindowInfo {
        native_kind,
        window_handle,
        display_handle,
        width,
        height,
    }
}

/// Extract [`WindowInfo`] from a live winit window.
pub fn info_for_window(window: &Window) -> WindowInfo {
    let size = window.inner_size();
    let raw_window = window.window_handle().map(|h| h.as_raw());
    let raw_display = window.display_handle().map(|h| h.as_raw());
    match (raw_window, raw_display) {
        (Ok(w), Ok(d)) => info_from_raw(w, d, size.width, size.height),
        _ => WindowInfo {
            native_kind: 0,
            window_handle: 0,
            display_handle: 0,
            width: size.width,
            height: size.height,
        },
    }
}

/// Convert to the facade's [`SurfaceDesc`] (sans GL loader/swap fields,
/// which the caller fills for the OpenGL backend).
impl WindowInfo {
    pub fn to_surface_desc(&self) -> SurfaceDesc {
        SurfaceDesc {
            width: self.width,
            height: self.height,
            native_kind: self.native_kind,
            window_handle: self.window_handle as *mut std::ffi::c_void,
            display_handle: self.display_handle as *mut std::ffi::c_void,
            ..Default::default()
        }
    }
}

pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
}

struct App<F: FnMut(WindowInfo)> {
    config: WindowConfig,
    on_info: F,
    window: Option<Window>,
}

impl<F: FnMut(WindowInfo)> ApplicationHandler for App<F> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = WindowAttributes::default()
            .with_title(self.config.title.clone())
            .with_inner_size(PhysicalSize::new(self.config.width, self.config.height));
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let info = info_for_window(&window);
                self.window = Some(window);
                (self.on_info)(info);
            }
            Err(e) => {
                eprintln!("ferrum-window: failed to create window: {e}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::Resized(size) => {
                if let Some(window) = &self.window {
                    let mut info = info_for_window(window);
                    info.width = size.width;
                    info.height = size.height;
                    (self.on_info)(info);
                }
            }
            WindowEvent::CloseRequested => event_loop.exit(),
            _ => {}
        }
    }
}

/// Run a windowed event loop; `on_info` fires on creation and each resize.
pub fn run_with_window<F>(
    config: WindowConfig,
    on_info: F,
) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnMut(WindowInfo),
{
    let event_loop = EventLoop::new()?;
    let mut app = App {
        config,
        on_info,
        window: None,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::raw_window_handle::{
        AndroidDisplayHandle, AndroidNdkWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
        XcbDisplayHandle, XcbWindowHandle,
    };

    #[test]
    fn maps_wayland_handles() {
        let display = std::ptr::NonNull::new(0x1000usize as *mut std::ffi::c_void).unwrap();
        let surface = std::ptr::NonNull::new(0x2000usize as *mut std::ffi::c_void).unwrap();
        let info = info_from_raw(
            RawWindowHandle::Wayland(WaylandWindowHandle::new(surface)),
            RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display)),
            800,
            600,
        );
        assert_eq!(info.native_kind, SURFACE_WAYLAND);
        assert_eq!(info.window_handle, 0x2000);
        assert_eq!(info.display_handle, 0x1000);
        assert_eq!((info.width, info.height), (800, 600));
    }

    #[test]
    fn maps_xcb_and_android_handles() {
        let conn = std::ptr::NonNull::new(0x3000usize as *mut std::ffi::c_void).unwrap();
        let info = info_from_raw(
            RawWindowHandle::Xcb(XcbWindowHandle::new(
                std::num::NonZeroU32::new(0xABC).unwrap(),
            )),
            RawDisplayHandle::Xcb(XcbDisplayHandle::new(Some(conn), 0)),
            640,
            480,
        );
        assert_eq!(info.native_kind, SURFACE_XCB);
        assert_eq!(info.window_handle, 0xABC);

        let win = std::ptr::NonNull::new(0x4000usize as *mut std::ffi::c_void).unwrap();
        let info = info_from_raw(
            RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(win)),
            RawDisplayHandle::Android(AndroidDisplayHandle::new()),
            1920,
            1080,
        );
        assert_eq!(info.native_kind, SURFACE_ANDROID);
        assert_eq!(info.window_handle, 0x4000);
    }
}
