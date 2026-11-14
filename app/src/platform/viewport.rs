//! Screen layout: safe-area insets, the HUD strip and the letterboxed field.
//!
//! All sizes are in logical points (egui points == Android dp). The field is
//! 1 x 2 units with y pointing up; on screen y points down.

use twang_core::Vec2;

/// Field size in units.
pub const FIELD_W: f32 = 1.0;
/// Field height in units.
pub const FIELD_H: f32 = 2.0;

/// Safe-area padding in points (status bar, notch, gesture bar).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

impl Insets {
    pub const ZERO: Insets = Insets { top: 0.0, bottom: 0.0, left: 0.0, right: 0.0 };

    /// About 32 px safe-area padding at the top. Android may report more
    /// through WindowInsets later; the desktop build mimics a phone.
    pub fn phone_default() -> Insets {
        Insets { top: 32.0, bottom: 0.0, left: 0.0, right: 0.0 }
    }
}

/// Axis-aligned rectangle in screen points (y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub min: Vec2,
    pub max: Vec2,
}

impl Rect {
    pub fn from_min_size(min: Vec2, size: Vec2) -> Rect {
        Rect { min, max: min + size }
    }
    pub fn width(&self) -> f32 {
        self.max.x - self.min.x
    }
    pub fn height(&self) -> f32 {
        self.max.y - self.min.y
    }
    pub fn size(&self) -> Vec2 {
        self.max - self.min
    }
    pub fn center(&self) -> Vec2 {
        (self.min + self.max) * 0.5
    }
    pub fn contains(&self, p: Vec2) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }
    pub fn to_egui(self) -> egui::Rect {
        egui::Rect::from_min_max(egui::pos2(self.min.x, self.min.y), egui::pos2(self.max.x, self.max.y))
    }
}

/// Where everything goes on screen this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Logical screen size in points.
    pub screen: Vec2,
    /// Physical pixels per point.
    pub ppp: f32,
    pub insets: Insets,
    /// The HUD strip (between the top inset and the field).
    pub hud: Rect,
    /// The letterboxed 1x2 field.
    pub field: Rect,
}

impl Viewport {
    /// Lay out a screen of `screen` points: the HUD strip of `hud_h` points sits
    /// under the top inset, and the 1x2 field is fitted (letterboxed, centred
    /// horizontally, bottom-aligned so the goal shield is the bottom of the
    /// screen) into what is left. `hud_h = 0` gives the field the whole screen.
    pub fn new(screen: Vec2, ppp: f32, insets: Insets, hud_h: f32) -> Viewport {
        let screen = screen.max(Vec2::splat(1.0));
        let top = insets.top + hud_h;
        let avail = Vec2::new(
            (screen.x - insets.left - insets.right).max(1.0),
            (screen.y - top - insets.bottom).max(1.0),
        );
        let scale = (avail.x / FIELD_W).min(avail.y / FIELD_H);
        let size = Vec2::new(FIELD_W * scale, FIELD_H * scale);
        let min = Vec2::new(insets.left + (avail.x - size.x) * 0.5, screen.y - insets.bottom - size.y);
        let field = Rect::from_min_size(min, size);
        // On a tall phone the field is width-limited, so the HUD gets the slack.
        let hud = Rect { min: Vec2::new(0.0, insets.top), max: Vec2::new(screen.x, field.min.y.max(insets.top)) };
        Viewport { screen, ppp, insets, hud, field }
    }

    /// Points per field unit.
    pub fn scale(&self) -> f32 {
        self.field.width() / FIELD_W
    }

    /// Field coordinates (y up) to screen points (y down).
    pub fn to_screen(&self, p: Vec2) -> Vec2 {
        let s = self.scale();
        Vec2::new(self.field.min.x + p.x * s, self.field.max.y - p.y * s)
    }

    /// Screen points to field coordinates. Points outside the field map
    /// outside 0..1 / 0..2; the sim clamps thumbs into the field and touch zone.
    pub fn to_field(&self, s: Vec2) -> Vec2 {
        let k = self.scale();
        Vec2::new((s.x - self.field.min.x) / k, (self.field.max.y - s.y) / k)
    }

    /// Physical pixel size of the screen.
    pub fn physical(&self) -> (u32, u32) {
        ((self.screen.x * self.ppp).round().max(1.0) as u32, (self.screen.y * self.ppp).round().max(1.0) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn full_screen_field_maps_corners() {
        let v = Viewport::new(Vec2::new(450.0, 900.0), 1.0, Insets::ZERO, 0.0);
        assert!(close(v.to_screen(Vec2::new(0.0, 0.0)), Vec2::new(0.0, 900.0)));
        assert!(close(v.to_screen(Vec2::new(1.0, 2.0)), Vec2::new(450.0, 0.0)));
        assert!((v.scale() - 450.0).abs() < 1e-3);
    }

    #[test]
    fn hud_strip_letterboxes_field_centred_and_bottom_aligned() {
        let v = Viewport::new(Vec2::new(450.0, 900.0), 2.0, Insets::phone_default(), 120.0);
        // 900 - 32 - 120 = 748 tall -> 374 wide, centred.
        assert!((v.field.height() - 748.0).abs() < 1e-3);
        assert!((v.field.width() - 374.0).abs() < 1e-3);
        assert!((v.field.min.x - 38.0).abs() < 1e-3);
        assert!((v.field.max.y - 900.0).abs() < 1e-3);
        assert!(v.hud.max.y <= v.field.min.y + 1e-3);
        assert_eq!(v.physical(), (900, 1800));
    }

    #[test]
    fn wide_screen_letterboxes_horizontally() {
        let v = Viewport::new(Vec2::new(1600.0, 900.0), 1.0, Insets::ZERO, 0.0);
        assert!((v.field.height() - 900.0).abs() < 1e-3);
        assert!((v.field.center().x - 800.0).abs() < 1e-3);
    }

    #[test]
    fn round_trip_screen_field() {
        let v = Viewport::new(Vec2::new(412.0, 915.0), 2.625, Insets::phone_default(), 100.0);
        for p in [Vec2::new(0.1, 0.2), Vec2::new(0.9, 1.9), Vec2::new(0.5, 1.0), Vec2::new(-0.2, 0.1)] {
            assert!(close(v.to_field(v.to_screen(p)), p), "{p:?}");
        }
        // A touch in the side bar lands outside 0..1 (the sim clamps it).
        let side = v.to_field(Vec2::new(1.0, 900.0));
        assert!(side.x < 0.0 && side.y > 0.0);
    }
}
