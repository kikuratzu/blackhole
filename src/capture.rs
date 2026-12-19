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
#[cfg(not(windows))]
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "capture_win.rs"]
mod win;
#[cfg(windows)]
pub use win::{capture_windows, close_window, focus_window};

pub struct Shot {
    /// niri's window id, or the HWND on Windows.
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub image: RgbaImage,
}

pub struct Tab {
    pub title: String,
    pub domain: String,
    pub pinned: bool,
    pub last_accessed: i64,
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

#[cfg(not(windows))]
struct WinInfo {
    id: u64,
    app_id: String,
    title: String,
    focus: f64,
}

#[cfg(not(windows))]
fn list_windows(exclude_pid: u32) -> Result<Vec<WinInfo>, String> {
    let (ok, out) = run(Command::new("niri").args(["msg", "-j", "windows"]), Duration::from_secs(3))
        .ok_or("window capture needs the niri compositor (niri msg was not found)")?;
    if !ok {
        return Err("niri did not answer `niri msg windows`".into());
    }
    let v: Value = serde_json::from_slice(&out).map_err(|e| format!("unexpected niri output: {e}"))?;
    let mut wins = Vec::new();
    for w in v.as_array().ok_or("unexpected niri output")? {
        let Some(id) = w["id"].as_u64() else { continue };
        if w["pid"].as_u64() == Some(exclude_pid as u64) {
            continue;
        }
        let focus = w["focus_timestamp"]["secs"].as_f64().unwrap_or(0.0)
            + w["focus_timestamp"]["nanos"].as_f64().unwrap_or(0.0) * 1e-9;
        wins.push(WinInfo {
            id,
            app_id: w["app_id"].as_str().unwrap_or("").to_string(),
            title: w["title"].as_str().unwrap_or("").to_string(),
            focus,
        });
    }
    wins.sort_by(|a, b| b.focus.total_cmp(&a.focus));
    Ok(wins)
}

#[cfg(not(windows))]
fn niri_action(action: &str, id: u64) -> Result<(), String> {
    let id = id.to_string();
    match run(Command::new("niri").args(["msg", "action", action, "--id", &id]), Duration::from_secs(3)) {
        Some((true, _)) => Ok(()),
        Some((false, _)) => Err(format!("niri refused to {action} window {id}")),
        None => Err("niri msg was not found".into()),
    }
}

#[cfg(not(windows))]
/// Brings a window into view and gives it the keyboard.
pub fn focus_window(id: u64) -> Result<(), String> {
    niri_action("focus-window", id)
}

#[cfg(not(windows))]
/// Asks a window to close, as its close button does: the app may still ask
/// about unsaved work.
pub fn close_window(id: u64) -> Result<(), String> {
    niri_action("close-window", id)
}

#[cfg(not(windows))]
fn private_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(format!("blackhole-capture-{}", std::process::id()))
}

#[cfg(not(windows))]
/// Screenshots up to `max` windows, most recently focused first, calling
/// `each` as every one arrives. Returns how many were captured.
pub fn capture_windows(exclude_pid: u32, max: usize, mut each: impl FnMut(Shot)) -> Result<usize, String> {
    let mut wins = list_windows(exclude_pid)?;
    wins.truncate(max);
    if wins.is_empty() {
        return Ok(0);
    }
    let dir = private_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }

    let clipboard = save_clipboard();
    let mut count = 0;
    for w in wins {
        let path = dir.join(format!("w{}.png", w.id));
        let _ = std::fs::remove_file(&path);
        let id = w.id.to_string();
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
        if let Some(image) = img {
            count += 1;
            each(Shot { id: w.id, app_id: w.app_id, title: w.title, image });
        }
    }
    restore_clipboard(clipboard);
    let _ = std::fs::remove_dir(&dir);
    Ok(count)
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

fn domain_of(url: &str) -> String {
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

fn parse_session(bytes: &[u8]) -> Result<Vec<Tab>, String> {
    if bytes.len() < 12 || &bytes[..8] != b"mozLz40\0" {
        return Err("not a Firefox session file".into());
    }
    let size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let json = lz4_flex::block::decompress(&bytes[12..], size).map_err(|e| format!("session file: {e}"))?;
    let v: Value = serde_json::from_slice(&json).map_err(|e| format!("session file: {e}"))?;
    let mut tabs = Vec::new();
    for win in v["windows"].as_array().into_iter().flatten() {
        for tab in win["tabs"].as_array().into_iter().flatten() {
            if tab["hidden"].as_bool() == Some(true) {
                continue;
            }
            let Some(entries) = tab["entries"].as_array() else { continue };
            if entries.is_empty() {
                continue;
            }
            let index = tab["index"].as_u64().unwrap_or(entries.len() as u64).max(1) as usize;
            let e = &entries[(index - 1).min(entries.len() - 1)];
            let url = e["url"].as_str().unwrap_or("");
            let title = e["title"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(url);
            tabs.push(Tab {
                title: title.to_string(),
                domain: domain_of(url),
                pinned: tab["pinned"].as_bool().unwrap_or(false),
                last_accessed: tab["lastAccessed"].as_i64().unwrap_or(0),
            });
        }
    }
    Ok(tabs)
}

/// The open Firefox tabs, most recently used first, at most `max` of them,
/// plus the total number open.
pub fn firefox_tabs(max: usize) -> Result<(Vec<Tab>, usize), String> {
    let files = session_files();
    if files.is_empty() {
        return Err("no Firefox session found".into());
    }
    let mut last_err = String::new();
    for (_, path) in files {
        match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| parse_session(&b)) {
            Ok(mut tabs) => {
                let total = tabs.len();
                tabs.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed));
                tabs.truncate(max);
                return Ok((tabs, total));
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}
