//! Built-in self-tests: hand-encoded x86-64 programs plus a synthetic PE builder.
//!
//! These mirror the verification harness exactly and are used by BOTH
//! `simorgh selftest` and the integration test-suite, so the shipped binary can
//! prove its own correctness on the user's machine with no external tooling.

use crate::cpu::{Cpu, RSP};
use crate::memory::GuestMemory;
use crate::win32::{self, THUNK_BASE};

const CODE: u64 = 0x10000;
const MSG: u64 = 0x11000;
const WF: u64 = THUNK_BASE;          // WriteFile
const EP: u64 = THUNK_BASE + 16;     // ExitProcess

pub struct TestResult {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

fn base_cpu() -> Cpu {
    let mut cpu = Cpu::new(GuestMemory::new());
    win32::register_builtins(&mut cpu);
    cpu.r[RSP] = 0x800000;
    cpu
}

fn imm32(v: u32) -> [u8; 4] { v.to_le_bytes() }
fn imm64(v: u64) -> [u8; 8] { v.to_le_bytes() }

/// mov rax, EP ; call rax ; hlt  — exit with ECX already set.
fn exit_via_thunk(code: &mut Vec<u8>) {
    code.push(0x48); code.push(0xB8); code.extend_from_slice(&imm64(EP));
    code.push(0xFF); code.push(0xD0);
    code.push(0xF4);
}

// ---- test 1: sum 1..10 = 55 (loop / CMP / Jcc) ----
fn arith() -> (bool, String) {
    let mut c = Vec::new();
    c.extend_from_slice(&[0x31, 0xC0]);                 // xor eax,eax
    c.push(0xB9); c.extend_from_slice(&imm32(1));       // mov ecx,1
    let loop_pos = c.len();
    c.extend_from_slice(&[0x01, 0xC8]);                 // add eax,ecx
    c.extend_from_slice(&[0xFF, 0xC1]);                 // inc ecx
    c.extend_from_slice(&[0x83, 0xF9, 0x0B]);           // cmp ecx,11
    let rel = loop_pos as i64 - (c.len() as i64 + 2);
    c.push(0x75); c.push(rel as u8);                    // jne loop
    c.extend_from_slice(&[0x89, 0xC1]);                 // mov ecx,eax
    exit_via_thunk(&mut c);
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(55) => (true, "sum 1..10 = 55".into()),
        Ok(_) => (false, format!("exit={:?}", cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 2: hello via WriteFile thunk (LEA rip-relative, MOV imm64, CALL) ----
fn hello() -> (bool, String) {
    let msg = b"Hello from Simorgh!\n";
    let mut c = Vec::new();
    c.extend_from_slice(&[0x48, 0xC7, 0xC1]); c.extend_from_slice(&imm32(-11i32 as u32)); // mov rcx,-11
    let lea = c.len();
    c.extend_from_slice(&[0x48, 0x8D, 0x15, 0, 0, 0, 0]); // lea rdx,[rip+msg]
    c.push(0x49); c.push(0xB8); c.extend_from_slice(&imm64(msg.len() as u64)); // mov r8,len
    c.extend_from_slice(&[0x4D, 0x31, 0xC9]);             // xor r9,r9
    c.push(0x48); c.push(0xB8); c.extend_from_slice(&imm64(WF)); c.extend_from_slice(&[0xFF, 0xD0]); // call WriteFile
    c.extend_from_slice(&[0x31, 0xC9]);                   // xor ecx,ecx
    exit_via_thunk(&mut c);
    let disp = MSG as i64 - (CODE as i64 + lea as i64 + 7);
    c[lea + 3..lea + 7].copy_from_slice(&imm32(disp as u32));
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.mem.write(MSG, msg); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.output == msg && cpu.exit_code == Some(0) =>
            (true, "WriteFile thunk + ExitProcess".into()),
        Ok(_) => (false, format!("output={:?} exit={:?}", cpu.output, cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 3: 5! = 120 (CALL/RET/IMUL/Jcc) ----
fn factorial() -> (bool, String) {
    let mut c = Vec::new();
    c.push(0xB9); c.extend_from_slice(&imm32(5));         // mov ecx,5
    let call_pos = c.len();
    c.push(0xE8); c.extend_from_slice(&[0, 0, 0, 0]);     // call fact
    c.extend_from_slice(&[0x89, 0xC1]);                   // mov ecx,eax
    exit_via_thunk(&mut c);
    let fact_pos = c.len();
    c.push(0xB8); c.extend_from_slice(&imm32(1));         // mov eax,1
    c.extend_from_slice(&[0x83, 0xF9, 0x01]);             // cmp ecx,1
    let jle = c.len(); c.extend_from_slice(&[0x7E, 0x00]);// jle done
    let loop_pos = c.len();
    c.extend_from_slice(&[0x0F, 0xAF, 0xC1]);             // imul eax,ecx
    c.extend_from_slice(&[0xFF, 0xC9]);                   // dec ecx
    c.extend_from_slice(&[0x83, 0xF9, 0x01]);             // cmp ecx,1
    let rel = loop_pos as i64 - (c.len() as i64 + 2);
    c.push(0x7F); c.push(rel as u8);                      // jg loop
    let done = c.len(); c.push(0xC3);                     // ret
    c[jle + 1] = (done as i64 - (jle as i64 + 2)) as u8;
    c[call_pos + 1..call_pos + 5].copy_from_slice(&imm32((fact_pos as i64 - (call_pos as i64 + 5)) as u32));
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(120) => (true, "5! = 120 (CALL/RET/IMUL/Jcc)".into()),
        Ok(_) => (false, format!("exit={:?}", cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 4: syscall bridge write + exit ----
fn syscall_bridge() -> (bool, String) {
    let msg = b"syscall bridge OK\n";
    let mut c = Vec::new();
    c.push(0xB8); c.extend_from_slice(&imm32(1));         // mov eax,1 (write)
    c.push(0xBF); c.extend_from_slice(&imm32(-11i32 as u32)); // mov edi,-11
    let lea = c.len();
    c.extend_from_slice(&[0x48, 0x8D, 0x35, 0, 0, 0, 0]); // lea rsi,[rip+msg]
    c.push(0xBA); c.extend_from_slice(&imm32(msg.len() as u32)); // mov edx,len
    c.extend_from_slice(&[0x0F, 0x05]);                   // syscall
    c.push(0xB8); c.extend_from_slice(&imm32(2));         // mov eax,2 (exit)
    c.extend_from_slice(&[0x31, 0xFF]);                   // xor edi,edi
    c.extend_from_slice(&[0x0F, 0x05]);                   // syscall
    let disp = MSG as i64 - (CODE as i64 + lea as i64 + 7);
    c[lea + 3..lea + 7].copy_from_slice(&imm32(disp as u32));
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.mem.write(MSG, msg); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.output == msg && cpu.exit_code == Some(0) =>
            (true, "syscall write+exit".into()),
        Ok(_) => (false, format!("output={:?} exit={:?}", cpu.output, cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 5: extended CPU (shifts/SETcc/MOVZX/DIV/NEG/IMUL-imm8/PUSH/POP) ----
fn cpu_extended() -> (bool, String) {
    let mut c = Vec::new();
    c.push(0xB8); c.extend_from_slice(&imm32(1));         // mov eax,1
    c.extend_from_slice(&[0xC1, 0xE0, 0x04]);             // shl eax,4 -> 16
    c.extend_from_slice(&[0xD1, 0xE8]);                   // shr eax,1 -> 8
    c.push(0xB9); c.extend_from_slice(&imm32(-16i32 as u32)); // mov ecx,-16
    c.extend_from_slice(&[0xD1, 0xF9]);                   // sar ecx,1 -> -8
    c.extend_from_slice(&[0x01, 0xC8]);                   // add eax,ecx -> 0
    c.extend_from_slice(&[0x0F, 0x94, 0xC2]);             // sete dl -> 1
    c.extend_from_slice(&[0x0F, 0xB6, 0xC2]);             // movzx eax,dl -> 1
    c.push(0xB9); c.extend_from_slice(&imm32(7));         // mov ecx,7
    c.extend_from_slice(&[0x39, 0xC8]);                   // cmp eax,ecx
    c.extend_from_slice(&[0x0F, 0x9C, 0xC2]);             // setl dl -> 1
    c.extend_from_slice(&[0x0F, 0xB6, 0xD2]);             // movzx edx,dl
    c.extend_from_slice(&[0x01, 0xD0]);                   // add eax,edx -> 2
    c.push(0xB8); c.extend_from_slice(&imm32(100));       // mov eax,100
    c.extend_from_slice(&[0x31, 0xD2]);                   // xor edx,edx
    c.push(0xB9); c.extend_from_slice(&imm32(7));         // mov ecx,7
    c.extend_from_slice(&[0xF7, 0xF1]);                   // div ecx -> eax=14 edx=2
    c.extend_from_slice(&[0x01, 0xD0]);                   // add eax,edx -> 16
    c.push(0xB9); c.extend_from_slice(&imm32(-5i32 as u32)); // mov ecx,-5
    c.extend_from_slice(&[0xF7, 0xD9]);                   // neg ecx -> 5
    c.extend_from_slice(&[0x01, 0xC8]);                   // add eax,ecx -> 21
    c.extend_from_slice(&[0x6B, 0xC0, 0x03]);             // imul eax,eax,3 -> 63
    c.extend_from_slice(&[0x50, 0x5B, 0x89, 0xD8]);       // push rax; pop rbx; mov eax,ebx
    c.extend_from_slice(&[0x89, 0xC1]);                   // mov ecx,eax
    exit_via_thunk(&mut c);
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(63) => (true, "shifts/SETcc/MOVZX/DIV/NEG/IMUL/PUSH/POP -> 63".into()),
        Ok(_) => (false, format!("exit={:?}", cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 6: 64-bit SBB/ADC borrow/carry chain ----
fn sbb_adc() -> (bool, String) {
    let mut c = Vec::new();
    c.extend_from_slice(&[0x48, 0x31, 0xC0]);             // xor rax,rax
    c.extend_from_slice(&[0x48, 0x83, 0xE8, 0x01]);       // sub rax,1 (CF=1)
    c.push(0x48); c.push(0xBA); c.extend_from_slice(&imm64(5)); // mov rdx,5
    c.extend_from_slice(&[0x48, 0x83, 0xDA, 0x00]);       // sbb rdx,0 -> 4 (CF=0)
    c.extend_from_slice(&[0x48, 0x83, 0xFA, 0x05]);       // cmp rdx,5 (CF=1)
    c.extend_from_slice(&[0x48, 0x83, 0xD2, 0x00]);       // adc rdx,0 -> 5
    c.extend_from_slice(&[0x89, 0xD1]);                   // mov ecx,edx
    exit_via_thunk(&mut c);
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(5) => (true, "64-bit SBB/ADC chain -> 5".into()),
        Ok(_) => (false, format!("exit={:?}", cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Synthetic PE builder (one .text section, real import directory + IAT).
// Mirrors the verification harness `build_pe`.
// ---------------------------------------------------------------------------

/// Build a minimal PE32+ image with one `.text` section containing `code`,
/// `msg`, and a real import table for `imports` (dll, [functions]).
/// Returns (raw_bytes, section_rva, msg_offset_in_section).
pub fn build_pe(code: &[u8], msg: &[u8], imports: &[(&str, &[&str])]) -> (Vec<u8>, u32, usize) {
    let sec_rva: u32 = 0x1000;
    let base: u64 = 0x1_4000_0000;
    let msg_off = code.len();
    let mut p = msg_off + msg.len();
    let idir_off = p; p += 20 * imports.len() + 20;
    let thunks_off = p;
    let thunk_count: usize = imports.iter().map(|(_, f)| f.len() + 1).sum();
    p += 8 * thunk_count;
    let names_off = p;

    // names blob
    let mut blob: Vec<u8> = Vec::new();
    let mut dll_name_rvas = Vec::new();
    let mut fn_name_rvas: Vec<Vec<usize>> = Vec::new();
    for (dll, funcs) in imports {
        dll_name_rvas.push(names_off + blob.len());
        blob.extend_from_slice(dll.as_bytes()); blob.push(0);
        let mut fr = Vec::new();
        for f in *funcs {
            fr.push(names_off + blob.len());
            blob.extend_from_slice(&[0, 0]); // hint = 0
            blob.extend_from_slice(f.as_bytes()); blob.push(0);
        }
        fn_name_rvas.push(fr);
    }
    let total = names_off + blob.len();

    let mut sec = vec![0u8; total];
    sec[..code.len()].copy_from_slice(code);
    sec[msg_off..msg_off + msg.len()].copy_from_slice(msg);
    sec[names_off..names_off + blob.len()].copy_from_slice(&blob);

    let mut thunk_base_off = thunks_off;
    for (k, (dll, funcs)) in imports.iter().enumerate() {
        let _ = dll;
        let ilt_rva = sec_rva + thunk_base_off as u32;
        let o = idir_off + k * 20;
        sec[o..o + 4].copy_from_slice(&ilt_rva.to_le_bytes());          // OriginalFirstThunk
        sec[o + 12..o + 16].copy_from_slice(&(sec_rva + dll_name_rvas[k] as u32).to_le_bytes()); // Name
        sec[o + 16..o + 20].copy_from_slice(&ilt_rva.to_le_bytes());    // FirstThunk (IAT)
        for (j, _) in funcs.iter().enumerate() {
            let to = thunk_base_off + j * 8;
            let v = sec_rva + fn_name_rvas[k][j] as u32;
            sec[to..to + 8].copy_from_slice(&(v as u64).to_le_bytes());
        }
        thunk_base_off += 8 * (funcs.len() + 1);
    }

    // DOS header
    let mut dos = vec![0u8; 0x80];
    dos[0..2].copy_from_slice(b"MZ");
    dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    // COFF
    let mut coff = vec![0u8; 20];
    coff[0..2].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
    coff[2..4].copy_from_slice(&1u16.to_le_bytes());      // 1 section
    coff[16..18].copy_from_slice(&240u16.to_le_bytes());  // opt size
    coff[18..20].copy_from_slice(&0x22u16.to_le_bytes()); // characteristics
    // Optional header (PE32+)
    let mut opt = vec![0u8; 240];
    opt[0..2].copy_from_slice(&0x20bu16.to_le_bytes());   // magic
    opt[16..20].copy_from_slice(&sec_rva.to_le_bytes());  // entry rva
    opt[24..32].copy_from_slice(&base.to_le_bytes());     // image base
    opt[56..60].copy_from_slice(&(sec_rva + total as u32).to_le_bytes()); // size of image
    opt[68..70].copy_from_slice(&3u16.to_le_bytes());     // console subsystem
    opt[112 + 8..112 + 12].copy_from_slice(&(sec_rva + idir_off as u32).to_le_bytes()); // import dir rva
    opt[112 + 12..112 + 16].copy_from_slice(&(20 * imports.len() as u32 + 20).to_le_bytes()); // import dir size

    let mut raw = dos;
    raw.extend_from_slice(b"PE\0\0");
    raw.extend_from_slice(&coff);
    raw.extend_from_slice(&opt);
    // section header
    let mut sh = vec![0u8; 40];
    sh[0..5].copy_from_slice(b".text");
    sh[8..12].copy_from_slice(&(total as u32).to_le_bytes());   // virtual size
    sh[12..16].copy_from_slice(&sec_rva.to_le_bytes());         // virtual address
    sh[16..20].copy_from_slice(&(total as u32).to_le_bytes());  // raw size
    sh[20..24].copy_from_slice(&0x400u32.to_le_bytes());        // raw ptr
    sh[36..40].copy_from_slice(&0x6000_0020u32.to_le_bytes());  // characteristics
    raw.extend_from_slice(&sh);
    // pad headers to 0x400
    while raw.len() < 0x400 { raw.push(0); }
    raw.extend_from_slice(&sec);
    (raw, sec_rva, msg_off)
}

// ---------------------------------------------------------------------------
// Stage-9 acceptance fixture: a PE32+ that raises an exception inside a
// __try, handles it via a scope-table __except, then proves LoadString,
// FindResource/LockResource/SizeofResource, a TLS callback + TLS data, and a
// delay-bound import. Returns (raw, tlsval_va, cbreason_va, tick_va).
// ---------------------------------------------------------------------------
pub fn seh_rsrc_fixture() -> (Vec<u8>, u64, u64, u64) {
    let imports: &[(&str, &[&str])] = &[
        ("kernel32.dll", &["RaiseException", "ExitProcess", "WriteFile",
                           "FindResourceA", "LoadResource", "LockResource", "SizeofResource"]),
        ("user32.dll", &["LoadStringA"]),
    ];
    let delay: &[(&str, &[&str])] = &[("kernel32.dll", &["GetTickCount"])];
    // IAT slot indices (kernel32 block first, then user32).
    let i_raise = 0usize; let i_exit = 1; let i_write = 2; let i_find = 3;
    let i_load = 4; let i_lock = 5; let i_size = 6; let i_lstr = 8; // user32 block after kernel32 terminator

    // Data zone at code offset 0x800 (inside the section, RWX).
    let buf_off = 0x800usize; let written_off = 0x880; let tlsval_off = 0x890;
    let cbreason_off = 0x898; let tick_off = 0x8A0;

    // Pass 1: learn layout with placeholder blobs.
    let xdata0 = vec![0u8; 32];
    let rsrc0 = vec![0u8; 0x400];
    let tls0 = vec![0u8; 8];
    let f0 = build_pe64_full(&vec![0u8; 0x900], b"", imports, delay, &xdata0,
                             &[(0, 0, 0)], &rsrc0, &tls0, 1);
    let base = f0.base; let sr = f0.sec_rva as u64;
    let va = |off: usize| base + sr + off as u64;
    let iat = base + f0.iat_rva as u64;
    let diat = base + f0.delay_iat_rva as u64;

    // --- guest code ---
    let mut code = vec![0u8; 0x900];
    let mut pos = 0usize;
    // rip-relative helpers patch disp32 at `patch` for an instruction ending at `end`.
    let rip_disp = |target: u64, end: usize| -> [u8; 4] {
        (((target as i64) - (va(end) as i64)) as i32 as u32).to_le_bytes()
    };
    macro_rules! emit { ($b:expr) => {{ code[pos..pos + $b.len()].copy_from_slice(&$b); pos += $b.len(); }}; }
    // main @0
    emit!([0x48, 0x83, 0xEC, 0x28]);             // sub rsp,0x28
    emit!([0xB9, 0x34, 0x12, 0x00, 0xE0]);       // mov ecx,0xE0001234
    emit!([0x31, 0xD2, 0x4D, 0x31, 0xC0, 0x4D, 0x31, 0xC9]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]); // call [RaiseException]
    let d = rip_disp(iat + i_raise as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0xB9, 99, 0, 0, 0]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]); // call [ExitProcess(99)]
    let d = rip_disp(iat + i_exit as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    let main_end = pos;
    // filter @0x100
    pos = 0x100;
    emit!([0xB8, 1, 0, 0, 0, 0xC3]);             // mov eax,1 ; ret
    // except body @0x140
    pos = 0x140;
    // LoadStringA(0, 3, buf, 64)
    emit!([0x31, 0xC9, 0xBA, 3, 0, 0, 0]);
    let p = pos; emit!([0x4C, 0x8D, 0x05, 0, 0, 0, 0]); // lea r8,[buf]
    let d = rip_disp(va(buf_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0x41, 0xB9, 64, 0, 0, 0]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_lstr as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // WriteFile(-11, buf, eax, &written, 0)
    emit!([0x49, 0x89, 0xC0]);                   // mov r8,rax
    emit!([0x48, 0xC7, 0xC1, 0xF5, 0xFF, 0xFF, 0xFF]); // mov rcx,-11
    let p = pos; emit!([0x48, 0x8D, 0x15, 0, 0, 0, 0]); // lea rdx,[buf]
    let d = rip_disp(va(buf_off), pos); code[p+3..p+7].copy_from_slice(&d);
    let p = pos; emit!([0x4C, 0x8D, 0x0D, 0, 0, 0, 0]); // lea r9,[written]
    let d = rip_disp(va(written_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0x48, 0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]); // [rsp+32]=0
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_write as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // FindResourceA(0, 1, 10) -> rbx
    emit!([0x31, 0xC9, 0xBA, 1, 0, 0, 0, 0x41, 0xB8, 10, 0, 0, 0]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_find as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x48, 0x89, 0xC3]);                   // mov rbx,rax
    // LoadResource(0, rbx)
    emit!([0x31, 0xC9, 0x48, 0x89, 0xDA]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_load as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // SizeofResource(0, rbx) -> r8
    emit!([0x31, 0xC9, 0x48, 0x89, 0xDA]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_size as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x49, 0x89, 0xC0]);                   // mov r8,rax (len)
    // LockResource(rbx) -> rdx
    emit!([0x48, 0x89, 0xD9]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_lock as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x48, 0x89, 0xC2]);                   // mov rdx,rax (ptr)
    // WriteFile(-11, ptr, len, &written, 0)
    emit!([0x48, 0xC7, 0xC1, 0xF5, 0xFF, 0xFF, 0xFF]);
    let p = pos; emit!([0x4C, 0x8D, 0x0D, 0, 0, 0, 0]);
    let d = rip_disp(va(written_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0x48, 0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_write as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // GetTickCount via DELAY IAT -> [tick]
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(diat, pos); code[p+2..p+6].copy_from_slice(&d);
    let p = pos; emit!([0x48, 0x89, 0x05, 0, 0, 0, 0]); // mov [tick],rax
    let d = rip_disp(va(tick_off), pos); code[p+3..p+7].copy_from_slice(&d);
    // TLS value: gs:[0x58] -> array; idx=[tls_index]; val=[[array+idx*8]]
    emit!([0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0]); // mov rax,gs:[0x58]
    let p = pos; emit!([0x8B, 0x0D, 0, 0, 0, 0]);  // mov ecx,[tls_index]
    let d = rip_disp(base + f0.tls_index_rva as u64, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x48, 0x8B, 0x04, 0xC8]);             // mov rax,[rax+rcx*8]
    emit!([0x48, 0x8B, 0x00]);                   // mov rax,[rax]
    let p = pos; emit!([0x48, 0x89, 0x05, 0, 0, 0, 0]); // mov [tlsval],rax
    let d = rip_disp(va(tlsval_off), pos); code[p+3..p+7].copy_from_slice(&d);
    // ExitProcess(0)
    emit!([0x31, 0xC9]);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(iat + i_exit as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // TLS callback @0x300: mov [cbreason], rdx ; ret
    pos = 0x300;
    let p = pos; emit!([0x48, 0x89, 0x15, 0, 0, 0, 0]);
    let d = rip_disp(va(cbreason_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0xC3]);

    // --- xdata: UNWIND_INFO for main (alloc_small 0x28) + scope table ---
    let xdata_rva = sr as u32 + f0.xdata_off as u32;
    let mut xd = vec![0u8; 32];
    xd[0] = 1 | (1 << 3);          // version 1, UNW_FLAG_EHANDLER
    xd[1] = 4;                     // SizeOfProlog
    xd[2] = 1;                     // CountOfCodes
    xd[3] = 0;
    xd[4..6].copy_from_slice(&(4u16 | (2 << 8) | (4 << 12)).to_le_bytes()); // ALLOC_SMALL 0x28 @4
    xd[8..12].copy_from_slice(&((sr as u32) + 0x105).to_le_bytes()); // handler RVA (filter's ret)
    xd[12..16].copy_from_slice(&1u32.to_le_bytes()); // scope count
    xd[16..20].copy_from_slice(&(sr as u32).to_le_bytes());            // Begin = main
    xd[20..24].copy_from_slice(&(sr as u32 + main_end as u32).to_le_bytes()); // End
    xd[24..28].copy_from_slice(&(sr as u32 + 0x100).to_le_bytes());    // filter
    xd[28..32].copy_from_slice(&(sr as u32 + 0x140).to_le_bytes());    // except body
    let pdata = [(sr as u32, sr as u32 + 0x100, xdata_rva)];

    // --- rsrc tree: RT_STRING block 1 (slot 3) + RCDATA id 1 ---
    let rsrc_rva = sr as u32 + f0.rsrc_off as u32;
    let mut rs = vec![0u8; 0x400];
    let w16 = |b: &mut Vec<u8>, o: usize, v: u16| b[o..o+2].copy_from_slice(&v.to_le_bytes());
    let w32 = |b: &mut Vec<u8>, o: usize, v: u32| b[o..o+4].copy_from_slice(&v.to_le_bytes());
    w16(&mut rs, 14, 2);
    w32(&mut rs, 16, 6);  w32(&mut rs, 20, 0x8000_0040);  // STRING
    w32(&mut rs, 24, 10); w32(&mut rs, 28, 0x8000_0080);  // RCDATA
    w16(&mut rs, 0x40 + 14, 1); w32(&mut rs, 0x40 + 16, 1); w32(&mut rs, 0x40 + 20, 0x8000_00C0);
    w16(&mut rs, 0xC0 + 14, 1); w32(&mut rs, 0xC0 + 16, 0x409); w32(&mut rs, 0xC0 + 20, 0x100);
    w16(&mut rs, 0x80 + 14, 1); w32(&mut rs, 0x80 + 16, 1); w32(&mut rs, 0x80 + 20, 0x8000_00E0);
    w16(&mut rs, 0xE0 + 14, 1); w32(&mut rs, 0xE0 + 16, 0x409); w32(&mut rs, 0xE0 + 20, 0x120);
    // string block @0x200: slot 3 = "SEH+RESOURCE OK\n"
    let s: Vec<u16> = "SEH+RESOURCE OK\n".encode_utf16().collect();
    let mut blk = vec![0u8; 2 * 16 + 2 + s.len() * 2];
    let mut o = 0usize;
    for i in 0..16 {
        if i == 3 {
            blk[o..o+2].copy_from_slice(&(s.len() as u16).to_le_bytes()); o += 2;
            for u in &s { blk[o..o+2].copy_from_slice(&u.to_le_bytes()); o += 2; }
        } else { o += 2; }
    }
    rs[0x200..0x200 + blk.len()].copy_from_slice(&blk);
    w32(&mut rs, 0x100, rsrc_rva + 0x200); w32(&mut rs, 0x104, blk.len() as u32);
    let rc = b"SIMORGH-RESOURCE-OK\n";
    rs[0x300..0x300 + rc.len()].copy_from_slice(rc);
    w32(&mut rs, 0x120, rsrc_rva + 0x300); w32(&mut rs, 0x124, rc.len() as u32);

    // --- TLS data: initial value 0x544C5331 ("1SLT") ---
    let tls = 0x544C_5331u64.to_le_bytes().to_vec();

    // Pass 2: final image, then patch the TLS callback VA into the array.
    let mut f = build_pe64_full(&code, b"", imports, delay, &xd, &pdata, &rs, &tls, 1);
    let cb_off = (f.tls_cb_rva - f.sec_rva) as usize;
    let cb_va = va(0x300);
    f.raw[0x400 + cb_off..0x400 + cb_off + 8].copy_from_slice(&cb_va.to_le_bytes());
    (f.raw, va(tlsval_off), va(cbreason_off), va(tick_off))
}

// ---------------------------------------------------------------------------
// Stage-11 acceptance fixture: a PE32 guest that renders a 440 Hz tone through
// WASAPI (CoCreateInstance(MMDeviceEnumerator) -> GetDefaultAudioEndpoint ->
// Activate(IAudioClient) -> Initialize -> GetService(IAudioRenderClient) ->
// Start -> GetBuffer/ReleaseBuffer -> Stop), then prints "WASAPI OK".
// ---------------------------------------------------------------------------
pub fn wasapi_fixture() -> Vec<u8> {
    fn push(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
    fn pushmem(c: &mut Vec<u8>, a: u32) { c.push(0xFF); c.push(0x35); c.extend_from_slice(&a.to_le_bytes()); }
    fn call_iat(c: &mut Vec<u8>, sites: &mut Vec<usize>) { c.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); sites.push(c.len() - 4); }
    fn com_call(c: &mut Vec<u8>, obj: u32, method: u32) {
        pushmem(c, obj);
        c.push(0xA1); c.extend_from_slice(&obj.to_le_bytes());
        c.extend_from_slice(&[0x8B, 0x00]);
        let off = method * 4;
        if off < 128 { c.extend_from_slice(&[0xFF, 0x50, off as u8]); }
        else { c.extend_from_slice(&[0xFF, 0x90]); c.extend_from_slice(&off.to_le_bytes()); }
    }
    fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
    fn mov_eax_mem(c: &mut Vec<u8>, a: u32) { c.push(0xA1); c.extend_from_slice(&a.to_le_bytes()); }
    fn mov_eax_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB8); c.extend_from_slice(&v.to_le_bytes()); }
    fn mov_ecx_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB9); c.extend_from_slice(&v.to_le_bytes()); }
    fn mov_edi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBF); c.extend_from_slice(&v.to_le_bytes()); }
    fn mov_esi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBE); c.extend_from_slice(&v.to_le_bytes()); }
    let _ = mov_mem_eax; let _ = mov_eax_imm; let _ = mov_edi_imm;

    let imports: &[(&str, &[&str])] = &[
        ("ole32.dll", &["CoCreateInstance"]),
        ("kernel32.dll", &["GetStdHandle", "WriteFile", "ExitProcess"]),
    ];
    // site kinds: 0 CoCreateInstance, 1 GetStdHandle, 2 WriteFile, 3 ExitProcess
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut kind = Vec::new();
    // data-blob offsets (patched into absolute guest addresses after build)
    let mut patch: Vec<(usize, &'static str)> = Vec::new(); // (code offset, data label)

    // CoCreateInstance(&clsid, 0, CLSCTX_INPROC=1, &iid_enum, &enum_ptr)
    patch.push((code.len() + 1, "enum_ptr")); push(&mut code, 0);
    patch.push((code.len() + 1, "iid_enum")); push(&mut code, 0);
    push(&mut code, 1); push(&mut code, 0);
    patch.push((code.len() + 1, "clsid")); push(&mut code, 0);
    call_iat(&mut code, &mut sites); kind.push(0);
    // enum->GetDefaultAudioEndpoint(0, 0, &dev_ptr)
    patch.push((code.len() + 1, "dev_ptr")); push(&mut code, 0);
    push(&mut code, 0); push(&mut code, 0);
    // com_call needs the enum_ptr address; patch the pushmem + mov eax,[obj]
    let enum_obj_site = code.len();
    com_call(&mut code, 0, 4);
    patch.push((enum_obj_site + 2, "enum_ptr"));
    patch.push((enum_obj_site + 7, "enum_ptr"));
    // dev->Activate(&iid_acl, 1, 0, &client_ptr)
    patch.push((code.len() + 1, "client_ptr")); push(&mut code, 0);
    push(&mut code, 0); push(&mut code, 1);
    patch.push((code.len() + 1, "iid_acl")); push(&mut code, 0);
    let dev_obj_site = code.len();
    com_call(&mut code, 0, 3);
    patch.push((dev_obj_site + 2, "dev_ptr"));
    patch.push((dev_obj_site + 7, "dev_ptr"));
    // client->Initialize(0,0, dur=1_000_000, 0, &wfx, 0)  [8 dword args]
    push(&mut code, 0); // sessionGuid
    patch.push((code.len() + 1, "wfx")); push(&mut code, 0); // pFormat
    push(&mut code, 0); push(&mut code, 0); // periodicity lo/hi
    push(&mut code, 0); push(&mut code, 1_000_000); // duration lo/hi
    push(&mut code, 0); push(&mut code, 0); // flags, share
    let cli_obj_site = code.len();
    com_call(&mut code, 0, 3);
    patch.push((cli_obj_site + 2, "client_ptr"));
    patch.push((cli_obj_site + 7, "client_ptr"));
    // client->GetBufferSize(&bufsz)
    patch.push((code.len() + 1, "bufsz")); push(&mut code, 0);
    let cli2 = code.len(); com_call(&mut code, 0, 4);
    patch.push((cli2 + 2, "client_ptr")); patch.push((cli2 + 7, "client_ptr"));
    // client->GetService(&iid_render, &render_ptr)
    patch.push((code.len() + 1, "render_ptr")); push(&mut code, 0);
    patch.push((code.len() + 1, "iid_render")); push(&mut code, 0);
    let cli3 = code.len(); com_call(&mut code, 0, 14);
    patch.push((cli3 + 2, "client_ptr")); patch.push((cli3 + 7, "client_ptr"));
    // client->Start()
    let cli4 = code.len(); com_call(&mut code, 0, 10);
    patch.push((cli4 + 2, "client_ptr")); patch.push((cli4 + 7, "client_ptr"));
    // render->GetBuffer(441, &data_ptr)
    patch.push((code.len() + 1, "data_ptr")); push(&mut code, 0);
    push(&mut code, 441);
    let rc_site = code.len(); com_call(&mut code, 0, 3);
    patch.push((rc_site + 2, "render_ptr")); patch.push((rc_site + 7, "render_ptr"));
    // copy sine table: esi=&sine, edi=[data_ptr], ecx=441 dwords; rep movsd
    patch.push((code.len() + 1, "sine")); mov_esi_imm(&mut code, 0);
    mov_eax_mem(&mut code, 0); let dp_site = code.len() - 4; patch.push((dp_site, "data_ptr"));
    code.extend_from_slice(&[0x89, 0xC7]); // mov edi,eax
    mov_ecx_imm(&mut code, 441);
    code.extend_from_slice(&[0xF3, 0xA5]); // rep movsd
    // render->ReleaseBuffer(441, 0)
    push(&mut code, 0); push(&mut code, 441);
    let rc2 = code.len(); com_call(&mut code, 0, 4);
    patch.push((rc2 + 2, "render_ptr")); patch.push((rc2 + 7, "render_ptr"));
    // client->Stop()
    let cli5 = code.len(); com_call(&mut code, 0, 11);
    patch.push((cli5 + 2, "client_ptr")); patch.push((cli5 + 7, "client_ptr"));
    // WriteFile(GetStdHandle(-11), msg, 10, &written, 0)
    push(&mut code, 0);
    patch.push((code.len() + 1, "written")); push(&mut code, 0);
    push(&mut code, 10);
    patch.push((code.len() + 1, "msg")); push(&mut code, 0);
    push(&mut code, 0xFFFF_FFF5); // -11
    call_iat(&mut code, &mut sites); kind.push(1); // GetStdHandle
    code.push(0x50); // push eax (handle)
    call_iat(&mut code, &mut sites); kind.push(2); // WriteFile
    // ExitProcess(0)
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(3);

    // ---- data blob ----
    let mut msg = Vec::new();
    let mut offs: Vec<(&'static str, usize)> = Vec::new();
    fn put(msg: &mut Vec<u8>, offs: &mut Vec<(&'static str, usize)>, label: &'static str, bytes: &[u8]) {
        offs.push((label, msg.len()));
        msg.extend_from_slice(bytes);
    }
    fn guid_bytes(d1: u32) -> Vec<u8> { let mut v = d1.to_le_bytes().to_vec(); v.extend_from_slice(&[0u8; 12]); v }
    let mut wfx = vec![0u8; 18];
    wfx[0..2].copy_from_slice(&1u16.to_le_bytes());
    wfx[2..4].copy_from_slice(&2u16.to_le_bytes());
    wfx[4..8].copy_from_slice(&44100u32.to_le_bytes());
    wfx[8..12].copy_from_slice(&(44100u32 * 4).to_le_bytes());
    wfx[12..14].copy_from_slice(&4u16.to_le_bytes());
    wfx[14..16].copy_from_slice(&16u16.to_le_bytes());
    put(&mut msg, &mut offs, "wfx", &wfx);
    put(&mut msg, &mut offs, "clsid", &guid_bytes(0xBCDE_0395));
    put(&mut msg, &mut offs, "iid_enum", &guid_bytes(0xA956_64D2));
    put(&mut msg, &mut offs, "iid_acl", &guid_bytes(0x1CB9_AD4C));
    put(&mut msg, &mut offs, "iid_render", &guid_bytes(0xF294_ACFC));
    put(&mut msg, &mut offs, "enum_ptr", &[0u8; 4]);
    put(&mut msg, &mut offs, "dev_ptr", &[0u8; 4]);
    put(&mut msg, &mut offs, "client_ptr", &[0u8; 4]);
    put(&mut msg, &mut offs, "render_ptr", &[0u8; 4]);
    put(&mut msg, &mut offs, "data_ptr", &[0u8; 4]);
    put(&mut msg, &mut offs, "bufsz", &[0u8; 4]);
    put(&mut msg, &mut offs, "written", &[0u8; 4]);
    // 441 frames of 440 Hz sine, stereo 16-bit
    let mut sine = Vec::new();
    for i in 0..441u32 {
        let s = ((2.0 * std::f64::consts::PI * 440.0 * (i as f64) / 44100.0).sin() * 12000.0) as i16;
        let u = s as u16 as u32;
        sine.extend_from_slice(&(u | (u << 16)).to_le_bytes());
    }
    put(&mut msg, &mut offs, "sine", &sine);
    put(&mut msg, &mut offs, "msg", b"WASAPI OK\n");

    // ---- patch ----
    let (raw0, _, msg_off) = build_pe32(&code, &msg, imports);
    let pe0 = crate::pe::PeFile::parse(raw0).unwrap();
    let iat: Vec<u64> = pe0.imports.iter().map(|i| pe0.image_base + i.iat_rva as u64).collect();
    for i in 0..sites.len() {
        let v = match kind[i] { 0 => iat[0], 1 => iat[1], 2 => iat[1] + 4, _ => iat[1] + 8 };
        code[sites[i]..sites[i] + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    let addr = |label: &str| -> u32 {
        let o = offs.iter().find(|(l, _)| *l == label).unwrap().1;
        base + o as u32
    };
    for (off, label) in &patch {
        code[*off..*off + 4].copy_from_slice(&addr(label).to_le_bytes());
    }
    let (raw, _, _) = build_pe32(&code, &msg, imports);
    raw
}

// ---- test 15: x64 SEH + resources + TLS + delay-load end-to-end ----
fn seh_rsrc() -> (bool, String) {
    let (raw, tlsval, cbreason, tick) = seh_rsrc_fixture();
    let pe = match crate::pe::PeFile::parse(raw) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = 64;
    win32::register_builtins(&mut cpu);
    let entry = pe.load_into(&mut cpu.mem);
    cpu.image_base = pe.image_base;
    cpu.exe_path = "sehdemo.exe".into();
    cpu.register_exe_module("sehdemo.exe", pe.image_base, pe.size_of_image as u64, &pe);
    let unres = win32::resolve_imports(&mut cpu, &pe);
    cpu.mem.map(crate::STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.r[RSP] = crate::STACK_TOP;
    cpu.rip = entry;
    cpu.max_steps = 2_000_000;
    cpu.init_process(pe.image_base);
    cpu.init_tls_module(&pe, pe.image_base);
    if let Err(e) = cpu.run() {
        return (false, format!("{} rip={:#x} steps={} out={:?} halted={}", e, cpu.rip, cpu.steps,
            String::from_utf8_lossy(&cpu.output), cpu.halted));
    }
    let out = String::from_utf8_lossy(&cpu.output).to_string();
    let ok = cpu.exit_code == Some(0) && unres.is_empty()
        && out.contains("SEH+RESOURCE OK") && out.contains("SIMORGH-RESOURCE-OK")
        && cpu.mem.r64(tlsval) == 0x544C_5331
        && cpu.mem.r64(cbreason) == 1
        && cpu.mem.r64(tick) != 0;
    if ok {
        (true, "x64 .pdata SEH (__except) + LoadString + FindResource/LockResource + TLS callback + delay import".into())
    } else {
        (false, format!("exit={:?} out={:?} tls={:#x} cb={} tick={} unres={:?}",
            cpu.exit_code, out, cpu.mem.r64(tlsval), cpu.mem.r64(cbreason), cpu.mem.r64(tick), unres))
    }
}

// ---- test 7: PE end-to-end (parse -> load -> IAT resolve -> indirect CALL) ----
fn pe_end_to_end() -> (bool, String) {
    // mov ecx,55 ; call [rip+IAT.ExitProcess] ; hlt
    let mut code = Vec::new();
    code.push(0xB9); code.extend_from_slice(&imm32(55));
    let call_pos = code.len();
    code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]);
    code.push(0xF4);
    let imports: &[(&str, &[&str])] = &[("kernel32.dll", &["ExitProcess"])];
    // first pass to learn IAT rva
    let (raw0, _, _) = build_pe(&code, b"", imports);
    let pe0 = match crate::pe::PeFile::parse(raw0) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let iat_rva = pe0.imports[0].iat_rva;
    let base = pe0.image_base;
    let rip_after = base + 0x1000 + call_pos as u64 + 6;
    let disp = (base + iat_rva as u64) as i64 - rip_after as i64;
    code[call_pos + 2..call_pos + 6].copy_from_slice(&imm32(disp as u32));
    let (raw, _, _) = build_pe(&code, b"", imports);
    match crate::run_pe_bytes(raw, false, 1_000_000) {
        Ok(rep) if rep.exit_code == Some(55) && rep.unresolved_imports.is_empty() =>
            (true, "parse->load->IAT->indirect CALL->ExitProcess(55)".into()),
        Ok(rep) => (false, format!("exit={:?} unresolved={:?}", rep.exit_code, rep.unresolved_imports)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 8: hello through a real PE import table (WriteFile + ExitProcess) ----
fn hello_iat() -> (bool, String) {
    let msg = b"Hello via IAT!\n";
    let written: u64 = 0x1_4010_0000;
    let mut code = Vec::new();
    code.extend_from_slice(&[0x48, 0xC7, 0xC1]); code.extend_from_slice(&imm32(-11i32 as u32)); // mov rcx,-11
    let lea = code.len(); code.extend_from_slice(&[0x48, 0x8D, 0x15, 0, 0, 0, 0]); // lea rdx,[rip+msg]
    code.push(0x49); code.push(0xB8); code.extend_from_slice(&imm64(msg.len() as u64)); // mov r8,len
    let l9 = code.len(); code.extend_from_slice(&[0x4C, 0x8D, 0x0D, 0, 0, 0, 0]); // lea r9,[rip+written]
    let wpos = code.len(); code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); // call [IAT.WriteFile]
    code.extend_from_slice(&[0x31, 0xC9]); // xor ecx,ecx
    let epos = code.len(); code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); // call [IAT.ExitProcess]
    code.push(0xF4);
    let imports: &[(&str, &[&str])] = &[("kernel32.dll", &["WriteFile", "ExitProcess"])];
    let (raw0, sec_rva, msg_off) = build_pe(&code, msg, imports);
    let pe0 = match crate::pe::PeFile::parse(raw0) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let base = pe0.image_base;
    let iat = base + pe0.imports[0].iat_rva as u64;
    let msg_addr = base + sec_rva as u64 + msg_off as u64;
    let rip = |pos: usize, len: usize| base + sec_rva as u64 + pos as u64 + len as u64;
    code[lea + 3..lea + 7].copy_from_slice(&imm32((msg_addr as i64 - rip(lea, 7) as i64) as u32));
    code[l9 + 3..l9 + 7].copy_from_slice(&imm32((written as i64 - rip(l9, 7) as i64) as u32));
    code[wpos + 2..wpos + 6].copy_from_slice(&imm32(((iat) as i64 - rip(wpos, 6) as i64) as u32));
    code[epos + 2..epos + 6].copy_from_slice(&imm32(((iat + 8) as i64 - rip(epos, 6) as i64) as u32));
    let (raw, _, _) = build_pe(&code, msg, imports);
    // run via the low-level path so we can inspect the written-bytes slot
    let pe = match crate::pe::PeFile::parse(raw) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let mut cpu = Cpu::new(GuestMemory::new());
    win32::register_builtins(&mut cpu);
    let entry = pe.load_into(&mut cpu.mem);
    let unres = win32::resolve_imports(&mut cpu, &pe);
    cpu.mem.map(crate::STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.r[RSP] = crate::STACK_TOP;
    cpu.rip = entry;
    match cpu.run() {
        Ok(_) if cpu.output == msg && cpu.exit_code == Some(0)
              && cpu.mem.r32(written) == msg.len() as u32 && unres.is_empty() =>
            (true, "WriteFile+ExitProcess through real PE import table".into()),
        Ok(_) => (false, format!("output={:?} exit={:?} written={}", cpu.output, cpu.exit_code, cpu.mem.r32(written))),
        Err(e) => (false, e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Synthetic PE32 (32-bit) builder — mirrors build_pe but with I386 machine,
// PE32 magic, a 32-bit image base and 4-byte import thunks.
// ---------------------------------------------------------------------------
pub fn build_pe32(code: &[u8], msg: &[u8], imports: &[(&str, &[&str])]) -> (Vec<u8>, u32, usize) {
    let sec_rva: u32 = 0x1000;
    let base: u32 = 0x0040_0000;
    let msg_off = code.len();
    let mut p = msg_off + msg.len();
    let idir_off = p; p += 20 * imports.len() + 20;
    let thunks_off = p;
    let thunk_count: usize = imports.iter().map(|(_, f)| f.len() + 1).sum();
    p += 4 * thunk_count;
    let names_off = p;
    let mut blob: Vec<u8> = Vec::new();
    let mut dll_name_rvas = Vec::new();
    let mut fn_name_rvas: Vec<Vec<usize>> = Vec::new();
    for (dll, funcs) in imports {
        dll_name_rvas.push(names_off + blob.len());
        blob.extend_from_slice(dll.as_bytes()); blob.push(0);
        let mut fr = Vec::new();
        for f in *funcs {
            fr.push(names_off + blob.len());
            blob.extend_from_slice(&[0, 0]);
            blob.extend_from_slice(f.as_bytes()); blob.push(0);
        }
        fn_name_rvas.push(fr);
    }
    let total = names_off + blob.len();
    let mut sec = vec![0u8; total];
    sec[..code.len()].copy_from_slice(code);
    sec[msg_off..msg_off + msg.len()].copy_from_slice(msg);
    sec[names_off..names_off + blob.len()].copy_from_slice(&blob);
    let mut thunk_base_off = thunks_off;
    for (k, (_dll, funcs)) in imports.iter().enumerate() {
        let ilt_rva = sec_rva + thunk_base_off as u32;
        let o = idir_off + k * 20;
        sec[o..o + 4].copy_from_slice(&ilt_rva.to_le_bytes());
        sec[o + 12..o + 16].copy_from_slice(&(sec_rva + dll_name_rvas[k] as u32).to_le_bytes());
        sec[o + 16..o + 20].copy_from_slice(&ilt_rva.to_le_bytes());
        for (j, _) in funcs.iter().enumerate() {
            let to = thunk_base_off + j * 4;
            let v = sec_rva + fn_name_rvas[k][j] as u32;
            sec[to..to + 4].copy_from_slice(&v.to_le_bytes());
        }
        thunk_base_off += 4 * (funcs.len() + 1);
    }
    let mut dos = vec![0u8; 0x80];
    dos[0..2].copy_from_slice(b"MZ");
    dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    let mut coff = vec![0u8; 20];
    coff[0..2].copy_from_slice(&0x014cu16.to_le_bytes()); // I386
    coff[2..4].copy_from_slice(&1u16.to_le_bytes());
    coff[16..18].copy_from_slice(&224u16.to_le_bytes());  // PE32 opt size
    coff[18..20].copy_from_slice(&0x0102u16.to_le_bytes());
    let mut opt = vec![0u8; 224];
    opt[0..2].copy_from_slice(&0x10bu16.to_le_bytes());   // PE32 magic
    opt[16..20].copy_from_slice(&sec_rva.to_le_bytes());
    opt[28..32].copy_from_slice(&base.to_le_bytes());     // 32-bit image base
    opt[56..60].copy_from_slice(&(sec_rva + total as u32).to_le_bytes());
    opt[68..70].copy_from_slice(&3u16.to_le_bytes());
    opt[96 + 8..96 + 12].copy_from_slice(&(sec_rva + idir_off as u32).to_le_bytes());
    opt[96 + 12..96 + 16].copy_from_slice(&(20 * imports.len() as u32 + 20).to_le_bytes());
    let mut raw = dos;
    raw.extend_from_slice(b"PE\0\0");
    raw.extend_from_slice(&coff);
    raw.extend_from_slice(&opt);
    let mut sh = vec![0u8; 40];
    sh[0..5].copy_from_slice(b".text");
    sh[8..12].copy_from_slice(&(total as u32).to_le_bytes());
    sh[12..16].copy_from_slice(&sec_rva.to_le_bytes());
    sh[16..20].copy_from_slice(&(total as u32).to_le_bytes());
    sh[20..24].copy_from_slice(&0x400u32.to_le_bytes());
    sh[36..40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    raw.extend_from_slice(&sh);
    while raw.len() < 0x400 { raw.push(0); }
    raw.extend_from_slice(&sec);
    (raw, sec_rva, msg_off)
}

/// Build a minimal PE32 **DLL** with an export table, optional DllMain and
/// HIGHLOW base relocations. `exports` are (name, code-offset) pairs; ordinals
/// start at 1 in the given order. `entry_off` = DllMain code offset
/// (u32::MAX = no entry). `reloc_offsets` = code offsets of absolute dwords.
/// Preferred base defaults to 0x1000_0000; single `.text` section @0x1000.
// ---------------------------------------------------------------------------
// Synthetic PE32+ with .pdata/.xdata (SEH), .rsrc, TLS and delay imports —
// the stage-9 acceptance image. One section; the caller supplies the raw
// xdata/pdata/rsrc blobs (two-pass: build once to learn offsets, then fill).
// ---------------------------------------------------------------------------

pub struct Pe64Full {
    pub raw: Vec<u8>,
    pub base: u64,
    pub sec_rva: u32,
    pub msg_off: usize,
    pub iat_rva: u32,
    pub delay_iat_rva: u32,
    pub xdata_off: usize,
    pub pdata_off: usize,
    pub rsrc_off: usize,
    pub tls_index_rva: u32,
    pub tls_cb_rva: u32,
    pub tls_data_rva: u32,
    pub total: usize,
}

fn align(p: usize, a: usize) -> usize { (p + a - 1) & !(a - 1) }

fn names_blob(groups: &[(&str, &[&str])], start: usize) -> (Vec<u8>, Vec<usize>, Vec<Vec<usize>>) {
    let mut blob: Vec<u8> = Vec::new();
    let mut dll_rvas = Vec::new();
    let mut fn_rvas: Vec<Vec<usize>> = Vec::new();
    for (dll, funcs) in groups {
        dll_rvas.push(start + blob.len());
        blob.extend_from_slice(dll.as_bytes()); blob.push(0);
        let mut fr = Vec::new();
        for f in *funcs {
            fr.push(start + blob.len());
            blob.extend_from_slice(&[0, 0]);
            blob.extend_from_slice(f.as_bytes()); blob.push(0);
        }
        fn_rvas.push(fr);
    }
    (blob, dll_rvas, fn_rvas)
}

pub fn build_pe64_full(
    code: &[u8], msg: &[u8], imports: &[(&str, &[&str])], delay: &[(&str, &[&str])],
    xdata: &[u8], pdata: &[(u32, u32, u32)], rsrc: &[u8], tls_data: &[u8],
    tls_cb_count: usize,
) -> Pe64Full {
    let sec_rva: u32 = 0x1000;
    let base: u64 = 0x1_4000_0000;
    let msg_off = code.len();
    let mut p = msg_off + msg.len();
    let idir_off = p; p += 20 * imports.len() + 20;
    let ithunks_off = p;
    let ithunk_count: usize = imports.iter().map(|(_, f)| f.len() + 1).sum();
    p += 8 * ithunk_count;
    let inames_off = p;
    let (iblob, idll, ifn) = names_blob(imports, inames_off);
    p += iblob.len();
    let did_off = p; p += 32 * delay.len() + 32;
    let dthunks_off = p;
    let dthunk_count: usize = delay.iter().map(|(_, f)| f.len() + 1).sum();
    p += 8 * dthunk_count;
    let dhmod_off = p; p += 8 * delay.len().max(1);
    let dnames_off = p;
    let (dblob, ddll, dfn) = names_blob(delay, dnames_off);
    p += dblob.len();
    let xdata_off = align(p, 4); p = xdata_off + xdata.len();
    let pdata_off = p; p += 12 * pdata.len();
    let rsrc_off = align(p, 4); p = rsrc_off + rsrc.len();
    let tls_data_off = p; p += tls_data.len();
    let tls_cb_off = align(p, 8); p += 8 * (tls_cb_count + 1);
    let tls_index_off = p; p += 4;
    let tls_dir_off = align(p, 8); p += 40;
    let total = p;

    let mut sec = vec![0u8; total];
    sec[..code.len()].copy_from_slice(code);
    sec[msg_off..msg_off + msg.len()].copy_from_slice(msg);
    sec[inames_off..inames_off + iblob.len()].copy_from_slice(&iblob);
    sec[dnames_off..dnames_off + dblob.len()].copy_from_slice(&dblob);
    sec[xdata_off..xdata_off + xdata.len()].copy_from_slice(xdata);
    sec[rsrc_off..rsrc_off + rsrc.len()].copy_from_slice(rsrc);
    sec[tls_data_off..tls_data_off + tls_data.len()].copy_from_slice(tls_data);

    // import directory
    let mut tb = ithunks_off;
    for (k, (_, funcs)) in imports.iter().enumerate() {
        let ilt = sec_rva + tb as u32;
        let o = idir_off + k * 20;
        sec[o..o + 4].copy_from_slice(&ilt.to_le_bytes());
        sec[o + 12..o + 16].copy_from_slice(&(sec_rva + idll[k] as u32).to_le_bytes());
        sec[o + 16..o + 20].copy_from_slice(&ilt.to_le_bytes());
        for (j, _) in funcs.iter().enumerate() {
            let to = tb + j * 8;
            let v = (sec_rva + ifn[k][j] as u32) as u64;
            sec[to..to + 8].copy_from_slice(&v.to_le_bytes());
        }
        tb += 8 * (funcs.len() + 1);
    }
    // delay directory (attrs=1: RVAs)
    let mut tb = dthunks_off;
    for (k, (_, funcs)) in delay.iter().enumerate() {
        let ilt = sec_rva + tb as u32;
        let o = did_off + k * 32;
        sec[o..o + 4].copy_from_slice(&1u32.to_le_bytes());
        sec[o + 4..o + 8].copy_from_slice(&(sec_rva + ddll[k] as u32).to_le_bytes());
        sec[o + 8..o + 12].copy_from_slice(&(sec_rva + (dhmod_off + k * 8) as u32).to_le_bytes());
        sec[o + 12..o + 16].copy_from_slice(&ilt.to_le_bytes()); // IAT
        sec[o + 16..o + 20].copy_from_slice(&ilt.to_le_bytes()); // INT
        for (j, _) in funcs.iter().enumerate() {
            let to = tb + j * 8;
            let v = (sec_rva + dfn[k][j] as u32) as u64;
            sec[to..to + 8].copy_from_slice(&v.to_le_bytes());
        }
        tb += 8 * (funcs.len() + 1);
    }
    // pdata
    for (i, &(b, e, u)) in pdata.iter().enumerate() {
        let o = pdata_off + i * 12;
        sec[o..o + 4].copy_from_slice(&b.to_le_bytes());
        sec[o + 4..o + 8].copy_from_slice(&e.to_le_bytes());
        sec[o + 8..o + 12].copy_from_slice(&u.to_le_bytes());
    }
    // TLS directory (VAs)
    let va = |off: usize| base + sec_rva as u64 + off as u64;
    let td = tls_dir_off;
    sec[td..td + 8].copy_from_slice(&va(tls_data_off).to_le_bytes());
    sec[td + 8..td + 16].copy_from_slice(&va(tls_data_off + tls_data.len()).to_le_bytes());
    sec[td + 16..td + 24].copy_from_slice(&va(tls_index_off).to_le_bytes());
    sec[td + 24..td + 32].copy_from_slice(&va(tls_cb_off).to_le_bytes());

    // DOS + COFF + optional header
    let mut dos = vec![0u8; 0x80];
    dos[0..2].copy_from_slice(b"MZ");
    dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    let mut coff = vec![0u8; 20];
    coff[0..2].copy_from_slice(&0x8664u16.to_le_bytes());
    coff[2..4].copy_from_slice(&1u16.to_le_bytes());
    coff[16..18].copy_from_slice(&240u16.to_le_bytes());
    coff[18..20].copy_from_slice(&0x22u16.to_le_bytes());
    let mut opt = vec![0u8; 240];
    opt[0..2].copy_from_slice(&0x20bu16.to_le_bytes());
    opt[16..20].copy_from_slice(&sec_rva.to_le_bytes());
    opt[24..32].copy_from_slice(&base.to_le_bytes());
    opt[56..60].copy_from_slice(&(sec_rva + total as u32).to_le_bytes());
    opt[68..70].copy_from_slice(&3u16.to_le_bytes());
    let dd = 112;
    let put_dir = |opt: &mut Vec<u8>, idx: usize, rva: u32, size: u32| {
        let o = dd + idx * 8;
        opt[o..o + 4].copy_from_slice(&rva.to_le_bytes());
        opt[o + 4..o + 8].copy_from_slice(&size.to_le_bytes());
    };
    put_dir(&mut opt, 1, sec_rva + idir_off as u32, (20 * imports.len() + 20) as u32);
    put_dir(&mut opt, 2, sec_rva + rsrc_off as u32, rsrc.len() as u32);
    if !pdata.is_empty() { put_dir(&mut opt, 3, sec_rva + pdata_off as u32, (12 * pdata.len()) as u32); }
    put_dir(&mut opt, 9, sec_rva + tls_dir_off as u32, 40);
    if !delay.is_empty() { put_dir(&mut opt, 13, sec_rva + did_off as u32, (32 * delay.len() + 32) as u32); }

    let mut raw = dos;
    raw.extend_from_slice(b"PE\0\0");
    raw.extend_from_slice(&coff);
    raw.extend_from_slice(&opt);
    let mut sh = vec![0u8; 40];
    sh[0..5].copy_from_slice(b".text");
    sh[8..12].copy_from_slice(&(total as u32).to_le_bytes());
    sh[12..16].copy_from_slice(&sec_rva.to_le_bytes());
    sh[16..20].copy_from_slice(&(total as u32).to_le_bytes());
    sh[20..24].copy_from_slice(&0x400u32.to_le_bytes());
    sh[36..40].copy_from_slice(&0xE000_0020u32.to_le_bytes());
    raw.extend_from_slice(&sh);
    while raw.len() < 0x400 { raw.push(0); }
    raw.extend_from_slice(&sec);
    Pe64Full {
        raw, base, sec_rva, msg_off,
        iat_rva: sec_rva + ithunks_off as u32,
        delay_iat_rva: sec_rva + dthunks_off as u32,
        xdata_off, pdata_off, rsrc_off,
        tls_index_rva: sec_rva + tls_index_off as u32,
        tls_cb_rva: sec_rva + tls_cb_off as u32,
        tls_data_rva: sec_rva + tls_data_off as u32,
        total,
    }
}

pub fn build_dll32(code: &[u8], exports: &[(&str, u32)], entry_off: u32,
                   reloc_offsets: &[u32], base: u32) -> Vec<u8> {
    let sec_rva: u32 = 0x1000;
    let mut p = (code.len() + 3) & !3usize;
    let ed_off = p;                       // export directory
    let n = exports.len();
    let eat_off = ed_off + 40;
    let npt_off = eat_off + 4 * n;        // name pointer table
    let ot_off = npt_off + 4 * n;         // ordinal table
    let str_off = ot_off + 2 * n;
    let mut blob: Vec<u8> = Vec::new();
    let dll_name_off = str_off + blob.len();
    blob.extend_from_slice(b"testdll.dll"); blob.push(0);
    let mut name_offs = Vec::new();
    for (name, _) in exports {
        name_offs.push(str_off + blob.len());
        blob.extend_from_slice(name.as_bytes()); blob.push(0);
    }
    let ed_end = str_off + blob.len();
    let mut rp = (ed_end + 3) & !3usize;
    let reloc_off = rp;
    let mut reloc: Vec<u8> = Vec::new();
    if !reloc_offsets.is_empty() {
        let mut entries: Vec<u16> = Vec::new();
        for &o in reloc_offsets { entries.push(0x3000 | (o as u16 & 0xFFF)); }
        if entries.len() % 2 == 1 { entries.push(0); } // ABSOLUTE padding
        let block_size = 8 + 2 * entries.len();
        reloc.extend_from_slice(&sec_rva.to_le_bytes());       // page RVA
        reloc.extend_from_slice(&(block_size as u32).to_le_bytes());
        for e in entries { reloc.extend_from_slice(&e.to_le_bytes()); }
    }
    rp += reloc.len();
    let total = rp;
    let mut sec = vec![0u8; total];
    sec[..code.len()].copy_from_slice(code);
    sec[str_off..ed_end].copy_from_slice(&blob);
    if !reloc.is_empty() { sec[reloc_off..reloc_off + reloc.len()].copy_from_slice(&reloc); }
    // export directory (40 bytes)
    let o = ed_off;
    sec[o + 16..o + 20].copy_from_slice(&1u32.to_le_bytes());          // ordinal base
    sec[o + 20..o + 24].copy_from_slice(&(n as u32).to_le_bytes());    // #functions
    sec[o + 24..o + 28].copy_from_slice(&(n as u32).to_le_bytes());    // #names
    sec[o + 28..o + 32].copy_from_slice(&(sec_rva + eat_off as u32).to_le_bytes());
    sec[o + 32..o + 36].copy_from_slice(&(sec_rva + npt_off as u32).to_le_bytes());
    sec[o + 36..o + 40].copy_from_slice(&(sec_rva + ot_off as u32).to_le_bytes());
    for (i, (_, off)) in exports.iter().enumerate() {
        let frva = sec_rva + off;
        sec[eat_off + i * 4..eat_off + i * 4 + 4].copy_from_slice(&frva.to_le_bytes());
        let np = sec_rva + name_offs[i] as u32;
        sec[npt_off + i * 4..npt_off + i * 4 + 4].copy_from_slice(&np.to_le_bytes());
        sec[ot_off + i * 2..ot_off + i * 2 + 2].copy_from_slice(&(i as u16).to_le_bytes());
    }
    let mut dos = vec![0u8; 0x80];
    dos[0..2].copy_from_slice(b"MZ");
    dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    let mut coff = vec![0u8; 20];
    coff[0..2].copy_from_slice(&0x014cu16.to_le_bytes());
    coff[2..4].copy_from_slice(&1u16.to_le_bytes());
    coff[16..18].copy_from_slice(&224u16.to_le_bytes());
    coff[18..20].copy_from_slice(&0x2102u16.to_le_bytes());  // EXECUTABLE|32BIT|DLL
    let mut opt = vec![0u8; 224];
    opt[0..2].copy_from_slice(&0x10bu16.to_le_bytes());
    let entry_rva = if entry_off == u32::MAX { 0 } else { sec_rva + entry_off };
    opt[16..20].copy_from_slice(&entry_rva.to_le_bytes());
    opt[28..32].copy_from_slice(&base.to_le_bytes());
    opt[56..60].copy_from_slice(&(sec_rva + total as u32).to_le_bytes());
    opt[68..70].copy_from_slice(&3u16.to_le_bytes());
    opt[96..100].copy_from_slice(&(sec_rva + ed_off as u32).to_le_bytes());
    opt[100..104].copy_from_slice(&((ed_end - ed_off) as u32).to_le_bytes());
    if !reloc.is_empty() {
        opt[96 + 40..96 + 44].copy_from_slice(&(sec_rva + reloc_off as u32).to_le_bytes());
        opt[96 + 44..96 + 48].copy_from_slice(&(reloc.len() as u32).to_le_bytes());
    }
    let mut raw = dos;
    raw.extend_from_slice(b"PE\0\0");
    raw.extend_from_slice(&coff);
    raw.extend_from_slice(&opt);
    let mut sh = vec![0u8; 40];
    sh[0..5].copy_from_slice(b".text");
    sh[8..12].copy_from_slice(&(total as u32).to_le_bytes());
    sh[12..16].copy_from_slice(&sec_rva.to_le_bytes());
    sh[16..20].copy_from_slice(&(total as u32).to_le_bytes());
    sh[20..24].copy_from_slice(&0x400u32.to_le_bytes());
    sh[36..40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    raw.extend_from_slice(&sh);
    while raw.len() < 0x400 { raw.push(0); }
    raw.extend_from_slice(&sec);
    raw
}

/// x86 DLL fixture used by loader tests: `Add42(x)=x+42` @0 (stdcall),
/// DllMain @10 writing 0xA7 (attach) / 0xD7 (detach) to [0x6000].
pub fn dll32_fixture() -> Vec<u8> {
    let mut code: Vec<u8> = vec![
        0x8B, 0x44, 0x24, 0x04,             // mov eax,[esp+4]
        0x83, 0xC0, 0x2A,                   // add eax,42
        0xC2, 0x04, 0x00,                   // ret 4
    ];
    code.extend_from_slice(&[
        0x8B, 0x44, 0x24, 0x08,             // mov eax,[esp+8] (reason)
        0x83, 0xF8, 0x01,                   // cmp eax,DLL_PROCESS_ATTACH
        0x75, 0x0C,                         // jne detach
        0xC7, 0x05, 0x00, 0x60, 0x00, 0x00, 0xA7, 0x00, 0x00, 0x00, // [0x6000]=0xA7
        0xEB, 0x0A,                         // jmp end
        0xC7, 0x05, 0x00, 0x60, 0x00, 0x00, 0xD7, 0x00, 0x00, 0x00, // [0x6000]=0xD7
        0xB8, 0x01, 0x00, 0x00, 0x00,       // mov eax,1
        0xC2, 0x0C, 0x00,                   // ret 12
    ]);
    build_dll32(&code, &[("Add42", 0)], 10, &[], 0x1000_0000)
}

// ---- test 9: REP MOVSB copies a buffer, then WriteFile prints it ----
fn string_rep() -> (bool, String) {
    let msg = b"REP MOVSB works!\n";
    let src: u64 = 0x12000;
    let dst: u64 = 0x13000;
    let mut c = Vec::new();
    c.push(0xBE); c.extend_from_slice(&imm32(src as u32));   // mov esi,src
    c.push(0xBF); c.extend_from_slice(&imm32(dst as u32));   // mov edi,dst
    c.push(0xB9); c.extend_from_slice(&imm32(msg.len() as u32)); // mov ecx,len
    c.push(0xFC);                                           // cld
    c.extend_from_slice(&[0xF3, 0xA4]);                     // rep movsb
    c.extend_from_slice(&[0x48, 0xC7, 0xC1]); c.extend_from_slice(&imm32(-11i32 as u32)); // mov rcx,-11
    c.push(0xBA); c.extend_from_slice(&imm32(dst as u32));   // mov edx,dst
    c.push(0x49); c.push(0xB8); c.extend_from_slice(&imm64(msg.len() as u64)); // mov r8,len
    c.extend_from_slice(&[0x4D, 0x31, 0xC9]);               // xor r9,r9
    c.push(0x48); c.push(0xB8); c.extend_from_slice(&imm64(WF)); c.extend_from_slice(&[0xFF, 0xD0]);
    c.extend_from_slice(&[0x31, 0xC9]);                     // xor ecx,ecx
    exit_via_thunk(&mut c);
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c); cpu.mem.write(src, msg); cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.output == msg && cpu.exit_code == Some(0) =>
            (true, "REP MOVSB + WriteFile".into()),
        Ok(_) => (false, format!("output={:?} exit={:?}", cpu.output, cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 10: SSE2 floating point (3+2)*2 = 10 via cvttsd2si ----
fn sse_float() -> (bool, String) {
    let mut c = Vec::new();
    c.push(0x48); c.push(0xBA); c.extend_from_slice(&imm64(0x12000)); // mov rdx,0x12000
    c.extend_from_slice(&[0xF2, 0x0F, 0x10, 0x02]);        // movsd xmm0,[rdx]
    c.extend_from_slice(&[0xF2, 0x0F, 0x10, 0x4A, 0x08]);  // movsd xmm1,[rdx+8]
    c.extend_from_slice(&[0xF2, 0x0F, 0x58, 0xC1]);        // addsd xmm0,xmm1
    c.extend_from_slice(&[0xF2, 0x0F, 0x59, 0xC1]);        // mulsd xmm0,xmm1
    c.extend_from_slice(&[0xF2, 0x0F, 0x2C, 0xC8]);        // cvttsd2si ecx,xmm0
    exit_via_thunk(&mut c);
    let mut cpu = base_cpu();
    cpu.mem.write(CODE, &c);
    cpu.mem.w64(0x12000, 0x4008_0000_0000_0000); // 3.0
    cpu.mem.w64(0x12008, 0x4000_0000_0000_0000); // 2.0
    cpu.rip = CODE;
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(10) => (true, "SSE2 (3+2)*2 = 10".into()),
        Ok(_) => (false, format!("exit={:?}", cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 11: 32-bit PE end-to-end with stdcall ExitProcess(77) ----
fn pe32_stdcall() -> (bool, String) {
    let mut code = Vec::new();
    code.push(0x6A); code.push(77);                        // push 77
    let call_pos = code.len();
    code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]);     // call [abs IAT]
    code.push(0xF4);
    let imports: &[(&str, &[&str])] = &[("kernel32.dll", &["ExitProcess"])];
    let (raw0, _, _) = build_pe32(&code, b"", imports);
    let pe0 = match crate::pe::PeFile::parse(raw0) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let iat = pe0.image_base + pe0.imports[0].iat_rva as u64;
    code[call_pos + 2..call_pos + 6].copy_from_slice(&(iat as u32).to_le_bytes());
    let (raw, _, _) = build_pe32(&code, b"", imports);
    match crate::run_pe_bytes(raw, false, 1_000_000) {
        Ok(rep) if rep.exit_code == Some(77) && rep.unresolved_imports.is_empty() =>
            (true, "PE32 parse->load->IAT->stdcall ExitProcess(77)".into()),
        Ok(rep) => (false, format!("exit={:?} unresolved={:?}", rep.exit_code, rep.unresolved_imports)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- x86 helpers for the thread/window self-tests (direct thunk calls) ----
fn th32(id: u32) -> u32 { (win32::THUNK_BASE32 + id as u64 * win32::THUNK_STRIDE) as u32 }
fn push32(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
fn pushmem32(c: &mut Vec<u8>, a: u32) { c.push(0xFF); c.push(0x35); c.extend_from_slice(&a.to_le_bytes()); }
fn call32(c: &mut Vec<u8>, id: u32, base: u32) {
    let next = base + c.len() as u32 + 5;
    c.push(0xE8); c.extend_from_slice(&th32(id).wrapping_sub(next).to_le_bytes());
}
fn movmem32(c: &mut Vec<u8>, a: u32, v: u32) {
    c.extend_from_slice(&[0xC7, 0x05]); c.extend_from_slice(&a.to_le_bytes()); c.extend_from_slice(&v.to_le_bytes());
}
fn base_cpu32() -> Cpu {
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = 32;
    win32::register_builtins(&mut cpu);
    cpu.init_process(0x40_0000);
    cpu.r[RSP] = 0x9000;
    cpu.max_steps = 5_000_000;
    cpu
}

// ---- test 12: guest threads + auto-reset event (scheduler wake) ----
fn threads_events() -> (bool, String) {
    let mut c = Vec::new();
    push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 0);
    call32(&mut c, win32::TH_CREATEEVENTA, 0x1000);
    c.extend_from_slice(&[0xA3, 0x00, 0x70, 0x00, 0x00]);     // event -> [0x7000]
    push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 0);
    push32(&mut c, 0x2000); push32(&mut c, 0); push32(&mut c, 0);
    call32(&mut c, win32::TH_CREATETHREAD, 0x1000);
    c.extend_from_slice(&[0xA3, 0x04, 0x70, 0x00, 0x00]);     // handle -> [0x7004]
    push32(&mut c, 0); call32(&mut c, win32::TH_SWITCHTOTHREAD, 0x1000);
    pushmem32(&mut c, 0x7000); call32(&mut c, win32::TH_SETEVENT, 0x1000);
    push32(&mut c, 0xFFFF_FFFF); pushmem32(&mut c, 0x7004);
    call32(&mut c, win32::TH_WAITFORSINGLEOBJECT, 0x1000);
    pushmem32(&mut c, 0x5000); call32(&mut c, win32::TH_EXITPROCESS, 0x1000);
    let mut cpu = base_cpu32();
    cpu.mem.write(0x1000, &c); cpu.rip = 0x1000;
    let mut t = Vec::new();
    push32(&mut t, 0xFFFF_FFFF); pushmem32(&mut t, 0x7000);
    call32(&mut t, win32::TH_WAITFORSINGLEOBJECT, 0x2000);
    movmem32(&mut t, 0x5000, 0x42);
    t.extend_from_slice(&[0x31, 0xC0, 0xC3]);
    cpu.mem.write(0x2000, &t);
    match cpu.run() {
        Ok(_) if cpu.exit_code == Some(0x42) =>
            (true, "CreateThread + auto-event wake + WaitForSingleObject = 0x42".into()),
        Ok(_) => (false, format!("exit={:?} marker={}", cpu.exit_code, cpu.mem.r32(0x5000))),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 13: Win32 window + message loop with a guest WndProc ----
fn window_loop() -> (bool, String) {
    let mut c = Vec::new();
    push32(&mut c, 0x4000); call32(&mut c, win32::TH_REGISTERCLASSEXA, 0x1000);
    push32(&mut c, 0); push32(&mut c, 0x40_0000); push32(&mut c, 0); push32(&mut c, 0);
    push32(&mut c, 240); push32(&mut c, 320); push32(&mut c, 0); push32(&mut c, 0);
    push32(&mut c, 0x00CF_0000); push32(&mut c, 0x4110); push32(&mut c, 0x4100); push32(&mut c, 0);
    call32(&mut c, win32::TH_CREATEWINDOWEXA, 0x1000);
    c.extend_from_slice(&[0xA3, 0x00, 0x70, 0x00, 0x00]);
    push32(&mut c, 1); pushmem32(&mut c, 0x7000);
    call32(&mut c, win32::TH_SHOWWINDOW, 0x1000);
    push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 2); pushmem32(&mut c, 0x7000);
    call32(&mut c, win32::TH_POSTMESSAGEA, 0x1000);           // WM_DESTROY -> quit
    let loop_pos = 0x1000 + c.len() as u32;
    push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 0); push32(&mut c, 0x7100);
    call32(&mut c, win32::TH_GETMESSAGEA, 0x1000);
    c.extend_from_slice(&[0x85, 0xC0]);
    let jz = c.len(); c.extend_from_slice(&[0x74, 0x00]);
    push32(&mut c, 0x7100); call32(&mut c, win32::TH_DISPATCHMESSAGEA, 0x1000);
    let jmp = c.len(); c.push(0xEB); c.push((loop_pos as i32 - (jmp as i32 + 2)) as i8 as u8);
    let done = c.len(); c[jz + 1] = (done as i32 - (jz as i32 + 2)) as i8 as u8;
    pushmem32(&mut c, 0x6004); call32(&mut c, win32::TH_EXITPROCESS, 0x1000);
    let mut cpu = base_cpu32();
    cpu.mem.write(0x1000, &c); cpu.rip = 0x1000;
    for k in 0..12u64 { cpu.mem.w32(0x4000 + k * 4, 0); }
    cpu.mem.w32(0x4000, 48); cpu.mem.w32(0x4008, 0x2000);
    cpu.mem.w32(0x4014, 0x40_0000); cpu.mem.w32(0x4028, 0x4100);
    cpu.mem.write(0x4100, b"SIM\0"); cpu.mem.write(0x4110, b"Simorgh\0");
    // WndProc: WM_CREATE->[0x6000]=1; WM_PAINT->inc[0x6004]; WM_DESTROY->PostQuitMessage
    let mut p = Vec::new();
    p.extend_from_slice(&[0x8B, 0x44, 0x24, 0x08]);           // mov eax,[esp+8] (msg)
    p.extend_from_slice(&[0x83, 0xF8, 0x01]);
    let j1 = p.len(); p.extend_from_slice(&[0x75, 0x00]);
    movmem32(&mut p, 0x6000, 1); p.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    let a1 = p.len(); p[j1 + 1] = (a1 as i32 - (j1 as i32 + 2)) as i8 as u8;
    p.extend_from_slice(&[0x83, 0xF8, 0x0F]);
    let j2 = p.len(); p.extend_from_slice(&[0x75, 0x00]);
    p.extend_from_slice(&[0xFF, 0x05, 0x04, 0x60, 0x00, 0x00]); p.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    let a2 = p.len(); p[j2 + 1] = (a2 as i32 - (j2 as i32 + 2)) as i8 as u8;
    p.extend_from_slice(&[0x83, 0xF8, 0x02]);
    let j3 = p.len(); p.extend_from_slice(&[0x75, 0x00]);
    push32(&mut p, 0); call32(&mut p, win32::TH_POSTQUITMESSAGE, 0x2000);
    p.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    let a3 = p.len(); p[j3 + 1] = (a3 as i32 - (j3 as i32 + 2)) as i8 as u8;
    p.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    cpu.mem.write(0x2000, &p);
    match cpu.run() {
        Ok(_) if cpu.mem.r32(0x6000) == 1 && cpu.mem.r32(0x6004) >= 1 =>
            (true, format!("RegisterClassEx->CreateWindow->pump: WM_CREATE ok, {} WM_PAINT, clean quit", cpu.mem.r32(0x6004))),
        Ok(_) => (false, format!("create={} paint={} exit={:?}", cpu.mem.r32(0x6000), cpu.mem.r32(0x6004), cpu.exit_code)),
        Err(e) => (false, e.to_string()),
    }
}

/// Run every built-in self-test and return per-test results.
// ---- test 14: dynamic DLL loading — LoadLibraryA + GetProcAddress + call ----
fn dll_dynamic_load() -> (bool, String) {
    // Write a real DLL to disk, then have guest code load it at runtime.
    let dll_path = std::env::temp_dir().join(format!("simorgh-selftest-{}.dll", std::process::id()));
    if let Err(e) = std::fs::write(&dll_path, dll32_fixture()) {
        return (false, format!("write dll: {e}"));
    }
    // Wine-style Z: path maps to the host absolute path.
    let guest_path = format!("Z:{}", dll_path.to_string_lossy());
    let mut msg: Vec<u8> = Vec::new();
    msg.extend_from_slice(guest_path.as_bytes()); msg.push(0);
    let proc_off = msg.len();
    msg.extend_from_slice(b"Add42"); msg.push(0);
    let mut c = Vec::new();
    let path_push = c.len() + 1; push32(&mut c, 0);          // path VA (patched)
    call32(&mut c, win32::TH_LOADLIBRARYA, 0x40_1000);
    c.extend_from_slice(&[0xA3, 0x00, 0x70, 0x00, 0x00]);    // hmod -> [0x7000]
    let proc_push = c.len() + 1; push32(&mut c, 0);          // "Add42" VA (patched)
    pushmem32(&mut c, 0x7000);
    call32(&mut c, win32::TH_GETPROCADDRESS, 0x40_1000);
    push32(&mut c, 5);
    c.extend_from_slice(&[0xFF, 0xD0]);                      // call eax
    c.push(0x50);                                            // push eax
    call32(&mut c, win32::TH_EXITPROCESS, 0x40_1000);
    let imports: &[(&str, &[&str])] = &[];
    let (raw0, _, msg_off) = build_pe32(&c, &msg, imports);
    let path_va = 0x40_0000 + 0x1000 + msg_off as u32;
    c[path_push..path_push + 4].copy_from_slice(&path_va.to_le_bytes());
    c[proc_push..proc_push + 4].copy_from_slice(&(path_va + proc_off as u32).to_le_bytes());
    let (raw, _, _) = build_pe32(&c, &msg, imports);
    let res = crate::run_pe_bytes(raw, false, 5_000_000);
    let _ = std::fs::remove_file(&dll_path);
    match res {
        Ok(rep) if rep.exit_code == Some(47) =>
            (true, "LoadLibraryA(disk) -> GetProcAddress(Add42) -> 5+42=47".into()),
        Ok(rep) => (false, format!("exit={:?} unresolved={:?}", rep.exit_code, rep.unresolved_imports)),
        Err(e) => (false, e.to_string()),
    }
}

// ---- test 16: WASAPI render path end-to-end (stage 11) ----
fn wasapi() -> (bool, String) {
    let raw = wasapi_fixture();
    let pe = match crate::pe::PeFile::parse(raw) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = 32;
    win32::register_builtins(&mut cpu);
    let entry = pe.load_into(&mut cpu.mem);
    cpu.image_base = pe.image_base;
    cpu.exe_path = "wasapidemo.exe".into();
    cpu.register_exe_module("wasapidemo.exe", pe.image_base, pe.size_of_image as u64, &pe);
    let unres = win32::resolve_imports(&mut cpu, &pe);
    cpu.mem.map(crate::STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.r[RSP] = crate::STACK_TOP;
    cpu.rip = entry;
    cpu.max_steps = 5_000_000;
    cpu.init_process(pe.image_base);
    if let Err(e) = cpu.run() {
        return (false, format!("{} rip={:#x} steps={} out={:?}", e, cpu.rip, cpu.steps,
            String::from_utf8_lossy(&cpu.output)));
    }
    let out = String::from_utf8_lossy(&cpu.output).to_string();
    let written: u64 = cpu.audio.wasapi.values().map(|s| s.written).sum();
    let segs: usize = cpu.audio.voices.values().map(|v| v.segs.len()).sum();
    let ok = cpu.exit_code == Some(0) && unres.is_empty()
        && out.contains("WASAPI OK") && written >= 441 && segs >= 1;
    if ok {
        (true, format!("WASAPI MMDeviceEnumerator->IAudioClient->IAudioRenderClient, {} frames released", written))
    } else {
        (false, format!("exit={:?} out={:?} written={} segs={} unres={:?}", cpu.exit_code, out, written, segs, unres))
    }
}

// ---------------------------------------------------------------------------
// Stage-13 acceptance fixture: a PE32+ guest that throws a C++ object of type
// `Derived` (whose `Base` subobject lives at offset 8) via _CxxThrowException,
// and catches it by `Base&` through a real __CxxFrameHandler3 FuncInfo table.
// Proves: ThrowInfo/CatchableTypeArray parsing, base-class matching with PMD
// displacement, by-reference catch-object placement on the stack, the FuncInfo
// RVA indirection in UNWIND_INFO, and the internal C++ dispatch frame walk.
// ---------------------------------------------------------------------------
pub fn cxxeh_fixture() -> (Vec<u8>, u64) {
    let imports: &[(&str, &[&str])] = &[
        ("kernel32.dll", &["WriteFile", "ExitProcess"]),
        ("msvcrt.dll", &["_CxxThrowException", "__CxxFrameHandler3"]),
    ];
    // IAT slots: kernel32 {0,1} + NULL(2), msvcrt {3,4} + NULL(5).
    let i_write = 0usize; let i_exit = 1; let i_throw = 3;
    // Data zone (inside the RWX section, after the code).
    let obj_off = 0x800usize; let caught_off = 0x820; let written_off = 0x830;
    let msg_off = 0x840; let ti_off = 0x880; let cta_off = 0x8A0;
    let ctd_off = 0x8C0; let ctb_off = 0x900; let tdd_off = 0x940; let tdb_off = 0x980;
    let fi_off = 0x9C0; let tbm_off = 0xA00; let ha_off = 0xA40;
    let msg = b"CXX EH OK\n";

    // Pass 1: learn the layout.
    let f0 = build_pe64_full(&vec![0u8; 0xB00], b"", imports, &[], &vec![0u8; 16],
                             &[(0, 0, 0)], &[], &[], 0);
    let base = f0.base; let sr = f0.sec_rva as u64;
    let va = |off: usize| base + sr + off as u64;
    let rva = |off: usize| (sr as u32) + off as u32;
    let iat = base + f0.iat_rva as u64;

    let mut code = vec![0u8; 0xB00];
    let mut pos = 0usize;
    let rip_disp = |target: u64, end: usize| -> [u8; 4] {
        (((target as i64) - (va(end) as i64)) as i32 as u32).to_le_bytes()
    };
    macro_rules! emit { ($b:expr) => {{ code[pos..pos + $b.len()].copy_from_slice(&$b); pos += $b.len(); }}; }
    // main @0: sub rsp,0x40 ; throw Derived ; (unreached) ExitProcess(91)
    emit!([0x48, 0x83, 0xEC, 0x40]);                 // sub rsp,0x40
    let p = pos; emit!([0x48, 0x8D, 0x0D, 0, 0, 0, 0]); // lea rcx,[obj]
    let d = rip_disp(va(obj_off), pos); code[p+3..p+7].copy_from_slice(&d);
    let p = pos; emit!([0x48, 0x8D, 0x15, 0, 0, 0, 0]); // lea rdx,[throwinfo]
    let d = rip_disp(va(ti_off), pos); code[p+3..p+7].copy_from_slice(&d);
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);     // call [_CxxThrowException]
    let d = rip_disp(iat + i_throw as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0xB9, 91, 0, 0, 0]);                      // mov ecx,91
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);     // call [ExitProcess]
    let d = rip_disp(iat + i_exit as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    let main_end = pos;
    // catch(Base& e) body @0x200: RSP = establisher; e at [rsp+0x28].
    pos = 0x200;
    emit!([0x48, 0x8B, 0x44, 0x24, 0x28]);           // mov rax,[rsp+0x28] (e)
    emit!([0x8B, 0x00]);                             // mov eax,[rax] (*e = Base.value)
    let p = pos; emit!([0x89, 0x05, 0, 0, 0, 0]);     // mov [caught],eax
    let d = rip_disp(va(caught_off), pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x3D, 0xEE, 0xFF, 0xC0, 0x00]);           // cmp eax,0xC0FFEE
    let jne = pos; emit!([0x75, 0x00]);              // jne fail
    emit!([0x48, 0xC7, 0xC1, 0xF5, 0xFF, 0xFF, 0xFF]); // mov rcx,-11
    let p = pos; emit!([0x48, 0x8D, 0x15, 0, 0, 0, 0]); // lea rdx,[msg]
    let d = rip_disp(va(msg_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0x41, 0xB8, msg.len() as u8, 0, 0, 0]);   // mov r8d,len
    let p = pos; emit!([0x4C, 0x8D, 0x0D, 0, 0, 0, 0]); // lea r9,[written]
    let d = rip_disp(va(written_off), pos); code[p+3..p+7].copy_from_slice(&d);
    emit!([0x48, 0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]); // mov qword [rsp+0x20],0
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);     // call [WriteFile]
    let d = rip_disp(iat + i_write as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    emit!([0x31, 0xC9]);                             // xor ecx,ecx
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);     // call [ExitProcess(0)]
    let d = rip_disp(iat + i_exit as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    let fail = pos;
    code[jne + 1] = (fail - (jne + 2)) as u8;
    emit!([0xB9, 92, 0, 0, 0]);                      // mov ecx,92
    let p = pos; emit!([0xFF, 0x15, 0, 0, 0, 0]);     // call [ExitProcess(92)]
    let d = rip_disp(iat + i_exit as u64 * 8, pos); code[p+2..p+6].copy_from_slice(&d);
    // handler stub @0x300 (referenced by UNWIND_INFO; never actually called).
    pos = 0x300;
    emit!([0x31, 0xC0, 0xC3]);                       // xor eax,eax ; ret

    // --- data tables (all pointers are image-relative RVAs) ---
    let w32 = |c: &mut Vec<u8>, o: usize, v: u32| c[o..o+4].copy_from_slice(&v.to_le_bytes());
    let w64 = |c: &mut Vec<u8>, o: usize, v: u64| c[o..o+8].copy_from_slice(&v.to_le_bytes());
    w64(&mut code, obj_off, 0xAAAA_AAAA);            // Derived.field @0
    w64(&mut code, obj_off + 8, 0x00C0_FFEE);        // Base.value @8
    code[msg_off..msg_off + msg.len()].copy_from_slice(msg);
    // ThrowInfo
    w32(&mut code, ti_off, 0);                       // attributes (non-const)
    w32(&mut code, ti_off + 12, rva(cta_off));
    // CatchableTypeArray: [Derived, Base]
    w32(&mut code, cta_off, 2);
    w32(&mut code, cta_off + 4, rva(ctd_off));
    w32(&mut code, cta_off + 8, rva(ctb_off));
    // CatchableType Derived (mdisp 0, size 16)
    w32(&mut code, ctd_off, 1);                      // CT_IS_SIMPLE_TYPE
    w32(&mut code, ctd_off + 4, rva(tdd_off));
    w32(&mut code, ctd_off + 8, 0);                  // mdisp
    w32(&mut code, ctd_off + 20, 16);                // size
    // CatchableType Base (mdisp 8, size 8)
    w32(&mut code, ctb_off, 1);
    w32(&mut code, ctb_off + 4, rva(tdb_off));
    w32(&mut code, ctb_off + 8, 8);                  // mdisp -> Base subobject
    w32(&mut code, ctb_off + 20, 8);
    // TypeDescriptors (x64: 16-byte header then decorated name)
    let nd = b".?AVDerived@@\0"; let nb = b".?AVBase@@\0";
    code[tdd_off + 16..tdd_off + 16 + nd.len()].copy_from_slice(nd);
    code[tdb_off + 16..tdb_off + 16 + nb.len()].copy_from_slice(nb);
    // FuncInfo3
    w32(&mut code, fi_off, crate::cxxeh::EH_MAGIC);
    w32(&mut code, fi_off + 12, 1);                  // nTryBlocks
    w32(&mut code, fi_off + 16, rva(tbm_off));
    // TryBlockMapEntry
    w32(&mut code, tbm_off + 12, 1);                 // nCatches
    w32(&mut code, tbm_off + 16, rva(ha_off));
    // HandlerType: catch(Base& e)
    w32(&mut code, ha_off, crate::cxxeh::HT_IS_REFERENCE);
    w32(&mut code, ha_off + 4, rva(tdb_off));        // pType = Base
    w32(&mut code, ha_off + 8, 0x28);                // dispCatchObj
    w32(&mut code, ha_off + 12, rva(0x200));         // catch body RVA

    // --- UNWIND_INFO for main: ALLOC_SMALL 0x40, EHANDLER, FuncInfo RVA ---
    let mut xd = vec![0u8; 16];
    xd[0] = 1 | (1 << 3);                            // version 1, UNW_FLAG_EHANDLER
    xd[1] = 4;                                       // SizeOfProlog
    xd[2] = 1;                                       // CountOfCodes
    xd[4..6].copy_from_slice(&(4u16 | (2 << 8) | (7 << 12)).to_le_bytes()); // ALLOC_SMALL 0x40 @4
    xd[8..12].copy_from_slice(&rva(0x300).to_le_bytes());   // handler RVA (stub)
    xd[12..16].copy_from_slice(&rva(fi_off).to_le_bytes()); // HandlerData = FuncInfo RVA
    let pdata = [(sr as u32, sr as u32 + main_end as u32, sr as u32 + f0.xdata_off as u32)];

    let f = build_pe64_full(&code, b"", imports, &[], &xd, &pdata, &[], &[], 0);
    (f.raw, va(caught_off))
}

fn cxxeh() -> (bool, String) {
    let (raw, caught) = cxxeh_fixture();
    let pe = match crate::pe::PeFile::parse(raw) { Ok(p) => p, Err(e) => return (false, e.to_string()) };
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = 64;
    win32::register_builtins(&mut cpu);
    let entry = pe.load_into(&mut cpu.mem);
    cpu.image_base = pe.image_base;
    cpu.exe_path = "cxxehdemo.exe".into();
    cpu.register_exe_module("cxxehdemo.exe", pe.image_base, pe.size_of_image as u64, &pe);
    let unres = win32::resolve_imports(&mut cpu, &pe);
    cpu.mem.map(crate::STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.r[RSP] = crate::STACK_TOP;
    cpu.rip = entry;
    cpu.max_steps = 2_000_000;
    cpu.init_process(pe.image_base);
    cpu.init_tls_module(&pe, pe.image_base);
    if let Err(e) = cpu.run() {
        return (false, format!("{} rip={:#x} steps={} out={:?} halted={}", e, cpu.rip, cpu.steps,
            String::from_utf8_lossy(&cpu.output), cpu.halted));
    }
    let out = String::from_utf8_lossy(&cpu.output).to_string();
    let got = cpu.mem.r32(caught);
    let ok = cpu.exit_code == Some(0) && unres.is_empty()
        && out.contains("CXX EH OK") && got == 0x00C0_FFEE;
    if ok {
        (true, "x64 C++ EH: throw Derived -> catch(Base&) via FuncInfo, PMD subobject + by-ref placement".into())
    } else {
        (false, format!("exit={:?} out={:?} caught={:#x} unres={:?}", cpu.exit_code, out, got, unres))
    }
}

// Stage-14: the AArch64 JIT backend (run via its portable mini-emulator on any
// host) must match the x86 interpreter. The same emitted bytes were verified on
// Unicorn/QEMU ARM64 (tools/a64_verify.rs + tools/a64_unicorn_check.py).
fn a64_jit() -> (bool, String) {
    let code: &[u8] = &[0xB9,10,0,0,0, 0x31,0xC0, 0x01,0xC8, 0xFF,0xC9, 0x75,0xFA, 0xF4];
    let mk = || { let mut c = Cpu::new(GuestMemory::new()); c.mem.write(0x1000, code); c.rip = 0x1000; c.r[RSP] = 0x80000; c };
    let mut a = mk(); let mut b = mk();
    if let Err(e) = a.run() { return (false, format!("interp: {}", e)); }
    if let Err(e) = crate::jit_a64::run_a64(&mut b) { return (false, format!("a64: {}", e)); }
    let ok = a.r == b.r && (a.flags & 0xCD5) == (b.flags & 0xCD5) && b.r[0] == 55;
    if ok { (true, "AArch64 JIT backend (native on ARM64 hosts): sum 1..10 = 55, flags match x86 interpreter".into()) }
    else { (false, format!("a64 rax={} interp rax={} flags a={:#x} i={:#x}", b.r[0], a.r[0], b.flags & 0xCD5, a.flags & 0xCD5)) }
}

pub fn run_all() -> Vec<TestResult> {
    let tests: Vec<(&'static str, fn() -> (bool, String))> = vec![
        ("arith", arith),
        ("hello", hello),
        ("factorial", factorial),
        ("syscall_bridge", syscall_bridge),
        ("cpu_extended", cpu_extended),
        ("sbb_adc", sbb_adc),
        ("pe_end_to_end", pe_end_to_end),
        ("hello_iat", hello_iat),
        ("string_rep", string_rep),
        ("sse_float", sse_float),
        ("pe32_stdcall", pe32_stdcall),
        ("threads_events", threads_events),
        ("window_loop", window_loop),
        ("dll_dynamic_load", dll_dynamic_load),
        ("seh_rsrc", seh_rsrc),
        ("wasapi", wasapi),
        ("cxxeh", cxxeh),
        ("a64_jit", a64_jit),
    ];
    tests.into_iter().map(|(name, f)| {
        let (passed, detail) = f();
        TestResult { name, passed, detail }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seh_rsrc_acceptance() {
        let (ok, detail) = super::seh_rsrc();
        if !ok { eprintln!("SEH_RSRC_DETAIL: {}", detail); }
        assert!(ok, "seh_rsrc failed");
    }

    #[test]
    fn wasapi_acceptance() {
        let (ok, detail) = super::wasapi();
        if !ok { eprintln!("WASAPI_DETAIL: {}", detail); }
        assert!(ok, "wasapi selftest failed");
    }

    #[test]
    fn cxxeh_acceptance() {
        let (ok, detail) = super::cxxeh();
        if !ok { eprintln!("CXXEH_DETAIL: {}", detail); }
        assert!(ok, "cxxeh selftest failed");
    }

    #[test]
    fn a64_jit_acceptance() {
        let (ok, detail) = super::a64_jit();
        if !ok { eprintln!("A64_DETAIL: {}", detail); }
        assert!(ok, "a64_jit selftest failed");
    }
}
