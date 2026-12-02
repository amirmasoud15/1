//! x86 Structured Exception Handling (SEH) via the FS:[0] registration chain.
//!
//! 32-bit Windows programs (MSVC CRT, games like Project IGI) register
//! EXCEPTION_REGISTRATION_RECORDs {next, handler} on the stack and link them
//! through FS:[0]. RaiseException walks that chain, calling each handler with
//! (ExceptionRecord, EstablisherFrame, Context, DispatcherContext) until one
//! returns ExceptionContinueExecution (0) or the chain is exhausted (then the
//! unhandled-exception filter runs and the process exits with the code).
//!
//! x64 uses table-based SEH (.pdata/.xdata) — implemented in `crate::unwind`
//! (stage 9); RaiseException/RtlUnwind there delegate to the table engine.

use crate::cpu::{Cpu, RAX, RSP, RBP, RBX, RSI, RDI, RCX, RDX};

fn scratch(cpu: &mut Cpu) -> u64 {
    if cpu.seh_scratch == 0 {
        let p = cpu.alloc_brk;
        cpu.mem.map(p, 0x2000);
        cpu.alloc_brk = p.wrapping_add(0x2000);
        cpu.seh_scratch = p;
    }
    cpu.seh_scratch
}

/// Fill an x86 CONTEXT (0x2CC bytes) from the live CPU state.
fn build_context(cpu: &Cpu, ctx: u64) {
    for k in 0..0xCCu64 { cpu.mem.w32(ctx + k * 4, 0); }
    cpu.mem.w32(ctx + 0x00, 0x1_0007);      // CONTEXT_i386 | CONTEXT_FULL
    cpu.mem.w32(ctx + 0x90, 0x3B);          // SegFs
    cpu.mem.w32(ctx + 0x94, 0x23);          // SegEs
    cpu.mem.w32(ctx + 0x98, 0x23);          // SegDs
    cpu.mem.w32(ctx + 0x9C, cpu.r[RDI] as u32);
    cpu.mem.w32(ctx + 0xA0, cpu.r[RSI] as u32);
    cpu.mem.w32(ctx + 0xA4, cpu.r[RBX] as u32);
    cpu.mem.w32(ctx + 0xA8, cpu.r[RDX] as u32);
    cpu.mem.w32(ctx + 0xAC, cpu.r[RCX] as u32);
    cpu.mem.w32(ctx + 0xB0, cpu.r[RAX] as u32);
    cpu.mem.w32(ctx + 0xB4, cpu.r[RBP] as u32);
    cpu.mem.w32(ctx + 0xB8, cpu.rip as u32);
    cpu.mem.w32(ctx + 0xBC, 0x1B);          // SegCs
    cpu.mem.w32(ctx + 0xC0, cpu.flags as u32);
    cpu.mem.w32(ctx + 0xC4, cpu.r[RSP] as u32);
    cpu.mem.w32(ctx + 0xC8, 0x23);          // SegSs
}

/// Resume from a (possibly handler-edited) CONTEXT via redirect_rip.
fn restore_context(cpu: &mut Cpu, ctx: u64) {
    cpu.r[RDI] = cpu.mem.r32(ctx + 0x9C) as u64;
    cpu.r[RSI] = cpu.mem.r32(ctx + 0xA0) as u64;
    cpu.r[RBX] = cpu.mem.r32(ctx + 0xA4) as u64;
    cpu.r[RDX] = cpu.mem.r32(ctx + 0xA8) as u64;
    cpu.r[RCX] = cpu.mem.r32(ctx + 0xAC) as u64;
    cpu.r[RBP] = cpu.mem.r32(ctx + 0xB4) as u64;
    cpu.r[RSP] = cpu.mem.r32(ctx + 0xC4) as u64;
    cpu.flags = cpu.mem.r32(ctx + 0xC0) as u64;
    let eip = cpu.mem.r32(ctx + 0xB8) as u64;
    cpu.redirect_rip = Some(eip);
}

fn unhandled(cpu: &mut Cpu, code: u32) {
    if cpu.unhandled_filter != 0 {
        let s = scratch(cpu);
        let ptrs = s + 0x800; // EXCEPTION_POINTERS {record*, context*}
        cpu.mem.w32(ptrs, s as u32);
        cpu.mem.w32(ptrs + 4, (s + 0x100) as u32);
        let _ = cpu.call_guest(cpu.unhandled_filter, &[ptrs]);
    }
    cpu.exit_code = Some(code);
    cpu.halted = true;
}

/// RaiseException: build record/context and dispatch the FS:[0] chain.
pub fn raise(cpu: &mut Cpu, code: u32, flags: u32, nargs: u32, args_ptr: u64) {
    cpu.ensure_main_thread();
    if cpu.mode != 32 {
        crate::unwind::raise64(cpu, code, flags, nargs, args_ptr);
        return;
    }
    let s = scratch(cpu);
    let rec = s;
    let ctx = s + 0x100;
    cpu.mem.w32(rec + 0, code);
    cpu.mem.w32(rec + 4, flags);
    cpu.mem.w32(rec + 8, 0);
    cpu.mem.w32(rec + 12, cpu.rip as u32);
    cpu.mem.w32(rec + 16, nargs);
    for i in 0..nargs.min(15) {
        let v = if args_ptr != 0 { cpu.mem.r32(args_ptr + i as u64 * 4) } else { 0 };
        cpu.mem.w32(rec + 20 + i as u64 * 4, v);
    }
    build_context(cpu, ctx);
    let teb = cpu.fs_base;
    let mut reg = cpu.mem.r32(teb) as u64;
    let mut guard = 0;
    while reg != 0xFFFF_FFFF && reg != 0 && guard < 1000 {
        guard += 1;
        let next = cpu.mem.r32(reg) as u64;
        let handler = cpu.mem.r32(reg + 4) as u64;
        if handler == 0 { reg = next; continue; }
        let disp = match cpu.call_guest(handler, &[rec, reg, ctx, 0]) {
            Ok(v) => v & 0xFFFF_FFFF,
            Err(_) => { unhandled(cpu, code); return; }
        };
        if disp == 0 {
            // ExceptionContinueExecution: resume at the CONTEXT's EIP/ESP.
            restore_context(cpu, ctx);
            return;
        }
        // ContinueSearch (1) / NestedException (2): walk to the next record.
        reg = next;
    }
    unhandled(cpu, code);
}

/// RtlUnwind: call handlers with EXCEPTION_UNWINDING up to the target frame,
/// then transfer control to TargetIp with ReturnValue in EAX (never returns
/// to the caller — implemented via redirect_rip).
pub fn unwind(cpu: &mut Cpu, target_frame: u64, target_ip: u64, rec: u64, ret_val: u64) {
    cpu.ensure_main_thread();
    if cpu.mode != 32 {
        crate::unwind::unwind_ex(cpu, target_frame, target_ip, rec, ret_val, 0);
        return;
    }
    let s = scratch(cpu);
    let ctx = s + 0x100;
    build_context(cpu, ctx);
    let exc_rec = if rec != 0 { rec } else { s };
    let teb = cpu.fs_base;
    let mut reg = cpu.mem.r32(teb) as u64;
    let mut guard = 0;
    while reg != 0xFFFF_FFFF && reg != 0 && guard < 1000 {
        guard += 1;
        let next = cpu.mem.r32(reg) as u64;
        let handler = cpu.mem.r32(reg + 4) as u64;
        if handler != 0 {
            // Non-null DispatcherContext signals an unwind to the handler.
            let _ = cpu.call_guest(handler, &[exc_rec, reg, ctx, 1]);
        }
        if reg == target_frame || target_frame == 0 {
            cpu.mem.w32(teb, next as u32);
            break;
        }
        reg = next;
    }
    cpu.r[RAX] = ret_val;
    cpu.redirect_rip = Some(target_ip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;
    use crate::win32::*;

    fn th(id: u32) -> u32 { (THUNK_BASE32 + id as u64 * THUNK_STRIDE) as u32 }
    fn push(code: &mut Vec<u8>, v: u32) { code.push(0x68); code.extend_from_slice(&v.to_le_bytes()); }
    fn call(code: &mut Vec<u8>, id: u32) {
        let next = 0x1000 + code.len() as u32 + 5;
        code.push(0xE8); code.extend_from_slice(&th(id).wrapping_sub(next).to_le_bytes());
    }
    fn cpu32(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        register_builtins(&mut c);
        c.init_process(0x40_0000);
        c.mem.write(0x1000, code);
        c.r[RSP] = 0x9000;
        c.rip = 0x1000;
        c.max_steps = 2_000_000;
        c
    }

    #[test]
    fn fs_segment_reads_teb_and_peb() {
        // mov eax, fs:[0x18] ; mov [0x5000], eax ; mov eax, fs:[0x30] ; mov [0x5004], eax ; ExitProcess(0)
        let mut code = Vec::new();
        code.extend_from_slice(&[0x64, 0xA1, 0x18, 0x00, 0x00, 0x00]); // mov eax, fs:[0x18]
        code.extend_from_slice(&[0xA3, 0x00, 0x50, 0x00, 0x00]);
        code.extend_from_slice(&[0x64, 0xA1, 0x30, 0x00, 0x00, 0x00]); // mov eax, fs:[0x30]
        code.extend_from_slice(&[0xA3, 0x04, 0x50, 0x00, 0x00]);
        push(&mut code, 0); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), c.fs_base as u32); // TEB self
        assert_eq!(c.mem.r32(0x5004), 0x30_0000);        // PEB
        assert_eq!(c.mem.r32(c.fs_base + 0x18), c.fs_base as u32);
        assert_eq!(c.mem.r8(c.peb_base + 2), 0);         // BeingDebugged = false
    }

    #[test]
    fn raise_exception_continue_search_then_unhandled() {
        // Handler @0x2000: mark [0x5000]=1, return ContinueSearch(1).
        // Chain exhausted -> process exits with the exception code.
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0xE000_0001);
        call(&mut code, TH_RAISEEXCEPTION);
        push(&mut code, 0); call(&mut code, TH_EXITPROCESS); // not reached
        let mut c = cpu32(&code);
        let teb = c.fs_base;
        c.mem.w32(0x7000, 0xFFFF_FFFF); // next = end
        c.mem.w32(0x7004, 0x2000);      // handler
        c.mem.w32(teb, 0x7000);         // FS:[0] = registration
        c.mem.write(0x2000, &[
            0xC7,0x05,0x00,0x50,0x00,0x00,0x01,0x00,0x00,0x00, // mov [0x5000],1
            0xB8,0x01,0x00,0x00,0x00,                           // mov eax,1 (ContinueSearch)
            0xC3,                                               // ret
        ]);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 1);
        assert_eq!(c.exit_code, Some(0xE000_0001));
    }

    #[test]
    fn raise_exception_handler_continues_execution() {
        // Two records: first returns ContinueSearch, second marks + returns
        // ContinueExecution(0) -> RaiseException returns, program continues.
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0xE000_0002);
        call(&mut code, TH_RAISEEXCEPTION);
        code.extend_from_slice(&[0xC7,0x05,0x04,0x50,0x00,0x00,0x42,0x00,0x00,0x00]); // mov [0x5004],0x42
        push(&mut code, 0); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        let teb = c.fs_base;
        // record1 @0x7000 -> record2 @0x7100 -> end
        c.mem.w32(0x7000, 0x7100); c.mem.w32(0x7004, 0x2000);
        c.mem.w32(0x7100, 0xFFFF_FFFF); c.mem.w32(0x7104, 0x2100);
        c.mem.w32(teb, 0x7000);
        c.mem.write(0x2000, &[0xB8,0x01,0x00,0x00,0x00,0xC3]); // mov eax,1; ret
        c.mem.write(0x2100, &[
            0xC7,0x05,0x00,0x50,0x00,0x00,0x07,0x00,0x00,0x00, // mov [0x5000],7
            0x31,0xC0,                                          // xor eax,eax (ContinueExecution)
            0xC3,
        ]);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 7);
        assert_eq!(c.mem.r32(0x5004), 0x42);
        assert_eq!(c.exit_code, Some(0));
    }

    #[test]
    fn rtlunwind_calls_handler_and_redirects() {
        // RtlUnwind(frame=0x7000, target=0x3000, rec=0, retval=0x42)
        // Handler marks [0x5000]; target code stores EAX and exits.
        let mut code = Vec::new();
        push(&mut code, 0x42); push(&mut code, 0); push(&mut code, 0x3000); push(&mut code, 0x7000);
        call(&mut code, TH_RTLUNWIND);
        push(&mut code, 0xEE); call(&mut code, TH_EXITPROCESS); // not reached
        let mut c = cpu32(&code);
        let teb = c.fs_base;
        c.mem.w32(0x7000, 0xFFFF_FFFF); c.mem.w32(0x7004, 0x2000);
        c.mem.w32(teb, 0x7000);
        c.mem.write(0x2000, &[
            0xC7,0x05,0x00,0x50,0x00,0x00,0x09,0x00,0x00,0x00, // mov [0x5000],9
            0x31,0xC0,0xC3,                                    // xor eax,eax; ret
        ]);
        c.mem.write(0x3000, &[
            0xA3,0x04,0x50,0x00,0x00,                          // mov [0x5004],eax
        ]);
        let mut tail = Vec::new();
        push(&mut tail, 0);
        // call ExitProcess from 0x3005
        let next = 0x3005 + tail.len() as u32 + 5;
        tail.push(0xE8); tail.extend_from_slice(&th(TH_EXITPROCESS).wrapping_sub(next).to_le_bytes());
        c.mem.write(0x3005, &tail);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 9);
        assert_eq!(c.mem.r32(0x5004), 0x42);
        assert_eq!(c.exit_code, Some(0));
    }
}
