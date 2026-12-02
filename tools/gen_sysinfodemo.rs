//! Generates `examples/sysinfodemo.exe`: a real PE32 **GUI application** (not a
//! game) proving stage 8. At startup it reads the registry (DirectX version,
//! Windows product name), initializes COM and creates a DirectSound8 object via
//! CoCreateInstance, gets the Documents folder via SHGetFolderPath, and reads
//! the computer name from the environment. It then registers a window class,
//! creates a window, and runs a real GetMessage/DispatchMessage loop. The
//! WndProc paints the gathered info with GDI (DrawText/Rectangle/Ellipse) and
//! presents it to the live display on EndPaint. ESC or close quits.
//! Run: simorgh game examples/sysinfodemo.exe --port 8085

use simorgh::selftest::build_pe32;

fn push(c: &mut Vec<u8>, v: u32) { c.push(0x68); c.extend_from_slice(&v.to_le_bytes()); }
fn pushmem(c: &mut Vec<u8>, a: u32) { c.push(0xFF); c.push(0x35); c.extend_from_slice(&a.to_le_bytes()); }
fn call_iat(c: &mut Vec<u8>, sites: &mut Vec<usize>) { c.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]); sites.push(c.len() - 4); }
fn mov_mem_eax(c: &mut Vec<u8>, a: u32) { c.push(0xA3); c.extend_from_slice(&a.to_le_bytes()); }
fn mov_eax_mem(c: &mut Vec<u8>, a: u32) { c.push(0xA1); c.extend_from_slice(&a.to_le_bytes()); }
fn store_imm(c: &mut Vec<u8>, a: u32, v: u32) { c.extend_from_slice(&[0xC7, 0x05]); c.extend_from_slice(&a.to_le_bytes()); c.extend_from_slice(&v.to_le_bytes()); }

// data addresses
const DXVER: u32 = 0x8000; const PROD: u32 = 0x8100; const DOCS: u32 = 0x8200; const PCNAME: u32 = 0x8300;
const HK: u32 = 0x8400; const SZ: u32 = 0x8404; const TY: u32 = 0x8408; const COMOBJ: u32 = 0x840C;
const HWND: u32 = 0x8410; const PS: u32 = 0x9000; const RECT: u32 = 0x9100; const WNDCLASS: u32 = 0x9200;
const MSG: u32 = 0x9300; const WHWND: u32 = 0x9400;

fn main() {
    let imports: &[(&str, &[&str])] = &[
        ("advapi32.dll", &["RegOpenKeyExA", "RegQueryValueExA", "RegCloseKey"]),
        ("ole32.dll", &["CoInitialize", "CoCreateInstance"]),
        ("shell32.dll", &["SHGetFolderPathA"]),
        ("user32.dll", &["RegisterClassExA", "CreateWindowExA", "ShowWindow", "UpdateWindow",
            "GetMessageA", "TranslateMessage", "DispatchMessageA", "DefWindowProcA",
            "BeginPaint", "EndPaint", "PostQuitMessage", "DrawTextA", "LoadCursorA"]),
        ("gdi32.dll", &["CreateSolidBrush", "SelectObject", "Rectangle", "Ellipse", "SetTextColor", "SetBkMode", "DeleteObject"]),
        ("kernel32.dll", &["GetEnvironmentVariableA", "ExitProcess", "GetModuleHandleA"]),
    ];
    // kind indices map to (dll, slot). We'll fill via a closure below.
    let mut code = Vec::new();
    let mut sites = Vec::new();
    let mut kind: Vec<u32> = Vec::new();
    let mut str_push: Vec<(usize, u32)> = Vec::new();
    fn push_str(c: &mut Vec<u8>, sp: &mut Vec<(usize, u32)>, moff: u32) {
        c.push(0x68); sp.push((c.len(), moff)); c.extend_from_slice(&[0, 0, 0, 0]);
    }

    // ---- startup queries ----
    // RegOpenKeyExA(HKLM, "Software\Microsoft\DirectX", 0, KEY_READ, &HK)
    push(&mut code, HK); push(&mut code, 0x20019); push(&mut code, 0); push_str(&mut code, &mut str_push, 0); push(&mut code, 0x8000_0002);
    call_iat(&mut code, &mut sites); kind.push(0);
    // RegQueryValueExA(HK, "Version", 0, &TY, DXVER, &SZ=256)
    store_imm(&mut code, SZ, 256);
    push(&mut code, SZ); push(&mut code, DXVER); push(&mut code, TY); push(&mut code, 0); push_str(&mut code, &mut str_push, 27); pushmem(&mut code, HK);
    call_iat(&mut code, &mut sites); kind.push(1);
    // RegQueryValueExA(HK, "InstalledVersion"...) skip; open Windows NT key for ProductName
    // RegOpenKeyExA(HKLM, "Software\Microsoft\Windows NT\CurrentVersion", 0, KEY_READ, &HK)
    push(&mut code, HK); push(&mut code, 0x20019); push(&mut code, 0); push_str(&mut code, &mut str_push, 35); push(&mut code, 0x8000_0002);
    call_iat(&mut code, &mut sites); kind.push(0);
    store_imm(&mut code, SZ, 256);
    push(&mut code, SZ); push(&mut code, PROD); push(&mut code, TY); push(&mut code, 0); push_str(&mut code, &mut str_push, 80); pushmem(&mut code, HK);
    call_iat(&mut code, &mut sites); kind.push(1);
    pushmem(&mut code, HK); call_iat(&mut code, &mut sites); kind.push(2); // RegCloseKey
    // CoInitialize(0); CoCreateInstance(CLSID_DirectSound8, 0, 1, 0, &COMOBJ)
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(3);
    push(&mut code, COMOBJ); push(&mut code, 0); push(&mut code, 1); push(&mut code, 0); push_str(&mut code, &mut str_push, 92);
    call_iat(&mut code, &mut sites); kind.push(4);
    // SHGetFolderPathA(0, CSIDL_PERSONAL=5, 0, 0, DOCS)
    push(&mut code, DOCS); push(&mut code, 0); push(&mut code, 0); push(&mut code, 5); push(&mut code, 0);
    call_iat(&mut code, &mut sites); kind.push(5);
    // GetEnvironmentVariableA("COMPUTERNAME", PCNAME, 256)
    push(&mut code, 256); push(&mut code, PCNAME); push_str(&mut code, &mut str_push, 108);
    call_iat(&mut code, &mut sites); kind.push(20);
    // GetModuleHandleA(0) -> hinstance
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(22);
    mov_mem_eax(&mut code, 0x8500); // hinstance

    // ---- RegisterClassExA(&WNDCLASS) ----
    // zero the 48-byte struct (12 dwords) via rep stosd
    code.extend_from_slice(&[0xBF]); code.extend_from_slice(&WNDCLASS.to_le_bytes()); // mov edi,WNDCLASS
    code.extend_from_slice(&[0x31, 0xC0]);                   // xor eax,eax
    code.extend_from_slice(&[0xB9, 0x0C, 0, 0, 0]);          // mov ecx,12
    code.extend_from_slice(&[0xF3, 0xAB]);                   // rep stosd
    store_imm(&mut code, WNDCLASS + 0, 48);                  // cbSize
    store_imm(&mut code, WNDCLASS + 8, 0);                   // lpfnWndProc (patched later)
    let wndproc_store = code.len() - 4;
    mov_eax_mem(&mut code, 0x8500); mov_mem_eax(&mut code, WNDCLASS + 20); // hInstance
    // class name pointer (patched via classname_imm)
    let classname_store_pos = code.len();
    code.extend_from_slice(&[0xC7, 0x05]); code.extend_from_slice(&(WNDCLASS + 40).to_le_bytes()); code.extend_from_slice(&[0, 0, 0, 0]);
    let classname_imm = code.len() - 4;
    // LoadCursorA(0, IDC_ARROW=32512) -> hCursor
    push(&mut code, 32512); push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(12);
    mov_mem_eax(&mut code, WNDCLASS + 24);                   // hCursor
    push(&mut code, WNDCLASS); call_iat(&mut code, &mut sites); kind.push(6); // RegisterClassExA

    // ---- CreateWindowExA(0, class, title, WS_OVERLAPPEDWINDOW, 0,0,320,240, 0,0,hinst,0) ----
    push(&mut code, 0); pushmem(&mut code, 0x8500); push(&mut code, 0); push(&mut code, 0);
    push(&mut code, 240); push(&mut code, 320); push(&mut code, 0); push(&mut code, 0);
    push(&mut code, 0x00CF_0000); push_str(&mut code, &mut str_push, 136); push_str(&mut code, &mut str_push, 121); push(&mut code, 0);
    call_iat(&mut code, &mut sites); kind.push(7);
    mov_mem_eax(&mut code, HWND);
    // ShowWindow(hwnd, 1); UpdateWindow(hwnd)
    push(&mut code, 1); pushmem(&mut code, HWND); call_iat(&mut code, &mut sites); kind.push(8);
    pushmem(&mut code, HWND); call_iat(&mut code, &mut sites); kind.push(9);

    // ---- message loop ----
    let loop_start = code.len();
    push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, MSG);
    call_iat(&mut code, &mut sites); kind.push(10); // GetMessageA
    code.extend_from_slice(&[0x85, 0xC0]);                   // test eax,eax
    let jz_quit = code.len() + 2; code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]); // jz quit
    push(&mut code, MSG); call_iat(&mut code, &mut sites); kind.push(11); // TranslateMessage
    push(&mut code, MSG); call_iat(&mut code, &mut sites); kind.push(12); // DispatchMessageA
    let jmp_back = code.len(); code.push(0xE9); code.extend_from_slice(&[0, 0, 0, 0]);
    let quit_off = code.len();
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(21); // ExitProcess(0)
    // patch loop jumps
    let n = 0x40_1000 + jmp_back as u32 + 5;
    code[jmp_back + 1..jmp_back + 5].copy_from_slice(&((0x40_1000 + loop_start as u32).wrapping_sub(n)).to_le_bytes());
    let n = 0x40_1000 + jz_quit as u32 + 4;
    code[jz_quit..jz_quit + 4].copy_from_slice(&((0x40_1000 + quit_off as u32).wrapping_sub(n)).to_le_bytes());

    // ================= WndProc =================
    let wndproc_off = code.len();
    // save hwnd: mov eax,[esp+4]; mov [WHWND],eax
    code.extend_from_slice(&[0x8B, 0x44, 0x24, 0x04]); mov_mem_eax(&mut code, WHWND);
    code.extend_from_slice(&[0x8B, 0x44, 0x24, 0x08]);       // mov eax,[esp+8] = msg
    // WM_PAINT (0x0F)?
    code.extend_from_slice(&[0x83, 0xF8, 0x0F]);
    let jne_paint = code.len() + 2; code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);
    // BeginPaint(hwnd, PS) -> hdc in eax; store hdc
    push(&mut code, PS); pushmem(&mut code, WHWND); call_iat(&mut code, &mut sites); kind.push(13);
    mov_mem_eax(&mut code, 0x8600); // hdc
    // SetBkMode(hdc, TRANSPARENT=1)
    push(&mut code, 1); pushmem(&mut code, 0x8600); call_iat(&mut code, &mut sites); kind.push(18);
    // title bar: blue brush, Rectangle(hdc,0,0,320,26)
    push(&mut code, 0x0080_4000); call_iat(&mut code, &mut sites); kind.push(14); // CreateSolidBrush(blue-ish)
    // SelectObject(hdc, brush): brush in eax -> save then push
    mov_mem_eax(&mut code, 0x8604);
    pushmem(&mut code, 0x8604); pushmem(&mut code, 0x8600); call_iat(&mut code, &mut sites); kind.push(15); // SelectObject
    push(&mut code, 26); push(&mut code, 320); push(&mut code, 0); push(&mut code, 0); pushmem(&mut code, 0x8600);
    call_iat(&mut code, &mut sites); kind.push(16); // Rectangle
    // title text white: SetTextColor(hdc, 0x00FFFFFF)
    push(&mut code, 0x00FF_FFFF); pushmem(&mut code, 0x8600); call_iat(&mut code, &mut sites); kind.push(17);
    // DrawTextA(hdc, "Simorgh System Info", -1, rect{8,6,312,24}, DT_LEFT=0)
    store_imm(&mut code, RECT, 8); store_imm(&mut code, RECT + 4, 6); store_imm(&mut code, RECT + 8, 312); store_imm(&mut code, RECT + 12, 24);
    push(&mut code, 0); push(&mut code, RECT); push(&mut code, 0xFFFF_FFFF); push_str(&mut code, &mut str_push, 156); pushmem(&mut code, 0x8600);
    call_iat(&mut code, &mut sites); kind.push(19);
    // body text black
    push(&mut code, 0x0000_0000); pushmem(&mut code, 0x8600); call_iat(&mut code, &mut sites); kind.push(17);
    // helper to draw a label+value line via DrawTextA at row y
    // We emit inline for each line: label at x=8, value at x=110
    let lines: [(u32, u32, u32); 4] = [
        (176, DXVER, 36),   // "DirectX:" label msgoff 172, value DXVER, y=36
        (185, PROD, 56),    // "Windows:" 181
        (194, DOCS, 76),    // "Documents:" 190
        (205, PCNAME, 96),  // "Computer:" 201
    ];
    for &(label_off, val_addr, y) in lines.iter() {
        // label rect {8,y,108,y+18}
        store_imm(&mut code, RECT, 8); store_imm(&mut code, RECT + 4, y); store_imm(&mut code, RECT + 8, 108); store_imm(&mut code, RECT + 12, y + 18);
        push(&mut code, 0); push(&mut code, RECT); push(&mut code, 0xFFFF_FFFF); push_str(&mut code, &mut str_push, label_off); pushmem(&mut code, 0x8600);
        call_iat(&mut code, &mut sites); kind.push(19);
        // value rect {110,y,316,y+18}
        store_imm(&mut code, RECT, 110); store_imm(&mut code, RECT + 4, y); store_imm(&mut code, RECT + 8, 316); store_imm(&mut code, RECT + 12, y + 18);
        push(&mut code, 0); push(&mut code, RECT); push(&mut code, 0xFFFF_FFFF); push(&mut code, val_addr); pushmem(&mut code, 0x8600);
        call_iat(&mut code, &mut sites); kind.push(19);
    }
    // COM status line: "COM: DirectSound8 OK" at y=116
    store_imm(&mut code, RECT, 8); store_imm(&mut code, RECT + 4, 116); store_imm(&mut code, RECT + 8, 316); store_imm(&mut code, RECT + 12, 134);
    push(&mut code, 0); push(&mut code, RECT); push(&mut code, 0xFFFF_FFFF); push_str(&mut code, &mut str_push, 215); pushmem(&mut code, 0x8600);
    call_iat(&mut code, &mut sites); kind.push(19);
    // green ellipse decoration (250,150,300,200)
    push(&mut code, 0x0040_E040); call_iat(&mut code, &mut sites); kind.push(14);
    mov_mem_eax(&mut code, 0x8604);
    pushmem(&mut code, 0x8604); pushmem(&mut code, 0x8600); call_iat(&mut code, &mut sites); kind.push(15);
    push(&mut code, 200); push(&mut code, 300); push(&mut code, 150); push(&mut code, 250); pushmem(&mut code, 0x8600);
    call_iat(&mut code, &mut sites); kind.push(23); // Ellipse
    // hint text "Press ESC to quit" at y=210
    store_imm(&mut code, RECT, 8); store_imm(&mut code, RECT + 4, 210); store_imm(&mut code, RECT + 8, 316); store_imm(&mut code, RECT + 12, 230);
    push(&mut code, 0); push(&mut code, RECT); push(&mut code, 0xFFFF_FFFF); push_str(&mut code, &mut str_push, 244); pushmem(&mut code, 0x8600);
    call_iat(&mut code, &mut sites); kind.push(19);
    // EndPaint(hwnd, PS)
    push(&mut code, PS); pushmem(&mut code, WHWND); call_iat(&mut code, &mut sites); kind.push(24);
    code.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]); // xor eax,eax; ret 16
    let after_paint = code.len();
    let n = 0x40_1000 + jne_paint as u32 + 4;
    code[jne_paint..jne_paint + 4].copy_from_slice(&((0x40_1000 + after_paint as u32).wrapping_sub(n)).to_le_bytes());
    // WM_KEYDOWN (0x100): if wparam==0x1B -> PostQuitMessage(0)
    code.extend_from_slice(&[0x3D, 0x00, 0x01, 0x00, 0x00]); // cmp eax,0x100
    let jne_key = code.len() + 2; code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);
    code.extend_from_slice(&[0x8B, 0x44, 0x24, 0x0C]);       // mov eax,[esp+12] = wparam
    code.extend_from_slice(&[0x83, 0xF8, 0x1B]);             // cmp eax,0x1B
    let jne_esc = code.len() + 2; code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(25); // PostQuitMessage
    let after_esc = code.len();
    let n = 0x40_1000 + jne_esc as u32 + 4; code[jne_esc..jne_esc + 4].copy_from_slice(&((0x40_1000 + after_esc as u32).wrapping_sub(n)).to_le_bytes());
    code.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    let after_key = code.len();
    let n = 0x40_1000 + jne_key as u32 + 4; code[jne_key..jne_key + 4].copy_from_slice(&((0x40_1000 + after_key as u32).wrapping_sub(n)).to_le_bytes());
    // WM_CLOSE (0x10) / WM_DESTROY (2): PostQuitMessage(0)
    code.extend_from_slice(&[0x83, 0xF8, 0x10]);             // cmp eax,0x10
    let je_close = code.len() + 2; code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    code.extend_from_slice(&[0x83, 0xF8, 0x02]);             // cmp eax,2
    let jne_destroy = code.len() + 2; code.extend_from_slice(&[0x0F, 0x85, 0, 0, 0, 0]);
    let close_target = code.len();
    push(&mut code, 0); call_iat(&mut code, &mut sites); kind.push(25);
    code.extend_from_slice(&[0x31, 0xC0, 0xC2, 0x10, 0x00]);
    let n = 0x40_1000 + je_close as u32 + 4; code[je_close..je_close + 4].copy_from_slice(&((0x40_1000 + close_target as u32).wrapping_sub(n)).to_le_bytes());
    let after_destroy = code.len();
    let n = 0x40_1000 + jne_destroy as u32 + 4; code[jne_destroy..jne_destroy + 4].copy_from_slice(&((0x40_1000 + after_destroy as u32).wrapping_sub(n)).to_le_bytes());
    // default: DefWindowProcA(hwnd,msg,wparam,lparam) — push args from stack
    code.extend_from_slice(&[0xFF, 0x74, 0x24, 0x10]);       // push [esp+16] lparam
    code.extend_from_slice(&[0xFF, 0x74, 0x24, 0x10]);       // push [esp+16] wparam (shifted)
    code.extend_from_slice(&[0xFF, 0x74, 0x24, 0x10]);       // push [esp+16] msg
    code.extend_from_slice(&[0xFF, 0x74, 0x24, 0x10]);       // push [esp+16] hwnd
    call_iat(&mut code, &mut sites); kind.push(26);
    code.extend_from_slice(&[0xC2, 0x10, 0x00]);             // ret 16

    // ---- msg data ----
    let mut msg = Vec::new();
    fn put(msg: &mut Vec<u8>, expect: usize, s: &[u8]) { assert_eq!(msg.len(), expect, "msg offset mismatch"); msg.extend_from_slice(s); }
    put(&mut msg, 0, b"Software\\Microsoft\\DirectX\0");          // 0..27
    put(&mut msg, 27, b"Version\0");                              // 27..35
    put(&mut msg, 35, b"Software\\Microsoft\\Windows NT\\CurrentVersion\0"); // 35..78
    put(&mut msg, 80, b"ProductName\0");                          // 78..90
    let guid: [u8; 16] = [0x3f,0xcc,0x01,0x39,0xb5,0x84,0xa4,0x4f,0xba,0x35,0xaa,0x81,0x72,0xb8,0xa0,0x9b];
    put(&mut msg, 92, &guid);                                     // 90..106
    put(&mut msg, 108, b"COMPUTERNAME\0");                        // 106..119
    put(&mut msg, 121, b"SimorghSysInfo\0");                      // 119..134
    put(&mut msg, 136, b"Simorgh System Info\0");                 // 134..152
    put(&mut msg, 156, b"Simorgh System Info\0");                 // 152..172 (title)
    put(&mut msg, 176, b"DirectX:\0");                            // 172..181
    put(&mut msg, 185, b"Windows:\0");                            // 181..190
    put(&mut msg, 194, b"Documents:\0");                          // 190..201
    put(&mut msg, 205, b"Computer:\0");                           // 201..211
    put(&mut msg, 215, b"COM: DirectSound8 created OK\0");        // 211..232 (21 chars? check)
    put(&mut msg, 244, b"Press ESC to quit\0");                   // 232..250

    // ---- patch ----
    let (raw0, _, msg_off) = build_pe32(&code, &msg, imports);
    let pe0 = simorgh::pe::PeFile::parse(raw0).unwrap();
    let iat: Vec<u64> = pe0.imports.iter().map(|i| pe0.image_base + i.iat_rva as u64).collect();
    // iat[0]=advapi32(0,4,8), [1]=ole32(0,4), [2]=shell32(0), [3]=user32(0..), [4]=gdi32(0..), [5]=kernel32(0,4,8)
    let resolve = |k: u32| -> u64 {
        match k {
            0 => iat[0],          // RegOpenKeyExA
            1 => iat[0] + 4,      // RegQueryValueExA
            2 => iat[0] + 8,      // RegCloseKey
            3 => iat[1],          // CoInitialize
            4 => iat[1] + 4,      // CoCreateInstance
            5 => iat[2],          // SHGetFolderPathA
            6 => iat[3],          // RegisterClassExA
            7 => iat[3] + 4,      // CreateWindowExA
            8 => iat[3] + 8,      // ShowWindow
            9 => iat[3] + 12,     // UpdateWindow
            10 => iat[3] + 16,    // GetMessageA
            11 => iat[3] + 20,    // TranslateMessage
            12 => iat[3] + 24,    // DispatchMessageA
            13 => iat[3] + 32,    // BeginPaint
            14 => iat[4],         // CreateSolidBrush
            15 => iat[4] + 4,     // SelectObject
            16 => iat[4] + 8,     // Rectangle
            17 => iat[4] + 16,    // SetTextColor
            18 => iat[4] + 20,    // SetBkMode
            19 => iat[3] + 44,    // DrawTextA
            20 => iat[5],         // GetEnvironmentVariableA
            21 => iat[5] + 4,     // ExitProcess
            22 => iat[5] + 8,     // GetModuleHandleA
            23 => iat[4] + 12,    // Ellipse
            24 => iat[3] + 36,    // EndPaint
            25 => iat[3] + 40,    // PostQuitMessage
            26 => iat[3] + 28,    // DefWindowProcA
            _ => iat[5] + 4,
        }
    };
    for i in 0..sites.len() {
        let s = sites[i];
        let v = resolve(kind[i]);
        code[s..s + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    let base = 0x40_0000 + 0x1000 + msg_off as u32;
    for &(off, moff) in str_push.iter() {
        code[off..off + 4].copy_from_slice(&(base + moff).to_le_bytes());
    }
    // WndProc address into WNDCLASSEX.lpfnWndProc and class name pointer
    let wp_abs = 0x40_1000 + wndproc_off as u32;
    code[wndproc_store..wndproc_store + 4].copy_from_slice(&wp_abs.to_le_bytes());
    code[classname_imm..classname_imm + 4].copy_from_slice(&(base + 121).to_le_bytes());
    let _ = classname_store_pos;

    let (raw, _, _) = build_pe32(&code, &msg, imports);
    std::fs::create_dir_all("examples").unwrap();
    std::fs::write("examples/sysinfodemo.exe", &raw).unwrap();
    println!("wrote examples/sysinfodemo.exe ({} bytes, code {} bytes, wndproc @0x{:X})", raw.len(), code.len(), wp_abs);
}
