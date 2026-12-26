#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accounts;
mod apex;
mod app;
mod app_links;
mod cache;
mod clipboard;
mod i18n;
mod quest_video;
mod registry;
mod rgb;
mod rpc;
mod rtc_regions;
mod soundcloud;
mod saved;
mod sensitive;
mod social_watch;
mod tray;
mod typing_signal;
mod voice_call;
mod voice_message;
mod camera;
mod golive;
mod audio;
mod autostart;
mod backdrop;
mod backend;
mod browser_locale;
mod compress;
mod dates;
mod decompress;
mod demo;
mod diagnostics;
mod discord_fonts;
mod emoji;
mod emoji_data;
mod features;
mod games;
mod login_view;
mod captcha_view;
#[cfg(feature = "memprof")]
mod memprof;
mod embed_view;
#[cfg(target_os = "linux")]
mod video_gl;
mod video_player;
mod net_images;
mod overlay;
mod lottie;
mod palette;
mod paths;
mod presence;
mod shortcodes;
mod spellcheck;
mod highlight;
mod invites;
mod hotkey;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod raise;
#[cfg(target_os = "linux")]
mod shown;
mod markdown;
mod media_copy;
mod store;
mod streamer;
mod style;
mod svg;
mod system_fonts;
mod theme_files;
mod time_query;
mod translate;
mod ui;
mod updater;
mod video;
mod wallpaper_filter;
mod window_frame;
mod window_buttons;
mod window_place;
#[cfg(windows)]
mod window_resize;

const MIN_WINDOW_SIZE: [f32; 2] = [940.0, 560.0];

use eframe::egui;

/// mimalloc hands freed memory back to Windows (the default heap mostly
/// keeps it), so the big burst while loading 100+ servers doesn't stay
/// resident for the rest of the session.
#[cfg(not(feature = "memprof"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(feature = "memprof")]
#[global_allocator]
static GLOBAL: memprof::Prof = memprof::Prof;

/// Window / taskbar icon: the blurple "R" (the .exe gets it from rustcord.rc).
#[cfg(not(target_os = "macos"))]
fn app_icon() -> egui::IconData {
    match image::load_from_memory(include_bytes!("../assets/icon-256.png")) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            egui::IconData { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() }
        }
        Err(_) => egui::IconData::default(),
    }
}

// Keep the bundle's RustCord.icns in the Dock. An empty icon tells eframe
// to leave it alone, while omitting the icon installs eframe's default.
#[cfg(target_os = "macos")]
fn app_icon() -> egui::IconData {
    egui::IconData::default()
}

fn main() -> eframe::Result<()> {
    // Before anything (the log, the saved accounts) is written there.
    cache::make_folders_private();
    #[cfg(target_os = "linux")]
    linux::prefer_x11();
    #[cfg(target_os = "linux")]
    shown::take_click();
    // The uninstaller's "delete my saved login": end every saved session at
    // Discord and forget it, with no window.
    if std::env::args().any(|a| a == "--logout-all") {
        accounts::log_out_all();
        return Ok(());
    }
    // Launched again while RustCord runs (a pinned taskbar shortcut while
    // it sits in the tray, or during a call): the running one shows its
    // window and this launch ends, as Discord does, before it starts a log
    // of its own over the running one's (#343). A restart, an update, sign-in
    // or a demo, test window or developer build replaces it or runs beside
    // it as before (see `app::single_instance` and
    // `diagnostics::close_other_instances`).
    #[cfg(windows)]
    if app::single_instance()
        && !std::env::args().any(|a| a == app::REPLACE_RUNNING)
        && !autostart::started_minimized()
        && tray::ask_other_to_show()
    {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if app::single_instance()
        && !std::env::args().any(|a| a == app::REPLACE_RUNNING)
        && !autostart::started_minimized()
        && linux::ask_other_to_show()
    {
        return Ok(());
    }
    diagnostics::tune_allocator();
    diagnostics::init();
    #[cfg(target_os = "linux")]
    linux::init();
    diagnostics::close_other_instances();
    diagnostics::idle::start();
    i18n::init();
    let demo = std::env::args().any(|a| a == "--demo");
    // The network thread and the saved login's session start now, while the
    // window, its GPU context and the fonts are being set up.
    let backend = backend::Backend::spawn(demo);
    let launch = app::Launch::begin(&backend, demo);

    let viewport = egui::ViewportBuilder::default()
        .with_title(if demo { "RustCord (demo)" } else { "RustCord" })
        // Linux: matches rustcord.desktop, so the dock shows RustCord's icon.
        .with_app_id("rustcord")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size(MIN_WINDOW_SIZE)
        .with_icon(app_icon())
        // Started at sign-in with "Start RustCord minimized": shown without
        // taking the focus, on its way to the tray (see `RustCord::update`).
        .with_active(!autostart::started_minimized());
    // Discord's desktop app draws its own title bar. On macOS it keeps the
    // window's traffic lights, over the left end of that bar. On Windows it
    // can be Windows' own instead (see window_frame.rs).
    #[cfg(not(target_os = "macos"))]
    let viewport = viewport.with_decorations(cfg!(windows) && features::windows_title_bar(paths::config_dir().as_deref()));
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    // (Windows' can turn see-through at any time, see backdrop.rs.)
    #[cfg(not(windows))]
    let viewport = {
        let clear = features::window_transparency_on(paths::config_dir().as_deref());
        backdrop::MADE_TRANSPARENT.store(clear, std::sync::atomic::Ordering::Relaxed);
        viewport.with_transparent(clear)
    };
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    // Dev aid: RUSTCORD_DEV_DISPLAY_HZ=200 paces frames as on a 200 Hz
    // screen, whatever screen the (test) window is on.
    if let Some(hz) = diagnostics::dev_var("RUSTCORD_DEV_DISPLAY_HZ").ok().and_then(|v| v.parse().ok()) {
        eframe::DISPLAY_HZ.store(hz, std::sync::atomic::Ordering::Relaxed);
    }
    // Dev aid: RUSTCORD_DEV_CPU_SHAPES=1 builds every shape's edges on the CPU,
    // as egui does, for comparing looks and speed with the GPU's.
    if diagnostics::dev_var_os("RUSTCORD_DEV_CPU_SHAPES").is_some() {
        eframe::egui_glow::painter::CPU_SHAPES.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    let result = eframe::run_native(
        "RustCord",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "linux")]
            {
                linux::keep_x_errors_apart(cc);
                raise::window_opened(cc);
                linux::wake_on_quit_request(&cc.egui_ctx);
            }
            #[cfg(target_os = "macos")]
            tray::add_edit_menu();
            Ok(Box::new(app::RustCord::new(cc, demo, backend, launch)))
        }),
    );
    // No icon left behind in the notification area.
    tray::remove();
    match &result {
        Ok(()) => log::info!("RustCord exited normally (window closed)"),
        Err(e) => log::error!("RustCord exited with an error: {e}"),
    }
    result
}
