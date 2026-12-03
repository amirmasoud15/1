//! Windows 11-style desktop shell — a software-rendered desktop environment.
//!
//! Stage 19. Simorgh already runs guest Win32 GUI programs through GDI and a
//! live framebuffer; this module adds the *shell* those programs live in: a
//! Windows 11-like desktop with the Bloom wallpaper, a centered acrylic
//! taskbar, a Start menu, and real working apps — File Explorer (navigation
//! pane, breadcrumb address bar, details list) and Settings (System > Display
//! with a brightness slider, night light, scale/resolution; Personalization
//! with a light/dark theme switch). Windows have rounded corners, drop
//! shadows, mica-style title bars and minimize/maximize/close controls; they
//! can be dragged, focused, minimized to the taskbar and maximized.
//!
//! Everything is drawn in software into an RGBA framebuffer and served by the
//! same `display` HTTP/canvas loop the games use, so it is interactive in the
//! browser (mouse + keyboard) and measurable (FPS, screenshots). No host GPU,
//! no external crates. The brightness/night-light/theme controls visibly
//! change the rendered screen, so the settings are real, not decorative.

use crate::display::Shared;

#[path = "desktop_font.rs"]
mod desktop_font;
use desktop_font::FONT8X8;

// ---------------------------------------------------------------------------
// color + canvas
// ---------------------------------------------------------------------------

/// Packed 0xAARRGGBB.
#[inline]
pub fn rgb(r: u32, g: u32, b: u32) -> u32 { 0xFF00_0000 | (r << 16) | (g << 8) | b }
#[inline]
pub fn rgba(r: u32, g: u32, b: u32, a: u32) -> u32 { (a << 24) | (r << 16) | (g << 8) | b }

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = if t < 0.0 { 0.0 } else if t > 1.0 { 1.0 } else { t };
    let ar = (a >> 16) & 255; let ag = (a >> 8) & 255; let ab = a & 255;
    let br = (b >> 16) & 255; let bg = (b >> 8) & 255; let bb = b & 255;
    let r = (ar as f32 + (br as f32 - ar as f32) * t) as u32;
    let g = (ag as f32 + (bg as f32 - ag as f32) * t) as u32;
    let bl = (ab as f32 + (bb as f32 - ab as f32) * t) as u32;
    rgb(r, g, bl)
}

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub buf: Vec<u32>,
    clip: [i32; 4],
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        Canvas { w, h, buf: vec![0xFF00_0000u32; (w as usize) * (h as usize)],
                 clip: [0, 0, w, h] }
    }
    pub fn set_clip(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) { self.clip = [x0, y0, x1, y1]; }
    pub fn reset_clip(&mut self) { self.clip = [0, 0, self.w, self.h]; }

    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: u32) {
        if x < self.clip[0] || y < self.clip[1] || x >= self.clip[2] || y >= self.clip[3] { return; }
        if x < 0 || y < 0 || x >= self.w || y >= self.h { return; }
        let a = (c >> 24) & 255;
        let i = (y * self.w + x) as usize;
        if a == 255 { self.buf[i] = c | 0xFF00_0000; return; }
        if a == 0 { return; }
        let d = self.buf[i];
        let r = (((c >> 16) & 255) * a + ((d >> 16) & 255) * (255 - a)) / 255;
        let g = (((c >> 8) & 255) * a + ((d >> 8) & 255) * (255 - a)) / 255;
        let b = ((c & 255) * a + (d & 255) * (255 - a)) / 255;
        self.buf[i] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }

    fn blend_cov(&mut self, x: i32, y: i32, c: u32, cov: f32) {
        if cov <= 0.0 { return; }
        if cov >= 1.0 { self.blend(x, y, c); return; }
        let a = (((c >> 24) & 255) as f32 * cov) as u32;
        self.blend(x, y, (a << 24) | (c & 0x00FF_FFFF));
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let x0 = x.max(self.clip[0]); let y0 = y.max(self.clip[1]);
        let x1 = (x + w).min(self.clip[2]); let y1 = (y + h).min(self.clip[3]);
        for py in y0..y1 { for px in x0..x1 { self.blend(px, py, c); } }
    }

    /// Filled rounded rectangle with anti-aliased corners (signed-distance field).
    pub fn round(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32) {
        if w <= 0 || h <= 0 { return; }
        let r = r.min(w / 2).min(h / 2);
        let cx = x as f32 + w as f32 * 0.5;
        let cy = y as f32 + h as f32 * 0.5;
        let hw = w as f32 * 0.5 - r as f32;
        let hh = h as f32 * 0.5 - r as f32;
        let rf = r as f32;
        let x0 = x.max(self.clip[0]); let y0 = y.max(self.clip[1]);
        let x1 = (x + w).min(self.clip[2]); let y1 = (y + h).min(self.clip[3]);
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hh;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - hw;
                if dx <= 0.0 && dy <= 0.0 { self.blend(px, py, c); continue; }
                let ax = if dx > 0.0 { dx } else { 0.0 };
                let ay = if dy > 0.0 { dy } else { 0.0 };
                let inside = if dx > dy { dx } else { dy };
                let inside = if inside < 0.0 { inside } else { 0.0 };
                let dist = (ax * ax + ay * ay).sqrt() + inside - rf;
                let cov = 0.5 - dist;
                if cov > 0.0 { self.blend_cov(px, py, c, cov); }
            }
        }
    }

    /// Anti-aliased 1px rounded outline (signed-distance field, honors radius).
    pub fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32) {
        if w <= 0 || h <= 0 { return; }
        let r = r.min(w / 2).min(h / 2);
        let cx = x as f32 + w as f32 * 0.5;
        let cy = y as f32 + h as f32 * 0.5;
        let hw = w as f32 * 0.5 - r as f32;
        let hh = h as f32 * 0.5 - r as f32;
        let rf = r as f32;
        let x0 = (x - 1).max(self.clip[0]); let y0 = (y - 1).max(self.clip[1]);
        let x1 = (x + w + 1).min(self.clip[2]); let y1 = (y + h + 1).min(self.clip[3]);
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hh;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - hw;
                let ax = if dx > 0.0 { dx } else { 0.0 };
                let ay = if dy > 0.0 { dy } else { 0.0 };
                let inside = if dx > dy { dx } else { dy };
                let inside = if inside < 0.0 { inside } else { 0.0 };
                let dist = (ax * ax + ay * ay).sqrt() + inside - rf;
                let cov = 0.5 - dist.abs();
                if cov > 0.0 { self.blend_cov(px, py, c, cov); }
            }
        }
    }

    pub fn vgrad(&mut self, x: i32, y: i32, w: i32, h: i32, top: u32, bot: u32) {
        if h <= 0 { return; }
        for py in 0..h {
            let t = py as f32 / h as f32;
            let c = mix(top, bot, t);
            self.fill(x, y + py, w, 1, c);
        }
    }

    pub fn circle(&mut self, cx: i32, cy: i32, r: i32, c: u32) {
        let rf = r as f32;
        for py in (cy - r - 1)..(cy + r + 2) {
            for px in (cx - r - 1)..(cx + r + 2) {
                let dx = px as f32 + 0.5 - cx as f32;
                let dy = py as f32 + 0.5 - cy as f32;
                let d = (dx * dx + dy * dy).sqrt() - rf;
                let cov = 0.5 - d;
                if cov > 0.0 { self.blend_cov(px, py, c, cov); }
            }
        }
    }

    pub fn ellipse(&mut self, cx: i32, cy: i32, rx: i32, ry: i32, c: u32) {
        if rx <= 0 || ry <= 0 { return; }
        for py in (cy - ry - 1)..(cy + ry + 2) {
            for px in (cx - rx - 1)..(cx + rx + 2) {
                let dx = (px as f32 + 0.5 - cx as f32) / rx as f32;
                let dy = (py as f32 + 0.5 - cy as f32) / ry as f32;
                let d = (dx * dx + dy * dy).sqrt() - 1.0;
                let cov = (0.5 - d) * (rx.min(ry) as f32);
                if cov > 0.0 { self.blend_cov(px, py, c, cov); }
            }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
        let dx = (x1 - x0).abs(); let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut x = x0; let mut y = y0;
        loop {
            self.blend(x, y, c);
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }

    /// Soft drop shadow behind a rounded window.
    pub fn shadow(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32) {
        for k in 1..7i32 {
            let a = (7 - k) * 7;
            self.round(x - k, y - k + 3, w + k * 2, h + k * 2, r + k, rgba(0, 0, 0, a as u32));
        }
    }

    pub fn text(&mut self, x: i32, y: i32, s: &str, c: u32, scale: i32) {
        let mut cx = x;
        for ch in s.bytes() {
            let g = FONT8X8[(ch as usize) & 127];
            for row in 0..8usize {
                let bits = g[row];
                if bits == 0 { continue; }
                for col in 0..8i32 {
                    if (bits >> col) & 1 != 0 {
                        for sy in 0..scale { for sx in 0..scale {
                            self.blend(cx + col * scale + sx, y + row as i32 * scale + sy, c);
                        }}
                    }
                }
            }
            cx += 6 * scale + scale;
        }
    }

    pub fn text_w(s: &str, scale: i32) -> i32 { s.len() as i32 * (6 * scale + scale) }

    /// Text clipped to a maximum width, ellipsized with '..' if it overflows.
    pub fn text_fit(&mut self, x: i32, y: i32, s: &str, c: u32, scale: i32, maxw: i32) {
        if Canvas::text_w(s, scale) <= maxw { self.text(x, y, s, c, scale); return; }
        let cw = 6 * scale + scale;
        let n = ((maxw - cw * 2) / cw).max(0) as usize;
        let cut: String = s.chars().take(n).collect();
        self.text(x, y, &format!("{cut}.."), c, scale);
    }

    pub fn to_rgba(&self, bright: i32, night: bool) -> Vec<u8> {
        let bf = 0.30 + 0.70 * (bright.clamp(0, 100) as f32 / 100.0);
        let mut out = vec![0u8; self.buf.len() * 4];
        for (i, &p) in self.buf.iter().enumerate() {
            let mut r = ((p >> 16) & 255) as f32 * bf;
            let mut g = ((p >> 8) & 255) as f32 * bf;
            let mut b = (p & 255) as f32 * bf;
            if night { r = (r * 1.06).min(255.0); g = g * 0.93; b = b * 0.74; }
            out[i * 4] = r as u8; out[i * 4 + 1] = g as u8;
            out[i * 4 + 2] = b as u8; out[i * 4 + 3] = 255;
        }
        out
    }
}

// ---------------------------------------------------------------------------
// model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum App { Explorer, Settings, About, Notepad, Edge, Store, Photos, Calc }

impl App {
    pub fn label(self) -> &'static str {
        match self {
            App::Explorer => "File Explorer", App::Settings => "Settings",
            App::About => "About PC", App::Notepad => "Notepad",
            App::Edge => "Edge", App::Store => "Store",
            App::Photos => "Photos", App::Calc => "Calculator",
        }
    }
}

#[derive(Clone)]
pub struct Win {
    pub id: u32,
    pub app: App,
    pub x: i32, pub y: i32, pub w: i32, pub h: i32,
    pub min: bool, pub max: bool,
    pub path: Vec<String>,
    pub sel: usize,
    pub scroll: i32,
    pub page: usize,
    pub text: String,
}

#[derive(Clone, PartialEq)]
pub enum Act {
    None, Start, Power, Search,
    Open(App), Taskbar(App), StartApp(App),
    Close(u32), Min(u32), Max(u32), Drag(u32),
    Nav(u32, Vec<String>), Row(u32, usize), Back(u32), Up(u32),
    Page(u32, usize), Night, Theme, Scale, Res, Orient,
    Bright(i32, i32),
    Accent(u32),
}

#[derive(Clone)]
pub struct Hit { pub x: i32, pub y: i32, pub w: i32, pub h: i32, pub act: Act }

pub struct Desktop {
    pub w: i32, pub h: i32,
    pub wins: Vec<Win>,
    pub next_id: u32,
    pub start_open: bool,
    pub drag: Option<(u32, i32, i32)>,
    pub bright_drag: Option<(i32, i32)>,
    pub mx: i32, pub my: i32,
    pub mb: u32, pub prev_mb: u32,
    pub wheel: i32,
    pub brightness: i32,
    pub night: bool,
    pub scale: i32,
    pub res_idx: usize,
    pub orient: usize,
    pub dark: bool,
    pub accent: u32,
    pub time_secs: u64,
    pub seq: u64,
    pub hits: Vec<Hit>,
    pub frames: u64,
    pub last_click: u64,
    pub last_row: i32,
    pub prev_vk: [u8; 256],
    pub ticks: u64,
    wp: Vec<u32>, wp_w: i32, wp_h: i32,
}

pub const RESOLUTIONS: &[(&str, i32, i32)] = &[
    ("1920 x 1080", 1920, 1080), ("1600 x 900", 1600, 900),
    ("1366 x 768", 1366, 768), ("1280 x 720", 1280, 720),
    ("1024 x 768", 1024, 768),
];
pub const TASKBAR_H: i32 = 48;
pub const TITLE_H: i32 = 36;

impl Desktop {
    pub fn new(w: i32, h: i32) -> Desktop {
        Desktop {
            w, h, wins: Vec::new(), next_id: 1, start_open: false,
            drag: None, bright_drag: None, mx: w / 2, my: h / 2, mb: 0, prev_mb: 0,
            wheel: 0, brightness: 100, night: false, scale: 100, res_idx: 0,
            orient: 0, dark: false, accent: rgb(0, 95, 184), time_secs: 0, seq: 0,
            hits: Vec::new(), frames: 0, last_click: 0, last_row: -1, prev_vk: [0; 256],
            ticks: 0, wp: Vec::new(), wp_w: 0, wp_h: 0,
        }
    }

    pub fn open(&mut self, app: App) {
        // focus existing window of this app if present
        if let Some(i) = self.wins.iter().position(|w| w.app == app) {
            let mut w = self.wins.remove(i);
            w.min = false;
            self.wins.push(w);
            self.start_open = false;
            return;
        }
        let id = self.next_id; self.next_id += 1;
        let (w, h) = match app {
            App::Explorer => (760, 480), App::Settings => (820, 520),
            App::About => (560, 440), App::Notepad => (560, 420),
            _ => (640, 460),
        };
        let off = (self.wins.len() as i32 % 5) * 26;
        let x = ((self.w - w) / 2 + off).max(8);
        let y = ((self.h - TASKBAR_H - h) / 2 + off).max(8);
        let path = match app {
            App::Explorer => vec!["This PC".to_string(), "Documents".to_string()],
            _ => Vec::new(),
        };
        let text = match app {
            App::Notepad => "Welcome to Simorgh Notepad.\r\n\r\nThis desktop shell is rendered entirely in software by the Simorgh Windows runtime — no host GPU, no Wine.\r\n\r\nTry File Explorer and Settings from the taskbar.".to_string(),
            _ => String::new(),
        };
        self.wins.push(Win { id, app, x, y, w, h, min: false, max: false,
                             path, sel: 0, scroll: 0, page: 0, text });
        self.start_open = false;
    }

    fn top_win(&self) -> Option<u32> {
        self.wins.iter().rev().find(|w| !w.min).map(|w| w.id)
    }
    fn bring_front(&mut self, id: u32) {
        if let Some(i) = self.wins.iter().position(|w| w.id == id) {
            let w = self.wins.remove(i); self.wins.push(w);
        }
    }
    fn win_rect(&self, w: &Win) -> (i32, i32, i32, i32) {
        if w.max { (0, 0, self.w, self.h - TASKBAR_H) } else { (w.x, w.y, w.w, w.h) }
    }

    // -- theme palette --
    fn win_bg(&self) -> u32 { if self.dark { rgb(32, 32, 32) } else { rgb(243, 243, 243) } }
    fn win_content(&self) -> u32 { if self.dark { rgb(40, 40, 40) } else { rgb(249, 249, 249) } }
    fn win_text(&self) -> u32 { if self.dark { rgb(240, 240, 240) } else { rgb(26, 26, 26) } }
    fn win_sub(&self) -> u32 { if self.dark { rgb(170, 170, 170) } else { rgb(96, 96, 96) } }
    fn win_card(&self) -> u32 { if self.dark { rgb(50, 50, 50) } else { rgb(255, 255, 255) } }
    fn win_line(&self) -> u32 { if self.dark { rgb(70, 70, 70) } else { rgb(229, 229, 229) } }
    fn win_hover(&self) -> u32 { if self.dark { rgb(60, 60, 60) } else { rgb(234, 234, 234) } }
}

// ---------------------------------------------------------------------------
// virtual file system
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct FsEntry { pub name: String, pub folder: bool, pub size: u64, pub modified: String, pub kind: String }

fn fe(name: &str, folder: bool, size: u64, kind: &str) -> FsEntry {
    FsEntry { name: name.to_string(), folder, size, modified: "11/24/2026 9:41 AM".to_string(), kind: kind.to_string() }
}

/// Deterministic virtual directory listing for a breadcrumb path.
pub fn list_dir(path: &[String]) -> Vec<FsEntry> {
    let last = path.last().map(|s| s.as_str()).unwrap_or("This PC");
    let mut v = Vec::new();
    match last {
        "This PC" => {
            v.push(fe("Desktop", true, 0, "File folder"));
            v.push(fe("Documents", true, 0, "File folder"));
            v.push(fe("Downloads", true, 0, "File folder"));
            v.push(fe("Music", true, 0, "File folder"));
            v.push(fe("Pictures", true, 0, "File folder"));
            v.push(fe("Videos", true, 0, "File folder"));
            v.push(fe("Local Disk (C:)", true, 237_000_000_000, "Local Disk"));
            v.push(fe("Data (D:)", true, 1_000_000_000_000, "Local Disk"));
        }
        "Desktop" => {
            v.push(fe("Projects", true, 0, "File folder"));
            v.push(fe("Shortcut - Edge", false, 2_048, "Shortcut"));
            v.push(fe("notes.txt", false, 1_204, "Text Document"));
            v.push(fe("wallpaper.png", false, 3_400_000, "PNG File"));
        }
        "Documents" => {
            v.push(fe("Projects", true, 0, "File folder"));
            v.push(fe("Work", true, 0, "File folder"));
            v.push(fe("Resume.docx", false, 48_200, "Word Document"));
            v.push(fe("Budget.xlsx", false, 22_900, "Excel Worksheet"));
            v.push(fe("Presentation.pptx", false, 1_840_000, "PowerPoint"));
            v.push(fe("Notes.txt", false, 2_048, "Text Document"));
            v.push(fe("README.md", false, 3_100, "Markdown File"));
        }
        "Downloads" => {
            v.push(fe("simorgh-setup.exe", false, 18_400_000, "Application"));
            v.push(fe("ubuntu-24.04.iso", false, 2_900_000_000, "Disc Image"));
            v.push(fe("report.pdf", false, 640_000, "PDF Document"));
            v.push(fe("archive.zip", false, 5_200_000, "Compressed Folder"));
            v.push(fe("photo.jpg", false, 2_400_000, "JPEG Image"));
        }
        "Pictures" => {
            v.push(fe("Screenshots", true, 0, "File folder"));
            v.push(fe("Camera Roll", true, 0, "File folder"));
            v.push(fe("Saved Pictures", true, 0, "File folder"));
            v.push(fe("bloom.png", false, 4_100_000, "PNG File"));
            v.push(fe("sunset.jpg", false, 3_200_000, "JPEG Image"));
            v.push(fe("mountains.jpg", false, 5_600_000, "JPEG Image"));
        }
        "Music" => {
            v.push(fe("Playlists", true, 0, "File folder"));
            v.push(fe("track01.mp3", false, 8_400_000, "MP3 File"));
            v.push(fe("track02.flac", false, 32_000_000, "FLAC File"));
        }
        "Videos" => {
            v.push(fe("Captures", true, 0, "File folder"));
            v.push(fe("clip.mp4", false, 128_000_000, "MP4 Video"));
        }
        "Projects" => {
            v.push(fe("simorgh", true, 0, "File folder"));
            v.push(fe("website", true, 0, "File folder"));
            v.push(fe("todo.txt", false, 800, "Text Document"));
        }
        "simorgh" => {
            v.push(fe("src", true, 0, "File folder"));
            v.push(fe("Cargo.toml", false, 1_100, "TOML File"));
            v.push(fe("README.md", false, 9_400, "Markdown File"));
            v.push(fe("LICENSE", false, 1_070, "Text Document"));
        }
        "src" => {
            v.push(fe("main.rs", false, 15_000, "Rust Source"));
            v.push(fe("lib.rs", false, 7_800, "Rust Source"));
            v.push(fe("cpu.rs", false, 105_000, "Rust Source"));
            v.push(fe("desktop.rs", false, 60_000, "Rust Source"));
        }
        "Local Disk (C:)" => {
            v.push(fe("Windows", true, 0, "File folder"));
            v.push(fe("Program Files", true, 0, "File folder"));
            v.push(fe("Program Files (x86)", true, 0, "File folder"));
            v.push(fe("Users", true, 0, "File folder"));
            v.push(fe("pagefile.sys", false, 4_000_000_000, "System File"));
        }
        "Windows" => {
            v.push(fe("System32", true, 0, "File folder"));
            v.push(fe("Fonts", true, 0, "File folder"));
            v.push(fe("explorer.exe", false, 4_800_000, "Application"));
            v.push(fe("notepad.exe", false, 360_000, "Application"));
        }
        "Users" => {
            v.push(fe("simorgh", true, 0, "File folder"));
            v.push(fe("Public", true, 0, "File folder"));
        }
        "Data (D:)" => {
            v.push(fe("Games", true, 0, "File folder"));
            v.push(fe("Backups", true, 0, "File folder"));
            v.push(fe("media", true, 0, "File folder"));
        }
        _ => {
            v.push(fe("New folder", true, 0, "File folder"));
            v.push(fe("document.txt", false, 1_024, "Text Document"));
        }
    }
    v
}

pub fn fmt_size(n: u64) -> String {
    if n == 0 { return String::new(); }
    if n < 1024 { return format!("{n} B"); }
    let kb = n as f64 / 1024.0;
    if kb < 1024.0 { return format!("{} KB", (kb + 0.5) as u64); }
    let mb = kb / 1024.0;
    if mb < 1024.0 { let t = (mb * 10.0 + 0.5) as u64; return format!("{}.{} MB", t / 10, t % 10); }
    let gb = mb / 1024.0;
    let t = (gb * 10.0 + 0.5) as u64;
    format!("{}.{} GB", t / 10, t % 10)
}

// ---------------------------------------------------------------------------
// icons (procedural, 16-24px)
// ---------------------------------------------------------------------------

fn icon_folder(cv: &mut Canvas, x: i32, y: i32, s: i32) {
    // classic Windows yellow folder
    let body = rgb(255, 200, 70); let tab = rgb(255, 180, 40); let edge = rgb(220, 160, 30);
    cv.round(x, y + s / 6, s, s * 5 / 6, 2, edge);
    cv.round(x, y + s / 4, s, s * 3 / 4, 2, body);
    cv.round(x, y + s / 6, s * 2 / 5, s / 4, 2, tab);
    cv.round(x + 1, y + s / 3, s - 2, s * 2 / 3, 2, rgb(255, 214, 110));
}

fn icon_file(cv: &mut Canvas, x: i32, y: i32, s: i32, c: u32) {
    let w = s * 3 / 4;
    cv.round(x, y, w, s, 2, rgb(245, 245, 245));
    cv.outline(x, y, w, s, 2, rgb(200, 200, 200));
    cv.fill(x + w - s / 3, y, s / 3, s / 3, rgb(220, 220, 220));
    cv.fill(x + 2, y + s / 2, w - 4, 1, c);
    cv.fill(x + 2, y + s / 2 + 3, w - 4, 1, c);
    cv.fill(x + 2, y + s / 2 + 6, w - 6, 1, c);
}

fn icon_drive(cv: &mut Canvas, x: i32, y: i32, s: i32) {
    cv.round(x, y + s / 4, s, s / 2, 2, rgb(180, 185, 195));
    cv.round(x, y + s / 4, s, s / 4, 2, rgb(210, 215, 225));
    cv.circle(x + s - 4, y + s / 2, 1, rgb(90, 200, 120));
}

fn icon_gear(cv: &mut Canvas, cx: i32, cy: i32, r: i32, c: u32) {
    for k in 0..8i32 {
        let a = k as f32 * std::f32::consts::PI / 4.0;
        let tx = cx + (a.cos() * r as f32) as i32;
        let ty = cy + (a.sin() * r as f32) as i32;
        cv.round(tx - 2, ty - 2, 4, 4, 1, c);
    }
    cv.circle(cx, cy, r - 1, c);
    cv.circle(cx, cy, r / 2, rgb(0, 0, 0));
}

fn icon_explorer(cv: &mut Canvas, x: i32, y: i32, s: i32) {
    // Win11 explorer: yellow folder with a blue clip
    icon_folder(cv, x, y, s);
    cv.round(x + s / 3, y, s / 3, s / 3, 1, rgb(0, 120, 212));
}

fn icon_start(cv: &mut Canvas, cx: i32, cy: i32, s: i32) {
    let g = s / 2 - 1; let gap = 1; let c = rgb(0, 120, 212);
    cv.fill(cx - g - gap, cy - g - gap, g, g, c);
    cv.fill(cx + gap, cy - g - gap, g, g, c);
    cv.fill(cx - g - gap, cy + gap, g, g, c);
    cv.fill(cx + gap, cy + gap, g, g, c);
}

fn icon_search(cv: &mut Canvas, cx: i32, cy: i32, r: i32, c: u32) {
    // ring
    for py in (cy - r)..(cy + r + 1) { for px in (cx - r)..(cx + r + 1) {
        let dx = px - cx; let dy = py - cy;
        let d = ((dx * dx + dy * dy) as f32).sqrt();
        if d <= r as f32 && d >= r as f32 - 1.6 { cv.blend(px, py, c); }
    }}
    cv.line(cx + r - 1, cy + r - 1, cx + r + 3, cy + r + 3, c);
    cv.line(cx + r, cy + r - 1, cx + r + 4, cy + r + 3, c);
}

fn icon_app(cv: &mut Canvas, app: App, x: i32, y: i32, s: i32) {
    match app {
        App::Explorer => icon_explorer(cv, x, y, s),
        App::Settings => icon_gear(cv, x + s / 2, y + s / 2, s / 2 - 1, rgb(120, 120, 120)),
        App::About => { cv.circle(x + s / 2, y + s / 2, s / 2 - 1, rgb(0, 120, 212));
                        cv.text(x + s / 2 - 2, y + s / 2 - 4, "i", rgb(255, 255, 255), 1); }
        App::Notepad => { cv.round(x, y, s, s, 2, rgb(255, 255, 255));
                          cv.outline(x, y, s, s, 2, rgb(150, 150, 150));
                          cv.fill(x + 2, y + 3, s - 4, 1, rgb(0, 120, 212));
                          for k in 0..4 { cv.fill(x + 2, y + 6 + k * 3, s - 4, 1, rgb(170, 170, 170)); } }
        App::Edge => { cv.circle(x + s / 2, y + s / 2, s / 2 - 1, rgb(12, 120, 200));
                       cv.circle(x + s / 2 + 2, y + s / 2, s / 3, rgb(60, 190, 220)); }
        App::Store => { cv.round(x, y, s, s, 3, rgb(0, 120, 212));
                        cv.fill(x + s / 4, y + s / 4, s / 2, s / 2, rgb(255, 255, 255)); }
        App::Photos => { cv.round(x, y, s, s, 3, rgb(255, 140, 0));
                         cv.circle(x + s / 3, y + s / 3, s / 6, rgb(255, 230, 150)); }
        App::Calc => { cv.round(x, y, s, s, 3, rgb(70, 70, 70));
                       cv.fill(x + 2, y + 2, s - 4, s / 4, rgb(120, 200, 160));
                       for r in 0..3 { for c in 0..3 { cv.fill(x + 3 + c * (s / 3 - 1), y + s / 2 + r * 3, 2, 2, rgb(220, 220, 220)); } } }
    }
}

// ---------------------------------------------------------------------------
// wallpaper
// ---------------------------------------------------------------------------

fn draw_wallpaper(cv: &mut Canvas, w: i32, h: i32) {
    // Windows 11 "Bloom": deep blue gradient + a glowing abstract flower.
    cv.vgrad(0, 0, w, h, rgb(20, 50, 86), rgb(7, 20, 38));
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.44;
    let base = (w.min(h) as f32) * 0.30;
    // soft radial glow
    for k in (1..10).rev() {
        let rr = base * (1.0 + k as f32 * 0.16);
        cv.circle(cx as i32, cy as i32, rr as i32, rgba(30, 110, 170, 6));
    }
    // petals
    let petals = 6;
    for layer in 0..3 {
        let pr = base * (0.95 - layer as f32 * 0.22);
        let alpha = 40 + layer * 26;
        let col = match layer {
            0 => rgba(20, 90, 160, alpha),
            1 => rgba(30, 150, 200, alpha),
            _ => rgba(90, 210, 235, alpha),
        };
        for k in 0..petals {
            let a = k as f32 * std::f32::consts::PI * 2.0 / petals as f32 + layer as f32 * 0.3;
            let px = cx + a.cos() * base * 0.55;
            let py = cy + a.sin() * base * 0.55;
            cv.ellipse(px as i32, py as i32, (pr * 0.62) as i32, (pr * 0.40) as i32, col);
        }
    }
    // bright core
    cv.circle(cx as i32, cy as i32, (base * 0.34) as i32, rgba(150, 230, 250, 70));
    cv.circle(cx as i32, cy as i32, (base * 0.18) as i32, rgba(220, 250, 255, 90));
    // vignette
    for k in 0..40 {
        let a = (40 - k) as u32;
        cv.outline(k, k, w - k * 2, h - k * 2, 0, rgba(0, 0, 0, a / 3));
    }
}

// ---------------------------------------------------------------------------
// taskbar + start menu
// ---------------------------------------------------------------------------

fn clock_strings(secs: u64) -> (String, String) {
    let days = secs / 86400;
    let tod = secs % 86400;
    let hh = tod / 3600; let mm = (tod % 3600) / 60;
    let ampm = if hh < 12 { "AM" } else { "PM" };
    let h12 = if hh % 12 == 0 { 12 } else { hh % 12 };
    let mm_s = if mm < 10 { format!("0{}", mm) } else { format!("{}", mm) };
    let time = format!("{}:{} {}", h12, mm_s, ampm);
    // civil date from days since epoch (Howard Hinnant's algorithm)
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let _ = y + if m <= 2 { 1 } else { 0 };
    let date = format!("{}/{}", m, d);
    let yr = y + if m <= 2 { 1 } else { 0 };
    (time, format!("{}/{}", date, yr))
}

const PINNED: &[App] = &[App::Explorer, App::Settings, App::Edge, App::Store, App::Photos, App::Notepad, App::About];

fn draw_taskbar(d: &mut Desktop, cv: &mut Canvas) {
    let w = d.w; let h = d.h; let ty = h - TASKBAR_H;
    cv.fill(0, ty, w, TASKBAR_H, rgba(28, 28, 30, 235));
    cv.fill(0, ty, w, 1, rgba(255, 255, 255, 18));
    let icon = 24; let cell = 44;
    let n = PINNED.len() as i32 + 3; // start, search, taskview + pinned
    let total = n * cell;
    let mut x = (w - total) / 2;
    let cy = ty + TASKBAR_H / 2;
    let hovered = |d: &Desktop, x: i32| -> bool { d.mx >= x && d.mx < x + cell && d.my >= ty };
    // start
    let hx = x;
    if hovered(d, hx) { cv.round(hx + 4, ty + 6, cell - 8, TASKBAR_H - 12, 4, rgba(255, 255, 255, 22)); }
    if d.start_open { cv.round(hx + 4, ty + 6, cell - 8, TASKBAR_H - 12, 4, rgba(255, 255, 255, 30)); }
    icon_start(cv, hx + cell / 2, cy, 22);
    d.hits.push(Hit { x: hx, y: ty, w: cell, h: TASKBAR_H, act: Act::Start });
    x += cell;
    // search
    if hovered(d, x) { cv.round(x + 4, ty + 6, cell - 8, TASKBAR_H - 12, 4, rgba(255, 255, 255, 22)); }
    icon_search(cv, x + cell / 2 - 2, cy - 2, 6, rgb(230, 230, 230));
    d.hits.push(Hit { x, y: ty, w: cell, h: TASKBAR_H, act: Act::Search });
    x += cell;
    // task view
    if hovered(d, x) { cv.round(x + 4, ty + 6, cell - 8, TASKBAR_H - 12, 4, rgba(255, 255, 255, 22)); }
    cv.round(x + cell / 2 - 8, cy - 6, 16, 12, 2, rgba(230, 230, 230, 60));
    cv.outline(x + cell / 2 - 8, cy - 6, 16, 12, 2, rgb(230, 230, 230));
    d.hits.push(Hit { x, y: ty, w: cell, h: TASKBAR_H, act: Act::None });
    x += cell;
    // pinned apps
    let top = d.top_win();
    for &app in PINNED {
        let running = d.wins.iter().any(|wn| wn.app == app);
        let focused = top.and_then(|id| d.wins.iter().find(|wn| wn.id == id)).map(|wn| wn.app == app).unwrap_or(false);
        if hovered(d, x) { cv.round(x + 4, ty + 6, cell - 8, TASKBAR_H - 12, 4, rgba(255, 255, 255, 22)); }
        icon_app(cv, app, x + cell / 2 - icon / 2, cy - icon / 2, icon);
        if running {
            let iw = if focused { 16 } else { 6 };
            cv.round(x + cell / 2 - iw / 2, ty + TASKBAR_H - 4, iw, 3, 1,
                     if focused { d.accent } else { rgb(180, 180, 180) });
        }
        d.hits.push(Hit { x, y: ty, w: cell, h: TASKBAR_H, act: Act::Taskbar(app) });
        x += cell;
    }
    // system tray (right)
    let mut rx = w - 8;
    // clock
    let (time, date) = clock_strings(d.time_secs);
    let tw = Canvas::text_w(&time, 1).max(Canvas::text_w(&date, 1));
    rx -= tw + 10;
    cv.text(rx, ty + 10, &time, rgb(240, 240, 240), 1);
    cv.text(rx, ty + 24, &date, rgb(240, 240, 240), 1);
    d.hits.push(Hit { x: rx - 4, y: ty, w: tw + 18, h: TASKBAR_H, act: Act::None });
    rx -= 8;
    // tray icons: network, volume, battery
    rx -= 22; icon_tray_net(cv, rx + 4, cy - 6, rgb(235, 235, 235));
    rx -= 22; icon_tray_vol(cv, rx + 4, cy - 6, rgb(235, 235, 235));
    rx -= 26; icon_tray_bat(cv, rx + 2, cy - 5, rgb(235, 235, 235));
    d.hits.push(Hit { x: rx, y: ty, w: 70, h: TASKBAR_H, act: Act::None });
    // show desktop sliver
    cv.fill(w - 3, ty + 6, 2, TASKBAR_H - 12, rgba(255, 255, 255, 40));
}

fn icon_tray_net(cv: &mut Canvas, x: i32, y: i32, c: u32) {
    // wifi arcs approximated by stacked bars
    for k in 0..4 { cv.fill(x + k * 3, y + 9 - k * 2, 2, 3 + k * 2, c); }
}
fn icon_tray_vol(cv: &mut Canvas, x: i32, y: i32, c: u32) {
    cv.fill(x, y + 3, 3, 5, c);
    cv.line(x + 3, y + 3, x + 7, y, c); cv.line(x + 7, y, x + 7, y + 11, c); cv.line(x + 7, y + 11, x + 3, y + 8, c);
    cv.line(x + 9, y + 3, x + 11, y + 5, c); cv.line(x + 11, y + 5, x + 9, y + 8, c);
}
fn icon_tray_bat(cv: &mut Canvas, x: i32, y: i32, c: u32) {
    cv.outline(x, y, 18, 10, 1, c);
    cv.fill(x + 18, y + 3, 2, 4, c);
    cv.fill(x + 2, y + 2, 12, 6, c);
}

const START_APPS: &[App] = &[App::Edge, App::Explorer, App::Settings, App::Notepad, App::Store, App::Photos,
                             App::Calc, App::About, App::Edge, App::Store, App::Photos, App::Notepad];

fn draw_start(d: &mut Desktop, cv: &mut Canvas) {
    if !d.start_open { return; }
    let sw = 560; let sh = 500;
    let sx = (d.w - sw) / 2;
    let sy = d.h - TASKBAR_H - sh - 12;
    cv.shadow(sx, sy, sw, sh, 12);
    cv.round(sx, sy, sw, sh, 12, rgba(36, 36, 40, 244));
    cv.outline(sx, sy, sw, sh, 12, rgba(255, 255, 255, 20));
    // search box
    let bx = sx + 28; let by = sy + 24; let bw = sw - 56;
    cv.round(bx, by, bw, 32, 16, rgba(255, 255, 255, 26));
    cv.outline(bx, by, bw, 32, 16, rgba(255, 255, 255, 30));
    icon_search(cv, bx + 16, by + 14, 5, rgb(200, 200, 200));
    cv.text(bx + 32, by + 11, "Search for apps, settings, and documents", rgb(190, 190, 190), 1);
    d.hits.push(Hit { x: bx, y: by, w: bw, h: 32, act: Act::Search });
    // pinned header
    cv.text(sx + 28, sy + 76, "Pinned", rgb(245, 245, 245), 1);
    cv.round(sx + sw - 110, sy + 70, 82, 24, 4, rgba(255, 255, 255, 20));
    cv.text(sx + sw - 100, sy + 78, "All apps >", rgb(230, 230, 230), 1);
    // grid 6 x 2
    let gx = sx + 28; let gy = sy + 104; let cw = (sw - 56) / 6; let chh = 84;
    for (i, &app) in START_APPS.iter().enumerate() {
        let col = (i % 6) as i32; let row = (i / 6) as i32;
        let ax = gx + col * cw; let ay = gy + row * chh;
        let hov = d.mx >= ax && d.mx < ax + cw && d.my >= ay && d.my < ay + chh;
        if hov { cv.round(ax + 4, ay + 2, cw - 8, chh - 6, 6, rgba(255, 255, 255, 22)); }
        icon_app(cv, app, ax + cw / 2 - 16, ay + 10, 32);
        let lbl = app.label();
        let lw = Canvas::text_w(lbl, 1);
        cv.text_fit(ax + (cw - lw) / 2, ay + 52, lbl, rgb(235, 235, 235), 1, cw - 8);
        d.hits.push(Hit { x: ax, y: ay, w: cw, h: chh, act: Act::StartApp(app) });
    }
    // recommended
    let ry = gy + chh * 2 + 12;
    cv.text(sx + 28, ry, "Recommended", rgb(245, 245, 245), 1);
    let recs = [("Resume.docx", "Recently added"), ("Budget.xlsx", "2h ago"), ("notes.txt", "Yesterday")];
    for (i, (name, sub)) in recs.iter().enumerate() {
        let rx = sx + 28 + (i as i32 % 2) * ((sw - 56) / 2);
        let rry = ry + 24 + (i as i32 / 2) * 44;
        icon_file(cv, rx, rry, 24, rgb(0, 120, 212));
        cv.text(rx + 32, rry + 2, name, rgb(235, 235, 235), 1);
        cv.text(rx + 32, rry + 16, sub, rgb(160, 160, 160), 1);
    }
    // bottom bar: user + power
    let by2 = sy + sh - 48;
    cv.fill(sx, by2, sw, 1, rgba(255, 255, 255, 18));
    cv.circle(sx + 40, by2 + 24, 12, rgb(0, 120, 212));
    cv.text(sx + 36, by2 + 19, "S", rgb(255, 255, 255), 1);
    cv.text(sx + 60, by2 + 19, "Simorgh User", rgb(240, 240, 240), 1);
    d.hits.push(Hit { x: sx + 24, y: by2 + 8, w: 200, h: 32, act: Act::None });
    let px = sx + sw - 48;
    let hov = d.mx >= px && d.mx < px + 32 && d.my >= by2 + 8 && d.my < by2 + 40;
    if hov { cv.round(px, by2 + 8, 32, 32, 4, rgba(255, 255, 255, 22)); }
    // power glyph
    for py in (by2 + 16)..(by2 + 33) { for pxx in (px + 8)..(px + 25) {
        let dx = pxx - (px + 16); let dy = py - (by2 + 24);
        let dd = ((dx * dx + dy * dy) as f32).sqrt();
        if dd <= 8.0 && dd >= 6.4 && !(dy < -3 && dx.abs() < 3) { cv.blend(pxx, py, rgb(240, 240, 240)); }
    }}
    cv.fill(px + 15, by2 + 14, 2, 8, rgb(240, 240, 240));
    d.hits.push(Hit { x: px, y: by2 + 8, w: 32, h: 32, act: Act::Power });
}
// ---------------------------------------------------------------------------
// window chrome
// ---------------------------------------------------------------------------

fn win_title(w: &Win) -> String {
    match w.app {
        App::Explorer => w.path.last().cloned().unwrap_or_else(|| "File Explorer".to_string()),
        App::Settings => "Settings".to_string(),
        App::About => "About".to_string(),
        App::Notepad => "Untitled - Notepad".to_string(),
        _ => w.app.label().to_string(),
    }
}

fn draw_window(d: &mut Desktop, cv: &mut Canvas, w: &Win) {
    let (x, y, ww, hh) = d.win_rect(w);
    let focused = d.top_win() == Some(w.id);
    cv.shadow(x, y, ww, hh, 8);
    cv.round(x, y, ww, hh, 8, d.win_bg());
    // title bar
    icon_app(cv, w.app, x + 12, y + 8, 20);
    let title = win_title(w);
    cv.text_fit(x + 40, y + 13, &title, d.win_text(), 1, ww - 40 - 150);
    // window controls
    let cw = 46;
    let cxmin = x + ww - cw * 3;
    let cxmax = x + ww - cw * 2;
    let cxclose = x + ww - cw;
    let cy = y;
    let hov = |d: &Desktop, bx: i32| -> bool { d.mx >= bx && d.mx < bx + cw && d.my >= cy && d.my < cy + TITLE_H };
    // drag region (title bar minus controls) — pushed first so controls win
    d.hits.push(Hit { x, y, w: ww - cw * 3, h: TITLE_H, act: Act::Drag(w.id) });
    // minimize
    if hov(d, cxmin) { cv.fill(cxmin, cy, cw, TITLE_H, d.win_hover()); }
    cv.fill(cxmin + cw / 2 - 5, cy + TITLE_H / 2, 10, 1, d.win_text());
    d.hits.push(Hit { x: cxmin, y: cy, w: cw, h: TITLE_H, act: Act::Min(w.id) });
    // maximize
    if hov(d, cxmax) { cv.fill(cxmax, cy, cw, TITLE_H, d.win_hover()); }
    cv.outline(cxmax + cw / 2 - 5, cy + TITLE_H / 2 - 5, 10, 10, 1, d.win_text());
    d.hits.push(Hit { x: cxmax, y: cy, w: cw, h: TITLE_H, act: Act::Max(w.id) });
    // close
    let close_hov = hov(d, cxclose);
    if close_hov { cv.round(cxclose, cy, cw, TITLE_H, 0, rgb(196, 43, 28)); }
    let xc = if close_hov { rgb(255, 255, 255) } else { d.win_text() };
    let ccx = cxclose + cw / 2; let ccy = cy + TITLE_H / 2;
    cv.line(ccx - 5, ccy - 5, ccx + 5, ccy + 5, xc);
    cv.line(ccx - 5, ccy + 5, ccx + 5, ccy - 5, xc);
    cv.line(ccx - 4, ccy - 5, ccx + 6, ccy + 5, xc);
    cv.line(ccx - 5, ccy - 4, ccx + 5, ccy + 6, xc);
    d.hits.push(Hit { x: cxclose, y: cy, w: cw, h: TITLE_H, act: Act::Close(w.id) });
    // content
    let cx = x; let cyy = y + TITLE_H; let cww = ww; let chh = hh - TITLE_H;
    cv.set_clip(cx, cyy, cx + cww, cyy + chh);
    match w.app {
        App::Explorer => draw_explorer(d, cv, w, cx, cyy, cww, chh),
        App::Settings => draw_settings(d, cv, w, cx, cyy, cww, chh),
        App::About => draw_about(d, cv, w, cx, cyy, cww, chh),
        App::Notepad => draw_notepad(d, cv, w, cx, cyy, cww, chh),
        _ => draw_placeholder(d, cv, w, cx, cyy, cww, chh),
    }
    cv.reset_clip();
    let _ = focused;
    cv.outline(x, y, ww, hh, 8, if focused { rgba(0, 0, 0, 40) } else { d.win_line() });
}

// ---------------------------------------------------------------------------
// File Explorer
// ---------------------------------------------------------------------------

fn nav_items() -> Vec<(&'static str, Vec<String>, u8)> {
    // (label, path, icon-kind)  kind: 0 folder, 1 pc, 2 network
    vec![
        ("Desktop", vec!["This PC".into(), "Desktop".into()], 0),
        ("Downloads", vec!["This PC".into(), "Downloads".into()], 0),
        ("Documents", vec!["This PC".into(), "Documents".into()], 0),
        ("Pictures", vec!["This PC".into(), "Pictures".into()], 0),
        ("Music", vec!["This PC".into(), "Music".into()], 0),
        ("Videos", vec!["This PC".into(), "Videos".into()], 0),
        ("This PC", vec!["This PC".into()], 1),
        ("Network", vec!["Network".into()], 2),
    ]
}

fn draw_explorer(d: &mut Desktop, cv: &mut Canvas, w: &Win, x: i32, y: i32, ww: i32, hh: i32) {
    let id = w.id;
    let bg = d.win_content();
    cv.fill(x, y, ww, hh, bg);
    let txt = d.win_text(); let sub = d.win_sub(); let line = d.win_line();
    // ---- row 1: nav buttons + address bar + search ----
    let r1 = y;
    let mut bx = x + 8;
    // back / forward / up
    for k in 0..3 {
        let hov = d.mx >= bx && d.mx < bx + 30 && d.my >= r1 + 6 && d.my < r1 + 34;
        if hov { cv.round(bx, r1 + 6, 30, 28, 4, d.win_hover()); }
        let cx = bx + 15; let cy = r1 + 20;
        if k == 0 { cv.line(cx + 4, cy - 5, cx - 4, cy, txt); cv.line(cx - 4, cy, cx + 4, cy + 5, txt);
                    d.hits.push(Hit { x: bx, y: r1 + 6, w: 30, h: 28, act: Act::Back(id) }); }
        else if k == 1 { cv.line(cx - 4, cy - 5, cx + 4, cy, sub); cv.line(cx + 4, cy, cx - 4, cy + 5, sub); }
        else { cv.line(cx - 5, cy + 3, cx, cy - 4, txt); cv.line(cx, cy - 4, cx + 5, cy + 3, txt);
               cv.line(cx, cy - 4, cx, cy + 5, txt);
               d.hits.push(Hit { x: bx, y: r1 + 6, w: 30, h: 28, act: Act::Up(id) }); }
        bx += 32;
    }
    // address bar (breadcrumb)
    let ab_x = bx + 4; let ab_w = ww - (ab_x - x) - 180;
    cv.round(ab_x, r1 + 8, ab_w, 26, 4, d.win_card());
    cv.outline(ab_x, r1 + 8, ab_w, 26, 4, line);
    let mut px = ab_x + 10;
    cv.fill(px, r1 + 15, 10, 10, rgb(0, 120, 212)); px += 16;
    for (i, seg) in w.path.iter().enumerate() {
        if i > 0 { cv.text(px, r1 + 16, ">", sub, 1); px += 12; }
        cv.text_fit(px, r1 + 16, seg, txt, 1, ab_x + ab_w - px - 12);
        px += Canvas::text_w(seg, 1) + 8;
        if px > ab_x + ab_w - 20 { break; }
    }
    // search box
    let sb_x = x + ww - 172;
    cv.round(sb_x, r1 + 8, 164, 26, 4, d.win_card());
    cv.outline(sb_x, r1 + 8, 164, 26, 4, line);
    icon_search(cv, sb_x + 12, r1 + 19, 4, sub);
    cv.text(sb_x + 26, r1 + 16, &format!("Search {}", w.path.last().map(|s| s.as_str()).unwrap_or("")), sub, 1);
    // ---- row 2: command bar ----
    let r2 = y + 40;
    cv.fill(x, r2, ww, 36, bg);
    cv.fill(x, r2 + 35, ww, 1, line);
    let mut cx = x + 12;
    // New button
    cv.round(cx, r2 + 6, 64, 24, 4, d.win_card());
    cv.outline(cx, r2 + 6, 64, 24, 4, line);
    cv.text(cx + 10, r2 + 14, "+ New", txt, 1);
    cx += 76;
    cv.fill(cx, r2 + 8, 1, 20, line); cx += 12;
    // command icons (cut/copy/paste/rename/share/delete) as small glyphs + labels
    let cmds = ["Cut", "Copy", "Paste", "Rename", "Share", "Delete"];
    for c in cmds {
        let cwid = Canvas::text_w(c, 1) + 26;
        let hov = d.mx >= cx && d.mx < cx + cwid && d.my >= r2 + 6 && d.my < r2 + 30;
        if hov { cv.round(cx, r2 + 6, cwid, 24, 4, d.win_hover()); }
        cv.round(cx + 6, r2 + 12, 10, 10, 2, sub);
        cv.text(cx + 20, r2 + 14, c, txt, 1);
        cx += cwid + 2;
    }
    // sort / view on right
    let vx = x + ww - 130;
    cv.text(vx, r2 + 14, "Sort", txt, 1);
    cv.text(vx + 50, r2 + 14, "View", txt, 1);
    // ---- body: nav pane + content ----
    let body_y = y + 76;
    let status_h = 24;
    let body_h = hh - 76 - status_h;
    let nav_w = 180;
    // nav pane
    cv.fill(x, body_y, nav_w, body_h, bg);
    cv.fill(x + nav_w - 1, body_y, 1, body_h, line);
    let mut ny = body_y + 8;
    cv.text(x + 12, ny, "Quick access", sub, 1); ny += 22;
    for (label, path, kind) in nav_items() {
        let hov = d.mx >= x && d.mx < x + nav_w - 1 && d.my >= ny && d.my < ny + 26;
        let active = w.path == path;
        if active { cv.round(x + 4, ny, nav_w - 10, 26, 4, d.win_hover()); }
        else if hov { cv.round(x + 4, ny, nav_w - 10, 26, 4, d.win_hover()); }
        if active { cv.fill(x + 6, ny + 6, 3, 14, d.accent); }
        if kind == 1 { icon_drive(cv, x + 16, ny + 5, 16); }
        else if kind == 2 { cv.circle(x + 24, ny + 13, 7, rgb(0, 120, 212)); }
        else { icon_folder(cv, x + 16, ny + 5, 16); }
        cv.text(x + 40, ny + 9, label, txt, 1);
        d.hits.push(Hit { x: x + 4, y: ny, w: nav_w - 10, h: 26, act: Act::Nav(id, path) });
        ny += 28;
        if ny > body_y + body_h - 20 { break; }
    }
    // content list
    let lx = x + nav_w; let lw = ww - nav_w;
    cv.fill(lx, body_y, lw, body_h, d.win_card());
    // column headers
    let size_x = lx + lw - 70;
    let type_x = size_x - 115;
    let date_x = type_x - 135;
    let name_w = date_x - lx;
    cv.fill(lx, body_y, lw, 24, d.win_card());
    cv.fill(lx, body_y + 23, lw, 1, line);
    cv.text(lx + 36, body_y + 8, "Name", sub, 1);
    cv.text(date_x + 8, body_y + 8, "Date modified", sub, 1);
    cv.text(type_x + 8, body_y + 8, "Type", sub, 1);
    cv.text(size_x + 8, body_y + 8, "Size", sub, 1);
    let entries = list_dir(&w.path);
    let row_h = 26;
    let list_y = body_y + 24;
    let visible_h = body_h - 24;
    let scroll = w.scroll.max(0);
    cv.set_clip(lx, list_y, lx + lw, list_y + visible_h);
    for (i, e) in entries.iter().enumerate() {
        let ry = list_y + i as i32 * row_h - scroll;
        if ry + row_h < list_y || ry > list_y + visible_h { continue; }
        let selected = w.sel == i;
        let hov = d.mx >= lx && d.mx < lx + lw && d.my >= ry && d.my < ry + row_h;
        if selected { cv.round(lx + 4, ry + 1, lw - 8, row_h - 2, 4, mix(d.win_card(), d.accent, 0.16)); }
        else if hov { cv.round(lx + 4, ry + 1, lw - 8, row_h - 2, 4, d.win_hover()); }
        if e.folder {
            if e.kind == "Local Disk" { icon_drive(cv, lx + 12, ry + 5, 16); }
            else { icon_folder(cv, lx + 12, ry + 5, 16); }
        } else {
            let fc = match e.kind.as_str() {
                "Word Document" => rgb(43, 87, 154), "Excel Worksheet" => rgb(33, 115, 70),
                "PowerPoint" => rgb(183, 71, 42), "PDF Document" => rgb(200, 50, 50),
                "PNG File" | "JPEG Image" => rgb(120, 90, 200), _ => rgb(110, 110, 110),
            };
            icon_file(cv, lx + 14, ry + 4, 18, fc);
        }
        cv.text_fit(lx + 36, ry + 9, &e.name, txt, 1, name_w - 44);
        cv.text(date_x + 8, ry + 9, &e.modified, sub, 1);
        cv.text_fit(type_x + 8, ry + 9, &e.kind, sub, 1, 100);
        let sz = if e.folder && e.kind != "Local Disk" { String::new() } else { fmt_size(e.size) };
        cv.text(size_x + 8, ry + 9, &sz, sub, 1);
        d.hits.push(Hit { x: lx, y: ry, w: lw, h: row_h, act: Act::Row(id, i) });
    }
    cv.reset_clip();
    cv.set_clip(x, y, x + ww, y + hh);
    // status bar
    let sy = y + hh - status_h;
    cv.fill(x, sy, ww, status_h, bg);
    cv.fill(x, sy, ww, 1, line);
    cv.text(x + 12, sy + 8, &format!("{} items", entries.len()), sub, 1);
    if w.sel < entries.len() {
        cv.text(x + 120, sy + 8, &format!("1 item selected", ), txt, 1);
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn settings_pages() -> Vec<&'static str> {
    vec!["System", "Bluetooth & devices", "Network & internet", "Personalization",
         "Apps", "Accounts", "Time & language", "Gaming", "Accessibility",
         "Privacy & security", "Windows Update"]
}

fn toggle(cv: &mut Canvas, x: i32, y: i32, on: bool, accent: u32) {
    let c = if on { accent } else { rgb(150, 150, 150) };
    cv.round(x, y, 40, 20, 10, c);
    let kx = if on { x + 22 } else { x + 4 };
    cv.circle(kx + 6, y + 10, 7, rgb(255, 255, 255));
}

fn dropdown(cv: &mut Canvas, x: i32, y: i32, w: i32, label: &str, txt: u32, card: u32, line: u32) {
    cv.round(x, y, w, 32, 4, card);
    cv.outline(x, y, w, 32, 4, line);
    cv.text_fit(x + 12, y + 12, label, txt, 1, w - 36);
    let cx = x + w - 18; let cy = y + 14;
    cv.line(cx - 4, cy, cx, cy + 4, txt); cv.line(cx, cy + 4, cx + 4, cy, txt);
}

fn draw_settings(d: &mut Desktop, cv: &mut Canvas, w: &Win, x: i32, y: i32, ww: i32, hh: i32) {
    let id = w.id;
    let bg = d.win_content(); let txt = d.win_text(); let sub = d.win_sub();
    let card = d.win_card(); let line = d.win_line();
    cv.fill(x, y, ww, hh, bg);
    let side_w = 240;
    // sidebar
    cv.fill(x, y, side_w, hh, bg);
    // account card
    cv.circle(x + 28, y + 30, 16, d.accent);
    cv.text(x + 23, y + 25, "S", rgb(255, 255, 255), 1);
    cv.text(x + 52, y + 20, "Simorgh User", txt, 1);
    cv.text(x + 52, y + 34, "user@simorgh.local", sub, 1);
    // search
    cv.round(x + 16, y + 58, side_w - 32, 28, 4, card);
    cv.outline(x + 16, y + 58, side_w - 32, 28, 4, line);
    icon_search(cv, x + 28, y + 71, 4, sub);
    cv.text(x + 42, y + 68, "Find a setting", sub, 1);
    // nav
    let mut ny = y + 100;
    for (i, page) in settings_pages().iter().enumerate() {
        let hov = d.mx >= x + 8 && d.mx < x + side_w - 8 && d.my >= ny && d.my < ny + 30;
        let active = w.page == i;
        if active { cv.round(x + 8, ny, side_w - 16, 30, 4, d.win_hover()); cv.fill(x + 10, ny + 7, 3, 16, d.accent); }
        else if hov { cv.round(x + 8, ny, side_w - 16, 30, 4, d.win_hover()); }
        cv.round(x + 20, ny + 8, 14, 14, 3, if active { d.accent } else { sub });
        cv.text(x + 44, ny + 11, page, txt, 1);
        d.hits.push(Hit { x: x + 8, y: ny, w: side_w - 16, h: 30, act: Act::Page(id, i) });
        ny += 32;
        if ny > y + hh - 16 { break; }
    }
    // content
    let px = x + side_w + 28;
    let pw = ww - side_w - 56;
    let scroll = w.scroll.max(0);
    cv.set_clip(x + side_w, y, x + ww, y + hh);
    let mut cy = y + 28 - scroll;
    let page = w.page;
    let title = settings_pages()[page];
    if page == 0 {
        cv.text(px, cy, "System  >  Display", sub, 1); cy += 22;
        cv.text(px, cy, "Display", txt, 3); cy += 40;
        // monitor preview
        cv.round(px, cy, 220, 130, 8, rgb(20, 50, 86));
        cv.round(px + 6, cy + 6, 208, 100, 4, rgb(30, 90, 150));
        cv.text(px + 100, cy + 48, "1", rgb(255, 255, 255), 3);
        cv.round(px + 90, cy + 116, 40, 8, 2, rgb(120, 120, 120));
        cy += 150;
        // Brightness & color card
        cy = settings_card(cv, px, cy, pw, "Brightness & color", card, line, txt);
        cv.text(px + 16, cy, "Brightness", txt, 1);
        cv.text(px + 16, cy + 16, "Adjust the brightness of the built-in display", sub, 1);
        let tx = px + 16; let tw = pw - 120; let ty = cy + 44;
        cv.round(tx, ty, tw, 4, 2, line);
        let frac = d.brightness as f32 / 100.0;
        cv.round(tx, ty, (tw as f32 * frac) as i32, 4, 2, d.accent);
        let kx = tx + (tw as f32 * frac) as i32;
        cv.circle(kx, ty + 2, 9, rgb(255, 255, 255));
        cv.outline(kx - 9, ty - 7, 18, 18, 9, d.accent);
        cv.text(tx + tw + 16, ty - 4, &format!("{}%", d.brightness), txt, 1);
        d.hits.push(Hit { x: tx - 10, y: ty - 12, w: tw + 20, h: 28, act: Act::Bright(tx, tx + tw) });
        cy += 76;
        cv.fill(px + 16, cy, pw - 32, 1, line); cy += 14;
        cv.text(px + 16, cy, "Night light", txt, 1);
        cv.text(px + 16, cy + 16, "Show warmer colors to help block blue light", sub, 1);
        let nx = px + pw - 60;
        toggle(cv, nx, cy + 4, d.night, d.accent);
        d.hits.push(Hit { x: nx - 4, y: cy, w: 48, h: 28, act: Act::Night });
        cy += 44;
        cv.text(px + 16, cy, if d.night { "Turn off now" } else { "Turn on now" }, d.accent, 1);
        d.hits.push(Hit { x: px + 16, y: cy - 2, w: 120, h: 16, act: Act::Night });
        cy += 30;
        // Scale & layout card
        cy = settings_card(cv, px, cy, pw, "Scale & layout", card, line, txt);
        cv.text(px + 16, cy, "Scale", txt, 1);
        cv.text(px + 16, cy + 16, "Change the size of text, apps, and other items", sub, 1);
        let dx = px + pw - 200;
        dropdown(cv, dx, cy, 180, &format!("{}%", d.scale), txt, card, line);
        d.hits.push(Hit { x: dx, y: cy, w: 180, h: 32, act: Act::Scale });
        cy += 50;
        cv.text(px + 16, cy, "Display resolution", txt, 1);
        cv.text(px + 16, cy + 16, "Change the resolution of the display", sub, 1);
        let reslabel = if d.res_idx == 0 { format!("{} (Recommended)", RESOLUTIONS[d.res_idx].0) }
                       else { RESOLUTIONS[d.res_idx].0.to_string() };
        dropdown(cv, dx, cy, 180, &reslabel, txt, card, line);
        d.hits.push(Hit { x: dx, y: cy, w: 180, h: 32, act: Act::Res });
        cy += 50;
        cv.text(px + 16, cy, "Display orientation", txt, 1);
        let orient = if d.orient == 0 { "Landscape" } else { "Portrait" };
        dropdown(cv, dx, cy, 180, orient, txt, card, line);
        d.hits.push(Hit { x: dx, y: cy, w: 180, h: 32, act: Act::Orient });
        cy += 50;
        cv.text(px + 16, cy, "Multiple displays", txt, 1);
        dropdown(cv, dx, cy, 180, "Extend these displays", txt, card, line);
        cy += 56;
    } else if page == 3 {
        cv.text(px, cy, "Personalization", txt, 3); cy += 44;
        cv.text(px, cy, "Select a theme to apply", txt, 1); cy += 26;
        // theme cards
        for k in 0..2 {
            let cxp = px + k * 180;
            let active = (k == 1) == d.dark;
            cv.round(cxp, cy, 160, 110, 8, if k == 0 { rgb(243, 243, 243) } else { rgb(32, 32, 32) });
            cv.round(cxp + 10, cy + 10, 140, 70, 4, if k == 0 { rgb(255, 255, 255) } else { rgb(45, 45, 45) });
            cv.outline(cxp, cy, 160, 110, 8, if active { d.accent } else { line });
            if active { cv.outline(cxp + 1, cy + 1, 158, 108, 8, d.accent); }
            cv.text(cxp + 10, cy + 88, if k == 0 { "Light" } else { "Dark" }, txt, 1);
            if !active { d.hits.push(Hit { x: cxp, y: cy, w: 160, h: 110, act: Act::Theme }); }
        }
        cy += 130;
        cv.text(px, cy, "Accent color", txt, 1); cy += 24;
        let accents = [rgb(0, 95, 184), rgb(0, 153, 188), rgb(126, 115, 184), rgb(231, 72, 86),
                       rgb(0, 178, 148), rgb(247, 99, 12), rgb(154, 0, 137), rgb(96, 149, 61)];
        for (i, &ac) in accents.iter().enumerate() {
            let cxp = px + (i as i32 % 8) * 40;
            let cyp = cy + (i as i32 / 8) * 40;
            cv.round(cxp, cyp, 32, 32, 4, ac);
            if d.accent == ac { cv.outline(cxp - 2, cyp - 2, 36, 36, 6, txt); }
            d.hits.push(Hit { x: cxp, y: cyp, w: 32, h: 32, act: Act::Accent(ac) });
        }
        cy += 90;
    } else {
        cv.text(px, cy, title, txt, 3); cy += 48;
        cv.text(px, cy, &format!("Manage {} settings for your device.", title.to_lowercase()), sub, 1);
        cy += 34;
        for k in 0..3 {
            cy = settings_card(cv, px, cy, pw, &format!("{} option {}", title, k + 1), card, line, txt);
            cv.text(px + 16, cy, "Configure this feature", sub, 1);
            let nx = px + pw - 60;
            toggle(cv, nx, cy, k == 0, d.accent);
            cy += 40;
        }
    }
    cv.reset_clip();
    cv.set_clip(x, y, x + ww, y + hh);
    // scrollbar hint
    let _ = pw;
}

fn settings_card(cv: &mut Canvas, x: i32, y: i32, w: i32, title: &str, card: u32, line: u32, txt: u32) -> i32 {
    // draws a card header and returns the y for its first row; card body is
    // implied by the rows the caller draws (we draw a generous background).
    cv.round(x, y, w, 200, 8, card);
    cv.outline(x, y, w, 200, 8, line);
    cv.text(x + 16, y + 14, title, txt, 1);
    y + 40
}

// ---------------------------------------------------------------------------
// About / Notepad / placeholder
// ---------------------------------------------------------------------------

fn draw_about(d: &mut Desktop, cv: &mut Canvas, w: &Win, x: i32, y: i32, ww: i32, hh: i32) {
    let _ = w;
    let txt = d.win_text(); let sub = d.win_sub(); let card = d.win_card(); let line = d.win_line();
    cv.fill(x, y, ww, hh, d.win_content());
    let px = x + 28; let mut cy = y + 24;
    cv.text(px, cy, "About", txt, 3); cy += 44;
    cv.round(px, cy, ww - 56, 96, 8, card);
    cv.outline(px, cy, ww - 56, 96, 8, line);
    icon_start(cv, px + 36, cy + 40, 40);
    cv.text(px + 70, cy + 20, "SIMORGH-PC", txt, 2);
    cv.text(px + 70, cy + 46, "Windows 11 Pro  ·  Simorgh Runtime", sub, 1);
    cv.text(px + 70, cy + 64, "Version 24H2  (OS Build 26100.simorgh)", sub, 1);
    cy += 116;
    cv.round(px, cy, ww - 56, 180, 8, card);
    cv.outline(px, cy, ww - 56, 180, 8, line);
    cv.text(px + 16, cy + 14, "Device specifications", txt, 1);
    let rows = [
        ("Processor", "Simorgh Virtual CPU  @ 3.20 GHz"),
        ("Installed RAM", "16.0 GB"),
        ("System type", "64-bit operating system, x64-based processor"),
        ("Graphics", "Simorgh Software Renderer (DXBC / SPIR-V)"),
        ("Pen and touch", "No pen or touch input is available"),
    ];
    let mut ry = cy + 40;
    for (k, v) in rows {
        cv.text(px + 16, ry, k, sub, 1);
        cv.text(px + 160, ry, v, txt, 1);
        ry += 26;
    }
}

fn draw_notepad(d: &mut Desktop, cv: &mut Canvas, w: &Win, x: i32, y: i32, ww: i32, hh: i32) {
    let txt = d.win_text(); let sub = d.win_sub(); let line = d.win_line();
    cv.fill(x, y, ww, hh, d.win_card());
    // menu bar
    cv.fill(x, y, ww, 24, d.win_content());
    cv.fill(x, y + 23, ww, 1, line);
    let mut mx = x + 12;
    for m in ["File", "Edit", "View"] {
        cv.text(mx, y + 8, m, txt, 1);
        mx += Canvas::text_w(m, 1) + 18;
    }
    // text area
    let tx = x + 10; let mut ty = y + 34;
    cv.set_clip(x + 4, y + 28, x + ww - 4, y + hh - 20);
    for line_s in w.text.split("\r\n") {
        cv.text(tx, ty, line_s, txt, 1);
        ty += 14;
        if ty > y + hh { break; }
    }
    // caret
    if d.top_win() == Some(w.id) && (d.frames / 15) % 2 == 0 {
        let last = w.text.split("\r\n").last().unwrap_or("");
        let cxp = tx + Canvas::text_w(last, 1);
        let cyp = y + 34 + (w.text.split("\r\n").count() as i32 - 1) * 14;
        cv.fill(cxp, cyp, 1, 11, txt);
    }
    cv.reset_clip();
    cv.set_clip(x, y, x + ww, y + hh);
    // status bar
    cv.fill(x, y + hh - 20, ww, 20, d.win_content());
    cv.fill(x, y + hh - 20, ww, 1, line);
    let ln = w.text.split("\r\n").count();
    cv.text(x + 12, y + hh - 14, &format!("Ln {}, Col 1", ln), sub, 1);
    cv.text(x + ww - 120, y + hh - 14, "UTF-8  ·  Windows", sub, 1);
}

fn draw_placeholder(d: &mut Desktop, cv: &mut Canvas, w: &Win, x: i32, y: i32, ww: i32, hh: i32) {
    let txt = d.win_text(); let sub = d.win_sub();
    cv.fill(x, y, ww, hh, d.win_content());
    icon_app(cv, w.app, x + ww / 2 - 24, y + hh / 2 - 60, 48);
    let t = w.app.label();
    cv.text(x + (ww - Canvas::text_w(t, 2)) / 2, y + hh / 2 + 4, t, txt, 2);
    cv.text(x + (ww - Canvas::text_w("Coming soon in Simorgh", 1)) / 2, y + hh / 2 + 30,
            "Coming soon in Simorgh", sub, 1);
}

// ---------------------------------------------------------------------------
// cursor + render
// ---------------------------------------------------------------------------

fn draw_cursor(cv: &mut Canvas, x: i32, y: i32) {
    // classic arrow: white fill, black outline
    let pts = [(0, 0), (0, 16), (4, 12), (7, 18), (9, 17), (6, 11), (11, 11)];
    // fill triangle body via scanline-ish: draw black outline then white interior
    for k in 0..pts.len() {
        let a = pts[k]; let b = pts[(k + 1) % pts.len()];
        cv.line(x + a.0, y + a.1, x + b.0, y + b.1, rgb(0, 0, 0));
    }
    for dy in 1..15 {
        let span = (dy * 11) / 16;
        for dx in 1..span { cv.blend(x + dx, y + dy, rgb(255, 255, 255)); }
    }
}

pub fn render(d: &mut Desktop) -> Canvas {
    let mut cv = Canvas::new(d.w, d.h);
    d.hits.clear();
    if d.wp_w == d.w && d.wp_h == d.h && d.wp.len() == cv.buf.len() {
        cv.buf.copy_from_slice(&d.wp);
    } else {
        draw_wallpaper(&mut cv, d.w, d.h);
        d.wp = cv.buf.clone(); d.wp_w = d.w; d.wp_h = d.h;
    }
    // desktop icons (top-left)
    let icons = [("This PC", App::Explorer), ("Recycle Bin", App::About)];
    for (i, (label, app)) in icons.iter().enumerate() {
        let ix = 20; let iy = 20 + i as i32 * 84;
        let hov = d.mx >= ix && d.mx < ix + 72 && d.my >= iy && d.my < iy + 76;
        if hov { cv.round(ix, iy, 72, 76, 4, rgba(255, 255, 255, 30)); }
        if *label == "Recycle Bin" {
            cv.round(ix + 24, iy + 8, 24, 28, 3, rgba(200, 220, 235, 200));
            cv.outline(ix + 24, iy + 8, 24, 28, 3, rgb(150, 170, 190));
            cv.fill(ix + 22, iy + 6, 28, 4, rgb(170, 190, 210));
        } else { icon_app(&mut cv, *app, ix + 20, iy + 6, 32); }
        let lw = Canvas::text_w(label, 1);
        cv.text(ix + (72 - lw) / 2, iy + 48, label, rgb(255, 255, 255), 1);
        cv.text(ix + (72 - lw) / 2 + 1, iy + 49, label, rgba(0, 0, 0, 90), 1);
        cv.text(ix + (72 - lw) / 2, iy + 48, label, rgb(255, 255, 255), 1);
        d.hits.push(Hit { x: ix, y: iy, w: 72, h: 76, act: Act::Open(*app) });
    }
    // windows back-to-front
    let wins: Vec<Win> = d.wins.iter().filter(|w| !w.min).cloned().collect();
    for w in &wins { draw_window(d, &mut cv, w); }
    draw_taskbar(d, &mut cv);
    draw_start(d, &mut cv);
    draw_cursor(&mut cv, d.mx, d.my);
    cv
}

/// Render and apply brightness/night-light, returning RGBA8 bytes.
pub fn screenshot(d: &mut Desktop) -> Vec<u8> {
    let cv = render(d);
    cv.to_rgba(d.brightness, d.night)
}

// ---------------------------------------------------------------------------
// input
// ---------------------------------------------------------------------------

fn vk_char(k: usize, shift: bool) -> Option<char> {
    let c = match k {
        0x20 => ' ', 0x0D => '\r', 0x08 => '\u{8}',
        0x30..=0x39 => (b'0' + (k - 0x30) as u8) as char,
        0x41..=0x5A => (if shift { b'A' } else { b'a' } + (k - 0x41) as u8) as char,
        0xBC => ',', 0xBE => '.', 0xBD => '-', 0xBA => ';', 0xBF => '/',
        0xC0 => '`', 0xDB => '[', 0xDD => ']', 0xDC => '\\', 0xDE => '\'',
        _ => return None,
    };
    Some(c)
}

fn execute(d: &mut Desktop, act: Act) {
    match act {
        Act::None => { if d.start_open { d.start_open = false; } }
        Act::Start => { d.start_open = !d.start_open; }
        Act::Search => { d.start_open = true; }
        Act::Power => { d.start_open = false; }
        Act::Open(app) | Act::StartApp(app) => { d.open(app); }
        Act::Taskbar(app) => {
            let top = d.top_win();
            let focused_app = top.and_then(|id| d.wins.iter().find(|w| w.id == id)).map(|w| w.app);
            if focused_app == Some(app) {
                if let Some(w) = d.wins.iter_mut().find(|w| w.app == app) { w.min = true; }
            } else { d.open(app); }
        }
        Act::Close(id) => { d.wins.retain(|w| w.id != id); }
        Act::Min(id) => { if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) { w.min = true; } }
        Act::Max(id) => { if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) { w.max = !w.max; } }
        Act::Drag(id) => {
            let r = d.wins.iter().find(|w| w.id == id).map(|w| d.win_rect(w));
            if let Some((x, y, _, _)) = r { d.drag = Some((id, d.mx - x, d.my - y)); }
        }
        Act::Nav(id, path) => {
            if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) { w.path = path; w.sel = 0; w.scroll = 0; }
        }
        Act::Back(id) | Act::Up(id) => {
            if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) {
                if w.path.len() > 1 { w.path.pop(); w.sel = 0; w.scroll = 0; }
            }
        }
        Act::Row(id, idx) => {
            let dbl = d.last_row == idx as i32 && d.ticks.wrapping_sub(d.last_click) < 15;
            d.last_row = idx as i32; d.last_click = d.ticks;
            if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) {
                let entries = list_dir(&w.path);
                if idx < entries.len() {
                    if dbl && entries[idx].folder {
                        let name = entries[idx].name.clone();
                        w.path.push(name); w.sel = 0; w.scroll = 0;
                    } else { w.sel = idx; }
                }
            }
        }
        Act::Page(id, p) => { if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) { w.page = p; w.scroll = 0; } }
        Act::Night => { d.night = !d.night; }
        Act::Theme => { d.dark = !d.dark; }
        Act::Scale => { d.scale = match d.scale { 100 => 125, 125 => 150, _ => 100 }; }
        Act::Res => { d.res_idx = (d.res_idx + 1) % RESOLUTIONS.len(); }
        Act::Orient => { d.orient = (d.orient + 1) % 2; }
        Act::Bright(x0, x1) => {
            d.bright_drag = Some((x0, x1));
            let t = (d.mx - x0) as f32 / (x1 - x0).max(1) as f32;
            d.brightness = (t * 100.0).round().max(0.0).min(100.0) as i32;
        }
        Act::Accent(c) => { d.accent = c; }
    }
}

/// Advance the shell by one input snapshot. `wheel_cum` is the display's
/// accumulated wheel counter; `vk` is the 256-entry async key-state array.
pub fn step(d: &mut Desktop, mx: i32, my: i32, mb: u32, wheel_cum: i32, vk: &[u8; 256]) {
    d.ticks += 1;
    d.mx = mx.max(0).min(d.w - 1);
    d.my = my.max(0).min(d.h - 1);
    d.mb = mb;
    let left_down = (mb & 1) != 0 && (d.prev_mb & 1) == 0;
    let left_up = (mb & 1) == 0 && (d.prev_mb & 1) != 0;
    let dw = wheel_cum - d.wheel; d.wheel = wheel_cum;

    if let Some((id, dx, dy)) = d.drag {
        if mb & 1 != 0 {
            if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) {
                if !w.max {
                    w.x = (d.mx - dx).max(-w.w + 80).min(d.w - 80);
                    w.y = (d.my - dy).max(0).min(d.h - TASKBAR_H - 20);
                }
            }
        } else { d.drag = None; }
    }
    if let Some((x0, x1)) = d.bright_drag {
        if mb & 1 != 0 {
            let t = (d.mx - x0) as f32 / (x1 - x0).max(1) as f32;
            d.brightness = (t * 100.0).round().max(0.0).min(100.0) as i32;
        } else { d.bright_drag = None; }
    }

    if left_down {
        let mut focus_id = 0;
        for w in d.wins.iter().rev() {
            if w.min { continue; }
            let (x, y, ww, hh) = d.win_rect(w);
            if d.mx >= x && d.mx < x + ww && d.my >= y && d.my < y + hh { focus_id = w.id; break; }
        }
        if focus_id != 0 { d.bring_front(focus_id); }
        let act = d.hits.iter().rev()
            .find(|h| d.mx >= h.x && d.mx < h.x + h.w && d.my >= h.y && d.my < h.y + h.h)
            .map(|h| h.act.clone()).unwrap_or(Act::None);
        execute(d, act);
    }
    if left_up { d.drag = None; d.bright_drag = None; }

    if dw != 0 {
        if let Some(id) = d.top_win() {
            if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) {
                let delta = if dw > 0 { -60 } else { 60 };
                w.scroll = (w.scroll + delta).max(0).min(900);
            }
        }
    }

    if vk[0x1B] & 0x80 != 0 && d.prev_vk[0x1B] & 0x80 == 0 { d.start_open = false; }
    if vk[0x5B] & 0x80 != 0 && d.prev_vk[0x5B] & 0x80 == 0 { d.start_open = !d.start_open; }
    if let Some(id) = d.top_win() {
        let is_np = d.wins.iter().find(|w| w.id == id).map(|w| w.app == App::Notepad).unwrap_or(false);
        if is_np {
            for k in 0..256usize {
                if vk[k] & 0x80 != 0 && d.prev_vk[k] & 0x80 == 0 {
                    if let Some(c) = vk_char(k, vk[0x10] & 0x80 != 0) {
                        if let Some(w) = d.wins.iter_mut().find(|w| w.id == id) {
                            if c == '\u{8}' { w.text.pop(); }
                            else if c == '\r' { w.text.push_str("\r\n"); }
                            else { w.text.push(c); }
                        }
                    }
                }
            }
        }
    }
    d.prev_vk = *vk;
    d.prev_mb = mb;
}

// ---------------------------------------------------------------------------
// live loop
// ---------------------------------------------------------------------------

/// Run the desktop forever against a live display: read browser input, update,
/// render and present. Re-renders on input or a 500 ms clock tick, throttled to
/// ~33 fps, and presents every tick so the display reports a real frame rate.
pub fn run(display: Shared, w: i32, h: i32) {
    use std::time::{SystemTime, UNIX_EPOCH, Instant, Duration};
    { let mut s = display.lock().unwrap(); s.init(w as u32, h as u32); }
    let mut d = Desktop::new(w, h);
    d.open(App::Explorer);
    let mut last_seq = u64::MAX;
    let mut last_render = Instant::now();
    let mut last_rgba: Vec<u8> = Vec::new();
    loop {
        let (mx, my, mb, wheel, seq, vk) = {
            let s = display.lock().unwrap();
            (s.mouse_x, s.mouse_y, s.mouse_buttons, s.wheel, s.input_seq, s.vk)
        };
        d.time_secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|x| x.as_secs()).unwrap_or(0);
        // Always advance the model so fast clicks/drags are never missed, even
        // when a software render takes longer than one input interval.
        step(&mut d, mx, my, mb, wheel, &vk);
        let changed = seq != last_seq;
        let clock = last_render.elapsed().as_millis() > 500;
        let need = d.frames == 0 || ((changed || clock) && last_render.elapsed().as_millis() >= 30);
        if need {
            last_rgba = screenshot(&mut d);
            d.frames += 1;
            last_seq = seq;
            last_render = Instant::now();
        }
        { let mut s = display.lock().unwrap(); s.present(&last_rgba); }
        std::thread::sleep(Duration::from_millis(33));
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn click(d: &mut Desktop, x: i32, y: i32) {
        let wh = d.wheel; let vk = d.prev_vk;
        step(d, x, y, 0, wh, &vk);
        step(d, x, y, 1, wh, &vk);
        step(d, x, y, 0, wh, &vk);
    }
    fn find<F: Fn(&Act) -> bool>(d: &Desktop, f: F) -> Option<(i32, i32)> {
        d.hits.iter().rev().find(|h| f(&h.act)).map(|h| (h.x + h.w / 2, h.y + h.h / 2))
    }

    #[test]
    fn canvas_round_and_text() {
        let mut cv = Canvas::new(80, 40);
        cv.round(10, 10, 60, 20, 6, rgb(255, 0, 0));
        // center is solid red
        assert_eq!(cv.buf[20 * 80 + 40] & 0x00FF_FFFF, 0x00FF_0000);
        // a far corner is untouched (black)
        assert_eq!(cv.buf[0] & 0x00FF_FFFF, 0);
        cv.text(2, 2, "A", rgb(255, 255, 255), 1);
        let white = cv.buf.iter().filter(|&&p| (p & 0xFFFFFF) == 0xFFFFFF).count();
        assert!(white >= 8, "glyph drew too few pixels: {white}");
    }

    #[test]
    fn wallpaper_and_taskbar_render() {
        let mut d = Desktop::new(960, 600);
        let cv = render(&mut d);
        // wallpaper has variety
        let mut colors = std::collections::BTreeSet::new();
        for &p in cv.buf.iter().step_by(97) { colors.insert(p & 0xFFFFFF); }
        assert!(colors.len() > 40, "wallpaper too flat: {}", colors.len());
        // taskbar bottom row is dark acrylic
        let by = (599 * 960 + 480) as usize;
        let p = cv.buf[by];
        assert!(((p >> 16) & 255) < 70, "taskbar not dark");
        // start button hit exists
        assert!(find(&d, |a| *a == Act::Start).is_some());
    }

    #[test]
    fn open_explorer_navigate_and_select() {
        let mut d = Desktop::new(960, 600);
        d.open(App::Explorer);
        render(&mut d);
        // navigate to Pictures via the nav pane
        let p = find(&d, |a| matches!(a, Act::Nav(_, path) if path.last().map(|s| s.as_str()) == Some("Pictures")))
            .expect("Pictures nav hit");
        click(&mut d, p.0, p.1);
        render(&mut d);
        assert_eq!(d.wins[0].path.last().unwrap(), "Pictures");
        // click first row to select
        let r = find(&d, |a| matches!(a, Act::Row(_, 0))).expect("row 0");
        click(&mut d, r.0, r.1);
        assert_eq!(d.wins[0].sel, 0);
        // double-click the first folder (Screenshots) navigates into it
        click(&mut d, r.0, r.1);
        render(&mut d);
        assert_eq!(d.wins[0].path.last().unwrap(), "Screenshots");
    }

    #[test]
    fn settings_brightness_night_theme_are_real() {
        let mut d = Desktop::new(960, 600);
        d.open(App::Settings);
        render(&mut d);
        // drag brightness to ~25%
        let bh = d.hits.iter().rev().find(|h| matches!(h.act, Act::Bright(_, _))).cloned().expect("brightness");
        let (x0, x1) = match bh.act { Act::Bright(a, b) => (a, b), _ => (0, 0) };
        let target = x0 + (x1 - x0) / 4;
        let wh = d.wheel; let vk = d.prev_vk;
        step(&mut d, target, bh.y + bh.h / 2, 1, wh, &vk);
        assert!(d.brightness >= 20 && d.brightness <= 30, "brightness {}", d.brightness);
        step(&mut d, target, bh.y + bh.h / 2, 0, wh, &vk);
        // the rendered screen is actually dimmer than full brightness
        let dim = screenshot(&mut d);
        d.brightness = 100;
        let full = screenshot(&mut d);
        let sum = |v: &[u8]| -> u64 { v.iter().step_by(4).map(|&x| x as u64).sum() };
        assert!(sum(&dim) < sum(&full), "brightness must visibly dim the screen");
        // night light toggle
        render(&mut d);
        let n = find(&d, |a| *a == Act::Night).expect("night hit");
        click(&mut d, n.0, n.1);
        assert!(d.night);
        // theme via Personalization
        render(&mut d);
        let pg = find(&d, |a| matches!(a, Act::Page(_, 3))).expect("personalization page");
        click(&mut d, pg.0, pg.1);
        render(&mut d);
        let th = find(&d, |a| *a == Act::Theme).expect("theme card");
        click(&mut d, th.0, th.1);
        assert!(d.dark);
    }

    #[test]
    fn window_controls_and_drag() {
        let mut d = Desktop::new(960, 600);
        d.open(App::About);
        render(&mut d);
        let id = d.wins[0].id;
        // drag the title bar
        let dr = find(&d, |a| *a == Act::Drag(id)).expect("drag region");
        let ox = d.wins[0].x; let oy = d.wins[0].y;
        let wh = d.wheel; let vk = d.prev_vk;
        step(&mut d, dr.0, dr.1, 1, wh, &vk);
        step(&mut d, dr.0 + 60, dr.1 + 40, 1, wh, &vk);
        step(&mut d, dr.0 + 60, dr.1 + 40, 0, wh, &vk);
        assert_eq!(d.wins[0].x, ox + 60);
        assert_eq!(d.wins[0].y, oy + 40);
        // maximize then close
        render(&mut d);
        let mx = find(&d, |a| *a == Act::Max(id)).expect("max");
        click(&mut d, mx.0, mx.1);
        assert!(d.wins[0].max);
        render(&mut d);
        let cl = find(&d, |a| *a == Act::Close(id)).expect("close");
        click(&mut d, cl.0, cl.1);
        assert!(d.wins.is_empty());
    }

    #[test]
    fn start_menu_opens_app() {
        let mut d = Desktop::new(960, 600);
        render(&mut d);
        let s = find(&d, |a| *a == Act::Start).expect("start");
        click(&mut d, s.0, s.1);
        assert!(d.start_open);
        render(&mut d);
        let app = find(&d, |a| *a == Act::StartApp(App::Settings)).expect("settings in start");
        click(&mut d, app.0, app.1);
        assert!(!d.start_open);
        assert!(d.wins.iter().any(|w| w.app == App::Settings));
    }

    #[test]
    fn fs_listing_and_size_format() {
        let docs = list_dir(&["This PC".to_string(), "Documents".to_string()]);
        assert!(docs.iter().any(|e| e.name == "Resume.docx" && !e.folder));
        assert!(docs.iter().any(|e| e.name == "Projects" && e.folder));
        assert_eq!(fmt_size(0), "");
        assert_eq!(fmt_size(2048), "2 KB");
        assert!(fmt_size(5_200_000).ends_with("MB"));
        assert!(fmt_size(2_900_000_000).ends_with("GB"));
    }

    #[test]
    fn clock_and_date_format() {
        // 2026-11-30 00:00 UTC = 20787 days since epoch
        let secs = 20787u64 * 86400 + 13 * 3600 + 45 * 60;
        let (t, date) = clock_strings(secs);
        assert_eq!(t, "1:45 PM");
        assert!(date.starts_with("11/30/"), "date {date}");
    }
}
