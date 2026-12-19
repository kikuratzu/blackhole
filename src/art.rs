//! CPU-side 2D drawing: fonts, text, window title bars, tab cards, demo
//! content and the HUD canvas.

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont, point};
use image::RgbaImage;
use std::path::PathBuf;
use std::process::Command;

// ---------------------------------------------------------------- fonts

pub struct Fonts {
    /// Fallback chains: the first font that has a glyph draws it.
    pub regular: Vec<FontArc>,
    pub bold: Vec<FontArc>,
}

fn fc_match(pattern: &str) -> Option<PathBuf> {
    let out = Command::new("fc-match").args(["-f", "%{file}", pattern]).output().ok()?;
    let p = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    p.is_file().then_some(p)
}

fn load(path: &PathBuf) -> Option<FontArc> {
    let bytes = std::fs::read(path).ok()?;
    FontArc::try_from_vec(bytes).ok()
}

impl Fonts {
    pub fn load() -> Fonts {
        let mut regular_paths: Vec<PathBuf> = Vec::new();
        let mut bold_paths: Vec<PathBuf> = Vec::new();
        for pat in ["Noto Sans:style=Regular", "Inter:style=Regular", "sans-serif"] {
            if let Some(p) = fc_match(pat) {
                regular_paths.push(p);
            }
        }
        for pat in ["Noto Sans:style=SemiBold", "Noto Sans:style=Bold", "sans-serif:bold"] {
            if let Some(p) = fc_match(pat) {
                bold_paths.push(p);
            }
        }
        // Windows has no fontconfig: use its own UI fonts.
        let win_fonts = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts");
        if cfg!(windows) {
            regular_paths.push(win_fonts.join("segoeui.ttf"));
            bold_paths.push(win_fonts.join("seguisb.ttf"));
            bold_paths.push(win_fonts.join("segoeuib.ttf"));
        }
        // Wider coverage for symbols and non-Latin titles.
        let mut fallbacks: Vec<PathBuf> = Vec::new();
        if cfg!(windows) {
            for f in ["arial.ttf", "seguisym.ttf", "seguiemj.ttf", "msyh.ttc", "YuGothM.ttc", "malgun.ttf"] {
                fallbacks.push(win_fonts.join(f));
            }
        }
        for pat in ["DejaVu Sans", "Noto Sans CJK JP", "Noto Sans Symbols2", "Noto Sans Symbols"] {
            if let Some(p) = fc_match(pat) {
                fallbacks.push(p);
            }
        }
        for p in [
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        ] {
            fallbacks.push(PathBuf::from(p));
        }

        let chain = |first: &[PathBuf]| -> Vec<FontArc> {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for p in first.iter().chain(fallbacks.iter()) {
                if seen.insert(p.clone()) {
                    if let Some(f) = load(p) {
                        out.push(f);
                    }
                }
            }
            out
        };
        let regular = chain(&regular_paths);
        let mut bold = chain(&bold_paths);
        if bold.is_empty() {
            bold = regular.clone();
        }
        Fonts { regular, bold }
    }

    pub fn ok(&self) -> bool {
        !self.regular.is_empty()
    }
}

// ---------------------------------------------------------------- pixels

pub type Rgba = [u8; 4];

pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    [r, g, b, 255]
}

/// Source-over blend of `c` with extra coverage `cov` (0..1).
#[inline]
pub fn blend(img: &mut RgbaImage, x: i32, y: i32, c: Rgba, cov: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let a = (c[3] as f32 / 255.0) * cov.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let da = p[3] as f32 / 255.0;
    let oa = a + da * (1.0 - a);
    for k in 0..3 {
        let v = (c[k] as f32 * a + p[k] as f32 * da * (1.0 - a)) / oa.max(1e-6);
        p[k] = v.round().clamp(0.0, 255.0) as u8;
    }
    p[3] = (oa * 255.0).round() as u8;
}

pub fn fill_rect(img: &mut RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgba) {
    for y in y0.max(0)..y1.min(img.height() as i32) {
        for x in x0.max(0)..x1.min(img.width() as i32) {
            blend(img, x, y, c, 1.0);
        }
    }
}

/// Anti-aliased rounded rectangle.
pub fn fill_round_rect(img: &mut RgbaImage, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, c: Rgba) {
    let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    let (hx, hy) = ((x1 - x0) * 0.5, (y1 - y0) * 0.5);
    for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(img.height() as i32) {
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(img.width() as i32) {
            let px = (x as f32 + 0.5 - cx).abs() - (hx - r);
            let py = (y as f32 + 0.5 - cy).abs() - (hy - r);
            let outside = (px.max(0.0).powi(2) + py.max(0.0).powi(2)).sqrt() + px.max(py).min(0.0) - r;
            blend(img, x, y, c, 0.5 - outside);
        }
    }
}

pub fn fill_circle(img: &mut RgbaImage, cx: f32, cy: f32, r: f32, c: Rgba) {
    fill_round_rect(img, cx - r, cy - r, cx + r, cy + r, r, c);
}

/// Vertical gradient fill.
pub fn fill_gradient(img: &mut RgbaImage, top: Rgba, bottom: Rgba) {
    let h = img.height().max(2) as f32 - 1.0;
    for y in 0..img.height() {
        let t = y as f32 / h;
        let mut c = [0u8; 4];
        for k in 0..4 {
            c[k] = (top[k] as f32 + (bottom[k] as f32 - top[k] as f32) * t).round() as u8;
        }
        for x in 0..img.width() {
            img.put_pixel(x, y, image::Rgba(c));
        }
    }
}

// ---------------------------------------------------------------- text

fn pick<'a>(chain: &'a [FontArc], ch: char) -> (&'a FontArc, GlyphId) {
    for f in chain {
        let id = f.glyph_id(ch);
        if id.0 != 0 {
            return (f, id);
        }
    }
    (&chain[0], chain[0].glyph_id(ch))
}

fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub fn text_width(chain: &[FontArc], text: &str, size: f32) -> f32 {
    if chain.is_empty() {
        return 0.0;
    }
    let scale = PxScale::from(size);
    let mut w = 0.0;
    let mut prev: Option<(usize, GlyphId)> = None;
    for ch in clean(text).chars() {
        let (f, id) = pick(chain, ch);
        let sf = f.as_scaled(scale);
        let fi = f as *const FontArc as usize;
        if let Some((pf, pid)) = prev {
            if pf == fi {
                w += sf.kern(pid, id);
            }
        }
        w += sf.h_advance(id);
        prev = Some((fi, id));
    }
    w
}

/// Draws `text` with its baseline at `y`; returns the advance width.
pub fn draw_text(img: &mut RgbaImage, chain: &[FontArc], text: &str, x: f32, y: f32, size: f32, c: Rgba) -> f32 {
    if chain.is_empty() {
        return 0.0;
    }
    let scale = PxScale::from(size);
    let mut pen = x;
    let mut prev: Option<(usize, GlyphId)> = None;
    for ch in clean(text).chars() {
        let (f, id) = pick(chain, ch);
        let sf = f.as_scaled(scale);
        let fi = f as *const FontArc as usize;
        if let Some((pf, pid)) = prev {
            if pf == fi {
                pen += sf.kern(pid, id);
            }
        }
        let glyph = id.with_scale_and_position(scale, point(pen, y));
        if let Some(outline) = f.outline_glyph(glyph) {
            let bb = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                blend(img, bb.min.x as i32 + gx as i32, bb.min.y as i32 + gy as i32, c, cov);
            });
        }
        pen += sf.h_advance(id);
        prev = Some((fi, id));
    }
    pen - x
}

/// Shortens `text` with an ellipsis so it fits in `max_w` pixels.
pub fn ellipsize(chain: &[FontArc], text: &str, size: f32, max_w: f32) -> String {
    let text = clean(text);
    if text_width(chain, &text, size) <= max_w {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let s: String = chars[..mid].iter().collect::<String>().trim_end().to_string() + "…";
        if text_width(chain, &s, size) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// Word-wraps into at most `max_lines` lines; the last line is ellipsized.
pub fn wrap(chain: &[FontArc], text: &str, size: f32, max_w: f32, max_lines: usize) -> Vec<String> {
    let text = clean(text);
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < words.len() {
        let cand = if cur.is_empty() { words[i].to_string() } else { format!("{cur} {}", words[i]) };
        if text_width(chain, &cand, size) <= max_w || cur.is_empty() {
            cur = cand;
            i += 1;
        } else {
            lines.push(std::mem::take(&mut cur));
            if lines.len() == max_lines - 1 {
                break;
            }
        }
    }
    if i < words.len() {
        let rest: Vec<&str> = words[i..].to_vec();
        let tail = if cur.is_empty() { rest.join(" ") } else { format!("{cur} {}", rest.join(" ")) };
        lines.push(ellipsize(chain, &tail, size, max_w));
    } else if !cur.is_empty() {
        lines.push(ellipsize(chain, &cur, size, max_w));
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

// ---------------------------------------------------------------- colours

pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A pleasant saturated colour chosen by hashing `key`.
pub fn key_color(key: &str) -> Rgba {
    let h = (hash_str(key) % 360) as f32;
    hsv(h, 0.55, 0.92)
}

pub fn hsv(h: f32, s: f32, v: f32) -> Rgba {
    let c = v * s;
    let hp = (h / 60.0) % 6.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    rgb(((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8)
}

// ---------------------------------------------------------------- panels

/// Largest panel texture side; matches the GPU texture array layers.
pub const WIN_TEX: u32 = 1024;
pub const CARD_W: u32 = 512;
pub const CARD_H: u32 = 160;
pub const TITLE_BAR: u32 = 44;

/// The size a screenshot is shown at inside a window panel.
fn content_size(shot: &RgbaImage) -> (u32, u32) {
    let (sw, sh) = (shot.width().max(1), shot.height().max(1));
    let s = (WIN_TEX as f32 / sw as f32).min((WIN_TEX - TITLE_BAR) as f32 / sh as f32).min(1.0);
    let cw = ((sw as f32 * s).round() as u32).clamp(64, WIN_TEX);
    let ch = ((sh as f32 * s).round() as u32).clamp(32, WIN_TEX - TITLE_BAR);
    (cw, ch)
}

/// A screenshot made as small as its panel shows it: worth keeping, to
/// draw the panel again when only the window's title changes.
pub fn fit_shot(shot: RgbaImage) -> RgbaImage {
    let (cw, ch) = content_size(&shot);
    if shot.dimensions() == (cw, ch) {
        shot
    } else {
        image::imageops::resize(&shot, cw, ch, image::imageops::FilterType::CatmullRom)
    }
}

/// A window screenshot framed with a title bar, scaled to fit WIN_TEX.
pub fn window_panel(fonts: &Fonts, shot: &RgbaImage, app_id: &str, title: &str) -> RgbaImage {
    let (cw, ch) = content_size(shot);
    let mut img = RgbaImage::from_pixel(cw, ch + TITLE_BAR, image::Rgba([12, 15, 22, 255]));

    title_bar(fonts, &mut img, app_id, title, false);

    // Contents, composited over a dark backdrop where the window is translucent.
    let resized;
    let scaled = if shot.dimensions() == (cw, ch) {
        shot
    } else {
        resized = image::imageops::resize(shot, cw, ch, image::imageops::FilterType::CatmullRom);
        &resized
    };
    for (x, y, p) in scaled.enumerate_pixels() {
        blend(&mut img, x as i32, (y + TITLE_BAR) as i32, p.0, 1.0);
    }
    img
}

/// Draws a window's title bar across the top of `img`. A program inside the
/// black hole that has the keyboard (`active`) gets a lit one.
fn title_bar(fonts: &Fonts, img: &mut RgbaImage, app_id: &str, title: &str, active: bool) {
    let cw = img.width();
    let (top, bottom, line, app_c) = if active {
        (rgb(52, 80, 132), rgb(36, 56, 100), rgb(104, 156, 236), rgb(176, 200, 240))
    } else {
        (rgb(36, 41, 54), rgb(26, 30, 40), rgb(52, 58, 74), rgb(150, 162, 186))
    };
    fill_gradient_rect(img, 0, 0, cw, TITLE_BAR, top, bottom);
    fill_rect(img, 0, TITLE_BAR as i32 - 1, cw as i32, TITLE_BAR as i32, line);
    let dot = key_color(app_id);
    fill_circle(img, 24.0, TITLE_BAR as f32 * 0.5, 7.5, dot);
    let label = if title.trim().is_empty() { app_id.to_string() } else { title.trim().to_string() };
    let app = if app_id.is_empty() { String::new() } else { format!("{app_id}  ·  ") };
    let app_w = text_width(&fonts.bold, &app, 20.0);
    let mut x = 42.0;
    if app_w < cw as f32 * 0.4 {
        x += draw_text(img, &fonts.bold, &app, x, 29.0, 20.0, app_c);
    }
    let t = ellipsize(&fonts.regular, &label, 20.0, cw as f32 - x - 16.0);
    draw_text(img, &fonts.regular, &t, x, 29.0, 20.0, rgb(232, 236, 244));
}

/// The title bar of a program running inside the black hole, `width`
/// pixels wide and TITLE_BAR high, as RGBA8.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn app_title_bar(fonts: &Fonts, width: u32, app_id: &str, title: &str, active: bool) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(width.max(1), TITLE_BAR, image::Rgba([12, 15, 22, 255]));
    title_bar(fonts, &mut img, app_id, title, active);
    img
}

fn fill_gradient_rect(img: &mut RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32, top: Rgba, bottom: Rgba) {
    let h = (y1 - y0).max(2) as f32 - 1.0;
    for y in y0..y1.min(img.height()) {
        let t = (y - y0) as f32 / h;
        let mut c = [0u8; 4];
        for k in 0..4 {
            c[k] = (top[k] as f32 + (bottom[k] as f32 - top[k] as f32) * t).round() as u8;
        }
        for x in x0..x1.min(img.width()) {
            img.put_pixel(x, y, image::Rgba(c));
        }
    }
}

/// A browser tab drawn as a card: letter icon, title and domain.
pub fn tab_card(fonts: &Fonts, title: &str, domain: &str, pinned: bool) -> RgbaImage {
    let mut img = RgbaImage::new(CARD_W, CARD_H);
    fill_gradient(&mut img, rgb(32, 38, 54), rgb(18, 22, 32));
    fill_rect(&mut img, 0, 0, CARD_W as i32, 1, rgb(70, 80, 104));
    let key = if domain.is_empty() { title } else { domain };
    let accent = key_color(key);
    fill_rect(&mut img, 0, 0, 6, CARD_H as i32, accent);

    // Icon.
    let (icx, icy) = (78.0, CARD_H as f32 * 0.5);
    fill_circle(&mut img, icx, icy, 40.0, [accent[0], accent[1], accent[2], 60]);
    fill_circle(&mut img, icx, icy, 34.0, accent);
    let letter: String = key
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "•".into());
    let lw = text_width(&fonts.bold, &letter, 38.0);
    draw_text(&mut img, &fonts.bold, &letter, icx - lw * 0.5, icy + 13.0, 38.0, rgb(16, 18, 26));

    // Text.
    let tx = 140.0;
    let max_w = CARD_W as f32 - tx - 22.0;
    let t = if title.trim().is_empty() { "New Tab" } else { title };
    let lines = wrap(&fonts.bold, t, 27.0, max_w, 2);
    let mut y = if lines.len() > 1 { 58.0 } else { 74.0 };
    for l in &lines {
        draw_text(&mut img, &fonts.bold, l, tx, y, 27.0, rgb(240, 243, 250));
        y += 33.0;
    }
    let mut sub = if domain.is_empty() { "local page".to_string() } else { domain.to_string() };
    if pinned {
        sub = format!("pinned  ·  {sub}");
    }
    let sub = ellipsize(&fonts.regular, &sub, 21.0, max_w);
    draw_text(&mut img, &fonts.regular, &sub, tx, if lines.len() > 1 { 134.0 } else { 116.0 }, 21.0, rgb(140, 152, 176));
    img
}

// ---------------------------------------------------------------- demo content

/// Synthetic windows, used with --demo or when nothing can be captured.
pub fn demo_windows(fonts: &Fonts) -> Vec<(String, String, RgbaImage)> {
    let mut out = Vec::new();

    // A terminal.
    let mut term = RgbaImage::from_pixel(900, 620, image::Rgba([16, 19, 26, 255]));
    let lines: [(&str, Rgba); 14] = [
        ("$ cargo run --release", rgb(120, 220, 140)),
        ("   Compiling blackhole v0.2.0", rgb(140, 200, 255)),
        ("    Finished release profile [optimized]", rgb(140, 200, 255)),
        ("     Running target/release/blackhole", rgb(140, 200, 255)),
        ("adapter: Vulkan, 1920x1200", rgb(200, 205, 215)),
        ("tracing geodesics: u'' + u = 1.5 u^2", rgb(200, 205, 215)),
        ("photon sphere  r = 1.5 rs", rgb(255, 200, 120)),
        ("ISCO           r = 3.0 rs", rgb(255, 200, 120)),
        ("shadow radius  b = 2.598 rs", rgb(255, 200, 120)),
        ("", rgb(0, 0, 0)),
        ("$ niri msg windows | wc -l", rgb(120, 220, 140)),
        ("5", rgb(200, 205, 215)),
        ("$ echo \"drag me into the hole\"", rgb(120, 220, 140)),
        ("drag me into the hole", rgb(200, 205, 215)),
    ];
    for (i, (l, c)) in lines.iter().enumerate() {
        draw_text(&mut term, &fonts.regular, l, 24.0, 44.0 + i as f32 * 40.0, 25.0, *c);
    }
    fill_rect(&mut term, 24, 600, 38, 604, rgb(200, 205, 215));
    out.push(("kitty".into(), "~/blackhole".into(), term));

    // Notes.
    let mut notes = RgbaImage::from_pixel(760, 900, image::Rgba([246, 244, 238, 255]));
    draw_text(&mut notes, &fonts.bold, "Event horizon", 48.0, 96.0, 52.0, rgb(30, 32, 40));
    let body = "Nothing that crosses this surface ever comes back out. Seen from far away, \
                anything falling in slows down, dims and turns red as it approaches the horizon, \
                and it never quite appears to cross it.";
    let mut y = 170.0;
    for l in wrap(&fonts.regular, body, 28.0, 660.0, 12) {
        draw_text(&mut notes, &fonts.regular, &l, 48.0, y, 28.0, rgb(60, 62, 72));
        y += 42.0;
    }
    fill_round_rect(&mut notes, 48.0, y + 30.0, 712.0, y + 260.0, 18.0, rgb(30, 34, 48));
    fill_circle(&mut notes, 380.0, y + 145.0, 70.0, rgb(255, 170, 80));
    fill_circle(&mut notes, 380.0, y + 145.0, 52.0, rgb(10, 10, 14));
    out.push(("notes".into(), "physics.md".into(), notes));

    // A picture.
    let mut pic = RgbaImage::new(1000, 640);
    for (x, y, p) in pic.enumerate_pixels_mut() {
        let t = y as f32 / 640.0;
        let s = x as f32 / 1000.0;
        let r = (40.0 + 200.0 * (1.0 - t) * (0.6 + 0.4 * s)) as u8;
        let g = (30.0 + 110.0 * (1.0 - t)) as u8;
        let b = (90.0 + 120.0 * t) as u8;
        *p = image::Rgba([r, g, b, 255]);
    }
    fill_circle(&mut pic, 640.0, 360.0, 120.0, rgb(255, 214, 150));
    for i in 0..6 {
        let y = 430.0 + i as f32 * 36.0;
        fill_rect(&mut pic, 0, y as i32, 1000, y as i32 + 18, [20, 16, 40, 110]);
    }
    out.push(("viewer".into(), "sunset.png".into(), pic));

    out
}

pub fn demo_tabs() -> Vec<(String, String)> {
    [
        ("Black hole - Wikipedia", "en.wikipedia.org"),
        ("Schwarzschild metric", "en.wikipedia.org"),
        ("Gravitational lensing explained", "esa.int"),
        ("wgpu - Rust", "docs.rs"),
        ("The Rust Programming Language", "doc.rust-lang.org"),
        ("Event Horizon Telescope", "eventhorizontelescope.org"),
        ("Interstellar: the science", "nasa.gov"),
        ("Accretion disk - Wikipedia", "en.wikipedia.org"),
        ("niri: a scrollable-tiling Wayland compositor", "github.com"),
        ("Photon sphere", "en.wikipedia.org"),
        ("Inbox", "mail.example.com"),
        ("Weather", "weather.example.com"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}
