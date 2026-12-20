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
@group(0) @binding(8) var orbit_tex: texture_2d<f32>;
@group(0) @binding(9) var<storage, read> orbit_meta: array<vec4<f32>>;

// Which panels each plane through the camera and the hole cuts, binned by
// the plane's angle round that axis (see plane_bins in render.rs): a ray
// reads its orbital plane's bin instead of testing every panel; and the
// table tracer, where in its plane it can meet each (see arcs.wgsl).
@group(0) @binding(10) var<storage, read> plane_bins: PlaneBins;
@group(0) @binding(11) var<storage, read> plane_arcs: array<vec4<f32>>;

// The ray's plane bin, and 1 if the ray heads the other way round from the
// bin's direction (its angles are then the bin's mirrored).
fn plane_bin(e2: vec3<f32>) -> vec2<u32> {
    let chi = atan2(dot(e2, plane_bins.a2.xyz), dot(e2, plane_bins.a1.xyz)) / PI;
    let bin = min(u32((chi - floor(chi)) * f32(PLANE_BINS)), PLANE_BINS - 1u);
    return vec2<u32>(bin, select(0u, 1u, chi < 0.0 || chi >= 1.0));
}

fn candidates(e2: vec3<f32>) -> u32 {
    return plane_bins.bins[plane_bin(e2).x];
}

struct TraceOut {
    @location(0) emis: vec4<f32>,
    @location(1) attr: vec4<f32>,
};

const MAX_STEPS: i32 = 400;

// Set per pipeline: whether this tracer draws the quasar jets at all. The
// renderer gives columns of the screen whose rays cannot come near the jets
// (see jet_strip in render.rs) to a lean tracer without them.
override JETS: bool = true;
// Whether this tracer draws the quasar's disk. The quiet black hole gets a
// tracer without it.
override QDISK: bool = true;
// Whether rays are looked up in the orbit table (trace_lut) rather than
// integrated step by step (trace_march, which the jets need).
override LUT: bool = false;

// Step in orbital angle: grows with distance (light bends little far out),
// bounded so that one step never covers more than steps.w * r of path.
fn step_size(u: f32, du: f32) -> f32 {
    let hm = clamp(G.steps.y / u, G.steps.x, G.steps.z);
    return min(hm, G.steps.w * u * inverseSqrt(u * u + du * du));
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

// ---------------------------------------------------------------- quasar disk
//
// Fed hard, the disk swells far out: white-hot inside, then golden spiral
// arms with dark lanes of dust between them, cooling to a dusky rim and a
// haze of dust beyond, which shines in the centre's light. Its own light
// falls off far slower than the quiet disk's. The arms are trailing
// logarithmic spirals that turn as one rigid pattern while the gas streams
// through them at its own orbital speed.

const QD_OUT: f32 = 70.0;      // outer radius of its dust (must match scene::QDISK_OUT)
const QD_FRONT: f32 = 8.0;     // width of the edge of its lit part (scene::QDISK_FRONT)
const QD_T: f32 = 4800.0;      // temperature scale (K)
const QD_GAIN: f32 = 5.5;
// Colour of the centre's light scattered by the outer disk's dust, forwards
// and backwards (luminance 1).
const QD_DUST_FWD: vec3<f32> = vec3<f32>(1.6, 0.85, 0.62);
const QD_DUST_BACK: vec3<f32> = vec3<f32>(2.9, 0.5, 0.38);

// The quasar disk's light at p (radius r, azimuth ang, lr = ln(r) / TAU),
// with frequency shift g, the turbulence of the quiet disk (fil, clump), its
// texture level and texel size, and the photon's direction.
fn quasar_disk(p: vec3<f32>, r: f32, ang: f32, lr: f32, g: f32, fil: f32, clump: f32, lod: f32, texel: f32, n_ph: vec3<f32>) -> vec4<f32> {
    // Temperature falls as r^-0.55, brightness as r^-1.8.
    let x = G.disk.x / r;
    let prof = pow(x, 2.2) * (1.0 - 0.92 * sqrt(x)) * 9.22;

    // Arms: trailing spirals of 2 and of 5 arms (pitch about 9 and 16
    // degrees) beating against each other, bent by slow noise in the frame
    // that turns with them, and faded to their mean where a pixel spans
    // much of one.
    let ang_p = ang - G.qdisk.z;
    let wn = textureSampleLevel(noise_tex, samp_repeat, vec2<f32>(ang_p / TAU + 0.31, lr + 0.77), max(lod - 1.585, 4.0)).g;
    let lnr = log(r);
    let warp = 5.0 * wn;
    let spread = texel * exp2(lod) * 17.0 / r;
    let arm = 0.5 + (0.3 * cos(2.0 * ang_p + 13.0 * lnr + warp) + 0.2 * cos(5.0 * ang_p + 17.0 * lnr + 1.3 * warp))
        * exp(-0.5 * spread * spread);
    let band = smoothstep(0.2, 0.85, arm);

    // Opaque out to about r = 50 (the more so the more slanted the view
    // through it), then a haze of dust thinning out to a ragged edge.
    let rr = r * (1.0 + 0.3 * (clump - 0.5));
    let edge_in = smoothstep(G.disk.x * 0.985, G.disk.x * 1.07, r);
    let rim = 1.0 - smoothstep(QD_OUT * 0.45, QD_OUT, rr);
    let dens = edge_in * rim * rim * (0.7 + 0.5 * clump) * (0.8 + 0.4 * fil);
    let alpha = min(1.0 - exp(-8.0 * dens / max(abs(n_ph.y), 0.06)), 0.9995);

    // Its own light dies out in the outer disk; the lanes between the arms
    // are dimmer and cooler, dusky red.
    let fade = 1.0 - smoothstep(QD_OUT * 0.15, QD_OUT * 0.75, rr);
    let temp = max(QD_T * pow(max(prof, 1e-4), 0.25) * (0.9 + 0.2 * fil) * mix(0.62, 1.0, band), 1900.0);
    let bright = (0.25 + 1.7 * fil * fil) * (0.4 + 1.0 * clump) * mix(0.3, 1.45, band) * fade;
    let own = bb(temp * g) * (pow(max(prof, 1e-4), 0.82) * bright * QD_GAIN * pow(max(g, 0.0), 3.0));
    // Out there the dust shines instead, in the centre's light scattered
    // mostly forwards (Henyey-Greenstein, g = 0.5, plus a little evenly):
    // pale on the near side, dusky red on the far side.
    let cs = dot(p, n_ph) / r;
    let hg = 0.25 + 0.75 * pow(1.25 - cs, -1.5);
    let dust = mix(QD_DUST_BACK, QD_DUST_FWD, smoothstep(-0.5, 0.6, cs))
        * (0.12 * hg * smoothstep(28.0, 62.0, r) * (0.6 + 0.8 * clump));
    return vec4<f32>((own + dust) * alpha, alpha);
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
    var res = vec4<f32>(col * (lum * alpha), alpha);
    if (QDISK) {
        // The quasar's disk is lit out to a front that moves out as the hole
        // starts feeding hard, and back in as it stops.
        let ql = 1.0 - smoothstep(G.qdisk.x - QD_FRONT, G.qdisk.x, r);
        if (ql > 0.0) {
            res = mix(res, quasar_disk(p, r, ang, lr, g, fil, clump, lod, texel, n_ph), ql);
        }
    }
    return res;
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
const JET_SHEATH: vec3<f32> = vec3<f32>(0.72, 0.62, 1.0);
const JET_SPINE: vec3<f32> = vec3<f32>(0.9, 0.94, 1.0);
// The jets lie inside the cone rho < JET_CONE_A + JET_CONE_B |y|, which
// holds 2.55 jet radii at every height (must match render.rs).
const JET_CONE_A: f32 = 3.5;
const JET_CONE_B: f32 = 0.058;

// Radius of a jet at height y: tightly collimated, opening by about 2 degrees.
fn jet_width(y: f32) -> f32 {
    return 0.35 + 0.02 * y + 0.1 * sqrt(y);
}

// Error function, absolute error below 5e-4 (Abramowitz & Stegun 7.1.27:
// one reciprocal, no exp or sqrt), linear for tiny arguments, where the
// formula would cancel.
fn erf_approx(x: f32) -> f32 {
    let a = abs(x);
    let p = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    let p2 = p * p;
    let e = select(1.0 - 1.0 / (p2 * p2), 1.1283792 * a, a < 0.01);
    return select(e, -e, x < 0.0);
}

// Integral over x in [x0, x1] of exp(-(k x)^2), for k >= 0.
fn gauss_int(k: f32, x0: f32, x1: f32) -> f32 {
    let kk = max(k, 1e-12);
    return 0.88622693 * (erf_approx(kk * x1) - erf_approx(kk * x0)) / kk;
}

// How much of the jet is lit at height y: between tail and head of any
// episode, with a hot working surface at the head while it is launched.
fn jet_lit(y: f32) -> f32 {
    let a = smoothstep(G.jet.x, G.jet.x + 12.0, y) * (1.0 - smoothstep(G.jet.y - 14.0, G.jet.y, y));
    let b = smoothstep(G.jet.z, G.jet.z + 12.0, y) * (1.0 - smoothstep(G.jet.w - 14.0, G.jet.w, y));
    let c = smoothstep(G.jet3.x, G.jet3.x + 12.0, y) * (1.0 - smoothstep(G.jet3.y - 14.0, G.jet3.y, y));
    let d = (y - G.jet.y + 9.0) / 8.0;
    let head = G.jet2.z * 3.5 * exp(-d * d);
    return min(a + b + c, 1.0) * (1.0 + head);
}

// Jet light gathered along p0 + t d, t in [0, t_end] (d spans the whole
// piece; plen = path length at p0). Returns the light and the parameter t
// around which it is concentrated.
fn jet_piece(p0: vec3<f32>, d: vec3<f32>, t_end: f32, plen: f32) -> vec4<f32> {
    let dd = max(d.x * d.x + d.z * d.z, 1e-12);
    let t_ax = -(p0.x * d.x + p0.z * d.z) / dd;
    // The light of a crossing spreads over about sig_t around the closest
    // approach t_ax. Evaluated no nearer the piece's ends than that, the
    // point moves smoothly from ray to ray even for pieces that run along
    // the jet (at one end, they would show in bands).
    let y0 = abs(p0.y + d.y * clamp(t_ax, 0.0, t_end));
    let sig_t = 0.56 * jet_width(min(y0, JET_LEN)) * inverseSqrt(dd);
    let ts = clamp(t_ax, min(sig_t, 0.5 * t_end), max(t_end - sig_t, 0.5 * t_end));
    let pc = p0 + d * ts;
    let y = abs(pc.y);
    if (y < 1.4 || y > JET_LEN) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }
    // A spine thinner than a pixel would flicker as it moves: each part of
    // the profile is widened to the pixel's footprint, keeping its light.
    // v1, v3, v6: squared radii of exp(-q), exp(-3q), exp(-6q) so widened.
    let w = jet_width(y);
    let w2 = w * w;
    let len = length(d);
    let dist = plen + ts * len;
    let foot = dist * G.extra.y / G.gbuf.z;
    let f2 = 0.25 * foot * foot;
    let v1 = w2 + f2;
    // Beyond 2.5 radii the profile is below 0.2% of its peak.
    let rc2 = pc.x * pc.x + pc.z * pc.z;
    if (rc2 > 6.25 * v1) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }
    let lit = jet_lit(y) * smoothstep(1.4, 4.2, y) * (1.0 - smoothstep(JET_LEN * 0.55, JET_LEN, y));
    if (lit <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, ts);
    }

    // Closest approach of the whole line: rho^2(t) = rho_min^2 + (t - t_ax)^2 dd.
    let pa = p0 + d * t_ax;
    let rho2 = pa.x * pa.x + pa.z * pa.z;
    let sdd = sqrt(dd);
    let x0 = -t_ax;
    let x1 = t_end - t_ax;
    let v3 = w2 / 3.0 + f2;
    let v6 = w2 / 6.0 + f2;
    // Sheath exp(-q) - exp(-3q) is hollow (limb brightened); spine exp(-6q).
    let g1 = (w2 / v1) * exp(-rho2 / v1) * gauss_int(sdd * inverseSqrt(v1), x0, x1);
    let g3 = (w2 / (3.0 * v3)) * exp(-rho2 / v3) * gauss_int(sdd * inverseSqrt(v3), x0, x1);
    let g6 = (w2 / (6.0 * v6)) * exp(-rho2 / v6) * gauss_int(sdd * inverseSqrt(v6), x0, x1);

    // Streaks along the flow, mapped by height (moving outwards with the
    // plasma) and signed offset across the line of sight.
    let side = select(-1.0, 1.0, pc.y >= 0.0);
    let across = normalize(vec3<f32>(d.z, 0.0, -d.x) + vec3<f32>(1e-7, 0.0, 0.0));
    let sig = dot(pa, across) / w;
    // The pattern is seen as it was when the light left it, a path length
    // ago: knots coming our way seem to outrun light, receding ones crawl.
    let s = y - G.jet2.y * (G.cam_up.w - dist);
    // Mip level: the pixel's footprint across the jet; and where a crossing
    // spreads over several pieces (which happens running along the jet),
    // the stretch of the pattern between their samples (1024-texel noise).
    let ext = abs(d.y) * t_end * clamp(4.3 * sig_t / t_end - 1.0, 0.0, 1.0);
    let lod = log2(max(max(foot * 95.0 / w, ext * 5.7), 1.0));
    // Filaments vary across the jet; knots span its width.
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
    let light = (JET_SHEATH * ((g1 - g3) * streak * 1.6) + JET_SPINE * (g6 * 7.0)) * (knot * amp);
    return vec4<f32>(light, ts);
}

fn ray_dir(px: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(px.x / G.res.z * 2.0 - 1.0, 1.0 - px.y / G.res.w * 2.0);
    let tan_half = G.cam_fwd.w;
    return normalize(G.cam_fwd.xyz
        + G.cam_right.xyz * (ndc.x * tan_half * G.cam_right.w)
        + G.cam_up.xyz * (ndc.y * tan_half));
}

fn trace_march(dir: vec3<f32>) -> TraceOut {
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
    let cands = candidates(e2);
    var act = active_set(cands, 0.0, e1, e2);

    // Can this ray come near the jets at all? They lie inside the cone
    // rho < JET_CONE_A + JET_CONE_B |y|, which a tilted orbital plane meets
    // only within r_jets of the hole. The ray gets no closer to the hole than
    // the camera if it heads outwards, else than (a lower bound on) its
    // periapsis.
    var r_jets = 0.0;
    if (JETS && G.jet2.x > 0.0) {
        let ny = abs(lnorm.y);
        let den = ny - JET_CONE_B * sqrt(max(1.0 - ny * ny, 0.0));
        r_jets = select(1e9, JET_CONE_A / den, den > 1e-3);
        let b_imp = r0 * sin_psi * inverseSqrt(max(1.0 - 1.0 / r0, 1e-4));
        let r_low = select(r0, max(b_imp - 1.2, 1.0), cos_psi < 0.0);
        if (r_low > r_jets) {
            r_jets = 0.0;
        }
    }

    let r_in = G.disk.x;
    let r_out = G.qdisk.y;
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
    var res: TraceOut;
    res.attr = vec4<f32>(0.0);

    for (var it = 0; it < MAX_STEPS; it++) {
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

        // Jet light along this segment: optically thin, it only adds light,
        // dimmed by whatever of the segment lies in front of it. First a cheap
        // test against the jets' bounding cone rho < A + B |y|, i.e.
        // sin(theta) < A u + B |cos(theta)| (theta from the axis):
        // along the step |cos(theta)| (= |fy|) exceeds its larger end value
        // by at most h^2 / 8, and u its larger end value little (a 5% margin,
        // which also covers the chord's sagitta). The jets start at |y| = 1.4.
        let f_max = min(max(abs(fy), abs(fyn)) + 0.125 * h * h, 1.0);
        if (JETS && sqrt(1.0 - f_max * f_max) < (JET_CONE_A * 1.05) * max(u, un) + JET_CONE_B * f_max && f_max > 1.3 * min(u, un)) {
            let jl = jet_piece(pos, seg, select(1.0, best_t, best_i >= 0 && !see_through), path);
            var wj = trans;
            if (jl.w > tc) {
                wj *= 1.0 - dem.a;
            }
            if (jl.w > best_t) {
                wj *= 1.0 - pem_a;
            }
            col += wj * jl.rgb;
        }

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
            break;
        }
        if (trans < 0.004) {
            break; // the disk is opaque here
        }
        path += seg_len;
        u = un;
        du = dun;
        phi = phin;
        pos = posn;
        fy = fyn;

        // Past everything and receding: finish the orbit analytically. Rays
        // that may still meet the jets, which reach far beyond, march on
        // until they are past them.
        if (u < esc_u && du < -ESC_SLOPE * u && !(JETS && u * r_jets > 0.97 && u * (JET_LEN * 1.05) > 1.0)) {
            let phi_inf = phi + tail_angle(u, du);
            let dir_inf = cos(phi_inf) * e1 + sin(phi_inf) * e2;
            res.attr = vec4<f32>(dir_inf, 1.0);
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

// ---------------------------------------------------------------- orbit table

// Bracketing a panel crossing needs far coarser steps than following the
// orbit did: the crossing itself is then found on the orbit exactly.
const PANEL_STEP_GROW: f32 = 4.0;

// The ray's orbit, between two rows of the table: weight w of the second,
// the rows' end angles, and the ray's own end, fate (0 horizon, 1 leaves,
// 2 still winding) and direction at infinity (orbital angle).

struct Orbit {
    j0: i32,
    j1: i32,
    w: f32,
    stop0: f32,
    stop1: f32,
    stop: f32,
    fate: f32,
    phi_inf: f32,
    // 1 / its closest approach to the hole.
    u_max: f32,
};

// The ray's rows, from the sine and cosine of its angle psi to the direction
// of the hole.
fn orbit_for(sin_psi: f32, cos_psi: f32) -> Orbit {
    let last = f32(ORBIT_ROWS - 1u);
    let c = G.orbit.z;
    let s = G.orbit.w;
    let x = atan2(sin_psi * c - cos_psi * s, cos_psi * c + sin_psi * s);
    let row = clamp((orbit_map(x) - G.orbit.x) * G.orbit.y, 0.0, last);
    let j0 = min(floor(row), last - 1.0);
    var o: Orbit;
    o.j0 = i32(j0);
    o.j1 = o.j0 + 1;
    o.w = row - j0;
    let m0 = orbit_meta[o.j0];
    let m1 = orbit_meta[o.j1];
    if (m0.y != m1.y) {
        // Rows on either side of the critical angle (a tiny fraction of a
        // pixel apart): the nearer one alone.
        var m = m0;
        if (o.w > 0.5) {
            m = m1;
            o.j0 = o.j1;
        } else {
            o.j1 = o.j0;
        }
        o.w = 0.0;
        o.stop0 = m.x;
        o.stop1 = m.x;
        o.stop = m.x;
        o.fate = m.y;
        o.phi_inf = m.z;
        o.u_max = m.w;
        return o;
    }
    o.stop0 = m0.x;
    o.stop1 = m1.x;
    o.stop = mix(m0.x, m1.x, o.w);
    o.fate = m0.y;
    o.phi_inf = mix(m0.z, m1.z, o.w);
    o.u_max = max(m0.w, m1.w);
    return o;
}

// u, u' and path length on row j at angle phi (0 <= phi <= stop), by cubic
// Hermite interpolation between the row's samples.
fn orbit_row_at(j: i32, phi: f32, stop: f32) -> vec3<f32> {
    if (stop <= 0.0) {
        return textureLoad(orbit_tex, vec2<i32>(0, j), 0).xyz;
    }
    let n = f32(ORBIT_COLS - 1u);
    let t = clamp(phi / stop, 0.0, 1.0) * n;
    let k = min(floor(t), n - 1.0);
    let f = t - k;
    let a = textureLoad(orbit_tex, vec2<i32>(i32(k), j), 0);
    let b = textureLoad(orbit_tex, vec2<i32>(i32(k) + 1, j), 0);
    let h = stop / n;
    let f2 = f * f;
    let f3 = f2 * f;
    let u = (2.0 * f3 - 3.0 * f2 + 1.0) * a.x + (f3 - 2.0 * f2 + f) * h * a.y
        + (3.0 * f2 - 2.0 * f3) * b.x + (f3 - f2) * h * b.y;
    let du = (6.0 * f2 - 6.0 * f) / h * (a.x - b.x) + (3.0 * f2 - 4.0 * f + 1.0) * a.y + (3.0 * f2 - 2.0 * f) * b.y;
    return vec3<f32>(max(u, 1e-6), du, mix(a.z, b.z, f));
}

// The ray's u, u' and path length at angle phi (0 <= phi <= its end), from
// its two rows. Near the critical angle a row's orbit is its neighbour's
// with a little more or less time spent winding round the hole: so the rows
// are read at the same angle from the start while the orbit comes in, and
// at the same angle from their ends while it leaves.
fn orbit_at(o: Orbit, phi: f32) -> vec3<f32> {
    let t = smoothstep(0.35, 0.65, phi / max(o.stop, 1e-6));
    let a = orbit_row_at(o.j0, phi + t * (o.stop0 - o.stop), o.stop0);
    if (o.w == 0.0) {
        return a;
    }
    let b = orbit_row_at(o.j1, phi + t * (o.stop1 - o.stop), o.stop1);
    return mix(a, b, o.w);
}

// The same from the nearer row alone: half the reads, a hair rougher, for
// bracketing panel crossings (whose arcs have room to spare for it).
fn orbit_near(o: Orbit, phi: f32) -> vec3<f32> {
    let t = smoothstep(0.35, 0.65, phi / max(o.stop, 1e-6));
    if (o.w < 0.5) {
        return orbit_row_at(o.j0, phi + t * (o.stop0 - o.stop), o.stop0);
    }
    return orbit_row_at(o.j1, phi + t * (o.stop1 - o.stop), o.stop1);
}

// The ray traced through the orbit table: where it crosses the disk, which
// panel it meets first and where it ends are found directly, without
// following it round step by step. Matches trace_march (without the jets).
fn trace_lut(dir: vec3<f32>) -> TraceOut {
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
    let ob = orbit_for(sin_psi, -cos_psi);

    // Panels: only those cut by this ray's orbital plane can be met, and
    // only where the orbit passes them (their arcs, every turn). Each is
    // followed through its arcs in steps, as the march would, but only
    // there. Found: the nearest opaque panel (the ray ends there) and the
    // nearest see-through (fading) one in front of it.
    let lnorm = cross(e1, e2);
    let pb = plane_bin(e2);
    let cands = plane_bins.bins[pb.x];
    var end_phi = ob.stop;
    var hit = vec4<f32>(0.0);
    var st_phi = 1e9;
    var st = vec4<f32>(0.0);
    var st_foot = 0.0;
    var m = cands;
    loop {
        if (m == 0u) {
            break;
        }
        let i = firstTrailingBit(m);
        m &= m - 1u;
        let see = panels[i].style.y < 0.99;
        var cut = plane_arcs[pb.x * ARC_PANELS + i];
        if (cut.y < -1.5) {
            cut = panel_cut(panels[i], lnorm, e1, e2);
        } else if (pb.y != 0u && cut.y < PI) {
            cut.x = -cut.x - cut.y;
        }
        // Missed in this plane, or all of it nearer the hole than the ray
        // ever comes.
        if (cut.y < 0.0 || cut.z * ob.u_max < 0.99) {
            continue;
        }
        var lo = 0.0;
        var width = 1e9;
        if (cut.y < PI) {
            width = cut.y;
            lo = cut.x - TAU * floor(cut.x / TAU);
            if (lo + width > TAU) {
                lo -= TAU; // the arc around phi = 0 comes first
            }
        }
        let pn = panels[i].normal;
        var found = false;
        // (Every loop here is bounded, whatever the table holds.)
        for (var turn = 0; turn < 8; turn++) {
            let limit = select(end_phi, min(end_phi, st_phi), see);
            let a = max(lo, 0.0);
            let b = min(lo + width, limit);
            if (a >= limit) {
                break;
            }
            if (b > a) {
                var phi = a;
                var o = orbit_near(ob, phi);
                var pos = (cos(phi) * e1 + sin(phi) * e2) / o.x;
                var s0 = dot(pn.xyz, pos) - pn.w;
                for (var it = 0; it < 512; it++) {
                    if (phi >= b) {
                        break;
                    }
                    let phin = min(phi + PANEL_STEP_GROW * step_size(o.x, o.y), b);
                    let on = orbit_near(ob, phin);
                    let posn = (cos(phin) * e1 + sin(phin) * e2) / on.x;
                    let s1 = dot(pn.xyz, posn) - pn.w;
                    if (s0 * s1 <= 0.0 && s0 != s1) {
                        // The step's chord brackets the crossing. A straight
                        // ray would meet the panel exactly where the chord
                        // does; a bent one, at the orbit's point in the
                        // direction of that chord point. A new chord from
                        // there to the side still across, and again: the
                        // crossing on the orbit itself, not on the chord,
                        // which sags off it by up to a pixel.
                        var p0 = pos;
                        var f0 = s0;
                        var p1 = posn;
                        var f1 = s1;
                        var ph = phi;
                        var oh = o;
                        var radial = cos(phi) * e1 + sin(phi) * e2;
                        var at = pos;
                        for (var k = 0; k < 2; k++) {
                            let q = mix(p0, p1, f0 / (f0 - f1));
                            var d = atan2(dot(q, e2), dot(q, e1)) - phi;
                            d -= TAU * round(d / TAU);
                            ph = clamp(phi + d, phi, phin);
                            oh = orbit_at(ob, ph);
                            radial = cos(ph) * e1 + sin(ph) * e2;
                            at = radial / oh.x;
                            let fh = dot(pn.xyz, at) - pn.w;
                            if ((fh < 0.0) == (f0 < 0.0)) {
                                p0 = at;
                                f0 = fh;
                            } else {
                                p1 = at;
                                f1 = fh;
                            }
                            if (f0 == f1) {
                                break;
                            }
                        }
                        let q = at - panels[i].center.xyz;
                        let pa = dot(q, panels[i].d1.xyz);
                        let pb = dot(q, panels[i].d2.xyz);
                        if (inside_panel(pa, pb, panels[i])) {
                            let rh = 1.0 / oh.x;
                            let tang = (-sin(ph) * e1 + cos(ph) * e2) * oh.x - radial * oh.y;
                            let n_ph = -normalize(tang);
                            let beta = panels[i].vel.xyz;
                            let gamma = inverseSqrt(max(1.0 - dot(beta, beta), 1e-3));
                            let g_dop = 1.0 / (gamma * (1.0 - dot(beta, n_ph)));
                            let g_grav = sqrt(max(1.0 - 1.0 / rh, 0.0)) * G.extra.x;
                            let g = clamp(g_dop * g_grav * panels[i].style.z, 0.0, 4.0) + 1e-4;
                            let back = s0 < 0.0;
                            let aa = select(pa, -pa, back); // seen from behind: mirrored
                            let uv = vec2<f32>((aa * 0.5 + 0.5) * panels[i].tex.x, (0.5 - pb * 0.5) * panels[i].tex.y);
                            if (see) {
                                st_phi = ph;
                                st = vec4<f32>(uv, select(g, -g, back), 1.0 + f32(i));
                                st_foot = oh.z * G.extra.y / G.gbuf.z;
                            } else {
                                end_phi = ph;
                                hit = vec4<f32>(uv, select(g, -g, back), 2.0 + f32(i));
                            }
                            found = true;
                            break;
                        }
                    }
                    phi = phin;
                    o = on;
                    pos = posn;
                    s0 = s1;
                }
            }
            if (found || width > 1e8) {
                break;
            }
            lo += TAU;
        }
    }

    // The disk: the orbit crosses its plane every half turn, from the first
    // angle where cos(phi) e1.y + sin(phi) e2.y = 0. Front to back up to
    // the end, with the see-through panel in its place.
    let has_st = st_phi < end_phi;
    var st_left = has_st;
    var st_weight = 0.0;
    let st_fade = select(0.0, panels[u32(max(st.w - 1.0, 0.0))].style.y, has_st);
    var col = vec3<f32>(0.0);
    var trans = 1.0;
    let r_in = G.disk.x;
    let r_out = G.qdisk.y;
    if (abs(e1.y) + abs(e2.y) > 1e-7) {
        var phc = atan2(-e1.y, e2.y);
        phc -= PI * floor(phc / PI);
        if (phc < 1e-6) {
            phc += PI;
        }
        var order = 0.0;
        for (var it = 0; it < 8; it++) {
            if (phc >= end_phi || trans < 0.004) {
                break;
            }
            if (st_left && st_phi < phc) {
                st_weight = trans * st_fade;
                trans *= 1.0 - st_fade;
                st_left = false;
            }
            let o = orbit_at(ob, phc);
            let rc = 1.0 / o.x;
            if (rc > r_in * 0.985 && rc < r_out) {
                let cc = cos(phc);
                let sc = sin(phc);
                let radial = cc * e1 + sc * e2;
                let tang = (-sc * e1 + cc * e2) * o.x - radial * o.y;
                let dem = disk_emission(radial * rc, rc, -normalize(tang), o.z, order);
                col += trans * dem.rgb;
                trans *= 1.0 - dem.a;
            }
            order += 1.0;
            phc += PI;
        }
    }
    if (st_left && trans >= 0.004) {
        st_weight = trans * st_fade;
        trans *= 1.0 - st_fade;
    }
    if (has_st && st_weight > 0.0) {
        let pi = u32(st.w - 1.0);
        col += st_weight * see_through_color(pi, st.xy, abs(st.z), st.z < 0.0, st_foot);
    }

    var res: TraceOut;
    res.attr = vec4<f32>(0.0);
    if (hit.w > 0.0) {
        res.attr = hit;
    } else if (ob.fate == 1.0 && trans >= 0.004) {
        res.attr = vec4<f32>(cos(ob.phi_inf) * e1 + sin(ob.phi_inf) * e2, 1.0);
    }
    res.emis = vec4<f32>(col, trans);
    return res;
}

fn trace_ray(dir: vec3<f32>) -> TraceOut {
    if (LUT && !JETS) {
        return trace_lut(dir);
    }
    return trace_march(dir);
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

// The photon ring's extra ray k (of four) through the pixel at pos: a fifth
// of its emission.
fn ring_ray(pos: vec2<f32>, k: u32) -> vec4<f32> {
    let o = vec2<f32>(select(0.125, -0.125, k >= 2u), select(0.375, -0.375, k >= 2u));
    let off = select(o, vec2<f32>(o.y, -o.x), (k & 1u) == 1u);
    return trace_ray(ray_dir(pos + off)).emis * 0.2;
}

@fragment
fn fs_trace_ring(in: VsOut) -> TraceOut {
    if (!in_ring(ray_dir(in.pos.xy))) {
        discard;
    }
    var res: TraceOut;
    res.emis = ring_ray(in.pos.xy, in.inst);
    res.attr = vec4<f32>(0.0);
    return res;
}

// ------------------------------------------------------------ full resolution
//
// When the rays run at full resolution the tracer shades what each one
// ended on itself (shade.wgsl) instead of handing a g-buffer to the
// composite pass: on this kind of GPU any pass over every pixel costs a
// millisecond or more, whatever it does. How fast what the rays hit changes
// across the screen (for filtering stars and pictures), which the composite
// pass takes from neighbouring texels, comes from the neighbouring pixels of
// the same 2x2 quad.
//
// The photon ring's four extra rays per pixel are traced first, into the
// g-buffer's emission texture (fs_ring_emis), and added here.
@group(0) @binding(12) var nebula: texture_cube<f32>;
@group(0) @binding(13) var samp_aniso: sampler;
@group(1) @binding(0) var ring_emis: texture_2d<f32>;

@fragment
fn fs_ring_emis(in: VsOut) -> @location(0) vec4<f32> {
    if (!in_ring(ray_dir(in.pos.xy))) {
        discard;
    }
    return ring_ray(in.pos.xy, in.inst);
}

@fragment
fn fs_trace_shade(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let dir = ray_dir(frag.xy);
    let res = trace_ray(dir);
    let a = res.attr;
    var dx = dpdxFine(a);
    var dy = dpdyFine(a);
    var e = res.emis;
    if (G.ring.x > 0.5 && in_ring(dir)) {
        e = e * 0.2 + textureLoad(ring_emis, vec2<i32>(frag.xy), 0);
    }
    if (dx.w != 0.0 || dy.w != 0.0) {
        // A neighbour's ray ended on something else: the sky takes the
        // unlensed pixel footprint, a panel full detail (as the composite
        // pass does at edges).
        if (a.w < 1.5) {
            dx = vec4<f32>(G.cam_right.xyz * G.extra.y, 0.0);
            dy = vec4<f32>(G.cam_up.xyz * G.extra.y, 0.0);
        } else {
            dx = vec4<f32>(0.0);
            dy = vec4<f32>(0.0);
        }
    }
    var color = e.rgb;
    var program = 0.0;
    if (e.a > 0.002) {
        color += e.a * shade(a, dx, dy);
        if (a.w > 1.5 && a.z > 0.0) {
            program = e.a * panels[u32(a.w - 1.5)].style.w;
        }
    }
    color = min(max(color, vec3<f32>(0.0)), vec3<f32>(6.0e4));
    return vec4<f32>(color, 1.0 - clamp(program, 0.0, 1.0));
}
