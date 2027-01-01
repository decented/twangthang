//! Deterministic field damage. Never advance the ball/split RNG for asteroid effects.
use crate::{Ball, BallId, Slot, StaticBumper, Vec2};
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

// Reject overlong lengths before allocating in either wire or checkpoint decoding.
fn bounded<'de, D, T, const N: usize>(d: D) -> Result<Vec<T>, D::Error>
where D: serde::Deserializer<'de>, T: Deserialize<'de> {
    struct Items<T, const N: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> serde::de::Visitor<'de> for Items<T, N> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {N} asteroid items")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<Vec<T>, A::Error> {
            if a.size_hint().is_some_and(|n| n > N) {
                return Err(serde::de::Error::custom("asteroid length"));
            }
            let mut v = Vec::new();
            while let Some(item) = a.next_element()? {
                if v.len() == N { return Err(serde::de::Error::custom("asteroid length")); }
                v.push(item);
            }
            Ok(v)
        }
    }
    d.deserialize_seq(Items::<T,N>(std::marker::PhantomData))
}

const HP: u8 = 5;
const GAP: f32 = 0.005;
const SHARD: f32 = 0.009;
/// Chunks in every overkill break.
const FAN: usize = 5;
/// A little under the slowest chunk a break can make, which is 0.315. A chunk with the
/// power to overkill a second rock came from a ball of 1.69 or more, which crosses the
/// field at half that on the lowest handicap and throws nothing slower than 0.45. The
/// second break leaves at least 0.7 of that.
const MIN_SPEED: f32 = 0.3;
/// How far a chunk may fly, in field units. Just over the diagonal of the field.
const REACH: f32 = 2.5;
/// Most rocks one out player may have standing in a match.
pub const MAX_PLACED_ROCKS: usize = 3;
/// Most placed rocks on one field: seven players out, each with all theirs there.
pub const MAX_FIELD_ROCKS: usize = 7 * MAX_PLACED_ROCKS;
/// The longest a chunk flies over the field that broke the rock, in seconds. The host
/// holds a broken rock's grant for longer than this, so every chunk that leaves the field
/// finds it.
pub const SHARD_MAX_FLIGHT: f32 = 3.5;

/// The slowest and the fastest chunk thrown by something going at `s`, both below it. They
/// drift clear of a hard hit and still get away from a soft one. Each rises with `s`.
fn paces(s: f32) -> (f32, f32) {
    ((0.22 * s).max((0.7 * s).min(0.45)), (0.5 * s).max((0.85 * s).min(0.6)))
}

/// Whether a break on some field could have made this velocity. Refuses NaN. Each later
/// check of a chunk allows more `slack` at both ends than the one that let it in, so a
/// forged chunk on the very edge can't be accepted first and refused every frame after.
fn possible(v: Vec2, t: &crate::Tunables, slack: f32) -> bool {
    (MIN_SPEED - slack..=paces(t.max_arrival_speed()).1 + slack).contains(&v.length())
}

/// Appearance retained locally when the source collider is removed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum RockSource {
    /// Original fixture, including its cosmetic look and orbit phase.
    Fixture(StaticBumper),
    /// Slot whose roster tint colours a player-placed rock.
    Ghost(Slot),
}

/// What came of a ball touching a rock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Knock {
    /// Nothing new: they have not been apart since the last one, or the rock is gone.
    Nothing,
    /// It lost hit points and holds.
    Held,
    /// It broke, with this many points to spare.
    Broke(u8),
}

/// Render-only snapshot of an active chip.
#[derive(Clone, Copy, Debug)]
pub struct ChipView {
    /// Position in field units.
    pub pos: Vec2,
    /// Velocity in field units per second.
    pub velocity: Vec2,
    /// Seconds since emission, measured on the physics clock.
    pub age: f32,
    /// Appearance of the rock that shed this chip.
    pub source: RockSource,
    /// Serial of that rock: its placement for a ghost's, its break order for a fixture.
    pub placement: u32,
    /// Ordinal within the fan, in ascending angle about the heading.
    pub index: u8,
    /// Unit heading of whatever broke the rock. `None` once it came from another field.
    pub heading: Option<Vec2>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Target {
    placement: u32,
    source: RockSource,
    hp: u8,
    from: Vec2,
    at: Vec2,
    radius: f32,
    #[serde(deserialize_with = "bounded::<_, _, 1024>")]
    touching: Vec<BallId>,
}

impl Target {
    fn new(at: Vec2, radius: f32, source: RockSource) -> Self {
        Self { placement: 0, source, hp: HP, from: at, at, radius, touching: vec![] }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Fragment {
    // None for one received from another field.
    heading: Option<Vec2>,
    age: f32,
    placement: u32,
    index: u8,
    source: RockSource,
    pos: Vec2,
    velocity: Vec2,
    ttl: f32,
    power: u8,
    secondary: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Asteroids {
    last: u32,
    pub routing: bool,
    fixture_serial: u32,
    delivery: u64,
    #[serde(deserialize_with = "bounded::<_, _, 256>")]
    warnings: Vec<Warning>,
    #[serde(deserialize_with = "bounded::<_, _, 256>")]
    exits: Vec<ShardExit>,
    #[serde(deserialize_with = "bounded::<_, _, 1024>")]
    fixed: Vec<Target>,
    #[serde(deserialize_with = "bounded::<_, _, 1024>")]
    slots: Vec<usize>,
    /// Placed rocks, in the order of the field's bumpers. A rock's `placement` names it.
    #[serde(deserialize_with = "bounded::<_, _, MAX_FIELD_ROCKS>")]
    ghosts: Vec<(Slot, Target)>,
    #[serde(deserialize_with = "bounded::<_, _, 1024>")]
    roof: Vec<BallId>,
    #[serde(deserialize_with = "bounded::<_, _, 1024>")]
    pieces: Vec<Fragment>,
    #[serde(deserialize_with = "bounded::<_, _, 256>")]
    bursts: Vec<(Vec2, u8, f32)>,
    seed: u64,
    // Local feedback only. Never drives contact, wire state or recovery.
    #[serde(skip)]
    pub pops: Vec<(Vec2, f32)>,
}

/// A swept top-edge crossing. Only a ghost placement can go on the wire.
/// Static fixtures are handed directly between local practice sessions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShardExit {
    /// Match seed.
    pub epoch: u64,
    /// Field that broke the rock.
    pub from: Slot,
    /// Visible lane owner at the crossing.
    pub to: Slot,
    /// Lane index and count on the sender.
    pub lane: (u8, u8),
    /// Exact crossing coordinate.
    pub x: f32,
    /// Source rock, preserving its colour.
    pub source: RockSource,
    /// Placement on this field, unique per destroyed rock.
    pub placement: u32,
    /// Ordinal within the five-chip fan.
    pub index: u8,
    /// Exit velocity in sender coordinates.
    pub velocity: Vec2,
    /// Remaining damage per impact.
    pub power: u8,
    /// True for terminal children.
    pub secondary: bool,
}

impl ShardExit {
    /// Refuse anything no break could have sent before accepting it. Power and speed
    /// are separate: the chunks of one fan share their power and differ in speed.
    pub fn valid(&self, t: &crate::Tunables) -> bool {
        let (i, n) = self.lane;
        let width = t.field_w;
        self.from < 8 && self.to < 8 && self.from != self.to && self.placement > 0
            && (self.index as usize) < FAN && i < n && n <= 7 && (0.0..=width).contains(&self.x)
            && crate::lane_index(self.x, n as usize, width) == i as usize
            && self.velocity.y > 0.0 && possible(self.velocity, t, 0.001)
            && (1..=5).contains(&self.power) && (!self.secondary || self.power < 5)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Warning {
    exit: ShardExit,
    x: f32,
    remaining: f32,
    fresh: bool,
}

fn incoming(v: Vec2) -> Vec2 {
    let angle = (-v.x).atan2(v.y).clamp(-TAU/8.0, TAU/8.0);
    Vec2::new(angle.sin(), -angle.cos()) * v.length()
}

fn lead(t: &crate::Tunables) -> f32 {
    (t.transit_min_ms as f32 * 0.001).max(0.35).max(t.overcharge_time + 0.25)
}

// Thirteen bytes per chip. Only the view is quantized. The simulator retains
// float position, velocity, power, generation and lifetime in the checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Chip {
    placement: u32,
    // Three bits each for slot and chip ordinal.
    key: u8,
    x: i16,
    y: i16,
    vx: i8,
    vy: i8,
    age: u8,
    heading: u8,
}

/// Velocity steps per field unit in a [`Chip`]: a slow chunk keeps its direction and
/// the fastest legal one still fits an `i8`.
const CHIP_SPEED: f32 = 24.0;
/// Headings a [`Chip`] tells apart. The value one past them marks a received chunk.
const HEADINGS: u8 = 255;

// Nine bytes per placed rock, and five per break.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Placed {
    serial: u32,
    // Three bits each for slot and health.
    key: u8,
    x: i16,
    y: i16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Flash {
    x: i16,
    y: i16,
    // Top bit: it threw out chunks. The rest is its age.
    look: u8,
}

/// Age steps per second in a [`Flash`], which lasts 0.32 s.
const FLASH_AGE: f32 = 390.0;

/// Position steps per field unit in a [`RockFrame`].
const PLACE: f32 = 4096.0;

fn pack(p: Vec2) -> (i16, i16) {
    ((p.x * PLACE).round() as i16, (p.y * PLACE).round() as i16)
}

/// One self-contained view of the placed rocks. Absence means gone, never a delta.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RockFrame {
    /// Match seed, unaffected by host clock rebasing.
    pub epoch: u64,
    #[serde(deserialize_with = "bounded::<_, _, MAX_FIELD_ROCKS>")]
    placed: Vec<Placed>,
    #[serde(deserialize_with = "bounded::<_, _, 35>")]
    chips: Vec<Chip>,
    #[serde(deserialize_with = "bounded::<_, _, 7>")]
    flashes: Vec<Flash>,
}

impl RockFrame {
    /// A field with these rocks and their health, and no destruction effects yet.
    pub fn new(epoch: u64, rocks: &[(crate::Bumper, u8)]) -> Self {
        let placed = rocks.iter().map(|&(b, hp)| {
            let (x, y) = pack(b.pos);
            Placed { serial: b.serial, key: (b.by << 3) | (hp & 7), x, y }
        }).collect();
        Self { epoch, placed, ..Self::default() }
    }

    /// The placed rocks still standing, with their health.
    pub fn rocks(&self) -> impl Iterator<Item = (crate::Bumper, u8)> + '_ {
        self.placed.iter().map(|r| (crate::Bumper {
            by: r.key >> 3, serial: r.serial, pos: Vec2::new(r.x as f32, r.y as f32) / PLACE,
        }, r.key & 7))
    }

    pub(crate) fn capture(epoch: u64, state: Option<&Asteroids>) -> Self {
        let Some(a) = state else { return Self::new(epoch, &[]) };
        let rocks: Vec<_> = a.ghosts.iter()
            .map(|(by, r)| (crate::Bumper { by: *by, serial: r.placement, pos: r.at }, r.hp)).collect();
        let mut out = Self::new(epoch, &rocks);
        // Keep the newest effects within the packet budget, never trim physics.
        for f in a.pieces.iter().rev().filter(|f| matches!(f.source, RockSource::Ghost(_))).take(35) {
            let RockSource::Ghost(by) = f.source else { continue };
            let (x, y) = pack(f.pos);
            out.chips.push(Chip {
                placement: f.placement, key: (by << 3) | f.index, x, y,
                vx: (f.velocity.x * CHIP_SPEED).round() as i8, vy: (f.velocity.y * CHIP_SPEED).round() as i8,
                age: (f.age * 60.0).round().min(255.0) as u8,
                heading: f.heading.map_or(HEADINGS, |d| {
                    let turn = d.to_angle().rem_euclid(TAU) / TAU;
                    ((turn * HEADINGS as f32).round() as u16 % HEADINGS as u16) as u8
                }),
            });
        }
        for &(p, count, age) in a.bursts.iter().rev().take(7) {
            let (x, y) = pack(p);
            out.flashes.push(Flash { x, y, look: u8::from(count > 0) << 7 | (age * FLASH_AGE).round() as u8 });
        }
        out
    }

    /// Restore render data only. Never feed another player's view into physics.
    pub fn chips(&self) -> impl Iterator<Item = ChipView> + '_ {
        self.chips.iter().map(|c| ChipView {
            source: RockSource::Ghost(c.key >> 3),
            pos: Vec2::new(c.x as f32, c.y as f32) / PLACE,
            velocity: Vec2::new(c.vx as f32, c.vy as f32) / CHIP_SPEED,
            age: c.age as f32 / 60.0,
            placement: c.placement,
            index: c.key & 7,
            heading: (c.heading < HEADINGS)
                .then(|| Vec2::from_angle(TAU * c.heading as f32 / HEADINGS as f32)),
        })
    }

    /// Impact centre, visible chip count and elapsed time.
    pub fn bursts(&self) -> impl Iterator<Item = (Vec2, u8, f32)> + '_ {
        self.flashes.iter().map(|f| (Vec2::new(f.x as f32, f.y as f32) / PLACE, if f.look & 128 == 0 { 0 } else { 5 }, (f.look & 127) as f32 / FLASH_AGE))
    }

    /// Validate identities, limits and coordinates before relay or display.
    pub fn valid(&self, owner: Slot, t: &crate::Tunables) -> bool {
        // Rounding may carry a position on the very edge half a step past it.
        let inside = |p: Vec2| (0.0..=t.field_w + 1.0 / PLACE).contains(&p.x)
            && (0.0..=t.field_h + 1.0 / PLACE).contains(&p.y);
        let rocks: Vec<_> = self.rocks().collect();
        rocks.len() <= MAX_FIELD_ROCKS
            && rocks.iter().enumerate().all(|(i, &(b, hp))| {
                b.serial > 0 && (1..=HP).contains(&hp) && b.by < 8 && b.by != owner && inside(b.pos)
                    && !rocks[..i].iter().any(|r| r.0.serial == b.serial)
                    && rocks[..i].iter().filter(|r| r.0.by == b.by).count() < MAX_PLACED_ROCKS
            })
            && self.chips.iter().enumerate().all(|(i, c)| {
                c.placement > 0 && c.key < 64 && ((c.key & 7) as usize) < FAN && c.key >> 3 != owner
                    && !rocks.iter().any(|r| r.0.serial == c.placement)
                    && !self.chips[..i].iter().any(|p| p.placement == c.placement && p.key == c.key)
            })
            && self.chips().all(|c| possible(c.velocity, t, 1.0 / CHIP_SPEED))
            && self.bursts().all(|(p, _, age)| inside(p) && age <= 0.322)
    }
}

// A fragment is spent on its first entry, even when both endpoints miss.
// Work in the translating rock's frame over the same fraction of the step.
fn entry(offset: Vec2, delta: Vec2, radius: f32) -> Option<f32> {
    let c = offset.length_squared() - radius * radius;
    if c <= 0.0 { return Some(0.0); }
    let a = delta.length_squared();
    let b = offset.dot(delta);
    if b >= 0.0 || a == 0.0 { return None; }
    let d = b * b - a * c;
    if d < 0.0 { return None; }
    let t = c / (-b + d.sqrt());
    (t <= 1.0).then_some(t)
}

// Search for first contact with both sides and the tips of each moving
// segment. At the midpoint the distance can change by at most the fastest
// relative endpoint speed times half the interval. Prune disjoint intervals.
fn moving_contact(a: Vec2, b: Vec2, da: Vec2, db: Vec2, lo: f32, hi: f32, speed: f32) -> Option<f32> {
    let mid = (lo + hi) * 0.5;
    let start = a + da * mid;
    let chord = b + db * mid - start;
    let u = (-start.dot(chord) / chord.length_squared().max(1e-16)).clamp(0.0, 1.0);
    let distance = (start + chord * u).length();
    let reach = (hi - lo) * 0.5 * speed;
    if distance > SHARD + reach { return None; }
    if reach < 0.000002 || mid == lo || mid == hi || distance + reach <= SHARD {
        return Some(lo);
    }
    moving_contact(a, b, da, db, lo, mid, speed)
        .or_else(|| moving_contact(a, b, da, db, mid, hi, speed))
}

fn band_entry(old: &[Vec2], new: &[Vec2], p: Vec2, delta: Vec2, limit: f32) -> Option<f32> {
    let old = if old.len() == new.len() { old } else { new };
    old.windows(2).zip(new.windows(2)).filter_map(|(a, b)| {
        let da = b[0] - a[0] - delta;
        let db = b[1] - a[1] - delta;
        moving_contact(a[0] - p, a[1] - p, da, db, 0.0, limit, da.length().max(db.length()))
    }).min_by(f32::total_cmp)
}

impl Asteroids {
    pub fn new(seed: u64) -> Self { Self { seed, ..Self::default() } }

    pub fn queue(&mut self, exit: ShardExit, delivery: u64, x: f32, t: &crate::Tunables) -> bool {
        if !(0.0..=t.field_w).contains(&x) || !exit.valid(t) { return false; }
        if let RockSource::Ghost(_) = exit.source {
            // Ordered reliable stream. A delivery acknowledged before migration
            // must not restart the warning or create a second chip.
            if delivery <= self.delivery || self.warnings.len() >= 256 { return false; }
            self.delivery = delivery;
        }
        self.warnings.push(Warning { exit, x, remaining: lead(t), fresh: true });
        true
    }

    pub fn shown(&mut self) {
        for w in &mut self.warnings { w.fresh = false; }
    }

    pub fn warnings(&self, t: &crate::Tunables) -> impl Iterator<Item=(Vec2,Vec2,f32)> + '_ {
        let height = t.field_h;
        let duration = lead(t);
        self.warnings.iter().map(move |w| (Vec2::new(w.x,height),
            incoming(w.exit.velocity).normalize(), 1.0 - w.remaining / duration))
    }

    pub fn take_exits(&mut self, fixtures: bool) -> Vec<ShardExit> {
        let mut out = Vec::new();
        self.exits.retain(|e| {
            if fixtures == matches!(e.source, RockSource::Fixture(_)) { out.push(*e); false } else { true }
        });
        out
    }

    /// Whether a piece is in flight here or on its way in.
    pub fn busy(&self) -> bool { !self.warnings.is_empty() || !self.pieces.is_empty() }

    pub fn valid(&self, epoch: u64, owner: Slot, bumpers: &[crate::Bumper], t: &crate::Tunables) -> bool {
        let view = RockFrame::capture(0, Some(self));
        let mut ids = std::collections::BTreeSet::new();
        let mut touching = std::collections::BTreeSet::new();
        self.routing && self.exits.is_empty() && self.fixture_serial == 0
            && self.warnings.iter().all(|w| {
                let e = w.exit;
                e.epoch == epoch && e.to == owner && e.valid(t)
                    && matches!(e.source, RockSource::Ghost(by) if by < 8 && by != owner && by != e.from)
                    && (0.0..=t.field_w).contains(&w.x) && w.remaining >= 0.0 && w.remaining <= lead(t)
                    && ids.insert((e.placement, e.index))
            })
            && self.fixed.is_empty() && self.slots.is_empty() && self.ghosts.len() == bumpers.len()
            && view.valid(owner, t)
            && self.ghosts.iter().zip(bumpers).all(|(&(by, ref rock), b)| {
                by == b.by && rock.placement == b.serial && rock.source == RockSource::Ghost(by) && rock.placement <= self.last
                    && rock.from == b.pos && rock.at == b.pos && rock.radius == t.bumper_radius
                    // A ball is in contact with one rock at most.
                    && rock.touching.len() <= 1024 && rock.touching.iter().all(|id| touching.insert(*id))
            })
            && self.pieces.iter().all(|f| {
                matches!(f.source, RockSource::Ghost(by) if by < 8 && by != owner)
                    && f.placement > 0 && (f.heading.is_none() || f.placement <= self.last)
                    && (f.index as usize) < FAN && f.heading.is_none_or(|d| d.is_normalized())
                    && ids.insert((f.placement, f.index))
                    && !bumpers.iter().any(|b| b.serial == f.placement)
                    && f.pos.is_finite() && f.velocity.is_finite()
                    // A chunk is spent at the first edge it reaches.
                    && f.pos.x >= -0.05 && f.pos.x <= t.field_w + 0.05
                    && f.pos.y >= -0.05 && f.pos.y <= t.field_h + 0.05
                    && f.ttl > 0.0 && f.age >= 0.0 && f.ttl.is_finite() && f.age.is_finite()
                    && possible(f.velocity, t, 0.002) && (1..=5).contains(&f.power)
                    // Counting a flight down a step at a time drifts a little.
                    && f.ttl + f.age <= 0.005 + if f.heading.is_some() { flight(f.velocity.length()) }
                        else if f.velocity.y < 0.0 { t.field_h / -f.velocity.y + t.sim_step }
                        else { 0.0 }
                    && (!f.secondary || f.power < 5)
            })
            && self.bursts.iter().all(|&(p, n, age)| p.is_finite() && matches!(n, 0 | 5)
                && (0.0..0.32).contains(&age))
    }

    pub fn sync(&mut self, old: &[StaticBumper], new: &[StaticBumper], time: f64, slots: &[usize]) {
        if old == new && self.fixed.len() == new.len() && self.slots == slots { return; }
        let mut previous: Vec<_> = self.fixed.drain(..).map(Some).collect();
        for (index, rock) in new.iter().enumerate() {
            // Only Shatter assigns stable wave-local ids to moving slots.
            // In other modes a cosmetic look must never identify a collider.
            let index = old.iter().enumerate().position(|(i, b)| {
                previous.get(i).is_some_and(Option::is_some)
                    && match slots.get(index) {
                        Some(slot) => self.slots.get(i) == Some(slot),
                        None => b.pos == rock.pos && b.radius == rock.radius && b.path == rock.path,
                    }
            });
            let mut target = index.and_then(|i| previous[i].take())
                .unwrap_or_else(|| Target::new(rock.pos_at(time), rock.radius, RockSource::Fixture(*rock)));
            target.source = RockSource::Fixture(*rock);
            self.fixed.push(target);
        }
        self.slots.clear();
        self.slots.extend_from_slice(slots);
    }

    pub fn forget(&mut self, id: BallId) {
        self.roof.retain(|b| *b != id);
        for rock in self.targets_mut() { rock.touching.retain(|b| *b != id); }
    }

    pub fn rearm(&mut self) {
        for rock in &mut self.fixed {
            if rock.hp == 0 { *rock = Target::new(rock.at, rock.radius, rock.source); }
        }
    }

    /// Put up the rock the host numbered `serial`. Returns false for one seen before, even
    /// if it has gone since, and for a player who has all theirs here already.
    pub fn place_ordered(&mut self, serial: u32, by: Slot, pos: Vec2, radius: f32) -> bool {
        if serial <= self.last { return false; }
        self.last = serial;
        if self.ghosts.iter().filter(|(b, _)| *b == by).count() >= MAX_PLACED_ROCKS { return false; }
        let mut rock = Target::new(pos, radius, RockSource::Ghost(by));
        rock.placement = serial;
        self.ghosts.push((by, rock));
        true
    }

    /// The next number for a rock placed without a host.
    pub fn next_serial(&self) -> u32 { self.last.saturating_add(1) }
    pub fn clear(&mut self, serial: u32) { self.ghosts.retain(|(_, r)| r.placement != serial); }
    /// Where the placed rock `serial` is among all targets.
    pub fn placed(&self, serial: u32) -> Option<usize> {
        self.ghosts.iter().position(|(_, r)| r.placement == serial).map(|i| i + self.fixed.len())
    }
    fn targets(&self) -> impl Iterator<Item = &Target> {
        self.fixed.iter().chain(self.ghosts.iter().map(|(_, rock)| rock))
    }
    fn targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.fixed.iter_mut().chain(self.ghosts.iter_mut().map(|(_, rock)| rock))
    }
    pub fn hp(&self, index: usize) -> u8 { self.targets().nth(index).map_or(0, |r| r.hp) }
    #[cfg(test)]
    pub fn inject(&mut self, pos: Vec2, velocity: Vec2, secondary: bool) {
        self.last = self.last.max(1);
        self.pieces.push(Fragment { heading: Some(Vec2::Y), age: 0.0, placement: 1, index: self.pieces.len() as u8,
            source: RockSource::Ghost(1), pos, velocity, ttl: flight(velocity.length()), power: 1, secondary });
    }

    /// Leave target `i` one hit point.
    #[cfg(test)]
    pub fn weaken(&mut self, i: usize) { self.damage(i, HP - 1, None, Vec2::Y, 1.0); }

    /// Take away every chip, so that only balls break rocks.
    #[cfg(test)]
    pub fn sweep(&mut self) { self.pieces.clear(); }

    pub fn pieces(&self) -> impl Iterator<Item = (Vec2, Vec2)> + '_ {
        self.pieces.iter().map(|f| (f.pos, f.velocity))
    }
    pub fn chips(&self) -> impl Iterator<Item = ChipView> + '_ {
        self.pieces.iter().map(|f| ChipView {
            pos: f.pos, velocity: f.velocity, age: f.age, source: f.source,
            placement: f.placement, index: f.index, heading: f.heading,
        })
    }
    pub fn bursts(&self) -> &[(Vec2, u8, f32)] { &self.bursts }

    #[cfg(test)]
    fn step(&mut self, fixtures: &[StaticBumper], time: f64, balls: &[Ball], r: f32, top: f32, h: f32) {
        self.advance(fixtures, time, balls, r, top, h, &[], &[], None);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn advance(&mut self, fixtures: &[StaticBumper], time: f64, balls: &[Ball], r: f32,
                   top: f32, h: f32, old: &[Vec2], new: &[Vec2],
                   field: Option<(&crate::FieldLayout, Slot, f32)>) {
        for (rock, bp) in self.fixed.iter_mut().zip(fixtures) {
            rock.from = rock.at;
            rock.at = bp.pos_at(time);
        }
        for rock in self.targets_mut() {
            rock.touching.retain(|id| balls.iter().any(|b| b.id == *id
                && b.pos.distance(rock.from) <= rock.radius + r + GAP));
        }
        self.roof.retain(|id| balls.iter().any(|b| b.id == *id && top - b.pos.y <= r + GAP));
        self.bursts.retain_mut(|(_, _, age)| { *age += h; *age < 0.32 });
        // Resolve older flights before ball contacts. New pieces wait one step.
        self.pops.retain_mut(|(_, age)| { *age += h; *age < 0.16 });
        // Fresh warnings do not spend any of the receipt frame. Launch on
        // the first complete physics tick AFTER the advertised minimum.
        self.warnings.retain_mut(|w| {
            if w.fresh { return true; }
            if w.remaining > 0.0 {
                w.remaining = (w.remaining - h).max(0.0);
                return true;
            }
            let e = w.exit;
            let velocity = incoming(e.velocity);
            self.pieces.push(Fragment { heading: None, age: 0.0, placement: e.placement, index: e.index,
                pos: Vec2::new(w.x, top), source: e.source, velocity, ttl: top / -velocity.y + h,
                power: e.power, secondary: e.secondary });
            false
        });
        if self.pieces.is_empty() { return; }
        let mut flying = std::mem::take(&mut self.pieces);
        // Resolve in actual time order. Keep later candidates in case the
        // earlier collider has already gone. A tie favours rock then band.
        let mut hits = Vec::new();
        let band = self.fixed.len() + self.ghosts.len();
        for (k, f) in flying.iter().enumerate() {
            let limit = h.min(f.ttl) / h;
            let delta = f.velocity * h;
            for (i, rock) in self.targets().enumerate().filter(|(_, r)| r.hp > 0) {
                if let Some(t) = entry(f.pos - rock.from, delta - (rock.at - rock.from), rock.radius + SHARD) {
                    if t <= limit { hits.push((t, i, k)); }
                }
            }
            if let Some(t) = band_entry(old, new, f.pos, delta, limit) {
                hits.push((t, band, k));
            }
            if let Some((_, _, width)) = field {
                // First boundary wins. Side/floor takes the corner tie.
                for (p, d, edge, kind) in [
                    (f.pos.x, delta.x, width, band+1), (-f.pos.x, -delta.x, 0.0, band+1),
                    (-f.pos.y, -delta.y, 0.0, band+1), (f.pos.y, delta.y, top, band+2),
                ] {
                    if d > 0.0 && p + d*limit >= edge {
                        hits.push((((edge-p)/d).max(0.0), kind, k));
                    }
                }
            }
        }
        hits.sort_unstable_by(|a,b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for (t, i, k) in hits {
            let f = &mut flying[k];
            if f.ttl <= 0.0 { continue; }
            if i > band {
                if let Some((layout, from, width)) = field {
                    let x = (f.pos.x + f.velocity.x * (t*h)).clamp(0.0, width);
                    if self.routing && i == band+2 && f.heading.is_some() {
                        if let Some((lane, to)) = layout.lane_at(x, width) {
                            self.exits.push(ShardExit { epoch: layout.seed, from, to, x, source: f.source,
                                lane: (lane as u8, layout.lanes.len() as u8), placement: f.placement,
                                index: f.index, power: f.power, secondary: f.secondary, velocity: f.velocity });
                        }
                    }
                }
            } else if i == band {
                // Spent on the band, whatever state that is in. The band never notices.
                self.pops.push((f.pos + f.velocity * (t * h), 0.0));
            } else {
                if self.hp(i) == 0 { continue; }
                self.damage(i, f.power, Some(f.secondary), f.velocity, t);
            }
            f.ttl = 0.0;
        }
        flying.retain_mut(|f| {
            f.pos += f.velocity * h;
            f.age += h;
            f.ttl -= h;
            f.ttl > 0.0
        });
        flying.append(&mut self.pieces);
        self.pieces = flying;
    }

    pub fn roof_hit(&mut self, id: BallId, pos: Vec2, r: f32) -> bool {
        // Preserve separation at the turning point even if the reflected
        // endpoint is back inside the .005 contact hysteresis.
        for rock in self.targets_mut() {
            if pos.distance(rock.at) > rock.radius + r + GAP {
                rock.touching.retain(|x| *x != id);
            }
        }
        if self.roof.contains(&id) { return false; }
        self.roof.push(id);
        true
    }

    /// `incoming` is the ball's velocity before it bounced and `breaker` the same as it
    /// crosses the field: a free ball runs on handicap time and a chunk does not.
    pub fn hit(&mut self, i: usize, ball: &Ball, incoming: Vec2, breaker: Vec2, roof_line: f32) -> Knock {
        if roof_line - ball.pos.y > GAP { self.roof.retain(|id| *id != ball.id); }
        let rock = self.targets_mut().nth(i).unwrap();
        if rock.hp == 0 || rock.touching.contains(&ball.id) { return Knock::Nothing; }
        rock.touching.push(ball.id);
        let knock = self.damage(i, crate::arcade::wall_points(incoming.length()) as u8, None, breaker, 1.0).map_or(Knock::Held, Knock::Broke);
        // Coming off this rock ends the ball's contact with any other, however close they
        // stand, so one shut in between rocks wears them down.
        if !matches!(knock, Knock::Broke(spare) if spare >= crate::sim::GOES_THROUGH) {
            for (k, rock) in self.targets_mut().enumerate() {
                if k != i { rock.touching.retain(|id| *id != ball.id); }
            }
        }
        knock
    }

    /// The next number in 0..1 from the asteroids' own seed.
    fn roll(&mut self) -> f32 {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.seed >> 40) as f32 / 16777216.0
    }

    /// Take `points` from a rock. Returns how many were to spare if that broke it.
    fn damage(&mut self, i: usize, points: u8, secondary: Option<bool>, breaker: Vec2, fraction: f32) -> Option<u8> {
        let rock = self.targets_mut().nth(i).unwrap();
        let before = rock.hp;
        rock.hp = before.saturating_sub(points);
        if before == 0 || rock.hp != 0 { return None; }
        let source = rock.source;
        let mut placement = rock.placement;
        let pos = rock.from.lerp(rock.at, fraction);
        // Each shard carries the residual power, capped at five. A secondary
        // can damage or destroy, never spawn a third generation. At most
        // 5 + 5 × 5 flights per direct break.
        let excess = points - before;
        let count = if excess > 0 && secondary != Some(true) { FAN } else { 0 };
        self.bursts.push((pos, count as u8, 0.0));
        if count == 0 { return Some(excess); }
        if matches!(source, RockSource::Fixture(_)) {
            self.fixture_serial = self.fixture_serial.saturating_add(1);
            placement = self.fixture_serial;
        }
        // The pieces carry on the way the breaker was going, always slower than it
        // was. Squaring the draw makes most of them slow. Taking one from each fifth
        // of the range gives every burst a slow chunk and a fast one, and the shuffle
        // keeps either from favouring a side.
        let (speed, heading) = (breaker.length(), breaker.normalize_or(Vec2::Y));
        let (lo, hi) = paces(speed);
        let mut paces: [f32; FAN] = std::array::from_fn(|k| (k as f32 + self.roll()) / FAN as f32);
        for k in (1..FAN).rev() {
            let j = (self.roll() * (k + 1) as f32) as usize;
            paces.swap(k, j.min(k));
        }
        for (n, u) in paces.into_iter().enumerate() {
            // Five sectors of 32 degrees from -80 to +80, each used over its middle 70%.
            let turn = -80.0 + 32.0 * (n as f32 + 0.15 + 0.7 * self.roll());
            let speed = lo + (hi - lo) * u * u;
            let velocity = Vec2::from_angle(turn.to_radians()).rotate(heading) * speed;
            self.pieces.push(Fragment { heading: Some(heading), age: 0.0, placement, index: n as u8, source, pos,
                velocity, ttl: flight(speed), power: excess.min(5), secondary: secondary.is_some() });
        }
        Some(excess)
    }
}

/// Seconds a chunk at `speed` flies before it burns out. Most reach an edge first.
fn flight(speed: f32) -> f32 { (REACH / speed).min(SHARD_MAX_FLIGHT) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FieldExtras, FieldLayout, FieldSim, Mode, Tunables};

    fn field() -> FieldSim {
        FieldSim::new(FieldLayout::new(Mode::Duel, vec![]), Tunables::default(), 0)
    }

    fn rock(x: f32) -> StaticBumper {
        StaticBumper::still(Vec2::new(x, 1.25), 0.05)
    }

    #[test]
    fn shard_two_sided_tips_and_swept_band_motion() {
        let left = Vec2::new(0.2, 0.2);
        let band = [left, Vec2::new(0.8, 0.2)];
        let raised = band.map(|p| p + Vec2::Y * 0.2);
        for (a,b) in [(&band,&raised), (&raised,&band)] {
            assert!(band_entry(a,b,Vec2::new(0.5,0.3),Vec2::ZERO,1.0).is_some());
        }
        assert!(band_entry(&band,&band,left - Vec2::X * 0.008,Vec2::ZERO,1.0).is_some());
        assert!(band_entry(&band,&band,left - Vec2::X * 0.011,Vec2::ZERO,1.0).is_none());
    }

    const UP: Vec2 = Vec2::Y;

    /// Every rule one fan must keep, from what the player can see of it. `v` is the
    /// velocity of whatever broke the rock. Returns the speeds in flight order.
    fn check_fan(chips: &[ChipView], v: Vec2) -> [f32; 5] {
        let s = v.length();
        let (lo, hi) = ((0.22 * s).max((0.7 * s).min(0.45)), (0.5 * s).max((0.85 * s).min(0.6)));
        assert_eq!(chips.len(), 5);
        let mut draws = Vec::new();
        for (n, c) in chips.iter().enumerate() {
            assert_eq!(c.index as usize, n);
            assert!(c.heading.unwrap().distance(v.normalize()) < 1e-5, "{:?} {v:?}", c.heading);
            // One chip per sector, in ascending angle and never near side-on.
            let turn = v.normalize().angle_to(c.velocity.normalize()).to_degrees();
            assert!((turn - (-64.0 + 32.0 * n as f32)).abs() < 11.21, "chip {n} turned {turn}");
            let speed = c.velocity.length();
            assert!(speed < s && speed >= lo - 1e-5 && speed <= hi + 1e-5, "{speed} from {s}");
            draws.push(((speed - lo).max(0.0) / (hi - lo)).sqrt());
        }
        // One draw from each fifth: a slow chip, a fast one, and most of them slow.
        draws.sort_by(f32::total_cmp);
        for (k, u) in draws.iter().enumerate() {
            assert!((k as f32 / 5.0 - 0.001..=(k + 1) as f32 / 5.0 + 0.001).contains(u), "{draws:?}");
        }
        assert!(draws[4] * draws[4] - draws[0] * draws[0] > 0.59);
        std::array::from_fn(|n| chips[n].velocity.length())
    }

    #[test]
    fn chips_fly_on_from_the_ball_and_slower_than_it_moved() {
        // A dead centre ball, glancing ones either side, and every handicap
        // that changes how fast the ball crosses the field.
        for (contact, v) in [
            (Vec2::new(0.0, -0.08), Vec2::Y * 4.8), (Vec2::new(0.0, -0.08), Vec2::Y * 3.2),
            (Vec2::new(0.08, -0.02), Vec2::Y * 3.2), (Vec2::new(-0.08, -0.02), Vec2::Y * 4.0),
            (Vec2::new(-0.05, 0.06), Vec2::new(0.6, -0.8) * 2.9), (Vec2::new(0.08, 0.015), Vec2::new(-0.3, -0.9) * 1.4),
        ] {
            for tenths in [5u8, 8, 10, 15] {
                let pace = f32::from(tenths) / 10.0;
                let mut fastest = [0; 5];
                let mut slowest = [0; 5];
                for seed in 0..200 {
                    let mut sim = field();
                    sim.set_handicap(tenths);
                    sim.enable_local_asteroids(seed);
                    let at = Vec2::new(0.5, 1.25);
                    assert!(sim.place_bumper(3, at));
                    let serial = sim.bumpers()[0].serial;
                    assert_eq!(serial, 1);
                    // Leave one hit point, so even the slowest ball here breaks it.
                    sim.asteroids_mut().weaken(0);
                    sim.spawn_ball_at(7, at + contact - v * (pace / 120.0), v, None);
                    sim.step(1.0 / 120.0);
                    let chips: Vec<_> = sim.chip_views().collect();
                    let seen = v * pace.min(1.0);
                    let speeds = check_fan(&chips, seen);
                    assert!(chips.iter().all(|c| c.pos == at && c.age == 0.0 && c.placement == serial));
                    let rank = |want: fn(f32, f32) -> f32| speeds.iter()
                        .position(|&s| s == speeds.into_iter().reduce(want).unwrap()).unwrap();
                    fastest[rank(f32::max)] += 1;
                    slowest[rank(f32::min)] += 1;
                }
                // No direction owns the fast chip or the slow one.
                assert!(fastest.iter().chain(&slowest).all(|&n| (15..=75).contains(&n)), "{fastest:?} {slowest:?}");
            }
        }
    }

    #[test]
    fn a_ball_gravity_pushed_past_any_shot_still_makes_chips_others_accept() {
        let mut sim = FieldSim::new(FieldLayout::new(Mode::Party, vec![1]), Tunables::default(), 0);
        sim.enable_match_asteroids();
        let at = Vec2::new(0.5, 1.9);
        assert!(sim.place_ordered(0, 1, 2, at));
        sim.spawn_ball_at(7, at - Vec2::Y * 0.09, Vec2::Y * 7.0, None);
        sim.step(1.0 / 120.0);
        sim.remove_ball(7);
        check_fan(&sim.chip_views().collect::<Vec<_>>(), UP * sim.tunables().max_arrival_speed());
        sim.validate_checkpoint().unwrap();
        let mut exits = 0;
        for _ in 0..60 {
            sim.step(1.0 / 120.0);
            for e in sim.take_shard_exits(false) {
                assert!(e.valid(sim.tunables()));
                exits += 1;
            }
        }
        assert_eq!(exits, 5);
    }

    #[test]
    fn a_chip_passes_its_own_heading_on_to_the_rock_it_breaks() {
        for seed in 0..200 {
            let mut a = Asteroids::new(seed);
            let at = Vec2::new(0.5, 1.25);
            let target = StaticBumper::still(at, 0.05);
            a.sync(&[], &[target], 0.0, &[]);
            a.damage(0, 4, None, UP, 1.0);
            // Off centre and sideways: the rock's own geometry must not matter.
            let v = Vec2::new(0.9, -0.3).normalize() * [0.45, 1.1, 2.4][seed as usize % 3];
            let start = at + Vec2::new(-0.055, 0.045);
            a.pieces.push(Fragment { heading: Some(Vec2::Y), age: 0.4, placement: 9, index: 4, source: RockSource::Ghost(1),
                pos: start, velocity: v, ttl: 1.0, power: 5, secondary: false });
            a.step(&[target], 0.1, &[], 0.035, 2.0, 0.1);
            assert!(a.pieces.iter().all(|f| f.secondary && f.power == 4 && f.placement == 1));
            check_fan(&a.chips().collect::<Vec<_>>(), v);
        }
    }

    #[test]
    fn exact_dissipates_and_overkill_sets_count_and_power_without_ball_rng() {
        let launch = |seed, points| {
            let mut a = Asteroids::new(seed);
            a.sync(&[], &[rock(0.4)], 0.0, &[]);
            a.damage(0, points, None, UP * 3.2, 1.0);
            assert!(a.pieces.iter().all(|f| f.power == points - 5 && !f.secondary));
            a.pieces().collect::<Vec<_>>()
        };
        for extra in 0..=5 {
            let shots = launch(47, 5 + extra);
            assert_eq!(shots.len(), if extra == 0 { 0 } else { 5 });
            assert_eq!(shots, launch(47, 5 + extra));
            // The damage left over sets the power, never the flight.
            if extra > 0 { assert_eq!(shots, launch(47, 10)); }
        }
        assert_ne!(launch(47, 10), launch(48, 10));
        let mut a = Asteroids::new(7);
        a.sync(&[], &[rock(0.4)], 0.0, &[]);
        a.damage(0, 3, None, UP, 1.0);
        assert_eq!(a.hp(0), 2);
        a.damage(0, 10, None, UP, 1.0);
        assert_eq!(a.pieces.len(), 5);
    }

    #[test]
    fn chip_speed_follows_the_breaker_and_power_stops_at_five() {
        let launch = |excess: u8, speed: f32| {
            let mut a = Asteroids::new(47);
            a.sync(&[], &[rock(0.4)], 0.0, &[]);
            let damage = excess.saturating_sub(5);
            if damage > 0 { a.damage(0, damage, None, UP, 1.0); }
            a.damage(0, 5 - damage + excess, None, UP * speed, 1.0);
            a
        };
        let mut previous = [0.0; 5];
        for speed in [0.63, 0.9, 1.25, 1.8, 2.6, 3.2, 4.0, 4.8] {
            for excess in 1..=9 {
                let a = launch(excess, speed);
                let shots = a.chips().collect::<Vec<_>>();
                let speeds = check_fan(&shots, UP * speed);
                assert_eq!(speeds, check_fan(&launch(excess, speed).chips().collect::<Vec<_>>(), UP * speed));
                assert!(a.pieces.iter().all(|f| f.power == excess.min(5)));
                if excess == 1 { assert!(speeds.iter().zip(previous).all(|(now, old)| *now > old)); }
                previous = speeds;
            }
        }

        // Isolate the fastest shard of the fastest shot. Both endpoints miss
        // the rim at 120 Hz, but its path clips the rock between samples.
        let mut a = launch(9, 4.8);
        a.pieces.sort_by(|a, b| b.velocity.length().total_cmp(&a.velocity.length()));
        a.pieces.truncate(1);
        let f = &a.pieces[0];
        let h = 1.0 / 120.0;
        let d = f.velocity.normalize();
        let centre = f.pos + f.velocity * (0.5 * h) + Vec2::new(-d.y, d.x) * 0.043;
        let target = StaticBumper::still(centre, 0.035);
        assert!(f.velocity.length() > 1.9);
        assert!(f.pos.distance(centre) > target.radius + SHARD);
        assert!((f.pos + f.velocity * h).distance(centre) > target.radius + SHARD);
        a.sync(&[rock(0.4)], &[target], 0.0, &[]);
        a.step(&[target], h as f64, &[], 0.035, 2.0, h);
        assert_eq!(a.hp(0), 0);
        assert!(a.pieces.is_empty());
    }

    #[test]
    fn a_flight_ends_within_its_reach() {
        let t = Tunables::default();
        for (speed, want) in [(0.315, 3.5), (0.7, 3.5), (0.8, 3.125), (2.0, 1.25), (2.4, 1.0417)] {
            assert!((flight(speed) - want).abs() < 1e-3);
            // With nothing in the way, count the steps it is really seen for.
            let mut a = Asteroids::new(1);
            a.inject(Vec2::ZERO, UP * speed, false);
            let mut steps = 0;
            while !a.pieces.is_empty() {
                a.step(&[], 0.0, &[], 0.035, 2.0, t.sim_step);
                steps += 1;
                assert!(steps < 1000);
            }
            assert!((steps as f32 * t.sim_step - want).abs() < 2.0 * t.sim_step, "{speed}: {steps}");
        }
        // The whole diagonal is in reach of anything that gets there in time.
        assert!(REACH > Vec2::new(t.field_w, t.field_h).length());
    }

    #[test]
    fn every_possible_chip_is_legal_on_the_wire_and_nothing_else_is() {
        let t = Tunables::default();
        let exit = |velocity: Vec2, power: u8, secondary: bool| ShardExit {
            epoch: 0, from: 0, to: 1, lane: (0, 1), x: 0.5, source: RockSource::Ghost(2),
            placement: 1, index: 4, velocity, power, secondary,
        };
        // Every ball that overkills a rock on its last point, at the lowest pace and the
        // highest, and every chunk of that break which overkills another such rock.
        let burst = |seed: u64, points: u8, secondary: Option<bool>, v: f32| {
            let mut a = Asteroids::new(seed);
            a.sync(&[], &[rock(0.5)], 0.0, &[]);
            a.weaken(0);
            a.damage(0, points, secondary, UP * v, 1.0);
            a.pieces.iter().map(|f| (f.velocity.length(), f.power, f.secondary)).collect::<Vec<_>>()
        };
        let (mut low, mut high) = (f32::MAX, 0.0f32);
        for step in 800..=4800 {
            let v = step as f32 / 1000.0;
            let points = crate::arcade::wall_points(v) as u8;
            for pace in [0.5, 1.0] {
                for (speed, power, _) in burst(step, points, None, v * pace) {
                    for (speed, power, child) in burst(step + 1, power, Some(false), speed).into_iter().chain([(speed, power, false)]) {
                        assert!(exit(UP * speed, power, child).valid(&t), "{speed} {power} {child}");
                        low = low.min(speed);
                        high = high.max(speed);
                    }
                }
            }
        }
        assert!(low < 0.33 && low > 0.3149 && high > 2.35 && high <= 2.4001, "{low} {high}");

        for speed in [0.0, 0.29, 2.41, 8.8, f32::INFINITY, f32::NAN] {
            assert!(!exit(UP * speed, 1, false).valid(&t), "{speed}");
        }
        assert!(!exit(Vec2::new(1.0, f32::NAN), 1, false).valid(&t));
        assert!(!exit(-UP, 1, false).valid(&t));
        for power in [0, 6] { assert!(!exit(UP, power, false).valid(&t)); }
        assert!(!exit(UP, 5, true).valid(&t) && exit(UP, 4, true).valid(&t));
        assert!(!ShardExit { index: 5, ..exit(UP, 1, false) }.valid(&t));
        // The limit follows the match's own settings.
        let gentle = Tunables { max_fire_speed: 2.0, hold_bonus: 0.2, ..Tunables::default() };
        assert!(exit(UP * 1.2, 1, false).valid(&gentle) && !exit(UP * 1.21, 1, false).valid(&gentle));
    }

    /// A phone checks a chunk it accepted again every frame, turned towards its floor and
    /// rounded for the view. One it lets in and then refuses would jam it.
    #[test]
    fn every_chip_the_wire_lets_in_passes_the_checks_that_follow() {
        let t = Tunables::default();
        let top = paces(t.max_arrival_speed()).1;
        let mut accepted = 0;
        for edge in [MIN_SPEED, top] {
            for step in -60..=60 {
                for degrees in 1..180 {
                    let speed = edge + step as f32 * 0.0005;
                    let velocity = Vec2::from_angle((degrees as f32).to_radians()) * speed;
                    let exit = ShardExit { epoch: 0, from: 0, to: 1, lane: (0, 1), x: 0.5,
                        source: RockSource::Ghost(2), placement: 1, index: 4, velocity, power: 1, secondary: true };
                    if !exit.valid(&t) { continue; }
                    accepted += 1;
                    let mut a = Asteroids::new(3);
                    a.routing = true;
                    let velocity = incoming(velocity);
                    a.pieces.push(Fragment { heading: None, age: 0.0, placement: 1, index: 4, pos: Vec2::new(0.5, t.field_h),
                        source: exit.source, velocity, ttl: t.field_h / -velocity.y + t.sim_step, power: 1, secondary: true });
                    assert!(a.valid(0, 1, &[], &t), "{speed} at {degrees}");
                    assert!(RockFrame::capture(0, Some(&a)).valid(1, &t), "{speed} at {degrees}");
                }
            }
        }
        assert!(accepted > 20_000, "{accepted}");
    }

    #[test]
    fn the_remote_view_keeps_each_chips_rock_heading_and_speed() {
        let mut a = Asteroids::new(3);
        for (k, angle) in [-179.9f32, -90.0, -0.3, 0.0, 0.3, 45.0, 180.0].into_iter().enumerate() {
            let d = Vec2::from_angle(angle.to_radians());
            a.pieces.push(Fragment { heading: Some(d), age: k as f32, placement: 70 + k as u32, index: k as u8 % 5,
                source: RockSource::Ghost(4), pos: Vec2::new(0.2, 1.1), velocity: d * (0.41 + 0.61 * k as f32),
                ttl: 1.0, power: 2, secondary: false });
        }
        a.pieces.push(Fragment { heading: None, ..a.pieces[1].clone() });
        let frame = RockFrame::capture(9, Some(&a));
        let bytes = frame.chips.iter().map(|c| c.heading).collect::<Vec<_>>();
        assert!(bytes[1..].iter().all(|b| *b < 255) && bytes[0] == 255);
        let sent: Vec<_> = a.chips().collect();
        let seen: Vec<_> = frame.chips().collect();
        assert_eq!(seen.len(), 8);
        // The newest goes first on the wire.
        for (c, d) in sent.iter().zip(seen.iter().rev()) {
            assert_eq!((c.placement, c.index, c.source), (d.placement, d.index, d.source));
            assert!(c.pos.distance(d.pos) < 0.0005 && c.velocity.distance(d.velocity) < 0.03);
            // Held at the end of the scale, where it used to have at most 0.34 s to show.
            assert!((d.age - c.age.min(4.25)).abs() < 0.01, "{} {}", c.age, d.age);
            match (c.heading, d.heading) {
                (Some(a), Some(b)) => assert!(a.angle_to(b).abs() < 0.0125 && b.is_normalized()),
                (a, b) => assert!(a.is_none() && b.is_none()),
            }
        }
    }

    #[test]
    fn sweep_spends_each_fragment_once_and_children_cannot_propagate() {
        let mut a = Asteroids::new(7);
        let rocks = [rock(0.7), rock(0.3)];
        a.sync(&[], &rocks, 0.0, &[]);
        let fly = |a: &mut Asteroids| {
            a.pieces[0].pos = Vec2::new(0.1, 1.25);
            a.pieces[0].velocity = Vec2::X * 6.0;
            a.step(&rocks, 0.15, &[], 0.035, 2.0, 0.15);
        };
        a.pieces.push(Fragment { heading: Some(UP), age: 0.0, placement: 1, index: 0, source: RockSource::Ghost(1), pos: Vec2::ZERO, velocity: Vec2::ZERO, ttl: 1.0, power: 1, secondary: false });
        fly(&mut a);
        assert_eq!((a.hp(0), a.hp(1), a.pieces.len()), (5, 4, 0));
        a.damage(1, 3, None, UP, 1.0);
        a.damage(0, 4, None, UP, 1.0);
        a.pieces.push(Fragment { heading: Some(UP), age: 0.0, placement: 1, index: 0, source: RockSource::Ghost(1), pos: Vec2::ZERO, velocity: Vec2::ZERO, ttl: 1.0, power: 1, secondary: false });
        fly(&mut a);
        assert_eq!((a.hp(0), a.hp(1), a.pieces.len()), (1, 0, 0));
        assert_eq!(a.bursts.last().unwrap().1, 0);
    }

    #[test]
    fn identical_fan_delivers_one_three_or_five_damage_to_fresh_rock() {
        // The middle chip always flies within 11.2 degrees of the breaker's
        // heading, and the next one never within 20.8.
        for (points, hp) in [(6, 4), (8, 2), (10, 0)] {
            for seed in 0..50 {
                let mut a = Asteroids::new(seed);
                let rocks = [rock(0.25), rock(0.55)];
                a.sync(&[], &rocks, 0.0, &[]);
                a.damage(0, points, None, Vec2::X * 3.2, 1.0);
                assert_eq!(a.pieces.len(), 5);
                for tick in 1..=54 {
                    a.step(&rocks, tick as f64 / 120.0, &[], 0.035, 2.0, 1.0 / 120.0);
                }
                assert_eq!(a.hp(1), hp);
                assert_eq!(a.pieces.len(), 4);
                assert!(a.pieces.iter().all(|f| !f.secondary && f.index != 2));
            }
        }
    }

    #[test]
    fn all_five_primary_breaks_can_emit_five_residual_children_each_then_stop() {
        let mut a = Asteroids::new(17);
        let source = rock(0.5);
        a.sync(&[], &[source], 0.0, &[]);
        a.damage(0, 10, None, UP * 3.2, 1.0);
        let mut rocks = vec![source];
        for f in &a.pieces {
            rocks.push(StaticBumper::still(f.pos + f.velocity * 0.2, 0.025));
        }
        a.sync(&[source], &rocks, 0.0, &[]);
        for i in 1..=5 { a.damage(i, 3, None, UP, 1.0); }
        // Each 5-power primary finishes a 2 HP target in the same step.
        a.step(&rocks, 0.2, &[], 0.035, 2.0, 0.2);
        assert_eq!(a.pieces.len(), 25);
        assert!(a.pieces.iter().all(|f| f.secondary && f.power == 3));
        assert_eq!(a.bursts.len(), 6);
        assert!((0..=5).all(|i| a.hp(i) == 0));
        // Force a terminal overkill on a seventh rock via the swept path.
        let old = rocks.clone();
        let f = &a.pieces[0];
        rocks.push(StaticBumper::still(f.pos + f.velocity.normalize() * 0.1, 0.005));
        a.sync(&old, &rocks, 0.2, &[]);
        a.damage(6, 4, None, UP, 1.0);
        a.step(&rocks, 0.45, &[], 0.035, 2.0, 0.25);
        assert_eq!(a.hp(6), 0);
        assert_eq!(a.pieces.len(), 24);
        assert_eq!(a.bursts.last().unwrap().1, 0);
        a.step(&rocks, 3.95, &[], 0.035, 2.0, SHARD_MAX_FLIGHT);
        assert!(a.pieces.is_empty());
    }

    #[test]
    fn moving_slot_carries_damage_and_intercepts_between_endpoints() {
        let mut a = Asteroids::new(1);
        let mut left = rock(0.2);
        left.look = 42;
        let mut right = rock(0.8);
        right.look = 42;
        let old = [rock(0.1), left];
        a.sync(&[], &old, 0.0, &[3, 7]);
        a.damage(1, 2, None, UP, 1.0);
        a.sync(&old, &[right], 0.0, &[7]);
        assert_eq!(a.hp(0), 3);
        a.pieces.push(Fragment { heading: Some(UP), age: 0.0, placement: 1, index: 0,
            source: RockSource::Ghost(1), pos: Vec2::new(0.5, 1.10), velocity: Vec2::Y * 3.0, ttl: 1.0, power: 1, secondary: false,
        });
        a.step(&[right], 0.1, &[], 0.035, 2.0, 0.1);
        assert_eq!((a.hp(0), a.pieces.len()), (2, 0));
    }

    #[test]
    fn roof_turn_rearms_separated_contact_but_pressed_ball_cannot_farm() {
        let mut sim = field();
        sim.spawn_ball_at(7, Vec2::new(0.25, 1.9571), -Vec2::Y * 1.6, None);
        let ball = sim.ball(7).unwrap();
        let mut a = Asteroids::new(5);
        a.sync(&[], &[StaticBumper::still(Vec2::new(0.25, 1.872), 0.05)], 0.0, &[]);
        let v = ball.vel;
        assert_ne!(a.hit(0, ball, v, v, 1.965), Knock::Nothing);
        assert_eq!(a.hit(0, ball, v, v, 1.965), Knock::Nothing);
        assert!(a.roof_hit(7, Vec2::new(0.25, 1.965), 0.035));
        assert!(!a.roof_hit(7, Vec2::new(0.25, 1.965), 0.035));
        assert_ne!(a.hit(0, ball, v, v, 1.965), Knock::Nothing);
        assert_eq!(a.hp(0), 1);
    }

    #[test]
    fn same_ball_id_new_flight_and_ghost_replacement_start_fresh() {
        let mut sim = field();
        sim.enable_local_asteroids(1);
        let at = Vec2::new(0.5, 1.25);
        assert!(sim.place_bumper(3, at));
        for (speed, hp) in [(1.6, 3), (2.0, 0)] {
            sim.spawn_ball_at(7, at - Vec2::Y * 0.09, Vec2::Y * speed, None);
            sim.step(1.0 / 120.0);
            if hp > 0 {
                assert_eq!(sim.placed_hp(sim.bumpers()[0].serial), hp);
            } else {
                assert!(sim.bumpers().is_empty());
                assert!(sim.place_bumper(3, at));
                assert_eq!(sim.placed_hp(sim.bumpers()[0].serial), 5);
            }
        }
    }

    #[test]
    fn legacy_fields_stay_intact_and_spent_lesson_targets_can_be_repeated() {
        for local in [true, false] {
            let mut sim = field();
            if local { sim.enable_local_asteroids(17); }
            let extras = FieldExtras { bumpers: vec![rock(0.5)], ..Default::default() };
            sim.set_extras(extras.clone());
            for id in 1..=3 {
                sim.spawn_ball_at(id, Vec2::new(0.5, 1.16), Vec2::Y * 2.6, None);
                sim.step(1.0 / 120.0);
                sim.set_extras(extras.clone());
                assert_eq!(sim.rock_hp(0), if local { 0 } else { 5 });
                sim.remove_ball(id);
                sim.replenish_lesson_rocks();
                assert_eq!(sim.rock_hp(0), 5);
            }
        }
    }
}
