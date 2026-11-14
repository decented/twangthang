//! A band moving into a ball must meet it, however fast the thumbs push: the collision
//! sweep runs in the band's frame, so a band rushing upfield cannot jump over a falling
//! ball within one sub-step, and a band pulling away never makes a phantom hit.
mod common;
use common::*;
use twang_core::*;

const SPEEDS: [f32; 5] = [0.5, 1.0, 2.0, 4.0, 8.0];
/// The default frame and a coarse one (four sub-steps per call).
const STEPS: [f32; 2] = [DT, 1.0 / 30.0];
const FALL: f32 = 0.9;

fn count<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> usize {
    ev.iter().filter(|e| f(e)).count()
}

/// Thumbs for a level band of `width` centred on x=0.5 with its ends at height `y`.
fn level(y: f32, width: f32) -> [Vec2; 2] {
    touches_for(Vec2::new(0.5 - width / 2.0, y), Vec2::new(0.5 + width / 2.0, y))
}

/// Thumbs pinched 0.2 apart (overcharge range) putting a min-width band at height `y`.
fn pinch(y: f32) -> [Vec2; 2] {
    let y = y - Tunables::default().band_lift;
    [Vec2::new(0.4, y), Vec2::new(0.6, y)]
}

/// Push a level band from `y0` up at `speed` to `y_top` and hold it there, with a
/// ball falling straight down at x=0.5 timed to meet the band at `y_meet`. `thumbs`
/// maps a band height to the touches. With `stop_on_contact` the band stops after
/// the step of the first contact. Returns every event, and after each step checks
/// the free balls never sit below the band line over the band.
fn push_up(
    sim: &mut FieldSim,
    thumbs: &dyn Fn(f32) -> [Vec2; 2],
    half: f32,
    speed: f32,
    dt: f32,
    secs: f32,
    stop_on_contact: bool,
) -> Vec<FieldEvent> {
    let r = Tunables::default().ball_radius;
    let (y0, y_meet, y_top) = (0.1, 0.3, 0.5);
    let start_y = y_meet + r + FALL * (y_meet - y0) / speed;
    // The band is up (at y0) before the ball arrives.
    sim.set_touches(&thumbs(y0));
    sim.step(DT);
    sim.spawn_ball_at(1, Vec2::new(0.5, start_y), Vec2::new(0.0, -FALL), None);
    let mut y = y0;
    let mut all = Vec::new();
    let mut moving = true;
    for _ in 0..(secs / dt).round() as usize {
        if moving {
            y = (y + speed * dt).min(y_top);
        }
        sim.set_touches(&thumbs(y));
        let ev = sim.step(dt);
        if stop_on_contact
            && ev.iter().any(|e| {
                matches!(e, FieldEvent::BandBounce { .. } | FieldEvent::Caught { .. } | FieldEvent::Split { .. })
            })
        {
            moving = false;
        }
        all.extend(ev);
        for b in sim.balls().iter().filter(|b| sim.band_view().held_ball != Some(b.id)) {
            assert!(
                !((0.5 - half..=0.5 + half).contains(&b.pos.x) && b.pos.y < y),
                "speed {speed} dt {dt}: ball {} at {:?} is below the band at y {y}",
                b.id,
                b.pos
            );
        }
    }
    all
}

#[test]
fn a_taut_band_pushed_up_fast_bounces_a_falling_ball() {
    let t = Tunables::default();
    let width = 0.4;
    for &dt in &STEPS {
        for &speed in &SPEEDS {
            let mut sim = duel_plain();
            let ev = push_up(&mut sim, &|y| level(y, width), width / 2.0, speed, dt, 1.0, false);
            let what = format!("speed {speed} dt {dt}");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })), 0, "{what}: conceded");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Caught { .. })), 0, "{what}: caught");
            let first = ev.iter().find(|e| matches!(e, FieldEvent::BandBounce { .. }));
            let Some(&FieldEvent::BandBounce { speed: out, speed_in, swing, .. }) = first else {
                panic!("{what}: no bounce");
            };
            // The swing transfer is as specified: the band's normal speed, scaled by
            // swing_factor, is added to the reflected speed; then gain, width share, cap.
            assert!(close(swing, speed, 1e-3), "{what}: swing {swing}");
            assert!(close(speed_in, FALL, 1e-3), "{what}: speed in {speed_in}");
            let want = ((FALL + t.swing_factor * speed) * t.bounce_gain * t.power_ref_width / width)
                .min(t.max_ball_speed)
                .max(t.min_ball_speed);
            assert!(close(out, want, 1e-3), "{what}: speed out {out}, want {want}");
            // Either still above the band heading upfield, or gone out of the top.
            match sim.ball(1) {
                Some(b) => assert!(b.pos.y > 0.5 && b.vel.y > 0.0, "{what}: ball {:?} {:?}", b.pos, b.vel),
                None => assert_eq!(
                    count(&ev, |e| matches!(e, FieldEvent::BallExited { via: Exit::Lane { .. }, .. })),
                    1,
                    "{what}: ball lost"
                ),
            }
        }
    }
}

#[test]
fn a_slack_band_pushed_up_fast_catches_a_falling_ball() {
    let width = 0.14;
    for &dt in &STEPS {
        for &speed in &SPEEDS {
            let mut sim = duel_plain();
            let ev = push_up(&mut sim, &|y| level(y, width), width / 2.0, speed, dt, 0.6, false);
            let what = format!("speed {speed} dt {dt}");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Caught { id: 1, .. })), 1, "{what}: not caught");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })), 0, "{what}: bounced");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })), 0, "{what}: conceded");
            assert_eq!(sim.band_view().held_ball, Some(1), "{what}");
        }
    }
}

#[test]
fn an_overcharged_band_pushed_up_fast_splits_a_falling_ball() {
    let t = Tunables::default();
    for &dt in &STEPS {
        for &speed in &SPEEDS {
            let mut sim = duel_plain();
            sim.set_touches(&pinch(0.1));
            run_secs(&mut sim, 0.5);
            assert_eq!(sim.band_state(), BandState::Overcharged);
            // The band keeps rising after the split: it carries the halves until they
            // separate, and never splits them again.
            let ev = push_up(&mut sim, &pinch, t.min_width / 2.0, speed, dt, 0.6, false);
            let what = format!("speed {speed} dt {dt}");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Split { .. })), 1, "{what}: splits");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })), 0, "{what}: bounced");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })), 0, "{what}: conceded");
            assert_eq!(sim.balls().len(), 2, "{what}");
            let band_y = sim.band_view().a.y;
            for b in sim.balls() {
                assert!(b.pos.y > band_y && b.vel.y > 0.0, "{what}: half {:?} {:?}", b.pos, b.vel);
            }
        }
    }
}

/// Ends of a 0.4-wide band centred at (0.5, 0.3), turned `ang` radians anticlockwise.
fn tilted(ang: f32) -> (Vec2, Vec2) {
    let c = Vec2::new(0.5, 0.3);
    let d = Vec2::new(ang.cos(), ang.sin()) * 0.2;
    (c - d, c + d)
}

#[test]
fn a_band_tilting_fast_into_a_falling_ball_bounces_it() {
    let r = Tunables::default().ball_radius;
    let (from, to) = (-40f32.to_radians(), 40f32.to_radians());
    let x = 0.64; // over the rising (right-hand) part of the band
    for &dt in &STEPS {
        // Speed of the rising end, units/s.
        for &end_speed in &[1.0f32, 2.0, 4.0, 8.0] {
            let omega = end_speed / 0.2;
            // Meet the band as it passes level (at y 0.3 under x).
            let start_y = 0.3 + r + FALL * (0.0 - from) / omega;
            let mut sim = duel_plain();
            let (a, b) = tilted(from);
            sim.set_touches(&touches_for(a, b));
            sim.step(DT);
            sim.spawn_ball_at(1, Vec2::new(x, start_y), Vec2::new(0.0, -FALL), None);
            let mut ang = from;
            let mut ev = Vec::new();
            let what = format!("end speed {end_speed} dt {dt}");
            for _ in 0..(0.6 / dt).round() as usize {
                ang = (ang + omega * dt).min(to);
                let (a, b) = tilted(ang);
                sim.set_touches(&touches_for(a, b));
                ev.extend(sim.step(dt));
                if let Some(bl) = sim.ball(1) {
                    let u = (b - a).normalize();
                    let n = Vec2::new(-u.y, u.x);
                    let s = u.dot(bl.pos - a);
                    assert!(
                        !((0.0..=0.4).contains(&s) && n.dot(bl.pos - a) < 0.0),
                        "{what}: ball {:?} below the band at angle {}",
                        bl.pos,
                        ang.to_degrees()
                    );
                }
            }
            assert!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { id: 1, .. })) >= 1, "{what}: no bounce");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })), 0, "{what}: conceded");
        }
    }
}

#[test]
fn a_band_sliding_sideways_fast_under_a_falling_ball_bounces_it() {
    let r = Tunables::default().ball_radius;
    let width = 0.4;
    for &dt in &STEPS {
        for &speed in &[2.0f32, 4.0, 8.0] {
            // The band (y 0.3) slides right from centre 0.25; the ball falls at x 0.6,
            // just ahead of the leading end (at x 0.45), timed to be a hair above
            // the band line as the end passes under it.
            let mut sim = duel_plain();
            let mut cx = 0.25;
            let at = |cx: f32| touches_for(Vec2::new(cx - width / 2.0, 0.3), Vec2::new(cx + width / 2.0, 0.3));
            sim.set_touches(&at(cx));
            sim.step(DT);
            let start_y = 0.3 + r * 0.5 + FALL * (0.6 - 0.45) / speed;
            sim.spawn_ball_at(1, Vec2::new(0.6, start_y), Vec2::new(0.0, -FALL), None);
            let mut ev = Vec::new();
            for _ in 0..(0.5 / dt).round() as usize {
                cx = (cx + speed * dt).min(0.5);
                sim.set_touches(&at(cx));
                ev.extend(sim.step(dt));
            }
            let what = format!("speed {speed} dt {dt}");
            assert!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { id: 1, .. })) >= 1, "{what}: no bounce");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })), 0, "{what}: conceded");
        }
    }
}

#[test]
fn a_band_pulled_down_away_from_a_slower_ball_makes_no_phantom_hit() {
    let r = Tunables::default().ball_radius;
    let width = 0.4;
    for &dt in &STEPS {
        for &speed in &[2.0f32, 4.0, 8.0] {
            for &gap in &[0.5 * r, r + 0.002] {
                let mut sim = duel_plain();
                let mut y = 0.5;
                sim.set_touches(&level(y, width));
                sim.step(DT);
                // Just above (or already touching) the band, falling slower than it drops.
                sim.spawn_ball_at(1, Vec2::new(0.5, y + gap), Vec2::new(0.0, -FALL), None);
                let what = format!("speed {speed} dt {dt} gap {gap}");
                while y > 0.2 {
                    y = (y - speed * dt).max(0.2);
                    sim.set_touches(&level(y, width));
                    let ev = sim.step(dt);
                    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })), 0, "{what}: phantom hit");
                    let b = sim.ball(1).expect("ball still in play");
                    assert!(b.vel.y < 0.0, "{what}: ball turned upfield {:?}", b.vel);
                }
                // Once the band stops, the ball lands on it as usual.
                let ev = run_secs(&mut sim, 0.6);
                assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { id: 1, .. })), 1, "{what}: no landing");
            }
        }
    }
}

/// Push a taut level band (0.4 wide) up from y 0.06 at `speed` to y 0.6 and hold it,
/// with a ball falling at x=0.5 timed to meet it at y 0.12, then run `after` seconds
/// more. Returns the events and the ball's velocity just after the band stopped.
fn bounce_then_rise(sim: &mut FieldSim, speed: f32, dt: f32, after: f32) -> (Vec<FieldEvent>, Vec2) {
    let r = Tunables::default().ball_radius;
    let (y0, y_meet, y_top) = (0.06, 0.12, 0.6);
    let mut y = y0;
    sim.set_touches(&level(y, 0.4));
    sim.step(DT);
    sim.spawn_ball_at(1, Vec2::new(0.5, y_meet + r + FALL * (y_meet - y0) / speed), Vec2::new(0.0, -FALL), None);
    let mut ev = Vec::new();
    while y < y_top {
        y = (y + speed * dt).min(y_top);
        sim.set_touches(&level(y, 0.4));
        ev.extend(sim.step(dt));
    }
    let vel = sim.ball(1).expect("ball in play").vel;
    ev.extend(run_secs(sim, after));
    (ev, vel)
}

#[test]
fn a_band_still_rising_after_a_bounce_carries_the_ball_with_one_bounce_only() {
    let t = Tunables::default();
    for &dt in &STEPS {
        for &speed in &[1.0f32, 2.0, 4.0, 8.0] {
            let mut sim = duel_plain();
            let (ev, vel) = bounce_then_rise(&mut sim, speed, dt, 0.3);
            let what = format!("speed {speed} dt {dt}");
            assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })), 1, "{what}: bounces");
            for e in &ev {
                assert!(
                    matches!(e, FieldEvent::BandBounce { .. } | FieldEvent::BallExited { .. }),
                    "{what}: extra event {e:?}"
                );
            }
            // The single-bounce speed, or the band's own if it was faster and carried
            // the ball; never past max_ball_speed.
            let bounce = ((FALL + t.swing_factor * speed) * t.bounce_gain * t.power_ref_width / 0.4)
                .min(t.max_ball_speed);
            let want = bounce.max(speed.min(t.max_ball_speed));
            assert!(close(vel.length(), want, 0.01), "{what}: speed {} want {want}", vel.length());
            assert!(vel.x.abs() < 1e-4 && vel.y > 0.0, "{what}: {vel:?}");
        }
    }
}

#[test]
fn a_ball_that_comes_back_after_being_carried_bounces_again() {
    for &speed in &[2.0f32, 8.0] {
        // Party: the top edge is a wall, so the ball comes back down to the band.
        let mut sim = party_plain();
        let (ev, _) = bounce_then_rise(&mut sim, speed, DT, 2.0);
        let what = format!("speed {speed}");
        let kinds: Vec<&str> = ev
            .iter()
            .filter_map(|e| match e {
                FieldEvent::BandBounce { .. } => Some("band"),
                FieldEvent::WallBounce { .. } => Some("wall"),
                _ => None,
            })
            .collect();
        assert_eq!(kinds[..3], ["band", "wall", "band"], "{what}: {kinds:?}");
    }
}
