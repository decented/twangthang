//! Linear-light colours for the HDR renderer, and the game palette.

/// Linear RGBA (the renderer works in linear light; values may exceed 1 for HDR glow).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub [f32; 4]);

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

impl Rgba {
    pub const WHITE: Rgba = Rgba([1.0, 1.0, 1.0, 1.0]);
    pub const TRANSPARENT: Rgba = Rgba([0.0, 0.0, 0.0, 0.0]);

    /// From an sRGB hex like `0x22d3ee`.
    pub fn hex(rgb: u32) -> Rgba {
        Rgba([
            srgb_to_linear((rgb >> 16) as u8),
            srgb_to_linear((rgb >> 8) as u8),
            srgb_to_linear(rgb as u8),
            1.0,
        ])
    }

    pub fn rgb(r: f32, g: f32, b: f32) -> Rgba {
        Rgba([r, g, b, 1.0])
    }

    /// Scale RGB (HDR intensity), keep alpha.
    pub fn intensity(self, k: f32) -> Rgba {
        let [r, g, b, a] = self.0;
        Rgba([r * k, g * k, b * k, a])
    }

    pub fn alpha(self, a: f32) -> Rgba {
        let [r, g, b, _] = self.0;
        Rgba([r, g, b, a.clamp(0.0, 1.0)])
    }

    pub fn lerp(self, o: Rgba, t: f32) -> Rgba {
        let t = t.clamp(0.0, 1.0);
        let mut out = [0.0; 4];
        for (i, v) in out.iter_mut().enumerate() {
            *v = self.0[i] + (o.0[i] - self.0[i]) * t;
        }
        Rgba(out)
    }

    /// Mix toward white by `t` (for white-hot cores).
    pub fn whiten(self, t: f32) -> Rgba {
        let a = self.0[3];
        self.lerp(Rgba::WHITE, t).alpha(a)
    }

    /// The sRGB 8-bit equivalent for egui (clamped, alpha kept).
    pub fn to_egui(self) -> egui::Color32 {
        fn enc(c: f32) -> u8 {
            let c = c.clamp(0.0, 1.0);
            let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0 + 0.5) as u8
        }
        let [r, g, b, a] = self.0;
        egui::Color32::from_rgba_unmultiplied(enc(r), enc(g), enc(b), (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
    }
}

/// The eight player colours, in slot-colour order: the quick picks.
pub const PLAYER_HEX: [u32; 8] = twang_session::style::PALETTE_HEX;

/// English names for the colour picker.
pub const PLAYER_COLOR_NAMES: [&str; 8] = ["Cyan", "Magenta", "Lime", "Amber", "Violet", "Coral", "Mint", "Sky"];

pub use twang_session::Style;

/// Linear RGBA of an sRGB triple.
pub fn rgb_rgba(c: [u8; 3]) -> Rgba {
    Rgba::hex(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32)
}

fn rgb_egui(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// Relative luminance (linear, Rec. 709) of an sRGB triple.
fn luminance(c: [u8; 3]) -> f32 {
    let l = rgb_rgba(c).0;
    0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
}

/// How the app reads a player's [`Style`]: one place for every "which colour here".
///
/// - the band and ball use the two ends (`a_rgba`, `b_rgba`, `at`);
/// - a gradient strip or chip runs A to B (`a_egui`, `b_egui`);
/// - where only one colour fits (a dot, an outline, a glow) use `mid_*`, the A-B midpoint;
/// - name text uses `text_egui`, whichever end reads better on the dark background.
pub trait StyleColors {
    fn a_rgba(&self) -> Rgba;
    fn b_rgba(&self) -> Rgba;
    /// The gradient at `t` (0 = A, 1 = B), mixed in linear light.
    fn at(&self, t: f32) -> Rgba;
    /// The A-B midpoint (the colour itself for a solid style).
    fn mid_rgba(&self) -> Rgba;
    fn a_egui(&self) -> egui::Color32;
    fn b_egui(&self) -> egui::Color32;
    fn mid_egui(&self) -> egui::Color32;
    /// The end with the better contrast against the dark background (the brighter one).
    fn text_egui(&self) -> egui::Color32;
}

impl StyleColors for Style {
    fn a_rgba(&self) -> Rgba {
        rgb_rgba(self.a)
    }
    fn b_rgba(&self) -> Rgba {
        rgb_rgba(self.b)
    }
    fn at(&self, t: f32) -> Rgba {
        if self.is_solid() {
            self.a_rgba()
        } else {
            self.a_rgba().lerp(self.b_rgba(), t)
        }
    }
    fn mid_rgba(&self) -> Rgba {
        self.at(0.5)
    }
    fn a_egui(&self) -> egui::Color32 {
        rgb_egui(self.a)
    }
    fn b_egui(&self) -> egui::Color32 {
        rgb_egui(self.b)
    }
    fn mid_egui(&self) -> egui::Color32 {
        if self.is_solid() {
            rgb_egui(self.a)
        } else {
            self.mid_rgba().to_egui()
        }
    }
    fn text_egui(&self) -> egui::Color32 {
        // Both ends are above the brightness floor, so the brighter one has the more contrast.
        if luminance(self.a) >= luminance(self.b) {
            rgb_egui(self.a)
        } else {
            rgb_egui(self.b)
        }
    }
}

/// Player colour `i` (wraps): the palette colour as a linear colour. Older call
/// sites that know only a palette index; new code uses a [`Style`].
pub fn player(i: u8) -> Rgba {
    Rgba::hex(PLAYER_HEX[i as usize % 8])
}

/// Player colour as egui sRGB (a palette index; see [`player`]).
pub fn player_egui(i: u8) -> egui::Color32 {
    Style::palette(i).a_egui()
}

/// Space background base colour `#05060f`.
pub const SPACE_HEX: u32 = 0x05060f;
/// Danger / power red.
pub const DANGER_HEX: u32 = 0xff3b4e;
/// Warm white for hot cores.
pub const HOT_HEX: u32 = 0xfff4e0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_through_linear() {
        for h in PLAYER_HEX {
            let c = Rgba::hex(h).to_egui();
            assert_eq!(c, player_egui(PLAYER_HEX.iter().position(|&x| x == h).unwrap() as u8));
        }
    }

    #[test]
    fn a_solid_style_reads_as_its_colour_everywhere() {
        let s = Style::palette(3);
        assert_eq!(s.a_rgba(), s.b_rgba());
        assert_eq!(s.mid_rgba(), player(3));
        assert_eq!(s.mid_egui(), player_egui(3));
        assert_eq!(s.text_egui(), player_egui(3));
        assert_eq!(s.at(0.37), player(3));
    }

    #[test]
    fn a_two_colour_style_blends_ends_and_picks_the_brighter_for_text() {
        let s = Style::two([255, 200, 40], [100, 120, 255]);
        let near = |x: Rgba, y: Rgba| x.0.iter().zip(y.0.iter()).all(|(p, q)| (p - q).abs() < 1e-5);
        assert!(near(s.at(0.0), s.a_rgba()));
        assert!(near(s.at(1.0), s.b_rgba()));
        assert_eq!(s.text_egui(), s.a_egui(), "the yellow end is brighter");
        assert_eq!(s.flipped().text_egui(), s.a_egui(), "whichever way round");
        let m = s.mid_rgba().0;
        assert!(m[0] > s.b_rgba().0[0] && m[0] < s.a_rgba().0[0]);
    }

    #[test]
    fn the_palette_is_the_sessions_palette() {
        for i in 0..8u8 {
            assert_eq!(Style::palette(i).a_rgba(), player(i));
        }
    }
}
