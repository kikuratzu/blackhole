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

/// Left Alt, as the program with the keyboard has been told of it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Alt {
    Up,
    /// Down, not told yet.
    Held,
    /// Down, and told.
    Told,
    /// Down for one of the black hole's keys: not told, unless Shift comes
    /// with it (Alt+Shift may switch the keyboard layout).
    Taken,
}

/// Left Alt's Linux code.
const KEY_LEFTALT: u32 = 56;

/// Switching the tab of a Firefox window inside, by keyboard as you could,
/// without selecting (and so loading) the tabs between: Alt+1..8 for the
/// first eight tabs, Alt+9 for the last. Others through the tab strip, which
/// is reached from the address bar with Shift+Tab (how many times depends on
/// the toolbars, so counts are tried until a tab gets selected); there
/// Ctrl+arrows move the keyboard focus along without selecting, and an arrow
/// then selects the tab. The address bar is reached with Alt+D, then F6 to
/// the page and F6 back: so that its list of sites is closed, as Shift+Tab
/// would go into it. No key that could open, close or change anything is
/// pressed (no Enter, no Space, no letters but D with Alt).
struct TabSwitch {
    app: u32,
    /// The tab: its place among the tab strip's tabs and group labels, its
    /// Alt+digit if it has one, and the titles of it and of the tabs beside
    /// it (see TabPlace).
    item: usize,
    digit: Option<u32>,
    want: String,
    beside: (Option<String>, Option<String>),
    /// Shift+Tab counts left to try (the next last), and how the last try
    /// went: Alt and a digit, or a count.
    tries: Vec<u32>,
    by: By,
    /// The way to the address bar (Alt+D, F6, F6) so far: how many of those
    /// keys went, and when the last did (each waits for Firefox).
    going: Option<(usize, Instant)>,
    /// When a try's keys went.
    sent: Option<Instant>,
    /// The window's title before: a selected tab changes it.
    before: String,
    /// The titles it has had since a try's keys went: one only, if no tab
    /// was selected on the way.
    titles: usize,
    /// One step was taken to the tab beside, as Firefox's tabs had changed
    /// since it saved them.
    stepped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum By {
    Nothing,
    Digit(u32),
    Strip(u32),
}

/// Linux key codes the tab switch types.
mod keys {
    pub const CTRL: u32 = 29;
    pub const SHIFT: u32 = 42;
    pub const ALT: u32 = 56;
    pub const TAB: u32 = 15;
    pub const D: u32 = 32;
    pub const F6: u32 = 64;
    pub const HOME: u32 = 102;
    pub const LEFT: u32 = 105;
    pub const RIGHT: u32 = 106;
    /// 1..9 on the top row.
    pub fn digit(d: u32) -> u32 {
        1 + d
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
    /// Windows by when they last had the keyboard, the latest first.
    recent: Vec<u32>,
    /// Left Alt, which is held back from the program with the keyboard
    /// until it is known not to start one of the black hole's own keys
    /// (Alt+Tab, Alt+Space): a lone Alt would show Firefox's menu bar.
    alt: Alt,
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
    /// What programs being moved inside tell, from their own threads.
    notes: (std::sync::mpsc::Sender<String>, std::sync::mpsc::Receiver<String>),
    /// A tab switch under way, and the Shift+Tab count that reached the tab
    /// strip last time.
    tab_switch: Option<TabSwitch>,
    strip_back: Option<u32>,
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
            recent: Vec::new(),
            alt: Alt::Up,
            window_focused: true,
            sent: None,
            held: None,
            keys: HashSet::new(),
            cursor: Some(CursorIcon::Default),
            under: None,
            quit_asked: None,
            notes: std::sync::mpsc::channel(),
            tab_switch: None,
            strip_back: None,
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

    /// A window inside (not a dialog) whose program's app id `is`.
    pub fn window_of(&self, is: impl Fn(&str) -> bool) -> Option<u32> {
        let mut ids: Vec<u32> = self.wins.iter().filter(|(_, w)| w.parent.is_none() && is(&w.app_id)).map(|(&a, _)| a).collect();
        ids.sort_by_key(|a| self.recent.iter().position(|r| r == a).unwrap_or(usize::MAX));
        ids.first().copied()
    }

    /// The title of window `app` inside.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn title_of(&self, app: u32) -> Option<&str> {
        self.wins.get(&app).map(|w| w.title.as_str())
    }

    /// The windows inside (not dialogs) whose program's app id `is`, with
    /// their titles.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn windows_where(&self, is: impl Fn(&str) -> bool) -> Vec<(u32, String)> {
        let mut v: Vec<(u32, String)> =
            self.wins.iter().filter(|(_, w)| w.parent.is_none() && is(&w.app_id)).map(|(&a, w)| (a, w.title.clone())).collect();
        v.sort();
        v
    }

    /// Has Firefox's window `app` inside switch to a tab (see TabSwitch):
    /// the one at `item` of its tab strip, `tab` of `tabs` tabs shown there,
    /// titled `want`, with `beside` it. It goes on in `poll`. The window
    /// should have the keyboard.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn switch_tab(&mut self, app: u32, item: usize, tab: usize, tabs: usize, want: String, beside: (Option<String>, Option<String>)) {
        let before = self.title_of(app).unwrap_or_default().to_string();
        let digit = if tab < 8 {
            Some(tab as u32 + 1)
        } else if tab + 1 == tabs {
            Some(9)
        } else {
            None
        };
        // The count that worked before (else that of Firefox's own
        // toolbars) first, then those nearest it, more buttons before fewer.
        // Past 6 is past the tab strip, into the page.
        let first = self.strip_back.unwrap_or(4);
        let mut tries = vec![first];
        for d in 1..6 {
            for n in [first + d, first.wrapping_sub(d)] {
                if (1..=6).contains(&n) && !tries.contains(&n) {
                    tries.push(n);
                }
            }
        }
        tries.reverse();
        self.tab_switch = Some(TabSwitch {
            app,
            item,
            digit,
            want,
            beside,
            tries,
            by: By::Nothing,
            going: None,
            sent: None,
            before,
            titles: 0,
            stepped: false,
        });
    }

    /// The tab switch's next step: a try's keys, or a look at whether the
    /// last try selected a tab. What to tell if it could not.
    fn step_tab_switch(&mut self) -> Option<String> {
        let sw = self.tab_switch.as_mut()?;
        // Given up if the window went, or the keyboard went elsewhere.
        let title = match self.wins.get(&sw.app) {
            Some(w) if self.focus == Some(sw.app) => w.title.clone(),
            _ => {
                self.tab_switch = None;
                return None;
            }
        };
        let Some(inside) = &self.inside else {
            self.tab_switch = None;
            return None;
        };
        let tap = |code: u32| {
            inside.send(ToInside::Key { code, pressed: true });
            inside.send(ToInside::Key { code, pressed: false });
        };
        let with = |held: u32, code: u32| {
            inside.send(ToInside::Key { code: held, pressed: true });
            tap(code);
            inside.send(ToInside::Key { code: held, pressed: false });
        };
        // On the way to the address bar: Alt+D (its list of sites opens
        // with it), F6 to the page (which closes the list), F6 back.
        if let Some((done, at)) = sw.going {
            let wait = [400, 300, 300][(done - 1).min(2)];
            if at.elapsed() < Duration::from_millis(wait) {
                return None;
            }
            if done < 3 {
                tap(keys::F6);
                sw.going = Some((done + 1, Instant::now()));
                return None;
            }
            // There: back to the tab strip, to its first item, along to the
            // one before the tab (after it, for the first), and select it.
            sw.going = None;
            let By::Strip(n) = sw.by else { return None };
            for _ in 0..n {
                with(keys::SHIFT, keys::TAB);
            }
            with(keys::CTRL, keys::HOME);
            if sw.item == 0 {
                with(keys::CTRL, keys::RIGHT);
                tap(keys::LEFT);
            } else {
                for _ in 1..sw.item {
                    with(keys::CTRL, keys::RIGHT);
                }
                tap(keys::RIGHT);
            }
            sw.sent = Some(Instant::now());
            sw.titles = 0;
            return None;
        }
        if let Some(sent) = sw.sent {
            if title != sw.before {
                if crate::debug() {
                    let to = if !sw.want.is_empty() && title.starts_with(&sw.want) { "the tab wanted" } else { "another tab" };
                    let by = match sw.by {
                        By::Digit(d) => format!("Alt+{d}"),
                        By::Strip(n) => format!("{n} Shift+Tabs"),
                        By::Nothing => String::new(),
                    };
                    let along = if sw.stepped { ", one step along" } else { "" };
                    eprintln!("[debug] tab switched with {by}{along}: to {to}, {} titles on the way", sw.titles.saturating_sub(1));
                }
                if let By::Strip(n) = sw.by {
                    self.strip_back = Some(n);
                }
                // Firefox's tabs changed since it saved them: the tab may be
                // the one beside.
                let near = |t: &Option<String>| t.as_ref().is_some_and(|t| !t.is_empty() && title.starts_with(t.as_str()));
                if !sw.stepped && !sw.want.is_empty() && !title.starts_with(&sw.want) {
                    let left = near(&sw.beside.1);
                    let right = !left && near(&sw.beside.0);
                    let step = match sw.by {
                        // (The tab strip still has the keyboard.)
                        By::Strip(_) if left => Some((None, keys::LEFT)),
                        By::Strip(_) if right => Some((None, keys::RIGHT)),
                        By::Digit(d) if left && (2..9).contains(&d) => Some((Some(keys::ALT), keys::digit(d - 1))),
                        By::Digit(d) if right && d < 8 => Some((Some(keys::ALT), keys::digit(d + 1))),
                        _ => None,
                    };
                    if let Some((held, code)) = step {
                        match held {
                            Some(h) => with(h, code),
                            None => tap(code),
                        }
                        sw.stepped = true;
                        sw.before = title;
                        sw.titles = 0;
                        sw.sent = Some(Instant::now());
                        return None;
                    }
                }
                self.tab_switch = None;
                return None;
            }
            if sent.elapsed() < Duration::from_millis(700) {
                return None;
            }
            // Nothing changed: after a step, or after Alt and a digit (which
            // select the tab wherever the keyboard is in Firefox), the tab is
            // the one shown.
            if sw.stepped || matches!(sw.by, By::Digit(_)) {
                self.tab_switch = None;
                return None;
            }
        }
        if let Some(d) = sw.digit.take() {
            with(keys::ALT, keys::digit(d));
            sw.by = By::Digit(d);
            sw.sent = Some(Instant::now());
            sw.titles = 0;
            return None;
        }
        let Some(n) = sw.tries.pop() else {
            self.tab_switch = None;
            return Some("Could not switch Firefox's tab: its tab strip was not reached from the keyboard".into());
        };
        if crate::debug() {
            eprintln!("[debug] tab switch: the address bar, then {n} Shift+Tabs");
        }
        with(keys::ALT, keys::D);
        sw.by = By::Strip(n);
        sw.going = Some((1, Instant::now()));
        sw.sent = None;
        None
    }

    /// Starts a program inside from its words (no shell).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn launch_words(&mut self, words: &[String]) -> Result<(), String> {
        let Some((program, args)) = words.split_first() else { return Err("no program given".into()) };
        let mut cmd = Self::from_home(self.inside()?, program);
        cmd.args(args);
        Self::spawn(cmd).map_err(|e| format!("could not start {program}: {e}"))
    }

    /// Moves a program open on the desktop inside (see desktop::move_inside),
    /// in the background: what happens is told through `poll`.
    #[cfg(target_os = "linux")]
    pub fn move_inside(&mut self, what: crate::desktop::OnDesktop) -> Result<String, String> {
        let (program, args) = what.start_line();
        let mut cmd = Self::from_home(self.inside()?, &program);
        cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
        let tx = self.notes.0.clone();
        let name = what.name().to_string();
        std::thread::Builder::new()
            .name("move inside".into())
            .spawn(move || crate::desktop::move_inside(what, cmd, |note| drop(tx.send(note))))
            .map_err(|e| e.to_string())?;
        Ok(format!("Closing {name} on your desktop, to open it here…"))
    }

    /// Starts a program that runs in a terminal (as its .desktop file says)
    /// in a terminal inside.
    pub fn launch_in_terminal(&mut self, line: &str, name: &str) -> Result<String, String> {
        let term = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty());
        let term = term.or_else(|| ["kitty", "foot", "alacritty"].iter().find(|t| on_path(t)).map(|t| t.to_string()));
        let Some(term) = term else { return Err(format!("{name} runs in a terminal, and none was found")) };
        // kitty and foot take the command as it is; alacritty after -e.
        let e = if term.ends_with("alacritty") { " -e" } else { "" };
        self.launch(&format!("{term}{e} sh -c {}", shell_quote(line)))?;
        Ok(format!("Starting {name} inside, in a terminal"))
    }

    /// Starts terminal `line` (from a .desktop file) inside: kitty with the
    /// desktop's terminals' folders, like T.
    pub fn launch_terminal_named(&mut self, line: &str) -> Result<String, String> {
        self.terminal_from(Some(line))
    }

    /// Starts a terminal inside: $TERMINAL, or the first of a few that run
    /// as a process of their own (others would open in the one already
    /// running, out on the desktop). Kitty opens a tab in the folder of each
    /// kitty terminal open on the desktop (which keeps running there).
    /// Returns what to tell.
    pub fn launch_terminal(&mut self) -> Result<String, String> {
        self.terminal_from(None)
    }

    /// Starts terminal `first`, or $TERMINAL, or the first of a few found.
    fn terminal_from(&mut self, first: Option<&str>) -> Result<String, String> {
        let inside = self.inside()?;
        let mut tried = Vec::new();
        let wanted = first.map(str::to_string).or_else(|| std::env::var("TERMINAL").ok()).filter(|t| !t.trim().is_empty());
        for line in wanted.iter().map(String::as_str).chain(["kitty", "foot", "alacritty"]) {
            let mut words = line.split_whitespace();
            let Some(program) = words.next() else { continue };
            let mut cmd = Self::from_home(inside, program);
            cmd.args(words);
            // kitty: a tab in the folder of each of the desktop's.
            #[cfg(target_os = "linux")]
            let tabs = match std::path::Path::new(program).file_name().is_some_and(|n| n == "kitty") {
                true => {
                    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
                    crate::desktop::write_kitty_session(&dir).map_or(0, |(session, n)| {
                        cmd.arg("--session").arg(session);
                        n
                    })
                }
                false => 0,
            };
            #[cfg(not(target_os = "linux"))]
            let tabs = 0;
            match Self::spawn(cmd) {
                Ok(()) => {
                    return Ok(match tabs {
                        0 => format!("Starting {program} inside: what you start from it opens here too"),
                        1 => format!("Starting {program} inside, in your terminal's folder"),
                        n => format!("Starting {program} inside, with a tab in each of your {n} terminals' folders"),
                    });
                }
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
        let mut notes: Vec<String> = self.notes.1.try_iter().collect();
        notes.extend(self.step_tab_switch());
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
                    if let Some(sw) = self.tab_switch.as_mut().filter(|s| s.app == app && s.sent.is_some()) {
                        sw.titles += 1;
                    }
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
                    self.recent.retain(|&a| a != app);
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

    /// The window with the keyboard (None: the black hole has it).
    pub fn focused(&self) -> Option<u32> {
        self.focus
    }

    /// The programs' windows (not their dialogs) that have panels, the one
    /// that had the keyboard last first.
    pub fn windows_by_recency(&self, scene: &Scene) -> Vec<u32> {
        let mut ids: Vec<u32> = self.recent.clone();
        let mut rest: Vec<u32> = self.wins.keys().copied().filter(|a| !ids.contains(a)).collect();
        rest.sort();
        ids.extend(rest);
        ids.retain(|a| {
            self.wins.get(a).is_some_and(|w| w.parent.is_none())
                && scene.panels.iter().any(|p| p.source == Source::App(*a) && !p.leaving && !p.dead)
        });
        ids
    }

    /// Gives the keyboard to window `app`, or (None) back to the black hole.
    pub fn set_focus(&mut self, app: Option<u32>) {
        if let Some(a) = app {
            self.recent.retain(|&r| r != a);
            self.recent.insert(0, a);
        }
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
        self.tell_alt();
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
        if repeat {
            return self.typing();
        }
        if code == KEY_LEFTALT {
            match (pressed, self.alt) {
                (true, _) => self.alt = Alt::Held,
                // A lone Alt: told now, down and up.
                (false, Alt::Held) => {
                    self.send(ToInside::Key { code, pressed: true });
                    self.send(ToInside::Key { code, pressed: false });
                }
                (false, Alt::Told) => self.send(ToInside::Key { code, pressed: false }),
                (false, Alt::Up | Alt::Taken) => {}
            }
            if !pressed {
                self.alt = Alt::Up;
            }
            return self.typing();
        }
        if pressed {
            self.tell_alt();
            self.keys.insert(code);
            self.send(ToInside::Key { code, pressed });
        } else if self.keys.remove(&code) {
            self.send(ToInside::Key { code, pressed });
        }
        self.typing()
    }

    /// Tells the program of a held-back Alt (another key or a button came
    /// with it: Alt+F, Alt+click; or Shift during Alt+Tab, which may switch
    /// the keyboard layout, as it does on the desktop).
    fn tell_alt(&mut self) {
        if matches!(self.alt, Alt::Held | Alt::Taken) {
            self.send(ToInside::Key { code: KEY_LEFTALT, pressed: true });
            self.alt = Alt::Told;
        }
    }

    /// Alt is held for one of the black hole's keys: the program is not told.
    pub fn alt_taken(&mut self) {
        if self.alt == Alt::Held {
            self.alt = Alt::Taken;
        }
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

/// Whether `program` is found on PATH.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
}

/// A string quoted for sh.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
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

/// The black hole's own folder for what it keeps, made if need be.
pub fn data_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))?;
    let dir = base.join("blackhole");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// The black hole's own Firefox profile, made if need be.
fn own_profile() -> Option<std::path::PathBuf> {
    let dir = data_dir()?.join("firefox");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(all(test, target_os = "linux"))]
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
        /// The test desktop's other windows, and their app ids.
        others: std::collections::BTreeMap<u32, String>,
        /// Their latest pictures.
        pictures: HashMap<u32, Picture>,
    }

    /// The real app, running as a program inside a test compositor: nothing
    /// shows on the desktop, and it draws with the CPU there (lavapipe: the
    /// same on any machine, and the GPU is left alone). Its home, its runtime folder and
    /// its session bus are of its own, so what it starts in turn cannot
    /// reach the desktop's programs (Firefox's) or your files. Needs the
    /// release build.
    struct Nested {
        host: Inside,
        app: std::process::Child,
        lines: std::sync::mpsc::Receiver<String>,
        dir: std::path::PathBuf,
        out: std::path::PathBuf,
        /// The test compositor's: the app's desktop.
        socket: std::path::PathBuf,
        seen: Seen,
    }

    impl Nested {
        fn start(args: &[&str]) -> Nested {
            Self::start_env(args, &[])
        }

        /// Starts the app with `env` set besides.
        fn start_env(args: &[&str], env: &[(&str, std::ffi::OsString)]) -> Nested {
            Self::start_with(args, env, |_| {})
        }

        /// Starts the app with `env` set besides, after `prepare` has had
        /// the test's folder (its home is in home/).
        fn start_with(args: &[&str], env: &[(&str, std::ffi::OsString)], prepare: impl FnOnce(&std::path::Path)) -> Nested {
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
            prepare(&dir);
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
                .env("SHELL", "/bin/sh")
                .env_remove("DISPLAY")
                .env_remove("NIRI_SOCKET")
                .env_remove("TERMINAL")
                .envs(env.iter().map(|(k, v)| (k, v)))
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
            let mut n = Nested { host, app, lines, dir, out, socket, seen: Seen::default() };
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
                        FromInside::Opened { app, app_id, .. } => drop(self.seen.others.insert(app, app_id)),
                        FromInside::Closed { app } => drop(self.seen.others.remove(&app)),
                        _ => {}
                    }
                }
                for (a, p) in self.host.take_pictures() {
                    if Some(a) == self.seen.app {
                        self.seen.picture = Some(p);
                    } else {
                        self.seen.pictures.insert(a, p);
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

        /// Saves the latest picture of window `app` of the test's desktop.
        fn shot_of(&mut self, app: u32, name: &str) {
            self.pump(1.0, |_| false);
            if let Some(p) = self.seen.pictures.get(&app) {
                crate::inside::tests::save(p, &self.out.join(name));
            }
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

    impl Drop for Nested {
        /// After a failed test too: the app ends (and the programs it ran,
        /// as they lose their display), and its folder goes.
        fn drop(&mut self) {
            let pid = self.app.id();
            let _ = self.app.kill();
            let _ = self.app.wait();
            crate::x11::release_left_by(pid);
            let _ = std::fs::remove_dir_all(&self.dir);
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

    /// Alt+Tab gives the keyboard to the window inside that had it before;
    /// the search bar (Alt+Space anywhere, / when the black hole has the
    /// keyboard) finds a window by its title, and Enter goes to it:
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 search_and_alt_tab
    #[test]
    #[ignore]
    fn search_and_alt_tab() {
        let run = |name: &str| format!("cd ~ && mkdir -p {name} && exec foot --title {name} -D {name} sh");
        let mut n = Nested::start(&["--demo", "--run", &run("alpha"), "--run", &run("beta")]);
        assert!(n.wait_said(0, "inside: window 2 shown", 90.0), "the terminals: {:#?}", n.seen.log);
        assert!(n.wait_said(0, "inside: window 1 shown", 10.0), "the terminals: {:#?}", n.seen.log);
        n.pump(3.0, |_| false);
        let home = n.dir.join("home");
        // Which terminal has the keyboard: what is typed lands in its folder.
        let typed_in = |n: &mut Nested, mark: &str| -> &'static str {
            crate::inside::tests::type_text(&n.host, &format!("touch {mark}\n"));
            let found = |name: &str| home.join(name).join(mark).exists();
            n.pump(10.0, |_| found("alpha") || found("beta"));
            if found("alpha") { "alpha" } else if found("beta") { "beta" } else { "neither" }
        };
        let first = typed_in(&mut n, "m1");
        let second = if first == "alpha" { "beta" } else { "alpha" };
        // Alt+Tab goes back to the other, and again to the first.
        for (k, want) in [second, first].into_iter().enumerate() {
            n.chord(56, 15);
            n.pump(1.5, |_| false);
            assert_eq!(typed_in(&mut n, &format!("t{k}")), want, "Alt+Tab {k}: {:#?}", n.seen.log.iter().rev().take(20).collect::<Vec<_>>());
        }
        // Held: the list shows; letting go of Alt switches.
        n.host.send(ToInside::Key { code: 56, pressed: true });
        n.key(15);
        n.pump(2.0, |_| false);
        n.shot("nested-switch-1-list.png");
        n.host.send(ToInside::Key { code: 56, pressed: false });
        n.pump(2.0, |_| false);
        n.shot("nested-switch-1b-raised.png");
        assert_eq!(typed_in(&mut n, "held"), second, "held Alt+Tab");

        // Alt+Space while a terminal has the keyboard: the search bar, over
        // it; what is typed goes to the search, Enter to the window found.
        n.chord(56, 57);
        n.pump(1.0, |_| false);
        crate::inside::tests::type_text(&n.host, first);
        n.pump(2.0, |_| false);
        n.shot("nested-switch-2-search.png");
        n.key(28);
        n.pump(1.5, |_| false);
        assert_eq!(typed_in(&mut n, "s1"), first, "Alt+Space, {first}, Enter");

        // / when the black hole has the keyboard; Esc closes the search
        // (and does not quit).
        let from = n.seen.log.len();
        n.click(1000.0, 20.0);
        assert!(n.wait_said(from, "keyboard to the black hole", 10.0), "{:#?}", &n.seen.log[from..]);
        n.key(53);
        n.pump(1.0, |_| false);
        crate::inside::tests::type_text(&n.host, second);
        n.pump(1.0, |_| false);
        n.shot("nested-switch-3-slash.png");
        n.key(1);
        n.pump(1.0, |_| false);
        assert!(!n.seen.closed, "Esc closed the search only");
        n.key(53);
        n.pump(0.5, |_| false);
        crate::inside::tests::type_text(&n.host, &format!("{second}\n"));
        n.pump(1.5, |_| false);
        assert_eq!(typed_in(&mut n, "s2"), second, "/, {second}, Enter");
        assert!(n.quit().success());
    }

    /// Firefox inside, with tabs (its session file is read like that of your
    /// Firefox): Enter on a tab found by the search has it switch to that
    /// tab, by the keyboard, without selecting the tabs between: with Alt
    /// and a digit for the first eight, through the tab strip for the 9th and
    /// 10th of 11:
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 firefox_tabs_switch_inside
    #[test]
    #[ignore]
    fn firefox_tabs_switch_inside() {
        // (Pages of Firefox's own: nothing from the network.)
        let logo = "about:logo";
        let pages = ["about:robots", "about:mozilla", "about:license", logo, logo, logo, logo, logo, "about:buildconfig", "about:about", logo];
        let rel = ".mozilla/firefox/test.default";
        let run = format!("exec firefox-esr --profile ~/{rel} {}", pages.join(" "));
        let mut n = Nested::start_with(&["--no-windows", "--run", &run], &[], |dir| {
            let profile = dir.join("home").join(rel);
            std::fs::create_dir_all(&profile).unwrap();
            let prefs = [
                ("browser.shell.checkDefaultBrowser", "false"),
                ("browser.startup.homepage_override.mstone", "\"ignore\""),
                ("browser.aboutwelcome.enabled", "false"),
                ("datareporting.policy.dataSubmissionEnabled", "false"),
                ("toolkit.telemetry.reportingpolicy.firstRun", "false"),
                ("app.normandy.enabled", "false"),
                ("browser.safebrowsing.update.enabled", "false"),
                ("network.captive-portal-service.enabled", "false"),
                ("network.connectivity-service.enabled", "false"),
                ("browser.sessionstore.interval", "1000"),
            ];
            let user_js: String = prefs.iter().map(|(k, v)| format!("user_pref(\"{k}\", {v});\n")).collect();
            std::fs::write(profile.join("user.js"), user_js).unwrap();
        });
        assert!(n.wait_said(0, "opened (firefox", 90.0), "Firefox's window inside: {:#?}", n.seen.log);
        let session = n.dir.join("home").join(rel).join("sessionstore-backups/recovery.jsonlz4");
        // The first window's tabs: address, and when last selected.
        let tabs = |file: &std::path::Path| -> Option<(Vec<(String, i64)>, usize)> {
            let v: serde_json::Value = serde_json::from_slice(&crate::desktop::read_mozlz4(&std::fs::read(file).ok()?).ok()?).ok()?;
            let w = &v["windows"][0];
            let tabs = w["tabs"]
                .as_array()?
                .iter()
                .map(|t| (t["entries"].as_array().and_then(|e| e.last()).map_or("", |e| e["url"].as_str().unwrap_or("")).to_string(), t["lastAccessed"].as_i64().unwrap_or(0)))
                .collect();
            Some((tabs, w["selected"].as_u64()? as usize - 1))
        };
        let all_open = |s: &Option<(Vec<(String, i64)>, usize)>| s.as_ref().is_some_and(|(t, _)| t.iter().map(|t| &t.0).eq(pages.iter()));
        let end = Instant::now() + Duration::from_secs(60);
        while !all_open(&tabs(&session)) && Instant::now() < end {
            n.pump(0.5, |_| false);
        }
        assert!(all_open(&tabs(&session)), "Firefox saved its tabs: {:?}", tabs(&session));
        // The black hole reads the file every few seconds.
        n.pump(6.0, |_| false);
        n.shot("nested-tabs-0.png");

        for (query, want, by) in [
            ("build", 8, "Shift+Tabs"),
            ("licenses", 2, "Alt+3"),
            ("klaatu", 0, "Alt+1"),
            ("about about", 9, "Shift+Tabs"),
            ("book", 1, "Alt+2"),
        ] {
            let from = n.seen.log.len();
            n.click(1000.0, 20.0);
            assert!(n.wait_said(from, "keyboard to the black hole", 10.0), "{:#?}", &n.seen.log[from..]);
            n.key(53);
            n.pump(0.5, |_| false);
            crate::inside::tests::type_text(&n.host, query);
            n.pump(1.0, |_| false);
            n.shot(&format!("nested-tabs-{query}-search.png"));
            n.key(28);
            if std::env::var_os("BLACKHOLE_TEST_SHOTS").is_some() {
                for k in 0..10 {
                    n.pump(0.35, |_| false);
                    n.shot(&format!("nested-tabs-{query}-try{k}.png"));
                }
            }
            assert!(n.wait_said(from, &format!("to tab item {want}"), 10.0), "{query}: {:#?}\n{:?}", &n.seen.log[from..], tabs(&session));
            assert!(n.wait_said(from, "tab switched with", 20.0), "{query}: {:#?}", &n.seen.log[from..]);
            let said: Vec<&String> = n.seen.log[from..].iter().filter(|l| l.contains("tab")).collect();
            println!("{query}: {said:?}");
            assert!(said.iter().any(|l| l.contains(by) && l.contains("to the tab wanted, 0 titles on the way")), "{query}: {said:?}");
            n.pump(1.0, |_| false);
            n.shot(&format!("nested-tabs-{query}.png"));
        }
        assert!(n.quit().success());
    }

    /// Firefox open on the desktop (the test's compositor here, with a home
    /// and profile of the test's own, never yours) moves inside on W, W:
    /// its two windows close there one by one, it quits, and both windows
    /// open inside with their pages. niri, which the app asks to close
    /// them, is a stand-in that hands the requests to the test:
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 firefox_moves_inside
    #[test]
    #[ignore]
    fn firefox_moves_inside() {
        use std::os::unix::fs::PermissionsExt;
        let fake = std::env::temp_dir().join(format!("blackhole-fake-niri-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake);
        std::fs::create_dir_all(&fake).unwrap();
        std::fs::write(fake.join("windows.json"), "[]").unwrap();
        let script = "#!/bin/sh\n\
            # A stand-in for niri: the windows the test lists; close requests go to the test.\n\
            d=$(dirname \"$0\")\n\
            case \"$*\" in\n\
            \"msg -j windows\") cat \"$d/windows.json\" ;;\n\
            \"msg action close-window --id \"*) echo \"$5\" >> \"$d/close-requests\" ;;\n\
            *) exit 1 ;;\n\
            esac\n";
        std::fs::write(fake.join("niri"), script).unwrap();
        std::fs::set_permissions(fake.join("niri"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var_os("PATH").unwrap();
        let paths = std::iter::once(fake.clone()).chain(std::env::split_paths(&path));
        let mut n = Nested::start_env(&["--demo"], &[("PATH", std::env::join_paths(paths).unwrap())]);

        // Firefox on the test's desktop, with a profile in the test's home.
        let profile = n.dir.join("home/.mozilla/firefox/test.default");
        std::fs::create_dir_all(&profile).unwrap();
        let prefs = [
            ("browser.shell.checkDefaultBrowser", "false"),
            ("browser.startup.homepage_override.mstone", "\"ignore\""),
            ("browser.aboutwelcome.enabled", "false"),
            ("datareporting.policy.dataSubmissionEnabled", "false"),
            ("toolkit.telemetry.reportingpolicy.firstRun", "false"),
            ("browser.tabs.warnOnClose", "false"),
            ("browser.newtabpage.enabled", "false"),
            ("app.normandy.enabled", "false"),
            ("browser.safebrowsing.update.enabled", "false"),
            ("network.captive-portal-service.enabled", "false"),
            ("network.connectivity-service.enabled", "false"),
            ("browser.sessionstore.interval", "2000"),
        ];
        let user_js: String = prefs.iter().map(|(k, v)| format!("user_pref(\"{k}\", {v});\n")).collect();
        std::fs::write(profile.join("user.js"), user_js).unwrap();
        let mut desktop = Command::new("firefox-esr")
            .arg("--profile")
            .arg(&profile)
            .arg("about:robots")
            .env("WAYLAND_DISPLAY", &n.socket)
            .env("XDG_RUNTIME_DIR", n.dir.join("run"))
            .env("HOME", n.dir.join("home"))
            .env("XDG_CONFIG_HOME", n.dir.join("config"))
            .env("XDG_CACHE_HOME", n.dir.join("cache"))
            .env("XDG_DATA_HOME", n.dir.join("share"))
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", n.dir.join("no-bus").display()))
            .env("MOZ_ENABLE_WAYLAND", "1")
            .env_remove("DISPLAY")
            .stdout(std::fs::File::create(n.out.join("nested-move-firefox.log")).unwrap())
            .stderr(std::fs::File::create(n.out.join("nested-move-firefox.err")).unwrap())
            .spawn()
            .unwrap();
        let firefox = |s: &Seen| s.others.iter().filter(|(_, id)| id.contains("firefox")).map(|(&a, _)| a).collect::<Vec<u32>>();
        assert!(n.pump(90.0, |s| !firefox(s).is_empty()), "Firefox's window on the test's desktop");
        n.pump(4.0, |_| false);
        // A second window, on another page.
        let first = firefox(&n.seen)[0];
        n.host.send(ToInside::Focus(Some(first)));
        n.chord(29, 49);
        assert!(n.pump(30.0, |s| firefox(s).len() == 2), "Firefox's second window");
        let second = *firefox(&n.seen).iter().find(|&&a| a != first).unwrap();
        n.host.send(ToInside::Focus(Some(second)));
        n.pump(4.0, |_| false);
        // (A window with only a blank page is not kept by Firefox.)
        n.chord(29, 38);
        n.pump(1.0, |_| false);
        crate::inside::tests::type_text(&n.host, "about:mozilla\n");
        n.pump(4.0, |_| false);
        n.shot_of(second, "nested-move-0-second-window.png");
        n.pump(5.0, |_| false);
        let dump = |what: &str, file: &std::path::Path| {
            let Ok(bytes) = std::fs::read(file) else { return println!("{what}: none") };
            let v: serde_json::Value = serde_json::from_slice(&crate::desktop::read_mozlz4(&bytes).unwrap()).unwrap();
            for key in ["windows", "_closedWindows"] {
                for w in v[key].as_array().into_iter().flatten() {
                    let tabs: Vec<String> = w["tabs"].as_array().into_iter().flatten().map(|t| format!("{} entries {:?}", t["entries"].as_array().map_or(0, Vec::len), t["entries"].as_array().and_then(|e| e.last()).map(|e| e["url"].to_string()))).collect();
                    println!("{what} {key}: {tabs:?} restore {:?}", w.get("_shouldRestore"));
                }
            }
        };
        dump("while open", &profile.join("sessionstore-backups/recovery.jsonlz4"));
        n.host.send(ToInside::Focus(n.seen.app));

        // What the stand-in niri lists: the test desktop's Firefox windows,
        // the second in front.
        let pid = desktop.id();
        let list = |n: &Nested| {
            let wins: Vec<String> = firefox(&n.seen)
                .iter()
                .map(|&a| format!("{{\"id\":{a},\"pid\":{pid},\"app_id\":\"firefox-esr\",\"is_focused\":{}}}", a == second))
                .collect();
            let tmp = fake.join("windows.new");
            std::fs::write(&tmp, format!("[{}]", wins.join(","))).unwrap();
            std::fs::rename(&tmp, fake.join("windows.json")).unwrap();
        };
        list(&n);

        // W asks; W again moves it.
        let from = n.seen.log.len();
        n.key(17);
        assert!(n.wait_said(from, "toast: Firefox is open on your desktop", 10.0), "{:#?}", &n.seen.log[from..]);
        n.pump(1.0, |_| false);
        n.shot("nested-move-1-asked.png");
        n.key(17);
        assert!(n.wait_said(from, "toast: Closing Firefox on your desktop", 10.0), "{:#?}", &n.seen.log[from..]);
        let inside = |s: &Seen| s.log[from..].iter().filter(|l| l.contains("opened (firefox")).count();
        let mut handled = 0;
        let end = Instant::now() + Duration::from_secs(150);
        while Instant::now() < end && inside(&n.seen) < 2 {
            n.pump(0.3, |_| false);
            list(&n);
            let requests = std::fs::read_to_string(fake.join("close-requests")).unwrap_or_default();
            for line in requests.lines().skip(handled) {
                n.host.send(ToInside::Close(line.trim().parse().unwrap()));
                handled += 1;
            }
        }
        let said: Vec<&String> = n.seen.log[from..].iter().filter(|l| l.contains("toast") || l.contains("opened") || l.contains("session")).collect();
        println!("{said:#?}");
        assert_eq!(handled, 2, "both windows were asked to close, one by one");
        assert!(desktop.try_wait().unwrap().is_some(), "Firefox quit on the test's desktop");
        let both = inside(&n.seen) == 2;
        n.pump(10.0, |_| false);
        n.shot("nested-move-2-inside.png");
        let prefs = std::fs::read_to_string(profile.join("prefs.js")).unwrap_or_default();
        println!("restore once in prefs.js: {:?}", prefs.lines().filter(|l| l.contains("resume_session_once")).collect::<Vec<_>>());
        // The session it restored (Firefox keeps it as the previous one).
        if let Ok(bytes) = std::fs::read(profile.join("sessionstore-backups/previous.jsonlz4")) {
            let v: serde_json::Value = serde_json::from_slice(&crate::desktop::read_mozlz4(&bytes).unwrap()).unwrap();
            for w in v["windows"].as_array().into_iter().flatten() {
                let urls: Vec<&str> = w["tabs"].as_array().into_iter().flatten().filter_map(|t| t["entries"].as_array()?.last()?["url"].as_str()).collect();
                println!("restored window: {urls:?}");
            }
        }
        assert!(both, "both windows open inside");
        assert!(n.quit().success());
        let _ = std::fs::remove_dir_all(&fake);
    }

    /// T starts kitty inside with a tab in the folder of each kitty terminal
    /// on the desktop (here the test's compositor, with a kitty of its own;
    /// yours are on another display and do not count):
    /// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 kitty_opens_the_desktops_folders
    #[test]
    #[ignore]
    fn kitty_opens_the_desktops_folders() {
        let mut n = Nested::start(&["--demo"]);
        let folder = n.dir.join("home").join("a project");
        std::fs::create_dir_all(&folder).unwrap();
        let mut desktop = Command::new("kitty")
            .current_dir(&folder)
            .env("WAYLAND_DISPLAY", &n.socket)
            .env("XDG_RUNTIME_DIR", n.dir.join("run"))
            .env("HOME", n.dir.join("home"))
            .env("XDG_CONFIG_HOME", n.dir.join("config"))
            .env("XDG_CACHE_HOME", n.dir.join("cache"))
            .env("SHELL", "/bin/sh")
            .env("ENV", "/dev/null")
            .env_remove("DISPLAY")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Until its shell runs.
        let shell = || crate::desktop::processes().iter().any(|p| p.ppid == desktop.id() && p.comm == "sh");
        let end = Instant::now() + Duration::from_secs(30);
        while !shell() && Instant::now() < end {
            n.pump(0.5, |_| false);
        }
        assert!(shell(), "the desktop's kitty runs a shell");

        let from = n.seen.log.len();
        n.key(20);
        assert!(n.wait_said(from, "inside: window 1 shown", 60.0), "kitty's panel: {:#?}", &n.seen.log[from..]);
        n.pump(4.0, |_| false);
        crate::inside::tests::type_text(&n.host, "pwd\ntouch marker\n");
        let marker = folder.join("marker");
        n.pump(10.0, |_| marker.exists());
        n.shot("nested-kitty-tabs.png");
        let _ = desktop.kill();
        let _ = desktop.wait();
        assert!(marker.exists(), "the tab inside is in the desktop terminal's folder");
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
