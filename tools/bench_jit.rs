use simorgh::cpu::{Cpu, RSP};
use simorgh::memory::GuestMemory;
use simorgh::win32::{self, THUNK_BASE};
use simorgh::jit::{Jit, run_jit};
use std::time::Instant;

fn code() -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&[0x31, 0xC0]);                 // xor eax,eax
    c.push(0xB9); c.extend_from_slice(&5_000_000u32.to_le_bytes()); // mov ecx,5M
    let lp = c.len();
    c.extend_from_slice(&[0x01, 0xC8]);                 // add eax,ecx
    c.extend_from_slice(&[0xFF, 0xC9]);                 // dec ecx
    let rel = lp as i64 - (c.len() as i64 + 2);
    c.push(0x75); c.push(rel as u8);                    // jnz loop
    c.extend_from_slice(&[0x89, 0xC1]);                 // mov ecx,eax
    c.push(0x48); c.push(0xB8); c.extend_from_slice(&(THUNK_BASE + 16).to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]);                 // call ExitProcess
    c.push(0xF4);
    c
}

fn setup() -> Cpu {
    let mut cpu = Cpu::new(GuestMemory::new());
    win32::register_builtins(&mut cpu);
    cpu.mem.write(0x10000, &code());
    cpu.rip = 0x10000;
    cpu.r[RSP] = 0x800000;
    cpu.max_steps = 50_000_000;
    cpu
}

fn main() {
    let mut a = setup();
    let t = Instant::now();
    let steps = a.run().unwrap();
    let dt = t.elapsed().as_secs_f64();
    println!("interp: steps={} time={:.3}s MIPS={:.2} exit={:?}", steps, dt, steps as f64 / dt / 1e6, a.exit_code);

    let mut b = setup();
    let mut jit = Jit::new();
    let t = Instant::now();
    let steps = run_jit(&mut b, &mut jit).unwrap();
    let dt = t.elapsed().as_secs_f64();
    println!("jit:    steps={} time={:.3}s MIPS={:.2} exit={:?} compiles={} hits={} fallbacks={}",
        steps, dt, steps as f64 / dt / 1e6, b.exit_code, jit.compiles, jit.hits, jit.fallbacks);
    assert_eq!(a.exit_code, b.exit_code, "JIT/interp exit mismatch");
}
