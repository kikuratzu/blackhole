//! What the panels show, kept up to date. A worker thread captures windows
//! and draws the pictures off the render thread; watchers report windows
//! and tabs as they open, close and change. `Live` compares what is open
//! with what is shown (`plan`) and asks the worker for what is missing.

use crate::Args;
use crate::art::{self, Fonts};
use crate::assets::{self, MipLevel};
use crate::capture::{self, Tab, WinInfo};
use crate::render::{self, Renderer};
use crate::scene::{self, Kind, PanelObj, PanelSpec, Scene, Source};
use glam::DVec2;
use image::RgbaImage;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- pictures

/// A panel's picture, ready to upload, and what it shows.
pub struct Prepared {
    pub kind: Kind,
    pub source: Source,
    pub title: String,
    /// What it was drawn from, to notice when that changes.
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub levels: Vec<MipLevel>,
}

fn prepare(kind: Kind, source: Source, title: String, label: String, img: RgbaImage) -> Prepared {
    let (width, height) = img.dimensions();
    Prepared { kind, source, title, label, width, height, levels: assets::mips_rgba8_srgb(width, height, img.into_raw()) }
}

/// What a window panel is drawn from: its app and title.
pub fn window_label(w: &WinInfo) -> String {
    format!("{}\u{1f}{}", w.app_id, w.title)
}

/// What a tab card is drawn from.
pub fn tab_label(t: &Tab) -> String {
    format!("{}\u{1f}{}\u{1f}{}", t.title, t.domain, t.pinned)
}

fn window_prepared(fonts: &Fonts, w: &WinInfo, shot: &RgbaImage) -> Prepared {
    let framed = art::window_panel(fonts, shot, &w.app_id, &w.title);
    prepare(Kind::Window, Source::Window(w.id), w.name(), window_label(w), framed)
}

fn tab_prepared(fonts: &Fonts, source: Source, t: &Tab) -> Prepared {
    let card = art::tab_card(fonts, &t.title, &t.domain, t.pinned);
    prepare(Kind::Tab, source, t.title.clone(), tab_label(t), card)
}

/// A key for each tab made from its title and site, and how many tabs with
/// the same came before it (so that duplicates stay apart). Tabs from the
/// session file have no other identity; the extension's tabs get the same
/// keys, so a panel can be handed over from one to the other.
pub fn session_keys(tabs: &[Tab]) -> Vec<u64> {
    let mut seen: HashMap<u64, u64> = HashMap::new();
    tabs.iter()
        .map(|t| {
            let h = art::hash_str(&format!("{}\u{1f}{}", t.title, t.domain));
            let n = seen.entry(h).or_insert(0);
            *n += 1;
            h ^ (*n - 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        })
        .collect()
}

/// What each tab is, as a panel source.
pub fn tab_sources(tabs: &[Tab]) -> Vec<Source> {
    tabs.iter()
        .zip(session_keys(tabs))
        .map(|(t, key)| match t.id {
            Some(id) => Source::Tab(id),
            None => Source::Session(key),
        })
        .collect()
}

/// Gathers the panels: real windows and tabs (only the kinds asked for), or
/// demo ones. Window screenshots are kept in `shots`, to redraw a panel
/// when only its title changes.
pub fn load_content(
    fonts: &Fonts,
    a: &Args,
    windows: bool,
    tabs: bool,
    shots: &mut HashMap<u64, RgbaImage>,
    status: &mut dyn FnMut(String),
) -> (Vec<Prepared>, String) {
    let mut panels = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    if a.empty {
        return (panels, "no panels".into());
    }
    let demo = |panels: &mut Vec<Prepared>| {
        for (app, title, img) in art::demo_windows(fonts) {
            let framed = art::window_panel(fonts, &img, &app, &title);
            panels.push(prepare(Kind::Window, Source::Static, title.clone(), title, framed));
        }
        for (title, domain) in art::demo_tabs() {
            let card = art::tab_card(fonts, &title, &domain, false);
            panels.push(prepare(Kind::Tab, Source::Static, title.clone(), title, card));
        }
    };
    if a.demo {
        demo(&mut panels);
        return (panels, "demo windows and tabs".into());
    }
    if windows && a.windows && a.max_windows > 0 {
        status("Capturing open windows…".into());
        let mut wins = Vec::new();
        match capture::capture_windows(std::process::id(), a.max_windows, |w, img| {
            let img = art::fit_shot(img);
            wins.push(window_prepared(fonts, &w, &img));
            shots.insert(w.id, img);
        }) {
            Ok(n) => notes.push(format!("{n} window{}", if n == 1 { "" } else { "s" })),
            Err(e) => notes.push(e),
        }
        panels.extend(wins);
    }
    if tabs && a.tabs && a.max_tabs > 0 {
        status("Reading Firefox tabs…".into());
        match capture::firefox_tabs(a.max_tabs) {
            Ok((tabs, total)) => {
                let n = tabs.len();
                for (t, source) in tabs.iter().zip(tab_sources(&tabs)) {
                    panels.push(tab_prepared(fonts, source, t));
                }
                notes.push(if total > n { format!("{n} of {total} Firefox tabs") } else { format!("{n} Firefox tabs") });
            }
            Err(e) => notes.push(e),
        }
    }
    if panels.is_empty() && windows && tabs {
        demo(&mut panels);
        notes.push("nothing captured, so showing demo panels".into());
    }
    (panels, notes.join(" · "))
}

/// Texture size and world size of a panel's picture.
fn dims(p: &Prepared) -> ([f32; 2], DVec2) {
    match p.kind {
        Kind::Window => {
            let t = art::WIN_TEX as f32;
            let world = 6.4 / art::WIN_TEX as f64;
            ([p.width as f32 / t, p.height as f32 / t], DVec2::new(p.width as f64, p.height as f64) * world * 0.5)
        }
        Kind::Tab => ([1.0, 1.0], DVec2::new(1.6, 0.5)),
    }
}

fn layers(kind: Kind) -> u32 {
    match kind {
        Kind::Window => render::WIN_LAYERS,
        Kind::Tab => render::CARD_LAYERS,
    }
}

/// Uploads prepared panels and puts them in the scene (replacing any but
/// those of programs inside the black hole), to sweep in from afar.
pub fn install(renderer: &Renderer, scene: &mut Scene, panels: Vec<Prepared>) {
    scene.panels.retain(|p| matches!(p.source, Source::App(_)));
    for p in panels {
        if scene.panels.len() >= scene::MAX_PANELS {
            break;
        }
        let Some(layer) = scene.free_layer(p.kind, layers(p.kind)) else { continue };
        renderer.upload_panel(p.kind == Kind::Window, layer, &p.levels);
        let (uv_scale, half) = dims(&p);
        scene.add_panel(PanelSpec {
            kind: p.kind,
            source: p.source,
            layer,
            uv_scale,
            half,
            title: p.title,
            label: p.label,
        });
    }
    scene.arrange();
}

/// Puts a new panel in the scene, growing in at a free place. False if no
/// texture layer is free (one is, once a panel on its way out has gone).
fn place(renderer: &Renderer, scene: &mut Scene, p: &Prepared) -> bool {
    if scene.panels.len() >= scene::MAX_PANELS {
        return false;
    }
    let Some(layer) = scene.free_layer(p.kind, layers(p.kind)) else { return false };
    renderer.upload_panel(p.kind == Kind::Window, layer, &p.levels);
    let (uv_scale, half) = dims(p);
    scene.add_live_panel(PanelSpec {
        kind: p.kind,
        source: p.source,
        layer,
        uv_scale,
        half,
        title: p.title.clone(),
        label: p.label.clone(),
    });
    true
}

/// Gives panel `i` a new picture, in place.
fn redraw(renderer: &Renderer, scene: &mut Scene, i: usize, p: &Prepared) {
    let q = &mut scene.panels[i];
    renderer.upload_panel(q.kind == Kind::Window, q.layer, &p.levels);
    (q.uv_scale, q.half) = dims(p);
    q.title = p.title.clone();
    q.label = p.label.clone();
}

// ---------------------------------------------------------------- worker

/// Messages to the app, from the worker and the watchers.
pub enum Incoming {
    Status(String),
    /// A full capture: every panel of the kinds asked for.
    Done { panels: Vec<Prepared>, note: String, windows: bool, tabs: bool, first: bool },
    /// One panel's picture, new or drawn again.
    Panel(Prepared),
    /// A window that could not be captured.
    Failed(Source),
    /// The open windows, most recently used first.
    Windows(Vec<WinInfo>),
    /// The open Firefox tabs: from the extension (`live`, each with its id)
    /// or from the session file.
    Tabs { tabs: Vec<Tab>, live: bool },
    /// The Firefox extension connected, or went away.
    Extension(bool),
}

/// Work for the worker.
pub enum Job {
    /// Capture everything again (at the start, and on C).
    Full { windows: bool, tabs: bool, first: bool },
    /// Screenshot these windows.
    Shoot(Vec<WinInfo>),
    /// Draw a window's panel again with its new title, reusing its screenshot.
    Reframe(WinInfo),
    /// Draw these tabs' cards.
    Cards(Vec<(Source, Tab)>),
    /// A window has closed: let go of its screenshot.
    Forget(u64),
}

fn upsert<T>(list: &mut Vec<T>, item: T, same: impl Fn(&T, &T) -> bool) {
    match list.iter().position(|x| same(x, &item)) {
        Some(i) => list[i] = item,
        None => list.push(item),
    }
}

fn worker(fonts: &Fonts, args: &Args, jobs: &Receiver<Job>, tx: &Sender<Incoming>) {
    let mut shots: HashMap<u64, RgbaImage> = HashMap::new();
    while let Ok(first) = jobs.recv() {
        // A short pause gathers a burst of requests into one batch: each
        // window is drawn once, and on niri the clipboard is saved and put
        // back once.
        std::thread::sleep(Duration::from_millis(100));
        let mut full: Option<(bool, bool, bool)> = None;
        let mut shoot: Vec<WinInfo> = Vec::new();
        let mut reframe: Vec<WinInfo> = Vec::new();
        let mut cards: Vec<(Source, Tab)> = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            match job {
                Job::Full { windows, tabs, first } => {
                    full = Some(match full {
                        Some((w, t, f)) => (w || windows, t || tabs, f || first),
                        None => (windows, tabs, first),
                    })
                }
                Job::Shoot(ws) => {
                    for w in ws {
                        upsert(&mut shoot, w, |a, b| a.id == b.id);
                    }
                }
                Job::Reframe(w) => upsert(&mut reframe, w, |a, b| a.id == b.id),
                Job::Cards(cs) => {
                    for c in cs {
                        upsert(&mut cards, c, |a, b| a.0 == b.0);
                    }
                }
                Job::Forget(id) => {
                    shots.remove(&id);
                    shoot.retain(|w| w.id != id);
                    reframe.retain(|w| w.id != id);
                }
            }
        }

        if let Some((windows, tabs, first)) = full {
            if windows {
                shots.clear();
            }
            let (panels, note) = load_content(fonts, args, windows, tabs, &mut shots, &mut |s| {
                let _ = tx.send(Incoming::Status(s));
            });
            if tx.send(Incoming::Done { panels, note, windows, tabs, first }).is_err() {
                return;
            }
            if windows {
                // Just captured, with the latest titles.
                shoot.clear();
                reframe.clear();
            }
        }

        // A new title only needs the frame drawn again; without a kept
        // screenshot, take one.
        for w in reframe {
            if shoot.iter().any(|s| s.id == w.id) {
                continue;
            }
            match shots.get(&w.id) {
                Some(img) => {
                    if tx.send(Incoming::Panel(window_prepared(fonts, &w, img))).is_err() {
                        return;
                    }
                }
                None => shoot.push(w),
            }
        }
        if !shoot.is_empty() {
            let ids: Vec<u64> = shoot.iter().map(|w| w.id).collect();
            let mut done = HashSet::new();
            let _ = capture::screenshot_windows(shoot, |w, img| {
                done.insert(w.id);
                let msg = match img {
                    Some(img) => {
                        let img = art::fit_shot(img);
                        let p = window_prepared(fonts, &w, &img);
                        shots.insert(w.id, img);
                        Incoming::Panel(p)
                    }
                    None => Incoming::Failed(Source::Window(w.id)),
                };
                let _ = tx.send(msg);
            });
            for id in ids.into_iter().filter(|id| !done.contains(id)) {
                let _ = tx.send(Incoming::Failed(Source::Window(id)));
            }
        }
        for (source, t) in cards {
            if tx.send(Incoming::Panel(tab_prepared(fonts, source, &t))).is_err() {
                return;
            }
        }
    }
}

/// Follows the open windows: niri's event stream, or polling on Windows.
fn spawn_window_watcher(tx: Sender<Incoming>) {
    std::thread::spawn(move || {
        let r = capture::watch_windows(std::process::id(), |wins| tx.send(Incoming::Windows(wins)).is_ok());
        if let Err(e) = r {
            if crate::debug() {
                eprintln!("[debug] not following windows: {e}");
            }
        }
    });
}

/// Follows Firefox's session file, which Firefox saves as tabs change.
fn spawn_session_watcher(tx: Sender<Incoming>) {
    std::thread::spawn(move || {
        let mut last_stamp = None;
        let mut last_tabs: Option<Vec<Tab>> = None;
        loop {
            let stamp = capture::session_stamp();
            if stamp.is_some() && stamp != last_stamp {
                if let Ok(tabs) = capture::firefox_tabs_all() {
                    if last_tabs.as_ref() != Some(&tabs) {
                        if tx.send(Incoming::Tabs { tabs: tabs.clone(), live: false }).is_err() {
                            return;
                        }
                        last_tabs = Some(tabs);
                    }
                }
                last_stamp = stamp;
            }
            std::thread::sleep(Duration::from_secs(4));
        }
    });
}

// ---------------------------------------------------------------- planning

/// Something with a panel, or asked for.
pub struct Shown {
    pub source: Source,
    /// What its picture was drawn from; None while it is being made.
    pub label: Option<String>,
    /// Out of sight (gone into the hole): first to make way.
    pub hidden: bool,
}

/// What to change so that the panels follow what is open.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Shown, but closed (or making way for a new one).
    pub remove: Vec<Source>,
    /// Open, without a panel: to be captured or drawn.
    pub add: Vec<Source>,
    /// Shown, but its title (or the like) has changed.
    pub redraw: Vec<Source>,
}

/// Compares what is `shown` with what is `open` (most recently used
/// first, with what each would be drawn from) and decides what changes, for
/// at most `max` panels. Something open that is `fresh` (opened since the
/// app started following) gets a place even if a hidden or less recently
/// used panel has to make way; others only fill free places. Only what is
/// `ready` is added.
pub fn plan(
    shown: &[Shown],
    open: &[(Source, String)],
    max: usize,
    fresh: impl Fn(Source) -> bool,
    ready: impl Fn(Source) -> bool,
) -> Plan {
    let rank: HashMap<Source, usize> = open.iter().enumerate().map(|(i, (s, _))| (*s, i)).collect();
    let mut plan = Plan::default();
    let mut kept: Vec<(Source, usize, bool)> = Vec::new();
    for s in shown {
        match rank.get(&s.source) {
            None => plan.remove.push(s.source),
            Some(&i) => {
                if s.label.as_ref().is_some_and(|l| *l != open[i].1) {
                    plan.redraw.push(s.source);
                }
                kept.push((s.source, i, s.hidden));
            }
        }
    }
    let on: HashSet<Source> = shown.iter().map(|s| s.source).collect();
    let waiting: Vec<(Source, usize)> = open
        .iter()
        .enumerate()
        .filter(|(_, (s, _))| !on.contains(s) && ready(*s))
        .map(|(i, (s, _))| (*s, i))
        .collect();
    let (new, old): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(s, _)| fresh(*s));
    let mut room = max.saturating_sub(kept.len());
    // Those that may make way: hidden ones first, then the least recently used.
    kept.sort_by_key(|&(_, i, hidden)| (!hidden, std::cmp::Reverse(i)));
    let mut give_way = kept.into_iter();
    for (s, i) in new {
        if room > 0 {
            room -= 1;
            plan.add.push(s);
            continue;
        }
        match give_way.next() {
            Some((v, vi, hidden)) if hidden || vi > i => {
                plan.remove.push(v);
                plan.add.push(s);
            }
            _ => break,
        }
    }
    for (s, _) in old {
        if room == 0 {
            break;
        }
        room -= 1;
        plan.add.push(s);
    }
    plan
}

// ---------------------------------------------------------------- live

/// What the app should show the person.
pub enum Notice {
    Status(Option<String>),
    Toast(String),
    /// All panels were replaced: indices into them are stale.
    Replaced,
}

/// Seconds a new window waits before it is captured, so it has drawn itself.
const SETTLE: Duration = Duration::from_millis(600);
/// At most one new picture per panel this often, however fast titles change.
const REDRAW_EVERY: Duration = Duration::from_secs(2);
/// Without side effects, window pictures are refreshed this often.
const REFRESH_EVERY: Duration = Duration::from_secs(15);
/// A request not answered by then is given up (and may be made again).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

/// Keeps the panels in step with what is open.
pub struct Live {
    jobs: Sender<Job>,
    rx: Receiver<Incoming>,
    #[cfg(test)]
    tx: Sender<Incoming>,
    /// A full capture is under way: hold off until it is in.
    loading: bool,
    follow_windows: bool,
    follow_tabs: bool,
    max_windows: usize,
    max_tabs: usize,
    /// The latest open windows, and tabs (from the session file, and from
    /// the extension while it is connected).
    windows: Option<Vec<WinInfo>>,
    session: Option<Vec<Tab>>,
    extension: Option<Vec<Tab>>,
    pub extension_connected: bool,
    /// Which tabs `known` follows: the extension's (true) or the file's.
    tabs_live: Option<bool>,
    known_windows: HashSet<Source>,
    known_tabs: HashSet<Source>,
    /// When things were first seen open; `fresh` ones opened while following.
    first_seen: HashMap<Source, Instant>,
    fresh: HashSet<Source>,
    /// Asked for, not in yet; asked to be drawn again, not in yet.
    pending: HashMap<Source, Instant>,
    redrawing: HashMap<Source, Instant>,
    /// When each panel's picture was last made.
    drawn: HashMap<Source, Instant>,
    failed: HashSet<Source>,
    /// Pictures that came in while no texture layer was free.
    waiting: Vec<(Prepared, Instant)>,
    next_check: Instant,
    next_refresh: Instant,
}

impl Live {
    /// Starts the worker on the first full capture, and the watchers.
    pub fn start(fonts: Arc<Fonts>, args: &Args) -> Live {
        let (tx, rx) = channel();
        let (jobs, job_rx) = channel();
        {
            let tx = tx.clone();
            let args = args.clone();
            std::thread::spawn(move || worker(&fonts, &args, &job_rx, &tx));
        }
        let _ = jobs.send(Job::Full { windows: true, tabs: true, first: true });
        let real = !args.demo && !args.empty;
        let follow_windows = real && args.windows && args.max_windows > 0;
        let follow_tabs = real && args.tabs && args.max_tabs > 0;
        if follow_windows {
            spawn_window_watcher(tx.clone());
        }
        if follow_tabs {
            spawn_session_watcher(tx.clone());
            // The Firefox extension, if installed, connects through this.
            if let Err(e) = crate::ipc::serve(tx.clone()) {
                eprintln!("blackhole: the Firefox extension cannot connect ({e}): tabs follow the session file instead");
            }
        }
        let now = Instant::now();
        Live {
            jobs,
            rx,
            #[cfg(test)]
            tx,
            loading: true,
            follow_windows,
            follow_tabs,
            max_windows: args.max_windows,
            max_tabs: args.max_tabs,
            windows: None,
            session: None,
            extension: None,
            extension_connected: false,
            tabs_live: None,
            known_windows: HashSet::new(),
            known_tabs: HashSet::new(),
            first_seen: HashMap::new(),
            fresh: HashSet::new(),
            pending: HashMap::new(),
            redrawing: HashMap::new(),
            drawn: HashMap::new(),
            failed: HashSet::new(),
            waiting: Vec::new(),
            next_check: now,
            next_refresh: now + REFRESH_EVERY,
        }
    }

    /// A way to feed it messages, for tests.
    #[cfg(test)]
    pub fn sender(&self) -> Sender<Incoming> {
        self.tx.clone()
    }

    /// Where the tab a panel shows is in Firefox (as its session file
    /// tells), and its title.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn tab_place(&self, source: Source) -> Option<(capture::TabPlace, String)> {
        let tabs = self.session.as_ref()?;
        let i = tab_sources(tabs).iter().position(|&s| s == source)?;
        Some((tabs[i].place.clone()?, tabs[i].title.clone()))
    }

    /// Captures everything again (C). False if a capture is under way.
    pub fn capture_again(&mut self) -> bool {
        if self.loading {
            return false;
        }
        self.loading = true;
        let tabs = !self.extension_connected;
        let _ = self.jobs.send(Job::Full { windows: true, tabs, first: false });
        true
    }

    /// Handles what came in and brings the panels up to date.
    pub fn poll(&mut self, scene: &mut Scene, renderer: &Renderer) -> Vec<Notice> {
        let now = Instant::now();
        let mut out = Vec::new();
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Incoming::Status(s) => out.push(Notice::Status(Some(s))),
                Incoming::Done { panels, note, windows, tabs, first } => {
                    self.loading = false;
                    for p in &panels {
                        self.drawn.insert(p.source, now);
                    }
                    if first {
                        install(renderer, scene, panels);
                        out.push(Notice::Replaced);
                    } else {
                        self.sync(scene, renderer, panels, windows, tabs, now);
                    }
                    self.pending.retain(|s, _| {
                        let window = matches!(s, Source::Window(_));
                        !(window && windows || !window && tabs)
                    });
                    self.failed.clear();
                    self.next_refresh = now + REFRESH_EVERY;
                    out.push(Notice::Status(None));
                    out.push(Notice::Toast(note));
                    changed = true;
                }
                Incoming::Panel(p) => self.arrive(scene, renderer, p, now),
                Incoming::Failed(s) => {
                    self.pending.remove(&s);
                    self.redrawing.remove(&s);
                    self.failed.insert(s);
                }
                Incoming::Windows(wins) => {
                    if self.follow_windows {
                        let sources: Vec<Source> = wins.iter().map(|w| Source::Window(w.id)).collect();
                        let first = self.windows.is_none();
                        Self::observe(&mut self.known_windows, &mut self.first_seen, &mut self.fresh, &sources, first, now);
                        self.windows = Some(wins);
                        changed = true;
                    }
                }
                Incoming::Tabs { mut tabs, live } => {
                    if !self.follow_tabs {
                        continue;
                    }
                    tabs.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed));
                    if live {
                        if self.extension.is_none() {
                            // Hand the panels over from the session file;
                            // cards still being drawn for it are not wanted.
                            adopt(scene, &tabs, true);
                            self.pending.retain(|s, _| !matches!(s, Source::Session(_)));
                            self.redrawing.retain(|s, _| !matches!(s, Source::Session(_)));
                            self.waiting.retain(|(p, _)| !matches!(p.source, Source::Session(_)));
                        }
                        self.extension = Some(tabs);
                    } else {
                        self.session = Some(tabs);
                    }
                    changed = true;
                }
                Incoming::Extension(on) => {
                    if !self.follow_tabs {
                        continue;
                    }
                    self.extension_connected = on;
                    if on {
                        out.push(Notice::Toast("Firefox is connected: tab panels follow it at once".into()));
                    } else {
                        if let Some(tabs) = self.extension.take() {
                            adopt(scene, &tabs, false);
                        }
                        self.pending.retain(|s, _| !matches!(s, Source::Tab(_)));
                        self.redrawing.retain(|s, _| !matches!(s, Source::Tab(_)));
                    }
                    changed = true;
                }
            }
        }

        // Pictures waiting for a texture layer.
        if !self.waiting.is_empty() {
            let waiting = std::mem::take(&mut self.waiting);
            for (p, since) in waiting {
                if place(renderer, scene, &p) {
                    self.placed(scene, &p, now);
                } else if now - since < REQUEST_TIMEOUT {
                    self.waiting.push((p, since));
                }
            }
        }

        if (changed || now >= self.next_check) && !self.loading {
            self.next_check = now + Duration::from_millis(500);
            self.pending.retain(|_, t| now - *t < REQUEST_TIMEOUT);
            self.redrawing.retain(|_, t| now - *t < REQUEST_TIMEOUT);
            self.follow_open_windows(scene, now);
            self.follow_open_tabs(scene, now);
        }

        // Where screenshots are free of side effects, refresh them now and then.
        if capture::QUIET_SCREENSHOTS && self.follow_windows && !self.loading && now >= self.next_refresh {
            self.next_refresh = now + REFRESH_EVERY;
            if let Some(wins) = &self.windows {
                let shown: Vec<WinInfo> = wins
                    .iter()
                    .filter(|w| {
                        let s = Source::Window(w.id);
                        !self.pending.contains_key(&s)
                            && scene.panels.iter().any(|p| p.source == s && !p.leaving && !p.gone)
                    })
                    .cloned()
                    .collect();
                if !shown.is_empty() {
                    for w in &shown {
                        self.redrawing.insert(Source::Window(w.id), now);
                    }
                    let _ = self.jobs.send(Job::Shoot(shown));
                }
            }
        }
        out
    }

    /// Notes what is open now: anything not seen before is fresh, unless
    /// this is the first look.
    fn observe(
        known: &mut HashSet<Source>,
        first_seen: &mut HashMap<Source, Instant>,
        fresh: &mut HashSet<Source>,
        open: &[Source],
        first: bool,
        now: Instant,
    ) {
        let now_open: HashSet<Source> = open.iter().copied().collect();
        for s in open {
            if !known.contains(s) {
                if first {
                    first_seen.insert(*s, now - SETTLE);
                } else {
                    first_seen.insert(*s, now);
                    fresh.insert(*s);
                }
            }
        }
        for s in known.iter() {
            if !now_open.contains(s) {
                first_seen.remove(s);
                fresh.remove(s);
            }
        }
        *known = now_open;
    }

    /// What has a panel of `kind`, is on its way, or is waiting for a layer.
    fn shown(&self, scene: &Scene, kind: Kind, follows: impl Fn(Source) -> bool) -> Vec<Shown> {
        let mut shown: Vec<Shown> = scene
            .panels
            .iter()
            .filter(|p| p.kind == kind && !p.leaving && !p.dead && follows(p.source))
            .map(|p: &PanelObj| Shown {
                source: p.source,
                label: if self.redrawing.contains_key(&p.source) { None } else { Some(p.label.clone()) },
                hidden: p.gone,
            })
            .collect();
        for (p, _) in &self.waiting {
            if p.kind == kind && follows(p.source) {
                shown.push(Shown { source: p.source, label: None, hidden: false });
            }
        }
        for s in self.pending.keys() {
            if follows(*s) && !shown.iter().any(|x| x.source == *s) {
                shown.push(Shown { source: *s, label: None, hidden: false });
            }
        }
        shown
    }

    fn ready(&self, s: Source, now: Instant, settle: bool) -> bool {
        if self.failed.contains(&s) {
            return false;
        }
        !settle || self.first_seen.get(&s).is_none_or(|t| now - *t >= SETTLE)
    }

    /// Stops following `s`: its panel fades away.
    fn drop_source(&mut self, scene: &mut Scene, s: Source) {
        scene.evaporate(s);
        self.pending.remove(&s);
        self.redrawing.remove(&s);
        self.drawn.remove(&s);
        self.waiting.retain(|(p, _)| p.source != s);
        if let Source::Window(id) = s {
            let _ = self.jobs.send(Job::Forget(id));
        }
    }

    fn follow_open_windows(&mut self, scene: &mut Scene, now: Instant) {
        if !self.follow_windows {
            return;
        }
        let Some(wins) = self.windows.clone() else { return };
        let open: Vec<(Source, String)> = wins.iter().map(|w| (Source::Window(w.id), window_label(w))).collect();
        let shown = self.shown(scene, Kind::Window, |s| matches!(s, Source::Window(_)));
        let plan = plan(&shown, &open, self.max_windows, |s| self.fresh.contains(&s), |s| self.ready(s, now, true));
        for s in plan.remove {
            self.drop_source(scene, s);
        }
        let find = |s: Source| wins.iter().find(|w| Source::Window(w.id) == s).cloned();
        let add: Vec<WinInfo> = plan.add.into_iter().filter_map(&find).collect();
        if !add.is_empty() {
            for w in &add {
                let s = Source::Window(w.id);
                self.pending.insert(s, now);
                self.fresh.remove(&s);
            }
            let _ = self.jobs.send(Job::Shoot(add));
        }
        for s in plan.redraw {
            if self.drawn.get(&s).is_some_and(|t| now - *t < REDRAW_EVERY) {
                continue;
            }
            if let Some(w) = find(s) {
                self.redrawing.insert(s, now);
                let _ = self.jobs.send(Job::Reframe(w));
            }
        }
    }

    fn follow_open_tabs(&mut self, scene: &mut Scene, now: Instant) {
        if !self.follow_tabs {
            return;
        }
        let (tabs, live) = match (&self.extension, &self.session) {
            (Some(t), _) => (t.clone(), true),
            (None, Some(t)) if !self.extension_connected => (t.clone(), false),
            _ => return,
        };
        let sources = tab_sources(&tabs);
        let first = self.tabs_live != Some(live);
        self.tabs_live = Some(live);
        Self::observe(&mut self.known_tabs, &mut self.first_seen, &mut self.fresh, &sources, first, now);
        let open: Vec<(Source, String)> = sources.iter().zip(&tabs).map(|(s, t)| (*s, tab_label(t))).collect();
        let follows = |s: Source| matches!(s, Source::Tab(_) | Source::Session(_));
        let shown = self.shown(scene, Kind::Tab, follows);
        let plan = plan(&shown, &open, self.max_tabs, |s| self.fresh.contains(&s), |s| self.ready(s, now, false));
        for s in plan.remove {
            self.drop_source(scene, s);
        }
        let find = |s: Source| sources.iter().position(|x| *x == s).map(|i| (s, tabs[i].clone()));
        let mut cards: Vec<(Source, Tab)> = Vec::new();
        for s in plan.add {
            if let Some(c) = find(s) {
                self.pending.insert(s, now);
                self.fresh.remove(&s);
                cards.push(c);
            }
        }
        for s in plan.redraw {
            if self.drawn.get(&s).is_some_and(|t| now - *t < REDRAW_EVERY / 2) {
                continue;
            }
            if let Some(c) = find(s) {
                self.redrawing.insert(s, now);
                cards.push(c);
            }
        }
        if !cards.is_empty() {
            let _ = self.jobs.send(Job::Cards(cards));
        }
    }

    /// A picture came in: a panel drawn again, or a new one.
    fn arrive(&mut self, scene: &mut Scene, renderer: &Renderer, p: Prepared, now: Instant) {
        let asked = self.pending.remove(&p.source).is_some();
        self.redrawing.remove(&p.source);
        if let Some(i) = scene.panels.iter().position(|q| q.source == p.source && !q.leaving && !q.dead) {
            redraw(renderer, scene, i, &p);
            self.drawn.insert(p.source, now);
        } else if asked {
            if place(renderer, scene, &p) {
                self.placed(scene, &p, now);
            } else {
                self.waiting.push((p, now));
            }
        }
    }

    /// A new real panel is in: demo panels of its kind make way.
    fn placed(&mut self, scene: &mut Scene, p: &Prepared, now: Instant) {
        self.drawn.insert(p.source, now);
        for q in &mut scene.panels {
            if q.kind == p.kind && q.source == Source::Static && !q.leaving && !q.dead {
                if q.gone {
                    q.dead = true;
                } else {
                    q.leaving = true;
                }
            }
        }
    }

    /// Brings the panels of the captured kinds in line with a full capture:
    /// matching panels get their new pictures in place, others fade away,
    /// new ones grow in.
    fn sync(&mut self, scene: &mut Scene, renderer: &Renderer, panels: Vec<Prepared>, windows: bool, tabs: bool, now: Instant) {
        let same = |q: &PanelObj, p: &Prepared| {
            q.kind == p.kind && q.source == p.source && (q.source != Source::Static || q.title == p.title)
        };
        let mut used = vec![false; panels.len()];
        for i in 0..scene.panels.len() {
            let q = &scene.panels[i];
            let kind_on = match q.kind {
                Kind::Window => windows,
                Kind::Tab => tabs,
            };
            // Programs inside the black hole are not captured: theirs stay.
            if !kind_on || q.leaving || q.dead || matches!(q.source, Source::App(_)) {
                continue;
            }
            match (0..panels.len()).find(|&j| !used[j] && same(q, &panels[j])) {
                Some(j) => {
                    used[j] = true;
                    redraw(renderer, scene, i, &panels[j]);
                }
                None => {
                    scene.evaporate_at(i);
                }
            }
        }
        for (p, used) in panels.into_iter().zip(used) {
            if !used && !place(renderer, scene, &p) {
                self.waiting.push((p, now));
            }
        }
    }
}

/// Hands tab panels over between the session file and the extension: when
/// the extension connects (`to_live`), panels of session tabs become its
/// tabs; when it goes away, its tabs become session tabs again.
fn adopt(scene: &mut Scene, tabs: &[Tab], to_live: bool) {
    let keys = session_keys(tabs);
    for p in &mut scene.panels {
        if p.kind != Kind::Tab {
            continue;
        }
        let found = match p.source {
            Source::Session(k) if to_live => keys.iter().position(|x| *x == k),
            Source::Tab(id) if !to_live => tabs.iter().position(|t| t.id == Some(id)),
            _ => None,
        };
        if let Some(i) = found {
            p.source = match tabs[i].id {
                Some(id) if to_live => Source::Tab(id),
                _ => Source::Session(keys[i]),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u64) -> Source {
        Source::Window(id)
    }

    fn open(ids: &[u64]) -> Vec<(Source, String)> {
        ids.iter().map(|&i| (win(i), format!("w{i}"))).collect()
    }

    fn shown(ids: &[u64]) -> Vec<Shown> {
        ids.iter().map(|&i| Shown { source: win(i), label: Some(format!("w{i}")), hidden: false }).collect()
    }

    #[test]
    fn closed_ones_go_and_new_ones_fill_free_places() {
        let p = plan(&shown(&[1, 2, 3]), &open(&[4, 1, 3]), 5, |_| false, |_| true);
        assert_eq!(p.remove, vec![win(2)]);
        assert_eq!(p.add, vec![win(4)]);
        assert!(p.redraw.is_empty());
    }

    #[test]
    fn a_new_title_is_drawn_again() {
        let mut o = open(&[1, 2]);
        o[1].1 = "renamed".into();
        let p = plan(&shown(&[1, 2]), &o, 5, |_| false, |_| true);
        assert_eq!(p.redraw, vec![win(2)]);
        assert!(p.add.is_empty() && p.remove.is_empty());
    }

    #[test]
    fn when_full_only_fresh_ones_get_in_and_the_least_recent_makes_way() {
        // Shown 1, 2, 3 (max 3); 9 was there all along, 7 just opened.
        let o = open(&[7, 1, 9, 2, 3]);
        let p = plan(&shown(&[1, 2, 3]), &o, 3, |s| s == win(7), |_| true);
        assert_eq!(p.add, vec![win(7)]);
        assert_eq!(p.remove, vec![win(3)]);
    }

    #[test]
    fn hidden_panels_make_way_first() {
        let mut sh = shown(&[1, 2, 3]);
        sh[0].hidden = true;
        let p = plan(&sh, &open(&[7, 1, 2, 3]), 3, |s| s == win(7), |_| true);
        assert_eq!(p.remove, vec![win(1)]);
        assert_eq!(p.add, vec![win(7)]);
    }

    #[test]
    fn nothing_waits_on_what_is_not_ready() {
        let p = plan(&shown(&[1]), &open(&[1, 5]), 4, |_| true, |s| s != win(5));
        assert!(p.add.is_empty());
    }

    #[test]
    fn something_being_made_is_not_asked_for_twice() {
        let sh = vec![Shown { source: win(5), label: None, hidden: false }];
        let p = plan(&sh, &open(&[5]), 4, |_| true, |_| true);
        assert_eq!(p, Plan::default());
    }

    fn tab(title: &str, domain: &str, id: Option<u64>) -> Tab {
        Tab { id, title: title.into(), domain: domain.into(), pinned: false, last_accessed: 0, place: None }
    }

    #[test]
    fn duplicate_tabs_get_their_own_keys_and_the_extension_takes_them_over() {
        let session = vec![tab("Docs", "a.org", None), tab("Docs", "a.org", None), tab("News", "b.com", None)];
        let keys = session_keys(&session);
        assert_ne!(keys[0], keys[1]);
        let live = vec![tab("Docs", "a.org", Some(11)), tab("Docs", "a.org", Some(12)), tab("News", "b.com", Some(13))];
        assert_eq!(session_keys(&live), keys);

        let mut scene = Scene::new();
        for (i, s) in tab_sources(&session).into_iter().enumerate() {
            scene.add_panel(PanelSpec {
                kind: Kind::Tab,
                source: s,
                layer: i as u32,
                uv_scale: [1.0, 1.0],
                half: DVec2::new(1.6, 0.5),
                title: session[i].title.clone(),
                label: tab_label(&session[i]),
            });
        }
        adopt(&mut scene, &live, true);
        let got: Vec<Source> = scene.panels.iter().map(|p| p.source).collect();
        assert_eq!(got, vec![Source::Tab(11), Source::Tab(12), Source::Tab(13)]);
        adopt(&mut scene, &live, false);
        let back: Vec<Source> = scene.panels.iter().map(|p| p.source).collect();
        assert_eq!(back, tab_sources(&session));
    }
}

/// For the tests that start the live machinery: the Firefox bridge leaves
/// its address in a scratch folder, not the real one. These tests share the
/// environment, so run them one at a time (`--test-threads=1`).
#[cfg(test)]
fn isolate_bridge() -> std::path::PathBuf {
    OUTSIDE.get_or_init(|| BRIDGE_VARS.map(std::env::var_os));
    let rt = std::env::temp_dir().join(format!("blackhole-test-{}", std::process::id()));
    std::fs::create_dir_all(&rt).unwrap();
    // SAFETY: these tests run one at a time; nothing else reads the
    // environment meanwhile.
    unsafe {
        for key in BRIDGE_VARS {
            std::env::set_var(key, &rt);
        }
    }
    rt
}

#[cfg(test)]
const BRIDGE_VARS: [&str; 2] = ["XDG_RUNTIME_DIR", "LOCALAPPDATA"];

/// The environment before `isolate_bridge`.
#[cfg(test)]
static OUTSIDE: std::sync::OnceLock<[Option<std::ffi::OsString>; 2]> = std::sync::OnceLock::new();

/// Undoes `isolate_bridge`: its folder goes, and the environment is as it
/// was, for the tests after (a compositor needs a runtime folder that is
/// there).
#[cfg(test)]
fn end_isolation(rt: std::path::PathBuf) {
    let _ = std::fs::remove_dir_all(rt);
    let Some(old) = OUTSIDE.get() else { return };
    for (key, value) in BRIDGE_VARS.iter().zip(old) {
        // SAFETY: as in isolate_bridge.
        unsafe {
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Runs the live machinery without a window for a few seconds, with the real
/// Firefox tabs (no window screenshots, so the clipboard is not touched):
/// cargo test --release -- --ignored --nocapture --test-threads=1 live_tabs_headless
#[cfg(test)]
#[test]
#[ignore]
fn live_tabs_headless() {
    let rt = isolate_bridge();
    let renderer = crate::headless_renderer();
    let args = Args { windows: false, ..Args::default() };
    let mut scene = Scene::new();
    let mut live = Live::start(Arc::new(Fonts::load()), &args);
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < Duration::from_secs(9) {
        for n in live.poll(&mut scene, &renderer) {
            match n {
                Notice::Status(s) => println!("status: {s:?}"),
                Notice::Toast(t) => println!("toast: {t}"),
                Notice::Replaced => println!("panels replaced"),
            }
        }
        scene.update(1.0 / 60.0);
        scene.reap();
        let now = format!(
            "{} panels ({} leaving), {} pending, {} waiting",
            scene.panels.len(),
            scene.panels.iter().filter(|p| p.leaving).count(),
            live.pending.len(),
            live.waiting.len()
        );
        if now != last {
            println!("{:5.2}s  {now}", start.elapsed().as_secs_f64());
            last = now;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    for p in &scene.panels {
        println!("  {:?} {:?}", p.source, scene::short(&p.title, 50));
    }
    assert!(live.pending.is_empty());
    end_isolation(rt);
}

/// Feeds made-up tab lists through the live machinery (no window, no
/// screenshots): the extension takes over the panels, tabs open, close and
/// change, and the extension goes away again.
/// cargo test --release -- --ignored --nocapture --test-threads=1 live_follows_tab_changes
#[cfg(test)]
#[test]
#[ignore]
fn live_follows_tab_changes() {
    let rt = isolate_bridge();
    let renderer = crate::headless_renderer();
    let args = Args { windows: false, ..Args::default() };
    let mut scene = Scene::new();
    let mut live = Live::start(Arc::new(Fonts::load()), &args);
    let tx = live.sender();
    let run = |live: &mut Live, scene: &mut Scene, secs: f64| {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < secs {
            live.poll(scene, &renderer);
            scene.update(1.0 / 60.0);
            scene.reap();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    run(&mut live, &mut scene, 1.5);
    let session = capture::firefox_tabs_all().unwrap_or_default();
    let n = scene.panels.len();
    println!("{n} panels from the session file");
    assert!(n >= 3, "needs a few Firefox tabs");
    let sources = |s: &Scene| s.panels.iter().map(|p| p.source).collect::<Vec<_>>();

    // The extension connects with the same tabs: panels are handed over.
    let mut tabs: Vec<Tab> = session.iter().enumerate().map(|(i, t)| Tab { id: Some(i as u64 + 1), ..t.clone() }).collect();
    tx.send(Incoming::Extension(true)).unwrap();
    tx.send(Incoming::Tabs { tabs: tabs.clone(), live: true }).unwrap();
    run(&mut live, &mut scene, 0.5);
    let got = sources(&scene);
    println!("after the handover: {got:?}");
    assert_eq!(got.len(), n);
    assert!(got.iter().all(|s| matches!(s, Source::Tab(_))));

    // Tab 1 closes, a new one opens, tab 2 gets a new title.
    let first = scene.panels[0].source;
    let second = scene.panels[1].source;
    let Source::Tab(second_id) = second else { unreachable!() };
    tabs.retain(|t| Source::Tab(t.id.unwrap()) != first);
    let i2 = tabs.iter().position(|t| t.id == Some(second_id)).unwrap();
    tabs[i2].title = "A new title".into();
    let mut new_tab = tabs[0].clone();
    new_tab.id = Some(100);
    new_tab.title = "Freshly opened".into();
    new_tab.last_accessed = i64::MAX;
    tabs.push(new_tab);
    tx.send(Incoming::Tabs { tabs: tabs.clone(), live: true }).unwrap();
    run(&mut live, &mut scene, 2.5);
    let got = sources(&scene);
    println!("after the changes: {got:?}");
    assert!(!got.contains(&first), "the closed tab's panel faded away");
    assert!(got.contains(&Source::Tab(100)), "the new tab has a panel");
    let p2 = scene.panels.iter().find(|p| p.source == second).unwrap();
    assert_eq!(p2.title, "A new title");
    assert!(live.pending.is_empty() && live.waiting.is_empty());

    // The extension goes away: back to the session file's tabs.
    tx.send(Incoming::Extension(false)).unwrap();
    run(&mut live, &mut scene, 2.0);
    let got = sources(&scene);
    println!("after the extension left: {got:?}");
    assert!(got.iter().all(|s| matches!(s, Source::Session(_))));
    assert_eq!(got.len(), n);
    end_isolation(rt);
}

/// The whole chain without a window: the app's side of the Firefox bridge
/// (started by `Live`), the real `blackhole` binary as the native host, and
/// this test playing Firefox on the host's stdin and stdout. Needs a release
/// build of the app first.
/// cargo build --release && cargo test --release -- --ignored --nocapture --test-threads=1 firefox_bridge_end_to_end
#[cfg(test)]
#[test]
#[ignore]
fn firefox_bridge_end_to_end() {
    use std::io::Write;
    let rt = isolate_bridge();
    let renderer = crate::headless_renderer();
    // No windows, and no session file: only the extension's tabs.
    let args = Args { windows: false, ..Args::default() };
    let mut scene = Scene::new();
    let mut live = Live::start(Arc::new(Fonts::load()), &args);
    let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/release/blackhole");
    let mut host = std::process::Command::new(&exe)
        .args(["/x/blackhole.json", crate::install::EXTENSION_ID])
        .env("XDG_RUNTIME_DIR", &rt)
        .env("LOCALAPPDATA", &rt)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("a release build of blackhole");
    let mut to_firefox = host.stdout.take().unwrap();
    let mut from_firefox = host.stdin.take().unwrap();
    let tabs = serde_json::json!({"type": "tabs", "tabs": [
        {"id": 41, "title": "First tab", "url": "https://one.example.org/", "lastAccessed": 2},
        {"id": 42, "title": "Second tab", "url": "https://two.example.org/", "lastAccessed": 1}
    ]});
    crate::ipc::write_frame(&mut from_firefox, tabs.to_string().as_bytes()).unwrap();
    from_firefox.flush().unwrap();

    let start = Instant::now();
    let has = |s: &Scene, src: Source| s.panels.iter().any(|p| p.source == src && !p.leaving);
    while !(has(&scene, Source::Tab(41)) && has(&scene, Source::Tab(42))) {
        assert!(start.elapsed() < Duration::from_secs(10), "tab panels never came");
        live.poll(&mut scene, &renderer);
        scene.update(1.0 / 60.0);
        scene.reap();
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("tab panels after {:.1}s: {:?}", start.elapsed().as_secs_f64(), scene.panels.iter().map(|p| (p.source, &p.title)).collect::<Vec<_>>());
    assert!(live.extension_connected);

    // A tab closes in Firefox; its panel fades away.
    let tabs = serde_json::json!({"type": "tabs", "tabs": [
        {"id": 41, "title": "First tab", "url": "https://one.example.org/", "lastAccessed": 2}
    ]});
    crate::ipc::write_frame(&mut from_firefox, tabs.to_string().as_bytes()).unwrap();
    from_firefox.flush().unwrap();
    let start = Instant::now();
    while has(&scene, Source::Tab(42)) || scene.panels.iter().any(|p| p.source == Source::Tab(42)) {
        assert!(start.elapsed() < Duration::from_secs(10), "the closed tab's panel stayed");
        live.poll(&mut scene, &renderer);
        scene.update(1.0 / 60.0);
        scene.reap();
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("closed tab's panel gone after {:.1}s", start.elapsed().as_secs_f64());

    // Firefox quits: the host exits and the app notices. The host never
    // said a word to Firefox.
    drop(from_firefox);
    assert!(host.wait().unwrap().success());
    let mut said = Vec::new();
    std::io::Read::read_to_end(&mut to_firefox, &mut said).unwrap();
    assert!(said.is_empty(), "the host wrote to Firefox");
    let start = Instant::now();
    while live.extension_connected {
        assert!(start.elapsed() < Duration::from_secs(5), "the app did not notice");
        live.poll(&mut scene, &renderer);
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("the app noticed Firefox leave");
    end_isolation(rt);
}
