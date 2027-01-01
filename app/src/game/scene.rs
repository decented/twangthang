//! The in-game scene: draws a [`FieldView`] in the neon-space style and owns
//! the juice (trails, particles, shake, flash, slow-mo, sink spirals, shield
//! cracks), driven by session events. Sound and haptics are triggered here so
//! every event maps to its feedback in one place.

use super::fx::{Fade, Shake, SlowMo};
use super::rocks;
use super::view::{FieldView, ViewBand};
use crate::audio::{Audio, Sfx};
use crate::haptics::{Haptics, Pulse};
use crate::platform::Viewport;
use crate::render::color::{self, Rgba, Style, StyleColors};
use crate::render::particles::{Burst, Particle, Particles};
use crate::render::Canvas;
use crate::util::{ease_out_cubic, smooth, Rng};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use twang_core::{is_hole_id, BallId, BandState, Exit, FieldEvent, Hole, SnapReason, Slot, Vec2, Well};
use twang_session::SessionEvent;

/// How big a well or the dimension hole is drawn, 0..=1: it grows in and shrinks
/// out with its `fade` (`Well::fade`, `Hole::fade`), easing so it pops open rather
/// than creeping.
pub fn obstacle_scale(fade: f32) -> f32 {
    smooth_open(fade)
}

/// The hole's two colours: violet and teal (the portal swirls between them).
pub fn hole_violet() -> Rgba {
    Rgba::hex(0xa855f7)
}
pub fn hole_teal() -> Rgba {
    Rgba::hex(0x2dd4bf)
}
/// The gravity wells' tint (the old planets' violet-blue).
pub fn well_tint() -> Rgba {
    Rgba::hex(0x8b7bff)
}

fn smooth_open(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// How long the "why it snapped" label stays up, seconds.
pub const NOTICE_SECS: f32 = 0.8;

/// The short label shown by the band for a moment after it snaps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BandNotice {
    pub text: &'static str,
    /// Field position (just above the band, drifting up).
    pub pos: Vec2,
    /// 0..1, fading out at the end.
    pub alpha: f32,
    /// Seconds since the snap.
    pub age: f32,
}

/// The label text for a snap cause.
pub fn snap_label(reason: SnapReason) -> &'static str {
    match reason {
        SnapReason::Rate => "Too fast",
        SnapReason::Held => "Held too long",
        SnapReason::Stretched => "Overstretched",
    }
}

/// The scene being shown publishes its label here each frame, so the text pass
/// (egui, a separate pass from the canvas) can draw it without the scene being
/// threaded through: see `ui::hud::band_notices`.
static SHOWING: Mutex<Option<BandNotice>> = Mutex::new(None);

fn publish_notice(n: Option<BandNotice>) {
    if let Ok(mut g) = SHOWING.lock() {
        *g = n;
    }
}

/// The snap label to draw now, if any.
pub fn current_notice() -> Option<BandNotice> {
    SHOWING.lock().ok().and_then(|g| *g)
}

/// Trail length in samples.
pub const TRAIL: usize = 12;

/// What a roster's colour entry can be: a [`Style`], or (older callers) a palette index.
pub trait RosterColour: Copy + std::fmt::Debug {
    fn style(self) -> Style;
}

impl RosterColour for Style {
    fn style(self) -> Style {
        self
    }
}

impl RosterColour for u8 {
    fn style(self) -> Style {
        Style::palette(self)
    }
}

/// Names and looks by slot. `C` is a [`Style`] (the usual, [`StyledRoster`]) or, for the
/// Climb challenge screen that still builds one from palette indices, a `u8`.
#[derive(Clone, Debug)]
pub struct Roster<C = u8> {
    pub players: Vec<(Slot, String, C)>,
}

impl<C> Default for Roster<C> {
    fn default() -> Self {
        Roster { players: Vec::new() }
    }
}

/// A roster of styles.
pub type StyledRoster = Roster<Style>;

/// Who is who, as the scene, the HUD and the results screen read it.
pub trait Looks {
    /// The slot's style (a palette colour for a slot the roster does not know).
    fn style(&self, slot: Slot) -> Style;
    fn name(&self, slot: Slot) -> &str;
    /// The slot's single colour (the A-B midpoint), for anything that can show only one.
    fn rgba(&self, slot: Slot) -> Rgba {
        self.style(slot).mid_rgba()
    }
}

impl<C: RosterColour> Looks for Roster<C> {
    fn style(&self, slot: Slot) -> Style {
        self.players.iter().find(|p| p.0 == slot).map(|p| p.2.style()).unwrap_or_else(|| Style::palette(slot))
    }
    fn name(&self, slot: Slot) -> &str {
        self.players.iter().find(|p| p.0 == slot).map(|p| p.1.as_str()).unwrap_or("?")
    }
}

impl<C: RosterColour> Roster<C> {
    pub fn style(&self, slot: Slot) -> Style {
        Looks::style(self, slot)
    }
    pub fn name(&self, slot: Slot) -> &str {
        Looks::name(self, slot)
    }
    pub fn rgba(&self, slot: Slot) -> Rgba {
        Looks::rgba(self, slot)
    }
}

struct Trail {
    pts: VecDeque<Vec2>,
    power: bool,
    /// The last hitter's colour: the A-B midpoint (the trail, the glow, the particles).
    tint: Rgba,
    /// The last hitter's two ends, when its style has two colours (the ball is drawn half and half).
    ends: Option<(Rgba, Rgba)>,
}

struct Sink {
    from: Vec2,
    to: Vec2,
    color: Rgba,
    t: f32,
}

/// An inward collapse (two balls fusing): a ring shrinking onto `pos`.
struct Implosion {
    pos: Vec2,
    color: Rgba,
    fade: Fade,
}

struct Pop {
    pos: Vec2,
    color: Rgba,
    fade: Fade,
    size: f32,
}

/// Maps field → screen points with the current shake/kick offset.
pub struct Fp<'a> {
    pub vp: &'a Viewport,
    pub off: Vec2,
}

impl Fp<'_> {
    pub fn p(&self, f: Vec2) -> Vec2 {
        self.vp.to_screen(f) + self.off
    }
    pub fn s(&self, units: f32) -> f32 {
        units * self.vp.scale()
    }
}

pub struct GameScene {
    /// Effect time (slowed during slow-mo).
    pub time: f32,
    particles: Particles,
    trails: HashMap<BallId, Trail>,
    sinks: Vec<Sink>,
    pops: Vec<Pop>,
    implosions: Vec<Implosion>,
    pub shake: Shake,
    kick: Vec2,
    kick_v: Vec2,
    pub flash: Fade,
    flash_color: [f32; 3],
    pub slowmo: SlowMo,
    crack: Fade,
    crack_x: f32,
    /// Starts when a life is lost (the HUD shatters an orb).
    pub life_lost: Fade,
    near: f32,
    /// The snap label: cause, field position, seconds since the snap.
    notice: Option<(SnapReason, Vec2, f32)>,
    /// Hold charge last frame (the full-charge pop fires when it reaches 1).
    prev_hold: f32,
    /// When the last shot was heard and felt: balls fired together are one shot.
    shot_at: Option<f32>,
    last_band: Vec<Vec2>,
    last_tension: f32,
    rng: Rng,
    portal_pulse: Fade,
    /// The hole window last seen (a new one means the hole is opening).
    seen_hole: Option<u32>,
    hole_opened: bool,
    /// Fastest ball speed / max (for the starfield).
    pub speed01: f32,
    /// The Arcade's Fog: `(clear, opaque)` heights between which balls fade out; `None`
    /// draws every ball whole.
    pub ball_fog: Option<(f32, f32)>,
    /// Climb: the sector's accent, for static bumpers and target rings (0xRRGGBB).
    accent: u32,
    /// Target rings hit lately: (id, seconds since).
    ring_hits: Vec<(u8, f32)>,
    /// Rocks a ball has just hit: which, and how long ago (seconds).
    rock_hits: Vec<(u8, f32)>,
    /// The rocks whose pieces are flying.
    breaks: rocks::Breaks,
}

/// The middle of the held balls and how far the outermost is from it (0 with one ball).
fn held_group(v: &FieldView) -> Option<(Vec2, f32)> {
    let held = || v.balls.iter().filter(|b| b.held).map(|b| b.pos);
    let n = held().count();
    let mid = match n {
        0 => return None,
        1 => held().next()?,
        _ => held().sum::<Vec2>() / n as f32,
    };
    Some((mid, held().map(|p| p.distance(mid)).fold(0.0, f32::max)))
}

impl GameScene {
    pub fn new(seed: u64) -> GameScene {
        publish_notice(None);
        GameScene {
            time: 0.0,
            particles: Particles::new(seed ^ 0x51),
            trails: HashMap::new(),
            sinks: Vec::new(),
            pops: Vec::new(),
            implosions: Vec::new(),
            shake: Shake::default(),
            kick: Vec2::ZERO,
            kick_v: Vec2::ZERO,
            flash: Fade::default(),
            flash_color: [1.0, 0.1, 0.15],
            slowmo: SlowMo::default(),
            crack: Fade::default(),
            crack_x: 0.5,
            life_lost: Fade::default(),
            near: 0.0,
            notice: None,
            prev_hold: 0.0,
            shot_at: None,
            last_band: Vec::new(),
            last_tension: 0.0,
            rng: Rng::new(seed ^ 0xFEED),
            portal_pulse: Fade::default(),
            ball_fog: None,
            seen_hole: None,
            hole_opened: false,
            speed01: 0.0,
            accent: 0x22d3ee,
            ring_hits: Vec::new(),
            rock_hits: Vec::new(),
            breaks: rocks::Breaks::default(),
        }
    }

    /// Additive screen flash for the renderer (linear rgb + strength).
    pub fn flash_params(&self) -> [f32; 4] {
        let v = self.flash.value();
        let [r, g, b] = self.flash_color;
        [r, g, b, v * v * 0.07]
    }

    pub fn particle_count(&self) -> usize {
        self.particles.len()
    }

    /// The sector accent that target rings are drawn in.
    pub fn set_accent(&mut self, hex: u32) {
        self.accent = hex;
    }

    /// React to a session event: particles, shake, sound, haptics.
    pub fn on_event(&mut self, ev: &SessionEvent, view: Option<&FieldView>, roster: &dyn Looks, audio: &Audio, haptics: &mut dyn Haptics) {
        let my = view.map(|v| roster.rgba(v.owner)).unwrap_or(Rgba::WHITE);
        match ev {
            SessionEvent::Field(fe) => self.on_field(fe, view, roster, my, audio, haptics),
            SessionEvent::BallArrived { ball } => {
                let from_hole = is_hole_id(*ball);
                if let Some(b) = view.and_then(|v| v.balls.iter().find(|b| b.id == *ball)) {
                    let c = b.last_hitter.map(|s| roster.rgba(s)).unwrap_or(Rgba::rgb(0.8, 0.85, 1.0));
                    if from_hole {
                        // A copy coming out of the dimension hole: a burst all round the
                        // hole, violet and teal, and a ring flaring outwards.
                        self.pops.push(Pop { pos: b.pos, color: hole_teal().whiten(0.3), fade: fade(0.5), size: 0.16 });
                        self.pops.push(Pop { pos: b.pos, color: hole_violet().whiten(0.3), fade: fade(0.32), size: 0.09 });
                        self.particles.burst(b.pos, &Burst { count: 36, speed: (0.25, 1.1), color: hole_teal().whiten(0.3).intensity(2.6), life: (0.2, 0.6), ..Burst::default() });
                        self.particles.burst(b.pos, &Burst { count: 22, speed: (0.15, 0.8), color: hole_violet().whiten(0.3).intensity(2.6), life: (0.2, 0.55), ..Burst::default() });
                    } else {
                        self.pops.push(Pop { pos: b.pos, color: c, fade: fade(0.45), size: 0.09 });
                        self.particles.burst(
                            b.pos,
                            &Burst { count: 18, speed: (0.15, 0.6), dir: Some((Vec2::new(0.0, -1.0), 1.2)), color: c.intensity(2.0), ..Burst::default() },
                        );
                    }
                }
                if !from_hole {
                    self.portal_pulse.start(0.5);
                }
                // Both ways in are a rising chirp.
                audio.play(Sfx::Chirp);
            }
            SessionEvent::LifeLost { .. } => self.life_lost.start(0.7),
            SessionEvent::BumperPlaced { .. } => audio.play(Sfx::UiTick),
            _ => {}
        }
    }

    fn on_field(&mut self, fe: &FieldEvent, view: Option<&FieldView>, roster: &dyn Looks, my: Rgba, audio: &Audio, haptics: &mut dyn Haptics) {
        let band = view.and_then(|v| v.band.as_ref());
        let tension = band.map(|b| b.tension).unwrap_or(self.last_tension);
        match fe {
            FieldEvent::BandBounce { speed, pos, .. } => {
                audio.play(Sfx::Twang(tension));
                let n = (10.0 + speed * 10.0) as usize;
                self.particles.burst(
                    *pos,
                    &Burst { count: n, speed: (0.3, 0.9 + speed * 0.4), dir: Some((Vec2::Y, 1.1)), color: my.whiten(0.3).intensity(2.5), ..Burst::default() },
                );
                self.pops.push(Pop { pos: *pos, color: my, fade: fade(0.25), size: 0.06 });
                self.kick_v += Vec2::new(0.0, 40.0 * (speed / 2.6).min(1.0));
            }
            FieldEvent::Caught { id, pos, .. } => {
                if view.is_some_and(|v| v.balls.iter().any(|b| b.held && b.id != *id)) {
                    // It joins the balls already held: a ring where it landed.
                    self.pops.push(Pop { pos: *pos, color: my.whiten(0.4), fade: fade(0.35), size: 0.11 });
                }
                audio.play(Sfx::Twang(0.05));
                haptics.pulse(Pulse::Catch);
                if let Some(b) = band {
                    let mid = b.points.get(b.points.len() / 2).copied().unwrap_or((b.a + b.b) * 0.5);
                    self.particles.burst(mid, &Burst { count: 14, speed: (0.1, 0.4), color: my.intensity(2.0), streak: 0.0, ..Burst::default() });
                }
            }
            FieldEvent::Fired { power, speed, id, .. } => {
                let first = self.shot_at != Some(self.time);
                self.shot_at = Some(self.time);
                if first {
                    audio.play(Sfx::Fire { power: *power, tension: (speed / 3.2).clamp(0.2, 1.0) });
                    haptics.pulse(if *power { Pulse::PowerFire } else { Pulse::Fire });
                }
                let pos = view.and_then(|v| v.balls.iter().find(|b| b.id == *id)).map(|b| b.pos);
                if let Some(p) = pos {
                    let c = if *power { Rgba::hex(0xff8a3d) } else { my };
                    self.particles.burst(
                        p,
                        &Burst {
                            count: if *power { 46 } else { 22 },
                            speed: (0.4, 1.4 + speed * 0.3),
                            dir: Some((Vec2::new(0.0, -1.0), 0.9)),
                            color: c.whiten(0.25).intensity(2.6),
                            life: (0.2, 0.55),
                            ..Burst::default()
                        },
                    );
                    self.pops.push(Pop { pos: p, color: c, fade: fade(0.35), size: if *power { 0.16 } else { 0.1 } });
                }
                if *power && first {
                    // Slight camera kick.
                    self.kick_v += Vec2::new(0.0, 160.0);
                    self.shake.start(3.0, 0.12);
                }
            }
            // Every snap (widen rate, held too long, full stretch; with a ball or without) sends
            // `BandSnapped`; `Snapped` only follows when a ball was let go, so it adds nothing here.
            FieldEvent::BandSnapped { reason, .. } => {
                audio.play(Sfx::Snap);
                haptics.pulse(Pulse::Snap);
                self.shatter_band(my);
                self.shake.start(4.0, 0.16);
                let mid = self.last_band.get(self.last_band.len() / 2).copied().or_else(|| band.map(|b| (b.a + b.b) * 0.5)).unwrap_or(Vec2::new(0.5, 0.45));
                self.notice = Some((*reason, mid, 0.0));
            }
            FieldEvent::Snapped { .. } => {}
            FieldEvent::Faded { id } | FieldEvent::Dropped { id } => {
                if let Some(b) = view.and_then(|v| v.balls.iter().find(|b| b.id == *id)) {
                    self.particles.burst(b.pos, &Burst { count: 10, speed: (0.05, 0.25), color: my.intensity(1.2), streak: 0.0, ..Burst::default() });
                }
            }
            FieldEvent::NearSnap { level } => {
                self.near = self.near.max(*level);
            }
            FieldEvent::WallBounce { pos, .. } => {
                let dir = if pos.x < 0.5 { Vec2::X } else { -Vec2::X };
                self.particles.burst(*pos, &Burst { count: 6, speed: (0.1, 0.4), dir: Some((dir, 0.9)), color: Rgba::rgb(0.6, 0.7, 1.0).intensity(1.5), ..Burst::default() });
            }
            FieldEvent::BumperHit { by, id } => {
                audio.play(Sfx::Bumper);
                let c = roster.rgba(*by);
                if let Some(b) = view.and_then(|v| v.balls.iter().find(|b| b.id == *id)) {
                    self.particles.burst(b.pos, &Burst { count: 16, speed: (0.2, 0.8), color: c.intensity(2.2), ..Burst::default() });
                }
            }
            FieldEvent::BallExited { id, via, .. } => {
                let last = self.trails.get(id).and_then(|t| t.pts.back().copied());
                let tint = self.trails.get(id).map(|t| t.tint).unwrap_or(Rgba::WHITE);
                match via {
                    Exit::Dimension { .. } => {
                        // Down the hole: a descending whoosh, a spiral into the hole and an
                        // implosion flash at it.
                        audio.play(Sfx::Whoosh);
                        let hole = view.and_then(|v| v.hole);
                        if let Some(at) = hole.map(|h| h.pos).or(last) {
                            if let Some(from) = last {
                                self.sinks.push(Sink { from, to: at, color: hole_teal().whiten(0.5), t: 0.0 });
                            }
                            let hot = hole_violet().lerp(hole_teal(), 0.5).whiten(0.35);
                            self.implosions.push(Implosion { pos: at, color: hot, fade: fade(0.45) });
                            self.pops.push(Pop { pos: at, color: Rgba::WHITE, fade: fade(0.22), size: 0.07 });
                            for k in 0..20 {
                                let ang = k as f32 / 20.0 * std::f32::consts::TAU + self.rng.signed() * 0.2;
                                let from = at + Vec2::new(ang.cos(), ang.sin()) * self.rng.range(0.09, 0.14);
                                let life = 0.28;
                                self.particles.emit(Particle {
                                    pos: from,
                                    vel: (at - from) / life,
                                    life,
                                    max_life: life,
                                    size: 0.006,
                                    color: if k % 2 == 0 { hole_teal() } else { hole_violet() }.whiten(0.5).intensity(2.6),
                                    drag: 0.0,
                                    accel: Vec2::ZERO,
                                    streak: 0.04,
                                });
                            }
                        }
                        self.flash.start(0.18);
                        self.flash_color = [0.55, 0.4, 1.0];
                    }
                    Exit::Lane { slot, x, .. } => {
                        audio.play(Sfx::Whoosh);
                        let c = roster.rgba(*slot);
                        let p = Vec2::new(*x, 2.0);
                        self.particles.burst(p, &Burst { count: 24, speed: (0.2, 0.9), dir: Some((Vec2::Y, 0.8)), color: tint.lerp(c, 0.5).intensity(2.2), ..Burst::default() });
                        self.pops.push(Pop { pos: p, color: c, fade: fade(0.4), size: 0.12 });
                        self.portal_pulse.start(0.5);
                    }
                }
                self.trails.remove(id);
            }
            FieldEvent::GoalConceded { id, .. } => {
                audio.play(Sfx::Goal);
                haptics.pulse(Pulse::GoalConceded);
                let x = self.trails.get(id).and_then(|t| t.pts.back().map(|p| p.x)).unwrap_or(0.5);
                self.crack_x = x;
                self.crack.start(0.9);
                self.flash.start(0.45);
                self.flash_color = [1.0, 0.08, 0.12];
                // 8 px shake for 250 ms, 150 ms visual slow-mo.
                self.shake.start(8.0, 0.25);
                self.slowmo.start(0.15);
                let red = Rgba::hex(color::DANGER_HEX);
                self.particles.burst(
                    Vec2::new(x, 0.01),
                    &Burst { count: 60, speed: (0.3, 1.6), dir: Some((Vec2::Y, 1.3)), color: red.whiten(0.2).intensity(2.6), life: (0.3, 0.9), ..Burst::default() },
                );
                self.trails.remove(id);
            }
            FieldEvent::Split { pos, parent, child, family } => {
                log::info!("sim: split parent={parent} child={child:#x} family={family} at ({:.2},{:.2})", pos.x, pos.y);
                audio.play(Sfx::Split);
                haptics.pulse(Pulse::Split);
                let hot = electric().whiten(0.6);
                // Bright flash and a spark burst, sprayed mostly along the band.
                self.pops.push(Pop { pos: *pos, color: hot, fade: fade(0.38), size: 0.17 });
                self.pops.push(Pop { pos: *pos, color: my.whiten(0.4), fade: fade(0.22), size: 0.08 });
                self.particles.burst(*pos, &Burst { count: 44, speed: (0.4, 1.7), color: hot.intensity(2.8), life: (0.15, 0.5), ..Burst::default() });
                for dir in [Vec2::X, -Vec2::X] {
                    self.particles.burst(*pos, &Burst { count: 12, speed: (0.8, 2.0), dir: Some((dir, 0.35)), color: Rgba::WHITE.intensity(3.2), life: (0.1, 0.3), streak: 0.05, ..Burst::default() });
                }
                self.flash.start(0.14);
                self.flash_color = [0.55, 0.8, 1.0];
                self.shake.start(2.5, 0.1);
                self.kick_v += Vec2::new(0.0, 25.0);
            }
            FieldEvent::Fused { kept, gone, pos } => {
                log::info!("sim: fused kept={kept} gone={gone:#x} at ({:.2},{:.2})", pos.x, pos.y);
                audio.play(Sfx::Fuse);
                let c = electric().lerp(my, 0.35);
                self.implosions.push(Implosion { pos: *pos, color: c, fade: fade(0.3) });
                // Sparks start on a ring and rush inwards.
                for k in 0..16 {
                    let ang = k as f32 / 16.0 * std::f32::consts::TAU + self.rng.signed() * 0.2;
                    let from = *pos + Vec2::new(ang.cos(), ang.sin()) * self.rng.range(0.07, 0.11);
                    let life = 0.22;
                    self.particles.emit(Particle {
                        pos: from,
                        vel: (*pos - from) / life,
                        life,
                        max_life: life,
                        size: 0.006,
                        color: c.whiten(0.5).intensity(2.6),
                        drag: 0.0,
                        accel: Vec2::ZERO,
                        streak: 0.03,
                    });
                }
                self.pops.push(Pop { pos: *pos, color: c.whiten(0.5), fade: fade(0.2), size: 0.05 });
                self.trails.remove(gone);
            }
            FieldEvent::Overcharged { on } => {
                log::info!("sim: overcharge {}", if *on { "on" } else { "off" });
                if *on {
                    // Armed: a crackle of sparks flies off both band ends.
                    if let Some(b) = band {
                        for e in [b.a, b.b] {
                            self.pops.push(Pop { pos: e, color: electric().whiten(0.6), fade: fade(0.3), size: 0.07 });
                            self.particles.burst(e, &Burst { count: 14, speed: (0.3, 1.1), color: electric().whiten(0.5).intensity(2.8), life: (0.1, 0.35), ..Burst::default() });
                        }
                    }
                }
            }
            FieldEvent::WellBend { id } | FieldEvent::HoleBend { id } | FieldEvent::PlanetBend { id } => {
                // A soft shimmer on the ball as it falls into the pull.
                if let Some(b) = view.and_then(|v| v.balls.iter().find(|b| b.id == *id)) {
                    let c = if matches!(fe, FieldEvent::HoleBend { .. }) { hole_teal() } else { well_tint() };
                    self.particles.burst(b.pos, &Burst { count: 6, speed: (0.05, 0.3), color: c.whiten(0.3).intensity(1.8), streak: 0.0, ..Burst::default() });
                }
            }
            FieldEvent::BumperExpired { .. } => {}
            FieldEvent::StaticBumperHit { id, bumper } => {
                audio.play(Sfx::Bumper);
                self.rock_hits.retain(|h| h.0 != *bumper);
                self.rock_hits.push((*bumper, 0.0));
                let rock = view.and_then(|v| v.rocks.iter().find(|r| r.slot == *bumper as usize));
                if let (Some(b), Some((at, c))) = (view.and_then(|v| v.balls.iter().find(|b| b.id == *id)), rock.map(|r| (r.pos, r.tint()))) {
                    self.particles.burst(b.pos, &Burst { count: 16, speed: (0.2, 0.8), dir: Some(((b.pos - at).normalize_or_zero(), 1.2)), color: c.whiten(0.2).intensity(2.4), ..Burst::default() });
                }
            }
            // Arcade only; the Arcade run screen draws and sounds portals itself.
            FieldEvent::PortalSunk { .. } => {}
            FieldEvent::TargetHit { id, .. } => {
                audio.play(Sfx::Chirp);
                haptics.pulse(Pulse::Catch);
                self.ring_hits.retain(|h| h.0 != *id);
                self.ring_hits.push((*id, 0.0));
                if let Some((_, p, r)) = view.and_then(|v| v.rings.iter().find(|r| r.0 == *id)) {
                    self.particles.burst(*p, &Burst { count: 22, speed: (0.15, 0.6), color: Rgba::hex(self.accent).whiten(0.4).intensity(2.4), ..Burst::default() });
                    self.pops.push(Pop { pos: *p, color: Rgba::hex(self.accent).whiten(0.5), fade: fade(0.5), size: *r * 2.0 });
                }
            }
        }
    }

    fn shatter_band(&mut self, color: Rgba) {
        let pts = self.last_band.clone();
        for (i, p) in pts.iter().enumerate() {
            if i % 2 == 0 {
                continue;
            }
            self.particles.burst(
                *p,
                &Burst { count: 4, speed: (0.2, 1.0), life: (0.3, 0.8), color: color.lerp(Rgba::hex(color::DANGER_HEX), 0.5).intensity(2.5), accel: Vec2::new(0.0, -1.2), ..Burst::default() },
            );
        }
    }

    /// Advance effects by real `dt`; `view` is what is being shown.
    pub fn update(&mut self, dt: f32, view: Option<&FieldView>, roster: &dyn Looks) {
        self.slowmo.update(dt);
        let fdt = dt * self.slowmo.scale();
        self.time += fdt;
        self.shake.update(dt);
        self.flash.update(dt);
        self.crack.update(fdt);
        self.life_lost.update(dt);
        self.portal_pulse.update(fdt);
        for h in &mut self.ring_hits {
            h.1 += dt;
        }
        self.ring_hits.retain(|h| h.1 < 0.7);
        for h in &mut self.rock_hits {
            h.1 += fdt;
        }
        self.rock_hits.retain(|h| h.1 < rocks::FLARE_SECS);
        // Camera kick: damped spring back to 0.
        let k = 220.0;
        let c = 22.0;
        let h = dt.min(1.0 / 30.0);
        self.kick_v += (-self.kick * k - self.kick_v * c) * h;
        self.kick += self.kick_v * h;
        self.near *= 1.0 - smooth(6.0, dt);
        if let Some((_, _, age)) = self.notice.as_mut() {
            *age += dt;
        }
        if self.notice.is_some_and(|(_, _, age)| age >= NOTICE_SECS) {
            self.notice = None;
        }
        publish_notice(self.notice_now());

        for s in &mut self.sinks {
            s.t += fdt / 0.5;
        }
        self.sinks.retain(|s| s.t < 1.0);
        for p in &mut self.pops {
            p.fade.update(fdt);
        }
        self.pops.retain(|p| p.fade.active());
        for i in &mut self.implosions {
            i.fade.update(fdt);
        }
        self.implosions.retain(|i| i.fade.active());

        if let Some(v) = view {
            if let Some(h) = &v.hole {
                if self.seen_hole != Some(h.window) {
                    self.seen_hole = Some(h.window);
                    self.hole_opened = true;
                }
            }
            let my = roster.rgba(v.owner);
            // Trails.
            let mut fastest: f32 = 0.0;
            for b in &v.balls {
                fastest = fastest.max(b.vel.length());
                let look = b.last_hitter.map(|s| roster.style(s));
                let tint = look.map(|l| l.mid_rgba()).unwrap_or(Rgba::rgb(0.75, 0.8, 1.0));
                let ends = look.filter(|l| !l.is_solid()).map(|l| (l.a_rgba(), l.b_rgba()));
                let t = self.trails.entry(b.id).or_insert_with(|| Trail { pts: VecDeque::with_capacity(TRAIL), power: b.power, tint, ends });
                t.power = b.power;
                t.tint = tint;
                t.ends = ends;
                if t.pts.back().is_none_or(|q| (*q - b.pos).length() > 0.002) {
                    if t.pts.len() == TRAIL {
                        t.pts.pop_front();
                    }
                    t.pts.push_back(b.pos);
                }
                if b.power && !b.held {
                    // Flame trail.
                    for _ in 0..2 {
                        let jitter = Vec2::new(self.rng.signed(), self.rng.signed()) * 0.01;
                        let life = self.rng.range(0.15, 0.35);
                        let heat = self.rng.f32();
                        self.particles.emit(Particle {
                            pos: b.pos + jitter,
                            vel: -b.vel * 0.15 + Vec2::new(self.rng.signed(), self.rng.signed()) * 0.08,
                            life,
                            max_life: life,
                            size: self.rng.range(0.008, 0.016),
                            color: Rgba::hex(0xff5a1f).lerp(Rgba::hex(0xffd23f), heat).intensity(2.4),
                            drag: 3.0,
                            accel: Vec2::ZERO,
                            streak: 0.0,
                        });
                    }
                }
            }
            self.trails.retain(|id, _| v.balls.iter().any(|b| b.id == *id));
            self.speed01 = (fastest / 2.6).clamp(0.0, 1.0);

            if v.band.is_none() {
                self.prev_hold = 0.0;
            }
            if let Some(band) = &v.band {
                if !band.points.is_empty() {
                    self.last_band = band.points.clone();
                }
                self.last_tension = band.tension;
                self.near = self.near.max(band.near_snap);
                // Charge particles flowing into a caught ball: more of them, and faster, as
                // the hold charge builds.
                let hold = if band.state == BandState::Holding { band.hold_charge.clamp(0.0, 1.0) } else { 0.0 };
                if band.state == BandState::Holding {
                    let held: Vec<&super::view::ViewBall> = v.balls.iter().filter(|b| b.held).collect();
                    if let Some((mid, reach)) = held_group(v) {
                        let speed = 1.0 + 1.6 * hold;
                        for i in 0..(3 + (hold * 4.0) as usize).max(held.len()) {
                            let ball = held[i % held.len()];
                            let from = if self.rng.f32() < 0.5 { band.a } else { band.b };
                            let s = self.rng.f32();
                            let start = from.lerp(ball.pos, s * 0.4);
                            let vel = (ball.pos - start) * self.rng.range(2.2, 3.5) * speed;
                            let life = 0.3 / speed;
                            self.particles.emit(Particle {
                                pos: start,
                                vel,
                                life,
                                max_life: life,
                                size: 0.006 + 0.002 * hold,
                                color: my.whiten(0.35 + 0.5 * hold).intensity(2.2 + 1.2 * hold),
                                drag: 0.5,
                                accel: Vec2::ZERO,
                                streak: 0.02 + 0.02 * hold,
                            });
                        }
                        // Full charge: a ring pops off the ball and sparks fly out.
                        if hold >= 0.999 && self.prev_hold < 0.999 {
                            self.pops.push(Pop { pos: mid, color: Rgba::WHITE, fade: fade(0.4), size: 0.14 + reach });
                            self.particles.burst(mid, &Burst { count: 18, speed: (0.2, 0.7), color: my.whiten(0.7).intensity(3.0), life: (0.15, 0.4), ..Burst::default() });
                        }
                        // The charge dropped because another ball joined: the lost part flies off.
                        if hold < self.prev_hold - 0.02 {
                            let count = 8 + (40.0 * (self.prev_hold - hold)) as usize;
                            self.particles.burst(mid, &Burst { count, speed: (0.25, 0.8), color: my.whiten(0.6).intensity(2.6), life: (0.15, 0.4), ..Burst::default() });
                        }
                    }
                }
                self.prev_hold = hold;
                // Overcharge: electric sparks along the band, denser as it charges.
                let over = band.state == BandState::Overcharged;
                let charge = if over { 1.0 } else { band.charge.clamp(0.0, 1.0) };
                if charge > 0.05 && band.points.len() > 1 {
                    let n = if over { 3 } else { (charge * charge * 2.0 + self.rng.f32()) as usize };
                    for _ in 0..n {
                        let i = (self.rng.f32() * band.points.len() as f32) as usize % band.points.len();
                        let life = self.rng.range(0.1, 0.28);
                        self.particles.emit(Particle {
                            pos: band.points[i],
                            vel: Vec2::new(self.rng.signed() * 0.5, self.rng.signed() * 0.5 + 0.1),
                            life,
                            max_life: life,
                            size: 0.006,
                            color: electric().whiten(0.5 + 0.4 * charge).intensity(1.6 + 1.8 * charge),
                            drag: 3.0,
                            accel: Vec2::ZERO,
                            streak: 0.035,
                        });
                    }
                }
                // Near-snap: red sparks along the band.
                if self.near > 0.05 && !band.points.is_empty() {
                    let n = (self.near * 12.0).ceil() as usize;
                    for _ in 0..n {
                        let i = (self.rng.f32() * band.points.len() as f32) as usize % band.points.len();
                        let life = self.rng.range(0.12, 0.3);
                        self.particles.emit(Particle {
                            pos: band.points[i],
                            vel: Vec2::new(self.rng.signed() * 0.6, self.rng.range(0.1, 0.9)),
                            life,
                            max_life: life,
                            size: 0.007,
                            color: Rgba::hex(0xff3b30).lerp(Rgba::hex(0xffb020), self.rng.f32() * 0.5).intensity(3.0),
                            drag: 2.0,
                            accel: Vec2::new(0.0, -2.0),
                            streak: 0.03,
                        });
                    }
                }
            }
        }
        self.particles.update(fdt);
    }

    /// The snap label to show now: the cause's short text, just above where the band
    /// was, drifting up and fading out over [`NOTICE_SECS`].
    pub fn notice_now(&self) -> Option<BandNotice> {
        let (reason, at, age) = self.notice?;
        let left = (NOTICE_SECS - age).max(0.0);
        Some(BandNotice { text: snap_label(reason), pos: at + Vec2::new(0.0, 0.1 + 0.03 * (age / NOTICE_SECS)), alpha: (left / 0.3).min(1.0), age })
    }

    /// True once each time a dimension hole starts to open (take it to play the
    /// opening shimmer).
    pub fn take_hole_opened(&mut self) -> bool {
        std::mem::take(&mut self.hole_opened)
    }

    /// Current camera offset (shake + kick), in points.
    pub fn offset(&self) -> Vec2 {
        self.shake.offset() + self.kick
    }

    /// Draw the whole field. `thumbs` are the raw thumb points (field coords).
    pub fn draw(&mut self, canvas: &mut Canvas, vp: &Viewport, v: &FieldView, roster: &dyn Looks, thumbs: &[Vec2]) {
        let fp = Fp { vp, off: self.offset() };
        let my = roster.rgba(v.owner);
        self.draw_frame(canvas, &fp, v, my, roster);
        self.draw_wells(canvas, &fp, v);
        self.draw_hole(canvas, &fp, v);
        for pl in &v.layout.planets {
            let c = fp.p(pl.pos);
            canvas.ring(c, fp.s(pl.influence_radius), 1.0, Rgba::rgb(0.5, 0.55, 1.0).alpha(0.022), 1.0);
            canvas.glow(c, fp.s(pl.radius * 2.6), Rgba::hex(0x7c6cff).intensity(0.22));
            canvas.sphere(c, fp.s(pl.radius), Rgba::hex(0x8b7bff));
        }
        self.draw_fixtures(canvas, &fp, v);
        let start = canvas.len();
        for ((bm, &hp), &placement) in v.bumpers.iter().zip(&v.ghost_hp).zip(&v.ghost_placement) {
            let c = fp.p(bm.pos);
            let look = roster.style(bm.by);
            let life = (bm.ttl / 1.0).clamp(0.0, 1.0);
            // A two-colour player's rock runs A on the left to B on the right, like their band.
            rocks::draw_body(canvas, c, fp.s(v.ghost_radius), rocks::ghost_look(placement), look.a_rgba(), look.b_rgba(), self.time, 0.0, life, hp);
        }
        rocks::draw_effects(canvas, v, |p| fp.p(p), fp.s(1.0), 1.0);
        rocks::draw_pieces(canvas, v, &mut self.breaks, self.time, |p| fp.p(p), fp.s(1.0), roster);
        canvas.clip_since(start, vp.field.min + fp.off, vp.field.max + fp.off);
        self.draw_incoming(canvas, &fp, v, roster);
        // Sink spirals.
        for s in &self.sinks {
            let e = ease_out_cubic(s.t);
            let ang = s.t * 9.0;
            let rad = (1.0 - e) * 0.06;
            let p = s.from.lerp(s.to, e) + Vec2::new(ang.cos(), ang.sin()) * rad;
            let r = fp.s(v.ball_radius) * (1.0 - s.t * 0.8);
            canvas.glow(fp.p(p), r * 3.0, s.color.intensity(1.2 * (1.0 - s.t)));
            canvas.circle_add(fp.p(p), r, s.color.whiten(0.6).intensity(2.0 * (1.0 - s.t)));
        }
        self.draw_balls(canvas, &fp, v);
        if let Some(b) = &v.band {
            self.draw_band(canvas, &fp, b, my, &roster.style(v.owner));
        }
        self.draw_thumbs(canvas, &fp, v, thumbs, my);
        for p in &self.pops {
            let t = p.fade.value();
            canvas.ring(fp.p(p.pos), fp.s(p.size) * (1.4 - t), 2.5 * t, p.color.intensity(2.0 * t), 1.0);
        }
        for i in &self.implosions {
            let t = i.fade.value();
            canvas.ring(fp.p(i.pos), fp.s(0.12) * t + fp.s(v.ball_radius) * 0.5, 2.5 * (1.2 - t), i.color.intensity(1.0 + 2.2 * (1.0 - t)), 1.0);
            canvas.glow(fp.p(i.pos), fp.s(0.1) * (1.0 - t * 0.5), i.color.intensity(0.9 * (1.0 - t)));
        }
        let scale = vp.scale();
        let off = fp.off;
        self.particles.draw(canvas, |q| vp.to_screen(q) + off, scale);
        self.draw_shield(canvas, &fp, my);
    }

    fn draw_frame(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView, my: Rgba, roster: &dyn Looks) {
        let tl = fp.p(Vec2::new(0.0, 2.0));
        let br = fp.p(Vec2::new(1.0, 0.0));
        let center = (tl + br) * 0.5;
        let half = (br - tl) * 0.5;
        // Glass panel to set the field off from the letterbox bars.
        canvas.round_rect(center, half, 6.0, Rgba([0.003, 0.004, 0.012, 0.3]));
        // Side walls.
        let wall = Rgba::rgb(0.45, 0.55, 1.0);
        for x in [0.0, 1.0] {
            let a = fp.p(Vec2::new(x, 0.0));
            let b = fp.p(Vec2::new(x, 2.0));
            canvas.glow_line(a, b, 7.0, wall.intensity(0.07));
            canvas.capsule(a, b, 0.9, wall.intensity(0.55), 1.0);
        }
        // Touch zone: a faint wash and a dashed upper edge.
        let tz = v.touch_zone;
        let zc = fp.p(Vec2::new(0.5, tz * 0.5));
        let zh = Vec2::new(fp.s(0.5), fp.s(tz * 0.5));
        canvas.soft_rect(zc, zh, 4.0, 20.0, my.intensity(0.025).alpha(1.0), 1.0);
        let dashes = 24;
        for i in 0..dashes {
            let x0 = (i as f32 + 0.25) / dashes as f32;
            let x1 = (i as f32 + 0.75) / dashes as f32;
            canvas.capsule(fp.p(Vec2::new(x0, tz)), fp.p(Vec2::new(x1, tz)), 0.7, my.intensity(0.22), 1.0);
        }
        // Top edge: a glowing lane per opponent (Duel: the whole edge is one lane),
        // or a plain wall when there is nobody to send to.
        let n = v.layout.lanes.len();
        if n == 0 {
            let a = fp.p(Vec2::new(0.0, 2.0));
            let b = fp.p(Vec2::new(1.0, 2.0));
            canvas.glow_line(a, b, 7.0, wall.intensity(0.08));
            canvas.capsule(a, b, 1.1, wall.intensity(0.6), 1.0);
        } else {
            let pulse = self.portal_pulse.value();
            let shimmer = 0.85 + 0.15 * (self.time * 3.0).sin();
            for (i, &slot) in v.layout.lanes.iter().enumerate() {
                let (lo, hi) = v.layout.lane_span(i, 1.0);
                let look = roster.style(slot);
                let col = look.mid_rgba();
                let (cx, w) = ((lo + hi) * 0.5, hi - lo);
                let strip_h = 0.045;
                // The strip: a soft slab hanging from the edge, brighter at the edge.
                canvas.soft_rect(fp.p(Vec2::new(cx, 2.0 - strip_h * 0.5)), Vec2::new(fp.s(w * 0.5 - 0.006), fp.s(strip_h * 0.5)), 3.0, 12.0, col.intensity((0.35 + 0.55 * pulse) * shimmer), 1.0);
                let (l, r) = (fp.p(Vec2::new(lo + 0.008, 2.0 - 0.004)), fp.p(Vec2::new(hi - 0.008, 2.0 - 0.004)));
                // The lane line runs from the slot's A colour on the left to its B colour on the right.
                const LANE_STEPS: usize = 8;
                for k in 0..LANE_STEPS {
                    let (t0, t1) = (k as f32 / LANE_STEPS as f32, (k + 1) as f32 / LANE_STEPS as f32);
                    let c = look.at((t0 + t1) * 0.5);
                    canvas.glow_line(l.lerp(r, t0), l.lerp(r, t1), 10.0 + 8.0 * pulse, c.intensity(0.22 + 0.35 * pulse));
                    canvas.polyline(&[l.lerp(r, t0), l.lerp(r, t1)], 1.5, c.whiten(0.25).intensity((1.7 + 1.6 * pulse) * shimmer), 1.0);
                }
                // A small arrow pointing out.
                let ay = 2.0 - 0.052;
                let tip = fp.p(Vec2::new(cx, ay + 0.014));
                for dx in [-0.016, 0.016] {
                    canvas.capsule(fp.p(Vec2::new(cx + dx, ay - 0.004)), tip, 1.3, col.whiten(0.4).intensity(2.0), 1.0);
                }
            }
            // Thin dividers between lanes.
            for i in 1..n {
                let x = i as f32 / n as f32;
                canvas.capsule(fp.p(Vec2::new(x, 2.0)), fp.p(Vec2::new(x, 1.85)), 0.7, Rgba::WHITE.intensity(0.35), 1.0);
            }
        }
    }

    /// The gravity wells showing now: the planet look (shaded sphere, rim light)
    /// with alpha and size following `fade`, inside a soft ring that grows with the
    /// pull and ripples inwards.
    /// A level's fixtures: its rocks (see [`rocks`]) and target rings (a dashed
    /// ring that flares when a ball goes through).
    fn draw_fixtures(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView) {
        let col = Rgba::hex(self.accent);
        let start = canvas.len();
        // Every tail goes under every rock.
        for r in &v.rocks {
            rocks::draw_tail(canvas, r, |p| fp.p(p), fp.s(1.0));
        }
        for r in &v.rocks {
            let flare = self
                .rock_hits
                .iter()
                .find(|h| h.0 as usize == r.slot)
                .map_or(0.0, |h| 1.0 - h.1 / rocks::FLARE_SECS);
            rocks::draw_body(
                canvas,
                fp.p(r.pos),
                fp.s(r.radius),
                r.look,
                r.tint(),
                r.tint(),
                self.time,
                flare,
                1.0,
                r.hp,
            );
        }
        canvas.clip_since(start, fp.vp.field.min + fp.off, fp.vp.field.max + fp.off);
        for (id, p, radius) in &v.rings {
            let c = fp.p(*p);
            let r = fp.s(*radius);
            let hit = self.ring_hits.iter().find(|h| h.0 == *id).map_or(0.0, |h| (1.0 - h.1 / 0.7).max(0.0));
            let pulse = 0.75 + 0.25 * (self.time * 4.0 + *id as f32).sin();
            canvas.glow(c, r * (1.8 + hit), col.intensity(0.25 + 0.7 * hit));
            canvas.ring(c, r, 2.2, col.whiten(0.3 + 0.4 * hit).intensity(1.4 * pulse + 1.6 * hit), 1.0);
            // A dashed inner ring turning slowly: a "target" reads differently from a bumper.
            for i in 0..8 {
                let a0 = self.time * 0.8 + i as f32 * std::f32::consts::TAU / 8.0;
                let a1 = a0 + 0.35;
                let pt = |a: f32| c + Vec2::new(a.cos(), -a.sin()) * (r * 0.62);
                canvas.capsule(pt(a0), pt(a1), 1.2, col.intensity(0.9 * pulse), 1.0);
            }
            canvas.circle_add(c, r * 0.12, Rgba::WHITE.intensity(1.5 + 2.0 * hit));
        }
    }

    fn draw_wells(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView) {
        let tint = well_tint();
        for w in &v.wells {
            self.draw_well(canvas, fp, w, tint);
        }
        for pl in &v.layout.planets {
            let c = fp.p(pl.pos);
            canvas.ring(c, fp.s(pl.influence_radius), 1.0, Rgba::rgb(0.5, 0.55, 1.0).alpha(0.022), 1.0);
            canvas.glow(c, fp.s(pl.radius * 2.6), tint.intensity(0.22));
            canvas.sphere(c, fp.s(pl.radius), tint);
        }
    }

    fn draw_well(&self, canvas: &mut Canvas, fp: &Fp, w: &Well, tint: Rgba) {
        let k = obstacle_scale(w.fade);
        if k <= 0.001 {
            return;
        }
        let c = fp.p(w.pos);
        let infl = fp.s(w.influence) * k;
        // The pull: a faint disc, its edge, and rings drifting inwards.
        canvas.soft_circle(c, infl * 0.92, infl * 0.5, tint.intensity(0.05 * k).alpha(1.0), 1.0);
        canvas.ring(c, infl, 1.0, Rgba::rgb(0.5, 0.55, 1.0).alpha(0.05 * k), 1.0);
        for i in 0..3 {
            let ph = (self.time * 0.45 + i as f32 / 3.0).fract();
            let edge = (ph * (1.0 - ph) * 4.0).clamp(0.0, 1.0);
            canvas.ring(c, infl * (1.0 - 0.8 * ph), 1.2, tint.whiten(0.2).intensity(0.7 * edge * k), 1.0);
        }
        canvas.glow(c, fp.s(w.radius * 2.6) * k, tint.intensity(0.22 * k));
        canvas.sphere(c, fp.s(w.radius) * k, tint.alpha(k));
    }

    /// The dimension hole: a ring swirling between violet and teal round a dark void
    /// with a starfield spiralling in it. Grows in and shrinks out with `fade`, and is
    /// dim while a ball is falling (it only takes balls going upfield). The same on
    /// every field.
    fn draw_hole(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView) {
        let Some(h) = &v.hole else { return };
        let dim = if v.any_falling() { 0.45 } else { 1.0 };
        draw_hole_at(canvas, fp, h, self.time, dim);
    }

    fn draw_incoming(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView, roster: &dyn Looks) {
        for w in &v.incoming {
            let col = if w.power { Rgba::hex(color::DANGER_HEX) } else { w.from.map(|s| roster.rgba(s)).unwrap_or(Rgba::rgb(0.8, 0.85, 1.0)) };
            let pulse = 0.55 + 0.45 * (self.time * 14.0).sin();
            // Along the ball's real heading, so the warning shows the angle it
            // comes in at, not just where.
            let d = {
                let v = Vec2::new(w.velocity.x, w.velocity.y);
                let n = v.length();
                if n > 1e-4 && v.y < 0.0 { v / n } else { Vec2::new(0.0, -1.0) }
            };
            let side = Vec2::new(-d.y, d.x);
            // A copy out of the dimension hole comes in at the hole, not the top edge.
            let entry = if w.hole_window.is_some() { Vec2::new(w.x, w.y) } else { Vec2::new(w.x, 2.0) };
            let top = fp.p(entry);
            // From the hole the line runs out past its rim, so it reads over the portal.
            let len = if w.hole_window.is_some() { 0.24 + 0.3 * w.progress } else { 0.12 + 0.35 * w.progress };
            let bottom = fp.p(entry + d * len);
            canvas.glow_line(top, bottom, fp.s(0.03), col.intensity(0.35 * pulse));
            canvas.capsule(top, bottom, 1.0, col.intensity(0.9 * pulse), 1.0);
            canvas.glow(top, fp.s(0.09), col.intensity(1.0 * pulse));
            // Chevrons marching in along the heading.
            for k in 0..2 {
                let lead = if w.hole_window.is_some() { 0.1 } else { 0.05 };
                let c = entry + d * (lead + k as f32 * 0.045 + ((self.time * 1.6).fract()) * 0.03);
                let tip = fp.p(c + d * 0.02);
                let l = fp.p(c - d * 0.01 - side * 0.03);
                let r = fp.p(c - d * 0.01 + side * 0.03);
                let a = (1.0 - k as f32 * 0.4) * pulse;
                canvas.capsule(l, tip, 1.8, col.intensity(2.0 * a), 1.0);
                canvas.capsule(r, tip, 1.8, col.intensity(2.0 * a), 1.0);
            }
        }
    }

    fn draw_balls(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView) {
        let r = fp.s(v.ball_radius);
        let charge = v.band.as_ref().filter(|b| b.state == BandState::Holding).map_or(0.0, |b| b.hold_charge.clamp(0.0, 1.0));
        // One shot, one ring: round the ball, or round all of them when several are held.
        let group = held_group(v).filter(|(_, reach)| charge > 0.02 && *reach > 0.0);
        let lone = group.is_none();
        // Balls side by side share one glow, or they would run together into a white blob.
        let share = 1.0 / v.balls.iter().filter(|b| b.held).count().max(1) as f32;
        for b in &v.balls {
            // The Arcade's Fog: a ball fades out as it rises into the fog (smoothstep from
            // the clear height to the opaque one) and is not drawn at all above it.
            let fog_k = self.ball_fog.map_or(1.0, |(clear, opaque)| {
                let u = ((b.pos.y - clear) / (opaque - clear).max(1e-4)).clamp(0.0, 1.0);
                1.0 - u * u * (3.0 - 2.0 * u)
            });
            if fog_k <= 0.0 {
                continue;
            }
            let start = canvas.len();
            let trail = self.trails.get(&b.id);
            let tint = trail.map(|t| t.tint).unwrap_or(Rgba::rgb(0.75, 0.8, 1.0));
            let t_ends = trail.and_then(|t| t.ends);
            if let Some(t) = trail {
                if !b.held && t.pts.len() > 1 {
                    let mut pts: Vec<Vec2> = t.pts.iter().map(|p| fp.p(*p)).collect();
                    *pts.last_mut().unwrap() = fp.p(b.pos);
                    let power = t.power;
                    let base = if power { Rgba::hex(0xff7a2a) } else { tint };
                    canvas.tapered(&pts, |s| r * (0.15 + 0.75 * s) * if power { 1.25 } else { 1.0 }, |s| base.intensity(0.15 + 1.4 * s * s).alpha(0.9), 1.0);
                }
            }
            let p = fp.p(b.pos);
            // A held ball glows brighter and whiter as the hold charge builds.
            let h = if b.held { charge } else { 0.0 };
            let hold = if b.held { 1.0 + (0.15 + 0.1 * h) * (self.time * (10.0 + 8.0 * h)).sin() } else { 1.0 };
            let share = if b.held { share } else { 1.0 };
            canvas.glow(p, r * (3.4 + 1.4 * h) * hold, tint.whiten(0.4 * h).intensity((0.55 + 0.55 * h) * share));
            match t_ends {
                // A two-colour hitter: half one colour, half the other, split along the direction
                // of travel (A on the left of travel), soft across the middle; the hot core stays.
                Some((ca, cb)) => {
                    let dir = ball_heading(fp, b, trail);
                    canvas.two_tone(p, r * 1.05, r * 0.25, dir, BALL_BLEND, ca.whiten(0.3 * h).intensity(0.7 + 0.4 * h), cb.whiten(0.3 * h).intensity(0.7 + 0.4 * h), 1.0);
                    // The body is laid over (not added) so the two colours stay saturated.
                    canvas.two_tone(p, r * 0.86, 0.0, dir, BALL_BLEND, ca.whiten(0.3 * h).intensity(1.0 + 0.3 * h), cb.whiten(0.3 * h).intensity(1.0 + 0.3 * h), 0.0);
                    canvas.circle_add(p, r * 0.2, Rgba::WHITE.lerp(tint, 0.3).intensity(1.2 + 1.2 * h));
                }
                _ => {
                    canvas.soft_circle(p, r * 1.05, r * 0.25, tint.whiten(0.3 * h).intensity(1.4 + 0.5 * h), 1.0);
                    canvas.circle_add(p, r * 0.82, tint.whiten(0.8 + 0.2 * h).intensity((3.2 + 1.2 * h) * (0.3 + 0.7 * share)));
                }
            }
            if h > 0.02 && lone {
                self.draw_charge_ring(canvas, p, r * 2.0, tint, h);
            }
            if b.power {
                canvas.ring(p, r * 1.35, 2.0, Rgba::hex(0xff8a3d).intensity(2.5), 1.0);
            }
            if fog_k < 1.0 {
                canvas.fade_since(start, fog_k);
            }
        }
        if let Some((mid, reach)) = group {
            let tint = v.balls.iter().find(|b| b.held).and_then(|b| self.trails.get(&b.id)).map_or(Rgba::WHITE, |t| t.tint);
            self.draw_charge_ring(canvas, fp.p(mid), fp.s(reach) + r * 1.5, tint, charge);
        }
    }

    /// The hold charge as a ring of radius `rr` round the held ball or balls: a faint track, an arc that sweeps
    /// round clockwise from the top as the charge builds, and, at full charge, a
    /// complete white-hot double ring pulsing with a bloom (unmistakable, even small).
    fn draw_charge_ring(&self, canvas: &mut Canvas, p: Vec2, rr: f32, tint: Rgba, h: f32) {
        let full = h >= 0.999;
        let n = 40;
        let ring_col = tint.whiten(0.45 + 0.4 * h);
        canvas.ring(p, rr, 1.2, ring_col.intensity(0.28), 1.0);
        let steps = ((n as f32 * h).ceil() as usize).max(2);
        let pts: Vec<Vec2> = (0..=steps)
            .map(|i| {
                let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * h * (i as f32 / steps as f32);
                p + Vec2::new(a.cos(), a.sin()) * rr
            })
            .collect();
        if full {
            let beat = 0.8 + 0.2 * (self.time * 16.0).sin();
            canvas.glow(p, rr * 2.0, Rgba::WHITE.lerp(tint, 0.3).intensity(0.7 * beat));
            canvas.ring(p, rr, 3.0, Rgba::WHITE.intensity(3.4 * beat), 1.0);
            canvas.ring(p, rr * 1.32, 1.6, ring_col.intensity(2.2 * beat), 1.0);
        } else {
            canvas.polyline(&pts, 3.0, ring_col.intensity(1.0 + 1.6 * h), 1.0);
            // The leading edge of the sweep.
            if let Some(tip) = pts.last() {
                canvas.circle_add(*tip, 2.8, Rgba::WHITE.intensity(2.0 + 2.0 * h));
            }
        }
    }

    fn draw_band(&mut self, canvas: &mut Canvas, fp: &Fp, b: &ViewBand, my: Rgba, look: &Style) {
        let near = self.near.max(b.near_snap).clamp(0.0, 1.0);
        let red = Rgba::hex(0xff2d3d);
        let over = b.state == BandState::Overcharged;
        // Overcharge progress: ramps while charging, 1 once overcharged.
        let charge = if over { 1.0 } else { b.charge.clamp(0.0, 1.0) };
        let live = matches!(b.state, BandState::Slack | BandState::Taut | BandState::Holding | BandState::Overcharged);
        // Hold charge: the U goes brighter and whiter as the ball charges (the warning red
        // still wins as the snap nears).
        let hc = if b.state == BandState::Holding { b.hold_charge.clamp(0.0, 1.0) } else { 0.0 };
        // The band effects (hold brightening, warning red, charge heat) laid over a colour.
        let shade = |c: Rgba| {
            let mut base = c.whiten(0.4 * hc).lerp(red, (near * 1.6).min(1.0));
            if charge > 0.0 {
                // Towards white-hot as the charge builds.
                base = base.lerp(electric(), (charge * 0.8).min(0.8)).whiten(if over { 0.55 } else { 0.4 * charge });
            }
            base
        };
        let base = shade(my);
        // The band's own colours run A at its left end to B at its right (by screen x).
        let (xa, xb) = (fp.p(b.a).x, fp.p(b.b).x);
        let (x_lo, x_hi) = (xa.min(xb), xa.max(xb));
        let along = |x: f32| ((x - x_lo) / (x_hi - x_lo).max(1.0)).clamp(0.0, 1.0);
        let graded = |m: Vec2| shade(look.at(along(m.x)));
        if live && b.points.len() > 1 {
            let slack = !matches!(b.state, BandState::Taut | BandState::Overcharged);
            // Jitter and shimmer; crackle grows with the charge.
            let crackle = if over { 0.011 } else { 0.007 * charge * charge };
            let mut pts: Vec<Vec2> = Vec::with_capacity(b.points.len());
            let n = b.points.len();
            for (i, p) in b.points.iter().enumerate() {
                let s = i as f32 / (n - 1) as f32;
                let env = (s * (1.0 - s) * 4.0).min(1.0);
                let shimmer = if slack { (self.time * 9.0 + s * 14.0).sin() * 0.0025 * env } else { 0.0 };
                let amp = 0.009 * near + crackle;
                let jit = if amp > 0.0005 { Vec2::new(self.rng.signed(), self.rng.signed()) * amp * env } else { Vec2::ZERO };
                pts.push(fp.p(*p + Vec2::new(0.0, shimmer) + jit));
            }
            let (mut core_i, mut glow_i, mut core_r, mut glow_r) = if slack {
                (0.9 + 0.8 * near, 0.18 + 0.2 * near, 1.5, fp.s(0.03))
            } else {
                (1.6 + 2.6 * b.tension, 0.25 + 0.4 * b.tension, 1.8 + 1.4 * b.tension, fp.s(0.035 + 0.02 * b.tension))
            };
            if over {
                let flicker = 0.85 + 0.15 * (self.time * 47.0).sin() * (self.time * 31.0).cos();
                core_i = 4.2 * flicker;
                glow_i = 0.8 * flicker;
                core_r = 2.6;
                glow_r = fp.s(0.055);
            } else if charge > 0.0 {
                core_i += 2.0 * charge;
                glow_i += 0.35 * charge;
                glow_r *= 1.0 + 0.5 * charge;
            }
            core_i += 1.0 * hc;
            glow_i += 0.15 * hc;
            glow_r *= 1.0 + 0.25 * hc;
            let hold = if b.state == BandState::Holding { 1.0 + 0.6 * near + 0.25 * hc + 0.2 * (self.time * (12.0 + 8.0 * hc)).sin() } else { 1.0 };
            canvas.glow_polyline_graded(&pts, glow_r * hold, |m| graded(m).intensity(glow_i * hold));
            if near > 0.05 {
                // Warning aura.
                canvas.glow_polyline(&pts, glow_r * 2.2, red.intensity(0.35 * near));
            }
            if charge > 0.05 {
                // Electric aura, wider as it charges.
                canvas.glow_polyline(&pts, glow_r * (1.6 + charge), electric().intensity(0.3 * charge));
            }
            canvas.polyline_graded(&pts, core_r + 1.6, |m| graded(m).intensity(core_i * 0.35), 1.0);
            canvas.polyline_graded(&pts, core_r * 0.55, |m| graded(m).whiten(0.55).intensity(core_i * 1.3), 1.0);
            // Arcs: short zig-zag bolts jumping off the band.
            let arcs = if over { 3 } else { (charge * 2.2) as usize };
            for _ in 0..arcs {
                let i = 1 + (self.rng.f32() * (n - 2) as f32) as usize % (n - 2).max(1);
                let mut p = pts[i.min(n - 1)];
                let dir = Vec2::new(self.rng.signed(), self.rng.signed() * 0.6 + 0.4).normalize_or_zero();
                for _ in 0..3 {
                    let q = p + (dir + Vec2::new(self.rng.signed(), self.rng.signed()) * 0.8) * fp.s(0.018);
                    canvas.capsule(p, q, 0.8, Rgba::WHITE.lerp(electric(), 0.3).intensity(2.8), 1.0);
                    p = q;
                }
            }
        }
        // Snapped and waiting for the thumbs to come in: the band ghosted between its
        // ends (amber when the thumbs still ask for a band too wide to re-form).
        if super::view::waiting_for_rearm(&b.state, b.cooldown) {
            let tint = if b.too_wide { Rgba::hex(0xffb020) } else { my };
            let pulse = 0.65 + 0.35 * (self.time * 5.0).sin();
            let (pa, pb) = (fp.p(b.a), fp.p(b.b));
            let dashes = 14;
            for i in 0..dashes {
                let (t0, t1) = ((i as f32 + 0.2) / dashes as f32, (i as f32 + 0.8) / dashes as f32);
                canvas.capsule(pa.lerp(pb, t0), pa.lerp(pb, t1), 1.3, tint.intensity(0.55 * pulse), 1.0);
            }
            canvas.glow_line(pa, pb, fp.s(0.02), tint.intensity(0.12 * pulse));
        }
        // Emitters.
        let (ring_i, ring_base) = match b.state {
            BandState::Snapped => (1.2 * (0.5 + 0.5 * (self.time * 20.0).sin()), red),
            BandState::Cooldown => (0.5, my),
            _ => (1.6 + 1.2 * b.tension + 1.4 * charge, base),
        };
        let own_ends = !matches!(b.state, BandState::Snapped | BandState::Cooldown);
        for e in [b.a, b.b] {
            let c = fp.p(e);
            // A live band's emitters wear their end's colour.
            let ring_c = if own_ends { graded(c) } else { ring_base };
            canvas.glow(c, fp.s(0.06 + 0.02 * charge), ring_c.intensity(0.45 * ring_i));
            canvas.soft_circle(c, fp.s(0.016), 2.0, Rgba([0.0, 0.0, 0.0, 0.7]), 0.0);
            canvas.ring(c, fp.s(0.019), 2.4, ring_c.whiten(0.3).intensity(ring_i), 1.0);
            canvas.circle_add(c, fp.s(0.007), ring_c.whiten(0.7).intensity(ring_i * 1.5));
            if b.cooldown > 0.0 {
                canvas.ring(c, fp.s(0.032), 1.5, ring_c.intensity(0.8).alpha(b.cooldown), 1.0);
            }
        }
    }

    fn draw_thumbs(&self, canvas: &mut Canvas, fp: &Fp, v: &FieldView, thumbs: &[Vec2], my: Rgba) {
        // Where the thumbs are, and the tether up to each band end.
        let ends: Vec<Vec2> = match &v.band {
            Some(b) => {
                let mut e = vec![b.a, b.b];
                if thumbs.len() == 2 && thumbs[0].x > thumbs[1].x {
                    e.swap(0, 1);
                }
                e
            }
            None => Vec::new(),
        };
        for (i, t) in thumbs.iter().enumerate() {
            let tp = Vec2::new(t.x.clamp(0.0, 1.0), t.y.clamp(0.0, v.touch_zone));
            let c = fp.p(tp);
            canvas.ring(c, fp.s(0.028), 1.2, my.intensity(0.3), 1.0);
            canvas.circle_add(c, fp.s(0.006), my.intensity(0.35));
            if let Some(e) = ends.get(i) {
                let steps = 6;
                for k in 0..steps {
                    let a = tp.lerp(*e, (k as f32 + 0.2) / steps as f32);
                    let b2 = tp.lerp(*e, (k as f32 + 0.6) / steps as f32);
                    canvas.capsule(fp.p(a), fp.p(b2), 0.7, my.intensity(0.16), 1.0);
                }
            }
        }
    }

    fn draw_shield(&self, canvas: &mut Canvas, fp: &Fp, my: Rgba) {
        let crack = self.crack.value();
        let shield = my.lerp(Rgba::hex(0x22d3ee), 0.4).lerp(Rgba::hex(color::DANGER_HEX), crack);
        let hr = 0.03;
        let step = hr * 3f32.sqrt();
        let n = (1.0 / step).floor() as usize;
        let x0 = (1.0 - (n - 1) as f32 * step) * 0.5;
        for i in 0..n {
            let x = x0 + i as f32 * step;
            let wave = 0.5 + 0.5 * (self.time * 2.4 - x * 11.0).sin();
            let near_crack = (-(x - self.crack_x).powi(2) / 0.01).exp() * crack;
            let k = 0.18 + 0.5 * wave * wave + 2.5 * near_crack;
            canvas.hex(fp.p(Vec2::new(x, hr * 0.9)), fp.s(hr), 1.2, shield.intensity(k), 1.0);
        }
        let a = fp.p(Vec2::new(0.0, 0.0));
        let b = fp.p(Vec2::new(1.0, 0.0));
        canvas.glow_line(a, b, fp.s(0.045), shield.intensity(0.35 + 0.8 * crack));
        canvas.capsule(a, b, 1.6, shield.whiten(0.4).intensity(1.8 + 3.0 * crack), 1.0);
        if crack > 0.0 {
            // Crack lines: a jagged fork rising from the impact.
            let mut rng = Rng::new((self.crack_x * 1000.0) as u64 + 3);
            for _ in 0..3 {
                let mut p = Vec2::new(self.crack_x, 0.0);
                let dir = rng.signed() * 0.9;
                for _ in 0..5 {
                    let q = p + Vec2::new(dir * 0.03 + rng.signed() * 0.03, 0.025 + rng.f32() * 0.03);
                    canvas.capsule(fp.p(p), fp.p(q), 1.3, Rgba::WHITE.lerp(Rgba::hex(color::DANGER_HEX), 0.4).intensity(3.0 * crack), 1.0);
                    p = q;
                }
            }
            canvas.glow(fp.p(Vec2::new(self.crack_x, 0.0)), fp.s(0.25), Rgba::hex(color::DANGER_HEX).intensity(1.5 * crack));
        }
    }
}

/// The overcharge colour: electric blue-white, the hot end of a neon band.
/// How soft the split on a two-colour ball is: this fraction of its diameter.
const BALL_BLEND: f32 = 0.3;

/// The unit screen direction a ball is heading (up the screen when it is not moving).
fn ball_heading(fp: &Fp, b: &super::view::ViewBall, trail: Option<&Trail>) -> Vec2 {
    let moving = b.vel.length() > 1e-3;
    let d = if moving {
        fp.p(b.pos + b.vel.normalize_or_zero() * 0.05) - fp.p(b.pos)
    } else if let Some(prev) = trail.and_then(|t| t.pts.iter().rev().nth(1)) {
        fp.p(b.pos) - fp.p(*prev)
    } else {
        Vec2::ZERO
    };
    let n = d.normalize_or_zero();
    if n == Vec2::ZERO { Vec2::new(0.0, -1.0) } else { n }
}

fn electric() -> Rgba {
    Rgba::rgb(0.55, 0.85, 1.0)
}

/// The dimension hole at `h.pos`, `time` seconds into the effect clock, `dim` 0..1.
pub fn draw_hole_at(canvas: &mut Canvas, fp: &Fp, h: &Hole, time: f32, dim: f32) {
    let g = obstacle_scale(h.fade);
    if g <= 0.001 {
        return;
    }
    let (violet, teal) = (hole_violet(), hole_teal());
    let c = fp.p(h.pos);
    let r = fp.s(0.11) * g;
    let a = dim * g;
    let beat = 0.85 + 0.15 * (time * 2.6).sin();
    canvas.glow(c, r * 1.9, violet.intensity(0.3 * a * beat));
    canvas.glow(c, r * 1.15, teal.intensity(0.16 * a));
    // The swirl: two spiral discs turning against each other, each in its own colour.
    canvas.disc(c, r, time * 2.4 + h.window as f32, violet.intensity(0.8 * a));
    canvas.disc(c, r * 0.92, -time * 1.9 + 1.7, teal.intensity(0.6 * a));
    // The void, with a bright lip.
    canvas.soft_circle(c, r * 0.5, 1.5, Rgba([0.0, 0.0, 0.012, 0.97 * (0.5 + 0.5 * dim)]), 0.0);
    canvas.ring(c, r * 0.52, 1.3, violet.lerp(teal, 0.5).whiten(0.25).intensity(1.5 * a), 1.0);
    canvas.ring(c, r * 0.99, 0.8, teal.intensity(0.45 * a), 1.0);
    // Inner starfield: stars on spiral paths drifting into the dark.
    let stars = 18;
    for k in 0..stars {
        let kf = k as f32;
        let seed = (kf * 0.618_034).fract();
        let u = (time * (0.16 + 0.1 * seed) + seed * 7.0).fract();
        let rad = r * 0.46 * (1.0 - u);
        let ang = kf * 2.399 + u * 5.0 + time * 0.5;
        let p = c + Vec2::new(ang.cos(), ang.sin()) * rad;
        let tw = 0.55 + 0.45 * (time * 6.0 + kf * 1.9).sin();
        let size = (0.7 + 0.9 * seed) * (0.4 + 0.6 * (1.0 - u));
        let tone = if k % 3 == 0 { teal } else { Rgba::WHITE };
        canvas.circle_add(p, size, tone.whiten(0.3).intensity(2.2 * tw * (1.0 - u) * a));
    }
}

fn fade(secs: f32) -> Fade {
    let mut f = Fade::default();
    f.start(secs);
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::view::ViewBand;
    use crate::haptics::NoHaptics;
    use twang_core::{layout_for, FieldSim, Mode, Tunables};

    #[test]
    fn a_roster_hands_out_each_players_style_and_falls_back_to_the_palette() {
        let custom = Style::two([255, 140, 60], [150, 120, 255]);
        let r = StyledRoster { players: vec![(0, "Ada".into(), custom), (2, "Bo".into(), Style::palette(4))] };
        assert_eq!(Looks::style(&r, 0), custom);
        assert_eq!(Looks::name(&r, 2), "Bo");
        assert_eq!(Looks::style(&r, 7), Style::palette(7), "an unknown slot gets its palette colour");
        assert_eq!(Looks::rgba(&r, 0), custom.mid_rgba());
        // The Climb screen's palette-index roster reads the same way.
        let old: Roster = Roster { players: vec![(1, "Cy".into(), 3u8)] };
        assert_eq!(Looks::style(&old, 1), Style::palette(3));
    }

    #[test]
    fn a_two_colour_player_draws_a_two_tone_ball_and_a_graded_band() {
        let custom = Style::two([255, 140, 60], [150, 120, 255]);
        let r = StyledRoster { players: vec![(1, "Ada".into(), custom)] };
        let mut s = GameScene::new(1);
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        s.update(1.0 / 60.0, Some(&v), &r);
        let mut canvas = Canvas::new();
        s.draw(&mut canvas, &vp, &v, &r, &[]);
        assert!(canvas.len() > 20);
    }

    #[test]
    fn power_shot_keeps_the_camera_bounded_on_slow_frames() {
        let mut scene = GameScene::new(1);
        let roster = StyledRoster::default();
        let shot = SessionEvent::Field(FieldEvent::Fired {
            id: 1,
            power: true,
            speed: 3.2,
            widen_rate: 2.0,
            charge: 1.0,
        });
        scene.on_event(&shot, None, &roster, &Audio::silent(), &mut NoHaptics::default());
        assert!(scene.kick_v.y > 0.0);
        for frame in 1..=100 {
            scene.update(0.1, None, &roster);
            let offset = scene.offset();
            assert!(offset.is_finite() && offset.length() <= 10.0, "frame {frame}: {offset:?}");
        }
    }

    #[test]
    fn goal_event_triggers_shake_flash_slowmo_and_haptic() {
        let mut s = GameScene::new(1);
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let mut h = NoHaptics { on: true, ..Default::default() };
        let ev = SessionEvent::Field(FieldEvent::GoalConceded { id: 1, last_hitter: None });
        s.on_event(&ev, Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert_eq!(h.last_ms, Some(120));
        assert!(s.flash.active() && s.shake.active());
        assert_eq!(s.slowmo.scale(), SlowMo::SCALE);
        assert!(s.particle_count() > 0);
        let mut canvas = Canvas::new();
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        s.draw(&mut canvas, &vp, &v, &StyledRoster::default(), &[]);
        assert!(canvas.len() > 50);
    }

    fn field(ev: FieldEvent) -> SessionEvent {
        SessionEvent::Field(ev)
    }

    #[test]
    fn split_and_fuse_events_spawn_effects_and_sounds_without_panicking() {
        let mut s = GameScene::new(3);
        let sim = super::super::view::tests::pinched_sim(0.6);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let mut h = NoHaptics { on: true, ..Default::default() };
        let pos = Vec2::new(0.5, 0.3);
        s.on_event(&field(FieldEvent::Split { parent: 1, child: twang_core::split_id(0, 0), family: 1, pos }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert!(s.particle_count() >= 40, "a spark burst: {}", s.particle_count());
        assert!(s.flash.active() && s.shake.active());
        assert_eq!(h.last_ms, Some(Pulse::Split.millis()));
        assert!(!s.pops.is_empty());
        let before = s.particle_count();
        s.on_event(&field(FieldEvent::Fused { kept: 1, gone: twang_core::split_id(0, 0), pos }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert!(s.particle_count() > before, "inward sparks");
        assert_eq!(s.implosions.len(), 1);
        s.on_event(&field(FieldEvent::Overcharged { on: true }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        s.on_event(&field(FieldEvent::Overcharged { on: false }), None, &StyledRoster::default(), &Audio::silent(), &mut h);
        // They draw and then fade away.
        let mut canvas = Canvas::new();
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        s.draw(&mut canvas, &vp, &v, &StyledRoster::default(), &[]);
        assert!(canvas.len() > 50);
        for _ in 0..120 {
            s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        }
        assert!(s.implosions.is_empty() && s.pops.is_empty());
    }

    fn open_hole(fade: f32) -> Hole {
        Hole { window: 0, pos: Vec2::new(0.4, 1.5), fade, is_open: fade >= 1.0, start: 40.0, end: 46.0 }
    }

    fn drawn(v: &FieldView) -> usize {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        let mut s = GameScene::new(9);
        let mut canvas = Canvas::new();
        s.update(1.0 / 60.0, Some(v), &StyledRoster::default());
        s.draw(&mut canvas, &vp, v, &StyledRoster::default(), &[]);
        canvas.len()
    }

    #[test]
    fn wells_and_the_hole_draw_with_their_fade_and_vanish_at_zero() {
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let mut v = FieldView::from_sim(&sim, 0.0, Vec::new());
        v.wells.clear();
        v.hole = None;
        let none = drawn(&v);
        v.wells.push(Well { pos: Vec2::new(0.3, 1.2), radius: 0.06, influence: 0.28, fade: 1.0 });
        let well = drawn(&v);
        assert!(well > none + 4, "a well draws its sphere, glow and pull rings: {well} vs {none}");
        v.wells[0].fade = 0.0;
        assert_eq!(drawn(&v), none, "a faded-out well draws nothing");
        v.hole = Some(open_hole(1.0));
        assert!(drawn(&v) > none + 20, "the portal: swirl, void, lip and a starfield");
        v.hole = Some(open_hole(0.0));
        assert_eq!(drawn(&v), none);
    }

    #[test]
    fn sinking_down_the_hole_whooshes_and_implodes_and_a_copy_bursts_out() {
        let mut s = GameScene::new(4);
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let mut v = FieldView::from_sim(&sim, 0.0, Vec::new());
        v.hole = Some(open_hole(1.0));
        let mut h = NoHaptics { on: true, ..Default::default() };
        let before = s.particle_count();
        let ev = field(FieldEvent::BallExited { id: 1, via: Exit::Dimension { window: 0 }, velocity: Vec2::Y, power: false, family: 1, last_hitter: None });
        s.on_event(&ev, Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert_eq!(s.implosions.len(), 1, "the implosion flash is at the hole");
        assert_eq!(s.implosions[0].pos, Vec2::new(0.4, 1.5));
        assert!(s.particle_count() > before && s.flash.active());
        // A hole copy arriving: a burst, and no lane pulse.
        let copy = twang_core::hole_id(0);
        v.balls.push(super::super::view::ViewBall { id: copy, pos: Vec2::new(0.4, 1.5), vel: Vec2::new(0.0, -1.0), power: false, held: false, last_hitter: Some(0) });
        let n = s.particle_count();
        s.on_event(&SessionEvent::BallArrived { ball: copy }, Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert!(s.particle_count() >= n + 50, "a burst all round the hole");
        assert!(!s.portal_pulse.active(), "the lane strip does not pulse for a hole copy");
        // The opening shimmer fires once per window.
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        assert!(s.take_hole_opened());
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        assert!(!s.take_hole_opened());
    }

    #[test]
    fn an_incoming_warning_at_the_hole_draws_from_the_hole() {
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let warn = twang_session::IncomingWarning {
            ball: 7,
            x: 0.4,
            y: 1.5,
            hole_window: Some(0),
            velocity: Vec2::new(0.2, -1.0),
            from: Some(1),
            lane: None,
            power: false,
            arrive_at: 1000,
            progress: 0.5,
        };
        let mut v = FieldView::from_sim(&sim, 0.0, vec![warn]);
        v.hole = None;
        let mut s = GameScene::new(2);
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        let mut canvas = Canvas::new();
        s.draw(&mut canvas, &vp, &v, &StyledRoster::default(), &[]);
        // Some shape sits at the hole's screen point (x 0.4, y 1.5), none at the top edge column.
        let at = |p: Vec2| canvas.items.iter().any(|i| (Vec2::from(i.a) - p).length() < 2.0 && i.kind != 3);
        assert!(at(vp.to_screen(Vec2::new(0.4, 1.5))), "the arrow starts at the hole");
    }

    #[test]
    fn an_overcharged_band_draws_more_than_a_plain_one_and_sparks() {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        let draw = |sim: &FieldSim| {
            let mut s = GameScene::new(5);
            let v = FieldView::from_sim(sim, 0.0, Vec::new());
            for _ in 0..30 {
                s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
            }
            let mut canvas = Canvas::new();
            s.draw(&mut canvas, &vp, &v, &StyledRoster::default(), &[]);
            (canvas.len(), s.particle_count())
        };
        let (plain, plain_sparks) = draw(&super::super::view::tests::spread_sim(0.6));
        let (hot, hot_sparks) = draw(&super::super::view::tests::pinched_sim(0.6));
        let (charging, _) = draw(&super::super::view::tests::pinched_sim(0.3));
        assert!(hot > plain, "arcs and aura: {hot} vs {plain}");
        assert!(charging > plain, "crackle ramps while charging: {charging} vs {plain}");
        assert!(hot_sparks > plain_sparks, "electric sparks along the band");
    }

    /// A duel sim with a narrow band that has held a ball for `secs` after the catch.
    fn holding_sim(secs: f32) -> FieldSim {
        let t = Tunables::default();
        let mut sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), t.clone(), 0);
        sim.spawn_ball_at(1, Vec2::new(0.5, 0.62), Vec2::new(0.0, -0.5), None);
        sim.set_touches(&twang_core::touches_for_ends(Vec2::new(0.43, 0.5), Vec2::new(0.57, 0.5), &t));
        let mut caught = None;
        for _ in 0..600 {
            sim.step(1.0 / 60.0);
            if sim.band_state() == BandState::Holding && caught.is_none() {
                caught = Some(sim.time());
            }
            if caught.is_some_and(|c| sim.time() - c >= secs as f64) {
                break;
            }
        }
        assert_eq!(sim.band_state(), BandState::Holding, "the ball is held");
        sim
    }

    #[test]
    fn hold_charge_brightens_the_ball_and_completes_a_ring_at_full_charge() {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        let shapes = |secs: f32| {
            let sim = holding_sim(secs);
            let v = FieldView::from_sim(&sim, 0.0, Vec::new());
            assert!(v.band.as_ref().unwrap().hold_charge > 0.0 || secs < 0.05);
            let mut s = GameScene::new(5);
            let mut canvas = Canvas::new();
            s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
            s.draw(&mut canvas, &vp, &v, &StyledRoster::default(), &[]);
            canvas.len()
        };
        let (fresh, half, full) = (shapes(0.0), shapes(0.75), shapes(1.45));
        assert!(half > fresh, "the charge arc and a bigger glow: {half} vs {fresh}");
        assert!(full > half, "a complete double ring at full charge: {full} vs {half}");
        let sim = holding_sim(1.45);
        let band = FieldView::from_sim(&sim, 0.0, Vec::new()).band.unwrap();
        assert!(band.hold_charge >= 0.95, "carried into the view: {}", band.hold_charge);
    }

    #[test]
    fn a_joining_ball_shows_and_the_release_is_one_shot() {
        let mut sim = holding_sim(1.2);
        let before = FieldView::from_sim(&sim, 0.0, Vec::new());
        let mut s = GameScene::new(6);
        s.update(1.0 / 60.0, Some(&before), &StyledRoster::default());
        let mid = sim.ball(sim.band_view().held_ball.unwrap()).unwrap().pos;
        let line = sim.band_view().a.y;
        sim.spawn_ball_at(90, Vec2::new(mid.x, line + 0.06), Vec2::new(0.0, -0.9), None);
        let mut h = NoHaptics { on: true, ..Default::default() };
        let mut joined = false;
        for _ in 0..12 {
            for e in sim.step(1.0 / 120.0) {
                let v = FieldView::from_sim(&sim, 0.0, Vec::new());
                joined |= matches!(e, FieldEvent::Caught { id: 90, .. });
                s.on_event(&field(e), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
            }
        }
        assert!(joined && h.count == 1 && h.last_ms == Some(Pulse::Catch.millis()), "{joined} {}", h.count);
        assert_eq!(s.pops.len(), 1, "a ring where it landed");
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        assert!(v.band.as_ref().unwrap().hold_charge < before.band.as_ref().unwrap().hold_charge - 0.2);
        // Two balls of one release, in one frame: felt once.
        for id in [before.balls[0].id, 90] {
            s.on_event(&field(FieldEvent::Fired { id, power: true, speed: 2.0, widen_rate: 1.0, charge: 0.4 }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        }
        assert_eq!(h.count, 2);
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        s.on_event(&field(FieldEvent::Fired { id: 90, power: false, speed: 1.0, widen_rate: 1.0, charge: 0.0 }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert_eq!(h.count, 3, "the next shot is its own");
    }

    #[test]
    fn full_charge_pops_a_ring_once() {
        let mut s = GameScene::new(6);
        let low = FieldView::from_sim(&holding_sim(1.0), 0.0, Vec::new());
        s.update(1.0 / 60.0, Some(&low), &StyledRoster::default());
        let pops = s.pops.len();
        let mut v = low.clone();
        v.band.as_mut().unwrap().hold_charge = 1.0;
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        assert_eq!(s.pops.len(), pops + 1, "the pop at full charge");
        s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        assert_eq!(s.pops.len(), pops + 1, "only once");
    }

    #[test]
    fn every_snap_cause_shatters_sounds_and_labels_even_with_no_ball() {
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        for (reason, ball, text) in [
            (SnapReason::Rate, Some(1), "Too fast"),
            (SnapReason::Held, Some(1), "Held too long"),
            (SnapReason::Stretched, None, "Overstretched"),
        ] {
            let mut s = GameScene::new(7);
            s.last_band = (0..5).map(|i| Vec2::new(0.3 + 0.1 * i as f32, 0.5)).collect();
            let mut h = NoHaptics { on: true, ..Default::default() };
            s.on_event(&field(FieldEvent::BandSnapped { reason, ball }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
            assert_eq!(h.last_ms, Some(Pulse::Snap.millis()), "{reason:?}");
            assert!(s.shake.active() && s.particle_count() > 0, "{reason:?}");
            assert_eq!(s.notice_now().map(|n| n.text), Some(text));
            // The `Snapped` that follows when a ball was let go adds nothing: one snap, one feedback.
            let (n, c) = (s.particle_count(), h.count);
            s.on_event(&field(FieldEvent::Snapped { id: 1 }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
            assert_eq!((s.particle_count(), h.count), (n, c), "{reason:?}");
        }
    }

    #[test]
    fn the_snap_label_lasts_under_a_second_and_fades() {
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let mut s = GameScene::new(8);
        let mut h = NoHaptics { on: true, ..Default::default() };
        s.on_event(&field(FieldEvent::BandSnapped { reason: SnapReason::Held, ball: Some(1) }), Some(&v), &StyledRoster::default(), &Audio::silent(), &mut h);
        assert_eq!(s.notice_now().unwrap().alpha, 1.0);
        for _ in 0..(0.6 * 60.0) as usize {
            s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        }
        let n = s.notice_now().expect("still up at 0.6 s");
        assert!(n.alpha < 1.0 && n.alpha > 0.0, "fading: {}", n.alpha);
        for _ in 0..30 {
            s.update(1.0 / 60.0, Some(&v), &StyledRoster::default());
        }
        assert!(s.notice_now().is_none());
    }

    #[test]
    fn a_snapped_band_waiting_to_rearm_is_drawn_ghosted() {
        let vp = Viewport::new(Vec2::new(450.0, 900.0), 1.0, crate::platform::Insets::ZERO, 0.0);
        let sim = FieldSim::new(layout_for(Mode::Duel, 0, &[1], 3), Tunables::default(), 0);
        let mut v = FieldView::from_sim(&sim, 0.0, Vec::new());
        let band = |state, cooldown| ViewBand {
            state,
            a: Vec2::new(0.2, 0.5),
            b: Vec2::new(0.8, 0.5),
            points: Vec::new(),
            tension: 1.0,
            near_snap: 0.0,
            cooldown,
            charge: 0.0,
            hold_charge: 0.0,
            too_wide: false,
        };
        let count = |v: &FieldView| {
            let mut s = GameScene::new(9);
            let mut canvas = Canvas::new();
            s.update(1.0 / 60.0, Some(v), &StyledRoster::default());
            s.draw(&mut canvas, &vp, v, &StyledRoster::default(), &[]);
            canvas.len()
        };
        v.band = Some(band(BandState::Snapped, 0.5));
        let cooling = count(&v);
        v.band = Some(band(BandState::Snapped, 0.0));
        let waiting = count(&v);
        assert!(waiting > cooling + 10, "the dashed ghost between the ends: {waiting} vs {cooling}");
    }
}
