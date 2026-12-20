//! Finds what is open on this computer: screenshots of open windows (on
//! Linux via the niri compositor's IPC, on Windows via the Win32 API) and the open Firefox tabs (from Firefox's session
//! file). Nothing leaves the machine; temporary screenshots are deleted as
//! soon as they are read, and the clipboard, which niri overwrites with
//! every screenshot, is put back afterwards.

use image::RgbaImage;
use serde_json::Value;
use std::path::PathBuf;
use std::time::SystemTime;
#[cfg(not(windows))]
use std::io::{Read, Write};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::Duration;
#[cfg(not(windows))]
use std::time::Instant;

#[cfg(windows)]
#[path = "capture_win.rs"]
mod win;

/// An open window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinInfo {
    /// niri's window id, or the HWND on Windows.
    pub id: u64,
    pub app_id: String,
    pub title: String,
}

impl WinInfo {
    /// The name it goes by: its title, or its app when it has none.
    pub fn name(&self) -> String {
        if self.title.trim().is_empty() { self.app_id.clone() } else { self.title.clone() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    /// The Firefox extension's tab id; None for tabs read from the session
    /// file, which cannot be switched to or closed.
    pub id: Option<u64>,
    pub title: String,
    pub domain: String,
    pub pinned: bool,
    pub last_accessed: i64,
    /// Where it is in Firefox, for tabs read from the session file.
    pub place: Option<TabPlace>,
}

/// Where a tab is in Firefox, as its session file tells.
#[derive(Clone, Debug, PartialEq)]
pub struct TabPlace {
    /// The profile folder of the Firefox it is in.
    pub profile: PathBuf,
    /// Its window (in the file's order), and the title of the tab that
    /// window shows (its window's title starts with it).
    pub window: usize,
    pub window_shows: String,
    /// Its place among what the tab strip's keyboard focus moves through:
    /// tabs, and tab groups' labels. None in a collapsed group.
    pub item: Option<usize>,
    /// Its place among the tabs shown in the strip (what Alt+1..8 count),
    /// and how many there are.
    pub tab: Option<usize>,
    pub tabs: usize,
    /// The titles of the tabs just before and after it there (None for a
    /// group's label, or nothing): to tell where Firefox went if its tabs
    /// changed since it saved them.
    pub before: Option<String>,
    pub after: Option<String>,
    /// It is the tab its window shows.
    pub selected: bool,
}

#[cfg(not(windows))]
/// Runs a command, capturing stdout, killing it after `timeout`.
/// Returns (exited successfully, stdout).
pub(crate) fn run(cmd: &mut Command, timeout: Duration) -> Option<(bool, Vec<u8>)> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.join().ok()?;
    Some((ok, out))
}

// ---------------------------------------------------------------- clipboard

#[cfg(not(windows))]
enum Clipboard {
    /// wl-clipboard is missing or not responding: leave the clipboard alone.
    Unavailable,
    Empty,
    Saved { mime: String, data: Vec<u8> },
}

#[cfg(not(windows))]
fn save_clipboard() -> Clipboard {
    let Some((ok, types)) = run(Command::new("wl-paste").arg("--list-types"), Duration::from_secs(2)) else {
        return Clipboard::Unavailable;
    };
    if !ok {
        return Clipboard::Empty;
    }
    let types: Vec<String> = String::from_utf8_lossy(&types)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if types.is_empty() {
        return Clipboard::Empty;
    }
    let preferred = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "image/png"];
    let mime = preferred
        .iter()
        .find(|p| types.iter().any(|t| t == *p))
        .map(|s| s.to_string())
        .unwrap_or_else(|| types[0].clone());
    match run(Command::new("wl-paste").args(["--no-newline", "--type", &mime]), Duration::from_secs(3)) {
        Some((true, data)) => Clipboard::Saved { mime, data },
        _ => Clipboard::Unavailable,
    }
}

#[cfg(not(windows))]
fn restore_clipboard(saved: Clipboard) {
    let quiet = |c: &mut Command| {
        c.stdout(Stdio::null()).stderr(Stdio::null());
    };
    match saved {
        Clipboard::Unavailable => {}
        Clipboard::Empty => {
            let mut c = Command::new("wl-copy");
            c.arg("--clear").stdin(Stdio::null());
            quiet(&mut c);
            let _ = c.status();
        }
        Clipboard::Saved { mime, data } => {
            // wl-copy forks a server that keeps the data; the foreground
            // process exits once it has read stdin.
            let mut c = Command::new("wl-copy");
            c.args(["--type", &mime]).stdin(Stdio::piped());
            quiet(&mut c);
            if let Ok(mut child) = c.spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&data);
                }
                let _ = child.wait();
            }
        }
    }
}

// ---------------------------------------------------------------- windows

/// Taking a screenshot has no side effects here. On niri every screenshot
/// also lands in the clipboard (which is put back afterwards), so there
/// windows are only captured when they are new or when asked to.
pub const QUIET_SCREENSHOTS: bool = cfg!(windows);

/// Screenshots up to `max` windows, most recently used first, calling
/// `each` as every one arrives. Returns how many were captured.
pub fn capture_windows(exclude_pid: u32, max: usize, mut each: impl FnMut(WinInfo, RgbaImage)) -> Result<usize, String> {
    let mut wins = list_windows(exclude_pid)?;
    wins.truncate(max);
    let mut count = 0;
    screenshot_windows(wins, |w, img| {
        if let Some(img) = img {
            count += 1;
            each(w, img);
        }
    })?;
    Ok(count)
}

#[cfg(windows)]
pub fn list_windows(exclude_pid: u32) -> Result<Vec<WinInfo>, String> {
    Ok(win::list_windows(exclude_pid))
}

#[cfg(windows)]
/// Screenshots the given windows, calling `each` with every one (None if
/// it could not be captured).
pub fn screenshot_windows(wins: Vec<WinInfo>, mut each: impl FnMut(WinInfo, Option<RgbaImage>)) -> Result<(), String> {
    for w in wins {
        let img = win::grab_window(w.id);
        each(w, img);
    }
    Ok(())
}

#[cfg(windows)]
/// Calls `send` with the open windows, front to back, whenever they change,
/// until it returns false.
pub fn watch_windows(exclude_pid: u32, mut send: impl FnMut(Vec<WinInfo>) -> bool) -> Result<(), String> {
    let mut last: Option<Vec<WinInfo>> = None;
    loop {
        let wins = win::list_windows(exclude_pid);
        if last.as_ref() != Some(&wins) {
            if !send(wins.clone()) {
                return Ok(());
            }
            last = Some(wins);
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

#[cfg(not(windows))]
fn focus_time(w: &Value) -> Option<f64> {
    let t = w.get("focus_timestamp").filter(|t| !t.is_null())?;
    Some(t["secs"].as_f64().unwrap_or(0.0) + t["nanos"].as_f64().unwrap_or(0.0) * 1e-9)
}

#[cfg(not(windows))]
fn parse_window(w: &Value) -> Option<WinInfo> {
    Some(WinInfo {
        id: w["id"].as_u64()?,
        app_id: w["app_id"].as_str().unwrap_or("").to_string(),
        title: w["title"].as_str().unwrap_or("").to_string(),
    })
}

#[cfg(not(windows))]
pub fn list_windows(exclude_pid: u32) -> Result<Vec<WinInfo>, String> {
    let (ok, out) = run(Command::new("niri").args(["msg", "-j", "windows"]), Duration::from_secs(3))
        .ok_or("window capture needs the niri compositor (niri msg was not found)")?;
    if !ok {
        return Err("niri did not answer `niri msg windows`".into());
    }
    let v: Value = serde_json::from_slice(&out).map_err(|e| format!("unexpected niri output: {e}"))?;
    let mut wins = Vec::new();
    for w in v.as_array().ok_or("unexpected niri output")? {
        if w["pid"].as_u64() == Some(exclude_pid as u64) {
            continue;
        }
        if let Some(info) = parse_window(w) {
            wins.push((info, focus_time(w).unwrap_or(0.0)));
        }
    }
    wins.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(wins.into_iter().map(|w| w.0).collect())
}

#[cfg(not(windows))]
/// The open windows as niri's event stream tells of them.
#[derive(Default)]
pub struct NiriWindows {
    /// Every window with the time it last had the focus.
    wins: std::collections::HashMap<u64, (WinInfo, f64)>,
    last: Vec<WinInfo>,
}

#[cfg(not(windows))]
impl NiriWindows {
    fn put(&mut self, w: &Value, exclude_pid: u32) {
        let Some(info) = parse_window(w) else { return };
        if w["pid"].as_u64() == Some(exclude_pid as u64) {
            self.wins.remove(&info.id);
            return;
        }
        let focus = focus_time(w).or_else(|| self.wins.get(&info.id).map(|e| e.1)).unwrap_or(0.0);
        self.wins.insert(info.id, (info, focus));
    }

    /// Applies one line of `niri msg -j event-stream`. True if the windows
    /// changed: opened, closed, retitled or used in a different order.
    pub fn apply(&mut self, line: &str, exclude_pid: u32) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return false };
        if let Some(e) = v.get("WindowsChanged") {
            self.wins.clear();
            for w in e["windows"].as_array().into_iter().flatten() {
                self.put(w, exclude_pid);
            }
        } else if let Some(e) = v.get("WindowOpenedOrChanged") {
            self.put(&e["window"], exclude_pid);
        } else if let Some(e) = v.get("WindowClosed") {
            if let Some(id) = e["id"].as_u64() {
                self.wins.remove(&id);
            }
        } else if let Some(e) = v.get("WindowFocusChanged") {
            if let Some(id) = e["id"].as_u64() {
                let newest = self.wins.values().map(|w| w.1).fold(0.0, f64::max);
                if let Some(w) = self.wins.get_mut(&id) {
                    w.1 = w.1.max(newest + 1e-6);
                }
            }
        } else if let Some(e) = v.get("WindowFocusTimestampChanged") {
            if let (Some(id), Some(t)) = (e["id"].as_u64(), focus_time(e)) {
                if let Some(w) = self.wins.get_mut(&id) {
                    w.1 = t;
                }
            }
        } else {
            return false;
        }
        let mut now: Vec<&(WinInfo, f64)> = self.wins.values().collect();
        now.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.id.cmp(&a.0.id)));
        let now: Vec<WinInfo> = now.into_iter().map(|w| w.0.clone()).collect();
        if now == self.last {
            return false;
        }
        self.last = now;
        true
    }

    /// The open windows, most recently used first.
    pub fn windows(&self) -> &[WinInfo] {
        &self.last
    }
}

#[cfg(not(windows))]
/// Follows niri's event stream and calls `send` with the open windows, most
/// recently used first, whenever they change, until it returns false.
pub fn watch_windows(exclude_pid: u32, mut send: impl FnMut(Vec<WinInfo>) -> bool) -> Result<(), String> {
    use std::io::BufRead;
    let mut empty_runs = 0;
    loop {
        let mut child = Command::new("niri")
            .args(["msg", "-j", "event-stream"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot follow niri: {e}"))?;
        let stdout = child.stdout.take().ok_or("cannot follow niri")?;
        let mut state = NiriWindows::default();
        let mut got_any = false;
        let mut stop = false;
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            got_any = true;
            if state.apply(&line, exclude_pid) && !send(state.windows().to_vec()) {
                stop = true;
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        if stop {
            return Ok(());
        }
        // The stream ended (niri restarted?): follow it again, unless it
        // never worked.
        empty_runs = if got_any { 0 } else { empty_runs + 1 };
        if empty_runs >= 3 {
            return Err("niri's event stream is not available".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(not(windows))]
fn private_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(format!("blackhole-capture-{}", std::process::id()))
}

#[cfg(not(windows))]
fn screenshot_one(dir: &std::path::Path, id: u64) -> Option<RgbaImage> {
    let path = dir.join(format!("w{id}.png"));
    let _ = std::fs::remove_file(&path);
    let id = id.to_string();
    let path_s = path.to_string_lossy().to_string();
    let _ = run(
        Command::new("niri").args([
            "msg",
            "action",
            "screenshot-window",
            "--id",
            &id,
            "--write-to-disk",
            "true",
            "--path",
            &path_s,
        ]),
        Duration::from_secs(3),
    );
    // niri writes the file asynchronously; wait until it decodes.
    let start = Instant::now();
    let img = loop {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
                break Some(img.to_rgba8());
            }
        }
        if start.elapsed() > Duration::from_secs(2) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let _ = std::fs::remove_file(&path);
    img
}

#[cfg(not(windows))]
/// Screenshots the given windows, calling `each` with every one (None if
/// it could not be captured). The clipboard is saved once before and put
/// back once after, however many there are.
pub fn screenshot_windows(wins: Vec<WinInfo>, mut each: impl FnMut(WinInfo, Option<RgbaImage>)) -> Result<(), String> {
    if wins.is_empty() {
        return Ok(());
    }
    let dir = private_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let clipboard = save_clipboard();
    for w in wins {
        let img = screenshot_one(&dir, w.id);
        each(w, img);
    }
    restore_clipboard(clipboard);
    let _ = std::fs::remove_dir(&dir);
    Ok(())
}

// ---------------------------------------------------------------- Firefox tabs

fn session_files() -> Vec<(SystemTime, PathBuf)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for r in [
            ".mozilla/firefox",
            ".config/mozilla/firefox",
            "snap/firefox/common/.mozilla/firefox",
            ".var/app/org.mozilla.firefox/.mozilla/firefox",
            ".librewolf",
        ] {
            roots.push(home.join(r));
        }
    }
    // Windows: %APPDATA%\Mozilla\Firefox\Profiles\<profile>\...
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push(appdata.join("Mozilla").join("Firefox").join("Profiles"));
        roots.push(appdata.join("librewolf").join("Profiles"));
    }
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for e in entries.flatten() {
            for rel in ["sessionstore-backups/recovery.jsonlz4", "sessionstore.jsonlz4"] {
                let p = e.path().join(rel);
                if let Ok(meta) = std::fs::metadata(&p) {
                    if let Ok(t) = meta.modified() {
                        found.push((t, p));
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
}

/// The site a URL is on, without `www.`.
pub fn domain_of(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return String::new();
    };
    if scheme == "file" {
        return "local file".into();
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// A tab's title and address as its session entry has them.
fn tab_shows(tab: &Value) -> Option<(String, String)> {
    let entries = tab["entries"].as_array().filter(|e| !e.is_empty())?;
    let index = tab["index"].as_u64().unwrap_or(entries.len() as u64).max(1) as usize;
    let e = &entries[(index - 1).min(entries.len() - 1)];
    let url = e["url"].as_str().unwrap_or("");
    let title = e["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(url);
    Some((title.to_string(), url.to_string()))
}

/// The tabs in a session file of the Firefox profile `profile`.
fn parse_session(bytes: &[u8], profile: &std::path::Path) -> Result<Vec<Tab>, String> {
    if bytes.len() < 12 || &bytes[..8] != b"mozLz40\0" {
        return Err("not a Firefox session file".into());
    }
    let size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let json = lz4_flex::block::decompress(&bytes[12..], size).map_err(|e| format!("session file: {e}"))?;
    let v: Value = serde_json::from_slice(&json).map_err(|e| format!("session file: {e}"))?;
    let mut tabs = Vec::new();
    for (w, win) in v["windows"].as_array().into_iter().flatten().enumerate() {
        let all = win["tabs"].as_array().map(Vec::as_slice).unwrap_or_default();
        let selected = win["selected"].as_u64().unwrap_or(1).max(1) as usize - 1;
        let window_shows = all.get(selected).and_then(tab_shows).map(|s| s.0).unwrap_or_default();
        let collapsed: std::collections::HashSet<&str> = win["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| g["collapsed"].as_bool() == Some(true))
            .filter_map(|g| g["id"].as_str())
            .collect();
        // The tab strip's keyboard focus moves through pinned tabs, then the
        // others, a group's label before its tabs (of a collapsed group, only
        // the one its window shows): the title of each, None for a label.
        let mut items: Vec<Option<String>> = Vec::new();
        let mut groups_seen = std::collections::HashSet::new();
        let mut placed = Vec::new();
        for (i, tab) in all.iter().enumerate() {
            if tab["hidden"].as_bool() == Some(true) {
                continue;
            }
            let pinned = tab["pinned"].as_bool().unwrap_or(false);
            let group = tab["groupId"].as_str().filter(|_| !pinned);
            if let Some(g) = group
                && groups_seen.insert(g)
            {
                items.push(None);
            }
            let shows = tab_shows(tab);
            let focusable = !group.is_some_and(|g| collapsed.contains(g)) || i == selected;
            let item = focusable.then_some(items.len());
            if focusable {
                items.push(Some(shows.as_ref().map(|s| s.0.clone()).unwrap_or_default()));
            }
            if let Some(shows) = shows {
                placed.push((i, tab, item, shows, pinned));
            }
        }
        let shown = items.iter().filter(|i| i.is_some()).count();
        for (i, tab, item, (title, url), pinned) in placed {
            let near = |d: isize| item.and_then(|k| items.get(k.checked_add_signed(d)?).cloned().flatten());
            let place = TabPlace {
                profile: profile.to_path_buf(),
                window: w,
                window_shows: window_shows.clone(),
                item,
                tab: item.map(|k| items[..k].iter().filter(|i| i.is_some()).count()),
                tabs: shown,
                before: near(-1),
                after: near(1),
                selected: i == selected,
            };
            tabs.push(Tab {
                id: None,
                title,
                domain: domain_of(&url),
                pinned,
                last_accessed: tab["lastAccessed"].as_i64().unwrap_or(0),
                place: Some(place),
            });
        }
    }
    Ok(tabs)
}

/// The newest Firefox session file and when it was written: it changes
/// whenever Firefox saves its session (about every 15 seconds while tabs
/// change).
pub fn session_stamp() -> Option<(SystemTime, PathBuf)> {
    session_files().into_iter().next()
}

/// All open Firefox tabs (from the newest readable session file), most
/// recently used first.
pub fn firefox_tabs_all() -> Result<Vec<Tab>, String> {
    let files = session_files();
    if files.is_empty() {
        return Err("no Firefox session found".into());
    }
    let mut last_err = String::new();
    for (_, path) in files {
        // A profile's sessionstore.jsonlz4, or its sessionstore-backups/recovery.jsonlz4.
        let mut profile = path.parent().unwrap_or(&path);
        if profile.ends_with("sessionstore-backups") {
            profile = profile.parent().unwrap_or(profile);
        }
        match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| parse_session(&b, profile)) {
            Ok(mut tabs) => {
                tabs.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed));
                return Ok(tabs);
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// The open Firefox tabs, most recently used first, at most `max` of them,
/// plus the total number open.
pub fn firefox_tabs(max: usize) -> Result<(Vec<Tab>, usize), String> {
    let mut tabs = firefox_tabs_all()?;
    let total = tabs.len();
    tabs.truncate(max);
    Ok((tabs, total))
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    fn win(id: u64, title: &str, pid: u32, focus: Option<u64>) -> String {
        let ts = match focus {
            Some(s) => format!(r#"{{"secs":{s},"nanos":0}}"#),
            None => "null".into(),
        };
        format!(r#"{{"id":{id},"title":"{title}","app_id":"app{id}","pid":{pid},"workspace_id":1,"is_focused":false,"focus_timestamp":{ts}}}"#)
    }

    fn ids(n: &NiriWindows) -> Vec<u64> {
        n.windows().iter().map(|w| w.id).collect()
    }

    #[test]
    fn niri_events_keep_the_open_windows_in_order() {
        let mut n = NiriWindows::default();
        let me = 999;
        let all = format!(
            r#"{{"WindowsChanged":{{"windows":[{},{},{}]}}}}"#,
            win(1, "one", 10, Some(100)),
            win(2, "two", 11, Some(300)),
            win(3, "us", me, Some(400))
        );
        assert!(n.apply(&all, me));
        assert_eq!(ids(&n), vec![2, 1], "most recent first, our own window left out");

        // Unrelated events change nothing.
        assert!(!n.apply(r#"{"KeyboardLayoutsChanged":{"keyboard_layouts":{"names":[],"current_idx":0}}}"#, me));
        assert!(!n.apply("not json", me));

        // A new window, then focus moving to an old one.
        assert!(n.apply(&format!(r#"{{"WindowOpenedOrChanged":{{"window":{}}}}}"#, win(5, "five", 12, Some(500))), me));
        assert_eq!(ids(&n), vec![5, 2, 1]);
        assert!(n.apply(r#"{"WindowFocusChanged":{"id":1}}"#, me));
        assert_eq!(ids(&n), vec![1, 5, 2]);

        // A new title is a change; the same window again is not.
        assert!(n.apply(&format!(r#"{{"WindowOpenedOrChanged":{{"window":{}}}}}"#, win(2, "two!", 11, Some(300))), me));
        assert_eq!(n.windows().iter().find(|w| w.id == 2).unwrap().title, "two!");
        assert!(!n.apply(&format!(r#"{{"WindowOpenedOrChanged":{{"window":{}}}}}"#, win(2, "two!", 11, Some(300))), me));

        assert!(n.apply(r#"{"WindowClosed":{"id":5}}"#, me));
        assert_eq!(ids(&n), vec![1, 2]);
        assert!(n.apply(r#"{"WindowFocusTimestampChanged":{"id":2,"focus_timestamp":{"secs":9000,"nanos":0}}}"#, me));
        assert_eq!(ids(&n), vec![2, 1]);
    }

    /// Prints what niri reports for a few seconds (needs niri):
    /// cargo test --release -- --ignored --nocapture follow_niri_live
    #[test]
    #[ignore]
    fn follow_niri_live() {
        let start = Instant::now();
        let r = watch_windows(std::process::id(), |wins| {
            println!("{} windows: {:?}", wins.len(), wins.iter().map(|w| (w.id, &w.app_id)).collect::<Vec<_>>());
            start.elapsed() < Duration::from_secs(3)
        });
        println!("ended: {r:?}");
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use serde_json::json;

    fn tab(title: &str, extra: Value) -> Value {
        let mut t = json!({"entries": [{"url": format!("https://{title}.example/"), "title": title}], "index": 1, "lastAccessed": 1});
        for (k, v) in extra.as_object().unwrap() {
            t[k] = v.clone();
        }
        t
    }

    /// Tabs read from a session file know where they are in Firefox's tab
    /// strip: pinned ones first, a group's label before its tabs, hidden
    /// ones and those of a collapsed group left out (but the one shown).
    #[test]
    fn tabs_know_their_place_in_the_tab_strip() {
        let v = json!({"windows": [
            {"selected": 8, "tabs": [
                tab("pinned", json!({"pinned": true})),
                tab("one", json!({})),
                tab("hidden", json!({"hidden": true})),
                tab("g1", json!({"groupId": "a"})),
                tab("g2", json!({"groupId": "a"})),
                tab("c1", json!({"groupId": "b"})),
                tab("two", json!({})),
                tab("c2", json!({"groupId": "c"})),
                tab("c3", json!({"groupId": "c"})),
            ], "groups": [{"id": "a", "collapsed": false}, {"id": "b", "collapsed": true}, {"id": "c", "collapsed": true}]},
            {"selected": 1, "tabs": [tab("other", json!({}))]}
        ]});
        let json = serde_json::to_vec(&v).unwrap();
        let mut bytes = b"mozLz40\0".to_vec();
        bytes.extend_from_slice(&(json.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&lz4_flex::block::compress(&json));
        let profile = std::path::Path::new("/profiles/x.default");
        let tabs = parse_session(&bytes, profile).unwrap();
        let place = |title: &str| tabs.iter().find(|t| t.title == title).unwrap().place.clone().unwrap();
        let s = |t: &str| Some(t.to_string());
        // pinned, one, [a], g1, g2, [b], two, [c], c2
        let want = [
            ("pinned", Some(0), None, s("one")),
            ("one", Some(1), s("pinned"), None),
            ("g1", Some(3), None, s("g2")),
            ("g2", Some(4), s("g1"), None),
            ("c1", None, None, None),
            ("two", Some(6), None, None),
            ("c2", Some(8), None, None),
            ("c3", None, None, None),
        ];
        let shown = ["pinned", "one", "g1", "g2", "two", "c2"];
        for (title, item, before, after) in want {
            let p = place(title);
            assert_eq!((p.item, p.before, p.after), (item, before, after), "{title}");
            assert_eq!((p.tab, p.tabs), (shown.iter().position(|&s| s == title), 6), "{title}");
            assert_eq!((p.window, p.window_shows.as_str(), p.profile.as_path()), (0, "c2", profile), "{title}");
            assert_eq!(p.selected, title == "c2", "{title}");
        }
        assert!(tabs.iter().all(|t| t.title != "hidden"));
        let other = place("other");
        assert_eq!((other.window, other.item, other.selected), (1, Some(0), true));
    }
}
