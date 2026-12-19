// Pass 2: bring the traced g-buffer up to full resolution and shade what
// each ray ended on. Alpha is 1 less how much of the pixel is the front of a
// program's window, which the camera shows as it was drawn (no glow, grade
// or grain: it is being used). Ray attributes (escape direction, panel uv) are
// interpolated rather than the shaded colour, so stars and window text stay
// sharp even when the ray tracing itself runs at a lower resolution.

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var<storage, read> panels: array<Panel>;
@group(0) @binding(2) var g_emis: texture_2d<f32>;
@group(0) @binding(3) var g_attr: texture_2d<f32>;
@group(0) @binding(4) var nebula: texture_cube<f32>;
@group(0) @binding(5) var win_tex: texture_2d_array<f32>;
@group(0) @binding(6) var card_tex: texture_2d_array<f32>;
@group(0) @binding(7) var bb_lut: texture_2d<f32>;
@group(0) @binding(8) var samp_clamp: sampler;
@group(0) @binding(9) var samp_aniso: sampler;

// Normal of the Milky Way's plane (must match assets.rs).
const BAND_N: vec3<f32> = vec3<f32>(0.32011, 0.88031, 0.35012);

fn bb(t: f32) -> vec3<f32> {
    let x = clamp((log(max(t, 1.0)) - BB_LOG_MIN) / (BB_LOG_MAX - BB_LOG_MIN), 0.0, 1.0);
    return textureSampleLevel(bb_lut, samp_clamp, vec2<f32>(x, 0.5), 0.0).rgb;
}

fn face_dir(face: u32, uv: vec2<f32>) -> vec3<f32> {
    switch face {
        case 0u: { return vec3<f32>(1.0, uv.x, uv.y); }
        case 1u: { return vec3<f32>(-1.0, uv.x, uv.y); }
        case 2u: { return vec3<f32>(uv.x, 1.0, uv.y); }
        case 3u: { return vec3<f32>(uv.x, -1.0, uv.y); }
        case 4u: { return vec3<f32>(uv.x, uv.y, 1.0); }
        default: { return vec3<f32>(uv.x, uv.y, -1.0); }
    }
}

// 32-bit integer hash (lowbias32 by Chris Wellons).
fn hash_u32(x: u32) -> u32 {
    var v = x;
    v ^= v >> 16u;
    v *= 0x7feb352du;
    v ^= v >> 15u;
    v *= 0x846ca68bu;
    v ^= v >> 16u;
    return v;
}

// Star colours from orange to blue-white, each with luminance 1.
fn star_color(t: f32) -> vec3<f32> {
    return mix(vec3<f32>(1.3836, 0.8578, 0.4981), vec3<f32>(0.8590, 0.9817, 1.2271), t);
}

// The star (if any) of one grid cell, as seen at direction d. One hash
// decides whether the cell has a star and where; a second, only for cells
// that do, its brightness and colour.
fn star_at(cc: vec2<f32>, face: u32, seed: u32, p: f32, cells: f32, d: vec3<f32>, inv2s2: f32, norm: f32) -> vec3<f32> {
    let ci = vec2<u32>(cc);
    let h1 = hash_u32(ci.x | (ci.y << 10u) | (face << 20u) | (seed << 23u));
    if (f32(h1 & 0xffffu) * (1.0 / 65536.0) >= p) {
        return vec3<f32>(0.0);
    }
    let off = vec2<f32>(f32((h1 >> 16u) & 0xffu), f32(h1 >> 24u)) * (1.0 / 256.0);
    let suv = (cc + 0.25 + 0.5 * off) / cells * 2.0 - 1.0;
    let dd = d - normalize(face_dir(face, suv));
    let e = dot(dd, dd) * inv2s2;
    if (e > 6.5) {
        return vec3<f32>(0.0);
    }
    let h2 = hash_u32(h1 ^ 0x9e3779b9u);
    let x = max(f32(h2 & 0xffffu) * (1.0 / 65536.0), 1e-4);
    let bright = min(exp2(-1.2 * log2(x)), 200.0);
    let tint = f32(h2 >> 24u) * (1.0 / 255.0);
    return star_color(tint) * (norm * bright * exp(-e));
}

// One layer of procedural stars: at most one star per cell of a cube-map
// grid, placed in the middle half of its cell. Each star is a Gaussian
// normalised over solid angle and at least a pixel wide, so lensing
// magnification brightens and stretches stars correctly. Usually only the
// pixel's own cell can contribute; where lensing spreads a pixel over many
// cells the layer's average brightness takes over.
//
// Cells near a face's edges and corners cover less sky (jac is the local
// solid angle relative to the face centre), so their chance of holding a
// star is scaled by it to keep the density even across the sky.
fn star_layer(d: vec3<f32>, face: u32, fuv: vec2<f32>, jac: f32, fp: f32, dens: f32, cells: f32, prob: f32, flux: f32, seed: u32) -> vec3<f32> {
    let cell = floor(fuv * cells);
    let side = 2.0 / cells;                       // cell size at the face centre
    let local = side * jac;                       // conservative local size
    let sigma = max(fp * 0.62, 2e-5);
    let ratio = sigma / local;
    let p = min(prob * dens * jac * sqrt(jac), 1.0);
    let mean = vec3<f32>(prob * dens * flux / (side * side));
    if (ratio > 0.16) {
        return mean;
    }
    let inv2s2 = 1.0 / (2.0 * sigma * sigma);
    let norm = flux / (TAU * sigma * sigma);
    // A star sits at least a quarter cell from its cell's edges and its
    // Gaussian is cut at 3.6 sigma, so while ratio < 0.069 only the pixel's
    // own cell can contribute. Beyond that the layer fades to its mean
    // before any cut could show (at 0.1 the cut is at 2.5 sigma).
    let acc = star_at(cell, face, seed, p, cells, d, inv2s2, norm);
    return mix(acc, mean, smoothstep(0.069, 0.16, ratio));
}

fn sky(d: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>) -> vec3<f32> {
    // The Milky Way's glow, and (alpha) how much of the light of the stars
    // behind it comes through its dust.
    let mw = textureSampleGrad(nebula, samp_clamp, d, dx, dy);
    let neb = mw.rgb * G.misc.y;
    let fp = max(max(length(dx), length(dy)), 1e-6);

    let ad = abs(d);
    var face: u32;
    var uv: vec2<f32>;
    if (ad.x >= ad.y && ad.x >= ad.z) {
        face = select(1u, 0u, d.x > 0.0);
        uv = d.yz / ad.x;
    } else if (ad.y >= ad.z) {
        face = select(3u, 2u, d.y > 0.0);
        uv = d.xz / ad.y;
    } else {
        face = select(5u, 4u, d.z > 0.0);
        uv = d.xy / ad.z;
    }
    let fuv = uv * 0.5 + 0.5;
    let jac = 1.0 / (1.0 + dot(uv, uv));
    // More stars along the Milky Way.
    let band = dot(d, BAND_N);
    let dens = 0.45 + 1.7 * exp(-band * band * 16.0);

    // Cell counts keep ratio below 0.069 for an unlensed view, even in a
    // face's corners where cells are smallest.
    var st = star_layer(d, face, fuv, jac, fp, dens, 96.0, 0.7, 0.9, 11u);
    st += star_layer(d, face, fuv, jac, fp, dens, 40.0, 0.42, 3.6, 23u);
    st += star_layer(d, face, fuv, jac, fp, dens, 14.0, 0.36, 18.0, 35u);
    // The band's star clouds hold many more faint stars, the more the
    // brighter they glow: a speckle that resolves the glow's grain.
    let cloud = exp(-band * band * 30.0);
    if (cloud > 0.02) {
        let glow = dot(mw.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        st += star_layer(d, face, fuv, jac, fp, cloud, 128.0, 0.65, min(glow * 420.0, 9.0), 47u);
    }
    return neb + st * (mw.a * G.look.z);
}

fn shade_panel(idx: u32, uv: vec2<f32>, gz: f32, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    let tex = panels[idx].tex;
    let back = gz < 0.0;
    let g = abs(gz);
    let layer = i32(tex.z + 0.5);
    let uvc = clamp(uv, vec2<f32>(0.0), tex.xy);
    var c: vec3<f32>;
    if (tex.w < 0.5) {
        c = textureSampleGrad(win_tex, samp_aniso, uvc, layer, dx, dy).rgb;
    } else {
        c = textureSampleGrad(card_tex, samp_aniso, uvc, layer, dx, dy).rgb;
    }

    // Distance inside the rounded rectangle, in world units, for the rim light.
    let inner = max(-panel_sd(idx, vec2<f32>(uv.x / tex.x * 2.0 - 1.0, 1.0 - uv.y / tex.y * 2.0)), 0.0);

    if (back) {
        let l = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
        c = vec3<f32>(l) * vec3<f32>(0.5, 0.56, 0.68) * 0.3;
    }
    var col = c * G.extra.z;
    let hl = panels[idx].vel.w;
    let rim = exp(-inner / 0.03);
    col += rim * (0.07 + 1.4 * hl) * vec3<f32>(0.42, 0.72, 1.0);
    col = spectral_shift(col, g);
    return col * panels[idx].style.y;
}

fn shade(a: vec4<f32>, dx: vec4<f32>, dy: vec4<f32>) -> vec3<f32> {
    if (a.w < 0.5) {
        return vec3<f32>(0.0);
    }
    if (a.w < 1.5) {
        return sky(normalize(a.xyz), dx.xyz, dy.xyz);
    }
    return shade_panel(u32(a.w - 1.5), a.xy, a.z, dx.xy, dy.xy);
}

// Rounded-rectangle distance (world units, negative inside) at panel
// coordinates ab in [-1, 1].
fn panel_sd(i: u32, ab: vec2<f32>) -> f32 {
    let hw = panels[i].d1.w;
    let hh = panels[i].d2.w;
    let rc = panels[i].style.x;
    let q = vec2<f32>(abs(ab.x) * hw, abs(ab.y) * hh) - vec2<f32>(hw - rc, hh - rc);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - rc;
}

// Panel coordinates where the unbent camera ray through full-resolution
// pixel px meets the panel's plane; z = 0 if it does not.
fn straight_ab(i: u32, px: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(px.x / G.res.x * 2.0 - 1.0, 1.0 - px.y / G.res.y * 2.0);
    let dir = normalize(G.cam_fwd.xyz
        + G.cam_right.xyz * (ndc.x * G.cam_fwd.w * G.cam_right.w)
        + G.cam_up.xyz * (ndc.y * G.cam_fwd.w));
    let n = panels[i].normal;
    let denom = dot(n.xyz, dir);
    let t = (n.w - dot(n.xyz, G.cam_pos.xyz)) / denom;
    if (abs(denom) < 1e-4 || t <= 0.0) {
        return vec3<f32>(0.0);
    }
    let q = G.cam_pos.xyz + dir * t - panels[i].center.xyz;
    return vec3<f32>(dot(q, panels[i].d1.xyz), dot(q, panels[i].d2.xyz), 1.0);
}

fn ab_to_uv(i: u32, ab: vec2<f32>) -> vec2<f32> {
    let ext = panels[i].tex.xy;
    return vec2<f32>((ab.x * 0.5 + 0.5) * ext.x, (0.5 - ab.y * 0.5) * ext.y);
}

fn corner(i0: vec2<i32>, k: u32, hi: vec2<i32>) -> vec2<i32> {
    return clamp(i0 + vec2<i32>(i32(k & 1u), i32(k >> 1u)), vec2<i32>(0), hi);
}

@fragment
fn fs_composite(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let sc = G.res.zw / G.res.xy;
    let hi = vec2<i32>(i32(G.res.z), i32(G.res.w)) - vec2<i32>(1);
    let q = frag.xy * sc - 0.5;
    let base = floor(q);
    let f = q - base;
    let i0 = vec2<i32>(base);

    let a00 = textureLoad(g_attr, corner(i0, 0u, hi), 0);
    let a10 = textureLoad(g_attr, corner(i0, 1u, hi), 0);
    let a01 = textureLoad(g_attr, corner(i0, 2u, hi), 0);
    let a11 = textureLoad(g_attr, corner(i0, 3u, hi), 0);

    var color: vec3<f32>;
    var program = 0.0;
    if (a00.w == a10.w && a00.w == a01.w && a00.w == a11.w) {
        // All four rays ended on the same thing: interpolate what they hit,
        // with its screen-space gradients, and shade once.
        let a = mix(mix(a00, a10, f.x), mix(a01, a11, f.x), f.y);
        let dx = mix(a10 - a00, a11 - a01, f.y) * sc.x;
        let dy = mix(a01 - a00, a11 - a10, f.x) * sc.y;
        let uv = clamp(q + 0.5, vec2<f32>(0.5), G.res.zw - 0.5) / G.gbuf.xy;
        let e = textureSampleLevel(g_emis, samp_clamp, uv, 0.0);
        color = e.rgb;
        if (e.a > 0.002) {
            color += e.a * shade(a, dx, dy);
            if (a00.w > 1.5 && a.z > 0.0) {
                program = e.a * panels[u32(a00.w - 1.5)].style.w;
            }
        }
    } else {
        // An edge: shade each texel on its own and blend. The sky uses the
        // unlensed pixel footprint, panels full detail.
        //
        // A panel edge would come out as a staircase of trace pixels, so the
        // edge itself is placed at full resolution: near a panel, the map
        // from screen to panel coordinates is the unbent projection plus a
        // slowly varying offset (the lensing), which the texels that hit the
        // panel measure. Where those offsets disagree (strong lensing, back
        // faces) the plain blend is kept.
        var ptype = -1.0;
        if (a00.w > 1.5 && a00.z > 0.0) {
            ptype = a00.w;
        } else if (a10.w > 1.5 && a10.z > 0.0) {
            ptype = a10.w;
        } else if (a01.w > 1.5 && a01.z > 0.0) {
            ptype = a01.w;
        } else if (a11.w > 1.5 && a11.z > 0.0) {
            ptype = a11.w;
        }
        let pidx = u32(max(ptype - 1.5, 0.0));
        let pa = G.extra.y;
        var bg = vec3<f32>(0.0);
        var bg_w = 0.0;
        var pcol = vec3<f32>(0.0);
        var p_w = 0.0;
        var p_e = vec4<f32>(0.0);
        var p_g = 0.0;
        var off = vec2<f32>(0.0);
        var off2 = 0.0;
        var ok = ptype > 0.0;
        for (var k = 0u; k < 4u; k++) {
            let c = corner(i0, k, hi);
            let a = textureLoad(g_attr, c, 0);
            let e = textureLoad(g_emis, c, 0);
            let w = select(1.0 - f.x, f.x, (k & 1u) != 0u) * select(1.0 - f.y, f.y, (k >> 1u) != 0u);
            var dx = vec4<f32>(0.0);
            var dy = vec4<f32>(0.0);
            if (a.w < 1.5) {
                dx = vec4<f32>(G.cam_right.xyz * pa, 0.0);
                dy = vec4<f32>(G.cam_up.xyz * pa, 0.0);
            }
            var c3 = e.rgb;
            if (e.a > 0.002) {
                c3 += e.a * shade(a, dx, dy);
            }
            if (ok && a.w == ptype && a.z > 0.0) {
                let ext = panels[pidx].tex.xy;
                let ab = vec2<f32>(a.x / ext.x * 2.0 - 1.0, 1.0 - a.y / ext.y * 2.0);
                let st = straight_ab(pidx, (vec2<f32>(c) + 0.5) / sc);
                ok = ok && st.z > 0.5;
                let o = ab - st.xy;
                off += w * o;
                off2 += w * dot(o, o);
                p_w += w;
                p_e += w * e;
                p_g += w * a.z;
                pcol += w * c3;
            } else {
                bg += w * c3;
                bg_w += w;
            }
        }
        color = bg + pcol;
        if (ptype > 0.0) {
            program = p_e.a * panels[pidx].style.w;
        }
        if (ok && p_w > 1e-4 && bg_w > 1e-4) {
            let o = off / p_w;
            let spread = off2 / p_w - dot(o, o);
            let s0 = straight_ab(pidx, frag.xy);
            let s1 = straight_ab(pidx, frag.xy + vec2<f32>(1.0, 0.0));
            let s2 = straight_ab(pidx, frag.xy + vec2<f32>(0.0, 1.0));
            if (spread < 4e-4 && s0.z * s1.z * s2.z > 0.5) {
                let ab0 = s0.xy + o;
                let d0 = panel_sd(pidx, ab0);
                let gx = panel_sd(pidx, s1.xy + o) - d0;
                let gy = panel_sd(pidx, s2.xy + o) - d0;
                let cover = clamp(0.5 - d0 / max(length(vec2<f32>(gx, gy)), 1e-6), 0.0, 1.0);
                let half = vec2<f32>(0.5, -0.5) * panels[pidx].tex.xy;
                let pe = p_e / p_w;
                let inside = clamp(ab0, vec2<f32>(-1.0), vec2<f32>(1.0));
                let panel_col = pe.rgb + pe.a * shade_panel(pidx, ab_to_uv(pidx, inside), p_g / p_w,
                    (s1.xy - s0.xy) * half, (s2.xy - s0.xy) * half);
                color = cover * panel_col + (1.0 - cover) * (bg / bg_w);
                program = cover * pe.a * panels[pidx].style.w;
            }
        }
    }
    color = min(max(color, vec3<f32>(0.0)), vec3<f32>(6.0e4));
    return vec4<f32>(color, 1.0 - clamp(program, 0.0, 1.0));
}
