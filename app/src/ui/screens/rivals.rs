//! Local Duels against computer opponents.
use super::{game::GameScreen, solo::SoloScreen, solo_game::seed_of, Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::{rivals::{Records, Rival}, PracticeMatch};
use crate::render::Canvas;
use crate::ui::{theme, widgets::{self, ButtonStyle}};
use egui::{pos2, vec2, Align2, Color32, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Challenge {
    pub who: Rival,
}

impl Challenge {
    pub fn single(who: Rival) -> Self { Self { who } }

    pub fn play(self, ctx: &mut Ctx) -> Transition {
        let mut m = PracticeMatch::rival(self.who, &ctx.profile.name, ctx.profile.style, seed_of(ctx.opts));
        m.set_my_handicap(ctx.profile.handicap);
        m.set_autopilot(ctx.opts.autoplay);
        m.start();
        Transition::To(Box::new(GameScreen::rival(m, self, ctx.opts)))
    }

    pub(super) fn finish(self, ctx: &mut Ctx, won: Option<bool>) -> RivalsScreen {
        let records = match won {
            Some(win) if !ctx.opts.autoplay && ctx.opts.pilot.is_none() => Records::record(ctx.data_dir, self.who, win),
            _ => Records::load(ctx.data_dir),
        };
        RivalsScreen {
            page: Page::Result(self, won),
            records: Some(records.ok()),
        }
    }
}

#[derive(Clone, Copy)]
enum Page {
    List,
    Scout(Challenge),
    Result(Challenge, Option<bool>),
}

pub struct RivalsScreen {
    page: Page,
    // Outer None before the first update. Inner None on a read or write error.
    records: Option<Option<Records>>,
}

fn color(r: Rival) -> Color32 {
    match r {
        Rival::Wall => Color32::from_rgb(34, 211, 238),
        Rival::Sniper => Color32::from_rgb(244, 114, 182),
        Rival::Rusher => Color32::from_rgb(255, 147, 60),
    }
}

impl RivalsScreen {
    pub fn new() -> Self { Self { page: Page::List, records: None } }

    pub fn scout(c: Challenge) -> Self { Self { page: Page::Scout(c), records: None } }

    pub fn demo_result() -> Self {
        Self { page: Page::Result(Challenge::single(Rival::Sniper), Some(true)), records: Some(Some(Records::default().with_result(Rival::Sniper, true))) }
    }

    fn record_text(&self, who: Rival) -> String {
        match self.records.flatten() {
            Some(r) => {
                let row = r.get(who);
                format!("{} W · {} L", row.wins, row.losses)
            }
            None => "Record unavailable".into(),
        }
    }
}

/// The heading and the main button for the scout page (no result) or a result.
fn headline(who: Rival, result: Option<Option<bool>>) -> (&'static str, &'static str) {
    match result {
        None => (who.name(), "Play"),
        Some(None) => ("Draw", "Replay"),
        Some(Some(true)) => ("You won", "Rematch"),
        Some(Some(false)) => ("You lost", "Rematch"),
    }
}

impl Screen for RivalsScreen {
    fn kind(&self) -> ScreenKind { ScreenKind::Rivals }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.records.get_or_insert_with(|| Records::load(ctx.data_dir).ok());
        ctx.thumbs.take_taps();
        Transition::None
    }

    fn back(&mut self, _: &mut Ctx) -> Transition {
        if matches!(self.page, Page::List) {
            Transition::To(Box::new(SoloScreen::new()))
        } else {
            Transition::To(Box::new(Self::new()))
        }
    }

    fn draw(&mut self, _: &Ctx, _: &mut Canvas) {}

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let cx = vp.screen.x * 0.5;
        let width = (vp.screen.x - 32.0).min(390.0);
        let top = vp.insets.top + 70.0;
        let bottom = vp.screen.y - vp.insets.bottom.max(16.0) - 8.0;
        let block = |y, h| Rect::from_center_size(pos2(cx, y), vec2(width, h));
        let p = egui.layer_painter(egui::LayerId::background());
        let label = |y, text: &str, col| {
            p.text(pos2(cx, y), Align2::CENTER_CENTER, text, theme::ui_bold(13.0), col);
        };
        let mut back = false;
        let mut scout = None;
        let mut play = None;
        widgets::screen_area(egui, "rivals", |ui| {
            back = widgets::back_button(ui, &vp, "‹ Back");
            if matches!(self.page, Page::List) {
                p.text(pos2(cx, top), Align2::CENTER_CENTER, "RIVALS", theme::title(29.0), theme::TEXT);
                widgets::trial_badge(&p, pos2(cx, top + 30.0), width);
                label(top + 55.0, "Duels against the computer", theme::TEXT_DIM);
                label(top + 74.0, "An experiment. It may change or disappear.", theme::TEXT_DIM);
                let n = Rival::OFFERED.len() as f32;
                let space = bottom - (top + 98.0);
                let h = ((space - 12.0 * (n - 1.0)) / n).min(112.0);
                // Set down a little from the text on tall phones.
                let y0 = top + 98.0 + (space - h * n - 12.0 * (n - 1.0)) * 0.12;
                for (i, who) in Rival::OFFERED.into_iter().enumerate() {
                    let rect = block(y0 + h * 0.5 + (h + 12.0) * i as f32, h);
                    let hint = format!("{}   ·   {}", who.habit(), self.record_text(who));
                    if widgets::neon_button(ui, rect, who.name(), &format!("Computer · {}", who.name()), Some(&hint), ButtonStyle::Secondary(color(who)), true).clicked() {
                        scout = Some(Challenge::single(who));
                    }
                }
                return;
            }
            let (c, result) = match self.page {
                Page::Scout(c) => (c, None),
                Page::Result(c, outcome) => (c, Some(outcome)),
                Page::List => unreachable!(),
            };
            let (title, action) = headline(c.who, result);
            let col = color(c.who);
            // The mode and the badge, centred as one line.
            let mode = p.layout_no_wrap("Duel".to_owned(), theme::ui_bold(13.0), theme::TEXT_DIM);
            let pill = widgets::trial_badge_size(&p, width).x;
            let left = cx - (mode.size().x + 8.0 + pill) * 0.5;
            widgets::trial_badge(&p, pos2(left + mode.size().x + 8.0 + pill * 0.5, top), width);
            p.galley(pos2(left, top - mode.size().y * 0.5), mode, theme::TEXT_DIM);
            p.text(pos2(cx, top + 40.0), Align2::CENTER_CENTER, title.to_uppercase(), theme::title(26.0), col);
            let opponent = match result {
                Some(Some(win)) => format!("{} Computer · {}", if win { "Beat" } else { "Lost to" }, c.who.name()),
                _ => format!("Computer · {}", c.who.name()),
            };
            label(top + 75.0, &opponent, theme::TEXT);
            label(top + 102.0, &self.record_text(c.who), theme::TEXT_DIM);
            let y = (top + 146.0 + bottom - 186.0) * 0.5;
            let panel = block(y + 18.0, 90.0);
            p.rect_filled(panel, 14, theme::PANEL);
            label(y - 5.0, c.who.habit(), col);
            widgets::centered_text(&p, cx, y + 13.0, c.who.counter(), theme::body(14.0), theme::TEXT, width - 20.0);
            if widgets::neon_button(ui, block(bottom - 86.0, 60.0), "play", action, None, ButtonStyle::Primary(col), true).clicked() {
                play = Some(c);
            }
            if widgets::neon_button(ui, block(bottom - 22.0, 44.0), "list", "All rivals", None, ButtonStyle::Ghost, true).clicked() {
                back = true;
            }
        });
        if back || scout.is_some() || play.is_some() { ctx.audio.play(Sfx::UiTick); }
        if back { return self.back(ctx); }
        if let Some(c) = scout { self.page = Page::Scout(c); }
        if let Some(c) = play { return c.play(ctx); }
        Transition::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rivals_offer_a_replay_after_a_draw_and_a_rematch_after_a_decision() {
        for who in Rival::OFFERED {
            assert_eq!(headline(who, None), (who.name(), "Play"));
            assert_eq!(headline(who, Some(None)), ("Draw", "Replay"));
            assert_eq!(headline(who, Some(Some(true))), ("You won", "Rematch"));
            assert_eq!(headline(who, Some(Some(false))), ("You lost", "Rematch"));
        }
    }
}
