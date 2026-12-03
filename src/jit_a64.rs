//! Stage 14: native AArch64 block JIT backend.
//!
//! On an ARM64 host this emits real AArch64 machine code for hot guest blocks
//! and executes it directly (same `JitCtx` contract as the x86-64 backend). On
//! any host the emitted bytes can be run through the tiny `a64emu` interpreter
//! for differential testing, and were cross-validated against Unicorn (QEMU's
//! ARM64 model) in the sandbox.
//!
//! Design (context-threaded): guest GPRs live in `JitCtx` (base register x19).
//! Unlike x86-64, ARM64 NZCV does not match x86 EFLAGS, so after every flag-
//! writing guest op the backend *materializes* the x86 flags (CF/PF/ZF/SF/OF;
//! AF is left untouched exactly like the interpreter) into `ctx.flags`. Guest
//! memory is reached only through the shared `blr` helper pointers. Blocks end
//! at control transfers or unsupported opcodes; the dispatcher re-enters.
//!
//! Stage-14 subset: MOV, ADD/SUB/ADC/SBB, AND/OR/XOR/TEST/CMP, INC/DEC, NEG/NOT,
//! LEA, MOVZX/MOVSX, PUSH/POP, SETcc, CMOVcc, Jcc, JMP, CALL/RET, NOP (32/64-bit
//! operands). IMUL, shifts/rotates, DIV, SSE/x87, strings and 8/16-bit ALU fall
//! back to the interpreter (next extension).

use crate::cpu::{Cpu, RCX, RSP};
use crate::error::Result;
use crate::jit::{JitCtx, Dec, Addr, CTX_FLAGS, CTX_RIP, CTX_STEPS, CTX_OPAQUE, CTX_BUDGET,
                 CTX_LOAD8, CTX_LOAD16, CTX_LOAD32, CTX_LOAD64,
                 CTX_STORE8, CTX_STORE16, CTX_STORE32, CTX_STORE64};
use crate::memory::GuestMemory;

// host register roles
const CX: u8 = 19;             // ctx pointer (callee-saved)
const A: u8 = 9; const B: u8 = 10; const R: u8 = 11; const FL: u8 = 12;
const T0: u8 = 13; const T1: u8 = 14; const T2: u8 = 15; const TMP: u8 = 16;

// ARM64 condition codes
const EQ: u32 = 0; const NE: u32 = 1; const LO: u32 = 3; const HS: u32 = 2;

pub(crate) struct A64 { pub code: Vec<u32>, m32: bool }

#[allow(clippy::identity_op)]
impl A64 {
    fn new(m32: bool) -> A64 { A64 { code: Vec::new(), m32 } }
    fn w(&mut self, x: u32) { self.code.push(x); }
    fn here(&self) -> usize { self.code.len() }
    fn sfbit(sf: bool) -> u32 { if sf { 1 << 31 } else { 0 } }

    fn movz(&mut self, rd: u8, imm16: u16, hw: u32, sf: bool) {
        self.w(0x5280_0000 | Self::sfbit(sf) | (hw << 21) | ((imm16 as u32) << 5) | rd as u32);
    }
    fn movk(&mut self, rd: u8, imm16: u16, hw: u32, sf: bool) {
        self.w(0x7280_0000 | Self::sfbit(sf) | (hw << 21) | ((imm16 as u32) << 5) | rd as u32);
    }
    fn mov_imm(&mut self, rd: u8, val: u64, sf: bool) {
        let chunks = if sf { 4 } else { 2 };
        let mut first = true;
        for i in 0..chunks {
            let c = ((val >> (i * 16)) & 0xFFFF) as u16;
            if first { self.movz(rd, c, i, sf); first = false; }
            else if c != 0 { self.movk(rd, c, i, sf); }
        }
    }
    fn mov(&mut self, rd: u8, rm: u8, sf: bool) { self.orr(rd, 31, rm, sf); }
    // logical (shifted register, shift=LSL #imm6)
    fn log_shift(&mut self, opc: u32, n: bool, rd: u8, rn: u8, rm: u8, shift: u32, imm6: u32, sf: bool) {
        self.w(0x0A00_0000 | Self::sfbit(sf) | (opc << 29) | (shift << 22) | ((n as u32) << 21)
               | (rm as u32) << 16 | (imm6 << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn and(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.log_shift(0, false, rd, rn, rm, 0, 0, sf); }
    fn orr(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.log_shift(1, false, rd, rn, rm, 0, 0, sf); }
    fn eor(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.log_shift(2, false, rd, rn, rm, 0, 0, sf); }
    fn eor_lsr(&mut self, rd: u8, rn: u8, rm: u8, imm6: u32, sf: bool) { self.log_shift(2, false, rd, rn, rm, 1, imm6, sf); }
    fn mvn(&mut self, rd: u8, rm: u8, sf: bool) { self.log_shift(1, true, rd, 31, rm, 0, 0, sf); }
    fn bic(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.log_shift(0, true, rd, rn, rm, 0, 0, sf); }
    fn and_imm(&mut self, rd: u8, rn: u8, imm: u64) { self.mov_imm(T2, imm, true); self.and(rd, rn, T2, true); }
    // add/sub (shifted register)
    fn addsub_shift(&mut self, sub: bool, s: bool, rd: u8, rn: u8, rm: u8, sf: bool) {
        let base: u32 = 0x0B00_0000 | ((sub as u32) << 30) | ((s as u32) << 29);
        self.w(base | Self::sfbit(sf) | (rm as u32) << 16 | (rn as u32) << 5 | rd as u32);
    }
    fn add(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.addsub_shift(false, false, rd, rn, rm, sf); }
    fn sub(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.addsub_shift(true, false, rd, rn, rm, sf); }
    fn adds(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.addsub_shift(false, true, rd, rn, rm, sf); }
    fn subs(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.addsub_shift(true, true, rd, rn, rm, sf); }
    fn cmp(&mut self, rn: u8, rm: u8, sf: bool) { self.subs(31, rn, rm, sf); }
    // add/sub immediate
    fn addsub_imm(&mut self, sub: bool, s: bool, rd: u8, rn: u8, imm12: u32, sf: bool) {
        let base: u32 = 0x1100_0000 | ((sub as u32) << 30) | ((s as u32) << 29);
        self.w(base | Self::sfbit(sf) | (imm12 << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn add_imm(&mut self, rd: u8, rn: u8, imm: u32, sf: bool) { self.addsub_imm(false, false, rd, rn, imm, sf); }
    fn sub_imm(&mut self, rd: u8, rn: u8, imm: u32, sf: bool) { self.addsub_imm(true, false, rd, rn, imm, sf); }
    fn cmp_imm(&mut self, rn: u8, imm: u32, sf: bool) { self.addsub_imm(true, true, 31, rn, imm, sf); }
    // loads/stores unsigned offset. size: 0=byte,1=half,2=word,3=dword
    fn ldr(&mut self, rt: u8, rn: u8, off: u32, size: u32) {
        let imm12 = off >> size;
        self.w(0x3940_0000 | (size << 30) | (imm12 << 10) | (rn as u32) << 5 | rt as u32);
    }
    fn str(&mut self, rt: u8, rn: u8, off: u32, size: u32) {
        let imm12 = off >> size;
        self.w(0x3900_0000 | (size << 30) | (imm12 << 10) | (rn as u32) << 5 | rt as u32);
    }
    // shifts by immediate (UBFM/SBFM aliases)
    fn lsl_imm(&mut self, rd: u8, rn: u8, s: u32, sf: bool) {
        let bits = if sf { 64 } else { 32 };
        let immr = (bits - s) & (bits - 1); let imms = bits - 1 - s;
        self.w(0x5300_0000 | Self::sfbit(sf) | ((sf as u32) << 22) | (immr << 16) | (imms << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn lsr_imm(&mut self, rd: u8, rn: u8, s: u32, sf: bool) {
        let imms = if sf { 63 } else { 31 };
        self.w(0x5300_0000 | Self::sfbit(sf) | ((sf as u32) << 22) | (s << 16) | (imms << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn asr_imm(&mut self, rd: u8, rn: u8, s: u32, sf: bool) {
        let imms = if sf { 63 } else { 31 };
        self.w(0x1300_0000 | Self::sfbit(sf) | ((sf as u32) << 22) | (s << 16) | (imms << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn sxt(&mut self, rd: u8, rn: u8, frombits: u32, sf: bool) {
        self.w(0x1300_0000 | Self::sfbit(sf) | ((sf as u32) << 22) | (0 << 16) | ((frombits - 1) << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn mul(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) {
        self.w(0x1B00_0000 | Self::sfbit(sf) | (rm as u32) << 16 | (31 << 10) | (rn as u32) << 5 | rd as u32);
    }
    // variable shifts (data-processing, 2 source)
    fn dp2(&mut self, op2: u32, rd: u8, rn: u8, rm: u8, sf: bool) {
        self.w(0x1AC0_2000 | Self::sfbit(sf) | (rm as u32) << 16 | (op2 << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn lslv(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.dp2(0, rd, rn, rm, sf); }
    fn lsrv(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.dp2(1, rd, rn, rm, sf); }
    fn asrv(&mut self, rd: u8, rn: u8, rm: u8, sf: bool) { self.dp2(2, rd, rn, rm, sf); }
    fn smulh(&mut self, rd: u8, rn: u8, rm: u8) {
        self.w(0x9B40_0000 | (rm as u32) << 16 | (31 << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn smull(&mut self, rd: u8, rn: u8, rm: u8) {
        self.w(0x9B20_0000 | (rm as u32) << 16 | (31 << 10) | (rn as u32) << 5 | rd as u32);
    }
    fn bic_imm(&mut self, rd: u8, rn: u8, imm: u64) { self.mov_imm(T2, imm, true); self.bic(rd, rn, T2, true); }
    fn csel(&mut self, rd: u8, rn: u8, rm: u8, cond: u32, sf: bool) {
        self.w(0x1A80_0000 | Self::sfbit(sf) | (rm as u32) << 16 | (cond << 12) | (rn as u32) << 5 | rd as u32);
    }
    fn cset(&mut self, rd: u8, cond: u32, sf: bool) {
        // CSINC rd, zr, zr, invert(cond)
        self.w(0x1A80_0400 | Self::sfbit(sf) | (31 << 16) | ((cond ^ 1) << 12) | (31 << 5) | rd as u32);
    }
    fn blr(&mut self, rn: u8) { self.w(0xD63F_0000 | (rn as u32) << 5); }
    fn ret(&mut self) { self.w(0xD65F_03C0); }
    fn stp_pre(&mut self, r1: u8, r2: u8, rn: u8, imm7: i32) {
        let imm = ((imm7 / 8) as u32) & 0x7F;
        self.w(0xA980_0000 | (imm << 15) | (r2 as u32) << 10 | (rn as u32) << 5 | r1 as u32);
    }
    fn ldp_post(&mut self, r1: u8, r2: u8, rn: u8, imm7: i32) {
        let imm = ((imm7 / 8) as u32) & 0x7F;
        self.w(0xA8C0_0000 | (imm << 15) | (r2 as u32) << 10 | (rn as u32) << 5 | r1 as u32);
    }
    // branches (imm in words); return index for patching
    fn tbz(&mut self, rt: u8, bit: u32, off: i32) -> usize {
        let i = self.here();
        let imm14 = (off as u32) & 0x3FFF;
        self.w(0x3600_0000 | ((bit & 0x20) << 26) | ((bit & 0x1F) << 19) | (imm14 << 5) | rt as u32);
        i
    }
    fn tbnz(&mut self, rt: u8, bit: u32, off: i32) -> usize {
        let i = self.here();
        let imm14 = (off as u32) & 0x3FFF;
        self.w(0x3700_0000 | ((bit & 0x20) << 26) | ((bit & 0x1F) << 19) | (imm14 << 5) | rt as u32);
        i
    }
    fn cbz(&mut self, rt: u8, off: i32, sf: bool) -> usize {
        let i = self.here();
        let imm19 = (off as u32) & 0x7FFFF;
        self.w(0x3400_0000 | Self::sfbit(sf) | (imm19 << 5) | rt as u32);
        i
    }
    fn cbnz(&mut self, rt: u8, off: i32, sf: bool) -> usize {
        let i = self.here();
        let imm19 = (off as u32) & 0x7FFFF;
        self.w(0x3500_0000 | Self::sfbit(sf) | (imm19 << 5) | rt as u32);
        i
    }
    fn bcond(&mut self, cond: u32, off: i32) -> usize {
        let i = self.here();
        let imm19 = (off as u32) & 0x7FFFF;
        self.w(0x5400_0000 | (imm19 << 5) | cond);
        i
    }
    fn b(&mut self, off: i32) -> usize {
        let i = self.here();
        self.w(0x1400_0000 | ((off as u32) & 0x3FF_FFFF));
        i
    }
    fn patch_branch(&mut self, idx: usize, target: usize) {
        let off = (target as i32) - (idx as i32);
        let w = self.code[idx];
        let nw = if (w & 0x7F00_0000) == 0x3600_0000 || (w & 0x7F00_0000) == 0x3700_0000 {
            (w & !(0x3FFF << 5)) | (((off as u32) & 0x3FFF) << 5)
        } else if (w & 0x7F00_0000) == 0x3400_0000 || (w & 0x7F00_0000) == 0x3500_0000 || (w & 0xFF00_0010) == 0x5400_0000 {
            (w & !(0x7FFFF << 5)) | (((off as u32) & 0x7FFFF) << 5)
        } else {
            (w & !0x3FF_FFFF) | ((off as u32) & 0x3FF_FFFF)
        };
        self.code[idx] = nw;
    }
    fn prologue(&mut self) { self.stp_pre(19, 30, 31, -16); self.mov(19, 0, true); }
    fn epilogue(&mut self) { self.ldp_post(19, 30, 31, 16); self.ret(); }
    fn add_steps(&mut self, n: u64) {
        self.ldr(A, CX, CTX_STEPS as u32, 3);
        self.add_imm(A, A, n as u32, true);
        self.str(A, CX, CTX_STEPS as u32, 3);
    }
    fn exit_to(&mut self, target: u64, n: u64) {
        self.mov_imm(A, target, true);
        self.str(A, CX, CTX_RIP as u32, 3);
        self.add_steps(n);
        self.epilogue();
    }
    fn chain_self(&mut self, body_start: usize, start: u64, n: u64) {
        self.add_steps(n);
        self.ldr(A, CX, CTX_STEPS as u32, 3);
        self.ldr(B, CX, CTX_BUDGET as u32, 3);
        self.cmp(A, B, true);
        let exit_br = self.bcond(HS, 0);       // steps >= budget -> exit
        let loop_br = self.b(0);               // else -> body
        let exit_at = self.here();
        self.patch_branch(exit_br, exit_at);
        self.patch_branch(loop_br, body_start);
        self.mov_imm(A, start, true);
        self.str(A, CX, CTX_RIP as u32, 3);
        self.epilogue();
    }
    // ---- guest register / memory helpers ----
    fn load_greg(&mut self, dst: u8, i: usize, s: u8) {
        self.ldr(dst, CX, (i * 8) as u32, if s >= 8 { 3 } else { 2 });
    }
    fn store_greg(&mut self, i: usize, src: u8) { self.str(src, CX, (i * 8) as u32, 3); }
    fn addr(&mut self, a: &Addr) {
        match a {
            Addr::Mem { base, index, scale, disp, rip } => {
                if let Some(r) = rip {
                    self.mov_imm(A, (*r as i64 + *disp) as u64, true);
                } else {
                    match base { Some(b) => self.load_greg(A, *b, 8), None => self.mov_imm(A, 0, true) }
                    // scratch is T0, never B: callers hold a live source value in B
                    if let Some(i) = index {
                        self.load_greg(T0, *i, 8);
                        if *scale > 0 { self.lsl_imm(T0, T0, *scale as u32, true); }
                        self.add(A, A, T0, true);
                    }
                    if *disp != 0 {
                        self.mov_imm(T0, *disp as u64, true);
                        self.add(A, A, T0, true);
                    }
                }
            }
            Addr::Reg(_) => {}
        }
        if self.m32 { self.mov(A, A, false); } // wrap at 4 GiB (mov wA,wA zexts)
    }
    fn load_helper_off(sz: u8) -> u32 {
        (match sz { 1 => CTX_LOAD8, 2 => CTX_LOAD16, 4 => CTX_LOAD32, _ => CTX_LOAD64 }) as u32
    }
    fn store_helper_off(sz: u8) -> u32 {
        (match sz { 1 => CTX_STORE8, 2 => CTX_STORE16, 4 => CTX_STORE32, _ => CTX_STORE64 }) as u32
    }
    // load [A] into A (size sz); clobbers x0-x2, TMP
    fn load_mem(&mut self, sz: u8) {
        self.mov(1, A, true);
        self.ldr(0, CX, CTX_OPAQUE as u32, 3);
        self.ldr(TMP, CX, Self::load_helper_off(sz), 3);
        self.blr(TMP);
        self.mov(A, 0, true);
        if sz < 4 { self.and_imm(A, A, if sz == 1 { 0xFF } else { 0xFFFF }); }
    }
    // store B to [A] (size sz)
    fn store_mem(&mut self, sz: u8) {
        self.mov(1, A, true);
        self.mov(2, B, true);
        self.ldr(0, CX, CTX_OPAQUE as u32, 3);
        self.ldr(TMP, CX, Self::store_helper_off(sz), 3);
        self.blr(TMP);
    }
    // ---- x86 flag materialization (reads A=a, B=b, R=result) ----
    fn flags_zsf_pf(&mut self, sf: bool) {
        let bits = if sf { 64 } else { 32 };
        self.cmp_imm(R, 0, sf);
        self.cset(FL, EQ, true);
        self.lsl_imm(FL, FL, 6, true);            // ZF
        self.lsr_imm(T0, R, bits - 1, sf);
        self.and_imm(T0, T0, 1);
        self.lsl_imm(T0, T0, 7, true);
        self.orr(FL, FL, T0, true);               // SF
        self.and_imm(T0, R, 0xFF);                // PF: fold low byte to even parity
        self.lsr_imm(T1, T0, 4, true); self.eor(T0, T0, T1, true);
        self.lsr_imm(T1, T0, 2, true); self.eor(T0, T0, T1, true);
        self.lsr_imm(T1, T0, 1, true); self.eor(T0, T0, T1, true);
        self.and_imm(T0, T0, 1);                  // T2 = 1 (mask scratch)
        self.eor(T0, T0, T2, true);               // invert -> even parity
        self.lsl_imm(T0, T0, 2, true);
        self.orr(FL, FL, T0, true);
    }
    fn flags_cf_of(&mut self, add: bool, sf: bool, keep_cf: bool) {
        let bits = if sf { 64 } else { 32 };
        if !keep_cf {
            if add { self.cmp(R, A, sf); } else { self.cmp(A, B, sf); }
            self.cset(T0, LO, true);
            self.orr(FL, FL, T0, true);           // CF bit0
        }
        self.eor(T0, A, B, true);
        if add { self.mvn(T0, T0, true); }
        self.eor(T1, A, R, true);
        self.and(T0, T0, T1, true);
        self.lsr_imm(T0, T0, bits - 1, sf);
        self.and_imm(T0, T0, 1);
        self.lsl_imm(T0, T0, 11, true);
        self.orr(FL, FL, T0, true);               // OF bit11
    }
    fn flags_merge(&mut self, clear_mask: u64) {
        self.ldr(T0, CX, CTX_FLAGS as u32, 3);
        self.mov_imm(T1, clear_mask, true);
        self.bic(T0, T0, T1, true);
        self.orr(T0, T0, FL, true);
        self.str(T0, CX, CTX_FLAGS as u32, 3);
    }
    // kind: 0=add,1=sub,2=logic ; keep_cf for INC/DEC
    fn emit_flags(&mut self, kind: u8, sf: bool, keep_cf: bool) {
        self.flags_zsf_pf(sf);
        if kind == 0 { self.flags_cf_of(true, sf, keep_cf); }
        else if kind == 1 { self.flags_cf_of(false, sf, keep_cf); }
        self.flags_merge(if keep_cf { 0x8C4 } else { 0x8C5 });
    }
    // condition boolean (0/1) into dst, reading FL
    fn cond_bool(&mut self, cc: u8, dst: u8) {
        let single = |e: &mut A64, bit: u32, inv: bool| {
            e.lsr_imm(dst, FL, bit, true);
            e.and_imm(dst, dst, 1);
            if inv { e.mov_imm(T1, 1, true); e.eor(dst, dst, T1, true); }
        };
        match cc {
            0 => single(self, 11, false), 1 => single(self, 11, true),
            2 => single(self, 0, false), 3 => single(self, 0, true),
            4 => single(self, 6, false), 5 => single(self, 6, true),
            8 => single(self, 7, false), 9 => single(self, 7, true),
            10 => single(self, 2, false), 11 => single(self, 2, true),
            6 | 7 => { // CF|ZF
                self.and_imm(dst, FL, 0x41);
                self.cmp_imm(dst, 0, true);
                self.cset(dst, if cc == 6 { NE } else { EQ }, true);
            }
            12 | 13 => { // SF!=OF
                self.eor_lsr(dst, FL, FL, 4, true);
                self.lsr_imm(dst, dst, 7, true);
                self.and_imm(dst, dst, 1);
                if cc == 13 { self.mov_imm(T1, 1, true); self.eor(dst, dst, T1, true); }
            }
            14 | 15 => { // ZF | SF!=OF
                self.eor_lsr(dst, FL, FL, 4, true);
                self.lsr_imm(dst, dst, 7, true); self.and_imm(dst, dst, 1);
                self.lsr_imm(T1, FL, 6, true); self.and_imm(T1, T1, 1);
                self.orr(dst, dst, T1, true);
                if cc == 15 { self.mov_imm(T1, 1, true); self.eor(dst, dst, T1, true); }
            }
            _ => { self.mov_imm(dst, 0, true); }
        }
    }
}

fn tgt(m32: bool, t: u64) -> u64 { if m32 { t & 0xFFFF_FFFF } else { t } }
fn load_off(sz: u8) -> u32 { A64::load_helper_off(sz) }
fn store_off(sz: u8) -> u32 { A64::store_helper_off(sz) }

const MAX_BLOCK: u64 = 64;

/// Translate one guest basic block to AArch64. Returns (code bytes, n_insns,
/// byte_len) or None if the first instruction is unsupported.
pub fn translate_a64(cpu: &Cpu, start: u64) -> Option<(Vec<u8>, u64, u64)> {
    let m32 = cpu.mode == 32;
    let mut d = Dec { cpu, rip: start, m32 };
    let mut e = A64::new(m32);
    e.prologue();
    let body_start = e.here();
    let mut n: u64 = 0;
    macro_rules! branch_to {
        ($target:expr, $n:expr) => {
            if $target == start { e.chain_self(body_start, start, $n); }
            else { e.exit_to($target, $n); }
        };
    }
    macro_rules! bail {
        ($at:expr, $cnt:expr) => {
            if $cnt == 0 { return None; } e.exit_to($at, $cnt); break;
        };
    }
    loop {
        if n >= MAX_BLOCK { e.exit_to(d.rip, n); break; }
        let insn_start = d.rip;
        let mut rex = 0u8;
        let mut op16 = false;
        let mut rep = 0u8;
        let mut seg = false;
        loop {
            let b = cpu.mem.load8(d.rip);
            if !m32 && (0x40..=0x4f).contains(&b) { rex = b; d.rip += 1; }
            else if b == 0x66 { op16 = true; d.rip += 1; }
            else if b == 0xF2 || b == 0xF3 { rep = b; d.rip += 1; }
            else if matches!(b, 0x64 | 0x65) { seg = true; d.rip += 1; }
            else if matches!(b, 0x67 | 0x2e | 0x3e | 0x26 | 0x36) { d.rip += 1; }
            else { break; }
        }
        if seg { bail!(insn_start, n); }
        let w = rex & 8 != 0;
        let sz: u8 = if w { 8 } else { 4 };
        let sf = sz == 8;
        if op16 { bail!(insn_start, n); } // 16-bit operands: interpret
        let _ = rep;
        let op = d.u8();
        n += 1;
        match op {
            0x89 | 0x8b => { // MOV rm,r / r,rm (32/64)
                let (reg, rm) = d.modrm(rex);
                if op == 0x89 {
                    match rm {
                        Addr::Reg(i) => { e.load_greg(A, reg, sz); e.store_greg(i, A); }
                        Addr::Mem { .. } => { e.load_greg(B, reg, sz); e.addr(&rm); e.store_mem(sz); }
                    }
                } else {
                    match rm {
                        Addr::Reg(i) => { e.load_greg(A, i, sz); e.store_greg(reg, A); }
                        Addr::Mem { .. } => { e.addr(&rm); e.load_mem(sz); e.store_greg(reg, A); }
                    }
                }
            }
            0x88 | 0x8a => { bail!(insn_start, n - 1); } // 8-bit MOV: interpret
            0xb8..=0xbf => { // MOV r, imm
                let mut idx = (op - 0xb8) as usize;
                if rex & 1 != 0 { idx += 8; }
                let imm = if w { d.u64() } else { d.u32() as u64 };
                e.mov_imm(A, imm, sf); e.store_greg(idx, A);
            }
            0xb0..=0xb7 => { bail!(insn_start, n - 1); }
            0x01 | 0x03 | 0x09 | 0x0b | 0x21 | 0x23 | 0x29 | 0x2b | 0x31 | 0x33 | 0x39 | 0x3b => {
                // ALU rm,r (to_reg=false) / r,rm (to_reg=true)
                let which = ((op >> 3) & 7) as u8; // 0=add,1=or,4=and,5=sub,6=xor,7=cmp
                let to_reg = op & 2 != 0;
                let (reg, rm) = d.modrm(rex);
                alu_rm_reg(&mut e, which, reg, &rm, sz, to_reg);
            }
            0x81 | 0x83 => { // ALU rm, imm
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                let imm = if op == 0x83 { d.i8() as i64 as u64 } else { d.i32() as i64 as u64 };
                alu_rm_imm(&mut e, which, &rm, sz, imm);
            }
            0x80 => { bail!(insn_start, n - 1); }
            0x85 => { // TEST rm, r
                let (reg, rm) = d.modrm(rex);
                test_op(&mut e, reg, &rm, sz, false, 0);
            }
            0xa9 => { // TEST rax, imm
                let imm = if w { d.u64() } else { d.u32() as u64 };
                e.load_greg(A, 0, sz); e.mov_imm(B, imm, sf);
                e.and(R, A, B, sf); e.emit_flags(2, sf, false);
            }
            0xa8 => { bail!(insn_start, n - 1); }
            0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d => { // ALU rax, imm
                let which = ((op >> 3) & 7) as u8;
                let imm = if w { d.u64() } else { d.u32() as u64 };
                e.load_greg(A, 0, sz); e.mov_imm(B, imm, sf);
                let kind = alu_compute(&mut e, which, sf, false);
                if which != 7 { e.store_greg(0, R); }
                if kind != 9 { e.emit_flags(kind, sf, false); }
            }
            0x04 | 0x0c | 0x24 | 0x2c | 0x34 | 0x3c => { bail!(insn_start, n - 1); }
            0xc1 | 0xd1 | 0xd3 => { // SHL/SHR/SAR (32/64-bit): imm8 / by 1 / by CL
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which != 4 && which != 5 && which != 7 { bail!(insn_start, n - 1); }
                let cnt = if op == 0xc1 { Some(d.u8()) } else if op == 0xd1 { Some(1) } else { None };
                shift_op(&mut e, which, &rm, sz, cnt);
            }
            0xc0 | 0xd0 | 0xd2 => { bail!(insn_start, n - 1); } // 8-bit shifts: interpret
            0x69 | 0x6b => { // IMUL r, rm, imm
                let (reg, rm) = d.modrm(rex);
                let imm = if op == 0x6b { d.i8() as i64 as u64 } else { d.i32() as i64 as u64 };
                match rm { Addr::Reg(i) => { e.load_greg(A, i, sz); }
                           Addr::Mem { .. } => { e.addr(&rm); e.load_mem(sz); } }
                e.mov_imm(B, imm, sf);
                imul_flags(&mut e, sf);
                e.store_greg(reg, R);
            }
            0xff => { // INC/DEC rm (group /0,/1)
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which != 0 && which != 1 { bail!(insn_start, n - 1); }
                match rm {
                    Addr::Reg(i) => {
                        e.load_greg(A, i, sz); e.mov_imm(B, 1, sf);
                        let kind = if which == 0 { e.add(R, A, B, sf); 0 } else { e.sub(R, A, B, sf); 1 };
                        e.store_greg(i, R); e.emit_flags(kind, sf, true);
                    }
                    Addr::Mem { .. } => { bail!(insn_start, n - 1); }
                }
            }
            0x40..=0x47 => { // INC r (x86 m32 only; x64 these are REX)
                if !m32 { bail!(insn_start, n - 1); }
                let i = (op - 0x40) as usize;
                e.load_greg(A, i, sz); e.mov_imm(B, 1, sf); e.add(R, A, B, sf);
                e.store_greg(i, R); e.emit_flags(0, sf, true);
            }
            0x48..=0x4f => {
                if !m32 { bail!(insn_start, n - 1); }
                let i = (op - 0x48) as usize;
                e.load_greg(A, i, sz); e.mov_imm(B, 1, sf); e.sub(R, A, B, sf);
                e.store_greg(i, R); e.emit_flags(1, sf, true);
            }
            0xf7 => { // group: TEST/NOT/NEG (others interpret)
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                match which {
                    0 | 1 => { let imm = if w { d.u64() } else { d.u32() as u64 }; test_op(&mut e, 0, &rm, sz, true, imm); }
                    2 => { // NOT
                        match rm { Addr::Reg(i) => { e.load_greg(A, i, sz); e.mvn(R, A, sf); e.store_greg(i, R); }
                                   Addr::Mem { .. } => { bail!(insn_start, n - 1); } }
                    }
                    3 => { // NEG = 0 - a
                        match rm { Addr::Reg(i) => { e.load_greg(B, i, sz); e.mov_imm(A, 0, sf); e.sub(R, A, B, sf);
                                                     e.store_greg(i, R); e.emit_flags(1, sf, false); }
                                   Addr::Mem { .. } => { bail!(insn_start, n - 1); } }
                    }
                    _ => { bail!(insn_start, n - 1); }
                }
            }
            0xf6 => { bail!(insn_start, n - 1); }
            0x8d => { // LEA
                let (reg, rm) = d.modrm(rex);
                if let Addr::Mem { .. } = rm { e.addr(&rm); e.store_greg(reg, A); }
                else { bail!(insn_start, n - 1); }
            }
            0x50..=0x57 => { let i = (op - 0x50) as usize + if rex & 1 != 0 { 8 } else { 0 }; push_reg(&mut e, i, m32); }
            0x58..=0x5f => { let i = (op - 0x58) as usize + if rex & 1 != 0 { 8 } else { 0 }; pop_reg(&mut e, i, m32); }
            0x68 => { let v = d.i32() as i64 as u64; push_imm(&mut e, v, m32); }
            0x6a => { let v = d.i8() as i64 as u64; push_imm(&mut e, v, m32); }
            0x90 => { /* NOP */ }
            0xc3 => { // RET
                e.load_greg(A, RSP, 8); e.load_mem(if m32 { 4 } else { 8 });
                e.str(A, CX, CTX_RIP as u32, 3);
                e.load_greg(A, RSP, 8); e.add_imm(A, A, if m32 { 4 } else { 8 }, true);
                if m32 { e.mov(A, A, false); }
                e.store_greg(RSP, A);
                e.add_steps(n); e.epilogue(); break;
            }
            0xe8 => { // CALL rel
                let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                push_imm(&mut e, d.rip, m32);
                e.exit_to(t, n); break;
            }
            0xe9 => { let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64)); branch_to!(t, n); break; }
            0xeb => { let rel = d.i8(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64)); branch_to!(t, n); break; }
            0x70..=0x7f => { // Jcc rel8
                let rel = d.i8(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                emit_jcc(&mut e, op - 0x70, d.rip, t, start, body_start, n); break;
            }
            0x0f => {
                let op2 = d.u8();
                match op2 {
                    0x80..=0x8f => { let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                                     emit_jcc(&mut e, op2 - 0x80, d.rip, t, start, body_start, n); break; }
                    0x90..=0x9f => { // SETcc
                        let (_r, rm) = d.modrm(rex);
                        e.ldr(FL, CX, CTX_FLAGS as u32, 3);
                        e.cond_bool(op2 - 0x90, A);
                        match rm { Addr::Reg(i) => { e.str(A, CX, (i * 8) as u32, 0); }
                                   Addr::Mem { .. } => { e.mov(B, A, true); e.addr(&rm); e.store_mem(1); } }
                    }
                    0x40..=0x4f => { // CMOVcc (reg src)
                        let (reg, rm) = d.modrm(rex);
                        if let Addr::Reg(i) = rm {
                            e.ldr(FL, CX, CTX_FLAGS as u32, 3);
                            e.cond_bool(op2 - 0x40, T0);
                            let skip = e.cbz(T0, 0, true);
                            e.load_greg(A, i, sz); e.store_greg(reg, A);
                            let at = e.here(); e.patch_branch(skip, at);
                        } else { bail!(insn_start, n - 1); }
                    }
                    0xb6 | 0xb7 | 0xbe | 0xbf => { // MOVZX/MOVSX
                        let src_sz: u8 = if matches!(op2, 0xb6 | 0xbe) { 1 } else { 2 };
                        let sign = matches!(op2, 0xbe | 0xbf);
                        let (reg, rm) = d.modrm(rex);
                        match rm { Addr::Reg(i) => { e.load_greg(A, i, 8); }
                                   Addr::Mem { .. } => { e.addr(&rm); e.load_mem(src_sz); } }
                        if sign { e.sxt(A, A, src_sz as u32 * 8, sf); }
                        else { e.and_imm(A, A, if src_sz == 1 { 0xFF } else { 0xFFFF }); }
                        if !sf { e.mov(A, A, false); }
                        e.store_greg(reg, A);
                    }
                    0xaf => { // IMUL r, rm
                        let (reg, rm) = d.modrm(rex);
                        match rm { Addr::Reg(i) => { e.load_greg(B, i, sz); }
                                   Addr::Mem { .. } => { e.addr(&rm); e.load_mem(sz); e.mov(B, A, true); } }
                        e.load_greg(A, reg, sz);
                        imul_flags(&mut e, sf);
                        e.store_greg(reg, R);
                    }
                    0x1f => { let (_r, _rm) = d.modrm(rex); /* multi-byte NOP */ }
                    _ => { bail!(insn_start, n - 1); }
                }
            }
            _ => { bail!(insn_start, n - 1); }
        }
    }
    let mut bytes = Vec::with_capacity(e.code.len() * 4);
    for word in &e.code { bytes.extend_from_slice(&word.to_le_bytes()); }
    Some((bytes, n, d.rip - start))
}

// ADC (which=2) / SBB (which=3). A,B are the masked operands. Computes R and
// publishes all flags. x86 CF is the carry of the *whole* a+b+cin (a+b can carry
// and the +cin can carry too), so a single `cmp R,A` is not enough.
fn adc_sbb(e: &mut A64, which: u8, sf: bool) {
    e.ldr(FL, CX, CTX_FLAGS as u32, 3);
    e.and_imm(FL, FL, 1);                       // FL = carry-in
    if which == 2 {
        if sf {
            e.adds(R, A, B, true); e.cset(T0, HS, true);
            e.adds(R, R, FL, true); e.cset(T1, HS, true);
            e.orr(T0, T0, T1, true);
        } else {
            e.add(R, A, B, true); e.add(R, R, FL, true);
            e.lsr_imm(T0, R, 32, true); e.and_imm(T0, T0, 1);
            e.mov(R, R, false);
        }
    } else {
        // x86 SBB is a - (b + cin); fold cin into B first, tracking its carry.
        if sf {
            e.adds(B, B, FL, true); e.cset(T0, HS, true);
            e.sub(R, A, B, true);
            e.cmp(A, B, true); e.cset(T1, LO, true);
            e.orr(T0, T0, T1, true);
        } else {
            e.add(B, B, FL, true);
            e.lsr_imm(T0, B, 32, true); e.and_imm(T0, T0, 1);
            e.mov(B, B, false);
            e.sub(R, A, B, true); e.mov(R, R, false);
            e.cmp(A, B, false); e.cset(T1, LO, true);
            e.orr(T0, T0, T1, true);
        }
    }
    // publish CF before the flag helpers clobber T0
    e.ldr(T1, CX, CTX_FLAGS as u32, 3);
    e.bic_imm(T1, T1, 1);
    e.orr(T1, T1, T0, true);
    e.str(T1, CX, CTX_FLAGS as u32, 3);
    // ZF/SF/PF + OF, keeping the CF just written
    e.emit_flags(if which == 2 { 0 } else { 1 }, sf, true);
}

// IMUL: R = A*B (low half); CF=OF=signed overflow, ZF/SF/PF unchanged.
fn imul_flags(e: &mut A64, sf: bool) {
    if sf {
        e.mul(R, A, B, true);
        e.smulh(T0, A, B);
        e.asr_imm(T1, R, 63, true);
        e.cmp(T0, T1, true); e.cset(T0, NE, true);
    } else {
        e.smull(R, A, B);
        e.sxt(T1, R, 32, true);
        e.cmp(R, T1, true); e.cset(T0, NE, true);
        e.mov(R, R, false);
    }
    e.mov(FL, T0, true);
    e.lsl_imm(T1, T0, 11, true);
    e.orr(FL, FL, T1, true);
    e.flags_merge(0x801);                        // CF | OF only
}

// SHL(4)/SHR(5)/SAR(7). cnt=Some(imm) or None for CL. Matches the interpreter:
// count masked to 0x3f/0x1f, count 0 is a no-op, OF cleared, CF = last bit out.
fn shift_op(e: &mut A64, which: u8, rm: &Addr, s: u8, cnt: Option<u8>) {
    let sf = s == 8;
    let bits: u32 = if sf { 64 } else { 32 };
    let cmask: u64 = if sf { 0x3f } else { 0x1f };
    let variable = cnt.is_none();
    let c: u32 = if variable { 0 } else { ((cnt.unwrap() as u64) & cmask) as u32 };
    if !variable && c == 0 { return; }
    match rm {
        Addr::Reg(i) => { let i = *i; e.load_greg(A, i, s); }
        Addr::Mem { .. } => { e.addr(rm); e.load_mem(s); }
    }
    let mut skip = 0usize;
    if variable {
        e.load_greg(B, RCX, 8); e.and_imm(B, B, 0xFF); e.and_imm(B, B, cmask);
        skip = e.cbz(B, 0, true);
    }
    if which == 7 { e.sxt(A, A, bits, true); }   // SAR needs a signed operand
    if variable {
        match which { 4 => e.lslv(R, A, B, true), 5 => e.lsrv(R, A, B, true), _ => e.asrv(R, A, B, true) }
    } else {
        match which { 4 => e.lsl_imm(R, A, c, true), 5 => e.lsr_imm(R, A, c, true), _ => e.asr_imm(R, A, c, true) }
    }
    if !sf { e.mov(R, R, false); }
    e.emit_flags(2, sf, false);                  // ZF/SF/PF, CF=OF=0
    if variable {
        if which == 4 { e.mov_imm(T1, bits as u64, true); e.sub(T1, T1, B, true); }
        else { e.sub_imm(T1, B, 1, true); }
        e.lsrv(T0, A, T1, true);
    } else {
        let sh = if which == 4 { bits - c } else { c - 1 };
        e.lsr_imm(T0, A, sh, true);
    }
    e.and_imm(T0, T0, 1);
    e.ldr(T1, CX, CTX_FLAGS as u32, 3); e.orr(T1, T1, T0, true); e.str(T1, CX, CTX_FLAGS as u32, 3);
    // write back last: store_mem's helper clobbers caller-saved regs on real ARM64
    match rm {
        Addr::Reg(i) => { let i = *i; e.store_greg(i, R); }
        Addr::Mem { .. } => { e.mov(B, R, true); e.addr(rm); e.store_mem(s); }
    }
    if variable { let at = e.here(); e.patch_branch(skip, at); }
}

// ALU compute R = A op B; returns flag kind (0=add,1=sub,2=logic,9=already emitted)
fn alu_compute(e: &mut A64, which: u8, sf: bool, _carry: bool) -> u8 {
    match which {
        0 => { e.add(R, A, B, sf); 0 }
        1 => { e.orr(R, A, B, sf); 2 }
        2 | 3 => { adc_sbb(e, which, sf); 9 }
        4 => { e.and(R, A, B, sf); 2 }
        5 => { e.sub(R, A, B, sf); 1 }
        6 => { e.eor(R, A, B, sf); 2 }
        _ => { e.sub(R, A, B, sf); 1 } // 7 = CMP
    }
}

fn alu_rm_reg(e: &mut A64, which: u8, reg: usize, rm: &Addr, s: u8, to_reg: bool) {
    let sf = s == 8;
    match rm {
        Addr::Reg(i) => {
            let (dst, src) = if to_reg { (reg, *i) } else { (*i, reg) };
            e.load_greg(A, dst, s); e.load_greg(B, src, s);
            let kind = alu_compute(e, which, sf, false);
            if which != 7 { e.store_greg(dst, R); }
            if kind != 9 { e.emit_flags(kind, sf, false); }
        }
        Addr::Mem { .. } => {
            if to_reg {
                e.addr(rm); e.load_mem(s); e.mov(B, A, true);
                e.load_greg(A, reg, s);
                let kind = alu_compute(e, which, sf, false);
                if which != 7 { e.store_greg(reg, R); }
                if kind != 9 { e.emit_flags(kind, sf, false); }
            } else {
                e.load_greg(B, reg, s); e.addr(rm); e.load_mem(s);
                // A = mem value (dst), B = reg (src)
                let kind = alu_compute(e, which, sf, false);
                // Flags first: store_mem calls a helper, which on real ARM64 clobbers
                // the caller-saved x9-x15 holding A/B/R.
                if kind != 9 { e.emit_flags(kind, sf, false); }
                if which != 7 { e.mov(B, R, true); e.addr(rm); e.store_mem(s); }
            }
        }
    }
}

fn alu_rm_imm(e: &mut A64, which: u8, rm: &Addr, s: u8, imm: u64) {
    let sf = s == 8;
    match rm {
        Addr::Reg(i) => {
            let i = *i;
            e.load_greg(A, i, s); e.mov_imm(B, imm, sf);
            let kind = alu_compute(e, which, sf, false);
            if which != 7 { e.store_greg(i, R); }
            if kind != 9 { e.emit_flags(kind, sf, false); }
        }
        Addr::Mem { .. } => {
            e.addr(rm); e.load_mem(s); e.mov_imm(B, imm, sf);
            let kind = alu_compute(e, which, sf, false);
            if kind != 9 { e.emit_flags(kind, sf, false); }
            if which != 7 { e.mov(B, R, true); e.addr(rm); e.store_mem(s); }
        }
    }
}

fn test_op(e: &mut A64, reg: usize, rm: &Addr, s: u8, imm_form: bool, imm: u64) {
    let sf = s == 8;
    match rm {
        Addr::Reg(i) => {
            let i = *i;
            e.load_greg(A, i, s);
            if imm_form { e.mov_imm(B, imm, sf); } else { e.load_greg(B, reg, s); }
            e.and(R, A, B, sf); e.emit_flags(2, sf, false);
        }
        Addr::Mem { .. } => {
            e.addr(rm); e.load_mem(s);
            if imm_form { e.mov_imm(B, imm, sf); } else { e.load_greg(B, reg, s); }
            e.and(R, A, B, sf); e.emit_flags(2, sf, false);
        }
    }
}

fn push_reg(e: &mut A64, i: usize, m32: bool) {
    let step = if m32 { 4 } else { 8 };
    e.load_greg(B, i, 8);
    e.load_greg(A, RSP, 8); e.sub_imm(A, A, step, true);
    if m32 { e.mov(A, A, false); }
    e.store_greg(RSP, A); e.store_mem(if m32 { 4 } else { 8 });
}
fn push_imm(e: &mut A64, v: u64, m32: bool) {
    let step = if m32 { 4 } else { 8 };
    e.mov_imm(B, v, true);
    e.load_greg(A, RSP, 8); e.sub_imm(A, A, step, true);
    if m32 { e.mov(A, A, false); }
    e.store_greg(RSP, A); e.store_mem(if m32 { 4 } else { 8 });
}
fn pop_reg(e: &mut A64, i: usize, m32: bool) {
    let step = if m32 { 4 } else { 8 };
    e.load_greg(A, RSP, 8); e.load_mem(if m32 { 4 } else { 8 });
    e.store_greg(i, A);
    e.load_greg(A, RSP, 8); e.add_imm(A, A, step, true);
    if m32 { e.mov(A, A, false); }
    e.store_greg(RSP, A);
}

fn emit_jcc(e: &mut A64, cc: u8, fallthrough: u64, target: u64, start: u64, body_start: usize, n: u64) {
    e.ldr(FL, CX, CTX_FLAGS as u32, 3);
    e.cond_bool(cc, T0);
    let taken_br = e.cbnz(T0, 0, true);
    e.exit_to(fallthrough, n);
    let taken_at = e.here();
    e.patch_branch(taken_br, taken_at);
    if target == start { e.chain_self(body_start, start, n); } else { e.exit_to(target, n); }
}

/// Native AArch64 dispatcher: translate hot guest blocks into real ARM64 machine
/// code, place them in RWX memory, flush the instruction cache, and call them
/// directly. This is the path that gives ARM64 Linux hosts dynarec acceleration
/// instead of the interpreter. Compiled only on AArch64 hosts; every other host
/// uses the portable `run_a64_emu` reference dispatcher.
#[cfg(target_arch = "aarch64")]
pub fn run_a64_native(cpu: &mut Cpu) -> Result<u64> {
    let mut pool = crate::jit::ExecPool::new(16 << 20);
    let mut cache: std::collections::HashMap<u64, (unsafe extern "C" fn(*mut JitCtx), u64)> =
        std::collections::HashMap::new();
    while !cpu.halted && cpu.steps < cpu.max_steps {
        if cpu.jit_dispatch_thunk() { cpu.steps += 1; continue; }
        cpu.sched_tick();
        let rip = cpu.rip;
        let entry = if let Some(c) = cache.get(&rip) { *c } else {
            match translate_a64(cpu, rip) {
                Some((code, n, _len)) => {
                    let ptr = match pool.alloc(&code) {
                        Some(p) => p,
                        None => { pool.reset(); match pool.alloc(&code) { Some(p) => p, None => {
                            cpu.step_guarded()?; cpu.steps += 1; continue; } } }
                    };
                    let f: unsafe extern "C" fn(*mut JitCtx) = unsafe { std::mem::transmute(ptr) };
                    cache.insert(rip, (f, n));
                    (f, n)
                }
                None => { cpu.step_guarded()?; cpu.steps += 1; continue; }
            }
        };
        let mut ctx = JitCtx::new(&mut cpu.mem);
        ctx.r = cpu.r; ctx.flags = cpu.flags; ctx.rip = rip;
        ctx.budget = cpu.max_steps.saturating_sub(cpu.steps);
        unsafe { entry.0(&mut ctx as *mut JitCtx); }
        cpu.r = ctx.r; cpu.flags = ctx.flags; cpu.rip = ctx.rip;
        cpu.steps += if ctx.steps == 0 { entry.1 } else { ctx.steps };
    }
    if cpu.steps >= cpu.max_steps && !cpu.halted {
        return Err(crate::error::Error::Fault("step limit exceeded".into()));
    }
    Ok(cpu.steps)
}

/// Run the guest with the AArch64 backend, using native execution on ARM64 hosts
/// and the portable emulator elsewhere.
pub fn run_a64(cpu: &mut Cpu) -> Result<u64> {
    #[cfg(target_arch = "aarch64")]
    { return run_a64_native(cpu); }
    #[cfg(not(target_arch = "aarch64"))]
    { return run_a64_emu(cpu); }
}

/// Portable dispatcher that runs guest blocks through the AArch64 emulator.
/// Used for differential testing on non-ARM64 hosts (and as a reference).
pub fn run_a64_emu(cpu: &mut Cpu) -> Result<u64> {
    let mut cache: std::collections::HashMap<u64, (Vec<u8>, u64)> = std::collections::HashMap::new();
    while !cpu.halted && cpu.steps < cpu.max_steps {
        if cpu.jit_dispatch_thunk() { cpu.steps += 1; continue; }
        cpu.sched_tick();
        let rip = cpu.rip;
        let entry = if let Some(c) = cache.get(&rip) { c.clone() } else {
            match translate_a64(cpu, rip) {
                Some((code, n, _len)) => { cache.insert(rip, (code.clone(), n)); (code, n) }
                None => { cpu.step_guarded()?; cpu.steps += 1; continue; }
            }
        };
        let (code, _n) = entry;
        let mut ctx = JitCtx::new(&mut cpu.mem);
        ctx.r = cpu.r; ctx.flags = cpu.flags; ctx.rip = cpu.rip; ctx.xmm = cpu.xmm;
        ctx.budget = cpu.max_steps.saturating_sub(cpu.steps);
        crate::a64emu::execute(&code, &mut ctx);
        cpu.r = ctx.r; cpu.flags = ctx.flags; cpu.rip = ctx.rip; cpu.xmm = ctx.xmm;
        cpu.steps += ctx.steps;
    }
    if cpu.steps >= cpu.max_steps && !cpu.halted {
        return Err(crate::error::Error::Fault("step limit exceeded".into()));
    }
    Ok(cpu.steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RAX, RBX, RCX, RDX};
    use crate::memory::GuestMemory;

    fn prep(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mem.write(0x1000, code);
        c.rip = 0x1000;
        c.r[RSP] = 0x80000;
        c
    }
    // Differential: interpreter vs AArch64-emulated JIT.
    fn equiv(code: &[u8]) {
        let mut a = prep(code);
        let mut b = prep(code);
        a.run().unwrap();
        run_a64_emu(&mut b).unwrap();
        assert_eq!(a.r, b.r, "regs\n interp={:?}\n a64   ={:?}", a.r, b.r);
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "flags interp={:#x} a64={:#x}", a.flags & 0xCD5, b.flags & 0xCD5);
        assert_eq!(a.exit_code, b.exit_code);
    }

    #[test]
    fn a64_mov_add_sub() {
        // mov eax,7 ; mov ebx,3 ; add eax,ebx ; sub eax,1 ; hlt
        equiv(&[0xB8,7,0,0,0, 0xBB,3,0,0,0, 0x01,0xD8, 0x83,0xE8,1, 0xF4]);
    }
    #[test]
    fn a64_logic_cmp_flags() {
        // mov eax,0F0h ; and eax,0FFh ; or eax,1 ; xor eax,3 ; cmp eax,2 ; hlt
        equiv(&[0xB8,0xF0,0,0,0, 0x25,0xFF,0,0,0, 0x83,0xC8,1, 0x83,0xF0,3, 0x83,0xF8,2, 0xF4]);
    }
    #[test]
    fn a64_inc_dec_neg_not() {
        // mov eax,5 ; inc eax ; dec eax ; neg eax ; not eax ; hlt
        equiv(&[0xB8,5,0,0,0, 0xFF,0xC0, 0xFF,0xC8, 0xF7,0xD8, 0xF7,0xD0, 0xF4]);
    }
    #[test]
    fn a64_sum_loop() {
        // mov ecx,10 ; xor eax,eax ; L: add eax,ecx ; dec ecx ; jnz L ; hlt
        equiv(&[0xB9,10,0,0,0, 0x31,0xC0, 0x01,0xC8, 0xFF,0xC9, 0x75,0xFA, 0xF4]);
    }
    #[test]
    fn a64_setcc_cmovcc() {
        // mov eax,3 ; cmp eax,5 ; setl bl ; mov ecx,9 ; cmp eax,3 ; cmove ecx,eax ; hlt
        equiv(&[0xB8,3,0,0,0, 0x83,0xF8,5, 0x0F,0x9C,0xC3, 0xB9,9,0,0,0, 0x83,0xF8,3, 0x0F,0x44,0xC8, 0xF4]);
    }
    #[test]
    fn a64_push_pop_call_ret() {
        // mov eax,1 ; push rax ; pop rbx ; call f ; hlt ; f: mov eax,42 ; ret
        let mut c = vec![0xB8,1,0,0,0, 0x50, 0x5B, 0xE8,2,0,0,0, 0xF4];
        c.extend_from_slice(&[0xB8,42,0,0,0, 0xC3]);
        equiv(&c);
    }
    #[test]
    fn a64_memory_ops() {
        // mov rax,0x1234 ; mov [0x2000],rax ; mov rbx,[0x2000] ; add rbx,1 ; hlt
        let mut c = vec![0x48,0xC7,0xC0,0x34,0x12,0,0];
        c.extend_from_slice(&[0x48,0xA3]); c.extend_from_slice(&0x2000u64.to_le_bytes());
        c.extend_from_slice(&[0x48,0x8B,0x1C,0x25]); c.extend_from_slice(&0x2000u32.to_le_bytes());
        c.extend_from_slice(&[0x48,0x83,0xC3,1, 0xF4]);
        let mut a = prep(&c); a.mem.map(0x2000, 0x1000);
        let mut b = prep(&c); b.mem.map(0x2000, 0x1000);
        a.run().unwrap(); run_a64_emu(&mut b).unwrap();
        assert_eq!(a.r, b.r); assert_eq!(a.mem.r64(0x2000), b.mem.r64(0x2000));
    }
    #[test]
    fn a64_movzx_movsx() {
        // mov eax,-1 ; movzx ebx,al ; movsx ecx,al ; hlt
        equiv(&[0xB8,0xFF,0xFF,0xFF,0xFF, 0x0F,0xB6,0xD8, 0x0F,0xBE,0xC8, 0xF4]);
    }
    #[test]
    fn a64_adc_sbb() {
        // mov eax,0FFFFFFFFh ; add eax,1 ; mov ebx,0 ; adc ebx,0 ; hlt
        equiv(&[0xB8,0xFF,0xFF,0xFF,0xFF, 0x83,0xC0,1, 0xBB,0,0,0,0, 0x83,0xD3,0, 0xF4]);
    }
    #[test]
    fn a64_translate_emits_aarch64() {
        let c = prep(&[0xB8,7,0,0,0, 0x83,0xC0,3, 0xF4]);
        let (code, n, _len) = translate_a64(&c, 0x1000).expect("translate");
        assert!(n >= 2);
        assert_eq!(code.len() % 4, 0);
        // first word is STP x19,x30,[sp,#-16]!
        let w0 = u32::from_le_bytes([code[0],code[1],code[2],code[3]]);
        assert_eq!(w0 & 0xFFC0_0000, 0xA980_0000); // STP pre-index, 64-bit
        assert_eq!(w0 & 31, 19);                    // Rt = x19
        assert_eq!((w0 >> 10) & 31, 30);            // Rt2 = x30
        assert_eq!((w0 >> 5) & 31, 31);             // Rn = sp
        let _ = (RAX, RBX, RCX, RDX);
    }
    // ---- stage 15: expanded AArch64 coverage ----

    // Differential with a scratch page mapped (for memory-operand forms).
    fn equiv_mapped(code: &[u8], page: u64) {
        let mut a = prep(code); a.mem.map(page, 0x1000);
        let mut b = prep(code); b.mem.map(page, 0x1000);
        a.run().unwrap();
        run_a64_emu(&mut b).unwrap();
        assert_eq!(a.r, b.r, "regs\n interp={:?}\n a64   ={:?}", a.r, b.r);
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "flags interp={:#x} a64={:#x}", a.flags & 0xCD5, b.flags & 0xCD5);
        assert_eq!(a.exit_code, b.exit_code);
    }

    #[test]
    fn a64_shifts_immediate() {
        // mov eax,80000001h ; shl eax,1 ; mov ebx,0Fh ; shr ebx,2 ;
        // mov ecx,FFFFFFF0h ; sar ecx,3 ; hlt
        equiv(&[0xB8,0x01,0,0,0x80, 0xD1,0xE0,
                0xBB,0x0F,0,0,0,    0xC1,0xEB,0x02,
                0xB9,0xF0,0xFF,0xFF,0xFF, 0xC1,0xF9,0x03, 0xF4]);
    }

    #[test]
    fn a64_shifts_by_cl() {
        // shl eax,cl (cl=4) ; sar edx,cl (cl=31) ; shr eax,cl (cl=0 -> no-op) ;
        // shl eax,cl (cl=41h -> masked to 1) ; hlt
        equiv(&[0xB8,0x78,0x56,0x34,0x12, 0xB9,4,0,0,0, 0xD3,0xE0,
                0xBA,0,0,0,0x80, 0xB9,31,0,0,0, 0xD3,0xFA,
                0xB9,0,0,0,0, 0xD3,0xE8,
                0xB9,0x41,0,0,0, 0xD3,0xE0, 0xF4]);
    }

    #[test]
    fn a64_shifts_64bit() {
        // mov rax,-1 ; shl rax,32 ; mov rbx,8000000000000000h ; sar rbx,63 ; hlt
        let mut c = vec![0x48,0xC7,0xC0,0xFF,0xFF,0xFF,0xFF, 0x48,0xC1,0xE0,0x20];
        c.extend_from_slice(&[0x48,0xBB]); c.extend_from_slice(&0x8000_0000_0000_0000u64.to_le_bytes());
        c.extend_from_slice(&[0x48,0xC1,0xFB,0x3F, 0xF4]);
        equiv(&c);
    }

    #[test]
    fn a64_shifts_memory_operand() {
        // mov ebx,30000h ; mov dword [ebx+16],0FFh ; shl dword [ebx+16],4 ;
        // mov eax,[ebx+16] ; sar dword [ebx+16],2 ; mov edx,[ebx+16] ; hlt
        equiv_mapped(&[0xBB,0,0,0x03,0,
                       0xC7,0x43,0x10,0xFF,0,0,0,
                       0xC1,0x63,0x10,0x04,
                       0x8B,0x43,0x10,
                       0xC1,0x7B,0x10,0x02,
                       0x8B,0x53,0x10, 0xF4], 0x30000);
    }

    #[test]
    fn a64_imul_forms() {
        // imul eax,ebx (overflow) ; imul edx,ecx,1000 ; imul esi,ecx,-3 ; hlt
        equiv(&[0xB8,0,0,0x01,0, 0xBB,0,0,0x01,0, 0x0F,0xAF,0xC3,
                0xB9,0xE8,0x03,0,0, 0x69,0xD1,0xE8,0x03,0,0,
                0x6B,0xF1,0xFD, 0xF4]);
    }

    #[test]
    fn a64_imul_64bit() {
        // mov rax,1000000000 ; mov rbx,1000000000 ; imul rax,rbx (signed overflow) ; hlt
        let mut c = vec![0x48,0xB8]; c.extend_from_slice(&1_000_000_000u64.to_le_bytes());
        c.extend_from_slice(&[0x48,0xBB]); c.extend_from_slice(&1_000_000_000u64.to_le_bytes());
        c.extend_from_slice(&[0x48,0x0F,0xAF,0xC3, 0xF4]);
        equiv(&c);
    }

    #[test]
    fn a64_adc_sbb_double_carry() {
        // The hard case: a+b carries AND +cin carries again, so `cmp R,A` alone
        // would lose CF. cmp eax,6 sets CF=1; adc eax,ebx with ebx=FFFFFFFFh.
        equiv(&[0xB8,5,0,0,0, 0xBB,0xFF,0xFF,0xFF,0xFF, 0x83,0xF8,6, 0x13,0xC3,
                0xB9,0,0,0,0, 0x83,0xD1,0,
                0xBA,0,0,0,0, 0x83,0xEA,1, 0xBE,0,0,0,0, 0x83,0xDE,0, 0xF4]);
    }

    #[test]
    fn a64_adc_sbb_64bit_chain() {
        // 128-bit add via add/adc then 128-bit subtract via sub/sbb
        let mut c = vec![0x48,0xB8]; c.extend_from_slice(&u64::MAX.to_le_bytes());       // rax = -1
        c.extend_from_slice(&[0x48,0xBB]); c.extend_from_slice(&2u64.to_le_bytes());    // rbx = 2
        c.extend_from_slice(&[0x48,0x01,0xD8]);                                        // add rax,rbx -> CF=1
        c.extend_from_slice(&[0x48,0xB9]); c.extend_from_slice(&0u64.to_le_bytes());    // rcx = 0
        c.extend_from_slice(&[0x48,0x83,0xD1,0x00]);                                   // adc rcx,0 -> 1
        c.extend_from_slice(&[0x48,0x83,0xD9,0x00]);                                   // sbb rcx,0 -> 0
        c.extend_from_slice(&[0xF4]);
        equiv(&c);
    }

    #[test]
    fn a64_mem_displacement_keeps_source() {
        // Regression: address computation used to clobber the live source register,
        // so `mov [ebx+16],eax` / `add [ebx+16],imm` wrote the wrong value.
        equiv_mapped(&[0xB8,0x44,0x33,0x22,0x11, 0xBB,0,0,0x03,0,
                       0x89,0x43,0x10,
                       0x8B,0x53,0x10,
                       0x83,0x43,0x10,0x05,
                       0x8B,0x73,0x10, 0xF4], 0x30000);
    }

    #[test]
    fn a64_mem_index_scale_keeps_source() {
        // mov [ebx+ecx*4+8],eax  — index+scale+disp all in one address
        equiv_mapped(&[0xB8,0x78,0x56,0x34,0x12, 0xBB,0,0,0x03,0, 0xB9,2,0,0,0,
                       0x89,0x44,0x8B,0x08,
                       0x8B,0x54,0x8B,0x08,
                       0x01,0x74,0x8B,0x08,
                       0x8B,0x7C,0x8B,0x08, 0xF4], 0x30000);
    }

}
