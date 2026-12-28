//! Smooth caret motion (setting `smooth_caret`). Pure math, no egui state.
//!
//! The editor hides egui's own caret and paints one at [`CaretAnim::pos`], which chases the
//! real caret position. Design (see the editor module docs for the why):
//! - **Snappy, not gliding**: first-order exponential approach — the caret covers about half
//!   the distance in the first 60 Hz frame and is within a pixel after ~115 ms, so it never feels
//!   late (JetBrains' "Snappy" idea). A new target mid-flight starts from where the caret
//!   is drawn, so held arrow keys give one continuous motion.
//! - **Only explicit moves animate** (VS Code's `explicit` mode): the editor calls
//!   [`CaretAnim::snap`] when the text changed, the layout changed, the user is dragging,
//!   or the jump is longer than the view, and [`CaretAnim::retarget`] otherwise.
//! - Positions are in galley coordinates, so scrolling never animates anything.

use egui::{Pos2, Vec2};

/// Time constant of the approach: 95% of the way after 3τ = 75 ms.
pub const TAU_SECS: f32 = 0.025;
/// Closer than this (px) counts as arrived.
const SETTLE_PX: f32 = 0.5;

#[derive(Debug, Clone, Default)]
pub struct CaretAnim {
    pos: Option<Pos2>,
    target: Pos2,
    /// Input time of the previous step.
    last_time: Option<f64>,
    /// Input time the caret last moved or the text changed (restarts the blink).
    pub last_move: f64,
}

impl CaretAnim {
    /// Where to draw the caret (galley coordinates), if it has ever been placed.
    pub fn pos(&self) -> Option<Pos2> {
        self.pos
    }

    pub fn target(&self) -> Pos2 {
        self.target
    }

    pub fn is_moving(&self) -> bool {
        self.pos.is_some_and(|p| p != self.target)
    }

    /// Jump straight to `p`.
    pub fn snap(&mut self, p: Pos2, now: f64) {
        if self.pos != Some(p) || self.target != p {
            self.last_move = now;
        }
        self.pos = Some(p);
        self.target = p;
        self.last_time = Some(now);
    }

    /// Head for `p` from wherever the caret is drawn now.
    pub fn retarget(&mut self, p: Pos2, now: f64) {
        match self.pos {
            None => self.snap(p, now),
            Some(_) => {
                if p != self.target {
                    self.target = p;
                    self.last_move = now;
                }
            }
        }
    }

    /// Advance to input time `now`. Returns true while still moving (request a repaint).
    pub fn step(&mut self, now: f64) -> bool {
        // Exact solution of the approach, so any dt is stable: a stalled frame just arrives.
        let dt = self.last_time.map_or(0.0, |t| ((now - t) as f32).max(0.0));
        self.last_time = Some(now);
        let Some(p) = self.pos else { return false };
        let d: Vec2 = self.target - p;
        let left = d * (-dt / TAU_SECS).exp();
        if left.length() < SETTLE_PX {
            self.pos = Some(self.target);
            false
        } else {
            self.pos = Some(self.target - left);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    fn run(a: &mut CaretAnim, from: f64, frames: usize, dt: f64) -> f64 {
        let mut t = from;
        for _ in 0..frames {
            t += dt;
            a.step(t);
        }
        t
    }

    #[test]
    fn first_placement_snaps() {
        let mut a = CaretAnim::default();
        a.retarget(pos2(40.0, 0.0), 1.0);
        assert_eq!(a.pos(), Some(pos2(40.0, 0.0)));
        assert!(!a.is_moving());
    }

    #[test]
    fn glides_snappily_and_settles_in_about_130ms() {
        let mut a = CaretAnim::default();
        a.snap(pos2(0.0, 0.0), 0.0);
        a.retarget(pos2(100.0, 0.0), 0.0);
        let t = run(&mut a, 0.0, 1, 1.0 / 60.0);
        let x = a.pos().map_or(0.0, |p| p.x);
        assert!(x > 40.0 && x < 60.0, "first 60 Hz frame covers about half: {x}");
        let t = run(&mut a, t, 6, 1.0 / 60.0); // ~117 ms
        assert!(
            a.pos().is_some_and(|p| 100.0 - p.x < 1.0),
            "within a pixel: {:?}",
            a.pos()
        );
        run(&mut a, t, 1, 1.0 / 60.0); // ~133 ms
        assert_eq!(a.pos(), Some(pos2(100.0, 0.0)));
        assert!(!a.is_moving());
    }

    #[test]
    fn retarget_mid_flight_continues_from_the_drawn_position() {
        let mut a = CaretAnim::default();
        a.snap(pos2(0.0, 0.0), 0.0);
        a.retarget(pos2(100.0, 0.0), 0.0);
        let t = run(&mut a, 0.0, 1, 1.0 / 60.0);
        let mid = a.pos().map_or(0.0, |p| p.x);
        a.retarget(pos2(200.0, 0.0), t);
        assert_eq!(a.pos().map(|p| p.x), Some(mid), "no jump on retarget");
        run(&mut a, t, 1, 1.0 / 60.0);
        assert!(a.pos().is_some_and(|p| p.x > mid && p.x < 200.0));
    }

    #[test]
    fn a_stalled_frame_arrives_without_overshoot() {
        let mut a = CaretAnim::default();
        a.snap(pos2(0.0, 0.0), 0.0);
        a.retarget(pos2(0.0, 300.0), 0.0);
        a.step(5.0);
        assert_eq!(a.pos(), Some(pos2(0.0, 300.0)));
    }

    #[test]
    fn moves_restart_the_blink_clock() {
        let mut a = CaretAnim::default();
        a.snap(pos2(0.0, 0.0), 1.0);
        a.retarget(pos2(8.0, 0.0), 2.5);
        assert_eq!(a.last_move, 2.5);
        a.retarget(pos2(8.0, 0.0), 3.0); // same target: not a move
        assert_eq!(a.last_move, 2.5);
    }
}
