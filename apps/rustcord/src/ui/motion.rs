//! Opening and closing motion for everything that floats: popouts, menus,
//! tooltips, dialogs and their dimmed backdrops.
//!
//! One pass at the end of each frame ([`end_frame`]) eases in every floating
//! layer that has just appeared and, from the copy it keeps of each open
//! layer's last frame, eases out the ones that have gone. Surfaces don't opt
//! in; one whose motion Discord defines says which with [`tag`], and one that
//! is always on screen opts out with [`Motion::Still`].
//!
//! The numbers are Discord's:
//! - popouts slide 10 px into place in 0.2 s, CSS `ease-out`, without fading
//!   (web client, read 2026-12-01);
//! - modals fade in while growing from 90 % on a spring and leave on a
//!   stiffer one that doesn't bounce, with the backdrop fading along
//!   (Phoenix, Discord's native client).
//!
//! Phoenix moves things on springs ([`Spring`]), worked out from the time
//! since they started rather than stepped frame by frame, so they move the
//! same at any frame rate, and one that turns round halfway (a modal opened
//! again while it closes) carries on from where it is, at the speed it had.
//!
//! Nothing here runs while nothing floats, and frames are only asked for
//! while something is mid-motion. Settings → Accessibility switches it off,
//! and so does Reduced Motion.

use eframe::egui::{
    self,
    emath::TSTransform,
    epaint::{shape_transform::adjust_colors, ClippedShape},
    layers::ShapeIdx,
    Color32, LayerId, Order, Rect, Vec2,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Settings → Accessibility → "Open and close animations".
pub static ENABLED: AtomicBool = AtomicBool::new(true);

/// A layer with more shapes than this isn't copied for a closing animation
/// (a whole settings page): it opens with motion and closes at once.
const MAX_KEPT: usize = 3000;

/// A damped spring: a mass on a spring of `stiffness`, slowed by `damping`.
/// Solved exactly from the time since it started, so it moves the same at any
/// frame rate.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spring {
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

/// Settled: this close to its target (in the animated unit), and slower than
/// this many units per radian of the spring's own frequency.
const SETTLE: f32 = 0.002;
/// No spring runs longer than this, whatever its numbers.
const LONGEST: f32 = 1.0;
/// How near a damping ratio of 1 counts as critical damping.
const CRITICAL: f32 = 1e-3;

impl Spring {
    pub const fn new(stiffness: f32, damping: f32) -> Self {
        Self { stiffness, damping, mass: 1.0 }
    }

    /// Critically damped (the fastest that doesn't overshoot) at natural
    /// frequency `omega`: 95 % of the way in 4.74 / `omega` seconds.
    pub const fn critical(omega: f32) -> Self {
        Self::new(omega * omega, 2.0 * omega)
    }

    /// Phoenix's modal card opening: just past its size, then back.
    pub const MODAL_OPEN: Self = Self::new(1000.0, 48.0);
    /// Phoenix's modal card closing: stiffer, and damped past bouncing.
    pub const MODAL_CLOSE: Self = Self::new(1200.0, 80.0);
    /// Fitted to a 60 fps recording of Phoenix (no numbers of its own are
    /// known): the member list sliding in, "Voice Connected" rising, the chat
    /// making room for a message, a new reaction. 95 % there in 0.1 s.
    pub const SLIDE: Self = Self::critical(47.4);
    /// Fitted to the same recording: a new message fading in, 95 % in 0.2 s.
    pub const FADE: Self = Self::critical(23.7);
    /// The chat and the channel list on switching, rows making room, a picture
    /// turned: 95 % there in 0.13 s.
    pub const SWITCH: Self = Self::critical(36.0);
    /// A picture opening from its place in the chat, and going back: 95 %
    /// there in 0.18 s and 0.14 s.
    pub const VIEWER_OPEN: Self = Self::critical(26.0);
    pub const VIEWER_CLOSE: Self = Self::critical(34.0);
    /// Phoenix's `press_look` on its buttons (clamped there: it stops at its
    /// target instead of passing it).
    pub const PRESS: Self = Self::new(300.0, 27.0);

    /// Natural frequency (radians per second) and damping ratio.
    fn canonical(self) -> (f32, f32) {
        let (m, k) = (self.mass.max(1e-4), self.stiffness.max(1e-4));
        ((k / m).sqrt(), self.damping / (2.0 * (k * m).sqrt()))
    }

    /// Where the spring is `t` seconds after it started `x0` from its target
    /// moving at `v0` per second: its distance from the target and velocity.
    pub fn solve(self, x0: f32, v0: f32, t: f32) -> (f32, f32) {
        let (w, zeta) = self.canonical();
        if zeta < 1.0 - CRITICAL {
            let a = zeta * w;
            let wd = w * (1.0 - zeta * zeta).sqrt();
            let b = (v0 + a * x0) / wd;
            let e = (-a * t).exp();
            let (sin, cos) = (wd * t).sin_cos();
            (e * (x0 * cos + b * sin), e * ((b * wd - a * x0) * cos - (x0 * wd + a * b) * sin))
        } else if zeta > 1.0 + CRITICAL {
            let root = (zeta * zeta - 1.0).sqrt();
            let (slow, fast) = (-w * (zeta - root), -w * (zeta + root));
            let c_slow = (v0 - fast * x0) / (slow - fast);
            let c_fast = x0 - c_slow;
            let (es, ef) = ((slow * t).exp(), (fast * t).exp());
            (c_slow * es + c_fast * ef, c_slow * slow * es + c_fast * fast * ef)
        } else {
            let e = (-w * t).exp();
            let b = v0 + w * x0;
            (e * (x0 + b * t), e * (b - w * (x0 + b * t)))
        }
    }

    /// Close enough to its target, slowly enough, to stop.
    pub fn settled(self, x: f32, v: f32) -> bool {
        x.abs() <= SETTLE && v.abs() <= SETTLE * self.canonical().0
    }

    /// A spring set off from rest at 0 toward 1, `t` seconds in: where it is
    /// (past 1 while it overshoots) and whether it has settled. Before it
    /// starts (`t` below 0) it waits at 0.
    pub fn progress(self, t: f32) -> (f32, bool) {
        if t <= 0.0 {
            return (0.0, false);
        }
        let (x, v) = self.solve(-1.0, 0.0, t);
        if t >= LONGEST || self.settled(x, v) {
            (1.0, true)
        } else {
            (1.0 + x, false)
        }
    }
}

/// The longest step motion takes in one frame. After a frame that took longer
/// (a chat laid out for the first time), it goes on from where it was seen.
const LONGEST_STEP: f64 = 0.034;

/// The time motion runs on, in seconds: it passes like the real one while
/// frames follow each other, and at most [`LONGEST_STEP`] from one to the next.
pub fn clock(ctx: &egui::Context) -> f64 {
    let time = ctx.input(|i| i.time);
    let id = egui::Id::new("motion_clock");
    ctx.data_mut(|d| {
        let (last, clock) = d.get_temp_mut_or(id, (time, 0.0_f64));
        *clock += (time - *last).clamp(0.0, LONGEST_STEP);
        *last = time;
        *clock
    })
}

/// A length on its way to `target`.
#[derive(Clone, Copy)]
struct Glide {
    target: f32,
    /// How far it was from there, how fast it went, and when.
    x0: f32,
    v0: f32,
    since: f64,
    spring: Spring,
}

impl Glide {
    /// Its distance from the target and speed, or `None` once it's there.
    fn at(&self, now: f64) -> Option<(f32, f32)> {
        let t = (now - self.since) as f32;
        let (x, v) = self.spring.solve(self.x0, self.v0, t);
        let scale = (self.x0.abs() + self.v0.abs() / self.spring.canonical().0).max(1e-3);
        (t < LONGEST && !self.spring.settled(x / scale, v / scale)).then_some((x, v))
    }
}

/// Send the length kept under `id` to `target`: from where it is at the speed
/// it has if it's still on its way, else from `from`.
pub fn glide_to(ctx: &egui::Context, id: egui::Id, from: f32, target: f32, spring: Spring) {
    let now = clock(ctx);
    let (at, v0) = ctx.data(|d| d.get_temp::<Glide>(id)).and_then(|g| g.at(now).map(|(x, v)| (g.target + x, v))).unwrap_or((from, 0.0));
    glide_from(ctx, id, at, v0, target, spring);
}

/// Send the length kept under `id` to `target` from `from`, at speed `v0`.
pub fn glide_from(ctx: &egui::Context, id: egui::Id, from: f32, v0: f32, target: f32, spring: Spring) {
    if enabled() {
        let glide = Glide { target, x0: from - target, v0, since: clock(ctx), spring };
        ctx.data_mut(|d| d.insert_temp(id, glide));
        ctx.request_repaint();
    }
}

/// Where the length kept under `id` is, asking for frames until it arrives;
/// `None` when it's at rest.
pub fn glide_at(ctx: &egui::Context, id: egui::Id) -> Option<f32> {
    let glide = ctx.data(|d| d.get_temp::<Glide>(id))?;
    match glide.at(clock(ctx)).filter(|_| enabled()) {
        Some((x, _)) => {
            ctx.request_repaint();
            Some(glide.target + x)
        }
        None => {
            ctx.data_mut(|d| d.remove::<Glide>(id));
            None
        }
    }
}

/// Forget the length kept under `id`: it is where it was going.
pub fn glide_stop(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.remove::<Glide>(id));
}

/// Start the motion kept under `id` (now), for [`progress`].
pub fn start(ctx: &egui::Context, id: egui::Id) {
    if enabled() {
        let now = clock(ctx);
        ctx.data_mut(|d| d.insert_temp(id, now));
    }
}

/// How far the motion [`start`]ed under `id` has come on `spring`, from 0 to
/// 1 (1 when none is running), asking for frames until it settles.
pub fn progress(ctx: &egui::Context, id: egui::Id, spring: Spring) -> f32 {
    let Some(since) = ctx.data(|d| d.get_temp::<f64>(id)) else { return 1.0 };
    let now = clock(ctx);
    let (p, done) = spring.progress((now - since) as f32);
    if done || !enabled() {
        ctx.data_mut(|d| d.remove::<f64>(id));
        return 1.0;
    }
    ctx.request_repaint();
    p
}

/// How a floating layer arrives and leaves.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Motion {
    /// Chosen from the layer: a backdrop fades, a centred card over one is a
    /// modal, a tooltip or menu fades in growing slightly.
    Auto,
    /// Discord's popout: slides in from this offset.
    Slide(Vec2),
    /// Discord's modal: fades in growing from 90 %, on springs.
    Modal,
    /// Always on screen (a floating panel, a drag ghost): left alone.
    Still,
}

/// How a layer gets from one end to the other.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Run {
    /// For a time, along an easing curve.
    Timed { secs_in: f32, secs_out: f32, quad: bool },
    /// On springs, one each way.
    Springs { open: Spring, close: Spring },
}

/// The numbers behind a [`Motion`].
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spec {
    run: Run,
    /// Size it grows from (and, for modals, shrinks back to).
    scale: f32,
    slide: Vec2,
    fade_in: bool,
    shrink_out: bool,
}

impl Spec {
    /// `dimmed`: a backdrop (a layer covering the window) is up this frame.
    fn of(motion: Motion, order: Order, rect: Rect, screen: Rect, dimmed: bool) -> Self {
        let plain = Self { run: Run::Timed { secs_in: 0.14, secs_out: 0.1, quad: false }, scale: 0.96, slide: Vec2::ZERO, fade_in: true, shrink_out: false };
        let springs = Run::Springs { open: Spring::MODAL_OPEN, close: Spring::MODAL_CLOSE };
        let modal = Self { run: springs, scale: 0.9, shrink_out: true, ..plain };
        match motion {
            Motion::Slide(slide) => Self { run: Run::Timed { secs_in: 0.2, secs_out: 0.1, quad: false }, scale: 1.0, slide, fade_in: false, ..plain },
            Motion::Modal => modal,
            // A backdrop (or a page as big as the window): no growing, and it
            // fades along with the modal on it.
            _ if covers(rect, screen) => Self { run: springs, scale: 1.0, ..plain },
            // A dialog: centred over a backdrop.
            _ if dimmed && (rect.center().x - screen.center().x).abs() <= 1.5 => modal,
            _ if order == Order::Tooltip => Self { run: Run::Timed { secs_in: 0.1, secs_out: 0.08, quad: false }, ..plain },
            _ => plain,
        }
    }

    /// Where the layer is `t` seconds after it started out from `from` (its
    /// place, 0 gone to 1 in place, and speed): its place, its speed, and
    /// whether it got there. Timed motion always starts from an end.
    fn sample(&self, arriving: bool, from: (f32, f32), t: f32) -> (f32, f32, bool) {
        match self.run {
            Run::Timed { secs_in, secs_out, quad } => {
                let x = (t / if arriving { secs_in } else { secs_out }).clamp(0.0, 1.0);
                let e = if quad { 1.0 - (1.0 - x) * (1.0 - x) } else { ease_out(x) };
                (if arriving { e } else { 1.0 - e }, 0.0, x >= 1.0)
            }
            Run::Springs { open, close } => {
                let (spring, target) = if arriving { (open, 1.0) } else { (close, 0.0) };
                let (x, v) = spring.solve(from.0 - target, from.1, t);
                if t >= LONGEST || spring.settled(x, v) {
                    (target, 0.0, true)
                } else {
                    (target + x, v, false)
                }
            }
        }
    }

    /// The layer `e` of the way in (1 = in place, a little more while a
    /// spring overshoots): its transform and opacity.
    fn at(&self, e: f32, rect: Rect, arriving: bool) -> (TSTransform, f32) {
        let scale = if arriving || self.shrink_out { self.scale + (1.0 - self.scale) * e } else { 1.0 };
        let slide = if arriving { self.slide * (1.0 - e) } else { Vec2::ZERO };
        let alpha = if arriving && !self.fade_in { 1.0 } else { e.clamp(0.0, 1.0) };
        (TSTransform::new(rect.center().to_vec2() * (1.0 - scale) + slide, scale), alpha)
    }
}

/// Whether `rect` covers (nearly) the whole window.
fn covers(rect: Rect, screen: Rect) -> bool {
    rect.width() >= screen.width() * 0.9 && rect.height() >= screen.height() * 0.9
}

/// A CSS `cubic-bezier(p1, p2)` timing curve at `x` (0 to 1).
pub fn cubic_bezier(p1: (f32, f32), p2: (f32, f32), x: f32) -> f32 {
    let curve = |a: f32, b: f32, s: f32| 3.0 * (1.0 - s) * (1.0 - s) * s * a + 3.0 * (1.0 - s) * s * s * b + s * s * s;
    let slope = |a: f32, b: f32, s: f32| 3.0 * (1.0 - s) * (1.0 - s) * a + 6.0 * (1.0 - s) * s * (b - a) + 3.0 * s * s * (1.0 - b);
    let mut s = x.clamp(0.0, 1.0);
    for _ in 0..8 {
        let d = slope(p1.0, p2.0, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - (curve(p1.0, p2.0, s) - x) / d).clamp(0.0, 1.0);
    }
    curve(p1.1, p2.1, s)
}

/// CSS `ease`: cubic-bezier(0.25, 0.1, 0.25, 1).
pub fn ease(x: f32) -> f32 {
    cubic_bezier((0.25, 0.1), (0.25, 1.0), x)
}

/// CSS `ease-out`: cubic-bezier(0, 0, 0.58, 1).
pub fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let bez = |t: f32, a: f32, b: f32| 3.0 * (1.0 - t) * (1.0 - t) * t * a + 3.0 * (1.0 - t) * t * t * b + t * t * t;
    let (mut lo, mut hi, mut t) = (0.0, 1.0, x);
    for _ in 0..16 {
        let cx = bez(t, 0.0, 0.58);
        if (cx - x).abs() < 1e-4 {
            break;
        }
        if cx < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    bez(t, 0.0, 1.0)
}

struct Open {
    spec: Spec,
    key: u64,
    since: f64,
    /// Where it set out from and how fast (0 for a fresh start; a closing
    /// one's place and speed when it came back).
    from: (f32, f32),
    rect: Rect,
    /// Its shapes as last painted, for the way out.
    last: Vec<ClippedShape>,
    pass: u64,
}

struct Ghost {
    layer: LayerId,
    spec: Spec,
    rect: Rect,
    since: f64,
    from: (f32, f32),
    shapes: Vec<ClippedShape>,
}

#[derive(Default)]
pub(super) struct State {
    open: HashMap<LayerId, Open>,
    ghosts: Vec<Ghost>,
    /// This frame's [`tag`]s.
    tags: HashMap<LayerId, (Motion, u64)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Each window has its own layers and pointer.
pub(super) fn swap_window(other: &mut State) {
    STATE.with(|s| std::mem::swap(&mut *s.borrow_mut(), other));
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed) && !super::REDUCED_MOTION.load(Relaxed)
}

/// Say how the layer `ui` paints into moves (each frame it's shown). When
/// `key` changes, it arrives again: a popout reused for someone else.
pub fn tag(ui: &egui::Ui, motion: Motion, key: u64) {
    if enabled() {
        let layer = ui.layer_id();
        STATE.with(|s| s.borrow_mut().tags.insert(layer, (motion, key)));
    }
}

pub(super) fn fade(shape: &mut egui::Shape, alpha: f32) {
    if alpha < 1.0 {
        adjust_colors(shape, move |c| *c = faded(*c, alpha));
    }
}

/// `c` at `alpha` of its strength. Text laid out without a colour carries
/// egui's placeholder, which is swapped for the shape's own (already faded)
/// colour when drawn: changing it would paint the marker itself, in green.
fn faded(c: Color32, alpha: f32) -> Color32 {
    if c == Color32::PLACEHOLDER {
        c
    } else {
        c.gamma_multiply(alpha)
    }
}

/// Run once per frame, after everything is drawn.
pub fn end_frame(ctx: &egui::Context) {
    if !enabled() {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if !s.open.is_empty() || !s.ghosts.is_empty() || !s.tags.is_empty() {
                *s = State::default();
            }
        });
        return;
    }
    let (now, screen, pass) = (clock(ctx), ctx.screen_rect(), ctx.cumulative_pass_nr());
    let textures = ctx.tex_manager();
    // Floating layers drawn this frame or the last, with where they are.
    // (Layers something else is already moving, a drag ghost, are left out.)
    let floating: Vec<(LayerId, Option<Rect>)> = ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .into_iter()
            .filter(|l| matches!(l.order, Order::Middle | Order::Foreground | Order::Tooltip) && !m.layer_transforms.contains_key(l))
            .map(|l| (l, m.area_rect(l.id)))
            .collect()
    });
    // A backdrop is up: a centred card over it is a modal.
    let dimmed = floating.iter().any(|(_, r)| r.is_some_and(|r| covers(r, screen)));
    let moving = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        if floating.is_empty() && s.open.is_empty() && s.ghosts.is_empty() {
            s.tags.clear();
            return false;
        }
        let mut moving = false;
        ctx.graphics_mut(|g| {
            for (layer, rect) in floating {
                let Some(list) = g.get_mut(layer).filter(|l| !l.is_empty()) else { continue };
                let (motion, key) = s.tags.get(&layer).copied().unwrap_or((Motion::Auto, 0));
                if motion == Motion::Still {
                    s.open.remove(&layer);
                    continue;
                }
                let rect = rect.unwrap_or(screen);
                let spec = Spec::of(motion, layer.order, rect, screen, dimmed);
                let ghosts = &s.ghosts;
                let open = s.open.entry(layer).or_insert_with(|| {
                    // Back while still on its way out: a spring turns round
                    // where it is, keeping its speed.
                    let from = ghosts
                        .iter()
                        .find(|gh| gh.layer == layer && matches!(gh.spec.run, Run::Springs { .. }))
                        .map_or((0.0, 0.0), |gh| {
                            let (x, v, _) = gh.spec.sample(false, gh.from, (now - gh.since) as f32);
                            (x, v)
                        });
                    Open { spec, key, since: now, from, rect, last: Vec::new(), pass }
                });
                if open.key != key {
                    (open.since, open.from) = (now, (0.0, 0.0));
                }
                (open.spec, open.key, open.rect, open.pass) = (spec, key, rect, pass);
                s.ghosts.retain(|gh| gh.layer != layer);
                let count = list.next_idx().0;
                open.last.clear();
                if count <= MAX_KEPT {
                    open.last.extend(list.all_entries().cloned());
                }
                let (e, _, done) = spec.sample(true, open.from, (now - open.since) as f32);
                if !done {
                    let (transform, alpha) = spec.at(e, rect, true);
                    for i in 0..count {
                        list.mutate_shape(ShapeIdx(i), |c| fade(&mut c.shape, alpha));
                    }
                    list.transform(transform);
                    moving = true;
                }
            }
            // The ones that weren't drawn this frame: on their way out, from
            // wherever they had got to.
            let gone: Vec<LayerId> = s.open.iter().filter(|(_, o)| o.pass != pass).map(|(l, _)| *l).collect();
            for layer in gone {
                if let Some(o) = s.open.remove(&layer).filter(|o| !o.last.is_empty()) {
                    let (x, v, _) = o.spec.sample(true, o.from, (now - o.since) as f32);
                    s.ghosts.push(Ghost { layer, spec: o.spec, rect: o.rect, since: now, from: (x, v), shapes: o.last });
                }
            }
            let textures = textures.read();
            s.ghosts.retain(|gh| {
                let (e, _, done) = gh.spec.sample(false, gh.from, (now - gh.since) as f32);
                if done {
                    return false;
                }
                let (transform, alpha) = gh.spec.at(e, gh.rect, false);
                let list = g.entry(gh.layer);
                for c in &gh.shapes {
                    // (Pictures the surface let go of as it closed have no
                    // texture any more.)
                    let texture = c.shape.texture_id();
                    if matches!(texture, egui::TextureId::Managed(_)) && textures.meta(texture).is_none() {
                        continue;
                    }
                    let mut shape = c.shape.clone();
                    fade(&mut shape, alpha);
                    shape.transform(transform);
                    list.add(transform.mul_rect(c.clip_rect), shape);
                }
                moving = true;
                true
            });
        });
        s.tags.clear();
        moving
    });
    if moving {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_turns_round_where_it_is_and_comes_to_rest() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("length");
        let mut time = 0.0;
        let mut frame = |step: f64, go: Option<f32>| {
            time += step;
            let mut at = None;
            let out = ctx.run(egui::RawInput { time: Some(time), ..Default::default() }, |ctx| {
                if let Some(target) = go {
                    glide_to(ctx, id, 100.0 - target, target, Spring::SLIDE);
                }
                at = glide_at(ctx, id);
            });
            (at, out.viewport_output.values().any(|v| v.repaint_delay.is_zero()))
        };
        // (egui itself asks for a second frame at the start.)
        frame(0.0, None);
        frame(1.0, None);
        assert_eq!(frame(1.0, None), (None, false));
        assert_eq!(frame(1.0, Some(100.0)), (Some(0.0), true));
        // One frame that took half a second is one step.
        let out = frame(0.5, None).0.expect("on its way");
        assert!(out > 10.0 && out < 90.0, "{out}");
        let turned = frame(0.0, Some(0.0)).0.expect("on its way back");
        assert!((turned - out).abs() < 0.01, "{turned} from {out}");
        let further = frame(0.004, None).0.expect("still moving");
        assert!(further > out, "it keeps its speed first: {further} after {out}");
        let mut frames = 0;
        while frame(1.0 / 90.0, None).0.is_some() {
            frames += 1;
            assert!(frames < 60);
        }
        assert_eq!(frame(1.0 / 90.0, None), (None, false), "at rest nothing asks for frames");
    }

    #[test]
    fn ease_out_matches_css() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        // cubic-bezier(0, 0, 0.58, 1) at x = 0.5 is 0.6845 (Chrome).
        assert!((ease_out(0.5) - 0.6845).abs() < 0.005, "{}", ease_out(0.5));
        assert!(ease_out(0.25) < ease_out(0.5) && ease_out(0.5) < ease_out(0.75));
    }

    #[test]
    fn fading_keeps_uncoloured_text_uncoloured() {
        // A label painted with `painter.galley(pos, galley, colour)`: its
        // glyphs hold the placeholder until they're drawn.
        let ctx = egui::Context::default();
        let mut galley = None;
        let _ = ctx.run(Default::default(), |ctx| {
            galley = Some(ctx.fonts(|f| f.layout_no_wrap("Activity".into(), egui::FontId::default(), Color32::PLACEHOLDER)));
        });
        let mut shape = egui::Shape::galley(egui::Pos2::ZERO, galley.unwrap(), Color32::WHITE);
        fade(&mut shape, 0.5);
        let egui::Shape::Text(text) = &shape else { panic!("a text shape") };
        assert_eq!(text.fallback_color, Color32::WHITE.gamma_multiply(0.5));
        let glyphs: Vec<Color32> = text.galley.rows.iter().flat_map(|r| r.visuals.mesh.vertices.iter().map(|v| v.color)).collect();
        assert!(!glyphs.is_empty() && glyphs.iter().all(|c| *c == Color32::PLACEHOLDER), "{:?}", glyphs.first());
    }

    #[test]
    fn popout_slides_without_fading() {
        let rect = Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(300.0, 400.0));
        let spec = Spec::of(Motion::Slide(egui::vec2(10.0, 0.0)), Order::Foreground, rect, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0)), false);
        let (t, alpha) = spec.at(0.0, rect, true);
        assert_eq!((t.translation, t.scaling, alpha), (egui::vec2(10.0, 0.0), 1.0, 1.0));
        let (t, _) = spec.at(1.0, rect, true);
        assert_eq!(t, TSTransform::IDENTITY);
    }

    #[test]
    fn modal_grows_from_its_centre() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let rect = Rect::from_center_size(screen.center(), egui::vec2(600.0, 400.0));
        let spec = Spec::of(Motion::Modal, Order::Foreground, rect, screen, false);
        let (t, alpha) = spec.at(0.0, rect, true);
        assert_eq!((t.scaling, alpha), (0.9, 0.0));
        // The centre stays where it is.
        assert!((t * rect.center() - rect.center()).length() < 0.001);
        // On the way out it shrinks back.
        assert_eq!(spec.at(0.0, rect, false).0.scaling, 0.9);
    }

    #[test]
    fn a_centred_card_over_a_backdrop_is_a_modal() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let card = Rect::from_center_size(screen.center() + egui::vec2(0.0, 40.0), egui::vec2(440.0, 300.0));
        let modal = Spec::of(Motion::Modal, Order::Foreground, card, screen, false);
        assert_eq!(Spec::of(Motion::Auto, Order::Tooltip, card, screen, true), modal);
        // Without a backdrop it's a popup; off-centre, a menu on the dialog.
        assert_ne!(Spec::of(Motion::Auto, Order::Foreground, card, screen, false), modal);
        assert_ne!(Spec::of(Motion::Auto, Order::Foreground, card.translate(egui::vec2(30.0, 0.0)), screen, true), modal);
        // The backdrop fades on the modal's springs, without growing.
        let backdrop = Spec::of(Motion::Auto, Order::Foreground, screen, screen, true);
        assert_eq!((backdrop.run, backdrop.scale), (modal.run, 1.0));
    }

    #[test]
    fn springs_start_where_they_are_told_and_settle_on_target() {
        for s in [Spring::MODAL_OPEN, Spring::MODAL_CLOSE, Spring::SLIDE, Spring::FADE] {
            let (x, v) = s.solve(-1.0, 3.0, 0.0);
            assert!((x + 1.0).abs() < 1e-5 && (v - 3.0).abs() < 1e-4, "{s:?}: {x} {v}");
            assert_eq!(s.progress(0.0), (0.0, false));
            assert_eq!(s.progress(LONGEST), (1.0, true));
        }
        // The modal opens just past its size; it closes without bouncing.
        let peak = (1..60).map(|i| Spring::MODAL_OPEN.progress(i as f32 / 120.0).0).fold(0.0, f32::max);
        assert!(peak > 1.01 && peak < 1.1, "{peak}");
        assert!((1..120).all(|i| Spring::MODAL_CLOSE.solve(1.0, 0.0, i as f32 / 120.0).0 >= 0.0));
        // Settled in about a quarter of a second, not a whole one.
        assert!(Spring::MODAL_OPEN.progress(0.35).1 && Spring::MODAL_CLOSE.solve(1.0, 0.0, 0.35).0 < SETTLE);
    }

    #[test]
    fn fitted_springs_match_the_recording() {
        // Phoenix's slides: 95 % there after 0.1 s; its message fade after 0.2 s.
        assert!((Spring::SLIDE.progress(0.1).0 - 0.95).abs() < 0.01);
        assert!((Spring::FADE.progress(0.2).0 - 0.95).abs() < 0.01);
        assert!((1..120).all(|i| Spring::SLIDE.progress(i as f32 / 240.0).0 <= 1.0));
    }

    #[test]
    fn a_spring_moves_the_same_at_any_frame_rate() {
        let s = Spring::MODAL_OPEN;
        let whole = s.solve(-1.0, 0.0, 0.1);
        let (x, v) = s.solve(-1.0, 0.0, 0.04);
        let halves = s.solve(x, v, 0.06);
        assert!((whole.0 - halves.0).abs() < 1e-4 && (whole.1 - halves.1).abs() < 1e-2, "{whole:?} {halves:?}");
    }

    #[test]
    fn a_modal_reopened_while_closing_turns_round_where_it_is() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let spec = Spec::of(Motion::Modal, Order::Foreground, Rect::from_center_size(screen.center(), egui::vec2(400.0, 300.0)), screen, false);
        // Closed halfway, then opened again: no jump back to nothing.
        let (x, v, _) = spec.sample(false, (1.0, 0.0), 0.05);
        assert!(x > 0.2 && x < 0.9 && v < 0.0, "{x} {v}");
        let (back, _, _) = spec.sample(true, (x, v), 0.0);
        assert!((back - x).abs() < 1e-5);
        assert!(spec.sample(true, (x, v), LONGEST).2);
    }
}
