//! wgpu device setup for a window surface or for headless (offscreen) use.
//!
//! wgpu's default answer to any validation or out-of-memory error is a panic
//! (and a panic on Android's game thread closes the game). A device here logs
//! such errors instead, keeps the last one for the crash report, and flags a
//! lost device so the app opens a new one.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// The GPU handles shared by the renderer and egui.
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Set by wgpu's device-lost callback.
    lost: Arc<AtomicBool>,
}

/// A fresh wgpu instance with every native backend this build has.
pub fn instance() -> wgpu::Instance {
    instance_with(wgpu::Backends::all())
}

/// A wgpu instance limited to `backends`.
pub fn instance_with(backends: wgpu::Backends) -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor { backends, ..wgpu::InstanceDescriptor::new_without_display_handle() })
}

/// Try Vulkan first on Android and all backends elsewhere, then OpenGL ES
/// alone if opening fails. `gl_only` goes straight to OpenGL ES.
pub fn open_for_window(window: Arc<winit::window::Window>, gl_only: bool) -> Result<(Gpu, wgpu::Surface<'static>), String> {
    let first = (|| {
        if gl_only {
            return Err("the last device kept failing".to_string());
        }
        // A Vulkan surface can hold the Android window even when GLES is
        // selected. Give each backend its own attempt at the window.
        let instance = if cfg!(target_os = "android") { instance_with(wgpu::Backends::PRIMARY) } else { instance() };
        let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
        let gpu = pollster::block_on(Gpu::new(instance, Some(&surface)))?;
        Ok::<_, String>((gpu, surface))
    })();
    match first {
        Ok(v) => Ok(v),
        Err(e) => {
            log::warn!("graphics: {e}; trying OpenGL ES");
            let instance = instance_with(wgpu::Backends::GL);
            let surface = instance.create_surface(window).map_err(|e2| format!("{e}; OpenGL ES: {e2}"))?;
            let gpu = pollster::block_on(Gpu::new(instance, Some(&surface))).map_err(|e2| format!("{e}; OpenGL ES: {e2}"))?;
            Ok((gpu, surface))
        }
    }
}

impl Gpu {
    /// Pick an adapter (compatible with `surface` if given) and open a device.
    /// Requests downlevel limits raised to the adapter's resolution, as
    /// Axe'n'Stax does, so GLES-class phones still get a device.
    pub async fn new(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> Result<Gpu, String> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: surface,
                force_fallback_adapter: false,
            })
            .await
            .map_err(|e| format!("no compatible graphics adapter: {e}"))?;
        let info = adapter.get_info();
        log::info!("GPU adapter: {} ({:?})", info.name, info.backend);
        crate::platform::crash::note_gpu(&format!("{} ({:?}; driver {} {})", info.name, info.backend, info.driver, info.driver_info));
        // GLES 3.0 can report zero compute and storage limits. The scene
        // and egui use render passes with uniforms and sampled textures.
        let limits = if info.backend == wgpu::Backend::Gl {
            wgpu::Limits::downlevel_webgl2_defaults()
        } else {
            wgpu::Limits::downlevel_defaults()
        };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("twang_device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits.using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("could not open the graphics device: {e}"))?;
        let lost = Arc::new(AtomicBool::new(false));
        install_error_handlers(&device, &lost);
        Ok(Gpu { instance, adapter, device, queue, lost })
    }

    /// wgpu reported the device lost: open a new one.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Headless device (screenshots, tests on a GPU box).
    pub fn headless() -> Result<Gpu, String> {
        pollster::block_on(Gpu::new(instance(), None))
    }
}

/// Log wgpu errors (and keep the last for the crash report) instead of
/// wgpu's default panic; flag a lost device.
fn install_error_handlers(device: &wgpu::Device, lost: &Arc<AtomicBool>) {
    let count = Arc::new(AtomicU32::new(0));
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        let n = count.fetch_add(1, Ordering::Relaxed);
        let text = e.to_string();
        // The first few in full, then now and then: one per frame would flood logcat.
        if n < 10 || n.is_multiple_of(500) {
            log::error!("wgpu error #{}: {text}", n + 1);
        }
        crate::platform::crash::note_gpu_error(&text);
    }));
    let flag = lost.clone();
    device.set_device_lost_callback(move |reason, msg| {
        log::error!("wgpu: device lost ({reason:?}): {msg}");
        crate::platform::crash::note_gpu_error(&format!("device lost ({reason:?}): {msg}"));
        flag.store(true, Ordering::Relaxed);
    });
}

/// Choose the surface's format: prefer an sRGB one (the composite writes linear).
pub fn pick_surface_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    formats.iter().copied().find(|f| f.is_srgb()).or_else(|| formats.first().copied()).unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
}
