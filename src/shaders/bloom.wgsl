// Physically based bloom: a chain of 13-tap downsamples followed by tent
// upsamples added back up the chain (as in Call of Duty: Advanced Warfare).

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var src: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn tap(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(src, samp, uv, 0.0).rgb;
}

// From the HDR image: programs' windows (alpha below 1) do not glow.
fn tap_hdr(uv: vec2<f32>) -> vec3<f32> {
    let s = textureSampleLevel(src, samp, uv, 0.0);
    return s.rgb * s.a;
}

fn tap_from(uv: vec2<f32>, hdr: bool) -> vec3<f32> {
    if (hdr) {
        return tap_hdr(uv);
    }
    return tap(uv);
}

fn down13(uv: vec2<f32>, karis: bool) -> vec3<f32> {
    let ts = 1.0 / vec2<f32>(textureDimensions(src, 0));
    let a = tap_from(uv + ts * vec2<f32>(-2.0, -2.0), karis);
    let b = tap_from(uv + ts * vec2<f32>(0.0, -2.0), karis);
    let c = tap_from(uv + ts * vec2<f32>(2.0, -2.0), karis);
    let d = tap_from(uv + ts * vec2<f32>(-2.0, 0.0), karis);
    let e = tap_from(uv, karis);
    let f = tap_from(uv + ts * vec2<f32>(2.0, 0.0), karis);
    let g = tap_from(uv + ts * vec2<f32>(-2.0, 2.0), karis);
    let h = tap_from(uv + ts * vec2<f32>(0.0, 2.0), karis);
    let i = tap_from(uv + ts * vec2<f32>(2.0, 2.0), karis);
    let j = tap_from(uv + ts * vec2<f32>(-1.0, -1.0), karis);
    let k = tap_from(uv + ts * vec2<f32>(1.0, -1.0), karis);
    let l = tap_from(uv + ts * vec2<f32>(-1.0, 1.0), karis);
    let m = tap_from(uv + ts * vec2<f32>(1.0, 1.0), karis);
    if (karis) {
        // Weight each group by 1/(1+luma) so single hot pixels can't flicker.
        let g0 = (j + k + l + m) * 0.25;
        let g1 = (a + b + d + e) * 0.25;
        let g2 = (b + c + e + f) * 0.25;
        let g3 = (d + e + g + h) * 0.25;
        let g4 = (e + f + h + i) * 0.25;
        let w0 = 0.5 / (1.0 + luma(g0));
        let w1 = 0.125 / (1.0 + luma(g1));
        let w2 = 0.125 / (1.0 + luma(g2));
        let w3 = 0.125 / (1.0 + luma(g3));
        let w4 = 0.125 / (1.0 + luma(g4));
        return (g0 * w0 + g1 * w1 + g2 * w2 + g3 * w3 + g4 * w4) / (w0 + w1 + w2 + w3 + w4);
    }
    return e * 0.125 + (a + c + g + i) * 0.03125 + (b + d + f + h) * 0.0625 + (j + k + l + m) * 0.125;
}

@fragment
fn fs_down_first(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(min(down13(in.uv, true), vec3<f32>(6.0e4)), 1.0);
}

@fragment
fn fs_down(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(down13(in.uv, false), 1.0);
}

@fragment
fn fs_up(in: VsOut) -> @location(0) vec4<f32> {
    let r = 1.0 / vec2<f32>(textureDimensions(src, 0));
    let uv = in.uv;
    var s = tap(uv) * 4.0;
    s += (tap(uv + vec2<f32>(-r.x, 0.0)) + tap(uv + vec2<f32>(r.x, 0.0))
        + tap(uv + vec2<f32>(0.0, -r.y)) + tap(uv + vec2<f32>(0.0, r.y))) * 2.0;
    s += tap(uv + vec2<f32>(-r.x, -r.y)) + tap(uv + vec2<f32>(r.x, -r.y))
        + tap(uv + vec2<f32>(-r.x, r.y)) + tap(uv + vec2<f32>(r.x, r.y));
    return vec4<f32>(s * (1.0 / 16.0), 1.0);
}
