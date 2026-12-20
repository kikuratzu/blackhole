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

// (The shading itself is in shade.wgsl.)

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
            // (At full resolution only the pixel's own texel has weight.)
            var c3 = e.rgb;
            if (e.a > 0.002 && w > 0.0) {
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
