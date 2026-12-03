//! DirectDraw7 + COM object model for the Simorgh software graphics stack.
//!
//! COM objects live in guest memory: `obj[0]` is a pointer to a vtable of
//! thunk addresses. Each interface method gets a unique thunk id in the
//! `COM_BASE + kind*100 + method` range; `dispatch_com` routes it back here.
//! Reference counting, QueryInterface, surfaces (Lock/Blt/Flip), palettes and
//! the IDirect3D7 factory are implemented; the D3D7 device itself lives in
//! `d3d7.rs`. Pixels are in guest memory so games can write them directly.

use crate::cpu::Cpu;
use crate::gdi::{galloc, read_px, write_px, Bitmap, MASK_XRGB, MASK_ARGB, MASK_565, MASK_555};

pub const COM_BASE: u32 = 2000;
pub const KIND_DD: u32 = 1;
pub const KIND_SURF: u32 = 2;
pub const KIND_PAL: u32 = 3;
pub const KIND_D3D: u32 = 4;
pub const KIND_DEV: u32 = 5;

pub const DD_OK: u64 = 0;
pub const E_FAIL: u64 = 0x8000_4005;
pub const E_INVALIDARG: u64 = 0x8007_0057;
pub const E_NOTIMPL: u64 = 0x8000_4001;
pub const E_NOINTERFACE: u64 = 0x8000_4002;
pub const DDERR_SURFACELOST: u64 = 0x8876_01C2;
pub const DDERR_INVALIDOBJECT: u64 = 0x8876_0082;
pub const DDERR_NOTLOCKED: u64 = 0x8876_0248;
pub const DDERR_UNSUPPORTED: u64 = E_NOTIMPL;

#[derive(Clone)]
pub struct ComObj {
    pub kind: u32,
    pub refs: u32,
    pub aux: u64,   // generic link (Device -> target surface, D3D -> ddraw)
}

#[derive(Clone)]
pub struct Surface {
    pub w: u32, pub h: u32, pub bpp: u32, pub pitch: u32, pub addr: u64,
    pub masks: (u32, u32, u32, u32),
    pub caps: u32, pub caps2: u32,
    pub palette: u64, pub palette_obj: u64,
    pub ck_src: u32, pub ck_dst: u32,
    pub has_ck_src: bool, pub has_ck_dst: bool,
    pub attached: Vec<u64>,
    pub locked: bool,
    pub is_primary: bool,
}

#[derive(Clone)]
pub struct Palette { pub addr: u64, pub count: u32 }

const IID_UNKNOWN: [u8; 16] = [0,0,0,0,0,0,0,0,0xC0,0,0,0,0,0,0,0x46];
const IID_DD7: [u8; 16] = [0xC0,0x5E,0xE6,0x15,0x9C,0x3B,0xD2,0x11,0xB9,0x2F,0x00,0x60,0x97,0x97,0xEA,0x5B];
const IID_SURF7: [u8; 16] = [0x80,0x5A,0x67,0x06,0x9B,0x3B,0xD2,0x11,0xB9,0x2F,0x00,0x60,0x97,0x97,0xEA,0x5B];
const IID_PAL: [u8; 16] = [0x84,0xDB,0x14,0x6C,0x33,0xA7,0xCE,0x11,0xA5,0x21,0x00,0x20,0xAF,0x0B,0xE5,0x60];
const IID_D3D7: [u8; 16] = [0x77,0x9E,0x04,0xF5,0x61,0x48,0xD2,0x11,0xA4,0x07,0x00,0xA0,0xC9,0x06,0x29,0xA8];
const IID_DEV7: [u8; 16] = [0x79,0x9E,0x04,0xF5,0x61,0x48,0xD2,0x11,0xA4,0x07,0x00,0xA0,0xC9,0x06,0x29,0xA8];

fn method_count(kind: u32) -> u32 {
    match kind { KIND_DD => 30, KIND_SURF => 49, KIND_PAL => 7, KIND_D3D => 8, KIND_DEV => 49, _ => 3 }
}

/// Register every COM method thunk (both x64 and x86 bases).
pub fn register_com_thunks(cpu: &mut Cpu) {
    if cpu.gfx.com_ready { return; }
    for kind in 1..=5u32 {
        for m in 0..method_count(kind) {
            let id = COM_BASE + kind * 100 + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.com_ready = true;
}

fn ptr_size(cpu: &Cpu) -> u64 { if cpu.mode == 32 { 4 } else { 8 } }
/// Store a pointer-sized value (interface*/handle) into a guest out-param.
pub(crate) fn wptr(cpu: &mut Cpu, addr: u64, val: u64) {
    if cpu.mode == 32 { cpu.mem.w32(addr, val as u32); } else { cpu.mem.w64(addr, val); }
}

/// Build a guest-visible COM object with a vtable of thunks. Returns obj addr.
pub fn make_com(cpu: &mut Cpu, kind: u32, aux: u64) -> u64 {
    register_com_thunks(cpu);
    let ps = ptr_size(cpu);
    let n = method_count(kind) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COM_BASE + kind * 100 + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind, refs: 1, aux });
    obj
}

fn guid_eq(cpu: &Cpu, p: u64, want: &[u8; 16]) -> bool {
    if p == 0 { return false; }
    for i in 0..16 { if cpu.mem.load8(p + i as u64) != want[i] { return false; } }
    true
}

/// n-th method parameter (this is arg0, so param n = arg n+1).
fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }

pub fn dispatch_com(cpu: &mut Cpu, id: u32) -> u64 {
    let kind = (id - COM_BASE) / 100;
    let m = (id - COM_BASE) % 100;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return DDERR_INVALIDOBJECT };
    // IUnknown (methods 0,1,2) shared by all interfaces.
    match m {
        0 => return qi(cpu, this, &obj),
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } return r as u64; }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 { release_obj(cpu, this, &obj); }
            return r as u64;
        }
        _ => {}
    }
    match kind {
        KIND_DD => dd_method(cpu, this, m),
        KIND_SURF => surf_method(cpu, this, m),
        KIND_PAL => pal_method(cpu, this, m),
        KIND_D3D => d3d_method(cpu, this, m),
        KIND_DEV => crate::d3d7::device_method(cpu, this, m),
        _ => DDERR_UNSUPPORTED,
    }
}

fn release_obj(cpu: &mut Cpu, this: u64, obj: &ComObj) {
    match obj.kind {
        KIND_SURF => { cpu.gfx.surfaces.remove(&this); }
        KIND_PAL => { cpu.gfx.palettes.remove(&this); }
        KIND_DEV => { cpu.gfx.devices.remove(&this); }
        _ => {}
    }
    cpu.gfx.com.remove(&this);
}

fn qi(cpu: &mut Cpu, this: u64, obj: &ComObj) -> u64 {
    let riid = ca(cpu, 0);
    let out = ca(cpu, 1);
    let mut result = this;
    let mut ok = false;
    if guid_eq(cpu, riid, &IID_UNKNOWN) { ok = true; }
    else {
        match obj.kind {
            KIND_DD => {
                if guid_eq(cpu, riid, &IID_DD7) { ok = true; }
                else if guid_eq(cpu, riid, &IID_D3D7) { result = make_com(cpu, KIND_D3D, this); ok = true; }
            }
            KIND_SURF => { if guid_eq(cpu, riid, &IID_SURF7) { ok = true; } }
            KIND_PAL => { if guid_eq(cpu, riid, &IID_PAL) { ok = true; } }
            KIND_D3D => { if guid_eq(cpu, riid, &IID_D3D7) { ok = true; } }
            KIND_DEV => { if guid_eq(cpu, riid, &IID_DEV7) { ok = true; } }
            _ => {}
        }
    }
    if !ok { if out != 0 { wptr(cpu, out, 0); } return E_NOINTERFACE; }
    if let Some(o) = cpu.gfx.com.get_mut(&result) { o.refs += 1; }
    if out != 0 {
        if cpu.mode == 32 { cpu.mem.w32(out, result as u32); } else { cpu.mem.w64(out, result); }
    }
    DD_OK
}

// ---- DirectDrawCreate / CreateEx (ddraw.dll exports) ----

pub fn ddraw_create(cpu: &mut Cpu, ex: bool) -> u64 {
    // DirectDrawCreate(guid, out, unk) / CreateEx(guid, out, riid, unk)
    let out = ca(cpu, 0);
    let obj = make_com(cpu, KIND_DD, 0);
    if out != 0 {
        if cpu.mode == 32 { cpu.mem.w32(out, obj as u32); } else { cpu.mem.w64(out, obj); }
    }
    let _ = ex;
    DD_OK
}

pub fn ddraw_enumerate(cpu: &mut Cpu) -> u64 {
    // callback(guid, desc, name, ctx) — call once with NULL guid (primary driver)
    let cb = ca(cpu, 0);
    let ctx = ca(cpu, 1);
    if cb != 0 {
        let _ = cpu.call_guest(cb, &[0, 0, 0, ctx]);
    }
    DD_OK
}

// ---- IDirectDraw7 methods (m = vtable index) ----
fn dd_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        5 => { // CreatePalette(flags, color_table, out, unk)
            let flags = ca(cpu, 0) as u32;
            let table = ca(cpu, 1);
            let out = ca(cpu, 2);
            let count = if flags & 0x0000_0002 != 0 { 256 } else if flags & 0x0000_0004 != 0 { 16 } else { 256 };
            let addr = galloc(cpu, (count as u64) * 4);
            if table != 0 {
                let data = cpu.mem.read(table, (count as usize) * 4);
                cpu.mem.write(addr, &data);
            }
            let obj = make_com(cpu, KIND_PAL, 0);
            cpu.gfx.palettes.insert(obj, Palette { addr, count });
            if out != 0 { wptr(cpu, out, obj); }
            DD_OK
        }
        6 => { // CreateSurface(desc, out, unk)
            let desc = ca(cpu, 0);
            let out = ca(cpu, 1);
            let obj = create_surface(cpu, desc);
            if obj == 0 { return E_FAIL; }
            if out != 0 { wptr(cpu, out, obj); }
            DD_OK
        }
        12 => { // GetDisplayMode(desc)
            let d = ca(cpu, 0);
            fill_surface_desc(cpu, d, cpu.gfx.mode_w, cpu.gfx.mode_h, cpu.gfx.mode_bpp,
                (cpu.gfx.mode_w * cpu.gfx.mode_bpp / 8 + 3) & !3, 0, MASK_XRGB, 0x200 | 0x8000);
            DD_OK
        }
        11 => { // GetCaps(driverCaps, helCaps)
            let a = ca(cpu, 0); let b = ca(cpu, 1);
            if a != 0 { write_ddcaps(cpu, a); }
            if b != 0 { write_ddcaps(cpu, b); }
            DD_OK
        }
        16 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, 0); } DD_OK } // GetScanLine
        17 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, 1); } DD_OK } // GetVerticalBlankStatus
        20 => { // SetCooperativeLevel(hwnd, flags)
            cpu.gfx.coop_hwnd = ca(cpu, 0);
            cpu.gfx.coop_flags = ca(cpu, 1) as u32;
            DD_OK
        }
        21 => { // SetDisplayMode(w, h, bpp, refresh, flags)
            let w = ca(cpu, 0) as u32; let h = ca(cpu, 1) as u32; let bpp = ca(cpu, 2) as u32;
            if w > 0 && h > 0 { cpu.gfx.mode_w = w; cpu.gfx.mode_h = h; }
            if bpp > 0 { cpu.gfx.mode_bpp = bpp; }
            DD_OK
        }
        22 => DD_OK, // WaitForVerticalBlank
        23 => { // GetAvailableVidMem(caps, total, free)
            let total = ca(cpu, 1); let free = ca(cpu, 2);
            if total != 0 { cpu.mem.w32(total, 64 * 1024 * 1024); }
            if free != 0 { cpu.mem.w32(free, 60 * 1024 * 1024); }
            DD_OK
        }
        26 => DD_OK, // TestCooperativeLevel
        25 => DD_OK, // RestoreAllSurfaces
        _ => DD_OK,  // Compact/Enum*/Initialize/etc — harmless no-ops
    }
}

fn write_ddcaps(cpu: &mut Cpu, p: u64) {
    // DDCAPS: dwSize@0, dwCaps@4, dwCaps2@8, ... dwVidMemTotal@0x14? keep minimal.
    for i in 0..(0x180 / 4) { cpu.mem.w32(p + (i * 4) as u64, 0); }
    cpu.mem.w32(p, 0x180);
    cpu.mem.w32(p + 4, 0x4000_0000 | 0x0000_0001); // DDCAPS_3D | BLT
    cpu.mem.w32(p + 0x14, 64 * 1024 * 1024);
}

/// Create a surface (and its flip chain) from a DDSURFACEDESC2.
fn create_surface(cpu: &mut Cpu, desc: u64) -> u64 {
    let flags = cpu.mem.load32(desc + 4);
    let caps = cpu.mem.load32(desc + 0x68);
    let mut w = cpu.mem.load32(desc + 0xC);
    let mut h = cpu.mem.load32(desc + 8);
    let mut bpp = cpu.gfx.mode_bpp;
    let mut masks = match bpp { 16 => MASK_565, 15 => MASK_555, _ => MASK_XRGB };
    if flags & 0x1000 != 0 { // DDSD_PIXELFORMAT
        let pf = desc + 0x48;
        let pf_flags = cpu.mem.load32(pf + 4);
        let bc = cpu.mem.load32(pf + 0xC);
        if pf_flags & 0x40 != 0 && bc > 0 { // DDPF_RGB
            bpp = bc;
            let rm = cpu.mem.load32(pf + 0x10);
            let gm = cpu.mem.load32(pf + 0x14);
            let bm = cpu.mem.load32(pf + 0x18);
            let am = cpu.mem.load32(pf + 0x1C);
            masks = (rm, gm, bm, am);
        } else if pf_flags & 0x20 != 0 { // PALETTEINDEXED8
            bpp = 8; masks = (0, 0, 0, 0);
        }
    }
    let is_primary = caps & 0x200 != 0;
    if is_primary || w == 0 { w = cpu.gfx.mode_w; }
    if is_primary || h == 0 { h = cpu.gfx.mode_h; }
    let pitch = (w * bpp / 8 + 3) & !3;
    let addr = galloc(cpu, (pitch as u64) * (h as u64));
    let obj = make_com(cpu, KIND_SURF, 0);
    let surf = Surface {
        w, h, bpp, pitch, addr, masks, caps, caps2: cpu.mem.load32(desc + 0x6C),
        palette: 0, palette_obj: 0, ck_src: 0, ck_dst: 0,
        has_ck_src: false, has_ck_dst: false, attached: Vec::new(),
        locked: false, is_primary,
    };
    cpu.gfx.surfaces.insert(obj, surf);
    if is_primary {
        cpu.gfx.primary = obj;
        let nback = if flags & 0x20 != 0 { cpu.mem.load32(desc + 0x14) } else { 0 };
        for _ in 0..nback {
            let baddr = galloc(cpu, (pitch as u64) * (h as u64));
            let bobj = make_com(cpu, KIND_SURF, 0);
            let bs = Surface { w, h, bpp, pitch, addr: baddr, masks,
                caps: 0x0000_0004 | 0x800, caps2: 0, palette: 0, palette_obj: 0,
                ck_src: 0, ck_dst: 0, has_ck_src: false, has_ck_dst: false,
                attached: Vec::new(), locked: false, is_primary: false };
            cpu.gfx.surfaces.insert(bobj, bs);
            if let Some(p) = cpu.gfx.surfaces.get_mut(&obj) { p.attached.push(bobj); }
        }
    }
    obj
}

fn fill_surface_desc(cpu: &mut Cpu, d: u64, w: u32, h: u32, bpp: u32, pitch: u32,
                     addr: u64, masks: (u32, u32, u32, u32), caps: u32) {
    cpu.mem.w32(d + 4, 0x1 | 0x2 | 0x4 | 0x8 | 0x1000 | 0x800); // flags
    cpu.mem.w32(d + 8, h);
    cpu.mem.w32(d + 0xC, w);
    cpu.mem.w32(d + 0x10, pitch);
    cpu.mem.w32(d + 0x24, addr as u32);
    let pf = d + 0x48;
    cpu.mem.w32(pf, 32);
    cpu.mem.w32(pf + 4, if masks.3 != 0 { 0x41 } else { 0x40 });
    cpu.mem.w32(pf + 8, 0);
    cpu.mem.w32(pf + 0xC, bpp);
    cpu.mem.w32(pf + 0x10, masks.0);
    cpu.mem.w32(pf + 0x14, masks.1);
    cpu.mem.w32(pf + 0x18, masks.2);
    cpu.mem.w32(pf + 0x1C, masks.3);
    cpu.mem.w32(d + 0x68, caps);
    cpu.mem.w32(d + 0x6C, 0);
}

// ---- IDirectDrawSurface7 methods ----
fn surf_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let s = match cpu.gfx.surfaces.get(&this) { Some(s) => s.clone(), None => return DDERR_INVALIDOBJECT };
    match m {
        3 => { // AddAttachedSurface(other)
            let other = ca(cpu, 0);
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.attached.push(other); }
            DD_OK
        }
        5 => { // Blt(dstRect, src, srcRect, flags, fx)
            let dr = ca(cpu, 0); let src = ca(cpu, 1); let sr = ca(cpu, 2);
            let flags = ca(cpu, 3) as u32; let fx = ca(cpu, 4);
            surf_blt(cpu, this, &s, dr, src, sr, flags, fx)
        }
        7 => { // BltFast(x, y, src, srcRect, flags)
            let x = ca(cpu, 0) as i32; let y = ca(cpu, 1) as i32;
            let src = ca(cpu, 2); let sr = ca(cpu, 3);
            let ss = match cpu.gfx.surfaces.get(&src) { Some(v) => v.clone(), None => return DDERR_INVALIDOBJECT };
            let (sx, sy, sw, sh) = rect_or(cpu, sr, ss.w, ss.h);
            copy_surfaces(cpu, &ss, sx, sy, sw, sh, &s, x, y, sw as i32, sh as i32, false, 0);
            DD_OK
        }
        11 => { // Flip(target, flags)
            surf_flip(cpu, this, &s);
            DD_OK
        }
        12 => { // GetAttachedSurface(caps, out)
            let caps = ca(cpu, 0); let out = ca(cpu, 1);
            let want = if caps != 0 { cpu.mem.load32(caps) } else { 0x4 };
            let found = s.attached.iter().find(|&&a| {
                cpu.gfx.surfaces.get(&a).map(|x| x.caps & want != 0).unwrap_or(false)
            }).copied().unwrap_or(0);
            if found == 0 { return E_FAIL; }
            if let Some(o) = cpu.gfx.com.get_mut(&found) { o.refs += 1; }
            if out != 0 { wptr(cpu, out, found); }
            DD_OK
        }
        14 => { // GetCaps(caps)
            let p = ca(cpu, 0);
            if p != 0 { cpu.mem.w32(p, s.caps); cpu.mem.w32(p + 4, s.caps2); cpu.mem.w32(p + 8, 0); cpu.mem.w32(p + 12, 0); }
            DD_OK
        }
        16 => { // GetColorKey(flags, ck)
            let flags = ca(cpu, 0) as u32; let ck = ca(cpu, 1);
            let (has, val) = if flags & 0x0000_8000 != 0 { (s.has_ck_src, s.ck_src) } else { (s.has_ck_dst, s.ck_dst) };
            if !has { return 0x8876_019E; } // DDERR_NOCOLORKEY
            if ck != 0 { cpu.mem.w32(ck, val); cpu.mem.w32(ck + 4, val); }
            DD_OK
        }
        17 => { // GetDC(out)
            let out = ca(cpu, 0);
            let hb = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.bmps.insert(hb, Bitmap { w: s.w, h: s.h, bpp: s.bpp, pitch: s.pitch, addr: s.addr, masks: s.masks, palette: s.palette });
            let hdc = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
            cpu.gfx.dcs.insert(hdc, crate::gdi::Dc { bmp: hb, text_color: 0xFF000000, bk_color: 0xFFFFFFFF, brush: 0, bk_mode: 2, font: 0, align: 0, cur_x: 0, cur_y: 0, pen: 0 });
            if out != 0 { wptr(cpu, out, hdc); }
            DD_OK
        }
        20 => { // GetPalette(out)
            let out = ca(cpu, 0);
            if out != 0 { wptr(cpu, out, s.palette_obj); }
            if s.palette_obj == 0 { return 0x8876_0196; } // DDERR_NOPALETTEATTACHED
            DD_OK
        }
        21 => { // GetPixelFormat(out)
            let pf = ca(cpu, 0);
            if pf != 0 {
                cpu.mem.w32(pf, 32);
                cpu.mem.w32(pf + 4, if s.bpp == 8 { 0x20 } else if s.masks.3 != 0 { 0x41 } else { 0x40 });
                cpu.mem.w32(pf + 8, 0);
                cpu.mem.w32(pf + 0xC, s.bpp);
                cpu.mem.w32(pf + 0x10, s.masks.0);
                cpu.mem.w32(pf + 0x14, s.masks.1);
                cpu.mem.w32(pf + 0x18, s.masks.2);
                cpu.mem.w32(pf + 0x1C, s.masks.3);
            }
            DD_OK
        }
        22 => { // GetSurfaceDesc(desc)
            let d = ca(cpu, 0);
            fill_surface_desc(cpu, d, s.w, s.h, s.bpp, s.pitch, s.addr, s.masks, s.caps);
            DD_OK
        }
        24 => DD_OK, // IsLost
        25 => { // Lock(rect, desc, flags, event)
            let _rect = ca(cpu, 0); let d = ca(cpu, 1);
            if d != 0 {
                cpu.mem.w32(d + 0x10, s.pitch);
                cpu.mem.w32(d + 0x24, s.addr as u32);
                let f = cpu.mem.load32(d + 4);
                cpu.mem.w32(d + 4, f | 0x8 | 0x800);
            }
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.locked = true; }
            DD_OK
        }
        27 => DD_OK, // Restore
        29 => { // SetColorKey(flags, ck)
            let flags = ca(cpu, 0) as u32; let ck = ca(cpu, 1);
            let val = if ck != 0 { cpu.mem.load32(ck) } else { 0 };
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) {
                if flags & 0x0000_8000 != 0 { p.ck_src = val; p.has_ck_src = true; }
                if flags & 0x0000_2000 != 0 { p.ck_dst = val; p.has_ck_dst = true; }
            }
            DD_OK
        }
        31 => { // SetPalette(pal)
            let pal = ca(cpu, 0);
            let addr = cpu.gfx.palettes.get(&pal).map(|p| p.addr).unwrap_or(0);
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.palette_obj = pal; p.palette = addr; }
            DD_OK
        }
        32 => { // Unlock(rect)
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.locked = false; }
            DD_OK
        }
        13 => DD_OK, // GetBltStatus
        18 => DD_OK, // GetFlipStatus
        26 => DD_OK, // ReleaseDC
        _ => DD_OK,
    }
}

fn rect_or(cpu: &Cpu, r: u64, w: u32, h: u32) -> (i32, i32, u32, u32) {
    if r == 0 { return (0, 0, w, h); }
    let l = cpu.mem.load32(r) as i32;
    let t = cpu.mem.load32(r + 4) as i32;
    let rr = cpu.mem.load32(r + 8) as i32;
    let b = cpu.mem.load32(r + 12) as i32;
    (l, t, (rr - l).max(0) as u32, (b - t).max(0) as u32)
}

fn surf_blt(cpu: &mut Cpu, this: u64, s: &Surface, dr: u64, src: u64, sr: u64, flags: u32, fx: u64) -> u64 {
    let (dx, dy, dw, dh) = rect_or(cpu, dr, s.w, s.h);
    if flags & 0x400 != 0 { // DDBLT_COLORFILL
        let color = if fx != 0 { cpu.mem.load32(fx + 0x50) } else { 0 };
        let argb = 0xFF00_0000 | color;
        for j in 0..dh as i32 {
            for i in 0..dw as i32 {
                let tx = dx + i; let ty = dy + j;
                if tx >= 0 && ty >= 0 && (tx as u32) < s.w && (ty as u32) < s.h {
                    write_px(&mut cpu.mem, s.addr, s.pitch, tx as u32, ty as u32, s.bpp, s.masks, argb);
                }
            }
        }
        let _ = this;
        return DD_OK;
    }
    if src == 0 { return DD_OK; }
    let ss = match cpu.gfx.surfaces.get(&src) { Some(v) => v.clone(), None => return DDERR_INVALIDOBJECT };
    let (sx, sy, sw, sh) = rect_or(cpu, sr, ss.w, ss.h);
    let keysrc = flags & 0x8000 != 0 && ss.has_ck_src;
    copy_surfaces(cpu, &ss, sx, sy, sw, sh, s, dx, dy, dw as i32, dh as i32, keysrc, ss.ck_src);
    DD_OK
}

/// Copy (with nearest-neighbor scaling + optional source color key) src->dst.
pub fn copy_surfaces(cpu: &mut Cpu, ss: &Surface, sx: i32, sy: i32, sw: u32, sh: u32,
                     ds: &Surface, dx: i32, dy: i32, dw: i32, dh: i32, keysrc: bool, ck: u32) {
    if dw <= 0 || dh <= 0 || sw == 0 || sh == 0 { return; }
    for j in 0..dh {
        for i in 0..dw {
            let tx = dx + i; let ty = dy + j;
            if tx < 0 || ty < 0 || (tx as u32) >= ds.w || (ty as u32) >= ds.h { continue; }
            let px = sx + (i as i64 * sw as i64 / dw as i64) as i32;
            let py = sy + (j as i64 * sh as i64 / dh as i64) as i32;
            if px < 0 || py < 0 || (px as u32) >= ss.w || (py as u32) >= ss.h { continue; }
            let c = read_px(&cpu.mem, ss.addr, ss.pitch, px as u32, py as u32, ss.bpp, ss.masks, ss.palette);
            if keysrc && (c & 0x00FF_FFFF) == (ck & 0x00FF_FFFF) { continue; }
            write_px(&mut cpu.mem, ds.addr, ds.pitch, tx as u32, ty as u32, ds.bpp, ds.masks, c);
        }
    }
}

/// Flip: present the back buffer to the primary surface, then to the display.
fn surf_flip(cpu: &mut Cpu, this: u64, s: &Surface) {
    let back = s.attached.first().copied().unwrap_or(0);
    if back != 0 {
        if let Some(bs) = cpu.gfx.surfaces.get(&back).cloned() {
            copy_surfaces(cpu, &bs, 0, 0, bs.w, bs.h, s, 0, 0, s.w as i32, s.h as i32, false, 0);
        }
    }
    present_primary(cpu);
    let _ = this;
}

/// Push the primary surface's pixels to the live display (if attached).
pub fn present_primary(cpu: &mut Cpu) {
    let prim = cpu.gfx.primary;
    present_surface(cpu, prim);
}

/// Present any guest surface (by COM object addr) to the live display. Shared
/// by DirectDraw Flip and D3D9 Present.
pub fn present_surface(cpu: &mut Cpu, surf: u64) {
    crate::audio::tick(cpu);
    if surf == 0 { return; }
    let s = match cpu.gfx.surfaces.get(&surf) { Some(v) => v.clone(), None => return };
    let disp = match &cpu.display { Some(d) => d.clone(), None => return };
    let n = (s.w as usize) * (s.h as usize);
    let mut rgba = vec![0u8; n * 4];
    // Stage 10: snapshot the surface bytes, then convert row bands across host
    // workers (GuestMemory is !Sync, so workers read the plain snapshot).
    let mut snap = vec![0u8; (s.pitch as usize) * (s.h as usize)];
    for y in 0..s.h {
        let row = cpu.mem.read(s.addr + (y as u64) * (s.pitch as u64), s.pitch as usize);
        let o = (y as usize) * (s.pitch as usize);
        snap[o..o + row.len()].copy_from_slice(&row);
    }
    let pal = if s.bpp == 8 && s.palette != 0 { cpu.mem.read(s.palette, 256 * 4) } else { Vec::new() };
    crate::parallel::convert_to_rgba(&snap, s.w, s.h, s.pitch, s.bpp, s.masks, &pal, &mut rgba);
    let mut d = disp.lock().unwrap();
    if d.width != s.w || d.height != s.h { d.init(s.w, s.h); }
    d.present(&rgba);
    // Optional headless frame cap: SIMORGH_MAX_FRAMES stops the guest cleanly
    // after N presents (used by CI / image capture without a browser).
    if let Ok(v) = std::env::var("SIMORGH_MAX_FRAMES") {
        if let Ok(n) = v.parse::<u64>() {
            if n > 0 && d.frames >= n {
                drop(d);
                cpu.exit_code = Some(0);
                cpu.halted = true;
            }
        }
    }
}

// ---- IDirectDrawPalette methods ----
fn pal_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let p = match cpu.gfx.palettes.get(&this) { Some(v) => v.clone(), None => return DDERR_INVALIDOBJECT };
    match m {
        4 => { // GetEntries(flags, start, count, out)
            let start = ca(cpu, 1) as u32; let count = ca(cpu, 2) as u32; let out = ca(cpu, 3);
            if out != 0 {
                let data = cpu.mem.read(p.addr + (start as u64) * 4, (count as usize) * 4);
                cpu.mem.write(out, &data);
            }
            DD_OK
        }
        6 => { // SetEntries(flags, start, count, entries)
            let start = ca(cpu, 1) as u32; let count = ca(cpu, 2) as u32; let entries = ca(cpu, 3);
            if entries != 0 {
                let data = cpu.mem.read(entries, (count as usize) * 4);
                cpu.mem.write(p.addr + (start as u64) * 4, &data);
            }
            DD_OK
        }
        3 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, 0); } DD_OK } // GetCaps
        _ => DD_OK,
    }
}

// ---- IDirect3D7 methods ----
fn d3d_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        3 => { // EnumDevices(cb, ctx) — report one HAL device
            let cb = ca(cpu, 0); let ctx = ca(cpu, 1);
            if cb != 0 {
                let name = b"Simorgh Software D3D7\0";
                let desc = b"Software rasterizer\0";
                let np = galloc(cpu, name.len() as u64); cpu.mem.write(np, name);
                let dp = galloc(cpu, desc.len() as u64); cpu.mem.write(dp, desc);
                let guidp = galloc(cpu, 16);
                for i in 0..16 { cpu.mem.store8(guidp + i as u64, IID_DEV7[i]); }
                let _ = cpu.call_guest(cb, &[np, dp, guidp, 0, ctx]);
            }
            DD_OK
        }
        4 => { // CreateDevice(rclsid, surface, out)
            let surface = ca(cpu, 1); let out = ca(cpu, 2);
            if cpu.gfx.surfaces.get(&surface).is_none() { return E_INVALIDARG; }
            let dev = crate::d3d7::create_device(cpu, surface);
            if let Some(o) = cpu.gfx.com.get_mut(&dev) { o.aux = surface; }
            if out != 0 { wptr(cpu, out, dev); }
            DD_OK
        }
        _ => DD_OK,
    }
}

/// stdcall arg count (this + params) for a COM thunk, for x86 stack cleanup.
pub fn com_nargs(id: u32) -> u64 {
    let kind = (id - COM_BASE) / 100;
    let m = ((id - COM_BASE) % 100) as usize;
    const DD: [u64; 30] = [2,0,0,0,3,4,3,2,4,4,0,2,1,2,1,1,1,1,1,0,2,5,2,3,2,0,0,2,3,2];
    const SURF: [u64; 49] = [2,0,0,1,1,5,3,5,2,2,3,2,2,1,1,1,2,1,1,2,1,1,1,2,0,4,1,0,1,2,2,1,1,5,1,2,1,1,1,2,4,3,1,1,0,1,1,1,1];
    const PAL: [u64; 7] = [2,0,0,1,4,2,4];
    const D3D: [u64; 8] = [2,0,0,2,3,3,3,0];
    const DEV: [u64; 49] = [2,0,0,1,2,0,0,1,2,1,6,2,2,1,2,1,1,1,2,2,2,2,0,1,1,5,7,1,1,5,7,5,7,5,2,2,3,3,1,1,1,1,2,5,2,2,2,2,3];
    let n = match kind {
        KIND_DD => DD.get(m).copied().unwrap_or(0),
        KIND_SURF => SURF.get(m).copied().unwrap_or(0),
        KIND_PAL => PAL.get(m).copied().unwrap_or(0),
        KIND_D3D => D3D.get(m).copied().unwrap_or(0),
        KIND_DEV => DEV.get(m).copied().unwrap_or(0),
        _ => 0,
    };
    1 + n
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
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + (i as u64) * 4, v as u32); }
        crate::win32::dispatch_thunk(c, id)
    }
    fn com(c: &mut Cpu, kind: u32, m: u32, this: u64, params: &[u64]) -> u64 {
        let mut args = vec![this];
        args.extend_from_slice(params);
        call(c, COM_BASE + kind * 100 + m, &args)
    }
    fn create_dd(c: &mut Cpu) -> u64 {
        let out = 0x4000;
        let r = call(c, crate::win32::TH_DDRAWCREATEEX, &[0, out, 0, 0]);
        assert_eq!(r, DD_OK);
        c.mem.load32(out) as u64
    }
    fn write_guid(c: &mut Cpu, p: u64, g: &[u8; 16]) { for i in 0..16 { c.mem.store8(p + i as u64, g[i]); } }

    #[test]
    fn ddraw_create_qi_refcount() {
        let mut c = tcpu();
        let dd = create_dd(&mut c);
        assert!(c.gfx.com.contains_key(&dd));
        assert_eq!(com(&mut c, KIND_DD, 1, dd, &[]), 2); // AddRef
        assert_eq!(com(&mut c, KIND_DD, 2, dd, &[]), 1); // Release
        write_guid(&mut c, 0x5000, &IID_DD7);
        let out = 0x5100;
        assert_eq!(com(&mut c, KIND_DD, 0, dd, &[0x5000, out]), DD_OK); // QI
        assert_eq!(c.mem.load32(out) as u64, dd);
        // QI for IDirect3D7 creates a new D3D object
        write_guid(&mut c, 0x5200, &IID_D3D7);
        assert_eq!(com(&mut c, KIND_DD, 0, dd, &[0x5200, out]), DD_OK);
        let d3d = c.mem.load32(out) as u64;
        assert_ne!(d3d, dd);
        assert_eq!(c.gfx.com[&d3d].kind, KIND_D3D);
    }

    #[test]
    fn ddraw_surface_lock_blt_flip() {
        let mut c = tcpu();
        let dd = create_dd(&mut c);
        com(&mut c, KIND_DD, 21, dd, &[64, 48, 32, 0, 0]); // SetDisplayMode
        // DDSURFACEDESC2: primary|complex|flip, 1 back buffer
        let d = 0x6000;
        c.mem.w32(d, 124);
        c.mem.w32(d + 4, 0x21);
        c.mem.w32(d + 0x14, 1);
        c.mem.w32(d + 0x68, 0x218);
        let out = 0x6100;
        assert_eq!(com(&mut c, KIND_DD, 6, dd, &[d, out, 0]), DD_OK); // CreateSurface
        let prim = c.mem.load32(out) as u64;
        assert_eq!(c.gfx.primary, prim);
        // GetAttachedSurface(BACKBUFFER)
        c.mem.w32(0x6200, 0x4);
        assert_eq!(com(&mut c, KIND_SURF, 12, prim, &[0x6200, out]), DD_OK);
        let back = c.mem.load32(out) as u64;
        assert_ne!(back, prim);
        // Lock back -> ptr/pitch
        let ld = 0x6300;
        assert_eq!(com(&mut c, KIND_SURF, 25, back, &[0, ld, 0, 0]), DD_OK);
        let ptr = c.mem.load32(ld + 0x24) as u64;
        let pitch = c.mem.load32(ld + 0x10);
        assert_eq!(pitch, 64 * 4);
        c.mem.w32(ptr, 0x0000_00FF); // blue at (0,0)
        com(&mut c, KIND_SURF, 32, back, &[0]); // Unlock
        // Blt COLORFILL red over the whole back buffer
        let fx = 0x6400; c.mem.w32(fx + 0x50, 0x00FF_0000);
        assert_eq!(com(&mut c, KIND_SURF, 5, back, &[0, 0, 0, 0x0100_0400, fx]), DD_OK);
        // Flip -> primary gets red
        assert_eq!(com(&mut c, KIND_SURF, 11, prim, &[0, 1]), DD_OK);
        let ps = c.gfx.surfaces[&prim].clone();
        let px = read_px(&c.mem, ps.addr, ps.pitch, 0, 0, ps.bpp, ps.masks, 0);
        assert_eq!(px & 0xFF0000, 0xFF0000, "Flip did not present red to primary");
        let px2 = read_px(&c.mem, ps.addr, ps.pitch, 63, 47, ps.bpp, ps.masks, 0);
        assert_eq!(px2 & 0xFF0000, 0xFF0000, "Flip corner pixel");
    }

    #[test]
    fn ddraw_palette_roundtrip() {
        let mut c = tcpu();
        let dd = create_dd(&mut c);
        let out = 0x7000;
        assert_eq!(com(&mut c, KIND_DD, 5, dd, &[0x2, 0, out, 0]), DD_OK); // CreatePalette 256
        let pal = c.mem.load32(out) as u64;
        // SetEntries(0, start=0, count=2, entries)
        c.mem.w32(0x7100, 0x0011_2233); // PALETTEENTRY peRed=0x33? bytes LE: 33 22 11 00
        c.mem.w32(0x7104, 0x0044_5566);
        assert_eq!(com(&mut c, KIND_PAL, 6, pal, &[0, 0, 2, 0x7100]), DD_OK);
        assert_eq!(com(&mut c, KIND_PAL, 4, pal, &[0, 0, 2, 0x7200]), DD_OK); // GetEntries
        assert_eq!(c.mem.load32(0x7200), 0x0011_2233);
        assert_eq!(c.mem.load32(0x7204), 0x0044_5566);
    }
}
