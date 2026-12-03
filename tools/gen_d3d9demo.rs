//! Generates `examples/d3d9demo.exe`: a PE32 guest that drives D3D9 entirely
//! through its IAT and COM vtables — CreateDevice, a rotating vertex-colored
//! cube (DrawIndexedPrimitiveUP) plus a checkerboard-textured quad
//! (DrawPrimitiveUP), presented each frame via IDirect3DDevice9::Present.
//! Run: simorgh game examples/d3d9demo.exe --port 8082
//! All guest floats are IEEE bit patterns (no float const-eval).

use simorgh::selftest::build_pe32;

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
        ("d3d9.dll", &["Direct3DCreate9"]),
        ("kernel32.dll", &["ExitProcess", "Sleep", "GetAsyncKeyState"]),
    ];
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut site_kind = Vec::new(); // 0=create9,1=exit,2=sleep,3=keys

    // Direct3DCreate9(0x20) -> [0x7000]
    push(&mut code, 0x20); call_iat(&mut code, &mut sites); site_kind.push(0);
    mov_mem_eax(&mut code, 0x7000);
    // CreateDevice(0, HAL=1, 0, 0x20, params, out=0x7004)
    push(&mut code, 0x7004); push(&mut code, 0); let params_push = code.len() - 4;
    push(&mut code, 0x20); push(&mut code, 0); push(&mut code, 1); push(&mut code, 0);
    com_call(&mut code, 0x7000, 16);
    // render states
    push(&mut code, 1); push(&mut code, 22); com_call(&mut code, 0x7004, 57);  // CULL_NONE
    push(&mut code, 0); push(&mut code, 137); com_call(&mut code, 0x7004, 57); // LIGHTING off
    push(&mut code, 1); push(&mut code, 7); com_call(&mut code, 0x7004, 57);   // ZENABLE on
    push(&mut code, 1); push(&mut code, 14); com_call(&mut code, 0x7004, 57);  // ZWRITE on
    // SetViewport
    push(&mut code, 0); let vp_push = code.len() - 4; com_call(&mut code, 0x7004, 47);
    // SetTransform VIEW=2, PROJ=3
    push(&mut code, 0); let view_push = code.len() - 4; push(&mut code, 2); com_call(&mut code, 0x7004, 44);
    push(&mut code, 0); let proj_push = code.len() - 4; push(&mut code, 3); com_call(&mut code, 0x7004, 44);
    // CreateTexture(16,16,1,0,A8R8G8B8=21,pool=0,out=0x7014,shared=0)
    push(&mut code, 0); push(&mut code, 0x7014); push(&mut code, 0); push(&mut code, 21);
    push(&mut code, 0); push(&mut code, 1); push(&mut code, 16); push(&mut code, 16);
    com_call(&mut code, 0x7004, 23);
    // tex->LockRect(level=0, rect=0, out=0x6300, flags=0)
    push(&mut code, 0); push(&mut code, 0x6300); push(&mut code, 0); push(&mut code, 0);
    com_call(&mut code, 0x7014, 19);
    mov_esi_imm(&mut code, 0); let texdata_mov = code.len() - 4;
    mov_eax_mem(&mut code, 0x6304);                 // pBits
    code.extend_from_slice(&[0x89, 0xC7]);          // mov edi,eax
    mov_ecx_imm(&mut code, 256);
    code.extend_from_slice(&[0xF3, 0xA5]);          // rep movsd
    push(&mut code, 0); com_call(&mut code, 0x7014, 20); // UnlockRect
    pushmem(&mut code, 0x7014); push(&mut code, 0); com_call(&mut code, 0x7004, 65); // SetTexture(0,tex)
    push(&mut code, 4); push(&mut code, 1); push(&mut code, 0); com_call(&mut code, 0x7004, 67); // MODULATE
    push(&mut code, 2); push(&mut code, 2); push(&mut code, 0); com_call(&mut code, 0x7004, 67); // ARG1 TEXTURE
    push(&mut code, 0); push(&mut code, 3); push(&mut code, 0); com_call(&mut code, 0x7004, 67); // ARG2 DIFFUSE

    // ---- frame loop ----
    let loop_start = code.len();
    mov_eax_mem(&mut code, 0x9100);
    code.extend_from_slice(&[0x83, 0xE0, 0x3F]);    // and eax,63
    code.extend_from_slice(&[0xC1, 0xE0, 0x02]);    // shl eax,2
    code.extend_from_slice(&[0x89, 0xC6]);          // mov esi,eax
    mov_ecx_esi(&mut code, 0); let cos_load = code.len() - 4;
    mov_edx_esi(&mut code, 0); let sin_load = code.len() - 4;
    mov_eax_imm(&mut code, 0);
    for i in 0..16u32 { mov_mem_eax(&mut code, 0x9000 + i * 4); }
    mov_mem_ecx(&mut code, 0x9000);                 // m00=cos
    mov_mem_ecx(&mut code, 0x9028);                 // m22=cos
    mov_mem_edx(&mut code, 0x9008);                 // m02=sin
    code.extend_from_slice(&[0x81, 0xF2]); code.extend_from_slice(&0x8000_0000u32.to_le_bytes());
    mov_mem_edx(&mut code, 0x9020);                 // m20=-sin
    mov_eax_imm(&mut code, ONE);
    mov_mem_eax(&mut code, 0x9014);                 // m11=1
    mov_mem_eax(&mut code, 0x903C);                 // m33=1
    push(&mut code, 0x9000); push(&mut code, 256); com_call(&mut code, 0x7004, 44); // SetTransform WORLD
    push(&mut code, 0); push(&mut code, ONE); pushmem(&mut code, 0x9104); push(&mut code, 3);
    push(&mut code, 0); push(&mut code, 0); com_call(&mut code, 0x7004, 43);        // Clear TARGET|Z
    // cube: SetFVF(0x42); DrawIndexedPrimitiveUP(4,0,8,12,indices,101,verts,16)
    push(&mut code, 0x42); com_call(&mut code, 0x7004, 89);
    push(&mut code, 16); push(&mut code, 0); let verts_push = code.len() - 4;
    push(&mut code, 101); push(&mut code, 0); let idx_push = code.len() - 4;
    push(&mut code, 12); push(&mut code, 8); push(&mut code, 0); push(&mut code, 4);
    com_call(&mut code, 0x7004, 84);
    // quad: SetFVF(0x144); DrawPrimitiveUP(4,2,qverts,28)
    push(&mut code, 0x144); com_call(&mut code, 0x7004, 89);
    push(&mut code, 28); push(&mut code, 0); let qverts_push = code.len() - 4;
    push(&mut code, 2); push(&mut code, 4); com_call(&mut code, 0x7004, 83);
    // Present(0,0,0,0)
    push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0);
    com_call(&mut code, 0x7004, 17);
    push(&mut code, 16); call_iat(&mut code, &mut sites); site_kind.push(2); // Sleep
    mov_eax_mem(&mut code, 0x9100);
    code.extend_from_slice(&[0x83, 0xC0, 0x01]);
    mov_mem_eax(&mut code, 0x9100);
    code.extend_from_slice(&[0x83, 0xE0, 0x3F]);
    code.extend_from_slice(&[0xC1, 0xE0, 0x02]);
    mov_ecx_imm(&mut code, 0); let palette_mov = code.len() - 4;
    code.extend_from_slice(&[0x8B, 0x04, 0x08]);
    mov_mem_eax(&mut code, 0x9104);
    push(&mut code, 0x1B); call_iat(&mut code, &mut sites); site_kind.push(3); // GetAsyncKeyState(ESC)
    code.extend_from_slice(&[0x85, 0xC0]);
    let jz = code.len() + 2;
    code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    push(&mut code, 0); call_iat(&mut code, &mut sites); site_kind.push(1); // ExitProcess(0)

    // ---- data blob ----
    let mut msg = Vec::new();
    let params_off = msg.len();
    let mut pp = vec![0u8; 56];
    pp[0..4].copy_from_slice(&320u32.to_le_bytes());
    pp[4..8].copy_from_slice(&240u32.to_le_bytes());
    pp[8..12].copy_from_slice(&22u32.to_le_bytes());
    pp[12..16].copy_from_slice(&1u32.to_le_bytes());
    pp[24..28].copy_from_slice(&1u32.to_le_bytes());
    pp[32..36].copy_from_slice(&1u32.to_le_bytes());  // Windowed
    pp[36..40].copy_from_slice(&1u32.to_le_bytes());  // EnableAutoDepthStencil
    pp[40..44].copy_from_slice(&80u32.to_le_bytes()); // D16
    msg.extend_from_slice(&pp);
    let vp_off = msg.len();
    let mut vp = vec![0u8; 24];
    vp[8..12].copy_from_slice(&320u32.to_le_bytes());
    vp[12..16].copy_from_slice(&240u32.to_le_bytes());
    vp[20..24].copy_from_slice(&ONE.to_le_bytes());
    msg.extend_from_slice(&vp);
    let view_off = msg.len();
    let mut view = [0u32; 16]; view[0] = ONE; view[5] = ONE; view[10] = ONE; view[15] = ONE; view[14] = 0x40C0_0000;
    for i in 0..16 { msg.extend_from_slice(&view[i].to_le_bytes()); }
    let proj_off = msg.len();
    let mut proj = [0u32; 16]; proj[0] = 0x3F40_0000; proj[5] = ONE; proj[10] = 0x3F81_47AE; proj[11] = ONE; proj[14] = 0xBF81_47AE;
    for i in 0..16 { msg.extend_from_slice(&proj[i].to_le_bytes()); }
    let verts_off = msg.len();
    let cube: [[u32; 4]; 8] = [
        [NEG_ONE, NEG_ONE, NEG_ONE, 0xFFFF_0000], [ONE, NEG_ONE, NEG_ONE, 0xFF00_FF00],
        [ONE, ONE, NEG_ONE, 0xFF00_00FF], [NEG_ONE, ONE, NEG_ONE, 0xFFFF_FF00],
        [NEG_ONE, NEG_ONE, ONE, 0xFFFF_00FF], [ONE, NEG_ONE, ONE, 0xFF00_FFFF],
        [ONE, ONE, ONE, 0xFFFF_FFFF], [NEG_ONE, ONE, ONE, 0xFFFF_8000],
    ];
    for i in 0..8 { for j in 0..4 { msg.extend_from_slice(&cube[i][j].to_le_bytes()); } }
    let idx_off = msg.len();
    let indices: [u16; 36] = [4,5,6, 4,6,7, 1,0,3, 1,3,2, 0,4,7, 0,7,3, 5,1,2, 5,2,6, 7,6,2, 7,2,3, 0,1,5, 0,5,4];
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
    let two_pi = f32::from_bits(0x40C9_0FDB); let step = two_pi / 64.0;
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
    let iat_d3d9 = pe0.image_base + pe0.imports[0].iat_rva as u64;
    let iat_k = pe0.image_base + pe0.imports[1].iat_rva as u64;
    for i in 0..sites.len() {
        let s = sites[i];
        let v = match site_kind[i] { 0 => iat_d3d9 as u32, 1 => iat_k as u32, 2 => (iat_k + 4) as u32, _ => (iat_k + 8) as u32 };
        code[s..s + 4].copy_from_slice(&v.to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    code[params_push..params_push + 4].copy_from_slice(&(base + params_off as u32).to_le_bytes());
    code[vp_push..vp_push + 4].copy_from_slice(&(base + vp_off as u32).to_le_bytes());
    code[view_push..view_push + 4].copy_from_slice(&(base + view_off as u32).to_le_bytes());
    code[proj_push..proj_push + 4].copy_from_slice(&(base + proj_off as u32).to_le_bytes());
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
    std::fs::write("examples/d3d9demo.exe", &raw).unwrap();
    println!("wrote examples/d3d9demo.exe ({} bytes, code {} bytes)", raw.len(), code.len());
}
