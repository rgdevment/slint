// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use i_slint_core::api::{PhysicalSize as PhysicalWindowSize, Window};
use i_slint_core::graphics::RequestedGraphicsAPI;
use i_slint_core::partial_renderer::DirtyRegion;
use i_slint_core::renderer::DrawOutcome;

use std::cell::RefCell;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;

use crate::SkiaSharedContext;

pub trait RenderBuffer {
    fn with_buffer(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        render_callback: &mut dyn FnMut(
            NonZeroU32,
            NonZeroU32,
            skia_safe::ColorType,
            u8,
            &mut [u8],
        ) -> Result<
            Option<DirtyRegion>,
            i_slint_core::platform::PlatformError,
        >,
    ) -> Result<(), i_slint_core::platform::PlatformError>;

    /// Returns how the pixels passed to the callback of [`Self::with_buffer`] store alpha.
    fn alpha_type(&self) -> skia_safe::AlphaType {
        skia_safe::AlphaType::Opaque
    }

    /// Asks the buffer to keep the alpha channel when presenting, if `transparent` is true,
    /// so that the window shows what's behind it.
    fn set_transparent(
        &self,
        _transparent: bool,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        Ok(())
    }
}

/// Returns the alpha mode to present a window with, from those the surface supports.
#[cfg(feature = "softbuffer")]
fn softbuffer_alpha_mode<D, W>(
    surface: &softbuffer::Surface<D, W>,
    transparent: bool,
) -> softbuffer::AlphaMode
where
    D: raw_window_handle::HasDisplayHandle,
    W: raw_window_handle::HasWindowHandle,
{
    use softbuffer::AlphaMode;
    let candidates: &[AlphaMode] = if transparent {
        &[AlphaMode::Postmultiplied, AlphaMode::Ignored]
    } else {
        &[AlphaMode::Ignored]
    };
    candidates
        .iter()
        .copied()
        .find(|mode| surface.supports_alpha_mode(*mode))
        .unwrap_or(AlphaMode::Opaque)
}

#[cfg(feature = "softbuffer")]
struct SoftbufferRenderBuffer {
    _context: softbuffer::Context<Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>>,
    surface: RefCell<
        softbuffer::Surface<
            Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
            Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        >,
    >,
    alpha_mode: std::cell::Cell<softbuffer::AlphaMode>,
    opaque_alpha_mode: softbuffer::AlphaMode,
    transparent_alpha_mode: softbuffer::AlphaMode,
    /// Set when the alpha mode changed, as the buffer then holds pixels in the old one.
    needs_full_repaint: std::cell::Cell<bool>,
}

#[cfg(feature = "softbuffer")]
impl RenderBuffer for SoftbufferRenderBuffer {
    fn with_buffer(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        render_callback: &mut dyn FnMut(
            NonZeroU32,
            NonZeroU32,
            skia_safe::ColorType,
            u8,
            &mut [u8],
        ) -> Result<
            Option<DirtyRegion>,
            i_slint_core::platform::PlatformError,
        >,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        let Some((width, height)) = size.width.try_into().ok().zip(size.height.try_into().ok())
        else {
            // Nothing to render
            return Ok(());
        };

        let color_type = match softbuffer::PixelFormat::default() {
            softbuffer::PixelFormat::Bgra8 => skia_safe::ColorType::BGRA8888,
            softbuffer::PixelFormat::Rgba8 => skia_safe::ColorType::RGBA8888,
            format => return Err(format!("Unsupported softbuffer pixel format {format:?}").into()),
        };

        let mut surface = self.surface.borrow_mut();

        surface
            .configure(width, height, self.alpha_mode.get())
            .map_err(|e| format!("Error configuring softbuffer surface: {e}"))?;

        let mut target_buffer = surface
            .next_buffer()
            .map_err(|e| format!("Error retrieving softbuffer rendering buffer: {e}"))?;

        let age = if self.needs_full_repaint.take() { 0 } else { target_buffer.age() };
        let dirty_region =
            render_callback(width, height, color_type, age, target_buffer.data_u8())?;

        if let Some(dirty_region) = dirty_region {
            let scale_factor = i_slint_core::lengths::ScaleFactor::new(window.scale_factor());

            let damage_rects = dirty_region
                .iter()
                .map(|logical| {
                    let physical_rect = (logical.to_rect() * scale_factor).round_out();
                    softbuffer::Rect {
                        x: physical_rect.min_x().ceil() as _,
                        y: physical_rect.min_y().ceil() as _,
                        width: ((physical_rect.width() as i32).max(1) as u32).try_into().unwrap(),
                        height: ((physical_rect.height() as i32).max(1) as u32).try_into().unwrap(),
                    }
                })
                .collect::<Vec<_>>();
            target_buffer.present_with_damage(&damage_rects)
        } else {
            target_buffer.present()
        }
        .map_err(|e| format!("Error presenting softbuffer buffer after skia rendering: {e}"))?;

        Ok(())
    }

    fn alpha_type(&self) -> skia_safe::AlphaType {
        match self.alpha_mode.get() {
            softbuffer::AlphaMode::Postmultiplied => skia_safe::AlphaType::Unpremul,
            _ => skia_safe::AlphaType::Opaque,
        }
    }

    fn set_transparent(
        &self,
        transparent: bool,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        let alpha_mode =
            if transparent { self.transparent_alpha_mode } else { self.opaque_alpha_mode };
        if self.alpha_mode.replace(alpha_mode) != alpha_mode {
            self.needs_full_repaint.set(true);
        }
        Ok(())
    }
}

/// This surface renders into the given window using Skia's software rasterize.
pub struct SoftwareSurface {
    render_buffer: Box<dyn RenderBuffer>,
}

impl super::Surface for SoftwareSurface {
    #[cfg(feature = "softbuffer")]
    fn new(
        _shared_context: &SkiaSharedContext,
        window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        _size: PhysicalWindowSize,
        _requested_graphics_api: Option<RequestedGraphicsAPI>,
        transparent: bool,
    ) -> Result<Self, i_slint_core::platform::PlatformError> {
        let _context = softbuffer::Context::new(display_handle)
            .map_err(|e| format!("Error creating softbuffer context: {e}"))?;

        let surface =
            softbuffer::Surface::new(&_context, window_handle).map_err(|softbuffer_error| {
                format!("Error creating softbuffer surface: {softbuffer_error}")
            })?;

        let opaque_alpha_mode = softbuffer_alpha_mode(&surface, false);
        let transparent_alpha_mode = softbuffer_alpha_mode(&surface, true);
        let alpha_mode = std::cell::Cell::new(if transparent {
            transparent_alpha_mode
        } else {
            opaque_alpha_mode
        });
        let surface_access = Box::new(SoftbufferRenderBuffer {
            _context,
            surface: RefCell::new(surface),
            alpha_mode,
            opaque_alpha_mode,
            transparent_alpha_mode,
            needs_full_repaint: Default::default(),
        });

        Ok(Self { render_buffer: surface_access })
    }

    #[cfg(not(feature = "softbuffer"))]
    fn new(
        _shared_context: &SkiaSharedContext,
        _window_handle: Arc<dyn raw_window_handle::HasWindowHandle + Send + Sync>,
        _display_handle: Arc<dyn raw_window_handle::HasDisplayHandle + Send + Sync>,
        _size: PhysicalWindowSize,
        _requested_graphics_api: Option<RequestedGraphicsAPI>,
        _transparent: bool,
    ) -> Result<Self, i_slint_core::platform::PlatformError> {
        struct DummyBuffer;
        impl RenderBuffer for DummyBuffer {
            fn with_buffer(
                &self,
                _window: &Window,
                _size: PhysicalWindowSize,
                _render_callback: &mut dyn FnMut(
                    std::num::NonZeroU32,
                    std::num::NonZeroU32,
                    skia_safe::ColorType,
                    u8,
                    &mut [u8],
                ) -> Result<
                    Option<DirtyRegion>,
                    i_slint_core::platform::PlatformError,
                >,
            ) -> Result<(), i_slint_core::platform::PlatformError> {
                Err("Slint's Skia renderer compiled without the 'softbuffer' feature cannot render into a window".into())
            }
        }
        Ok(DummyBuffer.into())
    }

    fn name(&self) -> &'static str {
        "software"
    }

    fn resize_event(
        &self,
        _size: PhysicalWindowSize,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        Ok(())
    }

    fn render(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        callback: &dyn Fn(
            &skia_safe::Canvas,
            Option<&mut skia_safe::gpu::DirectContext>,
            u8,
        )
            -> Result<Option<DirtyRegion>, i_slint_core::platform::PlatformError>,
        pre_present_callback: &RefCell<Option<Box<dyn FnMut()>>>,
    ) -> Result<DrawOutcome, i_slint_core::platform::PlatformError> {
        let alpha_type = self.render_buffer.alpha_type();
        self.render_buffer.with_buffer(
            window,
            size,
            &mut |width, height, pixel_format, age, pixels| {
                let image_info = crate::image_info(
                    (width.get() as i32, height.get() as i32),
                    pixel_format,
                    alpha_type,
                );
                // A scanout buffer may carry padding at the end of each row:
                // DRM dumb buffers have their pitch aligned by the driver, so a
                // 1366 px wide XRGB8888 row occupies 5504 bytes, not 5464.
                // Take the row length from the buffer, as the display does.
                let row_bytes = pixels.len() / height.get() as usize;
                let row_bytes = (row_bytes >= image_info.min_row_bytes()).then_some(row_bytes);
                let mut surface_borrow =
                    skia_safe::surfaces::wrap_pixels(&image_info, pixels, row_bytes, None)
                        .ok_or_else(|| {
                            "Error wrapping target buffer for rendering into with Skia".to_string()
                        })?;

                let dirty_region = callback(surface_borrow.canvas(), None, age)?;

                if let Some(pre_present_callback) = pre_present_callback.borrow_mut().as_mut() {
                    pre_present_callback();
                }

                Ok(dirty_region)
            },
        )?;
        Ok(DrawOutcome::Success)
    }

    fn bits_per_pixel(&self) -> Result<u8, i_slint_core::platform::PlatformError> {
        Ok(24)
    }

    fn use_partial_rendering(&self) -> bool {
        true
    }

    fn presentation_may_use_transparency(&self) -> bool {
        self.render_buffer.alpha_type() != skia_safe::AlphaType::Opaque
    }

    fn set_transparent(
        &self,
        transparent: bool,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        self.render_buffer.set_transparent(transparent)
    }
}

impl<T: RenderBuffer + 'static> From<T> for SoftwareSurface {
    fn from(render_buffer: T) -> Self {
        Self { render_buffer: Box::new(render_buffer) }
    }
}

impl<T: RenderBuffer + 'static> RenderBuffer for Rc<T> {
    fn with_buffer(
        &self,
        window: &Window,
        size: PhysicalWindowSize,
        render_callback: &mut dyn FnMut(
            NonZeroU32,
            NonZeroU32,
            skia_safe::ColorType,
            u8,
            &mut [u8],
        ) -> Result<
            Option<DirtyRegion>,
            i_slint_core::platform::PlatformError,
        >,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        self.as_ref().with_buffer(window, size, render_callback)
    }

    fn alpha_type(&self) -> skia_safe::AlphaType {
        self.as_ref().alpha_type()
    }

    fn set_transparent(
        &self,
        transparent: bool,
    ) -> Result<(), i_slint_core::platform::PlatformError> {
        self.as_ref().set_transparent(transparent)
    }
}
