//! The windowed app: winit 0.30 `ApplicationHandler` (desktop + Android),
//! wgpu surface, input routing, the frame loop.
//!
//! Boot pattern after Axe'n'Stax (MIT): the window + surface are created in
//! `resumed` and dropped in `suspended` (Android destroys the surface when
//! backgrounded); the GPU device, renderers and egui's textures live on
//! across that. The event loop polls and redraws continuously.

use crate::engine::Engine;
use crate::platform::crash;
use crate::platform::TouchPhase;
use crate::render::pacing::{self, Pacer};
use crate::render::perf::{self, KnobPoll, Present, Stage, Stages};
use crate::ui::screens::ScreenKind;
use crate::render::{gpu, Gpu, Renderer};
use crate::ui::painter::EguiPainter;
use std::sync::Arc;
use std::time::Instant;
use twang_core::Vec2;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::keyboard::{Key, NamedKey};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

/// The GPU device and everything uploaded to it. Kept across Android's
/// surface loss (pause/resume): only the window surface is rebuilt, so what
/// egui uploaded once (the font atlas, `Managed(0)`) stays valid.
struct Device {
    gpu: Gpu,
    renderer: Renderer,
    painter: EguiPainter,
}

/// The window and its surface: dropped in `suspended`, rebuilt in `resumed`.
struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    egui_state: egui_winit::State,
    /// The refresh rate last asked of the display for this window.
    display_hint: Option<f32>,
}

/// Frame-rate meter (logged every few seconds and on exit).
#[derive(Default)]
pub struct FpsMeter {
    window_start: Option<Instant>,
    frames: u32,
    pub samples: Vec<f32>,
}

impl FpsMeter {
    /// Count a frame; true when a window closed (and its `fps:` line was logged).
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        let start = *self.window_start.get_or_insert(now);
        self.frames += 1;
        let el = now.duration_since(start).as_secs_f32();
        if el >= 3.0 {
            let fps = self.frames as f32 / el;
            log::info!("fps: {fps:.1}");
            self.samples.push(fps);
            self.frames = 0;
            self.window_start = Some(now);
            return true;
        }
        false
    }

    /// Start a fresh window (after a pause, so it isn't averaged in).
    fn restart(&mut self) {
        self.window_start = None;
        self.frames = 0;
    }

    pub fn average(&self) -> Option<f32> {
        if self.samples.is_empty() {
            None
        } else {
            Some(self.samples.iter().sum::<f32>() / self.samples.len() as f32)
        }
    }
}

pub struct App {
    engine: Engine,
    device: Option<Device>,
    gfx: Option<Gfx>,
    last: Option<Instant>,
    pub fps: FpsMeter,
    /// Quit after this many seconds (smoke tests); None = run until closed.
    pub quit_after: Option<f32>,
    started: Instant,
    /// Per-stage CPU times, logged as `perf:` with each `fps:` line.
    stages: Stages,
    /// End of the previous redraw (for the event-loop gap).
    frame_end: Option<Instant>,
    /// Developer render switches (`debug.twang.dev` / `TWANG_DEV`).
    knobs: KnobPoll,
    /// 30 fps outside a match, full rate in one or after input.
    pacer: Pacer,
    /// The screen drawn last (a change boosts the pacer).
    last_kind: Option<ScreenKind>,
    /// The window has input focus. On Android nothing is drawn without it
    /// (activity paused under a dialog, the shade or another app).
    focused: bool,
    /// The window's scale factor when graphics were last up: touches still arrive
    /// while a graphics rebuild has no window state to ask.
    last_scale: f32,
    /// The surface or the device was lost: rebuild them before the next frame.
    rebuild: Rebuild,
    /// The old surface is gone; a new one is made for this window once the
    /// moment has passed (and the game has focus).
    pending: Option<PendingRebuild>,
    /// A rebuild waiting to see whether the window really goes away.
    torn: Option<TornWait>,
    /// Rebuilds lately: too many and the game ends with a report.
    rebuilds: RebuildBudget,
    /// Graphics errors frame by frame: the first is reported, a run of them
    /// (nothing drawing) ends the game with a report.
    gpu_watch: ErrorWatch,
    /// Open only OpenGL ES devices from now on (the first kind kept failing).
    gl_only: bool,
    /// When the window was last taken away (Android: the activity stopped).
    suspended_at: Option<Instant>,
}

/// What [`App::redraw`] found broken, fixed outside its borrows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Rebuild {
    #[default]
    None,
    /// `Lost`: a new surface for the same window (wgpu's advice; configuring
    /// the lost one again is an error).
    Surface,
    /// The device is lost (or kept failing): a new device, pipelines and surface.
    Device,
}

struct PendingRebuild {
    window: Arc<Window>,
    what: Rebuild,
    due: Instant,
    /// The second try, after the window was found going away: another one
    /// fails the game with a report.
    retried: bool,
}

/// A rebuild that found the window going away, waiting for the `suspended`
/// that should follow. If none comes by `due` the rebuild is tried once more.
struct TornWait {
    window: Arc<Window>,
    what: Rebuild,
    due: Instant,
}

/// How long a rebuild that found its window going away waits for `suspended`.
const TORN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What to do when making graphics finds the window going away: wait this
/// long for `suspended` (then try once more), or, if that retry was already
/// the one that found it, `None`: end the game with a report. One rule for a
/// rebuild and for a resume.
fn torn_wait(retried: bool) -> Option<std::time::Duration> {
    if retried {
        None
    } else {
        Some(TORN_WAIT)
    }
}

/// The old surface is dropped at once, the new one made this much later:
/// a window Android is tearing down makes surface creation panic in wgpu-hal,
/// and by then `suspended` has usually arrived (it drops the rebuild).
const REBUILD_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// Graphics rebuilds allowed within [`RebuildBudget::WINDOW`]; one more and
/// the game ends with a report instead of rebuilding forever. Device rebuilds
/// are counted apart: only they say the GPU keeps failing (a lost surface is
/// the window's doing), so only they send the game to OpenGL ES.
#[derive(Default)]
pub(crate) struct RebuildBudget {
    times: Vec<Instant>,
    devices: Vec<Instant>,
}

/// What one [`RebuildBudget::spend`] leaves: rebuilds of any kind and device
/// rebuilds within the window, this one included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spent {
    pub(crate) rebuilds: usize,
    pub(crate) devices: usize,
}

impl RebuildBudget {
    pub(crate) const MAX: usize = 3;
    pub(crate) const WINDOW: std::time::Duration = std::time::Duration::from_secs(30);
    /// Device rebuilds within the window that send the game to OpenGL ES.
    pub(crate) const DEVICE_LIMIT: usize = 2;

    /// One more rebuild at `now` (`device`: a new device, not just a new
    /// surface): how many there have been in the window, or `None` if that
    /// is one too many.
    pub(crate) fn spend(&mut self, now: Instant, device: bool) -> Option<Spent> {
        self.times.retain(|t| now.saturating_duration_since(*t) < Self::WINDOW);
        self.devices.retain(|t| now.saturating_duration_since(*t) < Self::WINDOW);
        if self.times.len() >= Self::MAX {
            return None;
        }
        self.times.push(now);
        if device {
            self.devices.push(now);
        }
        Some(Spent { rebuilds: self.times.len(), devices: self.devices.len() })
    }
}

/// Why a window's graphics could not be made.
#[derive(Debug)]
enum GfxError {
    /// An error, in words.
    Failed(String),
    /// The platform's surface creation panicked (wgpu-hal's
    /// `AndroidSurface failed`: the native window was already going away).
    /// Caught; the next `resumed` makes graphics for the new window.
    Torn,
}

impl From<String> for GfxError {
    fn from(e: String) -> GfxError {
        GfxError::Failed(e)
    }
}

impl std::fmt::Display for GfxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GfxError::Failed(e) => f.write_str(e),
            GfxError::Torn => f.write_str("the window was going away"),
        }
    }
}

/// Run a step that makes a surface for a window. wgpu-hal unwraps
/// `AndroidSurface` creation, which panics for a window Android is tearing
/// down: that panic alone is caught as [`GfxError::Torn`] and the hook writes
/// no report for it. Any other panic in the step (a driver, our own code) is
/// reported by the hook as caught, and comes back as [`GfxError::Failed`] so
/// the OpenGL ES retry and the "graphics couldn't start" exit still run.
fn catch_surface<T>(f: impl FnOnce() -> T) -> Result<T, GfxError> {
    crash::catch_expected(crash::Expected::Silent, f).map_err(|payload| {
        let msg = crash::payload_message(&*payload);
        if crash::is_teardown_panic(&msg) {
            log::warn!("graphics: making a surface panicked (the window is going away); waiting for the next resume");
            crash::note_event("surface creation panicked (window going away)", None);
            GfxError::Torn
        } else {
            log::error!("graphics: starting graphics panicked: {msg}");
            GfxError::Failed(format!("graphics start panicked: {msg}"))
        }
    })
}

/// What the graphics error count says after a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GpuHealth {
    Fine,
    /// The first error this run: worth a report, the game carries on.
    FirstError,
    /// New errors on every one of the last [`ErrorWatch::DEAD_FRAMES`]
    /// frames: nothing is being drawn.
    Dead,
}

/// Watches wgpu's error count (logged, not panicking) frame by frame.
#[derive(Default)]
pub(crate) struct ErrorWatch {
    seen: u32,
    streak: u32,
    reported: bool,
}

impl ErrorWatch {
    /// About 3 s at 30 fps, 1.5 s at 60.
    pub(crate) const DEAD_FRAMES: u32 = 90;

    /// `total`: the error count now (it only grows).
    pub(crate) fn frame(&mut self, total: u32) -> GpuHealth {
        let new = total > self.seen;
        self.seen = total;
        if !new {
            self.streak = 0;
            return GpuHealth::Fine;
        }
        self.streak += 1;
        if self.streak >= Self::DEAD_FRAMES {
            self.streak = 0;
            return GpuHealth::Dead;
        }
        if !self.reported {
            self.reported = true;
            return GpuHealth::FirstError;
        }
        GpuHealth::Fine
    }
}

/// Graphics can't go on: a report, a known end, the loop stops.
fn graphics_failed(el: &ActiveEventLoop, details: &str) {
    log::error!("graphics: {details}; ending the game");
    crash::record("The game closed: graphics kept failing", details);
    crash::note_ended("graphics failed");
    el.exit();
}

impl App {
    /// Dev knob `pilot=...`: scripted thumbs replace the bot for new matches.
    fn apply_pilot_knob(&mut self) {
        self.engine.opts.pilot = self.knobs.knobs.pilot;
        if self.knobs.knobs.pilot.is_some() {
            self.engine.opts.autoplay = false;
        }
    }

    pub fn new(engine: Engine) -> App {
        App {
            engine,
            device: None,
            gfx: None,
            last: None,
            fps: FpsMeter::default(),
            quit_after: None,
            started: Instant::now(),
            stages: Stages::default(),
            frame_end: None,
            knobs: KnobPoll::default(),
            pacer: Pacer::default(),
            last_kind: None,
            focused: true,
            last_scale: 1.0,
            rebuild: Rebuild::None,
            pending: None,
            torn: None,
            rebuilds: RebuildBudget::default(),
            gpu_watch: ErrorWatch::default(),
            gl_only: false,
            suspended_at: None,
        }
    }

    /// A window and graphics for it. A window found going away is handed back
    /// with the error, so the retry after the wait uses the same one.
    fn create_gfx(&mut self, el: &ActiveEventLoop) -> Result<Gfx, (GfxError, Option<Arc<Window>>)> {
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes().with_title("Twang Thang");
        #[cfg(not(target_os = "android"))]
        {
            let (w, h) = crate::platform::DESKTOP_SIZE;
            attrs = attrs.with_inner_size(winit::dpi::LogicalSize::new(w as f64, h as f64)).with_min_inner_size(winit::dpi::LogicalSize::new(320.0, 560.0));
        }
        let window = Arc::new(el.create_window(attrs).map_err(|e| (GfxError::Failed(e.to_string()), None))?);
        let kept = window.clone();
        match self.gfx_for(window.clone()) {
            // Vulkan (or whatever came first) would not start: once, try OpenGL ES
            // on the same window, as the runtime fallback does. If that fails too
            // the caller reports it and ends the game.
            Err(GfxError::Failed(e)) if !self.gl_only => {
                log::warn!("graphics: could not start ({e}); trying OpenGL ES");
                crash::note_event("graphics couldn't start; trying OpenGL ES", None);
                self.gl_only = true;
                self.gfx_for(window).map_err(|e2| (GfxError::Failed(format!("{e}; then with OpenGL ES: {e2}")), Some(kept)))
            }
            r => r.map_err(|e| (e, Some(kept))),
        }
    }

    /// The surface (and, if needed, the device) for `window`.
    fn gfx_for(&mut self, window: Arc<Window>) -> Result<Gfx, GfxError> {
        // Keep the device from before a pause if it can draw to the new surface
        // (and wasn't lost).
        let mut kept = None;
        if let Some(d) = self.device.take() {
            if d.gpu.is_lost() {
                log::warn!("graphics: the device was lost; opening a new one");
                self.device = Some(d);
            } else if self.gl_only && d.gpu.adapter.get_info().backend != wgpu::Backend::Gl {
                log::warn!("graphics: the device kept failing; opening an OpenGL ES one");
                self.device = Some(d);
            } else {
                // `d` stays ours through a panic here: the device is kept for the next try.
                let made = catch_surface(|| d.gpu.instance.create_surface(window.clone()));
                match made {
                    Err(e) => {
                        self.device = Some(d);
                        return Err(e);
                    }
                    Ok(Ok(surface)) if d.gpu.adapter.is_surface_supported(&surface) => kept = Some((d, surface)),
                    _ => {
                        log::warn!("graphics: the old device can't draw to the new window; opening a new one");
                        self.device = Some(d);
                    }
                }
            }
        }
        let (mut device, surface) = match kept {
            Some(k) => {
                log::info!("graphics: device kept, new surface");
                k
            }
            None => {
                let gl_only = self.gl_only;
                let (gpu, surface) = catch_surface(|| gpu::open_for_window(window.clone(), gl_only))??;
                let format = gpu::pick_surface_format(&surface.get_capabilities(&gpu.adapter).formats);
                let painter = match self.device.take() {
                    // A replacement device: hand it everything egui sent to the old one.
                    Some(mut old) => {
                        old.painter.rebuild(&gpu.device, &gpu.queue, format);
                        old.painter
                    }
                    None => EguiPainter::new(&gpu.device, format),
                };
                (Device { renderer: Renderer::new(&gpu.device, format), painter, gpu }, surface)
            }
        };
        let caps = surface.get_capabilities(&device.gpu.adapter);
        let format = gpu::pick_surface_format(&caps.formats);
        if format != device.painter.format() {
            // Same device, a surface in another format: pipelines are per format.
            device.renderer = Renderer::new(&device.gpu.device, format);
            device.painter.rebuild(&device.gpu.device, &device.gpu.queue, format);
        }
        let size = window.inner_size();
        self.knobs.poll(Instant::now());
        device.renderer.set_divisors(self.knobs.knobs.nebula_div, self.knobs.knobs.bloom_div, self.knobs.knobs.nebula_bands);
        self.engine.opts.autoplay |= self.knobs.knobs.autoplay;
        self.apply_pilot_knob();
        let present_mode = present_mode(&caps.present_modes, self.knobs.knobs.present);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        // A failed configure is only logged (our error handler), but the
        // surface is then left without an error sink and its next
        // `get_current_texture` error panics inside wgpu: fail here instead.
        let errors_before = crash::gpu_errors().0;
        surface.configure(&device.gpu.device, &config);
        let (errors, last) = crash::gpu_errors();
        if errors > errors_before {
            self.device = Some(device);
            return Err(GfxError::Failed(format!("the surface couldn't be configured: {last}")));
        }
        let egui_state = egui_winit::State::new(self.engine.egui.clone(), egui::ViewportId::ROOT, &window, None, None, None);
        log::info!("surface {:?} {}x{} {:?}", format, config.width, config.height, present_mode);
        self.device = Some(device);
        Ok(Gfx { window, surface, config, egui_state, display_hint: None })
    }

    fn redraw(&mut self, el: &ActiveEventLoop) {
        let (Some(g), Some(d)) = (self.gfx.as_mut(), self.device.as_mut()) else { return };
        // wgpu errors are logged, not panics: watch for them since the last frame.
        let (errors, last_error) = crash::gpu_errors();
        match self.gpu_watch.frame(errors) {
            GpuHealth::Fine => {}
            GpuHealth::FirstError => crash::record("Graphics error (the game kept running)", &format!("the first graphics error this run: {last_error}")),
            GpuHealth::Dead => {
                let details = format!("graphics errors on each of the last {} frames; the last: {last_error}", ErrorWatch::DEAD_FRAMES);
                if self.gl_only || d.gpu.adapter.get_info().backend == wgpu::Backend::Gl {
                    graphics_failed(el, &details);
                } else {
                    log::warn!("graphics: {details}; trying OpenGL ES");
                    crash::note_event("graphics kept failing; trying OpenGL ES", None);
                    self.gl_only = true;
                    self.rebuild = Rebuild::Device;
                }
                return;
            }
        }
        let now = Instant::now();
        self.pacer.frame_started(now);
        if let Some(end) = self.frame_end {
            self.stages.add(Stage::Gap, now.duration_since(end).as_secs_f32() * 1000.0);
        }
        if self.knobs.poll(now) {
            let k = &self.knobs.knobs;
            d.renderer.set_divisors(k.nebula_div, k.bloom_div, k.nebula_bands);
            self.engine.opts.autoplay = k.autoplay;
            self.engine.opts.pilot = k.pilot;
            if k.pilot.is_some() {
                self.engine.opts.autoplay = false;
            }
            let mode = present_mode(&g.surface.get_capabilities(&d.gpu.adapter).present_modes, k.present);
            if mode != g.config.present_mode {
                g.config.present_mode = mode;
                g.surface.configure(&d.gpu.device, &g.config);
                log::info!("[dev] present mode {mode:?}");
            }
        }
        let dt = self.last.map(|t| now.duration_since(t).as_secs_f32()).unwrap_or(1.0 / 60.0).min(0.1);
        self.last = Some(now);
        let scale = g.window.scale_factor() as f32;
        let size = g.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        let screen = Vec2::new(size.width as f32 / scale, size.height as f32 / scale);
        #[cfg(target_os = "android")]
        {
            self.engine.insets = crate::platform::android::insets(scale);
            self.engine.keyboard = crate::platform::android::keyboard_height(scale, self.engine.keyboard_lift.field_focused());
        }
        let raw = g.egui_state.take_egui_input(&g.window);
        let mut out = self.engine.frame(dt, screen, scale, raw);
        // A new screen draws at full rate for a moment (its transition);
        // the display is asked for 60 Hz in a match and 30 Hz elsewhere.
        let kind = self.engine.kind();
        if self.last_kind != Some(kind) {
            self.last_kind = Some(kind);
            self.pacer.boost(now);
            crash::note_screen(&format!("{kind:?}"));
        }
        let hint = Pacer::display_hint(matches!(kind, ScreenKind::Game | ScreenKind::Drill | ScreenKind::ArcadeRun));
        if g.display_hint != Some(hint) {
            g.display_hint = Some(hint);
            let set = pacing::set_display_rate(&g.window, hint);
            log::info!("display rate hint {hint} fps: {}", if set { "set" } else { "unavailable" });
        }
        let et = self.engine.timing;
        self.stages.add(Stage::Online, et.online);
        self.stages.add(Stage::Update, et.update);
        self.stages.add(Stage::Draw, et.draw);
        self.stages.add(Stage::Ui, et.ui);
        let platform = std::mem::take(&mut out.egui.platform_output);
        g.egui_state.handle_platform_output(&g.window, platform);
        if out.quit {
            el.exit();
            return;
        }
        if d.gpu.is_lost() {
            // egui sends a texture change once: keep it for the next device.
            d.painter.keep_textures(&d.gpu.device, &d.gpu.queue, &out.egui.textures_delta, false);
            self.rebuild = Rebuild::Device;
            return;
        }
        let t_acq = Instant::now();
        let frame = match g.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => {
                // No frame to draw, but egui's texture changes still count.
                d.painter.keep_textures(&d.gpu.device, &d.gpu.queue, &out.egui.textures_delta, true);
                match other {
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        // The window changed under the swapchain: its size now.
                        let size = g.window.inner_size();
                        g.config.width = size.width.max(1);
                        g.config.height = size.height.max(1);
                        g.surface.configure(&d.gpu.device, &g.config);
                    }
                    wgpu::CurrentSurfaceTexture::Lost => {
                        log::warn!("graphics: surface lost; making a new one");
                        self.rebuild = Rebuild::Surface;
                    }
                    other => log::debug!("skipping frame: {other:?}"),
                }
                return;
            }
        };
        self.stages.add(Stage::Acquire, perf::ms_since(t_acq));
        let t = Instant::now();
        let view = frame.texture.create_view(&Default::default());
        let px = (g.config.width, g.config.height);
        let mut enc = d.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        d.renderer.render(&d.gpu.device, &d.gpu.queue, &mut enc, &view, px, screen, scale, &self.engine.canvas, &out.params);
        self.stages.add(Stage::Encode, perf::ms_since(t));
        let t = Instant::now();
        let egui_shapes = out.egui.shapes.len();
        d.painter.paint(&self.engine.egui, &d.gpu.device, &d.gpu.queue, &mut enc, &view, px, scale, out.egui);
        self.stages.add(Stage::Egui, perf::ms_since(t));
        let t = Instant::now();
        d.gpu.queue.submit(std::iter::once(enc.finish()));
        self.stages.add(Stage::Submit, perf::ms_since(t));
        let t = Instant::now();
        frame.present();
        self.stages.add(Stage::Present, perf::ms_since(t));
        let items = &self.engine.canvas.items;
        self.stages.frame_done(items.len(), perf::shape_mpx(items, scale), egui_shapes);
        self.stages.add(Stage::Frame, perf::ms_since(now));
        self.frame_end = Some(Instant::now());
        if self.fps.tick() {
            log::info!("{}", self.stages.take_line());
        }
        if self.quit_after.is_some_and(|q| self.started.elapsed().as_secs_f32() >= q) {
            el.exit();
        }
    }
}

impl App {
    /// Fix what [`App::redraw`] found broken: a new surface for a lost one,
    /// or a new device (and surface) for a lost device. The old surface goes
    /// first (Android allows one per window: a second one fails, and wgpu-hal
    /// panics on that), the new one a moment later. Too many rebuilds, or a
    /// failed one, end the game with a report rather than loop or sit there
    /// drawing nothing. Returns true while a rebuild waits (nothing to draw).
    fn rebuild_graphics(&mut self, el: &ActiveEventLoop) -> bool {
        // The window was going away at the last try: `suspended` clears this.
        // If it never comes, try once more, and fail with a report after that.
        if let Some(t) = &self.torn {
            if Instant::now() < t.due {
                el.set_control_flow(ControlFlow::WaitUntil(t.due));
                return true;
            }
            if let Some(t) = self.torn.take() {
                log::warn!("graphics: no suspend after the window was found going away; trying the rebuild again");
                self.pending = Some(PendingRebuild { window: t.window, what: t.what, due: Instant::now(), retried: true });
            }
        }
        let what = std::mem::take(&mut self.rebuild);
        if what != Rebuild::None {
            if let Some(g) = self.gfx.take() {
                // Dropped here: the swapchain and surface, before any new one.
                let window = g.window.clone();
                drop(g);
                crash::note_event(&format!("graphics rebuild ({what:?})"), None);
                let Some(spent) = self.rebuilds.spend(Instant::now(), what == Rebuild::Device) else {
                    graphics_failed(el, &format!("{} graphics rebuilds within {} s (the last: {what:?})", RebuildBudget::MAX + 1, RebuildBudget::WINDOW.as_secs()));
                    return true;
                };
                // A device lost again soon after a new one: try OpenGL ES. Only
                // device rebuilds count; a lost surface says nothing of the GPU.
                if what == Rebuild::Device && spent.devices >= RebuildBudget::DEVICE_LIMIT && !self.gl_only {
                    log::warn!("graphics: the device was lost {} times lately; trying OpenGL ES", spent.devices);
                    self.gl_only = true;
                }
                self.pending = Some(PendingRebuild { window, what, due: Instant::now() + REBUILD_DELAY, retried: false });
            }
        }
        let Some(p) = &self.pending else { return false };
        // Only with focus: a window being taken away will be suspended (which
        // drops this) and resumed with a new one.
        if Instant::now() < p.due || !self.focused {
            el.set_control_flow(if self.focused { ControlFlow::WaitUntil(p.due) } else { ControlFlow::Wait });
            return true;
        }
        let Some(p) = self.pending.take() else { return false };
        match self.gfx_for(p.window.clone()) {
            Ok(g) => {
                log::info!("graphics: rebuilt ({:?})", p.what);
                g.window.request_redraw();
                self.last_scale = g.window.scale_factor() as f32;
                self.gfx = Some(g);
                false
            }
            Err(GfxError::Torn) => match torn_wait(p.retried) {
                None => {
                    graphics_failed(el, &format!("graphics rebuild ({:?}) found the window going away twice, with no suspend between", p.what));
                    true
                }
                Some(wait) => {
                    // The window is going away: `suspended` and `resumed` should
                    // follow, and `resumed` makes graphics for the window that is
                    // left. Wait for that, but not for ever.
                    log::warn!("graphics: rebuild ({:?}) found the window going away; waiting for the next resume", p.what);
                    let due = Instant::now() + wait;
                    el.set_control_flow(ControlFlow::WaitUntil(due));
                    self.torn = Some(TornWait { window: p.window, what: p.what, due });
                    true
                }
            },
            Err(GfxError::Failed(e)) => {
                graphics_failed(el, &format!("graphics rebuild ({:?}) failed: {e}", p.what));
                true
            }
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        // Back in the foreground (Android): refresh stale contacts, re-mint a
        // stale attestation.
        crash::note_event("resumed", Some("running"));
        self.suspended_at = None;
        // No finger survives a trip to the background: a lift that happened
        // away from the game must not leave a thumb behind.
        self.engine.thumbs.clear_because("resume");
        // A fresh window comes below; a rebuild for the old one is moot.
        self.pending = None;
        self.torn = None;
        self.engine.on_resume();
        #[cfg(target_os = "android")]
        {
            // Immersive mode, insets, a link we were brought forward with; sound and frames back on.
            crate::platform::android::on_resume();
            self.engine.audio.set_volumes(self.engine.profile.music_volume, self.engine.profile.effects_volume);
            el.set_control_flow(ControlFlow::Poll);
        }
        self.fps.restart();
        if self.gfx.is_some() {
            return;
        }
        match self.create_gfx(el) {
            Ok(g) => {
                g.window.request_redraw();
                self.last_scale = g.window.scale_factor() as f32;
                self.gfx = Some(g);
            }
            // The window was already going away: `suspended` and a new `resumed`
            // should follow. Wait for them, but not for ever: after TORN_WAIT the
            // rebuild path tries this window once more, then reports.
            Err((GfxError::Torn, Some(window))) => {
                log::warn!("graphics: the window was going away at resume; waiting for the next one");
                let due = Instant::now() + torn_wait(false).unwrap_or(TORN_WAIT);
                el.set_control_flow(ControlFlow::WaitUntil(due));
                self.torn = Some(TornWait { window, what: Rebuild::Surface, due });
            }
            Err((e, _)) => {
                log::error!("could not start graphics: {e}");
                eprintln!("Twang Thang could not start graphics: {e}");
                crash::record("The game closed: graphics couldn't start", &format!("could not start graphics: {e}"));
                crash::note_ended("graphics couldn't start");
                el.exit();
            }
        }
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        crash::note_event("exiting", None);
        self.engine.on_exit();
    }

    fn suspended(&mut self, _el: &ActiveEventLoop) {
        // Android destroys the native window: drop the surface (it must go
        // before the window does) but keep the device and its textures.
        crash::note_event("suspended", Some("background"));
        self.suspended_at = Some(Instant::now());
        self.gfx = None;
        self.pending = None;
        self.torn = None;
        self.rebuild = Rebuild::None;
        self.engine.thumbs.clear_because("suspend");
        self.engine.on_background();
        self.engine.audio.set_hum(None);
        #[cfg(target_os = "android")]
        {
            // Backgrounded: silence, and sleep instead of spinning the poll loop.
            self.engine.audio.set_volumes(0.0, 0.0);
            _el.set_control_flow(ControlFlow::Wait);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // Input focus is what lets Android hand over the clipboard.
        if matches!(event, WindowEvent::Focused(true)) {
            self.engine.on_focus_gained();
        }
        match event {
            WindowEvent::Focused(f) => {
                // Without focus (recents, the shade, a dialog) a kill is
                // routine: swiping the game away from recents is how people
                // close apps. Only a close while focused is "unexpected".
                crash::note_event(if f { "focus gained" } else { "focus lost" }, Some(if f { "running" } else { "paused" }));
                self.focused = f;
                self.fps.restart();
                self.pacer.boost(Instant::now());
            }
            // Input draws the next frame at once, then full rate for a moment.
            WindowEvent::Touch(_)
            | WindowEvent::CursorMoved { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::KeyboardInput { .. } => self.pacer.boost(Instant::now()),
            _ => {}
        }
        // Touches and focus reach the thumbs even while graphics are being rebuilt
        // (gfx is None from the rebuild until it is back, focused, for at least
        // REBUILD_DELAY): a lift dropped there left a thumb where no finger is.
        if let Some(g) = &self.gfx {
            self.last_scale = g.window.scale_factor() as f32;
            let size = g.window.inner_size();
            self.engine.thumbs.set_screen(Vec2::new(size.width as f32 / self.last_scale, size.height as f32 / self.last_scale));
        }
        match &event {
            WindowEvent::Touch(t) => {
                let phase = match t.phase {
                    winit::event::TouchPhase::Started => TouchPhase::Started,
                    winit::event::TouchPhase::Moved => TouchPhase::Moved,
                    winit::event::TouchPhase::Ended => TouchPhase::Ended,
                    winit::event::TouchPhase::Cancelled => TouchPhase::Cancelled,
                };
                if self.gfx.is_none() && phase != TouchPhase::Moved {
                    log::info!("touch: {phase:?} {} with graphics down", t.id);
                    self.engine.thumbs.note(format!("graphics down: {phase:?} #{}", t.id));
                }
                let scale = self.last_scale;
                let pos = Vec2::new(t.location.x as f32 / scale, t.location.y as f32 / scale);
                if phase == TouchPhase::Started {
                    // Device check for a palm: where each contact pressed, and how hard.
                    log::info!("touch: press {} at {pos:?} force {:?}", t.id, t.force.map(|f| f.normalized()));
                }
                self.engine.thumbs.touch_with_force(t.id, phase, pos, t.force.map(|f| f.normalized() as f32));
            }
            WindowEvent::Focused(false) => self.engine.thumbs.clear_because("focus lost"),
            _ => {}
        }
        let (Some(g), Some(d)) = (self.gfx.as_mut(), self.device.as_ref()) else { return };
        let _ = g.egui_state.on_window_event(&g.window, &event);
        let scale = g.window.scale_factor() as f32;
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(size) => {
                g.config.width = size.width.max(1);
                g.config.height = size.height.max(1);
                g.surface.configure(&d.gpu.device, &g.config);
                // A fold, split-screen or display-size change moves the cutout without a resume.
                #[cfg(target_os = "android")]
                crate::platform::android::invalidate_insets();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.engine.thumbs.cursor_moved(Vec2::new(position.x as f32 / scale, position.y as f32 / scale));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                match button {
                    MouseButton::Left => self.engine.thumbs.mouse_button(true, pressed),
                    MouseButton::Right => self.engine.thumbs.mouse_button(false, pressed),
                    _ => {}
                }
            }
            // Android's Back key arrives as BrowserBack; Esc is Back on desktop.
            WindowEvent::KeyboardInput { event: KeyEvent { logical_key: Key::Named(NamedKey::BrowserBack | NamedKey::Escape), state: ElementState::Pressed, repeat: false, .. }, .. } => {
                self.engine.request_back();
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        // winit drops Android's onDestroy, and android-activity's onDestroy
        // blocks the Java UI thread until `android_main` returns: end the
        // loop as soon as the activity is destroyed (checked every iteration,
        // before the early returns: by then there is no window and no focus).
        #[cfg(target_os = "android")]
        if crate::platform::android::activity_destroyed() {
            let why = crate::platform::android::activity_end_reason();
            log::info!("lifecycle: activity destroyed ({why}); ending the game loop");
            // A recreation for a configuration change, or a close right after
            // (or without) a stop, is worth a report; Android trimming a game
            // that has sat in the background for a while is routine.
            let soon = self.suspended_at.is_none_or(|t| t.elapsed() < std::time::Duration::from_secs(10));
            if why.contains("changing configuration=true") || (soon && !why.contains("finishing=true")) {
                crash::record("The game closed: Android closed its screen", &format!("lifecycle: activity destroyed ({why}); the game loop ended with it"));
            }
            crash::note_ended("activity destroyed");
            el.exit();
            return;
        }
        if self.rebuild_graphics(el) {
            return;
        }
        let Some(g) = &self.gfx else { return };
        // Android: without focus the activity is paused (or covered); draw
        // nothing and sleep until an event, as when backgrounded.
        if cfg!(target_os = "android") && !self.focused {
            el.set_control_flow(ControlFlow::Wait);
            return;
        }
        match self.pacer.next(Instant::now(), matches!(self.last_kind, Some(ScreenKind::Game | ScreenKind::Drill | ScreenKind::ArcadeRun))) {
            None => {
                el.set_control_flow(ControlFlow::Poll);
                g.window.request_redraw();
            }
            Some(due) => el.set_control_flow(ControlFlow::WaitUntil(due)),
        }
    }
}

/// Fifo (vsync) unless a dev knob asks for another mode the surface has.
/// `TWANG_NO_VSYNC=1` (desktop) still means Immediate.
fn present_mode(modes: &[wgpu::PresentMode], want: Present) -> wgpu::PresentMode {
    let want = match want {
        _ if std::env::var_os("TWANG_NO_VSYNC").is_some() => wgpu::PresentMode::Immediate,
        Present::Fifo => wgpu::PresentMode::Fifo,
        Present::Mailbox => wgpu::PresentMode::Mailbox,
        Present::Immediate => wgpu::PresentMode::Immediate,
    };
    if modes.contains(&want) {
        want
    } else {
        // Fifo is the one mode every surface must offer.
        wgpu::PresentMode::Fifo
    }
}

/// Run the event loop until the window closes.
pub fn run(event_loop: EventLoop<()>, mut app: App) -> Result<App, String> {
    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    Ok(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn graphics_rebuilds_are_capped_within_the_window() {
        let t0 = Instant::now();
        let mut b = RebuildBudget::default();
        let n = |s: Option<Spent>| s.map(|s| s.rebuilds);
        assert_eq!(n(b.spend(t0, false)), Some(1));
        assert_eq!(n(b.spend(t0 + Duration::from_secs(1), false)), Some(2));
        assert_eq!(n(b.spend(t0 + Duration::from_secs(2), false)), Some(3));
        assert_eq!(b.spend(t0 + Duration::from_secs(3), false), None, "a fourth within 30 s ends the game");
        // Once the first has aged out of the window, one more is allowed.
        assert_eq!(n(b.spend(t0 + RebuildBudget::WINDOW + Duration::from_millis(1), false)), Some(3));
    }

    /// A lost surface and then a lost device within 30 s must not put the
    /// process on OpenGL ES for good: only device rebuilds count.
    #[test]
    fn only_device_rebuilds_count_toward_the_opengl_fallback() {
        let t0 = Instant::now();
        let s = |b: &mut RebuildBudget, secs: u64, device: bool| b.spend(t0 + Duration::from_secs(secs), device).unwrap();
        let mut b = RebuildBudget::default();
        assert_eq!(s(&mut b, 0, false).devices, 0);
        let one_device = s(&mut b, 1, true);
        assert_eq!(one_device, Spent { rebuilds: 2, devices: 1 });
        assert!(one_device.devices < RebuildBudget::DEVICE_LIMIT, "a surface then a device is not a failing GPU");
        // A second device rebuild within the window is.
        let mut c = RebuildBudget::default();
        s(&mut c, 0, true);
        assert!(s(&mut c, 5, true).devices >= RebuildBudget::DEVICE_LIMIT);
        // Device losses spread wider than the window never add up.
        let mut d = RebuildBudget::default();
        s(&mut d, 0, true);
        assert_eq!(s(&mut d, 31, true).devices, 1);
    }

    /// wgpu-hal's panic for a window being torn down is caught and tells the
    /// hook not to write a report.
    #[test]
    fn a_panic_making_a_surface_is_caught_and_reported_as_torn() {
        assert!(matches!(catch_surface(|| -> u8 { panic!("AndroidSurface failed") }), Err(GfxError::Torn)));
        // Any other panic is not the teardown one: it becomes an ordinary
        // failure (the OpenGL ES retry, the "couldn't start" report).
        match catch_surface(|| -> u8 { panic!("request_device exploded") }) {
            Err(GfxError::Failed(m)) => assert!(m.contains("request_device exploded"), "{m}"),
            other => panic!("not a plain failure: {other:?}"),
        }
        assert!(matches!(catch_surface(|| 7), Ok(7)));
        assert_eq!(crash::expected_panic(), crash::Expected::No, "the scope is over");
    }

    /// The same rule at resume as in a rebuild: the first sight of a window
    /// going away waits (2 s), the retry's sight of it reports.
    #[test]
    fn a_window_going_away_waits_once_then_is_reported() {
        assert_eq!(torn_wait(false), Some(TORN_WAIT));
        assert_eq!(TORN_WAIT, Duration::from_secs(2));
        assert_eq!(torn_wait(true), None);
    }

    #[test]
    fn the_first_graphics_error_is_reported_and_a_run_of_them_means_nothing_draws() {
        let mut w = ErrorWatch::default();
        assert_eq!(w.frame(0), GpuHealth::Fine);
        assert_eq!(w.frame(1), GpuHealth::FirstError);
        assert_eq!(w.frame(2), GpuHealth::Fine, "reported once");
        assert_eq!(w.frame(2), GpuHealth::Fine, "a clean frame ends the run");
        let mut n = 2;
        for _ in 1..ErrorWatch::DEAD_FRAMES {
            n += 1;
            assert_eq!(w.frame(n), GpuHealth::Fine);
        }
        assert_eq!(w.frame(n + 1), GpuHealth::Dead);
        assert_eq!(w.frame(n + 2), GpuHealth::Fine, "the run starts over");
    }
}
