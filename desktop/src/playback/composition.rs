//! Keep the video flip chain between the GPUI base and its transparent
//! overlay. Moving the toolbar changes neither the visual nor the HWND.
use anyhow::{Result, anyhow};
use gpui_kit::{Bounds, DevicePixels, Window, WindowCompositionSurface, point, size};
use std::{any::Any, cell::Cell, rc::Rc};
use windows::Win32::Graphics::{
    Direct2D::Common::D2D_RECT_F, DirectComposition::IDCompositionVisual,
};
use windows::core::{IUnknown, Interface};

pub(super) struct Layer {
    surface: WindowCompositionSurface,
    bound: bool,
    clip: Rc<Cell<Option<D2D_RECT_F>>>,
}

fn visual(handle: Box<dyn Any>) -> Result<IDCompositionVisual> {
    Ok(handle
        .downcast::<IUnknown>()
        .map_err(|_| anyhow!("expected a DirectComposition visual"))?
        .cast::<IDCompositionVisual>()?)
}

impl Layer {
    pub(super) fn new(window: &Window) -> Result<Self> {
        let composition = window.enable_window_composition()?;
        let surface = composition.create_native_surface()?;
        Ok(Self {
            surface,
            bound: false,
            clip: Default::default(),
        })
    }

    pub(super) fn place(
        &mut self,
        presenter: &super::native::Presenter,
        [x, y, w, h]: [i32; 4],
        clip_top: i32,
    ) -> Result<()> {
        let portal = self.surface.platform_surface()?;
        if !self.bound {
            // The worker publishes the chain before accepting its first
            // frame. The initial set_bounds commits the content change too.
            let chain = presenter
                .composition_chain()
                .ok_or_else(|| anyhow!("missing video flip chain"))?;
            unsafe { visual(portal.platform_handle()?)?.SetContent(&chain)? };
            let clip = self.clip.clone();
            portal.set_compositor_recreated_callback(Rc::new(move |handle| {
                let visual = visual(handle)?;
                unsafe {
                    visual.SetContent(&chain)?;
                    if let Some(rect) = clip.get() {
                        visual.SetClip2(&rect)?;
                    }
                }
                Ok(())
            }))?;
            self.bound = true;
        }
        // The portal normally clips to its own bounds. A panned visual can
        // extend behind the caption. Override that clip in the same commit as
        // the translation, without copying the texture or resizing the chain.
        if clip_top > 0 || self.clip.get().is_some() {
            let clip = D2D_RECT_F {
                left: 0.,
                top: clip_top as f32,
                right: w as f32,
                bottom: h as f32,
            };
            if self.clip.get() != Some(clip) {
                unsafe { visual(portal.platform_handle()?)?.SetClip2(&clip)? };
                self.clip.set(Some(clip));
            }
        }
        portal.set_bounds(Bounds::new(
            point(DevicePixels(x), DevicePixels(y)),
            size(DevicePixels(w), DevicePixels(h)),
        ))?;
        portal.set_visible(true)
    }

    pub(super) fn hide(&self) {
        if let Err(error) = self
            .surface
            .platform_surface()
            .and_then(|p| p.set_visible(false))
        {
            tracing::warn!("hiding video layer: {error:#}");
        }
    }

    pub(super) fn remove(self, window: &Window) {
        if let Err(error) = window
            .enable_window_composition()
            .and_then(|composition| composition.remove_surface(self.surface.id()))
        {
            tracing::warn!("removing video layer: {error:#}");
        }
    }
}
