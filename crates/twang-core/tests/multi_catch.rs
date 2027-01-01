//! Several balls in one slingshot: joining, the shared charge, lying side by side, and the fan
//! they leave in.
mod common;
use common::*;
use twang_core::*;

const Y: f32 = 0.5;
const R: f32 = 0.035;

/// Drop ball `id` on the band at `x` (straight down from just above it) and step until it is
/// caught or has had time to bounce.
fn land(sim: &mut FieldSim, id: BallId, x: f32) -> Vec<FieldEvent> {
    sim.spawn_ball_at(id, Vec2::new(x, Y + 0.05), Vec2::new(0.0, -0.9), None);
    let mut all = Vec::new();
    for _ in 0..12 {
        all.extend(sim.step(DT));
        if sim.ball(id).is_some_and(|b| b.is_held()) {
            break;
        }
    }
    all
}

/// A band of `width` holding `n` balls (ids from 1, left to right as they landed), settled.
fn holding(n: u32, width: f32) -> FieldSim {
    let mut sim = duel_plain();
    level_band(&mut sim, Y, 0.18);
    sim.step(DT);
    for id in 1..=n {
        let x = 0.5 + 0.02 * (id as f32 - 0.5 * (n + 1) as f32).clamp(-3.0, 3.0);
        land(&mut sim, id, x);
        assert!(sim.ball(id).unwrap().is_held(), "ball {id}");
    }
    for k in 1..=10 {
        level_band(&mut sim, Y, 0.18 + (width - 0.18) * k as f32 / 10.0);
        run(&mut sim, 3);
    }
    sim
}

fn held(sim: &FieldSim) -> Vec<Ball> {
    let mut v: Vec<Ball> = sim.balls().iter().filter(|b| b.is_held()).cloned().collect();
    v.sort_by(|a, b| a.pos.x.total_cmp(&b.pos.x));
    v
}

fn charge(sim: &FieldSim) -> f32 {
    sim.band_view().hold_charge
}

/// Run until the charge reads `want`.
fn charge_to(sim: &mut FieldSim, want: f32) {
    while charge(sim) < want - 1e-4 {
        sim.step(DT);
        assert_eq!(sim.band_state(), BandState::Holding);
    }
}

struct Shot {
    id: BallId,
    vel: Vec2,
    pos: Vec2,
    speed: f32,
    charge: f32,
}

/// Widen the band `a`..`b` along its own line until it fires. Returns the shots in event order
/// with the balls as they are at the end of that step.
fn fire(sim: &mut FieldSim, mid: Vec2, along: Vec2, rate: f32) -> Vec<Shot> {
    let mut w = sim.band_view().width;
    for _ in 0..600 {
        w += rate * DT;
        sim.set_touches(&touches_for(mid - along * w * 0.5, mid + along * w * 0.5));
        let ev = sim.step(DT);
        let shots: Vec<Shot> = ev
            .iter()
            .filter_map(|e| match e {
                FieldEvent::Fired { id, speed, charge, .. } => {
                    // A long steep row reaches the top edge, where a ball leaves at once.
                    let Some(b) = sim.ball(*id) else {
                        let left = |e: &FieldEvent| matches!(e, FieldEvent::BallExited { id: gone, .. } if gone == id);
                        assert!(ev.iter().any(left), "ball {id} was lost");
                        return None;
                    };
                    Some(Shot { id: *id, vel: b.vel, pos: b.pos, speed: *speed, charge: *charge })
                }
                FieldEvent::BandSnapped { .. } => panic!("snapped"),
                _ => None,
            })
            .collect();
        if !shots.is_empty() {
            return shots;
        }
    }
    panic!("never fired");
}

fn degrees(v: Vec2) -> f32 {
    v.x.atan2(v.y).to_degrees()
}

// ---- 1. joining -----------------------------------------------------------------

#[test]
fn every_ball_that_lands_on_a_holding_band_joins_at_any_width_below_release() {
    for width in [0.14, 0.20, 0.24, 0.29] {
        let mut sim = holding(1, width);
        for id in 2..=12 {
            let ev = land(&mut sim, id, 0.5);
            assert!(ev.iter().any(|e| matches!(e, FieldEvent::Caught { id: i, .. } if *i == id)), "{width} {id}");
            assert!(!ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })), "{width} {id}");
            assert_eq!(held(&sim).len(), id as usize);
        }
        assert_eq!(sim.band_view().held_ball, Some(1), "the first one still names the hold");
    }
}

#[test]
fn a_ball_from_below_passes_and_a_wide_empty_band_still_bounces() {
    let mut sim = holding(1, 0.2);
    sim.spawn_ball_at(9, Vec2::new(0.5, Y - 0.06), Vec2::new(0.0, 0.9), None);
    let ev = run(&mut sim, 30);
    assert!(!ev.iter().any(|e| matches!(e, FieldEvent::Caught { .. } | FieldEvent::BandBounce { .. })), "{ev:?}");
    assert!(sim.ball(9).unwrap().pos.y > Y + 0.1);

    let mut sim = duel_plain();
    level_band(&mut sim, Y, 0.24);
    sim.step(DT);
    let ev = land(&mut sim, 1, 0.5);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })));
}

#[test]
fn two_balls_landing_in_the_same_sub_step_both_count() {
    let mut sim = holding(1, 0.2);
    charge_to(&mut sim, 0.9);
    for (id, x) in [(2, 0.47), (3, 0.53)] {
        sim.spawn_ball_at(id, Vec2::new(x, Y + 0.05), Vec2::new(0.0, -0.9), None);
    }
    while held(&sim).len() == 1 {
        sim.step(DT);
    }
    assert_eq!(held(&sim).len(), 3);
    let c = charge(&sim);
    assert!(close(c, 0.3, 0.02), "a third of what one had built: {c}");

    let mut sim = duel_plain();
    level_band(&mut sim, Y, 0.18);
    sim.step(DT);
    for (id, x) in [(2, 0.47), (3, 0.53)] {
        sim.spawn_ball_at(id, Vec2::new(x, Y + 0.05), Vec2::new(0.0, -0.9), None);
    }
    run(&mut sim, 12);
    assert_eq!(held(&sim).len(), 2, "an empty band takes both");
}

#[test]
fn a_pinch_splits_only_with_an_empty_band() {
    let mut sim = holding(2, 0.14);
    sim.set_touches(&[Vec2::new(0.42, 0.45), Vec2::new(0.58, 0.45)]);
    let ev = run_secs(&mut sim, 0.8);
    assert!(!ev.iter().any(|e| matches!(e, FieldEvent::Overcharged { .. })));
    let ev = land(&mut sim, 7, 0.5);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::Caught { id: 7, .. })), "it joins, it does not split: {ev:?}");
}

// ---- 2. the charge --------------------------------------------------------------

#[test]
fn a_joining_ball_takes_its_share_of_the_charge_and_it_climbs_on_as_before() {
    for (had, at, want) in [(1, 0.8, 0.4), (2, 0.9, 0.6), (1, 1.0, 0.5), (3, 1.0, 0.75)] {
        let mut sim = holding(had, 0.2);
        charge_to(&mut sim, at);
        if at >= 1.0 {
            // Well past full charge and close to the snap: what counts is what the player sees.
            run_secs(&mut sim, 0.35);
            assert!(sim.band_view().near_snap > 0.5);
        }
        sim.spawn_ball_at(50, Vec2::new(0.5, Y + 0.04), Vec2::new(0.0, -0.9), None);
        let mut before = charge(&sim);
        while !sim.ball(50).unwrap().is_held() {
            before = charge(&sim);
            sim.step(DT);
        }
        let n = (had + 1) as f32;
        let c = charge(&sim);
        assert!(close(c, before * (n - 1.0) / n, 0.006), "{before} with {had} became {c}");
        assert!(close(c, want, 0.02), "{c}, want {want}");
        assert_eq!(sim.band_view().near_snap, 0.0, "the snap is no nearer");
        run_secs(&mut sim, 0.3);
        assert!(close(charge(&sim), c + 0.3 / sim.tunables().hold_charge_time, 0.005), "the normal rate");
    }
}

#[test]
fn the_snap_clock_drops_with_the_charge() {
    let mut sim = holding(1, 0.2);
    charge_to(&mut sim, 0.8);
    land(&mut sim, 2, 0.5);
    let left = sim.tunables().hold_snap - charge(&sim) * sim.tunables().hold_charge_time;
    let mut t = 0.0;
    loop {
        t += DT;
        let ev = sim.step(DT);
        if ev.iter().any(|e| matches!(e, FieldEvent::BandSnapped { reason: SnapReason::Held, .. })) {
            break;
        }
        assert!(t < 3.0);
    }
    assert!(close(t, left, 2.5 * DT), "{t} vs {left}");
}

// ---- 3. the release -------------------------------------------------------------

#[test]
fn balls_leave_twenty_degrees_apart_at_the_speed_of_one_shot() {
    let fans: [&[f32]; 6] = [
        &[0.0],
        &[-10.0, 10.0],
        &[-20.0, 0.0, 20.0],
        &[-30.0, -10.0, 10.0, 30.0],
        &[-40.0, -20.0, 0.0, 20.0, 40.0],
        &[-50.0, -30.0, -10.0, 10.0, 30.0, 50.0],
    ];
    for (k, fan) in fans.iter().enumerate() {
        let n = k as u32 + 1;
        let mut sim = holding(n, 0.2);
        charge_to(&mut sim, 0.6);
        let order: Vec<BallId> = held(&sim).iter().map(|b| b.id).collect();
        let shots = fire(&mut sim, Vec2::new(0.5, Y), Vec2::X, 1.5);
        assert_eq!(shots.iter().map(|s| s.id).collect::<Vec<_>>(), order, "left to right");
        let t = sim.tunables();
        for (s, want) in shots.iter().zip(*fan) {
            assert!(close(degrees(s.vel), *want, 0.05), "{n}: {} want {want}", degrees(s.vel));
            assert!(close(s.vel.length(), s.speed, 1e-3));
            assert_eq!((s.speed, s.charge), (shots[0].speed, shots[0].charge));
            let one = (t.fire_base + t.fire_per_rate * 1.5) * (1.0 + t.hold_bonus * s.charge);
            assert!(close(s.speed, one, 0.02), "{} vs one ball's {one}", s.speed);
        }
        for (a, b) in shots.iter().zip(shots.iter().skip(1)) {
            assert!(b.pos.distance(a.pos) >= 2.0 * R, "{n}: launched clear of each other");
        }
    }
}

#[test]
fn the_fan_follows_the_aim_and_closes_evenly_at_the_lowest_angle() {
    let limit = Tunables::default().min_vertical_frac.acos().to_degrees();
    for n in [2u32, 3, 5, 8, 12] {
        for tilt in [-80.0f32, -60.0, -35.0, 0.0, 20.0, 50.0, 85.0] {
            let mut sim = holding(n, 0.2);
            let along = Vec2::from_angle(-tilt.to_radians());
            for k in 1..=20 {
                let u = Vec2::from_angle(-tilt.to_radians() * k as f32 / 20.0) * 0.1;
                let mid = Vec2::new(0.5, Y);
                sim.set_touches(&touches_for(mid - u, mid + u));
                sim.step(DT);
            }
            assert_eq!(held(&sim).len(), n as usize, "{n} at {tilt}");
            let shots = fire(&mut sim, Vec2::new(0.5, Y), along, 1.5);
            let aim = {
                let v = sim.band_view();
                let d = v.b - v.a;
                degrees(Vec2::new(-d.y, d.x))
            };
            let a: Vec<f32> = shots.iter().map(|s| degrees(s.vel)).collect();
            let gaps: Vec<f32> = a.windows(2).map(|w| w[1] - w[0]).collect();
            let what = format!("{n} at {tilt} (aim {aim}): {a:?}");
            assert!(a.iter().all(|x| x.abs() <= limit + 0.05), "{what}");
            assert!(gaps.iter().all(|g| *g > 1.0 && close(*g, gaps[0], 0.1)), "even, no two on one line: {what}");
            assert!(gaps[0] <= 20.05, "{what}");
            let half = 10.0 * (n - 1) as f32;
            if aim.abs() + half < limit {
                assert!(close(gaps[0], 20.0, 0.05) && close(0.5 * (a[0] + a[a.len() - 1]), aim, 0.5), "{what}");
            }
            assert!(shots.iter().all(|s| close(s.vel.length(), s.speed, 2e-3)), "{what}");
        }
    }
}

/// By a wall the row closes up over the band, so an outer ball of a wide fan leaves from right
/// above it. None is aimed back into it: each leaves at the speed the shot was given.
#[test]
fn no_ball_of_a_wide_fan_is_fired_back_into_a_tilted_band() {
    for n in [10u32, 11, 12, 13, 14, 16] {
        for tilt in [-80.0f32, -65.0, -55.0, -40.0, 40.0, 50.0, 60.0, 70.0, 80.0] {
            for to in [Vec2::new(0.2, 0.3), Vec2::new(0.2, 0.65), Vec2::new(0.8, 0.65), Vec2::new(0.8, 1.15)] {
                let mut sim = holding(n, 0.2);
                let turn = -tilt.to_radians();
                for k in 1..=20 {
                    let f = k as f32 / 20.0;
                    let (mid, u) = (Vec2::new(0.5, Y).lerp(to, f), Vec2::from_angle(turn * f) * 0.1);
                    sim.set_touches(&touches_for(mid - u, mid + u));
                    sim.step(DT);
                }
                for s in fire(&mut sim, to, Vec2::from_angle(turn), 1.5) {
                    assert!(close(s.vel.length(), s.speed, 1e-3), "{n} at {tilt} by {to}: {} at {} of {}", s.id, s.vel.length(), s.speed);
                }
            }
        }
    }
}

#[test]
fn a_release_beside_a_wall_stays_inside_and_nothing_fuses_back() {
    for n in 2..=6u32 {
        for (x, handicap) in [(0.10f32, 10), (0.90, 10), (0.10, 5), (0.5, 15)] {
            let mut sim = duel_plain();
            sim.set_handicap(handicap);
            let ends = |w: f32| {
                let c = x.clamp(0.02 + w * 0.5, 0.98 - w * 0.5);
                touches_for(Vec2::new(c - w * 0.5, Y), Vec2::new(c + w * 0.5, Y))
            };
            sim.set_touches(&ends(0.16));
            sim.step(DT);
            for id in 1..=n {
                // One family, as after a run of splits.
                sim.spawn_ball_at_family(id, 1, Vec2::new(x, Y + 0.05), Vec2::new(0.0, -0.9), false, None);
                run(&mut sim, 20);
            }
            assert_eq!(held(&sim).len(), n as usize);
            let mut w = 0.16;
            let (mut fired, mut after, mut left) = (0, 0, 0);
            // Half a second of the balls' own time.
            while after < 600 / handicap as usize {
                w = (w + 1.2 * DT).min(0.4);
                sim.set_touches(&ends(w));
                for e in sim.step(DT) {
                    match e {
                        FieldEvent::Fired { .. } => fired += 1,
                        FieldEvent::BallExited { .. } => left += 1,
                        FieldEvent::Fused { .. } => panic!("{n} at {x}: fused {after} steps after the release"),
                        _ => {}
                    }
                }
                after += usize::from(fired > 0);
                for b in sim.balls() {
                    assert!(b.pos.is_finite() && b.vel.is_finite());
                    assert!((R - 1e-4..=1.0 - R + 1e-4).contains(&b.pos.x) || b.is_held(), "{n} at {x}: {:?}", b.pos);
                }
            }
            assert_eq!((fired, sim.balls().len() + left), (n as usize, n as usize));
        }
    }
}

#[test]
fn halves_of_a_family_still_fuse_once_the_release_is_over() {
    let mut sim = duel_plain();
    let p = Vec2::new(0.5, 1.2);
    sim.spawn_ball_at_family(1, 1, p - Vec2::X * 0.06, Vec2::new(0.5, 0.8), false, None);
    sim.spawn_ball_at_family(2, 1, p + Vec2::X * 0.06, Vec2::new(-0.5, 0.8), false, None);
    let ev = run(&mut sim, 20);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::Fused { .. })));
}

// ---- 4. side by side ------------------------------------------------------------

#[test]
fn held_balls_come_to_rest_side_by_side_on_the_band() {
    // As many as have room at each width.
    for (n, width) in [(2, 0.14), (3, 0.14), (3, 0.20), (4, 0.24), (5, 0.29)] {
        for tilt in [0.0f32, 0.35, -0.35] {
            let mut sim = holding(n, width);
            let u = Vec2::from_angle(tilt) * width * 0.5;
            sim.set_touches(&touches_for(Vec2::new(0.5, Y) - u, Vec2::new(0.5, Y) + u));
            run_secs(&mut sim, 0.4);
            let row = held(&sim);
            assert_eq!(row.len(), n as usize);
            for w in row.windows(2) {
                let d = w[0].pos.distance(w[1].pos);
                assert!(d >= 2.0 * R - 1e-3, "{n} on {width} at {tilt}: {d} apart");
            }
            // They rest on the drawn band.
            let v = sim.band_view();
            for b in &row {
                let d = v.points.iter().map(|p| p.distance(b.pos)).fold(f32::MAX, f32::min);
                assert!(d < 0.05, "{d} from the band");
            }
        }
    }
}

#[test]
fn nothing_jumps_when_a_ball_joins_or_the_band_narrows() {
    let mut sim = holding(2, 0.2);
    run_secs(&mut sim, 0.3);
    sim.spawn_ball_at(3, Vec2::new(0.44, Y + 0.05), Vec2::new(0.0, -0.9), None);
    let mut last = sim.clone();
    for k in 0..90 {
        if k > 45 {
            level_band(&mut sim, Y, 0.2 - 0.06 * (k - 45) as f32 / 45.0);
        }
        sim.step(DT);
        for b in sim.balls() {
            let was = last.ball(b.id).unwrap();
            assert!(b.pos.distance(was.pos) < 0.035, "step {k}: {} moved {:?} -> {:?}", b.id, was.pos, b.pos);
        }
        let (old, new) = (last.band_view().points, sim.band_view().points);
        for (p, q) in old.iter().zip(&new) {
            assert!(p.distance(*q) < 0.05, "step {k}: the band jumped {p:?} -> {q:?}");
        }
        last = sim.clone();
    }
    assert_eq!(held(&sim).len(), 3);
}

#[test]
fn more_balls_than_fit_stay_finite_and_inside() {
    for x in [0.1, 0.5, 0.9] {
        let mut sim = duel_plain();
        sim.set_touches(&touches_for(Vec2::new(x - 0.08, Y), Vec2::new(x + 0.08, Y)));
        sim.step(DT);
        for id in 1..=40 {
            land(&mut sim, id, x);
        }
        run_secs(&mut sim, 0.5);
        let row = held(&sim);
        assert_eq!(row.len(), 40);
        for b in &row {
            assert!(b.pos.is_finite() && b.vel.is_finite());
            assert!((R - 2e-3..=1.0 - R + 2e-3).contains(&b.pos.x), "{:?}", b.pos);
        }
        let shots = fire(&mut sim, Vec2::new(x.clamp(0.2, 0.8), Y), Vec2::X, 1.5);
        assert_eq!(shots.len(), 40);
        assert!(shots.iter().all(|s| (0.0..=1.0).contains(&s.pos.x) && s.vel.y > 0.0));
    }
}

// ---- 5. losing them -------------------------------------------------------------

#[test]
fn a_snap_or_a_lifted_thumb_lets_every_ball_go() {
    let t = Tunables::default();
    let mut sim = holding(3, 0.2);
    let ev = run_secs(&mut sim, 2.1);
    let gone: Vec<BallId> = ev.iter().filter_map(|e| if let FieldEvent::Snapped { id } = e { Some(*id) } else { None }).collect();
    let snaps: Vec<_> = ev.iter().filter_map(|e| if let FieldEvent::BandSnapped { reason, ball } = e { Some((*reason, *ball)) } else { None }).collect();
    assert_eq!((gone.len(), snaps), (3, vec![(SnapReason::Held, Some(1))]), "one snap");

    let mut sim = holding(3, 0.2);
    sim.set_touches(&[Vec2::new(0.3, 0.45)]);
    for b in sim.balls() {
        assert!(!b.is_held());
        assert_eq!(b.vel, Vec2::new(0.0, -t.release_speed));
        assert!(b.pos.y < Y);
    }
    let ev = sim.step(DT);
    assert_eq!(ev.iter().filter(|e| matches!(e, FieldEvent::Dropped { .. })).count(), 3);
    assert_eq!(charge(&sim), 0.0);
}

#[test]
fn balls_held_below_the_goal_line_are_each_conceded() {
    let mut sim = duel_plain();
    level_band(&mut sim, 0.07, 0.18);
    sim.step(DT);
    for (id, x) in [(1, 0.46), (2, 0.54)] {
        sim.spawn_ball_at(id, Vec2::new(x, 0.13), Vec2::new(0.0, -2.0), None);
    }
    let ev = run_secs(&mut sim, 0.4);
    let lost: Vec<BallId> = ev.iter().filter_map(|e| if let FieldEvent::GoalConceded { id, .. } = e { Some(*id) } else { None }).collect();
    assert_eq!(lost, vec![1, 2], "{ev:?}");
    assert!(sim.balls().is_empty());
}

#[test]
fn taking_one_away_leaves_the_others_held() {
    let mut sim = holding(3, 0.2);
    charge_to(&mut sim, 0.5);
    sim.remove_ball(1);
    assert_eq!(held(&sim).len(), 2);
    assert!(close(charge(&sim), 0.5, 0.01));
    assert_eq!(sim.band_state(), BandState::Holding);
}

// ---- 7. snapshots and saved fields ----------------------------------------------

#[test]
fn a_snapshot_shows_every_held_ball() {
    let sim = holding(3, 0.2);
    let snap = sim.snapshot();
    assert_eq!(snap.balls.iter().filter(|b| b.held).count(), 3);
    let band = snap.band.unwrap();
    assert_eq!(band.state, BandState::Holding);
    assert!(band.sag > 0.05);
}

#[test]
fn a_saved_field_whose_held_balls_disagree_is_refused() {
    let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
    sim.enable_match_asteroids();
    level_band(&mut sim, Y, 0.18);
    sim.step(DT);
    for id in 1..=2 {
        land(&mut sim, id, 0.5);
        run(&mut sim, 20);
    }
    assert_eq!(sim.validate_checkpoint(), Ok(()));
    for key in ["held_time", "sag_target"] {
        let text = serde_json::to_string(&sim).unwrap();
        let at = text.rfind(&format!("\"{key}\":")).unwrap() + key.len() + 3;
        let end = at + text[at..].find([',', '}']).unwrap();
        let bad: FieldSim = serde_json::from_str(&format!("{}0.01{}", &text[..at], &text[end..])).unwrap();
        assert!(bad.validate_checkpoint().is_err(), "{key}");
    }
}

// ---- bots -----------------------------------------------------------------------

#[test]
fn a_bot_fires_everything_it_holds() {
    let dt = 1.0 / 60.0;
    let mut most = 0;
    for seed in 0..40 {
        let mut sim = duel_plain();
        let mut bot = BotController::new(Difficulty::Hard, seed);
        for id in 1..=6 {
            sim.spawn_ball_at(id, Vec2::new(0.4 + 0.03 * id as f32, 1.0 + 0.12 * id as f32), Vec2::new(0.0, -1.0), None);
        }
        let (mut held_for, mut shots, mut caught) = (0.0f32, 0, 0);
        for _ in 0..360 {
            let hands = bot.update(&sim, dt);
            sim.set_touches(&hands);
            let ev = sim.step(dt);
            let n = held(&sim).len();
            most = most.max(n);
            held_for = if n > 0 { held_for + dt } else { 0.0 };
            assert!(held_for < 1.7, "seed {seed}: held {n} for {held_for}");
            shots += ev.iter().filter(|e| matches!(e, FieldEvent::Fired { .. })).count();
            caught += ev.iter().filter(|e| matches!(e, FieldEvent::Caught { .. })).count();
            assert!(!ev.iter().any(|e| matches!(e, FieldEvent::BandSnapped { .. })), "seed {seed}");
        }
        assert_eq!(shots + held(&sim).len(), caught, "seed {seed}");
    }
    assert!(most >= 2, "the bots never held two");
}
