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
pub mod cpu;
pub mod pe;
pub mod win32;
pub mod selftest;

pub use error::{Error, Result};
pub use memory::GuestMemory;
pub use cpu::Cpu;
pub use pe::{Arch, PeFile};

/// Outcome of running a guest program.
#[derive(Debug, Clone)]
pub struct Report {
    pub exit_code: Option<u32>,
    pub output: Vec<u8>,
    pub steps: u64,
    pub warnings: Vec<String>,
    pub unresolved_imports: Vec<String>,
}

/// Default guest stack top (1 MiB stack grows down from here).
pub const STACK_TOP: u64 = 0x0080_0000;
/// Minimal PEB page handed to the entry point in RCX (Windows x64 convention).
pub const PEB_ADDR: u64 = 0x0030_0000;

/// Parse, load and execute a PE image from raw bytes.
///
/// `echo` streams guest output to the host stdout as it is produced.
/// `max_steps` bounds execution (a safety net against infinite loops).
pub fn run_pe_bytes(raw: Vec<u8>, echo: bool, max_steps: u64) -> Result<Report> {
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
    let unresolved = win32::resolve_imports(&mut cpu, &pe);
    cpu.image_base = pe.image_base;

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

    let steps = cpu.run()?;
    Ok(Report {
        exit_code: cpu.exit_code,
        output: cpu.output,
        steps,
        warnings: cpu.warnings,
        unresolved_imports: unresolved,
    })
}

/// Convenience: read a PE file from disk and run it.
pub fn run_pe_file(path: &std::path::Path, echo: bool, max_steps: u64) -> Result<Report> {
    let raw = std::fs::read(path)?;
    run_pe_bytes(raw, echo, max_steps)
}
