//! Audio: everything is synthesised at startup and played through
//! one custom rodio source that mixes one-shots, the charge hum and the
//! ambient pad. If no output device opens, the game runs silently.

pub mod synth;

use rodio::Source;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
use synth::SAMPLE_RATE;

/// Number of pre-rendered twang pitches across the tension range.
pub const TWANG_STEPS: usize = 8;

/// Sound effects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sfx {
    /// Band pluck at tension 0..1 (bounces, catches).
    Twang(f32),
    /// A caught ball was fired; `power` adds the zap.
    Fire { power: bool, tension: f32 },
    Snap,
    Goal,
    /// A ball left the field: down the dimension hole or out through a lane (a
    /// descending whoosh).
    Whoosh,
    /// A ball arrived: a copy coming out of the dimension hole, or one through a
    /// lane (a rising chirp).
    Chirp,
    /// The dimension hole begins to open (a deep shimmer).
    HoleOpen,
    UiTick,
    /// Countdown beat (`go` for the last one). The 3-2-1s use [`Sfx::Count`] and
    /// [`Sfx::Go`]; this one is for the blips of other screens.
    Beat { go: bool },
    /// One count of a 3-2-1 (`n` = 3, 2, 1): a band twang, each higher than the last.
    Count { n: u8 },
    /// The 3-2-1's GO: a long twang an octave up, bending up, over a rising whoosh.
    Go,
    Bumper,
    /// A ball hit an overcharged band and split in two.
    Split,
    /// Two halves fused back into one ball.
    Fuse,
}

#[derive(Clone)]
struct Bank {
    twang: Vec<Arc<[f32]>>,
    snap: Arc<[f32]>,
    goal: Arc<[f32]>,
    whoosh: Arc<[f32]>,
    chirp: Arc<[f32]>,
    hole_open: Arc<[f32]>,
    tick: Arc<[f32]>,
    beat: Arc<[f32]>,
    go: Arc<[f32]>,
    count: Vec<Arc<[f32]>>,
    release: Arc<[f32]>,
    bumper: Arc<[f32]>,
    zap: Arc<[f32]>,
    split: Arc<[f32]>,
    fuse: Arc<[f32]>,
    pad: Arc<[f32]>,
}

impl Bank {
    fn synthesise() -> Bank {
        let twang = (0..TWANG_STEPS).map(|i| synth::twang(i as f32 / (TWANG_STEPS - 1) as f32, 11 + i as u64).into()).collect();
        Bank {
            twang,
            snap: synth::snap(21).into(),
            goal: synth::goal_boom(22).into(),
            whoosh: synth::whoosh_down(23).into(),
            chirp: synth::chirp_up().into(),
            hole_open: synth::hole_shimmer().into(),
            tick: synth::ui_tick().into(),
            beat: synth::countdown_beat(false, 24).into(),
            go: synth::countdown_beat(true, 25).into(),
            count: [3u8, 2, 1].iter().map(|&n| synth::countdown_count(n, 28 + n as u64).into()).collect(),
            release: synth::countdown_go(31).into(),
            bumper: synth::bumper_ping().into(),
            zap: synth::power_zap(26).into(),
            split: synth::split_zap(27).into(),
            fuse: synth::fuse_chime().into(),
            pad: synth::ambient_pad(16.0).into(),
        }
    }
}

struct Voice {
    buf: Arc<[f32]>,
    pos: f32,
    rate: f32,
    gain: f32,
}

/// Parameters shared with the mixer thread (f32 bits in atomics).
struct Shared {
    hum_level: AtomicU32,
    hum_warn: AtomicU32,
    /// Hold charge 0..1 of the held ball: the hum's pitch climbs with it.
    hum_hold: AtomicU32,
    /// Overcharge progress 0..1 (0 = no charge hum).
    charge: AtomicU32,
    sfx_vol: AtomicU32,
    music_vol: AtomicU32,
}

fn load(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn store(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

/// The single rodio source: one-shots + hum + pad, soft-clipped.
pub struct Mixer {
    rx: Receiver<Voice>,
    voices: Vec<Voice>,
    shared: Arc<Shared>,
    pad: Arc<[f32]>,
    pad_pos: usize,
    hum_phase: f32,
    hum_level: f32,
    hum_warn: f32,
    hum_hold: f32,
    charge_phase: f32,
    charge: f32,
    sfx: f32,
    music: f32,
    tick: u32,
}

impl Mixer {
    fn sample(&mut self) -> f32 {
        if self.tick.is_multiple_of(64) {
            while let Ok(v) = self.rx.try_recv() {
                if self.voices.len() < 32 {
                    self.voices.push(v);
                }
            }
        }
        self.tick = self.tick.wrapping_add(1);
        // Parameter smoothing (~20 ms).
        let k = 0.0011;
        self.hum_level += (load(&self.shared.hum_level) - self.hum_level) * k;
        self.hum_warn += (load(&self.shared.hum_warn) - self.hum_warn) * k;
        self.hum_hold += (load(&self.shared.hum_hold) - self.hum_hold) * k;
        self.charge += (load(&self.shared.charge) - self.charge) * k * 0.5;
        self.sfx += (load(&self.shared.sfx_vol) - self.sfx) * k;
        self.music += (load(&self.shared.music_vol) - self.music) * k;

        let mut fx = 0.0;
        self.voices.retain_mut(|v| {
            let i = v.pos as usize;
            if i + 1 >= v.buf.len() {
                return false;
            }
            let f = v.pos - i as f32;
            fx += (v.buf[i] * (1.0 - f) + v.buf[i + 1] * f) * v.gain;
            v.pos += v.rate;
            true
        });
        // Charge hum: pitch rises with the hold charge and again with the near-snap
        // level; level rises with both, with tremolo on the warning.
        if self.hum_level > 1e-4 {
            let f = 82.0 + 120.0 * self.hum_hold + 190.0 * self.hum_warn;
            self.hum_phase = (self.hum_phase + f / SAMPLE_RATE as f32).fract();
            let p = self.hum_phase * std::f32::consts::TAU;
            let trem = 1.0 + 0.35 * self.hum_warn * (p * 0.09).sin();
            let wave = p.sin() + 0.45 * (2.0 * p).sin() + 0.2 * (3.0 * p).sin();
            fx += wave * 0.16 * self.hum_level * (0.6 + 0.3 * self.hum_hold + 0.8 * self.hum_warn) * trem;
        }
        // Overcharge hum: pitch and level climb with the charge; fully charged it
        // settles into a bright, buzzing tone (mains-like tremolo).
        if self.charge > 1e-3 {
            let c = self.charge.clamp(0.0, 1.0);
            let f = 110.0 + 520.0 * c * c;
            self.charge_phase = (self.charge_phase + f / SAMPLE_RATE as f32).fract();
            let p = self.charge_phase * std::f32::consts::TAU;
            let buzz = ((c - 0.9) * 10.0).clamp(0.0, 1.0);
            let trem = 1.0 + 0.5 * buzz * (p * (50.0 / f)).sin();
            let wave = p.sin() + (0.25 + 0.5 * c) * (3.0 * p).sin() + 0.3 * buzz * (5.0 * p).sin();
            fx += wave * 0.07 * (0.3 + 0.9 * c) * trem * c.min(1.0).sqrt();
        }
        let pad = if self.pad.is_empty() {
            0.0
        } else {
            let s = self.pad[self.pad_pos];
            self.pad_pos = (self.pad_pos + 1) % self.pad.len();
            s
        };
        let x = fx * self.sfx * 0.8 + pad * self.music * 0.55;
        // Soft clip.
        x / (1.0 + x.abs() * 0.5)
    }
}

impl Iterator for Mixer {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        Some(self.sample())
    }
}

impl Source for Mixer {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// The app's audio facade. Cheap to call every frame; silent if no device.
pub struct Audio {
    tx: Option<Sender<Voice>>,
    shared: Arc<Shared>,
    bank: Option<Bank>,
    // Keeps the device open; not Send, so Audio lives on the main thread.
    _stream: Option<rodio::OutputStream>,
}

impl Audio {
    /// Open the default output device. Falls back to silence on any error.
    pub fn new(music_vol: f32, sfx_vol: f32) -> Audio {
        let shared = Arc::new(Shared {
            hum_level: AtomicU32::new(0f32.to_bits()),
            hum_warn: AtomicU32::new(0f32.to_bits()),
            hum_hold: AtomicU32::new(0f32.to_bits()),
            charge: AtomicU32::new(0f32.to_bits()),
            sfx_vol: AtomicU32::new(sfx_vol.to_bits()),
            music_vol: AtomicU32::new(music_vol.to_bits()),
        });
        let (stream, handle) = match rodio::OutputStream::try_default() {
            Ok(s) => s,
            Err(e) => {
                log::warn!("audio unavailable ({e}); running silently");
                return Audio { tx: None, shared, bank: None, _stream: None };
            }
        };
        let t0 = std::time::Instant::now();
        let bank = Bank::synthesise();
        log::info!("synthesised sounds in {} ms", t0.elapsed().as_millis());
        let (tx, rx) = channel();
        let mixer = Mixer {
            rx,
            voices: Vec::new(),
            shared: Arc::clone(&shared),
            pad: Arc::clone(&bank.pad),
            pad_pos: 0,
            hum_phase: 0.0,
            hum_level: 0.0,
            hum_warn: 0.0,
            hum_hold: 0.0,
            charge_phase: 0.0,
            charge: 0.0,
            sfx: sfx_vol,
            music: music_vol,
            tick: 0,
        };
        if let Err(e) = handle.play_raw(mixer) {
            log::warn!("audio stream failed ({e}); running silently");
            return Audio { tx: None, shared, bank: None, _stream: None };
        }
        Audio { tx: Some(tx), shared, bank: Some(bank), _stream: Some(stream) }
    }

    /// No device, no synthesis (screenshots, tests).
    pub fn silent() -> Audio {
        Audio {
            tx: None,
            shared: Arc::new(Shared {
                hum_level: AtomicU32::new(0),
                hum_warn: AtomicU32::new(0),
                hum_hold: AtomicU32::new(0),
                charge: AtomicU32::new(0),
                sfx_vol: AtomicU32::new(0),
                music_vol: AtomicU32::new(0),
            }),
            bank: None,
            _stream: None,
        }
    }

    pub fn is_live(&self) -> bool {
        self.tx.is_some()
    }

    fn voice(&self, buf: &Arc<[f32]>, gain: f32, rate: f32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Voice { buf: Arc::clone(buf), pos: 0.0, rate, gain });
        }
    }

    pub fn play(&self, sfx: Sfx) {
        let Some(b) = &self.bank else { return };
        match sfx {
            Sfx::Twang(t) => {
                let x = t.clamp(0.0, 1.0) * (TWANG_STEPS - 1) as f32;
                let i = x.floor() as usize;
                // Fine pitch between the pre-rendered steps by resampling.
                let step_ratio = 2f32.powf(2.0 / (TWANG_STEPS - 1) as f32);
                self.voice(&b.twang[i], 0.7, step_ratio.powf(x - i as f32));
            }
            Sfx::Fire { power, tension } => {
                let i = ((tension.clamp(0.0, 1.0) * (TWANG_STEPS - 1) as f32).round() as usize).min(TWANG_STEPS - 1);
                self.voice(&b.twang[i], 0.85, 1.0);
                if power {
                    self.voice(&b.zap, 0.7, 1.0);
                }
            }
            Sfx::Snap => self.voice(&b.snap, 0.9, 1.0),
            Sfx::Goal => self.voice(&b.goal, 1.0, 1.0),
            Sfx::Whoosh => self.voice(&b.whoosh, 0.7, 1.0),
            Sfx::Chirp => self.voice(&b.chirp, 0.5, 1.0),
            Sfx::HoleOpen => self.voice(&b.hole_open, 0.55, 1.0),
            Sfx::UiTick => self.voice(&b.tick, 0.6, 1.0),
            Sfx::Beat { go } => self.voice(if go { &b.go } else { &b.beat }, 0.8, 1.0),
            Sfx::Count { n } => self.voice(&b.count[(3 - n.clamp(1, 3)) as usize], 0.8, 1.0),
            Sfx::Go => self.voice(&b.release, 0.85, 1.0),
            Sfx::Bumper => self.voice(&b.bumper, 0.6, 1.0),
            Sfx::Split => self.voice(&b.split, 0.75, 1.0),
            Sfx::Fuse => self.voice(&b.fuse, 0.55, 1.0),
        }
    }

    /// Charge hum: `None` = off, `Some(warn)` = on with near-snap level 0..1.
    /// `None` also silences the overcharge hum.
    pub fn set_hum(&self, hum: Option<f32>) {
        self.set_hum_mix(hum.map(|w| (1.0, w, 0.0)));
    }

    /// The hum with its parts: `(level, near-snap warning, hold charge)`, each 0..1.
    /// `None` = off (and the overcharge hum with it).
    pub fn set_hum_mix(&self, hum: Option<(f32, f32, f32)>) {
        let (level, warn, hold) = hum.unwrap_or((0.0, 0.0, 0.0));
        store(&self.shared.hum_level, level.clamp(0.0, 1.0));
        store(&self.shared.hum_warn, warn.clamp(0.0, 1.0));
        store(&self.shared.hum_hold, hold.clamp(0.0, 1.0));
        if hum.is_none() {
            store(&self.shared.charge, 0.0);
        }
    }

    /// Overcharge hum: 0 = off, rising to 1 = fully overcharged.
    pub fn set_charge(&self, charge: f32) {
        store(&self.shared.charge, charge.clamp(0.0, 1.0));
    }

    /// The hums for the band being shown: while holding, the hum whose pitch climbs
    /// with the hold charge and again with the near-snap warning; with no ball held,
    /// a warning hum that fades in with the near-snap level (the stretch warning);
    /// the overcharge hum while charging or overcharged. `None` = all off.
    pub fn set_band(&self, band: Option<&crate::game::view::ViewBand>) {
        use twang_core::BandState;
        match band {
            Some(b) if b.state == BandState::Holding => {
                self.set_hum_mix(Some((1.0, b.near_snap, b.hold_charge)));
                self.set_charge(0.0);
            }
            Some(b) => {
                // Only the live states warn: a snapped band is offline and silent.
                if b.near_snap > 0.05 && matches!(b.state, BandState::Slack | BandState::Taut | BandState::Overcharged) {
                    self.set_hum_mix(Some((b.near_snap, b.near_snap, 0.0)));
                    self.set_charge(if b.state == BandState::Overcharged { 1.0 } else { b.charge });
                } else {
                    self.set_hum(None);
                    self.set_charge(if b.state == BandState::Overcharged { 1.0 } else { b.charge });
                }
            }
            None => self.set_hum(None),
        }
    }

    pub fn set_volumes(&self, music: f32, sfx: f32) {
        store(&self.shared.music_vol, music.clamp(0.0, 1.0));
        store(&self.shared.sfx_vol, sfx.clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_mixes_voices_and_stays_bounded() {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            hum_level: AtomicU32::new(1f32.to_bits()),
            hum_warn: AtomicU32::new(0.5f32.to_bits()),
            hum_hold: AtomicU32::new(0.5f32.to_bits()),
            charge: AtomicU32::new(1f32.to_bits()),
            sfx_vol: AtomicU32::new(1f32.to_bits()),
            music_vol: AtomicU32::new(1f32.to_bits()),
        });
        let mut m = Mixer {
            rx,
            voices: Vec::new(),
            shared,
            pad: synth::ambient_pad(1.0).into(),
            pad_pos: 0,
            hum_phase: 0.0,
            hum_level: 0.0,
            hum_warn: 0.0,
            hum_hold: 0.0,
            charge_phase: 0.0,
            charge: 0.0,
            sfx: 1.0,
            music: 1.0,
            tick: 0,
        };
        let loud: Arc<[f32]> = vec![0.9; 4000].into();
        for _ in 0..40 {
            tx.send(Voice { buf: Arc::clone(&loud), pos: 0.0, rate: 1.0, gain: 1.0 }).unwrap();
        }
        let out: Vec<f32> = (&mut m).take(SAMPLE_RATE as usize / 2).collect();
        assert!(out.iter().all(|x| x.is_finite() && x.abs() < 2.0));
        assert!(out.iter().map(|x| x.abs()).fold(0.0, f32::max) > 0.3);
        assert!(m.voices.is_empty(), "finished voices are dropped");
    }

    #[test]
    fn silent_audio_accepts_every_call() {
        let a = Audio::silent();
        assert!(!a.is_live());
        a.play(Sfx::Twang(0.5));
        a.play(Sfx::Goal);
        a.set_hum(Some(0.8));
        a.play(Sfx::Split);
        a.play(Sfx::Fuse);
        a.set_charge(1.0);
        a.set_band(None);
        a.set_volumes(0.2, 0.3);
    }

    #[test]
    fn the_band_hums_follow_hold_charge_and_the_stretch_warning() {
        use crate::game::view::ViewBand;
        use twang_core::{BandState, Vec2};
        let band = |state, near_snap, hold_charge| ViewBand {
            state,
            a: Vec2::ZERO,
            b: Vec2::X,
            points: Vec::new(),
            tension: 0.5,
            near_snap,
            cooldown: 0.0,
            charge: 0.0,
            hold_charge,
            too_wide: false,
        };
        let a = Audio::silent();
        let hum = |a: &Audio| (load(&a.shared.hum_level), load(&a.shared.hum_warn), load(&a.shared.hum_hold));
        // Holding: on at full level, pitch following the hold charge.
        a.set_band(Some(&band(BandState::Holding, 0.0, 0.8)));
        assert_eq!(hum(&a), (1.0, 0.0, 0.8));
        // No ball, band stretched towards the snap: a warning hum that grows with the level.
        a.set_band(Some(&band(BandState::Taut, 0.5, 0.0)));
        assert_eq!(hum(&a), (0.5, 0.5, 0.0));
        // Quiet taut band, a snapped band and no band: silent.
        a.set_band(Some(&band(BandState::Taut, 0.0, 0.0)));
        assert_eq!(hum(&a).0, 0.0);
        a.set_band(Some(&band(BandState::Snapped, 0.9, 0.0)));
        assert_eq!(hum(&a).0, 0.0);
        a.set_band(None);
        assert_eq!(hum(&a), (0.0, 0.0, 0.0));
    }
}
