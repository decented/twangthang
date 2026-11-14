//! More games: the other games built on the kit, from the catalog in
//! [`crate::games`]. Each card has an icon, a name, one line about the game and
//! one button: Get, Open, Update, or a disabled Coming soon.
//!
//! Opens from Home and from Settings (UPDATES). The release lookup starts when
//! this screen opens and not before; leaving stops a download that is still
//! arriving. Nothing is remembered about which games were looked at or
//! installed (docs/KIT.md, "Games catalog").

use super::home::HomeScreen;
use super::settings::SettingsScreen;
use super::{Ctx, Screen, ScreenKind, Transition};
use crate::audio::Sfx;
use crate::games::{CardButton, CardView, GameEntry, Games, Tone};
use crate::render::Canvas;
use crate::ui::theme;
use crate::ui::widgets::{self, ButtonStyle};
use egui::{Align2, Color32, Pos2, Stroke, StrokeKind};
use std::collections::HashMap;

/// Where Back goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Return {
    Home,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoreGamesAction {
    Back,
    /// The button of card `i`.
    Tap(usize),
}

pub struct MoreGamesScreen {
    ret: Return,
    games: Games,
    t: f32,
    /// The lookup starts on the first frame, and only if this is not a staged demo.
    started: bool,
    icons: HashMap<&'static str, Option<egui::TextureHandle>>,
}

const ICON: f32 = 52.0;
const PAD: f32 = 14.0;
const BUTTON_H: f32 = 42.0;

fn tone_color(t: Tone) -> Color32 {
    match t {
        Tone::Dim => theme::TEXT_DIM,
        Tone::Accent => theme::ACCENT,
        Tone::Gold => theme::GOLD,
        Tone::Danger => theme::DANGER,
    }
}

fn tint_color(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// A bundled PNG as an egui image (8-bit RGBA only; anything else shows the letter tile).
fn decode_icon(bytes: &[u8]) -> Option<egui::ColorImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || buf.len() < w * h * 4 {
        return None;
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &buf[..w * h * 4]))
}

impl MoreGamesScreen {
    pub fn new(ret: Return) -> MoreGamesScreen {
        MoreGamesScreen { ret, games: Games::new(), t: 0.0, started: false, icons: HashMap::new() }
    }

    /// Four cards in four states, no network, no files (screenshots and layout checks). The kit's
    /// staging methods exist on desktop builds only (its `testing` feature), so on Android this is
    /// the real screen.
    #[cfg(not(target_os = "android"))]
    pub fn demo(ret: Return) -> MoreGamesScreen {
        MoreGamesScreen { ret, games: demo_games(), t: 0.0, started: true, icons: HashMap::new() }
    }

    #[cfg(target_os = "android")]
    pub fn demo(ret: Return) -> MoreGamesScreen {
        MoreGamesScreen::new(ret)
    }

    pub fn games(&self) -> &Games {
        &self.games
    }

    /// What a button does. Kept free of egui so tests can drive it.
    pub fn act(&mut self, a: MoreGamesAction, ctx: &mut Ctx) -> Transition {
        match a {
            MoreGamesAction::Back => {
                self.games.release(&ctx.online.updates, &mut *ctx.online.platform);
                match self.ret {
                    Return::Home => Transition::To(Box::new(HomeScreen::new())),
                    Return::Settings => Transition::To(Box::new(SettingsScreen::new())),
                }
            }
            MoreGamesAction::Tap(i) => {
                self.games.tap(i, &mut ctx.online.updates, &mut *ctx.online.platform);
                Transition::None
            }
        }
    }

    fn icon(&mut self, egui: &egui::Context, e: &GameEntry) -> Option<egui::TextureId> {
        let slot = self.icons.entry(e.package).or_insert_with(|| decode_icon(e.icon).map(|img| egui.load_texture(format!("game-icon-{}", e.package), img, egui::TextureOptions::LINEAR)));
        slot.as_ref().map(|t| t.id())
    }
}

impl Screen for MoreGamesScreen {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn kind(&self) -> ScreenKind {
        ScreenKind::MoreGames
    }

    fn back(&mut self, ctx: &mut Ctx) -> Transition {
        self.act(MoreGamesAction::Back, ctx)
    }

    fn release(&mut self, ctx: &mut Ctx) {
        self.games.release(&ctx.online.updates, &mut *ctx.online.platform);
    }

    fn update(&mut self, ctx: &mut Ctx) -> Transition {
        self.t += ctx.dt;
        ctx.thumbs.take_taps();
        if !self.started {
            self.started = true;
            let relays = ctx.online.updates.check_relays();
            self.games.begin(&relays, ctx.online.updates.enabled);
        }
        self.games.tick(ctx.dt, &mut *ctx.online.platform);
        Transition::None
    }

    fn draw(&mut self, ctx: &Ctx, canvas: &mut Canvas) {
        let w = ctx.viewport.screen.x;
        canvas.glow(twang_core::Vec2::new(w * 0.5, ctx.viewport.insets.top + 30.0), 150.0, crate::render::color::Rgba::hex(0x7c3aed).intensity(0.1));
    }

    fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) -> Transition {
        let vp = ctx.viewport;
        let (w, h, top) = (vp.screen.x, vp.screen.y, vp.insets.top);
        let p = egui.layer_painter(egui::LayerId::background());
        let back = widgets::back_rect(&vp);
        widgets::header_title(&p, w, top + 25.0, "MORE GAMES", 22.0, 2.5, back.max.x, w - 14.0);
        let sub_y = top + 66.0;
        let cards = self.games.cards(&ctx.online.updates);
        // One line under the title: where the lookup stands, or what this is.
        match (self.games.note(), self.games.status_line()) {
            (Some(n), _) => {
                widgets::text_choice(&p, Pos2::new(16.0, sub_y), &[n], theme::body(12.5), theme::GOLD, w - 32.0);
            }
            (None, Some((t, tone))) => {
                p.text(Pos2::new(w * 0.5, sub_y), Align2::CENTER_CENTER, t, theme::ui_medium(14.0), tone_color(tone));
            }
            (None, None) => {
                p.text(Pos2::new(w * 0.5, sub_y), Align2::CENTER_CENTER, "Other games built on the same kit", theme::ui_medium(14.0), theme::TEXT_DIM);
            }
        }
        let icons: Vec<Option<egui::TextureId>> = cards.iter().map(|c| self.icon(egui, &c.entry)).collect();
        let mut act = None;
        widgets::screen_area(egui, "more-games-top", |ui| {
            if widgets::back_button(ui, &vp, "‹ Back") {
                act = Some(MoreGamesAction::Back);
            }
        });
        let body = egui::Rect::from_min_max(Pos2::new(0.0, top + 88.0), Pos2::new(w, h));
        widgets::scroll_region(egui, "more-games-body", body, |ui| {
            let cw = w - 32.0;
            for (i, c) in cards.iter().enumerate() {
                if let Some(a) = card(ui, w, cw, i, c, icons[i]) {
                    act = Some(a);
                }
                ui.add_space(12.0);
            }
            ui.add_space(24.0);
        });
        if let Some(a) = act {
            ctx.audio.play(Sfx::UiTick);
            return self.act(a, ctx);
        }
        Transition::None
    }
}

/// One card: icon, name and blurb on top, then the status line, the progress
/// bar while bytes arrive, and the one full-width button.
fn card(ui: &mut egui::Ui, w: f32, cw: f32, i: usize, c: &CardView, icon: Option<egui::TextureId>) -> Option<MoreGamesAction> {
    let text_w = cw - PAD * 2.0 - ICON - 12.0;
    let name_g = ui.painter().layout(c.entry.name.to_string(), theme::ui_bold(17.0), theme::TEXT, text_w);
    let blurb_g = ui.painter().layout(c.entry.blurb.to_string(), theme::body(12.5), theme::TEXT_DIM, text_w);
    let line_g = c.line.as_ref().map(|(m, tone)| ui.painter().layout(m.clone(), theme::body(12.5), tone_color(*tone), cw - PAD * 2.0));
    let head = ICON.max(name_g.size().y + 4.0 + blurb_g.size().y);
    let mut h = PAD + head;
    if let Some(g) = &line_g {
        h += 8.0 + g.size().y;
    }
    if c.progress.is_some() {
        h += 12.0;
    }
    h += 12.0 + BUTTON_H + PAD;
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let r = egui::Rect::from_min_size(Pos2::new(r.min.x + 16.0, r.min.y), egui::vec2(cw, h));
    let edge = match c.button {
        CardButton::ComingSoon => theme::PANEL_EDGE,
        CardButton::Update => theme::GOLD,
        _ => theme::ACCENT,
    };
    widgets::card(ui.painter(), r, edge);
    let ir = egui::Rect::from_min_size(Pos2::new(r.min.x + PAD, r.min.y + PAD), egui::vec2(ICON, ICON));
    match icon {
        Some(id) => {
            ui.painter().image(id, ir, egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            // No icon to show: a tile in the game's colour with its first letter.
            ui.painter().rect_filled(ir, 12.0, tint_color(c.entry.tint));
            let letter: String = c.entry.name.chars().take(1).collect::<String>().to_uppercase();
            ui.painter().text(ir.center(), Align2::CENTER_CENTER, letter, theme::title(26.0), Color32::WHITE);
        }
    }
    ui.painter().rect_stroke(ir, 12.0, Stroke::new(1.0_f32, Color32::from_white_alpha(28)), StrokeKind::Inside);
    let tx = r.min.x + PAD + ICON + 12.0;
    let name_h = name_g.size().y;
    ui.painter().galley(Pos2::new(tx, r.min.y + PAD), name_g, theme::TEXT);
    ui.painter().galley(Pos2::new(tx, r.min.y + PAD + name_h + 4.0), blurb_g, theme::TEXT_DIM);
    let mut y = r.min.y + PAD + head;
    if let Some(g) = line_g {
        let gh = g.size().y;
        ui.painter().galley(Pos2::new(r.min.x + PAD, y + 8.0), g, theme::TEXT_DIM);
        y += 8.0 + gh;
    }
    if let Some(p) = c.progress {
        let track = egui::Rect::from_min_size(Pos2::new(r.min.x + PAD, y + 5.0), egui::vec2(cw - PAD * 2.0, 6.0));
        ui.painter().rect_filled(track, 3.0, theme::PANEL_EDGE);
        ui.painter().rect_filled(egui::Rect::from_min_size(track.min, egui::vec2(track.width() * p, 6.0)), 3.0, theme::ACCENT);
        y += 12.0;
    }
    let br = egui::Rect::from_min_size(Pos2::new(r.min.x + PAD, y + 12.0), egui::vec2(cw - PAD * 2.0, BUTTON_H));
    let style = match (c.button, c.label) {
        (_, "Cancel") | (CardButton::ComingSoon, _) => ButtonStyle::Ghost,
        (CardButton::Open, _) => ButtonStyle::Secondary(theme::ACCENT),
        (CardButton::Update, _) => ButtonStyle::Primary(theme::GOLD),
        (CardButton::Get, _) => ButtonStyle::Primary(theme::ACCENT),
    };
    widgets::neon_button(ui, br, &format!("game-{i}"), c.label, None, style, c.enabled).clicked().then_some(MoreGamesAction::Tap(i))
}

/// Four cards in four states (Get, Update, Open, Coming soon), signed by throwaway keys
/// that this run alone trusts. For screenshots and layout checks: no network, no files.
/// Desktop builds only: the kit's staging methods need its `testing` feature.
#[cfg(not(target_os = "android"))]
fn demo_games() -> Games {
    use nostr_release_kit::{CatalogConfig, CatalogEntry, CertMismatch, Fetch, Release};
    /// (name, blurb, tint, release version, installed versionCode)
    type Row = (&'static str, &'static str, u32, Option<&'static str>, Option<u32>);
    let cert = "e".repeat(64);
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let mut entries = Vec::new();
    let mut releases: Vec<Result<Option<Release>, CertMismatch>> = Vec::new();
    let mut installed = Vec::new();
    let mut art: Vec<(&'static [u8], u32)> = Vec::new();
    // The kit's demo release carries versionCode 2000: 1000 installed is older (Update), 2000 is current (Open).
    let rows: [Row; 4] = [
        ("Stampede", "Laser-eyed ostrich racing, arcade style.", 0xd9783a, Some("0.1.0"), None),
        ("Moon Marbles", "A long blurb that has to wrap onto a second and a third line on the narrowest phone.", 0x6d7cff, Some("0.2.0"), Some(1000)),
        ("Orbit Draughts", "Slow, clever board play.", 0x34d399, Some("0.1.0"), Some(2000)),
        ("Tin Lantern", "Not out yet.", 0xf472b6, None, None),
    ];
    for (name, blurb, tint, release, have) in rows {
        let channel = leak(format!("{}-android-apk", name.to_lowercase().replace(' ', "-")));
        entries.push(CatalogEntry {
            name,
            blurb,
            package: leak(format!("org.example.{}", name.to_lowercase().replace(' ', ""))),
            channel,
            release_pubkey: Some(leak(nostr::Keys::generate().public_key().to_hex())),
            cert: Some(leak(cert.clone())),
        });
        releases.push(Ok(release.map(|v| nostr_release_kit::updater::demo_release(channel, v, 23_400_000, &cert))));
        installed.push(have);
        art.push((if name == "Stampede" { crate::games::ICONS[0] } else { &[][..] }, tint));
    }
    let mut catalog = nostr_release_kit::Catalog::new(CatalogConfig::new(entries), Box::new(crate::release::AppFetcher));
    catalog.demo(Fetch::Answered, installed, releases);
    Games::staged(catalog, art)
}
