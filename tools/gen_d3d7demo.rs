//! Generates `examples/d3d7demo.exe`: a PE32 guest that drives DirectDraw7 +
//! D3D7 entirely through its IAT and COM vtables, rendering a rotating
//! vertex-colored cube plus a textured quad with the software rasterizer and
//! presenting each frame to the live display via Flip. Run it with:
//!   simorgh game examples/d3d7demo.exe --port 8081
//!
//! All guest floats are emitted as IEEE bit patterns (no float const-eval).

use simorgh::selftest::build_pe32;

fn push(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
fn pushmem(c: &mut Vec<u8>, a: u32) { c.push(0xFF); c.push(0x35); c.extend_from_slice(&a.to_le_bytes()); }
fn call_iat(c: &mut Vec<u8>, sites: &mut Vec<usize>) {
    c.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); sites.push(c.len() - 4);
}
fn com_call(c: &mut Vec<u8>, obj: u32, method: u32) {
    pushmem(c, obj);
    c.push(0xA1); c.extend_from_slice(&obj.to_le_bytes());   // mov eax,[obj]
    c.extend_from_slice(&[0x8B, 0x00]);                      // mov eax,[eax]
    let off = method * 4;
    if off < 128 { c.extend_from_slice(&[0xFF, 0x50, off as u8]); }   // call [eax+disp8]
    else { c.extend_from_slice(&[0xFF, 0x90]); c.extend_from_slice(&off.to_le_bytes()); } // disp32
}
fn mov_eax_mem(c: &mut Vec<u8>, a: u32) { c.push(0xA1); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_mem_ecx(c: &mut Vec<u8>, a: u32) { c.push(0x89); c.push(0x0D); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_mem_edx(c: &mut Vec<u8>, a: u32) { c.push(0x89); c.push(0x15); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_ecx_esi(c: &mut Vec<u8>, d: u32) { c.push(0x8B); c.push(0x8E); c.extend_from_slice(&d.to_le_bytes()); }
fn mov_edx_esi(c: &mut Vec<u8>, d: u32) { c.push(0x8B); c.push(0x96); c.extend_from_slice(&d.to_le_bytes()); }
fn mov_eax_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB8); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_ecx_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB9); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_esi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBE); c.extend_from_slice(&v.to_le_bytes()); }

const ONE: u32 = 0x3F80_0000;
const NEG_ONE: u32 = 0xBF80_0000;

fn main() {
    let imports: &[(&str, &[&str])] = &[
        ("ddraw.dll", &["DirectDrawCreateEx"]),
        ("kernel32.dll", &["ExitProcess", "Sleep", "GetAsyncKeyState"]),
    ];
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut site_kind = Vec::new(); // 0=createex,1=exit,2=sleep,3=keys

    // ---- init ----
    push(&mut code, 0); push(&mut code, 0); let riid_push = code.len() - 4;
    push(&mut code, 0x7000); push(&mut code, 0);
    call_iat(&mut code, &mut sites); site_kind.push(0);
    push(&mut code, 0x4); push(&mut code, 0); com_call(&mut code, 0x7000, 20);
    push(&mut code, 0); push(&mut code, 0); push(&mut code, 32); push(&mut code, 240); push(&mut code, 320);
    com_call(&mut code, 0x7000, 21);
    push(&mut code, 0); push(&mut code, 0x7004); push(&mut code, 0); let desc_push = code.len() - 4;
    com_call(&mut code, 0x7000, 6);
    push(&mut code, 0x7008); push(&mut code, 0); let caps_push = code.len() - 4;
    com_call(&mut code, 0x7004, 12);
    push(&mut code, 0x700C); push(&mut code, 0); let d3driid_push = code.len() - 4;
    com_call(&mut code, 0x7000, 0);
    push(&mut code, 0x7010); pushmem(&mut code, 0x7008); push(&mut code, 0);
    com_call(&mut code, 0x700C, 4);
    push(&mut code, 1); push(&mut code, 22); com_call(&mut code, 0x7010, 20);   // CULL_NONE
    push(&mut code, 0); push(&mut code, 137); com_call(&mut code, 0x7010, 20);  // LIGHTING off
    push(&mut code, 1); push(&mut code, 7); com_call(&mut code, 0x7010, 20);    // ZENABLE on
    push(&mut code, 1); push(&mut code, 14); com_call(&mut code, 0x7010, 20);   // ZWRITE on
    push(&mut code, 0); let vp_push = code.len() - 4; com_call(&mut code, 0x7010, 13); // SetViewport
    push(&mut code, 0); let view_push = code.len() - 4; push(&mut code, 2); com_call(&mut code, 0x7010, 11);
    push(&mut code, 0); let proj_push = code.len() - 4; push(&mut code, 3); com_call(&mut code, 0x7010, 11);

    // ---- create + fill a 16x16 checkerboard texture ----
    push(&mut code, 0); push(&mut code, 0x7014); push(&mut code, 0); let texdesc_push = code.len() - 4;
    com_call(&mut code, 0x7000, 6);
    push(&mut code, 0); push(&mut code, 0); push(&mut code, 0x6300); push(&mut code, 0);
    com_call(&mut code, 0x7014, 25);                       // Lock texture
    mov_esi_imm(&mut code, 0); let texdata_mov = code.len() - 4;
    mov_eax_mem(&mut code, 0x6324);                        // eax = locked ptr
    code.extend_from_slice(&[0x89, 0xC7]);                 // mov edi,eax
    mov_ecx_imm(&mut code, 256);
    code.extend_from_slice(&[0xF3, 0xA5]);                 // rep movsd
    push(&mut code, 0); com_call(&mut code, 0x7014, 32);   // Unlock
    pushmem(&mut code, 0x7014); push(&mut code, 0); com_call(&mut code, 0x7010, 35); // SetTexture(0,[tex])
    push(&mut code, 4); push(&mut code, 1); push(&mut code, 0); com_call(&mut code, 0x7010, 37); // MODULATE
    push(&mut code, 2); push(&mut code, 2); push(&mut code, 0); com_call(&mut code, 0x7010, 37); // ARG1 TEXTURE
    push(&mut code, 0); push(&mut code, 3); push(&mut code, 0); com_call(&mut code, 0x7010, 37); // ARG2 DIFFUSE

    // ---- frame loop ----
    let loop_start = code.len();
    mov_eax_mem(&mut code, 0x9100);                        // eax = frame
    code.extend_from_slice(&[0x83, 0xE0, 0x3F]);           // and eax,63
    code.extend_from_slice(&[0xC1, 0xE0, 0x02]);           // shl eax,2
    code.extend_from_slice(&[0x89, 0xC6]);                 // mov esi,eax
    mov_ecx_esi(&mut code, 0); let cos_load = code.len() - 4;   // ecx = cos[idx]
    mov_edx_esi(&mut code, 0); let sin_load = code.len() - 4;   // edx = sin[idx]
    // world rotY at 0x9000 (zero the rest first via 16 dword stores of 0)
    mov_eax_imm(&mut code, 0);
    for i in 0..16u32 { mov_mem_eax(&mut code, 0x9000 + i * 4); }
    mov_mem_ecx(&mut code, 0x9000);                        // m00 = cos
    mov_mem_ecx(&mut code, 0x9028);                        // m22 = cos
    mov_mem_edx(&mut code, 0x9008);                        // m02 = sin
    code.extend_from_slice(&[0x81, 0xF2]); code.extend_from_slice(&0x8000_0000u32.to_le_bytes()); // xor edx,sign
    mov_mem_edx(&mut code, 0x9020);                        // m20 = -sin
    mov_eax_imm(&mut code, ONE);
    mov_mem_eax(&mut code, 0x9014);                        // m11 = 1
    mov_mem_eax(&mut code, 0x903C);                        // m33 = 1
    push(&mut code, 0x9000); push(&mut code, 1); com_call(&mut code, 0x7010, 11); // SetTransform WORLD
    push(&mut code, 0); push(&mut code, ONE); pushmem(&mut code, 0x9104); push(&mut code, 3);
    push(&mut code, 0); push(&mut code, 0); com_call(&mut code, 0x7010, 10);      // Clear
    push(&mut code, 0); push(&mut code, 36); push(&mut code, 0); let idx_push = code.len() - 4;
    push(&mut code, 8); push(&mut code, 0); let verts_push = code.len() - 4;
    push(&mut code, 0x42); push(&mut code, 4); com_call(&mut code, 0x7010, 26);   // cube
    push(&mut code, 0); push(&mut code, 6); push(&mut code, 0); let qverts_push = code.len() - 4;
    push(&mut code, 0x144); push(&mut code, 4); com_call(&mut code, 0x7010, 25);  // textured quad
    push(&mut code, 1); push(&mut code, 0); com_call(&mut code, 0x7004, 11);      // Flip
    push(&mut code, 16); call_iat(&mut code, &mut sites); site_kind.push(2);      // Sleep(16)
    mov_eax_mem(&mut code, 0x9100);
    code.extend_from_slice(&[0x83, 0xC0, 0x01]);           // add eax,1
    mov_mem_eax(&mut code, 0x9100);                        // frame++
    code.extend_from_slice(&[0x83, 0xE0, 0x3F]);           // and eax,63
    code.extend_from_slice(&[0xC1, 0xE0, 0x02]);           // shl eax,2
    mov_ecx_imm(&mut code, 0); let palette_mov = code.len() - 4;
    code.extend_from_slice(&[0x8B, 0x04, 0x08]);           // mov eax,[eax+ecx] palette
    mov_mem_eax(&mut code, 0x9104);                        // clear color
    push(&mut code, 0x1B); call_iat(&mut code, &mut sites); site_kind.push(3);    // GetAsyncKeyState(ESC)
    code.extend_from_slice(&[0x85, 0xC0]);                 // test eax,eax
    let jz = code.len() + 2;
    code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);     // jz loop_start
    push(&mut code, 0); call_iat(&mut code, &mut sites); site_kind.push(1);       // ExitProcess(0)

    // ---- data blob ----
    let mut msg = Vec::new();
    let iid_dd_off = msg.len();
    msg.extend_from_slice(&[0xC0,0x5E,0xE6,0x15,0x9C,0x3B,0xD2,0x11,0xB9,0x2F,0x00,0x60,0x97,0x97,0xEA,0x5B]);
    let iid_d3d_off = msg.len();
    msg.extend_from_slice(&[0x77,0x9E,0x04,0xF5,0x61,0x48,0xD2,0x11,0xA4,0x07,0x00,0xA0,0xC9,0x06,0x29,0xA8]);
    let desc_off = msg.len();
    let mut desc = vec![0u8; 124];
    desc[0..4].copy_from_slice(&124u32.to_le_bytes());
    desc[4..8].copy_from_slice(&0x21u32.to_le_bytes());
    desc[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
    desc[0x68..0x6C].copy_from_slice(&0x218u32.to_le_bytes());
    msg.extend_from_slice(&desc);
    let caps_off = msg.len();
    let mut caps = vec![0u8; 16]; caps[0..4].copy_from_slice(&4u32.to_le_bytes());
    msg.extend_from_slice(&caps);
    let vp_off = msg.len();
    let mut vp = vec![0u8; 24];
    vp[8..12].copy_from_slice(&320u32.to_le_bytes());
    vp[12..16].copy_from_slice(&240u32.to_le_bytes());
    vp[20..24].copy_from_slice(&ONE.to_le_bytes());
    msg.extend_from_slice(&vp);
    let view_off = msg.len();
    let mut view = [0u32; 16]; view[0] = ONE; view[5] = ONE; view[10] = ONE; view[15] = ONE;
    view[14] = 0x40C0_0000;
    for i in 0..16 { msg.extend_from_slice(&view[i].to_le_bytes()); }
    let proj_off = msg.len();
    let mut proj = [0u32; 16];
    proj[0] = 0x3F40_0000; proj[5] = ONE; proj[10] = 0x3F81_47AE; proj[11] = ONE; proj[14] = 0xBF81_47AE;
    for i in 0..16 { msg.extend_from_slice(&proj[i].to_le_bytes()); }
    let texdesc_off = msg.len();
    let mut td = vec![0u8; 124];
    td[0..4].copy_from_slice(&124u32.to_le_bytes());
    td[4..8].copy_from_slice(&0x1007u32.to_le_bytes());
    td[8..12].copy_from_slice(&16u32.to_le_bytes());
    td[0xC..0x10].copy_from_slice(&16u32.to_le_bytes());
    td[0x48..0x4C].copy_from_slice(&32u32.to_le_bytes());
    td[0x4C..0x50].copy_from_slice(&0x40u32.to_le_bytes());
    td[0x54..0x58].copy_from_slice(&32u32.to_le_bytes());
    td[0x58..0x5C].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    td[0x5C..0x60].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    td[0x60..0x64].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    td[0x68..0x6C].copy_from_slice(&0x1040u32.to_le_bytes());
    msg.extend_from_slice(&td);
    let verts_off = msg.len();
    let cube: [[u32; 4]; 8] = [
        [NEG_ONE, NEG_ONE, NEG_ONE, 0xFFFF_0000], [ONE, NEG_ONE, NEG_ONE, 0xFF00_FF00],
        [ONE, ONE, NEG_ONE, 0xFF00_00FF], [NEG_ONE, ONE, NEG_ONE, 0xFFFF_FF00],
        [NEG_ONE, NEG_ONE, ONE, 0xFFFF_00FF], [ONE, NEG_ONE, ONE, 0xFF00_FFFF],
        [ONE, ONE, ONE, 0xFFFF_FFFF], [NEG_ONE, ONE, ONE, 0xFFFF_8000],
    ];
    for i in 0..8 { for j in 0..4 { msg.extend_from_slice(&cube[i][j].to_le_bytes()); } }
    let idx_off = msg.len();
    let indices: [u16; 36] = [4,5,6, 4,6,7, 1,0,3, 1,3,2, 0,4,7, 0,7,3,
                              5,1,2, 5,2,6, 7,6,2, 7,2,3, 0,1,5, 0,5,4];
    for i in 0..36 { msg.extend_from_slice(&indices[i].to_le_bytes()); }
    let qverts_off = msg.len();
    let q: [[u32; 7]; 6] = [
        [0x41A0_0000, 0x4320_0000, 0, ONE, 0xFFFF_FFFF, 0, 0],
        [0x42C8_0000, 0x4320_0000, 0, ONE, 0xFFFF_FFFF, ONE, 0],
        [0x41A0_0000, 0x4370_0000, 0, ONE, 0xFFFF_FFFF, 0, ONE],
        [0x42C8_0000, 0x4320_0000, 0, ONE, 0xFFFF_FFFF, ONE, 0],
        [0x42C8_0000, 0x4370_0000, 0, ONE, 0xFFFF_FFFF, ONE, ONE],
        [0x41A0_0000, 0x4370_0000, 0, ONE, 0xFFFF_FFFF, 0, ONE],
    ];
    for i in 0..6 { for j in 0..7 { msg.extend_from_slice(&q[i][j].to_le_bytes()); } }
    let cos_off = msg.len();
    let two_pi = f32::from_bits(0x40C9_0FDB);
    let step = two_pi / 64.0;
    for i in 0..64 { let a = (i as f32) * step; msg.extend_from_slice(&a.cos().to_bits().to_le_bytes()); }
    let sin_off = msg.len();
    for i in 0..64 { let a = (i as f32) * step; msg.extend_from_slice(&a.sin().to_bits().to_le_bytes()); }
    let texdata_off = msg.len();
    for y in 0..16 { for x in 0..16 {
        let c: u32 = if (x + y) % 2 == 0 { 0x00FF_FFFF } else { 0x0020_2040 };
        msg.extend_from_slice(&c.to_le_bytes());
    }}
    let palette_off = msg.len();
    for i in 0..64u32 { let c = 0x0010_1020 | ((i * 2) << 16); msg.extend_from_slice(&c.to_le_bytes()); }

    // ---- patch ----
    let (raw0, _, msg_off) = build_pe32(&code, &msg, imports);
    let pe0 = simorgh::pe::PeFile::parse(raw0).unwrap();
    let iat_dd = pe0.image_base + pe0.imports[0].iat_rva as u64;
    let iat_k = pe0.image_base + pe0.imports[1].iat_rva as u64;
    for i in 0..sites.len() {
        let s = sites[i];
        let v = match site_kind[i] { 0 => iat_dd as u32, 1 => iat_k as u32,
            2 => (iat_k + 4) as u32, _ => (iat_k + 8) as u32 };
        code[s..s + 4].copy_from_slice(&v.to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    code[riid_push..riid_push + 4].copy_from_slice(&(base + iid_dd_off as u32).to_le_bytes());
    code[desc_push..desc_push + 4].copy_from_slice(&(base + desc_off as u32).to_le_bytes());
    code[caps_push..caps_push + 4].copy_from_slice(&(base + caps_off as u32).to_le_bytes());
    code[d3driid_push..d3driid_push + 4].copy_from_slice(&(base + iid_d3d_off as u32).to_le_bytes());
    code[vp_push..vp_push + 4].copy_from_slice(&(base + vp_off as u32).to_le_bytes());
    code[view_push..view_push + 4].copy_from_slice(&(base + view_off as u32).to_le_bytes());
    code[proj_push..proj_push + 4].copy_from_slice(&(base + proj_off as u32).to_le_bytes());
    code[texdesc_push..texdesc_push + 4].copy_from_slice(&(base + texdesc_off as u32).to_le_bytes());
    code[texdata_mov..texdata_mov + 4].copy_from_slice(&(base + texdata_off as u32).to_le_bytes());
    code[verts_push..verts_push + 4].copy_from_slice(&(base + verts_off as u32).to_le_bytes());
    code[idx_push..idx_push + 4].copy_from_slice(&(base + idx_off as u32).to_le_bytes());
    code[qverts_push..qverts_push + 4].copy_from_slice(&(base + qverts_off as u32).to_le_bytes());
    code[palette_mov..palette_mov + 4].copy_from_slice(&(base + palette_off as u32).to_le_bytes());
    code[cos_load..cos_load + 4].copy_from_slice(&(base + cos_off as u32).to_le_bytes());
    code[sin_load..sin_load + 4].copy_from_slice(&(base + sin_off as u32).to_le_bytes());
    let next = 0x40_1000 + jz as u32 + 4;
    let target = 0x40_1000 + loop_start as u32;
    code[jz..jz + 4].copy_from_slice(&target.wrapping_sub(next).to_le_bytes());

    let (raw, _, _) = build_pe32(&code, &msg, imports);
    std::fs::create_dir_all("examples").unwrap();
    std::fs::write("examples/d3d7demo.exe", &raw).unwrap();
    println!("wrote examples/d3d7demo.exe ({} bytes, code {} bytes)", raw.len(), code.len());
}
