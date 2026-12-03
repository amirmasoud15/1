//! Block JIT (dynarec) for x86-64 hosts — the performance path toward game FPS.
//!
//! The interpreter (`cpu.rs`) is correctness-first but slow (~17 MIPS). Games
//! need hundreds of MIPS. This module is a same-arch dynamic recompiler in the
//! spirit of FEX/Box64: it translates hot guest basic blocks into native x86-64
//! machine code, executes them directly, and falls back to the interpreter for
//! anything it does not cover. Because the host is x86-64, guest arithmetic and
//! flags map 1:1 onto native instructions — the big win is eliminating per-
//! instruction decode overhead and keeping flags in the host register file.
//!
//! Design:
//!   * Guest GPRs/flags live in a `#[repr(C)]` `JitCtx`; a block loads/stores
//!     them through `rbx` (the context pointer).
//!   * Memory accesses call out to helper fn pointers (the sparse page model is
//!     shared with the interpreter — one unified memory).
//!   * Flags are kept live in the host EFLAGS across ALU ops and spilled to the
//!     context only around helper calls and at block exits (liveness tracking).
//!   * Blocks end at any control transfer or unsupported opcode; the dispatcher
//!     re-enters the JIT or steps the interpreter. Self-modifying code is caught
//!     by a byte-signature check on every dispatch.
//!
//! x86-64 and x86 (32-bit) guests are JITed on an x86-64 host. In 32-bit mode
//! operands default to 32 bits (writes zero-extend), addresses/stack wrap at
//! 4 GiB, pushes/calls move 4 bytes, and 0x40..0x4F decode as INC/DEC (no REX).

use std::collections::HashMap;

use crate::cpu::{Cpu, RAX, RCX, RDX, RSP};
use crate::error::Result;
use crate::memory::GuestMemory;
use crate::win32;

// ---- JitCtx layout (offsets used by generated code) ----
pub(crate) const CTX_FLAGS: i32 = 128;
pub(crate) const CTX_RIP: i32 = 136;
pub(crate) const CTX_STEPS: i32 = 144;
pub(crate) const CTX_OPAQUE: i32 = 152;
pub(crate) const CTX_LOAD8: i32 = 160;
pub(crate) const CTX_LOAD16: i32 = 168;
pub(crate) const CTX_LOAD32: i32 = 176;
pub(crate) const CTX_LOAD64: i32 = 184;
pub(crate) const CTX_STORE8: i32 = 192;
pub(crate) const CTX_STORE16: i32 = 200;
pub(crate) const CTX_STORE32: i32 = 208;
pub(crate) const CTX_STORE64: i32 = 216;
pub(crate) const CTX_BUDGET: i32 = 224;
pub(crate) const CTX_LOAD128: i32 = 232;
pub(crate) const CTX_STORE128: i32 = 240;
pub(crate) const CTX_XMM: i32 = 256;

#[repr(C)]
pub struct JitCtx {
    pub r: [u64; 16],          // 0..128
    pub flags: u64,            // 128
    pub rip: u64,              // 136
    pub steps: u64,            // 144
    pub opaque: *mut u8,       // 152  (&mut GuestMemory)
    pub load8: extern "C" fn(*mut u8, u64) -> u64,    // 160
    pub load16: extern "C" fn(*mut u8, u64) -> u64,   // 168
    pub load32: extern "C" fn(*mut u8, u64) -> u64,   // 176
    pub load64: extern "C" fn(*mut u8, u64) -> u64,   // 184
    pub store8: extern "C" fn(*mut u8, u64, u64),     // 192
    pub store16: extern "C" fn(*mut u8, u64, u64),    // 200
    pub store32: extern "C" fn(*mut u8, u64, u64),    // 208
    pub store64: extern "C" fn(*mut u8, u64, u64),    // 216
    pub budget: u64,           // 224  max steps this block-chain may run
    pub load128: extern "C" fn(*mut u8, u64, *mut u8),    // 232
    pub store128: extern "C" fn(*mut u8, u64, *const u8), // 240
    pub _pad: u64,             // 248  pin xmm to 256 regardless of u128 align
    pub xmm: [u128; 16],       // 256
    /// 512: host-side staging slot for 128-bit guest loads/stores. The AArch64
    /// backend needs somewhere to land a `load128` before moving it into a V
    /// register; using a guest XMM slot would corrupt guest state.
    pub xscratch: [u128; 2],
}

extern "C" fn h_load8(o: *mut u8, a: u64) -> u64 { unsafe { (*(o as *mut GuestMemory)).load8(a) as u64 } }
extern "C" fn h_load16(o: *mut u8, a: u64) -> u64 { unsafe { (*(o as *mut GuestMemory)).load16(a) as u64 } }
extern "C" fn h_load32(o: *mut u8, a: u64) -> u64 { unsafe { (*(o as *mut GuestMemory)).load32(a) as u64 } }
extern "C" fn h_load64(o: *mut u8, a: u64) -> u64 { unsafe { (*(o as *mut GuestMemory)).load64(a) } }
extern "C" fn h_store8(o: *mut u8, a: u64, v: u64) { unsafe { (*(o as *mut GuestMemory)).store8(a, v as u8) } }
extern "C" fn h_store16(o: *mut u8, a: u64, v: u64) { unsafe { (*(o as *mut GuestMemory)).store16(a, v as u16) } }
extern "C" fn h_store32(o: *mut u8, a: u64, v: u64) { unsafe { (*(o as *mut GuestMemory)).store32(a, v as u32) } }
extern "C" fn h_store64(o: *mut u8, a: u64, v: u64) { unsafe { (*(o as *mut GuestMemory)).store64(a, v) } }
extern "C" fn h_load128(o: *mut u8, a: u64, dst: *mut u8) { unsafe { std::ptr::write_unaligned(dst as *mut u128, (*(o as *mut GuestMemory)).load128(a)); } }
extern "C" fn h_store128(o: *mut u8, a: u64, src: *const u8) { unsafe { (*(o as *mut GuestMemory)).store128(a, std::ptr::read_unaligned(src as *const u128)); } }

impl JitCtx {
    pub fn new(mem: &mut GuestMemory) -> JitCtx {
        JitCtx {
            r: [0; 16], flags: 0x2, rip: 0, steps: 0,
            opaque: mem as *mut GuestMemory as *mut u8,
            load8: h_load8, load16: h_load16, load32: h_load32, load64: h_load64,
            store8: h_store8, store16: h_store16, store32: h_store32, store64: h_store64,
            budget: 0, load128: h_load128, store128: h_store128, _pad: 0, xmm: [0; 16],
            xscratch: [0; 2],
        }
    }
}

// ---- executable memory pool (libc mmap, no crates) ----
extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}
// ARM64 requires an explicit instruction-cache flush after writing JIT code.
#[cfg(target_arch = "aarch64")]
extern "C" { fn __clear_cache(start: *mut u8, end: *mut u8); }

pub(crate) struct ExecPool {
    base: *mut u8,
    cap: usize,
    used: usize,
}

impl ExecPool {
    pub(crate) fn new(cap: usize) -> ExecPool {
        // PROT_READ|WRITE|EXEC = 7, MAP_PRIVATE|ANONYMOUS = 0x22
        let p = unsafe { mmap(std::ptr::null_mut(), cap, 7, 0x22, -1, 0) };
        assert!(p as isize != -1, "JIT mmap failed");
        ExecPool { base: p, cap, used: 0 }
    }
    pub(crate) fn alloc(&mut self, code: &[u8]) -> Option<*mut u8> {
        let align = (self.used + 15) & !15;
        if align + code.len() > self.cap { return None; }
        let dst = unsafe { self.base.add(align) };
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), dst, code.len()); }
        #[cfg(target_arch = "aarch64")]
        unsafe { __clear_cache(dst, dst.add(code.len())); }
        self.used = align + code.len();
        Some(dst)
    }
    pub(crate) fn reset(&mut self) { self.used = 0; }
}

impl Drop for ExecPool {
    fn drop(&mut self) { unsafe { munmap(self.base, self.cap); } }
}

// ---- host register numbers ----
const HAX: u8 = 0; const HCX: u8 = 1; const HDX: u8 = 2; const HSI: u8 = 6; const HDI: u8 = 7;

struct Emitter { code: Vec<u8>, m32: bool }

impl Emitter {
    fn new(m32: bool) -> Emitter { Emitter { code: Vec::new(), m32 } }
    fn b(&mut self, x: u8) { self.code.push(x); }
    fn bs(&mut self, x: &[u8]) { self.code.extend_from_slice(x); }
    fn d32(&mut self, v: i32) { self.bs(&v.to_le_bytes()); }
    fn q64(&mut self, v: u64) { self.bs(&v.to_le_bytes()); }
    fn rex(&mut self, w: bool, reg: u8, rm: u8) {
        let v = 0x40 | (if w { 8 } else { 0 }) | ((reg >> 3) << 2) | (rm >> 3);
        if v != 0x40 { self.b(v); }
    }
    fn prologue(&mut self) {
        self.b(0x53);                    // push rbx
        self.bs(&[0x48, 0x89, 0xFB]);    // mov rbx, rdi
        self.bs(&[0x48, 0x83, 0xEC, 0x10]); // sub rsp, 16 (align + 2 spill slots)
    }
    fn epilogue(&mut self) {
        self.bs(&[0x48, 0x83, 0xC4, 0x10]); // add rsp, 16
        self.b(0xFC);                    // cld (DF must be clear for host ABI)
        self.b(0x5B);                    // pop rbx
        self.b(0xC3);                    // ret
    }
    fn mov_r_ctx(&mut self, hr: u8, off: i32) {
        self.rex(true, hr, 3); self.b(0x8B); self.b(0x80 | ((hr & 7) << 3) | 3); self.d32(off);
    }
    fn mov_ctx_r(&mut self, off: i32, hr: u8) {
        self.rex(true, hr, 3); self.b(0x89); self.b(0x80 | ((hr & 7) << 3) | 3); self.d32(off);
    }
    fn mov_r_imm64(&mut self, hr: u8, v: u64) {
        self.rex(true, 0, hr); self.b(0xB8 + (hr & 7)); self.q64(v);
    }
    fn mov_r_r(&mut self, dst: u8, src: u8, w: bool) {
        self.rex(w, src, dst); self.b(0x89); self.b(0xC0 | ((src & 7) << 3) | (dst & 7));
    }
    fn alu_r_r(&mut self, which: u8, dst: u8, src: u8, sz: u8) {
        self.rex(sz == 8, src, dst); self.b((which << 3) | 1); self.b(0xC0 | ((src & 7) << 3) | (dst & 7));
    }
    fn alu_r_imm(&mut self, which: u8, hr: u8, imm: u64, sz: u8, imm8: bool) {
        self.rex(sz == 8, 0, hr);
        self.b(if imm8 { 0x83 } else { 0x81 });
        self.b(0xC0 | (which << 3) | (hr & 7));
        if imm8 { self.b(imm as u8); } else { self.d32(imm as u32 as i32); }
    }
    fn shift_r_imm(&mut self, which: u8, hr: u8, cnt: u8, sz: u8) {
        self.rex(sz == 8, 0, hr); self.b(0xC1); self.b(0xC0 | (which << 3) | (hr & 7)); self.b(cnt);
    }
    fn shift_r_cl(&mut self, which: u8, hr: u8, sz: u8) {
        self.rex(sz == 8, 0, hr); self.b(0xD3); self.b(0xC0 | (which << 3) | (hr & 7));
    }
    fn imul_r_r(&mut self, dst: u8, src: u8, sz: u8) {
        self.rex(sz == 8, dst, src); self.bs(&[0x0F, 0xAF]); self.b(0xC0 | ((dst & 7) << 3) | (src & 7));
    }
    fn movzx_r_r(&mut self, dst: u8, src: u8, src_sz: u8, dst_sz: u8, sign: bool) {
        self.rex(dst_sz == 8, dst, src);
        self.b(0x0F); self.b(if sign { if src_sz == 1 { 0xBE } else { 0xBF } } else { if src_sz == 1 { 0xB6 } else { 0xB7 } });
        self.b(0xC0 | ((dst & 7) << 3) | (src & 7));
    }
    fn setcc(&mut self, cc: u8, hr: u8) { self.bs(&[0x0F, 0x90 + cc]); self.b(0xC0 | (hr & 7)); }
    fn cmovcc(&mut self, cc: u8, dst: u8, src: u8, sz: u8) {
        self.rex(sz == 8, dst, src); self.bs(&[0x0F, 0x40 + cc]); self.b(0xC0 | ((dst & 7) << 3) | (src & 7));
    }
    fn call_ctx(&mut self, off: i32) { self.b(0xFF); self.b(0x93); self.d32(off); }
    fn spill_flags(&mut self) {
        self.b(0x9C);                              // pushfq
        self.b(0x58);                              // pop rax
        self.bs(&[0x25, 0xC5, 0x08, 0x00, 0x00]);  // and eax, 0x8D5
        self.mov_r_ctx(HCX, CTX_FLAGS);
        self.bs(&[0x81, 0xE1, 0x00, 0x04, 0x00, 0x00]); // and ecx, 0x400 (keep guest DF)
        self.alu_r_r(1, HAX, HCX, 8);              // or rax, rcx
        self.mov_ctx_r(CTX_FLAGS, HAX);
    }
    fn load_flags(&mut self) {
        self.mov_r_ctx(HAX, CTX_FLAGS);
        self.bs(&[0x25, 0xC5, 0x08, 0x00, 0x00]);  // and eax, 0x8D5 (drop DF)
        self.b(0x50);                              // push rax
        self.b(0x9D);                              // popfq
    }
    fn add_steps(&mut self, n: u64) {
        // add qword [rbx+CTX_STEPS], n  (imm8 if n<128 else imm32)
        self.rex(true, 0, 3);
        if n < 128 { self.b(0x83); self.b(0x83); self.d32(CTX_STEPS); self.b(n as u8); }
        else { self.b(0x81); self.b(0x83); self.d32(CTX_STEPS); self.d32(n as i32); }
    }
    fn exit_to(&mut self, target: u64, n: u64, flags_live: bool) {
        if flags_live { self.spill_flags(); }
        self.mov_r_imm64(HAX, target);
        self.mov_ctx_r(CTX_RIP, HAX);
        self.add_steps(n);
        self.epilogue();
    }
    /// Self-chain: jump back to this block's body without returning to the
    /// dispatcher, keeping regs/flags in the context. A step-budget check exits
    /// to the dispatcher when the guest step limit is reached.
    fn chain_self(&mut self, body_start: usize, start: u64, n: u64, flags_live: bool) {
        if flags_live { self.spill_flags(); }
        self.add_steps(n);
        self.mov_r_ctx(HAX, CTX_STEPS);
        self.rex(true, HAX, 3); self.b(0x3B); self.b(0x83); self.d32(CTX_BUDGET); // cmp rax,[rbx+budget]
        self.bs(&[0x0F, 0x83]); let jae_at = self.code.len(); self.d32(0);        // jae exit
        self.b(0xE9); let jmp_at = self.code.len(); self.d32(0);                  // jmp body_start
        let here = self.code.len();
        self.code[jmp_at..jmp_at + 4].copy_from_slice(&((body_start as i64 - (jmp_at as i64 + 4)) as i32).to_le_bytes());
        self.code[jae_at..jae_at + 4].copy_from_slice(&((here as i64 - (jae_at as i64 + 4)) as i32).to_le_bytes());
        self.mov_r_imm64(HAX, start);
        self.mov_ctx_r(CTX_RIP, HAX);
        self.epilogue();
    }
    // compute effective address into rax
    fn addr(&mut self, a: &Addr) {
        match a {
            Addr::Mem { base, index, scale, disp, rip } => {
                if let Some(r) = rip {
                    self.mov_r_imm64(HAX, (*r as i64 + *disp) as u64);
                } else {
                    match base { Some(b) => self.mov_r_ctx(HAX, (b * 8) as i32), None => self.bs(&[0x31, 0xC0]) }
                    if let Some(i) = index {
                        self.mov_r_ctx(HCX, (i * 8) as i32);
                        if *scale > 0 { self.shift_r_imm(4, HCX, *scale, 8); }
                        self.alu_r_r(0, HAX, HCX, 8);
                    }
                    if *disp != 0 { self.alu_r_imm(0, HAX, *disp as u64, 8, false); }
                }
            }
            Addr::Reg(_) => {}
        }
        // 32-bit guests: effective addresses wrap at 4 GiB (mov eax,eax zexts)
        if self.m32 { self.b(0x89); self.b(0xC0); }
    }
    fn load_helper_off(sz: u8) -> i32 { match sz { 1 => CTX_LOAD8, 2 => CTX_LOAD16, 4 => CTX_LOAD32, _ => CTX_LOAD64 } }
    fn store_helper_off(sz: u8) -> i32 { match sz { 1 => CTX_STORE8, 2 => CTX_STORE16, 4 => CTX_STORE32, _ => CTX_STORE64 } }
    // load [addr] into rax (clobbers rcx/rdx/rsi/rdi; flags dead after)
    fn load_mem(&mut self, a: &Addr, sz: u8, flags_live: bool) {
        if flags_live { self.spill_flags(); }
        self.addr(a);
        self.mov_r_r(HSI, HAX, true);
        self.mov_r_ctx(HDI, CTX_OPAQUE);
        self.call_ctx(Self::load_helper_off(sz));
        match sz { 1 => self.movzx_r_r(HAX, HAX, 1, 4, false), 2 => self.movzx_r_r(HAX, HAX, 2, 4, false), 4 => self.mov_r_r(HAX, HAX, false), _ => {} }
    }
    // store rdx to [addr]
    fn store_mem(&mut self, a: &Addr, sz: u8, flags_live: bool) {
        if flags_live { self.spill_flags(); }
        self.addr(a);
        self.mov_r_r(HSI, HAX, true);
        self.mov_r_ctx(HDI, CTX_OPAQUE);
        self.call_ctx(Self::store_helper_off(sz));
    }
}

#[derive(Clone)]
pub(crate) enum Addr {
    Reg(usize),
    Mem { base: Option<usize>, index: Option<usize>, scale: u8, disp: i64, rip: Option<u64> },
}

pub(crate) struct Dec<'a> { pub(crate) cpu: &'a Cpu, pub(crate) rip: u64, pub(crate) m32: bool }
impl<'a> Dec<'a> {
    pub(crate) fn u8(&mut self) -> u8 { let v = self.cpu.mem.load8(self.rip); self.rip += 1; v }
    pub(crate) fn i8(&mut self) -> i8 { self.u8() as i8 }
    pub(crate) fn u16(&mut self) -> u16 { let v = self.cpu.mem.load16(self.rip); self.rip += 2; v }
    pub(crate) fn u32(&mut self) -> u32 { let v = self.cpu.mem.load32(self.rip); self.rip += 4; v }
    pub(crate) fn i32(&mut self) -> i32 { self.u32() as i32 }
    pub(crate) fn u64(&mut self) -> u64 { let v = self.cpu.mem.load64(self.rip); self.rip += 8; v }
    pub(crate) fn modrm(&mut self, rex: u8) -> (usize, Addr) {
        let m = self.u8();
        let (mod_, reg, rm) = ((m >> 6) & 3, (m >> 3) & 7, m & 7);
        let reg = reg as usize + if rex & 4 != 0 { 8 } else { 0 };
        if mod_ == 3 {
            let rm = rm as usize + if rex & 1 != 0 { 8 } else { 0 };
            return (reg, Addr::Reg(rm));
        }
        let (mut base, mut index, mut scale) = (None, None, 0u8);
        let mut disp: i64 = 0;
        let mut rip = None;
        if rm == 4 {
            let sib = self.u8();
            let (sc, ix, ba) = ((sib >> 6) & 3, (sib >> 3) & 7, sib & 7);
            scale = sc;
            let ix = ix as usize + if rex & 2 != 0 { 8 } else { 0 };
            if ix != 4 { index = Some(ix); }
            let ba = ba as usize + if rex & 1 != 0 { 8 } else { 0 };
            if mod_ == 0 && (ba & 7) == 5 { disp = self.i32() as i64; } else { base = Some(ba); }
        } else if mod_ == 0 && rm == 5 {
            disp = self.i32() as i64;
            if !self.m32 { rip = Some(self.rip); } // m32: absolute disp32
        } else {
            base = Some(rm as usize + if rex & 1 != 0 { 8 } else { 0 });
        }
        if mod_ == 1 { disp = self.i8() as i64; } else if mod_ == 2 { disp = self.i32() as i64; }
        (reg, Addr::Mem { base, index, scale, disp, rip })
    }
}

// ---- native SSE emission (stage 3) ----
// movdqu xmm(0/1), [rbx+off]  (load=true)  or  [rbx+off], xmm  (load=false)
fn movdqu_ctx(e: &mut Emitter, xmm: u8, off: i32, load: bool) {
    e.b(0xF3); e.b(0x0F); e.b(if load { 0x6F } else { 0x7F });
    e.b(0x80 | ((xmm & 7) << 3) | 3); e.d32(off);
}
// movdqu xmm, [rsp]  /  [rsp], xmm   (16-byte spill slot)
fn movdqu_rsp(e: &mut Emitter, xmm: u8, load: bool) {
    e.b(0xF3); e.b(0x0F); e.b(if load { 0x6F } else { 0x7F });
    e.b(((xmm & 7) << 3) | 4); e.b(0x24); // SIB: [rsp]
}

/// Classify an SSE encoding for native emission.
/// Returns (kind, imm8) where kind: 0=packed arith, 1=load, 2=store,
/// 3=reg-only arith (scalar or partial-load packed). None = interpret it.
fn sse_class(op2: u8, op3: u8, op16: bool, rep: u8, host: HostFeat) -> Option<(u8, bool)> {
    if op2 == 0x38 {
        if !op16 { return None; }
        match op3 {
            0x00 | 0x01..=0x0b | 0x1c | 0x1d | 0x1e => if host.ssse3 { Some((0, false)) } else { None },
            0x20..=0x25 | 0x30..=0x35 => if host.sse41 { Some((3, false)) } else { None }, // pmovsx/zx: reg only
            0x28 | 0x29 | 0x38..=0x3f | 0x40 | 0x41 => if host.sse41 { Some((0, false)) } else { None },
            _ => None, // PTEST/BLENDV* use flags or implicit xmm0 -> interpret
        }
    } else if op2 == 0x3a {
        if !op16 { return None; }
        match op3 {
            0x0f => if host.ssse3 { Some((0, true)) } else { None },       // PALIGNR
            0x08 | 0x09 | 0x0c | 0x0d | 0x0e | 0x40 | 0x41 => if host.sse41 { Some((0, true)) } else { None },
            0x0a | 0x0b => if host.sse41 { Some((3, true)) } else { None }, // ROUNDSS/SD reg only
            _ => None,
        }
    } else if rep == 0xF2 || rep == 0xF3 {
        // scalar: reg-reg only (mem forms have partial-load semantics)
        match op2 {
            0x10 | 0x11 => Some((3, false)), // MOVSS/SD reg-reg: native merge (kind 3)
            0x58 | 0x59 | 0x5c | 0x5e | 0x51 | 0x5d | 0x5f => Some((3, false)),
            0x6f | 0x7f if rep == 0xF3 => Some((if op2 == 0x6f { 1 } else { 2 }, false)), // MOVDQU
            _ => None,
        }
    } else {
        // packed PS (none) / PD (66) / integer (66)
        match op2 {
            0x10 | 0x28 => Some((1, false)),
            0x11 | 0x29 => Some((2, false)),
            0x6f if op16 => Some((1, false)), 0x7f if op16 => Some((2, false)),
            0x14 | 0x15 | 0x51 | 0x54 | 0x55 | 0x56 | 0x57 | 0x58 | 0x59 | 0x5c | 0x5d | 0x5e | 0x5f => Some((0, false)),
            0x52 | 0x53 if !op16 => Some((0, false)),
            0x5a | 0x5b | 0xe6 => Some((0, false)),
            0xc2 | 0xc6 => Some((0, true)),
            0x70 if op16 => Some((0, true)),
            0x71 | 0x72 | 0x73 if op16 => Some((4, true)), // shift group by imm8
            0x60 | 0x61 | 0x62 | 0x6c | 0x68 | 0x69 | 0x6a | 0x6d if op16 => Some((0, false)),
            0x63 | 0x67 | 0x6b | 0x64 | 0x65 | 0x66 | 0x74 | 0x75 | 0x76 if op16 => Some((0, false)),
            0xd4 | 0xfb | 0xfc | 0xfd | 0xfe | 0xf8 | 0xf9 | 0xfa if op16 => Some((0, false)),
            0xd5 | 0xe5 | 0xe4 | 0xf4 | 0xf5 | 0xdb | 0xdf | 0xeb | 0xef if op16 => Some((0, false)),
            0xdc | 0xdd | 0xec | 0xed | 0xd8 | 0xd9 | 0xe8 | 0xe9 if op16 => Some((0, false)),
            0xda | 0xde | 0xea | 0xee | 0xe0 | 0xe3 | 0xf6 if op16 => Some((0, false)),
            0xd1 | 0xd2 | 0xd3 | 0xe1 | 0xe2 | 0xf1 | 0xf2 | 0xf3 if op16 => Some((0, false)),
            _ => None,
        }
    }
}

/// Emit a packed/scalar SSE instruction natively. Returns false if the
/// encoding is not supported (caller falls back to the interpreter).
fn emit_sse(e: &mut Emitter, d: &mut Dec, op2: u8, rex: u8, op16: bool, rep: u8, live: &mut bool, host: HostFeat) -> bool {
    let three = op2 == 0x38 || op2 == 0x3a;
    let op3 = if three { d.u8() } else { 0 };
    let (kind, has_imm) = match sse_class(op2, op3, op16, rep, host) { Some(x) => x, None => return false };
    let (reg, rm) = d.modrm(rex);
    let imm = if has_imm { Some(d.u8()) } else { None };
    // native opcode bytes = exactly the guest prefix+opcode (same ISA)
    let mut native: Vec<u8> = Vec::new();
    if op16 { native.push(0x66); }
    if rep == 0xF2 { native.push(0xF2); } else if rep == 0xF3 { native.push(0xF3); }
    native.push(0x0F);
    if three { native.push(op2); native.push(op3); } else { native.push(op2); }
    // reg-only kinds require a register operand
    if kind == 3 && !matches!(rm, Addr::Reg(_)) { return false; }
    if kind == 4 {
        // shift group: rm is the dst xmm, reg is the opcode extension (/2,/4,/6...)
        let i = match rm { Addr::Reg(i) => i, _ => return false };
        let ext = (reg & 7) as u8;
        let valid = match op2 { 0x71 | 0x72 => matches!(ext, 2 | 4 | 6), 0x73 => matches!(ext, 2 | 3 | 6 | 7), _ => false };
        if !valid { return false; }
        let off = CTX_XMM + (i * 16) as i32;
        movdqu_ctx(e, 0, off, true);
        e.bs(&native); e.b(0xC0 | (ext << 3)); // op xmm0, imm8 (reg=ext, rm=xmm0)
        if let Some(im) = imm { e.b(im); }
        movdqu_ctx(e, 0, off, false);
        return true;
    }
    // scalar mov (F2/F3 10/11) only reg-reg here; mem has zero/merge semantics
    if (rep == 0xF2 || rep == 0xF3) && (op2 == 0x10 || op2 == 0x11) && !matches!(rm, Addr::Reg(_)) { return false; }
    let mem = matches!(rm, Addr::Mem { .. });
    if mem && *live { e.spill_flags(); *live = false; }


    let dst_off = CTX_XMM + (reg * 16) as i32;
    match kind {
        1 => { // load reg <- rm (full 128)
            match rm {
                Addr::Reg(i) => { movdqu_ctx(e, 0, CTX_XMM + (i * 16) as i32, true); }
                Addr::Mem { .. } => {
                    e.addr(&rm); e.mov_r_r(HSI, HAX, true); e.mov_r_ctx(HDI, CTX_OPAQUE);
                    e.bs(&[0x48, 0x8D, 0x14, 0x24]); // lea rdx,[rsp]
                    e.call_ctx(CTX_LOAD128);
                    movdqu_rsp(e, 0, true);
                }
            }
            movdqu_ctx(e, 0, dst_off, false);
        }
        2 => { // store rm <- reg
            movdqu_ctx(e, 0, dst_off, true);
            match rm {
                Addr::Reg(i) => { movdqu_ctx(e, 0, CTX_XMM + (i * 16) as i32, false); }
                Addr::Mem { .. } => {
                    movdqu_rsp(e, 0, false);
                    e.addr(&rm); e.mov_r_r(HSI, HAX, true); e.mov_r_ctx(HDI, CTX_OPAQUE);
                    e.bs(&[0x48, 0x8D, 0x14, 0x24]); // lea rdx,[rsp]
                    e.call_ctx(CTX_STORE128);
                }
            }
        }
        _ => { // 0 = packed arith, 3 = reg-only arith / scalar mov (merge)
            // MOVSS/SD store form (F2/F3 0F 11 rm,reg): dst=rm, src=reg.
            let scalar_store = (rep == 0xF2 || rep == 0xF3) && op2 == 0x11;
            let d_off = if scalar_store {
                match rm { Addr::Reg(i) => CTX_XMM + (i * 16) as i32, _ => dst_off }
            } else { dst_off };
            movdqu_ctx(e, 0, d_off, true);            // host xmm0 = dst (full)
            if scalar_store {
                movdqu_ctx(e, 1, CTX_XMM + (reg * 16) as i32, true); // host xmm1 = src(reg)
            } else {
                match rm {
                    Addr::Reg(i) => { movdqu_ctx(e, 1, CTX_XMM + (i * 16) as i32, true); }
                    Addr::Mem { .. } => {
                        e.addr(&rm); e.mov_r_r(HSI, HAX, true); e.mov_r_ctx(HDI, CTX_OPAQUE);
                        e.bs(&[0x48, 0x8D, 0x14, 0x24]);
                        e.call_ctx(CTX_LOAD128);
                        movdqu_rsp(e, 1, true);
                    }
                }
            }
            // op host_xmm0(dst), host_xmm1(src). For 0F 11 dst=rm so modrm=C8,
            // otherwise dst=reg so modrm=C1. Native scalar mov merges low lane
            // and preserves the upper lanes of dst — exactly the guest semantics.
            e.bs(&native); e.b(if scalar_store { 0xC8 } else { 0xC1 });
            if let Some(im) = imm { e.b(im); }
            movdqu_ctx(e, 0, d_off, false);           // store dst (full)
        }
    }
    true
}

const MAX_BLOCK: u64 = 64;

/// Translate one basic block starting at `start`. Returns (code, n_insns, byte_len).
/// None if the first instruction is unsupported (dispatcher will interpret it).
fn translate(cpu: &Cpu, start: u64, host: HostFeat) -> Option<(Vec<u8>, u64, u64)> {
    let m32 = cpu.mode == 32;
    let mut d = Dec { cpu, rip: start, m32 };
    let mut e = Emitter::new(m32);
    e.prologue();
    let body_start = e.code.len();
    let mut n: u64 = 0;
    let mut live = false; // host flags reflect guest flags
    // Emit a branch to `target`: if it loops back to this block, self-chain
    // (no dispatcher round-trip); otherwise exit to the dispatcher.
    macro_rules! branch_to {
        ($target:expr, $n:expr, $live:expr) => {
            if $target == start { e.chain_self(body_start, start, $n, $live); }
            else { e.exit_to($target, $n, $live); }
        };
    }

    loop {
        if n >= MAX_BLOCK { e.exit_to(d.rip, n, live); break; }
        let insn_start = d.rip;
        let mut rex = 0u8;
        let mut op16 = false;
        let mut rep = 0u8;
        let mut seg_fs_gs = false;
        loop {
            let b = cpu.mem.load8(d.rip);
            if !m32 && (0x40..=0x4f).contains(&b) { rex = b; d.rip += 1; }
            else if b == 0x66 { op16 = true; d.rip += 1; }
            else if b == 0xF2 || b == 0xF3 { rep = b; d.rip += 1; }
            else if matches!(b, 0x64 | 0x65) { seg_fs_gs = true; d.rip += 1; }
            else if matches!(b, 0x67 | 0x2e | 0x3e | 0x26 | 0x36) { d.rip += 1; }
            else { break; }
        }
        // FS/GS-relative accesses (TEB/SEH) are interpreter-only: end the block.
        if seg_fs_gs { if n == 0 { return None; } e.exit_to(insn_start, n, live); break; }
        let w = rex & 8 != 0;
        let sz: u8 = if w { 8 } else { 4 };
        // 66 is a 16-bit operand override for ALU ops (not JITed), but a
        // mandatory prefix for packed SSE (66 0F ...) — let those through.
        if op16 && cpu.mem.load8(d.rip) != 0x0F { if n == 0 { return None; } e.exit_to(insn_start, n, live); break; }
        let op = d.u8();
        n += 1;

        // helper: ensure flags loaded
        macro_rules! need_flags { () => { if !live { e.load_flags(); live = true; } } }

        match op {
            // MOV rm,r / r,rm
            0x88 | 0x89 | 0x8a | 0x8b => {
                let s = if matches!(op, 0x88 | 0x8a) { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                if s == 1 && ((reg >= 4 && reg < 8 && rex == 0) || matches!(rm, Addr::Reg(i) if i >= 4 && i < 8 && rex == 0)) {
                    if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break;
                }
                if matches!(op, 0x88 | 0x89) { // store reg -> rm
                    match rm {
                        Addr::Reg(i) => { e.mov_r_ctx(HAX, (reg * 8) as i32); store_reg(&mut e, i, s); }
                        Addr::Mem { .. } => { e.mov_r_ctx(HDX, (reg * 8) as i32); e.store_mem(&rm, s, live); live = false; }
                    }
                } else { // load rm -> reg
                    match rm {
                        Addr::Reg(i) => { e.mov_r_ctx(HAX, (i * 8) as i32); load_to_reg(&mut e, reg, s); }
                        Addr::Mem { .. } => { e.load_mem(&rm, s, live); live = false; load_to_reg(&mut e, reg, s); }
                    }
                }
            }
            // MOV r, imm
            0xb0..=0xbf => {
                let mut idx = (op - 0xb0) as usize & 7;
                if rex & 1 != 0 { idx += 8; }
                if op >= 0xb8 {
                    let imm = if w { d.u64() } else { d.u32() as u64 };
                    e.mov_r_imm64(HAX, imm); store_reg(&mut e, idx, sz);
                } else {
                    if idx >= 4 && idx < 8 && rex == 0 { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                    let imm = d.u8() as u64; e.mov_r_imm64(HAX, imm); store_reg(&mut e, idx, 1);
                }
            }
            // MOV rm, imm
            0xc6 | 0xc7 => {
                let s = if op == 0xc6 { 1 } else { sz };
                let (_reg, rm) = d.modrm(rex);
                let imm = if op == 0xc6 { d.u8() as u64 } else if w { d.i32() as i64 as u64 } else { d.u32() as u64 };
                e.mov_r_imm64(HDX, imm);
                match rm {
                    Addr::Reg(i) => { e.mov_r_r(HAX, HDX, true); store_reg(&mut e, i, s); }
                    Addr::Mem { .. } => { e.store_mem(&rm, s, live); live = false; }
                }
            }
            // ALU rm,r / r,rm
            0x00 | 0x01 | 0x02 | 0x03 | 0x08 | 0x09 | 0x0a | 0x0b |
            0x10 | 0x11 | 0x12 | 0x13 | 0x18 | 0x19 | 0x1a | 0x1b |
            0x20 | 0x21 | 0x22 | 0x23 | 0x28 | 0x29 | 0x2a | 0x2b |
            0x30 | 0x31 | 0x32 | 0x33 | 0x38 | 0x39 | 0x3a | 0x3b => {
                let s = if op & 1 == 0 { 1 } else { sz };
                let which = (op >> 3) & 7;
                let (reg, rm) = d.modrm(rex);
                let to_reg = op & 2 != 0;
                if s == 1 && ((reg >= 4 && reg < 8 && rex == 0) || matches!(rm, Addr::Reg(i) if i >= 4 && i < 8 && rex == 0)) {
                    if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break;
                }
                if which == 2 || which == 3 { need_flags!(); }
                alu_rm_reg(&mut e, which, reg, &rm, s, to_reg, &mut live);
            }
            // ALU accumulator, imm
            0x04 | 0x05 | 0x0c | 0x0d | 0x14 | 0x15 | 0x1c | 0x1d |
            0x24 | 0x25 | 0x2c | 0x2d | 0x34 | 0x35 | 0x3c | 0x3d => {
                let s = if op & 1 == 0 { 1 } else { sz };
                let which = (op >> 3) & 7;
                let imm = if s == 1 { d.u8() as u64 } else if s == 4 { d.u32() as u64 } else { d.i32() as i64 as u64 };
                if which == 2 || which == 3 { need_flags!(); }
                e.mov_r_ctx(HAX, 0);
                e.alu_r_imm(which, HAX, imm, s, false);
                live = true;
                if which != 7 { store_reg(&mut e, 0, s); }
            }
            // ALU rm, imm
            0x80 | 0x81 | 0x83 => {
                let s = if op == 0x80 { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                let imm = if op == 0x80 { d.u8() as u64 } else if op == 0x83 { d.i8() as i64 as u64 } else { d.i32() as i64 as u64 };
                if which == 2 || which == 3 { need_flags!(); }
                match rm {
                    Addr::Reg(i) => {
                        e.mov_r_ctx(HAX, (i * 8) as i32);
                        e.alu_r_imm(which, HAX, imm, s, op == 0x83 || op == 0x80);
                        live = true;
                        if which != 7 { store_reg(&mut e, i, s); }
                    }
                    Addr::Mem { .. } => {
                        e.load_mem(&rm, s, live); live = false;
                        e.alu_r_imm(which, HAX, imm, s, op == 0x83 || op == 0x80); live = true;
                        if which != 7 {
                            e.mov_r_r(HDX, HAX, true);
                            e.store_mem(&rm, s, live); live = false;
                        }
                    }
                }
            }
            // TEST
            0x84 | 0x85 => {
                let s = if op == 0x84 { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                e.mov_r_ctx(HCX, (reg * 8) as i32);
                match rm {
                    Addr::Reg(i) => { e.mov_r_ctx(HAX, (i * 8) as i32); }
                    Addr::Mem { .. } => { e.load_mem(&rm, s, live); live = false; }
                }
                e.alu_r_r(4, HAX, HCX, s); live = true; // AND (test), no store
                // test uses AND semantics but we must not write result; alu_r_r(4) computes flags only here since we don't store
            }
            0xa8 | 0xa9 => {
                let s = if op == 0xa8 { 1 } else { sz };
                let imm = if s == 1 { d.u8() as u64 } else { d.u32() as u64 };
                e.mov_r_ctx(HAX, 0); e.alu_r_imm(4, HAX, imm, s, false); live = true;
            }
            // INC/DEC rm (FE/FF /0 /1)
            0xfe | 0xff => {
                let s = if op == 0xfe { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                match reg & 7 {
                    0 | 1 => {
                        let which = if reg & 7 == 0 { 0 } else { 5 }; // add 1 / sub 1
                        // INC/DEC preserve CF: emulate via add/sub then restore CF is complex;
                        // native inc/dec preserve CF too, so use native opcode.
                        match rm {
                            Addr::Reg(i) => {
                                e.mov_r_ctx(HAX, (i * 8) as i32);
                                e.rex(s == 8, 0, HAX); e.b(0xFF); e.b(0xC0 | (((reg & 7) << 3) as u8) | (HAX & 7));
                                live = true; store_reg(&mut e, i, s);
                            }
                            Addr::Mem { .. } => {
                                e.load_mem(&rm, s, live); live = false;
                                e.rex(s == 8, 0, HAX); e.b(0xFF); e.b(0xC0 | (((reg & 7) << 3) as u8) | (HAX & 7));
                                live = true;
                                e.mov_r_r(HDX, HAX, true); e.store_mem(&rm, s, live); live = false;
                            }
                        }
                        let _ = which;
                    }
                    2 => { // CALL indirect (reg or mem)
                        if live { e.spill_flags(); live = false; }
                        match rm {
                            Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32),
                            Addr::Mem { .. } => { e.addr(&rm); e.mov_r_r(HSI, HAX, true); e.mov_r_ctx(HDI, CTX_OPAQUE); e.call_ctx(if m32 { CTX_LOAD32 } else { CTX_LOAD64 }); }
                        }
                        e.mov_ctx_r(CTX_RIP, HAX);
                        push_rip(&mut e, d.rip);
                        e.add_steps(n); e.epilogue(); break;
                    }
                    4 => { // JMP indirect (reg or mem)
                        if live { e.spill_flags(); live = false; }
                        match rm {
                            Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32),
                            Addr::Mem { .. } => { e.addr(&rm); e.mov_r_r(HSI, HAX, true); e.mov_r_ctx(HDI, CTX_OPAQUE); e.call_ctx(if m32 { CTX_LOAD32 } else { CTX_LOAD64 }); }
                        }
                        e.mov_ctx_r(CTX_RIP, HAX);
                        e.add_steps(n); e.epilogue(); break;
                    }
                    6 => { // PUSH rm
                        let v = match rm { Addr::Reg(i) => { e.mov_r_ctx(HDX, (i * 8) as i32); }, Addr::Mem { .. } => { e.load_mem(&rm, if m32 { 4 } else { 8 }, live); live = false; e.mov_r_r(HDX, HAX, true); } };
                        let _ = v;
                        push_rdx(&mut e, live); live = false;
                    }
                    _ => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                }
            }
            0x40..=0x4f => { // m32 only: INC/DEC r32 (x64 consumes these as REX)
                let i = (op & 7) as usize;
                e.mov_r_ctx(HAX, (i * 8) as i32);
                e.b(0xFF); e.b(0xC0 | (if op < 0x48 { 0u8 } else { 8u8 }) | (HAX & 7));
                live = true; store_reg(&mut e, i, 4);
            }
            0x50..=0x57 => { let i = (op - 0x50) as usize + if rex & 1 != 0 { 8 } else { 0 }; e.mov_r_ctx(HDX, (i * 8) as i32); push_rdx(&mut e, live); live = false; }
            0x58..=0x5f => { let i = (op - 0x58) as usize + if rex & 1 != 0 { 8 } else { 0 }; pop_to(&mut e, i, live); live = false; }
            0x6a => { let v = d.i8() as i64 as u64; e.mov_r_imm64(HDX, v); push_rdx(&mut e, live); live = false; }
            0x68 => { let v = d.i32() as i64 as u64; e.mov_r_imm64(HDX, v); push_rdx(&mut e, live); live = false; }
            0x8d => { // LEA
                let (reg, rm) = d.modrm(rex);
                if let Addr::Mem { .. } = rm { e.addr(&rm); store_reg(&mut e, reg, sz); }
                else { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
            }
            0x69 | 0x6b => { // IMUL r, rm, imm
                let (reg, rm) = d.modrm(rex);
                let imm = if op == 0x6b { d.i8() as i64 as u64 } else { d.i32() as i64 as u64 };
                match rm { Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32), Addr::Mem { .. } => { e.load_mem(&rm, sz, live); live = false; } }
                // imul rax, rax, imm via 69/6b on host:
                e.rex(sz == 8, HAX, HAX); e.b(if op == 0x6b { 0x6B } else { 0x69 }); e.b(0xC0 | ((HAX & 7) << 3) | (HAX & 7));
                if op == 0x6b { e.b(imm as u8); } else { e.d32(imm as i32); }
                live = true; store_reg(&mut e, reg, sz);
            }
            // shifts
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 => {
                let s = if matches!(op, 0xc0 | 0xd0 | 0xd2) { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which == 6 { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                let cnt_imm = if matches!(op, 0xc0 | 0xc1) { Some(d.u8()) } else if matches!(op, 0xd0 | 0xd1) { Some(1) } else { None };
                if which == 2 || which == 3 { need_flags!(); } // RCL/RCR read CF
                match rm {
                    Addr::Reg(i) => {
                        e.mov_r_ctx(HAX, (i * 8) as i32);
                        if which == 2 || which == 3 { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                        match cnt_imm { Some(c) => e.shift_r_imm(which, HAX, c, s), None => { e.mov_r_ctx(HCX, (RCX * 8) as i32); e.shift_r_cl(which, HAX, s); } }
                        live = true; store_reg(&mut e, i, s);
                    }
                    Addr::Mem { .. } => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                }
            }
            0x0f => {
                let op2 = d.u8();
                match op2 {
                    0x80..=0x8f => { // Jcc rel32
                        let rel = d.i32(); let target = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                        need_flags!();
                        let cc = op2 - 0x80;
                        e.bs(&[0x0F, 0x80 + cc]); let at = e.code.len(); e.d32(0);
                        e.exit_to(d.rip, n, true);            // fallthrough
                        let taken = e.code.len();
                        e.code[at..at + 4].copy_from_slice(&((taken as i64 - (at as i64 + 4)) as i32).to_le_bytes());
                        branch_to!(target, n, true);
                        break;
                    }
                    0x40..=0x4f => { // CMOVcc
                        let (reg, rm) = d.modrm(rex); need_flags!();
                        e.mov_r_ctx(HAX, (reg * 8) as i32);
                        match rm { Addr::Reg(i) => e.mov_r_ctx(HCX, (i * 8) as i32), Addr::Mem { .. } => { e.load_mem(&rm, sz, live); live = false; e.mov_r_r(HCX, HAX, true); e.load_flags(); live = true; } }
                        e.cmovcc(op2 - 0x40, HAX, HCX, sz); store_reg(&mut e, reg, sz);
                    }
                    0x90..=0x9f => { // SETcc
                        let (_r, rm) = d.modrm(rex); need_flags!();
                        e.setcc(op2 - 0x90, HAX); e.movzx_r_r(HAX, HAX, 1, 4, false);
                        match rm { Addr::Reg(i) => store_reg(&mut e, i, 1), Addr::Mem { .. } => { e.mov_r_r(HDX, HAX, true); e.store_mem(&rm, 1, live); live = false; } }
                    }
                    0xb6 | 0xb7 | 0xbe | 0xbf => { // MOVZX/MOVSX
                        let src_sz = if matches!(op2, 0xb6 | 0xbe) { 1 } else { 2 };
                        let sign = matches!(op2, 0xbe | 0xbf);
                        let (reg, rm) = d.modrm(rex);
                        match rm { Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32), Addr::Mem { .. } => { e.load_mem(&rm, src_sz, live); live = false; } }
                        e.movzx_r_r(HAX, HAX, src_sz, sz, sign); store_reg(&mut e, reg, sz);
                    }
                    0xaf => { // IMUL r, rm
                        let (reg, rm) = d.modrm(rex);
                        e.mov_r_ctx(HAX, (reg * 8) as i32);
                        match rm { Addr::Reg(i) => e.imul_r_r(HAX, i as u8, sz), Addr::Mem { .. } => { e.mov_r_ctx(HCX, (reg * 8) as i32); e.load_mem(&rm, sz, live); live = false; e.imul_r_r(HCX, HAX, sz); e.mov_r_r(HAX, HCX, true); } }
                        live = true; store_reg(&mut e, reg, sz);
                    }
                    0x1f => { let (_r, _rm) = d.modrm(rex); } // multi-byte NOP
                    _ => {
                        if !emit_sse(&mut e, &mut d, op2, rex, op16, rep, &mut live, host) {
                            if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break;
                        }
                    }
                }
            }
            0x70..=0x7f => { // Jcc rel8
                let rel = d.i8(); let target = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                need_flags!();
                let cc = op - 0x70;
                e.bs(&[0x0F, 0x80 + cc]); let at = e.code.len(); e.d32(0);
                e.exit_to(d.rip, n, true);
                let taken = e.code.len();
                e.code[at..at + 4].copy_from_slice(&((taken as i64 - (at as i64 + 4)) as i32).to_le_bytes());
                branch_to!(target, n, true);
                break;
            }
            0xeb => { let rel = d.i8(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64)); branch_to!(t, n, live); break; }
            0xe9 => { let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64)); branch_to!(t, n, live); break; }
            0xe8 => { // CALL rel
                let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                if live { e.spill_flags(); live = false; }
                push_rip(&mut e, d.rip);
                e.exit_to(t, n, false); break;
            }
            0xc3 => { // RET
                if live { e.spill_flags(); live = false; }
                e.mov_r_ctx(HSI, (RSP * 8) as i32); e.mov_r_ctx(HDI, CTX_OPAQUE);
                e.call_ctx(if m32 { CTX_LOAD32 } else { CTX_LOAD64 });
                e.mov_ctx_r(CTX_RIP, HAX);
                if m32 { e.bs(&[0x83, 0x83]); e.d32((RSP * 8) as i32); e.b(4); } // add dword [rsp],4
                else { e.rex(true, 0, 3); e.bs(&[0x83, 0x83]); e.d32((RSP * 8) as i32); e.b(8); }
                e.add_steps(n); e.epilogue(); break;
            }
            0xc2 => { // RET imm16
                let extra = d.u16();
                if live { e.spill_flags(); live = false; }
                e.mov_r_ctx(HSI, (RSP * 8) as i32); e.mov_r_ctx(HDI, CTX_OPAQUE);
                e.call_ctx(if m32 { CTX_LOAD32 } else { CTX_LOAD64 });
                e.mov_ctx_r(CTX_RIP, HAX);
                e.mov_r_ctx(HAX, (RSP * 8) as i32);
                if m32 { e.alu_r_imm(0, HAX, 4 + extra as u64, 4, false); }
                else { e.alu_r_imm(0, HAX, 8 + extra as u64, 8, false); }
                e.mov_ctx_r((RSP * 8) as i32, HAX);
                e.add_steps(n); e.epilogue(); break;
            }
            0x90 => {} // NOP
            0x98 => { // CWDE / CDQE
                e.mov_r_ctx(HAX, 0);
                if sz == 8 { e.rex(true, HAX, HAX); e.b(0x63); e.b(0xC0); store_reg(&mut e, 0, 8); } // movsxd rax,eax
                else { e.movzx_r_r(HAX, HAX, 2, 4, true); store_reg(&mut e, 0, 4); } // movsx eax,ax
            }
            0x99 => { // CDQ / CQO (sign-extend rax into rdx; rax unchanged)
                e.mov_r_ctx(HAX, 0);
                if sz == 8 { e.rex(true, 0, 0); } e.b(0x99);
                e.mov_ctx_r((RDX * 8) as i32, HDX);
            }
            0xf6 | 0xf7 => {
                let s = if op == 0xf6 { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                match reg & 7 {
                    2 => { // NOT
                        match rm { Addr::Reg(i) => { e.mov_r_ctx(HAX, (i * 8) as i32); e.rex(s == 8, 0, HAX); e.b(0xF7); e.b(0xD0 | (HAX & 7)); store_reg(&mut e, i, s); }, Addr::Mem { .. } => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; } }
                    }
                    3 => { // NEG
                        match rm { Addr::Reg(i) => { e.mov_r_ctx(HAX, (i * 8) as i32); e.rex(s == 8, 0, HAX); e.b(0xF7); e.b(0xD8 | (HAX & 7)); live = true; store_reg(&mut e, i, s); }, Addr::Mem { .. } => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; } }
                    }
                    0 => { // TEST imm
                        let imm = if s == 1 { d.u8() as u64 } else { d.u32() as u64 };
                        match rm { Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32), Addr::Mem { .. } => { e.load_mem(&rm, s, live); live = false; } }
                        e.alu_r_imm(4, HAX, imm, s, false); live = true;
                    }
                    _ => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
                }
            }
            0x63 => {
                if m32 { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; } // ARPL: interpreter
                let (reg, rm) = d.modrm(rex); match rm { Addr::Reg(i) => e.mov_r_ctx(HAX, (i * 8) as i32), Addr::Mem { .. } => { e.load_mem(&rm, 4, live); live = false; } } e.rex(true, HAX, HAX); e.b(0x63); e.b(0xC0); store_reg(&mut e, reg, sz); }
            0x86 | 0x87 => { // XCHG
                let s = if op == 0x86 { 1 } else { sz };
                let (reg, rm) = d.modrm(rex);
                if let Addr::Reg(i) = rm {
                    e.mov_r_ctx(HAX, (reg * 8) as i32); e.mov_r_ctx(HCX, (i * 8) as i32);
                    store_reg(&mut e, i, s); // write old reg to i (approx for full sz)
                    e.mov_r_r(HAX, HCX, true); store_reg(&mut e, reg, s);
                } else { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
            }
            0xf8 => { need_flags!(); e.b(0xF8); } // CLC
            0xf9 => { need_flags!(); e.b(0xF9); } // STC
            0xf5 => { need_flags!(); e.b(0xF5); } // CMC
            0x9c => { // PUSHF
                if live { e.spill_flags(); live = false; }
                e.mov_r_ctx(HDX, CTX_FLAGS); push_rdx(&mut e, false);
            }
            0x9d => { // POPF (pop into flags, no guest GPR touched)
                if live { e.spill_flags(); live = false; }
                e.mov_r_ctx(HSI, (RSP * 8) as i32); e.mov_r_ctx(HDI, CTX_OPAQUE);
                e.call_ctx(if m32 { CTX_LOAD32 } else { CTX_LOAD64 });
                e.mov_r_ctx(HCX, (RSP * 8) as i32);
                if m32 { e.alu_r_imm(0, HCX, 4, 4, true); } else { e.alu_r_imm(0, HCX, 8, 8, true); }
                e.mov_ctx_r((RSP * 8) as i32, HCX);
                e.bs(&[0x25, 0xD5, 0x0C, 0x00, 0x00]); // and eax, 0xCD5 (CF/PF/AF/ZF/SF/DF/OF)
                e.mov_ctx_r(CTX_FLAGS, HAX);
            }
            _ => { if n == 1 { return None; } e.exit_to(insn_start, n - 1, live); break; }
        }
    }

    let byte_len = d.rip - start;
    Some((e.code, n, byte_len))
}

// store rax into guest register i with width s (preserving upper bits for s<4)
fn store_reg(e: &mut Emitter, i: usize, s: u8) {
    let off = (i * 8) as i32;
    match s {
        8 | 4 => e.mov_ctx_r(off, HAX), // 32-bit writes zero-extend (rax already zero-ext)
        2 => {
            // 16-bit store: mov [rbx+off], ax  (66 89) — preserves upper bits
            e.b(0x66); e.rex(false, HAX, 3); e.b(0x89); e.b(0x80 | ((HAX & 7) << 3) | 3); e.d32(off);
        }
        _ => {
            // 8-bit store: mov [rbx+off], al
            e.rex(false, HAX, 3); e.b(0x88); e.b(0x80 | ((HAX & 7) << 3) | 3); e.d32(off);
        }
    }
}

// load rax (already width-masked) into guest reg i with width s
fn load_to_reg(e: &mut Emitter, i: usize, s: u8) {
    let off = (i * 8) as i32;
    match s {
        8 | 4 => e.mov_ctx_r(off, HAX),
        2 => { e.b(0x66); e.rex(false, HAX, 3); e.b(0x89); e.b(0x80 | ((HAX & 7) << 3) | 3); e.d32(off); }
        _ => { e.rex(false, HAX, 3); e.b(0x88); e.b(0x80 | ((HAX & 7) << 3) | 3); e.d32(off); }
    }
}

fn push_rdx(e: &mut Emitter, live: bool) {
    if live { e.spill_flags(); }
    e.mov_r_ctx(HSI, (RSP * 8) as i32);
    if e.m32 {
        e.alu_r_imm(5, HSI, 4, 4, true); // sub esi,4 — wraps at 4 GiB + zero-extends
        e.mov_ctx_r((RSP * 8) as i32, HSI);
        e.mov_r_ctx(HDI, CTX_OPAQUE);
        e.call_ctx(CTX_STORE32);
    } else {
        e.alu_r_imm(5, HSI, 8, 8, true); // sub rsi, 8
        e.mov_ctx_r((RSP * 8) as i32, HSI);
        e.mov_r_ctx(HDI, CTX_OPAQUE);
        e.call_ctx(CTX_STORE64);
    }
}
fn push_rip(e: &mut Emitter, ret: u64) {
    e.mov_r_imm64(HDX, ret);
    push_rdx(e, false);
}
fn pop_to(e: &mut Emitter, i: usize, live: bool) {
    if live { e.spill_flags(); }
    e.mov_r_ctx(HSI, (RSP * 8) as i32);
    e.mov_r_ctx(HDI, CTX_OPAQUE);
    e.call_ctx(if e.m32 { CTX_LOAD32 } else { CTX_LOAD64 });
    if i < 16 { e.mov_ctx_r((i * 8) as i32, HAX); }
    e.mov_r_ctx(HCX, (RSP * 8) as i32);
    if e.m32 { e.alu_r_imm(0, HCX, 4, 4, true); } else { e.alu_r_imm(0, HCX, 8, 8, true); }
    e.mov_ctx_r((RSP * 8) as i32, HCX);
}

/// Guest branch target: 32-bit guests wrap at 4 GiB.
fn tgt(m32: bool, t: u64) -> u64 { if m32 { t & 0xFFFF_FFFF } else { t } }

// ALU between reg and rm. to_reg: dst=reg, src=rm; else dst=rm, src=reg.
fn alu_rm_reg(e: &mut Emitter, which: u8, reg: usize, rm: &Addr, s: u8, to_reg: bool, live: &mut bool) {
    match rm {
        Addr::Reg(i) => {
            let (dst, src) = if to_reg { (reg, *i) } else { (*i, reg) };
            e.mov_r_ctx(HAX, (dst * 8) as i32);
            e.mov_r_ctx(HCX, (src * 8) as i32);
            e.alu_r_r(which, HAX, HCX, s);
            *live = true;
            if which != 7 { store_reg(e, dst, s); }
        }
        Addr::Mem { .. } => {
            if to_reg {
                e.load_mem(rm, s, *live); *live = false;
                e.mov_r_r(HCX, HAX, true);          // src value
                e.mov_r_ctx(HAX, (reg * 8) as i32); // dst value
                if which == 2 || which == 3 { e.load_flags(); }
                e.alu_r_r(which, HAX, HCX, s); *live = true;
                if which != 7 { store_reg(e, reg, s); }
            } else {
                // dst = mem: load, alu, store back (address recomputed)
                e.load_mem(rm, s, *live); *live = false;
                e.mov_r_ctx(HCX, (reg * 8) as i32);
                if which == 2 || which == 3 { e.load_flags(); }
                e.alu_r_r(which, HAX, HCX, s); *live = true;
                if which != 7 {
                    // stash result to spill slot [rsp+8] (helper calls clobber scratch)
                    e.bs(&[0x48, 0x89, 0x44, 0x24, 0x08]); // mov [rsp+8], rax
                    e.spill_flags(); *live = false;
                    e.bs(&[0x48, 0x8B, 0x54, 0x24, 0x08]); // mov rdx, [rsp+8]
                    e.store_mem(rm, s, false);
                }
            }
        }
    }
}

// ---- the JIT cache + dispatcher ----
struct Block {
    func: unsafe extern "C" fn(*mut JitCtx),
    n: u64,
    sig: [u8; 24],
    sig_len: usize,
    code_len: usize,
    exec: u64,
}

#[derive(Clone, Copy)]
pub struct HostFeat { pub ssse3: bool, pub sse41: bool }

pub struct Jit {
    pool: ExecPool,
    blocks: HashMap<u64, Block>,
    pub compiles: u64,
    pub hits: u64,
    pub fallbacks: u64,
    pub enabled: bool,
    host: HostFeat,
    /// Stage 10: scalable cache — evict cold blocks (compacting the hot ones)
    /// instead of wiping everything when the cache/pool fills up.
    pub evictions: u64,
    pub max_blocks: usize,
}

impl Jit {
    pub fn new() -> Jit {
        let mut pool = ExecPool::new(16 * 1024 * 1024);
        let mut host = HostFeat { ssse3: false, sse41: false };
        if cfg!(target_arch = "x86_64") {
            // Tiny CPUID stub: mov eax,1; push rbx; cpuid; mov [rdi],ecx;
            // mov [rdi+4],edx; pop rbx; ret.  ECX.9=SSSE3, ECX.19=SSE4.1.
            let stub: &[u8] = &[0xB8,1,0,0,0, 0x53, 0x0F,0xA2, 0x89,0x0F, 0x89,0x57,0x04, 0x5B, 0xC3];
            if let Some(ptr) = pool.alloc(stub) {
                let f: extern "C" fn(*mut u32) = unsafe { std::mem::transmute(ptr) };
                let mut out = [0u32; 2];
                f(out.as_mut_ptr());
                host.ssse3 = out[0] & (1 << 9) != 0;
                host.sse41 = out[0] & (1 << 19) != 0;
            }
        }
        Jit { pool, blocks: HashMap::new(), compiles: 0, hits: 0, fallbacks: 0, enabled: cfg!(target_arch = "x86_64") || cfg!(target_arch = "aarch64"), host, evictions: 0, max_blocks: 8192 }
    }

    /// Build a JIT with a custom block-cache capacity (tests / tuning).
    pub fn with_max_blocks(n: usize) -> Jit {
        let mut j = Jit::new();
        j.max_blocks = n.max(16);
        j
    }

    /// Hottest blocks by execution count: (rip, exec_count, guest_insns).
    pub fn hot_blocks(&self, top: usize) -> Vec<(u64, u64, u64)> {
        let mut v: Vec<(u64, u64, u64)> = self.blocks.iter()
            .map(|(&rip, b)| (rip, b.exec, b.n)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(top);
        v
    }

    /// Compact the cache: keep the hottest half of the blocks (copying their
    /// machine code into a fresh pool) and drop the cold half. Self-chain
    /// jumps are block-relative, so copied code stays valid.
    fn evict_cold(&mut self) {
        let mut order: Vec<(u64, u64)> = self.blocks.iter().map(|(&r, b)| (r, b.exec)).collect();
        order.sort_by(|a, b| b.1.cmp(&a.1));
        let keep = (order.len() / 2).max(1);
        let mut saved: Vec<(u64, Vec<u8>, u64, [u8; 24], usize, u64)> = Vec::new();
        for &(rip, exec) in order.iter().take(keep) {
            let b = &self.blocks[&rip];
            let bytes = unsafe { std::slice::from_raw_parts(b.func as *const u8, b.code_len) }.to_vec();
            saved.push((rip, bytes, b.n, b.sig, b.sig_len, exec));
        }
        self.blocks.clear();
        self.pool.reset();
        for (rip, bytes, n, sig, sig_len, exec) in saved {
            let len = bytes.len();
            if let Some(ptr) = self.pool.alloc(&bytes) {
                let func: unsafe extern "C" fn(*mut JitCtx) = unsafe { std::mem::transmute(ptr) };
                self.blocks.insert(rip, Block { func, n, sig, sig_len, code_len: len, exec });
            }
        }
        self.evictions += 1;
    }

    fn signature(cpu: &Cpu, rip: u64, len: u64) -> ([u8; 24], usize) {
        let n = (len.min(24)) as usize;
        let mut sig = [0u8; 24];
        for k in 0..n { sig[k] = cpu.mem.load8(rip + k as u64); }
        (sig, n)
    }

    fn get_block(&mut self, cpu: &Cpu) -> Option<usize> {
        let rip = cpu.rip;
        if let Some(b) = self.blocks.get_mut(&rip) {
            let (sig, n) = Self::signature(cpu, rip, b.sig_len as u64);
            if sig[..n] == b.sig[..n] { self.hits += 1; b.exec += 1; return Some(rip as usize); }
            self.blocks.remove(&rip);
        }
        // compile
        let tr = if cfg!(target_arch = "aarch64") { crate::jit_a64::translate_a64(cpu, rip) }
                 else { translate(cpu, rip, self.host) };
        let (code, n, byte_len) = match tr { Some(t) => t, None => { self.fallbacks += 1; return None; } };
        if self.blocks.len() >= self.max_blocks || self.pool.used + code.len() + 64 > self.pool.cap {
            self.evict_cold();
        }
        let ptr = self.pool.alloc(&code)?;
        let func: unsafe extern "C" fn(*mut JitCtx) = unsafe { std::mem::transmute(ptr) };
        let (sig, sig_len) = Self::signature(cpu, rip, byte_len);
        self.blocks.insert(rip, Block { func, n, sig, sig_len, code_len: code.len(), exec: 1 });
        self.compiles += 1;
        Some(rip as usize)
    }
}

/// Run a CPU with the JIT, falling back to the interpreter as needed.
pub fn run_jit(cpu: &mut Cpu, jit: &mut Jit) -> Result<u64> {
    if !jit.enabled || (cpu.mode != 64 && cpu.mode != 32) {
        return cpu.run();
    }
    while !cpu.halted && cpu.steps < cpu.max_steps {
        // Win32 thunk? (CALL was emitted as push+exit by the JIT)
        if cpu.jit_dispatch_thunk() { cpu.steps += 1; continue; }
        cpu.sched_tick(); // guest-thread preemption at block granularity
        let key = jit.get_block(cpu);
        match key {
            Some(k) => {
                let func = jit.blocks.get(&(k as u64)).unwrap().func;
                let mut ctx = JitCtx::new(&mut cpu.mem);
                ctx.r = cpu.r; ctx.flags = cpu.flags; ctx.rip = cpu.rip;
                ctx.xmm = cpu.xmm;
                ctx.budget = cpu.max_steps.saturating_sub(cpu.steps);
                unsafe { func(&mut ctx); }
                cpu.r = ctx.r; cpu.flags = ctx.flags; cpu.rip = ctx.rip;
                cpu.xmm = ctx.xmm;
                cpu.steps += ctx.steps;
            }
            None => { cpu.step_guarded()?; cpu.steps += 1; }
        }
    }
    if cpu.steps >= cpu.max_steps && !cpu.halted {
        return Err(crate::error::Error::Fault("step limit exceeded".into()));
    }
    Ok(cpu.steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RAX, RBX, RCX, RDX, RSP};
    use crate::memory::GuestMemory;

    #[test]
    fn jit_cache_evicts_cold_and_keeps_hot() {
        if !cfg!(target_arch = "x86_64") { return; }
        let mut c = Cpu::new(GuestMemory::new());
        c.mem.map(0x1000, 0x4000);
        c.r[RSP] = 0x80000;
        // 64 distinct blocks: mov eax, imm32 ; ret  (6 bytes each, 16 apart).
        for i in 0..64u64 {
            let a = 0x1000 + i * 16;
            c.mem.write(a, &[0xB8]);
            c.mem.w32(a + 1, i as u32);
            c.mem.w8(a + 5, 0xC3);
        }
        let mut jit = Jit::with_max_blocks(16);
        // Make block 0 hot.
        c.rip = 0x1000;
        for _ in 0..50 { let _ = jit.get_block(&c); }
        // Flood with cold blocks to force several evictions.
        for i in 1..64u64 {
            c.rip = 0x1000 + i * 16;
            let _ = jit.get_block(&c);
        }
        assert!(jit.evictions >= 1, "expected eviction, got {}", jit.evictions);
        assert!(jit.blocks.len() <= jit.max_blocks + 1);
        // The hot block (rip 0x1000) must survive among the hottest.
        let hot = jit.hot_blocks(8);
        assert!(hot.iter().any(|&(r, _, _)| r == 0x1000), "hot block evicted: {:?}", hot);
        // Correctness after compaction: re-fetch + run the hot block.
        c.rip = 0x1000;
        let k = jit.get_block(&c).expect("hot block recompilable");
        let func = jit.blocks.get(&(k as u64)).unwrap().func;
        let mut ctx = JitCtx::new(&mut c.mem);
        ctx.r = c.r; ctx.rip = c.rip; ctx.budget = 100;
        unsafe { func(&mut ctx); }
        assert_eq!(ctx.r[RAX], 0);
    }

    fn prep(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mem.write(0x1000, code);
        c.rip = 0x1000;
        c.r[RSP] = 0x80000;
        c
    }
    fn equiv(code: &[u8]) {
        let mut a = prep(code);
        let mut b = prep(code);
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.r, b.r, "registers differ\n interp={:?}\n jit   ={:?}", a.r, b.r);
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "flags differ");
        assert_eq!(a.exit_code, b.exit_code, "exit differs");
        assert_eq!(a.output, b.output, "output differs");
    }

    // ---- 32-bit guest differential tests (stage 2) ----
    fn prep32(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        c.mem.write(0x1000, code);
        c.rip = 0x1000;
        c.r[RSP] = 0x80000;
        c
    }
    fn equiv32(code: &[u8]) {
        let mut a = prep32(code);
        let mut b = prep32(code);
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.r, b.r, "r32 differ\n interp={:?}\n jit   ={:?}", a.r, b.r);
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "flags32 differ");
        assert_eq!(a.exit_code, b.exit_code, "exit32 differs");
        assert_eq!(a.output, b.output, "output32 differs");
        assert!(jit.compiles > 0, "nothing was JITed");
    }

    #[test]
    fn jit32_sum_loop() {
        equiv32(&[
            0x31,0xDB, 0xB9, 1,0,0,0,
            0x01,0xCB, 0xFF,0xC1, 0x83,0xF9,0x0B, 0x75,0xF7, 0xF4,
        ]);
    }

    #[test]
    fn jit32_inc_dec_single_byte() {
        // 0x40..0x4F are INC/DEC r32 in 32-bit mode (REX in x64)
        equiv32(&[
            0xB8, 5,0,0,0,        // mov eax,5
            0x40,                 // inc eax -> 6
            0x48, 0x48,           // dec eax twice -> 4
            0xBB, 7,0,0,0,        // mov ebx,7
            0x43,                 // inc ebx -> 8
            0x4F,                 // dec edi -> -1 (zero-ext 0xFFFFFFFF)
            0xF4,
        ]);
    }

    #[test]
    fn jit32_memory_absolute() {
        // mod=0 rm=5 is absolute disp32 in m32 (RIP-relative in x64)
        equiv32(&[
            0xC7,0x05, 0x00,0x20,0,0, 0x78,0x56,0x34,0x12, // mov [0x2000],0x12345678
            0x8B,0x1D, 0x00,0x20,0,0,                      // mov ebx,[0x2000]
            0xB8, 0x00,0x20,0,0,                           // mov eax,0x2000
            0x8B,0x08,                                     // mov ecx,[eax]
            0x89,0x58,0x04,                                // mov [eax+4],ebx
            0xF4,
        ]);
    }

    #[test]
    fn jit32_array_sum_loop() {
        let code: &[u8] = &[
            0x31,0xC0, 0x31,0xC9,
            0xBB, 0x00,0x30,0,0,        // mov ebx,0x3000 (loop)
            0x03,0x04,0x8B,             // add eax,[ebx+ecx*4]
            0xFF,0xC1, 0x83,0xF9,0x08, 0x75,0xF1, 0xF4,
        ];
        let mut a = prep32(code);
        let mut b = prep32(code);
        for i in 0..8u32 { a.mem.w32(0x3000 + i as u64 * 4, (i + 1) * 3); b.mem.w32(0x3000 + i as u64 * 4, (i + 1) * 3); }
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.r, b.r);
        assert_eq!(b.r[RAX], 108);
    }

    #[test]
    fn jit32_call_ret() {
        // 4-byte return addresses on the guest stack
        equiv32(&[
            0xB8, 3,0,0,0,        // mov eax,3
            0xE8, 0x02,0,0,0,     // call +2
            0xF4, 0x90,0x90,
            0x83,0xC0,0x07,       // sub: add eax,7
            0xC3,                 // ret (pops 4)
        ]);
    }

    #[test]
    fn jit32_push_pop_imm() {
        equiv32(&[
            0xB8, 6,0,0,0,        // mov eax,6
            0x68, 0x11,0x22,0x33,0x44, // push 0x44332211
            0x50,                 // push eax
            0x6A, 0xFF,           // push -1 (sign-ext to 32)
            0x5B,                 // pop ebx -> 0xFFFFFFFF
            0x59,                 // pop ecx -> 6
            0x5A,                 // pop edx -> 0x44332211
            0x6B,0xC0,0x07,       // imul eax,eax,7
            0xF4,
        ]);
    }

    #[test]
    fn jit32_shifts_neg_not() {
        equiv32(&[
            0xB8, 1,0,0,0,        // mov eax,1
            0xC1,0xE0,0x1F,       // shl eax,31 -> 0x80000000
            0xD1,0xF8,            // sar eax,1  -> 0xC0000000
            0xF7,0xD8,            // neg eax
            0xF7,0xD0,            // not eax
            0xB9, 0xF0,0xFF,0xFF,0xFF,
            0xD3,0xE1,            // shl ecx,cl (cl=0xF0 -> masked 16)
            0xF4,
        ]);
    }

    #[test]
    fn jit32_adc_sbb_chain() {
        equiv32(&[
            0x31,0xC0,            // xor eax,eax
            0x83,0xE8,0x01,       // sub eax,1 (CF=1)
            0xBA, 5,0,0,0,        // mov edx,5
            0x83,0xDA,0x00,       // sbb edx,0 -> 4
            0x83,0xFA,0x05,       // cmp edx,5 (CF=1)
            0x83,0xD2,0x00,       // adc edx,0 -> 5
            0xF4,
        ]);
    }

    #[test]
    fn jit32_cmov_setcc() {
        equiv32(&[
            0xB8, 3,0,0,0, 0xBB, 9,0,0,0,
            0x83,0xF8,0x03, 0x0F,0x44,0xD8,  // cmove ebx,eax
            0x83,0xF8,0x04, 0x0F,0x94,0xC2,  // sete dl
            0x0F,0xB6,0xD2,                  // movzx edx,dl
            0x0F,0x45,0xC3,                  // cmovne eax,ebx
            0xF4,
        ]);
    }

    #[test]
    fn jit32_stdcall_thunk_exit() {
        // ExitProcess(42) through a real thunk: stdcall callee-pop must match.
        let mut code: Vec<u8> = vec![0x6A, 42]; // push 42
        let target = (win32::THUNK_BASE32 + win32::TH_EXITPROCESS as u64 * win32::THUNK_STRIDE) as u32;
        let next = 0x1000 + code.len() as u32 + 5;
        code.push(0xE8); code.extend_from_slice(&target.wrapping_sub(next).to_le_bytes());
        code.push(0xF4);
        let mut a = prep32(&code);
        let mut b = prep32(&code);
        win32::register_builtins(&mut a);
        win32::register_builtins(&mut b);
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.exit_code, Some(42));
        assert_eq!(b.exit_code, Some(42));
        assert_eq!(a.r[RSP], b.r[RSP], "stdcall stack cleanup differs");
        assert_eq!(a.r[RSP], 0x80000, "stack not restored");
    }

    // ---- packed SSE differential tests (stage 3) ----
    fn pack4(a: u32, b: u32, c: u32, d: u32) -> u128 {
        (a as u128) | ((b as u128) << 32) | ((c as u128) << 64) | ((d as u128) << 96)
    }
    fn equiv_sse(code: &[u8], init: &[(usize, u128)], max_fb: u64) {
        let mut a = prep(code);
        let mut b = prep(code);
        for &(r, v) in init { a.xmm[r] = v; b.xmm[r] = v; }
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.xmm, b.xmm, "xmm differ\n interp={:?}\n jit   ={:?}", a.xmm, b.xmm);
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "sse flags differ");
        assert!(jit.compiles > 0, "nothing JITed");
        assert!(jit.fallbacks <= max_fb, "SSE fell back {} times (max {})", jit.fallbacks, max_fb);
    }

    #[test]
    fn jit_sse_addps_mulps() {
        // movaps xmm2,xmm0 ; addps xmm0,xmm1 ; mulps xmm0,xmm2 ; hlt
        equiv_sse(&[0x0F,0x28,0xD0, 0x0F,0x58,0xC1, 0x0F,0x59,0xC2, 0xF4],
            &[(0, pack4(0x3F800000,0x40000000,0x40400000,0x40800000)),
              (1, pack4(0x41200000,0x41A00000,0x42000000,0x42200000))], 1);
    }

    #[test]
    fn jit_sse_packed_int() {
        // paddd xmm0,xmm1 ; psubd xmm0,xmm2 ; pxor xmm0,xmm3 ; por xmm0,xmm4
        equiv_sse(&[0x66,0x0F,0xFE,0xC1, 0x66,0x0F,0xFA,0xC2, 0x66,0x0F,0xEF,0xC3, 0x66,0x0F,0xEB,0xC4, 0xF4],
            &[(0, pack4(10,20,30,40)), (1, pack4(1,2,3,4)), (2, pack4(5,5,5,5)),
              (3, pack4(0xFF,0,0xFF,0)), (4, pack4(0x100,0x200,0,0))], 1);
    }

    #[test]
    fn jit_sse_shuffle() {
        // shufps xmm0,xmm1,0x1B ; pshufd xmm2,xmm0,0x1B ; unpcklps xmm0,xmm2
        equiv_sse(&[0x0F,0xC6,0xC1,0x1B, 0x66,0x0F,0x70,0xD0,0x1B, 0x0F,0x14,0xC2, 0xF4],
            &[(0, pack4(10,11,12,13)), (1, pack4(20,21,22,23))], 1);
    }

    #[test]
    fn jit_sse_cmpps() {
        // cmpps xmm0,xmm1,LT(1) ; cmpps xmm2,xmm3,UNORD(3)
        equiv_sse(&[0x0F,0xC2,0xC1,0x01, 0x0F,0xC2,0xD3,0x03, 0xF4],
            &[(0, pack4(0x3F800000,0x40A00000,0x7FC00000,0x40400000)),
              (1, pack4(0x40000000,0x40A00000,0x3F800000,0x3F800000)),
              (2, pack4(0x3F800000,0x7FC00000,0,0)), (3, pack4(0,0x40000000,0,0))], 1);
    }

    #[test]
    fn jit_sse_shifts_pack() {
        // pslld xmm0,4 ; psrad xmm0,2 ; packssdw xmm0,xmm1 ; pcmpeqb xmm0,xmm2
        equiv_sse(&[0x66,0x0F,0x72,0xF0,0x04, 0x66,0x0F,0x72,0xE0,0x02, 0x66,0x0F,0x6B,0xC1, 0x66,0x0F,0x74,0xC2, 0xF4],
            &[(0, pack4(1,0x80000000,70000,4)), (1, pack4(100,200,300,400)), (2, pack4(0,0,0,0))], 1);
    }

    #[test]
    fn jit_sse_mem_load_store() {
        // movups xmm0,[0x3000] ; addps xmm0,xmm1 ; movups [0x3100],xmm0
        let mut a = prep(&[0x0F,0x10,0x04,0x25,0x00,0x30,0,0, 0x0F,0x58,0xC1, 0x0F,0x11,0x04,0x25,0x00,0x31,0,0, 0xF4]);
        let mut b = prep(&[0x0F,0x10,0x04,0x25,0x00,0x30,0,0, 0x0F,0x58,0xC1, 0x0F,0x11,0x04,0x25,0x00,0x31,0,0, 0xF4]);
        let v = pack4(0x3F800000,0x40000000,0x40400000,0x40800000);
        a.mem.store128(0x3000, v); b.mem.store128(0x3000, v);
        let one = pack4(0x3F800000,0x3F800000,0x3F800000,0x3F800000);
        a.xmm[1] = one; b.xmm[1] = one;
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.xmm[0], b.xmm[0]);
        assert_eq!(a.mem.load128(0x3100), b.mem.load128(0x3100));
        assert!(jit.fallbacks <= 1);
    }

    #[test]
    fn jit_sse_scalar() {
        // addss xmm0,xmm1 ; mulss xmm0,xmm1 (upper lanes preserved)
        equiv_sse(&[0xF3,0x0F,0x58,0xC1, 0xF3,0x0F,0x59,0xC1, 0xF4],
            &[(0, pack4(0x40000000,0xDEADBEEF,0x12345678,0x9ABCDEF0)),
              (1, pack4(0x40400000,0,0,0))], 1);
    }

    #[test]
    fn jit_sse_scalar_mov_merge() {
        // movss xmm0,xmm1 (merge low32, keep upper96) ; movsd xmm2,xmm3 (merge low64)
        equiv_sse(&[0xF3,0x0F,0x10,0xC1, 0xF2,0x0F,0x10,0xD3, 0xF4],
            &[(0, pack4(0xAAAAAAAA,0xBBBBBBBB,0xCCCCCCCC,0xDDDDDDDD)),
              (1, pack4(0x3F800000,0x11111111,0x22222222,0x33333333)),
              (2, 0x123456789ABCDEF0_1122334455667788u128),
              (3, 0x4000000000000000_9988776655443322u128)], 1);
    }

    #[test]
    fn jit_sse_ssse3_pshufb() {
        // pshufb xmm0,xmm1 (reverse) — only if host SSSE3
        let mut a = prep(&[0x66,0x0F,0x38,0x00,0xC1, 0xF4]);
        let mut b = prep(&[0x66,0x0F,0x38,0x00,0xC1, 0xF4]);
        let mut av = 0u128; let mut mv = 0u128;
        for i in 0..16u128 { av |= (i + 1) << (i * 8); mv |= (15 - i) << (i * 8); }
        a.xmm[0] = av; b.xmm[0] = av; a.xmm[1] = mv; b.xmm[1] = mv;
        a.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(a.xmm[0], b.xmm[0]);
    }

    #[test]
    fn jit_sse41_round_blend_dpp() {
        // roundps xmm0,xmm1,0 (nearest) ; blendps xmm0,xmm2,0x5 ; dpps xmm0,xmm3,0xF1
        equiv_sse(&[0x66,0x0F,0x3A,0x08,0xC1,0x00, 0x66,0x0F,0x3A,0x0C,0xC2,0x05, 0x66,0x0F,0x3A,0x40,0xC3,0xF1, 0xF4],
            &[(1, pack4(0x3FC00000,0x40200000,0xBFC00000,0x4019999A)),
              (2, pack4(0x41200000,0,0x42000000,0)),
              (3, pack4(0x40A00000,0x40C00000,0x40E00000,0x41000000))], 1);
    }

    #[test]
    fn jit_sum_loop() {
        // sum 1..10 = 55 in ebx, then hlt
        equiv(&[
            0x31,0xDB,                         // xor ebx,ebx
            0xB9, 1,0,0,0,                     // mov ecx,1
            0x01,0xCB,                         // add ebx,ecx  (loop)
            0xFF,0xC1,                         // inc ecx
            0x83,0xF9,0x0B,                    // cmp ecx,11
            0x75,0xF7,                         // jne loop (-9)
            0xF4,
        ]);
    }

    #[test]
    fn jit_alu_flags_setcc() {
        equiv(&[
            0xB8, 5,0,0,0,                     // mov eax,5
            0x83,0xF8,0x05,                    // cmp eax,5
            0x0F,0x94,0xC2,                    // sete dl
            0x0F,0xB6,0xD2,                    // movzx edx,dl
            0x83,0xC0,0x03,                    // add eax,3
            0x0F,0x9C,0xC3,                    // setl bl
            0x0F,0xB6,0xDB,                    // movzx ebx,bl
            0xF4,
        ]);
    }

    #[test]
    fn jit_memory_load_store() {
        equiv(&[
            0x48,0xC7,0xC0, 0x00,0x20,0,0,     // mov rax,0x2000
            0x48,0xC7,0x00, 0x78,0x56,0x34,0x12, // mov qword [rax],0x12345678
            0x48,0x8B,0x18,                    // mov rbx,[rax]
            0x8B,0x48,0x04,                    // mov ecx,[rax+4]
            0xF4,
        ]);
    }

    #[test]
    fn jit_array_sum_loop() {
        // sum 8 dwords at 0x3000 into eax using indexed loads in a loop
        let mut c = prep(&[
            0x31,0xC0,                         // xor eax,eax
            0x31,0xC9,                         // xor ecx,ecx
            0x48,0xBB, 0x00,0x30,0,0,0,0,0,0,  // mov rbx,0x3000  (loop)
            0x03,0x04,0x8B,                    // add eax,[rbx+rcx*4]
            0xFF,0xC1,                         // inc ecx
            0x83,0xF9,0x08,                    // cmp ecx,8
            0x75,0xEC,                         // jne loop (-20)
            0xF4,
        ]);
        for i in 0..8u32 { c.mem.w32(0x3000 + i as u64 * 4, (i + 1) * 3); }
        let mut b = prep(&[
            0x31,0xC0, 0x31,0xC9,
            0x48,0xBB, 0x00,0x30,0,0,0,0,0,0,
            0x03,0x04,0x8B, 0xFF,0xC1, 0x83,0xF9,0x08, 0x75,0xEC, 0xF4,
        ]);
        for i in 0..8u32 { b.mem.w32(0x3000 + i as u64 * 4, (i + 1) * 3); }
        c.run().unwrap();
        let mut jit = Jit::new();
        run_jit(&mut b, &mut jit).unwrap();
        assert_eq!(c.r[RAX], b.r[RAX]);
        assert_eq!(b.r[RAX], 108); // 3*(1+..+8)=3*36
    }

    #[test]
    fn jit_call_ret() {
        // call a subroutine that adds 7 to eax, return
        equiv(&[
            0xB8, 3,0,0,0,                     // mov eax,3
            0xE8, 0x02,0,0,0,                  // call +2 (skip the hlt+pad to sub)
            0xF4,                              // hlt
            0x90,0x90,                         // pad (call lands here? adjust)
            0x83,0xC0,0x07,                    // sub: add eax,7
            0xC3,                              // ret
        ]);
    }

    #[test]
    fn jit_shifts() {
        equiv(&[
            0xB8, 1,0,0,0,                     // mov eax,1
            0xC1,0xE0,0x04,                    // shl eax,4
            0xD1,0xE8,                         // shr eax,1
            0xB9, 0xF0,0xFF,0xFF,0xFF,         // mov ecx,-16
            0xD1,0xF9,                         // sar ecx,1
            0xF4,
        ]);
    }

    #[test]
    fn jit_push_pop_imul_neg() {
        equiv(&[
            0xB8, 6,0,0,0,                     // mov eax,6
            0x50,                              // push rax
            0x6B,0xC0,0x07,                    // imul eax,eax,7
            0x5B,                              // pop rbx
            0xF7,0xD8,                         // neg eax
            0xF7,0xD3,                         // neg ebx
            0xF4,
        ]);
    }

    #[test]
    fn jit_movzx_movsx_movsxd() {
        equiv(&[
            0xB8, 0xFF,0xFF,0xFF,0xFF,         // mov eax,-1
            0x0F,0xB6,0xD8,                    // movzx ebx,al  -> 255
            0x0F,0xBE,0xC8,                    // movsx ecx,al  -> -1
            0x48,0x63,0xD1,                    // movsxd rdx,ecx -> -1
            0xF4,
        ]);
    }

    #[test]
    fn jit_adc_sbb_chain() {
        equiv(&[
            0x48,0x31,0xC0,                    // xor rax,rax
            0x48,0x83,0xE8,0x01,               // sub rax,1 (CF=1)
            0x48,0xBA, 5,0,0,0,0,0,0,0,        // mov rdx,5
            0x48,0x83,0xDA,0x00,               // sbb rdx,0 -> 4
            0x48,0x83,0xFA,0x05,               // cmp rdx,5 (CF=1)
            0x48,0x83,0xD2,0x00,               // adc rdx,0 -> 5
            0xF4,
        ]);
    }

    #[test]
    fn jit_cmovcc() {
        equiv(&[
            0xB8, 3,0,0,0,                     // mov eax,3
            0xBB, 9,0,0,0,                     // mov ebx,9
            0x83,0xF8,0x03,                    // cmp eax,3
            0x0F,0x44,0xD8,                    // cmove ebx,eax  -> 3
            0x83,0xF8,0x04,                    // cmp eax,4
            0x0F,0x45,0xC3,                    // cmovne eax,ebx -> 3
            0xF4,
        ]);
    }
}
