//! Public Arcade sharing. No multiplayer screen calls this flow.
use super::screens::Ctx;
use super::{theme, widgets};
use decented_signet::sharing::{
    now_ms, PublicProfileStatus, SharingApproval, SharingApprovalEvent, SharingScope,
};
use decented_signet::Task;
use egui::Pos2;
use nostr::{Event, EventBuilder, Kind, PublicKey, Tag, UnsignedEvent};
use twang_core::ArcadeKind;

/// A game listing and its board mapping must be agreed with Gamestr first.
/// Keep the submission control absent until that registration is complete.
const GAMESTR_GAME_ID: Option<&str> = None;
const ARCADE_RULES: &str = "arcade-v3-local-trial";

#[derive(Default)]
pub struct PublicProfileAccess {
    persona: Option<PublicKey>,
    status: Option<PublicProfileStatus>,
    checking: Option<Task<Result<PublicProfileStatus, String>>>,
    approval: Option<SharingApproval>,
    approval_uri: Option<String>,
    approval_connected: bool,
    connection_failed: bool,
    next_check: f64,
    manual_check: bool,
    /// Settings checks once on its own; after that only a tap rechecks.
    once: bool,
    checked: bool,
    /// The answer remembered from an earlier Settings visit this launch.
    remembered: Option<bool>,
    pub message: Option<String>,
}

impl PublicProfileAccess {
    pub fn once() -> Self {
        Self {
            once: true,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn stage_status(&mut self, persona: PublicKey, enabled: bool) {
        let now = now_ms();
        self.persona = Some(persona);
        self.status = Some(PublicProfileStatus {
            v: 1,
            request_id: "fixture".into(),
            client_pubkey: "fixture".into(),
            persona_pubkey: persona.to_hex(),
            enabled,
            checked_at: now,
            expires_at: now + 5000,
            conditional_scopes: vec![
                SharingScope::Note.permission().into(),
                SharingScope::Score.permission().into(),
            ],
        });
        self.next_check = f64::MAX;
    }
    pub fn public(&self, persona: PublicKey, scope: SharingScope) -> bool {
        self.persona == Some(persona)
            && self
                .status
                .as_ref()
                .is_some_and(|s| s.is_public_at(&persona, now_ms()) && s.supports(scope))
    }

    pub fn busy(&self) -> bool {
        self.checking.is_some() || self.approval.is_some()
    }

    pub fn can_reopen(&self) -> bool {
        self.approval.is_some() && self.approval_uri.is_some()
    }

    pub fn needs_reconnect(&self) -> bool {
        self.connection_failed && !self.busy()
    }

    pub fn reconnect(&mut self, ctx: &mut Ctx) {
        self.cancel(ctx.time);
        self.message = None;
        self.manual_check = true;
        self.checked = true;
        self.remembered = None;
        self.approval = Some(
            ctx.online
                .signet()
                .approve_result_sharing(SharingScope::Profile),
        );
    }

    pub fn pending_help(&self) -> &str {
        if self.approval_connected {
            "Approval received. Checking whether your profile is public or private. Keep My Signet unlocked."
        } else {
            "Approve the read-only request in My Signet. If no request appears, update My Signet, then cancel and retry here."
        }
    }

    pub fn open_pending(&mut self, ctx: &mut Ctx) {
        if let Some(uri) = &self.approval_uri {
            let link = if self.approval_connected {
                "https://mysignet.app/".to_string()
            } else {
                decented_signet::mysignet_app_link(uri, None)
            };
            if let Err(error) = ctx.online.platform.open_url(&link) {
                self.message = Some(error);
            }
        }
    }

    pub fn cancel(&mut self, time: f64) {
        // Dropping SharingApproval aborts pairing before a connection can be saved.
        self.approval = None;
        self.approval_uri = None;
        self.approval_connected = false;
        self.connection_failed = false;
        self.checking = None;
        self.status = None;
        self.manual_check = false;
        self.checked = true;
        self.next_check = time + 30.0;
        self.message = Some("Profile check cancelled.".into());
    }

    pub fn has_result(&self) -> bool {
        self.status.is_some() || self.remembered.is_some()
    }

    pub fn label(&self) -> &str {
        if self.approval.is_some() {
            if self.approval_connected {
                "Checking profile"
            } else {
                "Confirm in My Signet"
            }
        } else if self.checking.is_some() {
            "Checking profile"
        } else if let Some(enabled) = self.status.as_ref().map(|s| s.enabled).or(self.remembered) {
            if enabled {
                "Public profile"
            } else {
                "Private profile"
            }
        } else {
            "My Signet profile"
        }
    }

    pub fn refresh(&mut self, ctx: &mut Ctx) {
        let persona = ctx.online.persona();
        if self.persona != persona {
            *self = Self {
                persona,
                once: self.once,
                ..Self::default()
            };
        }
        if self.once && !self.checked {
            if let Some((p, enabled)) = ctx.online.profile_public {
                if Some(p) == persona {
                    self.checked = true;
                    self.remembered = Some(enabled);
                }
            }
        }
        let mut approval_finished = false;
        if let Some(approval) = &self.approval {
            while let Some(event) = approval.poll() {
                match event {
                    SharingApprovalEvent::OpenSigner(uri) => {
                        let link = decented_signet::mysignet_app_link(&uri, None);
                        self.approval_uri = Some(uri);
                        self.approval_connected = false;
                        if let Err(e) = ctx.online.platform.open_url(&link) {
                            self.message = Some(e);
                        }
                    }
                    SharingApprovalEvent::Connected => self.approval_connected = true,
                    SharingApprovalEvent::Approved(status) => {
                        self.message = None;
                        self.connection_failed = false;
                        self.next_check = if status.expires_at <= now_ms() {
                            0.0
                        } else {
                            ctx.time + if status.enabled { 3.0 } else { 30.0 }
                        };
                        if let Some(p) = self.persona {
                            ctx.online.profile_public = Some((p, status.enabled));
                        }
                        self.status = Some(status);
                        self.manual_check = false;
                        approval_finished = true;
                    }
                    SharingApprovalEvent::Failed(reason) => {
                        self.status = None;
                        self.next_check = 0.0;
                        self.message = Some(reason);
                        approval_finished = true;
                    }
                }
            }
        }
        // A completed approval already carries authenticated status from the
        // saved connection. Release the pending handle without repeating it.
        if approval_finished || self.checking.is_some() || self.message.is_some() {
            self.approval = None;
        }
        if self.approval.is_none() {
            self.approval_uri = None;
            self.approval_connected = false;
        }
        if let Some(value) = self.checking.as_ref().and_then(Task::poll) {
            self.checking = None;
            self.status = match value {
                Ok(status) => {
                    if let Some(p) = self.persona {
                        ctx.online.profile_public = Some((p, status.enabled));
                    }
                    Some(status)
                }
                Err(error) => {
                    self.connection_failed = true;
                    if self.manual_check {
                        self.message = Some(error);
                    }
                    None
                }
            };
            if self.status.is_some() {
                self.connection_failed = false;
            }
            self.manual_check = false;
            self.next_check = ctx.time
                + if self.status.as_ref().is_some_and(|s| s.enabled) {
                    3.0
                } else {
                    30.0
                };
        }
        if self.persona.is_some()
            && ctx.online.signet().has_public_profile_connection()
            && !self.busy()
            && !(self.once && self.checked)
            && ctx.time >= self.next_check
        {
            self.checked = true;
            self.checking = Some(ctx.online.signet().public_profile_status());
        }
    }

    /// Neutral Settings discovery: this requests no permission to post anything.
    pub fn check_or_connect(&mut self, ctx: &mut Ctx) {
        self.refresh(ctx);
        if self.busy() {
            return;
        }
        self.message = None;
        self.manual_check = true;
        self.checked = true;
        self.remembered = None;
        if ctx.online.signet().has_public_profile_connection() {
            self.checking = Some(ctx.online.signet().public_profile_status());
        } else {
            self.approval = Some(
                ctx.online
                    .signet()
                    .approve_result_sharing(SharingScope::Profile),
            );
        }
    }

    fn approve(&mut self, scope: SharingScope, ctx: &mut Ctx) {
        self.message = None;
        self.approval = Some(ctx.online.signet().approve_result_sharing(scope));
    }
}

#[derive(Clone)]
pub struct ArcadeResult {
    pub persona: PublicKey,
    pub kind: ArcadeKind,
    pub score: u32,
    pub duration: u32,
    pub new_best: bool,
}

impl ArcadeResult {
    pub fn note(&self) -> String {
        format!(
            "{}Scored {} in Twang Thang Arcade: {} — {}:{:02}. #TwangThang",
            if self.new_best {
                "New personal best! "
            } else {
                ""
            },
            self.score,
            self.kind.name(),
            self.duration / 60,
            self.duration % 60
        )
    }

    fn event(&self, scope: SharingScope, note: &str) -> Option<UnsignedEvent> {
        self.event_for_game(scope, note, GAMESTR_GAME_ID)
    }

    fn event_for_game(
        &self,
        scope: SharingScope,
        note: &str,
        game_id: Option<&str>,
    ) -> Option<UnsignedEvent> {
        let tags = match scope {
            SharingScope::Note => vec![Tag::hashtag("TwangThang")],
            SharingScope::Score => {
                let game = game_id?;
                let rules = match self.kind {
                    ArcadeKind::Pegs | ArcadeKind::PileUp => "arcade-v6-local-trial",
                    _ => ARCADE_RULES,
                };
                let board = format!("{}-{rules}", self.kind.board());
                [
                    vec![
                        "d".into(),
                        format!("{game}:{}:{board}", self.persona.to_hex()),
                    ],
                    vec!["game".into(), game.into()],
                    vec!["p".into(), self.persona.to_hex()],
                    vec!["score".into(), self.score.to_string()],
                    vec!["state".into(), "active".into()],
                    vec!["mode".into(), self.kind.board().into()],
                    vec!["level".into(), board],
                    vec!["version".into(), rules.into()],
                    vec!["duration".into(), self.duration.to_string()],
                    vec!["t".into(), "arcade".into()],
                ]
                .into_iter()
                .map(|t| Tag::parse(t).ok())
                .collect::<Option<Vec<_>>>()?
            }
            SharingScope::Profile => return None,
        };
        Some(
            EventBuilder::new(
                Kind::Custom(if scope == SharingScope::Note {
                    1
                } else {
                    30762
                }),
                note,
            )
            .tags(tags)
            .allow_self_tagging()
            .build(self.persona),
        )
    }
}

#[derive(Default)]
pub struct ResultSharing {
    pub access: PublicProfileAccess,
    draft: Option<(SharingScope, ArcadeResult, String)>,
    template: Option<UnsignedEvent>,
    posting: Option<Task<Result<Event, String>>>,
    posted: Option<String>,
}

impl ResultSharing {
    pub fn tick(&mut self, ctx: &mut Ctx) {
        self.access.refresh(ctx);
        if let Some((_, result, _)) = &self.draft {
            if ctx.online.persona() != Some(result.persona) {
                self.draft = None;
                self.template = None;
            }
        }
        if let Some(value) = self.posting.as_ref().and_then(Task::poll) {
            self.posting = None;
            match value {
                Ok(event) => self.posted = Some(event.id.to_hex()),
                Err(error) => {
                    self.access.message = Some(error);
                    self.access.status = None;
                    self.access.next_check = 0.0;
                }
            }
        }
    }

    pub fn showing(&self) -> bool {
        self.draft.is_some()
    }
    pub fn back(&mut self) -> bool {
        if !self.showing() {
            return false;
        }
        if self.posting.is_none() {
            self.draft = None;
            self.template = None;
            self.access.approval = None;
        }
        true
    }

    pub fn available(&self, ctx: &Ctx, result: &ArcadeResult) -> bool {
        ctx.online.persona() == Some(result.persona)
            && self.access.public(result.persona, SharingScope::Note)
    }

    pub fn open(&mut self, result: ArcadeResult, scope: SharingScope) {
        self.draft = Some((scope, result.clone(), result.note()));
        self.template = None;
        self.posted = None;
        self.access.message = None;
    }

    /// A full-screen composer replaces underlying result controls while open.
    pub fn ui(&mut self, egui: &egui::Context, ctx: &mut Ctx) {
        let Some((scope, result, note)) = self.draft.as_mut() else {
            return;
        };
        let vp = ctx.viewport;
        let w = (vp.screen.x - 48.0).min(360.0);
        let x = (vp.screen.x - w) * 0.5;
        let top = vp.insets.top + 28.0;
        let scope = *scope;
        let permitted = self.access.public(result.persona, scope)
            && ctx.online.persona() == Some(result.persona);
        let has_permission = ctx.online.signet().has_sharing_permission(scope);
        let mut submit = false;
        let mut cancel = false;
        let mut open_signer = false;
        widgets::screen_area(egui, "result-sharing", |ui| {
            let p = ui.painter();
            p.rect_filled(
                egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(vp.screen.x, vp.screen.y)),
                0.0,
                egui::Color32::from_rgb(5, 7, 20),
            );
            widgets::centered_text(
                p,
                vp.screen.x * 0.5,
                top,
                if scope == SharingScope::Note {
                    "Post to Nostr"
                } else {
                    "Submit to Gamestr"
                },
                theme::title(24.0),
                theme::TEXT,
                w,
            );
            let as_profile = widgets::fit_text(
                p,
                &format!("Public post as {}", ctx.online.play_name(&ctx.profile.name)),
                theme::body(14.0),
                w,
            );
            widgets::centered_text(
                p,
                vp.screen.x * 0.5,
                top + 44.0,
                &as_profile,
                theme::body(14.0),
                theme::TEXT_DIM,
                w,
            );
            let editor = egui::Rect::from_min_size(Pos2::new(x, top + 76.0), egui::vec2(w, 132.0));
            if ui
                .put(
                    editor,
                    egui::TextEdit::multiline(&mut *note)
                        .char_limit(500)
                        .font(theme::body(16.0))
                        .desired_width(w)
                        .interactive(self.posting.is_none() && self.posted.is_none()),
                )
                .changed()
            {
                self.template = None;
            }
            let line = if self.posted.is_some() {
                "Posted successfully."
            } else if let Some(message) = &self.access.message {
                message.as_str()
            } else if self.posting.is_some() {
                "Confirm in My Signet if asked, then return here."
            } else if self.access.approval.is_some() {
                "Confirm the posting permission in My Signet."
            } else if !permitted {
                "Checking your My Signet profile…"
            } else if !has_permission {
                "My Signet will ask you to approve this posting permission."
            } else {
                "Review your post, then publish."
            };
            let line = widgets::fit_text(
                ui.painter(),
                &line.split_whitespace().collect::<Vec<_>>().join(" "),
                theme::body(13.5),
                w * 2.0,
            );
            widgets::centered_text(
                ui.painter(),
                vp.screen.x * 0.5,
                top + 236.0,
                &line,
                theme::body(13.5),
                theme::TEXT_DIM,
                w,
            );
            // Ineligible profiles get no posting control, including inside a draft.
            if self.posting.is_some() {
                let b = egui::Rect::from_min_size(Pos2::new(x, top + 286.0), egui::vec2(w, 48.0));
                open_signer = widgets::neon_button(
                    ui,
                    b,
                    "open-result-signer",
                    "Open My Signet",
                    None,
                    widgets::ButtonStyle::Secondary(theme::ACCENT),
                    true,
                )
                .clicked();
            } else if permitted && !self.access.busy() && self.posted.is_none() {
                let b = egui::Rect::from_min_size(Pos2::new(x, top + 286.0), egui::vec2(w, 48.0));
                let label = if has_permission {
                    "Post"
                } else {
                    "Continue in My Signet"
                };
                submit = widgets::neon_button(
                    ui,
                    b,
                    "publish-result",
                    label,
                    None,
                    widgets::ButtonStyle::Primary(theme::ACCENT),
                    !note.trim().is_empty(),
                )
                .clicked();
            }
            if self.posting.is_none() {
                let b = egui::Rect::from_min_size(Pos2::new(x, top + 346.0), egui::vec2(w, 44.0));
                cancel = widgets::neon_button(
                    ui,
                    b,
                    "cancel-post",
                    if self.posted.is_some() {
                        "Done"
                    } else {
                        "Cancel"
                    },
                    None,
                    widgets::ButtonStyle::Ghost,
                    true,
                )
                .clicked();
            }
        });
        if submit {
            if !has_permission {
                self.access.approve(scope, ctx);
            } else {
                if self.template.is_none() {
                    self.template = result.event(scope, note);
                }
                if let Some(template) = self.template.clone() {
                    self.access.message = None;
                    let destinations = (scope == SharingScope::Score)
                        .then(|| vec!["wss://main.relay.gamestr.io".into()]);
                    self.posting = Some(ctx.online.signet().publish_public_result(
                        scope,
                        template,
                        destinations,
                    ));
                    open_signer = true;
                }
            }
        }
        if open_signer {
            if let Err(error) = ctx.online.platform.open_url("https://mysignet.app/") {
                self.access.message = Some(error);
            }
        }
        if cancel {
            self.back();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arcade_note_contains_only_the_players_result_and_never_a_room_or_opponent() {
        let r = ArcadeResult {
            persona: nostr::Keys::generate().public_key(),
            kind: ArcadeKind::Fog,
            score: 42,
            duration: 83,
            new_best: true,
        };
        let text = r.note();
        assert_eq!(
            text,
            "New personal best! Scored 42 in Twang Thang Arcade: Nebula Drift — 1:23. #TwangThang"
        );
        let event = r.event(SharingScope::Note, &text).unwrap();
        assert_eq!(event.kind, Kind::TextNote);
        assert!(event.tags.iter().all(|t| t.as_slice()[0] == "t"));
        assert!(
            r.event(SharingScope::Score, &text).is_none(),
            "unregistered Gamestr scores cannot be submitted"
        );
    }

    #[test]
    fn gamestr_score_uses_separate_rules_and_variant_boards_and_only_its_owner() {
        let mut result = ArcadeResult {
            persona: nostr::Keys::generate().public_key(),
            kind: ArcadeKind::Fog,
            score: 42,
            duration: 83,
            new_best: true,
        };
        let event = result
            .event_for_game(SharingScope::Score, &result.note(), Some("test-game"))
            .unwrap();
        let value = |event: &UnsignedEvent, key: &str| {
            event
                .tags
                .iter()
                .find(|t| t.as_slice()[0] == key)
                .unwrap()
                .as_slice()[1]
                .clone()
        };
        assert_eq!(event.kind, Kind::Custom(30762));
        assert_eq!(value(&event, "p"), result.persona.to_hex());
        assert_eq!(value(&event, "score"), "42");
        assert_eq!(value(&event, "duration"), "83");
        assert_eq!(value(&event, "version"), ARCADE_RULES);
        assert_eq!(value(&event, "mode"), "nebula");
        assert_eq!(value(&event, "level"), format!("nebula-{ARCADE_RULES}"));
        for kind in [ArcadeKind::Pegs, ArcadeKind::PileUp] {
            result.kind = kind;
            let changed = result.event_for_game(SharingScope::Score, &result.note(), Some("test-game")).unwrap();
            assert_eq!(value(&changed, "version"), "arcade-v6-local-trial");
            assert_eq!(value(&changed, "level"), format!("{}-arcade-v6-local-trial", kind.board()));
        }
        result.kind = ArcadeKind::Squeeze;
        let other = result
            .event_for_game(SharingScope::Score, &result.note(), Some("test-game"))
            .unwrap();
        assert_ne!(value(&event, "d"), value(&other, "d"));
    }
}
