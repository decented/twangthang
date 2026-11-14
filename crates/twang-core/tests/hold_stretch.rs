//! Band rules of v0.6.0: holding a caught ball charges the shot, holding too
//! long snaps the band, and asking for the full width snaps it (ball or no ball).
mod common;
use common::*;
use twang_core::*;

fn first<F: Fn(&FieldEvent) -> bool>(ev: &[FieldEvent], f: F) -> Option<&FieldEvent> {
    ev.iter().find(|e| f(e))
}

fn snaps(ev: &[FieldEvent], why: SnapReason) -> usize {
    ev.iter()
        .filter(|e| matches!(e, FieldEvent::BandSnapped { reason, .. } if *reason == why))
        .count()
}

fn all_snaps(ev: &[FieldEvent]) -> usize {
    ev.iter()
        .filter(|e| matches!(e, FieldEvent::BandSnapped { .. }))
        .count()
}

/// A level band of requested width `w` (centred at x = 0.5, ends at y = 0.5).
fn band(sim: &mut FieldSim, w: f32) {
    level_band(sim, 0.5, w);
}

// ---- hold charge ----------------------------------------------------------------

#[test]
fn the_hold_charge_is_zero_at_the_catch_and_one_after_hold_charge_time() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    assert_eq!(sim.band_view().hold_charge, 0.0, "no ball, no charge");
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    assert_eq!(sim.band_state(), BandState::Holding);
    assert_eq!(sim.band_view().hold_charge, 0.0, "0 at the catch");
    for (secs, want) in [(0.375, 0.25), (0.375, 0.5), (0.375, 0.75)] {
        run_secs(&mut sim, secs);
        let c = sim.band_view().hold_charge;
        assert!(close(c, want, 0.01), "charge {c}, want {want}");
    }
    run_secs(&mut sim, 0.375);
    assert!(close(sim.band_view().hold_charge, 1.0, 0.01));
    // Stays at 1 until the hold snap.
    run_secs(&mut sim, 0.3);
    assert_eq!(sim.band_state(), BandState::Holding);
    assert_eq!(sim.band_view().hold_charge, 1.0);
    assert!(t.hold_charge_time < t.hold_snap);
}

#[test]
fn the_charge_clears_when_the_ball_goes() {
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    run_secs(&mut sim, 0.5);
    assert!(sim.band_view().hold_charge > 0.3);
    let both = touches_for(Vec2::new(0.4, 0.5), Vec2::new(0.6, 0.5));
    sim.set_touches(&both[..1]);
    sim.step(DT);
    assert_eq!(sim.band_view().hold_charge, 0.0);
}

/// Hold a ball for `wait` seconds, then widen at `rate` until it fires. Returns the
/// Fired event's (speed, power, widen_rate) and the hold charge it fired with.
fn fire_after(wait: f32, rate: f32, t: Tunables) -> (f32, bool, f32, f32) {
    let mut sim = sim_with(FieldLayout::new(Mode::Duel, vec![1]), t);
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    run_secs(&mut sim, wait);
    let mut w = 0.14f32;
    for _ in 0..600 {
        w += rate * DT;
        band(&mut sim, w);
        let charge = sim.band_view().hold_charge;
        for e in sim.step(DT) {
            if let FieldEvent::Fired {
                speed,
                power,
                widen_rate,
                ..
            } = e
            {
                // The sub-step that fires has already advanced the charge by one step.
                return (speed, power, widen_rate, charge + DT / 1.5);
            }
        }
    }
    panic!("never fired");
}

#[test]
fn fire_speed_scales_by_one_plus_hold_bonus_times_the_charge() {
    let t = Tunables::default();
    let mut ratios = Vec::new();
    for wait in [0.0f32, 0.375, 0.75, 1.125, 1.6] {
        let (speed, _, rate, charge) = fire_after(wait, 1.0, t.clone());
        let plain = (t.fire_base + t.fire_per_rate * rate).min(t.max_fire_speed);
        let want = 1.0 + t.hold_bonus * charge.min(1.0);
        assert!(
            close(speed / plain, want, 0.01),
            "wait {wait}: ratio {} want {want}",
            speed / plain
        );
        ratios.push(speed / plain);
    }
    assert!(ratios.windows(2).all(|w| w[1] > w[0]), "{ratios:?}");
    assert!(
        // Widening from the clamp (0.14) to the fire width takes 0.16 s at rate 1: that much
        // charge is already on the shot (was 1.05 when a catch was made at 0.20 wide).
        ratios[0] < 1.07 && close(*ratios.last().unwrap(), 1.0 + t.hold_bonus, 0.01),
        "{ratios:?}"
    );
}

#[test]
fn the_fire_speed_cap_rises_with_the_charge() {
    let t = Tunables::default();
    // Rate 2.9 gives 3.32 before the cap, so the cap decides the launch speed.
    let (low, ..) = fire_after(0.0, 2.9, t.clone());
    let (high, power, ..) = fire_after(1.7, 2.9, t.clone());
    assert!(
        low <= t.max_fire_speed * (1.0 + 0.02),
        "uncharged shot {low}"
    );
    assert!(
        close(high, t.max_fire_speed * (1.0 + t.hold_bonus), 1e-3),
        "full charge shot {high}"
    );
    assert!(high > t.max_fire_speed && power);
}

#[test]
fn a_power_shot_is_still_judged_by_the_power_threshold() {
    let t = Tunables::default();
    // Rate 0.6 gives 1.48 uncharged (not a power shot); full charge makes it 2.22.
    let (soft, power_soft, ..) = fire_after(0.0, 0.6, t.clone());
    assert!(soft < t.power_threshold && !power_soft, "{soft}");
    let (charged, power_charged, ..) = fire_after(1.6, 0.6, t.clone());
    assert!(charged >= t.power_threshold && power_charged, "{charged}");
    // power_threshold itself is not scaled.
    assert_eq!(Tunables::default().power_threshold, 1.8);
}

// ---- hold snap ------------------------------------------------------------------

#[test]
fn a_ball_held_for_hold_snap_seconds_snaps_the_band_with_a_rising_warning() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    let mut ev = catch_ball(&mut sim, 0.5, 0.14, -0.5);
    ev.clear();
    // No warning before hold_snap - 0.5 s = 1.5 s.
    ev.extend(run_secs(&mut sim, 1.5));
    assert!(
        sim.band_view().near_snap < 0.01,
        "{}",
        sim.band_view().near_snap
    );
    assert!(first(&ev, |e| matches!(e, FieldEvent::NearSnap { .. })).is_none());
    // Linear ramp from 0 at 1.5 s to 1 at 2.0 s.
    let mut last = 0.0f32;
    for (secs, want) in [(0.125, 0.25), (0.125, 0.5), (0.125, 0.75)] {
        ev.extend(run_secs(&mut sim, secs));
        let n = sim.band_view().near_snap;
        assert!(close(n, want, 0.02), "near_snap {n}, want {want}");
        assert!(n > last);
        last = n;
    }
    assert_eq!(sim.band_state(), BandState::Holding);
    assert!(first(
        &ev,
        |e| matches!(e, FieldEvent::NearSnap { level } if *level > 0.2)
    )
    .is_some());
    assert_eq!(all_snaps(&ev), 0, "not yet");
    // It goes at hold_snap (2.0 s after the catch), to within a step or two.
    let mut snapped_at = None;
    for k in 0..40 {
        let e = sim.step(DT);
        if snaps(&e, SnapReason::Held) == 1 {
            snapped_at = Some(1.875 + (k + 1) as f32 * DT);
            assert!(first(&e, |x| matches!(x, FieldEvent::Snapped { id: 1 })).is_some());
            assert!(first(&e, |x| matches!(
                x,
                FieldEvent::BandSnapped { ball: Some(1), .. }
            ))
            .is_some());
            break;
        }
    }
    let at = snapped_at.expect("never snapped");
    assert!(close(at, t.hold_snap, 2.0 * DT), "snapped at {at}");
    // Snapped exactly like a rate snap: ball released at (0, -min_ball_speed), band offline.
    let b = sim.ball(1).unwrap();
    assert!(!b.is_held());
    assert!(
        close(b.vel.x, 0.0, 1e-5) && close(b.vel.y, -t.min_ball_speed, 1e-5),
        "{:?}",
        b.vel
    );
    assert_eq!(sim.band_state(), BandState::Snapped);
    assert_eq!(sim.band_view().hold_charge, 0.0);
    // Offline for snap_cooldown with the thumbs still down, then the band is back.
    run_secs(&mut sim, 0.9);
    assert_eq!(sim.band_state(), BandState::Snapped);
    run_secs(&mut sim, 0.2);
    assert_eq!(sim.band_state(), BandState::Slack);
}

#[test]
fn a_fired_ball_never_snaps_the_band_however_long_it_was_held() {
    // Fire just before the hold snap: a clean fire, no snap.
    let (speed, ..) = fire_after(1.8, 1.0, Tunables::default());
    assert!(speed > 1.0);
}

// ---- full stretch ---------------------------------------------------------------

#[test]
fn full_stretch_snaps_the_band_without_a_ball() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    band(&mut sim, 0.55);
    let ev = run_secs(&mut sim, 0.2);
    assert_eq!(all_snaps(&ev), 0, "0.55 is under max_width");
    assert_eq!(sim.band_state(), BandState::Taut);
    // Past max_width, from the thumbs, before the clamp.
    band(&mut sim, 0.62);
    assert!(sim.requested_width() >= t.max_width);
    let ev = run_secs(&mut sim, 0.05);
    assert_eq!(snaps(&ev, SnapReason::Stretched), 1, "{ev:?}");
    assert!(first(&ev, |e| matches!(
        e,
        FieldEvent::BandSnapped { ball: None, .. }
    ))
    .is_some());
    assert!(
        first(&ev, |e| matches!(e, FieldEvent::Snapped { .. })).is_none(),
        "no ball, no Snapped"
    );
    assert_eq!(sim.band_state(), BandState::Snapped);
}

#[test]
fn full_stretch_snaps_a_band_holding_a_ball() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    // The thumbs jump from 0.14 to full width in one frame.
    band(&mut sim, 0.62);
    let ev = run_secs(&mut sim, 0.05);
    assert_eq!(snaps(&ev, SnapReason::Stretched), 1, "{ev:?}");
    assert!(first(&ev, |e| matches!(e, FieldEvent::Snapped { id: 1 })).is_some());
    assert!(first(&ev, |e| matches!(e, FieldEvent::Fired { .. })).is_none());
    let v = sim.ball(1).unwrap().vel;
    assert!(
        close(v.x, 0.0, 1e-5) && close(v.y, -t.min_ball_speed, 1e-5),
        "{v:?}"
    );
}

#[test]
fn the_stretch_warning_starts_at_85_percent_of_max_width() {
    let t = Tunables::default();
    let max = t.max_width;
    for (frac, want) in [(0.80f32, 0.0f32), (0.85, 0.0), (0.925, 0.5), (0.975, 0.833)] {
        let mut sim = duel_plain();
        band(&mut sim, max * frac);
        let ev = run_secs(&mut sim, 0.1);
        let n = sim.band_view().near_snap;
        assert!(
            close(n, want, 0.03),
            "at {frac}: near_snap {n}, want {want}"
        );
        let warned = first(&ev, |e| matches!(e, FieldEvent::NearSnap { .. })).is_some();
        assert_eq!(warned, want > 0.05, "at {frac}");
        assert_eq!(all_snaps(&ev), 0, "at {frac}");
        assert_eq!(sim.band_state(), BandState::Taut);
    }
}

#[test]
fn the_shown_near_snap_is_the_largest_of_rate_hold_and_stretch() {
    // Hold level 0.5; a slow widen (rate level 0.33) leaves the hold level showing.
    let t = Tunables::default();
    let slow = 0.8 * t.snap_rate;
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    run_secs(&mut sim, 1.75);
    let hold_only = sim.band_view().near_snap;
    assert!(close(hold_only, 0.5, 0.03), "{hold_only}");
    let mut w = 0.14;
    for _ in 0..3 {
        w += slow * DT;
        band(&mut sim, w);
        sim.step(DT);
    }
    let n = sim.band_view().near_snap;
    assert!(
        close(n, hold_only + 3.0 * DT / 0.5, 0.03) && sim.band_state() == BandState::Holding,
        "{n}"
    );

    // A fast widen (95% of snap_rate: rate level 0.83) beats the hold level, early in the hold.
    let fast = 0.95 * t.snap_rate;
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    run_secs(&mut sim, 0.3);
    assert_eq!(sim.band_view().near_snap, 0.0);
    let mut w = 0.14;
    for _ in 0..3 {
        w += fast * DT;
        band(&mut sim, w);
        sim.step(DT);
    }
    let n = sim.band_view().near_snap;
    assert!(
        close(n, (fast - t.near_snap_frac * t.snap_rate) / (t.snap_rate * (1.0 - t.near_snap_frac)), 0.05) && sim.band_state() == BandState::Holding,
        "{n}"
    );

    // Stretch with a ball in the band is the largest of all: 92.5% of max_width -> 0.5.
    // (A ball is only held while the band is slack, so show the stretch level on its own.)
    let mut sim = duel_plain();
    band(&mut sim, 0.6 * 0.925);
    run_secs(&mut sim, 0.1);
    assert!(close(sim.band_view().near_snap, 0.5, 0.03));
}

// ---- rearm ----------------------------------------------------------------------

#[test]
fn after_a_stretch_snap_the_band_needs_the_cooldown_and_a_width_under_90_percent() {
    let t = Tunables::default();
    let max = t.max_width;
    let mut sim = duel_plain();
    band(&mut sim, 0.62);
    run_secs(&mut sim, 0.05);
    assert_eq!(sim.band_state(), BandState::Snapped);

    // Back under 90% at once: still offline for snap_cooldown (1.0 s).
    band(&mut sim, max * 0.7);
    let ev = run_secs(&mut sim, 0.9);
    assert_eq!(sim.band_state(), BandState::Snapped);
    assert_eq!(all_snaps(&ev), 0);
    run_secs(&mut sim, 0.2);
    assert_eq!(
        sim.band_state(),
        BandState::Taut,
        "cooldown over and width under 90%"
    );

    // Snap again, and this time stay wide past the cooldown: still offline.
    band(&mut sim, 0.62);
    run_secs(&mut sim, 0.05);
    assert_eq!(sim.band_state(), BandState::Snapped);
    band(&mut sim, max * 0.95);
    let ev = run_secs(&mut sim, 2.0);
    assert_eq!(
        sim.band_state(),
        BandState::Snapped,
        "wide thumbs keep it offline"
    );
    assert_eq!(all_snaps(&ev), 0, "and it does not snap again");
    assert_eq!(
        sim.band_view().cooldown_frac,
        0.0,
        "the cooldown ring is done"
    );
    assert!(sim.band_view().points.is_empty());
    // Between 90% and 100% is not enough; just under 90% is.
    band(&mut sim, max * 0.91);
    run_secs(&mut sim, 0.1);
    assert_eq!(sim.band_state(), BandState::Snapped);
    band(&mut sim, max * 0.89);
    run_secs(&mut sim, 0.1);
    assert_eq!(sim.band_state(), BandState::Taut);
    // 89% is in the warning zone but does not snap.
    assert!(sim.band_view().near_snap > 0.0);
}

#[test]
fn lifting_the_thumbs_after_a_stretch_snap_lets_the_band_come_back() {
    let mut sim = duel_plain();
    band(&mut sim, 0.62);
    run_secs(&mut sim, 0.05);
    sim.set_touches(&[]);
    run_secs(&mut sim, 1.2);
    band(&mut sim, 0.4);
    run_secs(&mut sim, 0.1);
    assert_eq!(sim.band_state(), BandState::Taut);
}

// ---- never while offline --------------------------------------------------------

#[test]
fn the_band_never_snaps_while_it_is_offline() {
    let mut sim = duel_plain();
    band(&mut sim, 0.7);
    // Thumbs held at 117% of max_width for ten seconds: exactly one snap.
    run_secs(&mut sim, 0.1);
    let ev = run_secs(&mut sim, 10.0);
    assert_eq!(
        all_snaps(&ev),
        0,
        "it snapped once, at the start, and never again"
    );
    assert_eq!(sim.band_state(), BandState::Snapped);
    assert!(
        first(&ev, |e| matches!(e, FieldEvent::NearSnap { .. })).is_none(),
        "no warning while offline"
    );
    let mut sim = duel_plain();
    band(&mut sim, 0.7);
    let ev = run_secs(&mut sim, 10.0);
    assert_eq!(all_snaps(&ev), 1, "{} snaps", all_snaps(&ev));
    assert_eq!(snaps(&ev, SnapReason::Stretched), 1);

    // A rate snap leaves the band offline for the cooldown even though the thumbs go wide.
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    let ev = widen_at(&mut sim, 0.5, 0.14, 6.0, 1.0);
    assert_eq!(snaps(&ev, SnapReason::Rate), 1);
    band(&mut sim, 0.7);
    let ev = run_secs(&mut sim, 0.9);
    assert_eq!(all_snaps(&ev), 0, "offline for the cooldown: no snap");
    assert_eq!(sim.band_state(), BandState::Snapped);
}

#[test]
fn a_tilted_band_asks_for_the_width_between_its_ends_not_the_thumb_distance() {
    // Thumbs 0.7 apart: the left end sits band_offset in, the right end (0.1 from the wall)
    // only 0.1 in, so the ends are 0.45 apart. No snap.
    let t = Tunables::default();
    let mut sim = duel_plain();
    sim.set_touches(&[Vec2::new(0.2, 0.1), Vec2::new(0.9, 0.1)]);
    assert!(
        close(sim.requested_width(), 0.7 - t.band_offset - 0.1, 1e-4),
        "{}",
        sim.requested_width()
    );
    let ev = run_secs(&mut sim, 0.2);
    assert_eq!(all_snaps(&ev), 0);
}

#[test]
fn the_rearm_rule_applies_after_a_hold_snap_too() {
    let t = Tunables::default();
    let mut sim = duel_plain();
    catch_ball(&mut sim, 0.5, 0.14, -0.5);
    let ev = run_secs(&mut sim, 2.1);
    assert_eq!(snaps(&ev, SnapReason::Held), 1);
    // Thumbs go to full width during the cooldown and stay there: no second snap.
    band(&mut sim, 0.62);
    let ev = run_secs(&mut sim, 2.0);
    assert_eq!(all_snaps(&ev), 0, "no instant stretch snap on re-forming");
    assert_eq!(sim.band_state(), BandState::Snapped);
    band(&mut sim, t.max_width * 0.89);
    run_secs(&mut sim, 0.1);
    assert_eq!(sim.band_state(), BandState::Taut);
}
