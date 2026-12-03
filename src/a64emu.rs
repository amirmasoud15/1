//! Tiny AArch64 interpreter for the *subset* the stage-14 JIT emits.
//!
//! This is NOT a general ARM64 emulator — it executes exactly the instruction
//! forms `jit_a64` produces, so the backend can be differential-tested on any
//! host (including x86-64) with zero external dependencies. The emitted blocks
//! touch real host memory only for the `JitCtx` struct (via x19) and a small
//! private stack (via sp); guest memory is reached exclusively through the
//! `blr` helper calls, which are invoked as real `extern "C"` functions here.
//!
//! The same emitted bytes were cross-validated against Unicorn (QEMU's ARM64
//! CPU model) in the development sandbox — see tools/a64_verify.rs.

use crate::jit::JitCtx;

const SENTINEL: u64 = u64::MAX;

#[inline]
fn sext(v: u64, bits: u32) -> u64 {
    let shift = 64 - bits;
    ((v << shift) as i64 >> shift) as u64
}

/// Execute one emitted block against `ctx`. Returns the number of ARM64
/// instructions retired (for diagnostics). The block ends with `ret` to the
/// sentinel link register.
pub fn execute(code: &[u8], ctx: &mut JitCtx) -> u64 {
    let mut x = [0u64; 31];
    let mut sp: u64;
    let mut stack = [0u8; 256];
    sp = (stack.as_mut_ptr() as u64) + 256; // 16-aligned top
    let mut nzcv: u32 = 0; // N Z C V bits 31..28
    let mut v = [0u128; 32]; // SIMD/FP registers (stage 16 SSE)
    x[0] = ctx as *mut JitCtx as u64;
    x[30] = SENTINEL;
    let mut pc: u64 = 0;
    let base = code.as_ptr() as u64;
    let mut retired = 0u64;
    let nwords = (code.len() / 4) as u64;

    // register read: 31 is sp for memory/add-sub, zr otherwise
    macro_rules! rd {
        ($n:expr, $sp:expr) => {
            if $n == 31 { if $sp { sp } else { 0 } } else { x[$n as usize] }
        };
    }
    macro_rules! wr {
        ($n:expr, $v:expr, $sp:expr) => {
            if $n == 31 { if $sp { sp = $v; } } else { x[$n as usize] = $v; }
        };
    }
    macro_rules! setnz {
        ($r:expr, $sf:expr) => {
            let bits = if $sf { 64 } else { 32 };
            let r = if $sf { $r } else { $r & 0xFFFF_FFFF };
            let n = if (r >> (bits - 1)) & 1 != 0 { 1u32 << 31 } else { 0 };
            let z = if r == 0 { 1u32 << 30 } else { 0 };
            nzcv = (nzcv & !(3u32 << 30)) | n | z;
        };
    }

    loop {
        if pc >= nwords * 4 { break; } // ret to sentinel
        let w = unsafe { std::ptr::read_unaligned((base + pc) as *const u32) };
        retired += 1;
        let sf = (w >> 31) & 1 != 0;
        let rd_n = (w & 31) as u8;
        let rn = ((w >> 5) & 31) as u8;
        let rm = ((w >> 16) & 31) as u8;
        let next = pc + 4;

        // MOVZ / MOVK / MOVN
        if (w & 0x1F80_0000) == 0x1280_0000 {
            let opc = (w >> 29) & 3;
            let hw = (w >> 21) & 3;
            let imm = ((w >> 5) & 0xFFFF) as u64;
            let shift = hw * 16;
            let mut v = match opc {
                2 => imm << shift,                       // MOVZ
                3 => (rd!(rd_n, false) & !(0xFFFFu64 << shift)) | (imm << shift), // MOVK
                0 => !(imm << shift),                    // MOVN
                _ => 0,
            };
            if !sf { v &= 0xFFFF_FFFF; }
            wr!(rd_n, v, false);
            pc = next; continue;
        }
        // LDR / STR unsigned immediate (V=0)
        if (w & 0x3B00_0000) == 0x3900_0000 && (w & (1 << 26)) == 0 {
            let size = (w >> 30) & 3;
            let load = (w >> 22) & 1 != 0;
            let imm12 = ((w >> 10) & 0xFFF) as u64;
            let addr = rd!(rn, true).wrapping_add(imm12 << size);
            if load {
                let v = unsafe {
                    match size {
                        0 => std::ptr::read_unaligned(addr as *const u8) as u64,
                        1 => std::ptr::read_unaligned(addr as *const u16) as u64,
                        2 => std::ptr::read_unaligned(addr as *const u32) as u64,
                        _ => std::ptr::read_unaligned(addr as *const u64),
                    }
                };
                wr!(rd_n, v, false);
            } else {
                let v = rd!(rd_n, false);
                unsafe {
                    match size {
                        0 => std::ptr::write_unaligned(addr as *mut u8, v as u8),
                        1 => std::ptr::write_unaligned(addr as *mut u16, v as u16),
                        2 => std::ptr::write_unaligned(addr as *mut u32, v as u32),
                        _ => std::ptr::write_unaligned(addr as *mut u64, v),
                    }
                }
            }
            pc = next; continue;
        }
        // STP / LDP (pre/post index, GPR, V=0): bits 29..27=101, bit26=V=0, bit25=0
        if (w & 0x7E00_0000) == 0x2800_0000 {
            let load = (w >> 22) & 1 != 0;
            let mode = (w >> 23) & 3; // 1=post, 2=offset, 3=pre
            let imm7 = sext(((w >> 15) & 0x7F) as u64, 7).wrapping_mul(8);
            let rt2 = ((w >> 10) & 31) as u8;
            let addr_base = rd!(rn, true);
            let addr = if mode == 3 { addr_base.wrapping_add(imm7) } else { addr_base };
            if load {
                let a = unsafe { std::ptr::read_unaligned(addr as *const u64) };
                let b = unsafe { std::ptr::read_unaligned(addr.wrapping_add(8) as *const u64) };
                wr!(rd_n, a, false); wr!(rt2, b, false);
            } else {
                let a = rd!(rd_n, false); let b = rd!(rt2, false);
                unsafe { std::ptr::write_unaligned(addr as *mut u64, a);
                         std::ptr::write_unaligned(addr.wrapping_add(8) as *mut u64, b); }
            }
            if mode == 3 || mode == 1 { wr!(rn, addr_base.wrapping_add(imm7), true); }
            pc = next; continue;
        }
        // ADD / SUB immediate (incl ADDS/SUBS): bits 30..29 = op,S ; 100010
        if (w & 0x1F00_0000) == 0x1100_0000 {
            let sub = (w >> 30) & 1 != 0;
            let setflags = (w >> 29) & 1 != 0;
            let sh = (w >> 22) & 1;
            let imm12 = ((w >> 10) & 0xFFF) as u64;
            let imm = imm12 << (sh * 12);
            let a = rd!(rn, true);
            let (r, c, v) = if sub {
                let r = a.wrapping_sub(imm);
                (r, if a >= imm { 1 } else { 0 }, if (a ^ imm) & (a ^ r) & (1u64 << (if sf { 63 } else { 31 })) != 0 { 1 } else { 0 })
            } else {
                let r = a.wrapping_add(imm);
                (r, if r < a { 1 } else { 0 }, if (!(a ^ imm)) & (a ^ r) & (1u64 << (if sf { 63 } else { 31 })) != 0 { 1 } else { 0 })
            };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            // Rd=31 is SP for ADD/SUB, but ZR for the flag-setting ADDS/SUBS.
            wr!(rd_n, r, !setflags);
            if setflags { setnz!(r, sf); nzcv = (nzcv & !(3 << 28)) | (c << 29) | (v << 28); }
            pc = next; continue;
        }
        // ADD / SUB shifted register: bits 30..29=op,S ; 01011
        if (w & 0x1F20_0000) == 0x0B00_0000 {
            let sub = (w >> 30) & 1 != 0;
            let setflags = (w >> 29) & 1 != 0;
            let shift = (w >> 22) & 3;
            let imm6 = (w >> 10) & 0x3F;
            let a = rd!(rn, false);
            let mut b = rd!(rm, false);
            b = match shift { 0 => b << imm6, 1 => b >> imm6, 2 => (b as i64 >> imm6) as u64, _ => b };
            if !sf { b &= 0xFFFF_FFFF; }
            let (r, c, v) = if sub {
                let r = a.wrapping_sub(b);
                (r, if a >= b { 1 } else { 0 }, if (a ^ b) & (a ^ r) & (1u64 << (if sf { 63 } else { 31 })) != 0 { 1 } else { 0 })
            } else {
                let r = a.wrapping_add(b);
                (r, if r < a { 1 } else { 0 }, if (!(a ^ b)) & (a ^ r) & (1u64 << (if sf { 63 } else { 31 })) != 0 { 1 } else { 0 })
            };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            if setflags { setnz!(r, sf); nzcv = (nzcv & !(3 << 28)) | (c << 29) | (v << 28); }
            pc = next; continue;
        }
        // Logical shifted register: bits 30..29=opc, 01010, N bit 21
        if (w & 0x1F00_0000) == 0x0A00_0000 {
            let opc = (w >> 29) & 3;
            let n = (w >> 21) & 1 != 0;
            let imm6 = (w >> 10) & 0x3F;
            let shift = (w >> 22) & 3;
            let a = rd!(rn, false);
            let mut b = rd!(rm, false);
            b = match shift { 0 => b << imm6, 1 => b >> imm6, 2 => (b as i64 >> imm6) as u64, 3 => b.rotate_right(imm6 as u32) };
            if n { b = !b; }
            let r = match opc { 0 => a & b, 1 => a | b, 2 => a ^ b, _ => a & !b };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            pc = next; continue;
        }
        // MADD / MSUB (mul): bits 30..29=00, 11011, o0 bit15
        if (w & 0x7FE0_0000) == 0x1B00_0000 {
            let ra = ((w >> 10) & 31) as u8;
            let sub = (w >> 15) & 1 != 0;
            let a = rd!(rn, false); let b = rd!(rm, false); let acc = rd!(ra, false);
            let p = a.wrapping_mul(b);
            let r = if sub { acc.wrapping_sub(p) } else { acc.wrapping_add(p) };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            pc = next; continue;
        }
        // Data-processing (3 source), sf=1 op54=00: SMADDL/SMSUBL/SMULH/UMADDL/UMSUBL/UMULH
        if (w & 0xFF00_0000) == 0x9B00_0000 {
            let op31 = (w >> 21) & 7;
            let sub = (w >> 15) & 1 != 0;
            let ra = ((w >> 10) & 31) as u8;
            let a = rd!(rn, false); let b = rd!(rm, false); let acc = rd!(ra, false);
            let r = match op31 {
                1 => { // SMADDL / SMSUBL (32x32 signed -> 64)
                    let p = (a as i32 as i64).wrapping_mul(b as i32 as i64);
                    if sub { (acc as i64).wrapping_sub(p) as u64 } else { (acc as i64).wrapping_add(p) as u64 }
                }
                2 => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64, // SMULH
                5 => { // UMADDL / UMSUBL
                    let p = (a & 0xFFFF_FFFF).wrapping_mul(b & 0xFFFF_FFFF);
                    if sub { acc.wrapping_sub(p) } else { acc.wrapping_add(p) }
                }
                6 => (((a as u128) * (b as u128)) >> 64) as u64,               // UMULH
                _ => { pc = next; continue; }
            };
            wr!(rd_n, r, false);
            pc = next; continue;
        }
        // UBFM / SBFM: bits 30..29=opc, 100110, N bit22
        if (w & 0x7F00_0000) == 0x5300_0000 || (w & 0x7F00_0000) == 0x1300_0000 {
            let signed = (w >> 30) & 1 == 0;
            let immr = (w >> 16) & 0x3F;
            let imms = (w >> 10) & 0x3F;
            let bits = if sf { 64 } else { 32 };
            let src = rd!(rn, false) & if sf { u64::MAX } else { 0xFFFF_FFFF };
            // extract field [imms:immr] then shift
            let r = if imms >= immr {
                let len = imms - immr + 1;
                let mask = if len == 64 { u64::MAX } else { (1u64 << len) - 1 };
                (src >> immr) & mask
            } else {
                // imms < immr: the element wraps. UBFM is ROR(src,immr) AND wmask
                // where wmask = ROR(Ones(imms+1), immr) over the element size.
                // (This is the LSL alias; masking with an unrotated Ones() is wrong.)
                let len = imms + 1;
                let ones: u64 = if len >= 64 { u64::MAX } else { (1u64 << len) - 1 };
                if sf {
                    src.rotate_right(immr as u32) & ones.rotate_right(immr as u32)
                } else {
                    ((src as u32).rotate_right(immr as u32) & (ones as u32).rotate_right(immr as u32)) as u64
                }
            };
            let r = if signed {
                let len = if imms >= immr { imms - immr + 1 } else { imms + 1 };
                sext(r, len as u32)
            } else { r };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            let _ = bits;
            pc = next; continue;
        }
        // Data-processing (2 source): LSLV/LSRV/ASRV/RORV: 1AC02x00
        if (w & 0x7FE0_F000) == 0x1AC0_2000 {
            let op2 = (w >> 10) & 3;
            let a0 = rd!(rn, false); let b = rd!(rm, false);
            let a = if sf { a0 } else { a0 & 0xFFFF_FFFF };
            let cnt = (b & if sf { 63 } else { 31 }) as u32;
            let r = match op2 {
                0 => a << cnt,
                1 => a >> cnt,
                // W-form ASRV/RORV operate on 32 bits, not the full X register
                2 => if sf { (a as i64 >> cnt) as u64 } else { (a as i32 as i64 >> cnt) as u64 },
                _ => if sf { a.rotate_right(cnt) } else { (a as u32).rotate_right(cnt) as u64 },
            };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            pc = next; continue;
        }
        // Conditional select: CSEL/CSINC/CSINV/CSNEG (mask out op bit30, o2 bit10)
        if (w & 0x3FE0_0800) == 0x1A80_0000 {
            let cond = (w >> 12) & 0xF;
            let op = (w >> 30) & 1;
            let o2 = (w >> 10) & 1;
            let a = rd!(rn, false); let b = rd!(rm, false);
            let taken = cond_holds(cond, nzcv);
            let r = if taken { a } else {
                match (op, o2) {
                    (0, 0) => b,                 // CSEL
                    (0, 1) => b.wrapping_add(1), // CSINC
                    (1, 0) => !b,                // CSINV
                    _ => b.wrapping_neg(),       // CSNEG
                }
            };
            let r = if sf { r } else { r & 0xFFFF_FFFF };
            wr!(rd_n, r, false);
            pc = next; continue;
        }
        // TBZ / TBNZ (bit24 = nz, masked out)
        if (w & 0x7E00_0000) == 0x3600_0000 {
            let b5 = (w >> 31) & 1;
            let b40 = (w >> 19) & 0x1F;
            let bit = (b5 << 5) | b40;
            let nz = (w >> 24) & 1 != 0;
            let imm14 = sext(((w >> 5) & 0x3FFF) as u64, 14).wrapping_mul(4);
            let v = rd!(rd_n, false);
            let set = (v >> bit) & 1 != 0;
            pc = if set == nz { pc.wrapping_add(imm14) } else { next };
            continue;
        }
        // CBZ / CBNZ (bit24 = nz, masked out)
        if (w & 0x7E00_0000) == 0x3400_0000 {
            let nz = (w >> 24) & 1 != 0;
            let imm19 = sext(((w >> 5) & 0x7FFFF) as u64, 19).wrapping_mul(4);
            let v = rd!(rd_n, false);
            let zero = if sf { v == 0 } else { (v & 0xFFFF_FFFF) == 0 };
            pc = if zero != nz { pc.wrapping_add(imm19) } else { next };
            continue;
        }
        // B.cond
        if (w & 0xFF00_0010) == 0x5400_0000 {
            let cond = w & 0xF;
            let imm19 = sext(((w >> 5) & 0x7FFFF) as u64, 19).wrapping_mul(4);
            pc = if cond_holds(cond as u32, nzcv) { pc.wrapping_add(imm19) } else { next };
            continue;
        }
        // B / BL
        if (w & 0x7C00_0000) == 0x1400_0000 {
            let link = (w >> 31) & 1 != 0;
            let imm26 = sext((w & 0x3FF_FFFF) as u64, 26).wrapping_mul(4);
            if link { x[30] = next; }
            pc = pc.wrapping_add(imm26);
            continue;
        }
        // BLR xn = 0xD63F0000 | rn<<5
        if (w & 0xFFFF_FC1F) == 0xD63F_0000 {
            let target = rd!(rn, false);
            x[30] = next;
            call_helper(target, ctx, &mut x);
            pc = next; continue;
        }
        // RET xn = 0xD65F0000 | rn<<5
        if (w & 0xFFFF_FC1F) == 0xD65F_0000 {
            let target = rd!(rn, false);
            if target == SENTINEL { break; }
            pc = target; continue;
        }
        // BR xn = 0xD61F0000 | rn<<5
        if (w & 0xFFFF_FC1F) == 0xD61F_0000 {
            let target = rd!(rn, false);
            pc = target; continue;
        }
        // ---- stage 16: SIMD / FP subset emitted by the SSE backend ----
        // LDR/STR (SIMD&FP, unsigned immediate), V=1
        if (w & 0x3B00_0000) == 0x3900_0000 && (w & (1 << 26)) != 0 {
            let size = (w >> 30) & 3;
            let opc = (w >> 22) & 3;
            let q = (opc >> 1) & 1 != 0;
            let load = opc & 1 != 0;
            let nbytes: u64 = if q { 16 } else { 1 << size };
            let scale: u64 = if q { 16 } else { 1 << size };
            let imm = ((w >> 10) & 0xFFF) as u64 * scale;
            let addr = rd!(rn, true).wrapping_add(imm);
            if load {
                v[rd_n as usize] = unsafe { std::ptr::read_unaligned(addr as *const u128) } & lane_mask(nbytes);
            } else {
                let val = v[rd_n as usize] & lane_mask(nbytes);
                unsafe {
                    if nbytes == 16 { std::ptr::write_unaligned(addr as *mut u128, val); }
                    else if nbytes == 8 { std::ptr::write_unaligned(addr as *mut u64, val as u64); }
                    else if nbytes == 4 { std::ptr::write_unaligned(addr as *mut u32, val as u32); }
                    else { std::ptr::write_unaligned(addr as *mut u8, val as u8); }
                }
            }
            pc = next; continue;
        }
        // DUP Vd.4S/2D, Wn/Xn (broadcast)
        if (w & 0x7F1F_FC00) == 0x4E00_0C00 {
            let imm5 = (w >> 16) & 31;
            let src = rd!(rn, false);
            v[rd_n as usize] = if imm5 == 4 {
                let x = (src as u32) as u128;
                x | (x << 32) | (x << 64) | (x << 96)
            } else {
                let x = src as u128;
                x | (x << 64)
            };
            pc = next; continue;
        }
        // vector bitwise AND/BIC/ORR/EOR (16B)
        if (w & 0x9F00_FC00) == 0x0E00_1C00 {
            let op = (((w >> 29) & 1) << 2) | ((w >> 22) & 3);
            let a = v[rn as usize]; let b = v[rm as usize];
            v[rd_n as usize] = match op { 0 => a & b, 1 => a & !b, 2 => a | b, _ => a ^ b };
            pc = next; continue;
        }
        // INS Vd.lane[0], Vn.lane[0]
        if (w & 0x7F00_FC00) == 0x6E00_0400 {
            let imm5 = (w >> 16) & 31;
            let m = if imm5 == 4 { 0xFFFF_FFFFu128 } else { 0xFFFF_FFFF_FFFF_FFFFu128 };
            v[rd_n as usize] = (v[rd_n as usize] & !m) | (v[rn as usize] & m);
            pc = next; continue;
        }
        // scalar FADD/FSUB/FMUL/FDIV
        if (w & 0x7F20_0C00) == 0x1E20_0800 {
            let single = ((w >> 22) & 3) == 0;
            let opcode = (w >> 12) & 15;
            let a = v[rn as usize]; let b = v[rm as usize];
            v[rd_n as usize] = if single {
                let x = f32::from_bits(a as u32); let y = f32::from_bits(b as u32);
                let z = match opcode { 0 => x * y, 1 => x / y, 2 => x + y, _ => x - y };
                z.to_bits() as u128
            } else {
                let x = f64::from_bits(a as u64); let y = f64::from_bits(b as u64);
                let z = match opcode { 0 => x * y, 1 => x / y, 2 => x + y, _ => x - y };
                z.to_bits() as u128
            };
            pc = next; continue;
        }
        // scalar FSQRT
        if (w & 0x7F3F_FC00) == 0x1E21_C000 {
            let single = ((w >> 22) & 3) == 0;
            let a = v[rn as usize];
            v[rd_n as usize] = if single {
                let y = f32::from_bits(a as u32);
                (if y < 0.0 { 0xFFC0_0000u32 } else { y.sqrt().to_bits() }) as u128
            } else {
                let y = f64::from_bits(a as u64);
                (if y < 0.0 { 0xFFF8_0000_0000_0000u64 } else { y.sqrt().to_bits() }) as u128
            };
            pc = next; continue;
        }
        // packed FP arithmetic (4S / 2D) and FSQRT vector
        if (w & 0x5F00_FC00) == 0x4E00_D400 || (w & 0x5F00_FC00) == 0x4E00_DC00
            || (w & 0x5F00_FC00) == 0x4E00_FC00 || (w & 0x5F00_FC00) == 0x4E00_F800 {
            let base = w & 0x5F00_FC00;
            // for FADD/FSUB the opcode lives in bits 23:22 (bit23 = subtract,
            // bit22 = double); FMUL/FDIV are separate opcode groups
            let double = (w >> 22) & 1 != 0;
            let sub = (w >> 23) & 1 != 0;
            let a = v[rn as usize]; let b = v[rm as usize];
            let mut o = 0u128;
            let (lane, n) = if double { (8u32, 2u32) } else { (4u32, 4u32) };
            for k in 0..n {
                let sh = k * lane * 8;
                let am = (a >> sh) & lane_mask(lane as u64);
                let bm = (b >> sh) & lane_mask(lane as u64);
                let z = if double {
                    let x = f64::from_bits(am as u64); let y = f64::from_bits(bm as u64);
                    let r = match base {
                        0x4E00_D400 => if sub { x - y } else { x + y },
                        0x4E00_DC00 => x * y,
                        0x4E00_FC00 => x / y,
                        _ => if y < 0.0 { f64::from_bits(0xFFF8_0000_0000_0000) } else { y.sqrt() },
                    };
                    r.to_bits() as u128
                } else {
                    let x = f32::from_bits(am as u32); let y = f32::from_bits(bm as u32);
                    let r = match base {
                        0x4E00_D400 => if sub { x - y } else { x + y },
                        0x4E00_DC00 => x * y,
                        0x4E00_FC00 => x / y,
                        _ => if y < 0.0 { f32::from_bits(0xFFC0_0000) } else { y.sqrt() },
                    };
                    r.to_bits() as u128
                };
                o |= (z & lane_mask(lane as u64)) << sh;
            }
            v[rd_n as usize] = o;
            pc = next; continue;
        }
        // SCVTF (signed integer -> FP)
        if (w & 0x7F3F_FC00) == 0x1E22_0000 {
            let single = ((w >> 22) & 3) == 0;
            let src = rd!(rn, false);
            let iv = if sf { src as i64 } else { src as u32 as i32 as i64 };
            v[rd_n as usize] = if single { (iv as f32).to_bits() as u128 } else { (iv as f64).to_bits() as u128 };
            pc = next; continue;
        }
        // FCVTZS (FP -> signed integer, toward zero)
        if (w & 0x7F3F_FC00) == 0x1E38_0000 {
            let single = ((w >> 22) & 3) == 0;
            let a = v[rn as usize];
            let iv = if single { f32::from_bits(a as u32).trunc() as i64 }
                     else { f64::from_bits(a as u64).trunc() as i64 };
            let out = if sf { iv as u64 } else { iv as u32 as u64 };
            wr!(rd_n, out, false);
            pc = next; continue;
        }
        // FCVT S->D
        if (w & 0x7F7F_FC00) == 0x1E22_C000 {
            let x = f32::from_bits(v[rn as usize] as u32) as f64;
            v[rd_n as usize] = x.to_bits() as u128;
            pc = next; continue;
        }
        // FCVT D->S
        if (w & 0x7F7F_FC00) == 0x1E62_4000 {
            let x = f64::from_bits(v[rn as usize] as u64) as f32;
            v[rd_n as usize] = x.to_bits() as u128;
            pc = next; continue;
        }
        // FCMP (scalar): N=less Z=equal-or-unordered C=not-less V=unordered
        if (w & 0x7F20_FC1F) == 0x1E20_2000 {
            let single = ((w >> 22) & 3) == 0;
            let a = v[rn as usize]; let b = v[rm as usize];
            let (lt, eq, un) = if single {
                let x = f32::from_bits(a as u32); let y = f32::from_bits(b as u32);
                (x < y, x == y, x.is_nan() || y.is_nan())
            } else {
                let x = f64::from_bits(a as u64); let y = f64::from_bits(b as u64);
                (x < y, x == y, x.is_nan() || y.is_nan())
            };
            let mut f = 0u32;
            if lt { f |= 1 << 31; }
            if eq || un { f |= 1 << 30; }
            if !lt { f |= 1 << 29; }
            if un { f |= 1 << 28; }
            nzcv = f;
            pc = next; continue;
        }
        // FMOV general -> V low lane (upper zeroed)
        if (w & 0x7F3F_FC00) == 0x1E27_0000 {
            let single = ((w >> 22) & 3) == 0;
            let src = rd!(rn, false);
            v[rd_n as usize] = if single { (src as u32) as u128 } else { src as u128 };
            pc = next; continue;
        }
        // FMOV V low lane -> general
        if (w & 0x7F3F_FC00) == 0x1E26_0000 {
            let single = ((w >> 22) & 3) == 0;
            let a = v[rn as usize];
            let out = if single { (a as u32) as u64 } else { a as u64 };
            wr!(rd_n, out, false);
            pc = next; continue;
        }
        // NOP / unknown: skip
        pc = next;
    }
    retired
}

fn cond_holds(cond: u32, nzcv: u32) -> bool {
    let n = nzcv >> 31 & 1 != 0;
    let z = nzcv >> 30 & 1 != 0;
    let c = nzcv >> 29 & 1 != 0;
    let v = nzcv >> 28 & 1 != 0;
    let base = match (cond >> 1) & 7 {
        0 => z,             // EQ/NE
        1 => c,             // CS/CC
        2 => n,             // MI/PL
        3 => v,             // VS/VC
        4 => c && !z,       // HI/LS
        5 => n == v,        // GE/LT
        6 => n == v && !z,  // GT/LE
        _ => true,          // AL
    };
    if cond & 1 != 0 && cond != 0xF { !base } else { base }
}

/// Invoke a guest-memory helper by matching the target against the JitCtx fn
/// pointers, then calling it with the AAPCS64 argument registers.
fn call_helper(target: u64, ctx: &JitCtx, x: &mut [u64; 31]) {
    let a0 = x[0]; let a1 = x[1]; let a2 = x[2];
    let t = target;
    if t == ctx.load8 as usize as u64 { x[0] = (ctx.load8)(a0 as *mut u8, a1); }
    else if t == ctx.load16 as usize as u64 { x[0] = (ctx.load16)(a0 as *mut u8, a1); }
    else if t == ctx.load32 as usize as u64 { x[0] = (ctx.load32)(a0 as *mut u8, a1); }
    else if t == ctx.load64 as usize as u64 { x[0] = (ctx.load64)(a0 as *mut u8, a1); }
    else if t == ctx.store8 as usize as u64 { (ctx.store8)(a0 as *mut u8, a1, a2); }
    else if t == ctx.store16 as usize as u64 { (ctx.store16)(a0 as *mut u8, a1, a2); }
    else if t == ctx.store32 as usize as u64 { (ctx.store32)(a0 as *mut u8, a1, a2); }
    else if t == ctx.store64 as usize as u64 { (ctx.store64)(a0 as *mut u8, a1, a2); }
    else if t == ctx.load128 as usize as u64 { (ctx.load128)(a0 as *mut u8, a1, a2 as *mut u8); }
    else if t == ctx.store128 as usize as u64 { (ctx.store128)(a0 as *mut u8, a1, a2 as *const u8); }
}

fn lane_mask(nbytes: u64) -> u128 {
    if nbytes >= 16 { u128::MAX } else { (1u128 << (nbytes * 8)) - 1 }
}
