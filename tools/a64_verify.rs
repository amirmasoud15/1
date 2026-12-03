//! Stage-14 cross-validation: dump the AArch64 blocks emitted by `jit_a64` plus
//! their initial/final JitCtx so an external ARM64 CPU model (Unicorn/QEMU) can
//! execute the *same bytes* and confirm the mini-emulator + encodings are real
//! ARM64. Register-only programs (no guest-memory helper calls) are used so the
//! block runs standalone under Unicorn. Output: /tmp/a64_verify.bin
//!
//! Record format (little-endian), repeated per case:
//!   u32 code_len; code[code_len]; u8 init_ctx[256];
//!   u64 exp_r[16]; u64 exp_flags; u64 exp_rip; u64 exp_steps; u8 name_len; name

use simorgh::jit::JitCtx;
use simorgh::jit_a64::translate_a64;
use simorgh::cpu::{Cpu, RAX, RBX, RCX, RDX, RSP};
use simorgh::memory::GuestMemory;

fn put_u32(v: &mut Vec<u8>, x: u32) { v.extend_from_slice(&x.to_le_bytes()); }
fn put_u64(v: &mut Vec<u8>, x: u64) { v.extend_from_slice(&x.to_le_bytes()); }

fn case(out: &mut Vec<u8>, name: &str, code: &[u8], entry: u64, setup: &[(usize, u64)], budget: u64) {
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mem.write(0x1000, code);
    cpu.rip = entry;
    cpu.r[RSP] = 0x80000;
    for &(i, v) in setup { cpu.r[i] = v; }
    let (bytes, _n, _len) = translate_a64(&cpu, entry).expect("translate");
    let mut ctx = JitCtx::new(&mut cpu.mem);
    ctx.r = cpu.r; ctx.flags = cpu.flags; ctx.rip = entry; ctx.budget = budget;
    // initial ctx snapshot (first 256 bytes of the repr(C) struct)
    let init = unsafe { std::slice::from_raw_parts(&ctx as *const JitCtx as *const u8, 256) }.to_vec();
    simorgh::a64emu::execute(&bytes, &mut ctx);
    put_u32(out, bytes.len() as u32);
    out.extend_from_slice(&bytes);
    out.extend_from_slice(&init);
    for i in 0..16 { put_u64(out, ctx.r[i]); }
    put_u64(out, ctx.flags);
    put_u64(out, ctx.rip);
    put_u64(out, ctx.steps);
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
    println!("case {}: {} bytes, {} ARM64 insns, rax={:#x} flags={:#x} rip={:#x} steps={}",
        name, bytes.len(), bytes.len() / 4, ctx.r[RAX], ctx.flags & 0xCD5, ctx.rip, ctx.steps);
}

fn main() {
    let mut out = Vec::new();
    // 1) mov/add/sub
    case(&mut out, "mov_add_sub",
        &[0xB8,7,0,0,0, 0xBB,3,0,0,0, 0x01,0xD8, 0x83,0xE8,1, 0xF4], 0x1000, &[], 1000);
    // 2) logic + cmp flags
    case(&mut out, "logic_cmp",
        &[0xB8,0xF0,0,0,0, 0x25,0xFF,0,0,0, 0x83,0xC8,1, 0x83,0xF0,3, 0x83,0xF8,2, 0xF4], 0x1000, &[], 1000);
    // 3) inc/dec/neg/not
    case(&mut out, "inc_dec_neg_not",
        &[0xB8,5,0,0,0, 0xFF,0xC0, 0xFF,0xC8, 0xF7,0xD8, 0xF7,0xD0, 0xF4], 0x1000, &[], 1000);
    // 4) self-chaining sum loop (start at the add; ecx=10, eax=0)
    case(&mut out, "sum_loop",
        &[0xB9,10,0,0,0, 0x31,0xC0, 0x01,0xC8, 0xFF,0xC9, 0x75,0xFA, 0xF4],
        0x1007, &[(RCX, 10), (RAX, 0)], 100000);
    // 5) setcc + cmovcc
    case(&mut out, "setcc_cmovcc",
        &[0xB8,3,0,0,0, 0x83,0xF8,5, 0x0F,0x9C,0xC3, 0xB9,9,0,0,0, 0x83,0xF8,3, 0x0F,0x44,0xC8, 0xF4],
        0x1000, &[], 1000);
    // 6) movzx/movsx
    case(&mut out, "movzx_movsx",
        &[0xB8,0xFF,0xFF,0xFF,0xFF, 0x0F,0xB6,0xD8, 0x0F,0xBE,0xC8, 0xF4], 0x1000, &[], 1000);
    // 7) 64-bit add/carry chain
    case(&mut out, "add64_carry",
        &[0x48,0xB8,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF, 0x48,0x83,0xC0,1, 0x48,0xBB,0,0,0,0,0,0,0,0, 0x48,0x83,0xD3,0, 0xF4],
        0x1000, &[], 1000);
    // 8) jcc taken vs fallthrough (cmp 3,5 ; jl over a mov)
    case(&mut out, "jcc_taken",
        &[0xB8,3,0,0,0, 0x83,0xF8,5, 0x7C,2, 0xB8,9,0,0,0, 0xF4], 0x1000, &[], 1000);
    // --- stage 15 coverage: shifts / IMUL / ADC-SBB ---
    // 9) SHL/SHR/SAR by immediate (CF is the last bit shifted out)
    case(&mut out, "shifts_imm",
        &[0xB8,0x01,0,0,0x80, 0xD1,0xE0,
          0xBB,0x0F,0,0,0,    0xC1,0xEB,0x02,
          0xB9,0xF0,0xFF,0xFF,0xFF, 0xC1,0xF9,0x03, 0xF4], 0x1000, &[], 1000);
    // 10) shifts by CL, including count 0 (no-op) and a masked count
    case(&mut out, "shifts_cl",
        &[0xB8,0x78,0x56,0x34,0x12, 0xB9,4,0,0,0, 0xD3,0xE0,
          0xBA,0,0,0,0x80, 0xB9,31,0,0,0, 0xD3,0xFA,
          0xB9,0,0,0,0, 0xD3,0xE8,
          0xB9,0x41,0,0,0, 0xD3,0xE0, 0xF4], 0x1000, &[], 1000);
    // 11) IMUL: overflow and non-overflow, 2- and 3-operand
    case(&mut out, "imul",
        &[0xB8,0,0,0x01,0, 0xBB,0,0,0x01,0, 0x0F,0xAF,0xC3,
          0xB9,0xE8,0x03,0,0, 0x69,0xD1,0xE8,0x03,0,0,
          0x6B,0xF1,0xFD, 0xF4], 0x1000, &[], 1000);
    // 12) ADC where a+b AND +cin both carry (cmp R,A alone would lose CF)
    case(&mut out, "adc_double_carry",
        &[0xB8,5,0,0,0, 0xBB,0xFF,0xFF,0xFF,0xFF, 0x83,0xF8,6, 0x13,0xC3,
          0xB9,0,0,0,0, 0x83,0xD1,0,
          0xBA,0,0,0,0, 0x83,0xEA,1, 0xBE,0,0,0,0, 0x83,0xDE,0, 0xF4], 0x1000, &[], 1000);
    let _ = (RBX, RDX);
    std::fs::write("/tmp/a64_verify.bin", &out).expect("write");
    println!("wrote /tmp/a64_verify.bin ({} bytes)", out.len());
}
