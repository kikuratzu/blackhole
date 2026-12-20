// The release .exe on Windows opens no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Interactive, animated Schwarzschild black hole.
//!
//! Light is ray traced on the GPU along real curved paths. Open windows on
//! this computer (captured through niri) and open Firefox tabs float around
//! the hole as panels: drag them, throw them into orbit, or drop them in.

mod apps;
mod art;
mod assets;
mod capture;
mod content;
#[cfg(target_os = "linux")]
mod desktop;
mod inside;
mod install;
mod ipc;
mod render;
mod scene;
mod search;
#[cfg(target_os = "linux")]
mod x11;

use art::Fonts;
use glam::{DVec2, DVec3};
use render::{Globals, Renderer};
use scene::{Motion, Scene, Source};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode;
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

// ---------------------------------------------------------------- options

#[derive(Clone)]
struct Args {
    demo: bool,
    empty: bool,
    windows: bool,
    tabs: bool,
    max_windows: usize,
    max_tabs: usize,
    shot: Option<String>,
    bench: Option<u32>,
    size: (u32, u32),
    scale: Option<f32>,
    time: f64,
    yaw: Option<f64>,
    pitch: Option<f64>,
    dist: Option<f64>,
    hud: bool,
    steps: Option<[f32; 4]>,
    drop: Option<usize>,
    simulate: f64,
    quasar: bool,
    switch: bool,
    cinema: bool,
    /// Programs to start inside the black hole.
    run: Vec<String>,
}

fn usage() -> ! {
    println!(
        "blackhole — interactive Schwarzschild black hole\n\n\
         usage: blackhole [options]\n\n\
         --demo            use made-up demo windows and tabs instead of real ones\n\
         --no-windows      don't capture open windows\n\
         --no-tabs         don't read open Firefox tabs\n\
         --max-windows N   at most N windows (default 10)\n\
         --max-tabs N      at most N tabs (default 20)\n\
         --quality Q       fixed render scale 0.3..1 instead of automatic\n\
         --quasar          start as a quasar (press M to switch)\n\
         --cinema          start in cinema mode, with widescreen bars (press L)\n\
         --run \"CMD\"       start a program inside the black hole (more than once for more)\n\n\
         --install         copy the program to your user folder and add a shortcut that opens it\n\
         --uninstall       remove what --install added\n\n\
         offscreen (no window):\n\
         --shot FILE.png   render one frame to a PNG (demo content unless --real)\n\
         --bench N         render N frames and report the time per frame\n\
         --size WxH        output size for --shot / --bench (default 1920x1200)\n\
         --time T          simulation time for --shot\n\
         --yaw/--pitch/--dist   camera for --shot (degrees, degrees, r_s)\n\
         --hud             draw the help overlay in --shot\n\
         --real            use real windows and tabs in --shot / --bench\n\
         --simulate S      run the simulation S seconds before the --shot\n\
         --switch          switch black hole / quasar as the simulation starts\n\
         --run \"CMD\"       with --shot: wait for the program's window and show it"
    );
    std::process::exit(0)
}

impl Default for Args {
    fn default() -> Args {
        Args {
            demo: false,
            empty: false,
            windows: true,
            tabs: true,
            max_windows: 10,
            max_tabs: 20,
            shot: None,
            bench: None,
            size: (1920, 1200),
            scale: None,
            time: 40.0,
            yaw: None,
            pitch: None,
            dist: None,
            hud: false,
            steps: None,
            drop: None,
            simulate: 0.0,
            quasar: false,
            switch: false,
            cinema: false,
            run: Vec::new(),
        }
    }
}

fn parse_args() -> Args {
    let mut a = Args::default();
    let mut real = false;
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let next = |i: &mut usize| -> String {
        *i += 1;
        v.get(*i).cloned().unwrap_or_else(|| {
            eprintln!("missing value for {}", v[*i - 1]);
            std::process::exit(2)
        })
    };
    let num = |s: String| -> f64 {
        s.parse().unwrap_or_else(|_| {
            eprintln!("not a number: {s}");
            std::process::exit(2)
        })
    };
    while i < v.len() {
        match v[i].as_str() {
            "-h" | "--help" => usage(),
            "--demo" => a.demo = true,
            "--empty" => a.empty = true,
            "--real" => real = true,
            "--no-windows" => a.windows = false,
            "--no-tabs" => a.tabs = false,
            "--max-windows" => a.max_windows = num(next(&mut i)) as usize,
            "--max-tabs" => a.max_tabs = num(next(&mut i)) as usize,
            "--quality" => a.scale = Some((num(next(&mut i)) as f32).clamp(0.2, 1.0)),
            "--shot" => a.shot = Some(next(&mut i)),
            "--bench" => a.bench = Some(num(next(&mut i)) as u32),
            "--size" => {
                let s = next(&mut i);
                let (w, h) = s.split_once('x').unwrap_or_else(|| {
                    eprintln!("--size wants WxH");
                    std::process::exit(2)
                });
                a.size = (num(w.into()) as u32, num(h.into()) as u32);
            }
            "--time" => a.time = num(next(&mut i)),
            "--yaw" => a.yaw = Some(num(next(&mut i)).to_radians()),
            "--pitch" => a.pitch = Some(num(next(&mut i)).to_radians()),
            "--dist" => a.dist = Some(num(next(&mut i))),
            "--hud" => a.hud = true,
            "--drop" => a.drop = Some(num(next(&mut i)) as usize),
            "--simulate" => a.simulate = num(next(&mut i)),
            "--quasar" => a.quasar = true,
            "--switch" => a.switch = true,
            "--cinema" => a.cinema = true,
            "--run" => a.run.push(next(&mut i)),
            "--steps" => {
                let s = next(&mut i);
                let v: Vec<f32> = s.split(',').map(|x| num(x.to_string()) as f32).collect();
                if v.len() != 4 {
                    eprintln!("--steps wants min,coef,max,k");
                    std::process::exit(2)
                }
                a.steps = Some([v[0], v[1], v[2], v[3]]);
            }
            other => {
                eprintln!("unknown option {other} (try --help)");
                std::process::exit(2)
            }
        }
        i += 1;
    }
    if (a.shot.is_some() || a.bench.is_some()) && !real {
        a.demo = true;
    }
    a.max_windows = a.max_windows.min(render::WIN_LAYERS as usize);
    a.max_tabs = a.max_tabs.min(render::CARD_LAYERS as usize).min(scene::MAX_PANELS - a.max_windows);
    a
}

// ---------------------------------------------------------------- look

struct Look {
    exposure: f32,
    bloom: f32,
    bloom_on: bool,
    star_gain: f32,
    nebula_gain: f32,
    disk_gain: f32,
    t_peak: f32,
    /// The quasar jets' brightness.
    jet_power: f32,
    grain: f32,
    vignette: f32,
    /// Cinema mode: widescreen letterbox bars, which come in over
    /// CINEMA_SECONDS (letterbox: how far, 0..1).
    cinema: bool,
    letterbox: f32,
    panel_gain: f32,
    flow_period: f32,
    steps: [f32; 4],
}

impl Default for Look {
    fn default() -> Self {
        Look {
            exposure: 1.0,
            bloom: 0.12,
            bloom_on: true,
            star_gain: 1.6e-8,
            nebula_gain: 1.0,
            disk_gain: 2.6,
            t_peak: 5200.0,
            jet_power: 1.0,
            grain: 0.016,
            vignette: 0.3,
            cinema: false,
            letterbox: 0.0,
            panel_gain: 1.0,
            flow_period: 80.0,
            steps: [scene::H_MIN as f32, scene::H_COEF as f32, scene::H_MAX as f32, scene::STEP_K as f32],
        }
    }
}

/// Speed of the jets' plasma pattern (units of c): knots stream outwards.
const JET_FLOW: f32 = 0.95;
/// Cinema mode's frame: the anamorphic widescreen ratio.
const CINEMA_ASPECT: f64 = 2.39;
/// Seconds its bars take to come in or go.
const CINEMA_SECONDS: f64 = 0.9;

#[allow(clippy::too_many_arguments)]
fn make_globals(
    scene: &Scene,
    b: &scene::Basis,
    look: &Look,
    full: (u32, u32),
    trace: (u32, u32),
    panels: usize,
    esc_u: f64,
    real_time: f64,
    frame: u64,
    encode_srgb: bool,
    hud: bool,
) -> Globals {
    let v = |x: DVec3, w: f64| [x.x as f32, x.y as f32, x.z as f32, w as f32];
    let dist = b.pos.length();
    let q = scene.quasar_amount() as f32;
    Globals {
        cam_pos: v(b.pos, dist),
        cam_fwd: v(b.fwd, b.tan_half),
        cam_right: v(b.right, b.aspect),
        cam_up: v(b.up, scene.time),
        res: [full.0 as f32, full.1 as f32, trace.0 as f32, trace.1 as f32],
        gbuf: [full.0 as f32, full.1 as f32, trace.0 as f32 / full.0 as f32, panels as f32],
        disk: [scene::DISK_IN as f32, scene::DISK_OUT as f32, look.t_peak, scene.doppler],
        look: [
            look.exposure,
            if look.bloom_on { look.bloom } else { 0.0 },
            look.star_gain,
            esc_u as f32,
        ],
        post: [look.grain, look.vignette, if encode_srgb { 1.0 } else { 0.0 }, real_time as f32],
        misc: [if hud { 1.0 } else { 0.0 }, look.nebula_gain, look.disk_gain, look.flow_period],
        extra: [
            (1.0 / (1.0 - 1.0 / dist).max(1e-3).sqrt()) as f32,
            (2.0 * b.tan_half / full.1 as f64) as f32,
            look.panel_gain,
            (frame % 65536) as f32,
        ],
        steps: look.steps,
        ring: [0.0; 4],
        jet: [
            scene.jets[0].tail() as f32,
            scene.jets[0].head() as f32,
            scene.jets[1].tail() as f32,
            scene.jets[1].head() as f32,
        ],
        jet2: [
            if scene.jets.iter().any(|j| j.alive()) { look.jet_power } else { 0.0 },
            JET_FLOW,
            if scene.jets[0].fed() { (1.0 - scene.jets[0].head() / scene::JET_LEN).clamp(0.0, 1.0) as f32 } else { 0.0 },
            0.0,
        ],
        jet3: [scene.jets[2].tail() as f32, scene.jets[2].head() as f32, 0.0, 0.0],
        qdisk: [
            scene.qdisk_front() as f32,
            scene.disk_out() as f32,
            (scene.time * scene::QDISK_PATTERN).rem_euclid(std::f64::consts::TAU) as f32,
            q,
        ],
        cine: [letterbox_bar(full, look.letterbox) as f32, 0.0, 0.0, 0.0],
        orbit: [0.0; 4],
    }
}

/// Height of each letterbox bar (pixels) with the bars `amount` of the way in.
fn letterbox_bar(full: (u32, u32), amount: f32) -> f64 {
    let (w, h) = (full.0 as f64, full.1 as f64);
    let t = amount.clamp(0.0, 1.0) as f64;
    let ease = t * t * (3.0 - 2.0 * t);
    (0.5 * (h - w / CINEMA_ASPECT)).max(0.0) * ease
}

fn window_icon() -> Option<winit::window::Icon> {
    let img = image::load_from_memory_with_format(install::ICON_PNG, image::ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    winit::window::Icon::from_rgba(img.into_raw(), w, h).ok()
}

// ---------------------------------------------------------------- GPU setup

fn request_device(adapter: &wgpu::Adapter) -> (wgpu::Device, wgpu::Queue, bool) {
    let timestamps = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
    let features = if timestamps { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("blackhole"),
        required_features: features,
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        ..Default::default()
    }))
    .unwrap_or_else(|e| fatal(&format!("could not open the GPU: {e}")));
    (device, queue, timestamps)
}

fn dbg_stage(what: &str) {
    if debug() {
        eprintln!("[debug] {what}");
    }
}

pub(crate) fn debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKHOLE_DEBUG").is_some())
}

fn fatal(msg: &str) -> ! {
    eprintln!("blackhole: {msg}");
    std::process::exit(1)
}

// ---------------------------------------------------------------- HUD

struct Hud {
    img: image::RgbaImage,
    dirty: bool,
    help: bool,
    stats: bool,
    status: Option<String>,
    toasts: Vec<(String, Instant)>,
    stats_text: String,
    /// The help's title follows the mode.
    quasar: bool,
    /// No hint line in cinema mode.
    cinema: bool,
    /// The WAYLAND_DISPLAY of programs inside, for the help.
    inside: Option<String>,
    /// The search bar, as shown.
    search: Option<SearchView>,
    /// Where the search bar and its results were drawn (for clicks).
    search_box: [f32; 4],
    search_rows: Vec<[f32; 4]>,
    /// Alt+Tab's list of windows (title, program), and the chosen one.
    switcher: Option<(Vec<(String, String)>, usize)>,
}

/// The search bar as the HUD shows it.
struct SearchView {
    query: String,
    /// Kind, title and details of each result.
    rows: Vec<(&'static str, String, String)>,
    selected: usize,
    /// A question about the chosen result (Enter again to go ahead).
    note: Option<String>,
}

const KEYS: [(&str, &str); 21] = [
    ("Drag a window or tab", "move it (it is lensed too)"),
    ("Release while moving", "throw it: orbit or fall in"),
    ("Scroll while dragging", "push it away / pull it closer"),
    ("Drag empty space / right-drag", "orbit the camera"),
    ("Scroll", "zoom"),
    ("T  ·  W", "a terminal · Firefox, running inside"),
    ("Click into a program", "use it; click empty space to stop"),
    ("Click a tab", "Firefox inside goes to it"),
    ("/  ·  Alt+Space", "search windows, tabs and programs"),
    ("Alt+Tab", "switch between programs inside"),
    ("Space", "pause time"),
    ("+  /  -", "speed up / slow down time"),
    ("S", "let go of everything (it falls in)"),
    ("O", "put everything in orbit"),
    ("R", "reset the layout, bring lost ones back"),
    ("C", "capture again: fresh pictures of everything"),
    ("M", "switch black hole / quasar"),
    ("D  ·  B  ·  A", "Doppler beaming · bloom · auto-orbit"),
    ("L", "cinema mode: widescreen, slow camera moves"),
    ("Tab  ·  I", "render quality · stats"),
    ("F  ·  H  ·  Esc", "fullscreen · this help · quit"),
];

impl Hud {
    fn new(w: u32, h: u32) -> Self {
        Hud {
            img: image::RgbaImage::new(w, h),
            dirty: true,
            help: false,
            stats: false,
            status: None,
            toasts: Vec::new(),
            stats_text: String::new(),
            quasar: false,
            cinema: false,
            inside: None,
            search: None,
            search_box: [0.0; 4],
            search_rows: Vec::new(),
            switcher: None,
        }
    }

    fn resize(&mut self, w: u32, h: u32) {
        if self.img.width() != w || self.img.height() != h {
            self.img = image::RgbaImage::new(w, h);
            self.dirty = true;
        }
    }

    fn toast(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if debug() {
            eprintln!("[debug] toast: {msg}");
        }
        self.toasts.push((msg, Instant::now()));
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        self.dirty = true;
    }

    fn tick(&mut self) {
        let before = self.toasts.len();
        self.toasts.retain(|(_, t)| t.elapsed() < Duration::from_millis(4200));
        if self.toasts.len() != before {
            self.dirty = true;
        }
    }

    fn draw(&mut self, fonts: &Fonts, ui: f32) {
        for p in self.img.pixels_mut() {
            *p = image::Rgba([0, 0, 0, 0]);
        }
        let (w, h) = (self.img.width() as f32, self.img.height() as f32);
        let pill = [10, 12, 18, 176];
        let reg = &fonts.regular;
        let bold = &fonts.bold;

        // Status and toasts, top left.
        let mut y = 22.0 * ui;
        let lines: Vec<String> =
            self.status.iter().cloned().chain(self.toasts.iter().map(|(m, _)| m.clone())).collect();
        for line in lines {
            let size = 16.0 * ui;
            let line = art::ellipsize(reg, &line, size, w * 0.6);
            let tw = art::text_width(reg, &line, size);
            art::fill_round_rect(&mut self.img, 18.0 * ui, y, 18.0 * ui + tw + 28.0 * ui, y + 34.0 * ui, 17.0 * ui, pill);
            art::draw_text(&mut self.img, reg, &line, 32.0 * ui, y + 23.0 * ui, size, [228, 232, 240, 255]);
            y += 42.0 * ui;
        }

        // Stats, top right.
        if self.stats && !self.stats_text.is_empty() {
            let size = 15.0 * ui;
            let tw = art::text_width(reg, &self.stats_text, size);
            let x0 = w - tw - 46.0 * ui;
            art::fill_round_rect(&mut self.img, x0, 18.0 * ui, w - 18.0 * ui, 50.0 * ui, 16.0 * ui, pill);
            art::draw_text(&mut self.img, reg, &self.stats_text, x0 + 14.0 * ui, 39.0 * ui, size, [200, 210, 225, 255]);
        }

        self.search_rows.clear();
        if let Some(view) = &self.search {
            let (b, rows) = draw_search(&mut self.img, fonts, ui, view);
            self.search_box = b;
            self.search_rows = rows;
        } else if let Some((list, at)) = &self.switcher {
            draw_switcher(&mut self.img, fonts, ui, list, *at);
        } else if self.help {
            let pw = (640.0 * ui).min(w - 40.0);
            let row = 31.0 * ui;
            let foot = if self.inside.is_some() { row } else { 0.0 };
            let ph = 120.0 * ui + row * KEYS.len() as f32 + foot;
            let (x0, y0) = ((w - pw) * 0.5, ((h - ph) * 0.5).max(10.0));
            art::fill_round_rect(&mut self.img, x0, y0, x0 + pw, y0 + ph, 22.0 * ui, [12, 14, 21, 225]);
            let (title, line) = if self.quasar {
                ("Quasar", "The black hole feeds hard: its disk blazes, jets fire from its poles.")
            } else {
                ("Black hole", "Light bends around a Schwarzschild black hole, ray traced live.")
            };
            art::draw_text(&mut self.img, bold, title, x0 + 32.0 * ui, y0 + 52.0 * ui, 30.0 * ui, [245, 247, 252, 255]);
            art::draw_text(
                &mut self.img,
                reg,
                line,
                x0 + 32.0 * ui,
                y0 + 82.0 * ui,
                15.0 * ui,
                [150, 160, 182, 255],
            );
            let mut yy = y0 + 122.0 * ui;
            for (k, d) in KEYS {
                let k = art::ellipsize(bold, k, 16.0 * ui, pw * 0.42);
                art::draw_text(&mut self.img, bold, &k, x0 + 32.0 * ui, yy, 16.0 * ui, [255, 196, 120, 255]);
                let d = art::ellipsize(reg, d, 16.0 * ui, pw * 0.5);
                art::draw_text(&mut self.img, reg, &d, x0 + pw * 0.46, yy, 16.0 * ui, [222, 227, 237, 255]);
                yy += row;
            }
            if let Some(socket) = &self.inside {
                let line = format!("Programs started with WAYLAND_DISPLAY={socket} run inside too.");
                let line = art::ellipsize(reg, &line, 14.0 * ui, pw - 64.0 * ui);
                art::draw_text(&mut self.img, reg, &line, x0 + 32.0 * ui, yy + 4.0 * ui, 14.0 * ui, [150, 160, 182, 255]);
            }
        } else if !self.cinema {
            let hint = "H  help   ·   /  search   ·   T  terminal   ·   drag windows and tabs   ·   right-drag  orbit   ·   scroll  zoom";
            let size = 14.0 * ui;
            let tw = art::text_width(reg, hint, size);
            let y1 = h - 18.0 * ui;
            art::fill_round_rect(&mut self.img, 18.0 * ui, y1 - 30.0 * ui, 18.0 * ui + tw + 28.0 * ui, y1, 15.0 * ui, [10, 12, 18, 120]);
            art::draw_text(&mut self.img, reg, hint, 32.0 * ui, y1 - 10.0 * ui, size, [190, 198, 214, 220]);
        }
        self.dirty = false;
    }
}

/// The colour a search result's kind is shown in.
fn tag_color(tag: &str) -> [u8; 4] {
    match tag {
        "Inside" => [255, 196, 120, 255],
        "Window" => [140, 190, 255, 255],
        "Tab" => [120, 220, 200, 255],
        _ => [190, 170, 255, 255],
    }
}

/// A box of rows in the middle of the screen, the chosen one lit: the
/// search bar's results and Alt+Tab's windows. Draws the box, its `head`
/// space and `foot` line; returns the box and each row's rectangle.
fn draw_list(
    img: &mut image::RgbaImage,
    fonts: &Fonts,
    ui: f32,
    head: f32,
    rows: &[(&str, &str, &str)],
    selected: Option<usize>,
    foot: (&str, [u8; 4]),
) -> ([f32; 4], Vec<[f32; 4]>) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (reg, bold) = (&fonts.regular, &fonts.bold);
    let pw = (760.0 * ui).min(w - 40.0);
    let row = 46.0 * ui;
    let n = rows.len().max(1) as f32;
    let ph = head + row * n + 52.0 * ui;
    let x0 = ((w - pw) * 0.5).max(20.0);
    let y0 = (h * 0.14).min((h - ph) * 0.5).max(10.0);
    art::fill_round_rect(img, x0, y0, x0 + pw, y0 + ph, 20.0 * ui, [12, 14, 21, 238]);
    let mut rects = Vec::new();
    for (k, (tag, title, detail)) in rows.iter().enumerate() {
        let ry = y0 + head + row * k as f32;
        if Some(k) == selected {
            art::fill_round_rect(img, x0 + 10.0 * ui, ry, x0 + pw - 10.0 * ui, ry + row - 4.0 * ui, 12.0 * ui, [255, 255, 255, 30]);
        }
        let base = ry + row * 0.5 + 5.0 * ui;
        let mut x = x0 + 28.0 * ui;
        if !tag.is_empty() {
            art::draw_text(img, bold, tag, x, base, 13.0 * ui, tag_color(tag));
            x += 86.0 * ui;
        }
        let room = x0 + pw - 28.0 * ui - x;
        let title = art::ellipsize(reg, title, 17.0 * ui, room * if detail.is_empty() { 1.0 } else { 0.7 });
        let tw = art::draw_text(img, reg, &title, x, base, 17.0 * ui, [236, 240, 248, 255]);
        if !detail.is_empty() {
            let left = room - tw - 16.0 * ui;
            if left > 40.0 * ui {
                let detail = art::ellipsize(reg, detail, 14.0 * ui, left);
                art::draw_text(img, reg, &detail, x + tw + 16.0 * ui, base, 14.0 * ui, [140, 150, 172, 255]);
            }
        }
        rects.push([x0, ry, x0 + pw, ry + row]);
    }
    if rows.is_empty() {
        art::draw_text(img, reg, "Nothing matches", x0 + 28.0 * ui, y0 + head + row * 0.5 + 5.0 * ui, 16.0 * ui, [140, 150, 172, 255]);
    }
    let foot_text = art::ellipsize(reg, foot.0, 14.0 * ui, pw - 56.0 * ui);
    art::draw_text(img, reg, &foot_text, x0 + 28.0 * ui, y0 + ph - 20.0 * ui, 14.0 * ui, foot.1);
    ([x0, y0, x0 + pw, y0 + ph], rects)
}

fn draw_search(img: &mut image::RgbaImage, fonts: &Fonts, ui: f32, v: &SearchView) -> ([f32; 4], Vec<[f32; 4]>) {
    let rows: Vec<(&str, &str, &str)> = v.rows.iter().map(|(t, a, b)| (*t, a.as_str(), b.as_str())).collect();
    let foot = match &v.note {
        Some(note) => (note.as_str(), [255, 196, 120, 255]),
        None => ("Enter  go there or start it inside   ·   Up / Down  choose   ·   Esc  close", [120, 130, 152, 255]),
    };
    let head = 70.0 * ui;
    let (b, rects) = draw_list(img, fonts, ui, head, &rows, Some(v.selected), foot);
    let reg = &fonts.regular;
    let size = 22.0 * ui;
    let (x, y) = (b[0] + 28.0 * ui, b[1] + 44.0 * ui);
    let room = b[2] - b[0] - 64.0 * ui;
    if v.query.is_empty() {
        art::draw_text(img, reg, "Search windows, tabs and programs", x, y, size, [112, 120, 140, 255]);
        art::fill_round_rect(img, x - 1.0 * ui, y - 20.0 * ui, x + 1.0 * ui, y + 5.0 * ui, 1.0 * ui, [255, 196, 120, 255]);
    } else {
        // The end of a long query shows.
        let mut q: &str = &v.query;
        while art::text_width(reg, q, size) > room && !q.is_empty() {
            let cut = q.char_indices().nth(1).map_or(q.len(), |(i, _)| i);
            q = &q[cut..];
        }
        let tw = art::draw_text(img, reg, q, x, y, size, [245, 247, 252, 255]);
        art::fill_round_rect(img, x + tw + 2.0 * ui, y - 20.0 * ui, x + tw + 4.0 * ui, y + 5.0 * ui, 1.0 * ui, [255, 196, 120, 255]);
    }
    art::fill_round_rect(img, b[0] + 18.0 * ui, b[1] + head - 8.0 * ui, b[2] - 18.0 * ui, b[1] + head - 7.0 * ui, 0.5, [255, 255, 255, 28]);
    (b, rects)
}

fn draw_switcher(img: &mut image::RgbaImage, fonts: &Fonts, ui: f32, list: &[(String, String)], at: usize) {
    let rows: Vec<(&str, &str, &str)> = list.iter().map(|(t, a)| ("", t.as_str(), a.as_str())).collect();
    let foot = ("Tab  next   ·   Shift+Tab  back   ·   let go of Alt  switch", [120, 130, 152, 255]);
    let head = 58.0 * ui;
    let (b, _) = draw_list(img, fonts, ui, head, &rows, Some(at), foot);
    art::draw_text(img, &fonts.bold, "Programs inside", b[0] + 28.0 * ui, b[1] + 38.0 * ui, 19.0 * ui, [245, 247, 252, 255]);
}

// ---------------------------------------------------------------- input

struct Drag {
    panel: usize,
    a: f64,
    b: f64,
    s: f64,
    hist: VecDeque<(f64, DVec3)>,
    /// Where and when the button went down: let go of at once, nearly
    /// there, it was a click.
    from: DVec2,
    at: Instant,
}

#[derive(Default)]
struct Input {
    cursor: DVec2,
    inside: bool,
    orbit: Option<DVec2>,
    drag: Option<Drag>,
    hover: Option<usize>,
    mods: ModifiersState,
}

/// What starting a program came to.
enum Started {
    /// It started (or could not): what to tell.
    Note(String),
    /// It needs asking again (it closes something on the desktop): the
    /// question.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Ask(String),
}

/// The character a key stands for as the black hole's keys go: the one it
/// types or, if that is not Latin (another keyboard layout is on), the one
/// it has on an English keyboard.
fn key_char(physical: PhysicalKey, key: &Key) -> String {
    let Key::Character(typed) = key else { return String::new() };
    let typed = typed.to_lowercase();
    if typed.is_ascii() {
        return typed;
    }
    const LETTERS: [KeyCode; 26] = [
        KeyCode::KeyA, KeyCode::KeyB, KeyCode::KeyC, KeyCode::KeyD, KeyCode::KeyE, KeyCode::KeyF, KeyCode::KeyG,
        KeyCode::KeyH, KeyCode::KeyI, KeyCode::KeyJ, KeyCode::KeyK, KeyCode::KeyL, KeyCode::KeyM, KeyCode::KeyN,
        KeyCode::KeyO, KeyCode::KeyP, KeyCode::KeyQ, KeyCode::KeyR, KeyCode::KeyS, KeyCode::KeyT, KeyCode::KeyU,
        KeyCode::KeyV, KeyCode::KeyW, KeyCode::KeyX, KeyCode::KeyY, KeyCode::KeyZ,
    ];
    let PhysicalKey::Code(code) = physical else { return typed };
    if let Some(i) = LETTERS.iter().position(|&c| c == code) {
        return ((b'a' + i as u8) as char).to_string();
    }
    match code {
        KeyCode::Slash => "/".into(),
        KeyCode::Minus => "-".into(),
        KeyCode::Equal => "=".into(),
        _ => typed,
    }
}

/// The largest ray resolution below full (see App::lower_scale), and the
/// shortest wait before full resolution is tried again, in seconds.
const SPLIT_MAX: f32 = 0.75;
const FULL_RETRY_MIN: f64 = 3.0;

#[derive(Clone, Copy, PartialEq)]
enum Quality {
    Auto,
    Fixed(f32),
}

// ---------------------------------------------------------------- app

struct Running {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
    scene: Scene,
    look: Look,
    live: content::Live,
    hud: Hud,
    input: Input,
    quality: Quality,
    scale: f32,
    gpu_ms: Option<f32>,
    frame_ms: f32,
    cpu_ms: f32,
    /// Display refresh period and the share of it the GPU work aims for.
    period_ms: f32,
    budget: f32,
    late_time: f64,
    ontime_time: f64,
    adjust_timer: f64,
    /// When full resolution may be tried again (seconds since the start),
    /// and how long to wait the next time it proves too slow.
    full_retry: f64,
    full_backoff: f64,
    fps_frames: u32,
    fps_timer: f64,
    fps: f32,
    start: Instant,
    last: Instant,
    last_input: Instant,
    frame: u64,
    /// Seconds of cinema mode's camera drift so far.
    drift: f64,
    cursor_icon: CursorIcon,
    cursor_visible: bool,
    /// Programs running inside the black hole.
    apps: apps::Apps,
    /// The search bar.
    search: search::Search,
    /// Alt+Tab: the programs' windows to switch between, the chosen one.
    switcher: Option<(Vec<u32>, usize)>,
    /// A key that asked whether to go ahead (moving Firefox inside), and
    /// when: pressed again soon, it does.
    asked: Option<(&'static str, Instant)>,
}

struct App {
    args: Args,
    fonts: Arc<Fonts>,
    run: Option<Running>,
}

impl App {
    fn init(&mut self, el: &ActiveEventLoop) -> Result<Running, String> {
        let attrs = Window::default_attributes()
            .with_title("Black hole")
            .with_inner_size(LogicalSize::new(1600.0, 1000.0))
            .with_maximized(true)
            .with_window_icon(window_icon());
        // Wayland app id, so the compositor can tell this window apart.
        #[cfg(target_os = "linux")]
        let attrs = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs.with_name("blackhole", "blackhole")
        };
        let window = Arc::new(el.create_window(attrs).map_err(|e| format!("could not open a window: {e}"))?);
        dbg_stage("window created");

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(el.owned_display_handle()))
        });
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("no drawing surface: {e}"))?;
        dbg_stage("surface created");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .map_err(|e| format!("no suitable GPU: {e}"))?;
        dbg_stage("adapter");
        let (device, queue, timestamps) = request_device(&adapter);
        dbg_stage("device");

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("the surface is not supported by this GPU")?;
        config.format = format;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
            config.alpha_mode = wgpu::CompositeAlphaMode::Opaque;
        }
        surface.configure(&device, &config);
        if debug() {
            let info = adapter.get_info();
            eprintln!(
                "[debug] {} ({:?}), surface {:?} {}x{} {:?} {:?}, timestamps {timestamps}",
                info.name, info.backend, config.format, config.width, config.height, config.present_mode, config.alpha_mode
            );
        }

        let mut renderer = Renderer::new(device, queue, format, timestamps);
        renderer.resize(config.width, config.height);
        let mut scene = Scene::new();
        scene.set_quasar_now(self.args.quasar);
        let live = content::Live::start(self.fonts.clone(), &self.args);
        let mut hud = Hud::new(config.width, config.height);
        hud.quasar = self.args.quasar;
        hud.cinema = self.args.cinema;
        hud.status = Some("Starting…".into());
        let mut apps = apps::Apps::start(self.fonts.clone());
        hud.inside = apps.socket().map(str::to_string);
        for line in &self.args.run {
            if let Err(e) = apps.launch(line) {
                hud.toast(e);
            }
        }
        if let Some(info) = Some(adapter.get_info()) {
            hud.stats_text = format!("{} · {:?}", info.name, info.backend);
        }
        scene.cam.update(0.0);
        let period_ms = window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz())
            .filter(|&mhz| mhz >= 20_000)
            .map_or(1000.0 / 60.0, |mhz| 1.0e6 / mhz as f32);
        if debug() {
            eprintln!("[debug] refresh period {period_ms:.2} ms");
        }
        let now = Instant::now();
        Ok(Running {
            window,
            surface,
            config,
            renderer,
            scene,
            look: Look { cinema: self.args.cinema, ..Look::default() },
            live,
            hud,
            input: Input::default(),
            quality: self.args.scale.map(Quality::Fixed).unwrap_or(Quality::Auto),
            scale: self.args.scale.unwrap_or(1.0),
            gpu_ms: None,
            frame_ms: 16.7,
            cpu_ms: 0.0,
            period_ms,
            budget: 0.62,
            late_time: 0.0,
            ontime_time: 0.0,
            adjust_timer: 0.0,
            full_retry: 0.0,
            full_backoff: FULL_RETRY_MIN,
            fps_frames: 0,
            fps_timer: 0.0,
            fps: 0.0,
            start: now,
            last: now,
            last_input: now,
            frame: 0,
            drift: 0.0,
            cursor_icon: CursorIcon::Default,
            cursor_visible: true,
            apps,
            search: search::Search::default(),
            switcher: None,
            asked: None,
        })
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        dbg_stage("resumed");
        if self.run.is_some() {
            return;
        }
        match self.init(el) {
            Ok(r) => {
                r.window.request_redraw();
                self.run = Some(r);
            }
            Err(e) => {
                eprintln!("blackhole: {e}");
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let fonts = self.fonts.clone();
        let Some(r) = self.run.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => r.quit(el),
            WindowEvent::Focused(on) => {
                r.apps.window_focus(on);
                if !on {
                    r.switch_cancel();
                }
            }
            WindowEvent::ModifiersChanged(m) => r.input.mods = m.state(),
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    r.config.width = size.width;
                    r.config.height = size.height;
                    r.surface.configure(&r.renderer.device, &r.config);
                    r.renderer.resize(size.width, size.height);
                    r.hud.resize(size.width, size.height);
                }
            }
            WindowEvent::RedrawRequested => {
                if r.frame < 3 {
                    dbg_stage("redraw");
                }
                r.frame_tick(&fonts);
                r.window.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = DVec2::new(position.x, position.y);
                if let Some(last) = r.input.orbit {
                    let d = p - last;
                    r.scene.cam.t_yaw -= d.x * 0.0055;
                    r.scene.cam.t_pitch += d.y * 0.0045;
                    r.input.orbit = Some(p);
                }
                r.input.cursor = p;
                r.input.inside = true;
                r.last_input = Instant::now();
            }
            WindowEvent::CursorLeft { .. } => r.input.inside = false,
            WindowEvent::MouseInput { state, button, .. } => {
                if debug() {
                    eprintln!("[debug] mouse {button:?} {state:?} at {:.0},{:.0}", r.input.cursor.x, r.input.cursor.y);
                }
                r.last_input = Instant::now();
                let code = apps::button_code(button);
                // The search bar's: a click on a result chooses it, one
                // beside the bar closes it.
                if r.search.open {
                    if state == ElementState::Pressed && button == MouseButton::Left {
                        r.search_click();
                    }
                    return;
                }
                // A program's, if pressed on its contents (it is told where
                // the pointer is right now first).
                if state == ElementState::Pressed {
                    r.track_pointer();
                    if r.apps.press(code) {
                        return;
                    }
                } else if r.apps.release(code) {
                    return;
                }
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) => {
                        // A program's title bar gives it the keyboard; any
                        // other click gives it back to the black hole.
                        r.apps.set_focus(r.apps.on_bar());
                        if !r.begin_drag() {
                            r.input.orbit = Some(r.input.cursor);
                        }
                    }
                    (MouseButton::Left, ElementState::Released) => {
                        r.end_drag();
                        r.input.orbit = None;
                    }
                    (MouseButton::Right | MouseButton::Middle, ElementState::Pressed) => {
                        r.input.orbit = Some(r.input.cursor)
                    }
                    (MouseButton::Right | MouseButton::Middle, ElementState::Released) => r.input.orbit = None,
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                r.last_input = Instant::now();
                // On a program: it scrolls (Wayland's way round: positive is
                // down; 15 pixels and 120 steps a notch).
                let (dx, dy, steps) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        let (x, y) = (-x as f64, -y as f64);
                        (x * 15.0, y * 15.0, Some(((x * 120.0).round() as i32, (y * 120.0).round() as i32)))
                    }
                    MouseScrollDelta::PixelDelta(p) => {
                        let k = r.window.scale_factor();
                        (-p.x / k, -p.y / k, None)
                    }
                };
                if r.input.drag.is_none() && r.apps.scroll(dx, dy, steps) {
                    return;
                }
                let y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                if let Some(d) = &mut r.input.drag {
                    d.s = (d.s * (-y * 0.08).exp()).clamp(1.0, 160.0);
                } else {
                    r.scene.cam.t_dist *= (-y * 0.1).exp();
                }
            }
            WindowEvent::KeyboardInput { event: KeyEvent { physical_key, logical_key, state, repeat, text, .. }, .. } => {
                r.last_input = Instant::now();
                if debug() {
                    eprintln!("[debug] key {logical_key:?} {state:?}");
                }
                let pressed = state == ElementState::Pressed;
                // The search bar's and Alt+Tab's first: they are over
                // everything, programs included.
                if r.ui_key(physical_key, &logical_key, text.as_deref(), pressed) {
                    return;
                }
                // While a program has the keyboard, keys are its.
                let typing = physical_key.to_scancode().is_some_and(|code| r.apps.key(code, pressed, repeat));
                if pressed && !typing {
                    r.key(el, physical_key, &logical_key, repeat);
                }
            }
            _ => {}
        }
    }
}

impl Running {
    /// Quits, unless programs are running inside: closing the black hole
    /// closes them, so the first time only says so.
    fn quit(&mut self, el: &ActiveEventLoop) {
        if self.apps.may_quit() {
            el.exit();
        } else {
            let n = self.apps.open();
            self.hud.toast(format!(
                "{n} program window{} open inside: quitting closes {}. Again to quit",
                if n == 1 { " is" } else { "s are" },
                if n == 1 { "it" } else { "them" }
            ));
        }
    }

    /// The panel under the pointer, and the point of it there.
    fn pointer_target(&self, b: &scene::Basis, esc: f64, map: &[usize], geoms: &[scene::Geom]) -> Option<(usize, f64, f64)> {
        if self.input.drag.is_some() || self.input.orbit.is_some() || !self.input.inside {
            return None;
        }
        scene::pick(b.pos, b.ray(self.ndc(self.input.cursor)), esc, geoms).map(|h| (map[h.index], h.a, h.b))
    }

    /// Tells the programs where the pointer is now (before a click).
    fn track_pointer(&mut self) {
        let b = self.scene.cam.basis(self.aspect());
        let esc = self.scene.escape_u(&b);
        let (_, map, geoms) = self.scene.build(&b);
        let over = self.pointer_target(&b, esc, &map, &geoms);
        let ray = b.ray(self.ndc(self.input.cursor));
        self.apps.track(&self.scene, &b, esc, ray, over);
    }

    fn aspect(&self) -> f64 {
        self.config.width as f64 / self.config.height.max(1) as f64
    }

    fn ndc(&self, p: DVec2) -> DVec2 {
        DVec2::new(
            p.x / self.config.width as f64 * 2.0 - 1.0,
            1.0 - p.y / self.config.height as f64 * 2.0,
        )
    }

    fn begin_drag(&mut self) -> bool {
        let b = self.scene.cam.basis(self.aspect());
        let (_, map, geoms) = self.scene.build(&b);
        let esc = self.scene.escape_u(&b);
        let Some(hit) = scene::pick(b.pos, b.ray(self.ndc(self.input.cursor)), esc, &geoms) else {
            return false;
        };
        let idx = map[hit.index];
        let p = &mut self.scene.panels[idx];
        if matches!(p.motion, Motion::Falling { .. }) || p.leaving {
            return false;
        }
        p.motion = Motion::Held;
        p.vel = DVec3::ZERO;
        let t = self.start.elapsed().as_secs_f64();
        let mut hist = VecDeque::new();
        hist.push_back((t, p.pos));
        self.input.drag = Some(Drag { panel: idx, a: hit.a, b: hit.b, s: hit.s, hist, from: self.input.cursor, at: Instant::now() });
        true
    }

    fn end_drag(&mut self) {
        let Some(d) = self.input.drag.take() else { return };
        let click = d.at.elapsed() < Duration::from_millis(400) && d.from.distance(self.input.cursor) < 6.0;
        // A click on a tab: Firefox inside goes to it.
        if click
            && let Some(p) = self.scene.panels.get(d.panel).filter(|p| p.kind == scene::Kind::Tab)
            && let Err(note) = self.open_tab(p.source)
        {
            self.hud.toast(note);
        }
        let Some(p) = self.scene.panels.get_mut(d.panel) else { return };
        let (t1, p1) = *d.hist.back().unwrap();
        let (t0, p0) = d
            .hist
            .iter()
            .copied()
            .find(|(t, _)| t1 - t <= 0.11)
            .unwrap_or((t1, p1));
        let v_world = if t1 - t0 > 0.004 { (p1 - p0) / (t1 - t0) } else { DVec3::ZERO };
        let v = v_world / self.scene.time_scale.max(0.1);
        if v.length() < 0.012 {
            p.vel = DVec3::ZERO;
            p.motion = Motion::Parked { anchor: p.pos };
        } else {
            p.vel = v.clamp_length_max(0.65);
            p.motion = Motion::Free;
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, physical: PhysicalKey, key: &Key, repeat: bool) {
        let ch = key_char(physical, key);
        match (key, ch.as_str()) {
            (_, "/") if !repeat => self.search_open(),
            (Key::Named(NamedKey::Escape), _) if !repeat => {
                if self.hud.help {
                    self.hud.help = false;
                    self.hud.dirty = true;
                } else {
                    self.quit(el);
                }
            }
            (_, "q") if !repeat => self.quit(el),
            (_, "t") if !repeat => match self.apps.launch_terminal() {
                Ok(note) | Err(note) => self.hud.toast(note),
            },
            (_, "w") if !repeat => self.firefox_key(),
            (Key::Named(NamedKey::F1), _) | (_, "h") | (_, "?") => {
                self.hud.help = !self.hud.help;
                self.hud.dirty = true;
            }
            (Key::Named(NamedKey::Space), _) if !repeat => {
                self.scene.paused = !self.scene.paused;
                self.hud.toast(if self.scene.paused { "Time paused" } else { "Time running" });
            }
            (_, "r") if !repeat => {
                self.scene.arrange();
                self.hud.toast("Layout reset");
            }
            (_, "c") if !repeat => {
                if self.live.capture_again() {
                    self.hud.status = Some("Capturing…".into());
                    self.hud.dirty = true;
                }
            }
            (_, "s") if !repeat => {
                self.scene.drop_all();
                self.hud.toast("Letting go of everything");
            }
            (_, "o") if !repeat => {
                self.scene.orbit_all();
                self.hud.toast("Everything is in orbit");
            }
            (_, "d") if !repeat => {
                let physical = self.scene.doppler_target < 0.5;
                self.scene.doppler_target = if physical { 1.0 } else { 0.18 };
                self.hud.toast(if physical {
                    "Doppler beaming: physical (approaching side brighter and bluer)"
                } else {
                    "Doppler beaming: subtle (film look)"
                });
            }
            (_, "m") if !repeat => {
                let on = !self.scene.quasar;
                self.scene.set_quasar(on);
                self.hud.quasar = on;
                self.hud.dirty = true;
                self.hud.toast(if on {
                    "Quasar: the hole is feeding, its disk blazes and jets fire"
                } else {
                    "Black hole: feeding stops, the jets break off"
                });
            }
            (_, "a") if !repeat => {
                self.scene.auto_orbit = !self.scene.auto_orbit;
                self.hud.toast(if self.scene.auto_orbit { "Auto-orbit on" } else { "Auto-orbit off" });
            }
            (_, "l") if !repeat => {
                self.look.cinema = !self.look.cinema;
                self.hud.cinema = self.look.cinema;
                self.hud.dirty = true;
                self.hud.toast(if self.look.cinema { "Cinema mode on" } else { "Cinema mode off" });
            }
            (_, "b") if !repeat => {
                self.look.bloom_on = !self.look.bloom_on;
                self.hud.toast(if self.look.bloom_on { "Bloom on" } else { "Bloom off" });
            }
            (_, "+") | (_, "=") => {
                self.scene.time_scale = (self.scene.time_scale * 1.5).min(80.0);
                self.hud.toast(format!("Time ×{:.1}", self.scene.time_scale / 6.0));
            }
            (_, "-") | (_, "_") => {
                self.scene.time_scale = (self.scene.time_scale / 1.5).max(0.3);
                self.hud.toast(format!("Time ×{:.2}", self.scene.time_scale / 6.0));
            }
            (Key::Named(NamedKey::Tab), _) if !repeat => {
                self.quality = match self.quality {
                    Quality::Auto => Quality::Fixed(0.5),
                    Quality::Fixed(s) if s < 0.6 => Quality::Fixed(0.75),
                    Quality::Fixed(s) if s < 0.9 => Quality::Fixed(1.0),
                    Quality::Fixed(_) => Quality::Auto,
                };
                if let Quality::Fixed(s) = self.quality {
                    self.scale = s;
                }
                self.hud.toast(match self.quality {
                    Quality::Auto => "Quality: automatic".to_string(),
                    Quality::Fixed(s) => format!("Quality: {:.0}% resolution ray tracing", s * 100.0),
                });
            }
            (Key::Named(NamedKey::F11), _) | (_, "f") if !repeat => {
                let fs = self.window.fullscreen().is_some();
                self.window.set_fullscreen(if fs { None } else { Some(Fullscreen::Borderless(None)) });
            }
            (_, "i") if !repeat => {
                self.hud.stats = !self.hud.stats;
                self.hud.dirty = true;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ search, Alt+Tab

    /// Keys for the search bar and Alt+Tab, before anything else sees them:
    /// true if one took the key. Key releases go on, for programs to hear
    /// of keys they had.
    fn ui_key(&mut self, physical: PhysicalKey, logical: &Key, text: Option<&str>, pressed: bool) -> bool {
        let mods = self.input.mods;
        let alt = matches!(physical, PhysicalKey::Code(KeyCode::AltLeft | KeyCode::AltRight));
        if self.switcher.is_some() {
            if alt && !pressed {
                self.switch_commit();
            }
            // Shift goes on: with Alt it may switch the keyboard layout (as it
            // then does on the desktop), and programs inside keep in step.
            if matches!(physical, PhysicalKey::Code(KeyCode::ShiftLeft | KeyCode::ShiftRight)) {
                return false;
            }
            if pressed {
                match logical {
                    Key::Named(NamedKey::Tab) => self.switch_step(if mods.shift_key() { -1 } else { 1 }),
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => self.switch_step(1),
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => self.switch_step(-1),
                    Key::Named(NamedKey::Enter) => self.switch_commit(),
                    Key::Named(NamedKey::Escape) => self.switch_cancel(),
                    _ => {}
                }
            }
            return pressed;
        }
        if pressed && mods.alt_key() && !mods.control_key() && !mods.super_key() {
            match logical {
                Key::Named(NamedKey::Tab) => {
                    self.apps.alt_taken();
                    self.switch_start(mods.shift_key());
                    return true;
                }
                Key::Named(NamedKey::Space) => {
                    self.apps.alt_taken();
                    if self.search.open {
                        self.search_close();
                    } else {
                        self.search_open();
                    }
                    return true;
                }
                _ => {}
            }
        }
        if !self.search.open || !pressed {
            return false;
        }
        match logical {
            Key::Named(NamedKey::Escape) => self.search_close(),
            Key::Named(NamedKey::Enter) => self.search_choose(),
            Key::Named(NamedKey::ArrowDown) => self.search.step(1),
            Key::Named(NamedKey::ArrowUp) => self.search.step(-1),
            Key::Named(NamedKey::Tab) => self.search.step(if mods.shift_key() { -1 } else { 1 }),
            Key::Named(NamedKey::Backspace) if mods.control_key() => {
                self.search.query.clear();
                self.search.refresh();
            }
            Key::Named(NamedKey::Backspace) => self.search.backspace(),
            _ => {
                if let Some(t) = text.filter(|_| !mods.control_key() && !mods.alt_key() && !mods.super_key()) {
                    self.search.type_text(t);
                }
            }
        }
        self.show_search();
        true
    }

    fn search_open(&mut self) {
        self.switch_cancel();
        let order = self.apps.windows_by_recency(&self.scene);
        self.search.open(&self.scene, &order);
        // Programs open on the desktop say so (Firefox and Discord can move).
        #[cfg(target_os = "linux")]
        {
            let running = desktop::running_outside();
            self.search.note_programs(|p| {
                let name = search::program_of(&p.exec);
                let movable = matches!(name.as_str(), "firefox" | "firefox-esr" | "firefox-bin")
                    || desktop::electron_names(&name).is_some();
                desktop::is_running(&running, &name).then(|| {
                    if movable { "open on your desktop: Enter moves it here" } else { "open on your desktop" }.to_string()
                })
            });
        }
        self.hud.help = false;
        self.show_search();
    }

    fn search_close(&mut self) {
        self.search.close();
        self.show_search();
    }

    /// Shows the search bar as it is now.
    fn show_search(&mut self) {
        self.hud.search = self.search.open.then(|| SearchView {
            query: self.search.query.clone(),
            rows: self.search.results().map(|e| (e.tag, e.title.clone(), e.detail.clone())).collect(),
            selected: self.search.selected,
            note: self.search.confirm.as_ref().map(|(_, n)| n.clone()),
        });
        self.hud.dirty = true;
    }

    /// A click while the search bar is open.
    fn search_click(&mut self) {
        let (x, y) = (self.input.cursor.x as f32, self.input.cursor.y as f32);
        let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        if let Some(k) = self.hud.search_rows.iter().position(inside) {
            if k != self.search.selected {
                self.search.selected = k;
                self.search.confirm = None;
            }
            self.search_choose();
        } else if !inside(&self.hud.search_box) {
            self.search_close();
        }
    }

    /// Goes to the chosen result: a program's window gets the keyboard, a
    /// panel comes in front of you, a program starts inside.
    fn search_choose(&mut self) {
        let Some(e) = self.search.chosen().cloned() else { return };
        match e.found {
            search::Found::Panel(Source::App(id)) => {
                self.search_close();
                self.go_to_window(id);
            }
            search::Found::Panel(source) => {
                self.search_close();
                // A tab: Firefox inside goes to it, if it is there.
                if matches!(source, Source::Session(_) | Source::Tab(_)) && self.open_tab(source).is_ok() {
                    return;
                }
                if let Some(i) = self.scene.panels.iter().position(|p| p.source == source && !p.leaving && !p.dead) {
                    let b = self.scene.cam.basis(self.aspect());
                    self.scene.bring_forward(i);
                    self.scene.raise(i, &b);
                    self.apps.set_focus(None);
                }
            }
            search::Found::Program(program) => {
                let again = matches!(&self.search.confirm, Some((search::Found::Program(q), _)) if *q == program);
                match self.start_program(&program, again) {
                    Started::Note(note) => {
                        self.search_close();
                        self.hud.toast(note);
                    }
                    Started::Ask(question) => {
                        self.search.confirm = Some((search::Found::Program(program), question));
                        self.show_search();
                    }
                }
            }
        }
    }

    /// Has the Firefox inside switch to the tab a panel shows, and gives its
    /// window the keyboard. Only for the tabs of a Firefox inside: those of a
    /// Firefox on the desktop are never switched. What to tell if it cannot.
    #[cfg(not(target_os = "linux"))]
    fn open_tab(&mut self, _source: Source) -> Result<(), String> {
        Err("Tabs can be switched to in a Firefox inside the black hole, which needs Linux".into())
    }

    /// Has the Firefox inside switch to the tab a panel shows, and gives its
    /// window the keyboard. Only for the tabs of a Firefox inside: those of a
    /// Firefox on the desktop are never switched. What to tell if it cannot.
    #[cfg(target_os = "linux")]
    fn open_tab(&mut self, source: Source) -> Result<(), String> {
        let elsewhere = || {
            if desktop::firefox_on_desktop().is_some() {
                "That tab is in Firefox on your desktop: W moves Firefox here, and then a click on a tab goes to it"
            } else {
                "That tab is from Firefox's last session, and Firefox is not open: W starts it here"
            }
            .to_string()
        };
        let Some((place, title)) = self.live.tab_place(source) else { return Err(elsewhere()) };
        if !self.apps.socket().is_some_and(|s| desktop::profile_inside(&place.profile, s)) {
            return Err(elsewhere());
        }
        // Its window: the one showing what the file says that window shows;
        // else the one opened in its place (Firefox opens them in the
        // file's order).
        let wins = self.apps.windows_where(|a| a.contains("firefox"));
        let shows = |t: &String| !place.window_shows.is_empty() && t.starts_with(&place.window_shows);
        let app = match wins.as_slice() {
            [] => return Err("Firefox has no window inside".into()),
            [(a, _)] => *a,
            many => many.iter().find(|(_, t)| shows(t)).or(many.get(place.window)).unwrap_or(&many[0]).0,
        };
        self.go_to_window(app);
        // Already shown (or one of the same title: no telling them apart).
        if !title.is_empty() && self.apps.title_of(app).is_some_and(|t| t.starts_with(&title)) {
            return Ok(());
        }
        let (Some(item), Some(tab)) = (place.item, place.tab) else {
            return Err("That tab is in a collapsed tab group: open the group in Firefox first".into());
        };
        if debug() {
            eprintln!("[debug] switching window {app} to tab item {item} (tab {tab} of {})", place.tabs);
        }
        self.apps.switch_tab(app, item, tab, place.tabs, title, (place.before, place.after));
        Ok(())
    }

    /// Gives window `app` inside the keyboard, bringing it in front of you
    /// if it is out of sight or behind another.
    fn go_to_window(&mut self, app: u32) {
        if debug() {
            eprintln!("[debug] go to window {app}");
        }
        let b = self.scene.cam.basis(self.aspect());
        if let Some(i) = self.scene.panels.iter().position(|p| p.source == Source::App(app) && !p.leaving && !p.dead) {
            if !self.scene.in_sight(i, &b) {
                self.scene.bring_forward(i);
            }
            self.scene.raise(i, &b);
        }
        self.apps.set_focus(Some(app));
    }

    /// W: Firefox inside. If it is open on the desktop, W again within a
    /// few seconds moves it inside.
    fn firefox_key(&mut self) {
        let again = self.asked.take().is_some_and(|(what, at)| what == "firefox" && at.elapsed() < Duration::from_secs(8));
        match self.start_firefox(again, "W again") {
            Started::Note(note) => self.hud.toast(note),
            Started::Ask(question) => {
                self.asked = Some(("firefox", Instant::now()));
                self.hud.toast(question);
            }
        }
    }

    /// Firefox inside: its window there gets the keyboard; or, if it is open
    /// on the desktop, it moves inside (when `again` says to go ahead, after
    /// asking with `how_again`); or it starts.
    fn start_firefox(&mut self, again: bool, how_again: &str) -> Started {
        if let Some(id) = self.apps.window_of(|a| a.contains("firefox")) {
            self.go_to_window(id);
            return Started::Note("Firefox is inside: Ctrl+N in it opens another window".into());
        }
        #[cfg(target_os = "linux")]
        if let Some(ff) = desktop::firefox_on_desktop() {
            if !again {
                return Started::Ask(format!(
                    "Firefox is open on your desktop. {how_again} moves it here: it closes there and opens inside with all your tabs"
                ));
            }
            return Started::Note(self.apps.move_inside(ff).unwrap_or_else(|e| e));
        }
        let _ = (again, how_again);
        Started::Note(self.apps.launch_firefox().unwrap_or_else(|e| e))
    }

    /// Starts a program inside (or, for Firefox and Discord, goes to the one
    /// there or moves the desktop's inside). `again`: asked a second time, to
    /// go ahead with what was asked about.
    fn start_program(&mut self, program: &search::Program, again: bool) -> Started {
        // Not through the session bus, which would start it on the desktop.
        let direct = search::direct_command(&program.exec);
        let exec = direct.as_deref().unwrap_or(&program.exec);
        let name = search::program_of(exec);
        if matches!(name.as_str(), "firefox" | "firefox-esr" | "firefox-bin") {
            return self.start_firefox(again, "Enter again");
        }
        #[cfg(target_os = "linux")]
        if desktop::electron_names(&name).is_some() {
            let key = if name.to_lowercase().contains("vesktop") { "vesktop" } else { "discord" };
            if let Some(id) = self.apps.window_of(|a| a.to_lowercase().contains(key)) {
                self.go_to_window(id);
                return Started::Note(format!("{} is inside", program.name));
            }
            if let Some(d) = desktop::electron_on_desktop(exec, &program.name) {
                if !again {
                    return Started::Ask(format!(
                        "{} is open on your desktop. Enter again moves it here: it closes there and opens inside, still signed in",
                        program.name
                    ));
                }
                return Started::Note(self.apps.move_inside(d).unwrap_or_else(|e| e));
            }
            let words = desktop::wayland_words(exec);
            let r = self.apps.launch_words(&words).map(|()| format!("Starting {} inside", program.name));
            return Started::Note(r.unwrap_or_else(|e| e));
        }
        let result = match name.as_str() {
            "kitty" | "foot" | "alacritty" if !program.terminal => self.apps.launch_terminal_named(exec),
            _ if program.terminal => self.apps.launch_in_terminal(exec, &program.name),
            _ => self.apps.launch(exec).map(|()| {
                #[cfg(target_os = "linux")]
                let outside = desktop::is_running(&desktop::running_outside(), &name);
                #[cfg(not(target_os = "linux"))]
                let outside = false;
                let also = if outside { ". It is open on your desktop too, so its window may open there" } else { "" };
                format!("Starting {} inside{also}", program.name)
            }),
        };
        Started::Note(result.unwrap_or_else(|e| e))
    }

    /// Alt+Tab: shows the programs' windows, the one that had the keyboard
    /// before the one that has it now chosen (back from the last with Shift).
    fn switch_start(&mut self, back: bool) {
        if self.search.open {
            self.search_close();
        }
        let order = self.apps.windows_by_recency(&self.scene);
        if order.is_empty() {
            self.hud.toast("No programs inside yet: T starts a terminal, W Firefox, / finds others");
            return;
        }
        let current = self.apps.focused().is_some_and(|f| order.first() == Some(&f));
        let n = order.len();
        let at = if back { n - 1 } else if current { 1 % n } else { 0 };
        self.switcher = Some((order, at));
        self.show_switcher();
    }

    fn switch_step(&mut self, by: i32) {
        if let Some((order, at)) = &mut self.switcher {
            *at = (*at as i32 + by).rem_euclid(order.len() as i32) as usize;
        }
        self.show_switcher();
    }

    fn switch_commit(&mut self) {
        if let Some((order, at)) = self.switcher.take()
            && let Some(&app) = order.get(at)
        {
            self.go_to_window(app);
        }
        self.show_switcher();
    }

    fn switch_cancel(&mut self) {
        if self.switcher.take().is_some() {
            self.show_switcher();
        }
    }

    fn show_switcher(&mut self) {
        self.hud.switcher = self.switcher.as_ref().map(|(order, at)| {
            let list = order
                .iter()
                .map(|&a| {
                    let p = self.scene.panels.iter().find(|p| p.source == Source::App(a));
                    p.map_or_else(|| (format!("window {a}"), String::new()), |p| (p.title.clone(), p.label.clone()))
                })
                .collect();
            (list, *at)
        });
        self.hud.dirty = true;
    }

    fn poll_live(&mut self) {
        for notice in self.live.poll(&mut self.scene, &self.renderer) {
            match notice {
                content::Notice::Status(s) => {
                    self.hud.status = s;
                    self.hud.dirty = true;
                }
                content::Notice::Toast(t) => self.hud.toast(t),
                content::Notice::Replaced => {
                    self.input.drag = None;
                    self.input.hover = None;
                }
            }
        }
    }

    /// Removes panels that have faded away, keeping the input's hold on the
    /// others.
    fn reap(&mut self) {
        let Some(map) = self.scene.reap() else { return };
        let at = |i: usize| map.get(i).copied().flatten();
        match self.input.drag.as_mut().map(|d| (at(d.panel), d)) {
            Some((Some(i), d)) => d.panel = i,
            Some((None, _)) => self.input.drag = None,
            None => {}
        }
        self.input.hover = self.input.hover.and_then(at);
    }

    /// Automatic quality: keeps the GPU work per frame at a share of the
    /// display's refresh period (leaving room for the compositor), and
    /// lowers that share if frames still miss their slot.
    fn adjust_quality(&mut self, dt: f64) {
        let late = self.frame_ms > self.period_ms * 1.3;
        if late {
            self.late_time += dt;
            self.ontime_time = 0.0;
        } else {
            self.ontime_time += dt;
            self.late_time = 0.0;
        }
        self.adjust_timer += dt;
        if self.adjust_timer < 0.5 {
            return;
        }
        self.adjust_timer = 0.0;
        if let Quality::Fixed(s) = self.quality {
            self.scale = s;
            return;
        }
        let Some(ms) = self.gpu_ms else {
            // No GPU timer: steer by the frame time alone.
            if late {
                self.lower_scale(0.93);
            } else if self.frame_ms < self.period_ms * 1.08 {
                self.raise_scale(1.01);
            }
            return;
        };
        if self.late_time > 1.0 && ms < self.period_ms * self.budget * 1.1 {
            self.budget = (self.budget * 0.93).max(0.4);
            self.late_time = 0.0;
        } else if self.ontime_time > 6.0 {
            self.budget = (self.budget * 1.02).min(0.7);
            self.ontime_time = 0.0;
        }
        let target = self.period_ms * self.budget;
        // Trace cost grows with the square of the scale.
        if ms > target * 1.06 {
            self.lower_scale((target / ms).sqrt().clamp(0.8, 0.98));
        } else if self.scale >= 1.0 {
            // Full resolution holds: the next time it is given up, try it
            // again sooner.
            self.full_backoff = (self.full_backoff * 0.9).max(FULL_RETRY_MIN);
        } else if ms < target * 0.85 {
            self.raise_scale((target / ms).sqrt().clamp(1.0, 1.04));
        }
    }

    // At full resolution the tracer shades what its rays hit itself, and
    // the composite pass is left out: that costs about what SPLIT_MAX of
    // full resolution does with it. So the scale is either 1 or at most
    // that, and full resolution is tried whenever the scale has reached
    // SPLIT_MAX with time to spare, less often each time it proves too
    // slow.
    fn lower_scale(&mut self, by: f32) {
        if self.scale >= 1.0 {
            self.scale = SPLIT_MAX;
            self.full_retry = self.start.elapsed().as_secs_f64() + self.full_backoff;
            self.full_backoff = (self.full_backoff * 2.0).min(60.0);
        } else {
            self.scale = (self.scale * by).max(0.35);
        }
    }

    fn raise_scale(&mut self, by: f32) {
        let up = self.scale * by;
        if up <= SPLIT_MAX {
            self.scale = up;
        } else if self.scale < SPLIT_MAX {
            self.scale = SPLIT_MAX;
        } else if self.start.elapsed().as_secs_f64() >= self.full_retry {
            self.scale = 1.0;
        }
    }

    fn frame_tick(&mut self, fonts: &Fonts) {
        let now = Instant::now();
        let cpu_start = now;
        let dt = (now - self.last).as_secs_f64().min(0.1);
        self.last = now;
        let t = self.start.elapsed().as_secs_f64();
        self.poll_live();
        for note in self.apps.poll(&mut self.scene, &mut self.renderer) {
            self.hud.toast(note);
        }
        // Where programs' windows show at their own size: one pixel of them
        // on one of the screen (in logical pixels).
        let logical_h = self.config.height as f64 / self.window.scale_factor().max(0.5);
        self.scene.aspect = self.aspect();
        self.scene.near = 6.4 / art::WIN_TEX as f64 * logical_h / (2.0 * (self.scene.cam.fov_y * 0.5).tan());

        // Camera drifts slowly round when left alone.
        // Not while a program has the keyboard: its window would drift away.
        let idle = self.last_input.elapsed().as_secs_f64() > 6.0 && !self.apps.typing();
        if self.scene.auto_orbit && idle && self.input.drag.is_none() && self.input.orbit.is_none() {
            self.scene.cam.t_yaw += dt * 0.035;
            // In cinema mode it also rises and sinks (6 degrees either way,
            // over 70 s) and moves in and out (11%, over 114 s), like a crane.
            if self.look.cinema {
                self.drift += dt;
                self.scene.cam.t_pitch += dt * 0.0098 * (self.drift * 0.09).cos();
                self.scene.cam.t_dist *= (dt * 0.006 * (self.drift * 0.055).cos()).exp();
            }
        }

        self.scene.update(dt);
        self.reap();
        let step = (dt / CINEMA_SECONDS) as f32;
        let target = if self.look.cinema { 1.0 } else { 0.0 };
        self.look.letterbox += (target - self.look.letterbox).clamp(-step, step);
        let b = self.scene.cam.basis(self.aspect());
        let esc = self.scene.escape_u(&b);

        // Dragged panel follows the cursor along its bent line of sight.
        if let Some(d) = &mut self.input.drag {
            let ndc = DVec2::new(
                self.input.cursor.x / self.config.width as f64 * 2.0 - 1.0,
                1.0 - self.input.cursor.y / self.config.height as f64 * 2.0,
            );
            if let Some(p) = self.scene.panels.get_mut(d.panel) {
                let target = scene::point_at(b.pos, b.ray(ndc), esc, d.s);
                let g = scene::geom(p, &b);
                let mut np = target - g.ax * d.a - g.ay * d.b;
                if np.length() < 1.4 {
                    np = np.normalize_or(DVec3::X) * 1.4;
                }
                let sim_dt = if self.scene.paused { 0.0 } else { dt * self.scene.time_scale };
                p.vel = if sim_dt > 0.0 { ((np - p.pos) / sim_dt).clamp_length_max(0.85) } else { DVec3::ZERO };
                p.pos = np;
                d.hist.push_back((t, np));
                while d.hist.len() > 2 && t - d.hist.front().unwrap().0 > 0.3 {
                    d.hist.pop_front();
                }
            }
        }

        let (panels, map, geoms) = self.scene.build(&b);

        // Hover highlight and cursor shape; the pointer goes to the program
        // it is on (no highlight there: it is being used).
        let over = self.pointer_target(&b, esc, &map, &geoms);
        self.apps.track(&self.scene, &b, esc, b.ray(self.ndc(self.input.cursor)), over);
        let program = self.apps.pointer_shape();
        let hover = over.map(|(i, _, _)| i).filter(|_| program.is_none());
        self.input.hover = hover;
        let dragging = self.input.drag.as_ref().map(|d| d.panel);
        for (i, p) in self.scene.panels.iter_mut().enumerate() {
            let target = if dragging == Some(i) {
                1.0
            } else if hover == Some(i) {
                0.45
            } else {
                0.0
            };
            p.highlight += (target - p.highlight) * (1.0 - (-dt * 12.0).exp()) as f32;
        }
        let icon = if dragging.is_some() {
            Some(CursorIcon::Grabbing)
        } else if self.input.orbit.is_some() {
            Some(CursorIcon::AllScroll)
        } else if let Some(shape) = program {
            shape
        } else if hover.is_some() {
            Some(CursorIcon::Grab)
        } else {
            Some(CursorIcon::Default)
        };
        if icon.is_some() != self.cursor_visible {
            self.cursor_visible = icon.is_some();
            self.window.set_cursor_visible(self.cursor_visible);
        }
        if let Some(icon) = icon.filter(|&i| i != self.cursor_icon) {
            self.window.set_cursor(icon);
            self.cursor_icon = icon;
        }

        for e in self.scene.events.drain(..) {
            if debug() {
                eprintln!("[debug] event: {e}");
            }
            self.hud.toast(e);
        }

        // Timing and automatic quality.
        self.frame_ms += ((dt * 1000.0) as f32 - self.frame_ms) * 0.1;
        if let Some(ms) = self.renderer.poll_gpu_ms() {
            self.gpu_ms = Some(self.gpu_ms.map_or(ms, |g| g + (ms - g) * 0.2));
        }
        self.adjust_quality(dt);
        self.fps_frames += 1;
        self.fps_timer += dt;
        if self.fps_timer >= 0.5 {
            self.fps = self.fps_frames as f32 / self.fps_timer as f32;
            self.fps_frames = 0;
            self.fps_timer = 0.0;
            if debug() {
                eprintln!(
                    "[debug] {:.0} fps, frame {:.1} ms, CPU {:.1} ms, GPU {} (budget {:.0}%), rays at {:.0}%, {} panels",
                    self.fps,
                    self.frame_ms,
                    self.cpu_ms,
                    self.gpu_ms.map(|g| format!("{g:.1} ms")).unwrap_or("n/a".into()),
                    self.budget * 100.0,
                    self.scale * 100.0,
                    panels.len()
                );
            }
            if self.hud.stats {
                let gpu = self.gpu_ms.map(|g| format!(" · GPU {g:.1} ms")).unwrap_or_default();
                let q = match self.quality {
                    Quality::Auto => "auto",
                    Quality::Fixed(_) => "fixed",
                };
                self.hud.stats_text = format!(
                    "{:.0} fps{gpu} · rays at {:.0}% ({q}) · {} panels",
                    self.fps,
                    self.scale * 100.0,
                    panels.len()
                );
                self.hud.dirty = true;
            }
        }

        self.hud.tick();
        if self.hud.dirty {
            let ui = self.window.scale_factor() as f32;
            self.hud.draw(fonts, ui);
            self.renderer.upload_hud(self.hud.img.as_raw(), self.hud.img.width(), self.hud.img.height());
        }

        let (w, h) = (self.config.width, self.config.height);
        let tw = ((w as f32 * self.scale).round() as u32).clamp(1, w);
        let th = ((h as f32 * self.scale).round() as u32).clamp(1, h);
        let g = make_globals(
            &self.scene,
            &b,
            &self.look,
            (w, h),
            (tw, th),
            panels.len(),
            esc,
            t,
            self.frame,
            self.renderer.encodes_srgb(),
            true,
        );

        let cpu_before = cpu_start.elapsed();
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.renderer.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let cmd = self.renderer.render(&view, &g, &panels);
        self.renderer.queue.submit([cmd]);
        self.window.pre_present_notify();
        let encode_start = Instant::now();
        self.renderer.queue.present(frame);
        self.renderer.after_submit();
        self.apps.frame(&self.scene);
        self.frame += 1;
        let cpu = (cpu_before + encode_start.elapsed()).as_secs_f32() * 1000.0;
        self.cpu_ms += (cpu - self.cpu_ms) * 0.1;
    }
}

// ---------------------------------------------------------------- offscreen

const HEADLESS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// A renderer without a window, for still renders, benchmarks and tests.
fn headless_renderer() -> Renderer {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .unwrap_or_else(|e| fatal(&format!("no suitable GPU: {e}")));
    let info = adapter.get_info();
    eprintln!("GPU: {} ({:?})", info.name, info.backend);
    let (device, queue, timestamps) = request_device(&adapter);
    let t0 = Instant::now();
    let r = Renderer::new(device, queue, HEADLESS_FORMAT, timestamps);
    eprintln!("assets built in {:.2}s", t0.elapsed().as_secs_f64());
    r
}

/// Starts the --run programs inside and waits until each has a window on a
/// panel (and a moment more, for what they draw first), for a --shot.
fn show_programs(a: &Args, r: &mut Renderer, scene: &mut Scene, fonts: &Arc<Fonts>) -> apps::Apps {
    let mut apps = apps::Apps::start(fonts.clone());
    for line in &a.run {
        if let Err(e) = apps.launch(line) {
            fatal(&e);
        }
    }
    let (w, h) = a.size;
    scene.aspect = w as f64 / h as f64;
    scene.near = 6.4 / art::WIN_TEX as f64 * h as f64 / (2.0 * (scene.cam.fov_y * 0.5).tan());
    let start = Instant::now();
    let mut all_since = None;
    while start.elapsed() < Duration::from_secs(40) {
        for note in apps.poll(scene, r) {
            eprintln!("{note}");
        }
        apps.frame(scene);
        let shown = scene.panels.iter().filter(|p| p.is_app()).count();
        if shown >= a.run.len() {
            let since = *all_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(2500) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let shown = scene.panels.iter().filter(|p| p.is_app()).count();
    eprintln!("{shown} program window(s) shown after {:.1}s", start.elapsed().as_secs_f64());
    for p in scene.panels.iter_mut().filter(|p| p.is_app()) {
        p.appear = 1.0;
        p.fade = 1.0;
    }
    apps
}

fn offscreen(a: &Args, fonts: &Arc<Fonts>) {
    let mut r = headless_renderer();
    if a.bench.is_some() {
        r.enable_profiling();
    }
    let (w, h) = a.size;
    r.resize(w, h);

    let mut scene = Scene::new();
    if let Some(y) = a.yaw {
        scene.cam.yaw = y;
        scene.cam.t_yaw = y;
    }
    if let Some(p) = a.pitch {
        scene.cam.pitch = p;
        scene.cam.t_pitch = p;
    }
    if let Some(d) = a.dist {
        scene.cam.dist = d;
        scene.cam.t_dist = d;
    }
    let (panels, note) =
        content::load_content(fonts, a, true, true, &mut std::collections::HashMap::new(), &mut |s| eprintln!("{s}"));
    eprintln!("content: {note}");
    content::install(&r, &mut scene, panels);
    scene.settle();
    // Programs inside (they close when this returns).
    let _apps = (!a.run.is_empty()).then(|| show_programs(a, &mut r, &mut scene, fonts));
    scene.time = a.time;
    scene.set_quasar_now(a.quasar);
    if a.switch {
        scene.set_quasar(!a.quasar);
    }
    // Test states: let one panel go (by index) and run the simulation.
    if let Some(k) = a.drop {
        if let Some(p) = scene.panels.get_mut(k) {
            p.vel = DVec3::ZERO;
            p.motion = Motion::Free;
        }
    }
    let steps = (a.simulate * 60.0).round() as usize;
    for _ in 0..steps {
        scene.update(1.0 / 60.0);
    }
    for e in scene.events.drain(..) {
        eprintln!("event: {e}");
    }
    if let Some(p) = a.drop.and_then(|k| scene.panels.get(k)) {
        eprintln!("dropped panel: r {:.2}, motion {:?}, fade {:.2}", p.pos.length(), p.motion, p.fade);
    }

    let mut hud = Hud::new(w, h);
    hud.quasar = scene.quasar;
    hud.cinema = a.cinema;
    if a.hud {
        hud.help = true;
        hud.toast(note);
        hud.draw(fonts, 1.0);
        r.upload_hud(hud.img.as_raw(), w, h);
    }

    let target = r.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HEADLESS_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let scale = a.scale.unwrap_or(1.0);
    let (tw, th) = (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1));

    let frames = a.bench.unwrap_or(1).max(1);
    let mut times = Vec::new();
    let mut gpu_times = Vec::new();
    let mut pass_ms: Vec<f64> = Vec::new();
    for i in 0..frames {
        let b = scene.cam.basis(w as f64 / h as f64);
        let (panels, _, _) = scene.build(&b);
        let esc = scene.escape_u(&b);
        let mut look = Look::default();
        if let Some(s) = a.steps {
            look.steps = s;
        }
        if a.cinema {
            look.cinema = true;
            look.letterbox = 1.0;
        }
        let g = make_globals(&scene, &b, &look, (w, h), (tw, th), panels.len(), esc, i as f64 / 60.0, i as u64, true, a.hud);
        let start = Instant::now();
        let cmd = r.render(&view, &g, &panels);
        r.queue.submit([cmd]);
        r.after_submit();
        let _ = r.device.poll(wgpu::PollType::wait_indefinitely());
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        if a.bench.is_some() {
            r.read_profile();
            for (k, (_, ms)) in r.profile_ms.iter().enumerate() {
                if pass_ms.len() <= k {
                    pass_ms.push(0.0);
                }
                if i >= 5 {
                    pass_ms[k] += ms;
                }
            }
        }
        if let Some(ms) = r.poll_gpu_ms() {
            gpu_times.push(ms as f64);
        }
        if a.bench.is_some() {
            scene.update(1.0 / 60.0);
        }
    }
    if a.bench.is_some() {
        let skip = (times.len() / 5).min(5);
        let avg = |v: &[f64]| v.iter().skip(skip).sum::<f64>() / (v.len() - skip).max(1) as f64;
        println!(
            "{}x{} rays at {:.0}%: {:.2} ms/frame wall, {} GPU",
            w,
            h,
            scale * 100.0,
            avg(&times),
            if gpu_times.is_empty() { "n/a".to_string() } else { format!("{:.2} ms", avg(&gpu_times)) }
        );
        let counted = (frames as usize).saturating_sub(5).max(1) as f64;
        let parts: Vec<String> =
            r.profile_ms.iter().zip(&pass_ms).map(|((n, _), ms)| format!("{n} {:.2}", ms / counted)).collect();
        println!("  per pass (ms): {}", parts.join(", "));
    }

    if let Some(path) = &a.shot {
        let row = (w * 4).div_ceil(256) * 256;
        let buf = r.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = r.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        r.queue.submit([enc.finish()]);
        buf.map_async(wgpu::MapMode::Read, .., |_| {});
        let _ = r.device.poll(wgpu::PollType::wait_indefinitely());
        let data = buf.get_mapped_range(..).unwrap_or_else(|e| fatal(&format!("readback failed: {e}")));
        let mut img = image::RgbaImage::new(w, h);
        for y in 0..h {
            let src = &data[(y * row) as usize..(y * row + w * 4) as usize];
            img.as_mut()[(y * w * 4) as usize..((y + 1) * w * 4) as usize].copy_from_slice(src);
        }
        drop(data);
        img.save(path).unwrap_or_else(|e| fatal(&format!("could not write {path}: {e}")));
        eprintln!("wrote {path}");
    }
}

/// The release .exe on Windows has no console of its own: show command-line
/// output in the one it was started from.
fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // Started by Firefox, for the Black hole extension.
    if ipc::is_host(&raw) {
        ipc::run_host();
    }
    if raw.iter().any(|a| matches!(a.as_str(), "--install" | "--uninstall" | "-h" | "--help")) {
        attach_console();
    }
    match raw.first().map(String::as_str) {
        Some(cmd @ ("--install" | "--uninstall")) => {
            let r = if cmd == "--install" { install::install() } else { install::uninstall() };
            match r {
                Ok(msg) => {
                    println!("{}:\n{msg}", if cmd == "--install" { "Installed" } else { "Removed" });
                    std::process::exit(0)
                }
                Err(e) => fatal(&e),
            }
        }
        _ => {}
    }
    let args = parse_args();
    let fonts = Arc::new(Fonts::load());
    if !fonts.ok() {
        eprintln!("blackhole: no usable font found; text will be missing");
    }
    if args.shot.is_some() || args.bench.is_some() {
        offscreen(&args, &fonts);
        return;
    }
    dbg_stage("creating event loop");
    let event_loop = EventLoop::new().unwrap_or_else(|e| fatal(&format!("no display: {e}")));
    dbg_stage("event loop ready");
    let mut app = App { args, fonts, run: None };
    if let Err(e) = event_loop.run_app(&mut app) {
        fatal(&format!("{e}"));
    }
}
