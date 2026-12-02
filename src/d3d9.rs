//! Direct3D 9 software implementation (stage 5).
//!
//! `IDirect3D9` + `IDirect3DDevice9` with a fixed-function software pipeline that
//! reuses the proven D3D7 rasterizer core (`crate::d3d7`). Surfaces, textures,
//! vertex/index buffers and the implicit swapchain are modeled as guest COM
//! objects; `Present` blits the back buffer to the live display.
//!
//! COM thunk ids live in a separate range (`COM9_BASE`, stride 200) because
//! `IDirect3DDevice9` has 119 methods (> the 100-slot stride used by DirectDraw).
//!
//! Shader objects (vertex/pixel) are created/stored and their constants kept,
//! but SM2/SM3 bytecode execution is not yet implemented: the pipeline falls
//! back to fixed-function transform + texturing. This is the documented next
//! sub-step (see docs/PLAN-10-STAGES.fa.md, stage 5).

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, Surface, wptr, present_surface};
use crate::gdi::{galloc, read_px, write_px, MASK_XRGB, MASK_ARGB, MASK_565, MASK_555};
use crate::d3d7::{self, Device, TV};

pub const COM9_BASE: u32 = 3000;
pub const COM9_STRIDE: u32 = 200;
// kind9 indices (ComObj.kind stores 9 + index to stay clear of DirectDraw 1..5)
pub const K9_D3D9: u32 = 0;
pub const K9_DEV: u32 = 1;
pub const K9_SURF: u32 = 2;
pub const K9_TEX: u32 = 3;
pub const K9_VB: u32 = 4;
pub const K9_IB: u32 = 5;
pub const K9_SWAP: u32 = 6;

pub const D3D_OK: u64 = 0;
pub const D3DERR_INVALIDCALL: u64 = 0x8876_086C;
pub const E_OUTOFMEMORY: u64 = 0x8007_000E;

const ONE: u32 = 0x3F80_0000;
fn fb(x: u32) -> f32 { f32::from_bits(x) }

// D3D9 render-state / TSS indices match D3D7 for the common set.
const RS_ZENABLE: usize = 7;
const RS_ZWRITEENABLE: usize = 14;
const RS_ZFUNC: usize = 23;
const RS_CULLMODE: usize = 22;
const RS_LIGHTING: usize = 137;
const RS_SHADEMODE: usize = 9;
const RS_FILLMODE: usize = 8;
const RS_SRCBLEND: usize = 19;
const RS_DESTBLEND: usize = 20;
const RS_COLORVERTEX: usize = 141;
const TSS_ADDRESSU: usize = 13;
const TSS_ADDRESSV: usize = 14;
const TSS_MAGFILTER: usize = 16;

#[derive(Clone)]
pub struct Device9 {
    pub core: Device,
    pub d3d9: u64,
    pub backbuffer: u64,
    pub swapchain: u64,
    pub depth: u64,
    pub fvf: u32,
    pub stream: [u64; 4],
    pub stream_off: [u32; 4],
    pub stream_stride: [u32; 4],
    pub indices: u64,
    pub vs: u64,
    pub ps: u64,
    pub vs_cf: Vec<[u32; 4]>,
    pub ps_cf: Vec<[u32; 4]>,
    pub sampler: [[u32; 16]; 8],
    pub windowed: bool,
    pub bb_w: u32, pub bb_h: u32, pub bb_fmt: u32,
}

#[derive(Clone)]
pub struct Buffer9 {
    pub addr: u64,
    pub size: u32,
    pub fvf: u32,
    pub stride: u32,
    pub fmt: u32,
}

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }

fn method_count9(kind9: u32) -> u32 {
    match kind9 { K9_D3D9 => 17, K9_DEV => 119, K9_SURF => 17, K9_TEX => 22,
        K9_VB => 14, K9_IB => 14, K9_SWAP => 10, _ => 3 }
}

pub fn register_com9_thunks(cpu: &mut Cpu) {
    if cpu.gfx.com9_ready { return; }
    for kind9 in 0..7u32 {
        for m in 0..method_count9(kind9) {
            let id = COM9_BASE + kind9 * COM9_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.com9_ready = true;
}

/// Build a guest-visible D3D9 COM object with a vtable of thunks.
pub fn make_com9(cpu: &mut Cpu, kind9: u32, aux: u64) -> u64 {
    register_com9_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count9(kind9) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COM9_BASE + kind9 * COM9_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 9 + kind9, refs: 1, aux });
    obj
}

pub fn com9_nargs(id: u32) -> u64 {
    let kind9 = (id - COM9_BASE) / COM9_STRIDE;
    let m = ((id - COM9_BASE) % COM9_STRIDE) as usize;
    const D3D9: [u64; 17] = [2,0,0,1,0,3,2,4,2,5,6,6,5,4,3,1,6];
    const DEV: [u64; 119] = [2,0,0,0,0,0,1,1,2,1,3,3,1,2,2,0,1,4,4,2,1,3,2,8,9,7,6,6,8,8,4,2,2,2,5,3,6,2,2,1,1,0,0,6,2,2,2,1,1,1,1,2,2,2,2,2,2,2,2,2,0,1,1,1,2,2,3,3,3,3,1,2,2,1,1,1,1,1,0,1,0,3,6,4,8,6,2,1,1,1,1,2,1,1,3,3,3,3,3,3,4,4,2,2,1,1,2,1,1,3,3,3,3,3,3,3,3,1,2];
    const SURF: [u64; 17] = [2,0,0,1,4,3,1,1,0,0,0,2,1,3,0,1,1];
    const TEX: [u64; 22] = [2,0,0,1,4,3,1,1,0,0,0,1,0,0,1,0,0,2,2,4,1,1];
    const VB: [u64; 14] = [2,0,0,1,4,3,1,1,0,0,0,4,0,1];
    const IB: [u64; 14] = [2,0,0,1,4,3,1,1,0,0,0,4,0,1];
    const SWAP: [u64; 10] = [2,0,0,5,1,3,1,1,1,1];
    let n = match kind9 {
        K9_D3D9 => D3D9.get(m).copied().unwrap_or(0),
        K9_DEV => DEV.get(m).copied().unwrap_or(0),
        K9_SURF => SURF.get(m).copied().unwrap_or(0),
        K9_TEX => TEX.get(m).copied().unwrap_or(0),
        K9_VB => VB.get(m).copied().unwrap_or(0),
        K9_IB => IB.get(m).copied().unwrap_or(0),
        K9_SWAP => SWAP.get(m).copied().unwrap_or(0),
        _ => 0,
    };
    1 + n
}

pub fn dispatch_com9(cpu: &mut Cpu, id: u32) -> u64 {
    let kind9 = (id - COM9_BASE) / COM9_STRIDE;
    let m = (id - COM9_BASE) % COM9_STRIDE;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return D3DERR_INVALIDCALL };
    match m {
        0 => { // QueryInterface: this runtime exposes one interface per object.
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; }
            wptr(cpu, ca(cpu, 1), this);
            return D3D_OK;
        }
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } return r as u64; }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 { release9(cpu, this, kind9); }
            return r as u64;
        }
        _ => {}
    }
    match kind9 {
        K9_D3D9 => d3d9_method(cpu, this, m),
        K9_DEV => device9_method(cpu, this, m),
        K9_SURF => surf9_method(cpu, this, m),
        K9_TEX => tex9_method(cpu, this, m),
        K9_VB => buf9_method(cpu, this, m, true),
        K9_IB => buf9_method(cpu, this, m, false),
        K9_SWAP => swap9_method(cpu, this, m),
        _ => D3D_OK,
    }
}

fn release9(cpu: &mut Cpu, this: u64, kind9: u32) {
    match kind9 {
        K9_DEV => { cpu.gfx.devices9.remove(&this); }
        K9_SURF | K9_TEX => { cpu.gfx.surfaces.remove(&this); }
        K9_VB => { cpu.gfx.vb9.remove(&this); }
        K9_IB => { cpu.gfx.ib9.remove(&this); }
        _ => {}
    }
    cpu.gfx.com.remove(&this);
}

/// `d3d9.dll!Direct3DCreate9(SDKVersion)` → IDirect3D9 object.
pub fn create_d3d9(cpu: &mut Cpu) -> u64 { make_com9(cpu, K9_D3D9, 0) }

// ---- pixel format helpers ----
fn fmt_bpp_masks(fmt: u32) -> (u32, (u32, u32, u32, u32)) {
    match fmt {
        21 => (32, MASK_ARGB),   // A8R8G8B8
        22 => (32, MASK_XRGB),   // X8R8G8B8
        23 => (16, MASK_565),    // R5G6B5
        25 => (16, MASK_555),    // A1R5G5B5
        80 => (16, MASK_XRGB),   // D16
        71 | 75 => (32, MASK_XRGB), // D32 / D24S8
        _ => (32, MASK_XRGB),
    }
}

fn create_surface9(cpu: &mut Cpu, w: u32, h: u32, fmt: u32, kind9: u32) -> u64 {
    let (bpp, masks) = fmt_bpp_masks(fmt);
    let pitch = (w * bpp / 8 + 3) & !3;
    let addr = galloc(cpu, (pitch as u64) * (h as u64));
    let obj = make_com9(cpu, kind9, 0);
    let surf = Surface { w, h, bpp, pitch, addr, masks, caps: 0, caps2: 0,
        palette: 0, palette_obj: 0, ck_src: 0, ck_dst: 0,
        has_ck_src: false, has_ck_dst: false, attached: Vec::new(),
        locked: false, is_primary: false };
    cpu.gfx.surfaces.insert(obj, surf);
    obj
}

// ---- IDirect3D9 ----
fn d3d9_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        4 => 1, // GetAdapterCount
        5 => { // GetAdapterIdentifier(adapter, flags, out)
            let out = ca(cpu, 2);
            if out != 0 { for i in 0..(512 / 4) { cpu.mem.w32(out + (i as u64) * 4, 0); } }
            D3D_OK
        }
        6 => 1, // GetAdapterModeCount
        7 => D3DERR_INVALIDCALL, // EnumAdapterModes (index>0)
        8 => { // GetAdapterDisplayMode(adapter, out)
            let out = ca(cpu, 1);
            if out != 0 {
                cpu.mem.w32(out, cpu.gfx.mode_w);
                cpu.mem.w32(out + 4, cpu.gfx.mode_h);
                cpu.mem.w32(out + 8, 60);
                cpu.mem.w32(out + 12, 22); // X8R8G8B8
            }
            D3D_OK
        }
        9 | 10 | 11 | 12 | 13 => D3D_OK, // CheckDevice* → supported
        14 => { // GetDeviceCaps(adapter, devtype, out)
            let out = ca(cpu, 2);
            if out != 0 {
                for i in 0..(0x200 / 4) { cpu.mem.w32(out + (i as u64) * 4, 0); }
                cpu.mem.w32(out + 0x18, 4096); // MaxTextureWidth (approx offset)
                cpu.mem.w32(out + 0x1C, 4096); // MaxTextureHeight
            }
            D3D_OK
        }
        15 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, 0); } 0 } // GetAdapterMonitor
        16 => { // CreateDevice(adapter, devtype, hwnd, behavior, params, out)
            let params = ca(cpu, 4); let out = ca(cpu, 5);
            let dev = create_device9(cpu, this, params);
            if dev == 0 { return D3DERR_INVALIDCALL; }
            if out != 0 { wptr(cpu, out, dev); }
            D3D_OK
        }
        _ => D3D_OK,
    }
}

fn create_device9(cpu: &mut Cpu, d3d9: u64, pp: u64) -> u64 {
    let mut w = if pp != 0 { cpu.mem.load32(pp) } else { 0 };
    let mut h = if pp != 0 { cpu.mem.load32(pp + 4) } else { 0 };
    let fmt = if pp != 0 { cpu.mem.load32(pp + 8) } else { 22 };
    if w == 0 { w = cpu.gfx.mode_w; }
    if h == 0 { h = cpu.gfx.mode_h; }
    let windowed = if pp != 0 { cpu.mem.load32(pp + 32) != 0 } else { true };
    let auto_depth = if pp != 0 { cpu.mem.load32(pp + 36) != 0 } else { false };
    let depth_fmt = if pp != 0 { cpu.mem.load32(pp + 40) } else { 80 };
    let bb = create_surface9(cpu, w, h, if fmt == 0 { 22 } else { fmt }, K9_SURF);
    // Bootstrap the rasterizer core from the proven D3D7 defaults, then detach.
    let tmp = d3d7::create_device(cpu, bb);
    let mut core = match cpu.gfx.devices.remove(&tmp) { Some(d) => d, None => return 0 };
    cpu.gfx.com.remove(&tmp);
    core.target = bb;
    let depth = if auto_depth { create_surface9(cpu, w, h, depth_fmt, K9_SURF) } else { 0 };
    let obj = make_com9(cpu, K9_DEV, bb);
    let swap = make_com9(cpu, K9_SWAP, obj);
    let mut sampler = [[0u32; 16]; 8];
    for s in 0..8 { sampler[s][1] = 1; sampler[s][2] = 1; sampler[s][5] = 1; sampler[s][6] = 1; }
    let dev = Device9 {
        core, d3d9, backbuffer: bb, swapchain: swap, depth,
        fvf: 0, stream: [0; 4], stream_off: [0; 4], stream_stride: [0; 4],
        indices: 0, vs: 0, ps: 0, vs_cf: Vec::new(), ps_cf: Vec::new(),
        sampler, windowed, bb_w: w, bb_h: h, bb_fmt: fmt,
    };
    cpu.gfx.devices9.insert(obj, dev);
    obj
}

// ---- draw helpers (reuse the D3D7 rasterizer) ----
fn prim_vcount(pt: u32, primcount: u32) -> u32 {
    match pt { 4 => primcount * 3, 5 | 6 => primcount + 2, 2 => primcount * 2,
        3 => primcount + 1, 1 => primcount, _ => primcount * 3 }
}

fn fetch_run(cpu: &Cpu, core: &Device, base: u64, stride: u32, fvf: u32, n: u32) -> Vec<TV> {
    let mut v: Vec<TV> = Vec::new();
    let st = if stride == 0 { d3d7::fvf_layout(fvf).0 } else { stride };
    for i in 0..n as u64 { v.push(d3d7::fetch_vertex(cpu, core, base + i * st as u64, fvf)); }
    v
}

fn draw_up(cpu: &mut Cpu, dev: &mut Device9, pt: u32, primcount: u32, data: u64, stride: u32) {
    let fvf = dev.fvf;
    let n = prim_vcount(pt, primcount);
    let tvs = fetch_run(cpu, &dev.core, data, stride, fvf, n);
    d3d7::emit_primitives(cpu, &mut dev.core, pt, &tvs);
}

fn draw_indexed_up(cpu: &mut Cpu, dev: &mut Device9, pt: u32, minindex: u32, numverts: u32,
        primcount: u32, indexdata: u64, indexfmt: u32, vertexdata: u64, stride: u32) {
    let fvf = dev.fvf;
    let tvs = fetch_run(cpu, &dev.core, vertexdata, stride, fvf, numverts);
    let ic = prim_vcount(pt, primcount);
    let isz = if indexfmt == 102 { 4u64 } else { 2 };
    let mut idxs: Vec<usize> = Vec::new();
    for i in 0..ic as u64 {
        let ix = if isz == 4 { cpu.mem.load32(indexdata + i * 4) } else { cpu.mem.load16(indexdata + i * 2) as u32 };
        let rel = ix.wrapping_sub(minindex) as usize;
        idxs.push(if rel < tvs.len() { rel } else { 0 });
    }
    d3d7::emit_indexed(cpu, &mut dev.core, pt, &tvs, &idxs);
}

fn stream_geom(cpu: &Cpu, dev: &Device9) -> Option<(u64, u32, u32)> {
    let vb = cpu.gfx.vb9.get(&dev.stream[0])?;
    let stride = if dev.stream_stride[0] != 0 { dev.stream_stride[0] } else { vb.stride };
    let fvf = if dev.fvf != 0 { dev.fvf } else { vb.fvf };
    Some((vb.addr + dev.stream_off[0] as u64, stride, fvf))
}

fn draw_vb(cpu: &mut Cpu, dev: &mut Device9, pt: u32, start: u32, primcount: u32) {
    let (base, stride, fvf) = match stream_geom(cpu, dev) { Some(g) => g, None => return };
    let n = prim_vcount(pt, primcount);
    let tvs = fetch_run(cpu, &dev.core, base + start as u64 * stride as u64, stride, fvf, n);
    d3d7::emit_primitives(cpu, &mut dev.core, pt, &tvs);
}

fn draw_indexed_vb(cpu: &mut Cpu, dev: &mut Device9, pt: u32, basevertex: u32,
        _minindex: u32, _numverts: u32, startindex: u32, primcount: u32) {
    let (base, stride, fvf) = match stream_geom(cpu, dev) { Some(g) => g, None => return };
    let ib = match cpu.gfx.ib9.get(&dev.indices) { Some(b) => b.clone(), None => return };
    let isz = if ib.fmt == 102 { 4u64 } else { 2 };
    let ic = prim_vcount(pt, primcount);
    let mut cache: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    let mut tvs: Vec<TV> = Vec::new();
    let mut idxs: Vec<usize> = Vec::new();
    for i in 0..ic as u64 {
        let off = ib.addr + (startindex as u64 + i) * isz;
        let ix = if isz == 4 { cpu.mem.load32(off) } else { cpu.mem.load16(off) as u32 };
        let vi = basevertex + ix;
        let slot = match cache.get(&vi) { Some(&s) => s, None => {
            let s = tvs.len();
            tvs.push(d3d7::fetch_vertex(cpu, &dev.core, base + vi as u64 * stride as u64, fvf));
            cache.insert(vi, s); s
        }};
        idxs.push(slot);
    }
    d3d7::emit_indexed(cpu, &mut dev.core, pt, &tvs, &idxs);
}

fn set_target(cpu: &mut Cpu, dev: &mut Device9, surf: u64) {
    dev.core.target = surf;
    let (w, h) = cpu.gfx.surfaces.get(&surf).map(|s| (s.w, s.h)).unwrap_or((dev.core.zb_w, dev.core.zb_h));
    dev.core.vp[2] = w; dev.core.vp[3] = h;
    dev.core.zbuf.clear(); dev.core.zbuf.resize((w as usize) * (h as usize), fb(dev.core.vp[5]));
    dev.core.zb_w = w; dev.core.zb_h = h;
}

// ---- IDirect3DDevice9 ----
fn device9_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let mut dev = match cpu.gfx.devices9.get(&this) { Some(d) => d.clone(), None => return D3DERR_INVALIDCALL };
    match m {
        3 => D3D_OK, // TestCooperativeLevel
        4 => 64 * 1024 * 1024, // GetAvailableTextureMem
        6 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev.d3d9); } D3D_OK } // GetDirect3D
        7 => { let out = ca(cpu, 1); if out != 0 { for i in 0..(0x200 / 4) { cpu.mem.w32(out + (i as u64) * 4, 0); } } D3D_OK } // GetDeviceCaps
        8 => { // GetDisplayMode
            let out = ca(cpu, 1);
            if out != 0 { cpu.mem.w32(out, dev.bb_w); cpu.mem.w32(out + 4, dev.bb_h); cpu.mem.w32(out + 8, 60); cpu.mem.w32(out + 12, 22); }
            D3D_OK
        }
        14 => { let out = ca(cpu, 1); if out != 0 { wptr(cpu, out, dev.swapchain); } D3D_OK } // GetSwapChain
        15 => 1, // GetNumberOfSwapChains
        16 => D3D_OK, // Reset
        17 => { present_surface(cpu, dev.backbuffer); D3D_OK } // Present
        18 => { // GetBackBuffer
            let out = ca(cpu, 3);
            if out != 0 { wptr(cpu, out, dev.backbuffer); if let Some(o) = cpu.gfx.com.get_mut(&dev.backbuffer) { o.refs += 1; } }
            D3D_OK
        }
        23 => { // CreateTexture(w,h,levels,usage,fmt,pool,out,shared)
            let w = ca(cpu, 0) as u32; let h = ca(cpu, 1) as u32; let fmt = ca(cpu, 4) as u32; let out = ca(cpu, 6);
            let t = create_surface9(cpu, w, h, fmt, K9_TEX);
            if out != 0 { wptr(cpu, out, t); }
            D3D_OK
        }
        26 => { // CreateVertexBuffer(length,usage,fvf,pool,out,shared)
            let len = ca(cpu, 0) as u32; let fvf = ca(cpu, 2) as u32; let out = ca(cpu, 4);
            let addr = galloc(cpu, len as u64);
            let obj = make_com9(cpu, K9_VB, 0);
            let stride = d3d7::fvf_layout(fvf).0;
            cpu.gfx.vb9.insert(obj, Buffer9 { addr, size: len, fvf, stride, fmt: 0 });
            if out != 0 { wptr(cpu, out, obj); }
            D3D_OK
        }
        27 => { // CreateIndexBuffer(length,usage,fmt,pool,out,shared)
            let len = ca(cpu, 0) as u32; let fmt = ca(cpu, 2) as u32; let out = ca(cpu, 4);
            let addr = galloc(cpu, len as u64);
            let obj = make_com9(cpu, K9_IB, 0);
            cpu.gfx.ib9.insert(obj, Buffer9 { addr, size: len, fvf: 0, stride: 0, fmt });
            if out != 0 { wptr(cpu, out, obj); }
            D3D_OK
        }
        28 | 29 | 36 => { // CreateRenderTarget / CreateDepthStencilSurface / CreateOffscreenPlainSurface
            let w = ca(cpu, 0) as u32; let h = ca(cpu, 1) as u32; let fmt = ca(cpu, 2) as u32;
            let out = if m == 36 { ca(cpu, 4) } else { ca(cpu, 6) };
            let s = create_surface9(cpu, w, h, fmt, K9_SURF);
            if out != 0 { wptr(cpu, out, s); }
            D3D_OK
        }
        35 => { // ColorFill(surf, rect, color)
            let surf = ca(cpu, 0); let color = ca(cpu, 2) as u32;
            if let Some(s) = cpu.gfx.surfaces.get(&surf).cloned() {
                for y in 0..s.h { for x in 0..s.w {
                    write_px(&mut cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, color);
                }}
            }
            D3D_OK
        }
        37 => { let s = ca(cpu, 1); set_target(cpu, &mut dev, s); cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetRenderTarget
        38 => { let out = ca(cpu, 1); if out != 0 { wptr(cpu, out, dev.core.target); } D3D_OK } // GetRenderTarget
        39 => { dev.depth = ca(cpu, 0); cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetDepthStencilSurface
        40 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev.depth); } D3D_OK } // GetDepthStencilSurface
        41 => { dev.core.in_scene = true; cpu.gfx.devices9.insert(this, dev); D3D_OK } // BeginScene
        42 => { dev.core.in_scene = false; cpu.gfx.devices9.insert(this, dev); D3D_OK } // EndScene
        43 => { // Clear(count,rects,flags,color,z,stencil)
            let count = ca(cpu, 0) as u32; let rects = ca(cpu, 1); let flags = ca(cpu, 2) as u32;
            let color = ca(cpu, 3) as u32; let z = fb(ca(cpu, 4) as u32);
            d3d7::clear(cpu, &mut dev.core, count, rects, flags, color, z);
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        44 | 46 => { // SetTransform / MultiplyTransform
            let ty = ca(cpu, 0) as u32; let mp = ca(cpu, 1);
            let mut mat = [0u32; 16];
            for i in 0..16 { mat[i] = cpu.mem.load32(mp + (i as u64) * 4); }
            let slot = match ty { 256 => 0, 2 => 1, 3 => 2, _ => 3 };
            if slot < 3 {
                let cur = match slot { 0 => dev.core.world, 1 => dev.core.view, _ => dev.core.proj };
                let val = if m == 46 { d3d7::matmul(&cur, &mat) } else { mat };
                match slot { 0 => dev.core.world = val, 1 => dev.core.view = val, _ => dev.core.proj = val };
            }
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        45 => { // GetTransform
            let ty = ca(cpu, 0) as u32; let out = ca(cpu, 1);
            let mat = match ty { 256 => dev.core.world, 2 => dev.core.view, 3 => dev.core.proj, _ => d3d7::identity() };
            if out != 0 { for i in 0..16 { cpu.mem.w32(out + (i as u64) * 4, mat[i]); } }
            D3D_OK
        }
        47 => { let p = ca(cpu, 0); for i in 0..6 { dev.core.vp[i] = cpu.mem.load32(p + (i as u64) * 4); } cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetViewport
        48 => { let out = ca(cpu, 0); if out != 0 { for i in 0..6 { cpu.mem.w32(out + (i as u64) * 4, dev.core.vp[i]); } } D3D_OK } // GetViewport
        49 => { // SetMaterial
            let p = ca(cpu, 0);
            for i in 0..4 { dev.core.mat_diffuse[i] = cpu.mem.load32(p + (i as u64) * 4); }
            for i in 0..4 { dev.core.mat_ambient[i] = cpu.mem.load32(p + 16 + (i as u64) * 4); }
            for i in 0..4 { dev.core.mat_emissive[i] = cpu.mem.load32(p + 48 + (i as u64) * 4); }
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        51 => { // SetLight(idx, light)
            let idx = ca(cpu, 0) as usize; let p = ca(cpu, 1);
            while dev.core.lights.len() <= idx { dev.core.lights.push(d3d7::default_light()); dev.core.light_on.push(false); }
            let mut l = d3d7::default_light();
            l.kind = cpu.mem.load32(p);
            for i in 0..4 { l.diffuse[i] = cpu.mem.load32(p + 4 + (i as u64) * 4); }
            for i in 0..4 { l.ambient[i] = cpu.mem.load32(p + 36 + (i as u64) * 4); }
            for i in 0..3 { l.pos[i] = cpu.mem.load32(p + 52 + (i as u64) * 4); }
            for i in 0..3 { l.dir[i] = cpu.mem.load32(p + 64 + (i as u64) * 4); }
            l.atten0 = cpu.mem.load32(p + 84); l.atten1 = cpu.mem.load32(p + 88); l.atten2 = cpu.mem.load32(p + 92);
            dev.core.lights[idx] = l;
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        53 => { // LightEnable
            let idx = ca(cpu, 0) as usize; let en = ca(cpu, 1) != 0;
            while dev.core.light_on.len() <= idx { dev.core.lights.push(d3d7::default_light()); dev.core.light_on.push(false); }
            dev.core.light_on[idx] = en;
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        57 => { let st = ca(cpu, 0) as usize; let v = ca(cpu, 1) as u32; if st < 256 { dev.core.rs[st] = v; } cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetRenderState
        58 => { let st = ca(cpu, 0) as usize; let out = ca(cpu, 1); if out != 0 { cpu.mem.w32(out, if st < 256 { dev.core.rs[st] } else { 0 }); } D3D_OK } // GetRenderState
        64 => { let stage = ca(cpu, 0) as usize; let out = ca(cpu, 1); if out != 0 { wptr(cpu, out, if stage < 8 { dev.core.textures[stage] } else { 0 }); } D3D_OK } // GetTexture
        65 => { let stage = ca(cpu, 0) as usize; let t = ca(cpu, 1); if stage < 8 { dev.core.textures[stage] = t; } cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetTexture
        66 => { let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let out = ca(cpu, 2); if out != 0 { cpu.mem.w32(out, if stage < 8 && ty < 40 { dev.core.tss[stage][ty] } else { 0 }); } D3D_OK } // GetTextureStageState
        67 => { let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let v = ca(cpu, 2) as u32; if stage < 8 && ty < 40 { dev.core.tss[stage][ty] = v; } cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetTextureStageState
        68 => { let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let out = ca(cpu, 2); if out != 0 { cpu.mem.w32(out, if stage < 8 && ty < 16 { dev.sampler[stage][ty] } else { 0 }); } D3D_OK } // GetSamplerState
        69 => { // SetSamplerState → mirror addressing/filter into the rasterizer TSS
            let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let v = ca(cpu, 2) as u32;
            if stage < 8 && ty < 16 {
                dev.sampler[stage][ty] = v;
                let tss_idx = match ty { 1 => Some(TSS_ADDRESSU), 2 => Some(TSS_ADDRESSV), 5 => Some(TSS_MAGFILTER), _ => None };
                if let Some(ti) = tss_idx { dev.core.tss[stage][ti] = v; }
            }
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        70 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, 1); } D3D_OK } // ValidateDevice
        81 => { let pt = ca(cpu, 0) as u32; let start = ca(cpu, 1) as u32; let pc = ca(cpu, 2) as u32; draw_vb(cpu, &mut dev, pt, start, pc); cpu.gfx.devices9.insert(this, dev); D3D_OK } // DrawPrimitive
        82 => { // DrawIndexedPrimitive(pt,basevertex,minindex,numverts,startindex,primcount)
            let pt = ca(cpu, 0) as u32; let bv = ca(cpu, 1) as u32; let mi = ca(cpu, 2) as u32;
            let nv = ca(cpu, 3) as u32; let si = ca(cpu, 4) as u32; let pc = ca(cpu, 5) as u32;
            draw_indexed_vb(cpu, &mut dev, pt, bv, mi, nv, si, pc);
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        83 => { let pt = ca(cpu, 0) as u32; let pc = ca(cpu, 1) as u32; let data = ca(cpu, 2); let stride = ca(cpu, 3) as u32; draw_up(cpu, &mut dev, pt, pc, data, stride); cpu.gfx.devices9.insert(this, dev); D3D_OK } // DrawPrimitiveUP
        84 => { // DrawIndexedPrimitiveUP(pt,minindex,numverts,primcount,indexdata,indexfmt,vertexdata,stride)
            let pt = ca(cpu, 0) as u32; let mi = ca(cpu, 1) as u32; let nv = ca(cpu, 2) as u32;
            let pc = ca(cpu, 3) as u32; let id = ca(cpu, 4); let ifmt = ca(cpu, 5) as u32;
            let vd = ca(cpu, 6); let stride = ca(cpu, 7) as u32;
            draw_indexed_up(cpu, &mut dev, pt, mi, nv, pc, id, ifmt, vd, stride);
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        89 => { dev.fvf = ca(cpu, 0) as u32; dev.stream_stride[0] = d3d7::fvf_layout(dev.fvf).0; cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetFVF
        90 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, dev.fvf); } D3D_OK } // GetFVF
        91 | 106 => { // CreateVertexShader / CreatePixelShader(bytecode, out)
            let bc = ca(cpu, 0); let out = ca(cpu, 1);
            let mut words: Vec<u32> = Vec::new();
            if bc != 0 {
                let mut i = 0u64;
                loop {
                    let w = cpu.mem.load32(bc + i * 4);
                    words.push(w);
                    if w == 0x0000_FFFF { break; } // end token
                    i += 1; if i > 4096 { break; }
                }
            }
            let handle = galloc(cpu, 8);
            cpu.gfx.shaders9.insert(handle, words);
            if out != 0 { wptr(cpu, out, handle); }
            D3D_OK
        }
        92 => { dev.vs = ca(cpu, 0); cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetVertexShader
        93 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev.vs); } D3D_OK } // GetVertexShader
        107 => { dev.ps = ca(cpu, 0); cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetPixelShader
        108 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev.ps); } D3D_OK } // GetPixelShader
        94 | 109 => { // SetVertex/PixelShaderConstantF(start, data, count)
            let start = ca(cpu, 0) as usize; let data = ca(cpu, 1); let count = ca(cpu, 2) as usize;
            let vecs = if m == 94 { &mut dev.vs_cf } else { &mut dev.ps_cf };
            while vecs.len() < start + count { vecs.push([0; 4]); }
            for i in 0..count { for j in 0..4 { vecs[start + i][j] = cpu.mem.load32(data + ((i * 4 + j) as u64) * 4); } }
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        100 => { // SetStreamSource(idx, vb, offset, stride)
            let idx = ca(cpu, 0) as usize; let vb = ca(cpu, 1); let off = ca(cpu, 2) as u32; let stride = ca(cpu, 3) as u32;
            if idx < 4 { dev.stream[idx] = vb; dev.stream_off[idx] = off; dev.stream_stride[idx] = stride; }
            cpu.gfx.devices9.insert(this, dev); D3D_OK
        }
        104 => { dev.indices = ca(cpu, 0); cpu.gfx.devices9.insert(this, dev); D3D_OK } // SetIndices
        105 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev.indices); } D3D_OK } // GetIndices
        _ => D3D_OK,
    }
}

// ---- IDirect3DSurface9 ----
fn surf9_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let s = match cpu.gfx.surfaces.get(&this) { Some(v) => v.clone(), None => return D3DERR_INVALIDCALL };
    match m {
        3 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, 0); } D3D_OK } // GetDevice
        10 => 1, // GetType = D3DRTYPE_SURFACE
        12 => { // GetDesc(out)
            let out = ca(cpu, 0);
            if out != 0 {
                cpu.mem.w32(out, 22); cpu.mem.w32(out + 4, 1); cpu.mem.w32(out + 8, 0);
                cpu.mem.w32(out + 12, 0); cpu.mem.w32(out + 16, 0); cpu.mem.w32(out + 20, 0);
                cpu.mem.w32(out + 24, s.w); cpu.mem.w32(out + 28, s.h);
            }
            D3D_OK
        }
        13 => { // LockRect(rect, out, flags)
            let out = ca(cpu, 1);
            if out != 0 { cpu.mem.w32(out, s.pitch); wptr(cpu, out + 4, s.addr); }
            if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.locked = true; }
            D3D_OK
        }
        14 => { if let Some(p) = cpu.gfx.surfaces.get_mut(&this) { p.locked = false; } D3D_OK } // UnlockRect
        15 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, 0); } D3D_OK } // GetDC
        16 => D3D_OK, // ReleaseDC
        _ => D3D_OK,
    }
}

// ---- IDirect3DTexture9 ----
fn tex9_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let s = match cpu.gfx.surfaces.get(&this) { Some(v) => v.clone(), None => return D3DERR_INVALIDCALL };
    match m {
        10 => 3, // GetType = D3DRTYPE_TEXTURE
        13 => 1, // GetLevelCount
        17 => { // GetLevelDesc(level, out)
            let out = ca(cpu, 1);
            if out != 0 {
                cpu.mem.w32(out, 22); cpu.mem.w32(out + 4, 3); cpu.mem.w32(out + 8, 0);
                cpu.mem.w32(out + 12, 0); cpu.mem.w32(out + 16, 0); cpu.mem.w32(out + 20, 0);
                cpu.mem.w32(out + 24, s.w); cpu.mem.w32(out + 28, s.h);
            }
            D3D_OK
        }
        18 => { // GetSurfaceLevel(level, out) → a SURF9 sharing the level-0 pixels
            let out = ca(cpu, 1);
            let surf = make_com9(cpu, K9_SURF, this);
            cpu.gfx.surfaces.insert(surf, s.clone());
            if out != 0 { wptr(cpu, out, surf); }
            D3D_OK
        }
        19 => { // LockRect(level, rect, out, flags)
            let out = ca(cpu, 2);
            if out != 0 { cpu.mem.w32(out, s.pitch); wptr(cpu, out + 4, s.addr); }
            D3D_OK
        }
        20 | 21 => D3D_OK, // UnlockRect / AddDirtyRect
        _ => D3D_OK,
    }
}

// ---- IDirect3DVertexBuffer9 / IDirect3DIndexBuffer9 ----
fn buf9_method(cpu: &mut Cpu, this: u64, m: u32, is_vb: bool) -> u64 {
    let b = if is_vb { cpu.gfx.vb9.get(&this).cloned() } else { cpu.gfx.ib9.get(&this).cloned() };
    let b = match b { Some(v) => v, None => return D3DERR_INVALIDCALL };
    match m {
        10 => if is_vb { 6 } else { 7 }, // GetType
        11 => { // Lock(offset, size, out, flags)
            let off = ca(cpu, 0); let out = ca(cpu, 2);
            if out != 0 { wptr(cpu, out, b.addr + off); }
            D3D_OK
        }
        12 => D3D_OK, // Unlock
        13 => { // GetDesc(out)
            let out = ca(cpu, 0);
            if out != 0 {
                cpu.mem.w32(out, 0); cpu.mem.w32(out + 4, if is_vb { 6 } else { 7 });
                cpu.mem.w32(out + 8, 0); cpu.mem.w32(out + 12, 0); cpu.mem.w32(out + 16, b.size);
                if is_vb { cpu.mem.w32(out + 20, b.fvf); }
            }
            D3D_OK
        }
        _ => D3D_OK,
    }
}

// ---- IDirect3DSwapChain9 ----
fn swap9_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let dev_obj = match cpu.gfx.com.get(&this) { Some(o) => o.aux, None => return D3DERR_INVALIDCALL };
    let dev = match cpu.gfx.devices9.get(&dev_obj) { Some(d) => d.clone(), None => return D3DERR_INVALIDCALL };
    match m {
        3 => { present_surface(cpu, dev.backbuffer); D3D_OK } // Present
        5 => { let out = ca(cpu, 2); if out != 0 { wptr(cpu, out, dev.backbuffer); } D3D_OK } // GetBackBuffer
        7 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, dev.bb_w); cpu.mem.w32(out + 4, dev.bb_h); cpu.mem.w32(out + 8, 60); cpu.mem.w32(out + 12, 22); } D3D_OK } // GetDisplayMode
        8 => { let out = ca(cpu, 0); if out != 0 { wptr(cpu, out, dev_obj); } D3D_OK } // GetDevice
        _ => D3D_OK,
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
        c.gfx.mode_w = 64; c.gfx.mode_h = 64;
        c
    }
    fn call(c: &mut Cpu, id: u32, args: &[u64]) -> u64 {
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + (i as u64) * 4, v as u32); }
        crate::win32::dispatch_thunk(c, id)
    }
    fn com9(c: &mut Cpu, kind9: u32, m: u32, this: u64, params: &[u64]) -> u64 {
        let mut args = vec![this];
        args.extend_from_slice(params);
        call(c, COM9_BASE + kind9 * COM9_STRIDE + m, &args)
    }
    fn make_device(c: &mut Cpu) -> u64 {
        let d3d9 = create_d3d9(c);
        // present params at 0x5000: 64x64, X8R8G8B8, windowed
        c.mem.w32(0x5000, 64); c.mem.w32(0x5004, 64); c.mem.w32(0x5008, 22);
        c.mem.w32(0x5020, 1); // Windowed
        let out = com9(c, K9_D3D9, 16, d3d9, &[0, 1, 0, 0x20, 0x5000, 0x5100]);
        assert_eq!(out, D3D_OK);
        c.mem.load32(0x5100) as u64
    }

    #[test]
    fn d3d9_create_device_and_qi() {
        let mut c = tcpu();
        let d3d9 = create_d3d9(&mut c);
        assert!(d3d9 != 0);
        // QueryInterface returns self and bumps the refcount.
        let r = com9(&mut c, K9_D3D9, 0, d3d9, &[0, 0x5500]);
        assert_eq!(r, D3D_OK);
        assert_eq!(c.mem.load32(0x5500) as u64, d3d9);
        assert_eq!(c.gfx.com.get(&d3d9).unwrap().refs, 2);
        // GetAdapterCount == 1
        assert_eq!(com9(&mut c, K9_D3D9, 4, d3d9, &[]), 1);
        // CreateDevice produces a device with a 64x64 back buffer.
        let dev = make_device(&mut c);
        let bb = c.gfx.devices9.get(&dev).unwrap().backbuffer;
        let s = c.gfx.surfaces.get(&bb).unwrap();
        assert_eq!((s.w, s.h), (64, 64));
    }

    #[test]
    fn d3d9_clear_and_present_pixel() {
        let mut c = tcpu();
        let dev = make_device(&mut c);
        com9(&mut c, K9_DEV, 41, dev, &[]); // BeginScene
        // Clear target to red (0x00FF0000), z=1
        com9(&mut c, K9_DEV, 43, dev, &[0, 0, 1, 0x00FF_0000, ONE as u64, 0]);
        com9(&mut c, K9_DEV, 42, dev, &[]); // EndScene
        let bb = c.gfx.devices9.get(&dev).unwrap().backbuffer;
        let s = c.gfx.surfaces.get(&bb).unwrap();
        let px = read_px(&c.mem, s.addr, s.pitch, 10, 10, s.bpp, s.masks, 0);
        assert_eq!(px & 0x00FF_FFFF, 0x00FF_0000, "Clear must fill the back buffer");
    }

    #[test]
    fn d3d9_drawprimitiveup_rhw_triangle() {
        let mut c = tcpu();
        let dev = make_device(&mut c);
        com9(&mut c, K9_DEV, 41, dev, &[]);
        com9(&mut c, K9_DEV, 43, dev, &[0, 0, 1, 0, ONE as u64, 0]); // clear black
        com9(&mut c, K9_DEV, 57, dev, &[RS_CULLMODE as u64, 1]); // CULL_NONE
        com9(&mut c, K9_DEV, 57, dev, &[RS_LIGHTING as u64, 0]);
        com9(&mut c, K9_DEV, 89, dev, &[0x44]); // FVF XYZRHW|DIFFUSE
        // triangle (10,10)-(50,10)-(10,50), white, rhw=1
        let v = 0x6000u64;
        let pts = [(0x4120_0000u32, 0x4120_0000u32), (0x4248_0000, 0x4120_0000), (0x4120_0000, 0x4248_0000)]; // 10.0, 50.0
        for i in 0..3 {
            let b = v + (i as u64) * 20;
            c.mem.w32(b, pts[i].0); c.mem.w32(b + 4, pts[i].1);
            c.mem.w32(b + 8, 0); c.mem.w32(b + 12, ONE); c.mem.w32(b + 16, 0xFFFF_FFFF);
        }
        com9(&mut c, K9_DEV, 83, dev, &[4, 1, v, 20]); // DrawPrimitiveUP list, 1 tri
        let bb = c.gfx.devices9.get(&dev).unwrap().backbuffer;
        let s = c.gfx.surfaces.get(&bb).unwrap();
        let inside = read_px(&c.mem, s.addr, s.pitch, 20, 20, s.bpp, s.masks, 0);
        let outside = read_px(&c.mem, s.addr, s.pitch, 60, 60, s.bpp, s.masks, 0);
        assert_eq!(inside & 0x00FF_FFFF, 0x00FF_FFFF, "triangle interior must be white");
        assert_eq!(outside & 0x00FF_FFFF, 0, "triangle exterior must stay black");
    }

    #[test]
    fn d3d9_vertexbuffer_draw() {
        let mut c = tcpu();
        let dev = make_device(&mut c);
        com9(&mut c, K9_DEV, 41, dev, &[]);
        com9(&mut c, K9_DEV, 43, dev, &[0, 0, 1, 0, ONE as u64, 0]);
        com9(&mut c, K9_DEV, 57, dev, &[RS_CULLMODE as u64, 1]);
        com9(&mut c, K9_DEV, 57, dev, &[RS_LIGHTING as u64, 0]);
        // CreateVertexBuffer(3*20, usage, FVF XYZRHW|DIFFUSE, pool, out)
        com9(&mut c, K9_DEV, 26, dev, &[60, 0, 0x44, 0, 0x5200, 0]);
        let vb = c.mem.load32(0x5200) as u64;
        // Lock(0,60,out,0) → fill verts
        com9(&mut c, K9_VB, 11, vb, &[0, 60, 0x5300, 0]);
        let p = c.mem.load32(0x5300) as u64;
        let pts = [(0x4120_0000u32, 0x4120_0000u32), (0x4248_0000, 0x4120_0000), (0x4120_0000, 0x4248_0000)]; // 10.0, 50.0
        for i in 0..3 {
            let b = p + (i as u64) * 20;
            c.mem.w32(b, pts[i].0); c.mem.w32(b + 4, pts[i].1);
            c.mem.w32(b + 8, 0); c.mem.w32(b + 12, ONE); c.mem.w32(b + 16, 0xFF00_FF00);
        }
        com9(&mut c, K9_VB, 12, vb, &[]); // Unlock
        com9(&mut c, K9_DEV, 100, dev, &[0, vb, 0, 20]); // SetStreamSource
        com9(&mut c, K9_DEV, 89, dev, &[0x44]); // SetFVF
        com9(&mut c, K9_DEV, 81, dev, &[4, 0, 1]); // DrawPrimitive
        let bb = c.gfx.devices9.get(&dev).unwrap().backbuffer;
        let s = c.gfx.surfaces.get(&bb).unwrap();
        let px = read_px(&c.mem, s.addr, s.pitch, 20, 20, s.bpp, s.masks, 0);
        assert_eq!(px & 0x00FF_FFFF, 0x0000_FF00, "VB triangle interior must be green");
    }

    #[test]
    fn d3d9_texture_stage_and_sampler() {
        let mut c = tcpu();
        let dev = make_device(&mut c);
        // CreateTexture(16,16,1,0,A8R8G8B8,pool,out)
        com9(&mut c, K9_DEV, 23, dev, &[16, 16, 1, 0, 21, 0, 0x5400, 0]);
        let tex = c.mem.load32(0x5400) as u64;
        com9(&mut c, K9_DEV, 65, dev, &[0, tex]); // SetTexture
        com9(&mut c, K9_DEV, 67, dev, &[0, 1, 4]); // COLOROP MODULATE
        com9(&mut c, K9_DEV, 69, dev, &[0, 5, 2]); // SetSamplerState MAGFILTER=LINEAR
        let d = c.gfx.devices9.get(&dev).unwrap();
        assert_eq!(d.core.textures[0], tex);
        assert_eq!(d.core.tss[0][1], 4);
        assert_eq!(d.core.tss[0][TSS_MAGFILTER], 2, "sampler MAGFILTER must mirror into TSS");
    }

    #[test]
    fn d3d9_transform_world_256() {
        let mut c = tcpu();
        let dev = make_device(&mut c);
        let m = 0x6000u64;
        for i in 0..16 { c.mem.w32(m + (i as u64) * 4, if i % 5 == 0 { ONE } else { 0 }); }
        com9(&mut c, K9_DEV, 44, dev, &[256, m]); // SetTransform(WORLD)
        let d = c.gfx.devices9.get(&dev).unwrap();
        assert_eq!(d.core.world[0], ONE);
        assert_eq!(d.core.world[5], ONE);
    }
}
