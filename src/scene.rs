//! The scene: camera, the floating panels (windows and tabs), their motion in
//! the hole's gravity, and a CPU copy of the GPU ray tracer. Picking and
//! dragging follow the same bent light paths that are drawn, so a panel seen
//! through the lens can be grabbed exactly where it appears.

use crate::render::GpuPanel;
use glam::{DVec2, DVec3};

/// GM in units where r_s = 1 and c = 1.
pub const GM: f64 = 0.5;
pub const DISK_IN: f64 = 3.0;
/// Quasar jets: how far out they reach (must match JET_LEN in trace.wgsl).
pub const JET_LEN: f64 = 420.0;
/// Where the jets' plasma is gone for good.
const JET_END: f64 = JET_LEN + 40.0;

/// Distance a jet front has run `t` real seconds after a launch or a
/// cut-off: slow at first, so the start shows up close, then racing out
/// (the whole length in about four seconds, a show of the launch).
fn jet_front(t: f64) -> f64 {
    2.2 * ((1.35 * t).exp() - 1.0) + 3.0 * t
}
/// Real seconds the disk takes to swell or shrink back on a switch.
const QUASAR_SWITCH_SECONDS: f64 = 1.8;
pub const DISK_OUT: f64 = 14.0;
/// The quasar's disk: how far out it reaches, and the width of the edge of
/// its lit part, which sweeps out as the hole starts feeding hard and back
/// in as it stops (must match QD_OUT, QD_FRONT in trace.wgsl).
const QDISK_OUT: f64 = 70.0;
const QDISK_FRONT: f64 = 8.0;
/// Turning rate of its spiral arms (radians per unit of time): the orbital
/// rate at r = 10, so gas inside overtakes them and gas outside lags.
pub const QDISK_PATTERN: f64 = 0.02236;
pub const MAX_PANELS: usize = 32;

// Integration constants shared with trace.wgsl.
const MAX_STEPS: usize = 400;
/// Ray step in orbital angle: H_COEF * r, kept within [H_MIN, H_MAX], and
/// never more than STEP_K * r of path. Light bends strongly only close to
/// the hole, so steps can grow with distance (shared with trace.wgsl).
pub const H_MIN: f64 = 0.05;
pub const H_COEF: f64 = 0.02;
pub const H_MAX: f64 = 0.3;
pub const STEP_K: f64 = 0.3;

pub fn step_size(u: f64, du: f64) -> f64 {
    (H_COEF / u).clamp(H_MIN, H_MAX).min(STEP_K * u / (u * u + du * du).sqrt())
}

/// Real seconds an object takes to fade at the horizon.
const FALL_SECONDS: f64 = 3.2;
/// Real seconds a panel takes to fade away when its window or tab closes.
const LEAVE_SECONDS: f32 = 0.7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Window,
    Tab,
}

/// What a panel shows, so it can be kept up to date.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Source {
    /// A picture only: the demo panels.
    Static,
    /// A real window: niri's window id, or the HWND on Windows.
    Window(u64),
    /// A Firefox tab, by the extension's tab id.
    Tab(u64),
    /// A Firefox tab read from the session file, by a key made from its
    /// title and site.
    Session(u64),
    /// A window of a program running inside the black hole: live, and used
    /// through its panel.
    App(u32),
}

#[derive(Clone, Copy, Debug)]
pub enum Motion {
    /// Floating in place.
    Parked { anchor: DVec3 },
    /// Gliding to a spot, then parking there or setting off with `orbit_vel`.
    Homing { target: DVec3, orbit_vel: Option<DVec3> },
    /// Moving freely under gravity.
    Free,
    /// Being dragged.
    Held,
    /// Crossing the horizon.
    Falling { t: f64, r0: f64 },
}

pub struct PanelObj {
    pub kind: Kind,
    pub source: Source,
    pub layer: u32,
    pub uv_scale: [f32; 2],
    pub half: DVec2,
    pub title: String,
    /// What the picture was drawn from (title, app, site), to notice changes.
    pub label: String,
    pub pos: DVec3,
    pub vel: DVec3,
    pub motion: Motion,
    pub highlight: f32,
    pub fade: f32,
    pub stretch: f64,
    /// Overall size factor: panels are squeezed near the hole.
    pub shrink: f64,
    /// Progress of the panel's appearance (it grows in); may start below 0
    /// to wait its turn.
    pub appear: f32,
    pub gone: bool,
    /// Its window or tab has closed: it fades away, then is `dead`.
    pub leaving: bool,
    /// To be removed from the scene (see `reap`).
    pub dead: bool,
    pub phase: f64,
}

/// What a new panel shows and how big it is.
pub struct PanelSpec {
    pub kind: Kind,
    pub source: Source,
    /// Its picture's layer in the GPU texture array of its kind.
    pub layer: u32,
    pub uv_scale: [f32; 2],
    pub half: DVec2,
    pub title: String,
    pub label: String,
}

/// Where window number `rank` of `n` lives: on an arc behind the hole as
/// seen from the camera (`side`, `back`), fanning out from the middle.
fn window_home(rank: usize, n: usize, side: DVec3, back: DVec3) -> DVec3 {
    let n = n.max(1) as f64;
    let k = rank as f64;
    // Fan out from the middle: 0, +1, -1, +2, -2 ...
    let order = if rank % 2 == 1 { (k + 1.0) / 2.0 } else { -k / 2.0 };
    let spread = (n - 1.0).max(1.0);
    let theta = order / spread * 2.0 * 1.35_f64.min(0.35 * n);
    let radius = 17.0 + 1.5 * (k % 2.0);
    let height = 4.2 + 1.4 * ((k * 1.7).sin());
    side * (theta.sin() * radius) + back * (theta.cos() * radius) + DVec3::Y * height
}

/// Tab number `i` of `n`: a place in a belt of inclined orbits, and the
/// velocity that keeps it on its orbit.
fn tab_home(i: usize, n: usize) -> (DVec3, DVec3) {
    let n = n.max(1) as f64;
    let r = 9.5 + 6.5 * (i as f64 / n) + 0.8 * hash01(i, 7);
    let incl = (0.10 + 0.22 * hash01(i, 8)) * if i % 2 == 0 { 1.0 } else { -1.0 };
    let node = hash01(i, 9) * std::f64::consts::TAU;
    let ph = (i as f64 / n) * std::f64::consts::TAU * 2.618 + hash01(i, 10);
    let nodev = DVec3::new(node.cos(), 0.0, node.sin());
    let w = DVec3::new(-node.sin(), 0.0, node.cos()) * incl.cos() + DVec3::Y * incl.sin();
    let pos = (nodev * ph.cos() + w * ph.sin()) * r;
    let vel = (w * ph.cos() - nodev * ph.sin()) * circular_speed(r);
    (pos, vel)
}

// ---------------------------------------------------------------- camera

pub struct Camera {
    pub yaw: f64,
    pub pitch: f64,
    pub dist: f64,
    pub t_yaw: f64,
    pub t_pitch: f64,
    pub t_dist: f64,
    pub fov_y: f64,
}

#[derive(Clone, Copy)]
pub struct Basis {
    pub pos: DVec3,
    pub fwd: DVec3,
    pub right: DVec3,
    pub up: DVec3,
    pub tan_half: f64,
    pub aspect: f64,
}

impl Basis {
    /// Ray direction through normalised device coordinates (y up).
    pub fn ray(&self, ndc: DVec2) -> DVec3 {
        (self.fwd + self.right * (ndc.x * self.tan_half * self.aspect) + self.up * (ndc.y * self.tan_half))
            .normalize()
    }
}

impl Camera {
    pub fn new() -> Self {
        let (yaw, pitch, dist) = (0.0, 0.11, 30.0);
        Camera { yaw, pitch, dist, t_yaw: yaw, t_pitch: pitch, t_dist: dist, fov_y: 50f64.to_radians() }
    }

    pub fn update(&mut self, dt: f64) {
        let k = 1.0 - (-dt * 9.0).exp();
        self.t_pitch = self.t_pitch.clamp(-1.35, 1.35);
        self.t_dist = self.t_dist.clamp(6.0, 90.0);
        self.yaw += (self.t_yaw - self.yaw) * k;
        self.pitch += (self.t_pitch - self.pitch) * k;
        self.dist *= (self.t_dist / self.dist).powf(k);
    }

    pub fn basis(&self, aspect: f64) -> Basis {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let pos = DVec3::new(cp * sy, sp, -cp * cy) * self.dist;
        let fwd = (-pos).normalize();
        let right = fwd.cross(DVec3::Y).normalize();
        let up = right.cross(fwd);
        Basis { pos, fwd, right, up, tan_half: (self.fov_y * 0.5).tan(), aspect }
    }
}

// ---------------------------------------------------------------- geometry

/// A panel as a flat parallelogram, in the form both tracers use.
#[derive(Clone, Copy)]
pub struct Geom {
    pub center: DVec3,
    pub normal: DVec3,
    pub d: f64,
    pub d1: DVec3,
    pub d2: DVec3,
    pub hw: f64,
    pub hh: f64,
    pub rc: f64,
    pub bound: f64,
    /// Unstretched half axes (camera right and up, scaled).
    pub ax: DVec3,
    pub ay: DVec3,
    /// Actual (possibly stretched) half axes.
    pub sa: DVec3,
    pub sb: DVec3,
}

impl Geom {
    pub fn inside(&self, a: f64, b: f64) -> bool {
        if a.abs() > 1.0 || b.abs() > 1.0 {
            return false;
        }
        let qx = a.abs() * self.hw - (self.hw - self.rc);
        let qy = b.abs() * self.hh - (self.hh - self.rc);
        if qx <= 0.0 || qy <= 0.0 {
            return true;
        }
        qx * qx + qy * qy <= self.rc * self.rc
    }
}

impl PanelObj {
    /// It shows a window of a program running inside the black hole.
    pub fn is_app(&self) -> bool {
        matches!(self.source, Source::App(_))
    }

    /// A program's window someone has put somewhere (or is moving): it is
    /// not rearranged.
    pub fn in_use(&self) -> bool {
        self.is_app() && !self.gone && matches!(self.motion, Motion::Parked { .. } | Motion::Held)
    }

    /// Size factor while appearing: grows in with a slight overshoot.
    pub fn appear_scale(&self) -> f64 {
        let x = (self.appear as f64).clamp(0.0, 1.0) - 1.0;
        (1.0 + 2.70158 * x * x * x + 1.70158 * x * x).max(0.01)
    }

    /// Extra frequency factor while crossing the horizon: seen from afar,
    /// light from something falling in is redshifted away exponentially.
    pub fn redshift(&self) -> f64 {
        match self.motion {
            Motion::Falling { t, .. } => (-3.2 * t.min(1.0)).exp(),
            _ => 1.0,
        }
    }
}

/// Where a panel at `pos` of half size `half` shows from `b`: its middle
/// and half sizes in halves of the view, and how far it is ahead.
struct OnScreen {
    x: f64,
    y: f64,
    hw: f64,
    hh: f64,
    z: f64,
}

impl OnScreen {
    fn area(&self) -> f64 {
        4.0 * self.hw * self.hh
    }

    fn overlap(&self, o: &OnScreen) -> f64 {
        let ox = ((self.x + self.hw).min(o.x + o.hw) - (self.x - self.hw).max(o.x - o.hw)).max(0.0);
        let oy = ((self.y + self.hh).min(o.y + o.hh) - (self.y - self.hh).max(o.y - o.hh)).max(0.0);
        ox * oy
    }
}

fn on_screen(b: &Basis, pos: DVec3, half: DVec2) -> Option<OnScreen> {
    let d = pos - b.pos;
    let z = d.dot(b.fwd);
    (z > 0.1).then(|| {
        let (sx, sy) = (z * b.tan_half * b.aspect, z * b.tan_half);
        OnScreen { x: d.dot(b.right) / sx, y: d.dot(b.up) / sy, hw: half.x / sx, hh: half.y / sy, z }
    })
}

pub fn geom(p: &PanelObj, b: &Basis) -> Geom {
    let k = p.shrink * p.appear_scale();
    let ax = b.right * (p.half.x * k);
    let ay = b.up * (p.half.y * k);
    let (mut a, mut c) = (ax, ay);
    if p.stretch > 1.0001 {
        // Tidal stretching: longer along the radius, much thinner across it.
        let rh = p.pos.normalize_or_zero();
        let s = p.stretch;
        let f = |x: DVec3| {
            let along = rh * x.dot(rh);
            (x - along) / s + along * s.sqrt()
        };
        a = f(a);
        c = f(c);
    }
    let normal = a.cross(c).normalize_or(-b.fwd);
    let (aa, ac, cc) = (a.dot(a), a.dot(c), c.dot(c));
    let det = (aa * cc - ac * ac).max(1e-12);
    let hw = aa.sqrt();
    let hh = cc.sqrt();
    let corner: f64 = match p.kind {
        Kind::Window => 0.14,
        Kind::Tab => 0.11,
    };
    Geom {
        center: p.pos,
        normal,
        d: normal.dot(p.pos),
        d1: (a * cc - c * ac) / det,
        d2: (c * aa - a * ac) / det,
        hw,
        hh,
        rc: corner.min(hw.min(hh) * 0.5),
        bound: hw + hh,
        ax,
        ay,
        sa: a,
        sb: c,
    }
}

// ---------------------------------------------------------------- CPU tracer

pub struct Segment {
    pub p0: DVec3,
    pub p1: DVec3,
    pub len: f64,
    pub path0: f64,
}

pub enum End {
    Captured,
    Escaped,
    Stopped,
    Exhausted,
}

/// Marches a light ray exactly as trace.wgsl does, handing each straight
/// segment to `f` until it returns true.
pub fn march(cam: DVec3, dir: DVec3, esc_u: f64, mut f: impl FnMut(&Segment) -> bool) -> End {
    let r0 = cam.length();
    let e1 = cam / r0;
    let cos_psi = dir.dot(e1);
    let perp = dir - e1 * cos_psi;
    let mut sin_psi = perp.length();
    let e2 = if sin_psi < 1e-9 {
        sin_psi = 1e-9;
        let helper = if e1.x.abs() > 0.9 { DVec3::Y } else { DVec3::X };
        e1.cross(helper).normalize()
    } else {
        perp / sin_psi
    };
    let mut u = 1.0 / r0;
    let mut du = -u * cos_psi / sin_psi;
    let mut phi = 0.0f64;
    let mut pos = cam;
    let mut path = 0.0;
    for _ in 0..MAX_STEPS {
        let h = step_size(u, du);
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
        if un >= 1.0 {
            return End::Captured;
        }
        let posn = (e1 * phin.cos() + e2 * phin.sin()) / un;
        let seg = Segment { p0: pos, p1: posn, len: (posn - pos).length(), path0: path };
        if f(&seg) {
            return End::Stopped;
        }
        path += seg.len;
        u = un;
        du = dun;
        phi = phin;
        pos = posn;
        if u < esc_u && du < 0.0 {
            return End::Escaped;
        }
    }
    End::Exhausted
}

pub struct Hit {
    /// Index into the geometry list.
    pub index: usize,
    pub a: f64,
    pub b: f64,
    /// Path length from the camera to the hit.
    pub s: f64,
}

pub fn pick(cam: DVec3, dir: DVec3, esc_u: f64, geoms: &[Geom]) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    march(cam, dir, esc_u, |seg| {
        let mut bt = 2.0;
        for (i, g) in geoms.iter().enumerate() {
            let s0 = g.normal.dot(seg.p0) - g.d;
            let s1 = g.normal.dot(seg.p1) - g.d;
            if s0 * s1 <= 0.0 && s0 != s1 {
                let t = s0 / (s0 - s1);
                if t < bt {
                    let q = seg.p0 + (seg.p1 - seg.p0) * t - g.center;
                    let (a, b) = (q.dot(g.d1), q.dot(g.d2));
                    if g.inside(a, b) {
                        bt = t;
                        best = Some(Hit { index: i, a, b, s: seg.path0 + seg.len * t });
                    }
                }
            }
        }
        bt <= 1.0
    });
    best
}

/// Where the (bent) ray first crosses the plane of panel `g`, inside the
/// panel or not, in the panel's coordinates: for a pointer that has left a
/// program's window while holding a button down on it.
pub fn cross(cam: DVec3, dir: DVec3, esc_u: f64, g: &Geom) -> Option<(f64, f64)> {
    let mut found = None;
    march(cam, dir, esc_u, |seg| {
        let s0 = g.normal.dot(seg.p0) - g.d;
        let s1 = g.normal.dot(seg.p1) - g.d;
        if s0 * s1 <= 0.0 && s0 != s1 {
            let q = seg.p0 + (seg.p1 - seg.p0) * (s0 / (s0 - s1)) - g.center;
            found = Some((q.dot(g.d1), q.dot(g.d2)));
            return true;
        }
        false
    });
    found
}

/// The point a path length `s` along the (bent) ray.
pub fn point_at(cam: DVec3, dir: DVec3, esc_u: f64, s: f64) -> DVec3 {
    let mut found = None;
    let mut last = cam;
    let mut last_dir = dir;
    let mut walked = 0.0;
    let end = march(cam, dir, esc_u, |seg| {
        if seg.path0 + seg.len >= s {
            let t = ((s - seg.path0) / seg.len.max(1e-9)).clamp(0.0, 1.0);
            found = Some(seg.p0 + (seg.p1 - seg.p0) * t);
            return true;
        }
        last = seg.p1;
        last_dir = (seg.p1 - seg.p0).normalize_or(last_dir);
        walked = seg.path0 + seg.len;
        false
    });
    match (found, end) {
        (Some(p), _) => p,
        (None, End::Captured) => last,
        (None, _) => last + last_dir * (s - walked).max(0.0),
    }
}

// ---------------------------------------------------------------- physics

/// Paczyński–Wiita gravity: Newtonian form with the right ISCO and plunge.
fn accel(p: DVec3) -> DVec3 {
    let r = p.length().max(1.05);
    -p / r * (GM / ((r - 1.0) * (r - 1.0)))
}

pub fn circular_speed(r: f64) -> f64 {
    (GM * r).sqrt() / (r - 1.0)
}

// ---------------------------------------------------------------- scene

/// One outburst of the jets: plasma between its tail and its head (distance
/// from the hole along the axis). The head runs out from the launch; the
/// tail follows once the jets have been cut off.
#[derive(Clone, Copy, Debug)]
pub struct JetEpisode {
    /// Real seconds since the launch (negative: no episode).
    pub age: f64,
    /// Real seconds since the cut-off, if there was one.
    pub off_age: Option<f64>,
}

impl JetEpisode {
    pub const NONE: JetEpisode = JetEpisode { age: -1.0, off_age: None };
    pub fn launch() -> JetEpisode {
        JetEpisode { age: 0.0, off_age: None }
    }
    pub fn head(&self) -> f64 {
        if self.age < 0.0 { -100.0 } else { jet_front(self.age).min(JET_END) }
    }
    pub fn tail(&self) -> f64 {
        match self.off_age {
            Some(t) if self.age >= 0.0 => jet_front(t).min(JET_END),
            _ => -100.0,
        }
    }
    pub fn alive(&self) -> bool {
        self.age >= 0.0 && self.tail() < JET_END
    }
    /// Still being launched from the hole.
    pub fn fed(&self) -> bool {
        self.age >= 0.0 && self.off_age.is_none()
    }
}

pub struct Scene {
    pub panels: Vec<PanelObj>,
    pub cam: Camera,
    pub time: f64,
    pub time_scale: f64,
    pub paused: bool,
    pub doppler: f32,
    pub doppler_target: f32,
    pub auto_orbit: bool,
    pub events: Vec<String>,
    /// Quasar mode: the hole feeds hard, the disk blazes and jets fire.
    pub quasar: bool,
    /// 0..1, how far the switch to quasar has gone (linear; eased on use).
    pub quasar_mix: f64,
    /// Jet episodes, newest first: the current one and the remnants of
    /// earlier ones still flying away.
    pub jets: [JetEpisode; 3],
    /// How far from the camera a program's window shows at its own size
    /// (one pixel of it on one of the screen), and the screen's aspect: the
    /// app keeps them up to date.
    pub near: f64,
    pub aspect: f64,
}

fn hash01(i: usize, salt: u64) -> f64 {
    let mut h = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 31;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 29;
    (h >> 11) as f64 / (1u64 << 53) as f64
}

impl Scene {
    pub fn new() -> Self {
        Scene {
            panels: Vec::new(),
            cam: Camera::new(),
            time: 0.0,
            time_scale: 6.0,
            paused: false,
            doppler: 1.0,
            doppler_target: 1.0,
            auto_orbit: true,
            events: Vec::new(),
            quasar: false,
            quasar_mix: 0.0,
            near: 8.0,
            aspect: 1.6,
            jets: [JetEpisode::NONE; 3],
        }
    }

    /// Switches between a quiet black hole and a quasar. The disk swells or
    /// shrinks back over a couple of seconds; jets launch from the poles, or
    /// are cut off at the base and fly away.
    pub fn set_quasar(&mut self, on: bool) {
        if on == self.quasar {
            return;
        }
        self.quasar = on;
        if on {
            // Older episodes move down; the oldest, if any still flies
            // (only when switching back and forth fast), is far out by now.
            if self.jets[0].alive() {
                self.jets.rotate_right(1);
            }
            self.jets[0] = JetEpisode::launch();
        } else if self.jets[0].fed() {
            self.jets[0].off_age = Some(0.0);
        }
    }

    /// Quasar mode fully developed, as if it had always been on.
    pub fn set_quasar_now(&mut self, on: bool) {
        self.quasar = on;
        self.quasar_mix = if on { 1.0 } else { 0.0 };
        self.jets = [JetEpisode::NONE; 3];
        if on {
            self.jets[0] = JetEpisode { age: 100.0, off_age: None };
        }
    }

    /// Eased 0..1 amount of quasar: drives how far its disk is lit.
    pub fn quasar_amount(&self) -> f64 {
        let x = self.quasar_mix.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    }

    /// Radius out to which the quasar's disk is lit: the inner edge of the
    /// disk when quiet (nothing lit), past its rim when fully fed.
    pub fn qdisk_front(&self) -> f64 {
        let lo = DISK_IN * 0.9;
        lo + self.quasar_amount() * (QDISK_OUT + QDISK_FRONT - lo)
    }

    /// Radius within which the disk gives light.
    pub fn disk_out(&self) -> f64 {
        DISK_OUT.max(self.qdisk_front().min(QDISK_OUT))
    }

    fn update_quasar(&mut self, dt_real: f64) {
        let target = if self.quasar { 1.0 } else { 0.0 };
        let step = dt_real / QUASAR_SWITCH_SECONDS;
        self.quasar_mix += (target - self.quasar_mix).clamp(-step, step);
        for j in &mut self.jets {
            if j.age < 0.0 {
                continue;
            }
            j.age = (j.age + dt_real).min(100.0);
            if let Some(t) = &mut j.off_age {
                *t += dt_real;
            }
            if !j.alive() {
                *j = JetEpisode::NONE;
            }
        }
    }

    fn push_panel(&mut self, spec: PanelSpec, pos: DVec3, appear: f32) {
        let i = self.panels.len();
        self.panels.push(PanelObj {
            kind: spec.kind,
            source: spec.source,
            layer: spec.layer,
            uv_scale: spec.uv_scale,
            half: spec.half,
            title: spec.title,
            label: spec.label,
            pos,
            vel: DVec3::ZERO,
            motion: Motion::Homing { target: pos, orbit_vel: None },
            highlight: 0.0,
            fade: 1.0,
            stretch: 1.0,
            shrink: 1.0,
            appear,
            gone: false,
            leaving: false,
            dead: false,
            phase: hash01(i, 3) * std::f64::consts::TAU,
        });
    }

    /// Adds a panel; call `arrange` once all have been added.
    pub fn add_panel(&mut self, spec: PanelSpec) {
        let i = self.panels.len();
        // Start far away, so panels sweep in when they are arranged.
        let a = hash01(i, 1) * std::f64::consts::TAU;
        let start = DVec3::new(a.cos() * 60.0, 6.0 + 10.0 * hash01(i, 2), a.sin() * 60.0 + 30.0);
        self.push_panel(spec, start, -0.07 * i as f32);
    }

    /// Adds a panel for a window or tab that has just opened: it grows in at
    /// a free place among the others of its kind.
    pub fn add_live_panel(&mut self, spec: PanelSpec) {
        let (target, orbit_vel) = self.free_home(spec.kind);
        self.push_panel(spec, target, 0.0);
        if let Some(p) = self.panels.last_mut() {
            p.motion = Motion::Homing { target, orbit_vel };
        }
    }

    /// Adds the panel of a program's window that has just opened: it grows
    /// in where it is put, and holds still there.
    pub fn add_app_panel(&mut self, spec: PanelSpec, at: DVec3) {
        self.push_panel(spec, at, 0.0);
        if let Some(p) = self.panels.last_mut() {
            p.motion = Motion::Parked { anchor: at };
        }
    }

    /// Where a program's window of half size `half` goes: in front of the
    /// camera, at the distance it shows at its own size, to the left (as far
    /// as it stays on screen), so that the hole stays in view on the right. If that place is taken (by
    /// one of `taken`), the next one in a cascade: down and right, and a
    /// little nearer, so the newer window is in front.
    pub fn app_spot(&self, half: DVec2, taken: &[DVec3]) -> DVec3 {
        let b = self.cam.basis(self.aspect);
        // At its own size, unless the view is too small for that: then
        // farther, to take at most 80% of it either way (room is left to
        // click beside it). Not too near the hole when the camera is.
        let fit = (half.y / (0.8 * b.tan_half)).max(half.x / (0.8 * b.tan_half * self.aspect));
        let d = self.near.max(fit).min(self.cam.dist - 3.5).max(2.0);
        // Half the view's width there; the window is kept on screen.
        let half_view = d * b.tan_half * self.aspect;
        let x = -(half_view * 0.94 - half.x).clamp(0.0, half.x * 0.85);
        let spot = |k: f64| b.pos + b.fwd * (d - 0.2 * k) + b.right * (x + 0.5 * k) - b.up * (0.35 * k);
        (0..12)
            .map(|k| spot(k as f64))
            .find(|s| taken.iter().all(|t| t.distance(*s) > 0.3))
            .unwrap_or_else(|| spot(0.0))
    }

    /// Whether panel `i` is in sight from `b`: on screen, in front of the
    /// hole, and not a speck.
    pub fn in_sight(&self, i: usize, b: &Basis) -> bool {
        let Some(p) = self.panels.get(i) else { return false };
        if p.gone || p.leaving || p.dead || matches!(p.motion, Motion::Falling { .. }) {
            return false;
        }
        let Some(r) = on_screen(b, p.pos, p.half) else { return false };
        r.x.abs() < 0.9 && r.y.abs() < 0.9 && r.hh > 0.08 && r.z < self.cam.dist
    }

    /// Puts program window `i` in front of the program windows it overlaps
    /// on screen (seen from `b`). They trade distances, each moving along
    /// its line of sight: none moves on screen, and switching back and
    /// forth does not make them creep nearer.
    pub fn raise(&mut self, i: usize, b: &Basis) {
        let at = |p: &PanelObj| match p.motion {
            Motion::Homing { target, .. } => target,
            Motion::Parked { anchor } => anchor,
            _ => p.pos,
        };
        let Some(p) = self.panels.get(i) else { return };
        let Some(me) = on_screen(b, at(p), p.half) else { return };
        let mut group = vec![(i, me.z)];
        for (j, q) in self.panels.iter().enumerate() {
            let settled = matches!(q.motion, Motion::Parked { .. } | Motion::Homing { .. });
            if j == i || !q.is_app() || q.gone || q.leaving || q.dead || !settled {
                continue;
            }
            let Some(o) = on_screen(b, at(q), q.half) else { continue };
            if o.z < me.z && me.overlap(&o) > 0.1 * me.area() {
                group.push((j, o.z));
            }
        }
        if group.len() < 2 {
            return;
        }
        let mut depths: Vec<f64> = group.iter().map(|g| g.1).collect();
        depths.sort_by(f64::total_cmp);
        let mut order: Vec<(usize, f64)> = group[1..].to_vec();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        order.insert(0, group[0]);
        for ((j, z_old), z_new) in order.into_iter().zip(depths) {
            let p = &mut self.panels[j];
            let target = b.pos + (at(p) - b.pos) * (z_new / z_old);
            p.vel = DVec3::ZERO;
            p.motion = Motion::Homing { target, orbit_vel: None };
        }
    }

    /// Brings panel `i` in front of the camera, where it can be read or used
    /// (out of the hole again if it fell in), to stay there.
    pub fn bring_forward(&mut self, i: usize) {
        let Some(p) = self.panels.get(i) else { return };
        if p.leaving || p.dead {
            return;
        }
        let taken: Vec<DVec3> =
            self.panels.iter().enumerate().filter(|&(j, q)| j != i && q.in_use()).map(|(_, q)| q.pos).collect();
        let spot = self.app_spot(p.half, &taken);
        let p = &mut self.panels[i];
        p.gone = false;
        p.stretch = 1.0;
        p.shrink = 1.0;
        if matches!(p.motion, Motion::Falling { .. }) || p.fade < 0.05 {
            let a = p.phase;
            p.pos = DVec3::new(a.cos() * 60.0, 8.0, a.sin() * 60.0 + 30.0);
            p.fade = 1.0;
            p.appear = 0.0;
        }
        p.vel = DVec3::ZERO;
        p.motion = Motion::Homing { target: spot, orbit_vel: None };
    }

    /// The first texture layer of `kind` (out of `layers`) no panel uses.
    pub fn free_layer(&self, kind: Kind, layers: u32) -> Option<u32> {
        (0..layers).find(|&l| !self.panels.iter().any(|p| p.kind == kind && p.layer == l))
    }

    /// Lets the panels showing `source` fade away (at once if they are
    /// already gone into the hole). False if there were none.
    pub fn evaporate(&mut self, source: Source) -> bool {
        let mut any = false;
        for i in 0..self.panels.len() {
            if self.panels[i].source == source {
                any |= self.evaporate_at(i);
            }
        }
        any
    }

    /// Lets panel `i` fade away.
    pub fn evaporate_at(&mut self, i: usize) -> bool {
        let Some(p) = self.panels.get_mut(i) else { return false };
        if p.leaving || p.dead {
            return false;
        }
        if p.gone {
            p.dead = true;
        } else {
            p.leaving = true;
        }
        true
    }

    /// Removes dead panels. Returns, if any were removed, where each panel
    /// went: its new index, or None for the removed ones.
    pub fn reap(&mut self) -> Option<Vec<Option<usize>>> {
        if !self.panels.iter().any(|p| p.dead) {
            return None;
        }
        let mut next = 0;
        let map = self
            .panels
            .iter()
            .map(|p| {
                if p.dead {
                    None
                } else {
                    next += 1;
                    Some(next - 1)
                }
            })
            .collect();
        self.panels.retain(|p| !p.dead);
        Some(map)
    }

    /// The camera's view across the hole, flattened: (side, back).
    fn view_axes(&self) -> (DVec3, DVec3) {
        let b = self.cam.basis(1.6);
        let back = DVec3::new(b.fwd.x, 0.0, b.fwd.z).normalize_or(DVec3::Z);
        (back.cross(DVec3::Y).normalize(), back)
    }

    /// Of the places a new panel of `kind` could have, the one farthest
    /// from the panels of that kind already in view.
    fn free_home(&self, kind: Kind) -> (DVec3, Option<DVec3>) {
        let others: Vec<DVec3> = self
            .panels
            .iter()
            .filter(|p| p.kind == kind && !p.is_app() && !p.gone && !p.leaving && !p.dead)
            .map(|p| match p.motion {
                Motion::Homing { target, .. } | Motion::Parked { anchor: target } => target,
                _ => p.pos,
            })
            .collect();
        let m = others.len() + 1;
        let places: Vec<(DVec3, Option<DVec3>)> = match kind {
            Kind::Window => {
                let (side, back) = self.view_axes();
                let m = m.max(6);
                (0..m).map(|r| (window_home(r, m, side, back), None)).collect()
            }
            Kind::Tab => {
                let m = m.max(8);
                (0..m)
                    .map(|i| {
                        let (p, v) = tab_home(i, m);
                        (p, Some(v))
                    })
                    .collect()
            }
        };
        let clearance = |x: DVec3| others.iter().map(|o| o.distance(x)).fold(f64::INFINITY, f64::min);
        places.into_iter().max_by(|a, b| clearance(a.0).total_cmp(&clearance(b.0))).expect("at least one place")
    }

    /// Home position of every panel, laid out around the current view:
    /// windows on an arc behind the hole, tabs in a belt of inclined orbits,
    /// programs' windows in front of the camera (those in use, parked or
    /// held, keep where they are, as do panels on their way out).
    fn homes(&self) -> Vec<(DVec3, Option<DVec3>)> {
        let here = |p: &PanelObj| !p.leaving && !p.dead;
        let n_win = self.panels.iter().filter(|p| p.kind == Kind::Window && here(p) && !p.is_app()).count();
        let n_tab = self.panels.iter().filter(|p| p.kind == Kind::Tab && here(p)).count();
        let (side, back) = self.view_axes();
        let (mut wi, mut ti) = (0, 0);
        let mut taken: Vec<DVec3> = self.panels.iter().filter(|p| p.in_use()).map(|p| p.pos).collect();
        self.panels
            .iter()
            .map(|p| {
                if !here(p) || p.in_use() {
                    return (p.pos, None);
                }
                if p.is_app() {
                    let spot = self.app_spot(p.half, &taken);
                    taken.push(spot);
                    return (spot, None);
                }
                match p.kind {
                    Kind::Window => {
                        wi += 1;
                        (window_home(wi - 1, n_win, side, back), None)
                    }
                    Kind::Tab => {
                        ti += 1;
                        let (pos, vel) = tab_home(ti - 1, n_tab);
                        (pos, Some(vel))
                    }
                }
            })
            .collect()
    }

    /// Sends every panel (back) to its home, animated; programs' windows in
    /// use stay where they are.
    pub fn arrange(&mut self) {
        let homes = self.homes();
        for (p, (target, orbit_vel)) in self.panels.iter_mut().zip(homes) {
            if p.leaving || p.dead || p.in_use() {
                continue;
            }
            p.gone = false;
            p.stretch = 1.0;
            p.shrink = 1.0;
            if matches!(p.motion, Motion::Falling { .. }) || p.fade < 0.05 {
                let a = p.phase;
                p.pos = DVec3::new(a.cos() * 60.0, 8.0, a.sin() * 60.0 + 30.0);
                p.fade = 1.0;
                p.appear = 0.0;
            }
            p.vel = DVec3::ZERO;
            p.motion = Motion::Homing { target, orbit_vel };
        }
    }

    /// Puts every panel at its home immediately (for still renders).
    pub fn settle(&mut self) {
        let homes = self.homes();
        for (p, (target, orbit_vel)) in self.panels.iter_mut().zip(homes) {
            if p.leaving || p.dead || p.in_use() {
                continue;
            }
            p.pos = target;
            p.fade = 1.0;
            p.appear = 1.0;
            Self::finish_homing(p, target, orbit_vel);
        }
    }

    fn finish_homing(p: &mut PanelObj, target: DVec3, orbit_vel: Option<DVec3>) {
        match orbit_vel {
            Some(v) => {
                p.vel = v;
                p.motion = Motion::Free;
            }
            None => {
                p.vel = DVec3::ZERO;
                p.motion = Motion::Parked { anchor: target };
            }
        }
    }

    /// Lets go of everything at once: it all falls into the hole.
    pub fn drop_all(&mut self) {
        for p in &mut self.panels {
            if p.gone || matches!(p.motion, Motion::Falling { .. } | Motion::Held) {
                continue;
            }
            let r = p.pos.length();
            let t = DVec3::Y.cross(p.pos).normalize_or(DVec3::X);
            p.vel = t * circular_speed(r) * 0.35;
            p.motion = Motion::Free;
        }
    }

    /// Sets every panel on a circular orbit through its current position.
    pub fn orbit_all(&mut self) {
        for p in &mut self.panels {
            if p.gone || matches!(p.motion, Motion::Falling { .. } | Motion::Held) {
                continue;
            }
            let r = p.pos.length().max(4.0);
            let t = DVec3::Y.cross(p.pos).normalize_or(DVec3::X);
            p.vel = t * circular_speed(r);
            p.motion = Motion::Free;
        }
    }

    pub fn start_fall(p: &mut PanelObj) {
        p.motion = Motion::Falling { t: 0.0, r0: p.pos.length().max(1.2) };
    }

    pub fn update(&mut self, dt_real: f64) {
        let dt_real = dt_real.min(0.1);
        let dt = if self.paused { 0.0 } else { dt_real * self.time_scale };
        self.time += dt;
        self.cam.update(dt_real);
        self.update_quasar(dt_real);
        let kd = 1.0 - (-dt_real * 4.0).exp() as f32;
        self.doppler += (self.doppler_target - self.doppler) * kd;
        let time = self.time;

        for p in &mut self.panels {
            if p.gone || p.dead {
                continue;
            }
            if !matches!(p.motion, Motion::Falling { .. }) {
                if p.leaving {
                    p.fade = (p.fade - dt_real as f32 / LEAVE_SECONDS).max(0.0);
                    if p.fade <= 0.0 {
                        p.dead = true;
                    }
                } else {
                    p.fade = (p.fade + dt_real as f32 * 1.4).min(1.0);
                }
                p.appear = (p.appear + dt_real as f32 / 0.6).min(1.0);
                p.stretch = 1.0;
                // Squeezed as it nears the hole (only when let go); a panel
                // on its way out shrinks a little as it fades.
                let target = if p.leaving {
                    0.6
                } else if matches!(p.motion, Motion::Free) {
                    let r = p.pos.length();
                    let x = ((r - 1.6) / (4.5 - 1.6)).clamp(0.0, 1.0);
                    0.35 + 0.65 * x * x * (3.0 - 2.0 * x)
                } else {
                    1.0
                };
                p.shrink += (target - p.shrink) * (1.0 - (-dt_real * 6.0).exp());
            }
            match p.motion {
                Motion::Parked { anchor } => {
                    // Programs in use hold still, for the pointer's sake.
                    let bob = if matches!(p.source, Source::App(_)) {
                        DVec3::ZERO
                    } else {
                        DVec3::new(0.0, (time * 0.045 + p.phase).sin() * 0.15, 0.0)
                    };
                    let k = 1.0 - (-dt_real * 3.0).exp();
                    p.pos += (anchor + bob - p.pos) * k;
                    p.vel = DVec3::ZERO;
                    if anchor.length() < 2.3 {
                        p.motion = Motion::Free;
                    }
                }
                Motion::Homing { target, orbit_vel } => {
                    let k = 1.0 - (-dt_real * 2.2).exp();
                    p.pos += (target - p.pos) * k;
                    if p.pos.distance(target) < 0.05 {
                        p.pos = target;
                        Self::finish_homing(p, target, orbit_vel);
                    }
                }
                Motion::Free => {
                    if dt > 0.0 {
                        let n = (dt / 0.15).ceil().max(1.0) as usize;
                        let h = dt / n as f64;
                        for _ in 0..n {
                            let a0 = accel(p.pos);
                            p.pos += p.vel * h + a0 * (0.5 * h * h);
                            let a1 = accel(p.pos);
                            p.vel += (a0 + a1) * (0.5 * h);
                            if p.pos.length() < 1.9 {
                                break;
                            }
                        }
                        let r = p.pos.length();
                        if r < 1.9 {
                            Self::start_fall(p);
                        } else if r > 75.0 && p.vel.dot(p.pos) > 0.0 {
                            // Soft outer wall, so thrown things come back.
                            let rh = p.pos / r;
                            let vr = p.vel.dot(rh);
                            p.vel -= rh * (1.6 * vr);
                        }
                        let speed = p.vel.length();
                        if speed > 0.9 {
                            p.vel *= 0.9 / speed;
                        }
                    }
                }
                Motion::Held => {}
                Motion::Falling { t, r0 } => {
                    if !self.paused {
                        let t = t + dt_real / FALL_SECONDS;
                        let e = t.min(1.0);
                        // Seen from far away, the approach to the horizon slows to a
                        // stop while the light reddens and fades (in the shader).
                        let r = 1.0 + (r0 - 1.0) * (-4.5 * e).exp();
                        let (s, c) = (dt_real * 0.9 * (1.0 - e)).sin_cos();
                        let d = p.pos.normalize_or(DVec3::X);
                        let rot = DVec3::new(d.x * c - d.z * s, d.y, d.x * s + d.z * c);
                        p.pos = rot * r;
                        p.vel = DVec3::ZERO;
                        p.stretch = 1.0 + 3.0 * e * e;
                        p.shrink = 0.37 * (1.0 - 0.6 * e * e * (3.0 - 2.0 * e));
                        p.fade = ((1.0 - e) as f32).powf(1.2);
                        if t >= 1.0 {
                            p.gone = true;
                            // Its window or tab was closed (in its app): nothing to
                            // bring back with R.
                            p.dead = p.leaving;
                            self.events.push(format!("“{}” crossed the event horizon", short(&p.title, 48)));
                        }
                        p.motion = Motion::Falling { t, r0 };
                    }
                }
            }
        }
    }

    /// The radius beyond which rays count as escaped.
    /// 1/r beyond which nothing is left to hit: outside the disk and all
    /// panels. Rays leaving past it are finished analytically.
    pub fn escape_u(&self, b: &Basis) -> f64 {
        let mut far = self.disk_out();
        for p in &self.panels {
            if !p.gone && !p.dead && p.fade > 0.001 {
                let g = geom(p, b);
                far = far.max(p.pos.length() + g.sa.length() + g.sb.length());
            }
        }
        1.0 / (far + 0.5)
    }

    /// GPU panel data, the scene index of each, and their geometry.
    pub fn build(&self, b: &Basis) -> (Vec<GpuPanel>, Vec<usize>, Vec<Geom>) {
        let mut gpu = Vec::new();
        let mut map = Vec::new();
        let mut geoms = Vec::new();
        for (i, p) in self.panels.iter().enumerate() {
            if p.gone || p.dead || p.fade <= 0.001 || gpu.len() >= MAX_PANELS {
                continue;
            }
            let g = geom(p, b);
            let mut v = p.vel;
            if v.length() > 0.9 {
                v *= 0.9 / v.length();
            }
            let f = |x: DVec3, w: f64| [x.x as f32, x.y as f32, x.z as f32, w as f32];
            gpu.push(GpuPanel {
                center: f(g.center, g.bound),
                normal: f(g.normal, g.d),
                d1: f(g.d1, g.hw),
                d2: f(g.d2, g.hh),
                vel: f(v, p.highlight as f64),
                tex: [
                    p.uv_scale[0],
                    p.uv_scale[1],
                    p.layer as f32,
                    if p.kind == Kind::Window { 0.0 } else { 1.0 },
                ],
                style: [g.rc as f32, p.fade, p.redshift() as f32, if p.is_app() { 1.0 } else { 0.0 }],
                ax: f(g.sa, 0.0),
                ay: f(g.sb, 0.0),
            });
            map.push(i);
            geoms.push(g);
        }
        (gpu, map, geoms)
    }
}

pub fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).collect::<String>() + "…"
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn test_spec(kind: Kind, i: u32) -> PanelSpec {
        let (uv_scale, half, name) = match kind {
            Kind::Window => ([1.0, 0.75], DVec2::new(3.2, 2.4), "window"),
            Kind::Tab => ([1.0, 1.0], DVec2::new(1.6, 0.5), "tab"),
        };
        PanelSpec {
            kind,
            source: Source::Static,
            layer: i,
            uv_scale,
            half,
            title: format!("{name} {i}"),
            label: String::new(),
        }
    }

    pub(super) fn demo_scene() -> Scene {
        let mut s = Scene::new();
        for i in 0..3 {
            s.add_panel(test_spec(Kind::Window, i));
        }
        for i in 0..8 {
            s.add_panel(test_spec(Kind::Tab, i));
        }
        s.settle();
        s
    }

    /// A screen point (ndc) where panel `want` is hit near its middle.
    fn find(s: &Scene, b: &Basis, want: usize) -> Option<(DVec2, Hit)> {
        let (_, map, geoms) = s.build(b);
        let esc = s.escape_u(b);
        let mut best: Option<(DVec2, Hit)> = None;
        for j in 0..90 {
            for i in 0..140 {
                let ndc = DVec2::new(i as f64 / 70.0 - 1.0, j as f64 / 45.0 - 1.0);
                if let Some(h) = pick(b.pos, b.ray(ndc), esc, &geoms) {
                    let score = h.a.abs() + h.b.abs();
                    if map[h.index] == want && best.as_ref().is_none_or(|(_, o)| score < o.a.abs() + o.b.abs()) {
                        best = Some((ndc, h));
                    }
                }
            }
        }
        best
    }

    #[test]
    fn dragging_keeps_the_grabbed_point_under_the_cursor() {
        let mut s = demo_scene();
        let b = s.cam.basis(1.6);
        let mut tested = 0;
        for want in 0..s.panels.len() {
            let Some((ndc0, hit)) = find(&s, &b, want) else { continue };
            if hit.a.abs() + hit.b.abs() > 0.6 {
                continue; // only partly visible
            }
            let start = s.panels[want].pos;
            for off in [DVec2::new(0.03, 0.01), DVec2::new(-0.02, -0.03)] {
                let ndc1 = ndc0 + off;
                let esc = s.escape_u(&b);
                let target = point_at(b.pos, b.ray(ndc1), esc, hit.s);
                let g = geom(&s.panels[want], &b);
                s.panels[want].pos = target - g.ax * hit.a - g.ay * hit.b;
                let (_, map, geoms) = s.build(&b);
                let h2 = pick(b.pos, b.ray(ndc1), s.escape_u(&b), &geoms).expect("still hit after the move");
                assert_eq!(map[h2.index], want, "panel {want} lost under the cursor");
                assert!((h2.a - hit.a).abs() < 1e-6 && (h2.b - hit.b).abs() < 1e-6, "grab point drifted");
                assert!((h2.s - hit.s).abs() < 1e-6, "path length drifted");
            }
            s.panels[want].pos = start;
            tested += 1;
        }
        assert!(tested >= 5, "only {tested} panels could be tested");
    }

    #[test]
    fn rays_into_the_hole_are_captured() {
        let s = demo_scene();
        let b = s.cam.basis(1.6);
        let end = march(b.pos, b.ray(DVec2::ZERO), s.escape_u(&b), |_| false);
        assert!(matches!(end, End::Captured));
        let end = march(b.pos, b.ray(DVec2::new(0.9, 0.9)), s.escape_u(&b), |_| false);
        assert!(matches!(end, End::Escaped));
    }

    /// The shader's tail_angle (Gauss-Legendre on the substituted integral),
    /// transcribed, against a fine numerical integration of the orbit.
    fn tail_angle(u: f64, du: f64) -> f64 {
        let kp = du * du + u * u;
        let sk = kp.sqrt();
        let k = kp - u * u * u;
        let h = 0.5 * u.atan2(-du);
        let term = |t: f64| {
            let v = sk * t.sin();
            sk * t.cos() / (k - v * v + v * v * v).max(1e-20).sqrt()
        };
        let a = 0.34785485 * (term(h * 0.13886369) + term(h * 1.86113631));
        let c = 0.65214515 * (term(h * 0.66001896) + term(h * 1.33998104));
        (a + c) * h
    }

    fn reference_tail(mut u: f64, mut du: f64) -> f64 {
        let f = |u: f64| 1.5 * u * u - u;
        let mut phi = 0.0;
        let h = 1e-4;
        while u > 1e-4 {
            let (k1u, k1v) = (du, f(u));
            let (k2u, k2v) = (du + 0.5 * h * k1v, f(u + 0.5 * h * k1u));
            let (k3u, k3v) = (du + 0.5 * h * k2v, f(u + 0.5 * h * k2u));
            let (k4u, k4v) = (du + h * k3v, f(u + h * k3u));
            u += h / 6.0 * (k1u + 2.0 * k2u + 2.0 * k3u + k4u);
            du += h / 6.0 * (k1v + 2.0 * k2v + 2.0 * k3v + k4v);
            phi += h;
        }
        phi + u.atan2(-du)
    }

    #[test]
    fn escape_angle_matches_integration() {
        // (impact parameter b, escape radius) pairs, rays already past periapsis.
        for (b, r) in [(10.0, 21.0), (15.0, 20.0), (3.0, 15.0), (2.7, 15.0), (6.0, 15.0), (19.0, 20.0)] {
            let u: f64 = 1.0 / r;
            let du2 = 1.0 / (b * b) - u * u + u * u * u;
            if du2 <= 0.0 {
                continue;
            }
            let du = -du2.sqrt();
            let got = tail_angle(u, du);
            let want = reference_tail(u, du);
            let straight = u.atan2(-du);
            let err = (got - want).abs();
            println!("b {b:5.1} r {r:4.1}: bending beyond r {:.5}, error {err:.2e}", want - straight);
            assert!(err < 1.5e-4, "b {b} r {r}: {got} vs {want}");
        }
    }
}

#[cfg(test)]
mod physics_tests {
    use super::*;

    #[test]
    fn panels_left_alone_stay_out_of_the_hole() {
        let mut s = Scene::new();
        for i in 0..3 {
            s.add_panel(tests::test_spec(Kind::Window, i));
        }
        for i in 0..12 {
            s.add_panel(tests::test_spec(Kind::Tab, i));
        }
        s.arrange();
        let mut min_r = vec![f64::MAX; s.panels.len()];
        for frame in 0..(60 * 300) {
            s.update(1.0 / 60.0);
            for (i, p) in s.panels.iter().enumerate() {
                if !matches!(p.motion, Motion::Homing { .. }) {
                    min_r[i] = min_r[i].min(p.pos.length());
                }
                if matches!(p.motion, Motion::Falling { .. }) || p.gone {
                    panic!("{} fell in at frame {frame} (r {:.2}, speed {:.3}, motion {:?})", p.title, p.pos.length(), p.vel.length(), p.motion);
                }
            }
        }
        for (i, p) in s.panels.iter().enumerate() {
            println!("{:10} min r {:6.2} now r {:6.2}", p.title, min_r[i], p.pos.length());
        }
    }

    fn run_until_gone(s: &mut Scene) {
        for _ in 0..60 * 60 {
            s.update(1.0 / 60.0);
            if s.panels.iter().all(|p| p.gone) {
                return;
            }
        }
        panic!("panels did not fall in");
    }

    #[test]
    fn a_closed_window_fades_away_and_frees_its_layer() {
        let mut s = tests::demo_scene();
        let n = s.panels.len();
        s.panels[1].source = Source::Window(42);
        assert!(s.evaporate(Source::Window(42)));
        assert!(!s.evaporate(Source::Window(42)), "already on its way");
        for _ in 0..120 {
            s.update(1.0 / 60.0);
        }
        let map = s.reap().expect("one panel removed");
        assert_eq!(map[0], Some(0));
        assert_eq!(map[1], None);
        assert_eq!(map[2], Some(1));
        assert_eq!(s.panels.len(), n - 1);
        assert!(s.reap().is_none());
        assert_eq!(s.free_layer(Kind::Window, 12), Some(1));
    }

    #[test]
    fn a_new_panel_grows_in_away_from_the_others() {
        let mut s = tests::demo_scene();
        let mut spec = tests::test_spec(Kind::Window, 3);
        spec.source = Source::Window(9);
        s.add_live_panel(spec);
        let p = s.panels.last().unwrap();
        assert_eq!(p.appear, 0.0);
        let Motion::Homing { target, .. } = p.motion else { panic!("should be homing") };
        for q in &s.panels[..s.panels.len() - 1] {
            if q.kind == Kind::Window {
                assert!(q.pos.distance(target) > 3.0, "too close to another window");
            }
        }
    }

    #[test]
    fn what_falls_in_is_only_hidden_and_comes_back_with_r() {
        let mut s = tests::demo_scene();
        for (i, p) in s.panels.iter_mut().enumerate() {
            p.source = Source::Window(i as u64);
        }
        let n = s.panels.len();
        s.drop_all();
        run_until_gone(&mut s);
        assert!(s.reap().is_none(), "nothing is removed");
        assert_eq!(s.panels.len(), n);
        s.arrange();
        assert!(s.panels.iter().all(|p| !p.gone));
    }
}

#[cfg(test)]
mod quasar_tests {
    use super::*;

    #[test]
    fn switching_fast_keeps_every_jet_episode_in_order() {
        let mut s = Scene::new();
        s.set_quasar_now(true);
        assert!(s.jets[0].fed() && s.jets[0].head() >= JET_LEN);
        // Off, on, off, on in quick succession: the current jets and two
        // cut-off remnants flying away, newest innermost.
        for on in [false, true, false, true] {
            s.set_quasar(on);
            s.update_quasar(0.3);
        }
        assert!(s.jets.iter().all(|j| j.alive()));
        assert!(s.jets[0].fed() && !s.jets[1].fed() && !s.jets[2].fed());
        assert!(s.jets[0].tail() < 0.0);
        assert!(s.jets[0].head() <= s.jets[1].tail() && s.jets[1].tail() < s.jets[1].head());
        assert!(s.jets[1].head() <= s.jets[2].tail() && s.jets[2].tail() < s.jets[2].head());
        // Switched off, everything has flown away within seconds and the
        // disk has cooled down.
        s.set_quasar(false);
        for _ in 0..60 {
            s.update_quasar(0.1);
        }
        assert!(s.jets.iter().all(|j| !j.alive()));
        assert_eq!(s.quasar_amount(), 0.0);
    }

    #[test]
    fn jet_fronts_start_slow_and_reach_the_end() {
        assert_eq!(jet_front(0.0), 0.0);
        assert!(jet_front(0.25) < 2.0);
        let mut t = 0.0;
        let mut last = 0.0;
        while jet_front(t) < JET_END {
            t += 0.01;
            assert!(jet_front(t) > last);
            last = jet_front(t);
        }
        assert!((3.0..5.0).contains(&t), "jets reach their end after {t} s");
    }
}
