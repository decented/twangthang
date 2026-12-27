//! Actual admitted QUIC lobby bootstrap. These fixtures freeze native updates;
//! they do not claim app consent or automatic promotion. The real subprocess
//! kill trial (a SIGKILLed `twang-headless migration-host`) is in
//! `subprocess_kill`.
use decented_net::migration::*;
use decented_net::{Identity, NetConfig, RoomInfo};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use twang_core::{BallId, Difficulty};
use twang_session::{
    migration,
    net::{QuicClient, QuicHost},
    transport::*,
    BallState, BotCrew, ClientPhase, ClientSession, HostAuthority, HostConfig, PersonaCheck,
};
#[path = "migration/subprocess_kill.rs"]
mod subprocess_kill;

#[derive(Clone)]
struct HostLink(Arc<Mutex<QuicHost>>, Arc<Mutex<BTreeSet<PeerKey>>>);
impl HostTransport for HostLink {
    fn poll(&mut self) -> Option<HostNetEvent> {
        let event = self.0.lock().unwrap().poll()?;
        if let HostNetEvent::Joined { peer, .. } = &event {
            self.1.lock().unwrap().insert(*peer);
        }
        Some(event)
    }
    fn send_reliable(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(peer, bytes);
    }
    fn send_lossy(&mut self, peer: PeerKey, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(peer, bytes);
    }
    fn kick(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().kick(peer);
    }
    fn disconnect(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().disconnect(peer);
    }
    fn confirm_timeout(&mut self, peer: PeerKey) {
        self.0.lock().unwrap().confirm_timeout(peer);
    }
    fn set_open(&mut self, open: bool) {
        self.0.lock().unwrap().set_open(open);
    }
    fn set_open_keeping_token(&mut self, open: bool) {
        self.0.lock().unwrap().set_open_keeping_token(open);
    }
    fn rtt_ms(&self, peer: PeerKey) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms(peer)
    }
    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown();
    }
}
#[derive(Clone)]
struct ClientLink(Arc<Mutex<QuicClient>>);
impl ClientTransport for ClientLink {
    fn poll(&mut self) -> Option<ClientNetEvent> {
        self.0.lock().unwrap().poll()
    }
    fn send_reliable(&mut self, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_reliable(bytes);
    }
    fn send_lossy(&mut self, bytes: Vec<u8>) {
        self.0.lock().unwrap().send_lossy(bytes);
    }
    fn rtt_ms(&self) -> Option<u32> {
        self.0.lock().unwrap().rtt_ms()
    }
    fn close(&mut self) {
        self.0.lock().unwrap().close();
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn approved() -> Identity {
    signed_until(
        &Identity::ephemeral(),
        unix_now() + decented_signet::attestation::VALIDITY_SECS,
    )
}
fn signed_until(runtime: &Identity, until: u64) -> Identity {
    let persona = nostr::Keys::generate();
    let event = decented_signet::attestation::unsigned_attestation(
        twang_session::net::APP_TAG,
        &persona.public_key(),
        &nostr::PublicKey::from_byte_array(runtime.pubkey().to_bytes()),
        until - decented_signet::attestation::VALIDITY_SECS,
    )
    .sign_with_keys(&persona)
    .unwrap();
    runtime
        .clone()
        .with_attestation(serde_json::to_string(&event).unwrap())
}
fn admission() -> PersonaCheck {
    PersonaCheck::new(|p| {
        let key = nostr::PublicKey::from_byte_array(p.pubkey);
        decented_signet::attestation::verify_attestation(
            twang_session::net::APP_TAG,
            p.attestation.as_deref().ok_or("missing attestation")?,
            &key,
            unix_now(),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })
}
fn persona(id: &Identity) -> PeerPersona {
    PeerPersona {
        pubkey: id.pubkey().to_bytes(),
        attestation: id.attestation().map(str::to_owned),
        inbox_relays: vec![],
    }
}
#[track_caller]
fn bounded(started: Instant) {
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "QUIC setup deadline"
    );
    std::thread::sleep(Duration::from_millis(1));
}
/// The no-progress freeze on real time. The client rule
/// (`stale`, `migration/players.rs`) freezes on the first frame whose local
/// time is `FREEZE_AFTER_MS` or more past the last committed progress. So
/// `after` (frozen time minus last progress) is at least the constant, and
/// the frame before (`gap` ms earlier, as measured) was still under it:
/// `after < FREEZE_AFTER_MS + gap`. Unloaded a frame is a few ms; a slow
/// frame widens the bound by exactly that frame, and an early freeze or one
/// that skipped a due frame still fails.
#[track_caller]
fn assert_froze_by_rule(who: &str, after: u64, gap: u64) {
    assert!(
        after >= migration::FREEZE_AFTER_MS,
        "{who} froze {after} ms after its last progress (early)"
    );
    assert!(
        after < migration::FREEZE_AFTER_MS + gap,
        "{who} froze {after} ms after its last progress, {gap} ms after its previous frame"
    );
}
/// Promote on the standby's own watch, on real time: the runner samples its
/// clock, so only a `Stale` refusal (watch not yet expired) is retried, about
/// every 5 ms, within a deadline. Any other outcome is returned as it is.
/// Poll a term-0 original until it reads the standby's `Promote`, calling
/// `between` before each poll. A standby that promoted stops answering, so
/// the original's watch may pause it first, softly (`BACKUP_LOST`, never
/// latched): it keeps polling and still reads `Promote`. Returns whether it
/// was paused before `Promote`.
fn poll_until_promoted(
    live: &mut migration::LivePrimary,
    started: Instant,
    mut between: impl FnMut(),
) -> bool {
    let backup_lost = Error::Invalid(migration::BACKUP_LOST);
    let mut paused = false;
    loop {
        let reason = live.paused();
        assert!(
            reason.as_ref().is_none_or(|r| *r == backup_lost),
            "{reason:?}"
        );
        paused |= reason.is_some();
        between();
        let events = live
            .poll()
            .unwrap_or_else(|error| panic!("original refused before Promote: {error:?}"));
        if events
            .iter()
            .any(|event| matches!(event, migration::RuntimeEvent::Promoted(_)))
        {
            assert!(live.failure().is_none(), "{:?}", live.failure());
            return paused;
        }
        bounded(started);
    }
}
fn promote_on_watch(
    mut standby: migration::LiveStandby,
) -> std::result::Result<migration::PromotedStandby, migration::PromoteRefused> {
    let waiting = Instant::now();
    loop {
        match standby.promote() {
            Err(migration::PromoteRefused {
                error: Error::Stale,
                standby: Some(back),
            }) => standby = *back,
            result => return result,
        }
        assert!(
            waiting.elapsed() < Duration::from_secs(2),
            "the watch never expired"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
/// `N` remote humans (index 0 is the standby device), the original's own
/// host-player seat and `7 - N` bots: eight seats.
struct Lobby<const N: usize = 2> {
    cfg: NetConfig,
    original: Identity,
    identities: [Identity; N],
    admission: PersonaCheck,
    network: HostLink,
    links: [ClientLink; N],
    host: HostAuthority,
    bots: BotCrew,
    me: Option<ClientSession>,
    clients: [ClientSession; N],
    peers: [PeerKey; N],
    /// Migration messages each client's session surfaced, for scripted peers
    /// and checks (arming tests).
    seen: [Vec<twang_session::proto::ToClientMigration>; N],
}
impl Lobby {
    fn new() -> Self {
        Self::build()
    }
}
impl<const N: usize> Lobby<N> {
    fn build() -> Self {
        Self::build_room(true, false, false)
    }
    /// `own`: the original's own host-player seat plays (a phone host);
    /// without it the host is dedicated. `online`: the room is opened with
    /// an online code (relays configured; the players still join over the
    /// LAN). `bluetooth`: every player joins over a virtual (Bluetooth) link.
    fn build_room(own: bool, online: bool, bluetooth: bool) -> Self {
        let mut cfg = NetConfig::new(
            std::env::temp_dir().join("twang-migration-unused"),
            twang_session::net::APP_TAG,
        )
        .lan_only();
        let original = approved();
        let identities: [Identity; N] = std::array::from_fn(|_| approved());
        let admission = admission();
        let room = RoomInfo {
            name: "Consent test".into(),
            max_players: 8,
        };
        let mut radio = None;
        let handle = if bluetooth {
            // A virtual host withholds its attestation by default; Twang
            // joins require it.
            cfg.withhold_host_attestation = Some(false);
            let (tx, rx) = decented_net::virtual_link_queue(16);
            radio = Some(tx);
            decented_net::host_virtual(&cfg, &original, room, rx)
        } else if online {
            let mut online_cfg = cfg.clone();
            online_cfg.relays = vec!["wss://relay.invalid".into()];
            decented_net::host_with_relay(
                &online_cfg,
                &original,
                room,
                Some(Box::new(decented_net::relay::FakeRelayHub::new().client())),
            )
        } else {
            decented_net::host(&cfg, &original, room)
        };
        let network = HostLink(
            Arc::new(Mutex::new(QuicHost::new(handle))),
            Arc::new(Mutex::new(BTreeSet::new())),
        );
        let started = Instant::now();
        let (addr, token) = loop {
            let mut n = network.0.lock().unwrap();
            assert!(n.poll().is_none());
            assert!(n.failure().is_none(), "listener: {:?}", n.failure());
            if n.is_ready() {
                let h = n.handle().unwrap();
                break (
                    h.local_addr()
                        .map(|a| std::net::SocketAddr::from(([127, 0, 0, 1], a.port()))),
                    h.lan_token(),
                );
            }
            drop(n);
            bounded(started);
        };
        let links = identities.each_ref().map(|id| {
            let handle = match (&radio, addr) {
                (Some(radio), _) => {
                    let (joiner, host_end) = decented_net::virtual_pair("BLE", "host", 256);
                    radio.try_send(host_end).expect("the host takes the link");
                    decented_net::join_virtual(&cfg, id, joiner)
                }
                (None, Some(addr)) => decented_net::join_addr(&cfg, id, addr, &token),
                (None, None) => panic!("a LAN room has an address"),
            };
            ClientLink(Arc::new(Mutex::new(QuicClient::new(handle))))
        });
        let mut clients: [ClientSession; N] = std::array::from_fn(|i| {
            let (name, style) = match i {
                0 => ("Backup".to_owned(), 0u8),
                1 => ("Other".to_owned(), 1u8),
                i => (format!("Other{i}"), i as u8 + 1),
            };
            ClientSession::new(Box::new(links[i].clone()), &name, style)
        });
        let hub = LoopbackHub::new(LoopClock::manual().0, 91);
        let mut host = HostAuthority::new(
            Box::new(MuxHostTransport::new(hub.host(), Box::new(network.clone()))),
            HostConfig {
                require_persona: Some(admission.clone()),
                host_pubkey: Some(original.pubkey().to_bytes()),
                seed: Some(91),
                ..HostConfig::default()
            },
        );
        let (key, signer) = twang_session::presence::signer_from_keys(original.keys());
        host.set_presence_signer(key, signer);
        let mut me = own.then(|| {
            let mut me = ClientSession::new(
                Box::new(hub.connect_as(LoopbackConfig::PERFECT, Some(persona(&original)))),
                "Original",
                2u8,
            );
            me.set_host_seat(original.pubkey().to_bytes());
            let (key, signer) = twang_session::presence::signer_from_keys(original.keys());
            me.set_presence_signer(key, signer);
            me
        });
        for (c, id) in clients.iter_mut().zip(&identities) {
            let (key, signer) = twang_session::presence::signer_from_keys(id.keys());
            c.set_presence_signer(key, signer);
        }
        let mut bots = BotCrew::new(hub, Difficulty::Normal, 92);
        for n in 0..7 - N {
            bots.add_bot(&host, Difficulty::Normal, &format!("Bot{n}"))
                .unwrap();
        }
        let seats = N + usize::from(own) + 7 - N;
        let mut drained = 0;
        loop {
            host.update(0);
            // Bluetooth joiners wait at the door for the host's Accept.
            for request in host.join_requests() {
                assert!(host.accept_pending(request.peer));
            }
            bots.update(0);
            if let Some(me) = me.as_mut() {
                me.update(0);
            }
            for c in &mut clients {
                c.update(0);
                if let ClientPhase::ConfirmHost(h) = c.phase() {
                    assert_eq!(h.pubkey, original.pubkey().to_hex());
                    admission
                        .check(Some(&PeerPersona {
                            pubkey: original.pubkey().to_bytes(),
                            attestation: h.attestation.clone(),
                            inbox_relays: h.inbox_relays.clone(),
                        }))
                        .unwrap();
                    c.confirm_host();
                }
                assert!(
                    !matches!(
                        c.phase(),
                        ClientPhase::Failed(_)
                            | ClientPhase::Rejected(_)
                            | ClientPhase::Disconnected(_)
                    ),
                    "join: {:?}",
                    c.phase()
                );
            }
            if host.human_count() == N + usize::from(own)
                && clients
                    .iter()
                    .all(|c| matches!(c.phase(), ClientPhase::Lobby))
                && clients
                    .iter()
                    .all(|c| c.lobby().is_some_and(|l| l.players.len() == seats))
                && me
                    .as_ref()
                    .is_none_or(|me| me.lobby().is_some_and(|l| l.players.len() == seats))
            {
                drained += 1;
                if drained == 20 {
                    break;
                }
            }
            bounded(started);
        }
        let peers = identities.each_ref().map(|id| {
            *network
                .1
                .lock()
                .unwrap()
                .iter()
                .find(|&&p| {
                    network
                        .0
                        .lock()
                        .unwrap()
                        .migration_peer_key(p, &admission)
                        .is_ok_and(|k| k == id.pubkey().to_bytes())
                })
                .unwrap()
        });
        Self {
            cfg,
            original,
            identities,
            admission,
            network,
            links,
            host,
            bots,
            me,
            clients,
            peers,
            seen: std::array::from_fn(|_| Vec::new()),
        }
    }
    fn offer(&mut self) -> migration::LobbyOffer {
        migration::LobbyOffer::prepare(
            &mut self.host,
            &mut self.bots,
            &self.network.0.lock().unwrap(),
            self.original.keys(),
            self.peers[0],
            0,
        )
        .unwrap()
    }
    fn consent(&self, offer: &migration::LobbyOffer) -> Descriptor {
        migration::consent_lobby_offer(
            &self.links[0].0.lock().unwrap(),
            &self.identities[0],
            self.network.0.lock().unwrap().code().unwrap(),
            &offer.descriptor().encode().unwrap(),
            &self.admission,
        )
        .unwrap()
    }
    fn connect_pair_as(
        &self,
        descriptor: &Descriptor,
        standby: &Identity,
        original: &Identity,
    ) -> (QuicHost, QuicClient, PeerKey) {
        let started = Instant::now();
        let root = &descriptor.root;
        let code = self.network.0.lock().unwrap().code().unwrap().to_owned();
        let mut listener = QuicHost::new(
            decented_net::host_standby(&self.cfg, standby, &code, descriptor.clone()).unwrap(),
        );
        let (addr, token) = loop {
            assert!(listener.poll().is_none());
            if listener.is_ready() {
                let h = listener.handle().unwrap();
                break (
                    std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
                    h.lan_token(),
                );
            }
            bounded(started);
        };
        let binding = ConnectionBinding {
            session: root.session,
            descriptor: root.digest().unwrap(),
            term: 0,
            client: LinkRole::Original,
            server: LinkRole::Standby,
        };
        let mut link = QuicClient::new(
            decented_net::join_session_addr(
                &self.cfg,
                original,
                addr,
                &token,
                binding,
                standby.pubkey(),
            )
            .unwrap(),
        );
        let mut peer = None;
        loop {
            if let Some(HostNetEvent::Joined { peer: p, .. }) = listener.poll() {
                peer = Some(p);
            }
            let _ = link.poll();
            if peer.is_some() && link.migration_keys(&self.admission).is_ok() {
                break;
            }
            bounded(started);
        }
        let peer = peer.unwrap();
        (listener, link, peer)
    }
}

fn activation<const N: usize>(
    lobby: &mut Lobby<N>,
    original: Option<&Identity>,
) -> (
    migration::LobbyActivation,
    migration::LobbyStandby,
    Descriptor,
    Hash,
) {
    let offer = lobby.offer();
    let consent = lobby.consent(&offer);
    let consented = offer
        .accept(
            &lobby.host,
            &lobby.bots,
            &lobby.network.0.lock().unwrap(),
            lobby.peers[0],
            consent,
        )
        .unwrap();
    let descriptor = consented.descriptor().clone();
    let initial = consented.initial_hash().unwrap();
    let (listener, link, peer) = lobby.connect_pair_as(
        &descriptor,
        &lobby.identities[0],
        original.unwrap_or(&lobby.original),
    );
    let sink = migration::LobbyStandby::new(
        descriptor.clone(),
        listener,
        peer,
        0,
        lobby.admission.clone(),
    )
    .unwrap();
    let mut source = consented.into_activation(link, 0).unwrap();
    // Synthetic runtime votes stand in for the not-yet-wired app capability UI.
    for id in std::iter::once(&lobby.original).chain(lobby.identities.iter()) {
        let member = descriptor
            .root
            .members
            .iter()
            .find(|m| m.key == Some(id.pubkey().to_bytes()))
            .unwrap();
        source
            .acknowledge(
                CapabilityAck::sign(&descriptor.root, member.player, initial, 1, id.keys())
                    .unwrap(),
                0,
            )
            .unwrap();
    }
    (source, sink, descriptor, initial)
}
fn transfer(
    source: &mut migration::LobbyActivation,
    sink: &mut migration::LobbyStandby,
    started: Instant,
) {
    loop {
        let now = started.elapsed().as_millis() as u64;
        assert!(!source.poll(now).unwrap());
        if sink.poll(now).unwrap() {
            break;
        }
        bounded(started);
    }
}
fn services<const N: usize>(lobby: &Lobby<N>) -> migration::Services {
    migration::Services {
        admission: Some(lobby.admission.clone()),
        presence: Some(twang_session::presence::signer_from_keys(
            lobby.identities[0].keys(),
        )),
    }
}

#[test]
fn admitted_eight_seat_lobby_restores_exact_native_state_before_armed() {
    let mut lobby = Lobby::new();
    let (descriptor, primary, standby, started, clock) = complete_bootstrap(&mut lobby);
    continue_native_commits(lobby, descriptor, primary, standby, started, clock);
}
fn complete_bootstrap<const N: usize>(
    lobby: &mut Lobby<N>,
) -> (
    Descriptor,
    migration::PrimaryBootstrap,
    migration::StandbyBootstrap,
    Instant,
    migration::RunnerClock,
) {
    complete_bootstrap_as(lobby, None)
}
/// `original` replaces the original's attested identity on the pair link only.
fn complete_bootstrap_as<const N: usize>(
    lobby: &mut Lobby<N>,
    original: Option<&Identity>,
) -> (
    Descriptor,
    migration::PrimaryBootstrap,
    migration::StandbyBootstrap,
    Instant,
    migration::RunnerClock,
) {
    assert_eq!(lobby.clients[0].lobby().unwrap().players.len(), 8);
    let (mut source, mut sink, descriptor, initial) = activation(lobby, original);
    assert_eq!(descriptor.root.members.len(), 8);
    assert_eq!(
        descriptor
            .root
            .members
            .iter()
            .filter(|m| m.key.is_some())
            .count(),
        N + 1
    );
    // The device clock starts first, so every runner sample is at or after
    // the activation times taken from `started` below.
    let clock = migration::RunnerClock::start();
    let started = Instant::now();
    transfer(&mut source, &mut sink, started);
    let mut sink = sink
        .arm(
            lobby.identities[0].keys(),
            started.elapsed().as_millis() as u64,
            || services(lobby),
        )
        .unwrap();
    loop {
        let now = started.elapsed().as_millis() as u64;
        assert!(sink.poll(now).unwrap());
        if source.poll(now).unwrap() {
            break;
        }
        bounded(started);
    }
    let standby = sink.finish(started.elapsed().as_millis() as u64).unwrap();
    let primary = source.finish(started.elapsed().as_millis() as u64).unwrap();
    assert_eq!(primary.primary.committed_image(), standby.sequencer.image());
    assert_eq!(primary.primary.receipt(), &standby.armed.receipt);
    assert!(standby.pending.is_empty());
    let image = SessionImage::decode(&descriptor.root, standby.sequencer.image()).unwrap();
    assert_eq!(
        state_hash(&image.encode(&descriptor.root).unwrap()).unwrap(),
        initial
    );
    assert_eq!(image.members.len(), 8);
    println!(
        "LOBBY ACTIVATION completed=true humans={} bots={} host_player_seats=1 exact_native_restore=true actual_quic=true",
        N + 1,
        7 - N
    );
    (descriptor, primary, standby, started, clock)
}

// The standby probes the original from its first poll, which can follow its
// `Armed` and index-0 certificate so closely that all three reach the
// original in one drain, while the original is still in activation. The
// activation reads up to the certificate and leaves the probe queued for the
// armed primary, which answers it; arming must not fail as `Unauthorized`.
#[test]
fn arming_leaves_the_standbys_first_probe_to_the_armed_primary() {
    let mut lobby = Lobby::new();
    let (mut source, mut sink, descriptor, _) = activation(&mut lobby, None);
    let clock = migration::RunnerClock::start();
    let started = Instant::now();
    let wall = || started.elapsed().as_millis() as u64;
    transfer(&mut source, &mut sink, started);
    let mut sink = sink
        .arm(lobby.identities[0].keys(), wall(), || services(&lobby))
        .unwrap();
    // `Armed` and its certificate leave; the original does not poll yet.
    assert!(sink.poll(wall()).unwrap());
    let receiver = sink.finish(wall()).unwrap();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    // Its first poll probes the original, which is still in activation.
    standby.poll().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // One drain reads `Armed`, the certificate and the probe.
    assert!(source.poll(wall()).unwrap());
    let bootstrap = source.finish(wall()).unwrap();
    // The probe arrived in that drain and is still queued: the race happened.
    assert!(bootstrap.ingress.queued_bytes() > 0);
    let mut live = migration::LivePrimary::new(
        descriptor,
        bootstrap,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    // The armed primary takes the probe that arrived during activation.
    let sequence = live.sender_sequence();
    let before = sequence.allocate().unwrap();
    live.poll().unwrap();
    assert_eq!(live.queued_bytes(), 0);
    assert_eq!(live.refused_frames(), 0);
    // Answering the probe allocated the `PrimaryAlive` sequence.
    assert!(sequence.allocate().unwrap() > before + 1);
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(300) {
        live.poll().unwrap();
        standby.poll().unwrap();
    }
    assert!(live.failure().is_none(), "{:?}", live.failure());
    assert!(standby.failure().is_none(), "{:?}", standby.failure());
}

#[test]
fn expiry_during_first_restore_prevents_second_services_attempt() {
    let mut lobby = Lobby::new();
    let until = unix_now() + 2;
    let expiring = signed_until(&lobby.original, until);
    let (mut source, mut sink, _, _) = activation(&mut lobby, Some(&expiring));
    let started = Instant::now();
    transfer(&mut source, &mut sink, started);
    let mut calls = 0;
    let result = sink.arm(
        lobby.identities[0].keys(),
        started.elapsed().as_millis() as u64,
        || {
            calls += 1;
            while unix_now() <= until {
                bounded(started);
            }
            // A missing signer forces a failed fresh native restore. The owned
            // actual-UTC verifier must prevent a second service acquisition.
            migration::Services {
                admission: Some(lobby.admission.clone()),
                presence: None,
            }
        },
    );
    assert!(result.is_err());
    assert_eq!(calls, 1);
    assert!(source.finish(started.elapsed().as_millis() as u64).is_err());
}

#[test]
fn consent_rejects_wrong_runtime_code_and_changed_native_state() {
    let mut lobby = Lobby::new();
    let offer = lobby.offer();
    let bytes = offer.descriptor().encode().unwrap();
    let code = lobby.network.0.lock().unwrap().code().unwrap().to_owned();
    assert!(migration::consent_lobby_offer(
        &lobby.links[0].0.lock().unwrap(),
        &lobby.identities[1],
        &code,
        &bytes,
        &lobby.admission
    )
    .is_err());
    assert!(migration::consent_lobby_offer(
        &lobby.links[1].0.lock().unwrap(),
        &lobby.identities[1],
        &code,
        &bytes,
        &lobby.admission
    )
    .is_err());
    let wrong_code = if code == "AAAAAA" { "BBBBBB" } else { "AAAAAA" };
    assert!(migration::consent_lobby_offer(
        &lobby.links[0].0.lock().unwrap(),
        &lobby.identities[0],
        wrong_code,
        &bytes,
        &lobby.admission
    )
    .is_err());
    let consent = lobby.consent(&offer);
    // A native mutation after capture must not silently enter the disclosed
    // image or arm a different authority configuration.
    lobby
        .host
        .set_tunables(twang_core::Tunables {
            lives: twang_core::Tunables::default().lives + 1,
            ..twang_core::Tunables::default()
        })
        .unwrap();
    // Keep C unchanged: configuration drift alone must reject consent.
    assert!(offer
        .accept(
            &lobby.host,
            &lobby.bots,
            &lobby.network.0.lock().unwrap(),
            lobby.peers[0],
            consent
        )
        .is_err());
}

#[test]
fn queued_private_image_cannot_be_released_after_actual_approval_expiry() {
    let mut lobby = Lobby::new();
    let offer = lobby.offer();
    let consent = lobby.consent(&offer);
    let consented = offer
        .accept(
            &lobby.host,
            &lobby.bots,
            &lobby.network.0.lock().unwrap(),
            lobby.peers[0],
            consent,
        )
        .unwrap();
    let until = unix_now() + 1;
    let standby = signed_until(&lobby.identities[0], until);
    let (mut listener, link, _) =
        lobby.connect_pair_as(consented.descriptor(), &standby, &lobby.original);
    let mut source = consented.into_activation(link, 0).unwrap();
    let started = Instant::now();
    while unix_now() <= until {
        assert!(!matches!(
            listener.poll(),
            Some(HostNetEvent::Reliable { .. })
        ));
        bounded(started);
    }
    assert_eq!(
        source.poll(started.elapsed().as_millis() as u64),
        Err(Error::Unauthorized)
    );
    assert_eq!(
        source.poll(started.elapsed().as_millis() as u64),
        Err(Error::Closed)
    );
    assert!(!matches!(
        listener.poll(),
        Some(HostNetEvent::Reliable { .. })
    ));
}

// Continue through the *same* owned transport, ingress and framing after Armed.
// Humans remain frozen: this checks native transaction publication, not the
// yet-to-be-wired player endpoints or app's clock/failure detector.
fn continue_native_commits(
    lobby: Lobby,
    descriptor: Descriptor,
    source: migration::PrimaryBootstrap,
    mut receiver: migration::StandbyBootstrap,
    started: Instant,
    clock: migration::RunnerClock,
) {
    let peer = receiver.original_peer;
    let root = &descriptor.root;
    assert_eq!(
        receiver
            .network
            .migration_peer_key(peer, &receiver.admission)
            .unwrap(),
        root.host
    );
    let original_tls = source.channel.tls();
    let now = clock.now_ms();
    let mut replica = StandbyActor::new(
        descriptor.clone(),
        receiver.sequencer,
        receiver.channel,
        now,
    )
    .unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let backup_services = || migration::Services {
        admission: Some(lobby.admission.clone()),
        presence: Some(twang_session::presence::signer_from_keys(
            lobby.identities[0].keys(),
        )),
    };
    for tick in 1..=4 {
        let before = migration::checkpoint(live.authority()).unwrap();
        let time = migration::BatchTime {
            logical_ms: tick * 16,
            security_ms: tick * 16,
            held_ms: 0,
        };
        assert!(live
            .stage(time, &[], &Default::default(), |h, _| {
                if tick == 1 {
                    h.start(16).map_err(|_| Error::Closed)?;
                }
                Ok(())
            })
            .unwrap());
        assert!(!live
            .stage(time, &[], &Default::default(), |_, _| panic!(
                "pending stage must not run native work"
            ))
            .unwrap());
        assert_eq!(migration::checkpoint(live.authority()).unwrap(), before);
        assert_eq!(live.primary().receipt().index, tick - 1);
        let mut published = false;
        // The certificate for the receipt trails its `Committed`: wait for it
        // too, so it is not reported later in place of an expected event.
        while !published || live.frontier_membership().is_err() {
            let now = clock.now_ms();
            for event in live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Committed {
                        outputs,
                        controls: _,
                        selected_views,
                    } => {
                        assert!(selected_views.is_empty());
                        assert_eq!(live.primary().receipt().index, tick);
                        if tick == 1 {
                            assert!(!outputs.is_empty());
                        }
                        for output in &outputs {
                            output.verify(&root.context().unwrap()).unwrap();
                            assert_eq!(output.receipt.index, tick);
                        }
                        published = true;
                    }
                    migration::RuntimeEvent::Promoted(_) => panic!("unexpected promotion"),
                    migration::RuntimeEvent::Membership(_) => {}
                }
            }
            for _ in 0..MAX_BATCH {
                let Some(event) = receiver.network.poll() else {
                    break;
                };
                match event {
                    HostNetEvent::Reliable { peer: p, bytes } if p == peer => {
                        receiver.ingress.enqueue(bytes).unwrap()
                    }
                    other => panic!("unexpected pair event {other:?}"),
                }
            }
            for _ in 0..MAX_BATCH {
                let Some(receipt) = receiver
                    .ingress
                    .poll(|wire| {
                        assert_eq!(
                            receiver
                                .network
                                .migration_peer_key(peer, &receiver.admission)?,
                            root.host
                        );
                        replica.receive(
                            wire,
                            now,
                            lobby.identities[0].keys(),
                            Activity::Advancing,
                            |candidate, _, _| {
                                assert_eq!(
                                    receiver
                                        .network
                                        .migration_peer_key(peer, &receiver.admission)?,
                                    root.host
                                );
                                let validated = migration::validate_candidate(
                                    root,
                                    candidate,
                                    backup_services(),
                                )?;
                                assert_eq!(
                                    receiver
                                        .network
                                        .migration_peer_key(peer, &receiver.admission)?,
                                    root.host
                                );
                                Ok(validated)
                            },
                        )
                    })
                    .unwrap()
                else {
                    break;
                };
                if let Some(receipt) = receipt {
                    assert_eq!(receipt.index, tick);
                }
            }
            assert_eq!(
                receiver
                    .network
                    .migration_peer_key(peer, &receiver.admission)
                    .unwrap(),
                root.host
            );
            while let Some(wire) = replica.poll_send(now).unwrap() {
                receiver.network.send_reliable(peer, wire);
            }
            if !published || live.frontier_membership().is_err() {
                bounded(started);
            }
        }
        assert!(!live.has_pending());
        assert_eq!(live.primary().committed_image(), replica.image());
    }
    assert_eq!(live.primary().receipt().logical_ms, 64);
    assert_eq!(live.authority().human_count(), 3);
    assert_eq!(live.bots().len(), 5);
    println!("NATIVE QUIC COMMITS completed=true commits=4 humans=3 bots=5 same_activation_channel=true owned_primary_runtime=true exact_native_adoption=true player_application=false");

    let before = migration::checkpoint(live.authority()).unwrap();
    let frontier = live.primary().receipt().clone();
    let mut attempts = 0;
    assert!(live
        .stage(
            migration::BatchTime {
                logical_ms: 80,
                security_ms: 80,
                held_ms: 0,
            },
            &[],
            &Default::default(),
            |_, _| {
                attempts += 1;
                Err(Error::Bounds)
            }
        )
        .is_err());
    assert_eq!(attempts, 2);
    assert!(live.failure().is_some());
    assert!(!live.has_pending());
    assert_eq!(migration::checkpoint(live.authority()).unwrap(), before);
    assert_eq!(live.primary().receipt(), &frontier);
    assert!(live
        .stage(
            migration::BatchTime {
                logical_ms: 80,
                security_ms: 80,
                held_ms: 0,
            },
            &[],
            &Default::default(),
            |_, _| panic!("paused runtime must not retry native work")
        )
        .is_err());
    assert!(live.poll().unwrap().is_empty());
    // Inject an elapsed standby watch sample on the otherwise live pair. This
    // tests signed-fence intake after a native fault, not process failure or
    // real-time takeover performance.
    let watch_now = clock.now_ms() + 250;
    let (recovery, mut warm) = replica
        .begin_recovery(lobby.identities[0].keys(), watch_now, false)
        .unwrap();
    assert_eq!(recovery.promotion().final_receipt, frontier);
    while let Some(wire) = warm.poll_send(watch_now).unwrap() {
        receiver.network.send_reliable(peer, wire);
    }
    loop {
        let events = live.poll().unwrap();
        if events
            .iter()
            .any(|event| matches!(event, migration::RuntimeEvent::Promoted(_)))
        {
            break;
        }
        bounded(started);
    }
    assert!(live.primary().is_closed());
    let mut handoff = live.into_recovery().unwrap();
    // TLS transcript binding stays at its original term; the packet term
    // changes on the retained channel after authenticating signed promotion.
    assert_eq!(handoff.channel.tls(), original_tls);
    assert_eq!(
        handoff.channel.promote(recovery.promotion()),
        Err(Error::Closed)
    );
    assert_eq!(
        handoff.network.migration_keys(&handoff.admission).unwrap(),
        (root.host, root.standby)
    );
    println!("NATIVE FAULT FENCE completed=true fresh_attempts=2 native_unchanged=true signed_close_after_pause=true same_warm_channel=true simulated_watch_clock=true");
}

#[test]
fn sibling_verified_conflict_stops_original_native_callbacks_before_staging() {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = &descriptor.root;
    let armed = source.armed.clone();
    let initial = SessionImage::decode(root, receiver.sequencer.image()).unwrap();
    let initial_hash = state_hash(&initial.encode(root).unwrap()).unwrap();
    let player = root
        .members
        .iter()
        .find(|m| m.key == Some(root.host))
        .unwrap()
        .player;
    let capability =
        CapabilityAck::sign(root, player, initial_hash, 1, lobby.original.keys()).unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    // The original's own index-0 certificate, learned over the pair link.
    let membership = live.armed_membership().clone();
    let policy = EndpointPolicy {
        descriptor: descriptor.clone(),
        role: LinkRole::Original,
        promotion: None,
        membership: Some(membership.clone()),
    };
    let binding = ConnectionBinding {
        session: root.session,
        descriptor: root.digest().unwrap(),
        term: 0,
        client: LinkRole::Player,
        server: LinkRole::Original,
    };
    // Only this adversarial sibling uses a synthetic bound channel. The
    // native authority and its real paired QUIC bootstrap are unchanged.
    let tls = [0x6a; 32];
    let client = Channel::new_bound(
        &policy,
        binding.clone(),
        ChannelSide::Client,
        root.host,
        root.host,
        tls,
    )
    .unwrap();
    let mut sibling = PlayerEndpoint::new_with_sender(
        descriptor.clone(),
        &armed,
        &capability,
        membership,
        client,
        lobby.original.keys().clone(),
        live.sender_sequence(),
    )
    .unwrap();
    let mut sender = Channel::new_bound(
        &policy,
        binding,
        ChannelSide::Server,
        root.host,
        root.host,
        tls,
    )
    .unwrap();
    let mut contradiction = initial;
    *contradiction.game.last_mut().unwrap() ^= 1;
    // The trusted test standby signs another frontier at the same index.
    // This is an authenticated contradiction, rather than a public pause call.
    let other =
        Sequencer::arm_session(root.clone(), contradiction, lobby.identities[0].keys()).unwrap();
    let certificate = other
        .membership_certificate(lobby.identities[0].keys())
        .unwrap();
    sender
        .enqueue(PacketKind::Control, &certificate.encode(root).unwrap())
        .unwrap();
    let mut conflict = false;
    while let Some(wire) = sender.poll_send(0).unwrap() {
        match sibling.receive(&wire, 0, |_, _, _| {
            panic!("contradictory metadata must not call native player code")
        }) {
            Err(Error::Conflict) => conflict = true,
            Ok(None) => {}
            _ => panic!("expected authenticated membership conflict"),
        }
    }
    assert!(conflict);
    assert!(live.failure().is_none());
    let before = migration::checkpoint(live.authority()).unwrap();
    let mut calls = 0;
    assert_eq!(
        live.stage(
            migration::BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &Default::default(),
            |_, _| {
                calls += 1;
                Ok(())
            }
        ),
        Err(Error::Closed)
    );
    assert_eq!(calls, 0);
    assert!(!live.has_pending());
    assert_eq!(migration::checkpoint(live.authority()).unwrap(), before);
    assert_eq!(live.primary().receipt().index, 0);
    assert_eq!(live.sender_sequence().check_live(), Err(Error::Closed));
}

#[test]
fn runtime_own_approval_expiry_prevents_a_second_native_command_attempt() {
    let mut lobby = Lobby::new();
    let (descriptor, source, mut receiver, started, clock) = complete_bootstrap(&mut lobby);
    let until = unix_now() + 1;
    let expiring = signed_until(&lobby.original, until);
    let mut live =
        migration::LivePrimary::new(descriptor, source, lobby.host, lobby.bots, expiring, clock)
            .unwrap();
    let before = migration::checkpoint(live.authority()).unwrap();
    let mut calls = 0;
    assert!(live
        .stage(
            migration::BatchTime {
                logical_ms: 16,
                security_ms: 16,
                held_ms: 0,
            },
            &[],
            &Default::default(),
            |_, _| {
                calls += 1;
                while unix_now() <= until {
                    bounded(started);
                }
                Err(Error::Bounds)
            }
        )
        .is_err());
    assert_eq!(calls, 1);
    assert!(live.failure().is_some());
    assert!(!live.has_pending());
    assert_eq!(migration::checkpoint(live.authority()).unwrap(), before);
    assert_eq!(live.primary().receipt().index, 0);
    assert!(!matches!(
        receiver.network.poll(),
        Some(HostNetEvent::Reliable { .. })
    ));
}

// Owned standby through the same activation link, then a promotion race with
// a queued stale candidate. Humans stay frozen and the watch expiry is a
// synthetic elapsed sample; no process kill, app routing or timing claim.
#[test]
fn owned_standby_refuses_stale_term_and_drains_inflight_intent_once() {
    let mut lobby = Lobby::new();
    let (descriptor, primary, standby, _, clock) = complete_bootstrap(&mut lobby);
    owned_standby_promotion(
        lobby,
        descriptor,
        primary,
        standby,
        clock,
        Close::BotArrival,
    );
}
// The same takeover, closed while the standby device's own HUMAN seat holds
// an in-flight reliable BallArrived. After recovery it applies exactly once.
#[test]
fn owned_standby_drains_own_human_seat_inflight_intent_once() {
    let mut lobby = Lobby::new();
    let (descriptor, primary, standby, _, clock) = complete_bootstrap(&mut lobby);
    owned_standby_promotion(
        lobby,
        descriptor,
        primary,
        standby,
        clock,
        Close::OwnSeatArrival,
    );
}
// The same takeover, but one of the standby's own human seat's sealed intents
// is genuinely missing: it is never supplied. Recovery stays paused at the
// hole, never skips it or reclaims the seat, and fails with the documented reason
// at the existing 5000 ms recovery deadline.
#[test]
fn owned_standby_missing_own_seat_intent_stays_paused_past_recovery_deadline() {
    let mut lobby = Lobby::new();
    let (descriptor, primary, standby, _, clock) = complete_bootstrap(&mut lobby);
    owned_standby_promotion(
        lobby,
        descriptor,
        primary,
        standby,
        clock,
        Close::MissingOwnIntent,
    );
}
/// Where the owned-standby fixture closes term 0, and what it then checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Close {
    /// At the first commit with a pending bot BallArrived. The own seat stays
    /// frozen, as before.
    BotArrival,
    /// At the first commit after which the own human seat holds an in-flight
    /// BallArrived. It drains exactly once.
    OwnSeatArrival,
    /// As `OwnSeatArrival`, but the seat's first unhandled intent is never
    /// supplied. Recovery stays paused and fails at its deadline.
    MissingOwnIntent,
}
/// One own-seat transaction's `Applied` ACK, as the original's queue took it.
struct AckCheck {
    /// Control frames delivered, and how many advanced the queued ACK.
    controls: usize,
    changed: usize,
    /// The ACK before, and the seat's delivery journal before applying.
    acked_before: u64,
    applied_before: u64,
    /// The sequences this transaction applied, and the newest of them.
    covers: Vec<u64>,
    last: u64,
    /// The queued ACK and the delivery journal after.
    queued: u64,
    journal: u64,
}
impl AckCheck {
    fn verify(self) {
        assert_eq!(
            (self.controls, self.changed),
            (1, 1),
            "one signed Applied control per transaction"
        );
        assert_eq!(self.acked_before, self.applied_before);
        assert!(
            self.covers
                .iter()
                .copied()
                .eq(self.acked_before + 1..=self.last),
            "ACK does not cover exactly this transaction's outputs: {:?} after {}",
            self.covers,
            self.acked_before
        );
        assert_eq!(self.queued, self.last);
        assert_eq!(self.queued, self.journal);
    }
}
fn owned_standby_promotion(
    lobby: Lobby,
    descriptor: Descriptor,
    source: migration::PrimaryBootstrap,
    mut receiver: migration::StandbyBootstrap,
    clock: migration::RunnerClock,
    close: Close,
) {
    let missing_intent = close == Close::MissingOwnIntent;
    let own_live = close != Close::BotArrival;
    use twang_session::proto::{decode, ToHost};
    let root = descriptor.root.clone();
    let initial = state_hash(receiver.sequencer.image()).unwrap();
    let admission = lobby.admission.clone();
    let standby_id = lobby.identities[0].clone();
    // An early roster event on the standby listener, buffered before the
    // owned runtime starts. It must survive promotion in order.
    let early = HostNetEvent::Left {
        peer: receiver.original_peer.wrapping_add(1000),
    };
    receiver.pending.push_back(early.clone());
    // The standby device's own human seat: its actual client and the
    // journals its armed endpoint keeps from arming. During play it applies
    // its committed outputs through that endpoint (framed here over a bound
    // channel; the actual QUIC player route has its own test). Its reliable
    // intents are journaled but never reach the original, so they are in
    // flight at the close point C.
    let [mut own_client, _other_client] = lobby.clients;
    let own_membership = receiver
        .sequencer
        .membership_certificate(standby_id.keys())
        .unwrap();
    let other_id = lobby.identities[1].clone();
    let own_member = root
        .members
        .iter()
        .find(|m| m.key == Some(root.standby))
        .unwrap()
        .clone();
    let own_player = own_member.player;
    let own_slot = own_member.seat;
    let context = root.context().unwrap();
    let svc = || migration::Services {
        admission: Some(admission.clone()),
        presence: Some(twang_session::presence::signer_from_keys(standby_id.keys())),
    };
    // Framing clocks continue from activation on the same pair link.
    let now = || clock.now_ms();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        standby_id.clone(),
        true,
        clock,
    )
    .unwrap();
    let own_policy = EndpointPolicy {
        descriptor: descriptor.clone(),
        role: LinkRole::Original,
        promotion: None,
        membership: Some(own_membership.clone()),
    };
    let own_binding = ConnectionBinding {
        session: root.session,
        descriptor: root.digest().unwrap(),
        term: 0,
        client: LinkRole::Player,
        server: LinkRole::Original,
    };
    let own_tls = [0x5e; 32];
    let mut own_feed = Channel::new_bound(
        &own_policy,
        own_binding.clone(),
        ChannelSide::Server,
        root.host,
        root.standby,
        own_tls,
    )
    .unwrap();
    // `OwnSeat` takes only the live endpoint armed under exactly the
    // standby's descriptor for the standby's own seat, with a client already
    // bound to it. Each refusal has one defect: an unbound twin of the
    // client, another root, the same root under a mismatched descriptor,
    // another member's endpoint, or a failed own endpoint. The same pieces
    // without the defect are accepted. `OwnSeat` cannot tell an identical
    // endpoint built from the same descriptor (and the standby's private
    // sender) apart from the seat's own, so the caller must pass the endpoint
    // of the seat's own route; `spare_own()` stands in for it here.
    let own_capability =
        CapabilityAck::sign(&root, own_player, initial, 1, standby_id.keys()).unwrap();
    let spare_own = || {
        PlayerEndpoint::new_with_sender(
            descriptor.clone(),
            standby.armed(),
            &own_capability,
            own_membership.clone(),
            Channel::new_bound(
                &own_policy,
                own_binding.clone(),
                ChannelSide::Client,
                root.standby,
                root.host,
                own_tls,
            )
            .unwrap(),
            standby_id.keys().clone(),
            standby.sender_sequence(),
        )
        .unwrap()
    };
    // A twin of the client: the same seat and state, a separate value.
    let twin = |client: &ClientSession| -> ClientSession {
        bincode::deserialize(&bincode::serialize(client).unwrap()).unwrap()
    };
    let bound_twin = || {
        let mut twin = twin(&own_client);
        twin.migration_bind_endpoint(&spare_own()).unwrap();
        twin
    };
    let unbound_refused = migration::OwnSeat::new(&descriptor, twin(&own_client), spare_own())
        .err()
        == Some(Error::Unauthorized);
    let mut wrong_root = descriptor.clone();
    wrong_root.root.code[0] ^= 1;
    let wrong_root_refused = migration::OwnSeat::new(&wrong_root, bound_twin(), spare_own()).err()
        == Some(Error::Unauthorized);
    let mut mismatched = descriptor.clone();
    mismatched.standby_signature[0] ^= 1;
    let mismatched_refused = migration::OwnSeat::new(&mismatched, bound_twin(), spare_own()).err()
        == Some(Error::Unauthorized);
    let other_member = root
        .members
        .iter()
        .find(|m| m.key == Some(other_id.pubkey().to_bytes()))
        .unwrap()
        .clone();
    let other_endpoint = PlayerEndpoint::new(
        descriptor.clone(),
        standby.armed(),
        &CapabilityAck::sign(&root, other_member.player, initial, 1, other_id.keys()).unwrap(),
        own_membership.clone(),
        Channel::new_bound(
            &EndpointPolicy {
                descriptor: descriptor.clone(),
                role: LinkRole::Original,
                promotion: None,
                membership: Some(own_membership.clone()),
            },
            own_binding.clone(),
            ChannelSide::Client,
            other_id.pubkey().to_bytes(),
            root.host,
            [0x5f; 32],
        )
        .unwrap(),
        other_id.keys().clone(),
    )
    .unwrap();
    let other_refused = migration::OwnSeat::new(&descriptor, bound_twin(), other_endpoint).err()
        == Some(Error::Unauthorized);
    let mut failed = spare_own();
    assert!(failed.receive(&[0u8; 8], now(), |_, _, _| Ok(())).is_err());
    let failed_refused =
        migration::OwnSeat::new(&descriptor, bound_twin(), failed).err() == Some(Error::Closed);
    let accepted = migration::OwnSeat::new(&descriptor, bound_twin(), spare_own()).is_ok();
    assert!(
        unbound_refused
            && wrong_root_refused
            && mismatched_refused
            && other_refused
            && failed_refused
            && accepted,
        "OwnSeat binding: unbound_refused={unbound_refused} wrong_root_refused={wrong_root_refused} mismatched_refused={mismatched_refused} other_refused={other_refused} failed_refused={failed_refused} accepted={accepted}"
    );
    println!("TWANG OWN SEAT BINDING unbound_client_refused={unbound_refused} wrong_root_refused={wrong_root_refused} mismatched_descriptor_refused={mismatched_refused} other_member_endpoint_refused={other_refused} failed_endpoint_refused={failed_refused} bound_own_endpoint_accepted={accepted}");
    let mut own_endpoint = PlayerEndpoint::new_with_sender(
        descriptor.clone(),
        standby.armed(),
        &CapabilityAck::sign(&root, own_player, initial, 1, standby_id.keys()).unwrap(),
        own_membership,
        Channel::new_bound(
            &own_policy,
            own_binding,
            ChannelSide::Client,
            root.standby,
            root.host,
            own_tls,
        )
        .unwrap(),
        standby_id.keys().clone(),
        standby.sender_sequence(),
    )
    .unwrap();
    own_client.migration_bind_endpoint(&own_endpoint).unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    // The original's end of the own seat's player link: the one initial
    // route it grants that seat, on the bound channel the seat's outputs are
    // framed over. The seat's signed `Applied` controls come back over the
    // same pair of channels into this queue, which every batch stages, so
    // each delivery ACK commits and prunes the outbox as on a QUIC route.
    let mut own_queue = live.attach_player(&own_feed).unwrap();
    let mut own_acks: Vec<u64> = Vec::new();
    let mut own_ack_check: Option<AckCheck> = None;
    let mut own_pruned = 0;
    let native = |host: &HostAuthority, bots: &BotCrew| {
        migration::checkpoint_runner(host, bots, migration::RunnerLayout::Mux)
            .unwrap()
            .1
    };

    // 1. Owned replication: each receipt is installed (after a native fresh
    // restore) before the original can observe its commit.
    // C is the first commit at which, in the bot run, a bot's BallArrived is
    // pending (the own seat stays frozen), or, in the own-seat runs, the own
    // seat holds an in-flight BallArrived.
    let mut arrival = None;
    let mut own_arrival: Option<(u64, Vec<u8>, BallId)> = None;
    let mut own_live_applied = 0;
    let mut tick = 0;
    let mut ack_after_install = true;
    let mut native_equal = true;
    while if own_live {
        own_arrival.is_none()
    } else {
        arrival.is_none()
    } {
        tick += 1;
        assert!(tick <= 1000, "no in-flight BallArrived before tick 1000");
        let tick_started = Instant::now();
        let restores = standby.restores();
        let time = migration::BatchTime {
            logical_ms: tick * 16,
            security_ms: tick * 16,
            held_ms: 0,
        };
        // What the seat had applied, and what its queued ACK says, when this
        // batch is staged; and the outputs it applied that the original still
        // retains, which this commit's ACK must prune.
        let own_applied_staged = own_endpoint.journals().0.applied();
        let own_ack_staged = own_queue.output_ack();
        let own_acked_retained = |live: &migration::LivePrimary| {
            live.primary()
                .outbox()
                .filter(|r| {
                    r.output.recipient == own_player
                        && r.output.delivery == Delivery::Reliable
                        && r.output.sequence <= own_applied_staged
                })
                .count()
        };
        let own_prunable = own_acked_retained(&live);
        assert!(live
            .stage(time, &[&own_queue], &Default::default(), |h, _| {
                if tick == 1 {
                    h.start(16).map_err(|_| Error::Closed)?;
                }
                Ok(())
            })
            .unwrap());
        let mut installed: Option<Receipt> = None;
        let mut published = false;
        // The certificate for the receipt trails its `Committed`: wait for it
        // too, so it is not reported later in place of an expected event.
        while !published || live.frontier_membership().is_err() {
            for event in live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Committed { .. } => {
                        assert_eq!(live.primary().receipt().index, tick);
                        ack_after_install &= installed.as_ref().map(|r| r.index) == Some(tick);
                        assert!(
                            ack_after_install,
                            "receipt observed before standby installation"
                        );
                        published = true;
                    }
                    migration::RuntimeEvent::Promoted(_) => panic!("unexpected promotion"),
                    migration::RuntimeEvent::Membership(_) => {}
                }
            }
            for receipt in standby.poll().unwrap() {
                assert_eq!(receipt.index, tick);
                assert_eq!(standby.receipt(), &receipt);
                installed = Some(receipt);
            }
            if !published || live.frontier_membership().is_err() {
                bounded(tick_started);
            }
        }
        assert!(standby.restores() > restores);
        assert_eq!(live.primary().committed_image(), standby.image());
        let restored = standby.committed_runner().unwrap();
        native_equal &=
            native(&restored.authority, &restored.bots) == native(live.authority(), live.bots());
        assert!(
            native_equal,
            "standby native state differs at commit {tick}"
        );
        // The ACK staged in this batch committed: every own-seat output the
        // seat had applied by then left the outbox, and the seat's committed
        // watermark, its queued ACK and its delivery journal agree.
        own_queue.refresh(live.primary()).unwrap();
        let own_stale = own_acked_retained(&live);
        assert_eq!(
            own_stale, 0,
            "Applied ACKs did not prune the outbox: {own_stale} applied own-seat outputs retained after commit {tick}"
        );
        own_pruned += own_prunable;
        if let Some(check) = own_ack_check.take() {
            check.verify();
        }
        let own_mark = live
            .primary()
            .receipt()
            .watermarks
            .iter()
            .find(|m| m.player == own_player)
            .unwrap()
            .output_ack;
        assert_eq!(own_mark, own_ack_staged);
        assert_eq!(own_ack_staged, own_applied_staged);
        assert_eq!(own_queue.output_ack(), own_mark);
        // In the own-seat runs the seat applies its committed reliable
        // outputs at host time (its clock offset is unsynced, so local time is
        // host time), as one client transaction per commit. The device lags
        // two outputs behind: its two newest committed outputs are still in
        // flight, so recovery can also withhold the first of them (4a).
        if own_live {
            let applied = own_endpoint.journals().0.applied();
            let mut fresh = live
                .primary()
                .outbox()
                .filter(|record| {
                    record.output.recipient == own_player
                        && record.output.delivery == Delivery::Reliable
                        && record.output.sequence > applied
                })
                .cloned()
                .collect::<Vec<_>>();
            fresh.truncate(fresh.len().saturating_sub(2));
            assert!(fresh.len() <= MAX_BATCH);
            let mut incoming = Vec::new();
            for record in &fresh {
                own_feed
                    .enqueue(PacketKind::Output, &record.encode(&context).unwrap())
                    .unwrap();
                while let Some(wire) = own_feed.poll_send(now()).unwrap() {
                    own_endpoint
                        .receive(&wire, now(), |_, bytes, _| {
                            incoming.push(ClientNetEvent::Reliable(bytes.to_vec()));
                            Ok(())
                        })
                        .unwrap();
                }
            }
            assert_eq!(incoming.len(), fresh.len());
            own_client
                .migration_step(
                    own_endpoint.intents_mut().unwrap(),
                    tick * 16,
                    &incoming,
                    None,
                    |_| Ok(()),
                )
                .unwrap();
            own_live_applied += incoming.len();
            // As the seat's route does after applying: one signed `Applied`
            // per client transaction. It is cumulative, so this commit's
            // outputs are each acknowledged by exactly this one control. Its
            // wires go back over the bound pair into the original's queue.
            if let Some(last) = fresh.last() {
                own_endpoint.queue_applied().unwrap();
                let mut controls = 0;
                let mut changed = 0;
                while let Some(wire) = own_endpoint.poll_send(now()).unwrap() {
                    let Some((kind, _, payload)) = own_feed.receive(&wire, now()).unwrap() else {
                        continue;
                    };
                    assert_eq!(kind, PacketKind::Control);
                    changed += usize::from(own_queue.receive(&payload, live.primary()).unwrap());
                    controls += 1;
                }
                // The outputs this ACK newly covers must be exactly this
                // transaction's: none twice, none skipped. Checked after the
                // next commit's prune assertion (or at C), so a missing ACK
                // fails there first.
                let acked_before = own_acks.last().copied().unwrap_or(0);
                own_ack_check = Some(AckCheck {
                    controls,
                    changed,
                    acked_before,
                    applied_before: applied,
                    covers: fresh.iter().map(|r| r.output.sequence).collect(),
                    last: last.output.sequence,
                    queued: own_queue.output_ack(),
                    journal: own_endpoint.journals().0.applied(),
                });
                own_acks.push(own_queue.output_ack());
            }
            for (sequence, bytes) in own_endpoint.journals().1.pending() {
                if let Ok(ToHost::BallArrived { ball }) = decode::<ToHost>(bytes) {
                    own_arrival = Some((sequence, bytes.to_vec(), ball));
                }
            }
        }
        // A bot's BallArrived is retained only while it is still pending at
        // the latest commit.
        arrival = None;
        for (player, _, _) in live.bots().migration_cuts().unwrap() {
            for (sequence, bytes) in live.bots().migration_pending(player).unwrap() {
                if matches!(decode::<ToHost>(&bytes), Ok(ToHost::BallArrived { .. })) {
                    arrival = Some((player, sequence, bytes));
                }
            }
        }
    }
    let commits = tick;
    assert_eq!(live.authority().human_count(), 3);
    assert_eq!(live.bots().len(), 5);
    // Own-seat runs: at C the seat holds its BallArrived, the original's
    // ledger still has that ball in transit to the seat (the intent never
    // reached it), and the seat's newest committed output is in flight.
    let own_output_in_flight = live
        .primary()
        .outbox()
        .filter(|record| {
            record.output.recipient == own_player
                && record.output.delivery == Delivery::Reliable
                && record.output.sequence > own_endpoint.journals().0.applied()
        })
        .count()
        >= 2;
    let own_pending_at_c = own_endpoint.journals().1.pending().count();
    let own_at_c = own_arrival.map(|(sequence, bytes, ball)| {
        let in_transit = live.authority().ledger().iter().any(|(id, state)| {
            *id == ball && matches!(state, BallState::InTransit { to, .. } if *to == own_slot)
        });
        assert!(
            in_transit,
            "own-seat ball {ball} is not in transit to its slot at C"
        );
        assert!(own_output_in_flight, "no own-seat output in flight at C");
        (sequence, bytes, ball, in_transit)
    });
    assert_eq!(own_at_c.is_some(), own_live);
    // Own-seat runs: the seat's signed ACKs committed on the original and
    // pruned what it applied. Every applied output was covered by exactly
    // one ACK; the last one (for C's transaction) is queued, not committed.
    let own_mark_at_c = live
        .primary()
        .receipt()
        .watermarks
        .iter()
        .find(|m| m.player == own_player)
        .unwrap()
        .output_ack;
    let own_applied_at_c = own_endpoint.journals().0.applied();
    if own_live {
        assert!(
            own_pruned > 0 && own_mark_at_c > 0,
            "Applied ACKs did not prune the outbox: pruned={own_pruned} committed_ack={own_mark_at_c}"
        );
        if let Some(check) = own_ack_check.take() {
            check.verify();
        }
        assert_eq!(own_queue.output_ack(), own_applied_at_c);
        assert_eq!(own_acks.last().copied(), Some(own_applied_at_c));
        assert!(own_mark_at_c <= own_applied_at_c);
        assert_eq!(own_applied_at_c as usize, own_live_applied);
        println!("OWN SEAT APPLIED ACKS signed_applied_controls={} outputs_acked_once={own_live_applied} committed_output_ack={own_mark_at_c} applied_at_c={own_applied_at_c} outbox_pruned={own_pruned} intent_tail_at_c={}", own_acks.len(), own_endpoint.journals().1.tail());
    } else {
        assert!(own_acks.is_empty() && own_mark_at_c == 0);
    }
    let mut own = migration::OwnSeat::new(&descriptor, own_client, own_endpoint).unwrap();
    match &own_at_c {
        None => println!("OWNED STANDBY COMMITS commits={commits} humans={} bots={} ack_after_install={ack_after_install} native_equal_each_commit={native_equal} standby_restores={} retained_ball_arrived={}", live.authority().human_count(), live.bots().len(), standby.restores(), arrival.is_some()),
        Some((sequence, _, _, in_transit)) if !missing_intent => println!("OWN SEAT IN FLIGHT AT C commits={commits} native_equal_each_commit={native_equal} live_outputs_applied={own_live_applied} pending_intents={own_pending_at_c} ball_arrived_sequence={sequence} ball_in_transit_to_own_slot={in_transit} output_in_flight={own_output_in_flight}"),
        Some(_) => {}
    }
    // The bot run retains a bot's BallArrived across the close.
    let bot_arrival = if own_live { None } else { arrival };
    assert_eq!(bot_arrival.is_some(), !own_live);

    // 2. Race: the standby asks for a liveness reply, then the original stages
    // C+1 (which would consume the retained intent) and sends its candidate.
    // The standby only moves those frames into its queue before promoting.
    let frontier = live.primary().receipt().clone();
    let committed = standby.image().to_vec();
    let native_before = native(live.authority(), live.bots());
    // The standby's poll probes on its own; wait out its 50 ms pacing so
    // this probe goes out instead of coalescing with an earlier one.
    std::thread::sleep(Duration::from_millis(60));
    standby.probe().unwrap();
    assert!(standby.poll().unwrap().is_empty());
    let next = migration::BatchTime {
        logical_ms: (commits + 1) * 16,
        security_ms: (commits + 1) * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(next, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let restores_before_close = standby.restores();
    let race_started = Instant::now();
    while standby.queued_bytes() == 0 {
        assert!(live.poll().unwrap().is_empty());
        standby.intake().unwrap();
        bounded(race_started);
    }
    let restores_after_close = standby.restores() - restores_before_close;
    assert_eq!(restores_after_close, 0);
    // The standby promotes on its own watch, on real time: it reads none of
    // the original's frames after the probe, so no progress reaches it.
    let mut promoted = promote_on_watch(standby).unwrap();
    let promotion_ms = promoted.promoted_at_ms();
    assert_eq!(promoted.recovery.promotion().final_receipt, frontier);
    assert_eq!(promoted.recovery.sequencer().image(), committed.as_slice());
    let closed_hash = state_hash(promoted.recovery.sequencer().image()).unwrap();
    // Unpolled while the standby's watch ran out, the original's own watch
    // may have paused it (`BACKUP_LOST`); it still reads `Promote`.
    poll_until_promoted(&mut live, race_started, || promoted.poll(now()).unwrap());
    assert!(live.primary().is_closed());
    assert!(!live.has_pending());
    assert_eq!(live.primary().receipt(), &frontier);
    assert_eq!(native(live.authority(), live.bots()), native_before);
    assert!(live
        .stage(next, &[], &Default::default(), |_, _| panic!(
            "closed original must not run native work"
        ))
        .is_err());
    // Wait for the stale frames to arrive however they are classified, so a
    // missing filter fails on the retained-bytes assertion, not a deadline.
    while (promoted.obsolete().candidate_frames == 0 || promoted.obsolete().other_frames == 0)
        && promoted.retained_bytes() == 0
    {
        promoted.poll(now()).unwrap();
        bounded(race_started);
    }
    assert_eq!(
        promoted.retained_bytes(),
        0,
        "term-0 frames crossed into recovery"
    );
    let stale = promoted.obsolete();
    assert!(stale.candidate_frames > 0 && stale.other_frames > 0);
    let pending_dropped = !live.has_pending();
    let native_unchanged = native(live.authority(), live.bots()) == native_before;
    assert_eq!(live.obsolete().total(), 0);
    let mut link = promoted.into_link();

    // 3a. A delayed old receipt for C (genuinely signed by the standby, re-framed
    // in term 0) reaches the closed original after Promote. It has no effect.
    let old_receipt = frontier.encode(&root.context().unwrap()).unwrap();
    for frame in Frame::split(root.session, 0, 1, PacketKind::Receipt, &old_receipt).unwrap() {
        link.network
            .send_reliable(link.peer, frame.encode().unwrap());
    }
    while live.obsolete().total() == 0 && live.queued_bytes() == 0 {
        assert!(live.poll().unwrap().is_empty());
        bounded(race_started);
    }
    assert_eq!(
        live.queued_bytes(),
        0,
        "term-0 frame crossed into original recovery"
    );
    assert_eq!(live.obsolete().other_frames, 1);
    assert!(!live.has_pending());
    assert_eq!(live.primary().receipt(), &frontier);
    assert_eq!(native(live.authority(), live.bots()), native_before);
    let original_ignored_old_receipt = live.obsolete().other_frames == 1;
    let mut handoff = live.into_recovery().unwrap();
    assert_eq!(handoff.obsolete.other_frames, 1);
    assert_eq!(handoff.ingress.queued_bytes(), 0);

    // 3. A delayed, genuinely signed term-0 capability ACK (the original's own
    // activation vote, re-framed in its old term) reaches the promoted
    // standby over the same QUIC link after the promotion. It has no effect.
    let original_member = root
        .members
        .iter()
        .find(|m| m.key == Some(lobby.original.pubkey().to_bytes()))
        .unwrap();
    let old_ack = CapabilityAck::sign(
        &root,
        original_member.player,
        initial,
        1,
        lobby.original.keys(),
    )
    .unwrap()
    .encode(&root)
    .unwrap();
    for frame in Frame::split(root.session, 0, 1, PacketKind::Control, &old_ack).unwrap() {
        handoff.network.send_reliable(frame.encode().unwrap());
    }
    while link.obsolete.other_frames == stale.other_frames && link.ingress.queued_bytes() == 0 {
        link.intake().unwrap();
        handoff.intake().unwrap();
        bounded(race_started);
    }
    assert_eq!(
        link.ingress.queued_bytes(),
        0,
        "old ACK crossed into recovery"
    );
    let standby_ignored_old_ack = link.obsolete.other_frames == stale.other_frames + 1;
    assert!(standby_ignored_old_ack);
    assert_eq!(link.recovery.sequencer().receipt(), &frontier);
    let hash_unchanged = state_hash(link.recovery.sequencer().image()).unwrap() == closed_hash;
    assert!(hash_unchanged);

    // 3b. The original's transport closes after promotion. The early roster
    // event is carried forward as a game event. The original's departure is
    // a pair-link event: it is visible through the link state and never
    // enters the game event queue.
    drop(handoff);
    while link.original != migration::OriginalLink::Left {
        link.intake().unwrap();
        bounded(race_started);
    }
    // Drain anything else already delivered, so a late-routed `Left` would
    // be seen here.
    link.intake().unwrap();
    let events = link.events().cloned().collect::<Vec<_>>();
    let early_kept = events == [early.clone()];
    let left_in_link_state = link.original == migration::OriginalLink::Left;
    let left_in_game_events = events.contains(&HostNetEvent::Left { peer: link.peer });
    assert!(
        early_kept,
        "early roster event not carried alone: {events:?}"
    );
    assert!(left_in_link_state);
    assert!(
        !left_in_game_events,
        "pair-link Left mixed into game events: {events:?}"
    );
    assert_eq!(link.ingress.queued_bytes(), 0);
    if close == Close::BotArrival {
        println!("EVENT CARRY-OVER early_roster_event_kept={early_kept} original_left_in_link_state={left_in_link_state} original_left_in_game_events={left_in_game_events} original_link={:?} events={}", link.original, events.len());
        println!("OBSOLETE INGRESS final_index={} refused_candidate_frames={} standby_ignored_term0_control_frames={} standby_ignored_old_ack={standby_ignored_old_ack} original_ignored_old_receipt={original_ignored_old_receipt} standby_restores_after_close={} original_pending_dropped={pending_dropped} original_native_unchanged={native_unchanged} state_hash_unchanged={hash_unchanged}", frontier.index, stale.candidate_frames, link.obsolete.other_frames, restores_after_close);
    }

    // 4. The in-flight intent survives the close at C (the refused candidate
    // that would have consumed it at the original had no effect) and drains
    // exactly once. The standby's own human seat is a real local survivor:
    // it retains its actual journal cut, applies its committed replay through
    // its client, and supplies its own intent tail.
    let key = standby_id.keys();
    // Recovery runs on the runner clock from the promotion sample: real time
    // up to the seal, then its steps advance it synthetically (recovery time
    // is caller-fed).
    let mut rec_ms = clock.now_ms();
    // The own device keeps its own local clock domain: in play it ran at host
    // time, and through recovery it advances with the recovery clock.
    let own_local = |rec_ms: u64| commits * 16 + (rec_ms - promotion_ms);
    let runner = |recovery: &Recovery| {
        migration::committed_runner(&root, recovery.sequencer().image(), svc()).unwrap()
    };
    let restored = runner(&link.recovery);
    let at_c = restored.authority.ledger();
    // The bot run: the retained bot BallArrived's ball and its target slot.
    let bot = bot_arrival.map(|(player, sequence, bytes)| {
        let Ok(ToHost::BallArrived { ball }) = decode::<ToHost>(&bytes) else {
            panic!("retained intent is not BallArrived");
        };
        let Some(&(_, BallState::InTransit { to: slot, .. })) =
            at_c.iter().find(|(id, _)| *id == ball)
        else {
            panic!("ball {ball} is not in transit at C");
        };
        (player, sequence, bytes, ball, slot)
    });
    // The own-seat runs: the restored authority at C agrees that the own
    // seat's ball is in transit to it.
    let own_c = own_at_c.map(|(sequence, bytes, ball, _)| (sequence, bytes, ball));
    if let Some((_, _, ball)) = &own_c {
        assert!(at_c.iter().any(|(id, state)| id == ball
            && matches!(state, BallState::InTransit { to, .. } if *to == own_slot)));
    }
    let violations_at_c = restored.authority.violations().1;
    for (player, applied, tail) in restored.bots.migration_cuts().unwrap() {
        link.recovery
            .retain_local(player, applied, tail, promotion_ms)
            .unwrap();
    }
    own.retain(&mut link.recovery, promotion_ms).unwrap();
    // The own seat's in-flight intent is in the tail it retained at C.
    let own_retained = own_c.as_ref().is_some_and(|(sequence, bytes, _)| {
        own.journals().1.tail() >= *sequence
            && own
                .journals()
                .1
                .pending()
                .any(|(n, b)| n == *sequence && b == bytes.as_slice())
    });
    assert_eq!(own_retained, own_c.is_some());
    // With a remote human absent, Fray seals only once its 250 ms collect
    // window after the promotion has passed: on the runner clock, real time.
    let collecting = Instant::now();
    while !link.recovery.seal(rec_ms).unwrap() {
        assert!(rec_ms - promotion_ms < 250, "collect window did not close");
        bounded(collecting);
        rec_ms = clock.now_ms();
    }
    assert!(
        rec_ms - promotion_ms >= 250,
        "sealed inside the collect window"
    );
    migration::recover_security(&mut link.recovery, key, rec_ms, svc).unwrap();
    let retained = |recovery: &Recovery| {
        let (player, sequence, bytes, _, _) = bot.as_ref().unwrap();
        runner(recovery)
            .bots
            .migration_pending(*player)
            .unwrap()
            .iter()
            .any(|(n, b)| n == sequence && b == bytes)
    };
    let retained_after_close = bot.is_none() || retained(&link.recovery);
    assert!(retained_after_close);
    assert_eq!(link.recovery.phase(), RecoveryPhase::Replay);

    // 4a. A genuine delivery gap stays paused: without the seat's first
    // committed output it has not yet applied, nothing is applied or
    // acknowledged, and no input round can begin.
    let records = link.recovery.replay().unwrap();
    let applied_at_c = own.journals().0.applied();
    let unapplied = |r: &&CertifiedOutput| {
        r.output.recipient == own.player()
            && r.output.delivery == Delivery::Reliable
            && r.output.sequence > applied_at_c
    };
    let own_records = records.iter().filter(unapplied).count();
    assert!(own_records > 0, "no own-seat output in flight at C");
    let first_own = records.iter().position(|r| unapplied(&r)).unwrap();
    let mut gapped = records.clone();
    gapped.remove(first_own);
    let before_gap = link.recovery.sequencer().receipt().clone();
    let gap = own
        .replay(&mut link.recovery, key, own_local(rec_ms), &gapped)
        .err();
    let gap_paused = gap == Some(Error::Gap)
        && own.journals().0.applied() == applied_at_c
        && link.recovery.sequencer().receipt() == &before_gap
        && link.recovery.begin_round() == Err(Error::Gap)
        && link.recovery.phase() == RecoveryPhase::Replay;
    assert!(gap_paused, "own-seat delivery gap did not pause: {gap:?}");

    // 4b. Drive recovery to Ready. Every replay is delivered twice and every
    // intent is supplied twice; the second delivery must change nothing. In
    // the missing-intent run the own seat's first unhandled intent is never
    // supplied; its later intents, including the BallArrived, are.
    let deliver_twice = |own: &mut migration::OwnSeat, recovery: &mut Recovery, ms: u64| {
        let records = recovery.replay().unwrap();
        let first = own.replay(recovery, key, own_local(ms), &records).unwrap();
        let receipt = recovery.sequencer().receipt().clone();
        let again = own.replay(recovery, key, own_local(ms), &records).unwrap();
        let noop = again.applied == 0
            && again.receipt.is_none()
            && recovery.sequencer().receipt() == &receipt;
        assert!(noop, "duplicate own-seat replay changed state");
        migration::recover_bots(recovery, key, ms, &records, svc).unwrap();
        (first.applied, noop)
    };
    let hole = missing_intent.then(|| own.journals().1.pending().next().unwrap().0);
    if let (Some(hole), Some((sequence, _, _))) = (hole, &own_c) {
        assert!(hole < *sequence, "the hole must precede the BallArrived");
    }
    let mut duplicates_noop = true;
    let mut own_applied = 0;
    let mut rounds = 0;
    let mut drains = 0;
    let mut arrival_drains = 0;
    let mut own_drains = 0;
    let mut own_arrival_drains = 0;
    let mut departures_ran = false;
    while link.recovery.phase() != RecoveryPhase::Ready {
        rounds += 1;
        assert!(rounds < 400, "recovery did not reach Ready");
        rec_ms += 1;
        match link.recovery.phase() {
            RecoveryPhase::Replay => {
                let (applied, noop) = deliver_twice(&mut own, &mut link.recovery, rec_ms);
                own_applied += applied;
                duplicates_noop &= noop;
                link.recovery.begin_round().unwrap();
            }
            RecoveryPhase::AwaitCuts => {
                let restored = runner(&link.recovery);
                for (player, _, tail) in restored.bots.migration_cuts().unwrap() {
                    link.recovery.seal_inputs(player, tail).unwrap();
                    for _ in 0..2 {
                        for (sequence, bytes) in restored.bots.migration_pending(player).unwrap() {
                            link.recovery.supply(player, sequence, bytes).unwrap();
                        }
                    }
                }
                if let Some(hole) = hole {
                    // The seat's whole tail is sealed, but the record at the
                    // hole is genuinely missing: it is never supplied.
                    link.recovery
                        .seal_inputs(own.player(), own.journals().1.tail())
                        .unwrap();
                    for (sequence, bytes) in own.journals().1.pending() {
                        if sequence != hole {
                            link.recovery
                                .supply(own.player(), sequence, bytes.to_vec())
                                .unwrap();
                        }
                    }
                } else {
                    own.seal(&mut link.recovery).unwrap();
                    for (sequence, bytes) in own.journals().1.pending() {
                        link.recovery
                            .supply(own.player(), sequence, bytes.to_vec())
                            .unwrap();
                    }
                }
            }
            RecoveryPhase::Draining => {
                let next = match link.recovery.next_input() {
                    Err(Error::Gap) if hole.is_some() => break,
                    next => next.unwrap().map(|(p, n, b)| (p, n, b.to_vec())),
                };
                if let Some((player, sequence, bytes)) = next {
                    migration::recover_next(&mut link.recovery, key, rec_ms, svc).unwrap();
                    drains += 1;
                    if let Some((p, n, b, _, _)) = &bot {
                        if (player, sequence) == (*p, *n) {
                            assert_eq!(&bytes, b, "bot intent bytes changed");
                            arrival_drains += 1;
                        }
                    }
                    own_drains += usize::from(player == own.player());
                    if let Some((n, b, _)) = &own_c {
                        if (player, sequence) == (own.player(), *n) {
                            assert_eq!(&bytes, b, "own-seat intent bytes changed");
                            own_arrival_drains += 1;
                        }
                    }
                    let committed = link.recovery.sequencer().receipt().clone();
                    link.recovery.supply(player, sequence, bytes).unwrap();
                    let noop = link.recovery.sequencer().receipt() == &committed;
                    assert!(noop, "re-supplied intent changed state");
                    duplicates_noop &= noop;
                    let (applied, noop) = deliver_twice(&mut own, &mut link.recovery, rec_ms);
                    own_applied += applied;
                    duplicates_noop &= noop;
                } else {
                    link.recovery.begin_round().unwrap();
                }
            }
            RecoveryPhase::Departures => {
                departures_ran = true;
                assert!(hole.is_none(), "departures ran past a missing intent");
                migration::recover_departures(&mut link.recovery, key, rec_ms, svc).unwrap();
            }
            phase => panic!("unexpected recovery phase {phase:?}"),
        }
        assert_eq!(
            SessionImage::decode(&root, link.recovery.sequencer().image())
                .unwrap()
                .logical_ms,
            frontier.logical_ms,
            "recovery moved game time"
        );
    }
    if let Some(hole) = hole {
        let (_, _, own_ball) = own_c.unwrap();
        missing_intent_pause(MissingIntent {
            recovery: link.recovery,
            own: &own,
            root: &root,
            key,
            svc: &svc,
            hole,
            own_ball,
            own_slot,
            frontier: &frontier,
            promotion_ms,
            rec_ms,
            drains,
            departures_ran,
        });
        return;
    }
    let finished = runner(&link.recovery);
    let ledger = finished.authority.ledger();
    let ball_state = |ball| {
        ledger
            .iter()
            .find(|(id, _)| *id == ball)
            .map(|(_, state)| *state)
    };
    let violations = finished.authority.violations().1 - violations_at_c;
    let own_mark = link
        .recovery
        .sequencer()
        .receipt()
        .watermarks
        .iter()
        .find(|m| m.player == own.player())
        .unwrap()
        .clone();
    let own_delivered = own.journals().0.applied() == own_mark.output_ack && own_applied > 0;
    assert!(own_delivered);
    let frozen_at_c = SessionImage::decode(&root, link.recovery.sequencer().image())
        .unwrap()
        .logical_ms
        == frontier.logical_ms;
    assert!(frozen_at_c);
    if let Some((own_sequence, _, own_ball)) = own_c {
        // Exactly once for the own human seat's in-flight intent: one drain
        // with its original bytes, handled by the committed history, and the
        // native ledger moves its ball from in transit to on the seat's field
        // once. A second application would be a ledger violation; a lost one
        // leaves the ball in transit.
        let own_state = ball_state(own_ball);
        let own_handled = link.recovery.histories()[&own.player()].handled();
        assert_eq!(
            own_arrival_drains, 1,
            "own-seat intent drained {own_arrival_drains} times"
        );
        assert_eq!(
            violations,
            0,
            "ledger violations after own-seat drain: {:?}",
            finished.authority.violations().0
        );
        assert_eq!(
            own_state,
            Some(BallState::OnField(own_slot)),
            "own-seat intent effect missing"
        );
        assert!(own_handled >= own_sequence);
        let own_seat_exactly_once = own_arrival_drains == 1
            && own_drains >= 1
            && own_handled >= own_sequence
            && own_state == Some(BallState::OnField(own_slot))
            && violations == 0;
        assert!(own_seat_exactly_once);
        println!("OWN SEAT INTENT DRAINED intent=BallArrived seat=own_human retained_after_close={own_retained} gap_paused={gap_paused} own_seat_replay_records={own_records} own_seat_applied={own_applied} own_seat_drains={own_drains} own_seat_arrival_drains={own_arrival_drains} own_handled={own_handled} drains={drains} duplicate_deliveries_noop={duplicates_noop} ledger_violations={violations} ball_on_own_field={} own_seat_exactly_once={own_seat_exactly_once} own_seat_delivered={own_delivered} recovery_frozen_at_c={frozen_at_c} phase={:?}", own_state == Some(BallState::OnField(own_slot)), link.recovery.phase());
        return;
    }
    // Exactly once for the retained bot intent: it drained in one
    // application, is no longer pending, and its native effect is the single
    // arrival. A second application would be a ledger violation; a lost one
    // leaves the ball in transit.
    let (bot_player, bot_sequence, _, ball, arrival_slot) = bot.clone().unwrap();
    let handled = link.recovery.histories()[&bot_player].handled();
    let arrival_state = ball_state(ball);
    let bot_exactly_once = arrival_drains == 1
        && handled >= bot_sequence
        && !retained(&link.recovery)
        && arrival_state == Some(BallState::OnField(arrival_slot))
        && violations == 0;
    assert_eq!(
        arrival_drains, 1,
        "in-flight intent drained {arrival_drains} times"
    );
    assert_eq!(
        violations,
        0,
        "ledger violations after drain: {:?}",
        finished.authority.violations().0
    );
    assert_eq!(
        arrival_state,
        Some(BallState::OnField(arrival_slot)),
        "intent effect missing"
    );
    assert!(bot_exactly_once);
    println!("INFLIGHT INTENT DRAINED intent=BallArrived seat=bot retained_after_close={retained_after_close} gap_paused={gap_paused} own_seat_replay_records={own_records} own_seat_applied={own_applied} own_seat_drains={own_drains} drains={drains} arrival_drains={arrival_drains} duplicate_deliveries_noop={duplicates_noop} ledger_violations={violations} bot_exactly_once={bot_exactly_once} own_seat_delivered={own_delivered} recovery_frozen_at_c={frozen_at_c} phase={:?}", link.recovery.phase());
}

struct MissingIntent<'a, S> {
    recovery: Recovery,
    own: &'a migration::OwnSeat,
    root: &'a Root,
    key: &'a decented_net::Keys,
    svc: &'a S,
    hole: u64,
    own_ball: BallId,
    own_slot: u8,
    frontier: &'a Receipt,
    promotion_ms: u64,
    rec_ms: u64,
    drains: usize,
    departures_ran: bool,
}
/// The own seat's sealed tail has a hole that is never supplied. Up to the
/// 5000 ms recovery deadline every step past it is refused with `Gap`: no
/// later intent of the seat drains, no departure runs and the seat is not
/// reclaimed. At the deadline recovery fails with its reason, and stays
/// failed. Committed state never moves.
fn missing_intent_pause<S: Fn() -> migration::Services>(m: MissingIntent<'_, S>) {
    let MissingIntent {
        mut recovery,
        own,
        root,
        key,
        svc,
        hole,
        own_ball,
        own_slot,
        frontier,
        promotion_ms,
        mut rec_ms,
        drains,
        departures_ran,
    } = m;
    let player = own.player();
    let handled = |recovery: &Recovery| recovery.histories()[&player].handled();
    // Later intents of the seat were supplied, the BallArrived among them.
    let supplied_after_hole = own
        .journals()
        .1
        .pending()
        .filter(|(sequence, _)| *sequence > hole)
        .count();
    assert!(supplied_after_hole > 0);
    let receipt = recovery.sequencer().receipt().clone();
    let image = recovery.sequencer().image().to_vec();
    let runner = |recovery: &Recovery| {
        migration::committed_runner(root, recovery.sequencer().image(), svc()).unwrap()
    };
    let seat_kept = |recovery: &Recovery| {
        let restored = runner(recovery);
        restored.authority.human_count() == 3
            && recovery
                .sequencer()
                .receipt()
                .watermarks
                .iter()
                .any(|m| m.player == player)
    };
    let in_transit = |recovery: &Recovery| {
        runner(recovery)
            .authority
            .ledger()
            .iter()
            .any(|(id, state)| {
                *id == own_ball
                    && matches!(state, BallState::InTransit { to, .. } if *to == own_slot)
            })
    };
    // Everything before the hole drained; nothing at or after it did.
    assert_eq!(
        handled(&recovery),
        hole - 1,
        "intent before the hole lost or one skipped"
    );
    assert_eq!(recovery.phase(), RecoveryPhase::Draining);
    assert!(in_transit(&recovery));
    assert!(seat_kept(&recovery));
    let deadline = promotion_ms + 5000;
    let mut refusals = 0;
    while rec_ms < deadline - 1 {
        rec_ms = (rec_ms + 250).min(deadline - 1);
        recovery.poll(rec_ms).unwrap();
        assert_eq!(recovery.next_input().err(), Some(Error::Gap));
        assert_eq!(
            migration::recover_next(&mut recovery, key, rec_ms, svc).err(),
            Some(Error::Gap)
        );
        assert_eq!(recovery.begin_round(), Err(Error::Gap));
        assert_eq!(recovery.phase(), RecoveryPhase::Draining);
        assert_eq!(recovery.sequencer().receipt(), &receipt);
        assert_eq!(recovery.sequencer().image(), image.as_slice());
        assert_eq!(handled(&recovery), hole - 1);
        refusals += 1;
    }
    let paused_until_deadline = refusals > 0
        && recovery.phase() == RecoveryPhase::Draining
        && handled(&recovery) == hole - 1
        && in_transit(&recovery)
        && seat_kept(&recovery);
    assert!(paused_until_deadline);
    // At the deadline: failed with the reason, and it stays failed.
    let outcome = recovery.poll(deadline);
    assert_eq!(outcome, Err(Error::Invalid("recovery deadline")));
    assert_eq!(recovery.phase(), RecoveryPhase::Failed);
    assert_eq!(recovery.poll(deadline + 1000), Err(Error::Closed));
    assert!(migration::recover_next(&mut recovery, key, deadline + 1000, svc).is_err());
    assert!(migration::recover_departures(&mut recovery, key, deadline + 1000, svc).is_err());
    assert!(recovery.begin_round().is_err());
    let late = own
        .journals()
        .1
        .pending()
        .find(|(sequence, _)| *sequence == hole)
        .map(|(_, bytes)| bytes.to_vec())
        .unwrap();
    assert!(recovery.supply(player, hole, late).is_err());
    assert_eq!(recovery.phase(), RecoveryPhase::Failed);
    let committed_unchanged =
        recovery.sequencer().receipt() == &receipt && recovery.sequencer().image() == image;
    assert!(committed_unchanged);
    assert!(!departures_ran);
    let skipped = handled(&recovery) - (hole - 1);
    let reclaimed = !seat_kept(&recovery);
    let frozen_at_c = SessionImage::decode(root, recovery.sequencer().image())
        .unwrap()
        .logical_ms
        == frontier.logical_ms;
    assert!(frozen_at_c && in_transit(&recovery) && skipped == 0 && !reclaimed);
    println!("MISSING OWN-SEAT INTENT hole={hole} handled_own_intents={} supplied_after_hole={supplied_after_hole} total_drains={drains} refusals_before_deadline={refusals} paused_until_deadline={paused_until_deadline} skipped_intents={skipped} seat_reclaimed={reclaimed} departures_run={departures_ran} ball_still_in_transit={} committed_state_unchanged={committed_unchanged} recovery_frozen_at_c={frozen_at_c} outcome={outcome:?} phase={:?}", handled(&recovery), in_transit(&recovery), recovery.phase());
}

// The original's signed approval on the pair link expires mid-match. The
// standby stops replicating without latching a fault and still promotes on
// its own admission. The watch expiry is a synthetic elapsed sample.
#[test]
fn original_approval_expiry_stops_replication_but_standby_still_promotes() {
    let mut lobby = Lobby::new();
    let until = unix_now() + 3;
    let expiring = signed_until(&lobby.original, until);
    let (descriptor, source, receiver, _, clock) =
        complete_bootstrap_as(&mut lobby, Some(&expiring));
    let now = || clock.now_ms();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    // The original's own runtime keeps a long-lived approval, so it keeps
    // proposing after the pair-link approval the standby checks has expired.
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let mut commits = 0;
    let stage = |live: &mut migration::LivePrimary, tick: u64| {
        live.stage(
            migration::BatchTime {
                logical_ms: tick * 16,
                security_ms: tick * 16,
                held_ms: 0,
            },
            &[],
            &Default::default(),
            |h, _| {
                if tick == 1 {
                    h.start(16).map_err(|_| Error::Closed)?;
                }
                Ok(())
            },
        )
        .unwrap()
    };
    for tick in 1..=4 {
        assert!(stage(&mut live, tick));
        let tick_started = Instant::now();
        let mut committed = false;
        loop {
            committed |= live
                .poll()
                .unwrap()
                .iter()
                .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
            standby.poll().unwrap();
            // The certificate trails its receipt; wait for it too.
            if committed && live.frontier_membership().is_ok() {
                break;
            }
            bounded(tick_started);
        }
        commits = tick;
    }
    assert_eq!(standby.receipt().index, commits);
    let frontier = standby.receipt().clone();
    // Keep both sides polling across the expiry instant. The match runs
    // (`Activity::Advancing` on both sides), so answered probes are not
    // progress: with nothing committed the original pauses softly, never
    // latched, and keeps probing and polling.
    let wait = Instant::now();
    while unix_now() <= until {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        assert!(wait.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(live.activity(), Activity::Advancing);
    assert_eq!(standby.activity(), Activity::Advancing);
    standby.poll().unwrap();
    assert_eq!(standby.original(), migration::OriginalLink::Unauthorized);
    assert!(standby.failure().is_none());
    let restores_at_expiry = standby.restores();
    // The still-running original proposes C+1; the standby never restores it.
    assert!(stage(&mut live, commits + 1));
    // The standby no longer answers the original, so the original's watch
    // keeps it paused with `BACKUP_LOST` (softly), its pending batch kept.
    let backup_lost = Error::Invalid(migration::BACKUP_LOST);
    let race = Instant::now();
    while race.elapsed() < Duration::from_millis(200) || live.paused().is_none() {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        assert!(
            race.elapsed() < Duration::from_secs(2),
            "the original never paused"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let original_paused = live.paused() == Some(backup_lost) && live.failure().is_none();
    assert!(original_paused);
    let restores_after_expiry = standby.restores() - restores_at_expiry;
    assert_eq!(restores_after_expiry, 0);
    assert!(live.has_pending());
    assert_eq!(standby.receipt(), &frontier);
    let standby_latched = standby.failure().is_some();
    assert!(!standby_latched);
    let mut promoted = promote_on_watch(standby).unwrap();
    assert_eq!(promoted.recovery.promotion().final_receipt, frontier);
    assert_eq!(promoted.original(), migration::OriginalLink::Unauthorized);
    // Nothing, not even Promote, is released to the unauthorized original.
    promoted.poll(now()).unwrap();
    let quiet = Instant::now();
    while quiet.elapsed() < Duration::from_millis(100) {
        assert!(live.poll().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(2));
    }
    let promote_withheld = !live.primary().is_closed();
    assert!(promote_withheld);
    println!("ORIGINAL EXPIRY PROMOTION commits_before_expiry={commits} original_link={:?} standby_latched={standby_latched} restores_after_expiry={restores_after_expiry} original_paused_backup_lost={original_paused} promoted_final_index={} promote_withheld_from_expired_original={promote_withheld}", promoted.original(), promoted.recovery.promotion().final_receipt.index);
}

// Fault narrowing on the owned standby, over actual QUIC. A frame from the
// original that fails a protocol check only stops replication: the standby
// stays healthy and promotes once the watch expires. A standby-side fault
// latches and promotion is refused, with the standby handed back. The
// standby-side fault here is a poisoned replay session: the original's pair
// link re-sends its own activation vote under the same replay sequence with
// a different state hash, which Fray treats as a permanent replay conflict.
#[test]
fn standby_side_fault_latches_but_original_frame_rejection_does_not() {
    let mut outcomes = vec![];
    for case in ["frame_rejected", "standby_fault"] {
        let mut lobby = Lobby::new();
        let (descriptor, mut source, receiver, _, clock) = complete_bootstrap(&mut lobby);
        let root = descriptor.root.clone();
        let now = || clock.now_ms();
        let mut standby = migration::LiveStandby::new(
            descriptor.clone(),
            receiver,
            lobby.identities[0].clone(),
            true,
            clock,
        )
        .unwrap();
        let bytes = match case {
            // Not a control record at all: Fray's named control-kind check.
            "frame_rejected" => vec![0xff; 40],
            _ => {
                let member = root
                    .members
                    .iter()
                    .find(|m| m.key == Some(lobby.original.pubkey().to_bytes()))
                    .unwrap();
                CapabilityAck::sign(&root, member.player, [42; 32], 1, lobby.original.keys())
                    .unwrap()
                    .encode(&root)
                    .unwrap()
            }
        };
        source.channel.enqueue(PacketKind::Control, &bytes).unwrap();
        while let Some(wire) = source.channel.poll_send(now()).unwrap() {
            source.network.send_reliable(wire);
        }
        let wait = Instant::now();
        let mut polled = Ok(vec![]);
        while polled.is_ok() && standby.original() == migration::OriginalLink::Live {
            polled = standby.poll();
            bounded(wait);
        }
        let latched = standby.failure().is_some();
        let original = standby.original();
        let receipt = standby.receipt().clone();
        let promoted = match promote_on_watch(standby) {
            Ok(promoted) => {
                assert_eq!(promoted.recovery.promotion().final_receipt, receipt);
                Ok(())
            }
            Err(refused) => Err((refused.error, refused.standby.is_some())),
        };
        match case {
            "frame_rejected" => {
                assert!(polled.is_ok(), "{polled:?}");
                assert!(!latched, "original frame rejection latched the standby");
                assert_eq!(original, migration::OriginalLink::Rejected);
                assert_eq!(promoted, Ok(()));
            }
            _ => {
                assert_eq!(polled, Err(Error::Conflict));
                assert!(latched, "standby-side fault did not latch");
                assert_eq!(original, migration::OriginalLink::Live);
                assert_eq!(promoted, Err((Error::Closed, true)));
            }
        }
        outcomes.push(format!(
            "{case}: latched={latched} original_link={original:?} promote={}",
            if promoted.is_ok() {
                "ok"
            } else {
                "refused_standby_returned"
            }
        ));
    }
    println!("STANDBY FAULT NARROWING {}", outcomes.join(" "));
}

// A faulty original's candidate is a real fault, not a late frame. Fray
// refuses a candidate whose index or parent does not follow the installed
// receipt as `StandbyFault::Frame(Stale)`; only a late probe answer and a late
// chunk of an expired transfer are ignored. On the actual QUIC pair link the
// standby therefore moves the original to `Rejected` (it is not dropped and
// replication does not go on), stays unlatched, installs nothing, and stops
// probing, so its watch expires and it promotes.
#[test]
fn a_candidate_with_a_wrong_index_or_parent_rejects_the_original() {
    let mut outcomes = vec![];
    for case in ["wrong_index", "wrong_parent"] {
        let mut lobby = Lobby::new();
        let (descriptor, mut source, receiver, _, clock) = complete_bootstrap(&mut lobby);
        let root = descriptor.root.clone();
        let context = root.context().unwrap();
        let now = || clock.now_ms();
        let mut standby = migration::LiveStandby::new(
            descriptor.clone(),
            receiver,
            lobby.identities[0].clone(),
            true,
            clock,
        )
        .unwrap();
        let receipt = standby.receipt().clone();
        let next = Candidate {
            sequence: 1_000_000,
            term: 0,
            index: receipt.index + 1,
            parent: receipt.digest(&context).unwrap(),
            logical_ms: receipt.logical_ms + 16,
            image: standby.image().to_vec(),
            watermarks: receipt.watermarks.clone(),
            outputs: vec![],
        };
        let candidate = match case {
            "wrong_index" => Candidate {
                index: receipt.index + 2,
                ..next
            },
            _ => Candidate {
                parent: [9; 32],
                ..next
            },
        };
        source
            .channel
            .enqueue(PacketKind::Candidate, &candidate.encode(&context).unwrap())
            .unwrap();
        while let Some(wire) = source.channel.poll_send(now()).unwrap() {
            source.network.send_reliable(wire);
        }
        let wait = Instant::now();
        while standby.original() == migration::OriginalLink::Live
            && wait.elapsed() < Duration::from_secs(3)
        {
            standby.poll().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        let original = standby.original();
        assert_eq!(
            original,
            migration::OriginalLink::Rejected,
            "{case}: a faulty candidate was dropped, not rejected"
        );
        let latched = standby.failure().is_some();
        assert!(!latched, "{case}: a faulty candidate latched the standby");
        assert_eq!(standby.receipt(), &receipt);
        assert_eq!(standby.restores(), 0);
        // Rejected, the standby stops probing: nothing more reaches the
        // original once what was already in flight is drained.
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_millis(100) {
            standby.poll().unwrap();
            while source.network.poll().is_some() {}
            std::thread::sleep(Duration::from_millis(2));
        }
        let quiet = Instant::now();
        let mut probes = 0;
        while quiet.elapsed() < Duration::from_millis(200) {
            standby.probe().unwrap();
            standby.poll().unwrap();
            while let Some(event) = source.network.poll() {
                if matches!(event, ClientNetEvent::Reliable(_)) {
                    probes += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probes, 0, "{case}: a rejected original was still probed");
        let promoted =
            promote_on_watch(standby).map(|p| p.recovery.promotion().final_receipt.clone());
        assert_eq!(
            promoted.as_ref().ok(),
            Some(&receipt),
            "{case}: no takeover"
        );
        outcomes.push(format!(
            "{case}: original_link={original:?} latched={latched} probes_after={probes} promoted=true"
        ));
    }
    println!("TWANG FAULTY CANDIDATE {}", outcomes.join(" "));
}

// An app that probes every frame (about 10 ms here) must neither latch a
// healthy standby nor pause the original. The wrappers coalesce probes inside
// Fray's 50 ms minimum gap, so the actors see at most one probe per 50 ms
// (Fray itself answers a faster one with `Stale`, which would latch both
// sides). The standby's 200 ms watch stays fresh across 400 ms of fast
// probing only if probes do reach the actor and the original answers, the
// original still commits, and the standby still promotes.
#[test]
fn per_frame_probes_neither_latch_the_standby_nor_pause_the_original() {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let commit =
        |live: &mut migration::LivePrimary, standby: &mut migration::LiveStandby, tick: u64| {
            assert!(live
                .stage(
                    migration::BatchTime {
                        logical_ms: tick * 16,
                        security_ms: tick * 16,
                        held_ms: 0,
                    },
                    &[],
                    &Default::default(),
                    // Lobby batches: the room stays `Activity::Idle`, so the
                    // original's answered probes are standby progress.
                    |_, _| Ok(()),
                )
                .unwrap());
            let tick_started = Instant::now();
            let mut committed = false;
            loop {
                committed |= live
                    .poll()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
                standby.poll().unwrap();
                // The certificate trails its receipt; wait for it too.
                if committed && live.frontier_membership().is_ok() {
                    break;
                }
                bounded(tick_started);
            }
        };
    for tick in 1..=2 {
        commit(&mut live, &mut standby, tick);
    }
    assert_eq!(standby.receipt().index, 2);
    // Per-frame probes: at least 40 of them, over at least 400 ms (past one
    // 200 ms watch period with no commits). Counted, not timed, so a loaded
    // machine runs longer instead of probing less.
    const PROBES: u32 = 40;
    // The standby's coalescing gap (`PROBE_MIN_GAP_MS` in `standby.rs`).
    const PROBE_MIN_GAP_MS: u128 = 50;
    let mut attempts = 0u32;
    // Past one watch period, answered probes alone keep the standby fresh.
    // A probe's answer counts only within 200 ms of it, so a scheduling
    // stall that long on a loaded machine can let one sample read expired;
    // the loop then runs on until probes have made it fresh again. It ends
    // only on a fresh sample, at least 400 ms (two watch periods) without a
    // commit, which only answered probes can give.
    let mut fresh = false;
    let mut expired_samples = 0u32;
    let fast = Instant::now();
    while attempts < PROBES || fast.elapsed() < Duration::from_millis(400) || !fresh {
        live.probe()
            .expect("original probe refused: paused by fast probes");
        standby
            .probe()
            .expect("standby probe refused: latched by fast probes");
        attempts += 1;
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        assert!(live.failure().is_none(), "original latched by fast probes");
        assert_eq!(live.paused(), None, "original paused by fast probes");
        assert!(
            standby.failure().is_none(),
            "standby latched by fast probes"
        );
        if fast.elapsed() > Duration::from_millis(250) {
            // Past one 200 ms watch period with no commits: only answered
            // probes keep the standby fresh.
            fresh = !standby.expired().unwrap();
            expired_samples += u32::from(!fresh);
        }
        // A hang guard, not a property.
        assert!(
            fast.elapsed() < Duration::from_secs(10),
            "probes never reached the actor"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Fast means faster than the pacing rule: on average the probes came
    // inside the standby's coalescing gap, so some were coalesced.
    let mean_gap = fast.elapsed().as_millis() / attempts as u128;
    assert!(
        mean_gap < PROBE_MIN_GAP_MS,
        "probes were not fast: {attempts} in {} ms",
        fast.elapsed().as_millis()
    );
    assert_eq!(standby.original(), migration::OriginalLink::Live);
    // The original still commits and the standby installs it.
    commit(&mut live, &mut standby, 3);
    assert!(live.failure().is_none() && standby.failure().is_none());
    let frontier = standby.receipt().clone();
    assert_eq!(frontier.index, 3);
    // The standby still promotes once the watch expires.
    let promoted = promote_on_watch(standby).unwrap();
    assert_eq!(promoted.recovery.promotion().final_receipt, frontier);
    println!(
        "TWANG FAST PROBES attempts={attempts} expired_samples={expired_samples} commits=3 promoted_final_index={}",
        frontier.index
    );
}

// Refused pair-link frames are dropped and counted, never latched, and
// harmless late frames are not refusals at all. Fray's channel
// (`PacketReceiver::receive`) drops a partial transfer 500 ms after it began;
// a chunk of that very transfer arriving as it is dropped is ignored and
// counted (`late_chunks`), and any other valid frame is delivered. Here, on
// the actual QUIC pair link: a late certificate for an older receipt is
// refused (`refused_frames`); a transfer left half-sent for 600 ms while the
// room plays on expires without costing a frame, and its late second chunk
// latches nothing; and a transfer whose second chunk is the first frame after
// its deadline has that chunk ignored as late, not refused. The original
// latches none of them and keeps committing.
#[test]
fn stale_pair_link_frames_are_dropped_and_the_original_still_commits() {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = descriptor.root.clone();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let commit =
        |live: &mut migration::LivePrimary, standby: &mut migration::LiveStandby, tick: u64| {
            assert!(live
                .stage(
                    migration::BatchTime {
                        logical_ms: tick * 16,
                        security_ms: tick * 16,
                        held_ms: 0,
                    },
                    &[],
                    &Default::default(),
                    |h, _| {
                        if tick == 1 {
                            h.start(16).map_err(|_| Error::Closed)?;
                        }
                        Ok(())
                    },
                )
                .unwrap());
            let tick_started = Instant::now();
            let mut committed = false;
            loop {
                // A per-frame probe, as a driver makes in every phase. The
                // match runs from tick 1 (`Activity::Advancing`), so only
                // receipts are progress; the probe keeps Fray's stall
                // deferral available to the original.
                live.probe().unwrap();
                committed |= live
                    .poll()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
                standby.poll().unwrap();
                if committed && live.frontier_membership().is_ok() {
                    break;
                }
                bounded(tick_started);
            }
        };
    commit(&mut live, &mut standby, 1);
    let old_certificate = live.frontier_membership().unwrap().encode(&root).unwrap();
    commit(&mut live, &mut standby, 2);
    // A Pulse answering a probe more than 200 ms late (under load) is no
    // refusal: Fray ignores it (`late_answers`).
    let refused_before = live.refused_frames();

    // The first chunk of a two-chunk transfer far above the live stream (it
    // never completes, so it moves no transfer window), then the standby's
    // genuine certificate for receipt 1, re-framed: Fray refuses it as
    // `Stale`. The link is ordered, so once that refusal is counted the
    // half transfer is held, its 500 ms deadline running. The certificate
    // does complete, so its id moves Fray's window (`highest`): it is the
    // highest id that drops no live frame, `MAX_JOURNAL_RECORDS - 1`, which
    // the standby's own stream never reaches in this test.
    let half = Frame::split(
        root.session,
        0,
        u64::MAX - 1,
        PacketKind::Control,
        &[0x5a; 1200],
    )
    .unwrap();
    assert_eq!(half.len(), 2);
    let late_id = MAX_JOURNAL_RECORDS as u64 - 1;
    let late = Frame::split(
        root.session,
        0,
        late_id,
        PacketKind::Control,
        &old_certificate,
    )
    .unwrap();
    {
        let (network, peer) = standby.pair_network_mut();
        network.send_reliable(peer, half[0].encode().unwrap());
        for frame in &late {
            network.send_reliable(peer, frame.encode().unwrap());
        }
    }
    let waiting = Instant::now();
    while live.refused_frames() == refused_before {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        standby.poll().unwrap();
        bounded(waiting);
    }
    let late_certificate_dropped =
        live.refused_frames() > refused_before && live.failure().is_none();
    assert!(late_certificate_dropped, "a late certificate latched");
    assert_eq!(live.frontier_membership().unwrap().receipt.index, 2);

    // The room plays on past the half transfer's 500 ms deadline. Fray drops
    // the expired partial and delivers the frame that found it expired, so
    // the room keeps committing. Its second chunk then arrives late and is
    // held as a new partial, never latched; had the partial survived, the
    // chunk would complete a transfer of junk, which latches.
    let aging = Instant::now();
    let mut tick = 3;
    while aging.elapsed() < Duration::from_millis(600) {
        commit(&mut live, &mut standby, tick);
        tick += 1;
    }
    {
        let (network, peer) = standby.pair_network_mut();
        network.send_reliable(peer, half[1].encode().unwrap());
    }
    let resumed = tick + 2;
    while tick <= resumed {
        commit(&mut live, &mut standby, tick);
        tick += 1;
    }
    let expired_silently = live.failure().is_none();
    assert!(expired_silently, "an expired transfer latched");

    // A transfer whose second chunk is the first frame the original reads
    // after the deadline: Fray ignores that chunk as late. The standby is
    // not polled meanwhile, so it sends nothing else; the original keeps
    // probing and polling (it pauses softly, nothing commits) and reads the
    // first chunk at once. The hold is well past 500 ms, so the transfer has
    // expired even if that first read was slow.
    let held = Frame::split(
        root.session,
        0,
        u64::MAX - 2,
        PacketKind::Control,
        &[0x5b; 1200],
    )
    .unwrap();
    assert_eq!(held.len(), 2);
    {
        let (network, peer) = standby.pair_network_mut();
        network.send_reliable(peer, held[0].encode().unwrap());
    }
    let hold = Instant::now();
    while hold.elapsed() < Duration::from_millis(900) {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(5));
    }
    // A fresh baseline: every earlier frame is counted by now.
    let refused_before_expiry = live.refused_frames();
    let late_before_expiry = live.late_chunks();
    {
        let (network, peer) = standby.pair_network_mut();
        network.send_reliable(peer, held[1].encode().unwrap());
    }
    let waiting = Instant::now();
    while live.late_chunks() == late_before_expiry {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        bounded(waiting);
    }
    let expiry_dropped = live.late_chunks() == late_before_expiry + 1
        && live.refused_frames() == refused_before_expiry
        && live.failure().is_none();
    assert!(
        expiry_dropped,
        "the expired transfer's chunk was not ignored once, unrefused: late {} (before {late_before_expiry}), refused {} (before {refused_before_expiry})",
        live.late_chunks(),
        live.refused_frames()
    );
    // The standby is back: the room commits again and the pause clears.
    let end = tick + 2;
    while tick <= end {
        commit(&mut live, &mut standby, tick);
        tick += 1;
    }
    assert_eq!(live.paused(), None);
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert_eq!(live.primary().receipt().index, end);
    assert_eq!(standby.receipt().index, end);
    assert_eq!(live.frontier_membership().unwrap().receipt.index, end);
    println!(
        "TWANG STALE PAIR FRAMES late_certificate_dropped={late_certificate_dropped} expired_silently={expired_silently} expiry_dropped={expiry_dropped} refused={} late_chunks={} late_answers={} final_index={end}",
        live.refused_frames(),
        live.late_chunks(),
        live.late_answers()
    );
}

/// A bootstrapped original and standby over the real pair link, both
/// `Activity::Idle` (the lobby), and their shared runner clock.
fn idle_pair() -> (
    Root,
    migration::LivePrimary,
    migration::LiveStandby,
    migration::RunnerClock,
) {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    let live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    (descriptor.root, live, standby, clock)
}
/// Stage one lobby batch at game time `tick * 16` (no match starts) and run
/// both sides until it commits and its certificate follows. `probe` adds a
/// per-frame probe.
fn commit_lobby_tick(
    live: &mut migration::LivePrimary,
    standby: &mut migration::LiveStandby,
    tick: u64,
    probe: bool,
) {
    let time = migration::BatchTime {
        logical_ms: tick * 16,
        security_ms: tick * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let started = Instant::now();
    let mut committed = false;
    loop {
        if probe {
            live.probe().unwrap();
        }
        committed |= live
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
        standby.poll().unwrap();
        if committed && live.frontier_membership().is_ok() {
            return;
        }
        bounded(started);
    }
}

// A healthy idle room never pauses on the standby-progress watch, whichever
// way the driver keeps it fresh: lobby commits every frame (game time
// advancing, `IDLE_COMMIT_EVERY_MS`) with no probe, or per-frame probes with
// nothing committed at all (both sides `Activity::Idle`, so each Pulse is
// progress). Each phase runs well past the watch's 200 ms.
#[test]
fn an_idle_armed_lobby_never_pauses_on_the_standby_watch() {
    let (_, mut live, mut standby, _) = idle_pair();
    // Both runtimes derive `Idle` from the lobby.
    assert_eq!(live.activity(), Activity::Idle);
    assert_eq!(standby.activity(), Activity::Idle);
    let phase = Duration::from_millis(700);
    let commits = Instant::now();
    let mut tick = 1;
    while commits.elapsed() < phase {
        commit_lobby_tick(&mut live, &mut standby, tick, false);
        assert_eq!(live.paused(), None, "an idle lobby committing paused");
        tick += 1;
        std::thread::sleep(Duration::from_millis(16));
    }
    let committed = tick - 1;
    assert_eq!(live.activity(), Activity::Idle);
    assert_eq!(standby.activity(), Activity::Idle);
    let probes = Instant::now();
    while probes.elapsed() < phase {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        assert_eq!(live.paused(), None, "an idle lobby probing paused");
        std::thread::sleep(Duration::from_millis(16));
    }
    let never_paused = live.failure().is_none() && live.status().unwrap() == WatchStatus::Live;
    assert!(never_paused, "{:?}", live.failure());
    assert_eq!(live.primary().receipt().index, committed);
    println!("TWANG IDLE LOBBY WATCH idle_commits={committed} probe_only_ms={} never_paused={never_paused}", phase.as_millis());
}

// Send in the frame that stages: `flush` right after `stage` puts the batch
// on the pair link. The original is not polled again, yet the standby
// receives and installs the batch; the original's next poll then commits it.
#[test]
fn a_flushed_batch_reaches_the_standby_without_another_poll() {
    let (_, mut live, mut standby, _) = idle_pair();
    for tick in 1..=2 {
        commit_lobby_tick(&mut live, &mut standby, tick, false);
    }
    let time = migration::BatchTime {
        logical_ms: 3 * 16,
        security_ms: 3 * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    live.flush().unwrap();
    let t = Instant::now();
    while standby.receipt().index < 3 {
        standby.poll().unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "the staged batch never left without a poll"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let installed_after = t.elapsed();
    let t = Instant::now();
    'commit: loop {
        for event in live.poll().unwrap() {
            if matches!(event, migration::RuntimeEvent::Committed { .. }) {
                break 'commit;
            }
        }
        standby.poll().unwrap();
        bounded(t);
    }
    assert_eq!(live.primary().receipt().index, 3);
    assert!(live.failure().is_none() && standby.failure().is_none());
    println!(
        "TWANG FLUSH AFTER STAGE installed_without_poll_ms={}",
        installed_after.as_millis()
    );
}

// The standby probes inside its own poll. Its driver here never calls
// `probe`, and nothing commits: an idle lobby whose healthy original probes
// and polls every frame. The standby's watch stays fresh on the original's
// answers alone, so it never expires and promotion is refused: a forgotten
// probe cannot cause a false takeover.
#[test]
fn a_standby_that_never_probes_stays_live_on_an_idle_healthy_original() {
    let (_, mut live, mut standby, _) = idle_pair();
    commit_lobby_tick(&mut live, &mut standby, 1, true);
    let idle = Instant::now();
    let mut samples = 0u32;
    while idle.elapsed() < Duration::from_millis(700) {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        if idle.elapsed() > Duration::from_millis(250) {
            // Past one 200 ms watch period with nothing committed.
            assert!(!standby.expired().unwrap(), "the standby's watch expired");
            samples += 1;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    assert!(samples > 0);
    assert_eq!(live.paused(), None);
    let standby = match standby.promote() {
        Err(migration::PromoteRefused {
            error: Error::Stale,
            standby: Some(back),
        }) => *back,
        Err(refused) => panic!("promotion refused otherwise: {:?}", refused.error),
        Ok(_) => panic!("a standby promoted on an idle, healthy original"),
    };
    assert!(standby.failure().is_none());
    assert_eq!(standby.original(), migration::OriginalLink::Live);
    println!("TWANG STANDBY SELF-PROBE idle_ms=700 fresh_samples={samples} promoted=false");
}

// The missed promotion. The standby stops reading the original and promotes
// on its own watch; its `Promote` is never delivered. The original, polled
// and probing every frame, must not stall silently: its standby-progress
// watch pauses it with `BACKUP_LOST` about 200 ms (plus a frame) after the
// standby's last answer. The pause is soft (never latched), and it persists,
// because the standby really is gone: the original keeps polling, probing
// and even staging, and nothing commits. It still reads `Promote` once that
// arrives.
#[test]
fn a_missed_promotion_pauses_the_original_with_backup_lost() {
    const FRAME_MS: u64 = 16;
    let (_, mut live, mut standby, clock) = idle_pair();
    for tick in 1..=3 {
        commit_lobby_tick(&mut live, &mut standby, tick, true);
    }
    // The standby's last answer: from here it reads nothing more.
    let silent_at = clock.now_ms();
    let started = Instant::now();
    let backup_lost = Error::Invalid(migration::BACKUP_LOST);
    let paused_at = loop {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        if let Some(reason) = live.paused() {
            assert_eq!(reason, backup_lost);
            break clock.now_ms();
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the original stalled silently: its watch never paused it"
        );
        std::thread::sleep(Duration::from_millis(FRAME_MS));
    };
    let delay = paused_at - silent_at;
    // Load slack on top of the watch's 200 ms and one frame.
    assert!(
        delay <= 200 + FRAME_MS + 150,
        "paused {delay} ms after the standby went silent"
    );
    assert!(live.failure().is_none(), "a soft pause latched");
    // The standby promotes; its `Promote` is never delivered. The original
    // stays paused, never closed and never latched, and keeps working: it
    // probes, polls and stages, but its batch never commits.
    let mut promoted = promote_on_watch(standby).unwrap();
    let final_index = promoted.recovery.promotion().final_receipt.index;
    let time = migration::BatchTime {
        logical_ms: 4 * 16,
        security_ms: 4 * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let undelivered = Instant::now();
    while undelivered.elapsed() < Duration::from_millis(600) {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert_eq!(live.paused(), Some(backup_lost.clone()));
        std::thread::sleep(Duration::from_millis(FRAME_MS));
    }
    assert!(live.failure().is_none());
    assert!(!live.primary().is_closed());
    assert!(live.has_pending());
    assert_eq!(live.primary().receipt().index, final_index);
    // Delivered late, `Promote` still closes the paused original.
    let paused_first = poll_until_promoted(&mut live, Instant::now(), || {
        promoted.poll(clock.now_ms()).unwrap()
    });
    assert!(paused_first && live.primary().is_closed());
    assert_eq!(live.primary().receipt().index, final_index);
    println!(
        "TWANG MISSED PROMOTION paused_after_ms={delay} reason={:?} soft_pause_persisted=true promote_read_late={}",
        migration::BACKUP_LOST,
        live.primary().is_closed()
    );
}

/// Stage one batch at game time `tick * 16` (`start` starts the match in it)
/// and run both sides, probing every frame, until it commits and its
/// certificate follows. Returns whether the original was paused at any
/// sample on the way.
fn commit_tick_watched(
    live: &mut migration::LivePrimary,
    standby: &mut migration::LiveStandby,
    tick: u64,
    start: bool,
) -> bool {
    let time = migration::BatchTime {
        logical_ms: tick * 16,
        security_ms: tick * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |h, _| {
            if start {
                h.start(tick * 16).map_err(|_| Error::Closed)?;
            }
            Ok(())
        })
        .unwrap());
    let started = Instant::now();
    let mut paused = live.paused().is_some();
    let mut committed = false;
    loop {
        live.probe().unwrap();
        committed |= live
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
        paused |= live.paused().is_some();
        standby.poll().unwrap();
        if committed && live.frontier_membership().is_ok() {
            return paused;
        }
        bounded(started);
    }
}

// Idle to race. The lobby idles on answered probes alone, with nothing
// committed for well over the watch's 200 ms, then the match starts. The
// commit that starts it switches both sides to `Activity::Advancing`, and
// the starting batch and the first race batch commit without the original
// pausing: the switch starts a fresh no-progress window, so the idle spell
// before it convicts nothing.
#[test]
fn an_idle_lobby_starting_a_race_never_convicts_the_first_batch() {
    let (_, mut live, mut standby, clock) = idle_pair();
    commit_lobby_tick(&mut live, &mut standby, 1, true);
    let idle = Instant::now();
    while idle.elapsed() < Duration::from_millis(500) {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        assert!(standby.poll().unwrap().is_empty());
        assert_eq!(live.paused(), None, "an idle lobby probing paused");
        std::thread::sleep(Duration::from_millis(16));
    }
    assert_eq!(live.activity(), Activity::Idle);
    // The starting batch (tick 2) and the first batch under `Advancing`
    // (tick 3), committed back to back as a driver does every frame. A
    // conviction is a pause less than 200 ms after the last progress (here,
    // the last adopted commit): only the idle spell could cause one. A round
    // trip slower than 200 ms (a loaded machine) pauses softly by design and
    // is only counted.
    let mut progress_at = None;
    let mut convicted = None;
    let mut slow_pauses = 0u32;
    for tick in 2..=3 {
        let time = migration::BatchTime {
            logical_ms: tick * 16,
            security_ms: tick * 16,
            held_ms: 0,
        };
        assert!(live
            .stage(time, &[], &Default::default(), |h, _| {
                if tick == 2 {
                    h.start(32).map_err(|_| Error::Closed)?;
                }
                Ok(())
            })
            .unwrap());
        let started = Instant::now();
        let mut committed = false;
        loop {
            live.probe().unwrap();
            if live
                .poll()
                .unwrap()
                .iter()
                .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }))
            {
                committed = true;
                progress_at = Some(clock.now_ms());
            }
            let now = clock.now_ms();
            if live.paused().is_some() {
                match progress_at {
                    Some(at) if now - at >= 200 => slow_pauses += 1,
                    // Before the first adopted commit the lobby was idle:
                    // answered probes were its progress, so any pause there
                    // convicts too.
                    _ => {
                        convicted.get_or_insert((tick, progress_at.map(|at| now - at)));
                    }
                }
            }
            standby.poll().unwrap();
            if committed && live.frontier_membership().is_ok() {
                break;
            }
            bounded(started);
        }
        if tick == 2 {
            assert_eq!(live.activity(), Activity::Advancing);
            assert_eq!(standby.activity(), Activity::Advancing);
        }
    }
    assert_eq!(convicted, None, "convicted (tick, ms after progress)");
    for tick in 4..=6 {
        commit_tick_watched(&mut live, &mut standby, tick, false);
    }
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert_eq!(live.primary().receipt().index, 6);
    println!("TWANG IDLE TO RACE idle_ms=500 convicted=false slow_round_trip_pauses={slow_pauses} final_index=6");
}

// A standby hiccup. Mid-race the standby device stops polling for about
// 300 ms while the original keeps probing, polling and staging. With no
// receipt for 200 ms the original pauses (`BACKUP_LOST`), softly: when the
// standby polls again its receipt arrives, the pending batch commits and
// the pause clears by itself. The room then commits on, unpaused.
#[test]
fn a_standby_hiccup_pauses_softly_and_the_room_commits_on() {
    const FRAME_MS: u64 = 16;
    let (_, mut live, mut standby, _) = idle_pair();
    commit_tick_watched(&mut live, &mut standby, 1, true);
    for tick in 2..=4 {
        commit_tick_watched(&mut live, &mut standby, tick, false);
    }
    assert_eq!(live.activity(), Activity::Advancing);
    // The hiccup: the next batch is staged; the standby reads nothing.
    let time = migration::BatchTime {
        logical_ms: 5 * 16,
        security_ms: 5 * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let hiccup = Instant::now();
    let mut paused_at = None;
    while hiccup.elapsed() < Duration::from_millis(300) || paused_at.is_none() {
        live.probe().unwrap();
        assert!(live.poll().unwrap().is_empty());
        if let Some(reason) = live.paused() {
            assert_eq!(reason, Error::Invalid(migration::BACKUP_LOST));
            paused_at.get_or_insert(hiccup.elapsed().as_millis());
        }
        assert!(
            hiccup.elapsed() < Duration::from_secs(2),
            "a silent standby never paused the room"
        );
        std::thread::sleep(Duration::from_millis(FRAME_MS));
    }
    assert!(live.failure().is_none(), "a soft pause latched");
    // The standby is back. Nobody intervenes: the batch commits on its own
    // and the pause clears.
    let back = Instant::now();
    let mut committed = false;
    while !committed || live.paused().is_some() || live.frontier_membership().is_err() {
        live.probe().unwrap();
        committed |= live
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
        standby.poll().unwrap();
        assert!(
            back.elapsed() < Duration::from_secs(3),
            "the room never resumed after the hiccup: original link {:?}, standby {:?}, refused {}, index {}",
            standby.original(),
            standby.failure(),
            live.refused_frames(),
            live.primary().receipt().index
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let resumed_after = back.elapsed().as_millis();
    assert_eq!(live.primary().receipt().index, 5);
    for tick in 6..=8 {
        commit_tick_watched(&mut live, &mut standby, tick, false);
        std::thread::sleep(Duration::from_millis(FRAME_MS));
    }
    assert_eq!(live.paused(), None);
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert_eq!(live.primary().receipt().index, 8);
    println!(
        "TWANG STANDBY HICCUP paused_after_ms={} resumed_after_ms={resumed_after} final_index=8",
        paused_at.unwrap()
    );
}

/// A term-0 driver's clocks on the real runner clock, as the app keeps them:
/// game time runs from the committed image's time and security time from a
/// sample 5 s later (the arming freeze), both at runner rate and from one
/// sample per frame. Game time is paced to the commits first
/// (`LivePrimary::pace`), and the hold goes into `shift`, so the game clock
/// stays continuous while security time stays real.
struct PacedClock {
    clock: migration::RunnerClock,
    c0: u64,
    g0: u64,
    s0: u64,
    shift: u64,
    security: u64,
}
impl PacedClock {
    fn new(live: &migration::LivePrimary, clock: migration::RunnerClock) -> Self {
        let g0 = live.primary().receipt().logical_ms;
        Self {
            clock,
            c0: clock.now_ms(),
            g0,
            s0: g0 + 5_000,
            shift: 0,
            security: g0 + 5_000,
        }
    }
    /// The frame's game time, paced, before anything uses it.
    fn frame(&mut self, live: &mut migration::LivePrimary) -> u64 {
        let elapsed = self.clock.now_ms() - self.c0;
        let raw = self.g0 + elapsed - self.shift;
        let game = live.pace(raw);
        self.shift += raw - game;
        self.security = self.s0 + elapsed;
        game
    }
    /// Stage the frame's batch toward `game` when none waits; the first one
    /// starts the match. Panics on any refusal (`what` says when).
    fn stage(
        &self,
        live: &mut migration::LivePrimary,
        game: u64,
        started: &mut bool,
        what: impl std::fmt::Display,
    ) {
        if live.has_pending() {
            return;
        }
        let committed = live.primary().receipt().logical_ms;
        let time = migration::BatchTime::toward(committed, game, self.security);
        let start = !*started;
        match live.stage(time, &[], &Default::default(), |h, _| {
            if start {
                h.start(time.logical_ms).map_err(|_| Error::Closed)?;
            }
            Ok(())
        }) {
            Ok(staged) => *started |= staged,
            Err(e) => panic!(
                "the original latched {e:?} {what}: game {game}, committed {committed}, security {}",
                self.security
            ),
        }
    }
}

// A receipt held past the skew budget. Mid-match on the real runner clock
// (security time is not game time), the standby stops reading the pair link
// for 400 ms right after the original staged a batch, as a Wi-Fi stall does.
// The commit lag passes the 250 ms budget. The original latches nothing: it
// shows the soft behind pause, keeps probing, polling and resending, and its
// clock, paced every frame, holds at the budget (never more than 250 ms past
// the commit) and never jumps. When the receipt arrives the room catches up
// in 50 ms batches, the pause clears by itself and the room commits on.
#[test]
fn a_receipt_held_past_the_skew_budget_soft_pauses_and_the_room_commits_on() {
    const STALL_MS: u64 = 400;
    let (_, mut live, mut standby, clock) = idle_pair();
    let mut time = PacedClock::new(&live, clock);
    let mut started = false;
    let mut stall: Option<Instant> = None;
    let mut stall_over: Option<u64> = None;
    let (mut max_gap, mut longest_frame, mut frame_at) = (0u64, 0u64, clock.now_ms());
    let mut last_committed = live.primary().receipt().logical_ms;
    let mut last_game = last_committed;
    let (mut commits_after, mut behind_seen, mut cleared) = (0u64, false, false);
    let t = Instant::now();
    loop {
        let game = time.frame(&mut live);
        assert!(game >= last_game, "the game clock went back");
        assert!(
            game - last_game <= longest_frame.max(migration::MAX_BATCH_LOGICAL_MS),
            "the game clock jumped {} ms",
            game - last_game
        );
        last_game = game;
        live.probe().unwrap();
        for event in live.poll().unwrap() {
            if let migration::RuntimeEvent::Committed { .. } = event {
                let committed = live.primary().receipt().logical_ms;
                assert!(committed - last_committed <= migration::MAX_BATCH_LOGICAL_MS);
                last_committed = committed;
                commits_after += u64::from(stall_over.is_some());
            }
        }
        time.stage(&mut live, game, &mut started, "around a held receipt");
        assert_eq!(live.failure(), None);
        // The stall: once playing, right after a batch went on the wire.
        if stall.is_none()
            && live.activity() == Activity::Advancing
            && live.primary().receipt().index >= 10
            && live.has_pending()
        {
            stall = Some(Instant::now());
        }
        let stalled = stall_over.is_none()
            && stall.is_some_and(|s| s.elapsed().as_millis() < STALL_MS as u128);
        if !stalled {
            if stall.is_some() && stall_over.is_none() {
                stall_over = Some(live.primary().receipt().logical_ms);
            }
            standby.poll().unwrap();
        }
        max_gap = max_gap.max(game.saturating_sub(live.primary().receipt().logical_ms));
        behind_seen |= live.behind();
        cleared |= stall_over.is_some() && behind_seen && !live.behind();
        // The room commits on: half a second of game time after the stall,
        // ending on a frame that is not behind (on a loaded machine a later
        // commit gap over 100 ms may show the pause again for a moment).
        if cleared
            && !live.behind()
            && stall_over.is_some_and(|at| live.primary().receipt().logical_ms >= at + 500)
        {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "the room stopped committing"
        );
        std::thread::sleep(Duration::from_millis(5));
        let wall = clock.now_ms();
        longest_frame = longest_frame.max(wall - frame_at);
        frame_at = wall;
    }
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert!(behind_seen, "the held receipt never showed the soft pause");
    assert!(!live.behind(), "the soft pause did not clear by itself");
    assert!(
        max_gap <= migration::MAX_GAME_GAP_MS,
        "the game clock ran {max_gap} ms past the commit"
    );
    assert!(
        commits_after >= 10,
        "only {commits_after} commits after the stall"
    );
    println!(
        "TWANG SOFT SKEW stall_ms={STALL_MS} behind_seen={behind_seen} held_ms={} max_gap_ms={max_gap} longest_frame_ms={longest_frame} commits_after={commits_after} security_minus_game_ms={}",
        time.shift,
        time.security - live.primary().receipt().logical_ms,
    );
}

// `stage` declares the game time `pace` held back since the last staged
// batch and uses it up only once a batch is staged. A stage that stages
// nothing keeps it for the next batch: one turned away while a batch waits
// (`Ok(false)`), and one refused before anything ran (a span over 50 ms,
// `Bounds`, not latched). On a driver clock of our own (security time runs
// on, game time is paced): a batch waits for its receipt while the clock
// holds 166 ms, a stage is turned away, the batch commits, the clock holds
// 268 ms more, a stage is refused, and the next batch must declare the
// whole 434 ms. Without either part its game time is more than 250 ms
// behind its security time, which the native skew check latches.
#[test]
fn a_stage_that_stages_nothing_keeps_the_pace_hold_for_the_next_batch() {
    let (_, mut live, mut standby, _) = idle_pair();
    let g0 = live.primary().receipt().logical_ms;
    let s0 = g0 + 5_000;
    // The driver clock at `e` ms: game time paced to the commits (the hold
    // goes into `shift`), security time real.
    let mut shift = 0;
    let mut frame = |live: &mut migration::LivePrimary, e: u64| {
        let raw = g0 + e - shift;
        let game = live.pace(raw);
        shift += raw - game;
        (game, s0 + e)
    };
    let stage = |live: &mut migration::LivePrimary, game: u64, security: u64| {
        let committed = live.primary().receipt().logical_ms;
        let time = migration::BatchTime::toward(committed, game, security);
        live.stage(time, &[], &Default::default(), |_, _| Ok(()))
    };
    let commit = |live: &mut migration::LivePrimary, standby: &mut migration::LiveStandby| {
        let t = Instant::now();
        loop {
            live.probe().unwrap();
            let events = live.poll().unwrap();
            standby.poll().unwrap();
            if events
                .iter()
                .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }))
            {
                return;
            }
            bounded(t);
        }
    };
    let (game, security) = frame(&mut live, 16);
    assert_eq!(stage(&mut live, game, security), Ok(true));
    // The receipt waits; the clock holds at the budget.
    let (game, security) = frame(&mut live, 416);
    assert_eq!(game, g0 + migration::MAX_GAME_GAP_MS);
    assert_eq!(stage(&mut live, game, security), Ok(false), "a batch waits");
    commit(&mut live, &mut standby);
    let (game, security) = frame(&mut live, 700);
    let committed = live.primary().receipt().logical_ms;
    assert_eq!(game, committed + migration::MAX_GAME_GAP_MS);
    assert_eq!(shift, 434);
    let over = migration::BatchTime {
        logical_ms: committed + 2 * migration::MAX_BATCH_LOGICAL_MS,
        security_ms: security,
        held_ms: 0,
    };
    assert_eq!(
        live.stage(over, &[], &Default::default(), |_, _| Ok(())),
        Err(Error::Bounds)
    );
    assert_eq!(live.failure(), None, "a span refusal latches nothing");
    let staged = stage(&mut live, game, security);
    assert_eq!(
        (staged, live.failure()),
        (Ok(true), None),
        "the batch after a stage that staged nothing lost the hold (game {game}, committed {committed}, security {security}, held {shift})"
    );
    commit(&mut live, &mut standby);
    assert!(live.failure().is_none() && standby.failure().is_none());
}

// The ratchet. Each batch carries at most 50 ms of game time and only one is
// in flight, so a commit cycle over 50 ms (here the standby reads the pair
// link every 60 ms, so each receipt waits up to 60 ms) leaves the commits
// behind real time by 10 ms more every cycle. Unpaced on the real runner
// clock, that skew reaches the 250 ms budget within about 1.5 s and latches.
// Paced, the clock holds at the budget and the hold is declared, so the room
// plays on (at about 50/60 of real speed) for good. A 300 ms stall partway
// through stops game time and shows the behind pause; once the 60 ms cycle
// resumes, the game runs on, so the pause clears and stays clear (a frame
// that really sees no commit for 100 ms on a loaded machine may show it
// again: at least 90% of the frames after it cleared), and the room keeps
// committing for over 10 s, never latching.
#[test]
fn a_steady_60_ms_commit_cycle_clears_the_behind_pause() {
    const CYCLE_MS: u128 = 60;
    let (_, mut live, mut standby, clock) = idle_pair();
    let mut time = PacedClock::new(&live, clock);
    let mut started = false;
    let mut steady: Option<Instant> = None;
    let mut stall: Option<Instant> = None;
    let mut resumed: Option<Instant> = None;
    let mut last_standby = Instant::now();
    let (mut behind_seen, mut cleared_at, mut commits) = (false, None::<Instant>, 0u64);
    let (mut frames_after, mut behind_after) = (0u64, 0u64);
    let mut committed_at_steady = 0;
    let t = Instant::now();
    loop {
        let game = time.frame(&mut live);
        live.probe().unwrap();
        for event in live.poll().unwrap() {
            if let migration::RuntimeEvent::Committed { .. } = event {
                commits += u64::from(steady.is_some());
            }
        }
        let when = format!(
            "{} ms into the steady cycle",
            steady.map_or(0, |s| s.elapsed().as_millis())
        );
        time.stage(&mut live, game, &mut started, when);
        assert_eq!(live.failure(), None);
        // The pair link: every frame until the match plays, then a 60 ms
        // cycle, with a 300 ms stall 3 s in.
        if steady.is_none() && live.activity() == Activity::Advancing {
            steady = Some(Instant::now());
            committed_at_steady = live.primary().receipt().logical_ms;
        }
        if stall.is_none() && steady.is_some_and(|s| s.elapsed() >= Duration::from_secs(3)) {
            stall = Some(Instant::now());
        }
        if resumed.is_none() && stall.is_some_and(|s| s.elapsed() >= Duration::from_millis(300)) {
            resumed = Some(Instant::now());
        }
        let stalled = stall.is_some() && resumed.is_none();
        if steady.is_none() || (!stalled && last_standby.elapsed().as_millis() >= CYCLE_MS) {
            standby.poll().unwrap();
            last_standby = Instant::now();
        }
        behind_seen |= live.behind();
        if resumed.is_some() && behind_seen {
            match (live.behind(), cleared_at) {
                (false, None) => cleared_at = Some(Instant::now()),
                (behind, Some(_)) => {
                    frames_after += 1;
                    behind_after += u64::from(behind);
                }
                _ => {}
            }
            assert!(
                cleared_at.is_some()
                    || resumed.is_some_and(|r| r.elapsed() < Duration::from_secs(4)),
                "the behind pause never cleared on a steady {CYCLE_MS} ms cycle"
            );
        }
        if steady.is_some_and(|s| s.elapsed() >= Duration::from_secs(11)) {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(40), "the match never ran");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert!(behind_seen, "the stall never showed the behind pause");
    assert!(cleared_at.is_some(), "the behind pause never cleared");
    assert!(
        behind_after * 10 <= frames_after,
        "the pause showed again in {behind_after} of {frames_after} frames"
    );
    let advanced = live.primary().receipt().logical_ms - committed_at_steady;
    assert!(
        advanced >= 5_000,
        "only {advanced} ms of game time committed in 11 s of the steady cycle"
    );
    println!(
        "TWANG STEADY CYCLE cycle_ms={CYCLE_MS} behind_seen={behind_seen} cleared_after_ms={} game_ms_in_11s={advanced} commits={commits} behind_frames_after={behind_after}/{frames_after} held_ms={} security_minus_game_ms={}",
        cleared_at.unwrap().duration_since(resumed.unwrap()).as_millis(),
        time.shift,
        time.security - live.primary().receipt().logical_ms,
    );
}

// A receipt lost with no refusal at all is still recovered: a batch that
// waits is resent once `RETRY_MIN_GAP_MS` (150 ms) has passed, on time alone,
// before the standby-progress watch's 200 ms. The test reads the original's
// raw pair-link transport and discards the standby's receipt for batch 3 and
// the certificate that follows it (and any probe or Pulse meanwhile), so the
// original refuses nothing. The match runs (`Activity::Advancing`), so only
// a receipt is progress. Checks: (a) no refusal drives the retry; (b) it
// commits within about 200 ms of staging, not before the 150 ms retry; (c)
// the room never pauses within 200 ms of the receipt that last refreshed the
// watch (the 200 ms rule: a round trip slower than that on a loaded machine
// pauses softly by design and is only counted). The watch stamps that
// receipt inside the poll that reads it, before the commit is adopted, so
// the reference is a mark taken just before that poll: no later than the
// watch's own stamp, never the commit's adoption a few ms after it.
#[test]
fn a_lost_receipt_is_retried_on_time_and_commits() {
    let (_, mut live, mut standby, clock) = idle_pair();
    commit_tick_watched(&mut live, &mut standby, 1, true);
    // Tick 2 by hand, to note when its commit was adopted: the last progress
    // before the lost receipt.
    let time = migration::BatchTime {
        logical_ms: 2 * 16,
        security_ms: 2 * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let mut progress_at = None;
    let tick_started = Instant::now();
    while progress_at.is_none() || live.frontier_membership().is_err() {
        live.probe().unwrap();
        let before_poll = clock.now_ms();
        if live
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }))
        {
            progress_at = Some(before_poll);
        }
        standby.poll().unwrap();
        bounded(tick_started);
    }
    let mut progress_at = progress_at.unwrap();
    assert_eq!(live.activity(), Activity::Advancing);
    let time = migration::BatchTime {
        logical_ms: 3 * 16,
        security_ms: 3 * 16,
        held_ms: 0,
    };
    assert!(live
        .stage(time, &[], &Default::default(), |_, _| Ok(()))
        .unwrap());
    let staged_at = clock.now_ms();
    // Push the candidate out, then let the standby install and answer; read
    // the answer raw. Single-chunk control frames are the standby's own
    // probes or Pulses answering earlier probes: discarded too.
    assert!(live.poll().unwrap().is_empty());
    let started = Instant::now();
    let mut receipt_dropped = false;
    let mut certificate: Option<(u64, u32)> = None;
    while !(receipt_dropped && certificate.is_some_and(|(_, left)| left == 0)) {
        standby.poll().unwrap();
        while let Some(event) = live.pair_network_mut().poll() {
            let ClientNetEvent::Reliable(bytes) = event else {
                panic!("unexpected pair-link event");
            };
            let frame = Frame::decode(&bytes).unwrap();
            match (frame.kind, certificate) {
                (PacketKind::Control, _) if frame.count == 1 => {}
                (PacketKind::Receipt, None) => receipt_dropped = true,
                (PacketKind::Control, None) if receipt_dropped => {
                    certificate = Some((frame.transfer, frame.count - 1))
                }
                (PacketKind::Control, Some((transfer, left)))
                    if transfer == frame.transfer && left > 0 =>
                {
                    certificate = Some((transfer, left - 1))
                }
                other => panic!("unexpected frame {:?}", other.0),
            }
        }
        bounded(started);
    }
    assert_eq!(standby.receipt().index, 3);
    assert_eq!(live.primary().receipt().index, 2);
    let refused_before = live.refused_frames();
    let mut committed_at = None;
    // Refusals counted up to the commit: a later duplicate receipt (from a
    // second retry) is refused after it and drives nothing.
    let mut refused_at_commit = refused_before;
    let mut soft_pauses = 0u32;
    while committed_at.is_none() || live.frontier_membership().is_err() {
        live.probe().unwrap();
        let before_poll = clock.now_ms();
        if live
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }))
        {
            committed_at = Some(clock.now_ms());
            progress_at = before_poll;
            refused_at_commit = live.refused_frames();
        }
        // (c) The 200 ms rule, from the receipt that last refreshed the
        // watch (read in the poll after `progress_at`).
        if live.paused().is_some() {
            let since = clock.now_ms() - progress_at;
            assert!(
                since >= 200,
                "the lost receipt paused the room {since} ms after the receipt that last refreshed the watch"
            );
            soft_pauses += 1;
        }
        standby.poll().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the lost receipt was never retried"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let waited = committed_at.unwrap() - staged_at;
    // (a)
    let no_refusal = refused_at_commit == refused_before;
    assert!(no_refusal, "a refusal drove the retry");
    // (b)
    assert!(
        waited >= 150,
        "committed {waited} ms after staging, before the retry"
    );
    // About 200 ms: the retry at 150 ms plus a round trip, with load slack.
    assert!(waited < 300, "committed only {waited} ms after staging");
    assert!(live.failure().is_none() && standby.failure().is_none());
    assert_eq!(live.primary().receipt().index, 3);
    assert_eq!(live.frontier_membership().unwrap().receipt.index, 3);
    commit_tick_watched(&mut live, &mut standby, 4, false);
    println!("TWANG LOST RECEIPT retried_on_time=true committed_after_ms={waited} soft_pauses_past_200ms={soft_pauses} refusals={} final_index=4", live.refused_frames());
}

// The 200 ms watch runs on real time: the standby samples its own runner
// clock, and no caller time reaches it. The original goes silent right after
// its last candidate (it is never polled again and its transport stays up, so
// this is not `Left`); the standby reads nothing more either. While less than
// 200 ms of real time has passed since that candidate's install, the watch is
// unexpired and promotion is refused with the standby handed back. After it,
// the standby promotes, at least 200 ms after the last progress.
#[test]
fn standby_watch_expires_on_real_time_after_the_original_goes_silent() {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let stage = |live: &mut migration::LivePrimary, tick: u64| {
        assert!(live
            .stage(
                migration::BatchTime {
                    logical_ms: tick * 16,
                    security_ms: tick * 16,
                    held_ms: 0,
                },
                &[],
                &Default::default(),
                |h, _| {
                    if tick == 1 {
                        h.start(16).map_err(|_| Error::Closed)?;
                    }
                    Ok(())
                },
            )
            .unwrap());
    };
    for tick in 1..=2 {
        stage(&mut live, tick);
        let tick_started = Instant::now();
        let mut committed = false;
        loop {
            committed |= live
                .poll()
                .unwrap()
                .iter()
                .any(|e| matches!(e, migration::RuntimeEvent::Committed { .. }));
            standby.poll().unwrap();
            // The certificate trails its receipt; wait for it too.
            if committed && live.frontier_membership().is_ok() {
                break;
            }
            bounded(tick_started);
        }
    }
    // The last progress: candidate 3, installed inside one standby poll. The
    // marks taken before that poll are no later than the watch's progress
    // sample; the mark taken after it is no earlier.
    stage(&mut live, 3);
    let wait = Instant::now();
    let (mark, mark_ms, mark_after) = loop {
        live.poll().unwrap();
        let (mark, mark_ms) = (Instant::now(), clock.now_ms());
        let installed = standby.poll().unwrap();
        if let Some(receipt) = installed.last() {
            assert_eq!(receipt.index, 3);
            break (mark, mark_ms, Instant::now());
        }
        bounded(wait);
    };
    // From here the original is silent and nothing polls either runner.
    assert_eq!(standby.original(), migration::OriginalLink::Live);
    let mut refusals = 0u32;
    let mut unexpired = 0u32;
    let mut latest_unexpired = Duration::ZERO;
    let mut standby = Some(standby);
    let promoted = loop {
        let mut s = standby.take().unwrap();
        // An expired watch means at least 200 ms since progress, so at least
        // that long since `mark` (read after the call). An unexpired one
        // means under 201 ms (whole-ms watch) since `mark_after` (read before).
        let before = mark_after.elapsed();
        let expired = s.expired().unwrap();
        let after = mark.elapsed();
        if expired {
            // The watch counts whole runner ms, so real time can be up to 1 ms
            // short; the runner-clock gap is asserted exactly at promotion.
            assert!(
                after >= Duration::from_millis(199),
                "watch expired {after:?} after progress"
            );
        } else {
            assert!(
                before < Duration::from_millis(201),
                "watch still unexpired {before:?} after progress"
            );
            unexpired += 1;
            latest_unexpired = latest_unexpired.max(before);
        }
        let before = mark_after.elapsed();
        match s.promote() {
            Ok(promoted) => {
                let after = mark.elapsed();
                assert!(
                    after >= Duration::from_millis(199),
                    "promoted {after:?} after progress"
                );
                break promoted;
            }
            Err(migration::PromoteRefused {
                error: Error::Stale,
                standby: Some(back),
            }) => {
                assert!(
                    before < Duration::from_millis(201),
                    "promotion refused {before:?} after progress"
                );
                refusals += 1;
                standby = Some(*back);
            }
            Err(refused) => panic!("promotion refused: {refused:?}"),
        }
        assert!(
            mark.elapsed() < Duration::from_secs(2),
            "the watch never expired"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let promoted_after = mark.elapsed();
    let promoted_after_ms = promoted.promoted_at_ms() - mark_ms;
    assert!(
        promoted_after_ms >= 200,
        "promoted {promoted_after_ms} runner ms after progress"
    );
    assert!(refusals >= 1, "promotion was never refused before expiry");
    assert!(unexpired >= 1, "the watch was never seen unexpired");
    assert_eq!(promoted.recovery.promotion().final_receipt.index, 3);
    println!(
        "TWANG REAL-TIME WATCH refusals={refusals} unexpired_checks={unexpired} latest_unexpired_ms={} promoted_after_ms={} promoted_after_runner_ms={promoted_after_ms} final_index=3",
        latest_unexpired.as_millis(),
        promoted_after.as_millis()
    );
}

// ─── Actual QUIC player routes in an armed room ──────────────────────────────

/// The routes' admission: the lobby's own check, plus keys the test revokes
/// mid-match (an approval withdrawn or expired after the route attached).
#[derive(Clone)]
struct Revocable {
    revoked: Arc<Mutex<BTreeSet<[u8; 32]>>>,
    check: PersonaCheck,
}
impl Revocable {
    fn new(inner: PersonaCheck) -> Self {
        let revoked: Arc<Mutex<BTreeSet<[u8; 32]>>> = Default::default();
        let shared = revoked.clone();
        let check = PersonaCheck::new(move |p| {
            if shared.lock().unwrap().contains(&p.pubkey) {
                return Err("revoked".into());
            }
            inner.check(Some(p))
        });
        Self { revoked, check }
    }
    fn revoke(&self, key: [u8; 32]) {
        self.revoked.lock().unwrap().insert(key);
    }
}

/// One remote human: its retained lobby `ClientSession` on its own actual
/// `QuicClient` player route with a real `PlayerEndpoint`.
struct Human {
    player: u64,
    slot: u8,
    key: [u8; 32],
    client: ClientSession,
    route: migration::ClientPlayerRoute,
    /// Plays the human's field once the match runs (catch, throw, concede).
    hands: twang_session::BotPlayer,
    /// Every reliable intent journaled since its route opened.
    journaled: Vec<(u64, Vec<u8>)>,
    /// Physical wires this human sent which carried journaled intents.
    intent_wires: Vec<Vec<u8>>,
    /// Wires sent by the latest local step.
    last_step_wires: usize,
    /// Lossy views (snapshots) this human queued on its route.
    views_sent: usize,
}
/// The original phone host's own player: its retained lobby client on the
/// in-process self route (Fray's real player path on the original's sender).
struct OwnHost {
    player: u64,
    client: ClientSession,
    route: migration::HostSelfRoute,
    hands: twang_session::BotPlayer,
    /// Every reliable intent journaled since the route opened.
    journaled: Vec<(u64, Vec<u8>)>,
    /// Committed reliable outputs published to it.
    published: u64,
    /// Reliable outputs applied, and duplicates skipped, by its endpoint.
    applied: u64,
    duplicates: u64,
    views_sent: usize,
}
/// Unadmitted peers tried one at a time before the humans rejoin.
struct AdmissionProbe {
    attempts: usize,
    handshake_refusals: Vec<String>,
    attach_refused: Vec<&'static str>,
    ordinary_joined: bool,
    outsider_joined: bool,
    admission_refused_before_framing: bool,
}
/// The armed original, its owned standby and both humans' routes.
struct ArmedRoom {
    root: Root,
    /// The device clock both runners sample; `now()` reads it.
    clock: migration::RunnerClock,
    live: migration::LivePrimary,
    standby: migration::LiveStandby,
    network: Arc<Mutex<QuicHost>>,
    admission: Revocable,
    routes: Vec<migration::HostPlayerRoute>,
    humans: Vec<Human>,
    /// The host's own player, when the room runs it.
    own: Option<OwnHost>,
    /// Game time added by simulated frame hitches.
    hitch: u64,
    /// Committed batches (receipt index); more than `commits` once a hitch
    /// was caught up in back-to-back batches.
    batches: u64,
    /// Extra batches staged to catch up hitches, and the largest span.
    catch_up_batches: u64,
    max_span: u64,
    /// The first batch of the current tick: outputs of earlier ticks must
    /// be acknowledged and pruned (back-to-back catch-up batches in one tick
    /// leave the humans no frame to apply in between).
    tick_first: u64,
    /// Every committed reliable output a live route accepted for each human.
    published: std::collections::BTreeMap<u64, Vec<CertifiedOutput>>,
    /// The latest commit's outputs (every recipient).
    last_outputs: Vec<CertifiedOutput>,
    /// The wires each route published at the latest commit.
    last_wires: Vec<Vec<Vec<u8>>>,
    /// Every wire each route released.
    output_wires: Vec<Vec<Vec<u8>>>,
    /// Lossy views of each player the adopted batches used.
    views_selected: std::collections::BTreeMap<u64, usize>,
    /// Committed snapshot relays, by the field owner they carry.
    relayed_snapshots: std::collections::BTreeMap<u8, usize>,
    /// A route's host clock held still (a stalled poll loop), else real time.
    host_frozen: Vec<Option<u64>>,
    /// A human's network clock held still, else real time.
    client_frozen: Vec<Option<u64>>,
    /// A human whose device stalled: it runs no frame and applies nothing.
    idle: Vec<bool>,
    /// Frames loss detection froze, per human (false freezes while healthy).
    frozen_frames: Vec<usize>,
    /// How far the humans' device clocks run past the game time: a human's
    /// client time is `game() + lead` (0 unless a test holds the host's game
    /// clock while the devices run on).
    lead: u64,
    /// Per human, the client time of its latest frame that ran a client
    /// transaction (an unfrozen step, or a received output).
    ran: Vec<Option<u64>>,
    /// Per human, the host time its latest unfrozen step ran at, as that
    /// step recorded it (`None` while unsynced).
    stepped_host: Vec<Option<u64>>,
    /// Connections each human opened to rejoin (more than one: retried).
    join_attempts: Vec<u32>,
    commits: u64,
    native_equal: bool,
    outbox_pruned: bool,
    max_outbox: usize,
    /// Listener connections with no player route: joined, and left.
    stray_joins: Vec<PeerKey>,
    stray_left: Vec<PeerKey>,
    /// Every member a commit retired, in order.
    departed: Vec<u64>,
    /// Revisions of the certificates installed on the pinned listener.
    routed: Vec<u64>,
    /// The host kicks this seat in the next batch staged.
    kick: Option<u8>,
    /// Device-clock time the standby's last install was polled (its watch
    /// runs from that install).
    installed_wall: Option<u64>,
}
impl ArmedRoom {
    fn now(&self) -> u64 {
        self.clock.now_ms()
    }
    /// Poll the standby; each install it reports is the standby device's own
    /// seat's committed progress (`humans[0]`, built on the standby's shared
    /// sender, while the room holds it), seen at that seat's client time.
    fn poll_standby(&mut self) {
        let game = self.client_time();
        for receipt in self.standby.poll().unwrap() {
            self.installed_wall = Some(self.clock.now_ms());
            if let Some(own) = self.humans.first_mut() {
                own.route.note_standby_install(&receipt, game).unwrap();
            }
        }
    }
    fn host_now(&self, i: usize) -> u64 {
        self.host_frozen[i].unwrap_or_else(|| self.now())
    }
    fn client_now(&self, i: usize) -> u64 {
        self.client_frozen[i].unwrap_or_else(|| self.now())
    }
    fn game(&self) -> u64 {
        self.commits * 16 + self.hitch
    }
    /// The humans' client time: the game time plus [`Self::lead`].
    fn client_time(&self) -> u64 {
        self.game() + self.lead
    }
    fn mark(&self, player: u64) -> Watermark {
        self.live
            .primary()
            .receipt()
            .watermarks
            .iter()
            .find(|m| m.player == player)
            .unwrap()
            .clone()
    }
    fn human_outbox(&self) -> usize {
        self.live
            .primary()
            .outbox()
            .filter(|r| {
                r.output.delivery == Delivery::Reliable
                    && (self.humans.iter().any(|h| h.player == r.output.recipient)
                        || self
                            .own
                            .as_ref()
                            .is_some_and(|o| o.player == r.output.recipient))
            })
            .count()
    }
    fn pending(&self) -> Vec<Vec<u64>> {
        self.routes
            .iter()
            .map(|r| r.queue().pending().map(|(n, _)| n).collect())
            .collect()
    }
    /// What the app does every frame: move each queued host event into its
    /// route, offer every route's held ingress again and flush its held
    /// outputs. Returns the frames moved per route and each refusal (which
    /// latched only that route).
    /// A membership change reaches the pinned listener and every route; an
    /// unchanged revision is skipped.
    fn route_certificate(&mut self, certificate: &MembershipCertificate) {
        let network = self.network.clone();
        let network = network.lock().unwrap();
        if self.live.route_membership(&network, certificate).unwrap() {
            self.routed.push(certificate.revision);
            for route in &mut self.routes {
                let _ = route.update_membership(certificate);
            }
        }
    }
    /// A healthy driver probes the standby every frame, in every phase and
    /// whether or not a batch waits: in the lobby (`Activity::Idle`) each
    /// answering Pulse is standby progress, and Fray defers its verdict after
    /// the original's own stall only if a probe went out just before it.
    /// `pump` calls it, so every wait on the players' network does. While a
    /// batch waits, `commit_at` polls (and reads the commit); this only
    /// probes. Skipped once the original stopped.
    fn keep_watch(&mut self) {
        if self.live.failure().is_some()
            || self.live.primary().is_closed()
            || self.standby.failure().is_some()
        {
            return;
        }
        self.live.probe().unwrap();
        if self.live.has_pending() {
            return;
        }
        for event in self.live.poll().unwrap() {
            match event {
                migration::RuntimeEvent::Membership(certificate) => {
                    self.route_certificate(&certificate)
                }
                _ => panic!("a commit or promotion between batches"),
            }
        }
        self.poll_standby();
    }
    fn pump(&mut self) -> (Vec<usize>, Vec<(usize, Error)>) {
        self.keep_watch();
        let mut moved = vec![0; self.routes.len()];
        let mut errors = Vec::new();
        let network = self.network.clone();
        let mut network = network.lock().unwrap();
        while let Some(event) = network.poll() {
            match event {
                HostNetEvent::Reliable { peer, bytes } => {
                    let i = self
                        .routes
                        .iter()
                        .position(|r| r.peer() == peer)
                        .expect("frame from a peer without a player route");
                    moved[i] += 1;
                    if self.routes[i].failure().is_some() {
                        continue;
                    }
                    let now = self.host_now(i);
                    if let Err(error) =
                        self.routes[i].receive(&network, &bytes, now, self.live.primary())
                    {
                        errors.push((i, error));
                    }
                }
                // The link is gone. The drop retires no one: the route reads
                // what the link delivered into its queue and parks, and the
                // player stays a member with its native seat.
                HostNetEvent::Left { peer } => {
                    match self.routes.iter().position(|r| r.peer() == peer) {
                        Some(i) => {
                            let now = self.host_now(i);
                            self.routes[i].link_dropped(now, &mut self.live);
                        }
                        None => self.stray_left.push(peer),
                    }
                }
                HostNetEvent::Joined { peer, .. } => self.stray_joins.push(peer),
                other => panic!("unexpected host event {other:?}"),
            }
        }
        for i in 0..self.routes.len() {
            if self.routes[i].failure().is_none() {
                let now = self.host_now(i);
                match self.routes[i].poll(&network, now, self.live.primary()) {
                    // A dropped link's route latches `Closed` once drained.
                    Ok(_) if self.routes[i].drained() => {}
                    Ok(_) => match self.routes[i].flush(&mut network, now) {
                        Ok(wires) => self.output_wires[i].extend(wires),
                        Err(error) => errors.push((i, error)),
                    },
                    Err(error) => errors.push((i, error)),
                }
            }
        }
        (moved, errors)
    }
    fn live_route(&self, i: usize) -> bool {
        self.routes[i].failure().is_none() && !self.idle[i]
    }
    /// Each human runs one local frame: `ready` taps, and its hands play
    /// the field. Generated reliable intents are journaled, then sent.
    fn step_humans(&mut self, ready: Option<bool>) {
        let game = self.client_time();
        for i in 0..self.humans.len() {
            if self.idle[i] {
                continue;
            }
            let now = self.client_now(i);
            let h = &mut self.humans[i];
            let hands = &mut h.hands;
            let step = h
                .route
                .step(&mut h.client, game, now, |c| {
                    if let Some(ready) = ready {
                        c.set_ready(ready);
                    }
                    hands.drive(c, game);
                    Ok(())
                })
                .unwrap();
            self.frozen_frames[i] += step.frozen as usize;
            if !step.frozen {
                self.ran[i] = Some(game);
                let clock = h.client.clock();
                self.stepped_host[i] = clock.offset_ms().map(|_| clock.host_now(game));
            }
            h.views_sent += step.batch.lossy.len();
            h.last_step_wires = step.sent.len();
            if !step.batch.reliable.is_empty() {
                h.intent_wires.extend(step.sent);
            }
            h.journaled.extend(step.batch.reliable);
        }
        let now = self.now();
        // The original's own player runs on the game clock itself.
        let game = self.game();
        if let Some(o) = self.own.as_mut() {
            let hands = &mut o.hands;
            let step = o
                .route
                .step(&mut o.client, self.live.primary(), game, now, |c| {
                    if let Some(ready) = ready {
                        c.set_ready(ready);
                    }
                    hands.drive(c, game);
                    Ok(())
                })
                .unwrap();
            o.views_sent += step.batch.lossy.len();
            o.journaled.extend(step.batch.reliable);
        }
    }
    /// The host's own player: frame held outputs, apply them once and hand
    /// its controls (intents, views, ACKs) to its queue.
    fn poll_own(&mut self) {
        let game = self.game();
        let now = self.now();
        if let Some(o) = self.own.as_mut() {
            let polled = o.route.poll(&mut o.client, self.live.primary(), game, now);
            assert!(polled.error.is_none(), "own route: {:?}", polled.error);
            for received in polled.received {
                if let Some(PlayerEvent::Output {
                        delivery: Delivery::Reliable,
                        applied,
                        ..
                    }) = received.event {
                    if applied {
                        o.applied += 1;
                    } else {
                        o.duplicates += 1;
                    }
                }
                o.journaled.extend(received.reliable);
            }
        }
    }
    /// Wait for every journaled intent (required) and Applied ACK (soft: a
    /// missing ACK must fail the pruning assertion, not a deadline).
    fn await_intents(&mut self) {
        let waiting = Instant::now();
        loop {
            let (_, errors) = self.pump();
            assert!(errors.is_empty(), "admitted route refused: {errors:?}");
            let mut intents_in = true;
            let mut acks_in = true;
            for (i, h) in self.humans.iter().enumerate() {
                if !self.live_route(i) {
                    continue;
                }
                let (delivery, intents) = h.route.endpoint().journals();
                let queued = self.routes[i]
                    .queue()
                    .pending()
                    .last()
                    .map_or(0, |(n, _)| n);
                intents_in &= self.mark(h.player).input.max(queued) >= intents.tail();
                acks_in &= self.routes[i].queue().output_ack() >= delivery.applied();
            }
            self.poll_own();
            if let Some(o) = &self.own {
                let (delivery, intents) = o.route.endpoint().journals();
                let queued = o.route.queue().pending().last().map_or(0, |(n, _)| n);
                intents_in &= self.mark(o.player).input.max(queued) >= intents.tail();
                acks_in &= o.route.queue().output_ack() >= delivery.applied();
            }
            if intents_in && (acks_in || waiting.elapsed() > Duration::from_secs(2)) {
                break;
            }
            bounded(waiting);
        }
    }
    /// The original stages the routes' queued inputs and the standby
    /// installs. Returns the adopted commit's outputs, not yet published.
    fn commit(&mut self, start: bool) -> Vec<CertifiedOutput> {
        let game = self.game();
        self.tick_first = self.batches + 1;
        self.commit_at(
            migration::BatchTime {
                logical_ms: game,
                security_ms: game,
                held_ms: 0,
            },
            start,
        )
    }
    /// As [`Self::commit`] for one batch at `time`.
    fn commit_at(&mut self, time: migration::BatchTime, start: bool) -> Vec<CertifiedOutput> {
        use twang_session::proto::{decode, ToClient};
        self.batches += 1;
        let index = self.batches;
        let game = time.logical_ms;
        self.max_span = self
            .max_span
            .max(game - self.live.primary().receipt().logical_ms);
        let acks: Vec<u64> = self.routes.iter().map(|r| r.queue().output_ack()).collect();
        let own_ack = self.own.as_ref().map(|o| o.route.queue().output_ack());
        let kick = self.kick.take();
        {
            let mut queues: Vec<&PlayerQueue> = self.routes.iter().map(|r| r.queue()).collect();
            if let Some(o) = &self.own {
                queues.push(o.route.queue());
            }
            assert!(self
                .live
                .stage(time, &queues, &Default::default(), |h, _| {
                    if let Some(slot) = kick {
                        h.kick(slot);
                    }
                    if start {
                        h.start(game).map_err(|_| Error::Closed)?;
                    }
                    Ok(())
                },)
                .unwrap());
        }
        let waiting = Instant::now();
        let mut adopted = None;
        while adopted.is_none() {
            self.live.probe().unwrap();
            for event in self.live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Committed {
                        outputs,
                        controls: _,
                        selected_views,
                    } => {
                        assert_eq!(
                            self.live.primary().receipt().index,
                            index,
                            "outputs released before commit {index} was adopted"
                        );
                        self.departed.extend_from_slice(self.live.departed());
                        for route in &mut self.routes {
                            // A retired member's queue is closed.
                            match route.refresh(self.live.primary()) {
                                Ok(()) => {}
                                Err(Error::Closed) if self.departed.contains(&route.player()) => {}
                                Err(error) => panic!("route refresh: {error:?}"),
                            }
                            route.discard_views(&selected_views);
                        }
                        if let Some(o) = self.own.as_mut() {
                            o.route.refresh(self.live.primary()).unwrap();
                            o.route.discard_views(&selected_views);
                        }
                        for (player, _) in &selected_views {
                            *self.views_selected.entry(*player).or_default() += 1;
                        }
                        for record in &outputs {
                            if record.output.delivery != Delivery::Lossy {
                                continue;
                            }
                            if let Ok(ToClient::Snapshot(snap)) =
                                decode::<ToClient>(&record.output.bytes)
                            {
                                *self.relayed_snapshots.entry(snap.owner).or_default() += 1;
                            }
                        }
                        adopted = Some(outputs);
                    }
                    migration::RuntimeEvent::Promoted(_) => panic!("unexpected promotion"),
                    migration::RuntimeEvent::Membership(certificate) => {
                        self.route_certificate(&certificate)
                    }
                }
            }
            self.poll_standby();
            if adopted.is_none() {
                bounded(waiting);
            }
        }
        assert_eq!(self.live.primary().receipt().index, index);
        self.native_equal &= self.live.primary().committed_image() == self.standby.image();
        assert!(self.native_equal, "standby image differs at commit {index}");
        for (i, h) in self.humans.iter().enumerate() {
            // A retired member's watermark keeps its last committed ACK.
            if !self.mark(h.player).retired {
                assert_eq!(self.mark(h.player).output_ack, acks[i]);
            }
        }
        if let (Some(o), Some(ack)) = (&self.own, own_ack) {
            assert_eq!(self.mark(o.player).output_ack, ack);
        }
        let own_player = self.own.as_ref().map(|o| o.player);
        let stale = self
            .live
            .primary()
            .outbox()
            .filter(|r| {
                r.output.delivery == Delivery::Reliable
                    && r.receipt.index < self.tick_first.min(index)
                    && (self.routes.iter().enumerate().any(|(i, route)| {
                        route.player() == r.output.recipient
                            && route.failure().is_none()
                            && !self.idle[i]
                    }) || own_player == Some(r.output.recipient))
            })
            .count();
        self.outbox_pruned &= stale == 0;
        assert_eq!(
            stale, 0,
            "Applied ACKs did not prune the outbox: {stale} acknowledged human outputs retained after commit {index}"
        );
        self.max_outbox = self.max_outbox.max(self.human_outbox());
        let outputs = adopted.unwrap();
        self.last_outputs = outputs.clone();
        outputs
    }
    /// Only now, after adoption, does each route publish the commit.
    fn publish(&mut self, outputs: &[CertifiedOutput]) -> Vec<Result<Vec<Vec<u8>>>> {
        let network = self.network.clone();
        let mut network = network.lock().unwrap();
        let mut results = Vec::new();
        for i in 0..self.routes.len() {
            let now = self.host_now(i);
            let sent = self.routes[i].publish(&mut network, self.live.primary(), outputs, now);
            self.last_wires[i] = sent.clone().unwrap_or_default();
            if let Ok(wires) = &sent {
                self.output_wires[i].extend(wires.iter().cloned());
                let player = self.routes[i].player();
                self.published.entry(player).or_default().extend(
                    outputs
                        .iter()
                        .filter(|r| {
                            r.output.recipient == player && r.output.delivery == Delivery::Reliable
                        })
                        .cloned(),
                );
            }
            results.push(sent);
        }
        let now = self.now();
        if let Some(o) = self.own.as_mut() {
            o.route
                .publish(self.live.primary(), outputs, now)
                .expect("own route publish refused (only adopted-commit outputs may leave)");
            o.published += outputs
                .iter()
                .filter(|r| {
                    r.output.recipient == o.player && r.output.delivery == Delivery::Reliable
                })
                .count() as u64;
        }
        results
    }
    fn applied_all(&self) -> bool {
        self.humans.iter().enumerate().all(|(i, h)| {
            !self.live_route(i)
                || h.route.endpoint().journals().0.applied()
                    == self.published.get(&h.player).map_or(0, Vec::len) as u64
        }) && self
            .own
            .as_ref()
            .is_none_or(|o| o.route.endpoint().journals().0.applied() == o.published)
    }
    /// Each human applies its published outputs through its endpoint.
    fn apply_outputs(&mut self) {
        let game = self.client_time();
        let waiting = Instant::now();
        loop {
            let (_, errors) = self.pump();
            assert!(errors.is_empty(), "admitted route refused: {errors:?}");
            for i in 0..self.humans.len() {
                if self.idle[i] {
                    continue;
                }
                let now = self.client_now(i);
                let h = &mut self.humans[i];
                let polled = h.route.poll(&mut h.client, game, now);
                assert!(polled.error.is_none(), "client route: {:?}", polled.error);
                for received in polled.received {
                    if matches!(received.event, Some(PlayerEvent::Output { .. })) {
                        self.ran[i] = Some(game);
                    }
                    if !received.reliable.is_empty() {
                        h.intent_wires.extend(received.sent);
                    }
                    h.journaled.extend(received.reliable);
                }
            }
            self.poll_own();
            if self.applied_all() {
                break;
            }
            bounded(waiting);
        }
        for h in &self.humans {
            assert!(h.route.failure().is_none());
        }
        if let Some(o) = &self.own {
            assert!(o.route.failure().is_none());
        }
    }
    /// Commit up to the tick's game time. After a hitch the original is
    /// behind: it catches up in back-to-back batches of at most
    /// `MAX_BATCH_LOGICAL_MS` (`BatchTime::toward`) with the actual security
    /// time, each committed and published before the next is staged; `start`
    /// runs in the last one, at the tick's time.
    fn finish_tick(&mut self, start: bool) {
        self.await_intents();
        let target = self.game();
        self.tick_first = self.batches + 1;
        loop {
            let committed = self.live.primary().receipt().logical_ms;
            let time = migration::BatchTime::toward(committed, target, target);
            let last = time.logical_ms == target;
            let outputs = self.commit_at(time, start && last);
            for (i, sent) in self.publish(&outputs).into_iter().enumerate() {
                if self.routes[i].failure().is_some() {
                    // A latched route sends nothing at all.
                    assert_eq!(sent, Err(Error::Closed));
                } else {
                    assert!(
                        sent.is_ok(),
                        "route publish refused (only adopted-commit outputs may leave): {sent:?}"
                    );
                }
            }
            if last {
                break;
            }
            self.catch_up_batches += 1;
        }
        self.apply_outputs();
    }
    /// One armed commit: humans journal and send, the original stages their
    /// queued inputs, the standby installs, and only then does each route
    /// publish that commit's certified outputs, which the humans apply.
    fn tick(&mut self, ready: Option<bool>, start: bool) {
        self.commits += 1;
        self.step_humans(ready);
        self.finish_tick(start);
    }
}

/// Wait until a QUIC client either joins the host (returning its peer) or
/// fails, polling only the host and that client.
/// Keep the armed pair link healthy while a test waits between commits,
/// as a driver's per-frame probe does: the original probes and reads, the
/// standby answers. With both sides `Activity::Idle` (the lobby), each Pulse
/// is standby progress, so the original's watch stays `Live` (otherwise it
/// pauses softly with `BACKUP_LOST` after 200 ms). No batch is staged here,
/// so no commit may arrive.
fn keep_pair(live: &mut migration::LivePrimary, standby: &mut migration::LiveStandby) {
    live.probe().unwrap();
    assert!(live.poll().unwrap().is_empty());
    assert!(standby.poll().unwrap().is_empty());
}
fn join_one(
    network: &Arc<Mutex<QuicHost>>,
    client: &mut QuicClient,
    mut tick: impl FnMut(),
) -> std::result::Result<PeerKey, String> {
    let waiting = Instant::now();
    loop {
        tick();
        if let Some(event) = network.lock().unwrap().poll() {
            match event {
                HostNetEvent::Joined { peer, .. } => return Ok(peer),
                other => panic!("unexpected host event {other:?}"),
            }
        }
        while let Some(event) = client.poll() {
            if let ClientNetEvent::Failed(why) | ClientNetEvent::Disconnected { reason: why, .. } =
                event
            {
                return Err(why.to_string());
            }
        }
        bounded(waiting);
    }
}

/// Arm a fresh lobby, detach its ordinary remote links, pin player routes,
/// (with `probe`) try unadmitted peers one at a time, then rejoin both humans
/// on actual player routes and attach their host routes.
fn open_armed_room(probe: bool) -> (ArmedRoom, Option<AdmissionProbe>) {
    let (room, report, _) = open_armed_room_with::<2>(probe);
    (room, report)
}
/// As [`open_armed_room`] with `N` remote humans; also returns the network
/// config and every human's identity (index 0 is the standby device).
fn open_armed_room_with<const N: usize>(
    probe: bool,
) -> (
    ArmedRoom,
    Option<AdmissionProbe>,
    (NetConfig, [Identity; N], Descriptor),
) {
    open_armed_room_own::<N>(probe, false)
}
/// As [`open_armed_room_with`]; with `own_host` the original phone host's own
/// player also plays, on its in-process self route.
fn open_armed_room_own<const N: usize>(
    probe: bool,
    own_host: bool,
) -> (
    ArmedRoom,
    Option<AdmissionProbe>,
    (NetConfig, [Identity; N], Descriptor),
) {
    let mut lobby = Lobby::<N>::build();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = descriptor.root.clone();
    let admission = Revocable::new(lobby.admission.clone());
    let armed = source.armed.clone();
    // The armed (index 0) certificate the humans' client endpoints are opened
    // with. Delivering certificates to clients is a later slice; the
    // original's side takes its own from `live` below.
    let client_membership = receiver
        .sequencer
        .membership_certificate(lobby.identities[0].keys())
        .unwrap();
    let initial = state_hash(receiver.sequencer.image()).unwrap();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    // Both sides derive their activity from the committed game: `Idle` in
    // the lobby, where the harness's per-frame probes (`keep_pair` through
    // this setup, then `ArmedRoom::keep_watch`) keep the original's watch
    // fresh between commits. In a match (`Advancing`) only commits count;
    // this harness can wait longer than 200 ms for intents and
    // acknowledgements between two commits, and the original then pauses
    // softly (`LivePrimary::paused`) and resumes with the next commit.
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let network = lobby.network.0.clone();

    // 1. The arming runner detaches both ordinary remote links. Their queued
    // ordinary frames never reach the armed runtime.
    for peer in lobby.peers {
        network.lock().unwrap().disconnect(peer);
    }
    let waiting = Instant::now();
    let mut left = BTreeSet::new();
    let mut gone = [false; N];
    while left.len() < N || gone.contains(&false) {
        keep_pair(&mut live, &mut standby);
        while let Some(event) = network.lock().unwrap().poll() {
            match event {
                HostNetEvent::Left { peer } => {
                    left.insert(peer);
                }
                HostNetEvent::Reliable { peer, .. } | HostNetEvent::Lossy { peer, .. }
                    if lobby.peers.contains(&peer) => {}
                other => panic!("unexpected host event {other:?}"),
            }
        }
        for (i, link) in lobby.links.iter().enumerate() {
            while let Some(event) = link.0.lock().unwrap().poll() {
                gone[i] |= matches!(event, ClientNetEvent::Disconnected { .. });
            }
        }
        bounded(waiting);
    }
    assert_eq!(left, lobby.peers.into_iter().collect());
    let (addr, token) = {
        let n = network.lock().unwrap();
        let h = n.handle().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
            h.lan_token(),
        )
    };
    network
        .lock()
        .unwrap()
        .pin_player_routes(&descriptor, live.frontier_membership().unwrap().clone())
        .unwrap();

    // 2. Unadmitted peers never yield a route or a queue: an ordinary join
    // after pinning, a non-member, a member key whose persona approval has
    // expired, and the original host's own key (duplicate host). They are
    // tried one at a time, so each one that Fray's handshake admits reaches
    // the Twang route's own refusal.
    let mut report = None;
    if probe {
        let strangers = [approved(), approved()];
        let expired = signed_until(&lobby.identities[1], unix_now() - 60);
        let attempts: [(&'static str, &Identity, bool); 4] = [
            ("ordinary_after_pin", &strangers[0], false),
            ("non_member", &strangers[1], true),
            ("expired_member", &expired, true),
            ("host_key", &lobby.original, true),
        ];
        let mut handshake_refusals = Vec::new();
        let mut attach_refused = Vec::new();
        let mut joined_keys = BTreeSet::new();
        for (name, id, player_route) in attempts {
            let mut client = if player_route {
                twang_session::net::join_player_route(&lobby.cfg, id, addr, &token, &descriptor)
                    .unwrap()
            } else {
                QuicClient::new(decented_net::join_addr(&lobby.cfg, id, addr, &token))
            };
            match join_one(&network, &mut client, || keep_pair(&mut live, &mut standby)) {
                Err(why) => handshake_refusals.push(format!("{name}: {why}")),
                Ok(peer) => {
                    joined_keys.insert(id.pubkey().to_bytes());
                    let attached = migration::HostPlayerRoute::attach(
                        &mut live,
                        &network.lock().unwrap(),
                        peer,
                        &admission.check,
                    );
                    assert_eq!(attached.err(), Some(Error::Unauthorized), "{name}");
                    attach_refused.push(name);
                    network.lock().unwrap().disconnect(peer);
                    let waiting = Instant::now();
                    'left: loop {
                        keep_pair(&mut live, &mut standby);
                        while let Some(event) = network.lock().unwrap().poll() {
                            match event {
                                HostNetEvent::Left { peer: p } if p == peer => break 'left,
                                HostNetEvent::Reliable { peer: p, .. } if p == peer => {}
                                other => panic!("unexpected host event {other:?}"),
                            }
                        }
                        while client.poll().is_some() {}
                        bounded(waiting);
                    }
                }
            }
            client.close();
        }
        let ordinary_joined = joined_keys.contains(&strangers[0].pubkey().to_bytes());
        let outsider_joined = joined_keys.contains(&strangers[1].pubkey().to_bytes());
        assert!(!ordinary_joined && !outsider_joined);
        // The member whose approval expired and the original host's own key
        // both pass Fray's pinned handshake, so Twang's route refuses them.
        assert_eq!(attach_refused, ["expired_member", "host_key"]);
        assert!(live.failure().is_none());
        report = Some(AdmissionProbe {
            attempts: attempts.len(),
            handshake_refusals,
            attach_refused,
            ordinary_joined,
            outsider_joined,
            admission_refused_before_framing: false,
        });
    }

    // 3. Both humans rejoin on pinned player routes with their retained
    // lobby clients. The standby device's seat signs from its runtime counter.
    // With more than two humans every rejoin starts at once: the pinned
    // listener runs at most two handshakes and refuses the rest, so each join
    // retries with a bounded backoff (`PinnedJoin`).
    let join = |id: &Identity| {
        twang_session::net::join_player_route(&lobby.cfg, id, addr, &token, &descriptor).unwrap()
    };
    let mut peers = [None; N];
    let mut nets: [Option<QuicClient>; N] = std::array::from_fn(|_| None);
    let mut join_attempts = vec![1; N];
    if N > 2 {
        let mut joins = lobby.identities.each_ref().map(|id| {
            let (cfg, id, token, descriptor) = (
                lobby.cfg.clone(),
                id.clone(),
                token.clone(),
                descriptor.clone(),
            );
            twang_session::net::PinnedJoin::new(Duration::from_secs(1), move || {
                twang_session::net::join_player_route(&cfg, &id, addr, &token, &descriptor)
            })
        });
        let waiting = Instant::now();
        while nets.iter().any(Option::is_none) {
            keep_pair(&mut live, &mut standby);
            for (i, join) in joins.iter_mut().enumerate() {
                if nets[i].is_some() {
                    continue;
                }
                match join.poll() {
                    twang_session::net::PinnedJoinPoll::Connected(net) => nets[i] = Some(net),
                    twang_session::net::PinnedJoinPoll::Failed(why) => {
                        panic!("human {i} could not rejoin: {why}")
                    }
                    twang_session::net::PinnedJoinPoll::Pending => {}
                }
            }
            bounded(waiting);
        }
        join_attempts = joins.iter().map(|j| j.attempts()).collect();
    } else {
        nets = lobby.identities.each_ref().map(|id| Some(join(id)));
    }
    let mut nets = nets.map(Option::unwrap);
    let waiting = Instant::now();
    loop {
        keep_pair(&mut live, &mut standby);
        while let Some(event) = network.lock().unwrap().poll() {
            match event {
                HostNetEvent::Joined {
                    peer,
                    persona: Some(p),
                    ..
                } => {
                    let i = lobby
                        .identities
                        .iter()
                        .position(|id| id.pubkey().to_bytes() == p.pubkey)
                        .unwrap();
                    peers[i] = Some(peer);
                }
                other => panic!("unexpected host event {other:?}"),
            }
        }
        for n in &mut nets {
            while n.poll().is_some() {}
        }
        if peers.iter().all(Option::is_some)
            && nets
                .iter()
                .all(|n| n.migration_keys(&lobby.admission).is_ok())
        {
            break;
        }
        bounded(waiting);
    }
    let members = lobby.identities.each_ref().map(|id| {
        root.members
            .iter()
            .find(|m| m.key == Some(id.pubkey().to_bytes()))
            .unwrap()
            .clone()
    });
    // A peer failing the game's own admission is refused before its one-shot
    // framing is claimed: the same connection still attaches afterwards.
    let denied = PersonaCheck::new(|_| Err("denied".into()));
    let admission_refused = migration::HostPlayerRoute::attach(
        &mut live,
        &network.lock().unwrap(),
        peers[1].unwrap(),
        &denied,
    )
    .err()
        == Some(Error::Unauthorized);
    assert!(admission_refused && live.failure().is_none());
    if let Some(report) = &mut report {
        report.admission_refused_before_framing = admission_refused;
    }
    let mut routes = Vec::new();
    for i in 0..N {
        routes.push(
            migration::HostPlayerRoute::attach(
                &mut live,
                &network.lock().unwrap(),
                peers[i].unwrap(),
                &admission.check,
            )
            .unwrap(),
        );
        assert_eq!(routes[i].player(), members[i].player);
    }
    let mut humans = Vec::new();
    for (i, (mut client, net)) in lobby.clients.into_iter().zip(nets).enumerate() {
        let capability = CapabilityAck::sign(
            &root,
            members[i].player,
            initial,
            1,
            lobby.identities[i].keys(),
        )
        .unwrap();
        let route = migration::ClientPlayerRoute::new(
            &mut client,
            net,
            &lobby.admission,
            descriptor.clone(),
            &armed,
            &capability,
            client_membership.clone(),
            lobby.identities[i].keys().clone(),
            (i == 0).then(|| standby.sender_sequence()),
        )
        .unwrap();
        humans.push(Human {
            player: members[i].player,
            slot: members[i].seat,
            key: lobby.identities[i].pubkey().to_bytes(),
            client,
            route,
            hands: twang_session::BotPlayer::new(Difficulty::Hard, 77 + i as u64),
            journaled: vec![],
            intent_wires: vec![],
            last_step_wires: 0,
            views_sent: 0,
        });
    }
    let own = if own_host {
        let member = root
            .members
            .iter()
            .find(|m| m.key == Some(root.host))
            .unwrap()
            .clone();
        // The host member's activation ack, reused byte for byte.
        let capability =
            CapabilityAck::sign(&root, member.player, initial, 1, lobby.original.keys()).unwrap();
        let mut client = lobby.me.unwrap();
        let route = migration::HostSelfRoute::attach(
            &mut live,
            &mut client,
            &armed,
            &capability,
            lobby.original.keys().clone(),
        )
        .unwrap();
        assert_eq!(route.player(), member.player);
        Some(OwnHost {
            player: member.player,
            client,
            route,
            hands: twang_session::BotPlayer::new(Difficulty::Hard, 71),
            journaled: vec![],
            published: 0,
            applied: 0,
            duplicates: 0,
            views_sent: 0,
        })
    } else {
        None
    };
    let room = ArmedRoom {
        root,
        clock,
        live,
        standby,
        network: network.clone(),
        admission,
        routes,
        humans,
        own,
        hitch: 0,
        batches: 0,
        catch_up_batches: 0,
        max_span: 0,
        tick_first: 0,
        published: Default::default(),
        last_outputs: vec![],
        last_wires: vec![vec![]; N],
        output_wires: vec![vec![]; N],
        views_selected: Default::default(),
        relayed_snapshots: Default::default(),
        host_frozen: vec![None; N],
        client_frozen: vec![None; N],
        idle: vec![false; N],
        frozen_frames: vec![0; N],
        lead: 0,
        ran: vec![None; N],
        stepped_host: vec![None; N],
        join_attempts,
        commits: 0,
        native_equal: true,
        outbox_pruned: true,
        max_outbox: 0,
        stray_joins: vec![],
        stray_left: vec![],
        departed: vec![],
        routed: vec![],
        kick: None,
        installed_wall: None,
    };
    (room, report, (lobby.cfg, lobby.identities, descriptor))
}

/// The first single-frame wire whose signed control is a journaled intent.
fn intent_wire(root: &Root, wires: &[Vec<u8>]) -> Vec<u8> {
    wires
        .iter()
        .find(|w| {
            Frame::decode(w)
                .ok()
                .filter(|f| f.count == 1 && f.kind == PacketKind::Control)
                .and_then(|f| PlayerControl::decode(root, &f.payload).ok())
                .is_some_and(|c| matches!(c.action, PlayerAction::Intent { .. }))
        })
        .expect("no single-frame intent wire")
        .clone()
}
/// The first single-frame wire carrying a committed reliable output.
fn reliable_output_wire(root: &Root, wires: &[Vec<u8>]) -> Vec<u8> {
    let context = root.context().unwrap();
    wires
        .iter()
        .find(|w| {
            Frame::decode(w)
                .ok()
                .filter(|f| f.count == 1 && f.kind == PacketKind::Output)
                .and_then(|f| CertifiedOutput::decode(&context, &f.payload).ok())
                .is_some_and(|r| r.output.delivery == Delivery::Reliable)
        })
        .expect("no single-frame reliable output wire")
        .clone()
}
/// The burst a stalled poll meets: more than a channel's 64 KiB allowance.
const BURST_BYTES: usize = 80 * 1024;

/// Handled human intents of each game kind, from that human's own journal.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct BallIntents {
    arrived: usize,
    exits: usize,
    goals: usize,
}
fn ball_intents(h: &Human, handled: u64) -> BallIntents {
    use twang_session::proto::{decode, ToHost};
    let mut kinds = BallIntents::default();
    for (_, bytes) in h.journaled.iter().filter(|(n, _)| *n <= handled) {
        match decode::<ToHost>(bytes) {
            Ok(ToHost::BallArrived { .. }) => kinds.arrived += 1,
            Ok(ToHost::BallExit { .. }) => kinds.exits += 1,
            Ok(ToHost::GoalConceded { .. }) => kinds.goals += 1,
            _ => {}
        }
    }
    kinds
}

/// What a stalled output path did, and whether it recovered.
struct OutputStall {
    framed: usize,
    held: usize,
    client_held: usize,
    recovered: bool,
}
/// Human `b`'s route is stalled on output at one commit: its paced send
/// allowance is spent on retransmits of already-published outputs at one
/// host instant, a send window admits one more output, and a raw
/// retransmit burst reaches the human, whose own network clock is stalled.
/// The commit's outputs are framed partly; the rest wait in the route's
/// tail. Nothing is stranded: every output is applied once, in order, when
/// both clocks move again, and the next commits prune the outbox.
fn stall_outputs(room: &mut ArmedRoom, b: usize, start: bool) -> OutputStall {
    let root = room.root.clone();
    let player = room.humans[b].player;
    assert!(
        room.live
            .primary()
            .outbox()
            .any(|r| r.output.recipient == player && r.output.delivery == Delivery::Reliable),
        "no published output to retransmit"
    );
    room.commits += 1;
    room.step_humans(None);
    room.await_intents();
    let stalled = room.now();
    room.host_frozen[b] = Some(stalled);
    room.client_frozen[b] = Some(stalled);
    let raw = reliable_output_wire(&root, &room.output_wires[b]);
    {
        let mut network = room.network.lock().unwrap();
        let peer = room.routes[b].peer();
        for _ in 0..BURST_BYTES / raw.len() + 1 {
            network.send_reliable(peer, raw.clone());
        }
        let mut resends = 0;
        while room.routes[b].queued_output_bytes() == 0 {
            resends += 1;
            assert!(resends < 10_000, "send pacing never held a retransmit");
            let wires = room.routes[b]
                .resend_retained(&mut network, room.live.primary(), stalled)
                .unwrap();
            assert!(!wires.is_empty() || room.routes[b].queued_output_bytes() > 0);
            room.output_wires[b].extend(wires);
        }
    }
    let outputs = room.commit(start);
    let mine: Vec<&CertifiedOutput> = outputs
        .iter()
        .filter(|r| r.output.recipient == player)
        .collect();
    assert!(
        mine.len() >= 2,
        "the stalled commit has {} outputs for human {b}",
        mine.len()
    );
    let first = mine[0].encode(&root.context().unwrap()).unwrap().len();
    let queued = room.routes[b].queued_output_bytes();
    room.routes[b].set_send_window(queued + first);
    let results = room.publish(&outputs);
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let held = room.routes[b].held_outputs();
    let framed = mine.len() - held;
    assert!(
        framed == 1 && held >= 1,
        "publish did not frame one output and hold the rest: framed={framed} held={held}"
    );
    // The stalled human applies what it can at its frozen instant.
    let waiting = Instant::now();
    let mut client_held = 0;
    while client_held == 0 {
        let now = room.client_now(b);
        let game = room.game();
        let h = &mut room.humans[b];
        let polled = h.route.poll(&mut h.client, game, now);
        assert!(polled.error.is_none(), "{:?}", polled.error);
        client_held = h.route.held_ingress_bytes();
        bounded(waiting);
    }
    // Both clocks move again: the tail drains in order, the human's held
    // frames apply, duplicates stay no-ops, and the next commits prune.
    room.host_frozen[b] = None;
    room.client_frozen[b] = None;
    room.routes[b].set_send_window(migration::DEFAULT_SEND_WINDOW);
    room.apply_outputs();
    room.tick(None, false);
    room.tick(None, false);
    room.await_intents();
    let h = &room.humans[b];
    let published = room.published[&player].len() as u64;
    let recovered = room.routes[b].held_outputs() == 0
        && h.route.held_ingress_bytes() == 0
        && h.route.endpoint().journals().0.applied() == published
        && h.route.applied() == published
        && room.routes[b].queue().output_ack() == published
        && h.route.failure().is_none()
        && room.routes[b].failure().is_none()
        && room.live.failure().is_none();
    assert!(
        recovered,
        "held outputs were stranded or applied twice after the stall: held={} client_held={} applied={} route_applied={} acked={} published={published}",
        room.routes[b].held_outputs(),
        h.route.held_ingress_bytes(),
        h.route.endpoint().journals().0.applied(),
        h.route.applied(),
        room.routes[b].queue().output_ack()
    );
    OutputStall {
        framed,
        held,
        client_held,
        recovered,
    }
}

#[test]
fn armed_humans_play_over_actual_quic_player_routes() {
    use twang_session::proto::{decode, ToClient, ToHost};
    // The 3 s countdown starts at commit 10; play begins near commit 198.
    const TICKS: u64 = 240;
    const MAX_TICKS: u64 = 2400;
    let (mut room, probe) = open_armed_room(true);
    let probe = probe.unwrap();
    let root = room.root.clone();
    println!(
        "TWANG PLAYER ROUTE ADMISSION handshake_refusals={:?} attach_refused={:?}",
        probe.handshake_refusals, probe.attach_refused
    );

    // 4. Armed play: lobby ready toggles, then the host starts the match.
    // Bots keep playing inside the native authority; each human's hands
    // play its own field, so catch and throw intents cross the routes.
    // The commit that starts the match is also the one whose outputs to
    // human 1 meet a stalled send path (see `stall_outputs`); tick 9's ready
    // tap gives that route a published lobby output to retransmit.
    let mut lives_at_start = std::collections::BTreeMap::new();
    let mut stall = None;
    loop {
        let tick = room.commits + 1;
        let ready = match tick {
            2 | 6 | 9 => Some(true),
            4 => Some(false),
            _ => None,
        };
        if tick == 10 {
            stall = Some(stall_outputs(&mut room, 1, true));
        } else {
            room.tick(ready, false);
        }
        if tick == 10 {
            let state = room.live.authority().match_state().unwrap();
            for h in &room.humans {
                let p = state.players.iter().find(|p| p.slot == h.slot).unwrap();
                lives_at_start.insert(h.slot, p.lives);
            }
        }
        let in_match = room.humans.iter().all(|h| {
            let kinds = ball_intents(h, room.mark(h.player).input);
            kinds.arrived > 0 && kinds.exits > 0
        });
        let viewed = room.humans.iter().all(|h| {
            room.views_selected.get(&h.player).copied().unwrap_or(0) > 0
                && room.relayed_snapshots.get(&h.slot).copied().unwrap_or(0) > 0
        });
        if room.commits >= TICKS && in_match && viewed {
            break;
        }
        assert!(
            room.commits < MAX_TICKS,
            "no in-match catch and throw over both routes within {MAX_TICKS} commits"
        );
    }
    let stall = stall.unwrap();
    // Every journaled intent, including followups of the last outputs, is
    // queued at the original before counting.
    room.await_intents();
    let mut journaled = Vec::new();
    let mut handled_once = true;
    let mut pongs_once = true;
    let mut outputs_once = true;
    let mut applied = Vec::new();
    let mut ball_kinds = Vec::new();
    let mut goals_once = true;
    let authority = room.live.authority();
    let (violations, violation_count) = authority.violations();
    let state = authority.match_state().unwrap();
    for (i, h) in room.humans.iter().enumerate() {
        let (delivery, intents) = h.route.endpoint().journals();
        // Numbered once, in order, by the client's own transaction.
        let numbers: Vec<u64> = h.journaled.iter().map(|(n, _)| *n).collect();
        assert_eq!(numbers, (1..=intents.tail()).collect::<Vec<_>>());
        let handled = room.mark(h.player).input;
        let queued: Vec<u64> = room.routes[i].queue().pending().map(|(n, _)| n).collect();
        // Every intent is handled by a commit or still queued, never both.
        handled_once &= queued == ((handled + 1)..=intents.tail()).collect::<Vec<_>>();
        handled_once &= handled > 0;
        // Native observable effect: each handled Ping gets exactly one Pong.
        let pings: BTreeSet<u32> = h
            .journaled
            .iter()
            .filter(|(n, _)| *n <= handled)
            .filter_map(|(_, b)| match decode::<ToHost>(b) {
                Ok(ToHost::Ping { id, .. }) => Some(id),
                _ => None,
            })
            .collect();
        let mut pongs = std::collections::BTreeMap::<u32, usize>::new();
        for record in &room.published[&h.player] {
            if let Ok(ToClient::Pong { id, .. }) = decode::<ToClient>(&record.output.bytes) {
                *pongs.entry(id).or_default() += 1;
            }
        }
        pongs_once &= !pings.is_empty()
            && pongs.values().all(|n| *n == 1)
            && pongs.keys().copied().collect::<BTreeSet<_>>() == pings;
        // Native effect of the in-match intents. A second BallArrived or
        // BallExit for one ball is a ledger violation naming this slot; a
        // conceded goal costs exactly one life.
        let kinds = ball_intents(h, handled);
        let named = format!("slot {} ", h.slot);
        assert!(
            !violations.iter().any(|v| v.contains(&named)),
            "slot {} ball intents applied twice: {violations:?}",
            h.slot
        );
        let lives = state
            .players
            .iter()
            .find(|p| p.slot == h.slot)
            .unwrap()
            .lives;
        let start = lives_at_start[&h.slot];
        goals_once &=
            usize::from(start.saturating_sub(lives)) == kinds.goals.min(usize::from(start));
        ball_kinds.push(kinds);
        // Outputs: each published reliable output applied exactly once.
        let published = room.published[&h.player].len() as u64;
        outputs_once &= published > 0
            && delivery.applied() == published
            && h.route.applied() == published
            && room.routes[i].queue().output_ack() == published;
        journaled.push(intents.tail());
        applied.push(published);
    }
    let ball_intents_once = violation_count == 0 && goals_once;
    assert!(
        handled_once,
        "a reliable intent was not handled exactly once"
    );
    assert!(pongs_once, "a Ping was not answered exactly once");
    assert!(outputs_once, "an output was not applied exactly once");
    assert!(
        ball_intents_once,
        "in-match intents not applied exactly once: violations={violations:?} kinds={ball_kinds:?} lives_at_start={lives_at_start:?} state={state:?}"
    );
    // Lossy views: each human's snapshots reached the authority (adopted
    // batches selected them) and changed what it relays: committed snapshot
    // outputs carry that human's field.
    let views_sent: Vec<usize> = room.humans.iter().map(|h| h.views_sent).collect();
    let views_selected: Vec<usize> = room
        .humans
        .iter()
        .map(|h| room.views_selected.get(&h.player).copied().unwrap_or(0))
        .collect();
    let relayed: Vec<usize> = room
        .humans
        .iter()
        .map(|h| room.relayed_snapshots.get(&h.slot).copied().unwrap_or(0))
        .collect();
    let views_used = views_sent.iter().all(|n| *n > 0)
        && views_selected
            .iter()
            .zip(&views_sent)
            .all(|(s, n)| *s > 0 && s <= n)
        && relayed.iter().all(|n| *n > 0);
    assert!(
        views_used,
        "lossy views did not reach the authority: sent={views_sent:?} selected={views_selected:?} relayed={relayed:?}"
    );
    assert!(room.live.failure().is_none());
    let phases: Vec<String> = room
        .humans
        .iter()
        .map(|h| format!("{:?}", h.client.phase()))
        .collect();
    assert!(room.humans.iter().all(|h| matches!(
        h.client.phase(),
        ClientPhase::Playing | ClientPhase::Over | ClientPhase::Results
    )));
    let kinds = |f: fn(&BallIntents) -> usize| -> Vec<usize> { ball_kinds.iter().map(f).collect() };
    println!(
        "TWANG PLAYER ROUTES commits={} humans=2 bots={} actual_quic=true remote_endpoints=2 client_phases={phases:?} journaled_intents={journaled:?} intents_handled_once={handled_once} pings_answered_once={pongs_once} outputs_applied={applied:?} outputs_applied_once={outputs_once} applied_acks_prune_outbox={} max_human_outbox={} native_equal_each_commit={} room_paused={}",
        room.commits,
        room.live.bots().len(),
        room.outbox_pruned,
        room.max_outbox,
        room.native_equal,
        room.live.failure().is_some()
    );
    println!(
        "TWANG PLAYER ROUTE IN MATCH ball_arrived={:?} ball_exit={:?} goal_conceded={:?} ledger_violations={violation_count} lives_lost_match_goals={goals_once} ball_intents_once={ball_intents_once} views_sent={views_sent:?} views_selected={views_selected:?} snapshots_relayed={relayed:?} views_used={views_used}",
        kinds(|k| k.arrived),
        kinds(|k| k.exits),
        kinds(|k| k.goals),
    );

    // 5. Duplicate and replay at the transport. Replayed wires are single
    // frames whose signed control is an already-journaled reliable intent.
    // (a) The same signed intent wires, re-sent verbatim over QUIC.
    let before = room.pending();
    for h in &mut room.humans {
        let wire = intent_wire(&root, &h.intent_wires);
        h.route.network_mut().send_reliable(wire);
    }
    let waiting = Instant::now();
    let mut moved = 0;
    while moved < 2 {
        let (n, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        moved += n.iter().sum::<usize>();
        bounded(waiting);
    }
    let mut intent_replay_noop = before == room.pending()
        && room.routes.iter().all(|r| r.failure().is_none())
        && room.humans.iter().all(|h| h.route.failure().is_none());
    assert!(intent_replay_noop, "replayed intent wire changed a queue");
    // (c) Already-applied, already-ACKed outputs: this commit's wires re-sent
    // verbatim, then every retained record re-framed by its route. Commit
    // until a human output is retained (applied and ACKed, ACK not yet
    // committed).
    while room.human_outbox() == 0 || room.last_wires.iter().all(Vec::is_empty) {
        assert!(room.commits < MAX_TICKS + 200, "no human output to replay");
        room.tick(None, false);
    }
    let applied_before: Vec<(u64, u64)> = room
        .humans
        .iter()
        .map(|h| (h.route.endpoint().journals().0.applied(), h.route.applied()))
        .collect();
    let mut expected = [0usize; 2];
    let mut retained = 0;
    {
        let mut network = room.network.lock().unwrap();
        for (i, route) in room.routes.iter_mut().enumerate() {
            let now = room.clock.now_ms();
            for wire in &room.last_wires[i] {
                network.send_reliable(route.peer(), wire.clone());
                expected[i] += 1;
            }
            let records = room
                .live
                .primary()
                .outbox()
                .filter(|r| r.output.recipient == route.player())
                .count();
            retained += records;
            let sent = route
                .resend_retained(&mut network, room.live.primary(), now)
                .unwrap();
            expected[i] += sent.len();
        }
    }
    assert!(retained > 0, "no retained output to replay");
    let waiting = Instant::now();
    let mut seen = [0usize; 2];
    let mut fresh = 0;
    // What each replayed frame did at the client, per human: [no event (a
    // duplicate transfer, or a chunk of an unfinished one), reliable output,
    // lossy output, membership certificate].
    let mut kinds = [[0usize; 4]; 2];
    // Wait while any human has seen fewer frames than were sent to it, so an
    // extra frame cannot hang the loop; the count is checked exactly below.
    while seen.iter().zip(&expected).any(|(s, e)| s < e) {
        let now = room.now();
        let game = room.game();
        for (i, h) in room.humans.iter_mut().enumerate() {
            let polled = h.route.poll(&mut h.client, game, now);
            assert!(polled.error.is_none(), "{:?}", polled.error);
            for received in polled.received {
                seen[i] += 1;
                fresh += usize::from(received.applied);
                kinds[i][match &received.event {
                    None => 0,
                    Some(PlayerEvent::Output { delivery, .. })
                        if *delivery == Delivery::Reliable =>
                    {
                        1
                    }
                    Some(PlayerEvent::Output { .. }) => 2,
                    Some(PlayerEvent::Membership(_)) => 3,
                }] += 1;
            }
        }
        // `bounded`'s hang guard, saying what it waited for and why it may
        // never come: frames held at the client, a failed route, or a peer
        // the host no longer lists (its sends are then dropped).
        if waiting.elapsed() >= Duration::from_secs(10) {
            let network = room.network.lock().unwrap();
            let links: Vec<(bool, bool)> = room
                .routes
                .iter()
                .map(|r| {
                    (
                        network.migration_persona(r.peer()).is_some(),
                        network.migration_peer_closing(r.peer()),
                    )
                })
                .collect();
            let held: Vec<usize> = room
                .humans
                .iter()
                .map(|h| h.route.held_ingress_bytes())
                .collect();
            let failures: Vec<_> = room.routes.iter().map(|r| r.failure().cloned()).collect();
            panic!(
                "QUIC setup deadline: replayed outputs seen {seen:?} of {expected:?}, kinds [none, reliable, lossy, membership] {kinds:?}, client held bytes {held:?}, route failures {failures:?}, host (lists peer, closing) {links:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        seen, expected,
        "a frame other than the replays reached a human: kinds [none, reliable, lossy, membership] {kinds:?}"
    );
    let applied_after: Vec<(u64, u64)> = room
        .humans
        .iter()
        .map(|h| (h.route.endpoint().journals().0.applied(), h.route.applied()))
        .collect();
    let output_replay_noop = fresh == 0
        && applied_before == applied_after
        && room.humans.iter().all(|h| h.route.failure().is_none());
    assert!(output_replay_noop, "a replayed output was applied again");
    // 6. Bursts after a stall. Human 1's route meets more than the channel's
    // 64 KiB ingress allowance at one host instant: already-handled intent
    // wires re-sent ahead of a fresh intent. The fresh intent waits in the
    // route, in order, and commits exactly once when the host catches up.
    // The host app reads its connection promptly (Fray closes a peer whose
    // unread reliable messages pass 256), all within that one instant.
    let b = 1;
    let player = room.humans[b].player;
    let dup = intent_wire(&root, &room.humans[b].intent_wires);
    let copies = BURST_BYTES / dup.len() + 1;
    room.await_intents();
    room.host_frozen[b] = Some(room.now());
    let waiting = Instant::now();
    let mut arrived = 0;
    let mut sent = 0;
    while sent < copies {
        let chunk = (copies - sent).min(64);
        for _ in 0..chunk {
            room.humans[b]
                .route
                .network_mut()
                .send_reliable(dup.clone());
        }
        sent += chunk;
        while arrived < sent {
            let (moved, errors) = room.pump();
            assert!(
                errors.is_empty(),
                "stalled route refused a burst: {errors:?}"
            );
            arrived += moved[b];
            bounded(waiting);
        }
    }
    room.commits += 1;
    room.step_humans(Some(true));
    let fresh_intent = room.humans[b].route.endpoint().journals().1.tail();
    let expected = copies + room.humans[b].last_step_wires;
    while arrived < expected {
        let (moved, errors) = room.pump();
        assert!(
            errors.is_empty(),
            "stalled route refused a burst: {errors:?}"
        );
        arrived += moved[b];
        bounded(waiting);
    }
    let host_held = room.routes[b].held_ingress_bytes();
    let fresh_waiting =
        room.mark(player).input < fresh_intent && !room.pending()[b].contains(&fresh_intent);
    let host_burst_deferred = host_held > 0 && fresh_waiting && room.routes[b].failure().is_none();
    assert!(
        host_burst_deferred,
        "a burst past the ingress allowance was not held: held={host_held} fresh_waiting={fresh_waiting} failure={:?}",
        room.routes[b].failure()
    );
    room.host_frozen[b] = None;
    room.finish_tick(false);
    room.await_intents();
    let handled = room.mark(player).input;
    let tail = room.humans[b].route.endpoint().journals().1.tail();
    let host_burst_recovered = room.routes[b].held_ingress_bytes() == 0
        && handled >= fresh_intent
        && room.pending()[b] == ((handled + 1)..=tail).collect::<Vec<_>>()
        && room.routes.iter().all(|r| r.failure().is_none())
        && room.live.failure().is_none();
    assert!(
        host_burst_recovered,
        "the held intent did not commit exactly once after the stall"
    );

    println!(
        "TWANG PLAYER ROUTE BURST host_dup_frames={copies} host_ingress_held_bytes={host_held} fresh_intent_waited={fresh_waiting} host_burst_recovered={host_burst_recovered} partial_publish_framed={} partial_publish_held={} client_ingress_held_bytes={} outputs_recovered={} outbox_pruned={} room_paused={}",
        stall.framed,
        stall.held,
        stall.client_held,
        stall.recovered,
        room.outbox_pruned,
        room.live.failure().is_some()
    );

    // Replay (b), after the bursts: the same signed control in a fresh
    // transfer (a retransmission after a connection hiccup). Route 0 only:
    // the far transfer ID is the last legitimate traffic this test reads
    // from it.
    let frame = Frame::decode(&intent_wire(&root, &room.humans[0].intent_wires)).unwrap();
    assert_eq!((frame.kind, frame.count), (PacketKind::Control, 1));
    for reframed in Frame::split(
        root.session,
        0,
        frame.transfer + 100_000,
        PacketKind::Control,
        &frame.payload,
    )
    .unwrap()
    {
        room.humans[0]
            .route
            .network_mut()
            .send_reliable(reframed.encode().unwrap());
    }
    let before = room.pending();
    let waiting = Instant::now();
    while room.pump().0[0] < 1 {
        bounded(waiting);
    }
    intent_replay_noop &= before == room.pending()
        && room.routes.iter().all(|r| r.failure().is_none())
        && room.humans.iter().all(|h| h.route.failure().is_none());
    assert!(intent_replay_noop, "reframed signed intent changed a queue");
    println!(
        "TWANG PLAYER ROUTE REPLAY intent_wires_resent=2 reframed_intent_resent=1 intent_replay_noop={intent_replay_noop} output_wires_resent={} retained_outputs_resent={retained} output_replay_noop={output_replay_noop}",
        room.last_wires.iter().map(Vec::len).sum::<usize>()
    );

    // 7. Hostile admitted peers: an oversized frame (it cannot cross real
    // QUIC, whose reliable cap is the same 1024 bytes, so it is handed to the
    // route directly) and a wrong-session control frame over the wire.
    let pending_before = room.pending();
    let oversized = {
        let network = room.network.lock().unwrap();
        room.routes[0].receive(
            &network,
            &vec![0u8; migration::MAX_PLAYER_FRAME + 1],
            room.clock.now_ms(),
            room.live.primary(),
        )
    };
    let oversized_refused = oversized == Err(Error::Bounds) && room.routes[0].failure().is_some();
    assert!(oversized_refused, "{oversized:?}");
    let mut other_session = root.session;
    other_session[0] ^= 1;
    let payload = Frame::decode(&intent_wire(&root, &room.humans[1].intent_wires))
        .unwrap()
        .payload;
    for frame in Frame::split(other_session, 0, 1, PacketKind::Control, &payload).unwrap() {
        room.humans[1]
            .route
            .network_mut()
            .send_reliable(frame.encode().unwrap());
    }
    let waiting = Instant::now();
    let mut refusals = Vec::new();
    while refusals.is_empty() {
        refusals.extend(room.pump().1);
        bounded(waiting);
    }
    let wrong_session_refused =
        refusals == vec![(1, Error::Unauthorized)] && room.routes[1].failure().is_some();
    assert!(wrong_session_refused, "{refusals:?}");
    let latched = room.routes.iter().all(|r| r.failure().is_some());
    let queues_unchanged = pending_before == room.pending();
    assert!(latched && queues_unchanged);
    assert!(room.live.failure().is_none());
    // Latched routes refuse every later frame; the room keeps committing.
    let index = room.live.primary().receipt().index;
    room.tick(None, false);
    room.tick(None, false);
    let kept_committing = room.live.primary().receipt().index == index + 2;
    assert!(kept_committing && room.live.failure().is_none());
    println!(
        "TWANG PLAYER ROUTE HOSTILE unadmitted_attempts={} attach_refused={:?} admission_refused_before_framing={} ordinary_after_pin_joined={} non_member_joined={} oversized_refused={oversized_refused} wrong_session_refused={wrong_session_refused} routes_latched={latched} queues_unchanged={queues_unchanged} room_paused={} kept_committing={kept_committing} native_equal_each_commit={}",
        probe.attempts,
        probe.attach_refused,
        probe.admission_refused_before_framing,
        probe.ordinary_joined,
        probe.outsider_joined,
        room.live.failure().is_some(),
        room.native_equal
    );
}

/// Each security gate of the route wrappers refuses on its own, latching
/// only the route it guards: the publish receipt check, the publish and
/// per-frame admission rechecks, and game input sanity on signed controls.
#[test]
fn armed_player_route_gates_refuse_only_their_route() {
    // Room A: the publish receipt and admission gates on route 0, the
    // per-frame admission gate on route 1.
    let (mut room, _) = open_armed_room(false);
    let player0 = room.humans[0].player;
    let mut ticks = 0;
    let stale = loop {
        ticks += 1;
        assert!(ticks < 200, "no output for human 0");
        room.tick((ticks == 2).then_some(true), false);
        if room
            .last_outputs
            .iter()
            .any(|r| r.output.recipient == player0)
        {
            break room.last_outputs.clone();
        }
    };
    room.tick(None, false);
    // (c) A record of an earlier commit never leaves, even verified: it is
    // refused before anything is held or framed, and the route stays live.
    let stale_publish = {
        let now = room.now();
        let mut network = room.network.lock().unwrap();
        room.routes[0].publish(&mut network, room.live.primary(), &stale, now)
    };
    let receipt_gate = stale_publish == Err(Error::Stale)
        && room.routes[0].held_outputs() == 0
        && room.routes[0].queued_output_bytes() == 0
        && room.routes[0].failure().is_none();
    assert!(
        receipt_gate,
        "an earlier commit's output was published: {:?}",
        stale_publish.as_ref().map(Vec::len)
    );
    room.tick(None, false);
    // (h) Human 0's approval is withdrawn between adoption and publication:
    // nothing is held or framed for it and only its route latches.
    room.commits += 1;
    room.step_humans(None);
    room.await_intents();
    let outputs = room.commit(false);
    room.admission.revoke(room.humans[0].key);
    let results = room.publish(&outputs);
    let publish_admission_gate = results[0] == Err(Error::Unauthorized)
        && room.routes[0].failure() == Some(&Error::Unauthorized)
        && room.routes[0].held_outputs() == 0
        && room.routes[0].queued_output_bytes() == 0
        && results[1].is_ok()
        && room.live_route(1);
    assert!(
        publish_admission_gate,
        "a revoked peer was published to: {:?}",
        results
            .iter()
            .map(|r| r.as_ref().map(Vec::len))
            .collect::<Vec<_>>()
    );
    room.apply_outputs();
    // (d) Human 1's approval is withdrawn; its next signed intent is
    // refused at the frame, before the queue, and only route 1 latches.
    room.admission.revoke(room.humans[1].key);
    let player1 = room.humans[1].player;
    let pending_before = room.pending();
    let input_before = room.mark(player1).input;
    room.commits += 1;
    room.step_humans(Some(true));
    let expected = room.humans[1].last_step_wires;
    assert!(expected > 0);
    let waiting = Instant::now();
    let mut arrived = 0;
    let mut refusals = Vec::new();
    while arrived < expected {
        let (moved, errors) = room.pump();
        arrived += moved[1];
        refusals.extend(errors);
        bounded(waiting);
    }
    let frame_admission_gate = refusals == vec![(1, Error::Unauthorized)]
        && room.routes[1].failure() == Some(&Error::Unauthorized)
        && room.pending() == pending_before;
    assert!(
        frame_admission_gate,
        "a revoked peer's frame reached its queue: refusals={refusals:?} pending={:?} before={pending_before:?}",
        room.pending()
    );
    // The room keeps committing with both routes latched.
    room.finish_tick(false);
    room.tick(None, false);
    let a_kept_committing =
        room.live.failure().is_none() && room.mark(player1).input == input_before;
    assert!(a_kept_committing);

    // Room B: game input sanity. Each human turns hostile on its own
    // endpoint and signs a control whose game bytes are not a v13 ToHost:
    // human 0 a lossy view, human 1 a reliable intent.
    let (mut room, _) = open_armed_room(false);
    room.tick(None, false);
    room.tick(None, false);
    let pending_before = room.pending();
    let views_before: Vec<usize> = room
        .routes
        .iter()
        .map(|r| r.queue().lossy_views().count())
        .collect();
    let now = room.now();
    let mut hostile = Vec::new();
    for (i, h) in std::mem::take(&mut room.humans).into_iter().enumerate() {
        let (mut net, mut endpoint) = h.route.into_parts();
        let garbage = vec![0xEE; 8];
        if i == 0 {
            endpoint.queue_view(garbage).unwrap();
        } else {
            endpoint
                .intents_mut()
                .unwrap()
                .append_batch(&[garbage])
                .unwrap();
            while endpoint.queue_pending(MAX_BATCH).unwrap() > 0 {}
        }
        while let Some(wire) = endpoint.poll_send(now).unwrap() {
            net.send_reliable(wire);
        }
        // Keep the connection open until the host has read the frame.
        hostile.push(net);
    }
    let waiting = Instant::now();
    let mut arrived = [0usize; 2];
    let mut refusals = Vec::new();
    while arrived.contains(&0) {
        let (moved, errors) = room.pump();
        arrived[0] += moved[0];
        arrived[1] += moved[1];
        refusals.extend(errors);
        bounded(waiting);
    }
    refusals.sort_by_key(|(i, _)| *i);
    let invalid = Error::Invalid("player game input");
    let views_after: Vec<usize> = room
        .routes
        .iter()
        .map(|r| r.queue().lossy_views().count())
        .collect();
    let input_sanity_gate = refusals == vec![(0, invalid.clone()), (1, invalid)]
        && room.routes.iter().all(|r| r.failure().is_some())
        && room.pending() == pending_before
        && views_after == views_before;
    assert!(
        input_sanity_gate,
        "a signed control with undecodable game bytes reached a queue: refusals={refusals:?} views={views_after:?}/{views_before:?}"
    );
    room.tick(None, false);
    drop(hostile);
    let b_kept_committing = room.live.failure().is_none();
    assert!(b_kept_committing);
    println!(
        "TWANG PLAYER ROUTE GATES publish_receipt_refused={receipt_gate} publish_admission_refused={publish_admission_gate} frame_admission_refused={frame_admission_gate} input_sanity_refused={input_sanity_gate} only_their_routes_latched=true room_paused={}",
        !(a_kept_committing && b_kept_committing)
    );
}

#[test]
fn a_plain_quic_match_plays_and_an_older_client_is_refused() {
    use twang_session::proto::{self, RejectReason, ToClient, ToHost};
    assert_eq!(proto::PROTO_VERSION, 15);
    let mut lobby = Lobby::new();
    let (addr, token) = {
        let n = lobby.network.0.lock().unwrap();
        let h = n.handle().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
            h.lan_token(),
        )
    };
    // An approved v12 client on a plain QUIC join speaks first with v12.
    let mut old = QuicClient::new(decented_net::join_addr(
        &lobby.cfg,
        &approved(),
        addr,
        &token,
    ));
    let mut hello = proto::encode(&ToHost::Hello {
        name: "Old".into(),
        style: twang_session::Style::palette(0),
        nonce: [1; 32],
    })
    .unwrap();
    hello[0] = 12;
    let started = Instant::now();
    let (mut sent, mut rejected, mut dropped) = (false, false, false);
    while !(rejected && dropped) {
        lobby.host.update(0);
        lobby.bots.update(0);
        lobby.me.as_mut().unwrap().update(0);
        for c in &mut lobby.clients {
            c.update(0);
        }
        while let Some(event) = old.poll() {
            match event {
                ClientNetEvent::Connected { .. } if !sent => {
                    old.send_reliable(hello.clone());
                    sent = true;
                }
                ClientNetEvent::Reliable(bytes) => {
                    rejected |= proto::decode::<ToClient>(&bytes)
                        == Ok(ToClient::Reject {
                            reason: RejectReason::Version,
                        })
                }
                ClientNetEvent::Disconnected { .. } => dropped = true,
                _ => {}
            }
        }
        bounded(started);
    }
    assert_eq!(lobby.host.human_count(), 3);
    // A plain (non-migration) QUIC match at v13 still plays end to end.
    lobby.host.start(0).unwrap();
    let started = Instant::now();
    let mut now = 0;
    while !lobby
        .clients
        .iter()
        .all(|c| matches!(c.phase(), ClientPhase::Playing))
    {
        now += 16;
        lobby.host.update(now);
        lobby.bots.update(now);
        lobby.me.as_mut().unwrap().update(now);
        for c in &mut lobby.clients {
            c.update(now);
            assert!(
                !matches!(
                    c.phase(),
                    ClientPhase::Failed(_)
                        | ClientPhase::Rejected(_)
                        | ClientPhase::Disconnected(_)
                ),
                "plain match: {:?}",
                c.phase()
            );
        }
        bounded(started);
    }
    println!(
        "TWANG PROTOCOL VERSION version=13 v12_client_rejected={rejected} v12_client_disconnected={dropped} plain_v13_match_playing=true humans={} host_ms={now}",
        lobby.host.human_count()
    );
}

/// Dial `to` (address, LAN token, server key) with a session binding.
fn dial(
    cfg: &NetConfig,
    id: &Identity,
    to: &(std::net::SocketAddr, String, [u8; 32]),
    binding: ConnectionBinding,
    mut pump: impl FnMut(),
) -> Option<QuicClient> {
    let server = decented_net::PublicKey::from_slice(&to.2).unwrap();
    let handle = decented_net::join_session_addr(cfg, id, to.0, &to.1, binding, server).ok()?;
    let mut link = QuicClient::new(handle);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        pump();
        match link.poll() {
            Some(ClientNetEvent::Connected { .. }) => return Some(link),
            Some(ClientNetEvent::Progress(_)) | None => {}
            Some(_) => return None,
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}
fn listener_of(network: &QuicHost, key: [u8; 32]) -> (std::net::SocketAddr, String, [u8; 32]) {
    let h = network.handle().unwrap();
    let port = h.local_addr().unwrap().port();
    (
        std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        h.lan_token(),
        key,
    )
}
fn session_binding(
    root: &Root,
    term: u64,
    client: LinkRole,
    server: LinkRole,
) -> ConnectionBinding {
    ConnectionBinding {
        session: root.session,
        descriptor: root.digest().unwrap(),
        term,
        client,
        server,
    }
}

/// What the takeover fixture does after the original hangs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Takeover {
    /// Recover, `Resume`, then the successor plays the match to its results.
    Complete,
    /// Survivor B proves its cut and then never answers.
    Missing,
    /// Recover and `Resume`, then the successor itself hangs.
    SecondFailure,
    /// Survivor B's device runs its frame loop on past its freeze, so its
    /// correction exceeds the 250 ms cap: the runtime rebase at its final
    /// cut refuses it and B stays paused with its client untouched.
    Skewed,
    /// Every correction passes Fray's cap, but survivor B's and the own
    /// seat's device clocks read before their frozen points at `Resume`:
    /// Twang's own bot check refuses the `Resume` rebase, and each stays
    /// paused with its client and bot untouched.
    Backwards,
    /// [`Self::Complete`], with the own seat's events under the successor
    /// counted against the messages that raise them.
    Events,
    /// [`Self::Events`], where after every commit the own seat's first frame
    /// fails part-way: it applies the commit's outputs, then its own step
    /// is refused.
    FailingFrames,
    /// [`Self::Complete`], then the room stays in the results for two
    /// presence heartbeats: every survivor signs presence for the promoted
    /// standby's key, and each device reads the others' seats verified.
    Presence,
}

#[test]
fn remote_survivors_resume_on_the_promoted_standby_at_frozen_time() {
    survivor_takeover(Takeover::Complete);
}

#[test]
fn the_promoted_phones_own_seat_surfaces_its_game_events_once_under_the_successor() {
    survivor_takeover(Takeover::Events);
}

/// An own-seat frame that fails part-way keeps the events of the outputs it
/// already applied (they are not applied again), and a failed step raises
/// none: each still surfaces exactly once, on the next frame.
#[test]
fn an_own_seat_frame_failing_part_way_keeps_the_events_it_applied() {
    survivor_takeover(Takeover::FailingFrames);
}

/// Survivors that joined over QUIC carry the original's proven host key and
/// sign presence. After the takeover every one of them signs for the
/// promoted standby: the successor refuses no presence in play or in the
/// results, and each seat reads the others `Present`.
#[test]
fn survivors_sign_presence_for_the_promoted_standby() {
    survivor_takeover(Takeover::Presence);
}

/// The event a delivered message raises on any client, one for one (`None`:
/// none, or one that depends on the client's state).
fn message_kind(bytes: &[u8]) -> Option<&'static str> {
    use twang_session::proto::{decode, ToClient};
    Some(match decode::<ToClient>(bytes).ok()? {
        ToClient::Lobby(_) => "LobbyChanged",
        ToClient::Start(_) => "CountdownStarted",
        ToClient::BallEnter { .. } => "Incoming",
        ToClient::MatchOver { .. } => "MatchOver",
        ToClient::Results(_) => "Results",
        _ => return None,
    })
}

/// [`message_kind`]'s kinds among the events a client surfaced.
fn event_kind(event: &twang_session::SessionEvent) -> Option<&'static str> {
    use twang_session::SessionEvent as E;
    match event {
        E::LobbyChanged => Some("LobbyChanged"),
        E::CountdownStarted => Some("CountdownStarted"),
        E::Incoming { .. } => Some("Incoming"),
        E::MatchOver { .. } => Some("MatchOver"),
        E::Results => Some("Results"),
        _ => None,
    }
}

/// How many of each kind there are.
fn kind_counts(
    kinds: impl IntoIterator<Item = Option<&'static str>>,
) -> std::collections::BTreeMap<&'static str, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for kind in kinds.into_iter().flatten() {
        *counts.entry(kind).or_insert(0) += 1;
    }
    counts
}

#[test]
fn a_survivor_missing_its_sealed_record_keeps_recovery_paused_until_the_deadline() {
    survivor_takeover(Takeover::Missing);
}

#[test]
fn a_second_host_failure_is_not_taken_over_and_ends_the_session() {
    survivor_takeover(Takeover::SecondFailure);
}

#[test]
fn a_survivor_correction_over_the_cap_pauses_it_untouched_at_the_barrier() {
    survivor_takeover(Takeover::Skewed);
}

#[test]
fn a_device_clock_behind_its_frozen_point_pauses_it_untouched_at_resume() {
    survivor_takeover(Takeover::Backwards);
}

/// Both survivors open their prepared control links to the standby at once,
/// each retried with the bounded backoff a pinned listener's handshake limit
/// may need, and prepare them on their routes.
fn prepare_warm(
    room: &mut ArmedRoom,
    cfg: &NetConfig,
    ids: &[Identity],
    [a, b]: [usize; 2],
) -> [u32; 2] {
    let root = room.root.clone();
    let standby_at = {
        let (addr, token) = room.standby.control_listener().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())),
            token,
            root.standby,
        )
    };
    let warm_binding = session_binding(&root, 0, LinkRole::ControlPlayer, LinkRole::Standby);
    let mut warm_joins = [a, b].map(|i| {
        let (cfg, id, to, binding) = (
            cfg.clone(),
            ids[i].clone(),
            standby_at.clone(),
            warm_binding.clone(),
        );
        let server = decented_net::PublicKey::from_slice(&to.2).unwrap();
        twang_session::net::PinnedJoin::new(Duration::from_secs(1), move || {
            decented_net::join_session_addr(&cfg, &id, to.0, &to.1, binding.clone(), server)
                .map(QuicClient::new)
        })
    });
    let mut warm: [Option<QuicClient>; 2] = [None, None];
    let t = Instant::now();
    while warm.iter().any(Option::is_none) {
        room.poll_standby();
        for (r, join) in warm_joins.iter_mut().enumerate() {
            if warm[r].is_none() {
                match join.poll() {
                    twang_session::net::PinnedJoinPoll::Connected(link) => warm[r] = Some(link),
                    twang_session::net::PinnedJoinPoll::Failed(why) => {
                        panic!("prepared control link: {why}")
                    }
                    twang_session::net::PinnedJoinPoll::Pending => {}
                }
            }
        }
        bounded(t);
    }
    let warm_attempts = warm_joins.each_ref().map(|j| j.attempts());
    for (i, link) in [a, b].into_iter().zip(warm) {
        room.humans[i].route.prepare_standby(link.unwrap()).unwrap();
    }
    warm_attempts
}

/// Term 0, in the countdown: clients send no snapshots, so a client gets an
/// output only from the 1 s `State` broadcast or its own sync rounds. The
/// standby's certificate at each install is its committed progress, so a
/// quiet spell of 400 ms or more (well past Fray's 250 ms correction cap)
/// freezes no protected client. The original then hangs (no close): each
/// survivor freezes by the no-progress rule `FREEZE_AFTER_MS` after its
/// last progress, which is C, so its clock correction at takeover (from its
/// last stepped frame to C) stays within the cap.
#[test]
fn a_hang_after_a_countdown_quiet_spell_keeps_the_correction_within_the_cap() {
    use twang_session::client::ClientPhase;
    const QUIET_MS: u64 = 400;
    const CAP_MS: i64 = 250;
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    let (a, b) = (1usize, 2usize);
    prepare_warm(&mut room, &cfg, &ids, [a, b]);
    let players = [room.humans[a].player, room.humans[b].player];
    let mut last_output = [0u64; 2];
    let mut quiet = [0u64; 2];
    loop {
        let tick = room.commits + 1;
        room.tick((tick == 2).then_some(true), tick == 10);
        for r in 0..2 {
            if room
                .last_outputs
                .iter()
                .any(|o| o.output.recipient == players[r])
            {
                last_output[r] = room.game();
            }
        }
        let counting = [a, b]
            .iter()
            .all(|&i| *room.humans[i].client.phase() == ClientPhase::Countdown);
        if counting {
            for r in 0..2 {
                quiet[r] = room.game() - last_output[r];
            }
            if quiet.iter().all(|q| *q >= QUIET_MS) {
                break;
            }
        }
        assert!(
            room.commits < 600 && !matches!(room.humans[a].client.phase(), ClientPhase::Playing),
            "no {QUIET_MS} ms quiet spell in the countdown"
        );
    }
    assert_eq!(
        [room.frozen_frames[a], room.frozen_frames[b]],
        [0, 0],
        "a protected client froze in the countdown quiet spell"
    );
    // The standby device's own seat, fed the standby's installs, neither.
    assert_eq!(
        room.frozen_frames[0], 0,
        "the own seat froze in the countdown quiet spell"
    );
    let c_logical = room.standby.receipt().logical_ms;
    let certificates = room.standby.certificates_sent;
    // The hang: nothing polls or commits again; each survivor runs frames
    // on its own clock until loss detection freezes it.
    let game_at_hang = room.game();
    let started = Instant::now();
    let mut result: [Option<(u64, u64, i64)>; 2] = [None, None];
    let mut last_stepped = [game_at_hang; 2];
    while result.iter().any(Option::is_none) {
        let local = game_at_hang + started.elapsed().as_millis() as u64;
        for (r, i) in [a, b].into_iter().enumerate() {
            if result[r].is_some() {
                continue;
            }
            let now = room.now();
            let h = &mut room.humans[i];
            let hands = &mut h.hands;
            let step = h
                .route
                .step(&mut h.client, local, now, |c| {
                    hands.drive(c, local);
                    Ok(())
                })
                .unwrap();
            if step.frozen {
                let at = h.route.frozen_at().unwrap();
                let after = at - h.route.last_progress().unwrap();
                let delta = h.client.migration_clock_delta(last_stepped[r], c_logical);
                result[r] = Some((after, at - last_stepped[r], delta));
            } else {
                last_stepped[r] = local;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "a survivor never froze"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let result = result.map(Option::unwrap);
    for (r, &(after, gap, delta)) in result.iter().enumerate() {
        assert_froze_by_rule(&format!("survivor {r}"), after, gap);
        assert!(
            delta.abs() <= CAP_MS,
            "survivor {r} clock correction {delta} ms exceeds the {CAP_MS} ms cap"
        );
    }
    println!(
        "TWANG COUNTDOWN QUIET SPELL quiet_ms={quiet:?} false_freezes=[0, 0] certificates={certificates} freeze_after_progress_ms={:?} freeze_frame_gap_ms={:?} clock_deltas={:?} cap={CAP_MS}",
        result.map(|r| r.0),
        result.map(|r| r.1),
        result.map(|r| r.2),
    );
}

/// The takeover correction bound after a soft hold, mid-match: see
/// [`held_clock_cut_stays_in_the_cap`].
#[test]
fn a_held_host_clock_keeps_every_playing_cut_within_the_correction_cap() {
    held_clock_cut_stays_in_the_cap(false);
}

/// As above, in the armed lobby (term 0, where no client freezes).
#[test]
fn a_held_host_clock_keeps_every_lobby_cut_within_the_correction_cap() {
    held_clock_cut_stays_in_the_cap(true);
}

/// Two protected remote humans and the standby device's own seat play armed
/// (in a match, or in the lobby) with synced clocks. Then no commit lands
/// for 700 ms (a stalled pair link) while the devices run on: the original's
/// paced game clock moves on to the last commit plus 250 ms and holds there,
/// so the devices' clocks end about 450 ms past the game time. When commits
/// come back they catch up to the paced clock (at most 50 ms of game time a
/// batch, up to three batches a frame) and then run at real time.
///
/// A takeover at any instant cuts a remote survivor at its last frame that
/// ran (its host time there, through its clock as it stands, minus C) and
/// the own seat at the host time its last stepped frame recorded; Fray
/// refuses a correction over 250 ms either way. C is the standby's newest
/// install. So after every frame and every commit each correction must be
/// within the cap.
fn held_clock_cut_stays_in_the_cap(lobby: bool) {
    use twang_session::client::ClientPhase;
    const STALL_MS: u64 = 700;
    const AFTER_MS: u64 = 2000;
    const CAP_MS: i64 = 250;
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    prepare_warm(&mut room, &cfg, &ids, [1, 2]);
    // Play until every clock is synced (and the match runs).
    loop {
        let tick = room.commits + 1;
        room.tick(
            (!lobby && tick == 2).then_some(true),
            !lobby && tick == 10,
        );
        let synced = room
            .humans
            .iter()
            .all(|h| h.client.clock().offset_ms().is_some());
        let playing = room
            .humans
            .iter()
            .all(|h| *h.client.phase() == ClientPhase::Playing);
        if synced && room.commits > 40 && (lobby || playing) {
            break;
        }
        assert!(room.commits < 1000, "never synced (lobby {lobby})");
    }
    assert_eq!(
        room.humans
            .iter()
            .all(|h| *h.client.phase() == ClientPhase::Lobby),
        lobby
    );
    let who = |i: usize| if i == 0 { "the own seat" } else { "a survivor" };
    let check = |room: &ArmedRoom, worst: &mut [(i64, i64); 3], at: &str| {
        let c = room.standby.receipt().logical_ms;
        #[allow(clippy::needless_range_loop)]
        for i in 0..3 {
            let delta = if i == 0 {
                room.stepped_host[0].map(|host| host as i64 - c as i64)
            } else {
                room.ran[i].map(|ran| room.humans[i].client.migration_clock_delta(ran, c))
            };
            let Some(delta) = delta else {
                continue;
            };
            worst[i] = (worst[i].0.min(delta), worst[i].1.max(delta));
            assert!(
                delta.abs() <= CAP_MS,
                "{} (human {i}) {at}: a takeover now would correct {delta} ms (devices {} ms past the game time, C={c}, game {}, lobby {lobby})",
                who(i),
                room.lead,
                room.game(),
            );
        }
    };
    let stall_from = room.client_time();
    let frozen_before = room.frozen_frames.clone();
    let mut worst = [(0i64, 0i64); 3];
    let mut commits_after = 0u64;
    while room.client_time() < stall_from + STALL_MS + AFTER_MS {
        let stalled = room.client_time() + 16 < stall_from + STALL_MS;
        // One frame on the devices' clocks; the paced game clock moves as
        // far, up to the last commit plus 250 ms.
        let committed = room.live.primary().receipt().logical_ms;
        let moved = 16u64.min((committed + migration::MAX_GAME_GAP_MS).saturating_sub(room.game()));
        room.hitch += moved;
        room.lead += 16 - moved;
        room.step_humans(None);
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "admitted route refused: {errors:?}");
        check(&room, &mut worst, "after its frame");
        if stalled {
            continue;
        }
        room.await_intents();
        room.tick_first = room.batches + 1;
        for _ in 0..3 {
            let committed = room.live.primary().receipt().logical_ms;
            let target = room.game();
            if committed >= target {
                break;
            }
            let time = migration::BatchTime::toward(committed, target, target);
            let outputs = room.commit_at(time, false);
            for sent in room.publish(&outputs) {
                assert!(sent.is_ok(), "route publish refused: {sent:?}");
            }
            commits_after += 1;
            check(&room, &mut worst, "after a commit");
        }
        room.apply_outputs();
        check(&room, &mut worst, "after its outputs");
    }
    let frozen: Vec<usize> = (0..3)
        .map(|i| room.frozen_frames[i] - frozen_before[i])
        .collect();
    let offsets: Vec<Option<i64>> = room
        .humans
        .iter()
        .map(|h| h.client.clock().offset_ms())
        .collect();
    assert!(commits_after > 50, "the room stopped committing");
    println!(
        "TWANG HELD CLOCK CUT lobby={lobby} stall_ms={STALL_MS} lead_ms={} correction_min_max={worst:?} frozen_frames={frozen:?} offsets_after={offsets:?} commits_after={commits_after} cap={CAP_MS}",
        room.lead,
    );
}

/// The standby device's own seat is cut at the host time its last stepped
/// frame recorded, not at that frame's local time read through the clock as
/// it stands at the barrier. Mid-match the original's game clock stalls
/// while it keeps committing: no install moves game time on, so the own
/// seat freezes, and the stalled commits carry the pongs of a sync round it
/// opened just before. Each received output runs a whole client frame, so
/// the round completes while the seat is frozen and replaces its clock
/// offset. The original then hangs and the standby takes over. The seat's
/// confirmed correction must be the host time its last stepped frame
/// recorded, minus C, and within the 250 ms cap (not what its frozen local
/// time reads through the moved clock). The protected remote survivors
/// freeze too; a frame they receive once their devices run well past the
/// stalled time must keep each one's correction within the lead bound.
#[test]
fn a_sync_round_completing_while_frozen_does_not_move_the_own_seat_cut() {
    use twang_session::client::ClientPhase;
    let (mut room, _, (cfg, ids, descriptor)) = open_armed_room_with::<3>(false);
    // The remote survivors are protected (prepared standby links), so they
    // freeze on the stall too.
    prepare_warm(&mut room, &cfg, &ids, [1, 2]);
    let svc = {
        let admission = room.admission.check.clone();
        let keys = ids[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let keys = ids[0].keys().clone();
    loop {
        let tick = room.commits + 1;
        room.tick((tick == 2).then_some(true), tick == 10);
        let own = &room.humans[0].client;
        if own.clock().offset_ms().is_some()
            && *own.phase() == ClientPhase::Playing
            && room.commits > 40
        {
            break;
        }
        assert!(room.commits < 1000, "the match never ran");
    }
    // The own seat's last stepped frame: (local time, host time it recorded,
    // clock offset then).
    let offset = |room: &ArmedRoom| room.humans[0].client.clock().offset_ms();
    let mut stepped = (room.client_time(), room.stepped_host[0].unwrap(), offset(&room));
    // The game clock stalls; commits go on. Each remote survivor opens a
    // fresh sync round in the first stalled frame and sends its first ping;
    // then its link stalls, so the pong reaches it only once its device runs
    // well past the lead bound. The own seat opens a fresh sync round in the
    // first stalled frame and sends three of its five pings
    // before it freezes. Its link to the original is slow: what the
    // original sends it arrives only once it is frozen, and each output then
    // runs a whole client frame, which sends the last two pings (`tick`).
    // Their pongs, stamped at the stalled time, come back on the next commit
    // after one frame, the round's quickest samples, and complete the round
    // while the seat is frozen.
    const SLOW_UNTIL: u64 = 176;
    let stalled = room.live.primary().receipt().logical_ms;
    assert_eq!(stalled, room.game());
    for h in &mut room.humans {
        h.client.migration_resync_clock();
    }
    room.idle[0] = true;
    let mut frozen = false;
    loop {
        room.lead += 16;
        let before = room.frozen_frames[0];
        room.step_humans(None);
        if room.lead == 16 {
            room.idle[1] = true;
            room.idle[2] = true;
        }
        // The own seat's frame (`step_humans` skips it while its link is
        // slow).
        let local = room.client_time();
        if room.idle[0] {
            let now = room.now();
            let h = &mut room.humans[0];
            let hands = &mut h.hands;
            let step = h
                .route
                .step(&mut h.client, local, now, |c| {
                    hands.drive(c, local);
                    Ok(())
                })
                .unwrap();
            h.journaled.extend(step.batch.reliable);
            room.frozen_frames[0] += step.frozen as usize;
            if !step.frozen {
                room.ran[0] = Some(local);
                let clock = h.client.clock();
                room.stepped_host[0] = clock.offset_ms().map(|_| clock.host_now(local));
            }
        }
        if room.frozen_frames[0] == before {
            assert!(!frozen, "the own seat unfroze while the game clock was stalled");
            stepped = (local, room.stepped_host[0].unwrap(), offset(&room));
        } else {
            frozen = true;
        }
        room.await_intents();
        room.tick_first = room.batches + 1;
        let time = migration::BatchTime {
            logical_ms: stalled,
            security_ms: stalled,
            held_ms: 0,
        };
        let outputs = room.commit_at(time, false);
        for sent in room.publish(&outputs) {
            assert!(sent.is_ok(), "route publish refused: {sent:?}");
        }
        if room.lead >= SLOW_UNTIL {
            assert!(frozen, "the own seat never froze");
            room.idle[0] = false;
        }
        room.apply_outputs();
        let clock = room.humans[0].client.clock();
        if frozen && !clock.round_open() && clock.offset_ms() != stepped.2 {
            break;
        }
        assert!(
            room.lead < 1000,
            "no sync round completed while the own seat was frozen"
        );
    }
    // The stall goes on until the devices run well past the lead bound,
    // then the remote survivors' links recover. Each frozen survivor runs a
    // client frame for each stalled output it then receives (the held pong
    // first): the lead bound on those frames keeps its correction, read
    // where its latest frame ran, within `MAX_LEAD_MS` of C.
    const RELEASE_AT: u64 = 320;
    let mut released = 0;
    while room.lead < RELEASE_AT + 160 {
        room.lead += 16;
        let before = room.frozen_frames[0];
        room.step_humans(None);
        assert!(
            room.frozen_frames[0] > before,
            "the own seat unfroze while the game clock was stalled"
        );
        room.await_intents();
        room.tick_first = room.batches + 1;
        let time = migration::BatchTime {
            logical_ms: stalled,
            security_ms: stalled,
            held_ms: 0,
        };
        let outputs = room.commit_at(time, false);
        for sent in room.publish(&outputs) {
            assert!(sent.is_ok(), "route publish refused: {sent:?}");
        }
        if room.lead >= RELEASE_AT {
            room.idle[1] = false;
            room.idle[2] = false;
        }
        let ran_before = [room.ran[1], room.ran[2]];
        room.apply_outputs();
        if room.lead < RELEASE_AT {
            continue;
        }
        let c = room.standby.receipt().logical_ms;
        for i in 1..3 {
            let ran = room.ran[i].expect("the survivor ran");
            let delta = room.humans[i].client.migration_clock_delta(ran, c);
            if room.ran[i] != ran_before[i - 1] {
                released += 1;
                println!(
                    "TWANG REMOTE SURVIVOR CUT human={i} ran={ran} c={c} lead={} delta_ms={delta}",
                    room.lead
                );
            }
            assert!(
                delta.abs() <= migration::MAX_LEAD_MS as i64,
                "survivor {i} would correct {delta} ms (devices {} ms past the stalled game time)",
                room.lead
            );
        }
    }
    assert!(released >= 2, "no survivor received a held output");
    assert!(
        room.frozen_frames[1] > 0 && room.frozen_frames[2] > 0,
        "the survivors never froze: {:?}",
        room.frozen_frames
    );
    assert_eq!(room.stepped_host[0], Some(stepped.1));
    let (frozen_local, recorded_host, offset_then) = stepped;
    let offset_now = offset(&room);
    let c_logical = room.standby.receipt().logical_ms;
    assert_eq!(c_logical, stalled);
    let hang_local = room.client_time();
    // Hang the original: nothing polls or commits again.
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        mut humans,
        clock,
        ..
    } = room;
    let hung = (live, network, routes);
    let wall = || clock.now_ms();
    let w_hang = wall();
    let local = |w: u64| hang_local + w.saturating_sub(w_hang);
    let promoted = match promote_on_watch(standby) {
        Ok(promoted) => promoted,
        Err(refused) => panic!("promotion refused: {:?}", refused.error),
    };
    let own_human = humans.remove(0);
    let (_, own_endpoint) = own_human.route.into_parts();
    let mut own = migration::OwnSeat::new(&descriptor, own_human.client, own_endpoint).unwrap();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let t = Instant::now();
    loop {
        let w = wall();
        let phase = links
            .drive(&mut recovery, Some(&mut own), &keys, local(w), w, &svc)
            .unwrap();
        if phase == RecoveryPhase::Ready {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "recovery stalled in {phase:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut barrier = links.barrier(recovery, &keys, wall(), &svc).unwrap();
    // What cutting at the frozen local time, read through the clock as it
    // stands now, would confirm (the rebase replaces the clock).
    let by_clock = own.client().migration_clock_delta(frozen_local, c_logical);
    let w = wall();
    let delta = own
        .ready_at_host(&mut barrier, frozen_local, recorded_host, local(w), w)
        .unwrap();
    println!(
        "TWANG OWN SEAT CUT frozen_local={frozen_local} recorded_host={recorded_host} c={c_logical} offset_at_step={offset_then:?} offset_at_cut={offset_now:?} delta_ms={delta} by_clock_ms={by_clock} cap=250"
    );
    assert_ne!(
        delta, by_clock,
        "the sync round left the clock where the last step read it: nothing tells the two cuts apart"
    );
    assert!(delta.abs() <= 250, "own seat correction {delta} ms");
    drop(hung);
}

/// One survivor's device after the original is dropped: it keeps running
/// frames until it detects the loss (the standby's `Promote` on its prepared
/// link, or `FREEZE_AFTER_MS` without committed progress), then recovers at C.
struct Survivor {
    player: u64,
    client: ClientSession,
    hands: twang_session::BotPlayer,
    waiting: Option<migration::ClientPlayerRoute>,
    recovering: Option<migration::RecoveringPlayer>,
    frames_after_drop: usize,
    last_frame: u64,
    detected_ms: Option<u128>,
    frozen: Option<u64>,
    /// What froze it: `Promote` on the prepared link, or the library's
    /// no-progress rule (with its freeze time minus its last progress, and
    /// minus its previous frame).
    frozen_by: Option<&'static str>,
    freeze_after: Option<(u64, u64)>,
    frozen_sim: f64,
    /// Field time minus match time (ms) at its frozen point.
    frozen_skew: f64,
    bumper_wait: u64,
    applied_at_freeze: u64,
    tail_at_freeze: u64,
    pending_pings: Vec<u32>,
    applied: usize,
    duplicates: usize,
    discarded: usize,
    resumed: Option<(u64, u128)>,
    /// A refused runtime rebase, and whether the client and its bot were
    /// left byte-identical by it.
    paused: Option<(Error, bool)>,
}

/// `Takeover::Backwards` after the barrier. The own seat's `Resume` reads a
/// local time before its frozen point, and so does survivor B's (its step
/// after the cut). Fray's cap passed for both, so Twang's own bot check
/// refuses: each stays paused with the diagnostic, its client and bot
/// byte-identical, and neither a later step, a good clock, `into_resumed` nor
/// `into_successor` gets past it. Survivor A resumes normally.
#[allow(clippy::too_many_arguments)]
fn backwards_resume(
    mut survivors: Vec<Survivor>,
    mut own: migration::OwnSeat,
    mut own_hands: twang_session::BotPlayer,
    own_frozen: u64,
    own_resume_local: u64,
    c_logical: u64,
    links: migration::SurvivorLinks,
    successor: decented_net::migration::SuccessorActor,
    keys: decented_net::Keys,
    mut step_survivors: impl FnMut(&mut Vec<Survivor>, [bool; 2]),
    local: impl Fn(u64) -> u64,
    wall: impl Fn() -> u64,
) {
    let expected = Error::Invalid("migration bot clock ran backwards");
    let state = |client: &ClientSession, hands: &twang_session::BotPlayer| {
        (
            bincode::serialize(client).unwrap(),
            bincode::serialize(hands).unwrap(),
        )
    };
    let before = state(own.client(), &own_hands);
    let own_error = own
        .resumed(c_logical, own_frozen - 1, Some(&mut own_hands))
        .err();
    assert_eq!(own_error.as_ref(), Some(&expected));
    let own_untouched = before == state(own.client(), &own_hands);
    assert!(
        own_untouched,
        "a refused own-seat rebase changed its client or bot"
    );
    assert_eq!(own.paused(), Some(&expected));
    let own_again = own
        .resumed(c_logical, own_resume_local, Some(&mut own_hands))
        .err();
    assert_eq!(
        own_again.as_ref(),
        Some(&expected),
        "a paused own seat resumed"
    );
    let t = Instant::now();
    while survivors[0].resumed.is_none() || survivors[1].paused.is_none() {
        step_survivors(&mut survivors, [false, false]);
        bounded(t);
    }
    let s = &mut survivors[1];
    let (error, untouched) = s.paused.clone().unwrap();
    assert_eq!(error, expected);
    assert!(untouched, "a refused rebase changed the client or its bot");
    let rec = s.recovering.as_mut().unwrap();
    let delta = rec.clock_delta().unwrap();
    assert!(delta.abs() <= 250, "{delta}");
    assert_eq!(rec.paused(), Some(&expected));
    let w = wall();
    let again = rec
        .step(&mut s.client, Some(&mut s.hands), local(w), w)
        .err();
    assert_eq!(
        again.as_ref(),
        Some(&expected),
        "a paused survivor stepped on"
    );
    let resumed = s.recovering.take().unwrap().into_resumed().err();
    assert_eq!(
        resumed.as_ref(),
        Some(&expected),
        "a paused survivor resumed"
    );
    let live = links.into_successor(successor, Some(own), None, keys).err();
    assert_eq!(
        live.as_ref(),
        Some(&expected),
        "a paused own seat joined the successor"
    );
    println!(
        "TWANG SURVIVOR CLOCK BACKWARDS cut_delta={delta} paused={error:?} untouched={untouched} step_after={again:?} into_resumed={resumed:?} own_paused={own_error:?} own_untouched={own_untouched} own_resume_again={own_again:?} into_successor={live:?}"
    );
}

/// How long `Skewed` survivor B runs frames past its freeze.
const SKEW_MS: u64 = 300;

/// A client's field time minus its match time, in ms, at local time `local`.
fn field_skew_ms(client: &ClientSession, local: u64) -> f64 {
    let field = client.sim().map_or(0.0, |f| f.time()) * 1000.0;
    field - client.match_time_ms(local).unwrap() as f64
}

/// Two remote survivors (real `PlayerEndpoint`s on admitted, session-bound
/// QUIC), the standby device's own seat, a third remote human, the
/// original's host-player seat and three bots are in play with balls. The
/// two survivors prepared control links to the standby while armed. The
/// original's runtime, listener and every link are dropped mid-match; the
/// standby promotes on its own watch and the survivors recover over their
/// prepared links at frozen C. The third human (no prepared link) and the
/// original's seat are absent and depart after the drain.
/// The original hangs (no close): its runtime, listener and links stay up but
/// it never polls again. `Takeover::Missing`: survivor B proves its cut and
/// then never answers, so recovery stays paused until the deadline and then
/// fails. Otherwise the successor plays on after `Resume` (see
/// [`successor_play`]).
fn survivor_takeover(mode: Takeover) {
    let missing = mode == Takeover::Missing;
    let skewed = mode == Takeover::Skewed;
    let backwards = mode == Takeover::Backwards;
    use twang_session::proto::{decode, ToClient, ToHost};
    // The original phone host's own player plays too, on its self route.
    let (mut room, _, (cfg, ids, descriptor)) = open_armed_room_own::<4>(false, true);
    let root = room.root.clone();
    let code = room.network.lock().unwrap().code().unwrap().to_owned();
    let svc = {
        let admission = room.admission.check.clone();
        let keys = ids[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let (a, b, absent_i) = (1usize, 2usize, 3usize);
    let standby_at = {
        let (addr, token) = room.standby.control_listener().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())),
            token,
            root.standby,
        )
    };
    let warm_binding = session_binding(&root, 0, LinkRole::ControlPlayer, LinkRole::Standby);
    let warm_attempts = prepare_warm(&mut room, &cfg, &ids, [a, b]);
    let rejoin_attempts = room.join_attempts.clone();
    let player = |room: &ArmedRoom, i: usize| room.humans[i].player;
    let ping_of = |bytes: &[u8]| match decode::<ToHost>(bytes) {
        Ok(ToHost::Ping { id, .. }) => Some(id),
        _ => None,
    };

    // Play until balls are in play and B's frame sent a ping; then B's
    // device stalls (no frame, nothing applied) while the room commits on,
    // until C carries reliable outputs B never applied and A's ACK of C's
    // outputs is not yet committed.
    // A's ping round must still be open at C (`ClockSync` sends five pings
    // 40 ms apart, ids counting up), so A's next frames carry a ping that is
    // in flight at C.
    let mut idle_since = 0;
    loop {
        let tick = room.commits + 1;
        let journaled = room.humans[b].journaled.len();
        let journaled_a = room.humans[a].journaled.len();
        room.tick((tick == 2).then_some(true), tick == 10);
        let a_round_open = room.humans[a].journaled[journaled_a..]
            .iter()
            .filter_map(|(_, bytes)| ping_of(bytes))
            .next_back()
            .is_some_and(|id| id % 5 != 4);
        let balls = room.live.authority().phase() == twang_session::HostPhase::Playing
            && room
                .live
                .authority()
                .ledger()
                .iter()
                .any(|(_, s)| matches!(s, BallState::OnField(_)));
        let pinged = room.humans[b].journaled[journaled..]
            .iter()
            .any(|(_, bytes)| ping_of(bytes).is_some());
        if !room.idle[b] && balls && pinged {
            room.idle[b] = true;
            idle_since = room.commits;
        }
        // A protected client freezes after `FREEZE_AFTER_MS` without fresh
        // progress, so B's stall (and any quiet spell) stays short enough
        // that both still run their drop frames: un-idle B to catch up. The
        // stall is bounded to three commits and the freshness margin is two
        // frames, both sized for the 100 ms freeze (they were 6 commits and
        // four frames at 200 ms).
        let fresh = |room: &ArmedRoom, i: usize| {
            room.humans[i]
                .route
                .last_progress()
                .is_some_and(|p| room.game() + 2 * 16 < p + migration::FREEZE_AFTER_MS)
        };
        if room.idle[b] && room.commits - idle_since > 3 {
            room.idle[b] = false;
        }
        if room.idle[b] && fresh(&room, a) && fresh(&room, b) {
            let pb = player(&room, b);
            let applied_b = room.humans[b].route.endpoint().journals().0.applied();
            let b_unapplied =
                room.live.primary().output_ceiling(pb, Delivery::Reliable) > applied_b;
            let pa = player(&room, a);
            let a_ack =
                room.humans[a].route.endpoint().journals().0.applied() > room.mark(pa).output_ack;
            if b_unapplied && a_ack && a_round_open {
                break;
            }
        }
        assert!(
            room.commits < 1600,
            "no in-play commit with outputs in flight"
        );
    }
    // Term 0 through the countdown and play: the standby's per-install
    // certificates keep both protected survivors fresh, so none froze.
    assert_eq!(
        [room.frozen_frames[a], room.frozen_frames[b]],
        [0, 0],
        "a protected survivor froze in healthy term-0 play"
    );
    // Nor did the standby device's own seat, fed the standby's installs.
    assert_eq!(
        room.frozen_frames[0], 0,
        "the own seat froze in healthy term-0 play"
    );
    assert!(room.standby.certificates_sent > 0);
    let term0_certificates = room.standby.certificates_sent;
    let c_receipt = room.standby.receipt().clone();
    let c_logical = c_receipt.logical_ms;
    assert_eq!(c_receipt, *room.live.primary().receipt());
    let c_session = SessionImage::decode(&root, room.standby.image()).unwrap();
    let c_runner = migration::committed_runner(&root, room.standby.image(), svc()).unwrap();
    let c_violations = c_runner.authority.violations().1;
    let c_humans = c_runner.authority.human_count();
    let mark_c = |p: u64| {
        c_receipt
            .watermarks
            .iter()
            .find(|m| m.player == p)
            .unwrap()
            .clone()
    };
    let survivor_ids = [player(&room, a), player(&room, b)];
    let absent = player(&room, absent_i);
    let original_player = root
        .members
        .iter()
        .find(|m| m.key == Some(root.host))
        .unwrap()
        .player;
    let ack_in_flight =
        room.humans[a].route.endpoint().journals().0.applied() > mark_c(survivor_ids[0]).output_ack;
    let outputs_in_flight = room
        .live
        .primary()
        .output_ceiling(survivor_ids[1], Delivery::Reliable)
        > room.humans[b].route.endpoint().journals().0.applied();
    // The host's own player played through its self route in term 0.
    let host_term0 = {
        let o = room.own.as_ref().unwrap();
        assert_eq!(o.player, original_player);
        assert!(o.route.failure().is_none());
        (o.journaled.len(), o.applied, o.duplicates)
    };
    assert!(host_term0.0 > 0 && host_term0.1 > 0 && host_term0.2 == 0);

    // The standby device's own player taps Ready once more after C: an
    // intent journaled on its real endpoint and in flight at the hang.
    {
        let now = room.now();
        let local = room.game() + 16;
        let h = &mut room.humans[0];
        let hands = &mut h.hands;
        let step = h
            .route
            .step(&mut h.client, local, now, |c| {
                c.set_ready(true);
                hands.drive(c, local);
                Ok(())
            })
            .unwrap();
        assert!(!step.batch.reliable.is_empty(), "no own-seat drop intent");
    }
    let own_seat_player = room.humans[0].player;
    let own_tail_at_drop = room.humans[0].route.endpoint().journals().1.tail();
    let own_in_flight = own_tail_at_drop - mark_c(own_seat_player).input;
    assert!(own_in_flight > 0, "no own-seat intent in flight at C");

    // The drop frames: both survivors tap Ready (a reliable intent with no
    // in-match effect) in the first, and run on until A's open round sends
    // its next ping (at most three 16 ms frames); nothing reaches a commit.
    // The own seat's drop frame ran at C + 16.
    let own_drop_frame = room.game() + 16;
    let mut drop_local = room.game();
    for frame in 0.. {
        assert!(frame < 4, "A's open ping round sent no ping");
        drop_local += 16;
        let mut a_pinged = false;
        for i in [a, b] {
            let now = room.now();
            let h = &mut room.humans[i];
            let hands = &mut h.hands;
            let step = h
                .route
                .step(&mut h.client, drop_local, now, |c| {
                    if frame == 0 {
                        c.set_ready(true);
                    }
                    hands.drive(c, drop_local);
                    Ok(())
                })
                .unwrap();
            assert!(!step.frozen, "survivor {i} froze before the hang");
            if frame == 0 {
                assert!(!step.batch.reliable.is_empty(), "no drop-frame intent");
            }
            a_pinged |= i == a
                && step
                    .batch
                    .reliable
                    .iter()
                    .any(|(_, w)| ping_of(w).is_some());
        }
        if a_pinged {
            break;
        }
    }
    let drop_local = drop_local;

    // B's actual cut at the drop: what a genuine proof from B carries.
    let b_cut = {
        let (delivery, intents) = room.humans[b].route.endpoint().journals();
        (delivery.applied(), intents.tail())
    };

    // Hang the original: its runtime, its player listener and every route
    // stay up (no close), but nothing polls or commits again.
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        humans,
        own: host_own,
        clock,
        installed_wall,
        ..
    } = room;
    let drop_at = Instant::now();
    // The host's own player hangs with the original that runs it.
    let hung = (routes, live, network, host_own);
    let wall = || clock.now_ms();
    let w_drop = wall();
    let local = |w: u64| drop_local + w.saturating_sub(w_drop);
    let mut humans: Vec<Option<Human>> = humans.into_iter().map(Some).collect();
    // The standby device's own seat frames on after the hang like the
    // survivors, until its client rule freezes it (`FREEZE_AFTER_MS` without
    // committed progress: the standby's own installs, which stopped at C) or
    // the standby promotes.
    let own_human = humans[0].take().unwrap();
    let mut own_hands = own_human.hands;
    let mut own_client = own_human.client;
    let mut own_route = own_human.route;
    let mut own_last = own_drop_frame;
    // The own seat shares the standby's device clock: its local time runs on
    // in real time from its last progress (C's install, or earlier), as the
    // standby's watch does from that install. (`local` would stop it for the
    // real time spent between C and the drop, which a loaded machine
    // stretches towards the whole watch.)
    let own_progress = own_route.last_progress().unwrap();
    let installed_wall = installed_wall.unwrap();
    let own_clock = |w: u64| own_progress + w.saturating_sub(installed_wall);
    let mut own_frames_after_drop = 0usize;
    let mut survivors: Vec<Survivor> = [a, b]
        .map(|i| {
            let h = humans[i].take().unwrap();
            Survivor {
                player: h.player,
                client: h.client,
                hands: h.hands,
                waiting: Some(h.route),
                recovering: None,
                frames_after_drop: 0,
                last_frame: drop_local,
                detected_ms: None,
                frozen: None,
                frozen_by: None,
                freeze_after: None,
                frozen_sim: 0.0,
                frozen_skew: 0.0,
                bumper_wait: 0,
                applied_at_freeze: 0,
                tail_at_freeze: 0,
                pending_pings: vec![],
                applied: 0,
                duplicates: 0,
                discarded: 0,
                resumed: None,
                paused: None,
            }
        })
        .into();
    // Each survivor runs frames until it detects the loss: `Promote` on its
    // prepared link, or the library's freeze after `FREEZE_AFTER_MS` without
    // committed progress (then it keeps watching, running no client step).
    // Recovery steps (survivors') and own-seat replays (the standby's) that
    // ran with the client's host trust already on the standby key, before
    // `Resume`: the handoff happens at the start of recovery, not later.
    let handed_steps = std::cell::Cell::new(0u32);
    let handed_replays = std::cell::Cell::new(0u32);
    let step_survivors = |survivors: &mut Vec<Survivor>, hold: [bool; 2]| {
        let w = wall();
        for (r, s) in survivors.iter_mut().enumerate() {
            if hold[r] {
                continue;
            }
            if let Some(route) = s.waiting.as_mut() {
                let promotion = route.watch_standby(w).unwrap();
                if promotion.is_none() && s.frozen.is_none() {
                    let (hands, now) = (&mut s.hands, local(w));
                    let step = route
                        .step(&mut s.client, now, w, |c| {
                            hands.drive(c, now);
                            Ok(())
                        })
                        .unwrap();
                    if !step.frozen {
                        s.frames_after_drop += 1;
                        s.last_frame = now;
                    } else {
                        // No committed progress for `FREEZE_AFTER_MS`.
                        s.frozen = Some(s.last_frame);
                        s.frozen_by = Some("no progress");
                        let at = route.frozen_at().unwrap();
                        s.freeze_after =
                            Some((at - route.last_progress().unwrap(), at - s.last_frame));
                        s.detected_ms = Some(drop_at.elapsed().as_millis());
                    }
                }
                // `Skewed`: when B reads `Promote`, its device clock jumps
                // `SKEW_MS` ahead and its app runs one more frame there,
                // exactly `SKEW_MS` past its frozen point, then recovers at
                // once (inside Fray's collection window, whatever the loop's
                // cadence). Its later steps stay on that jumped clock
                // (`local(w) + SKEW_MS`), so its local time never runs back.
                if promotion.is_some() && skewed && r == 1 {
                    let frozen = *s.frozen.get_or_insert(s.last_frame);
                    s.client.update(frozen + SKEW_MS);
                }
                if let Some(promotion) = promotion {
                    let route = s.waiting.take().unwrap();
                    let (delivery, intents) = route.endpoint().journals();
                    let handled = mark_c(s.player).input;
                    s.applied_at_freeze = delivery.applied();
                    s.tail_at_freeze = intents.tail();
                    s.pending_pings = intents
                        .pending()
                        .filter(|(n, _)| *n > handled)
                        .filter_map(|(_, bytes)| ping_of(bytes))
                        .collect();
                    s.frozen_sim = s.client.sim().map_or(0.0, |f| f.time());
                    s.frozen_by.get_or_insert("promote");
                    let last = *s.frozen.get_or_insert(s.last_frame);
                    s.detected_ms.get_or_insert(drop_at.elapsed().as_millis());
                    s.bumper_wait = s.hands.bumper_wait_ms(last);
                    s.frozen_skew = field_skew_ms(&s.client, last);
                    s.recovering = Some(route.recover(&s.client, promotion, w).unwrap());
                }
            }
            if let Some(rec) = s.recovering.as_mut() {
                if s.paused.is_some() {
                    continue;
                }
                let state = |client: &ClientSession, hands: &twang_session::BotPlayer| {
                    (
                        bincode::serialize(client).unwrap(),
                        bincode::serialize(hands).unwrap(),
                    )
                };
                let before = (skewed || backwards).then(|| state(&s.client, &s.hands));
                // `Backwards`: after its final cut, B's device clock reads
                // before its frozen point.
                let lt = if backwards && r == 1 && rec.clock_delta().is_some() {
                    rec.frozen_local() - 1
                } else if skewed && r == 1 {
                    local(w) + SKEW_MS
                } else {
                    local(w)
                };
                let step = match rec.step(&mut s.client, Some(&mut s.hands), lt, w) {
                    Ok(step) => step,
                    Err(error) if skewed || backwards => {
                        let untouched = before == Some(state(&s.client, &s.hands));
                        s.paused = Some((error, untouched));
                        continue;
                    }
                    Err(error) => panic!("survivor {r} recovery step: {error:?}"),
                };
                s.applied += step.applied;
                s.duplicates += step.duplicates;
                s.discarded += step.views_discarded;
                if !step.resumed {
                    assert_eq!(
                        (s.client.host_key(), s.client.host_identity().is_none()),
                        (Some(root.standby), true),
                        "survivor {r} recovers under the original host's trust"
                    );
                    handed_steps.set(handed_steps.get() + 1);
                }
                if step.resumed {
                    s.resumed = Some((local(w), drop_at.elapsed().as_millis()));
                }
            }
        }
    };
    // The standby promotes on its own watch (or the original's confirmed
    // transport close), on real time; survivors play on meanwhile.
    let mut standby = Some(standby);
    let (promoted, promote_now) = loop {
        let now = wall();
        match standby.take().unwrap().promote() {
            Ok(promoted) => break (promoted, now),
            Err(refused) => {
                assert!(matches!(refused.error, Error::Stale), "{:?}", refused.error);
                let mut s = *refused.standby.unwrap();
                for receipt in s.poll().unwrap() {
                    own_route
                        .note_standby_install(&receipt, own_clock(now))
                        .unwrap();
                }
                standby = Some(s);
            }
        }
        step_survivors(&mut survivors, [false, false]);
        let l = own_clock(now);
        // Framed on every loop pass, as the survivors are, so its freeze
        // lands on its client's rule rather than on a frame boundary.
        if own_route.frozen_at().is_none() && l > own_last {
            let hands = &mut own_hands;
            let step = own_route
                .step(&mut own_client, l, now, |c| {
                    hands.drive(c, l);
                    Ok(())
                })
                .unwrap();
            if !step.frozen {
                own_last = l;
                own_frames_after_drop += 1;
            }
        }
        assert!(wall() - w_drop < 2000, "standby did not promote");
        std::thread::sleep(Duration::from_millis(1));
    };
    // The promoting pass breaks before the own seat's frame, which every
    // other pass runs right after the standby's look. It gets that frame
    // here, at the promotion instant, so a slow pass under load cannot skip
    // the frame on which its rule falls due. If it is not stale even now,
    // the promotion really did come first, and the check below fails.
    let l = own_clock(promote_now);
    if own_route.frozen_at().is_none() && l > own_last {
        let hands = &mut own_hands;
        let step = own_route
            .step(&mut own_client, l, promote_now, |c| {
                hands.drive(c, l);
                Ok(())
            })
            .unwrap();
        if !step.frozen {
            own_last = l;
            own_frames_after_drop += 1;
        }
    }
    let promote_ms = drop_at.elapsed().as_millis();
    // The own seat's frozen point is its last stepped frame (the frame time a
    // remote survivor's recovery takes its correction from).
    let own_frozen = own_last;
    let own_bumper_wait = own_hands.bumper_wait_ms(own_frozen);
    let own_frozen_skew = field_skew_ms(&own_client, own_frozen);
    let own_frozen_by = if own_route.frozen_at().is_some() {
        "no progress"
    } else {
        "promote"
    };
    // Freeze time minus last progress, and minus its previous frame.
    let own_freeze_after = own_route
        .frozen_at()
        .map(|at| (at - own_route.last_progress().unwrap(), at - own_last));
    let own_tail = own_route.endpoint().journals().1.tail();
    assert!(own_tail >= own_tail_at_drop);
    let (_, own_endpoint) = own_route.into_parts();
    let trigger = if promoted.original() == migration::OriginalLink::Left {
        "transport_close"
    } else {
        "watch"
    };
    let keys = ids[0].keys().clone();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let mut routed: Vec<u64> = links.players().collect();
    routed.sort();
    let mut expected = survivor_ids.to_vec();
    expected.sort();
    assert_eq!(routed, expected, "every prepared link is routed");
    let mut own = migration::OwnSeat::new(&descriptor, own_client, own_endpoint).unwrap();
    let successor_host = migration::start_resume_host(
        &cfg,
        &ids[0],
        "Resumed",
        &code,
        descriptor.clone(),
        recovery.promotion().clone(),
    )
    .unwrap();
    // The own seat's device runs on the same local clock as its frames.
    let own_local = own_clock;

    let mut term1: std::collections::BTreeMap<(u64, u64), Vec<u8>> = Default::default();
    let mut refusals: Option<[bool; 3]> = None;
    let mut other_connection: Option<bool> = None;
    let mut stalled = false;
    let mut paused_phases = BTreeSet::new();
    let failure = loop {
        let w = wall();
        let a_ok = links.accepted(survivor_ids[0]);
        let pending = |links: &migration::SurvivorLinks, i: usize| {
            links.challenge_of(survivor_ids[i]).is_some() && !links.accepted(survivor_ids[i])
        };
        // Hold A until a proof bound to B's connection has been offered on
        // A's link while A's own challenge is still pending; hold B until
        // every refusal check has run.
        let hold_a = !missing && other_connection.is_none() && pending(&links, 0);
        let hold_b =
            refusals.is_none() && !missing && links.challenge_of(survivor_ids[1]).is_some();
        step_survivors(&mut survivors, [hold_a, hold_b || stalled]);
        if hold_a && pending(&links, 1) {
            // Both challenges are pending. B's genuine proof (B's challenge,
            // B's connection, B's real cut) arrives on A's link: refused by
            // the connection's player and TLS binding, not as stale, and A's
            // challenge stays open for A's own proof.
            let challenge = links.challenge_of(survivor_ids[1]).unwrap().clone();
            let forged = ResumeProof::sign(
                &root,
                &challenge,
                challenge.tls,
                b_cut.0,
                b_cut.1,
                1 << 40,
                ids[b].keys(),
            )
            .unwrap()
            .encode(&root)
            .unwrap();
            let other = links.offer_proof(&mut recovery, survivor_ids[0], &forged, &keys, w);
            let check = other == Ok(false)
                && links.last_refusal() == Some(&Error::Unauthorized)
                && pending(&links, 0)
                && pending(&links, 1);
            assert!(
                check,
                "a proof bound to another connection was accepted: {other:?} {:?}",
                links.last_refusal()
            );
            other_connection = Some(check);
        }
        if !missing && refusals.is_none() && a_ok && hold_b {
            // B's challenge is still pending on B's own connection.
            let (conn_a, tls_a, _) = links.link_of(survivor_ids[0]).unwrap();
            let wrong_key = recovery.challenge(
                conn_a,
                tls_a,
                survivor_ids[0],
                ids[b].pubkey().to_bytes(),
                &keys,
                w,
            );
            let replay = links.proof_of(survivor_ids[0]).unwrap().to_vec();
            let replayed = links.offer_proof(&mut recovery, survivor_ids[0], &replay, &keys, w);
            let checks = [
                wrong_key.err() == Some(Error::Unauthorized),
                replayed == Ok(false),
                other_connection == Some(true),
            ];
            assert!(checks[0], "wrong key");
            assert!(checks[1], "a replayed proof was accepted");
            assert!(checks[2], "the other-connection proof was not offered");
            assert!(!links.accepted(survivor_ids[1]) && links.accepted(survivor_ids[0]));
            refusals = Some(checks);
        }
        // A drive that starts in `Replay` or `Draining` replays the own seat.
        let replaying = matches!(recovery.phase(), RecoveryPhase::Replay | RecoveryPhase::Draining);
        let phase = links.drive(&mut recovery, Some(&mut own), &keys, own_local(w), w, &svc);
        if missing && links.accepted(survivor_ids[1]) {
            stalled = true;
        }
        let phase = match phase {
            Ok(phase) => phase,
            Err(error) => break Some(error),
        };
        if replaying {
            assert_eq!(
                own.client().host_key(),
                Some(root.standby),
                "the own seat replays under the original host's trust"
            );
            handed_replays.set(handed_replays.get() + 1);
        }
        if matches!(phase, RecoveryPhase::Replay | RecoveryPhase::Draining) {
            for record in recovery.replay().unwrap() {
                if record.receipt.term == 1 && record.output.delivery == Delivery::Reliable {
                    term1.insert(
                        (record.output.recipient, record.output.sequence),
                        record.output.bytes.clone(),
                    );
                }
            }
        }
        if phase == RecoveryPhase::Ready {
            break None;
        }
        if missing && stalled {
            paused_phases.insert(format!("{phase:?}"));
            if wall() - w_drop > 900 {
                // Nothing arrives: run the recovery clock to the deadline.
                let late = links.drive(
                    &mut recovery,
                    Some(&mut own),
                    &keys,
                    own_local(w),
                    w + 5000,
                    &svc,
                );
                break late.err();
            }
        }
        assert!(wall() - w_drop < 5000, "recovery stalled in {phase:?}");
        std::thread::sleep(Duration::from_millis(1));
    };
    let history = |recovery: &Recovery, p: u64| {
        SessionImage::decode(&root, recovery.sequencer().image())
            .unwrap()
            .inputs[&p]
            .handled()
    };
    if missing {
        let error = failure.expect("recovery did not fail at the deadline");
        assert_eq!(error, Error::Invalid("recovery deadline"));
        assert_eq!(recovery.phase(), RecoveryPhase::Failed);
        let receipt = recovery.sequencer().receipt().clone();
        let drained: Vec<u64> = [survivor_ids[0], survivor_ids[1], own.player()]
            .into_iter()
            .filter(|p| history(&recovery, *p) != mark_c(*p).input)
            .collect();
        assert!(drained.is_empty(), "a sealed drain ran: {drained:?}");
        let retired: Vec<u64> = receipt
            .watermarks
            .iter()
            .filter(|m| m.retired)
            .map(|m| m.player)
            .collect();
        assert!(retired.is_empty(), "a departure ran: {retired:?}");
        let members = SessionImage::decode(&root, recovery.sequencer().image())
            .unwrap()
            .members;
        let seats_unchanged = members == c_session.members;
        assert!(seats_unchanged, "a seat changed");
        assert!(!links.accepted(absent));
        println!(
            "TWANG SURVIVOR MISSING RECORD paused_in={paused_phases:?} reason={error:?} phase={:?} drains={} departures={} seats_unchanged={seats_unchanged} absent_reclaimed={} receipt_index={}",
            recovery.phase(),
            drained.len(),
            retired.len(),
            links.accepted(absent),
            receipt.index
        );
        return;
    }
    assert!(failure.is_none(), "recovery failed: {failure:?}");
    let ready_ms = drop_at.elapsed().as_millis();

    // A late absent client: its prepared link only arrives now. It is never
    // challenged, cannot be, and gets no final cut.
    let late = dial(
        &cfg,
        &ids[absent_i],
        &standby_at,
        warm_binding.clone(),
        || {},
    )
    .unwrap();
    let t = Instant::now();
    while links.link_of(absent).is_none() {
        let w = wall();
        links
            .drive(&mut recovery, Some(&mut own), &keys, own_local(w), w, &svc)
            .unwrap();
        bounded(t);
    }
    let (conn3, tls3, key3) = links.link_of(absent).unwrap();
    let late_challenge = recovery.challenge(conn3, tls3, absent, key3, &keys, wall());
    assert!(late_challenge.is_err(), "late absent client challenged");

    // Final barrier: bots, the own seat and each survivor's final cut and
    // clock correction; then Resume.
    let mut barrier = links.barrier(recovery, &keys, wall(), &svc).unwrap();
    let late_cut = barrier.issue(absent, tls3, &keys, wall());
    let late_cut_refused = late_cut.err() == Some(Error::Unauthorized);
    assert!(late_cut_refused, "late absent client got a cut");
    let w = wall();
    let own_delta = own
        .ready(&mut barrier, own_frozen, own_local(w), w)
        .unwrap();
    let t = Instant::now();
    loop {
        step_survivors(&mut survivors, [false, false]);
        if skewed && survivors[1].paused.is_some() {
            break;
        }
        if links.drive_barrier(&mut barrier, wall()).unwrap() {
            break;
        }
        bounded(t);
    }
    if skewed {
        // B's correction (measured from its frozen point to C, as for every
        // survivor) is over the cap. The runtime rebase at its final cut
        // refused it before any change: B is paused with the diagnostic, its
        // client and bot byte-identical, and it cannot step on or resume.
        let s = &mut survivors[1];
        let (error, untouched) = s.paused.clone().unwrap();
        let rec = s.recovering.as_mut().unwrap();
        let delta = rec.frozen_delta();
        assert!(
            delta > 250,
            "skewed correction {delta} ms is within the cap"
        );
        assert_eq!(error, Error::Bounds);
        assert!(untouched, "a refused rebase changed the client or its bot");
        assert_eq!(rec.paused(), Some(&Error::Bounds));
        assert_eq!(rec.clock_delta(), None);
        let w = wall();
        let again = rec
            .step(&mut s.client, Some(&mut s.hands), local(w) + SKEW_MS, w)
            .err();
        assert_eq!(again, Some(Error::Bounds), "a paused survivor stepped on");
        let resumed = s.recovering.take().unwrap().into_resumed().err();
        assert_eq!(resumed, Some(Error::Bounds), "a paused survivor resumed");
        println!(
            "TWANG SURVIVOR CLOCK CAP skewed_delta={delta} cap=250 paused={error:?} untouched={untouched} step_after={again:?} into_resumed={resumed:?}"
        );
        return;
    }
    let (successor, resume) = links.resume(barrier, &keys, wall()).unwrap();
    let w = wall();
    let own_resume_local = own_local(w);
    if backwards {
        backwards_resume(
            survivors,
            own,
            own_hands,
            own_frozen,
            own_resume_local,
            c_logical,
            links,
            successor,
            keys,
            step_survivors,
            local,
            wall,
        );
        return;
    }
    own.resumed(c_logical, own_resume_local, Some(&mut own_hands))
        .unwrap();
    let t = Instant::now();
    while survivors.iter().any(|s| s.resumed.is_none()) {
        step_survivors(&mut survivors, [false, false]);
        bounded(t);
    }
    // The runtime `Resume` rebased each device's own bot: its ghost-bumper
    // timer keeps its remaining wait and its frame baseline is `Resume`.
    let mut bot_timers_kept = own_hands.bumper_wait_ms(own_resume_local) == own_bumper_wait
        && own_hands.last_frame() == Some(own_resume_local);
    for s in &survivors {
        let (resume_local, _) = s.resumed.unwrap();
        bot_timers_kept &= s.hands.bumper_wait_ms(resume_local) == s.bumper_wait
            && s.hands.last_frame() == Some(resume_local);
    }
    assert!(bot_timers_kept, "a device bot was not rebased at Resume");
    // Game time after the runtime rebase: each survivor's host clock reads C
    // at `Resume`, and its field (which also ran through the countdown) sits
    // at C's game time to within one frame: it keeps the field-to-match
    // offset of its frozen point, so the correction measured there (`delta`)
    // is gone.
    const FRAME_MS: f64 = 16.0;
    let countdown = twang_session::host::COUNTDOWN_MS as f64;
    let mut aligned = vec![];
    for s in &survivors {
        let (resume_local, _) = s.resumed.unwrap();
        let skew = field_skew_ms(&s.client, resume_local);
        assert_eq!(s.client.clock().host_now(resume_local), c_logical);
        assert!(
            (skew - s.frozen_skew).abs() <= FRAME_MS && (skew - countdown).abs() <= FRAME_MS,
            "survivor {} field {skew} ms vs match time at C (frozen {})",
            s.player,
            s.frozen_skew
        );
        aligned.push((s.frozen_skew.round() as i64, skew.round() as i64));
    }
    let own_skew = field_skew_ms(own.client(), own_resume_local);
    assert_eq!(own.client().clock().host_now(own_resume_local), c_logical);
    assert!(
        (own_skew - own_frozen_skew).abs() <= FRAME_MS && (own_skew - countdown).abs() <= FRAME_MS,
        "own seat field {own_skew} ms vs match time at C (frozen {own_frozen_skew})"
    );
    println!(
        "TWANG SURVIVOR GAME TIME AT C field_minus_match_ms(frozen, resumed)={aligned:?} own=({}, {}) frame_ms={FRAME_MS}",
        own_frozen_skew.round(),
        own_skew.round()
    );

    // Same session, code and match, term 1, still at C.
    let image = SessionImage::decode(&root, successor.image()).unwrap();
    assert_eq!(successor.receipt().term, 1);
    assert_eq!(successor.receipt().logical_ms, c_logical);
    assert_eq!(image.logical_ms, c_logical);
    assert_eq!(image.match_id, c_session.match_id);
    let mut successor_host = successor_host;
    let t = Instant::now();
    while !successor_host.is_ready() {
        assert!(
            successor_host.poll().is_none(),
            "no peer before the room opens"
        );
        bounded(t);
    }
    assert_eq!(successor_host.code(), Some(code.as_str()));
    let resume_open = successor_host.handle().unwrap().is_open();
    let mut deltas = vec![];
    let mut pongs_once = true;
    let mut thumbnails_cleared = true;
    let mut clock_at_c = true;
    let mut field_rebased = true;
    let mut resumed_routes = vec![];
    let mut kept = vec![];
    let mut clock_report = vec![];
    for s in survivors {
        let p = s.player;
        let rec = s.recovering.unwrap();
        let delta = rec.clock_delta().unwrap();
        assert_eq!(delta, rec.frozen_delta());
        deltas.push(delta);
        let (resume_local, _) = s.resumed.unwrap();
        clock_at_c &= s.client.clock().host_now(resume_local) == c_logical;
        thumbnails_cleared &= s.client.snapshots().is_empty();
        let sim = s.client.sim().map_or(0.0, |f| f.time());
        field_rebased &= (sim - (s.frozen_sim - delta as f64 / 1000.0)).abs() < 1e-9;
        let route = rec.into_resumed().unwrap();
        assert_eq!(
            image.inputs[&p].handled(),
            s.tail_at_freeze,
            "survivor {p} drain"
        );
        let (delivery, intents) = route.endpoint().journals();
        assert_eq!(
            (intents.tail(), intents.acknowledged()),
            (s.tail_at_freeze, s.tail_at_freeze)
        );
        let ceiling = successor.primary().output_ceiling(p, Delivery::Reliable);
        assert_eq!(
            delivery.applied(),
            ceiling,
            "survivor {p} applied every output"
        );
        assert_eq!(
            s.applied as u64,
            ceiling - s.applied_at_freeze,
            "survivor {p} applied once"
        );
        assert_eq!(
            s.duplicates, 0,
            "survivor {p}: replay starts above its proven applied count"
        );
        let cut = resume.cuts.iter().find(|c| c.player == p).unwrap();
        assert_eq!(
            (cut.input, cut.output, cut.clock_delta),
            (s.tail_at_freeze, ceiling, delta)
        );
        for id in &s.pending_pings {
            let n = term1
                .iter()
                .filter(|((q, _), bytes)| {
                    *q == p
                        && matches!(decode::<ToClient>(bytes), Ok(ToClient::Pong { id: i, .. }) if i == *id)
                })
                .count();
            pongs_once &= n == 1;
        }
        clock_report.push((s.frozen_by.unwrap(), s.freeze_after));
        kept.push((p, s.client, s.hands, s.resumed.unwrap().0));
        resumed_routes.push((
            route,
            s.applied,
            s.duplicates,
            s.discarded,
            s.frames_after_drop,
            s.pending_pings.len(),
            s.resumed.unwrap().1,
        ));
    }
    assert!(pongs_once, "each in-flight ping got exactly one pong");
    let pings_in_flight: usize = resumed_routes.iter().map(|r| r.5).sum();
    assert!(pings_in_flight >= 1, "no ping in flight at C");
    assert!(deltas.iter().all(|d| d.unsigned_abs() <= 250), "{deltas:?}");
    assert!(clock_at_c && thumbnails_cleared && field_rebased);
    assert!(resumed_routes.iter().all(|r| r.3 == 0));
    // Native: C plus the drains and the two absent departures, at frozen C.
    let end = migration::committed_runner(&root, successor.image(), svc()).unwrap();
    let frozen = image.logical_ms == c_session.logical_ms;
    assert!(frozen, "game time moved");
    let violations = end.authority.violations().1 - c_violations;
    assert_eq!(violations, 0, "{:?}", end.authority.violations().0);
    let departed = end.authority.human_count() + 2 == c_humans;
    assert!(departed, "absent humans not departed");
    let seat =
        |members: &[SessionMember], p: u64| members.iter().find(|m| m.player == p).map(|m| m.seat);
    let seats_kept = survivor_ids
        .iter()
        .chain([own.player()].iter())
        .all(|p| seat(&image.members, *p) == seat(&c_session.members, *p));
    assert!(seats_kept);
    let absent_gone = !image
        .members
        .iter()
        .any(|m| m.player == absent || m.player == original_player);
    assert!(absent_gone);
    // The standby's own seat drained its in-flight intents once, from its
    // real endpoint's journals.
    let own_drained = image.inputs[&own.player()].handled();
    assert_eq!(own.player(), own_seat_player);
    assert_eq!(
        own_drained, own_tail,
        "the own seat's in-flight intents did not drain once"
    );
    // The host player departed: its watermark retired and the successor
    // retains none of its outputs (no phantom seat).
    let host_mark_retired = successor
        .primary()
        .receipt()
        .watermarks
        .iter()
        .find(|m| m.player == original_player)
        .is_none_or(|m| m.retired);
    let host_outbox = successor
        .primary()
        .outbox()
        .filter(|r| r.output.recipient == original_player)
        .count();
    assert!(
        host_mark_retired && host_outbox == 0,
        "the host player kept a seat"
    );
    // Each restored crew bot: the same player and name, its input tail at C
    // unchanged (bots run on logical time held at C, so they make no new
    // intent) and fully drained, and every committed output applied once.
    let c_cuts = c_runner.bots.migration_cuts().unwrap();
    let end_cuts = end.bots.migration_cuts().unwrap();
    let crew_at_c = end.bots.names() == c_runner.bots.names()
        && c_cuts.len() == end_cuts.len()
        && c_cuts.iter().zip(&end_cuts).all(|(c, e)| {
            let (p, applied_c, tail_c) = *c;
            e.0 == p
                && e.2 == tail_c
                && image.inputs[&p].handled() == tail_c
                && e.1 >= applied_c
                && e.1 == successor.primary().output_ceiling(p, Delivery::Reliable)
        });
    assert!(crew_at_c, "crew bots at C: {c_cuts:?} -> {end_cuts:?}");

    // Strangers and fresh joins on the same code are refused; the room stays.
    let stranger = approved();
    let on_standby = dial(&cfg, &stranger, &standby_at, warm_binding.clone(), || {});
    let resume_at = listener_of(&successor_host, root.standby);
    let resume_binding = session_binding(&root, 1, LinkRole::ResumePlayer, LinkRole::Successor);
    let on_resume = dial(&cfg, &stranger, &resume_at, resume_binding.clone(), || {});
    let fresh = decented_net::join_addr(&cfg, &stranger, resume_at.0, &resume_at.1);
    let mut fresh = QuicClient::new(fresh);
    let t = Instant::now();
    let mut fresh_connected = false;
    while t.elapsed() < Duration::from_millis(1500) {
        match fresh.poll() {
            Some(ClientNetEvent::Connected { .. }) => fresh_connected = true,
            Some(ClientNetEvent::Failed(_)) | Some(ClientNetEvent::Disconnected { .. }) => break,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(on_standby.is_none() && on_resume.is_none() && !fresh_connected && !resume_open);
    let unharmed =
        successor.failure().is_none() && resumed_routes.iter().all(|r| r.0.failure().is_none());
    assert!(unharmed);
    let same_code =
        successor_host.code() == Some(code.as_str()) && image.match_id == c_session.match_id;
    drop(late);
    type RouteRow = (
        migration::ClientPlayerRoute,
        usize,
        usize,
        usize,
        usize,
        usize,
        u128,
    );
    let field = |i: usize, f: fn(&RouteRow) -> u128| f(&resumed_routes[i]);
    println!(
        "TWANG SURVIVOR TAKEOVER survivors=2 own_seat=1 absent=2 bots={} c_index={} c_logical_ms={c_logical} same_code={same_code} resume_host_open={resume_open} trigger={trigger} promote_ms={promote_ms} frames_after_drop={:?} intents_in_flight={:?} pings_in_flight={:?} ack_in_flight={ack_in_flight} outputs_in_flight={outputs_in_flight} applied={:?} duplicates={:?} pongs_once={pongs_once} handled={:?} clock_deltas={deltas:?} own_delta={own_delta} clock_at_c={clock_at_c} field_rebased={field_rebased} thumbnails_cleared={thumbnails_cleared} device_bot_timers_kept={bot_timers_kept} crew_bots_at_c={crew_at_c} game_time_frozen={frozen} ledger_violations={violations} absent_departed={departed} seats_kept={seats_kept} ready_ms={ready_ms}",
        end.bots.migration_cuts().unwrap().len(),
        c_receipt.index,
        [0, 1].map(|i| field(i, |r| r.4 as u128)),
        survivor_ids.map(|p| image.inputs[&p].handled() - mark_c(p).input),
        [0, 1].map(|i| field(i, |r| r.5 as u128)),
        [0, 1].map(|i| field(i, |r| r.1 as u128)),
        [0, 1].map(|i| field(i, |r| r.2 as u128)),
        survivor_ids.map(|p| image.inputs[&p].handled()),
    );
    println!(
        "TWANG HOST PLAYER TAKEOVER host_term0_intents={} host_term0_applied={} host_term0_duplicates={} host_departed={departed} host_mark_retired={host_mark_retired} host_outbox_after={host_outbox} own_seat_in_flight={own_in_flight} own_seat_drained_once={}",
        host_term0.0,
        host_term0.1,
        host_term0.2,
        own_drained == own_tail,
    );
    println!(
        "TWANG SURVIVOR RECOVERY ms survivor_a={} survivor_b={} (drop to Resume, monotonic)",
        resumed_routes[0].6, resumed_routes[1].6
    );
    println!(
        "TWANG CONCURRENT JOINS rejoins_at_arming={} rejoin_attempts={rejoin_attempts:?} prepared_links=2 prepared_attempts={warm_attempts:?}",
        rejoin_attempts.len()
    );
    let [wk, rp, oc] = refusals.unwrap();
    println!(
        "TWANG SURVIVOR REFUSALS wrong_key={wk} replayed_proof={rp} other_connection={oc} late_absent_challenge={} late_absent_cut={late_cut_refused} stranger_standby={} stranger_resume={} fresh_join={} refused={} room_unharmed={unharmed}",
        late_challenge.is_err(),
        on_standby.is_none(),
        on_resume.is_none(),
        !fresh_connected,
        links.refused,
    );
    // Every correction stays inside Fray's 250 ms cap (never raised here).
    let margins: Vec<i64> = deltas.iter().map(|d| 250 - d.abs()).collect();
    for (r, (by, after)) in clock_report.iter().enumerate() {
        if *by == "no progress" {
            let (after, gap) = after.unwrap();
            assert_froze_by_rule(&format!("survivor {r}"), after, gap);
        }
    }
    // The own seat froze by the same client rule, before the standby's watch
    // closed term 0 (200 ms), and its measured correction stays inside the
    // cap too.
    assert_eq!(
        own_frozen_by, "no progress",
        "own seat ran on to the promotion (correction {own_delta} ms)"
    );
    if let Some((after, gap)) = own_freeze_after {
        assert_froze_by_rule("own seat", after, gap);
    }
    let own_margin = 250 - own_delta.abs();
    assert!(
        own_margin >= 0,
        "own seat correction {own_delta} over the cap"
    );
    println!(
        "TWANG SURVIVOR CLOCK frozen_by={:?} freeze_after_progress_ms={:?} constant={} clock_deltas={deltas:?} own_delta={own_delta} own_frozen_by={own_frozen_by} own_freeze_after_progress_ms={own_freeze_after:?} own_frames_after_drop={own_frames_after_drop} install_to_drop_ms={} cap=250 margin={margins:?} own_margin={own_margin} term0_false_freezes=[0, 0] term0_certificates={term0_certificates}",
        clock_report.iter().map(|c| c.0).collect::<Vec<_>>(),
        clock_report.iter().map(|c| c.1).collect::<Vec<_>>(),
        migration::FREEZE_AFTER_MS,
        w_drop.saturating_sub(installed_wall),
    );

    assert!(
        handed_steps.get() > 0 && handed_replays.get() > 0,
        "the trust was not checked before `Resume`: {} survivor steps, {} own-seat replays",
        handed_steps.get(),
        handed_replays.get()
    );

    // Part B: the successor commits alone, unprotected, and plays on.
    let routes: Vec<migration::ClientPlayerRoute> =
        resumed_routes.into_iter().map(|r| r.0).collect();
    let live = links
        .into_successor(successor, Some(own), Some(successor_host), keys.clone())
        .unwrap();
    successor_play(SuccessorPlay {
        mode,
        root: root.clone(),
        cfg: cfg.clone(),
        ids: ids.clone(),
        absent_i,
        standby_at: standby_at.clone(),
        warm_binding: warm_binding.clone(),
        resume_at,
        resume_binding,
        c_logical,
        c_session,
        live,
        routes,
        kept,
        own_hands,
        own_resume_local,
        clock,
    });
    drop(hung);
}

/// Everything the successor phase needs from the takeover.
struct SuccessorPlay<const N: usize> {
    mode: Takeover,
    root: Root,
    cfg: NetConfig,
    ids: [Identity; N],
    absent_i: usize,
    standby_at: (std::net::SocketAddr, String, [u8; 32]),
    warm_binding: ConnectionBinding,
    resume_at: (std::net::SocketAddr, String, [u8; 32]),
    resume_binding: ConnectionBinding,
    c_logical: u64,
    c_session: SessionImage,
    live: migration::LiveSuccessor,
    routes: Vec<migration::ClientPlayerRoute>,
    /// (player, client, hands, local time `Resume` arrived), per survivor.
    kept: Vec<(u64, ClientSession, twang_session::BotPlayer, u64)>,
    own_hands: twang_session::BotPlayer,
    own_resume_local: u64,
    clock: migration::RunnerClock,
}

/// After `Resume`: the promoted standby runs the match alone through Fray's
/// `SuccessorActor`. Each batch is 48 ms of logical time; every survivor and
/// the own seat run three 16 ms frames on their own clocks (each anchored to
/// C at its `Resume`), their inputs reach the successor, the batch is staged,
/// probed (nothing of it may reach any client before its commit), committed
/// and published, and the survivors apply it. `Complete` plays to the
/// match's results with a fresh-join probe on the way; `SecondFailure` hangs
/// the successor after 30 batches.
fn successor_play<const N: usize>(play: SuccessorPlay<N>) {
    const STEP: u64 = 48;
    let SuccessorPlay {
        mode,
        root,
        cfg,
        ids,
        absent_i,
        standby_at,
        warm_binding,
        resume_at,
        resume_binding,
        c_logical,
        c_session,
        mut live,
        mut routes,
        mut kept,
        mut own_hands,
        own_resume_local,
        clock,
    } = play;
    let wall = || clock.now_ms();
    let ids_of: Vec<u64> = kept.iter().map(|k| k.0).collect();
    let own_player = live.own_journals().map(|_| ()).and_then(|_| {
        root.members
            .iter()
            .find(|m| m.key == Some(root.standby))
            .map(|m| m.player)
    });
    let own_player = own_player.unwrap();
    assert!(!live.protected());
    for r in &routes {
        assert!(r.under_successor() && !r.protected());
    }
    let applied_at_resume: Vec<u64> = routes
        .iter()
        .map(|r| r.endpoint().journals().0.applied())
        .collect();
    let mark_input = |live: &migration::LiveSuccessor, p: u64| {
        live.receipt()
            .watermarks
            .iter()
            .find(|m| m.player == p)
            .unwrap()
            .input
    };
    let sec0 = wall();
    let security = |logical: u64| sec0 + (logical - c_logical);
    let mut expected = [0usize; 2];
    let mut got = [0usize; 2];
    let mut reliable_applied = [0u64; 2];
    let mut duplicates = [0usize; 2];
    let mut early: Vec<String> = vec![];
    let mut gate_probes = 0;
    let mut false_freezes = [0usize; 2];
    let mut first_frame: [Option<(i64, usize)>; 2] = [None, None];
    let mut own_first: Option<(i64, usize)> = None;
    let mut first_selected: [Option<u64>; 3] = [None; 3];
    let mut views_used = [0usize; 3];
    let mut own_views = 0;
    let mut max_outbox = 0;
    let mut fresh_report: Option<String> = None;
    let mut results_at: Option<u64> = None;
    let mut k = 0u64;
    // Survivors apply what reached them; every output's receipt must already
    // be committed when it arrives.
    let apply = |live: &mut migration::LiveSuccessor,
                 routes: &mut Vec<migration::ClientPlayerRoute>,
                 kept: &mut Vec<(u64, ClientSession, twang_session::BotPlayer, u64)>,
                 local_of: &dyn Fn(usize) -> u64,
                 got: &mut [usize; 2],
                 reliable_applied: &mut [u64; 2],
                 duplicates: &mut [usize; 2],
                 committed: u64,
                 early: &mut Vec<String>| {
        live.flush(wall());
        for r in 0..2 {
            let local = local_of(r);
            let polled = routes[r].poll(&mut kept[r].1, local, wall());
            assert!(polled.error.is_none(), "survivor {r}: {:?}", polled.error);
            for received in polled.received {
                if let Some(PlayerEvent::Output {
                    receipt,
                    delivery,
                    applied,
                    ..
                }) = received.event
                {
                    got[r] += 1;
                    if receipt.index > committed {
                        early.push(format!(
                            "an output reached survivor {r} before its commit: receipt {} > committed {committed}",
                            receipt.index
                        ));
                    }
                    match (delivery, applied) {
                        (Delivery::Reliable, true) => reliable_applied[r] += 1,
                        (Delivery::Reliable, false) => duplicates[r] += 1,
                        _ => {}
                    }
                } else if let Some(PlayerEvent::Membership(certificate)) = received.event {
                    if certificate.receipt.index > committed {
                        early.push(format!(
                            "a certificate reached survivor {r} before its commit: receipt {} > committed {committed}",
                            certificate.receipt.index
                        ));
                    }
                }
            }
        }
    };
    let failing = mode == Takeover::FailingFrames;
    let complete = matches!(
        mode,
        Takeover::Complete | Takeover::Events | Takeover::FailingFrames | Takeover::Presence
    );
    let mut failed_frames = 0u64;
    let max_batches = if complete { 9000 } else { 30 };
    // The own seat's session events, and the kinds its outputs should raise.
    let mut own_events = Vec::new();
    let mut own_want = Vec::new();
    // The rebased first views are accepted, not only selected.
    let counters_at_resume = live.authority().counters().clone();
    let mut accepted_after_resume = None;
    // Input the successor refused between `Resume` and the results.
    let mut bad_in_play = None;
    // `SecondFailure` first runs a stall: batches keep committing (outputs
    // and idle certificates keep arriving) but game time does not advance.
    // That is not progress, so both survivors must freeze at the constant
    // and unfreeze once game time advances again.
    // The batches whose commits repeat the game time of the batch before.
    const STALL: std::ops::RangeInclusive<u64> = 13..=20;
    let stalls = mode == Takeover::SecondFailure;
    // Game time then resumes from where it stalled (a batch may advance the
    // authority at most 50 ms).
    let logical_of = |k: u64| {
        let stalled = if stalls && k >= *STALL.start() {
            k.min(*STALL.end()) - STALL.start() + 1
        } else {
            0
        };
        c_logical + (k - stalled) * STEP
    };
    let mut stall_freeze: [Option<u64>; 2] = [None, None];
    let mut stall_frames = [0usize; 2];
    let mut certified = 0usize;
    while k < max_batches {
        k += 1;
        let logical = logical_of(k);
        let in_stall = stalls && (*STALL.start()..=STALL.end() + 1).contains(&k);
        let views_before: Vec<u64> = ids_of
            .iter()
            .map(|p| live.newest_view(*p).unwrap())
            .collect();
        let mut sent_views = [0usize; 2];
        for r in 0..2 {
            let (_, client, hands, base) = &mut kept[r];
            for f in 1..=3 {
                let lt = *base + (k - 1) * STEP + f * 16;
                let step = routes[r]
                    .step(client, lt, wall(), |c| {
                        hands.drive(c, lt);
                        Ok(())
                    })
                    .unwrap();
                if in_stall {
                    stall_frames[r] += step.frozen as usize;
                    if step.frozen && stall_freeze[r].is_none() {
                        stall_freeze[r] = Some(
                            routes[r].frozen_at().unwrap() - routes[r].last_progress().unwrap(),
                        );
                    }
                } else {
                    false_freezes[r] += step.frozen as usize;
                }
                sent_views[r] += step.batch.lossy.len();
                if k == 1 && f == 1 {
                    let host = client.clock().host_now(lt) as i64 - c_logical as i64;
                    first_frame[r] = Some((host, step.batch.lossy.len()));
                }
            }
        }
        // Each survivor's intents (required) and views (soft) reach the
        // successor's queue before the batch.
        let t = Instant::now();
        loop {
            live.poll(wall()).unwrap();
            let intents_in = (0..2).all(|r| {
                let p = ids_of[r];
                let tail = routes[r].endpoint().journals().1.tail();
                let queued = live
                    .queue(p)
                    .unwrap()
                    .pending()
                    .last()
                    .map_or(0, |(n, _)| n);
                mark_input(&live, p).max(queued) >= tail
            });
            let views_in = (0..2).all(|r| {
                sent_views[r] == 0 || live.newest_view(ids_of[r]).unwrap() > views_before[r]
            });
            if intents_in && (views_in || t.elapsed() > Duration::from_millis(20)) {
                break;
            }
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "intents did not arrive"
            );
            std::thread::sleep(Duration::from_micros(200));
        }
        if failing && k > 1 {
            // The commit's outputs apply; then the frame's own step fails.
            let lt = own_resume_local + (k - 1) * STEP + 16;
            let failed = live.own_frame(lt, |_| Err(Error::Invalid("the frame fails")));
            assert_eq!(failed, Err(Error::Invalid("the frame fails")));
            failed_frames += 1;
        }
        for f in 1..=3 {
            let lt = own_resume_local + (k - 1) * STEP + f * 16;
            let frame = live
                .own_frame(lt, |c| {
                    own_hands.drive(c, lt);
                    Ok(())
                })
                .unwrap();
            own_views += frame.views;
            if k == 1 && f == 1 {
                let host =
                    live.own_client().unwrap().clock().host_now(lt) as i64 - c_logical as i64;
                own_first = Some((host, frame.views));
            }
            own_events.extend(frame.events);
        }
        let index = live.receipt().index;
        let published_before = live.published();
        assert!(live
            .stage(
                migration::BatchTime {
                    logical_ms: logical,
                    security_ms: security(logical),
                    held_ms: 0,
                },
                |_, _| Ok(()),
            )
            .unwrap());
        if k <= 20 {
            // The commit gate, deterministically: `stage` installs nothing
            // and publishes nothing (no frame, own-seat record or idle
            // certificate), and nothing of this batch reaches a survivor or
            // the own seat before its commit (every received output and
            // certificate is also checked against the last commit in `apply`).
            assert_eq!(live.receipt().index, index, "stage installed a receipt");
            assert!(live.has_pending(), "stage left no pending candidate");
            assert_eq!(live.published(), published_before, "stage published");
            let bases: Vec<u64> = kept.iter().map(|x| x.3 + k * STEP).collect();
            apply(
                &mut live,
                &mut routes,
                &mut kept,
                &|r| bases[r],
                &mut got,
                &mut reliable_applied,
                &mut duplicates,
                index,
                &mut early,
            );
            if live.own_inbox() > 0 {
                early.push("an output reached the own seat before its commit".into());
            }
            assert!(early.is_empty(), "{}", early[0]);
            gate_probes += 1;
        }
        let commit = live.commit(wall()).unwrap();
        assert_eq!(commit.index, index + 1);
        own_want.extend(
            commit
                .outputs
                .iter()
                .filter(|o| {
                    o.output.recipient == own_player && o.output.delivery == Delivery::Reliable
                })
                .map(|o| message_kind(&o.output.bytes)),
        );
        for r in 0..2 {
            expected[r] += commit
                .outputs
                .iter()
                .filter(|o| o.output.recipient == ids_of[r])
                .count();
        }
        for (p, _) in &commit.selected_views {
            let slot = ids_of.iter().position(|q| q == p).unwrap_or(2);
            views_used[slot] += 1;
            first_selected[slot].get_or_insert(k);
        }
        max_outbox = max_outbox.max(live.primary().outbox().count());
        certified += commit.certified;
        // Every survivor sees this commit before its next frames: an output,
        // or the idle certificate when the commit sent it none.
        let seen = |routes: &[migration::ClientPlayerRoute]| {
            routes
                .iter()
                .all(|r| r.newest_receipt().is_some_and(|(_, i)| i >= commit.index))
        };
        let t = Instant::now();
        while got != expected || !seen(&routes) {
            let bases: Vec<u64> = kept.iter().map(|x| x.3 + k * STEP).collect();
            apply(
                &mut live,
                &mut routes,
                &mut kept,
                &|r| bases[r],
                &mut got,
                &mut reliable_applied,
                &mut duplicates,
                commit.index,
                &mut early,
            );
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "outputs did not arrive"
            );
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(early.is_empty(), "{}", early[0]);
        if k == 2 {
            // Input after `Resume`: each survivor's and the own seat's first frame
            // sends a fresh view and runs on C (host time = elapsed since Resume),
            // and the successor's first batches use those views.
            for r in 0..2 {
                let (host, views) = first_frame[r].unwrap();
                assert_eq!(host, 16, "survivor {r} host time on its first frame");
                assert!(
                    views > 0,
                    "survivor {r} sent no view on its first frame after Resume"
                );
                assert!(
                    first_selected[r].is_some_and(|b| b <= 2),
                    "the successor did not use survivor {r}'s first views: {first_selected:?}"
                );
            }
            let (own_host, own_first_views) = own_first.unwrap();
            assert_eq!(own_host, 16);
            assert!(
                own_first_views > 0,
                "the own seat sent no view on its first frame"
            );
            assert!(
                first_selected[2].is_some_and(|b| b <= 2),
                "own views unused"
            );
        }
        if k == 4 {
            // After the first four batches (every survivor's and the own
            // seat's first views selected), the native authority refused no
            // input and throttled no snapshot: each rebased view was applied.
            let now = live.authority().counters();
            let refused = (
                now.bad_input - counters_at_resume.bad_input,
                now.snapshots_throttled - counters_at_resume.snapshots_throttled,
            );
            assert_eq!(
                refused,
                (0, 0),
                "input refused after Resume (bad, throttled)"
            );
            assert!(
                views_used.iter().all(|v| *v > 0),
                "a seat starved: {views_used:?}"
            );
            accepted_after_resume = Some(views_used);
        }
        if complete && k == 20 {
            fresh_report = Some(fresh_joins_after_resume(
                &mut live,
                &cfg,
                &ids[absent_i],
                &resume_at,
                &resume_binding,
                &standby_at,
                &warm_binding,
                wall,
            ));
        }
        if results_at.is_none() && live.authority().phase() == twang_session::HostPhase::Results {
            results_at = Some(k);
            bad_in_play =
                Some(live.authority().counters().bad_input - counters_at_resume.bad_input);
        }
        if results_at.is_some_and(|d| k >= d + 30) {
            break;
        }
    }
    let survivors_unharmed = live.failure().is_none()
        && routes.iter().all(|r| r.failure().is_none())
        && (0..2).all(|r| live.linked(ids_of[r]));
    assert!(survivors_unharmed, "{:?}", live.failure());
    // Healthy successor play never freezes a survivor: every commit is
    // committed progress for each of them (an output or the certificate).
    assert_eq!(false_freezes, [0, 0], "a survivor froze in healthy play");
    assert!(certified > 0, "no idle certificate was sent");
    if stalls {
        for r in 0..2 {
            let after = stall_freeze[r]
                .unwrap_or_else(|| panic!("survivor {r} did not freeze while game time stalled"));
            assert!(
                (migration::FREEZE_AFTER_MS..migration::FREEZE_AFTER_MS + STEP).contains(&after),
                "survivor {r} froze {after} ms after its last progress in the stall"
            );
            assert!(
                routes[r].frozen_at().is_none(),
                "survivor {r} stayed frozen"
            );
        }
        println!(
            "TWANG SUCCESSOR STALL batches={STALL:?} freeze_after_progress_ms={stall_freeze:?} frozen_frames={stall_frames:?} unfrozen_after=true certified={certified}"
        );
    }

    if mode == Takeover::SecondFailure {
        second_failure(
            &mut live,
            &mut routes,
            &mut kept,
            &cfg,
            &ids,
            &standby_at,
            k,
            STEP,
            wall,
        );
        return;
    }
    // Batches with no new frames drain every journaled intent (an applied
    // output may journal a followup, so repeat until nothing is left).
    let drained = |live: &migration::LiveSuccessor, routes: &[migration::ClientPlayerRoute]| {
        let image = SessionImage::decode(&root, live.image()).unwrap();
        (0..2)
            .all(|r| image.inputs[&ids_of[r]].handled() == routes[r].endpoint().journals().1.tail())
            && image.inputs[&own_player].handled() == live.own_journals().unwrap().1.tail()
    };
    let mut drain_batches = 0;
    while !drained(&live, &routes) {
        drain_batches += 1;
        assert!(drain_batches <= 10, "intents never drained");
        k += 1;
        own_events.extend(
            live.own_frame(own_resume_local + (k - 1) * STEP, |_| Ok(()))
                .unwrap()
                .events,
        );
        let logical = c_logical + k * STEP;
        let t = Instant::now();
        loop {
            live.poll(wall()).unwrap();
            let all_in = (0..2).all(|r| {
                let tail = routes[r].endpoint().journals().1.tail();
                let queued = live
                    .queue(ids_of[r])
                    .unwrap()
                    .pending()
                    .last()
                    .map_or(0, |(n, _)| n);
                mark_input(&live, ids_of[r]).max(queued) >= tail
            });
            if all_in {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_micros(200));
        }
        let index = live.receipt().index;
        assert!(live
            .stage(
                migration::BatchTime {
                    logical_ms: logical,
                    security_ms: security(logical),
                    held_ms: 0,
                },
                |_, _| Ok(()),
            )
            .unwrap());
        let commit = live.commit(wall()).unwrap();
        assert_eq!(commit.index, index + 1);
        own_want.extend(
            commit
                .outputs
                .iter()
                .filter(|o| {
                    o.output.recipient == own_player && o.output.delivery == Delivery::Reliable
                })
                .map(|o| message_kind(&o.output.bytes)),
        );
        for r in 0..2 {
            expected[r] += commit
                .outputs
                .iter()
                .filter(|o| o.output.recipient == ids_of[r])
                .count();
        }
        let t = Instant::now();
        while got != expected {
            let bases: Vec<u64> = kept.iter().map(|x| x.3 + (k - 1) * STEP).collect();
            apply(
                &mut live,
                &mut routes,
                &mut kept,
                &|r| bases[r],
                &mut got,
                &mut reliable_applied,
                &mut duplicates,
                commit.index,
                &mut early,
            );
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    own_events.extend(
        live.own_frame(own_resume_local + k * STEP, |_| Ok(()))
            .unwrap()
            .events,
    );
    if matches!(mode, Takeover::Events | Takeover::FailingFrames) {
        println!("TWANG SUCCESSOR OWN FAILED FRAMES {failed_frames}");
        // The own seat's game events surface under the successor, once each:
        // as many of each kind as its committed outputs raise, and the match
        // over and the results exactly once.
        let got = kind_counts(own_events.iter().map(event_kind));
        let want = kind_counts(own_want.iter().copied());
        println!("TWANG SUCCESSOR OWN EVENTS {got:?}");
        assert_eq!(got, want, "the own seat's events under the successor");
        assert_eq!(
            [got.get("MatchOver"), got.get("Results")],
            [Some(&1), Some(&1)],
            "the match over and the results are raised once"
        );
    }
    let image = SessionImage::decode(&root, live.image()).unwrap();
    let intents_drained = drained(&live, &routes);
    assert!(intents_drained, "a journaled intent was not applied");
    // Every committed reliable output applied once, through the journals.
    let applied_once = (0..2).all(|r| {
        let ceiling = live.primary().output_ceiling(ids_of[r], Delivery::Reliable);
        routes[r].endpoint().journals().0.applied() == ceiling
            && reliable_applied[r] == ceiling - applied_at_resume[r]
    }) && duplicates == [0, 0];
    assert!(
        applied_once,
        "applied {reliable_applied:?} duplicates {duplicates:?}"
    );
    let own_applied = live.own_journals().unwrap().0.applied()
        == live
            .primary()
            .output_ceiling(own_player, Delivery::Reliable);
    assert!(own_applied);
    // `Applied` ACKs pruned every older survivor output from the outbox.
    let last = live.receipt().index;
    let outbox_left = (0..2)
        .map(|r| {
            live.primary()
                .outbox()
                .filter(|o| {
                    o.output.recipient == ids_of[r]
                        && o.output.delivery == Delivery::Reliable
                        && o.receipt.index + 1 < last
                })
                .count()
        })
        .collect::<Vec<_>>();
    assert_eq!(outbox_left, [0, 0], "Applied ACKs did not prune the outbox");
    // The match reached its natural end under native rules, and every client
    // (both survivors and the own seat) saw exactly the host's results.
    let results = live.authority().results().cloned();
    let results = results.expect("the match never reached its results");
    let winner = results.winner.expect("no winner");
    let native = results.standings.first().map(|s| s.slot) == Some(winner)
        && results.standings[0].lives_left > 0
        && results.standings[1..].iter().all(|s| s.lives_left == 0);
    assert!(native, "{results:?}");
    let host_results = format!("{results:?}");
    let all_see = (0..2)
        .all(|r| format!("{:?}", kept[r].1.results()) == format!("Some({host_results})"))
        && format!("{:?}", live.own_client().unwrap().results()) == format!("Some({host_results})");
    assert!(all_see, "a client saw different results");
    let rematch_started = live.authority().phase() != twang_session::HostPhase::Results;
    assert!(
        !rematch_started,
        "a rematch started without every player's ready"
    );
    let same_match = image.match_id == c_session.match_id && live.receipt().term == 1;
    let seat =
        |members: &[SessionMember], p: u64| members.iter().find(|m| m.player == p).map(|m| m.seat);
    let seats_stable = ids_of.iter().chain([own_player].iter()).all(|p| {
        seat(&image.members, *p) == seat(&c_session.members, *p)
            && seat(&image.members, *p).is_some()
    });
    assert!(same_match && seats_stable);
    let violations = live.authority().violations().1;
    println!(
        "TWANG SUCCESSOR PLAY batches={k} drain_batches={drain_batches} results_at={results_at:?} winner={winner} rows={} native_order={native} all_see_results={all_see} rematch_started={rematch_started} applied_once={applied_once} intents_drained={intents_drained} own_applied={own_applied} duplicates={duplicates:?} outbox_left={outbox_left:?} max_outbox={max_outbox} own_views={own_views} views_used={views_used:?} false_freezes={false_freezes:?} certified={certified} same_session={} same_match={same_match} seats_stable={seats_stable} protected={} commit_gate_probes={gate_probes} violations={violations}",
        results.standings.len(),
        routes
            .iter()
            .all(|r| r.endpoint().descriptor().root.session == root.session),
        live.protected(),
    );
    println!(
        "TWANG SUCCESSOR FIRST FRAME accepted_views_by_batch4={accepted_after_resume:?} refused_after_resume=(0, 0) host_minus_c_views=[{:?}, {:?}] own={own_first:?} first_batch_using_views={first_selected:?}",
        first_frame[0].unwrap(),
        first_frame[1].unwrap(),
    );
    println!("{}", fresh_report.unwrap());
    let mut after = After {
        live: &mut live,
        routes: &mut routes,
        kept: &mut kept,
        own_hands: &mut own_hands,
        own_base: own_resume_local,
        players: [ids_of[0], ids_of[1]],
        k,
        logical: c_logical + k * STEP,
        step: STEP,
        security: &security,
        wall: &wall,
        away: [false; 2],
        gone: [false; 2],
        catching_up: [false; 2],
        expect_freeze: false,
        false_freezes: [[0; 2]; 2],
        hitch_window: false,
        hitch_freezes: [0; 2],
        reconnect_freezes: 0,
        stall_freeze: [None; 2],
        duplicates: [0; 2],
        early: vec![],
        hitch: 0,
        offset: 0,
        catch_up_batches: 0,
        max_span: 0,
    };
    if mode == Takeover::Presence {
        presence_after_takeover(
            &mut after,
            counters_at_resume.bad_input,
            bad_in_play.unwrap(),
        );
        return;
    }
    rematch_reconnect_and_departure(
        &mut after, &root, &c_session, &cfg, &ids, absent_i, &resume_at,
    );
}

/// Under the successor every survivor's presence signature is for the
/// promoted standby's key. The successor refuses none of it (any refused
/// `Presence` counts as bad input, and enough of them kick the survivor),
/// from `Resume` through the match and two heartbeat epochs in the results,
/// and on each device (both survivors and the own seat) every other
/// survivor's seat reads `Present` over at least two epochs.
fn presence_after_takeover(a: &mut After, bad_at_resume: u32, bad_in_play: u32) {
    use twang_session::{presence::HEARTBEAT_MS, HostPhase, SeatPresenceState};
    assert_eq!(bad_in_play, 0, "the successor refused input in play");
    assert_eq!(a.live.authority().phase(), HostPhase::Results);
    let slots = [
        a.kept[0].1.my_slot().unwrap(),
        a.kept[1].1.my_slot().unwrap(),
        a.live.own_client().unwrap().my_slot().unwrap(),
    ];
    let start = a.logical;
    let first_epoch = a.live.authority().epoch_id();
    let mut verified_epochs = BTreeSet::new();
    let mut views = vec![];
    while a.logical < start + 2 * HEARTBEAT_MS + 1_000 {
        a.batch(false, false);
        let phase = a.live.authority().phase();
        assert!(
            matches!(phase, HostPhase::Results | HostPhase::Lobby),
            "{phase:?}"
        );
        let bad = a.live.authority().counters().bad_input - bad_at_resume;
        assert_eq!(
            bad,
            0,
            "the successor refused a survivor's presence in the results (epoch {})",
            a.live.authority().epoch_id()
        );
        let viewers = [&a.kept[0].1, &a.kept[1].1, a.live.own_client().unwrap()];
        views = viewers
            .iter()
            .enumerate()
            .map(|(v, client)| {
                slots
                    .iter()
                    .enumerate()
                    .filter(|(s, _)| *s != v)
                    .map(|(_, slot)| client.seat_presence(*slot))
                    .collect::<Vec<_>>()
            })
            .collect();
        if views
            .iter()
            .flatten()
            .all(|s| *s == SeatPresenceState::Present)
        {
            verified_epochs.insert(a.live.authority().epoch_id());
        }
    }
    let epochs = a.live.authority().epoch_id() - first_epoch;
    assert!(epochs >= 2, "only {epochs} epochs in the results");
    assert!(
        verified_epochs.len() >= 2,
        "seats verified in epochs {verified_epochs:?} of {epochs}; last views (survivor 0, survivor 1, own seat): {views:?}"
    );
    println!(
        "TWANG SUCCESSOR PRESENCE bad_in_play={bad_in_play} bad_in_results=0 epochs_in_results={epochs} verified_epochs={} last_views={views:?}",
        verified_epochs.len()
    );
}

/// The successor phase after the first match's results, driven batch by batch.
/// Survivors that are `away` run no frames (their device is offline); a
/// `gone` survivor departed.
struct After<'a> {
    live: &'a mut migration::LiveSuccessor,
    routes: &'a mut [migration::ClientPlayerRoute],
    kept: &'a mut [(u64, ClientSession, twang_session::BotPlayer, u64)],
    own_hands: &'a mut twang_session::BotPlayer,
    own_base: u64,
    players: [u64; 2],
    k: u64,
    logical: u64,
    step: u64,
    security: &'a dyn Fn(u64) -> u64,
    wall: &'a dyn Fn() -> u64,
    away: [bool; 2],
    gone: [bool; 2],
    /// From a reconnect until the first unfrozen frame: its freezes are
    /// real (no commit reached it while away), counted apart.
    catching_up: [bool; 2],
    /// A game-time stall is running: freezes are expected.
    expect_freeze: bool,
    /// Frozen frames per survivor, [results (incl. the rematch 3-2-1), play].
    false_freezes: [[usize; 2]; 2],
    /// While set (the batch that carries a hitch), a survivor's frozen frames
    /// are counted in `hitch_freezes` instead: a commit stall over
    /// `FREEZE_AFTER_MS` freezes a client by the 100 ms rule.
    hitch_window: bool,
    hitch_freezes: [usize; 2],
    reconnect_freezes: usize,
    stall_freeze: [Option<u64>; 2],
    duplicates: [usize; 2],
    early: Vec<String>,
    /// A frame hitch of this many ms precedes the next batch: every device's
    /// clock moves on with it (`offset`), and the successor catches up in
    /// back-to-back batches of at most 50 ms.
    hitch: u64,
    offset: u64,
    /// Extra batches staged to catch up hitches, and the largest span.
    catch_up_batches: u64,
    max_span: u64,
}
impl After<'_> {
    fn present(&self, r: usize) -> bool {
        !self.away[r] && !self.gone[r]
    }
    /// Apply what reached each present survivor. Every received output and
    /// certificate must already be committed.
    fn poll_survivors(&mut self, committed: u64) {
        self.live.flush((self.wall)());
        for r in 0..2 {
            if !self.present(r) {
                continue;
            }
            let local = self.kept[r].3 + self.offset + self.k * self.step;
            let polled = self.routes[r].poll(&mut self.kept[r].1, local, (self.wall)());
            assert!(polled.error.is_none(), "survivor {r}: {:?}", polled.error);
            for received in polled.received {
                match received.event {
                    Some(PlayerEvent::Output {
                        receipt,
                        delivery,
                        applied,
                        ..
                    }) => {
                        if receipt.index > committed {
                            self.early
                                .push(format!("survivor {r} output {}", receipt.index));
                        }
                        if delivery == Delivery::Reliable && !applied {
                            self.duplicates[r] += 1;
                        }
                    }
                    Some(PlayerEvent::Membership(certificate))
                        if certificate.receipt.index > committed => {
                            self.early.push(format!(
                                "survivor {r} certificate {}",
                                certificate.receipt.index
                            ));
                        }
                    _ => {}
                }
            }
        }
    }
    /// One 48 ms batch (`stall`: no game time): frames, inputs in, own seat,
    /// stage, commit, and every present linked survivor sees the commit.
    /// `ready`: every present human readies in its first frame.
    fn batch(&mut self, ready: bool, stall: bool) -> migration::SuccessorCommit {
        self.k += 1;
        if !stall {
            self.logical += self.step;
        }
        let hitch = std::mem::take(&mut self.hitch);
        self.logical += hitch;
        self.offset += hitch;
        let wall = self.wall;
        let in_play =
            usize::from(self.live.authority().phase() == twang_session::HostPhase::Playing);
        for r in 0..2 {
            if !self.present(r) {
                continue;
            }
            for f in 1..=3 {
                let lt = self.kept[r].3 + self.offset + (self.k - 1) * self.step + f * 16;
                let (_, client, hands, _) = &mut self.kept[r];
                let step = self.routes[r]
                    .step(client, lt, wall(), |c| {
                        hands.drive(c, lt);
                        if ready && f == 1 {
                            c.set_ready(true);
                        }
                        Ok(())
                    })
                    .unwrap();
                if self.catching_up[r] {
                    self.reconnect_freezes += usize::from(step.frozen);
                    if !step.frozen && !self.routes[r].resuming() {
                        self.catching_up[r] = false;
                    }
                } else if self.expect_freeze {
                    if step.frozen && self.stall_freeze[r].is_none() {
                        self.stall_freeze[r] = Some(
                            self.routes[r].frozen_at().unwrap()
                                - self.routes[r].last_progress().unwrap(),
                        );
                    }
                } else if self.hitch_window {
                    self.hitch_freezes[r] += usize::from(step.frozen);
                } else {
                    self.false_freezes[r][in_play] += usize::from(step.frozen);
                }
            }
        }
        let mark_input = |live: &migration::LiveSuccessor, p: u64| {
            live.receipt()
                .watermarks
                .iter()
                .find(|m| m.player == p)
                .map_or(0, |m| m.input)
        };
        let t = Instant::now();
        loop {
            self.live.poll(wall()).unwrap();
            let committed = self.live.receipt().index;
            self.poll_survivors(committed);
            let intents_in = (0..2)
                .filter(|r| self.present(*r) && self.live.linked(self.players[*r]))
                .all(|r| {
                    let p = self.players[r];
                    let tail = self.routes[r].endpoint().journals().1.tail();
                    let queued = self
                        .live
                        .queue(p)
                        .unwrap()
                        .pending()
                        .last()
                        .map_or(0, |(n, _)| n);
                    mark_input(self.live, p).max(queued) >= tail
                });
            if intents_in {
                break;
            }
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "intents did not arrive"
            );
            std::thread::sleep(Duration::from_micros(200));
        }
        for f in 1..=3 {
            let lt = self.own_base + self.offset + (self.k - 1) * self.step + f * 16;
            let hands = &mut *self.own_hands;
            self.live
                .own_frame(lt, |c| {
                    hands.drive(c, lt);
                    if ready && f == 1 {
                        c.set_ready(true);
                    }
                    Ok(())
                })
                .unwrap();
        }
        // Behind after a hitch: back-to-back batches of at most 50 ms of
        // game time, all with the actual security time, until caught up.
        let target = self.logical;
        let mut departed = vec![];
        let mut left = vec![];
        let commit = loop {
            let index = self.live.receipt().index;
            let committed = self.live.receipt().logical_ms;
            let time = migration::BatchTime::toward(committed, target, (self.security)(target));
            self.max_span = self.max_span.max(time.logical_ms - committed);
            assert!(self.live.stage(time, |_, _| Ok(())).unwrap());
            let commit = self.live.commit(wall()).unwrap();
            assert_eq!(commit.index, index + 1);
            departed.extend(commit.departed.iter().copied());
            left.extend(commit.left.iter().copied());
            if time.logical_ms == target {
                break commit;
            }
            self.catch_up_batches += 1;
        };
        let commit = migration::SuccessorCommit {
            departed,
            left,
            ..commit
        };
        let t = Instant::now();
        loop {
            self.poll_survivors(commit.index);
            let seen = (0..2)
                .filter(|r| self.present(*r) && self.live.linked(self.players[*r]))
                .all(|r| {
                    self.routes[r]
                        .newest_receipt()
                        .is_some_and(|(_, i)| i >= commit.index)
                });
            if seen {
                break;
            }
            assert!(
                t.elapsed() < Duration::from_secs(2),
                "a commit did not arrive"
            );
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(self.early.is_empty(), "{}", self.early[0]);
        commit
    }
    /// Whether a connection the successor should refuse is closed (no route).
    fn refused(&mut self, link: Option<QuicClient>) -> bool {
        let Some(mut link) = link else {
            return true;
        };
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            self.live.poll((self.wall)()).unwrap();
            match link.poll() {
                Some(ClientNetEvent::Disconnected { .. }) | Some(ClientNetEvent::Failed(_)) => {
                    return true
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }
}

/// After the first match's results, under the unprotected successor:
/// - Every human readies; the native rematch 3-2-1 starts the session's
///   next match (next match ID) with the same seats, and no survivor freezes
///   falsely through results, the 3-2-1 and play;
/// - Reconnect: survivor 0's link drops; it reconnects on the resume
///   host's session-bound `Player` role through Fray's challenge, and its
///   unACKed outputs are replayed. A live survivor's second connection, a
///   stranger and the absent key on that role are refused;
/// - the freeze still holds: a game-time stall freezes both survivors at
///   the constant, and fresh progress unfreezes them;
/// - Departure: survivor 1's link drops for good. After
///   `RECONNECT_GRACE_MS` its seat departs by native rules (eliminated,
///   its balls retired), its watermark retires and its outbox is pruned
///   and stays empty; its key is refused after.
fn rematch_reconnect_and_departure<const N: usize>(
    a: &mut After,
    root: &Root,
    c_session: &SessionImage,
    cfg: &NetConfig,
    ids: &[Identity; N],
    absent_i: usize,
    resume_at: &(std::net::SocketAddr, String, [u8; 32]),
) {
    use twang_session::HostPhase;
    let [p0, p1] = a.players;
    let own_player = root
        .members
        .iter()
        .find(|m| m.key == Some(root.standby))
        .map(|m| m.player)
        .unwrap();
    let player_binding = session_binding(root, 1, LinkRole::Player, LinkRole::Successor);
    let wall = a.wall;
    assert_eq!(a.live.authority().phase(), HostPhase::Results);
    let match_before = SessionImage::decode(root, a.live.image()).unwrap().match_id;
    assert_eq!(match_before, c_session.match_id);
    for _ in 0..5 {
        a.batch(false, false);
    }
    // One rematch through the commit barrier. Every human readies in
    // the same batch (bots always are), so the native silent-ready rule
    // clears no one.
    a.batch(true, false);
    let mut rematch_batches = 0;
    while a.live.authority().phase() != HostPhase::Playing {
        a.batch(false, false);
        rematch_batches += 1;
        assert!(rematch_batches < 200, "the rematch never started");
    }
    let image = SessionImage::decode(root, a.live.image()).unwrap();
    let seat =
        |members: &[SessionMember], p: u64| members.iter().find(|m| m.player == p).map(|m| m.seat);
    let next_match = image.match_id == match_before + 1 && a.live.receipt().term == 1;
    let seats_same = [p0, p1, own_player].iter().all(|p| {
        seat(&image.members, *p).is_some()
            && seat(&image.members, *p) == seat(&c_session.members, *p)
    });
    assert!(
        next_match,
        "rematch match {} after {match_before}",
        image.match_id
    );
    assert!(seats_same, "the rematch changed seats");
    for _ in 0..10 {
        a.batch(false, false);
    }
    // Under the successor, in play: a 40, a 70 and a 150 ms frame hitch.
    // The whole hitch in one batch is refused (`Bounds`) without latching;
    // the successor then catches up in back-to-back batches and plays on.
    // By the 100 ms rule (`FREEZE_AFTER_MS`) the 40 ms hitch (48 + 40 = 88 ms
    // without a commit) freezes no survivor, while the 70 and 150 ms hitches
    // (118 and 198 ms) freeze each survivor until the catch-up commits reach it.
    let violations0 = a.live.authority().violations().1;
    let mut hitches = vec![];
    let mut hitch_freezes = vec![];
    for hitch in [40u64, 70, 150] {
        let committed = a.live.receipt().logical_ms;
        let index = a.live.receipt().index;
        let target = committed + a.step + hitch;
        let whole = a.live.stage(
            migration::BatchTime {
                logical_ms: target,
                security_ms: (a.security)(target),
                held_ms: 0,
            },
            |_, _| panic!("a refused batch ran native work"),
        );
        assert_eq!(whole, Err(Error::Bounds));
        assert!(a.live.failure().is_none() && !a.live.has_pending());
        assert_eq!(a.live.receipt().index, index);
        let extra = a.catch_up_batches;
        a.hitch = hitch;
        a.hitch_freezes = [0; 2];
        a.hitch_window = true;
        a.batch(false, false);
        a.hitch_window = false;
        assert_eq!(a.live.receipt().logical_ms, target, "not caught up");
        hitches.push((hitch, a.catch_up_batches - extra));
        hitch_freezes.push((hitch, a.hitch_freezes));
        for _ in 0..10 {
            a.batch(false, false);
        }
        // After the catch-up every survivor is live again (any freeze above
        // was counted apart; later frozen frames would count as false ones).
        assert!(
            a.routes.iter().all(|r| r.frozen_at().is_none()),
            "a survivor stayed frozen after the {hitch} ms hitch caught up"
        );
    }
    assert_eq!(a.live.authority().phase(), HostPhase::Playing);
    assert!(a.live.failure().is_none());
    assert!(a.max_span <= migration::MAX_BATCH_LOGICAL_MS);
    // 48 + 40 ms takes two batches, 48 + 70 ms three, 48 + 150 ms four.
    assert_eq!(hitches, [(40, 1), (70, 2), (150, 3)]);
    assert_eq!(hitch_freezes[0].1, [0, 0], "a 40 ms hitch froze a survivor");
    for (hitch, frozen) in &hitch_freezes[1..] {
        assert!(
            frozen.iter().all(|n| *n > 0),
            "a {hitch} ms hitch (over {} ms) froze no survivor: {frozen:?}",
            migration::FREEZE_AFTER_MS
        );
    }
    let hitch_violations = a.live.authority().violations().1 - violations0;
    assert_eq!(hitch_violations, 0);
    assert_eq!(
        a.false_freezes,
        [[0, 0], [0, 0]],
        "a hitch froze a survivor"
    );
    println!(
        "TWANG TERM1 HITCH hitches_ms_extra_batches={hitches:?} whole_batch_refused_unlatched=true caught_up=true max_span_ms={} successor_failure=none hitch_freezes_by_survivor={hitch_freezes:?} unfrozen_after=true false_freezes={:?} ledger_violations={hitch_violations}",
        a.max_span, a.false_freezes
    );
    // Reconnect. A second connection never evicts a live link: survivor
    // 1's own key on the Player role is refused, and a stranger is too.
    let before = a.live.ingress();
    let live_dup = dial(cfg, &ids[2], resume_at, player_binding.clone(), || {
        a.live.poll(wall()).unwrap()
    });
    let live_dup_refused = a.refused(live_dup);
    let stranger = dial(cfg, &approved(), resume_at, player_binding.clone(), || {
        a.live.poll(wall()).unwrap()
    });
    let stranger_refused = a.refused(stranger);
    let absent = dial(
        cfg,
        &ids[absent_i],
        resume_at,
        player_binding.clone(),
        || a.live.poll(wall()).unwrap(),
    );
    let absent_refused = a.refused(absent);
    assert!(
        live_dup_refused && stranger_refused && absent_refused,
        "a second, stranger or absent link got a route"
    );
    assert!(a.live.linked(p1), "a second connection evicted a live link");
    a.live.disconnect(p0);
    a.away[0] = true;
    assert!(!a.live.linked(p0));
    let applied_at_drop = a.routes[0].endpoint().journals().0.applied();
    // Away for at least 5 batches and until a reliable output was committed
    // for it (a `State` goes out every second): only the replay can
    // deliver that.
    let missed =
        |a: &After| a.live.primary().output_ceiling(p0, Delivery::Reliable) - applied_at_drop;
    let mut away_batches = 0;
    while away_batches < 5 || missed(a) == 0 {
        a.batch(false, false);
        away_batches += 1;
        assert!(away_batches < 60, "nothing to replay");
    }
    let missed = missed(a);
    // Survivor 0's first reconnect hangs after its challenge (it never
    // proves). The transport admits one connection per key, so that
    // unproven connection must not hold the key: the successor closes it at
    // `RECONNECT_PROOF_MS`, and the survivor's own retry then reconnects.
    let mut hung = dial(cfg, &ids[1], resume_at, player_binding.clone(), || {
        a.live.poll(wall()).unwrap()
    })
    .expect("survivor 0's first reconnect reached the resume host");
    let t = Instant::now();
    loop {
        a.live.poll(wall()).unwrap();
        if matches!(hung.poll(), Some(ClientNetEvent::Reliable(_))) {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(3), "no challenge");
        std::thread::sleep(Duration::from_millis(1));
    }
    let challenged_at = Instant::now();
    let hung_closed = a.refused(Some(hung));
    let held = challenged_at.elapsed().as_millis() as u64;
    let expired = a.live.ingress().expired_challenges - before.expired_challenges;
    assert!(
        hung_closed && expired == 1 && held + 20 >= migration::RECONNECT_PROOF_MS,
        "an unproven reconnect was not closed at its deadline (closed={hung_closed} expired={expired} held={held})"
    );
    assert!(!a.live.linked(p0));
    let link = dial(cfg, &ids[1], resume_at, player_binding.clone(), || {
        a.live.poll(wall()).unwrap()
    })
    .expect("survivor 0's retry reached the resume host");
    a.routes[0].reconnect(link).unwrap();
    a.away[0] = false;
    a.catching_up[0] = true;
    let mut relink_batches = 0;
    while !a.live.linked(p0) || a.routes[0].resuming() || a.catching_up[0] {
        a.batch(false, false);
        relink_batches += 1;
        assert!(relink_batches < 40, "survivor 0 never reconnected");
    }
    let ingress = a.live.ingress();
    assert_eq!(ingress.reconnected - before.reconnected, 1);
    for _ in 0..10 {
        a.batch(false, false);
    }
    // The freeze is still correct in the rematch: commits keep arriving but
    // game time stalls, so both survivors freeze at the constant; then game
    // time advances and they unfreeze.
    a.expect_freeze = true;
    for _ in 0..6 {
        a.batch(false, true);
    }
    a.batch(false, false);
    a.expect_freeze = false;
    let stall_freeze = a.stall_freeze;
    for (r, slot) in stall_freeze.iter().enumerate() {
        let after = slot
            .unwrap_or_else(|| panic!("survivor {r} did not freeze in the rematch stall"));
        assert!(
            (migration::FREEZE_AFTER_MS..migration::FREEZE_AFTER_MS + a.step).contains(&after),
            "survivor {r} froze {after} ms after its last progress"
        );
        assert!(
            a.routes[r].frozen_at().is_none(),
            "survivor {r} stayed frozen"
        );
    }
    for _ in 0..5 {
        a.batch(false, false);
    }
    // Departure: survivor 1's link drops and it never comes back.
    let seat1 = seat(&image.members, p1).unwrap();
    let humans = a.live.authority().human_count();
    let outbox_of = |live: &migration::LiveSuccessor, p: u64| {
        live.primary()
            .outbox()
            .filter(|o| o.output.recipient == p)
            .count()
    };
    a.live.disconnect(p1);
    a.away[1] = true;
    let away_from = (a.security)(a.logical + a.step);
    let mut max_away_outbox = 0;
    let mut grace_batches = 0;
    let departed_at = loop {
        let commit = a.batch(false, false);
        grace_batches += 1;
        if commit.departed.contains(&p1) {
            break (a.security)(a.logical);
        }
        assert!(commit.departed.is_empty());
        max_away_outbox = max_away_outbox.max(outbox_of(a.live, p1));
        assert!(grace_batches < 300, "survivor 1 never departed");
    };
    a.gone[1] = true;
    a.away[1] = false;
    let held_ms = departed_at - away_from;
    assert!(
        (migration::RECONNECT_GRACE_MS..migration::RECONNECT_GRACE_MS + a.step).contains(&held_ms),
        "departed after {held_ms} ms away"
    );
    let image = SessionImage::decode(root, a.live.image()).unwrap();
    let retired = a
        .live
        .receipt()
        .watermarks
        .iter()
        .any(|m| m.player == p1 && m.retired);
    let member_gone = !image.members.iter().any(|m| m.player == p1)
        && !image.inputs.contains_key(&p1)
        && !a.live.players().any(|p| p == p1);
    let authority = a.live.authority();
    let native_gone = authority.human_count() + 1 == humans
        && authority.match_state().is_some_and(|m| {
            m.players
                .iter()
                .any(|p| p.slot == seat1 && !p.alive && p.lives == 0)
        })
        && authority.ledger().iter().all(|(_, b)| {
            !matches!(b, BallState::OnField(s) | BallState::InTransit { to: s, .. } if *s == seat1)
        });
    let outbox_after = outbox_of(a.live, p1);
    assert!(retired && member_gone, "survivor 1 did not depart");
    assert!(
        native_gone,
        "survivor 1's seat did not leave by native rules"
    );
    assert_eq!(outbox_after, 0, "the departed survivor's outbox was kept");
    assert_eq!(a.live.ingress().departed, 1);
    // A grace departure is not a voluntary leave.
    assert_eq!(a.live.ingress().left, 0);
    // Its key is now absent: refused on the resume host.
    let back = dial(cfg, &ids[2], resume_at, player_binding.clone(), || {
        a.live.poll(wall()).unwrap()
    });
    let departed_refused = a.refused(back);
    assert!(departed_refused, "a departed survivor got a route back");
    let mut outbox_stays_empty = true;
    for _ in 0..20 {
        a.batch(false, false);
        outbox_stays_empty &= outbox_of(a.live, p1) == 0;
    }
    assert!(outbox_stays_empty, "the departed survivor's outbox grew");
    // Survivor 0 applied every committed reliable output once, across its
    // reconnect (replayed records included).
    let t = Instant::now();
    let ceiling = a.live.primary().output_ceiling(p0, Delivery::Reliable);
    while a.routes[0].endpoint().journals().0.applied() < ceiling {
        let committed = a.live.receipt().index;
        a.poll_survivors(committed);
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "survivor 0 missed outputs"
        );
        std::thread::sleep(Duration::from_micros(200));
    }
    let applied_once = a.routes[0].endpoint().journals().0.applied() == ceiling;
    assert!(applied_once);
    assert_eq!(
        a.false_freezes,
        [[0, 0], [0, 0]],
        "a survivor froze falsely"
    );
    assert_eq!(a.duplicates, [0, 0], "a replayed output was applied twice");
    assert!(a.live.failure().is_none());
    println!(
        "TWANG SUCCESSOR REMATCH match_ids=({match_before},{}) rematch_batches={rematch_batches} seats_same={seats_same} false_freezes_results_play={:?} stall_freeze_after_ms={stall_freeze:?} unfrozen_after=true",
        match_before + 1,
        a.false_freezes,
    );
    println!(
        "TWANG SUCCESSOR RECONNECT live_link_kept={live_dup_refused} unproven_closed_ms={held} stranger_refused={stranger_refused} absent_refused={absent_refused} away_batches={away_batches} missed_reliable={missed} reconnected={} relink_batches={relink_batches} reconnect_freezes={} applied_once={applied_once} duplicates={:?}",
        ingress.reconnected - before.reconnected,
        a.reconnect_freezes,
        a.duplicates,
    );
    println!(
        "TWANG SUCCESSOR DEPARTURE grace_ms={} held_ms={held_ms} grace_batches={grace_batches} max_outbox_while_away={max_away_outbox} outbox_after={outbox_after} retired={retired} member_gone={member_gone} native_eliminated={native_gone} key_refused_after={departed_refused} outbox_stays_empty={outbox_stays_empty}",
        migration::RECONNECT_GRACE_MS,
    );
}

/// Fresh connections after `Resume` follow the closed-room rule: the absent
/// roster member's key on the resume role and on the old prepared-link role
/// gets no route (closed, no ban), a stranger and a plain same-code join are
/// refused, and the room plays on.
#[allow(clippy::too_many_arguments)]
fn fresh_joins_after_resume(
    live: &mut migration::LiveSuccessor,
    cfg: &NetConfig,
    absent: &Identity,
    resume_at: &(std::net::SocketAddr, String, [u8; 32]),
    resume_binding: &ConnectionBinding,
    standby_at: &(std::net::SocketAddr, String, [u8; 32]),
    warm_binding: &ConnectionBinding,
    wall: impl Fn() -> u64,
) -> String {
    let before = live.ingress();
    let index = live.receipt().index;
    let closed_after_connect = |link: Option<QuicClient>, live: &mut migration::LiveSuccessor| {
        let Some(mut link) = link else {
            return (false, true);
        };
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            live.poll(wall()).unwrap();
            match link.poll() {
                Some(ClientNetEvent::Disconnected { .. }) | Some(ClientNetEvent::Failed(_)) => {
                    return (true, true)
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        (true, false)
    };
    let on_resume = dial(cfg, absent, resume_at, resume_binding.clone(), || {
        live.poll(wall()).unwrap()
    });
    let (absent_resume_connected, absent_resume_closed) = closed_after_connect(on_resume, live);
    let on_standby = dial(cfg, absent, standby_at, warm_binding.clone(), || {
        live.poll(wall()).unwrap()
    });
    let (absent_standby_connected, absent_standby_closed) = closed_after_connect(on_standby, live);
    let stranger = approved();
    let stranger_on_resume = dial(cfg, &stranger, resume_at, resume_binding.clone(), || {
        live.poll(wall()).unwrap()
    });
    let (stranger_connected, _) = closed_after_connect(stranger_on_resume, live);
    let mut fresh = QuicClient::new(decented_net::join_addr(
        cfg,
        &stranger,
        resume_at.0,
        &resume_at.1,
    ));
    let t = Instant::now();
    let mut fresh_connected = false;
    while t.elapsed() < Duration::from_millis(1500) {
        live.poll(wall()).unwrap();
        match fresh.poll() {
            Some(ClientNetEvent::Connected { .. }) => fresh_connected = true,
            Some(ClientNetEvent::Failed(_)) | Some(ClientNetEvent::Disconnected { .. }) => break,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    fresh.close();
    let after = live.ingress();
    let refused_joins = after.refused_joins - before.refused_joins;
    let absent_no_route = absent_resume_closed && absent_standby_closed;
    let unharmed = live.failure().is_none() && live.receipt().index == index;
    assert!(absent_no_route, "the absent roster key kept a link");
    assert!(
        !stranger_connected && !fresh_connected,
        "a stranger or fresh join got in"
    );
    assert_eq!(
        refused_joins,
        absent_resume_connected as usize + absent_standby_connected as usize
    );
    assert!(unharmed);
    format!(
        "TWANG SUCCESSOR FRESH JOIN absent_resume_connected={absent_resume_connected} absent_standby_connected={absent_standby_connected} absent_closed={absent_no_route} stranger_resume={} fresh_code_join={} refused_joins={refused_joins} room_unharmed={unharmed}",
        !stranger_connected, !fresh_connected
    )
}

/// The successor hangs (no close) mid-match. With no standby there is no
/// second takeover: each survivor freezes at `FREEZE_AFTER_MS` without
/// progress, refuses a new standby link, and ends its session after
/// `SESSION_LOST_AFTER_MS` frozen, with a reason.
#[allow(clippy::too_many_arguments)]
fn second_failure<const N: usize>(
    live: &mut migration::LiveSuccessor,
    routes: &mut [migration::ClientPlayerRoute],
    kept: &mut [(u64, ClientSession, twang_session::BotPlayer, u64)],
    cfg: &NetConfig,
    ids: &[Identity; N],
    standby_at: &(std::net::SocketAddr, String, [u8; 32]),
    k: u64,
    step: u64,
    wall: impl Fn() -> u64,
) {
    let w_stop = wall();
    let base: Vec<u64> = kept.iter().map(|x| x.3 + k * step).collect();
    // Freeze time minus last progress, and minus its previous frame.
    let mut freeze_after: [Option<(u64, u64)>; 2] = [None, None];
    let mut last_lt = base.clone();
    let mut ended: [Option<(Error, u64)>; 2] = [None, None];
    let mut progress_after_hang = false;
    let t = Instant::now();
    while ended.iter().any(Option::is_none) {
        for r in 0..2 {
            if ended[r].is_some() {
                continue;
            }
            let lt = base[r] + (wall() - w_stop);
            let polled = routes[r].poll(&mut kept[r].1, lt, wall());
            progress_after_hang |= !polled.received.is_empty();
            let (_, client, hands, _) = &mut kept[r];
            match routes[r].step(client, lt, wall(), |c| {
                hands.drive(c, lt);
                Ok(())
            }) {
                Ok(f) if f.frozen && freeze_after[r].is_none() => {
                    let at = routes[r].frozen_at().unwrap();
                    freeze_after[r] =
                        Some((at - routes[r].last_progress().unwrap(), at - last_lt[r]));
                }
                Ok(f) if !f.frozen => last_lt[r] = lt,
                Ok(_) => {}
                Err(error) => {
                    let frozen_for = lt - routes[r].frozen_at().unwrap();
                    ended[r] = Some((error, frozen_for));
                }
            }
        }
        assert!(
            t.elapsed() < Duration::from_secs(8),
            "a survivor never ended"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let lost = Error::Invalid("session lost: the successor stopped");
    for r in 0..2 {
        let (after, gap) = freeze_after[r].unwrap();
        assert_froze_by_rule(&format!("survivor {r}"), after, gap);
        let (error, frozen_for) = ended[r].clone().unwrap();
        assert_eq!(error, lost);
        assert!(frozen_for >= migration::SESSION_LOST_AFTER_MS);
    }
    // One takeover per session: a resumed player refuses a new standby link.
    let mut second_refused = true;
    for r in 0..2 {
        let link = QuicClient::new(decented_net::join_addr(
            cfg,
            &ids[r + 1],
            standby_at.0,
            &standby_at.1,
        ));
        let refused = routes[r].prepare_standby(link);
        second_refused &= refused == Err(Error::Invalid(migration::SECOND_TAKEOVER_REFUSED));
        second_refused &= !routes[r].protected();
    }
    assert!(
        second_refused,
        "a resumed survivor prepared a second standby link"
    );
    println!(
        "TWANG SECOND FAILURE freeze_after_progress_ms={:?} constant={} ended_after_freeze_ms={:?} reason={lost:?} second_standby_refused={second_refused} progress_after_hang={progress_after_hang} successor_protected={}",
        freeze_after.map(Option::unwrap),
        migration::FREEZE_AFTER_MS,
        ended.each_ref().map(|e| e.as_ref().unwrap().1),
        live.protected(),
    );
}

/// One roster member's device floods its prepared control link while the
/// room is armed: more reliable frames than the standby's whole carried
/// event queue holds, plus lossy datagrams. Only that link is closed (no
/// ban): the standby never latches, the original keeps committing, the
/// other member's prepared link stays open, and the standby still promotes
/// on its watch and routes that other member.
#[test]
fn a_flooding_member_cannot_stall_the_armed_room() {
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    let (flooder, honest) = (1usize, 2usize);
    let standby_at = {
        let (addr, token) = room.standby.control_listener().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())),
            token,
            root.standby,
        )
    };
    let warm_binding = session_binding(&root, 0, LinkRole::ControlPlayer, LinkRole::Standby);
    let prepared = |i: usize, room: &mut ArmedRoom| {
        dial(&cfg, &ids[i], &standby_at, warm_binding.clone(), || {
            room.poll_standby();
        })
        .expect("prepared control link")
    };
    let mut flood = prepared(flooder, &mut room);
    let honest_link = prepared(honest, &mut room);
    room.humans[honest]
        .route
        .prepare_standby(honest_link)
        .unwrap();
    for tick in 1..=3 {
        room.tick(None, tick == 2);
    }
    let index_before = room.live.primary().receipt().index;

    let frames = decented_net::migration::MAX_JOURNAL_RECORDS + 88;
    for n in 0..64u32 {
        flood.send_lossy(n.to_le_bytes().to_vec());
    }
    for n in 0..frames as u32 {
        flood.send_reliable(n.to_le_bytes().repeat(16));
    }
    let t = Instant::now();
    let mut flooder_closed = false;
    let mut commits = 0;
    while !flooder_closed || commits < 30 {
        room.tick(None, false);
        commits += 1;
        while let Some(event) = flood.poll() {
            flooder_closed |= matches!(
                event,
                ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)
            );
        }
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "flooder never closed"
        );
    }
    let ingress = room.standby.peer_ingress();
    let kept_committing = room.live.primary().receipt().index >= index_before + 30;
    let standby_healthy = room.standby.failure().is_none() && room.live.failure().is_none();
    let w = room.now();
    let honest_open = room.humans[honest]
        .route
        .watch_standby(w)
        .unwrap()
        .is_none();
    let flooder_route_live = room.routes[flooder].failure().is_none();
    assert!(standby_healthy, "{:?}", room.standby.failure());
    assert!(kept_committing && honest_open && flooder_route_live);
    assert_eq!(ingress.links_closed, 1, "{ingress:?}");
    assert!(room.standby.pending_events() <= migration::PEER_EVENT_RECORDS * 2);

    // Drop the original; the standby still promotes on its watch and routes
    // only the member whose prepared link stayed open.
    let honest_player = room.humans[honest].player;
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        mut humans,
        clock,
        ..
    } = room;
    drop(routes);
    drop(live);
    drop(network);
    let wall = || clock.now_ms();
    let w_drop = wall();
    let mut standby = Some(standby);
    let promoted = loop {
        match standby.take().unwrap().promote() {
            Ok(promoted) => break promoted,
            Err(refused) => {
                assert!(matches!(refused.error, Error::Stale), "{:?}", refused.error);
                let mut s = *refused.standby.unwrap();
                s.poll().unwrap();
                standby = Some(s);
            }
        }
        assert!(wall() - w_drop < 2000, "standby did not promote");
        std::thread::sleep(Duration::from_millis(1));
    };
    let (mut links, _recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let routed: Vec<u64> = links.players().collect();
    assert_eq!(
        routed,
        [honest_player],
        "only the open prepared link is routed"
    );
    let t = Instant::now();
    let progress_after_hang = loop {
        links.flush(wall()).unwrap();
        if let Some(p) = humans[honest].route.watch_standby(wall()).unwrap() {
            break p;
        }
        bounded(t);
    };
    assert_eq!(progress_after_hang.final_receipt.term, 0);
    println!(
        "TWANG MEMBER FLOOD reliable_frames={frames} lossy=64 links_closed={} lossy_dropped={} closed_dropped={} churn_collapsed={} standby_latched={} kept_committing={kept_committing} commits_after_flood={commits} other_link_open={honest_open} flooder_player_route_live={flooder_route_live} promoted=true routed={routed:?}",
        ingress.links_closed,
        ingress.lossy_dropped,
        ingress.closed_dropped,
        ingress.churn_collapsed,
        !standby_healthy,
    );
}

/// A member kicked in the armed lobby keeps no prepared link to the
/// standby. Once the standby installs the batch that retires it, its link is
/// closed (no later membership certificate reaches it), and at the takeover
/// the standby routes, and announces `Promote` to, only the member still in
/// the room.
#[test]
fn a_member_that_left_before_the_takeover_gets_nothing_at_takeover() {
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    let (leaver, stayer) = (1usize, 2usize);
    let standby_at = {
        let (addr, token) = room.standby.control_listener().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())),
            token,
            root.standby,
        )
    };
    let warm_binding = session_binding(&root, 0, LinkRole::ControlPlayer, LinkRole::Standby);
    let prepared = |i: usize, room: &mut ArmedRoom| {
        dial(&cfg, &ids[i], &standby_at, warm_binding.clone(), || {
            room.poll_standby();
        })
        .expect("prepared control link")
    };
    let mut gone = prepared(leaver, &mut room);
    let stayer_link = prepared(stayer, &mut room);
    room.humans[stayer]
        .route
        .prepare_standby(stayer_link)
        .unwrap();
    for tick in 1..=3 {
        room.tick((tick == 2).then_some(true), false);
    }
    let (player, slot) = (room.humans[leaver].player, room.humans[leaver].slot);
    room.idle[leaver] = true;
    room.kick = Some(slot);
    room.tick(None, false);
    assert!(!is_member(&image_of(&room), player), "the kick did not depart");
    let t = Instant::now();
    let mut closed = false;
    while !closed {
        room.tick(None, false);
        while let Some(event) = gone.poll() {
            closed |= matches!(
                event,
                ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)
            );
        }
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the standby kept the departed member's prepared link"
        );
    }
    for _ in 0..3 {
        room.tick(None, false);
    }
    assert!(room.standby.failure().is_none(), "{:?}", room.standby.failure());
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    // The departed key dials the standby again after the prune. No install
    // follows before the takeover, so the standby still holds that link at
    // promotion: only the membership at C keeps it out.
    let mut again = prepared(leaver, &mut room);
    for _ in 0..3 {
        room.poll_standby();
    }

    // The original goes; only the member still in the room is routed.
    let stayer_player = room.humans[stayer].player;
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        mut humans,
        clock,
        ..
    } = room;
    drop(routes);
    drop(live);
    drop(network);
    let wall = || clock.now_ms();
    let w_drop = wall();
    let mut standby = Some(standby);
    let promoted = loop {
        match standby.take().unwrap().promote() {
            Ok(promoted) => break promoted,
            Err(refused) => {
                assert!(matches!(refused.error, Error::Stale), "{:?}", refused.error);
                let mut s = *refused.standby.unwrap();
                s.poll().unwrap();
                standby = Some(s);
            }
        }
        assert!(wall() - w_drop < 2000, "standby did not promote");
        std::thread::sleep(Duration::from_millis(1));
    };
    let (mut links, _recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let routed: Vec<u64> = links.players().collect();
    assert_eq!(routed, [stayer_player], "only the member still in the room");
    let t = Instant::now();
    while humans[stayer].route.watch_standby(wall()).unwrap().is_none() {
        links.flush(wall()).unwrap();
        bounded(t);
    }
    // Its second link is closed with nothing on it, not even `Promote`.
    let t = Instant::now();
    loop {
        links.flush(wall()).unwrap();
        match again.poll() {
            Some(ClientNetEvent::Disconnected { .. } | ClientNetEvent::Failed(_)) => break,
            Some(ClientNetEvent::Reliable(_) | ClientNetEvent::Lossy(_)) => {
                panic!("the departed member's second link heard from the successor")
            }
            _ => bounded(t),
        }
    }
}

/// The signed controls in single-frame wires (sequence numbers).
fn control_sequences(root: &Root, wires: &[Vec<u8>]) -> Vec<u64> {
    wires
        .iter()
        .filter_map(|w| {
            Frame::decode(w)
                .ok()
                .filter(|f| f.count == 1 && f.kind == PacketKind::Control)
                .and_then(|f| PlayerControl::decode(root, &f.payload).ok())
                .map(|c| c.sequence)
        })
        .collect()
}

/// The original phone host's own player runs in process through Fray's real
/// player path, and only for the original's own key and sender:
/// - any other member's keys (the standby device's, a remote human's) are
///   refused before anything is bound or claimed;
/// - Fray refuses a host-key endpoint on its own counter;
/// - the route's controls are numbered from the original's one sender
///   counter, interleaved with the original's own allocations;
/// - it shares the original's replay ledger: an authenticated contradiction
///   seen by any host-key endpoint on that sender closes the route too.
#[test]
fn host_self_route_is_admitted_only_for_the_originals_own_key_and_sender() {
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = descriptor.root.clone();
    let armed = source.armed.clone();
    let initial = SessionImage::decode(&root, receiver.sequencer.image()).unwrap();
    let initial_hash = state_hash(&initial.encode(&root).unwrap()).unwrap();
    let member_of = |key: [u8; 32]| {
        root.members
            .iter()
            .find(|m| m.key == Some(key))
            .unwrap()
            .player
    };
    let now = clock.now_ms();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    // The original's own index-0 certificate, learned over the pair link.
    let membership = live.armed_membership().clone();
    let mut me = lobby.me.unwrap();
    // Other members' keys: the standby device and a remote human.
    let mut refused = vec![];
    for id in &lobby.identities {
        let key = id.pubkey().to_bytes();
        let capability =
            CapabilityAck::sign(&root, member_of(key), initial_hash, 1, id.keys()).unwrap();
        let attached = migration::HostSelfRoute::attach(
            &mut live,
            &mut me,
            &armed,
            &capability,
            id.keys().clone(),
        );
        refused.push(attached.err() == Some(Error::Unauthorized));
    }
    assert_eq!(
        refused,
        [true, true],
        "another member's key got a self route"
    );
    let host_player = member_of(root.host);
    let capability =
        CapabilityAck::sign(&root, host_player, initial_hash, 1, lobby.original.keys()).unwrap();
    let policy = EndpointPolicy {
        descriptor: descriptor.clone(),
        role: LinkRole::Original,
        promotion: None,
        membership: Some(membership.clone()),
    };
    let binding = session_binding(&root, 0, LinkRole::Player, LinkRole::Original);
    let bound = |side, tls| {
        Channel::new_bound(&policy, binding.clone(), side, root.host, root.host, tls).unwrap()
    };
    // Fray: a host-key endpoint must share the original's sender.
    let own_counter = PlayerEndpoint::new(
        descriptor.clone(),
        &armed,
        &capability,
        membership.clone(),
        bound(ChannelSide::Client, [0x51; 32]),
        lobby.original.keys().clone(),
    )
    .err();
    assert_eq!(
        own_counter,
        Some(Error::Invalid("authority player must share its sender"))
    );
    let mut route = migration::HostSelfRoute::attach(
        &mut live,
        &mut me,
        &armed,
        &capability,
        lobby.original.keys().clone(),
    )
    .unwrap();
    assert_eq!(route.player(), host_player);
    // One namespace: the original allocates, the route signs, the original
    // allocates again; every number is fresh and in order.
    let sender = live.sender_sequence();
    let before = sender.allocate().unwrap();
    let step = route
        .step(&mut me, live.primary(), 0, now, |c| {
            c.set_ready(true);
            Ok(())
        })
        .unwrap();
    assert!(!step.batch.reliable.is_empty(), "no own intent journaled");
    let signed = control_sequences(&root, &step.sent);
    let after = sender.allocate().unwrap();
    let shared = !signed.is_empty() && signed.iter().all(|n| before < *n && *n < after);
    assert!(
        shared,
        "self route controls {signed:?} not from the original's counter ({before}, {after})"
    );
    assert_eq!(route.queue().pending().count(), signed.len());
    // One ledger: an authenticated contradiction on another host-key
    // endpoint over the same sender closes the route as well.
    let mut sibling = PlayerEndpoint::new_with_sender(
        descriptor.clone(),
        &armed,
        &capability,
        membership,
        bound(ChannelSide::Client, [0x6a; 32]),
        lobby.original.keys().clone(),
        live.sender_sequence(),
    )
    .unwrap();
    let mut server = Channel::new_bound(
        &policy,
        binding.clone(),
        ChannelSide::Server,
        root.host,
        root.host,
        [0x6a; 32],
    )
    .unwrap();
    let mut contradiction = initial;
    *contradiction.game.last_mut().unwrap() ^= 1;
    let other =
        Sequencer::arm_session(root.clone(), contradiction, lobby.identities[0].keys()).unwrap();
    let certificate = other
        .membership_certificate(lobby.identities[0].keys())
        .unwrap();
    server
        .enqueue(PacketKind::Control, &certificate.encode(&root).unwrap())
        .unwrap();
    while let Some(wire) = server.poll_send(0).unwrap() {
        let _ = sibling.receive(&wire, 0, |_, _, _| panic!("no native player code"));
    }
    let closed = route
        .step(&mut me, live.primary(), 16, now, |_| Ok(()))
        .err();
    assert_eq!(
        closed,
        Some(Error::Closed),
        "the self route kept its own ledger"
    );
    assert!(route.failure().is_some());
    println!(
        "TWANG HOST SELF ROUTE other_keys_refused={refused:?} own_counter_refused=true shared_sender=true controls={signed:?} between=({before}, {after}) shared_ledger_closed=true"
    );
}

/// Term 0, armed: the standby device's own player (its ordinary
/// `Player -> Original` route on the standby's shared sender), the original
/// phone host's own player (the in-process self route on the original's
/// sender), a remote human and five bots all play: reliable intents and
/// views through their real routes. At every commit the standby's image
/// equals the original's and every acknowledged output is pruned; every
/// reliable output is applied exactly once by each human.
///
/// Two frame hitches in play, 70 ms and 150 ms. A batch spanning more
/// than 50 ms of game time is refused (`Bounds`) without latching; the
/// original then catches up in back-to-back batches of at most 50 ms with
/// the actual security time, and the room carries on with no clamp.
#[test]
fn armed_host_and_standby_own_players_play_with_a_remote_human_and_bots() {
    let (mut room, _, _) = open_armed_room_own::<2>(false, true);
    let own_player = room.own.as_ref().unwrap().player;
    let standby_player = room.humans[0].player;
    let violations_at = |room: &ArmedRoom| room.live.authority().violations().1;
    let violations0 = violations_at(&room);
    let mut hitches = vec![];
    let mut in_play = 0;
    while in_play < 160 {
        let tick = room.commits + 1;
        room.tick((tick == 2).then_some(true), tick == 10);
        let balls = room.live.authority().phase() == twang_session::HostPhase::Playing
            && room
                .live
                .authority()
                .ledger()
                .iter()
                .any(|(_, s)| matches!(s, BallState::OnField(_)));
        if !balls && in_play == 0 {
            assert!(room.commits < 600, "the match never put balls in play");
            continue;
        }
        in_play += 1;
        if in_play == 40 || in_play == 100 {
            let hitch = if in_play == 40 { 70 } else { 150 };
            let committed = room.live.primary().receipt().logical_ms;
            let index = room.live.primary().receipt().index;
            let target = committed + 16 + hitch;
            // The whole hitch in one batch is refused, unlatched, and
            // nothing was staged or installed.
            let mut queues: Vec<&PlayerQueue> = room.routes.iter().map(|r| r.queue()).collect();
            queues.push(room.own.as_ref().unwrap().route.queue());
            let whole = room.live.stage(
                migration::BatchTime {
                    logical_ms: target,
                    security_ms: target,
                    held_ms: 0,
                },
                &queues,
                &Default::default(),
                |_, _| panic!("a refused batch ran native work"),
            );
            assert_eq!(whole, Err(Error::Bounds));
            assert!(room.live.failure().is_none() && !room.live.has_pending());
            assert_eq!(room.live.primary().receipt().index, index);
            let extra = room.catch_up_batches;
            room.hitch += hitch;
            room.tick(None, false);
            let caught_up =
                room.live.primary().receipt().logical_ms == room.game() && room.game() == target;
            assert!(
                caught_up,
                "game time not caught up after a {hitch} ms hitch"
            );
            hitches.push((hitch, room.catch_up_batches - extra));
        }
    }
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    assert!(room.native_equal && room.outbox_pruned);
    assert!(room.max_span <= migration::MAX_BATCH_LOGICAL_MS);
    // 70 + 16 ms takes two batches, 150 + 16 ms four.
    assert_eq!(hitches, [(70, 1), (150, 3)]);
    let violations = violations_at(&room) - violations0;
    assert_eq!(violations, 0, "{:?}", room.live.authority().violations().0);
    // Exactly once: each human applied every published reliable output and
    // none twice; the host's own player likewise.
    for h in &room.humans {
        let published = room.published.get(&h.player).map_or(0, Vec::len) as u64;
        assert_eq!(h.route.endpoint().journals().0.applied(), published);
        assert_eq!(h.route.applied(), published);
    }
    let o = room.own.as_ref().unwrap();
    let (delivery, intents) = o.route.endpoint().journals();
    assert!(o.published > 0, "no output for the host's own player");
    assert_eq!(
        (delivery.applied(), o.applied, o.duplicates),
        (o.published, o.published, 0)
    );
    // Its intents committed in order; its views reached the authority.
    assert!(!o.journaled.is_empty() && intents.tail() == o.journaled.len() as u64);
    assert_eq!(room.mark(own_player).input, intents.tail());
    assert!(room.views_selected.get(&own_player).copied().unwrap_or(0) > 0);
    assert!(
        room.views_selected
            .get(&standby_player)
            .copied()
            .unwrap_or(0)
            > 0
    );
    let standby_intents = room.humans[0].journaled.len();
    assert!(standby_intents > 0);
    // Applied ACKs pruned the host player's outbox like a remote human's.
    assert_eq!(room.mark(own_player).output_ack, o.published);
    let own_outbox = room
        .live
        .primary()
        .outbox()
        .filter(|r| r.output.recipient == own_player && r.output.delivery == Delivery::Reliable)
        .filter(|r| r.receipt.index < room.batches)
        .count();
    assert_eq!(own_outbox, 0);
    println!(
        "TWANG OWN PLAYERS commits={} batches={} in_play={in_play} host_published={} host_applied={} host_duplicates={} host_intents={} host_views_selected={} standby_intents={standby_intents} standby_views_selected={} remote_applied={} native_equal={} outbox_pruned={} max_outbox={} ledger_violations={violations}",
        room.commits,
        room.batches,
        o.published,
        o.applied,
        o.duplicates,
        intents.tail(),
        room.views_selected[&own_player],
        room.views_selected[&standby_player],
        room.humans[1].route.applied(),
        room.native_equal,
        room.outbox_pruned,
        room.max_outbox,
    );
    println!(
        "TWANG TERM0 HITCH hitches_ms_extra_batches={hitches:?} whole_batch_refused_unlatched=true caught_up=true max_span_ms={} original_failure=none standby_failure=none",
        room.max_span
    );
}

/// The original learns every standby-signed membership certificate over the
/// pair link (Fray's C1), never from the standby object: index 0 is in the
/// finished `Primary`, and each receipt's certificate arrives as
/// `RuntimeEvent::Membership` after that receipt's `Committed`, equal byte
/// for byte to the one the standby installed. Twang has no membership-changing
/// receipt in term 0 yet (departures do not reach membership), so this checks
/// index 0 and the certificate of every receipt.
#[test]
fn original_learns_each_membership_certificate_over_the_pair_link() {
    const COMMITS: u64 = 6;
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = descriptor.root.clone();
    // The test's oracle: the standby's own installed certificates.
    let standby_armed = receiver
        .sequencer
        .membership_certificate(lobby.identities[0].keys())
        .unwrap()
        .encode(&root)
        .unwrap();
    let mut standby = migration::LiveStandby::new(
        descriptor.clone(),
        receiver,
        lobby.identities[0].clone(),
        true,
        clock,
    )
    .unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    // Index 0 is there from the start, before any `poll`.
    assert_eq!(
        live.armed_membership().encode(&root).unwrap(),
        standby_armed
    );
    assert_eq!(
        live.frontier_membership().unwrap().encode(&root).unwrap(),
        standby_armed
    );
    assert_eq!(&live.armed_membership().receipt, live.primary().receipt());
    let mut learned = vec![live.armed_membership().receipt.index];
    for tick in 1..=COMMITS {
        assert!(live
            .stage(
                migration::BatchTime {
                    logical_ms: tick * 16,
                    security_ms: tick * 16,
                    held_ms: 0,
                },
                &[],
                &Default::default(),
                |h, _| {
                    if tick == 1 {
                        h.start(16).map_err(|_| Error::Closed)?;
                    }
                    Ok(())
                },
            )
            .unwrap());
        let tick_started = Instant::now();
        let mut installed: Option<Vec<u8>> = None;
        let mut committed = false;
        let mut certificate: Option<MembershipCertificate> = None;
        while certificate.is_none() {
            for receipt in standby.poll().unwrap() {
                assert_eq!(receipt.index, tick);
                let ours = standby.membership_certificate().unwrap();
                assert_eq!(ours.receipt, receipt);
                installed = Some(ours.encode(&root).unwrap());
            }
            for event in live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Committed { .. } => {
                        assert!(!committed, "receipt {tick} committed twice");
                        assert_eq!(live.primary().receipt().index, tick);
                        committed = true;
                    }
                    migration::RuntimeEvent::Membership(c) => {
                        assert!(
                            committed,
                            "certificate for receipt {} before its Committed",
                            c.receipt.index
                        );
                        assert!(certificate.is_none(), "two certificates for {tick}");
                        assert_eq!(&c.receipt, live.primary().receipt());
                        assert_eq!(live.membership_certificate(), Some(&c));
                        assert_eq!(live.frontier_membership().unwrap(), &c);
                        let standby_bytes = installed.as_ref().expect(
                            "certificate reached the original before the standby installed",
                        );
                        assert_eq!(
                            &c.encode(&root).unwrap(),
                            standby_bytes,
                            "the original's certificate for receipt {tick} differs from the standby's"
                        );
                        certificate = Some(c);
                    }
                    migration::RuntimeEvent::Promoted(_) => panic!("unexpected promotion"),
                }
            }
            // Fray already holds the certificate for this receipt: the runner
            // must have reported it in the same poll.
            assert!(
                certificate.is_some()
                    || live.membership_certificate().map(|c| &c.receipt)
                        != Some(live.primary().receipt())
                    || !committed,
                "no Membership event for receipt {tick}"
            );
            if certificate.is_none() {
                bounded(tick_started);
            }
        }
        learned.push(certificate.unwrap().receipt.index);
        // The term-0 index-0 certificate stays for the armed receipt.
        assert_eq!(
            live.armed_membership().encode(&root).unwrap(),
            standby_armed
        );
    }
    assert_eq!(learned, (0..=COMMITS).collect::<Vec<_>>());
    assert!(live.failure().is_none() && standby.failure().is_none());
    println!(
        "ORIGINAL MEMBERSHIP OVER PAIR LINK index0_from_primary=true receipts={COMMITS} each_after_committed=true byte_equal_to_standby=true"
    );
}

/// A late initial route: the original commits receipts 1..=3 first, and only
/// then does the host's own player attach. Its player half (endpoint and
/// channel) stays on the armed certificate 0 while its queue takes the
/// frontier certificate N, so Fray's `PlayerInbox::new` checks that N follows
/// 0. The player then plays: its controls commit, and its outputs are applied
/// and acknowledged. An attach between receipt 3's `Committed` and its
/// trailing `Membership` (held back at a test-driven standby) is refused with
/// `Gap`, latches nothing, and the retry after `Membership` succeeds.
#[test]
fn late_self_route_attaches_on_the_frontier_certificate_and_plays() {
    const BEFORE: u64 = 3;
    const PLAY: u64 = 12;
    // The game starts after the attach. A late route is not sent the outputs
    // committed before it (it publishes only the adopted commit's records),
    // so a player with earlier outputs would stop at a delivery `Gap`.
    const START: u64 = BEFORE + 1;
    let mut lobby = Lobby::new();
    let (descriptor, source, receiver, _, clock) = complete_bootstrap(&mut lobby);
    let root = descriptor.root.clone();
    let armed = source.armed.clone();
    let initial = state_hash(receiver.sequencer.image()).unwrap();
    let migration::StandbyBootstrap {
        original_peer: peer,
        sequencer,
        channel,
        mut network,
        mut ingress,
        ..
    } = receiver;
    let standby_keys = lobby.identities[0].keys().clone();
    let mut replica =
        StandbyActor::new(descriptor.clone(), sequencer, channel, clock.now_ms()).unwrap();
    let mut live = migration::LivePrimary::new(
        descriptor.clone(),
        source,
        lobby.host,
        lobby.bots,
        lobby.original.clone(),
        clock,
    )
    .unwrap();
    let admission = lobby.admission.clone();
    let services = || migration::Services {
        admission: Some(admission.clone()),
        presence: Some(twang_session::presence::signer_from_keys(&standby_keys)),
    };
    // The test-driven standby: install what the original sends and send its
    // replies, holding back control records (the certificate) when asked.
    let mut held: Vec<Vec<u8>> = Vec::new();
    let mut pump = |hold: bool| {
        let now = clock.now_ms();
        for _ in 0..MAX_BATCH {
            match network.poll() {
                None => break,
                Some(HostNetEvent::Reliable { peer: p, bytes }) if p == peer => {
                    ingress.enqueue(bytes).unwrap()
                }
                Some(other) => panic!("unexpected pair event {other:?}"),
            }
        }
        for _ in 0..MAX_BATCH {
            let Some(_) = ingress
                .poll(|wire| {
                    replica.receive(
                        wire,
                        now,
                        &standby_keys,
                        Activity::Advancing,
                        |candidate, _, _| {
                            migration::validate_candidate(&root, candidate, services())
                        },
                    )
                })
                .unwrap()
            else {
                break;
            };
        }
        if !hold {
            for wire in held.drain(..) {
                network.send_reliable(peer, wire);
            }
        }
        while let Some(wire) = replica.poll_send(now).unwrap() {
            if hold && Frame::decode(&wire).unwrap().kind == PacketKind::Control {
                held.push(wire);
            } else {
                network.send_reliable(peer, wire);
            }
        }
    };
    let host_player = root
        .members
        .iter()
        .find(|m| m.key == Some(root.host))
        .unwrap()
        .player;
    let capability =
        CapabilityAck::sign(&root, host_player, initial, 1, lobby.original.keys()).unwrap();
    let mut me = lobby.me.unwrap();
    let mut hands = twang_session::BotPlayer::new(Difficulty::Hard, 71);
    let mut route: Option<migration::HostSelfRoute> = None;
    let mut gap_refused = false;
    let mut applied = 0u64;
    for tick in 1..=BEFORE + PLAY {
        let game = tick * 16;
        if let Some(r) = route.as_mut() {
            r.step(&mut me, live.primary(), game, clock.now_ms(), |c| {
                if tick == BEFORE + 1 {
                    c.set_ready(true);
                }
                hands.drive(c, game);
                Ok(())
            })
            .unwrap();
        }
        {
            let queues: Vec<&PlayerQueue> = route.iter().map(|r| r.queue()).collect();
            assert!(live
                .stage(
                    migration::BatchTime {
                        logical_ms: game,
                        security_ms: game,
                        held_ms: 0,
                    },
                    &queues,
                    &Default::default(),
                    |h, _| {
                        if tick == START {
                            h.start(game).map_err(|_| Error::Closed)?;
                        }
                        Ok(())
                    },
                )
                .unwrap());
        }
        let gap_tick = tick == BEFORE;
        let started = Instant::now();
        let mut committed = false;
        let mut membership = false;
        while !committed || !membership {
            pump(gap_tick && !committed);
            for event in live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Committed {
                        outputs,
                        selected_views,
                        ..
                    } => {
                        assert_eq!(live.primary().receipt().index, tick);
                        if let Some(r) = route.as_mut() {
                            r.refresh(live.primary()).unwrap();
                            r.discard_views(&selected_views);
                            r.publish(live.primary(), &outputs, clock.now_ms()).unwrap();
                        }
                        committed = true;
                    }
                    migration::RuntimeEvent::Membership(c) => {
                        assert!(committed, "certificate before its Committed");
                        assert_eq!(&c.receipt, live.primary().receipt());
                        membership = true;
                    }
                    migration::RuntimeEvent::Promoted(_) => panic!("unexpected promotion"),
                }
            }
            if gap_tick && committed && !membership && !gap_refused {
                // Receipt 3 committed; its certificate is still held back.
                assert_eq!(
                    live.membership_certificate().unwrap().receipt.index,
                    BEFORE - 1
                );
                let early = migration::HostSelfRoute::attach(
                    &mut live,
                    &mut me,
                    &armed,
                    &capability,
                    lobby.original.keys().clone(),
                );
                assert_eq!(
                    early.err(),
                    Some(Error::Gap),
                    "attach on a trailing certificate"
                );
                assert!(live.failure().is_none(), "a trailing certificate latched");
                gap_refused = true;
            }
            if let Some(r) = route.as_mut() {
                let polled = r.poll(&mut me, live.primary(), game, clock.now_ms());
                assert!(polled.error.is_none(), "late route: {:?}", polled.error);
                for received in polled.received {
                    if let Some(PlayerEvent::Output {
                        delivery: Delivery::Reliable,
                        applied: true,
                        ..
                    }) = received.event
                    {
                        applied += 1;
                    }
                }
            }
            if !committed || !membership {
                bounded(started);
            }
        }
        if tick == BEFORE {
            // Retry after the trailing certificate arrived.
            let r = migration::HostSelfRoute::attach(
                &mut live,
                &mut me,
                &armed,
                &capability,
                lobby.original.keys().clone(),
            )
            .expect("attach after the trailing certificate");
            assert_eq!(r.player(), host_player);
            // The queue is on the frontier certificate N; the endpoint on 0.
            assert_eq!(r.queue().receipt().index, BEFORE);
            assert_eq!(live.frontier_membership().unwrap().receipt.index, BEFORE);
            assert_eq!(live.armed_membership().receipt, armed.receipt);
            route = Some(r);
        }
    }
    assert!(gap_refused);
    let r = route.unwrap();
    assert!(r.failure().is_none());
    let (delivery, intents) = r.endpoint().journals();
    let mark = live
        .primary()
        .receipt()
        .watermarks
        .iter()
        .find(|m| m.player == host_player)
        .unwrap()
        .clone();
    assert!(intents.tail() > 0, "the late player sent no control");
    assert!(
        mark.input >= intents.tail(),
        "late player's controls not committed: input {} < {}",
        mark.input,
        intents.tail()
    );
    assert!(applied > 0, "late player applied no output");
    assert!(
        mark.output_ack > 0,
        "late player's Applied ACKs never committed"
    );
    assert!(live.failure().is_none());
    println!(
        "LATE SELF ROUTE commits_before_attach={BEFORE} gap_refused_unlatched=true retry_attached=true intents={} input_mark={} applied={applied} delivery_applied={} output_ack={}",
        intents.tail(),
        mark.input,
        delivery.applied(),
        mark.output_ack
    );
}

/// The committed session image of the armed original.
fn image_of(room: &ArmedRoom) -> SessionImage {
    SessionImage::decode(&room.root, room.live.primary().committed_image()).unwrap()
}
/// Close human `i`'s player link (its device stops running frames) and pump
/// until the original's listener reports it gone and its route has parked.
fn drop_link(room: &mut ArmedRoom, i: usize) {
    room.idle[i] = true;
    room.humans[i].route.network_mut().close();
    let t = Instant::now();
    while !room.routes[i].drained() {
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        bounded(t);
    }
    assert_eq!(room.routes[i].failure(), Some(&Error::Closed));
}
fn is_member(image: &SessionImage, player: u64) -> bool {
    image.members.iter().any(|m| m.player == player)
}

/// Term-0 link drops over actual QUIC player routes. The drop itself retires
/// no one: the route parks, the game is not fed its transport `Left`, and
/// Twang's silence rules never remove a seat (a silent ready player is only
/// made not ready), so the player stays a member with its native seat. One
/// test runs every scenario, one room at a time, to keep the suite's peak
/// load where the real-time takeover tests expect it.
#[test]
fn term0_link_drops_park_the_route() {
    a_link_drop_parks_and_the_room_commits_on();
    intents_held_on_a_dropped_link_are_committed();
    the_standby_seat_parks_like_any_human();
}

/// A term-0 human's player link drops in the countdown. Its route parks; the
/// player stays a member and a native seat (no `Left` reaches the native
/// authority), its watermark is not retired and the revision does not move,
/// while the room commits on. A new connection with its key is still
/// admitted by the pinned listener (it is a member), but no route attaches.
fn a_link_drop_parks_and_the_room_commits_on() {
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    // humans[0] is the standby device's own seat.
    let leaver = 2usize;
    let player = room.humans[leaver].player;
    for tick in 1..=12 {
        room.tick((tick == 2).then_some(true), tick == 10);
    }
    let phase = room.live.authority().phase();
    assert!(
        matches!(
            phase,
            twang_session::HostPhase::Countdown | twang_session::HostPhase::Playing
        ),
        "{phase:?}"
    );
    let before = image_of(&room);
    let humans_before = room.live.authority().human_count();
    let index_before = room.live.primary().receipt().index;

    drop_link(&mut room, leaver);
    let at = listener_of(&room.network.lock().unwrap(), root.host);
    let binding = session_binding(&root, 0, LinkRole::Player, LinkRole::Original);
    let _lingering = dial(&cfg, &ids[leaver], &at, binding, || {}).expect("lingering link");
    let t = Instant::now();
    while room.stray_joins.is_empty() {
        room.pump();
        bounded(t);
    }
    for _ in 0..10 {
        room.tick(None, false);
    }
    let after = image_of(&room);
    assert!(is_member(&after, player), "a link drop retired the player");
    assert!(!room.mark(player).retired);
    assert_eq!(after.membership_revision, before.membership_revision);
    assert_eq!(room.live.authority().human_count(), humans_before);
    assert!(room.departed.is_empty() && room.live.departed().is_empty());
    assert!(room.routed.is_empty());
    let commits = room.live.primary().receipt().index - index_before;
    assert!(commits >= 10);
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    assert!(room.standby.failure().is_none());
    assert!(room.native_equal);
    println!(
        "TWANG TERM0 LINK DROP PARKS phase={phase:?} commits_after_drop={commits} member=true retired=false revision={}->{} humans={}->{} lingering_admitted=true",
        before.membership_revision,
        after.membership_revision,
        humans_before,
        room.live.authority().human_count(),
    );
}

/// One frame of human `i` alone: it taps `ready` (a reliable intent) and
/// flushes. Returns the wires its link sent.
fn step_one(room: &mut ArmedRoom, i: usize, ready: bool) -> usize {
    let game = room.game();
    let now = room.client_now(i);
    let h = &mut room.humans[i];
    let step = h
        .route
        .step(&mut h.client, game, now, |c| {
            c.set_ready(ready);
            Ok(())
        })
        .unwrap();
    h.journaled.extend(step.batch.reliable);
    step.sent.len() + h.route.flush(now).unwrap().len()
}

/// Intents a dropped link already delivered are not lost. The leaver's
/// route has a stalled host clock, so the channel's ingress budget does not
/// refill: after a burst of `Ready` taps, the last frames (the final tap
/// among them) are still held in the route's ingress when the link closes.
/// The route reads what it can at the `Left` and keeps reading on later
/// polls; it parks only once drained. Every intent is committed, and the
/// player stays a member.
fn intents_held_on_a_dropped_link_are_committed() {
    let (mut room, _, _) = open_armed_room_with::<3>(false);
    let leaver = 2usize;
    let player = room.humans[leaver].player;
    for _ in 1..=3 {
        room.tick(None, false);
    }
    room.host_frozen[leaver] = Some(room.now());
    let (mut sent, mut moved) = (0usize, 0usize);
    let mut ready = false;
    let mut taps = 0;
    while room.routes[leaver].held_ingress_bytes() == 0 {
        ready = !ready;
        taps += 1;
        assert!(taps < 480, "the ingress rate never held a frame");
        sent += step_one(&mut room, leaver, ready);
        let (m, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        moved += m[leaver];
    }
    // The final tap, sent right before the link closes. Wait until the
    // client's paced send queue is quiet and the original received every
    // wire, so the close loses nothing in flight.
    sent += step_one(&mut room, leaver, !ready);
    let tail = room.humans[leaver].route.endpoint().journals().1.tail();
    let t = Instant::now();
    let mut quiet = Instant::now();
    while moved < sent || quiet.elapsed() < Duration::from_millis(50) {
        let now = room.client_now(leaver);
        let wires = room.humans[leaver].route.flush(now).unwrap().len();
        if wires > 0 {
            sent += wires;
            quiet = Instant::now();
        }
        let (m, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        moved += m[leaver];
        bounded(t);
    }
    let queued = |room: &ArmedRoom| {
        room.routes[leaver]
            .queue()
            .pending()
            .last()
            .map_or(0, |(n, _)| n)
    };
    let held_bytes = room.routes[leaver].held_ingress_bytes();
    assert!(held_bytes > 0);
    assert!(
        queued(&room) < tail,
        "the final tap is not held in the ingress"
    );
    assert!(room.mark(player).input < tail);

    room.idle[leaver] = true;
    room.humans[leaver].route.network_mut().close();
    let t = Instant::now();
    while !room.routes[leaver].link_gone() {
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        bounded(t);
    }
    // The rate still holds some: the route reads on and has not parked.
    let held_at_drop = !room.routes[leaver].drained();
    room.tick(None, false);
    let read_on_while_held = !room.routes[leaver].drained();
    // The host clock runs again: the route reads the rest, then parks.
    room.host_frozen[leaver] = None;
    let t = Instant::now();
    while !room.routes[leaver].drained() {
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        bounded(t);
    }
    assert_eq!(room.routes[leaver].failure(), Some(&Error::Closed));
    assert_eq!(queued(&room).max(room.mark(player).input), tail);
    let mut ticks = 0;
    while room.mark(player).input < tail {
        room.tick(None, false);
        ticks += 1;
        assert!(ticks <= 40, "the held intents were not committed");
    }
    assert_eq!(
        room.mark(player).input,
        tail,
        "an intent the dropped link delivered was lost"
    );
    assert!(held_at_drop, "nothing was held when the link dropped");
    assert!(read_on_while_held, "the route parked with frames held");
    assert!(is_member(&image_of(&room), player));
    assert!(!room.mark(player).retired);
    assert!(room.departed.is_empty());
    for _ in 0..3 {
        room.tick(None, false);
    }
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    assert!(room.standby.failure().is_none());
    assert!(room.native_equal);
    println!(
        "TWANG TERM0 DROP DRAIN taps={taps} wires={sent} held_bytes_at_close={held_bytes} held_at_drop={held_at_drop} read_on_while_held={read_on_while_held} intents={tail} committed={} ticks_to_commit={ticks} member=true",
        room.mark(player).input,
    );
}

/// The standby device's own seat is a remote human in term 0, and its link
/// drop parks like any other: the seat stays a member and a native seat, the
/// room commits on, and the device stays the standby (it keeps installing).
fn the_standby_seat_parks_like_any_human() {
    let (mut room, _, _) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    // humans[0] is the standby device's own seat.
    let seat = 0usize;
    let player = room.humans[seat].player;
    assert!(root
        .members
        .iter()
        .any(|m| m.player == player && m.key == Some(root.standby)));
    for tick in 1..=4 {
        room.tick((tick == 2).then_some(true), false);
    }
    let before = image_of(&room);
    let humans_before = room.live.authority().human_count();
    drop_link(&mut room, seat);
    let installed_at = room.standby.receipt().index;
    for _ in 0..5 {
        room.tick(None, false);
    }
    let installs = room.standby.receipt().index - installed_at;
    let after = image_of(&room);
    assert!(is_member(&after, player), "the standby seat was retired");
    assert!(!room.mark(player).retired);
    assert_eq!(after.membership_revision, before.membership_revision);
    assert_eq!(room.live.authority().human_count(), humans_before);
    assert!(installs >= 5, "the standby stopped installing: {installs}");
    assert!(
        room.standby.failure().is_none(),
        "{:?}",
        room.standby.failure()
    );
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    assert!(room.native_equal);

    println!(
        "TWANG STANDBY SEAT PARKS member=true retired=false revision={}->{} installs_after_drop={installs} standby_role_kept=true",
        before.membership_revision, after.membership_revision,
    );
}

/// Tick the room until the membership certificate for `revision` reached
/// the pinned listener and the listener reported the retired player's link
/// gone (`Left`, so its route saw `link_dropped`). Returns the ticks taken.
fn await_membership_kick(room: &mut ArmedRoom, revision: u64, i: usize) -> usize {
    let mut ticks = 0;
    while !(room.routed.contains(&revision) && room.routes[i].link_gone()) {
        room.tick(None, false);
        ticks += 1;
        assert!(ticks < 100, "no membership kick: routed {:?}", room.routed);
    }
    ticks
}

/// A player parked for longer than `PARKED_DEPARTURE_MS` departs, measured on
/// the original's runner clock from the park (the runner clock is real time
/// and has no setter, so this test runs about 31 s). One human parks; ten
/// seconds later a second one parks. The first departs in the first batch
/// staged past its 30 s: it retires with its outbox, the revision rises and
/// the standby's certificate kicks its key off the pinned listener. The
/// second, parked about 20 s at that point, stays a member and is not
/// retired. The room never pauses.
#[test]
fn a_player_parked_past_its_grace_departs() {
    let (mut room, _, (cfg, ids, _)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    // humans[0] is the standby device's own seat.
    let (first, second) = (2usize, 1usize);
    let (p_first, p_second) = (room.humans[first].player, room.humans[second].player);
    for tick in 1..=3 {
        room.tick((tick == 2).then_some(true), false);
    }
    let before = image_of(&room);
    let humans_before = room.live.authority().human_count();
    drop_link(&mut room, first);
    let parked = room.live.parked_at(p_first).expect("park not stamped");
    let started = Instant::now();
    let mut second_parked = None;
    let mut member_until = 0;
    let departed_at = loop {
        if second_parked.is_none() && room.now() - parked >= 10_000 {
            drop_link(&mut room, second);
            second_parked = room.live.parked_at(p_second);
            assert!(second_parked.is_some(), "second park not stamped");
        }
        let staged_from = room.now() - parked;
        room.tick(None, false);
        let after = room.now() - parked;
        if !is_member(&image_of(&room), p_first) {
            break (staged_from, after);
        }
        // Still within its grace: a member, not retired, nothing departed.
        member_until = staged_from;
        assert!(!room.mark(p_first).retired);
        assert!(room.departed.is_empty(), "{:?}", room.departed);
        assert!(
            staged_from <= migration::PARKED_DEPARTURE_MS + 2_000,
            "no departure {staged_from} ms after the park"
        );
        assert!(started.elapsed() < Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(16));
    };
    // Departed only once its batch was staged past the grace.
    assert!(
        departed_at.1 > migration::PARKED_DEPARTURE_MS,
        "departed {} ms after the park",
        departed_at.1
    );
    let image = image_of(&room);
    assert!(room.mark(p_first).retired);
    assert_eq!(image.membership_revision, before.membership_revision + 1);
    assert_eq!(room.departed, [p_first]);
    assert_eq!(room.live.authority().human_count(), humans_before - 1);
    assert!(room.live.parked_at(p_first).is_none());
    assert!(!room
        .live
        .primary()
        .outbox()
        .any(|r| r.output.recipient == p_first));
    // The second player, parked for less than the grace, stays.
    let second_for = room.now() - second_parked.unwrap();
    assert!(second_for < migration::PARKED_DEPARTURE_MS);
    assert!(is_member(&image, p_second) && !room.mark(p_second).retired);
    // The membership kick: the certificate without the leaver reaches the
    // pinned listener, which refuses a new connection with its key.
    let mut ticks = 0;
    while !room.routed.contains(&image.membership_revision) {
        room.tick(None, false);
        ticks += 1;
        assert!(ticks < 100, "no membership kick: routed {:?}", room.routed);
    }
    let at = listener_of(&room.network.lock().unwrap(), root.host);
    let binding = session_binding(&root, 0, LinkRole::Player, LinkRole::Original);
    let refused = dial(&cfg, &ids[first], &at, binding, || {}).is_none();
    assert!(refused, "the departed key was admitted again");
    for _ in 0..3 {
        room.tick(None, false);
    }
    assert!(is_member(&image_of(&room), p_second));
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    assert!(room.standby.failure().is_none());
    assert!(room.native_equal);
    println!(
        "TWANG PARKED DEPARTURE grace_ms={} member_until_ms={member_until} staged_from_ms={} departed_by_ms={} revision={}->{} retired=true outbox_pruned=true routed={:?} ticks_to_kick={} rejoin_refused={refused} second_parked_ms={second_for} second_member=true max_outbox={}",
        migration::PARKED_DEPARTURE_MS,
        departed_at.0,
        departed_at.1,
        before.membership_revision,
        image.membership_revision,
        room.routed,
        ticks,
        room.max_outbox,
    );
}

/// Explicit departures in an armed room, over actual QUIC player routes.
/// One test runs both scenarios, one room at a time.
#[test]
fn explicit_departures_in_an_armed_room() {
    a_kick_in_an_armed_batch_commits_as_a_departure();
    a_takeover_with_the_standby_seat_parked_resumes_it();
    a_takeover_after_the_standby_seat_was_kept_retires_it();
}

/// The host kicks a seated human in the armed lobby, in the same batch as
/// that human's own `Ready` tap. The kick commits as a departure (it is not
/// refused as a conflict and the room does not pause): the player retires,
/// the revision rises and the standby's certificate kicks its link off the
/// pinned listener, while the room commits on.
fn a_kick_in_an_armed_batch_commits_as_a_departure() {
    let (mut room, _, _) = open_armed_room_with::<3>(false);
    let leaver = 2usize;
    let (player, slot) = (room.humans[leaver].player, room.humans[leaver].slot);
    for tick in 1..=3 {
        room.tick((tick == 2).then_some(true), false);
    }
    assert_eq!(
        room.live.authority().phase(),
        twang_session::HostPhase::Lobby
    );
    let before = image_of(&room);
    let humans_before = room.live.authority().human_count();
    let installed_at = room.standby.receipt().index;
    // The leaver's tap is queued before the kick's batch is staged.
    room.commits += 1;
    room.step_humans(Some(false));
    let tail = room.humans[leaver].route.endpoint().journals().1.tail();
    let t = Instant::now();
    while room.routes[leaver]
        .queue()
        .pending()
        .last()
        .map_or(0, |(n, _)| n)
        < tail
    {
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        bounded(t);
    }
    room.idle[leaver] = true;
    room.kick = Some(slot);
    room.finish_tick(false);
    let after = image_of(&room);
    assert!(!is_member(&after, player), "the kick did not depart");
    assert!(room.mark(player).retired);
    assert_eq!(after.membership_revision, before.membership_revision + 1);
    assert_eq!(room.departed, [player]);
    assert_eq!(room.live.authority().human_count(), humans_before - 1);
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    let ticks = await_membership_kick(&mut room, after.membership_revision, leaver);
    for _ in 0..3 {
        room.tick(None, false);
    }
    let installs = room.standby.receipt().index - installed_at;
    assert!(installs >= 4, "the standby stopped installing: {installs}");
    assert!(room.live.failure().is_none(), "{:?}", room.live.failure());
    assert!(room.standby.failure().is_none());
    assert!(room.native_equal);
    println!(
        "TWANG ARMED KICK DEPARTS input_in_batch={tail} revision={}->{} retired=true humans={}->{} routed={:?} ticks_to_kick={ticks} installs={installs} paused=false",
        before.membership_revision,
        after.membership_revision,
        humans_before,
        room.live.authority().human_count(),
        room.routed,
    );
}

/// A survivor waiting on its prepared link, recovering, then resumed.
struct KeptSurvivor {
    player: u64,
    client: ClientSession,
    hands: twang_session::BotPlayer,
    waiting: Option<migration::ClientPlayerRoute>,
    recovering: Option<migration::RecoveringPlayer>,
    /// Local time its `Resume` arrived.
    resumed: Option<u64>,
}

/// The standby device's own seat departs in a term-0 batch that also
/// addresses it, and the original dies before the next batch. The seat's
/// clock-sync `Ping` is queued when the host kicks it: the native host
/// answers a Ping before it looks the peer up, so the batch's `Pong` reaches
/// the departing seat and C keeps it, seatless. It is still a member at C,
/// so the takeover drives it as the device's `OwnSeat`. The successor's first
/// live batch then retires it (its own intent queued for that batch is not
/// fed) and drops the `OwnSeat`; the device hosts seatless, both remote
/// survivors resume, and the successor plays on.
fn a_takeover_after_the_standby_seat_was_kept_retires_it() {
    use twang_session::proto::{decode, ToClient, ToHost};
    const STEP: u64 = 48;
    let (mut room, _, (cfg, ids, descriptor)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    let svc = {
        let admission = room.admission.check.clone();
        let keys = ids[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let keys = ids[0].keys().clone();
    let ping_of = |bytes: &[u8]| matches!(decode::<ToHost>(bytes), Ok(ToHost::Ping { .. }));
    // humans[0] is the standby device's own seat; 1 and 2 survive.
    let (own_player, own_slot) = (room.humans[0].player, room.humans[0].slot);
    for _ in 1..=3 {
        room.tick(None, false);
    }
    prepare_warm(&mut room, &cfg, &ids, [1, 2]);
    // Run frames until the own seat's frame sends a clock-sync Ping.
    let mut ticks = 0;
    loop {
        room.commits += 1;
        ticks += 1;
        let journaled = room.humans[0].journaled.len();
        room.step_humans(None);
        if room.humans[0].journaled[journaled..]
            .iter()
            .any(|(_, bytes)| ping_of(bytes))
        {
            break;
        }
        room.finish_tick(false);
        assert!(ticks < 1600, "the own seat sent no Ping");
    }
    assert_eq!(
        room.live.authority().phase(),
        twang_session::HostPhase::Lobby
    );
    // The Ping is queued on the original, then the seat's link drops (its
    // route parks), and the host kicks the seat in the batch that feeds it.
    let tail = room.humans[0].route.endpoint().journals().1.tail();
    let t = Instant::now();
    while room.routes[0]
        .queue()
        .pending()
        .last()
        .map_or(0, |(n, _)| n)
        < tail
    {
        let (_, errors) = room.pump();
        assert!(errors.is_empty(), "{errors:?}");
        bounded(t);
    }
    let own_frozen = room.game();
    drop_link(&mut room, 0);
    let before = image_of(&room);
    let humans_before = room.live.authority().human_count();
    room.kick = Some(own_slot);
    room.finish_tick(false);
    let at_c = image_of(&room);
    let pong_kept = room.last_outputs.iter().any(|r| {
        r.output.recipient == own_player
            && matches!(
                decode::<ToClient>(&r.output.bytes),
                Ok(ToClient::Pong { .. })
            )
    });
    assert!(pong_kept, "the departure batch did not address the seat");
    assert!(is_member(&at_c, own_player), "the kept seat was retired");
    assert!(!room.mark(own_player).retired);
    assert_eq!(at_c.membership_revision, before.membership_revision);
    assert_eq!(room.live.authority().human_count(), humans_before - 1);
    assert!(room.departed.is_empty());
    assert!(room.native_equal);
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    let c_receipt = room.standby.receipt().clone();
    assert_eq!(c_receipt, *room.live.primary().receipt());
    let c_logical = c_receipt.logical_ms;
    let drop_local = room.game();

    // The original dies before the next batch.
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        humans,
        clock,
        ..
    } = room;
    let hung = (live, network, routes);
    let wall = || clock.now_ms();
    let w_drop = wall();
    let local = |w: u64| drop_local + w.saturating_sub(w_drop);
    let mut humans = humans.into_iter();
    let own_human = humans.next().unwrap();
    let mut survivors: Vec<KeptSurvivor> = humans
        .map(|h| KeptSurvivor {
            player: h.player,
            client: h.client,
            hands: h.hands,
            waiting: Some(h.route),
            recovering: None,
            resumed: None,
        })
        .collect();
    let survivor_ids: Vec<u64> = survivors.iter().map(|s| s.player).collect();
    let step_survivors = |survivors: &mut Vec<KeptSurvivor>| {
        let w = wall();
        for s in survivors.iter_mut() {
            if let Some(route) = s.waiting.as_mut() {
                if let Some(promotion) = route.watch_standby(w).unwrap() {
                    let route = s.waiting.take().unwrap();
                    s.recovering = Some(route.recover(&s.client, promotion, w).unwrap());
                }
            }
            if let Some(rec) = s.recovering.as_mut() {
                let lt = local(w);
                let step = rec.step(&mut s.client, Some(&mut s.hands), lt, w).unwrap();
                if step.resumed {
                    s.resumed = Some(lt);
                }
            }
        }
    };
    let promoted = match promote_on_watch(standby) {
        Ok(promoted) => promoted,
        Err(refused) => panic!("promotion refused: {:?}", refused.error),
    };
    let mut own_hands = own_human.hands;
    let (_, own_endpoint) = own_human.route.into_parts();
    let mut own = migration::OwnSeat::new(&descriptor, own_human.client, own_endpoint).unwrap();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    // A member at C: driven as the `OwnSeat`, never seatless.
    let w = wall();
    let seatless = links.drive(&mut recovery, None, &keys, local(w), w, &svc);
    assert_eq!(
        seatless.err(),
        Some(Error::Invalid(
            "own seat is a member at C: pass its OwnSeat"
        ))
    );
    let t = Instant::now();
    loop {
        step_survivors(&mut survivors);
        let w = wall();
        let phase = links
            .drive(&mut recovery, Some(&mut own), &keys, local(w), w, &svc)
            .unwrap();
        if phase == RecoveryPhase::Ready {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "recovery stalled in {phase:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let recovered = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
    let recovered_mark = |p: u64| {
        recovery
            .sequencer()
            .receipt()
            .watermarks
            .iter()
            .find(|m| m.player == p)
            .unwrap()
            .retired
    };
    // Recovery keeps the seatless seat (it is not absent); the survivors stay.
    assert!(is_member(&recovered, own_player) && !recovered_mark(own_player));
    for p in &survivor_ids {
        assert!(is_member(&recovered, *p) && !recovered_mark(*p));
    }
    let mut barrier = links.barrier(recovery, &keys, wall(), &svc).unwrap();
    let w = wall();
    let own_delta = own.ready(&mut barrier, own_frozen, local(w), w).unwrap();
    let t = Instant::now();
    loop {
        step_survivors(&mut survivors);
        if links.drive_barrier(&mut barrier, wall()).unwrap() {
            break;
        }
        bounded(t);
    }
    let (successor, _) = links.resume(barrier, &keys, wall()).unwrap();
    let own_resume_local = local(wall());
    own.resumed(c_logical, own_resume_local, Some(&mut own_hands))
        .unwrap();
    let t = Instant::now();
    while survivors.iter().any(|s| s.resumed.is_none()) {
        step_survivors(&mut survivors);
        bounded(t);
    }
    let mut routes: Vec<migration::ClientPlayerRoute> = survivors
        .iter_mut()
        .map(|s| s.recovering.take().unwrap().into_resumed().unwrap())
        .collect();
    let mut live = links
        .into_successor(successor, Some(own), None, keys)
        .unwrap();
    assert!(live.own_client().is_some());

    // Term 1: 48 ms batches. The own seat's intent of the first frame is
    // queued for batch 1, which retires the seat.
    let sec0 = wall();
    let mut retired_at = None;
    let mut index_after_retire = 0;
    let batches = 6u64;
    for k in 1..=batches {
        let logical = c_logical + k * STEP;
        for (r, s) in survivors.iter_mut().enumerate() {
            let base = s.resumed.unwrap();
            for f in 1..=3 {
                let lt = base + (k - 1) * STEP + f * 16;
                let hands = &mut s.hands;
                routes[r]
                    .step(&mut s.client, lt, wall(), |c| {
                        hands.drive(c, lt);
                        if k == 1 && f == 1 {
                            c.set_ready(true);
                        }
                        Ok(())
                    })
                    .unwrap();
            }
        }
        if k == 1 {
            let lt = own_resume_local + 16;
            live.own_frame(lt, |c| {
                c.set_ready(true);
                Ok(())
            })
            .unwrap();
            let (_, intents) = live.own_journals().unwrap();
            assert!(
                intents.pending().count() > 0,
                "no own-seat intent queued for the retiring batch"
            );
        }
        let t = Instant::now();
        loop {
            live.poll(wall()).unwrap();
            let arrived = survivors.iter().enumerate().all(|(r, s)| {
                let tail = routes[r].endpoint().journals().1.tail();
                let queued = live
                    .queue(s.player)
                    .unwrap()
                    .pending()
                    .last()
                    .map_or(0, |(n, _)| n);
                let mark = live
                    .receipt()
                    .watermarks
                    .iter()
                    .find(|m| m.player == s.player)
                    .unwrap()
                    .input;
                mark.max(queued) >= tail
            });
            if arrived {
                break;
            }
            bounded(t);
        }
        assert!(live
            .stage(
                migration::BatchTime {
                    logical_ms: logical,
                    security_ms: sec0 + (logical - c_logical),
                    held_ms: 0,
                },
                |_, _| Ok(()),
            )
            .unwrap());
        let commit = live.commit(wall()).unwrap();
        let image = SessionImage::decode(&root, live.image()).unwrap();
        if k == 1 {
            assert!(!is_member(&image, own_player), "the seat was not retired");
            assert!(live
                .receipt()
                .watermarks
                .iter()
                .any(|m| m.player == own_player && m.retired));
            assert_eq!(image.membership_revision, recovered.membership_revision + 1);
            assert!(live.own_client().is_none(), "the OwnSeat was kept");
            retired_at = Some(commit.index);
        }
        for p in &survivor_ids {
            assert!(is_member(&image, *p));
        }
        let t = Instant::now();
        loop {
            live.flush(wall());
            for (r, s) in survivors.iter_mut().enumerate() {
                let lt = s.resumed.unwrap() + k * STEP;
                let polled = routes[r].poll(&mut s.client, lt, wall());
                assert!(polled.error.is_none(), "survivor {r}: {:?}", polled.error);
            }
            if routes
                .iter()
                .all(|r| r.newest_receipt().is_some_and(|(_, i)| i >= commit.index))
            {
                break;
            }
            bounded(t);
        }
        index_after_retire = commit.index;
    }
    let commits_after = index_after_retire - retired_at.unwrap();
    assert!(commits_after >= batches - 1);
    assert!(live.failure().is_none(), "{:?}", live.failure());
    assert!(routes.iter().all(|r| r.failure().is_none()));
    println!(
        "TWANG KEPT OWN SEAT TAKEOVER ping_ticks={ticks} pong_kept={pong_kept} member_at_c=true seatless_refused=true recovered_member=true own_delta_ms={own_delta} retired_in_first_batch=true own_seat_dropped=true term1_commits={batches} commits_after_retire={commits_after} survivors_resumed={}",
        survivors.len(),
    );
    drop(hung);
}

/// The standby device's own seat parks (its term-0 link dropped, well inside
/// the grace), then the original hangs and the standby takes over. The
/// parked seat is still a member and still local to the device, so the
/// takeover drives it as its `OwnSeat`: driving it seatless is refused before
/// recovery is touched, recovery retains, replays and seals it, and it is
/// confirmed at the barrier, resumes at `Resume` and runs in the successor.
/// Only the absent remote humans and the original's seat depart.
fn a_takeover_with_the_standby_seat_parked_resumes_it() {
    let (mut room, _, (_, ids, descriptor)) = open_armed_room_with::<3>(false);
    let root = room.root.clone();
    let svc = {
        let admission = room.admission.check.clone();
        let keys = ids[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let keys = ids[0].keys().clone();
    let own_player = room.humans[0].player;
    // Long enough for the seat's clock sync to settle.
    for tick in 1..=16 {
        room.tick((tick == 2).then_some(true), false);
    }
    // The seat's last frame ran at this local time.
    let own_frozen = room.game();
    drop_link(&mut room, 0);
    for _ in 0..3 {
        room.tick(None, false);
    }
    assert!(is_member(&image_of(&room), own_player));
    assert!(room.live.parked_at(own_player).is_some());
    let c_receipt = room.standby.receipt().clone();
    assert_eq!(c_receipt, *room.live.primary().receipt());
    let c_logical = c_receipt.logical_ms;
    let hang_local = room.game();
    // Hang the original: nothing polls or commits again.
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        mut humans,
        clock,
        ..
    } = room;
    let hung = (live, network, routes);
    let wall = || clock.now_ms();
    let w_hang = wall();
    let local = |w: u64| hang_local + w.saturating_sub(w_hang);
    let promoted = match promote_on_watch(standby) {
        Ok(promoted) => promoted,
        Err(refused) => panic!("promotion refused: {:?}", refused.error),
    };
    let own_human = humans.remove(0);
    let mut own_hands = own_human.hands;
    let (_, own_endpoint) = own_human.route.into_parts();
    let mut own = migration::OwnSeat::new(&descriptor, own_human.client, own_endpoint).unwrap();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let w = wall();
    let seatless = links.drive(&mut recovery, None, &keys, local(w), w, &svc);
    assert_eq!(
        seatless.err(),
        Some(Error::Invalid(
            "own seat is a member at C: pass its OwnSeat"
        ))
    );
    assert_ne!(recovery.phase(), RecoveryPhase::Failed);
    let t = Instant::now();
    loop {
        let w = wall();
        let phase = links
            .drive(&mut recovery, Some(&mut own), &keys, local(w), w, &svc)
            .unwrap();
        if phase == RecoveryPhase::Ready {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "recovery stalled in {phase:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let recovered = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
    let receipt = recovery.sequencer().receipt().clone();
    let mark = |p: u64| receipt.watermarks.iter().find(|m| m.player == p).unwrap();
    assert!(is_member(&recovered, own_player) && !mark(own_player).retired);
    let mut departed: Vec<u64> = receipt
        .watermarks
        .iter()
        .filter(|m| m.retired)
        .map(|m| m.player)
        .collect();
    departed.sort();
    let mut absent: Vec<u64> = root
        .members
        .iter()
        .filter(|m| m.key.is_some() && m.player != own_player)
        .map(|m| m.player)
        .collect();
    absent.sort();
    assert_eq!(departed, absent);
    let mut barrier = links.barrier(recovery, &keys, wall(), &svc).unwrap();
    let w = wall();
    let delta = own.ready(&mut barrier, own_frozen, local(w), w).unwrap();
    let t = Instant::now();
    while !links.drive_barrier(&mut barrier, wall()).unwrap() {
        bounded(t);
    }
    let (successor, _) = links.resume(barrier, &keys, wall()).unwrap();
    let resume_local = local(wall());
    own.resumed(c_logical, resume_local, Some(&mut own_hands))
        .unwrap();
    assert!(own.paused().is_none());
    let live = links
        .into_successor(successor, Some(own), None, keys)
        .unwrap();
    assert_eq!(
        live.own_client().and_then(|c| c.my_slot()),
        root.members
            .iter()
            .find(|m| m.player == own_player)
            .map(|m| m.seat)
    );
    assert!(live.failure().is_none());
    println!(
        "TWANG PARKED OWN SEAT TAKEOVER seatless_refused=true recovered=true own_member=true own_retired=false departed={} delta_ms={delta} resumed=true successor_own_seat=true",
        departed.len(),
    );
    drop(hung);
}

/// Outputs a device never applied before the original hung are replayed at C,
/// and each raises its session events once: on a remote survivor
/// (`RecoveringPlayer::step`) and on the standby device's own seat
/// (`SurvivorLinks::take_own_events`). Survivor A taps Ready twice while the
/// own seat and survivor B stall, so each of those two misses the host's
/// lobby broadcasts of both taps.
#[test]
fn outputs_replayed_at_c_raise_their_events_once_on_a_survivor_and_the_own_seat() {
    let (mut room, _, (cfg, ids, descriptor)) = open_armed_room_with::<3>(false);
    let svc = {
        let admission = room.admission.check.clone();
        let keys = ids[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let keys = ids[0].keys().clone();
    // humans[0] is the standby device's own seat; 1 and 2 survive.
    for _ in 1..=3 {
        room.tick(None, false);
    }
    prepare_warm(&mut room, &cfg, &ids, [1, 2]);
    let (own_player, b_player) = (room.humans[0].player, room.humans[2].player);
    room.idle[0] = true;
    room.idle[2] = true;
    room.tick(Some(true), false);
    room.tick(Some(false), false);
    let applied =
        |room: &ArmedRoom, i: usize| room.humans[i].route.endpoint().journals().0.applied();
    let (own_applied, b_applied) = (applied(&room, 0), applied(&room, 2));
    assert!(
        room.live
            .primary()
            .output_ceiling(own_player, Delivery::Reliable)
            > own_applied
            && room
                .live
                .primary()
                .output_ceiling(b_player, Delivery::Reliable)
                > b_applied,
        "no unapplied output in flight at C"
    );
    let hang_local = room.game();

    // The original hangs: nothing polls or commits again.
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        humans,
        clock,
        ..
    } = room;
    let hung = (live, network, routes);
    let wall = || clock.now_ms();
    let w_hang = wall();
    let local = |w: u64| hang_local + w.saturating_sub(w_hang);
    let mut humans = humans.into_iter();
    let own_human = humans.next().unwrap();
    let mut survivors: Vec<KeptSurvivor> = humans
        .map(|h| KeptSurvivor {
            player: h.player,
            client: h.client,
            hands: h.hands,
            waiting: Some(h.route),
            recovering: None,
            resumed: None,
        })
        .collect();
    let promoted = match promote_on_watch(standby) {
        Ok(promoted) => promoted,
        Err(refused) => panic!("promotion refused: {:?}", refused.error),
    };
    let (_, own_endpoint) = own_human.route.into_parts();
    let mut own = migration::OwnSeat::new(&descriptor, own_human.client, own_endpoint).unwrap();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    // Every reliable output recovery replays, by (recipient, sequence), and
    // the events the two devices surfaced meanwhile.
    let mut replayed: std::collections::BTreeMap<(u64, u64), Vec<u8>> = Default::default();
    let (mut own_events, mut b_events) = (Vec::new(), Vec::new());
    let t = Instant::now();
    loop {
        let w = wall();
        for s in survivors.iter_mut() {
            if let Some(route) = s.waiting.as_mut() {
                if let Some(promotion) = route.watch_standby(w).unwrap() {
                    let route = s.waiting.take().unwrap();
                    s.recovering = Some(route.recover(&s.client, promotion, w).unwrap());
                }
            }
            if let Some(rec) = s.recovering.as_mut() {
                let step = rec
                    .step(&mut s.client, Some(&mut s.hands), local(w), w)
                    .unwrap();
                if s.player == b_player {
                    b_events.extend(step.events);
                }
            }
        }
        let phase = links
            .drive(&mut recovery, Some(&mut own), &keys, local(w), w, &svc)
            .unwrap();
        own_events.extend(links.take_own_events());
        if matches!(phase, RecoveryPhase::Replay | RecoveryPhase::Draining) {
            for record in recovery.replay().unwrap() {
                if record.output.delivery == Delivery::Reliable {
                    replayed.insert(
                        (record.output.recipient, record.output.sequence),
                        record.output.bytes.clone(),
                    );
                }
            }
        }
        if phase == RecoveryPhase::Ready {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "recovery stalled in {phase:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    // Both devices applied every output above their last proven one, so
    // each message that raises an event raised it once.
    let receipt = recovery.sequencer().receipt().clone();
    let expected = |player: u64, from: u64| {
        let acked = receipt
            .watermarks
            .iter()
            .find(|m| m.player == player)
            .unwrap()
            .output_ack;
        kind_counts(
            replayed
                .range((player, from + 1)..=(player, acked))
                .map(|(_, bytes)| message_kind(bytes)),
        )
    };
    for (who, from, player, events) in [
        ("survivor B", b_applied, b_player, &b_events),
        ("the own seat", own_applied, own_player, &own_events),
    ] {
        let want = expected(player, from);
        let got = kind_counts(events.iter().map(event_kind));
        assert!(
            want.get("LobbyChanged").is_some_and(|n| *n >= 2),
            "{who} missed no lobby broadcast: {want:?}"
        );
        assert_eq!(got, want, "{who}: events from the outputs replayed at C");
    }
    println!(
        "TWANG REPLAYED EVENTS survivor_b={:?} own_seat={:?}",
        kind_counts(b_events.iter().map(event_kind)),
        kind_counts(own_events.iter().map(event_kind)),
    );
    drop(hung);
}

// ─── Arming over the room's links (slices 6.5 and 6.6) ─────────────────────
//
// From the host's choice of standby to an armed room as real
// `ToClient::Migration` / `ToHost::Migration` messages: two-phase consent,
// the pair link, activation and every human's automatic capability ACK.

use twang_session::migration::wire::Received;
use twang_session::proto::{ToClient, ToClientMigration, ToHost, ToHostMigration};
use twang_session::SessionEvent;

/// Room time for the coordinators: one monotonic clock per test.
fn ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// The host's frame: its native update (a no-op while frozen), its bots
/// (never while frozen: armed bots must not run natively), its own player,
/// then arming.
fn host_frame<const N: usize>(lobby: &mut Lobby<N>, arming: &mut migration::HostArming, now: u64) {
    // As the app does: every frame, whatever the arming state (both are
    // no-ops while frozen or armed).
    lobby.host.update(now);
    lobby.bots.update(now);
    if let Some(me) = lobby.me.as_mut() {
        me.update(now);
    }
    arm_poll(lobby, arming, now);
}

fn arm_poll<const N: usize>(
    lobby: &mut Lobby<N>,
    arming: &mut migration::HostArming,
    now: u64,
) -> migration::ArmingState {
    let net = lobby.network.0.clone();
    let mut net = net.lock().unwrap();
    arming
        .poll(&mut lobby.host, &mut lobby.bots, &mut net, now)
        .clone()
}

/// Every client's frame: its native update, then its arming coordinator (if
/// it runs one). The selected device's person says `yes` when asked. Every
/// migration message a session surfaced is also kept in `lobby.seen`.
fn client_frame<const N: usize>(
    lobby: &mut Lobby<N>,
    clients: &mut [Option<migration::ClientArming>],
    now: u64,
    yes: bool,
) {
    for (i, client) in lobby.clients.iter_mut().enumerate() {
        let events = client.update(now);
        for event in &events {
            if let SessionEvent::Migration(Received::Payload(m)) = event {
                lobby.seen[i].push(m.clone());
            }
        }
        if let Some(arming) = clients[i].as_mut() {
            let mut link = lobby.links[i].0.lock().unwrap();
            arming.poll(&mut link, &events, now);
            if arming.consent_requested() {
                arming.answer(&mut link, yes);
            }
        }
    }
}

impl<const N: usize> Lobby<N> {
    fn code(&self) -> String {
        self.network.0.lock().unwrap().code().unwrap().to_owned()
    }
    fn start_arming(&mut self) -> migration::HostArming {
        let net = self.network.0.clone();
        let mut net = net.lock().unwrap();
        migration::HostArming::start(
            &mut self.host,
            &self.bots,
            &mut net,
            &self.cfg,
            &self.original,
            self.peers[0],
        )
    }
    fn cancel(&mut self, arming: &mut migration::HostArming, reason: &str) {
        let net = self.network.0.clone();
        let mut net = net.lock().unwrap();
        arming.cancel(&mut self.host, &mut self.bots, &mut net, reason);
    }
    fn arming_client(&self, i: usize) -> Option<migration::ClientArming> {
        Some(migration::ClientArming::new(
            &self.cfg,
            &self.identities[i],
            &self.code(),
            &self.admission,
        ))
    }
    /// Send a raw ordinary message from client `i`, as a hostile or scripted
    /// peer would.
    fn raw_from(&self, i: usize, message: &ToHost) {
        self.links[i]
            .0
            .lock()
            .unwrap()
            .send_reliable(twang_session::proto::encode(message).unwrap());
    }
    fn raw_migration_from(&self, i: usize, payload: &ToHostMigration) {
        for part in migration::wire::split(payload).unwrap() {
            self.raw_from(i, &ToHost::Migration(part));
        }
    }
    /// Send a migration message from the host to client `i`, as a scripted
    /// host.
    fn raw_to(&self, i: usize, payload: &ToClientMigration) {
        for part in migration::wire::split(payload).unwrap() {
            self.network.0.lock().unwrap().send_reliable(
                self.peers[i],
                twang_session::proto::encode(&ToClient::Migration(part)).unwrap(),
            );
        }
    }
    /// The handicap the authority holds for player `name`.
    fn handicap_of(&self, name: &str) -> u8 {
        self.host
            .lobby()
            .players
            .iter()
            .find(|p| p.name == name)
            .unwrap()
            .handicap
    }
    /// What `accept` and `finish` compare: the authority and its bots
    /// (`None`: not a consistent armed runner image, e.g. the authority's
    /// clock moved without its bots).
    fn image(&self) -> Option<Vec<u8>> {
        migration::checkpoint_batch(&self.host, &self.bots, migration::RunnerLayout::Mux)
            .ok()
            .map(|(_, image)| image)
    }
    fn take_seen(&mut self, i: usize) -> Vec<ToClientMigration> {
        std::mem::take(&mut self.seen[i])
    }
}

fn reason(state: &migration::ArmingState) -> &str {
    match state {
        migration::ArmingState::Refused { reason }
        | migration::ArmingState::Unprotected { reason } => reason,
        other => panic!("not finished with a reason: {other:?}"),
    }
}

/// Ask to Armed over the room's links: two-phase consent, the pair link,
/// activation and every human's automatic ACK (the playing host signs its own
/// seat). The authority image (authority and bots) is byte-identical across
/// phase 2, and an ordinary message sent meanwhile is held, then reaches the
/// authority when the boundary ends.
fn arming_reaches_armed(own: bool) {
    let mut lobby = Lobby::<2>::build_room(own, false, false);
    let mut arming = lobby.start_arming();
    assert_eq!(arming.state(), &migration::ArmingState::Asking);
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    let started = Instant::now();
    let mut frozen_image = None;
    loop {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        if arming.state() == &migration::ArmingState::AwaitingConsent && frozen_image.is_none() {
            assert!(lobby.host.migration_frozen());
            let image = lobby.image();
            assert!(image.is_some(), "the prepared lobby has an image");
            frozen_image = Some(image);
            // A seated player changes handicap while the lobby is frozen.
            lobby.raw_from(1, &ToHost::SetHandicap(13));
        }
        if let Some(frozen) = &frozen_image {
            assert_eq!(&lobby.image(), frozen, "the authority moved in phase 2");
        }
        if arming.state().is_finished() {
            break;
        }
        client_frame(&mut lobby, &mut clients, now, true);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            arming.state()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(arming.state(), &migration::ArmingState::Armed);
    assert_eq!(arming.ignored(), 0);
    // The standby finishes its side once its Armed reply has been flushed.
    while clients[0].as_ref().unwrap().state() != &migration::ArmingState::Armed {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        assert!(started.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(1));
    }
    let armed = arming.take_armed().unwrap();
    let standby = clients[0].as_mut().unwrap().take_standby().unwrap();
    assert_eq!(
        armed.bootstrap.primary.committed_image(),
        standby.sequencer.image()
    );
    assert_eq!(armed.bootstrap.primary.receipt(), &standby.armed.receipt);
    assert_eq!(
        armed.descriptor.root.standby,
        lobby.identities[0].pubkey().to_bytes()
    );
    assert_eq!(armed.descriptor.root.members.len(), 7 + usize::from(own));
    assert_eq!(armed.own_ack.is_some(), own);
    // Both humans signed exactly once and kept their bytes.
    for client in &clients {
        assert!(client.as_ref().unwrap().capability_ack().is_some());
    }
    assert_eq!(
        clients[1].as_ref().unwrap().state(),
        &migration::ArmingState::Activating
    );
    // Still frozen at Armed, image unchanged; the held message waits.
    assert!(lobby.host.migration_frozen());
    assert_eq!(lobby.image(), frozen_image.clone().unwrap());
    assert_eq!(lobby.handicap_of("Other"), 10);
    assert!(armed.held.iter().any(|e| matches!(e,
        HostNetEvent::Reliable { peer, bytes } if *peer == lobby.peers[1]
            && twang_session::proto::decode::<ToHost>(bytes).ok() == Some(ToHost::SetHandicap(13)))));
    migration::thaw_lobby(&mut lobby.host, armed.held);
    assert!(!lobby.host.migration_frozen());
    assert_eq!(lobby.handicap_of("Other"), 10);
    lobby.host.update(ms(started));
    assert_eq!(lobby.handicap_of("Other"), 13);
    println!(
        "TWANG ARMING OVER THE ROOM playing_host={own} state=Armed image_unchanged_in_phase_2=true held_event_applied_after=true ms={}",
        ms(started)
    );
}

#[test]
fn arming_runs_from_ask_to_armed_over_room_messages_on_a_dedicated_host() {
    arming_reaches_armed(false);
}

#[test]
fn a_playing_host_signs_its_own_seat_and_arms_over_room_messages() {
    arming_reaches_armed(true);
}

/// The person says no: the room stays unarmed with a reason, and the lobby
/// was never frozen.
#[test]
fn a_declined_ask_leaves_the_room_unarmed_with_a_reason() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    let started = Instant::now();
    while !arming.state().is_finished() {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        assert!(!lobby.host.migration_frozen());
        client_frame(&mut lobby, &mut clients, now, false);
        bounded(started);
    }
    let migration::ArmingState::Refused { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("Backup declined"), "{reason}");
    assert!(matches!(
        clients[0].as_ref().unwrap().state(),
        migration::ArmingState::Refused { .. }
    ));
    assert!(clients[1].as_ref().unwrap().capability_ack().is_none());
    assert!(arming.take_armed().is_none());
}

/// A room opened with an online code refuses arming with a visible reason,
/// and asks no one.
#[test]
fn an_online_code_room_refuses_arming_with_a_visible_reason() {
    let mut lobby = Lobby::<2>::build_room(true, true, false);
    let mut arming = lobby.start_arming();
    let migration::ArmingState::Refused { reason } = arming.state().clone() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("online code"), "{reason}");
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    let started = Instant::now();
    while ms(started) < 300 {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        client_frame(&mut lobby, &mut clients, now, true);
        assert!(!clients[0].as_ref().unwrap().consent_requested());
        assert_eq!(
            clients[0].as_ref().unwrap().state(),
            &migration::ArmingState::Idle
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!lobby.host.migration_frozen());
}

/// Run until the host's arming finishes, with `script` called on every frame
/// (before the clients) for scripted or hostile peers. The authority image
/// must not move while the lobby is frozen.
fn run_until_finished<const N: usize>(
    lobby: &mut Lobby<N>,
    arming: &mut migration::HostArming,
    clients: &mut [Option<migration::ClientArming>],
    started: Instant,
    mut script: impl FnMut(&mut Lobby<N>, &migration::HostArming),
) {
    let mut frozen_image: Option<Option<Vec<u8>>> = None;
    loop {
        let now = ms(started);
        host_frame(lobby, arming, now);
        if lobby.host.migration_frozen() {
            let now_image = lobby.image();
            match &frozen_image {
                Some(frozen) => assert_eq!(&now_image, frozen, "the authority moved in phase 2"),
                None => {
                    assert!(now_image.is_some(), "the prepared lobby has an image");
                    frozen_image = Some(now_image)
                }
            }
        }
        if arming.state().is_finished() {
            return;
        }
        script(lobby, arming);
        client_frame(lobby, clients, now, true);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{:?}",
            arming.state()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The player id `who` holds in the armed roster.
fn player_of(root: &Root, who: &Identity) -> u64 {
    root.members
        .iter()
        .find(|m| m.key == Some(who.pubkey().to_bytes()))
        .unwrap()
        .player
}

/// A capability ACK that does not verify against the frozen image: the room
/// plays unprotected, the reason names the client, and the lobby is
/// released.
#[test]
fn a_bad_capability_ack_leaves_the_room_unprotected_naming_the_client() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    // "Other" runs no coordinator: the script answers its Setup with an ACK
    // properly signed by its key, over the wrong initial image.
    let mut clients = [lobby.arming_client(0), None];
    let started = Instant::now();
    let mut sent = false;
    run_until_finished(
        &mut lobby,
        &mut arming,
        &mut clients,
        started,
        |lobby, _| {
            for message in lobby.take_seen(1) {
                let ToClientMigration::Setup { descriptor, .. } = message else {
                    continue;
                };
                let root = Descriptor::decode(&descriptor).unwrap().root;
                let player = player_of(&root, &lobby.identities[1]);
                let ack =
                    CapabilityAck::sign(&root, player, [0x55; 32], 1, lobby.identities[1].keys())
                        .unwrap()
                        .encode(&root)
                        .unwrap();
                lobby.raw_migration_from(1, &ToHostMigration::Ack { ack });
                sent = true;
            }
        },
    );
    assert!(sent);
    let migration::ArmingState::Unprotected { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("Other"), "{reason}");
    assert!(reason.contains("capability ACK"), "{reason}");
    assert!(!lobby.host.migration_frozen());
    // The standby is told and drops its half.
    while !clients[0].as_ref().unwrap().state().is_finished() {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        bounded(started);
    }
    assert!(matches!(
        clients[0].as_ref().unwrap().state(),
        migration::ArmingState::Unprotected { .. }
    ));
}

/// A client that never ACKs: after the 5 s window the room is unprotected,
/// naming it, and the boundary is released: the message held meanwhile
/// reaches the authority then, not before.
#[test]
fn a_client_that_never_acks_times_out_unprotected_and_releases_the_lobby() {
    let mut lobby = Lobby::<3>::build();
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1), None];
    let started = Instant::now();
    let mut injected = false;
    let mut setup_at = None;
    run_until_finished(
        &mut lobby,
        &mut arming,
        &mut clients,
        started,
        |lobby, arming| {
            if arming.state() == &migration::ArmingState::AwaitingConsent && !injected {
                lobby.raw_from(2, &ToHost::SetHandicap(7));
                injected = true;
            }
            if setup_at.is_none()
                && lobby
                    .take_seen(2)
                    .iter()
                    .any(|m| matches!(m, ToClientMigration::Setup { .. }))
            {
                setup_at = Some(ms(started));
            }
            if injected {
                assert_eq!(
                    lobby.handicap_of("Other2"),
                    10,
                    "held until the boundary ends"
                );
            }
        },
    );
    let migration::ArmingState::Unprotected { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("Other2"), "{reason}");
    assert!(reason.contains("5 s"), "{reason}");
    assert!(ms(started) - setup_at.unwrap() >= 4900);
    assert!(!lobby.host.migration_frozen());
    assert_eq!(lobby.handicap_of("Other2"), 10);
    lobby.host.update(ms(started));
    assert_eq!(lobby.handicap_of("Other2"), 7);
    for client in &clients[..2] {
        assert!(client.as_ref().unwrap().capability_ack().is_some());
    }
}

/// A hostile seated peer relays a well-formed Consent (signed by the real
/// standby key, for this offer) before the selected device answers. It is
/// not from the selected device, so it is ignored without failing arming.
#[test]
fn a_forged_consent_from_another_seated_peer_is_refused() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    // "Backup" is scripted: yes to the Ask, and it reads (but does not yet
    // answer) the offer.
    let mut clients = [None, lobby.arming_client(1)];
    let started = Instant::now();
    let mut offer = None;
    while offer.is_none() {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        assert!(!arming.state().is_finished(), "{:?}", arming.state());
        client_frame(&mut lobby, &mut clients, now, true);
        for message in lobby.take_seen(0) {
            match message {
                ToClientMigration::Ask => lobby.raw_migration_from(0, &ToHostMigration::Willing),
                ToClientMigration::Offer { code, descriptor } => offer = Some((code, descriptor)),
                _ => {}
            }
        }
        bounded(started);
    }
    assert_eq!(arming.state(), &migration::ArmingState::AwaitingConsent);
    let (code, descriptor) = offer.unwrap();
    let forged = migration::consent_lobby_offer(
        &lobby.links[0].0.lock().unwrap(),
        &lobby.identities[0],
        &code,
        &descriptor,
        &lobby.admission,
    )
    .unwrap()
    .encode()
    .unwrap();
    lobby.raw_migration_from(
        1,
        &ToHostMigration::Consent {
            descriptor: forged,
            addr: "127.0.0.1:9".into(),
            token: [7; 32],
        },
    );
    while arming.ignored() == 0 {
        host_frame(&mut lobby, &mut arming, ms(started));
        assert_eq!(arming.state(), &migration::ArmingState::AwaitingConsent);
        bounded(started);
    }
    // The real device declines: the forged consent never armed anything.
    lobby.raw_migration_from(0, &ToHostMigration::Decline);
    run_until_finished(&mut lobby, &mut arming, &mut clients, started, |_, _| {});
    assert!(
        reason(arming.state()).contains("could not prepare as the backup"),
        "{:?}",
        arming.state()
    );
    assert!(clients[1].as_ref().unwrap().capability_ack().is_none());
    assert!(!lobby.host.migration_frozen());
}

/// A client signs only for a setup that verifies: a host-signed descriptor
/// without the standby's consent gets no ACK.
#[test]
fn a_client_refuses_to_ack_a_setup_without_the_standby_consent() {
    let mut lobby = Lobby::new();
    let offer = lobby.offer();
    lobby.raw_to(
        1,
        &ToClientMigration::Setup {
            descriptor: offer.descriptor().encode().unwrap(),
            initial: offer.initial_hash().unwrap(),
        },
    );
    let mut clients = [None, lobby.arming_client(1)];
    let started = Instant::now();
    let client = loop {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        let client = clients[1].as_ref().unwrap();
        if client.state().is_finished() || client.capability_ack().is_some() {
            break client;
        }
        bounded(started);
    };
    assert!(
        client.capability_ack().is_none(),
        "signed an unverified setup"
    );
    let migration::ArmingState::Refused { reason } = client.state() else {
        panic!("{:?}", client.state())
    };
    assert!(reason.contains("did not verify"), "{reason}");
}

/// Start arming with "Backup" scripted (no coordinator) to say yes, and run
/// the host until the lobby is frozen with the offer out.
fn frozen_with_offer<const N: usize>(
    lobby: &mut Lobby<N>,
    started: Instant,
) -> migration::HostArming {
    let mut arming = lobby.start_arming();
    lobby.raw_migration_from(0, &ToHostMigration::Willing);
    while arming.state() != &migration::ArmingState::AwaitingConsent {
        host_frame(lobby, &mut arming, ms(started));
        assert!(!arming.state().is_finished(), "{:?}", arming.state());
        bounded(started);
    }
    assert!(lobby.host.migration_frozen());
    arming
}

/// A failure inside `finish` (here the image check: the app released the
/// boundary under the running attempt and changed the lobby, the only way
/// left to move a frozen authority) tells every client, each resets its
/// coordinator, what `prepare` changed is undone, and a later attempt arms.
#[test]
fn a_failed_finish_tells_every_client_and_a_later_attempt_arms() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    let started = Instant::now();
    let mut released = false;
    while !arming.state().is_finished() {
        let now = ms(started);
        if !released && clients[1].as_ref().unwrap().capability_ack().is_some() {
            // Every human has its Setup; before the host reads the ACKs.
            migration::thaw_lobby(&mut lobby.host, Vec::new());
            let mut tunables = lobby.host.config().tunables.clone();
            tunables.lives = if tunables.lives > 1 { 1 } else { 2 };
            lobby.host.set_tunables(tunables).unwrap();
            released = true;
        }
        if released {
            // The host app stopped its frame; only the coordinator runs.
            arm_poll(&mut lobby, &mut arming, now);
        } else {
            host_frame(&mut lobby, &mut arming, now);
        }
        if arming.state().is_finished() {
            break;
        }
        client_frame(&mut lobby, &mut clients, now, true);
        bounded(started);
    }
    let migration::ArmingState::Unprotected { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("changed while it was held"), "{reason}");
    let t = Instant::now();
    while clients.iter().any(|c| {
        !matches!(
            c.as_ref().unwrap().state(),
            migration::ArmingState::Unprotected { .. }
        )
    }) {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "every client is told: {:?}",
            clients
                .iter()
                .map(|c| c.as_ref().unwrap().state().clone())
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    for client in &clients {
        assert!(client.as_ref().unwrap().capability_ack().is_none());
    }
    // The bots run natively again (they were disarmed), and a later attempt,
    // with the same coordinators, arms.
    let now = ms(started);
    lobby.host.update(now);
    lobby.bots.update(now);
    let mut again = lobby.start_arming();
    assert_eq!(again.state(), &migration::ArmingState::Asking);
    let restarted = Instant::now();
    run_until_finished(&mut lobby, &mut again, &mut clients, restarted, |_, _| {});
    assert_eq!(again.state(), &migration::ArmingState::Armed);
    let armed = again.take_armed().unwrap();
    migration::thaw_lobby(&mut lobby.host, armed.held);
    assert!(!lobby.host.migration_frozen());
}

/// While frozen every lobby control is refused, changes nothing and sends
/// nothing; after the boundary they work again.
#[test]
fn every_lobby_control_is_refused_while_the_lobby_is_frozen() {
    let mut lobby = Lobby::new();
    let started = Instant::now();
    let mut arming = frozen_with_offer(&mut lobby, started);
    let frozen = lobby.image();
    assert!(frozen.is_some());
    let frozen_host = migration::checkpoint(&lobby.host).unwrap().1;
    let slot = lobby
        .host
        .lobby()
        .players
        .iter()
        .find(|p| p.name == "Other")
        .unwrap()
        .slot;
    let now = ms(started);
    let mut tunables = lobby.host.config().tunables.clone();
    tunables.lives = if tunables.lives > 1 { 1 } else { 2 };
    let host = &mut lobby.host;
    assert!(host.start(now).is_err());
    assert!(!host.to_lobby());
    assert!(!host.kick(slot));
    assert!(!host.kick_pending(lobby.peers[1]));
    assert!(!host.accept_pending(lobby.peers[1]));
    assert!(!host.end_early(now));
    assert!(host.set_tunables(tunables).is_err());
    let (key, signer) = twang_session::presence::signer_from_keys(lobby.identities[1].keys());
    host.set_presence_signer(key, signer);
    host.drop_waiting_bluetooth();
    assert!(lobby
        .bots
        .add_bot(&lobby.host, Difficulty::Hard, "Late")
        .is_err());
    assert!(lobby.bots.remove_bot(&lobby.host).is_err());
    assert!(!lobby.bots.set_difficulty(Difficulty::Hard));
    assert_eq!(lobby.image(), frozen);
    assert_eq!(migration::checkpoint(&lobby.host).unwrap().1, frozen_host);
    assert_eq!(lobby.host.human_count(), 3);
    // Nothing went out: "Other" is neither kicked nor sent a new lobby.
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(200) {
        lobby.clients[1].update(ms(started));
        assert!(matches!(lobby.clients[1].phase(), ClientPhase::Lobby));
        std::thread::sleep(Duration::from_millis(1));
    }
    lobby.cancel(&mut arming, "Cancelled.");
    assert!(!lobby.host.migration_frozen());
    assert!(lobby.bots.set_difficulty(Difficulty::Hard));
    lobby.host.update(ms(started));
    assert!(lobby.host.kick(slot));
}

/// A player who joins during phase 2 leaves the room unarmed with a reason
/// at the next phase-2 poll (before the backup consents or `Setup` goes
/// out), and is seated natively once the lobby is released.
#[test]
fn a_player_joining_while_arming_leaves_the_room_unarmed_and_is_seated_after() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    let started = Instant::now();
    while arming.state() != &migration::ArmingState::AwaitingConsent {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        if arming.state() == &migration::ArmingState::AwaitingConsent {
            break;
        }
        client_frame(&mut lobby, &mut clients, now, true);
        bounded(started);
    }
    let humans = lobby.host.human_count();
    let newcomer_id = approved();
    let link = {
        let net = lobby.network.0.lock().unwrap();
        let h = net.handle().unwrap();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port()));
        ClientLink(Arc::new(Mutex::new(QuicClient::new(
            decented_net::join_addr(&lobby.cfg, &newcomer_id, addr, &h.lan_token()),
        ))))
    };
    let mut newcomer = ClientSession::new(Box::new(link.clone()), "Late", 4u8);
    let mut newcomer_frame = |now: u64| {
        newcomer.update(now);
        if matches!(newcomer.phase(), ClientPhase::ConfirmHost(_)) {
            newcomer.confirm_host();
        }
    };
    // Only the host and the newcomer run, so the backup cannot consent yet.
    while link.0.lock().unwrap().link_path().is_none() {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        newcomer_frame(now);
        bounded(started);
    }
    // Only the host and the newcomer run: the backup never consents, so the
    // held join alone ends the attempt.
    while !arming.state().is_finished() {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        newcomer_frame(now);
        bounded(started);
    }
    let migration::ArmingState::Refused { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("joined while arming"), "{reason}");
    assert!(!lobby.host.migration_frozen());
    let t = Instant::now();
    loop {
        let now = ms(started);
        lobby.host.update(now);
        lobby.bots.update(now);
        newcomer_frame(now);
        if lobby.host.human_count() == humans + 1 {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(lobby.host.lobby().players.iter().any(|p| p.name == "Late"));
}

/// Migration parts from an unselected peer count against its own hold
/// bound. Over it, the peer is disconnected, arming ends with its name, and
/// its `Left`, held, replays exactly once at the thaw.
#[test]
fn an_unselected_peer_flooding_migration_parts_is_cut_off_at_its_hold_bound() {
    let mut lobby = Lobby::new();
    let started = Instant::now();
    let mut arming = frozen_with_offer(&mut lobby, started);
    let humans = lobby.host.human_count();
    for _ in 0..migration::HELD_PER_PEER_RECORDS + 16 {
        lobby.raw_migration_from(1, &ToHostMigration::Decline);
    }
    while !arming.state().is_finished() {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        lobby.clients[1].update(now);
        bounded(started);
    }
    let migration::ArmingState::Refused { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(reason.contains("Other left during arming"), "{reason}");
    // Parts past the bound are dropped unread (and when the `Left` lands in
    // the same read, arming ends before the batch's messages are looked at).
    assert!(arming.ignored() <= migration::HELD_PER_PEER_RECORDS as u64);
    assert!(!lobby.host.migration_frozen());
    assert_eq!(lobby.host.human_count(), humans);
    lobby.host.update(ms(started));
    assert_eq!(lobby.host.human_count(), humans - 1);
    lobby.host.update(ms(started));
    assert_eq!(lobby.host.human_count(), humans - 1);
}

/// Attempts are bound by ordering. A `Willing` that reached the host before
/// this attempt's `Ask` (left over from an earlier one) is discarded; only
/// one that arrives after it counts.
#[test]
fn a_willing_from_before_the_ask_is_ignored() {
    let mut lobby = Lobby::new();
    lobby.raw_migration_from(0, &ToHostMigration::Willing);
    let started = Instant::now();
    while ms(started) < 500 {
        lobby.host.update(ms(started));
        bounded(started);
    }
    let mut arming = lobby.start_arming();
    assert_eq!(arming.ignored(), 1, "the early Willing was discarded");
    while ms(started) < 800 {
        host_frame(&mut lobby, &mut arming, ms(started));
        assert_eq!(arming.state(), &migration::ArmingState::Asking);
        assert!(!lobby.host.migration_frozen());
        bounded(started);
    }
    lobby.raw_migration_from(0, &ToHostMigration::Willing);
    while arming.state() != &migration::ArmingState::AwaitingConsent {
        host_frame(&mut lobby, &mut arming, ms(started));
        bounded(started);
    }
    lobby.cancel(&mut arming, "Cancelled.");
    assert!(!lobby.host.migration_frozen());
}

/// Phase 1 gives up after 60 s without an answer, on the host and on the
/// device (whose person never answers, or whose host never offers).
#[test]
fn phase_one_gives_up_after_60_s_without_an_answer() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut backup = lobby.arming_client(0).unwrap();
    let started = Instant::now();
    let poll_backup = |lobby: &mut Lobby, backup: &mut migration::ClientArming, at: u64| {
        let events = lobby.clients[0].update(ms(started));
        let mut link = lobby.links[0].0.lock().unwrap();
        backup.poll(&mut link, &events, at).clone()
    };
    let mut asked = 0;
    while !backup.consent_requested() {
        asked = ms(started);
        host_frame(&mut lobby, &mut arming, asked);
        poll_backup(&mut lobby, &mut backup, asked);
        bounded(started);
    }
    let window = migration::ANSWER_WINDOW_MS;
    // The device first: the host's Withdrawn would otherwise race it.
    assert_eq!(
        poll_backup(&mut lobby, &mut backup, asked + window - 1),
        migration::ArmingState::Asking
    );
    let state = poll_backup(&mut lobby, &mut backup, asked + window);
    assert!(
        reason(&state).contains("backup did not answer"),
        "{state:?}"
    );
    // Then the host, with no update in between, so the device's Decline is
    // not read yet.
    assert_eq!(
        arm_poll(&mut lobby, &mut arming, window / 2),
        migration::ArmingState::Asking
    );
    let state = arm_poll(&mut lobby, &mut arming, asked + window);
    assert!(
        reason(&state).contains("backup did not answer"),
        "{state:?}"
    );
    assert!(!lobby.host.migration_frozen());
    // The device's timeout also declined; let it reach the host before the
    // next attempt (one still in flight would be read as that attempt's).
    let mut declined = false;
    while !declined {
        lobby.host.update(ms(started));
        declined = lobby
            .host
            .take_migration()
            .iter()
            .any(|(_, e)| matches!(e, Received::Payload(ToHostMigration::Decline)));
        bounded(started);
    }
    // Said yes, and no offer follows: the device gives up too.
    let mut arming = lobby.start_arming();
    while !backup.consent_requested() {
        asked = ms(started);
        host_frame(&mut lobby, &mut arming, asked);
        poll_backup(&mut lobby, &mut backup, asked);
        bounded(started);
    }
    backup.answer(&mut lobby.links[0].0.lock().unwrap(), true);
    assert_eq!(backup.state(), &migration::ArmingState::AwaitingConsent);
    let state = poll_backup(&mut lobby, &mut backup, asked + window);
    assert!(
        reason(&state).contains("did not send the backup offer"),
        "{state:?}"
    );
    lobby.cancel(&mut arming, "Cancelled.");
}

/// An ACK that arrives at or after the 5 s mark is a timeout naming the
/// client, never "invalid".
#[test]
fn a_capability_ack_after_the_window_is_a_timeout_naming_the_client() {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), None];
    let started = Instant::now();
    let (descriptor, initial, setup_at) = loop {
        let now = ms(started);
        host_frame(&mut lobby, &mut arming, now);
        assert!(!arming.state().is_finished(), "{:?}", arming.state());
        client_frame(&mut lobby, &mut clients, now, true);
        let setup = lobby.take_seen(1).into_iter().find_map(|m| match m {
            ToClientMigration::Setup {
                descriptor,
                initial,
            } => Some((descriptor, initial)),
            _ => None,
        });
        if let Some((descriptor, initial)) = setup {
            break (descriptor, initial, now);
        }
        bounded(started);
    };
    let root = Descriptor::decode(&descriptor).unwrap().root;
    let player = player_of(&root, &lobby.identities[1]);
    let ack = CapabilityAck::sign(&root, player, initial, 1, lobby.identities[1].keys())
        .unwrap()
        .encode(&root)
        .unwrap();
    lobby.raw_migration_from(1, &ToHostMigration::Ack { ack });
    // The ACK (a valid one) is in flight; the host next reads at 6 s.
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(150) {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        std::thread::sleep(Duration::from_millis(1));
    }
    host_frame(
        &mut lobby,
        &mut arming,
        setup_at + migration::ACTIVATION_WINDOW_MS + 1000,
    );
    let migration::ArmingState::Unprotected { reason } = arming.state() else {
        panic!("{:?}", arming.state())
    };
    assert!(
        reason.contains("Other") && reason.contains("within 5 s"),
        "{reason}"
    );
    assert!(!reason.contains("invalid"), "{reason}");
    assert!(!lobby.host.migration_frozen());
}

/// A Bluetooth room refuses arming on the host, before anything is sent; a
/// device joined over Bluetooth refuses an offer and declines.
#[test]
fn bluetooth_refuses_arming_on_the_host_and_on_the_device() {
    let mut lobby = Lobby::<2>::build_room(true, false, true);
    let arming = lobby.start_arming();
    assert!(
        reason(arming.state()).contains("Bluetooth"),
        "{:?}",
        arming.state()
    );
    assert!(!lobby.host.migration_frozen());
    // The device's own check, against a host that asks and offers anyway.
    let mut clients = [lobby.arming_client(0), None];
    lobby.raw_to(0, &ToClientMigration::Ask);
    let started = Instant::now();
    while clients[0].as_ref().unwrap().state() != &migration::ArmingState::AwaitingConsent {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        bounded(started);
    }
    lobby.raw_to(
        0,
        &ToClientMigration::Offer {
            code: lobby.code(),
            descriptor: vec![0; 8],
        },
    );
    while !clients[0].as_ref().unwrap().state().is_finished() {
        client_frame(&mut lobby, &mut clients, ms(started), true);
        bounded(started);
    }
    let state = clients[0].as_ref().unwrap().state();
    assert!(reason(state).contains("Bluetooth"), "{state:?}");
    let backup = lobby
        .host
        .lobby()
        .players
        .iter()
        .find(|p| p.name == "Backup")
        .unwrap()
        .slot;
    let mut answers = Vec::new();
    while !answers.contains(&ToHostMigration::Decline) {
        lobby.host.update(ms(started));
        for (slot, event) in lobby.host.take_migration() {
            if let Received::Payload(message) = event {
                assert_eq!(slot, backup);
                answers.push(message);
            }
        }
        bounded(started);
    }
    assert_eq!(
        answers,
        [ToHostMigration::Willing, ToHostMigration::Decline]
    );
}

/// "Backup" scripted (no coordinator): yes to the Ask, then `on_offer` for
/// the offer. "Other" changes handicap once the lobby is frozen.
///
/// "Other"'s message rides a different connection from "Backup"'s answer,
/// so under load it could reach the host after the answer ends arming, and
/// never be held. "Other" therefore sends a migration message right behind
/// it on its one ordered reliable stream, which the frozen boundary ignores
/// (and counts); "Backup" answers the offer only once that is counted, when
/// the `SetHandicap` before it is held.
fn phase_two_failure(
    mut on_offer: impl FnMut(&Lobby, String, Vec<u8>),
) -> (Lobby, migration::HostArming, Instant) {
    let mut lobby = Lobby::new();
    let mut arming = lobby.start_arming();
    let mut clients = [None, lobby.arming_client(1)];
    let started = Instant::now();
    let mut injected = false;
    let mut held_once_ignored = None;
    let mut offer = None;
    run_until_finished(
        &mut lobby,
        &mut arming,
        &mut clients,
        started,
        |lobby, arming| {
            if arming.state() == &migration::ArmingState::AwaitingConsent && !injected {
                lobby.raw_from(1, &ToHost::SetHandicap(13));
                lobby.raw_migration_from(1, &ToHostMigration::Willing);
                held_once_ignored = Some(arming.ignored() + 1);
                injected = true;
            }
            for message in lobby.take_seen(0) {
                match message {
                    ToClientMigration::Ask => {
                        lobby.raw_migration_from(0, &ToHostMigration::Willing)
                    }
                    ToClientMigration::Offer { code, descriptor } => {
                        offer = Some((code, descriptor))
                    }
                    _ => {}
                }
            }
            if held_once_ignored.is_some_and(|n| arming.ignored() >= n) {
                if let Some((code, descriptor)) = offer.take() {
                    on_offer(lobby, code, descriptor)
                }
            }
        },
    );
    assert!(injected);
    (lobby, arming, started)
}

/// The boundary was released and `prepare` undone: the message held
/// meanwhile applies at the next update, not before, the bots run natively
/// again, and the security clock moves again (the lobby epochs resume).
fn assert_released(lobby: &mut Lobby, started: Instant) {
    assert!(!lobby.host.migration_frozen());
    assert_eq!(lobby.handicap_of("Other"), 10);
    lobby.host.update(ms(started));
    assert_eq!(lobby.handicap_of("Other"), 13);
    let epoch = lobby.host.epoch_id();
    let t = Instant::now();
    while lobby.host.epoch_id() == epoch {
        let now = ms(started);
        lobby.host.update(now);
        lobby.bots.update(now);
        lobby.me.as_mut().unwrap().update(now);
        assert!(
            t.elapsed() < Duration::from_secs(8),
            "the lobby epochs never resumed"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The selected device declines in phase 2.
#[test]
fn a_decline_in_phase_two_refuses_and_releases_the_lobby() {
    let (mut lobby, arming, started) =
        phase_two_failure(|lobby, _, _| lobby.raw_migration_from(0, &ToHostMigration::Decline));
    assert!(
        reason(arming.state()).contains("could not prepare as the backup"),
        "{:?}",
        arming.state()
    );
    assert!(matches!(
        arming.state(),
        migration::ArmingState::Refused { .. }
    ));
    assert_released(&mut lobby, started);
}

/// A valid consent whose pair listener never answers.
#[test]
fn a_pair_link_failure_in_phase_two_refuses_and_releases_the_lobby() {
    let (mut lobby, arming, started) = phase_two_failure(|lobby, code, descriptor| {
        let consent = migration::consent_lobby_offer(
            &lobby.links[0].0.lock().unwrap(),
            &lobby.identities[0],
            &code,
            &descriptor,
            &lobby.admission,
        )
        .unwrap();
        lobby.raw_migration_from(
            0,
            &ToHostMigration::Consent {
                descriptor: consent.encode().unwrap(),
                addr: "127.0.0.1:1".into(),
                token: [7; 32],
            },
        );
    });
    assert!(
        reason(arming.state()).contains("pair link"),
        "{:?}",
        arming.state()
    );
    assert!(matches!(
        arming.state(),
        migration::ArmingState::Refused { .. }
    ));
    assert_released(&mut lobby, started);
}

/// Cancel in phase 2 releases the lobby and withdraws the offer; after Armed
/// it does nothing, and the boundary is the caller's to end.
#[test]
fn cancel_releases_the_lobby_and_after_armed_does_nothing() {
    let mut lobby = Lobby::new();
    let started = Instant::now();
    let mut arming = frozen_with_offer(&mut lobby, started);
    lobby.cancel(&mut arming, "The host cancelled.");
    assert_eq!(
        arming.state(),
        &migration::ArmingState::Refused {
            reason: "The host cancelled.".into()
        }
    );
    assert!(!lobby.host.migration_frozen());
    let mut withdrawn = false;
    while !withdrawn {
        withdrawn = lobby.clients[0].update(ms(started)).iter().any(|e| {
            matches!(e, SessionEvent::Migration(Received::Payload(
                ToClientMigration::Withdrawn { reason })) if reason == "The host cancelled.")
        });
        bounded(started);
    }
    let now = ms(started);
    lobby.host.update(now);
    lobby.bots.update(now);
    let mut arming = lobby.start_arming();
    let mut clients = [lobby.arming_client(0), lobby.arming_client(1)];
    run_until_finished(
        &mut lobby,
        &mut arming,
        &mut clients,
        Instant::now(),
        |_, _| {},
    );
    assert_eq!(arming.state(), &migration::ArmingState::Armed);
    lobby.cancel(&mut arming, "Too late.");
    assert_eq!(arming.state(), &migration::ArmingState::Armed);
    assert!(lobby.host.migration_frozen());
    let armed = arming.take_armed().unwrap();
    migration::thaw_lobby(&mut lobby.host, armed.held);
    assert!(!lobby.host.migration_frozen());
}

// ─── The armed bundle and the switch (slices 6.7 and 6.8) ──────────────────
//
// From an armed room to protected play over the room's own messages. The host
// sends Armed with cert0, the standby's address and Switch; every client
// verifies, closes its ordinary link, re-dials session-bound and prepares its
// standby link; the host pins its listener and attaches the routes. Nothing
// is handed across in process.

/// What a switched room's test changes.
#[derive(Clone, Copy, Default)]
struct SwitchPlan {
    /// This remote human's device ignores `Switch` (it runs no arming
    /// coordinator from then on; its ordinary link stays up).
    straggler: Option<usize>,
    /// The host forwards a standby token the standby's listener refuses, so
    /// no client can prepare its standby link.
    bad_standby: bool,
    /// A stranger joins the ordinary listener between `Armed` and the pin.
    newcomer: bool,
    /// Before the host's bundle, devices 1 and 2 get a bundle with a
    /// tampered `Armed` (1) or a tampered cert0 (2), then `Switch`.
    tamper: bool,
    /// This remote human's ordinary link drops while the lobby is still
    /// frozen, after `Armed` and before the switch starts: its `Left` waits
    /// at the frozen boundary, the frozen lobby never applies it, and the
    /// device never re-dials.
    leaver: Option<usize>,
    /// A playing phone host: the original seats its own player too (four
    /// remote humans, three bots). After the switch it is attached in
    /// process with `HostSwitch::attach_own`.
    phone: bool,
    /// The standby device's armed bootstrap is held (its Armed reply still
    /// flushing) until the host's `Switch` has reached it, then released.
    deferred: bool,
    /// This remote human re-dials [`LATE_REDIAL`] after `Switch`, past the
    /// host's route window: the host has handed the armed room over by then,
    /// and the app attaches the late connection with
    /// `LivePrimary::attach_route`.
    late: Option<usize>,
    /// The host's `Standby` record is substituted with an attacker's: an
    /// endpoint on the LAN under the attacker's own key, address and token.
    forged_standby: bool,
    /// The listener's LAN token rotates (a close and reopen) after every
    /// device joined and the room armed, just before the switch starts.
    rotate: bool,
    /// Before the host's bundle, this device gets a genuine bundle and a
    /// `Switch` whose LAN token is not the listener's.
    tamper_token: Option<usize>,
}

/// Send device `i` a genuine bundle, then a `Switch` whose token is not the
/// listener's (ahead of the host's own bundle): the device verifies, closes
/// and re-dials its own join address, and the listener refuses the token.
fn tamper_switch<const N: usize>(
    lobby: &Lobby<N>,
    armed: &migration::ArmedHost,
    standby: &migration::LiveStandby,
    i: usize,
) {
    let root = armed.descriptor.root.clone();
    let armed_record = armed
        .bootstrap
        .armed
        .encode(&root.context().unwrap())
        .unwrap();
    let certificate = standby
        .membership_certificate()
        .unwrap()
        .encode(&root)
        .unwrap();
    let mut token = unhex32(&lobby.lan_token_now());
    token[0] ^= 1;
    lobby.raw_to(
        i,
        &ToClientMigration::Armed {
            armed: armed_record,
            certificate,
        },
    );
    lobby.raw_to(
        i,
        &ToClientMigration::Standby {
            addr: armed.standby.to_string(),
            token: armed.standby_token,
        },
    );
    lobby.raw_to(i, &ToClientMigration::Switch { token });
}

/// A native close and reopen of the room's listener: each change rotates its
/// LAN token, so the token every device joined with no longer admits it.
fn rotate_lan_token<const N: usize>(lobby: &Lobby<N>) {
    let before = lobby.lan_token_now();
    {
        let net = lobby.network.0.lock().unwrap();
        let h = net.handle().unwrap();
        h.set_open(false);
        h.set_open(true);
    }
    assert_ne!(
        lobby.lan_token_now(),
        before,
        "the LAN token did not rotate"
    );
}

/// When `SwitchPlan::late`'s device re-dials, from its `Switch`.
const LATE_REDIAL: Duration = Duration::from_secs(7);

/// A LAN token's 32 bytes from its hex.
fn unhex32(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64, "{hex}");
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

impl<const N: usize> Lobby<N> {
    /// The ordinary listener's loopback address and LAN token now: read
    /// before arming, what every client joined with. The switch re-dials that
    /// address session-bound, with the token from `Switch`.
    fn rejoin_at(&self) -> (std::net::SocketAddr, String) {
        let net = self.network.0.lock().unwrap();
        let h = net.handle().unwrap();
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], h.local_addr().unwrap().port())),
            h.lan_token(),
        )
    }
    /// The ordinary listener's LAN token now.
    fn lan_token_now(&self) -> String {
        self.network.0.lock().unwrap().handle().unwrap().lan_token()
    }
}

/// A device frame during arming: each session's native update at
/// `session_now` (held at the freeze once frozen), then its arming
/// coordinator at `now`.
fn switch_client_frame<const N: usize>(
    lobby: &mut Lobby<N>,
    clients: &mut [Option<migration::ClientArming>],
    now: u64,
    session_now: u64,
) {
    for (i, client) in lobby.clients.iter_mut().enumerate() {
        let events = client.update(session_now);
        if let Some(arming) = clients[i].as_mut() {
            let mut link = lobby.links[i].0.lock().unwrap();
            arming.poll(&mut link, &events, now);
            if arming.consent_requested() {
                arming.answer(&mut link, true);
            }
        }
    }
}

/// A room armed over the network and ready for `HostSwitch::start`: the
/// lobby (still frozen), every device's arming coordinator (each knows the
/// address and token it joined with), the armed host and the standby
/// device's running `LiveStandby`. `during_freeze` runs once, on the frame
/// the lobby froze. With `deferred`, the standby device's bootstrap is held
/// (it keeps sending its Armed reply but does not finish), so the room is
/// armed with that device still preparing and no `LiveStandby` yet.
struct ReadyToSwitch<const N: usize = 4> {
    lobby: Lobby<N>,
    clients: Vec<Option<migration::ClientArming>>,
    armed: migration::ArmedHost,
    standby: Option<migration::LiveStandby>,
    clock: migration::RunnerClock,
    /// The lobby's frozen game time: the armed initial image's.
    paused: u64,
    rejoin: (std::net::SocketAddr, String),
}

fn ready_to_switch(
    phone: bool,
    deferred: bool,
    during_freeze: impl FnMut(&mut Lobby<4>),
) -> ReadyToSwitch {
    ready_to_switch_n::<4>(phone, deferred, during_freeze)
}

/// As [`ready_to_switch`], with `N` remote humans.
fn ready_to_switch_n<const N: usize>(
    phone: bool,
    deferred: bool,
    mut during_freeze: impl FnMut(&mut Lobby<N>),
) -> ReadyToSwitch<N> {
    // One device clock per process: the coordinators' times and the
    // runners' samples are the same clock, as on a device.
    let clock = migration::RunnerClock::start();
    let mut lobby = Lobby::<N>::build_room(phone, false, false);
    let rejoin = lobby.rejoin_at();
    let mut arming = lobby.start_arming();
    let mut clients: Vec<Option<migration::ClientArming>> = (0..N)
        .map(|i| {
            lobby
                .arming_client(i)
                .map(|c| c.rejoin(rejoin.0, &rejoin.1))
        })
        .collect();
    if deferred {
        clients[0].as_mut().unwrap().hold_bootstrap_for_test(true);
    }
    let t = Instant::now();
    let mut paused = None;
    loop {
        let now = clock.now_ms();
        // The app's frame: the native updates (no-ops once frozen or armed),
        // the host's own player held at the freeze, then arming.
        lobby.host.update(now);
        lobby.bots.update(now);
        if let Some(me) = lobby.me.as_mut() {
            me.update(paused.unwrap_or(now));
        }
        arm_poll(&mut lobby, &mut arming, now);
        if lobby.host.migration_frozen() && paused.is_none() {
            paused = Some(now);
            during_freeze(&mut lobby);
        }
        switch_client_frame(&mut lobby, &mut clients, now, paused.unwrap_or(now));
        let standby_done = clients[0].as_ref().unwrap().state().is_finished();
        if arming.state().is_finished() && (standby_done || deferred) {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(15),
            "{:?}",
            arming.state()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(arming.state(), &migration::ArmingState::Armed);
    let armed = arming.take_armed().unwrap();
    let standby = if deferred {
        assert_eq!(
            clients[0].as_ref().unwrap().state(),
            &migration::ArmingState::Activating,
            "the held bootstrap finished"
        );
        None
    } else {
        Some(running_standby(
            clients[0].as_mut().unwrap(),
            &lobby.identities[0],
            clock,
        ))
    };
    ReadyToSwitch {
        lobby,
        clients,
        armed,
        standby,
        clock,
        paused: paused.unwrap(),
        rejoin,
    }
}

/// The standby device's app: its runtime from its own bootstrap and the
/// descriptor it consented to.
fn running_standby(
    arming: &mut migration::ClientArming,
    identity: &Identity,
    clock: migration::RunnerClock,
) -> migration::LiveStandby {
    let descriptor = arming.descriptor().unwrap();
    let boot = arming.take_standby().unwrap();
    migration::LiveStandby::new(descriptor, boot, identity.clone(), true, clock).unwrap()
}

/// A room armed and switched over the network, as an [`ArmedRoom`].
struct Switched {
    room: ArmedRoom,
    /// The device index of each `room.humans[k]` (0: the standby device).
    devices: Vec<usize>,
    host: migration::SwitchState,
    /// Each device's switch result (`None`: it never switched).
    clients: Vec<Option<migration::SwitchState>>,
    /// Migration messages each device's session surfaced while the host
    /// switched (a straggler's `Unprotected` among them).
    seen: Vec<Vec<ToClientMigration>>,
    /// From the host's `HostSwitch::start` to its finished state.
    switch_ms: u64,
    refused_joins: usize,
    /// The stranger's link was closed and never seated.
    newcomer_closed: Option<bool>,
    /// The tampered devices' refusal reasons, with their ordinary links
    /// still open and no switch begun.
    tamper_refused: Vec<(String, bool)>,
    /// The armed image's logical time (the lobby's frozen game time).
    base: u64,
    identities: [Identity; 4],
    descriptor: Descriptor,
    /// `SwitchPlan::deferred`: `Switch` reached the standby device while its
    /// bootstrap was held, and its ordinary link stayed open (no switch
    /// began) until the bootstrap was released.
    deferred_open: Option<bool>,
    /// `SwitchPlan::late`: when the pin parked the late device's player, on
    /// the runner clock (read once the host handed the room over).
    late_parked_at: Option<u64>,
    /// `SwitchPlan::forged_standby`: connections the attacker's endpoint
    /// admitted.
    forged_joins: Option<usize>,
    /// The listener's LAN token at the switch was not the one the devices
    /// joined with.
    token_rotated: bool,
    /// Each device that handed back a session to rejoin the ordinary lobby.
    fell_back: Vec<bool>,
}

/// Game time pauses from the frozen lobby to the first armed commit: the
/// armed room resumes at the frozen image's time. The devices' sessions are
/// held at that time while the room switches; the coordinators, runners and
/// the switch run on the device clock. The armed room then commits from that
/// time on (`ArmedRoom::hitch` carries the base).
fn switched(plan: SwitchPlan) -> Switched {
    let ReadyToSwitch {
        lobby,
        mut clients,
        mut armed,
        mut standby,
        clock,
        paused,
        rejoin,
    } = ready_to_switch(plan.phone, plan.deferred, |_| {});
    if plan.bad_standby {
        armed.standby_token[0] ^= 1;
    }
    let mut lobby = lobby;
    let mut tamper_refused = Vec::new();
    if plan.tamper {
        let root = armed.descriptor.root.clone();
        let mut bad_armed = armed
            .bootstrap
            .armed
            .encode(&root.context().unwrap())
            .unwrap();
        let mut bad_cert = standby
            .as_ref()
            .unwrap()
            .membership_certificate()
            .unwrap()
            .encode(&root)
            .unwrap();
        let (armed_ok, cert_ok) = (bad_armed.clone(), bad_cert.clone());
        *bad_armed.last_mut().unwrap() ^= 1;
        *bad_cert.last_mut().unwrap() ^= 1;
        let standby_at = ToClientMigration::Standby {
            addr: armed.standby.to_string(),
            token: armed.standby_token,
        };
        for (i, armed, certificate) in [(1, bad_armed, cert_ok), (2, armed_ok, bad_cert)] {
            lobby.raw_to(i, &ToClientMigration::Armed { armed, certificate });
            lobby.raw_to(i, &standby_at);
            // Refused before its token is ever used.
            lobby.raw_to(i, &ToClientMigration::Switch { token: [0; 32] });
        }
        let t = Instant::now();
        while [1, 2].iter().any(|&i| {
            !matches!(
                clients[i].as_ref().unwrap().state(),
                migration::ArmingState::Unprotected { .. }
            )
        }) {
            switch_client_frame(&mut lobby, &mut clients, clock.now_ms(), paused);
            standby.as_mut().unwrap().poll().unwrap();
            bounded(t);
        }
        for i in [1, 2] {
            let arming = clients[i].as_mut().unwrap();
            let migration::ArmingState::Unprotected { reason } = arming.state().clone() else {
                unreachable!()
            };
            // Refused before anything was closed or dialled: the ordinary
            // link is up and there is no switch to take.
            let open = lobby.links[i]
                .0
                .lock()
                .unwrap()
                .migration_keys(&lobby.admission)
                .is_ok();
            let no_switch = arming.take_switch(None).is_none();
            assert!(
                open && no_switch,
                "device {i}: a refused bundle closed the link or began a switch ({reason})"
            );
            tamper_refused.push((reason, open && no_switch));
        }
    }
    let newcomer = plan.newcomer.then(|| {
        let stranger = approved();
        let mut link = QuicClient::new(decented_net::join_addr(
            &lobby.cfg, &stranger, rejoin.0, &rejoin.1,
        ));
        let t = Instant::now();
        loop {
            match link.poll() {
                Some(ClientNetEvent::Connected { .. }) => break link,
                Some(ClientNetEvent::Progress(_)) | None => {}
                other => panic!("the newcomer was refused before the switch: {other:?}"),
            }
            bounded(t);
        }
    });
    if let Some(i) = plan.leaver {
        assert!(lobby.host.migration_frozen());
        lobby.links[i].0.lock().unwrap().close();
    }
    if plan.rotate {
        rotate_lan_token(&lobby);
    }
    if let Some(i) = plan.tamper_token {
        tamper_switch(&lobby, &armed, standby.as_ref().unwrap(), i);
    }
    let token_rotated = lobby.lan_token_now() != rejoin.1;
    // An attacker's endpoint on the LAN, under its own key (Fray refuses it a
    // standby endpoint for this session: the descriptor names the genuine
    // standby): the host's `Standby` record is replaced with its address and
    // token.
    let mut forged = plan.forged_standby.then(|| {
        let attacker = approved();
        let room = RoomInfo {
            name: "Standby".into(),
            max_players: 8,
        };
        let mut listener = QuicHost::new(decented_net::host(&lobby.cfg, &attacker, room));
        let t = Instant::now();
        while !listener.is_ready() {
            assert!(listener.poll().is_none());
            bounded(t);
        }
        let h = listener.handle().unwrap();
        armed.standby =
            std::net::SocketAddr::new(armed.standby.ip(), h.local_addr().unwrap().port());
        armed.standby_token = unhex32(&h.lan_token());
        (listener, 0usize)
    });
    let Lobby {
        original,
        identities,
        admission,
        network,
        links,
        mut host,
        mut bots,
        me,
        clients: sessions,
        ..
    } = lobby;
    let mut me = me;
    let mut sessions: Vec<Option<ClientSession>> = sessions.into_iter().map(Some).collect();
    let mut switches: Vec<Option<migration::ClientSwitch>> = (0..4).map(|_| None).collect();
    let mut routes: Vec<Option<migration::ClientPlayerRoute>> = (0..4).map(|_| None).collect();
    let mut seen: Vec<Vec<ToClientMigration>> = vec![Vec::new(); 4];
    let started = Instant::now();
    let mut switch = migration::HostSwitch::start(
        &mut host,
        &mut bots,
        &mut network.0.lock().unwrap(),
        armed,
        &original,
        clock,
    );
    let mut switch_ms = None;
    let mut newcomer_closed = newcomer.as_ref().map(|_| false);
    let mut newcomer = newcomer;
    let mut deferred_open = None;
    let mut late_since: Option<Instant> = None;
    let mut late_parked_at = None;
    // The armed room, taken once the host finished while devices still
    // switch: the late device has still to re-dial, or the forged standby
    // dials run to the switch budget. The original keeps being driven (its
    // pair-link ingress is bounded).
    let take_early = plan.late.is_some() || plan.forged_standby;
    let mut taken: Option<(migration::LivePrimary, Vec<migration::HostPlayerRoute>)> = None;
    loop {
        let now = clock.now_ms();
        if switch_ms.is_none() {
            switch.poll(&mut host, &mut bots, &mut network.0.lock().unwrap(), now);
            if switch.state().is_finished() {
                switch_ms = Some(started.elapsed().as_millis() as u64);
            }
        }
        if take_early && taken.is_none() && switch_ms.is_some() {
            // The route window is over: the host hands the armed room over,
            // and the app's armed driver attaches a late re-dial.
            let (live, routes) = switch
                .take_room()
                .unwrap_or_else(|| panic!("no armed room: the host is {:?}", switch.state()));
            if let Some(late) = plan.late {
                let player = player_of(&switch.descriptor().root, &identities[late]);
                late_parked_at = live.parked_at(player);
            }
            taken = Some((live, routes));
        }
        if let Some((live, routes)) = taken.as_mut() {
            // The armed room's driver, as the app runs it: probe and read the
            // pair link, then the pinned listener. A pinned connection
            // attaches on the armed room's attach path.
            live.probe().unwrap();
            for event in live.poll().unwrap() {
                match event {
                    migration::RuntimeEvent::Membership(certificate) => {
                        let net = network.0.lock().unwrap();
                        live.route_membership(&net, &certificate).unwrap();
                        for route in routes.iter_mut() {
                            let _ = route.update_membership(&certificate);
                        }
                    }
                    _ => panic!("a commit or promotion before the first armed batch"),
                }
            }
            let mut net = network.0.lock().unwrap();
            while let Some(event) = net.poll() {
                match event {
                    HostNetEvent::Joined { peer, .. } => {
                        let route = live
                            .attach_route(&net, peer, &admission)
                            .unwrap_or_else(|e| panic!("the late re-dial was refused ({e})"));
                        routes.push(route);
                    }
                    HostNetEvent::Reliable { peer, bytes } => {
                        if let Some(route) = routes.iter_mut().find(|r| r.peer() == peer) {
                            let _ = route.receive(&net, &bytes, now, live.primary());
                        }
                    }
                    other => panic!("unexpected event on the pinned listener: {other:?}"),
                }
            }
        }
        if let Some((listener, joins)) = forged.as_mut() {
            while let Some(event) = listener.poll() {
                if matches!(event, HostNetEvent::Joined { .. }) {
                    *joins += 1;
                }
            }
        }
        // The app's frame goes on: both are no-ops (frozen, armed).
        host.update(now);
        bots.update(now);
        if let Some(standby) = standby.as_mut() {
            assert!(standby.poll().unwrap().is_empty());
        }
        if let Some(own) = me.as_mut() {
            own.update(paused);
        }
        for i in 0..4 {
            if plan.leaver == Some(i) {
                continue;
            }
            if switches[i].is_none() {
                let session = sessions[i].as_mut().unwrap();
                let events = session.update(paused);
                for event in &events {
                    if let SessionEvent::Migration(Received::Payload(m)) = event {
                        seen[i].push(m.clone());
                    }
                }
                if plan.straggler != Some(i) {
                    let arming = clients[i].as_mut().unwrap();
                    arming.poll(&mut links[i].0.lock().unwrap(), &events, now);
                    if i == 0 && plan.deferred && deferred_open.is_none() {
                        let switch_seen = seen[0]
                            .iter()
                            .any(|m| matches!(m, ToClientMigration::Switch { .. }));
                        if switch_seen {
                            // `Switch` came before the bootstrap was ready:
                            // nothing is verified, closed or dialled yet.
                            let open = arming.state() == &migration::ArmingState::Activating
                                && links[0]
                                    .0
                                    .lock()
                                    .unwrap()
                                    .migration_keys(&admission)
                                    .is_ok();
                            deferred_open = Some(open);
                            arming.hold_bootstrap_for_test(false);
                        }
                    }
                    if arming.state() == &migration::ArmingState::Switching {
                        if i == 0 && standby.is_none() {
                            // The bootstrap finished and the deferred
                            // `Switch` verified in the same poll.
                            standby = Some(running_standby(arming, &identities[0], clock));
                        }
                        let late_wait = plan.late == Some(i)
                            && late_since.get_or_insert_with(Instant::now).elapsed() < LATE_REDIAL;
                        if !late_wait {
                            let own = if i == 0 { standby.as_ref() } else { None };
                            switches[i] = arming.take_switch(own);
                            assert!(switches[i].is_some(), "device {i}: no switch to take");
                        }
                    }
                }
            }
            if let Some(device) = switches[i].as_mut() {
                if !device.state().is_finished() {
                    device.poll(sessions[i].as_mut().unwrap());
                }
                if device.state().is_finished() && routes[i].is_none() {
                    routes[i] = device.take_route();
                }
            }
        }
        if let Some(link) = newcomer.as_mut() {
            while let Some(event) = link.poll() {
                if matches!(
                    event,
                    ClientNetEvent::Failed(_) | ClientNetEvent::Disconnected { .. }
                ) {
                    newcomer_closed = Some(true);
                }
            }
        }
        let devices_done = (0..4).all(|i| {
            plan.straggler == Some(i)
                || plan.leaver == Some(i)
                || switches[i]
                    .as_ref()
                    .is_some_and(|s| s.state().is_finished())
        });
        if switch_ms.is_some() && devices_done {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "switch stalled: host {:?} devices {:?}",
            switch.state(),
            switches
                .iter()
                .map(|s| s.as_ref().map(|s| s.state().clone()))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    if let Some(link) = newcomer.as_mut() {
        let t = Instant::now();
        while newcomer_closed == Some(false) && t.elapsed() < Duration::from_secs(3) {
            while let Some(event) = link.poll() {
                if matches!(
                    event,
                    ClientNetEvent::Failed(_) | ClientNetEvent::Disconnected { .. }
                ) {
                    newcomer_closed = Some(true);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let host_state = switch.state().clone();
    let refused_joins = switch.refused_joins();
    // A playing host's own seat joins the armed room in process, before the
    // first armed commit.
    let own_seat = me.map(|mut client| {
        let route = switch
            .attach_own(&mut client)
            .unwrap_or_else(|e| panic!("the host's own seat was refused ({e}): {host_state:?}"));
        (client, route)
    });
    let descriptor = switch.descriptor().clone();
    let (live, host_routes) = match taken {
        Some(room) => room,
        None => switch
            .take_room()
            .unwrap_or_else(|| panic!("no armed room: the host is {host_state:?}")),
    };
    // The lobby authority and its bots are superseded by the armed runtime.
    drop(host);
    drop(bots);
    let root = descriptor.root.clone();
    let base = SessionImage::decode(&root, live.primary().committed_image())
        .unwrap()
        .logical_ms;
    assert_eq!(base, paused, "the armed image is the frozen lobby's");
    let client_states = switches
        .iter()
        .map(|s| s.as_ref().map(|s| s.state().clone()))
        .collect();
    let fell_back = switches
        .iter_mut()
        .map(|s| s.as_mut().is_some_and(|s| s.take_client().is_some()))
        .collect();
    let mut host_routes: Vec<Option<migration::HostPlayerRoute>> =
        host_routes.into_iter().map(Some).collect();
    let (mut humans, mut room_routes, mut devices) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..4 {
        let Some(route) = routes[i].take() else {
            continue;
        };
        let member = root
            .members
            .iter()
            .find(|m| m.key == Some(identities[i].pubkey().to_bytes()))
            .unwrap()
            .clone();
        let k = host_routes
            .iter()
            .position(|r| r.as_ref().is_some_and(|r| r.player() == member.player))
            .unwrap_or_else(|| panic!("device {i} has a route the host never attached"));
        room_routes.push(host_routes[k].take().unwrap());
        humans.push(Human {
            player: member.player,
            slot: member.seat,
            key: identities[i].pubkey().to_bytes(),
            client: sessions[i].take().unwrap(),
            route,
            hands: twang_session::BotPlayer::new(Difficulty::Hard, 77 + i as u64),
            journaled: vec![],
            intent_wires: vec![],
            last_step_wires: 0,
            views_sent: 0,
        });
        devices.push(i);
    }
    assert!(
        host_routes.iter().all(Option::is_none),
        "the host attached a route no device holds"
    );
    let own = own_seat.map(|(client, route)| OwnHost {
        player: route.player(),
        client,
        route,
        hands: twang_session::BotPlayer::new(Difficulty::Hard, 71),
        journaled: vec![],
        published: 0,
        applied: 0,
        duplicates: 0,
        views_sent: 0,
    });
    let n = humans.len();
    let room = ArmedRoom {
        root,
        clock,
        live,
        standby: standby.expect("the standby device never ran its standby"),
        network: network.0.clone(),
        admission: Revocable::new(admission),
        routes: room_routes,
        humans,
        own,
        // The armed room's game time starts at the frozen lobby's.
        hitch: base,
        batches: 0,
        catch_up_batches: 0,
        max_span: 0,
        tick_first: 0,
        published: Default::default(),
        last_outputs: vec![],
        last_wires: vec![vec![]; n],
        output_wires: vec![vec![]; n],
        views_selected: Default::default(),
        relayed_snapshots: Default::default(),
        host_frozen: vec![None; n],
        client_frozen: vec![None; n],
        idle: vec![false; n],
        frozen_frames: vec![0; n],
        lead: 0,
        ran: vec![None; n],
        stepped_host: vec![None; n],
        join_attempts: vec![1; n],
        commits: 0,
        native_equal: true,
        outbox_pruned: true,
        max_outbox: 0,
        stray_joins: vec![],
        stray_left: vec![],
        departed: vec![],
        routed: vec![],
        kick: None,
        installed_wall: None,
    };
    Switched {
        room,
        devices,
        host: host_state,
        clients: client_states,
        seen,
        switch_ms: switch_ms.unwrap(),
        refused_joins,
        newcomer_closed,
        tamper_refused,
        base,
        identities,
        descriptor,
        deferred_open,
        late_parked_at,
        forged_joins: forged.map(|(_, joins)| joins),
        token_rotated,
        fell_back,
    }
}

fn protected_list(state: &migration::SwitchState) -> Vec<u64> {
    match state {
        migration::SwitchState::Protected { unprotected } => {
            unprotected.iter().map(|u| u.player).collect()
        }
        other => panic!("the host did not reach Protected: {other:?}"),
    }
}

fn unprotected_reasons(state: &migration::SwitchState) -> Vec<String> {
    match state {
        migration::SwitchState::Protected { unprotected } => {
            unprotected.iter().map(|u| u.reason.clone()).collect()
        }
        other => panic!("the host did not reach Protected: {other:?}"),
    }
}

/// (a) and (b): the switched room plays armed commits into the match, then
/// the original hangs (never polled again, nothing closed). Every survivor
/// resumes on the promoted standby: the protected remote humans and the
/// standby device's own seat. With `straggler`, remote human 3 ignored
/// `Switch`: the host reported it unprotected, and it departs at takeover.
/// With `phone`, the original also plays: its own seat (attached in process
/// after the switch) plays the armed commits and hangs with its device, and
/// its player departs at takeover.
fn network_takeover(straggler: bool, phone: bool) {
    let plan = SwitchPlan {
        straggler: straggler.then_some(3),
        phone,
        ..SwitchPlan::default()
    };
    let s = switched(plan);
    let Switched {
        mut room,
        devices,
        host,
        clients,
        seen,
        switch_ms,
        identities,
        descriptor,
        base,
        ..
    } = s;
    let root = room.root.clone();
    let svc = {
        let admission = room.admission.check.clone();
        let keys = identities[0].keys().clone();
        move || migration::Services {
            admission: Some(admission.clone()),
            presence: Some(twang_session::presence::signer_from_keys(&keys)),
        }
    };
    let keys = identities[0].keys().clone();
    let absent = straggler.then(|| player_of(&root, &identities[3]));
    // The host's report: only the straggler is unprotected.
    let listed = protected_list(&host);
    assert_eq!(listed, absent.into_iter().collect::<Vec<_>>(), "{host:?}");
    for reason in unprotected_reasons(&host) {
        assert!(reason.contains("did not switch"), "{reason}");
    }
    // Every switching device is protected: the remote humans hold a
    // prepared standby link, the standby device's seat its route.
    let switching = if straggler { 3 } else { 4 };
    assert_eq!(devices, (0..switching).collect::<Vec<_>>());
    for (i, client) in clients.iter().enumerate().take(switching) {
        assert_eq!(
            *client,
            Some(migration::SwitchState::Protected {
                unprotected: Vec::new()
            }),
            "device {i}"
        );
    }
    let told = straggler.then(|| {
        assert!(clients[3].is_none());
        // It was told while its ordinary link still existed.
        seen[3]
            .iter()
            .find_map(|m| match m {
                ToClientMigration::Unprotected { reason } => Some(reason.clone()),
                _ => None,
            })
            .expect("the straggler was not told")
    });
    assert!(
        !room.humans[0].route.protected(),
        "the standby's own seat dials no standby"
    );
    for h in &room.humans[1..] {
        assert!(h.route.protected(), "a remote human holds no standby link");
    }
    let host_player = phone.then(|| {
        root.members
            .iter()
            .find(|m| m.key == Some(root.host))
            .unwrap()
            .player
    });
    assert_eq!(room.own.as_ref().map(|o| o.player), host_player);
    // Armed commits from the frozen image's time: ready, start, then play
    // until balls are on the field.
    let mut ticks = 0;
    loop {
        ticks += 1;
        room.tick((ticks == 2).then_some(true), ticks == 10);
        let balls = room.live.authority().phase() == twang_session::HostPhase::Playing
            && room
                .live
                .authority()
                .ledger()
                .iter()
                .any(|(_, s)| matches!(s, BallState::OnField(_)));
        if balls && ticks >= 30 {
            break;
        }
        assert!(ticks < 1600, "the armed match never put a ball in play");
    }
    assert!(room.native_equal);
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    let commits = room.batches;
    let own_player = room.humans[0].player;
    let survivor_ids: Vec<u64> = room.humans[1..].iter().map(|h| h.player).collect();
    let c_receipt = room.standby.receipt().clone();
    assert_eq!(c_receipt, *room.live.primary().receipt());
    let c_logical = c_receipt.logical_ms;
    // The original hangs: its runtime, listener and routes (and a phone
    // host's own seat) are never polled again, and nothing is closed.
    let own_frozen = room.game();
    let hang_local = room.game();
    let ArmedRoom {
        live,
        standby,
        network,
        routes,
        humans,
        own,
        clock,
        ..
    } = room;
    let hung = (live, network, routes, own);
    let wall = || clock.now_ms();
    let w_hang = wall();
    let hang_at = Instant::now();
    let local = |w: u64| hang_local + w.saturating_sub(w_hang);
    let mut humans = humans.into_iter();
    let own_human = humans.next().unwrap();
    let mut survivors: Vec<KeptSurvivor> = humans
        .map(|h| KeptSurvivor {
            player: h.player,
            client: h.client,
            hands: h.hands,
            waiting: Some(h.route),
            recovering: None,
            resumed: None,
        })
        .collect();
    let step_survivors = |survivors: &mut Vec<KeptSurvivor>| {
        let w = wall();
        for s in survivors.iter_mut() {
            if let Some(route) = s.waiting.as_mut() {
                if let Some(promotion) = route.watch_standby(w).unwrap() {
                    let route = s.waiting.take().unwrap();
                    s.recovering = Some(route.recover(&s.client, promotion, w).unwrap());
                }
            }
            if let Some(rec) = s.recovering.as_mut() {
                let lt = local(w);
                let step = rec.step(&mut s.client, Some(&mut s.hands), lt, w).unwrap();
                if step.resumed && s.resumed.is_none() {
                    s.resumed = Some(w);
                }
            }
        }
    };
    let promoted = match promote_on_watch(standby) {
        Ok(promoted) => promoted,
        Err(refused) => panic!("promotion refused: {:?}", refused.error),
    };
    let watch_ms = promoted.promoted_at_ms() - w_hang;
    let mut own_hands = own_human.hands;
    let (_, own_endpoint) = own_human.route.into_parts();
    let mut own = migration::OwnSeat::new(&descriptor, own_human.client, own_endpoint).unwrap();
    let (mut links, mut recovery) = migration::SurvivorLinks::open(promoted.into_link()).unwrap();
    let t = Instant::now();
    loop {
        step_survivors(&mut survivors);
        let w = wall();
        let phase = links
            .drive(&mut recovery, Some(&mut own), &keys, local(w), w, &svc)
            .unwrap();
        if phase == RecoveryPhase::Ready {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "recovery stalled in {phase:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let recovered = SessionImage::decode(&root, recovery.sequencer().image()).unwrap();
    let receipt = recovery.sequencer().receipt().clone();
    let retired = |p: u64| {
        receipt
            .watermarks
            .iter()
            .any(|m| m.player == p && m.retired)
    };
    assert!(is_member(&recovered, own_player) && !retired(own_player));
    for p in &survivor_ids {
        assert!(
            is_member(&recovered, *p) && !retired(*p),
            "survivor {p} departed"
        );
    }
    let mut departed: Vec<u64> = receipt
        .watermarks
        .iter()
        .filter(|m| m.retired)
        .map(|m| m.player)
        .collect();
    departed.sort();
    let mut expected: Vec<u64> = absent.into_iter().chain(host_player).collect();
    expected.sort();
    assert_eq!(departed, expected, "the absent humans did not depart");
    let mut barrier = links.barrier(recovery, &keys, wall(), &svc).unwrap();
    let w = wall();
    own.ready(&mut barrier, own_frozen, local(w), w).unwrap();
    let t = Instant::now();
    loop {
        step_survivors(&mut survivors);
        if links.drive_barrier(&mut barrier, wall()).unwrap() {
            break;
        }
        bounded(t);
    }
    let (successor, _) = links.resume(barrier, &keys, wall()).unwrap();
    let own_resume = wall();
    own.resumed(c_logical, local(own_resume), Some(&mut own_hands))
        .unwrap();
    let t = Instant::now();
    while survivors.iter().any(|s| s.resumed.is_none()) {
        step_survivors(&mut survivors);
        bounded(t);
    }
    let all_resumed_ms = hang_at.elapsed().as_millis();
    let per_survivor: Vec<u64> = survivors
        .iter()
        .map(|s| s.resumed.unwrap() - w_hang)
        .collect();
    let live = links
        .into_successor(successor, Some(own), None, keys)
        .unwrap();
    assert!(live.own_client().is_some());
    assert_eq!(live.receipt().term, 1);
    assert!(live.failure().is_none());
    drop(hung);
    println!(
        "TWANG NETWORK TAKEOVER straggler={straggler} phone_host={phone} switch_ms={switch_ms} host_unprotected={listed:?} straggler_told={told:?} protected_remotes={} armed_base_ms={base} armed_commits={commits} watch_ms={watch_ms} resume_after_hang_ms={per_survivor:?} own_seat_resume_ms={} all_resumed_ms={all_resumed_ms} departed={departed:?} term=1",
        survivor_ids.len(),
        own_resume - w_hang,
    );
}

/// (a) The first fully network-built takeover: arming, the bundle and the
/// switch run over the room's messages; every client is protected; armed
/// commits into the match; the original hangs; every survivor resumes on the
/// standby.
#[test]
fn a_network_built_room_switches_protected_and_every_survivor_resumes_at_takeover() {
    network_takeover(false, false);
}

/// (b) A client that ignores `Switch` is reported unprotected to the host,
/// told so while its link still exists, and departs at takeover while the
/// others survive.
#[test]
fn a_client_that_ignores_the_switch_is_reported_unprotected_and_departs_at_takeover() {
    network_takeover(true, false);
}

/// A playing phone host through the switch. The host's own seat is not a
/// roster human (no bundle, not listed); after the switch it is attached in
/// process (`HostSwitch::attach_own`, with the ACK it signed at arming) and
/// plays the armed commits beside the standby device's own seat and three
/// protected remote humans. Then the phone host is the one killed (it hangs,
/// its seat with it): the standby promotes, the remote survivors and the
/// standby's own seat resume, and the host's player departs.
#[test]
fn a_playing_phone_host_switches_armed_and_its_player_departs_when_it_dies() {
    network_takeover(false, true);
}

/// A client whose ordinary link drops while the lobby is still frozen for
/// the switch (after `Armed`, before the bundle: its `Left` waits at the
/// frozen boundary and the frozen lobby never applies it) never attaches a
/// route. The host lists it unprotected after the 5 s route window, and it
/// was parked at the pin on the runner clock. The room plays on armed
/// without pausing and departs it a little over 30 s after the pin, in one
/// batch, with its watermark retired and the membership moved on.
#[test]
fn a_client_gone_during_the_freeze_is_parked_at_the_pin_and_departs_after_thirty_seconds() {
    use migration::PARKED_DEPARTURE_MS;
    let s = switched(SwitchPlan {
        leaver: Some(3),
        ..SwitchPlan::default()
    });
    let gone = player_of(&s.room.root, &s.identities[3]);
    assert_eq!(protected_list(&s.host), vec![gone], "{:?}", s.host);
    let reason = unprotected_reasons(&s.host).remove(0);
    assert!(reason.contains("did not reconnect"), "{reason}");
    assert!(s.clients[3].is_none());
    assert_eq!(s.devices, [0, 1, 2]);
    let mut room = s.room;
    let parked_at = room
        .live
        .parked_at(gone)
        .expect("the never-attached client was not parked at the pin");
    for h in &room.humans {
        assert_eq!(
            room.live.parked_at(h.player),
            None,
            "an attached seat stayed parked"
        );
    }
    let before = image_of(&room);
    let humans = room.live.authority().human_count();
    let started = Instant::now();
    let mut rounds = 0;
    // While it holds its seat, no batch was staged with it parked for longer
    // than 30 s.
    let departed_at = loop {
        let staged_from = room.now() - parked_at;
        room.tick((rounds == 1).then_some(true), false);
        let after = room.now() - parked_at;
        if !is_member(&image_of(&room), gone) {
            break (staged_from, after);
        }
        assert!(!room.mark(gone).retired);
        assert!(room.departed.is_empty(), "{:?}", room.departed);
        assert!(
            staged_from <= PARKED_DEPARTURE_MS + 2_000,
            "the never-attached client was still seated {staged_from} ms after the pin"
        );
        assert!(room.live.paused().is_none(), "{:?}", room.live.paused());
        assert!(started.elapsed() < Duration::from_secs(45));
        rounds += 1;
        std::thread::sleep(Duration::from_millis(16));
    };
    assert!(
        departed_at.1 > PARKED_DEPARTURE_MS,
        "it departed {} ms after the pin",
        departed_at.1
    );
    let image = image_of(&room);
    assert!(room.mark(gone).retired);
    assert_eq!(image.membership_revision, before.membership_revision + 1);
    assert_eq!(room.departed, [gone]);
    assert_eq!(room.live.authority().human_count(), humans - 1);
    assert!(room.live.parked_at(gone).is_none());
    assert!(!room
        .live
        .primary()
        .outbox()
        .any(|r| r.output.recipient == gone));
    for h in &room.humans {
        assert!(is_member(&image, h.player));
    }
    assert!(room.native_equal);
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    println!(
        "TWANG SWITCH LEAVER host_listed={:?} reason={reason:?} parked_at_pin=true staged_from_ms={} departed_after_pin_ms={} seated_rounds={rounds} revision={}->{} retired=true commits={} switch_ms={}",
        [gone],
        departed_at.0,
        departed_at.1,
        before.membership_revision,
        image.membership_revision,
        room.batches,
        s.switch_ms
    );
}

/// A client that re-dials 7 s after `Switch`, past the host's 5 s route
/// window, is listed unprotected at the window's end, but its pinned
/// connection still attaches once the host has handed the armed room over:
/// the app attaches it with `LivePrimary::attach_route`, which cancels the
/// park the pin gave it. It is still seated, and playing, more than 30 s
/// after the pin.
#[test]
fn a_client_re_dialling_after_the_route_window_attaches_and_keeps_its_seat() {
    use migration::PARKED_DEPARTURE_MS;
    let s = switched(SwitchPlan {
        late: Some(3),
        ..SwitchPlan::default()
    });
    let late = player_of(&s.room.root, &s.identities[3]);
    assert_eq!(protected_list(&s.host), vec![late], "{:?}", s.host);
    let reason = unprotected_reasons(&s.host).remove(0);
    assert!(reason.contains("did not reconnect"), "{reason}");
    assert_eq!(
        s.clients[3],
        Some(migration::SwitchState::Protected {
            unprotected: Vec::new()
        }),
        "the late device did not switch"
    );
    assert_eq!(s.devices, [0, 1, 2, 3], "the late route did not attach");
    let parked_at = s
        .late_parked_at
        .expect("the late client was not parked at the pin");
    let mut room = s.room;
    assert_eq!(
        room.live.parked_at(late),
        None,
        "the late attach left its player parked"
    );
    let input_before = room.mark(late).input;
    let started = Instant::now();
    let mut rounds = 0;
    while room.now() - parked_at <= PARKED_DEPARTURE_MS + 2_000 {
        room.tick((rounds == 1).then_some(true), false);
        assert!(
            is_member(&image_of(&room), late),
            "the late client departed {} ms after the pin while it played",
            room.now() - parked_at
        );
        assert!(room.departed.is_empty(), "{:?}", room.departed);
        assert!(room.live.paused().is_none(), "{:?}", room.live.paused());
        assert!(started.elapsed() < Duration::from_secs(45));
        rounds += 1;
        std::thread::sleep(Duration::from_millis(16));
    }
    let input_after = room.mark(late).input;
    assert!(
        input_after > input_before,
        "the late client's intents were never committed"
    );
    assert!(!room.mark(late).retired);
    assert!(room.native_equal);
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    println!(
        "TWANG SWITCH LATE REDIAL redial_after_ms={} host_listed={:?} attached_late=true parked_after_attach=false seated_after_pin_ms={} input={input_before}->{input_after} commits={}",
        LATE_REDIAL.as_millis(),
        [late],
        room.now() - parked_at,
        room.batches
    );
}

/// (c) No client can prepare its standby link (the standby's listener
/// refuses the token the host forwarded): each reports Unprotected with the
/// reason, keeps its route, and the room proceeds with armed commits. The
/// host cannot see this in v0.1 and lists nobody (the documented gap).
#[test]
fn a_client_whose_standby_link_fails_reports_unprotected_and_the_room_proceeds() {
    let s = switched(SwitchPlan {
        bad_standby: true,
        ..SwitchPlan::default()
    });
    assert_eq!(protected_list(&s.host), Vec::<u64>::new(), "the known gap");
    assert_eq!(
        s.clients[0],
        Some(migration::SwitchState::Protected {
            unprotected: Vec::new()
        })
    );
    let mut reasons = Vec::new();
    for i in 1..4 {
        match &s.clients[i] {
            Some(migration::SwitchState::Unprotected { reason }) => {
                assert!(reason.contains("standby link"), "{reason}");
                reasons.push(reason.clone());
            }
            other => panic!("device {i}: {other:?}"),
        }
    }
    assert_eq!(s.devices, [0, 1, 2, 3], "every route survives");
    let mut room = s.room;
    for h in &room.humans {
        assert!(!h.route.protected());
    }
    for tick in 1..=10 {
        room.tick((tick == 2).then_some(true), false);
    }
    assert_eq!(room.standby.receipt().index, room.batches);
    assert!(room.batches >= 10);
    assert!(room.native_equal);
    assert!(room.live.failure().is_none());
    println!(
        "TWANG SWITCH STANDBY LINK FAILED clients_unprotected={} host_listed=0 commits_after={} reason={:?}",
        reasons.len(),
        room.batches,
        reasons[0]
    );
}

/// A substituted `Standby` record (an attacker's endpoint on the LAN, its
/// own address and token) admits no one. Fray cannot be made to serve this
/// session's standby role under another key (an endpoint refuses a
/// descriptor that names another standby), and a Fray endpoint refuses the
/// client's session-bound hello (`BAD_HELLO`) before it sends any welcome,
/// so the client's key pin (`HostUnverified`) is never even reached: the
/// standby dial is refused, retried as a not-yet-pinned listener is, and
/// fails at the switch budget. Each remote client then reports Unprotected
/// and keeps its route, and the room proceeds with armed commits. (The host
/// cannot see this in v0.1 and lists nobody.)
#[test]
fn a_substituted_standby_record_admits_no_one_and_the_room_proceeds() {
    let s = switched(SwitchPlan {
        forged_standby: true,
        ..SwitchPlan::default()
    });
    assert_eq!(protected_list(&s.host), Vec::<u64>::new(), "the known gap");
    assert_eq!(
        s.clients[0],
        Some(migration::SwitchState::Protected {
            unprotected: Vec::new()
        })
    );
    let mut reasons = Vec::new();
    for i in 1..4 {
        match &s.clients[i] {
            Some(migration::SwitchState::Unprotected { reason }) => {
                assert!(
                    reason.contains("The standby link could not be prepared"),
                    "device {i}: {reason}"
                );
                reasons.push(reason.clone());
            }
            other => panic!("device {i}: {other:?}"),
        }
    }
    assert_eq!(s.forged_joins, Some(0), "the attacker admitted a client");
    assert_eq!(s.devices, [0, 1, 2, 3], "every route survives");
    let mut room = s.room;
    for h in &room.humans {
        assert!(!h.route.protected());
    }
    for tick in 1..=10 {
        room.tick((tick == 2).then_some(true), false);
    }
    assert_eq!(room.standby.receipt().index, room.batches);
    assert!(room.batches >= 10);
    assert!(room.native_equal);
    assert!(room.live.failure().is_none());
    println!(
        "TWANG SWITCH FORGED STANDBY clients_unprotected={} attacker_joins=0 commits_after={} reason={:?}",
        reasons.len(),
        room.batches,
        reasons[0]
    );
}

/// `Switch` reaches the standby device before its own bootstrap is ready
/// (its Armed reply still flushing): it is held, unverified, with the
/// ordinary link open, and verified once the bootstrap finishes; the device
/// then switches on its running standby like the others, and the room plays
/// armed.
#[test]
fn a_switch_before_the_standby_bootstrap_is_ready_switches_once_it_is() {
    let s = switched(SwitchPlan {
        deferred: true,
        ..SwitchPlan::default()
    });
    assert_eq!(
        s.deferred_open,
        Some(true),
        "the early Switch began a switch before the bootstrap was ready"
    );
    assert_eq!(protected_list(&s.host), Vec::<u64>::new());
    for i in 0..4 {
        assert_eq!(
            s.clients[i],
            Some(migration::SwitchState::Protected {
                unprotected: Vec::new()
            }),
            "device {i}"
        );
    }
    assert_eq!(s.devices, [0, 1, 2, 3]);
    let mut room = s.room;
    for tick in 1..=10 {
        room.tick((tick == 2).then_some(true), false);
    }
    assert_eq!(room.standby.receipt().index, room.batches);
    assert!(room.batches >= 10);
    assert!(room.native_equal);
    assert!(room.live.failure().is_none() && room.standby.failure().is_none());
    println!(
        "TWANG SWITCH DEFERRED switch_held_with_link_open=true then_protected=4 commits_after={} switch_ms={}",
        room.batches, s.switch_ms
    );
}

/// (d) A stranger joining the ordinary listener between `Armed` and the pin
/// is closed and never seated in the armed room; everyone else switches.
#[test]
fn a_peer_joining_between_armed_and_the_pin_is_not_seated_armed() {
    let s = switched(SwitchPlan {
        newcomer: true,
        ..SwitchPlan::default()
    });
    assert_eq!(protected_list(&s.host), Vec::<u64>::new());
    assert!(s.refused_joins >= 1, "the stranger was not closed");
    assert_eq!(s.newcomer_closed, Some(true));
    let room = &s.room;
    // The armed roster is the four remote humans seated at `Armed`, three
    // bots and no one else.
    assert_eq!(room.live.authority().human_count(), 4);
    let keys: Vec<[u8; 32]> = s
        .identities
        .iter()
        .map(|id| id.pubkey().to_bytes())
        .collect();
    let humans: Vec<_> = room.root.members.iter().filter_map(|m| m.key).collect();
    assert_eq!(humans.len(), 4);
    assert!(humans.iter().all(|k| keys.contains(k)));
    assert_eq!(room.routes.len(), 4, "every roster human attached");
    println!(
        "TWANG SWITCH NEWCOMER refused_joins={} newcomer_closed=true armed_humans={} routes={} switch_ms={}",
        s.refused_joins,
        room.live.authority().human_count(),
        room.routes.len(),
        s.switch_ms
    );
}

/// (e) A tampered `Armed` and a tampered cert0 are refused: neither device
/// closes its ordinary link or dials. The host's genuine bundle then
/// switches both.
#[test]
fn a_tampered_armed_or_certificate_is_refused_by_the_client() {
    let s = switched(SwitchPlan {
        tamper: true,
        ..SwitchPlan::default()
    });
    assert_eq!(s.tamper_refused.len(), 2);
    for (reason, untouched) in &s.tamper_refused {
        assert!(reason.contains("refused"), "{reason}");
        assert!(
            untouched,
            "a refused bundle closed the link or began a switch"
        );
    }
    assert!(s.tamper_refused[0].0.contains("Armed"));
    assert!(s.tamper_refused[1].0.contains("certificate"));
    assert_eq!(protected_list(&s.host), Vec::<u64>::new());
    for i in 1..3 {
        assert_eq!(
            s.clients[i],
            Some(migration::SwitchState::Protected {
                unprotected: Vec::new()
            }),
            "device {i} did not switch on the genuine bundle"
        );
    }
    println!(
        "TWANG SWITCH TAMPERED armed_refused={:?} cert_refused={:?} then_protected=true",
        s.tamper_refused[0].0, s.tamper_refused[1].0
    );
}

/// The LAN token rotated after every device joined (a native close and
/// reopen, as a lobby that fills up and closes does), just before the
/// switch: `Switch` carries the listener's current token, so every device
/// re-dials its own join address with it and the room switches protected.
/// Mutation: re-dialling with the join-time token is refused at admission,
/// every device falls back unprotected, and this test fails.
#[test]
fn a_token_rotated_after_the_join_still_re_dials_protected() {
    let s = switched(SwitchPlan {
        rotate: true,
        ..SwitchPlan::default()
    });
    assert!(s.token_rotated, "the LAN token did not rotate");
    assert_eq!(protected_list(&s.host), Vec::<u64>::new());
    for (i, state) in s.clients.iter().enumerate() {
        assert_eq!(
            state,
            &Some(migration::SwitchState::Protected {
                unprotected: Vec::new()
            }),
            "device {i}"
        );
    }
    assert_eq!(s.fell_back, vec![false; 4]);
    assert_eq!(s.devices, vec![0, 1, 2, 3]);
    assert_eq!(s.room.routes.len(), 4);
    println!(
        "TWANG SWITCH ROTATED TOKEN token_rotated={} routes={} switch_ms={}",
        s.token_rotated,
        s.room.routes.len(),
        s.switch_ms
    );
}

/// A `Switch` whose token is not the listener's: the device re-dials its own
/// join address, the listener refuses the token, and the device is
/// unprotected and falls back to an ordinary rejoin (never another address).
/// It gets no armed route; the host lists it, and everyone else switches
/// protected.
#[test]
fn a_tampered_switch_token_fails_the_re_dial_and_the_device_falls_back() {
    let s = switched(SwitchPlan {
        tamper_token: Some(2),
        ..SwitchPlan::default()
    });
    let player = player_of(&s.descriptor.root, &s.identities[2]);
    assert_eq!(protected_list(&s.host), vec![player]);
    let reason = match &s.clients[2] {
        Some(migration::SwitchState::Unprotected { reason }) => reason.clone(),
        other => panic!("device 2: {other:?}"),
    };
    assert!(reason.contains("could not be rejoined"), "{reason}");
    assert!(reason.contains("Rejoining the lobby unarmed"), "{reason}");
    assert_eq!(s.fell_back, vec![false, false, true, false]);
    for i in [0, 1, 3] {
        assert_eq!(
            s.clients[i],
            Some(migration::SwitchState::Protected {
                unprotected: Vec::new()
            }),
            "device {i}"
        );
    }
    assert_eq!(s.devices, vec![0, 1, 3], "device 2 got an armed route");
    assert!(s.room.routes.iter().all(|r| r.player() != player));
    println!("TWANG SWITCH TAMPERED TOKEN unprotected={player} reason={reason:?}");
}

/// How a switch is made to fail in the tests below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SwitchFailure {
    /// The standby's pair link drops in the leave window, before the pin.
    StandbyBeforePin,
    /// Every pin attempt is refused (the test hook), so the host gives up at
    /// the pin deadline.
    PinRefused,
    /// The standby's pair link drops right after the pin.
    StandbyAfterPin,
    /// `Switch` reaches the standby device while its armed bootstrap is held
    /// (its Armed reply still flushing), and then that bootstrap's pair link
    /// drops, so it fails with the deferred `Switch` pending. The host loses
    /// the pair link in its leave window.
    BootstrapLostAfterSwitch,
}

/// The standby device of `SwitchFailure::BootstrapLostAfterSwitch`.
struct KeptSeat {
    /// Its arming state right after the failing poll.
    after_failure: migration::ArmingState,
    /// Its ordinary link right after the failing poll, and at the end.
    open_after_failure: bool,
    open_at_end: bool,
    /// It took a switch at any point.
    switched: bool,
}

/// What a failed switch left behind.
struct FailedSwitch {
    switch: migration::HostSwitch,
    host: HostAuthority,
    bots: BotCrew,
    network: HostLink,
    cfg: NetConfig,
    original: Identity,
    switches: Vec<Option<migration::ClientSwitch>>,
    /// Each switched device's session from `take_client`, if any.
    rejoined: Vec<Option<ClientSession>>,
    /// The devices that never switched kept their ordinary sessions.
    sessions: Vec<Option<ClientSession>>,
    clock: migration::RunnerClock,
    kept: Option<KeptSeat>,
    /// The phone host's own player session (a dedicated host has none).
    me: Option<ClientSession>,
    /// The listener's LAN token when the switch started (the one `Switch`
    /// carried), and whether its room was open then.
    switch_token: String,
    open_at_switch: bool,
    /// When the host gave the lobby back, on the runner clock.
    finished_at: u64,
}

/// Drive a switch that fails as `failure` says, with device `straggler`
/// ignoring `Switch` (and changing its handicap to 13 while the lobby is
/// frozen, which the frozen boundary holds), until the host is finished and
/// every switched device has its outcome: before the pin, until the ones that
/// switched are back in the thawed lobby.
fn failed_switch(failure: SwitchFailure, straggler: Option<usize>) -> FailedSwitch {
    failed_switch_with(failure, straggler, false, None)
}

/// As [`failed_switch`]; with `rotate`, the listener's LAN token rotates (a
/// native close and reopen) after the room armed, just before the switch, so
/// the token every device joined with no longer admits it. With `tamper`,
/// that device gets a `Switch` whose token the listener refuses.
fn failed_switch_with(
    failure: SwitchFailure,
    straggler: Option<usize>,
    rotate: bool,
    tamper: Option<usize>,
) -> FailedSwitch {
    failed_switch_n::<4>(failure, straggler, rotate, tamper, false)
}

/// As [`failed_switch_with`], with `N` remote humans; with `phone`, the
/// original seats its own player too, driven every frame (held at the freeze
/// until the host gives the lobby back).
fn failed_switch_n<const N: usize>(
    failure: SwitchFailure,
    straggler: Option<usize>,
    rotate: bool,
    tamper: Option<usize>,
    phone: bool,
) -> FailedSwitch {
    let ReadyToSwitch {
        lobby,
        mut clients,
        armed,
        standby,
        clock,
        paused,
        ..
    } = ready_to_switch_n::<N>(
        phone,
        failure == SwitchFailure::BootstrapLostAfterSwitch,
        |lobby| {
            if let Some(i) = straggler {
                lobby.raw_from(i, &ToHost::SetHandicap(13));
            }
        },
    );
    if let Some(i) = straggler {
        let peer = lobby.peers[i];
        assert!(
            armed
                .held
                .iter()
                .any(|e| matches!(e, HostNetEvent::Reliable { peer: p, .. } if *p == peer)),
            "the handicap change was not held at the frozen boundary"
        );
    }
    if rotate {
        rotate_lan_token(&lobby);
    }
    if let Some(i) = tamper {
        tamper_switch(&lobby, &armed, standby.as_ref().unwrap(), i);
    }
    let mut standby = standby;
    let Lobby {
        cfg,
        network,
        links,
        mut host,
        mut bots,
        clients: sessions,
        original,
        admission,
        mut me,
        ..
    } = lobby;
    let (switch_token, open_at_switch) = {
        let net = network.0.lock().unwrap();
        let h = net.handle().unwrap();
        (h.lan_token(), h.is_open())
    };
    let mut finished_at = None;
    let lost_bootstrap = failure == SwitchFailure::BootstrapLostAfterSwitch;
    let mut kept: Option<KeptSeat> = None;
    let original_key = original.pubkey().to_hex();
    let mut sessions: Vec<Option<ClientSession>> = sessions.into_iter().map(Some).collect();
    let mut switches: Vec<Option<migration::ClientSwitch>> = (0..N).map(|_| None).collect();
    let mut rejoined: Vec<Option<ClientSession>> = (0..N).map(|_| None).collect();
    // The standby device whose bootstrap fails never switches.
    let switching: Vec<usize> = (0..N)
        .filter(|&i| Some(i) != straggler && !(lost_bootstrap && i == 0))
        .collect();
    let mut all_switched = None;
    let started = Instant::now();
    let mut switch = migration::HostSwitch::start(
        &mut host,
        &mut bots,
        &mut network.0.lock().unwrap(),
        armed,
        &original,
        clock,
    );
    if failure == SwitchFailure::PinRefused {
        switch.refuse_pins_for_test();
    }
    loop {
        let now = clock.now_ms();
        switch.poll(&mut host, &mut bots, &mut network.0.lock().unwrap(), now);
        // Frozen and armed until the switch gives the lobby back; then the
        // lobby and its bots run natively again.
        host.update(now);
        bots.update(now);
        if let Some(live) = standby.as_mut() {
            live.poll().unwrap();
        }
        // The sessions' game clock resumes once the host gave the lobby back.
        let session_now = if switch.state().is_finished() {
            finished_at.get_or_insert(now);
            now
        } else {
            paused
        };
        if let Some(me) = me.as_mut() {
            me.update(session_now);
        }
        for i in 0..N {
            if switches[i].is_none() {
                let session = sessions[i].as_mut().unwrap();
                let events = session.update(session_now);
                if Some(i) != straggler {
                    let arming = clients[i].as_mut().unwrap();
                    let mut link = links[i].0.lock().unwrap();
                    arming.poll(&mut link, &events, now);
                    let switch_now = events.iter().any(|e| {
                        matches!(
                            e,
                            SessionEvent::Migration(Received::Payload(
                                ToClientMigration::Switch { .. }
                            ))
                        )
                    });
                    if lost_bootstrap && i == 0 && kept.is_none() && switch_now {
                        // `Switch` is pending behind the held bootstrap;
                        // then its pair link drops and the next poll fails.
                        assert_eq!(arming.state(), &migration::ArmingState::Activating);
                        assert!(arming.drop_pair_link_for_test(), "no held bootstrap");
                        arming.poll(&mut link, &[], now);
                        let after_failure = arming.state().clone();
                        assert!(
                            matches!(
                                &after_failure,
                                migration::ArmingState::Unprotected { reason }
                                    if reason.contains("Arming failed")
                            ),
                            "the standby device switched after its bootstrap failed: {after_failure:?}"
                        );
                        kept = Some(KeptSeat {
                            after_failure,
                            open_after_failure: link.migration_keys(&admission).is_ok(),
                            open_at_end: false,
                            switched: false,
                        });
                    }
                    if arming.state() == &migration::ArmingState::Switching {
                        let own = if i == 0 { standby.as_ref() } else { None };
                        switches[i] = arming.take_switch(own);
                    }
                }
            }
            if let Some(device) = switches[i].as_mut() {
                if !device.state().is_finished() {
                    device.poll(sessions[i].as_mut().unwrap());
                }
                if device.state().is_finished() && rejoined[i].is_none() {
                    rejoined[i] = device.take_client();
                }
            }
            if let Some(session) = rejoined[i].as_mut() {
                session.update(now);
                // The same host the person accepted at the first join.
                if let ClientPhase::ConfirmHost(h) = session.phase() {
                    assert_eq!(h.pubkey, original_key);
                    session.confirm_host();
                }
            }
        }
        if standby.is_some() {
            let drop_now = match failure {
                // 1 s after every switching client closed its ordinary link
                // (a straggler keeps its own), well inside the 5 s leave
                // window: the host has read their `Left`s by then, so the
                // thaw itself must depart them.
                SwitchFailure::StandbyBeforePin => {
                    if switching.iter().all(|&i| switches[i].is_some()) {
                        let since = *all_switched.get_or_insert_with(Instant::now);
                        since.elapsed() >= Duration::from_secs(1)
                    } else {
                        false
                    }
                }
                SwitchFailure::PinRefused | SwitchFailure::BootstrapLostAfterSwitch => false,
                SwitchFailure::StandbyAfterPin => switch.pinned(),
            };
            if drop_now {
                drop(standby.take());
            }
        }
        let devices_done = switching.iter().all(|&i| {
            switches[i]
                .as_ref()
                .is_some_and(|s| s.state().is_finished())
        });
        let done = match failure {
            SwitchFailure::StandbyAfterPin => devices_done,
            _ => switching.iter().all(|&i| {
                rejoined[i]
                    .as_ref()
                    .is_some_and(|s| matches!(s.phase(), ClientPhase::Lobby))
            }),
        };
        if switch.state().is_finished() && done {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(25),
            "{failure:?} stalled: host {:?}, humans {}, devices {:?}, sessions {:?}",
            switch.state(),
            host.human_count(),
            switches
                .iter()
                .map(|s| s.as_ref().map(|s| s.state().clone()))
                .collect::<Vec<_>>(),
            rejoined
                .iter()
                .map(|s| s.as_ref().map(|s| s.phase().clone()))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    if let Some(kept) = kept.as_mut() {
        kept.open_at_end = links[0]
            .0
            .lock()
            .unwrap()
            .migration_keys(&admission)
            .is_ok();
        kept.switched =
            switches[0].is_some() || clients[0].as_mut().unwrap().take_switch(None).is_some();
    }
    FailedSwitch {
        switch,
        host,
        bots,
        network,
        cfg,
        original,
        switches,
        rejoined,
        sessions,
        clock,
        kept,
        me,
        switch_token,
        open_at_switch,
        finished_at: finished_at.unwrap(),
    }
}

/// Before the pin, a failed switch gives the room back unarmed: the host
/// reports why, arming is undone and its lobby thawed with no armed room,
/// and each switched device rejoins the ordinary lobby. The thawed lobby
/// seats `expected` (name, handicap) humans exactly once each, and an
/// unarmed match then starts on every seated device, its bots playing
/// natively.
fn assert_unarmed_fallback(mut f: FailedSwitch, reason: &str, expected: &[(&str, u8)]) {
    match f.switch.state() {
        migration::SwitchState::Unprotected { reason: why } => {
            assert!(why.contains(reason), "{why}")
        }
        other => panic!("the host did not fall back: {other:?}"),
    }
    assert!(!f.host.migration_frozen(), "the lobby stayed frozen");
    assert!(f.switch.take_room().is_none() && f.switch.superseded() == 0);
    for (i, device) in f.switches.iter().enumerate() {
        let Some(device) = device else { continue };
        match device.state() {
            migration::SwitchState::Unprotected { reason } => assert!(
                reason.contains("Rejoining the lobby unarmed"),
                "device {i}: {reason}"
            ),
            other => panic!("device {i} did not fall back: {other:?}"),
        }
    }
    let mut humans: Vec<(String, u8)> = f
        .host
        .lobby()
        .players
        .iter()
        .filter(|p| !p.bot)
        .map(|p| (p.name.clone(), p.handicap))
        .collect();
    humans.sort();
    let expected_owned: Vec<(String, u8)> =
        expected.iter().map(|(n, h)| (n.to_string(), *h)).collect();
    assert_eq!(humans, expected_owned, "the thawed lobby's humans");
    // Arming was undone: the room is not armed any more (a new attempt is
    // refused only for its own reasons).
    let again = migration::HostArming::start(
        &mut f.host,
        &f.bots,
        &mut f.network.0.lock().unwrap(),
        &f.cfg,
        &f.original,
        0,
    );
    if let migration::ArmingState::Refused { reason } = again.state() {
        assert!(!reason.contains("already armed"), "{reason}");
    }
    // The room proceeds unarmed: a match starts and reaches every seated
    // device, with the bots running natively.
    let now = f.clock.now_ms();
    f.host.start(now).unwrap();
    let t = Instant::now();
    loop {
        let now = f.clock.now_ms();
        f.host.update(now);
        f.bots.update(now);
        let mut started = 0;
        for session in f
            .rejoined
            .iter_mut()
            .chain(f.sessions.iter_mut())
            .chain(std::iter::once(&mut f.me))
            .flatten()
        {
            session.update(now);
            started += usize::from(matches!(
                session.phase(),
                ClientPhase::Countdown | ClientPhase::Playing
            ));
        }
        if started == expected.len() {
            break;
        }
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "the unarmed match did not start"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "TWANG SWITCH UNARMED FALLBACK reason={:?} humans={humans:?} rearm_refusal={:?} unarmed_match_started=true",
        reason,
        again.state()
    );
}

/// A switch that fails after `Switch` and before the pin gives the room back
/// unarmed. The standby's pair link drops in the leave window, after every
/// client but a straggler closed its ordinary link. The host undoes arming
/// and thaws the lobby with its held events replayed (the straggler's
/// handicap change, held at the frozen boundary) and with no ghost seats for
/// the clients that left. Each client's re-dial never completes, so it
/// rejoins the ordinary lobby at the same address and token, and a match
/// then starts unarmed.
#[test]
fn a_switch_failing_after_switch_thaws_the_lobby_and_every_client_rejoins_unarmed() {
    let f = failed_switch(SwitchFailure::StandbyBeforePin, Some(3));
    assert_unarmed_fallback(
        f,
        "pair link failed",
        &[
            ("Backup", 10),
            ("Other", 10),
            ("Other2", 10),
            ("Other3", 13),
        ],
    );
}

/// The LAN token rotated after every device joined, and the switch then
/// fails before the pin (the standby's pair link drops in the leave window,
/// held open by a straggler that ignores `Switch`). Each switched device's
/// fallback, an ordinary rejoin at its own join address, uses the token from
/// `Switch` first, so the rotated listener admits it: all three are back in
/// the thawed lobby and a match starts unarmed. Mutation: a fallback with the
/// join-time token alone is refused, and the devices never reach the lobby.
#[test]
fn a_switch_failing_after_a_token_rotation_still_rejoins_every_client_unarmed() {
    let f = failed_switch_with(SwitchFailure::StandbyBeforePin, Some(3), true, None);
    assert_unarmed_fallback(
        f,
        "pair link failed",
        &[
            ("Backup", 10),
            ("Other", 10),
            ("Other2", 10),
            ("Other3", 13),
        ],
    );
}

/// A device gets a `Switch` with a wrong token and the switch then fails
/// before the pin. Its re-dial is refused at admission; its fallback rejoin
/// tries the `Switch` token (refused again), then the token it joined with,
/// both at its own join address only, and lands in the thawed lobby with the
/// others. Mutation: a fallback with the `Switch` token alone strands it.
#[test]
fn a_wrong_switch_token_before_a_failed_pin_still_rejoins_with_the_join_token() {
    let f = failed_switch_with(SwitchFailure::StandbyBeforePin, Some(3), false, Some(2));
    match f.switches[2].as_ref().map(|s| s.state()) {
        Some(migration::SwitchState::Unprotected { reason }) => {
            assert!(reason.contains("could not be rejoined"), "{reason}")
        }
        other => panic!("device 2: {other:?}"),
    }
    assert_unarmed_fallback(
        f,
        "pair link failed",
        &[
            ("Backup", 10),
            ("Other", 10),
            ("Other2", 10),
            ("Other3", 13),
        ],
    );
}

/// The same fallback from a pin that is refused until the deadline (the test
/// hook stands in for Fray refusing it). The straggler is closed at the leave
/// deadline and departed by the thaw too, so exactly the three rejoined
/// humans are seated.
#[test]
fn a_pin_refused_until_the_deadline_thaws_the_lobby_and_every_client_rejoins_unarmed() {
    let f = failed_switch(SwitchFailure::PinRefused, Some(3));
    assert!(!f.switch.pin_refusals().is_empty());
    assert_unarmed_fallback(
        f,
        "could not be pinned",
        &[("Backup", 10), ("Other", 10), ("Other2", 10)],
    );
}

/// A full lobby: the phone host and seven remote humans fill the eight
/// seats, so the room closed when the eighth sat, rotating the LAN token,
/// and `Switch` carries that token. The pin is refused until the deadline,
/// so the switch falls back: the thaw replays the seven `Left`s, which
/// reopen the room. In the fallback's rejoin window that reopen (and the
/// close when the last rejoin fills the room again) keeps the token, so
/// every client's fallback rejoin is admitted and the room plays unarmed.
/// After the window, a seat change rotates the token again. Mutation:
/// rotating in the window refuses both tokens a client rejoins with, and the
/// clients never get back into the lobby.
#[test]
fn a_full_lobby_failed_switch_keeps_the_token_for_every_fallback_rejoin() {
    let mut f = failed_switch_n::<7>(SwitchFailure::PinRefused, None, false, None, true);
    let token_now = |f: &FailedSwitch| {
        let net = f.network.0.lock().unwrap();
        let h = net.handle().unwrap();
        (h.lan_token(), h.is_open())
    };
    assert!(
        !f.open_at_switch,
        "the full lobby's room was open at the switch"
    );
    assert_eq!(f.host.human_count(), 8, "every human is back");
    assert_eq!(
        token_now(&f),
        (f.switch_token.clone(), false),
        "the rejoin window rotated the token, or the full room did not close"
    );
    // Past the window, keep every device's frames running.
    let past = f.finished_at + migration::SWITCH_TOKEN_HOLD_MS + 50;
    let frame = |f: &mut FailedSwitch| {
        let now = f.clock.now_ms();
        f.host.update(now);
        f.bots.update(now);
        for session in f
            .rejoined
            .iter_mut()
            .chain(f.sessions.iter_mut())
            .chain(std::iter::once(&mut f.me))
            .flatten()
        {
            session.update(now);
        }
        std::thread::sleep(Duration::from_millis(1));
        now
    };
    while frame(&mut f) < past {}
    assert_eq!(token_now(&f), (f.switch_token.clone(), false));
    // A seat change after the window: one human leaves, the room reopens and
    // the token rotates, as natively.
    let mut leaver = f.rejoined[6].take().expect("device 6 rejoined");
    leaver.leave();
    let t = Instant::now();
    while f.host.human_count() != 7 {
        frame(&mut f);
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "the leave was never seen"
        );
    }
    let (after, open) = token_now(&f);
    assert!(open, "the room did not reopen after the leave");
    assert_ne!(
        after, f.switch_token,
        "a seat change past the window kept the token"
    );
    println!(
        "TWANG FULL LOBBY FALLBACK rejoined=8 token_kept_in_window=true rotated_after_window=true"
    );
    assert_unarmed_fallback(
        f,
        "could not be pinned",
        &[
            ("Backup", 10),
            ("Original", 10),
            ("Other", 10),
            ("Other2", 10),
            ("Other3", 10),
            ("Other4", 10),
            ("Other5", 10),
        ],
    );
}

/// The deferred `Switch` on a failing bootstrap: `Switch` reaches the
/// standby device before its bootstrap is ready, and then that bootstrap's
/// pair link drops. The failed device never switches: it drops the pending
/// `Switch` with the bundle, keeps its ordinary link and its seat, and is
/// back in the unarmed lobby the host thaws (which lost the same pair link in
/// its leave window). The other clients rejoin it, and an unarmed match
/// starts with all four.
#[test]
fn a_standby_bootstrap_failing_after_an_early_switch_keeps_the_device_in_the_lobby() {
    let f = failed_switch(SwitchFailure::BootstrapLostAfterSwitch, None);
    let kept = f
        .kept
        .as_ref()
        .expect("Switch never reached the held bootstrap");
    assert!(
        matches!(
            &kept.after_failure,
            migration::ArmingState::Unprotected { .. }
        ),
        "{:?}",
        kept.after_failure
    );
    assert!(
        kept.open_after_failure && kept.open_at_end,
        "the failed standby device closed its ordinary link"
    );
    assert!(!kept.switched, "the failed standby device switched");
    println!(
        "TWANG SWITCH DEFERRED BOOTSTRAP LOST state={:?} link_open=true switched=false",
        kept.after_failure
    );
    assert_unarmed_fallback(
        f,
        "pair link failed",
        &[
            ("Backup", 10),
            ("Other", 10),
            ("Other2", 10),
            ("Other3", 10),
        ],
    );
}

/// After a successful pin nothing returns to the lobby. The standby's pair
/// link drops right after the pin: the switch still finishes `Protected`
/// (logging the route failure, which every missing human's reason carries)
/// and `take_room` hands over the armed room, which is paused: a dropped
/// pair link latches in Twang's runtime (its admitted keys are gone, so it
/// reads as `Unauthorized`), while a silent one is the soft `BACKUP_LOST`
/// pause. The lobby authority stays
/// frozen (superseded) with every human still seated: nothing is thawed.
#[test]
fn a_standby_lost_after_the_pin_pauses_the_armed_room_and_nothing_is_thawed() {
    let mut f = failed_switch(SwitchFailure::StandbyAfterPin, None);
    let reasons = unprotected_reasons(f.switch.state());
    let failure = f
        .switch
        .route_failure()
        .expect("the route window logged no failure")
        .to_owned();
    assert!(failure.contains("pair link failed"), "{failure}");
    for reason in &reasons {
        assert!(reason.contains(&failure), "{reason}");
    }
    assert!(
        f.host.migration_frozen(),
        "the lobby was thawed after the pin"
    );
    assert_eq!(f.host.human_count(), 4);
    let (mut live, routes) = f
        .switch
        .take_room()
        .expect("the armed room was not handed over after the pin");
    let t = Instant::now();
    while live.paused().is_none() {
        let _ = live.poll();
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "the armed room did not pause"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(live.poll().is_err(), "a paused room polled on");
    println!(
        "TWANG SWITCH STANDBY LOST AFTER PIN protected=true route_failure={failure:?} unprotected={} routes={} paused={:?} lobby_frozen=true",
        reasons.len(),
        routes.len(),
        live.paused()
    );
}
