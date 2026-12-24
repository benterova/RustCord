//! Everything that moves: GIF embeds ("gifv" from Tenor, Klipy, Giphy… are
//! MP4 clips), GIF files, animated emoji, avatars and banners. Each is decoded
//! once in the background (MP4/WebM by Windows' Media Foundation, on Linux by
//! GStreamer; GIF by the image crate), scaled to display size, and served to
//! egui as images under `<url>#vframe=<n>`.
//!
//! All animations share one clock that redraws at most [`TICK_MS`] apart:
//! letting each GIF ask for redraws at its own frame times made the window
//! redraw 100+ times a second with a few on screen.

use eframe::egui::{
    self,
    load::{BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint},
    ColorImage,
};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use gstreamer::prelude::*;
#[cfg(target_os = "linux")]
use gstreamer_video::VideoFrameExt;

const FRAME_TAG: &str = "#vframe=";
/// Frames are scaled down to what Discord shows at most (400×300).
const MAX_W: usize = 400;
const MAX_H: usize = 300;
/// Longer clips keep every n-th frame so memory stays bounded.
const MAX_FRAMES: usize = 150;
/// A thumbnail clip (see [`thumb_key`]) keeps at most this many: a picker
/// plays every tile in view at once.
const MAX_THUMB_FRAMES: usize = 75;
const THUMB_TAG: &str = "@thumb=";
const EFFECT_TAG: &str = "@effect=";
/// Largest size a profile effect layer is decoded to (Discord's are smaller).
const EFFECT_MAX: (usize, usize) = (640, 1100);

/// The key of profile effect layer `url`'s clip decoded for a card `w` px
/// wide (rounded up to 64 so cards of nearly the same size share it): the
/// layer is drawn as wide as the card, so pixels beyond that are never seen.
pub fn effect_key(url: &str, w: f32) -> String {
    let up = ((w.max(64.0) / 64.0).ceil() as usize * 64).min(EFFECT_MAX.0);
    format!("{url}#{EFFECT_TAG}{up}")
}

/// The key of `url`'s clip decoded for a tile `w`×`h` px (rounded up to 32 so
/// a slightly different layout reuses it), with fewer frames kept: a grid
/// of GIFs then costs what its tiles show, not 400×300 a clip.
pub fn thumb_key(url: &str, w: f32, h: f32) -> String {
    let up = |v: f32| ((v.max(32.0) / 32.0).ceil() as usize * 32).min(MAX_W.max(MAX_H));
    format!("{url}{THUMB_TAG}{}x{}", up(w), up(h))
}

/// (largest width, largest height, most frames) a GIF or MP4 clip is decoded to.
fn decode_limits(key: &str) -> (usize, usize, usize) {
    decode_limits_within(key, (MAX_W, MAX_H))
}

/// [`decode_limits`], with `normal` as the size limit when the key isn't a
/// thumbnail's.
fn decode_limits_within(key: &str, normal: (usize, usize)) -> (usize, usize, usize) {
    let fragment = key.rsplit('#').next().unwrap_or("");
    if let Some(w) = fragment.strip_prefix(EFFECT_TAG).and_then(|w| w.parse::<usize>().ok()) {
        // As wide as the card; the height follows the picture's shape.
        return (w.clamp(1, EFFECT_MAX.0), EFFECT_MAX.1, MAX_FRAMES);
    }
    let thumb = fragment.rsplit_once(THUMB_TAG).and_then(|(_, s)| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.trim_end_matches('~').parse().ok()?)));
    match thumb {
        Some((w, h)) => (usize::min(w, MAX_W), usize::min(h, MAX_W), MAX_THUMB_FRAMES),
        None => (normal.0, normal.1, MAX_FRAMES),
    }
}

/// Whether `url`'s clip is decoded, decoding or released (asking for its
/// frames then starts nothing new).
pub fn known(url: &str) -> bool {
    LOADER.get().is_some_and(|l| l.clips.lock().is_ok_and(|c| c.get(clip_key(url).as_ref()).is_some_and(|s| !matches!(s, State::Wanted(..)))))
}
/// One shared animation clock: ~30 redraws a second at most.
const TICK_MS: u64 = 33;
/// How long a clip has to stay in view before its file is fetched and
/// decoded. A channel opening, or a jump to its latest messages, draws the
/// clips it scrolls past for a frame or two: each one's decode (several MB,
/// up to a second of a decoder thread) went ahead, queued in front of the
/// clips that stayed on screen, and was thrown away ten seconds later.
const SETTLE: Duration = Duration::from_millis(100);
/// A clip that hasn't played for this long (scrolled away, no longer hovered,
/// or RustCord isn't the focused window) gives its frames back and keeps only
/// the first, as its still. Its file is in the image cache (memory, then
/// disk), so playing it again costs a decode, not a download.
const IDLE: Duration = Duration::from_secs(10);
/// Frames kept, at most, for clips that are playing or played lately: past
/// it, the clips longest out of view give theirs back sooner. Scrolling
/// through the GIF picker decodes a clip for every tile (1-5 MB each), which
/// over [`IDLE`] reached 170-200 MB. The tiles in view take ~13 MB, and those
/// are always kept (Discord's own picker lets a tile go as soon as it
/// scrolls away). Frames still being decoded count too (see [`InFlight`]).
const KEEP_BYTES: usize = 12 << 20;
/// ...but only clips that last played this long before the latest one did:
/// out of view while others play. A tile scrolled back to shows its first
/// frame until it is decoded again, a fifth of a second. (Nothing plays
/// while RustCord isn't the focused window, and then nothing is let go
/// early.)
const UNSEEN: Duration = Duration::from_millis(250);

/// Decode jobs: (url, file bytes).
static JOBS: OnceLock<Mutex<Sender<(String, Arc<[u8]>)>>> = OnceLock::new();
static CTX: OnceLock<egui::Context> = OnceLock::new();

struct Clip {
    /// Frames kept as they are (small ones: emoji, avatars).
    frames: Vec<Arc<ColorImage>>,
    /// Frames packed and compressed (see [`Frames`]); used when not empty.
    packed: Frames,
    /// When each frame ends, in ms from the start (cumulative).
    ends_ms: Vec<u64>,
}

/// A frame stored the way video stores colour: full-size brightness, colour
/// at half size each way (YUV 4:2:0), 1.5 bytes a pixel instead of RGBA's 4,
/// plus a full-size alpha plane (2.5 bytes) when the frame is see-through.
/// GIF embeds are MP4 clips that already are 4:2:0, so nothing visible is
/// lost there; GIF and WebP files are packed the same way from
/// [`PACK_FROM_PX`] up (a 150-frame clip: ~20 MB instead of ~54 MB). Turned
/// back into RGBA only for the frame being drawn.
struct Packed {
    w: usize,
    h: usize,
    /// Y plane (w × h), then U and V (each ⌈w/2⌉ × ⌈h/2⌉), then alpha (w × h)
    /// for a see-through frame. Colour is premultiplied, as egui keeps it.
    data: Box<[u8]>,
}

/// Frames this big (pixels) and up are packed; smaller ones (emoji, small
/// avatars) stay RGBA: they cost little, and halving their colour would show.
const PACK_FROM_PX: usize = 128 * 128;

/// Packed frames as a clip keeps them: each one as how it differs from the
/// one before (byte by byte), LZ4-compressed, and every [`WHOLE_EVERY`]th
/// whole. From one frame to the next most of a picture stays put (a still
/// background, a slow pan): the differences are mostly zeros, and a clip
/// keeps less than half the bytes (GIF picker clips: 2.2×), losing nothing.
/// Frames are drawn in order, each one a decompression and an addition on
/// top of the one drawn before.
///
/// A clip's compressed frames are one [`Block`] of memory, written as they
/// are decoded: it goes back whole when the clip is let go. Kept a block per
/// frame, they were scattered among the decoder's passing buffers, and a GIF
/// picker scrolled through left 20-50 MB of partly used pages behind for
/// every 24 MB of clips; gathered into one block once decoded, a clip was
/// in memory twice for a moment.
#[derive(Default)]
struct Frames {
    stored: Vec<Stored>,
    /// Every frame's compressed bytes, one after another (see [`Stored::at`]).
    bytes: Block,
    /// The frame added (while decoding) or drawn last, and its index: the
    /// next one is stored or rebuilt from it.
    last: Mutex<Option<(usize, Packed)>>,
}

/// How often a frame is stored whole: a clip drawn out of step (two views
/// of it on clocks of their own) rebuilds at most this many to get to one.
const WHOLE_EVERY: usize = 32;

struct Stored {
    w: usize,
    h: usize,
    /// Where in [`Frames::bytes`] the frame's bytes ([`Packed::data`]) are,
    /// or (`diff`) their difference from the frame before's, LZ4-compressed.
    at: usize,
    lz4_len: usize,
    /// How many bytes that is uncompressed.
    len: usize,
    diff: bool,
}

impl Frames {
    fn push(&mut self, frame: Packed) {
        let i = self.stored.len();
        let last = self.last.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = last.as_ref().filter(|(j, p)| *j + 1 == i && !i.is_multiple_of(WHOLE_EVERY) && (p.w, p.h, p.data.len()) == (frame.w, frame.h, frame.data.len()));
        let (lz4, diff) = match before {
            Some((_, p)) => {
                let d: Vec<u8> = frame.data.iter().zip(p.data.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
                (lz4_flex::block::compress(&d), true)
            }
            None => (lz4_flex::block::compress(&frame.data), false),
        };
        let at = self.bytes.len();
        self.bytes.extend(&lz4);
        self.stored.push(Stored { w: frame.w, h: frame.h, at, lz4_len: lz4.len(), len: frame.data.len(), diff });
        *last = Some((i, frame));
    }

    /// Frame `i`'s compressed bytes.
    fn lz4(&self, i: usize) -> &[u8] {
        let s = &self.stored[i];
        &self.bytes[s.at..s.at + s.lz4_len]
    }

    fn len(&self) -> usize {
        self.stored.len()
    }

    fn is_empty(&self) -> bool {
        self.stored.is_empty()
    }

    fn size(&self) -> Option<[usize; 2]> {
        self.stored.first().map(|s| [s.w, s.h])
    }

    fn byte_size(&self) -> usize {
        let last = self.last.lock().map_or(0, |l| l.as_ref().map_or(0, |(_, p)| p.data.len()));
        self.bytes.len() + last
    }

    /// Frame `i` stored whole, or (`on`) frame `i - 1` turned into frame `i`.
    fn rebuild(&self, i: usize, on: Option<Packed>) -> Packed {
        let s = &self.stored[i];
        // (It can't fail: RustCord compressed it. A frame that did would be black.)
        let bytes = lz4_flex::block::decompress(self.lz4(i), s.len).unwrap_or_default();
        match on {
            Some(mut p) if s.diff && bytes.len() == p.data.len() => {
                for (a, d) in p.data.iter_mut().zip(&bytes) {
                    *a = a.wrapping_add(*d);
                }
                p
            }
            _ => Packed { w: s.w, h: s.h, data: bytes.into_boxed_slice() },
        }
    }

    /// `f` of frame `idx` (clamped), rebuilt from the frame drawn last when
    /// it comes before, else from the whole one before it.
    fn with_frame<R>(&self, idx: usize, f: impl FnOnce(&Packed) -> R) -> R {
        let idx = idx.min(self.len().saturating_sub(1));
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let whole = (0..=idx).rev().find(|&j| !self.stored[j].diff).unwrap_or(0);
        let (mut at, mut frame) = match last.take() {
            Some((j, p)) if (whole..=idx).contains(&j) => (j, p),
            _ => (whole, self.rebuild(whole, None)),
        };
        while at < idx {
            at += 1;
            frame = self.rebuild(at, Some(frame));
        }
        let out = f(&frame);
        *last = Some((at, frame));
        out
    }

    /// These frames as a clip keeps them: only every `n`-th (stored again: a
    /// kept frame's difference was from a frame that goes).
    fn finish(self, n: usize) -> Frames {
        if n <= 1 {
            return self.done();
        }
        let mut out = Frames::default();
        let mut frame = None;
        for i in 0..self.len() {
            let f = self.rebuild(i, frame.take());
            if i % n == 0 {
                out.push(Packed { w: f.w, h: f.h, data: f.data.clone() });
            }
            frame = Some(f);
        }
        drop(self);
        out.done()
    }

    /// No more frames to come: spare room given back, and decoding's last
    /// frame let go (drawing starts from the first).
    fn done(mut self) -> Frames {
        self.bytes.done();
        self.stored.shrink_to_fit();
        Frames { stored: self.stored, bytes: self.bytes, last: Mutex::new(None) }
    }
}

/// A clip's frames in one block of memory that grows as they are added (see
/// [`Frames`]). From [`MAPPED_FROM`] bytes up it is memory of its own from
/// the system, not a block of the allocator's: the allocator keeps a block's
/// page in RAM, once a thread other than the one that allocated it frees it,
/// until that thread next tidies up. Clips are decoded on the animation
/// threads and let go on others, so scrolling through the GIF picker kept
/// the clips let go over the last several seconds in RAM, 20-30 MB. Memory
/// of its own leaves RAM the moment it is freed, from any thread.
enum Block {
    Heap(Vec<u8>),
    Mapped(Mapping),
}

/// From this size up a [`Block`] is a [`Mapping`]; smaller ones (a clip's
/// still frame) aren't worth a system call.
const MAPPED_FROM: usize = 64 << 10;

/// Room a [`Mapping`] sets aside to grow into, at first: more than a GIF
/// picker clip's frames take (a few MB). Only address space: memory is
/// taken as bytes are written.
const MAPPING_ROOM: usize = 32 << 20;

impl Block {
    /// `bytes` added at the end.
    fn extend(&mut self, bytes: &[u8]) {
        let len = self.len() + bytes.len();
        match self {
            Block::Heap(v) if len >= MAPPED_FROM => {
                if let Some(mut m) = Mapping::new(len.max(MAPPING_ROOM)) {
                    m.extend(v);
                    *self = Block::Mapped(m);
                }
            }
            Block::Mapped(m) if len > m.room => {
                // Out of room: moved to a mapping twice as big.
                let moved = match Mapping::new(len.max(m.room * 2)) {
                    Some(mut bigger) => {
                        bigger.extend(m.bytes());
                        Block::Mapped(bigger)
                    }
                    None => Block::Heap(m.bytes().to_vec()),
                };
                *self = moved;
            }
            _ => {}
        }
        match self {
            Block::Heap(v) => v.extend_from_slice(bytes),
            Block::Mapped(m) => m.extend(bytes),
        }
    }

    /// No more bytes to come: a heap block gives back its spare room.
    fn done(&mut self) {
        if let Block::Heap(v) = self {
            v.shrink_to_fit();
        }
    }
}

impl Default for Block {
    fn default() -> Self {
        Block::Heap(Vec::new())
    }
}

impl std::ops::Deref for Block {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Block::Heap(v) => v,
            Block::Mapped(m) => m.bytes(),
        }
    }
}

/// Memory mapped from the system for one [`Block`]: `room` bytes of address
/// space set aside, of which the first `len` are written. Pages are taken
/// as they are written (never all of `room`), and given back when dropped.
struct Mapping {
    at: std::ptr::NonNull<u8>,
    len: usize,
    room: usize,
    /// Bytes from the start the system has promised memory for (Windows
    /// commits ahead of writing, in steps of [`COMMIT_STEP`]).
    #[cfg(windows)]
    committed: usize,
}

#[cfg(windows)]
const COMMIT_STEP: usize = 64 << 10;

// SAFETY: plain bytes, owned by the mapping alone; shared ones are only read.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    /// None when the system has no address space to give.
    fn new(room: usize) -> Option<Mapping> {
        // SAFETY: a new mapping of `room` bytes, set aside (Windows) or
        // readable and writable, its pages taken when first written (others).
        #[cfg(windows)]
        let at = unsafe {
            use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_RESERVE, PAGE_READWRITE};
            VirtualAlloc(std::ptr::null(), room, MEM_RESERVE, PAGE_READWRITE)
        };
        #[cfg(not(windows))]
        let at = unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
            let at = libc::mmap(std::ptr::null_mut(), room, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
            if at == libc::MAP_FAILED { std::ptr::null_mut() } else { at }
        };
        let at = std::ptr::NonNull::new(at.cast())?;
        Some(Mapping {
            at,
            len: 0,
            room,
            #[cfg(windows)]
            committed: 0,
        })
    }

    /// `bytes` added at the end; the caller has made sure they fit in `room`.
    fn extend(&mut self, bytes: &[u8]) {
        let len = self.len + bytes.len();
        assert!(len <= self.room, "a mapping grew past its room");
        #[cfg(windows)]
        if len > self.committed {
            let to = len.next_multiple_of(COMMIT_STEP).min(self.room);
            // SAFETY: pages within the mapping's own reserved room.
            let ok = unsafe {
                use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
                !VirtualAlloc(self.at.as_ptr().add(self.committed).cast(), to - self.committed, MEM_COMMIT, PAGE_READWRITE).is_null()
            };
            if !ok {
                std::alloc::handle_alloc_error(std::alloc::Layout::array::<u8>(to).unwrap_or(std::alloc::Layout::new::<u8>()));
            }
            self.committed = to;
        }
        // SAFETY: `len` is within the mapping, and its memory is promised (or,
        // off Windows, taken when written).
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.at.as_ptr().add(self.len), bytes.len()) };
        self.len = len;
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the first `len` bytes at `at` are written, alive as long as `self`.
        unsafe { std::slice::from_raw_parts(self.at.as_ptr(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made; nothing refers to it any more.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
            VirtualFree(self.at.as_ptr().cast(), 0, MEM_RELEASE);
        }
        #[cfg(not(windows))]
        unsafe {
            libc::munmap(self.at.as_ptr().cast(), self.room);
        }
    }
}

impl Packed {
    fn pack(img: &ColorImage) -> Self {
        let [w, h] = img.size;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let alpha = img.pixels.iter().any(|p| p.a() < 255);
        let mut data = vec![0u8; w * h + 2 * cw * ch + if alpha { w * h } else { 0 }];
        let (ys, rest) = data.split_at_mut(w * h);
        let (us, rest) = rest.split_at_mut(cw * ch);
        let (vs, alphas) = rest.split_at_mut(cw * ch);
        for (y, px) in ys.iter_mut().zip(&img.pixels) {
            *y = ((77 * px.r() as u32 + 150 * px.g() as u32 + 29 * px.b() as u32) >> 8) as u8;
        }
        if alpha {
            for (a, px) in alphas.iter_mut().zip(&img.pixels) {
                *a = px.a();
            }
        }
        for cy in 0..ch {
            for cx in 0..cw {
                // Average the (up to) four pixels this colour sample covers.
                let (mut r, mut g, mut b, mut n) = (0i32, 0i32, 0i32, 0i32);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (x, y) = (cx * 2 + dx, cy * 2 + dy);
                    if x < w && y < h {
                        let p = img.pixels[y * w + x];
                        r += p.r() as i32;
                        g += p.g() as i32;
                        b += p.b() as i32;
                        n += 1;
                    }
                }
                let (r, g, b) = (r / n, g / n, b / n);
                us[cy * cw + cx] = (((-43 * r - 85 * g + 128 * b) >> 8) + 128).clamp(0, 255) as u8;
                vs[cy * cw + cx] = (((128 * r - 107 * g - 21 * b) >> 8) + 128).clamp(0, 255) as u8;
            }
        }
        Self { w, h, data: data.into_boxed_slice() }
    }

    fn unpack(&self) -> ColorImage {
        let (w, h) = (self.w, self.h);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (ys, rest) = self.data.split_at(w * h);
        let (us, rest) = rest.split_at(cw * ch);
        let (vs, alphas) = rest.split_at(cw * ch);
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            let row = (y / 2) * cw;
            for x in 0..w {
                let l = ys[y * w + x] as i32;
                let u = us[row + x / 2] as i32 - 128;
                let v = vs[row + x / 2] as i32 - 128;
                let r = (l + ((359 * v) >> 8)).clamp(0, 255) as u8;
                let g = (l - ((88 * u + 183 * v) >> 8)).clamp(0, 255) as u8;
                let b = (l + ((454 * u) >> 8)).clamp(0, 255) as u8;
                pixels.push(match alphas.get(y * w + x) {
                    // (Premultiplied: colour never above its alpha.)
                    Some(&a) => egui::Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a),
                    None => egui::Color32::from_rgb(r, g, b),
                });
            }
        }
        ColorImage { size: [w, h], pixels }
    }
}

/// Frames as they come out of a decoder, each with how long it shows (ms):
/// big ones packed at once, so a long GIF never sits in memory as RGBA.
///
/// When the file says up front how many frames it has (see
/// [`Collected::expecting`]), only the frames the clip will keep are stored,
/// each showing for as long as the frames it stands for: the same clip as
/// keeping all of them and choosing at the end, without the frames that
/// would be thrown away (a 450-frame GIF held 3× the memory it ends up with).
#[derive(Default)]
struct Collected {
    rgba: Vec<(Arc<ColorImage>, u64)>,
    packed: Frames,
    in_flight: InFlight,
    /// How long each packed frame shows.
    packed_ms: Vec<u64>,
    /// Keep every n-th frame (0: not known, keep all and choose at the end),
    /// and how many frames have come so far.
    keep_every: usize,
    seen: usize,
}

impl Collected {
    /// Collecting a clip of `count` frames (when the file says), of which the
    /// decoder hands over at most `limit`, for a clip of at most `max_frames`.
    fn expecting(count: Option<usize>, limit: usize, max_frames: usize) -> Self {
        let keep_every = count.map_or(0, |n| n.min(limit).div_ceil(max_frames).max(1));
        Self { keep_every, ..Self::default() }
    }

    /// Whether the next frame is one to keep (else [`Self::skip`] it: no
    /// need to scale or pack it).
    fn wants_next(&self) -> bool {
        self.keep_every == 0 || self.seen.is_multiple_of(self.keep_every)
    }

    /// A frame that isn't kept: its time goes to the kept frame before it.
    fn skip(&mut self, ms: u64) {
        self.seen += 1;
        if let Some(last) = self.packed_ms.last_mut() {
            *last += ms;
        } else if let Some(last) = self.rgba.last_mut() {
            last.1 += ms;
        }
    }

    fn push(&mut self, img: ColorImage, ms: u64) {
        if !self.wants_next() {
            return self.skip(ms);
        }
        self.seen += 1;
        if img.pixels.len() >= PACK_FROM_PX {
            self.packed.push(Packed::pack(&img));
            self.packed_ms.push(ms);
            self.in_flight.grew_to(self.packed.byte_size());
        } else {
            self.rgba.push((Arc::new(img), ms));
        }
    }

    fn len(&self) -> usize {
        self.rgba.len() + self.packed.len()
    }

    /// The clip, keeping every n-th frame so at most `max_frames` remain (a
    /// kept frame shows for as long as the frames it stands for).
    fn into_clip(self, max_frames: usize) -> Result<Clip, String> {
        let n = self.len();
        if n == 0 {
            return Err("no frames".into());
        }
        let keep_every = n.div_ceil(max_frames).max(1);
        let mut ends_ms = Vec::with_capacity(n.div_ceil(keep_every));
        let mut t = 0u64;
        let mut keep = |i: usize, ms: u64| {
            t += ms;
            if i % keep_every == keep_every - 1 || i == n - 1 {
                ends_ms.push(t);
            }
            i % keep_every == 0
        };
        let frames: Vec<Arc<ColorImage>> = self.rgba.into_iter().enumerate().filter_map(|(i, (f, ms))| keep(i, ms).then_some(f)).collect();
        for (i, ms) in self.packed_ms.into_iter().enumerate() {
            keep(i, ms);
        }
        Ok(Clip { frames, packed: self.packed.finish(keep_every), ends_ms })
    }
}

impl Clip {
    fn len(&self) -> usize {
        if self.packed.is_empty() {
            self.frames.len()
        } else {
            self.packed.len()
        }
    }

    /// Frame `idx` (clamped), as pixels to draw.
    fn image(&self, idx: usize) -> Arc<ColorImage> {
        if self.packed.is_empty() {
            self.frames[idx.min(self.frames.len().saturating_sub(1))].clone()
        } else {
            Arc::new(self.packed.with_frame(idx, Packed::unpack))
        }
    }

    fn byte_size(&self) -> usize {
        self.frames.iter().map(|f| f.pixels.len() * 4).sum::<usize>() + self.packed.byte_size()
    }

    /// This clip with only its first frame (packed, if its frames are: a
    /// third of the memory, or less).
    fn still(&self) -> Clip {
        if self.packed.is_empty() {
            return Clip { frames: vec![self.image(0)], packed: Frames::default(), ends_ms: vec![0] };
        }
        let mut packed = Frames::default();
        self.packed.with_frame(0, |first| packed.push(Packed { w: first.w, h: first.h, data: first.data.clone() }));
        Clip { frames: Vec::new(), packed: packed.finish(1), ends_ms: vec![0] }
    }
}

enum State {
    /// Asked to play, but not for [`SETTLE`] yet: since when it has been
    /// asked for in every frame, and the last frame (pass) it was.
    Wanted(Instant, u64),
    Decoding,
    /// Decoded, and when it last played (see [`IDLE`]).
    Ready(Arc<Clip>, Instant),
    /// Its frames were released: the still, and whether the clip is wanted
    /// again and being decoded.
    Released(Arc<Clip>, bool),
    Failed(String),
}

#[derive(Default)]
pub struct VideoLoader {
    clips: Mutex<HashMap<String, State>>,
}

static LOADER: OnceLock<Arc<VideoLoader>> = OnceLock::new();

pub fn install(ctx: &egui::Context) {
    let loader = LOADER.get_or_init(|| Arc::new(VideoLoader::default())).clone();
    let _ = CTX.set(ctx.clone());
    // Two decode threads for all animations (not a thread per GIF).
    let (tx, rx) = std::sync::mpsc::channel::<(String, Arc<[u8]>)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..2 {
        let (rx, ctx) = (rx.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name(format!("rustcord-anim-{i}")).spawn(move || loop {
            let job = rx.lock().ok().and_then(|r| r.recv().ok());
            let Some((key, bytes)) = job else { return };
            // Forgotten while it waited (its picker or popout closed, the
            // memory flush): not decoded at all.
            let wanted = LOADER.get().and_then(|l| l.clips.lock().ok()).is_some_and(|c| matches!(c.get(&key), Some(State::Decoding | State::Released(_, true))));
            if !wanted {
                continue;
            }
            let file = key.clone();
            let result = crate::net_images::survive_panic("animation", || {
                if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
                    // Lottie (Discord's own stickers): JSON drawn frame by frame.
                    decode_lottie(&bytes, &key)
                } else if bytes.starts_with(b"GIF8") {
                    decode_gif(&bytes, decode_limits(&key))
                } else if bytes.starts_with(b"\x89PNG") {
                    // Avatar decorations and profile effects: animated PNG (APNG).
                    decode_apng(&bytes, decode_limits_within(&key, EFFECT_MAX))
                } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                    decode_webp(&bytes, decode_limits_within(&key, EFFECT_MAX))
                } else {
                    decode_mp4(&bytes, decode_limits(&key))
                }
            });
            let state = match result {
                Ok(clip) => {
                    let size = clip.frames.first().map(|f| f.size).or_else(|| clip.packed.size()).unwrap_or_default();
                    log::debug!("anim: {} decoded, {} frames at {}x{}, {} KB", crate::net_images::log_url(&key), clip.len(), size[0], size[1], clip.byte_size() / 1024);
                    State::Ready(Arc::new(clip), Instant::now())
                }
                Err(e) => {
                    log::debug!("animation decode failed for {}: {e}", crate::net_images::log_url(&key));
                    State::Failed(e)
                }
            };
            if let Some(l) = LOADER.get() {
                if let Ok(mut c) = l.clips.lock() {
                    // Only if not forgotten meanwhile.
                    if matches!(c.get(&key), Some(State::Decoding | State::Released(_, true))) {
                        c.insert(key, state);
                    }
                }
            }
            // One more clip kept: others out of view may have to make room.
            release_idle();
            drop(bytes);
            // The clip is decoded: its file isn't needed in memory any more.
            crate::net_images::forget_file(clip_source(&file));
            crate::diagnostics::tidy_this_thread();
            crate::diagnostics::release_this_threads_memory();
            ctx.request_repaint();
        });
    }
    let _ = JOBS.set(Mutex::new(tx));
    ctx.add_image_loader(loader);
}

/// The name a clip goes by in here and in its frame URIs. egui plays GIFs by
/// itself: any image whose URI ends in ".gif" or has ".gif#" in it gets
/// "#<frame>" added and goes to egui_extras' GIF loader, which decodes the
/// whole file on the UI thread, keeps every frame at full size, and wakes the
/// window at each GIF's own pace. RustCord's frame URI of a GIF file with no query
/// ("x.gif#vframe=12") looked like that: egui then decoded the whole GIF once
/// per frame *number* (hundreds of MB for a few GIFs, a stall each time) and
/// redrew ~100 times a second. So a clip's key never looks like a GIF to
/// egui: an empty query goes after a final ".gif" ("x.gif" → "x.gif?",
/// "x.gif#anim" → "x.gif?#anim"). [`clip_source`] undoes it for loading.
pub fn clip_key(url: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !url.ends_with(".gif") && !url.contains(".gif#") {
        return Cow::Borrowed(url);
    }
    let (path, fragment) = match url.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (url, None),
    };
    let mut key = String::with_capacity(url.len() + 2);
    key.push_str(path);
    if path.ends_with(".gif") {
        key.push(if path.contains('?') { '&' } else { '?' });
    }
    if let Some(f) = fragment {
        // (Fragments are RustCord's, never sent: anything will do there.)
        key.push('#');
        key.push_str(&f.replace(".gif#", ".gif~#"));
        if f.ends_with(".gif") {
            key.push('~');
        }
    }
    Cow::Owned(key)
}

/// Where a clip's file is: its key without what [`clip_key`] added (a file
/// already in memory, `bytes://…`, is only found under its exact name).
fn clip_source(key: &str) -> &str {
    let path = key.split('#').next().unwrap_or(key);
    if path.ends_with(".gif?") || path.ends_with(".gif&") {
        &path[..path.len() - 1]
    } else {
        path
    }
}

/// The clip could not be decoded (a codec Windows doesn't have, a broken file).
pub fn failed(url: &str) -> bool {
    let Some(loader) = LOADER.get() else { return false };
    loader.clips.lock().is_ok_and(|c| matches!(c.get(clip_key(url).as_ref()), Some(State::Failed(_))))
}

/// [`current_frame`] with the app's context (for code without one at hand).
pub fn frame_uri(url: &str, playing: bool) -> Option<String> {
    current_frame(CTX.get()?, url, playing)
}

/// `x.mp4#vframe=3` → (`x.mp4`, 3).
pub fn split_frame_uri(uri: &str) -> Option<(&str, usize)> {
    let (base, n) = uri.rsplit_once(FRAME_TAG)?;
    Some((base, n.parse().ok()?))
}

/// URI of the frame of `url` to draw right now, once the clip is decoded
/// (None until then: show the still thumbnail). Starts the download and
/// decode on first call, and schedules the next redraw while playing.
pub fn current_frame(ctx: &egui::Context, url: &str, playing: bool) -> Option<String> {
    frame_of(ctx, url, playing, None)
}

/// [`current_frame`] for a clip on a clock of its own (a profile effect's
/// layer): the frame `at_ms` into it, going round again when `looped` and
/// staying on its last frame when not.
pub fn frame_at(ctx: &egui::Context, url: &str, at_ms: u64, looped: bool) -> Option<String> {
    frame_of(ctx, url, true, Some((at_ms, looped)))
}

fn frame_of(ctx: &egui::Context, url: &str, playing: bool, own_clock: Option<(u64, bool)>) -> Option<String> {
    let loader = LOADER.get()?;
    let key = clip_key(url);
    let url = key.as_ref();
    enum Look {
        Clip(Arc<Clip>, bool),
        Wait(Option<Duration>),
        Start,
    }
    // Look up, then let go of the lock before asking egui to load anything
    // (the load comes back into this loader and takes the lock itself).
    let look = {
        let mut clips = loader.clips.lock().ok()?;
        match clips.get_mut(url) {
            Some(State::Ready(c, played)) => {
                if playing {
                    *played = Instant::now();
                }
                Look::Clip(c.clone(), false)
            }
            Some(State::Released(c, decoding)) => Look::Clip(c.clone(), playing && !*decoding),
            // Not playing (the window isn't focused, animations are off, the
            // pointer isn't on it): the caller shows its still. Nothing is
            // downloaded or decoded for a clip until it is actually to play;
            // decoding every clip in view just to throw the frames away ten
            // seconds later was most of a channel's start-up memory.
            None | Some(State::Wanted(..)) if !playing => Look::Wait(None),
            // A clip on a clock of its own (a profile effect) plays when
            // asked: the card it is on was opened on purpose.
            None if own_clock.is_some() => Look::Start,
            None => {
                clips.insert(url.to_string(), State::Wanted(Instant::now(), ctx.cumulative_pass_nr()));
                Look::Wait(Some(SETTLE))
            }
            Some(State::Wanted(since, last)) => {
                let pass = ctx.cumulative_pass_nr();
                // (Out of view for a frame: the wait starts over.)
                if pass > *last + 1 {
                    *since = Instant::now();
                }
                *last = pass;
                match SETTLE.checked_sub(since.elapsed()) {
                    Some(left) if !left.is_zero() => Look::Wait(Some(left)),
                    _ => Look::Start,
                }
            }
            Some(State::Decoding | State::Failed(_)) => Look::Wait(None),
        }
    };
    let clip = match look {
        Look::Clip(c, redecode) => {
            // Its frames were released and it plays again: decode it again
            // (the still shows until then).
            if redecode {
                loader.redecode(ctx, url);
            }
            c
        }
        Look::Wait(again) => {
            if let Some(after) = again {
                ctx.request_repaint_after(after);
            }
            return None;
        }
        Look::Start => {
            // Asking for frame 0 fetches the file and starts decoding.
            let _ = ctx.try_load_image(&format!("{url}{FRAME_TAG}0"), SizeHint::default());
            return None;
        }
    };
    let total = *clip.ends_ms.last()?;
    if !playing || clip.len() < 2 || total == 0 {
        return Some(format!("{url}{FRAME_TAG}0"));
    }
    let t = (ctx.input(|i| i.time) * 1000.0) as u64;
    let now = match own_clock {
        Some((at, true)) => at % total,
        // Played through: its last frame, and nothing more to wake for.
        Some((at, false)) if at >= total => return Some(format!("{url}{FRAME_TAG}{}", clip.len() - 1)),
        Some((at, false)) => at,
        None => t % total,
    };
    let idx = clip.ends_ms.partition_point(|&end| end <= now).min(clip.len() - 1);
    // The shared clock: the next redraw this clip needs, moved onto a global
    // 33 ms grid so every animation on screen asks for the *same* moment —
    // any number of them then costs ≤ 30 redraws a second.
    let due = t + clip.ends_ms[idx].saturating_sub(now);
    let mut tick = due.div_ceil(TICK_MS) * TICK_MS;
    if tick < t + TICK_MS / 3 {
        tick += TICK_MS; // woke a little early: don't add an extra frame
    }
    // egui wakes one predicted frame *before* any delay it's given (to not
    // overshoot); without adding it back, 33 ms became ~17 ms (60 fps).
    let early = ctx.input(|i| i.predicted_dt).max(0.0) as f64;
    ctx.request_repaint_after(std::time::Duration::from_secs_f64((tick - t) as f64 / 1000.0 + early));
    Some(format!("{url}{FRAME_TAG}{idx}"))
}

/// Bytes of frames being decoded, on all decode threads (see [`InFlight`]).
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A clip's frames while it is decoded, counted with the clips kept: room is
/// made for them as they come (see [`KEEP_BYTES`]), not once the clip is
/// done. Made at the end, two big GIF picker clips decoding at once took
/// their 8 MB over the cap for a few hundred milliseconds. The clips let go
/// are the same, only sooner.
#[derive(Default)]
struct InFlight {
    bytes: usize,
}

/// How much a clip being decoded grows between looks for room.
const IN_FLIGHT_STEP: usize = 256 << 10;

impl InFlight {
    fn grew_to(&mut self, bytes: usize) {
        if bytes <= self.bytes {
            return;
        }
        IN_FLIGHT.fetch_add(bytes - self.bytes, std::sync::atomic::Ordering::Relaxed);
        let stepped = bytes / IN_FLIGHT_STEP != self.bytes / IN_FLIGHT_STEP;
        self.bytes = bytes;
        if stepped {
            release_idle();
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Release the frames of clips that haven't played for [`IDLE`], and of
/// those out of view the longest while more than [`KEEP_BYTES`] are kept
/// (called every few seconds by the texture cache's sweep, as each clip is
/// decoded, and as its frames come).
pub fn release_idle() {
    let Some(loader) = LOADER.get() else { return };
    let Ok(mut clips) = loader.clips.lock() else { return };
    // (Clips only glimpsed in passing, never started.)
    clips.retain(|_, s| !matches!(s, State::Wanted(since, _) if since.elapsed() >= IDLE));
    let mut kept = IN_FLIGHT.load(std::sync::atomic::Ordering::Relaxed);
    let mut playing = Vec::new();
    for (key, state) in clips.iter_mut() {
        let State::Ready(clip, played) = state else { continue };
        if clip.len() <= 1 {
            continue;
        }
        if played.elapsed() >= IDLE {
            *state = State::Released(Arc::new(clip.still()), false);
            continue;
        }
        kept += clip.byte_size();
        playing.push((*played, key.clone()));
    }
    let latest = playing.iter().map(|(t, _)| *t).max();
    let mut unseen: Vec<_> = playing.into_iter().filter(|(t, _)| latest.is_some_and(|l| l.duration_since(*t) >= UNSEEN)).collect();
    unseen.sort_unstable();
    for (_, key) in unseen {
        if kept <= KEEP_BYTES {
            break;
        }
        if let Some(state) = clips.get_mut(&key) {
            if let State::Ready(clip, _) = state {
                kept -= clip.byte_size();
                *state = State::Released(Arc::new(clip.still()), false);
            }
        }
    }
}

impl VideoLoader {
    /// Decode a released clip again. Its file may have to come back from
    /// disk first: then this is simply tried again on the next frame.
    fn redecode(&self, ctx: &egui::Context, url: &str) {
        let Ok(BytesPoll::Ready { bytes, .. }) = ctx.try_load_bytes(clip_source(url)) else { return };
        let Ok(mut clips) = self.clips.lock() else { return };
        let Some(State::Released(_, decoding)) = clips.get_mut(url) else { return };
        if *decoding {
            return;
        }
        let bytes = crate::net_images::shared_bytes(bytes);
        *decoding = JOBS.get().and_then(|j| j.lock().ok()).is_some_and(|tx| tx.send((url.to_string(), bytes)).is_ok());
    }
}

impl ImageLoader for VideoLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(VideoLoader)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        let Some((base, idx)) = split_frame_uri(uri) else { return Err(LoadError::NotSupported) };
        {
            let clips = self.clips.lock().map_err(|_| LoadError::Loading("poisoned".into()))?;
            match clips.get(base) {
                Some(State::Ready(c, _) | State::Released(c, _)) => {
                    return Ok(ImagePoll::Ready { image: c.image(idx) });
                }
                Some(State::Decoding) => return Ok(ImagePoll::Pending { size: None }),
                Some(State::Failed(e)) => return Err(LoadError::Loading(e.clone())),
                Some(State::Wanted(..)) | None => {}
            }
        }
        match ctx.try_load_bytes(clip_source(base)) {
            Ok(BytesPoll::Pending { .. }) => Ok(ImagePoll::Pending { size: None }),
            Ok(BytesPoll::Ready { bytes, .. }) => {
                let bytes = crate::net_images::shared_bytes(bytes);
                if let Ok(mut c) = self.clips.lock() {
                    c.insert(base.to_string(), State::Decoding);
                }
                log::debug!("anim: decoding {}", crate::net_images::log_url(base));
                let sent = JOBS.get().and_then(|j| j.lock().ok()).map(|tx| tx.send((base.to_string(), bytes)).is_ok()).unwrap_or(false);
                if !sent {
                    return Err(LoadError::Loading("animation decoder not running".into()));
                }
                Ok(ImagePoll::Pending { size: None })
            }
            Err(e) => Err(e),
        }
    }

    fn forget(&self, uri: &str) {
        let base = split_frame_uri(uri).map(|(b, _)| b).unwrap_or(uri);
        if let Ok(mut c) = self.clips.lock() {
            c.remove(clip_key(base).as_ref());
        }
    }

    fn forget_all(&self) {
        if let Ok(mut c) = self.clips.lock() {
            c.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.clips
            .lock()
            .map(|c| {
                c.values()
                    .map(|s| match s {
                        State::Ready(clip, _) | State::Released(clip, _) => clip.byte_size(),
                        _ => 0,
                    })
                    .sum()
            })
            .unwrap_or(0)
    }
}

/// MP4 → frames scaled to fit `limits` (see [`decode_limits`]), with their
/// timing (GIF clips).
#[cfg(any(windows, target_os = "linux"))]
fn decode_mp4(bytes: &[u8], (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    let limit = max_frames * 3;
    // When the file says how many frames it has, only those the clip keeps
    // are scaled and stored (see `Collected`); else all, chosen at the end.
    let keep_every = mp4_frame_count(bytes).map_or(1, |n| n.min(limit).div_ceil(max_frames).max(1));
    let wanted = |seen: usize| seen.is_multiple_of(keep_every);
    let seen = std::cell::Cell::new(0usize);
    let (mut frames, mut times) = (Frames::default(), Vec::new());
    let mut stamps: Vec<i64> = Vec::new();
    let mut in_flight = InFlight::default();
    mp4_frames(bytes, (max_w, max_h), &|frame| if wanted(seen.get()) { fit_within(frame, max_w, max_h) } else { ColorImage::default() }, &mut |ts, img| {
        if wanted(seen.get()) {
            frames.push(Packed::pack(&img));
            in_flight.grew_to(frames.byte_size());
            times.push(ts);
        }
        seen.set(seen.get() + 1);
        stamps.push(ts);
        stamps.len() < limit
    })?;
    clip_from_frames(frames, &times, &stamps, max_frames)
}

/// Decode an MP4 with Windows' own decoder (Media Foundation: every H.264
/// profile, B-frames, GPU-assisted), handing each frame (timestamp in 100 ns,
/// image made by `scale` from the decoder's) to `on_frame` until it returns
/// false. On Linux the decoder's frames fit `within` already (GStreamer
/// shrinks them as it turns them into RGBA).
#[cfg(windows)]
pub fn mp4_frames(bytes: &[u8], _within: (usize, usize), scale: &dyn Fn(&FrameRows) -> ColorImage, on_frame: &mut dyn FnMut(i64, ColorImage) -> bool) -> Result<(), String> {
    mp4_frames_ctl(MediaSrc::Bytes(bytes), scale, &mut || None, &mut |_| {}, on_frame)
}
#[cfg(target_os = "linux")]
pub fn mp4_frames(bytes: &[u8], within: (usize, usize), scale: &dyn Fn(&FrameRows) -> ColorImage, on_frame: &mut dyn FnMut(i64, ColorImage) -> bool) -> Result<(), String> {
    gst_read_frames(bytes, within, scale, on_frame)
}

/// Where a video comes from: bytes already in memory (short GIF clips), or
/// an address Media Foundation reads itself — an https URL (streamed, with
/// range requests for seeking) or a file path. A player uses the latter so
/// the file is never held in RustCord's memory.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub enum MediaSrc<'a> {
    Bytes(&'a [u8]),
    Url(&'a str),
}

/// The audio track Discord plays (#71). Chromium plays the first audio track
/// an MP4 marks enabled (tkhd), else the first one. RustCord asked Media
/// Foundation for its first audio stream, but Media Foundation ignores that
/// flag and lists an MP4's tracks last first, so that was the file's last
/// audio track (in a clip with mic, game and system sound on separate tracks,
/// often the mic). A file with several audio tracks is read for the right one.
#[cfg(windows)]
unsafe fn audio_stream_to_play(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, src: MediaSrc) -> u32 {
    use windows::Win32::Media::MediaFoundation::*;
    let first = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let is_audio = |i: u32| reader.GetNativeMediaType(i, 0).and_then(|t| t.GetGUID(&MF_MT_MAJOR_TYPE)).is_ok_and(|g| g == MFMediaType_Audio);
    let streams = (0..64u32).take_while(|&i| reader.GetStreamSelection(i).is_ok()).count();
    if (0..streams as u32).filter(|&i| is_audio(i)).count() < 2 {
        return first;
    }
    let target = match src {
        MediaSrc::Bytes(b) => enabled_audio_track(&mut |at, len| Some(b.get(at as usize..)?.iter().take(len).copied().collect())),
        MediaSrc::Url(u) if u.starts_with("https://") || u.starts_with("http://") => enabled_audio_track_at(u),
        // A downloaded copy on disk.
        MediaSrc::Url(path) => std::fs::File::open(path).ok().and_then(|mut f| {
            use std::io::{Read, Seek};
            enabled_audio_track(&mut |at, len| {
                f.seek(std::io::SeekFrom::Start(at)).ok()?;
                let mut buf = Vec::new();
                (&mut f).take(len as u64).read_to_end(&mut buf).ok()?;
                Some(buf)
            })
        }),
    };
    let Some((pos, traks, rate)) = target else { return first };
    // Last first; only when the counts and the track's rate agree with that.
    let ix = (traks - 1 - pos) as u32;
    let same = traks == streams
        && is_audio(ix)
        && reader.GetNativeMediaType(ix, 0).and_then(|t| t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)).is_ok_and(|r| r == rate);
    if same {
        ix
    } else {
        first
    }
}

/// [`enabled_audio_track`] of a video on the web, read with range requests
/// (only its box headers and `moov`). A server that won't serve ranges gives up.
#[cfg(windows)]
fn enabled_audio_track_at(url: &str) -> Option<(usize, usize, u32)> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().ok()?;
    enabled_audio_track(&mut |at, len| {
        rt.block_on(async {
            let range = format!("bytes={at}-{}", at + len.max(1) as u64 - 1);
            let r = client.get(url).header(reqwest::header::RANGE, range).send().await.ok()?;
            (r.status() == reqwest::StatusCode::PARTIAL_CONTENT).then_some(())?;
            r.bytes().await.ok().map(|b| b.to_vec())
        })
    })
}

/// The audio track Chromium plays in an MP4/MOV (the first one its `tkhd`
/// marks enabled, else the first), as (its place among all the tracks, the
/// number of tracks, its sample rate). Some only for a file with several
/// audio tracks. `read(at, len)` gives up to `len` bytes of the file.
#[cfg(windows)]
fn enabled_audio_track(read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<(usize, usize, u32)> {
    // Find `moov` among the top-level boxes (it can come after `mdat`); real
    // files have a handful, so a file of thousands of tiny ones isn't walked.
    let mut at = 0u64;
    let mut moov = None;
    for _ in 0..64 {
        let h = read(at, 16)?;
        let size = u32::from_be_bytes(h.get(0..4)?.try_into().ok()?) as u64;
        let (size, head) = if size == 1 { (u64::from_be_bytes(h.get(8..16)?.try_into().ok()?), 16) } else { (size, 8) };
        if size < head {
            return None; // 0 ("to the end") or broken: no moov after it
        }
        if h.get(4..8)? == b"moov" {
            if size > 64 << 20 {
                return None;
            }
            moov = Some(read(at + head, (size - head) as usize)?);
            break;
        }
        at = at.checked_add(size)?;
    }
    let moov = moov?;
    // Each audio track's (enabled, place among all tracks, sample rate).
    let traks: Vec<&[u8]> = mp4_boxes(&moov).filter(|(t, _)| t == b"trak").map(|(_, b)| b).collect();
    let child = |name: &[u8; 4], of: &[u8]| mp4_boxes(of).find(|(t, _)| t == name).map(|(_, b)| b.to_vec());
    let mut audio = Vec::new();
    for (pos, trak) in traks.iter().enumerate() {
        let Some(mdia) = child(b"mdia", trak) else { continue };
        if !child(b"hdlr", &mdia).is_some_and(|h| h.get(8..12) == Some(&b"soun"[..])) {
            continue;
        }
        // mdhd: version, flags, two times (32 or 64 bits), then the timescale: the sample rate.
        let Some(mdhd) = child(b"mdhd", &mdia) else { continue };
        let at = if mdhd.first() == Some(&1) { 20 } else { 12 };
        let Some(rate) = mdhd.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes) else { continue };
        // tkhd: version, then 24 bits of flags; bit 0 is "enabled".
        let enabled = child(b"tkhd", trak).and_then(|t| t.get(3).copied()).is_some_and(|f| f & 1 != 0);
        audio.push((enabled, pos, rate));
    }
    if audio.len() < 2 {
        return None;
    }
    audio.iter().find(|(enabled, ..)| *enabled).or(audio.first()).map(|&(_, pos, rate)| (pos, traks.len(), rate))
}

/// The boxes directly inside `data`: (type, contents).
#[cfg(windows)]
fn mp4_boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let h = data.get(at..at.checked_add(8)?)?;
        let size = u32::from_be_bytes(h[0..4].try_into().ok()?) as usize;
        let (size, head) = match size {
            1 => (usize::try_from(u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?)).ok()?, 16),
            0 => (data.len() - at, 8),
            s => (s, 8),
        };
        let body = data.get(at + head..at.checked_add(size)?)?;
        let kind = h[4..8].try_into().ok()?;
        at += size.max(head);
        Some((kind, body))
    })
}

/// A reader for `src`; bytes are read through `loan` (see [`Loan`]).
#[cfg(windows)]
unsafe fn open_reader(src: MediaSrc, loan: &Option<Loan>, attrs: Option<&windows::Win32::Media::MediaFoundation::IMFAttributes>) -> Result<windows::Win32::Media::MediaFoundation::IMFSourceReader, String> {
    use windows::Win32::Media::MediaFoundation::*;
    let e = |e: windows::core::Error| e.message().to_string();
    match (src, loan) {
        (MediaSrc::Bytes(_), Some(loan)) => {
            let bs = MFCreateMFByteStreamOnStream(&loan.stream()).map_err(e)?;
            MFCreateSourceReaderFromByteStream(&bs, attrs).map_err(e)
        }
        (MediaSrc::Url(url), _) => MFCreateSourceReaderFromURL(&windows::core::HSTRING::from(url), attrs).map_err(e),
        (MediaSrc::Bytes(_), None) => Err("no stream for the video".into()),
    }
}

/// A video's bytes lent to Media Foundation, as a stream, for one decode:
/// read where they are. (`SHCreateMemStream` copied the whole file first,
/// for each decoder at work: a quest's video of tens of MB was in memory
/// twice.) Dropping the loan takes them back: whatever Media Foundation
/// may still hold then reads nothing.
#[cfg(windows)]
struct Loan(Arc<std::sync::RwLock<Option<Lent>>>);

/// Where lent bytes are, and how many.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Lent(*const u8, usize);

// SAFETY: lent bytes are only read, and only while the loan lasts.
#[cfg(windows)]
unsafe impl Send for Lent {}
#[cfg(windows)]
unsafe impl Sync for Lent {}

#[cfg(windows)]
impl Loan {
    /// A loan of `src`'s bytes (none for an address).
    ///
    /// # Safety
    /// The loan must be dropped (not forgotten) before the bytes go.
    unsafe fn of(src: MediaSrc) -> Option<Loan> {
        match src {
            MediaSrc::Bytes(b) => Some(Loan(Arc::new(std::sync::RwLock::new(Some(Lent(b.as_ptr(), b.len())))))),
            MediaSrc::Url(_) => None,
        }
    }

    fn stream(&self) -> windows::Win32::System::Com::IStream {
        LentStream { lent: self.0.clone(), at: Default::default() }.into()
    }
}

#[cfg(windows)]
impl Drop for Loan {
    fn drop(&mut self) {
        *self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// A [`Loan`] read as a COM stream (only reading and seeking).
#[cfg(windows)]
#[windows::core::implement(windows::Win32::System::Com::IStream)]
struct LentStream {
    lent: Arc<std::sync::RwLock<Option<Lent>>>,
    at: std::sync::atomic::AtomicU64,
}

#[cfg(windows)]
impl LentStream {
    /// The lent bytes while the loan lasts (held for the lock's life).
    fn lent(&self) -> windows::core::Result<(std::sync::RwLockReadGuard<'_, Option<Lent>>, Lent)> {
        let guard = self.lent.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let lent = (*guard).ok_or(windows::Win32::Foundation::STG_E_REVERTED)?;
        Ok((guard, lent))
    }
}

#[cfg(windows)]
impl windows::Win32::System::Com::ISequentialStream_Impl for LentStream_Impl {
    fn Read(&self, pv: *mut std::ffi::c_void, cb: u32, pcbread: *mut u32) -> windows::core::HRESULT {
        use std::sync::atomic::Ordering::Relaxed;
        let (_guard, Lent(bytes, len)) = match self.lent() {
            Ok(l) => l,
            Err(e) => return e.code(),
        };
        let at = (self.at.load(Relaxed) as usize).min(len);
        let n = (cb as usize).min(len - at);
        // SAFETY: the bytes are alive while the loan is (`_guard`), and the
        // caller's buffer has room for `cb` of them.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.add(at), pv.cast::<u8>(), n);
            if !pcbread.is_null() {
                *pcbread = n as u32;
            }
        }
        self.at.store((at + n) as u64, Relaxed);
        if n == cb as usize { windows::Win32::Foundation::S_OK } else { windows::Win32::Foundation::S_FALSE }
    }

    fn Write(&self, _: *const std::ffi::c_void, _: u32, _: *mut u32) -> windows::core::HRESULT {
        windows::Win32::Foundation::STG_E_ACCESSDENIED
    }
}

#[cfg(windows)]
impl windows::Win32::System::Com::IStream_Impl for LentStream_Impl {
    fn Seek(&self, by: i64, from: windows::Win32::System::Com::STREAM_SEEK, to: *mut u64) -> windows::core::Result<()> {
        use windows::Win32::System::Com::{STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET};
        use std::sync::atomic::Ordering::Relaxed;
        let (_guard, Lent(_, len)) = self.lent()?;
        let from = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.at.load(Relaxed) as i64,
            STREAM_SEEK_END => len as i64,
            _ => return Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into()),
        };
        let at = from.checked_add(by).filter(|&at| at >= 0).ok_or(windows::Win32::Foundation::STG_E_INVALIDFUNCTION)?;
        self.at.store(at as u64, Relaxed);
        if !to.is_null() {
            // SAFETY: the caller's place for the new position.
            unsafe { *to = at as u64 };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Option<&windows::Win32::System::Com::IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Commit(&self, _: &windows::Win32::System::Com::STGC) -> windows::core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &windows::Win32::System::Com::LOCKTYPE) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut windows::Win32::System::Com::STATSTG, _: &windows::Win32::System::Com::STATFLAG) -> windows::core::Result<()> {
        let (_guard, Lent(_, len)) = self.lent()?;
        if stat.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        let s = windows::Win32::System::Com::STATSTG { r#type: windows::Win32::System::Com::STGTY_STREAM.0 as u32, cbSize: len as u64, ..Default::default() };
        // SAFETY: the caller's place for the description (no name: null).
        unsafe { *stat = s };
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<windows::Win32::System::Com::IStream> {
        let at = self.at.load(std::sync::atomic::Ordering::Relaxed);
        Ok(LentStream { lent: self.lent.clone(), at: at.into() }.into())
    }
}

/// Windows' video decoder starts a worker thread for every processor, each
/// with frame buffers of its own: an 80-frame clip took 12.5 MB of Windows'
/// heap, 6.6 MB with one thread, decoded in about the same time (a GIF
/// picker decodes several at once, from videos up to 640x640). Videos up to
/// 720p get one thread; bigger ones keep the decoder's own choice. Called
/// once the reader has its decoder (after `SetCurrentMediaType`), before the
/// first frame.
#[cfg(windows)]
unsafe fn limit_decoder_threads(reader: &windows::Win32::Media::MediaFoundation::IMFSourceReader, stream: u32, (w, h): (usize, usize)) {
    use windows::core::Interface;
    use windows::Win32::Media::MediaFoundation::*;
    if w * h > 1280 * 720 {
        return;
    }
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else { return };
    for i in 0..4 {
        let mut category = windows::core::GUID::zeroed();
        let mut transform: Option<IMFTransform> = None;
        if ex.GetTransformForStream(stream, i, Some(&mut category), &mut transform).is_err() {
            return;
        }
        if category == MFT_CATEGORY_VIDEO_DECODER {
            if let Some(api) = transform.and_then(|t| t.cast::<ICodecAPI>().ok()) {
                // (A signed number: the decoder refuses an unsigned one.)
                let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &windows::core::VARIANT::from(1i32));
            }
            return;
        }
    }
}

/// How a video's YUV colours become RGB (in 1/256ths), as Windows' own
/// converter does it: the colour matrix of the video's standard, for its
/// brightness range.
#[cfg(windows)]
struct YuvToRgb {
    /// Brightness: its scale and black level.
    y: i32,
    black: i32,
    /// V into red, U and V out of green, U into blue.
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
    /// The pixels are Windows' converter's own, to the last bit: BT.601
    /// and BT.709 in studio range, what Discord's clips and phone and
    /// screen recordings come in (checked on 30 GIF picker clips and
    /// 1080p recordings). Other colours go through Windows' converter.
    exact: bool,
}

#[cfg(windows)]
impl YuvToRgb {
    /// `matrix` as Media Foundation numbers it (1: BT.709, 2: BT.601,
    /// 3: SMPTE 240M, 4-5: BT.2020; 0: not said, which is BT.601 for
    /// standard definition and BT.709 above it), for a `size` video.
    fn new(matrix: u32, full_range: bool, [w, h]: [usize; 2]) -> Self {
        let bt709 = matches!(matrix, 1 | 3) || (matrix == 0 && (w > 1024 || h > 576));
        let bt2020 = matches!(matrix, 4 | 5);
        // (Studio range: brightness 16-235 and colour 16-240 widened to 0-255.)
        let [rv, gu, gv, bu] = match (bt709, bt2020, full_range) {
            (true, _, false) => [459, 55, 136, 541],
            (true, _, true) => [403, 48, 120, 475],
            (_, true, false) => [430, 48, 167, 548],
            (_, true, true) => [377, 42, 146, 482],
            (_, _, false) => [409, 100, 208, 516],
            (_, _, true) => [359, 88, 183, 454],
        };
        let (y, black) = if full_range { (256, 0) } else { (298, 16) };
        Self { y, black, rv, gu, gv, bu, exact: matrix <= 2 && !full_range }
    }

    /// A row as RGBA: `luma` its brightness (one a pixel), `chroma` its
    /// colour as U, V pairs for every two pixels, starting at the pair of
    /// its first pixel, which is the second of its pair when `odd`.
    fn row(&self, luma: &[u8], chroma: &[u8], odd: usize, out: &mut [u8]) {
        for (x, (&l, px)) in luma.iter().zip(out.as_chunks_mut::<4>().0).enumerate() {
            let pair = (x + odd) / 2 * 2;
            let (Some(&u), Some(&v)) = (chroma.get(pair), chroma.get(pair + 1)) else { return };
            let (c, d, e) = (self.y * (l as i32 - self.black), u as i32 - 128, v as i32 - 128);
            let px8 = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
            *px = [px8(c + self.rv * e), px8(c - self.gu * d - self.gv * e), px8(c + self.bu * d), 255];
        }
    }
}

/// An MP4's first frame, made by `scale` (a GIF tile's still). The decoder is
/// asked for low latency: it hands each frame over as soon as it is decoded
/// instead of holding some back to put them in showing order, and so sets up
/// fewer pictures (4.4 MB on average for GIF picker clips, 6.8 MB without).
/// A clip starts at a key frame, which is also the first frame shown, so the
/// picture is the same.
#[cfg(any(windows, target_os = "linux"))]
pub fn mp4_first_frame(bytes: &[u8], scale: &dyn Fn(&FrameRows) -> ColorImage) -> Result<Option<ColorImage>, String> {
    #[cfg(windows)]
    {
        let mut first = None;
        read_frames(MediaSrc::Bytes(bytes), true, scale, &mut || None, &mut |_| {}, &mut |_, img| {
            first = Some(img);
            false
        })?;
        Ok(first)
    }
    #[cfg(target_os = "linux")]
    {
        let mut first = None;
        let result = gst_read_frames(bytes, (7680, 4320), scale, &mut |_, img| {
            first = Some(img);
            false
        });
        match (result, first) {
            (_, Some(img)) => Ok(Some(img)),
            (Err(e), None) => Err(e),
            (Ok(()), None) => Ok(None),
        }
    }
}

/// [`mp4_frames`] for a player: `seek` is asked before every frame for a
/// position to jump to (100 ns; decoding resumes at the key frame before it),
/// and `on_duration` is told the clip's length once, when it is known.
#[cfg(windows)]
pub fn mp4_frames_ctl(
    src: MediaSrc,
    scale: &dyn Fn(&FrameRows) -> ColorImage,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_duration: &mut dyn FnMut(i64),
    on_frame: &mut dyn FnMut(i64, ColorImage) -> bool,
) -> Result<(), String> {
    read_frames(src, false, scale, seek, on_duration, on_frame)
}

/// [`mp4_frames_ctl`], with the decoder in low-latency mode when asked:
/// frames then come out in the order they are decoded, which is only the
/// showing order up to the first B-frame.
#[cfg(windows)]
fn read_frames(
    src: MediaSrc,
    low_latency: bool,
    scale: &dyn Fn(&FrameRows) -> ColorImage,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_duration: &mut dyn FnMut(i64),
    on_frame: &mut dyn FnMut(i64, ColorImage) -> bool,
) -> Result<(), String> {
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let e = |e: windows::core::Error| e.message().to_string();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(e)?;
        // (Taken back at the end, after Media Foundation has shut down.)
        let loan = Loan::of(src);
        let result = (|| -> Result<(), String> {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).map_err(e)?;
            let attrs = attrs.ok_or("no attributes")?;
            // Let the reader convert whatever the decoder outputs to RGB32
            // (when that is what is asked for, below).
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).map_err(e)?;
            if low_latency {
                attrs.SetUINT32(&MF_LOW_LATENCY, 1).map_err(e)?;
            }
            let reader = open_reader(src, &loan, Some(&attrs))?;
            let stream_ix = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            // Only pictures here: the sound has its own reader.
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let _ = reader.SetStreamSelection(stream_ix, true);
            let want = MFCreateMediaType().map_err(e)?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e)?;
            let ask = |subtype: &windows::core::GUID| want.SetGUID(&MF_MT_SUBTYPE, subtype).and_then(|_| reader.SetCurrentMediaType(stream_ix, None, &want));
            // Frame layout: (width, height, stride, visible x, y, w, h, and
            // for NV12 its colours). The decoder may change it after the
            // first frame (it learns the real, padded size), so it's re-read
            // whenever the reader says so.
            type Layout = (usize, usize, i32, usize, usize, usize, usize, Option<YuvToRgb>);
            let format = |reader: &IMFSourceReader, nv12: bool| -> Result<Layout, String> {
                let got = reader.GetCurrentMediaType(stream_ix).map_err(e)?;
                let size = got.GetUINT64(&MF_MT_FRAME_SIZE).map_err(e)?;
                let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
                if w == 0 || h == 0 {
                    return Err("video has no size".into());
                }
                // Negative stride: rows are stored bottom-up.
                let stride = got.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or((w * if nv12 { 1 } else { 4 }) as i32);
                let yuv = nv12.then(|| {
                    let matrix = got.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
                    let full = got.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
                    YuvToRgb::new(matrix, full, [w, h])
                });
                // Decoders pad frames (e.g. to multiples of 16); the visible part
                // is the "minimum display aperture": {x, y, width, height}.
                let mut blob = [0u8; 16];
                let (ax, ay, aw, ah) = match got.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None) {
                    Ok(()) => {
                        let ox = i16::from_le_bytes([blob[2], blob[3]]).max(0) as usize;
                        let oy = i16::from_le_bytes([blob[6], blob[7]]).max(0) as usize;
                        let cw = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]).max(0) as usize;
                        let ch = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]).max(0) as usize;
                        if cw > 0 && ch > 0 && ox + cw <= w && oy + ch <= h {
                            (ox, oy, cw, ch)
                        } else {
                            (0, 0, w, h)
                        }
                    }
                    Err(_) => (0, 0, w, h),
                };
                Ok((w, h, stride, ax, ay, aw, ah, yuv))
            };
            // The decoder's own pictures (NV12), turned into RGB a row at a time
            // as they are read; else RGB32 from the reader's converter, which
            // keeps a full-size RGB copy of each frame in flight (1.6 MB for a
            // 640x640 clip) and takes longer.
            let nv12 = ask(&MFVideoFormat_NV12).is_ok();
            let mut layout = format(&reader, nv12)?;
            if layout.7.as_ref().is_some_and(|m| !m.exact) || !nv12 {
                ask(&MFVideoFormat_RGB32).map_err(e)?;
                layout = format(&reader, false)?;
            }
            // (Should the colours change on the way, they are converted
            // all the same: by the standard's numbers.)
            let nv12 = layout.7.is_some();
            let (mut w, mut h, mut stride, mut ax, mut ay, mut aw, mut ah, mut yuv) = layout;
            limit_decoder_threads(&reader, stream_ix, (w, h));
            if let Ok(pv) = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) {
                if let Ok(d) = u64::try_from(&pv) {
                    on_duration(d as i64);
                }
            }

            loop {
                if let Some(pos) = seek() {
                    let at = windows::core::PROPVARIANT::from(pos.max(0));
                    reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &at).map_err(e)?;
                }
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(stream_ix, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(e)?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    (w, h, stride, ax, ay, aw, ah, yuv) = format(&reader, nv12)?;
                }
                let Some(sample) = sample else { continue };
                // The decoder's own buffer keeps its 2-D layout (a contiguous
                // copy doesn't); fall back to the copy only if needed.
                let buf = match sample.GetBufferByIndex(0) {
                    Ok(b) => b,
                    Err(_) => sample.ConvertToContiguousBuffer().map_err(e)?,
                };
                // BGRX → RustCord's RGBA, a row at a time as `scale` reads it.
                let put_row = |src: &[u8], out: &mut [u8]| {
                    for (s, d) in src.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                        *d = [s[2], s[1], s[0], 255];
                    }
                };
                // The real row pitch comes from the 2-D buffer; padded rows are
                // why a wrong guess shows up as diagonal stripes.
                let img = if let Ok(b2) = windows::core::Interface::cast::<IMF2DBuffer>(&buf) {
                    let mut scan0 = std::ptr::null_mut::<u8>();
                    let mut pitch = 0i32;
                    b2.Lock2D(&mut scan0, &mut pitch).map_err(e)?;
                    // Row `y` from the top, `len` bytes: `pitch` bytes on from
                    // the one above (negative: stored bottom-up).
                    let line = |y: usize, len: usize| std::slice::from_raw_parts(scan0.offset(y as isize * pitch as isize), len);
                    let row = |y: usize, out: &mut [u8]| match &yuv {
                        // NV12: the brightness rows, then a row of colour
                        // pairs for every two.
                        Some(m) => m.row(&line(ay + y, w)[ax..ax + aw], &line(h + (ay + y) / 2, w)[ax & !1..], ax & 1, out),
                        None => put_row(&line(ay + y, w * 4)[ax * 4..(ax + aw) * 4], out),
                    };
                    // (Locked until `scale` is done.)
                    let img = scale(&FrameRows { size: [aw, ah], row: &row });
                    let _ = b2.Unlock2D();
                    img
                } else {
                    let mut ptr = std::ptr::null_mut::<u8>();
                    let mut len = 0u32;
                    buf.Lock(&mut ptr, None, Some(&mut len)).map_err(e)?;
                    let data = std::slice::from_raw_parts(ptr, len as usize);
                    // Pitch: the media type's stride, else from the buffer size.
                    let bytes = if yuv.is_some() { 1 } else { 4 };
                    let pitch = if stride.unsigned_abs() as usize >= w * bytes {
                        stride.unsigned_abs() as usize
                    } else if yuv.is_some() {
                        (len as usize * 2 / (3 * h)).max(w)
                    } else {
                        (len as usize / h).max(w * 4)
                    };
                    let line = |y: usize, len: usize| data.get(y * pitch..).map(|r| &r[..len.min(r.len())]).unwrap_or_default();
                    let row = |y: usize, out: &mut [u8]| {
                        let sy = ay + y;
                        match &yuv {
                            Some(m) => {
                                let (luma, chroma) = (line(sy, w), line(h + sy / 2, w));
                                if luma.len() == w && chroma.len() == w {
                                    m.row(&luma[ax..ax + aw], &chroma[ax & !1..], ax & 1, out);
                                }
                            }
                            None => put_row(line(if stride < 0 { h - 1 - sy } else { sy }, (ax + aw) * 4).get(ax * 4..).unwrap_or_default(), out),
                        }
                    };
                    let img = scale(&FrameRows { size: [aw, ah], row: &row });
                    let _ = buf.Unlock();
                    img
                };
                if !on_frame(ts, img) {
                    break;
                }
            }
            Ok(())
        })();
        let _ = MFShutdown();
        drop(loan);
        crate::diagnostics::compact_system_heap();
        result
    }
}

/// A video's sound, decoded by Media Foundation (every AAC flavour, MP3,
/// AC-3…) as it is needed: `on_format` gets (channels, sample rate) once,
/// then `on_chunk` each block of interleaved samples, with the time it
/// starts at (100 ns), until it returns false. `seek` is asked before
/// every block for a position to jump to (100 ns); at the end it is polled
/// until it gives one (a replay) or `on_chunk` (called with an empty block)
/// says stop. `Ok(false)`: no audio track.
#[cfg(windows)]
pub fn mp4_audio_stream(
    src: MediaSrc,
    seek: &mut dyn FnMut() -> Option<i64>,
    on_format: &mut dyn FnMut(u16, u32),
    on_chunk: &mut dyn FnMut(i64, Vec<f32>) -> bool,
) -> Result<bool, String> {
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let e = |e: windows::core::Error| e.message().to_string();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(e)?;
        let loan = Loan::of(src);
        let result = (|| -> Result<bool, String> {
            let reader = open_reader(src, &loan, None)?;
            let ix = audio_stream_to_play(&reader, src);
            // Only the sound: don't decode pictures along the way.
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            if reader.SetStreamSelection(ix, true).is_err() {
                return Ok(false);
            }
            let want = MFCreateMediaType().map_err(e)?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(e)?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(e)?;
            want.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(e)?;
            if reader.SetCurrentMediaType(ix, None, &want).is_err() {
                return Ok(false);
            }
            let got = reader.GetCurrentMediaType(ix).map_err(e)?;
            let channels = got.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).map_err(e)?;
            let rate = got.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map_err(e)?;
            if got.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(16) != 16 || channels == 0 || rate == 0 {
                return Err("unexpected audio format".into());
            }
            on_format(channels as u16, rate);
            let mut ended = false;
            loop {
                if let Some(pos) = seek() {
                    let at = windows::core::PROPVARIANT::from(pos.max(0));
                    reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &at).map_err(e)?;
                    ended = false;
                }
                if ended {
                    // Wait for a replay (or to be told to stop).
                    if !on_chunk(0, Vec::new()) {
                        return Ok(true);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    continue;
                }
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(ix, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(e)?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    ended = true;
                    continue;
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer().map_err(e)?;
                let mut ptr = std::ptr::null_mut::<u8>();
                let mut len = 0u32;
                buf.Lock(&mut ptr, None, Some(&mut len)).map_err(e)?;
                let data = std::slice::from_raw_parts(ptr, len as usize);
                let pcm: Vec<f32> = data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
                let _ = buf.Unlock();
                if !on_chunk(ts, pcm) {
                    return Ok(true);
                }
            }
        })();
        let _ = MFShutdown();
        drop(loan);
        result
    }
}

/// A looping clip from decoded frames: `frames` are those stored, `times`
/// their timestamps (100 ns units), `stamps` every decoded frame's. Each kept
/// frame shows until the next kept one; at most `max_frames` are kept.
#[cfg(any(windows, target_os = "linux"))]
fn clip_from_frames(frames: Frames, times: &[i64], stamps: &[i64], max_frames: usize) -> Result<Clip, String> {
    let (Some(&start), Some(&last)) = (times.first(), stamps.last()) else {
        return Err("no frames decoded".into());
    };
    let keep_every = frames.len().div_ceil(max_frames).max(1);
    let last_gap = match stamps {
        [.., before, last] => last - before,
        _ => 1_000_000,
    };
    let end_ts = last + last_gap.max(100_000);
    let mut ends_ms: Vec<u64> = times.iter().step_by(keep_every).skip(1).copied().chain([end_ts]).map(|ts| ((ts - start).max(0) / 10_000) as u64).collect();
    // Strictly increasing ends (some clips repeat timestamps).
    let mut prev = 0;
    for end in ends_ms.iter_mut() {
        *end = (*end).max(prev + 10);
        prev = *end;
    }
    let out = frames.finish(keep_every);
    let [w, h] = out.size().unwrap_or_default();
    log::debug!("gifv: {} frames decoded, {} kept at {w}x{h} ({} KB), {} ms long", stamps.len(), out.len(), out.byte_size() / 1024, ends_ms.last().copied().unwrap_or(0));
    Ok(Clip { frames: Vec::new(), packed: out, ends_ms })
}

/// How many pictures an MP4's video track has (its sample table's count),
/// read from the file's boxes; `None` when it can't be read.
#[cfg(any(windows, target_os = "linux"))]
fn mp4_frame_count(bytes: &[u8]) -> Option<usize> {
    /// The boxes in `data`: (type, contents).
    fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
        std::iter::from_fn(move || {
            let size = be32(data, 0)?;
            let kind = data.get(4..8)?;
            let (head, size) = match size {
                0 => (8, data.len()),
                1 => (16, usize::try_from(u64::from_be_bytes(data.get(8..16)?.try_into().ok()?)).ok()?),
                n => (8, n),
            };
            let body = data.get(head..size)?;
            data = &data[size..];
            Some((kind, body))
        })
    }
    fn child<'a>(data: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
        boxes(data).find(|(k, _)| *k == kind).map(|(_, b)| b)
    }
    fn be32(b: &[u8], at: usize) -> Option<usize> {
        Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
    }
    let moov = child(bytes, b"moov")?;
    boxes(moov).filter(|(k, _)| *k == b"trak").find_map(|(_, trak)| {
        let mdia = child(trak, b"mdia")?;
        // hdlr: version + flags, pre_defined, then the handler type.
        if child(mdia, b"hdlr")?.get(8..12)? != b"vide" {
            return None;
        }
        let stbl = child(child(mdia, b"minf")?, b"stbl")?;
        // stsz: version + flags, sample size, sample count; stz2 (compact):
        // version + flags, reserved + field size, sample count.
        let count = match child(stbl, b"stsz") {
            Some(stsz) => be32(stsz, 8)?,
            None => be32(child(stbl, b"stz2")?, 8)?,
        };
        (count > 0).then_some(count)
    })
}

/// Linux video decoding with GStreamer: a `decodebin` (from an `appsrc` fed
/// with the file's bytes, or a `uridecodebin` reading an address or a
/// downloaded file) feeding an `appsink`, the same shape as Go Live's screen
/// capture in `crates/voice`. Pictures come out as RGBA (converted there,
/// honouring the file's colour space) and sound as S16LE; timestamps are
/// turned into the 100 ns units the rest of this file (and the player) use.
/// GStreamer's own error text can carry the address being played, so it is
/// never shown: errors here are RustCord's own.
#[cfg(target_os = "linux")]
pub(crate) fn gst_init() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gstreamer::init().map_err(|_| "GStreamer couldn't start".to_string())).clone()
}

#[cfg(target_os = "linux")]
fn gst_element(name: &str) -> Result<gstreamer::Element, String> {
    gstreamer::ElementFactory::make(name).build().map_err(|_| "GStreamer couldn't build the playback pipeline".to_string())
}

/// Nanoseconds → 100 ns units (saturating).
#[cfg(target_os = "linux")]
fn gst_to_100ns(ns: u64) -> i64 {
    (ns / 100).min(i64::MAX as u64) as i64
}

/// The address a GStreamer source element reads: an https URL as it is, a
/// file path (a downloaded copy) as a `file://` URI.
#[cfg(target_os = "linux")]
pub(crate) fn gst_uri(source: &str) -> String {
    if source.starts_with("http://") || source.starts_with("https://") || source.starts_with("file://") {
        return source.to_string();
    }
    let mut uri = String::from("file://");
    for c in source.chars() {
        match c {
            '%' => uri.push_str("%25"),
            ' ' => uri.push_str("%20"),
            '#' => uri.push_str("%23"),
            '?' => uri.push_str("%3F"),
            _ => uri.push(c),
        }
    }
    uri
}

/// A clip being decoded: its pipeline, its `appsink`, and the thread feeding it.
#[cfg(target_os = "linux")]
struct GstClip {
    pipeline: gstreamer::Pipeline,
    sink: gstreamer_app::AppSink,
    feed: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl GstClip {
    /// Decode the clip in `bytes`, its pictures at most `max_w` × `max_h`.
    fn start(bytes: &[u8], (max_w, max_h): (usize, usize)) -> Result<Self, String> {
        gst_init()?;
        let fail = || "GStreamer couldn't build the playback pipeline".to_string();
        let decode = gst_element("decodebin")?;
        // Clips are small, and many are decoded one after the other: the
        // chip's decoder takes longer to open than they take in software, its
        // memory is slow to read, and a playing video may need it.
        decode.connect("autoplug-factories", false, |args| {
            let caps = args.get(2)?.get::<gstreamer::Caps>().ok()?;
            let all = gstreamer::ElementFactory::factories_with_type(gstreamer::ElementFactoryType::DECODABLE, gstreamer::Rank::MARGINAL);
            let mut usable: Vec<_> = all.into_iter().filter(|f| !crate::video_player::is_chip_decoder(&f.name()) && f.can_sink_any_caps(&caps)).collect();
            usable.sort_by(|a, b| b.rank().cmp(&a.rank()).then_with(|| a.name().cmp(&b.name())));
            Some(gstreamer::glib::ValueArray::new(usable).to_value())
        });
        let queue = gst_element("queue")?;
        queue.set_property("max-size-buffers", 3u32);
        // Colour and size in one go: RustCord gets the picture as it is kept.
        let convert = gst_element("videoconvertscale")?;
        convert.set_property("n-threads", 2u32);
        convert.set_property("add-borders", false);
        let caps = gstreamer::Caps::builder("video/x-raw")
            .field("format", "RGBA")
            .field("width", gstreamer::IntRange::new(1, max_w.clamp(1, 7680) as i32))
            .field("height", gstreamer::IntRange::new(1, max_h.clamp(1, 7680) as i32))
            .build();
        let sink = gstreamer_app::AppSink::builder().caps(&caps).sync(false).async_(false).max_buffers(3).enable_last_sample(false).build();
        let appsrc = gstreamer_app::AppSrc::builder().block(false).build();
        let pipeline = gstreamer::Pipeline::new();
        pipeline.add_many([appsrc.upcast_ref(), &decode, &queue, &convert, sink.upcast_ref()]).map_err(|_| fail())?;
        gstreamer::Element::link_many([&queue, &convert, sink.upcast_ref()]).map_err(|_| fail())?;
        appsrc.link(&decode).map_err(|_| fail())?;
        // `decodebin` exposes the decoded pads as they appear: the first picture track is taken.
        decode.connect_pad_added(move |_, pad| {
            let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
            let Some(target) = queue.static_pad("sink") else { return };
            if caps.structure(0).is_some_and(|s| s.name().starts_with("video/")) && !target.is_linked() {
                let _ = pad.link(&target);
            }
        });
        let bytes: Arc<[u8]> = Arc::from(bytes);
        let feed = std::thread::Builder::new().name("rustcord-video-feed".into()).spawn(move || {
            for piece in bytes.chunks(64 << 10) {
                if appsrc.push_buffer(gstreamer::Buffer::from_slice(piece.to_vec())).is_err() {
                    return;
                }
            }
            let _ = appsrc.end_of_stream();
        });
        let clip = Self { pipeline, sink, feed: Some(feed.map_err(|_| fail())?) };
        clip.pipeline.set_state(gstreamer::State::Playing).map_err(|_| fail())?;
        Ok(clip)
    }

    /// The next picture, waiting [`GST_POLL`] at most. An error anywhere in
    /// the pipeline (no decoder for the file, a broken file) never reaches
    /// the sink, which would wait for good: it is read off the bus here,
    /// which is drained so its messages don't pile up.
    fn pull(&self) -> Result<GstPulled, String> {
        if let Some(sample) = self.sink.try_pull_sample(gstreamer::ClockTime::from_nseconds(GST_POLL.as_nanos() as u64)) {
            return Ok(GstPulled::Sample(sample));
        }
        if self.sink.is_eos() {
            return Ok(GstPulled::End);
        }
        if let Some(bus) = self.pipeline.bus() {
            while let Some(msg) = bus.pop() {
                match msg.view() {
                    gstreamer::MessageView::Error(_) => return Err("couldn't decode the video".into()),
                    gstreamer::MessageView::Eos(_) => return Ok(GstPulled::End),
                    _ => {}
                }
            }
        }
        Ok(GstPulled::Waiting)
    }
}

/// How long [`GstClip::pull`] waits for a picture before it looks for errors.
#[cfg(target_os = "linux")]
const GST_POLL: Duration = Duration::from_millis(100);

/// No picture for this long, with no error or end either: the pipeline is
/// stuck, and the decode gives up.
#[cfg(target_os = "linux")]
const GST_STALL: Duration = Duration::from_secs(15);

/// What [`GstClip::pull`] got.
#[cfg(target_os = "linux")]
enum GstPulled {
    Sample(gstreamer::Sample),
    /// The end of the stream.
    End,
    /// Nothing yet.
    Waiting,
}

/// Stops the pipeline and the feeding thread (joining it: setting the
/// pipeline to NULL makes its pushes fail, so it ends).
#[cfg(target_os = "linux")]
impl Drop for GstClip {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gstreamer::State::Null);
        if let Some(feed) = self.feed.take() {
            let _ = feed.join();
        }
    }
}

/// [`mp4_frames`] on Linux: frames in showing order, as RGBA and shrunk to
/// fit `within`, each with its timestamp (100 ns) from the file (or counted
/// at ~30 a second when it has none).
#[cfg(target_os = "linux")]
fn gst_read_frames(bytes: &[u8], within: (usize, usize), scale: &dyn Fn(&FrameRows) -> ColorImage, on_frame: &mut dyn FnMut(i64, ColorImage) -> bool) -> Result<(), String> {
    let play = GstClip::start(bytes, within)?;
    let mut seen = 0usize;
    let mut delivered = false;
    let mut failed = None;
    let mut last_sample = Instant::now();
    loop {
        let sample = match play.pull() {
            Ok(GstPulled::Sample(sample)) => sample,
            Ok(GstPulled::End) => break,
            Ok(GstPulled::Waiting) if last_sample.elapsed() < GST_STALL => continue,
            Ok(GstPulled::Waiting) => {
                failed = Some("the video stopped arriving".to_string());
                break;
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        };
        last_sample = Instant::now();
        let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else { continue };
        let ts = buffer.pts().map_or((seen as i64).saturating_mul(333_000), |p| gst_to_100ns(p.nseconds()));
        seen += 1;
        let Ok(info) = gstreamer_video::VideoInfo::from_caps(caps) else { continue };
        let (w, h) = (info.width() as usize, info.height() as usize);
        let Ok(frame) = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info) else { continue };
        let (Ok(stride), Ok(data)) = (usize::try_from(frame.plane_stride()[0]), frame.plane_data(0)) else { continue };
        let row = |y: usize, out: &mut [u8]| {
            let take = (w * 4).min(out.len());
            if let Some(from) = y.checked_mul(stride).and_then(|at| data.get(at..at + take)) {
                out[..take].copy_from_slice(from);
            }
        };
        let img = scale(&FrameRows { size: [w, h], row: &row });
        delivered = true;
        if !on_frame(ts, img) {
            break;
        }
    }
    // (A broken end still leaves the frames before it.)
    if delivered { Ok(()) } else { Err(failed.unwrap_or_else(|| "couldn't decode the video".into())) }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn decode_mp4(_bytes: &[u8], _limits: (usize, usize, usize)) -> Result<Clip, String> {
    Err("video decoding is only available on Windows".into())
}

/// GIF file → frames scaled to fit `limits` (see [`decode_limits`]), with
/// their timing.
fn decode_gif(bytes: &[u8], (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = limited(image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?)?;
    let mut out = Collected::expecting(gif_frame_count(bytes), max_frames * 3, max_frames);
    for f in decoder.into_frames().take(max_frames * 3) {
        let f = f.map_err(|e| e.to_string())?;
        let (num, den) = f.delay().numer_denom_ms();
        // Browsers (and Discord) treat tiny GIF delays as 100 ms.
        let ms = if den == 0 { 100 } else { (num / den.max(1)) as u64 };
        let ms = if ms <= 10 { 100 } else { ms };
        if !out.wants_next() {
            out.skip(ms);
            continue;
        }
        let buf = f.into_buffer();
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        out.push(scale_within(w, h, buf.into_raw(), max_w, max_h), ms);
    }
    out.into_clip(max_frames)
}

/// The most pixels an animation's canvas may have (16.7 million, e.g.
/// 4096 × 4096). A file's header says how big its canvas is, and the decoder
/// allocates it before the first frame: a GIF of a few bytes can claim
/// 65535 × 65535, 17 GB. A bigger animation shows as its first frame only
/// (the still loader has its own limits).
const MAX_CANVAS_PIXELS: u64 = 4096 * 4096;

/// `decoder`, or an error if its header claims a canvas over
/// [`MAX_CANVAS_PIXELS`] or past what a still may take
/// ([`crate::net_images::picture_limits`], which it then also keeps to while
/// decoding frames).
fn limited<D: image::ImageDecoder>(mut decoder: D) -> Result<D, String> {
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > MAX_CANVAS_PIXELS {
        return Err(format!("the animation is too big to play ({w}x{h})"));
    }
    decoder.set_limits(crate::net_images::picture_limits()).map_err(|e| e.to_string())?;
    Ok(decoder)
}

/// Frames from an `AnimationDecoder` (APNG, animated WebP), at full size up to
/// the limits (decorations and profile effects are small already), with timing.
fn decode_frames(frames: image::Frames<'_>, count: Option<usize>, (max_w, max_h, max_frames): (usize, usize, usize)) -> Result<Clip, String> {
    let mut out = Collected::expecting(count, max_frames * 3, max_frames);
    for f in frames.take(max_frames * 3) {
        let f = f.map_err(|e| e.to_string())?;
        let (num, den) = f.delay().numer_denom_ms();
        let ms = if den == 0 { 40 } else { (num / den.max(1)) as u64 };
        let ms = ms.max(16);
        if !out.wants_next() {
            out.skip(ms);
            continue;
        }
        let buf = f.into_buffer();
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        out.push(scale_within(w, h, buf.into_raw(), max_w, max_h), ms);
    }
    out.into_clip(max_frames)
}

/// The clip key of a Lottie sticker drawn `size` px square: `still` keys
/// draw only the first frame (stickers that aren't playing).
pub fn lottie_key(url: &str, size: u32, still: bool) -> String {
    format!("{url}#lottie={size}{}", if still { ",still" } else { "" })
}

/// Lottie JSON → frames (at most 30 a second) `size` px square, as the key
/// asks (see [`lottie_key`]).
fn decode_lottie(bytes: &[u8], key: &str) -> Result<Clip, String> {
    let opts = key.rsplit_once("#lottie=").map(|(_, o)| o).unwrap_or("160");
    let (size, still) = match opts.split_once(',') {
        Some((n, rest)) => (n, rest == "still"),
        None => (opts, false),
    };
    let size: u32 = size.parse().unwrap_or(160).clamp(16, 512);
    let anim = crate::lottie::Animation::parse(bytes)?;
    let to_image = |px: tiny_skia::Pixmap| ColorImage::from_rgba_premultiplied([px.width() as usize, px.height() as usize], px.data());
    if still {
        let px = anim.render(anim.ip, size).ok_or("could not draw the sticker")?;
        return Ok(Clip { frames: vec![Arc::new(to_image(px))], packed: Frames::default(), ends_ms: vec![0] });
    }
    // 60 fps files are drawn at 30: every second frame.
    let step = (anim.fr / 30.0).max(1.0);
    let count = (((anim.op - anim.ip) / step).ceil() as usize).clamp(1, MAX_FRAMES);
    let (mut frames, mut ends_ms) = (Vec::with_capacity(count), Vec::with_capacity(count));
    for k in 0..count {
        let px = anim.render(anim.ip + k as f64 * step, size).ok_or("could not draw the sticker")?;
        frames.push(Arc::new(to_image(px)));
        ends_ms.push((((k + 1) as f64 * step / anim.fr) * 1000.0).round() as u64);
    }
    Ok(Clip { frames, packed: Frames::default(), ends_ms })
}

/// Animated PNG. A plain PNG comes out as a one-frame clip.
fn decode_apng(bytes: &[u8], limits: (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = image::codecs::png::PngDecoder::with_limits(std::io::Cursor::new(bytes), crate::net_images::picture_limits()).map_err(|e| e.to_string())?;
    if !decoder.is_apng().map_err(|e| e.to_string())? {
        let img = crate::net_images::decode_limited(bytes).map_err(|e| e.to_string())?.into_rgba8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        return Ok(Clip { frames: vec![Arc::new(scale_within(w, h, img.into_raw(), limits.0, limits.1))], packed: Frames::default(), ends_ms: vec![1000] });
    }
    let decoder = limited(decoder)?;
    decode_frames(decoder.apng().map_err(|e| e.to_string())?.into_frames(), apng_frame_count(bytes), limits)
}

fn decode_webp(bytes: &[u8], limits: (usize, usize, usize)) -> Result<Clip, String> {
    use image::AnimationDecoder;
    let decoder = limited(image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?)?;
    decode_frames(decoder.into_frames(), webp_frame_count(bytes), limits)
}

/// How many frames a GIF file has, read from its block layout without
/// decoding any picture (None if it isn't laid out as expected).
fn gif_frame_count(b: &[u8]) -> Option<usize> {
    // Past a run of data sub-blocks (each a length byte, then that many bytes),
    // ended by an empty one.
    let skip_sub_blocks = |mut i: usize| -> Option<usize> {
        loop {
            let n = *b.get(i)? as usize;
            i += 1;
            if n == 0 {
                return Some(i);
            }
            i += n;
        }
    };
    let colour_table = |flags: u8| if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
    // Header (6) and logical screen descriptor (7), then the global colour table.
    let mut i = 13 + colour_table(*b.get(10)?);
    let mut frames = 0;
    loop {
        match b.get(i) {
            // Extension: introducer, label, data.
            Some(0x21) => i = skip_sub_blocks(i + 2)?,
            // Image: descriptor (10), local colour table, LZW code size, data.
            Some(0x2C) => {
                i += 10 + colour_table(*b.get(i + 9)?);
                i = skip_sub_blocks(i + 1)?;
                frames += 1;
            }
            // The trailer (or the end of a file without one).
            Some(0x3B) | None => return (frames > 0).then_some(frames),
            Some(_) => return None,
        }
    }
}

/// How many frames an animated WebP has (its ANMF chunks; 1 for a still).
fn webp_frame_count(b: &[u8]) -> Option<usize> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WEBP" {
        return None;
    }
    let (mut i, mut frames) = (12, 0);
    while let Some(head) = b.get(i..i + 8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if &head[..4] == b"ANMF" {
            frames += 1;
        }
        // Chunks are padded to an even size.
        i += 8 + size + (size & 1);
    }
    Some(frames.max(1))
}

/// How many frames an animated PNG says it has (its acTL chunk).
fn apng_frame_count(b: &[u8]) -> Option<usize> {
    let mut i = 8;
    while let Some(head) = b.get(i..i + 8) {
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        match &head[4..8] {
            b"acTL" => {
                let n = b.get(i + 8..i + 12)?;
                return Some(u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize).filter(|n| *n > 0);
            }
            // The animation control comes before the picture data.
            b"IDAT" | b"IEND" => return None,
            _ => {}
        }
        // Length, type, data, CRC.
        i += 12 + size;
    }
    None
}

/// An RGBA picture (`w` × `h`) as egui's pixels, shrunk to fit `max_w` ×
/// `max_h` (keeping its shape) when it is bigger.
pub fn scale_within(w: usize, h: usize, rgba: Vec<u8>, max_w: usize, max_h: usize) -> ColorImage {
    let Some(to) = shrunk_size([w, h], max_w, max_h) else {
        return crate::net_images::rgba_into_image([w, h], rgba);
    };
    if rgba.len() < w * h * 4 {
        return ColorImage::new([1, 1], egui::Color32::TRANSPARENT);
    }
    crate::net_images::rgba_into_image(to, shrink_rgba(&rgba, [w, h], to))
}

/// A video frame, shrunk to fit `max_w` × `max_h` as [`scale_within`]
/// does, read straight from the decoder's memory: a 640x640 frame is not
/// copied whole first (1.6 MB a frame, two decoders at a time while the GIF
/// picker fills).
pub fn fit_within(frame: &FrameRows, max_w: usize, max_h: usize) -> ColorImage {
    match shrunk_size(frame.size, max_w, max_h) {
        Some(to) => crate::net_images::rgba_into_image(to, shrink_rows(frame.size, to, frame.row)),
        None => crate::net_images::rgba_into_image(frame.size, frame.rgba()),
    }
}

/// A decoded video frame of `size` pixels, still in the decoder's memory:
/// `row(y, out)` puts row `y` into `out` as RGBA (`out` comes zeroed).
pub struct FrameRows<'a> {
    pub size: [usize; 2],
    pub row: &'a dyn Fn(usize, &mut [u8]),
}

impl FrameRows<'_> {
    /// The whole frame, RGBA.
    pub fn rgba(&self) -> Vec<u8> {
        let [w, h] = self.size;
        let mut rgba = vec![0u8; w * h * 4];
        for (y, out) in rgba.chunks_exact_mut(w * 4).enumerate().take(h) {
            (self.row)(y, out);
        }
        rgba
    }

    /// The frame shrunk to fit `max` × `max` (keeping its shape) as
    /// `image`'s `thumbnail` does it, the same pixels, read a few rows at a
    /// time instead of from a whole copy; None when it fits already.
    pub fn thumbnail(&self, max: u32) -> Option<ColorImage> {
        let [w, h] = self.size;
        if w as u32 <= max && h as u32 <= max {
            return None;
        }
        // (`image`'s own sizing: the nearer whole size, at least 1.)
        let ratio = (max as f64 / w as f64).min(max as f64 / h as f64);
        let [nw, nh] = [w, h].map(|n| ((n as f64 * ratio).round() as u32).max(1));
        let rows = h.div_ceil(nh as usize) + 2;
        let view = RowView { frame: self, lines: std::cell::RefCell::new(vec![(usize::MAX, vec![0; w * 4]); rows]) };
        let small = image::imageops::thumbnail(&view, nw, nh);
        Some(crate::net_images::rgba_into_image([nw as usize, nh as usize], small.into_raw()))
    }
}

/// A [`FrameRows`] as `image` reads a picture, a pixel at a time: from the
/// last few rows read, each turned into RGBA once.
struct RowView<'a, 'b> {
    frame: &'a FrameRows<'b>,
    lines: std::cell::RefCell<Vec<(usize, Vec<u8>)>>,
}

impl image::GenericImageView for RowView<'_, '_> {
    type Pixel = image::Rgba<u8>;

    fn dimensions(&self) -> (u32, u32) {
        (self.frame.size[0] as u32, self.frame.size[1] as u32)
    }

    fn get_pixel(&self, x: u32, y: u32) -> image::Rgba<u8> {
        let mut lines = self.lines.borrow_mut();
        let count = lines.len();
        let (at, line) = &mut lines[y as usize % count];
        if *at != y as usize {
            line.fill(0);
            (self.frame.row)(y as usize, line);
            *at = y as usize;
        }
        let i = x as usize * 4;
        image::Rgba([line[i], line[i + 1], line[i + 2], line[i + 3]])
    }
}

/// The size a `size` picture shrinks to, to fit `max_w` × `max_h` (keeping
/// its shape), or None when it fits already.
fn shrunk_size([w, h]: [usize; 2], max_w: usize, max_h: usize) -> Option<[usize; 2]> {
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
    (scale < 1.0).then(|| [((w as f32 * scale) as usize).max(1), ((h as f32 * scale) as usize).max(1)])
}

/// [`shrink_rows`] of a picture already in memory, RGBA.
fn shrink_rgba(rgba: &[u8], from: [usize; 2], to: [usize; 2]) -> Vec<u8> {
    let w = from[0];
    shrink_rows(from, to, &|y, out| out.copy_from_slice(&rgba[y * w * 4..][..w * 4]))
}

/// A picture of `from` pixels, read a row at a time (as in [`FrameRows`]),
/// made `to` pixels: the very pixels of `image`'s `resize` with
/// `FilterType::Triangle`, by the same sums, made one row at a time.
/// `image` keeps the whole picture as floats in between (2.9 MB for each
/// frame of a 640x640 video); this keeps one row of them.
fn shrink_rows(from: [usize; 2], to: [usize; 2], row: &dyn Fn(usize, &mut [u8])) -> Vec<u8> {
    let ([w, h], [nw, nh]) = (from, to);
    if from == to {
        return FrameRows { size: from, row }.rgba();
    }
    let (columns, rows) = (triangle_taps(w, nw), triangle_taps(h, nh));
    // The input rows read lately, each kept until one `at_once` rows on
    // takes its place: neighbouring output rows share most of theirs, and
    // each is read (turned into RGBA) once.
    let at_once = rows.iter().map(|(_, wts)| wts.len()).max().unwrap_or(1);
    let mut lines: Vec<(usize, Vec<u8>)> = (0..at_once).map(|_| (usize::MAX, vec![0u8; w * 4])).collect();
    let mut sums = vec![0f32; w * 4];
    let mut out = Vec::with_capacity(nw * nh * 4);
    for (top, weights) in rows {
        // Down first: the input rows under this output row, blended.
        sums.fill(0.0);
        for (i, wt) in weights.iter().enumerate() {
            let (at, line) = &mut lines[(top + i) % at_once];
            if *at != top + i {
                line.fill(0);
                row(top + i, line);
                *at = top + i;
            }
            for (t, &v) in sums.iter_mut().zip(line.iter()) {
                *t += v as f32 * wt;
            }
        }
        // Then across that blended row.
        for (left, weights) in &columns {
            let mut t = [0f32; 4];
            for (j, wt) in weights.iter().enumerate() {
                for (c, v) in t.iter_mut().zip(&sums[(left + j) * 4..][..4]) {
                    *c += v * wt;
                }
            }
            out.extend(t.map(|v| v.clamp(0.0, 255.0).round() as u8));
        }
    }
    out
}

/// For each of `to` positions along one side, the first of the `from`
/// pixels it is made of and how much each counts: a triangle filter, as
/// `image` computes it (wider when shrinking, normalised to add up to 1).
fn triangle_taps(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = from as f32 / to as f32;
    let stretch = ratio.max(1.0);
    (0..to)
        .map(|o| {
            let centre = (o as f32 + 0.5) * ratio;
            let first = ((centre - stretch).floor() as i64).clamp(0, from as i64 - 1);
            let end = ((centre + stretch).ceil() as i64).clamp(first + 1, from as i64);
            let mut weights: Vec<f32> = (first..end).map(|i| (1.0 - ((i as f32 - (centre - 0.5)) / stretch).abs()).max(0.0)).collect();
            let sum = weights.iter().fold(0.0, |s, w| s + w);
            weights.iter_mut().for_each(|w| *w /= sum);
            (first as usize, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files whose audio tracks each have their own sample rate, one track
    /// marked enabled: that one plays, like in Discord. The last file also has
    /// a video track first and rates out of order (16, 48, 8, 32 kHz).
    #[cfg(windows)]
    #[test]
    fn the_enabled_audio_track_is_the_one_played() {
        use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_NOSOCKET, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_VERSION};
        let rate_played = |bytes: &[u8]| unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
            let src = MediaSrc::Bytes(bytes);
            let reader = open_reader(src, &Loan::of(src), None).unwrap();
            let ix = audio_stream_to_play(&reader, src);
            reader.GetNativeMediaType(ix, 0).unwrap().GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap()
        };
        assert_eq!(rate_played(include_bytes!("../testdata/two-audio-tracks-first-enabled.mp4")), 22050);
        assert_eq!(rate_played(include_bytes!("../testdata/two-audio-tracks-second-enabled.mp4")), 44100);
        assert_eq!(rate_played(include_bytes!("../testdata/video-and-four-audio-tracks-third-enabled.mp4")), 48000);
    }

    /// (Linux) Timestamps turn into the 100 ns units the player counts in,
    /// and a downloaded copy's path into the URI its source reads.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_time_and_uri_conversion() {
        assert_eq!(gst_to_100ns(1_500_000_000), 15_000_000);
        assert_eq!(gst_uri("https://cdn.example/x.mp4?token=a&b=c"), "https://cdn.example/x.mp4?token=a&b=c");
        assert_eq!(gst_uri("/tmp/a video.mp4"), "file:///tmp/a%20video.mp4");
    }

    /// (Linux) The 64×64 fixture decodes to a clip and to a first frame.
    /// Where the machine has no GStreamer decoders the decode simply fails,
    /// and the test says so instead of failing with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_clip_and_still_decode_from_the_fixture() {
        let bytes = include_bytes!("../testdata/video-and-four-audio-tracks-third-enabled.mp4");
        match decode_mp4(bytes, (400, 300, 150)) {
            Ok(clip) => {
                assert!(clip.len() >= 1);
                assert_eq!(clip.image(0).size, [64, 64]);
                assert!(clip.ends_ms.last().is_some_and(|&last| last > 0));
            }
            Err(e) => {
                eprintln!("skipping the Linux decode assertions: {e}");
                return;
            }
        }
        let still = mp4_first_frame(bytes, &|f| fit_within(f, 256, 256)).unwrap().expect("a first frame");
        assert_eq!(still.size, [64, 64]);
    }

    #[test]
    fn see_through_frames_keep_their_alpha() {
        let (w, h) = (6usize, 4usize);
        let pixels: Vec<egui::Color32> = (0..w * h).map(|i| if i % 3 == 0 { egui::Color32::TRANSPARENT } else { egui::Color32::from_rgb(200, 40, 40) }).collect();
        let back = Packed::pack(&ColorImage { size: [w, h], pixels: pixels.clone() }).unpack();
        for (a, b) in pixels.iter().zip(&back.pixels) {
            assert_eq!(a.a(), b.a());
            // (Premultiplied: a clear pixel has no colour left.)
            assert!(b.r() <= b.a() && b.g() <= b.a() && b.b() <= b.a());
        }
        // A long clip keeps at most the frames asked for, and its full length.
        let mut c = Collected::default();
        for _ in 0..10 {
            c.push(ColorImage::new([4, 4], egui::Color32::RED), 100);
        }
        let clip = c.into_clip(4).unwrap();
        assert_eq!((clip.len(), clip.ends_ms.last().copied()), (4, Some(1000)));
    }

    #[test]
    fn long_animations_store_only_the_frames_they_keep() {
        use image::{codecs::gif::GifEncoder, Delay, Frame, Rgba, RgbaImage};
        let mut gif = Vec::new();
        GifEncoder::new(&mut gif)
            .encode_frames((0..10u8).map(|i| Frame::from_parts(RgbaImage::from_pixel(4, 4, Rgba([i * 20, 0, 0, 255])), 0, 0, Delay::from_numer_denom_ms(100, 1))))
            .unwrap();
        assert_eq!(gif_frame_count(&gif), Some(10));
        // At most 4 frames: every third (0, 3, 6, 9), each showing for as long
        // as the frames it stands for, as when all ten were kept and thinned.
        let clip = decode_gif(&gif, (400, 300, 4)).unwrap();
        assert_eq!(clip.ends_ms, vec![300, 600, 900, 1000]);
        let reds: Vec<i32> = (0..clip.len()).map(|i| clip.image(i).pixels[0].r() as i32).collect();
        assert_eq!(reds.len(), 4);
        for (red, want) in reds.iter().zip([0, 60, 120, 180]) {
            assert!((red - want).abs() <= 2, "{reds:?}");
        }
        // A file whose frame count can't be read is thinned at the end, the same.
        let mut c = Collected::expecting(None, 30, 4);
        for i in 0..10u8 {
            c.push(ColorImage::new([4, 4], egui::Color32::from_rgb(i * 20, 0, 0)), 100);
        }
        let thinned = c.into_clip(4).unwrap();
        assert_eq!(thinned.ends_ms, clip.ends_ms);
        assert_eq!((0..4).map(|i| thinned.image(i).pixels[0].r()).collect::<Vec<_>>(), vec![0, 60, 120, 180]);
        // Cut short or not a GIF: no count.
        assert_eq!(gif_frame_count(&gif[..gif.len() / 2]), None);
        assert_eq!(gif_frame_count(b"GIF89a"), None);
    }

    #[test]
    fn webp_and_apng_frame_counts_come_from_their_chunks() {
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut c = [kind, &(data.len() as u32).to_le_bytes()[..], data].concat();
            if data.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let body = [b"WEBP".to_vec(), chunk(b"VP8X", &[0; 10]), chunk(b"ANIM", &[0; 6]), chunk(b"ANMF", &[0; 17]), chunk(b"ANMF", &[0; 16]), chunk(b"ANMF", &[0; 3])].concat();
        let webp = [b"RIFF".to_vec(), (body.len() as u32).to_le_bytes().to_vec(), body].concat();
        assert_eq!(webp_frame_count(&webp), Some(3));
        let still = [b"RIFF".to_vec(), 14u32.to_le_bytes().to_vec(), b"WEBP".to_vec(), chunk(b"VP8 ", &[0; 2])].concat();
        assert_eq!(webp_frame_count(&still), Some(1));

        let png_chunk = |kind: &[u8], data: &[u8]| [&(data.len() as u32).to_be_bytes()[..], kind, data, &[0u8; 4][..]].concat();
        let sig = b"\x89PNG\r\n\x1a\n".to_vec();
        let apng = [sig.clone(), png_chunk(b"IHDR", &[0; 13]), png_chunk(b"acTL", &[0, 0, 0, 42, 0, 0, 0, 0]), png_chunk(b"IDAT", &[0; 5])].concat();
        assert_eq!(apng_frame_count(&apng), Some(42));
        let png = [sig, png_chunk(b"IHDR", &[0; 13]), png_chunk(b"IDAT", &[0; 5])].concat();
        assert_eq!(apng_frame_count(&png), None);
    }

    #[test]
    #[cfg(windows)]
    fn mp4_clips_store_only_the_frames_they_keep() {
        let mp4_box = |kind: &[u8], parts: &[&[u8]]| {
            let body = parts.concat();
            [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
        };
        let hdlr = |kind: &[u8]| mp4_box(b"hdlr", &[&[0; 8], kind, &[0; 13]]);
        let stbl = mp4_box(b"stbl", &[&mp4_box(b"stsd", &[&[0; 8]]), &mp4_box(b"stsz", &[&[0; 8], &10u32.to_be_bytes(), &[0; 40]])]);
        let video = mp4_box(b"trak", &[&mp4_box(b"tkhd", &[&[0; 84]]), &mp4_box(b"mdia", &[&mp4_box(b"mdhd", &[&[0; 24]]), &hdlr(b"vide"), &mp4_box(b"minf", &[&stbl])])]);
        let sound = mp4_box(b"trak", &[&mp4_box(b"mdia", &[&hdlr(b"soun"), &mp4_box(b"minf", &[&stbl])])]);
        let moov = mp4_box(b"moov", &[&mp4_box(b"mvhd", &[&[0; 100]]), &sound, &video]);
        let mp4 = [mp4_box(b"ftyp", &[b"isom", &[0; 4]]), moov.clone(), mp4_box(b"mdat", &[&[0; 64]])].concat();
        assert_eq!(mp4_frame_count(&mp4), Some(10));
        assert_eq!(mp4_frame_count(&mp4[..mp4.len() - moov.len() / 2 - 72]), None);
        assert_eq!(mp4_frame_count(b"not a video"), None);

        // Ten frames 100 ms apart, at most four kept: storing only every
        // third (as `decode_mp4` does when the file gives the count) makes
        // the same clip as storing all ten and thinning at the end.
        let frame = |i: usize| Packed::pack(&ColorImage::new([4, 4], egui::Color32::from_rgb(i as u8 * 20, 0, 0)));
        let clip = |kept: &[usize]| {
            let mut frames = Frames::default();
            for &i in kept {
                frames.push(frame(i));
            }
            let times: Vec<i64> = kept.iter().map(|&i| i as i64 * 1_000_000).collect();
            let stamps: Vec<i64> = (0..10).map(|i| i * 1_000_000).collect();
            clip_from_frames(frames, &times, &stamps, 4).unwrap()
        };
        let all = clip(&(0..10).collect::<Vec<_>>());
        let stored = clip(&[0, 3, 6, 9]);
        assert_eq!(all.ends_ms, vec![300, 600, 900, 1000]);
        assert_eq!(stored.ends_ms, all.ends_ms);
        let bytes = |c: &Clip| (0..c.len()).map(|i| c.packed.with_frame(i, |p| p.data.to_vec())).collect::<Vec<_>>();
        assert_eq!(bytes(&stored), bytes(&all));
        assert_eq!(bytes(&all), [0, 3, 6, 9].map(|i| frame(i).data.to_vec()));
    }

    #[test]
    fn packed_frames_round_trip_closely() {
        // A smooth gradient (odd size, to cover the edge samples).
        let (w, h) = (9usize, 7usize);
        let pixels: Vec<egui::Color32> = (0..w * h).map(|i| (i % w, i / w)).map(|(x, y)| egui::Color32::from_rgb((x * 6) as u8, 200 - (y * 6) as u8, 40 + (x + y) as u8)).collect();
        let img = ColorImage { size: [w, h], pixels };
        let packed = Packed::pack(&img);
        assert_eq!(packed.data.len(), w * h + 2 * 5 * 4);
        let back = packed.unpack();
        assert_eq!(back.size, [w, h]);
        for (a, b) in img.pixels.iter().zip(&back.pixels) {
            for (x, y) in [(a.r(), b.r()), (a.g(), b.g()), (a.b(), b.b())] {
                assert!((x as i32 - y as i32).abs() <= 12, "{a:?} vs {b:?}");
            }
        }
        // Grey stays grey.
        let grey = ColorImage { size: [2, 2], pixels: vec![egui::Color32::from_gray(128); 4] };
        let back = Packed::pack(&grey).unpack();
        assert!(back.pixels.iter().all(|p| (p.r() as i32 - 128).abs() <= 2 && p.r() == p.g() && p.g() == p.b()));
    }

    /// egui 0.29's own test for "this is a GIF, I'll play it" (`is_gif_uri`).
    fn egui_plays(uri: &str) -> bool {
        uri.ends_with(".gif") || uri.contains(".gif#")
    }

    #[test]
    fn frame_uris_never_look_like_gifs_to_egui() {
        for url in [
            "https://a/x.gif",
            "https://a/x.gif#anim",
            "https://a/x.gif?size=96",
            "https://a/x.gif?size=96#anim",
            "https://a/p?u=x.gif",
            "https://a/x.png#.gif",
            "https://a/x.png#a.gif#b",
            "bytes://upload/1/x.gif",
            "https://a/x.mp4",
        ] {
            let key = clip_key(url);
            let frame = format!("{key}{FRAME_TAG}12");
            assert!(!egui_plays(&frame), "{frame}");
            assert_eq!(split_frame_uri(&frame), Some((key.as_ref(), 12)), "{url}");
            // A key is its own key, and its file is the address it came from.
            assert_eq!(clip_key(&key), key, "{url}");
            assert_eq!(clip_source(&key), url.split('#').next().unwrap(), "{url}");
        }
        // Nothing is touched that didn't need it.
        assert!(matches!(clip_key("https://a/x.gif?size=96"), std::borrow::Cow::Borrowed(_)));
        assert!(matches!(clip_key("https://a/x.mp4#anim"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn effect_layers_decode_at_card_size() {
        let url = "https://cdn.discordapp.com/assets/collectibles/effect.png";
        // Rounded up to 64 px, never past the usual limit.
        let key = effect_key(url, 300.0);
        assert_eq!(key, format!("{url}#{EFFECT_TAG}320"));
        assert_eq!(effect_key(url, 290.0), key);
        assert_eq!(decode_limits_within(&key, EFFECT_MAX), (320, EFFECT_MAX.1, MAX_FRAMES));
        assert_eq!(decode_limits_within(&effect_key(url, 4000.0), EFFECT_MAX).0, EFFECT_MAX.0);
        assert_eq!(decode_limits_within(&effect_key(url, 0.0), EFFECT_MAX).0, 64);
        // A layer without the tag (avatar decorations) keeps the usual limits.
        assert_eq!(decode_limits_within(url, EFFECT_MAX), (EFFECT_MAX.0, EFFECT_MAX.1, MAX_FRAMES));
        // The file is still the layer's own address, and frames find their clip.
        assert_eq!(clip_key(&key), key);
        assert_eq!(clip_source(&key), url);
        let frame = format!("{key}{FRAME_TAG}12");
        assert_eq!(split_frame_uri(&frame), Some((key.as_str(), 12)));
    }

    #[test]
    fn frames_come_back_exactly_in_any_order() {
        // Frames that change a little each time, one of them see-through (so
        // bigger: stored whole, and the one after it too), more than
        // `WHOLE_EVERY` of them.
        let n = WHOLE_EVERY * 2 + 5;
        let frame = |i: usize| {
            let a = if i == 20 { 128 } else { 255 };
            let pixels = (0..64).map(|p| egui::Color32::from_rgba_premultiplied(((p + i) % 50) as u8, (i * 3) as u8, 7, a)).collect();
            Packed::pack(&ColorImage { size: [8, 8], pixels })
        };
        let mut frames = Frames::default();
        for i in 0..n {
            frames.push(frame(i));
        }
        let whole: Vec<usize> = (0..n).filter(|&i| !frames.stored[i].diff).collect();
        assert_eq!(whole, [0, 20, 21, WHOLE_EVERY, WHOLE_EVERY * 2]);
        for i in [0, 1, 2, 40, 39, 20, 21, n - 1, 5, n + 3] {
            assert_eq!(frames.with_frame(i, |p| p.data.to_vec()), frame(i.min(n - 1)).data.to_vec(), "frame {i}");
        }
        let thinned = frames.finish(3);
        assert_eq!(thinned.len(), n.div_ceil(3));
        for (k, i) in (0..n).step_by(3).enumerate() {
            assert_eq!(thinned.with_frame(k, |p| p.data.to_vec()), frame(i).data.to_vec(), "kept frame {k}");
        }
        // Kept all in one block, the same frames come back.
        let mut frames = Frames::default();
        for i in 0..n {
            frames.push(frame(i));
        }
        let size = frames.stored.iter().map(|s| s.lz4_len).sum::<usize>();
        let one = frames.finish(1);
        assert_eq!(one.bytes.len(), size);
        for i in [3, 0, n - 1, 33, 32, 20] {
            assert_eq!(one.with_frame(i, |p| p.data.to_vec()), frame(i).data.to_vec(), "frame {i} from the block");
        }
    }

    #[test]
    fn shrinking_gives_the_pixels_image_gives() {
        for (from, to) in [([640, 640], [288, 288]), ([498, 280], [288, 161]), ([401, 7], [400, 6]), ([33, 900], [10, 288]), ([5, 5], [1, 1])] {
            // Noisy colour and alpha, so every weight shows.
            let px: Vec<u8> = (0..from[0] * from[1] * 4).map(|i| (i * 7919 % 251) as u8 ^ (i / 13) as u8).collect();
            let img = image::RgbaImage::from_raw(from[0] as u32, from[1] as u32, px.clone()).unwrap();
            let theirs = image::imageops::resize(&img, to[0] as u32, to[1] as u32, image::imageops::FilterType::Triangle).into_raw();
            assert!(super::shrink_rgba(&px, from, to) == theirs, "{from:?} → {to:?}");
        }
    }

    #[test]
    fn thumbnails_from_rows_are_image_s_own() {
        for (from, max) in [([640, 640], 256), ([498, 280], 256), ([300, 900], 256), ([257, 3], 256)] {
            let px: Vec<u8> = (0..from[0] * from[1] * 4).map(|i| (i * 7919 % 251) as u8 ^ (i / 13) as u8).collect();
            let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(from[0] as u32, from[1] as u32, px.clone()).unwrap());
            let theirs = img.thumbnail(max, max).into_rgba8();
            let row = |y: usize, out: &mut [u8]| out.copy_from_slice(&px[y * from[0] * 4..][..from[0] * 4]);
            let ours = FrameRows { size: from, row: &row }.thumbnail(max).unwrap();
            assert_eq!(ours.size, [theirs.width() as usize, theirs.height() as usize], "{from:?}");
            assert!(ours.pixels == crate::net_images::rgba_into_image(ours.size, theirs.into_raw()).pixels, "{from:?}");
        }
        assert!(FrameRows { size: [256, 10], row: &|_, _| {} }.thumbnail(256).is_none());
    }

    #[test]
    fn big_blocks_are_memory_of_their_own() {
        let mut block = Block::default();
        let piece: Vec<u8> = (0..MAPPED_FROM / 4).map(|i| (i % 251) as u8).collect();
        for _ in 0..3 {
            block.extend(&piece);
        }
        assert!(matches!(block, Block::Heap(_)));
        block.extend(&piece);
        assert!(matches!(block, Block::Mapped(_)));
        // Past its room, it moves to a bigger mapping, bytes and all.
        let big = vec![7; MAPPING_ROOM];
        block.extend(&big);
        assert!(matches!(&block, Block::Mapped(m) if m.room >= MAPPING_ROOM + MAPPED_FROM));
        assert_eq!(block.len(), MAPPED_FROM + MAPPING_ROOM);
        assert!(block[..MAPPED_FROM].chunks(piece.len()).all(|c| c == piece));
        assert!(block[MAPPED_FROM..].iter().all(|&b| b == 7));
        // Given back from another thread, as clips are.
        std::thread::spawn(move || drop(block)).join().unwrap();
    }
}
