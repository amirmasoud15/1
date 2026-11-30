//! x86-64 interpreter — the correctness-first translation core.
//!
//! This is a from-scratch decoder + executor for a solid subset of x86-64.
//! It runs on ANY host architecture (including ARM64) because it interprets
//! x86 semantics in pure Rust. A future dynarec backend (x86→ARM64 JIT, in the
//! spirit of FEX/Box64) can replace `step` hot paths without changing the
//! memory model, the Win32 layer or the loader — that is the unified design.
//!
//! Verified against a reference implementation (see docs): arithmetic, loops,
//! CALL/RET, IMUL, Jcc/SETcc/CMOVcc, shifts, RIP-relative LEA, the Win32 import
//! thunk bridge and the NT-style SYSCALL bridge.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::memory::{GuestMemory, MASK64};
use crate::win32;

// RFLAGS bits we model
pub const CF: u64 = 1;
pub const PF: u64 = 4;
pub const ZF: u64 = 0x40;
pub const SF: u64 = 0x80;
pub const OF: u64 = 0x800;

// General register indices
pub const RAX: usize = 0; pub const RCX: usize = 1; pub const RDX: usize = 2;
pub const RBX: usize = 3; pub const RSP: usize = 4; pub const RBP: usize = 5;
pub const RSI: usize = 6; pub const RDI: usize = 7;

#[derive(Clone, Copy)]
enum Rm { Reg(usize), Mem(u64) }

pub fn mask(sz: u8) -> u64 {
    if sz >= 8 { MASK64 } else { (1u64 << (sz as u32 * 8)) - 1 }
}

pub fn sext(v: u64, sz: u8) -> u64 {
    let bits = sz as u32 * 8;
    let v = v & mask(sz);
    if bits < 64 && (v & (1u64 << (bits - 1))) != 0 {
        v.wrapping_sub(1u64 << bits)
    } else {
        v
    }
}

fn parity(v: u64) -> bool {
    (v as u8).count_ones() % 2 == 0
}

pub struct Cpu {
    pub mem: GuestMemory,
    pub r: [u64; 16],
    pub rip: u64,
    pub flags: u64,
    pub halted: bool,
    pub exit_code: Option<u32>,
    pub output: Vec<u8>,
    pub echo_stdout: bool,
    pub thunks: HashMap<u64, u32>,
    /// Human-readable label per thunk id (for diagnostics on unimplemented APIs).
    pub thunk_labels: HashMap<u32, String>,
    /// Warnings collected at runtime (e.g. calls to unimplemented Win32 APIs).
    pub warnings: Vec<String>,
    /// Win32 last-error code (GetLastError/SetLastError).
    pub last_error: u32,
    /// Bump allocator cursor for VirtualAlloc/HeapAlloc/syscall-alloc.
    pub alloc_brk: u64,
    /// Preferred base of the loaded main image (for GetModuleHandle(NULL)).
    pub image_base: u64,
    pub max_steps: u64,
    pub steps: u64,
}

impl Cpu {
    pub fn new(mem: GuestMemory) -> Cpu {
        Cpu {
            mem, r: [0; 16], rip: 0, flags: 0, halted: false, exit_code: None,
            output: Vec::new(), echo_stdout: false, thunks: HashMap::new(),
            thunk_labels: HashMap::new(), warnings: Vec::new(),
            last_error: 0, alloc_brk: 0x2000_0000, image_base: 0,
            max_steps: 5_000_000, steps: 0,
        }
    }

    // ---- registers ----
    pub fn get(&self, idx: usize, sz: u8) -> u64 { self.r[idx] & mask(sz) }
    pub fn set(&mut self, idx: usize, sz: u8, v: u64) {
        match sz {
            8 => self.r[idx] = v & MASK64,
            4 => self.r[idx] = v & 0xFFFF_FFFF, // 32-bit writes zero-extend
            2 => self.r[idx] = (self.r[idx] & !0xFFFF) | (v & 0xFFFF),
            _ => self.r[idx] = (self.r[idx] & !0xFF) | (v & 0xFF),
        }
    }

    fn flag(&self, f: u64) -> bool { self.flags & f != 0 }
    fn setflag(&mut self, f: u64, on: bool) {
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

    /// SUB/CMP/SBB/DEC/NEG flags. `b` is u128 so SBB can pass b+carry without
    /// losing the overflow bit (matches the reference exactly). Returns result.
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

    // ---- fetch ----
    fn fetch(&mut self, n: usize) -> Vec<u8> {
        let b = self.mem.read(self.rip, n);
        self.rip = self.rip.wrapping_add(n as u64);
        b
    }
    fn u8(&mut self) -> u8 { self.fetch(1)[0] }
    fn i8(&mut self) -> i8 { self.fetch(1)[0] as i8 }
    fn u16(&mut self) -> u16 { let b = self.fetch(2); u16::from_le_bytes([b[0], b[1]]) }
    fn u32(&mut self) -> u32 { let b = self.fetch(4); u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }
    fn i32(&mut self) -> i32 { self.u32() as i32 }
    fn u64(&mut self) -> u64 {
        let b = self.fetch(8);
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }

    // ---- stack ----
    fn push(&mut self, v: u64) {
        self.r[RSP] = self.r[RSP].wrapping_sub(8);
        let sp = self.r[RSP];
        self.mem.w64(sp, v);
    }
    fn pop(&mut self) -> u64 {
        let sp = self.r[RSP];
        let v = self.mem.r64(sp);
        self.r[RSP] = self.r[RSP].wrapping_add(8);
        v
    }

    // ---- modrm / sib ----
    fn modrm(&mut self, rex: u8) -> (usize, Rm) {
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
                addr = addr.wrapping_add(self.r[index] << scale);
            }
            if mod_ == 0 && (base & 7) == 5 {
                addr = addr.wrapping_add(self.i32() as i64 as u64);
            } else {
                addr = addr.wrapping_add(self.r[base]);
            }
        } else if mod_ == 0 && rm == 5 {
            let disp = self.i32();
            addr = self.rip.wrapping_add(disp as i64 as u64);
            return (reg, Rm::Mem(addr));
        } else {
            let rm = rm as usize + if rex & 1 != 0 { 8 } else { 0 };
            addr = addr.wrapping_add(self.r[rm]);
        }
        if mod_ == 1 {
            addr = addr.wrapping_add(self.i8() as i64 as u64);
        } else if mod_ == 2 {
            addr = addr.wrapping_add(self.i32() as i64 as u64);
        }
        (reg, Rm::Mem(addr))
    }

    fn read_rm(&self, rm: Rm, sz: u8) -> u64 {
        match rm { Rm::Reg(i) => self.get(i, sz), Rm::Mem(a) => self.mem.read_sz(a, sz) }
    }
    fn write_rm(&mut self, rm: Rm, sz: u8, v: u64) {
        match rm { Rm::Reg(i) => self.set(i, sz, v), Rm::Mem(a) => self.mem.write_sz(a, sz, v) }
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
        if cnt == 0 { return Ok(()); }
        let bits = sz as u32 * 8;
        let v = self.read_rm(rm, sz);
        match which {
            4 => { // SHL — CF computed in u128 so bit `bits` survives (sz=8 → bit 64)
                let r = v.wrapping_shl(cnt as u32);
                self.write_rm(rm, sz, r);
                self.logic_flags(r, sz);
                self.setflag(CF, ((v as u128) << (cnt - 1)) & (1u128 << bits) != 0);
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
        } else {
            ((self.get(RDX, 4) as u128) << 32) | self.get(RAX, 4) as u128
        };
        let (q, rem) = if signed {
            // sign-extend the dividend from its natural width (2*sz bytes)
            let d = if sz == 8 { dividend as i128 } else { sext(dividend as u64, 8) as i64 as i128 };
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

    fn call_target(&mut self, target: u64) {
        if let Some(&id) = self.thunks.get(&target) {
            let ret = win32::dispatch_thunk(self, id);
            self.r[RAX] = ret & MASK64;
            self.rip = self.pop();
        } else {
            self.rip = target;
        }
    }

    // ---- one instruction ----
    pub fn step(&mut self) -> Result<()> {
        let start = self.rip;
        let mut rex = 0u8;
        loop {
            let b = self.mem.r8(self.rip);
            if (0x40..=0x4f).contains(&b) {
                rex = b; self.rip += 1;
            } else if matches!(b, 0x66 | 0x67 | 0xf2 | 0xf3 | 0x2e | 0x3e | 0x26 | 0x36 | 0x64 | 0x65) {
                self.rip += 1;
            } else {
                break;
            }
        }
        let w = rex & 8 != 0;
        let sz: u8 = if w { 8 } else { 4 };
        let op = self.u8();

        match op {
            // MOV r/m,r ; r,r/m
            0x88 | 0x89 | 0x8a | 0x8b => {
                let s = if matches!(op, 0x88 | 0x8a) { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                if matches!(op, 0x88 | 0x89) {
                    let v = self.get(reg, s); self.write_rm(rm, s, v);
                } else {
                    let v = self.read_rm(rm, s); self.set(reg, s, v);
                }
            }
            // MOV r, imm
            0xb0..=0xbf => {
                let mut idx = (op - 0xb0) as usize & 7;
                if rex & 1 != 0 { idx += 8; }
                if op >= 0xb8 {
                    let imm = if w { self.u64() } else { self.u32() as u64 };
                    self.set(idx, sz, imm);
                } else {
                    let imm = self.u8() as u64; self.set(idx, 1, imm);
                }
            }
            // MOV rm, imm
            0xc6 | 0xc7 => {
                let s = if op == 0xc6 { 1 } else { sz };
                let (_reg, rm) = self.modrm(rex);
                let imm = if op == 0xc6 { self.u8() as u64 }
                          else if w { self.i32() as i64 as u64 }
                          else { self.u32() as u64 };
                self.write_rm(rm, s, imm);
            }
            // ALU rm,r / r,rm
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
            // ALU rm, imm
            0x80 | 0x81 | 0x83 => {
                let s = if op == 0x80 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let which = reg & 7;
                let imm = if op == 0x80 { self.u8() as u64 }
                          else if op == 0x83 { (self.i8() as i64 as u64) & mask(s) }
                          else { (self.i32() as i64 as u64) & mask(s) };
                let a = self.read_rm(rm, s);
                let res = self.alu(which, a, imm, s);
                if which != 7 { self.write_rm(rm, s, res); }
            }
            // TEST
            0x84 | 0x85 => {
                let s = if op == 0x84 { 1 } else { sz };
                let (reg, rm) = self.modrm(rex);
                let a = self.read_rm(rm, s); let b = self.get(reg, s);
                self.logic_flags(a & b, s);
            }
            0xa8 | 0xa9 => {
                let s = if op == 0xa8 { 1 } else { sz };
                let imm = if s == 1 { self.u8() as u64 } else { self.u32() as u64 };
                let a = self.get(0, s);
                self.logic_flags(a & imm, s);
            }
            // INC/DEC/PUSH/CALL/JMP rm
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
                    6 => { let v = self.read_rm(rm, 8); self.push(v); }
                    4 => { self.rip = self.read_rm(rm, 8); }
                    2 => { let t = self.read_rm(rm, 8); self.push(self.rip); self.call_target(t); }
                    _ => return Err(Error::Unsupported(format!("FF /{which}"))),
                }
            }
            0x50..=0x57 => { let idx = (op - 0x50) as usize + if rex & 1 != 0 { 8 } else { 0 }; let v = self.r[idx]; self.push(v); }
            0x58..=0x5f => { let idx = (op - 0x58) as usize + if rex & 1 != 0 { 8 } else { 0 }; let v = self.pop(); self.r[idx] = v; }
            0x6a => { let v = self.i8() as i64 as u64; self.push(v); }
            0x68 => { let v = self.i32() as i64 as u64; self.push(v); }
            0xeb => { let rel = self.i8(); self.rip = self.rip.wrapping_add(rel as i64 as u64); }
            0xe9 => { let rel = self.i32(); self.rip = self.rip.wrapping_add(rel as i64 as u64); }
            0xe8 => { let rel = self.i32(); let t = self.rip.wrapping_add(rel as i64 as u64); self.push(self.rip); self.call_target(t); }
            0x70..=0x7f => { let rel = self.i8(); if self.cond(op - 0x70) { self.rip = self.rip.wrapping_add(rel as i64 as u64); } }
            0xc3 => { self.rip = self.pop(); }
            0xc2 => { let n = self.u16(); self.rip = self.pop(); self.r[RSP] = self.r[RSP].wrapping_add(n as u64); }
            0x90 => {}
            0xf4 => { self.halted = true; }
            0xcc => return Err(Error::Fault("INT3 breakpoint".into())),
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
            0x0f => { let op2 = self.u8(); self.two_byte(op2, rex, sz, w)?; }
            0x69 => { let (reg, rm) = self.modrm(rex); let a = self.read_rm(rm, sz); let imm = self.i32() as i128;
                      let r = (sext(a, sz) as i64 as i128) * imm; self.set(reg, sz, r as u64);
                      self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
            0x6b => { let (reg, rm) = self.modrm(rex); let a = self.read_rm(rm, sz); let imm = self.i8() as i128;
                      let r = (sext(a, sz) as i64 as i128) * imm; self.set(reg, sz, r as u64);
                      self.setflag(CF, r != sext(r as u64, sz) as i64 as i128); self.setflag(OF, self.flag(CF)); }
            0xf7 => {
                let (reg, rm) = self.modrm(rex);
                match reg & 7 {
                    0 => { let imm = self.u32() as u64; let a = self.read_rm(rm, sz); self.logic_flags(a & imm, sz); }
                    2 => { let a = self.read_rm(rm, sz); self.write_rm(rm, sz, !a); }
                    3 => { let a = self.read_rm(rm, sz); let r = self.sub_flags(0, a as u128, sz); self.setflag(CF, a != 0); self.write_rm(rm, sz, r); }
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
                    _ => return Err(Error::Unsupported(format!("F6 /{}", reg & 7))),
                }
            }
            0x63 => { let (reg, rm) = self.modrm(rex); let v = sext(self.read_rm(rm, 4), 4); self.set(reg, sz, v); }
            0x99 => { if w { let s = if self.get(RAX, 8) & (1u64 << 63) != 0 { MASK64 } else { 0 }; self.set(RDX, 8, s); }
                      else { let s = if self.get(RAX, 4) & (1u64 << 31) != 0 { 0xFFFF_FFFF } else { 0 }; self.set(RDX, 4, s); } }
            0x86 | 0x87 => { let s = if op == 0x86 { 1 } else { sz }; let (reg, rm) = self.modrm(rex);
                             let a = self.get(reg, s); let b = self.read_rm(rm, s); self.set(reg, s, b); self.write_rm(rm, s, a); }
            _ => return Err(Error::Unsupported(format!("opcode 0x{op:02X} at 0x{start:X}"))),
        }
        Ok(())
    }

    fn two_byte(&mut self, op2: u8, rex: u8, sz: u8, _w: bool) -> Result<()> {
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
            0x05 => win32::syscall(self)?,
            0x1f => { let (_r, _rm) = self.modrm(rex); }
            _ => return Err(Error::Unsupported(format!("0F {op2:02X}"))),
        }
        Ok(())
    }

    pub fn run(&mut self) -> Result<u64> {
        while !self.halted && self.steps < self.max_steps {
            self.step()?;
            self.steps += 1;
        }
        if self.steps >= self.max_steps && !self.halted {
            return Err(Error::Fault("step limit exceeded".into()));
        }
        Ok(self.steps)
    }
}
