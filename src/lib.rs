//! Simorgh — a unified, from-scratch Windows runtime for Linux.
//!
//! Everything is implemented in Rust with **zero external dependencies** (std
//! only). There is no Wine, no Proton, no external translator: the x86-64
//! interpreter, the PE loader, the Win32 API layer and the syscall bridge are
//! all native Rust modules sharing one guest-memory model.
//!
//! Architecture (one unified pipeline):
//!
//! ```text
//!   .exe (PE) ──> pe::PeFile ──> load_into(GuestMemory)
//!                     │                 │
//!                     └─ imports ──> win32::resolve_imports (IAT thunks)
//!                                       │
//!   cpu::Cpu::run ──> step() ──> CALL thunk ──> win32::dispatch_thunk
//!                              └> SYSCALL    ──> win32::syscall
//! ```
//!
//! The interpreter is correctness-first and runs on ANY host architecture
//! (x86-64, ARM64, …) because it executes x86 semantics in pure Rust. A future
//! dynarec backend can replace the hot path without touching the loader, the
//! memory model or the Win32 layer.

pub mod error;
pub mod memory;
pub mod x87;
pub mod sse;
pub mod gdi;
pub mod ddraw;
pub mod d3d7;
pub mod d3d9;
pub mod dxbc;
pub mod dxgi;
pub mod d3d11;
pub mod spirv;
pub mod vulkan;
pub mod d3dcompiler;
pub mod audio;
pub mod input;
pub mod registry;
pub mod com;
pub mod shell;
pub mod unwind;
pub mod ldr;
pub mod rsrc;
pub mod parallel;
pub mod fs;
pub mod cxxeh;
pub mod profile;
pub mod appprofile;
pub mod cpu;
pub mod pe;
pub mod loader;
pub mod win32;
pub mod sched;
pub mod seh;
pub mod window;
pub mod selftest;
pub mod jit;
pub mod jit_a64;
pub mod a64emu;
pub mod display;
pub mod desktop;

pub use error::{Error, Result};
pub use memory::GuestMemory;
pub use cpu::Cpu;
pub use pe::{Arch, PeFile};
pub use jit::Jit;

/// Outcome of running a guest program.
#[derive(Debug, Clone)]
pub struct Report {
    pub exit_code: Option<u32>,
    pub output: Vec<u8>,
    pub steps: u64,
    pub warnings: Vec<String>,
    pub unresolved_imports: Vec<String>,
    /// (compiles, cache hits, interpreter fallbacks) when the JIT was used.
    pub jit_stats: Option<(u64, u64, u64)>,
}

/// Default guest stack top (1 MiB stack grows down from here).
pub const STACK_TOP: u64 = 0x0080_0000;
/// Minimal PEB page handed to the entry point in RCX (Windows x64 convention).
pub const PEB_ADDR: u64 = 0x0030_0000;

/// Parse, load and execute a PE image from raw bytes (JIT enabled by default).
///
/// `echo` streams guest output to the host stdout as it is produced.
/// `max_steps` bounds execution (a safety net against infinite loops).
pub fn run_pe_bytes(raw: Vec<u8>, echo: bool, max_steps: u64) -> Result<Report> {
    run_pe_bytes_opts(raw, echo, max_steps, true)
}

/// Like [`run_pe_bytes`] but lets the caller disable the JIT (interpreter only).
/// Used by the equivalence tests and as a fallback on non-x86-64 hosts.
pub fn run_pe_bytes_opts(raw: Vec<u8>, echo: bool, max_steps: u64, use_jit: bool) -> Result<Report> {
    let (mut cpu, unresolved) = prepare(raw, echo, max_steps)?;
    execute(cpu, unresolved, use_jit, None)
}

/// Run a PE as a **game**: wire a live software display into the guest and
/// execute with the JIT. The caller owns the display HTTP server (see
/// [`display::serve`]); the guest drives it through the `simorgh!Simorgh*`
/// thunks (init / present / keys) and Win32 timing + input APIs.
pub fn run_pe_game(raw: Vec<u8>, display: display::Shared, max_steps: u64) -> Result<Report> {
    run_pe_game_named(raw, "app.exe", display, max_steps)
}

/// Like [`run_pe_game`] with the executable's real name for the module table.
pub fn run_pe_game_named(raw: Vec<u8>, exe_name: &str, display: display::Shared, max_steps: u64) -> Result<Report> {
    let (mut cpu, unresolved) = prepare_named(raw, exe_name, false, max_steps)?;
    execute(cpu, unresolved, true, Some(display))
}

/// Run raw PE bytes, recording `exe_name` for GetModuleFileName/module lookup.
pub fn run_pe_named(raw: Vec<u8>, exe_name: &str, echo: bool, max_steps: u64, use_jit: bool) -> Result<Report> {
    let (cpu, unresolved) = prepare_named(raw, exe_name, echo, max_steps)?;
    execute(cpu, unresolved, use_jit, None)
}

/// Parse + load a PE into a fresh CPU with stack/PEB/imports ready to run.
fn prepare(raw: Vec<u8>, echo: bool, max_steps: u64) -> Result<(Cpu, Vec<String>)> {
    prepare_named(raw, "app.exe", echo, max_steps)
}

/// Like [`prepare`] but records the executable's real name (module table).
fn prepare_named(raw: Vec<u8>, exe_name: &str, echo: bool, max_steps: u64) -> Result<(Cpu, Vec<String>)> {
    let pe = PeFile::parse(raw)?;
    let mode = match pe.arch {
        Arch::X64 => 64u8,
        Arch::X86 => 32u8,
        other => {
            return Err(Error::Unsupported(format!(
                "guest architecture '{}' is not executable yet (ARM execution is on \
                 the roadmap); use `simorgh info` to inspect it",
                other.name()
            )));
        }
    };

    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = mode;
    win32::register_builtins(&mut cpu);

    let entry = pe.load_into(&mut cpu.mem);
    cpu.image_base = pe.image_base;
    cpu.exe_path = exe_name.to_string();
    // Module table: register the EXE, then pull non-builtin DLL imports from
    // disk (stage-1 dynamic loader) before wiring the IAT.
    cpu.register_exe_module(exe_name, pe.image_base, pe.size_of_image as u64, &pe);
    let deps: Vec<String> = pe.imports.iter().map(|i| i.dll.to_lowercase()).collect();
    for dep in deps {
        if cpu.find_module(&dep).is_none() && !loader::is_builtin_dll(&dep) {
            let _ = cpu.load_library(&dep);
        }
    }
    let unresolved = win32::resolve_imports(&mut cpu, &pe);

    // Guest stack (1 MiB) and a minimal zeroed PEB page.
    cpu.mem.map(STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.mem.map(PEB_ADDR, 0x1000);
    cpu.r[cpu::RSP] = STACK_TOP;
    if mode == 64 {
        cpu.r[cpu::RCX] = PEB_ADDR; // RCX = PEB at process entry (Windows x64)
    }
    cpu.rip = entry;
    cpu.echo_stdout = echo;
    cpu.max_steps = max_steps;
    // Real TEB/PEB (FS:[0x18]/GS:[0x30] self, FS:[0x30] PEB, TLS array,
    // command line) + main-thread registration for the scheduler.
    cpu.init_process(pe.image_base);
    // TLS directory: per-thread blocks + DLL_PROCESS_ATTACH callbacks (stage 9).
    cpu.init_tls_module(&pe, pe.image_base);
    Ok((cpu, unresolved))
}

/// Execute a prepared CPU, optionally with the JIT and a live display.
fn execute(
    mut cpu: Cpu,
    unresolved: Vec<String>,
    use_jit: bool,
    display: Option<display::Shared>,
) -> Result<Report> {
    cpu.display = display.clone();
    let run_result = if use_jit {
        let mut jit = Jit::new();
        jit::run_jit(&mut cpu, &mut jit).map(|s| (s, Some((jit.compiles, jit.hits, jit.fallbacks))))
    } else {
        cpu.run().map(|s| (s, None))
    };
    // Flush the audio mix to WAV even if the guest hit the step limit / faulted.
    cpu.audio.finish();
    if let Some(d) = &display {
        let mut s = d.lock().unwrap();
        s.running = false;
    }
    let (steps, jit_stats) = run_result?;
    Ok(Report {
        exit_code: cpu.exit_code,
        output: cpu.output,
        steps,
        warnings: cpu.warnings,
        unresolved_imports: unresolved,
        jit_stats,
    })
}

/// Convenience: read a PE file from disk and run it.
pub fn run_pe_file(path: &std::path::Path, echo: bool, max_steps: u64) -> Result<Report> {
    let raw = std::fs::read(path)?;
    let name = path.file_name().map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from("app.exe"));
    run_pe_named(raw, &name, echo, max_steps, true)
}
