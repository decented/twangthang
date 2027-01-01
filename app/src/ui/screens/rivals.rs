//! Local computer Duels. League position belongs to the current run only.
use super::{game::GameScreen, solo::SoloScreen, solo_game::seed_of, Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::game::{rivals::{Records, Rival}, PracticeMatch};
use crate::render::Canvas;
use crate::ui::{theme, widgets::{self, ButtonStyle}};
use egui::{pos2, vec2, Align2, Color32, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Challenge {
    pub who: Rival,
    // Number of earlier wins. None is a single Duel.
    league: Option<u8>,
}

impl Challenge {
    pub fn single(who: Rival) -> Self { Self { who, league: None } }
    pub fn league() -> Self { Self { who: Rival::Wall, league: Some(0) } }

    fn next(self, won: bool) -> Option<Self> {
        let wins = self.league? + u8::from(won);
        let who = match self.who {
            Rival::Wall => Rival::Sniper,
            Rival::Sniper => Rival::Rusher,
            Rival::Rusher => return None,
        };
        Some(Self { who, league: Some(wins) })
    }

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
        Self { page: Page::Result(Challenge { who: Rival::Rusher, league: Some(1) }, Some(true)), records: Some(Some(Records::default().with_result(Rival::Rusher, true))) }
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

    fn detail(&self, c: Challenge, result: Option<Option<bool>>) -> (String, String, String, Challenge) {
        let round = Rival::ALL.iter().position(|&r| r == c.who).unwrap() + 1;
        let mode = c.league.map_or_else(|| "Single duel".to_owned(), |wins| format!("League · Round {round}/3 · {wins} won"));
        match result {
            None => (c.who.name().into(), mode, "Play".into(), c),
            Some(None) => ("Draw".into(), mode, "Replay".into(), c),
            Some(Some(won)) => {
                let title = if won { "You won" } else { "You lost" }.to_owned();
                match c.league {
                    None => (title, "Single duel".into(), "Rematch".into(), c),
                    Some(wins) => {
                        let n = wins + u8::from(won);
                        if let Some(next) = c.next(won) {
                            (title, format!("League · {round}/3 played · {n} won"), format!("Next · {}", next.who.name()), next)
                        } else {
                            let verdict = if n == 3 { "Clean sweep" } else if n == 2 { "League won" } else { "League over" };
                            (verdict.into(), format!("League · {n} W · {} L", 3 - n), "New league".into(), Challenge::league())
                        }
                    }
                }
            }
        }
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
                label(top + 29.0, "Local duels against the computer", theme::TEXT_DIM);
                let y0 = top + 53.0;
                let h = ((bottom - y0 - 30.0) / 4.0).min(96.0);
                for (i, who) in Rival::ALL.into_iter().enumerate() {
                    let rect = block(y0 + h * 0.5 + (h + 10.0) * i as f32, h);
                    let hint = format!("{}   ·   {}", who.habit(), self.record_text(who));
                    if widgets::neon_button(ui, rect, who.name(), &format!("Computer · {}", who.name()), Some(&hint), ButtonStyle::Secondary(color(who)), true).clicked() {
                        scout = Some(Challenge::single(who));
                    }
                }
                let league = block(y0 + h * 0.5 + (h + 10.0) * 3.0, h);
                if widgets::neon_button(ui, league, "league", "Short league", Some("Three duels · Win two for the title"), ButtonStyle::Primary(theme::GOLD), true).clicked() {
                    scout = Some(Challenge::league());
                }
                return;
            }
            let (c, result) = match self.page {
                Page::Scout(c) => (c, None),
                Page::Result(c, outcome) => (c, Some(outcome)),
                Page::List => unreachable!(),
            };
            let (title, mode, action, next) = self.detail(c, result);
            let col = color(c.who);
            label(top, &mode, theme::TEXT_DIM);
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
            let advancing = next.who != c.who && c.who != Rival::Rusher;
            let focus = if advancing { next.who } else { c.who };
            let tip = if advancing { format!("{} · {}", focus.name(), focus.habit()) } else { focus.habit().into() };
            label(y - 5.0, &tip, color(focus));
            widgets::centered_text(&p, cx, y + 13.0, focus.counter(), theme::body(14.0), theme::TEXT, width - 20.0);
            let sub = advancing.then_some("Computer duel");
            if widgets::neon_button(ui, block(bottom - 86.0, 60.0), "play", &action, sub, ButtonStyle::Primary(color(next.who)), true).clicked() {
                play = Some(next);
            }
            let exit = if c.league.is_some() && result.is_some() && c.who != Rival::Rusher { "Leave league" } else { "All rivals" };
            if widgets::neon_button(ui, block(bottom - 22.0, 44.0), "list", exit, None, ButtonStyle::Ghost, true).clicked() {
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
    fn rivals_league_plays_all_three_and_replays_a_draw() {
        let screen = RivalsScreen::new();
        for mask in 0_u8..8 {
            let mut c = Challenge::league();
            for (round, who) in Rival::ALL.into_iter().enumerate() {
                assert_eq!(c.who, who);
                assert_eq!(screen.detail(c, Some(None)).3, c);
                let won = mask & (1 << round) != 0;
                let (title, _, _, next) = screen.detail(c, Some(Some(won)));
                if round < 2 {
                    assert_eq!(next.league, Some(c.league.unwrap() + u8::from(won)));
                } else {
                    assert_eq!(title, match mask.count_ones() {
                        3 => "Clean sweep",
                        2 => "League won",
                        _ => "League over",
                    });
                    assert_eq!(next, Challenge::league());
                }
                c = next;
            }
            let single = Challenge::single(Rival::Sniper);
            let (_, _, action, next) = screen.detail(single, Some(Some(mask % 2 == 0)));
            assert_eq!(action, "Rematch");
            assert_eq!(next, single);
        }
    }
}
