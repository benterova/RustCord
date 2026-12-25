//! Motion inside the window, where one thing takes another's place: the chat
//! and the channel list on switching, rows that make room for others or close
//! up behind them, and the pill beside the open server.
//!
//! Nothing is laid out for it. What a part of the window has painted this
//! frame is moved, clipped and faded where it is, so the first frame after a
//! click already holds the new content, which takes the pointer at once. All
//! of it follows [`motion::enabled`], and frames are only asked for while
//! something moves.

use super::motion::{self, Spring};
use eframe::egui::{self, epaint::ClippedShape, layers::ShapeIdx, Id, LayerId, Rect, Shape, Ui, Vec2};
use std::collections::HashMap;
use std::sync::Arc;

/// Rows with more shapes than this aren't kept to fade out: they just go.
const MAX_KEPT: usize = 2000;

/// How strong new content is in its first frame. What it replaced is gone by
/// then, so from nothing the part would blink empty.
const ARRIVES_AT: f32 = 0.4;

/// `shape` at `alpha` of its strength. (Text by its own opacity: recolouring
/// it would copy its letters every frame.)
fn dim(shape: &mut Shape, alpha: f32) {
    match shape {
        Shape::Vec(shapes) => shapes.iter_mut().for_each(|s| dim(s, alpha)),
        Shape::Text(text) => text.opacity_factor *= alpha,
        other => motion::fade(other, alpha),
    }
}

/// Move `c` by `by` within `view`, the part of the window it is painted in. A
/// clip of its own (a name cut off before a badge) moves along; `view`'s stays.
fn shift(c: &mut ClippedShape, by: Vec2, view: Rect) {
    c.shape.translate(by);
    let (mut clip, was) = (c.clip_rect.translate(by), c.clip_rect);
    if was.left() <= view.left() {
        clip.min.x = view.left();
    }
    if was.top() <= view.top() {
        clip.min.y = view.top();
    }
    if was.right() >= view.right() {
        clip.max.x = view.right();
    }
    if was.bottom() >= view.bottom() {
        clip.max.y = view.bottom();
    }
    c.clip_rect = clip.intersect(view);
}

/// How many shapes `layer` holds so far: what is painted from here on starts there.
fn painted(ctx: &egui::Context, layer: LayerId) -> usize {
    ctx.graphics(|g| g.get(layer).map_or(0, |list| list.next_idx().0))
}

/// Where what `ui` paints next begins, for [`arrive`] and [`dim_painted`].
pub fn begin(ui: &Ui) -> usize {
    painted(ui.ctx(), ui.layer_id())
}

/// Fade what `ui`'s layer holds from shape `first` up to `end`.
pub fn dim_painted(ui: &Ui, first: usize, end: usize, alpha: f32) {
    if alpha < 1.0 {
        ui.ctx().graphics_mut(|g| {
            let list = g.entry(ui.layer_id());
            (first..end).for_each(|i| list.mutate_shape(ShapeIdx(i), |c| dim(&mut c.shape, alpha)));
        });
    }
}

/// What a part of the window shows (`key`), and since when if it just changed.
#[derive(Clone, Copy)]
struct Shown {
    key: u64,
    since: Option<f64>,
}

/// Everything `ui` painted since `first` is one part of the window, showing
/// `key`. When that changes, the new content fades in, coming `from` a little
/// to the side, inside the part's own edges. The first content just shows.
pub fn arrive(ui: &Ui, first: usize, id: Id, key: u64, from: Vec2) {
    let ctx = ui.ctx();
    let shown = ctx.data(|d| d.get_temp::<Shown>(id));
    if !motion::enabled() {
        if shown.is_none_or(|s| s.key != key || s.since.is_some()) {
            ctx.data_mut(|d| d.insert_temp(id, Shown { key, since: None }));
        }
        return;
    }
    let now = motion::clock(ctx);
    let mut state = shown.unwrap_or(Shown { key, since: None });
    if state.key != key {
        state = Shown { key, since: Some(now) };
    }
    if let Some(since) = state.since {
        let (p, done) = Spring::SWITCH.progress((now - since) as f32);
        if done {
            state.since = None;
        } else {
            let (end, view) = (begin(ui), ui.clip_rect());
            ctx.graphics_mut(|g| {
                let list = g.entry(ui.layer_id());
                for i in first..end {
                    list.mutate_shape(ShapeIdx(i), |c| {
                        dim(&mut c.shape, ARRIVES_AT + (1.0 - ARRIVES_AT) * p);
                        if from != Vec2::ZERO {
                            shift(c, from * (1.0 - p), view);
                        }
                    });
                }
            });
            ctx.request_repaint();
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
}

/// `h`, on its way there from what it was: the height of a selection pill.
pub fn pill(ctx: &egui::Context, id: Id, h: f32) -> f32 {
    let last_id = id.with("pill");
    let last = ctx.data(|d| d.get_temp::<f32>(last_id));
    if last != Some(h) {
        ctx.data_mut(|d| d.insert_temp(last_id, h));
        if let Some(last) = last {
            motion::glide_to(ctx, last_id, last, h, Spring::SLIDE);
        }
    }
    motion::glide_at(ctx, last_id).unwrap_or(h)
}

/// One row as painted this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mark {
    key: u64,
    top: f32,
    /// Its first shape; it ends where the next row begins.
    first: usize,
}

/// Rows on their way to new places.
#[derive(Clone)]
struct Making {
    since: f64,
    /// Where each row was drawn as the list changed.
    was: HashMap<u64, f32>,
    /// What each row looked like then, for those that go.
    shapes: Vec<(u64, Vec<ClippedShape>)>,
}

/// A list's rows as last drawn: (pass, each row's key and place).
type Last = (u64, Arc<Vec<(u64, f32)>>);

/// The rows of a list, in order, as they're painted. When rows come or go,
/// the others slide to their new places, the new ones are uncovered between
/// them, and the ones that went are covered up.
pub struct Rows {
    id: Id,
    layer: LayerId,
    /// The part of the window the list shows in.
    view: Rect,
    marks: Vec<Mark>,
}

/// Where each row is drawn, `p` of the way: its place, whether it is new, and
/// the lower edge it shows down to (the next row that was there before).
fn places(marks: &[Mark], bottom: f32, was: &HashMap<u64, f32>, p: f32) -> Vec<(f32, bool, f32)> {
    let mut out: Vec<(f32, bool, f32)> = marks
        .iter()
        .map(|m| match was.get(&m.key) {
            Some(was) => (m.top + (was - m.top) * (1.0 - p), false, f32::INFINITY),
            None => (m.top, true, f32::INFINITY),
        })
        .collect();
    // New rows at the end are uncovered from the last old one down.
    let start = out.iter().rev().find(|(_, new, _)| !new).map_or(marks.first().map_or(bottom, |m| m.top), |(top, ..)| *top);
    let mut edge = start + (bottom - start) * p;
    let mut new_below = false;
    for row in out.iter_mut().rev() {
        if row.1 || new_below {
            row.2 = edge;
        }
        new_below = row.1;
        if !row.1 {
            edge = row.0;
        }
    }
    out
}

impl Rows {
    pub fn begin(ui: &Ui, id: Id) -> Self {
        Self { id, layer: ui.layer_id(), view: ui.clip_rect(), marks: Vec::new() }
    }

    /// The row `key` is painted from here on.
    pub fn mark(&mut self, ui: &Ui, key: u64) {
        self.marks.push(Mark { key, top: ui.cursor().top(), first: painted(ui.ctx(), self.layer) });
    }

    /// After the last row. `turns`: a click just now makes rows come or go
    /// from the next frame on. Otherwise only a changed order moves them.
    pub fn end(self, ui: &Ui, turns: bool) {
        let ctx = ui.ctx();
        let (making_id, last_id) = (self.id.with("making"), self.id.with("last"));
        if !motion::enabled() {
            ctx.data_mut(|d| {
                d.remove::<Arc<Making>>(making_id);
                d.remove::<Last>(last_id);
            });
            return;
        }
        let (now, pass) = (motion::clock(ctx), ctx.cumulative_pass_nr());
        let end = painted(ctx, self.layer);
        let bottom = ui.cursor().top();
        let mut making = ctx.data(|d| d.get_temp::<Arc<Making>>(making_id));
        let last = ctx.data(|d| d.get_temp::<Last>(last_id)).filter(|(at, _)| pass <= at + 2);
        if last.is_none() {
            // Not on screen just now: nobody saw the rows where they were.
            making = None;
        }
        if let (None, Some((_, rows))) = (&making, &last) {
            if !rows.iter().map(|r| r.0).eq(self.marks.iter().map(|m| m.key)) {
                making = Some(Arc::new(Making { since: now, was: rows.iter().copied().collect(), shapes: Vec::new() }));
            }
        }
        let mut drawn: Vec<(u64, f32)> = self.marks.iter().map(|m| (m.key, m.top)).collect();
        if let Some(m) = making.take() {
            let (p, done) = Spring::SWITCH.progress((now - m.since) as f32);
            if !done {
                let places = places(&self.marks, bottom, &m.was, p);
                self.paint(ctx, end, &m, &places, p);
                for (d, place) in drawn.iter_mut().zip(&places) {
                    d.1 = place.0;
                }
                making = Some(m);
                ctx.request_repaint();
            }
        }
        if turns {
            let was = drawn.iter().copied().collect();
            let shapes = if end - self.marks.first().map_or(end, |m| m.first) <= MAX_KEPT { self.copies(ctx, end) } else { Vec::new() };
            making = Some(Arc::new(Making { since: now, was, shapes }));
            ctx.request_repaint();
        }
        ctx.data_mut(|d| {
            match making {
                Some(m) => d.insert_temp(making_id, m),
                None => d.remove::<Arc<Making>>(making_id),
            }
            d.insert_temp::<Last>(last_id, (pass, Arc::new(drawn)));
        });
    }

    fn copies(&self, ctx: &egui::Context, end: usize) -> Vec<(u64, Vec<ClippedShape>)> {
        ctx.graphics(|g| {
            let Some(list) = g.get(self.layer) else { return Vec::new() };
            let ends = self.marks.iter().skip(1).map(|m| m.first).chain([end]);
            let row = |(m, to): (&Mark, usize)| {
                let shapes = list.all_entries().skip(m.first).take(to - m.first);
                (m.key, shapes.filter(|c| !matches!(c.shape, Shape::Noop | Shape::Callback(_)) && c.clip_rect.is_positive()).cloned().collect())
            };
            self.marks.iter().zip(ends).map(row).collect()
        })
    }

    fn paint(&self, ctx: &egui::Context, end: usize, making: &Making, places: &[(f32, bool, f32)], p: f32) {
        let textures = ctx.tex_manager();
        let textures = textures.read();
        ctx.graphics_mut(|g| {
            let list = g.entry(self.layer);
            for (i, (mark, (top, new, edge))) in self.marks.iter().zip(places).enumerate() {
                let to = self.marks.get(i + 1).map_or(end, |next| next.first);
                for shape in mark.first..to {
                    list.mutate_shape(ShapeIdx(shape), |c| {
                        if *new {
                            dim(&mut c.shape, p);
                        } else {
                            shift(c, egui::vec2(0.0, top - mark.top), self.view);
                        }
                        c.clip_rect.max.y = c.clip_rect.max.y.min(*edge);
                    });
                }
            }
            for (key, shapes) in &making.shapes {
                if self.marks.iter().any(|m| m.key == *key) {
                    continue;
                }
                let Some(was) = making.was.get(key) else { continue };
                // Covered up by the first row that was below it.
                let edge = self
                    .marks
                    .iter()
                    .zip(places)
                    .filter(|(m, _)| making.was.get(&m.key).is_some_and(|w| w > was))
                    .map(|(_, place)| place.0)
                    .fold(f32::INFINITY, f32::min);
                for c in shapes {
                    let texture = c.shape.texture_id();
                    if matches!(texture, egui::TextureId::Managed(_)) && textures.meta(texture).is_none() {
                        continue;
                    }
                    let mut shape = c.shape.clone();
                    dim(&mut shape, 1.0 - p);
                    let clip = Rect::from_min_max(c.clip_rect.min, egui::pos2(c.clip_rect.max.x, c.clip_rect.max.y.min(edge)));
                    if clip.is_positive() {
                        list.add(clip, shape);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2, Color32, Sense};

    /// Draws `rows` (20 points each) at `time`; returns each row's square
    /// (its place, the part that shows, its strength), and whether another
    /// frame was asked for.
    fn frame(ctx: &egui::Context, time: f64, rows: &[u64], turns: bool) -> (Vec<(Rect, Rect, u8)>, bool) {
        let input = egui::RawInput { time: Some(time), screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 400.0))), ..Default::default() };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut list = Rows::begin(ui, Id::new("rows"));
                for key in rows {
                    list.mark(ui, *key);
                    let (r, _) = ui.allocate_exact_size(vec2(50.0, 20.0), Sense::hover());
                    // (Cut off to its row, as names are.)
                    ui.painter().with_clip_rect(r).rect_filled(r, 0.0, Color32::WHITE);
                }
                list.end(ui, turns);
            });
        });
        let shapes = out.shapes.iter().filter_map(|c| match &c.shape {
            Shape::Rect(r) if r.rect.width() == 50.0 => Some((r.rect, r.rect.intersect(c.clip_rect), r.fill.a())),
            _ => None,
        });
        let more = out.viewport_output.values().any(|v| v.repaint_delay.is_zero());
        (shapes.collect(), more)
    }

    fn rest(ctx: &egui::Context, time: &mut f64, rows: &[u64]) {
        for _ in 0..40 {
            *time += 1.0 / 60.0;
            frame(ctx, *time, rows, false);
        }
    }

    #[test]
    fn rows_make_room_and_the_list_rests() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        rest(&ctx, &mut time, &[1, 4]);
        assert!(!frame(&ctx, time, &[1, 4], false).1, "still at rest");
        assert!(frame(&ctx, time, &[1, 4], true).1);
        let mut last = 20.0;
        for step in 0..60 {
            time += 1.0 / 60.0;
            let (rows, more) = frame(&ctx, time, &[1, 2, 3, 4], false);
            let below = rows[3].0.top();
            assert!(below >= last - 0.01 && below <= 60.0, "step {step}: {below}");
            assert_eq!(rows[3].0, rows[3].1, "step {step}: its own clip goes with it");
            // A new row never shows over the one that makes room for it.
            assert!(rows[1].1.bottom().max(rows[2].1.bottom()) <= below + 0.01 || rows[2].1.height() <= 0.0, "step {step}");
            last = below;
            if !more {
                assert!(step < 20, "too long: {step}");
                assert_eq!((below, rows[1].2), (60.0, 255));
                return;
            }
        }
        panic!("never rests");
    }

    #[test]
    fn rows_that_go_fade_under_the_ones_that_close_up() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        rest(&ctx, &mut time, &[1, 2, 3]);
        frame(&ctx, time, &[1, 2, 3], true);
        time += 0.03;
        let (rows, _) = frame(&ctx, time, &[1, 3], false);
        assert_eq!(rows.len(), 3, "the row that went is still there");
        let (above, gone) = (rows[1].0.top(), rows[2]);
        assert!(above > 20.0 && above < 40.0, "{above}");
        assert!(gone.1.bottom() <= above + 0.01 && gone.2 < 255);
        // Turned round halfway: on from where it is.
        frame(&ctx, time, &[1, 3], true);
        time += 0.001;
        let (rows, _) = frame(&ctx, time, &[1, 2, 3], false);
        assert!((rows[2].0.top() - above).abs() < 2.0, "{} from {above}", rows[2].0.top());
        rest(&ctx, &mut time, &[1, 2, 3]);
        let (rows, more) = frame(&ctx, time, &[1, 2, 3], false);
        assert_eq!((rows.len(), rows[2].0.top(), more), (3, 40.0, false));
    }

    #[test]
    fn a_new_order_moves_the_rows_by_itself() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        rest(&ctx, &mut time, &[1, 2, 3]);
        time += 1.0 / 60.0;
        // The first frame of the new order still shows them where they were.
        let (rows, more) = frame(&ctx, time, &[3, 1, 2], false);
        assert!(more);
        assert_eq!(rows.iter().map(|r| r.0.top()).collect::<Vec<_>>(), [40.0, 0.0, 20.0]);
        rest(&ctx, &mut time, &[3, 1, 2]);
        assert_eq!(frame(&ctx, time, &[3, 1, 2], false).0[0].0.top(), 0.0);
    }

    #[test]
    fn content_that_changed_fades_in_once() {
        let ctx = egui::Context::default();
        let show = |time: f64, key: u64| {
            let out = ctx.run(egui::RawInput { time: Some(time), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let first = begin(ui);
                    ui.painter().rect_filled(Rect::from_min_size(pos2(50.0, 50.0), vec2(33.0, 33.0)), 0.0, Color32::WHITE);
                    arrive(ui, first, Id::new("part"), key, vec2(-12.0, 0.0));
                });
            });
            out.shapes
                .iter()
                .find_map(|c| match &c.shape {
                    Shape::Rect(r) if (r.rect.width() - 33.0).abs() < 0.01 => Some((r.rect.left(), r.fill.a())),
                    _ => None,
                })
                .expect("the square")
        };
        assert_eq!(show(0.0, 1), (50.0, 255), "the first content just shows");
        assert_eq!(show(5.0, 2), (38.0, 102), "whatever the time since the last frame");
        // One slow frame is one step, not the whole way.
        let (left, alpha) = show(5.5, 2);
        assert!(left > 38.0 && left < 50.0 && alpha > 102 && alpha < 255, "{left} {alpha}");
        for i in 1..40 {
            show(5.5 + f64::from(i) / 90.0, 2);
        }
        assert_eq!(show(7.0, 2), (50.0, 255));
    }
}
