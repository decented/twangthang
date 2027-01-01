mod common;
use common::*;
use twang_core::*;

fn first<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> Option<&FieldEvent> {
    ev.iter().find(|e| f(e))
}

/// A plain duel field whose width-sharing reference is 0.6, so a 0.6-wide band
/// (ends 0.2..0.8) bounces with a power factor of exactly 1.
fn duel_ref_06() -> FieldSim {
    let t = Tunables { power_ref_width: 0.6, ..Tunables::default() };
    sim_with(FieldLayout::new(Mode::Duel, vec![1]), t)
}

#[test]
fn taut_bounce_reflects_and_applies_bounce_gain() {
    let mut sim = duel_ref_06();
    sim.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.3, -0.9), None);
    let ev = run_secs(&mut sim, 0.5);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })).is_some());
    let b = sim.ball(1).unwrap();
    let g = Tunables::default().bounce_gain;
    assert!(close(b.vel.x, 0.3 * g, 1e-4), "vx {}", b.vel.x);
    assert!(close(b.vel.y, 0.9 * g, 1e-4), "vy {}", b.vel.y);
    assert_eq!(b.last_hitter, Some(0));
    assert_eq!(sim.band_state(), BandState::Taut);
}

#[test]
fn taut_bounce_swing_adds_speed() {
    // Band rising at 0.5 units/s adds swing_factor * 0.5 = 0.4 to the normal speed.
    let mut sim = duel_ref_06();
    let mut y = 0.4;
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.75), Vec2::new(0.0, -0.9), None);
    let mut bounced = false;
    for _ in 0..240 {
        y += 0.5 * DT;
        sim.set_touches(&touches_for(Vec2::new(0.2, y), Vec2::new(0.8, y)));
        let ev = sim.step(DT);
        if first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })).is_some() {
            bounced = true;
            break;
        }
    }
    assert!(bounced);
    let t = Tunables::default();
    let expected = (0.9 + t.swing_factor * 0.5) * t.bounce_gain;
    let vy = sim.ball(1).unwrap().vel.y;
    assert!(close(vy, expected, 0.02), "vy {vy} expected {expected}");
    assert!(vy > 0.9 * t.bounce_gain + 0.3, "swing must add speed");
}

#[test]
fn min_vertical_is_enforced_after_bounce() {
    let mut sim = duel_ref_06();
    sim.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
    // Nearly horizontal grazing shot.
    sim.spawn_ball_at(1, Vec2::new(0.3, 0.56), Vec2::new(1.0, -0.2), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })).is_some());
    let b = sim.ball(1).unwrap();
    let speed = b.vel.length();
    let t = Tunables::default();
    assert!(b.vel.y > 0.0, "upfield after a band hit");
    assert!(b.vel.y >= t.min_vertical_frac * speed - 1e-4, "vy {} speed {}", b.vel.y, speed);
    // Speed is the reflected speed times gain.
    assert!(close(speed, (1.0f32 * 1.0 + 0.2 * 0.2).sqrt() * t.bounce_gain, 1e-3));
}

#[test]
fn slack_catches_only_on_into_band_motion() {
    // Moving into the band: caught.
    let mut sim = duel_plain();
    let ev = catch_ball(&mut sim, 0.5, 0.14, -0.8);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_some());
    assert_eq!(sim.band_state(), BandState::Holding);

    // Touching the band but moving away: not caught.
    let mut sim = duel_plain();
    level_band(&mut sim, 0.5, 0.14);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.53), Vec2::new(0.0, 0.5), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_none());
    assert_eq!(sim.band_state(), BandState::Slack);

    // Below the band moving up: passes through, not caught.
    let mut sim = duel_plain();
    level_band(&mut sim, 0.5, 0.14);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.3), Vec2::new(0.0, 0.8), None);
    let ev = run_secs(&mut sim, 0.6);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_none());
    assert!(sim.ball(1).unwrap().pos.y > 0.5);
}

#[test]
fn sag_depth_formula_and_cap() {
    let t = Tunables::default();
    // Formula: sag = sag_per_speed * v_normal.
    let mut sim = duel_plain();
    // (1.0/s: a slower ball would be lifted to the 0.8/s speed floor before it lands.)
    let ev = catch_ball(&mut sim, 0.74, 0.14, -1.0);
    let sag = match first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).unwrap() {
        FieldEvent::Caught { sag, .. } => *sag,
        _ => unreachable!(),
    };
    assert!(close(sag, t.sag_per_speed * 1.0, 1e-4), "sag {sag}");
    // Eased in over 120 ms: part way at 60 ms, complete after.
    run_secs(&mut sim, 0.05);
    let part = sim.band_view().sag;
    assert!(part > 0.0 && part < sag, "eased: {part}");
    run_secs(&mut sim, 0.2);
    assert!(close(sim.band_view().sag, sag, 1e-4));
    assert_eq!(sim.band_view().held_ball, Some(1));

    // Cap: sag_max.
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.74, 0.14, -2.8);
    run_secs(&mut sim, 0.3);
    assert!(close(sim.band_view().sag, t.sag_max, 1e-4), "{}", sim.band_view().sag);
}

#[test]
fn bottom_out_over_goal_line_concedes() {
    // Without the lift (a band end can then be as low as ball_radius + margin): band at
    // y=0.2; a 2.0/s catch sags 0.24, putting the ball below the goal line.
    let t = Tunables { band_lift: 0.0, ..Tunables::default() };
    let catch = |y: f32, vy: f32| {
        let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t.clone());
        let (a, b) = (Vec2::new(0.43, y), Vec2::new(0.57, y));
        sim.set_touches(&touches_for_ends(a, b, &t));
        sim.spawn_ball_at(1, Vec2::new(0.5, y + 0.3), Vec2::new(0.0, vy), None);
        let ev = run_secs(&mut sim, 1.0);
        (sim, ev)
    };
    let (sim, ev) = catch(0.2, -2.0);
    let goal = first(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. }));
    assert!(
        matches!(goal, Some(FieldEvent::GoalConceded { id: 1, last_hitter: Some(0) })),
        "{goal:?}"
    );
    assert!(sim.ball(1).is_none());
    // A shallow catch at the same height does not concede.
    let (sim, ev) = catch(0.2, -1.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })).is_none());
    assert!(sim.ball(1).is_some());
}

#[test]
fn with_the_default_lift_a_ball_held_on_the_lowest_band_can_bottom_out() {
    // Thumbs on the floor put the ends at band_lift (0.05); the deepest sag is sag_max
    // (0.3), so a hard catch on the lowest band sags below the goal line. (At the old
    // lift of 0.30 the lowest band could not bottom out; a lift under sag_max brings it back.)
    let t = Tunables::default();
    assert!(t.band_lift < t.sag_max, "the lowest band's ends must be shallower than the deepest sag");
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.3, 0.0), Vec2::new(0.7, 0.0)]);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.6), Vec2::new(0.0, -t.max_ball_speed), None);
    let ev = run_secs(&mut sim, 1.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_some());
    assert!(
        matches!(
            first(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })),
            Some(FieldEvent::GoalConceded { id: 1, .. })
        ),
        "a ball held on a band whose lowest end is this low bottoms out"
    );
    assert!(sim.ball(1).is_none());
    // A band whose lowest end is high enough (thumbs raised by the sag depth) holds it.
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.3, t.sag_max), Vec2::new(0.7, t.sag_max)]);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.9), Vec2::new(0.0, -t.max_ball_speed), None);
    let ev = run_secs(&mut sim, 1.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_some());
    assert!(first(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })).is_none());
}

fn fire_at_rate(rate: f32, t: Tunables) -> (f32, f32, bool, Vec2) {
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
    catch_ball(&mut sim, 0.5, 0.1, -0.5);
    run_secs(&mut sim, 0.2);
    let ev = widen_at(&mut sim, 0.5, 0.1, rate, 2.0);
    match first(&ev, |e| matches!(e, FieldEvent::Fired { .. })) {
        Some(FieldEvent::Fired { speed, power, widen_rate, .. }) => {
            (*speed, *widen_rate, *power, sim.ball(1).unwrap().vel)
        }
        other => panic!("no Fired event: {other:?}"),
    }
}

#[test]
fn fire_speed_formula_and_power_flag() {
    // The hold bonus is tested on its own below; here the plain formula.
    let t = Tunables { hold_bonus: 0.0, ..Tunables::default() };
    let (speed, rate, power, vel) = fire_at_rate(0.8, t.clone());
    assert!(close(rate, 0.8, 0.05), "measured rate {rate}");
    assert!(close(speed, t.fire_base + t.fire_per_rate * rate, 1e-4));
    assert!(speed < t.power_threshold && !power);
    assert!(close(vel.length(), speed, 1e-3) && vel.y > 0.0, "fires upfield along the normal");

    let (speed, rate, power, _) = fire_at_rate(1.8, t.clone());
    assert!(close(rate, 1.8, 0.05), "measured rate {rate}");
    assert!(close(speed, t.fire_base + t.fire_per_rate * rate, 1e-4));
    assert!(speed >= t.power_threshold && power);

    // Cap: widen rate 2.9 -> 3.32 capped to max_fire_speed.
    let (speed, rate, power, _) = fire_at_rate(2.9, t.clone());
    assert!(close(rate, 2.9, 0.1), "measured rate {rate}");
    assert!(close(speed, t.max_fire_speed, 1e-4) && power);
}

#[test]
fn power_flag_is_inclusive_at_threshold() {
    let t = Tunables { fire_base: 1.8, fire_per_rate: 0.0, hold_bonus: 0.0, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
    catch_ball(&mut sim, 0.5, 0.1, -0.5);
    run_secs(&mut sim, 0.2);
    let ev = widen_at(&mut sim, 0.5, 0.1, 1.0, 2.0);
    match first(&ev, |e| matches!(e, FieldEvent::Fired { .. })) {
        Some(FieldEvent::Fired { speed, power, .. }) => {
            assert_eq!(*speed, 1.8);
            assert!(*power, "speed == power_threshold counts as a power shot");
        }
        other => panic!("no Fired event: {other:?}"),
    }
    assert!(sim.ball(1).unwrap().power);
}

#[test]
fn snap_above_snap_rate_releases_ball_and_goes_offline() {
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.1, -0.5);
    run_secs(&mut sim, 0.2);
    let ev = widen_at(&mut sim, 0.5, 0.1, 4.0, 1.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Snapped { id: 1 })).is_some(), "{ev:?}");
    assert!(first(&ev, |e| matches!(e, FieldEvent::Fired { .. })).is_none());
    assert_eq!(sim.band_state(), BandState::Snapped);
    let b = sim.ball(1).unwrap();
    // Released straight down at release_speed (0.5), which the free-ball floor lifts to 0.8.
    let t = Tunables::default();
    assert!(close(b.vel.x, 0.0, 1e-5) && close(b.vel.y, -t.min_ball_speed, 1e-5), "{:?}", b.vel);
    assert!(!b.is_held());
    // Offline for snap_cooldown even though the thumbs stay down; band never bounces the ball.
    level_band(&mut sim, 0.5, 0.45);
    run_secs(&mut sim, 0.5);
    assert_eq!(sim.band_state(), BandState::Snapped);
    run_secs(&mut sim, 0.6);
    assert_eq!(sim.band_state(), BandState::Taut);
}

#[test]
fn near_snap_warning_before_snap() {
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.1, -0.5);
    run_secs(&mut sim, 0.2);
    // 80% of snap_rate: warning but no snap.
    let t = Tunables::default();
    let rate = 0.8 * t.snap_rate;
    let mut w = 0.1;
    let mut level = 0.0f32;
    // The same total widening as at the old rate (0.16), so the band stays under the fire width.
    for _ in 0..(0.16 / (rate * DT)).round() as usize {
        w += rate * DT;
        level_band(&mut sim, 0.5, w);
        for e in sim.step(DT) {
            if let FieldEvent::NearSnap { level: l } = e {
                level = level.max(l);
            }
        }
    }
    assert!(close(level, (rate - t.near_snap_frac * t.snap_rate) / (t.snap_rate * (1.0 - t.near_snap_frac)), 0.02), "level {level}");
    assert!(close(sim.band_view().near_snap, level, 0.02), "near {} level {level}", sim.band_view().near_snap);
    assert_eq!(sim.band_state(), BandState::Holding);
    // Slow again: warning clears.
    run_secs(&mut sim, 0.3);
    assert_eq!(sim.band_view().near_snap, 0.0);
}

#[test]
fn a_ball_held_for_hold_snap_snaps_the_band_and_the_old_fade_is_gone() {
    let mut sim = duel_plain();
    let mut ev = catch_ball(&mut sim, 0.5, 0.14, -0.5);
    ev.clear();
    ev.extend(run_secs(&mut sim, 1.9));
    assert!(first(&ev, |e| matches!(e, FieldEvent::BandSnapped { .. })).is_none());
    assert_eq!(sim.band_state(), BandState::Holding, "1.5 s used to fade it; now it holds on");
    ev.extend(run_secs(&mut sim, 0.2));
    assert!(first(&ev, |e| matches!(e, FieldEvent::Snapped { id: 1 })).is_some());
    assert!(first(&ev, |e| matches!(
        e,
        FieldEvent::BandSnapped { reason: SnapReason::Held, ball: Some(1) }
    ))
    .is_some());
    assert!(first(&ev, |e| matches!(e, FieldEvent::Faded { .. })).is_none(), "Faded is never emitted");
    // Released straight down at release_speed (0.5), lifted to the 0.8 floor once free.
    let v = sim.ball(1).unwrap().vel;
    assert!(close(v.x, 0.0, 1e-5) && close(v.y, -Tunables::default().min_ball_speed, 1e-5), "{v:?}");
    assert_eq!(sim.band_state(), BandState::Snapped, "the band is offline, not just the ball dropped");
    // The ball drops through (is not re-caught) and eventually concedes.
    let ev = run_secs(&mut sim, 2.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_none());
    assert!(first(&ev, |e| matches!(e, FieldEvent::GoalConceded { id: 1, .. })).is_some());
}

#[test]
fn lift_cooldown_blocks_reforming() {
    let mut sim = duel_plain();
    let both = touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5));
    sim.set_touches(&both);
    run(&mut sim, 2);
    assert_eq!(sim.band_state(), BandState::Taut);
    // One thumb lifts.
    sim.set_touches(&both[..1]);
    assert_eq!(sim.band_state(), BandState::Cooldown);
    run(&mut sim, 2);
    assert!(sim.band_view().points.is_empty());
    // Put it straight back: still cooling down.
    sim.set_touches(&both);
    run_secs(&mut sim, 0.4);
    assert_eq!(sim.band_state(), BandState::Cooldown);
    run_secs(&mut sim, 0.15);
    assert_eq!(sim.band_state(), BandState::Taut);
    // Released entirely with no thumbs: also cooldown, then none.
    sim.set_touches(&[]);
    assert_eq!(sim.band_state(), BandState::Cooldown);
    run_secs(&mut sim, 0.6);
    assert_eq!(sim.band_state(), BandState::None);
}

#[test]
fn a_cooling_band_keeps_its_ends_where_it_was_not_the_corner() {
    // Zeroed ends drew the emitters and thumb tethers at the field's bottom-left.
    let mut sim = duel_plain();
    let both = touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5));
    sim.set_touches(&both);
    run(&mut sim, 2);
    let live = sim.band_view();
    assert_eq!(live.state, BandState::Taut);
    for kept in [&both[..1], &[][..]] {
        sim.set_touches(&both);
        run_secs(&mut sim, 0.6);
        sim.set_touches(kept);
        run(&mut sim, 2);
        let v = sim.band_view();
        assert_eq!(v.state, BandState::Cooldown);
        assert!(v.a.distance(live.a) < 1e-3 && v.b.distance(live.b) < 1e-3, "{:?} {:?} vs {:?} {:?}", v.a, v.b, live.a, live.b);
        assert!(v.points.is_empty(), "no band is drawn while it cools");
    }
}

#[test]
fn lift_while_holding_drops_the_ball() {
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    let both = touches_for(Vec2::new(0.4, 0.5), Vec2::new(0.6, 0.5));
    sim.set_touches(&both[..1]);
    let ev = sim.step(DT);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Dropped { id: 1 })).is_some());
    assert!(!sim.ball(1).unwrap().is_held());
}

#[test]
fn thumbs_asking_for_max_width_snap_the_band_instead_of_clamping() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    // Thumbs 1.0 apart ask for far more than max_width: the band snaps, ball or no ball.
    sim.set_touches(&[Vec2::new(0.0, 0.1), Vec2::new(1.0, 0.1)]);
    assert!(sim.requested_width() > t.max_width);
    let ev = run(&mut sim, 2);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BandSnapped { reason: SnapReason::Stretched, ball: None })).is_some());
    assert_eq!(sim.band_state(), BandState::Snapped);
    // Just under max_width: the band is up, its ends where the thumbs put them, symmetric.
    let mut sim = duel_plain();
    let w = 0.59;
    sim.set_touches(&touches_for(Vec2::new(0.5 - w / 2.0, 0.1), Vec2::new(0.5 + w / 2.0, 0.1)));
    run(&mut sim, 2);
    let v = sim.band_view();
    assert!(close(v.width, w, 1e-3), "{}", v.width);
    assert!(close((v.a.x + v.b.x) / 2.0, 0.5, 1e-4), "midpoint preserved");
    assert!(close(v.a.y, 0.1, 1e-4), "ends where the thumbs put them");
    assert_eq!(v.state, BandState::Taut);
}

#[test]
fn close_or_coincident_thumbs_give_a_min_width_band_that_stops_balls() {
    let t = Tunables::default();
    for (xa, xb) in [(0.475, 0.525), (0.5, 0.5), (0.525, 0.475)] {
        let mut sim = duel_plain();
        sim.set_touches(&[Vec2::new(xa, 0.3), Vec2::new(xb, 0.3)]);
        run(&mut sim, 2);
        let v = sim.band_view();
        assert!(close(v.width, t.min_width, 1e-5), "width {}", v.width);
        assert!(v.a.x < v.b.x, "ends ordered: {:?} {:?}", v.a, v.b);
        let d = v.b - v.a;
        let n = Vec2::new(-d.y, d.x) / d.length();
        assert!(n.y >= 0.0, "normal faces upfield: {n:?}");
        // A ball dropped straight onto the centre is stopped, not passed through.
        sim.spawn_ball_at(1, Vec2::new(0.5, 0.6), Vec2::new(0.0, -0.9), None);
        let ev = run_secs(&mut sim, 1.0);
        assert!(
            first(&ev, |e| matches!(e, FieldEvent::Caught { .. } | FieldEvent::BandBounce { .. }))
                .is_some(),
            "ball passed through a min-width band"
        );
        assert!(first(&ev, |e| matches!(e, FieldEvent::BallExited { .. })).is_none());
    }
}

#[test]
fn thumbs_far_apart_put_band_ends_band_offset_inside_each_thumb() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.2, 0.3), Vec2::new(0.8, 0.3)]);
    run(&mut sim, 2);
    let v = sim.band_view();
    assert!(close(v.width, 0.6 - 2.0 * t.band_offset, 1e-4), "width {}", v.width);
    assert!(close(v.a.y, 0.3 + t.band_lift, 1e-5) && close(v.b.y, 0.3 + t.band_lift, 1e-5));
    assert!(close(v.a.x, 0.2 + t.band_offset, 1e-4), "a {:?}", v.a);
    assert!(close(v.b.x, 0.8 - t.band_offset, 1e-4), "b {:?}", v.b);
}

#[test]
fn a_wall_never_shrinks_the_band_below_min_width() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.0, 0.3), Vec2::new(0.1, 0.3)]);
    run(&mut sim, 2);
    let v = sim.band_view();
    assert!(v.width >= t.min_width - 1e-5, "width {}", v.width);
    assert!(v.a.x >= t.band_x_min - 1e-6 && v.b.x <= t.band_x_max + 1e-6);
    assert!(v.a.x < v.b.x);
}

#[test]
fn bounce_power_is_shared_along_the_band_width() {
    // Same incoming ball (well under the speed cap): a band twice as wide hits half
    // as hard.
    let bounce_speed = |width: f32| {
        let t = Tunables { slack_width: 0.2, min_ball_speed: 0.0, ..Tunables::default() };
        let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
        level_band(&mut sim, 0.4, width);
        sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -0.5), None);
        let ev = run_secs(&mut sim, 1.0);
        match first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })) {
            Some(FieldEvent::BandBounce { speed, .. }) => *speed,
            _ => panic!("no bounce at width {width}"),
        }
    };
    let narrow = bounce_speed(0.3);
    let wide = bounce_speed(0.6);
    let g = Tunables::default().bounce_gain;
    assert!(close(narrow, 0.5 * g, 1e-3), "narrow {narrow}");
    assert!(close(wide, 0.25 * g, 1e-3), "wide {wide}");
    assert!(close(narrow / wide, 2.0, 0.02), "ratio {}", narrow / wide);
}

#[test]
fn bounce_speed_never_drops_below_the_floor() {
    // A slow ball on a wide band would come back at 0.25 * gain; the floor lifts it.
    let t = Tunables { slack_width: 0.2, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t.clone());
    level_band(&mut sim, 0.4, 0.6);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -0.5), None);
    let ev = run_secs(&mut sim, 1.0);
    match first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })) {
        Some(FieldEvent::BandBounce { speed, .. }) => assert!(close(*speed, t.min_ball_speed, 1e-3), "speed {speed}"),
        _ => panic!("no bounce"),
    }
}

#[test]
fn touches_for_ends_round_trips_through_the_band_mapping() {
    let t = Tunables::default();
    let cases = [
        // (a, b): horizontal and tilted, in the middle and against each wall.
        (Vec2::new(0.35, 0.3), Vec2::new(0.65, 0.3)),
        (Vec2::new(0.3, 0.25), Vec2::new(0.7, 0.4)),
        (Vec2::new(0.02, 0.3), Vec2::new(0.4, 0.3)),
        (Vec2::new(0.05, 0.3), Vec2::new(0.35, 0.3)),
        (Vec2::new(0.1, 0.2), Vec2::new(0.45, 0.35)),
        (Vec2::new(0.04, 0.2), Vec2::new(0.4, 0.33)),
        (Vec2::new(0.6, 0.3), Vec2::new(0.98, 0.3)),
        (Vec2::new(0.65, 0.3), Vec2::new(0.95, 0.3)),
        (Vec2::new(0.55, 0.35), Vec2::new(0.9, 0.2)),
        (Vec2::new(0.6, 0.33), Vec2::new(0.96, 0.2)),
    ];
    for (a, b) in cases {
        // The ends sit band_lift above where the cases' old thumb-height ends were.
        let (a, b) = if a.x <= b.x { (a, b) } else { (b, a) };
        let (a, b) = (a + Vec2::new(0.0, t.band_lift), b + Vec2::new(0.0, t.band_lift));
        let th = touches_for_ends(a, b, &t);
        assert!(th[0].x >= 0.0 && th[1].x <= t.field_w, "thumbs on screen: {th:?}");
        let zone = t.touch_zone_height();
        assert!(th.iter().all(|p| p.y >= 0.0 && p.y <= zone), "thumbs in the touch zone: {th:?}");
        let mut sim = duel_plain();
        sim.set_touches(&th);
        run(&mut sim, 2);
        let v = sim.band_view();
        assert!((v.a - a).length() < 1e-4 && (v.b - b).length() < 1e-4, "{a:?} {b:?} -> {:?} {:?}", v.a, v.b);
    }
}

#[test]
fn a_thumb_at_the_wall_puts_its_end_at_the_wall() {
    let t = Tunables::default();
    // Left thumb at x = 0.
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.0, 0.3), Vec2::new(0.4, 0.3)]);
    run(&mut sim, 2);
    assert!(close(sim.band_view().a.x, t.band_x_min, 1e-5), "{:?}", sim.band_view().a);
    // Right thumb at x = field_w.
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.6, 0.3), Vec2::new(t.field_w, 0.3)]);
    run(&mut sim, 2);
    assert!(close(sim.band_view().b.x, t.band_x_max, 1e-5), "{:?}", sim.band_view().b);
    // In between, the end moves at twice the thumb's speed: monotonic and continuous.
    let mut last = -1.0f32;
    for i in 0..=18 {
        let x = i as f32 * 0.01;
        let mut sim = duel_plain();
        sim.set_touches(&[Vec2::new(x, 0.3), Vec2::new(0.6, 0.3)]);
        run(&mut sim, 2);
        let ax = sim.band_view().a.x;
        assert!(ax >= last - 1e-6, "end moved back at thumb x {x}: {ax} < {last}");
        last = ax;
    }
}

#[test]
fn band_ends_offset_and_clamped_into_field() {
    // No lift here: the lift would put thumbs at the floor well above the y clamp.
    let t = Tunables { band_offset: 0.0, band_lift: 0.0, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t.clone());
    // Thumbs at the very bottom corners: x clamps to 0.02/0.98 then width pulls in, y to r+0.02.
    sim.set_touches(&[Vec2::new(0.0, 0.0), Vec2::new(0.2, 0.0)]);
    run(&mut sim, 2);
    let v = sim.band_view();
    assert!(close(v.a.x, 0.02, 1e-5), "{:?}", v.a);
    assert!(close(v.a.y, t.ball_radius + 0.02, 1e-5));
    assert!(close(v.b.y, t.ball_radius + 0.02, 1e-5));
    // Ends sit band_lift above the thumbs; close thumbs give a min_width band.
    let t = Tunables::default();
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.4, 0.3), Vec2::new(0.6, 0.3)]);
    run(&mut sim, 2);
    assert!(close(sim.band_view().a.y, 0.3 + t.band_lift, 1e-5));
    assert!(close(sim.band_view().width, t.min_width, 1e-5));
    // Touches above the touch zone are pulled into it.
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.4, 1.5), Vec2::new(0.6, 1.5)]);
    run(&mut sim, 2);
    assert!(close(sim.band_view().a.y, 0.28 * 2.0 + t.band_lift, 1e-5));
    // The lift is clamped like everything else: ends never leave the top of the field.
    let t = Tunables { band_lift: 5.0, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t.clone());
    sim.set_touches(&[Vec2::new(0.4, 0.3), Vec2::new(0.6, 0.3)]);
    run(&mut sim, 2);
    assert!(close(sim.band_view().a.y, t.field_h - t.ball_radius, 1e-5));
}

#[test]
fn band_ends_sit_band_lift_above_the_inset_positions() {
    // Same thumbs with and without the lift: the ends differ by exactly the lift, in y only.
    let ends = |lift: f32, touches: [Vec2; 2]| {
        let t = Tunables { band_lift: lift, ..Tunables::default() };
        let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
        sim.set_touches(&touches);
        run(&mut sim, 2);
        let v = sim.band_view();
        (v.a, v.b)
    };
    for touches in [
        [Vec2::new(0.2, 0.1), Vec2::new(0.8, 0.1)],
        [Vec2::new(0.25, 0.1), Vec2::new(0.75, 0.3)],
        [Vec2::new(0.0, 0.2), Vec2::new(0.45, 0.2)],
        [Vec2::new(0.47, 0.2), Vec2::new(0.53, 0.2)],
    ] {
        let (a0, b0) = ends(0.0, touches);
        let (a1, b1) = ends(0.30, touches);
        assert!(close(a1.x, a0.x, 1e-5) && close(b1.x, b0.x, 1e-5), "x unchanged: {a0:?} {a1:?}");
        assert!(close(a1.y, a0.y + 0.30, 1e-5) && close(b1.y, b0.y + 0.30, 1e-5), "{a0:?}->{a1:?} {b0:?}->{b1:?}");
    }
}

#[test]
fn slack_band_view_reports_idle_sag_and_shape() {
    let mut sim = duel_plain();
    level_band(&mut sim, 0.5, 0.14);
    run(&mut sim, 2);
    let v = sim.band_view();
    assert_eq!(v.state, BandState::Slack);
    assert_eq!(v.points.len(), BAND_SAMPLES);
    assert_eq!(v.points[0], v.a);
    assert_eq!(*v.points.last().unwrap(), v.b);
    let mid = v.points[BAND_SAMPLES / 2];
    assert!(mid.y < v.a.y, "slack band sags");
    assert!(v.tension < 0.5);
    // Taut band is straight.
    level_band(&mut sim, 0.5, 0.5);
    run_secs(&mut sim, 0.2);
    let v = sim.band_view();
    assert_eq!(v.state, BandState::Taut);
    assert!(v.points.iter().all(|p| close(p.y, v.a.y, 1e-5)));
}

#[test]
fn no_tunnelling_at_max_speed_across_angles() {
    let r = Tunables::default().ball_radius;
    let (mut hits, mut trials) = (0, 0);
    for &dt in &[1.0f32 / 120.0, 1.0 / 60.0] {
        for &speed in &[3.2f32, 2.6] {
            for deg in (-75..=75).step_by(5) {
                for k in 0..9 {
                    let mut sim = duel_plain();
                    // Taut level band y=0.5 spanning 0.2..0.8.
                    sim.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
                    let ang = (deg as f32).to_radians();
                    let vel = Vec2::new(ang.sin(), -ang.cos()) * speed;
                    // Aim at x on the band by back-tracking from the crossing point.
                    let x_cross = 0.3 + 0.05 * k as f32;
                    let t_to = 0.5 / -vel.y;
                    let start = Vec2::new(x_cross - vel.x * t_to, 1.0);
                    if start.x < r || start.x > 1.0 - r {
                        continue; // would hit a wall first; covered elsewhere
                    }
                    sim.spawn_ball_at(1, start, vel, None);
                    trials += 1;
                    let mut prev = start;
                    for _ in 0..(1.2 / dt) as usize {
                        let ev = sim.step(dt);
                        if ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })) {
                            hits += 1;
                            break;
                        }
                        let Some(b) = sim.ball(1) else { break };
                        // Never cross the band line while over the band without bouncing.
                        assert!(
                            !(prev.y >= 0.5 && b.pos.y < 0.5 && (0.2..=0.8).contains(&b.pos.x)),
                            "tunnelled: deg {deg} speed {speed} k {k} dt {dt}: {prev:?} -> {:?}",
                            b.pos
                        );
                        prev = b.pos;
                    }
                }
            }
        }
    }
    assert!(trials > 500);
    assert!(hits * 10 > trials * 9, "nearly all trials must reach the band ({hits}/{trials})");
}

#[test]
fn no_tunnelling_on_tilted_band_and_caps() {
    let r = Tunables::default().ball_radius;
    // Low enough that both thumbs (band_offset outside the ends) fit in the touch zone.
    let a = Vec2::new(0.25, 0.3);
    let b = Vec2::new(0.75, 0.48);
    let d = (b - a).normalize();
    let n = Vec2::new(-d.y, d.x);
    let len = (b - a).length();
    let (mut hits, mut trials) = (0, 0);
    for &speed in &[3.2f32, 2.0] {
        for deg in (-60..=60).step_by(5) {
            for k in 0..=12 {
                let ang = (deg as f32).to_radians();
                let vel = Vec2::new(ang.sin(), -ang.cos()) * speed;
                // Target a point along the band (a little past the ends for cap hits).
                let along = -0.03 + (len + 0.06) * k as f32 / 12.0;
                let target = a + d * along + n * r;
                let start = target - vel * 0.2;
                // Must start clearly above the band, heading into it, inside the field.
                if n.dot(start - a) < r + 0.02 || vel.dot(n) >= 0.0 {
                    continue;
                }
                if start.y > 1.95 || start.x < r || start.x > 1.0 - r {
                    continue;
                }
                let mut sim = duel_plain();
                sim.set_touches(&touches_for(a, b));
                sim.spawn_ball_at(1, start, vel, None);
                trials += 1;
                let mut prev_dist = n.dot(start - a);
                for _ in 0..90 {
                    let ev = sim.step(DT);
                    if ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })) {
                        hits += 1;
                        break;
                    }
                    let Some(bl) = sim.ball(1) else { break };
                    let rel = bl.pos - a;
                    let s = d.dot(rel);
                    let dist = n.dot(rel);
                    assert!(
                        !((0.0..=len).contains(&s) && prev_dist >= 0.0 && dist < 0.0),
                        "tunnelled speed {speed} deg {deg} k {k}: s {s} dist {dist}"
                    );
                    prev_dist = dist;
                }
            }
        }
    }
    assert!(trials > 100 && hits * 10 > trials * 8, "hits {hits}/{trials}");
}

#[test]
fn wall_reflection_preserves_speed() {
    let mut sim = party_plain();
    sim.spawn_ball_at(1, Vec2::new(0.06, 1.0), Vec2::new(-1.0, -0.6), None);
    let before = sim.ball(1).unwrap().vel.length();
    let ev = run_secs(&mut sim, 0.2);
    assert!(first(&ev, |e| matches!(e, FieldEvent::WallBounce { .. })).is_some());
    let b = sim.ball(1).unwrap();
    assert!(b.vel.x > 0.0);
    assert!(close(b.vel.length(), before, 1e-4));
    // Right wall.
    let mut sim = party_plain();
    sim.spawn_ball_at(1, Vec2::new(0.94, 1.0), Vec2::new(1.2, 0.5), None);
    let before = sim.ball(1).unwrap().vel.length();
    run_secs(&mut sim, 0.2);
    let b = sim.ball(1).unwrap();
    assert!(b.vel.x < 0.0 && b.vel.y > 0.0, "sign of vy unchanged: {:?}", b.vel);
    assert!(close(b.vel.length(), before, 1e-4));
    // Very shallow wall hit: min vertical is enforced but speed and vy sign are kept.
    let mut sim = party_plain();
    sim.spawn_ball_at(1, Vec2::new(0.06, 1.0), Vec2::new(-1.0, -0.05), None);
    let before = sim.ball(1).unwrap().vel.length();
    run_secs(&mut sim, 0.2);
    let b = sim.ball(1).unwrap();
    assert!(b.vel.y < 0.0 && b.vel.y.abs() >= 0.25 * before - 1e-4);
    assert!(close(b.vel.length(), before, 1e-4));
}

#[test]
fn party_top_edge_is_a_wall_duel_top_edge_is_a_portal() {
    let mut sim = party_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.9), Vec2::new(0.0, 1.0), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(first(&ev, |e| matches!(e, FieldEvent::WallBounce { .. })).is_some());
    assert!(sim.ball(1).unwrap().vel.y < 0.0);
}

#[test]
fn duel_exit_emits_ball_exited_through_the_lane_with_x() {
    let mut sim = duel_plain();
    sim.spawn_ball_at(7, Vec2::new(0.3, 1.9), Vec2::new(0.4, 1.0), Some(1));
    let ev = run_secs(&mut sim, 0.5);
    let exit = first(&ev, |e| matches!(e, FieldEvent::BallExited { .. })).expect("exit");
    match exit {
        FieldEvent::BallExited { id, via: Exit::Lane { slot, x, .. }, velocity, power, last_hitter, .. } => {
            assert_eq!(*id, 7);
            assert_eq!(*slot, 1);
            assert!(*x > 0.3 && *x < 0.5, "x {x}");
            assert!(close(velocity.y, 1.0, 1e-4) && close(velocity.x, 0.4, 1e-4));
            assert!(!*power);
            assert_eq!(*last_hitter, Some(1));
        }
        other => panic!("{other:?}"),
    }
    assert!(sim.ball(7).is_none());
}

#[test]
fn ball_entry_rules() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    // Duel entry: x mirrored, heading rotated, power and last hitter kept.
    sim.spawn_ball(BallEntry::duel(3, 0.3, Vec2::new(0.4, 1.2), true, Some(1), &t));
    let b = sim.ball(3).unwrap();
    assert!(close(b.pos.x, 0.7, 1e-6) && close(b.pos.y, 2.0 - t.ball_radius, 1e-6));
    assert!(b.vel.y < 0.0 && b.vel.x < 0.0);
    assert!(close(b.vel.length(), Vec2::new(0.4, 1.2).length(), 1e-5));
    assert!(b.power && b.last_hitter == Some(1));
    // Heading clamped to 45 degrees of vertical.
    sim.spawn_ball(BallEntry::arriving(4, 0.5, Vec2::new(-2.0, -0.1), false, None));
    let b = sim.ball(4).unwrap();
    assert!(close(b.vel.x, -b.vel.y, 1e-4) && b.vel.y < 0.0);
    assert!(close(b.vel.length(), Vec2::new(2.0, 0.1).length(), 1e-4));
    // Drop-in.
    sim.spawn_ball(BallEntry::drop_in(5, 0.5, 0.0, t.respawn_speed));
    assert_eq!(sim.ball(5).unwrap().vel, Vec2::new(0.0, -t.respawn_speed));
}

#[test]
fn planets_bend_but_never_sink() {
    let layout = FieldLayout {
        mode: Mode::Duel,
        lanes: vec![1],
        seed: 0,
        mirror_wells: false,
        obstacles: false,
        planets: vec![Planet { pos: Vec2::new(0.5, 1.0), radius: 0.06, influence_radius: 0.28 }],
    };
    let mut sim = sim_with(layout, Tunables::default());
    sim.spawn_ball_at(1, Vec2::new(0.58, 1.5), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 0.6);
    assert!(first(&ev, |e| matches!(e, FieldEvent::PlanetBend { .. })).is_some());
    assert!(first(&ev, |e| matches!(e, FieldEvent::BallExited { .. })).is_none());
    assert!(sim.ball(1).unwrap().vel.x < -0.005, "bent toward the planet");
    // Straight through the centre: still no sink.
    let layout = FieldLayout {
        mode: Mode::Duel,
        lanes: vec![1],
        seed: 0,
        mirror_wells: false,
        obstacles: false,
        planets: vec![Planet { pos: Vec2::new(0.5, 1.0), radius: 0.06, influence_radius: 0.28 }],
    };
    let mut sim = sim_with(layout, Tunables::default());
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.5), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 1.0);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BallExited { .. })).is_none());
}

#[test]
fn a_placed_rock_sends_a_ball_back_at_its_own_speed_and_stays() {
    let mut sim = duel_plain();
    assert!(sim.place_bumper(5, Vec2::new(0.5, 1.0)));
    assert!(sim.place_bumper(6, Vec2::new(0.1, 1.5)));
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.3), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 0.5);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BumperHit { id: 1, by: 5 })).is_some());
    let b = sim.ball(1).unwrap();
    assert!(b.vel.y > 0.0, "reflected");
    assert!(close(b.vel.length(), 0.9, 1e-4), "{}", b.vel.length());
    assert_eq!(b.last_hitter, Some(5), "the bumper's owner gets goal credit");
    run_secs(&mut sim, 30.0);
    assert_eq!(sim.bumpers().len(), 2);
}

/// Moving the band back from a ball slows its return, and into it speeds it up: the band is
/// the one thing that changes a ball's speed.
#[test]
fn a_band_moving_away_slows_the_return() {
    let back = |speed: f32| {
        let mut sim = duel_plain();
        let at = |y: f32| [Vec2::new(0.1, y), Vec2::new(0.9, y)];
        sim.set_touches(&at(0.4));
        run_secs(&mut sim, 0.5);
        sim.spawn_ball_at(1, Vec2::new(0.5, 0.75), Vec2::new(0.0, -2.0), None);
        for i in 0..120 {
            sim.set_touches(&at(0.4 + speed * i as f32 * DT));
            if sim.step(DT).iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })) {
                return sim.ball(1).unwrap().vel.length();
            }
        }
        panic!("no bounce at {speed}");
    };
    let (away, still, into) = (back(-0.5), back(0.0), back(0.5));
    assert!(away < still - 0.15 && into > still + 0.15, "{away} {still} {into}");
}

#[test]
fn goal_line_concedes_free_ball_with_last_hitter() {
    let mut sim = duel_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.2), Vec2::new(0.0, -0.9), Some(4));
    let ev = run_secs(&mut sim, 0.5);
    assert!(matches!(
        first(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })),
        Some(FieldEvent::GoalConceded { id: 1, last_hitter: Some(4) })
    ));
    assert!(sim.ball(1).is_none());
}

#[test]
fn step_accumulates_fixed_substeps() {
    let mut sim = duel_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.5), Vec2::new(0.0, -0.9), None);
    // 7 frames of 1/60 are exactly 14 sub-steps.
    for _ in 0..7 {
        sim.step(1.0 / 60.0);
    }
    assert!(close(sim.ball(1).unwrap().pos.y, 1.5 - 0.9 * 14.0 / 120.0, 1e-4));
    // A 1 ms step is below one sub-step: nothing moves yet, remainder carries.
    let y = sim.ball(1).unwrap().pos.y;
    sim.step(0.001);
    assert_eq!(sim.ball(1).unwrap().pos.y, y);
}

#[test]
fn snapshot_serde_round_trip() {
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.6);
    run_secs(&mut sim, 0.2);
    sim.spawn_ball_at(2, Vec2::new(0.25, 1.25), Vec2::new(0.1, -0.7), Some(1));
    sim.place_bumper(3, Vec2::new(0.4, 1.1));
    let snap = sim.snapshot();
    assert_eq!(snap.balls.len(), 2);
    assert!(snap.band.is_some());
    assert_eq!(snap.rocks.rocks().count(), 1);
    assert!(snap.balls.iter().any(|b| b.held));
    let json = serde_json::to_string(&snap).unwrap();
    let back: FieldSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(snap, back);
    // Compactness sanity: tiny.
    assert!(json.len() < 600, "{} bytes", json.len());
}

#[test]
fn tunables_defaults_match_spec_and_round_trip() {
    let t = Tunables::default();
    assert_eq!(t.max_width, 0.60);
    assert_eq!(t.min_width, 0.14);
    assert_eq!(t.power_ref_width, 0.30);
    assert_eq!(t.min_ball_speed, 0.8);
    assert_eq!(t.min_vertical_frac, 0.45);
    assert_eq!(t.respawn_speed, 0.8);
    assert_eq!(t.band_lift, 0.05);
    assert_eq!(t.gravity_in, 1.6);
    assert_eq!(t.gravity_out, 0.4);
    assert_eq!(t.slack_width, 0.30);
    assert_eq!(t.bounce_gain, 1.04);
    assert_eq!(t.snap_rate, 4.0);
    assert_eq!(t.overcharge_gap, 0.33);
    assert_eq!(t.overcharge_time, 0.4);
    assert_eq!(t.split_angle_deg, 10.0);
    assert_eq!(t.well_influence_small, 0.28);
    assert_eq!(t.well_influence_large, 0.20);
    assert_eq!(t.lives, 3);
    assert!(close(t.sim_step, 1.0 / 120.0, 1e-9));
    let json = serde_json::to_string(&t).unwrap();
    assert_eq!(t, serde_json::from_str::<Tunables>(&json).unwrap());
    // Partial JSON falls back to the defaults.
    let partial: Tunables = serde_json::from_str(r#"{"max_width":0.5}"#).unwrap();
    assert_eq!(partial.max_width, 0.5);
    assert_eq!(partial.slack_width, 0.30);
    assert_eq!(partial.min_width, 0.14);
    assert_eq!(partial.power_ref_width, 0.30);
    assert_eq!(partial.overcharge_gap, 0.33);
    assert_eq!(partial.overcharge_time, 0.4);
    assert_eq!(partial.split_angle_deg, 10.0);
    assert_eq!(partial.min_ball_speed, 0.8);
    assert_eq!(partial.band_lift, 0.05);
    assert_eq!(partial.gravity_in, 1.6);
    assert_eq!(partial.gravity_out, 0.4);
}

// ---- continuous speed floor, shot angle and slingshot gravity -----------------------

fn vy_frac(v: Vec2) -> f32 {
    v.y / v.length()
}

#[test]
fn a_nearly_level_ball_is_tilted_upfield_within_one_substep() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    // vy / speed = 0.1, going up.
    let speed = 1.2;
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.0), Vec2::new(speed * 0.995, speed * 0.1), None);
    run(&mut sim, 1);
    let v = sim.ball(1).unwrap().vel;
    assert!(vy_frac(v) >= t.min_vertical_frac - 1e-4, "{v:?}");
    assert!(close(v.length(), speed, 1e-4), "speed kept: {v:?}");
    assert!(v.x > 0.0, "still heading right: {v:?}");
    // The same going down keeps going down, and an exactly level ball goes up.
    let mut sim = duel_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.0), Vec2::new(-speed * 0.995, -speed * 0.1), None);
    sim.spawn_ball_at(2, Vec2::new(0.3, 1.0), Vec2::new(speed, 0.0), None);
    run(&mut sim, 1);
    let (down, level) = (sim.ball(1).unwrap().vel, sim.ball(2).unwrap().vel);
    assert!(-vy_frac(down) >= t.min_vertical_frac - 1e-4 && down.x < 0.0, "{down:?}");
    assert!(vy_frac(level) >= t.min_vertical_frac - 1e-4, "{level:?}");
}

#[test]
fn a_planet_never_bends_a_ball_below_the_min_angle() {
    let t = Tunables::default();
    let layout = FieldLayout {
        mode: Mode::Duel,
        lanes: vec![1],
        seed: 0,
        mirror_wells: false,
        obstacles: false,
        planets: vec![Planet { pos: Vec2::new(0.5, 1.0), radius: 0.06, influence_radius: 0.28 }],
    };
    for k in 0..12 {
        let mut sim = sim_with(layout.clone(), t.clone());
        // Shallow shots across the planet, from both sides, up and down.
        let side = if k % 2 == 0 { 1.0 } else { -1.0 };
        let vy: f32 = if k % 4 < 2 { 0.46 } else { -0.46 };
        let off = 0.02 + 0.015 * k as f32;
        sim.spawn_ball_at(1, Vec2::new(0.5 - side * 0.25, 1.0 - vy.signum() * off), Vec2::new(side * 0.9, vy), None);
        for _ in 0..(1.2 / DT) as usize {
            sim.step(DT);
            let Some(b) = sim.ball(1) else { break };
            assert!(b.vel.y.abs() / b.vel.length() >= t.min_vertical_frac - 1e-4, "k {k}: {:?}", b.vel);
        }
    }
}

#[test]
fn a_slow_free_ball_is_lifted_to_the_speed_floor_in_one_substep() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.0), Vec2::new(0.1, 0.28), None);
    sim.spawn_ball_at(2, Vec2::new(0.3, 1.0), Vec2::new(-0.1, -0.28), None);
    sim.spawn_ball_at(3, Vec2::new(0.7, 1.0), Vec2::new(0.0, 0.0), None);
    run(&mut sim, 1);
    for id in [1, 2, 3] {
        let v = sim.ball(id).unwrap().vel;
        assert!(close(v.length(), t.min_ball_speed, 1e-4), "ball {id}: {v:?}");
        assert!(vy_frac(v).abs() >= t.min_vertical_frac - 1e-4);
    }
    // Direction kept where it had one.
    let v = sim.ball(1).unwrap().vel;
    assert!(v.x > 0.0 && v.y > 0.0);
    assert!(sim.ball(2).unwrap().vel.y < 0.0);
    assert!(sim.ball(3).unwrap().vel.y > 0.0, "a still ball goes upfield");
    // Faster balls are not touched.
    let mut sim = duel_plain();
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.0), Vec2::new(0.3, 1.2), None);
    run(&mut sim, 1);
    assert_eq!(sim.ball(1).unwrap().vel, Vec2::new(0.3, 1.2));
}

#[test]
fn a_held_ball_is_exempt_from_the_floor_and_the_angle() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -1.0);
    for _ in 0..30 {
        run(&mut sim, 10);
        let b = sim.ball(1).unwrap();
        assert!(b.is_held());
        if sim.band_view().sag > 0.0 && b.vel.length() < 1e-6 {
            break;
        }
    }
    let b = sim.ball(1).unwrap();
    assert!(b.is_held());
    assert!(b.vel.length() < t.min_ball_speed, "held ball not sped up: {:?}", b.vel);
    run(&mut sim, 10);
    assert!(sim.ball(1).unwrap().is_held());
    assert!(sim.ball(1).unwrap().vel.length() < t.min_ball_speed);
}

#[test]
fn a_taut_bounce_never_leaves_the_ball_slower_than_the_floor() {
    // Covered by the band floor test above; here the angle too, after a wall and a band.
    let t = Tunables { slack_width: 0.2, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t.clone());
    level_band(&mut sim, 0.4, 0.6);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -0.5), None);
    let mut bounced = false;
    for _ in 0..(1.0 / DT) as usize {
        let ev = sim.step(DT);
        bounced |= ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. }));
        let v = sim.ball(1).unwrap().vel;
        assert!(v.length() >= t.min_ball_speed - 1e-4, "{v:?}");
    }
    assert!(bounced);
}

#[test]
fn a_ball_passing_a_planet_leaves_faster_than_it_arrived() {
    let t = Tunables::default();
    let planet = Vec2::new(0.5, 1.0);
    let infl = 0.28;
    let layout = FieldLayout {
        mode: Mode::Duel,
        lanes: vec![1],
        seed: 0,
        mirror_wells: false,
        obstacles: false,
        planets: vec![Planet { pos: planet, radius: 0.06, influence_radius: infl }],
    };
    let flyby = |gain_in: f32, gain_out: f32, off: f32| {
        let tun = Tunables { gravity_in: gain_in, gravity_out: gain_out, ..t.clone() };
        let mut sim = sim_with(layout.clone(), tun);
        // Upfield, passing to one side of the planet.
        sim.spawn_ball_at(1, Vec2::new(0.5 + off, 0.55), Vec2::new(0.0, 1.0), None);
        let (mut vin, mut vout) = (None, None);
        for _ in 0..(2.0 / DT) as usize {
            sim.step(DT);
            let Some(b) = sim.ball(1) else { break };
            if (b.pos - planet).length() < infl {
                vin.get_or_insert(b.vel.length());
                vout = Some(b.vel.length());
            }
        }
        (vin.expect("entered the planet's range"), vout.unwrap())
    };
    for off in [0.06, 0.10, 0.15, -0.08, -0.12] {
        let (vin, vout) = flyby(t.gravity_in, t.gravity_out, off);
        assert!(vout > vin + 0.03, "off {off}: in {vin} out {vout}");
        // Without the asymmetry a flyby gives (almost) nothing back.
        let (vin1, vout1) = flyby(1.0, 1.0, off);
        assert!(vout - vin > (vout1 - vin1) + 0.03, "off {off}: slingshot {} vs plain {}", vout - vin, vout1 - vin1);
    }
}

#[test]
fn a_ball_released_between_two_planets_leaves_through_the_top_portal() {
    // (Matches no longer have planets, but fixed planets are still a layout hook; this keeps
    // the slingshot's "never held between two attractors" property under test.)
    use rand::{Rng, SeedableRng};
    let t = Tunables::default();
    let mut rng = rand_pcg::Pcg64Mcg::seed_from_u64(0x51_1A6);
    let mut worst = 0.0f32;
    for seed in 0..40u64 {
        let mut jit = rand_pcg::Pcg64Mcg::seed_from_u64(seed);
        let mut layout = FieldLayout::new(Mode::Duel, vec![1]);
        let a = Vec2::new(0.3 + jit.gen_range(-0.06..=0.06), 1.3 + jit.gen_range(-0.08..=0.08));
        let b = Vec2::new(0.7 + jit.gen_range(-0.06..=0.06), 1.6 + jit.gen_range(-0.08..=0.08));
        layout.planets = vec![
            Planet { pos: a, radius: t.planet_radius, influence_radius: t.influence_for(2) },
            Planet { pos: b, radius: t.planet_radius, influence_radius: t.influence_for(2) },
        ];
        for _ in 0..20 {
            let mut sim = sim_with(layout.clone(), t.clone());
            // Anywhere on or around the segment between the planets.
            let s = rng.gen_range(0.0..=1.0f32);
            let pos = a.lerp(b, s) + Vec2::new(rng.gen_range(-0.06..=0.06), rng.gen_range(-0.06..=0.06));
            // Released upfield at any heading within 80 degrees of vertical, at 0.3 to
            // 1.6 /s (the slow ones are lifted to the speed floor).
            let ang = rng.gen_range(-80.0f32..=80.0).to_radians();
            let vel = Vec2::new(ang.sin(), ang.cos()) * rng.gen_range(0.3..=1.6);
            sim.spawn_ball_at(1, pos, vel, None);
            let mut exited = None;
            for k in 0..(5.0 / DT) as usize {
                let ev = sim.step(DT);
                if ev.iter().any(|e| matches!(e, FieldEvent::BallExited { via: Exit::Lane { .. }, .. })) {
                    exited = Some(k as f32 * DT);
                    break;
                }
            }
            let secs = exited.unwrap_or_else(|| {
                panic!("seed {seed} pos {pos:?} vel {vel:?}: still on the field after 5 s at {:?}", sim.ball(1).map(|b| (b.pos, b.vel)))
            });
            worst = worst.max(secs);
        }
    }
    eprintln!("slowest exit: {worst:.2} s");
}

// ---- band zones: catch below 0.21, taut above it, fire past slack_width ----

#[test]
fn a_band_catches_below_the_catch_threshold_and_bounces_above_it() {
    assert!(close(Tunables::default().catch_width(), 0.21, 1e-6));
    // Just above the threshold: taut, bounces, no catch.
    let mut sim = duel_plain();
    level_band(&mut sim, 0.5, 0.211);
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -0.8), None);
    let ev = run_secs(&mut sim, 0.6);
    assert!(first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })).is_some());
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_none());
    assert_eq!(sim.band_state(), BandState::Taut);
    // Just below the threshold it catches, even though wider than the clamp.
    let mut sim = duel_plain();
    let ev = catch_ball(&mut sim, 0.5, 0.209, -0.8);
    assert!(first(&ev, |e| matches!(e, FieldEvent::Caught { .. })).is_some());
    assert_eq!(sim.band_state(), BandState::Holding);
}

#[test]
fn a_held_ball_fires_only_past_slack_width() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, t.min_width, -0.5);
    let mut w = t.min_width;
    let mut fired = false;
    while w < 0.25 {
        w += 0.5 * DT;
        level_band(&mut sim, 0.5, w);
        fired |= sim.step(DT).iter().any(|e| matches!(e, FieldEvent::Fired { .. }));
    }
    assert!(!fired, "no fire at width 0.25");
    assert_eq!(sim.band_state(), BandState::Holding);
    while w < t.slack_width + 0.05 {
        w += 0.5 * DT;
        level_band(&mut sim, 0.5, w);
        fired |= sim.step(DT).iter().any(|e| matches!(e, FieldEvent::Fired { .. }));
    }
    assert!(fired, "fires once past slack_width");
}

#[test]
fn a_narrow_taut_bounce_is_no_stronger_than_a_reference_width_one() {
    let bounce_speed = |width: f32| {
        let t = Tunables { min_ball_speed: 0.0, ..Tunables::default() };
        let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
        level_band(&mut sim, 0.4, width);
        sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -0.5), None);
        let ev = run_secs(&mut sim, 1.0);
        match first(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })) {
            Some(FieldEvent::BandBounce { speed, .. }) => *speed,
            _ => panic!("no bounce at width {width}"),
        }
    };
    assert!(close(bounce_speed(0.22), bounce_speed(0.30), 1e-3));
}
