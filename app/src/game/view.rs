//! A renderable picture of one field, built either from the local `FieldSim`
//! (full detail, extrapolated to render time) or from an opponent's
//! interpolated `FieldSnapshot` (ghost view, HUD mini-fields).

use super::rocks::Rock;
use twang_core::{
    BallId, BandState, BandView, Bumper, FieldLayout, FieldSim, FieldSnapshot, Hole, Mode, Slot, Tunables, Vec2, Well,
    BAND_SAMPLES,
};
use twang_session::IncomingWarning;

#[derive(Clone, Debug, PartialEq)]
pub struct ViewBall {
    pub id: BallId,
    pub pos: Vec2,
    pub vel: Vec2,
    pub power: bool,
    pub held: bool,
    pub last_hitter: Option<Slot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewBand {
    pub state: BandState,
    pub a: Vec2,
    pub b: Vec2,
    /// Curve from a to b including sag (may be empty when there is no band).
    pub points: Vec<Vec2>,
    /// 0..1 brightness from width.
    pub tension: f32,
    pub near_snap: f32,
    pub cooldown: f32,
    /// Overcharge progress 0..1 (1.0 while overcharged; opponent snapshots carry no
    /// progress, so they show 0 or 1).
    pub charge: f32,
    /// Hold charge 0..1 while a ball is held (0 otherwise; opponent snapshots carry none).
    pub hold_charge: f32,
    /// The band is waiting to re-form after a snap and the thumbs still ask for too wide
    /// a band (at or past `snap_rearm` of `max_width`): the HUD hints "bring your thumbs
    /// closer". Only the local sim knows the requested width.
    pub too_wide: bool,
}

#[derive(Clone, Debug)]
pub struct FieldView {
    pub owner: Slot,
    pub layout: FieldLayout,
    pub balls: Vec<ViewBall>,
    pub band: Option<ViewBand>,
    pub bumpers: Vec<Bumper>,
    pub ghost_hp: Vec<u8>,
    /// Placement serial of each rock in `bumpers`, the same on every phone and on the
    /// chunks it breaks into.
    pub ghost_placement: Vec<u32>,
    pub ghost_radius: f32,
    pub fragments: Vec<twang_core::ChipView>,
    pub shard_warnings: Vec<(Vec2, Vec2, f32)>,
    pub shard_pops: Vec<(Vec2, f32)>,
    pub rock_bursts: Vec<(Vec2, u8, f32)>,
    pub incoming: Vec<IncomingWarning>,
    /// The gravity wells showing now (fading ones included), worked out from the
    /// match seed and the field's time: the same on every phone.
    pub wells: Vec<Well>,
    /// The dimension hole while it is showing (fading in or out included).
    pub hole: Option<Hole>,
    /// The level's rocks (static bumpers) where they are now; none in a match without them.
    pub rocks: Vec<Rock>,
    /// A level's target rings now: `(id, centre, radius)`.
    pub rings: Vec<(u8, Vec2, f32)>,
    pub ball_radius: f32,
    pub touch_zone: f32,
}

impl FieldView {
    /// From the local sim; balls are extrapolated `lead` seconds (the part of
    /// a fixed step the sim has not run yet) so motion is smooth at any fps.
    pub fn from_sim(sim: &FieldSim, lead: f32, incoming: Vec<IncomingWarning>) -> FieldView {
        let t = sim.tunables();
        // Free balls move at handicap x normal speed, so the lead does too.
        let move_lead = lead * sim.handicap() as f32 / 10.0;
        let balls = sim
            .balls()
            .iter()
            .map(|b| ViewBall {
                id: b.id,
                pos: if b.is_held() { b.pos } else { b.pos + b.vel * move_lead },
                vel: b.vel,
                power: b.power,
                held: b.is_held(),
                last_hitter: b.last_hitter,
            })
            .collect();
        let bv: BandView = sim.band_view();
        let mut band = band_from_view(&bv);
        if let Some(b) = band.as_mut() {
            b.too_wide = waiting_for_rearm(&b.state, b.cooldown) && sim.requested_width() >= t.snap_rearm * t.max_width;
        }
        FieldView {
            owner: sim.owner(),
            layout: sim.layout().clone(),
            balls,
            band,
            bumpers: sim.bumpers().to_vec(),
            ghost_hp: sim.bumpers().iter().map(|b| sim.ghost_hp(b.by)).collect(),
            ghost_placement: sim.bumpers().iter().map(|b| sim.ghost_placement(b.by)).collect(),
            // Smooth at any fps, like the balls. Chunks do not run on handicap time.
            fragments: sim.chip_views()
                .map(|c| twang_core::ChipView { pos: c.pos + c.velocity * lead, age: c.age + lead, ..c })
                .collect(),
            shard_warnings: sim.shard_warnings().collect(),
            shard_pops: sim.shard_pops().to_vec(),
            rock_bursts: sim.rock_bursts().to_vec(),
            incoming,
            wells: sim.wells_at(sim.time() + lead as f64),
            hole: sim.hole_at(sim.time() + lead as f64),
            rocks: Rock::on(sim, sim.time() + lead as f64),
            rings: sim.rings_at(sim.time() + lead as f64),
            ball_radius: t.ball_radius,
            ghost_radius: t.bumper_radius,
            touch_zone: t.touch_zone_height(),
        }
    }

    /// From an opponent snapshot (already interpolated).
    pub fn from_snapshot(snap: &FieldSnapshot, layout: FieldLayout, t: &Tunables) -> FieldView {
        let balls = snap
            .balls
            .iter()
            .map(|b| ViewBall { id: b.id, pos: b.pos, vel: b.vel, power: b.power, held: b.held, last_hitter: None })
            .collect();
        let band = snap.band.as_ref().map(|bs| {
            let width = (bs.b - bs.a).length();
            let points = if matches!(bs.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged) {
                if bs.state == BandState::Overcharged {
                    // Overcharged bands never catch: straight, no sag.
                    sag_curve(bs.a, bs.b, 0.0)
                } else {
                    sag_curve(bs.a, bs.b, bs.sag.max(if bs.state == BandState::Slack { t.idle_sag } else { 0.0 }))
                }
            } else {
                Vec::new()
            };
            ViewBand {
                state: bs.state,
                a: bs.a,
                b: bs.b,
                points,
                tension: (width / t.max_width).clamp(0.0, 1.0),
                near_snap: 0.0,
                cooldown: if matches!(bs.state, BandState::Snapped | BandState::Cooldown) { 0.6 } else { 0.0 },
                charge: if bs.state == BandState::Overcharged { 1.0 } else { 0.0 },
                hold_charge: 0.0,
                too_wide: false,
            }
        });
        let time = snap.time_ms as f64 / 1000.0;
        let wells = layout.wells_at(time, t);
        let hole = layout.hole_at(time, t);
        FieldView {
            owner: snap.owner,
            layout,
            balls,
            band,
            bumpers: snap.bumpers.clone(),
            ghost_hp: snap.rocks.live.iter().map(|r| r.1).collect(),
            ghost_placement: snap.rocks.live.iter().map(|r| r.0).collect(),
            fragments: snap.rocks.chips().collect(),
            shard_warnings: vec![],
            shard_pops: vec![],
            rock_bursts: snap.rocks.bursts().collect(),
            incoming: Vec::new(),
            wells,
            hole,
            rocks: Vec::new(),
            rings: Vec::new(),
            ball_radius: t.ball_radius,
            ghost_radius: t.bumper_radius,
            touch_zone: t.touch_zone_height(),
        }
    }

    pub fn is_duel(&self) -> bool {
        self.layout.mode == Mode::Duel
    }

    /// True while some ball is falling (the hole renders dimmer: it only takes balls going upfield).
    pub fn any_falling(&self) -> bool {
        self.balls.iter().any(|b| b.vel.y < 0.0 && !b.held)
    }
}

pub fn band_from_view(bv: &BandView) -> Option<ViewBand> {
    if bv.state == BandState::None {
        return None;
    }
    Some(ViewBand {
        state: bv.state,
        a: bv.a,
        b: bv.b,
        points: bv.points.clone(),
        tension: bv.tension,
        near_snap: bv.near_snap,
        cooldown: bv.cooldown_frac,
        charge: bv.charge,
        hold_charge: bv.hold_charge.clamp(0.0, 1.0),
        too_wide: false,
    })
}

/// A snapped band whose cooldown has run out is waiting for the thumbs to come in
/// (`BandView::cooldown_frac` is 0 then).
pub fn waiting_for_rearm(state: &BandState, cooldown: f32) -> bool {
    *state == BandState::Snapped && cooldown <= 0.0
}

/// A sagging curve from `a` to `b` with depth `sag` at the middle
/// (perpendicular to the band, downfield).
pub fn sag_curve(a: Vec2, b: Vec2, sag: f32) -> Vec<Vec2> {
    let d = b - a;
    let n = if d.length() > 1e-6 { Vec2::new(-d.y, d.x).normalize() } else { Vec2::Y };
    let n = if n.y < 0.0 { -n } else { n };
    (0..BAND_SAMPLES)
        .map(|i| {
            let s = i as f32 / (BAND_SAMPLES - 1) as f32;
            a + d * s - n * sag * 4.0 * s * (1.0 - s)
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use twang_core::layout_for;

    /// A duel field whose band has been pinched (gap 0.2) for `secs`.
    pub(crate) fn pinched_sim(secs: f32) -> FieldSim {
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        sim.set_touches(&[Vec2::new(0.4, 0.3), Vec2::new(0.6, 0.3)]);
        let mut left = secs;
        while left > 0.0 {
            sim.step(1.0 / 60.0);
            left -= 1.0 / 60.0;
        }
        sim
    }

    /// Thumbs 0.4 apart (past the overcharge gap): a plain slack band.
    pub(crate) fn spread_sim(secs: f32) -> FieldSim {
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        sim.set_touches(&[Vec2::new(0.3, 0.3), Vec2::new(0.7, 0.3)]);
        let mut left = secs;
        while left > 0.0 {
            sim.step(1.0 / 60.0);
            left -= 1.0 / 60.0;
        }
        sim
    }

    #[test]
    fn an_overcharged_band_shows_state_charge_and_a_straight_line() {
        let sim = pinched_sim(0.6);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let b = v.band.expect("band");
        assert_eq!(b.state, BandState::Overcharged);
        assert_eq!(b.charge, 1.0);
        let (a, e) = (b.points[0], *b.points.last().unwrap());
        let mid = b.points[b.points.len() / 2];
        assert!((mid.y - (a.y + e.y) * 0.5).abs() < 1e-3, "no sag: {mid:?} between {a:?} and {e:?}");
    }

    #[test]
    fn a_charging_band_ramps_its_charge() {
        let early = FieldView::from_sim(&pinched_sim(0.12), 0.0, Vec::new()).band.unwrap();
        let later = FieldView::from_sim(&pinched_sim(0.3), 0.0, Vec::new()).band.unwrap();
        assert_ne!(early.state, BandState::Overcharged);
        assert!(early.charge > 0.0 && early.charge < later.charge && later.charge < 1.0, "{} then {}", early.charge, later.charge);
    }

    #[test]
    fn asteroid_remote_frame_preserves_cracks_then_replaces_the_rock_with_chips() {
        let t = Tunables::default();
        let mut sim = FieldSim::new(layout_for(Mode::Party, 0, &[1, 2], 77), t.clone(), 0);
        sim.enable_local_asteroids(77);
        let at = Vec2::new(0.5, 1.25);
        assert!(sim.place_ordered(77, 6, 2, at));
        for (id, speed) in [(1, 1.6), (2, 4.8)] {
            sim.spawn_ball_at(id, at - Vec2::Y * 0.09, Vec2::Y * speed, None);
            sim.step(t.sim_step);
            sim.remove_ball(id);
            let v = FieldView::from_snapshot(&sim.snapshot(), sim.layout().clone(), &t);
            if id == 1 {
                assert_eq!(v.ghost_hp, vec![3]);
                assert_eq!(v.ghost_placement, vec![6]);
                assert_eq!(FieldView::from_sim(&sim, 0.0, vec![]).ghost_placement, vec![6]);
            } else {
                assert!(v.bumpers.is_empty());
                assert_eq!(v.fragments.len(), 5);
                assert_eq!(v.rock_bursts.len(), 1);
                assert!(v.fragments.iter().all(|c| c.source == twang_core::RockSource::Ghost(2)));
                assert!(v.fragments.iter().all(|c| c.placement == 6 && c.heading.unwrap().distance(Vec2::Y) < 0.02));
            }
        }
    }

    #[test]
    fn an_opponents_overcharged_snapshot_is_overcharged_at_full_charge() {
        let sim = pinched_sim(0.6);
        let snap = sim.snapshot();
        let t = Tunables::default();
        let v = FieldView::from_snapshot(&snap, sim.layout().clone(), &t);
        let b = v.band.expect("band");
        assert_eq!(b.state, BandState::Overcharged);
        assert_eq!(b.charge, 1.0);
        assert!(!b.points.is_empty());
        // A band with the thumbs apart reads zero charge.
        let slack = FieldView::from_sim(&spread_sim(0.6), 0.0, Vec::new());
        assert_eq!(slack.band.map(|b| (b.state, b.charge)), Some((BandState::Slack, 0.0)));
    }

    #[test]
    fn sag_curve_hangs_down_and_keeps_ends() {
        let pts = sag_curve(Vec2::new(0.3, 0.5), Vec2::new(0.6, 0.5), 0.1);
        assert_eq!(pts.len(), BAND_SAMPLES);
        assert_eq!(pts[0], Vec2::new(0.3, 0.5));
        assert!((pts[BAND_SAMPLES - 1] - Vec2::new(0.6, 0.5)).length() < 1e-5);
        assert!((pts[BAND_SAMPLES / 2].y - 0.4).abs() < 1e-3);
    }

    #[test]
    fn too_wide_shows_only_while_waiting_to_rearm_with_the_thumbs_still_wide() {
        let t = Tunables::default();
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), t.clone(), 0);
        let wide = twang_core::touches_for_ends(Vec2::new(0.5 - t.max_width * 0.55, 0.5), Vec2::new(0.5 + t.max_width * 0.55, 0.5), &t);
        sim.set_touches(&wide);
        let mut stretch_snapped = false;
        for _ in 0..30 {
            let evs = sim.step(1.0 / 60.0);
            stretch_snapped |= evs.iter().any(|e| matches!(e, twang_core::FieldEvent::BandSnapped { reason: twang_core::SnapReason::Stretched, ball: None }));
        }
        assert!(stretch_snapped, "a ball-less stretch snap");
        for _ in 0..((t.snap_cooldown * 60.0) as usize + 10) {
            sim.step(1.0 / 60.0);
        }
        let b = FieldView::from_sim(&sim, 0.0, Vec::new()).band.expect("snapped band");
        assert!(b.state == BandState::Snapped && b.cooldown == 0.0 && b.too_wide, "{:?}", b.state);
        // Thumbs in: the hint goes, then the band re-forms.
        sim.set_touches(&twang_core::touches_for_ends(Vec2::new(0.4, 0.5), Vec2::new(0.6, 0.5), &t));
        let b = FieldView::from_sim(&sim, 0.0, Vec::new()).band.unwrap();
        assert!(!b.too_wide);
    }
}
