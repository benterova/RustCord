//! The playing video's picture on Linux, drawn by the GPU straight from what
//! the decoder made: brightness and colour (NV12 or I420) in textures of
//! their own, turned into RGB by a shader as they are drawn, at the size they
//! are shown. The processor converts and scales nothing.
//!
//! A hardware decoder's picture (V4L2) isn't even copied: the textures are
//! the decoder's own buffer (a DMA-BUF, through EGL). Reading such a buffer
//! with the processor is very slow, as it is not cached. A software decoder's
//! picture is uploaded, 1.5 bytes a pixel.
//!
//! The decoder's thread hands pictures to a [`Slot`]; a [`Surface`] shows the
//! latest one from a paint callback, on the UI thread.

use eframe::egui;
use eframe::egui_glow::{self, ShaderVersion};
use eframe::glow::{self, HasContext, PixelUnpackData};
use gstreamer_video::prelude::*;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A decoded picture, still in the decoder's memory.
pub struct Picture {
    pub sample: gstreamer::Sample,
    pub info: gstreamer_video::VideoInfo,
    pub turn: Turn,
}

impl Picture {
    /// The size it is shown at: square pixels, turned upright.
    pub fn shown_size(&self) -> [f32; 2] {
        let par = self.info.par();
        let w = self.info.width() as f32 * (par.numer().max(1) as f32 / par.denom().max(1) as f32);
        let h = self.info.height() as f32;
        if self.turn.sideways() { [h, w] } else { [w, h] }
    }
}

/// How a picture is turned (and mirrored) to be upright: phones store
/// portrait videos lying on their side, with a note in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Turn {
    /// Quarter turns clockwise.
    quarters: u8,
    /// Mirrored left to right first.
    flip: bool,
}

impl Turn {
    /// From GStreamer's `image-orientation` tag.
    pub fn from_tag(tag: &str) -> Self {
        let (flip, degrees) = match tag.strip_prefix("flip-") {
            Some(rest) => (true, rest),
            None => (false, tag),
        };
        let quarters = match degrees {
            "rotate-90" => 1,
            "rotate-180" => 2,
            "rotate-270" => 3,
            _ => 0,
        };
        Self { quarters, flip }
    }

    pub fn sideways(self) -> bool {
        self.quarters % 2 == 1
    }

    /// The matrix (by columns) from a place in the shown picture to the place
    /// in the stored one, both from the middle.
    fn matrix(self) -> [f32; 4] {
        let [a, b, c, d]: [f32; 4] = match self.quarters {
            1 => [0.0, -1.0, 1.0, 0.0],
            2 => [-1.0, 0.0, 0.0, -1.0],
            3 => [0.0, 1.0, -1.0, 0.0],
            _ => [1.0, 0.0, 0.0, 1.0],
        };
        // (The stored x is mirrored last on the way back.)
        if self.flip { [-a, b, -c, d] } else { [a, b, c, d] }
    }
}

/// Where the decoder's thread leaves its latest picture.
#[derive(Default)]
pub struct Slot {
    next: Mutex<Option<Picture>>,
    /// The latest picture's size as shown.
    size: Mutex<Option<[f32; 2]>>,
    /// When the video was last on screen.
    seen: Mutex<Option<Instant>>,
    /// The graphics driver couldn't use the decoder's buffers.
    pub refused: AtomicBool,
    pub arrived: AtomicU64,
    pub shown: AtomicU64,
}

impl Slot {
    pub fn put(&self, picture: Picture) {
        #[cfg(feature = "dev-hooks")]
        let picture = match crate::diagnostics::dev_var("RUSTCORD_DEV_DMABUF").as_deref() {
            // As if the graphics driver took the first pictures only.
            Ok("refuse") => {
                self.refused.fetch_or(self.arrived.load(Ordering::Relaxed) == 90, Ordering::Relaxed);
                picture
            }
            Ok(_) => dev_dma_buffer(picture),
            Err(_) => picture,
        };
        *lock(&self.size) = Some(picture.shown_size());
        *lock(&self.next) = Some(picture);
        self.arrived.fetch_add(1, Ordering::Relaxed);
    }

    /// Let go of a picture that was never shown (its buffer is the decoder's).
    pub fn clear(&self) {
        *lock(&self.next) = None;
    }

    pub fn size(&self) -> Option<[f32; 2]> {
        *lock(&self.size)
    }

    pub fn mark_seen(&self) {
        *lock(&self.seen) = Some(Instant::now());
    }

    pub fn unseen_for(&self) -> Option<std::time::Duration> {
        lock(&self.seen).map(|at| at.elapsed())
    }
}

/// Buffers a shown picture is kept for after the next one took its place: the
/// GPU may still be reading it, and the decoder must not write into it.
const KEEP_SHOWN: usize = 2;
/// Buffers the picture's path holds on to at once, for the decoder to add to
/// its own: the one waiting, the one shown, the ones before it.
pub const BUFFERS_HELD: u32 = 2 + KEEP_SHOWN as u32;

/// Draws a [`Slot`]'s pictures.
pub struct Surface {
    slot: Arc<Slot>,
    gl: Mutex<Textures>,
}

#[derive(Default)]
struct Textures {
    planes: Vec<glow::Texture>,
    /// The planes are a decoder's buffers, not storage of their own.
    borrowed: bool,
    /// What the storage was made for: format and size.
    made_for: Option<(gstreamer_video::VideoFormat, u32, u32)>,
    shown: Option<Shown>,
    held: VecDeque<gstreamer::Sample>,
}

#[derive(Clone, Copy)]
struct Shown {
    size: [f32; 2],
    turn: Turn,
    three_planes: bool,
    colour: Colour,
}

/// Textures whose video is gone, to be deleted where there is a GL context.
static GARBAGE: Mutex<Vec<glow::Texture>> = Mutex::new(Vec::new());

/// Delete the textures of videos that have gone (UI thread).
pub fn collect_garbage(gl: &glow::Context) {
    for t in lock(&GARBAGE).drain(..) {
        // SAFETY: a texture this module made, in the window's context, used by nothing any more.
        unsafe { gl.delete_texture(t) };
    }
}

impl Drop for Textures {
    fn drop(&mut self) {
        lock(&GARBAGE).append(&mut self.planes);
    }
}

impl Surface {
    pub fn new(slot: Arc<Slot>) -> Arc<Self> {
        Arc::new(Self { slot, gl: Mutex::default() })
    }

    /// The paint callback that draws it, for [`egui::PaintCallback`]. One is
    /// made per video: the same one again tells eframe that nothing changed.
    pub fn callback(self: &Arc<Self>, rounding: f32) -> Arc<egui_glow::CallbackFn> {
        let surface = self.clone();
        Arc::new(egui_glow::CallbackFn::new(move |info, painter| surface.draw(painter.gl(), &info, rounding)))
    }

    /// Give the decoder its buffers back (it is stopping). The picture on
    /// screen stays.
    pub fn release(&self) {
        self.slot.clear();
        lock(&self.gl).held.clear();
    }

    fn draw(&self, gl: &glow::Context, info: &egui::PaintCallbackInfo, rounding: f32) {
        self.slot.mark_seen();
        collect_garbage(gl);
        let mut t = lock(&self.gl);
        if let Some(picture) = lock(&self.slot.next).take() {
            match t.take_picture(gl, &picture) {
                Ok(()) => {
                    self.slot.shown.fetch_add(1, Ordering::Relaxed);
                    t.held.push_back(picture.sample);
                    while t.held.len() > KEEP_SHOWN {
                        t.held.pop_front();
                    }
                }
                Err(e) => {
                    log::warn!("video: {e}");
                    self.slot.refused.store(true, Ordering::Relaxed);
                }
            }
        }
        let Some(shown) = t.shown else { return };
        let mut program = PROGRAM.lock().unwrap_or_else(|e| e.into_inner());
        if program.is_none() {
            *program = Some(Program::new(gl));
        }
        let Some(Ok(p)) = program.as_ref() else { return };
        let px = info.viewport_in_pixels();
        let (w, h) = (px.width_px as f32, px.height_px as f32);
        // SAFETY: GL calls on the UI thread inside egui's paint, with objects of
        // this context; egui sets its own state again after a callback.
        unsafe {
            gl.use_program(Some(p.program));
            gl.bind_vertex_array(Some(p.vao));
            for (i, plane) in t.planes.iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(*plane));
            }
            for (i, name) in p.planes.iter().enumerate() {
                gl.uniform_1_i32(name.as_ref(), i as i32);
            }
            gl.uniform_1_i32(p.three_planes.as_ref(), i32::from(shown.three_planes));
            gl.uniform_matrix_3_f32_slice(p.to_rgb.as_ref(), false, &shown.colour.matrix);
            gl.uniform_3_f32_slice(p.black.as_ref(), &shown.colour.black);
            gl.uniform_matrix_2_f32_slice(p.turn.as_ref(), false, &shown.turn.matrix());
            gl.uniform_2_f32(p.size.as_ref(), w, h);
            gl.uniform_1_f32(p.rounding.as_ref(), rounding * info.pixels_per_point);
            // Drawn much smaller than it is, a picture is read in four places a pixel.
            gl.uniform_1_i32(p.shrunk.as_ref(), i32::from(shown.size[0] > w * 1.3));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(None);
        }
    }
}

/// A plane of a picture: which one, its size, and whether it holds one or two
/// bytes a pixel.
struct Plane {
    index: usize,
    w: u32,
    h: u32,
    two: bool,
}

fn planes(info: &gstreamer_video::VideoInfo) -> Vec<Plane> {
    let (w, h) = (info.width(), info.height());
    let half = |v: u32| v.div_ceil(2);
    let mut out = vec![Plane { index: 0, w, h, two: false }];
    if info.format() == gstreamer_video::VideoFormat::I420 {
        out.extend([1, 2].map(|index| Plane { index, w: half(w), h: half(h), two: false }));
    } else {
        out.push(Plane { index: 1, w: half(w), h: half(h), two: true });
    }
    out
}

impl Textures {
    fn take_picture(&mut self, gl: &glow::Context, picture: &Picture) -> Result<(), String> {
        let info = &picture.info;
        let buffer = picture.sample.buffer().ok_or("a picture without a buffer")?;
        let layout = planes(info);
        let dma = dma_layout(buffer, info);
        let made_for = (info.format(), info.width(), info.height());
        if self.borrowed != dma.is_some() || self.planes.len() != layout.len() || (dma.is_none() && self.made_for != Some(made_for)) {
            // SAFETY: as in `draw`.
            unsafe {
                for t in self.planes.drain(..) {
                    gl.delete_texture(t);
                }
                for _ in &layout {
                    let t = gl.create_texture()?;
                    gl.bind_texture(glow::TEXTURE_2D, Some(t));
                    for (name, value) in [
                        (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                        (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                    ] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
                    }
                    self.planes.push(t);
                }
            }
            self.borrowed = dma.is_some();
            self.made_for = None;
        }
        match dma {
            Some((fd, places)) => {
                let egl = EGL.get().and_then(|e| e.as_ref()).ok_or("the graphics driver can't show the decoder's buffers")?;
                for ((plane, &texture), &(offset, stride)) in layout.iter().zip(&self.planes).zip(&places) {
                    // SAFETY: as in `draw`.
                    unsafe { gl.bind_texture(glow::TEXTURE_2D, Some(texture)) };
                    egl.show(fd, plane, offset, stride)?;
                }
            }
            None => {
                let frame = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buffer, info).map_err(|_| "a picture that can't be read")?;
                self.upload(gl, &frame, &layout)?;
                self.made_for = Some(made_for);
            }
        }
        self.shown = Some(Shown {
            size: picture.shown_size(),
            turn: picture.turn,
            three_planes: layout.len() == 3,
            colour: Colour::of(info),
        });
        Ok(())
    }

    fn upload(&self, gl: &glow::Context, frame: &gstreamer_video::VideoFrameRef<&gstreamer::BufferRef>, layout: &[Plane]) -> Result<(), String> {
        for (plane, &texture) in layout.iter().zip(&self.planes) {
            let bytes = if plane.two { 2 } else { 1 };
            let stride = usize::try_from(frame.plane_stride()[plane.index]).map_err(|_| "a picture stored upside down")?;
            let data = frame.plane_data(plane.index as u32).map_err(|_| "a picture with a plane missing")?;
            if stride % bytes != 0 || stride < plane.w as usize * bytes || data.len() < stride * (plane.h as usize - 1) + plane.w as usize * bytes {
                return Err("a picture with an unknown layout".into());
            }
            let (inner, format) = if plane.two { (glow::RG8, glow::RG) } else { (glow::R8, glow::RED) };
            // SAFETY: as in `draw`; the driver reads `h` rows of `stride` bytes
            // (the last one only `w` pixels), which the check above found in `data`.
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, (stride / bytes) as i32);
                if self.made_for.is_none() {
                    gl.tex_image_2d(glow::TEXTURE_2D, 0, inner as i32, plane.w as i32, plane.h as i32, 0, format, glow::UNSIGNED_BYTE, Some(data));
                } else {
                    gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, plane.w as i32, plane.h as i32, format, glow::UNSIGNED_BYTE, PixelUnpackData::Slice(data));
                }
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            }
        }
        Ok(())
    }
}

/// The DMA-BUF a picture is in, and where in it each plane starts and how far
/// apart its rows are. None for a picture in ordinary memory.
fn dma_layout(buffer: &gstreamer::BufferRef, info: &gstreamer_video::VideoInfo) -> Option<(i32, Vec<(i32, i32)>)> {
    if buffer.n_memory() != 1 || info.format() != gstreamer_video::VideoFormat::Nv12 {
        return None;
    }
    let memory = buffer.peek_memory(0);
    let fd = memory.downcast_memory_ref::<gstreamer_allocators::DmaBufMemory>()?.fd();
    let start = memory.offset();
    let (offsets, strides): (Vec<usize>, Vec<i32>) = match buffer.meta::<gstreamer_video::VideoMeta>() {
        Some(meta) => (meta.offset().to_vec(), meta.stride().to_vec()),
        None => (info.offset().to_vec(), info.stride().to_vec()),
    };
    let places = offsets.iter().zip(&strides).take(2).map(|(o, s)| Some((i32::try_from(start + o).ok()?, *s))).collect::<Option<Vec<_>>>()?;
    (places.len() == 2).then_some((fd, places))
}

/// Dev aid (`RUSTCORD_DEV_DMABUF=1`; `refuse`: see [`Slot::put`]): the picture as a DMA-BUF laid out the way
/// Qualcomm's decoder does it (rows of a multiple of 128 bytes, the colour after
/// a multiple of 32 rows), made with the kernel's udmabuf, to test the way
/// through EGL on a computer without such a decoder.
#[cfg(feature = "dev-hooks")]
fn dev_dma_buffer(picture: Picture) -> Picture {
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    use std::os::unix::fs::FileExt;
    use gstreamer_allocators::prelude::*;
    let made = || -> Result<Picture, String> {
        let e = |e: std::io::Error| e.to_string();
        let info = &picture.info;
        let (w, h) = (info.width() as usize, info.height() as usize);
        let frame = gstreamer_video::VideoFrameRef::from_buffer_ref_readable(picture.sample.buffer().ok_or("no buffer")?, info).map_err(|e| e.to_string())?;
        let (stride, rows) = (w.next_multiple_of(128), h.next_multiple_of(32));
        let mut bytes = vec![0u8; (stride * (rows + rows / 2)).next_multiple_of(4096)];
        let plane = |i: u32| frame.plane_data(i).map(|d| (d, frame.plane_stride()[i as usize] as usize)).map_err(|e| e.to_string());
        let (light, from) = plane(0)?;
        for y in 0..h {
            bytes[y * stride..][..w].copy_from_slice(&light[y * from..][..w]);
        }
        for y in 0..h / 2 {
            let row = &mut bytes[(rows + y) * stride..][..w];
            if info.format() == gstreamer_video::VideoFormat::I420 {
                for i in 1..3 {
                    let (colour, from) = plane(i)?;
                    for x in 0..w / 2 {
                        row[x * 2 + i as usize - 1] = colour[y * from + x];
                    }
                }
            } else {
                let (colour, from) = plane(1)?;
                row.copy_from_slice(&colour[y * from..][..w]);
            }
        }
        #[repr(C)]
        struct Create {
            memfd: u32,
            flags: u32,
            offset: u64,
            size: u64,
        }
        const UDMABUF_CREATE: u64 = 0x4018_7542;
        let device = std::fs::File::open("/dev/udmabuf").map_err(e)?;
        // SAFETY: plain system calls with arguments of the kernel's types; each
        // descriptor is checked and gets one owner.
        let (dma, allocator) = unsafe {
            let fd = libc::memfd_create(c"rustcord-test".as_ptr(), libc::MFD_ALLOW_SEALING);
            if fd < 0 {
                return Err(e(std::io::Error::last_os_error()));
            }
            let file = std::fs::File::from_raw_fd(fd);
            file.write_all_at(&bytes, 0).map_err(e)?;
            libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK);
            let create = Create { memfd: fd as u32, flags: 0, offset: 0, size: bytes.len() as u64 };
            let dma = libc::ioctl(device.as_raw_fd(), UDMABUF_CREATE as _, &create);
            if dma < 0 {
                return Err(e(std::io::Error::last_os_error()));
            }
            (std::fs::File::from_raw_fd(dma), gstreamer_allocators::DmaBufAllocator::new())
        };
        // SAFETY: the descriptor is a DMA-BUF of this size, handed over to the memory.
        let memory = unsafe { allocator.alloc_dmabuf(dma.into_raw_fd(), bytes.len()) }.map_err(|e| e.to_string())?;
        let mut buffer = gstreamer::Buffer::new();
        let at = buffer.get_mut().ok_or("shared")?;
        at.append_memory(memory);
        gstreamer_video::VideoMeta::add_full(at, gstreamer_video::VideoFrameFlags::empty(), gstreamer_video::VideoFormat::Nv12, w as u32, h as u32, &[0, stride * rows], &[stride as i32, stride as i32]).map_err(|e| e.to_string())?;
        let info = gstreamer_video::VideoInfo::builder(gstreamer_video::VideoFormat::Nv12, w as u32, h as u32).colorimetry(&info.colorimetry()).build().map_err(|e| e.to_string())?;
        Ok(Picture { sample: gstreamer::Sample::builder().buffer(&buffer).build(), info, turn: picture.turn })
    };
    made().unwrap_or_else(|e| {
        log::warn!("video: no test DMA-BUF: {e}");
        picture
    })
}

/// Whether hardware decoders' buffers can be shown without a copy.
pub fn shows_dma_buffers() -> bool {
    EGL.get().is_some_and(Option::is_some)
}

type GetCurrentDisplay = unsafe extern "C" fn() -> *mut c_void;
type QueryString = unsafe extern "C" fn(*mut c_void, i32) -> *const c_char;
type CreateImage = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
type DestroyImage = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type ImageToTexture = unsafe extern "C" fn(u32, *mut c_void);

/// The EGL calls that make a texture of a DMA-BUF. (GStreamer's and the
/// window library's own wrappers don't offer them.)
struct Egl {
    display: *mut c_void,
    create_image: CreateImage,
    destroy_image: DestroyImage,
    image_to_texture: ImageToTexture,
    /// The layout of the buffer's pixels can be told (rows, not tiles).
    modifiers: bool,
}

// SAFETY: a display handle and functions, which EGL lets any thread use; they
// are used on the UI thread only, where the window's context is current.
unsafe impl Send for Egl {}
// SAFETY: as above.
unsafe impl Sync for Egl {}

static EGL: OnceLock<Option<Egl>> = OnceLock::new();

/// Look the EGL calls up, once, with the window's context current.
pub fn init(cc: &eframe::CreationContext) {
    EGL.get_or_init(|| {
        // Only a Wayland window is sure to be EGL's (an X11 one may be GLX's).
        use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        if !cc.display_handle().is_ok_and(|h| matches!(h.as_raw(), RawDisplayHandle::Wayland(_))) {
            return None;
        }
        let get = cc.get_proc_address?;
        let find = |name: &CStr| Some(get(name)).filter(|p| !p.is_null());
        // SAFETY: the functions have these types in the EGL and GL_OES_EGL_image
        // specifications, and none of them is null; the strings EGL returns are
        // static and end in a zero.
        let egl = unsafe {
            let current_display = std::mem::transmute::<*const c_void, GetCurrentDisplay>(find(c"eglGetCurrentDisplay")?);
            let query_string = std::mem::transmute::<*const c_void, QueryString>(find(c"eglQueryString")?);
            let display = current_display();
            if display.is_null() {
                return None;
            }
            const EGL_EXTENSIONS: i32 = 0x3055;
            let extensions = query_string(display, EGL_EXTENSIONS);
            if extensions.is_null() {
                return None;
            }
            let extensions = CStr::from_ptr(extensions).to_string_lossy();
            let has = |name: &str| extensions.split(' ').any(|e| e == name);
            if !has("EGL_KHR_image_base") || !has("EGL_EXT_image_dma_buf_import") {
                return None;
            }
            Egl {
                display,
                create_image: std::mem::transmute::<*const c_void, CreateImage>(find(c"eglCreateImageKHR")?),
                destroy_image: std::mem::transmute::<*const c_void, DestroyImage>(find(c"eglDestroyImageKHR")?),
                image_to_texture: std::mem::transmute::<*const c_void, ImageToTexture>(find(c"glEGLImageTargetTexture2DOES")?),
                modifiers: has("EGL_EXT_image_dma_buf_import_modifiers"),
            }
        };
        Some(egl)
    });
    log::info!("video: hardware decoders' pictures {}", if shows_dma_buffers() { "are shown without a copy" } else { "can't be shown here, decoding in software" });
}

impl Egl {
    /// Make the bound texture show one plane of the DMA-BUF `fd`.
    fn show(&self, fd: i32, plane: &Plane, offset: i32, stride: i32) -> Result<(), String> {
        const fn fourcc(c: [u8; 4]) -> i32 {
            i32::from_le_bytes(c)
        }
        let format = if plane.two { fourcc(*b"GR88") } else { fourcc(*b"R8  ") };
        let mut attributes = vec![
            0x3057, plane.w as i32, // EGL_WIDTH
            0x3056, plane.h as i32, // EGL_HEIGHT
            0x3271, format, // EGL_LINUX_DRM_FOURCC_EXT
            0x3272, fd, // EGL_DMA_BUF_PLANE0_FD_EXT
            0x3273, offset, // EGL_DMA_BUF_PLANE0_OFFSET_EXT
            0x3274, stride, // EGL_DMA_BUF_PLANE0_PITCH_EXT
        ];
        if self.modifiers {
            // EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT and _HI_EXT: DRM_FORMAT_MOD_LINEAR.
            attributes.extend([0x3443, 0, 0x3444, 0]);
        }
        attributes.push(0x3038); // EGL_NONE
        const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
        // SAFETY: a list that ends in EGL_NONE, no context and no client buffer,
        // as EGL_EXT_image_dma_buf_import asks; the picture that owns `fd` is
        // held by the caller, and EGL takes its own hold on the memory. The
        // texture keeps the image's memory after the image is destroyed.
        unsafe {
            let image = (self.create_image)(self.display, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attributes.as_ptr());
            if image.is_null() {
                return Err("the graphics driver refused the decoder's buffer".into());
            }
            (self.image_to_texture)(glow::TEXTURE_2D, image);
            (self.destroy_image)(self.display, image);
        }
        Ok(())
    }
}

/// From a picture's brightness and colour to RGB.
#[derive(Clone, Copy)]
struct Colour {
    /// By columns: what Y, Cb and Cr add to R, G and B.
    matrix: [f32; 9],
    /// The Y, Cb and Cr of black.
    black: [f32; 3],
}

impl Colour {
    fn of(info: &gstreamer_video::VideoInfo) -> Self {
        use gstreamer_video::{VideoColorMatrix as M, VideoColorRange as R};
        let c = info.colorimetry();
        let (kr, kb) = match c.matrix() {
            M::Bt601 | M::Fcc => (0.299, 0.114),
            M::Bt709 => (0.2126, 0.0722),
            M::Bt2020 => (0.2627, 0.0593),
            M::Smpte240m => (0.212, 0.087),
            // Not said: as players guess it, by the size.
            _ if info.height().min(info.width()) >= 720 => (0.2126, 0.0722),
            _ => (0.299, 0.114),
        };
        Self::from_weights(kr, kb, c.range() == R::Range0_255)
    }

    fn from_weights(kr: f32, kb: f32, full: bool) -> Self {
        let kg = 1.0 - kr - kb;
        let (y, c, black) = if full { (1.0, 1.0, 0.0) } else { (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0) };
        let (cr, cb) = (2.0 * (1.0 - kr) * c, 2.0 * (1.0 - kb) * c);
        Self {
            matrix: [y, y, y, 0.0, -cb * kb / kg, cb, cr, -cr * kr / kg, 0.0],
            black: [black, 128.0 / 255.0, 128.0 / 255.0],
        }
    }
}

struct Program {
    program: glow::Program,
    vao: glow::VertexArray,
    planes: [Option<glow::UniformLocation>; 3],
    three_planes: Option<glow::UniformLocation>,
    to_rgb: Option<glow::UniformLocation>,
    black: Option<glow::UniformLocation>,
    turn: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    rounding: Option<glow::UniformLocation>,
    shrunk: Option<glow::UniformLocation>,
}

/// One for all videos, made when the first one is drawn.
static PROGRAM: Mutex<Option<Result<Program, ()>>> = Mutex::new(None);

const VERTEX: &str = r"
out vec2 at;
void main() {
    // The four corners, (0, 0) at the top left.
    at = vec2(float(gl_VertexID / 2), float(gl_VertexID - 2 * (gl_VertexID / 2)));
    gl_Position = vec4(at.x * 2.0 - 1.0, 1.0 - at.y * 2.0, 0.0, 1.0);
}
";

const FRAGMENT: &str = r"
uniform sampler2D plane0;
uniform sampler2D plane1;
uniform sampler2D plane2;
uniform bool three_planes;
uniform bool shrunk;
uniform mat3 to_rgb;
uniform vec3 black;
uniform mat2 turn;
uniform vec2 size;
uniform float rounding;
in vec2 at;
out vec4 colour;
void main() {
    vec2 uv = turn * (at - 0.5) + 0.5;
    vec3 yuv;
    if (shrunk) {
        vec2 dx = dFdx(uv) * 0.25;
        vec2 dy = dFdy(uv) * 0.25;
        yuv.x = 0.25 * (texture(plane0, uv - dx - dy).r + texture(plane0, uv + dx - dy).r
                      + texture(plane0, uv - dx + dy).r + texture(plane0, uv + dx + dy).r);
    } else {
        yuv.x = texture(plane0, uv).r;
    }
    yuv.yz = three_planes ? vec2(texture(plane1, uv).r, texture(plane2, uv).r) : texture(plane1, uv).rg;
    vec3 rgb = clamp(to_rgb * (yuv - black), 0.0, 1.0);
    vec2 corner = abs(at - 0.5) * size - size * 0.5 + rounding;
    float outside = length(max(corner, 0.0)) - rounding;
    float cover = rounding > 0.0 ? clamp(0.5 - outside, 0.0, 1.0) : 1.0;
    colour = vec4(rgb * cover, cover);
}
";

impl Program {
    fn new(gl: &glow::Context) -> Result<Self, ()> {
        Self::build(gl).map_err(|e| log::warn!("video: the picture's shader can't be built: {e}"))
    }

    fn build(gl: &glow::Context) -> Result<Self, String> {
        let version = ShaderVersion::get(gl);
        if !version.is_new_shader_interface() {
            return Err("OpenGL 3.1 or OpenGL ES 3.0 is needed".into());
        }
        let precision = if version.is_embedded() { "precision highp float;\n" } else { "" };
        // SAFETY: as in `Surface::draw`; everything made here is of this context.
        unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, &format!("{}{precision}{source}", version.version_declaration()));
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            let find = |name: &str| gl.get_uniform_location(program, name);
            Ok(Self {
                program,
                vao: gl.create_vertex_array()?,
                planes: [find("plane0"), find("plane1"), find("plane2")],
                three_planes: find("three_planes"),
                to_rgb: find("to_rgb"),
                black: find("black"),
                turn: find("turn"),
                size: find("size"),
                rounding: find("rounding"),
                shrunk: find("shrunk"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(c: &Colour, yuv: [f32; 3]) -> [u8; 3] {
        let v: Vec<f32> = yuv.iter().zip(c.black).map(|(v, b)| v / 255.0 - b).collect();
        std::array::from_fn(|row| ((0..3).map(|col| c.matrix[col * 3 + row] * v[col]).sum::<f32>().clamp(0.0, 1.0) * 255.0).round() as u8)
    }

    #[test]
    fn black_white_and_red_come_out_right() {
        let hd = Colour::from_weights(0.2126, 0.0722, false);
        assert_eq!(rgb(&hd, [16.0, 128.0, 128.0]), [0, 0, 0]);
        assert_eq!(rgb(&hd, [235.0, 128.0, 128.0]), [255, 255, 255]);
        // BT.709's red is (63, 102, 240).
        let [r, g, b] = rgb(&hd, [63.0, 102.0, 240.0]);
        assert!(r >= 254 && g <= 2 && b <= 2, "{r} {g} {b}");
        let full = Colour::from_weights(0.299, 0.114, true);
        assert_eq!(rgb(&full, [255.0, 128.0, 128.0]), [255, 255, 255]);
    }

    #[test]
    fn a_turned_picture_is_read_from_the_right_corner() {
        let from = |tag: &str, [x, y]: [f32; 2]| {
            let [a, b, c, d] = Turn::from_tag(tag).matrix();
            [a * x + c * y, b * x + d * y]
        };
        let top_left = [-0.5, -0.5];
        assert_eq!(from("rotate-0", top_left), [-0.5, -0.5]);
        // Turned a quarter clockwise, the stored bottom left comes to the top left.
        assert_eq!(from("rotate-90", top_left), [-0.5, 0.5]);
        assert_eq!(from("rotate-180", top_left), [0.5, 0.5]);
        assert_eq!(from("rotate-270", top_left), [0.5, -0.5]);
        assert_eq!(from("flip-rotate-0", top_left), [0.5, -0.5]);
        assert!(Turn::from_tag("rotate-90").sideways() && !Turn::from_tag("rotate-180").sideways());
    }
}
