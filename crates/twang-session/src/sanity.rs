//! Checks on numbers that came from another phone.
//!
//! Each phone is trusted for its own field, but what it sends never runs
//! unchecked in anybody else's simulation:
//!
//! - the host checks every float in a client's hand-off or snapshot before
//!   forwarding it;
//! - a client checks the host's settings (`Tunables`), ball entries, bumpers
//!   and relayed snapshots before they touch its sim or its thumbnails.
//!
//! `twang-core` itself trusts its inputs (`f32::clamp` panics on min > max, a
//! zero step never finishes), so this layer is what keeps a hostile peer from
//! freezing or crashing a phone.

use twang_core::{BallEntry, FieldSnapshot, Tunables, Vec2};

use crate::style::Style;

/// A style another phone sent, pulled inside the brightness floor (OKLCH
/// lightness and chroma) so no one is invisible on the dark field.
pub fn style(s: Style) -> Style {
    s.clamped()
}

/// How far (in field units) a snapshot position may sit outside the field.
const POS_MARGIN: f32 = 0.25;
/// Snapshot speeds above this many times `max_fire_speed` are nonsense.
const SNAP_SPEED_FACTOR: f32 = 3.0;

pub fn finite(v: Vec2) -> bool {
    v.x.is_finite() && v.y.is_finite()
}

/// `v` with its length capped at `max` (direction kept). `None` if not finite.
pub fn cap_speed(v: Vec2, max: f32) -> Option<Vec2> {
    if !finite(v) {
        return None;
    }
    let len = v.length();
    Some(if len > max && len > 0.0 { v * (max / len) } else { v })
}

/// The fastest a ball may arrive on a field, from a lane hand-off, a host entry or a
/// hole copy: the charged fire speed, `max_fire_speed × (1 + hold_bonus)`.
pub fn arrival_cap(t: &Tunables) -> f32 {
    t.max_arrival_speed()
}

/// Whether a set of tunables is safe to run a sim with.
///
/// Every number must be finite and within a factor of 4 of its default
/// (room for debug sliders, none for `0` or `1e30`); plus the cross-field
/// orderings the sim's `clamp` calls rely on.
pub fn tunables_ok(t: &Tunables) -> Result<(), String> {
    let (got, def) = match (serde_json::to_value(t), serde_json::to_value(Tunables::default())) {
        (Ok(serde_json::Value::Object(g)), Ok(serde_json::Value::Object(d))) => (g, d),
        _ => return Err("tunables are not a struct".into()),
    };
    for (name, d) in &def {
        let d = d.as_f64().ok_or_else(|| format!("{name}: not a number"))?;
        let v = got.get(name).and_then(|v| v.as_f64()).ok_or_else(|| format!("{name}: missing"))?;
        if !v.is_finite() {
            return Err(format!("{name} is not finite"));
        }
        // Zero disables holes or wells in custom/solo matches. The ordering
        // of the well counts is still checked below.
        let ok = if matches!(name.as_str(), "hole_life" | "wells_per_window_min" | "wells_per_window_max") && v == 0.0 {
            true
        } else if d == 0.0 {
            v.abs() <= 1.0
        } else {
            v / d >= 0.25 && v / d <= 4.0
        };
        if !ok {
            return Err(format!("{name} = {v} is out of range (default {d})"));
        }
    }
    let checks = [
        (t.sim_step >= 1.0 / 1000.0, "sim_step too small"),
        (2.0 * t.ball_radius < t.field_w, "ball wider than the field"),
        (t.ball_radius + t.band_y_margin < t.field_h - t.ball_radius, "ball taller than the field"),
        (t.band_x_min < t.band_x_max, "band_x_min >= band_x_max"),
        (t.band_x_max <= t.field_w, "band_x_max beyond the field"),
        (t.entry_x_min < t.entry_x_max, "entry_x_min >= entry_x_max"),
        (t.entry_x_max <= t.field_w, "entry_x_max beyond the field"),
        (t.well_y_min < t.well_y_max, "well_y_min >= well_y_max"),
        (t.well_y_max < t.field_h && t.well_y_min > 0.0, "wells beyond the field"),
        (t.well_x_min < t.well_x_max, "well_x_min >= well_x_max"),
        (t.well_x_min > 0.0 && t.well_x_max < t.field_w, "wells beyond the field"),
        (t.well_gap_min <= t.well_gap_max, "well_gap_min > well_gap_max"),
        (2.0 * t.well_fade < t.well_life, "well fades longer than their life"),
        (t.wells_per_window_min <= t.wells_per_window_max, "wells_per_window_min > wells_per_window_max"),
        (t.wells_per_window_max <= 8, "too many wells in a window"),
        (t.well_spacing >= 0.0, "well_spacing must not be negative"),
        (t.well_first >= 0.0 && t.hole_first >= 0.0, "well_first and hole_first must not be negative"),
        (t.hole_y_min < t.hole_y_max, "hole_y_min >= hole_y_max"),
        (t.hole_y_max < t.field_h && t.hole_y_min > 0.0, "the hole beyond the field"),
        (t.hole_x_min < t.hole_x_max, "hole_x_min >= hole_x_max"),
        (t.hole_x_min > 0.0 && t.hole_x_max < t.field_w, "the hole beyond the field"),
        (t.hole_gap_min <= t.hole_gap_max, "hole_gap_min > hole_gap_max"),
        (t.hole_life == 0.0 || 2.0 * t.hole_fade < t.hole_life, "hole fades longer than its life"),
        (t.hole_transit >= 0.0, "hole_transit must not be negative"),
        (t.split_speed_jitter_min >= 0.0 && t.split_speed_jitter_min <= t.split_speed_jitter_max, "split_speed_jitter_min out of order"),
        (t.split_speed_jitter_max < 1.0, "split_speed_jitter_max must be under 1"),
        (t.split_angle_jitter_deg >= 0.0, "split_angle_jitter_deg is negative"),
        (t.split_angle_deg + t.split_angle_jitter_deg < 45.0, "split angle and spread beyond 45 degrees"),
        (t.slack_width < t.max_width, "slack_width >= max_width"),
        (t.min_width > 0.0 && t.min_width < t.slack_width, "min_width not in (0, slack_width)"),
        (t.power_ref_width > 0.0, "power_ref_width must be positive"),
        (t.min_ball_speed > 0.0 && t.min_ball_speed <= t.base_ball_speed, "min_ball_speed outside (0, base_ball_speed]"),
        (t.min_ball_speed <= t.max_fire_speed, "min_ball_speed > max_fire_speed"),
        (t.min_width < 0.8 * t.max_width, "min_width not under the bots' 0.8 * max_width"),
        (t.min_vertical_frac >= 0.0 && t.min_vertical_frac < 1.0, "min_vertical_frac not in [0, 1)"),
        (t.gravity_in >= 0.0 && t.gravity_out >= 0.0, "gravity_in and gravity_out must not be negative"),
        (t.band_lift >= 0.0, "band_lift must not be negative"),
        (t.near_snap_frac < 1.0, "near_snap_frac >= 1"),
        (t.entry_max_angle_deg < 89.0, "entry angle too wide"),
        (t.lives >= 1 && t.lives <= 9, "lives out of range"),
        (t.overcharge_gap > 0.0, "overcharge_gap must be positive"),
        (t.overcharge_time > 0.0, "overcharge_time must be positive"),
        (t.split_angle_deg >= 0.0 && t.split_angle_deg < 45.0, "split_angle_deg not in [0, 45)"),
    ];
    for (ok, why) in checks {
        if !ok {
            return Err(why.into());
        }
    }
    Ok(())
}

/// A ball entry from the host, made safe for `FieldSim::spawn_ball`: x
/// clamped to the field, speed capped at [`arrival_cap`]. `None` (ignore it;
/// the host's transit timeout will respawn the ball) if anything is not finite.
pub fn clean_entry(mut e: BallEntry, t: &Tunables) -> Option<BallEntry> {
    if !e.x.is_finite() {
        return None;
    }
    e.x = e.x.clamp(0.0, t.field_w);
    if let Some(h) = e.hole.as_mut() {
        if !h.y.is_finite() {
            return None;
        }
        h.y = h.y.clamp(0.0, t.field_h);
    }
    e.velocity = cap_speed(e.velocity, arrival_cap(t))?;
    Some(e)
}

/// A point inside the field (with `margin`).
pub fn in_field(p: Vec2, t: &Tunables, margin: f32) -> bool {
    finite(p) && p.x >= -margin && p.x <= t.field_w + margin && p.y >= -margin && p.y <= t.field_h + margin
}

/// How far ahead of the match clock a snapshot's `time_ms` may claim to be. A
/// field's sim clock can run a little ahead of the host's (clock offset, a late
/// frame); anything more is a lie. Every phone works out the field's wells and hole
/// from this time, and a huge one is a long walk.
pub const SNAP_TIME_MARGIN_MS: u64 = 5000;

/// Whether a field snapshot is fit to relay or draw: every number finite,
/// every position inside the field (with a margin), every speed plausible, and
/// its `time_ms` no later than `elapsed_ms` (the match time so far, host clock)
/// plus [`SNAP_TIME_MARGIN_MS`].
pub fn snapshot_ok(s: &FieldSnapshot, t: &Tunables, elapsed_ms: u64) -> bool {
    if u64::from(s.time_ms) > elapsed_ms.saturating_add(SNAP_TIME_MARGIN_MS) {
        return false;
    }
    let max_speed = t.max_fire_speed * SNAP_SPEED_FACTOR;
    let speed_ok = |v: Vec2| finite(v) && v.length() <= max_speed;
    s.balls.iter().all(|b| in_field(b.pos, t, POS_MARGIN) && speed_ok(b.vel))
        && s.band.as_ref().is_none_or(|b| {
            in_field(b.a, t, POS_MARGIN) && in_field(b.b, t, POS_MARGIN) && b.sag.is_finite() && b.sag.abs() <= t.field_h
        })
        && s.bumpers.iter().all(|b| in_field(b.pos, t, 0.0) && b.ttl.is_finite() && b.ttl >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_pass_and_the_probe_cases_fail() {
        assert_eq!(tunables_ok(&Tunables::default()), Ok(()));
        // These hung (sim_step 0) or panicked (ball wider than field).
        let t = Tunables { sim_step: 0.0, ..Tunables::default() };
        assert!(tunables_ok(&t).is_err());
        let t = Tunables { ball_radius: 1.0, ..Tunables::default() }; // > field_w / 2
        assert!(tunables_ok(&t).is_err());
        let t = Tunables { max_ball_speed: f32::NAN, ..Tunables::default() };
        assert!(tunables_ok(&t).is_err());
        let t = Tunables { entry_x_min: 0.79, entry_x_max: 0.21, ..Tunables::default() };
        assert!(tunables_ok(&t).is_err());
        let t = Tunables { lives: 0, ..Tunables::default() };
        assert!(tunables_ok(&t).is_err());
        // Split / overcharge settings (protocol v6).
        for t in [
            Tunables { overcharge_gap: 0.0, ..Tunables::default() },
            Tunables { overcharge_time: 0.0, ..Tunables::default() },
            Tunables { split_angle_deg: 45.0, ..Tunables::default() },
            Tunables { split_angle_deg: -1.0, ..Tunables::default() },
            Tunables { split_angle_deg: f32::NAN, ..Tunables::default() },
            // Lanes, wells, the hole and the split spread (protocol v8, v11).
            Tunables { split_speed_jitter_min: 0.3, split_speed_jitter_max: 0.2, ..Tunables::default() },
            Tunables { split_angle_jitter_deg: 40.0, ..Tunables::default() },
            Tunables { well_gap_min: 12.0, well_gap_max: 8.0, ..Tunables::default() },
            Tunables { well_fade: 3.0, well_life: 6.0, ..Tunables::default() },
            Tunables { well_y_min: 1.7, well_y_max: 0.7, ..Tunables::default() },
            Tunables { well_x_min: 0.8, well_x_max: 0.2, ..Tunables::default() },
            Tunables { wells_per_window_min: 2, wells_per_window_max: 1, ..Tunables::default() },
            Tunables { hole_gap_min: 60.0, hole_gap_max: 40.0, ..Tunables::default() },
            Tunables { hole_fade: 3.0, ..Tunables::default() },
            Tunables { hole_y_min: 1.75, hole_y_max: 1.15, ..Tunables::default() },
            Tunables { hole_x_min: 0.8, hole_x_max: 0.2, ..Tunables::default() },
            Tunables { hole_transit: -1.0, ..Tunables::default() },
            Tunables { well_spacing: -0.1, ..Tunables::default() },
        ] {
            assert!(tunables_ok(&t).is_err());
        }
        let t = Tunables { split_angle_deg: 30.0, overcharge_gap: 0.2, ..Tunables::default() };
        assert_eq!(tunables_ok(&t), Ok(()));
    }

    #[test]
    fn a_snapshot_cannot_claim_a_time_far_beyond_the_match_clock() {
        use twang_core::FieldSnapshot;
        let t = Tunables::default();
        let snap = |time_ms: u32| FieldSnapshot { owner: 1, time_ms, balls: vec![], band: None, bumpers: vec![] };
        assert!(snapshot_ok(&snap(0), &t, 0));
        assert!(snapshot_ok(&snap(30_000), &t, 30_000));
        assert!(snapshot_ok(&snap(34_900), &t, 30_000), "a little ahead is fine");
        assert!(!snapshot_ok(&snap(35_001), &t, 30_000));
        assert!(!snapshot_ok(&snap(u32::MAX), &t, 30_000));
        assert!(!snapshot_ok(&snap(u32::MAX), &t, 0));
    }

    #[test]
    fn hole_life_zero_means_no_hole_and_is_accepted() {
        let t = Tunables { hole_life: 0.0, ..Tunables::default() };
        assert_eq!(tunables_ok(&t), Ok(()));
        // Still a hole, still checked.
        assert!(tunables_ok(&Tunables { hole_life: 1.0, ..Tunables::default() }).is_err());
        assert!(tunables_ok(&Tunables { hole_life: -1.0, ..Tunables::default() }).is_err());
    }

    #[test]
    fn entries_are_capped_and_non_finite_ones_dropped() {
        let t = Tunables::default();
        let e = |x: f32, v: Vec2| BallEntry::arriving(1, x, -v, false, None);
        assert!(clean_entry(e(0.5, Vec2::new(f32::NAN, 1.0)), &t).is_none());
        assert!(clean_entry(e(0.5, Vec2::new(0.0, f32::INFINITY)), &t).is_none());
        assert!(clean_entry(e(f32::NAN, Vec2::new(0.0, -1.0)), &t).is_none());
        let fast = clean_entry(e(9.0, Vec2::new(0.0, -1.0e6)), &t).unwrap();
        assert!((fast.velocity.length() - t.max_arrival_speed()).abs() < 1e-3);
        assert_eq!(fast.x, t.field_w);
        // A fully charged shot keeps its speed on arrival.
        let charged = t.max_fire_speed * (1.0 + t.hold_bonus);
        let kept = clean_entry(e(0.5, Vec2::new(0.0, -charged)), &t).unwrap();
        assert!(charged > t.max_fire_speed && (kept.velocity.length() - charged).abs() < 1e-4);
        let ok = clean_entry(e(0.4, Vec2::new(0.1, -1.0)), &t).unwrap();
        assert_eq!(ok.velocity, Vec2::new(0.1, -1.0));
    }
}
