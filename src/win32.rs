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
// File I/O (asset loading) + system information — what a real program needs to start.
pub const TH_CREATEFILEA: u32 = 21;
pub const TH_CREATEFILEW: u32 = 22;
pub const TH_READFILE: u32 = 23;
pub const TH_SETFILEPOINTER: u32 = 24;
pub const TH_GETFILESIZE: u32 = 25;
pub const TH_CLOSEHANDLE: u32 = 26;
pub const TH_FLUSHFILEBUFFERS: u32 = 27;
pub const TH_GETSYSTEMINFO: u32 = 28;
pub const TH_GETVERSIONEXA: u32 = 29;
pub const TH_ISPROCESSORFEATUREPRESENT: u32 = 30;
pub const TH_GETCURRENTPROCESSID: u32 = 31;
pub const TH_GETCURRENTTHREADID: u32 = 32;
pub const TH_ISDEBUGGERPRESENT: u32 = 33;
pub const TH_SETUNHANDLEDEXCEPTIONFILTER: u32 = 34;
pub const TH_OUTPUTDEBUGSTRINGA: u32 = 35;
pub const TH_GETSYSTEMTIMEASFILETIME: u32 = 36;
pub const TH_GETMODULEFILENAMEA: u32 = 37;
pub const TH_GETCOMMANDLINEA: u32 = 38;
pub const TH_VIRTUALPROTECT: u32 = 39;
pub const TH_GETCURRENTPROCESS: u32 = 40;
pub const TH_GETCURRENTTHREAD: u32 = 41;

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
    (TH_CREATEFILEA, "kernel32!CreateFileA"),
    (TH_CREATEFILEW, "kernel32!CreateFileW"),
    (TH_READFILE, "kernel32!ReadFile"),
    (TH_SETFILEPOINTER, "kernel32!SetFilePointer"),
    (TH_GETFILESIZE, "kernel32!GetFileSize"),
    (TH_CLOSEHANDLE, "kernel32!CloseHandle"),
    (TH_FLUSHFILEBUFFERS, "kernel32!FlushFileBuffers"),
    (TH_GETSYSTEMINFO, "kernel32!GetSystemInfo"),
    (TH_GETVERSIONEXA, "kernel32!GetVersionExA"),
    (TH_ISPROCESSORFEATUREPRESENT, "kernel32!IsProcessorFeaturePresent"),
    (TH_GETCURRENTPROCESSID, "kernel32!GetCurrentProcessId"),
    (TH_GETCURRENTTHREADID, "kernel32!GetCurrentThreadId"),
    (TH_ISDEBUGGERPRESENT, "kernel32!IsDebuggerPresent"),
    (TH_SETUNHANDLEDEXCEPTIONFILTER, "kernel32!SetUnhandledExceptionFilter"),
    (TH_OUTPUTDEBUGSTRINGA, "kernel32!OutputDebugStringA"),
    (TH_GETSYSTEMTIMEASFILETIME, "kernel32!GetSystemTimeAsFileTime"),
    (TH_GETMODULEFILENAMEA, "kernel32!GetModuleFileNameA"),
    (TH_GETCOMMANDLINEA, "kernel32!GetCommandLineA"),
    (TH_VIRTUALPROTECT, "kernel32!VirtualProtect"),
    (TH_GETCURRENTPROCESS, "kernel32!GetCurrentProcess"),
    (TH_GETCURRENTTHREAD, "kernel32!GetCurrentThread"),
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
        match n {
            0 => cpu.r[RCX], 1 => cpu.r[RDX], 2 => cpu.r[8], 3 => cpu.r[9],
            // x64: args 5+ live on the stack above the 32-byte shadow space and
            // the pushed return address: [RSP + 8 (ret) + 32 (shadow) + (n-4)*8].
            _ => cpu.mem.r64(cpu.r[crate::cpu::RSP].wrapping_add(40 + (n - 4) * 8)),
        }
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
        TH_CREATEFILEA | TH_CREATEFILEW => 7,
        TH_READFILE => 5,
        TH_SETFILEPOINTER => 4,
        TH_GETFILESIZE => 2,
        TH_CLOSEHANDLE => 1,
        TH_FLUSHFILEBUFFERS => 1,
        TH_GETSYSTEMINFO => 1,
        TH_GETVERSIONEXA => 1,
        TH_ISPROCESSORFEATUREPRESENT => 1,
        TH_GETCURRENTPROCESSID => 0,
        TH_GETCURRENTTHREADID => 0,
        TH_ISDEBUGGERPRESENT => 0,
        TH_SETUNHANDLEDEXCEPTIONFILTER => 1,
        TH_OUTPUTDEBUGSTRINGA => 1,
        TH_GETSYSTEMTIMEASFILETIME => 1,
        TH_GETMODULEFILENAMEA => 3,
        TH_GETCOMMANDLINEA => 0,
        TH_VIRTUALPROTECT => 4,
        TH_GETCURRENTPROCESS => 0,
        TH_GETCURRENTTHREAD => 0,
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
        "CreateFileA" => TH_CREATEFILEA,
        "CreateFileW" => TH_CREATEFILEW,
        "ReadFile" => TH_READFILE,
        "SetFilePointer" => TH_SETFILEPOINTER,
        "GetFileSize" => TH_GETFILESIZE,
        "CloseHandle" => TH_CLOSEHANDLE,
        "FlushFileBuffers" => TH_FLUSHFILEBUFFERS,
        "GetSystemInfo" => TH_GETSYSTEMINFO,
        "GetVersionExA" => TH_GETVERSIONEXA,
        "IsProcessorFeaturePresent" => TH_ISPROCESSORFEATUREPRESENT,
        "GetCurrentProcessId" => TH_GETCURRENTPROCESSID,
        "GetCurrentThreadId" => TH_GETCURRENTTHREADID,
        "IsDebuggerPresent" => TH_ISDEBUGGERPRESENT,
        "SetUnhandledExceptionFilter" => TH_SETUNHANDLEDEXCEPTIONFILTER,
        "OutputDebugStringA" => TH_OUTPUTDEBUGSTRINGA,
        "GetSystemTimeAsFileTime" => TH_GETSYSTEMTIMEASFILETIME,
        "GetModuleFileNameA" => TH_GETMODULEFILENAMEA,
        "GetCommandLineA" => TH_GETCOMMANDLINEA,
        "VirtualProtect" => TH_VIRTUALPROTECT,
        "GetCurrentProcess" => TH_GETCURRENTPROCESS,
        "GetCurrentThread" => TH_GETCURRENTTHREAD,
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

/// Read a NUL-terminated guest string (ANSI if `wide` is false, UTF-16 else).
fn read_guest_str(cpu: &Cpu, ptr: u64, wide: bool) -> String {
    if ptr == 0 { return String::new(); }
    if wide {
        let mut out: Vec<u16> = Vec::new();
        let mut a = ptr;
        for _ in 0..4096 {
            let c = cpu.mem.r16(a);
            if c == 0 { break; }
            out.push(c); a = a.wrapping_add(2);
        }
        String::from_utf16_lossy(&out)
    } else {
        let mut out: Vec<u8> = Vec::new();
        let mut a = ptr;
        for _ in 0..4096 {
            let c = cpu.mem.r8(a);
            if c == 0 { break; }
            out.push(c); a = a.wrapping_add(1);
        }
        String::from_utf8_lossy(&out).to_string()
    }
}

/// Map a Windows guest path to a host path. Backslashes become '/'.
/// Drive `Z:` maps to the host root (Wine convention); any other drive is
/// stripped and the remainder stays relative to the working directory, so
/// game assets can be laid out under the CWD like a lightweight prefix.
fn map_guest_path(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        let drive = s.as_bytes()[0];
        s = s[2..].to_string();
        if drive == b'Z' || drive == b'z' { return s; }
    }
    while s.starts_with('/') { s.remove(0); }
    s
}

/// Execute a Win32 thunk. Returns the value placed in RAX.
/// Arguments are read via `arg`, which honors x64 register vs x86 stdcall
/// stack conventions transparently.
pub fn dispatch_thunk(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_WRITEFILE => {
            // handle, buf, len, lpNumberOfBytesWritten, lpOverlapped
            let handle = arg(cpu, 0);
            let buf = arg(cpu, 1);
            let len = arg(cpu, 2);
            let written = arg(cpu, 3);
            let data = cpu.mem.read(buf, len as usize);
            let n = if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Write;
                f.write(&data).unwrap_or(0)
            } else {
                emit(cpu, &data); data.len()
            };
            if written != 0 { cpu.mem.w32(written, n as u32); }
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
        TH_CREATEFILEA | TH_CREATEFILEW => {
            let path = read_guest_str(cpu, arg(cpu, 0), id == TH_CREATEFILEW);
            let access = arg(cpu, 1);
            let disposition = arg(cpu, 4);
            let host = map_guest_path(&path);
            let mut opts = std::fs::OpenOptions::new();
            let rd = access & 0x8000_0000 != 0;
            let wr = access & 0x4000_0000 != 0;
            opts.read(rd).write(wr);
            match disposition {
                1 => { opts.write(true).create_new(true); }          // CREATE_NEW
                2 => { opts.write(true).create(true).truncate(true); } // CREATE_ALWAYS
                4 => { opts.write(true).create(true); }              // OPEN_ALWAYS
                5 => { opts.write(true).truncate(true); }            // TRUNCATE_EXISTING
                _ => {}                                              // OPEN_EXISTING
            }
            if !rd && !wr { opts.read(true); }
            match opts.open(&host) {
                Ok(f) => { let h = cpu.next_handle; cpu.next_handle += 1; cpu.files.insert(h, f); cpu.last_error = 0; h }
                Err(_) => { cpu.last_error = 2; u64::MAX }           // INVALID_HANDLE_VALUE
            }
        }
        TH_READFILE => {
            let handle = arg(cpu, 0);
            let buf = arg(cpu, 1);
            let len = arg(cpu, 2) as usize;
            let out = arg(cpu, 3);
            if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Read;
                let mut tmp = vec![0u8; len];
                match f.read(&mut tmp) {
                    Ok(n) => { cpu.mem.write(buf, &tmp[..n]); if out != 0 { cpu.mem.w32(out, n as u32); } 1 }
                    Err(_) => { if out != 0 { cpu.mem.w32(out, 0); } cpu.last_error = 5; 0 }
                }
            } else { if out != 0 { cpu.mem.w32(out, 0); } cpu.last_error = 6; 0 }
        }
        TH_SETFILEPOINTER => {
            let handle = arg(cpu, 0);
            let lo = arg(cpu, 1) as u32 as i32 as i64;
            let hi_ptr = arg(cpu, 2);
            let method = arg(cpu, 3);
            let hi = if hi_ptr != 0 { cpu.mem.r32(hi_ptr) as i32 as i64 } else { 0 };
            let dist = (hi << 32) | (lo as u32 as i64);
            if let Some(f) = cpu.files.get_mut(&handle) {
                use std::io::Seek;
                let whence = match method {
                    1 => std::io::SeekFrom::Current(dist),
                    2 => std::io::SeekFrom::End(dist),
                    _ => std::io::SeekFrom::Start(dist.max(0) as u64),
                };
                match f.seek(whence) {
                    Ok(p) => { if hi_ptr != 0 { cpu.mem.w32(hi_ptr, (p >> 32) as u32); } p as u32 as u64 }
                    Err(_) => { cpu.last_error = 87; u64::MAX }
                }
            } else { cpu.last_error = 6; u64::MAX }
        }
        TH_GETFILESIZE => {
            let handle = arg(cpu, 0);
            let hi_ptr = arg(cpu, 1);
            if let Some(f) = cpu.files.get(&handle) {
                match f.metadata() {
                    Ok(m) => { let sz = m.len(); if hi_ptr != 0 { cpu.mem.w32(hi_ptr, (sz >> 32) as u32); } sz as u32 as u64 }
                    Err(_) => u64::MAX,
                }
            } else { u64::MAX }
        }
        TH_CLOSEHANDLE => { let h = arg(cpu, 0); cpu.files.remove(&h); 1 }
        TH_FLUSHFILEBUFFERS => {
            let h = arg(cpu, 0);
            if let Some(f) = cpu.files.get_mut(&h) { use std::io::Write; let _ = f.flush(); }
            1
        }
        TH_GETSYSTEMINFO => {
            let p = arg(cpu, 0);
            if p != 0 {
                let arch: u16 = if cpu.mode == 32 { 0 } else { 9 };
                cpu.mem.w16(p, arch); cpu.mem.w16(p + 2, 0);
                cpu.mem.w32(p + 4, 4096);
                if cpu.mode == 32 {
                    cpu.mem.w32(p + 8, 0x1_0000); cpu.mem.w32(p + 12, 0x7FFE_FFFF);
                    cpu.mem.w32(p + 16, 0xFFFF); cpu.mem.w32(p + 20, 4);
                    cpu.mem.w32(p + 24, 586); cpu.mem.w32(p + 28, 65536);
                    cpu.mem.w16(p + 32, 6); cpu.mem.w16(p + 34, 0x0100);
                } else {
                    cpu.mem.w64(p + 8, 0x1_0000); cpu.mem.w64(p + 16, 0x7FFF_FFFE_FFFF);
                    cpu.mem.w64(p + 24, 0xFFFF); cpu.mem.w32(p + 32, 4);
                    cpu.mem.w32(p + 36, 8664); cpu.mem.w32(p + 40, 65536);
                    cpu.mem.w16(p + 44, 6); cpu.mem.w16(p + 46, 0x0100);
                }
            }
            0
        }
        TH_GETVERSIONEXA => {
            let p = arg(cpu, 0);
            if p != 0 {
                cpu.mem.w32(p + 4, 10); cpu.mem.w32(p + 8, 0);
                cpu.mem.w32(p + 12, 19041); cpu.mem.w32(p + 16, 2);
                cpu.mem.write(p + 20, &[0u8; 128]);
            }
            1
        }
        TH_ISPROCESSORFEATUREPRESENT => {
            // Report the common ISA features a game probes for as present.
            match arg(cpu, 0) { 6 | 10 | 12 | 13 | 14 | 15 | 17 | 20 | 23 | 25 => 1, _ => 0 }
        }
        TH_GETCURRENTPROCESSID => 1000,
        TH_GETCURRENTTHREADID => 1001,
        TH_GETCURRENTPROCESS => u64::MAX,       // pseudo-handle (current process)
        TH_GETCURRENTTHREAD => u64::MAX - 1,    // pseudo-handle (current thread)
        TH_ISDEBUGGERPRESENT => 0,
        TH_SETUNHANDLEDEXCEPTIONFILTER => { let prev = cpu.unhandled_filter; cpu.unhandled_filter = arg(cpu, 0); prev }
        TH_OUTPUTDEBUGSTRINGA => {
            let s = read_guest_str(cpu, arg(cpu, 0), false);
            let msg = format!("[debug] {s}");
            if !cpu.warnings.contains(&msg) { cpu.warnings.push(msg); }
            0
        }
        TH_GETSYSTEMTIMEASFILETIME => {
            let p = arg(cpu, 0);
            if p != 0 {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                let ft = (now.as_secs() + 11_644_473_600) * 10_000_000 + (now.subsec_nanos() as u64) / 100;
                cpu.mem.w64(p, ft);
            }
            0
        }
        TH_GETMODULEFILENAMEA => {
            let buf = arg(cpu, 1);
            let cap = arg(cpu, 2) as usize;
            let name = b"C:\\game\\game.exe";
            let n = name.len().min(cap.saturating_sub(1));
            if buf != 0 && cap > 0 { cpu.mem.write(buf, &name[..n]); cpu.mem.w8(buf + n as u64, 0); }
            n as u64
        }
        TH_GETCOMMANDLINEA => {
            if cpu.cmdline_ptr == 0 {
                let s = b"game.exe\0";
                let p = alloc(cpu, s.len() as u64);
                cpu.mem.write(p, s);
                cpu.cmdline_ptr = p;
            }
            cpu.cmdline_ptr
        }
        TH_VIRTUALPROTECT => {
            let old = arg(cpu, 3);
            if old != 0 { cpu.mem.w32(old, 0x40); } // PAGE_EXECUTE_READWRITE
            1
        }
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

    /// Unique temp path for file-I/O tests (no external crates).
    fn temp_path(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        p.push(format!("simorgh_test_{tag}_{}_{n}.bin", std::process::id()));
        p
    }

    #[test]
    fn createfile_readfile_closehandle() {
        let path = temp_path("read");
        std::fs::write(&path, b"HELLO-ASSET-1234").unwrap();
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        // guest path string "C:\<hostpath>" -> map_guest_path strips drive + leading slash
        let guest_path = format!("Z:\\{}", path.display());
        cpu.mem.write(0x4000, guest_path.as_bytes());
        cpu.mem.w8(0x4000 + guest_path.len() as u64, 0);
        cpu.r[RCX] = 0x4000;          // lpFileName
        cpu.r[RDX] = 0x8000_0000;     // GENERIC_READ
        cpu.r[8] = 0;                 // share
        cpu.r[9] = 0;                 // security
        // disposition is arg4 (stack on x64 beyond R9) — set via stack
        cpu.r[crate::cpu::RSP] = 0x9000;
        cpu.mem.w64(0x9000 + 40, 3);  // arg4 = OPEN_EXISTING at [rsp+ret8+shadow32]
        let h = dispatch_thunk(&mut cpu, TH_CREATEFILEA);
        assert_ne!(h, u64::MAX, "CreateFileA failed: {:?}", cpu.last_error);
        // ReadFile(h, buf, 16, &read, 0)
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 16; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);  // arg4 = lpOverlapped = 0
        let ok = dispatch_thunk(&mut cpu, TH_READFILE);
        assert_eq!(ok, 1);
        assert_eq!(cpu.mem.r32(0x6000), 16);
        assert_eq!(&cpu.mem.read(0x5000, 16), b"HELLO-ASSET-1234");
        // CloseHandle
        cpu.r[RCX] = h;
        assert_eq!(dispatch_thunk(&mut cpu, TH_CLOSEHANDLE), 1);
        assert!(!cpu.files.contains_key(&h));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writefile_to_handle_then_getsize_setpointer() {
        let path = temp_path("write");
        let mut cpu = Cpu::new(GuestMemory::new());
        register_builtins(&mut cpu);
        let guest_path = format!("Z:\\{}", path.display());
        cpu.mem.write(0x4000, guest_path.as_bytes());
        cpu.mem.w8(0x4000 + guest_path.len() as u64, 0);
        cpu.r[crate::cpu::RSP] = 0x9000;
        cpu.r[RCX] = 0x4000; cpu.r[RDX] = 0xC000_0000; // GENERIC_READ|GENERIC_WRITE
        cpu.mem.w64(0x9000 + 40, 2);  // CREATE_ALWAYS
        let h = dispatch_thunk(&mut cpu, TH_CREATEFILEA);
        assert_ne!(h, u64::MAX);
        // WriteFile(h, "DATA", 4, &written, 0)
        cpu.mem.write(0x5000, b"DATA");
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 4; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_WRITEFILE), 1);
        assert_eq!(cpu.mem.r32(0x6000), 4);
        // GetFileSize(h, &high)
        cpu.r[RCX] = h; cpu.r[RDX] = 0x7000;
        let sz = dispatch_thunk(&mut cpu, TH_GETFILESIZE);
        assert_eq!(sz, 4);
        // SetFilePointer(h, 0, 0, FILE_BEGIN) then ReadFile back
        cpu.r[RCX] = h; cpu.r[RDX] = 0; cpu.r[8] = 0; cpu.r[9] = 0;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETFILEPOINTER), 0);
        cpu.r[RCX] = h; cpu.r[RDX] = 0x5000; cpu.r[8] = 4; cpu.r[9] = 0x6000;
        cpu.mem.w64(0x9000 + 40, 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_READFILE), 1);
        assert_eq!(&cpu.mem.read(0x5000, 4), b"DATA");
        cpu.r[RCX] = h; dispatch_thunk(&mut cpu, TH_CLOSEHANDLE);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn getsysteminfo_x64() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mode = 64;
        cpu.r[RCX] = 0x8000;
        dispatch_thunk(&mut cpu, TH_GETSYSTEMINFO);
        assert_eq!(cpu.mem.r16(0x8000), 9);          // PROCESSOR_ARCHITECTURE_AMD64
        assert_eq!(cpu.mem.r32(0x8004), 4096);       // page size
        assert_eq!(cpu.mem.r32(0x8000 + 32), 4);     // num processors
        assert_eq!(cpu.mem.r32(0x8000 + 40), 65536); // allocation granularity
    }

    #[test]
    fn getversionex_and_processor_feature() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 0x8000;
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETVERSIONEXA), 1);
        assert_eq!(cpu.mem.r32(0x8004), 10);  // major
        assert_eq!(cpu.mem.r32(0x8010), 2);   // VER_PLATFORM_WIN32_NT
        cpu.r[RCX] = 10;                      // PF_XMMI64_INSTRUCTIONS_AVAILABLE (SSE2)
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISPROCESSORFEATUREPRESENT), 1);
        cpu.r[RCX] = 9999;                    // unknown feature
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISPROCESSORFEATUREPRESENT), 0);
    }

    #[test]
    fn virtualprotect_and_pseudo_handles() {
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.r[RCX] = 0x1000; cpu.r[RDX] = 4096; cpu.r[8] = 0x20; cpu.r[9] = 0x9000;
        assert_eq!(dispatch_thunk(&mut cpu, TH_VIRTUALPROTECT), 1);
        assert_eq!(cpu.mem.r32(0x9000), 0x40); // old protect = EXECUTE_READWRITE
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETCURRENTPROCESS), u64::MAX);
        assert_eq!(dispatch_thunk(&mut cpu, TH_ISDEBUGGERPRESENT), 0);
        assert_eq!(dispatch_thunk(&mut cpu, TH_GETCURRENTPROCESSID), 1000);
        // SetUnhandledExceptionFilter returns the previously registered filter.
        cpu.r[RCX] = 0x1234;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETUNHANDLEDEXCEPTIONFILTER), 0);
        cpu.r[RCX] = 0x5678;
        assert_eq!(dispatch_thunk(&mut cpu, TH_SETUNHANDLEDEXCEPTIONFILTER), 0x1234);
        assert_eq!(cpu.unhandled_filter, 0x5678);
    }
}
