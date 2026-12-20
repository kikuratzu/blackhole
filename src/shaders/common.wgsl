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
    orbit: vec4<f32>,      // orbit table: map of its first row, rows per unit of map, cos and sin of the critical angle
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

// ---------------------------------------------------------------- orbit table
//
// Every ray from the camera is a photon orbit fixed by one number: its angle
// psi to the direction of the hole (0 = straight in). The orbit table (see
// orbit.wgsl) holds a fan of such orbits, one per row, crowded near the
// critical angle, where orbits wind round the hole and nearby rays part
// fastest. Rows are evenly spaced in orbit_map(psi - critical angle).
//
// That difference is found from the ray's own sine and cosine turned by the
// critical angle, never from psi itself: atan2 of a small angle is exact to
// its last bits, and a ray 1e-4 from the critical angle winds round the hole
// for 9 radians, so 1e-6 off at the start is 0.01 off where it leaves.

const ORBIT_ROWS: u32 = 8192u;
const ORBIT_COLS: u32 = 256u;
// Farthest an orbit is followed round: three turns (more is far thinner
// than a pixel).
const ORBIT_PHI_MAX: f32 = 18.8495559;
const ORBIT_LOG_W: f32 = 0.004;
const ORBIT_LOG_E: f32 = 2e-5;

fn tail_term(t: f32, sk: f32, k: f32) -> f32 {
    let v = sk * sin(t);
    return sk * cos(t) * inverseSqrt(max(k - v * v + v * v * v, 1e-20));
}

// A ray is handed to tail_angle only once it is clearly on its way out,
// with -u' >= ESC_SLOPE u: just past its closest approach (u' near 0) the
// integrand below turns sharply near its end, which four points cannot
// follow (errors up to 4e-4 rad, half a pixel); from there on they are
// within 1e-7 rad.
const ESC_SLOPE: f32 = 1.0;

// Orbital angle an outgoing ray at (u, du) still sweeps on its way to
// infinity: the integral of dv / sqrt(K - v^2 + v^3) over [0, u], where
// K = du^2 + u^2 - u^3. Substituting v = sqrt(du^2 + u^2) sin(t) takes out
// the straight-line part and leaves a smooth integrand for 4-point
// Gauss-Legendre, so the escape radius can be small without bending error.
fn tail_angle(u: f32, du: f32) -> f32 {
    let kp = du * du + u * u;
    let sk = sqrt(kp);
    let k = kp - u * u * u;
    let h = 0.5 * atan2(u, -du);
    let a = 0.34785485 * (tail_term(h * 0.13886369, sk, k) + tail_term(h * 1.86113631, sk, k));
    let b = 0.65214515 * (tail_term(h * 0.66001896, sk, k) + tail_term(h * 1.33998104, sk, k));
    return (a + b) * h;
}

// Sine and cosine, exact to the last bit for small angles.
fn sin_cos(x: f32) -> vec2<f32> {
    if (abs(x) < 0.25) {
        let x2 = x * x;
        let s = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)));
        let c = 1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0)));
        return vec2<f32>(s, c);
    }
    return vec2<f32>(sin(x), cos(x));
}

// Which panels each plane through the camera and the hole cuts: the planes
// binned by their angle chi round that axis, a(chi) = cos(pi chi) a1 +
// sin(pi chi) a2 their direction (see plane_bins in render.rs).
const PLANE_BINS: u32 = 2048u;
struct PlaneBins {
    a1: vec4<f32>,
    a2: vec4<f32>,
    bins: array<u32, 2048>,
};
// Panels with an arc for every plane bin (see arcs.wgsl): MAX_PANELS.
const ARC_PANELS: u32 = 32u;

fn orbit_map(x: f32) -> f32 {
    return x + ORBIT_LOG_W * sign(x) * log(1.0 + abs(x) / ORBIT_LOG_E);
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

// A panel cut by a ray's orbital plane (normal ln, through the hole): a
// segment across the panel, whose ends the hole sees at angles phi_0 and
// phi_0 + width in that plane (measured from e1 towards e2), the farther
// at distance r_far from the hole. The ray meets the panel exactly where it
// crosses the panel's plane between those angles. Returns (phi_0, width),
// Returns (phi_0, width, r_far, 0); width < 0 when the plane misses the
// panel, or >= PI when the cut passes so near the hole that every angle
// has to be searched.
fn panel_cut(p: Panel, ln: vec3<f32>, e1: vec3<f32>, e2: vec3<f32>) -> vec4<f32> {
    let c = p.center.xyz;
    let ax = p.ax.xyz;
    let ay = p.ay.xyz;
    // Points c + a ax + b ay on the plane: k0 + a ka + b kb = 0, the line
    // p0 + t d in (a, b), clipped to the panel's square |a|, |b| <= 1.
    let k0 = dot(ln, c);
    let k = vec2<f32>(dot(ln, ax), dot(ln, ay));
    let kk = dot(k, k);
    if (kk < 1e-12) {
        return vec4<f32>(0.0, -1.0, 0.0, 0.0);
    }
    let p0 = -k0 / kk * k;
    let d = vec2<f32>(k.y, -k.x);
    var t0 = -1e30;
    var t1 = 1e30;
    for (var j = 0; j < 2; j++) {
        if (abs(d[j]) > 1e-12) {
            let ta = (-1.0 - p0[j]) / d[j];
            let tb = (1.0 - p0[j]) / d[j];
            t0 = max(t0, min(ta, tb));
            t1 = min(t1, max(ta, tb));
        } else if (abs(p0[j]) > 1.0) {
            return vec4<f32>(0.0, -1.0, 0.0, 0.0);
        }
    }
    if (t0 > t1) {
        return vec4<f32>(0.0, -1.0, 0.0, 0.0);
    }
    let q0 = p0 + t0 * d;
    let q1 = p0 + t1 * d;
    let end0 = c + q0.x * ax + q0.y * ay;
    let end1 = c + q1.x * ax + q1.y * ay;
    let r_far = sqrt(max(dot(end0, end0), dot(end1, end1)));
    let f0 = atan2(dot(end0, e2), dot(end0, e1));
    var w = atan2(dot(end1, e2), dot(end1, e1)) - f0;
    w -= TAU * round(w / TAU);
    if (abs(w) > PI - 0.05) {
        return vec4<f32>(0.0, 10.0, r_far, 0.0);
    }
    // A little to spare on both sides: for rounding, and for bracketing
    // from the orbit table's nearer row (orbit_near in trace.wgsl).
    let spare = 3e-4 + 2e-3 * abs(w);
    return vec4<f32>(min(f0, f0 + w) - spare, abs(w) + 2.0 * spare, r_far, 0.0);
}
