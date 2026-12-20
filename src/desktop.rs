//! The programs running on the desktop the black hole is on (Linux): read
//! from /proc, to open their likes inside it, and, when asked to, to move
//! Firefox or Discord inside: closed on the desktop as you would close them
//! (so that they keep what they have open), and started again inside.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A process, as /proc/PID/stat tells of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Its controlling terminal (0 for none), as the kernel encodes it.
    pub tty: u32,
    /// When it started, in clock ticks since boot.
    pub start: u64,
    /// Its program's name (at most 15 bytes).
    pub comm: String,
}

/// Reads one /proc/PID/stat line. The name is in parentheses and may hold
/// spaces and parentheses itself, so the fields are counted from the last
/// closing one.
fn parse_stat(pid: u32, stat: &str) -> Option<Proc> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    // From field 3 (state) on.
    let f: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    Some(Proc {
        pid,
        ppid: f.get(1)?.parse().ok()?,
        tty: f.get(4)?.parse().ok()?,
        start: f.get(19)?.parse().ok()?,
        comm,
    })
}

/// All processes (that can be read).
pub fn processes() -> Vec<Proc> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse().ok()?;
            parse_stat(pid, &std::fs::read_to_string(e.path().join("stat")).ok()?)
        })
        .collect()
}

/// Whether a controlling terminal is a pseudo-terminal's (a terminal
/// emulator's window), not the console's.
fn is_pty(tty: u32) -> bool {
    (136..=143).contains(&((tty >> 8) & 0xfff))
}

/// A variable of an environment as /proc/PID/environ holds it.
fn env_var(env: &[u8], name: &str) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;
    let prefix = format!("{name}=");
    env.split(|&b| b == 0)
        .find_map(|kv| kv.strip_prefix(prefix.as_bytes()))
        .map(|v| std::ffi::OsStr::from_bytes(v).to_os_string())
}

/// The Wayland display a process with this environment draws on, as a full
/// path (WAYLAND_DISPLAY is often only a name in XDG_RUNTIME_DIR).
fn display_in(display: Option<OsString>, runtime: Option<OsString>) -> Option<PathBuf> {
    let d = PathBuf::from(display?);
    if d.is_absolute() { Some(d) } else { Some(PathBuf::from(runtime?).join(d)) }
}

/// The display process `pid` draws on.
pub fn display_of(pid: u32) -> Option<PathBuf> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    display_in(env_var(&env, "WAYLAND_DISPLAY"), env_var(&env, "XDG_RUNTIME_DIR"))
}

/// The display the black hole itself is on: its desktop's.
pub fn own_display() -> Option<PathBuf> {
    display_in(std::env::var_os("WAYLAND_DISPLAY"), std::env::var_os("XDG_RUNTIME_DIR"))
}

/// The folders the kitty terminals on the desktop are in: the working
/// folder of each program a kitty there runs in a window (its shell), the
/// oldest first. Only kitties on the black hole's own desktop count, not
/// those inside it.
pub fn kitty_folders() -> Vec<PathBuf> {
    let Some(ours) = own_display() else { return Vec::new() };
    let all = processes();
    let kitties: Vec<u32> = all
        .iter()
        .filter(|p| p.comm == "kitty" && display_of(p.pid).as_ref() == Some(&ours))
        .map(|p| p.pid)
        .collect();
    let mut shells: Vec<&Proc> = all.iter().filter(|p| kitties.contains(&p.ppid) && is_pty(p.tty)).collect();
    shells.sort_by_key(|p| (p.start, p.pid));
    shells.iter().filter_map(|p| std::fs::read_link(format!("/proc/{}/cwd", p.pid)).ok()).collect()
}

/// A kitty session file opening a tab in each folder.
pub fn kitty_session(folders: &[PathBuf]) -> String {
    let mut s = String::new();
    for path in folders.iter().filter_map(|f| f.to_str()).filter(|p| !p.contains('\n')) {
        if !s.is_empty() {
            s.push_str("new_tab\n");
        }
        s.push_str(&format!("cd {path}\nlaunch\n"));
    }
    s
}

/// Writes a session for kitty to open the desktop's terminals' folders as
/// tabs; its path and how many tabs, or None if there are none.
pub fn write_kitty_session(dir: &Path) -> Option<(PathBuf, usize)> {
    let folders = kitty_folders();
    let session = kitty_session(&folders);
    let tabs = session.matches("launch\n").count();
    if tabs == 0 {
        return None;
    }
    let path = dir.join("blackhole-kitty-tabs.session");
    std::fs::write(&path, session).ok()?;
    Some((path, tabs))
}

// ---------------------------------------------------------------- moving inside

/// A program open on the desktop that can move inside.
#[derive(Clone, Debug, PartialEq)]
pub enum OnDesktop {
    /// Firefox: its main process, its program, and its profile folder.
    Firefox { pid: u32, program: PathBuf, profile: PathBuf },
    /// Discord or Vesktop (Electron programs): the main process, what it is
    /// called, and the command line to start it with inside.
    Electron { pid: u32, name: String, start: Vec<String> },
}

impl OnDesktop {
    pub fn name(&self) -> &str {
        match self {
            OnDesktop::Firefox { .. } => "Firefox",
            OnDesktop::Electron { name, .. } => name,
        }
    }

    /// The program to start inside, and its arguments.
    pub fn start_line(&self) -> (String, Vec<String>) {
        match self {
            OnDesktop::Firefox { program, profile, .. } => (
                program.to_string_lossy().into_owned(),
                vec!["--profile".into(), profile.to_string_lossy().into_owned()],
            ),
            OnDesktop::Electron { start, .. } => (start[0].clone(), start[1..].to_vec()),
        }
    }
}

/// Process `pid`'s command line.
fn cmdline(pid: u32) -> Vec<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    raw.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
}

/// Whether process `pid` runs (and is not a zombie waiting to be reaped).
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rfind(')').map(|i| !s[i + 1..].trim_start().starts_with('Z')))
        .unwrap_or(false)
}

/// Whether process `pid` shows its windows on the desktop the black hole
/// is on: the same Wayland display or, for an X11 program, the same X
/// display. Programs inside the black hole are not.
fn on_our_desktop(pid: u32) -> bool {
    let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) else { return false };
    match display_in(env_var(&env, "WAYLAND_DISPLAY"), env_var(&env, "XDG_RUNTIME_DIR")) {
        Some(d) => own_display().is_some_and(|o| o == d),
        None => env_var(&env, "DISPLAY").is_some_and(|x| std::env::var_os("DISPLAY").is_some_and(|o| o == x)),
    }
}

/// The main processes of programs whose process name is one of `names`,
/// on the black hole's desktop: not children of one of them, and not
/// helpers (Chromium's --type=, Firefox's -contentproc).
fn mains_outside(names: &[&str]) -> Vec<Proc> {
    let all = processes();
    let named = |pid: u32| all.iter().any(|q| q.pid == pid && names.contains(&q.comm.as_str()));
    all.iter()
        .filter(|p| names.contains(&p.comm.as_str()) && !named(p.ppid))
        .filter(|p| !cmdline(p.pid).iter().any(|a| a.starts_with("--type=") || a == "-contentproc"))
        .filter(|p| on_our_desktop(p.pid))
        .cloned()
        .collect()
}

/// The names of the programs open on the black hole's desktop, lowercase.
pub fn running_outside() -> std::collections::HashSet<String> {
    processes().into_iter().filter(|p| on_our_desktop(p.pid)).map(|p| p.comm.to_lowercase()).collect()
}

/// Whether program `name` (as a command line starts it) is among `running`
/// (process names are cut to 15 bytes).
pub fn is_running(running: &std::collections::HashSet<String>, name: &str) -> bool {
    let name = name.to_lowercase();
    let cut = name.char_indices().take_while(|(i, c)| i + c.len_utf8() <= 15).last().map_or(0, |(i, c)| i + c.len_utf8());
    running.contains(&name[..cut])
}

/// Whether Firefox profile `profile` is in use by a Firefox inside the black
/// hole (whose programs have `socket` as their WAYLAND_DISPLAY).
pub fn profile_inside(profile: &Path, socket: &str) -> bool {
    let Ok(target) = std::fs::read_link(profile.join("lock")) else { return false };
    let target = target.to_string_lossy();
    let Some(pid) = target.rsplit('+').next().and_then(|p| p.parse::<u32>().ok()) else { return false };
    let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    env_var(&env, "WAYLAND_DISPLAY").is_some_and(|d| d == socket)
}

/// Where Firefox keeps its profiles, under the home folder.
const FIREFOX_ROOTS: [&str; 5] = [
    ".mozilla/firefox",
    ".config/mozilla/firefox",
    "snap/firefox/common/.mozilla/firefox",
    ".var/app/org.mozilla.firefox/.mozilla/firefox",
    ".librewolf",
];

/// The profile folder Firefox process `pid` uses: the one given it with
/// --profile, or the one it has locked (its `lock` link names the process).
fn firefox_profile(pid: u32, home: &Path) -> Option<PathBuf> {
    let args = cmdline(pid);
    for (i, a) in args.iter().enumerate() {
        if let Some(p) = a.strip_prefix("--profile=") {
            return Some(PathBuf::from(p));
        }
        if a == "--profile" || a == "-profile" {
            return args.get(i + 1).map(PathBuf::from);
        }
    }
    let mine = format!("+{pid}");
    FIREFOX_ROOTS.iter().find_map(|root| {
        std::fs::read_dir(home.join(root)).ok()?.flatten().map(|e| e.path()).find(|dir| {
            std::fs::read_link(dir.join("lock")).is_ok_and(|t| t.to_string_lossy().ends_with(&mine))
        })
    })
}

/// Firefox open on the black hole's desktop, if it is (with a profile found).
pub fn firefox_on_desktop() -> Option<OnDesktop> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    mains_outside(&["firefox", "firefox-esr", "firefox-bin"]).into_iter().find_map(|p| {
        let exe = std::fs::read_link(format!("/proc/{}/exe", p.pid)).ok()?;
        // A program replaced by an update since it started is at the same
        // place, new.
        let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
        let profile = firefox_profile(p.pid, &home)?;
        Some(OnDesktop::Firefox { pid: p.pid, program: exe, profile })
    })
}

/// The process names Discord's (or Vesktop's) main process goes by, for
/// the program a .desktop command line starts; None for other programs.
pub fn electron_names(program: &str) -> Option<&'static [&'static str]> {
    match program.to_lowercase().as_str() {
        "discord" => Some(&["Discord"]),
        "discord-ptb" | "discordptb" => Some(&["DiscordPTB"]),
        "discord-canary" | "discordcanary" => Some(&["DiscordCanary"]),
        "vesktop" => Some(&["vesktop"]),
        _ => None,
    }
}

/// The words of a command line from a .desktop file (with its double
/// quotes), the arguments that make an Electron program use Wayland added
/// after the program unless it has them.
pub fn wayland_words(exec: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let (mut word, mut quoted, mut any) = (String::new(), false, false);
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => word.extend(chars.next()),
            c if c.is_whitespace() && !quoted => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    let at = words.iter().position(|w| w != "env" && !w.contains('=')).map_or(words.len(), |i| i + 1);
    let mut extra = Vec::new();
    if !words.iter().any(|w| w.starts_with("--ozone-platform")) {
        extra.push("--ozone-platform=wayland".to_string());
    }
    if !words.iter().any(|w| w.starts_with("--enable-features")) {
        extra.push("--enable-features=WaylandWindowDecorations".to_string());
    }
    words.splice(at.min(words.len())..at.min(words.len()), extra);
    words
}

/// Discord (or Vesktop) as `exec` (its .desktop command line) starts it,
/// if it is open on the black hole's desktop.
pub fn electron_on_desktop(exec: &str, name: &str) -> Option<OnDesktop> {
    let names = electron_names(&crate::search::program_of(exec))?;
    let p = mains_outside(names).into_iter().next()?;
    Some(OnDesktop::Electron { pid: p.pid, name: name.to_string(), start: wayland_words(exec) })
}

/// Waits up to `limit` for `done`.
fn wait_until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The windows niri shows for process `pid`: their ids, the focused one last.
fn niri_windows_of(pid: u32) -> Result<Vec<u64>, String> {
    let (ok, out) = crate::capture::run(Command::new("niri").args(["msg", "-j", "windows"]), Duration::from_secs(3))
        .ok_or("closing it on the desktop needs the niri compositor")?;
    if !ok {
        return Err("niri did not list the windows".into());
    }
    let v: Value = serde_json::from_slice(&out).map_err(|e| format!("niri's window list: {e}"))?;
    let mut wins: Vec<(bool, u64)> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["pid"].as_u64() == Some(pid as u64))
        .filter_map(|w| Some((w["is_focused"].as_bool().unwrap_or(false), w["id"].as_u64()?)))
        .collect();
    wins.sort();
    Ok(wins.into_iter().map(|w| w.1).collect())
}

/// Asks niri to close window `id`, as its close button would.
fn niri_close(id: u64) -> Result<(), String> {
    let line = ["msg", "action", "close-window", "--id", &id.to_string()];
    match crate::capture::run(Command::new("niri").args(line), Duration::from_secs(3)) {
        Some((true, _)) => Ok(()),
        _ => Err("niri did not close the window".into()),
    }
}

/// Closes Firefox's windows on the desktop one by one, the one in front
/// last, and waits for it to quit: it saves its session on the way, the
/// last window as open and the others as closed just before. Then has it
/// reopen them all, once. Returns what to tell when it opens inside.
fn quit_firefox(pid: u32, profile: &Path) -> Result<String, String> {
    let t0 = now_ms();
    let wins = niri_windows_of(pid)?;
    if wins.is_empty() {
        return Err("Firefox has no window on your desktop to close".into());
    }
    for id in wins {
        niri_close(id)?;
        let gone = || !alive(pid) || niri_windows_of(pid).is_ok_and(|w| !w.contains(&id));
        if !wait_until(Duration::from_secs(15), gone) {
            return Err("Firefox did not close on your desktop: it may be asking you something there".into());
        }
    }
    if !wait_until(Duration::from_secs(40), || !alive(pid)) {
        return Err("Firefox is still running on your desktop after its windows closed".into());
    }
    // Its profile unlocked, too.
    wait_until(Duration::from_secs(5), || std::fs::symlink_metadata(profile.join("lock")).is_err());
    let back = reopen_closed_windows(profile, t0.saturating_sub(500));
    let once = restore_once(profile);
    Ok(match (back, once) {
        (Ok(0), Ok(())) => "Firefox is opening inside with your tabs".into(),
        (Ok(n), Ok(())) => format!("Firefox is opening inside with your {} windows and their tabs", n + 1),
        (Err(e), Ok(())) => {
            format!("Firefox is opening inside; your other windows are in its History, Recently closed windows ({e})")
        }
        (_, Err(e)) => format!("Firefox is opening inside; History, Restore previous session brings back your tabs ({e})"),
    })
}

/// Quits an Electron program on the desktop as its own Quit would (it
/// does so on SIGTERM), and waits for it and its helpers to end.
fn quit_electron(pid: u32, name: &str) -> Result<String, String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let ok = Command::new("kill").args(["-TERM", &pid.to_string()]).status().is_ok_and(|s| s.success());
    if !ok {
        return Err(format!("could not close {name} on your desktop"));
    }
    let helpers_gone = || {
        let Some(exe) = &exe else { return true };
        !processes().iter().any(|p| std::fs::read_link(format!("/proc/{}/exe", p.pid)).ok().as_ref() == Some(exe))
    };
    if !wait_until(Duration::from_secs(20), || !alive(pid) && helpers_gone()) {
        return Err(format!("{name} did not quit on your desktop"));
    }
    Ok(format!("{name} is opening inside, still signed in"))
}

/// Moves `what` inside: closes it on the desktop, waits for it to quit,
/// and starts `start` (a command for inside). `tell` hears how it went.
pub fn move_inside(what: OnDesktop, mut start: Command, tell: impl Fn(String)) {
    let quit = match &what {
        OnDesktop::Firefox { pid, profile, .. } => quit_firefox(*pid, profile),
        OnDesktop::Electron { pid, name, .. } => quit_electron(*pid, name),
    };
    match quit {
        Err(e) => tell(e),
        Ok(note) => match start.spawn() {
            Ok(mut child) => {
                tell(note);
                let _ = child.wait();
            }
            Err(e) => tell(format!("could not start {} inside: {e}", what.name())),
        },
    }
}

// ------------------------------------------------ Firefox's session and prefs

/// The JSON in a Firefox mozLz4 file.
pub fn read_mozlz4(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[..8] != b"mozLz40\0" {
        return Err("not a Firefox session file".into());
    }
    let size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    lz4_flex::block::decompress(&bytes[12..], size).map_err(|e| format!("session file: {e}"))
}

pub fn write_mozlz4(json: &[u8]) -> Vec<u8> {
    let mut out = b"mozLz40\0".to_vec();
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&lz4_flex::block::compress(json));
    out
}

/// Moves the windows Firefox's session file lists as closed at or after
/// `since` (ms since 1970) back among its open windows, after those: how
/// many. The file as it was is kept in the black hole's own folder.
pub fn reopen_closed_windows(profile: &Path, since: u64) -> Result<usize, String> {
    let path = profile.join("sessionstore.jsonlz4");
    let bytes = std::fs::read(&path).map_err(|e| format!("its session file: {e}"))?;
    let mut v: Value = serde_json::from_slice(&read_mozlz4(&bytes)?).map_err(|e| format!("its session file: {e}"))?;
    if crate::debug() {
        let at: Vec<String> = v["_closedWindows"].as_array().into_iter().flatten().map(|w| w["closedAt"].to_string()).collect();
        let open = v["windows"].as_array().map_or(0, Vec::len);
        eprintln!("[debug] session: {open} windows open, closed at {at:?}; moving those since {since}");
    }
    let Some(closed) = v.get_mut("_closedWindows").and_then(Value::as_array_mut) else { return Ok(0) };
    let (back, keep): (Vec<Value>, Vec<Value>) =
        closed.drain(..).partition(|w| w["closedAt"].as_f64().is_some_and(|t| t >= since as f64));
    *closed = keep;
    if back.is_empty() {
        return Ok(0);
    }
    let n = back.len();
    let Some(open) = v.get_mut("windows").and_then(Value::as_array_mut) else {
        return Err("its session file has no windows".into());
    };
    // Listed newest first: they open again in the order they were in.
    for mut w in back.into_iter().rev() {
        if let Some(o) = w.as_object_mut() {
            o.remove("closedAt");
            o.remove("closedId");
        }
        open.push(w);
    }
    if let Some(dir) = crate::apps::data_dir() {
        let _ = std::fs::write(dir.join("firefox-session-before-moving.jsonlz4"), &bytes);
    }
    let json = serde_json::to_vec(&v).map_err(|e| e.to_string())?;
    write_replacing(&path, &write_mozlz4(&json))?;
    Ok(n)
}

/// Writes `path` whole or not at all (a new file renamed over it).
fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("blackhole-new");
    std::fs::write(&tmp, bytes).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("could not replace {}: {e}", path.display()))
}

/// A pref's value as prefs.js sets it (the last setting wins).
fn pref_value(prefs: &str, name: &str) -> Option<String> {
    let start = format!("user_pref(\"{name}\",");
    prefs.lines().rev().find_map(|l| {
        let rest = l.trim().strip_prefix(&start)?;
        Some(rest.trim().trim_end_matches(';').trim_end_matches(')').trim().to_string())
    })
}

/// Has Firefox restore its last session at its next start (once: it turns
/// this off again), unless it always does.
pub fn restore_once(profile: &Path) -> Result<(), String> {
    use std::io::Write;
    let path = profile.join("prefs.js");
    let prefs = std::fs::read_to_string(&path).unwrap_or_default();
    if pref_value(&prefs, "browser.startup.page").as_deref() == Some("3") {
        return Ok(());
    }
    let nl = if prefs.is_empty() || prefs.ends_with('\n') { "" } else { "\n" };
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .and_then(|mut f| writeln!(f, "{nl}user_pref(\"browser.sessionstore.resume_session_once\", true);"))
        .map_err(|e| format!("could not write its prefs: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_are_read_from_the_last_parenthesis() {
        let line = "4242 (my (odd) prog) S 17 4242 4242 34816 4242 4194304 1 2 3 4 5 6 7 8 20 0 1 0 9771646 1 2";
        let p = parse_stat(4242, line).unwrap();
        assert_eq!(p.comm, "my (odd) prog");
        assert_eq!((p.ppid, p.tty, p.start), (17, 34816, 9771646));
        assert!(is_pty(p.tty), "/dev/pts/0");
        assert!(!is_pty(1025), "/dev/tty1");
        assert!(parse_stat(1, "1 (init").is_none());
    }

    #[test]
    fn displays_are_full_paths() {
        let env = b"HOME=/h\0WAYLAND_DISPLAY=wayland-1\0XDG_RUNTIME_DIR=/run/user/1000\0";
        let d = display_in(env_var(env, "WAYLAND_DISPLAY"), env_var(env, "XDG_RUNTIME_DIR"));
        assert_eq!(d, Some(PathBuf::from("/run/user/1000/wayland-1")));
        let abs = display_in(Some("/tmp/x/blackhole-1".into()), None);
        assert_eq!(abs, Some(PathBuf::from("/tmp/x/blackhole-1")));
        assert_eq!(env_var(env, "WAYLAND"), None);
    }

    #[test]
    fn a_session_has_a_tab_per_folder() {
        let s = kitty_session(&[PathBuf::from("/home/me"), PathBuf::from("/home/me/a b"), PathBuf::from("/bad\nname")]);
        assert_eq!(s, "cd /home/me\nlaunch\nnew_tab\ncd /home/me/a b\nlaunch\n");
        assert_eq!(kitty_session(&[]), "");
    }

    fn session(windows: Value, closed: Value) -> Vec<u8> {
        let v = serde_json::json!({"version": ["sessionrestore", 1], "windows": windows, "_closedWindows": closed, "selectedWindow": 1});
        write_mozlz4(&serde_json::to_vec(&v).unwrap())
    }

    #[test]
    fn windows_closed_on_the_way_out_open_again() {
        let dir = std::env::temp_dir().join(format!("blackhole-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sessionstore.jsonlz4");
        let closed = serde_json::json!([
            {"tabs": [{"t": "b"}], "closedAt": 5000, "closedId": 2},
            {"tabs": [{"t": "c"}], "closedAt": 4000, "closedId": 1},
            {"tabs": [{"t": "old"}], "closedAt": 100, "closedId": 0},
        ]);
        std::fs::write(&file, session(serde_json::json!([{"tabs": [{"t": "a"}]}]), closed)).unwrap();
        assert_eq!(reopen_closed_windows(&dir, 3000).unwrap(), 2);
        let v: Value = serde_json::from_slice(&read_mozlz4(&std::fs::read(&file).unwrap()).unwrap()).unwrap();
        let tabs = |list: &Value| list.as_array().unwrap().iter().map(|w| w["tabs"][0]["t"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(tabs(&v["windows"]), ["a", "c", "b"], "the open one, then the others as they were closed");
        assert_eq!(tabs(&v["_closedWindows"]), ["old"]);
        assert!(v["windows"][1].get("closedAt").is_none());
        // Nothing new: the file stays as it is.
        let before = std::fs::read(&file).unwrap();
        assert_eq!(reopen_closed_windows(&dir, 3000).unwrap(), 0);
        assert_eq!(std::fs::read(&file).unwrap(), before);

        // The pref, once; not when Firefox restores every time anyway.
        let prefs = dir.join("prefs.js");
        std::fs::write(&prefs, "user_pref(\"a.b\", 1);").unwrap();
        restore_once(&dir).unwrap();
        let text = std::fs::read_to_string(&prefs).unwrap();
        assert_eq!(text, "user_pref(\"a.b\", 1);\nuser_pref(\"browser.sessionstore.resume_session_once\", true);\n");
        assert_eq!(pref_value(&text, "browser.sessionstore.resume_session_once").as_deref(), Some("true"));
        std::fs::write(&prefs, "user_pref(\"browser.startup.page\", 3);\n").unwrap();
        restore_once(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&prefs).unwrap(), "user_pref(\"browser.startup.page\", 3);\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn electron_programs_start_on_wayland() {
        assert_eq!(
            wayland_words("/usr/bin/discord --url --"),
            ["/usr/bin/discord", "--ozone-platform=wayland", "--enable-features=WaylandWindowDecorations", "--url", "--"]
        );
        let v = wayland_words("/opt/Vesktop/vesktop --ozone-platform=wayland --enable-features=WaylandWindowDecorations");
        assert_eq!(v.len(), 3, "{v:?}");
        assert_eq!(wayland_words("env A=1 \"/opt/my app/x\" --y"), ["env", "A=1", "/opt/my app/x", "--ozone-platform=wayland", "--enable-features=WaylandWindowDecorations", "--y"]);
        assert_eq!(electron_names("Discord"), Some(&["Discord"][..]));
        assert_eq!(electron_names("kitty"), None);
        let running: std::collections::HashSet<String> = ["firefox-esr".to_string(), "discord".into(), "a-very-long-pro".into()].into();
        assert!(is_running(&running, "Firefox-ESR") && is_running(&running, "a-very-long-program"));
        assert!(!is_running(&running, "kitty"));
    }

    #[test]
    fn firefox_s_profile_is_the_one_it_locked() {
        let home = std::env::temp_dir().join(format!("blackhole-ffhome-{}", std::process::id()));
        let a = home.join(".mozilla/firefox/abc.default");
        let b = home.join(".mozilla/firefox/xyz.default-esr");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::os::unix::fs::symlink("127.0.1.1:+4242424", a.join("lock")).unwrap();
        // This test's own process stands in for Firefox.
        let me = std::process::id();
        std::os::unix::fs::symlink(format!("127.0.1.1:+{me}"), b.join("lock")).unwrap();
        assert_eq!(firefox_profile(me, &home), Some(b));
        assert_eq!(firefox_profile(4242425, &home), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An Electron-like program (Chromium, with a profile of the test's own,
    /// on a test compositor) draws its page inside, colours right, and quits
    /// on its own when asked as Discord is, helpers and all, and unlocks its
    /// profile:
    /// cargo test --release -- --ignored --nocapture electron_like_programs_quit
    #[test]
    #[ignore]
    fn electron_like_programs_quit() {
        let fonts = std::sync::Arc::new(crate::art::Fonts::load());
        let host = crate::inside::Inside::start(fonts).unwrap();
        let dir = std::env::temp_dir().join(format!("blackhole-chromium-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = host
            .command("chromium")
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .args(["--no-first-run", "--no-default-browser-check", "--disable-background-networking"])
            .args(["--disable-component-update", "--disable-sync", "--ozone-platform=wayland"])
            .arg("data:text/html,<body style='background:rgb(200,40,40)'>")
            .env("HOME", &dir)
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("no-bus").display()))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let gpu = crate::inside::tests::gpu_buffers;
        let gpu_before = gpu();
        let shown = crate::inside::tests::wait_for(&host, 60.0, || {
            host.events().into_iter().find_map(|e| match e {
                crate::inside::FromInside::Opened { app, .. } => Some(app),
                _ => None,
            })
        });
        let app = shown.expect("Chromium's window");
        let picture = crate::inside::tests::latest(&host, app, 4.0).expect("a picture of Chromium's window");
        let out = std::env::var_os("BLACKHOLE_TEST_OUT").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
        crate::inside::tests::save(&picture, &out.join("inside-chromium.png"));
        let red = picture.rgba.chunks(4).filter(|c| c[0].abs_diff(200) < 12 && c[1].abs_diff(40) < 12 && c[2].abs_diff(40) < 12).count();
        let all = picture.rgba.len() / 4;
        println!("{} GPU buffers; {}x{} picture, {red} of {all} pixels the page's red", gpu() - gpu_before, picture.width, picture.height);
        assert!(red > all / 2, "the page shows, red as it is");
        let helpers = processes().iter().filter(|p| p.ppid == pid).count();
        let t0 = Instant::now();
        let r = quit_electron(pid, "Chromium");
        let status = child.wait().unwrap();
        println!("{r:?} after {:.1}s; {helpers} helpers before; exit {status:?}", t0.elapsed().as_secs_f64());
        assert!(r.is_ok());
        assert!(!dir.join("profile/SingletonLock").exists(), "its profile is unlocked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lists what T would open inside (reads this computer's processes;
    /// changes nothing): cargo test --release -- --ignored --nocapture kitty_folders_here
    #[test]
    #[ignore]
    fn kitty_folders_here() {
        println!("on {:?}: {} kitty tabs", own_display(), kitty_folders().len());
    }
}
