//! Online services: the install's runtime key, the My Signet persona
//! (sign-in, attestation, contacts, invites), the network configuration and
//! the OS platform. One [`Online`] lives in the engine; screens reach it
//! through `Ctx::online`.
//!
//! * [`persona`] — attestation checks, the per-seat persona book, wire names.
//! * [`host_link`] — the hosted room's shared QUIC transport.
//! * [`session`] — [`session::OnlineMatch`]: host or joiner, driven like a practice match.
//! * [`invite_link`] — `https://decented.org/twang/join#CODE.token`.
//! * `fake_signer` — debug builds only: a stand-in My Signet (`--fake-signet NAME`).

#[cfg(debug_assertions)]
pub mod fake_signer;
pub mod friend_link;
mod handled_invites;
pub mod host_link;
pub mod invite_link;
mod on_demand;
pub mod persona;
pub mod session;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use decented_net::{ClientHandle, HostHandle, Identity, LanRoom, NetConfig, RoomInfo};
use decented_signet::relay::{Connector, FakeNetwork, WsConnector};
use decented_signet::{
    FriendEvent, FriendHello, FriendLink, LiveFriendLink, PendingFriendLink, Contact, ContactsPairing, ContactsSync, Invite, InviteInbox, InvitePayload, PersonaInfo, PlayedWithBook, PlayedWithEntry, RelayOutcome,
    PermissionAsk, RetractEvent, Retraction, SignIn, SignOutOutcome, Signet, SignetConfig, Task, Tier, RUNTIME_KEY_USED,
};
use nostr::PublicKey;
use twang_core::Tunables;

use crate::platform::ble::{Ble, BleAdvert, BleSeen, BleState, NoBle};
use crate::platform::os::Platform;
use on_demand::OnDemand;
use persona::unix_now;

/// The open inbox re-reads contacts on its own schedule
/// (`SignetConfig::contacts_refresh`); the app refreshes on launch, on
/// resume and before showing invites.
/// How long a lobby invite stays valid if the lobby is still open.
pub const INVITE_LIFETIME_SECS: u64 = 2 * 60 * 60;

/// Where room-code rendezvous happens.
#[derive(Clone)]
pub enum Rendezvous {
    /// The configured Nostr relays (the real thing).
    Relays,
    /// `decented-net`'s in-memory relay (tests).
    Fake(decented_net::relay::FakeRelayHub),
}

/// Developer-panel state (not persisted).
#[derive(Clone, Debug)]
pub struct DevState {
    /// Tunables for the next practice match / hosted match.
    pub tunables: Tunables,
    pub fps: f32,
    pub frame_ms: f32,
    /// Latest net figures from whichever screen runs a session.
    pub net: NetStats,
}

#[derive(Clone, Debug, Default)]
pub struct NetStats {
    pub role: &'static str,
    pub rtt_ms: Option<u32>,
    pub relays: (usize, usize),
    pub peers: usize,
    pub code: Option<String>,
}

impl Default for DevState {
    fn default() -> Self {
        DevState { tunables: Tunables::default(), fps: 0.0, frame_ms: 0.0, net: NetStats::default() }
    }
}

/// What [`Online::poll_links`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkIntake {
    /// A good invite link (a room's, or a Keep's) is now waiting in
    /// [`Online::pending_link`] or [`Online::pending_keep`].
    pub queued: bool,
    /// An address on the invite path that is not a valid invite.
    pub invalid: bool,
    /// A good friend link is now waiting in [`Online::pending_friend_link`].
    pub friend_queued: bool,
    /// An address on the friend path that is not a valid friend link (the words to say).
    pub friend_invalid: Option<&'static str>,
}

/// What [`Online::prepare_online`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlinePrep {
    /// Online play needs a persona first.
    SignedOut,
    /// Signed in with Signet but with no bunker (a direct-child persona, or an
    /// adult who gave none), and no valid stored attestation: online play
    /// needs My Signet's "play online" approval first (the Play online
    /// screen). Never asked for automatically.
    NeedsPermission,
    /// Signed in, but the device has no live attestation. My Signet has been
    /// asked (one tap); the player tries again once it is confirmed.
    NeedsConfirm,
    Ready,
}

/// The pause between one name lookup and the next.
const NAME_GAP: std::time::Duration = std::time::Duration::from_millis(1_500);
/// The pause after a sign-out abandons a lookup that may still be running.
const NAME_GAP_AFTER_ABANDON: std::time::Duration = std::time::Duration::from_secs(10);

/// The wording for a player who must confirm in My Signet before playing online.
pub const CONFIRM_TO_PLAY: &str = "Confirm in My Signet to play online";
/// The wording for a persona with no bunker that has no online-play approval yet.
pub const ASK_TO_PLAY: &str = "Ask My Signet to play online";
/// What the sign-in screen says after signing in with no bunker.
pub const NO_BUNKER_TEXT: &str = "Signed in. To play online, ask My Signet from the Play online screen.";

/// One person in the played-with book, as the Friends screen shows them.
#[derive(Clone, Debug)]
pub struct Friend {
    pub entry: PlayedWithEntry,
    pub key: PublicKey,
    /// The My Signet contact's name, else the name they gave, else a short npub.
    pub name: String,
    /// The contact's tier, when they are a contact.
    pub tier: Option<Tier>,
    pub is_contact: bool,
}

/// Friend-link work running in the background; its result becomes a notice.
enum FriendTask {
    /// Adding a hello's sender (and telling them).
    Accept(Task<Result<PlayedWithEntry, String>>),
    /// Sending our hello to a link's owner.
    Send(Task<Result<(), String>>),
}

/// "Remove my old public note" as the Settings row draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalStatus {
    /// Waiting on My Signet or the relays.
    pub busy: bool,
    /// Progress and result lines, in order.
    pub lines: Vec<String>,
    /// Every old note is gone.
    pub done: bool,
}

struct Removal {
    handle: Option<Retraction>,
    awaiting: bool,
    relays: Vec<(String, RelayOutcome)>,
    /// `Ok(cleared)` once finished; `Err(reason)` when nothing was sent.
    outcome: Option<Result<bool, String>>,
}

fn relay_label(url: &str) -> String {
    url.trim_start_matches("wss://").trim_end_matches('/').to_string()
}

fn relay_outcome_text(o: RelayOutcome) -> &'static str {
    match o {
        RelayOutcome::Acked => "removed",
        RelayOutcome::Refused => "refused",
        RelayOutcome::Unreachable => "no answer",
    }
}

pub struct Online {
    data_dir: PathBuf,
    identity: Identity,
    signet: Signet,
    /// How `signet` reaches relays: nothing is dialled until something is asked.
    line: Arc<OnDemand>,
    #[cfg(debug_assertions)]
    fake: Option<fake_signer::FakeSigner>,
    /// The fake network behind a fake signer (shared by tests).
    fake_net: Option<FakeNetwork>,
    pub platform: Box<dyn Platform>,
    /// The Bluetooth radio (no-op where there is none; `--fake-ble` on desktop).
    pub ble: Arc<dyn Ble>,
    relays: Vec<String>,
    /// Each relay's health (Settings dots) and the defaults fallback. The
    /// process-wide pool the live services report to; tests use their own.
    pool: Arc<decented_relays::RelayPool>,
    pub lan_port: u16,
    pub rendezvous: Rendezvous,
    /// No STUN and no live relays (tests): everything stays on this machine.
    pub offline_net: bool,
    /// Pretend the VPN blocks local connections (screenshots and tests); the
    /// real answer comes from `decented_net::lan_blocked`.
    pub force_lan_blocked: bool,
    /// Pretend a VPN is on (tests).
    pub force_vpn: bool,
    inbox: Option<InviteInbox>,
    invites: Vec<Invite>,
    seen_invites: HashSet<String>,
    /// Invites joined or dismissed, remembered for 30 days (on disk).
    handled_invites: handled_invites::HandledInvites,
    contacts_task: Option<Task<Result<ContactsSync, String>>>,
    attest_task: Option<Task<Result<PersonaInfo, String>>>,
    profile_task: Option<Task<Option<String>>>,
    sign_out_task: Option<Task<SignOutOutcome>>,
    sign_out_outcome: Option<SignOutOutcome>,
    /// "Remove my old public note" in progress or just finished.
    removal: Option<Removal>,
    /// Played-with entries (by persona) whose name is wanted, oldest request first.
    name_queue: Vec<PublicKey>,
    /// The one name lookup in flight (they never run side by side).
    name_task: Option<(PublicKey, Task<Option<String>>)>,
    /// No lookup starts before this: they run one after another, with a pause between (KIT rule 7).
    name_gap_until: Option<std::time::Instant>,
    /// Personas already looked up this session (a lookup that found nothing is not repeated).
    names_tried: HashSet<PublicKey>,
    /// The sign-in already rotated its runtime key once after a
    /// `RUNTIME_KEY_USED` refusal; it does not do so twice.
    key_retried: bool,
    /// The running (or last) sign-in is Sign in with Signet, so a key-rotation
    /// retry starts the same kind again.
    signing_in_with_signet: bool,
    /// A fake approval waiting to happen: (seconds left, nostrconnect URI).
    fake_approve: Option<(f32, String)>,
    /// Seconds the fake signer waits before "tapping Approve".
    pub fake_delay: f32,
    /// Tests: how far ahead of the wall clock the off-grid check reads it.
    #[cfg(test)]
    pub clock_ahead: u64,
    /// Counts the returns to the foreground: a screen that waits on a relay
    /// (Play online) compares it to the count it last saw and listens again.
    pub resume_gen: u64,
    /// The last public-profile answer this launch (persona, public), so
    /// Settings shows it again without asking My Signet on every visit.
    pub profile_public: Option<(PublicKey, bool)>,
    /// Shown on Home when an attestation refresh needs a tap in My Signet.
    pub notice: Option<String>,
    pub dev: DevState,
    /// Contacts shown instead of the real book (screenshots / demos).
    pub demo_contacts: Option<Vec<Contact>>,
    /// An invite link to act on (App Link, `--invite`, first-launch clipboard).
    pub pending_link: Option<invite_link::InviteLink>,
    /// A Keep invite link (`twangthang://keep/...`) to act on. Like
    /// [`Online::pending_link`] and by the same prompt; the newest of the two wins.
    pub pending_keep: Option<crate::keeps::KeepInvite>,
    /// A friend link to act on (intent, clipboard): the engine opens its confirm screen.
    pub pending_friend_link: Option<FriendLink>,
    /// Lines for the toast: what finished in the background (an Add, a sent hello, a new friend).
    notices: Vec<String>,
    /// Friend-link work in flight: adding a hello, sending ours.
    friend_tasks: Vec<FriendTask>,
    /// In-app updates over nostr (nostr-release-kit's `Updater`, built in `release.rs`).
    pub updates: nostr_release_kit::Updater,
    /// Host migration: a standby whose player left keeps running here, with
    /// no screen, until its room ends (pumped in [`Online::tick`]).
    background: session::BackgroundSlot,
}

fn signet_config(dir: &Path, relays: &[String]) -> SignetConfig {
    let mut c = SignetConfig::new(dir, persona::APP_ID, persona::APP_NAME, Some(persona::SIGNIN_CALLBACK.to_string()));
    c.signin_origin = Some(persona::SIGNIN_ORIGIN.to_string());
    // Sign in with Signet tries these first, in order (relay.primal.net is My
    // Signet's primary), then the player's own relays.
    c.signin_relays = ["wss://relay.primal.net", "wss://nos.lol", "wss://relay.damus.io"].map(String::from).to_vec();
    // "Ask My Signet to play online": the reason My Signet shows ("The app says:").
    c.permission_reason = Some(persona::PERMISSION_REASON.to_string());
    if !relays.is_empty() {
        c.relays = relays.to_vec();
    }
    c
}

/// What the Bluetooth door's welcome calls the room before the host accepts
/// anyone: the id the advert already shows, nothing about the host. (The
/// host's own name reaches a joiner only after Accept, through the lobby.)
pub fn bluetooth_room_name(advert: &BleAdvert) -> String {
    format!("Bluetooth game · room {}", advert.room_label())
}

// Signet Play 0.8 uses nostr 0.44, while Fray uses 0.45. Reuse the same
// per-install runtime key without serialising it or touching the key file.
fn signet_keys(identity: &Identity) -> nostr::Keys {
    let key = nostr::SecretKey::from_slice(identity.keys().secret_key().as_secret_bytes())
        .expect("a validated Fray runtime key");
    nostr::Keys::new(key)
}

impl Online {
    /// Live services: real relays, the platform's OS hooks.
    pub fn new(data_dir: &Path, relays: Vec<String>, lan_port: u16, platform: Box<dyn Platform>) -> Online {
        let identity = load_identity(data_dir);
        let line = OnDemand::new(Arc::new(WsConnector));
        let signet = Signet::with_connector(signet_config(data_dir, &relays), signet_keys(&identity), line.clone());
        let user_relays = relays.clone();
        let mut o = Self::assemble(data_dir, identity, signet, line, None, relays, lan_port, platform);
        o.updates.set_user_relays(user_relays);
        // Real relays: the launch-time update check may run (fake networks never reach out).
        o.updates.enabled = true;
        o
    }

    /// Offline services on an in-memory relay network (tests, screenshots,
    /// `--fake-signet`). With `persona` (debug builds), a fake My Signet
    /// serves that name and approves sign-ins by itself.
    pub fn with_fake_network(data_dir: &Path, net: FakeNetwork, persona: Option<&str>, platform: Box<dyn Platform>) -> Online {
        let connector = Arc::new(net.clone());
        Self::with_fake_connector(data_dir, net, connector, persona, platform)
    }

    /// [`Online::with_fake_network`], reaching `net` through `connector` (tests count its dials).
    pub(crate) fn with_fake_connector(data_dir: &Path, net: FakeNetwork, connector: Arc<dyn Connector>, persona: Option<&str>, platform: Box<dyn Platform>) -> Online {
        let identity = load_identity(data_dir);
        #[cfg(debug_assertions)]
        let relays = vec![fake_signer::FAKE_RELAY.to_string()];
        #[cfg(not(debug_assertions))]
        let relays = vec!["wss://fake-signet.invalid".to_string()];
        let mut cfg = signet_config(data_dir, &relays);
        cfg.fetch_timeout = std::time::Duration::from_millis(400);
        // The fake network has only its own relay: no real sign-in defaults.
        cfg.signin_relays = Vec::new();
        let line = OnDemand::new(connector);
        let signet = Signet::with_connector(cfg, signet_keys(&identity), line.clone());
        let mut o = Self::assemble(data_dir, identity, signet, line, Some(net.clone()), Vec::new(), decented_net::DEFAULT_LAN_PORT, platform);
        o.relays = decented_net::DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect();
        // Nothing here reaches a real relay: a pool of its own keeps the dots deterministic.
        o.pool = Arc::new(decented_relays::RelayPool::new());
        #[cfg(debug_assertions)]
        {
            o.fake = persona.filter(|p| !p.trim().is_empty()).map(|p| fake_signer::FakeSigner::start(&net, p));
        }
        #[cfg(not(debug_assertions))]
        let _ = persona;
        o
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        data_dir: &Path,
        identity: Identity,
        signet: Signet,
        line: Arc<OnDemand>,
        fake_net: Option<FakeNetwork>,
        relays: Vec<String>,
        lan_port: u16,
        platform: Box<dyn Platform>,
    ) -> Online {
        let mut o = Online {
            data_dir: data_dir.to_path_buf(),
            identity,
            signet,
            line,
            #[cfg(debug_assertions)]
            fake: None,
            fake_net,
            platform,
            ble: Arc::new(NoBle),
            relays,
            pool: decented_relays::RelayPool::global(),
            lan_port,
            rendezvous: Rendezvous::Relays,
            offline_net: false,
            force_lan_blocked: false,
            force_vpn: false,
            inbox: None,
            invites: Vec::new(),
            seen_invites: HashSet::new(),
            handled_invites: handled_invites::HandledInvites::open(data_dir, unix_now()),
            contacts_task: None,
            attest_task: None,
            profile_task: None,
            sign_out_task: None,
            sign_out_outcome: None,
            removal: None,
            name_queue: Vec::new(),
            name_task: None,
            name_gap_until: None,
            names_tried: HashSet::new(),
            key_retried: false,
            signing_in_with_signet: false,
            fake_approve: None,
            fake_delay: 1.2,
            #[cfg(test)]
            clock_ahead: 0,
            resume_gen: 0,
            profile_public: None,
            notice: None,
            dev: DevState::default(),
            demo_contacts: None,
            pending_link: None,
            pending_keep: None,
            pending_friend_link: None,
            notices: Vec::new(),
            friend_tasks: Vec::new(),
            updates: crate::release::updater(Some(data_dir)),
            background: session::BackgroundSlot::default(),
        };
        o.on_launch();
        o
    }

    /// Launch housekeeping: re-read contacts, listen for invites. A missing or
    /// ageing attestation is **not** re-minted here: that takes a tap in My
    /// Signet, so it waits until the player goes online
    /// ([`Online::prepare_online`]).
    fn on_launch(&mut self) {
        let ended = self.signet.friend_links_dropped_at_open();
        if ended > 0 {
            let links = if ended == 1 { "Your friend link ended".to_string() } else { format!("{ended} of your friend links ended") };
            self.notices.push(format!("{links}. Make a new one to share."));
        }
        if !self.signet.is_signed_in() {
            return;
        }
        self.profile_task = Some(self.signet.refresh_profile());
        // Contacts need a signer. Invites need only an attestation: a bunker
        // persona, or one that My Signet approved for online play.
        if self.signet.has_signer() {
            self.refresh_contacts_if_stale();
        }
        if self.signet.accepting_invites() {
            self.start_inbox();
        }
    }

    // ── Identity ──

    pub fn signet(&self) -> &Signet {
        &self.signet
    }

    pub fn is_fake(&self) -> bool {
        self.fake_net.is_some()
    }

    pub fn fake_network(&self) -> Option<&FakeNetwork> {
        self.fake_net.as_ref()
    }

    pub fn signed_in(&self) -> bool {
        self.signet.is_signed_in()
    }

    /// A signer stands behind the sign-in, so this install can be attested.
    /// `false` after Sign in with Signet gave no bunker.
    pub fn can_verify(&self) -> bool {
        self.signet.has_signer()
    }

    /// Signed in *and* this device holds a live attestation: online play is
    /// allowed (otherwise a My Signet tap mints one).
    pub fn ready_for_online(&self) -> bool {
        self.signet.is_signed_in() && self.signet.attestation_json().is_some()
    }

    /// The player is about to go online (Host, Join by code, a Keep, an invite). Asks
    /// My Signet for a fresh attestation when the stored one is missing, and
    /// quietly renews one that is running out. This is the only place the
    /// app asks; launching or resuming never does.
    pub fn prepare_online(&mut self) -> OnlinePrep {
        if !self.signet.is_signed_in() {
            return OnlinePrep::SignedOut;
        }
        if !self.signet.has_signer() {
            // Nothing can sign here: a stored approval is enough, else ask
            // (from the Play online screen, never by itself).
            return if self.stored_attestation_valid() { OnlinePrep::Ready } else { OnlinePrep::NeedsPermission };
        }
        let ready = self.ready_for_online();
        if (!ready || self.signet.needs_refresh(unix_now())) && self.attest_task.is_none() {
            self.attest_task = Some(self.signet.refresh_attestation());
        }
        if ready {
            OnlinePrep::Ready
        } else {
            OnlinePrep::NeedsConfirm
        }
    }

    /// Nearby play (LAN or Bluetooth) needs no sign-in and never asks for
    /// one. A player with a stored, still valid attestation shows it there as
    /// online; anyone else (signed out, not approved yet, or run out) plays as
    /// a guest: the name set on this phone, and no attestation.
    pub fn plays_as_guest(&self) -> bool {
        !self.stored_attestation_valid()
    }

    /// The name others see in a nearby game: a guest's is the one set on this
    /// phone (`fallback`), never a persona's name nobody could check.
    pub fn nearby_name(&self, fallback: &str) -> String {
        if self.plays_as_guest() {
            persona::wire_name(fallback)
        } else {
            self.play_name(fallback)
        }
    }

    /// What this phone sends about its player in a nearby game: the
    /// attestation and the inbox relays, or for a guest neither.
    pub fn nearby_proof(&self) -> (Option<String>, Vec<String>) {
        if self.plays_as_guest() {
            (None, Vec::new())
        } else {
            (self.attestation_json(), self.inbox_relays())
        }
    }

    /// The runtime identity for a nearby game, with [`Online::nearby_proof`]'s
    /// attestation attached.
    fn nearby_identity(&self) -> Identity {
        match self.nearby_proof().0 {
            Some(a) => self.identity.clone().with_attestation(a),
            None => self.identity.clone(),
        }
    }

    /// This device's clock in unix seconds (tests can set it ahead).
    pub fn clock_now(&self) -> u64 {
        #[cfg(test)]
        {
            unix_now() + self.clock_ahead
        }
        #[cfg(not(test))]
        {
            unix_now()
        }
    }

    /// A stored attestation that has not expired, by this device's own clock
    /// (checked here as well as inside the signet: nothing off-grid may start
    /// on one that has run out, and a peer re-checks it anyway).
    fn stored_attestation_valid(&self) -> bool {
        #[cfg(test)]
        let now = unix_now() + self.clock_ahead;
        #[cfg(not(test))]
        let now = unix_now();
        self.ready_for_online() && self.signet.attestation().is_some_and(|i| now <= i.valid_until)
    }

    pub fn persona(&self) -> Option<PublicKey> {
        self.signet.persona()
    }

    pub fn display_name(&self) -> Option<String> {
        self.signet.display_name()
    }

    /// The name used in matches: the persona's, else the local profile's.
    pub fn play_name(&self, fallback: &str) -> String {
        match self.display_name() {
            Some(n) => persona::wire_name(&n),
            None => persona::wire_name(fallback),
        }
    }

    pub fn runtime_pubkey(&self) -> PublicKey {
        PublicKey::from_byte_array(self.identity.pubkey().to_bytes())
    }

    /// The runtime keys: they sign the QUIC handshake and, in an online
    /// session, the seat-presence proof.
    pub fn runtime_keys(&self) -> &decented_net::Keys {
        self.identity.keys()
    }

    /// The runtime identity with the current attestation attached.
    pub fn identity_for_play(&self) -> Identity {
        match self.signet.attestation_json() {
            Some(a) => self.identity.clone().with_attestation(a),
            None => self.identity.clone(),
        }
    }

    pub fn attestation_json(&self) -> Option<String> {
        self.signet.attestation_json()
    }

    /// Start a sign-in. Every sign-in needs a runtime key no earlier sign-in
    /// used (the signet crate refuses a second use), so a refused key is
    /// replaced first. Only while signed out: a resumed session is tied to
    /// its key.
    pub fn sign_in(&mut self) -> SignIn {
        self.signing_in_with_signet = false;
        self.begin_sign_in()
    }

    /// Start **Sign in with Signet** (the main sign-in): the `?auth=1` link, no
    /// QR. Same key rules as [`Online::sign_in`].
    pub fn sign_in_with_signet(&mut self) -> SignIn {
        self.signing_in_with_signet = true;
        self.begin_sign_in()
    }

    fn begin_sign_in(&mut self) -> SignIn {
        self.key_retried = false;
        if !self.signet.is_signed_in() && self.signet.sign_in_refusal().is_some() {
            self.rotate_identity();
        }
        self.start_signet_sign_in()
    }

    fn start_signet_sign_in(&self) -> SignIn {
        if self.signing_in_with_signet {
            self.signet.sign_in_with_signet()
        } else {
            self.signet.sign_in()
        }
    }

    /// A sign-in came back `Failed` with `reason`. If that is the runtime-key
    /// refusal (the check in [`Online::sign_in`] missed it), rotate once and
    /// start again; `None` for any other failure, a second refusal, or when
    /// signed in.
    pub fn retry_sign_in_after_key_used(&mut self, reason: &str) -> Option<SignIn> {
        if reason != RUNTIME_KEY_USED || self.key_retried || self.signet.is_signed_in() {
            return None;
        }
        self.key_retried = true;
        self.rotate_identity();
        Some(self.start_signet_sign_in())
    }

    /// No sign-in is running (it was cancelled, it failed, or its screen is
    /// gone) and nobody is signed in: close the connection it was using.
    pub fn close_if_signed_out(&self) {
        if self.line.is_open() && !self.signet.is_signed_in() {
            self.line.close();
        }
    }

    /// Tests: My Signet's main connection is open.
    #[cfg(test)]
    pub fn signet_line_open(&self) -> bool {
        self.line.is_open()
    }

    /// Sign-in reached `AwaitingApproval`: a fake signer approves on its own
    /// after [`Online::fake_delay`]; the real one waits for the person.
    pub fn awaiting_approval(&mut self, si: &SignIn) {
        #[cfg(debug_assertions)]
        if self.fake.is_some() {
            let link = if si.has_qr() { si.nostrconnect_uri() } else { si.app_link() };
            self.fake_approve = Some((self.fake_delay, link.to_string()));
        }
        #[cfg(not(debug_assertions))]
        let _ = si;
    }

    /// Sign in with the fake signer right now, blocking up to `timeout`
    /// (screenshots, tests). True when signed in and attested.
    pub fn sign_in_blocking(&mut self, timeout: std::time::Duration) -> bool {
        self.sign_in_blocking_via(timeout, false)
    }

    /// Tests: [`Online::sign_in_blocking`] through Sign in with Signet (the
    /// only path that can end with no bunker).
    #[cfg(test)]
    pub fn sign_in_with_signet_blocking(&mut self, timeout: std::time::Duration) -> bool {
        self.sign_in_blocking_via(timeout, true)
    }

    fn sign_in_blocking_via(&mut self, timeout: std::time::Duration, with_signet: bool) -> bool {
        let mut si = if with_signet { self.sign_in_with_signet() } else { self.sign_in() };
        let deadline = std::time::Instant::now() + timeout;
        let delay = self.fake_delay;
        self.fake_delay = 0.0;
        let mut ok = false;
        while std::time::Instant::now() < deadline {
            while let Some(ev) = si.poll() {
                match ev {
                    decented_signet::SignInEvent::AwaitingApproval => self.awaiting_approval(&si),
                    decented_signet::SignInEvent::Attested { .. } => ok = true,
                    decented_signet::SignInEvent::NoBunker { .. } => ok = true,
                    decented_signet::SignInEvent::Failed { reason } => {
                        if let Some(again) = self.retry_sign_in_after_key_used(&reason) {
                            si = again;
                            break;
                        }
                        log::warn!("sign-in: {reason}");
                        self.fake_delay = delay;
                        return false;
                    }
                    decented_signet::SignInEvent::AttestationFailed { reason } => {
                        log::warn!("sign-in: {reason}");
                        self.fake_delay = delay;
                        return false;
                    }
                    _ => {}
                }
            }
            self.tick(0.0);
            if ok {
                self.signed_in_now();
                // Give the profile fetch a moment so the persona name shows.
                let until = std::time::Instant::now() + std::time::Duration::from_millis(600);
                while std::time::Instant::now() < until && self.display_name().is_some_and(|n| n.starts_with("npub")) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.fake_delay = delay;
        ok
    }

    /// Whether a fake signer stands in for My Signet.
    pub fn has_fake_signer(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.fake.is_some()
        }
        #[cfg(not(debug_assertions))]
        {
            false
        }
    }

    /// Sign-in finished: start the per-persona services.
    pub fn signed_in_now(&mut self) {
        self.notice = None;
        self.profile_task = Some(self.signet.refresh_profile());
        // No inbox until the persona can be attested (a bunker, or an approval).
        if self.signet.accepting_invites() {
            self.start_inbox();
        }
    }

    /// Sign out and fully separate personas: the next persona gets a fresh
    /// runtime key, so nothing links the two. It is local: nothing is
    /// published, so there is nothing to wait for.
    ///
    /// The outcome (see [`Online::take_sign_out_outcome`]) says whether
    /// anyone was signed in.
    pub fn sign_out(&mut self) {
        if self.sign_out_task.is_some() || !self.signet.is_signed_in() {
            return;
        }
        let task = self.signet.sign_out();
        if let Some(out) = task.poll() {
            let started = out.signed_out;
            self.sign_out_outcome = Some(out);
            if !started {
                return;
            }
        } else {
            self.sign_out_task = Some(task);
        }
        self.inbox = None;
        self.invites.clear();
        self.friend_tasks.clear();
        self.pending_friend_link = None;
        self.notice = None;
        self.attest_task = None;
        self.removal = None;
        self.name_queue.clear();
        // A lookup abandoned here may still be on the wire: the next one waits it out.
        if self.name_task.take().is_some() {
            self.name_gap_until = Some(std::time::Instant::now() + NAME_GAP_AFTER_ABANDON);
        }
        self.rotate_identity();
    }

    pub fn signing_out(&self) -> bool {
        self.sign_out_task.is_some()
    }

    /// What the last sign-out managed, once.
    pub fn take_sign_out_outcome(&mut self) -> Option<SignOutOutcome> {
        self.sign_out_outcome.take()
    }

    /// New runtime key; the persona services re-open on it.
    fn rotate_identity(&mut self) {
        let key = self.data_dir.join("identity.key");
        if let Err(e) = std::fs::remove_file(&key) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("could not retire the runtime key: {e}");
            }
        }
        self.identity = load_identity(&self.data_dir);
        let keys = signet_keys(&self.identity);
        self.signet = match &self.fake_net {
            Some(_) => {
                let mut cfg = signet_config(&self.data_dir, &self.signet.config().relays.clone());
                cfg.fetch_timeout = std::time::Duration::from_millis(400);
                // The fake network has only its own relay: no real sign-in defaults.
                cfg.signin_relays = Vec::new();
                Signet::with_connector(cfg, keys, self.line.clone())
            }
            None => Signet::with_connector(signet_config(&self.data_dir, &self.relays), keys, self.line.clone()),
        };
    }

    /// Tests: the invite inbox is open.
    #[cfg(test)]
    pub fn inbox_running(&self) -> bool {
        self.inbox.is_some()
    }

    /// Tests: the fake My Signet answers Sign in with Signet without a bunker.
    #[cfg(test)]
    pub fn fake_without_bunker(&mut self) {
        if let Some(f) = self.fake.as_mut() {
            f.no_bunker = true;
        }
    }

    /// Tests: the fake My Signet taps Allow on a Play online link.
    #[cfg(test)]
    pub fn fake_approve_permission(&self, link: &str) {
        if let Some(f) = &self.fake {
            f.approve(link);
        }
    }

    pub fn retry_attestation(&mut self) {
        if self.signet.has_signer() && self.attest_task.is_none() {
            self.attest_task = Some(self.signet.refresh_attestation());
        }
    }

    pub fn attesting(&self) -> bool {
        self.attest_task.is_some()
    }

    /// "Ask My Signet to play online" (`?action=app-permission`): the Play
    /// online screen starts it on a tap, never anything else.
    pub fn ask_online_permission(&self) -> PermissionAsk {
        self.signet.ask_online_permission()
    }

    /// A fresh link for an ask that is already under way: it waits only what
    /// is left of the player's wait (`wait`), and supersedes the older ask.
    pub fn ask_online_permission_within(&self, wait: std::time::Duration) -> PermissionAsk {
        self.signet.ask_online_permission_within(wait)
    }

    /// How long an online-play ask waits for its answer, from the first tap.
    pub fn permission_wait(&self) -> std::time::Duration {
        self.signet.permission_wait()
    }

    /// My Signet approved online play (the Play online screen): the persona
    /// can be attested now, so the invite inbox starts. A no-op when it
    /// already runs.
    pub fn permission_granted(&mut self) {
        if self.inbox.is_none() && self.signet.accepting_invites() {
            self.start_inbox();
        }
    }

    /// Until when the stored attestation lets this persona play online
    /// (`None`: none, or it has run out).
    pub fn online_allowed_until(&self) -> Option<u64> {
        self.stored_attestation_valid().then(|| self.signet.attestation().map(|i| i.valid_until)).flatten()
    }

    /// No signer, and an earlier approval has run out (this session): Settings
    /// says online play ended rather than "Not allowed yet".
    pub fn online_approval_ended(&self) -> bool {
        self.signet.is_signed_in()
            && !self.signet.has_signer()
            && self.signet.attestation().is_some()
            && !self.stored_attestation_valid()
    }

    /// No signer, and the approval has under 7 days left: Settings offers
    /// "Ask again".
    pub fn permission_renewal_due(&self) -> bool {
        self.signet.permission_renewal_due(unix_now())
    }

    // ── Settings ──

    /// Drop on-screen invites the book or the contacts no longer admit.
    fn recheck_invites(&mut self) {
        let signet = &self.signet;
        self.invites.retain(|i| signet.still_admits(i));
    }

    // ── Old public notes (Settings → "Remove my old public note") ──

    /// The signed-in persona has an old public note from an earlier version
    /// that this phone can still take back. Only then does Settings show the
    /// row.
    pub fn has_old_public_note(&self) -> bool {
        self.signet.persona().is_some_and(|p| self.signet.old_public_note_personas().contains(&p))
    }

    /// The player tapped "Remove my old public note": ask My Signet to sign
    /// one retraction. Never called by anything but that tap.
    pub fn remove_old_public_note(&mut self) {
        if self.removal.as_ref().is_some_and(|r| r.handle.is_some()) {
            return;
        }
        self.removal = Some(Removal { handle: Some(self.signet.retract_old_notes()), awaiting: false, relays: Vec::new(), outcome: None });
    }

    /// Where "Remove my old public note" stands (`None`: not started).
    pub fn removal_status(&self) -> Option<RemovalStatus> {
        let r = self.removal.as_ref()?;
        let mut lines: Vec<String> = Vec::new();
        let busy = r.handle.is_some();
        if busy && r.relays.is_empty() {
            lines.push(if r.awaiting { "Approve in My Signet…".to_string() } else { "Starting…".to_string() });
        }
        for (url, o) in &r.relays {
            lines.push(format!("{}: {}", relay_label(url), relay_outcome_text(*o)));
        }
        match &r.outcome {
            Some(Ok(true)) => lines.push("Done. Your old public note is removed.".into()),
            Some(Ok(false)) => lines.push("Couldn't remove it from the relays. Try again later.".into()),
            Some(Err(why)) => lines.push(why.clone()),
            None if busy && !r.relays.is_empty() => lines.push("Waiting for the other relays…".into()),
            None => {}
        }
        Some(RemovalStatus { busy, lines, done: matches!(r.outcome, Some(Ok(true))) })
    }

    fn poll_removal(&mut self) {
        let Some(r) = self.removal.as_mut() else { return };
        let Some(h) = &r.handle else { return };
        while let Some(ev) = h.poll() {
            match ev {
                RetractEvent::AwaitingSignature => r.awaiting = true,
                RetractEvent::Relay { url, outcome } => {
                    r.awaiting = false;
                    r.relays.retain(|(u, _)| *u != url);
                    r.relays.push((url, outcome));
                }
                RetractEvent::Finished(report) => {
                    r.relays = report.relays.clone();
                    r.outcome = Some(Ok(report.cleared));
                    r.handle = None;
                    break;
                }
                RetractEvent::Failed { reason } => {
                    r.outcome = Some(Err(reason));
                    r.handle = None;
                    break;
                }
            }
        }
    }

    pub fn relays(&self) -> &[String] {
        &self.relays
    }

    /// How a relay is doing: the dot, the last error, the response time.
    pub fn relay_view(&self, url: &str) -> decented_relays::RelayView {
        self.pool.view(url)
    }

    /// "Your relays are unreachable; using defaults" while every relay on the
    /// player's list is failing and the built-in defaults stand in.
    pub fn relay_notice(&self) -> Option<&'static str> {
        self.pool.refresh_fallback(&self.relays);
        self.pool.notice()
    }

    /// Tests: report relay outcomes to a pool of their own.
    #[cfg(test)]
    pub fn relay_pool(&self) -> Arc<decented_relays::RelayPool> {
        self.pool.clone()
    }

    /// Change the relay list (Settings). Re-opens the persona services on it.
    pub fn set_relays(&mut self, relays: Vec<String>) {
        if relays == self.relays {
            return;
        }
        self.updates.set_user_relays(relays.clone());
        self.relays = relays;
        if self.fake_net.is_none() {
            self.signet = Signet::with_connector(signet_config(&self.data_dir, &self.relays), signet_keys(&self.identity), self.line.clone());
            if self.signet.accepting_invites() {
                self.start_inbox();
            }
        }
    }

    // ── Network ──

    pub fn net_config(&self) -> NetConfig {
        let mut c = twang_session::net::net_config(&self.data_dir);
        c.relays = self.relays.clone();
        // Peers get the top of the player's relay list to send invites to.
        c.inbox_relays = self.inbox_relays();
        c.vpn_active = self.force_vpn || crate::platform::vpn_active();
        c.lan_port = self.lan_port;
        if self.offline_net {
            c = c.lan_only();
        }
        // Local sockets bypass a VPN (Android: bound to the Wi-Fi network).
        c.lan_socket_hook = crate::platform::lan_socket_hook();
        c
    }

    /// A VPN stops local connections ("Block connections without VPN"): the
    /// Nearby and Join screens say so. Learned when a local socket
    /// is bound or refused; [`Online::check_lan`] asks now.
    pub fn lan_blocked(&self) -> bool {
        self.force_lan_blocked || decented_net::lan_blocked()
    }

    /// Ask whether local sockets can bypass the VPN right now (a throwaway bind),
    /// so a screen can say so before anything fails.
    pub fn check_lan(&self) -> bool {
        self.force_lan_blocked || decented_net::check_lan_binding(&self.net_config())
    }

    /// Start hosting a room named after the persona.
    pub fn host_room(&self, name: &str) -> HostHandle {
        let cfg = self.net_config();
        let id = self.identity_for_play();
        let room = RoomInfo { name: name.to_string(), max_players: decented_net::MAX_PLAYERS };
        match &self.rendezvous {
            Rendezvous::Relays => decented_net::host(&cfg, &id, room),
            Rendezvous::Fake(hub) => decented_net::host_with_relay(&cfg, &id, room, Some(Box::new(hub.client()))),
        }
    }

    /// The configuration of nearby play, hosting or joining: no relays and no
    /// STUN, so nothing here reaches the internet and a room has no online
    /// code. A guest names no inbox relays either.
    pub fn nearby_net_config(&self) -> NetConfig {
        let mut c = self.net_config().lan_only();
        c.inbox_relays = self.nearby_proof().1;
        c
    }

    /// Start hosting a nearby-only room (the room a host protects: arming is
    /// LAN-only, so a room opened with relays can never arm).
    pub fn host_room_nearby(&self, name: &str) -> HostHandle {
        let cfg = self.nearby_net_config();
        let room = RoomInfo { name: name.to_string(), max_players: decented_net::MAX_PLAYERS };
        decented_net::host_with_relay(&cfg, &self.nearby_identity(), room, None)
    }

    pub fn join_code(&self, code: &str) -> ClientHandle {
        let cfg = self.net_config();
        let id = self.identity_for_play();
        match &self.rendezvous {
            Rendezvous::Relays => decented_net::join(&cfg, &id, code),
            Rendezvous::Fake(hub) => decented_net::join_with_relay(&cfg, &id, code, Box::new(hub.client())),
        }
    }

    /// Join a Keep by invite: the two halves of an invite link, with this
    /// phone's signed-in identity and the player's relays. The joiner refuses
    /// a host whose key is not `host_key`. There is no room code, so nothing
    /// here can re-dial one. The secret is never logged.
    pub fn join_invite(&self, host_key: [u8; 32], secret: &[u8; 32]) -> twang_session::net::QuicClient {
        let cfg = self.net_config();
        let id = self.identity_for_play();
        match &self.rendezvous {
            Rendezvous::Relays => twang_session::net::join_invite(&cfg, &id, secret, host_key),
            Rendezvous::Fake(hub) => twang_session::net::join_invite_with_relay(&cfg, &id, secret, host_key, Box::new(hub.client())),
        }
    }

    pub fn join_lan(&self, room: &LanRoom) -> ClientHandle {
        decented_net::join_lan(&self.nearby_net_config(), &self.nearby_identity(), room)
    }

    /// Whether the radio can do anything for this player right now.
    pub fn ble_state(&self) -> BleState {
        self.ble.state()
    }

    /// Open the Bluetooth door of a hosted room: advertise a fresh room id
    /// (name-free: the persona appears only after a joiner connects) and host
    /// the links that arrive. The LAN/WAN host and this one are one game
    /// ([`HostLink`]). The welcome every knocker receives before the host
    /// accepts names the room by its radio id alone ([`bluetooth_room_name`]),
    /// never the host's own name.
    pub fn start_bluetooth_host(&self, link: &host_link::HostLink, colour: u8) -> Result<(), String> {
        if self.ble.state() != BleState::Ready {
            return Err("Bluetooth isn't ready.".into());
        }
        // Host migration keeps the door shut while the room arms or is armed.
        if link.bluetooth_locked() {
            return Err(host_link::BT_LOCKED.into());
        }
        if !link.can_start_bluetooth() {
            return Err("Bluetooth has been switched on too many times in this game.".into());
        }
        let mut room_id = [0u8; 4];
        room_id.copy_from_slice(&nostr::Keys::generate().public_key().to_bytes()[..4]);
        let advert = BleAdvert::new(room_id, colour % 8);
        let links = self.ble.start_advertising(advert)?;
        let mut cfg = self.nearby_net_config();
        // Every opening signs its welcomes with its own one-time door key: a
        // stranger in range never learns the game key. A joiner gets it only
        // after Accept, bound to the door key (`ToClient::HostKey`).
        cfg.virtual_door_key = true;
        let room = RoomInfo { name: bluetooth_room_name(&advert), max_players: decented_net::MAX_PLAYERS };
        let handle = decented_net::host_virtual(&cfg, &self.nearby_identity(), room, links);
        if let Err(e) = link.start_bluetooth(handle, Arc::clone(&self.ble), advert) {
            self.ble.stop_advertising();
            return Err(e);
        }
        Ok(())
    }

    /// Join a game heard over Bluetooth. The link opens in the background; a
    /// failed connect shows as a failed join.
    pub fn join_ble(&self, seen: &BleSeen) -> Result<ClientHandle, String> {
        let link = self.ble.connect(&seen.device_id)?;
        Ok(decented_net::join_virtual(&self.nearby_net_config(), &self.nearby_identity(), link))
    }

    /// Join a room by its LAN address and token, as [`Online::join_lan`] does.
    pub fn join_addr(&self, addr: std::net::SocketAddr, token: &str) -> ClientHandle {
        decented_net::join_addr(&self.nearby_net_config(), &self.nearby_identity(), addr, token)
    }

    // ── Contacts and invites ──

    pub fn has_contacts_grant(&self) -> bool {
        self.signet.has_contacts_grant()
    }

    /// Visible contacts, Kin → Kith → Ken → others, blocked never included.
    pub fn contacts(&self) -> Vec<Contact> {
        let mut v: Vec<Contact> = match &self.demo_contacts {
            Some(d) => d.clone(),
            None => self.signet.contacts(),
        };
        v.retain(|c| !c.blocked);
        v.sort_by_key(|c| (tier_rank(c.tier), c.display_name.to_lowercase()));
        v
    }

    pub fn pair_contacts(&self) -> Result<ContactsPairing, String> {
        if self.signet.is_signed_in() && !self.signet.has_signer() {
            return Err(decented_signet::signin::NO_SIGNER_CONTACTS.into());
        }
        self.signet.pair_contacts()
    }

    pub fn refresh_contacts_now(&mut self) {
        if self.signet.has_contacts_grant() && self.contacts_task.is_none() {
            self.contacts_task = Some(self.signet.refresh_contacts());
        }
    }

    /// The cached contacts are past My Signet's staleness window (or absent
    /// while a grant exists): refresh before trusting them for invites.
    pub fn contacts_stale(&self) -> bool {
        self.signet.contacts_stale(unix_now())
    }

    /// Refresh contacts if stale (launch, resume, before showing invites).
    pub fn refresh_contacts_if_stale(&mut self) {
        if self.contacts_stale() {
            self.refresh_contacts_now();
        }
    }

    /// The app came back to the foreground.
    pub fn on_resume(&mut self) {
        self.resume_gen += 1;
        self.refresh_contacts_if_stale();
    }

    pub fn contacts_syncing(&self) -> bool {
        self.contacts_task.is_some()
    }

    /// Invite someone from the played-with book to the lobby with `code`.
    /// The invite lapses with the lobby (`expires_at`, unix seconds).
    pub fn send_invite(&self, to: &PlayedWithEntry, host_name: &str, code: &str, expires_at: u64) -> Task<Result<(), String>> {
        let payload = InvitePayload { host_name: host_name.to_string(), code: code.to_string(), expires_at };
        self.signet.send_invite(to, payload)
    }

    // ── The played-with book (Friends) ──

    /// The inbox relays this install puts in its hello, and listens on: up to 3
    /// `wss://` URLs from the top of the player's relay list (the signet's own
    /// answer, so the two cannot differ).
    pub fn inbox_relays(&self) -> Vec<String> {
        self.signet.inbox_relays()
    }

    /// The signed-in persona's book (a shared handle); `None` signed out.
    pub fn played_with(&self) -> Option<PlayedWithBook> {
        self.signet.played_with()
    }

    /// The book, most recent first, each entry with the My Signet contact it
    /// matches (name and tier). Blocked contacts are never in the list.
    pub fn friends(&self) -> Vec<Friend> {
        let Some(book) = self.signet.played_with() else { return Vec::new() };
        let contacts = self.signet.contact_book();
        let demo = self.demo_contacts.as_deref();
        book.list()
            .into_iter()
            .filter_map(|entry| {
                let key = entry.persona_key()?;
                if contacts.as_ref().is_some_and(|b| b.is_blocked(&key)) {
                    return None;
                }
                let contact = match demo {
                    Some(d) => d.iter().find(|c| c.identities.contains(&key)).cloned(),
                    None => contacts.as_ref().and_then(|b| b.find(&key).cloned()),
                };
                if contact.as_ref().is_some_and(|c| c.blocked) {
                    return None;
                }
                let name = match &contact {
                    Some(c) => c.display_name.clone(),
                    None if !entry.name.is_empty() => crate::ui::who::plain(&entry.name),
                    None => persona::short_npub(&key),
                };
                let tier = contact.as_ref().and_then(|c| c.tier);
                Some(Friend { entry, key, name, tier, is_contact: contact.is_some() })
            })
            .collect()
    }

    /// My Signet contacts who are not in the book, Kin first (blocked never).
    pub fn contacts_not_played(&self) -> Vec<Contact> {
        let book = self.signet.played_with();
        self.contacts()
            .into_iter()
            .filter(|c| !book.as_ref().is_some_and(|b| c.identities.iter().any(|k| b.by_persona(k).is_some())))
            .collect()
    }

    /// Forget one person (their entry leaves the book).
    pub fn forget_friend(&mut self, persona: &PublicKey) {
        if let Some(book) = self.signet.played_with() {
            if let Err(e) = book.forget(persona) {
                log::warn!("played-with: could not forget: {e}");
            }
        }
        self.recheck_invites();
    }

    /// A Friends screen opened: fetch the name of any entry that has none.
    /// Lookups run one at a time and never twice for the same persona in a
    /// session (docs/KIT.md rule 7).
    pub fn want_names(&mut self) {
        let Some(book) = self.signet.played_with() else { return };
        for e in book.list() {
            if !e.name.is_empty() {
                continue;
            }
            let Some(k) = e.persona_key() else { continue };
            if !self.names_tried.contains(&k) && !self.name_queue.contains(&k) {
                self.name_queue.push(k);
            }
        }
    }

    /// Name lookups waiting for their turn (tests).
    #[cfg(test)]
    pub fn names_queued(&self) -> usize {
        self.name_queue.len()
    }

    /// Name lookups running now: never more than one (tests).
    #[cfg(test)]
    pub fn names_in_flight(&self) -> usize {
        usize::from(self.name_task.is_some())
    }

    fn pump_names(&mut self) {
        if let Some((k, t)) = &self.name_task {
            let Some(found) = t.poll() else { return };
            let k = *k;
            self.name_task = None;
            self.name_gap_until = Some(std::time::Instant::now() + NAME_GAP);
            if let (Some(name), Some(book)) = (found, self.signet.played_with()) {
                let name = name.trim();
                if !name.is_empty() {
                    let _ = book.set_name(&k, name);
                }
            }
        }
        // One at a time, a pause after each: never a batch from one address.
        if self.name_gap_until.is_some_and(|t| std::time::Instant::now() < t) {
            return;
        }
        while self.name_task.is_none() && !self.name_queue.is_empty() {
            let k = self.name_queue.remove(0);
            if !self.names_tried.insert(k) {
                continue;
            }
            self.name_task = Some((k, self.signet.lookup_name(k)));
        }
    }

    fn start_inbox(&mut self) {
        self.inbox = Some(match self.signet.played_with() {
            Some(book) => self.signet.inbox_with(&book),
            None => self.signet.inbox(),
        });
    }

    /// Pending invites, newest first. One past its expiry is never listed,
    /// whatever the last frame's cleanup did or did not reach.
    pub fn invites(&self) -> Vec<Invite> {
        let now = unix_now();
        self.invites.iter().filter(|i| !i.is_expired(now)).cloned().collect()
    }

    /// Joined or dismissed: the invite leaves the queue and is remembered
    /// (30 days, on disk), so a relay replaying it never brings it back.
    pub fn dismiss_invite(&mut self, id: &str) {
        self.invites.retain(|i| i.id != id);
        self.handled_invites.add(id, unix_now());
    }

    /// Put an invite in the queue (also used by demos).
    pub fn push_invite(&mut self, inv: Invite) {
        if self.handled_invites.contains(&inv.id) {
            return;
        }
        if self.seen_invites.insert(inv.id.clone()) && !inv.is_expired(unix_now()) {
            self.invites.insert(0, inv);
            self.invites.truncate(8);
        }
    }

    /// Collect the links the OS has handed us (cold start, or an App Link
    /// that arrived while the game runs) into [`Online::pending_link`]; the
    /// newest good one wins. Anything on our invite path that doesn't parse is
    /// reported in the result so the player can be told.
    pub fn poll_links(&mut self) -> LinkIntake {
        let mut out = LinkIntake::default();
        while let Some(url) = self.platform.take_launch_link() {
            match friend_link::classify(&url, unix_now()) {
                friend_link::Launch::Link(l) => {
                    self.pending_friend_link = Some(l);
                    out.friend_queued = true;
                    continue;
                }
                friend_link::Launch::Invalid(why) => {
                    out.friend_invalid = Some(why);
                    continue;
                }
                friend_link::Launch::Other => {}
            }
            match crate::keeps::classify_launch(&url) {
                Some(crate::keeps::KeepLink::Invite(k)) => {
                    log::info!("launch link: join {}", crate::keeps::describe(&k));
                    self.pending_keep = Some(k);
                    self.pending_link = None;
                    out.queued = true;
                    continue;
                }
                Some(crate::keeps::KeepLink::Bad) => {
                    out.invalid = true;
                    continue;
                }
                None => {}
            }
            match invite_link::classify(&url) {
                invite_link::Launch::Invite(l) => {
                    self.pending_link = Some(l);
                    self.pending_keep = None;
                    out.queued = true;
                }
                invite_link::Launch::Invalid => out.invalid = true,
                invite_link::Launch::Other => {}
            }
        }
        out
    }

    // ── Friend links ──

    /// The name a friend link carries for you.
    pub fn friend_name(&self) -> Option<String> {
        self.signet.friend_name()
    }

    /// A new friend link for the signed-in persona, or why not.
    pub fn create_friend_link(&self) -> Result<FriendLink, String> {
        self.signet.create_friend_link()
    }

    pub fn friend_links(&self) -> Vec<LiveFriendLink> {
        self.signet.friend_links()
    }

    pub fn cancel_friend_link(&self, link: &FriendLink) -> bool {
        self.signet.cancel_friend_link(&link.hash())
    }

    /// People who used one of your links and wait for Add or Decline.
    pub fn friend_hellos(&self) -> Vec<FriendHello> {
        self.signet.friend_hellos()
    }

    pub fn pending_friend_links(&self) -> Vec<PendingFriendLink> {
        self.signet.pending_friend_links()
    }

    /// Add the person behind a hello. The result comes back as a notice.
    pub fn accept_friend_hello(&mut self, id: &str) {
        self.friend_tasks.push(FriendTask::Accept(self.signet.accept_hello(id)));
    }

    pub fn decline_friend_hello(&mut self, id: &str) {
        self.signet.decline_hello(id);
    }

    /// Send your details to the owner of `link`. The result comes back as a notice.
    pub fn use_friend_link(&mut self, link: &FriendLink) {
        self.friend_tasks.push(FriendTask::Send(self.signet.use_friend_link(link)));
    }

    /// Say something at the next frame (a toast).
    pub fn notice(&mut self, line: impl Into<String>) {
        self.notices.push(line.into());
    }

    /// The lines waiting for a toast, oldest first.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    fn pump_friends(&mut self) {
        let mut i = 0;
        while i < self.friend_tasks.len() {
            let line = match &self.friend_tasks[i] {
                FriendTask::Accept(t) => t.poll().map(|r| match r {
                    Ok(e) => format!("{} added.", friend_label(&e)),
                    Err(e) => friendly_error(&e),
                }),
                FriendTask::Send(t) => t.poll().map(|r| match r {
                    Ok(()) => "Sent. You'll be friends once they add you.".to_string(),
                    Err(e) => friend_send_error(&e),
                }),
            };
            match line {
                Some(l) => {
                    self.friend_tasks.remove(i);
                    self.notices.push(l);
                }
                None => i += 1,
            }
        }
        for ev in self.signet.take_friend_events() {
            match ev {
                FriendEvent::Added { name, persona } => {
                    // The name is their own claim: a contact is named by your label,
                    // anyone else by the name they gave and their short npub.
                    let who = match self.contacts().iter().find(|c| c.identities.contains(&persona)) {
                        Some(c) => c.display_name.clone(),
                        None if name == persona::short_npub(&persona) => name,
                        None => format!("{} ({})", crate::ui::who::plain(&name), persona::short_npub(&persona)),
                    };
                    self.notices.push(format!("{who} added you. You're friends now."));
                }
            }
        }
    }

    // ── The frame ──

    /// Host migration: where a match whose standby must outlive its screen
    /// goes ([`session::OnlineMatch::enable_migration`]).
    pub fn background_slot(&self) -> session::BackgroundSlot {
        self.background.clone()
    }

    /// A standby (or its seatless successor) still runs with no screen.
    pub fn has_background(&self) -> bool {
        self.background.has_any()
    }

    /// What host migration needs from this install to arm a room it hosts
    /// or joins: the network config, the runtime identity and the slot for a
    /// standby that outlives its screen.
    pub fn arming_setup(&self) -> session::ArmingSetup {
        session::ArmingSetup { cfg: self.net_config(), identity: self.identity_for_play(), background: self.background_slot() }
    }

    /// [`Online::arming_setup`] for a nearby-only room: the armed room it
    /// opens stays off the relays too.
    pub fn arming_setup_nearby(&self) -> session::ArmingSetup {
        session::ArmingSetup { cfg: self.nearby_net_config(), identity: self.nearby_identity(), ..self.arming_setup() }
    }

    pub fn tick(&mut self, dt: f32) {
        self.background.pump();
        self.updates.tick(dt, &mut *self.platform);
        if let Some((left, uri)) = self.fake_approve.as_mut() {
            *left -= dt;
            if *left <= 0.0 {
                #[cfg(debug_assertions)]
                if let Some(f) = &self.fake {
                    f.approve(uri);
                }
                let _ = uri;
                self.fake_approve = None;
            }
        }
        if let Some(t) = &self.attest_task {
            if let Some(r) = t.poll() {
                self.attest_task = None;
                match r {
                    Ok(_) => self.notice = None,
                    Err(e) => {
                        log::warn!("attestation refresh failed: {e}");
                        self.notice = Some("Couldn't confirm with My Signet. Tap Host or Join to try again.".into());
                    }
                }
            }
        }
        if let Some(t) = &self.contacts_task {
            if let Some(r) = t.poll() {
                self.contacts_task = None;
                // Held invites are released by the inbox itself; the ones on
                // screen are re-checked against the fresh contacts.
                if let Err(e) = r {
                    log::info!("contacts refresh: {e}");
                }
                self.recheck_invites();
            }
        }
        if let Some(t) = &self.sign_out_task {
            if let Some(out) = t.poll() {
                self.sign_out_task = None;
                self.sign_out_outcome = Some(out);
            }
        }
        if let Some(t) = &self.profile_task {
            if t.poll().is_some() {
                self.profile_task = None;
            }
        }
        let mut got = Vec::new();
        if let Some(inbox) = &self.inbox {
            while let Some(inv) = inbox.poll() {
                got.push(inv);
            }
        }
        for inv in got {
            log::info!("invite received");
            // The sender played on a new install: the book follows it.
            if inv.new_runtime.is_some() {
                if let Some(book) = self.signet.played_with() {
                    if let Err(e) = book.rekey(&inv.persona, &inv.runtime, &inv.attestation, unix_now()) {
                        log::warn!("played-with: could not rekey: {e}");
                    }
                }
            }
            self.push_invite(inv);
        }
        self.poll_removal();
        self.pump_names();
        self.pump_friends();
        let now = unix_now();
        self.invites.retain(|i| !i.is_expired(now));
    }
}

/// The name to show for a book entry that may have none.
fn friend_label(e: &PlayedWithEntry) -> String {
    if !e.name.is_empty() {
        return crate::ui::who::plain(&e.name);
    }
    match e.persona_key() {
        Some(k) => persona::short_npub(&k),
        None => "They".to_string(),
    }
}

/// Plain words for a failed hello.
fn friend_send_error(e: &str) -> String {
    if e.contains("couldn't reach") {
        "Couldn't reach their relays. Try the link again in a moment.".into()
    } else if e.contains("sign in") || e.contains("expired; refresh") {
        CONFIRM_TO_PLAY.into()
    } else {
        friendly_error(e)
    }
}

/// What a failed network step says, in one wording everywhere (sign-in, join,
/// Play online, hosting, the relay dots):
/// * the app may not use the network (the OS's EACCES/EPERM, or the socket
///   probe is refused; GrapheneOS's Network toggle): [`crate::platform::NO_NETWORK`];
/// * no route (airplane mode, no Wi-Fi or data): [`crate::platform::NO_CONNECTION`];
/// * an address that cannot be looked up: [`crate::platform::NO_LOOKUP`];
/// * anything else, a relay's own rejection included, keeps its text.
pub fn friendly_error(why: &str) -> String {
    friendly_error_with(why, crate::platform::no_network_access)
}

/// [`friendly_error`] with the "may this app open a socket at all" probe
/// supplied (asked only when the text itself does not say it was refused).
pub fn friendly_error_with(why: &str, denied: impl FnOnce() -> bool) -> String {
    use crate::platform::{classify_network_failure, NetFailure, NO_CONNECTION, NO_LOOKUP, NO_NETWORK};
    let kind = classify_network_failure(why);
    if kind == Some(NetFailure::Refused) || denied() {
        return NO_NETWORK.to_string();
    }
    match kind {
        Some(NetFailure::Unreachable) => NO_CONNECTION.to_string(),
        Some(NetFailure::Lookup) => NO_LOOKUP.to_string(),
        _ => why.to_string(),
    }
}

/// What the lobby says when the hosted room failed to open (`why`: the
/// transport's reason): the plain network message when that is the cause,
/// else the usual line.
pub fn room_failure_text(why: &str) -> String {
    room_failure_text_with(why, crate::platform::no_network_access)
}

fn room_failure_text_with(why: &str, denied: impl FnOnce() -> bool) -> String {
    let plain = friendly_error_with(why, denied);
    if plain != why {
        plain
    } else {
        "Couldn't open the room. Leave and try again.".to_string()
    }
}

fn tier_rank(t: Option<decented_signet::Tier>) -> u8 {
    match t {
        Some(decented_signet::Tier::Kin) => 0,
        Some(decented_signet::Tier::Kith) => 1,
        Some(decented_signet::Tier::Ken) => 2,
        _ => 3,
    }
}

fn load_identity(dir: &Path) -> Identity {
    match Identity::load_or_create(dir) {
        Ok(i) => i,
        Err(e) => {
            log::warn!("identity: {e}; using a throwaway key");
            Identity::ephemeral()
        }
    }
}

#[cfg(test)]
mod friendly_tests {
    use super::*;
    use crate::platform::{NO_CONNECTION, NO_LOOKUP, NO_NETWORK};

    #[test]
    fn each_cause_gets_its_own_plain_message_and_a_relay_rejection_keeps_its_detail() {
        for raw in ["IO error: Permission denied (os error 13)", "Operation not permitted (os error 1)"] {
            assert_eq!(friendly_error_with(raw, || panic!("the text already says so")), NO_NETWORK, "{raw}");
        }
        assert_eq!(friendly_error_with("Network is unreachable (os error 101)", || false), NO_CONNECTION);
        assert_eq!(friendly_error_with("failed to lookup address information: Temporary failure in name resolution", || false), NO_LOOKUP);
        for rejection in ["blocked: pubkey not allowed", "restricted: permission denied"] {
            assert_eq!(friendly_error_with(rejection, || false), rejection);
        }
        // Sockets refused: that is the cause, whatever the text says.
        assert_eq!(friendly_error_with("blocked: pubkey not allowed", || true), NO_NETWORK);
        assert_eq!(friendly_error_with("Network is unreachable (os error 101)", || true), NO_NETWORK);
        assert_eq!(friend_send_error("relay said blocked"), "relay said blocked");
        assert_eq!(room_failure_text_with("bind: Permission denied (os error 13)", || false), NO_NETWORK);
        assert_eq!(room_failure_text_with("Network is unreachable (os error 101)", || false), NO_CONNECTION);
        assert_eq!(room_failure_text_with("address in use", || false), "Couldn't open the room. Leave and try again.");
    }
}
