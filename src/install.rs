//! `--install` / `--uninstall`: puts a copy of the program somewhere that
//! stays put and adds a shortcut that opens it (an app-menu entry on Linux,
//! Start-menu and desktop shortcuts on Windows). Also registers the Firefox
//! native-messaging host, so the browser extension can reach the app.

use std::path::{Path, PathBuf};

/// The icon, built in so an installed copy needs no other files.
pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[cfg(not(windows))]
fn home() -> Result<PathBuf, String> {
    env_path("HOME").or_else(|| env_path("USERPROFILE")).ok_or_else(|| "cannot find your home folder".into())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn remove(path: &Path, removed: &mut Vec<String>) {
    if std::fs::remove_file(path).is_ok() {
        removed.push(path.display().to_string());
    }
}

/// Copies this program to `dest`, unless it is already running from there.
/// Writes beside it and renames, so a copy that is running stays intact.
fn copy_self(dest: &Path) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let same = match (me.canonicalize(), dest.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same {
        return Ok(());
    }
    let dir = dest.parent().ok_or("bad install path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = dest.with_extension("new");
    std::fs::copy(&me, &tmp).map_err(|e| format!("cannot copy to {}: {e}", tmp.display()))?;
    #[cfg(windows)]
    {
        // A running exe cannot be replaced, but it can be moved aside.
        if dest.exists() {
            let old = dest.with_extension("old");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(dest, &old);
        }
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("cannot install {}: {e}", dest.display()))
}

// ---------------------------------------------------------------- paths

/// Where the program is installed.
pub fn exe_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let base = env_path("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
        Ok(base.join("Programs").join("Blackhole").join("blackhole.exe"))
    }
    #[cfg(not(windows))]
    {
        Ok(home()?.join(".local").join("bin").join("blackhole"))
    }
}

#[cfg(not(windows))]
fn data_home() -> Result<PathBuf, String> {
    Ok(env_path("XDG_DATA_HOME").unwrap_or(home()?.join(".local").join("share")))
}

#[cfg(not(windows))]
fn desktop_file() -> Result<PathBuf, String> {
    Ok(data_home()?.join("applications").join("blackhole.desktop"))
}

#[cfg(not(windows))]
fn icon_file() -> Result<PathBuf, String> {
    Ok(data_home()?.join("icons").join("hicolor").join("256x256").join("apps").join("blackhole.png"))
}

/// Firefox's native-messaging manifest for the tab-control extension.
pub fn native_manifest_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        Ok(exe_path()?.with_file_name("blackhole-firefox.json"))
    }
    #[cfg(not(windows))]
    {
        Ok(home()?.join(".mozilla").join("native-messaging-hosts").join("blackhole.json"))
    }
}

/// The extension's id, which the native-messaging manifest allows in.
pub const EXTENSION_ID: &str = "blackhole@kikuratzu";

/// The Firefox extension, built in, so an installed copy can hand it out.
const EXTENSION_FILES: [(&str, &[u8]); 4] = [
    ("manifest.json", include_bytes!("../firefox/manifest.json")),
    ("background.js", include_bytes!("../firefox/background.js")),
    ("icon-48.png", include_bytes!("../firefox/icon-48.png")),
    ("icon-96.png", include_bytes!("../firefox/icon-96.png")),
];

/// Where `--install` puts the Firefox extension, ready to add to Firefox.
fn extension_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        Ok(exe_path()?.with_file_name("blackhole-firefox.xpi"))
    }
    #[cfg(not(windows))]
    {
        Ok(data_home()?.join("blackhole").join("blackhole-firefox.xpi"))
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    !data.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8))
}

/// A zip archive of `files`, stored without compression: all an .xpi needs.
fn zip_stored(files: &[(&str, &[u8])]) -> Vec<u8> {
    // 1 January 2026, midnight, in MS-DOS form.
    let (time, date) = (0u16, ((2026 - 1980) << 9 | 1 << 5 | 1) as u16);
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let (size, name_len) = (data.len() as u32, name.len() as u16);
        let header = |sig: u32, central_entry: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central_entry {
                h.extend(20u16.to_le_bytes()); // made by: zip 2.0
            }
            for v in [10u16, 0, 0, time, date] {
                h.extend(v.to_le_bytes()); // needed version, flags, stored, time, date
            }
            for v in [crc, size, size] {
                h.extend(v.to_le_bytes());
            }
            h.extend(name_len.to_le_bytes());
            h.extend(0u16.to_le_bytes()); // no extra field
            if central_entry {
                for v in [0u16, 0, 0] {
                    h.extend(v.to_le_bytes()); // comment, disk, internal attributes
                }
                h.extend(0u32.to_le_bytes()); // external attributes
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(header(0x0403_4b50, false));
        out.extend(*data);
        central.extend(header(0x0201_4b50, true));
    }
    let (cd_offset, cd_size, n) = (out.len() as u32, central.len() as u32, files.len() as u16);
    out.extend(central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    for v in [0u16, 0, n, n] {
        out.extend(v.to_le_bytes());
    }
    out.extend(cd_size.to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

fn native_manifest(exe: &Path) -> String {
    serde_json::json!({
        "name": "blackhole",
        "description": "Black hole: lets the Firefox extension show and control tabs",
        "path": exe.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": [EXTENSION_ID],
    })
    .to_string()
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod win {
    use std::process::Command;

    const KEY: &str = r"HKCU\Software\Mozilla\NativeMessagingHosts\blackhole";

    /// Runs a PowerShell script, passing values through the environment so
    /// no path needs quoting.
    pub fn powershell(script: &str, vars: &[(&str, &str)]) -> Result<(), String> {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]);
        for (k, v) in vars {
            c.env(k, v);
        }
        let out = c.output().map_err(|e| format!("cannot run PowerShell: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!("PowerShell failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
        }
    }

    pub fn make_shortcuts(exe: &str, dir: &str) -> Result<(), String> {
        powershell(
            "$s = New-Object -ComObject WScript.Shell; \
             $start = [Environment]::GetFolderPath('Programs'); \
             $desk = [Environment]::GetFolderPath('Desktop'); \
             foreach ($p in @((Join-Path $start 'Black hole.lnk'), (Join-Path $desk 'Black hole.lnk'))) { \
               $l = $s.CreateShortcut($p); $l.TargetPath = $env:BH_EXE; $l.WorkingDirectory = $env:BH_DIR; \
               $l.IconLocation = $env:BH_EXE + ',0'; $l.Description = 'Real-time ray-traced black hole'; $l.Save() }",
            &[("BH_EXE", exe), ("BH_DIR", dir)],
        )
    }

    pub fn remove_shortcuts() -> Result<(), String> {
        powershell(
            "foreach ($f in @('Programs', 'Desktop')) { \
               $p = Join-Path ([Environment]::GetFolderPath($f)) 'Black hole.lnk'; \
               if (Test-Path $p) { Remove-Item $p } }",
            &[],
        )
    }

    pub fn register_host(manifest: &str) -> Result<(), String> {
        let out = Command::new("reg")
            .args(["add", KEY, "/ve", "/t", "REG_SZ", "/d", manifest, "/f"])
            .output()
            .map_err(|e| format!("cannot run reg: {e}"))?;
        if out.status.success() { Ok(()) } else { Err("could not register the Firefox host".into()) }
    }

    pub fn unregister_host() {
        let _ = Command::new("reg").args(["delete", KEY, "/f"]).output();
    }
}

// ---------------------------------------------------------------- commands

pub fn install() -> Result<String, String> {
    let exe = exe_path()?;
    copy_self(&exe)?;
    let manifest = native_manifest_path()?;
    write(&manifest, native_manifest(&exe).as_bytes())?;
    let xpi = extension_path()?;
    write(&xpi, &zip_stored(&EXTENSION_FILES))?;
    let mut done = vec![format!("program: {}", exe.display())];

    #[cfg(windows)]
    {
        let dir = exe.parent().unwrap_or(Path::new(".")).to_string_lossy().to_string();
        win::make_shortcuts(&exe.to_string_lossy(), &dir)?;
        win::register_host(&manifest.to_string_lossy())?;
        done.push("shortcuts: Start menu and desktop (\"Black hole\")".into());
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
        let icon = icon_file()?;
        write(&icon, ICON_PNG)?;
        let desktop = desktop_file()?;
        write(&desktop, desktop_entry(&exe, &icon).as_bytes())?;
        // Optional: refresh the menu caches where the tools exist.
        for (cmd, arg) in [("update-desktop-database", desktop.parent()), ("gtk-update-icon-cache", None)] {
            let mut c = std::process::Command::new(cmd);
            if let Some(a) = arg {
                c.arg(a);
            }
            let _ = c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
        }
        done.push(format!("app menu entry: {}", desktop.display()));
    }
    done.push(format!("Firefox host: {}", manifest.display()));
    done.push(format!(
        "Firefox extension: {}\n  (to let Black hole switch to and close tabs, add it to Firefox: see the README)",
        xpi.display()
    ));
    Ok(done.join("\n"))
}

#[cfg(not(windows))]
fn desktop_entry(exe: &Path, icon: &Path) -> String {
    // Exec quoting per the Desktop Entry spec.
    let quoted = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Black hole\n\
         Comment=Real-time ray-traced black hole with your windows and tabs around it\n\
         Exec=\"{quoted}\"\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Graphics;Science;\n\
         StartupWMClass=blackhole\n",
        icon.display()
    )
}

pub fn uninstall() -> Result<String, String> {
    let mut removed = Vec::new();
    let exe = exe_path()?;
    #[cfg(windows)]
    {
        win::remove_shortcuts()?;
        win::unregister_host();
        removed.push("Start menu and desktop shortcuts".into());
        let _ = std::fs::remove_file(exe.with_extension("old"));
    }
    #[cfg(not(windows))]
    {
        remove(&desktop_file()?, &mut removed);
        remove(&icon_file()?, &mut removed);
    }
    remove(&native_manifest_path()?, &mut removed);
    let xpi = extension_path()?;
    remove(&xpi, &mut removed);
    #[cfg(not(windows))]
    if let Some(dir) = xpi.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    remove(&exe, &mut removed);
    if exe.exists() {
        removed.push(format!("(could not remove {}, it may be running)", exe.display()));
    }
    #[cfg(windows)]
    if let Some(dir) = exe.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(if removed.is_empty() { "nothing was installed".into() } else { removed.join("\n") })
}

#[cfg(test)]
mod zip_tests {
    use super::*;

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn the_extension_archive_lists_every_file() {
        let z = zip_stored(&EXTENSION_FILES);
        assert_eq!(&z[..4], &0x0403_4b50u32.to_le_bytes());
        let end = z.len() - 22;
        assert_eq!(&z[end..end + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([z[end + 10], z[end + 11]]) as usize, EXTENSION_FILES.len());
        let manifest: serde_json::Value = serde_json::from_slice(EXTENSION_FILES[0].1).unwrap();
        assert_eq!(manifest["browser_specific_settings"]["gecko"]["id"], EXTENSION_ID);
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_quotes_the_path() {
        let e = desktop_entry(Path::new("/home/a b/$x/blackhole"), Path::new("/i.png"));
        assert!(e.contains("Exec=\"/home/a b/\\$x/blackhole\"\n"));
        assert!(e.starts_with("[Desktop Entry]\n"));
    }

    #[test]
    fn native_manifest_names_the_extension() {
        let v: serde_json::Value = serde_json::from_str(&native_manifest(Path::new("/x/blackhole"))).unwrap();
        assert_eq!(v["name"], "blackhole");
        assert_eq!(v["allowed_extensions"][0], EXTENSION_ID);
        assert_eq!(v["type"], "stdio");
    }
}
