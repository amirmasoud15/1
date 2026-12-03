//! Generates `examples/inputdemo.exe`: a PE32 guest demonstrating stage-7 input.
//! A green square is moved by WASD / arrow keys AND the gamepad left stick
//! (XInput); a red marker tracks the mouse (GetCursorPos); a yellow block lights
//! when gamepad A / space is pressed. All input flows through the real APIs.
//! Run: simorgh game examples/inputdemo.exe --port 8084

use simorgh::selftest::build_pe32;

fn push(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
fn call_iat(c: &mut Vec<u8>, sites: &mut Vec<usize>) { c.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); sites.push(c.len() - 4); }
fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_mem(c: &mut Vec<u8>, a: u32) { c.push(0xA1); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB8); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_ecx_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB9); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_edi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBF); c.extend_from_slice(&v.to_le_bytes()); }
fn store_imm(c: &mut Vec<u8>, a: u32, v: u32) { c.extend_from_slice(&[0xC7, 0x05]); c.extend_from_slice(&a.to_le_bytes()); c.extend_from_slice(&v.to_le_bytes()); }
fn store_mem(c: &mut Vec<u8>, dst: u32, src: u32) { mov_eax_mem(c, src); mov_mem_eax(c, dst); }
fn add_mem_imm(c: &mut Vec<u8>, a: u32, v: i8) { c.extend_from_slice(&[0x83, 0x05]); c.extend_from_slice(&a.to_le_bytes()); c.push(v as u8); }

const FB: u32 = 0x10_0000;
const PX: u32 = 0x9000; const PY: u32 = 0x9004; const MX: u32 = 0x9008; const MY: u32 = 0x900C;
const RX: u32 = 0x9100; const RY: u32 = 0x9104; const RW: u32 = 0x9108; const RH: u32 = 0x910C; const RC: u32 = 0x9110;

fn main() {
    let imports: &[(&str, &[&str])] = &[
        ("simorgh.dll", &["SimorghInit", "SimorghPresent"]),
        ("user32.dll", &["GetKeyboardState", "GetCursorPos", "GetAsyncKeyState"]),
        ("xinput1_3.dll", &["XInputGetState"]),
        ("kernel32.dll", &["ExitProcess", "Sleep"]),
    ];
    // kinds: 0 init,1 present,2 getkb,3 getcursor,4 getasync,5 xinput,6 exit,7 sleep
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut kind = Vec::new();
    let mut rect_calls: Vec<usize> = Vec::new();

    // SimorghInit(320,240)
    push(&mut code, 240); push(&mut code, 320); call_iat(&mut code, &mut sites); kind.push(0);
    // player start (160,120)
    store_imm(&mut code, PX, 160); store_imm(&mut code, PY, 120);

    let loop_start = code.len();
    // GetKeyboardState(0x6000)
    push(&mut code, 0x6000); call_iat(&mut code, &mut sites); kind.push(2);
    // keyboard movement: check bytes at 0x6000+vk, adjust PX/PY
    // W(0x57) up, S(0x53) down, A(0x41) left, D(0x44) right, arrows 0x26/0x28/0x25/0x27
    let moves: [(u32, u32, i8); 8] = [
        (0x57, PY, -3), (0x26, PY, -3), (0x53, PY, 3), (0x28, PY, 3),
        (0x41, PX, -3), (0x25, PX, -3), (0x44, PX, 3), (0x27, PX, 3),
    ];
    for &(vk, addr, delta) in moves.iter() {
        code.extend_from_slice(&[0xA0]); code.extend_from_slice(&(0x6000 + vk).to_le_bytes()); // mov al,[0x6000+vk]
        code.extend_from_slice(&[0xA8, 0x80]);                 // test al,0x80
        let jz = code.len() + 2; code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
        add_mem_imm(&mut code, addr, delta);
        let after = code.len();
        let n = 0x40_1000 + jz as u32 + 4;
        code[jz..jz + 4].copy_from_slice(&((0x40_1000 + after as u32).wrapping_sub(n)).to_le_bytes());
    }
    // XInputGetState(0, 0x6100); apply left stick
    push(&mut code, 0x6100); push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(5);
    code.extend_from_slice(&[0x0F, 0xBF, 0x05]); code.extend_from_slice(&0x6108u32.to_le_bytes()); // movsx eax,word[0x6108] LX
    code.extend_from_slice(&[0xC1, 0xF8, 13]);                 // sar eax,13
    code.extend_from_slice(&[0x01, 0x05]); code.extend_from_slice(&PX.to_le_bytes()); // add [PX],eax
    code.extend_from_slice(&[0x0F, 0xBF, 0x05]); code.extend_from_slice(&0x610Au32.to_le_bytes()); // movsx eax,word[0x610A] LY
    code.extend_from_slice(&[0xC1, 0xF8, 13]);                 // sar eax,13
    code.extend_from_slice(&[0x29, 0x05]); code.extend_from_slice(&PY.to_le_bytes()); // sub [PY],eax
    // GetCursorPos(0x9008)
    push(&mut code, MX); call_iat(&mut code, &mut sites); kind.push(3);
    // clamp PX 0..304, PY 0..224 (simple: if negative set 0; if too big set max)
    clamp(&mut code, PX, 304); clamp(&mut code, PY, 224);

    // background fill
    mov_edi_imm(&mut code, FB); mov_eax_imm(&mut code, 0xFF18_1820); mov_ecx_imm(&mut code, 320 * 240);
    code.extend_from_slice(&[0xF3, 0xAB]);
    // player rect (PX,PY,16,16,green)
    store_mem(&mut code, RX, PX); store_mem(&mut code, RY, PY);
    store_imm(&mut code, RW, 16); store_imm(&mut code, RH, 16); store_imm(&mut code, RC, 0xFF40_E040);
    call_rect(&mut code, &mut rect_calls);
    // mouse marker (MX-2,MY-2,5,5,red)
    mov_eax_mem(&mut code, MX); code.extend_from_slice(&[0x83, 0xE8, 2]); mov_mem_eax(&mut code, RX);
    mov_eax_mem(&mut code, MY); code.extend_from_slice(&[0x83, 0xE8, 2]); mov_mem_eax(&mut code, RY);
    store_imm(&mut code, RW, 5); store_imm(&mut code, RH, 5); store_imm(&mut code, RC, 0xFF40_40F0);
    call_rect(&mut code, &mut rect_calls);
    // pad-A / space indicator: if [0x6104]&0x1000 or space pressed -> yellow block (298,4,18,18)
    mov_eax_mem(&mut code, 0x6104);
    code.extend_from_slice(&[0x25, 0x00, 0x10, 0x00, 0x00]);   // and eax,0x1000
    let jz_ind = code.len() + 2; code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    store_imm(&mut code, RX, 298); store_imm(&mut code, RY, 4);
    store_imm(&mut code, RW, 18); store_imm(&mut code, RH, 18); store_imm(&mut code, RC, 0xFF40_E0F0);
    call_rect(&mut code, &mut rect_calls);
    let ind_end = code.len();
    let n = 0x40_1000 + jz_ind as u32 + 4;
    code[jz_ind..jz_ind + 4].copy_from_slice(&((0x40_1000 + ind_end as u32).wrapping_sub(n)).to_le_bytes());

    // SimorghPresent(FB); Sleep(16); ESC -> exit
    push(&mut code, FB); call_iat(&mut code, &mut sites); kind.push(1);
    push(&mut code, 16); call_iat(&mut code, &mut sites); kind.push(7);
    push(&mut code, 0x1B); call_iat(&mut code, &mut sites); kind.push(4);
    code.extend_from_slice(&[0x85, 0xC0]);
    let jz = code.len() + 2; code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(6);
    let n = 0x40_1000 + jz as u32 + 4;
    code[jz..jz + 4].copy_from_slice(&((0x40_1000 + loop_start as u32).wrapping_sub(n)).to_le_bytes());

    // ---- fill_rect subroutine: reads RX/RY/RW/RH/RC, fills FB ----
    let fill_rect = code.len();
    code.push(0xA1); code.extend_from_slice(&RC.to_le_bytes());   // mov eax,[RC] color
    code.push(0x8B); code.extend_from_slice(&[0x1D]); code.extend_from_slice(&RY.to_le_bytes()); // mov ebx,[RY]
    code.extend_from_slice(&[0x69, 0xDB, 0x80, 0x02, 0x00, 0x00]); // imul ebx,ebx,640? -> patch 1280
    let imul_at = code.len() - 6; code[imul_at + 2..imul_at + 6].copy_from_slice(&1280u32.to_le_bytes());
    code.push(0x8B); code.extend_from_slice(&[0x0D]); code.extend_from_slice(&RX.to_le_bytes()); // mov ecx,[RX]
    code.extend_from_slice(&[0xC1, 0xE1, 0x02]);                 // shl ecx,2
    code.extend_from_slice(&[0x01, 0xCB]);                       // add ebx,ecx
    code.extend_from_slice(&[0x81, 0xC3]); code.extend_from_slice(&FB.to_le_bytes()); // add ebx,FB
    code.extend_from_slice(&[0x89, 0xDF]);                       // mov edi,ebx
    code.push(0x8B); code.extend_from_slice(&[0x15]); code.extend_from_slice(&RW.to_le_bytes()); // mov edx,[RW]
    code.extend_from_slice(&[0xBB, 0x40, 0x01, 0x00, 0x00]);     // mov ebx,320
    code.extend_from_slice(&[0x29, 0xD3]);                       // sub ebx,edx
    code.extend_from_slice(&[0xC1, 0xE3, 0x02]);                 // shl ebx,2 (row adjust)
    code.push(0x8B); code.extend_from_slice(&[0x35]); code.extend_from_slice(&RH.to_le_bytes()); // mov esi,[RH]
    let row = code.len();
    code.extend_from_slice(&[0x89, 0xD1]);                       // mov ecx,edx (width)
    code.extend_from_slice(&[0xF3, 0xAB]);                       // rep stosd
    code.extend_from_slice(&[0x01, 0xDF]);                       // add edi,ebx
    code.extend_from_slice(&[0x83, 0xEE, 0x01]);                 // sub esi,1
    let jnz = code.len() + 2; code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);
    let n = 0x40_1000 + jnz as u32 + 4;
    code[jnz..jnz + 4].copy_from_slice(&((0x40_1000 + row as u32).wrapping_sub(n)).to_le_bytes());
    code.push(0xC3);                                             // ret

    // ---- patch ----
    let (raw0, _, _) = build_pe32(&code, &[], imports);
    let pe0 = simorgh::pe::PeFile::parse(raw0).unwrap();
    let iat: Vec<u64> = pe0.imports.iter().map(|i| pe0.image_base + i.iat_rva as u64).collect();
    // import order: simorgh[0](init,present), user32[1](getkb,getcursor,getasync), xinput[2], kernel32[3](exit,sleep)
    for i in 0..sites.len() {
        let s = sites[i];
        let v = match kind[i] { 0=>iat[0], 1=>iat[0]+4, 2=>iat[1], 3=>iat[1]+4, 4=>iat[1]+8, 5=>iat[2], 6=>iat[3], _=>iat[3]+4 };
        code[s..s + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    for &c in rect_calls.iter() {
        let n = 0x40_1000 + c as u32 + 4;
        code[c..c + 4].copy_from_slice(&((0x40_1000 + fill_rect as u32).wrapping_sub(n)).to_le_bytes());
    }
    let (raw, _, _) = build_pe32(&code, &[], imports);
    std::fs::create_dir_all("examples").unwrap();
    std::fs::write("examples/inputdemo.exe", &raw).unwrap();
    println!("wrote examples/inputdemo.exe ({} bytes, code {} bytes)", raw.len(), code.len());
}

fn call_rect(c: &mut Vec<u8>, calls: &mut Vec<usize>) {
    c.push(0xE8); calls.push(c.len()); c.extend_from_slice(&[0, 0, 0, 0]);
}

fn clamp(c: &mut Vec<u8>, addr: u32, max: u32) {
    // if [addr] < 0 -> 0 ; if [addr] > max -> max  (signed)
    c.push(0x8B); c.extend_from_slice(&[0x05]); c.extend_from_slice(&addr.to_le_bytes()); // mov eax,[addr]
    c.extend_from_slice(&[0x85, 0xC0]);                       // test eax,eax
    let jns = c.len() + 2; c.extend_from_slice(&[0x0F, 0x89, 0, 0, 0, 0]); // jns skip_neg
    c.extend_from_slice(&[0xC7, 0x05]); c.extend_from_slice(&addr.to_le_bytes()); c.extend_from_slice(&0u32.to_le_bytes());
    let skip_neg = c.len();
    let n = 0x40_1000 + jns as u32 + 4; c[jns..jns + 4].copy_from_slice(&((0x40_1000 + skip_neg as u32).wrapping_sub(n)).to_le_bytes());
    c.push(0xA1); c.extend_from_slice(&addr.to_le_bytes());   // mov eax,[addr]
    c.push(0x3D); c.extend_from_slice(&max.to_le_bytes());    // cmp eax,max
    let jle = c.len() + 2; c.extend_from_slice(&[0x0F, 0x8E, 0, 0, 0, 0]); // jle done
    c.extend_from_slice(&[0xC7, 0x05]); c.extend_from_slice(&addr.to_le_bytes()); c.extend_from_slice(&max.to_le_bytes());
    let done = c.len();
    let n = 0x40_1000 + jle as u32 + 4; c[jle..jle + 4].copy_from_slice(&((0x40_1000 + done as u32).wrapping_sub(n)).to_le_bytes());
}
