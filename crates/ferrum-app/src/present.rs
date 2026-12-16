//! Presentation of the software framebuffer: through GDI (CPU only) or
//! through the loaded GPU backend as a full-screen textured quad.
//!
//! Both paths are owned by [`Presenter`], so a game never writes
//! presentation code: it only draws into `Frame::software` and the app
//! decides how the frame reaches the screen.

use ferrum_render::{SoftwareRenderer, Sprite, SpriteBatch, SpriteRenderer};
use ferrum_runtime::LoadedBackend;

use crate::gdi::GdiPresenter;

/// How software frames reach the screen.
pub enum Presenter {
    /// CPU blit into the window (no graphics backend at all).
    Gdi(GdiPresenter),
    /// Upload the frame as a texture and draw it through the backend.
    Gpu(GpuPresenter),
}

impl Presenter {
    /// Present one finished software frame scaled into the window
    /// size `dst_size` (render-scale support; `(0, 0)` = native).
    /// `Err` means the frame could not be shown (the app reports it
    /// instead of dropping it silently).
    pub fn present(
        &mut self,
        software: &SoftwareRenderer,
        dst_size: (u32, u32),
    ) -> Result<(), String> {
        match self {
            Presenter::Gdi(gdi) => {
                if gdi.present(software, dst_size) {
                    Ok(())
                } else {
                    Err("GDI presentation failed".into())
                }
            }
            Presenter::Gpu(gpu) => gpu.present(software, dst_size),
        }
    }
}

/// GPU presentation through the engine's own textured-quad path
/// ([`SpriteRenderer`]). All GPU resources are created once and reused:
/// per frame only the texture is re-uploaded (the ABI has no texture
/// update, and DX12 forbids creating textures inside a frame).
pub struct GpuPresenter {
    backend: LoadedBackend,
    surface: u64,
    sprite_renderer: SpriteRenderer,
    quad: SpriteBatch,
    texture: u64,
    size: (u32, u32),
    /// Reusable RGBA staging buffer for the software pixels.
    staging: Vec<u8>,
}

impl GpuPresenter {
    /// Build the presenter: pipeline, sampler and buffers once, then the
    /// first texture at the current viewport size.
    pub fn new(
        backend: LoadedBackend,
        surface: u64,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let sprite_renderer = SpriteRenderer::new(&backend, 1)
            .map_err(|e| format!("GPU presenter pipeline failed: {e:?}"))?;
        let mut presenter = Self {
            backend,
            surface,
            sprite_renderer,
            quad: SpriteBatch::new(),
            texture: 0,
            size: (0, 0),
            staging: Vec::new(),
        };
        presenter.ensure_texture(width.max(1), height.max(1))?;
        Ok(presenter)
    }

    /// (Re)create the frame texture when the viewport size changed.
    fn ensure_texture(&mut self, width: u32, height: u32) -> Result<(), String> {
        let size = (width.max(1), height.max(1));
        if self.texture != 0 && self.size == size {
            return Ok(());
        }
        if self.texture != 0 {
            let _ = self.backend.destroy_texture(self.texture);
            self.texture = 0;
        }
        self.staging
            .resize(size.0 as usize * size.1 as usize * 4, 0);
        let desc = ferrum_facade::TextureDesc {
            width: size.0,
            height: size.1,
            format: ferrum_facade::TEXFMT_RGBA8_UNORM,
            mip_levels: 1,
        };
        self.texture = self
            .backend
            .create_texture_2d(&desc, &self.staging)
            .map_err(|e| format!("GPU presenter texture failed: {e:?}"))?;
        self.size = size;
        Ok(())
    }

    pub fn present(
        &mut self,
        software: &SoftwareRenderer,
        dst_size: (u32, u32),
    ) -> Result<(), String> {
        let (w, h) = (software.width(), software.height());
        let (dst_w, dst_h) = if dst_size == (0, 0) {
            (w.max(1), h.max(1))
        } else {
            (dst_size.0.max(1), dst_size.1.max(1))
        };
        // A texture cannot be updated in place (ABI 3), so the frame
        // texture is recreated with the new pixels between frames - the
        // pipeline, sampler and buffers stay cached.
        if self.texture != 0 {
            let _ = self.backend.destroy_texture(self.texture);
            self.texture = 0;
        }
        let desc = ferrum_facade::TextureDesc {
            width: w,
            height: h,
            format: ferrum_facade::TEXFMT_RGBA8_UNORM,
            mip_levels: 1,
        };
        self.texture = self
            .backend
            .create_texture_2d(&desc, software.pixels())
            .map_err(|e| format!("GPU presenter texture upload failed: {e:?}"))?;
        self.size = (w, h);

        self.quad.clear();
        self.quad.push(
            self.texture,
            Sprite::new(0.0, 0.0, dst_w as f32, dst_h as f32),
        );
        self.backend
            .begin_frame(self.surface)
            .map_err(|e| format!("begin_frame failed: {e:?}"))?;
        self.backend
            .clear(self.surface, [0.0, 0.0, 0.0, 1.0])
            .map_err(|e| format!("clear failed: {e:?}"))?;
        self.sprite_renderer
            .draw(
                &self.backend,
                self.surface,
                dst_w as f32,
                dst_h as f32,
                &self.quad,
            )
            .map_err(|e| format!("GPU presenter draw failed: {e:?}"))?;
        self.backend
            .end_frame(self.surface)
            .map_err(|e| format!("end_frame failed: {e:?}"))?;
        Ok(())
    }
}

impl Drop for GpuPresenter {
    fn drop(&mut self) {
        if self.texture != 0 {
            let _ = self.backend.destroy_texture(self.texture);
        }
        self.sprite_renderer.destroy(&self.backend);
    }
}
