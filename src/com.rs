//! OLE32 / COM base — stage 8 of the 10-stage plan.
//!
//! CoInitialize/CoCreateInstance/CoTaskMem* plus a real IMalloc COM object.
//! CoCreateInstance routes the well-known DirectX CLSIDs to the existing
//! software factories (DirectDraw, DirectSound8, DirectInput8, Direct3D9), so a
//! game that creates its devices through COM instead of the C entry points
//! still gets working objects. GUIDs are matched by their Data1 field, which is
//! unique across the CLSIDs we support. No external crates.

use crate::cpu::Cpu;
use crate::ddraw::{wptr, ComObj};
use crate::gdi::galloc;
use crate::win32::{arg, read_guest_str, TH_COINITIALIZE, TH_COINITIALIZEEX,
    TH_COUNINITIALIZE, TH_COCREATEINSTANCE, TH_COTASKMEMALLOC, TH_COTASKMEMFREE,
    TH_COTASKMEMREALLOC, TH_SHGETMALLOC, TH_COGETMALLOC, TH_CLSIDFROMSTRING,
    TH_STRINGFROMGUID2, TH_CLSIDFROMPROGID, TH_PROGIDFROMCLSID,
    TH_COINITIALIZESECURITY, TH_COSETPROXYBLANKET, TH_OLEINITIALIZE, TH_OLEUNINITIALIZE};

pub const S_OK: u64 = 0;
pub const S_FALSE: u64 = 1;
pub const E_NOINTERFACE: u64 = 0x8000_4002;
pub const E_OUTOFMEMORY: u64 = 0x8007_000E;
pub const E_INVALIDARG: u64 = 0x8007_0057;
pub const CLASS_E_NOAGGREGATION: u64 = 0x8004_0110;
pub const REGDB_E_CLASSNOTREG: u64 = 0x8004_0154;
pub const RPC_E_CHANGED_MODE: u64 = 0x8001_0106;

/// IMalloc COM path (after input's 6000..6200).
pub const COMC_BASE: u32 = 6300;
pub const COMC_STRIDE: u32 = 100;
const K_MALLOC: u32 = 0;

// CLSID Data1 values (unique).
const CLSID_DIRECTDRAW: u32 = 0xD7B7_0EE0;
const CLSID_DIRECTDRAW7: u32 = 0x3C30_5196;
const CLSID_DIRECTSOUND: u32 = 0x47D4_D946;
const CLSID_DIRECTSOUND8: u32 = 0x3901_CC3F;
const CLSID_DIRECTINPUT8: u32 = 0x25E6_09E4;
const CLSID_DIRECT3D9: u32 = 0x81BD_CBCA; // IID_IDirect3D9 reused as a convenience
const CLSID_MMDEVENUM: u32 = 0xBCDE_0395; // CLSID_MMDeviceEnumerator (WASAPI)

fn method_count_c(kind: u32) -> u32 {
    match kind { K_MALLOC => 9, _ => 3 }
}

pub fn comc_nargs(id: u32) -> u64 {
    let m = ((id - COMC_BASE) % COMC_STRIDE) as usize;
    const MALLOC: [u64; 9] = [3, 1, 1, 2, 3, 2, 2, 2, 1];
    MALLOC.get(m).copied().unwrap_or(1)
}

pub fn register_comc_thunks(cpu: &mut Cpu) {
    if cpu.gfx.comc_ready { return; }
    for m in 0..method_count_c(K_MALLOC) {
        let id = COMC_BASE + K_MALLOC * COMC_STRIDE + m;
        cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
        cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
    }
    cpu.gfx.comc_ready = true;
}

fn make_malloc(cpu: &mut Cpu) -> u64 {
    register_comc_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count_c(K_MALLOC) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COMC_BASE + K_MALLOC * COMC_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 40 + K_MALLOC, refs: 1, aux: 0 });
    obj
}

pub fn dispatch_comc(cpu: &mut Cpu, id: u32) -> u64 {
    let m = (id - COMC_BASE) % COMC_STRIDE;
    let this = arg(cpu, 0);
    let refs = cpu.gfx.com.get(&this).map(|o| o.refs).unwrap_or(1);
    match m {
        0 => { if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; } wptr(cpu, arg(cpu, 2), this); S_OK }
        1 => { let r = refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } r as u64 }
        2 => { let r = refs.saturating_sub(1); if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } if r == 0 { cpu.gfx.com.remove(&this); } r as u64 }
        3 => taskmem_alloc(cpu, arg(cpu, 1)),
        4 => taskmem_realloc(cpu, arg(cpu, 1), arg(cpu, 2)),
        5 => { taskmem_free(cpu, arg(cpu, 1)); 0 }
        6 => { let p = arg(cpu, 1); cpu.taskmem.get(&p).copied().unwrap_or(u64::MAX) }
        7 => { let p = arg(cpu, 1); if cpu.taskmem.contains_key(&p) { 1 } else { 0 } }
        8 => 0,
        _ => 0,
    }
}

pub fn taskmem_alloc(cpu: &mut Cpu, size: u64) -> u64 {
    if size == 0 { return 0; }
    let p = galloc(cpu, size);
    cpu.taskmem.insert(p, size);
    p
}

pub fn taskmem_free(cpu: &mut Cpu, p: u64) {
    if p != 0 { cpu.taskmem.remove(&p); }
}

pub fn taskmem_realloc(cpu: &mut Cpu, old: u64, size: u64) -> u64 {
    if old == 0 { return taskmem_alloc(cpu, size); }
    if size == 0 { taskmem_free(cpu, old); return 0; }
    let oldsz = cpu.taskmem.get(&old).copied().unwrap_or(0) as usize;
    let newp = galloc(cpu, size);
    let n = oldsz.min(size as usize);
    if n > 0 { let data = cpu.mem.read(old, n); cpu.mem.write(newp, &data); }
    cpu.taskmem.remove(&old);
    cpu.taskmem.insert(newp, size);
    newp
}

fn coinit(cpu: &mut Cpu, model: u32) -> u64 {
    if cpu.com_init > 0 {
        cpu.com_init += 1;
        if model != cpu.com_model && model != 0 { return RPC_E_CHANGED_MODE; }
        return S_FALSE;
    }
    cpu.com_init = 1;
    cpu.com_model = model;
    S_OK
}

fn cocreate(cpu: &mut Cpu) -> u64 {
    let clsid_ptr = arg(cpu, 0);
    let outer = arg(cpu, 1);
    let out = arg(cpu, 4);
    if outer != 0 { return CLASS_E_NOAGGREGATION; }
    let data1 = if clsid_ptr != 0 { cpu.mem.r32(clsid_ptr) } else { 0 };
    let obj = match data1 {
        CLSID_DIRECTDRAW | CLSID_DIRECTDRAW7 => crate::ddraw::make_com(cpu, crate::ddraw::KIND_DD, 0),
        CLSID_DIRECTSOUND | CLSID_DIRECTSOUND8 => crate::audio::make_coma(cpu, crate::audio::K_DS8, 0),
        CLSID_DIRECTINPUT8 => crate::input::make_comi(cpu, crate::input::K_DI8, 0),
        CLSID_DIRECT3D9 => crate::d3d9::make_com9(cpu, crate::d3d9::K9_D3D9, 0),
        CLSID_MMDEVENUM => crate::audio::wasapi_enumerator(cpu),
        _ => { cpu.last_error = 0; return REGDB_E_CLASSNOTREG; }
    };
    wptr(cpu, out, obj);
    S_OK
}

/// Parse "{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}" or bare hex into 16 GUID bytes.
fn parse_guid(s: &str) -> Option<[u8; 16]> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 { return None; }
    let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0)).collect();
    let mut g = [0u8; 16];
    // Data1/2/3 little-endian, Data4 big-endian
    g[0] = b[3]; g[1] = b[2]; g[2] = b[1]; g[3] = b[0];
    g[4] = b[5]; g[5] = b[4];
    g[6] = b[7]; g[7] = b[6];
    g[8..16].copy_from_slice(&b[8..16]);
    Some(g)
}

fn format_guid(g: &[u8; 16]) -> String {
    let h = |a: usize, b: usize| -> String { g[a..b].iter().map(|x| format!("{x:02X}")).collect() };
    let d1 = format!("{:02X}{:02X}{:02X}{:02X}", g[3], g[2], g[1], g[0]);
    let d2 = format!("{:02X}{:02X}", g[5], g[4]);
    let d3 = format!("{:02X}{:02X}", g[7], g[6]);
    let d4 = h(8, 10);
    let d5 = h(10, 16);
    format!("{{{d1}-{d2}-{d3}-{d4}-{d5}}}")
}

pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_COINITIALIZE => coinit(cpu, 2), // COINIT_APARTMENTTHREADED
        TH_COINITIALIZEEX => coinit(cpu, arg(cpu, 1) as u32),
        TH_COUNINITIALIZE => { if cpu.com_init > 0 { cpu.com_init -= 1; } 0 }
        TH_OLEINITIALIZE => coinit(cpu, 2),
        TH_OLEUNINITIALIZE => { if cpu.com_init > 0 { cpu.com_init -= 1; } 0 }
        TH_COCREATEINSTANCE => cocreate(cpu),
        TH_COTASKMEMALLOC => taskmem_alloc(cpu, arg(cpu, 0)),
        TH_COTASKMEMFREE => { taskmem_free(cpu, arg(cpu, 0)); 0 }
        TH_COTASKMEMREALLOC => taskmem_realloc(cpu, arg(cpu, 0), arg(cpu, 1)),
        TH_SHGETMALLOC | TH_COGETMALLOC => { let out = arg(cpu, if id == TH_SHGETMALLOC { 0 } else { 1 }); let m = make_malloc(cpu); wptr(cpu, out, m); S_OK }
        TH_CLSIDFROMSTRING => {
            let s = read_guest_str(cpu, arg(cpu, 0), true);
            let out = arg(cpu, 1);
            match parse_guid(&s) {
                Some(g) => { if out != 0 { cpu.mem.write(out, &g); } S_OK }
                None => E_INVALIDARG,
            }
        }
        TH_STRINGFROMGUID2 => {
            let g_ptr = arg(cpu, 0); let out = arg(cpu, 1); let cap = arg(cpu, 2) as usize;
            let mut g = [0u8; 16];
            if g_ptr != 0 { let d = cpu.mem.read(g_ptr, 16); g.copy_from_slice(&d); }
            let s = format_guid(&g);
            let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
            if cap >= units.len() && out != 0 {
                for (i, &u) in units.iter().enumerate() { cpu.mem.w16(out + i as u64 * 2, u); }
                units.len() as u64
            } else { 0 }
        }
        TH_CLSIDFROMPROGID => {
            let prog = read_guest_str(cpu, arg(cpu, 0), true);
            let out = arg(cpu, 1);
            let data1 = match prog.to_lowercase().as_str() {
                "directdraw" | "directdraw.7" => CLSID_DIRECTDRAW,
                "directsound" | "directsound.8" => CLSID_DIRECTSOUND8,
                "directinput8" => CLSID_DIRECTINPUT8,
                "mmdeviceenumerator" | "wasapi" => CLSID_MMDEVENUM,
                _ => return REGDB_E_CLASSNOTREG,
            };
            if out != 0 {
                let p = taskmem_alloc(cpu, 16);
                cpu.mem.w32(p, data1);
                wptr(cpu, out, p);
            }
            S_OK
        }
        TH_PROGIDFROMCLSID => {
            let g_ptr = arg(cpu, 0); let out = arg(cpu, 1);
            let data1 = if g_ptr != 0 { cpu.mem.r32(g_ptr) } else { 0 };
            let name = match data1 {
                CLSID_DIRECTDRAW | CLSID_DIRECTDRAW7 => "DirectDraw",
                CLSID_DIRECTSOUND | CLSID_DIRECTSOUND8 => "DirectSound",
                CLSID_DIRECTINPUT8 => "DirectInput8",
                CLSID_MMDEVENUM => "MMDeviceEnumerator",
                _ => return REGDB_E_CLASSNOTREG,
            };
            if out != 0 {
                let units: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let p = taskmem_alloc(cpu, units.len() as u64 * 2);
                for (i, &u) in units.iter().enumerate() { cpu.mem.w16(p + i as u64 * 2, u); }
                wptr(cpu, out, p);
            }
            S_OK
        }
        TH_COINITIALIZESECURITY => S_OK,
        TH_COSETPROXYBLANKET => S_OK,
        _ => 0,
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
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + i as u64 * 4, v as u32); }
        crate::win32::dispatch_thunk(c, id)
    }

    #[test]
    fn coinit_refcount_and_mode() {
        let mut c = tcpu();
        assert_eq!(call(&mut c, TH_COINITIALIZE, &[0]), S_OK);
        assert_eq!(call(&mut c, TH_COINITIALIZE, &[0]), S_FALSE);
        assert_eq!(c.com_init, 2);
        call(&mut c, TH_COUNINITIALIZE, &[]);
        assert_eq!(c.com_init, 1);
    }

    #[test]
    fn cocreate_directsound8() {
        let mut c = tcpu();
        // CLSID_DirectSound8 GUID bytes (Data1 LE = 3f cc 01 39)
        let g: [u8; 16] = [0x3f, 0xcc, 0x01, 0x39, 0xb5, 0x84, 0xa4, 0x4f, 0xba, 0x35, 0xaa, 0x81, 0x72, 0xb8, 0xa0, 0x9b];
        c.mem.write(0x2000, &g);
        let r = call(&mut c, TH_COCREATEINSTANCE, &[0x2000, 0, 1, 0, 0x3000]);
        assert_eq!(r, S_OK);
        let obj = c.mem.r32(0x3000) as u64;
        assert!(obj != 0);
        assert!(c.gfx.com.contains_key(&obj));
        // unknown CLSID -> REGDB_E_CLASSNOTREG
        c.mem.w32(0x2000, 0xDEAD_BEEF);
        let r = call(&mut c, TH_COCREATEINSTANCE, &[0x2000, 0, 1, 0, 0x3000]);
        assert_eq!(r, REGDB_E_CLASSNOTREG);
    }

    #[test]
    fn taskmem_alloc_realloc_free() {
        let mut c = tcpu();
        let p = call(&mut c, TH_COTASKMEMALLOC, &[64]);
        assert!(p != 0);
        c.mem.w32(p, 0x1234_5678);
        let p2 = call(&mut c, TH_COTASKMEMREALLOC, &[p, 128]);
        assert!(p2 != 0);
        assert_eq!(c.mem.r32(p2), 0x1234_5678); // content preserved
        assert!(!c.taskmem.contains_key(&p));
        assert_eq!(c.taskmem.get(&p2), Some(&128));
        call(&mut c, TH_COTASKMEMFREE, &[p2]);
        assert!(!c.taskmem.contains_key(&p2));
    }

    #[test]
    fn imalloc_com_object() {
        let mut c = tcpu();
        let r = call(&mut c, TH_SHGETMALLOC, &[0x3000]);
        assert_eq!(r, S_OK);
        let obj = c.mem.r32(0x3000) as u64;
        let vt = c.mem.r32(obj) as u64;
        // Alloc is slot 3
        let alloc_fn = c.mem.r32(vt + 3 * 4) as u64;
        let id = *c.thunks.get(&alloc_fn).expect("alloc thunk registered");
        // call Alloc(this, 32) via dispatch_comc
        c.mem.w32(c.r[RSP] + 4, obj as u32);
        c.mem.w32(c.r[RSP] + 8, 32);
        let p = dispatch_comc(&mut c, id);
        assert!(p != 0);
        assert_eq!(c.taskmem.get(&p), Some(&32));
        // GetSize slot 6
        let size_fn = c.mem.r32(vt + 6 * 4) as u64;
        let sid = *c.thunks.get(&size_fn).unwrap();
        c.mem.w32(c.r[RSP] + 4, obj as u32);
        c.mem.w32(c.r[RSP] + 8, p as u32);
        assert_eq!(dispatch_comc(&mut c, sid), 32);
    }

    #[test]
    fn guid_string_roundtrip() {
        let mut c = tcpu();
        let s = "{3901CC3F-84B5-4FA4-BA35-AA8172B8A09B}";
        let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        for (i, &u) in units.iter().enumerate() { c.mem.w16(0x2000 + i as u64 * 2, u); }
        let r = call(&mut c, TH_CLSIDFROMSTRING, &[0x2000, 0x3000]);
        assert_eq!(r, S_OK);
        assert_eq!(c.mem.r32(0x3000), CLSID_DIRECTSOUND8);
        // format back
        let n = call(&mut c, TH_STRINGFROMGUID2, &[0x3000, 0x4000, 64]);
        assert!(n > 0);
        let back = read_guest_str(&c, 0x4000, true);
        assert_eq!(back, s);
    }
}
