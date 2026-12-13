//! `twang-headless` — real multi-process matches with bots.
//!
//! ```text
//! twang-headless host --players N [--lan] [--data-dir D] [--lan-port P] [--relays URL,URL] [--seed S]
//! twang-headless host --virtual-demo N [--seed S]
//! twang-headless join (--code XXXXXX | --lan) [--data-dir D] [--lan-port P] [--relays URL,URL]
//! twang-headless migration-host --data-dir D --standby PUBKEY_HEX|any [--players N] [--lan-port P]
//!     [--test-identity] [--lobby-seconds S] [--seed S] [--seconds N]
//! ```
//!
//! `migration-host` is the host process of the host-migration kill trial: a
//! phone-like host that plays its own seat, arms the room with the standby
//! device `--standby`, plays the match armed and prints JSON barrier lines on
//! stdout (see `headless/migration_host.rs` and `docs/host-migration.md`).
//! Test harness only — not for real rooms: it admits by a key allowlist (or,
//! with `--standby any`, every human whose attestation verifies) and accepts
//! any non-empty attestation from a pinned key.
//!
//! `--virtual-demo N` hosts over decented-net virtual links (the transport
//! Bluetooth uses) and plays N bot joiners in-process, each on its own
//! in-memory link: the whole match, QUIC handshake included, with no sockets.
//!
//! Every instance plays with a `normal` bot. The host prints `CODE=XXXXXX`,
//! waits for N−1 joiners, starts, checks the ledger invariants continuously and
//! prints a JSON summary. Exit code 0 only when the match completes (a winner,
//! within 10 minutes) with zero invariant violations. A joiner exits 0 when it
//! receives the results.

#[path = "headless/migration_host.rs"]
mod migration_host;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use decented_net::{ClientHandle, HostEvent, HostHandle, Identity, NetConfig, RoomInfo};
use twang_core::Difficulty;
use twang_session::net::{QuicClient, QuicHost};
use twang_session::presence::signer_from_keys;
use twang_session::{
    BotPlayer, ClientPhase, ClientSession, HostAuthority, HostConfig, HostPhase, LoopClock,
    LoopbackConfig, LoopbackHub, MuxHostTransport, PeerPersona, SeatPresenceState,
};

const MATCH_CAP: Duration = Duration::from_secs(600);
const LOBBY_CAP: Duration = Duration::from_secs(300);
const FRAME: Duration = Duration::from_millis(4);
/// The host waits this long for every seat to prove presence before starting.
const PRESENCE_WAIT: Duration = Duration::from_secs(6);

/// "0:present 1:checking ..." for every seat in the lobby, and whether all
/// of them are present.
fn presence_report(me: &ClientSession) -> Option<(String, bool)> {
    let lobby = me.lobby()?;
    let word = |s| match s {
        SeatPresenceState::Present => "present",
        SeatPresenceState::Checking => "checking",
        SeatPresenceState::Unverified => "unverified",
        SeatPresenceState::Bot => "bot",
    };
    let parts: Vec<String> = lobby.players.iter().map(|p| format!("{}:{}", p.slot, word(me.seat_presence(p.slot)))).collect();
    let all = !lobby.players.is_empty() && lobby.players.iter().all(|p| me.seat_presence(p.slot) == SeatPresenceState::Present);
    Some((parts.join(" "), all))
}

/// Print the presence line when it changes.
fn log_presence(me: &ClientSession, last: &mut String) {
    if let Some((line, _)) = presence_report(me) {
        if line != *last {
            eprintln!("presence {line}");
            *last = line;
        }
    }
}

struct Args {
    cmd: String,
    players: usize,
    lan: bool,
    code: Option<String>,
    data_dir: Option<PathBuf>,
    lan_port: Option<u16>,
    relays: Option<Vec<String>>,
    seed: Option<u64>,
    /// Joiners to play in-process over virtual links.
    virtual_demo: Option<usize>,
    /// `migration-host`: the standby device's runtime key (hex).
    standby: Option<String>,
    /// `migration-host`: how long the process runs unless killed.
    seconds: Option<u64>,
    /// `migration-host`: mint the host's own attestation at start-up.
    test_identity: bool,
    /// `migration-host`: the cap on lobby, arming and switch together.
    lobby_seconds: Option<u64>,
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  twang-headless host --players N [--lan] [--data-dir D] [--lan-port P] [--relays URL,URL] [--seed S]\n  twang-headless host --virtual-demo N [--seed S]\n  twang-headless join (--code XXXXXX | --lan) [--data-dir D] [--lan-port P] [--relays URL,URL]\n  twang-headless migration-host --data-dir D --standby PUBKEY_HEX|any [--players N] [--lan-port P] [--test-identity] [--lobby-seconds S] [--seed S] [--seconds N]\n    (migration-host: test harness only, not for real rooms; it admits by a key allowlist, or every attested human with --standby any)"
    );
    std::process::exit(2);
}

fn parse() -> Args {
    parse_from(std::env::args().skip(1)).unwrap_or_else(|| usage())
}

/// The arguments after the program name; `None` is a usage error.
fn parse_from(mut it: impl Iterator<Item = String>) -> Option<Args> {
    let cmd = it.next()?;
    let mut a = Args { cmd, players: 2, lan: false, code: None, data_dir: None, lan_port: None, relays: None, seed: None, virtual_demo: None, standby: None, seconds: None, test_identity: false, lobby_seconds: None };
    while let Some(flag) = it.next() {
        let mut val = || it.next();
        match flag.as_str() {
            "--players" => a.players = val()?.parse().ok()?,
            "--lan" => a.lan = true,
            "--code" => a.code = Some(val()?),
            "--data-dir" => a.data_dir = Some(PathBuf::from(val()?)),
            "--lan-port" => a.lan_port = Some(val()?.parse().ok()?),
            "--relays" => a.relays = Some(val()?.split(',').map(str::to_string).collect()),
            "--seed" => a.seed = Some(val()?.parse().ok()?),
            "--virtual-demo" => a.virtual_demo = Some(val()?.parse().ok()?),
            "--standby" => a.standby = Some(val()?),
            "--seconds" => a.seconds = Some(val()?.parse().ok()?),
            "--test-identity" => a.test_identity = true,
            "--lobby-seconds" => a.lobby_seconds = Some(val()?.parse().ok()?),
            _ => return None,
        }
    }
    if let Some(n) = a.virtual_demo {
        a.players = n + 1;
        a.lan = true;
    }
    if !(2..=8).contains(&a.players) {
        return None;
    }
    if a.cmd != "migration-host" && (a.test_identity || a.lobby_seconds.is_some()) {
        return None;
    }
    Some(a)
}

/// The `migration-host` run arguments; `None` is a usage error.
fn migration_args(a: &Args) -> Option<migration_host::MigrationArgs> {
    let (Some(data_dir), Some(standby)) = (a.data_dir.clone(), a.standby.clone()) else {
        return None;
    };
    Some(migration_host::MigrationArgs {
        data_dir,
        standby,
        seed: a.seed,
        seconds: a.seconds.unwrap_or(300),
        players: a.players,
        lan_port: a.lan_port,
        test_identity: a.test_identity,
        lobby_seconds: a.lobby_seconds.unwrap_or(60),
    })
}

struct StderrLog;
impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::max_level()
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("[{:<5}] {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

fn net_config(a: &Args) -> (NetConfig, Identity) {
    let dir = a.data_dir.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("twang-headless-{}", std::process::id()))
    });
    let id = Identity::load_or_create(&dir).unwrap_or_else(|e| {
        eprintln!("identity: {e}");
        std::process::exit(1);
    });
    let mut cfg = twang_session::net::net_config(dir);
    if a.lan {
        cfg = cfg.lan_only();
    }
    if let Some(p) = a.lan_port {
        cfg.lan_port = p;
    }
    if let Some(r) = &a.relays {
        cfg.relays = r.clone();
    }
    (cfg, id)
}

fn main() {
    let a = parse();
    let level = match std::env::var("TWANG_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("info") => log::LevelFilter::Info,
        _ => log::LevelFilter::Warn,
    };
    let _ = log::set_logger(&StderrLog);
    log::set_max_level(level);
    let code = match a.cmd.as_str() {
        "host" => run_host(&a),
        "join" => run_join(&a),
        "migration-host" => run_migration_host(&a),
        _ => usage(),
    };
    std::process::exit(code);
}

fn run_migration_host(a: &Args) -> i32 {
    let args = migration_args(a).unwrap_or_else(|| usage());
    match migration_host::run(&args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("migration host: {e}");
            1
        }
    }
}

fn run_host(a: &Args) -> i32 {
    let (cfg, id) = net_config(a);
    let room = RoomInfo { name: "Headless".into(), max_players: a.players as u8 };
    let Some(joiners) = a.virtual_demo else {
        return host_match(a, &cfg, &id, decented_net::host(&cfg, &id, room));
    };
    let (links_tx, links_rx) = decented_net::virtual_link_queue(16);
    let handle = decented_net::host_virtual(&cfg, &id, room, links_rx);
    let bots: Vec<_> = (0..joiners)
        .map(|k| {
            let (joiner_end, host_end) = decented_net::virtual_pair(&format!("virtual {k}"), "host", 1024);
            links_tx.try_send(host_end).expect("the host takes the link");
            std::thread::spawn(move || {
                let cfg = twang_session::net::net_config(std::env::temp_dir()).lan_only();
                let id = Identity::ephemeral();
                let handle = decented_net::join_virtual(&cfg, &id, joiner_end);
                join_match(handle, &id, &format!("[joiner {k}] "), 1000 + k as u64)
            })
        })
        .collect();
    let host_rc = host_match(a, &cfg, &id, handle);
    let joiner_rcs: Vec<i32> = bots.into_iter().map(|b| b.join().unwrap_or(1)).collect();
    eprintln!("VIRTUAL joiners={joiners} joiner_exit_codes={joiner_rcs:?}");
    if host_rc == 0 && joiner_rcs.iter().all(|&rc| rc == 0) {
        0
    } else {
        1
    }
}

fn host_match(a: &Args, cfg: &NetConfig, id: &Identity, handle: HostHandle) -> i32 {
    let ready_by = Instant::now() + Duration::from_secs(30);
    loop {
        match handle.poll() {
            Some(HostEvent::Ready { code }) => {
                println!("CODE={code}");
                let _ = std::io::stdout().flush();
                break;
            }
            Some(HostEvent::Failed { reason }) => {
                eprintln!("host failed: {reason}");
                return 1;
            }
            Some(other) => eprintln!("early event: {other:?}"),
            None => std::thread::sleep(Duration::from_millis(10)),
        }
        if Instant::now() > ready_by {
            eprintln!("host never became ready");
            return 1;
        }
    }
    eprintln!("hosting on {:?}, relays {:?}", handle.local_addr(), cfg.relays);

    let epoch = Instant::now();
    let now_ms = || epoch.elapsed().as_millis() as u64;
    let local = LoopbackHub::new(LoopClock::Real(epoch), 1);
    let mux = MuxHostTransport::new(local.host(), Box::new(QuicHost::new(handle)));
    let (my_key, signer) = signer_from_keys(id.keys());
    let mut host = HostAuthority::new(
        Box::new(mux),
        HostConfig { room_name: "Headless".into(), seed: a.seed, host_pubkey: Some(my_key), ..HostConfig::default() },
    );
    host.set_presence_signer(my_key, signer);
    let persona = Some(PeerPersona { pubkey: my_key, attestation: None, inbox_relays: Vec::new() });
    let mut me = ClientSession::new(Box::new(local.connect_as(LoopbackConfig::PERFECT, persona)), "Host", 0);
    me.set_host_seat(my_key);
    let mut last_presence = String::new();
    let mut full_since: Option<Instant> = None;
    // Every seat's presence as the host player saw it when the match started
    // (joiners leave after the results, which empties the lobby).
    let mut start_presence: Option<(String, bool)> = None;
    let mut bot = BotPlayer::new(Difficulty::Normal, a.seed.unwrap_or(1));

    let lobby_deadline = Instant::now() + LOBBY_CAP;
    let mut started_at: Option<Instant> = None;
    let mut results_at: Option<Instant> = None;
    let mut last_report = Instant::now();
    loop {
        let now = now_ms();
        host.update(now);
        // The headless host stands in for the person holding the host phone:
        // it lets in every Bluetooth joiner that knocks (LAN/WAN never wait).
        for req in host.join_requests() {
            if host.accept_pending(req.peer) {
                eprintln!("ACCEPT peer={:?} link={:?} name={}", req.peer, req.link, req.hello_name);
            }
        }
        bot.drive(&mut me, now);
        me.update(now);
        log_presence(&me, &mut last_presence);

        match host.phase() {
            HostPhase::Lobby => {
                if host.player_count() >= a.players {
                    // Let every seat prove presence first (a lobby is where
                    // it is decided); give up waiting after a few seconds.
                    let since = *full_since.get_or_insert_with(Instant::now);
                    let all_present = presence_report(&me).is_some_and(|(_, all)| all);
                    if !all_present && since.elapsed() < PRESENCE_WAIT {
                        std::thread::sleep(FRAME);
                        continue;
                    }
                    start_presence = presence_report(&me);
                    eprintln!("lobby full ({} players); starting", host.player_count());
                    if let Err(e) = host.start(now) {
                        eprintln!("start failed: {e}");
                        return 1;
                    }
                    started_at = Some(Instant::now());
                } else if Instant::now() > lobby_deadline {
                    eprintln!("only {} of {} players joined", host.player_count(), a.players);
                    host.shutdown();
                    return 1;
                }
            }
            HostPhase::Results => {
                let at = *results_at.get_or_insert_with(Instant::now);
                // Let the results reach everyone before saying goodbye.
                if at.elapsed() > Duration::from_millis(1500) {
                    break;
                }
            }
            _ => {}
        }
        if let Some(s) = started_at {
            if s.elapsed() > MATCH_CAP && results_at.is_none() {
                eprintln!("match cap of {}s reached", MATCH_CAP.as_secs());
                break;
            }
            if last_report.elapsed() > Duration::from_secs(15) {
                last_report = Instant::now();
                if let Some(st) = host.match_state() {
                    let lives: Vec<String> = st
                        .players
                        .iter()
                        .map(|p| format!("{}:{}{}", p.slot, p.lives, if p.alive { "" } else { "x" }))
                        .collect();
                    eprintln!(
                        "t={}s balls={} lives=[{}] goals={} handoffs={} violations={}",
                        st.elapsed_ms / 1000,
                        st.balls_in_play,
                        lives.join(" "),
                        host.counters().goals,
                        host.counters().handoffs,
                        host.violations().1
                    );
                }
            }
        }
        std::thread::sleep(FRAME);
    }
    let summary = host.summary();
    println!("{}", serde_json::to_string(&summary).unwrap_or_default());
    if let Some((line, all)) = start_presence {
        eprintln!("PRESENCE all_present={all} seats=[{line}]");
    }
    let ok = summary.completed && summary.winner.is_some() && summary.violation_count == 0;
    eprintln!(
        "SUMMARY completed={} winner={:?} duration={}s goals={} handoffs={} dimension_sinks={} dimension_copies={} respawns={} bumpers={} timeouts={} stale={} violations={}",
        summary.completed,
        summary.winner,
        summary.duration_ms / 1000,
        summary.counters.goals,
        summary.counters.handoffs,
        summary.counters.dimension_sinks,
        summary.counters.dimension_copies,
        summary.counters.respawns,
        summary.counters.bumpers,
        summary.counters.transit_timeouts,
        summary.counters.stale_messages,
        summary.violation_count
    );
    host.shutdown();
    if ok {
        0
    } else {
        1
    }
}

fn run_join(a: &Args) -> i32 {
    let (cfg, id) = net_config(a);
    let handle = if a.lan {
        let mut browser = decented_net::lan_browse(&cfg);
        if !browser.is_listening() {
            eprintln!("cannot listen for LAN beacons on port {}", cfg.lan_port);
            return 1;
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let room = loop {
            let rooms = browser.poll();
            let pick = rooms
                .into_iter()
                .find(|r| a.code.as_deref().is_none_or(|c| c.eq_ignore_ascii_case(&r.code)));
            if let Some(r) = pick {
                break r;
            }
            if Instant::now() > deadline {
                eprintln!("no LAN room heard");
                return 1;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        eprintln!("found LAN room {} ({}) at {}", room.code, room.name, room.addr);
        decented_net::join_lan(&cfg, &id, &room)
    } else {
        let Some(code) = &a.code else { usage() };
        decented_net::join(&cfg, &id, code)
    };
    join_match(handle, &id, "", std::process::id() as u64)
}

/// Play one bot joiner to the results. `tag` prefixes its log lines.
fn join_match(handle: ClientHandle, id: &Identity, tag: &str, bot_seed: u64) -> i32 {
    let epoch = Instant::now();
    let now_ms = || epoch.elapsed().as_millis() as u64;
    let mut me = ClientSession::new(Box::new(QuicClient::new(handle)), "Bot", 1);
    let (my_key, signer) = signer_from_keys(id.keys());
    me.set_presence_signer(my_key, signer);
    let mut last_presence = String::new();
    // The last time every seat was present (seats expire once the lobby's
    // heartbeat stops, i.e. during the match).
    let mut best_presence: Option<(String, bool)> = None;
    let mut bot = BotPlayer::new(Difficulty::Normal, bot_seed);
    let deadline = Instant::now() + LOBBY_CAP + MATCH_CAP + Duration::from_secs(30);
    let mut last_phase = me.phase().clone();
    let joined_at = Instant::now();
    loop {
        let now = now_ms();
        bot.drive(&mut me, now);
        me.update(now);
        log_presence(&me, &mut last_presence);
        if let Some(r) = presence_report(&me).filter(|r| r.1) {
            best_presence = Some(r);
        }
        if *me.phase() != last_phase {
            last_phase = me.phase().clone();
            eprintln!("{tag}[{:.1}s] phase {:?}", joined_at.elapsed().as_secs_f32(), last_phase);
        }
        // Headless always accepts the host it reached (an app shows
        // "Join <name>'s game?" here).
        if let ClientPhase::ConfirmHost(h) = me.phase() {
            eprintln!("{tag}host verified: {} [{}] - joining", h.name, h.npub_prefix());
            me.confirm_host();
        }
        match me.phase() {
            ClientPhase::Results
            | ClientPhase::HostLeft
            | ClientPhase::Failed(_)
            | ClientPhase::Rejected(_)
            | ClientPhase::Disconnected(_) => break,
            _ => {}
        }
        if Instant::now() > deadline {
            eprintln!("{tag}gave up waiting");
            break;
        }
        std::thread::sleep(FRAME);
    }
    let results = me.results().cloned();
    let summary = serde_json::json!({
        "slot": me.my_slot(),
        "phase": format!("{:?}", me.phase()),
        "winner": results.as_ref().map(|r| r.winner),
        "stats": me.stats(),
        "clock_offset_ms": me.clock().offset_ms(),
        "rtt_ms": me.clock().rtt_ms(),
        "standings": results.as_ref().map(|r| r.standings.iter().map(|p| p.slot).collect::<Vec<_>>()),
    });
    println!("{tag}{summary}");
    if let Some((line, all)) = best_presence.or_else(|| presence_report(&me)) {
        eprintln!("{tag}PRESENCE all_present={all} seats=[{line}]");
    }
    let ok = results.is_some();
    eprintln!(
        "{tag}SUMMARY slot={:?} phase={:?} results={} winner={:?}",
        me.my_slot(),
        me.phase(),
        ok,
        results.as_ref().map(|r| r.winner)
    );
    me.leave();
    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Option<Args> {
        parse_from(line.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn migration_host_defaults_are_unchanged() {
        let a = args("migration-host --data-dir d --standby ab --seed 3").expect("parses");
        let m = migration_args(&a).expect("migration args");
        assert_eq!((m.standby.as_str(), m.seed, m.seconds), ("ab", Some(3), 300));
        assert_eq!((m.players, m.lan_port, m.test_identity, m.lobby_seconds), (2, None, false, 60));
    }

    #[test]
    fn migration_host_parses_the_phone_run_flags() {
        let a = args(
            "migration-host --data-dir d --lan-port 7715 --standby any --players 3 \
             --test-identity --lobby-seconds 180 --seconds 900",
        )
        .expect("the phone-run flags parse");
        let m = migration_args(&a).expect("migration args");
        assert_eq!((m.standby.as_str(), m.seconds), ("any", 900));
        assert_eq!((m.players, m.lan_port, m.test_identity, m.lobby_seconds), (3, Some(7715), true, 180));
    }

    #[test]
    fn the_migration_host_flags_are_refused_elsewhere() {
        assert!(args("host --players 2 --test-identity").is_none(), "--test-identity outside migration-host");
        assert!(args("join --lan --lobby-seconds 5").is_none(), "--lobby-seconds outside migration-host");
        assert!(args("host --players 2 --lan-port 7715").is_some());
    }
}
