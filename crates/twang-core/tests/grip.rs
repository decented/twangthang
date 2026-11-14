//! The player's thumb offset: `Grip` on a field.
mod common;
use common::*;
use twang_core::*;

fn ends(sim: &mut FieldSim, touches: &[Vec2]) -> (Vec2, Vec2) {
    sim.set_touches(touches);
    run(sim, 2);
    let v = sim.band_view();
    (v.a, v.b)
}

#[test]
fn the_default_grip_is_the_tunables_defaults() {
    let t = Tunables::default();
    assert_eq!(Grip::default(), Grip { inset: t.band_offset, lift: t.band_lift });
}

#[test]
fn the_default_grip_gives_todays_band_ends_for_a_sweep_of_touch_pairs() {
    let mut pairs = 0;
    for ax in (0..=10).map(|i| i as f32 * 0.05) {
        for bx in (0..=10).map(|i| 0.5 + i as f32 * 0.05) {
            for (ay, by) in [(0.1, 0.1), (0.2, 0.45), (0.5, 0.2), (0.4, 0.4)] {
                let touches = [Vec2::new(ax, ay), Vec2::new(bx, by)];
                let mut plain = duel_plain();
                let mut gripped = duel_plain();
                gripped.set_grip(Grip::default());
                let (pa, pb) = ends(&mut plain, &touches);
                let (ga, gb) = ends(&mut gripped, &touches);
                assert_eq!((pa, pb), (ga, gb), "touches {touches:?}");
                pairs += 1;
            }
        }
    }
    assert!(pairs > 400);
}

#[test]
fn a_field_with_no_grip_set_reports_none_and_uses_the_tunables() {
    let t = Tunables { band_offset: 0.1, band_lift: 0.08, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
    assert_eq!(sim.grip(), None);
    let (a, b) = ends(&mut sim, &[Vec2::new(0.2, 0.3), Vec2::new(0.8, 0.3)]);
    assert!(close(a.x, 0.3, 1e-4) && close(b.x, 0.7, 1e-4) && close(a.y, 0.38, 1e-5), "{a:?} {b:?}");
}

#[test]
fn a_custom_grip_moves_the_ends() {
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 0.10, lift: 0.08 });
    assert_eq!(sim.grip(), Some(Grip { inset: 0.10, lift: 0.08 }));
    let (a, b) = ends(&mut sim, &[Vec2::new(0.2, 0.3), Vec2::new(0.8, 0.3)]);
    assert!(close(a.x, 0.30, 1e-4) && close(b.x, 0.70, 1e-4), "{a:?} {b:?}");
    assert!(close(a.y, 0.38, 1e-5) && close(b.y, 0.38, 1e-5), "{a:?} {b:?}");
    // No inset, no lift: the ends are under the thumbs.
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 0.0, lift: 0.0 });
    let (a, b) = ends(&mut sim, &[Vec2::new(0.2, 0.3), Vec2::new(0.8, 0.3)]);
    assert!(close(a.x, 0.2, 1e-4) && close(b.x, 0.8, 1e-4) && close(a.y, 0.3, 1e-5), "{a:?} {b:?}");
    // An inset on a tilted pair: along the thumb line, not along x.
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 0.10, lift: 0.0 });
    let (ta, tb) = (Vec2::new(0.15, 0.2), Vec2::new(0.85, 0.4));
    let (a, b) = ends(&mut sim, &[ta, tb]);
    let dir = (tb - ta).normalize();
    assert!(close((a - ta).length(), 0.10, 1e-4), "{a:?}");
    assert!(close((b - tb).length(), 0.10, 1e-4), "{b:?}");
    assert!(close((b - a).normalize().dot(dir), 1.0, 1e-4));
}

#[test]
fn the_wall_shrink_uses_the_grips_inset() {
    let t = Tunables::default();
    let grip = Grip { inset: 0.22, lift: 0.0 };
    // Left thumb at the wall: its end is on the wall.
    let mut sim = duel_plain();
    sim.set_grip(grip);
    let (a, _) = ends(&mut sim, &[Vec2::new(0.0, 0.3), Vec2::new(0.4, 0.3)]);
    assert!(close(a.x, t.band_x_min, 1e-5), "{a:?}");
    // Right thumb at the wall.
    let mut sim = duel_plain();
    sim.set_grip(grip);
    let (_, b) = ends(&mut sim, &[Vec2::new(0.6, 0.3), Vec2::new(t.field_w, 0.3)]);
    assert!(close(b.x, t.band_x_max, 1e-5), "{b:?}");
    // Between: the full inset is reached 0.22 from the wall, not 0.15 (band_offset).
    let mut sim = duel_plain();
    sim.set_grip(grip);
    let (a, _) = ends(&mut sim, &[Vec2::new(0.22, 0.3), Vec2::new(0.8, 0.3)]);
    assert!(close(a.x, 0.44, 1e-4), "{a:?}");
    let mut sim = duel_plain();
    sim.set_grip(grip);
    let (a, _) = ends(&mut sim, &[Vec2::new(0.11, 0.3), Vec2::new(0.8, 0.3)]);
    assert!(close(a.x, 0.22, 1e-4), "half the inset at half the distance: {a:?}");
    // With no inset there is nothing to shrink.
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 0.0, lift: 0.0 });
    let (a, _) = ends(&mut sim, &[Vec2::new(0.05, 0.3), Vec2::new(0.5, 0.3)]);
    assert!(close(a.x, 0.05, 1e-5), "{a:?}");
}

#[test]
fn grip_values_outside_the_range_are_clamped() {
    assert_eq!(Grip::new(-1.0, -1.0), Grip { inset: 0.0, lift: GRIP_LIFT_MIN });
    assert_eq!(Grip::new(9.0, 9.0), Grip { inset: GRIP_INSET_MAX, lift: GRIP_LIFT_MAX });
    assert_eq!(Grip::new(f32::NAN, f32::INFINITY), Grip::default());
    assert_eq!(Grip::new(0.10, 0.07), Grip { inset: 0.10, lift: 0.07 });
    assert_eq!((GRIP_INSET_MAX, GRIP_LIFT_MAX, GRIP_STEP), (0.25, 0.15, 0.01));
    assert_eq!(GRIP_LIFT_MIN, -0.10);
    assert_eq!(Grip::new(0.1, -9.0).lift, GRIP_LIFT_MIN);
    assert_eq!(Grip::new(0.1, -0.05).lift, -0.05);
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 3.0, lift: -3.0 });
    assert_eq!(sim.grip(), Some(Grip { inset: GRIP_INSET_MAX, lift: GRIP_LIFT_MIN }));
}

#[test]
fn changing_the_tunables_keeps_the_grip() {
    let mut sim = duel_plain();
    sim.set_grip(Grip { inset: 0.05, lift: 0.1 });
    sim.set_tunables(Tunables::default());
    assert_eq!(sim.grip(), Some(Grip { inset: 0.05, lift: 0.1 }));
}
