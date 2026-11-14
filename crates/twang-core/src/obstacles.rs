//! The obstacles that come and go on a field: gravity wells and the dimension
//! hole.
//!
//! Both are **pure functions of the match seed and a field's time**, so every
//! phone can work out (and draw) any field's obstacles without being told about
//! them. They are the same on every field at the same moment; in Duel the wells
//! of the higher slot are x-mirrored (`mirrored`), so the two fields line up end to
//! end. The hole is never mirrored.
//!
//! Each schedule is a chain of windows walked from the start of the match with a
//! seeded generator, so the sequence does not depend on the time asked about. A
//! walk is capped at [`MAX_WINDOWS`] windows: past that a field simply has no more
//! of that obstacle (the same on every phone).

use crate::layout::rng_from;
use crate::tunables::Tunables;
use glam::Vec2;
use rand::Rng;

/// How many windows of one schedule are ever walked. At default tunables that is
/// some four hours of wells and a day of holes.
pub const MAX_WINDOWS: u32 = 1024;

/// How many positions a window of wells tries for each well before it gives up and
/// the whole window is skipped.
pub const PLACEMENT_TRIES: u32 = 32;

const SALT_WELLS: u64 = 0x3E11_0000;
const SALT_HOLE: u64 = 0x401E_0000;

/// A gravity well that is showing (possibly still fading in or already fading
/// out). It bends balls and never sinks them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Well {
    /// Centre in field coordinates (already mirrored for the field it was asked of).
    pub pos: Vec2,
    /// Body radius (for drawing).
    pub radius: f32,
    /// Radius inside which the well bends a ball's path.
    pub influence: f32,
    /// How present it is, 0..=1: 1 once fully in, easing to 0 over the fades. The
    /// pull is scaled by this; draw it at this size.
    pub fade: f32,
}

/// One window of wells in the schedule.
#[derive(Clone, Debug, PartialEq)]
pub struct WellWindow {
    /// Place in the schedule (0 is the first window). A skipped window has no wells.
    pub index: u32,
    /// Seconds the window opens.
    pub start: f64,
    /// Seconds it closes (`start + well_life`).
    pub end: f64,
    /// Where its wells sit (empty when the window was skipped).
    pub wells: Vec<Vec2>,
}

/// One scheduled opening of the dimension hole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoleWindow {
    /// Place in the schedule (0 is the first to open). This is what
    /// `Exit::Dimension { window }` names.
    pub index: u32,
    /// Centre in field coordinates (the same on every field).
    pub pos: Vec2,
    /// Seconds it begins to open.
    pub start: f64,
    /// Seconds it has closed (`start + hole_life`).
    pub end: f64,
}

impl HoleWindow {
    /// True when `time` falls in the window, widened by `tolerance` seconds either
    /// side (fades included): the host's check of a reported sink.
    pub fn contains(&self, time: f64, tolerance: f64) -> bool {
        time >= self.start - tolerance && time < self.end + tolerance
    }

    /// True when `time` falls in the part of the window where the hole is fully open
    /// (`[start + hole_fade, end - hole_fade]`, fades excluded), widened by
    /// `tolerance` seconds either side: the host's check of a reported sink.
    pub fn contains_open(&self, time: f64, tolerance: f64, t: &Tunables) -> bool {
        let fade = t.hole_fade.max(0.0) as f64;
        time >= self.start + fade - tolerance && time <= self.end - fade + tolerance
    }

    /// The hole as it looks at `time`; `None` outside the window.
    pub fn hole_at(&self, time: f64, t: &Tunables) -> Option<Hole> {
        if !(time >= self.start && time < self.end) {
            return None;
        }
        let fade = fade_at(time - self.start, self.end - time, t.hole_fade);
        Some(Hole {
            window: self.index,
            pos: self.pos,
            fade,
            is_open: fade >= 1.0,
            start: self.start,
            end: self.end,
        })
    }
}

/// The dimension hole while it is showing (possibly fading in or out).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hole {
    /// Which window of the schedule it is (see [`HoleWindow::index`]).
    pub window: u32,
    /// Centre in field coordinates.
    pub pos: Vec2,
    /// How open it is, 0..=1: 1 once fully open, easing to 0 over the fades. Draw it
    /// at this size.
    pub fade: f32,
    /// True while fully open (`fade >= 1`), which is the only time it sinks a ball.
    pub is_open: bool,
    /// Seconds it began to open.
    pub start: f64,
    /// Seconds it has closed.
    pub end: f64,
}

fn fade_at(age: f64, left: f64, fade: f32) -> f32 {
    let f = (fade as f64).max(1.0e-6);
    (age / f).min(left / f).clamp(0.0, 1.0) as f32
}

fn range(lo: f32, hi: f32) -> (f32, f32) {
    (lo, hi.max(lo))
}

fn usable(time: f64, life: f32) -> bool {
    time.is_finite() && time >= 0.0 && life.is_finite() && life > 0.0
}

/// The hole schedule: every window in order, up to [`MAX_WINDOWS`].
struct HoleWalk<'a> {
    rng: rand_pcg::Pcg64Mcg,
    t: &'a Tunables,
    next_start: f64,
    index: u32,
}

impl<'a> HoleWalk<'a> {
    fn new(seed: u64, t: &'a Tunables) -> Self {
        let ok = t.hole_life.is_finite() && t.hole_life > 0.0 && t.hole_first.is_finite();
        Self {
            rng: rng_from(seed, SALT_HOLE),
            t,
            next_start: t.hole_first.max(0.0) as f64,
            index: if ok { 0 } else { MAX_WINDOWS },
        }
    }
}

impl Iterator for HoleWalk<'_> {
    type Item = HoleWindow;

    fn next(&mut self) -> Option<HoleWindow> {
        if self.index >= MAX_WINDOWS {
            return None;
        }
        let t = self.t;
        // Fixed draws per window (x, y, then the gap that follows), so the sequence is
        // the same whatever time it is asked about.
        let (x_lo, x_hi) = range(t.hole_x_min, t.hole_x_max);
        let (y_lo, y_hi) = range(t.hole_y_min, t.hole_y_max);
        let (g_lo, g_hi) = range(t.hole_gap_min.max(0.0), t.hole_gap_max);
        let pos = Vec2::new(
            self.rng.gen_range(x_lo..=x_hi),
            self.rng.gen_range(y_lo..=y_hi),
        );
        let gap = self.rng.gen_range(g_lo..=g_hi) as f64;
        let start = self.next_start;
        let end = start + t.hole_life as f64;
        let w = HoleWindow {
            index: self.index,
            pos,
            start,
            end,
        };
        self.next_start = end + gap;
        self.index += 1;
        Some(w)
    }
}

/// Window `index` of the dimension-hole schedule, or `None` past [`MAX_WINDOWS`].
/// The host uses it to find where a sunk ball's copies come out.
pub fn hole_window(seed: u64, index: u32, t: &Tunables) -> Option<HoleWindow> {
    HoleWalk::new(seed, t).nth(index as usize)
}

/// The dimension hole at `time` seconds of a field's clock, if one is showing.
/// The same on every field. Pure; costs at most [`MAX_WINDOWS`] steps.
pub fn hole_at(seed: u64, time: f64, t: &Tunables) -> Option<Hole> {
    if !usable(time, t.hole_life) {
        return None;
    }
    for w in HoleWalk::new(seed, t) {
        if w.start > time {
            break;
        }
        if time < w.end {
            return w.hole_at(time, t);
        }
    }
    None
}

/// Every hole window that opens at or before `until` seconds (capped at
/// [`MAX_WINDOWS`]).
pub fn hole_windows(seed: u64, until: f64, t: &Tunables) -> Vec<HoleWindow> {
    if !usable(until.max(0.0), t.hole_life) {
        return Vec::new();
    }
    HoleWalk::new(seed, t)
        .take_while(|w| w.start <= until)
        .collect()
}

/// The well schedule's windows that open at or before `until` seconds, in order
/// (skipped ones included, with no wells), at most [`MAX_WINDOWS`]. `mirrored`
/// x-mirrors every well (Duel's higher slot).
///
/// Each window's wells sit at x in `[well_x_min, well_x_max]`, y in
/// `[well_y_min, well_y_max]`, at least `well_spacing` from each other, from the
/// previous window's wells and from any dimension hole whose window overlaps theirs
/// (and from that hole's x-mirror, so the rule also holds on the mirrored field).
/// Each well is re-drawn from the seeded stream until it fits; after
/// [`PLACEMENT_TRIES`] failed tries the whole window is skipped.
pub fn well_windows(seed: u64, mirrored: bool, until: f64, t: &Tunables) -> Vec<WellWindow> {
    let mut out = Vec::new();
    if !usable(until.max(0.0), t.well_life) || !t.well_first.is_finite() {
        return out;
    }
    let mut rng = rng_from(seed, SALT_WELLS);
    let (x_lo, x_hi) = range(t.well_x_min, t.well_x_max);
    let (y_lo, y_hi) = range(t.well_y_min, t.well_y_max);
    let (g_lo, g_hi) = range(t.well_gap_min.max(0.0), t.well_gap_max);
    let (c_lo, c_hi) = (
        t.wells_per_window_min,
        t.wells_per_window_max.max(t.wells_per_window_min),
    );
    let flip = |p: Vec2| {
        if mirrored {
            Vec2::new(t.field_w - p.x, p.y)
        } else {
            p
        }
    };
    let mut holes = HoleWalk::new(seed, t);
    let mut seen_holes: Vec<HoleWindow> = Vec::new();
    let mut start = t.well_first.max(0.0) as f64;
    let mut prev: Vec<Vec2> = Vec::new();
    for index in 0..MAX_WINDOWS {
        if start > until {
            break;
        }
        let end = start + t.well_life as f64;
        // Holes up to the end of this window, then the ones that overlap it.
        while seen_holes.last().is_none_or(|h| h.start < end) {
            match holes.next() {
                Some(h) => seen_holes.push(h),
                None => break,
            }
        }
        let mut avoid: Vec<Vec2> = prev.clone();
        for h in seen_holes.iter().filter(|h| h.start < end && h.end > start) {
            avoid.push(h.pos);
            avoid.push(Vec2::new(t.field_w - h.pos.x, h.pos.y));
        }
        let count = rng.gen_range(c_lo..=c_hi);
        let mut placed: Vec<Vec2> = Vec::new();
        for _ in 0..count {
            let mut found = None;
            for _ in 0..PLACEMENT_TRIES {
                let p = Vec2::new(rng.gen_range(x_lo..=x_hi), rng.gen_range(y_lo..=y_hi));
                if avoid
                    .iter()
                    .chain(placed.iter())
                    .all(|q| p.distance(*q) >= t.well_spacing)
                {
                    found = Some(p);
                    break;
                }
            }
            match found {
                Some(p) => placed.push(p),
                None => {
                    placed.clear();
                    break;
                }
            }
        }
        let gap = rng.gen_range(g_lo..=g_hi) as f64;
        out.push(WellWindow {
            index,
            start,
            end,
            wells: placed.iter().map(|&p| flip(p)).collect(),
        });
        prev = placed;
        start = end + gap;
    }
    out
}

/// The gravity wells showing at `time` seconds of a field's clock (fading ones
/// included, see [`Well::fade`]); at most one window's worth. `mirrored`: this is
/// the higher slot's field in a Duel (x-mirrored). Pure and deterministic; costs at
/// most [`MAX_WINDOWS`] windows whatever `time` is.
pub fn wells_at(seed: u64, mirrored: bool, time: f64, t: &Tunables) -> Vec<Well> {
    if !usable(time, t.well_life) {
        return Vec::new();
    }
    let Some(w) = well_windows(seed, mirrored, time, t)
        .into_iter()
        .rev()
        .find(|w| time < w.end)
    else {
        return Vec::new();
    };
    let fade = fade_at(time - w.start, w.end - time, t.well_fade);
    w.wells
        .iter()
        .map(|&pos| Well {
            pos,
            radius: t.planet_radius,
            influence: t.influence_for(1),
            fade,
        })
        .collect()
}
