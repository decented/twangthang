//! Ember rocks: what every bumper looks like. A dark, angular rock split by cracks that glow
//! in the rock's own colour; one that moves leaves a soft glow and bright sparks behind it.
//!
//! A level's rocks each get a colour at random when the level starts ([`dress`]) and keep it.
//! One nobody dressed (the Arcade's, a custom match's) takes its colour from where it is, so it
//! keeps it too. A ghost's rock glows in the ghost's colour: whose it is matters there.

use crate::render::canvas::Canvas;
use crate::render::color::Rgba;
use crate::util::Rng;
use twang_core::{BumperPath, FieldExtras, FieldSim, StaticBumper, Vec2};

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

/// A rock as it is now, for drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rock {
    pub pos: Vec2,
    pub radius: f32,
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
            .map(|b| Rock {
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
) {
    let breathe = 0.85 + 0.15 * (time * 1.7 + look as f32).sin();
    canvas.glow(
        c,
        radius * (1.9 + 0.8 * flare),
        left.lerp(right, 0.5)
            .intensity((0.2 * breathe + 0.45 * flare) * life),
    );
    let spin = if look.is_multiple_of(2) { 0.16 } else { -0.16 };
    canvas.rock(
        c,
        radius,
        time * spin + look as f32,
        (look % 97) as f32,
        breathe + 1.2 * flare,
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
