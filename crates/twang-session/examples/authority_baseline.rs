//! Native authority fixture, recorded before the adapter extraction.
//! The fixed synthetic identities below exist only in this fixture.
pub mod legacy {
    use secp256k1::{Keypair, Message, Secp256k1, SecretKey, XOnlyPublicKey};
    use serde::Serialize;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use twang_core::{split_id, Exit, Vec2};
    use twang_session::proto::{self, ToClient, ToHost};
    use twang_session::transport::{HostNetEvent, LinkPath, PeerKey, PeerPersona};
    use twang_session::{
        migration, BallState, HostAuthority, HostConfig, HostPhase, HostTransport, PersonaCheck,
        PresenceSigner, Style,
    };

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub enum Effect {
        Reliable(PeerKey, Vec<u8>),
        Lossy(PeerKey, Vec<u8>),
        Disconnect(PeerKey, String),
        Open(bool),
        Shutdown,
    }
    #[derive(Default)]
    struct Wire {
        events: VecDeque<HostNetEvent>,
        effects: Vec<Effect>,
    }
    struct Link(Arc<Mutex<Wire>>);
    impl HostTransport for Link {
        fn poll(&mut self) -> Option<HostNetEvent> {
            self.0.lock().unwrap().events.pop_front()
        }
        fn send_reliable(&mut self, p: PeerKey, b: Vec<u8>) {
            self.0.lock().unwrap().effects.push(Effect::Reliable(p, b));
        }
        fn send_lossy(&mut self, p: PeerKey, b: Vec<u8>) {
            self.0.lock().unwrap().effects.push(Effect::Lossy(p, b));
        }
        fn kick(&mut self, p: PeerKey) {
            self.0
                .lock()
                .unwrap()
                .effects
                .push(Effect::Disconnect(p, "kicked".into()));
        }
        fn disconnect(&mut self, p: PeerKey) {
            self.0
                .lock()
                .unwrap()
                .effects
                .push(Effect::Disconnect(p, "disconnected".into()));
        }
        fn confirm_timeout(&mut self, p: PeerKey) {
            self.0
                .lock()
                .unwrap()
                .effects
                .push(Effect::Disconnect(p, "confirmation timeout".into()));
        }
        fn set_open(&mut self, open: bool) {
            self.0.lock().unwrap().effects.push(Effect::Open(open));
        }
        fn set_open_keeping_token(&mut self, open: bool) {
            self.set_open(open);
        }
        fn rtt_ms(&self, _: PeerKey) -> Option<u32> {
            Some(12)
        }
        fn shutdown(&mut self) {
            self.0.lock().unwrap().effects.push(Effect::Shutdown);
        }
    }
    pub fn public_key(n: u8) -> [u8; 32] {
        let secp = Secp256k1::signing_only();
        let pair = Keypair::from_secret_key(&secp, &SecretKey::from_slice(&[n; 32]).unwrap());
        XOnlyPublicKey::from_keypair(&pair).0.serialize()
    }
    pub fn sign(n: u8, digest: &[u8; 32]) -> [u8; 64] {
        let secp = Secp256k1::signing_only();
        let pair = Keypair::from_secret_key(&secp, &SecretKey::from_slice(&[n; 32]).unwrap());
        *secp
            .sign_schnorr_with_aux_rand(&Message::from_digest(*digest), &pair, &[0; 32])
            .as_ref()
    }
    pub fn signer() -> PresenceSigner {
        Box::new(|d| sign(3, d))
    }
    pub fn config() -> HostConfig {
        let tunables = twang_core::Tunables { lives: 2, ..Default::default() };
        HostConfig {
            room_name: "Authority fixture".into(),
            tunables,
            seed: Some(41),
            require_persona: Some(PersonaCheck::new(|p| {
                if [public_key(1), public_key(2)].contains(&p.pubkey)
                    && p.attestation.as_deref() == Some("synthetic fixture")
                {
                    Ok(())
                } else {
                    Err("fixture admission".into())
                }
            })),
            host_pubkey: None,
            initial_balls: Some(2),
            first_ball_to: None,
            auto_rematch: true,
            nearby_guests: false,
        }
    }
    fn message(peer: PeerKey, m: ToHost) -> HostNetEvent {
        HostNetEvent::Reliable {
            peer,
            bytes: proto::encode(&m).unwrap(),
        }
    }
    pub struct Step {
        pub tick: u64,
        pub events: Vec<HostNetEvent>,
        pub to_lobby: bool,
        pub effects: Vec<Effect>,
        pub image: Vec<u8>,
    }
    pub fn run(mut observe: impl FnMut(&Step, &HostAuthority), emit: bool) {
        let wire = Arc::new(Mutex::new(Wire::default()));
        let mut host = HostAuthority::new(Box::new(Link(wire.clone())), config());
        host.set_presence_signer(public_key(3), signer());
        let mut next = Vec::new();
        let mut first_play = None;
        let mut first_result = None;
        let mut second_play = None;
        let mut split = false;
        let mut handed = false;
        let mut proof_relays = 0;
        let mut saw_transit = false;
        let mut saw_respawn = false;
        let mut saw_rematch = false;
        for tick in 1..=2400 {
            let now = tick * 10;
            let mut events = std::mem::take(&mut next);
            if tick == 1 {
                for peer in 1..=2 {
                    events.push(HostNetEvent::Joined {
                        peer,
                        path: LinkPath::Direct,
                        persona: Some(PeerPersona {
                            pubkey: public_key(peer as u8),
                            attestation: Some("synthetic fixture".into()),
                            inbox_relays: vec![],
                        }),
                        nearby: false,
                    });
                }
            }
            if tick == 2 {
                for peer in 1..=2 {
                    events.push(message(
                        peer,
                        ToHost::Hello {
                            name: format!("Seat {peer}"),
                            style: Style::palette(peer as u8),
                            nonce: [peer as u8; 32],
                        },
                    ));
                }
            }
            if tick == 20 || first_result.is_some_and(|r| tick == r + 20) {
                for peer in 1..=2 {
                    events.push(message(peer, ToHost::Ready(true)));
                }
            }
            if tick % 50 == 0 {
                for peer in 1..=2 {
                    events.push(message(peer, ToHost::StillReady));
                }
            }
            if tick % 500 == 0 {
                for peer in 1..=2 {
                    events.push(message(
                        peer,
                        ToHost::Fresh {
                            nonce: [(tick / 500) as u8 + peer as u8; 32],
                        },
                    ));
                }
            }
            if host.phase() == HostPhase::Playing {
                let start = *first_play.get_or_insert(tick);
                if first_result.is_some() {
                    second_play.get_or_insert(tick);
                    saw_rematch = true;
                }
                for (ball, state) in host.ledger() {
                    match state {
                        BallState::InTransit { to, arrive_at, .. } if now >= arrive_at => {
                            events.push(message(to as u32 + 1, ToHost::BallArrived { ball }));
                        }
                        BallState::OnField(slot) if !split && tick >= start + 10 => {
                            events.push(message(
                                slot as u32 + 1,
                                ToHost::BallSplit {
                                    parent: ball,
                                    child: split_id(slot, 1),
                                },
                            ));
                            split = true;
                        }
                        BallState::OnField(slot) if split && !handed && tick >= start + 30 => {
                            events.push(message(
                                slot as u32 + 1,
                                ToHost::BallExit {
                                    ball,
                                    via: Exit::Lane {
                                        slot: 1 - slot,
                                        index: 0,
                                        count: 1,
                                        x: 0.5,
                                    },
                                    velocity: Vec2::new(0., 1.),
                                    power: false,
                                    last_hitter: Some(slot),
                                    family: host.family(ball).unwrap(),
                                    sent_at: now,
                                },
                            ));
                            handed = true;
                        }
                        BallState::OnField(slot) if tick >= start + 100 && tick % 100 == 0 => {
                            events.push(message(
                                slot as u32 + 1,
                                ToHost::GoalConceded {
                                    ball,
                                    last_hitter: None,
                                },
                            ));
                        }
                        _ => {}
                    }
                }
            }
            let to_lobby = second_play.is_some_and(|t| tick == t + 700);
            if to_lobby {
                assert!(host.phase() == HostPhase::Results);
                assert!(host.to_lobby());
            }
            if tick == 2300 {
                events.push(HostNetEvent::Left { peer: 2 });
            }
            wire.lock().unwrap().events.extend(events.clone());
            host.update(now);
            if host.phase() == HostPhase::Results {
                first_result.get_or_insert(tick);
            }
            saw_transit |= host
                .ledger()
                .iter()
                .any(|(_, s)| matches!(s, BallState::InTransit { .. }));
            saw_respawn |= host.counters().respawns > 0;
            let effects = std::mem::take(&mut wire.lock().unwrap().effects);
            for effect in &effects {
                if let Effect::Reliable(peer, bytes) = effect {
                    match proto::decode::<ToClient>(bytes).unwrap() {
                        ToClient::Epoch { epoch_id, members } => {
                            let own = public_key(*peer as u8);
                            if members.iter().any(|m| m.pubkey == own) {
                                let digest = twang_session::presence::digest(
                                    &public_key(3),
                                    epoch_id,
                                    &members,
                                );
                                next.push(message(
                                    *peer,
                                    ToHost::Presence {
                                        epoch_id,
                                        sig: sign(*peer as u8, &digest),
                                    },
                                ));
                            }
                        }
                        ToClient::SeatPresence { .. } => proof_relays += 1,
                        _ => {}
                    }
                }
            }
            let image = migration::checkpoint(&host).unwrap().1;
            let step = Step {
                tick,
                events,
                to_lobby,
                effects,
                image,
            };
            observe(&step, &host);
            if emit {
                println!(
                    "{}",
                    serde_json::json!({"tick":tick,"events":step.events,
                    "to_lobby":step.to_lobby,"effects":step.effects,"game":hex(&step.image)})
                );
            }
        }
        assert!(split && handed && saw_transit && saw_respawn && saw_rematch && proof_relays > 0);
        assert_eq!(host.violations().1, 0);
        eprintln!("fixture passed: 2400 steps; split, transit, respawn, rematch and {proof_relays} presence relays");
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
fn main() {
    legacy::run(|_, _| {}, true);
}
