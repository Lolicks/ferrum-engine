//! CPU-only presentation of a software framebuffer into a Windows
//! window through GDI (`StretchDIBits` over a top-down 32-bit DIB).
//!
//! This deliberately uses no DirectX/Vulkan/OpenGL/wgpu: the software
//! renderer stays usable on a machine with no GPU driver at all.
//! Non-Windows targets compile a no-op so the rest of the crate builds.

/// A reusable DIB-backed presenter for one window.
pub struct GdiPresenter {
    #[cfg(windows)]
    hwnd: isize,
    #[cfg(windows)]
    dc: isize,
    /// Top-down BGRA staging buffer (StretchDIBits wants bottom-up by
    /// default; a negative height flips it to top-down).
    #[cfg(windows)]
    bgra: Vec<u8>,
    size: (u32, u32),
}

impl GdiPresenter {
    /// Bind a presenter to a window handle (`HWND`).
    pub fn new(window_handle: usize) -> Self {
        #[cfg(windows)]
        {
            let hwnd = window_handle as isize;
            // SAFETY: HWND приходит из winit как валидный handle живого окна;
            // GetDC для окна клиентской области не владеет ресурсом окна.
            let dc = unsafe { GetDC(hwnd) };
            // Fast scaling mode for StretchDIBits (render-scale path).
            let _ = unsafe { SetStretchBltMode(dc, 0x0003) }; // COLORONCOLOR
            Self {
                hwnd,
                dc,
                bgra: Vec::new(),
                size: (0, 0),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = window_handle;
            Self { size: (0, 0) }
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Blit the software framebuffer into the window. The staging buffer
    /// and DIB header are reused between calls: no per-frame allocation
    /// after the first frame at a given size.
    pub fn present(
        &mut self,
        software: &ferrum_render::SoftwareRenderer,
        dst_size: (u32, u32),
    ) -> bool {
        #[cfg(windows)]
        {
            let (w, h) = (software.width(), software.height());
            let (dst_w, dst_h) = if dst_size == (0, 0) {
                (w, h)
            } else {
                (dst_size.0.max(1), dst_size.1.max(1))
            };
            if w == 0 || h == 0 || self.dc == 0 {
                return false;
            }
            let needed = w as usize * h as usize * 4;
            if self.bgra.len() != needed {
                self.bgra.resize(needed, 0);
                self.size = (w, h);
            }
            // RGBA (software) -> BGRA (Windows DIB), one linear pass.
            rgba_to_bgra(software.pixels(), &mut self.bgra);
            let info = BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                // Отрицательная высота: DIB top-down, как и framebuffer.
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: needed as u32,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            };
            // SAFETY: dc валиден (GetDC живого окна), буфер bgra длиной
            // width*height*4, заголовок описывает его же размеры.
            let lines = unsafe {
                StretchDIBits(
                    self.dc,
                    0,
                    0,
                    dst_w as i32,
                    dst_h as i32,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    self.bgra.as_ptr(),
                    &info,
                    0,           // DIB_RGB_COLORS
                    0x00CC_0020, // SRCCOPY
                )
            };
            lines != 0
        }
        #[cfg(not(windows))]
        {
            let _ = (software, dst_size);
            false
        }
    }
}

impl Drop for GdiPresenter {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if self.dc != 0 {
                // SAFETY: пара к GetDC выше; окно всё ещё живо, т.к.
                // presenter живёт не дольше окна (App держит оба).
                unsafe { ReleaseDC(self.hwnd, self.dc) };
            }
        }
    }
}

/// Convert an RGBA pixel buffer into BGRA (the channel order of a 32-bit
/// Windows DIB) into `dst` (resized to the same length). Pure and
/// platform-independent so it is testable everywhere.
pub fn rgba_to_bgra(src: &[u8], dst: &mut Vec<u8>) {
    if dst.len() != src.len() {
        dst.resize(src.len(), 0);
    }
    for (out, px) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        out[0] = px[2];
        out[1] = px[1];
        out[2] = px[0];
        out[3] = px[3];
    }
}

#[cfg(windows)]
#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

// Минимальные GDI-биндинги: пользовательский GDI32/User32 уже есть в
// Windows, дополнительных DLL не требуется.
#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, dc: isize) -> i32;
    fn SetStretchBltMode(dc: isize, mode: i32) -> i32;
}

#[cfg(windows)]
#[link(name = "gdi32")]
unsafe extern "system" {
    fn StretchDIBits(
        dc: isize,
        x_dest: i32,
        y_dest: i32,
        dest_width: i32,
        dest_height: i32,
        x_src: i32,
        y_src: i32,
        src_width: i32,
        src_height: i32,
        bits: *const u8,
        info: *const BitmapInfoHeader,
        usage: u32,
        rop: u32,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::rgba_to_bgra;

    #[test]
    fn rgba_is_reordered_to_bgra_and_buffer_reused() {
        let src = [10u8, 20, 30, 255, 1, 2, 3, 128];
        let mut dst = Vec::new();
        rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, [30, 20, 10, 255, 3, 2, 1, 128]);
        let capacity = dst.capacity();
        // Same length again: no reallocation, contents overwritten.
        rgba_to_bgra(&[9, 8, 7, 6, 5, 4, 3, 2], &mut dst);
        assert_eq!(dst, [7, 8, 9, 6, 3, 4, 5, 2]);
        assert_eq!(dst.capacity(), capacity);
    }

    #[test]
    fn trailing_partial_pixel_is_ignored() {
        let mut dst = Vec::new();
        rgba_to_bgra(&[1, 2, 3, 4, 5], &mut dst);
        assert_eq!(dst.len(), 5);
        assert_eq!(&dst[..4], &[3, 2, 1, 4]);
    }
}
