//! Packed SSE2 / SSSE3 / SSE4.1 for the interpreter (stage 3).
//!
//! Scalar SSE lives in `cpu.rs::sse`; everything packed (PS/PD float lanes,
//! MMX-style integer lanes, SSSE3 shuffles, SSE4.1 blends/rounds/dot-products)
//! is implemented here as an `impl Cpu` extension. Semantics follow the SDM:
//! MIN/MAX return the *second* operand on NaN, CMP uses the 8 predicates,
//! saturating pack/add/sub clamp, and CVT overflow yields the integer
//! indefinite value 0x8000_0000. RCPPS/RSQRTPS compute exact reciprocals
//! (hardware uses a 12-bit approximation; games tolerate the extra precision).

use crate::cpu::{Cpu, Rm, CF, PF, AF, ZF, SF, OF};
use crate::error::Result;

#[inline] fn gl(v: u128, k: usize, bytes: usize) -> u64 {
    let sh = (k * bytes * 8) as u32;
    let m: u128 = if bytes == 8 { u64::MAX as u128 } else { (1u128 << (bytes * 8)) - 1 };
    ((v >> sh) & m) as u64
}
#[inline] fn sl(v: u128, k: usize, bytes: usize, x: u64) -> u128 {
    let sh = (k * bytes * 8) as u32;
    let m: u128 = if bytes == 8 { u64::MAX as u128 } else { (1u128 << (bytes * 8)) - 1 };
    (v & !(m << sh)) | (((x as u128) & m) << sh)
}
#[inline] fn f32l(v: u128, k: usize) -> f32 { f32::from_bits(gl(v, k, 4) as u32) }
#[inline] fn f64l(v: u128, k: usize) -> f64 { f64::from_bits(gl(v, k, 8)) }
#[inline] fn sat_i8(x: i32) -> u64 { x.max(-128).min(127) as u8 as u64 }
#[inline] fn sat_u8(x: i32) -> u64 { x.max(0).min(255) as u64 }
#[inline] fn sat_i16(x: i32) -> u64 { x.max(-32768).min(32767) as u16 as u64 }

/// SSE rounding modes (imm8[1:0]): 0=nearest-even, 1=floor, 2=ceil, 3=trunc.
fn round_f32(x: f32, mode: u8) -> f32 {
    if !x.is_finite() { return x; }
    match mode & 3 {
        1 => x.floor(),
        2 => x.ceil(),
        3 => x.trunc(),
        _ => {
            let t = x.trunc();
            let frac = (x - t).abs();
            if frac > 0.5 { t + if x < 0.0 { -1.0 } else { 1.0 } }
            else if frac < 0.5 { t }
            else if (t as i64) % 2 == 0 { t }
            else { t + if x < 0.0 { -1.0 } else { 1.0 } }
        }
    }
}
fn round_f64(x: f64, mode: u8) -> f64 {
    if !x.is_finite() { return x; }
    match mode & 3 {
        1 => x.floor(),
        2 => x.ceil(),
        3 => x.trunc(),
        _ => {
            let t = x.trunc();
            let frac = (x - t).abs();
            if frac > 0.5 { t + if x < 0.0 { -1.0 } else { 1.0 } }
            else if frac < 0.5 { t }
            else if (t as i64) % 2 == 0 { t }
            else { t + if x < 0.0 { -1.0 } else { 1.0 } }
        }
    }
}
/// f32 -> i32 with the integer-indefinite result on overflow/NaN.
fn cvt_f32_i32(x: f32) -> u64 {
    if x.is_nan() || x >= 2_147_483_648.0 || x < -2_147_483_648.0 { 0x8000_0000 }
    else { x as i32 as u32 as u64 }
}
fn cvt_f64_i32(x: f64) -> u64 {
    if x.is_nan() || x >= 2_147_483_648.0 || x < -2_147_483_648.0 { 0x8000_0000 }
    else { x as i32 as u32 as u64 }
}
fn unpck(a: u128, b: u128, e: usize, high: bool) -> u128 {
    let n = 8 / e;
    let off = if high { n } else { 0 };
    let mut out = 0u128;
    for i in 0..n {
        out = sl(out, 2 * i, e, gl(a, off + i, e));
        out = sl(out, 2 * i + 1, e, gl(b, off + i, e));
    }
    out
}

impl Cpu {
    #[inline] fn xrm(&self, rm: Rm) -> u128 {
        match rm { Rm::Mem(a) => self.mem.load128(a), Rm::Reg(i) => self.xmm[i] }
    }

    /// Packed SSE entry point. Returns Ok(false) when the encoding is not one
    /// we implement (the caller then reports Unsupported).
    pub(crate) fn sse_packed(&mut self, op2: u8, rex: u8, op16: bool, rep: u8) -> Result<bool> {
        let rexw = rex & 8 != 0;
        match op2 {
            0x38 => { if !op16 { return Ok(false); } return self.sse_38(rexw); }
            0x3a => { if !op16 { return Ok(false); } return self.sse_3a(rexw); }

            // ---- moves / shuffles of 64-bit halves ----
            0x12 | 0x16 if rep == 0 || op16 => { // MOVLPS/MOVHLPS, MOVHPS/MOVLHPS
                let (reg, rm) = self.modrm(rex);
                let v = match rm {
                    Rm::Mem(a) => self.mem.r64(a),
                    Rm::Reg(i) => if op2 == 0x12 { gl(self.xmm[i], 1, 8) } else { gl(self.xmm[i], 0, 8) },
                };
                let lane = if op2 == 0x12 { 0 } else { 1 };
                self.xmm[reg] = sl(self.xmm[reg], lane, 8, v);
            }
            0x12 if rep == 0xF3 => { // MOVSLDUP
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 4, gl(b, (i / 2) * 2, 4)); }
                self.xmm[reg] = o;
            }
            0x16 if rep == 0xF3 => { // MOVSHDUP
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 4, gl(b, (i / 2) * 2 + 1, 4)); }
                self.xmm[reg] = o;
            }
            0x12 if rep == 0xF2 => { // MOVDDUP
                let (reg, rm) = self.modrm(rex);
                let v = match rm { Rm::Mem(a) => self.mem.r64(a), Rm::Reg(i) => gl(self.xmm[i], 0, 8) };
                self.xmm[reg] = sl(sl(0, 0, 8, v), 1, 8, v);
            }
            0x13 | 0x17 if rep == 0 || op16 => { // MOVLPS/MOVHPS m64, xmm
                let (reg, rm) = self.modrm(rex);
                let v = gl(self.xmm[reg], if op2 == 0x13 { 0 } else { 1 }, 8);
                match rm { Rm::Mem(a) => self.mem.w64(a, v), Rm::Reg(i) => self.xmm[i] = sl(self.xmm[i], 0, 8, v) }
            }
            0x2b if rep == 0 || op16 => { // MOVNTPS / MOVNTDQ (hint ignored)
                let (reg, rm) = self.modrm(rex);
                if let Rm::Mem(a) = rm { self.mem.store128(a, self.xmm[reg]); }
            }
            0x6f | 0x7f if op16 || rep == 0xF3 => { // MOVDQA / MOVDQU
                let (reg, rm) = self.modrm(rex);
                if op2 == 0x6f { self.xmm[reg] = self.xrm(rm); }
                else { match rm { Rm::Mem(a) => self.mem.store128(a, self.xmm[reg]), Rm::Reg(i) => self.xmm[i] = self.xmm[reg] } }
            }
            0x14 | 0x15 if rep == 0 || op16 => { // UNPCKLPS/UNPCKHPS (+PD)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                self.xmm[reg] = unpck(self.xmm[reg], b, if op16 { 8 } else { 4 }, op2 == 0x15);
            }
            0xc6 if rep == 0 || op16 => { // SHUFPS / SHUFPD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                let a = self.xmm[reg];
                let o = if op16 {
                    sl(sl(0, 0, 8, gl(a, (imm & 1) as usize, 8)), 1, 8, gl(b, ((imm >> 1) & 1) as usize, 8))
                } else {
                    let mut o = 0u128;
                    o = sl(o, 0, 4, gl(a, (imm & 3) as usize, 4));
                    o = sl(o, 1, 4, gl(a, ((imm >> 2) & 3) as usize, 4));
                    o = sl(o, 2, 4, gl(b, ((imm >> 4) & 3) as usize, 4));
                    o = sl(o, 3, 4, gl(b, ((imm >> 6) & 3) as usize, 4));
                    o
                };
                self.xmm[reg] = o;
            }
            0x70 if op16 => { // PSHUFD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 4, gl(b, ((imm >> (2 * i)) & 3) as usize, 4)); }
                self.xmm[reg] = o;
            }
            0x70 if rep == 0xF2 || rep == 0xF3 => { // PSHUFHW / PSHUFLW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                let base = if rep == 0xF2 { 4 } else { 0 };
                let mut o = b; // untouched half passes through from src
                for i in 0..4 { o = sl(o, base + i, 2, gl(b, base + ((imm >> (2 * i)) & 3) as usize, 2)); }
                self.xmm[reg] = o;
            }

            // ---- packed float arithmetic (PS none / PD 66) ----
            0x58 | 0x59 | 0x5c | 0x5e | 0x51 | 0x5d | 0x5f if rep == 0 || op16 => {
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                if op16 {
                    for i in 0..2 {
                        let x = f64l(a, i); let y = f64l(b, i);
                        let z = match op2 {
                            0x58 => x + y, 0x5c => x - y, 0x59 => x * y, 0x5e => x / y,
                            0x51 => if y < 0.0 { f64::from_bits(0xFFF8_0000_0000_0000) } else { y.sqrt() },
                            0x5d => if x < y { x } else { y }, _ => if x > y { x } else { y },
                        };
                        o = sl(o, i, 8, z.to_bits());
                    }
                } else {
                    for i in 0..4 {
                        let x = f32l(a, i); let y = f32l(b, i);
                        let z = match op2 {
                            0x58 => x + y, 0x5c => x - y, 0x59 => x * y, 0x5e => x / y,
                            0x51 => if y < 0.0 { f32::from_bits(0xFFC0_0000) } else { y.sqrt() },
                            0x5d => if x < y { x } else { y }, _ => if x > y { x } else { y },
                        };
                        o = sl(o, i, 4, z.to_bits() as u64);
                    }
                }
                self.xmm[reg] = o;
            }
            0x52 | 0x53 if rep == 0 => { // RSQRTPS / RCPPS (exact approximation)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..4 {
                    let x = f32l(b, i);
                    let z = if op2 == 0x52 { 1.0 / x.sqrt() } else { 1.0 / x };
                    o = sl(o, i, 4, z.to_bits() as u64);
                }
                self.xmm[reg] = o;
            }
            0x54 | 0x55 | 0x56 if rep == 0 || op16 => { // ANDPS/ANDNPS/ORPS (+PD)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                self.xmm[reg] = match op2 { 0x54 => a & b, 0x55 => (!a) & b, _ => a | b };
            }
            0x50 if rep == 0 || op16 => { // MOVMSKPS / MOVMSKPD
                let (reg, rm) = self.modrm(rex);
                if let Rm::Reg(i) = rm {
                    let v = self.xmm[reg];
                    let mut m = 0u64;
                    if op16 { for k in 0..2 { m |= (gl(v, k, 8) >> 63) << k; } }
                    else { for k in 0..4 { m |= ((gl(v, k, 4) >> 31) as u64) << k; } }
                    self.set(i, 4, m);
                }
            }
            0xc2 if rep == 0 || op16 => { // CMPPS / CMPPD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                let a = self.xmm[reg];
                let pred = imm & 7;
                let mut o = 0u128;
                let n = if op16 { 2 } else { 4 };
                let e = if op16 { 8 } else { 4 };
                for i in 0..n {
                    let (x, y) = if op16 { (f64l(a, i), f64l(b, i)) } else { (f32l(a, i) as f64, f32l(b, i) as f64) };
                    let ord = !x.is_nan() && !y.is_nan();
                    let t = match pred {
                        0 => ord && x == y, 1 => ord && x < y, 2 => ord && x <= y, 3 => !ord,
                        4 => !ord || x != y, 5 => !ord || x >= y, 6 => !ord || x > y, _ => ord,
                    };
                    if t { o = sl(o, i, e, u64::MAX); }
                }
                self.xmm[reg] = o;
            }

            // ---- packed conversions ----
            0x5a if rep == 0 && !op16 => { // CVTPS2PD (low 2 floats -> 2 doubles)
                let (reg, rm) = self.modrm(rex);
                let b = match rm { Rm::Mem(a) => self.mem.r64(a) as u128, Rm::Reg(i) => self.xmm[i] };
                let mut o = 0u128;
                for i in 0..2 { o = sl(o, i, 8, (f32l(b, i) as f64).to_bits()); }
                self.xmm[reg] = o;
            }
            0x5a if op16 => { // CVTPD2PS (2 doubles -> low 2 floats, upper zero)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..2 { o = sl(o, i, 4, (f64l(b, i) as f32).to_bits() as u64); }
                self.xmm[reg] = o;
            }
            0x5b if rep == 0 && !op16 => { // CVTDQ2PS
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 4, (gl(b, i, 4) as i32 as f32).to_bits() as u64); }
                self.xmm[reg] = o;
            }
            0x5b if op16 || rep == 0xF3 => { // CVTPS2DQ / CVTTPS2DQ
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..4 {
                    let x = f32l(b, i);
                    let r = if rep == 0xF3 { cvt_f32_i32(x.trunc()) } else { cvt_f32_i32(round_f32(x, 0)) };
                    o = sl(o, i, 4, r);
                }
                self.xmm[reg] = o;
            }
            0xe6 if op16 || rep == 0xF2 => { // CVTTPD2DQ / CVTPD2DQ (upper zero)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut o = 0u128;
                for i in 0..2 {
                    let x = f64l(b, i);
                    let r = if op16 { cvt_f64_i32(x.trunc()) } else { cvt_f64_i32(round_f64(x, 0)) };
                    o = sl(o, i, 4, r);
                }
                self.xmm[reg] = o;
            }
            0xe6 if rep == 0xF3 => { // CVTDQ2PD (low 2 dwords -> 2 doubles)
                let (reg, rm) = self.modrm(rex);
                let b = match rm { Rm::Mem(a) => self.mem.r64(a) as u128, Rm::Reg(i) => self.xmm[i] };
                let mut o = 0u128;
                for i in 0..2 { o = sl(o, i, 8, (gl(b, i, 4) as i32 as f64).to_bits()); }
                self.xmm[reg] = o;
            }

            // ---- packed integer (66) ----
            0x60 | 0x61 | 0x62 | 0x6c if op16 => { // PUNPCKLBW/WD/DQ/QDQ
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let e = match op2 { 0x60 => 1, 0x61 => 2, 0x62 => 4, _ => 8 };
                self.xmm[reg] = unpck(self.xmm[reg], b, e, false);
            }
            0x68 | 0x69 | 0x6a | 0x6d if op16 => { // PUNPCKHBW/WD/DQ/QDQ
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let e = match op2 { 0x68 => 1, 0x69 => 2, 0x6a => 4, _ => 8 };
                self.xmm[reg] = unpck(self.xmm[reg], b, e, true);
            }
            0x63 | 0x67 if op16 => { // PACKSSWB / PACKUSWB
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..8 {
                    let x = gl(a, i, 2) as u16 as i16 as i32;
                    o = sl(o, i, 1, if op2 == 0x63 { sat_i8(x) } else { sat_u8(x) });
                }
                for i in 0..8 {
                    let x = gl(b, i, 2) as u16 as i16 as i32;
                    o = sl(o, 8 + i, 1, if op2 == 0x63 { sat_i8(x) } else { sat_u8(x) });
                }
                self.xmm[reg] = o;
            }
            0x6b if op16 => { // PACKSSDW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 2, sat_i16(gl(a, i, 4) as i32)); }
                for i in 0..4 { o = sl(o, 4 + i, 2, sat_i16(gl(b, i, 4) as i32)); }
                self.xmm[reg] = o;
            }
            0x64 | 0x65 | 0x66 if op16 => { // PCMPGTB/W/D
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = match op2 { 0x64 => 1, 0x65 => 2, _ => 4 };
                let mut o = 0u128;
                for i in 0..16 / e {
                    let (x, y) = (gl(a, i, e), gl(b, i, e));
                    let gt = match e { 1 => (x as u8 as i8) > (y as u8 as i8), 2 => (x as u16 as i16) > (y as u16 as i16), _ => (x as u32 as i32) > (y as u32 as i32) };
                    if gt { o = sl(o, i, e, u64::MAX); }
                }
                self.xmm[reg] = o;
            }
            0x71 | 0x72 | 0x73 if op16 => { // shift groups by imm8
                let (reg, rm) = self.modrm(rex);
                let which = reg & 7;
                let cnt = self.mem.load8(self.rip) as u64; self.rip += 1;
                if let Rm::Reg(i) = rm {
                    let v = self.xmm[i];
                    self.xmm[i] = match (op2, which) {
                        (0x71, 2) => shift_lanes(v, 2, cnt, 0), (0x71, 4) => shift_lanes(v, 2, cnt, 2), (0x71, 6) => shift_lanes(v, 2, cnt, 1),
                        (0x72, 2) => shift_lanes(v, 4, cnt, 0), (0x72, 4) => shift_lanes(v, 4, cnt, 2), (0x72, 6) => shift_lanes(v, 4, cnt, 1),
                        (0x73, 2) => shift_lanes(v, 8, cnt, 0), (0x73, 6) => shift_lanes(v, 8, cnt, 1),
                        (0x73, 3) => byte_shift(v, cnt, false), (0x73, 7) => byte_shift(v, cnt, true),
                        _ => v,
                    };
                }
            }
            0xd1 | 0xd2 | 0xd3 | 0xe1 | 0xe2 | 0xf1 | 0xf2 | 0xf3 if op16 => { // shifts by xmm count
                let (reg, rm) = self.modrm(rex);
                let cnt = gl(self.xrm(rm), 0, 8);
                let (e, dir) = match op2 {
                    0xd1 => (2, 0), 0xd2 => (4, 0), 0xd3 => (8, 0),
                    0xe1 => (2, 2), 0xe2 => (4, 2),
                    _ => (match op2 { 0xf1 => 2, 0xf2 => 4, _ => 8 }, 1),
                };
                self.xmm[reg] = shift_lanes(self.xmm[reg], e, cnt, dir);
            }
            0xfc | 0xfd | 0xfe | 0xd4 if op16 => { // PADDB/W/D/Q
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = match op2 { 0xfc => 1, 0xfd => 2, 0xfe => 4, _ => 8 };
                let mut o = 0u128;
                for i in 0..16 / e { o = sl(o, i, e, gl(a, i, e).wrapping_add(gl(b, i, e))); }
                self.xmm[reg] = o;
            }
            0xf8 | 0xf9 | 0xfa | 0xfb if op16 => { // PSUBB/W/D/Q
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = match op2 { 0xf8 => 1, 0xf9 => 2, 0xfa => 4, _ => 8 };
                let mut o = 0u128;
                for i in 0..16 / e { o = sl(o, i, e, gl(a, i, e).wrapping_sub(gl(b, i, e))); }
                self.xmm[reg] = o;
            }
            0xec | 0xed | 0xe8 | 0xe9 if op16 => { // PADDSB/W, PSUBSB/W
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op2 & 1 == 0 { 1 } else { 2 };
                let sub = op2 == 0xe8 || op2 == 0xe9; // PSUBSB/W; EC/ED are PADD
                let mut o = 0u128;
                for i in 0..16 / e {
                    let (x, y) = (sext_lane(gl(a, i, e), e), sext_lane(gl(b, i, e), e));
                    let r = if sub { x - y } else { x + y };
                    o = sl(o, i, e, if e == 1 { sat_i8(r) } else { sat_i16(r) });
                }
                self.xmm[reg] = o;
            }
            0xdc | 0xdd | 0xd8 | 0xd9 if op16 => { // PADDUSB/W, PSUBUSB/W
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op2 & 1 == 0 { 1 } else { 2 };
                let sub = op2 >= 0xd8 && op2 <= 0xd9;
                let mut o = 0u128;
                for i in 0..16 / e {
                    let (x, y) = (gl(a, i, e) as i32, gl(b, i, e) as i32);
                    let r = if sub { x - y } else { x + y };
                    let max = if e == 1 { 255 } else { 65535 };
                    o = sl(o, i, e, r.max(0).min(max) as u64);
                }
                self.xmm[reg] = o;
            }
            0xd5 if op16 => { // PMULLW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..8 { o = sl(o, i, 2, gl(a, i, 2).wrapping_mul(gl(b, i, 2))); }
                self.xmm[reg] = o;
            }
            0xe5 | 0xe4 if op16 => { // PMULHW / PMULHUW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..8 {
                    let r = if op2 == 0xe5 {
                        ((gl(a, i, 2) as u16 as i16 as i32) * (gl(b, i, 2) as u16 as i16 as i32)) >> 16
                    } else { (((gl(a, i, 2) as u32) * (gl(b, i, 2) as u32)) >> 16) as i32 };
                    o = sl(o, i, 2, r as u16 as u64);
                }
                self.xmm[reg] = o;
            }
            0xf4 if op16 => { // PMULUDQ
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..2 { o = sl(o, i, 8, gl(a, 2 * i, 4) * gl(b, 2 * i, 4)); }
                self.xmm[reg] = o;
            }
            0xf5 if op16 => { // PMADDWD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..4 {
                    let x = (gl(a, 2 * i, 2) as u16 as i16 as i32) * (gl(b, 2 * i, 2) as u16 as i16 as i32)
                          + (gl(a, 2 * i + 1, 2) as u16 as i16 as i32) * (gl(b, 2 * i + 1, 2) as u16 as i16 as i32);
                    o = sl(o, i, 4, x as u32 as u64);
                }
                self.xmm[reg] = o;
            }
            0xd7 if op16 => { // PMOVMSKB
                let (reg, rm) = self.modrm(rex);
                if let Rm::Reg(i) = rm {
                    let v = self.xmm[reg];
                    let mut m = 0u64;
                    for k in 0..16 { m |= (gl(v, k, 1) >> 7) << k; }
                    self.set(i, 4, m);
                }
            }
            0xda | 0xde | 0xea | 0xee if op16 => { // PMINUB/PMAXUB/PMINSW/PMAXSW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op2 == 0xda || op2 == 0xde { 1 } else { 2 };
                let max = op2 == 0xde || op2 == 0xee;
                let signed = op2 >= 0xea;
                let mut o = 0u128;
                for i in 0..16 / e {
                    let (x, y) = (gl(a, i, e), gl(b, i, e));
                    let pick = if signed {
                        let (sx, sy) = (sext_lane(x, e), sext_lane(y, e));
                        if max { sx >= sy } else { sx <= sy }
                    } else if max { x >= y } else { x <= y };
                    o = sl(o, i, e, if pick { x } else { y });
                }
                self.xmm[reg] = o;
            }
            0xe0 | 0xe3 if op16 => { // PAVGB / PAVGW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op2 == 0xe0 { 1 } else { 2 };
                let mut o = 0u128;
                for i in 0..16 / e { o = sl(o, i, e, (gl(a, i, e) + gl(b, i, e) + 1) >> 1); }
                self.xmm[reg] = o;
            }
            0xf6 if op16 => { // PSADBW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut s0 = 0u64; let mut s1 = 0u64;
                for i in 0..8 {
                    let d = (gl(a, i, 1) as i64 - gl(b, i, 1) as i64).abs() as u64;
                    s0 += d;
                    let d2 = (gl(a, 8 + i, 1) as i64 - gl(b, 8 + i, 1) as i64).abs() as u64;
                    s1 += d2;
                }
                self.xmm[reg] = sl(sl(0, 0, 8, s0), 1, 8, s1);
            }
            0xc4 if op16 => { // PINSRW
                let (reg, rm) = self.modrm(rex);
                let v = self.read_rm(rm, 2);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                self.xmm[reg] = sl(self.xmm[reg], (imm & 7) as usize, 2, v);
            }
            0xc5 if op16 => { // PEXTRW
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip); self.rip += 1;
                let v = gl(self.xmm[reg], (imm & 7) as usize, 2);
                match rm { Rm::Reg(i) => self.set(i, 4, v), Rm::Mem(a) => self.mem.w16(a, v as u16) }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    // ---- 66 0F 38 xx: SSSE3 + SSE4.1 ----
    fn sse_38(&mut self, rexw: bool) -> Result<bool> {
        let op3 = self.mem.load8(self.rip); self.rip += 1;
        let rex = if rexw { 8 } else { 0 };
        match op3 {
            0x00 => { // PSHUFB
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..16 {
                    let c = gl(b, i, 1);
                    o = sl(o, i, 1, if c & 0x80 != 0 { 0 } else { gl(a, (c & 0x0F) as usize, 1) });
                }
                self.xmm[reg] = o;
            }
            0x01 | 0x02 | 0x03 => { // PHADDW / PHADDD / PHADDSW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op3 == 0x02 { 4 } else { 2 };
                let n = 16 / e;
                let mut o = 0u128;
                for i in 0..n / 2 {
                    let x = sext_lane(gl(a, 2 * i, e), e) + sext_lane(gl(a, 2 * i + 1, e), e);
                    let y = sext_lane(gl(b, 2 * i, e), e) + sext_lane(gl(b, 2 * i + 1, e), e);
                    let (x, y) = if op3 == 0x03 { (sat_i16(x) as i32, sat_i16(y) as i32) } else { (x, y) };
                    o = sl(o, i, e, x as u64);
                    o = sl(o, n / 2 + i, e, y as u64);
                }
                self.xmm[reg] = o;
            }
            0x04 => { // PMADDUBSW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..8 {
                    let x = (gl(a, 2 * i, 1) as i32) * (gl(b, 2 * i, 1) as u8 as i8 as i32)
                          + (gl(a, 2 * i + 1, 1) as i32) * (gl(b, 2 * i + 1, 1) as u8 as i8 as i32);
                    o = sl(o, i, 2, sat_i16(x));
                }
                self.xmm[reg] = o;
            }
            0x05 | 0x06 | 0x07 => { // PHSUBW / PHSUBD / PHSUBSW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = if op3 == 0x06 { 4 } else { 2 };
                let n = 16 / e;
                let mut o = 0u128;
                for i in 0..n / 2 {
                    let x = sext_lane(gl(a, 2 * i, e), e) - sext_lane(gl(a, 2 * i + 1, e), e);
                    let y = sext_lane(gl(b, 2 * i, e), e) - sext_lane(gl(b, 2 * i + 1, e), e);
                    let (x, y) = if op3 == 0x07 { (sat_i16(x) as i32, sat_i16(y) as i32) } else { (x, y) };
                    o = sl(o, i, e, x as u64);
                    o = sl(o, n / 2 + i, e, y as u64);
                }
                self.xmm[reg] = o;
            }
            0x08 | 0x09 | 0x0a => { // PSIGNB/W/D
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = match op3 { 0x08 => 1, 0x09 => 2, _ => 4 };
                let mut o = 0u128;
                for i in 0..16 / e {
                    let y = sext_lane(gl(b, i, e), e);
                    let x = gl(a, i, e);
                    o = sl(o, i, e, if y < 0 { 0u64.wrapping_sub(x) } else if y == 0 { 0 } else { x });
                }
                self.xmm[reg] = o;
            }
            0x0b => { // PMULHRSW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..8 {
                    let x = (gl(a, i, 2) as u16 as i16 as i32) * (gl(b, i, 2) as u16 as i16 as i32);
                    o = sl(o, i, 2, (((x >> 14) + 1) >> 1) as u16 as u64);
                }
                self.xmm[reg] = o;
            }
            0x1c | 0x1d | 0x1e => { // PABSB/W/D
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let e = match op3 { 0x1c => 1, 0x1d => 2, _ => 4 };
                let mut o = 0u128;
                for i in 0..16 / e { o = sl(o, i, e, sext_lane(gl(b, i, e), e).abs() as u64); }
                self.xmm[reg] = o;
            }
            0x10 => { // PBLENDVB (mask = xmm0 sign bytes)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let m = self.xmm[0];
                let mut o = a;
                for i in 0..16 { if gl(m, i, 1) & 0x80 != 0 { o = sl(o, i, 1, gl(b, i, 1)); } }
                self.xmm[reg] = o;
            }
            0x14 | 0x15 => { // BLENDVPS / BLENDVPD (mask = xmm0 sign per lane)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let m = self.xmm[0];
                let e = if op3 == 0x14 { 4 } else { 8 };
                let mut o = a;
                for i in 0..16 / e { if gl(m, i, e) >> (e * 8 - 1) != 0 { o = sl(o, i, e, gl(b, i, e)); } }
                self.xmm[reg] = o;
            }
            0x17 => { // PTEST
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                self.setflag(ZF, (a & !b) == 0);
                self.setflag(CF, (a & b) == 0);
                self.setflag(OF, false); self.setflag(SF, false); self.setflag(AF, false); self.setflag(PF, false);
            }
            0x20..=0x25 | 0x30..=0x35 => { // PMOVSX** / PMOVZX**
                let (reg, rm) = self.modrm(rex);
                let sign = op3 < 0x30;
                let k = (op3 & 7) as usize; // 0..5
                let (se, de, n) = match k { 0 => (1, 2, 8), 1 => (1, 4, 4), 2 => (1, 8, 2), 3 => (2, 4, 4), 4 => (2, 8, 2), _ => (4, 8, 2) };
                let raw: u128 = match rm {
                    Rm::Mem(a) => {
                        let bytes = se * n;
                        if bytes == 8 { self.mem.r64(a) as u128 } else if bytes == 4 { self.mem.r32(a) as u128 } else { self.mem.r16(a) as u128 }
                    }
                    Rm::Reg(i) => self.xmm[i],
                };
                let mut o = 0u128;
                for i in 0..n {
                    let v = gl(raw, i, se);
                    o = sl(o, i, de, if sign { sext_lane(v, se) as u64 } else { v });
                }
                self.xmm[reg] = o;
            }
            0x28 => { // PMULDQ (signed dwords 0,2 -> qwords)
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..2 {
                    let x = gl(a, 2 * i, 4) as i32 as i64;
                    let y = gl(b, 2 * i, 4) as i32 as i64;
                    o = sl(o, i, 8, (x * y) as u64);
                }
                self.xmm[reg] = o;
            }
            0x29 => { // PCMPEQQ
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..2 { if gl(a, i, 8) == gl(b, i, 8) { o = sl(o, i, 8, u64::MAX); } }
                self.xmm[reg] = o;
            }
            0x2a => { // MOVNTDQA (hint ignored; reg form invalid)
                let (reg, rm) = self.modrm(rex);
                if let Rm::Mem(a) = rm { self.xmm[reg] = self.mem.load128(a); }
            }
            0x38..=0x3f => { // PMINSB/PMINUW/PMINUD/PMINSD/PMAXSB/PMAXUW/PMAXUD/PMAXSD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let e = match op3 & 3 { 0 => 1, 1 => 2, _ => 4 };
                let max = op3 >= 0x3c;
                let signed = matches!(op3, 0x38 | 0x3b | 0x3c | 0x3f); // SB/SD signed; UW/UD unsigned
                let mut o = 0u128;
                for i in 0..16 / e {
                    let (x, y) = (gl(a, i, e), gl(b, i, e));
                    let pick = if signed {
                        let (sx, sy) = (sext_lane(x, e), sext_lane(y, e));
                        if max { sx >= sy } else { sx <= sy }
                    } else if max { x >= y } else { x <= y };
                    o = sl(o, i, e, if pick { x } else { y });
                }
                self.xmm[reg] = o;
            }
            0x40 => { // PMULLD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let a = self.xmm[reg];
                let mut o = 0u128;
                for i in 0..4 { o = sl(o, i, 4, gl(a, i, 4).wrapping_mul(gl(b, i, 4))); }
                self.xmm[reg] = o;
            }
            0x41 => { // PHMINPOSUW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let mut best = u64::MAX; let mut idx = 0u64;
                for i in 0..8 { let v = gl(b, i, 2); if v < best { best = v; idx = i as u64; } }
                self.xmm[reg] = sl(sl(0, 0, 2, best), 1, 2, idx);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    // ---- 66 0F 3A xx: SSSE3 PALIGNR + SSE4.1 blends/rounds/dots/inserts ----
    fn sse_3a(&mut self, rexw: bool) -> Result<bool> {
        let op3 = self.mem.load8(self.rip); self.rip += 1;
        let rex = if rexw { 8 } else { 0 };
        match op3 {
            0x0f => { // PALIGNR
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as usize; self.rip += 1;
                let a = self.xmm[reg];
                // concat = a:b (a high), shift right imm bytes, take low 128
                let mut bytes = [0u8; 32];
                for i in 0..16 { bytes[i] = gl(b, i, 1) as u8; bytes[16 + i] = gl(a, i, 1) as u8; }
                let mut o = 0u128;
                if imm < 32 { for i in 0..16 { o = sl(o, i, 1, bytes[imm + i] as u64); } }
                self.xmm[reg] = o;
            }
            0x08 | 0x09 => { // ROUNDPS / ROUNDPD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let mode = (if imm & 4 != 0 { 0 } else { imm & 3 }) as u8; // MXCSR rc ~ nearest
                let mut o = 0u128;
                if op3 == 0x08 { for i in 0..4 { o = sl(o, i, 4, round_f32(f32l(b, i), mode).to_bits() as u64); } }
                else { for i in 0..2 { o = sl(o, i, 8, round_f64(f64l(b, i), mode).to_bits()); } }
                self.xmm[reg] = o;
            }
            0x0a | 0x0b => { // ROUNDSS / ROUNDSD (upper bits preserved)
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let mode = (if imm & 4 != 0 { 0 } else { imm & 3 }) as u8;
                if op3 == 0x0a {
                    let v = match rm { Rm::Mem(a) => self.mem.r32(a) as u64, Rm::Reg(i) => gl(self.xmm[i], 0, 4) };
                    let r = round_f32(f32::from_bits(v as u32), mode).to_bits() as u64;
                    self.xmm[reg] = sl(self.xmm[reg], 0, 4, r);
                } else {
                    let v = match rm { Rm::Mem(a) => self.mem.r64(a), Rm::Reg(i) => gl(self.xmm[i], 0, 8) };
                    let r = round_f64(f64::from_bits(v), mode).to_bits();
                    self.xmm[reg] = sl(self.xmm[reg], 0, 8, r);
                }
            }
            0x0c | 0x0d => { // BLENDPS / BLENDPD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let a = self.xmm[reg];
                let e = if op3 == 0x0c { 4 } else { 8 };
                let mut o = a;
                for i in 0..16 / e { if imm & (1u32 << i) != 0 { o = sl(o, i, e, gl(b, i, e)); } }
                self.xmm[reg] = o;
            }
            0x0e => { // PBLENDW
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let a = self.xmm[reg];
                let mut o = a;
                for i in 0..8 { if imm & (1u32 << i) != 0 { o = sl(o, i, 2, gl(b, i, 2)); } }
                self.xmm[reg] = o;
            }
            0x14 => { // PEXTRB
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let v = gl(self.xmm[reg], (imm & 15) as usize, 1);
                match rm { Rm::Reg(i) => self.set(i, 4, v), Rm::Mem(a) => self.mem.w8(a, v as u8) }
            }
            0x15 => { // PEXTRW (imm form)
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let v = gl(self.xmm[reg], (imm & 7) as usize, 2);
                match rm { Rm::Reg(i) => self.set(i, 4, v), Rm::Mem(a) => self.mem.w16(a, v as u16) }
            }
            0x16 => { // PEXTRD / PEXTRQ
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let e = if rexw { 8 } else { 4 };
                let v = gl(self.xmm[reg], (imm & if e == 8 { 1 } else { 3 }) as usize, e);
                match rm { Rm::Reg(i) => self.set(i, if e == 8 { 8 } else { 4 }, v), Rm::Mem(a) => { if e == 8 { self.mem.w64(a, v); } else { self.mem.w32(a, v as u32); } } }
            }
            0x17 => { // EXTRACTPS
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let v = gl(self.xmm[reg], (imm & 3) as usize, 4);
                match rm { Rm::Reg(i) => self.set(i, 4, v), Rm::Mem(a) => self.mem.w32(a, v as u32) }
            }
            0x20 => { // PINSRB
                let (reg, rm) = self.modrm(rex);
                let v = self.read_rm(rm, 1);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                self.xmm[reg] = sl(self.xmm[reg], (imm & 15) as usize, 1, v);
            }
            0x21 => { // INSERTPS
                let (reg, rm) = self.modrm(rex);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let cs = ((imm >> 6) & 3) as usize;
                let cd = ((imm >> 4) & 3) as usize;
                let v = match rm { Rm::Mem(a) => self.mem.r32(a) as u64, Rm::Reg(i) => gl(self.xmm[i], cs, 4) };
                let mut o = sl(self.xmm[reg], cd, 4, v);
                for i in 0..4 { if imm & (1u32 << i) != 0 { o = sl(o, i, 4, 0); } }
                self.xmm[reg] = o;
            }
            0x22 => { // PINSRD / PINSRQ
                let (reg, rm) = self.modrm(rex);
                let e = if rexw { 8 } else { 4 };
                let v = self.read_rm(rm, e as u8);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                self.xmm[reg] = sl(self.xmm[reg], (imm & if e == 8 { 1 } else { 3 }) as usize, e, v);
            }
            0x40 => { // DPPS
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let a = self.xmm[reg];
                let mut sum = 0f32;
                for i in 0..4 { if imm & (0x10u32 << i) != 0 { sum += f32l(a, i) * f32l(b, i); } }
                let mut o = 0u128;
                for i in 0..4 { if imm & (1u32 << i) != 0 { o = sl(o, i, 4, sum.to_bits() as u64); } }
                self.xmm[reg] = o;
            }
            0x41 => { // DPPD
                let (reg, rm) = self.modrm(rex);
                let b = self.xrm(rm);
                let imm = self.mem.load8(self.rip) as u32; self.rip += 1;
                let a = self.xmm[reg];
                let mut sum = 0f64;
                for i in 0..2 { if imm & (0x10u32 << i) != 0 { sum += f64l(a, i) * f64l(b, i); } }
                let mut o = 0u128;
                for i in 0..2 { if imm & (1u32 << i) != 0 { o = sl(o, i, 8, sum.to_bits()); } }
                self.xmm[reg] = o;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[inline] fn sext_lane(v: u64, e: usize) -> i32 {
    match e { 1 => v as u8 as i8 as i32, 2 => v as u16 as i16 as i32, _ => v as u32 as i32 }
}

/// Per-lane shift. dir: 0=logical right, 1=left, 2=arithmetic right.
fn shift_lanes(v: u128, e: usize, cnt: u64, dir: u8) -> u128 {
    let bits = (e * 8) as u64;
    let mut o = 0u128;
    for i in 0..16 / e {
        let x = gl(v, i, e);
        let r = if cnt >= bits {
            if dir == 2 { if sext_lane(x, e) < 0 { u64::MAX } else { 0 } } else { 0 }
        } else {
            match dir {
                0 => x >> cnt,
                1 => x << cnt,
                _ => (sext_lane(x, e) as i64 >> cnt) as u64,
            }
        };
        o = sl(o, i, e, r);
    }
    o
}
/// PSLLDQ / PSRLDQ: whole-register byte shift.
fn byte_shift(v: u128, cnt: u64, left: bool) -> u128 {
    if cnt >= 16 { return 0; }
    if left { v << (cnt * 8) } else { v >> (cnt * 8) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RSP};
    use crate::memory::GuestMemory;

    fn cpu_with(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mem.write(0x1000, code);
        c.rip = 0x1000;
        c.r[RSP] = 0x80000;
        c.max_steps = 1000;
        c
    }
    fn set4(c: &mut Cpu, r: usize, v: [u32; 4]) {
        let mut x = 0u128;
        for i in 0..4 { x = sl(x, i, 4, v[i] as u64); }
        c.xmm[r] = x;
    }
    fn get4(c: &Cpu, r: usize) -> [u32; 4] {
        let mut o = [0u32; 4];
        for i in 0..4 { o[i] = gl(c.xmm[r], i, 4) as u32; }
        o
    }
    fn fbits(a: f32, b: f32, c: f32, d: f32) -> [u32; 4] { [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()] }

    #[test]
    fn packed_addps_mulps() {
        let mut c = cpu_with(&[0x0F, 0x58, 0xC1, 0x0F, 0x59, 0xC1, 0xF4]); // addps xmm0,xmm1; mulps
        set4(&mut c, 0, fbits(f32::from_bits(0x3F800000), f32::from_bits(0x40000000), f32::from_bits(0x40400000), f32::from_bits(0x40800000)));
        set4(&mut c, 1, fbits(f32::from_bits(0x41200000), f32::from_bits(0x41A00000), f32::from_bits(0x41F00000), f32::from_bits(0x42200000)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), fbits(f32::from_bits(0x42DC0000), f32::from_bits(0x43DC0000), f32::from_bits(0x44778000), f32::from_bits(0x44DC0000)));
    }

    #[test]
    fn packed_minmax_nan_second_operand() {
        let mut c = cpu_with(&[0x0F, 0x5D, 0xC1, 0xF4]); // minps xmm0,xmm1
        set4(&mut c, 0, fbits(f32::from_bits(0x7FC0_0000), f32::from_bits(0x40A00000), f32::from_bits(0x3F800000), f32::from_bits(0x7FC0_0000)));
        set4(&mut c, 1, fbits(f32::from_bits(0x40E00000), f32::from_bits(0x7FC0_0000), f32::from_bits(0x41100000), f32::from_bits(0x40000000)));
        c.run().unwrap();
        let o = get4(&c, 0);
        assert_eq!(o[0], 0x40E00000u32); // NaN dst -> src
        assert_eq!(o[1], 0x7FC0_0000u32); // NaN src -> src
        assert_eq!(o[2], 0x3F800000u32);
        assert_eq!(o[3], 0x40000000u32);
    }

    #[test]
    fn cmpps_predicates() {
        // cmpps xmm0,xmm1, LT(1)
        let mut c = cpu_with(&[0x0F, 0xC2, 0xC1, 0x01, 0xF4]);
        set4(&mut c, 0, fbits(f32::from_bits(0x3F800000), f32::from_bits(0x40A00000), f32::from_bits(0x7FC0_0000), f32::from_bits(0x40400000)));
        set4(&mut c, 1, fbits(f32::from_bits(0x40000000), f32::from_bits(0x40A00000), f32::from_bits(0x3F800000), f32::from_bits(0x3F800000)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [0xFFFF_FFFF, 0, 0, 0]);
        // UNORD(3)
        let mut c = cpu_with(&[0x0F, 0xC2, 0xC1, 0x03, 0xF4]);
        set4(&mut c, 0, fbits(f32::from_bits(0x3F800000), f32::from_bits(0x7FC0_0000), f32::from_bits(0x40400000), f32::from_bits(0x40800000)));
        set4(&mut c, 1, fbits(f32::from_bits(0x40000000), f32::from_bits(0x40A00000), f32::from_bits(0x3F800000), f32::from_bits(0x3F800000)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [0, 0xFFFF_FFFF, 0, 0]);
    }

    #[test]
    fn shufps_and_pshufd() {
        // shufps xmm0,xmm1, 0b00_01_10_11 = 0x1B -> [a3,a2,b1,b0]
        let mut c = cpu_with(&[0x0F, 0xC6, 0xC1, 0x1B, 0xF4]);
        set4(&mut c, 0, [10, 11, 12, 13]);
        set4(&mut c, 1, [20, 21, 22, 23]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [13, 12, 21, 20]);
        // pshufd xmm0,xmm1, 0b00_01_10_11 -> [b3,b2,b1,b0]
        let mut c = cpu_with(&[0x66, 0x0F, 0x70, 0xC1, 0x1B, 0xF4]);
        set4(&mut c, 1, [20, 21, 22, 23]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [23, 22, 21, 20]);
    }

    #[test]
    fn unpcklps_unpckhps() {
        let mut c = cpu_with(&[0x0F, 0x14, 0xC1, 0xF4]);
        set4(&mut c, 0, [1, 2, 3, 4]);
        set4(&mut c, 1, [5, 6, 7, 8]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [1, 5, 2, 6]);
        let mut c = cpu_with(&[0x0F, 0x15, 0xC1, 0xF4]);
        set4(&mut c, 0, [1, 2, 3, 4]);
        set4(&mut c, 1, [5, 6, 7, 8]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [3, 7, 4, 8]);
    }

    #[test]
    fn packed_saturating_arith() {
        // paddusb xmm0,xmm1 : 250+10 -> 255 ; psubusb: 5-10 -> 0
        let mut c = cpu_with(&[0x66, 0x0F, 0xDC, 0xC1, 0xF4]);
        c.xmm[0] = 250u128 | (5u128 << 8);
        c.xmm[1] = 10u128 | (10u128 << 8);
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 1), 255); // 250+10 saturates
        assert_eq!(gl(c.xmm[0], 1, 1), 15);  // 5+10
        // psubusb: 5-10 -> 0
        let mut c = cpu_with(&[0x66, 0x0F, 0xD8, 0xC1, 0xF4]);
        c.xmm[0] = 5u128; c.xmm[1] = 10u128;
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 1), 0);
        // paddsw: 32767+1 -> 32767 ; -32768-1 -> -32768
        let mut c = cpu_with(&[0x66, 0x0F, 0xED, 0xC1, 0xF4]);
        c.xmm[0] = 32767u128 | (32768u128 << 16);
        c.xmm[1] = 1u128 | (65535u128 << 16); // +1, -1
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 2), 32767);
        assert_eq!(gl(c.xmm[0], 1, 2), 32768);
    }

    #[test]
    fn pmaddwd_and_pmullw() {
        let mut c = cpu_with(&[0x66, 0x0F, 0xF5, 0xC1, 0xF4]);
        c.xmm[0] = 1u128 | (2 << 16) | (3 << 32) | (4 << 48);
        c.xmm[1] = 5u128 | (6 << 16) | (7 << 32) | (8 << 48);
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 4), 17); // 1*5+2*6
        assert_eq!(gl(c.xmm[0], 1, 4), 53); // 3*7+4*8
    }

    #[test]
    fn packssdw_packuswb() {
        // packssdw xmm0,xmm1: 70000 -> 32767, -70000 -> -32768
        let mut c = cpu_with(&[0x66, 0x0F, 0x6B, 0xC1, 0xF4]);
        set4(&mut c, 0, [70000, (-70000i32) as u32, 5, 6]);
        set4(&mut c, 1, [100, 200, 300, 400]);
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 2), 32767);
        assert_eq!(gl(c.xmm[0], 1, 2), 32768);
        assert_eq!(gl(c.xmm[0], 4, 2), 100);
        // packuswb: -5 -> 0, 300 -> 255
        let mut c = cpu_with(&[0x66, 0x0F, 0x67, 0xC1, 0xF4]);
        c.xmm[0] = 65531u128 | (300u128 << 16); // -5, 300
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 1), 0);
        assert_eq!(gl(c.xmm[0], 1, 1), 255);
    }

    #[test]
    fn packed_shifts() {
        // pslld xmm0,4 ; psrad xmm0,2 (sign) ; pslldq xmm0,1
        let mut c = cpu_with(&[0x66, 0x0F, 0x72, 0xF0, 0x04, 0x66, 0x0F, 0x72, 0xE0, 0x02, 0xF4]);
        set4(&mut c, 0, [1, 0x8000_0000, 3, 4]);
        c.run().unwrap();
        let o = get4(&c, 0);
        assert_eq!(o[0], 4);            // 1<<4=16, >>2 = 4
        assert_eq!(o[1], 0);            // 0x80000000<<4 shifts out -> 0, sar 2 = 0
        let mut c = cpu_with(&[0x66, 0x0F, 0x73, 0xF8, 0x01, 0xF4]); // pslldq xmm0,1
        set4(&mut c, 0, [0x11223344, 0, 0, 0]);
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 1, 1), 0x44); // bytes shifted up one
        assert_eq!(gl(c.xmm[0], 0, 1), 0);
    }

    #[test]
    fn pshufb_ssse3() {
        // reverse bytes + zero the top byte
        let mut c = cpu_with(&[0x66, 0x0F, 0x38, 0x00, 0xC1, 0xF4]);
        let mut a = 0u128; let mut m = 0u128;
        for i in 0..16 { a = sl(a, i, 1, (i + 1) as u64); m = sl(m, i, 1, if i == 15 { 0x80 } else { (15 - i) as u64 }); }
        c.xmm[0] = a; c.xmm[1] = m;
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 1), 16);
        assert_eq!(gl(c.xmm[0], 14, 1), 2);
        assert_eq!(gl(c.xmm[0], 15, 1), 0);
    }

    #[test]
    fn palignr_ssse3() {
        let mut c = cpu_with(&[0x66, 0x0F, 0x3A, 0x0F, 0xC1, 0x04, 0xF4]);
        let mut a = 0u128; let mut b = 0u128;
        for i in 0..16 { a = sl(a, i, 1, (16 + i) as u64); b = sl(b, i, 1, i as u64); }
        c.xmm[0] = a; c.xmm[1] = b;
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 1), 4);  // b[4]
        assert_eq!(gl(c.xmm[0], 12, 1), 16); // a[0]
        assert_eq!(gl(c.xmm[0], 15, 1), 19); // a[3]
    }

    #[test]
    fn ptest_sse41_flags() {
        // PTEST xmm0,xmm1: a&b==0 -> CF=1 ; a&!b==0 -> ZF=1
        let mut c = cpu_with(&[0x66, 0x0F, 0x38, 0x17, 0xC1, 0xF4]);
        c.xmm[0] = 0xF0u128; c.xmm[1] = 0x0Fu128;
        c.run().unwrap();
        assert!(c.flags & CF != 0);   // disjoint
        assert!(c.flags & ZF == 0);   // a has bits outside b
        let mut c = cpu_with(&[0x66, 0x0F, 0x38, 0x17, 0xC1, 0xF4]);
        c.xmm[0] = 0x0Fu128; c.xmm[1] = 0xFFu128;
        c.run().unwrap();
        assert!(c.flags & ZF != 0);   // a subset of b
        assert!(c.flags & CF == 0);
    }

    #[test]
    fn blendps_dpps_sse41() {
        // blendps xmm0,xmm1, 0b0101 -> lanes 0,2 from src
        let mut c = cpu_with(&[0x66, 0x0F, 0x3A, 0x0C, 0xC1, 0x05, 0xF4]);
        set4(&mut c, 0, [1, 2, 3, 4]);
        set4(&mut c, 1, [10, 20, 30, 40]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [10, 2, 30, 4]);
        // dpps xmm0,xmm1, 0xF1 -> full dot into lane0
        let mut c = cpu_with(&[0x66, 0x0F, 0x3A, 0x40, 0xC1, 0xF1, 0xF4]);
        set4(&mut c, 0, fbits(f32::from_bits(0x3F800000), f32::from_bits(0x40000000), f32::from_bits(0x40400000), f32::from_bits(0x40800000)));
        set4(&mut c, 1, fbits(f32::from_bits(0x40A00000), f32::from_bits(0x40C00000), f32::from_bits(0x40E00000), f32::from_bits(0x41000000)));
        c.run().unwrap();
        let o = get4(&c, 0);
        assert_eq!(o[0], 0x428C0000u32); // 5+12+21+32
        assert_eq!(o[1], 0);
    }

    #[test]
    fn roundps_modes_sse41() {
        let mut c = cpu_with(&[0x66, 0x0F, 0x3A, 0x08, 0xC1, 0x00, 0xF4]); // nearest-even
        set4(&mut c, 1, fbits(f32::from_bits(0x3FC00000), f32::from_bits(0x40200000), -f32::from_bits(0x3FC00000), f32::from_bits(0x4019999A)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), fbits(f32::from_bits(0x40000000), f32::from_bits(0x40000000), -f32::from_bits(0x40000000), f32::from_bits(0x40000000)));
        let mut c = cpu_with(&[0x66, 0x0F, 0x3A, 0x08, 0xC1, 0x03, 0xF4]); // trunc
        set4(&mut c, 1, fbits(f32::from_bits(0x3FF33333), -f32::from_bits(0x3FF33333), f32::from_bits(0x40200000), -f32::from_bits(0x40200000)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), fbits(f32::from_bits(0x3F800000), -f32::from_bits(0x3F800000), f32::from_bits(0x40000000), -f32::from_bits(0x40000000)));
    }

    #[test]
    fn pmovsx_pmovzx_sse41() {
        // pmovsxbd xmm0,xmm1: low 4 bytes sign-extend to dwords
        let mut c = cpu_with(&[0x66, 0x0F, 0x38, 0x21, 0xC1, 0xF4]);
        c.xmm[1] = 0xFFu128 | (0x7F << 8) | (0x80 << 16) | (0x01 << 24);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [0xFFFF_FFFF, 0x7F, 0xFFFF_FF80, 1]);
        // pmovzxbd
        let mut c = cpu_with(&[0x66, 0x0F, 0x38, 0x31, 0xC1, 0xF4]);
        c.xmm[1] = 0xFFu128;
        c.run().unwrap();
        assert_eq!(get4(&c, 0)[0], 0xFF);
    }

    #[test]
    fn cvtps2dq_cvtdq2ps() {
        let mut c = cpu_with(&[0x66, 0x0F, 0x5B, 0xC1, 0xF4]); // cvtps2dq (nearest)
        set4(&mut c, 1, fbits(f32::from_bits(0x3FC00000), -f32::from_bits(0x40200000), f32::from_bits(0x406CCCCD), f32::from_bits(0x7149F2CA)));
        c.run().unwrap();
        assert_eq!(get4(&c, 0), [2, (-2i32) as u32, 4, 0x8000_0000]);
        let mut c = cpu_with(&[0x0F, 0x5B, 0xC1, 0xF4]); // cvtdq2ps
        set4(&mut c, 1, [1, (-2i32) as u32, 3, 4]);
        c.run().unwrap();
        assert_eq!(get4(&c, 0), fbits(f32::from_bits(0x3F800000), -f32::from_bits(0x40000000), f32::from_bits(0x40400000), f32::from_bits(0x40800000)));
    }

    #[test]
    fn pcmpeq_pmovmskb_psadbw() {
        let mut c = cpu_with(&[0x66, 0x0F, 0x74, 0xC1, 0x66, 0x0F, 0xD7, 0xC0, 0xF4]); // pcmpeqb; pmovmskb eax,xmm0
        c.xmm[0] = 0x0102_0304_0506_0708u128;
        c.xmm[1] = 0x0102_FF04_0506_FF08u128;
        c.run().unwrap();
        // equal bytes -> 0xFF lanes; mask bits at those byte positions
        let m = c.r[0];
        // equal bytes: 0,2,3,4,6,7 and all-zero upper 8..15 -> bits 1,5 clear
        assert_eq!(m & 0xFFFF, 0xFFDD);
        // psadbw
        let mut c = cpu_with(&[0x66, 0x0F, 0xF6, 0xC1, 0xF4]);
        c.xmm[0] = 0x0101_0101_0101_0101u128;
        c.xmm[1] = 0x0202_0202_0202_0202u128;
        c.run().unwrap();
        assert_eq!(gl(c.xmm[0], 0, 8), 8); // 8 bytes diff 1
    }
}
