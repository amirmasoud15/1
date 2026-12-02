use simorgh::cpu::{Cpu, RSP};
use simorgh::memory::GuestMemory;
use simorgh::win32::{self, THUNK_BASE, THUNK_BASE32, THUNK_STRIDE};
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

// ---- 32-bit guest benchmark (stage 2 acceptance: >= 500 MIPS) ----
fn code32() -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&[0x31, 0xC0]);                 // xor eax,eax
    c.push(0xB9); c.extend_from_slice(&5_000_000u32.to_le_bytes()); // mov ecx,5M
    let lp = c.len();
    c.extend_from_slice(&[0x01, 0xC8]);                 // add eax,ecx
    c.extend_from_slice(&[0xFF, 0xC9]);                 // dec ecx
    let rel = lp as i64 - (c.len() as i64 + 2);
    c.push(0x75); c.push(rel as u8);                    // jnz loop
    c.push(0x50);                                       // push eax (exit code)
    let target = (THUNK_BASE32 + 1 * THUNK_STRIDE) as u32; // ExitProcess
    let next = 0x10000 + c.len() as u32 + 5;
    c.push(0xE8); c.extend_from_slice(&target.wrapping_sub(next).to_le_bytes());
    c.push(0xF4);
    c
}

fn setup32() -> Cpu {
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = 32;
    win32::register_builtins(&mut cpu);
    cpu.mem.write(0x10000, &code32());
    cpu.rip = 0x10000;
    cpu.r[RSP] = 0x800000;
    cpu.max_steps = 50_000_000;
    cpu
}

// ---- packed-SSE hot loop (stage 3 acceptance: zero fallbacks) ----
fn code_sse() -> Vec<u8> {
    let mut c = Vec::new();
    c.extend_from_slice(&[0x31, 0xC0]);                 // xor eax,eax
    c.push(0xB9); c.extend_from_slice(&5_000_000u32.to_le_bytes()); // mov ecx,5M
    let lp = c.len();
    c.extend_from_slice(&[0x0F, 0x58, 0xC1]);           // addps xmm0,xmm1
    c.extend_from_slice(&[0xFF, 0xC9]);                 // dec ecx
    let rel = lp as i64 - (c.len() as i64 + 2);
    c.push(0x75); c.push(rel as u8);                    // jnz loop
    c.push(0x48); c.push(0xB8); c.extend_from_slice(&(THUNK_BASE + 16).to_le_bytes());
    c.extend_from_slice(&[0x31, 0xC9]);                 // xor ecx,ecx (exit 0)
    c.extend_from_slice(&[0xFF, 0xD0]);                 // call ExitProcess
    c.push(0xF4);
    c
}
fn setup_sse() -> Cpu {
    let mut cpu = Cpu::new(GuestMemory::new());
    win32::register_builtins(&mut cpu);
    cpu.mem.write(0x10000, &code_sse());
    cpu.rip = 0x10000;
    cpu.r[RSP] = 0x800000;
    cpu.max_steps = 50_000_000;
    let one = 0x3F800000u32 as u128;
    cpu.xmm[1] = one | (one << 32) | (one << 64) | (one << 96); // [1,1,1,1]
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

    // 32-bit guest
    let mut a32 = setup32();
    let t = Instant::now();
    let steps = a32.run().unwrap();
    let dt = t.elapsed().as_secs_f64();
    println!("interp32: steps={} time={:.3}s MIPS={:.2} exit={:?}", steps, dt, steps as f64 / dt / 1e6, a32.exit_code);

    let mut b32 = setup32();
    let mut jit32 = Jit::new();
    let t = Instant::now();
    let steps = run_jit(&mut b32, &mut jit32).unwrap();
    let dt = t.elapsed().as_secs_f64();
    let mips32 = steps as f64 / dt / 1e6;
    println!("jit32:    steps={} time={:.3}s MIPS={:.2} exit={:?} compiles={} hits={} fallbacks={}",
        steps, dt, mips32, b32.exit_code, jit32.compiles, jit32.hits, jit32.fallbacks);
    assert_eq!(a32.exit_code, b32.exit_code, "JIT32/interp32 exit mismatch");
    assert_eq!(jit32.fallbacks, 0, "32-bit hot loop must not fall back");
    assert!(mips32 >= 500.0, "stage-2 acceptance: need >=500 MIPS, got {mips32:.2}");

    // packed-SSE hot loop
    let mut asse = setup_sse();
    let t = Instant::now();
    let steps = asse.run().unwrap();
    let dt = t.elapsed().as_secs_f64();
    println!("interp_sse: steps={} time={:.3}s MIPS={:.2} exit={:?}", steps, dt, steps as f64 / dt / 1e6, asse.exit_code);
    let mut bsse = setup_sse();
    let mut jsse = Jit::new();
    let t = Instant::now();
    let steps = run_jit(&mut bsse, &mut jsse).unwrap();
    let dt = t.elapsed().as_secs_f64();
    let mips_sse = steps as f64 / dt / 1e6;
    println!("jit_sse:    steps={} time={:.3}s MIPS={:.2} exit={:?} compiles={} hits={} fallbacks={}",
        steps, dt, mips_sse, bsse.exit_code, jsse.compiles, jsse.hits, jsse.fallbacks);
    assert_eq!(asse.exit_code, bsse.exit_code, "SSE JIT/interp exit mismatch");
    assert_eq!(jsse.fallbacks, 0, "stage-3 acceptance: hot SSE loop must have zero fallbacks");
    assert!(mips_sse >= 500.0, "stage-3: SSE loop need >=500 MIPS, got {mips_sse:.2}");
}
