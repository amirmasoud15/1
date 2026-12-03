//! Stage-15 native AArch64 proof + benchmark.
//!
//! Runs guest programs through the x86 interpreter and through the AArch64
//! backend, then compares them. On an AArch64 host `run_a64` executes the emitted
//! ARM64 machine code *natively* (RWX pool + icache flush + direct call); on other
//! hosts it uses the portable AArch64 emulator, so this tool is useful everywhere.
//!
//! It deliberately avoids libtest and threads so it also runs under a minimal
//! user-mode emulator (tools/arm64_run.py).
//!
//! Honesty: when run under instruction-level emulation the wall-clock numbers are
//! NOT ARM64-silicon MIPS. The hardware-independent metric reported alongside is
//! the static code-expansion ratio (ARM64 instructions emitted per guest
//! instruction), which does not depend on the host at all.

use simorgh::cpu::{Cpu, RCX, RSP};
use simorgh::memory::GuestMemory;
use simorgh::jit_a64::{run_a64, translate_a64};

fn prep(code: &[u8], n: u32) -> Cpu {
    let mut c = Cpu::new(GuestMemory::new());
    c.mem.map(0x1000, 0x4000);
    c.mem.write(0x1000, code);
    c.rip = 0x1000;
    c.r[RSP] = 0x80000;
    c.max_steps = 400_000_000;
    let _ = n;
    c
}

/// mov ecx,N ; xor eax,eax ; L: add eax,ecx ; dec ecx ; jnz L ; hlt
fn loop_prog(n: u32) -> Vec<u8> {
    let mut v = vec![0xB9];
    v.extend_from_slice(&n.to_le_bytes());
    v.extend_from_slice(&[0x31, 0xC0, 0x01, 0xC8, 0xFF, 0xC9, 0x75, 0xFA, 0xF4]);
    v
}

struct Case { name: &'static str, code: Vec<u8> }

fn cases() -> Vec<Case> {
    vec![
        Case { name: "mov/add/sub", code: vec![0xB8,7,0,0,0, 0xBB,3,0,0,0, 0x01,0xD8, 0x83,0xE8,1, 0xF4] },
        Case { name: "logic/cmp", code: vec![0xB8,0xF0,0,0,0, 0x25,0xFF,0,0,0, 0x83,0xC8,1, 0x83,0xF0,3, 0x83,0xF8,2, 0xF4] },
        Case { name: "inc/dec/neg/not", code: vec![0xB8,5,0,0,0, 0xFF,0xC0, 0xFF,0xC8, 0xF7,0xD8, 0xF7,0xD0, 0xF4] },
        Case { name: "shifts imm", code: vec![0xB8,0x01,0,0,0x80, 0xD1,0xE0, 0xBB,0x0F,0,0,0, 0xC1,0xEB,2,
                                             0xB9,0xF0,0xFF,0xFF,0xFF, 0xC1,0xF9,3, 0xF4] },
        Case { name: "shifts CL", code: vec![0xB8,0x78,0x56,0x34,0x12, 0xB9,4,0,0,0, 0xD3,0xE0,
                                            0xBA,0,0,0,0x80, 0xB9,31,0,0,0, 0xD3,0xFA,
                                            0xB9,0,0,0,0, 0xD3,0xE8, 0xB9,0x41,0,0,0, 0xD3,0xE0, 0xF4] },
        Case { name: "imul", code: vec![0xB8,0,0,0x01,0, 0xBB,0,0,0x01,0, 0x0F,0xAF,0xC3,
                                       0xB9,0xE8,0x03,0,0, 0x69,0xD1,0xE8,0x03,0,0, 0x6B,0xF1,0xFD, 0xF4] },
        Case { name: "adc/sbb carry", code: vec![0xB8,5,0,0,0, 0xBB,0xFF,0xFF,0xFF,0xFF, 0x83,0xF8,6, 0x13,0xC3,
                                                0xB9,0,0,0,0, 0x83,0xD1,0, 0xBA,0,0,0,0, 0x83,0xEA,1,
                                                0xBE,0,0,0,0, 0x83,0xDE,0, 0xF4] },
        Case { name: "setcc/cmovcc", code: vec![0xB8,3,0,0,0, 0x83,0xF8,5, 0x0F,0x9C,0xC3,
                                               0xB9,9,0,0,0, 0x83,0xF8,3, 0x0F,0x44,0xC8, 0xF4] },
        Case { name: "movzx/movsx", code: vec![0xB8,0xFF,0xFF,0xFF,0xFF, 0x0F,0xB6,0xD8, 0x0F,0xBE,0xC8, 0xF4] },
        Case { name: "sum loop", code: loop_prog(10) },
    ]
}

fn main() {
    // Report the arch we were *compiled for* (mrustc's std can bake the build
    // host's ARCH constant, so derive it from cfg! instead).
    let arch = if cfg!(target_arch = "aarch64") { "aarch64" }
        else if cfg!(target_arch = "x86_64") { "x86_64" } else { "other" };
    let native = cfg!(target_arch = "aarch64");
    println!("Simorgh AArch64 backend check  (host arch: {}, native ARM64 execution: {})",
        arch, if native { "YES" } else { "no (portable AArch64 emulator)" });
    println!("");

    let mut pass = 0;
    let mut total = 0;
    for c in cases() {
        total += 1;
        let mut a = prep(&c.code, 0);
        let mut b = prep(&c.code, 0);
        let ra = a.run();
        let rb = run_a64(&mut b);
        let ok = ra.is_ok() && rb.is_ok()
            && a.r == b.r && (a.flags & 0xCD5) == (b.flags & 0xCD5)
            && a.exit_code == b.exit_code;
        if ok { pass += 1; }
        println!("  {:<18} {}   rax={:#x} flags={:#x}", c.name,
            if ok { "OK  " } else { "FAIL" }, b.r[0], b.flags & 0xCD5);
        if !ok {
            println!("      interp rax={:#x} flags={:#x}  ({:?} / {:?})",
                a.r[0], a.flags & 0xCD5, ra.err(), rb.err());
        }
    }
    println!("");
    println!("correctness: {}/{} programs identical to the x86 interpreter", pass, total);

    // Static, hardware-independent metric: ARM64 instructions per guest instruction.
    let lp = loop_prog(10);
    let mut c = prep(&lp, 0);
    c.rip = 0x1007; // the self-chaining loop body
    if let Some((bytes, n, blen)) = translate_a64(&c, 0x1007) {
        println!("code expansion: {} ARM64 insns for {} guest insns ({} guest bytes) = {:.1}x",
            bytes.len() / 4, n, blen, (bytes.len() / 4) as f64 / n as f64);
    }

    // Wall-clock comparison. Under emulation this is NOT silicon MIPS.
    println!("");
    // Fixed iteration count: std::env::args() needs argv-capture init-array
    // support, which a minimal user-mode emulator may not provide.
    let n: u32 = 300_000;
    let prog = loop_prog(n);
    let guest_insns = 2u64 + 3u64 * n as u64;

    let mut a = prep(&prog, n);
    let t0 = std::time::Instant::now();
    let _ = a.run();
    let interp = t0.elapsed();

    let mut b = prep(&prog, n);
    let t1 = std::time::Instant::now();
    let _ = run_a64(&mut b);
    let a64 = t1.elapsed();

    let mips = |d: std::time::Duration| guest_insns as f64 / d.as_secs_f64() / 1e6;
    println!("hot loop: {} iterations, {} guest instructions", n, guest_insns);
    println!("  interpreter    : {:>9.3?}  {:>9.2} M guest-insn/s", interp, mips(interp));
    println!("  AArch64 backend: {:>9.3?}  {:>9.2} M guest-insn/s", a64, mips(a64));
    if a64.as_secs_f64() > 0.0 {
        println!("  speedup        : {:.2}x", interp.as_secs_f64() / a64.as_secs_f64());
    }
    println!("  sum check      : interp={} backend={}", a.r[0], b.r[0]);
    println!("");
    if native {
        println!("NOTE: native ARM64 path executed. If this ran under an instruction-level");
        println!("      emulator, the rates above are emulated, not ARM64-silicon MIPS.");
    } else {
        println!("NOTE: host is not ARM64; the backend ran through the portable AArch64");
        println!("      emulator, so the rate above is not a native-JIT measurement.");
    }
    let _ = RCX;
    if pass != total { std::process::exit(1); }
}
