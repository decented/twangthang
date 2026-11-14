//! Crash reports kept on this phone, for a tester to copy by hand.
//!
//! Nothing here is ever sent anywhere (docs/KIT.md): reports are plain text
//! files in `<data dir>/crash/`, shown in Settings ("Last crash") with Copy
//! report and Clear.
//!
//! Two kinds of report:
//! * **A panic.** The panic hook (`crate::install_panic_hook`) writes one:
//!   version, device, GPU, the last lifecycle event and screen, thread,
//!   message, location, backtrace.
//! * **A quiet close.** A session marker (`session.txt`) records the last
//!   lifecycle event and screen while the game runs, and how it ended. If the
//!   next launch finds it still says `running` (the game was in the
//!   foreground and never reached a known exit), the previous run ended
//!   without a clean exit: a native crash, an abort, or the system closing
//!   it. That becomes a report too. Kills while backgrounded are normal on
//!   Android and are not reported (`background`).
//!
//! Known abnormal exits (graphics could not start, a second activity in a
//! running process, the activity destroyed by Android) write their own report.
//!
//! A report holds no identity or relay data (docs/KIT.md): titles and
//! details pass through [`redact`] (URLs, keys, bech32, hex ids, room codes,
//! addresses) before they are written.
//!
//! Every write is atomic (temporary file + rename), at most [`MAX_REPORT_BYTES`]
//! per report, and only the newest [`KEEP`] reports are kept. No native
//! signal handler is installed: Android's debuggerd (and GrapheneOS's own
//! memory-corruption report) own fatal signals, and a handler that got the
//! chaining wrong would destroy those.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::ThreadId;

/// Reports kept (the newest).
pub const KEEP: usize = 3;
/// Largest report written, bytes (a longer one is cut, marked as cut).
pub const MAX_REPORT_BYTES: usize = 64 * 1024;
/// Subdirectory of the data dir.
pub const DIR: &str = "crash";
const SESSION_FILE: &str = "session.txt";
const TRUNCATED: &str = "\n[report truncated]\n";
/// The title of a quiet-close report (Settings shows it).
pub const UNEXPECTED_CLOSE: &str = "The game closed unexpectedly last time";

/// Where reports go for a data dir.
pub fn dir_for(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

// ─── Reports (explicit dir: tested on desktop) ──────────────────────────────

fn unix_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// One report write at a time in this process (two threads would pick the
/// same number). Nothing inside it panics.
static WRITING: Mutex<()> = Mutex::new(());

/// The number in a report's file name (`crash-<n>.txt`; an earlier build's
/// `crash-<ms>-<seq>.txt` counts as its `<ms>`, so new ones sort after it).
fn seq_of(path: &Path) -> Option<u64> {
    let rest = path.file_name()?.to_str()?.strip_prefix("crash-")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Cut `text` to at most [`MAX_REPORT_BYTES`] (on a char boundary), marked.
pub fn cap(text: &str) -> String {
    if text.len() <= MAX_REPORT_BYTES {
        return text.to_string();
    }
    let mut end = MAX_REPORT_BYTES - TRUNCATED.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED}", &text[..end])
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The report files in `dir`, oldest first.
pub fn reports_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("crash-") && n.ends_with(".txt")))
        .collect();
    v.sort();
    v
}

/// Write one report (capped) into `dir`, then keep only the newest [`KEEP`].
/// Files are numbered one past the highest kept, not by the clock: a clock
/// stepped back must not make the newest report sort oldest (and go first).
pub fn write_report_in(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let next = reports_in(dir).iter().filter_map(|p| seq_of(p)).max().map_or(1, |n| n + 1);
    let path = dir.join(format!("crash-{next:016}.txt"));
    atomic_write(&path, cap(text).as_bytes())?;
    let all = reports_in(dir);
    if all.len() > KEEP {
        for old in &all[..all.len() - KEEP] {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(path)
}

/// The kept reports' text, newest first.
pub fn read_all_in(dir: &Path) -> Vec<String> {
    reports_in(dir).iter().rev().filter_map(|p| std::fs::read_to_string(p).ok()).collect()
}

/// Delete every report (and nothing else).
pub fn clear_in(dir: &Path) {
    for p in reports_in(dir) {
        let _ = std::fs::remove_file(p);
    }
}

/// The one-line title of a report (its `title:` line), for Settings.
pub fn title_of(report: &str) -> String {
    report.lines().find_map(|l| l.strip_prefix("title: ")).unwrap_or("The game crashed").trim().to_string()
}

/// What Settings shows: the newest report's title and how many are kept.
pub fn summary_in(dir: &Path) -> Option<(String, usize)> {
    let all = reports_in(dir);
    let newest = std::fs::read_to_string(all.last()?).ok()?;
    Some((title_of(&newest), all.len()))
}

/// Everything "Copy report" puts on the clipboard: every kept report, newest first.
pub fn copy_text_in(dir: &Path) -> Option<String> {
    let all = read_all_in(dir);
    (!all.is_empty()).then(|| all.join("\n──────────\n\n"))
}

// ─── The session marker ─────────────────────────────────────────────────────

/// What the marker holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    /// `running` (foreground), `background`, `panicked` or `ended: <why>`.
    pub state: String,
    pub event: String,
    pub screen: String,
    pub started_ms: u128,
    pub version: String,
}

impl Session {
    fn to_text(&self) -> String {
        format!(
            "state={}\nevent={}\nscreen={}\nstarted_ms={}\nversion={}\n",
            one_line(&self.state),
            one_line(&self.event),
            one_line(&self.screen),
            self.started_ms,
            one_line(&self.version)
        )
    }

    fn parse(text: &str) -> Session {
        let mut s = Session::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "state" => s.state = v.to_string(),
                "event" => s.event = v.to_string(),
                "screen" => s.screen = v.to_string(),
                "started_ms" => s.started_ms = v.parse().unwrap_or(0),
                "version" => s.version = v.to_string(),
                _ => {}
            }
        }
        s
    }
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// Save the marker in `dir`.
pub fn write_session_in(dir: &Path, s: &Session) -> std::io::Result<()> {
    atomic_write(&dir.join(SESSION_FILE), s.to_text().as_bytes())
}

/// The marker the last run left in `dir`, if any.
pub fn read_session_in(dir: &Path) -> Option<Session> {
    std::fs::read_to_string(dir.join(SESSION_FILE)).ok().map(|t| Session::parse(&t))
}

/// The text of a quiet-close report for the previous session `s`.
pub fn unexpected_close_report(s: &Session, device: &str) -> String {
    format!(
        "Twang Thang crash report\ntitle: {UNEXPECTED_CLOSE}\nkind: no clean exit (no Rust panic was recorded: a native crash, an abort, or Android closing the game while it was in front)\nversion: {}\nstarted: {} ms since 1970\nlast lifecycle event: {}\nlast screen: {}\n{device}",
        s.version, s.started_ms, s.event, s.screen
    )
}

/// At launch: if the last session in `dir` never ended cleanly while in the
/// foreground, write its quiet-close report. Returns that report's path.
pub fn check_previous_in(dir: &Path, device: &str) -> Option<PathBuf> {
    let prev = read_session_in(dir)?;
    if prev.state != "running" {
        return None;
    }
    write_report_in(dir, &unexpected_close_report(&prev, device)).ok()
}

// ─── Process-wide state (the hook and the lifecycle use these) ──────────────

static CRASH_DIR: OnceLock<PathBuf> = OnceLock::new();
static SESSION: Mutex<Option<Session>> = Mutex::new(None);
/// Facts for the report header: GPU, the last graphics error.
static FACTS: Mutex<Facts> = Mutex::new(Facts { gpu: String::new(), gpu_error: String::new(), gpu_errors: 0 });

struct Facts {
    gpu: String,
    gpu_error: String,
    gpu_errors: u32,
}

/// The thread that runs the game loop. Recorded by id, not by name:
/// android-activity starts `android_main` on an unnamed `std::thread`.
static GAME_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// This thread runs the game loop (call first thing in `android_main` /
/// `run_desktop`; the first call in a process wins): a panic on it ends the game.
pub fn set_game_thread() {
    let _ = GAME_THREAD.set(std::thread::current().id());
}

/// Whether the calling thread is the game loop's.
pub fn on_game_thread() -> bool {
    GAME_THREAD.get() == Some(&std::thread::current().id())
}

/// A panic the code means to catch (`catch_unwind` around a JNI call or a
/// surface that Android is tearing down): not a crash of the game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Expected {
    /// An ordinary panic: on the game thread it ends the game.
    #[default]
    No,
    /// Caught on purpose and the game keeps running: a report is kept (titled
    /// so), the session marker is left alone.
    Caught,
    /// Caught on purpose and retried later: no report at all.
    Silent,
}

thread_local! {
    static EXPECTED: std::cell::Cell<Expected> = const { std::cell::Cell::new(Expected::No) };
}

/// What the panic hook should make of a panic on this thread right now.
pub fn expected_panic() -> Expected {
    EXPECTED.with(|e| e.get())
}

/// Marks this thread's panics as `kind` until dropped (scopes nest).
pub struct ExpectPanic(Expected);

impl ExpectPanic {
    pub fn new(kind: Expected) -> ExpectPanic {
        ExpectPanic(EXPECTED.with(|e| e.replace(kind)))
    }
}

impl Drop for ExpectPanic {
    fn drop(&mut self) {
        EXPECTED.with(|e| e.set(self.0));
    }
}

/// A panic payload as text (`&str` or `String`, else a placeholder).
pub fn payload_message(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "(non-string panic payload)".to_string()
    }
}

/// The one panic that is expected while Android tears a window down:
/// wgpu-hal's `.expect("AndroidSurface failed")` when it makes a surface.
pub fn is_teardown_panic(message: &str) -> bool {
    message.contains("AndroidSurface")
}

/// What the hook makes of a panic with `message` raised under `expect`:
/// [`Expected::Silent`] holds only for the teardown panic. Any other panic
/// in such a scope still gets its report (as a caught one), so a real
/// graphics failure is never lost.
pub fn effective_expectation(expect: Expected, message: &str) -> Expected {
    if expect == Expected::Silent && !is_teardown_panic(message) {
        Expected::Caught
    } else {
        expect
    }
}

/// Run `f`, a panic in it caught and treated as `kind` by the panic hook.
pub fn catch_expected<T>(kind: Expected, f: impl FnOnce() -> T) -> std::thread::Result<T> {
    let _scope = ExpectPanic::new(kind);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

/// The report title for a panic: `fatal` (on the game thread and not
/// expected) ends the game; a worker's, and one caught on purpose, don't.
pub fn panic_title_for(expect: Expected, fatal: bool, thread: &str, summary: &str) -> String {
    if expect == Expected::Caught {
        format!("A panic was caught (the game kept running): {summary}")
    } else if fatal {
        format!("The game crashed: {summary}")
    } else {
        format!("A panic on thread '{thread}' (the game kept running): {summary}")
    }
}

fn session() -> MutexGuard<'static, Option<Session>> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

fn facts() -> MutexGuard<'static, Facts> {
    FACTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where this process writes reports (once the data dir is known). Idempotent.
pub fn set_data_dir(data_dir: &Path) {
    let _ = CRASH_DIR.set(dir_for(data_dir));
}

pub fn crash_dir() -> Option<&'static Path> {
    CRASH_DIR.get().map(|p| p.as_path())
}

/// Start this run's session: report the previous run if it closed quietly,
/// then mark this one `running`.
pub fn begin_session() {
    let Some(dir) = crash_dir() else { return };
    if let Some(p) = check_previous_in(dir, &device_info()) {
        log::warn!("crash: the last run ended without a clean exit; report {}", p.display());
    }
    let s = Session { state: "running".into(), event: "launch".into(), screen: String::new(), started_ms: unix_ms(), version: crate::util::version_label() };
    let _ = write_session_in(dir, &s);
    *session() = Some(s);
}

/// `wait`: false on the panic hook's path, which may run on a thread that
/// already holds the marker (blocking there would hang): skip instead.
fn update_session(wait: bool, f: impl FnOnce(&mut Session) -> bool) {
    let Some(dir) = crash_dir() else { return };
    let mut g = if wait {
        session()
    } else {
        match SESSION.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        }
    };
    let Some(s) = g.as_mut() else { return };
    if f(s) {
        let _ = write_session_in(dir, s);
    }
}

fn set_event(s: &mut Session, event: &str, state: Option<&str>) -> bool {
    let changed = s.event != event || state.is_some_and(|st| st != s.state);
    s.event = event.to_string();
    if let Some(st) = state {
        s.state = st.to_string();
    }
    changed
}

/// A lifecycle event (resumed, suspended, focus, ...); `state` too if given.
pub fn note_event(event: &str, state: Option<&str>) {
    update_session(true, |s| set_event(s, event, state));
}

/// The screen now showing (written only when it changes).
pub fn note_screen(screen: &str) {
    update_session(true, |s| {
        if s.screen == screen {
            return false;
        }
        s.screen = screen.to_string();
        true
    });
}

/// The run ends through a known path: the next launch reports nothing for it.
pub fn note_ended(why: &str) {
    note_event(why, Some(&format!("ended: {why}")));
}

/// The adapter in use (for the report header).
pub fn note_gpu(info: &str) {
    facts().gpu = info.to_string();
}

/// A wgpu error that was logged instead of panicking.
pub fn note_gpu_error(text: &str) {
    let mut f = facts();
    f.gpu_errors = f.gpu_errors.saturating_add(1);
    f.gpu_error = text.chars().take(2000).collect();
}

/// wgpu errors so far this process, and the last one's text.
pub fn gpu_errors() -> (u32, String) {
    let f = facts();
    (f.gpu_errors, f.gpu_error.clone())
}

/// The header every report starts with (after the title).
pub fn header() -> String {
    // try_lock: the hook may run on a thread that panicked holding one.
    let (gpu, err, n) = match FACTS.try_lock() {
        Ok(f) => (f.gpu.clone(), f.gpu_error.clone(), f.gpu_errors),
        Err(_) => (String::from("(unknown)"), String::new(), 0),
    };
    let (event, screen) = match SESSION.try_lock() {
        Ok(g) => g.as_ref().map(|s| (s.event.clone(), s.screen.clone())).unwrap_or_default(),
        Err(_) => Default::default(),
    };
    let mut h = format!("version: {}\ntime: {} ms since 1970\n{}", crate::util::version_label(), unix_ms(), device_info());
    h.push_str(&format!("gpu: {}\n", if gpu.is_empty() { "(not started)" } else { &gpu }));
    if n > 0 {
        h.push_str(&format!("graphics errors so far: {n}; last: {err}\n"));
    }
    h.push_str(&format!("last lifecycle event: {event}\nlast screen: {screen}\n"));
    // The graphics error text is a driver's or wgpu's words: same guard as the body.
    redact(&h)
}

/// Write a report for a known abnormal end or event (`title` shows in
/// Settings). Title and details are [`redact`]ed first: a report holds no
/// relay, key or room code (docs/KIT.md).
pub fn record(title: &str, details: &str) {
    let Some(dir) = crash_dir() else { return };
    let text = format!("Twang Thang crash report\ntitle: {}\n{}\n{}\n", one_line(&redact(title)), header(), redact(details));
    match write_report_in(dir, &text) {
        Ok(p) => log::warn!("crash: report written: {}", p.display()),
        Err(e) => log::warn!("crash: couldn't write a report: {e}"),
    }
}

/// The panic hook's part: write `report` (thread, message, location,
/// backtrace) with the header under `title`, and mark the session.
/// `game_thread`: the panic ends the game (the marker says `panicked`); a
/// worker's (a network task) leaves the session as it was, and is written
/// once per title per run, so a task panicking in a loop can't rotate the
/// game's own report out.
///
/// A panic in here would abort the process (std does that for a panic in
/// the hook), so nothing here waits on a lock the panicking thread may hold.
pub fn record_panic(title: &str, report: &str, game_thread: bool) {
    static WORKER_TITLES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    if !game_thread {
        let Ok(mut seen) = WORKER_TITLES.try_lock() else { return };
        if seen.iter().any(|t| t == title) {
            return;
        }
        seen.push(title.to_string());
    }
    record(title, report);
    update_session(false, |s| set_event(s, "panic", game_thread.then_some("panicked")));
}

// ─── Redaction ──────────────────────────────────────────────────────────────

/// Room-code letters (`decented_net::room::ALPHABET`).
fn room_letter(b: u8) -> bool {
    b.is_ascii_uppercase() && b != b'I' && b != b'O'
}

const BECH32: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const NOSTR_PREFIXES: [&str; 8] = ["npub1", "nsec1", "nprofile1", "nevent1", "naddr1", "note1", "ncryptsec1", "nrelay1"];

/// What one alphanumeric token is replaced with, if it looks like an
/// identifier: a nostr key or id, any bech32 string, a long hex run (a key,
/// an event id, a tag), a room code.
fn redact_token(tok: &str, standalone: bool) -> Option<&'static str> {
    let b = tok.as_bytes();
    if b.len() >= 32 && b.iter().all(u8::is_ascii_hexdigit) {
        return Some("[hex]");
    }
    let lower = tok.to_ascii_lowercase();
    if NOSTR_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return Some("[key]");
    }
    let same_case = b.iter().all(|c| !c.is_ascii_uppercase()) || b.iter().all(|c| !c.is_ascii_lowercase());
    if let Some(sep) = lower.rfind('1') {
        let (hrp, data) = (&lower[..sep], &lower.as_bytes()[sep + 1..]);
        if same_case && !hrp.is_empty() && hrp.bytes().all(|c| c.is_ascii_lowercase()) && data.len() >= 20 && data.iter().all(|c| BECH32.contains(c)) {
            return Some("[bech32]");
        }
    }
    if standalone && is_room_code_shape(b) {
        return Some("[code]");
    }
    None
}

/// Upper-case words that fit a room code's shape (6 letters, no I or O) and
/// turn up in GPU and system error text; a real code is never one of these.
const CODE_LOOKALIKES: [&[u8]; 8] = [b"RENDER", b"BUFFER", b"STREAM", b"STATUS", b"DEVICE", b"SURFACE", b"MEMORY", b"SHADER"];

/// 6 letters from the room-code alphabet (`decented_net::room`), and not one
/// of the [`CODE_LOOKALIKES`].
fn is_room_code_shape(b: &[u8]) -> bool {
    b.len() == 6 && b.iter().all(|&c| room_letter(c)) && !CODE_LOOKALIKES.contains(&b)
}

/// The token `[i, j)` of `b` stands alone: not part of an identifier joined by
/// `_` (`RENDER_ATTACHMENT`, `VK_ERROR_DEVICE_LOST`), where a 6-letter piece
/// is a word, not a room code.
fn standalone(b: &[u8], i: usize, j: usize) -> bool {
    (i == 0 || b[i - 1] != b'_') && b.get(j) != Some(&b'_')
}

/// An IPv4 address (with a port) starting at `i`: where it ends.
fn ipv4_at(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i;
    for part in 0..4 {
        if part > 0 {
            if b.get(j) != Some(&b'.') {
                return None;
            }
            j += 1;
        }
        let start = j;
        while j < b.len() && b[j].is_ascii_digit() && j - start < 3 {
            j += 1;
        }
        if j == start {
            return None;
        }
    }
    if b.get(j).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'.') {
        return None;
    }
    if b.get(j) == Some(&b':') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    }
    Some(j)
}

/// Home directories and the fixed number of path parts after each that name
/// the account (a user, or a user number and a package).
const HOME_PREFIXES: [(&str, usize); 6] = [(concat!("/ho", "me/"), 1), (concat!("/Us", "ers/"), 1), (concat!("/ro", "ot/"), 0), ("/data/user/", 2), ("/data/data/", 1), ("/storage/emulated/", 1)];

/// The path `s` (it starts with `/`, and ends at the first space or bracket):
/// what to write in place of its first `tail` bytes, if they name a build
/// machine or an account. A dependency's file keeps `<crate>-<version>/src/..`,
/// our own `app/src/..` or `crates/..`; any other file in a home directory
/// keeps what follows the account.
fn path_prefix(s: &str) -> Option<(&'static str, usize)> {
    const CARGO: &str = "/.cargo/registry/src/";
    if let Some(at) = s.find(CARGO) {
        let after = at + CARGO.len();
        let tail = s[after..].find('/').map_or(s.len(), |k| after + k + 1);
        return Some(("[cargo]/", tail));
    }
    let own = [s.find("/app/src/"), s.find("/crates/")].into_iter().flatten().min();
    if let Some(k) = own {
        return Some(("[build]/", k + 1));
    }
    let (prefix, parts) = HOME_PREFIXES.iter().find(|(p, _)| s.starts_with(p))?;
    let mut at = prefix.len();
    for _ in 0..*parts {
        at = s[at..].find('/').map_or(s.len(), |k| at + k + 1);
    }
    Some(("[home]/", at))
}

/// `text` with anything that could name a person, a relay or a room taken
/// out: URLs (`wss://…`, invite links), url's `Domain("…")`, IPv4 addresses,
/// nostr keys and ids (`npub1…`, `nsec1…`), any bech32 string, hex runs of 32
/// or more, room codes (`ABCDEF`, `ABC DEF`: standalone, not a piece of a
/// `_`-joined name, not a [`CODE_LOOKALIKES`] word), and the start of an
/// absolute path (a home, cargo or build directory: the tail stays, see
/// [`path_prefix`]). Reports are copied into public
/// issues by hand; this is the guard against a panic message formatting one.
pub fn redact(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        // A URL: from its scheme to the next space, quote or bracket.
        if b[i].is_ascii_alphabetic() && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut at = i;
            while at < b.len() && (b[at].is_ascii_alphanumeric() || matches!(b[at], b'+' | b'-' | b'.')) {
                at += 1;
            }
            if b[at..].starts_with(b"://") {
                let mut end = at + 3;
                while end < b.len() && !b[end].is_ascii_whitespace() && !matches!(b[end], b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b'}' | b',') {
                    end += 1;
                }
                out.push_str("[url]");
                i = end;
                continue;
            }
        }
        if text[i..].starts_with("Domain(\"") {
            if let Some(close) = text[i + 8..].find('"') {
                out.push_str("Domain(\"[host]\"");
                i += 8 + close + 1;
                continue;
            }
        }
        // An absolute path: its home, build or cargo prefix goes, the tail stays.
        if b[i] == b'/' && (i == 0 || matches!(b[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'`' | b'(' | b'[' | b'=' | b'<')) {
            let end = text[i..].find(|c: char| c.is_whitespace() || "\"'`<>)]},;".contains(c)).map_or(b.len(), |k| i + k);
            if let Some((replacement, tail)) = path_prefix(&text[i..end]) {
                out.push_str(replacement);
                i += tail;
                continue;
            }
        }
        if !b[i].is_ascii_alphanumeric() {
            let ch = text[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // An alphanumeric token [i, j).
        if i == 0 || b[i - 1] != b'.' {
            if let Some(end) = ipv4_at(b, i) {
                out.push_str("[ip]");
                i = end;
                continue;
            }
        }
        let mut j = i;
        while j < b.len() && b[j].is_ascii_alphanumeric() {
            j += 1;
        }
        let tok = &text[i..j];
        // A room code as shown: "ABC DEF".
        let half = |t: &[u8]| t.len() == 3 && t.iter().all(|&c| room_letter(c));
        let alone = standalone(b, i, j);
        if alone && half(tok.as_bytes()) && b.get(j) == Some(&b' ') && b.len() >= j + 4 && half(&b[j + 1..j + 4]) && !b.get(j + 4).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
            out.push_str("[code]");
            i = j + 4;
            continue;
        }
        out.push_str(redact_token(tok, alone).unwrap_or(tok));
        i = j;
    }
    out
}

/// Device facts for the header: model, Android version, build fingerprint;
/// on Android, where our library is loaded (to read backtrace addresses
/// against an unstripped build of the same commit).
pub fn device_info() -> String {
    #[cfg(target_os = "android")]
    {
        let p = |k: &str| crate::render::perf::android_prop(k).unwrap_or_default();
        let lib = std::fs::read_to_string("/proc/self/maps")
            .ok()
            .and_then(|m| m.lines().find(|l| l.contains("libtwang_thang.so")).map(|l| l.split_whitespace().next().unwrap_or("").to_string()))
            .unwrap_or_default();
        format!(
            "device: {} {} ({})\nandroid: {} (SDK {}), security patch {}\nbuild: {}\nlibtwang_thang.so mapped at: {lib}\n",
            p("ro.product.manufacturer"),
            p("ro.product.model"),
            p("ro.product.device"),
            p("ro.build.version.release"),
            p("ro.build.version.sdk"),
            p("ro.build.version.security_patch"),
            p("ro.build.fingerprint"),
        )
    }
    #[cfg(not(target_os = "android"))]
    {
        format!("device: desktop {} {}\n", std::env::consts::OS, std::env::consts::ARCH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("twang-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_report_is_written_whole_and_atomically() {
        let d = tmp("write");
        let p = write_report_in(&d, "Twang Thang crash report\ntitle: The game crashed: boom\nbody").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "Twang Thang crash report\ntitle: The game crashed: boom\nbody");
        let names: Vec<String> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names.len(), 1, "no temporary file left: {names:?}");
        assert_eq!(summary_in(&d), Some(("The game crashed: boom".to_string(), 1)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_the_newest_three_are_kept() {
        let d = tmp("rotate");
        for i in 0..5 {
            write_report_in(&d, &format!("title: report {i}\n")).unwrap();
        }
        let all = read_all_in(&d);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all.iter().map(|t| title_of(t)).collect::<Vec<_>>(), ["report 4", "report 3", "report 2"], "newest first");
        let copied = copy_text_in(&d).unwrap();
        assert!(copied.find("report 4").unwrap() < copied.find("report 2").unwrap());
        clear_in(&d);
        assert!(reports_in(&d).is_empty());
        assert_eq!(summary_in(&d), None);
        assert_eq!(copy_text_in(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_long_report_is_capped_on_a_char_boundary() {
        let d = tmp("cap");
        let long = "é".repeat(MAX_REPORT_BYTES);
        let p = write_report_in(&d, &long).unwrap();
        let got = std::fs::read_to_string(&p).unwrap();
        assert!(got.len() <= MAX_REPORT_BYTES, "{}", got.len());
        assert!(got.ends_with(TRUNCATED));
        assert_eq!(cap("short"), "short");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_run_that_never_ended_cleanly_is_reported_once_and_a_backgrounded_one_is_not() {
        let d = tmp("session");
        assert_eq!(check_previous_in(&d, "device: test\n"), None, "first launch: nothing to report");
        let s = Session { state: "running".into(), event: "focus gained".into(), screen: "Game".into(), started_ms: 42, version: "v9".into() };
        write_session_in(&d, &s).unwrap();
        assert_eq!(read_session_in(&d), Some(s.clone()));
        let p = check_previous_in(&d, "device: test\n").expect("reported");
        let text = std::fs::read_to_string(p).unwrap();
        assert_eq!(title_of(&text), UNEXPECTED_CLOSE);
        assert!(text.contains("last screen: Game") && text.contains("last lifecycle event: focus gained") && text.contains("version: v9"), "{text}");
        for state in ["background", "panicked", "ended: activity destroyed"] {
            write_session_in(&d, &Session { state: state.into(), ..s.clone() }).unwrap();
            assert_eq!(check_previous_in(&d, ""), None, "{state}");
        }
        assert_eq!(reports_in(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_panic_hook_tells_the_game_thread_from_a_worker_and_redacts() {
        // The only test that sets the process-wide dir, the session and the
        // game thread (OnceLocks / process statics).
        set_data_dir(&tmp("hook"));
        let dir = crash_dir().expect("set").to_path_buf();
        begin_session();
        crate::install_panic_hook();

        // A worker (a network task): the game kept running, the marker stays.
        let worker = || std::thread::Builder::new().name("hook-test".into()).spawn(|| panic!("boom from the hook test")).unwrap().join();
        assert!(worker().is_err());
        let all = read_all_in(&dir);
        let r = all.iter().find(|t| t.contains("boom from the hook test")).expect("a report was written");
        assert!(r.contains("version: v") && r.contains("device: ") && r.contains("PANIC on thread 'hook-test'") && r.contains("backtrace:"), "{r}");
        assert!(title_of(r).starts_with("A panic on thread 'hook-test' (the game kept running): boom from the hook test"), "{}", title_of(r));
        assert_eq!(read_session_in(&dir).unwrap().state, "running");
        // The same worker panic again (a task in a loop) writes nothing more.
        let n = reports_in(&dir).len();
        assert!(worker().is_err());
        assert_eq!(reports_in(&dir).len(), n, "one report per worker panic title per run");

        // The game thread, unnamed as android-activity starts it: the game
        // crashed, the marker says so (no "closed unexpectedly" next launch),
        // and no relay or key reaches the file.
        let key = "ab".repeat(32);
        let dir_for_thread = dir.clone();
        let joined = std::thread::spawn(move || {
            set_game_thread();
            assert!(on_game_thread());
            // Caught on purpose: no crash title, the marker stays "running".
            let before = reports_in(&dir_for_thread).len();
            assert!(catch_expected(Expected::Silent, || panic!("AndroidSurface failed (a window going away)")).is_err());
            assert_eq!(reports_in(&dir_for_thread).len(), before, "a silent catch writes no report");
            assert!(catch_expected(Expected::Caught, || panic!("caught inside with_env")).is_err());
            let caught = read_all_in(&dir_for_thread).into_iter().find(|t| t.contains("caught inside with_env")).expect("a report");
            assert!(title_of(&caught).starts_with("A panic was caught (the game kept running): caught inside with_env"), "{}", title_of(&caught));
            assert_eq!(read_session_in(&dir_for_thread).unwrap().state, "running", "a caught panic is not a crash");
            // Silent holds for the teardown panic only: any other still reports.
            assert!(catch_expected(Expected::Silent, || panic!("request_device blew up")).is_err());
            let other = read_all_in(&dir_for_thread).into_iter().find(|t| t.contains("request_device blew up")).expect("a report");
            assert!(title_of(&other).starts_with("A panic was caught (the game kept running): request_device blew up"), "{}", title_of(&other));
            assert_eq!(expected_panic(), Expected::No, "the scope ended");
            panic!("relay wss://relay.example.com/x said no to {key}");
        })
        .join();
        assert!(joined.is_err());
        assert!(!on_game_thread(), "the test thread isn't the game thread");
        let newest = read_all_in(&dir).into_iter().next().unwrap();
        assert!(title_of(&newest).starts_with("The game crashed: relay [url] said no to [hex]"), "{}", title_of(&newest));
        assert!(newest.contains("PANIC on the game thread"), "{newest}");
        assert!(!newest.contains("relay.example.com") && !newest.contains(&"ab".repeat(32)), "{newest}");
        assert_eq!(read_session_in(&dir).unwrap().state, "panicked");
        assert_eq!(check_previous_in(&dir, ""), None, "a recorded panic is not also a quiet close");
    }

    #[test]
    fn expected_panics_nest_and_end_with_their_scope() {
        assert_eq!(expected_panic(), Expected::No);
        {
            let _a = ExpectPanic::new(Expected::Caught);
            assert_eq!(expected_panic(), Expected::Caught);
            assert!(catch_expected(Expected::Silent, || assert_eq!(expected_panic(), Expected::Silent)).is_ok());
            assert_eq!(expected_panic(), Expected::Caught, "the outer scope is back");
        }
        assert_eq!(expected_panic(), Expected::No);
        // A scope is per thread.
        let _a = ExpectPanic::new(Expected::Silent);
        assert_eq!(std::thread::spawn(expected_panic).join().unwrap(), Expected::No);
    }

    #[test]
    fn only_the_teardown_panic_stays_silent() {
        assert_eq!(effective_expectation(Expected::Silent, "AndroidSurface failed: ErrorNativeWindowLost"), Expected::Silent);
        assert_eq!(effective_expectation(Expected::Silent, "called `Result::unwrap()` on an `Err` value"), Expected::Caught);
        assert_eq!(effective_expectation(Expected::No, "boom"), Expected::No);
        assert_eq!(effective_expectation(Expected::Caught, "AndroidSurface"), Expected::Caught);
    }

    #[test]
    fn a_panic_caught_on_purpose_is_never_titled_as_a_crash() {
        let t = |e, fatal| panic_title_for(e, fatal, "w", "boom (x.rs:1)");
        assert_eq!(t(Expected::No, true), "The game crashed: boom (x.rs:1)");
        assert_eq!(t(Expected::No, false), "A panic on thread 'w' (the game kept running): boom (x.rs:1)");
        assert_eq!(t(Expected::Caught, true), "A panic was caught (the game kept running): boom (x.rs:1)");
    }

    #[test]
    fn the_newest_report_is_numbered_past_the_highest_kept_whatever_the_clock() {
        let d = tmp("seq");
        std::fs::create_dir_all(&d).unwrap();
        // A report written when the clock was ahead, or by an older build.
        std::fs::write(d.join("crash-0000000000000041.txt"), "title: old\n").unwrap();
        let p = write_report_in(&d, "title: new\n").unwrap();
        assert_eq!(p.file_name().unwrap(), "crash-0000000000000042.txt");
        assert_eq!(summary_in(&d), Some(("new".to_string(), 2)));
        // An earlier build's name (`crash-<ms>-<seq>.txt`): the next sorts after it.
        clear_in(&d);
        std::fs::write(d.join("crash-0001760000000000-007.txt"), "title: legacy\n").unwrap();
        write_report_in(&d, "title: newer\n").unwrap();
        assert_eq!(summary_in(&d), Some(("newer".to_string(), 2)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn redaction_takes_out_relays_keys_bech32_room_codes_and_addresses() {
        let npub = "npub10xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqpkge6d";
        let hex = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let cases = [
            ("connect wss://relay.damus.io/ failed", "connect [url] failed"),
            ("invite https://twang.example/j#ABCDEF?x=1 bad", "invite [url] bad"),
            ("host: Some(Domain(\"nos.lol\")), port", "host: Some(Domain(\"[host]\")), port"),
            (&format!("key {npub}."), "key [key]."),
            ("nsec1abc", "[key]"),
            (&format!("event {hex}"), "event [hex]"),
            ("lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns", "[bech32]"),
            ("room KXQBTR closed", "room [code] closed"),
            ("code \"KXQ BTR\"", "code \"[code]\""),
            ("Code(\"KXQBTR\")", "Code(\"[code]\")"),
            ("peer 192.168.1.20:4433 left", "peer [ip] left"),
            ("joined KXQBTR via RENDER_ATTACHMENT", "joined [code] via RENDER_ATTACHMENT"),
        ];
        for (raw, want) in cases {
            assert_eq!(redact(raw), want, "{raw}");
        }
        // What a report needs stays.
        for keep in [
            "called `Option::unwrap()` on a `None` value",
            "at app/src/lib.rs:123:5",
            "v0.7.0 (abc1234)",
            "frame 0x7f00123456ab in twang_thang::app::App::redraw::h1a2b3c4d5e6f7a8b",
            "PANIC on thread 'main'; FAILED; GPU ERROR; Mali-G715",
            "TextureUsages(RENDER_ATTACHMENT | COPY_DST) is not supported",
            "Validation Error: BUFFER_USAGE STREAM_COPY RENDER_ATTACHMENT",
            "RENDER BUFFER STREAM",
            "vkAcquireNextImageKHR failed: VK_ERROR_SURFACE_LOST_KHR",
            "VK_ERROR_DEVICE_LOST",
            "thread 'tokio-runtime-worker' é ü",
        ] {
            assert_eq!(redact(keep), keep);
        }
    }

    /// Absolute paths lose the account and the build machine, and keep the
    /// crate-relative tail; the header goes through the same guard. The home
    /// directories are built from parts, so no path to a real one is written here.
    #[test]
    fn redaction_takes_out_home_and_build_directories_and_the_header_is_redacted() {
        let home = format!("/{}/{}", "home", "ci-runner");
        let mac = format!("/{}/{}", "Users", "ci-runner");
        let cases = [
            (format!("PANIC at {home}/.cargo/registry/src/index.crates.io-6f17d22bba15001f/egui-0.34.3/src/context.rs:1449:9"), "PANIC at [cargo]/egui-0.34.3/src/context.rs:1449:9"),
            (format!("at {home}/work/TwangThang/app/src/lib.rs:170:5"), "at [build]/app/src/lib.rs:170:5"),
            (format!("at {mac}/src/game/crates/twang-session/src/proto.rs:9"), "at [build]/crates/twang-session/src/proto.rs:9"),
            (format!("io error: \"{home}/notes/profile.json\" missing"), "io error: \"[home]/notes/profile.json\" missing"),
            ("file /data/user/0/org.example.pkg/files/profile.json (code 2)".to_string(), "file [home]/files/profile.json (code 2)"),
            (format!("({home})"), "([home]/)"),
        ];
        for (raw, want) in &cases {
            let got = redact(raw);
            assert_eq!(got, *want, "{raw}");
            assert!(!got.contains("ci-runner"), "{got}");
        }
        // Paths that name nobody stay, and so does a relative one.
        for keep in ["at app/src/lib.rs:123:5", "lib /system/lib64/libvulkan.so loaded", concat!("a/ho", "me/b")] {
            assert_eq!(redact(keep), keep);
        }
        // Idempotent: a report redacted twice (title, details, header) reads the same.
        let once = redact(&cases[0].0);
        assert_eq!(redact(&once), once);
        // The header's graphics error line is redacted like the body.
        {
            let mut f = FACTS.lock().unwrap();
            f.gpu_errors = 1;
            f.gpu_error = format!("device lost at {home}/x/app/src/render/gpu.rs wss://relay.example/");
        }
        let h = header();
        assert!(h.contains("last: device lost at [build]/app/src/render/gpu.rs [url]"), "{h}");
        assert!(!h.contains("ci-runner") && !h.contains("relay.example"), "{h}");
        {
            let mut f = FACTS.lock().unwrap();
            f.gpu_errors = 0;
            f.gpu_error.clear();
        }
    }

    #[test]
    fn marker_fields_stay_on_one_line() {
        let s = Session { state: "ended: a\nb".into(), event: "x=y".into(), ..Default::default() };
        let back = Session::parse(&s.to_text());
        assert_eq!(back.state, "ended: a b");
        assert_eq!(back.event, "x=y");
    }
}
