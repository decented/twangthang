//! The My Signet contacts pairing as the screens drive it (Settings' CONTACTS
//! card and the lobby's "Invite contacts" sheet share this).
//!
//! It must never look like nothing happened:
//!
//! * every step is logged (`log::info!`, the `twangthang` tag), with the result
//!   or error of every `open_url`;
//! * on a touch phone the pairing link opens My Signet by itself, once, as soon
//!   as `AwaitingApproval` arrives; "Open My Signet" stays as the fallback and
//!   the QR stays for a second device;
//! * a link more than [`PAIRING_LINK_MAX_AGE_SECS`] old is rebuilt before it is
//!   opened (My Signet refuses one older than 300 s).

use crate::online::Online;
use crate::platform::os::Platform;
use decented_signet::{pairing_link_is_stale, ContactsPairing, ContactsSync, PairingEvent, PAIRING_LINK_MAX_AGE_SECS};

/// What the pairing card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairState {
    Starting,
    Awaiting,
    Code(String),
    Syncing,
    Done(String),
    Failed(String),
}

/// Said when the automatic hand-over to My Signet failed: the QR and the
/// Open button are still there.
pub const AUTO_OPEN_FAILED: &str = "Couldn't open My Signet. Tap Open My Signet, or scan the code.";

/// One contacts pairing and what the screen shows about it.
#[derive(Default)]
pub struct PairingDriver {
    pairing: Option<ContactsPairing>,
    pub state: Option<PairState>,
    /// The link was handed to the OS already for this pairing (once, not per frame).
    auto_opened: bool,
}

impl PairingDriver {
    pub fn new() -> PairingDriver {
        PairingDriver::default()
    }

    /// A driver already in `state` with no live pairing (screenshots and layout tests).
    pub fn demo(state: PairState) -> PairingDriver {
        PairingDriver { pairing: None, state: Some(state), auto_opened: true }
    }

    /// A pairing is running or showing its outcome.
    pub fn is_active(&self) -> bool {
        self.state.is_some()
    }

    /// The `signet-grant://` URI for the QR, once My Signet can be asked.
    pub fn qr_uri(&self) -> Option<String> {
        self.pairing.as_ref().map(|p| p.links().uri.clone())
    }

    /// Unix seconds the current link was built (None without a live pairing).
    pub fn link_built_at(&self) -> Option<u64> {
        self.pairing.as_ref().map(|p| p.links_built_at())
    }

    /// Connect: start a pairing. `Err` is what to tell the person.
    pub fn start(&mut self, online: &Online) -> Result<(), String> {
        log::info!("contacts pairing: Connect tapped");
        match online.pair_contacts() {
            Ok(p) => {
                log::info!("contacts pairing: started, waiting for the relay");
                self.pairing = Some(p);
                self.state = Some(PairState::Starting);
                self.auto_opened = false;
                Ok(())
            }
            Err(e) => {
                log::info!("contacts pairing: could not start: {e}");
                Err(e)
            }
        }
    }

    /// Take the events the pairing has produced. On `AwaitingApproval`, with
    /// `auto_open` (a touch phone), the link is opened once. Returns a message
    /// for the screen when that automatic open failed.
    pub fn poll(&mut self, platform: &mut dyn Platform, auto_open: bool, now: u64) -> Option<String> {
        let mut events = Vec::new();
        if let Some(p) = &self.pairing {
            while let Some(ev) = p.poll() {
                events.push(ev);
            }
        }
        let mut notice = None;
        for ev in events {
            log::info!("contacts pairing: {}", describe(&ev));
            match ev {
                PairingEvent::AwaitingApproval => {
                    self.state = Some(PairState::Awaiting);
                    if auto_open && !self.auto_opened {
                        self.auto_opened = true;
                        log::info!("contacts pairing: opening My Signet automatically");
                        if self.open_link(platform, true, now).is_err() {
                            notice = Some(AUTO_OPEN_FAILED.to_string());
                        }
                    }
                }
                PairingEvent::VerificationCode { code } => self.state = Some(PairState::Code(code)),
                PairingEvent::Paired { sync } => {
                    self.pairing = None;
                    self.state = Some(PairState::Done(match sync {
                        ContactsSync::Updated { contacts } => format!("Connected · {contacts} contacts"),
                        ContactsSync::Unchanged => "Connected. Contacts arrive once My Signet publishes them.".into(),
                        ContactsSync::Revoked => "My Signet revoked the grant.".into(),
                    }));
                }
                PairingEvent::Failed { reason } => {
                    self.pairing = None;
                    self.state = Some(PairState::Failed(reason));
                }
            }
        }
        notice
    }

    /// Open My Signet with the pairing link: the App Link on a touch phone, the
    /// web page elsewhere. A link older than [`PAIRING_LINK_MAX_AGE_SECS`] is
    /// rebuilt first. The result is logged.
    pub fn open_link(&mut self, platform: &mut dyn Platform, touch: bool, now: u64) -> Result<(), String> {
        let Some(p) = self.pairing.as_mut() else {
            log::info!("contacts pairing: open requested but no pairing is running");
            return Err("No pairing is running.".into());
        };
        if pairing_link_is_stale(p.links_built_at(), now) {
            if let Err(e) = p.refresh_links_if_stale(now) {
                log::warn!("contacts pairing: could not rebuild the stale link: {e}");
                return Err(e);
            }
        }
        let kind = if touch { "app link" } else { "web link" };
        let age = now.saturating_sub(p.links_built_at());
        let link = if touch { p.links().app_link.clone() } else { p.links().web.clone() };
        match platform.open_url(&link) {
            Ok(()) => {
                log::info!("contacts pairing: open_url({kind}, {age}s old, {} chars) ok", link.len());
                Ok(())
            }
            Err(e) => {
                log::warn!("contacts pairing: open_url({kind}, {age}s old) failed: {e}");
                Err(e)
            }
        }
    }

    /// The code matched in My Signet: keep the grant.
    pub fn confirm(&mut self) {
        if let Some(p) = &self.pairing {
            log::info!("contacts pairing: Continue tapped");
            p.confirm();
            self.state = Some(PairState::Syncing);
        }
    }

    /// Abandon (or dismiss the outcome of) the pairing.
    pub fn cancel(&mut self) {
        if let Some(p) = self.pairing.take() {
            log::info!("contacts pairing: cancelled");
            p.cancel();
        }
        self.state = None;
    }

    /// Leaving before Continue abandons the pairing; after Continue the first
    /// sync is left to finish.
    pub fn cancel_unconfirmed(&mut self) {
        if matches!(self.state, Some(PairState::Starting) | Some(PairState::Awaiting) | Some(PairState::Code(_))) {
            if let Some(p) = self.pairing.take() {
                log::info!("contacts pairing: left before Continue; cancelled");
                p.cancel();
            }
        }
    }
}

/// An event as logged: the verification code is never written to the log.
fn describe(ev: &PairingEvent) -> String {
    match ev {
        PairingEvent::VerificationCode { .. } => "VerificationCode (code not logged)".into(),
        other => format!("{other:?}"),
    }
}

/// The seconds a link may age before it is rebuilt (for the card's wording).
pub const LINK_MAX_AGE_SECS: u64 = PAIRING_LINK_MAX_AGE_SECS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::os::RecordingPlatform;
    use crate::ui::screens::test_support::online;
    use decented_signet::relay::FakeNetwork;
    use std::time::Duration;

    fn signed_in() -> Online {
        let mut o = online("pairing-driver", &FakeNetwork::new(), Some("Pat"));
        assert!(o.sign_in_blocking(Duration::from_secs(10)), "fake sign-in");
        o
    }

    fn opened(p: &RecordingPlatform) -> Vec<String> {
        p.opened.clone()
    }

    fn query(link: &str, key: &str) -> String {
        link.split_once('?').unwrap().1.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}="))).unwrap().to_string()
    }

    #[test]
    fn awaiting_approval_opens_my_signet_once_not_every_frame() {
        let o = signed_in();
        let mut rec = RecordingPlatform::default();
        let mut d = PairingDriver::new();
        d.start(&o).expect("pairing starts");
        assert_eq!(d.state, Some(PairState::Starting));
        let now = d.link_built_at().unwrap();
        // The first frames after Connect: AwaitingApproval arrives and opens the link.
        assert_eq!(d.poll(&mut rec, true, now), None);
        assert_eq!(d.state, Some(PairState::Awaiting));
        assert_eq!(opened(&rec).len(), 1, "opened on AwaitingApproval");
        assert!(opened(&rec)[0].starts_with("https://mysignet.app/pair?v=2&"), "{:?}", opened(&rec));
        // Many more frames: nothing more is opened.
        for i in 0..300 {
            assert_eq!(d.poll(&mut rec, true, now + i / 60), None);
        }
        assert_eq!(opened(&rec).len(), 1, "not repeated every frame");
        // The button is the fallback: it opens again on request.
        d.open_link(&mut rec, true, now + 5).unwrap();
        assert_eq!(opened(&rec).len(), 2);
    }

    #[test]
    fn desktop_does_not_open_by_itself() {
        let o = signed_in();
        let mut rec = RecordingPlatform::default();
        let mut d = PairingDriver::new();
        d.start(&o).unwrap();
        let now = d.link_built_at().unwrap();
        d.poll(&mut rec, false, now);
        assert_eq!(d.state, Some(PairState::Awaiting));
        assert!(opened(&rec).is_empty(), "desktop keeps the QR only");
        assert!(d.qr_uri().unwrap().starts_with("signet-grant://pair?"));
        // Its button opens the web page.
        d.open_link(&mut rec, false, now).unwrap();
        assert!(opened(&rec)[0].starts_with("https://mysignet.app/?pair=1"), "{:?}", opened(&rec));
    }

    #[test]
    fn a_link_over_four_minutes_old_is_rebuilt_before_it_opens() {
        let o = signed_in();
        let mut rec = RecordingPlatform::default();
        let mut d = PairingDriver::new();
        d.start(&o).unwrap();
        let t0 = d.link_built_at().unwrap();
        d.poll(&mut rec, false, t0);
        // 4 minutes exactly: the same link.
        d.open_link(&mut rec, true, t0 + 240).unwrap();
        assert_eq!(query(&opened(&rec)[0], "t"), t0.to_string());
        assert_eq!(d.link_built_at(), Some(t0));
        // Over 4 minutes: rebuilt first, so My Signet sees a fresh t.
        d.open_link(&mut rec, true, t0 + 241).unwrap();
        assert_eq!(query(&opened(&rec)[1], "t"), (t0 + 241).to_string());
        assert_eq!(d.link_built_at(), Some(t0 + 241));
        assert_eq!(query(&opened(&rec)[1], "challenge"), query(&opened(&rec)[0], "challenge"), "same pairing");
        // The QR carries the fresh link too.
        assert_eq!(query(&d.qr_uri().unwrap(), "t"), (t0 + 241).to_string());
        // Then it is fresh again.
        d.open_link(&mut rec, true, t0 + 241 + 100).unwrap();
        assert_eq!(d.link_built_at(), Some(t0 + 241));
    }

    #[test]
    fn a_failed_automatic_open_is_said_and_the_fallbacks_stay() {
        struct Refuses;
        impl nostr_release_kit::ApkInstaller for Refuses {
            fn running_package(&mut self) -> Option<String> {
                None
            }
        }
        impl Platform for Refuses {
            fn name(&self) -> &'static str {
                "refuses"
            }
            fn open_url(&mut self, _: &str) -> Result<(), String> {
                Err("No app on this phone can open that.".into())
            }
            fn copy_text(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn read_clipboard(&mut self) -> Option<String> {
                None
            }
            fn share_text(&mut self, _: &str, _: &str) -> crate::platform::os::ShareOutcome {
                crate::platform::os::ShareOutcome::Copied
            }
            fn take_launch_link(&mut self) -> Option<String> {
                None
            }
            fn set_multicast_lock(&mut self, _: bool) {}
            fn set_keep_screen_on(&mut self, _: bool) {}
        }
        let o = signed_in();
        let mut d = PairingDriver::new();
        d.start(&o).unwrap();
        let now = d.link_built_at().unwrap();
        assert_eq!(d.poll(&mut Refuses, true, now).as_deref(), Some(AUTO_OPEN_FAILED));
        assert_eq!(d.state, Some(PairState::Awaiting), "still waiting, with the QR and the button");
        assert_eq!(d.poll(&mut Refuses, true, now), None, "said once");
    }

    #[test]
    fn signed_out_does_not_start_and_says_why() {
        let o = online("pairing-driver-out", &FakeNetwork::new(), None);
        let mut d = PairingDriver::new();
        assert_eq!(d.start(&o), Err("Sign in with My Signet first.".to_string()));
        assert!(!d.is_active());
    }
}
