mod common;
use twang_core::*;

/// Free-for-all lanes for `my` among `n` players: everyone else, by slot.
fn ffa(my: Slot, n: u8) -> Vec<Slot> {
    (0..n).filter(|&s| s != my).collect()
}

fn party(my: Slot, n: u8, seed: u64) -> FieldLayout {
    layout_for(Mode::Party, my, &ffa(my, n), seed)
}

#[test]
fn layout_for_is_deterministic() {
    for n in 3..=8 {
        assert_eq!(party(1, n, 42), party(1, n, 42));
    }
    assert_eq!(layout_for(Mode::Duel, 0, &[1], 7), layout_for(Mode::Duel, 0, &[1], 7));
    // The seed is the layout (the schedules come from it).
    let d1 = layout_for(Mode::Duel, 0, &[1], 1);
    assert!((2..20).any(|s| layout_for(Mode::Duel, 0, &[1], s) != d1));
}

#[test]
fn party_layout_has_lanes_for_every_opponent_and_no_planets() {
    for n in 3..=8u8 {
        for my in 0..n {
            let l = party(my, n, 1234 + my as u64);
            assert_eq!(l.mode, Mode::Party);
            assert!(l.planets.is_empty());
            assert!(l.obstacles && !l.mirror_wells, "party wells are never mirrored");
            assert_eq!(l.lanes, ffa(my, n), "lanes in slot order, without the owner");
        }
    }
}

#[test]
fn duel_layout_starts_empty_with_one_lane_and_mirrors_the_higher_slots_wells() {
    let a = layout_for(Mode::Duel, 0, &[1], 5);
    let b = layout_for(Mode::Duel, 1, &[0], 5);
    assert_eq!(a.mode, Mode::Duel);
    assert_eq!(a.lanes, vec![1]);
    assert_eq!(b.lanes, vec![0]);
    // No planets at the start, and nothing showing: the field is empty.
    assert!(a.planets.is_empty() && b.planets.is_empty());
    let t = Tunables::default();
    for time in [0.0, 1.0, 5.0, 11.9] {
        assert!(a.wells_at(time, &t).is_empty() && a.hole_at(time, &t).is_none(), "t {time}");
    }
    // Slot 1 is the mirrored one.
    assert!(!a.mirror_wells && b.mirror_wells);
    assert!(a.obstacles && b.obstacles);
}

#[test]
fn one_opponent_owns_the_whole_edge_and_three_get_thirds() {
    let one = party(0, 2, 1);
    for x in [0.0, 0.01, 0.5, 0.99, 1.0] {
        assert_eq!(one.lane_at(x, 1.0), Some((0, 1)), "x {x}");
    }
    assert_eq!(one.lane_span(0, 1.0), (0.0, 1.0));
    let three = party(0, 4, 1); // opponents 1, 2, 3
    assert_eq!(three.lane_at(0.0, 1.0), Some((0, 1)));
    assert_eq!(three.lane_at(0.32, 1.0), Some((0, 1)));
    assert_eq!(three.lane_at(0.34, 1.0), Some((1, 2)));
    assert_eq!(three.lane_at(0.66, 1.0), Some((1, 2)));
    assert_eq!(three.lane_at(0.67, 1.0), Some((2, 3)));
    assert_eq!(three.lane_at(1.0, 1.0), Some((2, 3)), "the far edge is the last lane");
    let (lo, hi) = three.lane_span(1, 1.0);
    assert!((lo - 1.0 / 3.0).abs() < 1e-6 && (hi - 2.0 / 3.0).abs() < 1e-6);
    // No lanes, no lane.
    assert_eq!(FieldLayout::new(Mode::Party, vec![]).lane_at(0.5, 1.0), None);
}

#[test]
fn arrival_is_mirrored_within_the_senders_lane() {
    // Duel: x = 1 - exit_x.
    for x in [0.0, 0.1, 0.3, 0.5, 0.97, 1.0] {
        let a = mirrored_arrival_x(x, (0, 1), (0, 1), 1.0);
        assert!((a - (1.0 - x)).abs() < 1e-6, "x {x} -> {a}");
    }
    // Sender's lane 2 of 3 (x in 0.667..1), left of the lane: arrives at the right
    // of the sender's lane on the receiver's screen (lane 0 of 2 there: 0..0.5).
    let a = mirrored_arrival_x(2.0 / 3.0 + 0.01, (2, 3), (0, 2), 1.0);
    assert!(a > 0.5 * 0.9 && a < 0.5, "near the right of lane 0: {a}");
    // Middle of the lane stays in the middle.
    let a = mirrored_arrival_x(5.0 / 6.0, (2, 3), (1, 4), 1.0);
    assert!((a - 0.375).abs() < 1e-5, "{a}");
    // Always inside the receiver's lane.
    for sc in 1..=7usize {
        for rc in 1..=7usize {
            for si in 0..sc {
                for ri in 0..rc {
                    for k in 0..=10 {
                        let (lo, hi) = lane_span(si, sc, 1.0);
                        let x = lo + (hi - lo) * k as f32 / 10.0;
                        let a = mirrored_arrival_x(x, (si, sc), (ri, rc), 1.0);
                        let (rlo, rhi) = lane_span(ri, rc, 1.0);
                        assert!(a >= rlo - 1e-6 && a <= rhi + 1e-6);
                    }
                }
            }
        }
    }
}

#[test]
fn duel_entry_mirrors_x_and_rotates_the_heading() {
    let t = Tunables::default();
    let e = BallEntry::duel(3, 0.3, Vec2::new(0.4, 1.2), true, Some(1), &t);
    assert!((e.x - 0.7).abs() < 1e-6);
    assert_eq!(e.velocity, Vec2::new(-0.4, -1.2));
    assert_eq!(e.family, 3);
}

#[test]
fn the_three_ball_id_spaces_never_meet() {
    // Host spawn ids count up from 1; hole copies have bit 30; split ids have bit 31.
    assert!(!is_hole_id(1) && !is_hole_id(0x3FFF_FFFF));
    for n in [0u32, 1, 12345, 0x3FFF_FFFF] {
        let id = hole_id(n);
        assert!(is_hole_id(id) && split_id_owner(id).is_none(), "{id:#x}");
        assert_eq!(hole_id_n(id), n);
        assert!((HOLE_ID_BIT..SPLIT_ID_BIT).contains(&id));
    }
    for slot in [0u8, 7] {
        for n in [0u32, 1, SPLIT_N_MAX] {
            let id = split_id(slot, n);
            assert!(!is_hole_id(id) && split_id_owner(id) == Some(slot), "{id:#x}");
        }
    }
    // The counter is masked to 30 bits, so an id never leaves the space.
    assert!(is_hole_id(hole_id(u32::MAX)));
}
