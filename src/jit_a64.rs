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
const MI: u32 = 4; const VS: u32 = 6;
const CTX_XSCRATCH: u32 = 512;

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
    // ---- size-aware operand access ----
    // Load a register operand of size sz into dst, masked to sz.
    fn load_op_reg(&mut self, dst: u8, i: usize, sz: u8, has_rex: bool) {
        if sz == 1 {
            let (b, sh) = reg8(i, has_rex);
            self.ldr(dst, CX, (b * 8) as u32, 3);
            if sh > 0 { self.lsr_imm(dst, dst, sh, true); }
            self.and_imm(dst, dst, 0xFF);
        } else if sz == 2 {
            self.ldr(dst, CX, (i * 8) as u32, 3);
            self.and_imm(dst, dst, 0xFFFF);
        } else {
            self.load_greg(dst, i, sz);
        }
    }
    // Store src into a register operand of size sz. 8/16-bit writes preserve the
    // rest of the 64-bit register (x86 partial-register semantics).
    fn store_op_reg(&mut self, i: usize, src: u8, sz: u8, has_rex: bool) {
        if sz >= 4 { self.store_greg(i, src); return; }
        let (b, sh) = if sz == 1 { reg8(i, has_rex) } else { (i, 0) };
        let m = mask_of(sz);
        self.ldr(T0, CX, (b * 8) as u32, 3);
        self.bic_imm(T0, T0, m << sh);
        self.and_imm(T1, src, m);
        if sh > 0 { self.lsl_imm(T1, T1, sh, true); }
        self.orr(T0, T0, T1, true);
        self.str(T0, CX, (b * 8) as u32, 3);
    }
    // Load/store an r/m operand (register or memory) of size sz.
    fn load_rm(&mut self, dst: u8, rm: &Addr, sz: u8, has_rex: bool) {
        match rm {
            Addr::Reg(i) => { let i = *i; self.load_op_reg(dst, i, sz, has_rex); }
            Addr::Mem { .. } => { self.addr(rm); self.load_mem(sz); if dst != A { self.mov(dst, A, true); } }
        }
    }
    fn store_rm(&mut self, rm: &Addr, src: u8, sz: u8, has_rex: bool) {
        match rm {
            Addr::Reg(i) => { let i = *i; self.store_op_reg(i, src, sz, has_rex); }
            // calls a helper: only after flags are published (clobbers x9-x15)
            Addr::Mem { .. } => { self.mov(B, src, true); self.addr(rm); self.store_mem(sz); }
        }
    }
    // ---- x86 flag materialization (reads A=a, B=b, R=result) ----
    fn flags_zsf_pf(&mut self, sz: u8) {
        let bits = sz as u32 * 8;
        let sf = sz == 8;                       // ARM compare width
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
    fn flags_cf_of(&mut self, add: bool, sz: u8, keep_cf: bool) {
        let bits = sz as u32 * 8;
        let sf = sz == 8;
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
    fn emit_flags(&mut self, kind: u8, sz: u8, keep_cf: bool) {
        self.flags_zsf_pf(sz);
        if kind == 0 { self.flags_cf_of(true, sz, keep_cf); }
        else if kind == 1 { self.flags_cf_of(false, sz, keep_cf); }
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

// Copy guest state into/out of a JitCtx. Both execution paths use these, so a
// field can never be marshalled by one path and forgotten by the other (the
// native path originally missed the XMM file, which silently zeroed all SSE).
fn ctx_load(cpu: &Cpu, ctx: &mut JitCtx, rip: u64) {
    ctx.r = cpu.r; ctx.flags = cpu.flags; ctx.rip = rip; ctx.xmm = cpu.xmm;
    ctx.budget = cpu.max_steps.saturating_sub(cpu.steps);
}
fn ctx_store(cpu: &mut Cpu, ctx: &JitCtx) {
    cpu.r = ctx.r; cpu.flags = ctx.flags; cpu.rip = ctx.rip; cpu.xmm = ctx.xmm;
}

// ---- stage 16: SIMD / floating-point encoders ----
// v0..v3 are FP scratch (caller-saved, so never live across a helper call).
// The guest XMM file lives in ctx.xmm at byte offset 256.
const FA: u8 = 0; const FB: u8 = 1; const FR: u8 = 2; const FT: u8 = 3;
const CTX_XMM: usize = 256;
fn xmm_off(i: usize) -> u32 { (CTX_XMM + i * 16) as u32 }
// fp kind: 0 = 32-bit (S), 1 = 64-bit (D), 2 = 128-bit (Q)
fn fp_kind(width: u8) -> u8 { match width { 4 => 0, 8 => 1, _ => 2 } }

impl A64 {
    fn ldr_fp(&mut self, vt: u8, base: u8, off: u32, kind: u8) {
        let (b, scale) = match kind { 0 => (0xBD40_0000u32, 4u32), 1 => (0xFD40_0000, 8), _ => (0x3DC0_0000, 16) };
        self.w(b | ((off / scale) << 10) | ((base as u32) << 5) | vt as u32);
    }
    fn str_fp(&mut self, vt: u8, base: u8, off: u32, kind: u8) {
        let (b, scale) = match kind { 0 => (0xBD00_0000u32, 4u32), 1 => (0xFD00_0000, 8), _ => (0x3D80_0000, 16) };
        self.w(b | ((off / scale) << 10) | ((base as u32) << 5) | vt as u32);
    }
    // MOV Vd.16B, Vn.16B (ORR with both sources equal)
    fn vmov(&mut self, vd: u8, vn: u8) { self.w(0x4EA0_1C00 | ((vn as u32) << 16) | ((vn as u32) << 5) | vd as u32); }
    // vector bitwise: 0=AND 1=BIC 2=ORR 3=EOR
    fn vlogic(&mut self, op: u8, vd: u8, vn: u8, vm: u8) {
        let b = match op { 0 => 0x4E20_1C00u32, 1 => 0x4E60_1C00, 2 => 0x4EA0_1C00, _ => 0x6E20_1C00 };
        self.w(b | ((vm as u32) << 16) | ((vn as u32) << 5) | vd as u32);
    }
    // INS Vd.<lane>[0], Vn.<lane>[0]  (insert low lane, keep the rest)
    fn vins_low(&mut self, vd: u8, vn: u8, kind: u8) {
        let imm5: u32 = if kind == 0 { 4 } else { 8 };
        self.w(0x6E00_0400 | (imm5 << 16) | ((vn as u32) << 5) | vd as u32);
    }
    // scalar FP: 0=FMUL 1=FDIV 2=FADD 3=FSUB
    fn fp_bin(&mut self, op: u8, vd: u8, vn: u8, vm: u8, kind: u8) {
        self.w(0x1E20_0800 | ((kind as u32) << 22) | ((op as u32) << 12)
               | ((vm as u32) << 16) | ((vn as u32) << 5) | vd as u32);
    }
    fn fsqrt(&mut self, vd: u8, vn: u8, kind: u8) {
        self.w(0x1E21_C000 | ((kind as u32) << 22) | ((vn as u32) << 5) | vd as u32);
    }
    // packed FP arithmetic: 4S (kind 0) / 2D (kind 1); 0=FADD 1=FSUB 2=FMUL 3=FDIV
    fn fp_vec(&mut self, op: u8, vd: u8, vn: u8, vm: u8, kind: u8) {
        let b = match op { 0 => 0x4E20_D400u32, 1 => 0x4EA0_D400, 2 => 0x6E20_DC00, _ => 0x6E20_FC00 };
        let szb: u32 = if kind == 1 { 1 << 22 } else { 0 };
        self.w(b | szb | ((vm as u32) << 16) | ((vn as u32) << 5) | vd as u32);
    }
    fn fsqrt_vec(&mut self, vd: u8, vn: u8, kind: u8) {
        let b: u32 = if kind == 1 { 0x6EE1_F800 } else { 0x6EA1_F800 };
        self.w(b | ((vn as u32) << 5) | vd as u32);
    }
    // SCVTF Sd/Dd, Wn/Xn
    fn scvtf(&mut self, vd: u8, rn: u8, kind: u8, sf: bool) {
        self.w(0x1E22_0000 | Self::sfbit(sf) | ((kind as u32) << 22) | ((rn as u32) << 5) | vd as u32);
    }
    // FCVTZS Wd/Xd, Sn/Dn  (truncate toward zero)
    fn fcvtzs(&mut self, rd: u8, vn: u8, kind: u8, sf: bool) {
        self.w(0x1E38_0000 | Self::sfbit(sf) | ((kind as u32) << 22) | ((vn as u32) << 5) | rd as u32);
    }
    // FCVT: to_double=true converts S->D, false D->S
    fn fcvt(&mut self, vd: u8, vn: u8, to_double: bool) {
        let b: u32 = if to_double { 0x1E22_C000 } else { 0x1E62_4000 };
        self.w(b | ((vn as u32) << 5) | vd as u32);
    }
    fn fcmp(&mut self, vn: u8, vm: u8, kind: u8) {
        self.w(0x1E20_2000 | ((kind as u32) << 22) | ((vm as u32) << 16) | ((vn as u32) << 5));
    }
    // FMOV between a general register and the low lane of a V register
    fn fmov_in(&mut self, vd: u8, rn: u8, kind: u8) {
        self.w(0x1E27_0000 | Self::sfbit(kind == 1) | ((kind as u32) << 22) | ((rn as u32) << 5) | vd as u32);
    }
    fn fmov_out(&mut self, rd: u8, vn: u8, kind: u8) {
        self.w(0x1E26_0000 | Self::sfbit(kind == 1) | ((kind as u32) << 22) | ((vn as u32) << 5) | rd as u32);
    }
    // DUP Vd.4S/2D, Wn/Xn  (broadcast a general register to every lane)
    fn dup(&mut self, vd: u8, rn: u8, kind: u8) {
        let imm5: u32 = if kind == 0 { 4 } else { 8 };
        self.w(0x4E00_0C00 | (imm5 << 16) | ((rn as u32) << 5) | vd as u32);
    }
    // ---- guest XMM helpers ----
    fn load_xmm(&mut self, vt: u8, i: usize, kind: u8) { self.ldr_fp(vt, CX, xmm_off(i), kind); }
    fn store_xmm(&mut self, vt: u8, i: usize, kind: u8) { self.str_fp(vt, CX, xmm_off(i), kind); }
    // load128 into the host staging slot (leaves every guest XMM untouched)
    fn xmm_scratch128(&mut self, rm: &Addr) {
        self.addr(&rm);
        self.mov(1, A, true);
        self.add_imm(2, CX, CTX_XSCRATCH, true);
        self.ldr(0, CX, CTX_OPAQUE as u32, 3);
        self.ldr(TMP, CX, 232, 3);
        self.blr(TMP);
    }
    // call load128/store128 with the ctx XMM slot as the host buffer
    fn xmm_mem128(&mut self, rm: &Addr, i: usize, load: bool) {
        self.addr(rm);                                  // A = guest address
        self.mov(1, A, true);                           // x1 = guest address
        self.add_imm(2, CX, xmm_off(i), true);          // x2 = &ctx.xmm[i]
        self.ldr(0, CX, CTX_OPAQUE as u32, 3);
        self.ldr(TMP, CX, if load { 232 } else { 240 }, 3);
        self.blr(TMP);
    }
}

// 8-bit register encoding: without any REX, 4..7 mean AH/CH/DH/BH (bits 8..15);
// with a REX prefix they mean SPL/BPL/SIL/DIL (low byte of rsp/rbp/rsi/rdi).
fn reg8(i: usize, has_rex: bool) -> (usize, u32) {
    if i < 4 || has_rex { (i, 0) } else { (i - 4, 8) }
}
fn mask_of(sz: u8) -> u64 {
    match sz { 1 => 0xFF, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => u64::MAX }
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
        let has_rex = rex != 0;
        let sz: u8 = if w { 8 } else if op16 { 2 } else { 4 };
        let sf = sz == 8;
        let _ = rep;
        let op = d.u8();
        n += 1;
        // 0x66 selects 16-bit operands for the ALU/MOV/shift core. Everything else
        // (branches, stack, SSE prefixes, ...) still falls back to the interpreter.
        if op16 && !matches!(op,
            0x88 | 0x89 | 0x8a | 0x8b | 0xb8..=0xbf | 0x81 | 0x83 | 0x85 | 0xa9 | 0x8d | 0x90 |
            0x01 | 0x03 | 0x09 | 0x0b | 0x11 | 0x13 | 0x19 | 0x1b |
            0x21 | 0x23 | 0x29 | 0x2b | 0x31 | 0x33 | 0x39 | 0x3b |
            0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d |
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 | 0x69 | 0x6b | 0xf7 | 0xff | 0x0f) {
            bail!(insn_start, n - 1);
        }
        // immediate width for the acc-imm / mov-imm / alu-imm forms
        let imm_full = |d: &mut Dec| -> u64 {
            if w { d.u64() } else if op16 { d.u16() as u64 } else { d.u32() as u64 }
        };
        match op {
            0x88 | 0x89 | 0x8a | 0x8b => { // MOV rm,r / r,rm (8/16/32/64)
                let (reg, rm) = d.modrm(rex);
                let osz: u8 = if op & 1 == 0 { 1 } else { sz };
                if op == 0x88 || op == 0x89 {
                    e.load_op_reg(A, reg, osz, has_rex);
                    e.store_rm(&rm, A, osz, has_rex);
                } else {
                    e.load_rm(A, &rm, osz, has_rex);
                    e.store_op_reg(reg, A, osz, has_rex);
                }
            }
            0x88 | 0x8a => { bail!(insn_start, n - 1); } // 8-bit MOV: interpret
            0xb8..=0xbf => { // MOV r, imm
                let mut idx = (op - 0xb8) as usize;
                if rex & 1 != 0 { idx += 8; }
                let imm = imm_full(&mut d);
                e.mov_imm(A, imm, sf);
                if op16 { e.and_imm(A, A, 0xFFFF); }
                e.store_op_reg(idx, A, sz, has_rex);
            }
            0xb0..=0xb7 => { bail!(insn_start, n - 1); }
            0x00 | 0x02 | 0x08 | 0x0a | 0x10 | 0x12 | 0x18 | 0x1a |
            0x20 | 0x22 | 0x28 | 0x2a | 0x30 | 0x32 | 0x38 | 0x3a |
            0x01 | 0x03 | 0x09 | 0x0b | 0x11 | 0x13 | 0x19 | 0x1b |
            0x21 | 0x23 | 0x29 | 0x2b | 0x31 | 0x33 | 0x39 | 0x3b => {
                // ALU rm,r (to_reg=false) / r,rm (to_reg=true); low opcode bit 0/1
                // selects 8-bit vs full-size operands.
                let s8 = op & 1 == 0;
                let osz: u8 = if s8 { 1 } else { sz };
                let which = ((op >> 3) & 7) as u8; // 0=add,1=or,2=adc,3=sbb,4=and,5=sub,6=xor,7=cmp
                let to_reg = op & 2 != 0;
                let (reg, rm) = d.modrm(rex);
                alu_rm_reg(&mut e, which, reg, &rm, osz, to_reg, has_rex);
            }
            0x80 | 0x81 | 0x83 => { // ALU rm, imm
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                let osz: u8 = if op == 0x80 { 1 } else { sz };
                let imm = if op == 0x83 || op == 0x80 { d.i8() as i64 as u64 }
                          else if op16 { d.u16() as i16 as i64 as u64 }
                          else { d.i32() as i64 as u64 };
                alu_rm_imm(&mut e, which, &rm, osz, imm, has_rex);
            }
            0x84 | 0x85 => { // TEST rm, r
                let (reg, rm) = d.modrm(rex);
                let osz: u8 = if op == 0x84 { 1 } else { sz };
                test_op(&mut e, reg, &rm, osz, false, 0, has_rex);
            }
            0xa8 | 0xa9 => { // TEST al/rax, imm
                let osz: u8 = if op == 0xa8 { 1 } else { sz };
                let imm = if op == 0xa8 { d.u8() as u64 } else { imm_full(&mut d) };
                test_op(&mut e, 0, &Addr::Reg(0), osz, true, imm, has_rex);
            }
            0x04 | 0x0c | 0x14 | 0x1c | 0x24 | 0x2c | 0x34 | 0x3c |
            0x05 | 0x0d | 0x15 | 0x1d | 0x25 | 0x2d | 0x35 | 0x3d => { // ALU al/rax, imm
                let s8 = op & 1 == 0;
                let osz: u8 = if s8 { 1 } else { sz };
                let which = ((op >> 3) & 7) as u8;
                let imm = if s8 { d.u8() as u64 } else { imm_full(&mut d) };
                alu_rm_imm(&mut e, which, &Addr::Reg(0), osz, imm, has_rex);
            }
            0xc0 | 0xc1 | 0xd0 | 0xd1 | 0xd2 | 0xd3 => { // SHL/SHR/SAR: imm8 / by 1 / by CL
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which != 4 && which != 5 && which != 7 { bail!(insn_start, n - 1); }
                let osz: u8 = if op & 1 == 0 { 1 } else { sz };
                let cnt = if op == 0xc0 || op == 0xc1 { Some(d.u8()) }
                          else if op == 0xd0 || op == 0xd1 { Some(1) } else { None };
                shift_op(&mut e, which, &rm, osz, cnt, has_rex);
            }
            0x69 | 0x6b => { // IMUL r, rm, imm
                let (reg, rm) = d.modrm(rex);
                let imm = if op == 0x6b { d.i8() as i64 as u64 }
                          else if op16 { d.u16() as i16 as i64 as u64 }
                          else { d.i32() as i64 as u64 };
                e.load_rm(A, &rm, sz, has_rex);
                e.mov_imm(B, imm, sf);
                if sz < 8 { e.and_imm(B, B, mask_of(sz)); }
                imul_flags(&mut e, sz);
                e.store_op_reg(reg, R, sz, has_rex);
            }
            0xfe => { // INC/DEC rm8 (group /0,/1)
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which != 0 && which != 1 { bail!(insn_start, n - 1); }
                e.load_rm(A, &rm, 1, has_rex); e.mov_imm(B, 1, true);
                let kind = if which == 0 { e.add(R, A, B, true); 0 } else { e.sub(R, A, B, true); 1 };
                e.and_imm(R, R, 0xFF);
                e.emit_flags(kind, 1, true);
                e.store_rm(&rm, R, 1, has_rex);
            }
            0xff => { // INC/DEC rm (group /0,/1)
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                if which != 0 && which != 1 { bail!(insn_start, n - 1); }
                e.load_rm(A, &rm, sz, has_rex); e.mov_imm(B, 1, sf);
                let kind = if which == 0 { e.add(R, A, B, sf); 0 } else { e.sub(R, A, B, sf); 1 };
                e.emit_flags(kind, sz, true);
                e.store_rm(&rm, R, sz, has_rex);
            }
            0x40..=0x47 => { // INC r (x86 m32 only; x64 these are REX)
                if !m32 { bail!(insn_start, n - 1); }
                let i = (op - 0x40) as usize;
                e.load_greg(A, i, sz); e.mov_imm(B, 1, sf); e.add(R, A, B, sf);
                e.store_greg(i, R); e.emit_flags(0, sz, true);
            }
            0x48..=0x4f => {
                if !m32 { bail!(insn_start, n - 1); }
                let i = (op - 0x48) as usize;
                e.load_greg(A, i, sz); e.mov_imm(B, 1, sf); e.sub(R, A, B, sf);
                e.store_greg(i, R); e.emit_flags(1, sz, true);
            }
            0xf6 | 0xf7 => { // group: TEST/NOT/NEG (others interpret)
                let (reg, rm) = d.modrm(rex);
                let which = (reg & 7) as u8;
                let osz: u8 = if op == 0xf6 { 1 } else { sz };
                match which {
                    0 | 1 => {
                        let imm = if op == 0xf6 { d.u8() as u64 } else { imm_full(&mut d) };
                        test_op(&mut e, 0, &rm, osz, true, imm, has_rex);
                    }
                    2 => { // NOT: no flags changed
                        e.load_rm(A, &rm, osz, has_rex);
                        e.mvn(R, A, true); e.and_imm(R, R, mask_of(osz));
                        e.store_rm(&rm, R, osz, has_rex);
                    }
                    3 => { // NEG = 0 - a
                        e.load_rm(B, &rm, osz, has_rex);
                        e.mov_imm(A, 0, true); e.sub(R, A, B, true);
                        if osz < 8 { e.and_imm(R, R, mask_of(osz)); }
                        e.emit_flags(1, osz, false);
                        e.store_rm(&rm, R, osz, has_rex);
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
                // SSE core (stage 16). Anything it declines falls back.
                if matches!(op2, 0x10 | 0x11 | 0x28 | 0x29 | 0x6f | 0x7f |
                                 0x54 | 0x55 | 0x56 | 0x57 | 0xdb | 0xdf | 0xeb | 0xef |
                                 0x58 | 0x5c | 0x59 | 0x5e | 0x51 |
                                 0x2a | 0x2c | 0x5a | 0x2e | 0x2f | 0x6e | 0x7e) {
                    // n was already counted for the 0F opcode byte group
                    if sse_a64(&mut e, &mut d, op2, rex, sz, op16, rep) { continue; }
                    bail!(insn_start, n - 1);
                }
                // with 0x66 only MOVZX/MOVSX/IMUL are size-safe here
                if op16 && !matches!(op2, 0xb6 | 0xb7 | 0xbe | 0xbf | 0xaf) {
                    bail!(insn_start, n - 1);
                }
                match op2 {
                    0x80..=0x8f => { let rel = d.i32(); let t = tgt(m32, d.rip.wrapping_add(rel as i64 as u64));
                                     emit_jcc(&mut e, op2 - 0x80, d.rip, t, start, body_start, n); break; }
                    0x90..=0x9f => { // SETcc
                        let (_r, rm) = d.modrm(rex);
                        e.ldr(FL, CX, CTX_FLAGS as u32, 3);
                        e.cond_bool(op2 - 0x90, A);
                        e.store_rm(&rm, A, 1, has_rex);
                    }
                    0x40..=0x4f => { // CMOVcc (reg src)
                        let (reg, rm) = d.modrm(rex);
                        e.ldr(FL, CX, CTX_FLAGS as u32, 3);
                        e.cond_bool(op2 - 0x40, T0);
                        let skip = e.cbz(T0, 0, true);
                        e.load_rm(A, &rm, sz, has_rex);
                        e.store_op_reg(reg, A, sz, has_rex);
                        let at = e.here(); e.patch_branch(skip, at);
                    }
                    0xb6 | 0xb7 | 0xbe | 0xbf => { // MOVZX/MOVSX
                        let src_sz: u8 = if matches!(op2, 0xb6 | 0xbe) { 1 } else { 2 };
                        let sign = matches!(op2, 0xbe | 0xbf);
                        let (reg, rm) = d.modrm(rex);
                        e.load_rm(A, &rm, src_sz, has_rex);
                        if sign { e.sxt(A, A, src_sz as u32 * 8, true); }
                        else { e.and_imm(A, A, if src_sz == 1 { 0xFF } else { 0xFFFF }); }
                        if sz == 4 { e.mov(A, A, false); }
                        else if sz < 4 { e.and_imm(A, A, mask_of(sz)); }
                        e.store_op_reg(reg, A, sz, has_rex);
                    }
                    0xaf => { // IMUL r, rm
                        let (reg, rm) = d.modrm(rex);
                        e.load_rm(B, &rm, sz, has_rex);
                        e.load_op_reg(A, reg, sz, has_rex);
                        imul_flags(&mut e, sz);
                        e.store_op_reg(reg, R, sz, has_rex);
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
fn adc_sbb(e: &mut A64, which: u8, sz: u8) {
    let bits = sz as u32 * 8;
    let m = mask_of(sz);
    e.ldr(FL, CX, CTX_FLAGS as u32, 3);
    e.and_imm(FL, FL, 1);                       // FL = carry-in
    if which == 2 {
        if sz == 8 {
            e.adds(R, A, B, true); e.cset(T0, HS, true);
            e.adds(R, R, FL, true); e.cset(T1, HS, true);
            e.orr(T0, T0, T1, true);
        } else {
            // wide add: the carry out of bit `bits` is the x86 CF
            e.add(R, A, B, true); e.add(R, R, FL, true);
            e.lsr_imm(T0, R, bits, true); e.and_imm(T0, T0, 1);
            e.and_imm(R, R, m);
        }
    } else {
        // x86 SBB is a - (b + cin); fold cin into B first, tracking its carry.
        if sz == 8 {
            e.adds(B, B, FL, true); e.cset(T0, HS, true);
            e.sub(R, A, B, true);
            e.cmp(A, B, true); e.cset(T1, LO, true);
            e.orr(T0, T0, T1, true);
        } else {
            e.add(B, B, FL, true);
            e.lsr_imm(T0, B, bits, true); e.and_imm(T0, T0, 1);
            e.and_imm(B, B, m);
            e.sub(R, A, B, true); e.and_imm(R, R, m);
            e.cmp(A, B, false); e.cset(T1, LO, true);
            e.orr(T0, T0, T1, true);
        }
    }
    // publish CF before the flag helpers clobber T0
    e.ldr(T1, CX, CTX_FLAGS as u32, 3);
    e.bic_imm(T1, T1, 1);
    e.orr(T1, T1, T0, true);
    e.str(T1, CX, CTX_FLAGS as u32, 3);
    e.emit_flags(if which == 2 { 0 } else { 1 }, sz, true);
}

// IMUL: R = A*B (low half); CF=OF=signed overflow, ZF/SF/PF unchanged.
fn imul_flags(e: &mut A64, sz: u8) {
    let bits = sz as u32 * 8;
    if sz == 8 {
        e.mul(R, A, B, true);
        e.smulh(T0, A, B);
        e.asr_imm(T1, R, 63, true);
        e.cmp(T0, T1, true); e.cset(T0, NE, true);
    } else if sz == 4 {
        e.smull(R, A, B);
        e.sxt(T1, R, 32, true);
        e.cmp(R, T1, true); e.cset(T0, NE, true);
        e.mov(R, R, false);
    } else {
        e.sxt(A, A, bits, true); e.sxt(B, B, bits, true);
        e.mul(R, A, B, true);
        e.sxt(T1, R, bits, true);
        e.cmp(R, T1, true); e.cset(T0, NE, true);
        e.and_imm(R, R, mask_of(sz));
    }
    e.mov(FL, T0, true);
    e.lsl_imm(T1, T0, 11, true);
    e.orr(FL, FL, T1, true);
    e.flags_merge(0x801);                        // CF | OF only
}

// SHL(4)/SHR(5)/SAR(7). cnt=Some(imm) or None for CL. Matches the interpreter:
// count masked to 0x3f (64-bit) / 0x1f, count 0 is a no-op, OF cleared,
// CF = last bit shifted out.
fn shift_op(e: &mut A64, which: u8, rm: &Addr, sz: u8, cnt: Option<u8>, has_rex: bool) {
    let bits = sz as u32 * 8;
    let cmask: u64 = if sz >= 8 { 0x3f } else { 0x1f };
    let m = mask_of(sz);
    let variable = cnt.is_none();
    let c: u32 = if variable { 0 } else { ((cnt.unwrap() as u64) & cmask) as u32 };
    if !variable && c == 0 { return; }
    e.load_rm(A, rm, sz, has_rex);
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
    if sz < 8 { e.and_imm(R, R, m); }
    e.emit_flags(2, sz, false);                  // ZF/SF/PF, CF=OF=0 (clobbers T0/T1)
    // CF = last bit shifted out. A and B survive emit_flags, so recompute here.
    if which == 4 {
        if sz == 8 {
            if variable { e.mov_imm(T1, 64, true); e.sub(T1, T1, B, true); e.lsrv(T0, A, T1, true); }
            else { e.lsr_imm(T0, A, bits - c, true); }
        } else {
            // the wide (64-bit) shift still holds the bit that left the operand,
            // and yields 0 when count > bits, which is exactly x86's CF
            if variable { e.lslv(T0, A, B, true); } else { e.lsl_imm(T0, A, c, true); }
            e.lsr_imm(T0, T0, bits, true);
        }
        e.and_imm(T0, T0, 1);
    } else {
        if variable { e.sub_imm(T1, B, 1, true); e.lsrv(T0, A, T1, true); }
        else { e.lsr_imm(T0, A, c - 1, true); }
        e.and_imm(T0, T0, 1);
    }
    e.ldr(T1, CX, CTX_FLAGS as u32, 3); e.orr(T1, T1, T0, true); e.str(T1, CX, CTX_FLAGS as u32, 3);
    // write back last: a memory store calls a helper that clobbers x9-x15
    e.store_rm(rm, R, sz, has_rex);
    if variable { let at = e.here(); e.patch_branch(skip, at); }
}

// ALU compute R = A op B; returns flag kind (0=add,1=sub,2=logic,9=already emitted)
fn alu_compute(e: &mut A64, which: u8, sz: u8) -> u8 {
    let sf = sz == 8;
    let m = mask_of(sz);
    match which {
        0 => { e.add(R, A, B, sf); if sz < 4 { e.and_imm(R, R, m); } 0 }
        1 => { e.orr(R, A, B, sf); if sz < 4 { e.and_imm(R, R, m); } 2 }
        2 | 3 => { adc_sbb(e, which, sz); 9 }
        4 => { e.and(R, A, B, sf); 2 }
        5 => { e.sub(R, A, B, sf); if sz < 4 { e.and_imm(R, R, m); } 1 }
        6 => { e.eor(R, A, B, sf); 2 }
        _ => { e.sub(R, A, B, sf); 1 } // 7 = CMP (result unused)
    }
}

fn alu_rm_reg(e: &mut A64, which: u8, reg: usize, rm: &Addr, sz: u8, to_reg: bool, has_rex: bool) {
    if to_reg {
        e.load_rm(B, rm, sz, has_rex);            // src (addr() preserves B)
        e.load_op_reg(A, reg, sz, has_rex);       // dst
        let kind = alu_compute(e, which, sz);
        if kind != 9 { e.emit_flags(kind, sz, false); }
        if which != 7 { e.store_op_reg(reg, R, sz, has_rex); }
    } else {
        e.load_op_reg(B, reg, sz, has_rex);       // src
        e.load_rm(A, rm, sz, has_rex);            // dst
        let kind = alu_compute(e, which, sz);
        if kind != 9 { e.emit_flags(kind, sz, false); }
        if which != 7 { e.store_rm(rm, R, sz, has_rex); }
    }
}

fn alu_rm_imm(e: &mut A64, which: u8, rm: &Addr, sz: u8, imm: u64, has_rex: bool) {
    e.load_rm(A, rm, sz, has_rex);
    e.mov_imm(B, imm, sz == 8);
    if sz < 8 { e.and_imm(B, B, mask_of(sz)); }
    let kind = alu_compute(e, which, sz);
    if kind != 9 { e.emit_flags(kind, sz, false); }
    if which != 7 { e.store_rm(rm, R, sz, has_rex); }
}

fn test_op(e: &mut A64, reg: usize, rm: &Addr, sz: u8, imm_form: bool, imm: u64, has_rex: bool) {
    e.load_rm(A, rm, sz, has_rex);
    if imm_form {
        e.mov_imm(B, imm, sz == 8);
        if sz < 8 { e.and_imm(B, B, mask_of(sz)); }
    } else {
        e.load_op_reg(B, reg, sz, has_rex);
    }
    e.and(R, A, B, sz == 8);
    if sz < 4 { e.and_imm(R, R, mask_of(sz)); }
    e.emit_flags(2, sz, false);
}

// ---- stage 16: SSE core ----
// Translate one 0F SSE instruction. Returns false when the encoding is outside
// the supported core, so the caller falls back to the interpreter.
// Semantics mirror src/cpu.rs::sse and src/sse.rs exactly.
fn sse_a64(e: &mut A64, d: &mut Dec, op2: u8, rex: u8, sz: u8, op16: bool, rep: u8) -> bool {
    let scalar = rep == 0xF3 || rep == 0xF2;
    let kind = fp_kind(if rep == 0xF3 { 4 } else { 8 });   // SS vs SD
    let width: u8 = if rep == 0xF3 { 4 } else { 8 };
    let has_rex = rex != 0;
    let sf = sz == 8;
    match op2 {
        // MOVSS/MOVSD (scalar) and MOVUPS/MOVUPD/MOVAPS/MOVAPD (128-bit)
        0x10 | 0x11 | 0x28 | 0x29 => {
            let (reg, rm) = d.modrm(rex);
            let load = matches!(op2, 0x10 | 0x28);
            if scalar && matches!(op2, 0x10 | 0x11) {
                if load {
                    match rm {
                        // memory form zeroes the upper lanes
                        Addr::Mem { .. } => {
                            e.addr(&rm); e.load_mem(width);
                            e.fmov_in(FT, A, kind); e.store_xmm(FT, reg, 2);
                        }
                        // register form merges into the low lane only
                        Addr::Reg(i) => {
                            e.load_xmm(FR, reg, 2); e.load_xmm(FT, i, kind);
                            e.vins_low(FR, FT, kind); e.store_xmm(FR, reg, 2);
                        }
                    }
                } else {
                    e.load_xmm(FT, reg, kind);
                    match rm {
                        Addr::Mem { .. } => {
                            e.fmov_out(B, FT, kind);
                            e.addr(&rm); e.store_mem(width);
                        }
                        Addr::Reg(i) => {
                            e.load_xmm(FR, i, 2);
                            e.vins_low(FR, FT, kind); e.store_xmm(FR, i, 2);
                        }
                    }
                }
            } else if !scalar || op2 == 0x28 || op2 == 0x29 {
                // full 128-bit move (rep is ignored for 28/29)
                if load {
                    match rm {
                        Addr::Mem { .. } => { e.xmm_mem128(&rm, reg, true); }
                        Addr::Reg(i) => { e.load_xmm(FR, i, 2); e.store_xmm(FR, reg, 2); }
                    }
                } else {
                    match rm {
                        Addr::Mem { .. } => { e.xmm_mem128(&rm, reg, false); }
                        Addr::Reg(i) => { e.load_xmm(FR, reg, 2); e.store_xmm(FR, i, 2); }
                    }
                }
            } else { return false; }
        }
        // MOVDQA / MOVDQU (66 0F 6F / 7F)
        0x6f | 0x7f if op16 || rep == 0xF3 => {
            let (reg, rm) = d.modrm(rex);
            let load = op2 == 0x6f;
            match rm {
                Addr::Mem { .. } => { e.xmm_mem128(&rm, reg, load); }
                Addr::Reg(i) => {
                    let (src, dst) = if load { (i, reg) } else { (reg, i) };
                    e.load_xmm(FR, src, 2); e.store_xmm(FR, dst, 2);
                }
            }
        }
        // ANDPS/ANDNPS/ORPS/XORPS (+PD) and PAND/PANDN/POR/PXOR: same bit ops
        0x54 | 0x55 | 0x56 | 0x57 | 0xdb | 0xdf | 0xeb | 0xef => {
            let (reg, rm) = d.modrm(rex);
            let vop: u8 = match op2 {
                0x54 | 0xdb => 0,          // AND
                0x55 | 0xdf => 1,          // ANDN: dst = ~dst & src
                0x56 | 0xeb => 2,          // OR
                _ => 3,                    // XOR
            };
            match rm {
                Addr::Mem { .. } => { e.xmm_scratch128(&rm); e.ldr_fp(FB, CX, CTX_XSCRATCH, 2); }
                Addr::Reg(i) => { e.load_xmm(FB, i, 2); }
            }
            e.load_xmm(FR, reg, 2);
            if vop == 1 { e.vlogic(1, FR, FB, FR); }   // ANDN: src AND NOT dst
            else { e.vlogic(vop, FR, FR, FB); }
            e.store_xmm(FR, reg, 2);
        }
        // scalar and packed arithmetic
        0x58 | 0x5c | 0x59 | 0x5e | 0x51 => {
            let (reg, rm) = d.modrm(rex);
            if scalar {
                let fop: u8 = match op2 { 0x58 => 2, 0x5c => 3, 0x59 => 0, 0x5e => 1, _ => 4 };
                // memory source first: the helper clobbers v0-v7
                match rm {
                    Addr::Mem { .. } => {
                        if op2 == 0x51 { return false; } // SQRTrm: interpreter reads a lane
                        e.addr(&rm); e.load_mem(width); e.fmov_in(FB, A, kind);
                    }
                    Addr::Reg(i) => { e.load_xmm(FB, i, kind); }
                }
                e.load_xmm(FR, reg, 2);
                if op2 == 0x51 {
                    e.fsqrt(FT, FB, kind);
                    // x86 SQRT of a negative operand yields -NaN; ARM FSQRT
                    // yields +NaN. Copy the source sign bit onto the result.
                    let bits = if kind == 0 { 31 } else { 63 };
                    e.fmov_out(T0, FB, kind);
                    e.lsr_imm(T0, T0, bits, true);
                    e.lsl_imm(T0, T0, bits, true);
                    e.fmov_out(T1, FT, kind);
                    e.orr(T1, T1, T0, true);
                    e.fmov_in(FT, T1, kind);
                } else { e.fp_bin(fop, FT, FR, FB, kind); }
                e.vins_low(FR, FT, kind);
                e.store_xmm(FR, reg, 2);
            } else if rep == 0 || op16 {
                let k: u8 = if op16 { 1 } else { 0 };   // 2D vs 4S
                let vop: u8 = match op2 { 0x58 => 0, 0x5c => 1, 0x59 => 2, 0x5e => 3, _ => 4 };
                match rm {
                    Addr::Mem { .. } => { e.xmm_scratch128(&rm); e.ldr_fp(FB, CX, CTX_XSCRATCH, 2); }
                    Addr::Reg(i) => { e.load_xmm(FB, i, 2); }
                }
                e.load_xmm(FR, reg, 2);
                if op2 == 0x51 {
                    e.fsqrt_vec(FR, FB, k);
                    // same -NaN fixup, lane-wise: FR |= (FB & sign-bit mask)
                    let sm: u64 = if k == 0 { 0x8000_0000 } else { 0x8000_0000_0000_0000 };
                    e.mov_imm(T0, sm, true);
                    e.dup(FT, T0, k);
                    e.vlogic(0, FT, FB, FT);
                    e.vlogic(2, FR, FR, FT);
                } else { e.fp_vec(vop, FR, FR, FB, k); }
                e.store_xmm(FR, reg, 2);
            } else { return false; }
        }
        // CVTSI2SS / CVTSI2SD
        0x2a if scalar => {
            let (reg, rm) = d.modrm(rex);
            let isz: u8 = if sf { 8 } else { 4 };
            e.load_rm(B, &rm, isz, has_rex);
            e.scvtf(FT, B, kind, sf);
            e.load_xmm(FR, reg, 2);
            e.vins_low(FR, FT, kind);
            e.store_xmm(FR, reg, 2);
        }
        // CVTTSS2SI / CVTTSD2SI (truncate). CVTxx2SI (0x2d) needs the guest
        // rounding mode, so it stays in the interpreter.
        0x2c if scalar => {
            let (reg, rm) = d.modrm(rex);
            match rm {
                Addr::Mem { .. } => { e.addr(&rm); e.load_mem(width); e.fmov_in(FB, A, kind); }
                Addr::Reg(i) => { e.load_xmm(FB, i, kind); }
            }
            e.fcvtzs(R, FB, kind, sf);
            if !sf { e.mov(R, R, false); }
            e.store_greg(reg, R);
        }
        // CVTSS2SD (F3) / CVTSD2SS (F2)
        0x5a if scalar => {
            let (reg, rm) = d.modrm(rex);
            let src_kind: u8 = if rep == 0xF3 { 0 } else { 1 };
            match rm {
                Addr::Mem { .. } => {
                    e.addr(&rm); e.load_mem(if rep == 0xF3 { 4 } else { 8 });
                    e.fmov_in(FB, A, src_kind);
                }
                Addr::Reg(i) => { e.load_xmm(FB, i, src_kind); }
            }
            e.fcvt(FT, FB, rep == 0xF3);
            e.load_xmm(FR, reg, 2);
            // destination lane is the *other* width: SS2SD -> 64, SD2SS -> 32
            e.vins_low(FR, FT, if rep == 0xF3 { 1 } else { 0 });
            e.store_xmm(FR, reg, 2);
        }
        // UCOMISS/COMISS (+UD/SD with 66): ZF=eq, PF=unordered, CF=less, OF=SF=AF=0
        0x2e | 0x2f if rep == 0 => {
            let (reg, rm) = d.modrm(rex);
            let k: u8 = if op16 { 1 } else { 0 };
            let w: u8 = if op16 { 8 } else { 4 };
            match rm {
                Addr::Mem { .. } => { e.addr(&rm); e.load_mem(w); e.fmov_in(FB, A, k); }
                Addr::Reg(i) => { e.load_xmm(FB, i, k); }
            }
            e.load_xmm(FR, reg, k);
            e.fcmp(FR, FB, k);
            // bic_imm uses T2 as its mask scratch, so clear first, then build
            e.ldr(T1, CX, CTX_FLAGS as u32, 3);
            e.bic_imm(T1, T1, 0x8D5);             // clear CF PF AF ZF SF OF
            e.cset(T0, VS, true);                 // unordered
            e.cset(T2, EQ, true);                 // equal
            e.lsl_imm(T2, T2, 6, true);           // ZF bit6
            e.orr(T1, T1, T2, true);
            e.cset(T2, MI, true);                 // less (N)
            e.orr(T2, T2, T0, true);              // CF = less | unordered
            e.orr(T1, T1, T2, true);
            e.lsl_imm(T0, T0, 2, true);           // PF bit2 = unordered
            e.orr(T1, T1, T0, true);
            e.str(T1, CX, CTX_FLAGS as u32, 3);
        }
        // MOVD / MOVQ between a GPR and the low lane (rest zeroed)
        0x6e | 0x7e if op16 => {
            let (reg, rm) = d.modrm(rex);
            let k: u8 = if sf { 1 } else { 0 };
            if op2 == 0x6e {
                e.load_rm(B, &rm, if sf { 8 } else { 4 }, has_rex);
                e.fmov_in(FT, B, k);
                e.store_xmm(FT, reg, 2);          // scalar FMOV zeroes the upper lanes
            } else {
                e.load_xmm(FT, reg, k);
                e.fmov_out(R, FT, k);
                e.store_rm(&rm, R, if sf { 8 } else { 4 }, has_rex);
            }
        }
        _ => return false,
    }
    true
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
        ctx_load(cpu, &mut ctx, rip);
        unsafe { entry.0(&mut ctx as *mut JitCtx); }
        ctx_store(cpu, &ctx);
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
        ctx_load(cpu, &mut ctx, cpu.rip);
        crate::a64emu::execute(&code, &mut ctx);
        ctx_store(cpu, &ctx);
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


    // ---- stage 16: 8/16-bit ALU coverage ----

    // Run one guest block from several seeded register states and compare the
    // backend against the interpreter (registers, flags, exit code). Also asserts
    // the whole block translated, i.e. nothing fell back to the interpreter.
    fn seeds_cmp(code: &[u8]) {
        let seeds = [1u64, 0x8000_0000_0000_0001, 0x0000_8000_8000_8000,
                     0xFFFF_FFFF_FFFF_FFFF, 0x7f7f_7f7f_7f7f_7f7f, 0x0102_0304_0506_0708];
        for k in 0..seeds.len() {
            let sd = seeds[k];
            let mut a = prep(code); let mut b = prep(code);
            let mut x = sd;
            for i in 0..16 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                if i != RSP { a.r[i] = x; b.r[i] = x; }
            }
            a.flags = (sd & 0x8D5) | 2; b.flags = a.flags;
            let (c2, _n, bl) = translate_a64(&b, 0x1000).expect("block must translate fully");
            assert_eq!(bl as usize, code.len(), "no interpreter fallback expected");
            assert!(c2.len() % 4 == 0);
            a.run().unwrap();
            run_a64(&mut b).unwrap();
            assert_eq!(a.r, b.r, "seed {:#x} regs\n interp={:?}\n a64   ={:?}", sd, a.r, b.r);
            assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "seed {:#x} flags interp={:#x} a64={:#x}",
                       sd, a.flags & 0xCD5, b.flags & 0xCD5);
            assert_eq!(a.exit_code, b.exit_code);
        }
    }

    #[test]
    fn a64_shl_carry_regression() {
        // SHL must report the last bit shifted out as CF (the interpreter used to
        // test bit `bits-cnt+1`, losing the carry). x64 native shifts were right,
        // so interpreter and JIT disagreed on exactly these inputs.
        let mut c = prep(&[0xB8,0x01,0,0,0x80, 0xC1,0xE0,0x01, 0xF4]); // mov eax,80000001h; shl eax,1
        c.run().unwrap();
        assert_eq!(c.flags & 1, 1, "shl eax,1 of 80000001h must set CF");
        let mut c = prep(&[0xB8,0,0,0,0x40, 0xC1,0xE0,0x02, 0xF4]);    // shl eax,2 of 40000000h
        c.run().unwrap();
        assert_eq!(c.flags & 1, 1, "shl eax,2 of 40000000h must set CF");
        let mut c = prep(&[0xB0,0x80, 0xD0,0xE0, 0xF4]);               // mov al,80h; shl al,1
        c.run().unwrap();
        assert_eq!(c.flags & 1, 1, "shl al,1 of 80h must set CF");
    }

    #[test]
    fn a64_alu8_reg_forms() {
        seeds_cmp(&[0x00,0xc8, 0x08,0xc8, 0x10,0xc8, 0x18,0xc8,
                    0x20,0xc8, 0x28,0xc8, 0x30,0xc8, 0x38,0xc8, 0xF4]);
        seeds_cmp(&[0x02,0xc1, 0x0a,0xc1, 0x12,0xc1, 0x1a,0xc1,
                    0x22,0xc1, 0x2a,0xc1, 0x32,0xc1, 0x3a,0xc1, 0xF4]);
    }

    #[test]
    fn a64_alu8_high_byte_regs() {
        // without REX, rm/reg 4..7 are AH/CH/DH/BH (bits 8..15)
        seeds_cmp(&[0x00,0xc4, 0x00,0xcc, 0x00,0xd4, 0x00,0xdc, 0x28,0xe7, 0xF4]);
        // with a REX prefix the same encoding means SPL/BPL/SIL/DIL
        seeds_cmp(&[0x40,0x00,0xc4, 0x40,0x28,0xe7, 0x41,0x00,0xc4, 0xF4]);
    }

    #[test]
    fn a64_alu8_imm_forms() {
        seeds_cmp(&[0x80,0xc0,0x7f, 0x80,0xc8,0x01, 0x80,0xe9,0x80,
                    0x80,0xf1,0xff, 0x80,0xe0,0x0f, 0x80,0xf8,0x7f, 0xF4]);
        seeds_cmp(&[0x04,0x7f, 0x0c,0x80, 0x14,0x01, 0x1c,0xff,
                    0x24,0x0f, 0x2c,0x80, 0x34,0xaa, 0x3c,0x55, 0xF4]);
        seeds_cmp(&[0x84,0xc8, 0xa8,0x0f, 0xF4]);
    }

    #[test]
    fn a64_alu16_forms() {
        seeds_cmp(&[0x66,0x01,0xc8, 0x66,0x11,0xc8, 0x66,0x19,0xc8,
                    0x66,0x29,0xc8, 0x66,0x31,0xc8, 0x66,0x39,0xc8, 0xF4]);
        seeds_cmp(&[0x66,0x81,0xc0,0x34,0x12, 0x66,0x83,0xc1,0xff,
                    0x66,0x05,0xff,0x7f, 0x66,0xa9,0x0f,0xf0, 0xF4]);
        seeds_cmp(&[0x66,0xb8,0x34,0x12, 0x66,0x89,0xc1, 0x66,0x8b,0xd0, 0xF4]);
    }

    #[test]
    fn a64_shifts_all_sizes() {
        // 8-bit: imm8, by 1, by CL
        seeds_cmp(&[0xc0,0xe0,0x01, 0xc0,0xe8,0x03, 0xc0,0xf8,0x07, 0xF4]);
        seeds_cmp(&[0xd0,0xe0, 0xd0,0xe9, 0xd0,0xf9, 0xF4]);
        seeds_cmp(&[0xd2,0xe0, 0xd2,0xe8, 0xd2,0xf8, 0xF4]);
        // 16-bit
        seeds_cmp(&[0x66,0xc1,0xe0,0x0f, 0x66,0xc1,0xe8,0x10, 0x66,0xd3,0xf8, 0xF4]);
        // 32/64-bit incl. counts >= width and count 0
        seeds_cmp(&[0xc1,0xe0,0x1f, 0xc1,0xe1,0x20, 0xc1,0xe8,0x00, 0xd3,0xf8, 0xF4]);
        seeds_cmp(&[0x48,0xc1,0xe0,0x3f, 0x48,0xc1,0xe8,0x40, 0x48,0xd3,0xf9, 0xF4]);
    }

    #[test]
    fn a64_neg_not_test_sizes() {
        seeds_cmp(&[0xf6,0xd8, 0xf6,0xd1, 0xf6,0xd9, 0xf7,0xdb, 0xF4]);
        seeds_cmp(&[0x66,0xf7,0xd8, 0x66,0xf7,0xd2, 0xf6,0xc0,0x0f, 0xF4]);
        seeds_cmp(&[0xfe,0xc0, 0xfe,0xc9, 0x66,0xff,0xc0, 0xff,0xc1, 0xF4]);
    }

    #[test]
    fn a64_imul16_and_movsx() {
        seeds_cmp(&[0x66,0x6b,0xc1,0xff, 0x66,0x69,0xc8,0x00,0x01, 0x66,0x0f,0xaf,0xc1, 0xF4]);
        seeds_cmp(&[0x0f,0xb6,0xc4, 0x0f,0xbe,0xcc, 0x66,0x0f,0xb7,0xc1, 0xF4]);
    }

    #[test]
    fn a64_alu8_mem_forms() {
        // byte ALU against [rcx] with rcx pointing at a scratch page
        let code = [0x00,0x01, 0x28,0x01, 0x80,0x01,0x7f, 0x8a,0x01, 0x88,0x01,
                    0x38,0x01, 0xc0,0x21,0x03, 0xF4];
        let vals = [0x80u8, 0xff, 0x01, 0x7f];
        for k in 0..vals.len() {
            let mut a = prep(&code); a.mem.map(0x30000, 0x1000);
            let mut b = prep(&code); b.mem.map(0x30000, 0x1000);
            a.r[RCX] = 0x30000; b.r[RCX] = 0x30000;
            a.mem.w8(0x30000, vals[k]); b.mem.w8(0x30000, vals[k]);
            a.r[0] = 0x1234_5678_9abc_def0; b.r[0] = a.r[0];
            a.run().unwrap(); run_a64(&mut b).unwrap();
            assert_eq!(a.r, b.r, "mem8 regs");
            assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "mem8 flags");
            assert_eq!(a.mem.r8(0x30000), b.mem.r8(0x30000), "mem8 result");
            assert_eq!(a.exit_code, b.exit_code);
        }
    }

    // ---- stage 16: SSE core ----

    // Differential over the whole XMM file plus GPRs/flags. Upper lanes are
    // filled with garbage so scalar-lane preservation is actually checked.
    fn sse_cmp(code: &[u8], lo0: u64, lo1: u64) {
        let hi: u128 = 0xAABB_CCDD_EEFF_0011;
        let mut a = prep(code); let mut b = prep(code);
        for i in 0..16 {
            let v = (hi << 64) | (lo0.wrapping_mul(i as u64 + 1) ^ lo1) as u128;
            a.xmm[i] = v; b.xmm[i] = v;
        }
        a.xmm[0] = (hi << 64) | lo0 as u128; b.xmm[0] = a.xmm[0];
        a.xmm[1] = (hi << 64) | lo1 as u128; b.xmm[1] = a.xmm[1];
        a.run().unwrap(); run_a64(&mut b).unwrap();
        for i in 0..16 { assert_eq!(a.xmm[i], b.xmm[i], "xmm{} interp={:#x} a64={:#x}", i, a.xmm[i], b.xmm[i]); }
        assert_eq!(a.r, b.r, "sse regs");
        assert_eq!(a.flags & 0xCD5, b.flags & 0xCD5, "sse flags interp={:#x} a64={:#x}", a.flags & 0xCD5, b.flags & 0xCD5);
        assert_eq!(a.exit_code, b.exit_code);
    }
    fn f32b(x: f32) -> u64 { x.to_bits() as u64 }
    fn f64b(x: f64) -> u64 { x.to_bits() }

    #[test]
    fn a64_sse_scalar_single() {
        let pairs = [(1.0f32, 2.0f32), (-3.5, 0.25), (0.0, -0.0), (1e30, 1e-30)];
        for k in 0..pairs.len() {
            let (x, y) = pairs[k];
            let (a, b) = (f32b(x), f32b(y));
            sse_cmp(&[0xF3,0x0F,0x58,0xC1, 0xF4], a, b); // addss
            sse_cmp(&[0xF3,0x0F,0x5C,0xC1, 0xF4], a, b); // subss
            sse_cmp(&[0xF3,0x0F,0x59,0xC1, 0xF4], a, b); // mulss
            sse_cmp(&[0xF3,0x0F,0x5E,0xC1, 0xF4], a, b); // divss
        }
        sse_cmp(&[0xF3,0x0F,0x51,0xC1, 0xF4], f32b(9.0), f32b(2.0)); // sqrtss
    }

    #[test]
    fn a64_sse_scalar_double() {
        let pairs = [(1.0f64, 2.0f64), (-3.5, 0.25), (0.0, -0.0), (1e300, 1e-300)];
        for k in 0..pairs.len() {
            let (x, y) = pairs[k];
            let (a, b) = (f64b(x), f64b(y));
            sse_cmp(&[0xF2,0x0F,0x58,0xC1, 0xF4], a, b);
            sse_cmp(&[0xF2,0x0F,0x5C,0xC1, 0xF4], a, b);
            sse_cmp(&[0xF2,0x0F,0x59,0xC1, 0xF4], a, b);
            sse_cmp(&[0xF2,0x0F,0x5E,0xC1, 0xF4], a, b);
        }
        sse_cmp(&[0xF2,0x0F,0x51,0xC1, 0xF4], f64b(2.0), f64b(9.0));
    }

    #[test]
    fn a64_sse_packed_arith() {
        // four f32 lanes / two f64 lanes
        let ps: u128 = (f32b(4.0) as u128) | ((f32b(8.0) as u128) << 32)
                     | ((f32b(-1.5) as u128) << 64) | ((f32b(0.5) as u128) << 96);
        let mut a = prep(&[0x0F,0x58,0xC1, 0x0F,0x59,0xC1, 0x0F,0x5C,0xC1, 0x0F,0x5E,0xC1, 0xF4]);
        let mut b = prep(&[0x0F,0x58,0xC1, 0x0F,0x59,0xC1, 0x0F,0x5C,0xC1, 0x0F,0x5E,0xC1, 0xF4]);
        a.xmm[0] = ps; a.xmm[1] = ps; b.xmm[0] = ps; b.xmm[1] = ps;
        a.run().unwrap(); run_a64(&mut b).unwrap();
        assert_eq!(a.xmm[0], b.xmm[0], "packed ps");
        let pd: u128 = f64b(4.0) as u128 | ((f64b(-2.5) as u128) << 64);
        let code = [0x66,0x0F,0x58,0xC1, 0x66,0x0F,0x59,0xC1, 0x66,0x0F,0x5E,0xC1, 0xF4];
        let mut a = prep(&code); let mut b = prep(&code);
        a.xmm[0] = pd; a.xmm[1] = pd; b.xmm[0] = pd; b.xmm[1] = pd;
        a.run().unwrap(); run_a64(&mut b).unwrap();
        assert_eq!(a.xmm[0], b.xmm[0], "packed pd");
    }

    #[test]
    fn a64_sse_logic_and_moves() {
        sse_cmp(&[0x66,0x0F,0xEF,0xC1, 0xF4], 0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210); // pxor
        sse_cmp(&[0x66,0x0F,0xDB,0xC1, 0xF4], 0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210); // pand
        sse_cmp(&[0x66,0x0F,0xEB,0xC1, 0xF4], 0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210); // por
        sse_cmp(&[0x66,0x0F,0xDF,0xC1, 0xF4], 0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210); // pandn
        sse_cmp(&[0x0F,0x57,0xC1, 0x0F,0x54,0xC1, 0xF4], 0xAAAA_5555_AAAA_5555, 0x1234_5678_9ABC_DEF0);
        sse_cmp(&[0x0F,0x56,0xC1, 0x0F,0x55,0xC1, 0xF4], 0xAAAA_5555_AAAA_5555, 0x1234_5678_9ABC_DEF0);
        sse_cmp(&[0x0F,0x28,0xC1, 0x0F,0x29,0xC2, 0xF4], 0x1111_2222_3333_4444, 0x5555_6666_7777_8888);
        sse_cmp(&[0x66,0x0F,0x6F,0xC1, 0x66,0x0F,0x7F,0xC2, 0xF4], 0xDEAD_BEEF_CAFE_F00D, 0x0F0E_0D0C_0B0A_0908);
        sse_cmp(&[0x0F,0x10,0xC1, 0x0F,0x11,0xC2, 0xF4], 0x1234_5678_9ABC_DEF0, 0x0FED_CBA9_8765_4321);
    }

    #[test]
    fn a64_sse_scalar_moves_preserve_upper() {
        sse_cmp(&[0xF3,0x0F,0x10,0xC1, 0xF4], f32b(1.5), f32b(-2.5));  // movss reg (merge)
        sse_cmp(&[0xF2,0x0F,0x10,0xC1, 0xF4], f64b(1.5), f64b(-2.5));  // movsd reg (merge)
        sse_cmp(&[0xF3,0x0F,0x11,0xC1, 0xF4], f32b(1.5), f32b(-2.5));  // movss store reg
        sse_cmp(&[0xF2,0x0F,0x11,0xC1, 0xF4], f64b(1.5), f64b(-2.5));  // movsd store reg
    }

    #[test]
    fn a64_sse_conversions() {
        sse_cmp(&[0xF3,0x0F,0x2A,0xC0, 0xF4], 0, 0);                   // cvtsi2ss xmm0,eax
        sse_cmp(&[0xF2,0x0F,0x2A,0xC0, 0xF4], 0, 0);                   // cvtsi2sd xmm0,eax
        sse_cmp(&[0x48,0xF2,0x0F,0x2A,0xC0, 0xF4], 0, 0);              // cvtsi2sd xmm0,rax
        sse_cmp(&[0xF3,0x0F,0x2C,0xD8, 0xF4], f32b(-3.9), 0);          // cvttss2si ebx,xmm0
        sse_cmp(&[0x48,0xF2,0x0F,0x2C,0xD8, 0xF4], f64b(1e18), 0);     // cvttsd2si rbx,xmm0
        sse_cmp(&[0xF3,0x0F,0x5A,0xC1, 0xF4], f32b(1.5), f32b(-2.5));  // cvtss2sd
        sse_cmp(&[0xF2,0x0F,0x5A,0xC1, 0xF4], f64b(1.5), f64b(-2.5));  // cvtsd2ss
    }

    #[test]
    fn a64_sse_compare_flags() {
        // less / equal / greater / unordered, single and double
        let cases32 = [(1.0f32, 2.0f32), (2.0, 2.0), (3.0, 2.0), (f32::NAN, 1.0)];
        for k in 0..cases32.len() {
            let (x, y) = cases32[k];
            sse_cmp(&[0x0F,0x2E,0xC1, 0xF4], f32b(x), f32b(y));
            sse_cmp(&[0x0F,0x2F,0xC1, 0xF4], f32b(x), f32b(y));
        }
        let cases64 = [(1.0f64, 2.0f64), (2.0, 2.0), (3.0, 2.0), (f64::NAN, 1.0)];
        for k in 0..cases64.len() {
            let (x, y) = cases64[k];
            sse_cmp(&[0x66,0x0F,0x2E,0xC1, 0xF4], f64b(x), f64b(y));
        }
    }

    #[test]
    fn a64_sse_movd_movq() {
        sse_cmp(&[0x66,0x0F,0x6E,0xC1, 0x66,0x0F,0x7E,0xC2, 0xF4], 0x1234_5678, 0x9ABC_DEF0);
        sse_cmp(&[0x48,0x66,0x0F,0x6E,0xC1, 0x48,0x66,0x0F,0x7E,0xC2, 0xF4],
                0x1234_5678_9ABC_DEF0, 0x0FED_CBA9_8765_4321);
    }

    #[test]
    fn a64_sse_memory_forms() {
        // movdqa xmm0,[rdx] ; addps xmm0,[rdx+16] ; movdqa [rdx+32],xmm0 ; movsd xmm1,[rdx]
        let code = [0x66,0x0F,0x6F,0x02, 0x0F,0x58,0x42,0x10,
                    0x66,0x0F,0x7F,0x42,0x20, 0xF2,0x0F,0x10,0x0A, 0xF4];
        let mut a = prep(&code); a.mem.map(0x30000, 0x1000);
        let mut b = prep(&code); b.mem.map(0x30000, 0x1000);
        a.r[RDX] = 0x30000; b.r[RDX] = 0x30000;
        let v: u128 = (f32b(1.5) as u128) | ((f32b(2.5) as u128) << 32)
                    | ((f32b(-3.5) as u128) << 64) | ((f32b(4.5) as u128) << 96);
        a.mem.store128(0x30000, v); b.mem.store128(0x30000, v);
        a.mem.store128(0x30010, v); b.mem.store128(0x30010, v);
        a.run().unwrap(); run_a64(&mut b).unwrap();
        assert_eq!(a.xmm, b.xmm, "sse mem xmm");
        assert_eq!(a.mem.load128(0x30020), b.mem.load128(0x30020), "sse mem store");
        assert_eq!(a.r, b.r);
        // every guest XMM must survive a memory-source op (no scratch aliasing)
        for i in 2..16 { assert_eq!(a.xmm[i], b.xmm[i]); }
    }
}
