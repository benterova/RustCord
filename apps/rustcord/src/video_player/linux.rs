//! The inline player on Linux: one GStreamer `playbin` for picture and sound.
//! It reads the video once, reads ahead, decodes in the chip where there is a
//! V4L2 decoder (else in software, on several cores), plays the sound itself
//! and shows each picture by the sound's clock; a picture that comes too late
//! is left out, and the decoder is told to catch up. Pictures go to the GPU
//! as the decoder made them (see `video_gl`), and the window shows them
//! without running the UI (see `eframe::show_video_frame`).
//!
//! A thread per video steers the pipeline. It sleeps until the UI or
//! GStreamer has something to say.

use super::{download_to_file, DownloadError, VideoState, SUSPEND_FINISHED, SUSPEND_PAUSED};
use crate::audio::AudioPlayer;
use crate::video_gl::{Picture, Slot, Surface, Turn};
use eframe::egui;
use eframe::egui_glow::CallbackFn;
use gstreamer::prelude::*;
use gstreamer::State;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bigger pictures are made this big at most (each way) as they are decoded: the screen shows no more.
const MAX_SIDE: i32 = 1920;
/// Read ahead at most this much of the file (kept in memory), by size and by playing time.
const READ_AHEAD: i32 = 16 << 20;
const READ_AHEAD_FOR: Duration = Duration::from_secs(10);
/// A video starts, or goes on after it ran dry, with this much of that read (percent).
const ENOUGH: i32 = 25;
/// A picture this late is left out.
const TOO_LATE: Duration = Duration::from_millis(40);
/// Out of sight this long, it is paused until it is seen again.
const UNSEEN: Duration = Duration::from_secs(1);
/// How often a playing video looks whether it can still be seen, and the time beside its bar moves.
const LOOK: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Shared {
    position: f64,
    duration: Option<f64>,
    loading: bool,
    finished: bool,
    error: Option<String>,
    /// Out of sight, and so paused.
    away: bool,
    /// Out of sight for so long that everything was closed.
    expired: bool,
    /// The downloaded copy played from, when the address couldn't be streamed.
    local: Option<String>,
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the steering thread is told.
enum Say {
    Pause(bool),
    /// Jump to this many seconds.
    Seek(f64),
    Volume(f64),
    Stop,
    Bus(gstreamer::Message),
}

pub struct VideoPlayer {
    pub url: String,
    shared: Arc<Mutex<Shared>>,
    slot: Arc<Slot>,
    surface: Arc<Surface>,
    /// The surface's paint callbacks, by corner rounding (the chat's, full screen's).
    callbacks: RefCell<Vec<(f32, Arc<CallbackFn>)>>,
    say: Sender<Say>,
    focused: Arc<AtomicBool>,
    paused: bool,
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

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        let _ = self.say.send(Say::Stop);
        self.surface.release();
    }
}

/// What the UI and the decoder's threads need of one run of the player.
struct Worker {
    shared: Arc<Mutex<Shared>>,
    slot: Arc<Slot>,
    focused: Arc<AtomicBool>,
    ctx: egui::Context,
    say: Sender<Say>,
}

impl VideoPlayer {
    /// Start playing `url`.
    pub fn start(ctx: &egui::Context, url: String, muted: bool, volume: f32) -> Self {
        let slot = Arc::new(Slot::default());
        let surface = Surface::new(slot.clone());
        Self::launch(ctx, url, muted, volume, None, false, None, slot, surface)
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(ctx: &egui::Context, url: String, muted: bool, volume: f32, at: Option<f64>, paused: bool, local: Option<String>, slot: Arc<Slot>, surface: Arc<Surface>) -> Self {
        let shared = Arc::new(Mutex::new(Shared { loading: true, position: at.unwrap_or(0.0), local: local.clone(), ..Default::default() }));
        let (say, hear) = channel();
        let focused = Arc::new(AtomicBool::new(true));
        slot.mark_seen();
        let worker = Worker { shared: shared.clone(), slot: slot.clone(), focused: focused.clone(), ctx: ctx.clone(), say: say.clone() };
        let mut player = Self {
            url: url.clone(),
            shared,
            slot,
            surface,
            callbacks: RefCell::default(),
            say,
            focused,
            paused,
            muted,
            volume: volume.clamp(0.0, 1.0),
            fullscreen: false,
            ctx: ctx.clone(),
            idle_since: None,
            suspended: None,
        };
        player.tell_volume();
        let _ = std::thread::Builder::new().name("rustcord-video".into()).spawn(move || {
            if let Err(e) = worker.run(&url, local, at, paused, &hear) {
                let mut s = lock(&worker.shared);
                s.error = Some(e);
                s.loading = false;
            }
            worker.ctx.request_repaint();
        });
        player
    }

    /// Whether it is suspended (nothing running, see [`Self::suspend`]).
    pub fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    /// Close a video that sits finished, paused or out of sight: its decoder,
    /// its connection and its sound. The picture it stopped at stays, and play
    /// or a seek starts it again from there ([`Self::resume`]).
    fn suspend(&mut self) {
        let mut st = self.state();
        st.playing = false;
        st.loading = false;
        let (finished, local) = {
            let s = lock(&self.shared);
            (s.finished, s.local.clone())
        };
        let _ = self.say.send(Say::Stop);
        self.surface.release();
        log::info!("video: idle, suspended at {:.1} s ({})", st.position, crate::net_images::log_url(&self.url));
        self.suspended = Some((st, finished, local));
        self.idle_since = None;
    }

    /// A suspended video, running again at `at` (seconds), paused or not,
    /// from the copy it had downloaded if it had to.
    fn resume(&mut self, at: f64, paused: bool, local: Option<String>) {
        let mut fresh = Self::launch(&self.ctx, self.url.clone(), self.muted, self.volume, (at > 0.0).then_some(at), paused, local, self.slot.clone(), self.surface.clone());
        fresh.fullscreen = self.fullscreen;
        *self = fresh;
    }

    pub fn state(&self) -> VideoState {
        if let Some((st, _, _)) = &self.suspended {
            return VideoState { error: None, ..*st };
        }
        let s = lock(&self.shared);
        VideoState { playing: !self.paused && !s.finished && s.error.is_none(), loading: s.loading, position: s.position, duration: s.duration, error: s.error.clone() }
    }

    /// Once a UI frame: close it when it has been idle for long, and keep its controls up to date.
    pub fn pump(&mut self, ctx: &egui::Context, _: &mut AudioPlayer) {
        self.focused.store(ctx.input(|i| i.focused), Ordering::Relaxed);
        if self.suspended.is_some() {
            return;
        }
        let st = self.state();
        let (away, expired, finished) = {
            let s = lock(&self.shared);
            (s.away, s.expired, s.finished)
        };
        if expired {
            self.suspend();
            return;
        }
        if st.playing || st.loading || st.error.is_some() {
            self.idle_since = None;
            if st.playing && !away {
                ctx.request_repaint_after(LOOK);
            }
            return;
        }
        let idle = self.idle_since.get_or_insert_with(Instant::now).elapsed();
        match (if finished { SUSPEND_FINISHED } else { SUSPEND_PAUSED }).checked_sub(idle) {
            Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
            _ => self.suspend(),
        }
    }

    /// The picture's size, once there is one.
    pub fn picture_size(&self) -> Option<egui::Vec2> {
        self.slot.size().map(|[w, h]| egui::vec2(w, h))
    }

    /// Draw the picture, as big as fits in the middle of `area`.
    pub fn paint_picture(&self, ui: &egui::Ui, area: egui::Rect, rounding: f32) {
        // (Scrolled away, it isn't drawn, which is how the player knows.)
        if !ui.is_rect_visible(area) {
            return;
        }
        self.slot.mark_seen();
        let Some(size) = self.picture_size() else { return };
        let scale = (area.width() / size.x).min(area.height() / size.y);
        let rect = egui::Rect::from_center_size(area.center(), size * scale);
        let mut callbacks = self.callbacks.borrow_mut();
        let callback = match callbacks.iter().find(|(r, _)| *r == rounding) {
            Some((_, c)) => c.clone(),
            None => {
                let c = self.surface.callback(rounding);
                callbacks.push((rounding, c.clone()));
                c
            }
        };
        ui.painter().add(egui::PaintCallback { rect, callback });
    }

    /// Play / pause (a finished video starts over).
    pub fn toggle(&mut self) {
        if let Some((st, finished, local)) = self.suspended.take() {
            self.resume(if finished { 0.0 } else { st.position }, false, local);
            return;
        }
        if lock(&self.shared).finished {
            self.seek_to(0.0);
            self.paused = false;
        } else {
            self.paused = !self.paused;
        }
        let _ = self.say.send(Say::Pause(self.paused));
    }

    /// Jump to `fraction` (0–1) of the video.
    pub fn seek(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0) as f64;
        if let Some((st, finished, local)) = self.suspended.take() {
            match st.duration {
                // Seeking a stopped video shows that picture and stays paused.
                Some(d) => self.resume(d * fraction, true, local),
                None => self.suspended = Some((st, finished, local)),
            }
            return;
        }
        let duration = lock(&self.shared).duration;
        if let Some(d) = duration {
            self.seek_to(d * fraction);
        }
    }

    fn seek_to(&mut self, secs: f64) {
        {
            let mut s = lock(&self.shared);
            s.position = secs;
            s.finished = false;
        }
        let _ = self.say.send(Say::Seek(secs));
    }

    /// What the sound plays at: Discord's curve over the slider.
    fn tell_volume(&mut self) {
        let gain = if self.muted { 0.0 } else { crate::audio::amplitude(self.volume) };
        let _ = self.say.send(Say::Volume(gain as f64));
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        // Unmuting a slider pulled all the way down brings the sound back.
        if !self.muted && self.volume <= 0.0 {
            self.volume = 1.0;
        }
        self.tell_volume();
    }

    /// The volume slider: at the bottom it mutes, anywhere above unmutes.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.muted = self.volume <= 0.0;
        self.tell_volume();
    }
}

/// How a run of the pipeline ended.
enum End {
    Stopped,
    /// It broke; whether the chip's decoder was in it.
    Broken { why: String, hardware: bool },
}

/// What the player is asked for, across restarts of the pipeline.
struct Wish {
    paused: bool,
    seek: Option<f64>,
    volume: f64,
}

/// Decode in software from now on (this run of RustCord): the chip's decoder,
/// or the way its pictures get on screen, didn't work.
fn software_only(why: &str) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    log::info!("video: decoding in software ({why})");
    for f in gstreamer::Registry::get().features(gstreamer::ElementFactory::static_type()) {
        if is_chip_decoder(&f.name()) {
            f.set_rank(gstreamer::Rank::NONE);
        }
    }
}

/// GStreamer's elements for the kernel's video decoders (`v4l2h264dec`…).
pub(crate) fn is_chip_decoder(name: &str) -> bool {
    name.starts_with("v4l2") && name.ends_with("dec")
}

impl Worker {
    fn run(&self, url: &str, local: Option<String>, at: Option<f64>, paused: bool, hear: &Receiver<Say>) -> Result<(), String> {
        crate::video::gst_init()?;
        if !crate::video_gl::shows_dma_buffers() {
            software_only("its pictures can't be shown without a copy");
        } else if std::env::var_os("RUSTCORD_VIDEO_SOFTWARE").is_some() {
            software_only("RUSTCORD_VIDEO_SOFTWARE is set");
        }
        let mut source = local.unwrap_or_else(|| url.to_string());
        let mut wish = Wish { paused, seek: at, volume: 1.0 };
        loop {
            let pipeline = Pipeline::new(&source, self, wish.seek.is_some())?;
            let end = self.steer(&pipeline, &mut wish, hear);
            pipeline.close(&self.slot);
            let (why, hardware) = match end {
                End::Stopped => return Ok(()),
                End::Broken { why, hardware } => (why, hardware),
            };
            let started = self.slot.arrived.load(Ordering::Relaxed) > pipeline.arrived_before;
            if hardware {
                software_only(&why);
                self.slot.refused.store(false, Ordering::Relaxed);
                if wish.seek.is_none() {
                    wish.seek = Some(lock(&self.shared).position).filter(|p| *p > 0.0);
                }
            } else if !started && source == url && url.starts_with("http") {
                log::info!("video: couldn't stream ({why}); downloading it instead");
                super::clear_temp();
                source = self.download(url, &mut wish, hear)?;
                if source.is_empty() {
                    return Ok(());
                }
                lock(&self.shared).local = Some(source.clone());
            } else {
                return Err(crate::i18n::trf("Couldn't play the video: {e}", &[("e", &why)]));
            }
            lock(&self.shared).loading = true;
        }
    }

    /// The whole file, into a temporary one (its path; empty when the player was closed meanwhile).
    fn download(&self, url: &str, wish: &mut Wish, hear: &Receiver<Say>) -> Result<String, String> {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let job = scope.spawn(|| download_to_file(url, &stop));
            while !job.is_finished() {
                match hear.recv_timeout(Duration::from_millis(100)) {
                    Ok(Say::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    Ok(say) => wish.hear(say),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
            let done = job.join().map_err(|_| "the download broke off".to_string())?;
            if stop.load(Ordering::Relaxed) {
                return Ok(String::new());
            }
            done.map_err(|e| match e {
                DownloadError::Gone => crate::i18n::tr("This video is no longer available.").to_string(),
                DownloadError::Failed(e) => crate::i18n::trf("Couldn't load the video: {e}", &[("e", &e)]),
            })
        })
    }

    /// Run the pipeline as the player is told, until it is closed or breaks.
    fn steer(&self, p: &Pipeline, wish: &mut Wish, hear: &Receiver<Say>) -> End {
        let broken = |why: &str| End::Broken { why: why.to_string(), hardware: p.hardware.load(Ordering::Relaxed) };
        // Getting ready (the start, a seek): GStreamer says when it is done.
        let mut busy = true;
        // Too little has been read ahead: it waits. (From the start, for what
        // is streamed; a file on disk has no such messages.)
        let mut starved = p.streamed;
        let mut finished = false;
        let mut away: Option<Away> = None;
        let mut state = State::Paused;
        let mut looked = (Instant::now(), 0, 0);
        p.set_volume(wish.volume);
        if p.bin.set_state(State::Paused).is_err() {
            return broken("it can't be opened");
        }
        loop {
            if !busy {
                if let Some(at) = wish.seek.take() {
                    finished = false;
                    if p.seek(at) {
                        busy = true;
                        self.set_loading(true);
                    }
                }
            }
            if !busy {
                let want = if wish.paused || starved || finished || away.is_some() { State::Paused } else { State::Playing };
                if want != state {
                    if p.bin.set_state(want).is_err() {
                        return broken("it can't be played");
                    }
                    state = want;
                    looked = (Instant::now(), self.slot.arrived.load(Ordering::Relaxed), self.slot.shown.load(Ordering::Relaxed));
                }
            }
            // At rest nothing wakes this thread but a word from the UI or GStreamer.
            let wait = if state == State::Playing || away.is_some() || busy { LOOK } else { Duration::from_secs(3600) };
            match hear.recv_timeout(wait) {
                Ok(Say::Stop) | Err(RecvTimeoutError::Disconnected) => return End::Stopped,
                Ok(Say::Volume(v)) => {
                    wish.volume = v;
                    p.set_volume(v);
                }
                Ok(Say::Bus(message)) => match message.view() {
                    gstreamer::MessageView::Error(e) => {
                        // (GStreamer's own words can carry the address: only its kind of error is told.)
                        log::warn!("video: {} failed: {:?}", message.src().map(|s| s.name().to_string()).unwrap_or_default(), e.error().kind::<gstreamer::StreamError>());
                        return broken("the video can't be read or decoded");
                    }
                    gstreamer::MessageView::Eos(_) if wish.seek.is_none() && !busy => {
                        finished = true;
                        let mut s = lock(&self.shared);
                        s.finished = true;
                        s.loading = false;
                        if let Some(d) = s.duration {
                            s.position = d;
                        }
                        drop(s);
                        self.ctx.request_repaint();
                    }
                    gstreamer::MessageView::AsyncDone(_) => {
                        busy = false;
                        self.set_loading(starved);
                        if let Some(d) = p.duration() {
                            lock(&self.shared).duration = Some(d);
                        }
                        self.ctx.request_repaint();
                    }
                    gstreamer::MessageView::DurationChanged(_) => {
                        if let Some(d) = p.duration() {
                            lock(&self.shared).duration = Some(d);
                        }
                    }
                    gstreamer::MessageView::Buffering(b) => {
                        let now = b.percent() < if starved { ENOUGH } else { 2 };
                        if now != starved {
                            starved = now;
                            self.set_loading(starved || busy);
                        }
                    }
                    gstreamer::MessageView::Qos(q) => {
                        if let gstreamer::GenericFormattedValue::Buffers(Some(n)) = q.stats().1 {
                            p.dropped.fetch_max(*n, Ordering::Relaxed);
                        }
                    }
                    _ => {}
                },
                Ok(say) => wish.hear(say),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.slot.refused.load(Ordering::Relaxed) {
                return End::Broken { why: "its pictures can't be shown without a copy".into(), hardware: true };
            }
            // Can it be seen?
            match &away {
                None if state == State::Playing => {
                    let (since, arrived, shown) = looked;
                    let unseen = self.slot.unseen_for().is_some_and(|t| t > UNSEEN);
                    let mut hidden = false;
                    if since.elapsed() > 2 * UNSEEN {
                        let now = (self.slot.arrived.load(Ordering::Relaxed), self.slot.shown.load(Ordering::Relaxed));
                        // Another app is in front: the screen takes hardly any of the window's frames.
                        hidden = !self.focused.load(Ordering::Relaxed) && now.0 - arrived >= 15 && now.1 - shown <= 3;
                        looked = (Instant::now(), now.0, now.1);
                    }
                    if unseen || hidden {
                        log::debug!("video: out of sight, paused");
                        away = Some(Away { since: Instant::now(), hidden });
                        lock(&self.shared).away = true;
                    }
                }
                Some(a) => {
                    let back = if a.hidden { self.focused.load(Ordering::Relaxed) } else { self.slot.unseen_for().is_some_and(|t| t < LOOK) };
                    if back {
                        away = None;
                        lock(&self.shared).away = false;
                        self.ctx.request_repaint();
                    } else if a.since.elapsed() > SUSPEND_PAUSED {
                        lock(&self.shared).expired = true;
                        return End::Stopped;
                    }
                }
                _ => {}
            }
        }
    }

    fn set_loading(&self, loading: bool) {
        let mut s = lock(&self.shared);
        if s.loading != loading {
            s.loading = loading;
            drop(s);
            self.ctx.request_repaint();
        }
    }
}

/// Since when a video has been out of sight, and whether because its window is.
struct Away {
    since: Instant,
    hidden: bool,
}

impl Wish {
    fn hear(&mut self, say: Say) {
        match say {
            Say::Pause(paused) => self.paused = paused,
            Say::Seek(at) => self.seek = Some(at),
            Say::Volume(v) => self.volume = v,
            Say::Stop | Say::Bus(_) => {}
        }
    }
}

/// The running `playbin`.
struct Pipeline {
    bin: gstreamer::Element,
    /// From the network, not a file.
    streamed: bool,
    /// The chip's decoder is in it.
    hardware: Arc<AtomicBool>,
    /// A jump comes before anything is shown: the pictures until then are not wanted.
    hold: Arc<AtomicBool>,
    /// Pictures left out because they came too late.
    dropped: AtomicU64,
    decoder: Arc<Mutex<String>>,
    arrived_before: u64,
    shown_before: u64,
}

const CANT_BUILD: &str = "GStreamer couldn't build the playback pipeline";

fn element(name: &str) -> Result<gstreamer::Element, String> {
    gstreamer::ElementFactory::make(name).build().map_err(|_| CANT_BUILD.to_string())
}

impl Pipeline {
    fn new(source: &str, w: &Worker, jump_first: bool) -> Result<Self, String> {
        let bin = element("playbin")?;
        let hold = Arc::new(AtomicBool::new(jump_first));
        let hardware = Arc::new(AtomicBool::new(false));
        let decoder = Arc::new(Mutex::new(String::new()));
        if let Some(b) = bin.downcast_ref::<gstreamer::Bin>() {
            let (hardware, decoder) = (hardware.clone(), decoder.clone());
            b.connect_deep_element_added(move |_, _, e| {
                let Some(factory) = e.factory() else { return };
                if factory.has_type(gstreamer::ElementFactoryType::DECODER | gstreamer::ElementFactoryType::MEDIA_VIDEO) {
                    *decoder.lock().unwrap_or_else(|e| e.into_inner()) = factory.name().to_string();
                }
                if is_chip_decoder(&factory.name()) {
                    hardware.store(true, Ordering::Relaxed);
                    // Its pictures as DMA-BUFs, for the GPU.
                    if e.has_property("capture-io-mode") {
                        e.set_property_from_str("capture-io-mode", "dmabuf");
                    }
                }
            });
        }
        bin.set_property("uri", crate::video::gst_uri(source));
        // (No subtitles, and no picture filters GStreamer would add on its own.)
        bin.set_property_from_str("flags", "video+audio+soft-volume+native-video+buffering");
        // (Not `ring-buffer-max-size`: in GStreamer 1.26 it can hand a WebM video's reader wrong bytes, which even aborts the program.)
        bin.set_property("buffer-size", READ_AHEAD);
        bin.set_property("buffer-duration", READ_AHEAD_FOR.as_nanos() as i64);
        bin.set_property("video-sink", Self::picture_sink(w, hold.clone())?);
        if let Some(bus) = bin.bus() {
            let say = w.say.clone();
            bus.set_sync_handler(move |_, message| {
                let _ = say.send(Say::Bus(message.clone()));
                gstreamer::BusSyncReply::Drop
            });
        }
        Ok(Self {
            bin,
            streamed: source.starts_with("http"),
            hardware,
            hold,
            dropped: AtomicU64::new(0),
            decoder,
            arrived_before: w.slot.arrived.load(Ordering::Relaxed),
            shown_before: w.slot.shown.load(Ordering::Relaxed),
        })
    }

    /// Where the pictures go: into the slot, each at its time.
    fn picture_sink(w: &Worker, hold: Arc<AtomicBool>) -> Result<gstreamer::Element, String> {
        let fail = |_| CANT_BUILD.to_string();
        // Only for what the GPU can't take as it is (10-bit colour, 4K): else it passes pictures through untouched.
        let convert = element("videoconvertscale")?;
        convert.set_property("n-threads", 4u32);
        let caps = gstreamer::Caps::builder("video/x-raw")
            .field("format", gstreamer::List::new(["NV12", "I420"]))
            .field("width", gstreamer::IntRange::new(1, MAX_SIDE))
            .field("height", gstreamer::IntRange::new(1, MAX_SIDE))
            .build();
        let sink = gstreamer_app::AppSink::builder().caps(&caps).sync(true).qos(true).max_lateness(TOO_LATE.as_nanos() as i64).max_buffers(1).enable_last_sample(false).build();
        let turn = Arc::new(Mutex::new(Turn::default()));
        if let Some(pad) = sink.static_pad("sink") {
            let turn = turn.clone();
            pad.add_probe(gstreamer::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(event) = info.event() {
                    if let gstreamer::EventView::Tag(t) = event.view() {
                        if let Some(tag) = t.tag().get::<gstreamer::tags::ImageOrientation>() {
                            *turn.lock().unwrap_or_else(|e| e.into_inner()) = Turn::from_tag(tag.get());
                        }
                    }
                }
                gstreamer::PadProbeReturn::Ok
            });
        }
        let show = {
            let (slot, shared, ctx) = (w.slot.clone(), w.shared.clone(), w.ctx.clone());
            move |sample: gstreamer::Sample| -> Option<()> {
                if hold.load(Ordering::Relaxed) {
                    return None;
                }
                let info = gstreamer_video::VideoInfo::from_caps(sample.caps()?).ok()?;
                let at = sample.buffer()?.pts();
                let at = match sample.segment()?.downcast_ref::<gstreamer::ClockTime>() {
                    Some(segment) => segment.to_stream_time(at).or(at),
                    None => at,
                };
                let turn = *turn.lock().unwrap_or_else(|e| e.into_inner());
                let first = slot.size().is_none();
                slot.put(Picture { sample, info, turn });
                if let Some(at) = at {
                    lock(&shared).position = at.nseconds() as f64 / 1e9;
                }
                if first {
                    // The UI has to make room for it.
                    ctx.request_repaint();
                }
                eframe::show_video_frame(&ctx);
                Some(())
            }
        };
        let show_first = show.clone();
        sink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                // (Paused, or after a seek: the picture it stands at.)
                .new_preroll(move |sink| {
                    sink.pull_preroll().ok().and_then(&show_first);
                    Ok(gstreamer::FlowSuccess::Ok)
                })
                .new_sample(move |sink| {
                    sink.pull_sample().ok().and_then(&show);
                    Ok(gstreamer::FlowSuccess::Ok)
                })
                .propose_allocation(|_, query| {
                    // Any layout will do, and this many buffers are held here: a
                    // hardware decoder then hands over its own instead of copies.
                    let size = query.get().0.and_then(|c| gstreamer_video::VideoInfo::from_caps(c).ok()).map_or(0, |i| i.size());
                    query.add_allocation_meta::<gstreamer_video::VideoMeta>(None);
                    query.add_allocation_pool(None::<&gstreamer::BufferPool>, size as u32, crate::video_gl::BUFFERS_HELD + 4, 0);
                    true
                })
                .build(),
        );
        let out = gstreamer::Bin::new();
        let sink = sink.upcast::<gstreamer::Element>();
        out.add_many([&convert, &sink]).map_err(fail)?;
        convert.link(&sink).map_err(fail)?;
        let pad = convert.static_pad("sink").ok_or(CANT_BUILD)?;
        out.add_pad(&gstreamer::GhostPad::with_target(&pad).map_err(fail)?).map_err(fail)?;
        Ok(out.upcast())
    }

    fn set_volume(&self, gain: f64) {
        self.bin.set_property("volume", gain);
    }

    fn seek(&self, at: f64) -> bool {
        self.hold.store(false, Ordering::Relaxed);
        let at = gstreamer::ClockTime::from_nseconds((at.max(0.0) * 1e9) as u64);
        self.bin.seek_simple(gstreamer::SeekFlags::FLUSH | gstreamer::SeekFlags::ACCURATE, at).is_ok()
    }

    fn duration(&self) -> Option<f64> {
        let d = self.bin.query_duration::<gstreamer::ClockTime>()?.nseconds() as f64 / 1e9;
        (d > 0.0).then_some(d)
    }

    fn close(&self, slot: &Slot) {
        // (Its buffers first: the decoder closes only when it has them back.)
        slot.clear();
        let _ = self.bin.set_state(State::Null);
        slot.clear();
        if let Some(bus) = self.bin.bus() {
            bus.unset_sync_handler();
        }
        let size = slot.size().unwrap_or_default();
        log::info!(
            "video: closed; {} at {}x{}, {} pictures on time, {} of them on screen, {} too late",
            self.decoder.lock().unwrap_or_else(|e| e.into_inner()),
            size[0],
            size[1],
            slot.arrived.load(Ordering::Relaxed) - self.arrived_before,
            slot.shown.load(Ordering::Relaxed) - self.shown_before,
            self.dropped.load(Ordering::Relaxed),
        );
    }
}
