//! Schwarzschild black hole renderer.
//!
//! Traces light rays backwards from a camera through the curved spacetime of
//! a non-rotating black hole, with a thin accretion disk and a starfield.
//! Units: Schwarzschild radius r_s = 1, c = 1.
//!
//! Photon paths use the well-known Cartesian form of the Schwarzschild null
//! geodesic:  d²x/dλ² = -1.5 · h² · x / r⁵, where h = |x × v| is conserved.

use rayon::prelude::*;
use std::ops::{Add, Mul, Neg, Sub};

// ---------------------------------------------------------------- vectors

#[derive(Clone, Copy, Debug, Default)]
struct V3 {
    x: f64,
    y: f64,
    z: f64,
}

impl V3 {
    const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    fn dot(self, o: V3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    fn cross(self, o: V3) -> V3 {
        V3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    fn len(self) -> f64 {
        self.dot(self).sqrt()
    }
    fn norm(self) -> V3 {
        self * (1.0 / self.len())
    }
}
impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        V3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for V3 {
    type Output = V3;
    fn sub(self, o: V3) -> V3 {
        V3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f64> for V3 {
    type Output = V3;
    fn mul(self, s: f64) -> V3 {
        V3::new(self.x * s, self.y * s, self.z * s)
    }
}
impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        V3::new(-self.x, -self.y, -self.z)
    }
}

// ---------------------------------------------------------------- settings

struct Config {
    width: usize,
    height: usize,
    out: String,
    /// Camera elevation above the disk plane, degrees.
    incl_deg: f64,
    /// Camera distance from the singularity, in r_s.
    dist: f64,
    /// Horizontal field of view, degrees.
    fov_deg: f64,
    /// Samples per pixel along each axis (2 → 4 samples).
    ss: usize,
    exposure: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            width: 1600,
            height: 900,
            out: "blackhole.png".into(),
            incl_deg: 6.0,
            dist: 28.0,
            fov_deg: 55.0,
            ss: 2,
            exposure: 1.0,
        }
    }
}

fn parse_args() -> Config {
    let mut c = Config::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let key = args[i].as_str();
        if key == "-h" || key == "--help" {
            println!(
                "usage: blackhole [--width N] [--height N] [--out FILE] [--incl DEG] \
                 [--dist R] [--fov DEG] [--ss N] [--exposure X]"
            );
            std::process::exit(0);
        }
        let val = args.get(i + 1).unwrap_or_else(|| {
            eprintln!("missing value for {key}");
            std::process::exit(2)
        });
        let num = || -> f64 {
            val.parse().unwrap_or_else(|_| {
                eprintln!("bad number for {key}: {val}");
                std::process::exit(2)
            })
        };
        match key {
            "--width" => c.width = num() as usize,
            "--height" => c.height = num() as usize,
            "--out" => c.out = val.clone(),
            "--incl" => c.incl_deg = num(),
            "--dist" => c.dist = num(),
            "--fov" => c.fov_deg = num(),
            "--ss" => c.ss = (num() as usize).max(1),
            "--exposure" => c.exposure = num(),
            _ => {
                eprintln!("unknown option {key} (try --help)");
                std::process::exit(2)
            }
        }
        i += 2;
    }
    c
}

// ---------------------------------------------------------------- noise

fn hash3(x: i64, y: i64, z: i64) -> f64 {
    let mut h = (x as u64).wrapping_mul(0x9E3779B97F4A7C15)
        ^ (y as u64).wrapping_mul(0xC2B2AE3D27D4EB4F)
        ^ (z as u64).wrapping_mul(0x165667B19E3779F9);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51AFD7ED558CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CEB9FE1A85EC53);
    h ^= h >> 33;
    (h >> 11) as f64 / (1u64 << 53) as f64
}

fn value_noise(p: V3) -> f64 {
    let (fx, fy, fz) = (p.x.floor(), p.y.floor(), p.z.floor());
    let (ix, iy, iz) = (fx as i64, fy as i64, fz as i64);
    let s = |t: f64| t * t * (3.0 - 2.0 * t);
    let (ux, uy, uz) = (s(p.x - fx), s(p.y - fy), s(p.z - fz));
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    let c = |dx, dy, dz| hash3(ix + dx, iy + dy, iz + dz);
    lerp(
        lerp(lerp(c(0, 0, 0), c(1, 0, 0), ux), lerp(c(0, 1, 0), c(1, 1, 0), ux), uy),
        lerp(lerp(c(0, 0, 1), c(1, 0, 1), ux), lerp(c(0, 1, 1), c(1, 1, 1), ux), uy),
        uz,
    )
}

fn fbm(mut p: V3) -> f64 {
    let (mut sum, mut amp, mut norm) = (0.0, 0.5, 0.0);
    for _ in 0..5 {
        sum += amp * value_noise(p);
        norm += amp;
        amp *= 0.5;
        p = p * 2.03;
    }
    sum / norm
}

// ---------------------------------------------------------------- colour

/// Approximate sRGB-ish colour of a black body at temperature `t` kelvin,
/// returned as linear RGB with the brightest channel at 1.
fn blackbody(t: f64) -> [f64; 3] {
    let t = t.clamp(1000.0, 40000.0) / 100.0;
    let r = if t <= 66.0 {
        255.0
    } else {
        329.698727446 * (t - 60.0).powf(-0.1332047592)
    };
    let g = if t <= 66.0 {
        99.4708025861 * t.ln() - 161.1195681661
    } else {
        288.1221695283 * (t - 60.0).powf(-0.0755148492)
    };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.5177312231 * (t - 10.0).ln() - 305.0447927307
    };
    // to linear
    let lin = |c: f64| (c.clamp(0.0, 255.0) / 255.0).powf(2.2);
    [lin(r), lin(g), lin(b)]
}

// ---------------------------------------------------------------- scene

const DISK_IN: f64 = 3.0; // innermost stable circular orbit, 3 r_s
const DISK_OUT: f64 = 15.0;
const T_PEAK: f64 = 5500.0; // peak disk temperature, kelvin

/// Radial temperature profile shape (Shakura–Sunyaev thin disk), peak = 1.
fn disk_flux(r: f64) -> f64 {
    let f = |r: f64| r.powi(-3) * (1.0 - (DISK_IN / r).sqrt());
    let r_peak = DISK_IN * 49.0 / 36.0;
    (f(r) / f(r_peak)).max(0.0)
}

/// Light emitted towards the camera from the disk at `p`, for a photon
/// leaving along direction `n`. Returns (rgb, opacity).
fn disk_emission(p: V3, n: V3) -> ([f64; 3], f64) {
    let r = (p.x * p.x + p.z * p.z).sqrt();
    let flux = disk_flux(r);

    // Keplerian orbital velocity (M = 1/2 in these units), counter-clockwise about +y.
    let beta = (0.5 / r).sqrt().min(0.99);
    let gamma = 1.0 / (1.0 - beta * beta).sqrt();
    let vdir = V3::new(-p.z, 0.0, p.x) * (1.0 / r);
    let cos_t = vdir.dot(n);
    let g_doppler = 1.0 / (gamma * (1.0 - beta * cos_t));
    let g_grav = (1.0 - 1.0 / r).max(0.0).sqrt();
    let g = g_doppler * g_grav;

    // Swirling, orbit-stretched turbulence.
    let phi = p.z.atan2(p.x) + 1.8 * r.ln();
    let q = V3::new(phi.cos() * 2.2, phi.sin() * 2.2, r * 3.5);
    let turb = fbm(q);
    let streaks = 0.55 + 0.9 * turb * turb;

    // Soft edges.
    let edge_in = ((r - DISK_IN) / 0.4).clamp(0.0, 1.0);
    let edge_out = ((DISK_OUT - r) / 4.0).clamp(0.0, 1.0);
    let density = edge_in * edge_out * streaks;

    let t_obs = T_PEAK * flux.powf(0.25) * g;
    let col = blackbody(t_obs);
    let intensity = 0.9 * flux * g.powi(4) * streaks;

    let alpha = (0.95 * density).clamp(0.0, 1.0);
    ([col[0] * intensity, col[1] * intensity, col[2] * intensity], alpha)
}

fn background(d: V3) -> [f64; 3] {
    let mut c = [0.0f64; 3];

    // Faint galactic band tilted across the sky.
    let band_n = V3::new(0.25, 0.9, 0.35).norm();
    let b = d.dot(band_n);
    let haze = (-b * b * 18.0).exp() * (0.35 + 0.65 * fbm(d * 4.0));
    let dust = fbm(d * 9.0 + V3::new(7.0, 1.0, 3.0));
    let h = haze * (0.6 + 0.4 * dust) * 0.05;
    c[0] += h * 1.0;
    c[1] += h * 0.85;
    c[2] += h * 1.1;

    // Stars: a hashed grid over a cube map, one candidate per cell.
    let (ax, ay, az) = (d.x.abs(), d.y.abs(), d.z.abs());
    let (face, u, v) = if ax >= ay && ax >= az {
        (if d.x > 0.0 { 0 } else { 1 }, d.y / ax, d.z / ax)
    } else if ay >= az {
        (if d.y > 0.0 { 2 } else { 3 }, d.x / ay, d.z / ay)
    } else {
        (if d.z > 0.0 { 4 } else { 5 }, d.x / az, d.y / az)
    };
    for (res, chance, power) in [(700.0, 0.06, 1.0), (180.0, 0.05, 6.0)] {
        let (gu, gv) = ((u + 1.0) * 0.5 * res, (v + 1.0) * 0.5 * res);
        let (cu, cv) = (gu.floor(), gv.floor());
        let seed = (face as i64) * 1_000_003 + res as i64;
        if hash3(cu as i64, cv as i64, seed) < chance {
            let su = cu + 0.2 + 0.6 * hash3(cu as i64, cv as i64, seed + 1);
            let sv = cv + 0.2 + 0.6 * hash3(cu as i64, cv as i64, seed + 2);
            let dd = (gu - su).powi(2) + (gv - sv).powi(2);
            let size = if res > 500.0 { 0.06 } else { 0.012 };
            let mag = hash3(cu as i64, cv as i64, seed + 3).powi(3) * power;
            let temp = 3000.0 + 12000.0 * hash3(cu as i64, cv as i64, seed + 4);
            let sc = blackbody(temp);
            let s = mag * (-dd / size).exp();
            for k in 0..3 {
                c[k] += sc[k] * s;
            }
        }
    }
    c
}

// ---------------------------------------------------------------- tracer

fn accel(x: V3, h2: f64) -> V3 {
    let r2 = x.dot(x);
    let r5 = r2 * r2 * r2.sqrt();
    x * (-1.5 * h2 / r5)
}

fn trace(origin: V3, dir: V3, escape_r: f64) -> [f64; 3] {
    let mut x = origin;
    let mut v = dir;
    let h2 = x.cross(v).dot(x.cross(v));
    let mut col = [0.0f64; 3];
    let mut trans = 1.0f64;

    for _ in 0..4000 {
        let r = x.len();
        if r < 1.0 {
            break; // fell through the event horizon
        }
        if r > escape_r && x.dot(v) > 0.0 {
            let bg = background(v.norm());
            for k in 0..3 {
                col[k] += trans * bg[k];
            }
            break;
        }

        // Step size: small near the hole, large far away.
        let dt = (0.035 * r * r).clamp(0.01, 0.6 * r).min(2.0);

        // RK4
        let k1x = v;
        let k1v = accel(x, h2);
        let k2x = v + k1v * (dt * 0.5);
        let k2v = accel(x + k1x * (dt * 0.5), h2);
        let k3x = v + k2v * (dt * 0.5);
        let k3v = accel(x + k2x * (dt * 0.5), h2);
        let k4x = v + k3v * dt;
        let k4v = accel(x + k3x * dt, h2);
        let nx = x + (k1x + k2x * 2.0 + k3x * 2.0 + k4x) * (dt / 6.0);
        let nv = v + (k1v + k2v * 2.0 + k3v * 2.0 + k4v) * (dt / 6.0);

        // Did we cross the disk plane (y = 0)?
        if x.y * nx.y < 0.0 {
            let t = x.y / (x.y - nx.y);
            let p = x + (nx - x) * t;
            let rp = (p.x * p.x + p.z * p.z).sqrt();
            if rp > DISK_IN && rp < DISK_OUT {
                let (e, a) = disk_emission(p, -nv.norm());
                for k in 0..3 {
                    col[k] += trans * e[k] * a.max(0.05);
                }
                trans *= 1.0 - a;
                if trans < 0.01 {
                    break;
                }
            }
        }

        x = nx;
        v = nv;
    }
    col
}

// ---------------------------------------------------------------- post

fn blur(img: &mut [[f64; 3]], w: usize, h: usize, radius: usize) {
    let mut tmp = vec![[0.0; 3]; img.len()];
    let n = (2 * radius + 1) as f64;
    // horizontal
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut s = [0.0; 3];
            for dx in -(radius as isize)..=(radius as isize) {
                let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                let p = img[y * w + xx];
                for k in 0..3 {
                    s[k] += p[k];
                }
            }
            row[x] = [s[0] / n, s[1] / n, s[2] / n];
        }
    });
    // vertical
    img.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut s = [0.0; 3];
            for dy in -(radius as isize)..=(radius as isize) {
                let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                let p = tmp[yy * w + x];
                for k in 0..3 {
                    s[k] += p[k];
                }
            }
            row[x] = [s[0] / n, s[1] / n, s[2] / n];
        }
    });
}

fn aces(x: f64) -> f64 {
    let (a, b, c, d, e) = (2.51, 0.03, 2.43, 0.59, 0.14);
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

fn to_srgb(x: f64) -> u8 {
    let s = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

// ---------------------------------------------------------------- main

fn main() {
    let cfg = parse_args();
    let (w, h) = (cfg.width, cfg.height);

    let incl = cfg.incl_deg.to_radians();
    let cam = V3::new(0.0, incl.sin(), -incl.cos()) * cfg.dist;
    let fwd = (-cam).norm();
    let right = fwd.cross(V3::new(0.0, 1.0, 0.0)).norm();
    let up = right.cross(fwd);
    // slight roll for a less static composition
    let roll: f64 = -8f64.to_radians();
    let (right, up) = (
        right * roll.cos() + up * roll.sin(),
        up * roll.cos() - right * roll.sin(),
    );
    let half = (cfg.fov_deg.to_radians() * 0.5).tan();
    let aspect = h as f64 / w as f64;
    let escape_r = cfg.dist * 1.2 + 20.0;

    eprintln!(
        "rendering {w}x{h}, {} samples/pixel on {} threads…",
        cfg.ss * cfg.ss,
        rayon::current_num_threads()
    );
    let start = std::time::Instant::now();
    let done = std::sync::atomic::AtomicUsize::new(0);

    let mut hdr = vec![[0.0f64; 3]; w * h];
    hdr.par_chunks_mut(w).enumerate().for_each(|(py, row)| {
        for (px, out) in row.iter_mut().enumerate() {
            let mut acc = [0.0; 3];
            for sy in 0..cfg.ss {
                for sx in 0..cfg.ss {
                    let fx = (px as f64 + (sx as f64 + 0.5) / cfg.ss as f64) / w as f64;
                    let fy = (py as f64 + (sy as f64 + 0.5) / cfg.ss as f64) / h as f64;
                    let u = (2.0 * fx - 1.0) * half;
                    let v = (1.0 - 2.0 * fy) * half * aspect;
                    let dir = (fwd + right * u + up * v).norm();
                    let c = trace(cam, dir, escape_r);
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }
            let n = (cfg.ss * cfg.ss) as f64;
            *out = [acc[0] / n, acc[1] / n, acc[2] / n];
        }
        let d = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if d % (h / 20).max(1) == 0 {
            eprint!("\r  {:3}%", d * 100 / h);
        }
    });
    eprintln!("\r  traced in {:.1}s", start.elapsed().as_secs_f64());

    // Bloom: blur the bright parts and add them back.
    let mut glow: Vec<[f64; 3]> = hdr
        .iter()
        .map(|p| {
            let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
            let k = ((l - 0.8) / l.max(1e-9)).max(0.0);
            [p[0] * k, p[1] * k, p[2] * k]
        })
        .collect();
    let r = (w.max(h) / 120).max(1);
    for _ in 0..3 {
        blur(&mut glow, w, h, r);
    }
    let mut wide = glow.clone();
    for _ in 0..3 {
        blur(&mut wide, w, h, r * 4);
    }

    let mut img = image::RgbImage::new(w as u32, h as u32);
    for (i, px) in img.pixels_mut().enumerate() {
        let mut c = [0u8; 3];
        for k in 0..3 {
            let v = (hdr[i][k] + 0.25 * glow[i][k] + 0.2 * wide[i][k]) * cfg.exposure;
            c[k] = to_srgb(aces(v));
        }
        *px = image::Rgb(c);
    }
    img.save(&cfg.out).expect("failed to write image");
    eprintln!("wrote {} ({:.1}s total)", cfg.out, start.elapsed().as_secs_f64());
}
