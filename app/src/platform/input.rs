//! Pointer → thumb mapping.
//!
//! * Touch: the first finger down is thumb A, the second is thumb B, further
//!   fingers are ignored. Each finger keeps its id (pattern from Axe'n'Stax's
//!   `touch_input.rs`), so lifting one never moves the other.
//! * A finger that held a slot when [`Thumbs::clear`] ran (screen change, focus
//!   loss, resume) and is still down takes a free slot back on its next move.
//!   No other finger adopts a slot by moving: a finger refused while both slots
//!   were full must lift and press again.
//! * Palm swap: a contact that pressed in an outer bottom corner of the screen
//!   and has stayed within [`PALM_STILL_MM`] of its press may be the grip. With
//!   both slots full, a new press replaces it only if the press is on the same
//!   half of the screen (left/right) as that corner and the other thumb is on
//!   the other half. A contact that has moved is never replaced.
//! * Lift grace: some touchscreens report a held thumb as lifted and a new press
//!   on the same spot a few tens of milliseconds later. When a touch ends while
//!   the other thumb is down (or itself just lifted), its slot does not free at
//!   once: it *lingers* at its last position for [`LIFT_GRACE`] and `points()`
//!   keeps reporting it, so the band holds. A press within [`REGRIP_RADIUS`] of a
//!   lingering slot takes it over (any pointer id: ids can swap sides). A press
//!   farther away frees the nearest lingering slot as a real lift and is held
//!   back one `points()` call (see `Deferred`), so the band still sees a lifted
//!   thumb and drops as it does for a genuine re-placement. A lingering slot
//!   that times out frees, whenever slots are next read. Cancelled, a mouse
//!   button, and a single finger with no other thumb down free at once.
//! * Flaky screen: a re-grip under [`FLICKER_REGRIP`] after the lift cannot be a
//!   hand. After [`FLICKER_LIMIT`] of them the session's grace and re-grip radius
//!   widen to [`FLAKY_LIFT_GRACE`] and [`FLAKY_REGRIP_RADIUS`], so the longer
//!   dropouts of such a screen keep the band too. A clean screen never gets there.
//! * Desktop mouse: left button = thumb A, right button = thumb B. There is
//!   one cursor, so: pressing a button puts its thumb at the cursor, and the
//!   cursor then drags only the most recently pressed held thumb; the other
//!   stays where it was. (Press both buttons, then drag: a band that widens.)
//!
//! Positions are in logical screen points; the game converts them to field
//! coordinates with [`super::viewport::Viewport::to_field`].

use super::touch_diary::TouchDiary;
use twang_core::Vec2;

/// Which physical pointer drives a thumb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    MouseLeft,
    MouseRight,
    Touch(u64),
}

/// Touch lifecycle, mirrored from winit so tests need no winit types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Started,
    Moved,
    Ended,
    /// The system took the gesture (ACTION_CANCEL, a palm rejected): released, never a tap.
    Cancelled,
}

/// A tap (press + release without much travel), for menus/ghost bumpers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tap {
    pub pos: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    pointer: Pointer,
    pos: Vec2,
    start: Vec2,
    /// Press order (larger = more recent).
    order: u64,
    /// Farthest the contact has been from `start` (points): a palm stays put.
    reach: f32,
    /// False for a contact adopted mid-press (on a move), which never taps.
    can_tap: bool,
    /// Set while the touch has lifted but the slot lingers (see the module docs).
    lift: Option<Lift>,
}

/// A lifted thumb whose slot is kept for a moment.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lift {
    /// When it lifted, and when the slot frees if nothing re-grips it (diary seconds).
    at: f64,
    until: f64,
}

/// A far press that waits for the sim to see its freed slot empty once.
#[derive(Clone, Copy, Debug)]
struct Deferred {
    held: Held,
    slot: usize,
    /// True once `points()` has been called with the slot empty.
    seen_empty: bool,
}

impl Held {
    fn touch(id: u64, pos: Vec2, order: u64, can_tap: bool) -> Held {
        Held { pointer: Pointer::Touch(id), pos, start: pos, order, reach: 0.0, can_tap, lift: None }
    }

    fn move_to(&mut self, pos: Vec2) {
        self.pos = pos;
        self.reach = self.reach.max((pos - self.start).length());
    }
}

/// Max travel (points) for a press/release to count as a tap.
const TAP_SLOP: f32 = 18.0;

/// A lifted thumb's slot is kept this long (seconds) in case the lift was a dropout.
pub const LIFT_GRACE: f32 = 0.30;
/// A press this close (points) to a lingering slot continues that thumb.
pub const REGRIP_RADIUS: f32 = 80.0;
/// A re-grip this fast (seconds) is a screen dropout: no hand lifts and replants
/// a thumb that quickly.
const FLICKER_REGRIP: f64 = 0.10;
/// This many fast re-grips in one session mark the screen as flaky.
const FLICKER_LIMIT: u32 = 3;
/// On a flaky screen the grace and the re-grip radius widen to these: one
/// mid-range phone dropped thumbs for up to 0.3 s and re-pressed up to 0.1 in away,
/// and its re-grips piled up against the standard limits.
pub const FLAKY_LIFT_GRACE: f32 = 0.50;
pub const FLAKY_REGRIP_RADIUS: f32 = 120.0;

/// Palm corner zones: this fraction of the screen width in from either side...
pub const PALM_CORNER_W: f32 = 0.08;
/// ...and this fraction of the screen height up from the bottom.
pub const PALM_CORNER_H: f32 = 0.08;
/// A corner contact that has stayed within this distance of its press is palm-like.
pub const PALM_STILL_MM: f32 = 4.0;
/// Logical points per millimetre. On Android a point is a dp, 160 to the inch;
/// on desktop the palm rule never matters (no palms on a mouse).
const POINTS_PER_MM: f32 = 160.0 / 25.4;

/// Up to two thumbs: slot 0 = A, slot 1 = B.
#[derive(Clone, Debug, Default)]
pub struct Thumbs {
    slots: [Option<Held>; 2],
    cursor: Vec2,
    counter: u64,
    taps: Vec<Tap>,
    /// Touch ids that held a slot when [`Self::clear`] ran: the only touches that
    /// may take a slot by moving.
    cleared: Vec<u64>,
    /// Screen size in points, for the palm corners; zero = unknown (no palm rule).
    screen: Vec2,
    /// The last touches as text, for Settings > Touch log (memory only).
    diary: TouchDiary,
    /// A far press waiting for its freed slot to be seen empty (rule: see module docs).
    deferred: Option<Deferred>,
    dodging: bool,
    /// Re-grips so fast they can only be screen dropouts (see [`FLICKER_LIMIT`]).
    flickers: u32,
}

/// A point as the diary writes it: "(40.0,880.0)".
fn at(p: Vec2) -> String {
    format!("({:.1},{:.1})", p.x, p.y)
}

/// A pointer as the diary writes it: "#3" for a touch.
fn who(p: Pointer) -> String {
    match p {
        Pointer::Touch(id) => format!("#{id}"),
        Pointer::MouseLeft => "mouse-left".to_string(),
        Pointer::MouseRight => "mouse-right".to_string(),
    }
}

impl Thumbs {
    pub fn new() -> Self {
        Self::default()
    }

    /// True once this screen has dropped thumbs often enough to be called flaky.
    fn flaky(&self) -> bool {
        self.flickers >= FLICKER_LIMIT
    }

    /// How long a lifted thumb's slot lingers: longer on a flaky screen.
    fn grace(&self) -> f32 {
        if self.flaky() { FLAKY_LIFT_GRACE } else { LIFT_GRACE }
    }

    /// How near a press must be to take over a lingering slot.
    fn regrip_radius(&self) -> f32 {
        if self.flaky() { FLAKY_REGRIP_RADIUS } else { REGRIP_RADIUS }
    }

    /// The mouse cursor moved (desktop).
    pub fn cursor_moved(&mut self, pos: Vec2) {
        self.settle();
        self.cursor = pos;
        // Only the most recently pressed held mouse thumb follows the cursor.
        let latest = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.filter(|h| matches!(h.pointer, Pointer::MouseLeft | Pointer::MouseRight)).map(|h| (i, h.order)))
            .max_by_key(|&(_, o)| o)
            .map(|(i, _)| i);
        if let Some(i) = latest {
            if let Some(h) = self.slots[i].as_mut() {
                h.pos = pos;
            }
        }
    }

    /// A mouse button changed. `left` = thumb A, otherwise thumb B.
    pub fn mouse_button(&mut self, left: bool, pressed: bool) {
        self.settle();
        let (slot, pointer) = if left { (0, Pointer::MouseLeft) } else { (1, Pointer::MouseRight) };
        if pressed {
            // A touch already owning this slot keeps it.
            if self.slots[slot].is_none() {
                self.counter += 1;
                self.slots[slot] = Some(Held { pointer, pos: self.cursor, start: self.cursor, order: self.counter, reach: 0.0, can_tap: true, lift: None });
            }
        } else if self.slots[slot].is_some_and(|h| h.pointer == pointer) {
            self.release(slot);
        }
    }

    /// The screen size in points (for the palm corner zones).
    pub fn set_screen(&mut self, size: Vec2) {
        if size.x.is_finite() && size.y.is_finite() {
            if size != self.screen {
                self.diary.note(&format!("screen {:.1} x {:.1} pt (was {:.1} x {:.1})", size.x, size.y, self.screen.x, self.screen.y));
            }
            self.screen = size;
        }
    }

    /// Add a line to the touch diary (events the caller sees, such as graphics being down).
    pub fn note(&mut self, text: impl Into<String>) {
        self.diary.note(&text.into());
    }

    /// A diary line followed by where both thumbs are now.
    fn note_slots(&mut self, text: String) {
        let line = format!("{text} | {}", self.slots_text());
        self.diary.note(&line);
    }

    /// Both slots for the diary: "0=#3 (40.0,880.0) palm-like 1=-".
    fn slots_text(&self) -> String {
        let one = |i: usize| match self.slots[i] {
            None => format!("{i}=-"),
            Some(h) => format!("{i}={} {}{}", who(h.pointer), at(h.pos), if h.lift.is_some() { " lifted" } else if self.palm_like(&h) { " palm-like" } else { "" }),
        };
        format!("{} {}", one(0), one(1))
    }

    /// What "Copy touch log" puts on the clipboard: a header (build, screen,
    /// device) and then the diary, oldest line first.
    pub fn touch_log(&self) -> String {
        let mut out = format!("Twang Thang touch log\nversion: {}\n", crate::util::version_label());
        if self.screen.x > 0.0 && self.screen.y > 0.0 {
            out.push_str(&format!("screen: {:.1} x {:.1} pt\n", self.screen.x, self.screen.y));
        } else {
            out.push_str("screen: unknown\n");
        }
        for l in super::crash::device_info().lines().filter(|l| l.starts_with("device:") || l.starts_with("android:")) {
            out.push_str(l);
            out.push('\n');
        }
        out.push_str(&format!("times: seconds since the game opened\nlines: {}, oldest first\n\n", self.diary.len()));
        for l in self.diary.lines() {
            out.push_str(l);
            out.push('\n');
        }
        out
    }

    /// A touch event (winit `WindowEvent::Touch`).
    ///
    /// * A press with an id that is already held is a re-press: Android reuses a
    ///   pointer id once its finger lifts, so the earlier lift was lost. The slot
    ///   moves to the new spot instead of the band hanging off the old one.
    /// * A press with both slots full is ignored, unless it may replace a palm
    ///   (see the module docs).
    /// * A move from a touch with no slot takes a free slot only if that touch
    ///   held a slot when [`Self::clear`] ran.
    /// * A non-finite position never becomes a thumb position.
    /// * `Cancelled` releases like `Ended`, but is never a tap.
    pub fn touch(&mut self, id: u64, phase: TouchPhase, pos: Vec2) {
        self.touch_with_force(id, phase, pos, None);
    }

    /// [`Self::touch`] with the pressure the screen reported (0..=1), if it does,
    /// for the diary's press line.
    pub fn touch_with_force(&mut self, id: u64, phase: TouchPhase, pos: Vec2, force: Option<f32>) {
        self.settle();
        // A waiting far press is placed before anything else happens to the slots
        // (a move of its own touch just follows it).
        if phase == TouchPhase::Started || (phase != TouchPhase::Moved && self.deferred.is_some_and(|d| d.held.pointer == Pointer::Touch(id))) {
            self.place_deferred();
        }
        // A lingering slot has let go of its old id (it is matched by position instead).
        let found = self.slots.iter().position(|s| s.is_some_and(|h| h.lift.is_none() && h.pointer == Pointer::Touch(id)));
        let finite = pos.x.is_finite() && pos.y.is_finite();
        match phase {
            TouchPhase::Started => {
                self.cleared.retain(|&c| c != id);
                self.diary.forget_moves(id);
                let head = match force {
                    Some(f) => format!("press #{id} {} force {f:.2}", at(pos)),
                    None => format!("press #{id} {}", at(pos)),
                };
                if !finite {
                    log::info!("touch: press {id} at a non-finite position ignored");
                    self.note_slots(format!("{head} -> non-finite, ignored"));
                    return;
                }
                if found.is_none() && self.regrip(id, pos) {
                    return;
                }
                self.counter += 1;
                let h = Held::touch(id, pos, self.counter, true);
                if let Some(i) = found {
                    let was = self.slots[i].map(|h| h.pos);
                    log::info!("touch: press {id} while already held at {was:?}; its lift was lost, re-pressing at {pos:?}");
                    self.slots[i] = Some(h);
                    let was = was.map_or_else(|| "?".to_string(), at);
                    self.note_slots(format!("{head} -> re-press slot {i}, lift was lost (was at {was})"));
                    return;
                }
                let outcome = self.press(h);
                self.note_slots(format!("{head} -> {outcome}"));
            }
            TouchPhase::Moved => {
                if !finite {
                    return;
                }
                if let Some(i) = found {
                    if let Some(h) = self.slots[i].as_mut() {
                        h.move_to(pos);
                    }
                    if self.diary.move_due(id) {
                        self.diary.note(&format!("move #{id} {} slot {i}", at(pos)));
                    }
                    return;
                }
                if let Some(d) = self.deferred.as_mut().filter(|d| d.held.pointer == Pointer::Touch(id)) {
                    d.held.move_to(pos);
                    return;
                }
                // A finger held over a clear gets its slot back; it never taps on lift.
                let Some(k) = self.cleared.iter().position(|&c| c == id) else { return };
                let Some(free) = self.slots.iter().position(|s| s.is_none()) else { return };
                self.cleared.remove(k);
                self.counter += 1;
                self.slots[free] = Some(Held::touch(id, pos, self.counter, false));
                self.note_slots(format!("move #{id} {} takes slot {free} back after a clear (never a tap)", at(pos)));
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.cleared.retain(|&c| c != id);
                self.diary.forget_moves(id);
                let name = if phase == TouchPhase::Cancelled { "cancel" } else { "lift" };
                let Some(i) = found else {
                    self.note_slots(format!("{name} #{id} {} holds no slot", at(pos)));
                    return;
                };
                if phase == TouchPhase::Cancelled {
                    self.slots[i] = None;
                    self.note_slots(format!("cancel #{id} {} frees slot {i}", at(pos)));
                    return;
                }
                if let (Some(h), true) = (self.slots[i].as_mut(), finite) {
                    h.pos = pos;
                }
                if self.slots[1 - i].is_some() {
                    // The other thumb is down (or just lifted): this lift may be a dropout.
                    let now = self.diary.now();
                    let grace = self.grace();
                    self.decide_tap(i);
                    if let Some(h) = self.slots[i].as_mut() {
                        h.lift = Some(Lift { at: now, until: now + grace as f64 });
                    }
                    let ms = grace * 1000.0;
                    log::info!("touch: lift {id} at {pos:?} slot {i} lingers {ms:.0} ms (other thumb down)");
                    self.note_slots(format!("lift #{id} {} slot {i} lingers {ms:.0} ms (other thumb down)", at(pos)));
                    return;
                }
                let tap = self.release(i);
                self.note_slots(format!("lift #{id} {} frees slot {i}, {}", at(pos), if tap { "a tap" } else { "not a tap" }));
            }
        }
    }

    /// Free any lingering slot whose time is up. Called by everything that reads
    /// or changes the slots, so expiry never waits for a further touch.
    fn settle(&mut self) {
        let now = self.diary.now();
        for i in 0..2 {
            if self.slots[i].and_then(|h| h.lift).is_some_and(|l| now >= l.until) {
                self.slots[i] = None;
                let ms = self.grace() * 1000.0;
                log::info!("touch: lift of slot {i} confirmed after {ms:.0} ms");
                self.note_slots(format!("lift of slot {i} confirmed after {ms:.0} ms"));
            }
        }
    }

    /// The lingering slot nearest `pos` (index, distance), if any, within `radius`.
    fn lingering_near(&self, pos: Vec2, radius: f32) -> Option<(usize, f32)> {
        (0..2)
            .filter_map(|i| self.slots[i].filter(|h| h.lift.is_some()).map(|h| (i, (h.pos - pos).length())))
            .filter(|&(_, d)| d <= radius)
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// A press while a slot lingers. Within [`REGRIP_RADIUS`] of one: it continues
    /// that thumb (same slot, new id, never a tap). Otherwise, with no free slot,
    /// the nearest lingering slot is freed now as a real lift and the press waits
    /// in `deferred`: `points()` shows the slot empty once, then places it.
    /// Returns true when it handled the press.
    fn regrip(&mut self, id: u64, pos: Vec2) -> bool {
        let now = self.diary.now();
        if let Some((i, d)) = self.lingering_near(pos, self.regrip_radius()) {
            let old = self.slots[i].expect("lingering_near found a slot");
            let lift = old.lift.expect("lingering_near found a lingering slot");
            self.counter += 1;
            self.slots[i] = Some(Held::touch(id, pos, self.counter, false));
            let ms = ((now - lift.at) * 1000.0).round();
            if now - lift.at < FLICKER_REGRIP {
                self.flickers += 1;
                if self.flaky() && self.flickers == FLICKER_LIMIT {
                    log::info!("touch: {} dropouts under {:.0} ms: flaky screen, grace {:.0} ms, re-grip radius {:.0} pt", self.flickers, FLICKER_REGRIP * 1000.0, FLAKY_LIFT_GRACE * 1000.0, FLAKY_REGRIP_RADIUS);
                    self.note_slots(format!("flaky screen after {} dropouts: lift grace now {:.0} ms, re-grip radius {:.0} pt", self.flickers, FLAKY_LIFT_GRACE * 1000.0, FLAKY_REGRIP_RADIUS));
                }
            }
            log::info!("touch: re-grip {id} at {pos:?} takes slot {i} from lifted {:?} after {ms:.0} ms, {d:.1} pt", old.pointer);
            self.note_slots(format!("re-grip #{id} {} takes slot {i} from lifted {} after {ms:.0} ms, {d:.1} pt", at(pos), who(old.pointer)));
            return true;
        }
        if self.slots.iter().any(|s| s.is_none()) {
            return false;
        }
        let Some((i, d)) = self.lingering_near(pos, f32::INFINITY) else { return false };
        self.counter += 1;
        let held = Held::touch(id, pos, self.counter, true);
        self.slots[i] = None;
        self.deferred = Some(Deferred { held, slot: i, seen_empty: false });
        log::info!("touch: press {id} at {pos:?} {d:.1} pt from lifted slot {i}: slot {i} freed now, press placed next frame");
        self.note_slots(format!("press #{id} {} {d:.1} pt from lifted slot {i}: slot {i} freed now, press placed next frame", at(pos)));
        true
    }

    /// Put a waiting far press into its slot (if still empty).
    fn place_deferred(&mut self) {
        if let Some(d) = self.deferred.take() {
            if self.slots[d.slot].is_none() {
                self.slots[d.slot] = Some(d.held);
            }
        }
    }

    /// A fresh press with no slot: a free slot, else a palm's slot, else ignored.
    /// Returns what happened, for the diary.
    fn press(&mut self, h: Held) -> String {
        if let Some(free) = self.slots.iter().position(|s| s.is_none()) {
            self.slots[free] = Some(h);
            return format!("slot {free} (free)");
        }
        if let Some(i) = self.grip_for(&h) {
            let old = self.slots[i].replace(h);
            log::info!("touch: palm-like {:?} (pressed {:?}, moved {:.1} pt) gives its slot to {:?} at {:?}", old.map(|o| o.pointer), old.map(|o| o.start), old.map_or(0.0, |o| o.reach), h.pointer, h.pos);
            if let Some(Pointer::Touch(old_id)) = old.map(|o| o.pointer) {
                self.diary.forget_moves(old_id);
            }
            let old = old.expect("grip_for found a held contact");
            return format!("palm-like {} (pressed at {}, moved {:.1} pt) gives slot {i}", who(old.pointer), at(old.start), old.reach);
        }
        // Device check for the phantom touch: which contacts hold the band.
        log::info!("touch: extra press {:?} at {:?} ignored; thumbs held: {:?}", h.pointer, h.pos, self.held_touches());
        "extra, ignored".to_string()
    }

    /// The slot a press `h` may take from a palm: the held contact is palm-like,
    /// the press is on the same half of the screen as it, and the other thumb is
    /// on the other half. A palm-like press never swaps.
    fn grip_for(&self, h: &Held) -> Option<usize> {
        if self.palm_like(h) {
            return None;
        }
        // A lingering slot is never a palm and never the "other thumb" for the swap.
        let left = |p: Vec2| p.x < self.screen.x * 0.5;
        (0..2).find(|&i| {
            let (Some(palm), Some(other)) = (self.slots[i], self.slots[1 - i]) else { return false };
            if other.lift.is_some() {
                return false;
            }
            self.palm_like(&palm) && left(h.pos) == left(palm.start) && left(other.pos) != left(palm.start)
        })
    }

    /// A touch that pressed in an outer bottom corner of the screen and has stayed
    /// put. "Moved" is the farthest it has been from its press, so a wobbling palm
    /// stays still and a thumb that went out and came back has moved.
    fn palm_like(&self, h: &Held) -> bool {
        let s = self.screen;
        let in_corner = s.x > 0.0
            && s.y > 0.0
            && h.start.y >= s.y * (1.0 - PALM_CORNER_H)
            && (h.start.x <= s.x * PALM_CORNER_W || h.start.x >= s.x * (1.0 - PALM_CORNER_W));
        h.lift.is_none() && matches!(h.pointer, Pointer::Touch(_)) && in_corner && h.reach < PALM_STILL_MM * POINTS_PER_MM
    }

    /// The touches holding thumb slots, as (id, position, press position, reach), for logs.
    fn held_touches(&self) -> Vec<(u64, Vec2, Vec2, f32)> {
        self.slots
            .iter()
            .flatten()
            .filter_map(|h| match h.pointer {
                Pointer::Touch(id) => Some((id, h.pos, h.start, h.reach)),
                _ => None,
            })
            .collect()
    }

    /// Queue a tap for the slot's touch if its lift counts as one; true when it did.
    fn decide_tap(&mut self, slot: usize) -> bool {
        match self.slots[slot] {
            Some(h) if h.can_tap && (h.pos - h.start).length() <= TAP_SLOP => {
                self.taps.push(Tap { pos: h.pos });
                true
            }
            _ => false,
        }
    }

    /// Free a slot; true when the release counted as a tap.
    fn release(&mut self, slot: usize) -> bool {
        let tap = self.decide_tap(slot);
        self.slots[slot] = None;
        tap
    }

    /// Forget every pointer (focus lost, screen change).
    pub fn clear(&mut self) {
        self.clear_because("no reason given");
    }

    /// [`Self::clear`], with the reason written in the touch diary.
    pub fn clear_because(&mut self, reason: &str) {
        self.settle();
        let before = self.slots_text();
        self.deferred = None;
        self.diary.forget_all_moves();
        // Added to, not replaced: a still finger held through two clears in a
        // row can still adopt a slot when it moves.
        let held: Vec<u64> = self.slots.iter().flatten().filter(|h| h.lift.is_none()).filter_map(|h| match h.pointer {
            Pointer::Touch(id) => Some(id),
            _ => None,
        }).collect();
        for id in held {
            if !self.cleared.contains(&id) {
                self.cleared.push(id);
            }
        }
        self.slots = [None, None];
        self.taps.clear();
        self.dodging = false;
        self.note_slots(format!("clear ({reason}), was {before}"));
    }

    /// Thumb positions in screen points, A first (0..=2 of them). Lingering
    /// slots count. A deferred far press stays out of the first call made after
    /// its slot was freed, so the sim sees that thumb lifted for one frame.
    pub fn points(&mut self) -> Vec<Vec2> {
        self.settle();
        match self.deferred.as_mut() {
            Some(d) if !d.seen_empty => d.seen_empty = true,
            Some(_) => self.place_deferred(),
            None => {}
        }
        self.slots.iter().flatten().map(|h| h.pos).collect()
    }

    /// During a shard threat, lifting both thumbs removes the band on this
    /// frame. One lost contact still uses the normal touchscreen grace.
    pub fn field_points(&mut self, hazard: bool) -> Vec<Vec2> {
        let points = self.points();
        let down = self.slots.iter().flatten().filter(|h| h.lift.is_none()).count();
        if hazard && down == 0 { self.dodging = true; }
        if down == 2 { self.dodging = false; }
        if self.dodging {
            return self.slots.iter().flatten().filter(|h| h.lift.is_none()).map(|h| h.pos).collect();
        }
        points
    }

    /// Let `secs` pass on the touch clock (tests whose frames run faster than real time).
    #[cfg(test)]
    pub fn advance_clock(&mut self, secs: f64) {
        let now = self.diary.now();
        self.diary.pin_time(now + secs);
    }

    /// Number of thumbs down (a lingering slot counts).
    pub fn count(&mut self) -> usize {
        self.settle();
        self.slots.iter().flatten().count()
    }

    /// Taps completed since the last call.
    pub fn take_taps(&mut self) -> Vec<Tap> {
        std::mem::take(&mut self.taps)
    }

    pub fn cursor(&self) -> Vec2 {
        self.cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    #[test]
    fn left_then_right_then_drag_widens_only_the_latest_thumb() {
        let mut t = Thumbs::new();
        t.cursor_moved(v(200.0, 800.0));
        t.mouse_button(true, true);
        assert_eq!(t.points(), vec![v(200.0, 800.0)]);
        t.mouse_button(false, true);
        t.cursor_moved(v(320.0, 790.0));
        // A stays where it was pressed, B (most recent) follows the cursor.
        assert_eq!(t.points(), vec![v(200.0, 800.0), v(320.0, 790.0)]);
        t.mouse_button(false, false);
        assert_eq!(t.points(), vec![v(200.0, 800.0)]);
        // With B gone, A is the latest held thumb again and follows.
        t.cursor_moved(v(100.0, 820.0));
        assert_eq!(t.points(), vec![v(100.0, 820.0)]);
    }

    #[test]
    fn single_left_drag_moves_thumb_a() {
        let mut t = Thumbs::new();
        t.mouse_button(true, true);
        t.cursor_moved(v(50.0, 60.0));
        assert_eq!(t.points(), vec![v(50.0, 60.0)]);
        t.mouse_button(true, false);
        assert_eq!(t.count(), 0);
        assert!(t.take_taps().is_empty(), "a long drag is not a tap");
    }

    #[test]
    fn touches_keep_their_slot_and_extra_fingers_are_ignored() {
        let mut t = Thumbs::new();
        t.touch(7, TouchPhase::Started, v(100.0, 800.0));
        t.touch(9, TouchPhase::Started, v(300.0, 800.0));
        t.touch(11, TouchPhase::Started, v(200.0, 500.0));
        assert_eq!(t.count(), 2);
        t.touch(11, TouchPhase::Moved, v(0.0, 0.0));
        t.touch(7, TouchPhase::Moved, v(120.0, 790.0));
        assert_eq!(t.points(), vec![v(120.0, 790.0), v(300.0, 800.0)]);
        // Lift A: B keeps its position and stays thumb B.
        t.touch(7, TouchPhase::Ended, v(120.0, 790.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        assert_eq!(t.points(), vec![v(300.0, 800.0)]);
        // A new finger fills the empty slot A.
        t.touch(12, TouchPhase::Started, v(90.0, 810.0));
        assert_eq!(t.points(), vec![v(90.0, 810.0), v(300.0, 800.0)]);
    }

    #[test]
    fn short_press_is_a_tap() {
        let mut t = Thumbs::new();
        t.touch(1, TouchPhase::Started, v(200.0, 300.0));
        t.touch(1, TouchPhase::Ended, v(205.0, 302.0));
        assert_eq!(t.take_taps(), vec![Tap { pos: v(205.0, 302.0) }]);
        assert!(t.take_taps().is_empty());
    }

    #[test]
    fn mouse_does_not_steal_a_touch_slot() {
        let mut t = Thumbs::new();
        t.touch(3, TouchPhase::Started, v(10.0, 10.0));
        t.cursor_moved(v(400.0, 400.0));
        t.mouse_button(true, true); // slot A is the touch's
        assert_eq!(t.points(), vec![v(10.0, 10.0)]);
        t.mouse_button(false, true);
        assert_eq!(t.points(), vec![v(10.0, 10.0), v(400.0, 400.0)]);
    }

    // ---- phantom touch (v0.8.2) ----

    /// Reproduction: a thumb whose lift was lost (its Ended never arrived) left a stale
    /// slot. Android hands the next finger the lowest free pointer id, which is that
    /// same id: the new press must take over the slot at the new spot, not be ignored
    /// while the band hangs off the old one.
    #[test]
    fn a_reused_id_after_a_lost_lift_re_presses_at_the_new_spot() {
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(40.0, 880.0)); // left thumb, bottom left
        t.touch(1, TouchPhase::Started, v(400.0, 860.0));
        // The left thumb lifts; its Ended is lost. It comes down again elsewhere.
        t.touch(0, TouchPhase::Started, v(160.0, 820.0));
        assert_eq!(t.points(), vec![v(160.0, 820.0), v(400.0, 860.0)], "no point stays where no finger is");
        // And it is a fresh press: a short release is a tap at the new spot.
        t.touch(0, TouchPhase::Ended, v(162.0, 821.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        assert_eq!(t.take_taps(), vec![Tap { pos: v(162.0, 821.0) }]);
    }

    #[test]
    fn cancelled_clears_the_point_and_is_not_a_tap() {
        let mut t = Thumbs::new();
        t.touch(4, TouchPhase::Started, v(100.0, 800.0));
        t.touch(5, TouchPhase::Started, v(300.0, 800.0));
        t.touch(4, TouchPhase::Cancelled, v(100.0, 800.0));
        assert_eq!(t.points(), vec![v(300.0, 800.0)]);
        t.touch(5, TouchPhase::Cancelled, v(300.0, 800.0));
        assert_eq!(t.count(), 0);
        assert!(t.take_taps().is_empty(), "a cancelled touch (system gesture, palm) never taps a button");
    }

    #[test]
    fn a_third_touch_mid_band_never_moves_or_replaces_a_thumb() {
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(150.0, 820.0));
        t.touch(1, TouchPhase::Started, v(300.0, 820.0));
        // A palm or grip contact at the bottom-left corner, then it moves and lifts.
        t.touch(2, TouchPhase::Started, v(2.0, 898.0));
        t.touch(2, TouchPhase::Moved, v(4.0, 896.0));
        assert_eq!(t.points(), vec![v(150.0, 820.0), v(300.0, 820.0)]);
        t.touch(2, TouchPhase::Ended, v(4.0, 896.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        t.touch(2, TouchPhase::Cancelled, v(4.0, 896.0));
        assert_eq!(t.points(), vec![v(150.0, 820.0), v(300.0, 820.0)]);
        assert!(t.take_taps().is_empty(), "an ignored contact is not a tap either");
        // The thumbs still drive the band.
        t.touch(1, TouchPhase::Moved, v(320.0, 815.0));
        assert_eq!(t.points(), vec![v(150.0, 820.0), v(320.0, 815.0)]);
    }

    #[test]
    fn no_point_at_a_non_finite_position() {
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(f32::NAN, 800.0));
        assert_eq!(t.count(), 0, "a press at NaN is no thumb");
        t.touch(1, TouchPhase::Started, v(200.0, 800.0));
        t.touch(1, TouchPhase::Moved, v(f32::INFINITY, 800.0));
        assert_eq!(t.points(), vec![v(200.0, 800.0)], "a non-finite move keeps the last good spot");
        t.touch(1, TouchPhase::Ended, v(f32::NAN, f32::NAN));
        assert_eq!(t.count(), 0, "a lift still lifts");
        assert!(t.points().iter().all(|p| p.x.is_finite() && p.y.is_finite()));
    }

    #[test]
    fn clear_drops_stale_points_and_pending_taps() {
        // What focus loss, suspend and resume call (app.rs).
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(40.0, 880.0));
        t.touch(1, TouchPhase::Started, v(400.0, 860.0));
        t.touch(1, TouchPhase::Ended, v(400.0, 860.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        t.clear();
        assert_eq!(t.count(), 0);
        assert!(t.take_taps().is_empty());
        // The lift that was lost before the clear arrives late: nothing happens.
        t.touch(0, TouchPhase::Ended, v(40.0, 880.0));
        assert!(t.take_taps().is_empty());
        t.touch(7, TouchPhase::Started, v(100.0, 800.0));
        assert_eq!(t.points(), vec![v(100.0, 800.0)]);
    }

    // ---- palm swap and adoption (v0.8.2) ----

    /// A 450x900-point phone: corners are x <= 67.5 or >= 382.5, y >= 792.
    fn phone() -> Thumbs {
        let mut t = Thumbs::new();
        t.set_screen(v(450.0, 900.0));
        t
    }

    /// Reproduction of a reported case: the left thumb lifts, the base of the
    /// left hand touches the bottom-left corner and takes the free slot (the band
    /// would run from the corner to the right thumb and snap). When the thumb
    /// replants it takes the slot back, and the band follows the thumb.
    #[test]
    fn a_still_palm_in_the_corner_gives_its_slot_to_the_replanted_thumb() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(0, TouchPhase::Ended, v(120.0, 800.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        t.take_taps(); // that short lift was a tap; the palm's must not be
        t.touch(2, TouchPhase::Started, v(12.0, 890.0)); // palm, bottom-left
        t.touch(2, TouchPhase::Moved, v(14.0, 888.0)); // grip wobble
        assert_eq!(t.points(), vec![v(14.0, 888.0), v(330.0, 800.0)], "the palm took the free slot");
        t.touch(3, TouchPhase::Started, v(110.0, 790.0)); // the thumb replants
        assert_eq!(t.points(), vec![v(110.0, 790.0), v(330.0, 800.0)]);
        t.touch(3, TouchPhase::Moved, v(140.0, 780.0));
        t.touch(2, TouchPhase::Moved, v(13.0, 889.0)); // the palm is still down: no flapping
        assert_eq!(t.points(), vec![v(140.0, 780.0), v(330.0, 800.0)], "the band follows the thumb");
        t.touch(2, TouchPhase::Ended, v(13.0, 889.0));
        assert_eq!(t.points(), vec![v(140.0, 780.0), v(330.0, 800.0)]);
        assert!(t.take_taps().is_empty(), "the palm's lift taps nothing");
    }

    #[test]
    fn a_thumb_that_started_in_the_corner_but_moved_is_never_replaced() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(20.0, 880.0)); // in the corner zone
        t.touch(0, TouchPhase::Moved, v(60.0, 850.0)); // 50 pt: a thumb, not a palm
        t.touch(0, TouchPhase::Moved, v(22.0, 879.0)); // and back: it still moved
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(200.0, 700.0));
        t.touch(2, TouchPhase::Moved, v(205.0, 690.0));
        assert_eq!(t.points(), vec![v(22.0, 879.0), v(330.0, 800.0)]);
    }

    #[test]
    fn two_real_thumbs_plus_a_third_press_are_unchanged() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(225.0, 600.0));
        t.touch(2, TouchPhase::Moved, v(230.0, 590.0));
        t.touch(3, TouchPhase::Started, v(10.0, 895.0));
        assert_eq!(t.points(), vec![v(120.0, 800.0), v(330.0, 800.0)]);
    }

    #[test]
    fn a_still_thumb_in_a_corner_keeps_its_slot_unless_the_halves_match() {
        // Third press on the opposite half: no swap.
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(20.0, 880.0)); // still, bottom-left corner
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(300.0, 700.0));
        assert_eq!(t.points(), vec![v(20.0, 880.0), v(330.0, 800.0)]);
        // Other thumb on the same half as the corner contact: no swap either.
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(20.0, 880.0));
        t.touch(1, TouchPhase::Started, v(150.0, 800.0));
        t.touch(2, TouchPhase::Started, v(100.0, 700.0));
        assert_eq!(t.points(), vec![v(20.0, 880.0), v(150.0, 800.0)]);
        // Outside the tightened corner (x > 8% of the width): no swap.
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(50.0, 880.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(100.0, 790.0));
        assert_eq!(t.points(), vec![v(50.0, 880.0), v(330.0, 800.0)]);
    }

    #[test]
    fn a_refused_stray_never_adopts_a_freed_slot_and_the_next_press_wins() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(225.0, 600.0)); // refused
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        t.touch(2, TouchPhase::Moved, v(226.0, 600.0));
        assert_eq!(t.points(), vec![v(120.0, 800.0)], "the stray must lift and press again");
        t.touch(3, TouchPhase::Started, v(320.0, 790.0)); // the thumb replants
        t.touch(2, TouchPhase::Moved, v(227.0, 600.0));
        assert_eq!(t.points(), vec![v(120.0, 800.0), v(320.0, 790.0)]);
    }

    #[test]
    fn a_finger_down_over_a_clear_gets_its_slot_back_on_its_next_move() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.clear(); // a screen change
        t.touch(0, TouchPhase::Moved, v(121.0, 800.0));
        t.touch(1, TouchPhase::Moved, v(331.0, 800.0));
        assert_eq!(t.points(), vec![v(121.0, 800.0), v(331.0, 800.0)]);
        t.touch(0, TouchPhase::Ended, v(121.0, 800.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        assert!(t.take_taps().is_empty(), "lifting a finger held over a screen change taps nothing");
        // Once lifted, the id is no longer adoptable.
        t.touch(0, TouchPhase::Moved, v(120.0, 800.0));
        assert_eq!(t.points(), vec![v(331.0, 800.0)]);
    }

    // ---- the touch diary ----

    /// The diary lines without their timestamps.
    fn diary(t: &Thumbs) -> Vec<String> {
        t.diary.lines().map(|l| l.split_once(' ').unwrap().1.to_string()).collect()
    }

    #[test]
    fn the_diary_writes_a_press_into_a_free_slot_with_force_and_a_lift_and_a_cancel() {
        let mut t = phone();
        t.diary.pin_time(12.345);
        t.touch_with_force(3, TouchPhase::Started, v(40.0, 880.0), Some(0.314));
        t.touch(1, TouchPhase::Started, v(300.0, 860.0));
        t.touch(3, TouchPhase::Cancelled, v(41.0, 879.0));
        t.touch(1, TouchPhase::Ended, v(302.0, 861.0));
        t.touch(9, TouchPhase::Ended, v(5.0, 6.0));
        assert_eq!(diary(&t)[0], "screen 450.0 x 900.0 pt (was 0.0 x 0.0)");
        assert!(t.diary.lines().nth(1).unwrap().starts_with("12.345 press #3"), "each line starts with the seconds, 3 decimals");
        assert_eq!(diary(&t)[1..], [
            "press #3 (40.0,880.0) force 0.31 -> slot 0 (free) | 0=#3 (40.0,880.0) 1=-",
            "press #1 (300.0,860.0) -> slot 1 (free) | 0=#3 (40.0,880.0) 1=#1 (300.0,860.0)",
            "cancel #3 (41.0,879.0) frees slot 0 | 0=- 1=#1 (300.0,860.0)",
            "lift #1 (302.0,861.0) frees slot 1, a tap | 0=- 1=-",
            "lift #9 (5.0,6.0) holds no slot | 0=- 1=-",
        ]);
    }

    #[test]
    fn the_diary_says_when_a_lift_was_not_a_tap() {
        let mut t = phone();
        t.touch(1, TouchPhase::Started, v(100.0, 500.0));
        t.touch(1, TouchPhase::Ended, v(300.0, 500.0));
        assert_eq!(diary(&t).last().unwrap(), "lift #1 (300.0,500.0) frees slot 0, not a tap | 0=- 1=-");
    }

    #[test]
    fn the_diary_writes_an_extra_press_and_a_non_finite_press_as_ignored() {
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(225.0, 600.0));
        t.touch(5, TouchPhase::Started, v(f32::NAN, 600.0));
        let d = diary(&t);
        assert_eq!(d[2], "press #2 (225.0,600.0) -> extra, ignored | 0=#0 (120.0,800.0) 1=#1 (330.0,800.0)");
        assert_eq!(d[3], "press #5 (NaN,600.0) -> non-finite, ignored | 0=#0 (120.0,800.0) 1=#1 (330.0,800.0)");
    }

    #[test]
    fn the_diary_writes_a_lost_lift_re_press() {
        let mut t = Thumbs::new();
        t.touch(0, TouchPhase::Started, v(40.0, 880.0));
        t.touch(1, TouchPhase::Started, v(400.0, 860.0));
        t.touch(0, TouchPhase::Started, v(160.0, 820.0));
        assert_eq!(
            diary(&t).last().unwrap(),
            "press #0 (160.0,820.0) -> re-press slot 0, lift was lost (was at (40.0,880.0)) | 0=#0 (160.0,820.0) 1=#1 (400.0,860.0)"
        );
    }

    #[test]
    fn the_diary_writes_a_palm_like_swap() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(0, TouchPhase::Ended, v(120.0, 800.0));
        t.diary.pin_time(t.diary.now() + 1.0); // past the lift grace: the lift is confirmed
        t.touch(2, TouchPhase::Started, v(12.0, 890.0));
        t.touch(3, TouchPhase::Started, v(110.0, 790.0));
        let d = diary(&t);
        assert_eq!(d[5], "press #2 (12.0,890.0) -> slot 0 (free) | 0=#2 (12.0,890.0) palm-like 1=#1 (330.0,800.0)");
        assert_eq!(
            d[6],
            "press #3 (110.0,790.0) -> palm-like #2 (pressed at (12.0,890.0), moved 0.0 pt) gives slot 0 | 0=#3 (110.0,790.0) 1=#1 (330.0,800.0)"
        );
    }

    #[test]
    fn the_diary_writes_one_move_per_touch_per_two_tenths_of_a_second_and_only_for_held_touches() {
        let mut t = phone();
        t.touch(0, TouchPhase::Started, v(120.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(2, TouchPhase::Started, v(225.0, 600.0)); // refused: no slot
        let moves = |t: &Thumbs| diary(t).iter().filter(|l| l.starts_with("move")).cloned().collect::<Vec<_>>();
        t.diary.pin_time(1.0);
        t.touch(0, TouchPhase::Moved, v(121.0, 800.0));
        t.touch(2, TouchPhase::Moved, v(226.0, 600.0));
        t.diary.pin_time(1.1);
        t.touch(0, TouchPhase::Moved, v(122.0, 800.0));
        t.touch(1, TouchPhase::Moved, v(331.0, 800.0));
        t.diary.pin_time(1.25);
        t.touch(0, TouchPhase::Moved, v(123.0, 800.0));
        assert_eq!(moves(&t), ["move #0 (121.0,800.0) slot 0", "move #1 (331.0,800.0) slot 1", "move #0 (123.0,800.0) slot 0"]);
    }

    #[test]
    fn the_diary_writes_a_clear_with_its_reason_and_a_screen_change_once() {
        let mut t = phone();
        t.touch(3, TouchPhase::Started, v(40.0, 880.0));
        t.set_screen(v(450.0, 900.0));
        t.set_screen(v(900.0, 450.0));
        t.clear_because("focus lost");
        t.note("graphics down: Ended #3");
        let d = diary(&t);
        assert_eq!(d.iter().filter(|l| l.starts_with("screen ")).count(), 2, "450x900 once, then 900x450; the repeat says nothing");
        assert_eq!(d[d.len() - 2], "clear (focus lost), was 0=#3 (40.0,880.0) palm-like 1=- | 0=- 1=-");
        assert_eq!(d[d.len() - 1], "graphics down: Ended #3");
    }

    #[test]
    fn the_touch_log_starts_with_the_build_and_screen_then_the_lines_oldest_first() {
        let mut t = phone();
        t.touch_with_force(3, TouchPhase::Started, v(40.0, 880.0), Some(0.31));
        t.touch(1, TouchPhase::Started, v(300.0, 860.0));
        let log = t.touch_log();
        assert!(log.starts_with(&format!("Twang Thang touch log\nversion: {}\nscreen: 450.0 x 900.0 pt\n", crate::util::version_label())), "{log}");
        assert!(log.contains("device: "), "{log}");
        let first = log.find("press #3").unwrap();
        let second = log.find("press #1").unwrap();
        assert!(first < second);
        if std::env::var("SHOW_TOUCH_LOG").is_ok() {
            println!("{log}");
        }
    }

    // ---- lift grace ----

    /// Two thumbs down at `a` (slot 0, #0) and `b` (slot 1, #1), the clock at 10 s.
    fn two_thumbs(a: Vec2, b: Vec2) -> Thumbs {
        let mut t = phone();
        t.set_screen(v(1000.0, 2000.0)); // wide and tall: no corner here
        t.diary.pin_time(10.0);
        t.touch(0, TouchPhase::Started, a);
        t.touch(1, TouchPhase::Started, b);
        t
    }

    /// Move the pinned clock to 10 s plus `ms`.
    fn after(t: &mut Thumbs, ms: f64) {
        t.diary.pin_time(10.0 + ms / 1000.0);
    }

    #[test]
    fn shard_receipt_keeps_single_thumb_grace() {
        for unstable in [false,true] {
            let mut t = two_thumbs(v(400.0,900.0),v(100.0,900.0));
            if unstable { flaky(&mut t); }
            let (start, grace) = if unstable { (10.2,0.5) } else { (10.0,0.3) };
            t.touch(1,TouchPhase::Ended,v(100.0,900.0));
            t.diary.pin_time(start + grace - 0.001);
            assert_eq!(t.field_points(true).len(),2);
            t.diary.pin_time(start + grace + 0.001);
            assert_eq!(t.field_points(true),vec![v(400.0,900.0)]);
        }
    }

    #[test]
    fn shard_dodge_requires_both_lifts_and_two_real_contacts_to_rejoin() {
        let (a,b) = (v(310.0, 900.0), v(700.0, 900.0));
        for delay in [0.0, 49.0] {
            let mut t = two_thumbs(a,b);
            t.touch(0, TouchPhase::Ended, a);
            assert_eq!(t.field_points(true).len(), 2);
            after(&mut t, delay);
            t.touch(1, TouchPhase::Ended, b);
            let mut control = t.clone();
            assert_eq!(control.field_points(false).len(), 2);
            assert!(t.field_points(true).is_empty());
            after(&mut t, 151.0);
            t.touch(2, TouchPhase::Started, a);
            assert_eq!(t.field_points(false), vec![a]);
            after(&mut t, 236.0);
            t.touch(3, TouchPhase::Started, b);
            assert_eq!(t.field_points(false).len(), 2);
        }
    }

    #[test]
    fn dropout_a_one_thumb_lifts_and_presses_again_17_ms_later_on_the_same_id() {
        let mut t = two_thumbs(v(400.0, 900.0), v(91.7, 963.6));
        t.touch(1, TouchPhase::Ended, v(91.7, 963.6));
        assert_eq!(t.points(), vec![v(400.0, 900.0), v(91.7, 963.6)], "the lifted thumb lingers");
        after(&mut t, 17.0);
        t.touch(1, TouchPhase::Started, v(95.3, 965.8));
        assert_eq!(t.points(), vec![v(400.0, 900.0), v(95.3, 965.8)], "same slot, new spot");
        assert!(t.take_taps().iter().all(|tap| tap.pos != v(95.3, 965.8)), "a re-grip is not a tap candidate");
        t.touch(1, TouchPhase::Ended, v(95.3, 965.8));
        t.take_taps();
        let d = diary(&t);
        assert!(d.iter().any(|l| l.starts_with("lift #1 (91.7,963.6) slot 1 lingers 300 ms (other thumb down) | 0=#0 (400.0,900.0) 1=#1 (91.7,963.6) lifted")), "{d:#?}");
        assert!(d.iter().any(|l| l.starts_with("re-grip #1 (95.3,965.8) takes slot 1 from lifted #1 after 17 ms, 4.2 pt")), "{d:#?}");
        assert!(!d.iter().any(|l| l.contains("confirmed")), "{d:#?}");
    }

    #[test]
    fn dropout_b_both_lift_49_ms_apart_and_come_back_with_their_ids_swapped() {
        let mut t = two_thumbs(v(353.3, 922.2), v(121.8, 880.4));
        t.touch(0, TouchPhase::Ended, v(353.3, 922.2));
        assert_eq!(t.points().len(), 2);
        after(&mut t, 49.0);
        t.touch(1, TouchPhase::Ended, v(121.8, 880.4));
        assert_eq!(t.points(), vec![v(353.3, 922.2), v(121.8, 880.4)]);
        after(&mut t, 184.0);
        t.touch(0, TouchPhase::Started, v(136.6, 905.2)); // #0 is now on the left
        assert_eq!(t.points(), vec![v(353.3, 922.2), v(136.6, 905.2)], "slot 1 takes it by position");
        after(&mut t, 200.0);
        t.touch(1, TouchPhase::Started, v(379.3, 902.5));
        assert_eq!(t.points(), vec![v(379.3, 902.5), v(136.6, 905.2)]);
        after(&mut t, 700.0);
        assert_eq!(t.points().len(), 2, "both are held touches now; nothing expires");
        assert!(!diary(&t).iter().any(|l| l.contains("confirmed")));
    }

    #[test]
    fn dropout_c_both_lift_in_one_frame_and_come_back_151_and_236_ms_later() {
        let mut t = two_thumbs(v(314.2, 887.2), v(467.4, 877.3));
        t.touch(0, TouchPhase::Ended, v(314.2, 887.2));
        t.touch(1, TouchPhase::Ended, v(467.4, 877.3));
        assert_eq!(t.points(), vec![v(314.2, 887.2), v(467.4, 877.3)]);
        after(&mut t, 151.0);
        t.touch(0, TouchPhase::Started, v(459.8, 844.0));
        assert_eq!(t.points(), vec![v(314.2, 887.2), v(459.8, 844.0)]);
        after(&mut t, 236.0);
        t.touch(1, TouchPhase::Started, v(278.2, 884.0));
        assert_eq!(t.points(), vec![v(278.2, 884.0), v(459.8, 844.0)]);
        let d = diary(&t);
        assert!(!d.iter().any(|l| l.contains("confirmed")), "{d:#?}");
        if std::env::var("SHOW_TOUCH_LOG").is_ok() {
            for l in t.diary.lines() {
                println!("{l}");
            }
        }
        assert_eq!(d[d.len() - 3..], [
            "lift #1 (467.4,877.3) slot 1 lingers 300 ms (other thumb down) | 0=#0 (314.2,887.2) lifted 1=#1 (467.4,877.3) lifted",
            "re-grip #0 (459.8,844.0) takes slot 1 from lifted #1 after 151 ms, 34.2 pt | 0=#0 (314.2,887.2) lifted 1=#0 (459.8,844.0)",
            "re-grip #1 (278.2,884.0) takes slot 0 from lifted #0 after 236 ms, 36.1 pt | 0=#1 (278.2,884.0) 1=#0 (459.8,844.0)",
        ], "{d:#?}");
    }

    #[test]
    fn a_real_lift_holds_two_points_for_the_grace_then_one_and_says_it_was_confirmed() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        after(&mut t, 299.0);
        assert_eq!(t.points().len(), 2);
        after(&mut t, 310.0);
        assert_eq!(t.points(), vec![v(100.0, 800.0)], "expiry needs no further touch");
        assert_eq!(t.count(), 1);
        let d = diary(&t);
        assert_eq!(d.last().unwrap(), "lift of slot 1 confirmed after 300 ms | 0=#0 (100.0,800.0) 1=-");
        assert_eq!(d.iter().filter(|l| l.contains("confirmed")).count(), 1);
    }

    #[test]
    fn events_of_a_lifted_touchs_old_id_do_not_touch_its_lingering_slot() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        after(&mut t, 10.0);
        t.touch(1, TouchPhase::Moved, v(340.0, 810.0));
        t.touch(1, TouchPhase::Cancelled, v(340.0, 810.0));
        t.touch(1, TouchPhase::Ended, v(340.0, 810.0));
        assert_eq!(t.points(), vec![v(100.0, 800.0), v(330.0, 800.0)]);
    }

    #[test]
    fn a_far_press_frees_the_lingering_slot_and_is_placed_after_one_empty_points_call() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        after(&mut t, 100.0);
        t.touch(5, TouchPhase::Started, v(330.0, 600.0)); // 200 pt away
        t.touch(5, TouchPhase::Moved, v(331.0, 601.0));
        assert_eq!(t.points(), vec![v(100.0, 800.0)], "one frame with the thumb lifted");
        assert_eq!(t.points(), vec![v(100.0, 800.0), v(331.0, 601.0)], "then the press, where it has moved to");
        assert_eq!(t.points().len(), 2);
        let d = diary(&t);
        assert!(d.iter().any(|l| l.starts_with("press #5 (330.0,600.0) 200.0 pt from lifted slot 1: slot 1 freed now, press placed next frame | 0=#0 (100.0,800.0) 1=-")), "{d:#?}");
        assert!(t.take_taps().iter().all(|tap| tap.pos != v(331.0, 601.0)));
    }

    #[test]
    fn a_far_press_with_a_free_slot_just_takes_it() {
        let mut t = phone();
        t.diary.pin_time(10.0);
        t.touch(0, TouchPhase::Started, v(100.0, 800.0));
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0)); // lingers
        t.touch(0, TouchPhase::Cancelled, v(100.0, 800.0)); // frees slot 0
        t.touch(5, TouchPhase::Started, v(200.0, 500.0));
        assert_eq!(t.points(), vec![v(200.0, 500.0), v(330.0, 800.0)]);
    }

    #[test]
    fn cancel_frees_at_once_even_with_the_other_thumb_down() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Cancelled, v(330.0, 800.0));
        assert_eq!(t.points(), vec![v(100.0, 800.0)]);
    }

    #[test]
    fn a_single_finger_still_frees_and_taps_at_once() {
        let mut t = phone();
        t.diary.pin_time(10.0);
        t.touch(0, TouchPhase::Started, v(200.0, 300.0));
        t.touch(0, TouchPhase::Ended, v(201.0, 300.0));
        assert_eq!(t.points(), vec![]);
        assert_eq!(t.take_taps(), vec![Tap { pos: v(201.0, 300.0) }]);
        assert!(diary(&t).last().unwrap().starts_with("lift #0 (201.0,300.0) frees slot 0, a tap"));
    }

    #[test]
    fn a_tap_by_a_lingering_thumb_is_decided_at_the_lift() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(331.0, 800.0));
        assert_eq!(t.take_taps(), vec![Tap { pos: v(331.0, 800.0) }]);
        after(&mut t, 400.0);
        t.points();
        assert!(t.take_taps().is_empty(), "confirming the lift taps nothing more");
    }

    #[test]
    fn clear_drops_lingering_slots_and_a_waiting_press() {
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        t.clear_because("focus lost");
        assert_eq!(t.points(), vec![]);
        assert!(diary(&t).last().unwrap().starts_with("clear (focus lost), was 0=#0 (100.0,800.0) 1=#1 (330.0,800.0) lifted | 0=- 1=-"));
        let mut t = two_thumbs(v(100.0, 800.0), v(330.0, 800.0));
        t.touch(1, TouchPhase::Ended, v(330.0, 800.0));
        t.touch(5, TouchPhase::Started, v(330.0, 500.0));
        t.clear();
        assert_eq!(t.points(), vec![]);
        assert_eq!(t.points(), vec![], "the waiting press is gone");
    }

    /// Three fast dropouts on thumb 1, the clock ending at 10.2 s.
    fn flaky(t: &mut Thumbs) {
        for k in 0..3 {
            let at = 10.0 + 0.05 * k as f64;
            t.diary.pin_time(at);
            t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
            t.diary.pin_time(at + 0.02);
            t.touch(1, TouchPhase::Started, v(100.0, 900.0));
        }
        t.diary.pin_time(10.2);
    }

    #[test]
    fn a_clean_screen_keeps_the_standard_grace_and_radius() {
        let mut t = two_thumbs(v(400.0, 900.0), v(100.0, 900.0));
        t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
        after(&mut t, 400.0);
        assert_eq!(t.points().len(), 1, "300 ms is up");
    }

    #[test]
    fn three_fast_dropouts_widen_the_grace_to_half_a_second() {
        let mut t = two_thumbs(v(400.0, 900.0), v(100.0, 900.0));
        flaky(&mut t);
        assert!(diary(&t).iter().any(|l| l.starts_with("flaky screen after 3 dropouts")), "{:#?}", diary(&t));
        t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
        t.diary.pin_time(10.2 + 0.45);
        assert_eq!(t.points().len(), 2, "still lingering at 450 ms");
        t.diary.pin_time(10.2 + 0.55);
        assert_eq!(t.points().len(), 1, "gone by 550 ms");
        assert!(diary(&t).iter().any(|l| l.starts_with("lift of slot 1 confirmed after 500 ms")), "{:#?}", diary(&t));
    }

    #[test]
    fn a_flaky_screen_takes_a_press_100_pt_away_as_the_same_thumb() {
        let mut t = two_thumbs(v(400.0, 900.0), v(100.0, 900.0));
        flaky(&mut t);
        t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
        t.diary.pin_time(10.2 + 0.4);
        t.touch(1, TouchPhase::Started, v(200.0, 900.0));
        assert_eq!(t.points(), vec![v(400.0, 900.0), v(200.0, 900.0)], "re-gripped, band kept");
        assert!(!diary(&t).iter().any(|l| l.contains("freed now")), "{:#?}", diary(&t));
    }

    #[test]
    fn slow_re_grips_never_mark_a_screen_flaky() {
        let mut t = two_thumbs(v(400.0, 900.0), v(100.0, 900.0));
        for k in 0..4 {
            let at = 10.0 + 0.3 * k as f64;
            t.diary.pin_time(at);
            t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
            t.diary.pin_time(at + 0.15);
            t.touch(1, TouchPhase::Started, v(100.0, 900.0));
        }
        assert!(!diary(&t).iter().any(|l| l.starts_with("flaky")), "{:#?}", diary(&t));
        t.touch(1, TouchPhase::Ended, v(100.0, 900.0));
        t.diary.pin_time(10.0 + 1.2 + 0.4);
        assert_eq!(t.points().len(), 1, "standard 300 ms grace");
    }

    #[test]
    fn a_lingering_slot_is_not_swapped_as_a_palm() {
        let mut t = phone();
        t.diary.pin_time(10.0);
        t.touch(0, TouchPhase::Started, v(12.0, 890.0)); // palm-like, left corner
        t.touch(1, TouchPhase::Started, v(330.0, 800.0));
        t.touch(0, TouchPhase::Ended, v(12.0, 890.0));
        t.touch(2, TouchPhase::Started, v(110.0, 790.0)); // 100 pt from the lingering corner contact
        assert_eq!(t.points(), vec![v(330.0, 800.0)], "slot 0 was freed as a real lift, not swapped");
        assert_eq!(t.points(), vec![v(110.0, 790.0), v(330.0, 800.0)]);
    }
}
