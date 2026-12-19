// The release .exe on Windows opens no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Interactive, animated Schwarzschild black hole.
//!
//! Light is ray traced on the GPU along real curved paths. Open windows on
//! this computer (captured through niri) and open Firefox tabs float around
//! the hole as panels: drag them, throw them into orbit, or drop them in.

mod art;
mod assets;
mod capture;
mod desktop;
mod install;
mod render;
mod scene;

use art::Fonts;
use assets::MipLevel;
use glam::{DVec2, DVec3};
use render::{Globals, Renderer};
use scene::{Kind, Motion, Scene, Source};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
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
    close_on_drop: bool,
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
         --close-on-drop   windows you throw into the hole are closed for real (press X)\n\n\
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
         --switch          switch black hole / quasar as the simulation starts"
    );
    std::process::exit(0)
}

fn parse_args() -> Args {
    let mut a = Args {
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
        close_on_drop: false,
    };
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
            "--close-on-drop" => a.close_on_drop = true,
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
    }
}

/// Height of each letterbox bar (pixels) with the bars `amount` of the way in.
fn letterbox_bar(full: (u32, u32), amount: f32) -> f64 {
    let (w, h) = (full.0 as f64, full.1 as f64);
    let t = amount.clamp(0.0, 1.0) as f64;
    let ease = t * t * (3.0 - 2.0 * t);
    (0.5 * (h - w / CINEMA_ASPECT)).max(0.0) * ease
}

// ---------------------------------------------------------------- content

struct Prepared {
    kind: Kind,
    source: Source,
    title: String,
    width: u32,
    height: u32,
    levels: Vec<MipLevel>,
}

enum Incoming {
    Status(String),
    Done { panels: Vec<Prepared>, note: String },
}

fn prepare(kind: Kind, source: Source, title: String, img: image::RgbaImage) -> Prepared {
    let (width, height) = img.dimensions();
    Prepared { kind, source, title, width, height, levels: assets::mips_rgba8_srgb(width, height, img.into_raw()) }
}

/// Gathers the panels: real windows and tabs, or demo ones.
fn load_content(fonts: &Fonts, a: &Args, status: &mut dyn FnMut(String)) -> (Vec<Prepared>, String) {
    let mut panels = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    if a.empty {
        return (panels, "no panels".into());
    }
    let demo = |panels: &mut Vec<Prepared>| {
        for (app, title, img) in art::demo_windows(fonts) {
            let framed = art::window_panel(fonts, &img, &app, &title);
            panels.push(prepare(Kind::Window, Source::Static, title, framed));
        }
        for (title, domain) in art::demo_tabs() {
            panels.push(prepare(Kind::Tab, Source::Static, title.clone(), art::tab_card(fonts, &title, &domain, false)));
        }
    };
    if a.demo {
        demo(&mut panels);
        return (panels, "demo windows and tabs".into());
    }
    if a.windows && a.max_windows > 0 {
        status("Capturing open windows…".into());
        let mut wins = Vec::new();
        match capture::capture_windows(std::process::id(), a.max_windows, |shot| {
            let framed = art::window_panel(fonts, &shot.image, &shot.app_id, &shot.title);
            let title = if shot.title.is_empty() { shot.app_id.clone() } else { shot.title.clone() };
            wins.push(prepare(Kind::Window, Source::Window(shot.id), title, framed));
        }) {
            Ok(n) => notes.push(format!("{n} window{}", if n == 1 { "" } else { "s" })),
            Err(e) => notes.push(e),
        }
        panels.extend(wins);
    }
    if a.tabs && a.max_tabs > 0 {
        status("Reading Firefox tabs…".into());
        match capture::firefox_tabs(a.max_tabs) {
            Ok((tabs, total)) => {
                let n = tabs.len();
                for t in tabs {
                    let card = art::tab_card(fonts, &t.title, &t.domain, t.pinned);
                    panels.push(prepare(Kind::Tab, Source::Static, t.title, card));
                }
                notes.push(if total > n { format!("{n} of {total} Firefox tabs") } else { format!("{n} Firefox tabs") });
            }
            Err(e) => notes.push(e),
        }
    }
    if panels.is_empty() {
        demo(&mut panels);
        notes.push("nothing captured, so showing demo panels".into());
    }
    (panels, notes.join(" · "))
}

fn spawn_loader(fonts: Arc<Fonts>, a: Args) -> Receiver<Incoming> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let tx2 = tx.clone();
        let (panels, note) = load_content(&fonts, &a, &mut |s| {
            let _ = tx2.send(Incoming::Status(s));
        });
        let _ = tx.send(Incoming::Done { panels, note });
    });
    rx
}

/// Uploads prepared panels and puts them in the scene (replacing any).
fn install_panels(renderer: &Renderer, scene: &mut Scene, panels: Vec<Prepared>) {
    scene.clear_panels();
    let (mut wl, mut cl) = (0u32, 0u32);
    for p in panels {
        if scene.panels.len() >= scene::MAX_PANELS {
            break;
        }
        match p.kind {
            Kind::Window if wl < render::WIN_LAYERS => {
                renderer.upload_panel(true, wl, &p.levels);
                let t = art::WIN_TEX as f32;
                let world = 6.4 / art::WIN_TEX as f64;
                scene.add_panel(
                    Kind::Window,
                    p.source,
                    wl,
                    [p.width as f32 / t, p.height as f32 / t],
                    DVec2::new(p.width as f64, p.height as f64) * world * 0.5,
                    p.title,
                );
                wl += 1;
            }
            Kind::Tab if cl < render::CARD_LAYERS => {
                renderer.upload_panel(false, cl, &p.levels);
                scene.add_panel(Kind::Tab, p.source, cl, [1.0, 1.0], DVec2::new(1.6, 0.5), p.title);
                cl += 1;
            }
            _ => {}
        }
    }
    scene.arrange();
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

fn debug() -> bool {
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
}

const KEYS: [(&str, &str); 18] = [
    ("Drag a window or tab", "move it (it is lensed too)"),
    ("Double-click it", "switch to that window"),
    ("Release while moving", "throw it: orbit or fall in"),
    ("Scroll while dragging", "push it away / pull it closer"),
    ("Drag empty space / right-drag", "orbit the camera"),
    ("Scroll", "zoom"),
    ("Space", "pause time"),
    ("+  /  -", "speed up / slow down time"),
    ("S", "let go of everything (it falls in)"),
    ("O", "put everything in orbit"),
    ("R", "reset the layout, bring lost ones back"),
    ("C", "capture windows and tabs again"),
    ("X", "what you throw in is closed for real (on/off)"),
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
        }
    }

    fn resize(&mut self, w: u32, h: u32) {
        if self.img.width() != w || self.img.height() != h {
            self.img = image::RgbaImage::new(w, h);
            self.dirty = true;
        }
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toasts.push((msg.into(), Instant::now()));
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

        if self.help {
            let pw = (640.0 * ui).min(w - 40.0);
            let row = 31.0 * ui;
            let ph = 120.0 * ui + row * KEYS.len() as f32;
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
        } else if !self.cinema {
            let hint = "H  help   ·   drag windows and tabs   ·   right-drag  orbit   ·   scroll  zoom";
            let size = 14.0 * ui;
            let tw = art::text_width(reg, hint, size);
            let y1 = h - 18.0 * ui;
            art::fill_round_rect(&mut self.img, 18.0 * ui, y1 - 30.0 * ui, 18.0 * ui + tw + 28.0 * ui, y1, 15.0 * ui, [10, 12, 18, 120]);
            art::draw_text(&mut self.img, reg, hint, 32.0 * ui, y1 - 10.0 * ui, size, [190, 198, 214, 220]);
        }
        self.dirty = false;
    }
}

// ---------------------------------------------------------------- input

struct Drag {
    panel: usize,
    a: f64,
    b: f64,
    s: f64,
    hist: VecDeque<(f64, DVec3)>,
}

#[derive(Default)]
struct Input {
    cursor: DVec2,
    inside: bool,
    orbit: Option<DVec2>,
    drag: Option<Drag>,
    hover: Option<usize>,
    /// The last left press on a panel: when, which, where (for double-clicks).
    last_press: Option<(Instant, usize, DVec2)>,
}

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
    loader: Option<Receiver<Incoming>>,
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
        scene.close_on_drop = self.args.close_on_drop;
        let loader = Some(spawn_loader(self.fonts.clone(), self.args.clone()));
        let mut hud = Hud::new(config.width, config.height);
        hud.quasar = self.args.quasar;
        hud.cinema = self.args.cinema;
        hud.status = Some("Starting…".into());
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
            loader,
            hud,
            input: Input::default(),
            quality: self.args.scale.map(Quality::Fixed).unwrap_or(Quality::Auto),
            scale: self.args.scale.unwrap_or(0.6),
            gpu_ms: None,
            frame_ms: 16.7,
            cpu_ms: 0.0,
            period_ms,
            budget: 0.62,
            late_time: 0.0,
            ontime_time: 0.0,
            adjust_timer: 0.0,
            fps_frames: 0,
            fps_timer: 0.0,
            fps: 0.0,
            start: now,
            last: now,
            last_input: now,
            frame: 0,
            drift: 0.0,
            cursor_icon: CursorIcon::Default,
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
        let args = self.args.clone();
        let Some(r) = self.run.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => el.exit(),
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
                match (button, state) {
                    (MouseButton::Left, ElementState::Pressed) => {
                        if r.begin_drag() {
                            r.check_double_click();
                        } else {
                            r.input.last_press = None;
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
            WindowEvent::KeyboardInput { event: KeyEvent { logical_key, state: ElementState::Pressed, repeat, .. }, .. } => {
                r.last_input = Instant::now();
                if debug() {
                    eprintln!("[debug] key {logical_key:?}");
                }
                r.key(el, &logical_key, repeat, &fonts, &args);
            }
            _ => {}
        }
    }
}

impl Running {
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
        if matches!(p.motion, Motion::Falling { .. }) {
            return false;
        }
        p.motion = Motion::Held;
        p.vel = DVec3::ZERO;
        let t = self.start.elapsed().as_secs_f64();
        let mut hist = VecDeque::new();
        hist.push_back((t, p.pos));
        self.input.drag = Some(Drag { panel: idx, a: hit.a, b: hit.b, s: hit.s, hist });
        true
    }

    /// A second press on the same panel, soon and close to the first, opens
    /// what it shows: the real window or tab comes to the front.
    fn check_double_click(&mut self) {
        let Some(idx) = self.input.drag.as_ref().map(|d| d.panel) else { return };
        let now = Instant::now();
        let cursor = self.input.cursor;
        let double = matches!(self.input.last_press, Some((t, i, at))
            if i == idx && now - t < Duration::from_millis(350) && at.distance(cursor) < 8.0);
        if !double {
            self.input.last_press = Some((now, idx, cursor));
            return;
        }
        self.input.last_press = None;
        let p = &self.scene.panels[idx];
        let title = scene::short(&p.title, 48);
        match desktop::focus(p.source) {
            Ok(()) => {
                // Let go of it where it is, and step out of the way.
                self.end_drag();
                self.window.set_minimized(true);
                self.hud.toast(format!("Opened “{title}”"));
            }
            Err(e) => self.hud.toast(e),
        }
    }

    fn end_drag(&mut self) {
        let Some(d) = self.input.drag.take() else { return };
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
        p.thrown = true;
        if v.length() < 0.012 {
            p.vel = DVec3::ZERO;
            p.motion = Motion::Parked { anchor: p.pos };
        } else {
            p.vel = v.clamp_length_max(0.65);
            p.motion = Motion::Free;
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, key: &Key, repeat: bool, fonts: &Arc<Fonts>, args: &Args) {
        let ch = match key {
            Key::Character(s) => s.to_lowercase(),
            _ => String::new(),
        };
        match (key, ch.as_str()) {
            (Key::Named(NamedKey::Escape), _) => {
                if self.hud.help {
                    self.hud.help = false;
                    self.hud.dirty = true;
                } else {
                    el.exit();
                }
            }
            (_, "q") => el.exit(),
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
                if self.loader.is_none() {
                    let mut a = args.clone();
                    a.demo = args.demo;
                    self.loader = Some(spawn_loader(fonts.clone(), a));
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
            (_, "x") if !repeat => {
                self.scene.close_on_drop = !self.scene.close_on_drop;
                self.hud.toast(if self.scene.close_on_drop {
                    "The horizon closes the windows you throw in (apps still ask about unsaved work)"
                } else {
                    "The horizon only hides what you throw in"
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

    fn poll_loader(&mut self) {
        let Some(rx) = &self.loader else { return };
        let mut done = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Incoming::Status(s) => {
                    self.hud.status = Some(s);
                    self.hud.dirty = true;
                }
                Incoming::Done { panels, note } => done = Some((panels, note)),
            }
        }
        if let Some((panels, note)) = done {
            self.input.drag = None;
            self.input.hover = None;
            install_panels(&self.renderer, &mut self.scene, panels);
            self.hud.status = None;
            self.hud.toast(note);
            self.loader = None;
        }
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
                self.scale *= 0.93;
            } else if self.frame_ms < self.period_ms * 1.08 {
                self.scale *= 1.01;
            }
            self.scale = self.scale.clamp(0.35, 1.0);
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
            self.scale *= (target / ms).sqrt().clamp(0.8, 0.98);
        } else if ms < target * 0.85 {
            self.scale *= (target / ms).sqrt().clamp(1.0, 1.04);
        }
        self.scale = self.scale.clamp(0.35, 1.0);
    }

    fn frame_tick(&mut self, fonts: &Fonts) {
        let now = Instant::now();
        let cpu_start = now;
        let dt = (now - self.last).as_secs_f64().min(0.1);
        self.last = now;
        let t = self.start.elapsed().as_secs_f64();
        self.poll_loader();

        // Camera drifts slowly round when left alone.
        let idle = self.last_input.elapsed().as_secs_f64() > 6.0;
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

        // Hover highlight and cursor shape.
        let hover = if self.input.drag.is_none() && self.input.orbit.is_none() && self.input.inside {
            scene::pick(b.pos, b.ray(self.ndc(self.input.cursor)), esc, &geoms).map(|h| map[h.index])
        } else {
            None
        };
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
            CursorIcon::Grabbing
        } else if self.input.orbit.is_some() {
            CursorIcon::AllScroll
        } else if hover.is_some() {
            CursorIcon::Grab
        } else {
            CursorIcon::Default
        };
        if icon != self.cursor_icon {
            self.window.set_cursor(icon);
            self.cursor_icon = icon;
        }

        for e in self.scene.events.drain(..) {
            if debug() {
                eprintln!("[debug] event: {e}");
            }
            self.hud.toast(e);
        }
        for (source, title) in self.scene.swallowed.drain(..) {
            if !self.scene.close_on_drop {
                continue;
            }
            // niri can take a moment to answer: off the render thread.
            std::thread::spawn(move || {
                if let Err(e) = desktop::close(source) {
                    eprintln!("blackhole: could not close “{title}”: {e}");
                }
            });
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
        self.frame += 1;
        let cpu = (cpu_before + encode_start.elapsed()).as_secs_f32() * 1000.0;
        self.cpu_ms += (cpu - self.cpu_ms) * 0.1;
    }
}

// ---------------------------------------------------------------- offscreen

fn offscreen(a: &Args, fonts: &Fonts) {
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
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let t0 = Instant::now();
    let mut r = Renderer::new(device, queue, format, timestamps);
    eprintln!("assets built in {:.2}s", t0.elapsed().as_secs_f64());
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
    let (panels, note) = load_content(fonts, a, &mut |s| eprintln!("{s}"));
    eprintln!("content: {note}");
    install_panels(&r, &mut scene, panels);
    scene.settle();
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
        format,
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

fn main() {
    match std::env::args().nth(1).as_deref() {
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
