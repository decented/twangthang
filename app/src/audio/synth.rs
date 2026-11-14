//! Procedural sound synthesis. Pure functions: mono f32 at
//! [`SAMPLE_RATE`], peak-normalised to about 0.9, no IO.

use crate::util::Rng;
use std::f32::consts::TAU;

pub const SAMPLE_RATE: u32 = 44_100;
const SR: f32 = SAMPLE_RATE as f32;

fn n_samples(secs: f32) -> usize {
    (secs * SR).round().max(1.0) as usize
}

/// Scale so the peak is `peak`.
pub fn normalize(buf: &mut [f32], peak: f32) {
    let m = buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if m > 1e-9 {
        let k = peak / m;
        buf.iter_mut().for_each(|x| *x *= k);
    }
}

/// Short linear fades at both ends (no clicks).
fn declick(buf: &mut [f32], fade_in: f32, fade_out: f32) {
    let n = buf.len();
    let fi = n_samples(fade_in).min(n);
    let fo = n_samples(fade_out).min(n);
    for (i, x) in buf.iter_mut().enumerate().take(fi) {
        *x *= i as f32 / fi as f32;
    }
    for i in 0..fo {
        buf[n - 1 - i] *= i as f32 / fo as f32;
    }
}

/// One-pole low-pass in place.
fn lowpass(buf: &mut [f32], cutoff: f32) {
    let a = 1.0 - (-TAU * cutoff / SR).exp();
    let mut y = 0.0;
    for x in buf.iter_mut() {
        y += a * (*x - y);
        *x = y;
    }
}

/// One-pole high-pass in place.
fn highpass(buf: &mut [f32], cutoff: f32) {
    let a = (-TAU * cutoff / SR).exp();
    let (mut px, mut py) = (0.0, 0.0);
    for x in buf.iter_mut() {
        let y = a * (py + *x - px);
        px = *x;
        py = y;
        *x = y;
    }
}

/// Karplus–Strong plucked string: a noise burst in a damped delay line.
/// `brightness` 0..1 shapes the excitation; `decay` is the loop gain (~0.99..0.999).
pub fn karplus_strong(freq: f32, secs: f32, brightness: f32, decay: f32, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    // The averaging loop filter delays half a sample: period = n + 0.5.
    let n = ((SR / freq.max(20.0)) - 0.5).round().max(2.0) as usize;
    // Excitation: noise, low-passed more when less bright.
    let mut line: Vec<f32> = (0..n).map(|_| rng.signed()).collect();
    lowpass(&mut line, 800.0 + 9000.0 * brightness.clamp(0.0, 1.0));
    let mean = line.iter().sum::<f32>() / line.len() as f32;
    line.iter_mut().for_each(|x| *x -= mean);
    let len = n_samples(secs);
    let mut out = Vec::with_capacity(len);
    let mut idx = 0usize;
    for _ in 0..len {
        let cur = line[idx];
        let next = line[(idx + 1) % n];
        out.push(cur);
        line[idx] = decay * 0.5 * (cur + next);
        idx = (idx + 1) % n;
    }
    // Pluck body: a quick sine thump at the fundamental for weight.
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        *x += 0.35 * (TAU * freq * t).sin() * (-t * 9.0).exp();
    }
    declick(&mut out, 0.001, 0.03);
    normalize(&mut out, 0.9);
    out
}

/// Twang pitch for band tension 0..1 (slack ≈ A2, taut ≈ A4).
pub fn twang_freq(tension: f32) -> f32 {
    110.0 * 2f32.powf(2.0 * tension.clamp(0.0, 1.0))
}

/// The band's pluck at `tension` (0 slack .. 1 taut).
pub fn twang(tension: f32, seed: u64) -> Vec<f32> {
    let t = tension.clamp(0.0, 1.0);
    karplus_strong(twang_freq(t), 0.55 + 0.35 * (1.0 - t), 0.35 + 0.6 * t, 0.996, seed)
}

/// Snap: a bright noise crack with a falling zap.
pub fn snap(seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = n_samples(0.35);
    let mut out = vec![0.0; len];
    let mut phase = 0.0f32;
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let noise = rng.signed() * (-t * 38.0).exp();
        let f = 1400.0 * (-t * 14.0).exp() + 120.0;
        phase += TAU * f / SR;
        let zap = phase.sin() * (-t * 16.0).exp() * 0.6;
        *x = noise + zap;
    }
    highpass(&mut out, 300.0);
    declick(&mut out, 0.0005, 0.02);
    normalize(&mut out, 0.9);
    out
}

/// Goal: a low boom plus a glassy shield crack.
pub fn goal_boom(seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = n_samples(1.3);
    let mut out = vec![0.0; len];
    let mut phase = 0.0f32;
    let partials: Vec<(f32, f32)> = (0..7).map(|_| (rng.range(1800.0, 5200.0), rng.range(10.0, 26.0))).collect();
    let mut crack: Vec<f32> = (0..len).map(|_| rng.signed()).collect();
    highpass(&mut crack, 1500.0);
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let f = 32.0 + 70.0 * (-t * 5.0).exp();
        phase += TAU * f / SR;
        let boom = (phase.sin() * 1.6).tanh() * (-t * 3.2).exp();
        let glass: f32 = partials.iter().map(|&(pf, d)| (TAU * pf * t).sin() * (-t * d).exp()).sum::<f32>() * 0.06;
        *x = boom + crack[i] * (-t * 22.0).exp() * 0.5 + glass;
    }
    declick(&mut out, 0.001, 0.08);
    normalize(&mut out, 0.95);
    out
}

/// A state-variable band-pass sweep over noise.
fn noise_sweep(secs: f32, f0: f32, f1: f32, q: f32, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = n_samples(secs);
    let mut out = vec![0.0; len];
    let (mut low, mut band) = (0.0f32, 0.0f32);
    for (i, x) in out.iter_mut().enumerate() {
        let u = i as f32 / len as f32;
        let f = f0 * (f1 / f0).powf(u);
        let fc = 2.0 * (std::f32::consts::PI * f / SR).sin();
        let input = rng.signed();
        low += fc * band;
        let high = input - low - band / q;
        band += fc * high;
        // Rise then fall.
        let env = (u * 6.0).min(1.0) * (1.0 - u).powf(1.5);
        *x = band * env;
    }
    out
}

/// Well sink: a descending whoosh.
pub fn whoosh_down(seed: u64) -> Vec<f32> {
    let mut out = noise_sweep(0.55, 2600.0, 240.0, 3.0, seed);
    declick(&mut out, 0.002, 0.03);
    normalize(&mut out, 0.8);
    out
}

/// Portal arrival: a rising chirp with a sparkle.
pub fn chirp_up() -> Vec<f32> {
    let len = n_samples(0.22);
    let mut out = vec![0.0; len];
    let mut phase = 0.0f32;
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let u = i as f32 / len as f32;
        let f = 520.0 * (3.4f32).powf(u) * (1.0 + 0.02 * (TAU * 28.0 * t).sin());
        phase += TAU * f / SR;
        let env = (u * 12.0).min(1.0) * (1.0 - u).powf(1.2);
        *x = (phase.sin() + 0.3 * (phase * 2.0).sin()) * env;
    }
    declick(&mut out, 0.001, 0.01);
    normalize(&mut out, 0.7);
    out
}

/// The dimension hole opening: a deep shimmer, a low swelling drone with detuned
/// partials and a slow tremolo, glittering on top.
pub fn hole_shimmer() -> Vec<f32> {
    let len = n_samples(1.3);
    let mut out = vec![0.0; len];
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let u = i as f32 / len as f32;
        // Swell in, hang, die away.
        let env = (u * 5.0).min(1.0).powi(2) * (1.0 - u).powf(1.6);
        let trem = 0.75 + 0.25 * (TAU * 9.0 * t).sin();
        let drone: f32 = [(55.0, 1.0), (55.6, 0.8), (82.4, 0.5), (110.4, 0.35)]
            .iter()
            .map(|&(f, a)| a * (TAU * f * t + 0.6 * (TAU * 0.7 * t).sin()).sin())
            .sum();
        // A glassy partial sliding down.
        let f = 1320.0 * (0.55f32).powf(u);
        let glass = 0.12 * (TAU * f * t).sin() * (TAU * 14.0 * t).sin().abs();
        *x = (drone * 0.3 + glass) * env * trem;
    }
    declick(&mut out, 0.005, 0.08);
    normalize(&mut out, 0.7);
    out
}

/// UI tick: a short soft blip.
pub fn ui_tick() -> Vec<f32> {
    let len = n_samples(0.05);
    let mut out = vec![0.0; len];
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        *x = ((TAU * 1900.0 * t).sin() + 0.4 * (TAU * 3800.0 * t).sin()) * (-t * 90.0).exp();
    }
    declick(&mut out, 0.0005, 0.005);
    normalize(&mut out, 0.55);
    out
}

/// Countdown beat: a twang with a soft beep on top (`go` = the higher final beat).
pub fn countdown_beat(go: bool, seed: u64) -> Vec<f32> {
    let f = if go { 440.0 } else { 220.0 };
    let mut out = karplus_strong(f, if go { 1.1 } else { 0.6 }, 0.7, 0.997, seed);
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let env = (t * 200.0).min(1.0) * (-t * if go { 3.5 } else { 9.0 }).exp();
        let mut tone = (TAU * f * 2.0 * t).sin() * 0.35;
        if go {
            tone += (TAU * f * 3.0 * t).sin() * 0.25;
        }
        *x += tone * env;
    }
    normalize(&mut out, 0.9);
    out
}

/// A countdown pluck on exact pitch: a [`karplus_strong`] string (its delay line only
/// reaches whole-sample periods, so it is resampled onto `freq`), read at a rate
/// that follows `bend` (semitones against time, seconds). Same voice as [`twang`].
fn pluck_bent(freq: f32, secs: f32, brightness: f32, decay: f32, seed: u64, bend: impl Fn(f32) -> f32) -> Vec<f32> {
    let n = ((SR / freq) - 0.5).round().max(2.0);
    let actual = SR / (n + 0.5);
    // Source long enough for the fastest read (the bend never goes above +1 semitone).
    let src = karplus_strong(actual, secs * 1.2 + 0.05, brightness, decay, seed);
    let len = n_samples(secs);
    let mut out = Vec::with_capacity(len);
    let mut pos = 0.0f32;
    for i in 0..len {
        let t = i as f32 / SR;
        let k = pos as usize;
        let frac = pos - k as f32;
        let a = src.get(k).copied().unwrap_or(0.0);
        let b = src.get(k + 1).copied().unwrap_or(0.0);
        out.push(a + (b - a) * frac);
        pos += (freq / actual) * 2f32.powf(bend(t) / 12.0);
    }
    declick(&mut out, 0.001, 0.04);
    normalize(&mut out, 0.9);
    out
}

/// Pitch of the countdown's `n`th count (3, 2, 1): a rising major triad, A4, C#5, E5.
pub fn count_freq(n: u8) -> f32 {
    match n {
        3 => 440.0,
        2 => 554.37,
        _ => 659.25,
    }
}

/// One count of the 3-2-1: a short band pluck on [`count_freq`], each count higher than the last.
pub fn countdown_count(n: u8, seed: u64) -> Vec<f32> {
    pluck_bent(count_freq(n), 0.5, 0.65, 0.995, seed, |_| 0.0)
}

/// The GO's string: A5 with a slight upward bend (from about half a semitone flat) and a long ring.
fn go_pluck(seed: u64) -> Vec<f32> {
    pluck_bent(880.0, 1.0, 0.7, 0.9985, seed, |t| -0.6 * (-t * 6.0).exp() + 0.1 * (1.0 - (-t * 2.0).exp()))
}

/// The 3-2-1's GO: a long twang an octave above the first count (A5) that bends
/// slightly upward as it rings, over a soft rising whoosh. A release.
pub fn countdown_go(seed: u64) -> Vec<f32> {
    let mut out = go_pluck(seed);
    let mut whoosh = noise_sweep(0.75, 500.0, 4500.0, 2.5, seed ^ 0x5eed);
    normalize(&mut whoosh, 0.4);
    for (x, w) in out.iter_mut().zip(&whoosh) {
        *x += w;
    }
    declick(&mut out, 0.001, 0.06);
    normalize(&mut out, 0.9);
    out
}

/// Bumper hit: a short metallic ping.
pub fn bumper_ping() -> Vec<f32> {
    let len = n_samples(0.3);
    let mut out = vec![0.0; len];
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        *x = ((TAU * 880.0 * t).sin() + 0.5 * (TAU * 2310.0 * t).sin() + 0.25 * (TAU * 3970.0 * t).sin()) * (-t * 14.0).exp();
    }
    declick(&mut out, 0.0005, 0.02);
    normalize(&mut out, 0.6);
    out
}

/// Power shot: a bright zap.
pub fn power_zap(seed: u64) -> Vec<f32> {
    let mut out = noise_sweep(0.35, 600.0, 6000.0, 5.0, seed);
    let len = out.len();
    let mut phase = 0.0f32;
    for (i, x) in out.iter_mut().enumerate() {
        let u = i as f32 / len as f32;
        phase += TAU * (300.0 + 1500.0 * u) / SR;
        *x += phase.sin() * (1.0 - u).powi(2) * 0.4;
    }
    declick(&mut out, 0.001, 0.02);
    normalize(&mut out, 0.75);
    out
}

/// Ball split: a short electric crackle, gated noise pops over a rising zap.
pub fn split_zap(seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = n_samples(0.28);
    let mut out = vec![0.0; len];
    let mut noise: Vec<f32> = (0..len).map(|_| rng.signed()).collect();
    highpass(&mut noise, 1800.0);
    // Crackle: a handful of random pops, each a fast-decaying burst.
    let pops: Vec<(f32, f32)> = (0..9).map(|k| (0.004 + 0.026 * k as f32 + rng.range(0.0, 0.012), rng.range(0.5, 1.0))).collect();
    let mut phase = 0.0f32;
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let u = i as f32 / len as f32;
        let crackle: f32 = pops.iter().filter(|(t0, _)| t >= *t0).map(|(t0, a)| a * (-(t - t0) * 260.0).exp()).sum();
        phase += TAU * (700.0 + 2300.0 * u * u) / SR;
        let zap = phase.sin() * (1.0 - u).powi(2) * 0.35;
        *x = noise[i] * crackle * 0.7 + zap;
    }
    declick(&mut out, 0.0008, 0.03);
    normalize(&mut out, 0.7);
    out
}

/// Ball fuse: a soft two-note chime (a rising fifth), glassy and quiet.
pub fn fuse_chime() -> Vec<f32> {
    let len = n_samples(0.6);
    let mut out = vec![0.0; len];
    for (i, x) in out.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let note = |f: f32, t0: f32| -> f32 {
            if t < t0 {
                return 0.0;
            }
            let d = t - t0;
            ((TAU * f * d).sin() + 0.25 * (TAU * 2.0 * f * d).sin()) * (d * 400.0).min(1.0) * (-d * 9.0).exp()
        };
        *x = note(587.33, 0.0) + 0.8 * note(880.0, 0.11);
    }
    declick(&mut out, 0.001, 0.05);
    normalize(&mut out, 0.5);
    out
}

/// Ambient pad: a slowly breathing Am9 chord that loops seamlessly every
/// `secs` (every partial completes a whole number of cycles in the loop).
pub fn ambient_pad(secs: f32) -> Vec<f32> {
    let len = n_samples(secs);
    let loop_s = len as f32 / SR;
    let snap = |f: f32| (f * loop_s).round() / loop_s;
    let chord = [110.0, 164.81, 196.0, 246.94, 261.63, 329.63];
    let mut voices: Vec<(f32, f32, f32, f32)> = Vec::new(); // (freq, amp, lfo freq, lfo phase)
    for (k, &f) in chord.iter().enumerate() {
        for (j, det) in [-0.0021f32, 0.0, 0.0017].iter().enumerate() {
            let lfo = snap(0.05 + 0.03 * ((k + j) % 4) as f32);
            let amp = if k == 0 { 0.55 } else { 0.32 } / (1.0 + k as f32 * 0.25);
            voices.push((snap(f * (1.0 + det)), amp, lfo, (k * 3 + j) as f32 * 1.7));
            voices.push((snap(f * 2.0 * (1.0 + det)), amp * 0.12, lfo, (k * 5 + j) as f32 * 0.9));
        }
    }
    let mut out = vec![0.0f32; len];
    // Rotation oscillators: (cos, sin) stepped by a complex multiply.
    for &(f, amp, lf, lp) in &voices {
        let (sw, cw) = (TAU * f / SR).sin_cos();
        let (mut c, mut s) = (1.0f32, 0.0f32);
        let (lsw, lcw) = (TAU * lf / SR).sin_cos();
        let (mut lc, mut ls) = (lp.cos(), lp.sin());
        for (i, x) in out.iter_mut().enumerate() {
            let breath = 0.55 + 0.45 * ls;
            *x += s * amp * breath;
            let nc = c * cw - s * sw;
            s = s * cw + c * sw;
            c = nc;
            let nlc = lc * lcw - ls * lsw;
            ls = ls * lcw + lc * lsw;
            lc = nlc;
            // Renormalise occasionally against drift.
            if i % 4096 == 0 {
                let m = (c * c + s * s).sqrt();
                c /= m;
                s /= m;
                let lm = (lc * lc + ls * ls).sqrt();
                lc /= lm;
                ls /= lm;
            }
        }
    }
    normalize(&mut out, 0.5);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(b: &[f32]) -> f32 {
        (b.iter().map(|x| x * x).sum::<f32>() / b.len() as f32).sqrt()
    }

    fn check(name: &str, b: &[f32], min_secs: f32) {
        assert!(b.len() as f32 >= min_secs * SR, "{name}: too short ({})", b.len());
        assert!(b.iter().all(|x| x.is_finite() && x.abs() <= 1.0), "{name}: out of range");
        assert!(rms(b) > 0.01, "{name}: silent (rms {})", rms(b));
        assert!(b.first().unwrap().abs() < 0.05 && b.last().unwrap().abs() < 0.05, "{name}: clicks at the ends");
    }

    #[test]
    fn every_sound_is_audible_bounded_and_click_free() {
        check("twang slack", &twang(0.0, 1), 0.5);
        check("twang taut", &twang(1.0, 2), 0.5);
        check("snap", &snap(3), 0.3);
        check("goal", &goal_boom(4), 1.0);
        check("whoosh", &whoosh_down(5), 0.5);
        check("chirp", &chirp_up(), 0.2);
        check("hole shimmer", &hole_shimmer(), 1.0);
        check("tick", &ui_tick(), 0.04);
        check("beat", &countdown_beat(false, 6), 0.5);
        check("go", &countdown_beat(true, 7), 1.0);
        for n in [3, 2, 1] {
            check("count", &countdown_count(n, 30 + n as u64), 0.45);
        }
        check("release", &countdown_go(40), 0.8);
        check("ping", &bumper_ping(), 0.25);
        check("zap", &power_zap(8), 0.3);
        check("split", &split_zap(9), 0.25);
        check("fuse", &fuse_chime(), 0.5);
    }

    /// Estimate the fundamental by autocorrelation over 60..1000 Hz.
    fn pitch(b: &[f32]) -> f32 {
        let w = &b[2000..2000 + 8192];
        let (mut best, mut best_lag) = (f32::MIN, 0);
        for lag in (SR / 1000.0) as usize..(SR / 60.0) as usize {
            let c: f32 = w[..w.len() - lag].iter().zip(&w[lag..]).map(|(a, b)| a * b).sum();
            if c > best {
                best = c;
                best_lag = lag;
            }
        }
        SR / best_lag as f32
    }

    #[test]
    fn twang_pitch_rises_with_tension() {
        let lo = pitch(&twang(0.0, 9));
        let hi = pitch(&twang(1.0, 9));
        assert!((lo - 110.0).abs() < 6.0, "slack pitch {lo}");
        assert!((hi - 440.0).abs() < 20.0, "taut pitch {hi}");
    }

    /// Fundamental of `b` between `from` and `from + 8192` samples, by autocorrelation.
    fn pitch_at(b: &[f32], from: usize) -> f32 {
        pitch(&b[from - 2000..])
    }

    #[test]
    fn the_three_counts_rise_in_pitch_and_the_go_is_longer_and_higher() {
        let counts: Vec<Vec<f32>> = [3u8, 2, 1].iter().map(|&n| countdown_count(n, 50 + n as u64)).collect();
        let hz: Vec<f32> = counts.iter().map(|c| pitch(c)).collect();
        assert!(hz[0] < hz[1] && hz[1] < hz[2], "each count is higher than the last: {hz:?}");
        for (h, n) in hz.iter().zip([3u8, 2, 1]) {
            let want = count_freq(n);
            assert!((h - want).abs() / want < 0.03, "count {n}: {h} Hz, wanted {want}");
        }
        // A major triad: C#5 is a major third above A4, E5 a fifth.
        assert!((count_freq(2) / count_freq(3) - 2f32.powf(4.0 / 12.0)).abs() < 0.01);
        assert!((count_freq(1) / count_freq(3) - 2f32.powf(7.0 / 12.0)).abs() < 0.01);
        let go = countdown_go(60);
        assert!(go.len() > counts[0].len(), "the go rings longer than a count");
        assert!(go.len() as f32 >= 0.8 * SR && go.len() as f32 <= 1.1 * SR, "about a second: {}", go.len());
        let g = pitch_at(&go_pluck(60), 8000);
        assert!((g - 880.0).abs() / 880.0 < 0.04, "the go is A5: {g}");
    }

    #[test]
    fn the_countdown_sounds_never_clip() {
        for n in [3u8, 2, 1] {
            let peak = countdown_count(n, 70).iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak <= 1.0 && peak > 0.5, "count {n}: peak {peak}");
        }
        let peak = countdown_go(71).iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak <= 1.0 && peak > 0.5, "go: peak {peak}");
    }

    #[test]
    fn pad_loops_seamlessly() {
        let p = ambient_pad(6.0);
        assert!(rms(&p) > 0.05);
        assert!(p.iter().all(|x| x.abs() <= 1.0));
        // The wrap-around step is no bigger than a typical in-loop step.
        let max_step = p.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        let wrap = (p[0] - p[p.len() - 1]).abs();
        assert!(wrap <= max_step * 1.5 + 1e-3, "wrap {wrap} vs max step {max_step}");
    }
}
