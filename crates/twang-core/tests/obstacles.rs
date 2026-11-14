//! Gravity wells and the dimension hole: the pure schedules and how
//! the sim feels them.
mod common;
use common::*;
use twang_core::*;

const SEEDS: [u64; 6] = [1, 2, 3, 9, 77, 12345];

fn t0() -> Tunables {
    Tunables::default()
}

/// Defaults but with no wells at all, so a hole test feels only the hole.
fn no_wells() -> Tunables {
    Tunables {
        wells_per_window_min: 0,
        wells_per_window_max: 0,
        ..t0()
    }
}

/// Defaults but exactly one well per window.
fn one_well() -> Tunables {
    Tunables {
        wells_per_window_min: 1,
        wells_per_window_max: 1,
        ..t0()
    }
}

fn party_sim(seed: u64, t: Tunables) -> FieldSim {
    FieldSim::new(layout_for_with(Mode::Party, 0, &[1, 2], seed, &t), t, 0)
}

/// Fast-forward an empty sim to `secs`.
fn advance_to(sim: &mut FieldSim, secs: f64) {
    while sim.time() + 0.25 < secs {
        sim.step(0.25);
    }
    while sim.time() < secs {
        sim.step(DT);
    }
}

fn exit_of(ev: &[FieldEvent]) -> Option<(BallId, Exit)> {
    ev.iter().find_map(|e| match e {
        FieldEvent::BallExited { id, via, .. } => Some((*id, *via)),
        _ => None,
    })
}

/// A hole sink in `ev`, if any (a ball that goes on to the top edge also leaves by a lane).
fn sunk(ev: &[FieldEvent]) -> Option<(BallId, u32)> {
    ev.iter().find_map(|e| match e {
        FieldEvent::BallExited {
            id,
            via: Exit::Dimension { window },
            ..
        } => Some((*id, *window)),
        _ => None,
    })
}

// ─── The well schedule ──────────────────────────────────────────────────────

#[test]
fn the_field_is_empty_until_the_first_windows() {
    let t = t0();
    for seed in SEEDS {
        for k in 0..(12 * 20) {
            let time = k as f64 * 0.05;
            if time >= 12.0 {
                break;
            }
            assert!(
                wells_at(seed, false, time, &t).is_empty(),
                "seed {seed} t {time}"
            );
            assert!(wells_at(seed, true, time, &t).is_empty());
        }
        for time in [0.0, 12.0, 39.9] {
            assert!(hole_at(seed, time, &t).is_none(), "seed {seed} t {time}");
        }
        assert!(!wells_at(seed, false, 12.5, &t).is_empty());
        assert!(hole_at(seed, 41.0, &t).is_some());
    }
    // Negative and non-finite times are simply empty.
    for time in [-1.0, f64::NAN, f64::INFINITY] {
        assert!(wells_at(1, false, time, &t).is_empty() && hole_at(1, time, &t).is_none());
    }
}

#[test]
fn the_schedules_are_pure_functions_of_the_seed_and_time() {
    let t = t0();
    for seed in SEEDS {
        for time in [0.0, 12.4, 15.0, 41.0, 100.5, 333.3] {
            assert_eq!(
                wells_at(seed, false, time, &t),
                wells_at(seed, false, time, &t)
            );
            assert_eq!(hole_at(seed, time, &t), hole_at(seed, time, &t));
        }
    }
    let snap = |seed: u64| {
        (0..800)
            .map(|k| {
                (
                    wells_at(seed, false, k as f64 * 0.5, &t),
                    hole_at(seed, k as f64 * 0.5, &t),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_ne!(snap(9), snap(10), "the seed decides");
}

#[test]
fn every_field_sees_the_same_obstacles_and_a_sim_agrees_with_the_pure_function() {
    let t = t0();
    // Party: every slot's layout gives identical wells and hole at any time.
    for seed in SEEDS {
        let layouts: Vec<FieldLayout> = (0..5u8)
            .map(|me| {
                layout_for_with(
                    Mode::Party,
                    me,
                    &(0..5u8).filter(|&s| s != me).collect::<Vec<_>>(),
                    seed,
                    &t,
                )
            })
            .collect();
        for time in [12.5, 18.0, 41.0, 90.0, 250.0] {
            for l in &layouts[1..] {
                assert_eq!(l.wells_at(time, &t), layouts[0].wells_at(time, &t));
                assert_eq!(l.hole_at(time, &t), layouts[0].hole_at(time, &t));
            }
        }
    }
    // A field's own sim agrees with the pure schedule (so any phone can draw it).
    let mut sim = party_sim(9, t.clone());
    for _ in 0..60 {
        run_secs(&mut sim, 0.77);
        assert_eq!(sim.wells(), wells_at(9, false, sim.time(), &t));
        assert_eq!(sim.hole(), hole_at(9, sim.time(), &t));
        assert_eq!(
            sim.wells_at(sim.time() + 0.3),
            wells_at(9, false, sim.time() + 0.3, &t)
        );
    }
}

#[test]
fn in_a_duel_the_higher_slots_wells_are_mirrored_and_the_hole_is_not() {
    let t = t0();
    for seed in SEEDS {
        let lo = layout_for_with(Mode::Duel, 0, &[1], seed, &t);
        let hi = layout_for_with(Mode::Duel, 1, &[0], seed, &t);
        assert!(!lo.mirror_wells && hi.mirror_wells);
        let mut seen = 0;
        for k in 0..2400 {
            let time = k as f64 * 0.1;
            let (a, b) = (lo.wells_at(time, &t), hi.wells_at(time, &t));
            assert_eq!(a.len(), b.len());
            for (p, q) in a.iter().zip(&b) {
                assert!((p.pos.x + q.pos.x - t.field_w).abs() < 1e-6, "x mirrored");
                assert_eq!(p.pos.y, q.pos.y);
                assert_eq!(
                    (p.fade, p.radius, p.influence),
                    (q.fade, q.radius, q.influence)
                );
                seen += 1;
            }
            assert_eq!(
                lo.hole_at(time, &t),
                hi.hole_at(time, &t),
                "the hole is the same on both fields"
            );
        }
        assert!(seen > 100);
        // The pure function agrees.
        assert_eq!(
            wells_at(seed, true, 20.0, &t).len(),
            wells_at(seed, false, 20.0, &t).len()
        );
    }
    // A Party never mirrors, whatever the slot.
    assert!(!layout_for_with(Mode::Party, 4, &[0, 1, 2, 3], 5, &t).mirror_wells);
}

#[test]
fn well_windows_follow_the_tunables() {
    let t = t0();
    for seed in SEEDS {
        let ws = well_windows(seed, false, 3000.0, &t);
        assert!(ws.len() >= 100, "{} windows", ws.len());
        assert!(
            (ws[0].start - 12.0).abs() < 1e-9,
            "first at well_first: {}",
            ws[0].start
        );
        let mut skipped = 0;
        for (i, w) in ws.iter().enumerate() {
            assert_eq!(w.index as usize, i);
            assert!(
                (w.end - w.start - 8.0).abs() < 1e-4,
                "life {}",
                w.end - w.start
            );
            assert!(w.wells.len() <= 2);
            if w.wells.is_empty() {
                skipped += 1;
            }
            for p in &w.wells {
                assert!(
                    (0.2..=0.8).contains(&p.x) && (0.7..=1.7).contains(&p.y),
                    "{p:?}"
                );
            }
        }
        for pair in ws.windows(2) {
            let gap = pair[1].start - pair[0].end;
            assert!((5.99..=12.01).contains(&gap), "gap {gap}");
        }
        let gaps: Vec<f64> = ws.windows(2).map(|p| p[1].start - p[0].end).collect();
        assert!(gaps.iter().any(|g| (g - gaps[0]).abs() > 0.5), "gaps vary");
        // Both one and two wells turn up, and nearly every window has some.
        assert!(ws.iter().any(|w| w.wells.len() == 1) && ws.iter().any(|w| w.wells.len() == 2));
        assert!(skipped * 10 < ws.len(), "{skipped} skipped of {}", ws.len());
    }
}

#[test]
fn wells_keep_their_distance_from_each_other_the_last_window_and_a_hole() {
    // A busy hole schedule so that holes often overlap the well windows.
    let t = Tunables {
        hole_first: 10.0,
        hole_gap_min: 1.0,
        hole_gap_max: 6.0,
        ..t0()
    };
    let mut overlaps = 0;
    for seed in SEEDS {
        let ws = well_windows(seed, false, 4000.0, &t);
        let hs = hole_windows(seed, 4100.0, &t);
        for (i, w) in ws.iter().enumerate() {
            for (a, p) in w.wells.iter().enumerate() {
                for q in &w.wells[a + 1..] {
                    assert!(p.distance(*q) >= 0.35 - 1e-6, "in a window: {p:?} {q:?}");
                }
                if i > 0 {
                    for q in &ws[i - 1].wells {
                        assert!(
                            p.distance(*q) >= 0.35 - 1e-6,
                            "vs the last window: {p:?} {q:?}"
                        );
                    }
                }
                for h in hs.iter().filter(|h| h.start < w.end && h.end > w.start) {
                    overlaps += 1;
                    let mirror = Vec2::new(1.0 - h.pos.x, h.pos.y);
                    assert!(p.distance(h.pos) >= 0.35 - 1e-6, "hole {h:?} vs {p:?}");
                    // ...and on the mirrored field, where the well is flipped.
                    assert!(
                        p.distance(mirror) >= 0.35 - 1e-6,
                        "mirrored hole {h:?} vs {p:?}"
                    );
                }
            }
        }
    }
    assert!(overlaps > 200, "the test saw {overlaps} well/hole overlaps");
}

#[test]
fn a_window_that_cannot_place_its_wells_is_skipped() {
    // Two wells 5 apart cannot fit in a unit field: every window is skipped, the
    // schedule goes on (and costs the same), and nothing ever shows.
    let t = Tunables {
        wells_per_window_min: 2,
        wells_per_window_max: 2,
        well_spacing: 5.0,
        ..t0()
    };
    let ws = well_windows(3, false, 500.0, &t);
    assert!(ws.len() > 20 && ws.iter().all(|w| w.wells.is_empty()));
    assert!((0..5000).all(|k| wells_at(3, false, k as f64 * 0.1, &t).is_empty()));
    // A single well is always placeable (nothing to avoid at the start).
    let t = Tunables {
        wells_per_window_min: 1,
        wells_per_window_max: 1,
        well_spacing: 5.0,
        ..t0()
    };
    assert!(!wells_at(3, false, 15.0, &t).is_empty());
}

#[test]
fn wells_fade_in_and_out_over_the_fade_time() {
    let t = t0();
    for seed in SEEDS {
        let w = &well_windows(seed, false, 100.0, &t)
            .into_iter()
            .find(|w| !w.wells.is_empty())
            .unwrap();
        let at = |time: f64| wells_at(seed, false, time, &t);
        let f = |time: f64| at(time)[0].fade;
        assert!(f(w.start + 0.01) < 0.05);
        assert!(
            (f(w.start + 0.375) - 0.5).abs() < 0.01,
            "{}",
            f(w.start + 0.375)
        );
        assert_eq!(f(w.start + 0.8), 1.0);
        assert_eq!(f(w.start + 4.0), 1.0);
        assert_eq!(f(w.end - 0.8), 1.0);
        assert!((f(w.end - 0.375) - 0.5).abs() < 0.01);
        assert!(f(w.end - 0.01) < 0.05);
        // Still while it shows; gone once the window closes.
        assert_eq!(at(w.start + 1.0)[0].pos, at(w.start + 6.0)[0].pos);
        assert!(at(w.end + 0.01).is_empty());
        assert_eq!(at(w.start + 4.0)[0].radius, t.planet_radius);
        assert_eq!(at(w.start + 4.0)[0].influence, t.well_influence_small);
    }
}

// ─── The hole schedule ──────────────────────────────────────────────────────

#[test]
fn hole_windows_follow_the_tunables_and_are_rarer_than_wells() {
    let t = t0();
    for seed in SEEDS {
        let hs = hole_windows(seed, 20_000.0, &t);
        assert!(hs.len() >= 100);
        assert!((hs[0].start - 40.0).abs() < 1e-9);
        for (i, h) in hs.iter().enumerate() {
            assert_eq!(h.index as usize, i);
            assert!((h.end - h.start - 6.0).abs() < 1e-4);
            assert!(
                (0.2..=0.8).contains(&h.pos.x) && (1.15..=1.75).contains(&h.pos.y),
                "{:?}",
                h.pos
            );
            assert_eq!(hole_window(seed, h.index, &t), Some(*h));
        }
        for p in hs.windows(2) {
            let gap = p[1].start - p[0].end;
            assert!((34.99..=60.01).contains(&gap), "gap {gap}");
        }
        let gaps: Vec<f64> = hs.windows(2).map(|p| p[1].start - p[0].end).collect();
        assert!(gaps.iter().any(|g| (g - gaps[0]).abs() > 2.0), "gaps vary");
        // Over the same hour there are many more well windows than holes.
        let wells = well_windows(seed, false, 3600.0, &t).len();
        let holes = hole_windows(seed, 3600.0, &t).len();
        assert!(wells > 3 * holes, "{wells} well windows vs {holes} holes");
    }
}

#[test]
fn the_hole_fades_and_is_open_only_when_fully_in() {
    let t = t0();
    for seed in SEEDS {
        let w = hole_window(seed, 1, &t).unwrap();
        let at = |time: f64| hole_at(seed, time, &t).unwrap();
        assert!(hole_at(seed, w.start - 0.01, &t).is_none());
        let h = at(w.start + 0.01);
        assert!(h.fade < 0.05 && !h.is_open);
        assert_eq!((h.window, h.pos), (1, w.pos));
        assert!((at(w.start + 0.375).fade - 0.5).abs() < 0.01);
        assert!(!at(w.start + 0.7).is_open, "still fading in");
        assert!(at(w.start + 0.75).is_open && at(w.start + 0.75).fade == 1.0);
        assert!(at(w.start + 3.0).is_open);
        assert!(at(w.end - 0.76).is_open);
        assert!(!at(w.end - 0.7).is_open, "fading out");
        assert!(at(w.end - 0.375).fade < 0.55 && at(w.end - 0.375).fade > 0.45);
        assert!(at(w.end - 0.01).fade < 0.05);
        assert!(hole_at(seed, w.end, &t).is_none());
        // The window helper: tolerance widens it either side.
        assert!(w.contains(w.start, 0.0) && !w.contains(w.start - 0.05, 0.0));
        assert!(w.contains(w.start - 0.05, 0.1) && w.contains(w.end + 0.05, 0.1));
        assert!(!w.contains(w.end + 0.2, 0.1) && !w.contains(w.start - 0.2, 0.1));
        assert_eq!(w.hole_at(w.start + 3.0, &t), Some(at(w.start + 3.0)));
    }
}

#[test]
fn the_walks_are_capped_at_1024_windows_and_cheap() {
    let t = t0();
    let start = std::time::Instant::now();
    for seed in [1u64, 9] {
        for time in [u32::MAX as f64, 1.0e9, 1.0e12, f64::MAX] {
            assert!(wells_at(seed, false, time, &t).is_empty());
            assert!(hole_at(seed, time, &t).is_none());
        }
    }
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        well_windows(9, false, f64::MAX, &t).len(),
        MAX_WINDOWS as usize
    );
    assert_eq!(hole_windows(9, f64::MAX, &t).len(), MAX_WINDOWS as usize);
    assert!(hole_window(9, MAX_WINDOWS - 1, &t).is_some());
    assert!(hole_window(9, MAX_WINDOWS, &t).is_none());
    // The schedule before the cap is unchanged by it.
    let last = hole_window(9, MAX_WINDOWS - 1, &t).unwrap();
    assert!(hole_at(9, last.start + 3.0, &t).is_some());
    assert!(hole_at(9, last.end + 1.0, &t).is_none());
}

#[test]
fn a_layout_without_obstacles_or_lanes_has_none() {
    let t = t0();
    let plain = FieldLayout::new(Mode::Party, vec![1, 2]);
    let mut empty = layout_for_with(Mode::Party, 0, &[1, 2], 4, &t);
    empty.lanes.clear();
    for time in [20.0, 41.0, 100.0] {
        assert!(plain.wells_at(time, &t).is_empty() && plain.hole_at(time, &t).is_none());
        assert!(empty.wells_at(time, &t).is_empty() && empty.hole_at(time, &t).is_none());
    }
}

// ─── Wells in the sim ───────────────────────────────────────────────────────

/// A sim at 2 s into the first window of wells (fully faded in), and that window's
/// first well.
fn at_first_well(seed: u64, t: Tunables) -> (FieldSim, Well) {
    let w = well_windows(seed, false, 100.0, &t)
        .into_iter()
        .find(|w| !w.wells.is_empty())
        .unwrap();
    let mut sim = party_sim(seed, t);
    advance_to(&mut sim, w.start + 2.0);
    let well = sim.wells()[0];
    assert_eq!(well.fade, 1.0);
    (sim, well)
}

#[test]
fn a_well_bends_a_ball_towards_it_and_never_sinks_it() {
    for seed in [1u64, 4, 8] {
        // To one side of the well, inside its influence, moving up: bent towards it.
        let (mut sim, well) = at_first_well(seed, one_well());
        sim.spawn_ball_at(
            1,
            well.pos + Vec2::new(0.12, -0.2),
            Vec2::new(0.0, 0.9),
            None,
        );
        let ev = run_secs(&mut sim, 0.2);
        assert!(
            ev.iter()
                .any(|e| matches!(e, FieldEvent::WellBend { id: 1 })),
            "seed {seed}"
        );
        assert!(
            sim.ball(1).unwrap().vel.x < -0.01,
            "pulled towards the well: {:?}",
            sim.ball(1).unwrap().vel
        );
        // Falling past it also bends (wells act on every ball).
        let (mut sim, well) = at_first_well(seed, one_well());
        sim.spawn_ball_at(
            2,
            well.pos + Vec2::new(0.1, 0.2),
            Vec2::new(0.0, -0.9),
            None,
        );
        let ev = run_secs(&mut sim, 0.2);
        assert!(ev
            .iter()
            .any(|e| matches!(e, FieldEvent::WellBend { id: 2 })));
        assert!(sim.ball(2).unwrap().vel.x < -0.01);
        // Straight at the centre, up or down: bent at most, never sunk.
        for vy in [0.9f32, -0.9] {
            let (mut sim, well) = at_first_well(seed, one_well());
            let from = if vy > 0.0 {
                well.pos - Vec2::new(0.0, 0.1)
            } else {
                well.pos + Vec2::new(0.0, 0.1)
            };
            sim.spawn_ball_at(3, from, Vec2::new(0.0, vy), None);
            let ev = run_secs(&mut sim, 0.25);
            assert!(exit_of(&ev).is_none(), "a well sank a ball");
            assert!(sim.ball(3).is_some());
            assert!(
                (sim.ball(3).unwrap().pos.y - well.pos.y) * vy.signum() > 0.0,
                "it went through"
            );
        }
    }
}

#[test]
fn a_wells_pull_ramps_with_its_fade() {
    let seed = 4;
    let t = one_well();
    let w = well_windows(seed, false, 100.0, &t)
        .into_iter()
        .find(|w| !w.wells.is_empty())
        .unwrap();
    let dvx = |since: f64| {
        let mut sim = party_sim(seed, t.clone());
        advance_to(&mut sim, w.start + since);
        let well = sim.wells()[0];
        sim.spawn_ball_at(
            1,
            well.pos + Vec2::new(0.12, -0.2),
            Vec2::new(0.0, 0.9),
            None,
        );
        run_secs(&mut sim, 0.05);
        sim.ball(1).unwrap().vel.x
    };
    let (faint, full, fading_out) = (dvx(0.2), dvx(2.0), dvx(8.0 - 0.2));
    assert!(
        faint < 0.0 && fading_out < 0.0,
        "still pulls a little while fading"
    );
    assert!(faint.abs() < 0.5 * full.abs(), "faint {faint} full {full}");
    assert!(
        fading_out.abs() < 0.5 * full.abs(),
        "fading out {fading_out} full {full}"
    );
}

// ─── The hole in the sim ────────────────────────────────────────────────────

/// A sim `since` seconds into hole window 0, with no wells in the way, and that hole.
fn at_hole(seed: u64, since: f64, t: Tunables) -> (FieldSim, HoleWindow) {
    let w = hole_window(seed, 0, &t).unwrap();
    let mut sim = party_sim(seed, t);
    advance_to(&mut sim, w.start + since);
    (sim, w)
}

#[test]
fn a_fully_open_hole_sinks_an_upfield_ball_and_names_its_window() {
    for seed in [1u64, 4, 8] {
        let (mut sim, w) = at_hole(seed, 1.5, no_wells());
        sim.spawn_ball_at_family(
            1,
            1,
            w.pos - Vec2::new(0.0, 0.1),
            Vec2::new(0.0, 0.9),
            true,
            Some(2),
        );
        let ev = run_secs(&mut sim, 0.3);
        match ev
            .iter()
            .find(|e| matches!(e, FieldEvent::BallExited { .. }))
        {
            Some(FieldEvent::BallExited {
                id: 1,
                via: Exit::Dimension { window },
                last_hitter,
                power,
                velocity,
                ..
            }) => {
                assert_eq!(*window, 0);
                assert_eq!(*last_hitter, Some(2));
                assert!(*power && velocity.y > 0.0);
            }
            other => panic!("seed {seed}: {other:?}"),
        }
        assert!(sim.ball(1).is_none());
    }
}

#[test]
fn the_hole_sinks_only_upfield_balls_only_when_open_and_only_inside_the_radius() {
    let seed = 4;
    // Fading in (0.75 s): a ball through the centre 0.1..0.2 s into the window passes.
    let (mut sim, w) = at_hole(seed, 0.05, no_wells());
    sim.spawn_ball_at(1, w.pos - Vec2::new(0.0, 0.1), Vec2::new(0.0, 0.9), Some(0));
    let ev = run_secs(&mut sim, 0.3);
    assert!(exit_of(&ev).is_none(), "sunk while fading in");
    assert!(sim.ball(1).is_some());
    // Fading out: the last 0.75 s.
    let (mut sim, w) = at_hole(seed, 6.0 - 0.6, no_wells());
    sim.spawn_ball_at(1, w.pos - Vec2::new(0.0, 0.1), Vec2::new(0.0, 0.9), Some(0));
    let ev = run_secs(&mut sim, 0.3);
    assert!(exit_of(&ev).is_none(), "sunk while fading out");
    // A falling ball passes straight through, untouched (not bent either).
    let (mut sim, w) = at_hole(seed, 2.0, no_wells());
    sim.spawn_ball_at(
        1,
        w.pos + Vec2::new(0.0, 0.1),
        Vec2::new(0.0, -0.9),
        Some(0),
    );
    let ev = run_secs(&mut sim, 0.3);
    assert!(exit_of(&ev).is_none() && !ev.iter().any(|e| matches!(e, FieldEvent::HoleBend { .. })));
    assert_eq!(sim.ball(1).unwrap().vel, Vec2::new(0.0, -0.9));
    // Radius: with no pull, 0.08 to the side is inside the influence but passes; 0.04 sinks.
    let t = Tunables {
        well_gravity: 0.0,
        ..no_wells()
    };
    for (dx, sunk) in [(0.08f32, false), (0.04, true), (-0.04, true), (0.0, true)] {
        let (mut sim, w) = at_hole(seed, 2.0, t.clone());
        sim.spawn_ball_at(1, w.pos + Vec2::new(dx, -0.1), Vec2::new(0.0, 0.9), Some(0));
        let ev = run_secs(&mut sim, 0.3);
        assert_eq!(exit_of(&ev).is_some(), sunk, "dx {dx}");
    }
}

#[test]
fn the_hole_pulls_an_upfield_ball_with_slingshot_gravity() {
    let seed = 4;
    let (mut sim, w) = at_hole(seed, 2.0, no_wells());
    sim.spawn_ball_at(1, w.pos + Vec2::new(0.12, -0.2), Vec2::new(0.0, 0.9), None);
    let ev = run_secs(&mut sim, 0.2);
    assert!(ev
        .iter()
        .any(|e| matches!(e, FieldEvent::HoleBend { id: 1 })));
    assert!(
        sim.ball(1).unwrap().vel.x < -0.01,
        "pulled towards the centre"
    );
}

#[test]
fn the_hole_pays_no_attention_before_it_opens() {
    // The hole's window has not begun: nothing sinks a ball at the spot.
    let seed = 4;
    let t = no_wells();
    let w = hole_window(seed, 0, &t).unwrap();
    let mut sim = party_sim(seed, t);
    advance_to(&mut sim, w.start - 1.0);
    sim.spawn_ball_at(1, w.pos - Vec2::new(0.0, 0.1), Vec2::new(0.0, 0.9), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(exit_of(&ev).is_none() && sim.ball(1).unwrap().vel.x == 0.0);
}

#[test]
fn a_copy_cannot_be_sunk_by_the_hole_it_came_out_of() {
    let seed = 4;
    let t = Tunables {
        well_gravity: 0.0,
        ..no_wells()
    };
    let bumper = |sim: &mut FieldSim, w: &HoleWindow| {
        // Straight below the hole: a downward ball bounces back up through the centre.
        assert!(sim.place_bumper(3, w.pos - Vec2::new(0.0, 0.09)));
    };
    // Control: an ordinary ball at the centre moving up is sunk at once.
    let (mut sim, w) = at_hole(seed, 2.0, t.clone());
    sim.spawn_ball_at(1, w.pos, Vec2::new(0.0, 0.9), Some(0));
    assert_eq!(sunk(&run_secs(&mut sim, 0.1)), Some((1, 0)));
    // A copy out of that hole, bounced straight back up by a bumper, is not.
    let (mut sim, w) = at_hole(seed, 2.0, t.clone());
    bumper(&mut sim, &w);
    sim.spawn_ball(BallEntry::from_hole(
        2,
        0,
        w.pos,
        Vec2::new(0.0, 0.9),
        false,
        Some(1),
        &t,
    ));
    let ev = run_secs(&mut sim, 0.08);
    assert!(
        ev.iter()
            .any(|e| matches!(e, FieldEvent::BumperHit { id: 2, .. })),
        "the bumper turned it round"
    );
    assert!(sim.ball(2).unwrap().vel.y > 0.0, "moving up again");
    assert!(exit_of(&ev).is_none(), "sunk by its own hole");
    // Once it has gone on its way it is just a ball: a copy of another window's hole
    // has no immunity here.
    let (mut sim, w) = at_hole(seed, 2.0, t.clone());
    bumper(&mut sim, &w);
    sim.spawn_ball(BallEntry::from_hole(
        2,
        7,
        w.pos,
        Vec2::new(0.0, 0.9),
        false,
        Some(1),
        &t,
    ));
    let ev = run_secs(&mut sim, 0.08);
    assert_eq!(sunk(&ev), Some((2, 0)));
}

#[test]
fn a_copy_comes_out_of_the_hole_at_the_sunk_balls_speed_pointing_down() {
    let t = t0();
    let pos = Vec2::new(0.4, 1.5);
    let mut sim = sim_with(FieldLayout::new(Mode::Party, vec![1, 2]), t.clone());
    // Horizontal heading kept (not flipped), vertical forced down, speed kept.
    let e = BallEntry::from_hole(5, 3, pos, Vec2::new(0.3, 1.2), true, Some(2), &t);
    assert_eq!(e.hole, Some(HoleArrival { window: 3, y: 1.5 }));
    assert_eq!(
        (e.x, e.family, e.power, e.last_hitter),
        (0.4, 5, true, Some(2))
    );
    sim.spawn_ball(e);
    let b = sim.ball(5).unwrap();
    assert_eq!(b.pos, pos, "at the hole, not the top edge");
    assert!(b.vel.x > 0.0 && b.vel.y < 0.0);
    assert!(close(b.vel.length(), Vec2::new(0.3, 1.2).length(), 1e-5));
    assert!(close(b.vel.x / -b.vel.y, 0.3 / 1.2, 1e-5), "heading kept");
    assert!(b.power && b.last_hitter == Some(2));
    // A leftward ball keeps going left.
    sim.spawn_ball(BallEntry::from_hole(
        6,
        3,
        pos,
        Vec2::new(-0.3, 1.2),
        false,
        None,
        &t,
    ));
    assert!(sim.ball(6).unwrap().vel.x < 0.0);
    // Speed clamped to the arrival range.
    let speed = |v: Vec2| {
        BallEntry::from_hole(7, 0, pos, v, false, None, &t)
            .velocity
            .length()
    };
    let charged = t.max_fire_speed * (1.0 + t.hold_bonus);
    assert!(close(speed(Vec2::new(0.0, 9.0)), charged, 1e-5), "capped at the charged fire speed");
    assert!(
        close(speed(Vec2::new(0.0, charged)), charged, 1e-5) && charged > t.max_fire_speed,
        "a fully charged shot arrives at its speed"
    );
    assert!(close(speed(Vec2::new(0.0, 0.1)), t.min_ball_speed, 1e-5));
    assert!(close(speed(Vec2::new(0.0, 1.5)), 1.5, 1e-5));
    assert!(
        close(speed(Vec2::ZERO), t.respawn_speed, 1e-5),
        "a stalled ball drops in"
    );
    // Heading clamped like any arrival: within 45 degrees of vertical.
    sim.spawn_ball(BallEntry::from_hole(
        8,
        0,
        pos,
        Vec2::new(2.0, 0.1),
        false,
        None,
        &t,
    ));
    let b = sim.ball(8).unwrap();
    assert!(close(b.vel.x, -b.vel.y, 1e-4) && b.vel.y < 0.0 && b.vel.x > 0.0);
    assert!(close(b.vel.length(), Vec2::new(2.0, 0.1).length(), 1e-4));
    // A downward exit velocity (a stray) still points down.
    let e = BallEntry::from_hole(9, 0, pos, Vec2::new(0.0, -1.0), false, None, &t);
    assert!(e.velocity.y < 0.0);
}

#[test]
fn the_hole_works_on_a_handicapped_field_on_real_time() {
    let seed = 4;
    for h in [5u8, 10, 15] {
        let t = no_wells();
        let w = hole_window(seed, 0, &t).unwrap();
        let mut sim = party_sim(seed, t.clone());
        sim.set_handicap(h);
        advance_to(&mut sim, w.start + 2.0);
        assert_eq!(sim.hole(), hole_at(seed, sim.time(), &t));
        sim.spawn_ball_at(1, w.pos - Vec2::new(0.0, 0.1), Vec2::new(0.0, 0.9), None);
        let ev = run_secs(&mut sim, 0.3 * 10.0 / h as f32 + 0.2);
        assert!(
            matches!(exit_of(&ev), Some((1, Exit::Dimension { .. }))),
            "h {h}: {:?}",
            exit_of(&ev)
        );
    }
}
