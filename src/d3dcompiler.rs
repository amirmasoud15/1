//! `d3dcompiler_4x.dll` blob services (stage 17).
//!
//! The blob half of the shader compiler is small, well-specified and genuinely
//! useful: games ship precompiled DXBC and then split, strip and re-wrap it at
//! runtime. Those operations are implemented here for real, on the same DXBC
//! container layout `crate::dxbc` parses.
//!
//! Compiling HLSL source is **not** implemented: `D3DCompile`, `D3DPreprocess`,
//! `D3DReflect` and `D3DDisassemble` return `E_NOTIMPL` and record a warning, so
//! a game that compiles shaders at runtime fails loudly instead of receiving a
//! bogus blob. Precompiled shader blobs work end to end.

use crate::cpu::Cpu;
use crate::ddraw::wptr;
use crate::dxbc::{wrap_dxbc, Shader};
use crate::gdi::galloc;
use crate::win32::{TH_D3DCOMPILE, TH_D3DCREATEBLOB, TH_D3DGETBLOBPART, TH_D3DSTRIPSHADER,
                   TH_D3DREFLECT, TH_D3DPREPROCESS, TH_D3DDISASSEMBLE};

const E_NOTIMPL: u64 = 0x8000_4001;
const E_INVALIDARG: u64 = 0x8007_0057;
const S_OK: u64 = 0;

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }
/// Plain export: parameter `n` is argument `n` (no `this`).
fn pa(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, n as u64) }

/// ID3D10Blob / ID3DBlob: GetBufferPointer, GetBufferSize on top of IUnknown.
/// Blob COM thunks live *above* the whole D3D11 COM range. They used to sit at
/// 8600, which is inside `COM11_BASE .. COM11_BASE + K_COUNT*COM11_STRIDE`, so
/// `win32::dispatch_thunk` matched the D3D11 arm first and every ID3D11Blob call
/// was routed to a texture method. Keep this above the D3D11 range.
const BLOB_BASE: u32 = 11400;
const BLOB_VTABLE: [u32; 5] = [0, 1, 2, 3, 4];

fn make_blob(cpu: &mut Cpu, data: &[u8]) -> u64 {
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let buf = galloc(cpu, data.len() as u64 + 16);
    cpu.mem.write(buf, data);
    let vt = galloc(cpu, ps * 5);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for (m, &slot) in BLOB_VTABLE.iter().enumerate() {
        let id = BLOB_BASE + slot;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        cpu.thunks.insert(addr, id);
        if ps == 4 { cpu.mem.w32(vt + (m as u64) * 4, addr as u32); }
        else { cpu.mem.w64(vt + (m as u64) * 8, addr); }
    }
    let obj = galloc(cpu, ps * 3);
    wptr(cpu, obj, vt);
    wptr(cpu, obj + ps, buf);
    wptr(cpu, obj + ps * 2, data.len() as u64);
    cpu.gfx.com.insert(obj, crate::ddraw::ComObj { kind: 90, refs: 1, aux: buf });
    obj
}

pub fn blob_nargs(id: u32) -> u64 {
    match id - BLOB_BASE { 0 => 3, 1 => 1, 2 => 1, 3 => 1, 4 => 1, _ => 1 }
}

pub fn dispatch_blob(cpu: &mut Cpu, id: u32) -> u64 {
    let m = id - BLOB_BASE;
    let this = crate::win32::arg(cpu, 0);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let rd = |cpu: &Cpu, a: u64| if ps == 4 { cpu.mem.r32(a) as u64 } else { cpu.mem.r64(a) };
    match m {
        0 => { if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; }
               wptr(cpu, ca(cpu, 1), this); S_OK }
        1 => { let r = cpu.gfx.com.get(&this).map(|o| o.refs + 1).unwrap_or(1);
               if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } r as u64 }
        2 => { let r = cpu.gfx.com.get(&this).map(|o| o.refs.saturating_sub(1)).unwrap_or(0);
               if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
               if r == 0 { cpu.gfx.com.remove(&this); } r as u64 }
        3 => rd(cpu, this + ps),
        4 => rd(cpu, this + ps * 2),
        _ => 0,
    }
}

pub const BLOB_RANGE: (u32, u32) = (BLOB_BASE, BLOB_BASE + 5);

/// Split a DXBC container into its chunks: (fourcc, payload).
fn chunks(blob: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    if blob.len() < 32 || &blob[0..4] != b"DXBC" { return out; }
    let rd = |o: usize| -> u32 {
        if o + 4 > blob.len() { return 0; }
        u32::from_le_bytes([blob[o], blob[o + 1], blob[o + 2], blob[o + 3]])
    };
    let n = rd(28) as usize;
    for i in 0..n.min(256) {
        let off = rd(32 + i * 4) as usize;
        if off + 8 > blob.len() { continue; }
        let mut cc = [0u8; 4];
        cc.copy_from_slice(&blob[off..off + 4]);
        let sz = rd(off + 4) as usize;
        if off + 8 + sz > blob.len() { continue; }
        out.push((cc, blob[off + 8..off + 8 + sz].to_vec()));
    }
    out
}

pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_D3DCREATEBLOB => { // D3DCreateBlob(size, out)
            let size = pa(cpu, 0) as usize; let out = pa(cpu, 1);
            if size > 64 * 1024 * 1024 { return E_INVALIDARG; }
            let data = vec![0u8; size];
            let b = make_blob(cpu, &data);
            wptr(cpu, out, b);
            S_OK
        }
        TH_D3DGETBLOBPART => { // (data, size, part, flags, out)
            let src = pa(cpu, 0); let size = pa(cpu, 1) as usize;
            let part = pa(cpu, 2) as u32; let out = pa(cpu, 4);
            if src == 0 || size < 32 { return E_INVALIDARG; }
            let blob = cpu.mem.read(src, size);
            let cs = chunks(&blob);
            // D3D_BLOB_PART: 0 debug info, 1 debug name, 2 input signature,
            // 3 output signature, 4 patch signature, 5 shader bytecode…
            let want: &[u8] = match part {
                2 => b"ISGN", 3 => b"OSGN", 4 => b"PCSG",
                5 | 6 => b"SHDR", 7 => b"STAT", 8 => b"RDEF",
                _ => b"SHEX",
            };
            let mut picked: Option<Vec<u8>> = None;
            for (cc, data) in &cs {
                if cc == want || (want == b"SHDR" && cc == b"SHEX") { picked = Some(data.clone()); break; }
            }
            match picked {
                Some(d) => { let b = make_blob(cpu, &d); wptr(cpu, out, b); S_OK }
                None => { wptr(cpu, out, 0); E_INVALIDARG }
            }
        }
        TH_D3DSTRIPSHADER => { // (data, size, flags, out)
            let src = pa(cpu, 0); let size = pa(cpu, 1) as usize;
            let flags = pa(cpu, 2) as u32; let out = pa(cpu, 3);
            if src == 0 || size < 32 { return E_INVALIDARG; }
            let blob = cpu.mem.read(src, size);
            let cs = chunks(&blob);
            if cs.is_empty() { return E_INVALIDARG; }
            // strip flags: 1 = debug info, 2 = reflection data
            let mut keep: Vec<(&[u8; 4], &Vec<u8>)> = Vec::new();
            for (cc, data) in &cs {
                let is_debug = cc == b"SDBG" || cc == b"PRIV";
                let is_refl = cc == b"RDEF" || cc == b"ISGN" || cc == b"OSGN" || cc == b"STAT";
                if (flags & 1 != 0 && is_debug) || (flags & 2 != 0 && is_refl) { continue; }
                keep.push((cc, data));
            }
            let rebuilt = rebuild(&keep);
            let b = make_blob(cpu, &rebuilt);
            wptr(cpu, out, b);
            S_OK
        }
        TH_D3DCOMPILE | TH_D3DPREPROCESS => {
            crate::win32::log_unimplemented(cpu, "d3dcompiler", "HLSL compilation (D3DCompile/D3DPreprocess)");
            let errs = pa(cpu, 9);
            wptr(cpu, errs, 0);
            E_NOTIMPL
        }
        TH_D3DREFLECT => {
            crate::win32::log_unimplemented(cpu, "d3dcompiler", "D3DReflect (shader reflection interface)");
            wptr(cpu, pa(cpu, 3), 0);
            E_NOTIMPL
        }
        TH_D3DDISASSEMBLE => {
            crate::win32::log_unimplemented(cpu, "d3dcompiler", "D3DDisassemble");
            wptr(cpu, pa(cpu, 4), 0);
            E_NOTIMPL
        }
        _ => E_NOTIMPL,
    }
}

fn rebuild(keep: &[(&[u8; 4], &Vec<u8>)]) -> Vec<u8> {
    let n = keep.len();
    let mut out = Vec::new();
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(n as u32).to_le_bytes());
    let mut off = 32 + n * 4;
    let mut offs = Vec::new();
    for (_, d) in keep { offs.push(off as u32); off += 8 + d.len(); }
    for o in &offs { out.extend_from_slice(&o.to_le_bytes()); }
    for (cc, d) in keep {
        out.extend_from_slice(*cc);
        out.extend_from_slice(&(d.len() as u32).to_le_bytes());
        out.extend_from_slice(d);
    }
    let total = out.len() as u32;
    out[24..28].copy_from_slice(&total.to_le_bytes());
    out
}

/// Re-wrap a bare SM4 token stream into a container (used by tests and tools).
pub fn wrap_tokens(pixel: bool, tokens: &[u32], isgn: &[u8], osgn: &[u8]) -> Vec<u8> {
    wrap_dxbc(pixel, tokens, isgn, osgn)
}

/// True when the blob is a DXBC container this runtime can execute.
pub fn is_executable(blob: &[u8]) -> bool { Shader::parse(blob).is_some() }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    fn sample_blob() -> Vec<u8> {
        // mov o0, v0 ; ret
        let toks = vec![
            0x0500_0036u32, 0x0000_00F2 | (2 << 12), 0, 0x0000_00F3 | (1 << 12), 0,
            0x0100_003Eu32,
        ];
        let isgn = crate::dxbc::build_sig(&[("TEXCOORD", 0, 0, 0xF)]);
        let osgn = crate::dxbc::build_sig(&[("SV_Target", 0, 0, 0xF)]);
        wrap_dxbc(true, &toks, &isgn, &osgn)
    }

    #[test]
    fn dxbc_blob_split_and_strip() {
        let blob = sample_blob();
        assert!(is_executable(&blob));
        let cs = chunks(&blob);
        assert_eq!(cs.len(), 3);
        assert_eq!(&cs[0].0, b"ISGN");
        assert_eq!(&cs[2].0, b"SHDR");
        // strip reflection: signatures disappear, program survives
        let keep: Vec<(&[u8; 4], &Vec<u8>)> = cs.iter()
            .filter(|(cc, _)| cc != b"ISGN" && cc != b"OSGN")
            .map(|(cc, d)| (cc, d)).collect();
        let stripped = rebuild(&keep);
        assert!(stripped.len() < blob.len());
        let cs2 = chunks(&stripped);
        assert_eq!(cs2.len(), 1);
        assert_eq!(&cs2[0].0, b"SHDR");
        // the program still parses and executes
        assert!(Shader::parse(&stripped).is_some());
    }

    #[test]
    fn d3d_blob_object_exposes_pointer_and_size() {
        let mut c = Cpu::new(GuestMemory::new());
        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let b = make_blob(&mut c, &data);
        let ptr = c.mem.r64(b + 8);
        let size = c.mem.r64(b + 16);
        assert_eq!(size, 8);
        assert_eq!(c.mem.r8(ptr), 1);
        assert_eq!(c.mem.r8(ptr + 7), 8);
        let vt = c.mem.r64(b);
        let get_size = c.mem.r64(vt + 4 * 8);
        assert!(c.thunks.contains_key(&get_size));
        assert_eq!(blob_nargs(BLOB_BASE + 4), 1);
    }
}
