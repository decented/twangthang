//! Compare lossy send queue sizes on a constrained downstream: how old the
//! newest field snapshot a remote player holds is, with real QUIC, a full
//! room of bots and a shaper in front of the host.
//!
//! ```sh
//! cargo test --locked -p twang-session --test queue -- --ignored --nocapture
//! ```
//!
//! Measured 2026-12-13 on a Linux x86-64 desktop that was not idle, Fray
//! `7943b24`, eight players (seven on in-process links), 20 ms each way, a
//! 4 KiB shaper queue when capped, each setting run in both orders:
//!
//! | Downstream B/s | Queue bytes | p50 age ms | p99 age ms |
//! | ---: | ---: | ---: | ---: |
//! | no cap | any | 0 | 108 |
//! | 4,000 | 262,144 | 1008, 1008 | 1417, 1409 |
//! | 4,000 | 8,448 | 1009, 1000 | 1509, 1208 |
//! | 4,000 | 3,072 | 1008, 1009 | 1316, 1317 |
//! | 2,000 | 262,144 | 2417, 2525 | 3025, 3434 |
//! | 2,000 | 8,448 | 2516, 2425 | 3125, 3125 |
//! | 2,000 | 3,072 | 2117, 2117 | 2825, 2825 |
//!
//! The game's 3,072 bytes costs nothing on a clear link and is a little
//! fresher on a starved one (about 7% at p99 at 4,000 B/s, 12 to 18% at
//! 2,000 B/s). Most of the age is the network's own buffer. The largest
//! snapshot was 117 bytes. At 1,000 B/s the remote player received no
//! snapshots at any queue size.
#![cfg(feature = "native")]

use std::time::{Duration, Instant};

use decented_net::{Identity, NetConfig, RoomInfo};
use fray_netlab::shaper::{Profile, Shaper};
use twang_core::Difficulty;
use twang_session::net::{self, QuicClient, QuicHost};
use twang_session::presence::signer_from_keys;
use twang_session::{
    BotPlayer, ClientPhase, ClientSession, HostAuthority, HostConfig, HostPhase, LoopClock, LoopbackConfig,
    LoopbackHub, MuxHostTransport, PeerPersona,
};

/// Players on the host's side (its own seat and bots on in-process links), so
/// the remote player is sent this many fields' snapshots.
const LOCAL: usize = 7;
const WARM_UP_MS: u64 = 2000;
const WINDOW_MS: u64 = 10_000;

fn measure(queue: usize, cap: u64) {
    let dir = std::env::temp_dir().join(format!("twang-queue-{}", std::process::id()));
    let mut cfg = net::net_config(&dir).lan_only();
    cfg.lan_beacon = false;
    cfg.lossy_send_queue_bytes = queue;
    let id = Identity::ephemeral();
    let room = RoomInfo { name: "Queue comparison".into(), max_players: (LOCAL + 1) as u8 };
    let handle = decented_net::host(&cfg, &id, room);

    let epoch = Instant::now();
    let now = || epoch.elapsed().as_millis() as u64 + 1;
    let (addr, token) = loop {
        let _ = handle.poll();
        if let Some(addr) = handle.local_addr() {
            break (addr, handle.lan_token());
        }
        assert!(now() < 10_000, "host readiness timeout");
        std::thread::sleep(Duration::from_millis(2));
    };

    let local = LoopbackHub::new(LoopClock::Real(epoch), 7);
    let mux = MuxHostTransport::new(local.host(), Box::new(QuicHost::new(handle)));
    let (key, signer) = signer_from_keys(id.keys());
    let mut host = HostAuthority::new(
        Box::new(mux),
        HostConfig { room_name: "Queue".into(), seed: Some(7), host_pubkey: Some(key), ..HostConfig::default() },
    );
    host.set_presence_signer(key, signer);
    let persona = Some(PeerPersona { pubkey: key, attestation: None, inbox_relays: Vec::new() });
    let mut locals: Vec<(ClientSession, BotPlayer)> = Vec::new();
    let mut me = ClientSession::new(Box::new(local.connect_as(LoopbackConfig::PERFECT, persona)), "Host", 0);
    me.set_host_seat(key);
    locals.push((me, BotPlayer::new(Difficulty::Hard, 1)));
    for k in 1..LOCAL {
        let s = ClientSession::new(Box::new(local.connect(LoopbackConfig::PERFECT)), &format!("Bot {k}"), 0);
        locals.push((s, BotPlayer::new(Difficulty::Hard, 1 + k as u64)));
    }

    let mut profile = Profile::CLEAN;
    profile.up.delay_ms = 20;
    profile.down.delay_ms = 20;
    if cap > 0 {
        profile.down.rate_bytes_per_s = cap;
        profile.down.queue_bytes = 4096;
    }
    let shaper = Shaper::spawn(([127, 0, 0, 1], addr.port()).into(), profile, 7).unwrap();
    let remote_id = Identity::ephemeral();
    let transport = QuicClient::new(decented_net::join_addr(&cfg, &remote_id, shaper.front_addr(), &token));
    let mut remote = ClientSession::new(Box::new(transport), "Remote", 0);
    let mut remote_bot = BotPlayer::new(Difficulty::Hard, 99);

    let mut started = false;
    let mut window: Option<(u64, u32)> = None;
    let mut ages: Vec<u64> = Vec::new();
    let mut next_sample = 0;
    let mut largest = 0usize;
    loop {
        let t = now();
        assert!(t < 60_000, "stalled: host {:?}, remote {:?}", host.phase(), remote.phase());
        host.update(t);
        for req in host.join_requests() {
            host.accept_pending(req.peer);
        }
        for (s, bot) in &mut locals {
            bot.drive(s, t);
            s.update(t);
            if *s.phase() == ClientPhase::Lobby {
                s.set_ready(true);
            }
        }
        remote_bot.drive(&mut remote, t);
        remote.update(t);
        if matches!(remote.phase(), ClientPhase::ConfirmHost(_)) {
            remote.confirm_host();
        }
        if *remote.phase() == ClientPhase::Lobby {
            remote.set_ready(true);
        }
        if !started && host.phase() == HostPhase::Lobby && host.player_count() == LOCAL + 1 {
            started = host.start(t).is_ok();
        }
        if let (HostPhase::Playing, Some(st)) = (host.phase(), host.match_state()) {
            if st.elapsed_ms >= WARM_UP_MS && t >= next_sample {
                let (at, relayed0) = *window.get_or_insert((t, host.counters().snapshots_relayed));
                let mine = remote.my_slot();
                // Age: how far the remote player's newest snapshot of a field is behind the
                // newest one a player on an in-process link holds (field time, milliseconds).
                for p in st.players.iter().filter(|p| p.alive && Some(p.slot) != mine) {
                    let time = |s: &ClientSession| s.snapshots().get(&p.slot).map(|pair| u64::from(pair.latest.0.time_ms));
                    let Some(fresh) = locals.iter().filter_map(|(s, _)| time(s)).max() else { continue };
                    ages.push(fresh.saturating_sub(time(&remote).unwrap_or(0)));
                }
                for pair in remote.snapshots().values() {
                    let n = twang_session::proto::encode(&twang_session::proto::ToClient::Snapshot(pair.latest.0.clone()));
                    largest = largest.max(n.map_or(0, |b| b.len()));
                }
                next_sample = t + 10;
                if t - at >= WINDOW_MS {
                    let relayed = host.counters().snapshots_relayed - relayed0;
                    let alive = st.players.iter().filter(|p| p.alive).count();
                    assert!(ages.len() > 1000, "too few samples: {}", ages.len());
                    ages.sort_unstable();
                    let age = |p: usize| ages[(ages.len() * p).div_ceil(100) - 1];
                    println!(
                        "queue={queue} cap={cap} relayed_to_all={relayed} alive_at_end={alive} age_ms_p50={} age_ms_p99={} largest_snapshot={largest}",
                        age(50),
                        age(99)
                    );
                    break;
                }
            }
        } else if window.is_some() {
            panic!("the match ended inside the window: {:?}", host.phase());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    remote.leave();
    host.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "real time comparison, run with --ignored --nocapture on an idle host"]
fn compare_snapshot_queues() {
    let default = NetConfig::new(std::env::temp_dir(), net::APP_TAG).lossy_send_queue_bytes;
    let game = net::LOSSY_SEND_QUEUE_BYTES;
    let caps: Vec<u64> = std::env::var("CAPS")
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .unwrap_or_else(|_| vec![0, 4000, 2000]);
    for cap in caps {
        for queue in [default, 8448, game, game, 8448, default] {
            measure(queue, cap);
        }
    }
}
