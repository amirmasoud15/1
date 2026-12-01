//! Win32 API layer + NT-style syscall bridge — implemented from scratch in Rust.
//!
//! Instead of loading real Windows DLLs (which is what Wine does), Simorgh
//! resolves a PE's imports to *thunks*: small synthetic addresses in a reserved
//! region (0x0000_7F00_0000_0000). When the guest CALLs one of these addresses,
//! the CPU dispatches to a native Rust implementation of the API. This is the
//! same architectural idea as FEX's thunking and Hangover's DLL boundary, but
//! built natively and unified with the interpreter — no external components.
//!
//! Windows x64 calling convention: RCX, RDX, R8, R9 (then stack).
//! Simorgh syscall bridge:        RAX = nr, args RDI, RSI, RDX, R10, R8, R9.

use std::io::Write;

use crate::cpu::{Cpu, RAX, RCX, RDX, RDI, RSI};
use crate::error::{Error, Result};
use crate::memory::PAGE;
use crate::pe::PeFile;

pub const THUNK_BASE: u64 = 0x0000_7F00_0000_0000;
/// 32-bit guests cannot address THUNK_BASE, so they use a low reserved region.
pub const THUNK_BASE32: u64 = 0x7F00_0000;
pub const THUNK_STRIDE: u64 = 16;

// Built-in thunk ids (address = THUNK_BASE + id * THUNK_STRIDE)
pub const TH_WRITEFILE: u32 = 0;
pub const TH_EXITPROCESS: u32 = 1;
pub const TH_GETLASTERROR: u32 = 2;
pub const TH_SETLASTERROR: u32 = 3;
pub const TH_GETSTDHANDLE: u32 = 4;
pub const TH_VIRTUALALLOC: u32 = 5;
pub const TH_VIRTUALFREE: u32 = 6;
pub const TH_GETMODULEHANDLEA: u32 = 7;
pub const TH_GETMODULEHANDLEW: u32 = 8;
pub const TH_GETPROCESSHEAP: u32 = 9;
pub const TH_HEAPALLOC: u32 = 10;
pub const TH_HEAPFREE: u32 = 11;
// Timing / frame-pacing APIs (what a game loop needs).
pub const TH_QUERYPERFCOUNTER: u32 = 12;
pub const TH_QUERYPERFFREQ: u32 = 13;
pub const TH_GETTICKCOUNT64: u32 = 14;
pub const TH_GETTICKCOUNT: u32 = 15;
pub const TH_SLEEP: u32 = 16;
pub const TH_GETASYNCKEYSTATE: u32 = 17;
// Simorgh display extension (simorgh.dll) — software framebuffer present loop.
pub const TH_DISP_INIT: u32 = 18;
pub const TH_DISP_PRESENT: u32 = 19;
pub const TH_DISP_KEYS: u32 = 20;

const STUB_BASE: u32 = 1000;
const FAKE_HEAP: u64 = 0x00AA_0000;

const BUILTINS: &[(u32, &str)] = &[
    (TH_WRITEFILE, "kernel32!WriteFile"),
    (TH_EXITPROCESS, "kernel32!ExitProcess"),
    (TH_GETLASTERROR, "kernel32!GetLastError"),
    (TH_SETLASTERROR, "kernel32!SetLastError"),
    (TH_GETSTDHANDLE, "kernel32!GetStdHandle"),
    (TH_VIRTUALALLOC, "kernel32!VirtualAlloc"),
    (TH_VIRTUALFREE, "kernel32!VirtualFree"),
    (TH_GETMODULEHANDLEA, "kernel32!GetModuleHandleA"),
    (TH_GETMODULEHANDLEW, "kernel32!GetModuleHandleW"),
    (TH_GETPROCESSHEAP, "kernel32!GetProcessHeap"),
    (TH_HEAPALLOC, "kernel32!HeapAlloc"),
    (TH_HEAPFREE, "kernel32!HeapFree"),
    (TH_QUERYPERFCOUNTER, "kernel32!QueryPerformanceCounter"),
    (TH_QUERYPERFFREQ, "kernel32!QueryPerformanceFrequency"),
    (TH_GETTICKCOUNT64, "kernel32!GetTickCount64"),
    (TH_GETTICKCOUNT, "kernel32!GetTickCount"),
    (TH_SLEEP, "kernel32!Sleep"),
    (TH_GETASYNCKEYSTATE, "user32!GetAsyncKeyState"),
    (TH_DISP_INIT, "simorgh!SimorghInit"),
    (TH_DISP_PRESENT, "simorgh!SimorghPresent"),
    (TH_DISP_KEYS, "simorgh!SimorghGetKeys"),
];

/// Register all built-in thunks on the CPU so direct calls work.
pub fn register_builtins(cpu: &mut Cpu) {
    for &(id, name) in BUILTINS {
        cpu.thunks.insert(THUNK_BASE + id as u64 * THUNK_STRIDE, id);
        cpu.thunks.insert(THUNK_BASE32 + id as u64 * THUNK_STRIDE, id);
        cpu.thunk_labels.insert(id, name.to_string());
    }
}

/// Read Win32 argument `n` using the guest's calling convention.
/// x64: RCX/RDX/R8/R9. x86 (stdcall): stack above the return address.
fn arg(cpu: &Cpu, n: u64) -> u64 {
    if cpu.mode == 32 {
        cpu.mem.r32(cpu.r[crate::cpu::RSP].wrapping_add(4 + n * 4)) as u64
    } else {
        match n { 0 => cpu.r[RCX], 1 => cpu.r[RDX], 2 => cpu.r[8], 3 => cpu.r[9], _ => 0 }
    }
}

/// Number of stack arguments a stdcall API cleans up itself (x86 only).
pub fn stdcall_nargs(id: u32) -> u64 {
    match id {
        TH_WRITEFILE => 5,
        TH_EXITPROCESS => 1,
        TH_GETLASTERROR => 0,
        TH_SETLASTERROR => 1,
        TH_GETSTDHANDLE => 1,
        TH_VIRTUALALLOC => 4,
        TH_VIRTUALFREE => 3,
        TH_GETMODULEHANDLEA | TH_GETMODULEHANDLEW => 1,
        TH_GETPROCESSHEAP => 0,
        TH_HEAPALLOC => 3,
        TH_HEAPFREE => 3,
        TH_QUERYPERFCOUNTER => 1,
        TH_QUERYPERFFREQ => 1,
        TH_GETTICKCOUNT64 => 0,
        TH_GETTICKCOUNT => 0,
        TH_SLEEP => 1,
        TH_GETASYNCKEYSTATE => 1,
        TH_DISP_INIT => 2,
        TH_DISP_PRESENT => 1,
        TH_DISP_KEYS => 0,
        _ => 0,
    }
}

fn builtin_id(func: &str) -> Option<u32> {
    Some(match func {
        "WriteFile" => TH_WRITEFILE,
        "ExitProcess" => TH_EXITPROCESS,
        "GetLastError" => TH_GETLASTERROR,
        "SetLastError" => TH_SETLASTERROR,
        "GetStdHandle" => TH_GETSTDHANDLE,
        "VirtualAlloc" => TH_VIRTUALALLOC,
        "VirtualFree" => TH_VIRTUALFREE,
        "GetModuleHandleA" => TH_GETMODULEHANDLEA,
        "GetModuleHandleW" => TH_GETMODULEHANDLEW,
        "GetProcessHeap" => TH_GETPROCESSHEAP,
        "HeapAlloc" => TH_HEAPALLOC,
        "HeapFree" => TH_HEAPFREE,
        "QueryPerformanceCounter" => TH_QUERYPERFCOUNTER,
        "QueryPerformanceFrequency" => TH_QUERYPERFFREQ,
        "GetTickCount64" => TH_GETTICKCOUNT64,
        "GetTickCount" => TH_GETTICKCOUNT,
        "Sleep" => TH_SLEEP,
        "GetAsyncKeyState" => TH_GETASYNCKEYSTATE,
        "SimorghInit" => TH_DISP_INIT,
        "SimorghPresent" => TH_DISP_PRESENT,
        "SimorghGetKeys" => TH_DISP_KEYS,
        _ => return None,
    })
}

/// Resolve a PE's import table against the built-in API set and patch the IAT.
/// Unknown imports get a stub thunk that warns once and returns 0, so the
/// program degrades gracefully instead of crashing on an unmapped address.
/// Returns the list of unresolved "dll!function" names.
pub fn resolve_imports(cpu: &mut Cpu, pe: &PeFile) -> Vec<String> {
    let ptr_size: u64 = if pe.arch.bits() == 64 { 8 } else { 4 };
    let thunk_base = if pe.arch.bits() == 64 { THUNK_BASE } else { THUNK_BASE32 };
    let mut unresolved = Vec::new();
    let mut next_stub = STUB_BASE;
    for imp in &pe.imports {
        for (i, func) in imp.functions.iter().enumerate() {
            let id = match builtin_id(func) {
                Some(id) => id,
                None => {
                    let id = next_stub;
                    next_stub += 1;
                    let label = format!("{}!{}", imp.dll, func);
                    cpu.thunk_labels.insert(id, label.clone());
                    unresolved.push(label);
                    id
                }
            };
            let addr = thunk_base + id as u64 * THUNK_STRIDE;
            cpu.thunks.insert(addr, id);
            let slot = pe.image_base + imp.iat_rva as u64 + i as u64 * ptr_size;
            cpu.mem.write_sz(slot, ptr_size as u8, addr);
        }
    }
    unresolved
}

/// Bump allocator shared by VirtualAlloc / HeapAlloc / syscall-alloc.
/// Pages are fresh (zeroed) and never reused, which matches HEAP_ZERO_MEMORY
/// semantics and keeps the model simple and safe.
fn alloc(cpu: &mut Cpu, size: u64) -> u64 {
    let rounded = (size + PAGE - 1) & !(PAGE - 1);
    let ptr = cpu.alloc_brk;
    cpu.mem.map(ptr, rounded.max(PAGE));
    cpu.alloc_brk = ptr.wrapping_add(rounded.max(PAGE));
    ptr
}

fn emit(cpu: &mut Cpu, data: &[u8]) {
    cpu.output.extend_from_slice(data);
    if cpu.echo_stdout {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(data);
        let _ = out.flush();
    }
}

/// Execute a Win32 thunk. Returns the value placed in RAX.
/// Arguments are read via `arg`, which honors x64 register vs x86 stdcall
/// stack conventions transparently.
pub fn dispatch_thunk(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_WRITEFILE => {
            // handle, buf, len, lpNumberOfBytesWritten, lpOverlapped
            let buf = arg(cpu, 1);
            let len = arg(cpu, 2);
            let written = arg(cpu, 3);
            let data = cpu.mem.read(buf, len as usize);
            emit(cpu, &data);
            if written != 0 {
                cpu.mem.w32(written, data.len() as u32);
            }
            1
        }
        TH_EXITPROCESS => {
            cpu.exit_code = Some(arg(cpu, 0) as u32);
            cpu.halted = true;
            0
        }
        TH_GETLASTERROR => cpu.last_error as u64,
        TH_SETLASTERROR => {
            cpu.last_error = arg(cpu, 0) as u32;
            0
        }
        TH_GETSTDHANDLE => {
            // DWORD nStdHandle (-10/-11/-12) → sign-extended pseudo-handle
            crate::cpu::sext(arg(cpu, 0) & 0xFFFF_FFFF, 4)
        }
        TH_VIRTUALALLOC => {
            let addr = arg(cpu, 0);
            let size = arg(cpu, 1);
            if addr == 0 {
                alloc(cpu, size)
            } else {
                cpu.mem.map(addr, (size + PAGE - 1) & !(PAGE - 1));
                addr
            }
        }
        TH_VIRTUALFREE => 1,
        TH_GETMODULEHANDLEA | TH_GETMODULEHANDLEW => {
            if arg(cpu, 0) == 0 { cpu.image_base } else { 0 }
        }
        TH_GETPROCESSHEAP => FAKE_HEAP,
        TH_HEAPALLOC => alloc(cpu, arg(cpu, 2)),
        TH_HEAPFREE => 1,
        TH_QUERYPERFCOUNTER => {
            let ptr = arg(cpu, 0);
            let ns = cpu.start.elapsed().as_nanos() as u64;
            if ptr != 0 { cpu.mem.w64(ptr, ns); }
            1
        }
        TH_QUERYPERFFREQ => {
            let ptr = arg(cpu, 0);
            if ptr != 0 { cpu.mem.w64(ptr, 1_000_000_000); } // nanosecond resolution
            1
        }
        TH_GETTICKCOUNT64 => cpu.start.elapsed().as_millis() as u64,
        TH_GETTICKCOUNT => cpu.start.elapsed().as_millis() as u32 as u64,
        TH_SLEEP => {
            let ms = arg(cpu, 0);
            if ms > 0 { std::thread::sleep(std::time::Duration::from_millis(ms.min(1000))); }
            0
        }
        TH_GETASYNCKEYSTATE => {
            let vk = arg(cpu, 0) & 0xFFFF;
            let bit = match vk {
                0x25 => crate::display::KEY_LEFT, 0x26 => crate::display::KEY_UP,
                0x27 => crate::display::KEY_RIGHT, 0x28 => crate::display::KEY_DOWN,
                0x20 => crate::display::KEY_SPACE, 0x1B => crate::display::KEY_ESC,
                _ => 0,
            };
            let keys = cpu.display.as_ref().map(|d| d.lock().unwrap().keys).unwrap_or(0);
            if keys & bit != 0 { 0x8000 } else { 0 }
        }
        TH_DISP_INIT => {
            let (w, h) = (arg(cpu, 0) as u32, arg(cpu, 1) as u32);
            if let Some(d) = &cpu.display { d.lock().unwrap().init(w, h); }
            0
        }
        TH_DISP_PRESENT => {
            let ptr = arg(cpu, 0);
            if let Some(d) = &cpu.display {
                let (w, h) = { let s = d.lock().unwrap(); (s.width, s.height) };
                let n = (w as usize) * (h as usize) * 4;
                if n > 0 {
                    let pixels = cpu.mem.read(ptr, n);
                    d.lock().unwrap().present(&pixels);
                }
            }
            1
        }
        TH_DISP_KEYS => cpu.display.as_ref().map(|d| d.lock().unwrap().keys as u64).unwrap_or(0),
        _ => {
            // Unimplemented API stub: warn once, return 0 (graceful degradation).
            let label = cpu.thunk_labels.get(&id).cloned()
                .unwrap_or_else(|| format!("thunk#{id}"));
            let msg = format!("unimplemented Win32 API called: {label} (returned 0)");
            if !cpu.warnings.contains(&msg) {
                cpu.warnings.push(msg);
            }
            0
        }
    }
}

/// NT-style syscall bridge (SYSCALL instruction).
/// RAX = number; args RDI, RSI, RDX, R10, R8, R9.
///   1 = write(handle, buf, len)   2 = exit(code)   3 = alloc(size) -> ptr
pub fn syscall(cpu: &mut Cpu) -> Result<()> {
    let nr = cpu.r[RAX];
    match nr {
        1 => {
            let data = cpu.mem.read(cpu.r[RSI], cpu.r[RDX] as usize);
            emit(cpu, &data);
            cpu.r[RAX] = data.len() as u64;
        }
        2 => {
            cpu.exit_code = Some(cpu.r[RDI] as u32);
            cpu.halted = true;
        }
        3 => {
            let ptr = alloc(cpu, cpu.r[RDI]);
            cpu.r[RAX] = ptr;
        }
        _ => return Err(Error::Unsupported(format!("syscall {nr}"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    #[test]
    fn writefile_uses_r8_r9() {
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        cpu.mem.write(0x5000, b"abcd");
        cpu.r[RDX] = 0x5000;      // buf
        cpu.r[8] = 4;             // len  (R8, NOT RBX)
        cpu.r[9] = 0x6000;        // written*
        let ret = dispatch_thunk(&mut cpu, TH_WRITEFILE);
        assert_eq!(ret, 1);
        assert_eq!(cpu.output, b"abcd");
        assert_eq!(cpu.mem.r32(0x6000), 4);
    }

    #[test]
    fn exit_process_sets_code() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 42;
        dispatch_thunk(&mut cpu, TH_EXITPROCESS);
        assert_eq!(cpu.exit_code, Some(42));
        assert!(cpu.halted);
    }

    #[test]
    fn syscall_write_exit() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.write(0x7000, b"hi");
        cpu.r[RAX] = 1; cpu.r[RSI] = 0x7000; cpu.r[RDX] = 2;
        syscall(&mut cpu).unwrap();
        assert_eq!(cpu.r[RAX], 2);
        assert_eq!(cpu.output, b"hi");
        cpu.r[RAX] = 2; cpu.r[RDI] = 7;
        syscall(&mut cpu).unwrap();
        assert_eq!(cpu.exit_code, Some(7));
        assert!(cpu.halted);
    }

    #[test]
    fn alloc_is_zeroed_and_bumps() {
        let mut cpu = Cpu::new(GuestMemory::new());
        let p1 = alloc(&mut cpu, 100);
        let p2 = alloc(&mut cpu, 100);
        assert!(p2 > p1);
        assert_eq!(cpu.mem.r64(p1), 0);
    }
}
