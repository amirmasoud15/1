//! x64 table-based SEH (stage 9): .pdata / .xdata unwinding.
//!
//! 64-bit Windows replaces the FS:[0] registration chain with static tables:
//! every non-leaf function has a RUNTIME_FUNCTION {BeginAddress, EndAddress,
//! UnwindInfoAddress} in .pdata; the UNWIND_INFO in .xdata lists prolog
//! operations (pushes, stack allocs, frame pointer, saved registers) plus an
//! optional language handler (MSVC's __C_specific_handler / __CxxFrameHandler).
//!
//! We implement RtlLookupFunctionEntry / RtlVirtualUnwind semantics natively,
//! then a two-pass RtlDispatchException: pass 1 walks frames calling scope
//! filters until one returns EXCEPTION_EXECUTE_HANDLER; pass 2 unwinds again
//! running __finally blocks, then resumes at the __except body. The MSVC
//! language handlers are *emulated* from their SCOPE_TABLE handler data —
//! we never execute CRT handler assembly. C++ EH (FuncInfo magic 0x19930520)
//! is recognized; functions without try blocks unwind cleanly, full C++
//! catch matching is a later stage.

use crate::cpu::{Cpu, RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI};

pub const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const EXCEPTION_EXECUTE_HANDLER: u64 = 1;
pub const EXCEPTION_CONTINUE_SEARCH: u64 = 0;
#[allow(dead_code)]
pub const EXCEPTION_CONTINUE_EXECUTION: u64 = 0xFFFF_FFFF_FFFF_FFFF;
const EXCEPTION_UNWINDING: u32 = 0x2;
const EXCEPTION_TARGET_UNWIND: u32 = 0x8;
const EXCEPTION_COLLIDED_UNWIND: u32 = 0x10;

/// One registered RUNTIME_FUNCTION array: RVAs relative to `base`.
#[derive(Clone)]
pub struct FuncTable {
    pub base: u64,
    pub entries: Vec<(u32, u32, u32)>,
    /// Guest VA of the RUNTIME_FUNCTION array (RtlAddFunctionTable), 0 = .pdata.
    pub va: u64,
}

/// x64 CONTEXT offsets (winnt.h, AMD64).
pub const CTX_FLAGS: u64 = 0x30;
pub const CTX_RAX: u64 = 0x78;
pub const CTX_RCX: u64 = 0x80;
pub const CTX_RDX: u64 = 0x88;
pub const CTX_RBX: u64 = 0x90;
pub const CTX_RSP: u64 = 0x98;
pub const CTX_RBP: u64 = 0xA0;
pub const CTX_RSI: u64 = 0xA8;
pub const CTX_RDI: u64 = 0xB0;
pub const CTX_R8: u64 = 0xB8;
pub const CTX_RIP: u64 = 0xF8;
pub const CTX_SIZE: u64 = 0x4D0;
pub const CONTEXT_AMD64_FULL: u32 = 0x1000_0B;

const REG_OFF: [u64; 16] = [
    CTX_RAX, CTX_RCX, CTX_RDX, CTX_RBX, CTX_RSP, CTX_RBP, CTX_RSI, CTX_RDI,
    CTX_R8, CTX_R8 + 8, CTX_R8 + 16, CTX_R8 + 24, CTX_R8 + 32, CTX_R8 + 40,
    CTX_R8 + 48, CTX_R8 + 56,
];

/// Snapshot the live CPU into an x64 CONTEXT at guest address `ctx`.
pub fn build_context64(cpu: &Cpu, ctx: u64) {
    for k in 0..(CTX_SIZE / 8) { cpu.mem.w64(ctx + k * 8, 0); }
    cpu.mem.w32(ctx + CTX_FLAGS, CONTEXT_AMD64_FULL);
    cpu.mem.w32(ctx + 0x34, cpu.mxcsr);
    cpu.mem.w16(ctx + 0x38, 0x33); // SegCs
    cpu.mem.w16(ctx + 0x3A, 0x2B); // SegDs
    cpu.mem.w16(ctx + 0x3C, 0x2B); // SegEs
    cpu.mem.w16(ctx + 0x3E, 0x53); // SegFs
    cpu.mem.w16(ctx + 0x40, 0x2B); // SegGs
    cpu.mem.w16(ctx + 0x42, 0x2B); // SegSs
    cpu.mem.w32(ctx + 0x44, cpu.flags as u32);
    for i in 0..16 { cpu.mem.w64(ctx + REG_OFF[i], cpu.r[i]); }
    cpu.mem.w64(ctx + CTX_RIP, cpu.rip);
    for i in 0..16 {
        cpu.mem.w64(ctx + 0x100 + i as u64 * 16, cpu.xmm[i] as u64);
        cpu.mem.w64(ctx + 0x108 + i as u64 * 16, (cpu.xmm[i] >> 64) as u64);
    }
}

/// Load an x64 CONTEXT back into the live CPU (resume via redirect_rip).
pub fn restore_context64(cpu: &mut Cpu, ctx: u64) {
    for i in 0..16 { cpu.r[i] = cpu.mem.r64(ctx + REG_OFF[i]); }
    cpu.flags = cpu.mem.r32(ctx + 0x44) as u64;
    cpu.mxcsr = cpu.mem.r32(ctx + 0x34);
    for i in 0..16 {
        let lo = cpu.mem.r64(ctx + 0x100 + i as u64 * 16) as u128;
        let hi = cpu.mem.r64(ctx + 0x108 + i as u64 * 16) as u128;
        cpu.xmm[i] = lo | (hi << 64);
    }
    let rip = cpu.mem.r64(ctx + CTX_RIP);
    cpu.redirect_rip = Some(rip);
}

/// RtlLookupFunctionEntry: find the RUNTIME_FUNCTION covering `pc`.
/// Returns (table base, begin, end, unwind-info RVA).
pub fn lookup(cpu: &Cpu, pc: u64) -> Option<(u64, u32, u32, u32)> {
    for t in &cpu.func_tables {
        if pc < t.base { continue; }
        let rva = (pc - t.base) as u64;
        if rva > 0xFFFF_FFFF { continue; }
        for &(b, e, u) in &t.entries {
            if (rva as u32) >= b && (rva as u32) < e {
                return Some((t.base, b, e, u));
            }
        }
    }
    None
}

/// Register a module's .pdata (called by the loader).
pub fn register_table(cpu: &mut Cpu, base: u64, entries: &[(u32, u32, u32)]) {
    if entries.is_empty() { return; }
    cpu.func_tables.push(FuncTable { base, entries: entries.to_vec(), va: 0 });
}

/// One decoded UNWIND_INFO.
struct UnwindInfo {
    flags: u8,
    prolog_size: u8,
    frame_reg: u8,
    frame_off: u64,
    codes: Vec<(u8, u8, u8)>, // (offset, op, info)
    handler: u64,             // language handler VA (0 = none)
    handler_data: u64,        // HandlerData VA (SCOPE_TABLE / FuncInfo)
}

fn decode_unwind(cpu: &Cpu, base: u64, info_rva: u32) -> UnwindInfo {
    let mut ui = UnwindInfo {
        flags: 0, prolog_size: 0, frame_reg: 0, frame_off: 0,
        codes: Vec::new(), handler: 0, handler_data: 0,
    };
    let a = base + info_rva as u64;
    let b0 = cpu.mem.r8(a);
    ui.flags = (b0 >> 3) & 0x1F;
    ui.prolog_size = cpu.mem.r8(a + 1);
    let count = cpu.mem.r8(a + 2) as usize;
    let b3 = cpu.mem.r8(a + 3);
    ui.frame_reg = b3 & 0xF;
    ui.frame_off = ((b3 >> 4) as u64) * 16;
    let mut slots: Vec<u16> = Vec::with_capacity(count);
    for i in 0..count.min(256) {
        slots.push(cpu.mem.r16(a + 4 + i as u64 * 2));
    }
    let mut i = 0usize;
    while i < slots.len() {
        let s = slots[i];
        let off = (s & 0xFF) as u8;
        let op = ((s >> 8) & 0xF) as u8;
        let info = ((s >> 12) & 0xF) as u8;
        ui.codes.push((off, op, info));
        // Extra slots consumed by the wide forms.
        let extra = match op {
            1 => { if info == 0 { 1 } else { 2 } }
            4 | 6 => 1,
            5 | 7 => 2,
            _ => 0,
        };
        i += 1 + extra;
    }
    if ui.flags & 0x3 != 0 {
        // Handler RVA follows the code array, padded to an even slot count.
        let hoff = a + 4 + ((count + 1) & !1) as u64 * 2;
        let hrva = cpu.mem.r32(hoff);
        ui.handler = base + hrva as u64;
        ui.handler_data = hoff + 4;
    }
    // Chained info (UNW_FLAG_CHAININFO): fold the parent's codes in front.
    if ui.flags & 0x4 != 0 {
        let hoff = a + 4 + ((count + 1) & !1) as u64 * 2;
        let parent_u = cpu.mem.r32(hoff + 8);
        let parent = decode_unwind(cpu, base, parent_u);
        let mut merged = parent.codes;
        merged.extend(ui.codes.iter().cloned());
        ui.codes = merged;
        ui.handler = parent.handler;
        ui.handler_data = parent.handler_data;
        ui.frame_reg = parent.frame_reg;
        ui.frame_off = parent.frame_off;
        ui.flags = parent.flags;
    }
    ui
}

/// Result of one virtual unwind step.
pub struct UnwindStep {
    pub handler: u64,
    pub handler_data: u64,
    pub establisher: u64, // RSP of the *caller* frame after unwind
    pub image_base: u64,
    pub begin_rva: u32,
    pub end_rva: u32,
    pub info_rva: u32,
}

/// RtlVirtualUnwind: apply the unwind codes for `pc` to the CONTEXT at `ctx`,
/// producing the caller's state. Returns handler info (0 if leaf / no entry).
pub fn virtual_unwind(cpu: &Cpu, pc: u64, ctx: u64) -> Option<UnwindStep> {
    let (base, b, e, u) = lookup(cpu, pc)?;
    let ui = decode_unwind(cpu, base, u);
    let off_in_fn = (pc - (base + b as u64)) as u8;
    let in_prolog = off_in_fn < ui.prolog_size;
    let rsp0 = cpu.mem.r64(ctx + CTX_RSP);
    // FP frame is active when SET_FPREG has executed (always, for body faults).
    let fp_active = ui.frame_reg != 0 && (!in_prolog
        || ui.codes.iter().any(|c| c.1 == 3 && c.0 <= off_in_fn));
    let frame_base = if fp_active {
        cpu.mem.r64(ctx + REG_OFF[ui.frame_reg as usize]) - ui.frame_off
    } else { rsp0 };
    let mut rsp = rsp0;
    // Codes are ordered by descending offset; apply those at/after the fault.
    for &(off, op, info) in &ui.codes {
        if in_prolog && off > off_in_fn { continue; }
        match op {
            0 => { // UWOP_PUSH_NONVOL
                let v = cpu.mem.r64(rsp);
                if info as usize != 4 { cpu.mem.w64(ctx + REG_OFF[info as usize], v); }
                rsp += 8;
            }
            1 => { // UWOP_ALLOC_LARGE — size in the following slot(s)
                rsp += large_alloc_size(cpu, base, u, off, info);
            }
            2 => { rsp += info as u64 * 8 + 8; } // UWOP_ALLOC_SMALL
            3 => { // UWOP_SET_FPREG
                rsp = frame_base;
            }
            4 | 5 => { // UWOP_SAVE_NONVOL(_FAR)
                let o = save_offset(cpu, base, u, off, op == 5);
                let v = cpu.mem.r64(frame_base + o);
                cpu.mem.w64(ctx + REG_OFF[info as usize], v);
            }
            6 | 7 => { // UWOP_SAVE_XMM128(_FAR)
                let o = save_offset(cpu, base, u, off, op == 7) * 2;
                let lo = cpu.mem.r64(frame_base + o) as u128;
                let hi = cpu.mem.r64(frame_base + o + 8) as u128;
                let x = lo | (hi << 64);
                cpu.mem.w64(ctx + 0x100 + info as u64 * 16, x as u64);
                cpu.mem.w64(ctx + 0x108 + info as u64 * 16, (x >> 64) as u64);
            }
            8 => { // UWOP_PUSH_MACHFRAME (hardware exception frame)
                let adj = if info == 1 { 8u64 } else { 0 };
                let rip = cpu.mem.r64(rsp + adj);
                let rflags = cpu.mem.r64(rsp + adj + 16);
                let orsp = cpu.mem.r64(rsp + adj + 24);
                cpu.mem.w64(ctx + CTX_RIP, rip);
                cpu.mem.w32(ctx + 0x44, rflags as u32);
                cpu.mem.w64(ctx + CTX_RSP, orsp);
                rsp = orsp;
            }
            _ => {} // UWOP_EPILOG / spare: no effect on body unwinds
        }
    }
    // Pop the return address into RIP.
    let ret = cpu.mem.r64(rsp);
    cpu.mem.w64(ctx + CTX_RIP, ret);
    rsp += 8;
    cpu.mem.w64(ctx + CTX_RSP, rsp);
    Some(UnwindStep {
        handler: ui.handler, handler_data: ui.handler_data,
        establisher: rsp, image_base: base,
        begin_rva: b, end_rva: e, info_rva: u,
    })
}

/// Read the 16/32-bit size operand of UWOP_ALLOC_LARGE following slot `off`.
fn large_alloc_size(cpu: &Cpu, base: u64, u: u32, off: u8, info: u8) -> u64 {
    let a = base + u as u64;
    let count = cpu.mem.r8(a + 2) as usize;
    let mut i = 0usize;
    while i < count {
        let s = cpu.mem.r16(a + 4 + i as u64 * 2);
        let o = (s & 0xFF) as u8;
        let op = ((s >> 8) & 0xF) as u8;
        if o == off && op == 1 {
            if info == 0 {
                return cpu.mem.r16(a + 4 + (i as u64 + 1) * 2) as u64 * 8;
            }
            return cpu.mem.r32(a + 4 + (i as u64 + 1) * 2) as u64;
        }
        let inf = ((s >> 12) & 0xF) as u8;
        i += 1 + match op { 1 => { if inf == 0 { 1 } else { 2 } }, 4 | 6 => 1, 5 | 7 => 2, _ => 0 };
    }
    0
}

/// Read the stack offset operand of UWOP_SAVE_NONVOL(_FAR) / SAVE_XMM128.
fn save_offset(cpu: &Cpu, base: u64, u: u32, off: u8, far: bool) -> u64 {
    let a = base + u as u64;
    let count = cpu.mem.r8(a + 2) as usize;
    let mut i = 0usize;
    while i < count {
        let s = cpu.mem.r16(a + 4 + i as u64 * 2);
        let o = (s & 0xFF) as u8;
        let op = ((s >> 8) & 0xF) as u8;
        if o == off && (op == 4 || op == 5 || op == 6 || op == 7) {
            if far { return cpu.mem.r32(a + 4 + (i as u64 + 1) * 2) as u64; }
            return cpu.mem.r16(a + 4 + (i as u64 + 1) * 2) as u64 * 8;
        }
        let inf = ((s >> 12) & 0xF) as u8;
        i += 1 + match op { 1 => { if inf == 0 { 1 } else { 2 } }, 4 | 6 => 1, 5 | 7 => 2, _ => 0 };
    }
    0
}

/// One scope-table entry that claims the faulting PC.
struct ScopeHit {
    handler_rva: u32, // filter fn RVA, or 1 for __finally
    target_rva: u32,  // __except body RVA, or __finally body RVA
}

/// Interpret HandlerData as an MSVC SCOPE_TABLE and find the entry covering
/// `pc_rva`. Returns None when the data is C++ FuncInfo or out of range.
fn scope_hit(cpu: &Cpu, base: u64, handler_data: u64, pc_rva: u32) -> Option<ScopeHit> {
    let count = cpu.mem.r32(handler_data);
    if count == 0x1993_0520 { return None; } // __CxxFrameHandler3 FuncInfo magic
    if count == 0 || count > 4096 { return None; }
    for i in 0..count as u64 {
        let e = handler_data + 4 + i * 16;
        let b = cpu.mem.r32(e);
        let en = cpu.mem.r32(e + 4);
        let h = cpu.mem.r32(e + 8);
        let t = cpu.mem.r32(e + 12);
        if pc_rva >= b && pc_rva < en {
            return Some(ScopeHit { handler_rva: h, target_rva: t });
        }
    }
    None
}

/// A frame on the dispatch walk that owns a claiming scope.
struct Frame {
    ctx_snapshot: Vec<u64>, // CONTEXT words after unwinding this frame
    establisher: u64,
    base: u64,
    hit: ScopeHit,
}

fn ctx_save(cpu: &Cpu, ctx: u64) -> Vec<u64> {
    (0..CTX_SIZE / 8).map(|k| cpu.mem.r64(ctx + k * 8)).collect()
}
fn ctx_load(cpu: &mut Cpu, ctx: u64, words: &[u64]) {
    for (k, &w) in words.iter().enumerate() { cpu.mem.w64(ctx + k as u64 * 8, w); }
}

/// Two-pass table dispatch. `rec`/`ctx` are guest addresses (EXCEPTION_RECORD64
/// C++ exception dispatch (stage 13): walk frames, match the thrown type against
/// each frame's FuncInfo catch handlers, place the catch object, and transfer to
/// the catch body. Catch-object placement uses the matching frame's RSP as the
/// base (dispCatchObj is relative to it).
fn dispatch_cxx(cpu: &mut Cpu, rec: u64, ctx: u64) -> bool {
    let code = cpu.mem.r32(rec);
    let obj = cpu.mem.r64(rec + 0x28);        // ExceptionInformation[1]
    let throw_info = cpu.mem.r64(rec + 0x30); // [2]
    let img_base = cpu.mem.r64(rec + 0x38);   // [3]
    let thrown = crate::cxxeh::parse_thrown(cpu, throw_info, img_base);
    let mut guard = 0;
    while guard < 512 {
        guard += 1;
        let pc = cpu.mem.r64(ctx + CTX_RIP);
        if pc == 0 { break; }
        if let Some((base, b, _e, u)) = lookup(cpu, pc) {
            let ui = decode_unwind(cpu, base, u);
            // For __CxxFrameHandler3/4 the UNWIND_INFO HandlerData DWORD is the
            // *RVA* of the FuncInfo (not inline data as with __C_specific_handler).
            if ui.handler != 0 {
                let fi_rva = cpu.mem.r32(ui.handler_data);
                let func_info = base.wrapping_add(fi_rva as u64);
                if crate::cxxeh::is_funcinfo(cpu, func_info) {
                    if let Some(m) = crate::cxxeh::find_handler(cpu, base, func_info, &thrown) {
                        // Establisher frame: FP-based if SET_FPREG is active in the
                        // body, else the current (post-prolog) RSP. dispCatchObj is
                        // measured from it.
                        let off_in_fn = (pc - (base + b as u64)) as u8;
                        let fp_active = ui.frame_reg != 0
                            && (off_in_fn >= ui.prolog_size
                                || ui.codes.iter().any(|c| c.1 == 3 && c.0 <= off_in_fn));
                        let frame_base = if fp_active {
                            cpu.mem.r64(ctx + REG_OFF[ui.frame_reg as usize]).wrapping_sub(ui.frame_off)
                        } else {
                            cpu.mem.r64(ctx + CTX_RSP)
                        };
                        let slot = (frame_base as i64 + m.disp as i64) as u64;
                        crate::cxxeh::place_object(cpu, &m, &thrown, obj, slot);
                        let body = base + m.handler_rva as u64;
                        cpu.mem.w64(ctx + CTX_RIP, body);
                        cpu.mem.w64(ctx + CTX_RSP, frame_base & !15u64);
                        cpu.mem.w32(rec + 4, cpu.mem.r32(rec + 4) | EXCEPTION_TARGET_UNWIND);
                        restore_context64(cpu, ctx);
                        return true;
                    }
                }
            }
        }
        if virtual_unwind(cpu, pc, ctx).is_none() { break; }
    }
    unhandled64(cpu, rec, ctx, code);
    true
}

/// + CONTEXT). Returns true when the exception was handled (CPU redirected or
/// process terminated by the unhandled filter).
pub fn dispatch(cpu: &mut Cpu, rec: u64, ctx: u64) -> bool {
    cpu.ensure_main_thread();
    let code = cpu.mem.r32(rec);
    if code == crate::cxxeh::CXX_EXCEPTION_CODE {
        return dispatch_cxx(cpu, rec, ctx);
    }
    // Preserve the fault context at ctx + CTX_SIZE for pass 2.
    for k in 0..CTX_SIZE / 8 {
        cpu.mem.w64(ctx + CTX_SIZE + k * 8, cpu.mem.r64(ctx + k * 8));
    }
    // ---- pass 1: search ----
    let mut frames: Vec<Frame> = Vec::new();
    let mut target: Option<usize> = None;
    let mut guard = 0;
    while guard < 512 {
        guard += 1;
        let pc = cpu.mem.r64(ctx + CTX_RIP);
        if pc == 0 { break; }
        let fault_words = ctx_save(cpu, ctx);
        let step = match virtual_unwind(cpu, pc, ctx) { Some(st) => st, None => break };
        if step.handler != 0 {
            let pc_rva = (pc - step.image_base) as u32;
            if let Some(hit) = scope_hit(cpu, step.image_base, step.handler_data, pc_rva) {
                if hit.handler_rva != 1 {
                    // __except filter: int filter(EXCEPTION_POINTERS*, frame).
                    let verdict = call_filter(cpu, rec, &step, &fault_words);
                    if verdict == EXCEPTION_EXECUTE_HANDLER {
                        frames.push(Frame {
                            ctx_snapshot: ctx_save(cpu, ctx),
                            establisher: step.establisher,
                            base: step.image_base, hit,
                        });
                        target = Some(frames.len() - 1);
                        break;
                    }
                    if verdict == EXCEPTION_CONTINUE_EXECUTION {
                        // Resume at the faulting context (filter may fix it up).
                        ctx_load(cpu, ctx, &fault_words);
                        restore_context64(cpu, ctx);
                        return true;
                    }
                }
                // __finally frames never claim; recorded for pass 2.
                frames.push(Frame {
                    ctx_snapshot: ctx_save(cpu, ctx),
                    establisher: step.establisher,
                    base: step.image_base, hit,
                });
            }
        }
    }
    let ti = match target {
        Some(t) => t,
        None => { unhandled64(cpu, rec, ctx, code); return true; }
    };
    // ---- pass 2: unwind, running __finally blocks up to the target ----
    unwind_to_target(cpu, rec, ctx, &frames, ti)
}

/// Pass-2 helper: replay the frame walk from the fault context, calling each
/// __finally body with EXCEPTION_UNWINDING, then resume at the target body.
fn unwind_to_target(cpu: &mut Cpu, rec: u64, ctx: u64, frames: &[Frame], ti: usize) -> bool {
    // Restart from the fault context preserved at ctx + CTX_SIZE.
    let fault = ctx + CTX_SIZE;
    let words: Vec<u64> = (0..CTX_SIZE / 8).map(|k| cpu.mem.r64(fault + k * 8)).collect();
    ctx_load(cpu, ctx, &words);
    let mut fi = 0usize;
    let mut guard = 0;
    while guard < 512 {
        guard += 1;
        let pc = cpu.mem.r64(ctx + CTX_RIP);
        if pc == 0 { break; }
        let step = match virtual_unwind(cpu, pc, ctx) { Some(s) => s, None => break };
        if step.handler != 0 {
            let pc_rva = (pc - step.image_base) as u32;
            if scope_hit(cpu, step.image_base, step.handler_data, pc_rva).is_some() {
                if fi < frames.len() {
                    let f = &frames[fi];
                    if f.hit.handler_rva == 1 {
                        // __finally: run the body with the unwind flag set.
                        cpu.mem.w32(rec + 4, cpu.mem.r32(rec + 4) | EXCEPTION_UNWINDING);
                        let body = f.base + f.hit.target_rva as u64;
                        // Body expects RSP = establisher; call_guest handles it.
                        let _ = cpu.call_guest(body, &[f.establisher, 0, 0, 0]);
                    }
                    if fi == ti {
                        // Target frame: set the resume context.
                        ctx_load(cpu, ctx, &f.ctx_snapshot);
                        let body = f.base + f.hit.target_rva as u64;
                        cpu.mem.w64(ctx + CTX_RIP, body);
                        // __except bodies run with RSP = establisher (16-aligned).
                        let sp = f.establisher & !15u64;
                        cpu.mem.w64(ctx + CTX_RSP, sp);
                        cpu.mem.w32(rec + 4, cpu.mem.r32(rec + 4) | EXCEPTION_TARGET_UNWIND);
                        restore_context64(cpu, ctx);
                        return true;
                    }
                    fi += 1;
                }
            }
        }
    }
    // Should not happen: target was found in pass 1.
    let code = cpu.mem.r32(rec);
    unhandled64(cpu, rec, ctx, code);
    true
}

/// Call an __except filter: int filter(EXCEPTION_POINTERS*, void* frame).
fn call_filter(cpu: &mut Cpu, rec: u64, step: &UnwindStep, fault_words: &[u64]) -> u64 {
    // EXCEPTION_POINTERS + a private CONTEXT copy the filter may inspect.
    let scratch = cpu.alloc_brk;
    cpu.mem.map(scratch, 0x1000);
    cpu.alloc_brk = scratch + 0x1000;
    let fctx = scratch;
    ctx_load(cpu, fctx, fault_words);
    let ptrs = scratch + 0x600;
    cpu.mem.w64(ptrs, rec);
    cpu.mem.w64(ptrs + 8, fctx);
    // Re-find the scope entry for the faulting PC to get the filter RVA.
    let pc = fault_words[(CTX_RIP / 8) as usize];
    let pc_rva = (pc - step.image_base) as u32;
    let hit = match scope_hit(cpu, step.image_base, step.handler_data, pc_rva) {
        Some(h) => h, None => return EXCEPTION_CONTINUE_SEARCH,
    };
    let filter = step.image_base + hit.handler_rva as u64;
    match cpu.call_guest(filter, &[ptrs, step.establisher]) {
        Ok(v) => v,
        Err(_) => EXCEPTION_CONTINUE_SEARCH,
    }
}

/// No handler claimed the exception: run the unhandled-exception filter, then
/// terminate with the exception code.
fn unhandled64(cpu: &mut Cpu, rec: u64, ctx: u64, code: u32) {
    if cpu.unhandled_filter != 0 {
        let scratch = cpu.alloc_brk;
        cpu.mem.map(scratch, 0x1000);
        cpu.alloc_brk = scratch + 0x1000;
        cpu.mem.w64(scratch, rec);
        cpu.mem.w64(scratch + 8, ctx);
        let _ = cpu.call_guest(cpu.unhandled_filter, &[scratch]);
    }
    cpu.exit_code = Some(code);
    cpu.halted = true;
}

/// RaiseException / RtlRaiseException entry for x64: build record + context
/// at fresh scratch and dispatch. The fault context copy lives at ctx+CTX_SIZE
/// for pass 2.
pub fn raise64(cpu: &mut Cpu, code: u32, flags: u32, nargs: u32, args_ptr: u64) {
    cpu.ensure_main_thread();
    let s = cpu.alloc_brk;
    cpu.mem.map(s, 0x2000);
    cpu.alloc_brk = s + 0x2000;
    let rec = s;
    let ctx = s + 0x100;
    // EXCEPTION_RECORD64: code, flags, nested(8), address(8), nparams, args[15].
    for k in 0..0x13u64 { cpu.mem.w64(rec + k * 8, 0); }
    cpu.mem.w32(rec, code);
    cpu.mem.w32(rec + 4, flags);
    cpu.mem.w64(rec + 0x10, cpu.rip);
    cpu.mem.w32(rec + 0x18, nargs);
    for i in 0..nargs.min(15) {
        let v = if args_ptr != 0 { cpu.mem.r64(args_ptr + i as u64 * 8) } else { 0 };
        cpu.mem.w64(rec + 0x20 + i as u64 * 8, v);
    }
    build_context64(cpu, ctx);
    // RaiseException was CALLed: the exception surfaces at the caller's
    // continuation, with the call's return address already consumed.
    let ret = cpu.mem.r64(cpu.r[RSP]);
    cpu.mem.w64(ctx + CTX_RIP, ret);
    cpu.mem.w64(ctx + CTX_RSP, cpu.r[RSP].wrapping_add(8));
    cpu.mem.w64(rec + 0x10, ret);
    dispatch(cpu, rec, ctx);
}

/// CPU-fault entry (divide-by-zero / INT3 / bad opcode) routed from the run
/// loop. Returns false when no table covers the RIP (caller re-raises).
pub fn dispatch_fault(cpu: &mut Cpu, code: u32) -> bool {
    if lookup(cpu, cpu.rip).is_none() { return false; }
    raise64(cpu, code, 0, 0, 0);
    true
}

/// RtlUnwindEx: unwind to TargetFrame, running __finally blocks, then resume
/// at TargetIp with ReturnValue in RAX. `context` (arg5) is the starting
/// CONTEXT, or NULL to capture the current state.
pub fn unwind_ex(
    cpu: &mut Cpu, target_frame: u64, target_ip: u64, rec: u64,
    ret_val: u64, context: u64,
) {
    cpu.ensure_main_thread();
    let s = cpu.alloc_brk;
    cpu.mem.map(s, 0x3000);
    cpu.alloc_brk = s + 0x3000;
    let ctx = s;
    let exc = if rec != 0 { rec } else { s + 0x1000 };
    if rec == 0 {
        for k in 0..0x13u64 { cpu.mem.w64(exc + k * 8, 0); }
        cpu.mem.w32(exc, 0xC000_0027); // STATUS_UNWIND
        cpu.mem.w32(exc + 4, EXCEPTION_UNWINDING | EXCEPTION_TARGET_UNWIND);
        cpu.mem.w64(exc + 0x10, cpu.rip);
    } else {
        cpu.mem.w32(exc + 4, cpu.mem.r32(exc + 4) | EXCEPTION_UNWINDING);
    }
    if context != 0 {
        for k in 0..CTX_SIZE / 8 { cpu.mem.w64(ctx + k * 8, cpu.mem.r64(context + k * 8)); }
    } else {
        build_context64(cpu, ctx);
    }
    // Walk frames, invoking __finally bodies, until RSP >= target_frame.
    let mut guard = 0;
    while guard < 512 {
        guard += 1;
        let pc = cpu.mem.r64(ctx + CTX_RIP);
        if pc == 0 { break; }
        let step = match virtual_unwind(cpu, pc, ctx) { Some(st) => st, None => break };
        if step.handler != 0 {
            let pc_rva = (pc - step.image_base) as u32;
            if let Some(hit) = scope_hit(cpu, step.image_base, step.handler_data, pc_rva) {
                if hit.handler_rva == 1 {
                    let body = step.image_base + hit.target_rva as u64;
                    let _ = cpu.call_guest(body, &[step.establisher, 0, 0, 0]);
                }
            }
        }
        let rsp = cpu.mem.r64(ctx + CTX_RSP);
        if target_frame == 0 || rsp >= target_frame { break; }
    }
    // Resume at the target with the unwound stack.
    let rsp = cpu.mem.r64(ctx + CTX_RSP);
    for i in 0..16 { cpu.r[i] = cpu.mem.r64(ctx + REG_OFF[i]); }
    cpu.r[RSP] = if target_frame != 0 { target_frame } else { rsp };
    cpu.r[RAX] = ret_val;
    cpu.redirect_rip = Some(target_ip);
    let _ = (RCX, RDX, RBX, RBP, RSI, RDI);
}

/// RtlCaptureContext: snapshot the caller's state. The thunk return address
/// sits at [RSP]; registers are the live ones (approximation: RIP = return).
pub fn capture_context64(cpu: &Cpu, ctx: u64) {
    build_context64(cpu, ctx);
    let ret = cpu.mem.r64(cpu.r[RSP]);
    cpu.mem.w64(ctx + CTX_RIP, ret);
    cpu.mem.w64(ctx + CTX_RSP, cpu.r[RSP].wrapping_add(8));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;
    use crate::win32::*;

    /// Emit `mov rax, thunk64 ; call rax` (thunks live above 4 GiB, so a
    /// rel32 E8 cannot reach them; the selftest PE uses call [rip+IAT]).
    fn tcall(code: &mut Vec<u8>, id: u32) {
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&(THUNK_BASE + id as u64 * THUNK_STRIDE).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
    }

    fn cpu64() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 64;
        register_builtins(&mut c);
        c.init_process(0x1_4000_0000);
        c.mem.map(0x1_4000_0000, 0x10000);
        c.mem.map(0x9_0000, 0x10000);
        c.r[RSP] = 0x9_F000;
        c.max_steps = 2_000_000;
        c
    }

    /// Write a RUNTIME_FUNCTION + UNWIND_INFO with the given codes.
    fn pdata(c: &mut Cpu, base: u64, begin: u32, end: u32, codes: &[(u8, u8, u8)],
             handler_rva: Option<u32>, scope: Option<&[(u32, u32, u32, u32)]>) {
        let info_rva = 0x800u32;
        let a = base + info_rva as u64;
        let flags = if handler_rva.is_some() { 1u8 } else { 0 };
        c.mem.w8(a, 1 | (flags << 3)); // version 1
        c.mem.w8(a + 1, 0);            // prolog size 0 (body)
        c.mem.w8(a + 2, codes.len() as u8);
        c.mem.w8(a + 3, 0);
        for (i, &(off, op, info)) in codes.iter().enumerate() {
            c.mem.w16(a + 4 + i as u64 * 2, off as u16 | ((op as u16) << 8) | ((info as u16) << 12));
        }
        if let Some(h) = handler_rva {
            let hoff = a + 4 + ((codes.len() + 1) & !1) as u64 * 2;
            c.mem.w32(hoff, h);
            if let Some(sc) = scope {
                let sd = hoff + 4;
                c.mem.w32(sd, sc.len() as u32);
                for (i, &(b, e, h, t)) in sc.iter().enumerate() {
                    let eaddr = sd + 4 + i as u64 * 16;
                    c.mem.w32(eaddr, b); c.mem.w32(eaddr + 4, e);
                    c.mem.w32(eaddr + 8, h); c.mem.w32(eaddr + 12, t);
                }
            }
        }
        // RUNTIME_FUNCTION at base+0x700
        c.mem.w32(base + 0x700, begin);
        c.mem.w32(base + 0x704, end);
        c.mem.w32(base + 0x708, info_rva);
        register_table(c, base, &[(begin, end, info_rva)]);
    }

    #[test]
    fn virtual_unwind_push_nonvol_and_alloc_small() {
        let mut c = cpu64();
        let base = 0x1_4000_0000u64;
        // Function pushed RBX, RBP then sub rsp,0x28. Codes (descending off):
        // alloc_small info=4 (0x28) @off 6, push RBP(5) @off 2, push RBX(3) @off 1.
        pdata(&mut c, base, 0x100, 0x200, &[(6, 2, 4), (2, 0, 5), (1, 0, 3)], None, None);
        // Build a stack: [rsp]=saved area..., return addr at rsp+0x28+16.
        let sp = 0x9_8000u64;
        // push rbx then rbp: [sp+0x28]=rbp (last push), [sp+0x30]=rbx, ret +0x38
        c.mem.w64(sp + 0x28, 0x2222); // RBP
        c.mem.w64(sp + 0x30, 0x1111); // RBX
        c.mem.w64(sp + 0x38, 0x1_4000_0150); // return into caller
        let ctx = 0xA_0000u64;
        c.mem.map(ctx, 0x1000);
        build_context64(&c, ctx);
        c.mem.w64(ctx + CTX_RSP, sp);
        c.mem.w64(ctx + CTX_RIP, base + 0x180);
        let step = virtual_unwind(&c, base + 0x180, ctx).unwrap();
        assert_eq!(c.mem.r64(ctx + CTX_RIP), 0x1_4000_0150);
        assert_eq!(c.mem.r64(ctx + CTX_RSP), sp + 0x40);
        assert_eq!(c.mem.r64(ctx + CTX_RBX), 0x1111);
        assert_eq!(c.mem.r64(ctx + CTX_RBP), 0x2222);
        assert_eq!(step.establisher, sp + 0x40);
        assert_eq!(step.handler, 0);
    }

    #[test]
    fn lookup_and_set_fpreg() {
        let mut c = cpu64();
        let base = 0x1_4000_0000u64;
        // push rbp; mov rbp,rsp (SET_FPREG frame=5 off=0); sub rsp,0x20.
        pdata(&mut c, base, 0x100, 0x300, &[(8, 2, 3), (4, 3, 0), (1, 0, 5)], None, None);
        c.mem.w8(base + 0x800 + 3, 5); // FrameRegister = RBP, offset 0
        let fp = 0x9_9000u64;
        c.mem.w64(fp - 0x20, 0); // local area
        c.mem.w64(fp + 0, 0x3333); // saved RBP at [fp]
        c.mem.w64(fp + 8, 0x1_4000_0250); // ret
        let ctx = 0xA_0000u64;
        c.mem.map(ctx, 0x1000);
        build_context64(&c, ctx);
        c.mem.w64(ctx + CTX_RSP, fp - 0x20);
        c.mem.w64(ctx + CTX_RBP, fp);
        let pc = base + 0x200;
        assert!(lookup(&c, pc).is_some());
        assert!(lookup(&c, base + 0x400).is_none());
        virtual_unwind(&c, pc, ctx).unwrap();
        assert_eq!(c.mem.r64(ctx + CTX_RIP), 0x1_4000_0250);
        assert_eq!(c.mem.r64(ctx + CTX_RSP), fp + 0x10);
        assert_eq!(c.mem.r64(ctx + CTX_RBP), 0x3333);
    }

    #[test]
    fn seh_except_filter_claims_and_resumes() {
        // main @0x100: RaiseException(0xE0000009) inside a __try whose filter
        // returns 1; __except body @0x400 marks [0xB0000]=0x42 and exits 0.
        let mut c = cpu64();
        let base = 0x1_4000_0000u64;
        // filter @0x300: mov eax,1; ret
        c.mem.write(base + 0x300, &[0xB8, 1, 0, 0, 0, 0xC3]);
        // except body @0x400: mov qword [0xB0000],0x42 ; xor ecx,ecx ; ExitProcess
        c.mem.map(0xB_0000, 0x1000);
        let mut body = vec![0x48, 0xC7, 0x04, 0x25, 0x00, 0x00, 0x0B, 0x00, 0x42, 0, 0, 0];
        body.extend_from_slice(&[0x31, 0xC9]);
                tcall(&mut body, TH_EXITPROCESS);
        c.mem.write(base + 0x400, &body);
        // scope: try covers 0x100..0x200, filter 0x300, target 0x400.
        pdata(&mut c, base, 0x100, 0x200, &[(4, 2, 0)], Some(0x600), Some(&[(0x100, 0x200, 0x300, 0x400)]));
        // main: sub rsp,8 (align) ; RaiseException(code,0,0,0) ; ExitProcess(99)
        let mut code = vec![0x48, 0x83, 0xEC, 0x08];
        code.extend_from_slice(&[0xB9, 0x09, 0x00, 0x00, 0xE0]); // mov ecx,code
        code.extend_from_slice(&[0x31, 0xD2, 0x4D, 0x31, 0xC0, 0x4D, 0x31, 0xC9]);
                tcall(&mut code, TH_RAISEEXCEPTION);
        code.extend_from_slice(&[0xB9, 99, 0, 0, 0]);
                tcall(&mut code, TH_EXITPROCESS);
        c.mem.write(base + 0x100, &code);
        c.rip = base + 0x100;
        c.run().unwrap();
        assert_eq!(c.mem.r64(0xB_0000), 0x42);
        assert_eq!(c.exit_code, Some(0));
    }

    #[test]
    fn seh_finally_runs_during_unwind() {
        // Inner frame has __finally (handler=1) @0x500 marking [0xB0008]=7.
        // Outer frame __except claims; finally must run before the except body.
        let mut c = cpu64();
        let base = 0x1_4000_0000u64;
        c.mem.map(0xB_0000, 0x1000);
        // finally body @0x500: mov qword [0xB0008],7 ; ret
        c.mem.write(base + 0x500, &[0x48, 0xC7, 0x04, 0x25, 0x08, 0x00, 0x0B, 0x00, 0x07, 0, 0, 0, 0xC3]);
        // filter @0x300: mov eax,1; ret
        c.mem.write(base + 0x300, &[0xB8, 1, 0, 0, 0, 0xC3]);
        // except body @0x400: read [0xB0008] into [0xB0010]; exit 0
        let mut body = vec![0x48, 0x8B, 0x04, 0x25, 0x08, 0x00, 0x0B, 0x00]; // mov rax,[B0008]
        body.extend_from_slice(&[0x48, 0xA3, 0x10, 0x00, 0x0B, 0x00, 0, 0, 0, 0]); // mov [B0010],rax
        body.extend_from_slice(&[0x31, 0xC9]);
                tcall(&mut body, TH_EXITPROCESS);
        c.mem.write(base + 0x400, &body);
        // Two functions: inner 0x200..0x280 (finally), outer 0x100..0x1C0 (except).
        // inner UNWIND_INFO @0x800, outer @0x900 — write manually.
        let mk = |c: &mut Cpu, info_rva: u32, scope: &[(u32, u32, u32, u32)]| {
            let a = base + info_rva as u64;
            c.mem.w8(a, 1 | (1 << 3));
            c.mem.w8(a + 1, 0); c.mem.w8(a + 2, 1); c.mem.w8(a + 3, 0);
            c.mem.w16(a + 4, 4 | (2 << 8)); // alloc_small 8
            c.mem.w32(a + 8, 0x600); // handler RVA (emulated)
            let sd = a + 12;
            c.mem.w32(sd, scope.len() as u32);
            for (i, &(b, e, h, t)) in scope.iter().enumerate() {
                let ea = sd + 4 + i as u64 * 16;
                c.mem.w32(ea, b); c.mem.w32(ea + 4, e); c.mem.w32(ea + 8, h); c.mem.w32(ea + 12, t);
            }
        };
        mk(&mut c, 0x800, &[(0x200, 0x280, 1, 0x500)]);
        mk(&mut c, 0x900, &[(0x100, 0x1C0, 0x300, 0x400)]);
        register_table(&mut c, base, &[(0x100, 0x1C0, 0x900), (0x200, 0x280, 0x800)]);
        // inner @0x200: sub rsp,8 ; RaiseException ; ExitProcess(99)
        let mut inner = vec![0x48, 0x83, 0xEC, 0x08, 0xB9, 0x0B, 0x00, 0x00, 0xE0, 0x31, 0xD2, 0x4D, 0x31, 0xC0, 0x4D, 0x31, 0xC9];
                tcall(&mut inner, TH_RAISEEXCEPTION);
        inner.extend_from_slice(&[0xB9, 99, 0, 0, 0]);
                tcall(&mut inner, TH_EXITPROCESS);
        c.mem.write(base + 0x200, &inner);
        // outer @0x100: sub rsp,8 ; call inner ; ExitProcess(98)
        let mut outer = vec![0x48, 0x83, 0xEC, 0x08];
        let next = base + 0x100 + outer.len() as u64 + 5;
        outer.push(0xE8);
        outer.extend_from_slice(&((base + 0x200) as i64 - next as i64).to_le_bytes()[..4].to_vec());
        outer.extend_from_slice(&[0xB9, 98, 0, 0, 0]);
                tcall(&mut outer, TH_EXITPROCESS);
        c.mem.write(base + 0x100, &outer);
        c.rip = base + 0x100;
        c.run().unwrap();
        assert_eq!(c.mem.r64(0xB_0008), 7);   // finally ran
        assert_eq!(c.mem.r64(0xB_0010), 7);   // except body saw it
        assert_eq!(c.exit_code, Some(0));
    }

    #[test]
    fn unhandled_exception_exits_with_code() {
        let mut c = cpu64();
        let base = 0x1_4000_0000u64;
        // Function with a table but NO handler: raise -> unhandled -> exit code.
        pdata(&mut c, base, 0x100, 0x200, &[(4, 2, 0)], None, None);
        let mut code = vec![0x48, 0x83, 0xEC, 0x08, 0xB9, 0x0D, 0x00, 0x00, 0xE0, 0x31, 0xD2, 0x4D, 0x31, 0xC0, 0x4D, 0x31, 0xC9];
                tcall(&mut code, TH_RAISEEXCEPTION);
        c.mem.write(base + 0x100, &code);
        c.rip = base + 0x100;
        c.run().unwrap();
        assert_eq!(c.exit_code, Some(0xE000_000D));
    }
}
