//! "Your name": the name other players see while this one is not signed in.
//! Nearby games show it (a guest has nothing else to be known by), and the
//! signed-out PROFILE card in Settings has it too.

use super::theme;
use crate::platform::data_dir::Profile;
use egui::{Pos2, Stroke, StrokeKind};
use twang_session::proto::{clean_name, MAX_NAME_CHARS};

/// How tall the field is drawn.
pub const HEIGHT: f32 = 42.0;

/// How round its corners are.
const RADIUS: u8 = 10;

/// The name of someone who never set one.
fn unset() -> String {
    clean_name("")
}

/// The field's text for this profile: empty (so the hint shows) until a name is set.
fn text_for(profile_name: &str) -> String {
    if profile_name.trim() == unset() {
        String::new()
    } else {
        clean_name(profile_name)
    }
}

/// Keep what was typed as the profile's name, cleaned as others will see it;
/// nothing typed is the default name.
pub fn set(profile: &mut Profile, typed: &str) {
    profile.name = clean_name(&super::who::plain(typed));
}

/// The field's own text while its screen is open.
#[derive(Default)]
pub struct NameField {
    text: Option<String>,
}

impl NameField {
    /// Draw the field in `r`. `Some`: what is typed now, just changed (pass it to [`set`]).
    pub fn show(&mut self, ui: &mut egui::Ui, r: egui::Rect, profile_name: &str) -> Option<String> {
        let text = self.text.get_or_insert_with(|| text_for(profile_name));
        let hint = format!("{} (tap to change)", unset());
        let label = ui.painter().layout_no_wrap("Your name".into(), theme::ui_medium(13.0), theme::TEXT_DIM);
        let (label_w, label_h) = (label.size().x, label.size().y);
        let edit = egui::TextEdit::singleline(text)
            .id(egui::Id::new("your-name"))
            .hint_text(egui::RichText::new(hint).font(theme::body(14.0)).color(theme::TEXT_DIM))
            .font(theme::ui_medium(15.0))
            .text_color(theme::TEXT)
            // Its own background, as round as the border drawn over it.
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: (label_w + 24.0) as i8, right: 10, top: 10, bottom: 10 }).corner_radius(RADIUS).fill(theme::PANEL))
            .vertical_align(egui::Align::Center)
            .min_size(r.size())
            .desired_width(r.width())
            .char_limit(MAX_NAME_CHARS);
        let resp = ui.put(r, edit);
        ui.painter().galley(Pos2::new(r.min.x + 12.0, r.center().y - label_h * 0.5), label, theme::TEXT_DIM);
        let (width, col) = if resp.has_focus() { (1.6_f32, theme::ACCENT) } else { (1.0, theme::PANEL_EDGE) };
        ui.painter().rect_stroke(r, RADIUS, Stroke::new(width, col), StrokeKind::Inside);
        resp.changed().then(|| text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_name_is_kept_as_others_will_see_it_and_an_empty_one_is_the_default() {
        let mut p = Profile::default();
        assert_eq!(text_for(&p.name), "", "never set: the hint shows");
        set(&mut p, "  Ria\u{202e} ");
        assert_eq!(p.name, "Ria");
        assert_eq!(text_for(&p.name), "Ria");
        set(&mut p, "Bartholomew12345");
        assert_eq!(p.name.chars().count(), MAX_NAME_CHARS);
        set(&mut p, "Ria \u{2714}");
        assert_eq!(p.name, "Ria", "no mark of its own");
        set(&mut p, "   ");
        assert_eq!(p.name, Profile::default().name);
    }
}
