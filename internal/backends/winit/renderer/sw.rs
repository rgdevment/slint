// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Delegate the rendering to the [`i_slint_renderer_software::SoftwareRenderer`]

use core::num::NonZeroU32;
use i_slint_core::graphics::Rgb8Pixel;
use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;
pub use i_slint_renderer_software::SoftwareRenderer;
use i_slint_renderer_software::{PremultipliedRgbaColor, RepaintBufferType, TargetPixel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use winit::event_loop::ActiveEventLoop;

use super::WinitCompatibleRenderer;

pub struct WinitSoftwareRenderer {
    renderer: SoftwareRenderer,
    _context: RefCell<Option<softbuffer::Context<Arc<winit::window::Window>>>>,
    surface: RefCell<
        Option<softbuffer::Surface<Arc<winit::window::Window>, Arc<winit::window::Window>>>,
    >,
}

#[repr(transparent)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct SoftBufferPixel(pub u32);

impl From<SoftBufferPixel> for PremultipliedRgbaColor {
    #[inline]
    fn from(pixel: SoftBufferPixel) -> Self {
        let v = pixel.0;
        PremultipliedRgbaColor {
            red: (v >> 16) as u8,
            green: (v >> 8) as u8,
            blue: v as u8,
            alpha: (v >> 24) as u8,
        }
    }
}

impl From<PremultipliedRgbaColor> for SoftBufferPixel {
    #[inline]
    fn from(pixel: PremultipliedRgbaColor) -> Self {
        Self(
            (pixel.alpha as u32) << 24
                | ((pixel.red as u32) << 16)
                | ((pixel.green as u32) << 8)
                | (pixel.blue as u32),
        )
    }
}

impl TargetPixel for SoftBufferPixel {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut x = PremultipliedRgbaColor::from(*self);
        x.blend(color);
        *self = x.into();
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0xff000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    fn background() -> Self {
        Self(0)
    }
}

impl WinitSoftwareRenderer {
    pub fn new_suspended(
        shared_backend_data: &Rc<crate::SharedBackendData>,
    ) -> Result<Box<dyn WinitCompatibleRenderer>, PlatformError> {
        if shared_backend_data.requested_graphics_api.is_some() {
            return Err("The software renderer doesn't support a graphics API selection".into());
        }
        Ok(Box::new(Self {
            renderer: SoftwareRenderer::new(),
            _context: RefCell::new(None),
            surface: RefCell::new(None),
        }))
    }
}

impl WinitSoftwareRenderer {
    fn render_into<T: TargetPixel>(
        &self,
        buffer: &mut [T],
        stride: usize,
        width: NonZeroU32,
        line_by_line: bool,
    ) -> i_slint_renderer_software::PhysicalRegion {
        if !line_by_line {
            return self.renderer.render(buffer, stride);
        }
        // SLINT_LINE_BY_LINE is set and this is a debug mode where we also render in a Rgb565Pixel
        struct FrameBuffer<'a, T> {
            buffer: &'a mut [T],
            stride: usize,
            line: Vec<i_slint_renderer_software::Rgb565Pixel>,
        }
        impl<T: TargetPixel> i_slint_renderer_software::LineBufferProvider for FrameBuffer<'_, T> {
            type TargetPixel = i_slint_renderer_software::Rgb565Pixel;
            fn process_line(
                &mut self,
                line: usize,
                range: core::ops::Range<usize>,
                render_fn: impl FnOnce(&mut [Self::TargetPixel]),
            ) {
                let line_begin = line * self.stride;
                let sub = &mut self.line[..range.len()];
                render_fn(sub);
                for (dst, src) in self.buffer[line_begin..][range].iter_mut().zip(sub) {
                    let p = Rgb8Pixel::from(*src);
                    *dst = T::from_rgb(p.r, p.g, p.b);
                }
            }
        }
        self.renderer.render_by_line(FrameBuffer {
            buffer,
            stride,
            line: vec![Default::default(); width.get() as usize],
        })
    }
}

impl super::WinitCompatibleRenderer for WinitSoftwareRenderer {
    fn render(&self, window: &i_slint_core::api::Window) -> Result<DrawOutcome, PlatformError> {
        let size = window.size();

        let Some((width, height)) = size.width.try_into().ok().zip(size.height.try_into().ok())
        else {
            // Nothing to render
            return Ok(DrawOutcome::Success);
        };

        let mut borrowed_surface = self.surface.borrow_mut();
        let Some(surface) = borrowed_surface.as_mut() else {
            // Nothing to render
            return Ok(DrawOutcome::Success);
        };

        let winit_window = surface.window().clone();

        let alpha_mode = if surface.supports_alpha_mode(softbuffer::AlphaMode::Ignored) {
            softbuffer::AlphaMode::Ignored
        } else {
            softbuffer::AlphaMode::Opaque
        };
        surface
            .configure(width, height, alpha_mode)
            .map_err(|e| format!("Error configuring softbuffer surface: {e}"))?;

        let mut target_buffer = surface
            .next_buffer()
            .map_err(|e| format!("Error retrieving softbuffer rendering buffer: {e}"))?;

        let age = target_buffer.age();
        self.renderer.set_repaint_buffer_type(match age {
            1 => RepaintBufferType::ReusedBuffer,
            2 => RepaintBufferType::SwappedBuffers,
            _ => RepaintBufferType::NewBuffer,
        });

        let stride = target_buffer.byte_stride().get() as usize / 4;
        let bytes = target_buffer.data_u8();
        let line_by_line = std::env::var_os("SLINT_LINE_BY_LINE").is_some();
        let region = match softbuffer::PixelFormat::default() {
            softbuffer::PixelFormat::Bgra8 => self.render_into::<SoftBufferPixel>(
                bytemuck::cast_slice_mut(bytes),
                stride,
                width,
                line_by_line,
            ),
            softbuffer::PixelFormat::Rgba8 => self.render_into::<PremultipliedRgbaColor>(
                bytemuck::cast_slice_mut(bytes),
                stride,
                width,
                line_by_line,
            ),
            format => return Err(format!("Unsupported softbuffer pixel format {format:?}").into()),
        };

        // Softbuffer requires every pixel to be opaque in this mode.
        if alpha_mode == softbuffer::AlphaMode::Opaque {
            for (pos, size) in region.iter() {
                for y in pos.y as usize..(pos.y as usize + size.height as usize) {
                    let row =
                        &mut bytes[(y * stride + pos.x as usize) * 4..][..size.width as usize * 4];
                    row.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 0xff);
                }
            }
        }

        let damage = region
            .iter()
            .filter_map(|(pos, size)| {
                Some(softbuffer::Rect {
                    x: pos.x as u32,
                    y: pos.y as u32,
                    width: NonZeroU32::new(size.width)?,
                    height: NonZeroU32::new(size.height)?,
                })
            })
            .collect::<Vec<_>>();
        if !damage.is_empty() {
            winit_window.pre_present_notify();
            target_buffer
                .present_with_damage(&damage)
                .map_err(|e| format!("Error presenting softbuffer buffer: {e}"))?;
        }
        Ok(DrawOutcome::Success)
    }

    fn as_core_renderer(&self) -> &dyn i_slint_core::renderer::Renderer {
        &self.renderer
    }

    fn occluded(&self, _: bool) {
        // On X11 and Windows, the buffer is completely cleared when the window is hidden
        // and the buffer age doesn't respect that, so clean the partial rendering cache
        self.renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
    }

    fn resume(
        &self,
        active_event_loop: &ActiveEventLoop,
        window_attributes: winit::window::WindowAttributes,
        _window_adapter_weak: std::rc::Weak<crate::winitwindowadapter::WinitWindowAdapter>,
    ) -> Result<Arc<winit::window::Window>, PlatformError> {
        let winit_window =
            active_event_loop.create_window(window_attributes).map_err(|winit_os_error| {
                PlatformError::from(format!(
                    "Error creating native window for software rendering: {winit_os_error}"
                ))
            })?;
        let winit_window = Arc::new(winit_window);

        let context = softbuffer::Context::new(winit_window.clone())
            .map_err(|e| format!("Error creating softbuffer context: {e}"))?;

        let surface = softbuffer::Surface::new(&context, winit_window.clone()).map_err(
            |softbuffer_error| format!("Error creating softbuffer surface: {softbuffer_error}"),
        )?;

        *self._context.borrow_mut() = Some(context);
        *self.surface.borrow_mut() = Some(surface);

        Ok(winit_window)
    }

    fn suspend(&self) -> Result<(), PlatformError> {
        drop(self.surface.borrow_mut().take());
        drop(self._context.borrow_mut().take());
        Ok(())
    }
}
