// Pass 1: trace one light ray per pixel (at the reduced "trace" resolution)
// backwards from the camera through Schwarzschild spacetime.
//
// Every photon orbit stays in a plane through the hole, so the ray is
// integrated in 2D: u = 1/r as a function of the orbital angle phi obeys
//     u'' + u = 1.5 u^2          (Binet equation with r_s = 1)
// and is mapped back to 3D with the plane's basis vectors e1, e2.
//
// Output: emission picked up from the accretion disk (rgb) with the
// remaining transmittance (a), plus a description of what the ray ended on
// (escaped direction, a panel hit with its uv, or nothing) so the composite
// pass can shade stars and panel textures at full resolution.

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var<storage, read> panels: array<Panel>;
@group(0) @binding(2) var noise_tex: texture_2d<f32>;
@group(0) @binding(3) var bb_lut: texture_2d<f32>;
@group(0) @binding(4) var samp_repeat: sampler;
@group(0) @binding(5) var samp_clamp: sampler;
@group(0) @binding(6) var win_tex: texture_2d_array<f32>;
@group(0) @binding(7) var card_tex: texture_2d_array<f32>;

struct TraceOut {
    @location(0) emis: vec4<f32>,
    @location(1) attr: vec4<f32>,
};

const MAX_STEPS: i32 = 400;

// Set per pipeline: whether this tracer draws the quasar jets at all.
override JETS: bool = true;

// Step in orbital angle: grows with distance (light bends little far out),
// bounded so that one step never covers more than steps.w * r of path.
fn step_size(u: f32, du: f32) -> f32 {
    let hm = clamp(G.steps.y / u, G.steps.x, G.steps.z);
    return min(hm, G.steps.w * u * inverseSqrt(u * u + du * du));
}

fn tail_term(t: f32, sk: f32, k: f32) -> f32 {
    let v = sk * sin(t);
    return sk * cos(t) * inverseSqrt(max(k - v * v + v * v * v, 1e-20));
}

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

struct Active {
    mask: u32,
    next: f32,
};

// Angular extent of panel i seen from the hole within this ray's orbital
// plane: (centre angle, half width); a half width >= PI means "always".
fn panel_arc(i: u32, e1: vec3<f32>, e2: vec3<f32>) -> vec2<f32> {
    let c = panels[i].center;
    let x = dot(c.xyz, e1);
    let y = dot(c.xyz, e2);
    let rho = sqrt(x * x + y * y);
    if (rho <= c.w * 1.02) {
        return vec2<f32>(0.0, 10.0);
    }
    return vec2<f32>(atan2(y, x), asin(c.w / rho) + 0.01);
}

// The candidates the ray can meet at orbital angle phi, and the angle at
// which that set next changes. Lets the march skip panel tests entirely
// while it is nowhere near a panel.
fn active_set(cands: u32, phi: f32, e1: vec3<f32>, e2: vec3<f32>) -> Active {
    var r: Active;
    r.mask = 0u;
    r.next = 1e9;
    let pw = phi - TAU * floor(phi / TAU);
    var m = cands;
    loop {
        if (m == 0u) {
            break;
        }
        let i = firstTrailingBit(m);
        m &= m - 1u;
        let arc = panel_arc(i, e1, e2);
        if (arc.y >= PI) {
            r.mask |= (1u << i);
        } else {
            // Widened by the largest step, which is taken before the next check.
            let lo = arc.x - arc.y - G.steps.z;
            let width = 2.0 * arc.y + G.steps.z;
            var rel = pw - lo;
            rel = rel - TAU * floor(rel / TAU);
            if (rel <= width) {
                r.mask |= (1u << i);
                r.next = min(r.next, phi + (width - rel));
            } else {
                r.next = min(r.next, phi + (TAU - rel));
            }
        }
    }
    return r;
}

fn bb(t: f32) -> vec3<f32> {
    let x = clamp((log(max(t, 1.0)) - BB_LOG_MIN) / (BB_LOG_MAX - BB_LOG_MIN), 0.0, 1.0);
    return textureSampleLevel(bb_lut, samp_clamp, vec2<f32>(x, 0.5), 0.0).rgb;
}

// Colour of a panel that is fading (in, or out at the horizon), which the
// tracer shades itself so that it can stay see-through.
fn see_through_color(i: u32, uv: vec2<f32>, g: f32, back: bool, foot: f32) -> vec3<f32> {
    let tex = panels[i].tex;
    let layer = i32(tex.z + 0.5);
    let uvc = clamp(uv, vec2<f32>(0.0), tex.xy);
    var c: vec3<f32>;
    if (tex.w < 0.5) {
        let size = f32(textureDimensions(win_tex).x);
        let lod = log2(max(foot * size * tex.x / (2.0 * panels[i].d1.w), 1.0));
        c = textureSampleLevel(win_tex, samp_clamp, uvc, layer, lod).rgb;
    } else {
        let size = f32(textureDimensions(card_tex).x);
        let lod = log2(max(foot * size * tex.x / (2.0 * panels[i].d1.w), 1.0));
        c = textureSampleLevel(card_tex, samp_clamp, uvc, layer, lod).rgb;
    }
    if (back) {
        let l = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
        c = vec3<f32>(l) * vec3<f32>(0.5, 0.56, 0.68) * 0.3;
    }
    return spectral_shift(c * G.extra.z, g);
}

fn inside_panel(a: f32, b: f32, p: Panel) -> bool {
    if (abs(a) > 1.0 || abs(b) > 1.0) {
        return false;
    }
    let hw = p.d1.w;
    let hh = p.d2.w;
    let rc = p.style.x;
    let q = vec2<f32>(abs(a) * hw - (hw - rc), abs(b) * hh - (hh - rc));
    if (q.x <= 0.0 || q.y <= 0.0) {
        return true;
    }
    return dot(q, q) <= rc * rc;
}

// Light from the thin disk where the ray crosses it at `p` (radius r).
// n_ph: direction the photon travels (towards the camera).
// plen: path length so far, used to pick a texture level of detail.
// Returns premultiplied emission (rgb) and opacity (a).
fn disk_emission(p: vec3<f32>, r: f32, n_ph: vec3<f32>, plen: f32, order: f32) -> vec4<f32> {
    let r_in = G.disk.x;
    let r_out = G.disk.y;
    let time = G.cam_up.w;

    // Circular-orbit speed seen by a static observer, Doppler and gravitational shift.
    let beta = clamp(sqrt(0.5 / max(r - 1.0, 0.05)), 0.0, 0.92);
    let vdir = normalize(vec3<f32>(-p.z, 0.0, p.x));
    let gamma = inverseSqrt(1.0 - beta * beta);
    let g_dop = 1.0 / (gamma * (1.0 - beta * dot(vdir, n_ph)));
    let g_grav = sqrt(max(1.0 - 1.0 / r, 1e-4)) * G.extra.x;
    let g = mix(1.0, g_dop, G.disk.w) * g_grav;

    // Turbulence carried round at the local Keplerian rate. Two copies of the
    // pattern restart half a period apart and are cross-faded, so the shear
    // of differential rotation never winds the texture up completely.
    let ang = atan2(p.z, p.x);
    let omega = 0.70710678 * pow(r, -1.5);
    let period = G.misc.w;
    let ph = time / period;
    let t1 = fract(ph);
    let t2 = fract(ph + 0.5);
    let w1 = 1.0 - abs(2.0 * t1 - 1.0);
    let w2 = 1.0 - w1;
    let norm = inverseSqrt(w1 * w1 + w2 * w2);
    let cyc1 = floor(ph);
    let cyc2 = floor(ph + 0.5);
    let o1 = fract(vec2<f32>(cyc1 * 0.61803399, cyc1 * 0.41421356));
    let o2 = fract(vec2<f32>(cyc2 * 0.61803399 + 0.5, cyc2 * 0.41421356 + 0.25));
    let lr = log(r) / TAU;
    let a1 = (ang - omega * t1 * period) / TAU;
    let a2 = (ang - omega * t2 * period) / TAU;

    // Log-polar mapping keeps features the same shape at every radius.
    let pix = G.extra.y / G.gbuf.z;
    let foot = plen * pix * inverseSqrt(max(abs(n_ph.y), 0.03));
    let texel = r * TAU / (3.0 * 1024.0);
    // Each extra half orbit squeezes the image about 23 times (e^pi), which
    // the path length alone does not show.
    let lod = clamp(log2(max(foot / texel, 1e-3)) + 4.5 * order, 0.0, 10.0);
    let lod_d = clamp(lod + 1.2224, 0.0, 10.0);

    let n1 = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(a1, lr) * 3.0 + o1, lod).rg;
    let n2 = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(a2, lr) * 3.0 + o2, lod).rg;
    let d1 = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(a1, lr) * 7.0 + o1.yx, lod_d).r;
    let d2 = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(a2, lr) * 7.0 + o2.yx, lod_d).r;
    let nb = (n1 * w1 + n2 * w2 - 0.5) * norm + 0.5;
    let nd = (d1 * w1 + d2 * w2 - 0.5) * norm + 0.5;

    let streak = clamp(nb.x, 0.0, 1.0);
    let clump = clamp(nb.y, 0.0, 1.0);
    let fine = clamp(nd, 0.0, 1.0);
    let fil = streak * 0.62 + fine * 0.38;

    // Radial temperature profile: thin disk, slightly softened at the ISCO.
    let x = r_in / r;
    let prof = pow(x, 2.6) * (1.0 - 0.92 * sqrt(x)) * 10.03;

    let edge_in = smoothstep(r_in * 0.985, r_in * 1.07, r);
    let edge_out = 1.0 - smoothstep(r_out * 0.42, r_out, r);
    let radial = clamp((r - r_in) / (r_out - r_in), 0.0, 1.0);
    let dens = edge_in * edge_out * (0.38 + 0.8 * clump) * (0.5 + 0.75 * fil);
    let alpha = clamp(dens * mix(1.05, 0.7, radial), 0.0, 0.97);

    let temp = G.disk.z * pow(max(prof, 1e-4), 0.25) * (0.9 + 0.2 * fil);
    let col = bb(temp * g);
    let bright = 0.3 + 1.6 * fil * fil;
    let lum = prof * bright * pow(max(g, 0.0), 3.0) * G.misc.z;
    return vec4<f32>(col * (lum * alpha), alpha);
}

// ---------------------------------------------------------------- quasar jets
//
// Two jets of plasma along the spin axis (y), launched just above the
// hole. Each is a tube whose radius grows with height: a narrow bright
// spine inside a limb-brightened sheath, streaked along the flow, with
// knots streaming outwards. Brightness falls with height; the bulk flow
// beams light forwards (Doppler), and gravity redshifts the base.
//
// The cross-section is a sum of Gaussians, so along any straight piece of
// a ray it integrates exactly (erf): the spine, far thinner than a pixel at
// a distance, never falls between samples.

const JET_LEN: f32 = 420.0;   // must match scene::JET_LEN
const JET_BETA: f32 = 0.6;    // bulk speed of the visible flow (units of c)
const JET_GAMMA: f32 = 1.25;  // its Lorentz factor
const JET_SHEATH: vec3<f32> = vec3<f32>(0.34, 0.47, 1.0);
const JET_SPINE: vec3<f32> = vec3<f32>(0.78, 0.86, 1.0);

fn jet_width(y: f32) -> f32 {
    return 0.32 + 0.045 * y + 0.26 * sqrt(y);
}

// Error function, absolute error below 2e-4 (Winitzki's approximation),
// accurate for tiny arguments too.
fn erf_approx(x: f32) -> f32 {
    let x2 = x * x;
    let t = x2 * (1.2732395 + 0.147 * x2) / (1.0 + 0.147 * x2);
    let m = select(1.0 - exp(-t), t * (1.0 - 0.5 * t), t < 1e-3);
    return sign(x) * sqrt(max(m, 0.0));
}

// Integral over x in [x0, x1] of exp(-(k x)^2), for k >= 0.
fn gauss_int(k: f32, x0: f32, x1: f32) -> f32 {
    let kk = max(k, 1e-12);
    return 0.88622693 * (erf_approx(kk * x1) - erf_approx(kk * x0)) / kk;
}

// How much of the jet is lit at height y: between tail and head of either
// episode, with a hot working surface at the head while it is launched.
fn jet_lit(y: f32) -> f32 {
    let a = smoothstep(G.jet.x, G.jet.x + 12.0, y) * (1.0 - smoothstep(G.jet.y - 14.0, G.jet.y, y));
    let b = smoothstep(G.jet.z, G.jet.z + 12.0, y) * (1.0 - smoothstep(G.jet.w - 14.0, G.jet.w, y));
    let d = (y - G.jet.y + 9.0) / 8.0;
    let head = G.jet2.z * 3.5 * exp(-d * d);
    return min(a + b, 1.0) * (1.0 + head);
}

// Jet light gathered along p0 + t d, t in [0, t_end] (d spans the whole
// piece; plen = path length at p0). Returns the light and the parameter t
// of the piece's closest approach to the axis, where it is concentrated.
fn jet_piece(p0: vec3<f32>, d: vec3<f32>, t_end: f32, plen: f32) -> vec4<f32> {
    let dd = max(d.x * d.x + d.z * d.z, 1e-12);
    let t_ax = -(p0.x * d.x + p0.z * d.z) / dd;
    let ts = clamp(t_ax, 0.0, t_end);
    let pc = p0 + d * ts;
    let y = abs(pc.y);
    if (y < 1.4 || y > JET_LEN) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }
    // Beyond 2.5 radii the profile is below 0.2% of its peak.
    let w = jet_width(y);
    let rc2 = pc.x * pc.x + pc.z * pc.z;
    if (rc2 > 6.25 * w * w) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }
    let lit = jet_lit(y) * smoothstep(1.4, 4.2, y) * (1.0 - smoothstep(JET_LEN * 0.55, JET_LEN, y));
    if (lit <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }

    // Closest approach of the whole line: rho^2(t) = rho_min^2 + (t - t_ax)^2 dd.
    let pa = p0 + d * t_ax;
    let q_min = (pa.x * pa.x + pa.z * pa.z) / (w * w);
    let k = sqrt(dd) / w;
    let x0 = -t_ax;
    let x1 = t_end - t_ax;
    let len = length(d);
    // Sheath exp(-q) - exp(-3q) is hollow (limb brightened); spine exp(-9q).
    let g1 = exp(-q_min) * gauss_int(k, x0, x1);
    let g3 = exp(-3.0 * q_min) * gauss_int(k * 1.7320508, x0, x1);
    let g9 = exp(-9.0 * q_min) * gauss_int(k * 3.0, x0, x1);

    // Streaks along the flow, mapped by height (moving outwards with the
    // plasma) and signed offset across the line of sight.
    let side = select(-1.0, 1.0, pc.y >= 0.0);
    let across = normalize(vec3<f32>(d.z, 0.0, -d.x) + vec3<f32>(1e-7, 0.0, 0.0));
    let sig = dot(pa, across) / w;
    let s = y - G.jet2.y * G.cam_up.w;
    let foot = (plen + ts * len) * G.extra.y / G.gbuf.z;
    let lod = log2(max(foot * 95.0 / w, 1.0));
    let fil = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(s * 0.0044 + side * 0.31, sig * 0.09 + side * 0.17), lod).r;
    let kn = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(s * 0.0056 + side * 0.53, sig * 0.02 + 0.5), lod).g;
    let knot = 0.45 + 5.0 * pow(clamp(kn * 1.3 - 0.3, 0.0, 1.0), 3.0);
    let streak = 0.25 + 1.6 * fil * fil;

    // Brightness along the jet, beaming by the outflow and gravitational redshift.
    let fall = pow(1.0 + y / 12.0, -1.15);
    let n_light = -d / max(len, 1e-6);
    let delta = 1.0 / (JET_GAMMA * (1.0 - JET_BETA * n_light.y * side));
    let r = length(pc);
    let g = mix(1.0, delta, G.disk.w) * sqrt(max(1.0 - 1.0 / r, 1e-4)) * G.extra.x;
    let amp = G.jet2.x * lit * fall * pow(g, 2.7) * len / w;
    let light = (JET_SHEATH * ((g1 - g3) * streak * 1.4) + JET_SPINE * (g9 * 2.2)) * (knot * amp);
    return vec4<f32>(light, ts);
}

fn ray_dir(px: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(px.x / G.res.z * 2.0 - 1.0, 1.0 - px.y / G.res.w * 2.0);
    let tan_half = G.cam_fwd.w;
    return normalize(G.cam_fwd.xyz
        + G.cam_right.xyz * (ndc.x * tan_half * G.cam_right.w)
        + G.cam_up.xyz * (ndc.y * tan_half));
}

fn trace_ray(dir: vec3<f32>) -> TraceOut {
    let cam = G.cam_pos.xyz;
    let r0 = length(cam);
    let e1 = cam / r0;
    let cos_psi = dot(dir, e1);
    let perp = dir - cos_psi * e1;
    var sin_psi = length(perp);
    var e2: vec3<f32>;
    if (sin_psi < 1e-6) {
        let helper = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(e1.x) > 0.9);
        e2 = normalize(cross(e1, helper));
        sin_psi = 1e-6;
    } else {
        e2 = perp / sin_psi;
    }

    var u = 1.0 / r0;
    var du = -u * cos_psi / sin_psi;
    var phi = 0.0;

    // Only panels cut by this ray's orbital plane can ever be hit.
    let lnorm = cross(e1, e2);
    let count = u32(G.gbuf.w);
    var cands = 0u;
    for (var i = 0u; i < count; i++) {
        let support = abs(dot(panels[i].ax.xyz, lnorm)) + abs(dot(panels[i].ay.xyz, lnorm)) + 1e-3;
        if (abs(dot(panels[i].center.xyz, lnorm)) <= support) {
            cands |= (1u << i);
        }
    }
    var act = active_set(cands, 0.0, e1, e2);

    // Can this ray come near the jets at all? They lie inside the cone
    // rho < 2.1 + 0.2 |y| (2.5 jet radii, see jet_piece), which a tilted orbital
    // plane meets only within r_jets of the hole. The ray gets no closer to
    // the hole than the camera if it heads outwards, else than (a lower bound
    // on) its periapsis.
    var r_jets = 0.0;
    if (JETS && G.jet2.x > 0.0) {
        let ny = abs(lnorm.y);
        let den = ny - 0.2 * sqrt(max(1.0 - ny * ny, 0.0));
        r_jets = select(1e9, 2.1 / den, den > 1e-3);
        let b_imp = r0 * sin_psi * inverseSqrt(max(1.0 - 1.0 / r0, 1e-4));
        let r_low = select(r0, max(b_imp - 1.2, 1.0), cos_psi < 0.0);
        if (r_low > r_jets) {
            r_jets = 0.0;
        }
    }

    let r_in = G.disk.x;
    let r_out = G.disk.y;
    let esc_u = G.look.w;

    var col = vec3<f32>(0.0);
    var trans = 1.0;
    var order = 0.0;
    // The first see-through (fading) panel passed, shaded after the march:
    // uv, signed g, panel index + 1 (0 = none), and its weight.
    var st_hit = vec4<f32>(0.0);
    var st_weight = 0.0;
    var st_foot = 0.0;
    var pos = cam;
    var fy = e1.y;
    var path = 0.0;
    var esc_dir = vec3<f32>(0.0);
    var res: TraceOut;
    res.attr = vec4<f32>(0.0);

    // After the ray escapes, the jets (which reach far beyond) are followed
    // along a few straight pieces, as extra iterations of this same loop so
    // that its jet code exists once.
    var straight = false;
    var piece = 0;
    var l_end = 0.0;
    for (var it = 0; it < MAX_STEPS + 6; it++) {
        // The piece of the ray whose jet light is gathered this iteration,
        // and what lies in front of it within the piece.
        var j_p0 = vec3<f32>(0.0);
        var j_d = vec3<f32>(0.0);
        var j_end = 1.0;
        var j_plen = 0.0;
        var j_w = vec4<f32>(trans, 2.0, 0.0, 0.0); // transmittance; disk t, alpha; panel alpha
        var j_tb = 2.0;
        var j_near = false;
        var stop = false;
        if (!straight) {
        if (it >= MAX_STEPS) {
            break;
        }
        if (phi >= act.next) {
            act = active_set(cands, phi, e1, e2);
        }
        let h = step_size(u, du);

        // RK4 for u'' = 1.5 u^2 - u
        let k1 = 1.5 * u * u - u;
        let u2 = u + 0.5 * h * du;
        let v2 = du + 0.5 * h * k1;
        let k2 = 1.5 * u2 * u2 - u2;
        let u3 = u + 0.5 * h * v2;
        let v3 = du + 0.5 * h * k2;
        let k3 = 1.5 * u3 * u3 - u3;
        let u4 = u + h * v3;
        let v4 = du + h * k3;
        let k4 = 1.5 * u4 * u4 - u4;
        let un = u + h / 6.0 * (du + 2.0 * v2 + 2.0 * v3 + v4);
        let dun = du + h / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4);
        let phin = phi + h;

        if (un >= 1.0) {
            break; // crossed the event horizon
        }

        let c = cos(phin);
        let s = sin(phin);
        let posn = (c * e1 + s * e2) / un;
        let fyn = c * e1.y + s * e2.y;
        let seg = posn - pos;
        let seg_len = length(seg);

        // Nearest panel crossed by this segment.
        var best_t = 2.0;
        var best_i = -1;
        var best_a = 0.0;
        var best_b = 0.0;
        var best_back = false;
        var m = act.mask;
        loop {
            if (m == 0u) {
                break;
            }
            let i = firstTrailingBit(m);
            m &= m - 1u;
            let pn = panels[i].normal;
            let s0 = dot(pn.xyz, pos) - pn.w;
            let s1 = dot(pn.xyz, posn) - pn.w;
            if (s0 * s1 <= 0.0 && s0 != s1) {
                let t = s0 / (s0 - s1);
                if (t < best_t) {
                    let q = pos + seg * t - panels[i].center.xyz;
                    let a = dot(q, panels[i].d1.xyz);
                    let b = dot(q, panels[i].d2.xyz);
                    if (inside_panel(a, b, panels[i])) {
                        best_t = t;
                        best_i = i32(i);
                        best_a = a;
                        best_b = b;
                        best_back = s0 < 0.0;
                    }
                }
            }
        }

        // What this segment meets: the nearest panel (at best_t) and the disk
        // plane (at tc). An opaque panel ends the ray and is shaded by the
        // composite pass at full resolution; a fading one is see-through,
        // shaded here, and the ray goes on.
        var fade = 1.0;
        if (best_i >= 0) {
            fade = panels[u32(best_i)].style.y;
        }
        let see_through = fade < 0.99;
        var tc = 2.0;
        if (fy * fyn < 0.0) {
            tc = fy / (fy - fyn);
        }
        var dem = vec4<f32>(0.0);
        if (tc <= 1.0 && (tc < best_t || see_through)) {
            let t2 = tc * tc;
            let t3 = t2 * tc;
            let uc = (2.0 * t3 - 3.0 * t2 + 1.0) * u + (t3 - 2.0 * t2 + tc) * h * du
                + (-2.0 * t3 + 3.0 * t2) * un + (t3 - t2) * h * dun;
            let rc = 1.0 / uc;
            if (rc > r_in * 0.985 && rc < r_out) {
                let phic = phi + h * tc;
                let cc = cos(phic);
                let sc = sin(phic);
                let radial = cc * e1 + sc * e2;
                let duc = mix(du, dun, tc);
                let tang = (-sc * e1 + cc * e2) * uc - radial * duc;
                dem = disk_emission(radial * rc, rc, -normalize(tang), path + seg_len * tc, order);
            }
        }
        if (tc <= 1.0) {
            order += 1.0;
        }

        var pem_a = 0.0;
        if (best_i >= 0) {
            let pi = u32(best_i);
            let hit = pos + seg * best_t;
            let rh = length(hit);
            let n_ph = -seg / max(seg_len, 1e-6);
            let beta = panels[pi].vel.xyz;
            let gamma = inverseSqrt(max(1.0 - dot(beta, beta), 1e-3));
            let g_dop = 1.0 / (gamma * (1.0 - dot(beta, n_ph)));
            let g_grav = sqrt(max(1.0 - 1.0 / rh, 0.0)) * G.extra.x;
            let g = clamp(g_dop * g_grav * panels[pi].style.z, 0.0, 4.0) + 1e-4;
            var a = best_a;
            if (best_back) {
                a = -a; // seen from behind: mirrored
            }
            let uv = vec2<f32>((a * 0.5 + 0.5) * panels[pi].tex.x, (0.5 - best_b * 0.5) * panels[pi].tex.y);
            if (see_through) {
                pem_a = fade;
                if (st_hit.w == 0.0) {
                    st_hit = vec4<f32>(uv, select(g, -g, best_back), 1.0 + f32(pi));
                    st_foot = (path + seg_len * best_t) * G.extra.y / G.gbuf.z;
                    // Its weight is the transmittance in front of it, set below.
                    st_weight = -1.0;
                }
            } else {
                res.attr = vec4<f32>(uv, select(g, -g, best_back), 2.0 + f32(pi));
            }
        }

        j_near = JETS && max(u, un) * r_jets > 0.97;
        j_p0 = pos;
        j_d = seg;
        j_end = select(1.0, best_t, best_i >= 0 && !see_through);
        j_plen = path;
        j_w = vec4<f32>(trans, tc, dem.a, pem_a);
        j_tb = best_t;

        // Composite what was met, front to back.
        if (tc < best_t) {
            col += trans * dem.rgb;
            trans *= 1.0 - dem.a;
        }
        if (st_weight < 0.0) {
            st_weight = trans * pem_a;
        }
        trans *= 1.0 - pem_a;
        if (tc >= best_t) {
            col += trans * dem.rgb;
            trans *= 1.0 - dem.a;
        }
        if (best_i >= 0 && !see_through) {
            stop = true;
        } else if (trans < 0.004) {
            stop = true; // the disk is opaque here
        } else {
        path += seg_len;
        u = un;
        du = dun;
        phi = phin;
        pos = posn;
        fy = fyn;

        if (u < esc_u && du < 0.0) {
            // Past everything and receding: finish the orbit analytically.
            let phi_inf = phi + tail_angle(u, du);
            let dir_inf = cos(phi_inf) * e1 + sin(phi_inf) * e2;
            res.attr = vec4<f32>(dir_inf, 1.0);
            // The jets reach far beyond: from here on light runs almost
            // straight, between its current and its final direction.
            let cc = cos(phi);
            let sc = sin(phi);
            let tang = normalize((-sc * e1 + cc * e2) * u - (cc * e1 + sc * e2) * du);
            esc_dir = normalize(tang + dir_inf);
            if (JETS && u * r_jets > 0.97) {
                straight = true;
                let bq = dot(pos, esc_dir);
                let cq = dot(pos, pos) - JET_LEN * JET_LEN * 1.1;
                l_end = max(-bq + sqrt(max(bq * bq - cq, 0.0)), 0.0);
            } else {
                stop = true;
            }
        }
        }
        } else {
            // Straight on from the escape point, in pieces that grow with
            // distance (as the jets widen).
            let f0 = f32(piece) / 6.0;
            let f1 = f32(piece + 1) / 6.0;
            let l0 = l_end * f0 * f0;
            let l1 = l_end * f1 * f1;
            j_p0 = pos + esc_dir * l0;
            j_d = esc_dir * (l1 - l0);
            j_plen = path + l0;
            j_near = true;
            piece += 1;
            stop = piece >= 6;
        }

        // Jet light along this piece: optically thin, it only adds light,
        // dimmed by whatever of the piece lies in front of it. A cheap test
        // against the jets' bounding cone first.
        if (j_near) {
            let dd = max(j_d.x * j_d.x + j_d.z * j_d.z, 1e-12);
            let ts = clamp(-(j_p0.x * j_d.x + j_p0.z * j_d.z) / dd, 0.0, j_end);
            let pc = j_p0 + j_d * ts;
            let yc = abs(pc.y);
            let rb = 2.1 + 0.2 * yc;
            if (yc >= 1.4 && yc <= JET_LEN && pc.x * pc.x + pc.z * pc.z < rb * rb) {
                let jl = jet_piece(j_p0, j_d, j_end, j_plen);
                var wj = j_w.x;
                if (jl.w > j_w.y) {
                    wj *= 1.0 - j_w.z;
                }
                if (jl.w > j_tb) {
                    wj *= 1.0 - j_w.w;
                }
                col += wj * jl.rgb;
            }
        }
        if (stop) {
            break;
        }
    }

    if (st_hit.w > 0.5) {
        let pi = u32(st_hit.w - 1.0);
        col += st_weight * see_through_color(pi, st_hit.xy, abs(st_hit.z), st_hit.z < 0.0, st_foot);
    }
    res.emis = vec4<f32>(col, trans);
    return res;
}

// Rays close to the critical impact parameter (b = 1.5 sqrt(3) = 2.598)
// wind round the hole and form the thin photon rings, far thinner than a
// pixel at normal zoom. There the emission becomes the mean of five rays:
// this pass writes a fifth of the centre ray's, and a second draw scissored
// to the ring adds four more rays as separate instances (so they run in
// parallel), each a fifth. What the centre ray hit still describes the
// pixel. (Band limits must match RING_B in render.rs.)
const RING_B0: f32 = 2.56;
const RING_B1: f32 = 2.84;

fn in_ring(dir: vec3<f32>) -> bool {
    let u0 = 1.0 / G.cam_pos.w;
    let c = dot(dir, G.cam_pos.xyz) * u0;
    let b = inverseSqrt(max(u0 * u0 / max(1.0 - c * c, 1e-8) - u0 * u0 * u0, 1e-12));
    return b >= RING_B0 && b <= RING_B1;
}

@fragment
fn fs_trace(@builtin(position) frag: vec4<f32>) -> TraceOut {
    let dir = ray_dir(frag.xy);
    var res = trace_ray(dir);
    if (G.ring.x > 0.5 && in_ring(dir)) {
        res.emis *= 0.2;
    }
    return res;
}

@fragment
fn fs_trace_ring(in: VsOut) -> TraceOut {
    if (!in_ring(ray_dir(in.pos.xy))) {
        discard;
    }
    let k = in.inst;
    let o = vec2<f32>(select(0.125, -0.125, k >= 2u), select(0.375, -0.375, k >= 2u));
    let off = select(o, vec2<f32>(o.y, -o.x), (k & 1u) == 1u);
    var res: TraceOut;
    res.emis = trace_ray(ray_dir(in.pos.xy + off)).emis * 0.2;
    res.attr = vec4<f32>(0.0);
    return res;
}
