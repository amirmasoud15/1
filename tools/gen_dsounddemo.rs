//! Generates `examples/dsounddemo.exe`: a PE32 guest that plays a looping
//! 8-note melody through DirectSound8 (CreateSoundBuffer/Lock/Play) while a
//! software framebuffer shows which note is sounding (8 colored bands).
//! Run: simorgh game examples/dsounddemo.exe --port 8083
//! Audio proof: SIMORGH_AUDIO_DUMP=examples/dsounddemo.wav simorgh game ...
//! All guest floats are IEEE bit patterns; the melody PCM is host-computed.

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
fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_mem(c: &mut Vec<u8>, a: u32) { c.push(0xA1); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB8); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_ecx_imm(c: &mut Vec<u8>, v: u32) { c.push(0xB9); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_edi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBF); c.extend_from_slice(&v.to_le_bytes()); }
fn mov_esi_imm(c: &mut Vec<u8>, v: u32) { c.push(0xBE); c.extend_from_slice(&v.to_le_bytes()); }

const FB: u32 = 0x10_0000;
const RATE: u32 = 22050;

fn main() {
    let imports: &[(&str, &[&str])] = &[
        ("dsound.dll", &["DirectSoundCreate8"]),
        ("simorgh.dll", &["SimorghInit", "SimorghPresent", "SimorghGetKeys"]),
        ("kernel32.dll", &["ExitProcess", "Sleep", "GetTickCount", "GetAsyncKeyState"]),
    ];
    // site kinds: 0 dsound, 1 init, 2 present, 3 keys, 4 exit, 5 sleep, 6 tick, 7 async
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut kind = Vec::new();

    // SimorghInit(320,240)
    push(&mut code, 240); push(&mut code, 320); call_iat(&mut code, &mut sites); kind.push(1);
    // DirectSoundCreate8(0, 0x7000, 0)
    push(&mut code, 0); push(&mut code, 0x7000); push(&mut code, 0);
    call_iat(&mut code, &mut sites); kind.push(0);
    mov_mem_eax(&mut code, 0x7000);
    // SetCooperativeLevel(0, PRIORITY=2)
    push(&mut code, 2); push(&mut code, 0); com_call(&mut code, 0x7000, 6);
    // CreateSoundBuffer(desc, 0x7004, 0)
    push(&mut code, 0); push(&mut code, 0x7004); push(&mut code, 0); let desc_push = code.len() - 4;
    com_call(&mut code, 0x7000, 3);
    // Lock(0, bytes, 0x6300, 0x6304, 0x6308, 0x630C, 0)
    push(&mut code, 0); push(&mut code, 0x630C); push(&mut code, 0x6308);
    push(&mut code, 0x6304); push(&mut code, 0x6300); push(&mut code, 0); let bytes_push = code.len() - 4;
    push(&mut code, 0); com_call(&mut code, 0x7004, 11);
    // copy melody: esi=src, edi=[0x6300], ecx=dwords; rep movsd
    mov_esi_imm(&mut code, 0); let melody_push = code.len() - 4;
    mov_eax_mem(&mut code, 0x6300);
    code.extend_from_slice(&[0x89, 0xC7]);                 // mov edi,eax
    mov_ecx_imm(&mut code, 0); let dwords_push = code.len() - 4;
    code.extend_from_slice(&[0xF3, 0xA5]);                 // rep movsd
    // Unlock(p1, bytes, 0, 0)
    push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); let bytes_push2 = code.len() - 4;
    pushmem(&mut code, 0x6300); com_call(&mut code, 0x7004, 19);
    // Play(0,0,LOOPING=1)
    push(&mut code, 1); push(&mut code, 0); push(&mut code, 0); com_call(&mut code, 0x7004, 12);

    // ---- frame loop ----
    let loop_start = code.len();
    // tick = GetTickCount(); active = (tick/200) & 7
    call_iat(&mut code, &mut sites); kind.push(6);         // GetTickCount -> eax
    code.extend_from_slice(&[0x31, 0xD2]);                 // xor edx,edx
    mov_ecx_imm(&mut code, 200);
    code.extend_from_slice(&[0xF7, 0xF1]);                 // div ecx -> eax=tick/200
    code.extend_from_slice(&[0x83, 0xE0, 0x07]);           // and eax,7
    code.extend_from_slice(&[0x89, 0xC3]);                 // mov ebx,eax (active)
    // background fill: edi=FB, eax=0xFF101018, ecx=76800; rep stosd
    mov_edi_imm(&mut code, FB);
    mov_eax_imm(&mut code, 0xFF10_1018);
    mov_ecx_imm(&mut code, 320 * 240);
    code.extend_from_slice(&[0xF3, 0xAB]);                 // rep stosd
    // 8 bands: esi=i=0, ebp=bright table, edx=dim table
    mov_esi_imm(&mut code, 0);
    // ebp = bright table addr (patched), edx = dim table addr (patched)
    code.push(0xBD); let bright_push = code.len(); code.extend_from_slice(&[0, 0, 0, 0]); // mov ebp,imm
    code.push(0xBA); let dim_push = code.len(); code.extend_from_slice(&[0, 0, 0, 0]);    // mov edx,imm
    let band_loop = code.len();
    // color = (i==active) ? bright[i] : dim[i]
    code.extend_from_slice(&[0x39, 0xDE]);                 // cmp esi,ebx
    let jne = code.len() + 2;
    code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);     // jne dim
    code.extend_from_slice(&[0x8B, 0x44, 0xB5, 0x00]);     // mov eax,[ebp+esi*4]
    let jmp_done = code.len() + 1;
    code.extend_from_slice(&[0xE9, 0, 0, 0, 0]);           // jmp done
    let dim_lbl = code.len();
    code.extend_from_slice(&[0x8B, 0x04, 0xB2]);           // mov eax,[edx+esi*4]
    let done_off = code.len();
    // band y = 16 + i*28 ; edi = FB + y*320*4
    code.extend_from_slice(&[0x89, 0xF1]);                 // mov ecx,esi
    code.extend_from_slice(&[0x6B, 0xC9, 28]);             // imul ecx,ecx,28
    code.extend_from_slice(&[0x83, 0xC1, 16]);             // add ecx,16
    code.extend_from_slice(&[0x69, 0xC9, 0x80, 0x02, 0x00, 0x00]); // imul ecx,ecx,640 (320*2? no)
    // y*320*4 = y*1280 ; fix: imul ecx,ecx,1280
    // (we used 640 above; correct below by replacing) -- use 1280
    // rewrite last imul to 1280
    let imul_at = code.len() - 6;
    code[imul_at + 2..imul_at + 6].copy_from_slice(&1280u32.to_le_bytes());
    code.extend_from_slice(&[0x81, 0xC1]); code.extend_from_slice(&FB.to_le_bytes()); // add ecx,FB
    code.extend_from_slice(&[0x89, 0xCF]);                 // mov edi,ecx
    // fill band: ecx=320*24 dwords, rep stosd (eax=color)
    mov_ecx_imm(&mut code, 320 * 24);
    code.extend_from_slice(&[0xF3, 0xAB]);                 // rep stosd
    // i++ ; loop while i<8
    code.extend_from_slice(&[0x83, 0xC6, 0x01]);           // add esi,1
    code.extend_from_slice(&[0x83, 0xFE, 0x08]);           // cmp esi,8
    let jl = code.len() + 2;
    code.extend_from_slice(&[0x0F, 0x8C, 0, 0, 0, 0]);     // jl band_loop
    // SimorghPresent(FB)
    push(&mut code, FB); call_iat(&mut code, &mut sites); kind.push(2);
    // Sleep(16)
    push(&mut code, 16); call_iat(&mut code, &mut sites); kind.push(5);
    // GetAsyncKeyState(ESC=0x1B); if nonzero exit
    push(&mut code, 0x1B); call_iat(&mut code, &mut sites); kind.push(7);
    code.extend_from_slice(&[0x85, 0xC0]);                 // test eax,eax
    let jz = code.len() + 2;
    code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);     // jz loop_start
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(4); // ExitProcess(0)

    // ---- data blob ----
    let mut msg = Vec::new();
    // WAVEFORMATEX (20) + DSBUFFERDESC (36)
    let wfx_off = msg.len();
    let mut wfx = vec![0u8; 20];
    wfx[0..4].copy_from_slice(&(1u32 | (1 << 16)).to_le_bytes()); // PCM mono
    wfx[4..8].copy_from_slice(&RATE.to_le_bytes());
    wfx[8..12].copy_from_slice(&(RATE * 2).to_le_bytes());
    wfx[12..16].copy_from_slice(&((16u32 << 16) | 2).to_le_bytes());
    msg.extend_from_slice(&wfx);
    let desc_off = msg.len();
    let mut desc = vec![0u8; 36];
    desc[4..8].copy_from_slice(&0xE0u32.to_le_bytes());
    msg.extend_from_slice(&desc);
    // melody: 8 notes x 0.15s, sine with attack/decay envelope
    let melody_off = msg.len();
    let freqs = [261.63f32, 293.66, 329.63, 349.23, 392.0, 440.0, 493.88, 523.25];
    let note_n = (RATE as f32 * 0.15) as usize;
    let mut melody: Vec<i16> = Vec::new();
    for f in freqs.iter() {
        for i in 0..note_n {
            let t = i as f32 / RATE as f32;
            let env = (i as f32 / note_n as f32 * 3.14159265).sin(); // rise+fall
            let s = (2.0 * 3.14159265 * f * t).sin() * env * 12000.0;
            melody.push(s as i16);
        }
    }
    let melody_bytes = (melody.len() * 2) as u32;
    for s in &melody { msg.extend_from_slice(&s.to_le_bytes()); }
    // bright + dim color tables (8 each, RGBA dwords 0xFFBBGGRR)
    let bright_off = msg.len();
    let colors = [0xFF4444FFu32, 0xFF44FF44, 0xFFFF4444, 0xFF44FFFF, 0xFFFF44FF, 0xFFFFFF44, 0xFF8844FF, 0xFFFF8844];
    for c in colors.iter() { msg.extend_from_slice(&c.to_le_bytes()); }
    let dim_off = msg.len();
    for c in colors.iter() {
        let c = *c;
        let r = ((c & 0xFFu32) / 4) & 0xFFu32;
        let g = (((c >> 8) & 0xFFu32) / 4) & 0xFFu32;
        let b = (((c >> 16) & 0xFFu32) / 4) & 0xFFu32;
        let d = 0xFF00_0000u32 | (b << 16) | (g << 8) | r;
        msg.extend_from_slice(&d.to_le_bytes());
    }

    // ---- patch ----
    let (raw0, _, msg_off) = build_pe32(&code, &msg, imports);
    let pe0 = simorgh::pe::PeFile::parse(raw0).unwrap();
    let iat: Vec<u64> = pe0.imports.iter().map(|i| pe0.image_base + i.iat_rva as u64).collect();
    // import order: dsound[0], simorgh[1] (init,present,keys), kernel32[2] (exit,sleep,tick,async)
    for i in 0..sites.len() {
        let s = sites[i];
        let v = match kind[i] {
            0 => iat[0],
            1 => iat[1],
            2 => iat[1] + 4,
            3 => iat[1] + 8,
            4 => iat[2],
            5 => iat[2] + 4,
            6 => iat[2] + 8,
            _ => iat[2] + 12,
        };
        code[s..s + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    code[desc_push..desc_push + 4].copy_from_slice(&(base + desc_off as u32).to_le_bytes());
    code[bytes_push..bytes_push + 4].copy_from_slice(&melody_bytes.to_le_bytes());
    code[bytes_push2..bytes_push2 + 4].copy_from_slice(&melody_bytes.to_le_bytes());
    code[melody_push..melody_push + 4].copy_from_slice(&(base + melody_off as u32).to_le_bytes());
    code[dwords_push..dwords_push + 4].copy_from_slice(&(melody.len() as u32 / 2).to_le_bytes());
    code[bright_push..bright_push + 4].copy_from_slice(&(base + bright_off as u32).to_le_bytes());
    code[dim_push..dim_push + 4].copy_from_slice(&(base + dim_off as u32).to_le_bytes());
    // patch desc.lpwfxFormat and dwBufferBytes in the blob
    msg[desc_off + 16..desc_off + 20].copy_from_slice(&(base + wfx_off as u32).to_le_bytes());
    msg[desc_off + 8..desc_off + 12].copy_from_slice(&melody_bytes.to_le_bytes());
    // local jumps
    let abs = |o: usize| 0x40_1000 + o as u32;
    let n = abs(jne) + 4; code[jne..jne + 4].copy_from_slice(&abs(dim_lbl).wrapping_sub(n).to_le_bytes());
    let n = abs(jmp_done) + 4; code[jmp_done..jmp_done + 4].copy_from_slice(&abs(done_off).wrapping_sub(n).to_le_bytes());
    let n = abs(jl) + 4; code[jl..jl + 4].copy_from_slice(&abs(band_loop).wrapping_sub(n).to_le_bytes());
    let n = abs(jz) + 4; code[jz..jz + 4].copy_from_slice(&abs(loop_start).wrapping_sub(n).to_le_bytes());

    let (raw, _, _) = build_pe32(&code, &msg, imports);
    std::fs::create_dir_all("examples").unwrap();
    std::fs::write("examples/dsounddemo.exe", &raw).unwrap();
    println!("wrote examples/dsounddemo.exe ({} bytes, melody {} samples / {} bytes)",
        raw.len(), melody.len(), melody_bytes);
}
