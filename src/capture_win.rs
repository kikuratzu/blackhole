//! Window screenshots on Windows, through the Win32 API: every visible
//! top-level window, front to back, drawn into memory with PrintWindow.
//! Nothing is written to disk and the clipboard is not touched.

use super::Shot;
use image::RgbaImage;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GdiFlush, GetDC, ReleaseDC, SelectObject,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    SW_RESTORE, SetForegroundWindow, ShowWindow, WM_CLOSE, WS_EX_TOOLWINDOW,
};

/// PrintWindow flag: also capture content drawn with DirectX (Windows 8.1+).
const PW_RENDERFULLCONTENT: u32 = 2;

struct Win {
    hwnd: HWND,
    app_id: String,
    title: String,
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
    let list = unsafe { &mut *(lp as *mut Vec<HWND>) };
    list.push(hwnd);
    1
}

/// Visible window bounds without the invisible resize border.
fn frame_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut r: RECT = zeroed();
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut r as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        ) == 0;
        if ok || GetWindowRect(hwnd, &mut r) != 0 { Some(r) } else { None }
    }
}

fn exe_name(pid: u32) -> String {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or("");
        file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string()
    }
}

/// Top-level windows a person would call "open", front to back.
fn list_windows(exclude_pid: u32) -> Vec<Win> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        EnumWindows(Some(collect), &mut all as *mut Vec<HWND> as LPARAM);
    }
    let mut out = Vec::new();
    for hwnd in all {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
                continue;
            }
            if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
                continue;
            }
            // Hidden store apps and windows on other virtual desktops.
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, &mut cloaked as *mut u32 as *mut c_void, 4) == 0
                && cloaked != 0
            {
                continue;
            }
            let mut class = [0u16; 128];
            GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            let class = wide_to_string(&class);
            if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                continue;
            }
            let n = GetWindowTextLengthW(hwnd);
            if n <= 0 {
                continue;
            }
            let mut title = vec![0u16; n as usize + 1];
            GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == exclude_pid {
                continue;
            }
            let Some(r) = frame_rect(hwnd) else { continue };
            if r.right - r.left < 120 || r.bottom - r.top < 80 {
                continue;
            }
            out.push(Win { hwnd, app_id: exe_name(pid), title: wide_to_string(&title) });
        }
    }
    out
}

/// Draws one window into memory and returns its visible part.
fn grab(hwnd: HWND) -> Option<RgbaImage> {
    unsafe {
        let mut wr: RECT = zeroed();
        if GetWindowRect(hwnd, &mut wr) == 0 {
            return None;
        }
        let fr = frame_rect(hwnd).unwrap_or(wr);
        let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
        if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
            return None;
        }
        let screen = GetDC(null_mut());
        let mem = CreateCompatibleDC(screen);
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let bmp = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut result = None;
        if !bmp.is_null() && !bits.is_null() {
            let old = SelectObject(mem, bmp);
            let ok = PrintWindow(hwnd, mem, PW_RENDERFULLCONTENT) != 0;
            GdiFlush();
            if ok {
                let src = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
                // Crop to the visible frame (drop the invisible borders).
                let x0 = (fr.left - wr.left).clamp(0, w - 1);
                let y0 = (fr.top - wr.top).clamp(0, h - 1);
                let cw = (fr.right - fr.left).clamp(1, w - x0);
                let ch = (fr.bottom - fr.top).clamp(1, h - y0);
                let mut img = RgbaImage::new(cw as u32, ch as u32);
                let mut lit = false;
                for y in 0..ch {
                    let row = ((y + y0) * w + x0) as usize * 4;
                    for x in 0..cw as usize {
                        let p = &src[row + x * 4..row + x * 4 + 4];
                        lit |= p[0] | p[1] | p[2] != 0;
                        img.put_pixel(x as u32, y as u32, image::Rgba([p[2], p[1], p[0], 255]));
                    }
                }
                // An all-black picture means the window would not draw itself.
                if lit {
                    result = Some(img);
                }
            }
            SelectObject(mem, old);
            DeleteObject(bmp);
        }
        DeleteDC(mem);
        ReleaseDC(null_mut(), screen);
        result
    }
}

/// Screenshots up to `max` windows, front to back, calling `each` as every
/// one arrives. Returns how many were captured.
pub fn capture_windows(exclude_pid: u32, max: usize, mut each: impl FnMut(Shot)) -> Result<usize, String> {
    let mut count = 0;
    for w in list_windows(exclude_pid) {
        if count >= max {
            break;
        }
        if let Some(image) = grab(w.hwnd) {
            count += 1;
            each(Shot { id: w.hwnd as usize as u64, app_id: w.app_id, title: w.title, image });
        }
    }
    Ok(count)
}

fn live(id: u64) -> Result<HWND, String> {
    let hwnd = id as usize as HWND;
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err("that window is already closed".into());
    }
    Ok(hwnd)
}

/// Brings a window to the front (restoring it if minimised).
pub fn focus_window(id: u64) -> Result<(), String> {
    let hwnd = live(id)?;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        // Allowed: this program has the foreground, as it was just clicked.
        if SetForegroundWindow(hwnd) == 0 {
            return Err("Windows did not let the window come to the front".into());
        }
    }
    Ok(())
}

/// Asks a window to close, as its close button does: the app may still ask
/// about unsaved work.
pub fn close_window(id: u64) -> Result<(), String> {
    let hwnd = live(id)?;
    if unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } == 0 {
        return Err("could not ask the window to close".into());
    }
    Ok(())
}
