//! x86-64 / x86 interpreter — the correctness-first translation core.
//!
//! A from-scratch decoder + executor. It runs on ANY host architecture
//! (including ARM64) because it interprets x86 semantics in pure Rust. A future
//! dynarec backend (x86→ARM64 JIT, in the spirit of FEX/Box64) can replace the
//! hot path without changing the memory model, the Win32 layer or the loader.
//!
//! Coverage: full integer core (ALU/flags, shifts/rotates, IMUL/MUL/DIV/IDIV,
//! Jcc/SETcc/CMOVcc, CALL/RET/PUSH/POP, LEA, MOVZX/MOVSX/MOVSXD, string ops with
//! REP/REPE/REPNE, bit ops, SHLD/SHRD, XADD/CMPXCHG/BSWAP, LOOP, ENTER/LEAVE,
//! CPUID/RDTSC), 16-bit operand size, high-byte registers, an SSE2 subset
//! (XMM moves, scalar single/double arithmetic, conversions, comparisons,
//! packed logic) and a 32-bit execution mode.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::memory::{GuestMemory, MASK64};
use crate::win32;

// RFLAGS bits we model
pub const CF: u64 = 1;
pub const PF: u64 = 4;
pub const AF: u64 = 0x10;
pub const ZF: u64 = 0x40;
pub const SF: u64 = 0x80;
pub const DF: u64 = 0x400;
pub const OF: u64 = 0x800;
const FLAGS_MASK: u64 = CF | PF | AF | ZF | SF | DF | OF;

// General register indices
pub const RAX: usize = 0; pub const RCX: usize = 1; pub const RDX: usize = 2;
pub const RBX: usize = 3; pub const RSP: usize = 4; pub const RBP: usize = 5;
pub const RSI: usize = 6; pub const RDI: usize = 7;

#[derive(Clone, Copy)]
pub(crate) enum Rm { Reg(usize), Mem(u64) }

#[inline]
pub fn mask(sz: u8) -> u64 {
    if sz >= 8 { MASK64 } else { (1u64 << (sz as u32 * 8)) - 1 }
}

#[inline]
pub fn sext(v: u64, sz: u8) -> u64 {
    let bits = sz as u32 * 8;
    let v = v & mask(sz);
    if bits < 64 && (v & (1u64 << (bits - 1))) != 0 {
        v.wrapping_sub(1u64 << bits)
    } else {
        v
    }
}

#[inline]
fn parity(v: u64) -> bool { (v as u8).count_ones() % 2 == 0 }

pub struct Cpu {
    pub mem: GuestMemory,
    pub r: [u64; 16],
    pub xmm: [u128; 16],
    pub mxcsr: u32,
    /// x87 FPU stack (legacy floating point used by 32-bit games).
    pub fpu: crate::x87::X87,
    pub rip: u64,
    pub flags: u64,
    /// Execution mode: 64 (long) or 32 (legacy protected).
    pub mode: u8,
    pub halted: bool,
    pub exit_code: Option<u32>,
    pub output: Vec<u8>,
    pub echo_stdout: bool,
    pub thunks: HashMap<u64, u32>,
    pub thunk_labels: HashMap<u32, String>,
    pub warnings: Vec<String>,
    pub last_error: u32,
    pub alloc_brk: u64,
    pub image_base: u64,
    pub max_steps: u64,
    pub steps: u64,
    /// Wall-clock reference for QueryPerformanceCounter / GetTickCount64.
    pub start: std::time::Instant,
    /// Optional live display (set by `simorgh game`); Present/GetKeys use it.
    pub display: Option<crate::display::Shared>,
    /// Open host files keyed by guest HANDLE (CreateFile/ReadFile/WriteFile).
    pub files: HashMap<u64, std::fs::File>,
    pub finds: HashMap<u64, crate::fs::FindState>,
    /// Next file handle to hand out (starts above the std pseudo-handles).
    pub next_handle: u64,
    /// Guest command-line string pointer (GetCommandLineA).
    pub cmdline_ptr: u64,
    pub unhandled_filter: u64,
    /// Guest threads (empty until the first thread-related call).
    pub threads: Vec<crate::sched::GuestThread>,
    pub cur_thread: usize,
    pub sync_objs: std::collections::HashMap<u64, crate::sched::SyncObj>,
    pub crit_secs: std::collections::HashMap<u64, crate::sched::CritSec>,
    pub tls_bitmap: u64,
    pub sched_quantum: u32,
    /// Nesting depth of call_guest callbacks; scheduling is suppressed inside.
    pub in_callback: u32,
    /// Segment bases for FS (x86 TEB) / GS (x64 TEB).
    pub fs_base: u64,
    pub gs_base: u64,
    pub peb_base: u64,
    /// Per-instruction segment override base (added to memory operands).
    pub cur_seg: u64,
    /// Set by SEH/RtlUnwind to redirect control flow after a thunk returns.
    pub redirect_rip: Option<u64>,
    /// Win32 windowing state (user32).
    pub windows: std::collections::HashMap<u64, crate::window::Window>,
    pub classes: std::collections::HashMap<String, crate::window::WinClass>,
    pub class_atoms: std::collections::HashMap<u64, String>,
    pub msgq: Vec<crate::window::Msg>,
    pub next_hwnd: u64,
    pub next_atom: u64,
    pub screen_w: i32,
    pub screen_h: i32,
    pub last_keys: u32,
    /// Scratch page for SEH EXCEPTION_RECORD/CONTEXT construction.
    pub seh_scratch: u64,
    /// Loaded guest modules (EXE + DLLs) for the dynamic loader.
    pub modules: Vec<crate::loader::LoadedModule>,
    /// Built-in system DLL name -> synthetic HMODULE (thunk-backed).
    pub builtin_modules: std::collections::HashMap<String, u64>,
    /// Next free stub-thunk id for unresolved imports.
    pub next_stub: u32,
    /// Graphics subsystem (GDI / DirectDraw / D3D7) — stage 4.
    pub gfx: crate::gdi::Gfx,
    pub vk: crate::vulkan::VkState,
    pub audio: crate::audio::Audio,
    pub input: crate::input::Input,
    /// Stage 8: registry / COM / shell / file-mapping / env state.
    pub registry: crate::registry::Registry,
    pub com_init: u32,
    pub com_model: u32,
    pub taskmem: std::collections::HashMap<u64, u64>,
    pub filemaps: std::collections::HashMap<u64, crate::win32::FileMap>,
    pub views: std::collections::HashMap<u64, crate::win32::MapView>,
    pub next_map: u64,
    pub env: std::collections::HashMap<String, String>,
    pub cur_dir: String,
    pub heap_sizes: std::collections::HashMap<u64, u64>,
    pub next_heap: u64,
    /// Host-side name of the main executable (GetModuleFileName).
    pub exe_path: String,
    /// Stage 9: registered x64 unwind tables (.pdata + RtlAddFunctionTable).
    pub func_tables: Vec<crate::unwind::FuncTable>,
    /// Stage 9: module TLS blocks (one entry per image with a TLS directory).
    pub tls_modules: Vec<crate::sched::TlsModule>,
    pub next_tls_index: u32,
    /// Stage 9: PEB_LDR_DATA address (0 until first sync).
    pub ldr_base: u64,
    /// Stage 9: resource handles (FindResource) and locked resource VAs.
    pub resources: HashMap<u64, crate::rsrc::ResRef>,
    pub res_locks: HashMap<u64, u64>,
    pub next_res: u64,
    /// Stage 9: resource-loaded icons/menus (handle -> info).
    pub res_icons: HashMap<u64, crate::rsrc::ResIcon>,
    pub next_icon: u64,
    pub res_menus: HashMap<u64, u64>,
    pub next_menu: u64,
    /// Stage 10: profiling — count Win32 thunk calls when enabled.
    pub profiling: bool,
    pub thunk_counts: HashMap<u32, u64>,
    /// REX byte of the instruction currently being decoded (0 = none). Used to
    /// distinguish AH/CH/DH/BH (no REX) from SPL/BPL/SIL/DIL (with REX).
    cur_rex: u8,
}

impl Cpu {
    pub fn new(mem: GuestMemory) -> Cpu {
        Cpu {
            mem, r: [0; 16], xmm: [0; 16], mxcsr: 0x1F80, fpu: crate::x87::X87::new(), rip: 0, flags: 0x2,
            mode: 64, halted: false, exit_code: None,
            output: Vec::new(), echo_stdout: false, thunks: HashMap::new(),
            thunk_labels: HashMap::new(), warnings: Vec::new(),
            last_error: 0, alloc_brk: 0x2000_0000, image_base: 0,
            max_steps: 5_000_000, steps: 0, start: std::time::Instant::now(),
            display: None, files: HashMap::new(), finds: HashMap::new(), next_handle: 0x100, cmdline_ptr: 0, unhandled_filter: 0,
            threads: Vec::new(), cur_thread: 0, sync_objs: HashMap::new(), crit_secs: HashMap::new(),
            tls_bitmap: 0, sched_quantum: 4, in_callback: 0,
            fs_base: 0, gs_base: 0, peb_base: 0, cur_seg: 0, redirect_rip: None,
            windows: HashMap::new(), classes: HashMap::new(), class_atoms: HashMap::new(),
            msgq: Vec::new(), next_hwnd: 0x1_0001, next_atom: 0xC001,
            screen_w: 1024, screen_h: 768, last_keys: 0, seh_scratch: 0,
            func_tables: Vec::new(), tls_modules: Vec::new(), next_tls_index: 0,
            ldr_base: 0, resources: HashMap::new(), res_locks: HashMap::new(),
            next_res: 0x7000_0000, res_icons: HashMap::new(), next_icon: 0x1_1000,
            res_menus: HashMap::new(), next_menu: 0x1_2000,
            profiling: false, thunk_counts: HashMap::new(),
            modules: Vec::new(), builtin_modules: std::collections::HashMap::new(),
            gfx: crate::gdi::Gfx::new(),
            vk: crate::vulkan::VkState::new(),
            audio: crate::audio::Audio::new(),
            input: crate::input::Input::new(),
            registry: crate::registry::Registry::new(),
            com_init: 0, com_model: 0,
            taskmem: std::collections::HashMap::new(),
            filemaps: std::collections::HashMap::new(),
            views: std::collections::HashMap::new(),
            next_map: 0x5000,
            env: crate::win32::seed_env(),
            cur_dir: String::from("C:\\game"),
            heap_sizes: std::collections::HashMap::new(),
            next_heap: 0x00AB_0000,
            next_stub: win32::STUB_BASE, exe_path: String::from("app.exe"), cur_rex: 0,
        }
    }

    // ---- registers ----
    #[inline]
    pub fn get(&self, idx: usize, sz: u8) -> u64 {
        if sz == 1 {
            if idx >= 4 && idx < 8 && self.cur_rex == 0 {
                return (self.r[idx - 4] >> 8) & 0xFF; // AH/CH/DH/BH
            }
            return self.r[idx] & 0xFF;
        }
        self.r[idx] & mask(sz)
    }
    #[inline]
    pub fn set(&mut self, idx: usize, sz: u8, v: u64) {
        match sz {
            8 => self.r[idx] = v,
            4 => self.r[idx] = v & 0xFFFF_FFFF, // 32-bit writes zero-extend
            2 => self.r[idx] = (self.r[idx] & !0xFFFF) | (v & 0xFFFF),
            _ => {
                if idx >= 4 && idx < 8 && self.cur_rex == 0 {
                    let b = idx - 4;
                    self.r[b] = (self.r[b] & !0xFF00) | ((v & 0xFF) << 8);
                } else {
                    self.r[idx] = (self.r[idx] & !0xFF) | (v & 0xFF);
                }
            }
        }
    }

    #[inline] fn flag(&self, f: u64) -> bool { self.flags & f != 0 }
    #[inline] pub(crate) fn setflag(&mut self, f: u64, on: bool) {
        if on { self.flags |= f; } else { self.flags &= !f; }
    }

    fn logic_flags(&mut self, res: u64, sz: u8) {
        let r = res & mask(sz);
        let sign = 1u64 << (sz as u32 * 8 - 1);
        self.setflag(ZF, r == 0);
        self.setflag(SF, r & sign != 0);
        self.setflag(PF, parity(r));
        self.setflag(CF, false);
        self.setflag(OF, false);
    }

    fn add_flags(&mut self, a: u64, b: u64, res: u128, sz: u8) {
        let m = mask(sz) as u128;
        let sign = 1u64 << (sz as u32 * 8 - 1);
        let r = (res as u64) & mask(sz);
        self.setflag(ZF, r == 0);
        self.setflag(SF, r & sign != 0);
        self.setflag(PF, parity(r));
        self.setflag(CF, res > m);
        self.setflag(OF, (!(a ^ b) & (a ^ r)) & sign != 0);
    }

    fn sub_flags(&mut self, a: u64, b: u128, sz: u8) -> u64 {
        let sign = 1u64 << (sz as u32 * 8 - 1);
        let r = ((a as u128).wrapping_sub(b) & mask(sz) as u128) as u64;
        self.setflag(ZF, r == 0);
        self.setflag(SF, r & sign != 0);
        self.setflag(PF, parity(r));
        self.setflag(CF, (a as u128) < b);
        self.setflag(OF, ((a ^ (b as u64)) & (a ^ r)) & sign != 0);
        r
    }

    // ---- fetch (allocation-free fast path) ----
    #[inline] fn u8(&mut self) -> u8 { let v = self.mem.load8(self.rip); self.rip = self.rip.wrapping_add(1); v }
    #[inline] fn i8(&mut self) -> i8 { self.u8() as i8 }
    #[inline] fn u16(&mut self) -> u16 { let v = self.mem.load16(self.rip); self.rip = self.rip.wrapping_add(2); v }
    #[inline] fn u32(&mut self) -> u32 { let v = self.mem.load32(self.rip); self.rip = self.rip.wrapping_add(4); v }
    #[inline] fn i32(&mut self) -> i32 { self.u32() as i32 }
    #[inline] fn u64(&mut self) -> u64 { let v = self.mem.load64(self.rip); self.rip = self.rip.wrapping_add(8); v }

    // ---- stack (operand-size aware for 32-bit mode) ----
    #[inline]
    fn push(&mut self, v: u64) {
        if self.mode == 32 {
            self.r[RSP] = self.r[RSP].wrapping_sub(4) & 0xFFFF_FFFF;
            let sp = self.r[RSP];
            self.mem.w32(sp, v as u32);
        } else {
            self.r[RSP] = self.r[RSP].wrapping_sub(8);
            let sp = self.r[RSP];
            self.mem.w64(sp, v);
        }
    }
    #[inline]
    fn pop(&mut self) -> u64 {
        if self.mode == 32 {
            let sp = self.r[RSP];
            let v = self.mem.r32(sp) as u64;
            self.r[RSP] = self.r[RSP].wrapping_add(4) & 0xFFFF_FFFF;
            v
        } else {
            let sp = self.r[RSP];
            let v = self.mem.r64(sp);
            self.r[RSP] = self.r[RSP].wrapping_add(8);
            v
        }
    }

    // ---- modrm / sib (mode-aware) ----
    pub(crate) fn modrm(&mut self, rex: u8) -> (usize, Rm) {
        let m = self.u8();
        let (mod_, reg, rm) = ((m >> 6) & 3, (m >> 3) & 7, m & 7);
        let reg = reg as usize + if rex & 4 != 0 { 8 } else { 0 };
        if mod_ == 3 {
            let rm = rm as usize + if rex & 1 != 0 { 8 } else { 0 };
            return (reg, Rm::Reg(rm));
        }
        let mut addr: u64 = 0;
        if rm == 4 {
            let sib = self.u8();
            let (scale, index, base) = ((sib >> 6) & 3, (sib >> 3) & 7, sib & 7);
            let index = index as usize + if rex & 2 != 0 { 8 } else { 0 };
            let base = base as usize + if rex & 1 != 0 { 8 } else { 0 };
            if index != 4 {
                let iv = if self.mode == 32 { self.r[index] & 0xFFFF_FFFF } else { self.r[index] };
                addr = addr.wrapping_add(iv << scale);
            }
            if mod_ == 0 && (base & 7) == 5 {
                addr = addr.wrapping_add(self.i32() as i64 as u64);
            } else {
                let bv = if self.mode == 32 { self.r[base] & 0xFFFF_FFFF } else { self.r[base] };
                addr = addr.wrapping_add(bv);
            }
        } else if mod_ == 0 && rm == 5 {
            let disp = self.i32();
            addr = if self.mode == 32 { disp as u32 as u64 }
                   else { self.rip.wrapping_add(disp as i64 as u64) };
            return (reg, Rm::Mem(addr));
        } else {
            let rm = rm as usize + if rex & 1 != 0 { 8 } else { 0 };
            let bv = if self.mode == 32 { self.r[rm] & 0xFFFF_FFFF } else { self.r[rm] };
            addr = addr.wrapping_add(bv);
        }
        if mod_ == 1 {
            addr = addr.wrapping_add(self.i8() as i64 as u64);
        } else if mod_ == 2 {
            addr = addr.wrapping_add(self.i32() as i64 as u64);
        }
        if self.mode == 32 { addr &= 0xFFFF_FFFF; }
        (reg, Rm::Mem(addr))
    }

    #[inline]
    pub(crate) fn read_rm(&self, rm: Rm, sz: u8) -> u64 {
        match rm { Rm::Reg(i) => self.get(i, sz), Rm::Mem(a) => self.mem.read_sz(a.wrapping_add(self.cur_seg), sz) }
    }
    #[inline]
    fn write_rm(&mut self, rm: Rm, sz: u8, v: u64) {
        match rm { Rm::Reg(i) => self.set(i, sz, v), Rm::Mem(a) => self.mem.write_sz(a.wrapping_add(self.cur_seg), sz, v) }
    }

    fn cond(&self, cc: u8) -> bool {
        let f = |x: u64| self.flag(x);
        match cc {
            0 => f(OF), 1 => !f(OF), 2 => f(CF), 3 => !f(CF),
            4 => f(ZF), 5 => !f(ZF), 6 => f(CF) || f(ZF), 7 => !(f(CF) || f(ZF)),
            8 => f(SF), 9 => !f(SF), 10 => f(PF), 11 => !f(PF),
            12 => f(SF) != f(OF), 13 => f(SF) == f(OF),
            14 => f(ZF) || (f(SF) != f(OF)), 15 => !f(ZF) && (f(SF) == f(OF)),
            _ => false,
        }
    }

    // ---- ALU ----
    fn alu(&mut self, which: usize, a: u64, b: u64, sz: u8) -> u64 {
        let m = mask(sz);
        match which {
            0 => { let r = a as u128 + b as u128; self.add_flags(a, b, r, sz); (r as u64) & m }
            1 => { let r = a | b; self.logic_flags(r, sz); r & m }
            2 => { let c = if self.flag(CF) { 1 } else { 0 }; let r = a as u128 + b as u128 + c; self.add_flags(a, b, r, sz); (r as u64) & m }
            3 => { let c = if self.flag(CF) { 1u128 } else { 0 }; self.sub_flags(a, b as u128 + c, sz) }
            4 => { let r = a & b; self.logic_flags(r, sz); r & m }
            5 => self.sub_flags(a, b as u128, sz),
            6 => { let r = a ^ b; self.logic_flags(r, sz); r & m }
            7 => self.sub_flags(a, b as u128, sz),
            _ => 0,
        }
    }

    fn shift(&mut self, which: usize, rm: Rm, sz: u8, cnt: u8) -> Result<()> {
        let cnt = cnt & if sz >= 8 { 0x3f } else { 0x1f };
        if cnt == 0 { return Ok(()); }
        let bits = sz as u32 * 8;
        let v = self.read_rm(rm, sz);
        match which {
            0 => { // ROL
                let c = cnt as u32 % bits;
                let r = if c == 0 { v } else { ((v << c) | (v >> (bits - c))) & mask(sz) };
                self.write_rm(rm, sz, r);
                self.setflag(CF, r & 1 != 0);
                if cnt == 1 { self.setflag(OF, (r & 1 != 0) != (r & (1u64 << (bits - 1)) != 0)); }
            }
            1 => { // ROR
                let c = cnt as u32 % bits;
                let r = if c == 0 { v } else { ((v >> c) | (v << (bits - c))) & mask(sz) };
                self.write_rm(rm, sz, r);
                self.setflag(CF, r & (1u64 << (bits - 1)) != 0);
                if cnt == 1 {
                    let msb = r & (1u64 << (bits - 1)) != 0;
                    let msb1 = r & (1u64 << (bits - 2)) != 0;
                    self.setflag(OF, msb != msb1);
                }
            }
            2 => { // RCL (rotate through carry, left)
                let c = cnt as u32 % (bits + 1);
                let mut val = v; let mut cf = self.flag(CF);
                for _ in 0..c {
                    let ncf = (val >> (bits - 1)) & 1 != 0;
                    val = ((val << 1) | (cf as u64)) & mask(sz);
                    cf = ncf;
                }
                self.write_rm(rm, sz, val);
                self.setflag(CF, cf);
                if cnt == 1 { self.setflag(OF, cf != ((val >> (bits - 1)) & 1 != 0)); }
            }
            3 => { // RCR (rotate through carry, right)
                let c = cnt as u32 % (bits + 1);
                let mut val = v; let mut cf = self.flag(CF);
                if cnt == 1 { self.setflag(OF, cf != ((val >> (bits - 1)) & 1 != 0)); }
                for _ in 0..c {
                    let ncf = val & 1 != 0;
                    val = (val >> 1) | ((cf as u64) << (bits - 1));
                    cf = ncf;
                }
                self.write_rm(rm, sz, val);
                self.setflag(CF, cf);
            }
            4 => { // SHL
                let r = v.wrapping_shl(cnt as u32);
                self.write_rm(rm, sz, r);
                self.logic_flags(r, sz);
                // CF is the last bit shifted out = bit (bits - cnt) of v.
                // (Shifting by cnt-1 here was off by one and lost the carry.)
                self.setflag(CF, ((v as u128) << cnt) & (1u128 << bits) != 0);
            }
            5 => { // SHR
                let r = v >> cnt;
                self.write_rm(rm, sz, r);
                self.logic_flags(r, sz);
                self.setflag(CF, (v >> (cnt - 1)) & 1 != 0);
            }
            7 => { // SAR
                let sv = sext(v, sz) as i64;
                let r = (sv >> cnt) as u64;
                self.write_rm(rm, sz, r);
                self.logic_flags(r, sz);
                self.setflag(CF, (sv >> (cnt - 1)) & 1 != 0);
            }
            _ => return Err(Error::Unsupported(format!("shift /{which}"))),
        }
        Ok(())
    }

    fn div(&mut self, signed: bool, rm: Rm, sz: u8) -> Result<()> {
        let mut divisor = self.read_rm(rm, sz);
        if signed { divisor = sext(divisor, sz); }
        if divisor == 0 { return Err(Error::Fault("divide by zero".into())); }
        let dividend: u128 = if sz == 8 {
            ((self.get(RDX, 8) as u128) << 64) | self.get(RAX, 8) as u128
        } else if sz == 4 {
            ((self.get(RDX, 4) as u128) << 32) | self.get(RAX, 4) as u128
        } else {
            ((self.get(RDX, 2) as u128) << 16) | self.get(RAX, 2) as u128
        };
        let (q, rem) = if signed {
            let d = if sz == 8 { dividend as i128 }
                    else { sext(dividend as u64, sz * 2) as i64 as i128 };
            let dv = divisor as i64 as i128;
            let q = d / dv;
            let rem = d - q * dv;
            (q as u64, rem as u64)
        } else {
            let dv = divisor as u128;
            ((dividend / dv) as u64, (dividend % dv) as u64)
        };
        self.set(RAX, sz, q);
        self.set(RDX, sz, rem);
        Ok(())
    }

    /// If RIP points at a Win32 thunk, dispatch it and return to the caller.
    /// Used by the JIT dispatcher (the CALL was emitted as push+exit). Returns
    /// true if a thunk was handled.
    pub fn jit_dispatch_thunk(&mut self) -> bool {
        if let Some(&id) = self.thunks.get(&self.rip) {
            let ret = win32::dispatch_thunk(self, id);
            self.r[RAX] = ret & MASK64;
            if let Some(ip) = self.redirect_rip.take() {
                self.rip = ip;
            } else {
                self.rip = self.pop();
                if self.mode == 32 {
                    let n = win32::stdcall_nargs(id);
                    self.r[RSP] = self.r[RSP].wrapping_add(n * 4) & 0xFFFF_FFFF;
                }
            }
            self.maybe_schedule();
            true
        } else {
            false
        }
    }

    fn call_target(&mut self, target: u64) {
        if let Some(&id) = self.thunks.get(&target) {
            let ret = win32::dispatch_thunk(self, id);
            self.r[RAX] = ret & MASK64;
            if let Some(ip) = self.redirect_rip.take() {
                // SEH / RtlUnwind: control transfers elsewhere; no pop.
                self.rip = ip;
            } else {
                self.rip = self.pop();
                if self.mode == 32 {
                    // stdcall: the callee removes its own stack arguments.
                    let n = win32::stdcall_nargs(id);
                    self.r[RSP] = self.r[RSP].wrapping_add(n * 4) & 0xFFFF_FFFF;
                }
            }
            // Switch away if the thunk blocked/exited the current thread.
            self.maybe_schedule();
        } else {
            self.rip = if self.mode == 32 { target & 0xFFFF_FFFF } else { target };
        }
    }

    /// Call a guest function from host/thunk context (WndProc, SEH handlers,
    /// TLS callbacks). Runs a nested interpreter loop until the function
    /// returns to a sentinel address; scheduling is suppressed while inside.
    /// `args` are passed with the guest convention (x86 stack / x64 RCX…R9).
    pub fn call_guest(&mut self, func: u64, args: &[u64]) -> Result<u64> {
        let sentinel = if self.mode == 32 {
            crate::win32::THUNK_BASE32 + crate::win32::TH_CALLBACK_RETURN as u64 * crate::win32::THUNK_STRIDE
        } else {
            crate::win32::THUNK_BASE + crate::win32::TH_CALLBACK_RETURN as u64 * crate::win32::THUNK_STRIDE
        };
        let saved_rip = self.rip;
        let saved_rsp = self.r[RSP];
        self.in_callback += 1;
        if self.mode == 32 {
            for &a in args.iter().rev() { self.push(a); }
            self.push(sentinel);
            self.rip = func & 0xFFFF_FFFF;
        } else {
            let regs = [RCX, RDX, 8usize, 9usize];
            for i in 0..4 { self.r[regs[i]] = if i < args.len() { args[i] } else { 0 }; }
            let extra = if args.len() > 4 { args.len() - 4 } else { 0 };
            let frame = (40 + extra as u64 * 8 + 15) & !15u64;
            let sp = self.r[RSP].wrapping_sub(frame);
            self.mem.w64(sp, sentinel);
            for i in 0..extra { self.mem.w64(sp + 40 + i as u64 * 8, args[4 + i]); }
            self.r[RSP] = sp;
            self.rip = func;
        }
        let mut n = 0u64;
        while self.rip != sentinel && !self.halted && n < 2_000_000 {
            if let Err(e) = self.step() {
                self.in_callback -= 1;
                self.rip = saved_rip;
                self.r[RSP] = saved_rsp;
                return Err(e);
            }
            n += 1;
        }
        let result = self.r[RAX];
        self.in_callback -= 1;
        self.rip = saved_rip;
        self.r[RSP] = saved_rsp;
        Ok(result)
    }

    // ---- string operations (MOVS/STOS/LODS/CMPS/SCAS) with REP ----
    fn string_op(&mut self, op: u8, s: u8, rep: u8) -> Result<()> {
        let delta: i64 = if self.flag(DF) { -(s as i64) } else { s as i64 };
        let is_cmp = matches!(op, 0xA6 | 0xA7 | 0xAE | 0xAF);
        loop {
            match op {
                0xA4 | 0xA5 => { // MOVS
                    let v = self.mem.read_sz(self.r[RSI], s);
                    self.mem.write_sz(self.r[RDI], s, v);
                    self.r[RSI] = self.r[RSI].wrapping_add(delta as u64);
                    self.r[RDI] = self.r[RDI].wrapping_add(delta as u64);
                }
                0xAA | 0xAB => { // STOS
                    let v = self.get(RAX, s);
                    self.mem.write_sz(self.r[RDI], s, v);
                    self.r[RDI] = self.r[RDI].wrapping_add(delta as u64);
                }
                0xAC | 0xAD => { // LODS
                    let v = self.mem.read_sz(self.r[RSI], s);
                    self.set(RAX, s, v);
                    self.r[RSI] = self.r[RSI].wrapping_add(delta as u64);
                }
                0xA6 | 0xA7 => { // CMPS
                    let a = self.mem.read_sz(self.r[RSI], s);
                    let b = self.mem.read_sz(self.r[RDI], s);
                    self.sub_flags(a, b as u128, s);
                    self.r[RSI] = self.r[RSI].wrapping_add(delta as u64);
                    self.r[RDI] = self.r[RDI].wrapping_add(delta as u64);
                }
                0xAE | 0xAF => { // SCAS
                    let a = self.get(RAX, s);
                    let b = self.mem.read_sz(self.r[RDI], s);
                    self.sub_flags(a, b as u128, s);
                    self.r[RDI] = self.r[RDI].wrapping_add(delta as u64);
                }
                _ => return Err(Error::BadInstruction("string op".into())),
            }
            if self.mode == 32 {
                self.r[RSI] &= 0xFFFF_FFFF; self.r[RDI] &= 0xFFFF_FFFF;
            }
            if rep == 0 { break; }
            self.r[RCX] = self.r[RCX].wrapping_sub(1);
            if self.mode == 32 { self.r[RCX] &= 0xFFFF_FFFF; }
            self.steps += 1;
            if self.r[RCX] == 0 { break; }
            if is_cmp {
                let zf = self.flag(ZF);
                if rep == 0xF3 && !zf { break; }   // REPE: stop when ZF=0
                if rep == 0xF2 && zf { break; }    // REPNE: stop when ZF=1
            }
            if self.steps >= self.max_steps { break; }
        }
        Ok(())
    }

    // ---- one instruction ----
    pub fn step(&mut self) -> Result<()> {
        // RIP landed on a thunk via RET (thread-exit trampoline or callback
        // sentinel)? Dispatch without popping — RET already consumed the
        // return address. Cheap range check keeps the hot path fast.
        let t = self.rip;
        if t.wrapping_sub(crate::win32::THUNK_BASE32) < 0x1_0000
            || t.wrapping_sub(crate::win32::THUNK_BASE) < 0x1_0000
        {
            if let Some(&id) = self.thunks.get(&t) {
                let ret = win32::dispatch_thunk(self, id);
                self.r[RAX] = ret & MASK64;
                self.maybe_schedule();
                return Ok(());
            }
        }
        let start = self.rip;
        let mut rex = 0u8;
        let mut op16 = false;
        let mut rep = 0u8;
        let mut seg = 0u64;
        loop {
            let b = self.mem.load8(self.rip);
            if self.mode == 64 && (0x40..=0x4f).contains(&b) {
                rex = b; self.rip += 1;
            } else {
                match b {
                    0x66 => { op16 = true; self.rip += 1; }
                    0xf2 | 0xf3 => { rep = b; self.rip += 1; }
                    0x64 => { seg = self.fs_base; self.rip += 1; } // FS (x86 TEB)
                    0x65 => { seg = self.gs_base; self.rip += 1; } // GS (x64 TEB)
                    0x67 | 0x2e | 0x3e | 0x26 | 0x36 => { self.rip += 1; }
                    _ => break,
                }
            }
        }
        self.cur_rex = rex;
        self.cur_seg = seg;
        let w = rex & 8 != 0;
        let sz: u8 = if w { 8 } else if op16 { 2 } else { 4 };
        let op = self.u8();

        match op {
            0x88 | 0x89 | 0x8a | 0x8b => {
                let s = if matches!(op, 0x88 | 0x8a) { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                if matches!(op, 0x88 | 0x89) {
                    let v = self.get(reg, s); self.write_rm(rm, s, v);
                } else {
                    let v = self.read_rm(rm, s); self.set(reg, s, v);
                }
            }
            0xa0 | 0xa1 | 0xa2 | 0xa3 => { // MOV AL/eAX <-> moffs (segment-aware)
                let addr = if self.mode == 32 && rex == 0 { self.u32() as u64 } else { self.u64() };
                let a = addr.wrapping_add(self.cur_seg);
                let s = if matches!(op, 0xa0 | 0xa2) { 1 } else { sz };
                if matches!(op, 0xa0 | 0xa1) {
                    let v = self.mem.read_sz(a, s); self.set(RAX, s, v);
                } else {
                    let v = self.get(RAX, s); self.mem.write_sz(a, s, v);
                }
            }
            0xb0..=0xbf => {
                let mut idx = (op - 0xb0) as usize & 7;
                if rex & 1 != 0 { idx += 8; }
                if op >= 0xb8 {
                    let imm = if w { self.u64() } else if sz == 2 { self.u16() as u64 } else { self.u32() as u64 };
                    self.set(idx, sz, imm);
                } else {
                    let imm = self.u8() as u64; self.set(idx, 1, imm);
                }
            }
            0xc6 | 0xc7 => {
                let s = if op == 0xc6 { 1 } else { sz };
                let (_reg, rm) = self.modrm(rex);
                let imm = if op == 0xc6 { self.u8() as u64 }
                          else if sz == 2 { self.u16() as u64 }
                          else if w { self.i32() as i64 as u64 }
                          else { self.u32() as u64 };
                self.write_rm(rm, s, imm);
            }
            0x00 | 0x01 | 0x02 | 0x03 | 0x08 | 0x09 | 0x0a | 0x0b |
            0x10 | 0x11 | 0x12 | 0x13 | 0x18 | 0x19 | 0x1a | 0x1b |
            0x20 | 0x21 | 0x22 | 0x23 | 0x28 | 0x29 | 0x2a | 0x2b |
            0x30 | 0x31 | 0x32 | 0x33 | 0x38 | 0x39 | 0x3a | 0x3b => {
                let s = if op & 1 == 0 { 1 } else { sz };
                let which = ((op >> 3) & 7) as usize;
                let (reg, rm) = self.modrm(rex);
                let to_reg = op & 2 != 0;
                let (a, b) = if to_reg { (self.get(reg, s), self.read_rm(rm, s)) }
                             else { (self.read_rm(rm, s), self.get(reg, s)) };
                let res = self.alu(which, a, b, s);
                if which != 7 {
                    if to_reg { self.set(reg, s, res); } else { self.write_rm(rm, s, res); }
                }
            }
            // ALU accumulator, imm (short forms: ADD/OR/ADC/SBB/AND/SUB/XOR/CMP)
            0x04 | 0x05 | 0x0c | 0x0d | 0x14 | 0x15 | 0x1c | 0x1d |
            0x24 | 0x25 | 0x2c | 0x2d | 0x34 | 0x35 | 0x3c | 0x3d => {
                let s = if op & 1 == 0 { 1 } else { sz };
                let which = ((op >> 3) & 7) as usize;
                let imm = if s == 1 { self.u8() as u64 }
                          else if s == 2 { self.u16() as u64 }
                          else if s == 4 { self.u32() as u64 }
                          else { self.i32() as i64 as u64 };
                let a = self.get(RAX, s);
                let res = self.alu(which, a, imm, s);
                if which != 7 { self.set(RAX, s, res); }
            }
            0x80 | 0x81 | 0x83 => {
                let s = if op == 0x80 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let which = reg & 7;
                let imm = if op == 0x80 { self.u8() as u64 }
                          else if op == 0x83 { (self.i8() as i64 as u64) & mask(s) }
                          else if s == 2 { self.u16() as u64 }
                          else { (self.i32() as i64 as u64) & mask(s) };
                let a = self.read_rm(rm, s);
                let res = self.alu(which, a, imm, s);
                if which != 7 { self.write_rm(rm, s, res); }
            }
            0x84 | 0x85 => {
                let s = if op == 0x84 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let a = self.read_rm(rm, s); let b = self.get(reg, s);
                self.logic_flags(a & b, s);
            }
            0xa8 | 0xa9 => {
                let s = if op == 0xa8 { 1 } else { sz };
                let imm = if s == 1 { self.u8() as u64 } else if s == 2 { self.u16() as u64 } else { self.u32() as u64 };
                let a = self.get(0, s);
                self.logic_flags(a & imm, s);
            }
            0xfe | 0xff => {
                let s = if op == 0xfe { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let which = reg & 7;
                match which {
                    0 => { let a = self.read_rm(rm, s); let cf = self.flag(CF);
                           let r = a as u128 + 1; self.add_flags(a, 1, r, s); self.setflag(CF, cf);
                           self.write_rm(rm, s, r as u64); }
                    1 => { let a = self.read_rm(rm, s); let cf = self.flag(CF);
                           let r = self.sub_flags(a, 1, s); self.setflag(CF, cf);
                           self.write_rm(rm, s, r); }
                    6 => { let v = self.read_rm(rm, if self.mode == 32 { 4 } else { 8 }); self.push(v); }
                    4 => { self.rip = self.read_rm(rm, if self.mode == 32 { 4 } else { 8 }); }
                    2 => { let t = self.read_rm(rm, if self.mode == 32 { 4 } else { 8 }); self.push(self.rip); self.call_target(t); }
                    _ => return Err(Error::Unsupported(format!("FF /{which}"))),
                }
            }
            0x50..=0x57 => { let idx = (op - 0x50) as usize + if rex & 1 != 0 { 8 } else { 0 }; let v = self.r[idx]; self.push(v); }
            0x58..=0x5f => { let idx = (op - 0x58) as usize + if rex & 1 != 0 { 8 } else { 0 }; let v = self.pop(); self.r[idx] = v; }
            0x6a => { let v = self.i8() as i64 as u64; self.push(v); }
            0x68 => { let v = if sz == 2 { self.u16() as u64 } else { self.i32() as i64 as u64 }; self.push(v); }
            0xeb => { let rel = self.i8(); self.rip = self.rip.wrapping_add(rel as i64 as u64); }
            0xe9 => { let rel = self.i32(); self.rip = self.rip.wrapping_add(rel as i64 as u64); }
            0xe8 => { let rel = self.i32(); let t = self.rip.wrapping_add(rel as i64 as u64); self.push(self.rip); self.call_target(t); }
            0x70..=0x7f => { let rel = self.i8(); if self.cond(op - 0x70) { self.rip = self.rip.wrapping_add(rel as i64 as u64); } }
            0xe0 | 0xe1 | 0xe2 => { // LOOPNE / LOOPE / LOOP
                let rel = self.i8();
                self.r[RCX] = self.r[RCX].wrapping_sub(1);
                if self.mode == 32 { self.r[RCX] &= 0xFFFF_FFFF; }
                let take = self.r[RCX] != 0 && match op { 0xe1 => self.flag(ZF), 0xe0 => !self.flag(ZF), _ => true };
                if take { self.rip = self.rip.wrapping_add(rel as i64 as u64); }
            }
            0xe3 => { let rel = self.i8(); if self.r[RCX] == 0 { self.rip = self.rip.wrapping_add(rel as i64 as u64); } }
            0xc3 => { self.rip = self.pop(); }
            0xc2 => { let n = self.u16(); self.rip = self.pop(); self.r[RSP] = self.r[RSP].wrapping_add(n as u64); }
            0xc8 => { // ENTER
                let size = self.u16(); let level = self.u8() & 0x1f;
                self.push(self.r[RBP]);
                let frame = self.r[RSP];
                if level > 0 {
                    for _ in 1..level {
                        self.r[RBP] = self.r[RBP].wrapping_sub(if self.mode == 32 { 4 } else { 8 });
                        let v = if self.mode == 32 { self.mem.r32(self.r[RBP]) as u64 } else { self.mem.r64(self.r[RBP]) };
                        self.push(v);
                    }
                    self.push(frame);
                }
                self.r[RBP] = frame;
                self.r[RSP] = self.r[RSP].wrapping_sub(size as u64);
            }
            0xc9 => { self.r[RSP] = self.r[RBP]; let v = self.pop(); self.r[RBP] = v; } // LEAVE
            0x90 => {}
            0x91..=0x97 => { // XCHG rAX, r
                let idx = (op - 0x90) as usize + if rex & 1 != 0 { 8 } else { 0 };
                let a = self.get(RAX, sz); let b = self.get(idx, sz);
                self.set(RAX, sz, b); self.set(idx, sz, a);
            }
            0x98 => { // CBW / CWDE / CDQE
                if sz == 8 { let v = sext(self.get(RAX, 4), 4); self.set(RAX, 8, v); }
                else if sz == 4 { let v = sext(self.get(RAX, 2), 2); self.set(RAX, 4, v); }
                else { let v = sext(self.get(RAX, 1), 1); self.set(RAX, 2, v); }
            }
            0x99 => { // CWD / CDQ / CQO
                let sign = 1u64 << (sz as u32 * 8 - 1);
                let s = if self.get(RAX, sz) & sign != 0 { mask(sz) } else { 0 };
                self.set(RDX, sz, s);
            }
            0x9c => { let f = self.flags | 0x2; self.push(f); } // PUSHF
            0x9d => { let v = self.pop(); self.flags = (v & FLAGS_MASK) | 0x2; } // POPF
            0x9e => { // SAHF
                let ah = (self.r[RAX] >> 8) & 0xFF;
                self.flags = (self.flags & !0xD5) | (ah & 0xD5) | 0x2;
            }
            0x9f => { // LAHF
                let ah = (self.flags & 0xD5) | 0x02;
                self.r[RAX] = (self.r[RAX] & !0xFF00) | (ah << 8);
            }
            0xf4 => { self.halted = true; }
            0xf5 => { let cf = self.flag(CF); self.setflag(CF, !cf); } // CMC
            0xf8 => self.setflag(CF, false), // CLC
            0xf9 => self.setflag(CF, true),  // STC
            0xfa | 0xfb => {} // CLI / STI (no interrupt model)
            0xfc => self.setflag(DF, false), // CLD
            0xfd => self.setflag(DF, true),  // STD
            0xcc => return Err(Error::Fault("INT3 breakpoint".into())),
            0xcd => { let n = self.u8(); return Err(Error::Unsupported(format!("INT 0x{n:02X}"))); }
            0x8d => { let (reg, rm) = self.modrm(rex);
                      if let Rm::Mem(a) = rm { self.set(reg, sz, a); } else { return Err(Error::BadInstruction("LEA needs memory".into())); } }
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 => {
                let s = if matches!(op, 0xc0 | 0xd0 | 0xd2) { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let cnt = if matches!(op, 0xc0 | 0xc1) { self.u8() }
                          else if matches!(op, 0xd0 | 0xd1) { 1 }
                          else { self.get(RCX, 1) as u8 };
                self.shift(reg & 7, rm, s, cnt & 0x3f)?;
            }
            // string operations
            0xa4 | 0xa5 | 0xa6 | 0xa7 | 0xaa | 0xab | 0xac | 0xad | 0xae | 0xaf => {
                let s = if op & 1 == 0 { 1 } else { sz };
                self.string_op(op, s, rep)?;
            }
            0x0f => { let op2 = self.u8(); self.two_byte(op2, rex, sz, w, op16, rep)?; }
            0x69 => { let (reg, rm) = self.modrm(rex); let a = self.read_rm(rm, sz);
                      let imm = if sz == 2 { self.u16() as i16 as i128 } else { self.i32() as i128 };
                      let r = (sext(a, sz) as i64 as i128) * imm; self.set(reg, sz, r as u64);
                      self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
            0x6b => { let (reg, rm) = self.modrm(rex); let a = self.read_rm(rm, sz); let imm = self.i8() as i128;
                      let r = (sext(a, sz) as i64 as i128) * imm; self.set(reg, sz, r as u64);
                      self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
            0xf7 => {
                let (reg, rm) = self.modrm(rex);
                match reg & 7 {
                    0 => { let imm = if sz == 2 { self.u16() as u64 } else { self.u32() as u64 };
                           let a = self.read_rm(rm, sz); self.logic_flags(a & imm, sz); }
                    2 => { let a = self.read_rm(rm, sz); self.write_rm(rm, sz, !a); }
                    3 => { let a = self.read_rm(rm, sz); let r = self.sub_flags(0, a as u128, sz); self.setflag(CF, a != 0); self.write_rm(rm, sz, r); }
                    4 => { // MUL (unsigned)
                        let a = self.get(RAX, sz) as u128; let b = self.read_rm(rm, sz) as u128;
                        let r = a * b; self.set(RAX, sz, r as u64);
                        let hi = (r >> (sz as u32 * 8)) as u64; self.set(RDX, sz, hi);
                        self.setflag(CF, hi != 0); self.setflag(OF, hi != 0);
                    }
                    5 => { let a = sext(self.get(RAX, sz), sz) as i64 as i128; let b = sext(self.read_rm(rm, sz), sz) as i64 as i128;
                           let r = a * b; self.set(RAX, sz, r as u64); self.set(RDX, sz, (r >> (sz as u32 * 8)) as u64);
                           self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
                    6 => self.div(false, rm, sz)?,
                    7 => self.div(true, rm, sz)?,
                    _ => return Err(Error::Unsupported(format!("F7 /{}", reg & 7))),
                }
            }
            0xf6 => {
                let (reg, rm) = self.modrm(rex);
                match reg & 7 {
                    0 => { let imm = self.u8() as u64; let a = self.read_rm(rm, 1); self.logic_flags(a & imm, 1); }
                    2 => { let a = self.read_rm(rm, 1); self.write_rm(rm, 1, !a); }
                    3 => { let a = self.read_rm(rm, 1); let r = self.sub_flags(0, a as u128, 1); self.setflag(CF, a != 0); self.write_rm(rm, 1, r); }
                    4 => { let a = self.get(RAX, 1) as u16; let b = self.read_rm(rm, 1) as u16;
                           let r = a * b; self.set(RAX, 1, r as u64); self.set(RDX, 1, (r >> 8) as u64);
                           self.setflag(CF, r >> 8 != 0); self.setflag(OF, r >> 8 != 0); }
                    5 => { let a = sext(self.get(RAX, 1), 1) as i16 as i32; let b = sext(self.read_rm(rm, 1), 1) as i16 as i32;
                           let r = a * b; self.set(RAX, 1, r as u64); self.set(RDX, 1, (r >> 8) as u64);
                           self.setflag(CF, r != sext(r as u64, 1) as i16 as i32); self.setflag(OF, self.flag(CF)); }
                    6 => self.div(false, rm, 1)?,
                    7 => self.div(true, rm, 1)?,
                    _ => return Err(Error::Unsupported(format!("F6 /{}", reg & 7))),
                }
            }
            0x63 => { let (reg, rm) = self.modrm(rex); let v = sext(self.read_rm(rm, 4), 4); self.set(reg, sz, v); }
            0x86 | 0x87 => { let s = if op == 0x86 { 1 } else { sz }; let (reg, rm) = self.modrm(rex);
                             let a = self.get(reg, s); let b = self.read_rm(rm, s); self.set(reg, s, b); self.write_rm(rm, s, a); }
            // 32-bit mode INC/DEC (0x40-0x4F are REX in long mode, consumed above)
            0x40..=0x47 if self.mode == 32 => {
                let idx = (op - 0x40) as usize; let a = self.get(idx, sz); let cf = self.flag(CF);
                let r = a as u128 + 1; self.add_flags(a, 1, r, sz); self.setflag(CF, cf); self.set(idx, sz, r as u64);
            }
            0x48..=0x4f if self.mode == 32 => {
                let idx = (op - 0x48) as usize; let a = self.get(idx, sz); let cf = self.flag(CF);
                let r = self.sub_flags(a, 1, sz); self.setflag(CF, cf); self.set(idx, sz, r);
            }
            // x87 FPU escape opcodes (legacy floating point).
            0xd8..=0xdf => self.fpu_exec(op, rex)?,
            0x9b => {} // FWAIT / WAIT — no pending exceptions to synchronize.
            _ => return Err(Error::Unsupported(format!("opcode 0x{op:02X} at 0x{start:X}"))),
        }
        if self.mode == 32 { self.rip &= 0xFFFF_FFFF; }
        Ok(())
    }

    // ---- x87 FPU dispatch (escape opcodes D8..DF) ----
    fn fcomi_flags(&mut self, ord: i8) {
        let (zf, pf, cf) = match ord {
            1 => (false, false, false),   // ST0 > src
            -1 => (false, false, true),   // ST0 < src
            0 => (true, false, false),    // ST0 = src
            _ => (true, true, true),      // unordered
        };
        self.setflag(ZF, zf); self.setflag(PF, pf); self.setflag(CF, cf);
    }
    /// Round + convert to a signed integer of `bits` width, saturating to the
    /// "integer indefinite" value on overflow/NaN (as hardware does).
    fn fpu_to_int(&self, v: f64, bits: u8, trunc: bool) -> u64 {
        let r = if trunc { v.trunc() } else { self.fpu.round_int(v) };
        let indef: u64 = match bits { 16 => 0x8000, 32 => 0x8000_0000, _ => 0x8000_0000_0000_0000 };
        if !r.is_finite() { return indef; }
        let ok = match bits {
            16 => r >= -32768.0 && r <= 32767.0,
            32 => r >= -2147483648.0 && r <= 2147483647.0,
            _ => r >= -9223372036854775808.0 && r < 9223372036854775808.0,
        };
        if !ok { return indef; }
        (r as i64) as u64
    }
    fn fpu_exec(&mut self, op: u8, rex: u8) -> Result<()> {
        use crate::x87::{X87, m80_to_f64, f64_to_m80};
        let (reg, rm) = self.modrm(rex);
        let grp = reg & 7;
        let regform = matches!(rm, Rm::Reg(_));
        let sti = if let Rm::Reg(i) = rm { i & 7 } else { 0 };
        let a = if let Rm::Mem(x) = rm { x } else { 0 };
        let ld_f32 = |m: &GuestMemory, x: u64| f32::from_bits(m.load32(x)) as f64;
        let ld_f64 = |m: &GuestMemory, x: u64| f64::from_bits(m.load64(x));
        let ld_i16 = |m: &GuestMemory, x: u64| m.load16(x) as i16 as f64;
        let ld_i32 = |m: &GuestMemory, x: u64| m.load32(x) as i32 as f64;
        let ld_i64 = |m: &GuestMemory, x: u64| m.load64(x) as i64 as f64;

        match op {
            0xd8 => { // m32real or ST(i): ST0 = ST0 op src
                let b = if regform { self.fpu.st(sti) } else { ld_f32(&self.mem, a) };
                let x = self.fpu.st(0);
                match grp {
                    0 => self.fpu.set_st(0, x + b),
                    1 => self.fpu.set_st(0, x * b),
                    2 => { let o = X87::order(x, b); self.fpu.set_cc(o); }
                    3 => { let o = X87::order(x, b); self.fpu.set_cc(o); self.fpu.pop(); }
                    4 => self.fpu.set_st(0, x - b),
                    5 => self.fpu.set_st(0, b - x),
                    6 => self.fpu.set_st(0, x / b),
                    7 => self.fpu.set_st(0, b / x),
                    _ => {}
                }
            }
            0xd9 => {
                if regform {
                    match grp {
                        0 => { let v = self.fpu.st(sti); self.fpu.push(v); }          // FLD ST(i)
                        1 => { let x = self.fpu.st(0); let y = self.fpu.st(sti);       // FXCH
                               self.fpu.set_st(0, y); self.fpu.set_st(sti, x); }
                        4 => match sti {
                            0 => { let x = self.fpu.st(0); self.fpu.set_st(0, -x); }   // FCHS
                            1 => { let x = self.fpu.st(0); self.fpu.set_st(0, x.abs()); } // FABS
                            4 => { let x = self.fpu.st(0); let o = X87::order(x, 0.0); self.fpu.set_cc(o); } // FTST
                            5 => self.fpu.fxam(),
                            _ => {}
                        },
                        5 => { let v = match sti {
                            0 => 1.0, 1 => std::f64::consts::LOG2_10, 2 => std::f64::consts::LOG2_E,
                            3 => std::f64::consts::PI, 4 => std::f64::consts::LOG10_2,
                            5 => std::f64::consts::LN_2, _ => 0.0 };
                            self.fpu.push(v); }
                        6 => match sti {
                            0 => { let x = self.fpu.st(0); self.fpu.set_st(0, 2f64.powf(x) - 1.0); } // F2XM1
                            1 => { let x = self.fpu.st(0); let y = self.fpu.st(1); self.fpu.set_st(1, y * x.log2()); self.fpu.pop(); } // FYL2X
                            2 => { let x = self.fpu.st(0); self.fpu.set_st(0, x.tan()); self.fpu.push(1.0); } // FPTAN
                            3 => { let x = self.fpu.st(0); let y = self.fpu.st(1); self.fpu.set_st(1, y.atan2(x)); self.fpu.pop(); } // FPATAN
                            4 => { let x = self.fpu.st(0); if x == 0.0 { self.fpu.set_st(0, f64::NEG_INFINITY); self.fpu.push(0.0); }
                                   else { let e = x.abs().log2().floor(); let sig = x / 2f64.powf(e); self.fpu.set_st(0, e); self.fpu.push(sig); } } // FXTRACT
                            5 => { let x = self.fpu.st(0); let y = self.fpu.st(1); let q = (x / y).round(); self.fpu.set_st(0, x - q * y); } // FPREM1
                            6 => { let t = (self.fpu.top() + 7) & 7; self.fpu.set_top(t); } // FDECSTP
                            7 => { let t = (self.fpu.top() + 1) & 7; self.fpu.set_top(t); } // FINCSTP
                            _ => {}
                        },
                        7 => match sti {
                            0 => { let x = self.fpu.st(0); let y = self.fpu.st(1); let q = (x / y).trunc(); self.fpu.set_st(0, x - q * y); } // FPREM
                            1 => { let x = self.fpu.st(0); let y = self.fpu.st(1); self.fpu.set_st(1, y * (x + 1.0).ln() / std::f64::consts::LN_2); self.fpu.pop(); } // FYL2XP1
                            2 => { let x = self.fpu.st(0); self.fpu.set_st(0, x.sqrt()); } // FSQRT
                            3 => { let x = self.fpu.st(0); let s = x.sin(); let c = x.cos(); self.fpu.set_st(0, s); self.fpu.push(c); } // FSINCOS
                            4 => { let x = self.fpu.st(0); let r = self.fpu.round_int(x); self.fpu.set_st(0, r); } // FRNDINT
                            5 => { let x = self.fpu.st(0); let y = self.fpu.st(1); self.fpu.set_st(0, x * 2f64.powf(y.trunc())); } // FSCALE
                            6 => { let x = self.fpu.st(0); self.fpu.set_st(0, x.sin()); } // FSIN
                            7 => { let x = self.fpu.st(0); self.fpu.set_st(0, x.cos()); } // FCOS
                            _ => {}
                        },
                        _ => {} // FNOP / reserved
                    }
                } else {
                    match grp {
                        0 => { let v = ld_f32(&self.mem, a); self.fpu.push(v); }       // FLD m32
                        2 => { let v = self.fpu.st(0); self.mem.store32(a, (v as f32).to_bits()); } // FST m32
                        3 => { let v = self.fpu.st(0); self.mem.store32(a, (v as f32).to_bits()); self.fpu.pop(); } // FSTP m32
                        4 => self.fldenv(a),                                          // FLDENV
                        5 => { self.fpu.cw = self.mem.load16(a); }                    // FLDCW
                        6 => self.fnstenv(a),                                         // FNSTENV
                        7 => { self.mem.store16(a, self.fpu.cw); }                    // FNSTCW
                        _ => {}
                    }
                }
            }
            0xda => {
                if regform {
                    if grp == 5 && sti == 1 { let x = self.fpu.st(0); let y = self.fpu.st(1); let o = X87::order(x, y); self.fpu.set_cc(o); self.fpu.pop(); self.fpu.pop(); } // FUCOMPP
                    else {
                        let take = match grp {
                            0 => self.flag(CF),                       // FCMOVB
                            1 => self.flag(ZF),                       // FCMOVE
                            2 => self.flag(CF) || self.flag(ZF),      // FCMOVBE
                            3 => self.flag(PF),                       // FCMOVU
                            _ => false,
                        };
                        if take { let v = self.fpu.st(sti); self.fpu.set_st(0, v); }
                    }
                } else {
                    let b = ld_i32(&self.mem, a); let x = self.fpu.st(0);
                    self.fpu_int_op(grp, x, b);
                }
            }
            0xdb => {
                if regform {
                    match grp {
                        0 => { if !self.flag(CF) { let v = self.fpu.st(sti); self.fpu.set_st(0, v); } } // FCMOVNB
                        1 => { if !self.flag(ZF) { let v = self.fpu.st(sti); self.fpu.set_st(0, v); } } // FCMOVNE
                        2 => { if !self.flag(CF) && !self.flag(ZF) { let v = self.fpu.st(sti); self.fpu.set_st(0, v); } } // FCMOVNBE
                        3 => { if !self.flag(PF) { let v = self.fpu.st(sti); self.fpu.set_st(0, v); } } // FCMOVNU
                        4 => { if sti == 2 { self.fpu.sw &= !0x80FF; } else if sti == 3 { self.fpu.init(); } } // FNCLEX / FNINIT
                        5 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fcomi_flags(o); } // FUCOMI
                        6 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fcomi_flags(o); } // FCOMI
                        _ => {}
                    }
                } else {
                    match grp {
                        0 => { let v = ld_i32(&self.mem, a); self.fpu.push(v); }       // FILD m32
                        1 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 32, true); self.mem.store32(a, v as u32); self.fpu.pop(); } // FISTTP
                        2 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 32, false); self.mem.store32(a, v as u32); } // FIST
                        3 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 32, false); self.mem.store32(a, v as u32); self.fpu.pop(); } // FISTP
                        5 => { let b = self.mem.read(a, 10); let v = m80_to_f64(&b); self.fpu.push(v); } // FLD m80
                        7 => { let x = self.fpu.st(0); let mut b = [0u8; 10]; f64_to_m80(x, &mut b); self.mem.write(a, &b); self.fpu.pop(); } // FSTP m80
                        _ => {}
                    }
                }
            }
            0xdc => {
                if regform { // ST(i) = ST(i) op ST0 (note sub/div direction)
                    let x = self.fpu.st(0); let y = self.fpu.st(sti);
                    match grp {
                        0 => self.fpu.set_st(sti, y + x),
                        1 => self.fpu.set_st(sti, y * x),
                        2 => { let o = X87::order(x, y); self.fpu.set_cc(o); }
                        3 => { let o = X87::order(x, y); self.fpu.set_cc(o); self.fpu.pop(); }
                        4 => self.fpu.set_st(sti, x - y),  // FSUBR
                        5 => self.fpu.set_st(sti, y - x),  // FSUB
                        6 => self.fpu.set_st(sti, x / y),  // FDIVR
                        7 => self.fpu.set_st(sti, y / x),  // FDIV
                        _ => {}
                    }
                } else {
                    let b = ld_f64(&self.mem, a); let x = self.fpu.st(0);
                    match grp {
                        0 => self.fpu.set_st(0, x + b),
                        1 => self.fpu.set_st(0, x * b),
                        2 => { let o = X87::order(x, b); self.fpu.set_cc(o); }
                        3 => { let o = X87::order(x, b); self.fpu.set_cc(o); self.fpu.pop(); }
                        4 => self.fpu.set_st(0, x - b),
                        5 => self.fpu.set_st(0, b - x),
                        6 => self.fpu.set_st(0, x / b),
                        7 => self.fpu.set_st(0, b / x),
                        _ => {}
                    }
                }
            }
            0xdd => {
                if regform {
                    match grp {
                        0 => self.fpu.free(sti),                                       // FFREE
                        2 => { let x = self.fpu.st(0); self.fpu.set_st(sti, x); }      // FST ST(i)
                        3 => { let x = self.fpu.st(0); self.fpu.set_st(sti, x); self.fpu.pop(); } // FSTP ST(i)
                        4 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fpu.set_cc(o); } // FUCOM
                        5 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fpu.set_cc(o); self.fpu.pop(); } // FUCOMP
                        _ => {}
                    }
                } else {
                    match grp {
                        0 => { let v = ld_f64(&self.mem, a); self.fpu.push(v); }       // FLD m64
                        1 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 64, true); self.mem.store64(a, v); self.fpu.pop(); } // FISTTP m64
                        2 => { let x = self.fpu.st(0); self.mem.store64(a, x.to_bits()); } // FST m64
                        3 => { let x = self.fpu.st(0); self.mem.store64(a, x.to_bits()); self.fpu.pop(); } // FSTP m64
                        4 => self.frstor(a),                                          // FRSTOR
                        6 => { self.fnsave(a); self.fpu.init(); }                     // FNSAVE
                        7 => { self.mem.store16(a, self.fpu.sw); }                    // FNSTSW m16
                        _ => {}
                    }
                }
            }
            0xde => {
                if regform {
                    if grp == 3 && sti == 1 { let x = self.fpu.st(0); let y = self.fpu.st(1); let o = X87::order(x, y); self.fpu.set_cc(o); self.fpu.pop(); self.fpu.pop(); } // FCOMPP
                    else {
                        let x = self.fpu.st(0); let y = self.fpu.st(sti);
                        match grp {
                            0 => { self.fpu.set_st(sti, y + x); self.fpu.pop(); } // FADDP
                            1 => { self.fpu.set_st(sti, y * x); self.fpu.pop(); } // FMULP
                            4 => { self.fpu.set_st(sti, x - y); self.fpu.pop(); } // FSUBRP
                            5 => { self.fpu.set_st(sti, y - x); self.fpu.pop(); } // FSUBP
                            6 => { self.fpu.set_st(sti, x / y); self.fpu.pop(); } // FDIVRP
                            7 => { self.fpu.set_st(sti, y / x); self.fpu.pop(); } // FDIVP
                            _ => {}
                        }
                    }
                } else {
                    let b = ld_i16(&self.mem, a); let x = self.fpu.st(0);
                    self.fpu_int_op(grp, x, b);
                }
            }
            0xdf => {
                if regform {
                    match grp {
                        4 => { if sti == 0 { self.set(RAX, 2, self.fpu.sw as u64); } } // FNSTSW AX
                        5 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fcomi_flags(o); self.fpu.pop(); } // FUCOMIP
                        6 => { let x = self.fpu.st(0); let y = self.fpu.st(sti); let o = X87::order(x, y); self.fcomi_flags(o); self.fpu.pop(); } // FCOMIP
                        _ => {}
                    }
                } else {
                    match grp {
                        0 => { let v = ld_i16(&self.mem, a); self.fpu.push(v); }       // FILD m16
                        1 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 16, true); self.mem.store16(a, v as u16); self.fpu.pop(); } // FISTTP m16
                        2 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 16, false); self.mem.store16(a, v as u16); } // FIST m16
                        3 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 16, false); self.mem.store16(a, v as u16); self.fpu.pop(); } // FISTP m16
                        4 => { let b = self.mem.read(a, 10); let v = self.fbld(&b); self.fpu.push(v); } // FBLD
                        5 => { let v = ld_i64(&self.mem, a); self.fpu.push(v); }       // FILD m64
                        6 => { let x = self.fpu.st(0); let mut b = [0u8; 10]; self.fbstp(x, &mut b); self.mem.write(a, &b); self.fpu.pop(); } // FBSTP
                        7 => { let x = self.fpu.st(0); let v = self.fpu_to_int(x, 64, false); self.mem.store64(a, v); self.fpu.pop(); } // FISTP m64
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    /// Integer-source ALU op (FIADD/FIMUL/FICOM/…): grp selects the operation.
    fn fpu_int_op(&mut self, grp: usize, x: f64, b: f64) {
        use crate::x87::X87;
        match grp {
            0 => self.fpu.set_st(0, x + b),
            1 => self.fpu.set_st(0, x * b),
            2 => { let o = X87::order(x, b); self.fpu.set_cc(o); }
            3 => { let o = X87::order(x, b); self.fpu.set_cc(o); self.fpu.pop(); }
            4 => self.fpu.set_st(0, x - b),
            5 => self.fpu.set_st(0, b - x),
            6 => self.fpu.set_st(0, x / b),
            7 => self.fpu.set_st(0, b / x),
            _ => {}
        }
    }
    /// FBLD: packed BCD (10 bytes, 18 digits + sign) -> f64.
    fn fbld(&self, b: &[u8]) -> f64 {
        let mut v = 0f64;
        for i in (0..9).rev() { v = v * 100.0 + ((b[i] >> 4) as f64) * 10.0 + (b[i] & 0xF) as f64; }
        if b[9] & 0x80 != 0 { -v } else { v }
    }
    /// FBSTP: f64 -> packed BCD (10 bytes).
    fn fbstp(&self, x: f64, out: &mut [u8]) {
        for o in out.iter_mut().take(10) { *o = 0; }
        out[9] = if x.is_sign_negative() { 0x80 } else { 0 };
        let mut n = x.abs().round() as u64;
        for i in 0..9 { let d = (n % 100) as u8; n /= 100; out[i] = ((d / 10) << 4) | (d % 10); }
    }
    /// FLDENV / FNSTENV: 28-byte 32-bit protected-mode environment.
    fn fldenv(&mut self, a: u64) {
        self.fpu.cw = self.mem.load16(a);
        self.fpu.sw = self.mem.load16(a + 4);
        self.fpu.tw = self.mem.load16(a + 8);
    }
    fn fnstenv(&mut self, a: u64) {
        self.mem.store16(a, self.fpu.cw);
        self.mem.store16(a + 4, self.fpu.sw);
        self.mem.store16(a + 8, self.fpu.tw);
    }
    /// FNSAVE / FRSTOR: 28-byte env + 8x10-byte registers (108 bytes, 32-bit).
    fn fnsave(&mut self, a: u64) {
        use crate::x87::f64_to_m80;
        self.fnstenv(a);
        for i in 0..8 { let mut b = [0u8; 10]; f64_to_m80(self.fpu.st[i], &mut b); self.mem.write(a + 28 + i as u64 * 10, &b); }
    }
    fn frstor(&mut self, a: u64) {
        use crate::x87::m80_to_f64;
        self.fldenv(a);
        for i in 0..8 { let b = self.mem.read(a + 28 + i as u64 * 10, 10); self.fpu.st[i] = m80_to_f64(&b); }
    }

    fn two_byte(&mut self, op2: u8, rex: u8, sz: u8, _w: bool, op16: bool, rep: u8) -> Result<()> {
        match op2 {
            0x80..=0x8f => { let rel = self.i32(); if self.cond(op2 - 0x80) { self.rip = self.rip.wrapping_add(rel as i64 as u64); } }
            0x90..=0x9f => { let (_r, rm) = self.modrm(rex); let v = if self.cond(op2 - 0x90) { 1 } else { 0 }; self.write_rm(rm, 1, v); }
            0x40..=0x4f => { let (reg, rm) = self.modrm(rex); if self.cond(op2 - 0x40) { let v = self.read_rm(rm, sz); self.set(reg, sz, v); } }
            0xb6 | 0xb7 | 0xbe | 0xbf => {
                let src_sz = if matches!(op2, 0xb6 | 0xbe) { 1 } else { 2 };
                let (reg, rm) = self.modrm(rex);
                let mut v = self.read_rm(rm, src_sz);
                if matches!(op2, 0xbe | 0xbf) { v = sext(v, src_sz); }
                self.set(reg, sz, v);
            }
            0xaf => { let (reg, rm) = self.modrm(rex);
                      let a = sext(self.get(reg, sz), sz) as i64 as i128; let b = sext(self.read_rm(rm, sz), sz) as i64 as i128;
                      let r = a * b; self.set(reg, sz, r as u64);
                      self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
            0xa4 | 0xa5 | 0xac | 0xad => { // SHLD / SHRD
                let (reg, rm) = self.modrm(rex);
                let cnt = if matches!(op2, 0xa4 | 0xac) { self.u8() } else { self.get(RCX, 1) as u8 };
                let cnt = cnt & 0x3f;
                let bits = sz as u32 * 8;
                let dest = self.read_rm(rm, sz); let src = self.get(reg, sz);
                if cnt == 0 { return Ok(()); }
                if cnt > bits as u8 { self.write_rm(rm, sz, 0); return Ok(()); }
                let shld = matches!(op2, 0xa4 | 0xa5);
                let r = if shld {
                    (((dest as u128) << cnt) | ((src as u128) >> (bits - cnt as u32))) as u64 & mask(sz)
                } else {
                    (((dest as u128) >> cnt) | ((src as u128) << (bits - cnt as u32))) as u64 & mask(sz)
                };
                self.write_rm(rm, sz, r);
                self.logic_flags(r, sz);
                self.setflag(CF, if shld { (dest >> (bits - cnt as u32)) & 1 != 0 } else { (dest >> (cnt - 1)) & 1 != 0 });
            }
            0xa3 | 0xab | 0xb3 | 0xbb => { // BT / BTS / BTR / BTC (register index)
                let (reg, rm) = self.modrm(rex);
                let idx = self.get(reg, sz);
                self.bit_op(op2, rm, idx, sz, false)?;
            }
            0xba => { // BT / BTS / BTR / BTC (immediate index)
                let (reg, rm) = self.modrm(rex);
                let which = reg & 7;
                let imm = self.u8() as u64;
                let op = match which { 4 => 0xa3, 5 => 0xab, 6 => 0xb3, 7 => 0xbb, _ => return Err(Error::Unsupported("0F BA".into())) };
                self.bit_op(op, rm, imm, sz, true)?;
            }
            0xbc | 0xbd => { // BSF/BSR or TZCNT/LZCNT (F3)
                let (reg, rm) = self.modrm(rex);
                let v = self.read_rm(rm, sz);
                let bits = sz as u32 * 8;
                if rep == 0xF3 {
                    // TZCNT (BC) / LZCNT (BD): defined result = bits when v==0
                    let r = if v == 0 { bits }
                            else if op2 == 0xbc { v.trailing_zeros() }
                            else { v.leading_zeros() - (64 - bits) };
                    self.set(reg, sz, r as u64);
                    self.setflag(CF, v == 0); self.setflag(ZF, r == 0);
                    self.setflag(OF, false); self.setflag(SF, false); self.setflag(PF, parity(r as u64));
                } else {
                    if v == 0 { self.setflag(ZF, true); }
                    else {
                        self.setflag(ZF, false);
                        let idx = if op2 == 0xbc { v.trailing_zeros() }
                                  else { bits - 1 - (v.leading_zeros() - (64 - bits)) };
                        self.set(reg, sz, idx as u64);
                    }
                }
            }
            0xb8 if rep == 0xF3 => { // POPCNT
                let (reg, rm) = self.modrm(rex);
                let v = self.read_rm(rm, sz);
                let c = v.count_ones();
                self.set(reg, sz, c as u64);
                self.setflag(ZF, c == 0); self.setflag(CF, false); self.setflag(OF, false);
                self.setflag(SF, false); self.setflag(PF, c == 0);
            }
            0xc8..=0xcf => { // BSWAP
                let idx = (op2 - 0xc8) as usize + if rex & 1 != 0 { 8 } else { 0 };
                let v = self.get(idx, sz);
                let r = if sz == 8 { v.swap_bytes() } else if sz == 4 { (v as u32).swap_bytes() as u64 } else { v };
                self.set(idx, sz, r);
            }
            0xc0 | 0xc1 => { // XADD
                let s = if op2 == 0xc0 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let a = self.read_rm(rm, s); let b = self.get(reg, s);
                let r = self.alu(0, a, b, s);
                self.set(reg, s, a);
                self.write_rm(rm, s, r);
            }
            0xb0 | 0xb1 => { // CMPXCHG
                let s = if op2 == 0xb0 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let acc = self.get(RAX, s);
                let dest = self.read_rm(rm, s);
                self.sub_flags(acc, dest as u128, s);
                if acc == dest { self.write_rm(rm, s, self.get(reg, s)); }
                else { self.set(RAX, s, dest); }
            }
            0x31 => { let t = self.steps; self.set(RAX, 4, t & 0xFFFF_FFFF); self.set(RDX, 4, t >> 32); } // RDTSC
            0xa2 => { // CPUID (deterministic)
                let leaf = self.get(RAX, 4) as u32;
                let (a, b, c, d) = match leaf {
                    0 => (1u32, 0x6f6d_6953, 0x726f_6d69, 0x5368_6772), // "SimorghSimor"
                    1 => (0x0000_0f00, 0x0000_0000, 0x0000_0000, 0x078b_fbff),
                    _ => (0, 0, 0, 0),
                };
                self.set(RAX, 4, a as u64); self.set(RBX, 4, b as u64);
                self.set(RCX, 4, c as u64); self.set(RDX, 4, d as u64);
            }
            0x05 => win32::syscall(self)?,
            0x1f => { let (_r, _rm) = self.modrm(rex); }
            0xae => { // LDMXCSR / STMXCSR (and fences, treated as NOP)
                let (reg, rm) = self.modrm(rex);
                match reg & 7 {
                    2 => { if let Rm::Mem(a) = rm { self.mxcsr = self.mem.r32(a); } }
                    3 => { if let Rm::Mem(a) = rm { self.mem.w32(a, self.mxcsr); } }
                    _ => {} // LFENCE/MFENCE/SFENCE etc.
                }
            }
            _ => return self.sse(op2, rex, sz, op16, rep),
        }
        Ok(())
    }

    fn bit_op(&mut self, op: u8, rm: Rm, idx: u64, sz: u8, imm: bool) -> Result<()> {
        let bits = sz as u32 * 8;
        match rm {
            Rm::Reg(i) => {
                let v = self.get(i, sz);
                let bit = (idx % bits as u64) as u32;
                let b = (v >> bit) & 1 != 0;
                self.setflag(CF, b);
                let nv = match op { 0xab => v | (1u64 << bit), 0xb3 => v & !(1u64 << bit), 0xbb => v ^ (1u64 << bit), _ => v };
                if op != 0xa3 { self.set(i, sz, nv); }
            }
            Rm::Mem(base) => {
                // memory bit-string: signed bit offset from base
                let off = if imm { (idx % bits as u64) as i64 } else { sext(idx, sz) as i64 };
                let byte_addr = base.wrapping_add((off >> 3) as u64);
                let bit = (off & 7) as u32;
                let byte = self.mem.load8(byte_addr);
                let b = (byte >> bit) & 1 != 0;
                self.setflag(CF, b);
                let nv = match op { 0xab => byte | (1u8 << bit), 0xb3 => byte & !(1u8 << bit), 0xbb => byte ^ (1u8 << bit), _ => byte };
                if op != 0xa3 { self.mem.store8(byte_addr, nv); }
            }
        }
        Ok(())
    }

    // ---- SSE2 subset ----
    fn sse(&mut self, op2: u8, rex: u8, sz: u8, op16: bool, rep: u8) -> Result<()> {
        // SSE scalar helpers need the REX.W bit to size integer operands.
        let rexw = rex & 8 != 0;
        match op2 {
            // MOVUPS/MOVUPD/MOVSS/MOVSD load ; MOVAPS/MOVAPD register move
            0x10 | 0x11 | 0x28 | 0x29 => {
                let (reg, rm) = self.modrm(rex);
                let load = matches!(op2, 0x10 | 0x28);
                if rep == 0xF3 || rep == 0xF2 {
                    // scalar MOVSS (F3) / MOVSD (F2)
                    let width = if rep == 0xF3 { 4 } else { 8 };
                    if load {
                        let v = match rm {
                            Rm::Mem(a) => self.mem.read_sz(a, width),
                            Rm::Reg(i) => (self.xmm[i] as u64) & mask(width),
                        };
                        if matches!(rm, Rm::Mem(_)) {
                            self.xmm[reg] = v as u128; // mem form zeroes upper
                        } else {
                            self.xmm[reg] = (self.xmm[reg] & !(mask(width) as u128)) | (v as u128);
                        }
                    } else {
                        let v = (self.xmm[reg] as u64) & mask(width);
                        match rm {
                            Rm::Mem(a) => self.mem.write_sz(a, width, v),
                            Rm::Reg(i) => { self.xmm[i] = (self.xmm[i] & !(mask(width) as u128)) | (v as u128); }
                        }
                    }
                } else if load {
                    self.xmm[reg] = match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] };
                } else {
                    let v = self.xmm[reg];
                    match rm { Rm::Mem(a) => self.mem.store128(a, v), Rm::Reg(i) => self.xmm[i] = v }
                }
            }
            0x6f | 0x7f => { // MOVDQA (66) / MOVDQU (F3)
                let (reg, rm) = self.modrm(rex);
                if op2 == 0x6f {
                    self.xmm[reg] = match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] };
                } else {
                    let v = self.xmm[reg];
                    match rm { Rm::Mem(a) => self.mem.store128(a, v), Rm::Reg(i) => self.xmm[i] = v }
                }
            }
            0x6e if op16 => { // MOVD/MOVQ xmm, r/m
                let (reg, rm) = self.modrm(rex);
                let width = if rexw { 8 } else { 4 };
                let v = self.read_rm(rm, width);
                self.xmm[reg] = v as u128;
            }
            0x7e if rep == 0xF3 => { // MOVQ xmm, m64
                let (reg, rm) = self.modrm(rex);
                let v = match rm { Rm::Mem(a) => self.mem.r64(a), Rm::Reg(i) => self.xmm[i] as u64 };
                self.xmm[reg] = v as u128;
            }
            0x7e if op16 => { // MOVD/MOVQ r/m, xmm
                let (reg, rm) = self.modrm(rex);
                let width = if rexw { 8 } else { 4 };
                let v = (self.xmm[reg] as u64) & mask(width);
                self.write_rm(rm, width, v);
            }
            0xd6 if op16 => { // MOVQ m64, xmm
                let (reg, rm) = self.modrm(rex);
                let v = self.xmm[reg] as u64;
                match rm { Rm::Mem(a) => self.mem.w64(a, v), Rm::Reg(i) => self.xmm[i] = v as u128 }
            }
            0xef | 0xeb | 0xdb | 0xdf if op16 => { // PXOR / POR / PAND / PANDN
                let (reg, rm) = self.modrm(rex);
                let b = match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] };
                let a = self.xmm[reg];
                self.xmm[reg] = match op2 { 0xef => a ^ b, 0xeb => a | b, 0xdb => a & b, _ => (!a) & b };
            }
            0x57 => { // XORPS / XORPD
                let (reg, rm) = self.modrm(rex);
                let b = match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] };
                self.xmm[reg] ^= b;
            }
            0x74 | 0x75 | 0x76 if op16 => { // PCMPEQB / W / D
                let (reg, rm) = self.modrm(rex);
                let b = match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] };
                let a = self.xmm[reg];
                let mut out = 0u128;
                let lane = match op2 { 0x74 => 1u32, 0x75 => 2, _ => 4 };
                let n = 16 / lane;
                for k in 0..n {
                    let sh = k * lane * 8;
                    let am = (a >> sh) & (mask(lane as u8) as u128);
                    let bm = (b >> sh) & (mask(lane as u8) as u128);
                    if am == bm { out |= (mask(lane as u8) as u128) << sh; }
                }
                self.xmm[reg] = out;
            }
            // scalar double / single arithmetic
            0x58 | 0x5c | 0x59 | 0x5e | 0x51 | 0x5d | 0x5f if rep == 0xF2 || rep == 0xF3 => {
                let (reg, rm) = self.modrm(rex);
                let single = rep == 0xF3;
                let width = if single { 4 } else { 8 };
                let b = match rm { Rm::Mem(a) => self.mem.read_sz(a, width), Rm::Reg(i) => (self.xmm[i] as u64) & mask(width) };
                let a = (self.xmm[reg] as u64) & mask(width);
                let r = if single {
                    let x = f32::from_bits(a as u32); let y = f32::from_bits(b as u32);
                    // SQRTSS is unary on the *source* operand, not the destination.
                    let z = match op2 { 0x58 => x + y, 0x5c => x - y, 0x59 => x * y, 0x5e => x / y,
                                        // x86 SQRTSS(-x) is the negative QNaN
                                        // indefinite, not a host-chosen NaN.
                                        0x51 => if y < 0.0 { f32::from_bits(0xFFC0_0000) } else { y.sqrt() },
                                        0x5d => if x < y { x } else { y }, _ => if x > y { x } else { y } };
                    z.to_bits() as u64
                } else {
                    let x = f64::from_bits(a); let y = f64::from_bits(b);
                    let z = match op2 { 0x58 => x + y, 0x5c => x - y, 0x59 => x * y, 0x5e => x / y,
                                        0x51 => if y < 0.0 { f64::from_bits(0xFFF8_0000_0000_0000) } else { y.sqrt() },
                                        0x5d => if x < y { x } else { y }, _ => if x > y { x } else { y } };
                    z.to_bits()
                };
                self.xmm[reg] = (self.xmm[reg] & !(mask(width) as u128)) | (r as u128);
            }
            // conversions
            0x2a if rep == 0xF2 || rep == 0xF3 => { // CVTSI2SD / CVTSI2SS
                let (reg, rm) = self.modrm(rex);
                let isz = if rexw { 8 } else { 4 };
                let v = sext(self.read_rm(rm, isz), isz) as i64;
                let r = if rep == 0xF3 { (v as f32).to_bits() as u64 } else { (v as f64).to_bits() };
                let width = if rep == 0xF3 { 4 } else { 8 };
                self.xmm[reg] = (self.xmm[reg] & !(mask(width) as u128)) | (r as u128);
            }
            0x2c | 0x2d if rep == 0xF2 || rep == 0xF3 => { // CVTTSD2SI / CVTSD2SI (and SS)
                let (reg, rm) = self.modrm(rex);
                let single = rep == 0xF3;
                let width = if single { 4 } else { 8 };
                let v = match rm { Rm::Mem(a) => self.mem.read_sz(a, width), Rm::Reg(i) => (self.xmm[i] as u64) & mask(width) };
                let osz = if rexw { 8 } else { 4 };
                let r = if single {
                    let x = f32::from_bits(v as u32);
                    if op2 == 0x2c { x.trunc() as i64 } else { x as i64 }
                } else {
                    let x = f64::from_bits(v);
                    if op2 == 0x2c { x.trunc() as i64 } else { x as i64 }
                };
                self.set(reg, osz, r as u64);
            }
            0x5a if rep == 0xF2 || rep == 0xF3 => { // CVTSD2SS (F2) / CVTSS2SD (F3)
                let (reg, rm) = self.modrm(rex);
                if rep == 0xF3 {
                    let v = match rm { Rm::Mem(a) => self.mem.r32(a), Rm::Reg(i) => self.xmm[i] as u32 };
                    let x = f32::from_bits(v) as f64;
                    self.xmm[reg] = (self.xmm[reg] & !0xFFFF_FFFF_FFFF_FFFFu128) | (x.to_bits() as u128);
                } else {
                    let v = match rm { Rm::Mem(a) => self.mem.r64(a), Rm::Reg(i) => self.xmm[i] as u64 };
                    let x = f64::from_bits(v) as f32;
                    self.xmm[reg] = (self.xmm[reg] & !0xFFFF_FFFFu128) | (x.to_bits() as u128);
                }
            }
            0x2e | 0x2f => { // UCOMISS/COMISS (none) / UCOMISD/COMISD (66)
                let (reg, rm) = self.modrm(rex);
                let double = op16;
                let width = if double { 8 } else { 4 };
                let b = match rm { Rm::Mem(a) => self.mem.read_sz(a, width), Rm::Reg(i) => (self.xmm[i] as u64) & mask(width) };
                let a = (self.xmm[reg] as u64) & mask(width);
                let (ord, lt, eq) = if double {
                    let x = f64::from_bits(a); let y = f64::from_bits(b);
                    (!x.is_nan() && !y.is_nan(), x < y, x == y)
                } else {
                    let x = f32::from_bits(a as u32); let y = f32::from_bits(b as u32);
                    (!x.is_nan() && !y.is_nan(), x < y, x == y)
                };
                if !ord { self.flags |= ZF | PF | CF; }
                else {
                    self.setflag(ZF, eq); self.setflag(PF, false); self.setflag(CF, lt);
                }
                self.setflag(OF, false); self.setflag(SF, false); self.setflag(AF, false);
            }
            _ => {
                if self.sse_packed(op2, rex, op16, rep)? { return Ok(()); }
                return Err(Error::Unsupported(format!("SSE 0F {op2:02X} (66={op16} rep={rep:02X})")));
            }
        }
        Ok(())
    }

    pub fn run(&mut self) -> Result<u64> {
        while !self.halted && self.steps < self.max_steps {
            self.step_guarded()?;
            self.steps += 1;
            if self.steps & 0x3FF == 0 { self.sched_tick(); }
        }
        if self.steps >= self.max_steps && !self.halted {
            return Err(Error::Fault("step limit exceeded".into()));
        }
        Ok(self.steps)
    }

    /// One instruction, routing CPU faults through x64 table SEH when a
    /// .pdata table covers the faulting RIP (stage 9). Falls back to the
    /// original error when no handler claims the exception.
    pub fn step_guarded(&mut self) -> Result<()> {
        match self.step() {
            Ok(()) => Ok(()),
            Err(Error::Fault(msg)) => {
                let code = if msg.starts_with("divide by zero") { 0xC000_0094u32 }
                    else if msg.starts_with("INT3") { 0x8000_0003 }
                    else if msg.starts_with("invalid opcode") || msg.starts_with("unknown opcode") { 0xC000_001D }
                    else { 0 };
                if code != 0 && self.mode == 64 && !self.func_tables.is_empty() {
                    if crate::unwind::dispatch_fault(self, code) { return Ok(()); }
                }
                Err(Error::Fault(msg))
            }
            Err(e) => Err(e),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Place `code` at 0x1000, set up a stack, and return a ready CPU.
    fn cpu_with(code: &[u8]) -> Cpu {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.write(0x1000, code);
        cpu.rip = 0x1000;
        cpu.r[RSP] = 0x8000;
        cpu.r[RBP] = 0x9000;
        cpu
    }

    #[test]
    fn rol_ror() {
        let mut c = cpu_with(&[
            0x48,0xB8, 0x01,0,0,0,0,0,0,0x80, // mov rax, 0x8000000000000001
            0x48,0xC1,0xC0,0x04,             // rol rax, 4
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x18);
        let mut c = cpu_with(&[
            0xB8, 0x78,0x56,0x34,0x12,       // mov eax, 0x12345678
            0xC1,0xC8,0x08,                 // ror eax, 8
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x7812_3456);
    }

    #[test]
    fn rcl_rcr_through_carry() {
        let mut c = cpu_with(&[0xB0,0x80, 0xF9, 0xD0,0xD0, 0xF4]); // mov al,0x80; stc; rcl al,1
        c.run().unwrap();
        assert_eq!(c.get(RAX, 1), 0x01);
        assert!(c.flag(CF));
        let mut c = cpu_with(&[0xB0,0x01, 0xF9, 0xD0,0xD8, 0xF4]); // mov al,1; stc; rcr al,1
        c.run().unwrap();
        assert_eq!(c.get(RAX, 1), 0x80);
        assert!(c.flag(CF));
    }

    #[test]
    fn shld_shrd() {
        let setup = [
            0x48,0xB8, 0x88,0x77,0x66,0x55,0x44,0x33,0x22,0x11, // mov rax,0x1122334455667788
            0x48,0xBB, 0x11,0x00,0xFF,0xEE,0xDD,0xCC,0xBB,0xAA, // mov rbx,0xAABBCCDDEEFF0011
        ];
        let mut code = setup.to_vec();
        code.extend_from_slice(&[0x48,0x0F,0xA4,0xD8,0x08, 0xF4]); // shld rax,rbx,8
        let mut c = cpu_with(&code);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x2233_4455_6677_88AA);
        let mut code = setup.to_vec();
        code.extend_from_slice(&[0x48,0x0F,0xAC,0xD8,0x08, 0xF4]); // shrd rax,rbx,8
        let mut c = cpu_with(&code);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x1111_2233_4455_6677);
    }

    #[test]
    fn bit_ops_bt_bts_btr_btc() {
        let mut c = cpu_with(&[
            0x31,0xC0,                         // xor eax,eax
            0x48,0x0F,0xBA,0xE8,0x05,          // bts rax,5
            0x48,0x0F,0xBA,0xE0,0x05,          // bt  rax,5  -> CF=1
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x20);
        assert!(c.flag(CF));
        // memory bit test: byte 0x80 at 0x2000, bt [rdx],7 -> CF=1
        let mut c = cpu_with(&[
            0x48,0xBA, 0x00,0x20,0,0,0,0,0,0,  // mov rdx,0x2000
            0x48,0x0F,0xBA,0x22,0x07,          // bt [rdx],7
            0xF4,
        ]);
        c.mem.w8(0x2000, 0x80);
        c.run().unwrap();
        assert!(c.flag(CF));
    }

    #[test]
    fn bsf_bsr_tzcnt_lzcnt_popcnt() {
        let mut c = cpu_with(&[
            0xB8, 0x00,0x01,0,0,               // mov eax,0x100
            0x0F,0xBC,0xD8,                    // bsf ebx,eax -> 8
            0x0F,0xBD,0xC8,                    // bsr ecx,eax -> 8
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBX], 8);
        assert_eq!(c.r[RCX], 8);
        let mut c = cpu_with(&[
            0x31,0xC0,                         // xor eax,eax
            0xF3,0x0F,0xBC,0xD8,               // tzcnt ebx,eax -> 32, CF=1
            0xF3,0x0F,0xBD,0xC8,               // lzcnt ecx,eax -> 32
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBX], 32);
        assert_eq!(c.r[RCX], 32);
        assert!(c.flag(CF));
        let mut c = cpu_with(&[
            0xB8, 0x00,0xFF,0x00,0xFF,         // mov eax,0xFF00FF00
            0xF3,0x0F,0xB8,0xD8,               // popcnt ebx,eax -> 16
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBX], 16);
    }

    #[test]
    fn bswap_xadd_cmpxchg() {
        let mut c = cpu_with(&[
            0xB8, 0x78,0x56,0x34,0x12,         // mov eax,0x12345678
            0x0F,0xC8,                         // bswap eax
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x7856_3412);
        let mut c = cpu_with(&[
            0xB8, 5,0,0,0,                     // mov eax,5
            0xBB, 7,0,0,0,                     // mov ebx,7
            0x0F,0xC1,0xD8,                    // xadd eax,ebx
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 12);
        assert_eq!(c.r[RBX], 5);
        // cmpxchg success: eax==ecx -> ecx=ebx, ZF=1
        let mut c = cpu_with(&[
            0xB8, 5,0,0,0,                     // mov eax,5
            0xB9, 5,0,0,0,                     // mov ecx,5
            0xBB, 9,0,0,0,                     // mov ebx,9
            0x0F,0xB1,0xD9,                    // cmpxchg ecx,ebx
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RCX], 9);
        assert!(c.flag(ZF));
    }

    #[test]
    fn rep_movsb_and_stosd() {
        let mut c = cpu_with(&[
            0xBE, 0x00,0x30,0,0,               // mov esi,0x3000
            0xBF, 0x00,0x40,0,0,               // mov edi,0x4000
            0xB9, 5,0,0,0,                     // mov ecx,5
            0xFC,                              // cld
            0xF3,0xA4,                         // rep movsb
            0xF4,
        ]);
        c.mem.write(0x3000, b"hello");
        c.run().unwrap();
        assert_eq!(c.mem.read(0x4000, 5), b"hello");
        assert_eq!(c.r[RCX], 0);
        assert_eq!(c.r[RSI], 0x3005);
        let mut c = cpu_with(&[
            0xB8, 0xEF,0xBE,0xAD,0xDE,         // mov eax,0xDEADBEEF
            0xBF, 0x00,0x50,0,0,               // mov edi,0x5000
            0xB9, 3,0,0,0,                     // mov ecx,3
            0xFC, 0xF3,0xAB,                   // cld; rep stosd
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 0xDEAD_BEEF);
        assert_eq!(c.mem.r32(0x5008), 0xDEAD_BEEF);
        assert_eq!(c.r[RCX], 0);
    }

    #[test]
    fn repe_cmpsb_repne_scasb() {
        let mut c = cpu_with(&[
            0xBE, 0x00,0x30,0,0,               // mov esi,0x3000
            0xBF, 0x00,0x40,0,0,               // mov edi,0x4000
            0xB9, 3,0,0,0,                     // mov ecx,3
            0xFC, 0xF3,0xA6,                   // cld; repe cmpsb
            0xF4,
        ]);
        c.mem.write(0x3000, b"aXc");
        c.mem.write(0x4000, b"aYc");
        c.run().unwrap();
        assert_eq!(c.r[RCX], 1); // stopped after 2nd byte
        assert!(!c.flag(ZF));
        let mut c = cpu_with(&[
            0xB0, 0x63,                        // mov al,'c'
            0xBF, 0x00,0x50,0,0,               // mov edi,0x5000
            0xB9, 4,0,0,0,                     // mov ecx,4
            0xFC, 0xF2,0xAE,                   // cld; repne scasb
            0xF4,
        ]);
        c.mem.write(0x5000, b"abc\0");
        c.run().unwrap();
        assert!(c.flag(ZF));
        assert_eq!(c.r[RCX], 1);
        assert_eq!(c.r[RDI], 0x5003);
    }

    #[test]
    fn high_byte_registers() {
        let mut c = cpu_with(&[
            0xB4,0x12,                         // mov ah,0x12
            0xB0,0x34,                         // mov al,0x34
            0x00,0xE0,                         // add al,ah
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.get(RAX, 1), 0x46);
        assert_eq!((c.r[RAX] >> 8) & 0xFF, 0x12);
        // With REX, index 4 is SPL not AH: mov r12b, 0x12
        let mut c = cpu_with(&[0x41,0xB4,0x12, 0xF4]);
        c.run().unwrap();
        assert_eq!(c.r[12] & 0xFF, 0x12);
    }

    #[test]
    fn sixteen_bit_operand() {
        let mut c = cpu_with(&[
            0x66,0xB8, 0xEF,0xBE,              // mov ax,0xBEEF
            0x66,0x05, 0x11,0x00,              // add ax,0x11
            0x66,0x89,0xC3,                    // mov bx,ax
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.get(RAX, 2), 0xBF00);
        assert_eq!(c.get(RBX, 2), 0xBF00);
        assert_eq!(c.r[RAX] >> 16, 0); // upper bits untouched (were 0)
    }

    #[test]
    fn loop_and_jrcxz() {
        let mut c = cpu_with(&[
            0xB9, 3,0,0,0,                     // mov ecx,3
            0x31,0xC0,                         // xor eax,eax
            0x83,0xC0,0x02,                    // add eax,2
            0xE2,0xFB,                         // loop -5
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 6);
        assert_eq!(c.r[RCX], 0);
        let mut c = cpu_with(&[
            0x31,0xC9,                         // xor ecx,ecx
            0xE3,0x05,                         // jrcxz +5 (skip mov eax,-1)
            0xB8, 0xFF,0xFF,0xFF,0xFF,         // mov eax,-1
            0xB8, 7,0,0,0,                     // mov eax,7
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 7);
    }

    #[test]
    fn enter_leave() {
        let mut c = cpu_with(&[
            0x48,0xB8, 0x42,0,0,0,0,0,0,0,     // mov rax,0x42
            0xC8, 0x08,0x00,0x00,              // enter 8,0
            0x48,0x89,0x45,0xF8,               // mov [rbp-8],rax
            0xC9,                              // leave
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBP], 0x9000); // restored
        assert_eq!(c.r[RSP], 0x8000);
    }

    #[test]
    fn mul_unsigned_and_8bit() {
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x80, // mov rax,0x8000000000000000
            0x48,0xBB, 0x02,0,0,0,0,0,0,0,             // mov rbx,2
            0x48,0xF7,0xE3,                            // mul rbx -> rdx:rax = 1:0
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0);
        assert_eq!(c.r[RDX], 1);
        assert!(c.flag(CF));
        let mut c = cpu_with(&[0xB0,0x10, 0xB3,0x03, 0xF6,0xE3, 0xF4]); // mov al,16; mov bl,3; mul bl
        c.run().unwrap();
        assert_eq!(c.get(RAX, 1), 0x30); // 48
        assert!(!c.flag(CF));
    }

    #[test]
    fn cbw_cdqe_cdq_sahf() {
        let mut c = cpu_with(&[
            0xB8, 0xFF,0xFF,0xFF,0xFF,         // mov eax,-1
            0x48,0x98,                         // cdqe -> rax=-1
            0x48,0x99,                         // cqo  -> rdx=-1
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RAX], MASK64);
        assert_eq!(c.r[RDX], MASK64);
        // LAHF: flags -> AH (CF=1 lands in AH bit 0)
        let mut c = cpu_with(&[
            0x31,0xC0,                         // xor eax,eax
            0xF9,                              // stc
            0x9F,                              // lahf
            0xF4,
        ]);
        c.run().unwrap();
        assert!((c.r[RAX] >> 8) & 1 != 0);
        // SAHF: AH -> flags (AH bit 0 sets CF)
        let mut c = cpu_with(&[
            0xB4,0x01,                         // mov ah,1
            0xF8,                              // clc
            0x9E,                              // sahf
            0xF4,
        ]);
        c.run().unwrap();
        assert!(c.flag(CF));
    }

    #[test]
    fn mode32_push_pop_and_abs() {
        let mut c = cpu_with(&[
            0xB8, 0x34,0x12,0,0,               // mov eax,0x1234
            0x40,                              // inc eax (32-bit opcode)
            0x50,                              // push eax
            0x5B,                              // pop ebx
            0x8B,0x0D, 0x00,0x20,0,0,          // mov ecx,[0x2000] (absolute)
            0xF4,
        ]);
        c.mode = 32;
        c.mem.w32(0x2000, 0xCAFE_BABE);
        c.run().unwrap();
        assert_eq!(c.r[RAX], 0x1235);
        assert_eq!(c.r[RBX], 0x1235);
        assert_eq!(c.r[RCX], 0xCAFE_BABE);
        assert_eq!(c.r[RSP], 0x8000); // 4-byte push/pop balanced
    }

    #[test]
    fn sse_scalar_double() {
        let mut c = cpu_with(&[
            0xF2,0x0F,0x10,0x02,               // movsd xmm0,[rdx]
            0xF2,0x0F,0x58,0xC1,               // addsd xmm0,xmm1
            0xF2,0x0F,0x59,0xC1,               // mulsd xmm0,xmm1
            0xF4,
        ]);
        c.mem.w64(0x2000, 0x4008_0000_0000_0000); // 3.0
        c.r[RDX] = 0x2000;
        c.xmm[1] = 0x4000_0000_0000_0000u128; // 2.0
        c.run().unwrap();
        assert_eq!(c.xmm[0] as u64, 0x4024_0000_0000_0000); // 10.0
    }

    #[test]
    fn sse_convert_and_compare() {
        let mut c = cpu_with(&[
            0x48,0xC7,0xC0, 0xF9,0xFF,0xFF,0xFF, // mov rax,-7
            0xF2,0x48,0x0F,0x2A,0xC0,            // cvtsi2sd xmm0,rax
            0xF2,0x48,0x0F,0x2C,0xD8,            // cvttsd2si rbx,xmm0
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBX], MASK64 - 6); // -7
        let mut c = cpu_with(&[0x66,0x0F,0x2E,0xC1, 0xF4]); // ucomisd xmm0,xmm1
        c.xmm[0] = 0x3FF0_0000_0000_0000u128; // 1.0
        c.xmm[1] = 0x4000_0000_0000_0000u128; // 2.0
        c.run().unwrap();
        assert!(c.flag(CF));
        assert!(!c.flag(ZF));
    }

    #[test]
    fn sse_sqrt_uses_source_operand() {
        // SQRTSD/SQRTSS are unary on the *source*; the interpreter used to take
        // the square root of the destination instead. (Hex literals keep mrustc's
        // constant evaluator away from float method calls.)
        let mut c = cpu_with(&[0xF2,0x0F,0x51,0xC1, 0xF4]); // sqrtsd xmm0,xmm1
        c.xmm[0] = 0x4000_0000_0000_0000u128; // 2.0
        c.xmm[1] = 0x4022_0000_0000_0000u128; // 9.0
        c.run().unwrap();
        assert_eq!(c.xmm[0] as u64, 0x4008_0000_0000_0000u64); // 3.0
        // a negative source gives the negative QNaN indefinite (x86 behaviour)
        let mut c = cpu_with(&[0xF3,0x0F,0x51,0xC1, 0xF4]); // sqrtss xmm0,xmm1
        c.xmm[0] = 0x3F80_0000u128; // 1.0f32
        c.xmm[1] = 0xC080_0000u128; // -4.0f32
        c.run().unwrap();
        assert_eq!(c.xmm[0] as u32, 0xFFC0_0000u32);
        // packed form, lane-wise
        let mut c = cpu_with(&[0x0F,0x51,0xC1, 0xF4]);      // sqrtps xmm0,xmm1
        c.xmm[1] = 0x4180_0000u128 | (0xBF80_0000u128 << 32); // 16.0f32, -1.0f32
        c.run().unwrap();
        assert_eq!(c.xmm[0] as u32, 0x4080_0000u32);         // 4.0f32
        assert_eq!((c.xmm[0] >> 32) as u32, 0xFFC0_0000u32);
    }

    #[test]
    fn sse_packed_logic_and_movd() {
        let mut c = cpu_with(&[
            0x66,0x0F,0xEF,0xC0,               // pxor xmm0,xmm0
            0xF4,
        ]);
        c.xmm[0] = !0u128;
        c.run().unwrap();
        assert_eq!(c.xmm[0], 0);
        let mut c = cpu_with(&[
            0xB8, 0x78,0x56,0x34,0x12,         // mov eax,0x12345678
            0x66,0x0F,0x6E,0xC0,               // movd xmm0,eax
            0x66,0x0F,0x7E,0xC3,               // movd ebx,xmm0
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.r[RBX], 0x1234_5678);
    }

    #[test]
    fn sse_movsd_preserves_upper() {
        let mut c = cpu_with(&[0xF2,0x0F,0x10,0xC1, 0xF4]); // movsd xmm0,xmm1 (reg)
        c.xmm[0] = (0xAABB_CCDD_EEFF_0011u128 << 64) | 0x1234_5678_90AB_CDEFu128;
        c.xmm[1] = 0x9999_8888_7777_6666u128;
        c.run().unwrap();
        assert_eq!(c.xmm[0] as u64, 0x9999_8888_7777_6666);
        assert_eq!(c.xmm[0] >> 64, 0xAABB_CCDD_EEFF_0011); // upper preserved
    }

    #[test]
    fn sse_pcmpeqb() {
        let mut c = cpu_with(&[
            0x66,0x0F,0x6F,0x02,               // movdqa xmm0,[rdx]
            0x66,0x0F,0x6F,0x0A,               // movdqa xmm1,[rdx]
            0x66,0x0F,0x74,0xC1,               // pcmpeqb xmm0,xmm1
            0xF4,
        ]);
        c.mem.write(0x2000, &[0x5Au8; 16]);
        c.r[RDX] = 0x2000;
        c.run().unwrap();
        assert_eq!(c.xmm[0], !0u128);
    }

    // ---- x87 FPU integration (real instruction encodings) ----

    #[test]
    fn x87_fld_fadd_fstp_m64() {
        // fld qword [rax]; fadd qword [rbx]; fstp qword [rcx]  => 3.0 + 2.0 = 5.0
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,   // mov rax, 0x2000
            0xDD,0x00,                          // fld qword [rax]
            0x48,0xBB, 0x08,0x20,0,0,0,0,0,0,   // mov rbx, 0x2008
            0xDC,0x03,                          // fadd qword [rbx]
            0x48,0xB9, 0x10,0x20,0,0,0,0,0,0,   // mov rcx, 0x2010
            0xDD,0x19,                          // fstp qword [rcx]
            0xF4,
        ]);
        c.mem.store64(0x2000, 3.0f64.to_bits());
        c.mem.store64(0x2008, 2.0f64.to_bits());
        c.run().unwrap();
        assert_eq!(f64::from_bits(c.mem.load64(0x2010)), 5.0);
        assert_eq!(c.fpu.top(), 0); // stack empty after fstp
    }

    #[test]
    fn x87_fild_fistp_m32() {
        // fild dword [rax]; fistp dword [rbx]  => 42 -> 42
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDB,0x00,                          // fild dword [rax]
            0x48,0xBB, 0x04,0x20,0,0,0,0,0,0,
            0xDB,0x1B,                          // fistp dword [rbx]
            0xF4,
        ]);
        c.mem.store32(0x2000, 42);
        c.run().unwrap();
        assert_eq!(c.mem.load32(0x2004), 42);
    }

    #[test]
    fn x87_fild_fiadd_fistp() {
        // 10 + 5 = 15 through integer-source FIADD
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDB,0x00,                          // fild dword [rax]  (10)
            0x48,0xBB, 0x04,0x20,0,0,0,0,0,0,
            0xDA,0x03,                          // fiadd dword [rbx] (+5)
            0x48,0xB9, 0x08,0x20,0,0,0,0,0,0,
            0xDB,0x19,                          // fistp dword [rcx]
            0xF4,
        ]);
        c.mem.store32(0x2000, 10);
        c.mem.store32(0x2004, 5);
        c.run().unwrap();
        assert_eq!(c.mem.load32(0x2008), 15);
    }

    #[test]
    fn x87_fld1_faddp() {
        // fld1; fld1; faddp st(1),st(0); fstp [rax]  => 2.0
        let mut c = cpu_with(&[
            0xD9,0xE8,                          // fld1
            0xD9,0xE8,                          // fld1
            0xDE,0xC1,                          // faddp st(1),st(0)
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDD,0x18,                          // fstp qword [rax]
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(f64::from_bits(c.mem.load64(0x2000)), 2.0);
    }

    #[test]
    fn x87_fcomi_flags() {
        // fld1; fldz; fcomi st0,st1  => 0 < 1 -> CF=1, ZF=0
        let mut c = cpu_with(&[0xD9,0xE8, 0xD9,0xEE, 0xDB,0xF1, 0xF4]);
        c.run().unwrap();
        assert!(c.flag(CF));
        assert!(!c.flag(ZF));
        // equal case: fld1; fld1; fcomi -> ZF=1, CF=0
        let mut c = cpu_with(&[0xD9,0xE8, 0xD9,0xE8, 0xDB,0xF1, 0xF4]);
        c.run().unwrap();
        assert!(c.flag(ZF));
        assert!(!c.flag(CF));
    }

    #[test]
    fn x87_fxch() {
        // fld1; fldpi; fxch st1; fstp [rax]  => stores 1.0, leaves pi on stack
        let mut c = cpu_with(&[
            0xD9,0xE8,                          // fld1     st0=1
            0xD9,0xEB,                          // fldpi    st0=pi st1=1
            0xD9,0xC9,                          // fxch st1 st0=1 st1=pi
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDD,0x18,                          // fstp [rax]
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(f64::from_bits(c.mem.load64(0x2000)), 1.0);
        assert!((c.fpu.st(0) - std::f64::consts::PI).abs() < 1e-12);
    }

    #[test]
    fn x87_distance_sqrt() {
        // sqrt(3^2 + 4^2) = 5  — a typical game math sequence.
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDB,0x00,                          // fild dword [rax]   st0=3
            0xDC,0xC8,                          // fmul st0,st0       st0=9
            0x48,0xBB, 0x04,0x20,0,0,0,0,0,0,
            0xDB,0x03,                          // fild dword [rbx]   st0=4 st1=9
            0xDC,0xC8,                          // fmul st0,st0       st0=16 st1=9
            0xDE,0xC1,                          // faddp st1,st0      st0=25
            0xD9,0xFA,                          // fsqrt              st0=5
            0x48,0xB9, 0x08,0x20,0,0,0,0,0,0,
            0xDD,0x19,                          // fstp qword [rcx]
            0xF4,
        ]);
        c.mem.store32(0x2000, 3);
        c.mem.store32(0x2004, 4);
        c.run().unwrap();
        assert_eq!(f64::from_bits(c.mem.load64(0x2008)), 5.0);
    }

    #[test]
    fn x87_fsin_fcos() {
        // fldpi; fsin; fstp [rax]  => sin(pi) ~ 0
        let mut c = cpu_with(&[
            0xD9,0xEB,                          // fldpi
            0xD9,0xFE,                          // fsin
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDD,0x18,                          // fstp [rax]
            0xF4,
        ]);
        c.run().unwrap();
        assert!(f64::from_bits(c.mem.load64(0x2000)).abs() < 1e-12);
    }

    #[test]
    fn x87_fistp_rounding_and_indefinite() {
        // fild 7; fild 2; fdivp -> 3.5; fistp (nearest-even) -> 4
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xDB,0x00,                          // fild dword [rax]  (7)
            0x48,0xBB, 0x04,0x20,0,0,0,0,0,0,
            0xDB,0x03,                          // fild dword [rbx]  (2)  st0=2 st1=7
            0xDE,0xF9,                          // fdivp st1,st0     st0=7/2=3.5
            0x48,0xB9, 0x08,0x20,0,0,0,0,0,0,
            0xDB,0x19,                          // fistp dword [rcx]
            0xF4,
        ]);
        c.mem.store32(0x2000, 7);
        c.mem.store32(0x2004, 2);
        c.run().unwrap();
        assert_eq!(c.mem.load32(0x2008), 4); // 3.5 rounds to even -> 4
    }

    #[test]
    fn x87_fnstcw_fldcw() {
        // fnstcw [rax]; fldcw [rax]  => control word round-trips (default 0x037F)
        let mut c = cpu_with(&[
            0x48,0xB8, 0x00,0x20,0,0,0,0,0,0,
            0xD9,0x38,                          // fnstcw [rax]
            0xD9,0x28,                          // fldcw [rax]
            0xF4,
        ]);
        c.run().unwrap();
        assert_eq!(c.mem.load16(0x2000), 0x037F);
        assert_eq!(c.fpu.cw, 0x037F);
    }
}
