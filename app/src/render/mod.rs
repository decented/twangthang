//! The "neon space" 2D renderer.
//!
//! Per frame: nebula background + instanced SDF shapes into an `Rgba16Float`
//! HDR target, a three-level bloom chain starting at half resolution, then a
//! tonemapped composite into the output (swapchain or offscreen texture).
//! egui is painted afterwards, on top, so text never goes through bloom.

pub mod canvas;
pub mod capture;
pub mod color;
pub mod gpu;
pub mod pacing;
pub mod particles;
pub mod perf;
pub mod starfield;

pub use canvas::{Canvas, Instance, Kind};
pub use color::Rgba;
pub use gpu::Gpu;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

/// Format of the HDR scene and bloom targets.
pub const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const BLOOM_LEVELS: usize = 3;

/// Per-frame look parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameParams {
    /// Seconds (drives nebula drift and dither).
    pub time: f32,
    /// Nebula brightness multiplier (1 = normal).
    pub nebula: f32,
    /// Bloom strength.
    pub bloom: f32,
    pub exposure: f32,
    /// Additive full-screen flash: linear rgb + strength.
    pub flash: [f32; 4],
    pub vignette: f32,
}

impl Default for FrameParams {
    fn default() -> Self {
        FrameParams { time: 0.0, nebula: 1.0, bloom: 0.9, exposure: 1.0, flash: [0.0; 4], vignette: 0.6 }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    screen: [f32; 2],
    ppp: f32,
    time: f32,
    nebula: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PostU {
    texel: [f32; 2],
    dir: [f32; 2],
    params: [f32; 4],
    flash: [f32; 4],
}

struct Tex {
    view: wgpu::TextureView,
}

fn make_tex(device: &wgpu::Device, label: &str, w: u32, h: u32) -> Tex {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w.max(1), height: h.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    Tex { view: tex.create_view(&Default::default()) }
}

struct Level {
    a: Tex,
    b: Tex,
    /// Source → a (prefilter for level 0, downsample otherwise).
    bg_in: wgpu::BindGroup,
    /// a → b (horizontal blur).
    bg_h: wgpu::BindGroup,
    /// b → a (vertical blur).
    bg_v: wgpu::BindGroup,
}

/// What the targets were built for: output size and the two divisors.
type TargetKey = ((u32, u32), u32, u32);

struct Targets {
    key: TargetKey,
    hdr: Tex,
    /// The nebula at reduced resolution, its blit bind group and the blit's
    /// uniform buffer (divisor >= 2).
    neb: Option<(Tex, wgpu::BindGroup, wgpu::Buffer)>,
    levels: Vec<Level>,
    comp0: wgpu::BindGroup,
    comp1: wgpu::BindGroup,
    comp_buf: wgpu::Buffer,
}

/// The renderer. One per output format.
pub struct Renderer {
    out_format: wgpu::TextureFormat,
    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    bg_pipe: wgpu::RenderPipeline,
    shape_pipe: wgpu::RenderPipeline,
    inst_buf: wgpu::Buffer,
    inst_cap: usize,
    post_bgl: wgpu::BindGroupLayout,
    comp_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    prefilter_pipe: wgpu::RenderPipeline,
    down_pipe: wgpu::RenderPipeline,
    blur_pipe: wgpu::RenderPipeline,
    comp_pipe: wgpu::RenderPipeline,
    /// Copies the reduced-resolution nebula into the HDR target (bilinear).
    blit_pipe: wgpu::RenderPipeline,
    /// Nebula resolution divisor (0 = flat base colour, 1 = full resolution).
    nebula_div: u32,
    /// Bloom chain base divisor (0 = no bloom, 2 = starts at half resolution).
    bloom_div: u32,
    /// The reduced-resolution nebula is refreshed one horizontal band per
    /// frame, round robin (1 = all of it every frame).
    nebula_bands: u32,
    /// Next band to refresh; `None` = refresh all of it (new targets).
    nebula_next: Option<u32>,
    targets: Option<Targets>,
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fs: &str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(if fs == "fs_bg" { "vs_bg" } else { "vs_full" }),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

impl Renderer {
    pub fn new(device: &wgpu::Device, out_format: wgpu::TextureFormat) -> Renderer {
        let shapes = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shapes.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shapes.wgsl").into()),
        });
        let post = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("post.wgsl").into()),
        });

        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals_bg"),
            layout: &globals_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: globals_buf.as_entire_binding() }],
        });
        let scene_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene_layout"),
            bind_group_layouts: &[Some(&globals_bgl)],
            immediate_size: 0,
        });
        let bg_pipe = fullscreen_pipeline(device, "nebula", &scene_layout, &shapes, "fs_bg", HDR_FORMAT, None);

        let attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4, 3 => Float32x4, 4 => Uint32, 5 => Float32x3];
        let shape_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shapes"),
            layout: Some(&scene_layout),
            vertex: wgpu::VertexState {
                module: &shapes,
                entry_point: Some("vs_shape"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shapes,
                entry_point: Some("fs_shape"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: HDR_FORMAT,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let inst_cap = 4096;
        let inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (inst_cap * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_bgl"),
            entries: &[
                tex_entry(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let comp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("comp_bgl"),
            entries: &[tex_entry(0), tex_entry(1), tex_entry(2)],
        });
        let post_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post_layout"),
            bind_group_layouts: &[Some(&post_bgl)],
            immediate_size: 0,
        });
        let comp_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("comp_layout"),
            bind_group_layouts: &[Some(&post_bgl), Some(&comp_bgl)],
            immediate_size: 0,
        });
        let prefilter_pipe = fullscreen_pipeline(device, "prefilter", &post_layout, &post, "fs_prefilter", HDR_FORMAT, None);
        let down_pipe = fullscreen_pipeline(device, "down", &post_layout, &post, "fs_down", HDR_FORMAT, None);
        let blur_pipe = fullscreen_pipeline(device, "blur", &post_layout, &post, "fs_blur", HDR_FORMAT, None);
        let comp_pipe = fullscreen_pipeline(device, "composite", &comp_layout, &post, "fs_composite", out_format, None);
        let blit_pipe = fullscreen_pipeline(device, "nebula_blit", &post_layout, &post, "fs_blit", HDR_FORMAT, None);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear_clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Renderer {
            out_format,
            globals_buf,
            globals_bg,
            bg_pipe,
            shape_pipe,
            inst_buf,
            inst_cap,
            post_bgl,
            comp_bgl,
            sampler,
            prefilter_pipe,
            down_pipe,
            blur_pipe,
            comp_pipe,
            blit_pipe,
            nebula_div: perf::DEFAULT_NEBULA_DIV,
            bloom_div: perf::DEFAULT_BLOOM_DIV,
            nebula_bands: perf::DEFAULT_NEBULA_BANDS,
            nebula_next: None,
            targets: None,
        }
    }

    pub fn out_format(&self) -> wgpu::TextureFormat {
        self.out_format
    }

    /// Nebula and bloom resolution divisors (see [`perf::Knobs`]); the
    /// targets are rebuilt on the next frame if they changed.
    pub fn set_divisors(&mut self, nebula_div: u32, bloom_div: u32, nebula_bands: u32) {
        self.nebula_div = nebula_div.min(8);
        self.bloom_div = if bloom_div == 1 { 2 } else { bloom_div.min(8) };
        self.nebula_bands = nebula_bands.clamp(1, 16);
        self.nebula_next = None;
    }

    fn post_bg(&self, device: &wgpu::Device, src: &Tex, u: PostU) -> wgpu::BindGroup {
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("post_u"),
            contents: bytemuck::bytes_of(&u),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post_bg"),
            layout: &self.post_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: buf.as_entire_binding() },
            ],
        })
    }

    fn build_targets(&self, device: &wgpu::Device, w: u32, h: u32) -> Targets {
        let hdr = make_tex(device, "hdr", w, h);
        let neb = (self.nebula_div >= 2).then(|| {
            let d = self.nebula_div;
            let tex = make_tex(device, "nebula", w.div_ceil(d), h.div_ceil(d));
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("nebula_u"),
                size: std::mem::size_of::<PostU>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("nebula_bg"),
                layout: &self.post_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&tex.view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: buf.as_entire_binding() },
                ],
            });
            (tex, bg, buf)
        });
        // Level i is 1/(base * 2^i) of the output. With no bloom the levels
        // still exist (the composite binds them) but are never drawn.
        let base_shift = match self.bloom_div {
            0 | 2 => 1,
            d => d.trailing_zeros(),
        };
        let mut levels: Vec<Level> = Vec::with_capacity(BLOOM_LEVELS);
        let mut src_size = (w.max(1), h.max(1));
        for i in 0..BLOOM_LEVELS {
            let shift = base_shift + i as u32;
            let lw = (w >> shift).max(1);
            let lh = (h >> shift).max(1);
            let a = make_tex(device, "bloom_a", lw, lh);
            let b = make_tex(device, "bloom_b", lw, lh);
            // The first downsample spans the whole reduction (2 texels of the
            // source per output texel at half resolution, 4 at quarter...).
            let spread = if i == 0 { (1u32 << (base_shift - 1)) as f32 } else { 1.0 };
            let src_texel = [spread / src_size.0 as f32, spread / src_size.1 as f32];
            let src = if i == 0 { &hdr } else { &levels[i - 1].a };
            let bg_in = self.post_bg(
                device,
                src,
                PostU { texel: src_texel, dir: [0.0; 2], params: [1.1, 0.6, 0.0, 0.0], flash: [0.0; 4] },
            );
            let texel = [1.0 / lw as f32, 1.0 / lh as f32];
            let bg_h = self.post_bg(device, &a, PostU { texel, dir: [1.0, 0.0], params: [0.0; 4], flash: [0.0; 4] });
            let bg_v = self.post_bg(device, &b, PostU { texel, dir: [0.0, 1.0], params: [0.0; 4], flash: [0.0; 4] });
            levels.push(Level { a, b, bg_in, bg_h, bg_v });
            src_size = (lw, lh);
        }
        let comp_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("comp_u"),
            size: std::mem::size_of::<PostU>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let comp0 = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("comp0"),
            layout: &self.post_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&hdr.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: comp_buf.as_entire_binding() },
            ],
        });
        let comp1 = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("comp1"),
            layout: &self.comp_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&levels[0].a.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&levels[1].a.view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&levels[2].a.view) },
            ],
        });
        Targets { key: ((w, h), self.nebula_div, self.bloom_div), hdr, neb, levels, comp0, comp1, comp_buf }
    }

    /// Record the whole scene into `out` (physical size `size_px`).
    /// `screen` is the logical size in points; `ppp` pixels per point.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        out: &wgpu::TextureView,
        size_px: (u32, u32),
        screen: twang_core::Vec2,
        ppp: f32,
        canvas: &Canvas,
        fp: &FrameParams,
    ) {
        if self.targets.as_ref().map(|t| t.key) != Some((size_px, self.nebula_div, self.bloom_div)) {
            self.targets = Some(self.build_targets(device, size_px.0, size_px.1));
            self.nebula_next = None;
        }
        // Which rows of the reduced-resolution nebula to redraw this frame:
        // all of them after a rebuild, otherwise the next band.
        let bands = self.nebula_bands.max(1);
        let band = self.nebula_next;
        self.nebula_next = Some(band.map_or(0, |b| (b + 1) % bands));
        let banded = self.targets.as_ref().is_some_and(|t| t.neb.is_some());
        // A banded nebula is stored at brightness 1; the blit applies `fp.nebula`
        // so a brightness change never shows the bands.
        let neb_bright = if banded { 1.0 } else { fp.nebula };
        let globals = Globals { screen: screen.into(), ppp, time: fp.time, nebula: [0.0, neb_bright, 0.0, 0.0] };
        queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));
        let n = canvas.items.len();
        if n > self.inst_cap {
            self.inst_cap = n.next_power_of_two();
            self.inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("instances"),
                size: (self.inst_cap * std::mem::size_of::<Instance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if n > 0 {
            queue.write_buffer(&self.inst_buf, 0, bytemuck::cast_slice(&canvas.items));
        }
        let t = self.targets.as_ref().expect("targets built above");
        let non_srgb = if self.out_format.is_srgb() { 0.0 } else { 1.0 };
        let comp = PostU {
            texel: [1.0 / size_px.0.max(1) as f32, 1.0 / size_px.1.max(1) as f32],
            dir: [non_srgb, 0.0],
            params: [if self.bloom_div == 0 { 0.0 } else { fp.bloom }, fp.exposure, fp.time.fract(), fp.vignette],
            flash: fp.flash,
        };
        queue.write_buffer(&t.comp_buf, 0, bytemuck::bytes_of(&comp));

        // The nebula at reduced resolution: it is smooth fbm, so a bilinear
        // upscale looks the same at a fraction of the per-pixel noise cost.
        // It drifts at 0.012 units/s, so refreshing one band per frame is
        // invisible and costs 1/bands of a full redraw.
        if let Some((neb, _, neb_buf)) = &t.neb {
            let u = PostU { texel: [0.0; 2], dir: [0.0; 2], params: [fp.nebula, 0.0, 0.0, 0.0], flash: [0.0; 4] };
            queue.write_buffer(neb_buf, 0, bytemuck::bytes_of(&u));
            let load = if band.is_none() { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nebula"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &neb.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            if let Some(b) = band {
                let d = self.nebula_div.max(1);
                let (nw, nh) = (size_px.0.div_ceil(d).max(1), size_px.1.div_ceil(d).max(1));
                let y0 = nh * b / bands;
                let y1 = nh * (b + 1) / bands;
                pass.set_scissor_rect(0, y0, nw, (y1 - y0).max(1).min(nh - y0));
            }
            pass.set_bind_group(0, &self.globals_bg, &[]);
            pass.set_pipeline(&self.bg_pipe);
            pass.draw(0..3, 0..1);
        }
        // Scene: nebula + shapes.
        {
            // With the nebula off the target clears to its base colour (#05060f).
            let clear = if self.nebula_div == 0 { wgpu::Color { r: 0.0015, g: 0.0018, b: 0.0048, a: 1.0 } } else { wgpu::Color::BLACK };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.hdr.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            match (&t.neb, self.nebula_div) {
                (Some((_, neb_bg, _)), _) => {
                    pass.set_pipeline(&self.blit_pipe);
                    pass.set_bind_group(0, neb_bg, &[]);
                    pass.draw(0..3, 0..1);
                }
                (None, 0) => {}
                (None, _) => {
                    pass.set_bind_group(0, &self.globals_bg, &[]);
                    pass.set_pipeline(&self.bg_pipe);
                    pass.draw(0..3, 0..1);
                }
            }
            pass.set_bind_group(0, &self.globals_bg, &[]);
            if n > 0 {
                pass.set_pipeline(&self.shape_pipe);
                pass.set_vertex_buffer(0, self.inst_buf.slice(..(n * std::mem::size_of::<Instance>()) as u64));
                let mut first = 0;
                for clip in &canvas.clips {
                    if first < clip.start { pass.draw(0..4, first as u32..clip.start as u32); }
                    if let Some((x, y, w, h)) = clip.pixels(screen, size_px) {
                        pass.set_scissor_rect(x, y, w, h);
                        pass.draw(0..4, clip.start as u32..clip.end as u32);
                        pass.set_scissor_rect(0, 0, size_px.0, size_px.1);
                    }
                    first = clip.end;
                }
                if first < n { pass.draw(0..4, first as u32..n as u32); }
            }
        }
        // Bloom chain.
        let full = |enc: &mut wgpu::CommandEncoder, label: &str, view: &wgpu::TextureView, pipe: &wgpu::RenderPipeline, bg: &wgpu::BindGroup| {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..3, 0..1);
        };
        let bloom_levels = if self.bloom_div == 0 { &t.levels[..0] } else { &t.levels[..] };
        for (i, l) in bloom_levels.iter().enumerate() {
            let pipe = if i == 0 { &self.prefilter_pipe } else { &self.down_pipe };
            full(encoder, "bloom_in", &l.a.view, pipe, &l.bg_in);
            full(encoder, "blur_h", &l.b.view, &self.blur_pipe, &l.bg_h);
            full(encoder, "blur_v", &l.a.view, &self.blur_pipe, &l.bg_v);
        }
        // Composite to the output.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&self.comp_pipe);
            pass.set_bind_group(0, &t.comp0, &[]);
            pass.set_bind_group(1, &t.comp1, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    /// A device only logs a shader it can't build, and then draws nothing at all.
    #[test]
    fn the_shaders_are_valid() {
        use wgpu::naga::{front::wgsl, valid::{Capabilities, ValidationFlags, Validator}};
        for (name, source) in [("shapes", include_str!("shapes.wgsl")), ("post", include_str!("post.wgsl"))] {
            let module = wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(source)));
            if let Err(e) = Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&module) {
                panic!("{name}: {}", e.emit_to_string(source));
            }
        }
    }
}
