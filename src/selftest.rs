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
    ];
    tests.into_iter().map(|(name, f)| {
        let (passed, detail) = f();
        TestResult { name, passed, detail }
    }).collect()
}
