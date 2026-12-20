//! The GPU side: textures, pipelines and the per-frame passes
//! (trace → composite → bloom → final).

use crate::assets::{self, MipLevel};
use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct Globals {
    pub cam_pos: [f32; 4],
    pub cam_fwd: [f32; 4],
    pub cam_right: [f32; 4],
    pub cam_up: [f32; 4],
    pub res: [f32; 4],
    pub gbuf: [f32; 4],
    pub disk: [f32; 4],
    pub look: [f32; 4],
    pub post: [f32; 4],
    pub misc: [f32; 4],
    pub extra: [f32; 4],
    pub steps: [f32; 4],
    /// Set by the renderer.
    pub ring: [f32; 4],
    /// Quasar jets: (tail, head) of the current and of the previous episode.
    pub jet: [f32; 4],
    /// Jet power (0 = none to draw), flow speed, head glow; unused.
    pub jet2: [f32; 4],
    /// (tail, head) of the oldest jet episode; unused.
    pub jet3: [f32; 4],
    /// Quasar disk: radius it is lit out to, radius of all disk light,
    /// angle of its spiral pattern, quasar amount.
    pub qdisk: [f32; 4],
    /// Cinema mode: height of each letterbox bar (full-resolution pixels);
    /// unused.
    pub cine: [f32; 4],
    /// The orbit table: orbit_map of its first row, rows per unit of map,
    /// cosine and sine of the critical angle (set by the renderer).
    pub orbit: [f32; 4],
}

/// The orbit table (see orbit.wgsl; must match common.wgsl).
const ORBIT_ROWS: u32 = 8192;
const ORBIT_COLS: u32 = 256;
const ORBIT_LOG_W: f64 = 0.004;
const ORBIT_LOG_E: f64 = 2e-5;

fn orbit_map(x: f64) -> f64 {
    x + ORBIT_LOG_W * x.signum() * (1.0 + x.abs() / ORBIT_LOG_E).ln()
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct OrbitParams {
    r0: f32,
    esc_u: f32,
    g_lo: f32,
    g_step: f32,
    cos_c: f32,
    sin_c: f32,
    x_lo: f32,
    x_hi: f32,
}

/// What the orbit table was last made for: camera distance, the u below
/// which rays have left the scene, the widest ray angle it holds, and how
/// the tracer finds a ray's row.
#[derive(Clone, Copy)]
struct OrbitBuilt {
    r0: f32,
    esc_u: f32,
    psi_max: f32,
    orbit: [f32; 4],
}

/// Planes through the camera and the hole, binned by their angle round that
/// axis (must match PLANE_BINS in trace.wgsl).
const PLANE_BINS: usize = 2048;

/// Every ray's orbit lies in a plane through the camera and the hole, one of
/// a fan turning round that axis: which panels each plane of the fan cuts
/// (a bit per panel, for every bin of angles), so that the tracer reads its
/// ray's candidates instead of testing every panel. Laid out as the shader's
/// PlaneBins: the fan's basis (two vectors), then the bins.
fn plane_bins(g: &Globals, panels: &[GpuPanel]) -> Vec<u32> {
    use glam::DVec3;
    use std::f64::consts::PI;
    let v = |a: [f32; 4]| DVec3::new(a[0] as f64, a[1] as f64, a[2] as f64);
    let e1 = v(g.cam_pos).normalize();
    let helper = if e1.y.abs() < 0.9 { DVec3::Y } else { DVec3::X };
    let a1 = e1.cross(helper).normalize();
    let a2 = e1.cross(a1);
    let mut out = vec![0u32; 8 + PLANE_BINS];
    for (k, x) in [a1.x, a1.y, a1.z, 0.0, a2.x, a2.y, a2.z, 0.0].into_iter().enumerate() {
        out[k] = (x as f32).to_bits();
    }
    let bin_w = PI / PLANE_BINS as f64;
    for (i, p) in panels.iter().enumerate().take(MAX_PANELS as usize) {
        let bit = 1u32 << i;
        let (c, ax, ay) = (v(p.center), v(p.ax), v(p.ay));
        // The panel seen along the axis: a plane at angle chi cuts it if the
        // line at chi meets its outline there (both through the axis).
        let flat = |x: DVec3| (x.dot(a1), x.dot(a2));
        let (cp, cq) = flat(c);
        let mid = cq.atan2(cp);
        let (mut lo, mut hi) = (0.0f64, 0.0f64);
        let mut every = cp.hypot(cq) < 1e-9;
        let mut nearest = f64::INFINITY;
        for x in [c + ax + ay, c + ax - ay, c - ax + ay, c - ax - ay] {
            let (xp, xq) = flat(x);
            let rho = xp.hypot(xq);
            nearest = nearest.min(rho);
            if rho < 1e-9 {
                every = true;
            }
            let d = (xq.atan2(xp) - mid + PI).rem_euclid(2.0 * PI) - PI;
            lo = lo.min(d);
            hi = hi.max(d);
        }
        // Around the axis (or straddling it): every plane cuts it.
        if every || hi - lo >= PI - 1e-6 {
            for b in &mut out[8..] {
                *b |= bit;
            }
            continue;
        }
        // The tracer's own test allows 1e-3 of slack; and a bin's worth more.
        let margin = (2e-3 / nearest.max(1e-6)).min(1.0).asin() + bin_w;
        let (from, to) = (mid + lo - margin, mid + hi + margin);
        let first = (from / bin_w).floor() as i64;
        let last = (to / bin_w).floor() as i64;
        for n in first..=last.min(first + PLANE_BINS as i64 - 1) {
            out[8 + n.rem_euclid(PLANE_BINS as i64) as usize] |= bit;
        }
    }
    out
}

/// Angle of the widest ray of the view from the direction of the hole.
fn widest_ray(g: &Globals) -> f64 {
    let v = |a: [f32; 4]| glam::DVec3::new(a[0] as f64, a[1] as f64, a[2] as f64);
    let inward = -v(g.cam_pos).normalize();
    let (fwd, right, up) = (v(g.cam_fwd), v(g.cam_right), v(g.cam_up));
    let (t, aspect) = (g.cam_fwd[3] as f64, g.cam_right[3] as f64);
    let mut widest = 0.0f64;
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let d = (fwd + right * (x * t * aspect) + up * (y * t)).normalize();
        widest = widest.max(d.dot(inward).clamp(-1.0, 1.0).acos());
    }
    widest
}

/// The tracer variants (see Renderer::p_trace): marching rays step by
/// step, and (+ TRACE_LUT) looking them up in the orbit table.
const TRACE_BLACK_HOLE: usize = 0;
const TRACE_QUASAR: usize = 1;
const TRACE_QUASAR_JETS: usize = 2;
const TRACE_LUT: usize = 3;
const TRACE_VARIANTS: usize = 5;

/// The quasar jets' bounding cone, rho < JET_CONE_A + JET_CONE_B |y| (must
/// match trace.wgsl).
const JET_CONE_A: f64 = 3.5;
const JET_CONE_B: f64 = 0.058;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct GpuPanel {
    pub center: [f32; 4],
    pub normal: [f32; 4],
    pub d1: [f32; 4],
    pub d2: [f32; 4],
    pub vel: [f32; 4],
    pub tex: [f32; 4],
    pub style: [f32; 4],
    pub ax: [f32; 4],
    pub ay: [f32; 4],
}

pub const WIN_LAYERS: u32 = 16;
pub const CARD_LAYERS: u32 = 24;
const MAX_PANELS: u64 = 32;
const BLOOM_LEVELS: usize = 6;
const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const ATTR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const NEBULA_SIZE: u32 = 512;
const NOISE_SIZE: u32 = 1024;

struct Sized {
    w: u32,
    h: u32,
    g_emis: wgpu::TextureView,
    g_attr: wgpu::TextureView,
    hdr: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    hud: wgpu::Texture,
    bg_trace: wgpu::BindGroup,
    bg_ring: wgpu::BindGroup,
    bg_comp: wgpu::BindGroup,
    bg_down: Vec<wgpu::BindGroup>,
    bg_up: Vec<wgpu::BindGroup>,
    bg_final: wgpu::BindGroup,
}

/// A render pipeline made the first time it is needed, by whichever thread
/// asks first: compiling every variant of the tracer up front would hold
/// the start up for seconds whenever the driver's shader cache is cold
/// (after an update), and most are never used. Renderer::warm_up makes the
/// likely ones in the background.
#[derive(Clone)]
struct LazyPipeline {
    cell: Arc<std::sync::OnceLock<wgpu::RenderPipeline>>,
    make: Arc<dyn Fn() -> wgpu::RenderPipeline + Send + Sync>,
}

impl LazyPipeline {
    fn new(make: impl Fn() -> wgpu::RenderPipeline + Send + Sync + 'static) -> Self {
        Self { cell: Arc::new(std::sync::OnceLock::new()), make: Arc::new(make) }
    }

    fn get(&self) -> &wgpu::RenderPipeline {
        self.cell.get_or_init(|| (self.make)())
    }
}

/// GPU timestamps around the whole frame, read back a few frames later.
struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: Vec<wgpu::Buffer>,
    state: Vec<Arc<AtomicU8>>, // 0 idle, 1 mapping, 2 ready
    active: Option<usize>,
    period_ns: f32,
}

pub struct Renderer {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    encode_srgb: bool,
    globals_buf: wgpu::Buffer,
    panel_buf: wgpu::Buffer,
    noise_view: wgpu::TextureView,
    lut_view: wgpu::TextureView,
    nebula_view: wgpu::TextureView,
    win_tex: wgpu::Texture,
    win_view: wgpu::TextureView,
    card_tex: wgpu::Texture,
    card_view: wgpu::TextureView,
    /// Live panels (programs inside the black hole): their mip levels are
    /// made on the GPU from each new picture.
    p_mip: wgpu::RenderPipeline,
    bgl_mip: wgpu::BindGroupLayout,
    live_mips: HashMap<u32, LayerMips>,
    samp_clamp: wgpu::Sampler,
    samp_aniso: wgpu::Sampler,
    samp_repeat: wgpu::Sampler,
    bgl_trace: wgpu::BindGroupLayout,
    bgl_comp: wgpu::BindGroupLayout,
    bgl_bloom: wgpu::BindGroupLayout,
    bgl_final: wgpu::BindGroupLayout,
    /// Tracers for the quiet black hole, for the quasar's disk, and for its
    /// disk and jets (override constants, so the quiet black hole pays
    /// nothing for the quasar, nor the columns of the screen whose rays
    /// cannot come near the jets for those), then the first two with the
    /// orbit table. Indexed by TRACE_*.
    p_trace: [LazyPipeline; TRACE_VARIANTS],
    /// Photon ring rays, the same ways.
    p_trace_ring: [LazyPipeline; TRACE_VARIANTS],
    /// At full resolution: the tracer that shades what its rays hit itself
    /// (no composite pass), and the photon ring's extra rays before it.
    p_shade: [LazyPipeline; TRACE_VARIANTS],
    p_ring_emis: [LazyPipeline; TRACE_VARIANTS],
    bgl_ring: wgpu::BindGroupLayout,
    /// Always trace into the g-buffer and composite (BLACKHOLE_SPLIT, for
    /// comparing).
    split_only: bool,
    /// The orbit table: samples along each row, each row's metadata, what
    /// it is made from, and the pass that makes it.
    orbit_view: wgpu::TextureView,
    orbit_meta: wgpu::Buffer,
    orbit_params: wgpu::Buffer,
    p_orbit: wgpu::ComputePipeline,
    bg_orbit: wgpu::BindGroup,
    orbit_built: Option<OrbitBuilt>,
    /// Which panels each ray's orbital plane can cut (see plane_bins), and
    /// where in it (see arcs.wgsl), with the pass that works that out.
    plane_buf: wgpu::Buffer,
    plane_arcs: wgpu::Buffer,
    p_arcs: wgpu::ComputePipeline,
    bg_arcs: wgpu::BindGroup,
    /// BLACKHOLE_MARCH set: rays are always marched (to compare).
    march_only: bool,
    p_comp: wgpu::RenderPipeline,
    p_down0: wgpu::RenderPipeline,
    p_down: wgpu::RenderPipeline,
    p_up: wgpu::RenderPipeline,
    p_final: wgpu::RenderPipeline,
    sized: Option<Sized>,
    timer: Option<GpuTimer>,
    /// Per-pass timestamps for --bench: query set, resolve and readback buffers.
    profile: Option<(wgpu::QuerySet, wgpu::Buffer, wgpu::Buffer)>,
    pub profile_ms: Vec<(String, f64)>,
}

/// One layer of the window texture, a view per mip level, and what reads
/// each level to make the next.
struct LayerMips {
    levels: Vec<wgpu::TextureView>,
    reads: Vec<wgpu::BindGroup>,
}

const PROFILE_PASSES: [&str; 6] = ["trace", "composite", "bloom down", "bloom up", "final", "tables"];
/// The orbit table and panel arcs, timed as one.
const PROFILE_TABLES: u32 = 5;

// ---------------------------------------------------------------- helpers

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn tex_entry(binding: u32, dim: wgpu::TextureViewDimension, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: dim,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    layers: u32,
    mips: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: layers },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn view(tex: &wgpu::Texture, dim: Option<wgpu::TextureViewDimension>) -> wgpu::TextureView {
    tex.create_view(&wgpu::TextureViewDescriptor { dimension: dim, ..Default::default() })
}

/// Uploads one mip level into `layer`, clipped to the texture's level size.
fn write_level(queue: &wgpu::Queue, tex: &wgpu::Texture, mip: u32, layer: u32, level: &MipLevel, bpp: u32) {
    let lw = (tex.width() >> mip).max(1);
    let lh = (tex.height() >> mip).max(1);
    let (w, h) = (level.width.min(lw), level.height.min(lh));
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: mip,
            origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
            aspect: wgpu::TextureAspect::All,
        },
        &level.data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(level.width * bpp),
            rows_per_image: Some(level.height),
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
}

fn mip_count(size: u32) -> u32 {
    32 - size.max(1).leading_zeros()
}

fn pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    module: &wgpu::ShaderModule,
    entry: &str,
    targets: &[Option<wgpu::ColorTargetState>],
) -> wgpu::RenderPipeline {
    pipeline_with(device, label, &[layout], module, entry, targets, &[])
}

/// As `pipeline`, with values for the shader's override constants.
fn pipeline_with(
    device: &wgpu::Device,
    label: &str,
    layouts: &[&wgpu::BindGroupLayout],
    module: &wgpu::ShaderModule,
    entry: &str,
    targets: &[Option<wgpu::ColorTargetState>],
    constants: &[(&str, f64)],
) -> wgpu::RenderPipeline {
    let layouts: Vec<_> = layouts.iter().map(|&l| Some(l)).collect();
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_full"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn target(format: wgpu::TextureFormat) -> Option<wgpu::ColorTargetState> {
    Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })
}

/// A shader's source: the one built in, or for trying changes without a
/// rebuild, the file of that name in the folder BLACKHOLE_SHADERS names.
fn shader_source(file: &str, built_in: &'static str) -> std::borrow::Cow<'static, str> {
    match std::env::var_os("BLACKHOLE_SHADERS") {
        Some(dir) => std::fs::read_to_string(std::path::Path::new(&dir).join(file))
            .unwrap_or_else(|e| panic!("BLACKHOLE_SHADERS: cannot read {file}: {e}"))
            .into(),
        None => built_in.into(),
    }
}

fn shader(device: &wgpu::Device, label: &str, body: &str) -> wgpu::ShaderModule {
    let src = format!("{}\n{}", shader_source("common.wgsl", include_str!("shaders/common.wgsl")), body);
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    })
}

fn res(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}

fn tv(view: &wgpu::TextureView) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::TextureView(view)
}

/// Impact parameters of the photon ring band (as in trace.wgsl).
const RING_B: (f64, f64) = (2.56, 2.84);

/// Trace-resolution rectangle holding the photon ring band, if the ring is
/// thin enough on screen to need extra rays.
/// Rows [y0, y1) of the output between the letterbox bars, and the rows of
/// the trace that the composite pass reads for them.
fn visible_rows(g: &Globals, h: u32, th: u32) -> ((u32, u32), (u32, u32)) {
    let bar = (g.cine[0].max(0.0) as f64).min(h as f64 * 0.45);
    if bar < 1.0 {
        return ((0, h), (0, th));
    }
    let (y0, y1) = (bar.floor() as u32, (h as f64 - bar).ceil() as u32);
    let s = th as f64 / h as f64;
    let ty0 = ((y0 as f64 * s).floor() as u32).saturating_sub(2);
    let ty1 = ((y1 as f64 * s).ceil() as u32 + 2).min(th);
    ((y0, y1), (ty0, ty1))
}

fn ring_rect(g: &Globals, tw: u32, th: u32) -> Option<(u32, u32, u32, u32)> {
    use glam::DVec3;
    let v = |a: [f32; 4]| DVec3::new(a[0] as f64, a[1] as f64, a[2] as f64);
    let (cam, r0) = (v(g.cam_pos), g.cam_pos[3] as f64);
    let (fwd, tan_half) = (v(g.cam_fwd), g.cam_fwd[3] as f64);
    let (right, aspect) = (v(g.cam_right), g.cam_right[3] as f64);
    let up = v(g.cam_up);
    // Impact parameter covered by one trace pixel.
    let pix = g.extra[1] as f64 / g.gbuf[2] as f64;
    if r0 * pix <= 0.012 || r0 <= RING_B.1 {
        return None;
    }
    let u0 = 1.0 / r0;
    // Rays with impact parameter b leave at this angle from the hole's direction.
    let alpha = (u0 / (1.0 / (RING_B.1 * RING_B.1) + u0 * u0 * u0).sqrt()).min(1.0).asin() + 3.0 * pix;
    let h = -cam / r0;
    let p = h.any_orthonormal_vector();
    let q = h.cross(p);
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for k in 0..64 {
        let t = k as f64 / 64.0 * std::f64::consts::TAU;
        let d = h * alpha.cos() + (p * t.cos() + q * t.sin()) * alpha.sin();
        let z = d.dot(fwd);
        if z < 0.05 {
            return Some((0, 0, tw, th));
        }
        let x = (d.dot(right) / z / (tan_half * aspect) + 1.0) * 0.5 * tw as f64;
        let y = (1.0 - d.dot(up) / z / tan_half) * 0.5 * th as f64;
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let clampx = |x: f64| (x.max(0.0) as u32).min(tw);
    let clampy = |y: f64| (y.max(0.0) as u32).min(th);
    let (ax, ay, bx, by) = (clampx(x0 - 2.0), clampy(y0 - 2.0), clampx(x1 + 3.0), clampy(y1 + 3.0));
    (bx > ax && by > ay).then_some((ax, ay, bx - ax, by - ay))
}

/// Trace-resolution columns [x0, x1) holding every ray that may come near the
/// quasar jets (the test trace_ray makes: the ray's orbital plane meets the
/// jets' bounding cone no farther out than the ray comes), or None if there
/// are none. Sampled with a wide margin; the tracer still tests each ray.
fn jet_strip(g: &Globals) -> Option<(u32, u32)> {
    use glam::DVec3;
    let v = |a: [f32; 4]| DVec3::new(a[0] as f64, a[1] as f64, a[2] as f64);
    let (cam, r0) = (v(g.cam_pos), g.cam_pos[3] as f64);
    let (fwd, tan_half) = (v(g.cam_fwd), g.cam_fwd[3] as f64);
    let (right, aspect) = (v(g.cam_right), g.cam_right[3] as f64);
    let up = v(g.cam_up);
    let (tw, th) = (g.res[2] as f64, g.res[3] as f64);
    let e1 = cam / r0;
    let shrink = (1.0 - 1.0 / r0).max(1e-4).sqrt();
    // How far the jets' cone reaches over how close the ray comes: 1 or
    // more means the ray may meet the jets.
    let reach = |px: f64, py: f64| {
        let (nx, ny) = (px / tw * 2.0 - 1.0, 1.0 - py / th * 2.0);
        let dir = (fwd + right * (nx * tan_half * aspect) + up * (ny * tan_half)).normalize();
        let cos_psi = dir.dot(e1);
        let sin_psi = (1.0 - cos_psi * cos_psi).max(0.0).sqrt().max(1e-6);
        let n_y = (e1.cross(dir).y.abs() / sin_psi).min(1.0);
        let den = n_y - JET_CONE_B * (1.0 - n_y * n_y).max(0.0).sqrt();
        let r_jets = if den > 1e-3 { JET_CONE_A / den } else { 1e9 };
        let r_low = if cos_psi < 0.0 { (r0 * sin_psi / shrink - 1.2).max(1.0) } else { r0 };
        r_jets / r_low
    };
    const STEP: f64 = 8.0;
    let (cols, rows) = ((tw / STEP).ceil() as u32, (th / 32.0).ceil() as u32);
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    for j in 0..=rows {
        let py = (j as f64 * 32.0).min(th - 0.5).max(0.5);
        for i in 0..=cols {
            let px = (i as f64 * STEP).min(tw - 0.5).max(0.5);
            if reach(px, py) >= 0.9 {
                lo = lo.min(px);
                hi = hi.max(px);
            }
        }
    }
    if lo > hi {
        return None;
    }
    let tw = tw as u32;
    let x0 = ((lo - STEP).max(0.0) as u32) & !7;
    let x1 = (((hi + STEP) as u32 + 8) & !7).min(tw);
    (x1 > x0).then_some((x0, x1))
}

fn color_attachment(view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>) -> Option<wgpu::RenderPassColorAttachment<'_>> {
    Some(wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
    })
}

// ---------------------------------------------------------------- renderer

impl Renderer {
    /// `out_format` is the format of the final target; if it is not an sRGB
    /// format the shader encodes sRGB itself (and dithers).
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, out_format: wgpu::TextureFormat, timestamps: bool) -> Self {
        let encode_srgb = out_format.remove_srgb_suffix() == out_format;
        let tex_usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;

        // Procedural assets, built in parallel.
        let (lut, (noise, nebula)) = rayon::join(
            || assets::blackbody_lut(256),
            || rayon::join(|| assets::disk_noise(NOISE_SIZE), || assets::nebula_cube(NEBULA_SIZE)),
        );

        let lut_tex = texture(&device, "blackbody", lut.width, 1, 1, 1, HDR, tex_usage);
        write_level(&queue, &lut_tex, 0, 0, &lut, 8);
        let noise_tex = texture(&device, "disk noise", NOISE_SIZE, NOISE_SIZE, 1, noise.len() as u32, wgpu::TextureFormat::Rg8Unorm, tex_usage);
        for (i, l) in noise.iter().enumerate() {
            write_level(&queue, &noise_tex, i as u32, 0, l, 2);
        }
        let nebula_tex = texture(&device, "sky", NEBULA_SIZE, NEBULA_SIZE, 6, nebula[0].len() as u32, HDR, tex_usage);
        for (face, levels) in nebula.iter().enumerate() {
            for (i, l) in levels.iter().enumerate() {
                write_level(&queue, &nebula_tex, i as u32, face as u32, l, 8);
            }
        }
        let win_tex = texture(
            &device,
            "windows",
            crate::art::WIN_TEX,
            crate::art::WIN_TEX,
            WIN_LAYERS,
            mip_count(crate::art::WIN_TEX),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            // Drawn into too: the mip levels of live panels.
            tex_usage | wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let card_tex = texture(
            &device,
            "tabs",
            crate::art::CARD_W,
            crate::art::CARD_H,
            CARD_LAYERS,
            mip_count(crate::art::CARD_W),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            tex_usage,
        );

        let samp = |mode: wgpu::AddressMode, aniso: u16| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: mode,
                address_mode_v: mode,
                address_mode_w: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: aniso,
                ..Default::default()
            })
        };
        let samp_clamp = samp(wgpu::AddressMode::ClampToEdge, 1);
        let samp_aniso = samp(wgpu::AddressMode::ClampToEdge, 8);
        let samp_repeat = samp(wgpu::AddressMode::Repeat, 1);

        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let panel_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("panels"),
            contents: bytemuck::cast_slice(&[GpuPanel::default(); MAX_PANELS as usize]),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        use wgpu::TextureViewDimension as D;
        let bgl = |label: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
        };
        let bgl_trace = bgl(
            "trace",
            &[
                uniform_entry(0),
                storage_entry(1),
                tex_entry(2, D::D2, true),
                tex_entry(3, D::D2, true),
                sampler_entry(4),
                sampler_entry(5),
                tex_entry(6, D::D2Array, true),
                tex_entry(7, D::D2Array, true),
                tex_entry(8, D::D2, false),
                storage_entry(9),
                storage_entry(10),
                storage_entry(11),
                tex_entry(12, D::Cube, true),
                sampler_entry(13),
            ],
        );
        // The tracer that shades (at full resolution) also reads the photon
        // ring's extra rays, traced before it into the g-buffer's emission.
        let bgl_ring = bgl("trace ring", &[tex_entry(0, D::D2, true)]);
        let bgl_comp = bgl(
            "composite",
            &[
                uniform_entry(0),
                storage_entry(1),
                tex_entry(2, D::D2, true),
                tex_entry(3, D::D2, false),
                tex_entry(4, D::Cube, true),
                tex_entry(5, D::D2Array, true),
                tex_entry(6, D::D2Array, true),
                tex_entry(7, D::D2, true),
                sampler_entry(8),
                sampler_entry(9),
            ],
        );
        let bgl_bloom = bgl("bloom", &[uniform_entry(0), tex_entry(1, D::D2, true), sampler_entry(2)]);
        let bgl_final = bgl(
            "final",
            &[
                uniform_entry(0),
                tex_entry(1, D::D2, false),
                tex_entry(2, D::D2, true),
                tex_entry(3, D::D2, false),
                sampler_entry(4),
            ],
        );

        let shade_src = shader_source("shade.wgsl", include_str!("shaders/shade.wgsl"));
        let m_trace = shader(
            &device,
            "trace",
            &format!("{}\n{shade_src}", shader_source("trace.wgsl", include_str!("shaders/trace.wgsl"))),
        );
        let m_comp = shader(
            &device,
            "composite",
            &format!("{}\n{shade_src}", shader_source("composite.wgsl", include_str!("shaders/composite.wgsl"))),
        );
        let m_bloom = shader(&device, "bloom", &shader_source("bloom.wgsl", include_str!("shaders/bloom.wgsl")));
        let m_final = shader(&device, "final", &shader_source("final.wgsl", include_str!("shaders/final.wgsl")));
        let m_mip = shader(&device, "mip", &shader_source("mip.wgsl", include_str!("shaders/mip.wgsl")));
        let bgl_mip = bgl("mip", &[tex_entry(0, D::D2, true), sampler_entry(1)]);
        let p_mip = pipeline(&device, "mip", &bgl_mip, &m_mip, "fs_mip", &[target(wgpu::TextureFormat::Rgba8UnormSrgb)]);

        let variant = |v: usize| {
            let on = |b: bool| if b { 1.0 } else { 0.0 };
            let lut = v >= TRACE_LUT;
            let v = if lut { v - TRACE_LUT } else { v };
            [("QDISK", on(v != TRACE_BLACK_HOLE)), ("JETS", on(v == TRACE_QUASAR_JETS)), ("LUT", on(lut))]
        };
        // The tracer's pipelines, each variant made when it is first needed
        // (see LazyPipeline and Renderer::warm_up).
        let lazy = |label: &'static str, layouts: &[&wgpu::BindGroupLayout], entry: &'static str, targets: &[Option<wgpu::ColorTargetState>]| {
            let layouts: Vec<wgpu::BindGroupLayout> = layouts.iter().map(|&l| l.clone()).collect();
            [0, 1, 2, 3, 4].map(|v| {
                let (device, module, layouts, targets) = (device.clone(), m_trace.clone(), layouts.clone(), targets.to_vec());
                let constants = variant(v);
                LazyPipeline::new(move || {
                    let layouts: Vec<&wgpu::BindGroupLayout> = layouts.iter().collect();
                    pipeline_with(&device, label, &layouts, &module, entry, &targets, &constants)
                })
            })
        };
        let p_trace = lazy("trace", &[&bgl_trace], "fs_trace", &[target(HDR), target(ATTR)]);
        let p_shade = lazy("trace and shade", &[&bgl_trace, &bgl_ring], "fs_trace_shade", &[target(HDR)]);
        // Photon ring: four more rays' emission, each a fifth, added on.
        let ring_blend = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let p_trace_ring = lazy(
            "trace ring",
            &[&bgl_trace],
            "fs_trace_ring",
            &[
                Some(wgpu::ColorTargetState {
                    format: HDR,
                    blend: Some(wgpu::BlendState { color: ring_blend, alpha: ring_blend }),
                    write_mask: wgpu::ColorWrites::ALL,
                }),
                Some(wgpu::ColorTargetState { format: ATTR, blend: None, write_mask: wgpu::ColorWrites::empty() }),
            ],
        );
        // Before the tracer that shades (no clear: the first ray's draw has
        // a blend constant of 0, replacing what was there, the others 1).
        let ring_first_blend = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::Constant,
            operation: wgpu::BlendOperation::Add,
        };
        let p_ring_emis = lazy(
            "ring rays",
            &[&bgl_trace],
            "fs_ring_emis",
            &[Some(wgpu::ColorTargetState {
                format: HDR,
                blend: Some(wgpu::BlendState { color: ring_first_blend, alpha: ring_first_blend }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        );
        let p_comp = pipeline(&device, "composite", &bgl_comp, &m_comp, "fs_composite", &[target(HDR)]);

        // The orbit table and the compute pass that fills it.
        let orbit_tex = texture(
            &device,
            "orbit table",
            ORBIT_COLS,
            ORBIT_ROWS,
            1,
            1,
            wgpu::TextureFormat::Rgba32Float,
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let orbit_view = view(&orbit_tex, None);
        let orbit_meta = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("orbit rows"),
            size: ORBIT_ROWS as u64 * 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let orbit_params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("orbit params"),
            size: std::mem::size_of::<OrbitParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bgl_orbit = bgl(
            "orbit",
            &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba32Float,
                        view_dimension: D::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        );
        let bg_orbit = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("orbit"),
            layout: &bgl_orbit,
            entries: &[
                res(0, orbit_params.as_entire_binding()),
                res(1, wgpu::BindingResource::TextureView(&orbit_view)),
                res(2, orbit_meta.as_entire_binding()),
            ],
        });
        let plane_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("plane bins"),
            size: (8 + PLANE_BINS) as u64 * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let plane_arcs = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("plane arcs"),
            size: (PLANE_BINS * MAX_PANELS as usize) as u64 * 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let compute_buf = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let bgl_arcs = bgl(
            "arcs",
            &[
                compute_buf(0, wgpu::BufferBindingType::Uniform),
                compute_buf(1, wgpu::BufferBindingType::Storage { read_only: true }),
                compute_buf(2, wgpu::BufferBindingType::Storage { read_only: true }),
                compute_buf(3, wgpu::BufferBindingType::Storage { read_only: false }),
            ],
        );
        let bg_arcs = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("arcs"),
            layout: &bgl_arcs,
            entries: &[
                res(0, globals_buf.as_entire_binding()),
                res(1, panel_buf.as_entire_binding()),
                res(2, plane_buf.as_entire_binding()),
                res(3, plane_arcs.as_entire_binding()),
            ],
        });
        let m_arcs = shader(&device, "arcs", &shader_source("arcs.wgsl", include_str!("shaders/arcs.wgsl")));
        let p_arcs = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("arcs"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("arcs"),
                bind_group_layouts: &[Some(&bgl_arcs)],
                immediate_size: 0,
            })),
            module: &m_arcs,
            entry_point: Some("cs_arcs"),
            compilation_options: Default::default(),
            cache: None,
        });
        let m_orbit = shader(&device, "orbit", &shader_source("orbit.wgsl", include_str!("shaders/orbit.wgsl")));
        let p_orbit = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("orbit"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("orbit"),
                bind_group_layouts: &[Some(&bgl_orbit)],
                immediate_size: 0,
            })),
            module: &m_orbit,
            entry_point: Some("cs_orbit"),
            compilation_options: Default::default(),
            cache: None,
        });
        let p_down0 = pipeline(&device, "bloom down 0", &bgl_bloom, &m_bloom, "fs_down_first", &[target(HDR)]);
        let p_down = pipeline(&device, "bloom down", &bgl_bloom, &m_bloom, "fs_down", &[target(HDR)]);
        let additive = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let p_up = pipeline(
            &device,
            "bloom up",
            &bgl_bloom,
            &m_bloom,
            "fs_up",
            &[Some(wgpu::ColorTargetState {
                format: HDR,
                blend: Some(wgpu::BlendState { color: additive, alpha: additive }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        );
        let p_final = pipeline(&device, "final", &bgl_final, &m_final, "fs_final", &[target(out_format)]);

        let timer = timestamps.then(|| {
            let readback = (0..3)
                .map(|_| {
                    device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("timestamps readback"),
                        size: 16,
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                })
                .collect();
            GpuTimer {
                queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("frame timestamps"),
                    ty: wgpu::QueryType::Timestamp,
                    count: 2,
                }),
                resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamps"),
                    size: 16,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                readback,
                state: (0..3).map(|_| Arc::new(AtomicU8::new(0))).collect(),
                active: None,
                period_ns: queue.get_timestamp_period(),
            }
        });

        let renderer = Renderer {
            noise_view: view(&noise_tex, None),
            lut_view: view(&lut_tex, None),
            nebula_view: view(&nebula_tex, Some(D::Cube)),
            win_view: view(&win_tex, Some(D::D2Array)),
            card_view: view(&card_tex, Some(D::D2Array)),
            win_tex,
            card_tex,
            p_mip,
            bgl_mip,
            live_mips: HashMap::new(),
            device,
            queue,
            encode_srgb,
            globals_buf,
            panel_buf,
            samp_clamp,
            samp_aniso,
            samp_repeat,
            bgl_trace,
            bgl_comp,
            bgl_bloom,
            bgl_final,
            p_trace,
            p_trace_ring,
            p_shade,
            p_ring_emis,
            bgl_ring,
            split_only: std::env::var_os("BLACKHOLE_SPLIT").is_some(),
            orbit_view,
            orbit_meta,
            orbit_params,
            p_orbit,
            bg_orbit,
            orbit_built: None,
            plane_buf,
            plane_arcs,
            p_arcs,
            bg_arcs,
            march_only: std::env::var_os("BLACKHOLE_MARCH").is_some(),
            p_comp,
            p_down0,
            p_down,
            p_up,
            p_final,
            sized: None,
            timer,
            profile: None,
            profile_ms: Vec::new(),
        };
        renderer.warm_up();
        renderer
    }

    /// Makes, in the background, the tracer's pipelines this session is
    /// likely to need, the likeliest first: the black hole's at full and at
    /// lower resolution, then the quasar's.
    fn warm_up(&self) {
        let lut = if self.march_only { 0 } else { TRACE_LUT };
        let mut order = Vec::new();
        for v in [TRACE_BLACK_HOLE + lut, TRACE_QUASAR + lut, TRACE_QUASAR_JETS] {
            for p in [&self.p_shade, &self.p_ring_emis, &self.p_trace, &self.p_trace_ring] {
                order.push(p[v].clone());
            }
        }
        let spawned = std::thread::Builder::new().name("pipelines".into()).spawn(move || {
            for p in order {
                p.get();
            }
        });
        if let Err(e) = spawned {
            eprintln!("cannot make the tracer's pipelines in the background: {e}");
        }
    }

    /// Enables per-pass GPU timing (used by --bench).
    pub fn enable_profiling(&mut self) {
        if self.timer.is_none() {
            return;
        }
        let n = (PROFILE_PASSES.len() * 2) as u64;
        let qs = self.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("profile"),
            ty: wgpu::QueryType::Timestamp,
            count: n as u32,
        });
        let resolve = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("profile resolve"),
            size: n * 8,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("profile read"),
            size: n * 8,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.profile = Some((qs, resolve, read));
    }

    /// Reads back per-pass times after a frame has completed (blocking).
    pub fn read_profile(&mut self) {
        let Some((_, _, read)) = &self.profile else { return };
        read.map_async(wgpu::MapMode::Read, .., |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let period = self.queue.get_timestamp_period() as f64;
        let mut out = Vec::new();
        if let Ok(data) = read.get_mapped_range(..) {
            let ts: Vec<u64> = data.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
            for (i, name) in PROFILE_PASSES.iter().enumerate() {
                let (a, b) = (ts[i * 2], ts[i * 2 + 1]);
                out.push((name.to_string(), b.saturating_sub(a) as f64 * period / 1e6));
            }
        }
        read.unmap();
        self.profile_ms = out;
    }

    pub fn encodes_srgb(&self) -> bool {
        self.encode_srgb
    }

    /// (Re)creates everything that depends on the output size.
    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(16), h.max(16));
        if self.sized.as_ref().is_some_and(|s| s.w == w && s.h == h) {
            return;
        }
        let d = &self.device;
        let rt = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let g_emis = view(&texture(d, "g emission", w, h, 1, 1, HDR, rt), None);
        let g_attr = view(&texture(d, "g attributes", w, h, 1, 1, ATTR, rt), None);
        let hdr = view(&texture(d, "hdr", w, h, 1, 1, HDR, rt), None);
        let mut bloom = Vec::new();
        let (mut bw, mut bh) = (w, h);
        for i in 0..BLOOM_LEVELS {
            bw = (bw / 2).max(1);
            bh = (bh / 2).max(1);
            bloom.push(view(&texture(d, &format!("bloom {i}"), bw, bh, 1, 1, HDR, rt), None));
        }
        let hud = texture(
            d,
            "hud",
            w,
            h,
            1,
            1,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        let hud_view = view(&hud, None);

        let g = || self.globals_buf.as_entire_binding();
        let bg_trace = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("trace"),
            layout: &self.bgl_trace,
            entries: &[
                res(0, g()),
                res(1, self.panel_buf.as_entire_binding()),
                res(2, tv(&self.noise_view)),
                res(3, tv(&self.lut_view)),
                res(4, wgpu::BindingResource::Sampler(&self.samp_repeat)),
                res(5, wgpu::BindingResource::Sampler(&self.samp_clamp)),
                res(6, tv(&self.win_view)),
                res(7, tv(&self.card_view)),
                res(8, tv(&self.orbit_view)),
                res(9, self.orbit_meta.as_entire_binding()),
                res(10, self.plane_buf.as_entire_binding()),
                res(11, self.plane_arcs.as_entire_binding()),
                res(12, tv(&self.nebula_view)),
                res(13, wgpu::BindingResource::Sampler(&self.samp_aniso)),
            ],
        });
        let bg_ring = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("trace ring"),
            layout: &self.bgl_ring,
            entries: &[res(0, tv(&g_emis))],
        });
        let bg_comp = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite"),
            layout: &self.bgl_comp,
            entries: &[
                res(0, g()),
                res(1, self.panel_buf.as_entire_binding()),
                res(2, tv(&g_emis)),
                res(3, tv(&g_attr)),
                res(4, tv(&self.nebula_view)),
                res(5, tv(&self.win_view)),
                res(6, tv(&self.card_view)),
                res(7, tv(&self.lut_view)),
                res(8, wgpu::BindingResource::Sampler(&self.samp_clamp)),
                res(9, wgpu::BindingResource::Sampler(&self.samp_aniso)),
            ],
        });
        let bloom_bg = |src: &wgpu::TextureView| {
            d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bloom"),
                layout: &self.bgl_bloom,
                entries: &[res(0, g()), res(1, tv(src)), res(2, wgpu::BindingResource::Sampler(&self.samp_clamp))],
            })
        };
        let bg_down = (0..BLOOM_LEVELS).map(|i| bloom_bg(if i == 0 { &hdr } else { &bloom[i - 1] })).collect();
        let bg_up = (0..BLOOM_LEVELS - 1).map(|i| bloom_bg(&bloom[i + 1])).collect();
        let bg_final = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("final"),
            layout: &self.bgl_final,
            entries: &[
                res(0, g()),
                res(1, tv(&hdr)),
                res(2, tv(&bloom[0])),
                res(3, tv(&hud_view)),
                res(4, wgpu::BindingResource::Sampler(&self.samp_clamp)),
            ],
        });
        self.sized = Some(Sized { w, h, g_emis, g_attr, hdr, bloom, hud, bg_trace, bg_ring, bg_comp, bg_down, bg_up, bg_final });
    }

    /// Uploads a panel texture (all mip levels) into a layer.
    pub fn upload_panel(&self, window: bool, layer: u32, levels: &[MipLevel]) {
        let tex = if window { &self.win_tex } else { &self.card_tex };
        let max_mips = tex.mip_level_count();
        for (i, l) in levels.iter().enumerate().take(max_mips as usize) {
            write_level(&self.queue, tex, i as u32, layer, l, 4);
        }
    }

    /// Puts a live panel's new picture (RGBA8, sRGB, `width` × `height` from
    /// the layer's top left) into `layer`, and makes its smaller mip levels
    /// from it on the GPU.
    pub fn upload_live(&mut self, layer: u32, width: u32, height: u32, rgba: &[u8]) {
        let tex = &self.win_tex;
        let (w, h) = (width.min(tex.width()), height.min(tex.height()));
        if w == 0 || h == 0 || rgba.len() < (width * height * 4) as usize {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let count = tex.mip_level_count();
        let mips = self.live_mips.entry(layer).or_insert_with(|| {
            let levels: Vec<wgpu::TextureView> = (0..count)
                .map(|level| {
                    tex.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("live panel level"),
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        base_mip_level: level,
                        mip_level_count: Some(1),
                        base_array_layer: layer,
                        array_layer_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect();
            let reads = levels[..levels.len() - 1]
                .iter()
                .map(|v| {
                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("live panel level"),
                        layout: &self.bgl_mip,
                        entries: &[res(0, tv(v)), res(1, wgpu::BindingResource::Sampler(&self.samp_clamp))],
                    })
                })
                .collect();
            LayerMips { levels, reads }
        });
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("live mips") });
        for level in 1..count {
            let (lw, lh) = ((tex.width() >> level).max(1), (tex.height() >> level).max(1));
            // Only the part the picture covers (and a texel to spare).
            let (cw, ch) = (((w >> level) + 2).min(lw), ((h >> level) + 2).min(lh));
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("live mips"),
                color_attachments: &[color_attachment(&mips.levels[level as usize], wgpu::LoadOp::Load)],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.p_mip);
            pass.set_bind_group(0, &mips.reads[level as usize - 1], &[]);
            pass.set_scissor_rect(0, 0, cw, ch);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([enc.finish()]);
    }

    /// Uploads the HUD overlay (RGBA8, the size of the output).
    pub fn upload_hud(&self, rgba: &[u8], w: u32, h: u32) {
        let Some(s) = &self.sized else { return };
        if w != s.w || h != s.h {
            return;
        }
        let level = MipLevel { width: w, height: h, data: Vec::new() };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &s.hud,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(level.width * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    /// Records one frame into a command buffer. The trace pass covers the
    /// top-left `trace` pixels of the g-buffer.
    /// Makes sure the orbit table fits this frame: made for the camera's
    /// distance, followed out far enough, and holding every ray of the view.
    /// Returns Some when it must be made again (the caller runs the pass).
    fn orbit_table(&mut self, g: &Globals) -> Option<()> {
        let r0 = g.cam_pos[3];
        let esc_u = g.look[3];
        let widest = widest_ray(g) as f32;
        if let Some(b) = &self.orbit_built {
            let same_r0 = (b.r0 - r0).abs() <= 1e-6 * r0;
            let far_enough = esc_u >= b.esc_u && esc_u <= b.esc_u * 1.7;
            let wide_enough = widest <= b.psi_max && widest >= b.psi_max * 0.6;
            if same_r0 && far_enough && wide_enough {
                return None;
            }
        }
        // Some room either way, so that moving panels and turning the camera
        // do not make it again every frame.
        let esc = esc_u * 0.8;
        let psi_max = (widest as f64 * 1.1 + 0.02).min(std::f64::consts::PI);
        let r = r0 as f64;
        let b_crit = 1.5 * 3f64.sqrt();
        let psi_c = (b_crit * (1.0 - 1.0 / r).max(0.0).sqrt() / r).min(1.0).asin();
        let (x_lo, x_hi) = (-psi_c, psi_max - psi_c);
        let (g_lo, g_hi) = (orbit_map(x_lo), orbit_map(x_hi));
        let g_step = (g_hi - g_lo) / (ORBIT_ROWS - 1) as f64;
        let params = OrbitParams {
            r0,
            esc_u: esc,
            g_lo: g_lo as f32,
            g_step: g_step as f32,
            cos_c: psi_c.cos() as f32,
            sin_c: psi_c.sin() as f32,
            x_lo: x_lo as f32,
            x_hi: x_hi as f32,
        };
        self.queue.write_buffer(&self.orbit_params, 0, bytemuck::bytes_of(&params));
        self.orbit_built = Some(OrbitBuilt {
            r0,
            esc_u: esc,
            psi_max: psi_max as f32,
            orbit: [g_lo as f32, (1.0 / g_step) as f32, psi_c.cos() as f32, psi_c.sin() as f32],
        });
        Some(())
    }

    pub fn render(
        &mut self,
        target_view: &wgpu::TextureView,
        globals: &Globals,
        panels: &[GpuPanel],
    ) -> wgpu::CommandBuffer {
        let rebuild = if self.march_only { None } else { self.orbit_table(globals) };
        let s = self.sized.as_ref().expect("resize() before render()");
        let tw = (globals.res[2] as u32).clamp(1, s.w);
        let th = (globals.res[3] as u32).clamp(1, s.h);
        let ((vy0, vy1), (ty0, ty1)) = visible_rows(globals, s.h, th);
        // The photon ring's extra rays, only between the letterbox bars.
        let ring = ring_rect(globals, tw, th).and_then(|(x, y, w, h)| {
            let (a, b) = (y.max(ty0), (y + h).min(ty1));
            (b > a).then_some((x, a, w, b - a))
        });
        let mut globals = *globals;
        globals.ring = [if ring.is_some() { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0];
        if let Some(b) = &self.orbit_built {
            globals.orbit = b.orbit;
        }
        self.queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));
        if !panels.is_empty() {
            let n = panels.len().min(MAX_PANELS as usize);
            self.queue.write_buffer(&self.panel_buf, 0, bytemuck::cast_slice(&panels[..n]));
        }
        self.queue.write_buffer(&self.plane_buf, 0, bytemuck::cast_slice(&plane_bins(&globals, panels)));

        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });

        // Claim an idle timestamp slot, if timing is available.
        let timing = match &mut self.timer {
            Some(t) => {
                t.active = t.state.iter().position(|st| st.load(Ordering::Acquire) == 0);
                t.active.is_some()
            }
            None => false,
        };
        let qs = self.timer.as_ref().map(|t| &t.queries);
        let ts = |begin: bool| {
            if !timing {
                return None;
            }
            Some(wgpu::RenderPassTimestampWrites {
                query_set: qs.unwrap(),
                beginning_of_pass_write_index: begin.then_some(0),
                end_of_pass_write_index: (!begin).then_some(1),
            })
        };

        let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        let prof = self.profile.as_ref().map(|p| &p.0);
        let pw = |pass: usize, begin: bool, end: bool| {
            if !begin && !end {
                return None;
            }
            prof.map(|q| wgpu::RenderPassTimestampWrites {
                query_set: q,
                beginning_of_pass_write_index: begin.then_some(pass as u32 * 2),
                end_of_pass_write_index: end.then_some(pass as u32 * 2 + 1),
            })
        };
        // The tables come first: the orbit table when it is made again, and
        // every frame the panels' arcs. The frame's GPU time starts with them.
        let (orbit_pass, arcs_pass) = (rebuild.is_some(), self.orbit_built.is_some() && !self.march_only);
        let table_ts = |first: bool, last: bool| match prof {
            Some(q) => (first || last).then(|| wgpu::ComputePassTimestampWrites {
                query_set: q,
                beginning_of_pass_write_index: first.then_some(PROFILE_TABLES * 2),
                end_of_pass_write_index: last.then_some(PROFILE_TABLES * 2 + 1),
            }),
            None => (timing && first).then(|| wgpu::ComputePassTimestampWrites {
                query_set: qs.unwrap(),
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: None,
            }),
        };
        if orbit_pass {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("orbit"),
                timestamp_writes: table_ts(true, !arcs_pass),
            });
            pass.set_pipeline(&self.p_orbit);
            pass.set_bind_group(0, &self.bg_orbit, &[]);
            pass.dispatch_workgroups(ORBIT_ROWS.div_ceil(64), 1, 1);
        }
        if arcs_pass {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("arcs"),
                timestamp_writes: table_ts(!orbit_pass, true),
            });
            pass.set_pipeline(&self.p_arcs);
            pass.set_bind_group(0, &self.bg_arcs, &[]);
            pass.dispatch_workgroups((PLANE_BINS as u32 * MAX_PANELS as u32).div_ceil(64), 1, 1);
        }
        // Columns whose rays may meet the quasar jets get the tracer with
        // jets, the rest the lean one. The draws must not overlap: a draw
        // over pixels another one is still tracing waits for it. The
        // quasar's tracers as long as any of it shows (at a quasar amount of
        // 0 they draw the quiet disk, so the two kinds of column always
        // agree).
        let jets = globals.jet2[0] > 0.0;
        let mut lean = if jets || globals.qdisk[3] > 0.0 { TRACE_QUASAR } else { TRACE_BLACK_HOLE };
        if self.orbit_built.is_some() && !self.march_only {
            lean += TRACE_LUT;
        }
        let strip = if jets { jet_strip(&globals) } else { None };
        let parts = match strip {
            Some((xa, xb)) => [(lean, 0, xa), (TRACE_QUASAR_JETS, xa, xb), (lean, xb, tw)],
            None => [(lean, 0, tw), (lean, 0, 0), (lean, 0, 0)],
        };
        let parts = parts.map(|(p, x0, x1)| (p, x0, x1.min(tw)));
        let parts = parts.iter().filter(|&&(_, x0, x1)| x1 > x0);
        // The photon ring's extra rays, as draws of four instances; or, with
        // `replace`, a draw of the first that replaces what the target
        // held and one of the other three that adds to it (p_ring_emis).
        let ring_draws = |pass: &mut wgpu::RenderPass<'_>, pipelines: &[LazyPipeline; TRACE_VARIANTS], replace: bool| {
            if let Some((x, y, w, h)) = ring {
                for &(p, x0, x1) in parts.clone() {
                    let (a, b) = (x0.max(x), x1.min(x + w));
                    if b > a {
                        pass.set_pipeline(pipelines[p].get());
                        pass.set_scissor_rect(a, y, b - a, h);
                        if replace {
                            pass.set_blend_constant(wgpu::Color::TRANSPARENT);
                            pass.draw(0..3, 0..1);
                            pass.set_blend_constant(wgpu::Color::WHITE);
                            pass.draw(0..3, 1..4);
                        } else {
                            pass.draw(0..3, 0..4);
                        }
                    }
                }
            }
        };
        // Clearing a target costs about as much as drawing it here, so
        // passes that draw every pixel keep what was there. The HDR image
        // is cleared only for the letterbox bars, which nothing draws (and
        // which must not glow).
        let keep = wgpu::LoadOp::Load;
        let hdr_load = if vy0 > 0 || vy1 < s.h { clear } else { keep };
        let tables_first = orbit_pass || arcs_pass;

        // At full resolution the tracer shades what its rays hit itself, and
        // there is no composite pass (see fs_trace_shade).
        let fused = tw == s.w && th == s.h && !self.split_only;
        let ring_first = fused && ring.is_some();
        if ring_first {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ring rays"),
                color_attachments: &[color_attachment(&s.g_emis, keep)],
                depth_stencil_attachment: None,
                timestamp_writes: match prof {
                    Some(_) => pw(0, true, false),
                    None if tables_first => None,
                    None => ts(true),
                },
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &s.bg_trace, &[]);
            pass.set_viewport(0.0, 0.0, tw as f32, th as f32, 0.0, 1.0);
            ring_draws(&mut pass, &self.p_ring_emis, true);
        }
        if fused {
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("trace and shade"),
                    color_attachments: &[color_attachment(&s.hdr, hdr_load)],
                    depth_stencil_attachment: None,
                    timestamp_writes: match prof {
                        Some(_) => pw(0, !ring_first, true),
                        None if tables_first || ring_first => None,
                        None => ts(true),
                    },
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_bind_group(0, &s.bg_trace, &[]);
                pass.set_bind_group(1, &s.bg_ring, &[]);
                pass.set_viewport(0.0, 0.0, tw as f32, th as f32, 0.0, 1.0);
                for &(p, x0, x1) in parts.clone() {
                    pass.set_pipeline(self.p_shade[p].get());
                    pass.set_scissor_rect(x0, ty0, x1 - x0, ty1 - ty0);
                    pass.draw(0..3, 0..1);
                }
            }
            // The composite's entry in the profile: nothing.
            if let Some(q) = prof {
                enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("no composite"),
                    timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                        query_set: q,
                        beginning_of_pass_write_index: Some(2),
                        end_of_pass_write_index: Some(3),
                    }),
                });
            }
        } else {
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("trace"),
                    color_attachments: &[color_attachment(&s.g_emis, keep), color_attachment(&s.g_attr, keep)],
                    depth_stencil_attachment: None,
                    timestamp_writes: match prof {
                        Some(_) => pw(0, true, true),
                        None if tables_first => None,
                        None => ts(true),
                    },
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_bind_group(0, &s.bg_trace, &[]);
                pass.set_viewport(0.0, 0.0, tw as f32, th as f32, 0.0, 1.0);
                for &(p, x0, x1) in parts.clone() {
                    pass.set_pipeline(self.p_trace[p].get());
                    pass.set_scissor_rect(x0, ty0, x1 - x0, ty1 - ty0);
                    pass.draw(0..3, 0..1);
                }
                ring_draws(&mut pass, &self.p_trace_ring, false);
            }
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("composite"),
                color_attachments: &[color_attachment(&s.hdr, hdr_load)],
                depth_stencil_attachment: None,
                timestamp_writes: pw(1, true, true),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.p_comp);
            pass.set_bind_group(0, &s.bg_comp, &[]);
            pass.set_scissor_rect(0, vy0, s.w, vy1 - vy0);
            pass.draw(0..3, 0..1);
        }
        for i in 0..BLOOM_LEVELS {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom down"),
                color_attachments: &[color_attachment(&s.bloom[i], keep)],
                depth_stencil_attachment: None,
                timestamp_writes: pw(2, i == 0, i == BLOOM_LEVELS - 1),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(if i == 0 { &self.p_down0 } else { &self.p_down });
            pass.set_bind_group(0, &s.bg_down[i], &[]);
            pass.draw(0..3, 0..1);
        }
        for i in (0..BLOOM_LEVELS - 1).rev() {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom up"),
                color_attachments: &[color_attachment(&s.bloom[i], wgpu::LoadOp::Load)],
                depth_stencil_attachment: None,
                timestamp_writes: pw(3, i == BLOOM_LEVELS - 2, i == 0),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.p_up);
            pass.set_bind_group(0, &s.bg_up[i], &[]);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("final"),
                color_attachments: &[color_attachment(target_view, keep)],
                depth_stencil_attachment: None,
                timestamp_writes: if prof.is_some() { pw(4, true, true) } else { ts(false) },
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.p_final);
            pass.set_bind_group(0, &s.bg_final, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some((q, resolve, read)) = &self.profile {
            let n = (PROFILE_PASSES.len() * 2) as u32;
            enc.resolve_query_set(q, 0..n, resolve, 0);
            enc.copy_buffer_to_buffer(resolve, 0, read, 0, n as u64 * 8);
        }
        if let (true, false, Some(t)) = (timing, self.profile.is_some(), &self.timer) {
            if let Some(slot) = t.active {
                enc.resolve_query_set(&t.queries, 0..2, &t.resolve, 0);
                enc.copy_buffer_to_buffer(&t.resolve, 0, &t.readback[slot], 0, 16);
            }
        }
        enc.finish()
    }

    /// Call right after submitting the frame's command buffer.
    pub fn after_submit(&mut self) {
        if let Some(t) = &mut self.timer {
            if let Some(slot) = t.active.take() {
                let st = t.state[slot].clone();
                st.store(1, Ordering::Release);
                t.readback[slot].map_async(wgpu::MapMode::Read, .., move |r| {
                    st.store(if r.is_ok() { 2 } else { 0 }, Ordering::Release);
                });
            }
        }
    }

    /// GPU time of the most recent finished frame, in milliseconds.
    pub fn poll_gpu_ms(&mut self) -> Option<f32> {
        let _ = self.device.poll(wgpu::PollType::Poll);
        let t = self.timer.as_mut()?;
        let mut latest = None;
        for (i, st) in t.state.iter().enumerate() {
            if st.load(Ordering::Acquire) == 2 {
                {
                    let Ok(data) = t.readback[i].get_mapped_range(..) else { continue };
                    let a = u64::from_le_bytes(data[0..8].try_into().unwrap());
                    let b = u64::from_le_bytes(data[8..16].try_into().unwrap());
                    if b > a {
                        latest = Some((b - a) as f32 * t.period_ns / 1.0e6);
                    }
                }
                t.readback[i].unmap();
                st.store(0, Ordering::Release);
            }
        }
        latest
    }
}
