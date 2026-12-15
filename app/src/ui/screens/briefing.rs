//! The card in front of a Climb level: what this one asks for, how to do it and what is on the
//! field, before the countdown starts. Some levels are a match and some are a task, so each says
//! which it is. The map's Play and the result card's "Level N" show it; a retry goes straight in
//! (the countdown still carries the one-line goal).

use super::Ctx;
use crate::game::solo::{self, Sector, Stage};
use crate::ui::{theme, widgets};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};

/// What the card says about a level.
#[derive(Clone, Debug, PartialEq)]
pub struct Briefing {
    level: usize,
    /// "MATCH", "BOSS · THE TANGLE", "OFF THE WALL".
    pub title: String,
    /// What to do, in a sentence.
    pub goal: String,
    /// How to do it (a task), or what is on the field (a match). May be empty.
    pub how: String,
    /// What is new here. May be empty.
    pub new: &'static str,
    /// What three stars take.
    pub stars: String,
}

/// What a match level asks for, in one line.
pub fn match_goal(n: usize) -> String {
    let Some(m) = solo::level(n).as_match() else { return String::new() };
    let times = match m.bot_lives {
        1 => "once".to_string(),
        k => format!("{k} times"),
    };
    if m.bots == 1 {
        format!("Get the ball past the bot {times}")
    } else {
        format!("Knock out all {} bots: each is out when the ball gets past it {times}", m.bots)
    }
}

impl Briefing {
    /// The card of level `n`.
    pub fn of(n: usize) -> Briefing {
        let lv = solo::level(n);
        match &lv.stage {
            Stage::Match(m) => {
                let field = super::climb::field_text(n);
                Briefing {
                    level: n,
                    title: solo::boss_name(n).map_or("MATCH".to_string(), |b| format!("BOSS · {}", b.to_uppercase())),
                    goal: format!("{}. You have {} lives.", match_goal(n), m.lives),
                    how: if field.is_empty() { String::new() } else { format!("On the field: {field}.") },
                    new: lv.new,
                    stars: "3 stars: let nothing past you".to_string(),
                }
            }
            Stage::Challenge(c) => Briefing {
                level: n,
                title: c.kind.name().to_uppercase(),
                goal: format!("{}.", c.goal_line()),
                how: format!("How: {}", c.kind.how()),
                new: lv.new,
                stars: match c.par_at(0) {
                    Some(par) => format!("3 stars: no mistakes, done in {:.0} s", par.ceil()),
                    None => "3 stars: lose no ball. You have 3 lives.".to_string(),
                },
            },
        }
    }

    /// Draw the card over the (waiting) field. True once Start is tapped.
    pub fn show(&self, egui: &egui::Context, ctx: &Ctx) -> bool {
        let vp = ctx.viewport;
        let (w, h) = (vp.screen.x, vp.screen.y);
        let sector = Sector::of(self.level);
        let hex = sector.accent();
        let accent = Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let p = egui.layer_painter(egui::LayerId::background());
        p.rect_filled(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w, h)), 0.0, Color32::from_rgba_premultiplied(3, 4, 12, 225));
        let cw = (w - 40.0).min(380.0);
        let inner = cw - 48.0;
        // Measure first: the card is as tall as its words.
        let blocks = [
            (self.goal.as_str(), theme::ui_bold(18.0), theme::TEXT),
            (self.how.as_str(), theme::body(14.5), theme::TEXT_DIM),
            (self.new, theme::body(13.5), accent),
            (self.stars.as_str(), theme::ui_medium(13.0), theme::GOLD),
        ];
        const GAP: f32 = 14.0;
        const HEAD: f32 = 100.0;
        const FOOT: f32 = 92.0;
        let body: f32 = blocks
            .iter()
            .filter(|b| !b.0.is_empty())
            .map(|(t, f, c)| p.layout(t.to_string(), f.clone(), *c, inner).size().y + GAP)
            .sum();
        let card = egui::Rect::from_center_size(Pos2::new(w * 0.5, h * 0.47), egui::vec2(cw, HEAD + body + FOOT));
        p.rect(card, 22.0, Color32::from_rgba_premultiplied(7, 9, 24, 250), Stroke::new(1.5_f32, accent), StrokeKind::Inside);
        let cx = card.center().x;
        p.text(Pos2::new(cx, card.min.y + 28.0), Align2::CENTER_CENTER, format!("{} · LEVEL {}", sector.name(), self.level), theme::ui_bold(12.5), accent);
        widgets::spaced_fit(&p, Pos2::new(cx, card.min.y + 60.0), &self.title, theme::title, 24.0, 14.0, 2.0, theme::TEXT, inner);
        let mut y = card.min.y + HEAD - 10.0;
        for (text, font, col) in blocks.into_iter().filter(|b| !b.0.is_empty()) {
            y += widgets::centered_text(&p, cx, y, text, font, col, inner) + GAP;
        }
        let mut start = false;
        widgets::screen_area(egui, "climb-briefing", |ui| {
            let btn = egui::Rect::from_center_size(Pos2::new(cx, card.max.y - 46.0), egui::vec2(inner, 54.0));
            start = widgets::neon_button(ui, btn, "briefing-start", "Start", None, widgets::ButtonStyle::Primary(accent), true).clicked();
        });
        start
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::solo::LEVEL_COUNT;

    #[test]
    fn every_level_says_what_to_do() {
        for n in 1..=LEVEL_COUNT {
            let b = Briefing::of(n);
            assert!(b.goal.len() > 20 && b.goal.ends_with('.'), "level {n}: {}", b.goal);
            assert!(!b.title.is_empty() && b.stars.starts_with("3 stars"), "level {n}");
            assert_eq!(b.how.starts_with("How:"), solo::level(n).is_challenge(), "level {n}: {}", b.how);
        }
        assert_eq!(Briefing::of(1).goal, "Get the ball past the bot once. You have 3 lives.");
        assert!(Briefing::of(20).goal.starts_with("Knock out all 3 bots"));
        assert!(Briefing::of(23).goal.contains("side wall") && Briefing::of(28).goal.contains("rock"));
    }
}
