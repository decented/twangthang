//! Frame-time breakdown and developer render knobs.
//!
//! [`Stages`] accumulates per-stage CPU times and logs one `perf:` line per
//! fps window (every 3 s), never per frame. [`Knobs`] are developer switches
//! for A/B measurements on a phone, read from the `debug.twang.dev` system
//! property on Android (`adb shell setprop debug.twang.dev "nebula=1 bloom=0"`)
//! or the `TWANG_DEV` environment variable on desktop, e.g.
//! `nebula=2 bands=4 bloom=2 present=mailbox autoplay`. Unset means the defaults.
//! Knobs only exist in debug builds and DIAG APKs (`DIAG=1 tools/build-apk.sh`
//! compiles with `TWANG_DIAG=1`): a release APK never reads the property.

use super::canvas::{Instance, Kind};
use crate::game::pilot::PilotMode;
use std::time::Instant;

/// Nebula resolution divisor when nothing overrides it (1 = full
/// resolution). At full resolution its domain-warped fbm (4 x 5 octaves of
/// value noise per pixel) was most of the GPU frame on phones in testing.
pub const DEFAULT_NEBULA_DIV: u32 = 2;
/// The reduced-resolution nebula is redrawn in this many bands, one per frame.
pub const DEFAULT_NEBULA_BANDS: u32 = 4;
/// Bloom chain base divisor when nothing overrides it (2 = starts at half resolution).
pub const DEFAULT_BLOOM_DIV: u32 = 2;

/// Present mode preference (dev only; the product always uses Fifo).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Present {
    Fifo,
    Mailbox,
    Immediate,
}

/// Developer render switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Knobs {
    /// Nebula resolution divisor: 0 = off (flat base colour), 1 = full, 2 = half, 4 = quarter...
    pub nebula_div: u32,
    /// Bloom chain base divisor: 0 = no bloom, 2 = half (three levels: 1/2, 1/4, 1/8), 4 = quarter...
    pub bloom_div: u32,
    /// Reduced-resolution nebula refresh bands (1 = whole nebula every frame).
    pub nebula_bands: u32,
    pub present: Present,
    /// A bot drives the local band in practice (hands-free device runs).
    pub autoplay: bool,
    /// Scripted thumbs in practice and match screens (`pilot=pinch|tight|taut|hold|nearsnap`).
    pub pilot: Option<PilotMode>,
}

impl Default for Knobs {
    fn default() -> Self {
        Knobs { nebula_div: DEFAULT_NEBULA_DIV, bloom_div: DEFAULT_BLOOM_DIV, nebula_bands: DEFAULT_NEBULA_BANDS, present: Present::Fifo, autoplay: false, pilot: None }
    }
}

impl Knobs {
    /// Parse `key=value` words separated by spaces or commas. Unknown words
    /// are ignored (with a warning), so a typo never stops the game.
    pub fn parse(s: &str) -> Knobs {
        let mut k = Knobs::default();
        for word in s.split([' ', ',', ';']).map(str::trim).filter(|w| !w.is_empty()) {
            let (key, val) = word.split_once('=').unwrap_or((word, ""));
            let div = |v: &str| v.parse::<u32>().ok().filter(|d| *d == 0 || d.is_power_of_two()).map(|d| d.min(8));
            match (key, val) {
                ("nebula", v) if div(v).is_some() => k.nebula_div = div(v).unwrap_or(DEFAULT_NEBULA_DIV),
                ("bloom", v) if div(v).is_some_and(|d| d != 1) => k.bloom_div = div(v).unwrap_or(DEFAULT_BLOOM_DIV),
                ("bands", v) if v.parse::<u32>().is_ok_and(|b| (1..=16).contains(&b)) => k.nebula_bands = v.parse().unwrap_or(DEFAULT_NEBULA_BANDS),
                ("present", "fifo") => k.present = Present::Fifo,
                ("present", "mailbox") => k.present = Present::Mailbox,
                ("present", "immediate") => k.present = Present::Immediate,
                ("autoplay", "" | "1" | "on") => k.autoplay = true,
                ("pilot", v) if PilotMode::from_knob(v).is_some() => k.pilot = PilotMode::from_knob(v),
                _ => log::warn!("[dev] unknown knob {word:?}"),
            }
        }
        k
    }

    /// Knobs are honoured in this build (debug, or a DIAG APK).
    pub fn enabled() -> bool {
        cfg!(debug_assertions) || matches!(option_env!("TWANG_DIAG"), Some("1"))
    }

    /// The raw knob string, if one is set (and this build honours knobs).
    pub fn source() -> Option<String> {
        if !Self::enabled() {
            return None;
        }
        #[cfg(target_os = "android")]
        {
            android_prop("debug.twang.dev").filter(|s| !s.is_empty())
        }
        #[cfg(not(target_os = "android"))]
        {
            std::env::var("TWANG_DEV").ok().filter(|s| !s.is_empty())
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) fn android_prop(name: &str) -> Option<String> {
    use std::ffi::{c_char, c_int, CStr, CString};
    extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }
    let name = CString::new(name).ok()?;
    // PROP_VALUE_MAX is 92 bytes including the terminator.
    let mut buf = [0 as c_char; 92];
    // SAFETY: `name` is NUL-terminated and `buf` holds PROP_VALUE_MAX bytes,
    // the most bionic ever writes.
    let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return None;
    }
    // SAFETY: bionic NUL-terminates the value within PROP_VALUE_MAX.
    Some(unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

/// Re-reads the knob source about once a second.
#[derive(Default)]
pub struct KnobPoll {
    last: Option<Instant>,
    raw: Option<String>,
    pub knobs: Knobs,
}

impl KnobPoll {
    /// True when the knobs changed since the last poll.
    pub fn poll(&mut self, now: Instant) -> bool {
        if self.last.is_some_and(|t| now.duration_since(t).as_secs_f32() < 1.0) {
            return false;
        }
        self.last = Some(now);
        let raw = Knobs::source();
        if raw == self.raw {
            return false;
        }
        let knobs = raw.as_deref().map(Knobs::parse).unwrap_or_default();
        log::info!("[dev] knobs {:?} -> {knobs:?}", raw.as_deref().unwrap_or(""));
        self.raw = raw;
        let changed = knobs != self.knobs;
        self.knobs = knobs;
        changed
    }
}

/// One timed stage of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// `online.tick` + link intake.
    Online,
    /// The screen's logic (sim, bots, effects).
    Update,
    /// Backdrop + screen shapes into the canvas.
    Draw,
    /// The screen's egui UI + `end_pass`.
    Ui,
    /// Waiting for a swapchain image.
    Acquire,
    /// Renderer: uniforms, instances, pass recording.
    Encode,
    /// egui tessellation, buffer upload and pass recording.
    Egui,
    Submit,
    Present,
    /// Whole `redraw`, start to end.
    Frame,
    /// From the end of one `redraw` to the start of the next (event loop).
    Gap,
}

const STAGES: [Stage; 11] =
    [Stage::Online, Stage::Update, Stage::Draw, Stage::Ui, Stage::Acquire, Stage::Encode, Stage::Egui, Stage::Submit, Stage::Present, Stage::Frame, Stage::Gap];

fn short(s: Stage) -> &'static str {
    match s {
        Stage::Online => "net",
        Stage::Update => "upd",
        Stage::Draw => "draw",
        Stage::Ui => "ui",
        Stage::Acquire => "acq",
        Stage::Encode => "enc",
        Stage::Egui => "egui",
        Stage::Submit => "sub",
        Stage::Present => "pres",
        Stage::Frame => "frame",
        Stage::Gap => "gap",
    }
}

/// Per-window sums and maxima of stage times (ms) and frame counters.
#[derive(Default)]
pub struct Stages {
    sum: [f64; STAGES.len()],
    max: [f32; STAGES.len()],
    frames: u32,
    instances: (u64, usize),
    shape_mpx: (f64, f32),
    egui_shapes: (u64, usize),
}

impl Stages {
    pub fn add(&mut self, s: Stage, ms: f32) {
        let i = s as usize;
        self.sum[i] += ms as f64;
        self.max[i] = self.max[i].max(ms);
    }

    /// Close a frame: canvas instances, their covered megapixels, egui shapes.
    pub fn frame_done(&mut self, instances: usize, shape_mpx: f32, egui_shapes: usize) {
        self.frames += 1;
        self.instances.0 += instances as u64;
        self.instances.1 = self.instances.1.max(instances);
        self.shape_mpx.0 += shape_mpx as f64;
        self.shape_mpx.1 = self.shape_mpx.1.max(shape_mpx);
        self.egui_shapes.0 += egui_shapes as u64;
        self.egui_shapes.1 = self.egui_shapes.1.max(egui_shapes);
    }

    /// The summary line for this window (avg/max ms per stage), then reset.
    pub fn take_line(&mut self) -> String {
        let n = self.frames.max(1) as f64;
        let mut line = String::from("perf:");
        for s in STAGES {
            let i = s as usize;
            line.push_str(&format!(" {} {:.1}/{:.1}", short(s), self.sum[i] / n, self.max[i]));
        }
        line.push_str(&format!(
            " | inst {:.0}/{} shapeMpx {:.1}/{:.1} egui {:.0}/{} rss {}MB",
            self.instances.0 as f64 / n,
            self.instances.1,
            self.shape_mpx.0 / n,
            self.shape_mpx.1,
            self.egui_shapes.0 as f64 / n,
            self.egui_shapes.1,
            rss_mb().map(|m| m.to_string()).unwrap_or_else(|| "?".into())
        ));
        *self = Stages::default();
        line
    }
}

/// Milliseconds since `t`.
pub fn ms_since(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

/// Resident set size of this process in MB (Linux/Android), for spotting growth.
fn rss_mb() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096 / (1024 * 1024))
}

/// Physical megapixels the shape quads cover (overdraw estimate). Mirrors the
/// quad extents in `shapes.wgsl`'s `vs_shape`.
pub fn shape_mpx(items: &[Instance], ppp: f32) -> f32 {
    let px = 2.0 / ppp.max(1e-3);
    let mut area = 0.0f32;
    for it in items {
        let (r, thick, soft) = (it.radius, it.thick, it.soft);
        let (w, h) = match it.kind {
            k if k == Kind::Capsule as u32 => {
                let e = r + soft + px;
                ((it.a[0] - it.b[0]).abs() + 2.0 * e, (it.a[1] - it.b[1]).abs() + 2.0 * e)
            }
            k if k == Kind::Glow as u32 => {
                let e = r * 1.7 + px;
                ((it.a[0] - it.b[0]).abs() + 2.0 * e, (it.a[1] - it.b[1]).abs() + 2.0 * e)
            }
            k if k == Kind::RoundRect as u32 || k == Kind::RoundRectLine as u32 => {
                let e = thick + soft + px;
                (2.0 * (it.b[0] + e), 2.0 * (it.b[1] + e))
            }
            k if k == Kind::Rock as u32 => {
                let e = r * 1.15 + px;
                (2.0 * e, 2.0 * e)
            }
            _ => {
                let e = r + thick + soft + px;
                (2.0 * e, 2.0 * e)
            }
        };
        area += w * h;
    }
    area * ppp * ppp / 1.0e6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knobs_parse_and_ignore_junk() {
        assert_eq!(Knobs::parse(""), Knobs::default());
        let k = Knobs::parse("nebula=4, bloom=0 present=mailbox autoplay bogus=1 nebula=3");
        assert_eq!(k.nebula_div, 4, "3 is not a power of two: ignored");
        assert_eq!(k.bloom_div, 0);
        assert_eq!(k.present, Present::Mailbox);
        assert_eq!(Knobs::parse("bands=1").nebula_bands, 1);
        assert_eq!(Knobs::parse("bands=0").nebula_bands, DEFAULT_NEBULA_BANDS, "0 bands is ignored");
        assert!(k.autoplay);
        assert_eq!(k.pilot, None);
        assert_eq!(Knobs::parse("pilot=pinch").pilot, Some(PilotMode::Pinch));
        assert_eq!(Knobs::parse("pilot=nearsnap autoplay").pilot, Some(PilotMode::NearSnap));
        assert_eq!(Knobs::parse("pilot=tight").pilot, Some(PilotMode::Tight));
        assert_eq!(Knobs::parse("pilot=bogus").pilot, None, "an unknown pilot is ignored");
        assert_eq!(Knobs::parse("bloom=1").bloom_div, DEFAULT_BLOOM_DIV, "bloom never runs at full resolution");
    }

    #[test]
    fn stages_line_reports_and_resets() {
        let mut s = Stages::default();
        s.add(Stage::Update, 2.0);
        s.add(Stage::Update, 4.0);
        s.frame_done(10, 1.0, 5);
        s.frame_done(30, 3.0, 7);
        let line = s.take_line();
        assert!(line.starts_with("perf: net 0.0/0.0 upd 3.0/4.0"), "{line}");
        assert!(line.contains("inst 20/30"), "{line}");
        assert!(s.take_line().contains("upd 0.0/0.0"));
    }

    #[test]
    fn shape_mpx_counts_quad_area() {
        let mut c = super::super::Canvas::new();
        c.circle(twang_core::Vec2::new(50.0, 50.0), 10.0, super::super::Rgba::WHITE);
        let mpx = shape_mpx(&c.items, 1.0);
        // (10 + 2)^2 * 4 = 576 px at ppp 1 (circle: r + thick 0 + soft 0 + 2 px).
        assert!((mpx * 1.0e6 - 576.0).abs() < 1.0, "{mpx}");
    }
}
