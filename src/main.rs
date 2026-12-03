//! Simorgh command-line interface — one unified binary, zero dependencies.
//!
//! Commands:
//!   simorgh run <file.exe> [--echo] [--max-steps N]   execute a Windows PE
//!   simorgh profile <file.exe> [--top K] [--json]     hotspot profile of a run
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
        "profile" => cmd_profile(rest),
        "game" => cmd_game(rest),
        "desktop" => cmd_desktop(rest),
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
    println!("  simorgh run <file.exe> [--echo] [--max-steps N] [--jit|--no-jit]");
    println!("                                                    Execute a Windows x64/x86 PE");
    println!("  simorgh profile <file.exe> [--max-steps N] [--top K] [--json]");
    println!("                                                    Report Win32/JIT hotspots of a run");
    println!("  simorgh game <file.exe> [--port N] [--max-steps N]");
    println!("                                                    Run a PE with a live display");
    println!("  simorgh desktop [--port N] [--width W] [--height H]");
    println!("                                                    Windows 11-style desktop shell");
    println!("  simorgh info <file.exe>                           Inspect a PE (x86/x64/ARM64)");
    println!("  simorgh selftest                                  Run built-in correctness tests");
    println!("  simorgh doctor                                    Host readiness report");
    println!("  simorgh version                                   Print version");
    println!("  simorgh help                                      Show this help");
    println!();
    println!("JIT:  on x86-64 hosts a block dynarec (with block chaining) accelerates hot");
    println!("      loops ~70x over the interpreter; --no-jit forces the portable interpreter.");
    println!("GAME: `simorgh game` serves a software framebuffer over HTTP (browser canvas)");
    println!("      and reports measured guest FPS. Open the printed URL to play.");
    println!("DESKTOP: `simorgh desktop` serves a Windows 11-style shell (File Explorer,");
    println!("      Settings, Start menu, taskbar) rendered in software. Open the URL.");
    println!("PROF: per-app tuning lives in `<file.exe>.simorgh` (key = value), loaded");
    println!("      automatically by run/game; CLI flags override it. SIMORGH_THREADS=N");
    println!("      sets host rasterizer workers (1 = serial).");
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
    let prof = simorgh::appprofile::load(path);
    if let Some(p) = &prof { eprintln!("[simorgh] loaded profile {}", p.source); }
    let echo = has_flag(rest, "--echo") || prof.as_ref().and_then(|p| p.echo).unwrap_or(false);
    let max_steps: u64 = flag_value(rest, "--max-steps").and_then(|s| s.parse().ok())
        .or_else(|| prof.as_ref().and_then(|p| p.max_steps)).unwrap_or(50_000_000);
    let use_jit = if has_flag(rest, "--no-jit") { false }
        else if has_flag(rest, "--jit") { true }
        else { prof.as_ref().and_then(|p| p.jit).unwrap_or(true) };
    if let Some(t) = prof.as_ref().and_then(|p| p.threads) { std::env::set_var("SIMORGH_THREADS", t.to_string()); }
    let raw = match std::fs::read(path) {
        Ok(r) => r,
        Err(e) => { eprintln!("cannot read {path}: {e}"); return ExitCode::FAILURE; }
    };
    let fmt = PeFile::sniff_format(&raw);
    if !fmt.starts_with("Windows PE") {
        eprintln!("error: {path} is {fmt}");
        eprintln!("hint: Simorgh runs 32/64-bit Windows PE files; try `simorgh info {path}`.");
        return ExitCode::FAILURE;
    }
    let exe_name = std::path::Path::new(path).file_name()
        .map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| String::from("app.exe"));
    match simorgh::run_pe_named(raw, &exe_name, echo, max_steps, use_jit) {
        Ok(rep) => {
            if !echo && !rep.output.is_empty() {
                use std::io::Write;
                let _ = std::io::stdout().lock().write_all(&rep.output);
            }
            for w in &rep.unresolved_imports { eprintln!("warning: unresolved import {w} (stubbed to 0)"); }
            for w in &rep.warnings { eprintln!("warning: {w}"); }
            eprintln!("[simorgh] {} steps, exit code {:?}", rep.steps, rep.exit_code);
            if let Some((c, h, f)) = rep.jit_stats {
                eprintln!("[simorgh] JIT: {c} blocks compiled, {h} cache hits, {f} interpreter fallbacks");
            }
            match rep.exit_code {
                Some(0) | None => ExitCode::SUCCESS,
                Some(c) => ExitCode::from((c & 0xFF) as u8),
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            if e.to_string().contains("step limit") {
                eprintln!("hint: raise --max-steps (or set max_steps in {path}.simorgh).");
            }
            ExitCode::FAILURE
        }
    }
}

fn cmd_profile(rest: &[String]) -> ExitCode {
    let path = match rest.iter().find(|a| !a.starts_with("--")) {
        Some(p) => p,
        None => { eprintln!("usage: simorgh profile <file.exe> [--max-steps N] [--top K] [--json]"); return ExitCode::FAILURE; }
    };
    let prof = simorgh::appprofile::load(path);
    let max_steps: u64 = flag_value(rest, "--max-steps").and_then(|s| s.parse().ok())
        .or_else(|| prof.as_ref().and_then(|p| p.max_steps)).unwrap_or(50_000_000);
    let top: usize = flag_value(rest, "--top").and_then(|s| s.parse().ok()).unwrap_or(12);
    let json = has_flag(rest, "--json");
    if let Some(t) = prof.as_ref().and_then(|p| p.threads) { std::env::set_var("SIMORGH_THREADS", t.to_string()); }
    let raw = match std::fs::read(path) { Ok(r) => r, Err(e) => { eprintln!("cannot read {path}: {e}"); return ExitCode::FAILURE; } };
    let fmt = PeFile::sniff_format(&raw);
    if !fmt.starts_with("Windows PE") { eprintln!("error: {path} is {fmt}"); return ExitCode::FAILURE; }
    let exe_name = std::path::Path::new(path).file_name()
        .map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| String::from("app.exe"));
    match simorgh::profile::run_profiled(raw, &exe_name, max_steps, top) {
        Ok(rep) => {
            if json { println!("{}", rep.to_json()); }
            else { print!("{}", rep.render(top)); }
            ExitCode::SUCCESS
        }
        Err(e) => { eprintln!("error: {e}"); ExitCode::FAILURE }
    }
}

fn cmd_game(rest: &[String]) -> ExitCode {
    let path = match rest.iter().find(|a| !a.starts_with("--")) {
        Some(p) => p,
        None => { eprintln!("usage: simorgh game <file.exe> [--port N] [--max-steps N]"); return ExitCode::FAILURE; }
    };
    let prof = simorgh::appprofile::load(path);
    if let Some(p) = &prof { eprintln!("[simorgh] loaded profile {}", p.source); }
    let port: u16 = flag_value(rest, "--port").and_then(|s| s.parse().ok())
        .or_else(|| prof.as_ref().and_then(|p| p.port)).unwrap_or(8080);
    let max_steps: u64 = flag_value(rest, "--max-steps").and_then(|s| s.parse().ok())
        .or_else(|| prof.as_ref().and_then(|p| p.max_steps)).unwrap_or(2_000_000_000);
    if let Some(t) = prof.as_ref().and_then(|p| p.threads) { std::env::set_var("SIMORGH_THREADS", t.to_string()); }
    let raw = match std::fs::read(path) {
        Ok(r) => r,
        Err(e) => { eprintln!("cannot read {path}: {e}"); return ExitCode::FAILURE; }
    };
    let fmt = PeFile::sniff_format(&raw);
    if !fmt.starts_with("Windows PE") { eprintln!("error: {path} is {fmt}"); return ExitCode::FAILURE; }
    let display = simorgh::display::new_shared();
    let _server = simorgh::display::serve(display.clone(), port);
    eprintln!("[simorgh] game display: http://0.0.0.0:{port}  (open in a browser to play)");
    eprintln!("[simorgh] running {path} with JIT + live framebuffer…");
    let started = std::time::Instant::now();
    let exe_name = std::path::Path::new(path).file_name()
        .map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| String::from("app.exe"));
    match simorgh::run_pe_game_named(raw, &exe_name, display.clone(), max_steps) {
        Ok(rep) => {
            for w in &rep.unresolved_imports { eprintln!("warning: unresolved import {w} (stubbed to 0)"); }
            for w in &rep.warnings { eprintln!("warning: {w}"); }
            let secs = started.elapsed().as_secs_f64();
            eprintln!("[simorgh] {} steps in {:.2}s, exit code {:?}", rep.steps, secs, rep.exit_code);
            {
                // Scope the lock guard so it is released before the idle loop
                // (otherwise the display mutex stays held and the server hangs).
                let s = display.lock().unwrap();
                eprintln!("[simorgh] frames presented: {} · measured guest FPS: {:.1} · {}×{}",
                    s.frames, s.fps(), s.width, s.height);
            }
            if let Some((c, h, f)) = rep.jit_stats {
                eprintln!("[simorgh] JIT: {c} blocks compiled, {h} cache hits, {f} fallbacks");
            }
            // Keep the server alive so the last frame stays viewable.
            eprintln!("[simorgh] display still live at http://0.0.0.0:{port} — press Ctrl+C to stop.");
            loop { std::thread::sleep(std::time::Duration::from_secs(3600)); }
        }
        Err(e) => { eprintln!("error: {e}"); ExitCode::FAILURE }
    }
}

fn cmd_desktop(rest: &[String]) -> ExitCode {
    let port: u16 = flag_value(rest, "--port").and_then(|s| s.parse().ok()).unwrap_or(8080);
    let w: i32 = flag_value(rest, "--width").and_then(|s| s.parse().ok()).unwrap_or(960);
    let h: i32 = flag_value(rest, "--height").and_then(|s| s.parse().ok()).unwrap_or(600);
    let w = w.max(640).min(1920); let h = h.max(480).min(1200);
    let display = simorgh::display::new_shared();
    let _server = simorgh::display::serve(display.clone(), port);
    eprintln!("[simorgh] desktop: http://0.0.0.0:{port}  (open in a browser)");
    eprintln!("[simorgh] Windows 11-style shell · {w}x{h} · File Explorer + Settings + Start menu");
    simorgh::desktop::run(display, w, h);
    ExitCode::SUCCESS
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
    let jit_x64 = cfg!(target_arch = "x86_64");
    let jit_arm = cfg!(target_arch = "aarch64");
    println!("  execution:      {}", if jit_x64 { "block JIT (x86-64 host) + portable interpreter" }
        else if jit_arm { "block JIT (AArch64 host, native exec) + portable interpreter" }
        else { "portable interpreter (JIT accelerates x86-64 / AArch64 hosts)" });
    println!("  guest support:  x64 + x86 guests on Linux x86 / x64 / ARM64 hosts");
    println!("  portability:    identical interpreter semantics on every host arch (--no-jit)");
    println!("  dependencies:   none (std-only Rust, no Wine/Proton/external translator)");
    if let Ok(v) = std::fs::read_to_string("/proc/version") {
        println!("  kernel:         {}", v.trim());
    }
    println!("  host cores:     {} (rasterizer workers; SIMORGH_THREADS overrides)", simorgh::parallel::workers());
    println!("  Win32 thunks:   393 implemented (kernel32/user32/gdi32/advapi32/ole32/shell32/ntdll/version/msvcrt)");
    println!("  subsystems:     GDI · DirectDraw/D3D7 · D3D9 (software) · DirectSound/XAudio2/winmm/WASAPI");
    println!("                  DirectInput8/XInput/RawInput · registry/COM/shell · x86+x64 SEH · x64 C++ EH");
    println!("  PE loader:      PE32/PE32+ · DLL/reloc · LDR/TLS/delay/bound-import · .rsrc resources");
    println!("  filesystem:     CreateFile/read/write · FindFirst/Next · dirs · 64-bit size/pointer");
    println!("  acceleration:   block JIT — x86-64 (x64/x86/SSE) + AArch64 (x64/x86 core, 8/16-bit ALU, shifts/IMUL/ADC-SBB, SSE scalar+packed), hot-block eviction");
    println!("  parallelism:    host-worker framebuffer conversion (std::thread::scope)");
    println!();
    println!("  status: stages 1-16 complete (18 selftests) — run `simorgh selftest` to verify.");
    println!("  scope:  not full Windows parity yet (Vulkan/D3D11 · .NET/CLR · C++ EH destructor replay are roadmap).");
    ExitCode::SUCCESS
}
