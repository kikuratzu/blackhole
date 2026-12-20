// One mip level of a live panel from the level above: each texel the
// average of the four beneath it. The views are sRGB, so the average is
// taken in linear light (decoded on sampling, encoded on writing).

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs_mip(in: VsOut) -> @location(0) vec4<f32> {
    // The corner the four texels share: bilinear filtering there is their mean.
    let corner = floor(in.pos.xy) * 2.0 + 1.0;
    return textureSampleLevel(src, samp, corner / vec2<f32>(textureDimensions(src)), 0.0);
}
