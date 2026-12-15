//! Level fixtures (Climb): static bumpers, target rings and fixed wells. Each is
//! additive: a field without them is unchanged.
mod common;
use common::*;
use twang_core::*;

fn extras(e: FieldExtras) -> FieldSim {
    let mut sim = duel_plain();
    sim.set_extras(e);
    sim
}

fn count(ev: &[FieldEvent], f: impl Fn(&FieldEvent) -> bool) -> usize {
    ev.iter().filter(|e| f(e)).count()
}

#[test]
fn a_static_bumper_reflects_exactly_like_a_ghosts() {
    let t = Tunables::default();
    // The same ball, the same spot: once off a ghost's bumper, once off a static one of the same size.
    let mut ghost = duel_plain();
    ghost.place_bumper(5, Vec2::new(0.5, 1.0));
    let mut fixed = extras(FieldExtras {
        bumpers: vec![StaticBumper::still(Vec2::new(0.5, 1.0), t.bumper_radius)],
        ..FieldExtras::default()
    });
    for s in [&mut ghost, &mut fixed] {
        s.spawn_ball_at(1, Vec2::new(0.52, 1.3), Vec2::new(0.1, -0.9), None);
    }
    let eg = run_secs(&mut ghost, 0.5);
    let ef = run_secs(&mut fixed, 0.5);
    assert_eq!(count(&eg, |e| matches!(e, FieldEvent::BumperHit { .. })), 1);
    assert_eq!(
        count(&ef, |e| matches!(
            e,
            FieldEvent::StaticBumperHit { id: 1, bumper: 0 }
        )),
        1
    );
    assert_eq!(
        count(&ef, |e| matches!(e, FieldEvent::BumperHit { .. })),
        0,
        "no owner, no ghost event"
    );
    let (a, b) = (ghost.ball(1).unwrap(), fixed.ball(1).unwrap());
    assert_eq!((a.pos, a.vel), (b.pos, b.vel), "identical physics");
    assert!(
        b.vel.y > 0.0 && close(b.vel.length(), 0.9055 * t.bumper_gain, 1e-3),
        "{:?}",
        b.vel
    );
    assert_eq!(b.last_hitter, None);
    // It never expires.
    run_secs(&mut fixed, 20.0);
    assert_eq!(fixed.extras().bumpers.len(), 1);
}

#[test]
fn a_bigger_static_bumper_has_a_bigger_reach() {
    let mut small = extras(FieldExtras {
        bumpers: vec![StaticBumper::still(Vec2::new(0.5, 1.0), 0.03)],
        ..FieldExtras::default()
    });
    let mut big = extras(FieldExtras {
        bumpers: vec![StaticBumper::still(Vec2::new(0.5, 1.0), 0.12)],
        ..FieldExtras::default()
    });
    for s in [&mut small, &mut big] {
        // Passes 0.14 beside the centre: clear of the small one, into the big one.
        s.spawn_ball_at(1, Vec2::new(0.64, 1.3), Vec2::new(0.0, -0.9), None);
    }
    let hits = |s: &mut FieldSim| {
        count(&run_secs(s, 0.6), |e| {
            matches!(e, FieldEvent::StaticBumperHit { .. })
        })
    };
    assert_eq!((hits(&mut small), hits(&mut big)), (0, 1));
}

fn ring_sim(ring: TargetRing) -> FieldSim {
    extras(FieldExtras {
        rings: vec![ring],
        ..FieldExtras::default()
    })
}

#[test]
fn a_ring_fires_once_per_pass_and_again_on_a_second_pass() {
    let mut sim = ring_sim(TargetRing::still(7, Vec2::new(0.5, 1.2), 0.08));
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.6), Vec2::new(0.0, -0.4), None);
    let ev = run_secs(&mut sim, 1.2);
    assert_eq!(
        count(&ev, |e| matches!(
            e,
            FieldEvent::TargetHit { id: 7, ball: 1 }
        )),
        1,
        "once, however long it is inside"
    );
    // The ball is gone (goal); a new one passing later fires again.
    sim.spawn_ball_at(2, Vec2::new(0.52, 1.6), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 1.0);
    assert_eq!(
        count(&ev, |e| matches!(
            e,
            FieldEvent::TargetHit { id: 7, ball: 2 }
        )),
        1
    );
    // A ball that goes in, out and in again counts twice.
    let mut sim = ring_sim(TargetRing::still(7, Vec2::new(0.5, 1.2), 0.05));
    sim.spawn_ball_at(3, Vec2::new(0.5, 1.4), Vec2::new(0.0, -0.9), None);
    let mut n = count(&run_secs(&mut sim, 0.5), |e| {
        matches!(e, FieldEvent::TargetHit { .. })
    });
    assert_eq!(n, 1);
    sim.spawn_ball_at(3, Vec2::new(0.5, 1.0), Vec2::new(0.0, 0.9), None);
    n += count(&run_secs(&mut sim, 0.5), |e| {
        matches!(e, FieldEvent::TargetHit { .. })
    });
    assert_eq!(n, 2);
}

#[test]
fn a_ball_that_misses_the_ring_fires_nothing_and_the_ring_does_not_deflect() {
    let mut sim = ring_sim(TargetRing::still(1, Vec2::new(0.5, 1.2), 0.05));
    sim.spawn_ball_at(1, Vec2::new(0.7, 1.6), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 0.6);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::TargetHit { .. })), 0);
    sim.spawn_ball_at(2, Vec2::new(0.5, 1.6), Vec2::new(0.0, -0.9), None);
    run_secs(&mut sim, 0.2);
    assert_eq!(
        sim.ball(2).unwrap().vel,
        Vec2::new(0.0, -0.9),
        "a sensor, not a wall"
    );
}

#[test]
fn a_fast_ball_cannot_tunnel_through_a_ring() {
    let t = Tunables {
        max_ball_speed: 9.0,
        ..Tunables::default()
    };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
    sim.set_extras(FieldExtras {
        rings: vec![TargetRing::still(2, Vec2::new(0.5, 1.2), 0.02)],
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.9), Vec2::new(0.0, -8.0), None);
    let ev = run_secs(&mut sim, 0.4);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::TargetHit { .. })), 1);
}

#[test]
fn a_moving_ring_follows_its_path() {
    let line = TargetRing {
        id: 1,
        pos: Vec2::new(0.2, 1.2),
        radius: 0.05,
        path: RingPath::Line {
            to: Vec2::new(0.8, 1.2),
            period: 4.0,
        },
    };
    assert_eq!(line.pos_at(0.0), Vec2::new(0.2, 1.2));
    assert!(
        (line.pos_at(2.0) - Vec2::new(0.8, 1.2)).length() < 1e-5,
        "far end at half a period"
    );
    assert!(
        (line.pos_at(1.0) - Vec2::new(0.5, 1.2)).length() < 1e-5,
        "middle at a quarter"
    );
    assert!((line.pos_at(4.0) - line.pos).length() < 1e-5, "and back");
    let circle = TargetRing {
        id: 2,
        pos: Vec2::new(0.7, 1.2),
        radius: 0.05,
        path: RingPath::Circle {
            radius: 0.2,
            period: 8.0,
        },
    };
    for k in 0..16 {
        let p = circle.pos_at(k as f64 * 0.5);
        assert!(
            ((p - Vec2::new(0.5, 1.2)).length() - 0.2).abs() < 1e-5,
            "on the circle at {k}"
        );
    }
    assert!(
        (circle.pos_at(4.0) - Vec2::new(0.3, 1.2)).length() < 1e-4,
        "half a lap round"
    );
    // The sim reports it where it is now, and a ball meets it where it is, not where it began.
    let mut sim = ring_sim(line);
    assert!(close(sim.rings_at(0.0)[0].1.x, 0.2, 1e-5));
    run_secs(&mut sim, 2.0);
    let (_, p, r) = sim.rings_at(sim.time())[0];
    assert!((p.x - 0.8).abs() < 0.01 && r == 0.05, "{p:?}");
    let mut sim = ring_sim(line);
    run_secs(&mut sim, 2.0);
    sim.spawn_ball_at(1, Vec2::new(0.8, 1.25), Vec2::new(0.0, -0.9), None);
    assert_eq!(
        count(&run_secs(&mut sim, 0.3), |e| matches!(
            e,
            FieldEvent::TargetHit { .. }
        )),
        1,
        "it was there"
    );
    let mut sim = ring_sim(line);
    run_secs(&mut sim, 2.0);
    sim.spawn_ball_at(1, Vec2::new(0.2, 1.25), Vec2::new(0.0, -0.9), None);
    assert_eq!(
        count(&run_secs(&mut sim, 0.3), |e| matches!(
            e,
            FieldEvent::TargetHit { .. }
        )),
        0,
        "and no longer here"
    );
}

#[test]
fn a_fixed_well_bends_a_ball_like_a_scheduled_one_and_is_always_there() {
    let well = FixedWell {
        pos: Vec2::new(0.5, 1.2),
    };
    let mut sim = extras(FieldExtras {
        wells: vec![well],
        ..FieldExtras::default()
    });
    for t in [0.0, 1.0, 50.0, 1000.0] {
        let w = sim.wells_at(t);
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].pos, w[0].fade), (well.pos, 1.0));
    }
    // A ball passing beside it is pulled towards it.
    let mut plain = duel_plain();
    for s in [&mut sim, &mut plain] {
        s.spawn_ball_at(1, Vec2::new(0.6, 1.5), Vec2::new(0.0, -0.8), None);
    }
    let ev = run_secs(&mut sim, 0.4);
    run_secs(&mut plain, 0.4);
    assert!(count(&ev, |e| matches!(e, FieldEvent::WellBend { id: 1 })) >= 1);
    assert!(
        sim.ball(1).unwrap().vel.x < -0.01,
        "pulled towards the well: {:?}",
        sim.ball(1).unwrap().vel
    );
    assert_eq!(plain.ball(1).unwrap().vel.x, 0.0);
    // Setting new extras replaces the old ones; none puts the field back.
    sim.set_extras(FieldExtras::default());
    assert!(sim.wells().is_empty() && sim.extras().is_empty());
}

/// `must_touch`: a ball a bumper sends straight back does not leave until the band has had it;
/// without it (every other field) it goes out as ever.
#[test]
fn a_must_touch_field_keeps_a_ball_until_the_band_has_had_it() {
    let field = |must_touch| {
        let mut s = extras(FieldExtras {
            bumpers: vec![StaticBumper::still(Vec2::new(0.5, 1.3), 0.06)],
            must_touch,
            ..FieldExtras::default()
        });
        s.spawn_ball_at(1, Vec2::new(0.5, 1.8), Vec2::new(0.0, -0.9), None);
        s
    };
    let exits = |ev: &[FieldEvent]| count(ev, |e| matches!(e, FieldEvent::BallExited { .. }));
    assert_eq!(exits(&run_secs(&mut field(false), 10.0)), 1);
    let mut s = field(true);
    let ev = run_secs(&mut s, 20.0);
    assert_eq!(exits(&ev), 0);
    assert_eq!(
        count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })),
        1,
        "it finds its way past the bumper"
    );
    // Off the band it leaves as usual.
    let mut s = extras(FieldExtras {
        must_touch: true,
        ..FieldExtras::default()
    });
    s.set_touches(&touches_for_ends(
        Vec2::new(0.3, 0.4),
        Vec2::new(0.7, 0.4),
        &Tunables::default(),
    ));
    s.spawn_ball_at(1, Vec2::new(0.5, 1.0), Vec2::new(0.0, -0.9), None);
    assert_eq!(exits(&run_secs(&mut s, 4.0)), 1);
}

/// A moving bumper is a pure function of the field's time, comes round to where it began, and
/// turns the ball where it is, not where its path is centred.
#[test]
fn a_moving_bumper_goes_round_its_ellipse_and_bounces_balls_where_it_is() {
    let b = StaticBumper::orbiting(Vec2::new(0.5, 1.2), Vec2::new(0.3, 0.1), 12.0, 0.0, 0.06);
    assert!(b.moves() && !StaticBumper::still(b.pos, 0.06).moves());
    assert!((b.pos_at(0.0) - Vec2::new(0.8, 1.2)).length() < 1e-5);
    assert!((b.pos_at(3.0) - Vec2::new(0.5, 1.3)).length() < 1e-5);
    assert!((b.pos_at(12.0) - b.pos_at(0.0)).length() < 1e-5);
    for k in 0..40 {
        let t = k as f64 * 0.31;
        let by_hand = (b.pos_at(t + 1e-3) - b.pos_at(t - 1e-3)) / 2e-3;
        assert!(
            (by_hand - b.vel_at(t)).length() < 2e-2,
            "{by_hand} {}",
            b.vel_at(t)
        );
    }
    let field = |x: f32| {
        let mut s = extras(FieldExtras {
            bumpers: vec![b],
            ..FieldExtras::default()
        });
        s.spawn_ball_at(1, Vec2::new(x, 1.4), Vec2::new(0.0, -0.9), None);
        run_secs(&mut s, 0.5)
    };
    let hits = |ev: &[FieldEvent]| count(ev, |e| matches!(e, FieldEvent::StaticBumperHit { .. }));
    assert_eq!(
        (hits(&field(0.8)), hits(&field(0.5))),
        (1, 0),
        "nothing is there at the centre of the path"
    );
}

/// A bumper that drifts into a ball going along with it pushes it away: no ball is ever left
/// inside one.
#[test]
fn a_moving_bumper_never_swallows_a_ball() {
    let t = Tunables::default();
    for k in 0..240 {
        let b = StaticBumper::orbiting(
            Vec2::new(0.5, 1.2),
            Vec2::new(0.3, 0.2),
            if k % 2 == 0 { 10.0 } else { -10.0 },
            k as f32 / 240.0,
            0.065,
        );
        let mut s = extras(FieldExtras {
            bumpers: vec![b],
            must_touch: true,
            ..FieldExtras::default()
        });
        let a = k as f32 * 0.7;
        s.spawn_ball_at(
            1,
            Vec2::new(0.1 + 0.8 * (k % 17) as f32 / 16.0, 1.75),
            Vec2::new(a.sin() * 0.5, -0.5),
            None,
        );
        for _ in 0..1200 {
            s.step(1.0 / 60.0);
            let Some(ball) = s.ball(1) else { break };
            let gap = (ball.pos - b.pos_at(s.time())).length() - (b.radius + t.ball_radius);
            assert!(gap > -0.02, "case {k}: {gap} inside at {:?}", ball.pos);
        }
    }
}
