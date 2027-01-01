//! Ember rocks: what every bumper looks like. A dark, angular rock that cracks open a little more
//! with each hit, glowing inside in its own colour, then comes apart into the very pieces the
//! cracks outlined; one that moves leaves a soft glow and bright sparks behind it.
//!
//! A level's rocks each get a colour at random when the level starts ([`dress`]) and keep it.
//! One nobody dressed (the Arcade's, a custom match's) takes its colour from where it is, so it
//! keeps it too. A ghost's rock glows in the ghost's colour: whose it is matters there.

use crate::render::canvas::Canvas;
use crate::render::color::{Rgba, StyleColors};
use crate::util::Rng;
use std::f32::consts::TAU;
use twang_core::{BumperPath, ChipView, FieldExtras, FieldSim, RockSource, Slot, StaticBumper, Vec2};

/// The colours of a rock's fire. None is the violet of a gravity well or the cyan of the band.
pub const EMBERS: [u32; 6] = [0xff6a3d, 0xffb84d, 0xff4f7b, 0xf062d8, 0x5fe08a, 0x5aa9ff];

/// How long the tail is, in seconds of the rock's path.
const TAIL_SECS: f64 = 3.6;
/// Glows along the tail: enough that they run together.
const TAIL_STEPS: usize = 26;
/// A spark is shed this often (seconds), and burns this long.
const SPARK_EVERY: f64 = 0.15;
const SPARK_SECS: f64 = 2.8;
/// How long a rock flares after a ball hits it (seconds).
pub const FLARE_SECS: f32 = 0.45;

/// Pieces a rock breaks into, and how far each one's pivot is from the middle of it, in radii.
/// `shapes.wgsl` cuts the rock to the same five.
const CELLS: usize = 5;
const PIVOT: f32 = 0.5;
/// A piece takes this long to get from its place in the rock to its flight (seconds).
const EASE_SECS: f32 = 0.25;

/// A rock as it is now, for drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rock {
    pub pos: Vec2,
    pub radius: f32,
    pub hp: u8,
    pub slot: usize,
    /// Picks its colour and its shape.
    pub look: u32,
    /// The bumper it is, for where it has been.
    of: StaticBumper,
    time: f64,
}

impl Rock {
    /// The rocks on `sim`'s field at field time `time`.
    pub fn on(sim: &FieldSim, time: f64) -> Vec<Rock> {
        sim.extras()
            .bumpers
            .iter()
            .enumerate()
            .filter(|(i, _)| sim.rock_hp(*i) > 0)
            .map(|(slot, b)| Rock {
                slot,
                hp: sim.rock_hp(slot),
                pos: b.pos_at(time),
                radius: b.radius,
                look: look_of(b),
                of: *b,
                time,
            })
            .collect()
    }

    /// The colour of its fire.
    pub fn tint(&self) -> Rgba {
        tint(self.look)
    }

    pub fn moves(&self) -> bool {
        self.of.moves()
    }
}

/// The colour that goes with a look.
pub fn tint(look: u32) -> Rgba {
    Rgba::hex(EMBERS[look as usize % EMBERS.len()])
}

/// The look it was given, or one worked out from where it is.
fn look_of(b: &StaticBumper) -> u32 {
    if b.look != 0 {
        return b.look;
    }
    let phase = match b.path {
        BumperPath::Orbit { phase, .. } => phase,
        BumperPath::Still => 0.0,
    };
    let k = [b.pos.x, b.pos.y, phase]
        .iter()
        .fold(0x811c_9dc5u32, |h, v| {
            (h ^ v.to_bits()).wrapping_mul(0x0100_0193)
        });
    (k ^ (k >> 15)).max(1)
}

/// Give each rock of a level its colour for this run: at random, no two alike.
pub fn dress(extras: &mut FieldExtras, seed: u64) {
    let mut rng = Rng::new(seed ^ 0x0E3B_E255);
    let n = EMBERS.len();
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        order.swap(i, rng.next_u64() as usize % (i + 1));
    }
    for (i, b) in extras.bumpers.iter_mut().enumerate() {
        // The colour is the look modulo the palette; the rest of it is the shape.
        let shape = 1 + (rng.next_u64() % 1000) as u32;
        b.look = shape * n as u32 + order[i % n] as u32;
    }
}

/// A cheap fixed random number in 0..1 for spark `k` of rock `look`.
fn spark01(look: u32, k: i64, salt: u32) -> f32 {
    let mut h = look.wrapping_mul(0x9E37_79B1)
        ^ (k as u32).wrapping_mul(0x85EB_CA77)
        ^ salt.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    (h ^ (h >> 15)) as f32 / u32::MAX as f32
}

/// The glow and the sparks behind a moving rock (nothing behind one that stays put). `map`
/// takes a field point to the screen, `scale` is screen points per field unit.
pub fn draw_tail(canvas: &mut Canvas, r: &Rock, map: impl Fn(Vec2) -> Vec2, scale: f32) {
    if !r.moves() {
        return;
    }
    let (tint, size) = (r.tint(), r.radius * scale);
    // Wide glows that overlap and thin out: soft right across, with no line down the middle.
    for i in 0..TAIL_STEPS {
        let u = (i as f32 + 0.5) / TAIL_STEPS as f32;
        let at = r.of.pos_at(r.time - TAIL_SECS * u as f64);
        let fade = (1.0 - u) * (1.0 - u);
        canvas.glow(
            map(at),
            size * (1.55 - 0.75 * u),
            tint.intensity(0.15 * fade),
        );
    }
    // Sparks: each stays about where it was shed, drifting outwards as it burns out.
    let now = r.time / SPARK_EVERY;
    for j in 0..(SPARK_SECS / SPARK_EVERY) as i64 {
        let k = now.floor() as i64 - j;
        let born = k as f64 * SPARK_EVERY;
        let age = ((r.time - born) / SPARK_SECS) as f32;
        if !(0.0..1.0).contains(&age) {
            continue;
        }
        let a = spark01(r.look, k, 1) * std::f32::consts::TAU;
        let out = r.radius * (0.25 + 0.6 * spark01(r.look, k, 2) + 0.55 * age);
        let p = map(r.of.pos_at(born) + Vec2::new(a.cos(), a.sin()) * out);
        let burn = (1.0 - age) * (0.75 + 0.25 * (r.time as f32 * 9.0 + a).sin());
        let dot = size * (0.045 + 0.075 * spark01(r.look, k, 3)) * (1.0 - 0.5 * age);
        canvas.glow(p, dot * 3.6, tint.intensity(0.9 * burn));
        canvas.circle_add(
            p,
            dot.max(0.6),
            tint.whiten(0.55 * (1.0 - age) + 0.15).intensity(2.6 * burn),
        );
    }
}

/// The cues and bursts of a full or a rotated miniature field, under its chunks.
/// The caller clips this draw span to its viewport, including partial bursts.
pub(crate) fn draw_effects(canvas: &mut Canvas, v: &super::FieldView, map: impl Fn(Vec2) -> Vec2, scale: f32, dim: f32) {
    // Keep the landing point fixed. The stem always ends at the moving
    // arrowhead, aligned with the actual incoming velocity after rotation.
    for &(pos, dir, progress) in &v.shard_warnings {
        let start = map(pos + dir * 0.045);
        let tip = map(pos + dir * (0.22 + 0.16 * progress));
        let axis = (tip - start).normalize_or_zero();
        let across = Vec2::new(-axis.y, axis.x);
        let wing = (scale * 0.052).clamp(3.0, 15.0);
        let base = tip - axis * wing;
        let radius = (scale * 0.008).clamp(1.5, 3.0);
        let amber = Rgba::hex(0xffae38).intensity(dim * (1.0 + 0.25 * progress));
        canvas.glow_line(start, tip, radius * 3.5, amber.intensity(0.24));
        // Outline the entire arrow before its fill so the joints stay solid
        // and the direction remains legible over bright lanes and wells.
        for (r, color) in [(radius + 1.4, Rgba::hex(0x140d19)), (radius, amber)] {
            canvas.capsule(start, tip, r, color, 0.0);
            for sign in [-1.0, 1.0] {
                canvas.capsule(base + across * (sign * wing * 0.85), tip, r, color, 0.0);
            }
        }
    }
    for &(pos, age) in &v.shard_pops {
        let t = age / 0.16;
        let c = map(pos);
        let ice = Rgba::hex(0x80efff).intensity(dim * (1.0 - t));
        canvas.glow(c, scale * 0.06, ice.intensity(0.65));
        canvas.ring(c, scale * (0.014 + 0.055 * t), 1.4, ice.intensity(1.8), 1.0);
    }
    let ember = Rgba::hex(0xffb574).intensity(dim);
    for &(pos, count, age) in &v.rock_bursts {
        let t = age / 0.32;
        let c = map(pos);
        if count == 0 {
            canvas.glow(c, scale * 0.09, ember.intensity(0.65 * (1.0 - t)));
        } else if age < 0.10 {
            // Both start from nothing behind the pieces, which are still the rock.
            let t = age / 0.10;
            canvas.glow(c, scale * 0.06, ember.intensity(0.96 * t * (1.0 - t)));
        }
        if count > 0 && age > 0.0 {
            // Grit thrown off the broken faces: uneven, slowing and burning out. Scattered from
            // the spot itself, so every phone sees the same and nothing is drawn from an RNG.
            let out = 1.0 - (1.0 - t) * (1.0 - t);
            let fade = (1.0 - t) * (1.0 - t) * (age / 0.03).min(1.0);
            for k in 0..3 * count as u32 {
                let wild = ((k as f32 * 12.9898 + pos.x * 78.233 + pos.y * 37.719).sin() * 43758.547).rem_euclid(1.0);
                let dir = Vec2::from_angle(k as f32 * 2.4 + pos.x * 40.0 + wild);
                let r = scale * (0.003 + 0.0035 * (1.0 - wild)) * (1.0 - 0.5 * t);
                canvas.soft_circle(c + dir * scale * (0.025 + out * (0.03 + 0.12 * wild)), r.max(0.5), r.max(0.5),
                    ember.intensity(1.1 * fade), 1.0);
            }
        }
    }
}

/// The chunks of a miniature field, where a piece of rock would be a speck: small plain chips.
/// Derive the tumble from the flight vector and simulation age, without sampling or advancing
/// any RNG.
pub(crate) fn draw_chips(canvas: &mut Canvas, v: &super::FieldView, map: impl Fn(Vec2) -> Vec2, dim: f32, roster: &dyn super::Looks) {
    for chip in &v.fragments {
        let color = match chip.source {
            RockSource::Fixture(b) => tint(look_of(&b)),
            RockSource::Ghost(by) => roster.rgba(by),
        };
        let dir = chip.velocity.y.atan2(chip.velocity.x);
        let facet = (dir * 7.0).sin().abs();
        let spin = (14.0 + 9.0 * facet) * if chip.velocity.x < 0.0 { -1.0 } else { 1.0 };
        let angle = dir + spin * chip.age;
        canvas.chip(map(chip.pos), 1.9, angle, facet, color.whiten(0.16).intensity(1.32 * dim));
    }
}

/// How each broken rock was turned when it broke, for as long as its pieces fly. Effect time
/// and a chunk's age drift apart (slow motion, another phone's frames), and a piece that
/// changed its mind about which one it is would be seen to.
#[derive(Default)]
pub struct Breaks(Vec<(Option<Slot>, u32, f32)>);

impl Breaks {
    // Ghost rocks and fixtures are numbered apart.
    fn owner(chip: &ChipView) -> Option<Slot> {
        match chip.source {
            RockSource::Ghost(by) => Some(by),
            RockSource::Fixture(_) => None,
        }
    }

    fn turn(&mut self, chip: &ChipView, look: u32, time: f32) -> f32 {
        let by = Self::owner(chip);
        if let Some(b) = self.0.iter().find(|b| (b.0, b.1) == (by, chip.placement)) {
            return b.2;
        }
        let turn = turn_of(look, time - chip.age);
        self.0.push((by, chip.placement, turn));
        turn
    }

    fn forget_gone(&mut self, chips: &[ChipView]) {
        self.0.retain(|b| chips.iter().any(|c| (b.0, b.1) == (Self::owner(c), c.placement)));
    }
}

/// The piece that flight `index` takes from a rock turned by `turn`, broken by something going
/// along `heading`. The flights fan across the heading in ascending field angle, so the pieces
/// are dealt in the same order, starting behind the rock: no two change places on the way.
fn cell_of(index: u8, turn: f32, heading: Vec2) -> u8 {
    // The screen turns the other way from the field.
    let from_heading = |cell: u8| {
        let a = -(turn + cell as f32 * TAU / CELLS as f32) - heading.to_angle();
        (a + TAU * 0.5).rem_euclid(TAU)
    };
    let mut order: [u8; CELLS] = std::array::from_fn(|k| k as u8);
    order.sort_by(|a, b| from_heading(*a).total_cmp(&from_heading(*b)));
    order[index as usize % CELLS]
}

/// Where a piece's pivot is from the middle of its rock, on screen, in radii.
pub(crate) fn pivot(cell: u8, turn: f32) -> Vec2 {
    Vec2::from_angle(turn + cell as f32 * TAU / CELLS as f32) * PIVOT
}

/// The chunks of a full-size field: each one a piece of the rock it came from, starting in its
/// place there and easing onto its flight, tumbling as its broken edges cool.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_pieces(
    canvas: &mut Canvas, v: &super::FieldView, breaks: &mut Breaks, time: f32, map: impl Fn(Vec2) -> Vec2, scale: f32, roster: &dyn super::Looks,
) {
    breaks.forget_gone(&v.fragments);
    let mut pieces = Vec::with_capacity(v.fragments.len());
    for chip in &v.fragments {
        let (look, radius, left, right) = match chip.source {
            RockSource::Fixture(b) => (look_of(&b), b.radius, tint(look_of(&b)), tint(look_of(&b))),
            RockSource::Ghost(by) => {
                let s = roster.style(by);
                (ghost_look(chip.placement), v.ghost_radius, s.a_rgba(), s.b_rgba())
            }
        };
        let radius = radius * scale;
        let turn = breaks.turn(chip, look, time);
        // One from another field left its rock there: it comes in cooling and on its flight.
        let (cell, age, out) = match chip.heading {
            Some(heading) => (cell_of(chip.index, turn, heading), chip.age, 1.0 - smoothstep(0.0, EASE_SECS, chip.age)),
            None => (chip.index % CELLS as u8, chip.age + EASE_SECS, 0.0),
        };
        let away = pivot(cell, turn);
        let at = map(chip.pos) + away * radius * out;
        let apart = 1.0 - (-age / 0.35).exp();
        // It keeps the colour of its own side of the rock however it turns.
        let own = left.lerp(right, smoothstep(-0.5, 0.5, away.x));
        let (left, right) = (left.lerp(own, apart), right.lerp(own, apart));
        let (rate, way) = (spark01(look, chip.index as i64, 5), spark01(look, chip.index as i64, 6));
        let tumble = (1.5 + 2.5 * rate) * if way < 0.5 { -1.0 } else { 1.0 };
        pieces.push((at, radius, look, turn + tumble * chip.age, cell, apart, left, right));
        // At first the five glows add up to the rock's own.
        canvas.glow(at, radius * (1.7 - 0.5 * apart), own.intensity(0.045 + 0.2 * apart));
    }
    for (at, radius, look, turn, cell, apart, left, right) in pieces {
        canvas.rock_piece(at, radius, turn.rem_euclid(TAU), seed_of(look), breathe(look, time), cell, apart, left, right);
    }
}

fn smoothstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The look of a player's rock, from its placement serial: every phone and every chunk of it has
/// that, wherever the rock goes.
pub(crate) fn ghost_look(placement: u32) -> u32 {
    let h = placement.wrapping_mul(0x9E37_79B1);
    h ^ (h >> 15)
}

// A look picks the rock's shape, which way it turns and where it starts. Keep the numbers
// small: do not send a 32-bit hash to GPU trig functions.
fn seed_of(look: u32) -> f32 {
    (look % 97) as f32
}

fn phase_of(look: u32) -> f32 {
    (look % 4096) as f32 * (TAU / 4096.0)
}

fn breathe(look: u32, time: f32) -> f32 {
    0.85 + 0.15 * (time * 1.7 + phase_of(look)).sin()
}

/// How far the rock has turned by effect time `time`, clockwise on screen.
fn turn_of(look: u32, time: f32) -> f32 {
    let spin = if look.is_multiple_of(2) { 0.16 } else { -0.16 };
    (time * spin + phase_of(look)).rem_euclid(TAU)
}

/// The rock itself at screen point `c`, `radius` in points. `flare` (0..1) is how lately a ball
/// hit it, `life` (0..1) fades the whole rock; `right` is the fire on its right-hand side.
#[allow(clippy::too_many_arguments)]
pub fn draw_body(
    canvas: &mut Canvas,
    c: Vec2,
    radius: f32,
    look: u32,
    left: Rgba,
    right: Rgba,
    time: f32,
    flare: f32,
    life: f32,
    hp: u8,
) {
    if hp == 0 { return; }
    let breathe = breathe(look, time);
    canvas.glow(
        c,
        radius * (1.9 + 0.8 * flare),
        left.lerp(right, 0.5)
            .intensity((0.2 * breathe + 0.45 * flare) * life),
    );
    canvas.rock(
        c,
        radius,
        turn_of(look, time),
        seed_of(look),
        breathe + 1.2 * flare,
        5u8.saturating_sub(hp),
        left.alpha(life),
        right,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(n: usize) -> FieldExtras {
        FieldExtras {
            bumpers: (0..n)
                .map(|i| StaticBumper::still(Vec2::new(0.2 + 0.2 * i as f32, 1.2), 0.05))
                .collect(),
            ..FieldExtras::default()
        }
    }

    /// The whole rocks and the pieces of rock on a canvas.
    fn stones(c: &Canvas) -> (Vec<crate::render::canvas::Instance>, Vec<crate::render::canvas::Instance>) {
        c.items.iter().filter(|it| it.kind == crate::render::Kind::Rock as u32).partition(|it| it.soft < 5.0)
    }

    fn field() -> FieldSim {
        use twang_core::{FieldLayout, Mode, Tunables};
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0);
        sim.enable_local_asteroids(47);
        sim
    }

    #[test]
    fn asteroid_pieces_keep_source_tint_and_tumble_after_slot_removal() {
        use crate::game::{FieldView, StyledRoster};
        let mut sim = field();
        let mut extras = level(1);
        extras.bumpers[0].look = 7;
        let at = extras.bumpers[0].pos;
        sim.set_extras(extras);
        sim.spawn_ball_at(1, at - Vec2::Y * 0.09, Vec2::Y * 4.8, None);
        sim.step(1.0 / 120.0);
        sim.set_extras(FieldExtras::default());
        let mut breaks = Breaks::default();
        let mut render = |sim: &FieldSim| {
            let view = FieldView::from_sim(sim, 0.0, vec![]);
            let mut full = Canvas::new();
            draw_pieces(&mut full, &view, &mut breaks, 2.0, |p| p * 165.0, 165.0, &StyledRoster::default());
            let (whole, pieces) = stones(&full);
            assert!(whole.is_empty());
            assert_eq!(pieces.len(), 5);
            for p in &pieces {
                assert_eq!((p.color, p.b[1], p.radius), (tint(7).0, 7.0, 0.05 * 165.0));
            }
            // A miniature field keeps its small plain chips.
            let mut mini = Canvas::new();
            draw_chips(&mut mini, &view, |p| p * 56.0, 1.0, &StyledRoster::default());
            assert_eq!(mini.len(), 5);
            assert!(mini.items.iter().all(|it| it.kind == crate::render::Kind::Chip as u32
                && it.radius == 1.9 && it.color == tint(7).whiten(0.16).intensity(1.32).0));
            (pieces.iter().map(|p| p.b[0]).collect::<Vec<_>>(), mini.items[0].b[0])
        };
        let (first, chip) = render(&sim);
        for _ in 0..6 { sim.step(1.0 / 120.0); }
        let (later, turned) = render(&sim);
        assert!((turned - chip).abs() > 0.3);
        for (a, b) in first.iter().zip(&later) {
            let turn = (b - a + 3.0 * TAU / 2.0).rem_euclid(TAU) - TAU / 2.0;
            assert!((0.074..0.201).contains(&turn.abs()), "0.05 s at 1.5 to 4 rad/s, not {turn}");
        }
    }

    #[test]
    fn a_rock_is_one_shape_that_takes_every_hit_as_cracks() {
        for radius in [2.5, 9.0, 24.0] {
            let drawn = |hp| {
                let mut c = Canvas::new();
                draw_body(&mut c, Vec2::ZERO, radius, u32::MAX, Rgba::WHITE, Rgba::WHITE,
                    120.0, 0.0, 1.0, hp);
                c
            };
            assert!(drawn(0).is_empty());
            for hp in 1..=5u8 {
                let c = drawn(hp);
                let (whole, pieces) = stones(&c);
                // The glow and the rock. Nothing is stroked over the top of it.
                assert_eq!((c.len(), whole.len(), pieces.len()), (2, 1, 0));
                assert_eq!(whole[0].soft, (5 - hp) as f32, "no cracks at 5, all of them at 1");
            }
        }
    }

    #[test]
    fn pieces_are_dealt_to_the_flights_in_the_order_they_lie_round_the_heading() {
        for h in 0..24 {
            let heading = Vec2::from_angle(h as f32 * TAU / 24.0 + 0.01);
            for t in 0..40 {
                let turn = t as f32 * TAU / 40.0;
                // From behind the rock round to behind it again, as the field sees it.
                let from_heading = |cell| {
                    let on_screen = pivot(cell, turn);
                    let d = Vec2::new(on_screen.x, -on_screen.y);
                    heading.perp_dot(d).atan2(heading.dot(d))
                };
                let cells: [u8; 5] = std::array::from_fn(|n| cell_of(n as u8, turn, heading));
                let mut all = cells;
                all.sort();
                assert_eq!(all, [0, 1, 2, 3, 4]);
                let lie = cells.map(from_heading);
                assert!(lie.windows(2).all(|w| w[0] < w[1]), "{heading} {turn}: {cells:?} at {lie:?}");
                for (n, at) in lie.into_iter().enumerate() {
                    // No piece has to go round the far side to reach its sector.
                    let sector = (-64.0 + 32.0 * n as f32).to_radians();
                    assert!((at - sector).abs() < 2.1, "{at} to {sector}");
                }
            }
        }
    }

    #[test]
    fn a_ghost_rock_keeps_its_shape_as_it_moves_and_breaks_into_its_own_pieces() {
        use crate::game::{FieldView, GameScene, StyledRoster};
        use crate::platform::{Insets, Viewport};
        use twang_core::Tunables;
        let roster = StyledRoster::default();
        let vp = Viewport::new(Vec2::new(390.0, 844.0), 1.0, Insets::phone_default(), 60.0);
        let mut shapes = std::collections::BTreeSet::new();
        for (serial, heading) in [(6, Vec2::Y), (7, -Vec2::Y), (8, Vec2::new(0.6, 0.8)), (9, Vec2::new(-0.96, 0.28))] {
            let mut sim = field();
            let at = Vec2::new(0.5, 1.25);
            assert!(sim.place_ordered(0, serial, 2, at));
            let mut scene = GameScene::new(0);
            scene.update(7.3, None, &roster);
            let mut draw = |v: &FieldView| {
                let mut c = Canvas::new();
                scene.draw(&mut c, &vp, v, &roster, &[]);
                stones(&c)
            };
            let mut view = FieldView::from_sim(&sim, 0.0, vec![]);
            let (rock, none) = draw(&view);
            assert_eq!((rock.len(), none.len()), (1, 0));
            view.bumpers[0].pos += Vec2::new(0.13, -0.21);
            let (moved, _) = draw(&view);
            assert_eq!((moved[0].b, moved[0].soft), (rock[0].b, rock[0].soft), "the same rock somewhere else");
            assert_ne!(moved[0].a, rock[0].a);
            shapes.insert(rock[0].b[1] as u32);

            sim.spawn_ball_at(1, at - heading * 0.09, heading * 4.8, None);
            sim.step(Tunables::default().sim_step);
            let view = FieldView::from_sim(&sim, 0.0, vec![]);
            assert!(view.fragments.len() == 5 && view.fragments.iter().all(|c| c.age == 0.0));
            let (gone, pieces) = draw(&view);
            assert_eq!((gone.len(), pieces.len()), (0, 5));
            let mut cells = vec![];
            for p in &pieces {
                // The seed, pose, size, rim and colours of the rock, none of it let go yet.
                assert_eq!((p.b, p.radius, p.thick), (rock[0].b, rock[0].radius, rock[0].thick));
                assert_eq!((p.color, p.color_b), (rock[0].color, rock[0].color_b));
                assert_eq!(p.soft.fract(), 0.0);
                let cell = p.soft as u8 - 5;
                let pivot = Vec2::from(rock[0].a) + Vec2::from_angle(rock[0].b[0] + cell as f32 * TAU / 5.0) * 0.5 * rock[0].radius;
                assert!(Vec2::from(p.a).distance(pivot) < 0.01, "cell {cell} at {:?}, not {pivot}", p.a);
                cells.push(cell);
            }
            cells.sort();
            assert_eq!(cells, [0, 1, 2, 3, 4]);
            // Once out, each is drawn where it flies, however far effect time has slipped.
            for _ in 0..36 { sim.step(Tunables::default().sim_step); }
            scene.update(2.9, None, &roster);
            let view = FieldView::from_sim(&sim, 0.0, vec![]);
            let mut c = Canvas::new();
            scene.draw(&mut c, &vp, &view, &roster, &[]);
            let (_, out) = stones(&c);
            assert_eq!(out.len(), view.fragments.len());
            for (chip, p) in view.fragments.iter().zip(&out) {
                assert_eq!(p.soft as u8, pieces[chip.index as usize].soft as u8, "still the same piece");
                assert!(Vec2::from(p.a).distance(vp.to_screen(chip.pos) + scene.offset()) < 0.01);
            }
        }
        assert_eq!(shapes.len(), 4, "one placement after another looks different");
    }

    #[test]
    fn rocks_get_random_colours_no_two_alike_and_keep_them() {
        let colours = |seed| {
            let mut e = level(3);
            dress(&mut e, seed);
            e.bumpers
                .iter()
                .map(|b| look_of(b) as usize % EMBERS.len())
                .collect::<Vec<_>>()
        };
        let mut firsts = std::collections::BTreeSet::new();
        for seed in 0..60 {
            let c = colours(seed);
            assert_eq!(c, colours(seed));
            assert!(c[0] != c[1] && c[1] != c[2] && c[0] != c[2], "{c:?}");
            firsts.insert(c[0]);
        }
        assert_eq!(firsts.len(), EMBERS.len(), "every colour turns up");
    }

    #[test]
    fn an_undressed_rock_has_a_look_of_its_own_that_stays() {
        let looks: Vec<u32> = level(4).bumpers.iter().map(look_of).collect();
        assert_eq!(
            looks,
            level(4).bumpers.iter().map(look_of).collect::<Vec<_>>()
        );
        assert!(looks.iter().all(|&l| l != 0) && looks.windows(2).any(|w| w[0] % 6 != w[1] % 6));
    }

    #[test]
    fn only_a_moving_rock_leaves_a_tail() {
        let still = StaticBumper::still(Vec2::new(0.5, 1.2), 0.05);
        let moving =
            StaticBumper::orbiting(Vec2::new(0.5, 1.2), Vec2::new(0.3, 0.1), 12.0, 0.0, 0.05);
        let drawn = |of: StaticBumper| {
            let mut c = Canvas::new();
            draw_tail(
                &mut c,
                &Rock {
                    pos: of.pos_at(5.0),
                    radius: of.radius,
                    look: 7,
                    hp: 5,
                    slot: 0,
                    of,
                    time: 5.0,
                },
                |p| p * 400.0,
                400.0,
            );
            c.len()
        };
        assert_eq!(drawn(still), 0);
        assert!(
            (TAIL_STEPS..120).contains(&drawn(moving)),
            "{}",
            drawn(moving)
        );
    }
}
