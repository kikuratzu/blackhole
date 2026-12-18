// Pass 4: add bloom, expose, tone map (ACES fit), vignette, dither and
// overlay the HUD.

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var hdr_tex: texture_2d<f32>;
@group(0) @binding(2) var bloom_tex: texture_2d<f32>;
@group(0) @binding(3) var hud_tex: texture_2d<f32>;
@group(0) @binding(4) var samp: sampler;

// Stephen Hill's fit of the ACES reference rendering transform.
fn aces(x: vec3<f32>) -> vec3<f32> {
    let m_in = mat3x3<f32>(
        vec3<f32>(0.59719, 0.07600, 0.02840),
        vec3<f32>(0.35458, 0.90834, 0.13383),
        vec3<f32>(0.04823, 0.01566, 0.83777));
    let m_out = mat3x3<f32>(
        vec3<f32>(1.60475, -0.10208, -0.00327),
        vec3<f32>(-0.53108, 1.10813, -0.07276),
        vec3<f32>(-0.07367, -0.00605, 1.07602));
    let v = m_in * x;
    let a = v * (v + 0.0245786) - 0.000090537;
    let b = v * (0.983729 * v + 0.4329510) + 0.238081;
    return clamp(m_out * (a / b), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((max(c, vec3<f32>(0.0)) + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_final(in: VsOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.pos.xy);
    let hdr = textureLoad(hdr_tex, px, 0).rgb;
    let bloom = textureSampleLevel(bloom_tex, samp, in.uv, 0.0).rgb;
    var c = hdr + bloom * G.look.y;
    c *= G.look.x;
    let p = in.uv - 0.5;
    c *= max(1.0 - G.post.y * dot(p, p) * 1.6, 0.0);
    c = aces(max(c, vec3<f32>(0.0)));
    var o = to_srgb(c);

    // Triangular dither against banding in the dark sky, plus faint grain.
    let n = hash4(vec4<u32>(u32(px.x), u32(px.y), u32(G.extra.w), 7u));
    o += vec3<f32>((n.x + n.y - 1.0) / 255.0);
    o += vec3<f32>((n.z - 0.5) * G.post.x);

    if (G.misc.x > 0.5) {
        let h = textureLoad(hud_tex, px, 0);
        o = mix(o, h.rgb, h.a);
    }
    o = clamp(o, vec3<f32>(0.0), vec3<f32>(1.0));
    if (G.post.z < 0.5) {
        o = to_linear(o); // the target encodes to sRGB itself
    }
    return vec4<f32>(o, 1.0);
}
