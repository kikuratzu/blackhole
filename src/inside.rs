//! Programs inside the black hole. It is a Wayland compositor of its own, a
//! small one running in its window: programs started with its
//! `WAYLAND_DISPLAY` (press T for a terminal; what is started from that
//! opens here too) draw into it, and their windows become panels. The app
//! sends them the mouse and the keyboard, through the lensing, as if their
//! windows were out there.
//!
//! The compositor has a thread and an event loop of its own. The app tells
//! it of input ([`ToInside`]) and takes the latest picture of each window
//! once a frame; it tells the app of windows that open, change and close
//! ([`FromInside`]). Pictures are copied out of the programs' shared memory:
//! no GPU buffers are offered, so programs that draw with the GPU draw on
//! the CPU here (Mesa falls back to that by itself).

// The compositor runs on Linux only: elsewhere most of this is unused.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::art::{self, Fonts};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use winit::window::CursorIcon;

/// The size programs are asked to make their windows (logical pixels, at
/// scale 1): room for readable text, and for the title bar in a panel.
pub const WINDOW_SIZE: (i32, i32) = (1024, 720);
/// The largest window contents a panel shows; more is cut off.
pub const MAX_CONTENT: (u32, u32) = (art::WIN_TEX, art::WIN_TEX - art::TITLE_BAR);
/// Under see-through parts of windows.
const BACKDROP: [u8; 4] = [12, 15, 22, 255];

/// What the app tells the compositor.
#[derive(Debug)]
pub enum ToInside {
    /// The pointer is over window `app`, at (`x`, `y`) of its contents
    /// (logical pixels from the top left, below the title bar).
    Pointer { app: u32, x: f64, y: f64 },
    /// The pointer is over no window.
    Leave,
    /// A mouse button, by its Linux code (BTN_LEFT is 0x110).
    Button { button: u32, pressed: bool },
    /// Scrolling, in logical pixels (positive: right and down), with the
    /// wheel's steps in 120ths when it is a wheel.
    Scroll { dx: f64, dy: f64, steps: Option<(i32, i32)>, finger: bool },
    /// A key, by its Linux (evdev) code.
    Key { code: u32, pressed: bool },
    /// The window that has the keyboard; None: the black hole itself.
    Focus(Option<u32>),
    /// Asks window `app` to close, as its close button would (the tests
    /// close their desktop's windows with it).
    #[cfg_attr(not(test), allow(dead_code))]
    Close(u32),
    /// The app has drawn a frame: time for the programs to draw again
    /// (those in `hidden`, fallen into the hole, only now and then).
    Frame { hidden: Vec<u32> },
}

/// What the compositor tells the app.
#[derive(Debug, PartialEq)]
pub enum FromInside {
    /// A window has appeared; `parent` is the window it is a dialog of.
    Opened { app: u32, title: String, app_id: String, parent: Option<u32> },
    Retitled { app: u32, title: String, app_id: String },
    Closed { app: u32 },
    /// The pointer shape the window under the pointer asks for (None: none).
    Cursor(Option<CursorIcon>),
}

/// A window's picture: its title bar and contents, RGBA8 (sRGB).
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The app's handle on the compositor. Dropping it stops the compositor,
/// and the programs inside lose their display (and quit).
pub struct Inside {
    send: Box<dyn Fn(ToInside) + Send>,
    events: mpsc::Receiver<FromInside>,
    pictures: Arc<Mutex<HashMap<u32, Picture>>>,
    socket: String,
    /// The X11 display inside (N of :N), if xwayland-satellite can serve one.
    x11: Option<u32>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Inside {
    /// Stops the compositor, and gives it a moment to take its socket away
    /// (the app may end right after this).
    fn drop(&mut self) {
        self.send = Box::new(|_| {});
        let Some(thread) = self.thread.take() else { return };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !thread.is_finished() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

impl Inside {
    /// Starts the compositor: its socket is ready when this returns.
    pub fn start(fonts: Arc<Fonts>) -> Result<Inside, String> {
        imp::start(fonts)
    }

    /// The compositor's WAYLAND_DISPLAY.
    pub fn socket(&self) -> &str {
        &self.socket
    }

    pub fn send(&self, msg: ToInside) {
        (self.send)(msg);
    }

    /// What has happened since the last call.
    pub fn events(&self) -> Vec<FromInside> {
        self.events.try_iter().collect()
    }

    /// The pictures drawn since the last call, the latest of each window.
    pub fn take_pictures(&self) -> Vec<(u32, Picture)> {
        self.pictures.lock().map(|mut m| m.drain().collect()).unwrap_or_default()
    }

    /// The X11 display inside, as DISPLAY gives it (":N").
    pub fn x11_display(&self) -> Option<String> {
        self.x11.map(|n| format!(":{n}"))
    }

    /// A command for a program to run inside. Toolkits that could choose are
    /// told to use Wayland; programs that know only X11 get the display
    /// inside, never the desktop's, so the program and what it starts stay
    /// inside.
    pub fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("WAYLAND_DISPLAY", &self.socket)
            // Not the desktop's: a connection handed down, or a request
            // to be shown there.
            .env_remove("WAYLAND_SOCKET")
            .env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID")
            .env("GDK_BACKEND", "wayland")
            .env("MOZ_ENABLE_WAYLAND", "1")
            .env("ELECTRON_OZONE_PLATFORM_HINT", "wayland")
            // Java's windows are blank under xwayland-satellite without it.
            .env("_JAVA_AWT_WM_NONREPARENTING", "1")
            .stdin(Stdio::null());
        match self.x11_display() {
            // Qt uses Wayland where it has it, else X11; SDL chooses for itself
            // (SDL 2 takes X11, as its Wayland support varies with the game).
            Some(display) => cmd.env("DISPLAY", display).env("QT_QPA_PLATFORM", "wayland;xcb"),
            None => cmd.env_remove("DISPLAY").env("QT_QPA_PLATFORM", "wayland").env("SDL_VIDEODRIVER", "wayland"),
        };
        // Its own process group: a Ctrl+C for the black hole is not for it.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd
    }
}

/// How the keyboard is set up on the desktop, so that typing inside works as
/// it does outside.
#[derive(Debug, PartialEq)]
pub struct KeyboardSetup {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
    /// Milliseconds before a held key repeats, and repeats per second.
    pub repeat_delay: i32,
    pub repeat_rate: i32,
}

impl Default for KeyboardSetup {
    /// Empty names: libxkbcommon takes them from XKB_DEFAULT_* or its own
    /// defaults. niri's repeat defaults.
    fn default() -> Self {
        KeyboardSetup {
            rules: String::new(),
            model: String::new(),
            layout: String::new(),
            variant: String::new(),
            options: None,
            repeat_delay: 600,
            repeat_rate: 25,
        }
    }
}

/// The keyboard setup in a niri config (`input { keyboard { xkb { … } } }`).
pub fn keyboard_setup(config: &str) -> KeyboardSetup {
    let mut k = KeyboardSetup::default();
    for (path, name, value) in kdl_values(config) {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        match (path.as_slice(), name.as_str()) {
            (["input", "keyboard", "xkb"], "rules") => k.rules = value,
            (["input", "keyboard", "xkb"], "model") => k.model = value,
            (["input", "keyboard", "xkb"], "layout") => k.layout = value,
            (["input", "keyboard", "xkb"], "variant") => k.variant = value,
            (["input", "keyboard", "xkb"], "options") => k.options = Some(value).filter(|o| !o.is_empty()),
            (["input", "keyboard"], "repeat-delay") => k.repeat_delay = value.parse().unwrap_or(k.repeat_delay),
            (["input", "keyboard"], "repeat-rate") => k.repeat_rate = value.parse().unwrap_or(k.repeat_rate),
            _ => {}
        }
    }
    k
}

/// The nodes of a KDL document that have a value, with the names of the
/// blocks they are in: (path, name, first value). A light reading: enough
/// for niri's keyboard settings (comments, `/-` and nesting are handled).
fn kdl_values(text: &str) -> Vec<(Vec<String>, String, String)> {
    #[derive(PartialEq)]
    enum Tok {
        Word(String),
        Str(String),
        Open,
        Close,
        End,
        SlashDash,
    }
    let mut toks = Vec::new();
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            '/' if c.get(i + 1) == Some(&'-') => {
                toks.push(Tok::SlashDash);
                i += 2;
            }
            '"' => {
                let mut s = String::new();
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                        s.push(match c[i] {
                            'n' => '\n',
                            't' => '\t',
                            x => x,
                        });
                    } else {
                        s.push(c[i]);
                    }
                    i += 1;
                }
                i += 1;
                toks.push(Tok::Str(s));
            }
            '{' => {
                toks.push(Tok::Open);
                i += 1;
            }
            '}' => {
                toks.push(Tok::Close);
                i += 1;
            }
            '\n' | ';' => {
                toks.push(Tok::End);
                i += 1;
            }
            x if x.is_whitespace() => i += 1,
            _ => {
                let mut s = String::new();
                while i < c.len() && !c[i].is_whitespace() && !"{};\"".contains(c[i]) {
                    s.push(c[i]);
                    i += 1;
                }
                toks.push(Tok::Word(s));
            }
        }
    }

    let mut out = Vec::new();
    let mut path: Vec<String> = Vec::new();
    // Blocks being skipped (commented out with `/-`) count up from here.
    let mut skip_depth: Option<usize> = None;
    let mut node: Option<(String, Option<String>, bool)> = None; // name, value, commented out
    let mut slash = false;
    for t in toks {
        match t {
            Tok::SlashDash => slash = true,
            Tok::Word(w) | Tok::Str(w) if node.is_none() => {
                node = Some((w, None, slash));
                slash = false;
            }
            Tok::Word(w) | Tok::Str(w) => {
                if let Some((_, v @ None, _)) = &mut node {
                    *v = Some(w);
                }
            }
            Tok::Open => {
                let (name, _, commented) = node.take().unwrap_or_default();
                if commented && skip_depth.is_none() {
                    skip_depth = Some(path.len());
                }
                path.push(name);
            }
            Tok::Close => {
                if let Some((name, Some(value), commented)) = node.take() {
                    if !commented && skip_depth.is_none() {
                        out.push((path.clone(), name, value));
                    }
                }
                path.pop();
                if skip_depth == Some(path.len()) {
                    skip_depth = None;
                }
            }
            Tok::End => {
                if let Some((name, Some(value), commented)) = node.take() {
                    if !commented && skip_depth.is_none() {
                        out.push((path.clone(), name, value));
                    }
                }
            }
        }
    }
    out
}

/// niri's config, if there is one.
fn niri_config() -> String {
    let path = std::env::var_os("NIRI_CONFIG").map(std::path::PathBuf::from).or_else(|| {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
        Some(base.join("niri").join("config.kdl"))
    });
    path.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
}

/// Copies a program's buffer (`src`: 32-bit ARGB or XRGB, as `format`
/// says, `width` × `height` pixels, `stride` bytes a row, from `offset`)
/// onto `dst` (RGBA8, `dw` × `dh`), with its top left at `at`. It covers
/// `size` logical pixels there, showing `src_rect` (logical, at `scale`)
/// of the buffer. Pixels with alpha are blended over (premultiplied).
#[allow(clippy::too_many_arguments)]
fn blit(
    dst: &mut [u8],
    (dw, dh): (usize, usize),
    at: (i32, i32),
    size: (i32, i32),
    src_rect: (f64, f64, f64, f64),
    src: &[u8],
    (width, height, stride, offset): (i32, i32, i32, i32),
    alpha: bool,
    // Red first in memory (else blue first, as in ARGB8888).
    red_first: bool,
    scale: i32,
) {
    let (r, b) = if red_first { (0, 2) } else { (2, 0) };
    let (bw, bh) = (width.max(0) as usize, height.max(0) as usize);
    let (sw, sh) = (size.0.max(0) as usize, size.1.max(0) as usize);
    let (stride, offset) = (stride.max(0) as usize, offset.max(0) as usize);
    if bw == 0 || bh == 0 || sw == 0 || sh == 0 || src_rect.2 <= 0.0 || src_rect.3 <= 0.0 {
        return;
    }
    let scale = scale.max(1) as f64;
    let pick = |start: f64, len: f64, n: usize, i: usize, limit: usize| {
        (((start + (i as f64 + 0.5) * len / n as f64) * scale).max(0.0) as usize).min(limit - 1)
    };
    let cols: Vec<usize> = (0..sw).map(|x| pick(src_rect.0, src_rect.2, sw, x, bw)).collect();
    let x0 = (-at.0).max(0) as usize;
    let x1 = sw.min((dw as i64 - at.0 as i64).max(0) as usize);
    // One buffer pixel per picture pixel (no scaling), as is usual: rows are
    // copied whole.
    let unscaled = x0 < x1 && cols.windows(2).all(|c| c[1] == c[0] + 1);
    for y in 0..sh {
        let ty = at.1 as i64 + y as i64;
        if ty < 0 || ty >= dh as i64 {
            continue;
        }
        let row = offset + pick(src_rect.1, src_rect.3, sh, y, bh) * stride;
        let out_row = ty as usize * dw;
        if unscaled {
            let o = (out_row + (at.0 as i64 + x0 as i64) as usize) * 4;
            let i = row + cols[x0] * 4;
            let n = (x1 - x0).min(src.len().saturating_sub(i) / 4);
            let (Some(d), Some(p)) = (dst.get_mut(o..o + n * 4), src.get(i..i + n * 4)) else { continue };
            if red_first {
                copy_row::<0, 2>(d, p, alpha);
            } else {
                copy_row::<2, 0>(d, p, alpha);
            }
            continue;
        }
        for x in x0..x1 {
            let i = row + cols[x] * 4;
            let Some(p) = src.get(i..i + 4) else { break };
            let o = (out_row + (at.0 as i64 + x as i64) as usize) * 4;
            let a = if alpha { p[3] } else { 255 };
            if a == 255 {
                dst[o] = p[r];
                dst[o + 1] = p[1];
                dst[o + 2] = p[b];
                dst[o + 3] = 255;
            } else if a > 0 {
                let k = 255 - a as u32;
                for (c, s) in [(0, p[r]), (1, p[1]), (2, p[b])] {
                    dst[o + c] = (s as u32 + (dst[o + c] as u32 * k + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

/// Copies a row of 8-bit pixels with red at R and blue at B into RGBA,
/// over what is there if `alpha` (premultiplied).
fn copy_row<const R: usize, const B: usize>(dst: &mut [u8], src: &[u8], alpha: bool) {
    let pairs = dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0);
    if !alpha {
        for (d, p) in pairs {
            *d = [p[R], p[1], p[B], 255];
        }
        return;
    }
    for (d, p) in pairs {
        match p[3] {
            255 => *d = [p[R], p[1], p[B], 255],
            0 => {}
            a => {
                let k = 255 - a as u32;
                for (c, s) in [(0, p[R]), (1, p[1]), (2, p[B])] {
                    d[c] = (s as u32 + (d[c] as u32 * k + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    pub fn start(_fonts: Arc<Fonts>) -> Result<Inside, String> {
        Err("programs can run inside the black hole only on Linux".into())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
    use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, on_commit_buffer_handler};
    use smithay::desktop::{
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy, Window, WindowSurfaceType,
        find_popup_root_surface, get_popup_toplevel_coords,
    };
    use smithay::input::keyboard::{
        FilterResult, KeyboardHandle, KeyboardTarget, Keycode, KeysymHandle, Layout, ModifiersState, XkbConfig,
    };
    use smithay::input::pointer::{
        AxisFrame, ButtonEvent, CursorImageStatus, Focus as GrabFocus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent, PointerHandle, PointerTarget, RelativeMotionEvent,
    };
    use smithay::input::{Seat, SeatHandler, SeatState};
    use smithay::output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel};
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    use smithay::reexports::calloop::{
        self, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, RegistrationToken, generic::Generic,
    };
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as ToplevelState;
    use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
    use smithay::reexports::wayland_server::protocol::{
        wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface,
    };
    use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
    use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform};
    use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufMappingMode, DmabufSyncFlags};
    use smithay::backend::allocator::{Buffer, Format, Fourcc, Modifier};
    use smithay::wayland::buffer::BufferHandler;
    use smithay::wayland::compositor::{
        BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, TraversalAction,
        add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states, with_surface_tree_upward,
    };
    use smithay::wayland::dmabuf::{
        DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf,
    };
    use smithay::wayland::cursor_shape::CursorShapeManagerState;
    use smithay::wayland::output::{OutputHandler, OutputManagerState};
    use smithay::wayland::seat::WaylandFocus;
    use smithay::wayland::selection::SelectionHandler;
    use smithay::wayland::selection::data_device::{
        ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
    };
    use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
    use smithay::wayland::shell::xdg::{
        PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler, XdgShellState,
        XdgToplevelSurfaceData,
    };
    use smithay::wayland::shm::{ShmHandler, ShmState, with_buffer_contents};
    use smithay::wayland::socket::ListeningSocketSource;
    use smithay::wayland::tablet_manager::TabletSeatHandler;
    use smithay::wayland::viewporter::ViewporterState;
    use smithay::{
        delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf, delegate_output, delegate_seat,
        delegate_shm, delegate_viewporter, delegate_xdg_decoration, delegate_xdg_shell,
    };
    use std::borrow::Cow;
    use std::time::{Duration, Instant};

    pub fn start(fonts: Arc<Fonts>) -> Result<Inside, String> {
        let (tx, rx) = calloop::channel::channel::<ToInside>();
        let (events_tx, events) = mpsc::channel();
        let pictures: Arc<Mutex<HashMap<u32, Picture>>> = Arc::default();
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared = pictures.clone();
        let thread = std::thread::Builder::new()
            .name("inside".into())
            .spawn(move || {
                if let Err(e) = serve(rx, events_tx, shared, fonts, &ready_tx) {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("could not start the compositor: {e}"))?;
        let (socket, x11) = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "the compositor did not start".to_string())??;
        Ok(Inside {
            send: Box::new(move |m| {
                let _ = tx.send(m);
            }),
            events,
            pictures,
            socket,
            x11,
            thread: Some(thread),
        })
    }

    fn serve(
        rx: calloop::channel::Channel<ToInside>,
        events: mpsc::Sender<FromInside>,
        pictures: Arc<Mutex<HashMap<u32, Picture>>>,
        fonts: Arc<Fonts>,
        ready: &mpsc::Sender<Result<(String, Option<u32>), String>>,
    ) -> Result<(), String> {
        let mut event_loop: EventLoop<'static, State> = EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
        let display: Display<State> = Display::new().map_err(|e| format!("Wayland display: {e}"))?;
        let dh = display.handle();
        let socket = (1..=32)
            .find_map(|n| ListeningSocketSource::with_name(&format!("blackhole-{n}")).ok())
            .ok_or("no free name for a Wayland socket")?;
        let name = socket.socket_name().to_string_lossy().into_owned();
        let lh = event_loop.handle();
        lh.insert_source(socket, |stream, _, state| {
            if let Err(e) = state.dh.insert_client(stream, Arc::new(ClientState::default())) {
                eprintln!("blackhole: a program could not connect: {e}");
            }
        })
        .map_err(|e| format!("socket: {}", e.error))?;
        lh.insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
            // SAFETY: the display is not dropped while the loop runs.
            if let Err(e) = unsafe { display.get_mut() }.dispatch_clients(state) {
                eprintln!("blackhole: compositor: {e}");
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("display: {}", e.error))?;
        lh.insert_source(rx, |event, _, state| match event {
            calloop::channel::Event::Msg(m) => state.handle(m),
            calloop::channel::Event::Closed => state.signal.stop(),
        })
        .map_err(|e| format!("channel: {}", e.error))?;
        let mut state = State::new(dh, event_loop.get_signal(), event_loop.handle(), events, pictures, fonts)?;
        state.socket_name = name.clone();
        // Programs that know only X11: a display of their own, served when
        // the first of them connects.
        let x11 = crate::x11::XDisplay::claim()
            .inspect_err(|e| {
                if crate::debug() {
                    eprintln!("[debug] inside: no X11 display: {e}");
                }
            })
            .ok();
        let x11_number = x11.as_ref().map(|x| x.number);
        if let Some(x) = &x11 {
            for socket in x.watch() {
                let token = lh
                    .insert_source(Generic::new(socket, Interest::READ, Mode::Level), |_, _, state| {
                        state.serve_x11();
                        Ok(PostAction::Disable)
                    })
                    .map_err(|e| format!("X11 socket: {}", e.error))?;
                state.x11_watches.push(token);
            }
            // Should satellite end, the next X11 program starts it again.
            lh.insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, state| {
                if state.x11.as_mut().is_some_and(|x| x.take_ended()) {
                    for token in &state.x11_watches {
                        let _ = state.handle.enable(token);
                    }
                }
                TimeoutAction::ToDuration(Duration::from_secs(2))
            })
            .map_err(|e| format!("timer: {}", e.error))?;
        }
        state.x11 = x11;
        let _ = ready.send(Ok((name, x11_number)));
        event_loop
            .run(None, &mut state, |state| {
                let _ = state.dh.flush_clients();
            })
            .map_err(|e| format!("compositor: {e}"))
    }

    /// What has the pointer or the keyboard: a surface. A type of our own,
    /// as popup grabs need one a popup turns into.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Focus(WlSurface);

    impl From<PopupKind> for Focus {
        fn from(p: PopupKind) -> Focus {
            Focus(p.wl_surface().clone())
        }
    }

    impl IsAlive for Focus {
        fn alive(&self) -> bool {
            self.0.alive()
        }
    }

    impl WaylandFocus for Focus {
        fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
            Some(Cow::Borrowed(&self.0))
        }
    }

    impl KeyboardTarget<State> for Focus {
        fn enter(&self, seat: &Seat<State>, data: &mut State, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
            KeyboardTarget::enter(&self.0, seat, data, keys, serial)
        }
        fn leave(&self, seat: &Seat<State>, data: &mut State, serial: Serial) {
            KeyboardTarget::leave(&self.0, seat, data, serial)
        }
        fn key(
            &self,
            seat: &Seat<State>,
            data: &mut State,
            key: KeysymHandle<'_>,
            state: KeyState,
            serial: Serial,
            time: u32,
        ) {
            KeyboardTarget::key(&self.0, seat, data, key, state, serial, time)
        }
        fn modifiers(&self, seat: &Seat<State>, data: &mut State, modifiers: ModifiersState, serial: Serial) {
            KeyboardTarget::modifiers(&self.0, seat, data, modifiers, serial)
        }
    }

    impl PointerTarget<State> for Focus {
        fn enter(&self, seat: &Seat<State>, data: &mut State, event: &MotionEvent) {
            PointerTarget::enter(&self.0, seat, data, event)
        }
        fn motion(&self, seat: &Seat<State>, data: &mut State, event: &MotionEvent) {
            PointerTarget::motion(&self.0, seat, data, event)
        }
        fn relative_motion(&self, seat: &Seat<State>, data: &mut State, event: &RelativeMotionEvent) {
            PointerTarget::relative_motion(&self.0, seat, data, event)
        }
        fn button(&self, seat: &Seat<State>, data: &mut State, event: &ButtonEvent) {
            PointerTarget::button(&self.0, seat, data, event)
        }
        fn axis(&self, seat: &Seat<State>, data: &mut State, frame: AxisFrame) {
            PointerTarget::axis(&self.0, seat, data, frame)
        }
        fn frame(&self, seat: &Seat<State>, data: &mut State) {
            PointerTarget::frame(&self.0, seat, data)
        }
        fn gesture_swipe_begin(&self, seat: &Seat<State>, data: &mut State, event: &GestureSwipeBeginEvent) {
            PointerTarget::gesture_swipe_begin(&self.0, seat, data, event)
        }
        fn gesture_swipe_update(&self, seat: &Seat<State>, data: &mut State, event: &GestureSwipeUpdateEvent) {
            PointerTarget::gesture_swipe_update(&self.0, seat, data, event)
        }
        fn gesture_swipe_end(&self, seat: &Seat<State>, data: &mut State, event: &GestureSwipeEndEvent) {
            PointerTarget::gesture_swipe_end(&self.0, seat, data, event)
        }
        fn gesture_pinch_begin(&self, seat: &Seat<State>, data: &mut State, event: &GesturePinchBeginEvent) {
            PointerTarget::gesture_pinch_begin(&self.0, seat, data, event)
        }
        fn gesture_pinch_update(&self, seat: &Seat<State>, data: &mut State, event: &GesturePinchUpdateEvent) {
            PointerTarget::gesture_pinch_update(&self.0, seat, data, event)
        }
        fn gesture_pinch_end(&self, seat: &Seat<State>, data: &mut State, event: &GesturePinchEndEvent) {
            PointerTarget::gesture_pinch_end(&self.0, seat, data, event)
        }
        fn gesture_hold_begin(&self, seat: &Seat<State>, data: &mut State, event: &GestureHoldBeginEvent) {
            PointerTarget::gesture_hold_begin(&self.0, seat, data, event)
        }
        fn gesture_hold_end(&self, seat: &Seat<State>, data: &mut State, event: &GestureHoldEndEvent) {
            PointerTarget::gesture_hold_end(&self.0, seat, data, event)
        }
        fn leave(&self, seat: &Seat<State>, data: &mut State, serial: Serial, time: u32) {
            PointerTarget::leave(&self.0, seat, data, serial, time)
        }
    }

    #[derive(Default)]
    struct ClientState {
        compositor_state: CompositorClientState,
    }

    impl ClientData for ClientState {
        fn initialized(&self, _client_id: ClientId) {}
        fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
    }

    /// A program's window.
    struct App {
        id: u32,
        window: Window,
        /// It has shown something (and the app has been told of it).
        mapped: bool,
        /// It has changed since its last picture.
        dirty: bool,
        title: String,
        app_id: String,
        /// Its title bar as last drawn: (width, lit, title, app id) and pixels.
        bar: Option<((usize, bool, String, String), Vec<u8>)>,
    }

    impl App {
        fn surface(&self) -> &WlSurface {
            self.window.toplevel().expect("a Wayland window").wl_surface()
        }

        /// Its title bar and contents (with its popups), as they are now.
        fn picture(&mut self, fonts: &Fonts, lit: bool) -> Option<Picture> {
            let surface = self.surface().clone();
            let geo = self.window.geometry();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                return None;
            }
            let w = (geo.size.w as u32).min(MAX_CONTENT.0) as usize;
            let h = (geo.size.h as u32).min(MAX_CONTENT.1) as usize;
            let bar = art::TITLE_BAR as usize;
            let key = (w, lit, self.title.clone(), self.app_id.clone());
            if self.bar.as_ref().map(|(k, _)| k) != Some(&key) {
                let img = art::app_title_bar(fonts, w as u32, &self.app_id, &self.title, lit);
                self.bar = Some((key, img.into_raw()));
            }
            let mut rgba = Vec::with_capacity(w * (h + bar) * 4);
            rgba.extend_from_slice(&self.bar.as_ref()?.1);
            let backdrop: Vec<u8> = BACKDROP.iter().copied().cycle().take(w * 4).collect();
            for _ in 0..h {
                rgba.extend_from_slice(&backdrop);
            }
            let content = &mut rgba[w * bar * 4..];
            draw_tree(content, (w, h), &surface, (-geo.loc.x, -geo.loc.y));
            // Popups (menus): the most deeply nested come first.
            let popups: Vec<(PopupKind, Point<i32, Logical>)> = PopupManager::popups_for_surface(&surface).collect();
            for (popup, loc) in popups.iter().rev() {
                let at = *loc - popup.geometry().loc;
                draw_tree(content, (w, h), popup.wl_surface(), (at.x, at.y));
            }
            Some(Picture { width: w as u32, height: (h + bar) as u32, rgba })
        }
    }

    /// Draws a surface and its subsurfaces, bottom to top, with the surface's
    /// top left at `origin` of `dst` (RGBA8, `size`).
    fn draw_tree(dst: &mut [u8], size: (usize, usize), surface: &WlSurface, origin: (i32, i32)) {
        let offset_of = |states: &smithay::wayland::compositor::SurfaceData| {
            let data = states.data_map.get::<RendererSurfaceStateUserData>()?;
            let view = data.lock().ok()?.view()?;
            Some((view.offset.x, view.offset.y))
        };
        with_surface_tree_upward(
            surface,
            origin,
            |_, states, &(x, y)| match offset_of(states) {
                Some((ox, oy)) => TraversalAction::DoChildren((x + ox, y + oy)),
                None => TraversalAction::SkipChildren,
            },
            |_, states, &(x, y)| {
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else { return };
                let Ok(data) = data.lock() else { return };
                let (Some(view), Some(buffer)) = (data.view(), data.buffer()) else { return };
                let at = (x + view.offset.x, y + view.offset.y);
                let scale = data.buffer_scale();
                let rect = (view.src.loc.x, view.src.loc.y, view.src.size.w, view.src.size.h);
                if let Ok(dmabuf) = get_dmabuf(buffer) {
                    draw_dmabuf(dst, size, at, (view.dst.w, view.dst.h), rect, dmabuf, scale);
                    return;
                }
                let _ = with_buffer_contents(buffer, |ptr, len, info| {
                    let alpha = match info.format {
                        wl_shm::Format::Argb8888 => true,
                        wl_shm::Format::Xrgb8888 => false,
                        _ => return,
                    };
                    // SAFETY: the pool stays mapped for the length given while
                    // this runs (smithay guards against it shrinking).
                    let src = unsafe { std::slice::from_raw_parts(ptr, len) };
                    blit(
                        dst,
                        size,
                        at,
                        (view.dst.w, view.dst.h),
                        rect,
                        src,
                        (info.width, info.height, info.stride, info.offset),
                        alpha,
                        false,
                        scale,
                    );
                });
            },
            |_, _, _| true,
        );
    }

    /// GPU buffers taken in so far, and how long the latest window picture
    /// took to make (µs): for tests and the stats.
    pub static GPU_BUFFERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    pub static PICTURE_MICROS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// What programs inside may draw with the GPU into: buffers in main
    /// memory, row by row (linear), in the usual 8-bit formats, which the
    /// black hole reads as it reads those drawn by the CPU. Offered on the
    /// GPU's render node, if there is one.
    const GPU_FORMATS: [Fourcc; 4] = [Fourcc::Argb8888, Fourcc::Xrgb8888, Fourcc::Abgr8888, Fourcc::Xbgr8888];

    fn gpu_buffers(dh: &DisplayHandle, state: &mut DmabufState) -> Option<DmabufGlobal> {
        use std::os::unix::fs::MetadataExt;
        if std::env::var_os("BLACKHOLE_NO_GPU_BUFFERS").is_some() {
            return None;
        }
        let mut nodes: Vec<std::path::PathBuf> = std::fs::read_dir("/dev/dri")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD")))
            .collect();
        nodes.sort();
        let device = std::fs::metadata(nodes.first()?).ok()?.rdev();
        let formats = GPU_FORMATS.iter().map(|&code| Format { code, modifier: Modifier::Linear });
        let feedback = DmabufFeedbackBuilder::new(device, formats).build().ok()?;
        Some(state.create_global_with_default_feedback::<State>(dh, &feedback))
    }

    /// Draws a buffer drawn by the GPU (see GPU_FORMATS), as `blit` does.
    fn draw_dmabuf(
        dst: &mut [u8],
        size: (usize, usize),
        at: (i32, i32),
        dst_size: (i32, i32),
        rect: (f64, f64, f64, f64),
        dmabuf: &Dmabuf,
        scale: i32,
    ) {
        let (alpha, red_first) = match dmabuf.format().code {
            Fourcc::Argb8888 => (true, false),
            Fourcc::Xrgb8888 => (false, false),
            Fourcc::Abgr8888 => (true, true),
            Fourcc::Xbgr8888 => (false, true),
            _ => return,
        };
        let Some(stride) = dmabuf.strides().next() else { return };
        let Ok(map) = dmabuf.map_plane(0, DmabufMappingMode::READ) else { return };
        // (Waits for the GPU to be done with it, which it should be: the
        // commit waited for that.)
        let _ = dmabuf.sync_plane(0, DmabufSyncFlags::START | DmabufSyncFlags::READ);
        // SAFETY: mapped for this long while `map` lives; the program may
        // write to it meanwhile, which only spoils the picture.
        let src = unsafe { std::slice::from_raw_parts(map.ptr() as *const u8, map.length()) };
        let (w, h) = (dmabuf.width() as i32, dmabuf.height() as i32);
        blit(dst, size, at, dst_size, rect, src, (w, h, stride as i32, 0), alpha, red_first, scale);
        let _ = dmabuf.sync_plane(0, DmabufSyncFlags::END | DmabufSyncFlags::READ);
    }

    /// Marks surfaces that have been told they are on the output.
    struct OnOutput;

    pub struct State {
        dh: DisplayHandle,
        signal: LoopSignal,
        compositor: CompositorState,
        xdg: XdgShellState,
        _decorations: XdgDecorationState,
        shm: ShmState,
        /// Buffers drawn by the GPU (dmabuf), when there is one to draw with.
        dmabuf: DmabufState,
        _dmabuf_global: Option<DmabufGlobal>,
        handle: LoopHandle<'static, State>,
        _outputs: OutputManagerState,
        seat_state: SeatState<State>,
        data_device: DataDeviceState,
        _cursor_shape: CursorShapeManagerState,
        /// Buffers shown cropped or scaled (GTK, mpv; xwayland-satellite
        /// needs it).
        _viewporter: ViewporterState,
        /// The X11 display for programs that know no Wayland, and the
        /// watches on its sockets (off while xwayland-satellite serves it).
        x11: Option<crate::x11::XDisplay>,
        x11_watches: Vec<RegistrationToken>,
        /// This compositor's WAYLAND_DISPLAY.
        socket_name: String,
        seat: Seat<State>,
        keyboard: KeyboardHandle<State>,
        pointer: PointerHandle<State>,
        output: Output,
        popups: PopupManager,
        apps: Vec<App>,
        next_id: u32,
        events: mpsc::Sender<FromInside>,
        pictures: Arc<Mutex<HashMap<u32, Picture>>>,
        fonts: Arc<Fonts>,
        start: Instant,
        focus: Option<u32>,
        /// Where the pointer is (in the coordinates of the window it is over).
        location: Point<f64, Logical>,
        cursor: Option<Option<CursorIcon>>,
        hidden: Vec<u32>,
    }

    impl State {
        fn new(
            dh: DisplayHandle,
            signal: LoopSignal,
            handle: LoopHandle<'static, State>,
            events: mpsc::Sender<FromInside>,
            pictures: Arc<Mutex<HashMap<u32, Picture>>>,
            fonts: Arc<Fonts>,
        ) -> Result<State, String> {
            let compositor = CompositorState::new::<State>(&dh);
            let xdg = XdgShellState::new::<State>(&dh);
            let decorations = XdgDecorationState::new::<State>(&dh);
            let shm = ShmState::new::<State>(&dh, vec![]);
            let mut dmabuf = DmabufState::new();
            let dmabuf_global = gpu_buffers(&dh, &mut dmabuf);
            let outputs = OutputManagerState::new_with_xdg_output::<State>(&dh);
            let data_device = DataDeviceState::new::<State>(&dh);
            let cursor_shape = CursorShapeManagerState::new::<State>(&dh);
            let viewporter = ViewporterState::new::<State>(&dh);
            let mut seat_state = SeatState::new();
            let mut seat = seat_state.new_wl_seat(&dh, "blackhole");
            let k = keyboard_setup(&niri_config());
            let xkb = XkbConfig {
                rules: &k.rules,
                model: &k.model,
                layout: &k.layout,
                variant: &k.variant,
                options: k.options.clone(),
            };
            let keyboard = match seat.add_keyboard(xkb, k.repeat_delay, k.repeat_rate) {
                Ok(kb) => kb,
                Err(e) => {
                    eprintln!("blackhole: the desktop's keyboard layout did not load ({e:?}), using the default");
                    seat.add_keyboard(XkbConfig::default(), k.repeat_delay, k.repeat_rate)
                        .map_err(|e| format!("keyboard: {e:?}"))?
                }
            };
            let pointer = seat.add_pointer();
            let output = Output::new(
                "blackhole".into(),
                PhysicalProperties {
                    // About 96 dpi.
                    size: (271, 191).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Black hole".into(),
                    model: "Inside".into(),
                },
            );
            let _ = output.create_global::<State>(&dh);
            // The screen programs are told of: a window's size, as each fills it.
            let mode = OutputMode { size: WINDOW_SIZE.into(), refresh: 60_000 };
            output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Integer(1)), Some((0, 0).into()));
            output.set_preferred(mode);
            Ok(State {
                dh,
                signal,
                compositor,
                xdg,
                _decorations: decorations,
                shm,
                dmabuf,
                _dmabuf_global: dmabuf_global,
                handle,
                _outputs: outputs,
                seat_state,
                data_device,
                _cursor_shape: cursor_shape,
                _viewporter: viewporter,
                x11: None,
                x11_watches: Vec::new(),
                socket_name: String::new(),
                seat,
                keyboard,
                pointer,
                output,
                popups: PopupManager::default(),
                apps: Vec::new(),
                next_id: 1,
                events,
                pictures,
                fonts,
                start: Instant::now(),
                focus: None,
                location: (0.0, 0.0).into(),
                cursor: None,
                hidden: Vec::new(),
            })
        }

        fn now(&self) -> u32 {
            self.start.elapsed().as_millis() as u32
        }

        fn tell(&self, e: FromInside) {
            let _ = self.events.send(e);
        }

        fn handle(&mut self, msg: ToInside) {
            let time = self.now();
            let pointer = self.pointer.clone();
            match msg {
                ToInside::Pointer { app, x, y } => {
                    let Some(a) = self.apps.iter().find(|a| a.id == app && a.mapped) else {
                        return self.handle(ToInside::Leave);
                    };
                    let geo = a.window.geometry();
                    let at: Point<f64, Logical> = (x + geo.loc.x as f64, y + geo.loc.y as f64).into();
                    let under = a
                        .window
                        .surface_under(at, WindowSurfaceType::ALL)
                        .map(|(s, loc)| (Focus(s), loc.to_f64()));
                    self.location = at;
                    let event = MotionEvent { location: at, serial: SERIAL_COUNTER.next_serial(), time };
                    pointer.motion(self, under, &event);
                    pointer.frame(self);
                }
                ToInside::Leave => {
                    let event = MotionEvent { location: self.location, serial: SERIAL_COUNTER.next_serial(), time };
                    pointer.motion(self, None, &event);
                    pointer.frame(self);
                }
                ToInside::Button { button, pressed } => {
                    let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
                    let event = ButtonEvent { serial: SERIAL_COUNTER.next_serial(), time, button, state };
                    pointer.button(self, &event);
                    pointer.frame(self);
                }
                ToInside::Scroll { dx, dy, steps, finger } => {
                    let mut frame =
                        AxisFrame::new(time).source(if finger { AxisSource::Finger } else { AxisSource::Wheel });
                    for (axis, amount, step) in [
                        (Axis::Horizontal, dx, steps.map(|s| s.0)),
                        (Axis::Vertical, dy, steps.map(|s| s.1)),
                    ] {
                        if amount != 0.0 {
                            frame = frame.value(axis, amount);
                            if let Some(s) = step.filter(|s| *s != 0) {
                                frame = frame.v120(axis, s);
                            }
                        }
                    }
                    pointer.axis(self, frame);
                    pointer.frame(self);
                }
                ToInside::Key { code, pressed } => {
                    let state = if pressed { KeyState::Pressed } else { KeyState::Released };
                    let keyboard = self.keyboard.clone();
                    // xkb key codes are the Linux ones plus 8.
                    keyboard.input::<(), _>(
                        self,
                        Keycode::new(code + 8),
                        state,
                        SERIAL_COUNTER.next_serial(),
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                }
                ToInside::Focus(app) => self.set_focus(app),
                ToInside::Close(app) => {
                    if let Some(t) = self.apps.iter().find(|a| a.id == app).and_then(|a| a.window.toplevel()) {
                        t.send_close();
                    }
                }
                ToInside::Frame { hidden } => {
                    self.hidden = hidden;
                    self.draw();
                }
            }
        }

        /// Gives the keyboard to window `app` (or to none).
        fn set_focus(&mut self, app: Option<u32>) {
            let target = app
                .and_then(|id| self.apps.iter().find(|a| a.id == id && a.mapped))
                .map(|a| Focus(a.surface().clone()));
            let app = if target.is_some() { app } else { None };
            if app.is_some() && app != self.focus {
                self.sync_layout();
            }
            self.focus = app;
            // Menus close when their window loses the keyboard, as on a desktop.
            let mut dismissed = false;
            for a in &mut self.apps {
                if Some(a.id) != app {
                    let surface = a.surface().clone();
                    let popups: Vec<PopupKind> = PopupManager::popups_for_surface(&surface).map(|(p, _)| p).collect();
                    for p in &popups {
                        let _ = PopupManager::dismiss_popup(&surface, p);
                        a.dirty = true;
                        dismissed = true;
                    }
                }
            }
            let keyboard = self.keyboard.clone();
            if dismissed {
                // A menu's grab would keep the keyboard (and pointer) until
                // its program is done with it.
                let pointer = self.pointer.clone();
                if keyboard.is_grabbed() {
                    keyboard.unset_grab(self);
                }
                if pointer.is_grabbed() {
                    let time = self.now();
                    pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
                }
            }
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
            for a in &mut self.apps {
                let on = Some(a.id) == app;
                if a.window.set_activated(on) {
                    if let Some(t) = a.window.toplevel().filter(|t| t.is_initial_configure_sent()) {
                        t.send_pending_configure();
                    }
                    a.dirty = true;
                }
            }
        }

        /// The keyboard layout the desktop has now (niri can switch between
        /// several), so that typing comes out the same.
        fn sync_layout(&mut self) {
            if std::env::var_os("NIRI_SOCKET").is_none() {
                return;
            }
            let mut cmd = Command::new("niri");
            cmd.args(["msg", "-j", "keyboard-layouts"]);
            let Some((true, out)) = crate::capture::run(&mut cmd, Duration::from_millis(500)) else { return };
            let Some(idx) = serde_json::from_slice::<serde_json::Value>(&out).ok().and_then(|v| v["current_idx"].as_u64())
            else {
                return;
            };
            let keyboard = self.keyboard.clone();
            keyboard.with_xkb_state(self, |mut ctx| ctx.set_layout(Layout(idx as u32)));
        }

        /// Takes pictures of the windows that have changed, and lets the
        /// programs draw again.
        /// An X11 program has connected: xwayland-satellite serves the
        /// display from now on.
        fn serve_x11(&mut self) {
            let name = self.socket_name.clone();
            if let Some(Err(e)) = self.x11.as_mut().map(|x| x.start(&name)) {
                eprintln!("blackhole: {e}");
            }
        }

        fn draw(&mut self) {
            let mut ready = Vec::new();
            for a in &mut self.apps {
                if a.mapped && a.dirty {
                    a.dirty = false;
                    let t0 = Instant::now();
                    if let Some(p) = a.picture(&self.fonts, self.focus == Some(a.id)) {
                        PICTURE_MICROS.store(t0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                        ready.push((a.id, p));
                    }
                }
            }
            if !ready.is_empty() {
                if let Ok(mut map) = self.pictures.lock() {
                    map.extend(ready);
                }
            }
            let time = self.start.elapsed();
            let output = &self.output;
            for a in &self.apps {
                // Windows fallen into the hole draw once a second.
                let shown = !self.hidden.contains(&a.id);
                a.window.send_frame(output, time, Some(Duration::from_secs(1)), |_, _| shown.then(|| output.clone()));
            }
            self.popups.cleanup();
        }

        fn app_of(&mut self, surface: &WlSurface) -> Option<&mut App> {
            self.apps.iter_mut().find(|a| a.surface() == surface)
        }

        /// A window's surface tree has a new state.
        fn committed(&mut self, root: &WlSurface) {
            let Some(app) = self.apps.iter_mut().find(|a| a.surface() == root) else { return };
            app.window.on_commit();
            let Some(toplevel) = app.window.toplevel().cloned() else { return };
            if !toplevel.is_initial_configure_sent() {
                // Its size limits are known by now.
                shape(&toplevel);
                toplevel.send_configure();
                return;
            }
            app.dirty = true;
            let has_buffer = with_states(root, |s| {
                s.data_map
                    .get::<RendererSurfaceStateUserData>()
                    .is_some_and(|d| d.lock().is_ok_and(|d| d.buffer().is_some()))
            });
            let id = app.id;
            if has_buffer && !app.mapped {
                app.mapped = true;
                let (title, app_id) = titles(root);
                app.title = title.clone();
                app.app_id = app_id.clone();
                let parent = toplevel.parent().and_then(|p| self.apps.iter().find(|a| a.surface() == &p).map(|a| a.id));
                self.tell(FromInside::Opened { app: id, title, app_id, parent });
            } else if !has_buffer && app.mapped {
                app.mapped = false;
                self.forget(id);
                self.tell(FromInside::Closed { app: id });
            }
        }

        /// A window is gone (or hidden by its program).
        fn forget(&mut self, id: u32) {
            if let Ok(mut map) = self.pictures.lock() {
                map.remove(&id);
            }
            if self.focus == Some(id) {
                self.focus = None;
            }
        }

        /// Tells every surface of a tree that it is on the output (once).
        fn enter_output(&self, surface: &WlSurface) {
            let output = self.output.clone();
            with_surface_tree_upward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |s, states, _| {
                    if states.data_map.insert_if_missing(|| OnOutput) {
                        output.enter(s);
                    }
                },
                |_, _, _| true,
            );
        }

        /// Places a popup within its window: it is drawn on its panel.
        fn place_popup(&self, popup: &PopupSurface, positioner: PositionerState) {
            let kind = PopupKind::Xdg(popup.clone());
            let Ok(root) = find_popup_root_surface(&kind) else { return };
            let Some(app) = self.apps.iter().find(|a| a.surface() == &root) else { return };
            let mut target = Rectangle::from_size(app.window.geometry().size);
            target.loc -= get_popup_toplevel_coords(&kind);
            popup.with_pending_state(|s| s.geometry = positioner.get_unconstrained_geometry(target));
        }

        fn retitled(&mut self, surface: &ToplevelSurface) {
            let (title, app_id) = titles(surface.wl_surface());
            let Some(app) = self.app_of(surface.wl_surface()) else { return };
            if app.title == title && app.app_id == app_id {
                return;
            }
            app.title = title.clone();
            app.app_id = app_id.clone();
            app.dirty = true;
            if app.mapped {
                let id = app.id;
                self.tell(FromInside::Retitled { app: id, title, app_id });
            }
        }
    }

    /// Sets a window's size to come. Dialogs choose their own; other windows
    /// fill the screen they are told of (the size a panel shows well), as
    /// maximized ones: programs take that size as it is, whatever they asked
    /// for (and drop their shadows).
    fn shape(toplevel: &ToplevelSurface) {
        if toplevel.parent().is_some() {
            return;
        }
        let size = window_size(toplevel.wl_surface());
        toplevel.with_pending_state(|s| {
            s.size = Some(size);
            s.states.set(ToplevelState::Maximized);
            s.states.unset(ToplevelState::Fullscreen);
        });
    }

    /// Answers a program's request to change its window's state: it stays as
    /// it is. (Before its first commit the answer waits for that.)
    fn keep_shape(toplevel: &ToplevelSurface) {
        shape(toplevel);
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    /// A window's title and app id.
    fn titles(surface: &WlSurface) -> (String, String) {
        with_states(surface, |s| {
            s.data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok().map(|d| (d.title.clone().unwrap_or_default(), d.app_id.clone().unwrap_or_default())))
                .unwrap_or_default()
        })
    }

    /// The size to ask a window for: WINDOW_SIZE within its limits, and
    /// within what a panel shows.
    fn window_size(surface: &WlSurface) -> smithay::utils::Size<i32, Logical> {
        let (min, max) = with_states(surface, |s| {
            let mut cached = s.cached_state.get::<SurfaceCachedState>();
            let c = cached.current();
            (c.min_size, c.max_size)
        });
        let fit = |want: i32, lo: i32, hi: i32, limit: u32| {
            let mut v = want.max(lo);
            if hi > 0 {
                v = v.min(hi);
            }
            v.min(limit as i32).max(1)
        };
        (
            fit(WINDOW_SIZE.0, min.w, max.w, MAX_CONTENT.0),
            fit(WINDOW_SIZE.1, min.h, max.h, MAX_CONTENT.1),
        )
            .into()
    }

    impl CompositorHandler for State {
        fn compositor_state(&mut self) -> &mut CompositorState {
            &mut self.compositor
        }

        fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
            &client.get_data::<ClientState>().expect("our clients have our data").compositor_state
        }

        /// A commit with a buffer the GPU draws into waits until it is done.
        fn new_surface(&mut self, surface: &WlSurface) {
            add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
                let dmabuf = with_states(surface, |states| {
                    match states.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref() {
                        Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).ok().cloned(),
                        _ => None,
                    }
                });
                let Some(dmabuf) = dmabuf else { return };
                let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) else { return };
                let Some(client) = surface.client() else { return };
                let ready = state.handle.insert_source(source, move |_, _, state| {
                    let dh = state.dh.clone();
                    state.client_compositor_state(&client).blocker_cleared(state, &dh);
                    Ok(())
                });
                if ready.is_ok() {
                    add_blocker(surface, blocker);
                }
            });
        }

        fn commit(&mut self, surface: &WlSurface) {
            on_commit_buffer_handler::<Self>(surface);
            if !is_sync_subsurface(surface) {
                self.enter_output(surface);
                let mut root = surface.clone();
                while let Some(parent) = get_parent(&root) {
                    root = parent;
                }
                self.committed(&root);
            }
            self.popups.commit(surface);
            if let Some(popup) = self.popups.find_popup(surface) {
                if let PopupKind::Xdg(xdg) = &popup {
                    if !xdg.is_initial_configure_sent() {
                        let _ = xdg.send_configure();
                    }
                }
                if let Ok(root) = find_popup_root_surface(&popup) {
                    if let Some(app) = self.app_of(&root) {
                        app.dirty = true;
                    }
                }
            }
        }
    }

    impl BufferHandler for State {
        fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
    }

    impl ShmHandler for State {
        fn shm_state(&self) -> &ShmState {
            &self.shm
        }
    }

    impl DmabufHandler for State {
        fn dmabuf_state(&mut self) -> &mut DmabufState {
            &mut self.dmabuf
        }

        /// Takes buffers it can read: one plane, linear, in a format offered,
        /// and one that maps.
        fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
            let format = dmabuf.format();
            let fits = dmabuf.num_planes() == 1
                && format.modifier == Modifier::Linear
                && GPU_FORMATS.contains(&format.code)
                && dmabuf.map_plane(0, DmabufMappingMode::READ).is_ok();
            if fits {
                GPU_BUFFERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let _ = notifier.successful::<State>();
            } else {
                notifier.failed();
            }
        }
    }

    impl XdgShellHandler for State {
        fn xdg_shell_state(&mut self) -> &mut XdgShellState {
            &mut self.xdg
        }

        fn new_toplevel(&mut self, surface: ToplevelSurface) {
            let id = self.next_id;
            self.next_id += 1;
            self.apps.push(App {
                id,
                window: Window::new_wayland_window(surface),
                mapped: false,
                dirty: false,
                title: String::new(),
                app_id: String::new(),
                bar: None,
            });
        }

        fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
            let Some(i) = self.apps.iter().position(|a| a.surface() == surface.wl_surface()) else { return };
            let app = self.apps.remove(i);
            self.forget(app.id);
            if app.mapped {
                self.tell(FromInside::Closed { app: app.id });
            }
        }

        fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
            self.place_popup(&surface, positioner);
            let _ = self.popups.track_popup(PopupKind::Xdg(surface));
        }

        fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
            self.place_popup(&surface, positioner);
            surface.send_repositioned(token);
        }

        fn popup_destroyed(&mut self, _surface: PopupSurface) {
            // Its window is drawn again without it.
            for a in &mut self.apps {
                a.dirty = true;
            }
        }

        fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, serial: Serial) {
            // A menu takes the keyboard and pointer until it is done with.
            let kind = PopupKind::Xdg(surface);
            let Ok(root) = find_popup_root_surface(&kind) else { return };
            let seat = self.seat.clone();
            let Ok(mut grab) = self.popups.grab_popup(Focus(root), kind, &seat, serial) else { return };
            let keyboard = self.keyboard.clone();
            let pointer = self.pointer.clone();
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial) || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, GrabFocus::Keep);
        }

        fn title_changed(&mut self, surface: ToplevelSurface) {
            self.retitled(&surface);
        }

        // Windows keep the shape a panel gives them.
        fn maximize_request(&mut self, surface: ToplevelSurface) {
            keep_shape(&surface);
        }

        fn unmaximize_request(&mut self, surface: ToplevelSurface) {
            keep_shape(&surface);
        }

        fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
            keep_shape(&surface);
        }

        fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
            keep_shape(&surface);
        }

        fn app_id_changed(&mut self, surface: ToplevelSurface) {
            self.retitled(&surface);
        }
    }

    impl XdgDecorationHandler for State {
        // The panel draws the title bar: programs need not draw their own.
        fn new_decoration(&mut self, toplevel: ToplevelSurface) {
            toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }

        fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
            self.new_decoration(toplevel);
        }

        fn unset_mode(&mut self, toplevel: ToplevelSurface) {
            self.new_decoration(toplevel);
        }
    }

    impl SeatHandler for State {
        type KeyboardFocus = Focus;
        type PointerFocus = Focus;
        type TouchFocus = WlSurface;

        fn seat_state(&mut self) -> &mut SeatState<State> {
            &mut self.seat_state
        }

        fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Focus>) {
            // Copy and paste goes with the keyboard.
            let client = focused.and_then(|f| self.dh.get_client(f.0.id()).ok());
            set_data_device_focus(&self.dh, seat, client);
        }

        fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
            let icon = match image {
                CursorImageStatus::Hidden => None,
                CursorImageStatus::Named(icon) => Some(icon),
                // A pointer the program draws itself: the plain one instead.
                CursorImageStatus::Surface(_) => Some(CursorIcon::Default),
            };
            if self.cursor != Some(icon) {
                self.cursor = Some(icon);
                self.tell(FromInside::Cursor(icon));
            }
        }
    }

    impl TabletSeatHandler for State {}

    impl SelectionHandler for State {
        type SelectionUserData = ();
    }

    impl DataDeviceHandler for State {
        fn data_device_state(&self) -> &DataDeviceState {
            &self.data_device
        }
    }

    impl ClientDndGrabHandler for State {}
    impl ServerDndGrabHandler for State {}
    impl OutputHandler for State {}

    delegate_compositor!(State);
    delegate_shm!(State);
    delegate_dmabuf!(State);
    delegate_viewporter!(State);
    delegate_seat!(State);
    delegate_data_device!(State);
    delegate_output!(State);
    delegate_xdg_shell!(State);
    delegate_xdg_decoration!(State);
    delegate_cursor_shape!(State);
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_keyboard_is_set_up_as_in_niri() {
        let config = r#"
            input {
                keyboard {
                    xkb {
                        layout "us,bg"
                        variant ",phonetic"
                        // model "pc105"
                        options "grp:alt_shift_toggle"
                    }
                    repeat-delay 300
                    /-repeat-rate 50
                }
                touchpad { tap; }
            }
            /-input { keyboard { xkb { layout "de"; } } }
            binds { Mod+T { spawn "kitty"; } }
        "#;
        let k = keyboard_setup(config);
        assert_eq!(k.layout, "us,bg");
        assert_eq!(k.variant, ",phonetic");
        assert_eq!(k.options.as_deref(), Some("grp:alt_shift_toggle"));
        assert_eq!(k.model, "");
        assert_eq!((k.repeat_delay, k.repeat_rate), (300, 25));
        assert_eq!(keyboard_setup(""), KeyboardSetup::default());
        // On one line, as KDL allows.
        let k = keyboard_setup(r#"input { keyboard { xkb { layout "fr"; variant "azerty"; }; }; }"#);
        assert_eq!((k.layout.as_str(), k.variant.as_str()), ("fr", "azerty"));
    }

    /// A 2×2 buffer of 32-bit pixels (B, G, R, A in memory).
    fn buffer(px: [[u8; 4]; 4]) -> Vec<u8> {
        px.concat()
    }

    #[test]
    fn buffers_are_copied_and_clipped() {
        let src = buffer([[1, 2, 3, 9], [4, 5, 6, 9], [7, 8, 9, 9], [10, 11, 12, 9]]);
        let mut dst = vec![0u8; 3 * 3 * 4];
        // XRGB, one pixel off the left edge: its right column lands at x 0.
        blit(&mut dst, (3, 3), (-1, 1), (2, 2), (0.0, 0.0, 2.0, 2.0), &src, (2, 2, 8, 0), false, false, 1);
        let at = |x: usize, y: usize| &dst[(y * 3 + x) * 4..(y * 3 + x) * 4 + 4];
        assert_eq!(at(0, 1), &[6, 5, 4, 255]);
        assert_eq!(at(0, 2), &[12, 11, 10, 255]);
        assert_eq!(at(1, 1), &[0, 0, 0, 0]);
        assert_eq!(at(0, 0), &[0, 0, 0, 0]);
    }

    /// Buffers with red first in memory (ABGR8888, from the GPU) come out
    /// the same as those with blue first, scaled or not.
    #[test]
    fn red_first_buffers_keep_their_colours() {
        let bgra = [10u8, 20, 30, 255, 40, 50, 60, 255];
        let rgba = [30u8, 20, 10, 255, 60, 50, 40, 255];
        for scale in [1, 2] {
            let (w, stride) = (2 * scale, 8 * scale);
            let rows = |px: &[u8]| -> Vec<u8> { px.chunks(4).flat_map(|p| std::iter::repeat_n(p, scale as usize)).flatten().copied().collect::<Vec<u8>>().repeat(scale as usize) };
            let (a, b) = (rows(&bgra), rows(&rgba));
            let mut one = vec![0u8; 2 * 4];
            let mut two = vec![0u8; 2 * 4];
            blit(&mut one, (2, 1), (0, 0), (2, 1), (0.0, 0.0, 2.0, 1.0), &a, (w, scale, stride, 0), false, false, scale);
            blit(&mut two, (2, 1), (0, 0), (2, 1), (0.0, 0.0, 2.0, 1.0), &b, (w, scale, stride, 0), false, true, scale);
            assert_eq!(one, vec![30, 20, 10, 255, 60, 50, 40, 255], "scale {scale}");
            assert_eq!(one, two, "scale {scale}");
        }
    }

    #[test]
    fn translucent_pixels_are_blended_over() {
        // Premultiplied half-transparent white over 200 grey; and a clear one.
        let src = buffer([[128, 128, 128, 128], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]);
        let mut dst = vec![200u8; 2 * 2 * 4];
        blit(&mut dst, (2, 2), (0, 0), (2, 2), (0.0, 0.0, 2.0, 2.0), &src, (2, 2, 8, 0), true, false, 1);
        assert_eq!(&dst[0..3], &[228, 228, 228]);
        assert_eq!(&dst[4..8], &[200, 200, 200, 200]);
    }

    #[test]
    fn a_buffer_at_twice_the_scale_is_shown_at_its_logical_size() {
        // 4×2 pixels at scale 2: 2×1 logical. Each logical pixel shows the
        // buffer pixel at the middle of its 2×2 block: row 1, columns 1, 3.
        let src: Vec<u8> = (0..8u8).flat_map(|i| [i, i, i, 255]).collect();
        let mut dst = vec![0u8; 2 * 4];
        blit(&mut dst, (2, 1), (0, 0), (2, 1), (0.0, 0.0, 2.0, 1.0), &src, (4, 2, 16, 0), false, false, 2);
        assert_eq!(dst[0], 5);
        assert_eq!(dst[4], 7);
    }

    /// The Linux key code (and whether Shift is needed) of a character, for
    /// typing in tests on a US layout.
    fn code_of(ch: char) -> Option<(u32, bool)> {
        let lower = "qwertyuiop";
        let middle = "asdfghjkl";
        let bottom = "zxcvbnm";
        let c = ch.to_ascii_lowercase();
        let shift = ch.is_ascii_uppercase();
        let found = lower.find(c).map(|i| 16 + i as u32)
            .or_else(|| middle.find(c).map(|i| 30 + i as u32))
            .or_else(|| bottom.find(c).map(|i| 44 + i as u32));
        if let Some(code) = found {
            return Some((code, shift));
        }
        Some(match ch {
            '1'..='9' => (2 + (ch as u32 - '1' as u32), false),
            '0' => (11, false),
            ' ' => (57, false),
            '\n' => (28, false),
            '-' => (12, false),
            '.' => (52, false),
            '/' => (53, false),
            ':' => (39, true),
            _ => return None,
        })
    }

    pub(crate) fn type_text(inside: &Inside, text: &str) {
        for ch in text.chars() {
            let Some((code, shift)) = code_of(ch) else { continue };
            if shift {
                inside.send(ToInside::Key { code: 42, pressed: true });
            }
            inside.send(ToInside::Key { code, pressed: true });
            inside.send(ToInside::Key { code, pressed: false });
            if shift {
                inside.send(ToInside::Key { code: 42, pressed: false });
            }
        }
    }

    /// Keeps frames coming (as the app does) until `f` finds what it waits
    /// for, or `secs` pass.
    pub(crate) fn wait_for<T>(inside: &Inside, secs: f64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
        let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
        while std::time::Instant::now() < end {
            inside.send(ToInside::Frame { hidden: Vec::new() });
            if let Some(t) = f() {
                return Some(t);
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        None
    }

    pub(crate) fn save(p: &Picture, path: &std::path::Path) {
        image::save_buffer(path, &p.rgba, p.width, p.height, image::ExtendedColorType::Rgba8).unwrap();
        println!("saved {}", path.display());
    }

    /// Programs of each kind installed here, started inside one after
    /// another, each with no network, a home and runtime folder of its own
    /// and a private session bus (so none reaches the desktop, your files or
    /// the internet): which open a window, and what it shows. Pick with
    /// BLACKHOLE_TEST_PROGRAMS="name=command;...":
    /// cargo test --release -- --ignored --nocapture --test-threads=1 programs_run_inside
    #[test]
    #[ignore]
    fn programs_run_inside() {
        use std::os::unix::fs::PermissionsExt;
        const MIX: &str = "calculator=gnome-calculator;text-editor=gnome-text-editor;characters=gnome-characters;\
            maps=/usr/share/gnome-maps/org.gnome.Maps;thunar=thunar;qt-system-monitor=plasma-systemmonitor;\
            mpv=mpv --idle=yes --force-window=yes;\
            vscode=/usr/share/code/code --user-data-dir=$HOME/code --extensions-dir=$HOME/ext --disable-extensions --password-store=basic;\
            xeyes=xeyes;glxgears=glxgears";
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let list = std::env::var("BLACKHOLE_TEST_PROGRAMS")
            .ok()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| MIX.split_whitespace().collect::<Vec<_>>().join(" "));
        let inside = Inside::start(Arc::new(Fonts::load())).unwrap();
        let runtime = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("a runtime folder"));
        let mut report = Vec::new();
        for entry in list.split(';').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, command) = entry.split_once('=').expect("name=command");
            let dir = std::env::temp_dir().join(format!("blackhole-program-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["home", "cache", "config", "share", "state", "run"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
            let log = std::fs::File::create(out.join(format!("program-{name}.log"))).unwrap();
            let mut child = inside
                .command("unshare")
                .args(["--user", "--map-current-user", "--net", "--pid", "--fork", "--kill-child", "--"])
                .args(["dbus-run-session", "--", "sh", "-c", &format!("exec {command}")])
                .env("WAYLAND_DISPLAY", runtime.join(inside.socket()))
                .env("XDG_RUNTIME_DIR", dir.join("run"))
                .env("HOME", dir.join("home"))
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .env("XDG_CONFIG_HOME", dir.join("config"))
                .env("XDG_DATA_HOME", dir.join("share"))
                .env("XDG_STATE_HOME", dir.join("state"))
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap();
            let t0 = std::time::Instant::now();
            let opened = wait_for(&inside, 25.0, || {
                inside.events().into_iter().find_map(|e| match e {
                    FromInside::Opened { app, parent: None, app_id, .. } => Some((app, app_id)),
                    _ => None,
                })
            });
            let result = match opened {
                None => "NO WINDOW".to_string(),
                Some((app, app_id)) => {
                    let after = t0.elapsed().as_secs_f64();
                    match latest(&inside, app, 4.0) {
                        None => format!("a window ({app_id}) after {after:.1}s, but NO PICTURE"),
                        Some(p) => {
                            save(&p, &out.join(format!("program-{name}.png")));
                            let content = &p.rgba[p.width as usize * art::TITLE_BAR as usize * 4..];
                            let colours: std::collections::HashSet<[u8; 3]> =
                                content.chunks(4).step_by(7).map(|c| [c[0], c[1], c[2]]).collect();
                            format!("a window ({app_id}) after {after:.1}s, {}x{}, {} colours", p.width, p.height, colours.len())
                        }
                    }
                }
            };
            let _ = child.kill();
            let _ = child.wait();
            wait_for(&inside, 0.5, || None::<()>);
            let _ = inside.events();
            let _ = std::fs::remove_dir_all(&dir);
            println!("{name}: {result}");
            report.push(format!("{name}: {result}"));
        }
        println!("\n{}", report.join("\n"));
    }

    /// Programs that draw with the GPU do so inside, into buffers the black
    /// hole reads (a GL demo, and kitty), and what they draw shows:
    /// cargo test --release -- --ignored --nocapture --test-threads=1 gpu_programs_run_inside
    #[test]
    #[ignore]
    fn gpu_programs_run_inside() {
        use std::sync::atomic::Ordering;
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let inside = Inside::start(Arc::new(Fonts::load())).unwrap();
        for (program, args) in [("es2gears_wayland", vec![]), ("kitty", vec!["--config", "NONE", "sh"])] {
            let before = super::imp::GPU_BUFFERS.load(Ordering::Relaxed);
            let mut child = inside
                .command(program)
                .args(&args)
                .env("PS1", "$ ")
                .env("ENV", "/dev/null")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let id = wait_for(&inside, 20.0, || {
                inside.events().into_iter().find_map(|e| match e {
                    FromInside::Opened { app, .. } => Some(app),
                    _ => None,
                })
            })
            .unwrap_or_else(|| panic!("{program} opened no window"));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let mut last = None;
            let mut times = Vec::new();
            wait_for(&inside, 3.0, || {
                for (a, p) in inside.take_pictures() {
                    if a == id {
                        times.push(super::imp::PICTURE_MICROS.load(Ordering::Relaxed));
                        last = Some(p);
                    }
                }
                None::<()>
            });
            let gpu = super::imp::GPU_BUFFERS.load(Ordering::Relaxed) - before;
            // Its processor time so far (all its threads), in clock ticks.
            let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap_or_default();
            let fields: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_whitespace().collect();
            let ticks: u64 = fields.get(11..13).map_or(0, |f| f.iter().filter_map(|t| t.parse::<u64>().ok()).sum());
            println!("{program}: {:.2} s of processor time", ticks as f64 / 100.0);
            let p = last.unwrap_or_else(|| panic!("{program} showed no picture"));
            save(&p, &out.join(format!("inside-gpu-{program}.png")));
            times.sort();
            let lit = p.rgba.chunks(4).filter(|c| c[0] > 40 || c[1] > 40 || c[2] > 40).count();
            println!(
                "{program}: {gpu} GPU buffers, {}x{} picture, {} pictures in 3 s, made in {:?} µs (median), {lit} lit pixels",
                p.width,
                p.height,
                times.len(),
                times.get(times.len() / 2)
            );
            let _ = child.kill();
            let _ = child.wait();
            if std::env::var_os("BLACKHOLE_NO_GPU_BUFFERS").is_none() {
                assert!(gpu > 0, "{program} drew with the GPU");
            }
            assert!(lit > 1000, "{program}'s picture shows something");
        }
    }

    /// Runs real terminals inside (nothing shows on the desktop), types a
    /// command in each, and saves what they showed before and after:
    /// cargo test --release -- --ignored --nocapture --test-threads=1 terminals_run_inside
    /// (pictures go to $BLACKHOLE_TEST_OUT, or the temp folder).
    #[test]
    #[ignore]
    fn terminals_run_inside() {
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let fonts = Arc::new(Fonts::load());
        let inside = Inside::start(fonts).unwrap();
        println!("socket {}, X11 display {:?}", inside.socket(), inside.x11_display());
        // xterm knows only X11: it runs on the display inside.
        let xterm = inside.x11_display().is_some().then_some(("xterm", &["-e", "sh"][..]));
        for (term, args) in [("foot", &["sh"][..]), ("kitty", &["sh"][..])].into_iter().chain(xterm) {
            let mut child = inside
                .command(term)
                .args(args)
                .env("PS1", "$ ")
                .env("ENV", "/dev/null")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let t0 = std::time::Instant::now();
            let mut events = Vec::new();
            let opened = wait_for(&inside, 15.0, || {
                events.extend(inside.events());
                events.iter().find_map(|e| match e {
                    FromInside::Opened { app, title, app_id, .. } => Some((*app, title.clone(), app_id.clone())),
                    _ => None,
                })
            })
            .unwrap_or_else(|| panic!("{term} did not open a window: {events:?}"));
            println!("{term}: opened {opened:?} after {:.2}s", t0.elapsed().as_secs_f64());
            let id = opened.0;
            // Its first full picture (once the shell's prompt is up).
            std::thread::sleep(std::time::Duration::from_millis(800));
            let first = wait_for(&inside, 5.0, || inside.take_pictures().into_iter().find(|(a, _)| *a == id).map(|(_, p)| p));
            let first = first.expect("a picture");
            println!("{term}: picture {}x{}", first.width, first.height);
            assert!(first.width >= 600 && first.height >= 400, "a window of the size asked for");
            save(&first, &out.join(format!("inside-{term}-1.png")));

            inside.send(ToInside::Focus(Some(id)));
            type_text(&inside, "echo Inside the black hole\n");
            std::thread::sleep(std::time::Duration::from_millis(700));
            let mut last = None;
            wait_for(&inside, 2.0, || {
                for (a, p) in inside.take_pictures() {
                    if a == id {
                        last = Some(p);
                    }
                }
                None::<()>
            });
            let second = last.expect("a new picture after typing");
            save(&second, &out.join(format!("inside-{term}-2.png")));
            let changed = first.rgba.iter().zip(&second.rgba).filter(|(a, b)| a != b).count();
            println!("{term}: {changed} bytes changed after typing");
            assert!(changed > 1000, "typing showed in the window");

            // The program closes its own window: the app is told.
            type_text(&inside, "exit\n");
            let closed = wait_for(&inside, 5.0, || {
                inside.events().into_iter().find(|e| *e == FromInside::Closed { app: id })
            });
            assert!(closed.is_some(), "{term} closed");
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The latest picture of window `id` within `secs` (frames keep coming).
    /// GPU buffers taken in so far, by any compositor in this process.
    pub(crate) fn gpu_buffers() -> usize {
        super::imp::GPU_BUFFERS.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn latest(inside: &Inside, id: u32, secs: f64) -> Option<Picture> {
        let mut last = None;
        wait_for(&inside, secs, || {
            for (a, p) in inside.take_pictures() {
                if a == id {
                    last = Some(p);
                }
            }
            None::<()>
        });
        last
    }

    fn differ(a: &Picture, b: &Picture) -> usize {
        a.rgba.iter().zip(&b.rgba).filter(|(x, y)| x != y).count() + a.rgba.len().abs_diff(b.rgba.len())
    }

    /// As `differ`, from row `y` of the picture down (above it, title bars
    /// and toolbars grey out when their window loses the keyboard).
    fn differs_below(a: &Picture, b: &Picture, y: u32) -> usize {
        let skip = (a.width * y * 4) as usize;
        a.rgba.iter().zip(&b.rgba).skip(skip).filter(|(x, y)| x != y).count() + a.rgba.len().abs_diff(b.rgba.len())
    }

    /// Firefox inside, with a fresh profile of its own (yours is not
    /// touched): typing a web address, a right-click menu, Escape:
    /// cargo test --release -- --ignored --nocapture --test-threads=1 firefox_runs_inside
    #[test]
    #[ignore]
    fn firefox_runs_inside() {
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        // A home of its own, and no session bus: it cannot reach a Firefox
        // running on the desktop, or touch your files.
        let dir = std::env::temp_dir().join(format!("blackhole-firefox-{}", std::process::id()));
        let profile = dir.join("profile");
        for sub in ["profile", "home", "cache", "config", "share"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let fonts = Arc::new(Fonts::load());
        let inside = Inside::start(fonts).unwrap();
        let mut child = inside
            .command("firefox")
            .args(["--no-remote", "--profile"])
            .arg(&profile)
            .arg("about:blank")
            .env("HOME", dir.join("home"))
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("share"))
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("no-bus").display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let t0 = std::time::Instant::now();
        let mut events = Vec::new();
        let id = wait_for(&inside, 60.0, || {
            events.extend(inside.events());
            events.iter().find_map(|e| match e {
                FromInside::Opened { app, parent: None, .. } => Some(*app),
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("Firefox did not open a window: {events:?}"));
        println!("Firefox opened after {:.1}s; events {events:?}", t0.elapsed().as_secs_f64());
        let first = latest(&inside, id, 6.0).expect("a picture");
        let gpu = super::imp::GPU_BUFFERS.load(std::sync::atomic::Ordering::Relaxed);
        println!("Firefox drew into {gpu} GPU buffers");
        println!("picture {}x{}", first.width, first.height);
        save(&first, &out.join("inside-firefox-1.png"));

        // Ctrl+L, an address, Enter.
        inside.send(ToInside::Focus(Some(id)));
        std::thread::sleep(std::time::Duration::from_millis(300));
        inside.send(ToInside::Key { code: 29, pressed: true });
        inside.send(ToInside::Key { code: 38, pressed: true });
        inside.send(ToInside::Key { code: 38, pressed: false });
        inside.send(ToInside::Key { code: 29, pressed: false });
        std::thread::sleep(std::time::Duration::from_millis(300));
        type_text(&inside, "about:robots\n");
        let robots = latest(&inside, id, 5.0).expect("a picture after typing");
        save(&robots, &out.join("inside-firefox-2.png"));
        let changed = differ(&first, &robots);
        println!("{changed} bytes changed after typing an address");
        assert!(changed > 10_000);

        // A right-click in the page: a menu (a popup) on the picture.
        inside.send(ToInside::Pointer { app: id, x: 400.0, y: 500.0 });
        std::thread::sleep(std::time::Duration::from_millis(200));
        inside.send(ToInside::Button { button: 0x111, pressed: true });
        inside.send(ToInside::Button { button: 0x111, pressed: false });
        let menu = latest(&inside, id, 3.0).expect("a picture with the menu");
        save(&menu, &out.join("inside-firefox-3.png"));
        let with_menu = differ(&robots, &menu);
        println!("{with_menu} bytes changed with the menu");
        assert!(with_menu > 10_000, "the menu shows");
        let mut cursor = Vec::new();
        cursor.extend(inside.events());
        println!("events: {cursor:?}");

        // Escape closes it again.
        inside.send(ToInside::Key { code: 1, pressed: true });
        inside.send(ToInside::Key { code: 1, pressed: false });
        let after = latest(&inside, id, 3.0).expect("a picture without the menu");
        save(&after, &out.join("inside-firefox-4.png"));
        println!("{} bytes differ from before the menu", differ(&robots, &after));
        assert!(differ(&robots, &after) < 1000, "Escape closed the menu");

        // With the menu open again, the keyboard goes to another window: the
        // menu closes, and typing reaches that window.
        inside.send(ToInside::Button { button: 0x111, pressed: true });
        inside.send(ToInside::Button { button: 0x111, pressed: false });
        latest(&inside, id, 2.0);
        let mut term = inside
            .command("foot")
            .args(["sh"])
            .env("PS1", "$ ")
            .env("ENV", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let other = wait_for(&inside, 15.0, || {
            inside.events().into_iter().find_map(|e| match e {
                FromInside::Opened { app, app_id, .. } if app_id == "foot" => Some(app),
                _ => None,
            })
        })
        .expect("the terminal");
        let quiet = latest(&inside, other, 1.5).expect("the terminal's picture");
        inside.send(ToInside::Focus(Some(other)));
        type_text(&inside, "echo typed past the menu\n");
        let typed = latest(&inside, other, 2.0).expect("the terminal after typing");
        save(&typed, &out.join("inside-firefox-5-terminal.png"));
        println!("terminal: {} bytes changed by typing", differ(&quiet, &typed));
        assert!(differ(&quiet, &typed) > 1000, "typing reached the terminal");
        let closed = latest(&inside, id, 2.0).unwrap_or(after);
        save(&closed, &out.join("inside-firefox-6-menu-gone.png"));
        // The page (the menu opened over it) is as it was.
        let page = art::TITLE_BAR + 100;
        println!("{} bytes of the page differ once the menu has closed", differs_below(&robots, &closed, page));
        assert!(differs_below(&menu, &robots, page) > 10_000, "the menu was over the page");
        assert!(differs_below(&robots, &closed, page) < 1000, "the menu closed");
        let _ = term.kill();
        let _ = term.wait();

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Copy and paste between programs inside: a word double-clicked and
    /// copied (Ctrl+Shift+C) in one terminal is pasted (Ctrl+Shift+V) in
    /// another:
    /// cargo test --release -- --ignored --nocapture --test-threads=1 copy_and_paste_inside
    #[test]
    #[ignore]
    fn copy_and_paste_inside() {
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let inside = Inside::start(Arc::new(Fonts::load())).unwrap();
        let start = |n: u32| {
            let child = inside
                .command("foot")
                .args(["sh"])
                .env("PS1", "$ ")
                .env("ENV", "/dev/null")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let id = wait_for(&inside, 15.0, || {
                inside.events().into_iter().find_map(|e| match e {
                    FromInside::Opened { app, .. } => Some(app),
                    _ => None,
                })
            })
            .unwrap_or_else(|| panic!("terminal {n} did not open"));
            (child, id)
        };
        let key = |code: u32, pressed: bool| inside.send(ToInside::Key { code, pressed });
        let chord = |code: u32| {
            key(29, true);
            key(42, true);
            key(code, true);
            key(code, false);
            key(42, false);
            key(29, false);
        };
        let (mut a, first) = start(1);
        inside.send(ToInside::Focus(Some(first)));
        type_text(&inside, "echo wormhole\n");
        latest(&inside, first, 1.5);
        // The output (the second line), double-clicked: the word is selected.
        inside.send(ToInside::Pointer { app: first, x: 40.0, y: 53.0 });
        latest(&inside, first, 0.3);
        for _ in 0..2 {
            inside.send(ToInside::Button { button: 0x110, pressed: true });
            inside.send(ToInside::Button { button: 0x110, pressed: false });
        }
        let selected = latest(&inside, first, 1.0).expect("a picture with the selection");
        save(&selected, &out.join("paste-1-selected.png"));
        chord(46);
        latest(&inside, first, 0.5);

        let (mut b, second) = start(2);
        inside.send(ToInside::Pointer { app: second, x: 300.0, y: 300.0 });
        inside.send(ToInside::Focus(Some(second)));
        let before = latest(&inside, second, 1.5).expect("the second terminal");
        chord(47);
        let after = latest(&inside, second, 2.0).expect("a picture after pasting");
        save(&after, &out.join("paste-2-pasted.png"));
        let changed = differ(&before, &after);
        println!("{changed} bytes changed by pasting");
        assert!(changed > 500, "the word was pasted");
        for c in [&mut a, &mut b] {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
