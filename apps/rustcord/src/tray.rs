//! The notification-area (tray) icon, like Discord's: click it to bring
//! RustCord up; right-click for its menu (dark, laid out like Discord's: the
//! name, Open RustCord, the call's Mute / Deafen / voice settings while in
//! one, Check For Updates..., then RustCord's own About, Reset RustCord and
//! Restart, and Quit RustCord). On Windows the icon also shows how you are,
//! as Discord's does. Also: closing the window to it on Windows, and
//! Windows 11's rounded corners for the frameless window.
//!
//! The icon lives on its own thread with a hidden window for its messages
//! (plain Win32: Shell_NotifyIcon, TrackPopupMenu); picks reach the app over a
//! channel and wake it. On Linux it is a StatusNotifierItem on the session bus
//! (`ksni`), which is what KDE, XFCE and Cinnamon panels show.

use discord::model::Id;
#[cfg(not(any(windows, target_os = "linux")))]
use std::sync::mpsc::Receiver;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    About,
    /// "Check For Updates...": Settings → About, checking right away.
    CheckForUpdates,
    /// The call's items (Windows and Linux, while in a call).
    #[cfg(any(windows, target_os = "linux"))]
    ToggleMute,
    #[cfg(any(windows, target_os = "linux"))]
    ToggleDeafen,
    #[cfg(any(windows, target_os = "linux"))]
    VoiceSettings,
    /// Confirmed: log out, clear RustCord's settings and cache, restart.
    #[cfg_attr(not(windows), allow(dead_code))]
    Reset,
    Restart,
    Quit,
    /// A RustCord notification was clicked: where it goes (None: nowhere,
    /// just the window).
    #[cfg_attr(not(windows), allow(dead_code))]
    Notification(Option<NotificationTarget>),
    /// Linux: the desktop started showing status notifier items again.
    #[cfg(target_os = "linux")]
    TrayUp,
    /// Linux: the desktop stopped showing them (a panel restart, or GNOME
    /// without the AppIndicator extension). The window must not stay hidden.
    #[cfg(target_os = "linux")]
    TrayDown,
}

/// Where clicking a notification goes: the message's channel (a DM, a
/// thread) and its server, for the account that was running when it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationTarget {
    pub account: Option<Id>,
    pub guild: Option<Id>,
    pub channel: Id,
}

impl NotificationTarget {
    /// What a click opens while `account` runs: the server and channel, or
    /// nothing when the notification was another account's or the channel
    /// is gone (`has_channel` says whether the running account has it).
    pub fn open_in(self, account: Option<Id>, has_channel: impl Fn(Id) -> bool) -> Option<(Option<Id>, Id)> {
        (self.account == account && has_channel(self.channel)).then_some((self.guild, self.channel))
    }
}

/// A notification to show: its title and text, the picture for it (the
/// sender's avatar, at an address RustCord loads pictures from; RustCord's
/// logo without one) and where clicking it goes.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Notification {
    pub title: String,
    pub text: String,
    pub avatar: Option<String>,
    pub target: Option<NotificationTarget>,
}

#[cfg(windows)]
pub use win::{ask_other_to_show, ask_others_to_quit, clear_notifications, cloak, flash_taskbar, from_tray, has_taskbar_button, is_foreground, notify, others_running, remove, round_corners, set_badge, set_quitting, set_tray_state, taskbar_restarted, set_window_icons, start, start_minimized, system_animations, system_high_contrast, system_light_theme, take_keyboard_focus, to_tray};
#[cfg(target_os = "linux")]
pub use linux::{clear_notifications, clicked_elsewhere, notify, notify_later, remove, set_notify_runtime, set_tray_state, start, take_notification_clicks};
#[cfg(target_os = "linux")]
mod appearance;
#[cfg(target_os = "linux")]
pub use appearance::{watch_appearance, system_animations, system_high_contrast, system_light_theme};


#[cfg(not(any(windows, target_os = "linux")))]
pub fn start(_: eframe::egui::Context) -> Option<Receiver<TrayAction>> {
    None
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn remove() {}
#[cfg(not(windows))]
pub fn round_corners(_: isize) {}
#[cfg(not(windows))]
pub fn to_tray(_: isize) {}
#[cfg(not(windows))]
pub fn from_tray(_: isize) {}
#[cfg(not(windows))]
pub fn cloak(_: isize, _: bool) {}
#[cfg(not(windows))]
pub fn start_minimized(_: isize, _: bool, _: bool) {}
#[cfg(not(windows))]
pub fn is_foreground(_: isize) -> Option<bool> {
    None
}
#[cfg(not(windows))]
pub fn take_keyboard_focus(_: isize) {}
#[cfg(not(windows))]
pub fn set_quitting() {}
#[cfg(not(windows))]
pub fn set_window_icons(_: isize) {}
/// A desktop notification, silent: RustCord plays its own sound. Windows has
/// one from the tray icon, Linux on the session bus; elsewhere the Dock badge
/// is all there is.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn notify(_: Notification) {}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn clear_notifications() {}

/// Clicks on notifications waiting to be opened (Linux has them; elsewhere a
/// click reaches the app through the tray icon).
#[cfg(not(target_os = "linux"))]
pub fn take_notification_clicks() -> Vec<TrayAction> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn flash_taskbar(_: isize) {}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn set_tray_state(_: TrayState) {}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_badge(_: isize, _: Badge) {}
/// (Elsewhere the badge has nothing to lose it.)
#[cfg(not(windows))]
pub fn has_taskbar_button(_: isize) -> bool {
    true
}
#[cfg(not(windows))]
pub fn taskbar_restarted() -> bool {
    false
}

/// macOS: the badge on RustCord's Dock icon, as Discord's app shows it: the
/// mention count, or a dot for unread messages.
#[cfg(target_os = "macos")]
pub fn set_badge(_: isize, badge: Badge) {
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSString;
    // The Dock is reached from the main thread, which the UI runs on.
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    let label = match badge {
        Badge::None => None,
        Badge::Dot => Some(NSString::from_str("•")),
        Badge::Count(n) => Some(NSString::from_str(&n.to_string())),
    };
    NSApplication::sharedApplication(mtm).dockTile().setBadgeLabel(label.as_deref());
}

/// macOS: an Edit menu (Undo, Redo, Cut, Copy, Paste, Select All) in the
/// menu bar. Web views (the login page, captchas) only get Cmd+C / Cmd+V
/// through one (#21). RustCord's own text fields read those keys
/// themselves: the items are off while nothing in the window answers them,
/// so the keys reach the window as before.
#[cfg(target_os = "macos")]
pub fn add_edit_menu() {
    use objc2::{sel, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    // winit's menu bar (the app menu) is there once the app has launched.
    let Some(bar) = NSApplication::sharedApplication(mtm).mainMenu() else { return };
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    let items = [
        Some(("Undo", sel!(undo:), "z")),
        // An upper-case key means Shift too.
        Some(("Redo", sel!(redo:), "Z")),
        None,
        Some(("Cut", sel!(cut:), "x")),
        Some(("Copy", sel!(copy:), "c")),
        Some(("Paste", sel!(paste:), "v")),
        Some(("Select All", sel!(selectAll:), "a")),
    ];
    for item in items {
        let item = match item {
            // SAFETY: standard responder actions, sent to whatever is focused.
            Some((title, action, key)) => unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), Some(action), &NSString::from_str(key))
            },
            None => NSMenuItem::separatorItem(mtm),
        };
        edit.addItem(&item);
    }
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&edit));
    bar.addItem(&holder);
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn system_animations() -> bool {
    true
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn system_light_theme() -> bool {
    false
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn system_high_contrast() -> bool {
    false
}

/// Linux: the notification-area icon, a StatusNotifierItem on D-Bus (what
/// KDE, XFCE and Cinnamon show; GNOME needs the AppIndicator extension).
#[cfg(target_os = "linux")]
mod linux {
    use super::{Notification, NotificationTarget, TrayAction, TrayIcon, TrayState};
    use std::collections::{HashMap, VecDeque};
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Mutex, OnceLock};

    /// The running tray service, kept so it can be taken down before exiting.
    static TRAY: OnceLock<Mutex<Option<ksni::blocking::Handle<Tray>>>> = OnceLock::new();

    struct Tray {
        tx: Sender<TrayAction>,
        ctx: eframe::egui::Context,
        /// How you are in the call you're in, and whether anything is unread:
        /// its icon follows, as on Windows.
        state: TrayState,
    }

    impl Tray {
        fn send(&self, action: TrayAction) {
            match action {
                TrayAction::Quit => quit_for_sure(),
                TrayAction::Open | TrayAction::About | TrayAction::CheckForUpdates | TrayAction::VoiceSettings => {
                    // On Wayland only the token of this very click brings the
                    // window to the front.
                    if let Some(token) = ksni::current_xdg_activation_token() {
                        crate::raise::raise(&token);
                    }
                }
                _ => {}
            }
            let _ = self.tx.send(action);
            // The window may be hidden: wake the UI so it sees the pick.
            crate::linux::wake(&self.ctx);
        }
    }

    /// "Quit RustCord" always quits: what is still running after this long
    /// (a UI thread stuck in a driver, say) is ended without its goodbyes.
    const QUIT_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

    fn quit_for_sure() {
        let _ = std::thread::Builder::new().name("rustcord-quit".into()).spawn(|| {
            std::thread::sleep(QUIT_PATIENCE);
            log::error!("tray: Quit was picked {} s ago and RustCord still runs: ending it", QUIT_PATIENCE.as_secs());
            log::logger().flush();
            // Not `exit`: that waits for the same driver. (The panel takes the
            // icon away when the program leaves the bus.)
            // SAFETY: ends the process.
            unsafe { libc::_exit(1) }
        });
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "rustcord".into()
        }
        fn title(&self) -> String {
            "RustCord".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            icon(self.state.icon())
        }
        /// Left click, like Windows' tray icon: bring RustCord up.
        fn activate(&mut self, _x: i32, _y: i32) {
            self.send(TrayAction::Open);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
            // Laid out like Discord's (and like the Windows tray's): the name
            // on top and greyed, then the call's Mute / Deafen / voice
            // settings while you're in one, ticked or greyed as on Windows.
            // (Windows also offers Reset; its native message box asks first.
            // There's no confirmation dialog here yet, so it's left out.)
            let mut items: Vec<ksni::MenuItem<Self>> = vec![
                StandardItem { label: "RustCord".into(), enabled: false, ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: crate::i18n::tr("Open RustCord").into(), activate: Box::new(|t: &mut Tray| t.send(TrayAction::Open)), ..Default::default() }.into(),
            ];
            if let Some(call) = self.state.call {
                items.push(MenuItem::Separator);
                items.push(
                    CheckmarkItem {
                        label: crate::i18n::tr(if call.server_muted { "Server Muted" } else { "Mute" }).into(),
                        enabled: !call.server_muted,
                        checked: call.server_muted || call.muted,
                        activate: Box::new(|t: &mut Tray| t.send(TrayAction::ToggleMute)),
                        ..Default::default()
                    }
                    .into(),
                );
                items.push(
                    CheckmarkItem {
                        label: crate::i18n::tr(if call.server_deafened { "Server Deafened" } else { "Deafen" }).into(),
                        enabled: !call.server_deafened,
                        checked: call.server_deafened || call.deafened,
                        activate: Box::new(|t: &mut Tray| t.send(TrayAction::ToggleDeafen)),
                        ..Default::default()
                    }
                    .into(),
                );
                items.push(
                    StandardItem {
                        label: crate::i18n::tr("Open Voice & Video Settings").into(),
                        activate: Box::new(|t: &mut Tray| t.send(TrayAction::VoiceSettings)),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            items.extend([
                MenuItem::Separator,
                StandardItem { label: crate::i18n::tr("Check For Updates...").into(), activate: Box::new(|t: &mut Tray| t.send(TrayAction::CheckForUpdates)), ..Default::default() }.into(),
                StandardItem { label: crate::i18n::tr("About").into(), activate: Box::new(|t: &mut Tray| t.send(TrayAction::About)), ..Default::default() }.into(),
                StandardItem { label: crate::i18n::tr("Restart").into(), activate: Box::new(|t: &mut Tray| t.send(TrayAction::Restart)), ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: crate::i18n::tr("Quit RustCord").into(), activate: Box::new(|t: &mut Tray| t.send(TrayAction::Quit)), ..Default::default() }.into(),
            ]);
            items
        }
        /// A panel restart takes the watcher away for a moment: keep the
        /// service waiting, and tell the app so a hidden window comes back.
        fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
            self.send(TrayAction::TrayDown);
            true
        }
        fn watcher_online(&self) {
            self.send(TrayAction::TrayUp);
        }
    }

    /// RustCord's icon at the sizes panels ask for, in the state asked for
    /// (its red unread dot, its green call dot, its slash when muted): Discord's
    /// Windows tray icons, drawn into the pixmaps. A host scales whatever it
    /// gets, but a few exact sizes stay crisp.
    fn icon(kind: TrayIcon) -> Vec<ksni::Icon> {
        static ICONS: OnceLock<[Vec<ksni::Icon>; 6]> = OnceLock::new();
        ICONS.get_or_init(|| {
            let base = match image::load_from_memory(include_bytes!("../assets/icon-256.png")) {
                Ok(img) => img,
                Err(e) => {
                    log::warn!("tray: couldn't decode the icon ({e})");
                    return Default::default();
                }
            };
            let all: [Vec<ksni::Icon>; 6] = [TrayIcon::Normal, TrayIcon::Unread, TrayIcon::Connected, TrayIcon::Speaking, TrayIcon::Muted, TrayIcon::Deafened]
                .into_iter()
                .map(|kind| build_icon(&base, kind))
                .collect::<Vec<_>>()
                .try_into()
                .unwrap_or_default();
            all
        })[kind as usize]
            .clone()
    }

    /// One state of the tray icon at the sizes panels ask for. The picture is
    /// RGBA while drawn, turned into ARGB32 in network byte order for ksni last.
    fn build_icon(base: &image::DynamicImage, kind: TrayIcon) -> Vec<ksni::Icon> {
        // Discord's red and greens, as in the Windows tray icons.
        let red = [0xf0u8, 0x47, 0x47];
        let mut out = Vec::new();
        for size in [16u32, 22, 24, 32, 48] {
            let mut img = base.resize_exact(size, size, image::imageops::FilterType::Lanczos3).into_rgba8();
            let f = size as f32;
            let set = |img: &mut image::RgbaImage, x: u32, y: u32, color: [u8; 4]| {
                img.put_pixel(x, y, image::Rgba(color));
            };
            match kind {
                TrayIcon::Normal => {}
                TrayIcon::Unread => {
                    // Top right, cut out of the icon (the panel shows through the ring).
                    let (cx, cy, radius) = (f * 0.78, f * 0.19, f * 0.17);
                    for y in 0..size {
                        for x in 0..size {
                            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                            if d <= radius {
                                set(&mut img, x, y, [red[0], red[1], red[2], 255]);
                            } else if d <= radius + f * 0.07 {
                                set(&mut img, x, y, [0, 0, 0, 0]);
                            }
                        }
                    }
                }
                TrayIcon::Connected | TrayIcon::Speaking => {
                    // Discord's call circle: a dark green ring round a see-through
                    // green when connected, solid green while you speak.
                    let c = f / 2.0;
                    let radius = f * 0.4375;
                    let inner = radius - f * 0.06;
                    for y in 0..size {
                        for x in 0..size {
                            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
                            let color = if d > radius {
                                [0, 0, 0, 0]
                            } else if kind == TrayIcon::Speaking {
                                [0x43, 0xb5, 0x81, 255]
                            } else if d > inner {
                                [0x2e, 0x7c, 0x58, 242]
                            } else {
                                [0x44, 0xb4, 0x82, 102]
                            };
                            set(&mut img, x, y, color);
                        }
                    }
                }
                TrayIcon::Muted | TrayIcon::Deafened => {
                    // Discord's slash across the icon, cut out of it.
                    let (a, b) = (f * 0.1, f * 0.88);
                    let half = f * 0.045;
                    for y in 0..size {
                        for x in 0..size {
                            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                            let t = (((px - a) + (py - a)) / (2.0 * (b - a))).clamp(0.0, 1.0);
                            let p = a + t * (b - a);
                            let d = ((px - p).powi(2) + (py - p).powi(2)).sqrt();
                            if d <= half {
                                // The red slash, on a small dark edge so it reads on any background.
                                set(&mut img, x, y, [red[0], red[1], red[2], 255]);
                            } else if d <= half + f * 0.06 {
                                set(&mut img, x, y, [0, 0, 0, 0]);
                            }
                        }
                    }
                }
            }
            let (width, height) = img.dimensions();
            let mut data = img.into_vec();
            // ksni wants ARGB32 in network byte order; image gives RGBA.
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            out.push(ksni::Icon { width: width as i32, height: height as i32, data });
        }
        out
    }

    /// Start the tray icon. Picks arrive on the returned channel. `None` when
    /// the desktop has no StatusNotifier host.
    pub fn start(ctx: eframe::egui::Context) -> Option<Receiver<TrayAction>> {
        use ksni::blocking::TrayMethods;
        let _ = CTX.set(ctx.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        match (Tray { tx, ctx, state: TrayState::default() }).spawn() {
            Ok(handle) => {
                *TRAY.get_or_init(|| Mutex::new(None)).lock().ok()? = Some(handle);
                log::info!("tray: Linux status notifier started");
                Some(rx)
            }
            Err(e) => {
                // GNOME without its AppIndicator extension is the usual case.
                log::info!("tray: no notification-area icon on this desktop ({e})");
                None
            }
        }
    }

    /// Take the icon away before exiting.
    pub fn remove() {
        if let Some(handle) = TRAY.get().and_then(|t| t.lock().ok()).and_then(|mut slot| slot.take()) {
            let _ = handle.shutdown();
        }
    }

    static RUNTIME: OnceLock<tokio::runtime::Handle> = OnceLock::new();

    /// Keep the runtime [`notify`] sends on (the network thread's).
    pub fn set_notify_runtime(handle: tokio::runtime::Handle) {
        let _ = RUNTIME.set(handle);
    }

    /// The session bus connection notifications are sent on and their clicks
    /// heard on. It stays open for the app's whole life: Plasma forgets a
    /// notification's default action once the connection that sent it is gone.
    static CONNECTION: tokio::sync::OnceCell<zbus::Connection> = tokio::sync::OnceCell::const_new();

    async fn connection() -> zbus::Result<zbus::Connection> {
        CONNECTION.get_or_try_init(|| async { zbus::Connection::session().await }).await.cloned()
    }

    /// The UI, woken when a notification is clicked.
    static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

    /// Where each notification on screen came from, by the daemon's id, so a
    /// click opens the conversation it was about (none: just the app).
    static SHOWN: OnceLock<Mutex<HashMap<u32, Option<NotificationTarget>>>> = OnceLock::new();

    /// The notification each conversation still has on screen, by the account,
    /// server and channel it is about: a newer message in it replaces that one.
    type Conversation = (Option<discord::model::Id>, Option<discord::model::Id>, discord::model::Id);
    static REPLACES: OnceLock<Mutex<HashMap<Conversation, u32>>> = OnceLock::new();

    /// Clicks waiting for the app to open them.
    static CLICKS: OnceLock<Mutex<VecDeque<TrayAction>>> = OnceLock::new();

    /// The click listener runs from the first notification on (and starts
    /// again with the next one if the bus dropped it).
    static LISTENING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Notifications remembered at most: daemons that never say one closed
    /// don't make the lists grow for the app's whole life.
    const MAX_SHOWN: usize = 64;

    fn shown() -> &'static Mutex<HashMap<u32, Option<NotificationTarget>>> {
        SHOWN.get_or_init(Default::default)
    }

    fn replacements() -> &'static Mutex<HashMap<Conversation, u32>> {
        REPLACES.get_or_init(Default::default)
    }

    fn clicks() -> &'static Mutex<VecDeque<TrayAction>> {
        CLICKS.get_or_init(Default::default)
    }

    /// Clicks on notifications waiting to be opened.
    pub fn take_notification_clicks() -> Vec<TrayAction> {
        clicks().lock().map(|mut queue| queue.drain(..).collect()).unwrap_or_default()
    }

    /// A desktop notification on the session bus
    /// (`org.freedesktop.Notifications`), silent like the Windows one
    /// (RustCord plays its own sound). A click on it runs its default action:
    /// the app opens where the notification was about (its target).
    pub fn notify(n: Notification) {
        send(n.title, n.text, n.target, n.avatar);
    }

    /// Dev aid: a notification in a while, also when no frame is drawn then.
    pub fn notify_later(wait: std::time::Duration, n: Notification) {
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            notify(n);
        });
    }

    fn send(title: String, text: String, target: Option<NotificationTarget>, avatar: Option<String>) {
        let Some(runtime) = RUNTIME.get() else {
            return;
        };
        runtime.spawn(async move {
            // The sender's picture, as pixels: nothing is written to disk.
            let avatar = match avatar {
                Some(url) => tokio::task::spawn_blocking(move || avatar_pixels(&url)).await.ok().flatten(),
                None => None,
            };
            if let Err(e) = post(&title, &text, target, avatar).await {
                log::warn!("notification: {e}");
            }
        });
    }

    /// A picture for the `image-data` hint: RGBA rows, `width` × `height`.
    struct Pixels {
        width: i32,
        height: i32,
        rgba: Vec<u8>,
    }

    /// The sender's avatar, downloaded (briefly: the notification doesn't
    /// wait long), decoded within RustCord's picture limits and shrunk to
    /// 96 px, about 36 KB on the bus.
    fn avatar_pixels(url: &str) -> Option<Pixels> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1200);
        let bytes = crate::net_images::fetch_uncached(url, deadline, &|| false)?;
        let picture = crate::net_images::decode_limited(&bytes).ok()?.thumbnail(96, 96).to_rgba8();
        let (width, height) = picture.dimensions();
        Some(Pixels { width: width as i32, height: height as i32, rgba: picture.into_raw() })
    }

    async fn post(title: &str, text: &str, target: Option<NotificationTarget>, avatar: Option<Pixels>) -> zbus::Result<()> {
        let connection = connection().await?;
        let mut hints = std::collections::HashMap::new();
        // No sound of its own: RustCord plays its. (No "desktop-entry" either:
        // Plasma 6.8 hands that app id to KWin for the activation token, and
        // KWin then shows its launch feedback cursor for an app that is already
        // running. KDE bug 509169, fixed upstream after 6.8.4.)
        hints.insert("suppress-sound", zbus::zvariant::Value::from(true));
        // COSMIC has no such cursor, and its daemon (as eyahOS has it) starts
        // this entry for a click that comes after RustCord was closed.
        if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("cosmic"))) {
            hints.insert("desktop-entry", zbus::zvariant::Value::from("rustcord"));
        }
        // The sender's avatar as the notification's picture (what Discord's
        // own Linux notifications show): (width, height, row stride, alpha,
        // bits per sample, channels, bytes), as the spec lays it out.
        if let Some(p) = avatar {
            hints.insert("image-data", zbus::zvariant::Value::from((p.width, p.height, p.width * 4, true, 8i32, 4i32, p.rgba)));
        }
        // A click runs the default action, which opens the conversation.
        let open = crate::i18n::tr("Open");
        let actions: &[&str] = &["default", open];
        // A newer message in the same conversation replaces its notification
        // while that one is still on screen, as Discord's do.
        let key = target.map(|t| (t.account, t.guild, t.channel));
        let replaces = key.and_then(|key| replacements().lock().ok().and_then(|map| map.get(&key).copied())).unwrap_or(0);
        // Notify(app_name, replaces_id, app_icon, summary, body, actions,
        // hints, expire_timeout), the daemon's default timeout.
        let args = ("RustCord", replaces, "", title, text, actions, hints, -1i32);
        let reply = connection
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &args,
            )
            .await?;
        let id: u32 = reply.body().deserialize()?;
        if let Ok(mut shown) = shown().lock() {
            if replaces != 0 && replaces != id {
                shown.remove(&replaces);
            }
            shown.insert(id, target);
            // (Daemon ids count up: the smallest is the oldest.)
            while shown.len() > MAX_SHOWN {
                let Some(&oldest) = shown.keys().min() else { break };
                shown.remove(&oldest);
            }
            crate::shown::keep(&shown);
        }
        if let Some(key) = key {
            if let Ok(mut map) = replacements().lock() {
                if replaces != 0 && replaces != id {
                    map.retain(|_, value| *value != replaces);
                }
                map.insert(key, id);
                if map.len() > MAX_SHOWN {
                    if let Ok(shown) = shown().lock() {
                        map.retain(|_, value| shown.contains_key(value));
                    }
                }
            }
        }
        listen();
        Ok(())
    }

    /// Take down every notification RustCord has on screen (logging out, as
    /// the Windows tray does): the daemon is asked to close each one shown.
    pub fn clear_notifications() {
        let Some(runtime) = RUNTIME.get() else {
            return;
        };
        let ids: Vec<u32> = shown()
            .lock()
            .map(|mut shown| {
                let ids: Vec<u32> = shown.keys().copied().collect();
                shown.clear();
                crate::shown::keep(&shown);
                ids
            })
            .unwrap_or_default();
        if let Ok(mut map) = replacements().lock() {
            map.clear();
        }
        if ids.is_empty() {
            return;
        }
        runtime.spawn(async move {
            let Ok(connection) = connection().await else {
                return;
            };
            for id in ids {
                let _ = connection
                    .call_method(
                        Some("org.freedesktop.Notifications"),
                        "/org/freedesktop/Notifications",
                        Some("org.freedesktop.Notifications"),
                        "CloseNotification",
                        &(id,),
                    )
                    .await;
            }
        });
    }

    /// Wait for a click on one of RustCord's notifications, in the background.
    fn listen() {
        let Some(ctx) = CTX.get() else {
            return;
        };
        let Some(runtime) = RUNTIME.get() else {
            return;
        };
        if LISTENING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let ctx = ctx.clone();
        runtime.spawn(async move {
            if let Err(e) = watch_clicks(&ctx).await {
                log::warn!("notification clicks: {e}");
            }
            LISTENING.store(false, std::sync::atomic::Ordering::Release);
        });
    }

    /// A notification is off the screen. Where it led, if it was one of ours.
    fn forget(id: u32) -> Option<Option<NotificationTarget>> {
        let target = shown().lock().ok().and_then(|mut shown| {
            let target = shown.remove(&id)?;
            crate::shown::keep(&shown);
            Some(target)
        });
        if let Ok(mut map) = replacements().lock() {
            map.retain(|_, value| *value != id);
        }
        target
    }

    /// The window comes to the front at once; the app opens the conversation
    /// with its next frame, which a window out of sight only draws after that.
    fn clicked(target: Option<NotificationTarget>, token: Option<&str>) {
        if let Ok(mut clicks) = clicks().lock() {
            clicks.push_back(TrayAction::Notification(target));
        }
        if let Some(token) = token {
            crate::raise::raise(token);
        }
    }

    /// A click on a notification whose RustCord was closed since: the desktop
    /// started another, which found this one running and passed the click on.
    /// (Only here an earlier RustCord's list counts. In the daemon's signals the
    /// same id can be another app's, if the daemon was restarted since.)
    pub fn clicked_elsewhere(click: &crate::shown::Clicked) {
        let target = click.id.and_then(|id| forget(id).unwrap_or_else(|| crate::shown::take_earlier(id)));
        clicked(target, click.token.as_deref());
    }

    /// The daemon's signals: a click opens what the notification was about,
    /// and closed notifications are forgotten.
    async fn watch_clicks(ctx: &eframe::egui::Context) -> zbus::Result<()> {
        use zbus::export::ordered_stream::OrderedStreamExt;
        let connection = connection().await?;
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.Notifications")?
            .build();
        let mut signals = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
        // The daemon sends the token of a click just before the click itself.
        let mut token: Option<(u32, String)> = None;
        while let Some(message) = signals.next().await {
            let message = message?;
            let header = message.header();
            let Some(member) = header.member() else {
                continue;
            };
            match member.as_str() {
                "ActivationToken" => {
                    if let Ok(of) = message.body().deserialize::<(u32, String)>() {
                        token = Some(of);
                    }
                }
                "ActionInvoked" => {
                    let Ok((id, action)) = message.body().deserialize::<(u32, String)>() else {
                        continue;
                    };
                    if action != "default" {
                        continue;
                    }
                    let token = token.take().filter(|(of, _)| *of == id).map(|(_, token)| token);
                    let Some(target) = forget(id) else {
                        continue;
                    };
                    clicked(target, token.as_deref());
                    crate::linux::wake(ctx);
                }
                "NotificationClosed" => {
                    if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() {
                        forget(id);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Follow the app's state (unread, in a call, speaking, muted, deafened):
    /// the tray icon redraws in Discord's picture for it when it changes.
    pub fn set_tray_state(state: TrayState) {
        let Some(guard) = TRAY.get().and_then(|t| t.lock().ok()) else { return };
        let Some(handle) = guard.as_ref() else { return };
        // (Only when it changes: ksni tells the panel, and the app sets this often.)
        let _ = handle.update(|tray: &mut Tray| {
            if tray.state != state {
                tray.state = state;
            }
        });
    }
}

/// What the taskbar button's badge shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    None,
    /// Unread messages, no mentions.
    Dot,
    /// This many mentions and DMs.
    Count(u32),
}

/// What the tray shows, as Discord's SystemTrayManager hands it to its tray:
/// how you are in the call you're in, and whether anything is unread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    /// None out of a call.
    pub call: Option<CallState>,
    /// The call hears you right now.
    pub speaking: bool,
    /// Something is unread (Discord's: only while the unread badge is on).
    pub unread: bool,
}

/// You in the call you're in: the tray menu's Mute and Deafen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct CallState {
    /// Muted, by yourself or by deafening.
    pub muted: bool,
    pub deafened: bool,
    /// A moderator's mute or deafen: the item is greyed, as in Discord.
    pub server_muted: bool,
    pub server_deafened: bool,
}

/// The tray icon's picture, Discord's six (Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum TrayIcon {
    Normal,
    Unread,
    Connected,
    Speaking,
    Muted,
    Deafened,
}

impl TrayState {
    /// Discord's choice: in a call deafened, else muted, else speaking, else
    /// just there (a moderator's mute or deafen counts too); out of one,
    /// unread or not.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn icon(&self) -> TrayIcon {
        match self.call {
            Some(c) if c.deafened || c.server_deafened => TrayIcon::Deafened,
            Some(c) if c.muted || c.server_muted => TrayIcon::Muted,
            Some(_) if self.speaking => TrayIcon::Speaking,
            Some(_) => TrayIcon::Connected,
            None if self.unread => TrayIcon::Unread,
            None => TrayIcon::Normal,
        }
    }
}

#[cfg(windows)]
mod win {
    use super::{Notification, NotificationTarget, TrayAction};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_LARGE_ICON, NIIF_NOSOUND, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    const ID_OPEN: usize = 1;
    const ID_ABOUT: usize = 2;
    const ID_RESET: usize = 3;
    const ID_RESTART: usize = 4;
    const ID_QUIT: usize = 5;
    const ID_UPDATES: usize = 6;
    const ID_MUTE: usize = 7;
    const ID_DEAFEN: usize = 8;
    const ID_VOICE_SETTINGS: usize = 9;

    static TX: OnceLock<Mutex<Sender<TrayAction>>> = OnceLock::new();
    static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);
    /// Explorer restarted since [`taskbar_restarted`] last asked (the badge went with it).
    static TASKBAR_RESTARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// What another RustCord program (a second launch, the installer) sends
    /// this window to have RustCord quit as the tray menu's Quit does, with
    /// its settings saved; the answer 1 means it is quitting (versions before
    /// 0.4.41 answer 0). taskkill's polite close can't do that: it only
    /// sends the window to the tray ("Minimize RustCord to System Tray"),
    /// and once it's there it doesn't reach it at all. (The setup sends it
    /// too: apps/setup/src/lib.rs.)
    const QUIT_MESSAGE: &str = "RustCordQuit";
    /// What a second launch sends this window to have RustCord show its
    /// window, as clicking the tray icon does, instead of being replaced
    /// (#343); the answer 1 means it will. One that is quitting answers 0, so
    /// a restart's or an update's new RustCord isn't sent back to it, and
    /// versions before this message answer 0 too: the launch replaces them.
    const SHOW_MESSAGE: &str = "RustCordShow";
    const CLASS: &str = "RustCordTrayWindow";
    static QUIT: AtomicIsize = AtomicIsize::new(0);
    static SHOW: AtomicIsize = AtomicIsize::new(0);
    static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// The window's extended style from before it went to the tray.
    static EX_STYLE: AtomicIsize = AtomicIsize::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn send(a: TrayAction) {
        if let Some(tx) = TX.get().and_then(|t| t.lock().ok()) {
            let _ = tx.send(a);
        }
        if let Some(ctx) = CTX.get() {
            ctx.request_repaint();
        }
    }

    /// Start the tray icon. Picks arrive on the returned channel.
    pub fn start(ctx: eframe::egui::Context) -> Option<Receiver<TrayAction>> {
        let (tx, rx) = std::sync::mpsc::channel();
        TX.set(Mutex::new(tx)).ok()?;
        let _ = CTX.set(ctx);
        std::thread::Builder::new().name("rustcord-tray".into()).spawn(|| unsafe { run() }).ok()?;
        Some(rx)
    }

    /// Other RustCords' tray windows on this desktop, with their process ids.
    fn other_tray_windows() -> Vec<(HWND, u32)> {
        let class = wide(CLASS);
        let mut found = Vec::new();
        let mut after: HWND = std::ptr::null_mut();
        loop {
            after = unsafe { FindWindowExW(std::ptr::null_mut(), after, class.as_ptr(), std::ptr::null()) };
            if after.is_null() {
                return found;
            }
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(after, &mut pid) };
            if pid != std::process::id() {
                found.push((after, pid));
            }
        }
    }

    /// Ask every other RustCord to quit, with its settings saved. How many
    /// are quitting (versions before 0.4.41 don't know the message).
    pub fn ask_others_to_quit() -> usize {
        let name = wide(QUIT_MESSAGE);
        let quit = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        let mut quitting = 0;
        for (window, _) in other_tray_windows() {
            let mut answer = 0;
            unsafe { SendMessageTimeoutW(window, quit, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut answer) };
            quitting += usize::from(answer == 1);
        }
        quitting
    }

    /// Ask a RustCord already running to show its window (a second launch).
    /// Whether one will. It is let take the foreground first: Windows only
    /// lets the program the user just started hand that over.
    pub fn ask_other_to_show() -> bool {
        let name = wide(SHOW_MESSAGE);
        let show = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        other_tray_windows().into_iter().any(|(window, pid)| {
            let mut answer = 0;
            unsafe {
                AllowSetForegroundWindow(pid);
                SendMessageTimeoutW(window, show, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut answer);
            }
            answer == 1
        })
    }

    /// RustCord is quitting: a launch from now on starts as usual.
    pub fn set_quitting() {
        QUITTING.store(true, Ordering::Release);
    }

    /// Whether another RustCord is still running (its tray window goes away
    /// as it quits).
    pub fn others_running() -> bool {
        !other_tray_windows().is_empty()
    }

    /// Take the icon away (before exiting, so no "ghost" icon stays behind).
    pub fn remove() {
        let h = TRAY_HWND.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                PostMessageW(h as HWND, WM_CLOSE, 0, 0);
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }

    /// Moves on with every logout or account switch: work asked for under an
    /// older number is an account's that left, and is dropped.
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    /// What the notification thread has to do, and the bell that wakes it.
    static JOBS: Mutex<Jobs> = Mutex::new(Jobs { waiting: VecDeque::new(), take_down: false });
    static JOBS_READY: Condvar = Condvar::new();
    /// Whether the notification thread runs (it starts with the first one).
    static WORKER: OnceLock<bool> = OnceLock::new();
    /// The pictures of RustCord's notifications (their senders' avatars).
    /// Never held while Windows is asked anything.
    static PICTURES: Mutex<Pictures> = Mutex::new(Pictures { shown: 0, handing: 0 });
    /// RustCord's notifications handed to Windows, for a click.
    static BALLOONS: Mutex<Balloons> = Mutex::new(Balloons { sent: VecDeque::new(), shown: None, reports: false, next: 0 });

    /// How long a notification waits for its avatar, loading and drawing
    /// included, counted from when it was asked for: the message matters
    /// more than its picture.
    const AVATAR_WAIT: Duration = Duration::from_secs(2);

    /// A notification asked for and not shown yet.
    struct Waiting {
        /// The account generation it was asked under (see [`GENERATION`]).
        generation: u64,
        asked: Instant,
        n: Notification,
    }

    /// See [`JOBS`].
    struct Jobs {
        /// Every notification asked for, in order: each one shows (Windows
        /// lists the last few), none is skipped for a newer one.
        waiting: VecDeque<Waiting>,
        /// A logout asked for the notification on screen to come down. It
        /// comes before all of `waiting`, which were asked for after it.
        take_down: bool,
    }

    enum Job {
        TakeDown,
        Show(Waiting),
    }

    impl Jobs {
        fn next(&mut self) -> Option<Job> {
            if std::mem::take(&mut self.take_down) {
                return Some(Job::TakeDown);
            }
            self.waiting.pop_front().map(Job::Show)
        }

        /// The account logged out or switched: what was waiting, to be
        /// dropped, and the notification on screen is to come down.
        fn clear(&mut self) -> VecDeque<Waiting> {
            self.take_down = true;
            std::mem::take(&mut self.waiting)
        }
    }

    /// See [`PICTURES`]. Each is freed once: when the next one replaces it,
    /// when it's taken down, or with the tray.
    struct Pictures {
        /// The picture of the notification on screen (0: the logo), kept
        /// while Windows may still draw it.
        shown: isize,
        /// One being handed to Windows right now, kept here before Windows
        /// is asked, so the tray going away meanwhile frees it too.
        handing: isize,
    }

    impl Pictures {
        /// Windows took `icon` (`took`) or refused it. The picture to free:
        /// the one it replaced, or itself when refused. None (0) when the
        /// tray went away meanwhile: it freed it.
        fn handed(&mut self, icon: isize, took: bool) -> isize {
            if self.handing != icon {
                return 0;
            }
            self.handing = 0;
            if took {
                std::mem::replace(&mut self.shown, icon)
            } else {
                icon
            }
        }

        /// The notification came down: its picture, to free.
        fn taken_down(&mut self) -> isize {
            std::mem::take(&mut self.shown)
        }

        /// The tray goes: every picture, to free.
        fn all(&mut self) -> [isize; 2] {
            [std::mem::take(&mut self.shown), std::mem::take(&mut self.handing)]
        }
    }

    fn pictures() -> MutexGuard<'static, Pictures> {
        PICTURES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Free a notification's picture (0: none).
    fn free(picture: isize) {
        if picture != 0 {
            // SAFETY: an icon RustCord made, taken out of PICTURES, so freed once.
            unsafe { DestroyIcon(picture as HICON) };
        }
    }

    /// A notification handed to Windows (see [`Balloons`]).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Balloon {
        number: u64,
        generation: u64,
        target: Option<NotificationTarget>,
    }

    /// Where clicking a notification goes. Windows says only that "the"
    /// notification was clicked, and that one went on screen
    /// (NIN_BALLOONSHOW), with no word of which: the ones handed to it wait
    /// here in order, and each report takes the oldest.
    struct Balloons {
        /// Handed to Windows and not reported on screen yet, oldest first.
        sent: VecDeque<Balloon>,
        /// The one Windows last reported on screen, until it's clicked.
        /// One leaving the screen stays: Windows keeps it in its list, where
        /// it can still be clicked.
        shown: Option<Balloon>,
        /// Windows has reported one on screen since RustCord started. Until
        /// it does, a click goes by the newest handed over, as before.
        reports: bool,
        next: u64,
    }

    impl Balloons {
        /// The most kept waiting for a report: only a bound, as Windows
        /// reports each one the moment it's handed over.
        const MAX_SENT: usize = 32;

        /// One is being handed to Windows. Its number, to withdraw it if
        /// Windows refuses it.
        fn send(&mut self, generation: u64, target: Option<NotificationTarget>) -> u64 {
            self.next += 1;
            if self.sent.len() >= Self::MAX_SENT {
                self.sent.pop_front();
                if self.reports {
                    log::warn!("notifications: Windows didn't report the last {} on screen; the oldest is forgotten", Self::MAX_SENT);
                }
            }
            self.sent.push_back(Balloon { number: self.next, generation, target });
            self.next
        }

        fn withdraw(&mut self, number: u64) {
            self.sent.retain(|b| b.number != number);
        }

        /// Windows put one on screen: the oldest handed to it. One that
        /// goes nowhere (Settings' test) takes the place of the one before.
        fn shown(&mut self) {
            self.reports = true;
            self.shown = self.sent.pop_front();
        }

        /// A notification was clicked: where it goes, once, if anywhere.
        fn clicked(&mut self, generation: u64) -> Option<NotificationTarget> {
            let b = if self.reports { self.shown.take() } else { std::mem::take(&mut self.sent).pop_back() }?;
            b.target.filter(|_| b.generation == generation)
        }

        fn clear(&mut self) {
            self.sent.clear();
            self.shown = None;
        }
    }

    fn balloons() -> MutexGuard<'static, Balloons> {
        BALLOONS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn generation() -> u64 {
        GENERATION.load(Ordering::Acquire)
    }

    /// A Windows notification from the tray icon (silent: RustCord plays its
    /// own sound), with the sender's avatar in place of RustCord's logo, as
    /// Discord's show it (#431). Clicking it sends
    /// [`TrayAction::Notification`] with where it goes. One thread loads the
    /// avatars and shows the notifications, in order, so nothing is fetched,
    /// decoded or waited for on the UI thread.
    pub fn notify(n: Notification) {
        let waiting = Waiting { generation: generation(), asked: Instant::now(), n };
        let worker = *WORKER.get_or_init(|| std::thread::Builder::new().name("rustcord-notify".into()).spawn(work).is_ok());
        if worker {
            JOBS.lock().unwrap_or_else(PoisonError::into_inner).waiting.push_back(waiting);
            JOBS_READY.notify_one();
        } else {
            // (No thread to load the avatar: shown at once, with the logo.)
            put_up(&waiting.n, waiting.generation, None);
        }
    }

    /// The account logged out or switched to another: notifications still
    /// waiting are dropped, with their text and avatar address, the one
    /// being made ready is dropped as soon as its thread sees this (also in
    /// the middle of loading its avatar), and the one on screen comes down.
    /// A click no longer opens anything. Windows itself isn't asked here:
    /// the notification thread does that, so the UI never waits for it.
    pub fn clear_notifications() {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        balloons().clear();
        let dropped = JOBS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        JOBS_READY.notify_one();
        // (Freed here, outside the lock.)
        drop(dropped);
    }

    /// The notification thread: shows them one after another, each once
    /// its avatar is had (or its time for one is up), and takes the one on
    /// screen down for a logout.
    fn work() {
        // Whether one of RustCord's may be on screen.
        let mut up = false;
        loop {
            let job = {
                let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if let Some(job) = jobs.next() {
                        break job;
                    }
                    jobs = JOBS_READY.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                }
            };
            match job {
                Job::TakeDown => up = up && !take_down_now(),
                Job::Show(waiting) => {
                    let under = waiting.generation;
                    let stale = || generation() != under;
                    if let Some((n, picture)) = prepare(waiting, &stale, crate::net_images::fetch_uncached) {
                        if let Some(now) = put_up(&n, under, picture.as_ref()) {
                            up = now;
                        }
                    }
                }
            }
        }
    }

    /// `waiting` made ready to show: its avatar loaded (by `fetch`) and
    /// drawn, or None for the logo. None at all once the account it came for
    /// left (`stale`): it's dropped on the spot, with whatever of its avatar
    /// was had.
    fn prepare(waiting: Waiting, stale: &dyn Fn() -> bool, fetch: impl FnOnce(&str, Instant, &dyn Fn() -> bool) -> Option<Arc<[u8]>>) -> Option<(Notification, Option<Canvas>)> {
        if stale() {
            return None;
        }
        let deadline = waiting.asked + AVATAR_WAIT;
        let bytes = waiting.n.avatar.as_deref().and_then(|url| fetch(url, deadline, stale));
        if stale() {
            return None;
        }
        let picture = bytes.filter(|_| Instant::now() < deadline).and_then(|b| avatar_canvas(&b));
        if stale() {
            return None;
        }
        Some((waiting.n, picture))
    }

    /// An avatar as a notification shows it. It's fetched for this alone and
    /// kept nowhere (see `net_images::fetch_uncached`).
    fn avatar_canvas(bytes: &[u8]) -> Option<Canvas> {
        let picture = crate::net_images::survive_panic("notification avatar", || crate::net_images::decode_limited(bytes).map_err(|e| e.to_string())).ok()?;
        // Windows takes a large icon or bigger (32 px at 100 %) and shows it
        // at 48: twice the large icon stays sharp.
        // SAFETY: a plain system metric.
        let n = unsafe { GetSystemMetrics(SM_CXICON) }.clamp(32, 128) as usize * 2;
        Some(round_picture(&picture, n))
    }

    /// `picture` filling a circle `n` pixels across.
    fn round_picture(picture: &image::DynamicImage, n: usize) -> Canvas {
        let pixels = picture.resize_to_fill(n as u32, n as u32, image::imageops::FilterType::Triangle).to_rgba8();
        let c = n as f32 / 2.0 - 0.5;
        let outside = circle(c, c, n as f32 / 2.0);
        let mut cv = Canvas::new(n);
        for (x, y, p) in pixels.enumerate_pixels() {
            let edge = (0.5 - outside(x as f32, y as f32)).clamp(0.0, 1.0);
            cv.put(x as usize, y as usize, [p[0], p[1], p[2]], p[3] as f32 / 255.0 * edge);
        }
        cv
    }

    /// Put `n` on screen with `picture`, or with the logo when Windows won't
    /// take the picture, unless the account it came for left. Whether one of
    /// RustCord's notifications may be on screen now; None: as before.
    fn put_up(n: &Notification, generation: u64, picture: Option<&Canvas>) -> Option<bool> {
        let h = TRAY_HWND.load(Ordering::Acquire);
        if h == 0 {
            return None;
        }
        let stale = || self::generation() != generation;
        let attempt = |icon: HICON| {
            // SAFETY: the tray icon's own window; the icon is kept in PICTURES.
            let show = || unsafe { balloon(h as HWND, &n.title, &n.text, icon) };
            hand_over(n, generation, icon as isize, &stale, show, take_down_now)
        };
        // SAFETY: a drawing made here; the icon goes to PICTURES at once.
        let icon = picture.map_or(std::ptr::null_mut(), |p| unsafe { p.icon() });
        match attempt(icon) {
            Handed::Refused if !icon.is_null() => match attempt(std::ptr::null_mut()) {
                Handed::Done { up } => Some(up),
                _ => None,
            },
            Handed::Done { up } => Some(up),
            _ => None,
        }
    }

    /// What became of a notification handed to Windows.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Handed {
        /// Windows took it. If the account left meanwhile it was taken down
        /// again at once: whether it may still be on screen.
        Done { up: bool },
        /// Windows refused it.
        Refused,
        /// The account it came for left: it wasn't handed over, or was
        /// refused anyway.
        CalledOff,
    }

    /// Hand `n` to Windows with `icon` (0: the logo) by `show`, noted in
    /// [`BALLOONS`] (Windows reports it on screen before the call returns)
    /// and [`PICTURES`] first. The account (`stale`) is checked as late as
    /// can be before the call and again right after: if it left in between,
    /// the notification comes down again at once (`take_down`). A refused
    /// one is withdrawn, its picture freed.
    fn hand_over(n: &Notification, generation: u64, icon: isize, stale: &dyn Fn() -> bool, show: impl FnOnce() -> bool, take_down: impl FnOnce() -> bool) -> Handed {
        let number = balloons().send(generation, n.target);
        pictures().handing = icon;
        let took = !stale() && show();
        free(pictures().handed(icon, took));
        if !took {
            balloons().withdraw(number);
            return if stale() { Handed::CalledOff } else { Handed::Refused };
        }
        if stale() {
            return Handed::Done { up: !take_down() };
        }
        Handed::Done { up: true }
    }

    /// The waits between tries at taking a notification down: three tries
    /// in about 2 s.
    const TAKE_DOWN_WAITS: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(1500)];

    /// `attempt` until it works, waiting (by `wait`) each of `waits` before
    /// trying again. Whether it worked.
    fn retry(waits: &[Duration], mut attempt: impl FnMut() -> bool, mut wait: impl FnMut(Duration)) -> bool {
        attempt()
            || waits.iter().any(|&w| {
                wait(w);
                attempt()
            })
    }

    /// Take RustCord's notification down (the account left), trying again
    /// a little later when Windows refuses, and free its picture in any
    /// case. Whether it came down.
    fn take_down_now() -> bool {
        let done = retry(&TAKE_DOWN_WAITS, take_down, std::thread::sleep);
        if !done {
            log::warn!("notifications: Windows wouldn't take RustCord's notification down");
        }
        free(pictures().taken_down());
        done
    }

    /// Ask Windows to take RustCord's notification off the screen (an empty
    /// text does that). Whether it did.
    fn take_down() -> bool {
        let h = TRAY_HWND.load(Ordering::Acquire);
        // (The tray is gone, and its notification with it.)
        if h == 0 {
            return true;
        }
        // SAFETY: the tray icon's own window.
        unsafe {
            let mut nid = icon_data(h as HWND);
            nid.uFlags = NIF_INFO;
            Shell_NotifyIconW(NIM_MODIFY, &nid) != 0
        }
    }

    /// Ask Windows to show a notification from the tray icon, with `icon` as
    /// its picture (null: the tray icon's own). Whether it took it.
    unsafe fn balloon(h: HWND, title: &str, text: &str, icon: HICON) -> bool {
        let mut nid = icon_data(h);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_USER | NIIF_NOSOUND;
        if !icon.is_null() {
            nid.hBalloonIcon = icon;
            nid.dwInfoFlags |= NIIF_LARGE_ICON;
        }
        let put = |text: &str, out: &mut [u16]| {
            let max = out.len() - 1;
            for (i, c) in text.encode_utf16().take(max).enumerate() {
                out[i] = c;
            }
        };
        put(title, &mut nid.szInfoTitle);
        // An empty text would remove the notification instead of showing it.
        put(if text.is_empty() { " " } else { text }, &mut nid.szInfo);
        Shell_NotifyIconW(NIM_MODIFY, &nid) != 0
    }

    /// Windows' "Animation effects" (Settings → Accessibility → Visual effects).
    pub fn system_animations() -> bool {
        let mut on: i32 = 1;
        unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as *mut core::ffi::c_void, 0);
        }
        on != 0
    }

    /// A Windows contrast theme is on (Settings → Accessibility → Contrast themes).
    pub fn system_high_contrast() -> bool {
        // HIGHCONTRASTW
        #[repr(C)]
        struct HighContrast {
            size: u32,
            flags: u32,
            scheme: *mut u16,
        }
        let mut hc = HighContrast { size: std::mem::size_of::<HighContrast>() as u32, flags: 0, scheme: std::ptr::null_mut() };
        // SPI_GETHIGHCONTRAST = 0x42, HCF_HIGHCONTRASTON = 1.
        let ok = unsafe { SystemParametersInfoW(0x42, hc.size, &mut hc as *mut HighContrast as *mut core::ffi::c_void, 0) };
        ok != 0 && hc.flags & 1 != 0
    }

    /// Windows' app mode is Light (Settings → Personalisation → Colours).
    pub fn system_light_theme() -> bool {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
        let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("AppsUseLightTheme");
        let mut value: u32 = 0;
        let mut size = 4u32;
        let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut value as *mut u32 as *mut core::ffi::c_void, &mut size) };
        ok == 0 && value != 0
    }

    /// Where `text` is inked when Windows draws it in Segoe UI with greyscale
    /// smoothing: an `n`×`n` grid of coverage (0–255), the ink centred, made
    /// smaller until it is at most 3/4 of `n` wide (Discord's "9+"). Regular
    /// at 16 and 20 px, where Discord's strokes are one pixel; Semibold above.
    unsafe fn text_coverage(text: &str, n: usize) -> Vec<u8> {
        use windows_sys::Win32::Graphics::Gdi::*;
        let mut out = vec![0u8; n * n];
        // Drawn on a grid twice the size, so the ink can be found and centred.
        let s = n * 2;
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = s as i32;
        info.bmiHeader.biHeight = -(s as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if dc.is_null() || dib.is_null() || bits.is_null() {
            if !dib.is_null() {
                DeleteObject(dib);
            }
            if !dc.is_null() {
                DeleteDC(dc);
            }
            return out;
        }
        let old = SelectObject(dc, dib);
        SetBkMode(dc, TRANSPARENT as _);
        SetTextColor(dc, 0x00ff_ffff);
        let face = wide("Segoe UI");
        let chars: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: the DIB section is s×s pixels of 4 bytes, alive until DeleteObject below.
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, s * s * 4);
        let weight = if n < 24 { FW_NORMAL } else { FW_SEMIBOLD };
        let mut em = (n as f32 * 0.66).round() as i32;
        let ink = loop {
            px.fill(0);
            let font = CreateFontW(-em, 0, 0, 0, weight as _, 0, 0, 0, DEFAULT_CHARSET as _, OUT_DEFAULT_PRECIS as _, CLIP_DEFAULT_PRECIS as _, ANTIALIASED_QUALITY as _, DEFAULT_PITCH as _, face.as_ptr());
            let prev = SelectObject(dc, font);
            TextOutW(dc, (n / 4) as i32, (n / 4) as i32, chars.as_ptr(), chars.len() as i32);
            GdiFlush();
            SelectObject(dc, prev);
            DeleteObject(font);
            // White text on black: the green channel is the coverage.
            let (mut x0, mut y0, mut x1, mut y1) = (s, s, 0, 0);
            for y in 0..s {
                for x in 0..s {
                    if px[(y * s + x) * 4 + 1] > 0 {
                        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                    }
                }
            }
            if x1 < x0 {
                break None;
            }
            if (x1 - x0 + 1) * 4 <= n * 3 || em <= 6 {
                break Some((x0, y0, (x1 - x0 + 1).min(n), (y1 - y0 + 1).min(n)));
            }
            em -= 1;
        };
        if let Some((x0, y0, w, h)) = ink {
            let (ox, oy) = ((n - w).div_ceil(2), (n - h).div_ceil(2));
            for y in 0..h {
                for x in 0..w {
                    out[(oy + y) * n + ox + x] = px[((y0 + y) * s + x0 + x) * 4 + 1];
                }
            }
        }
        SelectObject(dc, old);
        DeleteObject(dib);
        DeleteDC(dc);
        out
    }

    /// The badge as Discord's taskbar badge: a coral circle 7/8 of the icon
    /// with the count ("9+" past nine) or a dot in it, drawn at the size the
    /// taskbar shows it (16 px at 100 %), so it isn't shrunk and blurred.
    unsafe fn badge_icon(badge: super::Badge) -> HICON {
        let n = small_icon_size();
        let mut cv = Canvas::new(n);
        let c = n as f32 / 2.0 - 0.5;
        cv.shape(Some([0xf3, 0x5a, 0x5a]), 1.0, circle(c, c, n as f32 * 0.4375));
        match badge {
            super::Badge::Count(k) => {
                let text = if k > 9 { "9+".to_string() } else { k.max(1).to_string() };
                cv.ink(&text_coverage(&text, n), [255, 255, 255]);
            }
            _ => cv.shape(Some([255, 255, 255]), 1.0, circle(c, c, n as f32 * 0.1875)),
        }
        cv.icon()
    }

    /// The notification area's (and the badge's) icon size: 16 px at 100 %.
    fn small_icon_size() -> usize {
        // SAFETY: a plain system metric.
        unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as usize
    }

    /// How far (x, y) is outside a circle; negative inside.
    fn circle(cx: f32, cy: f32, r: f32) -> impl Fn(f32, f32) -> f32 {
        move |x, y| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
    }

    /// A small icon being drawn, in premultiplied BGRA.
    struct Canvas {
        n: usize,
        px: Vec<u8>,
    }

    impl Canvas {
        fn new(n: usize) -> Self {
            Canvas { n, px: vec![0; n * n * 4] }
        }

        /// Lay `color` over pixel (x, y) at opacity `a`.
        fn put(&mut self, x: usize, y: usize, [r, g, b]: [u8; 3], a: f32) {
            let i = (y * self.n + x) * 4;
            let a = a.clamp(0.0, 1.0);
            let old = self.px[i + 3] as f32 / 255.0;
            let out = a + old * (1.0 - a);
            if out <= 0.0 {
                return;
            }
            for (k, c) in [b, g, r].into_iter().enumerate() {
                let prev = self.px[i + k] as f32;
                self.px[i + k] = (c as f32 * a + prev * (1.0 - a)).round() as u8;
            }
            self.px[i + 3] = (out * 255.0).round() as u8;
        }

        /// Paint `color` at `alpha` (or, with None, cut the icon away)
        /// wherever `outside(x, y)`, a shape's distance (negative inside), is
        /// under half a pixel: smooth edges.
        fn shape(&mut self, color: Option<[u8; 3]>, alpha: f32, outside: impl Fn(f32, f32) -> f32) {
            for y in 0..self.n {
                for x in 0..self.n {
                    let a = (0.5 - outside(x as f32, y as f32)).clamp(0.0, 1.0) * alpha;
                    if a <= 0.0 {
                        continue;
                    }
                    match color {
                        Some(c) => self.put(x, y, c, a),
                        None => {
                            let i = (y * self.n + x) * 4;
                            for v in &mut self.px[i..i + 4] {
                                *v = (*v as f32 * (1.0 - a)).round() as u8;
                            }
                        }
                    }
                }
            }
        }

        /// Coverage (0–255 a pixel, row by row) inked in `color`.
        fn ink(&mut self, coverage: &[u8], color: [u8; 3]) {
            for (i, &v) in coverage.iter().enumerate() {
                if v > 0 {
                    self.put(i % self.n, i / self.n, color, v as f32 / 255.0);
                }
            }
        }

        /// The drawing as an icon (the caller destroys it, or keeps it for good).
        unsafe fn icon(&self) -> HICON {
            use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
            let n = self.n as i32;
            let color = CreateBitmap(n, n, 1, 32, self.px.as_ptr() as *const core::ffi::c_void);
            // A 1-bit bitmap's rows are padded to 16 bits.
            let mask_bits = vec![0u8; self.n.div_ceil(16) * 2 * self.n];
            let mask = CreateBitmap(n, n, 1, 1, mask_bits.as_ptr() as *const core::ffi::c_void);
            let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
            let icon = CreateIconIndirect(&info);
            DeleteObject(color as _);
            DeleteObject(mask as _);
            icon
        }
    }

    /// One of Discord's icons from RustCord's icon font (which fills its em
    /// box) at `n` px: coverage 0–255, row by row. Drawn with ab_glyph, as
    /// egui draws that font: Windows' own font loader won't take it.
    fn icon_coverage(glyph: char, n: usize) -> Vec<u8> {
        use ab_glyph::{point, Font, FontRef, PxScale};
        let mut out = vec![0u8; n * n];
        let Ok(font) = FontRef::try_from_slice(crate::style::DISCORD_ICONS) else { return out };
        // Its ascent is the em and its descent 0: the baseline is the bottom.
        let g = font.glyph_id(glyph).with_scale_and_position(PxScale::from(n as f32), point(0.0, n as f32));
        if let Some(outline) = font.outline_glyph(g) {
            let b = outline.px_bounds();
            outline.draw(|x, y, c| {
                let (x, y) = (b.min.x as i64 + x as i64, b.min.y as i64 + y as i64);
                if (0..n as i64).contains(&x) && (0..n as i64).contains(&y) {
                    out[y as usize * n + x as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            });
        }
        out
    }

    /// The exe's icon (rustcord.rc: resource 1) at `n` px.
    unsafe fn exe_icon(n: usize) -> HICON {
        LoadImageW(GetModuleHandleW(std::ptr::null()), 1 as *const u16, IMAGE_ICON, n as i32, n as i32, LR_DEFAULTCOLOR) as HICON
    }

    /// The exe's icon as `n`×`n` straight BGRA, None if it can't be read.
    unsafe fn exe_icon_pixels(n: usize) -> Option<Vec<u8>> {
        use windows_sys::Win32::Graphics::Gdi::{DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
        let icon = exe_icon(n);
        if icon.is_null() {
            return None;
        }
        let mut ii: ICONINFO = std::mem::zeroed();
        let ok = GetIconInfo(icon, &mut ii) != 0;
        DestroyIcon(icon);
        if !ok {
            return None;
        }
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = n as i32;
        info.bmiHeader.biHeight = -(n as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut px = vec![0u8; n * n * 4];
        let dc = GetDC(std::ptr::null_mut());
        let rows = GetDIBits(dc, ii.hbmColor, 0, n as u32, px.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        ReleaseDC(std::ptr::null_mut(), dc);
        DeleteObject(ii.hbmColor as _);
        DeleteObject(ii.hbmMask as _);
        (rows == n as i32).then_some(px)
    }

    /// Discord's red, of its tray's unread dot and slashes.
    const TRAY_RED: [u8; 3] = [0xf0, 0x47, 0x47];

    /// RustCord's tray icon in Discord's other states, drawn at `n` px: its
    /// red dot on RustCord's icon for unread messages, its green circle in a
    /// call (solid while you speak), and its slashed mic and headphones.
    unsafe fn tray_canvas(icon: super::TrayIcon, n: usize) -> Canvas {
        use super::TrayIcon::*;
        let mut cv = Canvas::new(n);
        let f = n as f32;
        let c = f / 2.0 - 0.5;
        match icon {
            Normal | Unread => {
                if let Some(logo) = exe_icon_pixels(n) {
                    for (i, p) in logo.chunks_exact(4).enumerate() {
                        cv.put(i % n, i / n, [p[2], p[1], p[0]], p[3] as f32 / 255.0);
                    }
                }
                if icon == Unread {
                    // Top right, cut out of the icon.
                    let (x, y, r) = (f * 0.78, f * 0.19, f * 0.17);
                    cv.shape(None, 1.0, circle(x, y, r + f * 0.07));
                    cv.shape(Some(TRAY_RED), 1.0, circle(x, y, r));
                }
            }
            Connected | Speaking => {
                let r = f * 0.4375;
                let shine = if icon == Speaking {
                    cv.shape(Some([0x43, 0xb5, 0x81]), 1.0, circle(c, c, r));
                    ([0xb3, 0xe1, 0xcc], 1.0)
                } else {
                    // A dark green ring round a see-through green.
                    let inner = r - f * 0.06;
                    cv.shape(Some([0x2e, 0x7c, 0x58]), 0.95, circle(c, c, r));
                    cv.shape(None, 1.0, circle(c, c, inner));
                    cv.shape(Some([0x44, 0xb4, 0x82]), 0.4, circle(c, c, inner));
                    ([0xca, 0xea, 0xdb], 0.7)
                };
                // The shine: a thin quarter ring, up and to the left.
                let (ring, half) = (f * 0.2, f * 0.025);
                cv.shape(Some(shine.0), shine.1, move |x, y| if x > c + 0.5 || y > c + 0.5 { f32::MAX } else { (((x - c).powi(2) + (y - c).powi(2)).sqrt() - ring).abs() - half });
            }
            Muted | Deafened => {
                // Discord's mic and headphones (RustCord's icon font: icon::MIC, icon::HEADPHONES).
                cv.ink(&icon_coverage(if icon == Muted { '\u{E720}' } else { '\u{E7F6}' }, n), [255, 255, 255]);
                // The slash, top left to bottom right, cut into the icon.
                let (a, b) = (f * 0.1, f * 0.88);
                let along = move |x: f32, y: f32| {
                    let t = (((x - a) + (y - a)) / (2.0 * (b - a))).clamp(0.0, 1.0);
                    let p = a + t * (b - a);
                    ((x - p).powi(2) + (y - p).powi(2)).sqrt()
                };
                let half = f * 0.045;
                cv.shape(None, 1.0, move |x, y| along(x, y) - half - f * 0.06);
                cv.shape(Some(TRAY_RED), 1.0, move |x, y| along(x, y) - half);
            }
        }
        cv
    }

    /// The tray icon for `icon`, made the first time it is shown and kept
    /// (six at most), so a state that flips often costs no drawing.
    fn tray_icon(icon: super::TrayIcon) -> HICON {
        static MADE: [OnceLock<isize>; 6] = [const { OnceLock::new() }; 6];
        *MADE[icon as usize].get_or_init(|| {
            let n = small_icon_size();
            // SAFETY: GDI and resource calls on objects made here; the icon is kept for good.
            unsafe { (if icon == super::TrayIcon::Normal { exe_icon(n) } else { tray_canvas(icon, n).icon() }) as isize }
        }) as HICON
    }

    /// What the tray shows now (the menu reads it when it opens).
    static STATE: Mutex<super::TrayState> = Mutex::new(super::TrayState { call: None, speaking: false, unread: false });

    /// Show `state`: the icon changes only when its picture does.
    pub fn set_tray_state(state: super::TrayState) {
        let Ok(mut current) = STATE.lock() else { return };
        let before = current.icon();
        *current = state;
        drop(current);
        let h = TRAY_HWND.load(Ordering::Acquire);
        if state.icon() == before || h == 0 {
            return;
        }
        // SAFETY: the tray window's own icon, changed in place.
        unsafe {
            let mut nid = icon_data(h as HWND);
            nid.uFlags = NIF_ICON;
            nid.hIcon = tray_icon(state.icon());
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Does the window have a taskbar button now (shown, maybe minimized)?
    /// Not before it's first shown, nor while it's in the tray: a badge set
    /// then is dropped. In the tray the window is still "visible" (minimized
    /// off the screen, see [`to_tray`]) but a tool window, which has no button.
    pub fn has_taskbar_button(hwnd: isize) -> bool {
        // SAFETY: plain queries on RustCord's own window.
        hwnd != 0 && unsafe { IsWindowVisible(hwnd as HWND) != 0 && GetWindowLongW(hwnd as HWND, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as i32 == 0 }
    }

    /// Whether Explorer restarted since this was last asked.
    pub fn taskbar_restarted() -> bool {
        TASKBAR_RESTARTED.swap(false, Ordering::AcqRel)
    }

    /// Flash RustCord's taskbar button, as Discord's window does for a
    /// notification (Chromium's `FlashFrame`): four flashes, then the button
    /// stays highlighted until the window is brought up, when Windows clears it.
    pub fn flash_taskbar(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let info = FLASHWINFO { cbSize: std::mem::size_of::<FLASHWINFO>() as u32, hwnd: hwnd as HWND, dwFlags: FLASHW_TRAY, uCount: 4, dwTimeout: 0 };
        // SAFETY: a filled-in FLASHWINFO naming RustCord's own window.
        unsafe { FlashWindowEx(&info) };
    }

    /// Put the badge on RustCord's taskbar button (call from the UI thread).
    pub fn set_badge(hwnd: isize, badge: super::Badge) {
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
        thread_local! {
            static TASKBAR: Option<ITaskbarList3> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok() };
        }
        TASKBAR.with(|tb| {
            let Some(tb) = tb else { return };
            unsafe {
                let h = windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void);
                if badge == super::Badge::None {
                    let _ = tb.SetOverlayIcon(h, windows::Win32::UI::WindowsAndMessaging::HICON::default(), windows::core::PCWSTR::null());
                    return;
                }
                let icon = badge_icon(badge);
                if icon.is_null() {
                    return;
                }
                let text = wide(crate::i18n::tr("Unread messages"));
                let _ = tb.SetOverlayIcon(h, windows::Win32::UI::WindowsAndMessaging::HICON(icon as *mut core::ffi::c_void), windows::core::PCWSTR(text.as_ptr()));
                DestroyIcon(icon);
            }
        });
    }

    /// Is `hwnd` (or a window it owns, like a menu) the one the user is
    /// using? Windows' own answer; None when there is no foreground window
    /// (switching, the lock screen), when nothing can be said.
    pub fn is_foreground(hwnd: isize) -> Option<bool> {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            Some(fg as isize == hwnd || GetAncestor(fg, GA_ROOTOWNER) as isize == hwnd)
        }
    }

    /// Give `hwnd` the keyboard back if a child window (an embedded player's
    /// WebView2) has it. Only while RustCord is the foreground window.
    pub fn take_keyboard_focus(hwnd: isize) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
        unsafe {
            let f = GetFocus();
            if f as isize != hwnd {
                SetFocus(hwnd as HWND);
            }
        }
    }

    /// "Minimize RustCord to System Tray": the window leaves the taskbar and
    /// Alt+Tab (it becomes a tool window) and is minimized. It isn't hidden:
    /// Windows sends a hidden window no paint messages, and RustCord's frames
    /// run on those, so it would stop handling anything (its connection, the
    /// tray's own menu) until it came back. The taskbar only looks at the
    /// style when a window is shown, hence hiding it for that moment.
    pub fn to_tray(hwnd: isize) {
        // SAFETY: a question about RustCord's own window.
        let maximized = unsafe { IsZoomed(hwnd as HWND) } != 0;
        park(hwnd, maximized);
    }

    /// `to_tray`, for a window that comes back maximized or not.
    fn park(hwnd: isize, maximized: bool) {
        // SAFETY: RustCord's own window; its extended style is put back by
        // `from_tray`.
        unsafe {
            let h = hwnd as HWND;
            let ex = GetWindowLongW(h, GWL_EXSTYLE);
            EX_STYLE.store(ex as isize, Ordering::Relaxed);
            ShowWindow(h, SW_HIDE);
            SetWindowLongW(h, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW as i32) & !(WS_EX_APPWINDOW as i32));
            // Minimized off the screen, where Windows keeps minimized windows
            // that are on the taskbar: one that isn't would otherwise sit as
            // a small bar above the taskbar.
            minimize(h, maximized, true);
        }
    }

    /// Minimize the window without activating anything, coming back
    /// maximized or not; `off_screen`: kept at -32000 while minimized.
    unsafe fn minimize(h: HWND, maximized: bool, off_screen: bool) {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h, &mut wp) == 0 {
            ShowWindow(h, SW_SHOWMINNOACTIVE);
            return;
        }
        wp.showCmd = SW_SHOWMINNOACTIVE as u32;
        wp.flags = if maximized { WPF_RESTORETOMAXIMIZED } else { 0 };
        if off_screen {
            wp.flags |= WPF_SETMINPOSITION;
            wp.ptMinPosition = POINT { x: -32000, y: -32000 };
        }
        SetWindowPlacement(h, &wp);
    }

    /// Take the window off the screen, or put it back, while Windows still
    /// counts it as shown (DWM cloaking): it keeps getting paint messages.
    pub fn cloak(hwnd: isize, on: bool) {
        use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
        if hwnd == 0 {
            return;
        }
        let on = i32::from(on);
        // SAFETY: a BOOL and its size, for RustCord's own window.
        unsafe { DwmSetWindowAttribute(hwnd as HWND, DWMWA_CLOAK as u32, (&on as *const i32).cast(), 4) };
    }

    /// "Start RustCord minimized", once eframe has shown the window (cloaked,
    /// see `RustCord::update`): to the tray, as `to_tray` does, or with no
    /// tray minimized on the taskbar, without activating anything; then
    /// uncloaked where it went. `maximized`: it comes back maximized.
    pub fn start_minimized(hwnd: isize, to_tray: bool, maximized: bool) {
        if hwnd == 0 {
            return;
        }
        if to_tray {
            park(hwnd, maximized);
        } else {
            // SAFETY: RustCord's own window.
            unsafe { minimize(hwnd as HWND, maximized, false) };
        }
        cloak(hwnd, false);
    }

    /// Back from the tray: on the taskbar again, as it was (maximized or not).
    pub fn from_tray(hwnd: isize) {
        unsafe {
            let h = hwnd as HWND;
            ShowWindow(h, SW_HIDE);
            SetWindowLongW(h, GWL_EXSTYLE, EX_STYLE.load(Ordering::Relaxed) as i32);
            ShowWindow(h, SW_RESTORE);
        }
    }

    /// Windows 11 rounds a frameless window's corners only when asked.
    pub fn round_corners(hwnd: isize) {
        use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
        let pref = DWMWCP_ROUND;
        unsafe {
            DwmSetWindowAttribute(hwnd as HWND, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &pref as *const _ as *const core::ffi::c_void, std::mem::size_of_val(&pref) as u32);
        }
    }

    /// The window's taskbar / Alt+Tab (big) and title (small) icons, taken
    /// from the exe's own icon at exactly the sizes Windows asks for: the
    /// one eframe sets is a single 256 px image Windows scales down roughly.
    pub fn set_window_icons(hwnd: isize) {
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            for (kind, cx, cy) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
                let icon = LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, GetSystemMetrics(cx), GetSystemMetrics(cy), LR_DEFAULTCOLOR);
                if !icon.is_null() {
                    SendMessageW(hwnd as HWND, WM_SETICON, kind as WPARAM, icon as LPARAM);
                }
            }
        }
    }

    unsafe fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid
    }

    unsafe fn add_icon(hwnd: HWND) {
        // (Also after Explorer restarts: the state shown before comes back.)
        let icon = STATE.lock().map(|s| s.icon()).unwrap_or(super::TrayIcon::Normal);
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = tray_icon(icon);
        let tip = wide("RustCord");
        for (i, c) in tip.iter().take(nid.szTip.len() - 1).enumerate() {
            nid.szTip[i] = *c;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);
    }

    /// The menu, laid out like Discord's: its name greyed on top, Open, the
    /// call's Mute, Deafen and voice settings while you're in one (greyed and
    /// ticked while a moderator has you muted or deafened), Check For
    /// Updates..., then RustCord's own About, Reset and Restart, and Quit.
    unsafe fn show_menu(hwnd: HWND) {
        use crate::i18n::tr;
        let call = STATE.lock().ok().and_then(|s| s.call);
        let menu = CreatePopupMenu();
        let add = |flags: MENU_ITEM_FLAGS, id: usize, label: &str| {
            // A lone "&" would underline the next letter ("Voice & Video").
            let w = wide(&label.replace('&', "&&"));
            AppendMenuW(menu, flags, id, w.as_ptr());
        };
        let separator = || AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        add(MF_STRING | MF_GRAYED, 0, "RustCord");
        separator();
        add(MF_STRING, ID_OPEN, tr("Open RustCord"));
        if let Some(call) = call {
            separator();
            let ticked = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
            if call.server_muted {
                add(MF_STRING | MF_GRAYED | MF_CHECKED, ID_MUTE, tr("Server Muted"));
            } else {
                add(MF_STRING | ticked(call.muted), ID_MUTE, tr("Mute"));
            }
            if call.server_deafened {
                add(MF_STRING | MF_GRAYED | MF_CHECKED, ID_DEAFEN, tr("Server Deafened"));
            } else {
                add(MF_STRING | ticked(call.deafened), ID_DEAFEN, tr("Deafen"));
            }
            add(MF_STRING, ID_VOICE_SETTINGS, tr("Open Voice & Video Settings"));
        }
        separator();
        add(MF_STRING, ID_UPDATES, tr("Check For Updates..."));
        add(MF_STRING, ID_ABOUT, tr("About"));
        add(MF_STRING, ID_RESET, tr("Reset RustCord"));
        separator();
        add(MF_STRING, ID_RESTART, tr("Restart"));
        add(MF_STRING, ID_QUIT, tr("Quit RustCord"));
        SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // Without this the menu doesn't close when you click elsewhere.
        SetForegroundWindow(hwnd);
        TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_TRAY => {
                match (lparam & 0xffff) as u32 {
                    WM_LBUTTONUP => send(TrayAction::Open),
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
                    // NIN_BALLOONSHOW: one of RustCord's notifications went
                    // on screen.
                    0x0402 => balloons().shown(),
                    // NIN_BALLOONUSERCLICK: one was clicked. Windows doesn't
                    // say which: the one it last reported on screen.
                    0x0405 => {
                        let target = balloons().clicked(generation());
                        send(TrayAction::Notification(target));
                    }
                    // (NIN_BALLOONHIDE and NIN_BALLOONTIMEOUT, it left the
                    // screen: Windows keeps it in its list, where a click
                    // still comes here, so where that goes stays.)
                    _ => {}
                }
                0
            }
            WM_COMMAND => {
                match wparam & 0xffff {
                    ID_OPEN => send(TrayAction::Open),
                    ID_ABOUT => send(TrayAction::About),
                    ID_UPDATES => send(TrayAction::CheckForUpdates),
                    ID_MUTE => send(TrayAction::ToggleMute),
                    ID_DEAFEN => send(TrayAction::ToggleDeafen),
                    ID_VOICE_SETTINGS => send(TrayAction::VoiceSettings),
                    ID_RESET => {
                        let text = wide(crate::i18n::tr("Reset RustCord?\n\nThis logs you out, clears RustCord's cache and resets all of its settings. RustCord restarts afterwards."));
                        let title = wide(crate::i18n::tr("Reset RustCord"));
                        if MessageBoxW(hwnd, text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND) == IDYES {
                            send(TrayAction::Reset);
                        }
                    }
                    ID_RESTART => send(TrayAction::Restart),
                    ID_QUIT => send(TrayAction::Quit),
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                let nid = icon_data(hwnd);
                Shell_NotifyIconW(NIM_DELETE, &nid);
                // (Its notification went with it: so do the pictures, also
                // one being handed to Windows right now.)
                let pictures = pictures().all();
                pictures.into_iter().for_each(free);
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            m if m != 0 && m as isize == QUIT.load(Ordering::Relaxed) => {
                set_quitting();
                send(TrayAction::Quit);
                1
            }
            m if m != 0 && m as isize == SHOW.load(Ordering::Relaxed) => {
                // (A demo, test window or developer build isn't the user's
                // RustCord: the launch starts and replaces it, as before.)
                if QUITTING.load(Ordering::Acquire) || !crate::app::single_instance() {
                    0
                } else {
                    send(TrayAction::Open);
                    1
                }
            }
            // Explorer restarted: the icon has to be added again, and the badge set again.
            m if m != 0 && m as isize == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                add_icon(hwnd);
                TASKBAR_RESTARTED.store(true, Ordering::Release);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Dark context menus, like Discord's: Windows themes a process's popup
    /// menus dark only when it opts in through uxtheme's SetPreferredAppMode
    /// (ordinal 135, Windows 10 1903+; "ForceDark" = 2) and AllowDarkModeForWindow
    /// (133) on the menu's owner; FlushMenuThemes (136) applies it. Only
    /// exported by ordinal, so looked up at run time; older Windows keeps
    /// light menus.
    unsafe fn dark_menus(hwnd: HWND) {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let name = wide("uxtheme.dll");
        let ux = LoadLibraryW(name.as_ptr());
        if ux.is_null() {
            return;
        }
        let ordinal = |n: usize| GetProcAddress(ux, n as *const u8);
        if let Some(f) = ordinal(135) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(2);
        }
        if let Some(f) = ordinal(133) {
            let allow: unsafe extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
            allow(hwnd, 1);
        }
        if let Some(f) = ordinal(136) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }

    unsafe fn run() {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(CLASS);
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let title = wide("RustCord tray");
        let hwnd = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if hwnd.is_null() {
            log::warn!("tray: couldn't create the tray window");
            return;
        }
        TRAY_HWND.store(hwnd as isize, Ordering::Release);
        dark_menus(hwnd);
        let tc = wide("TaskbarCreated");
        TASKBAR_CREATED.store(RegisterWindowMessageW(tc.as_ptr()) as isize, Ordering::Relaxed);
        let quit = wide(QUIT_MESSAGE);
        QUIT.store(RegisterWindowMessageW(quit.as_ptr()) as isize, Ordering::Relaxed);
        let show = wide(SHOW_MESSAGE);
        SHOW.store(RegisterWindowMessageW(show.as_ptr()) as isize, Ordering::Relaxed);
        add_icon(hwnd);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        TRAY_HWND.store(0, Ordering::Release);
    }

    #[cfg(test)]
    mod badge_tests {
        #[test]
        fn tray_icons_are_drawn() {
            use crate::tray::TrayIcon::*;
            for n in [16usize, 24] {
                for glyph in ['\u{E720}', '\u{E7F6}'] {
                    let cov = super::icon_coverage(glyph, n);
                    assert!(cov.iter().filter(|&&v| v > 160).count() > n, "{glyph:?} at {n} px is barely inked");
                }
                for icon in [Unread, Connected, Speaking, Muted, Deafened] {
                    // SAFETY: GDI calls on objects made here; the icon is destroyed again.
                    unsafe {
                        let cv = super::tray_canvas(icon, n);
                        assert!(cv.px.chunks_exact(4).filter(|p| p[3] > 200).count() > n, "{icon:?} at {n} px is nearly empty");
                        let made = cv.icon();
                        assert!(!made.is_null(), "{icon:?} at {n} px");
                        super::DestroyIcon(made);
                    }
                }
            }
        }

        #[test]
        fn an_avatar_fills_a_circle_and_becomes_an_icon() {
            // Wider than tall, so it's cropped, not squeezed.
            let picture = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(200, 100, image::Rgba([10, 120, 240, 255])));
            let n = 64;
            let cv = super::round_picture(&picture, n);
            let at = |x: usize, y: usize| &cv.px[(y * n + x) * 4..][..4];
            // (Premultiplied BGRA.)
            assert_eq!(at(n / 2, n / 2), [240, 120, 10, 255]);
            assert_eq!(at(n / 2, 1), [240, 120, 10, 255]);
            assert_eq!(at(0, 0), [0, 0, 0, 0]);
            assert_eq!(at(n - 1, n - 1), [0, 0, 0, 0]);
            // SAFETY: GDI calls on objects made here; the icon is destroyed again.
            unsafe {
                let icon = cv.icon();
                assert!(!icon.is_null());
                super::DestroyIcon(icon);
            }
        }

        fn note(text: &str, channel: Option<u64>) -> crate::tray::Notification {
            use crate::tray::NotificationTarget;
            use discord::model::Id;
            let target = channel.map(|c| NotificationTarget { account: Some(Id(1)), guild: None, channel: Id(c) });
            crate::tray::Notification { title: "RustCord".into(), text: text.into(), avatar: Some("https://cdn.discordapp.com/embed/avatars/0.png".into()), target }
        }

        fn waiting(generation: u64, n: crate::tray::Notification) -> super::Waiting {
            super::Waiting { generation, asked: std::time::Instant::now(), n }
        }

        fn texts(jobs: &mut super::Jobs) -> Vec<String> {
            std::iter::from_fn(|| jobs.next())
                .map(|job| match job {
                    super::Job::TakeDown => "(take down)".to_string(),
                    super::Job::Show(w) => w.n.text,
                })
                .collect()
        }

        #[test]
        fn every_notification_shows_in_order_and_a_logout_drops_those_waiting() {
            let mut jobs = super::Jobs { waiting: Default::default(), take_down: false };
            // Two messages and a reminder, quicker than their avatars load.
            for text in ["first", "second", "reminder"] {
                jobs.waiting.push_back(waiting(0, note(text, Some(2))));
            }
            assert_eq!(texts(&mut jobs), ["first", "second", "reminder"], "a notification was skipped for a newer one");

            // A logout with two still waiting: they're handed back to be
            // freed, and the one on screen comes down before the next
            // account's first.
            jobs.waiting.push_back(waiting(0, note("old account", Some(2))));
            jobs.waiting.push_back(waiting(0, note("old account too", Some(2))));
            let dropped = jobs.clear();
            assert_eq!(dropped.len(), 2);
            assert!(jobs.waiting.is_empty(), "the old account's notifications are still kept");
            jobs.waiting.push_back(waiting(1, note("new account", Some(3))));
            assert_eq!(texts(&mut jobs), ["(take down)", "new account"]);
        }

        #[test]
        fn a_click_opens_the_notification_windows_reported_on_screen() {
            use crate::tray::NotificationTarget;
            use discord::model::Id;
            let at = |c: u64| Some(NotificationTarget { account: Some(Id(1)), guild: None, channel: Id(c) });
            let mut b = super::Balloons { sent: Default::default(), shown: None, reports: false, next: 0 };

            // Windows never reported one on screen: the newest handed over, once.
            b.send(0, at(1));
            b.send(0, at(2));
            assert_eq!(b.clicked(0), at(2));
            assert_eq!(b.clicked(0), None, "one click opened twice");

            // Two handed over before Windows reports the first, however late
            // that is: the first opens, then the second.
            b.send(0, at(10));
            b.send(0, at(20));
            b.shown();
            assert_eq!(b.clicked(0), at(10), "a click opened a notification that wasn't on screen yet");
            b.shown();
            assert_eq!(b.clicked(0), at(20));
            assert_eq!(b.clicked(0), None, "one click opened twice");

            // One not reported on screen yet isn't opened.
            b.send(0, at(30));
            assert_eq!(b.clicked(0), None, "a click opened a notification Windows hadn't shown");
            b.shown();
            assert_eq!(b.clicked(0), at(30));

            // One that goes nowhere (Settings' test) opens nothing, not the
            // message before it.
            b.send(0, at(40));
            b.shown();
            b.send(0, None);
            b.shown();
            assert_eq!(b.clicked(0), None, "a click on a notification that goes nowhere opened an older one");

            // One Windows refused never counts.
            let refused = b.send(0, at(50));
            b.withdraw(refused);
            b.send(0, at(60));
            b.shown();
            assert_eq!(b.clicked(0), at(60));

            // Past the bound the oldest are forgotten.
            for c in 0..super::Balloons::MAX_SENT as u64 + 2 {
                b.send(0, at(100 + c));
            }
            b.shown();
            assert_eq!(b.clicked(0), at(102));

            // The account left: neither the one on screen nor one on its way
            // opens anything.
            b.clear();
            b.send(0, at(70));
            b.shown();
            assert_eq!(b.clicked(1), None, "a click after a logout opened the old account's channel");
            b.send(1, at(80));
            b.clear();
            assert_eq!((b.sent.len(), b.shown), (0, None), "a logout kept where notifications go");
        }

        #[test]
        fn a_notification_handed_over_as_the_account_leaves_comes_down_at_once() {
            use super::Handed;
            use std::cell::Cell;
            let left = Cell::new(false);
            let stale = || left.get();
            let n = note("hi", Some(2));
            let hand_over = |show: &dyn Fn() -> bool, take_down: &dyn Fn() -> bool| super::hand_over(&n, 0, 0, &stale, show, take_down);
            let never = || -> bool { unreachable!("Windows was asked") };

            // On screen.
            assert_eq!(hand_over(&|| true, &never), Handed::Done { up: true });
            // The account left just before: Windows isn't asked.
            left.set(true);
            assert_eq!(hand_over(&never, &never), Handed::CalledOff);
            // It leaves while Windows is asked: taken down again at once.
            left.set(false);
            let downs = Cell::new(0);
            let took = hand_over(&|| { left.set(true); true }, &|| { downs.set(downs.get() + 1); true });
            assert_eq!((took, downs.get()), (Handed::Done { up: false }, 1), "a notification of an account that left stayed on screen");
            // Windows won't take it down: still counted as up, so the
            // logout's own take-down tries again.
            left.set(false);
            assert_eq!(hand_over(&|| { left.set(true); true }, &|| false), Handed::Done { up: true });
            // Refused: the logo may be tried, but not once the account left.
            left.set(false);
            assert_eq!(hand_over(&|| false, &never), Handed::Refused);
            assert_eq!(hand_over(&|| { left.set(true); false }, &never), Handed::CalledOff);
        }

        #[test]
        fn a_take_down_windows_refuses_is_tried_again_then_given_up() {
            use std::time::Duration;
            let (mut tries, mut waited) = (0, Vec::new());
            assert!(super::retry(&super::TAKE_DOWN_WAITS, || { tries += 1; tries == 3 }, |w| waited.push(w)));
            assert_eq!(tries, 3);
            assert_eq!(waited.iter().sum::<Duration>(), Duration::from_secs(2));
            let (mut tries, mut waits) = (0, 0);
            assert!(!super::retry(&super::TAKE_DOWN_WAITS, || { tries += 1; false }, |_| waits += 1));
            assert_eq!((tries, waits), (3, 2), "a refused take-down wasn't tried again, or never given up");
            assert!(super::retry(&super::TAKE_DOWN_WAITS, || true, |_| panic!("waited after it worked")));
        }

        #[test]
        fn every_picture_is_freed_once_also_when_the_tray_goes_mid_hand_over() {
            let mut p = super::Pictures { shown: 0, handing: 0 };
            // The next one replaces it: the first's picture is freed.
            p.handing = 11;
            assert_eq!(p.handed(11, true), 0);
            p.handing = 12;
            assert_eq!(p.handed(12, true), 11);
            // Refused: freed itself, the one on screen stays.
            p.handing = 13;
            assert_eq!(p.handed(13, false), 13);
            // The tray goes while one is being handed over: both are freed
            // then, and not again when the hand-over ends.
            p.handing = 14;
            assert_eq!(p.all(), [12, 14], "a picture outlived the tray");
            assert_eq!(p.handed(14, true), 0, "a picture was freed twice");
            assert_eq!(p.all(), [0, 0]);
            // Taken down for a logout.
            p.handing = 15;
            p.handed(15, true);
            assert_eq!(p.taken_down(), 15);
            assert_eq!(p.taken_down(), 0);
        }

        /// A small picture, as the CDN sends one.
        fn png() -> std::sync::Arc<[u8]> {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner().into()
        }

        #[test]
        fn a_notification_whose_account_left_while_its_avatar_loaded_is_dropped() {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::time::Instant;
            let left = AtomicBool::new(false);
            let stale = || left.load(Ordering::Relaxed);

            // In time, and the account stays: shown with the avatar.
            let ready = super::prepare(waiting(0, note("hi", Some(2))), &stale, |url: &str, deadline: Instant, _: &dyn Fn() -> bool| {
                assert_eq!(url, "https://cdn.discordapp.com/embed/avatars/0.png");
                assert!(deadline > Instant::now() && deadline <= Instant::now() + super::AVATAR_WAIT);
                Some(png())
            });
            let (n, picture) = ready.expect("the notification was dropped");
            assert_eq!(n.text, "hi");
            assert!(picture.is_some(), "the avatar wasn't drawn");

            // Its time ran out while it loaded: shown with the logo.
            let mut late = waiting(0, note("late", Some(2)));
            late.asked -= super::AVATAR_WAIT;
            let (_, picture) = super::prepare(late, &stale, |_: &str, _: Instant, _: &dyn Fn() -> bool| Some(png())).expect("dropped");
            assert!(picture.is_none(), "the avatar held the notification up past its time");

            // The account logs out while the avatar loads: the load is
            // called off and the notification goes, avatar and all.
            let gone = super::prepare(waiting(0, note("secret", Some(2))), &stale, |_: &str, _: Instant, cancelled: &dyn Fn() -> bool| {
                assert!(!cancelled());
                left.store(true, Ordering::Relaxed);
                assert!(cancelled(), "the avatar's load isn't called off by a logout");
                Some(png())
            });
            assert!(gone.is_none(), "a notification of an account that left would still show");
            // And one waiting is dropped before anything is loaded.
            let never = super::prepare(waiting(0, note("secret", Some(2))), &stale, |_: &str, _: Instant, _: &dyn Fn() -> bool| unreachable!("loaded for an account that left"));
            assert!(never.is_none());
        }

        /// (The one test on the shared notification state: tests run at the
        /// same time.)
        #[test]
        fn a_logout_empties_the_queue_and_where_clicks_go_without_asking_windows() {
            use crate::tray::NotificationTarget;
            use discord::model::Id;
            let before = super::generation();
            super::JOBS.lock().unwrap().waiting.push_back(waiting(before, note("old account", Some(2))));
            super::balloons().send(before, Some(NotificationTarget { account: Some(Id(1)), guild: None, channel: Id(2) }));
            super::balloons().shown();
            super::clear_notifications();
            assert_ne!(super::generation(), before, "work under way for the old account isn't called off");
            let mut jobs = super::JOBS.lock().unwrap();
            assert!(jobs.waiting.is_empty(), "the old account's notifications are still queued");
            assert!(jobs.take_down, "the notification on screen isn't taken down");
            jobs.take_down = false;
            drop(jobs);
            assert_eq!(super::balloons().clicked(super::generation()), None, "a click after a logout would open the old account's channel");
        }

        #[test]
        fn badge_numbers_are_inked_inside_the_circle() {
            for n in [16usize, 24, 32] {
                for text in ["1", "3", "8", "9+"] {
                    // SAFETY: GDI calls on objects the function makes and frees itself.
                    let cov = unsafe { super::text_coverage(text, n) };
                    assert!(cov.iter().any(|&v| v > 160), "{text} at {n} px has no ink");
                    let c = n as f32 / 2.0 - 0.5;
                    for (i, &v) in cov.iter().enumerate() {
                        let d = (((i % n) as f32 - c).powi(2) + ((i / n) as f32 - c).powi(2)).sqrt();
                        assert!(v == 0 || d < n as f32 * 0.4375, "{text} at {n} px inks outside the circle");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CallState, NotificationTarget, TrayIcon, TrayState};
    use discord::model::Id;

    #[test]
    fn a_notification_opens_its_own_channel_for_its_own_account_only() {
        let thread = NotificationTarget { account: Some(Id(1)), guild: Some(Id(10)), channel: Id(100) };
        let known = |c: Id| c == Id(100);
        // The thread itself, not its parent channel.
        assert_eq!(thread.open_in(Some(Id(1)), known), Some((Some(Id(10)), Id(100))));
        // Switched to another account, or logged out: nothing opens there.
        assert_eq!(thread.open_in(Some(Id(2)), known), None);
        assert_eq!(thread.open_in(None, known), None);
        // The channel is gone (left, deleted).
        assert_eq!(thread.open_in(Some(Id(1)), |_| false), None);
        // A DM in the demo (which has no account).
        let dm = NotificationTarget { account: None, guild: None, channel: Id(5) };
        assert_eq!(dm.open_in(None, |c| c == Id(5)), Some((None, Id(5))));
    }

    #[test]
    fn the_tray_icon_follows_discords_order() {
        let call = |muted, deafened, server_muted, server_deafened| Some(CallState { muted, deafened, server_muted, server_deafened });
        let icon = |call, speaking, unread| TrayState { call, speaking, unread }.icon();
        assert_eq!(icon(call(true, true, false, false), true, true), TrayIcon::Deafened);
        assert_eq!(icon(call(false, false, true, true), true, true), TrayIcon::Deafened);
        assert_eq!(icon(call(true, false, false, false), true, true), TrayIcon::Muted);
        assert_eq!(icon(call(false, false, true, false), true, true), TrayIcon::Muted);
        assert_eq!(icon(call(false, false, false, false), true, true), TrayIcon::Speaking);
        assert_eq!(icon(call(false, false, false, false), false, true), TrayIcon::Connected);
        // Out of a call only unread shows.
        assert_eq!(icon(None, false, true), TrayIcon::Unread);
        assert_eq!(icon(None, false, false), TrayIcon::Normal);
    }
}
