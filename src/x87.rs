//! x87 FPU — the legacy floating-point stack (ST(0)..ST(7)).
//!
//! Darksiders II and most 32-bit Windows games do their scalar math on the x87
//! stack (FLD/FADD/FMUL/FILD/FISTP/FCOM/…), not on SSE. This module implements
//! the register stack, control/status/tag words, rounding control, and the
//! compare→condition-code mapping. The instruction *decode/dispatch* lives in
//! `cpu.rs` (it needs ModRM + guest memory); this file holds the state and the
//! pure helpers so the math stays testable in isolation.
//!
//! Precision note: registers are modelled as `f64` (not the hardware's 80-bit
//! extended). This is exact for the 32/64-bit loads/stores games use and for
//! integer conversions; only code that deliberately exploits 80-bit precision
//! would see a difference. m80 load/store converts through `f64`.

/// Round-to-nearest, ties-to-even (the default x87 rounding mode).
fn round_nearest_even(v: f64) -> f64 {
    if !v.is_finite() { return v; }
    let floor = v.floor();
    let diff = v - floor;
    if diff < 0.5 { floor }
    else if diff > 0.5 { floor + 1.0 }
    else if (floor as i64) & 1 == 0 { floor }
    else { floor + 1.0 }
}

#[derive(Clone)]
pub struct X87 {
    /// Physical registers; ST(i) = st[(TOP + i) & 7].
    pub st: [f64; 8],
    /// Status word: TOP in bits 11..13, C0/C1/C2/C3 condition codes.
    pub sw: u16,
    /// Control word: rounding (bits 10..11), precision, exception masks.
    pub cw: u16,
    /// Tag word: 2 bits per physical register (0 valid,1 zero,2 special,3 empty).
    pub tw: u16,
    /// Last instruction opcode / pointers (for FNSAVE/FRSTOR fidelity).
    pub fop: u16,
    pub fip: u64,
    pub fdp: u64,
}

impl X87 {
    pub fn new() -> X87 {
        X87 { st: [0.0; 8], sw: 0, cw: 0x037F, tw: 0xFFFF, fop: 0, fip: 0, fdp: 0 }
    }

    #[inline] pub fn top(&self) -> usize { ((self.sw >> 11) & 7) as usize }
    #[inline] pub fn set_top(&mut self, t: usize) {
        self.sw = (self.sw & !0x3800) | (((t as u16) & 7) << 11);
    }
    #[inline] pub fn st(&self, i: usize) -> f64 { self.st[(self.top() + i) & 7] }
    #[inline] pub fn set_st(&mut self, i: usize, v: f64) {
        let p = (self.top() + i) & 7; self.st[p] = v; self.tag(p, v);
    }
    #[inline] pub fn push(&mut self, v: f64) {
        let t = (self.top() + 7) & 7; self.set_top(t); self.st[t] = v; self.tag(t, v);
    }
    #[inline] pub fn pop(&mut self) {
        let t = self.top(); self.tw |= 3 << (t * 2); self.set_top((t + 1) & 7);
    }
    #[inline] pub fn free(&mut self, i: usize) {
        let p = (self.top() + i) & 7; self.tw |= 3 << (p * 2);
    }
    fn tag(&mut self, p: usize, v: f64) {
        let t: u16 = if v == 0.0 { 1 } else if v.is_nan() || v.is_infinite() { 2 } else { 0 };
        self.tw = (self.tw & !(3 << (p * 2))) | (t << (p * 2));
    }
    pub fn init(&mut self) {
        self.sw = 0; self.cw = 0x037F; self.tw = 0xFFFF; self.st = [0.0; 8];
        self.fop = 0; self.fip = 0; self.fdp = 0;
    }

    /// Rounding control (0=nearest-even, 1=down, 2=up, 3=toward-zero).
    #[inline] pub fn rc(&self) -> u8 { ((self.cw >> 10) & 3) as u8 }
    pub fn round_int(&self, v: f64) -> f64 {
        match self.rc() {
            1 => v.floor(),
            2 => v.ceil(),
            3 => v.trunc(),
            _ => round_nearest_even(v),
        }
    }

    // ---- condition codes ----
    /// Set C3/C2/C0 from an ordering (1 = greater, -1 = less, 0 = equal, 2 = unordered).
    pub fn set_cc(&mut self, ord: i8) {
        let (c3, c2, c0) = match ord {
            1 => (false, false, false),   // ST0 > src
            -1 => (false, false, true),   // ST0 < src
            0 => (true, false, false),    // ST0 = src
            _ => (true, true, true),      // unordered
        };
        self.sw &= !0x4500; // clear C3(0x4000) C2(0x400) C0(0x100)
        if c3 { self.sw |= 0x4000; }
        if c2 { self.sw |= 0x0400; }
        if c0 { self.sw |= 0x0100; }
    }
    pub fn order(a: f64, b: f64) -> i8 {
        if a.is_nan() || b.is_nan() { 2 }
        else if a > b { 1 }
        else if a < b { -1 }
        else { 0 }
    }

    /// FXAM: classify ST(0) into C0/C1/C2/C3.
    pub fn fxam(&mut self) {
        let v = self.st(0);
        let p = (self.top()) & 7;
        let empty = (self.tw >> (p * 2)) & 3 == 3;
        let sign = v.is_sign_negative();
        let (c3, c2, c0) = if empty { (false, false, true) }       // empty: 001
            else if v.is_nan() { (false, false, true) }            // NaN: 001 (with C0)
            else if v.is_infinite() { (false, true, true) }        // inf: 011
            else if v == 0.0 { (true, false, false) }              // zero: 100
            else { (true, false, true) };                          // normal: 101
        self.sw &= !0x4700;
        if c3 { self.sw |= 0x4000; }
        if c2 { self.sw |= 0x0400; }
        if sign { self.sw |= 0x0200; } // C1 = sign
        if c0 { self.sw |= 0x0100; }
    }
}

// ---- 80-bit extended <-> f64 (approximate; used by FLD/FSTP m80, FNSAVE) ----

/// Read an 80-bit extended-precision value from 10 little-endian bytes.
pub fn m80_to_f64(b: &[u8]) -> f64 {
    if b.len() < 10 { return 0.0; }
    let mant = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let se = u16::from_le_bytes([b[8], b[9]]);
    let sign = if se & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (se & 0x7FFF) as i32;
    if exp == 0 && mant == 0 { return sign * 0.0; }
    if exp == 0x7FFF {
        return if mant & 0x7FFF_FFFF_FFFF_FFFF == 0 { sign * f64::INFINITY } else { f64::NAN };
    }
    // value = mant * 2^(exp - 16383 - 63)
    let m = mant as f64;
    let e = exp - 16383 - 63;
    sign * m * pow2(e)
}

/// Write an f64 as an 80-bit extended-precision value (10 little-endian bytes).
pub fn f64_to_m80(v: f64, out: &mut [u8]) {
    if out.len() < 10 { return; }
    let sign: u16 = if v.is_sign_negative() { 0x8000 } else { 0 };
    if v.is_nan() {
        out[..8].copy_from_slice(&0xC000_0000_0000_0000u64.to_le_bytes());
        out[8..10].copy_from_slice(&(sign | 0x7FFF).to_le_bytes()); return;
    }
    if v.is_infinite() {
        out[..8].copy_from_slice(&0x8000_0000_0000_0000u64.to_le_bytes());
        out[8..10].copy_from_slice(&(sign | 0x7FFF).to_le_bytes()); return;
    }
    let a = v.abs();
    if a == 0.0 {
        out[..8].copy_from_slice(&0u64.to_le_bytes());
        out[8..10].copy_from_slice(&sign.to_le_bytes()); return;
    }
    // frexp-style: a = mant * 2^exp with mant in [0.5, 1)
    let bits = a.to_bits();
    let be = ((bits >> 52) & 0x7FF) as i32;
    let (mant_frac, e) = if be == 0 {
        // subnormal: normalize
        let mut m = (bits & 0x000F_FFFF_FFFF_FFFF) as f64;
        let mut ee = -1022 - 52;
        // scale up
        m *= 2f64.powi(52); ee -= 52;
        (m, ee)
    } else {
        let frac = (bits & 0x000F_FFFF_FFFF_FFFF) as f64;
        let m = frac + 2f64.powi(52); // 1.fraction * 2^52, integer bit set
        (m, be - 1023 - 52)
    };
    // m is the 64-bit integer significand (bit 63 set for normals), value = m * 2^e
    let mant = mant_frac as u64;
    let exp = (e + 63 + 16383) as u16;
    out[..8].copy_from_slice(&mant.to_le_bytes());
    out[8..10].copy_from_slice(&(sign | (exp & 0x7FFF)).to_le_bytes());
}

/// 2^e for integer e (avoids requiring f64::exp2 on older toolchains).
fn pow2(e: i32) -> f64 { 2f64.powi(e) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_push_pop_top() {
        let mut f = X87::new();
        assert_eq!(f.top(), 0);
        f.push(1.0); f.push(2.0); f.push(3.0);
        assert_eq!(f.st(0), 3.0);
        assert_eq!(f.st(1), 2.0);
        assert_eq!(f.st(2), 1.0);
        assert_eq!(f.top(), 5);
        f.pop();
        assert_eq!(f.st(0), 2.0);
        assert_eq!(f.top(), 6);
    }

    #[test]
    fn rounding_modes() {
        let mut f = X87::new();
        f.cw = 0x037F; // RC=0 nearest-even
        assert_eq!(f.round_int(2.5), 2.0);
        assert_eq!(f.round_int(3.5), 4.0);
        assert_eq!(f.round_int(-2.5), -2.0);
        f.cw = (0x037F & !0x0C00) | (3 << 10); // RC=3 truncate
        assert_eq!(f.round_int(2.9), 2.0);
        assert_eq!(f.round_int(-2.9), -2.0);
        f.cw = (0x037F & !0x0C00) | (1 << 10); // RC=1 down
        assert_eq!(f.round_int(-2.1), -3.0);
        f.cw = (0x037F & !0x0C00) | (2 << 10); // RC=2 up
        assert_eq!(f.round_int(2.1), 3.0);
    }

    #[test]
    fn compare_codes() {
        let mut f = X87::new();
        f.set_cc(X87::order(3.0, 2.0)); // greater
        assert_eq!(f.sw & 0x4500, 0);
        f.set_cc(X87::order(1.0, 2.0)); // less -> C0
        assert_eq!(f.sw & 0x0100, 0x0100);
        f.set_cc(X87::order(2.0, 2.0)); // equal -> C3
        assert_eq!(f.sw & 0x4000, 0x4000);
        f.set_cc(X87::order(f64::NAN, 2.0)); // unordered -> C3 C2 C0
        assert_eq!(f.sw & 0x4500, 0x4500);
    }

    #[test]
    fn m80_roundtrip() {
        for v in [1.0f64, -2.5, 3.14159265358979, 1024.0, 0.001, 1e100, -1e-100] {
            let mut b = [0u8; 10];
            f64_to_m80(v, &mut b);
            let back = m80_to_f64(&b);
            assert!((back - v).abs() / v.abs().max(1e-300) < 1e-12, "v={v} back={back}");
        }
        let mut b = [0u8; 10];
        f64_to_m80(0.0, &mut b);
        assert_eq!(m80_to_f64(&b), 0.0);
    }
}
