//! Procedurally generated textures, built once at start-up on the CPU:
//! the Milky Way sky cube map, the accretion disk's turbulence texture and a
//! black-body colour lookup table.

use glam::Vec3;
use half::f16;
use rayon::prelude::*;

/// One mip level of a texture, tightly packed.
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Normal of the Milky Way's plane (must match composite.wgsl).
pub const BAND_N: Vec3 = Vec3::new(0.32011, 0.88031, 0.35012);
pub const BB_MIN: f64 = 1000.0;
pub const BB_MAX: f64 = 40000.0;

// ---------------------------------------------------------------- noise

fn hash3(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ (z as u32).wrapping_mul(0xcb1a_b31f);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^= h >> 15;
    (h >> 8) as f32 / 16_777_216.0
}

fn smooth(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn value_noise(p: Vec3) -> f32 {
    let f = p.floor();
    let (ix, iy, iz) = (f.x as i32, f.y as i32, f.z as i32);
    let (ux, uy, uz) = (smooth(p.x - f.x), smooth(p.y - f.y), smooth(p.z - f.z));
    let c = |dx: i32, dy: i32, dz: i32| hash3(ix + dx, iy + dy, iz + dz);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    lerp(
        lerp(lerp(c(0, 0, 0), c(1, 0, 0), ux), lerp(c(0, 1, 0), c(1, 1, 0), ux), uy),
        lerp(lerp(c(0, 0, 1), c(1, 0, 1), ux), lerp(c(0, 1, 1), c(1, 1, 1), ux), uy),
        uz,
    )
}

fn fbm(mut p: Vec3, octaves: u32) -> f32 {
    let (mut sum, mut amp, mut norm) = (0.0, 0.5, 0.0);
    for _ in 0..octaves {
        sum += amp * value_noise(p);
        norm += amp;
        amp *= 0.5;
        p = p * 2.03 + Vec3::splat(17.17);
    }
    sum / norm
}

/// 2D value noise that tiles with the given lattice period.
fn periodic_noise(x: f32, y: f32, px: i32, py: i32, seed: i32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (ix, iy) = (fx as i32, fy as i32);
    let (ux, uy) = (smooth(x - fx), smooth(y - fy));
    let c = |dx: i32, dy: i32| hash3((ix + dx).rem_euclid(px), (iy + dy).rem_euclid(py), seed);
    let a = c(0, 0) + (c(1, 0) - c(0, 0)) * ux;
    let b = c(0, 1) + (c(1, 1) - c(0, 1)) * ux;
    a + (b - a) * uy
}

fn periodic_fbm(u: f32, v: f32, px: i32, py: i32, octaves: u32, seed: i32) -> f32 {
    let (mut sum, mut amp, mut norm) = (0.0, 0.5, 0.0);
    let (mut fx, mut fy) = (px, py);
    for o in 0..octaves {
        sum += amp * periodic_noise(u * fx as f32, v * fy as f32, fx, fy, seed + o as i32 * 101);
        norm += amp;
        amp *= 0.55;
        fx *= 2;
        fy = (fy * 2).min(512);
    }
    sum / norm
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------- black body

/// CIE 1931 colour matching functions (Wyman, Sloan & Shirley 2013 fit).
fn cie_xyz(lambda: f64) -> (f64, f64, f64) {
    let g = |x: f64, mu: f64, s1: f64, s2: f64| {
        let s = if x < mu { s1 } else { s2 };
        (-0.5 * ((x - mu) / s).powi(2)).exp()
    };
    let x = 1.056 * g(lambda, 599.8, 37.9, 31.0) + 0.362 * g(lambda, 442.0, 16.0, 26.7)
        - 0.065 * g(lambda, 501.1, 20.4, 26.2);
    let y = 0.821 * g(lambda, 568.8, 46.9, 40.5) + 0.286 * g(lambda, 530.9, 16.3, 31.1);
    let z = 1.217 * g(lambda, 437.0, 11.8, 36.0) + 0.681 * g(lambda, 459.0, 26.0, 13.8);
    (x, y, z)
}

/// Linear sRGB colour of a black body at `t` kelvin, scaled to luminance 1.
pub fn blackbody(t: f64) -> [f32; 3] {
    let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
    let mut lambda = 380.0f64;
    while lambda <= 780.0 {
        let l = lambda * 1e-9;
        let planck = 1.0 / (l.powi(5) * ((1.438_777e-2 / (l * t)).exp() - 1.0));
        let (cx, cy, cz) = cie_xyz(lambda);
        x += planck * cx;
        y += planck * cy;
        z += planck * cz;
        lambda += 2.0;
    }
    let r = (3.2406 * x - 1.5372 * y - 0.4986 * z).max(0.0);
    let g = (-0.9689 * x + 1.8758 * y + 0.0415 * z).max(0.0);
    let b = (0.0557 * x - 0.2040 * y + 1.0570 * z).max(0.0);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let mut c = [(r / lum) as f32, (g / lum) as f32, (b / lum) as f32];
    // Keep deep reds from becoming absurdly saturated.
    let m = c[0].max(c[1]).max(c[2]);
    if m > 3.0 {
        for v in &mut c {
            *v *= 3.0 / m;
        }
    }
    c
}

/// Black-body lookup table, log-spaced from 1000 K to 40000 K, as RGBA16F.
pub fn blackbody_lut(n: usize) -> MipLevel {
    let mut data = Vec::with_capacity(n * 8);
    for i in 0..n {
        let f = i as f64 / (n - 1) as f64;
        let t = (BB_MIN.ln() + f * (BB_MAX.ln() - BB_MIN.ln())).exp();
        let c = blackbody(t);
        for v in [c[0], c[1], c[2], 1.0] {
            data.extend_from_slice(&f16::from_f32(v).to_bits().to_le_bytes());
        }
    }
    MipLevel { width: n as u32, height: 1, data }
}

// ---------------------------------------------------------------- sky

/// Direction through texel (s, t) of cube face `face` (+X, -X, +Y, -Y, +Z, -Z).
fn cube_dir(face: usize, s: f32, t: f32) -> Vec3 {
    let sc = 2.0 * s - 1.0;
    let tc = 2.0 * t - 1.0;
    match face {
        0 => Vec3::new(1.0, -tc, -sc),
        1 => Vec3::new(-1.0, -tc, sc),
        2 => Vec3::new(sc, 1.0, tc),
        3 => Vec3::new(sc, -1.0, -tc),
        4 => Vec3::new(sc, -tc, 1.0),
        _ => Vec3::new(-sc, -tc, -1.0),
    }
    .normalize()
}

/// The Milky Way and a few nebulae, as HDR linear RGB radiance, and the
/// share of the light of the stars behind that comes through its dust.
fn nebula(d: Vec3) -> (Vec3, f32) {
    let n = BAND_N;
    let b = d.dot(n);
    let toward = Vec3::new(0.15, -0.05, 1.0);
    let gc = (toward - n * toward.dot(n)).normalize();

    // The band follows its great circle, undulating a little; the clouds
    // within it are bent further.
    let warp = Vec3::new(
        fbm(d * 2.6 + Vec3::splat(11.0), 4),
        fbm(d * 2.6 + Vec3::splat(23.0), 4),
        fbm(d * 2.6 + Vec3::splat(37.0), 4),
    ) - Vec3::splat(0.5);
    let dw = d + warp * 0.14;
    let bw = (d + warp * 0.08).dot(n);

    // Towards the centre of the galaxy the band swells into the bulge.
    let bulge = (-(1.0 - d.dot(gc)).max(0.0) * 3.2).exp();
    let thick = 1.0 + 1.6 * bulge;
    let thin = (-(bw * bw) / (0.0075 * thick * thick)).exp();
    let wide = (-(bw * bw) / (0.06 * thick * thick)).exp();
    let halo = (-(b * b) / 0.45).exp();

    // Star clouds: the light of countless unresolved stars, clumped at
    // three scales.
    let c1 = fbm(dw * 7.0, 5);
    let c2 = fbm(dw * 19.0, 4);
    let c3 = fbm(dw * 47.0, 3);
    let clouds = (0.2 + 1.7 * c1 * c1) * (0.55 + 0.9 * c2) * (0.7 + 0.6 * c3);

    // Dust: a rift of dark lanes down the middle of the band, wandering and
    // broken, and thin filaments across it.
    let off = (fbm(dw * 4.0 + Vec3::splat(3.3), 4) - 0.5) * 0.06;
    let rift = (-((bw - off) * (bw - off)) / (0.0014 * thick)).exp();
    let patchy = smoothstep(0.38, 0.6, fbm(dw * 11.0 + Vec3::splat(5.3), 5));
    let ridge = 1.0 - (2.0 * fbm(dw * 13.0 + Vec3::splat(9.1), 5) - 1.0).abs();
    let wisps = smoothstep(0.84, 1.0, ridge);
    let dust = (rift * patchy + 0.35 * wisps * thin).min(1.0);
    let clear = 1.0 - 0.85 * dust;

    let glow = (thin * 1.15 + wide * 0.3) * clouds * (0.45 + 1.6 * bulge) + halo * 0.05;
    let light = glow * clear;

    let warm = Vec3::new(1.0, 0.80, 0.58);
    let cool = Vec3::new(0.66, 0.76, 1.0);
    let tint = cool.lerp(warm, (0.2 + 0.8 * bulge).min(1.0) * (0.35 + 0.65 * thin));
    let mut c = tint * light * 0.05;

    // Reddish light scattered by the dust at the lanes' edges.
    c += Vec3::new(0.9, 0.45, 0.30) * (dust * (1.0 - dust)) * thin * 0.035 * (0.5 + bulge);

    // Emission nebulae.
    let neb: [(Vec3, f32, Vec3); 5] = [
        (Vec3::new(-0.62, 0.25, 0.74), 0.20, Vec3::new(1.0, 0.22, 0.32)),
        (Vec3::new(0.70, -0.20, 0.68), 0.16, Vec3::new(0.20, 0.75, 0.90)),
        (Vec3::new(0.10, 0.45, -0.88), 0.25, Vec3::new(0.85, 0.30, 0.55)),
        (Vec3::new(-0.85, -0.35, -0.40), 0.22, Vec3::new(0.25, 0.55, 1.0)),
        (Vec3::new(0.35, -0.80, 0.48), 0.18, Vec3::new(1.0, 0.35, 0.25)),
    ];
    for (k, (dir, size, col)) in neb.iter().enumerate() {
        let a = 1.0 - d.dot(dir.normalize());
        let mask = (-a / (size * size * 0.5)).exp();
        if mask > 1e-3 {
            let s = fbm(d * 5.5 + Vec3::splat(k as f32 * 7.1), 6);
            let w = smoothstep(0.42, 0.85, s) * mask;
            c += *col * w * 0.035;
        }
    }

    (c + Vec3::new(0.0012, 0.0016, 0.0028), clear)
}

fn to_f16_bytes(px: &[[f32; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len() * 8);
    for p in px {
        for v in p {
            out.extend_from_slice(&f16::from_f32(*v).to_bits().to_le_bytes());
        }
    }
    out
}

fn downsample_f32(src: &[[f32; 4]], w: u32, h: u32) -> (Vec<[f32; 4]>, u32, u32) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![[0.0; 4]; (nw * nh) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0.0; 4];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let sx = (x * 2 + dx).min(w - 1);
                let sy = (y * 2 + dy).min(h - 1);
                let p = src[(sy * w + sx) as usize];
                for k in 0..4 {
                    acc[k] += p[k] * 0.25;
                }
            }
            out[(y * nw + x) as usize] = acc;
        }
    }
    (out, nw, nh)
}

/// Sky cube map: for each of the six faces, a full RGBA16F mip chain (alpha:
/// how much starlight comes through the dust).
pub fn nebula_cube(size: u32) -> Vec<Vec<MipLevel>> {
    (0..6usize)
        .into_par_iter()
        .map(|face| {
            let base: Vec<[f32; 4]> = (0..size * size)
                .into_par_iter()
                .map(|i| {
                    let (x, y) = (i % size, i / size);
                    let d = cube_dir(face, (x as f32 + 0.5) / size as f32, (y as f32 + 0.5) / size as f32);
                    let (c, clear) = nebula(d);
                    [c.x, c.y, c.z, clear]
                })
                .collect();
            let mut levels = Vec::new();
            let (mut cur, mut w, mut h) = (base, size, size);
            loop {
                levels.push(MipLevel { width: w, height: h, data: to_f16_bytes(&cur) });
                if w == 1 && h == 1 {
                    break;
                }
                let (n, nw, nh) = downsample_f32(&cur, w, h);
                cur = n;
                w = nw;
                h = nh;
            }
            levels
        })
        .collect()
}

// ---------------------------------------------------------------- disk

/// Tileable turbulence for the disk, RG8 with mips. Mapped log-polar in the
/// shader: x runs around the orbit, y outwards. R holds long orbital
/// streaks, G broader clumps.
pub fn disk_noise(size: u32) -> Vec<MipLevel> {
    let n = size as usize;
    let base: Vec<[f32; 2]> = (0..n * n)
        .into_par_iter()
        .map(|i| {
            let (x, y) = (i % n, i / n);
            let u = x as f32 / size as f32;
            let v = y as f32 / size as f32;
            let s = periodic_fbm(u, v, 5, 44, 5, 3);
            let ridged = 1.0 - (2.0 * periodic_fbm(u, v, 9, 70, 4, 11) - 1.0).abs();
            let streak = (0.55 * s + 0.45 * ridged * ridged).clamp(0.0, 1.0);
            let clump = periodic_fbm(u, v, 7, 18, 5, 29);
            [streak, clump]
        })
        .collect();
    // Stretch contrast to use the full range.
    let (mut lo, mut hi) = ([1.0f32; 2], [0.0f32; 2]);
    for p in &base {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let base: Vec<[f32; 2]> = base
        .into_iter()
        .map(|p| [(p[0] - lo[0]) / (hi[0] - lo[0]), (p[1] - lo[1]) / (hi[1] - lo[1])])
        .collect();

    let mut levels = Vec::new();
    let (mut cur, mut w) = (base, n);
    loop {
        let data = cur
            .iter()
            .flat_map(|p| [(p[0] * 255.0 + 0.5) as u8, (p[1] * 255.0 + 0.5) as u8])
            .collect();
        levels.push(MipLevel { width: w as u32, height: w as u32, data });
        if w == 1 {
            break;
        }
        let nw = w / 2;
        let mut next = vec![[0.0f32; 2]; nw * nw];
        for y in 0..nw {
            for x in 0..nw {
                let mut acc = [0.0; 2];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let p = cur[(y * 2 + dy) * w + x * 2 + dx];
                    acc[0] += p[0] * 0.25;
                    acc[1] += p[1] * 0.25;
                }
                next[y * nw + x] = acc;
            }
        }
        cur = next;
        w = nw;
    }
    levels
}

// ---------------------------------------------------------------- 8-bit images

fn srgb_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> u8 {
    let s = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Mip chain for an sRGB RGBA8 image, filtered in linear light. Level sizes
/// round up, so each level stays inside the matching level of a larger
/// power-of-two texture.
pub fn mips_rgba8_srgb(width: u32, height: u32, data: Vec<u8>) -> Vec<MipLevel> {
    let lut: Vec<f32> = (0..=255u8).map(srgb_to_linear).collect();
    let mut levels = vec![MipLevel { width, height, data }];
    loop {
        let prev = levels.last().unwrap();
        let (w, h) = (prev.width, prev.height);
        if w == 1 && h == 1 {
            break;
        }
        let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
        let mut out = vec![0u8; (nw * nh * 4) as usize];
        out.par_chunks_mut((nw * 4) as usize).enumerate().for_each(|(y, row)| {
            let y = y as u32;
            for x in 0..nw {
                let mut acc = [0.0f32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(w - 1);
                    let sy = (y * 2 + dy).min(h - 1);
                    let i = ((sy * w + sx) * 4) as usize;
                    for k in 0..3 {
                        acc[k] += lut[prev.data[i + k] as usize] * 0.25;
                    }
                    acc[3] += prev.data[i + 3] as f32 * 0.25;
                }
                let o = (x * 4) as usize;
                for k in 0..3 {
                    row[o + k] = linear_to_srgb(acc[k]);
                }
                row[o + 3] = (acc[3] + 0.5) as u8;
            }
        });
        levels.push(MipLevel { width: nw, height: nh, data: out });
    }
    levels
}
