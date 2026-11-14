//! A player's look: one colour, or two (the band blends A to B; the ball is
//! half and half).
//!
//! - [`Style`] is two sRGB colours; `a == b` is a solid colour. It rides in the
//!   `Hello` and the lobby, so everyone in a match sees everyone's style.
//! - The eight palette colours ([`PALETTE_HEX`]) are the quick picks and what
//!   the host falls back to ([`Style::palette`]).
//! - Every colour must read on the dark neon background: OKLCH lightness at
//!   least [`MIN_LIGHTNESS`] and chroma at least [`MIN_CHROMA`]. The picker
//!   only offers such colours and the host clamps whatever arrives
//!   ([`Style::clamped`]), so a modified client cannot send an invisible one.
//! - [`Style::too_close`] is the host's distinctness test (OKLab distance).

use serde::{Deserialize, Serialize};

/// The eight palette colours, in slot-colour order (sRGB hex).
pub const PALETTE_HEX: [u32; 8] = [0x22d3ee, 0xf472b6, 0xa3e635, 0xfbbf24, 0xa78bfa, 0xfb7185, 0x34d399, 0x60a5fa];

/// OKLCH lightness floor: no near-black.
pub const MIN_LIGHTNESS: f32 = 0.62;
/// OKLCH chroma floor: no grey mush.
pub const MIN_CHROMA: f32 = 0.06;
/// OKLab distance under which two colours are "too close" to tell apart.
pub const TOO_CLOSE: f32 = 0.10;

/// Where a lifted colour lands, just inside the floor so that rounding to
/// 8 bits cannot put it back under.
const LIFT_LIGHTNESS: f32 = MIN_LIGHTNESS + 0.006;
const LIFT_CHROMA: f32 = MIN_CHROMA + 0.006;

/// Two sRGB colours. `a == b` is a solid colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Style {
    pub a: [u8; 3],
    pub b: [u8; 3],
}

/// A palette index is a solid style (wraps), so older callers keep working.
impl From<u8> for Style {
    fn from(i: u8) -> Style {
        Style::palette(i)
    }
}

fn hex_rgb(h: u32) -> [u8; 3] {
    [(h >> 16) as u8, (h >> 8) as u8, h as u8]
}

impl Style {
    /// Palette colour `i` (wraps) as a solid style.
    pub fn palette(i: u8) -> Style {
        Style::solid(hex_rgb(PALETTE_HEX[i as usize % 8]))
    }

    pub fn solid(rgb: [u8; 3]) -> Style {
        Style { a: rgb, b: rgb }
    }

    pub fn two(a: [u8; 3], b: [u8; 3]) -> Style {
        Style { a, b }
    }

    pub fn is_solid(&self) -> bool {
        self.a == self.b
    }

    /// Both ends swapped.
    pub fn flipped(&self) -> Style {
        Style { a: self.b, b: self.a }
    }

    /// Both colours pulled inside the brightness floor (and the sRGB gamut).
    /// A colour already inside is returned unchanged, so this is idempotent.
    pub fn clamped(&self) -> Style {
        Style { a: clamp_rgb(self.a), b: clamp_rgb(self.b) }
    }

    /// Whether both colours are inside the floor already.
    pub fn is_readable(&self) -> bool {
        readable(self.a) && readable(self.b)
    }

    /// The A-B midpoint, mixed in OKLab, as sRGB.
    pub fn mid(&self) -> [u8; 3] {
        if self.is_solid() {
            return self.a;
        }
        let (a, b) = (oklab(self.a), oklab(self.b));
        from_oklab([(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5])
    }

    /// The palette index nearest the A-B midpoint (for the Bluetooth advert
    /// and anything that can show only a palette colour).
    pub fn nearest_palette(&self) -> u8 {
        nearest_palette_to(oklab(self.mid()), |_| true).unwrap_or(0)
    }

    /// Whether two styles are too alike to tell apart in a match: the OKLab
    /// distance between their A-B midpoints is under [`TOO_CLOSE`], or the
    /// ends, paired up whichever way round suits best, are both under it.
    pub fn too_close(&self, other: &Style) -> bool {
        let (ma, mb) = (self.mid_lab(), other.mid_lab());
        if dist(ma, mb) < TOO_CLOSE {
            return true;
        }
        let (a1, b1, a2, b2) = (oklab(self.a), oklab(self.b), oklab(other.a), oklab(other.b));
        let straight = dist(a1, a2).max(dist(b1, b2));
        let crossed = dist(a1, b2).max(dist(b1, a2));
        straight.min(crossed) < TOO_CLOSE
    }

    fn mid_lab(&self) -> [f32; 3] {
        let (a, b) = (oklab(self.a), oklab(self.b));
        [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5]
    }
}

/// The palette colour nearest `lab` (OKLab) among those `allow` accepts.
fn nearest_palette_to(lab: [f32; 3], allow: impl Fn(u8) -> bool) -> Option<u8> {
    (0..8u8)
        .filter(|&i| allow(i))
        .min_by(|&x, &y| dist(oklab(hex_rgb(PALETTE_HEX[x as usize])), lab).total_cmp(&dist(oklab(hex_rgb(PALETTE_HEX[y as usize])), lab)))
}

/// The palette colour (as a solid style) nearest `want` that is not too close
/// to any of `taken`. If every palette colour is too close to someone (for
/// example with all eight palette colours in use, or custom colours blocking
/// some), the one farthest from them all: the last seat gets the farthest
/// colour, which can still be close (magenta and coral are only 0.071 apart,
/// under the 0.10 limit). There is no better choice, so this is a limit of the
/// palette and not a bug.
pub fn nearest_free_palette(want: &Style, taken: &[Style]) -> Style {
    let lab = want.mid_lab();
    let free = |i: u8| !taken.iter().any(|t| Style::palette(i).too_close(t));
    if let Some(i) = nearest_palette_to(lab, free) {
        return Style::palette(i);
    }
    let gap = |i: u8| {
        let s = Style::palette(i);
        taken.iter().map(|t| dist(s.mid_lab(), t.mid_lab())).fold(f32::INFINITY, f32::min)
    };
    let best = (0..8u8).max_by(|&x, &y| gap(x).total_cmp(&gap(y)).then(y.cmp(&x))).unwrap_or(0);
    Style::palette(best)
}

// ---- colour maths (sRGB <-> OKLab / OKLCH) ----

fn to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// sRGB (8 bit) to OKLab `[L, a, b]`.
pub fn oklab(rgb: [u8; 3]) -> [f32; 3] {
    linear_to_oklab([to_linear(rgb[0]), to_linear(rgb[1]), to_linear(rgb[2])])
}

fn linear_to_oklab([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// OKLab to linear RGB (may fall outside 0..1: out of gamut).
fn oklab_to_linear([ll, a, b]: [f32; 3]) -> [f32; 3] {
    let l = (ll + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (ll - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (ll - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
}

/// OKLab `[L, a, b]` to sRGB (8 bit, clamped).
pub fn from_oklab(lab: [f32; 3]) -> [u8; 3] {
    let [r, g, b] = oklab_to_linear(lab);
    [from_linear(r), from_linear(g), from_linear(b)].map(|c| (c * 255.0 + 0.5) as u8)
}

fn dist(p: [f32; 3], q: [f32; 3]) -> f32 {
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
}

/// OKLCH `[L, C, h(degrees)]` of an sRGB colour.
pub fn oklch(rgb: [u8; 3]) -> [f32; 3] {
    let [l, a, b] = oklab(rgb);
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn lch_to_lab(l: f32, c: f32, h: f32) -> [f32; 3] {
    let r = h.to_radians();
    [l, c * r.cos(), c * r.sin()]
}

fn in_gamut(lab: [f32; 3]) -> bool {
    oklab_to_linear(lab).iter().all(|&c| (-0.0005..=1.0005).contains(&c))
}

/// The largest chroma that stays inside sRGB at lightness `l`, hue `h`.
pub fn max_chroma(l: f32, h: f32) -> f32 {
    let (mut lo, mut hi) = (0.0_f32, 0.4_f32);
    if in_gamut(lch_to_lab(l, hi, h)) {
        return hi;
    }
    for _ in 0..20 {
        let mid = (lo + hi) * 0.5;
        if in_gamut(lch_to_lab(l, mid, h)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// sRGB for OKLCH `(l, c, h)`, pulled into the sRGB gamut by lowering chroma
/// (never below the floor if the lightness can afford it: see [`clamp_rgb`]).
pub fn from_oklch(l: f32, c: f32, h: f32) -> [u8; 3] {
    from_oklab(lch_to_lab(l, c.min(max_chroma(l, h)), h))
}

fn readable(rgb: [u8; 3]) -> bool {
    let [l, c, _] = oklch(rgb);
    l >= MIN_LIGHTNESS && c >= MIN_CHROMA
}

/// Pull one colour inside the brightness floor. A colour that is already
/// inside is returned as it is.
pub fn clamp_rgb(rgb: [u8; 3]) -> [u8; 3] {
    if readable(rgb) {
        return rgb;
    }
    let [l, c, h] = oklch(rgb);
    // A grey has no hue; pick a calm cyan so it does not turn red.
    let h = if c < 0.002 { 200.0 } else { h };
    let mut l = l.max(LIFT_LIGHTNESS);
    let c = c.max(LIFT_CHROMA);
    // Bright colours cannot be both pale and chromatic: step the lightness
    // down until the gamut leaves room for the chroma floor.
    while max_chroma(l, h) < LIFT_CHROMA && l > LIFT_LIGHTNESS {
        l -= 0.005;
    }
    from_oklch(l, c, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_colours_are_inside_the_floor_and_unchanged() {
        for i in 0..8 {
            let s = Style::palette(i);
            assert!(s.is_readable(), "palette {i} is under the floor: {:?}", oklch(s.a));
            assert_eq!(s.clamped(), s);
        }
    }

    #[test]
    fn clamping_lifts_dark_and_grey_colours_and_is_idempotent() {
        for rgb in [[0, 0, 0], [5, 5, 20], [30, 30, 30], [128, 128, 128], [255, 255, 255], [0, 0, 255], [10, 60, 10], [255, 255, 0]] {
            let c = clamp_rgb(rgb);
            let [l, ch, _] = oklch(c);
            assert!(l >= MIN_LIGHTNESS - 0.0005 && ch >= MIN_CHROMA - 0.0005, "{rgb:?} -> {c:?} L {l} C {ch}");
            assert_eq!(clamp_rgb(c), c, "{rgb:?} is not stable");
        }
    }

    #[test]
    fn clamping_every_corner_of_the_cube_lands_inside() {
        for r in (0..=255).step_by(51) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(51) {
                    let c = clamp_rgb([r as u8, g as u8, b as u8]);
                    let [l, ch, _] = oklch(c);
                    assert!(l >= MIN_LIGHTNESS - 0.0005 && ch >= MIN_CHROMA - 0.0005, "{:?} -> {c:?} L {l} C {ch}", [r, g, b]);
                }
            }
        }
    }

    #[test]
    fn oklab_round_trips() {
        for rgb in [[0, 0, 0], [255, 255, 255], [34, 211, 238], [244, 114, 182], [10, 200, 50]] {
            assert_eq!(from_oklab(oklab(rgb)), rgb);
        }
    }

    #[test]
    fn close_means_midpoints_or_both_ends() {
        let cyan = Style::palette(0);
        assert!(cyan.too_close(&cyan));
        assert!(!cyan.too_close(&Style::palette(2)));
        // Same midpoint from different ends is close.
        let (a, b) = (hex_rgb(PALETTE_HEX[1]), hex_rgb(PALETTE_HEX[2]));
        assert!(Style::two(a, b).too_close(&Style::two(a, b)));
        // The ends can pair up either way round.
        assert!(Style::two(a, b).too_close(&Style::two(b, a)));
        // One end alike and the other far apart, with distant midpoints: not close.
        assert!(!Style::two(a, b).too_close(&Style::two(a, hex_rgb(PALETTE_HEX[4]))));
    }

    #[test]
    fn nearest_palette_of_a_palette_colour_is_itself() {
        for i in 0..8 {
            assert_eq!(Style::palette(i).nearest_palette(), i);
        }
    }

    #[test]
    fn only_magenta_and_coral_are_too_close_in_the_palette() {
        // A full lobby of eight palette colours cannot all be told apart by the 0.10 rule:
        // Magenta (1) and Coral (5) are 0.071 apart. `nearest_free_palette` falls back to
        // the farthest colour, which prefers an unused one, so eight seats still get eight colours.
        let mut close = vec![];
        for i in 0..8 {
            for j in (i + 1)..8 {
                if Style::palette(i).too_close(&Style::palette(j)) {
                    close.push((i, j));
                }
            }
        }
        assert_eq!(close, vec![(1, 5)]);
    }

    #[test]
    fn a_full_table_of_palette_colours_still_gives_eight_different_ones() {
        let mut taken: Vec<Style> = vec![];
        for _ in 0..8 {
            let got = nearest_free_palette(&Style::palette(1), &taken);
            assert!(!taken.contains(&got), "{got:?} given twice");
            taken.push(got);
        }
    }
}
