//! Press and hold on the host's big Ready button .
//! A quick tap toggles ready; holding for [`FORCE_SECS`]
//! starts the match now with every seated player, ready or not. A release in
//! between does nothing, and a hold never also toggles ready.

use egui::{Color32, Pos2, Stroke};

/// A release before this is a tap.
pub const TAP_MAX_SECS: f32 = 0.35;
/// Held this long, the start is forced.
pub const FORCE_SECS: f32 = 1.0;
/// The ring shows once the press has lasted this long (a plain tap stays plain).
const RING_AFTER_SECS: f32 = 0.12;

/// What the gesture decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldOut {
    /// Released within [`TAP_MAX_SECS`]: toggle ready.
    Tap,
    /// Held for [`FORCE_SECS`]: start now. Fires once per press, while still held.
    Force,
}

/// One button's press state, stepped once per frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hold {
    held: f32,
    down: bool,
    fired: bool,
    /// The press slid off the button: it is neither a tap nor a hold any more.
    dead: bool,
}

impl Hold {
    /// Advance by `dt` with the button `down` (or not) this frame, the pointer on it.
    pub fn step(&mut self, down: bool, dt: f32) -> Option<HoldOut> {
        self.step_over(down, true, dt)
    }

    /// Like [`Self::step`], with whether the pointer is still over the button. A press that
    /// slides off it is called off: its release is not a tap, and it never forces.
    pub fn step_over(&mut self, down: bool, over: bool, dt: f32) -> Option<HoldOut> {
        if down {
            self.down = true;
            if !over {
                self.dead = true;
            }
            if self.dead {
                return None;
            }
            self.held += dt.max(0.0);
            if !self.fired && self.held >= FORCE_SECS {
                self.fired = true;
                return Some(HoldOut::Force);
            }
            return None;
        }
        if !self.down {
            return None;
        }
        let out = (!self.fired && !self.dead && self.held < TAP_MAX_SECS).then_some(HoldOut::Tap);
        *self = Hold::default();
        out
    }

    /// Whether the button behind `resp` is held down this frame. egui stops calling a press on a
    /// click-only widget "down" once it outlasts `max_click_duration` (0.8 s), short of
    /// [`FORCE_SECS`], so a press this gesture saw start stays down while the primary button does
    /// and the pointer is still on the button. A pointer that is gone ends it (a lift lost while
    /// the graphics were down must not start the match on its own).
    pub fn down_on(&self, resp: &egui::Response) -> bool {
        resp.is_pointer_button_down_on()
            || (self.down
                && resp.ctx.input(|i| i.pointer.primary_down() && i.pointer.latest_pos().is_some_and(|p| resp.rect.contains(p))))
    }

    /// Forget a press in progress, with no output: the button was disabled or not drawn (a sheet
    /// or modal opened over it), so its release must not count as a tap.
    pub fn cancel(&mut self) {
        *self = Hold::default();
    }

    /// How far the ring is filled, 0..1 (0 until the press has lasted a moment).
    pub fn progress(&self) -> f32 {
        if !self.down || self.dead || self.held < RING_AFTER_SECS {
            return 0.0;
        }
        (self.held / FORCE_SECS).min(1.0)
    }
}

/// Points along the outline of `rect` (corner radius `r`), starting at the top
/// middle and running clockwise, up to the fraction `frac` of its length.
pub fn ring_points(rect: egui::Rect, r: f32, frac: f32) -> Vec<Pos2> {
    let r = r.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let (l, t, rt, b) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
    let mut pts = vec![Pos2::new(rect.center().x, t), Pos2::new(rt - r, t)];
    let arc = |pts: &mut Vec<Pos2>, c: Pos2, a0: f32| {
        for i in 1..=6 {
            let a = a0 + std::f32::consts::FRAC_PI_2 * i as f32 / 6.0;
            pts.push(c + egui::vec2(a.cos(), a.sin()) * r);
        }
    };
    arc(
        &mut pts,
        Pos2::new(rt - r, t + r),
        -std::f32::consts::FRAC_PI_2,
    );
    pts.push(Pos2::new(rt, b - r));
    arc(&mut pts, Pos2::new(rt - r, b - r), 0.0);
    pts.push(Pos2::new(l + r, b));
    arc(
        &mut pts,
        Pos2::new(l + r, b - r),
        std::f32::consts::FRAC_PI_2,
    );
    pts.push(Pos2::new(l, t + r));
    arc(&mut pts, Pos2::new(l + r, t + r), std::f32::consts::PI);
    pts.push(Pos2::new(rect.center().x, t));
    let total: f32 = pts.windows(2).map(|w| w[0].distance(w[1])).sum();
    let want = total * frac.clamp(0.0, 1.0);
    let mut out = vec![pts[0]];
    let mut done = 0.0;
    for w in pts.windows(2) {
        let seg = w[0].distance(w[1]);
        if done + seg >= want {
            let k = if seg > 0.0 { (want - done) / seg } else { 0.0 };
            out.push(w[0] + (w[1] - w[0]) * k);
            return out;
        }
        out.push(w[1]);
        done += seg;
    }
    out
}

/// The filling ring around a button `rect` while it is held.
pub fn paint_ring(p: &egui::Painter, rect: egui::Rect, progress: f32, color: Color32) {
    if progress <= 0.0 {
        return;
    }
    let outer = rect.expand(5.0);
    p.add(egui::Shape::line(
        ring_points(outer, 19.0, progress),
        Stroke::new(3.5_f32, color),
    ));
}

/// "Waiting for Ann, Bob +1 · hold to start now": the names of the seated players who are not
/// ready (two at most, then "+N"). `None` when everyone is ready.
pub fn waiting_line(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let shown = names.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
    let more = if names.len() > 2 {
        format!(" +{}", names.len() - 2)
    } else {
        String::new()
    };
    Some(format!(
        "Waiting for {shown}{more} \u{b7} hold to start now"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Press for `secs` in 16 ms frames, then release; everything the gesture said.
    fn press(h: &mut Hold, secs: f32) -> Vec<HoldOut> {
        let mut out = Vec::new();
        let mut t = 0.0;
        while t < secs {
            out.extend(h.step(true, 0.016));
            t += 0.016;
        }
        out.extend(h.step(false, 0.016));
        out
    }

    #[test]
    fn a_tap_toggles_and_nothing_else() {
        let mut h = Hold::default();
        assert_eq!(press(&mut h, 0.1), vec![HoldOut::Tap]);
        assert_eq!(press(&mut h, 0.3), vec![HoldOut::Tap]);
    }

    #[test]
    fn a_half_second_hold_does_nothing() {
        let mut h = Hold::default();
        assert_eq!(press(&mut h, 0.5), vec![]);
        assert_eq!(press(&mut h, 0.9), vec![]);
        assert_eq!(
            press(&mut h, 0.4),
            vec![],
            "just past a tap is still nothing"
        );
    }

    #[test]
    fn a_full_second_forces_once_and_never_also_toggles() {
        let mut h = Hold::default();
        assert_eq!(press(&mut h, 1.0), vec![HoldOut::Force]);
        // Held far longer: still one force, and the release is not a tap.
        assert_eq!(press(&mut h, 3.0), vec![HoldOut::Force]);
        // The next press starts over.
        assert_eq!(press(&mut h, 0.1), vec![HoldOut::Tap]);
    }

    #[test]
    fn a_press_that_slides_off_the_button_is_not_a_tap_and_never_forces() {
        let mut h = Hold::default();
        assert_eq!(h.step_over(true, true, 0.05), None);
        assert_eq!(h.step_over(true, false, 0.05), None, "left the button");
        assert_eq!(h.step_over(true, true, 0.05), None, "coming back does not revive it");
        assert_eq!(h.step_over(false, true, 0.016), None, "the release is nothing");
        // A long slid-off press never forces either.
        let mut out = Vec::new();
        out.extend(h.step_over(true, false, 0.0));
        for _ in 0..100 {
            out.extend(h.step_over(true, false, 0.016));
        }
        out.extend(h.step_over(false, false, 0.016));
        assert_eq!(out, vec![]);
        assert_eq!(h.progress(), 0.0);
        // The next press is a fresh one.
        assert_eq!(h.step_over(true, true, 0.05), None);
        assert_eq!(h.step_over(false, true, 0.016), Some(HoldOut::Tap));
    }

    /// A finger held on a real egui button for `secs` (60 fps), then lifted: everything the
    /// gesture said, and the ring's fill at the last held frame.
    fn finger(secs: f64) -> (Vec<HoldOut>, f32) {
        finger_gone_at(secs, None)
    }

    /// [`finger`], with the pointer reported gone (no lift) `gone` seconds into the press.
    fn finger_gone_at(secs: f64, gone: Option<f64>) -> (Vec<HoldOut>, f32) {
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(Pos2::new(100.0, 100.0), egui::vec2(200.0, 60.0));
        let at = rect.center();
        let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let (mut h, mut out, mut ring) = (Hold::default(), Vec::new(), 0.0);
        // egui hit-tests against the last frame's widgets: two idle frames lay the button out first.
        let lead = 2;
        let frames = lead + (secs * 60.0) as usize;
        for f in 0..frames + 2 {
            let gone_f = gone.map(|g| lead + (g * 60.0) as usize);
            if gone_f.is_some_and(|g| f >= g) {
                let events = if gone_f == Some(f) { vec![egui::Event::PointerGone] } else { vec![] };
                let raw = egui::RawInput { screen_rect: Some(screen), time: Some(f as f64 / 60.0), events, ..Default::default() };
                let _ = ctx.run_ui(raw, |ui| {
                    let resp = ui.interact(rect, ui.id().with("start"), egui::Sense::click());
                    out.extend(h.step(h.down_on(&resp), 1.0 / 60.0));
                });
                continue;
            }
            let mut events = vec![egui::Event::PointerMoved(at)];
            let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            if f == lead {
                events.push(button(true));
            } else if f == frames {
                events.push(button(false));
            }
            let raw = egui::RawInput { screen_rect: Some(screen), time: Some(f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(raw, |ui| {
                let resp = ui.interact(rect, ui.id().with("start"), egui::Sense::click());
                out.extend(h.step(h.down_on(&resp), 1.0 / 60.0));
                if (lead..frames).contains(&f) {
                    ring = h.progress();
                }
            });
        }
        (out, ring)
    }

    #[test]
    fn a_real_finger_held_past_egui_s_click_limit_still_forces() {
        let (out, ring) = finger(1.3);
        assert_eq!(out, vec![HoldOut::Force], "a 1.3 s hold starts the match");
        assert_eq!(ring, 1.0, "the ring filled, not reset at 0.8 s");
        assert_eq!(finger(0.1).0, vec![HoldOut::Tap], "a quick tap still toggles ready");
        assert_eq!(finger(0.6).0, vec![], "a half hold does nothing");
    }

    #[test]
    fn a_held_press_whose_pointer_goes_never_forces() {
        let (out, _) = finger_gone_at(2.0, Some(0.9));
        assert_eq!(out, vec![], "the lift was lost: nobody is touching the button");
    }

    #[test]
    fn a_cancelled_press_is_nothing_when_it_ends_even_if_short() {
        let mut h = Hold::default();
        h.step(true, 0.05);
        h.cancel();
        assert_eq!(h.step(false, 0.016), None, "a press left behind a sheet does not toggle Ready later");
        assert_eq!(h.progress(), 0.0);
    }

    #[test]
    fn the_ring_fills_over_the_hold() {
        let mut h = Hold::default();
        assert_eq!(h.progress(), 0.0);
        h.step(true, 0.05);
        assert_eq!(h.progress(), 0.0, "a tap shows no ring");
        h.step(true, 0.45);
        assert!((h.progress() - 0.5).abs() < 0.01);
        h.step(true, 0.5);
        assert_eq!(h.progress(), 1.0);
        h.step(false, 0.016);
        assert_eq!(h.progress(), 0.0);
        let r = egui::Rect::from_min_size(Pos2::new(10.0, 10.0), egui::vec2(200.0, 60.0));
        let half = ring_points(r, 14.0, 0.5);
        let full = ring_points(r, 14.0, 1.0);
        assert!(half.len() < full.len());
        assert!(
            full.first().unwrap().distance(*full.last().unwrap()) < 0.01,
            "a full ring closes"
        );
    }

    #[test]
    fn the_waiting_line_names_two_then_counts() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(waiting_line(&[]), None);
        assert_eq!(
            waiting_line(&n(&["Ann"])).unwrap(),
            "Waiting for Ann \u{b7} hold to start now"
        );
        assert_eq!(
            waiting_line(&n(&["Ann", "Bob"])).unwrap(),
            "Waiting for Ann, Bob \u{b7} hold to start now"
        );
        assert_eq!(
            waiting_line(&n(&["Ann", "Bob", "Cy", "Di"])).unwrap(),
            "Waiting for Ann, Bob +2 \u{b7} hold to start now"
        );
    }
}
