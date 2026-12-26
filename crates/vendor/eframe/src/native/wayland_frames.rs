//! RustCord: waiting for the display on Wayland without getting stuck.
//!
//! With vsync on, the graphics driver's buffer swap waits until the compositor
//! asks for the next frame. For a window nobody sees (behind another one, on
//! another workspace, with the screen off) it never asks, so the swap doesn't
//! return and the UI thread hangs: the window can't be closed, "Quit" on the
//! tray icon does nothing, no notification comes. So the driver doesn't wait
//! here. This does, at the same place and for the same signal (the surface's
//! frame callback), but it gives up after [`PATIENCE`]. Until the compositor
//! asks again, the UI then runs without drawing, see `run_ui_and_paint`.

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wayland_client::{
    backend::{Backend, ObjectId},
    protocol::{wl_callback, wl_surface::WlSurface},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};

/// A window on screen is asked for its next frame long before this.
const PATIENCE: Duration = Duration::from_millis(250);

/// How often the UI of a window out of sight may run at most. What happens
/// meanwhile (messages, notifications) waits this long.
pub const HIDDEN_INTERVAL: Duration = Duration::from_secs(1);

static HURRY: AtomicBool = AtomicBool::new(false);

/// The next UI run doesn't wait for [`HIDDEN_INTERVAL`]: somebody picked
/// something outside the window (the tray icon, a notification). Ask for a
/// repaint after this.
pub fn hurry() {
    HURRY.store(true, Ordering::Release);
}

pub fn take_hurry() -> bool {
    HURRY.swap(false, Ordering::AcqRel)
}

/// Frame callbacks as they arrive: the number of the last one.
#[derive(Default)]
struct Arrived(u64);

impl Dispatch<wl_callback::WlCallback, u64> for Arrived {
    fn event(arrived: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, number: &u64, _: &Connection, _: &QueueHandle<Self>) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            arrived.0 = arrived.0.max(*number);
        }
    }
}

/// Which frames of a window were presented and which the compositor is done
/// with. Has to go before the window does.
pub struct Frames {
    connection: Connection,
    queue: EventQueue<Arrived>,
    surface: WlSurface,
    arrived: Arrived,
    pending: Pending,
}

#[derive(Default)]
struct Pending {
    presented: u64,
    /// When the last frame was presented, while it is waited for
    since: Option<Instant>,
    /// A frame was left out.
    owed: bool,
}

impl Pending {
    fn present(&mut self, now: Instant) -> u64 {
        self.presented += 1;
        self.since = Some(now);
        self.owed = false;
        self.presented
    }

    fn arrived(&mut self, number: u64) {
        if number >= self.presented {
            self.since = None;
        }
    }

    /// How much longer to wait; `None` if there is nothing to wait for
    fn left(&self, now: Instant) -> Option<Duration> {
        self.since.map(|since| PATIENCE.saturating_sub(now.saturating_duration_since(since)))
    }

    fn out_of_sight(&self, now: Instant) -> bool {
        self.left(now).is_some_and(|left| left.is_zero())
    }
}

impl Frames {
    /// `None` on X11.
    #[allow(unsafe_code)]
    pub fn new(window: &winit::window::Window) -> Option<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (window.display_handle().ok()?.as_raw(), window.window_handle().ok()?.as_raw())
        else {
            return None;
        };
        // SAFETY: winit's connection, which outlives its windows.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        // SAFETY: the window's wl_surface; this is dropped before the window.
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()) }.ok()?;
        let surface = WlSurface::from_id(&connection, id).ok()?;
        let queue = connection.new_event_queue();
        Some(Self { connection, queue, surface, arrived: Arrived::default(), pending: Pending::default() })
    }

    fn look(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.arrived);
        self.pending.arrived(self.arrived.0);
    }

    /// Whether the compositor has not asked for a frame for so long that
    /// nobody sees the window.
    pub fn out_of_sight(&mut self) -> bool {
        self.look();
        self.pending.out_of_sight(Instant::now())
    }

    /// Whether the last frame was left out
    pub fn was_out_of_sight(&self) -> bool {
        self.pending.owed
    }

    /// A frame is not drawn because the window is out of sight.
    pub fn leave_out(&mut self) {
        self.pending.owed = true;
    }

    /// Whether a frame was left out that can be drawn now. Said once.
    pub fn wants_frame(&mut self) -> bool {
        if !self.pending.owed {
            return false;
        }
        self.look();
        self.pending.owed = self.pending.since.is_some();
        !self.pending.owed
    }

    /// Wait until the compositor is done with the last frame, as the driver
    /// would. False if it does not ask for the next one in time.
    #[allow(unsafe_code)]
    pub fn wait(&mut self) -> bool {
        loop {
            self.look();
            let Some(left) = self.pending.left(Instant::now()) else { return true };
            if left.is_zero() {
                return false;
            }
            let _ = self.connection.flush();
            // (`None`: events of ours came in meanwhile.)
            let Some(guard) = self.connection.prepare_read() else { continue };
            let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) };
            if ready > 0 {
                // What it reads for winit stays in winit's queue.
                if guard.read().is_err() {
                    return true; // The connection is gone. The swap will tell.
                }
            } else if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return true;
            }
        }
    }

    /// Call this right before the buffer swap, which commits the request.
    pub fn presenting(&mut self) {
        let number = self.pending.present(Instant::now());
        self.surface.frame(&self.queue.handle(), number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_out_of_sight_when_nobody_asks_for_its_next_frame() {
        let mut pending = Pending::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // Nothing presented yet
        assert_eq!(pending.left(at(0)), None);
        assert!(!pending.out_of_sight(at(9000)));
        let first = pending.present(at(0));
        assert!(!pending.out_of_sight(at(200)));
        assert!(pending.out_of_sight(at(250)));
        assert!(pending.out_of_sight(at(60_000)));
        pending.arrived(first);
        assert!(!pending.out_of_sight(at(60_001)));
        // An older one that comes late says nothing about the last one.
        let second = pending.present(at(60_001));
        pending.arrived(first);
        assert!(pending.out_of_sight(at(61_000)));
        pending.arrived(second);
        assert_eq!(pending.left(at(61_000)), None);
    }

    #[test]
    fn a_frame_that_was_left_out_is_owed_until_the_next_one() {
        let mut pending = Pending::default();
        pending.present(Instant::now());
        pending.owed = true;
        pending.arrived(1);
        assert!(pending.owed);
        pending.present(Instant::now());
        assert!(!pending.owed);
    }
}
