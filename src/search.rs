//! The search bar: the windows of programs inside, the panels of the
//! desktop's windows and Firefox tabs, and the programs installed on this
//! computer, found as you type. Enter goes to what is chosen, or starts it
//! inside.

use crate::scene::{Kind, Scene, Source};
use std::path::{Path, PathBuf};

/// What a result is.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// A panel: a program's window inside, or a desktop window or tab.
    Panel(Source),
    /// An installed program, from its .desktop file.
    Program(Program),
}

/// A program installed on this computer, as its .desktop file describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    /// The .desktop file's name, without the extension.
    pub id: String,
    pub name: String,
    /// The command line, without the file and URL placeholders.
    pub exec: String,
    /// It runs in a terminal.
    pub terminal: bool,
    /// More words it is found by (its generic name and keywords).
    pub words: String,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub found: Found,
    pub title: String,
    pub detail: String,
    /// What kind of thing it is, as shown: Inside, Window, Tab or Program.
    pub tag: &'static str,
    /// Its rank before matching: what was used last comes first.
    order: usize,
}

#[derive(Default)]
pub struct Search {
    pub open: bool,
    pub query: String,
    entries: Vec<Entry>,
    /// The best matches, as indices into `entries`.
    results: Vec<usize>,
    pub selected: usize,
    /// The installed programs, read when the search first opens.
    programs: Option<Vec<Program>>,
    /// A result chosen once that needs choosing again to go ahead (moving a
    /// program inside closes it on the desktop), with what to tell.
    pub confirm: Option<(Found, String)>,
}

/// Results shown at most.
pub const SHOWN: usize = 8;

impl Search {
    /// Opens the search over what is there now.
    pub fn open(&mut self, scene: &Scene, inside_order: &[u32]) {
        if self.programs.is_none() {
            self.programs = Some(installed_programs());
        }
        self.open = true;
        self.query.clear();
        self.confirm = None;
        self.gather(scene, inside_order);
        self.refresh();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.confirm = None;
        self.entries.clear();
        self.results.clear();
    }

    /// Takes in what is there now (panels come and go while it is open).
    pub fn gather(&mut self, scene: &Scene, inside_order: &[u32]) {
        let mut entries = Vec::new();
        for (i, p) in scene.panels.iter().enumerate() {
            if p.leaving || p.dead {
                continue;
            }
            let (tag, detail, order) = match p.source {
                Source::App(id) => {
                    let recent = inside_order.iter().position(|&a| a == id).unwrap_or(inside_order.len());
                    ("Inside", p.label.clone(), recent)
                }
                Source::Window(_) | Source::Static if p.kind == Kind::Window => {
                    ("Window", p.label.split('\u{1f}').next().unwrap_or("").to_string(), 1000 + i)
                }
                Source::Tab(_) | Source::Session(_) | Source::Static => {
                    ("Tab", p.label.split('\u{1f}').nth(1).unwrap_or("").to_string(), 2000 + i)
                }
                Source::Window(_) => continue,
            };
            entries.push(Entry { found: Found::Panel(p.source), title: p.title.clone(), detail, tag, order });
        }
        for (k, prog) in self.programs.iter().flatten().enumerate() {
            entries.push(Entry {
                found: Found::Program(prog.clone()),
                title: prog.name.clone(),
                detail: String::new(),
                tag: "Program",
                order: 10_000 + k,
            });
        }
        self.entries = entries;
    }

    /// Matches the query again.
    pub fn refresh(&mut self) {
        let words: Vec<String> = self.query.split_whitespace().map(str::to_lowercase).collect();
        let mut scored: Vec<(i64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                if words.is_empty() {
                    // Nothing typed: what is open, programs inside first.
                    return (e.tag != "Program").then_some((-(e.order as i64), i));
                }
                let extra = match &e.found {
                    Found::Program(p) => format!("{} {}", p.id, p.words),
                    Found::Panel(_) => String::new(),
                };
                let s = score(&words, &e.title, &format!("{} {extra}", e.detail))?;
                let kind = match e.tag {
                    "Inside" => 30,
                    "Program" => 0,
                    _ => 10,
                };
                Some((s * 100 + kind * 10 - (e.order as i64 % 1000).min(99) / 10, i))
            })
            .collect();
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        self.results = scored.into_iter().map(|(_, i)| i).take(SHOWN).collect();
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
        self.confirm = None;
    }

    /// Puts `note`'s word beside the programs it has one for.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn note_programs(&mut self, note: impl Fn(&Program) -> Option<String>) {
        for e in &mut self.entries {
            if let Found::Program(p) = &e.found
                && let Some(n) = note(p)
            {
                e.detail = n;
            }
        }
    }

    pub fn results(&self) -> impl Iterator<Item = &Entry> {
        self.results.iter().map(|&i| &self.entries[i])
    }

    pub fn chosen(&self) -> Option<&Entry> {
        self.results.get(self.selected).map(|&i| &self.entries[i])
    }

    pub fn type_text(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if !text.is_empty() {
            self.query.push_str(&text);
            self.selected = 0;
            self.refresh();
        }
    }

    pub fn backspace(&mut self) {
        if self.query.pop().is_some() {
            self.selected = 0;
            self.refresh();
        }
    }

    pub fn step(&mut self, by: i32) {
        let n = self.results.len() as i32;
        if n > 0 {
            self.selected = (self.selected as i32 + by).rem_euclid(n) as usize;
            self.confirm = None;
        }
    }
}

/// How well every word of a query matches a title (and, for less, its
/// details): None if one does not. Whole titles beat word starts, which
/// beat matches inside words.
fn score(words: &[String], title: &str, detail: &str) -> Option<i64> {
    let title = title.to_lowercase();
    let detail = detail.to_lowercase();
    let mut total = 0;
    for w in words {
        let in_title = word_score(w, &title);
        let in_detail = word_score(w, &detail).map(|s| s / 2);
        total += in_title.max(in_detail)?;
    }
    Some(total)
}

fn word_score(word: &str, text: &str) -> Option<i64> {
    if text.starts_with(word) {
        return Some(if text.len() == word.len() { 12 } else { 10 });
    }
    let mut best = None;
    for (at, _) in text.match_indices(word) {
        let start = text[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        best = best.max(Some(if start { 7 } else { 3 }));
    }
    best
}

// ---------------------------------------------------------------- programs

/// The folders programs' shared files are in, the user's own first.
fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_home
        .into_iter()
        .chain(data_dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .collect()
}

/// The folders .desktop files are in, the user's own first.
fn application_dirs() -> Vec<PathBuf> {
    data_dirs().into_iter().map(|d| d.join("applications")).collect()
}

/// The command a program the session bus starts runs as. Some .desktop files
/// (GNOME's Maps and Weather) have the bus start their program (`gapplication
/// launch org.gnome.Maps`), and the bus starts it on the desktop; run as its
/// D-Bus service file says, it opens where it is started.
pub fn direct_command(exec: &str) -> Option<String> {
    direct_command_in(exec, &data_dirs())
}

fn direct_command_in(exec: &str, dirs: &[PathBuf]) -> Option<String> {
    let mut words = exec.split_whitespace();
    let program = words.next()?;
    if Path::new(program).file_name()? != "gapplication" || words.next()? != "launch" {
        return None;
    }
    let id = words.next()?;
    if id.contains('/') || id.starts_with('.') {
        return None;
    }
    let file = dirs.iter().map(|d| d.join("dbus-1/services").join(format!("{id}.service"))).find(|f| f.is_file())?;
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find_map(|l| l.trim().strip_prefix("Exec="))?;
    // As a service it would wait to be asked for a window; run plainly, it opens one.
    let command: Vec<&str> = line.split_whitespace().filter(|w| *w != "--gapplication-service").chain(words).collect();
    (!command.is_empty()).then(|| command.join(" "))
}

/// The programs installed (that show in menus), by name.
pub fn installed_programs() -> Vec<Program> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in application_dirs() {
        let mut files = Vec::new();
        collect_desktop_files(&dir, &dir, &mut files, 0);
        for (id, path) in files {
            // The first of an id wins: the user's own over the system's.
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(p) = std::fs::read_to_string(&path).ok().and_then(|text| parse_desktop(&id, &text)) {
                out.push(p);
            }
        }
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

fn collect_desktop_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>, depth: u32) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() && depth < 2 {
            collect_desktop_files(root, &path, out, depth + 1);
        } else if path.extension().is_some_and(|x| x == "desktop") {
            // Files in subfolders have ids with dashes for slashes.
            let rel = path.strip_prefix(root).unwrap_or(&path).with_extension("");
            let id = rel.to_string_lossy().replace('/', "-");
            out.push((id, path));
        }
    }
}

/// Reads a .desktop file's main section: None for what is not a program
/// shown in menus.
pub fn parse_desktop(id: &str, text: &str) -> Option<Program> {
    let mut in_main = false;
    let (mut name, mut exec, mut generic, mut keywords) = (None, None, String::new(), String::new());
    let (mut app, mut hidden, mut terminal) = (false, false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Type" => app = v == "Application",
            "Name" => name = Some(v.to_string()),
            "GenericName" => generic = v.to_string(),
            "Keywords" => keywords = v.replace(';', " "),
            "Exec" => exec = Some(v.to_string()),
            "NoDisplay" | "Hidden" if v == "true" => hidden = true,
            "Terminal" => terminal = v == "true",
            _ => {}
        }
    }
    if !app || hidden {
        return None;
    }
    let exec = clean_exec(&exec?);
    if exec.is_empty() {
        return None;
    }
    Some(Program { id: id.to_string(), name: name?, exec, terminal, words: format!("{generic} {keywords}") })
}

/// A .desktop file's command line without its placeholders for files, URLs
/// and the like (none are given).
pub fn clean_exec(exec: &str) -> String {
    let mut out = String::new();
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            if chars.next() == Some('%') {
                out.push('%');
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The program a command line starts (its first word's file name).
pub fn program_of(exec: &str) -> String {
    let first = exec.split_whitespace().find(|w| !w.contains('=') && *w != "env").unwrap_or("");
    let first = first.trim_matches('"');
    Path::new(first).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    /// A program the bus would start runs as its service file says.
    #[test]
    fn programs_the_bus_starts_run_directly() {
        let dir = std::env::temp_dir().join(format!("blackhole-bus-{}", std::process::id()));
        let services = dir.join("dbus-1/services");
        std::fs::create_dir_all(&services).unwrap();
        std::fs::write(
            services.join("org.example.Maps.service"),
            "[D-BUS Service]\nName=org.example.Maps\nExec=/usr/share/example/org.example.Maps --gapplication-service\n",
        )
        .unwrap();
        let dirs = [dir.clone()];
        assert_eq!(
            direct_command_in("gapplication launch org.example.Maps geo:1,2", &dirs).as_deref(),
            Some("/usr/share/example/org.example.Maps geo:1,2")
        );
        assert_eq!(direct_command_in("/usr/bin/gapplication launch org.example.Maps", &dirs).as_deref(), Some("/usr/share/example/org.example.Maps"));
        assert_eq!(direct_command_in("gapplication launch org.example.Other", &dirs), None);
        assert_eq!(direct_command_in("gnome-calculator", &dirs), None);
        assert_eq!(direct_command_in("gapplication launch ../x", &dirs), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn desktop_files_are_read_for_menus() {
        let text = "[Desktop Entry]\nType=Application\nName=Firefox ESR\nGenericName=Web Browser\n\
                    Keywords=Internet;WWW;\nExec=/usr/lib/firefox-esr/firefox-esr %u\nTerminal=false\n\n\
                    [Desktop Action new-window]\nName=New Window\nExec=firefox-esr --new-window %u\n";
        let p = parse_desktop("firefox-esr", text).unwrap();
        assert_eq!(p.name, "Firefox ESR");
        assert_eq!(p.exec, "/usr/lib/firefox-esr/firefox-esr");
        assert_eq!(program_of(&p.exec), "firefox-esr");
        assert!(p.words.contains("Web Browser") && p.words.contains("WWW"));
        assert!(parse_desktop("x", "[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n").is_none());
        assert!(parse_desktop("x", "[Desktop Entry]\nType=Link\nName=X\nURL=http://x\n").is_none());
        assert_eq!(clean_exec("app --file %F --x 100%% %k"), "app --file --x 100%");
        assert_eq!(program_of("env FOO=1 /opt/Vesktop/vesktop --flag"), "vesktop");
    }

    #[test]
    fn titles_match_by_their_words() {
        let w = |q: &str| q.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
        let exact = score(&w("kitty"), "kitty", "").unwrap();
        let start = score(&w("kit"), "kitty", "").unwrap();
        let word = score(&w("hole"), "Black hole - Wikipedia", "").unwrap();
        let inner = score(&w("ole"), "Black hole - Wikipedia", "").unwrap();
        assert!(exact > start && start > word && word > inner);
        assert!(score(&w("black wiki"), "Black hole - Wikipedia", "").is_some());
        assert!(score(&w("black zebra"), "Black hole - Wikipedia", "").is_none());
        // Details count for less.
        let in_detail = score(&w("wikipedia"), "Schwarzschild metric", "en.wikipedia.org").unwrap();
        assert!(in_detail < score(&w("wikipedia"), "Wikipedia", "").unwrap());
    }
}
