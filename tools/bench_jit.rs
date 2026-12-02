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

    // ---- stage 10: parallel framebuffer conversion (present hot path) ----
    {
        let (w, h, pitch) = (1024u32, 768u32, 4096u32);
        let mut snap = vec![0u8; (pitch * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = (y * pitch + x * 4) as usize;
                let c = 0xFF00_0000u32 | ((x ^ y) << 8) | (x & 0xFF);
                snap[o..o + 4].copy_from_slice(&c.to_le_bytes());
            }
        }
        let masks = (0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000);
        let mut out = vec![0u8; (w * h * 4) as usize];
        let iters = 200;
        std::env::set_var("SIMORGH_THREADS", "1");
        let t = Instant::now();
        for _ in 0..iters { simorgh::parallel::convert_to_rgba(&snap, w, h, pitch, 32, masks, &[], &mut out); }
        let serial = t.elapsed().as_secs_f64();
        std::env::remove_var("SIMORGH_THREADS");
        let workers = simorgh::parallel::workers();
        std::env::set_var("SIMORGH_THREADS", workers.to_string());
        let t = Instant::now();
        for _ in 0..iters { simorgh::parallel::convert_to_rgba(&snap, w, h, pitch, 32, masks, &[], &mut out); }
        let par = t.elapsed().as_secs_f64();
        std::env::remove_var("SIMORGH_THREADS");
        let speedup = if par > 0.0 { serial / par } else { 0.0 };
        println!("present1:  {}x 1024x768 convert time={:.3}s ({:.1} ms/frame)", iters, serial, serial / iters as f64 * 1000.0);
        println!("present{}:  {}x 1024x768 convert time={:.3}s ({:.1} ms/frame) speedup={:.2}x",
            workers, iters, par, par / iters as f64 * 1000.0, speedup);
    }

    // ---- stage 10: proof that host workers run truly in parallel ----
    {
        fn spin(buf: &mut [u64]) {
            for i in 0..buf.len() {
                let mut x = buf[i];
                for _ in 0..20 { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); }
                buf[i] = x;
            }
        }
        let n = 4_000_000;
        let mut a = vec![1u64; n];
        let t = Instant::now(); spin(&mut a); let serial = t.elapsed().as_secs_f64();
        let mut b = vec![1u64; n];
        let t = Instant::now();
        std::thread::scope(|sc| {
            let (x, y) = b.split_at_mut(n / 2);
            sc.spawn(move || spin(x));
            sc.spawn(move || spin(y));
        });
        let par = t.elapsed().as_secs_f64();
        println!("parallel:  CPU-bound 2-worker speedup={:.2}x (serial={:.3}s par={:.3}s)",
            if par > 0.0 { serial / par } else { 0.0 }, serial, par);
    }
}
