//! An X11 display for the programs inside the black hole that know no
//! Wayland (Steam and its games, Java and Wine programs, older tools). It is
//! served by xwayland-satellite, as on niri: the black hole holds the
//! display's lock file and sockets, and starts satellite (which starts
//! Xwayland) when the first X11 program connects, handing it the sockets.
//! Until then the display costs nothing.

use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use smithay::reexports::rustix;

const SOCKETS: &str = "/tmp/.X11-unix";

pub struct XDisplay {
    /// N, for DISPLAY=:N.
    pub number: u32,
    /// Its abstract socket and its socket file.
    sockets: [UnixListener; 2],
    lock: PathBuf,
    socket_file: PathBuf,
    satellite_program: PathBuf,
    satellite: Option<Child>,
}

impl XDisplay {
    /// Claims a free display: its lock file and sockets. Needs
    /// xwayland-satellite and Xwayland.
    pub fn claim() -> Result<XDisplay, String> {
        let satellite_program = find_program("xwayland-satellite").ok_or("xwayland-satellite is not installed")?;
        find_program("Xwayland").ok_or("Xwayland is not installed")?;
        let dir = Path::new(SOCKETS);
        if !dir.is_dir() {
            std::fs::create_dir(dir).map_err(|e| format!("cannot create {SOCKETS}: {e}"))?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777));
        }
        for number in 1..100 {
            let lock = PathBuf::from(format!("/tmp/.X{number}-lock"));
            let socket_file = dir.join(format!("X{number}"));
            if !claim_lock(&lock, &socket_file) {
                continue;
            }
            match bind(number, &socket_file) {
                Ok(sockets) => {
                    return Ok(XDisplay { number, sockets, lock, socket_file, satellite_program, satellite: None });
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&lock);
                }
            }
        }
        Err("no free X display".into())
    }

    /// Copies of the sockets, to watch: one becomes readable when a program
    /// connects.
    pub fn watch(&self) -> Vec<UnixListener> {
        self.sockets.iter().filter_map(|s| s.try_clone().ok()).collect()
    }

    /// Starts xwayland-satellite, unless it runs, on the compositor whose
    /// socket is `wayland`: Xwayland answers the programs waiting.
    pub fn start(&mut self, wayland: &str) -> Result<(), String> {
        if self.running() {
            return Ok(());
        }
        let fds: Vec<i32> = self.sockets.iter().map(|s| s.as_raw_fd()).collect();
        let mut cmd = Command::new(&self.satellite_program);
        cmd.arg(format!(":{}", self.number));
        for fd in &fds {
            cmd.arg("-listenfd").arg(fd.to_string());
        }
        cmd.env("WAYLAND_DISPLAY", wayland)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own process group: a Ctrl+C for the black hole is not for it.
            .process_group(0);
        // SAFETY: between fork and exec this only calls fcntl on the
        // sockets, which stay open in this process meanwhile.
        unsafe {
            cmd.pre_exec(move || {
                for &fd in &fds {
                    // Kept open across exec: they are satellite's to answer.
                    rustix::io::fcntl_setfd(BorrowedFd::borrow_raw(fd), rustix::io::FdFlags::empty())
                        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
                }
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| format!("could not start xwayland-satellite: {e}"))?;
        if crate::debug() {
            eprintln!("[debug] inside: X11 display :{} served by xwayland-satellite ({})", self.number, child.id());
        }
        self.satellite = Some(child);
        Ok(())
    }

    /// Whether satellite has been started and still runs.
    pub fn running(&mut self) -> bool {
        self.satellite.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Whether satellite was started and has ended since; the next X11
    /// program starts it again.
    pub fn take_ended(&mut self) -> bool {
        if self.satellite.is_some() && !self.running() {
            self.satellite = None;
            return true;
        }
        false
    }
}

impl Drop for XDisplay {
    /// Ends satellite (and so Xwayland, and the X11 programs) and gives the
    /// display back.
    fn drop(&mut self) {
        if let Some(mut child) = self.satellite.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.socket_file);
        let _ = std::fs::remove_file(&self.lock);
    }
}

/// Gives back the displays a black hole that was killed (in tests) held:
/// their lock files and socket files.
#[cfg(test)]
pub fn release_left_by(pid: u32) {
    for number in 1..100 {
        let lock = PathBuf::from(format!("/tmp/.X{number}-lock"));
        let holder = std::fs::read_to_string(&lock).ok().and_then(|s| s.trim().parse::<u32>().ok());
        if holder == Some(pid) {
            let _ = std::fs::remove_file(Path::new(SOCKETS).join(format!("X{number}")));
            let _ = std::fs::remove_file(&lock);
        }
    }
}

/// Takes a display's lock file, writing this process's id in it as X
/// servers do. A lock whose process is gone is taken over; a display with no
/// lock but a socket that answers is someone's, and left alone.
fn claim_lock(lock: &Path, socket_file: &Path) -> bool {
    use std::io::Write;
    for _ in 0..2 {
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o444).open(lock) {
            Ok(mut f) => {
                if UnixStream::connect(socket_file).is_ok() {
                    drop(f);
                    let _ = std::fs::remove_file(lock);
                    return false;
                }
                return writeln!(f, "{:>10}", std::process::id()).is_ok();
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let pid = std::fs::read_to_string(lock).ok().and_then(|s| s.trim().parse::<u32>().ok());
                match pid {
                    Some(pid) if !Path::new(&format!("/proc/{pid}")).exists() => {
                        let _ = std::fs::remove_file(lock);
                        if UnixStream::connect(socket_file).is_err() {
                            let _ = std::fs::remove_file(socket_file);
                        }
                    }
                    _ => return false,
                }
            }
            Err(_) => return false,
        }
    }
    false
}

/// The display's abstract socket (tried first by X11 programs) and its
/// socket file.
fn bind(number: u32, socket_file: &Path) -> std::io::Result<[UnixListener; 2]> {
    let name = format!("{SOCKETS}/X{number}");
    let abstract_socket = UnixListener::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
    let _ = std::fs::remove_file(socket_file);
    let file = UnixListener::bind(socket_file)?;
    Ok([abstract_socket, file])
}

/// A program in PATH, or where cargo and local installs put programs (the
/// app menu may start the black hole without those in PATH).
fn find_program(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    path.into_iter()
        .chain(home.iter().flat_map(|h| [h.join(".cargo/bin"), h.join(".local/bin")]))
        .chain(["/usr/local/bin", "/usr/bin"].map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A display is claimed beside those in use, and given back whole (it
    /// makes and removes files in /tmp/.X11-unix, so only when asked):
    /// cargo test --release -- --ignored a_display_is_claimed
    #[test]
    #[ignore]
    fn a_display_is_claimed_and_given_back() {
        if find_program("xwayland-satellite").is_none() || find_program("Xwayland").is_none() {
            eprintln!("no xwayland-satellite here: skipped");
            return;
        }
        let a = XDisplay::claim().unwrap();
        let b = XDisplay::claim().unwrap();
        assert_ne!(a.number, b.number);
        let (lock, file) = (a.lock.clone(), a.socket_file.clone());
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), format!("{:>10}\n", std::process::id()));
        assert!(UnixStream::connect(&file).is_ok(), "its socket file takes connections");
        drop(a);
        assert!(!lock.exists() && !file.exists());
        drop(b);
    }
}
