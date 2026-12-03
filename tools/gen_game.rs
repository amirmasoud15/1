//! Simorgh game generator — emits a real Windows x64 PE that plays Pong.
//!
//! The guest renders a software framebuffer (320x240 RGBA), reads keyboard
//! input, runs ball/paddle physics, presents each frame through the
//! `simorgh!Simorgh*` thunks and paces itself to 120 FPS with Win32 timing.
//!
//! Build:  mrustc tools/gen_game.rs -o gen_game --extern simorgh=...
//! Run:    ./gen_game examples/game.exe
//!
//! It reuses the tested PE builder `simorgh::selftest::build_pe` and a tiny
//! two-pass x86-64 assembler (RIP-relative data/IAT fixups + internal labels).

use simorgh::selftest::build_pe;
use simorgh::pe::PeFile;

// ---- register ids ----
const RAX: u8 = 0; const RCX: u8 = 1; const RDX: u8 = 2; const RBX: u8 = 3;
const RSP: u8 = 4; const RBP: u8 = 5; const RSI: u8 = 6; const RDI: u8 = 7;
const R8: u8 = 8; const R9: u8 = 9; const R10: u8 = 10; const R11: u8 = 11;
const R12: u8 = 12; const R13: u8 = 13; const R14: u8 = 14; const R15: u8 = 15;

// ---- data variables (8-byte slots in the .text data area) ----
const FB: usize = 0;      // framebuffer pointer
const BX: usize = 1;      // ball x
const BY: usize = 2;      // ball y
const VX: usize = 3;      // ball vx
const VY: usize = 4;      // ball vy
const PX: usize = 5;      // paddle x
const SCORE: usize = 6;
const MISS: usize = 7;
const NEXT: usize = 8;    // next frame time (ns)
const FREQ: usize = 9;    // QPC frequency
const KEYS: usize = 10;
const FRAMES: usize = 11;
const TMP: usize = 12;
const NDATA: usize = 13;

// ---- IAT slots: (dll_index, func_index) ----
const I_VIRTUALALLOC: (usize, usize) = (0, 0);
const I_QPC: (usize, usize) = (0, 1);
const I_QPF: (usize, usize) = (0, 2);
const I_GETASYNCKEYSTATE: (usize, usize) = (0, 3);
const I_EXITPROCESS: (usize, usize) = (0, 4);
const I_WRITEFILE: (usize, usize) = (0, 5);
const I_SLEEP: (usize, usize) = (0, 6);
const I_INIT: (usize, usize) = (1, 0);
const I_PRESENT: (usize, usize) = (1, 1);
const I_GETKEYS: (usize, usize) = (1, 2);

const W: u32 = 320;
const H: u32 = 240;
const FB_SIZE: u32 = W * H * 4;
const FRAME_NS: u64 = 8_333_333; // 120 FPS
const MAX_FRAMES: u64 = 1_000_000; // ~2.3 h at 120 FPS, or until ESC

struct Asm {
    code: Vec<u8>,
    labels: Vec<(String, usize)>,
    patches: Vec<(usize, String)>,        // rel32 field offset -> label
    data_patches: Vec<(usize, usize)>,    // rel32 field offset -> var index
    iat_patches: Vec<(usize, usize, usize)>, // rel32 field offset -> (dll, func)
}

impl Asm {
    fn new() -> Asm {
        Asm { code: Vec::new(), labels: Vec::new(), patches: Vec::new(),
              data_patches: Vec::new(), iat_patches: Vec::new() }
    }
    fn b(&mut self, x: u8) { self.code.push(x); }
    fn bs(&mut self, x: &[u8]) { self.code.extend_from_slice(x); }
    fn d32(&mut self, v: i32) { self.bs(&v.to_le_bytes()); }
    fn q64(&mut self, v: u64) { self.bs(&v.to_le_bytes()); }
    fn rex(&mut self, w: bool, reg: u8, rm: u8) {
        let v = 0x40 | (if w { 8 } else { 0 }) | (((reg >> 3) & 1) << 2) | ((rm >> 3) & 1);
        if v != 0x40 { self.b(v); }
    }
    fn label(&mut self, name: &str) { self.labels.push((name.to_string(), self.code.len())); }
    fn pos(&self) -> usize { self.code.len() }

    // rip-relative modrm helper: returns after emitting rex+opcode+modrm,
    // leaving the disp32 field to be written by the caller (records a patch).
    fn rip_modrm(&mut self, opcode: u8, reg: u8, w: bool) {
        self.rex(w, reg, 0);
        self.b(opcode);
        self.b(((reg & 7) << 3) | 5);
    }
    // mov reg, [rip+data[var]]
    fn mov_r_data(&mut self, reg: u8, var: usize, w: bool) {
        self.rip_modrm(0x8B, reg, w);
        self.data_patches.push((self.code.len(), var)); self.d32(0);
    }
    // mov [rip+data[var]], reg
    fn mov_data_r(&mut self, var: usize, reg: u8, w: bool) {
        self.rip_modrm(0x89, reg, w);
        self.data_patches.push((self.code.len(), var)); self.d32(0);
    }
    // mov qword [rip+data[var]], imm32
    fn mov_data_imm(&mut self, var: usize, imm: i32) {
        self.rex(true, 0, 0); self.b(0xC7); self.b(0x05);
        self.data_patches.push((self.code.len(), var)); self.d32(0);
        self.d32(imm);
    }
    // lea reg, [rip+data[var]]
    fn lea_r_data(&mut self, reg: u8, var: usize) {
        self.rip_modrm(0x8D, reg, true);
        self.data_patches.push((self.code.len(), var)); self.d32(0);
    }
    // mov reg, [rip+iat]
    fn mov_r_iat(&mut self, reg: u8, slot: (usize, usize)) {
        self.rip_modrm(0x8B, reg, true);
        self.iat_patches.push((self.code.len(), slot.0, slot.1)); self.d32(0);
    }
    // call [rip+iat]
    fn call_iat(&mut self, slot: (usize, usize)) {
        self.b(0xFF); self.b(0x15);
        self.iat_patches.push((self.code.len(), slot.0, slot.1)); self.d32(0);
    }
    fn mov_r_imm64(&mut self, reg: u8, v: u64) {
        self.rex(true, 0, reg); self.b(0xB8 + (reg & 7)); self.q64(v);
    }
    fn mov_r_imm32(&mut self, reg: u8, v: u32) {
        self.rex(false, 0, reg); self.b(0xB8 + (reg & 7)); self.d32(v as i32);
    }
    fn mov_r_r(&mut self, dst: u8, src: u8, w: bool) {
        self.rex(w, src, dst); self.b(0x89); self.b(0xC0 | ((src & 7) << 3) | (dst & 7));
    }
    // ALU reg, reg  (which: 0=add 1=or 2=adc 3=sbb 4=and 5=sub 6=xor 7=cmp)
    fn alu_r_r(&mut self, which: u8, dst: u8, src: u8, w: bool) {
        self.rex(w, src, dst); self.b((which << 3) | 1); self.b(0xC0 | ((src & 7) << 3) | (dst & 7));
    }
    // ALU reg, imm32 (sign-extended imm8 form when small)
    fn alu_r_imm(&mut self, which: u8, reg: u8, imm: i32, w: bool) {
        self.rex(w, 0, reg);
        if imm >= -128 && imm <= 127 {
            self.b(0x83); self.b(0xC0 | (which << 3) | (reg & 7)); self.b(imm as u8);
        } else {
            self.b(0x81); self.b(0xC0 | (which << 3) | (reg & 7)); self.d32(imm);
        }
    }
    fn inc_r(&mut self, reg: u8, w: bool) { self.rex(w, 0, reg); self.b(0xFF); self.b(0xC0 | (reg & 7)); }
    fn dec_r(&mut self, reg: u8, w: bool) { self.rex(w, 0, reg); self.b(0xFF); self.b(0xC8 | (reg & 7)); }
    fn neg_r(&mut self, reg: u8, w: bool) { self.rex(w, 0, reg); self.b(0xF7); self.b(0xD8 | (reg & 7)); }
    fn test_r_imm(&mut self, reg: u8, imm: u32, w: bool) {
        self.rex(w, 0, reg); self.b(0xF7); self.b(0xC0 | (reg & 7)); self.d32(imm as i32);
    }
    fn imul_r_imm(&mut self, reg: u8, imm: i32, w: bool) {
        self.rex(w, reg, reg); self.b(0x69); self.b(0xC0 | ((reg & 7) << 3) | (reg & 7)); self.d32(imm);
    }
    fn shl_r_imm(&mut self, reg: u8, cnt: u8, w: bool) {
        self.rex(w, 0, reg); self.b(0xC1); self.b(0xE0 | (reg & 7)); self.b(cnt);
    }
    // mov [base], src  (32-bit store, no disp)
    fn store_base(&mut self, base: u8, src: u8, w: bool) {
        self.rex(w, src, base); self.b(0x89); self.b(((src & 7) << 3) | (base & 7));
    }
    fn jcc(&mut self, name: &str, cc: u8) {
        self.bs(&[0x0F, 0x80 + cc]); self.patches.push((self.code.len(), name.to_string())); self.d32(0);
    }
    fn jmp(&mut self, name: &str) {
        self.b(0xE9); self.patches.push((self.code.len(), name.to_string())); self.d32(0);
    }
    fn call_label(&mut self, name: &str) {
        self.b(0xE8); self.patches.push((self.code.len(), name.to_string())); self.d32(0);
    }
    fn ret(&mut self) { self.b(0xC3); }

    fn resolve_labels(&mut self) {
        for (off, name) in &self.patches {
            let target = self.labels.iter().find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("undefined label {name}")).1;
            let rel = target as i64 - (*off as i64 + 4);
            self.code[*off..*off + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
    }
}

// condition codes
const CC_O: u8 = 0; const CC_NO: u8 = 1; const CC_B: u8 = 2; const CC_AE: u8 = 3;
const CC_E: u8 = 4; const CC_NE: u8 = 5; const CC_BE: u8 = 6; const CC_A: u8 = 7;
const CC_S: u8 = 8; const CC_NS: u8 = 9; const CC_L: u8 = 12; const CC_GE: u8 = 13;
const CC_LE: u8 = 14; const CC_G: u8 = 15;

fn build_game() -> Asm {
    let mut a = Asm::new();

    // ===== init =====
    // VirtualAlloc(0, FB_SIZE, MEM_COMMIT, PAGE_READWRITE)
    a.alu_r_r(6, RCX, RCX, false);          // xor ecx,ecx
    a.mov_r_imm32(RDX, FB_SIZE);
    a.mov_r_imm32(R8, 0x1000);
    a.mov_r_imm32(R9, 0x04);
    a.call_iat(I_VIRTUALALLOC);
    a.mov_r_r(R12, RAX, true);              // r12 = fb
    a.mov_data_r(FB, RAX, true);
    // SimorghInit(W, H)
    a.mov_r_imm32(RCX, W); a.mov_r_imm32(RDX, H);
    a.call_iat(I_INIT);
    // QueryPerformanceFrequency(&freq)
    a.lea_r_data(RCX, FREQ); a.call_iat(I_QPF);
    // next = now + FRAME_NS
    a.lea_r_data(RCX, NEXT); a.call_iat(I_QPC);
    a.mov_r_data(RAX, NEXT, true);
    a.alu_r_imm(0, RAX, FRAME_NS as i32, true); // add rax, FRAME_NS (imm32)
    a.mov_data_r(NEXT, RAX, true);
    a.mov_r_imm32(R13, FB_SIZE);

    // ===== main loop =====
    a.label("loop");
    // frame cap
    a.mov_r_data(RAX, FRAMES, true);
    a.mov_r_imm64(RCX, MAX_FRAMES);
    a.alu_r_r(7, RAX, RCX, true);           // cmp rax, MAX_FRAMES
    a.jcc("exit", CC_GE);
    // keys = SimorghGetKeys()
    a.call_iat(I_GETKEYS);
    a.mov_data_r(KEYS, RAX, true);
    a.test_r_imm(RAX, 32, false);           // ESC?
    a.jcc("exit", CC_NE);
    // paddle left
    a.mov_r_data(RAX, KEYS, true);
    a.test_r_imm(RAX, 1, false);
    a.jcc("no_left", CC_E);
    a.mov_r_data(RAX, PX, true);
    a.alu_r_imm(7, RAX, 0, true);           // cmp rax,0
    a.jcc("no_left", CC_LE);
    a.alu_r_imm(5, RAX, 4, true);           // sub rax,4
    a.mov_data_r(PX, RAX, true);
    a.label("no_left");
    // paddle right
    a.mov_r_data(RAX, KEYS, true);
    a.test_r_imm(RAX, 2, false);
    a.jcc("no_right", CC_E);
    a.mov_r_data(RAX, PX, true);
    a.alu_r_imm(7, RAX, (W - 48) as i32, true);
    a.jcc("no_right", CC_GE);
    a.alu_r_imm(0, RAX, 4, true);
    a.mov_data_r(PX, RAX, true);
    a.label("no_right");

    // ball move
    a.mov_r_data(RAX, BX, true);
    a.mov_r_data(RCX, VX, true);
    a.alu_r_r(0, RAX, RCX, true);           // add rax,rcx
    a.mov_data_r(BX, RAX, true);
    a.mov_r_data(RAX, BY, true);
    a.mov_r_data(RCX, VY, true);
    a.alu_r_r(0, RAX, RCX, true);
    a.mov_data_r(BY, RAX, true);

    // bounce left
    a.mov_r_data(RAX, BX, true);
    a.alu_r_imm(7, RAX, 0, true);
    a.jcc("no_bl", CC_G);
    a.mov_data_imm(BX, 0);
    a.mov_r_data(RAX, VX, true); a.neg_r(RAX, true); a.mov_data_r(VX, RAX, true);
    a.label("no_bl");
    // bounce right
    a.mov_r_data(RAX, BX, true);
    a.alu_r_imm(7, RAX, (W - 6) as i32, true);
    a.jcc("no_br", CC_L);
    a.mov_data_imm(BX, (W - 6) as i32);
    a.mov_r_data(RAX, VX, true); a.neg_r(RAX, true); a.mov_data_r(VX, RAX, true);
    a.label("no_br");
    // bounce top
    a.mov_r_data(RAX, BY, true);
    a.alu_r_imm(7, RAX, 0, true);
    a.jcc("no_bt", CC_G);
    a.mov_data_imm(BY, 0);
    a.mov_r_data(RAX, VY, true); a.neg_r(RAX, true); a.mov_data_r(VY, RAX, true);
    a.label("no_bt");

    // paddle collision
    a.mov_r_data(RAX, BY, true);
    a.alu_r_imm(7, RAX, 222, true);
    a.jcc("no_pad", CC_L);
    a.alu_r_imm(7, RAX, 228, true);
    a.jcc("no_pad", CC_G);
    a.mov_r_data(RAX, VY, true);
    a.alu_r_imm(7, RAX, 0, true);
    a.jcc("no_pad", CC_LE);
    a.mov_r_data(RAX, BX, true);
    a.alu_r_imm(0, RAX, 6, true);
    a.mov_r_data(RCX, PX, true);
    a.alu_r_r(7, RAX, RCX, true);
    a.jcc("no_pad", CC_L);
    a.mov_r_data(RAX, BX, true);
    a.mov_r_data(RCX, PX, true);
    a.alu_r_imm(0, RCX, 48, true);
    a.alu_r_r(7, RAX, RCX, true);
    a.jcc("no_pad", CC_G);
    a.mov_r_data(RAX, VY, true); a.neg_r(RAX, true); a.mov_data_r(VY, RAX, true);
    a.mov_r_data(RAX, SCORE, true); a.inc_r(RAX, true); a.mov_data_r(SCORE, RAX, true);
    a.label("no_pad");

    // miss
    a.mov_r_data(RAX, BY, true);
    a.alu_r_imm(7, RAX, H as i32, true);
    a.jcc("no_miss", CC_L);
    a.mov_data_imm(BX, 160);
    a.mov_data_imm(BY, 120);
    a.mov_data_imm(VY, 2);
    a.mov_r_data(RAX, MISS, true); a.inc_r(RAX, true); a.mov_data_r(MISS, RAX, true);
    a.label("no_miss");

    // ===== render: clear =====
    a.mov_r_r(RDI, R12, true);
    a.mov_r_imm32(RCX, W * H);
    a.mov_r_imm32(RAX, 0xff14_0e0b);        // background RGBA
    a.label("clear");
    a.store_base(RDI, RAX, false);          // mov [rdi], eax
    a.alu_r_imm(0, RDI, 4, true);           // add rdi,4
    a.dec_r(RCX, true);
    a.jcc("clear", CC_NE);

    // draw ball: fill_rect(bx, by, 6, 6, white)
    a.mov_r_data(RCX, BX, false);
    a.mov_r_data(RDX, BY, false);
    a.mov_r_imm32(R8, 6); a.mov_r_imm32(R9, 6);
    a.mov_r_imm32(RAX, 0xffff_ffff);
    a.call_label("fill_rect");
    // draw paddle: fill_rect(px, 228, 48, 6, green)
    a.mov_r_data(RCX, PX, false);
    a.mov_r_imm32(RDX, 228);
    a.mov_r_imm32(R8, 48); a.mov_r_imm32(R9, 6);
    a.mov_r_imm32(RAX, 0xffa1_e3a6);
    a.call_label("fill_rect");

    // present
    a.mov_r_r(RCX, R12, true);
    a.call_iat(I_PRESENT);
    // frames++
    a.mov_r_data(RAX, FRAMES, true); a.inc_r(RAX, true); a.mov_data_r(FRAMES, RAX, true);

    // ===== frame pace to 120 FPS (Sleep + spin) =====
    a.label("pace");
    a.lea_r_data(RCX, TMP); a.call_iat(I_QPC);
    a.mov_r_data(RAX, TMP, true);
    a.mov_r_data(RCX, NEXT, true);
    a.alu_r_r(5, RCX, RAX, true);           // rcx = next - now (remaining ns)
    a.mov_r_imm64(RAX, 2_000_000);
    a.alu_r_r(7, RCX, RAX, true);           // cmp rcx, 2ms
    a.jcc("spin", CC_L);
    a.mov_r_imm32(RCX, 1); a.call_iat(I_SLEEP);
    a.jmp("pace");
    a.label("spin");
    a.alu_r_imm(7, RCX, 0, true);
    a.jcc("paced", CC_LE);
    a.lea_r_data(RCX, TMP); a.call_iat(I_QPC);
    a.mov_r_data(RAX, TMP, true);
    a.mov_r_data(RCX, NEXT, true);
    a.alu_r_r(7, RAX, RCX, true);           // cmp now, next
    a.jcc("spin", CC_L);
    a.label("paced");
    a.mov_r_data(RAX, NEXT, true);
    a.alu_r_imm(0, RAX, FRAME_NS as i32, true);
    a.mov_data_r(NEXT, RAX, true);
    a.jmp("loop");

    // ===== exit: print score, ExitProcess(0) =====
    a.label("exit");
    // WriteFile(GetStdHandle? use handle 1? ) -- use WriteFile with handle from GetStdHandle not imported;
    // instead write to stdout via handle -11 is not available. Use WriteFile(handle=1?) Simorgh WriteFile
    // ignores handle and writes to stdout. Pass handle=0.
    a.mov_r_imm32(RCX, 0);                  // handle (ignored by Simorgh)
    a.lea_r_data(RDX, SCORE);               // buf = &score (8 bytes raw) -- print as text below
    // Build a tiny decimal of score in TMP area is complex; just print "done\n" marker.
    a.lea_r_data(RDX, NDATA);               // marker string placed after data (see msg layout)
    a.mov_r_imm32(R8, 5);                   // len "done\n"
    a.alu_r_r(6, R9, R9, true);             // written = 0
    a.call_iat(I_WRITEFILE);
    a.alu_r_r(6, RCX, RCX, false);          // exit code 0
    a.call_iat(I_EXITPROCESS);
    a.b(0xF4);                              // hlt (safety)

    // ===== fill_rect subroutine =====
    // ecx=x edx=y r8d=w r9d=h eax=color ; r12=fb
    a.label("fill_rect");
    a.mov_r_r(R10, RDX, false);             // mov r10d, edx
    a.imul_r_imm(R10, W as i32, false);     // imul r10d, 320
    a.alu_r_r(0, R10, RCX, false);          // add r10d, ecx
    a.shl_r_imm(R10, 2, false);             // shl r10d, 2
    a.mov_r_r(RDI, R12, true);
    a.alu_r_r(0, RDI, R10, true);           // rdi = fb + offset
    a.label("row");
    a.mov_r_r(RSI, RDI, true);
    a.mov_r_r(R11, R8, false);              // r11d = w
    a.label("col");
    a.store_base(RSI, RAX, false);          // mov [rsi], eax
    a.alu_r_imm(0, RSI, 4, true);
    a.dec_r(R11, false);
    a.jcc("col", CC_NE);
    a.alu_r_imm(0, RDI, (W * 4) as i32, true);
    a.dec_r(R9, false);
    a.jcc("row", CC_NE);
    a.ret();

    a.resolve_labels();
    a
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "examples/game.exe".to_string());
    let imports: &[(&str, &[&str])] = &[
        ("kernel32.dll", &["VirtualAlloc", "QueryPerformanceCounter", "QueryPerformanceFrequency",
                           "GetAsyncKeyState", "ExitProcess", "WriteFile", "Sleep"]),
        ("simorgh.dll", &["SimorghInit", "SimorghPresent", "SimorghGetKeys"]),
    ];

    // initial state
    let mut data = vec![0u8; NDATA * 8 + 8];
    let put = |d: &mut Vec<u8>, var: usize, v: u64| {
        d[var * 8..var * 8 + 8].copy_from_slice(&v.to_le_bytes());
    };
    put(&mut data, BX, 160); put(&mut data, BY, 120);
    put(&mut data, VX, 3); put(&mut data, VY, 2);
    put(&mut data, PX, 136);
    data[NDATA * 8..NDATA * 8 + 5].copy_from_slice(b"done\n");

    let a = build_game();
    // pass 1: layout
    let (raw0, sec_rva, msg_off) = build_pe(&a.code, &data, imports);
    let pe0 = PeFile::parse(raw0).expect("parse pass1");
    let iat_rva: Vec<u32> = pe0.imports.iter().map(|i| i.iat_rva).collect();

    // pass 2: patch data + iat displacements (code length is stable).
    // `msg_off` is section-relative; `iat_rva` is a full RVA (includes sec_rva),
    // so subtract sec_rva to make it section-relative like the code offsets.
    let mut code = a.code.clone();
    for (off, var) in &a.data_patches {
        let disp = (msg_off + var * 8) as i64 - (*off as i64 + 4);
        code[*off..*off + 4].copy_from_slice(&(disp as i32).to_le_bytes());
    }
    for (off, dll, func) in &a.iat_patches {
        let target = (iat_rva[*dll] - sec_rva) as i64 + (*func as i64) * 8;
        let disp = target - (*off as i64 + 4);
        code[*off..*off + 4].copy_from_slice(&(disp as i32).to_le_bytes());
    }
    let (raw, _sec, _) = build_pe(&code, &data, imports);
    std::fs::write(&out, &raw).expect("write");
    println!("wrote {out}: {} bytes, code={}B data={}B imports={}",
        raw.len(), code.len(), data.len(), imports.len());
}
