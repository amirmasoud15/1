//! DXGI 1.0–1.2 object model (stage 17).
//!
//! Games from 2009 onward create their device through DXGI rather than through
//! Direct3D itself: `CreateDXGIFactory1` → `EnumAdapters1` → `EnumOutputs` →
//! `CreateSwapChainForHwnd`. This module models that whole chain plus the
//! swapchain back buffers, which are real D3D11 `Texture2D` objects so a
//! `Present` blits actual rendered pixels to the display.
//!
//! COM thunk ids use `COMX_BASE` (stride 100); `ComObj.kind = 60 + kindx`.
//! Vtable order comes from the published `dxgi.idl` / `dxgi1_2.idl`.
//!
//! Honest limits: one software adapter and one output, no exclusive fullscreen
//! (the request is accepted and reported as windowed), no stereo, no frame
//! statistics beyond counters, and `IDXGIOutputDuplication` is not implemented.

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, wptr};
use crate::gdi::galloc;
use crate::d3d11::{self, S_OK, E_INVALIDARG, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_INVALID_CALL};

pub const COMX_BASE: u32 = 7200;
pub const COMX_STRIDE: u32 = 100;

pub const KX_FACTORY: u32 = 0;   // IDXGIFactory2, 25 methods
pub const KX_ADAPTER: u32 = 1;   // IDXGIAdapter1, 11
pub const KX_OUTPUT: u32 = 2;    // IDXGIOutput1, 23
pub const KX_SWAP: u32 = 3;      // IDXGISwapChain1, 29
pub const KX_DEVICE: u32 = 4;    // IDXGIDevice1, 14
pub const KX_COUNT: u32 = 5;

pub const DXGI_ERROR_DEVICE_REMOVED: u64 = 0x887A_0005;
pub const DXGI_STATUS_OCCLUDED: u64 = 0x087A_0001;

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }
/// Plain export: parameter `n` is argument `n` (no `this`).
fn pa(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, n as u64) }
fn tb(x: f32) -> u32 { x.to_bits() }

#[derive(Clone)]
pub struct SwapChain {
    pub factory: u64,
    pub device: u64,       // IDXGIDevice
    pub d3d_device: u64,   // ID3D11Device
    pub hwnd: u64,
    pub buffers: Vec<u64>,
    pub cur: u32,
    pub w: u32,
    pub h: u32,
    pub fmt: u32,
    pub windowed: bool,
    pub flags: u32,
    pub swap_effect: u32,
    pub presents: u64,
    pub sample_count: u32,
    pub sample_quality: u32,
}

fn method_countx(k: u32) -> u32 {
    match k {
        KX_FACTORY => 25, KX_ADAPTER => 11, KX_OUTPUT => 23,
        KX_SWAP => 29, KX_DEVICE => 14, _ => 3,
    }
}

pub fn register_comx_thunks(cpu: &mut Cpu) {
    if cpu.gfx.comx_ready { return; }
    for k in 0..KX_COUNT {
        for m in 0..method_countx(k) {
            let id = COMX_BASE + k * COMX_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.comx_ready = true;
}

pub fn make_comx(cpu: &mut Cpu, k: u32, aux: u64) -> u64 {
    register_comx_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_countx(k) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COMX_BASE + k * COMX_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 60 + k, refs: 1, aux });
    obj
}

pub fn comx_nargs(id: u32) -> u64 {
    let k = (id - COMX_BASE) / COMX_STRIDE;
    let m = ((id - COMX_BASE) % COMX_STRIDE) as usize;
    // IDXGIObject prefix: QI, AddRef, Release, SetPrivateData,
    // SetPrivateDataInterface, GetPrivateData, GetParent
    const FACTORY: [u64; 25] = [2,0,0, 3,2,3,2, 2,2,1,3,1, 0,0,
        /*14*/0, /*15 CreateSwapChainForHwnd*/6, /*16*/5, /*17*/2,
        /*18*/3, /*19*/3, /*20*/1, /*21*/3, /*22*/3, /*23*/1, /*24*/4];
    const ADAPTER: [u64; 11] = [2,0,0, 3,2,3,2, 2,1,2, 1];
    const OUTPUT: [u64; 23] = [2,0,0, 3,2,3,2,
        /*7 GetDesc*/1, /*8 GetDisplayModeList*/4, /*9 FindClosestMatchingMode*/3,
        /*10 WaitForVBlank*/0, /*11 TakeOwnership*/1, /*12 ReleaseOwnership*/0,
        /*13 GetGammaControlCapabilities*/1, /*14 SetGammaControl*/1, /*15 GetGammaControl*/1,
        /*16 SetDisplaySurface*/1, /*17 GetDisplaySurfaceData*/1, /*18 GetFrameStatistics*/1,
        /*19 GetDisplayModeList1*/4, /*20 FindClosestMatchingMode1*/3,
        /*21 GetDisplaySurfaceData1*/1, /*22 DuplicateOutput*/2];
    const SWAP: [u64; 29] = [2,0,0, 3,2,3,2, /*7 GetDevice*/1,
        /*8 Present*/2, /*9 GetBuffer*/3, /*10 SetFullscreenState*/2, /*11 GetFullscreenState*/2,
        /*12 GetDesc*/1, /*13 ResizeBuffers*/5, /*14 ResizeTarget*/1, /*15 GetContainingOutput*/1,
        /*16 GetFrameStatistics*/1, /*17 GetLastPresentCount*/1,
        /*18 GetDesc1*/1, /*19 GetFullscreenDesc*/1, /*20 GetHwnd*/1, /*21 GetCoreWindow*/2,
        /*22 Present1*/3, /*23 IsTemporaryMonoSupported*/0, /*24 GetRestrictToOutput*/1,
        /*25 SetBackgroundColor*/1, /*26 GetBackgroundColor*/1, /*27 SetRotation*/1, /*28 GetRotation*/1];
    const DEVICE: [u64; 14] = [2,0,0, 3,2,3,2, /*7 GetAdapter*/1, /*8 CreateSurface*/4,
        /*9 QueryResourceResidency*/3, /*10 SetGPUThreadPriority*/1, /*11 GetGPUThreadPriority*/1,
        /*12 SetMaximumFrameLatency*/1, /*13 GetMaximumFrameLatency*/1];
    let n = match k {
        KX_FACTORY => FACTORY.get(m).copied().unwrap_or(0),
        KX_ADAPTER => ADAPTER.get(m).copied().unwrap_or(0),
        KX_OUTPUT => OUTPUT.get(m).copied().unwrap_or(0),
        KX_SWAP => SWAP.get(m).copied().unwrap_or(0),
        KX_DEVICE => DEVICE.get(m).copied().unwrap_or(0),
        _ => 0,
    };
    1 + n
}

pub fn dispatch_comx(cpu: &mut Cpu, id: u32) -> u64 {
    let k = (id - COMX_BASE) / COMX_STRIDE;
    let m = (id - COMX_BASE) % COMX_STRIDE;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return E_INVALIDARG };
    match m {
        0 => {
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; }
            wptr(cpu, ca(cpu, 1), this);
            S_OK
        }
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } r as u64 }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 {
                if k == KX_SWAP { cpu.gfx.swapchains.remove(&this); cpu.gfx.swap_rtvs.remove(&this); }
                cpu.gfx.com.remove(&this);
            }
            r as u64
        }
        3 | 4 => S_OK,                     // SetPrivateData / SetPrivateDataInterface
        5 => DXGI_ERROR_NOT_FOUND,         // GetPrivateData
        6 => { // GetParent(riid, out) — the factory for adapters/outputs/swapchains
            let out = ca(cpu, 1);
            let parent = match k {
                KX_SWAP => cpu.gfx.swapchains.get(&this).map(|s| s.factory).unwrap_or(0),
                _ => obj.aux,
            };
            if parent != 0 { if let Some(o) = cpu.gfx.com.get_mut(&parent) { o.refs += 1; } }
            wptr(cpu, out, parent);
            if parent == 0 { DXGI_ERROR_NOT_FOUND } else { S_OK }
        }
        _ => match k {
            KX_FACTORY => factory_method(cpu, this, m),
            KX_ADAPTER => adapter_method(cpu, this, m),
            KX_OUTPUT => output_method(cpu, this, m),
            KX_SWAP => swap_method(cpu, this, m),
            KX_DEVICE => device_method(cpu, this, m),
            _ => S_OK,
        },
    }
}

// ---------------------------------------------------------------------------
// factories / adapters / outputs
// ---------------------------------------------------------------------------

pub fn create_factory(cpu: &mut Cpu) -> u64 { make_comx(cpu, KX_FACTORY, 0) }

/// `dxgi.dll!CreateDXGIFactory` / `CreateDXGIFactory1`
pub fn create_dxgi_factory(cpu: &mut Cpu) -> u64 {
    let out = pa(cpu, 1);
    let f = create_factory(cpu);
    wptr(cpu, out, f);
    S_OK
}

/// `dxgi.dll!CreateDXGIFactory2(flags, riid, out)`
pub fn create_dxgi_factory2(cpu: &mut Cpu) -> u64 {
    let out = pa(cpu, 2);
    let f = create_factory(cpu);
    wptr(cpu, out, f);
    S_OK
}

fn write_wstr(cpu: &mut Cpu, addr: u64, s: &str, max_chars: usize) {
    let mut i = 0usize;
    for u in s.encode_utf16() {
        if i + 1 >= max_chars { break; }
        cpu.mem.w16(addr + (i as u64) * 2, u);
        i += 1;
    }
    cpu.mem.w16(addr + (i as u64) * 2, 0);
    for k in (i + 1)..max_chars { cpu.mem.w16(addr + (k as u64) * 2, 0); }
}

/// DXGI_ADAPTER_DESC / DESC1. `desc1` appends the Flags field.
fn write_adapter_desc(cpu: &mut Cpu, out: u64, desc1: bool) {
    let p64 = cpu.mode != 32;
    write_wstr(cpu, out, "Simorgh Software Renderer", 128);
    cpu.mem.w32(out + 256, 0x1414);          // VendorId
    cpu.mem.w32(out + 260, 0x0001);          // DeviceId
    cpu.mem.w32(out + 264, 0);               // SubSysId
    cpu.mem.w32(out + 268, 0);               // Revision
    let (mem_off, luid_off) = if p64 { (272u64, 296u64) } else { (272, 284) };
    let vram: u64 = 512 * 1024 * 1024;
    if p64 {
        cpu.mem.w64(out + mem_off, vram);
        cpu.mem.w64(out + mem_off + 8, 0);
        cpu.mem.w64(out + mem_off + 16, vram);
    } else {
        cpu.mem.w32(out + mem_off, vram as u32);
        cpu.mem.w32(out + mem_off + 4, 0);
        cpu.mem.w32(out + mem_off + 8, vram as u32);
    }
    cpu.mem.w32(out + luid_off, 1);
    cpu.mem.w32(out + luid_off + 4, 0);
    if desc1 { cpu.mem.w32(out + luid_off + 8, 2); } // DXGI_ADAPTER_FLAG_SOFTWARE
}

fn write_output_desc(cpu: &mut Cpu, out: u64) {
    let p64 = cpu.mode != 32;
    write_wstr(cpu, out, "\\\\.\\DISPLAY1", 32);
    let w = cpu.gfx.mode_w; let h = cpu.gfx.mode_h;
    cpu.mem.w32(out + 64, 0); cpu.mem.w32(out + 68, 0);
    cpu.mem.w32(out + 72, w); cpu.mem.w32(out + 76, h);
    cpu.mem.w32(out + 80, 1);   // AttachedToDesktop
    cpu.mem.w32(out + 84, 1);   // DXGI_MODE_ROTATION_IDENTITY
    let mon = if p64 { 88u64 } else { 88 };
    let hmon = if cpu.gfx.primary != 0 { 0x0001_0001u64 } else { 0x0001_0001 };
    wptr(cpu, out + mon, hmon);
}

fn write_mode_desc(cpu: &mut Cpu, out: u64, w: u32, h: u32, fmt: u32) {
    cpu.mem.w32(out, w); cpu.mem.w32(out + 4, h);
    cpu.mem.w32(out + 8, 60); cpu.mem.w32(out + 12, 1); // 60/1 Hz
    cpu.mem.w32(out + 16, fmt);
    cpu.mem.w32(out + 20, 1); // DXGI_MODE_SCANLINE_ORDER_PROGRESSIVE
    cpu.mem.w32(out + 24, 0); // DXGI_MODE_SCALING_UNSPECIFIED
}

fn factory_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        7 => { // EnumAdapters(index, out)
            let idx = ca(cpu, 0) as u32; let out = ca(cpu, 1);
            if idx > 0 { wptr(cpu, out, 0); return DXGI_ERROR_NOT_FOUND; }
            let a = make_comx(cpu, KX_ADAPTER, this);
            wptr(cpu, out, a);
            S_OK
        }
        12 => { // EnumAdapters1
            let idx = ca(cpu, 0) as u32; let out = ca(cpu, 1);
            if idx > 0 { wptr(cpu, out, 0); return DXGI_ERROR_NOT_FOUND; }
            let a = make_comx(cpu, KX_ADAPTER, this);
            wptr(cpu, out, a);
            S_OK
        }
        13 => 1, // IsCurrent
        14 => 0, // IsWindowedStereoEnabled
        8 => S_OK, // MakeWindowAssociation
        9 => { wptr(cpu, ca(cpu, 0), 0); S_OK } // GetWindowAssociation
        10 => { // CreateSwapChain(device, desc, out)
            let dev = ca(cpu, 0); let desc = ca(cpu, 1); let out = ca(cpu, 2);
            let s = create_swapchain_from_desc(cpu, this, dev, desc);
            wptr(cpu, out, s);
            S_OK
        }
        15 => { // CreateSwapChainForHwnd(device, hwnd, desc1, fullscreen, restrict, out)
            let dev = ca(cpu, 0); let hwnd = ca(cpu, 1); let d = ca(cpu, 2); let out = ca(cpu, 5);
            let s = create_swapchain_desc1(cpu, this, dev, hwnd, d);
            wptr(cpu, out, s);
            S_OK
        }
        11 => { // CreateSoftwareAdapter(module, out)
            let a = make_comx(cpu, KX_ADAPTER, this);
            wptr(cpu, ca(cpu, 1), a);
            S_OK
        }
        16 => { // CreateSwapChainForCoreWindow(device, window, desc, restrict, out)
            let s = create_swapchain_desc1(cpu, this, ca(cpu, 0), 0, ca(cpu, 2));
            wptr(cpu, ca(cpu, 4), s);
            S_OK
        }
        24 => { // CreateSwapChainForComposition(device, desc, restrict, out)
            let s = create_swapchain_desc1(cpu, this, ca(cpu, 0), 0, ca(cpu, 1));
            wptr(cpu, ca(cpu, 3), s);
            S_OK
        }
        _ => S_OK,
    }
}

fn adapter_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        7 => { // EnumOutputs(index, out)
            let idx = ca(cpu, 0) as u32; let out = ca(cpu, 1);
            if idx > 0 { wptr(cpu, out, 0); return DXGI_ERROR_NOT_FOUND; }
            let o = make_comx(cpu, KX_OUTPUT, this);
            wptr(cpu, out, o);
            S_OK
        }
        8 => { write_adapter_desc(cpu, ca(cpu, 0), false); S_OK }
        10 => { write_adapter_desc(cpu, ca(cpu, 0), true); S_OK }
        9 => S_OK, // CheckInterfaceSupport
        _ => S_OK,
    }
}

fn output_method(cpu: &mut Cpu, _this: u64, m: u32) -> u64 {
    match m {
        7 => { write_output_desc(cpu, ca(cpu, 0)); S_OK }
        8 => { // GetDisplayModeList(fmt, flags, count inout, desc)
            let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            let n = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 1); }
            if arr != 0 && n >= 1 {
                write_mode_desc(cpu, arr, cpu.gfx.mode_w, cpu.gfx.mode_h, 87);
            } else if arr != 0 { return crate::dxgi::DXGI_ERROR_DEVICE_REMOVED; }
            S_OK
        }
        9 => { // FindClosestMatchingMode(mode, out, device)
            let src = ca(cpu, 0); let out = ca(cpu, 1);
            if out != 0 {
                let w = if src != 0 { cpu.mem.r32(src) } else { 0 };
                let h = if src != 0 { cpu.mem.r32(src + 4) } else { 0 };
                let w = if w == 0 { cpu.gfx.mode_w } else { w };
                let h = if h == 0 { cpu.gfx.mode_h } else { h };
                write_mode_desc(cpu, out, w, h, 87);
            }
            S_OK
        }
        10 => S_OK, // WaitForVBlank
        11 | 12 => S_OK, // Take/ReleaseOwnership
        17 => S_OK, // GetDisplaySurfaceData
        19 => { // GetDisplayModeList1
            let cp = ca(cpu, 2); let arr = ca(cpu, 3);
            let n = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, 1); }
            if arr != 0 && n >= 1 {
                write_mode_desc(cpu, arr, cpu.gfx.mode_w, cpu.gfx.mode_h, 87);
                cpu.mem.w32(arr + 28, 0); // DXGI_MODE_DESC1.Stereo
            }
            S_OK
        }
        22 => { // DuplicateOutput: unsupported, reported honestly
            crate::win32::log_unimplemented(cpu, "dxgi", "IDXGIOutput1::DuplicateOutput");
            wptr(cpu, ca(cpu, 1), 0);
            crate::d3d11::E_NOTIMPL
        }
        _ => S_OK,
    }
}

// ---------------------------------------------------------------------------
// IDXGIDevice
// ---------------------------------------------------------------------------

pub fn make_dxgi_device(cpu: &mut Cpu, d3d_device: u64) -> u64 {
    make_comx(cpu, KX_DEVICE, d3d_device)
}

fn device_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return E_INVALIDARG };
    match m {
        7 => { // GetAdapter
            let f = create_factory(cpu);
            let a = make_comx(cpu, KX_ADAPTER, f);
            wptr(cpu, ca(cpu, 0), a);
            S_OK
        }
        8 => { // CreateSurface(desc, count, usage, shared, riid, out)
            let d = ca(cpu, 0); let out = ca(cpu, 5);
            let w = if d != 0 { cpu.mem.r32(d) } else { 1 };
            let h = if d != 0 { cpu.mem.r32(d + 4) } else { 1 };
            let fmt = if d != 0 { cpu.mem.r32(d + 8) } else { 87 };
            let tex = d3d11::create_texture2d(cpu, obj.aux, w, h, fmt, 32, 0, 1, 1, 0);
            wptr(cpu, out, tex);
            S_OK
        }
        10 => S_OK,
        11 => { wptr(cpu, ca(cpu, 0), 0); S_OK }
        12 => S_OK,
        13 => { if ca(cpu, 0) != 0 { cpu.mem.w32(ca(cpu, 0), 3); } S_OK }
        _ => S_OK,
    }
}

// ---------------------------------------------------------------------------
// swapchains
// ---------------------------------------------------------------------------

/// Read DXGI_SWAP_CHAIN_DESC (the 1.0 layout, which embeds a mode description).
pub fn create_swapchain_from_desc(cpu: &mut Cpu, factory: u64, dxgi_dev: u64, desc: u64) -> u64 {
    let p64 = cpu.mode != 32;
    let (w, h, fmt, count, hwnd, windowed, effect, flags, sc, sq) = if desc == 0 {
        (cpu.gfx.mode_w, cpu.gfx.mode_h, 87u32, 2u32, 0u64, true, 0u32, 0u32, 1u32, 0u32)
    } else {
        let w = cpu.mem.r32(desc);
        let h = cpu.mem.r32(desc + 4);
        let fmt = cpu.mem.r32(desc + 16);
        let sc = cpu.mem.r32(desc + 28);
        let sq = cpu.mem.r32(desc + 32);
        let count = cpu.mem.r32(desc + 40);
        let hwnd = if p64 { cpu.mem.r64(desc + 48) } else { cpu.mem.r32(desc + 44) as u64 };
        let windowed = cpu.mem.r32(if p64 { desc + 56 } else { desc + 48 }) != 0;
        let effect = cpu.mem.r32(if p64 { desc + 60 } else { desc + 52 });
        let flags = cpu.mem.r32(if p64 { desc + 64 } else { desc + 56 });
        (w, h, fmt, count, hwnd, windowed, effect, flags, sc, sq)
    };
    build_swapchain(cpu, factory, dxgi_dev, hwnd, w, h, fmt, count, windowed, effect, flags, sc, sq)
}

/// Read DXGI_SWAP_CHAIN_DESC1 (the 1.2 layout used by CreateSwapChainForHwnd).
pub fn create_swapchain_desc1(cpu: &mut Cpu, factory: u64, dxgi_dev: u64, hwnd: u64, d: u64) -> u64 {
    let (w, h, fmt, count, effect, flags, sc, sq) = if d == 0 {
        (cpu.gfx.mode_w, cpu.gfx.mode_h, 87u32, 2u32, 0u32, 0u32, 1u32, 0u32)
    } else {
        (cpu.mem.r32(d), cpu.mem.r32(d + 4), cpu.mem.r32(d + 8),
         cpu.mem.r32(d + 28), cpu.mem.r32(d + 36), cpu.mem.r32(d + 44),
         cpu.mem.r32(d + 16), cpu.mem.r32(d + 20))
    };
    build_swapchain(cpu, factory, dxgi_dev, hwnd, w, h, fmt, count, true, effect, flags, sc, sq)
}

fn build_swapchain(cpu: &mut Cpu, factory: u64, dxgi_dev: u64, hwnd: u64,
                   w: u32, h: u32, fmt: u32, count: u32, windowed: bool,
                   effect: u32, flags: u32, sc: u32, sq: u32) -> u64 {
    let d3d_dev = cpu.gfx.com.get(&dxgi_dev).map(|o| o.aux).unwrap_or(0);
    let w = if w == 0 { cpu.gfx.mode_w } else { w };
    let h = if h == 0 { cpu.gfx.mode_h } else { h };
    let fmt = if fmt == 0 { 87 } else { fmt };
    let count = if count == 0 { 2 } else { count.min(8) };
    let swap = make_comx(cpu, KX_SWAP, factory);
    let mut buffers = Vec::new();
    for _ in 0..count {
        buffers.push(d3d11::create_texture2d(cpu, d3d_dev, w, h, fmt, 32, 0, 1, 1, 0));
    }
    cpu.gfx.swapchains.insert(swap, SwapChain {
        factory, device: dxgi_dev, d3d_device: d3d_dev, hwnd, buffers, cur: 0,
        w, h, fmt, windowed, flags, swap_effect: effect, presents: 0,
        sample_count: sc.max(1), sample_quality: sq,
    });
    swap
}

pub fn swapchain_buffer(cpu: &mut Cpu, swap: u64, idx: u32) -> u64 {
    match cpu.gfx.swapchains.get(&swap) {
        Some(s) => {
            let i = if idx == 0xFFFF_FFFF { s.cur } else { idx };
            s.buffers.get(i as usize).copied().unwrap_or(0)
        }
        None => 0,
    }
}

pub fn rotate_swapchain(cpu: &mut Cpu, swap: u64) {
    if let Some(s) = cpu.gfx.swapchains.get_mut(&swap) {
        s.presents += 1;
        if !s.buffers.is_empty() {
            let n = s.buffers.len() as u32;
            s.cur = (s.cur + 1) % n;
        }
    }
}

fn swap_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        7 => { // GetDevice(riid, out) — returns the D3D11 device
            let out = ca(cpu, 1);
            let dev = cpu.gfx.swapchains.get(&this).map(|s| s.d3d_device).unwrap_or(0);
            if dev != 0 { if let Some(o) = cpu.gfx.com.get_mut(&dev) { o.refs += 1; } }
            wptr(cpu, out, dev);
            if dev == 0 { DXGI_ERROR_INVALID_CALL } else { S_OK }
        }
        8 | 22 => { // Present(sync, flags) / Present1(sync, flags, params)
            let sync = ca(cpu, 0) as u32;
            d3d11::present_swapchain(cpu, this);
            if sync > 0 { crate::audio::tick(cpu); }
            S_OK
        }
        9 => { // GetBuffer(index, riid, out)
            let idx = ca(cpu, 0) as u32; let out = ca(cpu, 2);
            let bb = swapchain_buffer(cpu, this, idx);
            if bb == 0 { wptr(cpu, out, 0); return DXGI_ERROR_NOT_FOUND; }
            if let Some(o) = cpu.gfx.com.get_mut(&bb) { o.refs += 1; }
            wptr(cpu, out, bb);
            S_OK
        }
        10 => { // SetFullscreenState(fullscreen, target)
            let fs = ca(cpu, 0) != 0;
            if let Some(s) = cpu.gfx.swapchains.get_mut(&this) { s.windowed = !fs; }
            if fs { crate::win32::log_unimplemented(cpu, "dxgi", "exclusive fullscreen (staying windowed)"); }
            S_OK
        }
        11 => { // GetFullscreenState(out fullscreen, out output)
            let s = cpu.gfx.swapchains.get(&this).cloned();
            let fs = s.as_ref().map(|s| !s.windowed).unwrap_or(false);
            if ca(cpu, 0) != 0 { cpu.mem.w32(ca(cpu, 0), if fs { 1 } else { 0 }); }
            if ca(cpu, 1) != 0 { wptr(cpu, ca(cpu, 1), 0); }
            S_OK
        }
        12 => { // GetDesc
            let out = ca(cpu, 0);
            if let Some(s) = cpu.gfx.swapchains.get(&this).cloned() {
                if out != 0 {
                    write_mode_desc(cpu, out, s.w, s.h, s.fmt);
                    cpu.mem.w32(out + 28, s.sample_count);
                    cpu.mem.w32(out + 32, s.sample_quality);
                    cpu.mem.w32(out + 36, 0x2); // DXGI_USAGE_RENDER_TARGET_OUTPUT
                    cpu.mem.w32(out + 40, s.buffers.len() as u32);
                    let p64 = cpu.mode != 32;
                    wptr(cpu, out + if p64 { 48 } else { 44 }, s.hwnd);
                    cpu.mem.w32(out + if p64 { 56 } else { 48 }, if s.windowed { 1 } else { 0 });
                    cpu.mem.w32(out + if p64 { 60 } else { 52 }, s.swap_effect);
                    cpu.mem.w32(out + if p64 { 64 } else { 56 }, s.flags);
                }
            }
            S_OK
        }
        18 => { // GetDesc1
            let out = ca(cpu, 0);
            if let Some(s) = cpu.gfx.swapchains.get(&this).cloned() {
                if out != 0 {
                    cpu.mem.w32(out, s.w); cpu.mem.w32(out + 4, s.h);
                    cpu.mem.w32(out + 8, s.fmt); cpu.mem.w32(out + 12, 0);
                    cpu.mem.w32(out + 16, s.sample_count); cpu.mem.w32(out + 20, s.sample_quality);
                    cpu.mem.w32(out + 24, 0x2); cpu.mem.w32(out + 28, s.buffers.len() as u32);
                    cpu.mem.w32(out + 32, 0); cpu.mem.w32(out + 36, s.swap_effect);
                    cpu.mem.w32(out + 40, 0); cpu.mem.w32(out + 44, s.flags);
                }
            }
            S_OK
        }
        13 => { // ResizeBuffers(count, w, h, fmt, flags)
            let count = ca(cpu, 0) as u32; let w = ca(cpu, 1) as u32; let h = ca(cpu, 2) as u32;
            let fmt = ca(cpu, 3) as u32; let flags = ca(cpu, 4) as u32;
            resize_swapchain(cpu, this, count, w, h, fmt, flags);
            S_OK
        }
        14 => S_OK, // ResizeTarget
        15 => { // GetContainingOutput
            let f = cpu.gfx.swapchains.get(&this).map(|s| s.factory).unwrap_or(0);
            let a = make_comx(cpu, KX_ADAPTER, f);
            let o = make_comx(cpu, KX_OUTPUT, a);
            wptr(cpu, ca(cpu, 0), o);
            S_OK
        }
        16 => { // GetFrameStatistics
            let out = ca(cpu, 0);
            let n = cpu.gfx.swapchains.get(&this).map(|s| s.presents).unwrap_or(0) as u32;
            if out != 0 {
                cpu.mem.w32(out, n); cpu.mem.w32(out + 4, n); cpu.mem.w32(out + 8, n);
                cpu.mem.w64(out + 16, 0); cpu.mem.w64(out + 24, 0);
            }
            S_OK
        }
        17 => { let n = cpu.gfx.swapchains.get(&this).map(|s| s.presents).unwrap_or(0) as u32;
                if ca(cpu, 0) != 0 { cpu.mem.w32(ca(cpu, 0), n); } S_OK }
        20 => { let h = cpu.gfx.swapchains.get(&this).map(|s| s.hwnd).unwrap_or(0);
                wptr(cpu, ca(cpu, 0), h); S_OK }
        23 => 0, // IsTemporaryMonoSupported
        25 | 26 | 27 => S_OK,
        28 => { if ca(cpu, 0) != 0 { cpu.mem.w32(ca(cpu, 0), 0); } S_OK }
        _ => S_OK,
    }
}

fn resize_swapchain(cpu: &mut Cpu, this: u64, count: u32, w: u32, h: u32, fmt: u32, flags: u32) {
    let s = match cpu.gfx.swapchains.get(&this) { Some(s) => s.clone(), None => return };
    let n = if count == 0 { s.buffers.len() as u32 } else { count.min(8) };
    let w = if w == 0 { s.w } else { w };
    let h = if h == 0 { s.h } else { h };
    let fmt = if fmt == 0 { s.fmt } else { fmt };
    let mut buffers = Vec::new();
    for _ in 0..n {
        buffers.push(d3d11::create_texture2d(cpu, s.d3d_device, w, h, fmt, 32, 0, 1, 1, 0));
    }
    // rebind the context's render target to the new back buffer
    let rtv = d3d11::make_com11(cpu, d3d11::K_RTV, buffers[0]);
    cpu.gfx.views11.insert(rtv, d3d11::View11 { res: buffers[0], fmt, mip: 0 });
    let ctx = cpu.gfx.devices11.get(&s.d3d_device).map(|d| d.ctx).unwrap_or(0);
    if ctx != 0 {
        if let Some(c) = cpu.gfx.ctx11.get_mut(&ctx) {
            c.rtv[0] = rtv; c.nrtv = 1;
            c.viewports = vec![[0, 0, tb(w as f32), tb(h as f32), 0, 0x3F80_0000]];
            c.zbuf.clear();
        }
    }
    cpu.gfx.swap_rtvs.insert(this, rtv);
    if let Some(sc) = cpu.gfx.swapchains.get_mut(&this) {
        sc.buffers = buffers; sc.cur = 0; sc.w = w; sc.h = h; sc.fmt = fmt; sc.flags = flags;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn dxgi_factory_adapter_output_chain() {
        let mut c = Cpu::new(GuestMemory::new());
        let f = create_factory(&mut c);
        assert_eq!(c.gfx.com.get(&f).unwrap().kind, 60 + KX_FACTORY);
        let a = make_comx(&mut c, KX_ADAPTER, f);
        let o = make_comx(&mut c, KX_OUTPUT, a);
        // adapter desc: name + software flag
        let d = galloc(&mut c, 512);
        write_adapter_desc(&mut c, d, true);
        assert_eq!(c.mem.r16(d), 'S' as u16);
        assert_eq!(c.mem.r32(d + 256), 0x1414);
        let out = galloc(&mut c, 128);
        write_output_desc(&mut c, out);
        assert_eq!(c.mem.r32(out + 80), 1);
        assert_eq!(c.mem.r32(out + 72), 640);
        assert!(o != a);
    }

    #[test]
    fn dxgi_swapchain_buffers_and_present_rotate() {
        let mut c = Cpu::new(GuestMemory::new());
        let dev = d3d11::create_device11(&mut c, 0, d3d11::FL_11_0);
        let dxgi_dev = c.gfx.devices11.get(&dev).unwrap().dxgi_device;
        let f = create_factory(&mut c);
        let s = build_swapchain(&mut c, f, dxgi_dev, 0, 64, 48, 87, 3, true, 1, 0, 1, 0);
        let sc = c.gfx.swapchains.get(&s).unwrap().clone();
        assert_eq!(sc.buffers.len(), 3);
        assert_eq!(sc.w, 64);
        let b0 = swapchain_buffer(&mut c, s, 0xFFFF_FFFF);
        assert_eq!(b0, sc.buffers[0]);
        rotate_swapchain(&mut c, s);
        let b1 = swapchain_buffer(&mut c, s, 0xFFFF_FFFF);
        assert_eq!(b1, sc.buffers[1]);
        assert_eq!(c.gfx.swapchains.get(&s).unwrap().presents, 1);
        // back buffers are real surfaces with the right size
        let surf = c.gfx.surfaces.get(&b0).unwrap().clone();
        assert_eq!((surf.w, surf.h), (64, 48));
        assert_eq!(surf.bpp, 32);
    }

    #[test]
    fn dxgi_resize_rebuilds_buffers() {
        let mut c = Cpu::new(GuestMemory::new());
        let dev = d3d11::create_device11(&mut c, 0, d3d11::FL_11_0);
        let dd = c.gfx.devices11.get(&dev).unwrap().dxgi_device;
        let f = create_factory(&mut c);
        let s = build_swapchain(&mut c, f, dd, 0, 32, 32, 87, 2, true, 1, 0, 1, 0);
        resize_swapchain(&mut c, s, 2, 100, 80, 87, 0);
        let sc = c.gfx.swapchains.get(&s).unwrap().clone();
        assert_eq!((sc.w, sc.h), (100, 80));
        let surf = c.gfx.surfaces.get(&sc.buffers[0]).unwrap().clone();
        assert_eq!((surf.w, surf.h), (100, 80));
        let ctx = c.gfx.devices11.get(&dev).unwrap().ctx;
        let cc = c.gfx.ctx11.get(&ctx).unwrap().clone();
        assert_eq!(cc.viewports.len(), 1);
        assert_eq!(f32::from_bits(cc.viewports[0][2]), 100.0);
    }
}
