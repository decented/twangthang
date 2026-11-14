//! Handicap: free balls run on `h x dt`; everything else stays real-time
//! and every speed stays in true units.
mod common;
use common::*;
use twang_core::*;

fn hsim(tenths: u8) -> FieldSim {
    let mut s = duel_plain();
    s.set_handicap(tenths);
    s
}

fn first<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> Option<&FieldEvent> {
    ev.iter().find(|e| f(e))
}

#[test]
fn the_handicap_defaults_to_one_and_is_clamped() {
    let mut s = duel_plain();
    assert_eq!(s.handicap(), 10);
    s.set_handicap(2);
    assert_eq!(s.handicap(), 5);
    s.set_handicap(99);
    assert_eq!(s.handicap(), 15);
    s.set_handicap(12);
    assert_eq!(s.handicap(), 12);
}

#[test]
fn a_free_ball_travels_h_times_as_far_at_the_same_true_velocity() {
    let vel = Vec2::new(0.0, 0.8);
    let dist = |tenths: u8| {
        let mut s = hsim(tenths);
        s.spawn_ball_at(1, Vec2::new(0.5, 0.4), vel, None);
        run_secs(&mut s, 0.8);
        let b = s.ball(1).unwrap();
        assert!(close(b.vel.length(), 0.8, 1e-5), "velocity is never scaled: {:?}", b.vel);
        b.pos.y - 0.4
    };
    let d1 = dist(10);
    assert!(close(d1, 0.64, 2e-3), "{d1}");
    assert!(close(dist(15), 1.5 * d1, 2e-3), "{}", dist(15));
    assert!(close(dist(5), 0.5 * d1, 2e-3), "{}", dist(5));
    assert!(close(dist(12), 1.2 * d1, 2e-3));
}

#[test]
fn handicap_ten_is_bit_identical_to_the_default() {
    let run = |set: bool| {
        let mut s = duel_plain();
        if set {
            s.set_handicap(10);
        }
        s.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
        s.spawn_ball_at(1, Vec2::new(0.4, 1.2), Vec2::new(0.3, -0.9), None);
        run_secs(&mut s, 1.5);
        (s.ball(1).unwrap().pos, s.ball(1).unwrap().vel)
    };
    assert_eq!(run(false), run(true));
}

#[test]
fn a_held_ball_snaps_the_band_after_hold_snap_of_real_time_whatever_h() {
    for tenths in [5u8, 10, 15] {
        let mut s = hsim(tenths);
        catch_ball(&mut s, 0.5, 0.14, -0.5);
        let mut steps = 0;
        let mut snapped = false;
        while steps < 400 && !snapped {
            snapped = first(&s.step(DT), |e| {
                matches!(e, FieldEvent::BandSnapped { reason: SnapReason::Held, .. })
            })
            .is_some();
            steps += 1;
        }
        assert!(snapped, "h {tenths}");
        // 2.0 s = 240 steps from the catch (the catch step itself already counts one).
        assert!((238..=242).contains(&steps), "h {tenths}: snapped after {steps} steps");
    }
}

#[test]
fn the_hold_charge_runs_in_real_time_whatever_h() {
    for tenths in [5u8, 10, 15] {
        let mut s = hsim(tenths);
        catch_ball(&mut s, 0.5, 0.14, -0.5);
        run_secs(&mut s, 0.75);
        let c = s.band_view().hold_charge;
        assert!(close(c, 0.5, 0.02), "h {tenths}: charge {c}");
    }
}

#[test]
fn the_band_moves_in_real_time_so_widen_rate_and_snap_ignore_h() {
    let snap_steps = |tenths: u8| {
        let mut s = hsim(tenths);
        catch_ball(&mut s, 0.5, 0.14, -0.5);
        let ev = widen_at(&mut s, 0.5, 0.2, 6.0, 1.0);
        assert!(first(&ev, |e| matches!(e, FieldEvent::Snapped { .. })).is_some(), "h {tenths}");
        ev.len()
    };
    // A hard yank snaps at every handicap, after the same band motion.
    let n10 = snap_steps(10);
    assert_eq!(snap_steps(5), n10);
    assert_eq!(snap_steps(15), n10);
}

#[test]
fn a_bumper_lives_bumper_lifetime_of_real_time_whatever_h() {
    for tenths in [5u8, 10, 15] {
        let mut s = hsim(tenths);
        assert!(s.place_bumper(1, Vec2::new(0.5, 1.0)));
        let ttl = Tunables::default().bumper_lifetime;
        let ev = run_secs(&mut s, ttl - 0.1);
        assert!(first(&ev, |e| matches!(e, FieldEvent::BumperExpired { .. })).is_none(), "h {tenths}");
        let ev = run_secs(&mut s, 0.2);
        assert!(first(&ev, |e| matches!(e, FieldEvent::BumperExpired { .. })).is_some(), "h {tenths}");
    }
}

#[test]
fn an_exiting_ball_carries_its_true_velocity() {
    for tenths in [5u8, 15] {
        let mut s = hsim(tenths);
        s.spawn_ball_at(7, Vec2::new(0.3, 1.9), Vec2::new(0.4, 1.0), Some(1));
        let ev = run_secs(&mut s, 1.0);
        match first(&ev, |e| matches!(e, FieldEvent::BallExited { .. })).expect("exit") {
            FieldEvent::BallExited { velocity, .. } => {
                assert!(close(velocity.y, 1.0, 1e-4) && close(velocity.x, 0.4, 1e-4), "h {tenths}: {velocity:?}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn bounce_and_fire_speeds_are_the_same_at_any_h() {
    let bounce = |tenths: u8| {
        let t = Tunables { power_ref_width: 0.6, ..Tunables::default() };
        let mut s = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
        s.set_handicap(tenths);
        s.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
        s.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.3, -0.9), None);
        run_secs(&mut s, 0.6);
        s.ball(1).unwrap().vel
    };
    let v = bounce(10);
    for tenths in [5u8, 15] {
        let w = bounce(tenths);
        assert!(close(w.x, v.x, 1e-4) && close(w.y, v.y, 1e-4), "h {tenths}: {w:?} vs {v:?}");
    }
}

#[test]
fn no_tunnelling_at_h_1_5_and_max_speed_across_angles() {
    let r = Tunables::default().ball_radius;
    let (mut hits, mut trials) = (0, 0);
    for &tenths in &[15u8, 5] {
        for &dt in &[1.0f32 / 120.0, 1.0 / 60.0] {
            for &speed in &[3.2f32, 2.6] {
                for deg in (-75..=75).step_by(5) {
                    for k in 0..9 {
                        let mut sim = hsim(tenths);
                        sim.set_touches(&touches_for(Vec2::new(0.2, 0.5), Vec2::new(0.8, 0.5)));
                        let ang = (deg as f32).to_radians();
                        let vel = Vec2::new(ang.sin(), -ang.cos()) * speed;
                        let x_cross = 0.3 + 0.05 * k as f32;
                        let t_to = 0.5 / -vel.y;
                        let start = Vec2::new(x_cross - vel.x * t_to, 1.0);
                        if start.x < r || start.x > 1.0 - r {
                            continue;
                        }
                        sim.spawn_ball_at(1, start, vel, None);
                        trials += 1;
                        let mut prev = start;
                        for _ in 0..(2.5 / dt) as usize {
                            let ev = sim.step(dt);
                            if ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })) {
                                hits += 1;
                                break;
                            }
                            let Some(b) = sim.ball(1) else { break };
                            assert!(
                                !(prev.y >= 0.5 && b.pos.y < 0.5 && (0.2..=0.8).contains(&b.pos.x)),
                                "tunnelled: h {tenths} deg {deg} speed {speed} k {k} dt {dt}: {prev:?} -> {:?}",
                                b.pos
                            );
                            prev = b.pos;
                        }
                    }
                }
            }
        }
    }
    assert!(trials > 1000);
    assert!(hits * 10 > trials * 9, "nearly all trials must reach the band ({hits}/{trials})");
}

#[test]
fn no_tunnelling_on_a_tilted_and_a_rising_band_at_h_1_5() {
    let r = Tunables::default().ball_radius;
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
                let along = -0.03 + (len + 0.06) * k as f32 / 12.0;
                let target = a + d * along + n * r;
                let start = target - vel * 0.2;
                if n.dot(start - a) < r + 0.02 || vel.dot(n) >= 0.0 || start.y > 1.95 || start.x < r || start.x > 1.0 - r {
                    continue;
                }
                let mut sim = hsim(15);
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
                    let (s, dist) = (d.dot(rel), n.dot(rel));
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

    // A band rising into a falling ball, at h = 1.5 and max speed.
    for k in 0..9 {
        let mut sim = hsim(15);
        let mut y = 0.3;
        sim.spawn_ball_at(1, Vec2::new(0.3 + 0.05 * k as f32, 1.0), Vec2::new(0.0, -2.6), None);
        let mut bounced = false;
        for _ in 0..180 {
            y += 0.6 * DT;
            sim.set_touches(&touches_for(Vec2::new(0.2, y), Vec2::new(0.8, y)));
            let ev = sim.step(DT);
            if ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })) {
                bounced = true;
                break;
            }
            if let Some(bl) = sim.ball(1) {
                assert!(bl.pos.y > y - 0.02, "k {k}: ball {:?} fell through the rising band at y {y}", bl.pos);
            }
        }
        assert!(bounced, "k {k}");
    }
}

#[test]
fn gravity_bends_the_same_path_at_any_h_sampled_at_h_scaled_times() {
    // A finer step than the game's, so the Euler error is small next to the bend.
    const STEP: f32 = 1.0 / 960.0;
    let layout = || FieldLayout {
        mode: Mode::Duel,
        lanes: vec![1],
        seed: 0,
        mirror_wells: false,
        obstacles: false,
        planets: vec![Planet { pos: Vec2::new(0.5, 1.0), radius: 0.06, influence_radius: 0.28 }],
    };
    let at = |tenths: u8, secs: f32| {
        let mut s = sim_with(layout(), Tunables { sim_step: STEP, ..Tunables::default() });
        s.set_handicap(tenths);
        s.spawn_ball_at(1, Vec2::new(0.58, 1.5), Vec2::new(0.0, -0.9), None);
        for _ in 0..(secs / STEP).round() as usize {
            s.step(STEP);
        }
        let b = s.ball(1).unwrap();
        (b.pos, b.vel)
    };
    // Real time t at handicap h is the h=1 path at time h*t.
    for (tenths, t_h, t_1) in [(15u8, 0.4f32, 0.6f32), (15, 0.6, 0.9), (5, 0.8, 0.4), (5, 1.2, 0.6), (12, 0.5, 0.6)] {
        let (p_h, v_h) = at(tenths, t_h);
        let (p_1, v_1) = at(10, t_1);
        assert!((p_h - p_1).length() < 2e-3, "h {tenths} t {t_h}: {p_h:?} vs {p_1:?}");
        // Velocity changes fast near the planet: allow the Euler step difference.
        assert!((v_h - v_1).length() < 8e-3, "h {tenths} t {t_h}: {v_h:?} vs {v_1:?}");
    }
    let (p, _) = at(15, 0.6);
    assert!(p.x < 0.575, "the flyby really bends the ball: {p:?}");
}
