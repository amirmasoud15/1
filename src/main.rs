//! Simorgh command-line interface — one unified binary, zero dependencies.
//!
//! Commands:
//!   simorgh run <file.exe> [--echo] [--max-steps N]   execute a Windows PE
//!   simorgh info <file.exe>                           inspect a PE (any arch)
//!   simorgh selftest                                  run built-in CPU/PE tests
//!   simorgh doctor                                    host readiness report
//!   simorgh version                                   print version
//!   simorgh help                                      show help

use std::process::ExitCode;

use simorgh::{self, pe::PeFile};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("help");
    let rest = &args[1..];
    match cmd {
        "run" => cmd_run(rest),
        "info" => cmd_info(rest),
        "selftest" => cmd_selftest(),
        "doctor" => cmd_doctor(),
        "version" | "--version" | "-V" => { println!("simorgh {VERSION}"); ExitCode::SUCCESS }
        "help" | "--help" | "-h" => { print_help(); ExitCode::SUCCESS }
        other => { eprintln!("unknown command: {other}\n"); print_help(); ExitCode::FAILURE }
    }
}

fn print_help() {
    println!("Simorgh {VERSION} — a unified, from-scratch Windows runtime for Linux (Rust, no Wine)");
    println!();
    println!("USAGE:");
    println!("  simorgh run <file.exe> [--echo] [--max-steps N]   Execute a Windows x64/x86 PE");
    println!("  simorgh info <file.exe>                           Inspect a PE (x86/x64/ARM64)");
    println!("  simorgh selftest                                  Run built-in correctness tests");
    println!("  simorgh doctor                                    Host readiness report");
    println!("  simorgh version                                   Print version");
    println!("  simorgh help                                      Show this help");
    println!();
    println!("NOTE: This is a from-scratch interpreter core. It runs x64 and x86 PE programs");
    println!("      that use the implemented Win32 API subset; it is not yet full Windows parity.");
}

fn flag_value(rest: &[String], name: &str) -> Option<String> {
    rest.iter().position(|a| a == name).and_then(|i| rest.get(i + 1)).cloned()
}
fn has_flag(rest: &[String], name: &str) -> bool { rest.iter().any(|a| a == name) }

fn cmd_run(rest: &[String]) -> ExitCode {
    let path = match rest.iter().find(|a| !a.starts_with("--")) {
        Some(p) => p,
        None => { eprintln!("usage: simorgh run <file.exe> [--echo] [--max-steps N]"); return ExitCode::FAILURE; }
    };
    let echo = has_flag(rest, "--echo");
    let max_steps: u64 = flag_value(rest, "--max-steps").and_then(|s| s.parse().ok()).unwrap_or(5_000_000);
    let raw = match std::fs::read(path) {
        Ok(r) => r,
        Err(e) => { eprintln!("cannot read {path}: {e}"); return ExitCode::FAILURE; }
    };
    match simorgh::run_pe_bytes(raw, echo, max_steps) {
        Ok(rep) => {
            if !echo && !rep.output.is_empty() {
                use std::io::Write;
                let _ = std::io::stdout().lock().write_all(&rep.output);
            }
            for w in &rep.unresolved_imports { eprintln!("warning: unresolved import {w} (stubbed to 0)"); }
            for w in &rep.warnings { eprintln!("warning: {w}"); }
            eprintln!("[simorgh] {} steps, exit code {:?}", rep.steps, rep.exit_code);
            match rep.exit_code { Some(0) => ExitCode::SUCCESS, Some(_) => ExitCode::FAILURE, None => ExitCode::SUCCESS }
        }
        Err(e) => { eprintln!("error: {e}"); ExitCode::FAILURE }
    }
}

fn cmd_info(rest: &[String]) -> ExitCode {
    let path = match rest.first() {
        Some(p) => p,
        None => { eprintln!("usage: simorgh info <file.exe>"); return ExitCode::FAILURE; }
    };
    let raw = match std::fs::read(path) { Ok(r) => r, Err(e) => { eprintln!("cannot read {path}: {e}"); return ExitCode::FAILURE; } };
    let pe = match PeFile::parse(raw) { Ok(p) => p, Err(e) => { eprintln!("error: {e}"); return ExitCode::FAILURE; } };
    println!("file:        {path}");
    println!("arch:        {} (machine 0x{:04x})", pe.arch.name(), pe.machine);
    println!("arm64ec:     {}", pe.arm64ec);
    println!("subsystem:   {} ({})", pe.subsystem, subsystem_name(pe.subsystem));
    println!("image base:  0x{:x}", pe.image_base);
    println!("entry rva:   0x{:x}  (VA 0x{:x})", pe.entry_rva, pe.entry_address());
    println!("image size:  0x{:x}", pe.size_of_image);
    println!("sections:    {}", pe.sections.len());
    for s in &pe.sections {
        println!("  {:<8} rva=0x{:08x} vsize=0x{:08x} raw=0x{:08x} chars=0x{:08x}",
            s.name, s.virtual_address, s.virtual_size, s.raw_size, s.characteristics);
    }
    println!("imports:     {}", pe.imports.len());
    for imp in &pe.imports {
        println!("  {} ({} functions)", imp.dll, imp.functions.len());
        for f in &imp.functions { println!("    {f}"); }
    }
    ExitCode::SUCCESS
}

fn subsystem_name(s: u16) -> &'static str {
    match s {
        1 => "native", 2 => "Windows GUI", 3 => "Windows console",
        7 => "POSIX console", 9 => "Windows CE GUI", 10 => "EFI application",
        11 => "EFI boot service", 12 => "EFI runtime", 13 => "EFI ROM",
        14 => "Xbox", 16 => "Windows boot application", _ => "unknown",
    }
}

fn cmd_selftest() -> ExitCode {
    println!("Simorgh {VERSION} — built-in self-tests");
    let results = simorgh::selftest::run_all();
    let mut all = true;
    for r in &results {
        let mark = if r.passed { "PASS" } else { "FAIL" };
        println!("  [{mark}] {:<16} {}", r.name, r.detail);
        if !r.passed { all = false; }
    }
    let passed = results.iter().filter(|r| r.passed).count();
    println!("\n{}/{} tests passed", passed, results.len());
    if all { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn cmd_doctor() -> ExitCode {
    println!("Simorgh {VERSION} — host readiness report");
    println!("  host OS:        {}", std::env::consts::OS);
    println!("  host arch:      {}", std::env::consts::ARCH);
    println!("  guest support:  x64 + x86 interpreter (runs on any host arch, incl. ARM64)");
    println!("  dependencies:   none (std-only Rust, no Wine/Proton/external translator)");
    if let Ok(v) = std::fs::read_to_string("/proc/version") {
        println!("  kernel:         {}", v.trim());
    }
    let apis = ["WriteFile","ExitProcess","GetLastError","SetLastError","GetStdHandle",
                "VirtualAlloc","VirtualFree","GetModuleHandleA","GetModuleHandleW",
                "GetProcessHeap","HeapAlloc","HeapFree"];
    println!("  Win32 APIs:     {} implemented", apis.len());
    println!("  syscall bridge: write / exit / alloc");
    println!("  PE loader:      PE32/PE32+ (x86/x64/ARM64 detection, imports, IAT)");
    println!();
    println!("  status: interpreter core ready — run `simorgh selftest` to verify.");
    println!("  scope:  not yet full Windows parity (GUI/DirectX/NT syscalls are roadmap).");
    ExitCode::SUCCESS
}
