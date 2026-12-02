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
    pub comi_ready: bool,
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
            shaders9: HashMap::new(), com9_ready: false, coma_ready: false, comi_ready: false,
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
            cpu.gfx.dcs.insert(h, Dc { bmp: 0, text_color: 0, bk_color: 0x00FF_FFFF, brush: 0 });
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
        TH_DELETEOBJECT => { let o = a(cpu, 0); cpu.gfx.bmps.remove(&o); 1 }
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
            let (tc, bc) = cpu.gfx.dcs.get(&hdc).map(|d| (d.text_color, d.bk_color)).unwrap_or((0xFF000000, 0xFFFFFFFF));
            if let Some(b) = dc_bitmap(cpu, hdc) {
                let mut cx = x;
                for &ch in &bytes {
                    draw_char(cpu, &b, cx, y, ch, tc, bc);
                    cx += 6;
                }
            }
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
        _ => [0x1F,0x11,0x11,0x11,0x11,0x11,0x1F],
    }
}

fn draw_char(cpu: &mut Cpu, b: &Bitmap, x: i32, y: i32, ch: u8, tc: u32, bc: u32) {
    let g = glyph(ch);
    for row in 0..7i32 {
        for col in 0..5i32 {
            let on = (g[row as usize] >> (4 - col)) & 1 == 1;
            let tx = x + col; let ty = y + row;
            if tx < 0 || ty < 0 || tx as u32 >= b.w || ty as u32 >= b.h { continue; }
            write_px(&mut cpu.mem, b.addr, b.pitch, tx as u32, ty as u32, b.bpp, b.masks, if on { tc } else { bc });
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
}
