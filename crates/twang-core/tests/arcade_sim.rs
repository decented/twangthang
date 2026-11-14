//! Sim additions for the Arcade games: the lowerable ceiling and portals.
mod common;
use common::*;
use twang_core::*;

fn closed() -> FieldSim {
    FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0)
}

fn with(e: FieldExtras) -> FieldSim {
    let mut s = closed();
    s.set_extras(e);
    s
}

fn count<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> usize {
    ev.iter().filter(|e| f(e)).count()
}

#[test]
fn extras_saved_before_the_arcade_fields_still_load() {
    let old = r#"{"bumpers":[{"pos":[0.5,1.0],"radius":0.05}],"rings":[],"wells":[{"pos":[0.3,1.2]}],"no_schedule":true}"#;
    let e: FieldExtras = serde_json::from_str(old).unwrap();
    assert_eq!(e.bumpers.len(), 1);
    assert_eq!(e.wells.len(), 1);
    assert!(e.no_schedule);
    assert_eq!(e.ceiling, None);
    assert!(e.portals.is_empty());
    // A portal without a radius gets the default.
    let p: Portal = serde_json::from_str(r#"{"pos":[0.5,1.0]}"#).unwrap();
    assert_eq!(p.radius, PORTAL_RADIUS);
    assert!(!e.is_empty());
    assert!(FieldExtras::default().is_empty());
    assert!(!FieldExtras {
        ceiling: Some(1.5),
        ..FieldExtras::default()
    }
    .is_empty());
}

#[test]
fn the_ceiling_is_the_top_wall() {
    let r = Tunables::default().ball_radius;
    let mut sim = with(FieldExtras {
        ceiling: Some(1.5),
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.3), Vec2::new(0.0, 0.9), None);
    let ev = run_secs(&mut sim, 1.0);
    assert!(
        count(&ev, |e| matches!(e, FieldEvent::WallBounce { id: 1, .. })) >= 1,
        "no wall bounce"
    );
    // Never above the lowered roof, and it came back down.
    let mut sim = with(FieldExtras {
        ceiling: Some(1.5),
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.3), Vec2::new(0.0, 0.9), None);
    let mut top = 0.0f32;
    for _ in 0..240 {
        sim.step(DT);
        if let Some(b) = sim.ball(1) {
            top = top.max(b.pos.y);
        }
    }
    assert!(top <= 1.5 - r + 1e-4, "ball reached {top}");
    assert!(top >= 1.5 - r - 0.03, "ball only reached {top}");
}

#[test]
fn a_new_ball_spawns_under_the_ceiling() {
    let r = Tunables::default().ball_radius;
    let mut sim = with(FieldExtras {
        ceiling: Some(1.2),
        ..FieldExtras::default()
    });
    sim.spawn_ball(BallEntry::drop_in(1, 0.5, 0.0, 0.8));
    assert!((sim.ball(1).unwrap().pos.y - (1.2 - r)).abs() < 1e-5);
}

#[test]
fn a_ball_above_a_dropping_ceiling_is_pushed_down() {
    let r = Tunables::default().ball_radius;
    let mut sim = with(FieldExtras {
        ceiling: Some(2.0),
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.9), Vec2::new(0.0, 0.9), None);
    sim.step(DT);
    sim.set_extras(FieldExtras {
        ceiling: Some(1.5),
        ..FieldExtras::default()
    });
    let ev = sim.step(DT);
    let b = sim.ball(1).unwrap();
    assert!(b.pos.y <= 1.5 - r + 1e-5, "ball at {}", b.pos.y);
    assert!(b.vel.y < 0.0);
    assert_eq!(
        count(&ev, |e| matches!(e, FieldEvent::WallBounce { id: 1, .. })),
        1
    );
    // And the band can no longer be lifted into the dead space.
    sim.set_touches(&touches_for(Vec2::new(0.4, 1.95), Vec2::new(0.6, 1.95)));
    sim.step(DT);
    assert!(
        sim.band_view().a.y <= 1.5 - r + 1e-4,
        "band at {}",
        sim.band_view().a.y
    );
}

#[test]
fn a_fast_ball_sinks_into_a_portal_without_tunnelling() {
    // 6.0 per second is 0.05 per sub-step, far more than this tiny portal's diameter.
    let portal = Portal {
        pos: Vec2::new(0.5, 1.0),
        radius: 0.01,
    };
    let mut sim = with(FieldExtras {
        portals: vec![portal],
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.3), Vec2::new(0.0, -6.0), None);
    let ev = run_secs(&mut sim, 0.2);
    let sunk: Vec<_> = ev
        .iter()
        .filter_map(|e| {
            if let FieldEvent::PortalSunk {
                portal,
                ball,
                speed,
            } = e
            {
                Some((*portal, *ball, *speed))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(sunk.len(), 1, "{ev:?}");
    assert_eq!((sunk[0].0, sunk[0].1), (0, 1));
    assert!((sunk[0].2 - 6.0).abs() < 0.1);
    assert!(sim.ball(1).is_none());
}

#[test]
fn a_ball_missing_a_portal_is_not_sunk() {
    let mut sim = with(FieldExtras {
        portals: vec![Portal::new(Vec2::new(0.8, 1.0))],
        ..FieldExtras::default()
    });
    sim.spawn_ball_at(1, Vec2::new(0.4, 1.3), Vec2::new(0.0, -1.0), None);
    let ev = run_secs(&mut sim, 0.5);
    assert_eq!(
        count(&ev, |e| matches!(e, FieldEvent::PortalSunk { .. })),
        0
    );
}

#[test]
fn a_portal_spawned_ball_is_not_resunk_on_its_way_out() {
    let mut sim = with(FieldExtras {
        portals: vec![Portal::new(Vec2::new(0.5, 1.2))],
        ..FieldExtras::default()
    });
    assert!(sim.spawn_from_portal(7, 0, Vec2::new(0.0, -0.8)));
    assert!(
        !sim.spawn_from_portal(8, 3, Vec2::new(0.0, -0.8)),
        "unknown portal"
    );
    assert_eq!(sim.balls().len(), 1);
    assert_eq!(sim.ball(7).unwrap().pos, Vec2::new(0.5, 1.2));
    let ev = run_secs(&mut sim, 0.6);
    assert_eq!(
        count(&ev, |e| matches!(e, FieldEvent::PortalSunk { .. })),
        0,
        "{ev:?}"
    );
    let b = sim.ball(7).unwrap();
    assert!(b.pos.distance(Vec2::new(0.5, 1.2)) > 0.06);
    // Slow ones, too: out at the minimum speed.
    let mut sim = with(FieldExtras {
        portals: vec![Portal::new(Vec2::new(0.5, 1.2))],
        ..FieldExtras::default()
    });
    sim.spawn_from_portal(7, 0, Vec2::new(0.4, -0.7));
    let ev = run_secs(&mut sim, 0.6);
    assert_eq!(
        count(&ev, |e| matches!(e, FieldEvent::PortalSunk { .. })),
        0
    );
}

/// The speed the Arcade games cap a ball at is one nothing tunnels at.
#[test]
fn the_safe_max_speed_holds_at_30_and_60_fps() {
    assert_eq!(SAFE_MAX_SPEED, Tunables::default().max_ball_speed);
    for dt in [1.0 / 60.0, 1.0 / 30.0] {
        for speed in [0.9f32, 1.5, 2.0, SAFE_MAX_SPEED] {
            // Band.
            let mut sim = closed();
            level_band(&mut sim, 0.3, 0.4);
            sim.step(DT);
            sim.spawn_ball_at(1, Vec2::new(0.5, 0.8), Vec2::new(0.0, -speed), None);
            let mut ev = Vec::new();
            for _ in 0..(0.6 / dt) as usize {
                ev.extend(sim.step(dt));
            }
            assert!(
                count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })) >= 1,
                "band, speed {speed} dt {dt}"
            );
            assert_eq!(
                count(&ev, |e| matches!(e, FieldEvent::GoalConceded { .. })),
                0,
                "band, speed {speed} dt {dt}"
            );
            // A peg (bumper), a portal and a ring, one in each lane of fall.
            let extras = FieldExtras {
                bumpers: vec![StaticBumper {
                    pos: Vec2::new(0.2, 1.0),
                    radius: 0.035,
                }],
                portals: vec![Portal::new(Vec2::new(0.5, 1.0))],
                rings: vec![TargetRing::still(0, Vec2::new(0.8, 1.0), 0.06)],
                ..FieldExtras::default()
            };
            for (x, want) in [(0.2f32, 0usize), (0.5, 1), (0.8, 2)] {
                let mut sim = with(extras.clone());
                sim.spawn_ball_at(1, Vec2::new(x, 1.5), Vec2::new(0.0, -speed), None);
                let mut ev = Vec::new();
                for _ in 0..(0.7 / dt) as usize {
                    ev.extend(sim.step(dt));
                }
                let got = [
                    count(&ev, |e| matches!(e, FieldEvent::StaticBumperHit { .. })),
                    count(&ev, |e| matches!(e, FieldEvent::PortalSunk { .. })),
                    count(&ev, |e| matches!(e, FieldEvent::TargetHit { .. })),
                ];
                assert!(
                    got[want] >= 1,
                    "fixture {want}, speed {speed} dt {dt}: {got:?}"
                );
            }
        }
    }
}
