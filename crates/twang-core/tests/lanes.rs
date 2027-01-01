//! Top-edge lanes, splits and fuses. The wells and the dimension hole
//! are in `obstacles.rs`.
mod common;
use common::*;
use twang_core::*;

fn party_sim(my: Slot, lanes: &[Slot], seed: u64) -> FieldSim {
    FieldSim::new(layout_for(Mode::Party, my, lanes, seed), Tunables::default(), my)
}

fn exit_of(ev: &[FieldEvent]) -> Option<(BallId, Exit)> {
    ev.iter().find_map(|e| match e {
        FieldEvent::BallExited { id, via, .. } => Some((*id, *via)),
        _ => None,
    })
}

/// Send a ball straight up at `x` from near the top and report where it exits.
fn exit_at(sim: &mut FieldSim, x: f32) -> Option<Exit> {
    sim.spawn_ball_at(1, Vec2::new(x, 1.9), Vec2::new(0.0, 1.0), Some(0));
    let ev = run_secs(sim, 0.4);
    sim.remove_ball(1);
    exit_of(&ev).map(|(_, via)| via)
}

#[test]
fn one_opponent_owns_the_whole_top_edge() {
    let mut sim = party_sim(0, &[1], 3);
    for x in [0.05, 0.3, 0.5, 0.7, 0.95] {
        assert!(matches!(exit_at(&mut sim, x), Some(Exit::Lane { slot: 1, .. })), "x {x}");
    }
}

#[test]
fn three_opponents_get_thirds_in_order() {
    let mut sim = party_sim(0, &[1, 2, 3], 3);
    for (x, want) in [(0.05, 1), (0.30, 1), (0.37, 2), (0.5, 2), (0.63, 2), (0.70, 3), (0.95, 3)] {
        match exit_at(&mut sim, x) {
            Some(Exit::Lane { slot, x: ex, .. }) => {
                assert_eq!(slot, want, "x {x}");
                assert!((ex - x).abs() < 1e-3);
            }
            other => panic!("x {x}: {other:?}"),
        }
    }
}

#[test]
fn lanes_follow_the_lane_order_not_the_slot_number() {
    // The lane order is whatever the session's opponents() says.
    let mut sim = party_sim(0, &[3, 1, 2], 3);
    assert!(matches!(exit_at(&mut sim, 0.1), Some(Exit::Lane { slot: 3, .. })));
    assert!(matches!(exit_at(&mut sim, 0.5), Some(Exit::Lane { slot: 1, .. })));
    assert!(matches!(exit_at(&mut sim, 0.9), Some(Exit::Lane { slot: 2, .. })));
}

#[test]
fn an_elimination_redivides_the_lanes() {
    let mut sim = party_sim(0, &[1, 2, 3], 3);
    assert!(matches!(exit_at(&mut sim, 0.4), Some(Exit::Lane { slot: 2, .. })));
    // Player 2 is out: halves.
    sim.set_lanes(vec![1, 3]);
    assert_eq!(sim.layout().lanes, vec![1, 3]);
    assert!(matches!(exit_at(&mut sim, 0.4), Some(Exit::Lane { slot: 1, .. })), "0.4 is now lane 1's");
    assert!(matches!(exit_at(&mut sim, 0.6), Some(Exit::Lane { slot: 3, .. })));
    // Down to one: the whole edge.
    sim.set_lanes(vec![3]);
    assert!(matches!(exit_at(&mut sim, 0.1), Some(Exit::Lane { slot: 3, .. })));
}

#[test]
fn without_lanes_the_top_edge_is_a_wall() {
    let mut sim = sim_with(FieldLayout::new(Mode::Party, vec![]), Tunables::default());
    sim.spawn_ball_at(1, Vec2::new(0.5, 1.9), Vec2::new(0.0, 1.0), None);
    let ev = run_secs(&mut sim, 0.5);
    assert!(exit_of(&ev).is_none());
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::WallBounce { .. })));
    assert!(sim.ball(1).unwrap().vel.y < 0.0);
}

// ─── Splits ─────────────────────────────────────────────────────────────────

fn pinch() -> [Vec2; 2] {
    let y = 0.3 - Tunables::default().band_lift;
    [Vec2::new(0.4, y), Vec2::new(0.6, y)]
}

/// Split one ball on a level overcharged band; return the two halves' velocities
/// (parent, child).
fn split_once(seed: u64, owner: Slot) -> (Vec2, Vec2) {
    let mut sim = FieldSim::new(layout_for(Mode::Duel, owner, &[1 - owner.min(1)], seed), Tunables::default(), owner);
    sim.set_touches(&pinch());
    run_secs(&mut sim, 0.5);
    assert_eq!(sim.band_state(), BandState::Overcharged);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -2.0), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::Split { .. })));
    let child = split_id(owner, 0);
    (sim.ball(7).unwrap().vel, sim.ball(child).unwrap().vel)
}

/// The speed a ball falling at `fall` leaves the same band with when it only bounces.
fn bounce_speed(fall: f32) -> f32 {
    let t = Tunables { overcharge_time: 1.0e6, slack_width: 0.01, ..Default::default() };
    let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), t, 0);
    sim.set_touches(&pinch());
    run_secs(&mut sim, 0.5);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -fall), None);
    let ev = run_secs(&mut sim, 0.3);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::BandBounce { .. })), "{ev:?}");
    sim.ball(7).unwrap().vel.length()
}

#[test]
fn both_halves_leave_at_the_speed_of_a_bounce_with_random_angles() {
    let speed = bounce_speed(2.0);
    assert!(speed > 2.0, "{speed}");
    let mut distinct = std::collections::BTreeSet::new();
    for seed in 0..200u64 {
        let (p, c) = split_once(seed, 0);
        assert!((p.length() - speed).abs() < 1e-4 && (c.length() - speed).abs() < 1e-4, "{p} {c}, not {speed}");
        // Angles 10..=16 degrees either side of the (level) band normal.
        let (ap, ac) = (p.x.atan2(p.y).to_degrees(), c.x.atan2(c.y).to_degrees());
        assert!((-16.001..=-9.999).contains(&ap), "parent {ap}");
        assert!((9.999..=16.001).contains(&ac), "child {ac}");
        distinct.insert(((ap * 100.0) as i32, (ac * 100.0) as i32));
    }
    assert!(distinct.len() > 150, "random: {} distinct", distinct.len());
    // The same seed and owner give the same split; a different owner another.
    assert_eq!(split_once(5, 0), split_once(5, 0));
    assert!((0..20u64).any(|s| split_once(s, 0) != split_once(s, 1)));
}

#[test]
fn a_split_is_as_fast_as_the_bounce_it_replaces() {
    for fall in [0.9f32, 2.0, 2.6, 4.8] {
        let want = bounce_speed(fall);
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        sim.set_touches(&pinch());
        run_secs(&mut sim, 0.5);
        sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -fall), None);
        run_secs(&mut sim, 0.3);
        for id in [7, split_id(0, 0)] {
            let s = sim.ball(id).unwrap().vel.length();
            assert!((s - want).abs() < 1e-4, "fall {fall}: half at {s}, bounce {want}");
        }
    }
}
