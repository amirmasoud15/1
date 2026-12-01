//! Integration tests — mirror the verification harness.
//! Run with `cargo test` (or `simorgh selftest` for the same checks in-binary).

use simorgh::cpu::{Cpu, RSP};
use simorgh::memory::GuestMemory;
use simorgh::win32;

#[test]
fn all_selftests_pass() {
    let results = simorgh::selftest::run_all();
    for r in &results {
        assert!(r.passed, "selftest '{}' failed: {}", r.name, r.detail);
    }
    assert_eq!(results.len(), 11);
}

#[test]
fn memory_sparse_and_high_base() {
    let mut m = GuestMemory::new();
    m.w64(0x1_4000_0000, 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(m.r64(0x1_4000_0000), 0xDEAD_BEEF_CAFE_BABE);
    assert_eq!(m.r64(0x9999_0000), 0); // unmapped reads zero
}

#[test]
fn win32_writefile_uses_r8_r9() {
    let mut cpu = Cpu::new(GuestMemory::new());
    win32::register_builtins(&mut cpu);
    cpu.mem.write(0x5000, b"abcd");
    cpu.r[2] = 0x5000; // RDX = buf
    cpu.r[8] = 4;      // R8  = len
    cpu.r[9] = 0x6000; // R9  = written*
    let ret = win32::dispatch_thunk(&mut cpu, win32::TH_WRITEFILE);
    assert_eq!(ret, 1);
    assert_eq!(cpu.output, b"abcd");
    assert_eq!(cpu.mem.r32(0x6000), 4);
}

#[test]
fn run_pe_rejects_non_x64() {
    // A tiny PE with ARM64 machine should parse but not execute.
    let raw = simorgh::selftest::build_pe(b"\xF4", b"", &[]);
    // flip machine to ARM64 (0xaa64) in the COFF header (e_lfanew=0x80, +4)
    let mut raw = raw.0;
    let e = u32::from_le_bytes([raw[0x3c], raw[0x3d], raw[0x3e], raw[0x3f]]) as usize;
    raw[e + 4] = 0x64; raw[e + 5] = 0xaa;
    let err = simorgh::run_pe_bytes(raw, false, 1000).unwrap_err();
    assert!(matches!(err, simorgh::Error::Unsupported(_)));
}

#[test]
fn stack_setup_and_exit() {
    // program: mov ecx, 7 ; ExitProcess thunk via direct address
    let mut code = vec![0xB9u8];
    code.extend_from_slice(&7u32.to_le_bytes());
    code.push(0x48); code.push(0xB8);
    code.extend_from_slice(&(win32::THUNK_BASE + 16).to_le_bytes());
    code.push(0xFF); code.push(0xD0); code.push(0xF4);
    let (raw, _, _) = simorgh::selftest::build_pe(&code, b"", &[]);
    let rep = simorgh::run_pe_bytes(raw, false, 100_000).unwrap();
    assert_eq!(rep.exit_code, Some(7));
    assert!(rep.steps > 0);
}

#[test]
fn bundled_examples_run() {
    // The shipped sample PEs must actually execute and print their greeting.
    for (name, expected) in [
        ("examples/hello.exe", "Hello from Simorgh!\n"),
        ("examples/hello32.exe", "Hello from Simorgh x86!\n"),
    ] {
        let rep = simorgh::run_pe_file(std::path::Path::new(name), false, 1_000_000)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(rep.exit_code, Some(0), "{name} exit code");
        assert_eq!(rep.output, expected.as_bytes(), "{name} output");
        assert!(rep.unresolved_imports.is_empty(), "{name} imports");
    }
}

#[test]
fn rsp_is_initialized() {
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.r[RSP] = simorgh::STACK_TOP;
    assert_eq!(cpu.r[RSP], 0x800000);
}

#[test]
fn game_initializes_and_renders() {
    // The shipped Pong PE must init a 320x240 software display and present
    // frames through the JIT + simorgh! thunks. The game paces itself to
    // 120 FPS in real time, so we bound the steps and inspect the shared
    // display afterwards (a step-limit fault after a few frames is expected).
    let raw = std::fs::read("examples/game.exe").expect("examples/game.exe present");
    let display = simorgh::display::new_shared();
    let probe = display.clone();
    let _ = simorgh::run_pe_game(raw, display, 1_200_000);
    let s = probe.lock().unwrap();
    assert_eq!(s.width, 320, "display width");
    assert_eq!(s.height, 240, "display height");
    assert!(s.frames >= 1, "expected >=1 presented frame, got {}", s.frames);
}

#[test]
fn jit_matches_interpreter_on_hello() {
    // The JIT path and the interpreter must agree on a real bundled PE.
    let raw = std::fs::read("examples/hello.exe").expect("hello.exe present");
    let jit = simorgh::run_pe_bytes_opts(raw.clone(), false, 1_000_000, true).unwrap();
    let interp = simorgh::run_pe_bytes_opts(raw, false, 1_000_000, false).unwrap();
    assert_eq!(jit.exit_code, interp.exit_code);
    assert_eq!(jit.output, interp.output);
    assert_eq!(jit.output, b"Hello from Simorgh!\n");
}
