//! MSVC C++ exception handling (stage 13): throw/catch type matching.
//!
//! A C++ `throw` raises Win32 exception code `0xE06D7363` ("msc") with
//! ExceptionInformation = { EH_MAGIC (0x19930520), pExceptionObject, pThrowInfo,
//! imageBase }. The ThrowInfo lists every *catchable* type of the thrown object
//! (the type itself plus its base classes, each with a PMD displacement), so
//! catch matching reduces to comparing the handler's TypeDescriptor name against
//! that pre-expanded set — no class-hierarchy walk is needed at runtime.
//!
//! `__CxxFrameHandler3` FuncInfo (magic 0x19930520) describes the try blocks and
//! their catch handlers. This module parses those tables from guest memory and
//! finds the first matching handler (catch-all, exact type, or base class),
//! honoring const qualifiers and by-reference vs by-value capture.
//!
//! All table pointers in x64 tables are RVAs relative to the module image base.
//! Honest limits: the active try-state is not tracked, so all try blocks of a
//! function are considered; destructor/unwind-map replay is best-effort.

use crate::cpu::Cpu;

pub const EH_MAGIC: u32 = 0x1993_0520;
pub const CXX_EXCEPTION_CODE: u32 = 0xE06D_7363;

// HandlerType.adjectives
pub const HT_IS_CONST: u32 = 0x01;
pub const HT_IS_VOLATILE: u32 = 0x02;
pub const HT_IS_REFERENCE: u32 = 0x08; // catch by reference (store a pointer)

// CatchableType.properties
pub const CT_IS_SIMPLE_TYPE: u32 = 0x01; // memcpy-able, no copy constructor

/// One catchable type of a thrown object (the type or a base subobject).
#[derive(Clone, Debug)]
pub struct CatchableType {
    pub name: String,       // decorated TypeDescriptor name, e.g. ".?AVBase@@"
    pub mdisp: i32,         // displacement into the object for this subobject
    pub size: u32,          // object size (by-value copy length)
    pub properties: u32,
    pub copy_rva: u32,      // copy-constructor RVA (0 = none)
}

/// The thrown object's type set, parsed from a ThrowInfo.
#[derive(Clone, Debug, Default)]
pub struct ThrownInfo {
    pub attributes: u32,    // bit0 = const, bit1 = volatile
    pub types: Vec<CatchableType>,
}

impl ThrownInfo {
    pub fn is_const(&self) -> bool { self.attributes & 1 != 0 }
}

/// A matched catch handler.
#[derive(Clone, Debug)]
pub struct HandlerMatch {
    pub disp: i32,          // catch-object displacement from the frame base
    pub handler_rva: u32,   // catch body RVA
    pub by_ref: bool,
    pub is_const: u32,
    pub type_idx: usize,    // which catchable type matched (usize::MAX = catch-all)
}

fn rva(base: u64, r: u32) -> u64 { base.wrapping_add(r as u64) }

/// Read a NUL-terminated string from guest memory.
fn cstr(cpu: &Cpu, mut a: u64) -> String {
    let mut v = Vec::new();
    for _ in 0..512 {
        let b = cpu.mem.load8(a);
        if b == 0 { break; }
        v.push(b);
        a += 1;
    }
    String::from_utf8_lossy(&v).to_string()
}

/// TypeDescriptor name: x64 header is { pVFTable(8), spare(8) } then the name.
fn type_name(cpu: &Cpu, td: u64) -> String { cstr(cpu, td + 16) }

/// Parse a ThrowInfo (x64 RVA table) into the thrown type set.
pub fn parse_thrown(cpu: &Cpu, throw_info: u64, base: u64) -> ThrownInfo {
    let mut out = ThrownInfo::default();
    if throw_info == 0 { return out; }
    out.attributes = cpu.mem.load32(throw_info);
    let cta_rva = cpu.mem.load32(throw_info + 12);
    if cta_rva == 0 { return out; }
    let cta = rva(base, cta_rva);
    let n = cpu.mem.load32(cta);
    if n > 4096 { return out; }
    for i in 0..n as u64 {
        let ct_rva = cpu.mem.load32(cta + 4 + i * 4);
        if ct_rva == 0 { continue; }
        let ct = rva(base, ct_rva);
        let properties = cpu.mem.load32(ct);
        let td_rva = cpu.mem.load32(ct + 4);
        let mdisp = cpu.mem.load32(ct + 8) as i32;
        let size = cpu.mem.load32(ct + 20);
        let copy_rva = cpu.mem.load32(ct + 24);
        let name = if td_rva != 0 { type_name(cpu, rva(base, td_rva)) } else { String::new() };
        out.types.push(CatchableType { name, mdisp, size, properties, copy_rva });
    }
    out
}

/// True when `handler_data` points at a C++ FuncInfo (magic 0x19930520).
pub fn is_funcinfo(cpu: &Cpu, handler_data: u64) -> bool {
    handler_data != 0 && cpu.mem.load32(handler_data) == EH_MAGIC
}

/// Find the first matching catch handler in a FuncInfo for the thrown type set.
/// `base` is the module image base used to resolve the FuncInfo RVAs.
pub fn find_handler(cpu: &Cpu, base: u64, func_info: u64, thrown: &ThrownInfo) -> Option<HandlerMatch> {
    if !is_funcinfo(cpu, func_info) { return None; }
    let n_try = cpu.mem.load32(func_info + 12);
    let tbm_rva = cpu.mem.load32(func_info + 16);
    if n_try == 0 || n_try > 4096 || tbm_rva == 0 { return None; }
    let tbm = rva(base, tbm_rva);
    for t in 0..n_try as u64 {
        let tb = tbm + t * 20;
        let n_catches = cpu.mem.load32(tb + 12);
        let ha_rva = cpu.mem.load32(tb + 16);
        if n_catches == 0 || n_catches > 4096 || ha_rva == 0 { continue; }
        let ha = rva(base, ha_rva);
        for c in 0..n_catches as u64 {
            let h = ha + c * 20;
            let adjectives = cpu.mem.load32(h);
            let ptype_rva = cpu.mem.load32(h + 4);
            let disp = cpu.mem.load32(h + 8) as i32;
            let handler_rva = cpu.mem.load32(h + 12);
            let by_ref = adjectives & HT_IS_REFERENCE != 0;
            if ptype_rva == 0 {
                // catch(...) matches everything.
                return Some(HandlerMatch { disp, handler_rva, by_ref, is_const: adjectives & HT_IS_CONST, type_idx: usize::MAX });
            }
            let want = type_name(cpu, rva(base, ptype_rva));
            for (idx, ct) in thrown.types.iter().enumerate() {
                if ct.name != want { continue; }
                // A const object cannot bind to a non-const reference handler.
                if by_ref && thrown.is_const() && adjectives & HT_IS_CONST == 0 { continue; }
                return Some(HandlerMatch { disp, handler_rva, by_ref, is_const: adjectives & HT_IS_CONST, type_idx: idx });
            }
        }
    }
    None
}

/// Place the caught object into the catch slot: by-reference stores a pointer to
/// the (sub)object; by-value copies `size` bytes (or invokes the copy ctor).
pub fn place_object(cpu: &mut Cpu, m: &HandlerMatch, thrown: &ThrownInfo, obj: u64, slot: u64) {
    if slot == 0 { return; }
    if m.type_idx == usize::MAX {
        // catch-all: no object to place.
        return;
    }
    let ct = match thrown.types.get(m.type_idx) { Some(c) => c, None => return };
    let src = (obj as i64 + ct.mdisp as i64) as u64;
    if m.by_ref {
        cpu.mem.w64(slot, src);
    } else if ct.copy_rva != 0 {
        // Copy constructor: thiscall(rcx=dest, rdx=src). Best-effort.
        let _ = cpu.call_guest(rva(cpu.image_base, ct.copy_rva), &[slot, src]);
    } else {
        let n = ct.size.min(0x10000) as usize;
        let data = cpu.mem.read(src, n);
        cpu.mem.write(slot, &data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    fn cpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 64;
        c.image_base = 0x1_4000_0000;
        c.mem.map(0x1_4000_0000, 0x10_0000);
        c
    }
    const B: u64 = 0x1_4000_0000;
    fn put_td(c: &mut Cpu, rva: u32, name: &str) {
        let a = B + rva as u64;
        c.mem.w64(a, 0); c.mem.w64(a + 8, 0);
        c.mem.write(a + 16, name.as_bytes());
        c.mem.w8(a + 16 + name.len() as u64, 0);
    }
    // Build a ThrowInfo with the given (name, mdisp, size) catchable types.
    fn build_throw(c: &mut Cpu, attrs: u32, types: &[(&str, i32, u32)]) -> u64 {
        let ti = B + 0x1000;
        let cta = B + 0x1100;
        c.mem.w32(ti, attrs);
        c.mem.w32(ti + 12, 0x1100);
        c.mem.w32(cta, types.len() as u32);
        for (i, (name, mdisp, size)) in types.iter().enumerate() {
            let ct_rva = 0x1200 + i as u32 * 0x40;
            let td_rva = 0x2000 + i as u32 * 0x40;
            put_td(c, td_rva, name);
            let ct = B + ct_rva as u64;
            c.mem.w32(ct, CT_IS_SIMPLE_TYPE);
            c.mem.w32(ct + 4, td_rva);
            c.mem.w32(ct + 8, *mdisp as u32);
            c.mem.w32(ct + 20, *size);
            c.mem.w32(ct + 24, 0);
            c.mem.w32(cta + 4 + i as u64 * 4, ct_rva);
        }
        ti
    }
    // Build a FuncInfo with one try block and the given handlers
    // (ptype_rva_or_0, adjectives, disp, handler_rva).
    fn build_funcinfo(c: &mut Cpu, handlers: &[(u32, u32, i32, u32)]) -> u64 {
        let fi = B + 0x3000;
        let tbm = B + 0x3100;
        let ha = B + 0x3200;
        c.mem.w32(fi, EH_MAGIC);
        c.mem.w32(fi + 12, 1);       // nTryBlocks
        c.mem.w32(fi + 16, 0x3100);  // pTryBlockMap
        c.mem.w32(tbm + 12, handlers.len() as u32);
        c.mem.w32(tbm + 16, 0x3200);
        for (i, (pt, adj, disp, hr)) in handlers.iter().enumerate() {
            let h = ha + i as u64 * 20;
            c.mem.w32(h, *adj);
            c.mem.w32(h + 4, *pt);
            c.mem.w32(h + 8, *disp as u32);
            c.mem.w32(h + 12, *hr);
        }
        fi
    }

    #[test]
    fn exact_type_match() {
        let mut c = cpu();
        let ti = build_throw(&mut c, 0, &[(".?AVMyError@@", 0, 8)]);
        let thrown = parse_thrown(&c, ti, B);
        assert_eq!(thrown.types.len(), 1);
        // handler for the same type (ptype rva 0x2000)
        put_td(&mut c, 0x2000, ".?AVMyError@@");
        let fi = build_funcinfo(&mut c, &[(0x2000, 0, 16, 0x500)]);
        let m = find_handler(&c, B, fi, &thrown).expect("match");
        assert_eq!(m.handler_rva, 0x500);
        assert_eq!(m.disp, 16);
        assert!(!m.by_ref);
        assert_eq!(m.type_idx, 0);
    }

    #[test]
    fn base_class_match_via_catchable_array() {
        let mut c = cpu();
        // Thrown Derived; catchable array includes Base at mdisp 0.
        let ti = build_throw(&mut c, 0, &[(".?AVDerived@@", 0, 12), (".?AVBase@@", 0, 8)]);
        let thrown = parse_thrown(&c, ti, B);
        put_td(&mut c, 0x2000, ".?AVBase@@");
        let fi = build_funcinfo(&mut c, &[(0x2000, HT_IS_REFERENCE, 24, 0x600)]);
        let m = find_handler(&c, B, fi, &thrown).expect("base match");
        assert_eq!(m.handler_rva, 0x600);
        assert!(m.by_ref);
        assert_eq!(m.type_idx, 1);
    }

    #[test]
    fn catch_all_and_no_match() {
        let mut c = cpu();
        let ti = build_throw(&mut c, 0, &[(".?AVFoo@@", 0, 4)]);
        let thrown = parse_thrown(&c, ti, B);
        put_td(&mut c, 0x2000, ".?AVBar@@");
        // First handler wants Bar (no match), second is catch-all.
        let fi = build_funcinfo(&mut c, &[(0x2000, 0, 8, 0x700), (0, 0, 0, 0x800)]);
        let m = find_handler(&c, B, fi, &thrown).expect("catch-all");
        assert_eq!(m.handler_rva, 0x800);
        assert_eq!(m.type_idx, usize::MAX);
        // Only a non-matching typed handler -> None.
        let fi2 = build_funcinfo(&mut c, &[(0x2000, 0, 8, 0x700)]);
        assert!(find_handler(&c, B, fi2, &thrown).is_none());
    }

    #[test]
    fn const_object_rejects_nonconst_reference() {
        let mut c = cpu();
        let ti = build_throw(&mut c, 1, &[(".?AVFoo@@", 0, 4)]); // const
        let thrown = parse_thrown(&c, ti, B);
        assert!(thrown.is_const());
        put_td(&mut c, 0x2000, ".?AVFoo@@");
        // non-const reference handler must not catch a const object
        let fi = build_funcinfo(&mut c, &[(0x2000, HT_IS_REFERENCE, 8, 0x700)]);
        assert!(find_handler(&c, B, fi, &thrown).is_none());
        // const reference handler does
        let fi2 = build_funcinfo(&mut c, &[(0x2000, HT_IS_REFERENCE | HT_IS_CONST, 8, 0x710)]);
        assert!(find_handler(&c, B, fi2, &thrown).is_some());
    }

    #[test]
    fn place_object_by_value_and_by_ref() {
        let mut c = cpu();
        let ti = build_throw(&mut c, 0, &[(".?AVFoo@@", 0, 8)]);
        let thrown = parse_thrown(&c, ti, B);
        let obj = B + 0x5000;
        c.mem.w64(obj, 0xDEAD_BEEF_1234_5678);
        put_td(&mut c, 0x2000, ".?AVFoo@@");
        // by value
        let fi = build_funcinfo(&mut c, &[(0x2000, 0, 0, 0x700)]);
        let m = find_handler(&c, B, fi, &thrown).unwrap();
        let slot = B + 0x6000;
        place_object(&mut c, &m, &thrown, obj, slot);
        assert_eq!(c.mem.r64(slot), 0xDEAD_BEEF_1234_5678);
        // by reference
        let fi2 = build_funcinfo(&mut c, &[(0x2000, HT_IS_REFERENCE, 0, 0x710)]);
        let m2 = find_handler(&c, B, fi2, &thrown).unwrap();
        let slot2 = B + 0x6100;
        place_object(&mut c, &m2, &thrown, obj, slot2);
        assert_eq!(c.mem.r64(slot2), obj);
    }
}
