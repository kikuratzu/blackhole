//! The bridge to the Firefox extension. Firefox starts this program as its
//! native messaging host (with the extension's id among the arguments) and
//! talks to it over stdin and stdout; the host relays to the running app
//! over a local TCP connection. The app leaves its port and a secret token
//! in a private file; on connecting, each side proves it knows the token by
//! a keyed hash (SipHash-2-4) of a random challenge from the other, so the
//! token never crosses the wire and neither side talks to a stranger (say,
//! one that took the port of an app that has quit). Every message, on both
//! legs and both ways, is JSON preceded by its length (4 bytes, little-endian).
//!
//! From the extension: `{"type":"tabs","tabs":[{id, title, url, pinned,
//! lastAccessed, hidden, incognito}, ...]}` whenever tabs change.
//! To the extension: `{"type":"activate","id":N}` and `{"type":"close","id":N}`.

use crate::capture::{self, Tab};
use crate::content::Incoming;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Largest message accepted (a few thousand tabs fit easily).
const MAX_MESSAGE: usize = 32 << 20;

pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut buf = vec![0; n];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn write_frame(w: &mut impl Write, msg: &[u8]) -> io::Result<()> {
    let n = u32::try_from(msg.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "message too large"))?;
    w.write_all(&n.to_le_bytes())?;
    w.write_all(msg)?;
    w.flush()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the running app leaves its port and token.
fn ipc_file() -> Option<PathBuf> {
    let var = |v: &str| std::env::var_os(v).filter(|x| !x.is_empty()).map(PathBuf::from);
    #[cfg(windows)]
    {
        var("LOCALAPPDATA").map(|d| d.join("Blackhole").join("ipc.json"))
    }
    #[cfg(not(windows))]
    {
        var("XDG_RUNTIME_DIR")
            .map(|d| d.join("blackhole"))
            .or_else(|| var("HOME").map(|h| h.join(".cache").join("blackhole")))
            .map(|d| d.join("ipc.json"))
    }
}

/// 128 unpredictable bits: std's hasher keys come from the OS's random
/// number generator.
fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    (0..2u64)
        .map(|i| {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u64(i);
            h.write_u128(nanos);
            h.write_u32(std::process::id());
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Proof of knowing `token`, from side `who`, for `challenge`.
#[allow(deprecated)] // std's SipHasher is SipHash-2-4, a keyed hash made for this
fn proof(token: &str, who: &str, challenge: &str) -> String {
    use std::hash::Hasher;
    let half = |r: std::ops::Range<usize>| token.get(r).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
    let mut h = std::hash::SipHasher::new_with_keys(half(0..16), half(16..32));
    h.write(who.as_bytes());
    h.write(&[0]);
    h.write(challenge.as_bytes());
    format!("{:016x}", h.finish())
}

fn read_json(s: &mut TcpStream) -> Option<Value> {
    serde_json::from_slice(&read_frame(s).ok()?).ok()
}

fn write_json(s: &mut TcpStream, v: &Value) -> Option<()> {
    write_frame(s, v.to_string().as_bytes()).ok()
}

/// The app's half of the greeting: challenges the host, checks its proof,
/// then proves itself. Within 5 seconds.
fn greet_host(s: &mut TcpStream, token: &str) -> Option<()> {
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mine = new_token();
    write_json(s, &json!({ "challenge": mine }))?;
    let v = read_json(s)?;
    if v["proof"].as_str()? != proof(token, "host", &mine) {
        return None;
    }
    let theirs = v["challenge"].as_str().filter(|c| c.len() == 32)?;
    write_json(s, &json!({ "proof": proof(token, "app", theirs) }))?;
    s.set_read_timeout(None).ok()
}

/// The host's half of the greeting.
fn greet_app(s: &mut TcpStream, token: &str) -> Option<()> {
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let v = read_json(s)?;
    let theirs = v["challenge"].as_str().filter(|c| c.len() == 32)?;
    let mine = new_token();
    write_json(s, &json!({ "proof": proof(token, "host", theirs), "challenge": mine }))?;
    if read_json(s)?["proof"].as_str()? != proof(token, "app", &mine) {
        return None;
    }
    s.set_read_timeout(None).ok()
}

fn write_ipc_file(port: u16, token: &str) -> Result<(), String> {
    let path = ipc_file().ok_or("nowhere to leave the Firefox bridge's address")?;
    let dir = path.parent().ok_or("bad path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let body = json!({ "port": port, "token": token }).to_string();
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    f.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    drop(f);
    std::fs::rename(&tmp, &path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

// ---------------------------------------------------------------- app side

/// The connection to the extension's host, while one is up.
static PEER: Mutex<Option<TcpStream>> = Mutex::new(None);
/// Which connection is the current one (a newer one replaces an older one).
static CURRENT: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Sends a command to the Firefox extension.
pub fn send(msg: &Value) -> Result<(), String> {
    let mut peer = lock(&PEER);
    let Some(s) = peer.as_mut() else {
        return Err("Firefox is not connected (is the Black hole extension installed?)".into());
    };
    write_frame(s, msg.to_string().as_bytes()).map_err(|e| format!("Firefox did not take the command: {e}"))
}

/// The tabs in a `tabs` message from the extension (private and hidden
/// ones left out).
pub fn parse_tabs(v: &Value) -> Vec<Tab> {
    v["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["incognito"].as_bool() != Some(true) && t["hidden"].as_bool() != Some(true))
        .filter_map(|t| {
            let url = t["url"].as_str().unwrap_or("");
            let title = t["title"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(url);
            Some(Tab {
                id: Some(t["id"].as_u64()?),
                title: title.to_string(),
                domain: capture::domain_of(url),
                pinned: t["pinned"].as_bool().unwrap_or(false),
                last_accessed: t["lastAccessed"].as_f64().unwrap_or(0.0) as i64,
            })
        })
        .collect()
}

/// Opens the door for the extension's host: tab lists from it go to `tx`.
pub fn serve(tx: Sender<Incoming>) -> Result<(), String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("cannot listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = new_token();
    write_ipc_file(port, &token)?;
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(stream) = conn else { continue };
            let (tx, token) = (tx.clone(), token.clone());
            std::thread::spawn(move || handle(stream, &token, &tx));
        }
    });
    Ok(())
}

fn handle(mut stream: TcpStream, token: &str, tx: &Sender<Incoming>) {
    if greet_host(&mut stream, token).is_none() {
        return;
    }
    let Ok(writer) = stream.try_clone() else { return };
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    *lock(&PEER) = Some(writer);
    CURRENT.store(id, Ordering::SeqCst);
    if tx.send(Incoming::Extension(true)).is_err() {
        return;
    }
    while let Ok(msg) = read_frame(&mut stream) {
        if CURRENT.load(Ordering::SeqCst) != id {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&msg) else { continue };
        if v["type"] == "tabs" && tx.send(Incoming::Tabs { tabs: parse_tabs(&v), live: true }).is_err() {
            return;
        }
    }
    if CURRENT.load(Ordering::SeqCst) == id {
        *lock(&PEER) = None;
        let _ = tx.send(Incoming::Extension(false));
    }
}

// ---------------------------------------------------------------- host side

/// Whether Firefox started this program as its native messaging host.
pub fn is_host(args: &[String]) -> bool {
    args.iter().any(|a| a == "--native-host" || a == crate::install::EXTENSION_ID)
}

fn connect_app() -> Option<(TcpStream, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(ipc_file()?).ok()?).ok()?;
    let port = u16::try_from(v["port"].as_u64()?).ok()?;
    let token = v["token"].as_str()?.to_string();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).ok()?;
    Some((stream, token))
}

/// Runs as Firefox's native messaging host: relays between Firefox (stdin
/// and stdout) and the app, waiting for the app while it is not running,
/// until Firefox closes the pipe. Never writes anything else to stdout.
pub fn run_host() -> ! {
    let latest_tabs: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let app: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    {
        // Firefox → app.
        let (latest_tabs, app) = (latest_tabs.clone(), app.clone());
        std::thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            while let Ok(msg) = read_frame(&mut stdin) {
                if serde_json::from_slice::<Value>(&msg).is_ok_and(|v| v["type"] == "tabs") {
                    *lock(&latest_tabs) = Some(msg.clone());
                }
                let mut a = lock(&app);
                if let Some(s) = a.as_mut() {
                    if write_frame(s, &msg).is_err() {
                        *a = None;
                    }
                }
            }
            // Firefox closed the pipe: the extension has gone.
            std::process::exit(0);
        });
    }
    // App → Firefox, connecting again whenever the app comes back.
    loop {
        if let Some((mut stream, token)) = connect_app() {
            let up = greet_app(&mut stream, &token).and_then(|_| stream.try_clone().ok()).and_then(|mut w| {
                let mut a = lock(&app);
                if let Some(tabs) = lock(&latest_tabs).clone() {
                    write_frame(&mut w, &tabs).ok()?;
                }
                *a = Some(w);
                Some(())
            });
            if up.is_some() {
                while let Ok(msg) = read_frame(&mut stream) {
                    if write_frame(&mut io::stdout().lock(), &msg).is_err() {
                        std::process::exit(0);
                    }
                }
                *lock(&app) = None;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut buf = Vec::new();
        write_frame(&mut buf, br#"{"type":"tabs"}"#).unwrap();
        write_frame(&mut buf, b"").unwrap();
        assert_eq!(&buf[..4], &15u32.to_le_bytes());
        let mut r = &buf[..];
        assert_eq!(read_frame(&mut r).unwrap(), br#"{"type":"tabs"}"#);
        assert_eq!(read_frame(&mut r).unwrap(), b"");
        assert!(read_frame(&mut r).is_err());
        let huge = (MAX_MESSAGE as u32 + 1).to_le_bytes();
        assert!(read_frame(&mut &huge[..]).is_err());
    }

    #[test]
    fn tab_lists_leave_out_private_and_hidden_tabs() {
        let v = json!({"type": "tabs", "tabs": [
            {"id": 3, "title": "Docs", "url": "https://www.example.org/a", "pinned": true, "lastAccessed": 1700000000123.0},
            {"id": 4, "title": "", "url": "https://news.example.com/", "lastAccessed": 5},
            {"id": 5, "title": "Secret", "url": "https://x.org", "incognito": true},
            {"id": 6, "title": "Hidden", "url": "https://y.org", "hidden": true},
            {"title": "no id", "url": "https://z.org"}
        ]});
        let tabs = parse_tabs(&v);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0], Tab { id: Some(3), title: "Docs".into(), domain: "example.org".into(), pinned: true, last_accessed: 1700000000123 });
        assert_eq!(tabs[1].title, "https://news.example.com/");
        assert_eq!(tabs[1].domain, "news.example.com");
    }

    #[test]
    fn tokens_differ() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn proofs_use_siphash_2_4() {
        // The reference test vector: key 00..0f, empty message.
        #[allow(deprecated)]
        let h = std::hash::SipHasher::new_with_keys(0x0706050403020100, 0x0f0e0d0c0b0a0908);
        assert_eq!(std::hash::Hasher::finish(&h), 0x726fdb47dd0e0e31);
        let t = new_token();
        assert_eq!(proof(&t, "host", "c"), proof(&t, "host", "c"));
        assert_ne!(proof(&t, "host", "c"), proof(&t, "app", "c"));
        assert_ne!(proof(&t, "host", "c"), proof(&new_token(), "host", "c"));
    }

    /// The app and a host talk over a real local connection: each has to
    /// prove it knows the token, tab lists reach the app, commands reach the
    /// host, and a stranger hears nothing.
    #[test]
    fn only_a_host_that_knows_the_token_is_heard() {
        let token = new_token();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let token = token.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let (tx, token) = (tx.clone(), token.clone());
                    let stream = conn.unwrap();
                    std::thread::spawn(move || handle(stream, &token, &tx));
                }
            });
        }

        // A stranger gets a challenge, fails it, and is dropped.
        let mut bad = TcpStream::connect(addr).unwrap();
        assert!(greet_app(&mut bad, &new_token()).is_none());
        assert!(read_frame(&mut bad).is_err());

        // An app that does not know the token is not trusted by the host.
        let fake = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let fake_addr = fake.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = fake.accept().unwrap();
            let _ = greet_host(&mut s, &new_token());
        });
        let mut to_fake = TcpStream::connect(fake_addr).unwrap();
        assert!(greet_app(&mut to_fake, &token).is_none());

        let mut host = TcpStream::connect(addr).unwrap();
        greet_app(&mut host, &token).expect("the app accepts the host");
        let tabs = json!({"type": "tabs", "tabs": [{"id": 9, "title": "T", "url": "https://t.org"}]});
        write_frame(&mut host, tabs.to_string().as_bytes()).unwrap();
        let got = |rx: &std::sync::mpsc::Receiver<Incoming>| rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(got(&rx), Incoming::Extension(true)));
        match got(&rx) {
            Incoming::Tabs { tabs, live } => {
                assert!(live);
                assert_eq!(tabs[0].id, Some(9));
            }
            _ => panic!("expected tabs"),
        }
        send(&json!({"type": "activate", "id": 9})).unwrap();
        let cmd: Value = serde_json::from_slice(&read_frame(&mut host).unwrap()).unwrap();
        assert_eq!(cmd, json!({"type": "activate", "id": 9}));
        drop(host);
        assert!(matches!(got(&rx), Incoming::Extension(false)));
        assert!(send(&json!({"type": "close", "id": 9})).is_err());
    }
}
