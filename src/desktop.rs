//! Acting on what a panel shows: switching to the real window or tab, or
//! closing it.

use crate::capture::{self, WinInfo};
use crate::ipc;
use crate::scene::Source;
use serde_json::json;
use std::time::{Duration, Instant};

const NO_EXTENSION: &str = "to switch to tabs and close them, install the Black hole Firefox extension (see the README)";

/// Switches to the window or tab (`title` is what the panel shows).
pub fn focus(source: Source, title: &str) -> Result<(), String> {
    match source {
        Source::Window(id) => capture::focus_window(id),
        Source::Tab(id) => focus_tab(id, title),
        Source::Session(_) => Err(NO_EXTENSION.into()),
        Source::Static => Err("this is only a picture, there is nothing to open".into()),
    }
}

/// Asks the window or tab to close.
pub fn close(source: Source) -> Result<(), String> {
    match source {
        Source::Window(id) => capture::close_window(id),
        Source::Tab(id) => ipc::send(&json!({ "type": "close", "id": id })),
        Source::Session(_) => Err(NO_EXTENSION.into()),
        Source::Static => Ok(()),
    }
}

fn is_browser(w: &WinInfo) -> bool {
    let app = w.app_id.to_lowercase();
    ["firefox", "librewolf", "waterfox", "floorp", "zen"].iter().any(|b| app.contains(b))
}

/// Has the extension switch to the tab, then brings its browser window to
/// the front: on Wayland a browser cannot take the focus by itself.
fn focus_tab(id: u64, title: &str) -> Result<(), String> {
    #[cfg(windows)]
    capture::allow_any_foreground();
    ipc::send(&json!({ "type": "activate", "id": id }))?;
    let title = title.trim();
    let start = Instant::now();
    loop {
        let wins = capture::list_windows(std::process::id()).unwrap_or_default();
        let browsers: Vec<&WinInfo> = wins.iter().filter(|w| is_browser(w)).collect();
        let Some(newest) = browsers.first() else { return Ok(()) };
        // The window showing the tab is titled after it once it has switched.
        if let Some(w) = browsers.iter().find(|w| !title.is_empty() && w.title.contains(title)) {
            return capture::focus_window(w.id);
        }
        if browsers.len() == 1 || start.elapsed() > Duration::from_millis(450) {
            return capture::focus_window(newest.id);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
