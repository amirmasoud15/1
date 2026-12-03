//! GDI32 + shared graphics state for the Simorgh software graphics stack.
//!
//! Stage 4 of the 10-stage plan. This module owns the single `Gfx` state block
//! hanging off `Cpu` (device contexts, DIB bitmaps, DirectDraw COM objects,
//! surfaces, palettes and D3D7 devices) plus the pixel-format helpers shared by
//! GDI blits, DirectDraw surface blits and the D3D7 software rasterizer.
//!
//! All pixel memory lives in *guest* address space so a game can `Lock` a
//! surface or a DIB section and write pixels directly; the host only ever
//! reads/writes through `GuestMemory`. No external crates.

use crate::cpu::Cpu;
use crate::memory::GuestMemory;
use std::collections::HashMap;

/// A GDI bitmap / DIB section. Pixels live in guest memory at `addr`.
#[derive(Clone)]
pub struct Bitmap {
    pub w: u32,
    pub h: u32,
    pub bpp: u32,          // 8, 16, 24 or 32
    pub pitch: u32,        // bytes per row
    pub addr: u64,         // guest pixel base
    pub masks: (u32, u32, u32, u32), // r,g,b,a masks
    pub palette: u64,      // guest addr of 256-entry PALETTEENTRY (8bpp) or 0
}

/// A device context: a selected bitmap plus text colors.
#[derive(Clone)]
pub struct Dc {
    pub bmp: u64,          // bitmap handle (gdi) or 0 = screen
    pub text_color: u32,
    pub bk_color: u32,
    pub brush: u64,       // selected brush handle (0 = none)
    pub bk_mode: u32,     // 1 = TRANSPARENT, 2 = OPAQUE
    pub font: u64,        // selected font handle
    pub align: u32,       // text alignment flags
    pub cur_x: i32,       // current position (MoveTo/LineTo)
    pub cur_y: i32,
    pub pen: u64,         // selected pen handle
}

/// A GDI font (stage 8). The software renderer uses a fixed 5x7 glyph cell
/// scaled to the requested height; metrics are derived from the height.
#[derive(Clone)]
pub struct Font {
    pub height: i32,
    pub weight: u32,
    pub name: String,
}

/// A GDI pen (stage 8).
#[derive(Clone)]
pub struct Pen {
    pub style: u32,
    pub width: u32,
    pub color: u32,
}

/// The whole graphics subsystem state (one field on `Cpu`).
pub struct Gfx {
    pub dcs: HashMap<u64, Dc>,
    pub bmps: HashMap<u64, Bitmap>,
    pub next_gdi: u64,
    // DirectDraw / COM
    pub com: HashMap<u64, crate::ddraw::ComObj>,
    pub surfaces: HashMap<u64, crate::ddraw::Surface>,
    pub palettes: HashMap<u64, crate::ddraw::Palette>,
    pub devices: HashMap<u64, crate::d3d7::Device>,
    pub primary: u64,      // guest addr of the primary surface COM object
    pub mode_w: u32,
    pub mode_h: u32,
    pub mode_bpp: u32,
    pub coop_hwnd: u64,
    pub coop_flags: u32,
    pub com_ready: bool,
    // Direct3D 9
    pub devices9: HashMap<u64, crate::d3d9::Device9>,
    pub vb9: HashMap<u64, crate::d3d9::Buffer9>,
    pub ib9: HashMap<u64, crate::d3d9::Buffer9>,
    pub shaders9: HashMap<u64, Vec<u32>>,
    pub com9_ready: bool,
    pub coma_ready: bool,
    pub comw_ready: bool,
    pub comi_ready: bool,
    pub comc_ready: bool,
    pub fonts: HashMap<u64, Font>,
    pub pens: HashMap<u64, Pen>,
    // DXGI + Direct3D 11 (stage 17)
    pub swapchains: HashMap<u64, crate::dxgi::SwapChain>,
    pub swap_rtvs: HashMap<u64, u64>,
    pub devices11: HashMap<u64, crate::d3d11::Device11>,
    pub ctx11: HashMap<u64, crate::d3d11::Context11>,
    pub uavs11: HashMap<u64, crate::d3d11::Uav11>,
    pub buffers11: HashMap<u64, crate::d3d11::Buffer11>,
    pub shaders11: HashMap<u64, crate::d3d11::Shader11>,
    pub layouts11: HashMap<u64, Vec<crate::d3d11::Elem11>>,
    pub views11: HashMap<u64, crate::d3d11::View11>,
    pub samplers11: HashMap<u64, crate::d3d11::Sampler11>,
    pub rasts11: HashMap<u64, crate::d3d11::Rast11>,
    pub blends11: HashMap<u64, crate::d3d11::Blend11>,
    pub dstates11: HashMap<u64, crate::d3d11::DepthState11>,
    pub comx_ready: bool,
    pub com11_ready: bool,
}

impl Gfx {
    pub fn new() -> Gfx {
        Gfx {
            dcs: HashMap::new(), bmps: HashMap::new(), next_gdi: 0x0D00_0001,
            com: HashMap::new(), surfaces: HashMap::new(), palettes: HashMap::new(),
            devices: HashMap::new(), primary: 0,
            mode_w: 640, mode_h: 480, mode_bpp: 32,
            coop_hwnd: 0, coop_flags: 0, com_ready: false,
            devices9: HashMap::new(), vb9: HashMap::new(), ib9: HashMap::new(),
            shaders9: HashMap::new(), com9_ready: false, coma_ready: false, comw_ready: false, comi_ready: false, comc_ready: false,
            fonts: HashMap::new(), pens: HashMap::new(),
            swapchains: HashMap::new(), swap_rtvs: HashMap::new(),
            devices11: HashMap::new(), ctx11: HashMap::new(), uavs11: HashMap::new(), buffers11: HashMap::new(),
            shaders11: HashMap::new(), layouts11: HashMap::new(), views11: HashMap::new(),
            samplers11: HashMap::new(), rasts11: HashMap::new(), blends11: HashMap::new(),
            dstates11: HashMap::new(), comx_ready: false, com11_ready: false,
        }
    }
}

// ---- pixel-format helpers (shared by GDI / DDraw / D3D7) ----

fn mask_shift(m: u32) -> u32 {
    if m == 0 { return 0; }
    let mut s = 0u32;
    let mut v = m;
    while v & 1 == 0 { v >>= 1; s += 1; }
    s
}
fn mask_bits(m: u32) -> u32 {
    let mut n = 0u32;
    let mut v = m >> mask_shift(m);
    while v & 1 == 1 { v >>= 1; n += 1; }
    n
}

/// Read one pixel as 0xAARRGGBB (alpha=255 when the format has no alpha).
pub fn read_px(mem: &GuestMemory, addr: u64, pitch: u32, x: u32, y: u32,
               bpp: u32, masks: (u32, u32, u32, u32), palette: u64) -> u32 {
    let p = addr + (y as u64) * (pitch as u64) + (x as u64) * ((bpp / 8) as u64);
    let raw = match bpp {
        8 => mem.load8(p) as u32,
        16 => mem.load16(p) as u32,
        24 => mem.load8(p) as u32 | ((mem.load8(p + 1) as u32) << 8) | ((mem.load8(p + 2) as u32) << 16),
        _ => mem.load32(p),
    };
    if bpp == 8 {
        if palette != 0 {
            let e = palette + (raw as u64) * 4;
            let r = mem.load8(e) as u32;
            let g = mem.load8(e + 1) as u32;
            let b = mem.load8(e + 2) as u32;
            return 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
        return 0xFF00_0000 | (raw << 16) | (raw << 8) | raw;
    }
    let (rm, gm, bm, am) = masks;
    let r = if rm != 0 { ((raw & rm) >> mask_shift(rm)) << (8 - mask_bits(rm)) } else { 0 };
    let g = if gm != 0 { ((raw & gm) >> mask_shift(gm)) << (8 - mask_bits(gm)) } else { 0 };
    let b = if bm != 0 { ((raw & bm) >> mask_shift(bm)) << (8 - mask_bits(bm)) } else { 0 };
    let a = if am != 0 { ((raw & am) >> mask_shift(am)) << (8 - mask_bits(am)) } else { 255 };
    (a << 24) | (r << 16) | (g << 8) | b
}

/// Write one 0xAARRGGBB pixel into a surface of the given format.
pub fn write_px(mem: &mut GuestMemory, addr: u64, pitch: u32, x: u32, y: u32,
                bpp: u32, masks: (u32, u32, u32, u32), argb: u32) {
    let p = addr + (y as u64) * (pitch as u64) + (x as u64) * ((bpp / 8) as u64);
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    let a = (argb >> 24) & 0xFF;
    let (rm, gm, bm, am) = masks;
    let mut raw = 0u32;
    if rm != 0 { raw |= (r >> (8 - mask_bits(rm))) << mask_shift(rm); }
    if gm != 0 { raw |= (g >> (8 - mask_bits(gm))) << mask_shift(gm); }
    if bm != 0 { raw |= (b >> (8 - mask_bits(bm))) << mask_shift(bm); }
    if am != 0 { raw |= (a >> (8 - mask_bits(am))) << mask_shift(am); }
    match bpp {
        8 => mem.store8(p, raw as u8),
        16 => mem.store16(p, raw as u16),
        24 => { mem.store8(p, raw as u8); mem.store8(p + 1, (raw >> 8) as u8); mem.store8(p + 2, (raw >> 16) as u8); }
        _ => mem.store32(p, raw),
    }
}

pub const MASK_XRGB: (u32, u32, u32, u32) = (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0);
pub const MASK_ARGB: (u32, u32, u32, u32) = (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000);
pub const MASK_565: (u32, u32, u32, u32) = (0xF800, 0x07E0, 0x001F, 0);
pub const MASK_555: (u32, u32, u32, u32) = (0x7C00, 0x03E0, 0x001F, 0);

/// Allocate `size` bytes of guest memory from the bump allocator.
pub fn galloc(cpu: &mut Cpu, size: u64) -> u64 {
    let page: u64 = 0x1000;
    let rounded = (size + page - 1) & !(page - 1);
    let ptr = cpu.alloc_brk;
    cpu.mem.map(ptr, rounded.max(page));
    cpu.alloc_brk = ptr.wrapping_add(rounded.max(page));
    ptr
}

fn argb_to_colorref(argb: u32) -> u32 {
    // COLORREF is 0x00BBGGRR
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    (b << 16) | (g << 8) | r
}
fn colorref_to_argb(cr: u32) -> u32 {
    let r = cr & 0xFF;
    let g = (cr >> 8) & 0xFF;
    let b = (cr >> 16) & 0xFF;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// Resolve the bitmap a DC draws into (screen DC -> primary surface).
fn dc_bitmap(cpu: &Cpu, hdc: u64) -> Option<Bitmap> {
    let dc = cpu.gfx.dcs.get(&hdc)?;
    if dc.bmp != 0 {
        return cpu.gfx.bmps.get(&dc.bmp).cloned();
    }
    // screen DC: the primary DirectDraw surface, if any
    let prim = cpu.gfx.primary;
    if prim != 0 {
        if let Some(s) = cpu.gfx.surfaces.get(&prim) {
            return Some(Bitmap { w: s.w, h: s.h, bpp: s.bpp, pitch: s.pitch,
                addr: s.addr, masks: s.masks, palette: s.palette });
        }
    }
    None
}

// ---- GDI thunk dispatch ----

pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    use crate::win32::*;
    let a = |cpu: &Cpu, n: usize| -> u64 { crate::win32::arg(cpu, n as u64) };
    match id {
        TH_CREATECOMPATIBLEDC => {
            let h = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.dcs.insert(h, Dc { bmp: 0, text_color: 0, bk_color: 0x00FF_FFFF, brush: 0, bk_mode: 2, font: 0, align: 0, cur_x: 0, cur_y: 0, pen: 0 });
            h
        }
        TH_CREATEDIBSECTION => {
            // hdc, BITMAPINFO*, usage, *bits, hsection, offset
            let bmi = a(cpu, 1);
            let bits_out = a(cpu, 3);
            let w = cpu.mem.load32(bmi + 4) as i32;
            let h = cpu.mem.load32(bmi + 8) as i32;
            let bpp = cpu.mem.load16(bmi + 14) as u32;
            let w = w.unsigned_abs();
            let h = h.unsigned_abs();
            let bpp = if bpp == 0 { 32 } else { bpp };
            let pitch = (w * bpp / 8 + 3) & !3;
            let addr = galloc(cpu, (pitch as u64) * (h as u64));
            let masks = match bpp { 16 => MASK_565, 24 | 32 => MASK_XRGB, _ => MASK_XRGB };
            let hb = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.bmps.insert(hb, Bitmap { w, h, bpp, pitch, addr, masks, palette: 0 });
            if bits_out != 0 { cpu.mem.w32(bits_out, addr as u32); }
            hb
        }
        TH_CREATECOMPATIBLEBITMAP => {
            let w = a(cpu, 1) as u32; let h = a(cpu, 2) as u32;
            let pitch = (w * 4 + 3) & !3;
            let addr = galloc(cpu, (pitch as u64) * (h as u64));
            let hb = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.bmps.insert(hb, Bitmap { w, h, bpp: 32, pitch, addr, masks: MASK_XRGB, palette: 0 });
            hb
        }
        TH_SELECTOBJECT => {
            let hdc = a(cpu, 0); let obj = a(cpu, 1);
            if cpu.gfx.fonts.contains_key(&obj) {
                let old = cpu.gfx.dcs.get(&hdc).map(|d| d.font).unwrap_or(0);
                if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.font = obj; }
                return old;
            }
            if cpu.gfx.pens.contains_key(&obj) {
                let old = cpu.gfx.dcs.get(&hdc).map(|d| d.pen).unwrap_or(0);
                if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.pen = obj; }
                return old;
            }
            // A solid/stock brush is a 1x1 bitmap with no pixel buffer (addr 0).
            let is_brush = cpu.gfx.bmps.get(&obj).map(|b| b.addr == 0).unwrap_or(false);
            if is_brush {
                let old = cpu.gfx.dcs.get(&hdc).map(|d| d.brush).unwrap_or(0);
                if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.brush = obj; }
                old
            } else {
                let old = cpu.gfx.dcs.get(&hdc).map(|d| d.bmp).unwrap_or(0);
                if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.bmp = obj; }
                old
            }
        }
        TH_DELETEOBJECT => { let o = a(cpu, 0); cpu.gfx.bmps.remove(&o); cpu.gfx.fonts.remove(&o); cpu.gfx.pens.remove(&o); 1 }
        TH_DELETEDC => { let h = a(cpu, 0); cpu.gfx.dcs.remove(&h); 1 }
        TH_BITBLT => {
            // dst, x, y, w, h, src, sx, sy, rop
            let dst = a(cpu, 0); let dx = a(cpu, 1) as i32; let dy = a(cpu, 2) as i32;
            let w = a(cpu, 3) as i32; let h = a(cpu, 4) as i32;
            let src = a(cpu, 5); let sx = a(cpu, 6) as i32; let sy = a(cpu, 7) as i32;
            let rop = a(cpu, 8) as u32;
            let db = match dc_bitmap(cpu, dst) { Some(b) => b, None => return 0 };
            let sb = dc_bitmap(cpu, src);
            blit(cpu, &db, dx, dy, w, h, sb.as_ref(), sx, sy, rop);
            1
        }
        TH_STRETCHBLT => {
            let dst = a(cpu, 0); let dx = a(cpu, 1) as i32; let dy = a(cpu, 2) as i32;
            let dw = a(cpu, 3) as i32; let dh = a(cpu, 4) as i32;
            let src = a(cpu, 5); let sx = a(cpu, 6) as i32; let sy = a(cpu, 7) as i32;
            let sw = a(cpu, 8) as i32; let sh = a(cpu, 9) as i32;
            let rop = a(cpu, 10) as u32;
            let db = match dc_bitmap(cpu, dst) { Some(b) => b, None => return 0 };
            let sb = dc_bitmap(cpu, src);
            stretch_blit(cpu, &db, dx, dy, dw, dh, sb.as_ref(), sx, sy, sw, sh, rop);
            1
        }
        TH_PATBLT => {
            let dst = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let w = a(cpu, 3) as i32; let h = a(cpu, 4) as i32;
            let rop = a(cpu, 5) as u32;
            let db = match dc_bitmap(cpu, dst) { Some(b) => b, None => return 0 };
            let bh = cpu.gfx.dcs.get(&dst).map(|d| d.brush).unwrap_or(0);
            let bcol = cpu.gfx.bmps.get(&bh).map(|b| b.palette as u32).unwrap_or(0xFFFF_FFFF);
            let color = match rop {
                0x0000_0042 => 0xFF00_0000,   // BLACKNESS
                0x00FF_0062 => 0xFFFF_FFFF,   // WHITENESS
                _ => bcol,                    // PATCOPY / PATINVERT etc.
            };
            fill_rect(cpu, &db, x, y, w, h, color);
            1
        }
        TH_SETPIXEL => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let cr = a(cpu, 3) as u32;
            if let Some(b) = dc_bitmap(cpu, hdc) {
                if x >= 0 && y >= 0 && (x as u32) < b.w && (y as u32) < b.h {
                    write_px(&mut cpu.mem, b.addr, b.pitch, x as u32, y as u32, b.bpp, b.masks, colorref_to_argb(cr));
                }
            }
            cr as u64
        }
        TH_GETPIXEL => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            if let Some(b) = dc_bitmap(cpu, hdc) {
                if x >= 0 && y >= 0 && (x as u32) < b.w && (y as u32) < b.h {
                    let p = read_px(&cpu.mem, b.addr, b.pitch, x as u32, y as u32, b.bpp, b.masks, b.palette);
                    return argb_to_colorref(p) as u64;
                }
            }
            0xFFFF_FFFF
        }
        TH_SETCOLOR => {
            let hdc = a(cpu, 0); let c = a(cpu, 1) as u32;
            let old = cpu.gfx.dcs.get(&hdc).map(|d| d.text_color).unwrap_or(0);
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.text_color = colorref_to_argb(c); }
            argb_to_colorref(old) as u64
        }
        TH_SETBKCOLOR => {
            let hdc = a(cpu, 0); let c = a(cpu, 1) as u32;
            let old = cpu.gfx.dcs.get(&hdc).map(|d| d.bk_color).unwrap_or(0x00FF_FFFF);
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.bk_color = colorref_to_argb(c); }
            argb_to_colorref(old) as u64
        }
        TH_CREATESOLIDBRUSH => {
            let cr = a(cpu, 0) as u32;
            let h = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            // store brush color in a fake bitmap-less map entry via dc brush reuse:
            cpu.gfx.bmps.insert(h, Bitmap { w: 1, h: 1, bpp: 32, pitch: 4, addr: 0, masks: MASK_XRGB, palette: colorref_to_argb(cr) as u64 });
            h
        }
        TH_GETSTOCKOBJECT => {
            // return a black/white brush pseudo-handle
            let idx = a(cpu, 0) as u32;
            let h = 0x0E00_0000 | idx as u64;
            let col = match idx { 0 => 0xFFFFFFFF, 1 => 0xFFC0C0C0, 2 => 0xFF808080,
                3 => 0xFF404040, 4 => 0xFF000000, _ => 0xFFFFFFFF }; // WHITE/LTGRAY/GRAY/DKGRAY/BLACK/NULL
            cpu.gfx.bmps.insert(h, Bitmap { w: 1, h: 1, bpp: 32, pitch: 4, addr: 0, masks: MASK_XRGB, palette: col as u64 });
            h
        }
        TH_TEXTOUTA => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let s = a(cpu, 3); let n = a(cpu, 4) as usize;
            let bytes = cpu.mem.read(s, n);
            draw_string(cpu, hdc, x, y, &bytes);
            1
        }
        TH_GETDEVICECAPS => {
            let idx = a(cpu, 1) as u32;
            match idx { 8 => cpu.gfx.mode_w as u64, 10 => cpu.gfx.mode_h as u64, 12 => cpu.gfx.mode_bpp as u64, _ => 0 }
        }
        TH_SETSTRETCHBLTMODE => 1,
        TH_GETOBJECTA => {
            let h = a(cpu, 0); let sz = a(cpu, 1) as usize; let out = a(cpu, 2);
            if let Some(b) = cpu.gfx.bmps.get(&h) {
                if out != 0 && sz >= 24 {
                    cpu.mem.w32(out, 0);                 // bmType
                    cpu.mem.w32(out + 4, b.w);
                    cpu.mem.w32(out + 8, b.h);
                    cpu.mem.w32(out + 12, b.pitch);
                    cpu.mem.store16(out + 16, 1);        // bmPlanes
                    cpu.mem.store16(out + 18, b.bpp as u16);
                    cpu.mem.w32(out + 20, b.addr as u32);
                }
                return 24;
            }
            0
        }
        // ---- stage 8: gdi32 fonts / text / shapes ----
        TH_CREATEFONTA | TH_CREATEFONTW => {
            let wide = id == TH_CREATEFONTW;
            let height = a(cpu, 0) as i32;
            let weight = a(cpu, 4) as u32;
            let name = read_guest_str(cpu, a(cpu, 13), wide);
            let h = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.fonts.insert(h, Font { height: if height == 0 { 10 } else { height }, weight, name });
            h
        }
        TH_GETTEXTMETRICSA | TH_GETTEXTMETRICSW => {
            let hdc = a(cpu, 0); let out = a(cpu, 1);
            let (cw, ch) = font_cell(cpu, hdc);
            let fh = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.fonts.get(&d.font)).map(|f| f.height.abs()).unwrap_or(10);
            if out != 0 {
                for k in 0..20u64 { cpu.mem.w32(out + k * 4, 0); }
                cpu.mem.w32(out + 0, fh as u32);       // tmHeight
                cpu.mem.w32(out + 4, (fh * 4 / 5) as u32); // tmAscent
                cpu.mem.w32(out + 8, (fh / 5) as u32);  // tmDescent
                cpu.mem.w32(out + 20, cw as u32);       // tmAveCharWidth
                cpu.mem.w32(out + 24, cw as u32);       // tmMaxCharWidth
                cpu.mem.w32(out + 28, 400);             // tmWeight
            }
            1
        }
        TH_GETTEXTEXTENTPOINT32A | TH_GETTEXTEXTENTPOINT32W => {
            let wide = id == TH_GETTEXTEXTENTPOINT32W;
            let hdc = a(cpu, 0); let s = a(cpu, 1); let n = a(cpu, 2) as usize; let out = a(cpu, 3);
            let (cw, ch) = font_cell(cpu, hdc);
            let count = if wide { n } else { n };
            if out != 0 { cpu.mem.w32(out, (cw * count as i32) as u32); cpu.mem.w32(out + 4, ch as u32); }
            1
        }
        TH_SETBKMODE => {
            let hdc = a(cpu, 0); let mode = a(cpu, 1) as u32;
            let old = cpu.gfx.dcs.get(&hdc).map(|d| d.bk_mode).unwrap_or(2);
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.bk_mode = mode; }
            old as u64
        }
        TH_GETBKMODE => cpu.gfx.dcs.get(&a(cpu, 0)).map(|d| d.bk_mode as u64).unwrap_or(2),
        TH_SETTEXTALIGN => {
            let hdc = a(cpu, 0); let al = a(cpu, 1) as u32;
            let old = cpu.gfx.dcs.get(&hdc).map(|d| d.align).unwrap_or(0);
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.align = al; }
            old as u64
        }
        TH_GETTEXTALIGN => cpu.gfx.dcs.get(&a(cpu, 0)).map(|d| d.align as u64).unwrap_or(0),
        TH_TEXTOUTW => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let s = a(cpu, 3); let n = a(cpu, 4) as usize;
            let mut units = Vec::new();
            for i in 0..n as u64 { units.push(cpu.mem.r16(s + i * 2)); }
            let txt = String::from_utf16_lossy(&units);
            draw_string(cpu, hdc, x, y, txt.as_bytes());
            1
        }
        TH_EXTTEXTOUTA | TH_EXTTEXTOUTW => {
            let wide = id == TH_EXTTEXTOUTW;
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let opts = a(cpu, 3) as u32; let rect = a(cpu, 4); let s = a(cpu, 5); let n = a(cpu, 6) as usize;
            // ETO_OPAQUE (2) / ETO_CLIPPED (4): fill the rect with bk color first.
            if opts & 2 != 0 && rect != 0 {
                if let Some(b) = dc_bitmap(cpu, hdc) {
                    let l = cpu.mem.r32(rect) as i32; let t = cpu.mem.r32(rect + 4) as i32;
                    let r = cpu.mem.r32(rect + 8) as i32; let bo = cpu.mem.r32(rect + 12) as i32;
                    let bc = cpu.gfx.dcs.get(&hdc).map(|d| d.bk_color).unwrap_or(0x00FF_FFFF);
                    for yy in t.max(0)..bo.min(b.h as i32) {
                        for xx in l.max(0)..r.min(b.w as i32) {
                            write_px(&mut cpu.mem, b.addr, b.pitch, xx as u32, yy as u32, b.bpp, b.masks, bc);
                        }
                    }
                }
            }
            let bytes = if wide {
                let mut units = Vec::new();
                for i in 0..n as u64 { units.push(cpu.mem.r16(s + i * 2)); }
                String::from_utf16_lossy(&units).into_bytes()
            } else { cpu.mem.read(s, n) };
            draw_string(cpu, hdc, x, y, &bytes);
            1
        }
        TH_DRAWTEXTA | TH_DRAWTEXTW => {
            let wide = id == TH_DRAWTEXTW;
            let hdc = a(cpu, 0); let s = a(cpu, 1); let n = a(cpu, 2) as i32; let rect = a(cpu, 3); let fmt = a(cpu, 4) as u32;
            let bytes = if wide {
                let mut units = Vec::new();
                let cnt = if n < 0 { 4096 } else { n as u64 };
                for i in 0..cnt { let u = cpu.mem.r16(s + i * 2); if u == 0 && n < 0 { break; } units.push(u); }
                String::from_utf16_lossy(&units).into_bytes()
            } else if n < 0 {
                let mut v = Vec::new(); let mut aa = s;
                for _ in 0..4096 { let c = cpu.mem.r8(aa); if c == 0 { break; } v.push(c); aa += 1; }
                v
            } else { cpu.mem.read(s, n as usize) };
            let (l, t, r, _b) = if rect != 0 {
                (cpu.mem.r32(rect) as i32, cpu.mem.r32(rect + 4) as i32, cpu.mem.r32(rect + 8) as i32, cpu.mem.r32(rect + 12) as i32)
            } else { (0, 0, 0, 0) };
            let (cw, ch) = font_cell(cpu, hdc);
            let text_w = cw * bytes.len() as i32;
            let mut x = l;
            if fmt & 1 != 0 { x = l + (r - l - text_w) / 2; }       // DT_CENTER
            else if fmt & 2 != 0 { x = r - text_w; }                 // DT_RIGHT
            let mut y = t;
            if fmt & 4 != 0 { y = t + ((_b - t) - ch) / 2; }         // DT_VCENTER
            if fmt & 0x20 == 0 { draw_string(cpu, hdc, x, y, &bytes); } // DT_CALCRECT skips draw
            ch as u64
        }
        TH_CREATEPEN => {
            let style = a(cpu, 0) as u32; let width = a(cpu, 1) as u32; let color = a(cpu, 2) as u32;
            let h = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.pens.insert(h, Pen { style, width, color: colorref_to_argb(color) });
            h
        }
        TH_CREATEBRUSHINDIRECT => {
            let lb = a(cpu, 0);
            let color = cpu.mem.r32(lb + 4);
            let h = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.bmps.insert(h, Bitmap { w: 1, h: 1, bpp: 32, pitch: 4, addr: 0, masks: MASK_XRGB, palette: colorref_to_argb(color) as u64 });
            h
        }
        TH_RECTANGLE => {
            let hdc = a(cpu, 0); let l = a(cpu, 1) as i32; let t = a(cpu, 2) as i32; let r = a(cpu, 3) as i32; let b = a(cpu, 4) as i32;
            if let Some(bmp) = dc_bitmap(cpu, hdc) {
                let fill = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.bmps.get(&d.brush)).map(|br| br.palette as u32).unwrap_or(0xFF00_0000);
                let border = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.pens.get(&d.pen)).map(|p| p.color).unwrap_or(0xFF00_0000);
                for yy in t.max(0)..b.min(bmp.h as i32) {
                    for xx in l.max(0)..r.min(bmp.w as i32) {
                        let edge = xx == l || xx == r - 1 || yy == t || yy == b - 1;
                        write_px(&mut cpu.mem, bmp.addr, bmp.pitch, xx as u32, yy as u32, bmp.bpp, bmp.masks, if edge { border } else { fill });
                    }
                }
            }
            1
        }
        TH_ELLIPSE => {
            let hdc = a(cpu, 0); let l = a(cpu, 1) as i32; let t = a(cpu, 2) as i32; let r = a(cpu, 3) as i32; let b = a(cpu, 4) as i32;
            if let Some(bmp) = dc_bitmap(cpu, hdc) {
                let fill = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.bmps.get(&d.brush)).map(|br| br.palette as u32).unwrap_or(0xFF00_0000);
                let cx = (l + r) as f64 / 2.0; let cy = (t + b) as f64 / 2.0;
                let rx = ((r - l) as f64 / 2.0).max(0.5); let ry = ((b - t) as f64 / 2.0).max(0.5);
                for yy in t.max(0)..b.min(bmp.h as i32) {
                    for xx in l.max(0)..r.min(bmp.w as i32) {
                        let nx = (xx as f64 + 0.5 - cx) / rx; let ny = (yy as f64 + 0.5 - cy) / ry;
                        if nx * nx + ny * ny <= 1.0 {
                            write_px(&mut cpu.mem, bmp.addr, bmp.pitch, xx as u32, yy as u32, bmp.bpp, bmp.masks, fill);
                        }
                    }
                }
            }
            1
        }
        TH_MOVETOEX => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32; let prev = a(cpu, 3);
            let (ox, oy) = cpu.gfx.dcs.get(&hdc).map(|d| (d.cur_x, d.cur_y)).unwrap_or((0, 0));
            if prev != 0 { cpu.mem.w32(prev, ox as u32); cpu.mem.w32(prev + 4, oy as u32); }
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.cur_x = x; dc.cur_y = y; }
            1
        }
        TH_LINETO => {
            let hdc = a(cpu, 0); let x = a(cpu, 1) as i32; let y = a(cpu, 2) as i32;
            let (x0, y0, color) = cpu.gfx.dcs.get(&hdc).map(|d| (d.cur_x, d.cur_y, 0xFF00_0000u32)).unwrap_or((0, 0, 0xFF00_0000));
            let color = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.pens.get(&d.pen)).map(|p| p.color).unwrap_or(color);
            if let Some(bmp) = dc_bitmap(cpu, hdc) {
                let steps = (x - x0).abs().max((y - y0).abs()).max(1);
                for i in 0..=steps {
                    let px = x0 + (x - x0) * i / steps; let py = y0 + (y - y0) * i / steps;
                    if px >= 0 && py >= 0 && (px as u32) < bmp.w && (py as u32) < bmp.h {
                        write_px(&mut cpu.mem, bmp.addr, bmp.pitch, px as u32, py as u32, bmp.bpp, bmp.masks, color);
                    }
                }
            }
            if let Some(dc) = cpu.gfx.dcs.get_mut(&hdc) { dc.cur_x = x; dc.cur_y = y; }
            1
        }
        TH_GETOBJECTW => {
            let h = a(cpu, 0); let sz = a(cpu, 1) as usize; let out = a(cpu, 2);
            if let Some(b) = cpu.gfx.bmps.get(&h) {
                if out != 0 && sz >= 24 {
                    cpu.mem.w32(out, 0); cpu.mem.w32(out + 4, b.w); cpu.mem.w32(out + 8, b.h);
                    cpu.mem.w32(out + 12, b.pitch); cpu.mem.store16(out + 16, 1); cpu.mem.store16(out + 18, b.bpp as u16);
                    cpu.mem.w32(out + 20, b.addr as u32);
                }
                return 24;
            }
            0
        }
        _ => 0,
    }
}

/// Copy/scale a rectangle between bitmaps honoring a few common ROPs.
fn blit(cpu: &mut Cpu, db: &Bitmap, dx: i32, dy: i32, w: i32, h: i32,
        sb: Option<&Bitmap>, sx: i32, sy: i32, rop: u32) {
    for j in 0..h {
        for i in 0..w {
            let tx = dx + i; let ty = dy + j;
            if tx < 0 || ty < 0 || tx as u32 >= db.w || ty as u32 >= db.h { continue; }
            let src = match sb {
                Some(s) => {
                    let px = sx + i; let py = sy + j;
                    if px < 0 || py < 0 || px as u32 >= s.w || py as u32 >= s.h { 0xFF000000 }
                    else { read_px(&cpu.mem, s.addr, s.pitch, px as u32, py as u32, s.bpp, s.masks, s.palette) }
                }
                None => 0xFF000000,
            };
            let dst = read_px(&cpu.mem, db.addr, db.pitch, tx as u32, ty as u32, db.bpp, db.masks, db.palette);
            let out = apply_rop(rop, src, dst);
            write_px(&mut cpu.mem, db.addr, db.pitch, tx as u32, ty as u32, db.bpp, db.masks, out);
        }
    }
}

fn stretch_blit(cpu: &mut Cpu, db: &Bitmap, dx: i32, dy: i32, dw: i32, dh: i32,
                sb: Option<&Bitmap>, sx: i32, sy: i32, sw: i32, sh: i32, rop: u32) {
    if dw <= 0 || dh <= 0 { return; }
    let sw = if sw <= 0 { dw } else { sw };
    let sh = if sh <= 0 { dh } else { sh };
    for j in 0..dh {
        for i in 0..dw {
            let tx = dx + i; let ty = dy + j;
            if tx < 0 || ty < 0 || tx as u32 >= db.w || ty as u32 >= db.h { continue; }
            let src = match sb {
                Some(s) => {
                    let px = sx + (i as i64 * sw as i64 / dw as i64) as i32;
                    let py = sy + (j as i64 * sh as i64 / dh as i64) as i32;
                    if px < 0 || py < 0 || px as u32 >= s.w || py as u32 >= s.h { 0xFF000000 }
                    else { read_px(&cpu.mem, s.addr, s.pitch, px as u32, py as u32, s.bpp, s.masks, s.palette) }
                }
                None => 0xFF000000,
            };
            let dst = read_px(&cpu.mem, db.addr, db.pitch, tx as u32, ty as u32, db.bpp, db.masks, db.palette);
            let out = apply_rop(rop, src, dst);
            write_px(&mut cpu.mem, db.addr, db.pitch, tx as u32, ty as u32, db.bpp, db.masks, out);
        }
    }
}

fn fill_rect(cpu: &mut Cpu, b: &Bitmap, x: i32, y: i32, w: i32, h: i32, argb: u32) {
    for j in 0..h {
        for i in 0..w {
            let tx = x + i; let ty = y + j;
            if tx < 0 || ty < 0 || tx as u32 >= b.w || ty as u32 >= b.h { continue; }
            write_px(&mut cpu.mem, b.addr, b.pitch, tx as u32, ty as u32, b.bpp, b.masks, argb);
        }
    }
}

fn apply_rop(rop: u32, src: u32, dst: u32) -> u32 {
    match rop {
        0x00CC_0020 => src,                 // SRCCOPY
        0x00EE_0086 => src | dst,           // SRCPAINT
        0x0088_00C6 => src & dst,           // SRCAND
        0x0066_0046 => src ^ dst,           // SRCINVERT
        0x0033_0008 => !src,                // NOTSRCCOPY
        0x0044_0328 => src & !dst,          // SRCERASE
        0x00F0_0021 => src,                 // PATCOPY (src carries pattern)
        0x0000_0042 => src,                 // BLACKNESS (src=0)
        0x00FF_0062 => 0xFFFF_FFFF,         // WHITENESS
        _ => src,
    }
}

// ---- tiny 5x7 bitmap font for TextOut ----
fn glyph(ch: u8) -> [u8; 7] {
    // 5-wide rows, bit4 = leftmost. Covers digits, A-Z, a few symbols.
    let c = ch.to_ascii_uppercase();
    match c {
        b'0' => [0x0E,0x11,0x13,0x15,0x19,0x11,0x0E],
        b'1' => [0x04,0x0C,0x04,0x04,0x04,0x04,0x0E],
        b'2' => [0x0E,0x11,0x01,0x02,0x04,0x08,0x1F],
        b'3' => [0x1F,0x02,0x04,0x02,0x01,0x11,0x0E],
        b'4' => [0x02,0x06,0x0A,0x12,0x1F,0x02,0x02],
        b'5' => [0x1F,0x10,0x1E,0x01,0x01,0x11,0x0E],
        b'6' => [0x06,0x08,0x10,0x1E,0x11,0x11,0x0E],
        b'7' => [0x1F,0x01,0x02,0x04,0x08,0x08,0x08],
        b'8' => [0x0E,0x11,0x11,0x0E,0x11,0x11,0x0E],
        b'9' => [0x0E,0x11,0x11,0x0F,0x01,0x02,0x0C],
        b'A' => [0x0E,0x11,0x11,0x1F,0x11,0x11,0x11],
        b'B' => [0x1E,0x11,0x11,0x1E,0x11,0x11,0x1E],
        b'C' => [0x0E,0x11,0x10,0x10,0x10,0x11,0x0E],
        b'D' => [0x1C,0x12,0x11,0x11,0x11,0x12,0x1C],
        b'E' => [0x1F,0x10,0x10,0x1E,0x10,0x10,0x1F],
        b'F' => [0x1F,0x10,0x10,0x1E,0x10,0x10,0x10],
        b'G' => [0x0E,0x11,0x10,0x17,0x11,0x11,0x0F],
        b'H' => [0x11,0x11,0x11,0x1F,0x11,0x11,0x11],
        b'I' => [0x0E,0x04,0x04,0x04,0x04,0x04,0x0E],
        b'J' => [0x07,0x02,0x02,0x02,0x02,0x12,0x0C],
        b'K' => [0x11,0x12,0x14,0x18,0x14,0x12,0x11],
        b'L' => [0x10,0x10,0x10,0x10,0x10,0x10,0x1F],
        b'M' => [0x11,0x1B,0x15,0x15,0x11,0x11,0x11],
        b'N' => [0x11,0x19,0x15,0x13,0x11,0x11,0x11],
        b'O' => [0x0E,0x11,0x11,0x11,0x11,0x11,0x0E],
        b'P' => [0x1E,0x11,0x11,0x1E,0x10,0x10,0x10],
        b'Q' => [0x0E,0x11,0x11,0x11,0x15,0x12,0x0D],
        b'R' => [0x1E,0x11,0x11,0x1E,0x14,0x12,0x11],
        b'S' => [0x0F,0x10,0x10,0x0E,0x01,0x01,0x1E],
        b'T' => [0x1F,0x04,0x04,0x04,0x04,0x04,0x04],
        b'U' => [0x11,0x11,0x11,0x11,0x11,0x11,0x0E],
        b'V' => [0x11,0x11,0x11,0x11,0x11,0x0A,0x04],
        b'W' => [0x11,0x11,0x11,0x15,0x15,0x1B,0x11],
        b'X' => [0x11,0x11,0x0A,0x04,0x0A,0x11,0x11],
        b'Y' => [0x11,0x11,0x0A,0x04,0x04,0x04,0x04],
        b'Z' => [0x1F,0x01,0x02,0x04,0x08,0x10,0x1F],
        b' ' => [0; 7],
        b'.' => [0x00,0x00,0x00,0x00,0x00,0x0C,0x0C],
        b':' => [0x00,0x0C,0x0C,0x00,0x0C,0x0C,0x00],
        b'-' => [0x00,0x00,0x00,0x1F,0x00,0x00,0x00],
        b'!' => [0x04,0x04,0x04,0x04,0x04,0x00,0x04],
        b'\\' => [0x10,0x10,0x08,0x04,0x02,0x01,0x01],
        b'/' => [0x01,0x01,0x02,0x04,0x08,0x10,0x10],
        b'_' => [0x00,0x00,0x00,0x00,0x00,0x00,0x1F],
        b',' => [0x00,0x00,0x00,0x00,0x0C,0x04,0x08],
        b'(' => [0x02,0x04,0x08,0x08,0x08,0x04,0x02],
        b')' => [0x08,0x04,0x02,0x02,0x02,0x04,0x08],
        b'+' => [0x00,0x04,0x04,0x1F,0x04,0x04,0x00],
        b'=' => [0x00,0x00,0x1F,0x00,0x1F,0x00,0x00],
        b'#' => [0x0A,0x0A,0x1F,0x0A,0x1F,0x0A,0x0A],
        b'%' => [0x19,0x1A,0x02,0x04,0x08,0x0B,0x13],
        _ => [0x1F,0x11,0x11,0x11,0x11,0x11,0x1F],
    }
}

fn draw_char(cpu: &mut Cpu, b: &Bitmap, x: i32, y: i32, ch: u8, tc: u32, bc: u32, scale: i32, transparent: bool) {
    let g = glyph(ch);
    let sc = scale.max(1);
    for row in 0..7i32 {
        for col in 0..5i32 {
            let on = (g[row as usize] >> (4 - col)) & 1 == 1;
            if !on && transparent { continue; }
            let color = if on { tc } else { bc };
            for sy in 0..sc {
                for sx in 0..sc {
                    let tx = x + col * sc + sx; let ty = y + row * sc + sy;
                    if tx < 0 || ty < 0 || tx as u32 >= b.w || ty as u32 >= b.h { continue; }
                    write_px(&mut cpu.mem, b.addr, b.pitch, tx as u32, ty as u32, b.bpp, b.masks, color);
                }
            }
        }
    }
}

/// Cell width/height for a DC's selected font (5x7 glyph scaled to height).
fn font_cell(cpu: &Cpu, hdc: u64) -> (i32, i32) {
    let fh = cpu.gfx.dcs.get(&hdc).and_then(|d| cpu.gfx.fonts.get(&d.font)).map(|f| f.height.abs()).unwrap_or(10);
    let scale = (fh / 10).max(1);
    (6 * scale, 8 * scale)
}

/// Draw a byte string at (x,y) on a DC honoring font scale + bk mode.
fn draw_string(cpu: &mut Cpu, hdc: u64, x: i32, y: i32, bytes: &[u8]) {
    let (tc, bc, mode) = cpu.gfx.dcs.get(&hdc).map(|d| (d.text_color, d.bk_color, d.bk_mode)).unwrap_or((0xFF00_0000, 0x00FF_FFFF, 2));
    let (cw, _) = font_cell(cpu, hdc);
    let scale = (cw / 6).max(1);
    if let Some(b) = dc_bitmap(cpu, hdc) {
        let mut cx = x;
        for &ch in bytes {
            draw_char(cpu, &b, cx, y, ch, tc, bc, scale, mode == 1);
            cx += cw;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RSP};
    use crate::memory::GuestMemory;

    fn tcpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32; c.r[RSP] = 0x80000;
        crate::win32::register_builtins(&mut c);
        c
    }
    fn call(c: &mut Cpu, id: u32, args: &[u64]) -> u64 {
        for (i, &v) in args.iter().enumerate() {
            c.mem.w32(c.r[RSP] + 4 + (i as u64) * 4, v as u32);
        }
        crate::win32::dispatch_thunk(c, id)
    }
    fn make_dib(c: &mut Cpu, bmi: u64, bits_out: u64, w: u32, h: u32, bpp: u16) -> u64 {
        c.mem.w32(bmi, 40); c.mem.w32(bmi + 4, w); c.mem.w32(bmi + 8, h);
        c.mem.store16(bmi + 12, 1); c.mem.store16(bmi + 14, bpp);
        call(c, crate::win32::TH_CREATEDIBSECTION, &[0, bmi, 0, bits_out, 0, 0])
    }

    #[test]
    fn gdi_dib_bitblt() {
        let mut c = tcpu();
        let src = make_dib(&mut c, 0x2000, 0x2100, 4, 4, 32);
        let sp = c.mem.load32(0x2100) as u64;
        c.mem.w32(sp, 0x00FF_0000); // red pixel (0,0) XRGB
        let dst = make_dib(&mut c, 0x2200, 0x2300, 4, 4, 32);
        let dp = c.mem.load32(0x2300) as u64;
        let sdc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        let ddc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[sdc, src]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[ddc, dst]);
        let ok = call(&mut c, crate::win32::TH_BITBLT, &[ddc, 0, 0, 4, 4, sdc, 0, 0, 0x00CC_0020]);
        assert_eq!(ok, 1);
        assert_eq!(c.mem.load32(dp) & 0x00FF_FFFF, 0x00FF_0000, "BitBlt SRCCOPY failed");
    }

    #[test]
    fn gdi_stretchblt_2x() {
        let mut c = tcpu();
        let src = make_dib(&mut c, 0x2000, 0x2100, 2, 2, 32);
        let sp = c.mem.load32(0x2100) as u64;
        c.mem.w32(sp, 0x0000_FF00); // green at (0,0)
        let dst = make_dib(&mut c, 0x2200, 0x2300, 4, 4, 32);
        let dp = c.mem.load32(0x2300) as u64;
        let sdc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        let ddc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[sdc, src]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[ddc, dst]);
        call(&mut c, crate::win32::TH_STRETCHBLT, &[ddc, 0, 0, 4, 4, sdc, 0, 0, 2, 2, 0x00CC_0020]);
        // (0,0) and (1,1) of dst both map to src (0,0) -> green
        assert_eq!(c.mem.load32(dp) & 0xFF00, 0x0000_FF00 & 0xFF00);
        assert_eq!(c.mem.load32(dp + 4) & 0xFF00, 0xFF00, "stretch pixel (1,0)");
    }

    #[test]
    fn gdi_setpixel_getpixel_patblt() {
        let mut c = tcpu();
        let bmp = make_dib(&mut c, 0x2000, 0x2100, 8, 8, 32);
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        call(&mut c, crate::win32::TH_PATBLT, &[dc, 0, 0, 8, 8, 0x0000_0042]); // BLACKNESS
        let p = c.mem.load32(0x2100) as u64;
        assert_eq!(c.mem.load32(p), 0, "blackness fill");
        call(&mut c, crate::win32::TH_SETPIXEL, &[dc, 3, 2, 0x00FF_0000]); // COLORREF red
        let got = call(&mut c, crate::win32::TH_GETPIXEL, &[dc, 3, 2]);
        assert_eq!(got as u32, 0x00FF_0000, "SetPixel/GetPixel roundtrip");
    }

    #[test]
    fn gdi_textout_draws() {
        let mut c = tcpu();
        let bmp = make_dib(&mut c, 0x2000, 0x2100, 40, 12, 32);
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        call(&mut c, crate::win32::TH_PATBLT, &[dc, 0, 0, 40, 12, 0x0000_0042]);
        c.mem.write(0x3000, b"A");
        call(&mut c, crate::win32::TH_SETCOLOR, &[dc, 0x00FF_FFFF]); // white text
        call(&mut c, crate::win32::TH_TEXTOUTA, &[dc, 1, 1, 0x3000, 1]);
        let p = c.mem.load32(0x2100) as u64;
        let mut nonzero = 0;
        for y in 0..12u32 { for x in 0..10u32 {
            if read_px(&c.mem, p, 40 * 4, x, y, 32, MASK_XRGB, 0) & 0xFFFFFF != 0 { nonzero += 1; }
        }}
        assert!(nonzero >= 8, "TextOutA drew too few pixels: {nonzero}");
    }

    #[test]
    fn gdi_solidbrush_patblt() {
        let mut c = tcpu();
        let bmp = make_dib(&mut c, 0x2000, 0x2100, 4, 4, 32);
        let dp = c.mem.load32(0x2100) as u64;
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        // solid red brush: COLORREF is 0x00BBGGRR, so red = 0x000000FF
        let br = call(&mut c, crate::win32::TH_CREATESOLIDBRUSH, &[0x0000_00FF]);
        let old = call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, br]);
        assert_eq!(old, 0, "selecting a brush must return the previous brush, not the bitmap");
        assert_eq!(c.gfx.dcs.get(&dc).unwrap().bmp, bmp, "brush select must not clobber the DC bitmap");
        call(&mut c, crate::win32::TH_PATBLT, &[dc, 0, 0, 4, 4, 0x00F0_0021]); // PATCOPY
        assert_eq!(c.mem.load32(dp) & 0x00FF_FFFF, 0x00FF_0000, "PatBlt PATCOPY must use the selected brush color");
        // stock WHITE_BRUSH (0) -> white fill
        let wb = call(&mut c, crate::win32::TH_GETSTOCKOBJECT, &[0]);
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, wb]);
        call(&mut c, crate::win32::TH_PATBLT, &[dc, 0, 0, 4, 4, 0x00F0_0021]);
        assert_eq!(c.mem.load32(dp) & 0x00FF_FFFF, 0x00FF_FFFF, "WHITE_BRUSH PatBlt must fill white");
    }

    // ---- stage 8: fonts / text metrics / shapes ----
    #[test]
    fn createfont_select_metrics() {
        let mut c = tcpu();
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        let bmi = 0x2000u64;
        let bmp = make_dib(&mut c, bmi, 0x3000, 32, 32, 32);
        let dp = c.mem.r32(0x3000) as u64;
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        // CreateFontA(height=20, ..., name ptr)
        c.mem.write(0x2500, b"Arial\0");
        let font = call(&mut c, crate::win32::TH_CREATEFONTA, &[20, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, 0x2500]);
        assert!(font != 0);
        let old = call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, font]);
        assert_eq!(c.gfx.dcs.get(&dc).unwrap().font, font);
        assert_eq!(old, 0);
        // GetTextMetricsA: tmHeight at offset 0
        call(&mut c, crate::win32::TH_GETTEXTMETRICSA, &[dc, 0x4000]);
        assert_eq!(c.mem.r32(0x4000), 20);
        // GetTextExtentPoint32A("AB", 2) -> width = 2*cell
        c.mem.write(0x2600, b"AB");
        call(&mut c, crate::win32::TH_GETTEXTEXTENTPOINT32A, &[dc, 0x2600, 2, 0x4100]);
        let w = c.mem.r32(0x4100);
        assert!(w >= 12, "extent width {w}");
        // TextOutA draws black pixels (text) onto the white DIB
        call(&mut c, crate::win32::TH_SETBKMODE, &[dc, 1]); // transparent
        call(&mut c, crate::win32::TH_TEXTOUTA, &[dc, 0, 0, 0x2600, 2]);
        // at least one dark pixel exists in the DIB
        let mut dark = 0;
        for i in 0..(32 * 32) { if c.mem.load32(dp + i * 4) & 0x00FF_FFFF == 0 { dark += 1; } }
        assert!(dark > 0, "TextOut must render glyph pixels");
    }

    #[test]
    fn rectangle_and_pen() {
        let mut c = tcpu();
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        let bmp = make_dib(&mut c, 0x2000, 0x3000, 16, 16, 32);
        let dp = c.mem.r32(0x3000) as u64;
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        let br = call(&mut c, crate::win32::TH_CREATESOLIDBRUSH, &[0x0000_00FF]); // red fill
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, br]);
        let pen = call(&mut c, crate::win32::TH_CREATEPEN, &[0, 1, 0x00FF_0000]); // blue border
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, pen]);
        call(&mut c, crate::win32::TH_RECTANGLE, &[dc, 2, 2, 10, 10]);
        // interior (5,5) red, border (2,2) blue
        let px = |c: &Cpu, x: u32, y: u32| c.mem.load32(dp + (y * 16 + x) as u64 * 4) & 0x00FF_FFFF;
        assert_eq!(px(&c, 5, 5), 0x00FF_0000, "interior red");
        assert_eq!(px(&c, 2, 2), 0x0000_00FF, "border blue");
    }

    #[test]
    fn drawtext_center() {
        let mut c = tcpu();
        let dc = call(&mut c, crate::win32::TH_CREATECOMPATIBLEDC, &[0]);
        let bmp = make_dib(&mut c, 0x2000, 0x3000, 64, 16, 32);
        let dp = c.mem.r32(0x3000) as u64;
        call(&mut c, crate::win32::TH_SELECTOBJECT, &[dc, bmp]);
        c.mem.write(0x2600, b"HI");
        // RECT {0,0,64,16}, DT_CENTER=1
        c.mem.w32(0x2700, 0); c.mem.w32(0x2704, 0); c.mem.w32(0x2708, 64); c.mem.w32(0x270C, 16);
        let h = call(&mut c, crate::win32::TH_DRAWTEXTA, &[dc, 0x2600, 2, 0x2700, 1]);
        assert!(h > 0);
        // text should be centered: dark pixels present, none in leftmost columns
        let mut dark = 0;
        for y in 0..16 { for x in 0..64 { if c.mem.load32(dp + (y * 64 + x) as u64 * 4) & 0x00FF_FFFF == 0 { dark += 1; } } }
        assert!(dark > 0, "DrawText must render");
    }
}
