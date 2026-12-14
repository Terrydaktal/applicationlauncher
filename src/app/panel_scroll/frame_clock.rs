//! Pace wheel animation without blocking the GUI on Vulkan FIFO presentation.
//! eframe provides a borrowed native surface, not winit's pre_present_notify.

use eframe::egui;
use std::{cell::Cell, ffi::c_void, ptr::NonNull, rc::Rc, time::Duration};
use wayland_client::{
    Proxy,
    protocol::{wl_callback::WlCallback, wl_surface},
};
use wayland_sys::{
    client::{wayland_client_handle, wl_proxy},
    common::{wl_argument, wl_message},
};
use wgpu::rwh::{HasWindowHandle, RawWindowHandle};

#[derive(Default)]
pub(super) struct FrameClock {
    pending: Option<Rc<Pending>>,
}

struct Pending {
    callback: NonNull<wl_proxy>,
    ctx: egui::Context,
    done: Cell<bool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        // Only our one-shot callback is owned here, never the surface or its queue.
        unsafe { (wayland_client_handle().wl_proxy_destroy)(self.callback.as_ptr()) };
    }
}

impl FrameClock {
    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn request(&mut self, ctx: &egui::Context, window: &impl HasWindowHandle) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.done.get())
        {
            return true;
        }
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Wayland(surface) = handle.as_raw() else {
            return false;
        };
        let Some(interface) = WlCallback::interface().c_ptr else {
            return false;
        };
        let client = wayland_client_handle();
        // SAFETY: borrow the wl_surface only for this wl_surface.frame(new_id)
        // request. The callback inherits winit's queue, dispatched on this same
        // thread. We must not create a second reader of winit's display socket.
        let proxy = unsafe {
            (client.wl_proxy_marshal_array_constructor)(
                surface.surface.as_ptr().cast(),
                wl_surface::REQ_FRAME_OPCODE.into(),
                &mut wl_argument {
                    o: std::ptr::null(),
                },
                interface,
            )
        };
        let Some(callback) = NonNull::new(proxy) else {
            return false;
        };
        let pending = Rc::new(Pending {
            callback,
            ctx: ctx.clone(),
            done: Cell::new(false),
        });
        // SAFETY: the Rc allocation stays put until Drop destroys the proxy,
        // cancelling any queued event before the dispatcher data can be freed.
        let status = unsafe {
            (client.wl_proxy_add_dispatcher)(
                proxy,
                frame_done,
                Rc::as_ptr(&pending).cast(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return false;
        }
        self.pending = Some(pending);
        true
    }
}

unsafe extern "C" fn frame_done(
    data: *const c_void,
    _: *mut c_void,
    _: u32,
    _: *const wl_message,
    _: *const wl_argument,
) -> i32 {
    // SAFETY: registered only for wl_callback.done with the live Rc above.
    let pending = unsafe { &*data.cast::<Pending>() };
    pending.done.set(true);
    wake_once(&pending.ctx);
    0
}

fn wake_once(ctx: &egui::Context) {
    // egui subtracts predicted frame time, so this fires immediately but, unlike
    // request_repaint(), doesn't force a second pass ahead of the next callback.
    ctx.request_repaint_after_for(Duration::from_nanos(1), egui::ViewportId::ROOT);
}

#[test]
fn one_callback_requests_one_root_repaint() {
    let ctx = egui::Context::default();
    for _ in 0..3 {
        let _ = ctx.run(Default::default(), |_| {});
    }
    assert!(!ctx.has_requested_repaint());
    wake_once(&ctx);
    assert!(ctx.has_requested_repaint());
    let output = ctx.run(Default::default(), |_| {});
    assert_ne!(
        output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
        Duration::ZERO
    );
}
