//! Band overcharge, ball split and ball fuse.
mod common;
use common::*;
use twang_core::*;

/// Two thumbs `gap` apart, centred on x=0.5, low enough that the band ends sit at
/// y=0.3 after the `band_lift` (band width is then min_width). The thumbs are at
/// 0.3 - band_lift = 0.12.
fn pinch(gap: f32) -> [Vec2; 2] {
    let y = 0.3 - Tunables::default().band_lift;
    [Vec2::new(0.5 - gap / 2.0, y), Vec2::new(0.5 + gap / 2.0, y)]
}

fn count<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> usize {
    ev.iter().filter(|e| f(e)).count()
}

fn is_on(e: &FieldEvent) -> bool {
    matches!(e, FieldEvent::Overcharged { on: true })
}
fn is_off(e: &FieldEvent) -> bool {
    matches!(e, FieldEvent::Overcharged { on: false })
}

/// The two halves of a split off a level band whose normal is `normal_deg` off
/// vertical: one `1 + j` and the other `1 - j` times the base speed (j in 0.05..=0.20,
/// then the speed floor), one 10..=16 degrees either side of the normal.
fn assert_split_pair(p: &Ball, c: &Ball, normal_deg: f32) {
    let t = Tunables::default();
    let (sp, sc) = (p.vel.length(), c.vel.length());
    let (slow, fast) = if sp < sc { (sp, sc) } else { (sc, sp) };
    let b = t.base_ball_speed;
    assert!(slow >= (b * 0.8).max(t.min_ball_speed) - 1e-3 && slow <= b * 0.95 + 1e-3, "slow half {slow}");
    assert!(fast >= b * 1.05 - 1e-3 && fast <= b * 1.2 + 1e-3, "fast half {fast}");
    let (ap, ac) = (angle_off_vertical_deg(p.vel) - normal_deg, angle_off_vertical_deg(c.vel) - normal_deg);
    assert!((-16.001..=-9.999).contains(&ap), "parent angle {ap}");
    assert!((9.999..=16.001).contains(&ac), "child angle {ac}");
}

/// A duel field with an overcharged level band at y=0.3 (0.43..0.57).
fn charged(sim: &mut FieldSim) {
    sim.set_touches(&pinch(0.2));
    run_secs(sim, 0.5);
    assert_eq!(sim.band_state(), BandState::Overcharged);
}

fn angle_off_vertical_deg(v: Vec2) -> f32 {
    v.x.atan2(v.y).to_degrees()
}

#[test]
fn split_ids() {
    assert_eq!(SPLIT_ID_BIT, 0x8000_0000);
    assert_eq!(split_id(3, 5), 0x8000_0000 | 3 << 23 | 5);
    assert_eq!(split_id(0, 0x80_0001), split_id(0, 1), "n is masked to 23 bits");
    assert_eq!(split_id_owner(split_id(7, 123)), Some(7));
    assert_eq!(split_id_owner(12345), None);
    assert_eq!(split_id_owner(0x7FFF_FFFF), None);
}

#[test]
fn overcharge_charges_then_fires_once_and_ends_when_thumbs_part() {
    let mut sim = duel_plain();
    sim.set_touches(&pinch(0.2));
    let ev = run_secs(&mut sim, 0.35);
    assert_eq!(count(&ev, is_on), 0, "not yet at 0.35 s");
    assert_ne!(sim.band_state(), BandState::Overcharged);
    let c = sim.band_view().charge;
    assert!(c > 0.7 && c < 1.0, "charge {c}");
    let ev = run_secs(&mut sim, 0.1);
    assert_eq!(count(&ev, is_on), 1);
    assert_eq!(sim.band_state(), BandState::Overcharged);
    assert_eq!(sim.band_view().state, BandState::Overcharged);
    assert_eq!(sim.band_view().charge, 1.0);
    // Stays on, with no repeat event.
    let ev = run_secs(&mut sim, 0.5);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Overcharged { .. })), 0);
    // Thumbs part to just over `overcharge_gap`: ends.
    sim.set_touches(&pinch(Tunables::default().overcharge_gap + 0.02));
    let ev = run_secs(&mut sim, 0.05);
    assert_eq!(count(&ev, is_off), 1);
    assert_ne!(sim.band_state(), BandState::Overcharged);
    assert_eq!(sim.band_view().charge, 0.0);
    // Pinching again starts a fresh charge.
    // (a hair inside, so f32 rounding of the two thumb positions can't push it over)
    sim.set_touches(&pinch(Tunables::default().overcharge_gap - 1.0e-4));
    let ev = run_secs(&mut sim, 0.3);
    assert_eq!(count(&ev, is_on), 0);
    let ev = run_secs(&mut sim, 0.2);
    assert_eq!(count(&ev, is_on), 1, "gap == overcharge_gap counts as pinched");
}

/// Band zones: the split needs a real pinch. Thumbs a little over `overcharge_gap` apart (a
/// clamped, taut-or-slack band) never overcharge; a little under it do.
#[test]
fn only_a_tight_pinch_overcharges() {
    let g = Tunables::default().overcharge_gap;
    let mut sim = duel_plain();
    sim.set_touches(&pinch(g + 0.03));
    let ev = run_secs(&mut sim, 1.0);
    assert_eq!(count(&ev, is_on), 0, "{} apart is not a pinch", g + 0.03);
    assert_ne!(sim.band_state(), BandState::Overcharged);
    assert_eq!(sim.band_view().charge, 0.0);
    let mut sim = duel_plain();
    sim.set_touches(&pinch(g - 0.01));
    let ev = run_secs(&mut sim, 1.0);
    assert_eq!(count(&ev, is_on), 1, "{} apart is", g - 0.01);
    assert_eq!(sim.band_state(), BandState::Overcharged);
}

#[test]
fn a_bigger_thumb_offset_widens_the_pinch() {
    // Big thumbs can't get their centres `overcharge_gap` apart: raising the thumb offset (the
    // grip's inset) by 0.04 lets a pinch 0.08 wider charge, as it lets the band narrow sooner.
    let g = Tunables::default().overcharge_gap;
    let mut sim = duel_plain();
    sim.set_grip(Grip::new(Tunables::default().band_offset + 0.04, 0.05));
    assert!((sim.pinch_gap() - (g + 0.08)).abs() < 1e-5);
    sim.set_touches(&pinch(g + 0.06));
    let ev = run_secs(&mut sim, 1.0);
    assert_eq!(count(&ev, is_on), 1, "{} apart is a pinch with the bigger offset", g + 0.06);
    // The default grip keeps the default pinch, and a tiny offset never asks for less
    // than PINCH_GAP_MIN.
    let mut sim = duel_plain();
    sim.set_grip(Grip::default());
    assert!((sim.pinch_gap() - Tunables::default().overcharge_gap).abs() < 1e-6);
    sim.set_grip(Grip::new(0.0, 0.05));
    assert_eq!(sim.pinch_gap(), PINCH_GAP_MIN);
}

#[test]
fn losing_a_touch_ends_overcharge() {
    let mut sim = duel_plain();
    charged(&mut sim);
    sim.set_touches(&[Vec2::new(0.4, 0.3)]);
    let ev = run_secs(&mut sim, 0.02);
    assert_eq!(count(&ev, is_off), 1);
    assert_eq!(sim.band_state(), BandState::Cooldown);
}

#[test]
fn a_held_ball_blocks_charging() {
    let mut sim = duel_plain();
    sim.set_touches(&pinch(0.2));
    sim.spawn_ball_at(1, Vec2::new(0.5, 0.4), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 1.0);
    assert!(ev.iter().any(|e| matches!(e, FieldEvent::Caught { .. })));
    assert_eq!(sim.band_state(), BandState::Holding);
    assert_eq!(count(&ev, is_on), 0);
    assert_eq!(sim.band_view().charge, 0.0);
}

#[test]
fn ball_hitting_an_overcharged_band_splits_in_two() {
    let mut sim = duel_plain();
    charged(&mut sim);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 0.4);
    assert_eq!(sim.balls().len(), 2);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Caught { .. })), 0);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::BandBounce { .. })), 0);
    let child = split_id(0, 0);
    let splits: Vec<_> = ev.iter().filter(|e| matches!(e, FieldEvent::Split { .. })).collect();
    assert_eq!(splits.len(), 1);
    match splits[0] {
        FieldEvent::Split { parent, child: c, family, pos } => {
            assert_eq!((*parent, *c, *family), (7, child, 7));
            assert!(pos.y > 0.3 && pos.y < 0.4, "{pos:?}");
        }
        _ => unreachable!(),
    }
    let (p, c) = (sim.ball(7).unwrap(), sim.ball(child).expect("child present"));
    assert_eq!((p.family, c.family), (7, 7));
    assert_eq!((p.last_hitter, c.last_hitter), (Some(0), Some(0)));
    // Normal ball speed with a spread: no power factor, no swing.
    assert_split_pair(p, c, 0.0);
    assert_eq!(sim.splits_minted(), 1);
}

#[test]
fn halves_diverge_and_do_not_fuse() {
    let mut sim = duel_plain();
    charged(&mut sim);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -0.9), None);
    let mut ev = Vec::new();
    while !ev.iter().any(|e| matches!(e, FieldEvent::Split { .. })) {
        ev.extend(sim.step(DT));
    }
    let gap0 = (sim.ball(7).unwrap().pos - sim.ball(split_id(0, 0)).unwrap().pos).length();
    assert!(gap0 >= 2.0 * Tunables::default().ball_radius, "start side by side, not overlapping");
    let mut last = gap0;
    for _ in 0..36 {
        let ev = sim.step(DT);
        assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Fused { .. })), 0);
        let g = (sim.ball(7).unwrap().pos - sim.ball(split_id(0, 0)).unwrap().pos).length();
        assert!(g > last, "gap must keep growing: {g} vs {last}");
        last = g;
    }
    assert_eq!(sim.balls().len(), 2);
}

fn two_balls(sim: &mut FieldSim, fam_b: BallId) {
    // Both already satisfy the speed floor and the shot angle, so the sim leaves them alone.
    sim.spawn_ball_at_family(5, 5, Vec2::new(0.4, 1.0), Vec2::new(0.5, 0.7), false, Some(1));
    sim.spawn_ball_at_family(9, fam_b, Vec2::new(0.6, 1.0), Vec2::new(-0.3, 0.75), true, Some(2));
}

#[test]
fn same_family_balls_closing_fuse_into_the_lower_id() {
    let mut sim = duel_plain();
    two_balls(&mut sim, 5);
    let (va, vb) = (Vec2::new(0.5, 0.7), Vec2::new(-0.3, 0.75));
    let mut n = 0;
    let fused = loop {
        n += 1;
        assert!(n < 240, "never fused");
        let ev = sim.step(DT);
        if let Some(e) = ev.iter().find(|e| matches!(e, FieldEvent::Fused { .. })) {
            break e.clone();
        }
    };
    let t = n as f32 * DT;
    let pa = Vec2::new(0.4, 1.0) + va * t;
    let pb = Vec2::new(0.6, 1.0) + vb * t;
    assert_eq!(sim.balls().len(), 1);
    let k = sim.ball(5).expect("lower id kept");
    assert!(sim.ball(9).is_none());
    let mid = (pa + pb) * 0.5;
    let vel = (va + vb).normalize() * 0.5 * (va.length() + vb.length());
    assert!((k.pos - mid).length() < 1e-4, "{:?} vs {mid:?}", k.pos);
    assert!((k.vel - vel).length() < 1e-5, "{:?} vs {vel:?}", k.vel);
    assert!(k.power, "power if either half was");
    assert_eq!(k.last_hitter, Some(1), "the faster ball's hitter");
    assert_eq!(k.family, 5);
    match fused {
        FieldEvent::Fused { kept, gone, pos } => {
            assert_eq!((kept, gone), (5, 9));
            assert!((pos - mid).length() < 1e-4);
        }
        _ => unreachable!(),
    }
}

#[test]
fn different_families_pass_through_each_other() {
    let mut sim = duel_plain();
    two_balls(&mut sim, 9);
    let ev = run_secs(&mut sim, 0.8);
    assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Fused { .. })), 0);
    assert_eq!(sim.balls().len(), 2);
}

#[test]
fn split_halves_split_again_with_fresh_ids() {
    // A 0.8 degree split angle (no jitter) and a Party field (top wall): the halves return to the
    // band after one round trip and each splits again.
    let t = Tunables { split_angle_deg: 0.8, split_angle_jitter_deg: 0.0, ..Tunables::default() };
    let mut sim = sim_with(FieldLayout::new(Mode::Party, vec![]), t);
    charged(&mut sim);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -0.9), None);
    let mut splits = Vec::new();
    // Every split is of a ball that is alive then, into an id nobody has.
    let mut alive: Vec<BallId> = vec![7];
    for _ in 0..(20.0 / DT) as usize {
        for e in sim.step(DT) {
            if let FieldEvent::Split { parent, child, family, .. } = e {
                assert!(alive.contains(&parent), "split of {parent}, which is not on the field: {alive:?}");
                assert!(!alive.contains(&child), "child {child} already exists");
                alive.push(child);
                splits.push((parent, child, family));
            }
        }
        if splits.len() == 3 {
            break;
        }
    }
    assert_eq!(splits.len(), 3, "{splits:?}");
    assert_eq!(sim.balls().len(), 4);
    let mut ids: Vec<_> = sim.balls().iter().map(|b| b.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    let children: Vec<_> = splits.iter().map(|s| s.1).collect();
    assert_eq!(children, vec![split_id(0, 0), split_id(0, 1), split_id(0, 2)]);
    assert!(splits.iter().all(|s| s.2 == 7));
    assert!(sim.balls().iter().all(|b| b.family == 7));
    assert_eq!(sim.splits_minted(), 3);
    // Splitting again is real: one of the later splits is of a first-generation half,
    // not only of the original ball.
    assert_eq!(splits[0].0, 7);
    assert!(
        splits[1..].iter().any(|s| s.0 == split_id(0, 0) || s.0 == split_id(0, 1)),
        "no split of a split-off ball: {splits:?}"
    );
}

#[test]
fn exits_carry_the_family_of_split_halves() {
    let mut sim = duel_plain();
    charged(&mut sim);
    sim.spawn_ball_at(7, Vec2::new(0.5, 0.5), Vec2::new(0.0, -0.9), None);
    let ev = run_secs(&mut sim, 3.5);
    let exits: Vec<_> = ev
        .iter()
        .filter_map(|e| match e {
            FieldEvent::BallExited { id, family, .. } => Some((*id, *family)),
            _ => None,
        })
        .collect();
    assert_eq!(exits.len(), 2, "{exits:?}");
    assert!(exits.contains(&(7, 7)));
    assert!(exits.contains(&(split_id(0, 0), 7)));
}

#[test]
fn families_follow_entries() {
    let mut sim = duel_plain();
    sim.spawn_ball(BallEntry::drop_in(3, 0.5, 0.0, 0.6));
    assert_eq!(sim.ball(3).unwrap().family, 3);
    sim.spawn_ball(BallEntry::drop_in(4, 0.5, 0.0, 0.6).with_family(split_id(2, 1)));
    assert_eq!(sim.ball(4).unwrap().family, split_id(2, 1));
    sim.spawn_ball_at(5, Vec2::new(0.5, 1.0), Vec2::ZERO, None);
    assert_eq!(sim.ball(5).unwrap().family, 5);
    let t = Tunables::default();
    assert_eq!(BallEntry::arriving(6, 0.5, Vec2::new(0.0, 1.0), false, None).family, 6);
    assert_eq!(BallEntry::duel(8, 0.3, Vec2::new(0.1, 1.0), false, None, &t).family, 8);
}

// ─── Review fixes: wall splits, end caps, straight band ─────────────────────

/// Split a ball against an overcharged band whose thumbs are `thumbs`, with the ball
/// falling straight down at `x`. Returns the sim just after the `Split` substep (one
/// `DT` is one sub-step, and fusing runs in the same sub-step as the split), and
/// whether that sub-step also fused the halves back together.
fn split_at_fused(thumbs: [Vec2; 2], x: f32) -> Option<(FieldSim, bool)> {
    let mut sim = duel_plain();
    sim.set_touches(&thumbs);
    run_secs(&mut sim, 0.5);
    if sim.band_state() != BandState::Overcharged {
        return None;
    }
    let b = sim.band_view();
    let y = b.a.y.max(b.b.y) + 0.12;
    sim.spawn_ball_at(7, Vec2::new(x, y), Vec2::new(0.0, -0.9), None);
    for _ in 0..(1.0 / DT) as usize {
        let ev = sim.step(DT);
        if ev.iter().any(|e| matches!(e, FieldEvent::Split { .. })) {
            let fused = ev.iter().any(|e| matches!(e, FieldEvent::Fused { .. }));
            return Some((sim, fused));
        }
    }
    None
}

/// [`split_at_fused`] for the callers that need the pair still there.
fn split_at(thumbs: [Vec2; 2], x: f32) -> Option<FieldSim> {
    split_at_fused(thumbs, x).map(|(sim, _)| sim)
}

/// The sim moves the halves on for the rest of the substep after placing them, so a
/// pair placed exactly 2r apart can read a hair under that (well under the 0.045 a
/// squeezed pair showed).
const SPAWN_SLACK: f32 = 0.005;

/// After a split the halves are apart, inside the field, and stay unfused.
fn assert_clean_split(mut sim: FieldSim, what: &str) {
    let t = Tunables::default();
    let r = t.ball_radius;
    let child = split_id(0, 0);
    let gap = |s: &FieldSim| (s.ball(7).unwrap().pos - s.ball(child).unwrap().pos).length();
    assert!(gap(&sim) >= 2.0 * r - SPAWN_SLACK, "{what}: halves overlap at spawn: gap {}", gap(&sim));
    for k in 0..30 {
        let ev = sim.step(DT);
        assert_eq!(count(&ev, |e| matches!(e, FieldEvent::Fused { .. })), 0, "{what}: fused at substep {k}");
        for b in sim.balls() {
            assert!(b.pos.x >= r - 1e-4 && b.pos.x <= t.field_w - r + 1e-4, "{what}: ball outside the walls {:?}", b.pos);
        }
    }
    assert_eq!(sim.balls().len(), 2, "{what}");
}

/// Wall splits over a sweep of band tilts: `(wall, tilt_deg, x, toward, sim just after the
/// split, fused in that same sub-step)`.
/// `toward` is true when the band leans so that the halves are sent at the near wall.
fn wall_splits() -> Vec<(&'static str, f32, f32, bool, FieldSim, bool)> {
    let t = Tunables::default();
    let mut out = Vec::new();
    for tilt_deg in [-25.0f32, -20.0, -10.0, 0.0, 10.0, 20.0, 25.0] {
        let th = tilt_deg.to_radians();
        let u = Vec2::new(th.cos(), th.sin());
        // Left wall: the left thumb on the wall. Right wall: the mirror image.
        let left = Vec2::new(0.0, 0.25);
        let right = Vec2::new(t.field_w, 0.25);
        let cases = [("left wall", [left, left + u * 0.22]), ("right wall", [right - u * 0.22, right])];
        for (name, thumbs) in cases {
            for k in 0..14 {
                // Sweep the hit point along the wall-side end of the band.
                let x = if name == "left wall" { 0.04 + 0.012 * k as f32 } else { t.field_w - 0.04 - 0.012 * k as f32 };
                if let Some((sim, fused)) = split_at_fused(thumbs, x) {
                    // The band normal leans towards the wall: left wall rising to the right, right wall falling.
                    let toward = (name == "left wall") == (tilt_deg > 0.0) && tilt_deg != 0.0;
                    out.push((name, tilt_deg, x, toward, sim, fused));
                }
            }
        }
    }
    out
}

#[test]
fn a_split_at_a_wall_places_the_halves_apart_inside_the_field() {
    let t = Tunables::default();
    let r = t.ball_radius;
    let all = wall_splits();
    assert!(all.len() >= 60, "only {} wall splits were exercised", all.len());
    let (mut checked, mut fused_at_once) = (0, 0);
    for (name, tilt, x, toward, sim, fused) in all {
        let what = format!("{name}, tilt {tilt}, x {x}, toward {toward}");
        if fused {
            // Only a half sent at the wall (it bounces and comes straight back at its
            // sibling) may fuse within the split sub-step; the placement itself,
            // before that fuse, is checked in `sim.rs` (`wall_splits_place_the_halves_...`).
            assert!(toward, "{what}: fused in the split sub-step although the halves diverge");
            fused_at_once += 1;
            continue;
        }
        // Both halves exist, a full ball apart, inside the walls and upfield of the band.
        // What they do afterwards (the outer one may bounce off the wall into its
        // sibling) is a different thing and is not asserted here.
        let (p, c) = (sim.ball(7).expect(&what), sim.ball(split_id(0, 0)).expect(&what));
        assert!((p.pos - c.pos).length() >= 2.0 * r - SPAWN_SLACK, "{what}: halves overlap at spawn");
        let b = sim.band_view();
        let along = (b.b - b.a).normalize();
        let n = if along.perp().y >= 0.0 { along.perp() } else { -along.perp() };
        for ball in [p, c] {
            assert!(ball.pos.x >= r - 1e-4 && ball.pos.x <= t.field_w - r + 1e-4, "{what}: outside the walls {:?}", ball.pos);
            assert!(n.dot(ball.pos - b.a) >= r - SPAWN_SLACK, "{what}: not clear of the band: {:?}", ball.pos);
        }
        checked += 1;
    }
    assert!(checked >= 40, "only {checked} wall splits were checked ({fused_at_once} fused at once)");
}

#[test]
fn a_split_on_an_end_cap_places_the_halves_apart() {
    let mut tested = 0;
    for dx in [0.0f32, 0.01, 0.02, 0.04, 0.06] {
        // Level band 0.43..0.57 at y 0.3; the ball clips the right cap, then the left.
        for x in [0.57 + dx, 0.43 - dx] {
            if let Some(sim) = split_at(pinch(0.2), x) {
                assert_clean_split(sim, &format!("end cap, x {x}"));
                tested += 1;
            }
        }
    }
    assert!(tested >= 6, "only {tested} end-cap splits");
}

#[test]
fn an_overcharged_band_view_is_straight_with_no_idle_sag() {
    let straight = |sim: &FieldSim| {
        let v = sim.band_view();
        let d = (v.b - v.a).normalize();
        v.points.iter().map(|p| (*p - v.a).perp_dot(d).abs()).fold(0.0f32, f32::max)
    };
    // Tilted, so a sag (which is vertical) would show as a deviation.
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.4, 0.25), Vec2::new(0.6, 0.31)]);
    run_secs(&mut sim, 0.1);
    assert_ne!(sim.band_state(), BandState::Overcharged);
    assert!(straight(&sim) > 0.005, "a charging slack band still sags");
    run_secs(&mut sim, 0.5);
    assert_eq!(sim.band_state(), BandState::Overcharged);
    assert!(sim.band_view().points.len() > 2);
    assert!(straight(&sim) < 1e-4, "overcharged points are on the line: {}", straight(&sim));
}

#[test]
fn a_fuse_keeps_the_host_id_over_a_split_id() {
    // Split ids have the top bit set, so the host-issued id is the lower one: the sim and
    // the host (which refuses `kept >= gone`) agree on which id survives.
    let mut sim = duel_plain();
    let split = split_id(0, 0);
    sim.spawn_ball_at_family(split, 7, Vec2::new(0.4, 1.0), Vec2::new(0.5, 0.0), false, Some(1));
    sim.spawn_ball_at_family(7, 7, Vec2::new(0.6, 1.0), Vec2::new(-0.5, 0.0), false, Some(1));
    let ev = run(&mut sim, 60);
    let fused: Vec<_> = ev.iter().filter_map(|e| if let FieldEvent::Fused { kept, gone, .. } = e { Some((*kept, *gone)) } else { None }).collect();
    assert_eq!(fused, vec![(7, split)]);
}

/// A steep band (60 degrees) split next to a wall: the wall clamp must not leave either
/// half on or behind the band line, and the pair still fits between the walls.
#[test]
fn a_split_on_a_steep_band_near_a_wall_leaves_both_halves_upfield_apart_and_inside() {
    let t = Tunables::default();
    let r = t.ball_radius;
    let th = 60.0f32.to_radians();
    let u = Vec2::new(th.cos(), th.sin());
    let mut tested = 0;
    for mirror in [false, true] {
        for k in 0..16 {
            // Rising to the right from the left wall, or the mirror image at the right wall.
            let thumbs = if !mirror {
                let l = Vec2::new(0.0, 0.2);
                [l, l + u * 0.22]
            } else {
                let rr = Vec2::new(t.field_w, 0.2);
                [rr, rr + Vec2::new(-u.x, u.y) * 0.22]
            };
            // A short substep, so the pair is read before a wall bounce brings it together.
            let tun = Tunables { sim_step: 1.0 / 4000.0, ..Tunables::default() };
            let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), tun);
            sim.set_touches(&thumbs);
            run_secs(&mut sim, 0.5);
            if sim.band_state() != BandState::Overcharged {
                continue;
            }
            let band = sim.band_view();
            // Aim the fall at the band's low end next to the wall.
            let (lo, hi) = if band.a.y < band.b.y { (band.a, band.b) } else { (band.b, band.a) };
            let on_band = lo + (hi - lo).normalize() * (0.02 + 0.005 * k as f32);
            sim.spawn_ball_at(7, Vec2::new(on_band.x, on_band.y + 0.15), Vec2::new(0.0, -0.9), None);
            let mut split = false;
            for _ in 0..4000 {
                let ev = sim.step(1.0 / 4000.0);
                if ev.iter().any(|e| matches!(e, FieldEvent::Split { .. })) {
                    split = true;
                    break;
                }
            }
            if !split {
                continue;
            }
            // Upfield normal of the band line (it rises, so n.y > 0).
            let d = (band.b - band.a).normalize();
            let n = Vec2::new(-d.y, d.x);
            let n = if n.y < 0.0 { -n } else { n };
            let (Some(p), Some(c)) = (sim.ball(7), sim.ball(split_id(0, 0))) else {
                continue; // already fused or gone in that substep
            };
            let (p, c) = (p.pos, c.pos);
            tested += 1;
            let what = format!("mirror {mirror}, k {k}");
            for b in [p, c] {
                // Upfield of the line and clear of it (a ball's radius), not straddling it.
                assert!(n.dot(b - band.a) >= r - 1e-3, "{what}: half too close to the band line: {b:?}");
                assert!(b.x >= r - 1e-4 && b.x <= t.field_w - r + 1e-4, "{what}: outside the walls {b:?}");
            }
            assert!((p - c).length() >= 2.0 * r - SPAWN_SLACK, "{what}: halves overlap: {}", (p - c).length());
        }
    }
    assert!(tested >= 6, "only {tested} steep wall splits were exercised");
}

/// Near a side wall the narrowest band needs the thumbs about 0.30 apart. That catch grip
/// must not overcharge, while a thumb on the wall still pinches at about the old 0.25 and
/// mid-field pinches at the full `overcharge_gap`.
#[test]
fn a_narrow_catch_grip_at_a_wall_is_not_a_pinch() {
    let overcharges = |a: Vec2, b: Vec2| {
        let mut sim = duel_plain();
        sim.set_touches(&[a, b]);
        let ev = run_secs(&mut sim, 0.6);
        ev.iter().any(|e| matches!(e, FieldEvent::Overcharged { on: true }))
    };
    let y = 0.25;
    let gap = Tunables::default().overcharge_gap;
    let w = Tunables::default().field_w;
    // Mid-field: the full gap.
    assert!(overcharges(Vec2::new(0.5 - gap / 2.0 + 1e-3, y), Vec2::new(0.5 + gap / 2.0 - 1e-3, y)));
    // A catch grip 0.30 apart with a thumb 0.05 from either wall: not a pinch.
    assert!(!overcharges(Vec2::new(0.05, y), Vec2::new(0.35, y)));
    assert!(!overcharges(Vec2::new(w - 0.35, y), Vec2::new(w - 0.05, y)));
    // A thumb on the wall still pinches 0.24 apart, both sides.
    assert!(overcharges(Vec2::new(0.0, y), Vec2::new(0.24, y)));
    assert!(overcharges(Vec2::new(w - 0.24, y), Vec2::new(w, y)));
}
