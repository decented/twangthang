//! Every gameplay tunable plus the supporting constants the
//! simulation needs. All of it is serialisable so a debug UI can expose sliders.

use serde::{Deserialize, Serialize};

/// All tunable gameplay values. `Default` gives the standard values.
///
/// Units: field units (field is `field_w` x `field_h`, y up, goal line at y=0),
/// seconds, and field-units-per-second for speeds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tunables {
    /// Field width (x runs 0..field_w).
    pub field_w: f32,
    /// Field height (y runs 0..field_h; the top edge is at `field_h`).
    pub field_h: f32,
    /// Fixed internal simulation step in seconds (1/120).
    pub sim_step: f32,
    /// Fraction of the screen height that is the thumb touch zone (bottom 28%).
    pub touch_zone_frac: f32,
    /// Ball radius.
    pub ball_radius: f32,
    /// Band ends sit this far inside each thumb, along the thumb line (less as a thumb
    /// nears its wall, so a thumb at the wall puts its end at the wall).
    pub band_offset: f32,
    /// Minimum x of a band end.
    pub band_x_min: f32,
    /// Maximum x of a band end.
    pub band_x_max: f32,
    /// A band end's y is clamped to at least `ball_radius + band_y_margin`.
    pub band_y_margin: f32,
    /// Minimum distance between the band ends. Thumbs closer together than
    /// `min_width + 2 * band_offset` still give a band this wide, so the band is
    /// never a near-point a ball could slip past.
    pub min_width: f32,
    /// Both band ends sit this far straight above the point the thumbs map to (after
    /// the inset and width rules), so the thumbs don't hide the ends. The ends are
    /// then clamped into the field.
    pub band_lift: f32,
    /// Maximum distance between the band ends.
    pub max_width: f32,
    /// Fire width: a held ball fires when the band widens past this (the rate-snap and
    /// hold-snap rules are separate). It no longer decides when the band catches: a
    /// free band catches below [`Tunables::catch_width`].
    pub slack_width: f32,
    /// Fraction of the band's own normal velocity added on a taut bounce.
    pub swing_factor: f32,
    /// Speed multiplier applied on a taut bounce.
    pub bounce_gain: f32,
    /// A taut bounce's speed is scaled by `power_ref_width / band width`: the band's
    /// power is shared along its length. At this width the factor is 1.
    pub power_ref_width: f32,
    /// A free ball never goes slower than this (checked every simulation step, after
    /// gravity and after collisions; held balls are exempt). A wide or retreating
    /// band softens a ball without leaving it to crawl.
    pub min_ball_speed: f32,
    /// Speed of freshly spawned balls.
    pub base_ball_speed: f32,
    /// Speed cap applied after bounces.
    pub max_ball_speed: f32,
    /// Sag depth per unit of normal speed at the moment of a catch.
    pub sag_per_speed: f32,
    /// Maximum sag depth.
    pub sag_max: f32,
    /// Seconds over which the sag eases in after a catch (120 ms).
    pub sag_ease: f32,
    /// Visual-only sag of an idle slack band (no ball), at zero width.
    pub idle_sag: f32,
    /// Launch speed base when firing a caught ball.
    pub fire_base: f32,
    /// Extra launch speed per unit of widen rate (units/s).
    pub fire_per_rate: f32,
    /// Launch speed cap (it rises by the same `1 + hold_bonus * charge` factor as the launch speed).
    pub max_fire_speed: f32,
    /// Launch speed at or above which a shot is a power shot.
    pub power_threshold: f32,
    /// Widen rate (units/s) above which a holding band snaps.
    pub snap_rate: f32,
    /// Largest distance between the two touch points at which the band charges
    /// towards overcharge. Tighter than the thumb gap that
    /// clamps the band (`min_width + 2 * band_offset`), so the split needs a real pinch.
    pub overcharge_gap: f32,
    /// Seconds the touch points must stay within `overcharge_gap` (with no ball held)
    /// before the band is overcharged.
    pub overcharge_time: f32,
    /// Half-angle in degrees either side of the band normal at which a ball splits
    /// off an overcharged band (`min_vertical_frac` is enforced afterwards).
    pub split_angle_deg: f32,
    /// Each split half leaves at `split_angle_deg` plus a random 0 to this many degrees.
    pub split_angle_jitter_deg: f32,
    /// Smallest `j` of a split: one half leaves at `base_ball_speed * (1 + j)`, the
    /// other at `base_ball_speed * (1 - j)`.
    pub split_speed_jitter_min: f32,
    /// Largest `j` of a split (see `split_speed_jitter_min`).
    pub split_speed_jitter_max: f32,
    /// Fraction of `snap_rate` above which the near-snap warning starts (0.7).
    pub near_snap_frac: f32,
    /// Seconds the band is offline after a snap.
    pub snap_cooldown: f32,
    /// Seconds before a band can reform after a touch lifts.
    pub lift_cooldown: f32,
    /// Seconds for the hold charge to rise from 0 to 1 while a ball is caught (true
    /// time: the handicap does not scale it).
    pub hold_charge_time: f32,
    /// A fired ball's launch speed (and the cap on it) is multiplied by
    /// `1 + hold_bonus * charge`.
    pub hold_bonus: f32,
    /// Seconds after the catch at which a held ball snaps the band.
    pub hold_snap: f32,
    /// Length (seconds) of the near-snap warning ramp that ends at `hold_snap`.
    pub hold_snap_warn: f32,
    /// Fraction of `max_width` at which the near-snap warning for a full stretch starts.
    pub stretch_warn: f32,
    /// After a stretch snap the band stays offline until the requested width is below
    /// this fraction of `max_width` (and `snap_cooldown` has passed).
    pub snap_rearm: f32,
    /// Window (seconds) over which the widen rate is measured (100 ms).
    pub widen_window: f32,
    /// Shortest span (seconds) a width change is measured over inside that window.
    /// The widen rate is the steepest such chord ending now (see `FieldSim`).
    pub widen_min_span: f32,
    /// Downward speed of a ball released by a snap / lift.
    pub release_speed: f32,
    /// A free ball's vertical speed is at least this fraction of its speed, checked
    /// every simulation step (not only after bounces), so a ball is never left going
    /// side to side. Held balls are exempt.
    pub min_vertical_frac: f32,
    /// Speed of respawned balls.
    pub respawn_speed: f32,
    /// A ball passing within this distance of a fully open dimension hole's centre is sunk.
    pub well_sink_radius: f32,
    /// Well / hole / planet gravity constant G; acceleration is `G / (d^2 + softening)`.
    pub well_gravity: f32,
    /// Slingshot gravity: a well, hole or planet pulls this many times as hard while the
    /// ball is approaching it (its velocity points towards the attractor).
    pub gravity_in: f32,
    /// Slingshot gravity: ... and this many times as hard once the ball is moving
    /// away from it, so a ball is flung out rather than held.
    pub gravity_out: f32,
    /// Softening term added to `d^2` in the gravity law.
    pub well_softening: f32,
    /// Well / hole / planet influence radius (few attractors on a field).
    pub well_influence_small: f32,
    /// Influence radius when a field holds 6 or more attractors (not used by the
    /// wells-and-hole layouts, which hold at most two; kept for the sliders).
    pub well_influence_large: f32,
    /// Radius of a (bend-only) planet body.
    pub planet_radius: f32,
    /// Bumper radius.
    pub bumper_radius: f32,
    /// Speed multiplier a bumper applies.
    pub bumper_gain: f32,
    /// Seconds a bumper lives.
    pub bumper_lifetime: f32,
    /// Seconds a ghost must wait between bumpers (enforced by the session layer).
    pub bumper_cooldown: f32,
    /// Minimum transit time of a ball between fields, ms (session layer).
    pub transit_min_ms: u32,
    /// Seconds before an in-transit ball is respawned (session layer).
    pub in_transit_timeout: f32,
    /// Starting lives (session layer).
    pub lives: u32,
    /// Entry headings are clamped to within this many degrees of vertical.
    pub entry_max_angle_deg: f32,
    /// Seconds before the first window of gravity wells opens.
    pub well_first: f32,
    /// How long one window of wells lasts, fades included (seconds).
    pub well_life: f32,
    /// Shortest gap (seconds) between a well window closing and the next opening.
    pub well_gap_min: f32,
    /// Longest gap (seconds) between a well window closing and the next opening.
    pub well_gap_max: f32,
    /// Fewest wells in one window.
    pub wells_per_window_min: u32,
    /// Most wells in one window.
    pub wells_per_window_max: u32,
    /// Seconds a well takes to fade in, and again to fade out. Its pull ramps with
    /// the fade.
    pub well_fade: f32,
    /// Wells are at least this far from each other, from the previous window's
    /// wells and from a dimension hole that is open or scheduled to overlap.
    pub well_spacing: f32,
    /// Lowest x of a well centre.
    pub well_x_min: f32,
    /// Highest x of a well centre.
    pub well_x_max: f32,
    /// Lowest y of a well centre.
    pub well_y_min: f32,
    /// Highest y of a well centre.
    pub well_y_max: f32,
    /// Seconds before the first dimension hole opens.
    pub hole_first: f32,
    /// How long a dimension hole is open, fades included (seconds).
    pub hole_life: f32,
    /// Shortest gap (seconds) between a hole closing and the next opening.
    pub hole_gap_min: f32,
    /// Longest gap (seconds) between a hole closing and the next opening.
    pub hole_gap_max: f32,
    /// Seconds a hole takes to fade in, and again to fade out. It sinks nothing
    /// while fading.
    pub hole_fade: f32,
    /// Seconds between a ball sinking into a hole and its copies coming out of
    /// the opponents' holes.
    pub hole_transit: f32,
    /// Lowest x of a hole centre.
    pub hole_x_min: f32,
    /// Highest x of a hole centre.
    pub hole_x_max: f32,
    /// Lowest y of a hole centre.
    pub hole_y_min: f32,
    /// Highest y of a hole centre.
    pub hole_y_max: f32,
    /// Lowest x at which a freshly dropped ball enters.
    pub entry_x_min: f32,
    /// Highest x at which a freshly dropped ball enters.
    pub entry_x_max: f32,
}

impl Default for Tunables {
    fn default() -> Self {
        Self {
            field_w: 1.0,
            field_h: 2.0,
            sim_step: 1.0 / 120.0,
            touch_zone_frac: 0.28,
            ball_radius: 0.035,
            band_offset: 0.15,
            band_x_min: 0.02,
            band_x_max: 0.98,
            band_y_margin: 0.02,
            min_width: 0.14,
            band_lift: 0.05,
            max_width: 0.60,
            slack_width: 0.30,
            swing_factor: 0.8,
            bounce_gain: 1.04,
            power_ref_width: 0.30,
            min_ball_speed: 0.8,
            base_ball_speed: 0.9,
            max_ball_speed: 2.6,
            sag_per_speed: 0.12,
            sag_max: 0.30,
            sag_ease: 0.12,
            idle_sag: 0.06,
            fire_base: 1.0,
            fire_per_rate: 0.8,
            max_fire_speed: 3.2,
            power_threshold: 1.8,
            snap_rate: 4.0,
            overcharge_gap: 0.33,
            overcharge_time: 0.4,
            split_angle_deg: 10.0,
            split_angle_jitter_deg: 6.0,
            split_speed_jitter_min: 0.05,
            split_speed_jitter_max: 0.20,
            near_snap_frac: 0.7,
            snap_cooldown: 1.0,
            lift_cooldown: 0.5,
            hold_charge_time: 1.5,
            hold_bonus: 0.5,
            hold_snap: 2.0,
            hold_snap_warn: 0.5,
            stretch_warn: 0.85,
            snap_rearm: 0.9,
            widen_window: 0.1,
            widen_min_span: 1.0 / 40.0,
            release_speed: 0.5,
            min_vertical_frac: 0.45,
            respawn_speed: 0.8,
            well_sink_radius: 0.05,
            well_gravity: 0.05,
            gravity_in: 1.6,
            gravity_out: 0.4,
            well_softening: 0.01,
            well_influence_small: 0.28,
            well_influence_large: 0.20,
            planet_radius: 0.06,
            bumper_radius: 0.05,
            bumper_gain: 1.10,
            bumper_lifetime: 6.0,
            bumper_cooldown: 4.0,
            transit_min_ms: 350,
            in_transit_timeout: 3.0,
            lives: 3,
            entry_max_angle_deg: 45.0,
            well_first: 12.0,
            well_life: 8.0,
            well_gap_min: 6.0,
            well_gap_max: 12.0,
            wells_per_window_min: 1,
            wells_per_window_max: 2,
            well_fade: 0.75,
            well_spacing: 0.35,
            well_x_min: 0.2,
            well_x_max: 0.8,
            well_y_min: 0.7,
            well_y_max: 1.7,
            hole_first: 40.0,
            hole_life: 6.0,
            hole_gap_min: 35.0,
            hole_gap_max: 60.0,
            hole_fade: 0.75,
            hole_transit: 0.6,
            hole_x_min: 0.2,
            hole_x_max: 0.8,
            hole_y_min: 1.15,
            hole_y_max: 1.75,
            entry_x_min: 0.2,
            entry_x_max: 0.8,
        }
    }
}

/// How far above `min_width` a band may be and still catch (field units).
/// With the default minimum of 0.14, the catch threshold is 0.21.
pub const CATCH_MARGIN: f32 = 0.07;

impl Tunables {
    /// A band narrower than this catches a ball (Slack); any wider band that is not
    /// holding or overcharged is Taut and bounces. Capped at `slack_width` so a
    /// fresh catch can never fire at once.
    pub fn catch_width(&self) -> f32 {
        (self.min_width + CATCH_MARGIN).min(self.slack_width)
    }

    /// The fastest a ball may arrive on a field (lane hand-off, host entry, hole
    /// copy): the charged fire speed, `max_fire_speed * (1 + hold_bonus)`.
    pub fn max_arrival_speed(&self) -> f32 {
        self.max_fire_speed * (1.0 + self.hold_bonus.max(0.0))
    }

    /// Height of the thumb touch zone in field units.
    pub fn touch_zone_height(&self) -> f32 {
        self.touch_zone_frac * self.field_h
    }

    /// Influence radius for a field holding `well_count` attractors: the small
    /// radius up to 3, the large radius from 6, linear between.
    pub fn influence_for(&self, well_count: usize) -> f32 {
        if well_count <= 3 {
            self.well_influence_small
        } else if well_count >= 6 {
            self.well_influence_large
        } else {
            let t = (well_count - 3) as f32 / 3.0;
            self.well_influence_small + (self.well_influence_large - self.well_influence_small) * t
        }
    }
}
