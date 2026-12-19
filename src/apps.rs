//! The programs running inside the black hole, on the app's side: the panels
//! of their windows, and the mouse and keyboard going to them. The
//! compositor they run in is in `inside.rs`.

use crate::art::{self, Fonts};
use crate::inside::{FromInside, Inside, Picture, ToInside};
use crate::render::{self, Renderer};
use crate::scene::{self, Basis, Kind, Motion, PanelObj, PanelSpec, Scene, Source};
use glam::{DVec2, DVec3};
use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::event::MouseButton;
use winit::window::CursorIcon;

/// Where on a program's panel a point is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    /// Its title bar, by which the panel is moved.
    Bar,
    /// Its contents, at (x, y) pixels from their top left.
    Content(f64, f64),
}

/// The point (`a`, `b`) of a program's panel (-1 to 1 across it), in
/// pixels of its picture: title bar and contents.
fn picture_xy(p: &PanelObj, a: f64, b: f64) -> (f64, f64) {
    let w = p.uv_scale[0] as f64 * art::WIN_TEX as f64;
    let h = p.uv_scale[1] as f64 * art::WIN_TEX as f64;
    ((a + 1.0) * 0.5 * w, (1.0 - b) * 0.5 * h)
}

/// Where the point (`a`, `b`) of a program's panel is.
pub fn spot(p: &PanelObj, a: f64, b: f64) -> Spot {
    let (x, y) = picture_xy(p, a, b);
    let bar = art::TITLE_BAR as f64;
    if y < bar { Spot::Bar } else { Spot::Content(x, y - bar) }
}

/// A mouse button's Linux code, as programs know it.
pub fn button_code(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => 0x110,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        // The thumb buttons: back and forward in browsers.
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
        MouseButton::Other(code) => code as u32,
    }
}

/// A window of a program inside.
struct Win {
    title: String,
    app_id: String,
    /// The window it is a dialog of.
    parent: Option<u32>,
}

pub struct Apps {
    inside: Option<Inside>,
    /// Why programs cannot run inside.
    error: Option<String>,
    wins: HashMap<u32, Win>,
    /// Pictures waiting for a panel (no texture layer was free).
    waiting: HashMap<u32, Picture>,
    /// Windows told to have no room.
    crowded: HashSet<u32>,
    /// The window that has the keyboard, when the black hole's has it.
    focus: Option<u32>,
    window_focused: bool,
    /// The window and point the pointer was last put at.
    sent: Option<(u32, f64, f64)>,
    /// A window with buttons held down on it: it has the pointer until they
    /// are let go of, wherever it goes.
    held: Option<(u32, Vec<u32>)>,
    /// Keys held down (Linux codes), let go of if the keyboard goes away.
    keys: HashSet<u32>,
    /// The pointer shape the program under the pointer asks for (None:
    /// none at all).
    cursor: Option<CursorIcon>,
    /// Where the pointer is on a program's panel.
    under: Option<(u32, Spot)>,
    /// When quitting was asked for while programs were running.
    quit_asked: Option<Instant>,
}

impl Apps {
    /// Starts the compositor (on Linux; elsewhere programs cannot run inside
    /// and this only says why when asked to start one).
    pub fn start(fonts: Arc<Fonts>) -> Apps {
        let (inside, error) = match Inside::start(fonts) {
            Ok(i) => (Some(i), None),
            Err(e) => (None, Some(e)),
        };
        Apps {
            inside,
            error,
            wins: HashMap::new(),
            waiting: HashMap::new(),
            crowded: HashSet::new(),
            focus: None,
            window_focused: true,
            sent: None,
            held: None,
            keys: HashSet::new(),
            cursor: Some(CursorIcon::Default),
            under: None,
            quit_asked: None,
        }
    }

    /// The compositor's WAYLAND_DISPLAY: programs started with it open inside.
    pub fn socket(&self) -> Option<&str> {
        self.inside.as_ref().map(Inside::socket)
    }

    /// A program has the keyboard: keys go to it, not to the black hole.
    pub fn typing(&self) -> bool {
        self.focus.is_some()
    }

    fn send(&self, msg: ToInside) {
        if let Some(i) = &self.inside {
            i.send(msg);
        }
    }

    fn inside(&self) -> Result<&Inside, String> {
        self.inside.as_ref().ok_or_else(|| self.error.clone().unwrap_or_else(|| "programs cannot run inside".into()))
    }

    // ------------------------------------------------------------ starting

    /// Starts `cmd` (made with `Inside::command`) with its output out of
    /// sight, and lets it be reaped when it ends.
    fn spawn(mut cmd: Command) -> std::io::Result<()> {
        let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// A command for a program started with a key: in your home folder, as
    /// from the desktop.
    fn from_home(inside: &Inside, program: &str) -> Command {
        let mut cmd = inside.command(program);
        if let Some(home) = std::env::var_os("HOME") {
            cmd.current_dir(home);
        }
        cmd
    }

    /// Starts a command line inside, as the shell reads it (quotes and all).
    pub fn launch(&mut self, line: &str) -> Result<(), String> {
        if line.trim().is_empty() {
            return Err("no program given".into());
        }
        let mut cmd = self.inside()?.command("sh");
        cmd.arg("-c").arg(line);
        Self::spawn(cmd).map_err(|e| format!("could not start “{line}”: {e}"))
    }

    /// Starts a terminal inside: $TERMINAL, or the first of a few that run
    /// as a process of their own (others would open in the one already
    /// running, out on the desktop). Returns its name.
    pub fn launch_terminal(&mut self) -> Result<String, String> {
        let inside = self.inside()?;
        let mut tried = Vec::new();
        let wanted = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty());
        for line in wanted.iter().map(String::as_str).chain(["kitty", "foot", "alacritty"]) {
            let mut words = line.split_whitespace();
            let Some(program) = words.next() else { continue };
            let mut cmd = Self::from_home(inside, program);
            cmd.args(words);
            match Self::spawn(cmd) {
                Ok(()) => return Ok(program.to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => tried.push(program.to_string()),
                Err(e) => return Err(format!("could not start {program}: {e}")),
            }
        }
        Err(format!("no terminal found (tried {}): set TERMINAL to one", tried.join(", ")))
    }

    /// Starts Firefox inside, with your profile; or, if Firefox is open on
    /// the desktop (where a plain start would open its window), with a
    /// profile of the black hole's own. If one runs inside already, its
    /// window gets the keyboard instead. Returns what to tell.
    pub fn launch_firefox(&mut self) -> Result<String, String> {
        if let Some((&id, _)) = self.wins.iter().find(|(_, w)| w.app_id.contains("firefox") && w.parent.is_none()) {
            self.set_focus(Some(id));
            return Ok("Firefox is already inside: Ctrl+N in it opens another window".into());
        }
        let inside = self.inside()?;
        let outside = firefox_outside(inside.socket());
        let mut last = None;
        for program in ["firefox", "firefox-esr"] {
            let mut cmd = Self::from_home(inside, program);
            if outside {
                let profile = own_profile().ok_or("no place for a Firefox profile")?;
                cmd.arg("--no-remote").arg("--profile").arg(profile);
            }
            match Self::spawn(cmd) {
                Ok(()) => {
                    return Ok(if outside {
                        "Starting Firefox inside, with a profile of its own (yours is open on the desktop)".into()
                    } else {
                        "Starting Firefox inside".into()
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => last = Some(e),
                Err(e) => return Err(format!("could not start Firefox: {e}")),
            }
        }
        Err(format!("Firefox was not found ({})", last.map(|e| e.to_string()).unwrap_or_default()))
    }

    // ------------------------------------------------------------ windows

    /// Takes in what the programs have done: windows that opened, changed or
    /// closed, and new pictures, which go on their panels. Returns what to tell.
    pub fn poll(&mut self, scene: &mut Scene, renderer: &mut Renderer) -> Vec<String> {
        let mut notes = Vec::new();
        let Some(inside) = &self.inside else { return notes };
        let events = inside.events();
        let pictures = inside.take_pictures();
        for e in events {
            match e {
                FromInside::Opened { app, title, app_id, parent } => {
                    if crate::debug() {
                        eprintln!("[debug] inside: window {app} opened ({app_id}, dialog of {parent:?})");
                    }
                    self.wins.insert(app, Win { title, app_id, parent });
                    // A new window gets the keyboard, as on a desktop.
                    self.set_focus(Some(app));
                }
                FromInside::Retitled { app, title, app_id } => {
                    if let Some(w) = self.wins.get_mut(&app) {
                        w.title = title.clone();
                        w.app_id = app_id.clone();
                    }
                    for p in scene.panels.iter_mut().filter(|p| p.source == Source::App(app)) {
                        p.title = title_of(&title, &app_id);
                        p.label = app_id.clone();
                    }
                }
                FromInside::Closed { app } => {
                    if crate::debug() {
                        eprintln!("[debug] inside: window {app} closed");
                    }
                    let parent = self.wins.remove(&app).and_then(|w| w.parent);
                    self.waiting.remove(&app);
                    self.crowded.remove(&app);
                    scene.evaporate(Source::App(app));
                    if self.focus == Some(app) {
                        // A dialog gives the keyboard back to its window.
                        self.set_focus(parent.filter(|p| self.wins.contains_key(p)));
                    }
                    // Buttons held down on it are let go of (the compositor's
                    // pointer would stay held otherwise).
                    if let Some((_, buttons)) = self.held.take_if(|(a, _)| *a == app) {
                        for button in buttons {
                            self.send(ToInside::Button { button, pressed: false });
                        }
                    }
                    if self.sent.is_some_and(|(a, ..)| a == app) {
                        self.sent = None;
                    }
                }
                FromInside::Cursor(c) => self.cursor = c,
            }
        }
        // A window fallen into the hole cannot be typed in: the keyboard
        // comes back to the black hole.
        if let Some(app) = self.focus {
            let mut panels = scene.panels.iter().filter(|p| p.source == Source::App(app) && !p.leaving && !p.dead).peekable();
            let lost = panels.peek().is_some() && panels.all(|p| p.gone || matches!(p.motion, Motion::Falling { .. }));
            if lost {
                self.set_focus(None);
            }
        }
        for (app, picture) in pictures {
            if self.wins.contains_key(&app) {
                self.waiting.insert(app, picture);
            }
        }
        let ready: Vec<u32> = self.waiting.keys().copied().collect();
        for app in ready {
            let Some(picture) = self.waiting.remove(&app) else { continue };
            if let Err(picture) = self.show(app, picture, scene, renderer) {
                self.waiting.insert(app, picture);
                // Room is made by letting a captured panel go (it is gone
                // next frame); with none left to let go, there is none.
                if !make_room(scene) && self.crowded.insert(app) {
                    notes.push(format!(
                        "No room for “{}”: {} windows at most",
                        self.wins.get(&app).map(|w| title_of(&w.title, &w.app_id)).unwrap_or_default(),
                        render::WIN_LAYERS
                    ));
                }
            }
        }
        notes
    }

    /// Puts a window's picture on its panel, making the panel if it has
    /// none. Gives the picture back if there was no room for one yet.
    fn show(&self, app: u32, picture: Picture, scene: &mut Scene, renderer: &mut Renderer) -> Result<(), Picture> {
        let (uv_scale, half) = dims(&picture);
        if let Some(p) =
            scene.panels.iter_mut().find(|p| p.source == Source::App(app) && !p.leaving && !p.dead)
        {
            renderer.upload_live(p.layer, picture.width, picture.height, &picture.rgba);
            p.uv_scale = uv_scale;
            p.half = half;
            return Ok(());
        }
        let layer = match scene.free_layer(Kind::Window, render::WIN_LAYERS) {
            Some(l) if scene.panels.len() < scene::MAX_PANELS => l,
            _ => return Err(picture),
        };
        renderer.upload_live(layer, picture.width, picture.height, &picture.rgba);
        let win = self.wins.get(&app);
        let (title, app_id) = win.map(|w| (w.title.as_str(), w.app_id.as_str())).unwrap_or_default();
        let parent = win.and_then(|w| w.parent).and_then(|id| {
            scene.panels.iter().find(|p| p.source == Source::App(id) && !p.gone && !p.leaving)
        });
        let at = match parent {
            // A dialog: over its window, a little nearer.
            Some(p) => p.pos - scene.cam.basis(scene.aspect).fwd * 0.25,
            None => {
                let taken: Vec<DVec3> = scene.panels.iter().filter(|p| p.is_app() && !p.gone).map(|p| p.pos).collect();
                scene.app_spot(half, &taken)
            }
        };
        if crate::debug() {
            eprintln!("[debug] inside: window {app} shown, {}x{}", picture.width, picture.height);
        }
        scene.add_app_panel(
            PanelSpec {
                kind: Kind::Window,
                source: Source::App(app),
                layer,
                uv_scale,
                half,
                title: title_of(title, app_id),
                label: app_id.to_string(),
            },
            at,
        );
        Ok(())
    }

    /// Windows whose panels are out of sight: they need not draw often.
    fn hidden(&self, scene: &Scene) -> Vec<u32> {
        self.wins
            .keys()
            .copied()
            .filter(|&id| !scene.panels.iter().any(|p| p.source == Source::App(id) && !p.gone))
            .collect()
    }

    /// The app has drawn a frame: the programs may draw again.
    pub fn frame(&self, scene: &Scene) {
        if self.inside.is_some() && !self.wins.is_empty() {
            self.send(ToInside::Frame { hidden: self.hidden(scene) });
        }
    }

    // ------------------------------------------------------------ input

    /// Gives the keyboard to window `app`, or (None) back to the black hole.
    pub fn set_focus(&mut self, app: Option<u32>) {
        if self.focus != app {
            if crate::debug() {
                eprintln!("[debug] inside: keyboard to {}", app.map_or("the black hole".into(), |a| format!("window {a}")));
            }
            self.focus = app;
            if self.window_focused {
                self.send(ToInside::Focus(app));
            }
        }
    }

    /// The black hole's own window got or lost the keyboard.
    pub fn window_focus(&mut self, on: bool) {
        if on == self.window_focused {
            return;
        }
        self.window_focused = on;
        if on {
            self.send(ToInside::Focus(self.focus));
            return;
        }
        // Nothing stays held down in the programs.
        for code in self.keys.drain().collect::<Vec<_>>() {
            self.send(ToInside::Key { code, pressed: false });
        }
        if let Some((_, buttons)) = self.held.take() {
            for button in buttons {
                self.send(ToInside::Button { button, pressed: false });
            }
        }
        self.send(ToInside::Focus(None));
    }

    /// Puts the pointer where it is on a program's panel, if it is on one:
    /// `over` is the panel under it and the point there; `ray` the pointer's
    /// line of sight. While buttons are held down on a window, the pointer
    /// stays that window's, on or off its panel.
    pub fn track(&mut self, scene: &Scene, b: &Basis, esc: f64, ray: DVec3, over: Option<(usize, f64, f64)>) {
        if self.inside.is_none() {
            return;
        }
        if let Some((app, _)) = self.held {
            let panel = scene.panels.iter().find(|p| p.source == Source::App(app) && !p.gone && !p.dead);
            let at = panel.and_then(|p| {
                scene::cross(b.pos, ray, esc, &scene::geom(p, b)).map(|(a, bb)| {
                    let (x, y) = picture_xy(p, a, bb);
                    (x, y - art::TITLE_BAR as f64)
                })
            });
            if let Some((x, y)) = at {
                self.under = Some((app, Spot::Content(x, y)));
                self.pointer(app, x, y);
            }
            return;
        }
        self.under = over.and_then(|(i, a, bb)| {
            let p = scene.panels.get(i)?;
            match p.source {
                Source::App(app) if !p.leaving && self.wins.contains_key(&app) => Some((app, spot(p, a, bb))),
                _ => None,
            }
        });
        match self.under {
            Some((app, Spot::Content(x, y))) => self.pointer(app, x, y),
            _ => self.leave(),
        }
    }

    fn pointer(&mut self, app: u32, x: f64, y: f64) {
        let same = self.sent.is_some_and(|(a, sx, sy)| a == app && (sx - x).abs() < 0.01 && (sy - y).abs() < 0.01);
        if !same {
            self.sent = Some((app, x, y));
            self.send(ToInside::Pointer { app, x, y });
        }
    }

    fn leave(&mut self) {
        if self.sent.take().is_some() {
            self.send(ToInside::Leave);
        }
    }

    /// The window whose title bar the pointer is on.
    pub fn on_bar(&self) -> Option<u32> {
        match self.under {
            Some((app, Spot::Bar)) => Some(app),
            _ => None,
        }
    }

    /// The pointer is on a program's contents (or held down on them).
    pub fn on_content(&self) -> bool {
        matches!(self.under, Some((_, Spot::Content(..))))
    }

    /// The pointer shape to show: the program's, while the pointer is on its
    /// contents (None inside: no pointer at all). None: not on a program.
    pub fn pointer_shape(&self) -> Option<Option<CursorIcon>> {
        self.on_content().then_some(self.cursor)
    }

    /// A button pressed: if the pointer is on a program's contents, it goes
    /// to the program (which gets the keyboard too). False: not a program's.
    pub fn press(&mut self, button: u32) -> bool {
        let Some((app, Spot::Content(..))) = self.under else { return false };
        self.set_focus(Some(app));
        self.send(ToInside::Button { button, pressed: true });
        match &mut self.held {
            Some((a, buttons)) if *a == app => {
                if !buttons.contains(&button) {
                    buttons.push(button);
                }
            }
            _ => self.held = Some((app, vec![button])),
        }
        true
    }

    /// A button let go of: the program's if it was pressed on one.
    pub fn release(&mut self, button: u32) -> bool {
        let Some((_, buttons)) = &mut self.held else { return false };
        let Some(i) = buttons.iter().position(|&b| b == button) else { return false };
        buttons.remove(i);
        if buttons.is_empty() {
            self.held = None;
        }
        self.send(ToInside::Button { button, pressed: false });
        true
    }

    /// Scrolling, in pixels (positive: right and down) and, for a wheel, in
    /// 120ths of a notch: the program's if the pointer is on its contents.
    pub fn scroll(&mut self, dx: f64, dy: f64, steps: Option<(i32, i32)>) -> bool {
        if !self.on_content() {
            return false;
        }
        self.send(ToInside::Scroll { dx, dy, steps, finger: steps.is_none() });
        true
    }

    /// A key (Linux code). Every key goes to the compositor, which keeps the
    /// keyboard's state (modifiers, layout) as on the desktop; true if a
    /// program has the keyboard, so it is not the black hole's.
    pub fn key(&mut self, code: u32, pressed: bool, repeat: bool) -> bool {
        if self.inside.is_none() {
            return false;
        }
        // Programs repeat held keys themselves.
        if !repeat {
            if pressed {
                self.keys.insert(code);
                self.send(ToInside::Key { code, pressed });
            } else if self.keys.remove(&code) {
                self.send(ToInside::Key { code, pressed });
            }
        }
        self.typing()
    }

    // ------------------------------------------------------------ quitting

    /// Whether to quit now. Quitting closes the programs inside, so with
    /// windows open the first request only warns: a second within a few
    /// seconds quits.
    pub fn may_quit(&mut self) -> bool {
        if self.wins.is_empty() {
            return true;
        }
        if self.quit_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
            return true;
        }
        self.quit_asked = Some(Instant::now());
        false
    }

    /// How many windows are open inside.
    pub fn open(&self) -> usize {
        self.wins.len()
    }
}

/// What a program's panel is called.
fn title_of(title: &str, app_id: &str) -> String {
    match (title.trim(), app_id.trim()) {
        ("", "") => "A program".into(),
        ("", app) => app.into(),
        (t, _) => t.into(),
    }
}

/// Texture size and world size of a window's picture.
fn dims(p: &Picture) -> ([f32; 2], DVec2) {
    let t = art::WIN_TEX as f64;
    let world = 6.4 / t;
    (
        [(p.width as f64 / t) as f32, (p.height as f64 / t) as f32],
        DVec2::new(p.width as f64, p.height as f64) * world * 0.5,
    )
}

/// Lets go of a captured panel (one fallen in first, else the farthest), so
/// a program's window can have its texture layer. False if there is none.
fn make_room(scene: &mut Scene) -> bool {
    let cam = scene.cam.basis(scene.aspect).pos;
    let full = scene.panels.len() >= scene::MAX_PANELS;
    let victim = scene
        .panels
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.is_app() && !p.dead && (full || p.kind == Kind::Window))
        .max_by(|(_, a), (_, b)| {
            let key = |p: &PanelObj| (p.gone || p.leaving, p.pos.distance(cam));
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
        })
        .map(|(i, _)| i);
    if let Some(i) = victim {
        scene.panels[i].dead = true;
    }
    victim.is_some()
}

/// Whether Firefox runs outside the black hole (on a display other than
/// `socket`): there, a plain start would open a window of that Firefox.
fn firefox_outside(socket: &str) -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    let ours = format!("WAYLAND_DISPLAY={socket}");
    dir.flatten().any(|e| {
        let path = e.path();
        let Ok(comm) = std::fs::read_to_string(path.join("comm")) else { return false };
        if !matches!(comm.trim(), "firefox" | "firefox-esr" | "firefox-bin") {
            return false;
        }
        let env = std::fs::read(path.join("environ")).unwrap_or_default();
        !env.split(|&b| b == 0).any(|kv| kv == ours.as_bytes())
    })
}

/// The black hole's own Firefox profile, made if need be.
fn own_profile() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))?;
    let dir = base.join("blackhole").join("firefox");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::tests::test_spec;

    fn app_panel(w: u32, h: u32) -> Scene {
        let mut s = Scene::new();
        let picture = Picture { width: w, height: h, rgba: Vec::new() };
        let (uv_scale, half) = dims(&picture);
        let spec = PanelSpec { source: Source::App(7), uv_scale, half, ..test_spec(Kind::Window, 0) };
        s.add_app_panel(spec, DVec3::new(0.0, 0.0, 20.0));
        s
    }

    #[test]
    fn points_on_a_panel_are_pixels_of_its_window() {
        let s = app_panel(1000, 744);
        let p = &s.panels[0];
        // Top left corner: the title bar's.
        assert_eq!(spot(p, -1.0, 1.0), Spot::Bar);
        // The middle: the middle of the contents, below the bar.
        match spot(p, 0.0, 0.0) {
            Spot::Content(x, y) => {
                assert!((x - 500.0).abs() < 0.01);
                assert!((y - (372.0 - art::TITLE_BAR as f64)).abs() < 0.01);
            }
            s => panic!("{s:?}"),
        }
        // Bottom right corner: the contents' (1000 by 700).
        match spot(p, 1.0, -1.0) {
            Spot::Content(x, y) => assert!((x - 1000.0).abs() < 0.01 && (y - 700.0).abs() < 0.01),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn a_window_shows_at_its_own_size() {
        let s = app_panel(1024, 764);
        let p = &s.panels[0];
        // As captured windows: 6.4 units for 1024 pixels.
        assert!((p.half.x - 3.2).abs() < 1e-9);
        assert!((p.half.y * 2.0 / 6.4 * 1024.0 - 764.0).abs() < 1e-6);
    }

    #[test]
    fn buttons_have_their_linux_codes() {
        assert_eq!(button_code(MouseButton::Left), 0x110);
        assert_eq!(button_code(MouseButton::Right), 0x111);
        assert_eq!(button_code(MouseButton::Back), 0x113);
        assert_eq!(button_code(MouseButton::Forward), 0x114);
    }

    #[test]
    fn programs_windows_in_use_stay_put_and_lost_ones_come_back_in_front() {
        let mut s = app_panel(1024, 764);
        // A second one, lost in the hole.
        let picture = Picture { width: 800, height: 600, rgba: Vec::new() };
        let (uv_scale, half) = dims(&picture);
        let spec = PanelSpec { source: Source::App(8), layer: 1, uv_scale, half, ..test_spec(Kind::Window, 1) };
        s.add_app_panel(spec, DVec3::new(5.0, 0.0, 0.0));
        s.panels[1].gone = true;
        s.update(0.1);
        let kept = s.panels[0].pos;
        s.arrange();
        for _ in 0..600 {
            s.update(1.0 / 60.0);
        }
        assert!(s.panels[0].pos.distance(kept) < 1e-6, "the one in use stays");
        let back = &s.panels[1];
        assert!(!back.gone && back.in_use(), "the lost one is back, parked: {:?}", back.motion);
        let b = s.cam.basis(s.aspect);
        let ahead = (back.pos - b.pos).dot(b.fwd);
        assert!((ahead - s.near).abs() < 0.3, "at reading distance: {ahead:.2}");
        assert!((back.pos - b.pos).dot(b.right) < 0.0, "to the left of the hole");
        // A new one cascades rather than lands on the other.
        let taken = [back.pos];
        let next = s.app_spot(back.half, &taken);
        assert!(next.distance(back.pos) > 0.3);
    }

    /// What the test compositor has seen of the app.
    #[derive(Default)]
    struct Seen {
        app: Option<u32>,
        picture: Option<Picture>,
        log: Vec<String>,
        closed: bool,
    }

    /// The real app, running as a program inside a test compositor: nothing
    /// shows on the desktop, and it draws with the CPU there (the test
    /// compositor shares no GPU buffers). Its home, its runtime folder and
    /// its session bus are of its own, so what it starts in turn cannot
    /// reach the desktop's programs (Firefox's) or your files. Needs the
    /// release build.
    struct Nested {
        host: Inside,
        app: std::process::Child,
        lines: std::sync::mpsc::Receiver<String>,
        dir: std::path::PathBuf,
        out: std::path::PathBuf,
        seen: Seen,
    }

    impl Nested {
        fn start(args: &[&str]) -> Nested {
            use std::io::BufRead;
            use std::os::unix::fs::PermissionsExt;
            // The test compositor keeps the first keyboard layout, whatever
            // the desktop's is now.
            unsafe { std::env::remove_var("NIRI_SOCKET") };
            let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let dir = std::env::temp_dir().join(format!("blackhole-nested-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["run", "home", "share", "cache", "config"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
            let host = Inside::start(Arc::new(Fonts::load())).unwrap();
            let socket = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join(host.socket());
            let exe = concat!(env!("CARGO_MANIFEST_DIR"), "/target/release/blackhole");
            let mut app = Command::new(exe)
                .args(args)
                .env("WAYLAND_DISPLAY", &socket)
                .env("XDG_RUNTIME_DIR", dir.join("run"))
                .env("HOME", dir.join("home"))
                .env("XDG_DATA_HOME", dir.join("share"))
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .env("XDG_CONFIG_HOME", dir.join("config"))
                .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("no-bus").display()))
                .env("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/lvp_icd.json")
                .env("BLACKHOLE_DEBUG", "1")
                .env("PS1", "$ ")
                .env("ENV", "/dev/null")
                .env_remove("DISPLAY")
                .env_remove("NIRI_SOCKET")
                .env_remove("TERMINAL")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let (tx, lines) = std::sync::mpsc::channel::<String>();
            let stderr = app.stderr.take().unwrap();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
            });
            let mut n = Nested { host, app, lines, dir, out, seen: Seen::default() };
            assert!(n.pump(60.0, |s| s.app.is_some() && s.picture.is_some()), "the app's window: {:#?}", n.seen.log);
            let bh = n.seen.app.unwrap();
            n.host.send(ToInside::Focus(Some(bh)));
            n
        }

        /// Lets time pass (with frames, as a compositor gives) until `done`.
        fn pump(&mut self, secs: f64, done: impl Fn(&Seen) -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs_f64(secs);
            while Instant::now() < end {
                self.host.send(ToInside::Frame { hidden: Vec::new() });
                for e in self.host.events() {
                    match e {
                        FromInside::Opened { app, app_id, .. } if app_id == "blackhole" => self.seen.app = Some(app),
                        FromInside::Closed { app } if Some(app) == self.seen.app => self.seen.closed = true,
                        _ => {}
                    }
                }
                for (a, p) in self.host.take_pictures() {
                    if Some(a) == self.seen.app {
                        self.seen.picture = Some(p);
                    }
                }
                self.seen.log.extend(self.lines.try_iter());
                if done(&self.seen) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            false
        }

        /// Waits for a debug line containing `what` that came after line `from`.
        fn wait_said(&mut self, from: usize, what: &str, secs: f64) -> bool {
            self.pump(secs, |s| s.log.get(from..).is_some_and(|l| l.iter().any(|l| l.contains(what))))
        }

        fn click_with(&mut self, button: u32, x: f64, y: f64) {
            let bh = self.seen.app.unwrap();
            self.host.send(ToInside::Pointer { app: bh, x, y });
            self.pump(0.4, |_| false);
            self.host.send(ToInside::Button { button, pressed: true });
            self.host.send(ToInside::Button { button, pressed: false });
        }

        fn click(&mut self, x: f64, y: f64) {
            self.click_with(0x110, x, y);
        }

        fn key(&self, code: u32) {
            self.host.send(ToInside::Key { code, pressed: true });
            self.host.send(ToInside::Key { code, pressed: false });
        }

        fn chord(&self, held: u32, code: u32) {
            self.host.send(ToInside::Key { code: held, pressed: true });
            self.key(code);
            self.host.send(ToInside::Key { code: held, pressed: false });
        }

        fn shot(&self, name: &str) -> Option<&Picture> {
            let p = self.seen.picture.as_ref()?;
            crate::inside::tests::save(p, &self.out.join(name));
            Some(p)
        }

        /// Quits with q (twice: programs are running inside); its exit status.
        fn quit(mut self) -> std::process::ExitStatus {
            self.click(1000.0, 20.0);
            self.pump(1.5, |_| false);
            self.key(16);
            self.pump(2.0, |_| false);
            self.shot("nested-quit-warning.png");
            assert!(!self.seen.closed, "one q does not quit");
            self.key(16);
            let closed = self.pump(30.0, |s| s.closed);
            let status = self.app.wait().unwrap();
            assert!(closed, "the app's window closed");
            // The programs it ran lose their display and end; they may
            // still write to their folders on the way out.
            let ours = self.dir.to_string_lossy().into_owned();
            let running = || {
                std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
                    let env = std::fs::read(e.path().join("environ")).unwrap_or_default();
                    env.windows(ours.len()).any(|w| w == ours.as_bytes())
                })
            };
            let end = Instant::now() + Duration::from_secs(20);
            while running() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(200));
            }
            assert!(!running(), "the programs inside ended with the app");
            let _ = std::fs::remove_dir_all(&self.dir);
            status
        }
    }

    /// A click beside the terminal's panel gives the keyboard to the black
    /// hole (H shows its help); a click on the panel gives it to the
    /// terminal, and typing reaches it; q twice quits:
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 the_app_runs_programs
    #[test]
    #[ignore]
    fn the_app_runs_programs() {
        let t0 = Instant::now();
        let mut n = Nested::start(&["--demo", "--run", "foot sh"]);
        assert!(n.wait_said(0, "inside: window 1 shown", 60.0), "the terminal's panel: {:#?}", n.seen.log);
        println!("terminal shown in the app after {:.1}s", t0.elapsed().as_secs_f64());
        n.pump(5.0, |_| false);
        n.shot("nested-1-opened.png");

        // Beside the panel: the keyboard goes back to the black hole, and H
        // is its help.
        let from = n.seen.log.len();
        n.click(1000.0, 20.0);
        assert!(n.wait_said(from, "keyboard to the black hole", 10.0), "{:#?}", n.seen.log);
        n.key(35);
        n.pump(4.0, |_| false);
        n.shot("nested-2-help.png");
        n.key(1);
        n.pump(3.0, |_| false);

        // On the panel: the terminal gets the keyboard, and what is typed.
        let from = n.seen.log.len();
        n.click(380.0, 420.0);
        assert!(n.wait_said(from, "keyboard to window 1", 10.0), "{:#?}", &n.seen.log[from..]);
        crate::inside::tests::type_text(&n.host, "echo hello from the inside\n");
        n.pump(6.0, |_| false);
        n.shot("nested-3-typed.png");
        assert!(n.quit().success());
    }

    /// W starts Firefox inside the app (with a home of the test's own: not
    /// your profile, and not your running Firefox). A right-click opens its
    /// menu on the panel; a click beside closes the menu; W again gives the
    /// keyboard to the Firefox already there:
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 firefox_starts_inside_the_app
    #[test]
    #[ignore]
    fn firefox_starts_inside_the_app() {
        let mut n = Nested::start(&["--demo"]);
        let from = n.seen.log.len();
        n.key(17);
        assert!(n.wait_said(from, "inside: window 1 shown", 90.0), "Firefox's panel: {:#?}", &n.seen.log[from..]);
        let opened: Vec<&String> = n.seen.log[from..].iter().filter(|l| l.contains("inside:")).collect();
        println!("{opened:#?}");
        n.pump(8.0, |_| false);
        n.shot("nested-ff-1-opened.png");

        // An address, typed into it.
        n.chord(29, 38);
        n.pump(1.0, |_| false);
        crate::inside::tests::type_text(&n.host, "about:robots\n");
        n.pump(8.0, |_| false);
        let robots = n.shot("nested-ff-2-robots.png").map(|p| p.rgba.clone()).unwrap();

        // A right-click on the page: its menu, on the panel.
        n.click_with(0x111, 420.0, 470.0);
        n.pump(5.0, |_| false);
        let menu = n.shot("nested-ff-3-menu.png").map(|p| p.rgba.clone()).unwrap();
        // A click beside the panel: the keyboard goes to the black hole, and
        // the menu closes.
        let from = n.seen.log.len();
        n.click(1000.0, 20.0);
        assert!(n.wait_said(from, "keyboard to the black hole", 10.0));
        n.pump(5.0, |_| false);
        let after = n.shot("nested-ff-4-menu-closed.png").map(|p| p.rgba.clone()).unwrap();
        let differ = |a: &[u8], b: &[u8]| a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x.iter().zip(*y).any(|(p, q)| p.abs_diff(*q) > 60)).count();
        println!("menu: {} pixels changed; closed again: {} still differ", differ(&robots, &menu), differ(&robots, &after));

        // W again: the Firefox already inside gets the keyboard.
        let from = n.seen.log.len();
        n.key(17);
        assert!(n.wait_said(from, "keyboard to window 1", 10.0), "{:#?}", &n.seen.log[from..]);
        assert!(!n.seen.log[from..].iter().any(|l| l.contains("inside: window 2")), "no second Firefox");
        assert!(n.quit().success());
    }
}
