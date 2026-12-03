//! Generates `examples/d3d11demo.exe`: a PE32 guest that drives Direct3D 11
//! through its IAT and COM vtables — D3D11CreateDeviceAndSwapChain, a vertex
//! buffer, a constant buffer, real DXBC vertex/pixel shaders, an input layout,
//! ClearRenderTargetView + Draw + Present.
//!
//! Run: simorgh game examples/d3d11demo.exe --port 8086
//! All guest floats are IEEE bit patterns (no float const-eval under mrustc).

use simorgh::dxbc::{build_sig, wrap_dxbc};
use simorgh::selftest::build_pe32;

// ---- tiny x86 assembler helpers ----
fn push(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
fn pushmem(c: &mut Vec<u8>, a: u32) { c.push(0xFF); c.push(0x35); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB8); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_mem_imm(c: &mut Vec<u8>, a: u32, v: u32) {
    c.push(0xC7); c.push(0x05); c.extend_from_slice(&a.to_le_bytes()); c.extend_from_slice(&v.to_le_bytes());
}
fn call_iat(c: &mut Vec<u8>, sites: &mut Vec<usize>) {
    c.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); sites.push(c.len() - 4);
}
/// `this` is read from a guest slot; args are pushed right-to-left first.
fn com_call(c: &mut Vec<u8>, obj: u32, method: u32) {
    pushmem(c, obj);
    c.push(0xA1); c.extend_from_slice(&obj.to_le_bytes());
    c.extend_from_slice(&[0x8B, 0x00]);
    let off = method * 4;
    if off < 128 { c.extend_from_slice(&[0xFF, 0x50, off as u8]); }
    else { c.extend_from_slice(&[0xFF, 0x90]); c.extend_from_slice(&off.to_le_bytes()); }
}

const ONE: u32 = 0x3F80_0000;

// ---- DXBC token encoding ----
fn dst(file: u32, reg: u32, mask: u32) -> Vec<u32> {
    vec![3 | (0 << 2) | (mask << 4) | (file << 12), reg]
}
fn src(file: u32, reg: u32) -> Vec<u32> {
    vec![3 | (1 << 2) | (1 << 6) | (2 << 8) | (3 << 10) | (file << 12), reg]
}
fn cboper(row: u32) -> Vec<u32> {
    vec![3 | (1 << 2) | (1 << 6) | (2 << 8) | (3 << 10) | (8 << 12) | (1 << 20), 0, row]
}
fn ins(op: u32, words: &[u32]) -> Vec<u32> {
    let mut v = vec![op | (((words.len() + 1) as u32) << 24)];
    v.extend_from_slice(words);
    v
}

fn main() {
    let imports: &[(&str, &[&str])] = &[
        ("d3d11.dll", &["D3D11CreateDeviceAndSwapChain"]),
        ("kernel32.dll", &["ExitProcess", "Sleep"]),
    ];
    // guest scratch slots
    let dev = 0x7000u32; let ctx = 0x7004; let swap = 0x7008; let fl = 0x700C;
    let vb = 0x7010; let il = 0x7014; let vs = 0x7018; let ps = 0x701C;
    let rtv = 0x7020; let bb = 0x7024; let cb = 0x7028; let count = 0x702C;

    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut site_kind = Vec::new(); // 0 = create, 1 = exit, 2 = sleep
    let mut patches: Vec<(usize, usize)> = Vec::new(); // (code offset, data offset)

    // push a pointer to a data item, recording the patch site
    let mut push_data = |code: &mut Vec<u8>, patches: &mut Vec<(usize, usize)>, off: usize| {
        code.push(0x68);
        patches.push((code.len(), off));
        code.extend_from_slice(&0u32.to_le_bytes());
    };

    // --- D3D11CreateDeviceAndSwapChain (12 args, right to left) ---
    push_data(&mut code, &mut patches, usize::MAX); // ctx out (fixed slot, patched below)
    let ctx_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, usize::MAX);
    let fl_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, usize::MAX);
    let dev_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, usize::MAX);
    let swap_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, 0);    // pSwapChainDesc (data offset 0)
    let scdesc_site = patches.len() - 1;
    push(&mut code, 7);                       // SDKVersion
    push(&mut code, 0);                       // FeatureLevels
    push(&mut code, 0);                       // pFeatureLevels
    push(&mut code, 0);                       // Flags
    push(&mut code, 0);                       // Software
    push(&mut code, 1);                       // DriverType = HARDWARE
    push(&mut code, 0);                       // pAdapter
    call_iat(&mut code, &mut sites); site_kind.push(0);

    // --- swapChain->GetBuffer(0, IID, &bb) : method 9 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let bb_out_site = patches.len() - 1;
    push(&mut code, 0); push(&mut code, 0);
    com_call(&mut code, swap, 9);
    // --- device->CreateRenderTargetView(bb, NULL, &rtv) : method 9 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let rtv_out_site = patches.len() - 1;
    push(&mut code, 0); pushmem(&mut code, bb);
    com_call(&mut code, dev, 9);

    // --- device->CreateBuffer(&vbdesc, &vbsub, &vb) : method 3 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let vb_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, 0);
    let vbsub_site = patches.len() - 1;
    push_data(&mut code, &mut patches, 0);
    let vbdesc_site = patches.len() - 1;
    com_call(&mut code, dev, 3);
    // --- device->CreateBuffer(&cbdesc, &cbsub, &cb) ---
    push_data(&mut code, &mut patches, usize::MAX);
    let cb_out_site = patches.len() - 1;
    push_data(&mut code, &mut patches, 0);
    let cbsub_site = patches.len() - 1;
    push_data(&mut code, &mut patches, 0);
    let cbdesc_site = patches.len() - 1;
    com_call(&mut code, dev, 3);

    // --- device->CreateVertexShader(blob, len, NULL, &vs) : method 12 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let vs_out_site = patches.len() - 1;
    push(&mut code, 0);
    push(&mut code, 0); // blob length, patched below
    let vslen_site = code.len() - 4;
    push_data(&mut code, &mut patches, 0);
    let vsblob_site = patches.len() - 1;
    com_call(&mut code, dev, 12);
    // --- device->CreatePixelShader(blob, len, NULL, &ps) : method 15 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let ps_out_site = patches.len() - 1;
    push(&mut code, 0);
    push(&mut code, 0);
    let pslen_site = code.len() - 4;
    push_data(&mut code, &mut patches, 0);
    let psblob_site = patches.len() - 1;
    com_call(&mut code, dev, 15);
    // --- device->CreateInputLayout(elems, 2, vsblob, vslen, &il) : method 11 ---
    push_data(&mut code, &mut patches, usize::MAX);
    let il_out_site = patches.len() - 1;
    push(&mut code, 0);
    let vslen2_site = code.len() - 4;
    push_data(&mut code, &mut patches, 0);
    let vsblob2_site = patches.len() - 1;
    push(&mut code, 2);
    push_data(&mut code, &mut patches, 0);
    let elems_site = patches.len() - 1;
    com_call(&mut code, dev, 11);

    // publish the runtime object pointers into the one-element arrays
    let mut arr_sites = Vec::new();
    for slot in [vb, cb, rtv] {
        code.push(0xA1); code.extend_from_slice(&slot.to_le_bytes());
        code.push(0xA3); arr_sites.push(code.len()); code.extend_from_slice(&0u32.to_le_bytes());
    }
    // --- context state ---
    pushmem(&mut code, il); com_call(&mut code, ctx, 17);            // IASetInputLayout
    push(&mut code, 0);                                             // offsets
    let off_site = code.len() - 4;
    push(&mut code, 0);                                             // strides
    let stride_site = code.len() - 4;
    push_data(&mut code, &mut patches, usize::MAX);
    let vb_arr_site = patches.len() - 1;
    push(&mut code, 1); push(&mut code, 0);
    com_call(&mut code, ctx, 18);                                   // IASetVertexBuffers
    push(&mut code, 4); com_call(&mut code, ctx, 24);               // TRIANGLELIST
    push(&mut code, 0); push(&mut code, 0); pushmem(&mut code, vs);
    com_call(&mut code, ctx, 11);                                   // VSSetShader
    push(&mut code, 0); push(&mut code, 0); pushmem(&mut code, ps);
    com_call(&mut code, ctx, 9);                                    // PSSetShader
    push_data(&mut code, &mut patches, usize::MAX);
    let cb_arr_site = patches.len() - 1;
    push(&mut code, 1); push(&mut code, 0);
    com_call(&mut code, ctx, 7);                                    // VSSetConstantBuffers
    push(&mut code, 0);                                             // dsv
    push_data(&mut code, &mut patches, usize::MAX);
    let rtv_arr_site = patches.len() - 1;
    push(&mut code, 1);
    com_call(&mut code, ctx, 33);                                   // OMSetRenderTargets
    push_data(&mut code, &mut patches, 0);
    let vp_site = patches.len() - 1;
    push(&mut code, 1); com_call(&mut code, ctx, 44);               // RSSetViewports

    mov_mem_imm(&mut code, count, 0);
    let loop_start = code.len();
    // ClearRenderTargetView(rtv, color)
    push_data(&mut code, &mut patches, 0);
    let clear_site = patches.len() - 1;
    pushmem(&mut code, rtv); com_call(&mut code, ctx, 50);
    // Draw(3, 0)
    push(&mut code, 0); push(&mut code, 3); com_call(&mut code, ctx, 13);
    // swap->Present(1, 0)
    push(&mut code, 0); push(&mut code, 1); com_call(&mut code, swap, 8);
    // Sleep(1)
    push(&mut code, 1); call_iat(&mut code, &mut sites); site_kind.push(2);
    // if (++count < 8) loop
    code.extend_from_slice(&[0xFF, 0x05]); code.extend_from_slice(&count.to_le_bytes());
    code.extend_from_slice(&[0x83, 0x3D]); code.extend_from_slice(&count.to_le_bytes()); code.push(8);
    let jl_pos = code.len();
    code.extend_from_slice(&[0x7C, 0]);
    // ExitProcess(0)
    push(&mut code, 0); call_iat(&mut code, &mut sites); site_kind.push(1);
    code.push(0xF4);

    // ---- data section ----
    let mut msg = Vec::new();
    let mut at = |msg: &mut Vec<u8>| msg.len();
    // 0: DXGI_SWAP_CHAIN_DESC (x86, 60 bytes)
    let scdesc_off = at(&mut msg);
    for &v in &[320u32, 240, 60, 1, 87, 1, 0, 1, 0, 0x20, 2, 0, 1, 0, 0] {
        msg.extend_from_slice(&v.to_le_bytes());
    }
    let vbdesc_off = at(&mut msg);
    for &v in &[96u32, 0, 1, 0, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    let cbdesc_off = at(&mut msg);
    for &v in &[16u32, 0, 4, 0, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    let verts_off = at(&mut msg);
    let tri: [[u32; 8]; 3] = [
        // Clockwise in NDC (+Y up) => clockwise on the y-down screen, i.e. a
        // front face for the default rasterizer state (FrontCounterClockwise
        // = FALSE, CullMode = BACK). Counter-clockwise would be culled.
        [0xBF4C_CCCD, 0xBF4C_CCCD, 0, ONE, ONE, 0, 0, ONE],             // (-0.8,-0.8) red
        [0, 0x3F4C_CCCD, 0, ONE, 0, ONE, 0, ONE],                       // ( 0.0, 0.8) green
        [0x3F4C_CCCD, 0xBF4C_CCCD, 0, ONE, 0, 0, ONE, ONE],             // ( 0.8,-0.8) blue
    ];
    for v in tri.iter() { for &x in v.iter() { msg.extend_from_slice(&x.to_le_bytes()); } }
    let cbdata_off = at(&mut msg);
    for &v in &[0x3F4C_CCCDu32, 0x3F4C_CCCD, ONE, ONE] { msg.extend_from_slice(&v.to_le_bytes()); }
    let vbsub_off = at(&mut msg);
    for &v in &[0u32, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    let cbsub_off = at(&mut msg);
    for &v in &[0u32, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    let posname_off = at(&mut msg); msg.extend_from_slice(b"POSITION\0");
    let colname_off = at(&mut msg); msg.extend_from_slice(b"COLOR\0");
    let elems_off = at(&mut msg);
    for &v in &[0u32, 0, 2, 0, 0, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    for &v in &[0u32, 0, 2, 0, 16, 0, 0] { msg.extend_from_slice(&v.to_le_bytes()); }
    let vp_off = at(&mut msg);
    for &v in &[0u32, 0, 0x43A0_0000, 0x4370_0000, 0, ONE] { msg.extend_from_slice(&v.to_le_bytes()); }
    let clear_off = at(&mut msg);
    for &v in &[0x3D4C_CCCDu32, 0x3D4C_CCCD, 0x3DF5_C28F, ONE] { msg.extend_from_slice(&v.to_le_bytes()); }
    let stride_off = at(&mut msg); msg.extend_from_slice(&32u32.to_le_bytes());
    let zero_off = at(&mut msg); msg.extend_from_slice(&0u32.to_le_bytes());
    // one-element pointer arrays, filled by the guest once the objects exist.
    // They must be allocated before the first build so the IAT RVA is stable.
    let vb_arr_off = at(&mut msg); msg.extend_from_slice(&0u32.to_le_bytes());
    let cb_arr_off = at(&mut msg); msg.extend_from_slice(&0u32.to_le_bytes());
    let rtv_arr_off = at(&mut msg); msg.extend_from_slice(&0u32.to_le_bytes());

    // vertex shader: o0 = v0 * cb0[0]; o1 = v1
    let mut vt = Vec::new();
    let mut w = dst(2, 0, 0xF); w.extend_from_slice(&src(1, 0)); w.extend_from_slice(&cboper(0));
    vt.extend_from_slice(&ins(56 /* mul */, &w));
    let mut w2 = dst(2, 1, 0xF); w2.extend_from_slice(&src(1, 1));
    vt.extend_from_slice(&ins(54 /* mov */, &w2));
    vt.extend_from_slice(&ins(62 /* ret */, &[]));
    let vs_isgn = build_sig(&[("POSITION", 0, 0, 0xF), ("COLOR", 0, 1, 0xF)]);
    let vs_osgn = build_sig(&[("SV_Position", 0, 0, 0xF), ("COLOR", 0, 1, 0xF)]);
    let vsblob = wrap_dxbc(false, &vt, &vs_isgn, &vs_osgn);
    let vsblob_off = at(&mut msg); msg.extend_from_slice(&vsblob);
    while msg.len() % 4 != 0 { msg.push(0); }
    // pixel shader: o0 = v0
    let mut pt = Vec::new();
    let mut w3 = dst(2, 0, 0xF); w3.extend_from_slice(&src(1, 0));
    pt.extend_from_slice(&ins(54, &w3));
    pt.extend_from_slice(&ins(62, &[]));
    let ps_isgn = build_sig(&[("COLOR", 0, 0, 0xF)]);
    let ps_osgn = build_sig(&[("SV_Target", 0, 0, 0xF)]);
    let psblob = wrap_dxbc(true, &pt, &ps_isgn, &ps_osgn);
    let psblob_off = at(&mut msg); msg.extend_from_slice(&psblob);
    while msg.len() % 4 != 0 { msg.push(0); }

    // ---- patch ----
    let (raw0, _, msg_off) = build_pe32(&code, &msg, imports);
    let pe0 = simorgh::pe::PeFile::parse(raw0).unwrap();
    let iat_d3d11 = pe0.image_base + pe0.imports[0].iat_rva as u64;
    let iat_k = pe0.image_base + pe0.imports[1].iat_rva as u64;
    for i in 0..sites.len() {
        let v = match site_kind[i] { 0 => iat_d3d11 as u32, 1 => iat_k as u32, _ => (iat_k + 4) as u32 };
        code[sites[i]..sites[i] + 4].copy_from_slice(&v.to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    let d = |o: usize| base + o as u32;
    // fixed output slots use scratch addresses, not data offsets
    let slot_patch = |code: &mut Vec<u8>, idx: usize, patches: &Vec<(usize, usize)>, addr: u32| {
        let s = patches[idx].0;
        code[s..s + 4].copy_from_slice(&addr.to_le_bytes());
    };
    slot_patch(&mut code, ctx_out_site, &patches, ctx);
    slot_patch(&mut code, fl_out_site, &patches, fl);
    slot_patch(&mut code, dev_out_site, &patches, dev);
    slot_patch(&mut code, swap_out_site, &patches, swap);
    slot_patch(&mut code, bb_out_site, &patches, bb);
    slot_patch(&mut code, rtv_out_site, &patches, rtv);
    slot_patch(&mut code, vb_out_site, &patches, vb);
    slot_patch(&mut code, cb_out_site, &patches, cb);
    slot_patch(&mut code, vs_out_site, &patches, vs);
    slot_patch(&mut code, ps_out_site, &patches, ps);
    slot_patch(&mut code, il_out_site, &patches, il);
    slot_patch(&mut code, vb_arr_site, &patches, d(vb_arr_off));
    slot_patch(&mut code, cb_arr_site, &patches, d(cb_arr_off));
    slot_patch(&mut code, rtv_arr_site, &patches, d(rtv_arr_off));
    // data-relative pointers
    let rel = [(scdesc_site, scdesc_off), (vbdesc_site, vbdesc_off), (vbsub_site, vbsub_off),
               (cbdesc_site, cbdesc_off), (cbsub_site, cbsub_off), (vsblob_site, vsblob_off),
               (psblob_site, psblob_off), (vsblob2_site, vsblob_off), (elems_site, elems_off),
               (vp_site, vp_off), (clear_site, clear_off)];
    for (site, off) in rel.iter() {
        let s = patches[*site].0;
        code[s..s + 4].copy_from_slice(&d(*off).to_le_bytes());
    }
    code[vslen_site..vslen_site + 4].copy_from_slice(&(vsblob.len() as u32).to_le_bytes());
    code[vslen2_site..vslen2_site + 4].copy_from_slice(&(vsblob.len() as u32).to_le_bytes());
    code[pslen_site..pslen_site + 4].copy_from_slice(&(psblob.len() as u32).to_le_bytes());
    code[stride_site..stride_site + 4].copy_from_slice(&d(stride_off).to_le_bytes());
    code[off_site..off_site + 4].copy_from_slice(&d(zero_off).to_le_bytes());
    let next = 0x40_1000 + jl_pos as u32 + 2;
    let target = 0x40_1000 + loop_start as u32;
    code[jl_pos + 1] = (target.wrapping_sub(next)) as u8;

    // pointer fields inside descriptors
    let put = |msg: &mut Vec<u8>, off: usize, v: u32| {
        msg[off..off + 4].copy_from_slice(&v.to_le_bytes());
    };
    put(&mut msg, vbsub_off, d(verts_off));
    put(&mut msg, cbsub_off, d(cbdata_off));
    put(&mut msg, elems_off, d(posname_off));
    put(&mut msg, elems_off + 28, d(colname_off));
    for (i, off) in [vb_arr_off, cb_arr_off, rtv_arr_off].iter().enumerate() {
        let site = arr_sites[i];
        code[site..site + 4].copy_from_slice(&d(*off).to_le_bytes());
    }

    let (raw, _, _) = build_pe32(&code, &msg, imports);
    std::fs::create_dir_all("examples").unwrap();
    std::fs::write("examples/d3d11demo.exe", &raw).unwrap();
    println!("wrote examples/d3d11demo.exe ({} bytes, code {} bytes, vs {} bytes, ps {} bytes)",
             raw.len(), code.len(), vsblob.len(), psblob.len());

}
