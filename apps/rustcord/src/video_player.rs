//! Discord's inline video player, natively: video attachments and embeds that
//! carry a real video file (`embed.video.proxy_url`). The platform decoder
//! (Windows' Media Foundation; on Linux, GStreamer) reads the video straight
//! from its address (streaming it, with range requests for seeking), so
//! playback starts without waiting for a download and the file is never held
//! in RustCord's memory. The picture is
//! decoded at real speed on one thread, the sound on another as the audio
//! output asks for it, and kept in step with the picture by its timestamps;
//! play / pause, seeking, mute and a window-filling mode are driven from the
//! chat.
//!
//! One video plays at a time, like Discord.
//!
//! On Linux the player is `linux`'s, with one GStreamer pipeline for picture
//! and sound; what follows here is Windows'.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::VideoPlayer;
#[cfg(target_os = "linux")]
pub(crate) use linux::is_chip_decoder;

#[cfg(not(target_os = "linux"))]
use crate::audio::AudioPlayer;
#[cfg(not(target_os = "linux"))]
use eframe::egui::{self, ColorImage};
#[cfg(not(target_os = "linux"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "linux"))]
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
#[cfg(not(target_os = "linux"))]
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
#[cfg(not(target_os = "linux"))]
use std::time::Instant;

/// Largest frame kept (bigger videos are scaled down while decoding).
#[cfg(not(target_os = "linux"))]
const MAX_W: usize = 1280;
#[cfg(not(target_os = "linux"))]
const MAX_H: usize = 720;
#[cfg(not(target_os = "linux"))]
/// Decoded sound waiting to be played: this many blocks at most (~0.5 s).
const AUDIO_QUEUE: usize = 24;
#[cfg(not(target_os = "linux"))]
/// How far the sound may be from the picture (seconds) before it is put back in step.
const SYNC_SLACK: f64 = 0.15;
/// A video finished / paused this long is suspended: its decoding threads,
/// Windows' decoders and the sound output close, the picture it shows stays
/// (see [`VideoPlayer::suspend`]).
const SUSPEND_FINISHED: Duration = Duration::from_secs(10);
const SUSPEND_PAUSED: Duration = Duration::from_secs(30);

#[cfg(not(target_os = "linux"))]
/// A block of decoded sound: (seek generation, where it starts in the video in seconds, samples).
type Block = (u64, f64, Vec<f32>);

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct Shared {
    /// Newest frame not yet shown.
    frame: Option<ColorImage>,
    position: f64,
    duration: Option<f64>,
    loading: bool,
    finished: bool,
    /// A first frame has been shown (the sound may start).
    started: bool,
    error: Option<String>,
    /// The downloaded copy played from, when Windows couldn't stream the
    /// address (kept for a resume, see [`VideoPlayer::resume`]).
    local: Option<String>,
    /// The sound, once its format is known: (channels, rate, blocks).
    audio: Option<(u16, u32, Receiver<Block>)>,
}

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct Ctl {
    stop: AtomicBool,
    paused: AtomicBool,
    /// Position (seconds) the picture should jump to.
    seek: Mutex<Option<f64>>,
    /// Bumped on every seek: sound decoded for an older position is dropped.
    audio_gen: AtomicU64,
    /// Where the sound should resume: (seconds, generation). Set when the
    /// picture has caught up with a seek, so the two restart together.
    audio_seek: Mutex<Option<(f64, u64)>>,
    /// The picture's clock while it runs: at this instant it was at this
    /// position (seconds). The sound keeps itself in step with it. `None`
    /// while the picture isn't running (loading, paused, seeking, finished).
    clock: Mutex<Option<(Instant, f64)>>,
    /// Bumped (and the waiting threads woken) whenever stop, pause or a
    /// seek changes: a paused or finished video's threads sleep on it
    /// instead of checking back every 10–30 ms.
    wakes: Mutex<u64>,
    woken: Condvar,
}

#[cfg(not(target_os = "linux"))]
impl Ctl {
    /// Where the picture is now (seconds), while it is running.
    fn picture_now(&self) -> Option<f64> {
        let (at, secs) = (*self.clock.lock().ok()?)?;
        Some(secs + at.elapsed().as_secs_f64())
    }

    /// Tell the threads that stop, pause or a seek changed.
    fn wake(&self) {
        if let Ok(mut w) = self.wakes.lock() {
            *w = w.wrapping_add(1);
        }
        self.woken.notify_all();
    }

    /// Sleep for as long as `cond` holds, checking it again on every
    /// [`Self::wake`] (and once a second, in case one was missed). `cond`
    /// runs with the wake lock held, so a change made right after it was
    /// checked still wakes the thread.
    fn wait_while(&self, mut cond: impl FnMut() -> bool) {
        let Ok(mut w) = self.wakes.lock() else { return };
        while cond() {
            let seen = *w;
            match self.woken.wait_timeout_while(w, Duration::from_secs(1), |w| *w == seen) {
                Ok((g, _)) => w = g,
                Err(_) => return,
            }
        }
    }

    fn set_clock(&self, clock: Option<(Instant, f64)>) {
        if let Ok(mut c) = self.clock.lock() {
            *c = clock;
        }
    }
}

pub struct VideoState {
    pub playing: bool,
    pub loading: bool,
    pub position: f64,
    pub duration: Option<f64>,
    pub error: Option<String>,
}

#[cfg(not(target_os = "linux"))]
pub struct VideoPlayer {
    pub url: String,
    shared: Arc<Mutex<Shared>>,
    ctl: Arc<Ctl>,
    pub texture: Option<egui::TextureHandle>,
    sink: Option<rodio::Player>,
    audio_started: bool,
    pub muted: bool,
    /// The volume slider (0–1); muting leaves it as it is.
    pub volume: f32,
    /// Fill the window (Discord's full-screen button).
    pub fullscreen: bool,
    ctx: egui::Context,
    /// Since when it has been paused or finished (`None` while it plays).
    idle_since: Option<Instant>,
    /// Suspended: nothing runs; what it showed when it stopped, whether it
    /// had played to the end, and its downloaded copy (if any).
    suspended: Option<(VideoState, bool, Option<String>)>,
}

#[cfg(not(target_os = "linux"))]
impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Relaxed);
        self.ctl.wake();
        if let Some(s) = self.sink.take() {
            s.stop();
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn fit(frame: &crate::video::FrameRows) -> ColorImage {
    crate::video::fit_within(frame, MAX_W, MAX_H)
}

#[cfg(not(target_os = "linux"))]
/// What to do with the next block of sound.
#[derive(Debug, PartialEq)]
enum Step {
    /// In step: play it.
    Play,
    /// The picture is this far (seconds) past the block's start: play only what comes after.
    Skip(f64),
    /// The block is ahead of the picture: silence until its time.
    Wait,
}

#[cfg(not(target_os = "linux"))]
/// `behind`: how far the picture is past the block's start (seconds; negative: the block is still to come).
/// Within [`SYNC_SLACK`] the sound simply plays on. Further off, it is put back in step exactly, and
/// `exact` says such a correction is under way (or the sound is just starting): then any gap is closed.
fn step(behind: f64, exact: bool) -> Step {
    let slack = if exact { 0.0 } else { SYNC_SLACK };
    if behind > slack {
        Step::Skip(behind)
    } else if behind < -slack {
        Step::Wait
    } else {
        Step::Play
    }
}

#[cfg(not(target_os = "linux"))]
/// The video's sound as an audio source: blocks arrive from the decoding
/// thread; silence while none is ready (never blocking the audio output),
/// and blocks decoded before the latest seek are skipped. It also keeps the
/// sound in step with the picture: what the picture has already passed is
/// cut, and a block that is ahead of it waits for its time.
struct StreamSource {
    rx: Receiver<Block>,
    ctl: Arc<Ctl>,
    current: std::vec::IntoIter<f32>,
    channels: rodio::ChannelCount,
    rate: rodio::SampleRate,
    /// A block that is ahead of the picture, kept until its time.
    held: Option<Block>,
    /// The sound is being put back in step exactly (see [`step`]).
    exact: bool,
    /// The generation of the sound playing.
    gen: u64,
}

#[cfg(not(target_os = "linux"))]
impl StreamSource {
    /// A moment of silence, in whole frames so the channels stay in step.
    fn silence(&self) -> std::vec::IntoIter<f32> {
        vec![0.0; self.channels.get() as usize * 256].into_iter()
    }
}

#[cfg(not(target_os = "linux"))]
impl Iterator for StreamSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(s) = self.current.next() {
                return Some(s);
            }
            let (gen, at, mut block) = match self.held.take() {
                Some(b) => b,
                None => match self.rx.try_recv() {
                    Ok(b) => b,
                    // Nothing decoded yet: a moment of silence.
                    Err(TryRecvError::Empty) => {
                        self.current = self.silence();
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => return None,
                },
            };
            if gen != self.ctl.audio_gen.load(Ordering::Relaxed) {
                continue;
            }
            // The sound restarts (a seek): line it up exactly.
            if gen != self.gen {
                self.gen = gen;
                self.exact = true;
            }
            // (No clock: the picture isn't running, the sound plays as it comes.)
            match self.ctl.picture_now().map_or(Step::Play, |now| step(now - at, self.exact)) {
                Step::Play => {}
                Step::Skip(secs) => {
                    let frames = (secs * self.rate.get() as f64) as usize;
                    block.drain(..frames.saturating_mul(self.channels.get() as usize).min(block.len()));
                }
                Step::Wait => {
                    self.exact = true;
                    self.held = Some((gen, at, block));
                    self.current = self.silence();
                    continue;
                }
            }
            // A block cut whole: the next ones are cut too, until one reaches the picture.
            self.exact = block.is_empty();
            self.current = block.into_iter();
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl rodio::Source for StreamSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(not(target_os = "linux"))]
impl VideoPlayer {
    /// Start playing `url`.
    pub fn start(ctx: &egui::Context, url: String, muted: bool, volume: f32) -> Self {
        Self::launch(ctx, url, muted, volume, None, false, None)
    }

    /// Start playing `url` (from its downloaded copy `local`, if there is
    /// one), from `at` seconds and paused if asked. The position is set
    /// before the threads start, so the sound never begins from the start.
    fn launch(ctx: &egui::Context, url: String, muted: bool, volume: f32, at: Option<f64>, paused: bool, local: Option<String>) -> Self {
        let shared = Arc::new(Mutex::new(Shared { loading: true, position: at.unwrap_or(0.0), local: local.clone(), ..Default::default() }));
        let ctl = Arc::new(Ctl::default());
        ctl.paused.store(paused, Ordering::Relaxed);
        if let Some(at) = at {
            ctl.audio_gen.store(1, Ordering::Relaxed);
            *ctl.seek.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
            *ctl.audio_seek.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, 1));
        }
        let (sh, c, ctx2, u) = (shared.clone(), ctl.clone(), ctx.clone(), url.clone());
        let _ = std::thread::Builder::new().name("rustcord-video".into()).spawn(move || {
            if let Err(e) = run(&u, local, &sh, &c, &ctx2) {
                if let Ok(mut s) = sh.lock() {
                    s.error = Some(e);
                    s.loading = false;
                }
                ctx2.request_repaint();
            }
        });
        Self { url, shared, ctl, texture: None, sink: None, audio_started: false, muted, volume: volume.clamp(0.0, 1.0), fullscreen: false, ctx: ctx.clone(), idle_since: None, suspended: None }
    }

    /// Whether it is suspended (nothing running, see [`Self::suspend`]).
    pub fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    /// Stop decoding a video that sits finished or paused: its two threads,
    /// Windows' video and sound decoders and the sound output all go, which
    /// is most of what a playing video holds. The texture keeps showing the
    /// picture it stopped at, and play or a seek starts it again from there
    /// ([`Self::resume`]).
    fn suspend(&mut self) {
        let mut st = self.state();
        st.playing = false;
        st.loading = false;
        let (finished, local) = self.shared.lock().map(|s| (s.finished, s.local.clone())).unwrap_or_default();
        self.ctl.stop.store(true, Ordering::Relaxed);
        self.ctl.wake();
        if let Some(s) = self.sink.take() {
            s.stop();
        }
        log::info!("video: idle, suspended at {:.1} s ({})", st.position, crate::net_images::log_url(&self.url));
        self.suspended = Some((st, finished, local));
        self.idle_since = None;
    }

    /// A suspended video, running again at `at` (seconds), paused or not,
    /// from the copy it had downloaded if it had to.
    fn resume(&mut self, at: f64, paused: bool, local: Option<String>) {
        let mut fresh = VideoPlayer::launch(&self.ctx, self.url.clone(), self.muted, self.volume, (at > 0.0).then_some(at), paused, local);
        fresh.texture = self.texture.take();
        fresh.fullscreen = self.fullscreen;
        *self = fresh;
    }

    pub fn state(&self) -> VideoState {
        if let Some((st, _, _)) = &self.suspended {
            return VideoState { error: None, ..*st };
        }
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        VideoState {
            playing: !self.ctl.paused.load(Ordering::Relaxed) && !s.finished && s.error.is_none(),
            loading: s.loading,
            position: s.position,
            duration: s.duration,
            error: s.error.clone(),
        }
    }

    /// Once a frame: show the newest picture and keep the sound in step.
    pub fn pump(&mut self, ctx: &egui::Context, audio: &mut AudioPlayer) {
        if self.suspended.is_some() {
            return;
        }
        let st = self.state();
        if st.playing || st.loading || st.error.is_some() {
            self.idle_since = None;
        } else {
            let idle = self.idle_since.get_or_insert_with(Instant::now).elapsed();
            let finished = self.shared.lock().map(|s| s.finished).unwrap_or(false);
            let after = if finished { SUSPEND_FINISHED } else { SUSPEND_PAUSED };
            match after.checked_sub(idle) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => {
                    self.suspend();
                    return;
                }
            }
        }
        let (frame, sound, started, finished) = {
            let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (s.frame.take(), s.audio.take(), s.started, s.finished)
        };
        if let Some(img) = frame {
            match &mut self.texture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("rustcord-video", img, egui::TextureOptions::LINEAR)),
            }
        }
        if let Some((channels, rate, rx)) = sound {
            if let (Some(channels), Some(rate)) = (std::num::NonZero::new(channels), std::num::NonZero::new(rate)) {
                let source = StreamSource { rx, ctl: self.ctl.clone(), current: Vec::new().into_iter(), channels, rate, held: None, exact: true, gen: 0 };
                match audio.open_source_sink(source) {
                    Ok(sink) => {
                        sink.set_volume(self.gain());
                        self.sink = Some(sink);
                        self.audio_started = false;
                    }
                    // No output device: picture only.
                    Err(e) => log::debug!("video: no audio for {}: {e}", crate::net_images::log_url(&self.url)),
                }
            }
        }
        if let Some(sink) = &self.sink {
            let paused = self.ctl.paused.load(Ordering::Relaxed);
            if started && !self.audio_started && !paused {
                self.audio_started = true;
                sink.play();
            }
            // follow the videos state every frame, not just on the edges
            // otherwise a replay/seek after the end gets repaused by the stale finished flag and never resumes
            if self.audio_started {
                let want_paused = paused || finished;
                if want_paused != sink.is_paused() {
                    if want_paused {
                        sink.pause();
                    } else {
                        sink.play();
                    }
                }
            }
        }
    }

    /// The picture's size, once there is one.
    pub fn picture_size(&self) -> Option<egui::Vec2> {
        self.texture.as_ref().map(|t| t.size_vec2())
    }

    /// Draw the picture, as big as fits in the middle of `area`.
    pub fn paint_picture(&self, ui: &egui::Ui, area: egui::Rect, rounding: f32) {
        let Some(tex) = &self.texture else { return };
        let ts = tex.size_vec2();
        let scale = (area.width() / ts.x).min(area.height() / ts.y);
        egui::Image::from_texture(tex).rounding(rounding).paint_at(ui, egui::Rect::from_center_size(area.center(), ts * scale));
    }

    /// Play / pause (a finished video starts over).
    pub fn toggle(&mut self) {
        if let Some((st, finished, local)) = self.suspended.take() {
            self.resume(if finished { 0.0 } else { st.position }, false, local);
            return;
        }
        let finished = self.shared.lock().map(|s| s.finished).unwrap_or(false);
        if finished {
            // clear it now so pump() doesnt repause the sound in the gap before the video thread notices the seek
            if let Ok(mut s) = self.shared.lock() {
                s.finished = false;
            }
            self.ctl.paused.store(false, Ordering::Relaxed);
            self.seek_to(0.0);
            if let Some(s) = &self.sink {
                s.play();
            }
            return;
        }
        let paused = !self.ctl.paused.load(Ordering::Relaxed);
        self.ctl.paused.store(paused, Ordering::Relaxed);
        self.ctl.wake();
        // The picture's clock stops with it (a new one starts at the next
        // frame shown).
        if paused {
            self.ctl.set_clock(None);
        }
        if let Some(s) = self.sink.as_ref().filter(|_| self.audio_started) {
            if paused {
                s.pause();
            } else {
                s.play();
            }
        }
    }

    /// Jump to `fraction` (0–1) of the video.
    pub fn seek(&mut self, fraction: f32) {
        if let Some((st, finished, local)) = self.suspended.take() {
            let Some(d) = st.duration else {
                self.suspended = Some((st, finished, local));
                return;
            };
            // Seeking a stopped video shows that picture and stays paused.
            self.resume(d * fraction.clamp(0.0, 1.0) as f64, true, local);
            return;
        }
        let Some(d) = self.shared.lock().ok().and_then(|s| s.duration) else { return };
        self.seek_to(d * fraction.clamp(0.0, 1.0) as f64);
    }

    fn seek_to(&mut self, secs: f64) {
        // The sound falls silent now and resumes when the picture gets there.
        self.ctl.audio_gen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut s) = self.ctl.seek.lock() {
            *s = Some(secs);
        }
        if let Ok(mut s) = self.shared.lock() {
            s.position = secs;
        }
        self.ctl.wake();
    }

    /// What the sound plays at: Discord's curve over the slider.
    fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            crate::audio::amplitude(self.volume)
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        // Unmuting a slider pulled all the way down brings the sound back.
        if !self.muted && self.volume <= 0.0 {
            self.volume = 1.0;
        }
        if let Some(s) = &self.sink {
            s.set_volume(self.gain());
        }
    }

    /// The volume slider: at the bottom it mutes, anywhere above unmutes.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.muted = self.volume <= 0.0;
        if let Some(s) = &self.sink {
            s.set_volume(self.gain());
        }
    }
}

/// Where downloaded copies go when a video can't be streamed.
fn temp_dir() -> Option<std::path::PathBuf> {
    Some(crate::paths::cache_dir()?.join("video-tmp"))
}

/// Remove leftover downloaded copies (at start, and before a new one).
pub fn clear_temp() {
    if let Some(dir) = temp_dir() {
        crate::cache::remove_tree(&dir);
    }
}

/// A downloaded copy stops here (Discord's biggest uploads are 500 MB).
const MAX_VIDEO_DOWNLOAD: u64 = 1024 * 1024 * 1024;

/// The temporary copy's extension: the link's, when it is a video format
/// Windows plays (it picks the reader by it), else mp4. Never anything else.
pub(crate) fn video_extension(url: &str) -> &'static str {
    let ext = url.split(['?', '#']).next().and_then(|p| p.rsplit('.').next()).unwrap_or_default().to_ascii_lowercase();
    ["mp4", "m4v", "mov", "webm", "mkv", "avi"].into_iter().find(|e| *e == ext).unwrap_or("mp4")
}

/// Why a video couldn't be downloaded.
enum DownloadError {
    /// Its address answered 404 or 410: the file is gone (a deleted post,
    /// or a link that expired at the site Discord's proxy fetches from).
    Gone,
    Failed(String),
}

impl From<String> for DownloadError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

impl From<&str> for DownloadError {
    fn from(e: &str) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Download `url` to a temporary file, in pieces (never whole in memory).
fn download_to_file(url: &str, stop: &AtomicBool) -> Result<String, DownloadError> {
    use std::io::Write;
    let dir = temp_dir().ok_or("no cache folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{:016x}.{}", rand::random::<u64>(), video_extension(url)));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    // (Errors without the address: attachment links are signed.)
    rt.block_on(async {
        let r = reqwest::get(url).await.map_err(|e| e.without_url().to_string())?;
        if matches!(r.status(), reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE) {
            return Err(DownloadError::Gone);
        }
        let mut r = r.error_for_status().map_err(|e| e.without_url().to_string())?;
        let mut file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut written = 0u64;
        while let Some(piece) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
            if stop.load(Ordering::Relaxed) {
                return Err(DownloadError::Failed("stopped".to_string()));
            }
            written += piece.len() as u64;
            if written > MAX_VIDEO_DOWNLOAD {
                return Err(DownloadError::Failed("the video is too big to download".to_string()));
            }
            file.write_all(&piece).map_err(|e| e.to_string())?;
        }
        Ok::<(), DownloadError>(())
    })?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(not(target_os = "linux"))]
fn run(url: &str, local: Option<String>, shared: &Arc<Mutex<Shared>>, ctl: &Arc<Ctl>, ctx: &egui::Context) -> Result<(), String> {
    // Stream it; if Windows can't open the address itself, fall back to a
    // downloaded copy on disk (or the one already downloaded before a suspend).
    let mut source = local.unwrap_or_else(|| url.to_string());
    let mut audio_running = false;
    loop {
        if !audio_running {
            audio_running = true;
            spawn_audio(source.clone(), shared.clone(), ctl.clone());
        }
        match play_once(&source, shared, ctl, ctx) {
            Ok(()) => {}
            Err(e) => {
                let never_started = shared.lock().map(|s| !s.started).unwrap_or(false);
                if never_started && source == url && !ctl.stop.load(Ordering::Relaxed) {
                    log::info!("video: couldn't stream ({e}); downloading it instead");
                    clear_temp();
                    source = download_to_file(url, &ctl.stop).map_err(|e| match e {
                        DownloadError::Gone => crate::i18n::tr("This video is no longer available.").to_string(),
                        DownloadError::Failed(e) => crate::i18n::trf("Couldn't load the video: {e}", &[("e", &e)]),
                    })?;
                    if let Ok(mut s) = shared.lock() {
                        s.local = Some(source.clone());
                    }
                    audio_running = false;
                    continue;
                }
                return Err(crate::i18n::trf("Couldn't play the video: {e}", &[("e", &e)]));
            }
        }
        if ctl.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The end: wait for a replay (a seek).
        if let Ok(mut s) = shared.lock() {
            s.finished = true;
            s.loading = false;
        }
        ctl.set_clock(None);
        ctx.request_repaint();
        ctl.wait_while(|| !ctl.stop.load(Ordering::Relaxed) && !ctl.seek.lock().map(|s| s.is_some()).unwrap_or(false));
        if ctl.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Ok(mut s) = shared.lock() {
            s.finished = false;
        }
    }
}

/// The sound thread: decodes blocks into a small queue the audio output
/// drains; a full queue (paused, or simply ahead) makes it wait.
#[cfg(windows)]
fn spawn_audio(source: String, shared: Arc<Mutex<Shared>>, ctl: Arc<Ctl>) {
    let _ = std::thread::Builder::new().name("rustcord-video-audio".into()).spawn(move || {
        let (tx, rx) = sync_channel::<Block>(AUDIO_QUEUE);
        let mut rx = Some(rx);
        let gen = std::cell::Cell::new(ctl.audio_gen.load(Ordering::Relaxed));
        let stopped = || ctl.stop.load(Ordering::Relaxed);
        let mut seek = || {
            let (secs, g) = ctl.audio_seek.lock().ok()?.take()?;
            gen.set(g);
            Some((secs * 10_000_000.0) as i64)
        };
        let mut on_format = |channels: u16, rate: u32| {
            if let (Some(rx), Ok(mut s)) = (rx.take(), shared.lock()) {
                s.audio = Some((channels, rate, rx));
            }
        };
        let send = |tx: &SyncSender<Block>, mut block: Block| -> bool {
            // Wait for room without blocking for good (stop / seek stay prompt).
            loop {
                if stopped() {
                    return false;
                }
                match tx.try_send(block) {
                    Ok(()) => return true,
                    Err(std::sync::mpsc::TrySendError::Full(b)) => {
                        // A seek is waiting: this block is stale anyway.
                        if ctl.audio_seek.lock().map(|s| s.is_some()).unwrap_or(false) {
                            return true;
                        }
                        block = b;
                        // Paused, the queue stays full: sleep until play,
                        // a seek or stop rather than checking back.
                        ctl.wait_while(|| ctl.paused.load(Ordering::Relaxed) && !stopped() && !ctl.audio_seek.lock().map(|s| s.is_some()).unwrap_or(false));
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
                }
            }
        };
        let mut on_chunk = |ts: i64, pcm: Vec<f32>| {
            if stopped() {
                return false;
            }
            if pcm.is_empty() {
                return true;
            }
            send(&tx, (gen.get(), ts as f64 / 10_000_000.0, pcm))
        };
        if let Err(e) = crate::video::mp4_audio_stream(crate::video::MediaSrc::Url(&source), &mut seek, &mut on_format, &mut on_chunk) {
            log::warn!("video: no sound ({e})");
        }
    });
}

#[cfg(not(any(windows, target_os = "linux")))]
fn spawn_audio(_: String, _: Arc<Mutex<Shared>>, _: Arc<Ctl>) {}

/// Decode from the start (or the pending seek) to the end, at real speed.
#[cfg(windows)]
fn play_once(source: &str, shared: &Arc<Mutex<Shared>>, ctl: &Arc<Ctl>, ctx: &egui::Context) -> Result<(), String> {
    use std::cell::Cell;
    // (wall clock, video time) that frames are paced against.
    let clock: Cell<Option<(Instant, f64)>> = Cell::new(None);
    // After a seek: frames before this are decoded but not shown, and the
    // sound restarts at the first one that is.
    let skip_until = Cell::new(0.0f64);
    let sync_audio = Cell::new(false);
    let stopped = || ctl.stop.load(Ordering::Relaxed);
    let seek_pending = || ctl.seek.lock().map(|s| s.is_some()).unwrap_or(false);
    let mut seek = || {
        let s = ctl.seek.lock().ok()?.take()?;
        clock.set(None);
        ctl.set_clock(None);
        skip_until.set(s);
        sync_audio.set(true);
        Some((s * 10_000_000.0) as i64)
    };
    let mut on_duration = |d: i64| {
        if let Ok(mut s) = shared.lock() {
            s.duration = Some(d as f64 / 10_000_000.0);
        }
    };
    let mut on_frame = |ts: i64, img: ColorImage| {
        if stopped() {
            return false;
        }
        let secs = ts as f64 / 10_000_000.0;
        if secs + 0.02 < skip_until.get() {
            return true;
        }
        if sync_audio.replace(false) {
            if let Ok(mut a) = ctl.audio_seek.lock() {
                *a = Some((secs, ctl.audio_gen.load(Ordering::Relaxed)));
            }
            ctl.wake();
        }
        let (t0, s0) = match clock.get() {
            Some(c) => c,
            None => {
                let c = (Instant::now(), secs);
                clock.set(Some(c));
                c
            }
        };
        // Wait for this frame's time (in short naps, so stop / seek are prompt).
        let due = Duration::from_secs_f64((secs - s0).max(0.0));
        while t0.elapsed() < due {
            if stopped() {
                return false;
            }
            if seek_pending() {
                return true;
            }
            std::thread::sleep((due - t0.elapsed().min(due)).min(Duration::from_millis(15)));
        }
        // The sound follows this clock (not while paused: it is paused too).
        if let Ok(mut c) = ctl.clock.lock() {
            *c = (!ctl.paused.load(Ordering::Relaxed)).then_some((t0, s0));
        }
        if let Ok(mut s) = shared.lock() {
            s.loading = false;
            s.started = true;
            s.frame = Some(img);
            s.position = secs;
        }
        ctx.request_repaint();
        // Paused: hold this frame.
        if ctl.paused.load(Ordering::Relaxed) {
            ctl.wait_while(|| ctl.paused.load(Ordering::Relaxed) && !stopped() && !seek_pending());
            clock.set(None);
        }
        !stopped()
    };
    crate::video::mp4_frames_ctl(crate::video::MediaSrc::Url(source), &fit, &mut seek, &mut on_duration, &mut on_frame)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn play_once(_: &str, _: &Arc<Mutex<Shared>>, _: &Arc<Ctl>, _: &egui::Context) -> Result<(), String> {
    Err(crate::i18n::tr("Videos play on Windows only for now.").into())
}

/// Is this attachment a video Discord would play inline?
pub fn is_video(filename: &str, content_type: Option<&str>) -> bool {
    if content_type.is_some_and(|c| c.starts_with("video/")) {
        return true;
    }
    let f = filename.to_ascii_lowercase();
    [".mp4", ".mov", ".webm", ".m4v"].iter().any(|e| f.ends_with(e))
}

/// "1:05" / "1:02:03".
pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;

    /// A mono sound at 100 samples a second, fed from `rx`.
    fn source(rx: Receiver<Block>, ctl: &Arc<Ctl>) -> StreamSource {
        let one = std::num::NonZero::new(1).unwrap();
        let rate = std::num::NonZero::new(100).unwrap();
        StreamSource { rx, ctl: ctl.clone(), current: Vec::new().into_iter(), channels: one, rate, held: None, exact: true, gen: 0 }
    }

    #[test]
    fn sound_close_to_the_picture_plays_on_and_further_off_is_put_back_in_step() {
        assert_eq!(step(0.1, false), Step::Play);
        assert_eq!(step(-0.1, false), Step::Play);
        assert_eq!(step(0.5, false), Step::Skip(0.5));
        assert_eq!(step(-0.5, false), Step::Wait);
        // While a correction is under way, any gap is closed.
        assert_eq!(step(0.01, true), Step::Skip(0.01));
        assert_eq!(step(-0.01, true), Step::Wait);
        assert_eq!(step(0.0, true), Step::Play);
    }

    #[test]
    fn a_sound_that_is_ready_late_starts_where_the_picture_is() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        ctl.set_clock(Some((Instant::now(), 35.0)));
        for i in 0..5 {
            tx.send((0, i as f64 * 10.0, vec![(i + 1) as f32; 1000])).unwrap();
        }
        let mut src = source(rx, &ctl);
        // The three blocks before the picture are cut whole, the one it is in from where it is.
        assert_eq!(src.next(), Some(4.0));
        let next = src.by_ref().take(1000).find(|s| *s != 4.0);
        // The block at 40 s waits for the picture.
        assert_eq!(next, Some(0.0));
    }

    #[test]
    fn with_no_clock_the_sound_plays_as_it_comes() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        for i in 0..5 {
            tx.send((0, i as f64 * 10.0, vec![(i + 1) as f32; 1000])).unwrap();
        }
        assert_eq!(source(rx, &ctl).next(), Some(1.0));
    }

    #[test]
    fn sound_from_before_a_seek_is_dropped() {
        let (tx, rx) = sync_channel::<Block>(16);
        let ctl = Arc::new(Ctl::default());
        ctl.audio_gen.store(1, Ordering::Relaxed);
        tx.send((0, 0.0, vec![1.0; 100])).unwrap();
        tx.send((1, 0.0, vec![2.0; 100])).unwrap();
        assert_eq!(source(rx, &ctl).next(), Some(2.0));
    }
}
