//! Automatic updates, for an installed RustCord:
//! - **Windows:** installed with RustCordSetup (the uninstaller is beside the
//!   program). The new version's installer runs silently; it moves the
//!   running program aside, as `rustcord.old`.
//! - **Linux:** installed with the release download's `install.sh`, which
//!   records where it put the program. The new program from the release's
//!   `.tar.gz` is renamed over it (the running one carries on from the old
//!   file). Copies from a package manager, such as the AUR's, have no record
//!   and are left to it.
//! - **macOS:** RustCord.app in a folder RustCord may write to, such as
//!   Applications (not the disk image itself). The new RustCord.app is copied
//!   out of the release's `.dmg` beside it and swapped in; the old one is
//!   kept as `.RustCord-old.app` until the next start.
//!
//! A minute after it starts, and every six hours after that, RustCord asks
//! GitHub for its latest release. A newer version's download (the Windows
//! installer, the Linux .tar.gz or the macOS .dmg) is checked against the
//! SHA-256 and the signature published beside it (made with RustCord's
//! update key, which isn't on GitHub, see [`UPDATE_KEY`]) and installed for
//! the next start, and the title bar shows Discord's green "Update Ready!"
//! button, which restarts into it.
//!
//! Whether it does this is one switch in Settings → About (on unless turned
//! off): on Windows the registry value `HKCU\Software\RustCord\AutoUpdate`
//! (0 = off), also set on the installer's last page; elsewhere the file
//! `auto-update` in the config folder ("0" = off). "Check for Updates" works
//! either way, and asks before it downloads what it found.
//!
//! Betas (GitHub pre-releases, such as 0.4.50-beta.1) aren't GitHub's latest
//! release, so nobody gets one unless "Get beta updates" is switched on in
//! Settings → About (the file `beta-updates` in the config folder, "1" = on):
//! then RustCord reads the whole list of releases and takes the newest
//! version in it, beta or not. A beta gives way to the full release it led
//! up to either way (0.4.50 is newer than 0.4.50-beta.1).
//!
//! A release build that wasn't installed doesn't update itself. It can only
//! say when a new version is out (the same green button, which opens the
//! release page), and only once "Check for new versions" is switched on in
//! Settings → About: the file `update-notice` in the config folder ("1" =
//! on, off unless switched on). Until then it never contacts GitHub.
//! Development builds never check.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The latest published (not draft, not pre-release) release.
const LATEST: &str = "https://api.github.com/repos/VRonGitHub/RustCord/releases/latest";
/// The newest published releases, betas included (for "Get beta updates").
const RECENT: &str = "https://api.github.com/repos/VRonGitHub/RustCord/releases?per_page=20";
/// The public page that redirects to the latest release's tag: read when the
/// API's allowance (60 an hour per address without a login) is used up (#275),
/// and opened by the green button of a copy that doesn't update itself.
pub const LATEST_PAGE: &str = "https://github.com/VRonGitHub/RustCord/releases/latest";
/// Where downloads come from (nothing else is installed).
const DOWNLOADS: &str = "https://github.com/VRonGitHub/RustCord/releases/download/";
pub const RELEASES_PAGE: &str = "https://github.com/VRonGitHub/RustCord/releases";
/// RustCord's GitHub page (Settings → About → GitHub).
pub const REPO_PAGE: &str = "https://github.com/VRonGitHub/RustCord";
/// The public half of RustCord's update key. A download is installed only
/// with a `.sig` made with its secret half (`rustcord-sign` in apps/setup, run
/// on the maintainer's PC by build-installer.cmd for the Windows installer and
/// by sign-release-downloads.ps1 for the Linux and macOS downloads): publishing
/// a release on GitHub, the account's or a stolen login's, isn't enough to put
/// code on every installed RustCord.
const UPDATE_KEY: [u8; 32] = [
    0xcf, 0x95, 0x49, 0x8b, 0x3f, 0xfe, 0xd4, 0xcd, 0x28, 0xdc, 0x07, 0x77, 0x41, 0x33, 0x30, 0x14,
    0x65, 0x5a, 0xf6, 0x0b, 0xa2, 0x92, 0x9f, 0x45, 0x5a, 0x8c, 0x26, 0x12, 0x45, 0xe9, 0xf0, 0x5a,
];
const FIRST_CHECK: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(6 * 3600);
#[cfg(windows)]
const EXE: &str = "rustcord.exe";
#[cfg(windows)]
const UNINSTALLER: &str = "rustcord-uninstall.exe";

#[derive(Clone, PartialEq)]
pub enum Status {
    /// Not checked yet.
    Idle,
    Checking,
    /// Nothing newer, as of then.
    UpToDate(chrono::DateTime<chrono::Local>),
    Downloading { version: String, done: u64, total: u64 },
    Installing(String),
    /// Installed: RustCord starts as this version from now on.
    Ready(String),
    /// Out, for a copy that doesn't update itself: it's on the release page.
    Available(String),
    /// Out, found by "Check for Updates": downloaded once you say so.
    Found(String),
    Failed(String),
}

impl Status {
    /// Checking, downloading or installing.
    pub fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading { .. } | Self::Installing(_))
    }
}

/// What the checking thread is asked for.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    /// Is there a newer version? (An installed copy then asks you, see
    /// [`Status::Found`].)
    Look,
    /// Install it if there is.
    Install,
}

pub struct Updater {
    status: Arc<Mutex<Status>>,
    enabled: bool,
    /// "Get beta updates".
    beta: bool,
    check_now: Sender<Ask>,
    /// None for a copy that wasn't installed: it only says when a new
    /// version is out.
    install: Option<Install>,
    /// What the checking thread starts with, until it runs (see `spawn`).
    unstarted: Option<(Receiver<Ask>, eframe::egui::Context, String, Duration)>,
}

impl Updater {
    /// Start checking in the background (see the module's notes). None for
    /// a development build that wasn't installed.
    pub fn start(ctx: &eframe::egui::Context) -> Option<Self> {
        // Dev aid (`RUSTCORD_DEV_UPDATE_FROM=<version>`): a development build
        // acts as the installed copy at that version, checking right away,
        // so an update can be tried from start to end. On Windows it goes to
        // the real install, in %LOCALAPPDATA%\Programs\RustCord; elsewhere
        // the build itself has to be installed.
        let pretend = crate::diagnostics::dev_var("RUSTCORD_DEV_UPDATE_FROM").ok();
        let install = Install::find(pretend.is_some());
        if install.is_none() && cfg!(debug_assertions) {
            return None;
        }
        let first = if pretend.is_some() { Duration::from_secs(5) } else { FIRST_CHECK };
        let version = pretend.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        let (check_now, wake) = std::sync::mpsc::channel();
        let enabled = switched_on(install.is_some());
        let mut updater = Self { status: Arc::new(Mutex::new(Status::Idle)), enabled, beta: betas_on(), check_now, install, unstarted: Some((wake, ctx.clone(), version, first)) };
        // A copy that only looks starts nothing until that's switched on.
        if updater.install.is_some() || enabled {
            updater.spawn();
        }
        Some(updater)
    }

    /// Start the checking thread (once).
    fn spawn(&mut self) {
        let Some((wake, ctx, version, first)) = self.unstarted.take() else { return };
        let (shared, place) = (self.status.clone(), self.install.clone());
        if let Err(e) = std::thread::Builder::new().name("updater".into()).spawn(move || run(&shared, &wake, &ctx, place.as_ref(), version, first)) {
            log::warn!("updater: couldn't start ({e})");
        }
    }

    /// Whether new versions install themselves (an installed copy), or are
    /// only announced.
    pub fn installs(&self) -> bool {
        self.install.is_some()
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or(Status::Idle)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turn automatic updates (or, for a copy that wasn't installed, "Check
    /// for new versions") on or off. Turning them on checks right away.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if self.install.is_some() {
            set_enabled(on);
            log::info!("updater: automatic updates turned {}", if on { "on" } else { "off" });
        } else {
            set_notice(on);
            log::info!("updater: looking for new versions turned {}", if on { "on" } else { "off" });
        }
        if on {
            self.spawn();
            if !self.status().busy() {
                let _ = self.check_now.send(Ask::Install);
            }
        }
    }

    pub fn beta(&self) -> bool {
        self.beta
    }

    /// Turn "Get beta updates" on or off. Turning it on looks right away
    /// (where this copy looks at all). Off, a beta already installed stays
    /// until the next full release.
    pub fn set_beta(&mut self, on: bool) {
        self.beta = on;
        write_switch(beta_file(), on);
        log::info!("updater: beta updates turned {}", if on { "on" } else { "off" });
        if on {
            self.ask(if self.enabled { Ask::Install } else { Ask::Look });
        }
    }

    /// "Check for Updates": what it finds is installed once you say so
    /// ([`Self::found`]). A copy that only looks doesn't, while that's
    /// switched off.
    pub fn check_now(&self) {
        self.ask(Ask::Look);
    }

    /// Download and install the version "Check for Updates" found.
    pub fn install_found(&self) {
        self.ask(Ask::Install);
    }

    fn ask(&self, what: Ask) {
        if (self.install.is_some() || self.enabled) && !self.status().busy() {
            let _ = self.check_now.send(what);
        }
    }

    /// The version "Check for Updates" found, waiting for your answer.
    pub fn found(&self) -> Option<String> {
        match &*self.status.lock().ok()? {
            Status::Found(version) => Some(version.clone()),
            _ => None,
        }
    }

    /// The title bar's button: Some(true) when an update is ready (or, for a
    /// copy that doesn't update itself, out), Some(false) while one is
    /// being fetched.
    pub fn title_bar_button(&self) -> Option<bool> {
        match &*self.status.lock().ok()? {
            Status::Ready(_) | Status::Available(_) => Some(true),
            Status::Downloading { .. } | Status::Installing(_) => Some(false),
            _ => None,
        }
    }

    /// The installed program (the new version, once one is ready).
    pub fn exe(&self) -> Option<PathBuf> {
        self.install.as_ref().map(Install::exe)
    }
}

/// The program RustCordSetup installed, when this copy is it (whatever the
/// update switch says). Only such a copy may put itself among the programs
/// Windows starts at sign-in (autostart.rs). Looked up once.
#[cfg(windows)]
pub fn installed_exe() -> Option<&'static Path> {
    static EXE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    EXE.get_or_init(|| Install::find(false).map(|i| i.exe())).as_deref()
}

/// Where this copy is installed, and so how a new version replaces it.
#[derive(Clone, Debug, PartialEq)]
enum Install {
    /// RustCordSetup's folder.
    #[cfg(windows)]
    Windows(PathBuf),
    /// The program `install.sh` put in place.
    #[cfg(target_os = "linux")]
    Linux(PathBuf),
    /// The RustCord.app the program runs from.
    #[cfg(target_os = "macos")]
    Mac(PathBuf),
}

impl Install {
    /// This copy's install; None for a copy that doesn't update itself.
    #[cfg(windows)]
    fn find(pretend: bool) -> Option<Self> {
        if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            return None;
        }
        let dir = if pretend {
            PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join("RustCord")
        } else {
            let exe = std::env::current_exe().ok()?;
            if !exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case(EXE)) {
                return None;
            }
            exe.parent()?.to_path_buf()
        };
        dir.join(UNINSTALLER).exists().then_some(Self::Windows(dir))
    }

    /// The program `install.sh` recorded, when it is the one running.
    #[cfg(target_os = "linux")]
    fn find(_pretend: bool) -> Option<Self> {
        // This is the tablet's own build (tablet-video): a release from
        // RustCord's makers must not replace it. Its installer brings new ones.
        if OWN_BUILD {
            return None;
        }
        if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            return None;
        }
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let recorded = std::fs::read_to_string(linux_install_record()?).ok()?;
        let recorded = Path::new(recorded.trim()).canonicalize().ok()?;
        (recorded == exe).then_some(Self::Linux(exe))
    }

    /// The app bundle around the program, when RustCord may replace it:
    /// not on a disk image, not in a translocated (quarantined) copy, and
    /// in a folder it can write to.
    #[cfg(target_os = "macos")]
    fn find(_pretend: bool) -> Option<Self> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let macos = exe.parent()?;
        let app = macos.parent()?.parent()?;
        if macos.file_name()? != "MacOS" || app.extension()? != "app" {
            return None;
        }
        let place = app.to_string_lossy();
        if place.starts_with("/Volumes/") || place.contains("/AppTranslocation/") {
            return None;
        }
        writable(app.parent()?).then(|| Self::Mac(app.to_path_buf()))
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    fn find(_pretend: bool) -> Option<Self> {
        None
    }

    /// The installed program.
    fn exe(&self) -> PathBuf {
        match self {
            #[cfg(windows)]
            Self::Windows(dir) => dir.join(EXE),
            #[cfg(target_os = "linux")]
            Self::Linux(exe) => exe.clone(),
            #[cfg(target_os = "macos")]
            Self::Mac(app) => app.join("Contents").join("MacOS").join("rustcord"),
        }
    }

    /// The release file this install updates from.
    fn asset(&self, version: &str) -> String {
        let which = match self {
            #[cfg(windows)]
            Self::Windows(_) => 0,
            #[cfg(target_os = "linux")]
            Self::Linux(_) => 1,
            #[cfg(target_os = "macos")]
            Self::Mac(_) => 2,
        };
        std::mem::take(&mut release_files(version)[which])
    }

    /// Removes what the last update left behind: the program it moved aside
    /// (it was running then), or a half-finished copy.
    fn clean_up(&self) {
        match self {
            #[cfg(windows)]
            Self::Windows(dir) => {
                for old in ["rustcord.old", "rustcord.old2"] {
                    let _ = std::fs::remove_file(dir.join(old));
                }
            }
            #[cfg(target_os = "linux")]
            Self::Linux(exe) => {
                let _ = std::fs::remove_file(staged_program(exe));
            }
            #[cfg(target_os = "macos")]
            Self::Mac(app) => {
                let _ = std::fs::remove_dir_all(aside_app(app, "old"));
            }
        }
    }

    /// Installs the checked download `file` (RustCord `version`) for the next start.
    fn install(&self, file: &Path, version: &str) -> Result<(), String> {
        match self {
            #[cfg(windows)]
            Self::Windows(dir) => run_installer(file, dir, version),
            #[cfg(target_os = "linux")]
            Self::Linux(exe) => install_tarball(file, exe, version),
            #[cfg(target_os = "macos")]
            Self::Mac(app) => install_dmg(file, app, version),
        }
    }
}

/// Built by ourselves, with changes that RustCord's releases don't have.
#[cfg(target_os = "linux")]
const OWN_BUILD: bool = true;

/// Where `install.sh` records the program it installed:
/// `~/.local/share/rustcord/install-path` (or under `$XDG_DATA_HOME`).
#[cfg(target_os = "linux")]
fn linux_install_record() -> Option<PathBuf> {
    let data = match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local").join("share"),
    };
    Some(data.join("rustcord").join("install-path"))
}

/// The new program's name while it is copied in, beside the old one.
#[cfg(target_os = "linux")]
fn staged_program(exe: &Path) -> PathBuf {
    exe.with_file_name(".rustcord.new")
}

/// Unpacks the release's .tar.gz and renames its program over `exe`. The
/// running RustCord keeps the old file open, so it carries on until it
/// restarts.
#[cfg(target_os = "linux")]
fn install_tarball(file: &Path, exe: &Path, version: &str) -> Result<(), String> {
    let unpack_failed = |e: &dyn std::fmt::Display| crate::i18n::trf("Couldn't unpack RustCord {version} ({e})", &[("version", &version), ("e", &e)]);
    // (Next to the download, in the update's own folder: see `work_dir`.)
    let unpack = file.with_file_name("unpacked");
    std::fs::create_dir(&unpack).map_err(|e| unpack_failed(&e))?;
    let result = (|| {
        let tar = std::process::Command::new("tar").arg("-xzf").arg(file).arg("-C").arg(&unpack).status().map_err(|e| unpack_failed(&e))?;
        if !tar.success() {
            return Err(unpack_failed(&tar));
        }
        let program = unpack.join(linux_folder(version)).join("rustcord");
        replace_program(&program, exe).map_err(|e| crate::i18n::trf("Couldn't put RustCord {version} in place ({e})", &[("version", &version), ("e", &e)]))
    })();
    let _ = std::fs::remove_dir_all(&unpack);
    result
}

/// Copies `new` beside `exe` and renames it over it, so `exe` is always
/// either the old program or the whole new one.
#[cfg(target_os = "linux")]
fn replace_program(new: &Path, exe: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let staged = staged_program(exe);
    let copied = std::fs::copy(new, &staged).and_then(|_| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))).and_then(|()| std::fs::rename(&staged, exe));
    if copied.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    copied
}

/// `app` with a dot and `what` in its name, beside it (`.RustCord-old.app`):
/// hidden in the Finder, and never taken for the real app.
#[cfg(target_os = "macos")]
fn aside_app(app: &Path, what: &str) -> PathBuf {
    let stem = app.file_stem().map_or_else(|| "RustCord".into(), |s| s.to_string_lossy().into_owned());
    app.with_file_name(format!(".{stem}-{what}.app"))
}

/// Can files be made in `dir`?
#[cfg(target_os = "macos")]
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".rustcord-write-test-{}", std::process::id()));
    let ok = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Copies RustCord.app out of the release's .dmg to beside `app`, then swaps
/// the two.
#[cfg(target_os = "macos")]
fn install_dmg(file: &Path, app: &Path, version: &str) -> Result<(), String> {
    use std::process::Command;
    let unpack_failed = |e: &dyn std::fmt::Display| crate::i18n::trf("Couldn't unpack RustCord {version} ({e})", &[("version", &version), ("e", &e)]);
    // (Next to the download, in the update's own folder: see `work_dir`.)
    let mount = file.with_file_name("mounted");
    std::fs::create_dir(&mount).map_err(|e| unpack_failed(&e))?;
    let attached = Command::new("hdiutil").arg("attach").arg(file).args(["-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(&mount).output().map_err(|e| unpack_failed(&e))?;
    if !attached.status.success() {
        let _ = std::fs::remove_dir(&mount);
        return Err(unpack_failed(&String::from_utf8_lossy(&attached.stderr).trim()));
    }
    let staged = aside_app(app, version);
    let _ = std::fs::remove_dir_all(&staged);
    // ditto keeps the bundle's signature, attributes and links as they are.
    let copied = Command::new("ditto").arg(mount.join("RustCord.app")).arg(&staged).status();
    let detached = Command::new("hdiutil").arg("detach").arg(&mount).arg("-quiet").status();
    if !detached.is_ok_and(|s| s.success()) {
        let _ = Command::new("hdiutil").arg("detach").arg(&mount).args(["-quiet", "-force"]).status();
    }
    let _ = std::fs::remove_dir(&mount);
    match copied {
        Ok(s) if s.success() => {}
        Ok(s) => {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(unpack_failed(&s));
        }
        Err(e) => return Err(unpack_failed(&e)),
    }
    swap_app(&staged, app).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staged);
        crate::i18n::trf("Couldn't put RustCord {version} in place ({e})", &[("version", &version), ("e", &e)])
    })
}

/// Puts `staged` where `app` is and keeps the old app beside it until the
/// next start (the running RustCord is still using it). If the new one
/// can't be moved in, the old one goes back.
#[cfg(target_os = "macos")]
fn swap_app(staged: &Path, app: &Path) -> std::io::Result<()> {
    let old = aside_app(app, "old");
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(app, &old)?;
    std::fs::rename(staged, app).inspect_err(|_| {
        let _ = std::fs::rename(&old, app);
    })
}

/// RustCordSetup's silent mode: it keeps the shortcuts and the settings, and
/// moves the running program aside instead of closing it.
#[cfg(windows)]
fn run_installer(file: &Path, dir: &Path, version: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let result = std::process::Command::new(file)
        .arg("/S")
        .arg("--dir")
        .arg(dir)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status();
    match result {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(crate::i18n::trf("RustCord {version}'s installer failed (exit code {code})", &[("version", &version), ("code", &s.code().unwrap_or(-1))])),
        Err(e) => Err(crate::i18n::trf("Couldn't start RustCord {version}'s installer ({e})", &[("version", &version), ("e", &e)])),
    }
}

/// The background thread: `installed` is the running version, and the first
/// check comes after `first`.
fn run(status: &Mutex<Status>, wake: &Receiver<Ask>, ctx: &eframe::egui::Context, install: Option<&Install>, mut installed: String, first: Duration) {
    let set = |s: Status| {
        if let Ok(mut current) = status.lock() {
            *current = s;
        }
        ctx.request_repaint();
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    let Ok(client) = reqwest::Client::builder().timeout(Duration::from_secs(60)).user_agent("RustCord").build() else { return };
    if let Some(install) = install {
        install.clean_up();
    }
    let mut next = Instant::now() + first;
    loop {
        let asked = match wake.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(what) => Some(what),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if asked.is_none() {
            next = Instant::now() + EVERY;
            if !switched_on(install.is_some()) {
                continue;
            }
        }
        let Some(install) = install else {
            // Only look: nothing is put over a copy that wasn't installed.
            let out = status.lock().ok().and_then(|s| if let Status::Available(v) = &*s { Some(v.clone()) } else { None });
            set(Status::Checking);
            match runtime.block_on(latest(&client, betas_on())) {
                Ok((version, _)) if newer(&version, &installed) => {
                    log::info!("updater: RustCord {version} is out");
                    set(Status::Available(version));
                }
                Ok(_) => set(Status::UpToDate(chrono::Local::now())),
                // (A version found out stays out.)
                Err(e) => {
                    log::warn!("updater: {e}");
                    set(out.map_or(Status::Failed(e), Status::Available));
                }
            }
            continue;
        };
        let ready = status.lock().ok().and_then(|s| if let Status::Ready(v) = &*s { Some(v.clone()) } else { None });
        set(Status::Checking);
        if asked == Some(Ask::Look) {
            match runtime.block_on(latest(&client, betas_on())) {
                Ok((version, _)) if newer(&version, &installed) => {
                    log::info!("updater: RustCord {version} is out");
                    set(Status::Found(version));
                }
                Ok(_) => set(ready.map_or_else(|| Status::UpToDate(chrono::Local::now()), Status::Ready)),
                Err(e) => {
                    log::warn!("updater: {e}");
                    set(ready.map_or(Status::Failed(e), Status::Ready));
                }
            }
            continue;
        }
        match runtime.block_on(update(&client, install, &installed, betas_on(), &set)) {
            Ok(Some(version)) => {
                log::info!("updater: RustCord {version} is installed and starts next time");
                installed = version.clone();
                set(Status::Ready(version));
            }
            // (An update that is ready stays ready.)
            Ok(None) => set(ready.map_or_else(|| Status::UpToDate(chrono::Local::now()), Status::Ready)),
            Err(e) => {
                log::warn!("updater: {e}");
                set(ready.map_or(Status::Failed(e), Status::Ready));
            }
        }
    }
}

fn linux_folder(version: &str) -> String {
    format!("RustCord-{version}-linux-{}", std::env::consts::ARCH)
}

/// The files a release updates each system from: the Windows installer,
/// the Linux archive and the macOS disk image.
fn release_files(version: &str) -> [String; 3] {
    let suffix = if cfg!(target_arch = "aarch64") { "-arm64" } else { "" };
    [format!("RustCordSetup-{version}{suffix}.exe"), format!("{}.tar.gz", linux_folder(version)), format!("RustCord-{version}-macos-universal.dmg")]
}

/// The release a `/releases/tag/<tag>` page is for, with every system's
/// download, checksum and signature where releases keep them (each download
/// is still checked against its checksum and signature).
fn release_at(page: &str) -> Option<serde_json::Value> {
    let tag = page.strip_prefix(RELEASES_PAGE)?.strip_prefix("/tag/")?.split(['?', '#']).next().filter(|t| !t.is_empty() && !t.contains('/'))?;
    let asset = |name: String| serde_json::json!({ "name": name, "browser_download_url": format!("{DOWNLOADS}{tag}/{name}"), "size": 0 });
    let assets: Vec<serde_json::Value> = release_files(tag.trim_start_matches('v')).into_iter().flat_map(|file| [asset(format!("{file}.sha256")), asset(format!("{file}.sig")), asset(file)]).collect();
    Some(serde_json::json!({ "tag_name": tag, "assets": assets }))
}

/// What an installer's signature covers: its version and its SHA-256
/// (lowercase hex), so a signed installer can't be published again as
/// another version. `rustcord-sign` signs the same text.
fn update_message(version: &str, sha256: &str) -> String {
    format!("RustCordSetup {version} {sha256}")
}

/// Whether `signature` (a `.sig` file: 128 hex digits) is `key`'s signature
/// of `version`'s installer with this SHA-256.
fn signed_by(key: &[u8; 32], version: &str, sha256: &str, signature: &str) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let signature = signature.trim();
    if signature.len() != 128 || !signature.is_ascii() {
        return false;
    }
    let mut bytes = [0u8; 64];
    for (i, byte) in bytes.iter_mut().enumerate() {
        let Ok(b) = u8::from_str_radix(&signature[i * 2..i * 2 + 2], 16) else { return false };
        *byte = b;
    }
    let Ok(key) = VerifyingKey::from_bytes(key) else { return false };
    key.verify_strict(update_message(version, sha256).as_bytes(), &Signature::from_bytes(&bytes)).is_ok()
}

/// The latest release's version, and GitHub's description of it; with
/// `betas`, the newest version among the recent releases, a beta included.
async fn latest(client: &reqwest::Client, betas: bool) -> Result<(String, serde_json::Value), String> {
    let offline = |e: reqwest::Error| crate::i18n::trf("Couldn't reach GitHub ({e})", &[("e", &e)]);
    let no_version = || crate::i18n::tr("GitHub's answer had no version in it").to_string();
    let answer = client.get(if betas { RECENT } else { LATEST }).header("Accept", "application/vnd.github+json").send().await.map_err(offline)?;
    let release: serde_json::Value = if matches!(answer.status().as_u16(), 403 | 429) {
        // (The page only leads to the latest full release: a beta waits for
        // the next check.)
        log::info!("updater: GitHub's API allowance is used up, reading the release page instead");
        let page = client.get(LATEST_PAGE).send().await.and_then(|r| r.error_for_status()).map_err(offline)?;
        release_at(page.url().as_str()).ok_or_else(no_version)?
    } else if betas {
        newest(&answer.error_for_status().map_err(offline)?.json().await.map_err(offline)?).ok_or_else(no_version)?
    } else {
        answer.error_for_status().map_err(offline)?.json().await.map_err(offline)?
    };
    let version = release["tag_name"].as_str().map(|t| t.trim_start_matches('v').to_string()).ok_or_else(no_version)?;
    Ok((version, release))
}

/// The release with the highest version in GitHub's list of releases,
/// leaving out drafts.
fn newest(releases: &serde_json::Value) -> Option<serde_json::Value> {
    releases
        .as_array()?
        .iter()
        .filter(|r| r["draft"] != true)
        .filter_map(|r| Some((r["tag_name"].as_str()?.trim_start_matches('v'), r)))
        .max_by(|(a, _), (b, _)| compare_versions(a, b))
        .map(|(_, r)| r.clone())
}

/// A version's own release page.
pub fn release_page(version: &str) -> String {
    format!("{RELEASES_PAGE}/tag/v{version}")
}

/// Whether `url` is one of RustCord's release pages (its "is out" links).
pub fn is_release_page(url: &str) -> bool {
    url.strip_prefix(RELEASES_PAGE)
        .and_then(|rest| rest.strip_prefix("/tag/v"))
        .is_some_and(|v| !v.is_empty() && v.len() <= 40 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
}

/// Install the latest release (with `betas`, the newest beta or release) if
/// it is newer than `installed`: its version when it was.
async fn update(client: &reqwest::Client, install: &Install, installed: &str, betas: bool, set: &impl Fn(Status)) -> Result<Option<String>, String> {
    let (version, release) = latest(client, betas).await?;
    if !newer(&version, installed) {
        return Ok(None);
    }
    let name = install.asset(&version);
    let asset = |file: &str| {
        release["assets"].as_array().into_iter().flatten().find(|a| a["name"] == file).and_then(|a| Some((a["browser_download_url"].as_str()?.to_string(), a["size"].as_u64().unwrap_or(0))))
    };
    let (Some((url, size)), Some((sum_url, _))) = (asset(&name), asset(&format!("{name}.sha256"))) else {
        let missing = if cfg!(windows) { "RustCord {version} has no Windows installer yet" } else { "RustCord {version} has no download for this system yet" };
        return Err(crate::i18n::trf(missing, &[("version", &version)]));
    };
    let unsigned = if cfg!(windows) { "RustCord {version}'s installer isn't signed" } else { "RustCord {version}'s download isn't signed" };
    let Some((sig_url, _)) = asset(&format!("{name}.sig")) else {
        return Err(crate::i18n::trf(unsigned, &[("version", &version)]));
    };
    if !url.starts_with(DOWNLOADS) || !sum_url.starts_with(DOWNLOADS) || !sig_url.starts_with(DOWNLOADS) {
        let elsewhere = if cfg!(windows) { "RustCord {version}'s installer isn't on RustCord's release page" } else { "RustCord {version}'s download isn't on RustCord's release page" };
        return Err(crate::i18n::trf(elsewhere, &[("version", &version)]));
    }
    let failed = |e: reqwest::Error| crate::i18n::trf("Couldn't download RustCord {version} ({e})", &[("version", &version), ("e", &e)]);
    let sums = client.get(&sum_url).send().await.and_then(|r| r.error_for_status()).map_err(failed)?.text().await.map_err(failed)?;
    let expected = sums.split_whitespace().next().filter(|h| h.len() == 64).ok_or_else(|| crate::i18n::trf("RustCord {version}'s checksum file is unreadable", &[("version", &version)]))?.to_ascii_lowercase();
    let signature = client.get(&sig_url).send().await.and_then(|r| r.error_for_status()).map_err(failed)?.text().await.map_err(failed)?;
    // (Checked before downloading too: an unsigned release isn't downloaded at all.)
    if !signed_by(&UPDATE_KEY, &version, &expected, &signature) {
        log::warn!("updater: RustCord {version}'s {name} isn't signed with RustCord's update key; not installed");
        return Err(crate::i18n::trf(unsigned, &[("version", &version)]));
    }

    log::info!("updater: downloading RustCord {version}");
    let work = work_dir().map_err(|e| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &e)]))?;
    let file = work.join(&name);
    let mut response = client.get(&url).timeout(Duration::from_secs(30 * 60)).send().await.and_then(|r| r.error_for_status()).map_err(failed)?;
    let total = response.content_length().unwrap_or(size);
    let downloaded = async {
        use sha2::Digest;
        use std::io::Write;
        let mut out = std::fs::File::create(&file).map_err(|e| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &e)]))?;
        let mut hash = sha2::Sha256::new();
        let mut done = 0u64;
        let mut shown = u64::MAX;
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            out.write_all(&chunk).map_err(|e| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &e)]))?;
            hash.update(&chunk);
            done += chunk.len() as u64;
            // (The page shows whole percents: no repaint for less.)
            let percent = done * 100 / total.max(1);
            if percent != shown {
                shown = percent;
                set(Status::Downloading { version: version.clone(), done, total });
            }
        }
        out.flush().map_err(|e| crate::i18n::trf("Couldn't save the download ({e})", &[("e", &e)]))?;
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        // `expected` is what the signature covers.
        if got == expected && signed_by(&UPDATE_KEY, &version, &got, &signature) {
            Ok(())
        } else {
            Err(crate::i18n::trf("RustCord {version}'s download was damaged (its checksum doesn't match)", &[("version", &version)]))
        }
    }
    .await;
    if let Err(e) = downloaded {
        let _ = std::fs::remove_dir_all(&work);
        return Err(e);
    }

    set(Status::Installing(version.clone()));
    log::info!("updater: installing RustCord {version}");
    let result = install.install(&file, &version);
    let _ = std::fs::remove_dir_all(&work);
    result.map(|()| Some(version))
}

/// A new folder for one update's download and unpacking, which only this
/// user can open, removed once the update is in. Its name is random and it
/// is made new, never reused: on Linux the temporary folder is shared by
/// everyone on the computer, and a fixed name there could be made
/// beforehand by someone else, who could then change the program between
/// its check and its install.
fn work_dir() -> std::io::Result<PathBuf> {
    use rand::Rng;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let base = std::env::temp_dir();
    let mut tries = 0;
    loop {
        let dir = base.join(format!("rustcord-update-{:016x}", rand::thread_rng().gen::<u64>()));
        // (`create`, not `create_all`: it fails on anything already there,
        // a link included.)
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 3 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Is version `a` newer than `b`? ("0.10.0" is newer than "0.9.2".) A
/// pre-release comes before its version, as semver orders them:
/// "0.4.49" < "0.4.50-beta.1" < "0.4.50-beta.2" < "0.4.50". So a pre-release
/// install isn't "updated" back to the last release, and does update to the
/// release it was a preview of.
fn newer(a: &str, b: &str) -> bool {
    compare_versions(a, b) == std::cmp::Ordering::Greater
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // "1.2.3-beta.1+build" → ("1.2.3", Some("beta.1")); the build part doesn't count.
    let split = |v: &str| {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or(v);
        match v.split_once('-') {
            Some((core, pre)) => (core.to_string(), Some(pre.to_string())),
            None => (v.to_string(), None),
        }
    };
    let ((a_core, a_pre), (b_core, b_pre)) = (split(a), split(b));
    let parts = |v: &str| v.split('.').map(|p| p.trim().parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (mut a_num, mut b_num) = (parts(&a_core), parts(&b_core));
    let len = a_num.len().max(b_num.len());
    a_num.resize(len, 0);
    b_num.resize(len, 0);
    a_num.cmp(&b_num).then_with(|| match (&a_pre, &b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        // Numbers by value, below words; words by their letters; more parts wins.
        (Some(a), Some(b)) => {
            let ident = |s: &str| match s.parse::<u64>() {
                Ok(n) => (0, n, String::new()),
                Err(_) => (1, 0, s.to_string()),
            };
            a.split('.').map(ident).cmp(b.split('.').map(ident))
        }
    })
}

/// This copy's switch: automatic updates for an installed copy, else
/// "Check for new versions".
fn switched_on(installed: bool) -> bool {
    if installed {
        enabled()
    } else {
        notice_file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|s| s.trim() == "1")
    }
}

/// "Check for new versions" (a copy that wasn't installed): this file in the
/// config folder, "1" = on.
fn notice_file() -> Option<PathBuf> {
    crate::paths::config_dir().map(|d| d.join("update-notice"))
}

fn set_notice(on: bool) {
    write_switch(notice_file(), on);
}

/// "Get beta updates": this file in the config folder, "1" = on (off unless
/// switched on).
fn beta_file() -> Option<PathBuf> {
    crate::paths::config_dir().map(|d| d.join("beta-updates"))
}

fn betas_on() -> bool {
    beta_file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|s| s.trim() == "1")
}

/// Save a switch kept in a file: "1" = on, "0" = off.
fn write_switch(file: Option<PathBuf>, on: bool) {
    let Some(file) = file else { return };
    if let Err(e) = std::fs::write(&file, if on { "1\n" } else { "0\n" }) {
        log::warn!("updater: couldn't save the setting ({e})");
    }
}

#[cfg(windows)]
fn registry_names() -> (Vec<u16>, Vec<u16>) {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    (wide("Software\\RustCord"), wide("AutoUpdate"))
}

/// Automatic updates are on (the installer's choice, or Settings').
#[cfg(windows)]
fn enabled() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let (key, name) = registry_names();
    let mut value = 1u32;
    let mut size = 4u32;
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut value as *mut u32).cast(), &mut size) };
    read != 0 || value != 0
}

#[cfg(windows)]
fn set_enabled(on: bool) {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
    let (key, name) = registry_names();
    let value = u32::from(on);
    // SAFETY: NUL-terminated names; a DWORD and its size in bytes.
    let written = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_DWORD, (&value as *const u32).cast(), 4) };
    if written != 0 {
        log::warn!("updater: couldn't save the setting (error {written})");
    }
}

/// The switch's file, in the config folder.
#[cfg(not(windows))]
fn switch_file() -> Option<PathBuf> {
    crate::paths::config_dir().map(|d| d.join("auto-update"))
}

/// Automatic updates are on (unless Settings turned them off).
#[cfg(not(windows))]
fn enabled() -> bool {
    switch_file().and_then(|f| std::fs::read_to_string(f).ok()).is_none_or(|s| s.trim() != "0")
}

#[cfg(not(windows))]
fn set_enabled(on: bool) {
    let Some(file) = switch_file() else { return };
    if let Err(e) = std::fs::write(&file, if on { "1\n" } else { "0\n" }) {
        log::warn!("updater: couldn't save the setting ({e})");
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_release_page_names_the_latest_release() {
        let r = release_at("https://github.com/VRonGitHub/RustCord/releases/tag/v0.4.48").unwrap();
        assert_eq!(r["tag_name"], "v0.4.48");
        let urls: Vec<&str> = r["assets"].as_array().unwrap().iter().filter_map(|a| a["browser_download_url"].as_str()).collect();
        let (setup, archive) = if cfg!(target_arch = "aarch64") {
            ("RustCordSetup-0.4.48-arm64.exe", "RustCord-0.4.48-linux-aarch64.tar.gz")
        } else {
            ("RustCordSetup-0.4.48.exe", "RustCord-0.4.48-linux-x86_64.tar.gz")
        };
        for file in [setup, archive] {
            for suffix in ["", ".sha256", ".sig"] {
                let url = format!("https://github.com/VRonGitHub/RustCord/releases/download/v0.4.48/{file}{suffix}");
                assert!(urls.contains(&url.as_str()));
            }
        }
        assert!(urls.contains(&"https://github.com/VRonGitHub/RustCord/releases/download/v0.4.48/RustCord-0.4.48-macos-universal.dmg"));
        // (Not redirected: no tag, no release.)
        assert!(release_at("https://github.com/VRonGitHub/RustCord/releases/latest").is_none());
        assert!(release_at("https://example.com/releases/tag/v9").is_none());
    }
    use super::{newer, release_at, signed_by, update_message, work_dir, UPDATE_KEY};

    #[test]
    fn each_update_gets_a_new_folder_only_its_user_can_open() {
        let (a, b) = (work_dir().unwrap(), work_dir().unwrap());
        assert_ne!(a, b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        }
        for dir in [a, b] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn the_signed_text_is_the_signers() {
        // The same text as rustcord-sign's test (apps/setup/src/bin/sign.rs).
        assert_eq!(update_message("0.4.48", "ab01"), "RustCordSetup 0.4.48 ab01");
    }

    #[test]
    fn only_the_update_keys_signature_of_that_version_passes() {
        use ed25519_dalek::Signer;
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let sha = "3f".repeat(32);
        let hex = |s: ed25519_dalek::Signature| s.to_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let good = hex(key.sign(update_message("0.4.48", &sha).as_bytes()));
        assert!(signed_by(&public, "0.4.48", &sha, &good));
        assert!(signed_by(&public, "0.4.48", &sha, &format!("{good}\n")));
        // Another version, another installer, another key, or no signature.
        assert!(!signed_by(&public, "0.4.49", &sha, &good));
        assert!(!signed_by(&public, "0.4.48", &"40".repeat(32), &good));
        assert!(!signed_by(&UPDATE_KEY, "0.4.48", &sha, &good));
        assert!(!signed_by(&public, "0.4.48", &sha, ""));
        assert!(!signed_by(&public, "0.4.48", &sha, &"zz".repeat(64)));
        assert!(!signed_by(&public, "0.4.48", &sha, &"é".repeat(64)));
    }

    #[cfg(unix)]
    use std::path::Path;

    /// An empty folder of the test's own under the system's temp folder.
    #[cfg(unix)]
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustcord-updater-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn sh(cmd: &str, dir: &Path) {
        let ok = std::process::Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap();
        assert!(ok.success(), "{cmd}");
    }

    /// A release .tar.gz, made like package.sh makes one, replaces the
    /// installed program (made executable) and leaves nothing behind.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_update_replaces_the_program() {
        let dir = scratch("linux");
        let folder = super::linux_folder("9.9.9");
        sh(&format!("mkdir -p pack/{folder} bin && printf 'new' > pack/{folder}/rustcord && tar -C pack -czf release.tar.gz {folder} && printf 'old' > bin/rustcord"), &dir);
        let exe = dir.join("bin").join("rustcord");
        super::install_tarball(&dir.join("release.tar.gz"), &exe, "9.9.9").unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::read_dir(dir.join("bin")).unwrap().count(), 1, "only the program is left");
        // A damaged download leaves the program alone.
        std::fs::write(dir.join("broken.tar.gz"), "not a tarball").unwrap();
        assert!(super::install_tarball(&dir.join("broken.tar.gz"), &exe, "9.9.9").is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A .dmg made like package.sh makes one (RustCord.app beside a link to
    /// Applications) replaces the installed app; the old one stays aside
    /// until the next start cleans it up.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_update_swaps_the_app() {
        let dir = scratch("mac");
        sh("mkdir -p stage/RustCord.app/Contents/MacOS Applications/RustCord.app/Contents/MacOS \
            && printf 'new' > stage/RustCord.app/Contents/MacOS/rustcord \
            && printf 'old' > Applications/RustCord.app/Contents/MacOS/rustcord \
            && ln -s /Applications stage/Applications \
            && hdiutil create -volname RustCord -srcfolder stage -fs HFS+ -format UDZO release.dmg >/dev/null", &dir);
        let app = dir.join("Applications").join("RustCord.app");
        let install = super::Install::Mac(app.clone());
        install.install(&dir.join("release.dmg"), "9.9.9").unwrap();
        assert_eq!(std::fs::read_to_string(install.exe()).unwrap(), "new");
        let old = dir.join("Applications").join(".RustCord-old.app");
        assert_eq!(std::fs::read_to_string(old.join("Contents/MacOS/rustcord")).unwrap(), "old");
        install.clean_up();
        assert!(!old.exists());
        assert_eq!(std::fs::read_dir(dir.join("Applications")).unwrap().count(), 1, "only RustCord.app is left");
        // A damaged download leaves the app alone.
        std::fs::write(dir.join("broken.dmg"), "not a disk image").unwrap();
        assert!(install.install(&dir.join("broken.dmg"), "9.9.9").is_err());
        assert_eq!(std::fs::read_to_string(install.exe()).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn beta_updates_take_the_newest_version_listed() {
        let list = serde_json::json!([
            { "tag_name": "v0.4.51-beta.1", "draft": true },
            { "tag_name": "v0.4.50-beta.2", "draft": false, "prerelease": true },
            { "tag_name": "v0.4.49", "draft": false },
            { "tag_name": "v0.4.50-beta.1", "draft": false, "prerelease": true },
        ]);
        assert_eq!(super::newest(&list).unwrap()["tag_name"], "v0.4.50-beta.2");
        // The full release a beta led up to wins over it.
        let list = serde_json::json!([{ "tag_name": "v0.4.50-beta.2" }, { "tag_name": "v0.4.50" }]);
        assert_eq!(super::newest(&list).unwrap()["tag_name"], "v0.4.50");
        assert!(super::newest(&serde_json::json!([])).is_none());
        assert!(super::newest(&serde_json::json!({ "message": "Not Found" })).is_none());
    }

    #[test]
    fn release_pages_open_without_asking_only_when_they_are_rustcords() {
        let page = super::release_page("0.4.50-beta.1");
        assert_eq!(page, "https://github.com/VRonGitHub/RustCord/releases/tag/v0.4.50-beta.1");
        assert!(super::is_release_page(&page));
        assert!(!super::is_release_page("https://github.com/VRonGitHub/RustCord/releases/tag/v"));
        assert!(!super::is_release_page("https://github.com/VRonGitHub/RustCord/releases/tag/v1/../../../evil"));
        assert!(!super::is_release_page("https://github.com/VRonGitHub/RustCord/releases/tag/v1.0?x=https://evil"));
        assert!(!super::is_release_page("https://github.com/someone/RustCord/releases/tag/v0.4.50"));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.4.39", "0.4.38"));
        assert!(newer("0.10.0", "0.9.2"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.4.38", "0.4.38"));
        assert!(!newer("0.4.38", "0.4.39"));
        assert!(!newer("0.4", "0.4.0"));
        // Pre-releases: before their version, after the one before it.
        assert!(!newer("0.4.49", "0.4.50-beta.1"));
        assert!(newer("0.4.50-beta.1", "0.4.49"));
        assert!(newer("0.4.50", "0.4.50-beta.1"));
        assert!(newer("0.4.50-beta.2", "0.4.50-beta.1"));
        assert!(newer("0.4.50-beta.10", "0.4.50-beta.9"));
        assert!(newer("0.4.50-beta", "0.4.50-alpha.3"));
        assert!(newer("0.4.50-beta.1.1", "0.4.50-beta.1"));
        assert!(!newer("0.4.50-beta.1", "0.4.50-beta.1"));
        assert!(!newer("v0.4.50-beta.1+abc", "0.4.50-beta.1"));
    }
}
