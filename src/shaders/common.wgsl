// Shared declarations, prepended to every pass's shader source.
//
// Units: Schwarzschild radius r_s = 1, c = 1, so the mass M = 1/2.

struct Globals {
    cam_pos: vec4<f32>,    // xyz camera position, w = camera distance
    cam_fwd: vec4<f32>,    // xyz, w = tan(fov_y / 2)
    cam_right: vec4<f32>,  // xyz, w = aspect (width / height)
    cam_up: vec4<f32>,     // xyz, w = simulation time
    res: vec4<f32>,        // full width, full height, trace width, trace height
    gbuf: vec4<f32>,       // g-buffer width, height, trace scale, panel count
    disk: vec4<f32>,       // inner radius, outer radius, peak temperature (K), doppler amount
    look: vec4<f32>,       // exposure, bloom strength, star gain, escape 1/r
    post: vec4<f32>,       // grain, vignette, encode sRGB (0/1), real time (s)
    misc: vec4<f32>,       // hud on, nebula gain, disk gain, flow period
    extra: vec4<f32>,      // camera redshift factor, radians per full-res pixel, panel gain, frame
    steps: vec4<f32>,      // ray step in phi: min, r coefficient, max; max step as a fraction of r
    ring: vec4<f32>,       // x = 1 while the photon ring gets extra rays (set by the renderer)
    jet: vec4<f32>,        // quasar jets: tail, head of the current episode; tail, head of the last
    jet2: vec4<f32>,       // jet power (0 = none), flow speed, head glow; unused
    jet3: vec4<f32>,       // tail, head of the oldest jet episode; unused
    qdisk: vec4<f32>,      // quasar disk: lit out to (front), all disk light within, spiral pattern angle, quasar amount
    cine: vec4<f32>,       // cinema mode: letterbox bar height (pixels); unused
};

struct Panel {
    center: vec4<f32>,     // xyz centre, w = bounding radius
    normal: vec4<f32>,     // xyz plane normal (towards camera), w = plane offset
    d1: vec4<f32>,         // xyz dual vector giving local a in [-1, 1], w = half width
    d2: vec4<f32>,         // xyz dual vector giving local b in [-1, 1], w = half height
    vel: vec4<f32>,        // xyz velocity (units of c), w = highlight 0..1
    tex: vec4<f32>,        // uv extent x, uv extent y, texture layer, kind (0 window, 1 tab)
    style: vec4<f32>,      // corner radius, fade 0..1, extra redshift factor, 1 for a program's window (shown as drawn)
    ax: vec4<f32>,         // xyz half axis along local a
    ay: vec4<f32>,         // xyz half axis along local b
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) inst: u32,
};

// One triangle that covers the whole target; uv is (0,0) at the top left.
@vertex
fn vs_full(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VsOut {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var o: VsOut;
    o.inst = ii;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

const PI: f32 = 3.14159265;
const TAU: f32 = 6.28318531;
const BB_LOG_MIN: f32 = 6.90775528;  // ln(1000 K)
const BB_LOG_MAX: f32 = 10.5966347;  // ln(40000 K)

fn pcg4d(vin: vec4<u32>) -> vec4<u32> {
    var v = vin * 1664525u + 1013904223u;
    v.x += v.y * v.w;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v.w += v.y * v.z;
    v = v ^ (v >> vec4<u32>(16u));
    v.x += v.y * v.w;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v.w += v.y * v.z;
    return v;
}

fn hash4(v: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(pcg4d(v) >> vec4<u32>(8u)) * (1.0 / 16777216.0);
}

// Approximate colour shift of an RGB image under a frequency shift g.
fn spectral_shift(c: vec3<f32>, g: f32) -> vec3<f32> {
    let s = log2(max(g, 1e-3));
    let w = select(vec3<f32>(0.6, 1.5, 2.6), vec3<f32>(-0.5, 0.4, 1.3), s > 0.0);
    return c * exp2(s * w);
}
