//! Acting on what a panel shows: switching to the real window or tab, or
//! closing it.

use crate::capture;
use crate::scene::Source;

/// Switches to the window or tab.
pub fn focus(source: Source) -> Result<(), String> {
    match source {
        Source::Window(id) => capture::focus_window(id),
        Source::Tab(_) | Source::Session(_) => Err("switching to Firefox tabs needs the Black hole Firefox extension".into()),
        Source::Static => Err("this is only a picture, there is nothing to open".into()),
    }
}

/// Asks the window or tab to close.
pub fn close(source: Source) -> Result<(), String> {
    match source {
        Source::Window(id) => capture::close_window(id),
        Source::Tab(_) | Source::Session(_) => Err("closing Firefox tabs needs the Black hole Firefox extension".into()),
        Source::Static => Ok(()),
    }
}
