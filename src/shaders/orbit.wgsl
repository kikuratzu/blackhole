// Pass 0, run when the camera's distance changes: the orbit table.
//
// A ray leaving the camera at angle psi to the direction of the hole
// follows u = 1/r as a function of its orbital angle phi:
//     u'' + u = 1.5 u^2,  u(0) = 1 / r0,  u'(0) = u(0) cot psi
// (see trace.wgsl). Each row of the table is one such orbit, integrated
// once here, finely, instead of by every pixel every frame. Along the row:
// u, u' and the path length so far, at evenly spaced phi from 0 to where
// the orbit ends: at the horizon, where it leaves the scene (beyond esc_u),
// or after three turns. The row's metadata: that end angle, how it ends
// (0 horizon, 1 leaves, 2 still winding), the direction it leaves in
// (orbital angle at infinity) and the largest u it reaches (1 / its
// closest approach to the hole).

struct OrbitParams {
    r0: f32,
    esc_u: f32,
    g_lo: f32,
    g_step: f32,
    // Cosine and sine of the critical angle.
    cos_c: f32,
    sin_c: f32,
    x_lo: f32,
    x_hi: f32,
};

@group(0) @binding(0) var<uniform> P: OrbitParams;
@group(0) @binding(1) var orbit_out: texture_storage_2d<rgba32float, write>;
@group(0) @binding(2) var<storage, read_write> orbit_meta: array<vec4<f32>>;

// Integration step in phi: RK4 errors stay near 1e-9 (the marching tracer's
// steps were up to 15 times longer), and u changes by at most a tenth.
// Finer would only add up more rounding.
fn fine_step(u: f32, du: f32) -> f32 {
    let hm = clamp(0.015 / u, 0.002, 0.05);
    return min(hm, 0.1 * u * inverseSqrt(u * u + du * du));
}

// d/dphi of (u, u', path length).
fn deriv(y: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(y.y, 1.5 * y.x * y.x - y.x, sqrt(y.x * y.x + y.y * y.y) / (y.x * y.x));
}

fn rk4(y: vec3<f32>, h: f32) -> vec3<f32> {
    let k1 = deriv(y);
    let k2 = deriv(y + 0.5 * h * k1);
    let k3 = deriv(y + 0.5 * h * k2);
    let k4 = deriv(y + h * k3);
    return y + h / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4);
}

// The row's angle from the critical one: orbit_map inverted by bisection.
fn row_x(j: u32) -> f32 {
    let target_g = P.g_lo + f32(j) * P.g_step;
    var lo = P.x_lo;
    var hi = P.x_hi;
    for (var it = 0; it < 48; it++) {
        let mid = 0.5 * (lo + hi);
        if (orbit_map(mid) < target_g) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return 0.5 * (lo + hi);
}

@compute @workgroup_size(64)
fn cs_orbit(@builtin(global_invocation_id) gid: vec3<u32>) {
    let j = gid.x;
    if (j >= ORBIT_ROWS) {
        return;
    }
    // u'(0) = u(0) cot(psi), psi = critical angle + x.
    let sc = sin_cos(row_x(j));
    let sin_psi = max(P.sin_c * sc.y + P.cos_c * sc.x, 1e-7);
    let cos_psi = P.cos_c * sc.y - P.sin_c * sc.x;
    let u0 = 1.0 / P.r0;
    let start = vec3<f32>(u0, u0 * cos_psi / sin_psi, 0.0);

    // First, where the orbit ends. (The angle is summed with compensation:
    // thousands of steps rounded the same way would drift by 1e-3.)
    var y = start;
    var phi = 0.0;
    var phi_lost = 0.0;
    var fate = 2.0;
    var phi_inf = 0.0;
    var u_max = y.x;
    for (var it = 0; it < 40000; it++) {
        if (y.x < P.esc_u && y.y < -ESC_SLOPE * y.x) {
            fate = 1.0;
            phi_inf = phi + tail_angle(y.x, y.y);
            break;
        }
        if (phi >= ORBIT_PHI_MAX) {
            break;
        }
        let h = min(fine_step(y.x, y.y), ORBIT_PHI_MAX - phi);
        let yn = rk4(y, h);
        if (yn.x >= 1.0) {
            fate = 0.0;
            u_max = 1.0;
            break;
        }
        y = yn;
        u_max = max(u_max, y.x);
        let add = h - phi_lost;
        let sum = phi + add;
        phi_lost = (sum - phi) - add;
        phi = sum;
    }
    let stop = phi;
    orbit_meta[j] = vec4<f32>(stop, fate, phi_inf, u_max);

    // Then the samples, at evenly spaced angles up to the end.
    let n = f32(ORBIT_COLS - 1u);
    let span = stop / n;
    y = start;
    textureStore(orbit_out, vec2<u32>(0u, j), vec4<f32>(y, 0.0));
    for (var k = 1u; k < ORBIT_COLS; k++) {
        if (span > 0.0) {
            let sub = clamp(ceil(span / fine_step(y.x, y.y)), 1.0, 64.0);
            let h = span / sub;
            for (var i = 0; i < i32(sub); i++) {
                y = rk4(y, h);
            }
        }
        textureStore(orbit_out, vec2<u32>(k, j), vec4<f32>(y, 0.0));
    }
}
