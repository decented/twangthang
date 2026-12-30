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

/// Appearance retained locally when the source collider is removed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum RockSource {
    /// Original fixture, including its cosmetic look and orbit phase.
    Fixture(StaticBumper),
    /// Slot whose roster tint colours a player-placed rock.
    Ghost(Slot),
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
    received: bool,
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
    #[serde(deserialize_with = "bounded::<_, _, 7>")]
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
    /// Verify speed against the discrete excess scale before accepting it.
    pub fn valid(&self, width: f32) -> bool {
        let (i, n) = self.lane;
        let speed = self.velocity.length();
        let excess = ((speed - 2.5) / 0.7).round();
        self.from < 8 && self.to < 8 && self.from != self.to && self.placement > 0
            && self.index < 5 && i < n && n <= 7 && (0.0..=width).contains(&self.x)
            && crate::lane_index(self.x, n as usize, width) == i as usize
            && self.velocity.y > 0.0 && (1.0..=9.0).contains(&excess)
            && (speed - (2.5 + 0.7 * excess)).abs() < 0.0001
            && self.power == (excess as u8).min(5) && (!self.secondary || self.power < 5)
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

pub(crate) fn lead(t: &crate::Tunables) -> f32 {
    (t.transit_min_ms as f32 * 0.001).max(0.35).max(t.overcharge_time + 0.25)
}

// Twelve bytes per chip. Only the view is quantized. The simulator retains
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
}

/// One self-contained v16 ghost view. Absence means gone, never a delta.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RockFrame {
    /// Match seed, unaffected by host clock rebasing.
    pub epoch: u64,
    /// Placement serial and current HP, aligned with the snapshot bumpers.
    #[serde(deserialize_with = "bounded::<_, _, 7>")]
    pub live: Vec<(u32, u8)>,
    #[serde(deserialize_with = "bounded::<_, _, 35>")]
    chips: Vec<Chip>,
    #[serde(deserialize_with = "bounded::<_, _, 7>")]
    flashes: Vec<(Vec2, u8, u8)>,
}

impl RockFrame {
    /// A field with no destruction effects yet.
    pub fn new(epoch: u64, live: Vec<(u32, u8)>) -> Self {
        Self { epoch, live, ..Self::default() }
    }

    pub(crate) fn capture(epoch: u64, state: Option<&Asteroids>) -> Self {
        let mut out = Self { epoch, ..Self::default() };
        let Some(a) = state else { return out };
        out.live.extend(a.ghosts.iter().map(|(_, r)| (r.placement, r.hp)));
        // A full party has seven placers. If delayed messages bunch, keep
        // the newest effects within the packet budget, never trim physics.
        for f in a.pieces.iter().rev().filter(|f| matches!(f.source, RockSource::Ghost(_))).take(35) {
            let RockSource::Ghost(by) = f.source else { continue };
            out.chips.push(Chip {
                placement: f.placement, key: (by << 3) | f.index,
                x: (f.pos.x * 4096.0).round() as i16, y: (f.pos.y * 4096.0).round() as i16,
                vx: (f.velocity.x * 12.0).round() as i8, vy: (f.velocity.y * 12.0).round() as i8,
                age: (f.age * 60.0).round() as u8,
            });
        }
        for &(p, count, age) in a.bursts.iter().rev().take(7) {
            out.flashes.push((p, count, (age * 600.0).round() as u8));
        }
        out
    }

    /// Restore render data only. Never feed another player's view into physics.
    pub fn chips(&self) -> impl Iterator<Item = ChipView> + '_ {
        self.chips.iter().map(|c| ChipView {
            source: RockSource::Ghost(c.key >> 3),
            pos: Vec2::new(c.x as f32, c.y as f32) / 4096.0,
            velocity: Vec2::new(c.vx as f32, c.vy as f32) / 12.0,
            age: c.age as f32 / 60.0,
        })
    }

    /// Impact centre, visible chip count and elapsed time.
    pub fn bursts(&self) -> impl Iterator<Item = (Vec2, u8, f32)> + '_ {
        self.flashes.iter().map(|&(p, n, age)| (p, n, age as f32 / 600.0))
    }

    /// Validate identities, lifetimes and coordinates before relay or display.
    pub fn valid(&self, owner: Slot, bumpers: &[crate::Bumper], t: &crate::Tunables) -> bool {
        let inside = |p: Vec2| p.is_finite() && (0.0..=t.field_w).contains(&p.x)
            && (0.0..=t.field_h).contains(&p.y);
        self.live.len() == bumpers.len() && self.live.len() <= 7
            && self.live.iter().enumerate().all(|(i, &(id, hp))| {
                let b = bumpers[i];
                id > 0 && (1..=HP).contains(&hp) && b.by < 8 && b.by != owner
                    && !self.live[..i].iter().any(|r| r.0 == id)
                    && !bumpers[..i].iter().any(|prev| prev.by == b.by)
                    && inside(b.pos) && b.ttl > 0.0 && b.ttl <= t.bumper_lifetime
            })
            && self.chips.iter().enumerate().all(|(i, c)| {
                c.placement > 0 && c.key < 64 && c.key & 7 < 5 && c.key >> 3 != owner
                    && !self.live.iter().any(|r| r.0 == c.placement)
                    && !self.chips[..i].iter().any(|p| p.placement == c.placement && p.key == c.key)
            })
            && self.chips().all(|c| c.velocity.length() <= 8.9)
            && self.flashes.iter().all(|&(p, n, age)| inside(p) && matches!(n, 0 | 5) && age <= 192)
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
        if !(0.0..=t.field_w).contains(&x) || !exit.valid(t.field_w) { return false; }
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

    pub fn hazard(&self) -> bool { !self.warnings.is_empty() || !self.pieces.is_empty() }

    pub fn valid(&self, epoch: u64, owner: Slot, bumpers: &[crate::Bumper], t: &crate::Tunables) -> bool {
        let view = RockFrame::capture(0, Some(self));
        let mut ids = std::collections::BTreeSet::new();
        self.routing && self.exits.is_empty() && self.fixture_serial == 0
            && self.warnings.iter().all(|w| {
                let e = w.exit;
                e.epoch == epoch && e.to == owner && e.valid(t.field_w)
                    && matches!(e.source, RockSource::Ghost(by) if by < 8 && by != owner && by != e.from)
                    && (0.0..=t.field_w).contains(&w.x) && w.remaining >= 0.0 && w.remaining <= lead(t)
                    && ids.insert((e.placement, e.index))
            })
            && self.fixed.is_empty() && self.slots.is_empty() && self.ghosts.len() == bumpers.len()
            && view.valid(owner, bumpers, t)
            && self.ghosts.iter().zip(bumpers).all(|(&(by, ref rock), b)| {
                by == b.by && rock.source == RockSource::Ghost(by) && rock.placement <= self.last
                    && rock.from == b.pos && rock.at == b.pos && rock.radius == t.bumper_radius
                    && rock.touching.len() <= 1024
            })
            && self.pieces.iter().all(|f| {
                matches!(f.source, RockSource::Ghost(by) if by < 8 && by != owner)
                    && f.placement > 0 && (f.received || f.placement <= self.last) && f.index < 5
                    && ids.insert((f.placement, f.index))
                    && !view.live.iter().any(|r| r.0 == f.placement)
                    && f.pos.is_finite() && f.velocity.is_finite()
                    && f.pos.x >= -3.1 && f.pos.x <= t.field_w + 3.1
                    && f.pos.y >= -3.1 && f.pos.y <= t.field_h + 3.1
                    && f.ttl > 0.0 && f.age >= 0.0 && f.ttl.is_finite() && f.age.is_finite()
                    && (if f.received { f.velocity.y < 0.0 && f.ttl + f.age <= t.field_h / 2.2 + t.sim_step + 0.001 }
                        else { f.ttl + f.age <= 0.341 }) && (1..=5).contains(&f.power)
                    && (3.19..=8.81).contains(&f.velocity.length())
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

    pub fn place_ordered(&mut self, serial: u32, by: Slot, pos: Vec2, radius: f32) -> bool {
        if serial <= self.last { return false; }
        self.last = serial - 1;
        self.place(by, pos, radius);
        true
    }

    pub fn place(&mut self, by: Slot, pos: Vec2, radius: f32) {
        self.expire(by);
        self.last = self.last.saturating_add(1);
        let mut rock = Target::new(pos, radius, RockSource::Ghost(by));
        rock.placement = self.last;
        self.ghosts.push((by, rock));
    }

    pub fn expire(&mut self, by: Slot) { self.ghosts.retain(|(id, _)| *id != by); }
    pub fn ghost(&self, by: Slot) -> Option<usize> {
        self.ghosts.iter().position(|(id, _)| *id == by).map(|i| i + self.fixed.len())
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
        self.pieces.push(Fragment { received: false, age: 0.0, placement: 1, index: self.pieces.len() as u8,
            source: RockSource::Ghost(1), pos, velocity, ttl: 0.34, power: 1, secondary });
    }

    pub fn pieces(&self) -> impl Iterator<Item = (Vec2, Vec2)> + '_ {
        self.pieces.iter().map(|f| (f.pos, f.velocity))
    }
    pub fn chips(&self) -> impl Iterator<Item = ChipView> + '_ {
        self.pieces.iter().map(|f| ChipView {
            pos: f.pos, velocity: f.velocity, age: f.age, source: f.source,
        })
    }
    pub fn bursts(&self) -> &[(Vec2, u8, f32)] { &self.bursts }

    #[cfg(test)]
    fn step(&mut self, fixtures: &[StaticBumper], time: f64, balls: &[Ball], r: f32, top: f32, h: f32) {
        self.advance(fixtures, time, balls, r, top, h, &[], &[], false, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn advance(&mut self, fixtures: &[StaticBumper], time: f64, balls: &[Ball], r: f32,
                   top: f32, h: f32, old: &[Vec2], new: &[Vec2], split_ready: bool,
                   field: Option<(&crate::FieldLayout, Slot, f32)>) -> bool {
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
            self.pieces.push(Fragment { received: true, age: 0.0, placement: e.placement, index: e.index,
                pos: Vec2::new(w.x, top), source: e.source, velocity, ttl: top / -velocity.y + h,
                power: e.power, secondary: e.secondary });
            false
        });
        if self.pieces.is_empty() { return false; }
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
        let mut snapped = false;
        for (t, i, k) in hits {
            let f = &mut flying[k];
            if f.ttl <= 0.0 { continue; }
            if i > band {
                if let Some((layout, from, width)) = field {
                    let x = (f.pos.x + f.velocity.x * (t*h)).clamp(0.0, width);
                    if self.routing && i == band+2 && !f.received {
                        if let Some((lane, to)) = layout.lane_at(x, width) {
                            self.exits.push(ShardExit { epoch: layout.seed, from, to, x, source: f.source,
                                lane: (lane as u8, layout.lanes.len() as u8), placement: f.placement,
                                index: f.index, power: f.power, secondary: f.secondary, velocity: f.velocity });
                        }
                    }
                }
            } else if i == band {
                if snapped { continue; }
                if split_ready {
                    self.pops.push((f.pos + f.velocity * (t * h), 0.0));
                } else {
                    snapped = true;
                }
            } else {
                if self.hp(i) == 0 { continue; }
                self.damage(i, f.power, Some(f.secondary), t);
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
        snapped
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

    pub fn hit(&mut self, i: usize, ball: &Ball, speed: f32, roof_line: f32) -> bool {
        if roof_line - ball.pos.y > GAP { self.roof.retain(|id| *id != ball.id); }
        let rock = self.targets_mut().nth(i).unwrap();
        if rock.hp == 0 || rock.touching.contains(&ball.id) { return false; }
        rock.touching.push(ball.id);
        self.damage(i, crate::arcade::wall_points(speed) as u8, None, 1.0);
        true
    }

    fn damage(&mut self, i: usize, points: u8, secondary: Option<bool>, fraction: f32) {
        let rock = self.targets_mut().nth(i).unwrap();
        let before = rock.hp;
        rock.hp = before.saturating_sub(points);
        if before == 0 || rock.hp != 0 { return; }
        let source = rock.source;
        let mut placement = rock.placement;
        let pos = rock.from.lerp(rock.at, fraction);
        // Each shard carries the residual power, capped at five. A secondary
        // can damage or destroy, never spawn a third generation. At most
        // 5 + 5 × 5 flights per direct break, each lasting at most 340 ms.
        let excess = points - before;
        let count = if excess > 0 && secondary != Some(true) { 5 } else { 0 };
        if count > 0 && matches!(source, RockSource::Fixture(_)) {
            self.fixture_serial = self.fixture_serial.saturating_add(1);
            placement = self.fixture_serial;
        }
        let power = excess.min(5);
        let speed = 2.5 + 0.7 * excess as f32;
        self.bursts.push((pos, count, 0.0));
        for n in 0..count {
            self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let jitter = (self.seed >> 40) as f32 / 16777216.0;
            let angle = TAU * (n as f32 + jitter * 0.8) / count as f32;
            let velocity = Vec2::from_angle(angle) * speed;
            self.pieces.push(Fragment { received: false, age: 0.0, placement, index: n, source, pos, velocity, ttl: 0.34, power, secondary: secondary.is_some() });
        }
    }
}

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

    #[test]
    fn exact_dissipates_and_overkill_sets_count_and_speed_without_ball_rng() {
        let launch = |seed, power| {
            let mut a = Asteroids::new(seed);
            a.sync(&[], &[rock(0.4)], 0.0, &[]);
            a.damage(0, power, None, 1.0);
            a.pieces().collect::<Vec<_>>()
        };
        let mut last = 0.0;
        for extra in 0..=5 {
            let shots = launch(47, 5 + extra);
            assert_eq!(shots.len(), if extra == 0 { 0 } else { 5 });
            assert_eq!(shots, launch(47, 5 + extra));
            for (_, v) in &shots { assert!(v.length() > last); }
            if let Some((_, v)) = shots.first() { last = v.length(); }
        }
        assert_ne!(launch(47, 10), launch(48, 10));
        let mut a = Asteroids::new(7);
        a.sync(&[], &[rock(0.4)], 0.0, &[]);
        a.damage(0, 3, None, 1.0);
        assert_eq!(a.hp(0), 2);
        a.damage(0, 10, None, 1.0);
        assert_eq!(a.pieces.len(), 5);
    }

    #[test]
    fn damaged_rock_speed_keeps_rising_after_five_fragments() {
        let launch = |excess: u8| {
            let mut a = Asteroids::new(47);
            a.sync(&[], &[rock(0.4)], 0.0, &[]);
            let damage = excess.saturating_sub(5);
            if damage > 0 { a.damage(0, damage, None, 1.0); }
            a.damage(0, 5 - damage + excess, None, 1.0);
            a
        };
        let mut previous = 0.0;
        for excess in 1..=9 {
            let a = launch(excess);
            let shots = a.pieces().collect::<Vec<_>>();
            assert_eq!(shots, launch(excess).pieces().collect::<Vec<_>>());
            assert_eq!(shots.len(), 5);
            assert!(a.pieces.iter().all(|f| f.power == excess.min(5)));
            assert!(shots.iter().all(|(_, v)| v.length() > previous));
            previous = shots[0].1.length();
        }

        // Isolate a real maximum-speed shard. Both endpoints miss the rim
        // at 120 Hz, but its path clips the rock between samples.
        let mut a = launch(9);
        a.pieces.truncate(1);
        let f = &a.pieces[0];
        let h = 1.0 / 120.0;
        let d = f.velocity.normalize();
        let centre = f.pos + f.velocity * (0.5 * h) + Vec2::new(-d.y, d.x) * 0.04;
        let target = StaticBumper::still(centre, 0.035);
        assert!((f.velocity.length() - 8.8).abs() < 1e-5);
        assert!(f.pos.distance(centre) > target.radius + SHARD);
        assert!((f.pos + f.velocity * h).distance(centre) > target.radius + SHARD);
        a.sync(&[rock(0.4)], &[target], 0.0, &[]);
        a.step(&[target], h as f64, &[], 0.035, 2.0, h);
        assert_eq!(a.hp(0), 0);
        assert!(a.pieces.is_empty());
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
        a.pieces.push(Fragment { received: false, age: 0.0, placement: 1, index: 0, source: RockSource::Ghost(1), pos: Vec2::ZERO, velocity: Vec2::ZERO, ttl: 0.34, power: 1, secondary: false });
        fly(&mut a);
        assert_eq!((a.hp(0), a.hp(1), a.pieces.len()), (5, 4, 0));
        a.damage(1, 3, None, 1.0);
        a.damage(0, 4, None, 1.0);
        a.pieces.push(Fragment { received: false, age: 0.0, placement: 1, index: 0, source: RockSource::Ghost(1), pos: Vec2::ZERO, velocity: Vec2::ZERO, ttl: 0.34, power: 1, secondary: false });
        fly(&mut a);
        assert_eq!((a.hp(0), a.hp(1), a.pieces.len()), (1, 0, 0));
        assert_eq!(a.bursts.last().unwrap().1, 0);
    }

    #[test]
    fn identical_fan_delivers_one_three_or_five_damage_to_fresh_rock() {
        for (points, hp) in [(6, 4), (8, 2), (10, 0)] {
            let mut a = Asteroids::new(0);
            let rocks = [rock(0.25), rock(0.55)];
            a.sync(&[], &rocks, 0.0, &[]);
            a.damage(0, points, None, 1.0);
            assert_eq!(a.pieces.len(), 5);
            for tick in 1..=13 {
                a.step(&rocks, tick as f64 / 120.0, &[], 0.035, 2.0, 1.0 / 120.0);
            }
            assert_eq!(a.hp(1), hp);
            assert_eq!(a.pieces.len(), 4);
            assert!(a.pieces.iter().all(|f| !f.secondary));
        }
    }

    #[test]
    fn all_five_primary_breaks_can_emit_five_residual_children_each_then_stop() {
        let mut a = Asteroids::new(17);
        let source = rock(0.5);
        a.sync(&[], &[source], 0.0, &[]);
        a.damage(0, 10, None, 1.0);
        let mut rocks = vec![source];
        for f in &a.pieces {
            rocks.push(StaticBumper::still(f.pos + f.velocity.normalize() * 0.35, 0.025));
        }
        a.sync(&[source], &rocks, 0.0, &[]);
        for i in 1..=5 { a.damage(i, 3, None, 1.0); }
        // Each 5-power primary finishes a 2 HP target in the same step.
        a.step(&rocks, 0.06, &[], 0.035, 2.0, 0.06);
        assert_eq!(a.pieces.len(), 25);
        assert!(a.pieces.iter().all(|f| f.secondary && f.power == 3));
        assert_eq!(a.bursts.len(), 6);
        assert!((0..=5).all(|i| a.hp(i) == 0));
        // Force a terminal overkill on a seventh rock via the swept path.
        let old = rocks.clone();
        let f = &a.pieces[0];
        rocks.push(StaticBumper::still(f.pos + f.velocity * 0.02, 0.025));
        a.sync(&old, &rocks, 0.06, &[]);
        a.damage(6, 4, None, 1.0);
        a.step(&rocks, 0.09, &[], 0.035, 2.0, 0.03);
        assert_eq!(a.hp(6), 0);
        assert_eq!(a.pieces.len(), 24);
        assert_eq!(a.bursts.last().unwrap().1, 0);
        a.step(&rocks, 0.44, &[], 0.035, 2.0, 0.35);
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
        a.damage(1, 2, None, 1.0);
        a.sync(&old, &[right], 0.0, &[7]);
        assert_eq!(a.hp(0), 3);
        a.pieces.push(Fragment { received: false, age: 0.0, placement: 1, index: 0,
            source: RockSource::Ghost(1), pos: Vec2::new(0.5, 1.10), velocity: Vec2::Y * 3.0, ttl: 0.34, power: 1, secondary: false,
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
        assert!(a.hit(0, ball, 1.6, 1.965));
        assert!(!a.hit(0, ball, 1.6, 1.965));
        assert!(a.roof_hit(7, Vec2::new(0.25, 1.965), 0.035));
        assert!(!a.roof_hit(7, Vec2::new(0.25, 1.965), 0.035));
        assert!(a.hit(0, ball, 1.6, 1.965));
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
                assert_eq!(sim.ghost_hp(3), hp);
            } else {
                assert!(sim.bumpers().is_empty());
                assert!(sim.place_bumper(3, at));
                assert_eq!(sim.ghost_hp(3), 5);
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
