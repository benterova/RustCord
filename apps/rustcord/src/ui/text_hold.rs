//! A finger that rests on the message box and is lifted there opens the box's
//! menu (Paste, Cut, Copy). egui knows a long touch only after 0.8 s; a tablet
//! desktop shows its text magnifier sooner, and people lift the finger when
//! they see it. A finger that moves on is not a hold: it selects or scrolls,
//! or the desktop moves the caret with it (and cancels the touch).

use eframe::egui::{self, Event, Pos2, TouchId, TouchPhase};

/// Longer than a tap, and no later than a desktop's magnifier.
const HOLD: f64 = 0.45;
/// A resting fingertip wanders a few points.
const WANDER: f32 = 14.0;

pub struct Hold {
    id: TouchId,
    since: f64,
    pub at: Pos2,
    /// What was selected before the touch put the caret there.
    pub selection: Option<egui::text::CCursorRange>,
}

/// Follow this frame's touches. `on_box`: a press in this frame is on the box.
/// Gives the hold when its finger is lifted.
pub fn step(hold: &mut Option<Hold>, events: &[Event], now: f64, on_box: bool, selection: Option<egui::text::CCursorRange>) -> Option<Hold> {
    for e in events {
        let Event::Touch { id, phase, pos, .. } = e else { continue };
        match phase {
            // A second finger: no hold.
            TouchPhase::Start if hold.is_some() => *hold = None,
            TouchPhase::Start if on_box => *hold = Some(Hold { id: *id, since: now, at: *pos, selection }),
            TouchPhase::Start => {}
            TouchPhase::Move | TouchPhase::End | TouchPhase::Cancel => {
                let Some(h) = hold.take_if(|h| h.id == *id) else { continue };
                if *phase == TouchPhase::Cancel || h.at.distance(*pos) > WANDER {
                    continue;
                }
                if *phase == TouchPhase::Move {
                    *hold = Some(h);
                } else if now - h.since >= HOLD {
                    return Some(h);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(id: u64, phase: TouchPhase, x: f32) -> Event {
        Event::Touch { device_id: egui::TouchDeviceId(0), id: TouchId(id), phase, pos: Pos2::new(x, 10.0), force: None }
    }

    /// Runs (time, event) steps, each its own frame; whether a hold came out.
    fn run(steps: &[(f64, Event)], on_box: bool) -> bool {
        let mut hold = None;
        steps.iter().any(|(t, e)| step(&mut hold, std::slice::from_ref(e), *t, on_box, None).is_some())
    }

    #[test]
    fn a_finger_resting_on_the_box_is_a_hold_when_lifted() {
        use TouchPhase::{Cancel, End, Move, Start};
        let held = [(0.0, touch(1, Start, 50.0)), (0.3, touch(1, Move, 58.0)), (0.6, touch(1, End, 58.0))];
        assert!(run(&held, true), "a fingertip is never quite still");
        assert!(!run(&held, false), "it went down beside the box");
        assert!(!run(&held[..2], true), "not while it rests");
        assert!(!run(&[(0.0, touch(1, Start, 50.0)), (0.2, touch(1, End, 50.0))], true), "a tap");
        assert!(!run(&[(0.0, touch(1, Start, 50.0)), (0.3, touch(1, Move, 90.0)), (0.6, touch(1, Move, 50.0)), (0.7, touch(1, End, 50.0))], true), "a drag, even back to its start");
        assert!(!run(&[(0.0, touch(1, Start, 50.0)), (0.6, touch(1, Cancel, 50.0))], true), "the desktop took the finger");
        assert!(!run(&[(0.0, touch(1, Start, 50.0)), (0.2, touch(2, Start, 80.0)), (0.6, touch(1, End, 50.0))], true), "two fingers");
    }

    #[test]
    fn a_hold_knows_what_was_selected_before_it() {
        let range = egui::text::CCursorRange::two(egui::text::CCursor::new(1), egui::text::CCursor::new(4));
        let mut hold = None;
        assert!(step(&mut hold, &[touch(1, TouchPhase::Start, 5.0)], 0.0, true, Some(range)).is_none());
        let h = step(&mut hold, &[touch(1, TouchPhase::End, 5.0)], 0.5, true, None).expect("held");
        assert_eq!(h.selection, Some(range));
        assert!(hold.is_none());
    }
}
