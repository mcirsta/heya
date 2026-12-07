//! Raises Heya's window on Wayland with the token a tray click provides. winit
//! accepts one only for a new window, and Slint passes it none.
// SAFETY: the display and surface pointers come from a live winit window on
// the UI thread. Neither outlives the call, and winit keeps owning both.
#![allow(unsafe_code)]
use slint::winit_031::winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

struct Registry;

impl Dispatch<WlRegistry, GlobalListContents> for Registry {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Registry: XdgActivationV1);

/// Returns whether the compositor was asked; false on X11.
pub fn activate(window: &dyn Window, token: String) -> bool {
    request(window, token).is_some()
}

fn request(window: &dyn Window, token: String) -> Option<()> {
    let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
        return None;
    };
    let RawWindowHandle::Wayland(surface) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    let (globals, queue) = registry_queue_init::<Registry>(&connection).ok()?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    let surface =
        unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()) };
    let surface = WlSurface::from_id(&connection, surface.ok()?).ok()?;
    activation.activate(token, &surface);
    activation.destroy();
    connection.flush().ok()
}
