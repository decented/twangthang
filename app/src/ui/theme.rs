//! egui look: bundled OFL fonts (Orbitron for titles/numbers, Exo 2 for UI)
//! and the neon-space style.

use egui::epaint::text::VariationCoords;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak};
use std::sync::Arc;

static ORBITRON: &[u8] = include_bytes!("../../assets/fonts/orbitron/Orbitron-VariableFont_wght.ttf");
static EXO2: &[u8] = include_bytes!("../../assets/fonts/exo2/Exo2-VariableFont_wght.ttf");

/// Font family names.
pub const ORBITRON_BOLD: &str = "orbitron-bold";
pub const ORBITRON_BLACK: &str = "orbitron-black";
pub const EXO_BOLD: &str = "exo-bold";
pub const EXO_MEDIUM: &str = "exo-medium";
pub const EXO_HEAVY: &str = "exo-heavy";

// Text colours (sRGB).
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEC, 0xFF);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x9A, 0xA3, 0xC7);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x5E, 0x66, 0x8C);
pub const PANEL: Color32 = Color32::from_rgba_premultiplied(9, 11, 28, 225);
pub const PANEL_EDGE: Color32 = Color32::from_rgb(0x2A, 0x30, 0x5C);
pub const ACCENT: Color32 = Color32::from_rgb(0x22, 0xD3, 0xEE);
pub const DANGER: Color32 = Color32::from_rgb(0xFF, 0x4D, 0x5E);
pub const GOLD: Color32 = Color32::from_rgb(0xFB, 0xBF, 0x24);

fn weighted(bytes: &'static [u8], wght: f32) -> Arc<FontData> {
    Arc::new(FontData::from_static(bytes).tweak(FontTweak { coords: VariationCoords::new([(b"wght", wght)]), ..FontTweak::default() }))
}

/// Font definitions with the bundled fonts (no egui default fonts needed).
pub fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    f.font_data.insert("orbitron-700".into(), weighted(ORBITRON, 700.0));
    f.font_data.insert("orbitron-900".into(), weighted(ORBITRON, 900.0));
    f.font_data.insert("exo-500".into(), weighted(EXO2, 500.0));
    f.font_data.insert("exo-700".into(), weighted(EXO2, 700.0));
    f.font_data.insert("exo-600".into(), weighted(EXO2, 600.0));
    f.font_data.insert("exo-800".into(), weighted(EXO2, 800.0));
    let fallback: Vec<String> = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let fam = |first: &str| -> Vec<String> {
        let mut v = vec![first.to_string()];
        v.extend(fallback.iter().cloned());
        v
    };
    f.families.insert(FontFamily::Proportional, fam("exo-500"));
    f.families.insert(FontFamily::Name(ORBITRON_BOLD.into()), fam("orbitron-700"));
    f.families.insert(FontFamily::Name(ORBITRON_BLACK.into()), fam("orbitron-900"));
    f.families.insert(FontFamily::Name(EXO_BOLD.into()), fam("exo-700"));
    f.families.insert(FontFamily::Name(EXO_MEDIUM.into()), fam("exo-600"));
    f.families.insert(FontFamily::Name(EXO_HEAVY.into()), fam("exo-800"));
    f
}

pub fn title(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ORBITRON_BLACK.into()))
}

pub fn numbers(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ORBITRON_BOLD.into()))
}

pub fn ui_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(EXO_BOLD.into()))
}

pub fn ui_medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(EXO_MEDIUM.into()))
}

/// Small numeric values (scores, stats): Exo 2 ExtraBold. Orbitron's zero
/// reads as an empty box at small sizes, so Orbitron is kept for the timer,
/// countdown and titles.
pub fn stat(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(EXO_HEAVY.into()))
}

pub fn body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Orbitron draws `0` with a slash; its `O` is the clean rounded zero the
/// design wants. Use this for any number set in Orbitron.
pub fn digits(s: &str) -> String {
    s.replace('0', "O")
}

/// Install fonts and style on a context.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    let mut style = egui::Style { visuals: egui::Visuals::dark(), ..Default::default() };
    style.visuals.panel_fill = Color32::TRANSPARENT;
    style.visuals.window_fill = PANEL;
    style.visuals.override_text_color = Some(TEXT);
    style.spacing.interact_size.y = 44.0;
    style.spacing.button_padding = egui::vec2(14.0, 10.0);
    style.interaction.selectable_labels = false;
    ctx.set_global_style(style);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_load_and_lay_out_text() {
        let ctx = egui::Context::default();
        install(&ctx);
        ctx.begin_pass(egui::RawInput::default());
        let g = ctx.fonts_mut(|f| f.layout_no_wrap("TWANG 3:00".into(), title(40.0), TEXT));
        let width = g.size().x;
        let _ = ctx.end_pass();
        assert!(width > 100.0, "title laid out at {width}");
    }
}
