#![cfg(feature = "authority")]
use fray_session::authority::{Authority, Command, Delivery, Event, Player, PlayerId, Time};
use twang_session::host::authority::{AuthorityConfig, Control, PeerInfo, TwangAuthority};
use twang_session::transport::LinkPath;
fn config() -> Vec<u8> {
    AuthorityConfig {
        room_name: "Authority".into(),
        tunables: twang_core::Tunables::default(),
        initial_balls: Some(2),
        first_ball_to: None,
        auto_rematch: false,
        presence_key: None,
        require_persona: false,
        tick_hz: 100,
    }
    .to_bytes()
    .unwrap()
}
fn time(t: u64) -> Time {
    Time::at_tick(t, 100).unwrap()
}
fn clock(a: &mut TwangAuthority, t: u64) -> Vec<Command> {
    a.on_event(
        time(t),
        Event::Control(
            Control::SecurityTime {
                now_ms: t * 10,
                revalidate_fence: None,
            }
            .to_bytes()
            .unwrap(),
        ),
    )
    .unwrap()
}
fn joined(id: u64) -> Event {
    Event::Joined(Player {
        id: PlayerId(id),
        identity: None,
        metadata: PeerInfo {
            path: LinkPath::Direct,
            rtt_ms: Some(12),
            attestation: vec![],
            inbox_relays: vec![],
        }
        .to_bytes()
        .unwrap(),
    })
}
#[test]
fn pending_join_restores_and_continues_with_identical_commands() {
    let config = config();
    let mut a = TwangAuthority::init(&config, 7).unwrap();
    clock(&mut a, 1);
    a.on_event(time(1), joined(91)).unwrap();
    a.tick(time(1)).unwrap();
    let bytes = a.checkpoint().unwrap();
    let mut b = TwangAuthority::restore(&config, &bytes).unwrap();
    assert_eq!(b.checkpoint().unwrap(), bytes);
    for t in 2..=10 {
        assert_eq!(clock(&mut a, t), clock(&mut b, t));
        if t == 2 {
            let event = Event::Message {
                player: PlayerId(91),
                delivery: Delivery::Reliable,
                bytes: twang_session::proto::encode(&twang_session::proto::ToHost::Hello {
                    name: "Seat".into(),
                    style: twang_session::Style::palette(0),
                    nonce: [3; 32],
                })
                .unwrap(),
            };
            assert_eq!(
                a.on_event(time(t), event.clone()).unwrap(),
                b.on_event(time(t), event).unwrap()
            );
        }
        assert_eq!(a.tick(time(t)).unwrap(), b.tick(time(t)).unwrap());
        assert_eq!(a.checkpoint().unwrap(), b.checkpoint().unwrap());
        assert_eq!(a.state_hash().unwrap(), b.state_hash().unwrap());
    }
}
#[test]
fn missing_or_repeated_security_sample_and_bad_order_are_terminal() {
    let c = config();
    let mut a = TwangAuthority::init(&c, 1).unwrap();
    assert!(a.tick(time(1)).is_err());
    assert!(a.checkpoint().is_err());
    let mut a = TwangAuthority::init(&c, 1).unwrap();
    clock(&mut a, 1);
    assert!(a
        .on_event(
            time(1),
            Event::Control(
                Control::SecurityTime {
                    now_ms: 10,
                    revalidate_fence: None
                }
                .to_bytes()
                .unwrap()
            )
        )
        .is_err());
    assert!(a.tick(time(1)).is_err());
    let mut a = TwangAuthority::init(&c, 1).unwrap();
    assert!(a.on_event(time(2), joined(1)).is_err());
    assert!(a.checkpoint().is_err());
}
#[test]
fn corrupt_schema_config_and_oversized_input_fail_closed() {
    let c = config();
    assert!(TwangAuthority::init(b"invalid", 1).is_err());
    let mut a = TwangAuthority::init(&c, 1).unwrap();
    clock(&mut a, 1);
    a.tick(time(1)).unwrap();
    let bytes = a.checkpoint().unwrap();
    for size in [0, 1, bytes.len() - 1] {
        assert!(TwangAuthority::restore(&c, &bytes[..size]).is_err());
    }
    let mut wrong = bytes.clone();
    let i = b"twang/fray-authority/v1\0".len();
    wrong[i..i + 4].copy_from_slice(&2u32.to_be_bytes());
    assert!(TwangAuthority::restore(&c, &wrong).is_err());
    let mut cfg: AuthorityConfig = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_big_endian()
        .deserialize(&c)
        .unwrap();
    cfg.auto_rematch = true;
    assert!(TwangAuthority::restore(&cfg.to_bytes().unwrap(), &bytes).is_err());
    clock(&mut a, 2);
    a.on_event(time(2), joined(1)).unwrap();
    assert!(a
        .on_event(
            time(2),
            Event::Message {
                player: PlayerId(1),
                delivery: Delivery::Reliable,
                bytes: vec![0; 1025]
            }
        )
        .is_err());
    assert!(a.checkpoint().is_err());
}
use bincode::Options;

#[test]
fn malformed_remote_messages_keep_native_strikes_and_disconnect_behavior() {
    let mut a = TwangAuthority::init(&config(), 1).unwrap();
    clock(&mut a, 1);
    a.on_event(time(1), joined(1)).unwrap();
    let hello = twang_session::proto::encode(&twang_session::proto::ToHost::Hello {
        name: "Seat".into(),
        style: twang_session::Style::palette(0),
        nonce: [4; 32],
    })
    .unwrap();
    a.on_event(
        time(1),
        Event::Message {
            player: PlayerId(1),
            delivery: Delivery::Reliable,
            bytes: hello,
        },
    )
    .unwrap();
    a.tick(time(1)).unwrap();
    let mut disconnected = false;
    for tick in 2..=21 {
        clock(&mut a, tick);
        let commands = a
            .on_event(
                time(tick),
                Event::Message {
                    player: PlayerId(1),
                    delivery: Delivery::Reliable,
                    bytes: vec![0xff],
                },
            )
            .unwrap();
        disconnected |= commands.iter().any(|c| {
            matches!(
                c,
                Command::Disconnect {
                    player: PlayerId(1),
                    ..
                }
            )
        });
        a.tick(time(tick)).unwrap();
    }
    assert!(disconnected);
    assert!(a.checkpoint().is_ok());
}
fn ping(player: u64, id: u32) -> Event {
    Event::Message {
        player: PlayerId(player),
        delivery: Delivery::Reliable,
        bytes: twang_session::proto::encode(&twang_session::proto::ToHost::Ping { id, client_t: 20 })
            .unwrap(),
    }
}
/// Going over the step's command limit is terminal: the event fails, then the
/// step's tick and any checkpoint. A newly admitted connection's first Ping is
/// always answered, so admitting and dropping one per Ping overflows the step
/// whatever the per-peer bounds are.
#[test]
fn cumulative_step_output_limit_is_terminal() {
    let mut a = TwangAuthority::init(&config(), 1).unwrap();
    clock(&mut a, 1);
    a.tick(time(1)).unwrap();
    clock(&mut a, 2);
    let fault = (1..=fray_session::authority::MAX_COMMANDS as u64 + 1)
        .find_map(|player| {
            let left = Event::Left {
                player: PlayerId(player),
                reason: "gone".into(),
            };
            [joined(player), ping(player, 0), left]
                .into_iter()
                .find_map(|event| a.on_event(time(2), event).err())
        })
        .expect("the step's command limit was never reached");
    assert_eq!(fault.message, "step command count");
    assert!(a.tick(time(2)).is_err());
    assert!(a.checkpoint().is_err());
}
/// One peer's Ping flood in one step is answered for two sync rounds and
/// no further, and it is not a fault.
#[test]
fn one_peers_ping_flood_is_answered_for_two_sync_rounds() {
    let mut a = TwangAuthority::init(&config(), 1).unwrap();
    clock(&mut a, 1);
    a.on_event(time(1), joined(1)).unwrap();
    let hello = twang_session::proto::encode(&twang_session::proto::ToHost::Hello {
        name: "Seat".into(),
        style: twang_session::Style::palette(0),
        nonce: [4; 32],
    })
    .unwrap();
    a.on_event(
        time(1),
        Event::Message {
            player: PlayerId(1),
            delivery: Delivery::Reliable,
            bytes: hello,
        },
    )
    .unwrap();
    a.tick(time(1)).unwrap();
    clock(&mut a, 2);
    let mut pongs = 0;
    for id in 0..=fray_session::authority::MAX_COMMANDS as u32 {
        pongs += a
            .on_event(time(2), ping(1, id))
            .unwrap()
            .iter()
            .filter(|c| {
                matches!(c, Command::Send { bytes, .. } if matches!(
                    twang_session::proto::decode::<twang_session::proto::ToClient>(bytes),
                    Ok(twang_session::proto::ToClient::Pong { .. })
                ))
            })
            .count();
    }
    assert_eq!(pongs, 2 * twang_session::proto::SYNC_PINGS as usize);
    a.tick(time(2)).unwrap();
    assert!(a.checkpoint().is_ok());
}
#[test]
fn shell_admission_metadata_cannot_give_bots_an_identity() {
    let mut a = TwangAuthority::init(&config(), 1).unwrap();
    clock(&mut a, 1);
    let event = Event::Joined(Player {
        id: PlayerId(1),
        identity: Some([1; 32]),
        metadata: PeerInfo {
            path: LinkPath::Bot,
            rtt_ms: None,
            attestation: vec![],
            inbox_relays: vec![],
        }
        .to_bytes()
        .unwrap(),
    });
    assert!(a.on_event(time(1), event).is_err());
    assert!(a.checkpoint().is_err());
    let mut cfg: AuthorityConfig = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_big_endian()
        .deserialize(&config())
        .unwrap();
    cfg.require_persona = true;
    let mut a = TwangAuthority::init(&cfg.to_bytes().unwrap(), 1).unwrap();
    clock(&mut a, 1);
    assert!(a.on_event(time(1), joined(1)).is_err());
}

#[test]
fn a_human_replaces_the_newest_bot_in_a_full_lobby_across_restore() {
    let c = config();
    let mut a = TwangAuthority::init(&c, 1).unwrap();
    clock(&mut a, 1);
    for id in 1..=8 {
        let metadata = PeerInfo {
            path: LinkPath::Bot,
            rtt_ms: Some(12),
            attestation: vec![],
            inbox_relays: vec![],
        }
        .to_bytes()
        .unwrap();
        a.on_event(
            time(1),
            Event::Joined(Player {
                id: PlayerId(id),
                identity: None,
                metadata,
            }),
        )
        .unwrap();
        let bytes = twang_session::proto::encode(&twang_session::proto::ToHost::Hello {
            name: format!("Bot {id}"),
            style: twang_session::Style::palette(id as u8 - 1),
            nonce: [id as u8; 32],
        })
        .unwrap();
        a.on_event(
            time(1),
            Event::Message {
                player: PlayerId(id),
                delivery: Delivery::Reliable,
                bytes,
            },
        )
        .unwrap();
    }
    a.tick(time(1)).unwrap();
    clock(&mut a, 2);
    a.on_event(time(2), joined(99)).unwrap();
    a.tick(time(2)).unwrap();
    let mut restored = TwangAuthority::restore(&c, &a.checkpoint().unwrap()).unwrap();
    assert_eq!(clock(&mut a, 3), clock(&mut restored, 3));
    let event = Event::Message {
        player: PlayerId(99),
        delivery: Delivery::Reliable,
        bytes: twang_session::proto::encode(&twang_session::proto::ToHost::Hello {
            name: "Human".into(),
            style: twang_session::Style::palette(0),
            nonce: [9; 32],
        })
        .unwrap(),
    };
    let commands = a.on_event(time(3), event.clone()).unwrap();
    assert_eq!(commands, restored.on_event(time(3), event).unwrap());
    assert!(
        commands.iter().any(|c| matches!(
            c,
            Command::Disconnect {
                player: PlayerId(8),
                ..
            }
        )),
        "newest bot gives up its seat"
    );
    assert_eq!(a.tick(time(3)).unwrap(), restored.tick(time(3)).unwrap());
    assert_eq!(a.checkpoint().unwrap(), restored.checkpoint().unwrap());
    let mut another = TwangAuthority::restore(&c, &a.checkpoint().unwrap()).unwrap();
    assert_eq!(clock(&mut a, 4), clock(&mut another, 4));
    let left = Event::Left {
        player: PlayerId(8),
        reason: "replaced".into(),
    };
    assert_eq!(
        a.on_event(time(4), left.clone()).unwrap(),
        another.on_event(time(4), left).unwrap()
    );
    assert_eq!(a.tick(time(4)).unwrap(), another.tick(time(4)).unwrap());
    assert_eq!(a.checkpoint().unwrap(), another.checkpoint().unwrap());
}

#[test]
fn the_shell_cannot_route_messages_after_an_ordered_departure() {
    let mut a = TwangAuthority::init(&config(), 1).unwrap();
    clock(&mut a, 1);
    a.on_event(time(1), joined(1)).unwrap();
    a.on_event(
        time(1),
        Event::Left {
            player: PlayerId(1),
            reason: "left".into(),
        },
    )
    .unwrap();
    a.tick(time(1)).unwrap();
    clock(&mut a, 2);
    assert!(a
        .on_event(
            time(2),
            Event::Message {
                player: PlayerId(1),
                delivery: Delivery::Reliable,
                bytes: vec![]
            }
        )
        .is_err());
    assert!(a.checkpoint().is_err());
}
