//! Guest input subsystem (stage 7): full keyboard, mouse and gamepad.
//!
//! The live display feeds raw Windows virtual-key codes, mouse position /
//! buttons / wheel and a standard-mapping gamepad into `DisplayShared`
//! (`/vk`, `/mouse`, `/wheel`, `/pad`). `input::refresh` snapshots that into
//! `Cpu::input`, and every input API reads the snapshot — so headless runs and
//! tests can drive the exact same path by setting `cpu.input` / the display.
//!
//! Surfaces implemented: DirectInput8 (`IDirectInput8A` + `IDirectInputDevice8A`
//! for system keyboard/mouse/joystick), XInput 1.x (`XInputGetState/SetState/
//! GetCapabilities/Enable`), the common user32 input calls (GetKeyState,
//! GetKeyboardState, GetCursorPos/SetCursorPos, ClipCursor, MapVirtualKey,
//! capture, RawInput registration) and window mouse/WM_INPUT messages.
//!
//! COM thunk ids use `COMI_BASE` (stride 100); `ComObj.kind = 30 + kindI`.
//! Vtable order / argument counts come from Wine `dinput.h` / `xinput.h`.
//! Honest limits: force-feedback effects are accepted but not rendered;
//! DirectInput action-maps and buffered data return empty; one XInput pad.

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, wptr};
use crate::gdi::galloc;

pub const COMI_BASE: u32 = 6000;
pub const COMI_STRIDE: u32 = 100;
pub const K_DI8: u32 = 0;
pub const K_DIDEV: u32 = 1;

pub const DI_OK: u64 = 0;
pub const DIERR_GENERIC: u64 = 0x8000_4005;
pub const DIERR_INVALIDPARAM: u64 = 0x8007_0057;
pub const DIERR_NOTACQUIRED: u64 = 0x8007_001E; // placeholder, lenient path returns DI_OK
pub const ERROR_DEVICE_NOT_CONNECTED: u64 = 1167;

const GUID_SYSKEYBOARD: u32 = 0x6F1D_2B61;
const GUID_SYSMOUSE: u32 = 0x6F1D_2B60;
const GUID_JOYSTICK: u32 = 0x6F1D_2B70;

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }

// ---- Cpu-side input snapshot ----
pub struct Input {
    pub vk: [u8; 256],
    pub mouse_x: i32, pub mouse_y: i32,
    pub mouse_buttons: u32,
    pub wheel: i32,
    pub pad_buttons: u32, pub pad_lt: u32, pub pad_rt: u32,
    pub pad_lx: i32, pub pad_ly: i32, pub pad_rx: i32, pub pad_ry: i32,
    pub pad_connected: bool,
    pub last_mx: i32, pub last_my: i32, pub last_wheel: i32,
    pub clip: Option<(i32, i32, i32, i32)>,
    pub capture: u64,
    pub raw_flags: u32,
    pub pad_packet: u32,
    pub last_pad_buttons: u32,
    pub prev_vk: [u8; 256],
    pub prev_mbtn: u32, pub prev_mx: i32, pub prev_my: i32, pub prev_wheel: i32,
    pub di_devtype: std::collections::HashMap<u64, u32>, // obj addr -> 1 kbd 2 mouse 3 joy
    pub di_acquired: std::collections::HashMap<u64, bool>,
}

impl Input {
    pub fn new() -> Input {
        Input {
            vk: [0; 256], mouse_x: 0, mouse_y: 0, mouse_buttons: 0, wheel: 0,
            pad_buttons: 0, pad_lt: 0, pad_rt: 0, pad_lx: 0, pad_ly: 0, pad_rx: 0, pad_ry: 0,
            pad_connected: false, last_mx: 0, last_my: 0, last_wheel: 0,
            clip: None, capture: 0, raw_flags: 0, pad_packet: 0, last_pad_buttons: 0,
            prev_vk: [0; 256], prev_mbtn: 0, prev_mx: 0, prev_my: 0, prev_wheel: 0,
            di_devtype: std::collections::HashMap::new(), di_acquired: std::collections::HashMap::new(),
        }
    }
}

/// Copy the browser-fed display input into the Cpu snapshot (no-op headless).
pub fn refresh(cpu: &mut Cpu) {
    let d = match &cpu.display { Some(d) => d.clone(), None => return };
    let s = d.lock().unwrap();
    cpu.input.vk = s.vk;
    cpu.input.mouse_x = s.mouse_x;
    cpu.input.mouse_y = s.mouse_y;
    cpu.input.mouse_buttons = s.mouse_buttons;
    cpu.input.wheel = s.wheel;
    cpu.input.pad_buttons = s.pad_buttons;
    cpu.input.pad_lt = s.pad_lt;
    cpu.input.pad_rt = s.pad_rt;
    cpu.input.pad_lx = s.pad_lx;
    cpu.input.pad_ly = s.pad_ly;
    cpu.input.pad_rx = s.pad_rx;
    cpu.input.pad_ry = s.pad_ry;
    cpu.input.pad_connected = s.pad_connected;
    if s.pad_buttons != cpu.input.last_pad_buttons {
        cpu.input.pad_packet = cpu.input.pad_packet.wrapping_add(1);
        cpu.input.last_pad_buttons = s.pad_buttons;
    }
}

/// Windows virtual-key → DirectInput scan code (DIK_*), common subset.
pub fn vk_to_dik(vk: u32) -> u8 {
    match vk {
        0x1B => 0x01, 0x31 => 0x02, 0x32 => 0x03, 0x33 => 0x04, 0x34 => 0x05,
        0x35 => 0x06, 0x36 => 0x07, 0x37 => 0x08, 0x38 => 0x09, 0x39 => 0x0A,
        0x30 => 0x0B, 0x08 => 0x0E, 0x09 => 0x0F, 0x0D => 0x1C, 0x11 => 0x1D,
        0x10 => 0x2A, 0x12 => 0x38, 0x20 => 0x39, 0x14 => 0x3A,
        0x41 => 0x1E, 0x42 => 0x30, 0x43 => 0x2E, 0x44 => 0x20, 0x45 => 0x12,
        0x46 => 0x21, 0x47 => 0x22, 0x48 => 0x23, 0x49 => 0x17, 0x4A => 0x24,
        0x4B => 0x25, 0x4C => 0x26, 0x4D => 0x32, 0x4E => 0x31, 0x4F => 0x18,
        0x50 => 0x19, 0x51 => 0x10, 0x52 => 0x13, 0x53 => 0x1F, 0x54 => 0x14,
        0x55 => 0x16, 0x56 => 0x2F, 0x57 => 0x11, 0x58 => 0x2D, 0x59 => 0x15,
        0x5A => 0x2C,
        0x25 => 0xCB, 0x26 => 0xC8, 0x27 => 0xCD, 0x28 => 0xD0,
        0x2D => 0xD2, 0x2E => 0xD3, 0x24 => 0xC7, 0x23 => 0xCF, 0x21 => 0xC9, 0x22 => 0xD1,
        0x70 => 0x3B, 0x71 => 0x3C, 0x72 => 0x3D, 0x73 => 0x3E, 0x74 => 0x3F,
        0x75 => 0x40, 0x76 => 0x41, 0x77 => 0x42, 0x78 => 0x43, 0x79 => 0x44,
        0xA0 => 0x2A, 0xA1 => 0x36, 0xA2 => 0x1D, 0xA3 => 0x9D, 0xA4 => 0x38, 0xA5 => 0xB8,
        _ => 0,
    }
}

// ---- DirectInput8 COM plumbing ----
fn method_count_i(kind: u32) -> u32 { match kind { K_DI8 => 11, K_DIDEV => 32, _ => 3 } }

pub fn register_comi_thunks(cpu: &mut Cpu) {
    if cpu.gfx.comi_ready { return; }
    for kind in 0..2u32 {
        for m in 0..method_count_i(kind) {
            let id = COMI_BASE + kind * COMI_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.comi_ready = true;
}

pub fn make_comi(cpu: &mut Cpu, kind: u32, aux: u64) -> u64 {
    register_comi_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count_i(kind) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COMI_BASE + kind * COMI_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 30 + kind, refs: 1, aux });
    obj
}

pub fn comi_nargs(id: u32) -> u64 {
    let kind = (id - COMI_BASE) / COMI_STRIDE;
    let m = ((id - COMI_BASE) % COMI_STRIDE) as usize;
    const DI8: [u64; 11] = [2,0,0,4,5,2,3,3,4,6,5];
    const DIDEV: [u64; 32] = [2,0,0,2,4,3,3,1,1,3,5,2,2,3,4,2,3,4,5,4,3,2,2,4,2,1,5,5,5,4,4,2];
    let n = match kind { K_DI8 => DI8.get(m).copied().unwrap_or(0), K_DIDEV => DIDEV.get(m).copied().unwrap_or(0), _ => 0 };
    1 + n
}

pub fn dispatch_comi(cpu: &mut Cpu, id: u32) -> u64 {
    let kind = (id - COMI_BASE) / COMI_STRIDE;
    let m = (id - COMI_BASE) % COMI_STRIDE;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return DIERR_INVALIDPARAM };
    match m {
        0 => { if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; } wptr(cpu, ca(cpu, 1), this); return DI_OK; }
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } return r as u64; }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 { cpu.input.di_devtype.remove(&this); cpu.input.di_acquired.remove(&this); cpu.gfx.com.remove(&this); }
            return r as u64;
        }
        _ => {}
    }
    match kind { K_DI8 => di8_method(cpu, this, m), K_DIDEV => didev_method(cpu, this, m), _ => DI_OK }
}

/// `dinput8!DirectInput8Create(hinst, version, riid, out, unk)`.
pub fn create_dinput8(cpu: &mut Cpu) -> u64 {
    let out = crate::win32::arg(cpu, 3);
    let di = make_comi(cpu, K_DI8, 0);
    wptr(cpu, out, di);
    0
}

fn fill_device_instance(cpu: &mut Cpu, p: u64, devtype: u32) {
    // DIDEVICEINSTANCEA: dwSize, guidInstance(16), guidProduct(16), dwDevType,
    // tszInstanceName[260], tszProductName[260], guidFFDriver(16), usagePage, usage
    let guid = match devtype { 1 => GUID_SYSKEYBOARD, 2 => GUID_SYSMOUSE, _ => GUID_JOYSTICK };
    cpu.mem.w32(p, 580);
    cpu.mem.w32(p + 4, guid);
    cpu.mem.w32(p + 20, guid);
    cpu.mem.w32(p + 36, devtype);
    let name: &[u8] = match devtype { 1 => b"Simorgh Keyboard\0", 2 => b"Simorgh Mouse\0", _ => b"Simorgh Gamepad\0" };
    for i in 0..name.len() { cpu.mem.w32(p + 40 + i as u64, 0); }
    cpu.mem.write(p + 40, name);
    cpu.mem.write(p + 300, name);
}

fn di8_method(cpu: &mut Cpu, _this: u64, m: u32) -> u64 {
    match m {
        3 => { // CreateDevice(rguid, ppdev, unk)
            let rguid = ca(cpu, 0);
            let ppdev = ca(cpu, 1);
            let g = if rguid != 0 { cpu.mem.load32(rguid) } else { 0 };
            let devtype = match g { GUID_SYSKEYBOARD => 1, GUID_SYSMOUSE => 2, GUID_JOYSTICK => 3, _ => 1 };
            let dev = make_comi(cpu, K_DIDEV, devtype as u64);
            cpu.input.di_devtype.insert(dev, devtype);
            cpu.input.di_acquired.insert(dev, false);
            wptr(cpu, ppdev, dev);
            DI_OK
        }
        4 => { // EnumDevices(devType, callback, ref, flags)
            let cb = ca(cpu, 1);
            let ctx = ca(cpu, 2);
            if cb != 0 {
                for dt in 1..4u32 {
                    let inst = galloc(cpu, 600);
                    fill_device_instance(cpu, inst, dt);
                    let r = cpu.call_guest(cb, &[inst, ctx]).unwrap_or(0);
                    if r == 0 { break; } // DIENUM_STOP
                }
            }
            DI_OK
        }
        5 => DI_OK,                       // GetDeviceStatus
        7 => DI_OK,                       // Initialize
        _ => DI_OK,
    }
}

fn didev_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    refresh(cpu);
    let devtype = cpu.input.di_devtype.get(&this).copied().unwrap_or(1);
    match m {
        3 => { // GetCapabilities(DIDEVCAPS*)
            let p = ca(cpu, 0);
            if p != 0 {
                cpu.mem.w32(p, 44);
                cpu.mem.w32(p + 8, devtype);
                let (axes, buttons, povs) = match devtype { 1 => (0, 256, 0), 2 => (3, 8, 0), _ => (6, 32, 1) };
                cpu.mem.w32(p + 12, axes);
                cpu.mem.w32(p + 16, buttons);
                cpu.mem.w32(p + 20, povs);
            }
            DI_OK
        }
        7 => { cpu.input.di_acquired.insert(this, true); DI_OK }   // Acquire
        8 => { cpu.input.di_acquired.insert(this, false); DI_OK }  // Unacquire
        9 => { // GetDeviceState(cbData, pvData)
            let cb = ca(cpu, 0) as u32;
            let p = ca(cpu, 1);
            if p == 0 { return DI_OK; }
            // zero the buffer
            let mut i = 0u32; while i < cb { cpu.mem.w32(p + i as u64, 0); i += 4; }
            match devtype {
                1 => { // keyboard: 256 DIK bytes
                    for vk in 0..256u32 {
                        if cpu.input.vk[vk as usize] & 0x80 != 0 {
                            let dik = vk_to_dik(vk) as u64;
                            if dik < cb as u64 {
                                let b = cpu.mem.load8(p + dik);
                                cpu.mem.w32(p + dik, (b | 0x80) as u32);
                            }
                        }
                    }
                }
                2 => { // mouse DIMOUSESTATE {lX,lY,lZ,rgbButtons[4]}
                    let dx = cpu.input.mouse_x - cpu.input.last_mx;
                    let dy = cpu.input.mouse_y - cpu.input.last_my;
                    let dz = cpu.input.wheel - cpu.input.last_wheel;
                    cpu.input.last_mx = cpu.input.mouse_x;
                    cpu.input.last_my = cpu.input.mouse_y;
                    cpu.input.last_wheel = cpu.input.wheel;
                    if cb >= 16 {
                        cpu.mem.w32(p, dx as u32);
                        cpu.mem.w32(p + 4, dy as u32);
                        cpu.mem.w32(p + 8, dz as u32);
                        for b in 0..4u32 {
                            let v = if cpu.input.mouse_buttons & (1 << b) != 0 { 0x80 } else { 0 };
                            cpu.mem.w32(p + 12 + b as u64, v);
                        }
                    }
                }
                _ => { // joystick DIJOYSTATE from the pad
                    if cb >= 80 {
                        cpu.mem.w32(p, cpu.input.pad_lx as u32);
                        cpu.mem.w32(p + 4, (-cpu.input.pad_ly) as u32);
                        cpu.mem.w32(p + 12, cpu.input.pad_rx as u32);
                        cpu.mem.w32(p + 16, (-cpu.input.pad_ry) as u32);
                        cpu.mem.w32(p + 8, (cpu.input.pad_rt as i32 * 256) as u32);
                        // POV from dpad
                        let pov = if cpu.input.pad_buttons & 1 != 0 { 0 }
                            else if cpu.input.pad_buttons & 2 != 0 { 18000 }
                            else if cpu.input.pad_buttons & 4 != 0 { 27000 }
                            else if cpu.input.pad_buttons & 8 != 0 { 9000 }
                            else { 0xFFFF_FFFF };
                        cpu.mem.w32(p + 32, pov);
                        let xb = cpu.input.pad_buttons;
                        let map: [(u32, u32); 8] = [(0x1000,0),(0x2000,1),(0x4000,2),(0x8000,3),(0x100,4),(0x200,5),(0x10,6),(0x20,7)];
                        for &(bit, idx) in map.iter() {
                            let v = if xb & bit != 0 { 0x80 } else { 0 };
                            cpu.mem.w32(p + 48 + idx as u64, v);
                        }
                    }
                }
            }
            DI_OK
        }
        10 => { let n = ca(cpu, 2); if n != 0 { cpu.mem.w32(n, 0); } DI_OK } // GetDeviceData (empty)
        11 => DI_OK,                      // SetDataFormat
        13 => DI_OK,                      // SetCooperativeLevel
        15 => { let p = ca(cpu, 0); if p != 0 { fill_device_instance(cpu, p, devtype); } DI_OK } // GetDeviceInfo
        25 => DI_OK,                      // Poll
        _ => DI_OK,
    }
}

// ---- XInput ----
fn pad_or_fallback(cpu: &Cpu) -> (u32, u32, u32, i32, i32, i32, i32) {
    if cpu.input.pad_connected {
        return (cpu.input.pad_buttons, cpu.input.pad_lt, cpu.input.pad_rt,
            cpu.input.pad_lx, cpu.input.pad_ly, cpu.input.pad_rx, cpu.input.pad_ry);
    }
    // keyboard fallback: WASD = left stick, arrows = dpad, space=A, enter=Start
    let v = &cpu.input.vk;
    let down = |k: usize| v[k] & 0x80 != 0;
    let mut b = 0u32;
    if down(0x26) { b |= 0x0001; } if down(0x28) { b |= 0x0002; }
    if down(0x25) { b |= 0x0004; } if down(0x27) { b |= 0x0008; }
    if down(0x20) { b |= 0x1000; } if down(0x1B) { b |= 0x2000; }
    if down(0x0D) { b |= 0x0010; }
    let lx = (if down(0x44) { 32767 } else { 0 }) - (if down(0x41) { 32767 } else { 0 });
    let ly = (if down(0x57) { 32767 } else { 0 }) - (if down(0x53) { 32767 } else { 0 });
    (b, 0, 0, lx, ly, 0, 0)
}

fn write_gamepad(cpu: &mut Cpu, p: u64) {
    let (b, lt, rt, lx, ly, rx, ry) = pad_or_fallback(cpu);
    cpu.mem.w32(p, (b & 0xFFFF) | ((lt & 0xFF) << 16) | ((rt & 0xFF) << 24));
    cpu.mem.w32(p + 4, ((lx as i16) as u16 as u32) | (((ly as i16) as u16 as u32) << 16));
    cpu.mem.w32(p + 8, ((rx as i16) as u16 as u32) | (((ry as i16) as u16 as u32) << 16));
}

pub fn xinput_getstate(cpu: &mut Cpu) -> u64 {
    refresh(cpu);
    let idx = crate::win32::arg(cpu, 0);
    let p = crate::win32::arg(cpu, 1);
    if idx != 0 { return ERROR_DEVICE_NOT_CONNECTED; }
    if p != 0 {
        cpu.mem.w32(p, cpu.input.pad_packet);
        write_gamepad(cpu, p + 4);
    }
    0
}
pub fn xinput_setstate(cpu: &mut Cpu) -> u64 {
    let idx = crate::win32::arg(cpu, 0);
    if idx != 0 { return ERROR_DEVICE_NOT_CONNECTED; }
    0 // vibration accepted; no host rumble device
}
pub fn xinput_getcapabilities(cpu: &mut Cpu) -> u64 {
    let idx = crate::win32::arg(cpu, 0);
    let p = crate::win32::arg(cpu, 2);
    if idx != 0 { return ERROR_DEVICE_NOT_CONNECTED; }
    if p != 0 {
        cpu.mem.w32(p, 0x01 | (0x01 << 8)); // Type=GAMEPAD, SubType=GAMEPAD
        cpu.mem.w32(p + 2, 0);              // Flags
        write_gamepad(cpu, p + 4);
        cpu.mem.w32(p + 16, 0xFFFF | (0xFFFF << 16)); // vibration motors
    }
    0
}
pub fn xinput_enable(_cpu: &mut Cpu) -> u64 { 0 }

// ---- user32 input ----
pub fn getkeystate(cpu: &mut Cpu) -> u64 {
    refresh(cpu);
    let vk = (crate::win32::arg(cpu, 0) & 0xFF) as usize;
    if cpu.input.vk[vk] & 0x80 != 0 { 0x8000 } else { 0 }
}
pub fn getkeyboardstate(cpu: &mut Cpu) -> u64 {
    refresh(cpu);
    let p = crate::win32::arg(cpu, 0);
    if p != 0 { for i in 0..256 { cpu.mem.w32(p + i as u64, cpu.input.vk[i] as u32); } }
    1
}
pub fn getcursorpos(cpu: &mut Cpu) -> u64 {
    refresh(cpu);
    let p = crate::win32::arg(cpu, 0);
    if p != 0 { cpu.mem.w32(p, cpu.input.mouse_x as u32); cpu.mem.w32(p + 4, cpu.input.mouse_y as u32); }
    1
}
pub fn setcursorpos(cpu: &mut Cpu) -> u64 {
    let x = crate::win32::arg(cpu, 0) as i32;
    let y = crate::win32::arg(cpu, 1) as i32;
    cpu.input.mouse_x = x; cpu.input.mouse_y = y;
    if let Some(d) = &cpu.display { let mut s = d.lock().unwrap(); s.mouse_x = x; s.mouse_y = y; }
    1
}
pub fn clipcursor(cpu: &mut Cpu) -> u64 {
    let p = crate::win32::arg(cpu, 0);
    if p == 0 { cpu.input.clip = None; }
    else {
        let l = cpu.mem.r32(p) as i32; let t = cpu.mem.r32(p + 4) as i32;
        let r = cpu.mem.r32(p + 8) as i32; let b = cpu.mem.r32(p + 12) as i32;
        cpu.input.clip = Some((l, t, r, b));
    }
    1
}
pub fn getclipcursor(cpu: &mut Cpu) -> u64 {
    let p = crate::win32::arg(cpu, 0);
    if p != 0 {
        let (l, t, r, b) = cpu.input.clip.unwrap_or((0, 0, cpu.screen_w as i32, cpu.screen_h as i32));
        cpu.mem.w32(p, l as u32); cpu.mem.w32(p + 4, t as u32);
        cpu.mem.w32(p + 8, r as u32); cpu.mem.w32(p + 12, b as u32);
    }
    1
}
pub fn mapvirtualkey(cpu: &mut Cpu) -> u64 {
    let code = crate::win32::arg(cpu, 0) as u32;
    let typ = crate::win32::arg(cpu, 1) as u32;
    match typ {
        0 => vk_to_dik(code) as u64,                 // VK -> scan code
        2 => { if code >= 0x41 && code <= 0x5A { (code + 32) as u64 } else { code as u64 } } // VK -> char (lower)
        _ => 0,
    }
}
pub fn setcapture(cpu: &mut Cpu) -> u64 {
    let h = crate::win32::arg(cpu, 0);
    let prev = cpu.input.capture;
    cpu.input.capture = h;
    prev
}
pub fn releasecapture(cpu: &mut Cpu) -> u64 { cpu.input.capture = 0; 1 }
pub fn getcapture(cpu: &mut Cpu) -> u64 { cpu.input.capture }
pub fn getdoubleclicktime(_cpu: &mut Cpu) -> u64 { 500 }
pub fn vkkeyscan(cpu: &mut Cpu) -> u64 {
    let ch = (crate::win32::arg(cpu, 0) & 0xFF) as u32;
    let vk = if ch >= 0x61 && ch <= 0x7A { ch - 32 } else { ch };
    vk as u64
}
pub fn getkeyboardlayout(_cpu: &mut Cpu) -> u64 { 0x0409_0409 }

pub fn registerrawinputdevices(cpu: &mut Cpu) -> u64 {
    let p = crate::win32::arg(cpu, 0);
    let n = crate::win32::arg(cpu, 1) as u32;
    let sz = crate::win32::arg(cpu, 2) as u32;
    let stride = if sz >= 16 { sz as u64 } else if cpu.mode == 32 { 12 } else { 16 };
    let mut flags = 0u32;
    for i in 0..n {
        let d = p + i as u64 * stride;
        let page = cpu.mem.load16(d) as u32;
        let usage = cpu.mem.load16(d + 2) as u32;
        if page == 1 && usage == 6 { flags |= 1; }       // keyboard
        if page == 1 && usage == 2 { flags |= 2; }       // mouse
    }
    cpu.input.raw_flags |= flags;
    1
}
pub fn getrawinputdata(cpu: &mut Cpu) -> u64 {
    refresh(cpu);
    let cmd = crate::win32::arg(cpu, 1) as u32;
    let p = crate::win32::arg(cpu, 2);
    let size_ptr = crate::win32::arg(cpu, 3);
    if p == 0 {
        // size query: header + max(keyboard,mouse) payload
        let total = if cpu.mode == 32 { 16 + 24 } else { 24 + 24 };
        if size_ptr != 0 { cpu.mem.w32(size_ptr, total); }
        return 0;
    }
    // fill a RAWINPUT for the most recent mouse state (type RIM_TYPEMOUSE=0)
    let hdr = if cpu.mode == 32 { 16u64 } else { 24 };
    cpu.mem.w32(p, 0);                                  // dwType = mouse
    cpu.mem.w32(p + 4, (hdr + 24) as u32);              // dwSize
    wptr(cpu, p + 8, 0);                                // hDevice
    wptr(cpu, p + (if cpu.mode == 32 { 12 } else { 16 }), 0); // wParam
    let d = p + hdr;
    cpu.mem.w32(d, 0);                                  // usFlags / usButtonFlags
    let bf = mouse_button_flags(cpu.input.mouse_buttons);
    cpu.mem.w32(d, (bf as u32) << 16);
    cpu.mem.w32(d + 4, 0);                              // ulRawButtons
    cpu.mem.w32(d + 8, cpu.input.mouse_x as u32);       // lLastX
    cpu.mem.w32(d + 12, cpu.input.mouse_y as u32);      // lLastY
    cpu.mem.w32(d + 16, 0);
    let total = (hdr + 24) as u32;
    if size_ptr != 0 { cpu.mem.w32(size_ptr, total); }
    if cmd == 0x1000_0005 { return hdr as u64; }        // RID_HEADER
    total as u64
}
fn mouse_button_flags(b: u32) -> u16 {
    let mut f = 0u16;
    if b & 1 != 0 { f |= 0x0001; } // LEFT_DOWN (approx; edge tracking omitted)
    if b & 2 != 0 { f |= 0x0004; } // RIGHT_DOWN
    if b & 4 != 0 { f |= 0x0010; } // MIDDLE_DOWN
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Cpu;
    use crate::memory::GuestMemory;

    fn tcpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        c.r[crate::cpu::RSP] = 0x80000;
        crate::win32::register_builtins(&mut c);
        c
    }
    fn comi(c: &mut Cpu, kind: u32, m: u32, this: u64, args: &[u64]) -> u64 {
        let sp = c.r[crate::cpu::RSP];
        c.mem.w32(sp + 4, this as u32);
        for (i, a) in args.iter().enumerate() { c.mem.w32(sp + 8 + i as u64 * 4, *a as u32); }
        dispatch_comi(c, COMI_BASE + kind * COMI_STRIDE + m)
    }

    #[test]
    fn dinput_keyboard_state() {
        let mut c = tcpu();
        c.input.vk[0x41] = 0x80; // 'A' pressed
        c.input.vk[0x20] = 0x80; // space
        let di = make_comi(&mut c, K_DI8, 0);
        // GUID_SysKeyboard
        let g = galloc(&mut c, 16);
        c.mem.w32(g, GUID_SYSKEYBOARD);
        c.mem.map(0x5000, 0x2000);
        let r = comi(&mut c, K_DI8, 3, di, &[g, 0x5000, 0]);
        assert_eq!(r, DI_OK);
        let dev = c.mem.load32(0x5000) as u64;
        comi(&mut c, K_DIDEV, 7, dev, &[]); // Acquire
        let buf = 0x5200;
        let r = comi(&mut c, K_DIDEV, 9, dev, &[256, buf]);
        assert_eq!(r, DI_OK);
        assert_eq!(c.mem.load8(buf + 0x1E), 0x80); // DIK_A
        assert_eq!(c.mem.load8(buf + 0x39), 0x80); // DIK_SPACE
        assert_eq!(c.mem.load8(buf + 0x11), 0);    // DIK_W not pressed
    }

    #[test]
    fn dinput_mouse_delta_buttons() {
        let mut c = tcpu();
        c.input.mouse_x = 50; c.input.mouse_y = 30; c.input.mouse_buttons = 1;
        let di = make_comi(&mut c, K_DI8, 0);
        let g = galloc(&mut c, 16);
        c.mem.w32(g, GUID_SYSMOUSE);
        c.mem.map(0x5000, 0x2000);
        comi(&mut c, K_DI8, 3, di, &[g, 0x5000, 0]);
        let dev = c.mem.load32(0x5000) as u64;
        let buf = 0x5200;
        comi(&mut c, K_DIDEV, 9, dev, &[16, buf]);
        assert_eq!(c.mem.load32(buf) as i32, 50);  // dx from 0
        assert_eq!(c.mem.load32(buf + 4) as i32, 30);
        assert_eq!(c.mem.load8(buf + 12), 0x80);   // left button
        // second read: no movement -> zero delta
        comi(&mut c, K_DIDEV, 9, dev, &[16, buf]);
        assert_eq!(c.mem.load32(buf) as i32, 0);
    }

    #[test]
    fn xinput_state_and_fallback() {
        let mut c = tcpu();
        c.mem.map(0x5000, 0x1000);
        c.r[crate::cpu::RSP] = 0x80000;
        // connected pad with A button + left stick
        c.input.pad_connected = true;
        c.input.pad_buttons = 0x1000;
        c.input.pad_lx = 12345; c.input.pad_ly = -100;
        c.mem.w32(c.r[crate::cpu::RSP] + 4, 0);       // idx
        c.mem.w32(c.r[crate::cpu::RSP] + 8, 0x5000);  // state
        assert_eq!(xinput_getstate(&mut c), 0);
        assert_eq!(c.mem.load16(0x5004), 0x1000);     // wButtons A
        assert_eq!(c.mem.load16(0x5008) as i16, 12345); // LX
        assert_eq!(c.mem.load16(0x500A) as i16, -100);  // LY
        // index 1 not connected
        c.mem.w32(c.r[crate::cpu::RSP] + 4, 1);
        assert_eq!(xinput_getstate(&mut c), ERROR_DEVICE_NOT_CONNECTED);
        // keyboard fallback: 'W' -> LY positive
        c.input.pad_connected = false;
        c.input.vk[0x57] = 0x80;
        c.mem.w32(c.r[crate::cpu::RSP] + 4, 0);
        xinput_getstate(&mut c);
        assert_eq!(c.mem.load16(0x500A) as i16, 32767);
    }

    #[test]
    fn user32_key_cursor_capture() {
        let mut c = tcpu();
        c.input.vk[0x41] = 0x80;
        c.input.mouse_x = 123; c.input.mouse_y = 45;
        let sp = c.r[crate::cpu::RSP];
        c.mem.map(0x5000, 0x1000);
        // GetKeyState('A')
        c.mem.w32(sp + 4, 0x41);
        assert_eq!(getkeystate(&mut c), 0x8000);
        // GetCursorPos
        c.mem.w32(sp + 4, 0x5000);
        getcursorpos(&mut c);
        assert_eq!(c.mem.load32(0x5000), 123);
        assert_eq!(c.mem.load32(0x5004), 45);
        // SetCapture / GetCapture / ReleaseCapture
        c.mem.w32(sp + 4, 0x77);
        setcapture(&mut c);
        assert_eq!(getcapture(&mut c), 0x77);
        releasecapture(&mut c);
        assert_eq!(getcapture(&mut c), 0);
        // ClipCursor roundtrip
        c.mem.w32(0x5010, 1); c.mem.w32(0x5014, 2); c.mem.w32(0x5018, 3); c.mem.w32(0x501C, 4);
        c.mem.w32(sp + 4, 0x5010);
        clipcursor(&mut c);
        c.mem.w32(sp + 4, 0x5020);
        getclipcursor(&mut c);
        assert_eq!(c.mem.load32(0x5020), 1);
        assert_eq!(c.mem.load32(0x502C), 4);
    }

    #[test]
    fn vk_to_dik_table() {
        assert_eq!(vk_to_dik(0x1B), 0x01);
        assert_eq!(vk_to_dik(0x41), 0x1E);
        assert_eq!(vk_to_dik(0x57), 0x11);
        assert_eq!(vk_to_dik(0x25), 0xCB);
        assert_eq!(vk_to_dik(0x20), 0x39);
    }
}
