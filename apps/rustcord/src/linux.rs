//! What RustCord needs on Linux that Windows does by itself.
//!
//! The embedded web pages (Discord's login page, captchas, media players) are
//! WebKitGTK views. wry places them inside RustCord's window through X11, so
//! RustCord runs as an X11 window (XWayland on a Wayland desktop), and GTK has
//! to be started on the UI thread and given its events every frame.

use crate::shown::Clicked;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static GTK_READY: AtomicBool = AtomicBool::new(false);

static FORCED_X11: AtomicBool = AtomicBool::new(false);

/// The variables `prefer_x11` changed, with the values they had before (`None`:
/// not set). The programs RustCord starts get these back: a browser opened
/// from a link would otherwise inherit GDK_BACKEND=x11 and no WAYLAND_DISPLAY,
/// and run under XWayland too.
static DESKTOP_ENV: OnceLock<Vec<(&'static str, Option<OsString>)>> = OnceLock::new();

pub fn wayland_display() -> Option<OsString> {
    DESKTOP_ENV.get()?.iter().find(|(name, _)| *name == "WAYLAND_DISPLAY")
        .and_then(|(_, value)| value.clone()).or_else(|| std::env::var_os("WAYLAND_DISPLAY"))
}

/// First thing in `main`, before any other thread exists (changing the
/// environment isn't safe once one does): winit and GTK pick Wayland when they
/// can, and the child web views need X11.
pub fn prefer_x11() {
    let mut changed = Vec::new();
    // WebKitGTK's DMA-BUF renderer fails inside an X11 window on some setups
    // (NVIDIA under XWayland: GLXBadWindow as the login page opens, issue
    // #15); its older renderer draws the pages fine. A value the person set
    // themselves is kept.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        changed.push(("WEBKIT_DISABLE_DMABUF_RENDERER", None));
    }
    if let (Some(wayland), Some(_)) = (std::env::var_os("WAYLAND_DISPLAY"), std::env::var_os("DISPLAY")) {
        changed.push(("WAYLAND_DISPLAY", Some(wayland)));
        changed.push(("GDK_BACKEND", std::env::var_os("GDK_BACKEND")));
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::set_var("GDK_BACKEND", "x11");
        FORCED_X11.store(true, Ordering::Relaxed);
    }
    let _ = DESKTOP_ENV.set(changed);
}

/// A command for another program, or for a fresh RustCord, with the
/// environment RustCord was started with instead of the X11 one `prefer_x11`
/// made for its own window. (A fresh RustCord started with that one would find
/// nothing to record, and its links would open under XWayland again.)
pub fn desktop_command(program: impl AsRef<OsStr>) -> std::process::Command {
    with_env(std::process::Command::new(program), DESKTOP_ENV.get().map(Vec::as_slice).unwrap_or_default())
}

fn with_env(mut cmd: std::process::Command, env: &[(&str, Option<OsString>)]) -> std::process::Command {
    for (name, value) in env {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
    cmd
}

/// Before the window exists, on the UI thread: start GTK. Without it (no
/// display, libraries missing) everything but the embedded pages still works.
pub fn init() {
    if FORCED_X11.load(Ordering::Relaxed) {
        log::info!("linux: running as an X11 window (XWayland), for the embedded web pages");
    }
    match gtk::init() {
        Ok(()) => GTK_READY.store(true, Ordering::Relaxed),
        Err(e) => log::warn!("linux: GTK didn't start ({e}); Discord's login page and web players are unavailable"),
    }
}

/// As the window opens: X errors on any connection but the window's own are
/// left to GTK (the embedded web pages talk to X through a connection of
/// their own). Xlib has a single error handler for the whole process, winit's,
/// and winit keeps the last error it sees for its own next check; a stray
/// error from WebKitGTK as the login page opened (GLXBadWindow under
/// XWayland) made winit panic with "Failed to focus input context".
pub fn keep_x_errors_apart(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    let Ok(handle) = cc.display_handle() else { return };
    let RawDisplayHandle::Xlib(xlib) = handle.as_raw() else { return };
    let Some(display) = xlib.display else { return };
    // (As a number: the hook must be Send, and only compares it.)
    let window_display = display.as_ptr() as usize;
    static LOGGED: AtomicBool = AtomicBool::new(false);
    winit::platform::x11::register_xlib_error_hook(Box::new(move |display, _event| {
        let others = display as usize != window_display;
        if others && !LOGGED.swap(true, Ordering::Relaxed) {
            log::info!("linux: an X error on the web pages' connection was left to GTK");
        }
        others
    }));
}

/// `Err` with a message for the person when web pages can't be shown.
pub fn web_pages_available() -> Result<(), String> {
    if GTK_READY.load(Ordering::Relaxed) {
        Ok(())
    } else {
        Err(crate::i18n::tr("Web pages need GTK and WebKitGTK (webkit2gtk 4.1), which couldn't be started.").into())
    }
}

/// Each frame: hand GTK its pending events. While a web page is open the
/// window keeps drawing (about 60 times a second) so the page stays live.
pub fn pump(ctx: &eframe::egui::Context, web_page_open: bool) {
    if !GTK_READY.load(Ordering::Relaxed) {
        return;
    }
    while gtk::events_pending() {
        gtk::main_iteration_do(false);
    }
    if web_page_open {
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

/// Open a folder in the file manager.
pub fn open_folder(dir: &std::path::Path) {
    let _ = desktop_command("xdg-open").arg(dir).spawn();
}

/// Open a web link in the person's browser. `false` when xdg-open couldn't be
/// started, so the caller can fall back to egui's opener.
pub fn open_url(url: &str) -> bool {
    match desktop_command("xdg-open").arg(url).spawn() {
        Ok(_) => true,
        Err(e) => {
            log::warn!("linux: xdg-open couldn't be started ({e})");
            false
        }
    }
}

/// Another launch asked this RustCord to quit (see `replace_running`).
static QUIT_ASKED: AtomicBool = AtomicBool::new(false);
static SHOW_ASKED: AtomicBool = AtomicBool::new(false);

/// The UI to wake when one does: the window may be hidden in the tray.
static UI: OnceLock<eframe::egui::Context> = OnceLock::new();

/// What a launch sends the RustCord already running.
const QUIT: &[u8] = b"quit\n";
const SHOW: &[u8] = b"show\n";

/// Ask a compatible running instance to restore its window.
pub fn ask_other_to_show() -> bool {
    let uid = unsafe { libc::getuid() };
    let Ok(name) = SocketAddr::from_abstract_name(format!("rustcord-{uid}")) else { return false };
    ask_to_show(&name, uid, Duration::from_secs(3), &crate::shown::started_for())
}

/// What follows `SHOW`: the notification this launch was started for and its
/// activation token, a word each (`-`: none). Listeners before this one read
/// `SHOW` alone.
fn click_line(click: &Clicked) -> String {
    let id = click.id.map_or("-".to_owned(), |id| id.to_string());
    let token = click.token.as_deref().filter(|t| !t.contains(char::is_whitespace)).unwrap_or("-");
    format!("{id} {token}\n")
}

fn read_click(stream: &UnixStream) -> Clicked {
    let mut line = String::new();
    let _ = BufReader::new(stream.take(4096)).read_line(&mut line);
    let mut words = line.split_whitespace();
    let id = words.next().and_then(|id| id.parse().ok());
    Clicked { id, token: words.next().filter(|t| *t != "-").map(str::to_owned) }
}

fn ask_to_show(name: &SocketAddr, uid: u32, timeout: Duration, click: &Clicked) -> bool {
    let Ok(mut stream) = UnixStream::connect_addr(name) else { return false };
    // Abstract names are global. Only this user's instance can take over.
    if peer_uid(&stream) != Some(uid) {
        return false;
    }
    // The word never arrived: start this launch, which replaces the old one.
    if stream.set_read_timeout(Some(timeout)).is_err() || stream.write_all(&[SHOW, click_line(click).as_bytes()].concat()).is_err() {
        return false;
    }
    let mut reply = [0; 2];
    match stream.read_exact(&mut reply) {
        Ok(()) => reply == *b"ok",
        // Older versions read the word and close without replying. A busy
        // listener may still handle it later, so never replace on timeout.
        Err(e) => !matches!(e.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset),
    }
}

/// Replace an older instance when explicitly restarting or when it cannot
/// restore its window, then listen for quit and show requests.
pub fn replace_running() {
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    // An abstract socket: it exists only while its process runs, so nothing
    // is left behind after a crash.
    let Ok(name) = SocketAddr::from_abstract_name(format!("rustcord-{uid}")) else { return };
    let asked = ask_to_quit(&name);
    if asked {
        log::info!("asked the RustCord already running to close");
    }
    let mut listener = take(&name, if asked { Duration::from_secs(3) } else { Duration::ZERO });
    // Any left: versions before 0.4.45 don't listen, or one didn't close in
    // time. Closed the way a plain `kill` does.
    let older = other_rustcords(uid);
    for &pid in &older {
        log::info!("closing the older RustCord (process {pid})");
        // SAFETY: a plain system call with a process id and a signal number.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    if listener.is_err() && !older.is_empty() {
        listener = take(&name, Duration::from_millis(1500));
    }
    let listener = match listener {
        Ok(listener) => listener,
        Err(e) => {
            log::warn!("linux: another launch won't be able to close this RustCord ({e})");
            return;
        }
    };
    let can_show = crate::app::single_instance();
    let spawned = std::thread::Builder::new().name("rustcord-instance".into()).spawn(move || loop {
        let Some(click) = wait_for_request(&listener, uid, can_show) else {
            log::info!("RustCord was launched again: closing this one");
            QUIT_ASKED.store(true, Ordering::Relaxed);
            if let Some(ui) = UI.get() {
                wake(ui);
            }
            continue;
        };
        log::info!("RustCord was launched again: showing the running window");
        // A click on a notification shows the window itself.
        match click.id {
            Some(_) => crate::tray::clicked_elsewhere(&click),
            None => {
                SHOW_ASKED.store(true, Ordering::Relaxed);
                crate::raise::raise(click.token.as_deref().unwrap_or_default());
            }
        }
        if let Some(ui) = UI.get() {
            wake(ui);
        }
    });
    if let Err(e) = spawned {
        log::warn!("linux: another launch won't be able to close this RustCord ({e})");
    }
}

/// As the window opens: the UI to wake when another launch asks this
/// RustCord to quit.
pub fn wake_on_quit_request(ui: &eframe::egui::Context) {
    let _ = UI.set(ui.clone());
}

/// Run the UI now, also when nobody sees the window (it is slow then).
pub fn wake(ui: &eframe::egui::Context) {
    eframe::hurry();
    ui.request_repaint();
}

/// Each frame: whether another launch asked this RustCord to quit (`true`
/// once per request).
pub fn quit_asked() -> bool {
    QUIT_ASKED.swap(false, Ordering::Relaxed)
}

pub fn show_asked() -> bool {
    SHOW_ASKED.swap(false, Ordering::Relaxed)
}

/// Ask the RustCord listening on `name` to quit. `false` when none is.
fn ask_to_quit(name: &SocketAddr) -> bool {
    let Ok(mut running) = UnixStream::connect_addr(name) else { return false };
    // SAFETY: getuid has no preconditions.
    peer_uid(&running) == Some(unsafe { libc::getuid() }) && running.write_all(QUIT).is_ok()
}

/// Listen on `name` once it's free, waiting up to `wait` for the RustCord
/// holding it to exit.
fn take(name: &SocketAddr, wait: Duration) -> std::io::Result<UnixListener> {
    let deadline = Instant::now() + wait;
    loop {
        match UnixListener::bind_addr(name) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            taken => return taken,
        }
    }
}

/// Wait for a quit (`None`) or show request from this user; ignore other users.
fn wait_for_request(listener: &UnixListener, uid: u32, can_show: bool) -> Option<Clicked> {
    loop {
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) => {
                log::warn!("linux: the launch socket failed ({e})");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if peer_uid(&stream) != Some(uid) {
            continue;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let mut word = [0; QUIT.len()];
        if stream.read_exact(&mut word).is_ok() {
            if word[..] == *QUIT { return None; }
            if word[..] == *SHOW && can_show {
                // A slow launch may have stopped waiting for the acknowledgement.
                let click = read_click(&stream);
                let _ = stream.write_all(b"ok");
                return Some(click);
            }
        }
    }
}

/// The user id of the process at the other end.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel writes at most `len` bytes into `cred`, which is
    // that size.
    let got = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, std::ptr::addr_of_mut!(cred).cast(), &mut len)
    };
    (got == 0).then_some(cred.uid)
}

/// Other RustCords of this user's that are running, by process id. (A
/// program's process name is its file name, "rustcord".)
fn other_rustcords(uid: u32) -> Vec<i32> {
    let me = std::process::id();
    let Ok(processes) = std::fs::read_dir("/proc") else { return Vec::new() };
    processes
        .flatten()
        .filter_map(|p| p.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me)
        .filter(|pid| std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == uid))
        .filter(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|name| name.trim_end() == "rustcord"))
        .filter_map(|pid| i32::try_from(pid).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_requires_the_same_user_and_preserves_a_slow_instance() {
        let name = SocketAddr::from_abstract_name(format!("rustcord-show-{}", std::process::id())).unwrap();
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        let wait = Duration::from_secs(2);
        let click = Clicked { id: Some(12), token: Some("a-token".into()) };
        assert!(!ask_to_show(&name, uid, wait, &click));
        let listener = take(&name, Duration::ZERO).unwrap();
        assert!(!ask_to_show(&name, uid.wrapping_add(1), wait, &click));
        let (mut foreign, _) = listener.accept().unwrap();
        assert_eq!(foreign.read(&mut [0]).unwrap(), 0);
        // Leave the request queued until after the client times out.
        assert!(ask_to_show(&name, uid, Duration::from_millis(20), &click));
        assert_eq!(wait_for_request(&listener, uid, true).as_ref(), Some(&click));
        let sent = click.clone();
        let server = std::thread::spawn(move || {
            let click = sent;
            assert_eq!(wait_for_request(&listener, uid, true).as_ref(), Some(&click));
            let (mut old, _) = listener.accept().unwrap();
            let mut word = [0; SHOW.len()];
            old.read_exact(&mut word).unwrap();
            assert_eq!(&word[..], SHOW);
        });
        assert!(ask_to_show(&name, uid, wait, &click));
        assert!(!ask_to_show(&name, uid, wait, &click));
        server.join().unwrap();
    }

    #[test]
    fn a_launch_asks_the_running_one_to_quit_and_takes_over() {
        let name = SocketAddr::from_abstract_name(format!("rustcord-test-{}", std::process::id())).unwrap();
        // SAFETY: as in `replace_running`.
        let uid = unsafe { libc::getuid() };
        // Nothing running yet.
        assert!(!ask_to_quit(&name));
        let running = take(&name, Duration::ZERO).unwrap();
        // The name is held while it runs.
        assert!(take(&name, Duration::from_millis(100)).is_err());
        let answered = std::thread::spawn(move || {
            assert!(wait_for_request(&running, uid, true).is_none());
            // Exiting lets go of the name.
            drop(running);
        });
        // Anything but the request is ignored.
        let mut other = UnixStream::connect_addr(&name).unwrap();
        other.write_all(b"hello").unwrap();
        drop(other);
        assert!(ask_to_quit(&name));
        answered.join().unwrap();
        // The new launch then takes the name.
        assert!(take(&name, Duration::from_secs(3)).is_ok());
    }

    #[test]
    fn programs_rustcord_starts_get_the_desktop_environment_back() {
        // What `prefer_x11` records on a Wayland desktop where the person had
        // set GDK_BACKEND themselves but not WEBKIT_DISABLE_DMABUF_RENDERER.
        let env = [
            ("WEBKIT_DISABLE_DMABUF_RENDERER", None),
            ("WAYLAND_DISPLAY", Some(OsString::from("wayland-1"))),
            ("GDK_BACKEND", Some(OsString::from("wayland,x11"))),
        ];
        let cmd = with_env(std::process::Command::new("xdg-open"), &env);
        let got: Vec<_> = cmd.get_envs().collect();
        assert!(got.contains(&(OsStr::new("WAYLAND_DISPLAY"), Some(OsStr::new("wayland-1")))));
        assert!(got.contains(&(OsStr::new("GDK_BACKEND"), Some(OsStr::new("wayland,x11")))));
        // Set by RustCord, so taken away again.
        assert!(got.contains(&(OsStr::new("WEBKIT_DISABLE_DMABUF_RENDERER"), None)));

        // Unset before: removed rather than left as x11.
        let cmd = with_env(std::process::Command::new("xdg-open"), &[("GDK_BACKEND", None)]);
        let got: Vec<_> = cmd.get_envs().collect();
        assert_eq!(got.len(), 1);
        assert!(got.contains(&(OsStr::new("GDK_BACKEND"), None)));
    }

    #[test]
    fn this_process_is_never_an_older_rustcord() {
        // SAFETY: as in `replace_running`.
        let uid = unsafe { libc::getuid() };
        let me = i32::try_from(std::process::id()).unwrap();
        assert!(!other_rustcords(uid).contains(&me));
    }
}
