//! Bringing RustCord's window to the front on Wayland.
//!
//! A Wayland window cannot raise itself: winit's `focus_window` does nothing
//! there. The compositor raises it for an activation token, which whoever the
//! person touched hands over (the notification daemon with a click, the
//! launcher with a start). winit 0.30 cannot use a token on a window that
//! exists already, so this does, on winit's own connection.
//!
//! It is done where the token arrives, not in a frame: a minimized window, or
//! one on another workspace, draws none until it is raised.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::sync::Mutex;
use wayland_client::{
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_registry, wl_surface::WlSurface},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

struct Window {
    connection: Connection,
    activation: XdgActivationV1,
    surface: WlSurface,
}

/// The window while it is open. The lock is held while it is raised, so that
/// it is not closed meanwhile.
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

struct Globals;

delegate_noop!(Globals: ignore XdgActivationV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Globals {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

/// As the window opens. Does nothing on X11, where winit raises it.
pub fn window_opened(cc: &eframe::CreationContext<'_>) {
    let (Ok(display), Ok(window)) = (cc.display_handle(), cc.window_handle()) else { return };
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) = (display.as_raw(), window.as_raw()) else { return };
    // SAFETY: winit's connection. It lives as long as the event loop, and
    // `window_closed` lets go of it before that ends.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    // SAFETY: the window's wl_surface, alive until `window_closed`.
    let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()) }
        .ok()
        .and_then(|id| WlSurface::from_id(&connection, id).ok());
    let Some(surface) = surface else { return };
    let activation = registry_queue_init::<Globals>(&connection)
        .ok()
        .and_then(|(globals, queue)| globals.bind(&queue.handle(), 1..=1, ()).ok());
    let Some(activation) = activation else {
        log::info!("window: this compositor has no way to raise a window by a token");
        return;
    };
    if let Ok(mut slot) = WINDOW.lock() {
        *slot = Some(Window { connection, activation, surface });
    }
}

/// Before the window closes.
pub fn window_closed() {
    if let Ok(mut slot) = WINDOW.lock() {
        *slot = None;
    }
}

/// Bring the window to the front with the token of a click.
pub fn raise(token: &str) {
    if token.is_empty() {
        return;
    }
    let Ok(slot) = WINDOW.lock() else { return };
    let Some(window) = slot.as_ref() else { return };
    window.activation.activate(token.to_owned(), &window.surface);
    match window.connection.flush() {
        Ok(()) => log::info!("window: asked the compositor to bring it to the front"),
        Err(e) => log::warn!("window: couldn't ask the compositor to raise it ({e})"),
    }
}
