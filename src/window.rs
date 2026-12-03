//! Win32 windowing + message loop (user32) — the heart of every GUI program.
//!
//! Windows are host-side records {class, wndproc, rect, style}; messages live
//! in a queue. DispatchMessage/SendMessage call the guest WndProc through
//! Cpu::call_guest (a nested interpreter loop), so real Win32 programs with
//! RegisterClassEx -> CreateWindowEx -> GetMessage/DispatchMessage loops run.
//! Keyboard input from the live display is translated into WM_KEYDOWN/UP/CHAR.

use crate::cpu::Cpu;
use crate::sched::{ThreadState, WaitKind};
use crate::win32::*;

pub const WM_DESTROY: u32 = 0x0002;
pub const WM_PAINT: u32 = 0x000F;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_QUIT: u32 = 0x0012;
pub const WM_ERASEBKGND: u32 = 0x0014;
pub const WM_NCCREATE: u32 = 0x0081;
pub const WM_NCDESTROY: u32 = 0x0082;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_CREATE: u32 = 0x0001;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_INPUT: u32 = 0x00FF;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;

#[derive(Clone)]
pub struct Window {
    pub hwnd: u64,
    pub class: String,
    pub proc: u64,
    pub style: u32,
    pub exstyle: u32,
    pub x: i32, pub y: i32, pub w: i32, pub h: i32,
    pub text: String,
    pub visible: bool,
    pub userdata: u64,
    pub hinstance: u64,
    pub paint_bmp: u64,
    pub paint_dc: u64,
    pub enabled: bool,
    pub parent: u64,
}

#[derive(Clone)]
pub struct WinClass {
    pub name: String,
    pub proc: u64,
    pub style: u32,
    pub hinstance: u64,
}

#[derive(Clone)]
pub struct Msg { pub hwnd: u64, pub msg: u32, pub wparam: u64, pub lparam: u64 }

fn arg(cpu: &Cpu, n: u64) -> u64 {
    // Reuse the win32 argument convention via a tiny local copy (arg is private there).
    if cpu.mode == 32 {
        cpu.mem.r32(cpu.r[crate::cpu::RSP].wrapping_add(4 + n * 4)) as u64
    } else {
        match n {
            0 => cpu.r[crate::cpu::RCX], 1 => cpu.r[crate::cpu::RDX],
            2 => cpu.r[8], 3 => cpu.r[9],
            _ => cpu.mem.r64(cpu.r[crate::cpu::RSP].wrapping_add(40 + (n - 4) * 8)),
        }
    }
}

/// Translate live-display input edges into window messages: full keyboard
/// (WM_KEYDOWN/UP/CHAR), mouse (move/buttons/wheel) and WM_INPUT when the
/// guest registered RawInput. Reads the same snapshot the input APIs use.
pub fn pump_input(cpu: &mut Cpu) {
    if cpu.display.is_none() { return; }
    crate::input::refresh(cpu);
    let hwnd = cpu.windows.values().find(|w| w.visible).map(|w| w.hwnd).unwrap_or(0);
    if hwnd == 0 { return; }
    // keyboard edges (all 256 VKs)
    let vk = cpu.input.vk;
    for k in 0..256usize {
        let now = vk[k] & 0x80;
        let prev = cpu.input.prev_vk[k] & 0x80;
        if now != prev {
            let down = now != 0;
            let alt = vk[0x12] & 0x80 != 0;
            let msg = if down { if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN } }
                      else { if alt { WM_SYSKEYUP } else { WM_KEYUP } };
            cpu.msgq.push(Msg { hwnd, msg, wparam: k as u64, lparam: 0 });
            if down && !alt {
                let ch = if k >= 0x41 && k <= 0x5A { k + 32 }
                         else if k >= 0x30 && k <= 0x39 { k }
                         else if k == 0x20 { 0x20 } else { 0 };
                if ch != 0 { cpu.msgq.push(Msg { hwnd, msg: WM_CHAR, wparam: ch as u64, lparam: 0 }); }
            }
            if cpu.input.raw_flags & 1 != 0 {
                cpu.msgq.push(Msg { hwnd, msg: WM_INPUT, wparam: 0, lparam: 1 });
            }
        }
        cpu.input.prev_vk[k] = vk[k];
    }
    // mouse move
    if cpu.input.mouse_x != cpu.input.prev_mx || cpu.input.mouse_y != cpu.input.prev_my {
        let lp = (((cpu.input.mouse_y as u32) & 0xFFFF) << 16) | ((cpu.input.mouse_x as u32) & 0xFFFF);
        cpu.msgq.push(Msg { hwnd, msg: WM_MOUSEMOVE, wparam: cpu.input.mouse_buttons as u64, lparam: lp as u64 });
        cpu.input.prev_mx = cpu.input.mouse_x;
        cpu.input.prev_my = cpu.input.mouse_y;
        if cpu.input.raw_flags & 2 != 0 {
            cpu.msgq.push(Msg { hwnd, msg: WM_INPUT, wparam: 0, lparam: 2 });
        }
    }
    // mouse button edges
    let mb = cpu.input.mouse_buttons;
    let changed = mb ^ cpu.input.prev_mbtn;
    if changed != 0 {
        let lp = (((cpu.input.mouse_y as u32) & 0xFFFF) << 16) | ((cpu.input.mouse_x as u32) & 0xFFFF);
        let pairs: [(u32, u32, u32); 3] = [
            (1, WM_LBUTTONDOWN, WM_LBUTTONUP),
            (2, WM_RBUTTONDOWN, WM_RBUTTONUP),
            (4, WM_MBUTTONDOWN, WM_MBUTTONUP),
        ];
        for &(bit, dn, up) in pairs.iter() {
            if changed & bit != 0 {
                cpu.msgq.push(Msg { hwnd, msg: if mb & bit != 0 { dn } else { up }, wparam: mb as u64, lparam: lp as u64 });
            }
        }
        cpu.input.prev_mbtn = mb;
    }
    // wheel
    if cpu.input.wheel != cpu.input.prev_wheel {
        let delta = cpu.input.wheel - cpu.input.prev_wheel;
        cpu.input.prev_wheel = cpu.input.wheel;
        let wp = ((delta as u32) << 16) | (mb & 0xFFFF);
        let lp = (((cpu.input.mouse_y as u32) & 0xFFFF) << 16) | ((cpu.input.mouse_x as u32) & 0xFFFF);
        cpu.msgq.push(Msg { hwnd, msg: WM_MOUSEWHEEL, wparam: wp as u64, lparam: lp as u64 });
    }
}

fn write_msg(cpu: &mut Cpu, ptr: u64, m: &Msg) {
    if ptr == 0 { return; }
    if cpu.mode == 32 {
        cpu.mem.w32(ptr + 0, m.hwnd as u32);
        cpu.mem.w32(ptr + 4, m.msg);
        cpu.mem.w32(ptr + 8, m.wparam as u32);
        cpu.mem.w32(ptr + 12, m.lparam as u32);
        cpu.mem.w32(ptr + 16, (crate::sched::now_ns() / 1_000_000) as u32);
        cpu.mem.w32(ptr + 20, 0); cpu.mem.w32(ptr + 24, 0);
    } else {
        cpu.mem.w64(ptr + 0, m.hwnd);
        cpu.mem.w32(ptr + 8, m.msg);
        cpu.mem.w64(ptr + 16, m.wparam);
        cpu.mem.w64(ptr + 24, m.lparam);
        cpu.mem.w32(ptr + 32, (crate::sched::now_ns() / 1_000_000) as u32);
        cpu.mem.w32(ptr + 36, 0); cpu.mem.w32(ptr + 40, 0);
    }
}

fn read_msg(cpu: &Cpu, ptr: u64) -> Msg {
    if cpu.mode == 32 {
        Msg { hwnd: cpu.mem.r32(ptr) as u64, msg: cpu.mem.r32(ptr + 4),
              wparam: cpu.mem.r32(ptr + 8) as u64, lparam: cpu.mem.r32(ptr + 12) as u64 }
    } else {
        Msg { hwnd: cpu.mem.r64(ptr), msg: cpu.mem.r32(ptr + 8),
              wparam: cpu.mem.r64(ptr + 16), lparam: cpu.mem.r64(ptr + 24) }
    }
}

/// Find + optionally remove a matching message; write it to the guest MSG.
/// Returns Some(0) for WM_QUIT, Some(1) otherwise, None when the queue is empty.
pub fn msg_deliver(cpu: &mut Cpu, ptr: u64, hwnd: u64, min: u32, max: u32, remove: bool) -> Option<u64> {
    pump_input(cpu);
    let pos = cpu.msgq.iter().position(|m| {
        m.msg == WM_QUIT
            || ((hwnd == 0 || m.hwnd == hwnd)
                && ((min == 0 && max == 0) || (m.msg >= min && m.msg <= max)))
    });
    let pos = match pos { Some(p) => p, None => return None };
    let m = if remove { cpu.msgq.remove(pos) } else { cpu.msgq[pos].clone() };
    write_msg(cpu, ptr, &m);
    Some(if m.msg == WM_QUIT { 0 } else { 1 })
}

fn destroy_window(cpu: &mut Cpu, hwnd: u64) {
    let proc = match cpu.windows.get(&hwnd) { Some(w) => w.proc, None => return };
    cpu.windows.remove(&hwnd);
    if proc != 0 {
        let _ = cpu.call_guest(proc, &[hwnd, WM_DESTROY as u64, 0, 0]);
        let _ = cpu.call_guest(proc, &[hwnd, WM_NCDESTROY as u64, 0, 0]);
    }
}

fn resolve_class(cpu: &Cpu, val: u64, wide: bool) -> String {
    // Global atoms live in 0xC000..0xFFFF; anything else is a string pointer
    // (guest pointers can legitimately sit below 0x10000).
    if val >= 0xC000 && val <= 0xFFFF {
        cpu.class_atoms.get(&val).cloned().unwrap_or_default()
    } else {
        read_guest_str(cpu, val, wide)
    }
}

fn create_window(cpu: &mut Cpu, wide: bool) -> u64 {
    let exstyle = arg(cpu, 0) as u32;
    let class = resolve_class(cpu, arg(cpu, 1), wide);
    let name = read_guest_str(cpu, arg(cpu, 2), wide);
    let style = arg(cpu, 3) as u32;
    let mut x = arg(cpu, 4) as u32 as i32;
    let mut y = arg(cpu, 5) as u32 as i32;
    let mut w = arg(cpu, 6) as u32 as i32;
    let mut h = arg(cpu, 7) as u32 as i32;
    let parent = arg(cpu, 8);
    let menu = arg(cpu, 9);
    let inst = arg(cpu, 10);
    let param = arg(cpu, 11);
    if x as u32 == 0x8000_0000 { x = 0; y = 0; }       // CW_USEDEFAULT
    if w as u32 == 0x8000_0000 || w <= 0 { w = 640; }
    if h as u32 == 0x8000_0000 || h <= 0 { h = 480; }
    let cls = match cpu.classes.get(&class) { Some(c) => c.clone(), None => { cpu.last_error = 1407; return 0; } };
    let hwnd = cpu.next_hwnd; cpu.next_hwnd += 1;
    let win = Window {
        hwnd, class: class.clone(), proc: cls.proc, style, exstyle,
        x, y, w, h, text: name, visible: false, userdata: 0, hinstance: inst,
        paint_bmp: 0, paint_dc: 0, enabled: true, parent,
    };
    cpu.windows.insert(hwnd, win);
    // CREATESTRUCTA on a scratch page, then WM_CREATE to the guest WndProc.
    let cs = cpu.alloc_brk;
    cpu.mem.map(cs, 0x1000);
    cpu.alloc_brk = cs.wrapping_add(0x1000);
    if cpu.mode == 32 {
        cpu.mem.w32(cs + 0, param as u32); cpu.mem.w32(cs + 4, inst as u32);
        cpu.mem.w32(cs + 8, menu as u32);  cpu.mem.w32(cs + 12, parent as u32);
        cpu.mem.w32(cs + 16, h as u32);    cpu.mem.w32(cs + 20, w as u32);
        cpu.mem.w32(cs + 24, y as u32);    cpu.mem.w32(cs + 28, x as u32);
        cpu.mem.w32(cs + 32, style);
    } else {
        cpu.mem.w64(cs + 0, param); cpu.mem.w64(cs + 8, inst);
        cpu.mem.w64(cs + 16, menu); cpu.mem.w64(cs + 24, parent);
        cpu.mem.w32(cs + 32, h as u32); cpu.mem.w32(cs + 36, w as u32);
        cpu.mem.w32(cs + 40, y as u32); cpu.mem.w32(cs + 44, x as u32);
        cpu.mem.w32(cs + 48, style);
    }
    if cls.proc != 0 {
        let lparam = if cpu.mode == 32 { cs as u64 } else { cs };
        let r = cpu.call_guest(cls.proc, &[hwnd, WM_CREATE as u64, 0, lparam]).unwrap_or(0);
        if r as u32 == 0xFFFF_FFFF { cpu.windows.remove(&hwnd); return 0; } // -1: fail
    }
    hwnd
}

fn register_class(cpu: &mut Cpu, wide: bool) -> u64 {
    let p = arg(cpu, 0);
    let (proc, name_ptr, style, inst) = if cpu.mode == 32 {
        (cpu.mem.r32(p + 8) as u64, cpu.mem.r32(p + 40) as u64, cpu.mem.r32(p + 4), cpu.mem.r32(p + 20) as u64)
    } else {
        (cpu.mem.r64(p + 8), cpu.mem.r64(p + 64), cpu.mem.r32(p + 4), cpu.mem.r64(p + 24))
    };
    let name = read_guest_str(cpu, name_ptr, wide);
    if name.is_empty() { cpu.last_error = 1407; return 0; }
    let atom = cpu.next_atom; cpu.next_atom += 1;
    cpu.classes.insert(name.clone(), WinClass { name: name.clone(), proc, style, hinstance: inst });
    cpu.class_atoms.insert(atom, name);
    atom
}

/// Lazily create a 32bpp DIB + DC backing a window's client area (stage 8).
/// Returns the hdc; GDI calls on it draw into the window bitmap.
fn window_dc(cpu: &mut Cpu, hwnd: u64) -> u64 {
    let (w, h, existing) = match cpu.windows.get(&hwnd) {
        Some(win) => (win.w.max(1) as u32, win.h.max(1) as u32, win.paint_dc),
        None => return 0,
    };
    if existing != 0 { return existing; }
    let pitch = w * 4;
    let addr = crate::gdi::galloc(cpu, (w as u64) * (h as u64) * 4);
    // fill white background
    let white = vec![0xFFu8; (w as usize) * (h as usize) * 4];
    cpu.mem.write(addr, &white);
    let hb = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
    cpu.gfx.bmps.insert(hb, crate::gdi::Bitmap { w, h, bpp: 32, pitch, addr,
        masks: (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000), palette: 0 });
    let hdc = cpu.gfx.next_gdi; cpu.gfx.next_gdi += 1;
    cpu.gfx.dcs.insert(hdc, crate::gdi::Dc { bmp: hb, text_color: 0xFF00_0000,
        bk_color: 0x00FF_FFFF, brush: 0, bk_mode: 2, font: 0, align: 0, cur_x: 0, cur_y: 0, pen: 0 });
    if let Some(win) = cpu.windows.get_mut(&hwnd) { win.paint_bmp = hb; win.paint_dc = hdc; }
    hdc
}

/// Blit a window's bitmap to the live display at its position (stage 8).
/// Initializes the display to the window size on first present so a pure GDI
/// app (no DirectDraw) still shows its window.
fn present_window(cpu: &mut Cpu, hwnd: u64) {
    if cpu.display.is_none() { return; }
    let (x, y, w, h, addr, pitch) = match cpu.windows.get(&hwnd) {
        Some(win) if win.paint_bmp != 0 => {
            match cpu.gfx.bmps.get(&win.paint_bmp) {
                Some(b) => (win.x, win.y, b.w, b.h, b.addr, b.pitch),
                None => return,
            }
        }
        _ => return,
    };
    let pixels = cpu.mem.read(addr, (pitch as usize) * (h as usize));
    let mut d = cpu.display.as_ref().unwrap().lock().unwrap();
    if d.width == 0 { d.init(w, h); }
    let (dw, dh) = (d.width, d.height);
    if dw == w && dh == h && x == 0 && y == 0 {
        d.present(&pixels);
    } else {
        let mut fb = d.fb.clone();
        for row in 0..h {
            let dy = y + row as i32;
            if dy < 0 || dy as u32 >= dh { continue; }
            for col in 0..w {
                let dx = x + col as i32;
                if dx < 0 || dx as u32 >= dw { continue; }
                let si = (row as usize) * (pitch as usize) + (col as usize) * 4;
                let di = (dy as usize) * (dw as usize) * 4 + (dx as usize) * 4;
                if si + 4 <= pixels.len() && di + 4 <= fb.len() {
                    fb[di..di + 4].copy_from_slice(&pixels[si..si + 4]);
                }
            }
        }
        d.present(&fb);
    }
}

/// Dispatch a user32 thunk. Called from win32::dispatch_thunk for id >= 82.
pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_REGISTERCLASSEXA => register_class(cpu, false),
        TH_REGISTERCLASSEXW => register_class(cpu, true),
        TH_CREATEWINDOWEXA => create_window(cpu, false),
        TH_CREATEWINDOWEXW => create_window(cpu, true),
        TH_DEFWINDOWPROCA | TH_DEFWINDOWPROCW => {
            let hwnd = arg(cpu, 0); let msg = arg(cpu, 1) as u32;
            match msg {
                WM_CLOSE => { destroy_window(cpu, hwnd); 0 }
                WM_NCCREATE | WM_ERASEBKGND => 1,
                _ => 0,
            }
        }
        TH_DESTROYWINDOW => { destroy_window(cpu, arg(cpu, 0)); 1 }
        TH_SHOWWINDOW => {
            let hwnd = arg(cpu, 0); let cmd = arg(cpu, 1);
            let prev = match cpu.windows.get_mut(&hwnd) {
                Some(w) => { let p = w.visible; w.visible = cmd != 0; p }
                None => false,
            };
            if cmd != 0 { cpu.msgq.push(Msg { hwnd, msg: WM_PAINT, wparam: 0, lparam: 0 }); }
            if prev { 1 } else { 0 }
        }
        TH_UPDATEWINDOW => {
            let hwnd = arg(cpu, 0);
            let proc = cpu.windows.get(&hwnd).map(|w| w.proc).unwrap_or(0);
            if proc != 0 { let _ = cpu.call_guest(proc, &[hwnd, WM_PAINT as u64, 0, 0]); }
            1
        }
        TH_GETMESSAGEA | TH_GETMESSAGEW => {
            let ptr = arg(cpu, 0); let hwnd = arg(cpu, 1);
            let min = arg(cpu, 2) as u32; let max = arg(cpu, 3) as u32;
            if let Some(res) = msg_deliver(cpu, ptr, hwnd, min, max, true) { return res; }
            if cpu.in_callback > 0 { return 0; }
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            cpu.threads[i].wait = WaitKind::Msg { ptr, hwnd, min, max };
            cpu.threads[i].state = ThreadState::Blocked;
            0 // result written on wake
        }
        TH_PEEKMESSAGEA | TH_PEEKMESSAGEW => {
            let ptr = arg(cpu, 0); let hwnd = arg(cpu, 1);
            let min = arg(cpu, 2) as u32; let max = arg(cpu, 3) as u32;
            let remove = arg(cpu, 4) & 1 != 0;
            match msg_deliver(cpu, ptr, hwnd, min, max, remove) { Some(_) => 1, None => 0 }
        }
        TH_TRANSLATEMESSAGE => 0, // WM_CHAR already synthesized by pump_input
        TH_DISPATCHMESSAGEA | TH_DISPATCHMESSAGEW => {
            let m = read_msg(cpu, arg(cpu, 0));
            let proc = cpu.windows.get(&m.hwnd).map(|w| w.proc).unwrap_or(0);
            if proc == 0 { return 0; }
            cpu.call_guest(proc, &[m.hwnd, m.msg as u64, m.wparam, m.lparam]).unwrap_or(0)
        }
        TH_POSTQUITMESSAGE => {
            cpu.msgq.push(Msg { hwnd: 0, msg: WM_QUIT, wparam: arg(cpu, 0), lparam: 0 });
            0
        }
        TH_POSTMESSAGEA => {
            cpu.msgq.push(Msg { hwnd: arg(cpu, 0), msg: arg(cpu, 1) as u32, wparam: arg(cpu, 2), lparam: arg(cpu, 3) });
            1
        }
        TH_SENDMESSAGEA => {
            let hwnd = arg(cpu, 0); let msg = arg(cpu, 1);
            let proc = cpu.windows.get(&hwnd).map(|w| w.proc).unwrap_or(0);
            if proc == 0 { return 0; }
            cpu.call_guest(proc, &[hwnd, msg, arg(cpu, 2), arg(cpu, 3)]).unwrap_or(0)
        }
        TH_GETCLIENTRECT => {
            let hwnd = arg(cpu, 0); let r = arg(cpu, 1);
            if let Some(w) = cpu.windows.get(&hwnd) {
                if r != 0 {
                    cpu.mem.w32(r, 0); cpu.mem.w32(r + 4, 0);
                    cpu.mem.w32(r + 8, w.w as u32); cpu.mem.w32(r + 12, w.h as u32);
                }
                1
            } else { 0 }
        }
        TH_GETWINDOWRECT => {
            let hwnd = arg(cpu, 0); let r = arg(cpu, 1);
            if let Some(w) = cpu.windows.get(&hwnd) {
                if r != 0 {
                    cpu.mem.w32(r, w.x as u32); cpu.mem.w32(r + 4, w.y as u32);
                    cpu.mem.w32(r + 8, (w.x + w.w) as u32); cpu.mem.w32(r + 12, (w.y + w.h) as u32);
                }
                1
            } else { 0 }
        }
        TH_SETWINDOWPOS => {
            let hwnd = arg(cpu, 0);
            let x = arg(cpu, 2) as u32 as i32; let y = arg(cpu, 3) as u32 as i32;
            let cx = arg(cpu, 4) as u32 as i32; let cy = arg(cpu, 5) as u32 as i32;
            let flags = arg(cpu, 6);
            if let Some(w) = cpu.windows.get_mut(&hwnd) {
                if flags & 2 == 0 { w.x = x; w.y = y; }   // SWP_NOMOVE
                if flags & 1 == 0 { w.w = cx; w.h = cy; } // SWP_NOSIZE
            }
            1
        }
        TH_MOVEWINDOW => {
            let hwnd = arg(cpu, 0);
            if let Some(w) = cpu.windows.get_mut(&hwnd) {
                w.x = arg(cpu, 1) as u32 as i32; w.y = arg(cpu, 2) as u32 as i32;
                w.w = arg(cpu, 3) as u32 as i32; w.h = arg(cpu, 4) as u32 as i32;
            }
            1
        }
        TH_GETSYSTEMMETRICS => {
            match arg(cpu, 0) {
                0 => cpu.screen_w as u64,   // SM_CXSCREEN
                1 => cpu.screen_h as u64,   // SM_CYSCREEN
                4 => 24,                    // SM_CYCAPTION
                32 | 33 => 8,               // SM_CXFRAME / SM_CYFRAME
                _ => 0,
            }
        }
        TH_SETWINDOWLONGA => {
            let hwnd = arg(cpu, 0); let idx = arg(cpu, 1) as u32 as i32; let val = arg(cpu, 2);
            let old = match cpu.windows.get_mut(&hwnd) {
                Some(w) => match idx {
                    -16 => { let o = w.style as u64; w.style = val as u32; o }
                    -20 => { let o = w.exstyle as u64; w.exstyle = val as u32; o }
                    -4 => { let o = w.proc; w.proc = val; o }
                    -21 => { let o = w.userdata; w.userdata = val; o }
                    _ => 0,
                },
                None => 0,
            };
            old
        }
        TH_GETWINDOWLONGA => {
            let hwnd = arg(cpu, 0); let idx = arg(cpu, 1) as u32 as i32;
            match cpu.windows.get(&hwnd) {
                Some(w) => match idx {
                    -16 => w.style as u64, -20 => w.exstyle as u64,
                    -4 => w.proc, -21 => w.userdata, _ => 0,
                },
                None => 0,
            }
        }
        TH_SETWINDOWTEXTA => {
            let hwnd = arg(cpu, 0);
            let text = read_guest_str(cpu, arg(cpu, 1), false);
            if let Some(w) = cpu.windows.get_mut(&hwnd) { w.text = text; }
            1
        }
        TH_GETWINDOWTEXTA => {
            let hwnd = arg(cpu, 0); let buf = arg(cpu, 1); let cap = arg(cpu, 2) as usize;
            match cpu.windows.get(&hwnd) {
                Some(w) => {
                    let b = w.text.as_bytes();
                    let n = b.len().min(cap.saturating_sub(1));
                    if buf != 0 && cap > 0 { cpu.mem.write(buf, &b[..n]); cpu.mem.w8(buf + n as u64, 0); }
                    n as u64
                }
                None => 0,
            }
        }
        TH_LOADICONA => {
            // Stage 9: real RT_GROUP_ICON resources first, stock fallback.
            let hmod = arg(cpu, 0);
            let name = crate::rsrc::ResName::from_param(cpu, arg(cpu, 1), false);
            let h = crate::rsrc::load_icon(cpu, hmod, &name, 32);
            if h != 0 { h } else { 0x1_0000 + (arg(cpu, 1) & 0xFFFF) }
        }
        TH_LOADCURSORA => 0x1_0000 + (arg(cpu, 1) & 0xFFFF),
        TH_SETCURSOR => 0,
        TH_SHOWCURSOR => 0,
        TH_MESSAGEBOXA => {
            let text = read_guest_str(cpu, arg(cpu, 1), false);
            let caption = read_guest_str(cpu, arg(cpu, 2), false);
            cpu.warnings.push(format!("[messagebox] {caption}: {text}"));
            1 // IDOK
        }
        TH_INVALIDATERECT => {
            let hwnd = arg(cpu, 0);
            cpu.msgq.push(Msg { hwnd, msg: WM_PAINT, wparam: 0, lparam: 0 });
            1
        }
        TH_BEGINPAINT => {
            let hwnd = arg(cpu, 0); let ps = arg(cpu, 1);
            let hdc = window_dc(cpu, hwnd);
            let (w, h) = cpu.windows.get(&hwnd).map(|win| (win.w, win.h)).unwrap_or((0, 0));
            if ps != 0 {
                for k in 0..16u64 { cpu.mem.w32(ps + k * 4, 0); }
                cpu.mem.w32(ps + 0, hdc as u32);   // hdc
                cpu.mem.w32(ps + 8, 0);            // rcPaint.left/top
                cpu.mem.w32(ps + 12, 0);
                cpu.mem.w32(ps + 16, w as u32);    // right
                cpu.mem.w32(ps + 20, h as u32);    // bottom
            }
            hdc
        }
        TH_ENDPAINT => { let hwnd = arg(cpu, 0); present_window(cpu, hwnd); 1 }
        TH_GETDC => { let hwnd = arg(cpu, 0); if hwnd == 0 { 1 } else { window_dc(cpu, hwnd) } }
        TH_RELEASEDC => { let hwnd = arg(cpu, 0); present_window(cpu, hwnd); 1 },
        TH_ADJUSTWINDOWRECT => {
            let r = arg(cpu, 0); let style = arg(cpu, 1) as u32;
            if r != 0 {
                let border = if style & 0x4_0000 != 0 { 8 } else { 0 }; // WS_THICKFRAME
                let caption = if style & 0xC0_0000 == 0xC0_0000 { 24 } else { 0 };
                let l = cpu.mem.r32(r) as i32 - border;
                let t = cpu.mem.r32(r + 4) as i32 - border - caption;
                let rr = cpu.mem.r32(r + 8) as i32 + border;
                let b = cpu.mem.r32(r + 12) as i32 + border;
                cpu.mem.w32(r, l as u32); cpu.mem.w32(r + 4, t as u32);
                cpu.mem.w32(r + 8, rr as u32); cpu.mem.w32(r + 12, b as u32);
            }
            1
        }
        TH_CLIENTTOSCREEN | TH_SCREENTOCLIENT => {
            let hwnd = arg(cpu, 0); let pt = arg(cpu, 1);
            if let Some(w) = cpu.windows.get(&hwnd) {
                if pt != 0 {
                    let sign = if id == TH_CLIENTTOSCREEN { 1 } else { -1 };
                    let x = cpu.mem.r32(pt) as i32 + sign * w.x;
                    let y = cpu.mem.r32(pt + 4) as i32 + sign * w.y;
                    cpu.mem.w32(pt, x as u32); cpu.mem.w32(pt + 4, y as u32);
                }
            }
            1
        }
        TH_SETFOREGROUNDWINDOW | TH_SETFOCUS => 1,
        TH_GETFOREGROUNDWINDOW => cpu.windows.values().find(|w| w.visible).map(|w| w.hwnd).unwrap_or(0),
        TH_CHANGEDISPLAYSETTINGSA => 0, // DISP_CHANGE_SUCCESSFUL
        TH_ENUMDISPLAYSETTINGSA => {
            let dm = arg(cpu, 2);
            if dm != 0 {
                cpu.mem.w16(dm + 36, 124);                 // dmSize
                cpu.mem.w32(dm + 40, 0x5C_0000);           // dmFields
                cpu.mem.w32(dm + 104, 32);                 // dmBitsPerPel
                cpu.mem.w32(dm + 108, cpu.screen_w as u32);
                cpu.mem.w32(dm + 112, cpu.screen_h as u32);
                cpu.mem.w32(dm + 120, 60);                 // dmDisplayFrequency
            }
            1
        }
        // ---- stage 8: user32 breadth ----
        TH_SYSTEMPARAMETERSINFOA | TH_SYSTEMPARAMETERSINFOW => {
            let action = arg(cpu, 0) as u32;
            let pv = arg(cpu, 2);
            match action {
                0x0030 => { // SPI_GETWORKAREA -> RECT
                    if pv != 0 { cpu.mem.w32(pv, 0); cpu.mem.w32(pv + 4, 0); cpu.mem.w32(pv + 8, cpu.screen_w as u32); cpu.mem.w32(pv + 12, cpu.screen_h as u32); }
                    1
                }
                0x000A => { // SPI_GETKEYBOARDDELAY
                    if pv != 0 { cpu.mem.w32(pv, 1); } 1
                }
                0x0016 => { // SPI_GETKEYBOARDSPEED
                    if pv != 0 { cpu.mem.w32(pv, 31); } 1
                }
                0x1000 => { // SPI_GETSCREENSAVEACTIVE
                    if pv != 0 { cpu.mem.w32(pv, 0); } 1
                }
                _ => 1,
            }
        }
        TH_GETWINDOWLONGW => {
            let hwnd = arg(cpu, 0); let idx = arg(cpu, 1) as i32;
            match cpu.windows.get(&hwnd) {
                Some(w) => match idx { -4 => w.proc as u32 as u64, -16 => w.style as u64, -20 => w.exstyle as u64, -21 => w.userdata, -8 => w.hinstance, _ => 0 },
                None => 0,
            }
        }
        TH_SETWINDOWLONGW => {
            let hwnd = arg(cpu, 0); let idx = arg(cpu, 1) as i32; let val = arg(cpu, 2);
            let prev = match cpu.windows.get(&hwnd) { Some(w) => match idx { -4 => w.proc, -16 => w.style as u64, -20 => w.exstyle as u64, -21 => w.userdata, _ => 0 }, None => 0 };
            if let Some(w) = cpu.windows.get_mut(&hwnd) {
                match idx { -4 => w.proc = val, -16 => w.style = val as u32, -20 => w.exstyle = val as u32, -21 => w.userdata = val, _ => {} }
            }
            prev
        }
        TH_GETPARENT => { cpu.windows.get(&arg(cpu, 0)).map(|w| w.parent).unwrap_or(0) }
        TH_SETPARENT => {
            let hwnd = arg(cpu, 0); let newp = arg(cpu, 1);
            let prev = cpu.windows.get(&hwnd).map(|w| w.parent).unwrap_or(0);
            if let Some(w) = cpu.windows.get_mut(&hwnd) { w.parent = newp; }
            prev
        }
        TH_ISWINDOW => { if cpu.windows.contains_key(&arg(cpu, 0)) { 1 } else { 0 } }
        TH_ISWINDOWVISIBLE => { cpu.windows.get(&arg(cpu, 0)).map(|w| if w.visible { 1 } else { 0 }).unwrap_or(0) }
        TH_ISWINDOWENABLED => { cpu.windows.get(&arg(cpu, 0)).map(|w| if w.enabled { 1 } else { 0 }).unwrap_or(0) }
        TH_ENABLEWINDOW => {
            let hwnd = arg(cpu, 0); let en = arg(cpu, 1) != 0;
            let prev = cpu.windows.get(&hwnd).map(|w| w.enabled).unwrap_or(false);
            if let Some(w) = cpu.windows.get_mut(&hwnd) { w.enabled = en; }
            if prev { 1 } else { 0 }
        }
        TH_GETACTIVEWINDOW | TH_GETFOCUS | TH_GETTOPWINDOW => {
            cpu.windows.values().find(|w| w.visible).map(|w| w.hwnd).unwrap_or(0)
        }
        TH_SETACTIVEWINDOW => { let hwnd = arg(cpu, 0); cpu.windows.get(&hwnd).map(|w| w.hwnd).unwrap_or(0) }
        TH_GETWINDOWTHREADPROCESSID => {
            let pid_out = arg(cpu, 1);
            if pid_out != 0 { cpu.mem.w32(pid_out, 1000); }
            cpu.cur_tid() as u64
        }
        TH_GETQUEUESTATUS => { if cpu.msgq.is_empty() { 0 } else { 0x0400_0400 } } // QS_POSTMESSAGE|QS_SENDMESSAGE
        TH_MSGWAITFORMULTIPLEOBJECTS => {
            // Pump input; if a message is queued return WAIT_OBJECT_0 + count, else block.
            pump_input(cpu);
            if !cpu.msgq.is_empty() { return arg(cpu, 0); }
            if cpu.in_callback > 0 { return 0; }
            cpu.ensure_main_thread();
            let i = cpu.cur_thread;
            cpu.threads[i].wait = crate::sched::WaitKind::Msg { ptr: 0, hwnd: 0, min: 0, max: 0 };
            cpu.threads[i].state = crate::sched::ThreadState::Blocked;
            0
        }
        TH_GETLASTACTIVEPOPUP => arg(cpu, 0),
        TH_GETKEYNAMETEXTA | TH_GETKEYNAMETEXTW => {
            let wide = id == TH_GETKEYNAMETEXTW;
            let lparam = arg(cpu, 0); let buf = arg(cpu, 1); let cap = arg(cpu, 2) as usize;
            let vk = ((lparam >> 16) & 0xFF) as u32;
            let name = format!("Key {vk}");
            if buf != 0 && cap > name.len() {
                if wide { let mut o = 0u64; for u in name.encode_utf16() { cpu.mem.w16(buf + o, u); o += 2; } cpu.mem.w16(buf + o, 0); }
                else { cpu.mem.write(buf, name.as_bytes()); cpu.mem.w8(buf + name.len() as u64, 0); }
            }
            name.len() as u64
        }
        TH_MESSAGEBOXW => {
            let text = read_guest_str(cpu, arg(cpu, 1), true);
            let caption = read_guest_str(cpu, arg(cpu, 2), true);
            cpu.warnings.push(format!("[messagebox] {caption}: {text}"));
            1
        }
        TH_SETTIMER => { let idt = arg(cpu, 1); if idt != 0 { idt } else { 1 } }
        TH_KILLTIMER => 1,
        TH_GETDLGITEM => arg(cpu, 1),
        TH_SENDMESSAGEW => {
            let hwnd = arg(cpu, 0); let msg = arg(cpu, 1);
            let proc = cpu.windows.get(&hwnd).map(|w| w.proc).unwrap_or(0);
            if proc == 0 { return 0; }
            cpu.call_guest(proc, &[hwnd, msg, arg(cpu, 2), arg(cpu, 3)]).unwrap_or(0)
        }
        TH_POSTMESSAGEW => {
            cpu.msgq.push(Msg { hwnd: arg(cpu, 0), msg: arg(cpu, 1) as u32, wparam: arg(cpu, 2), lparam: arg(cpu, 3) });
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    fn th(id: u32) -> u32 { (THUNK_BASE32 + id as u64 * THUNK_STRIDE) as u32 }
    fn push(code: &mut Vec<u8>, v: u32) { code.push(0x68); code.extend_from_slice(&v.to_le_bytes()); }
    fn call(code: &mut Vec<u8>, id: u32) {
        let next = 0x1000 + code.len() as u32 + 5;
        code.push(0xE8); code.extend_from_slice(&th(id).wrapping_sub(next).to_le_bytes());
    }
    fn call_at(code: &mut Vec<u8>, id: u32, base: u32) {
        let next = base + code.len() as u32 + 5;
        code.push(0xE8); code.extend_from_slice(&th(id).wrapping_sub(next).to_le_bytes());
    }
    fn cpu32(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        register_builtins(&mut c);
        c.init_process(0x40_0000);
        c.mem.write(0x1000, code);
        c.r[crate::cpu::RSP] = 0x9000;
        c.rip = 0x1000;
        c.max_steps = 5_000_000;
        c
    }

    /// The crown-jewel test: a real Win32 window + message loop in x86 machine
    /// code. RegisterClassEx -> CreateWindowEx (WM_CREATE to guest WndProc) ->
    /// ShowWindow -> GetMessage/DispatchMessage pump -> WM_PAINT counted ->
    /// PostQuitMessage -> GetMessage returns 0 -> ExitProcess(paint_count).
    #[test]
    fn window_message_loop_end_to_end() {
        let mut code = Vec::new();
        // WNDCLASSEXA @0x4000: cbSize=48, proc=0x2000, class name @0x4100 "SIM"
        // (zero the struct first via rep stosd would be long; fields set by host below)
        push(&mut code, 0x4000); call(&mut code, TH_REGISTERCLASSEXA);
        // CreateWindowExA(0, "SIM"@0x4100, "Title"@0x4110, 0xCF0000, 0,0,320,240, 0,0,0x400000, 0)
        push(&mut code, 0); push(&mut code, 0x40_0000); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 240); push(&mut code, 320); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x00CF_0000); push(&mut code, 0x4110); push(&mut code, 0x4100); push(&mut code, 0);
        call(&mut code, TH_CREATEWINDOWEXA);
        // save hwnd, ShowWindow(hwnd, 1)
        code.extend_from_slice(&[0xA3, 0x00, 0x70, 0x00, 0x00]); // mov [0x7000],eax
        push(&mut code, 1); push(&mut code, 0); // placeholder for push [0x7000]
        let n = code.len(); code.truncate(n - 5);
        code.extend_from_slice(&[0xFF, 0x35, 0x00, 0x70, 0x00, 0x00]); // push [0x7000]
        call(&mut code, TH_SHOWWINDOW);
        // PostMessageA(hwnd, WM_DESTROY, 0, 0) so the pump eventually quits.
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 2);
        code.extend_from_slice(&[0xFF, 0x35, 0x00, 0x70, 0x00, 0x00]);
        call(&mut code, TH_POSTMESSAGEA);
        // message loop @ current pos:
        let loop_pos = 0x1000 + code.len() as u32;
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0x7100);
        call(&mut code, TH_GETMESSAGEA);
        code.extend_from_slice(&[0x85, 0xC0]);                   // test eax,eax
        let jz_pos = code.len(); code.extend_from_slice(&[0x74, 0x00]); // jz done (patch)
        push(&mut code, 0x7100); call(&mut code, TH_DISPATCHMESSAGEA);
        let jmp_pos = code.len();
        code.push(0xEB); code.push(((loop_pos as i32) - (jmp_pos as i32 + 2)) as i8 as u8);
        let done_pos = code.len();
        code[jz_pos + 1] = (done_pos as i32 - (jz_pos as i32 + 2)) as i8 as u8;
        // done: ExitProcess([0x6004])  (paint count)
        code.extend_from_slice(&[0xFF, 0x35, 0x04, 0x60, 0x00, 0x00]); // push [0x6004]
        call(&mut code, TH_EXITPROCESS);

        let mut c = cpu32(&code);
        // WNDCLASSEX
        for k in 0..12u64 { c.mem.w32(0x4000 + k * 4, 0); }
        c.mem.w32(0x4000, 48);
        c.mem.w32(0x4008, 0x2000);       // lpfnWndProc
        c.mem.w32(0x4014, 0x40_0000);    // hInstance
        c.mem.w32(0x4028, 0x4100);       // lpszClassName
        c.mem.write(0x4100, b"SIM\0");
        c.mem.write(0x4110, b"Simorgh Window\0");
        // WndProc @0x2000 (stdcall, 4 args on stack: hwnd,msg,wparam,lparam)
        // if msg==WM_CREATE(1): [0x6000]=1 ; return 0
        // if msg==WM_PAINT(0x0F): inc [0x6004] ; return 0
        // if msg==WM_DESTROY(2): PostQuitMessage(0) ; return 0
        // else return 0
        let mut p = Vec::new();
        // mov eax,[esp+8] = msg (esp+4=hwnd after call_guest pushes sentinel+args? args pushed: [esp]=sentinel,[esp+4]=hwnd,[esp+8]=msg)
        p.extend_from_slice(&[0x8B,0x44,0x24,0x08]);             // mov eax,[esp+8]
        p.extend_from_slice(&[0x83,0xF8,0x01]);                  // cmp eax,1
        let jne1 = p.len(); p.extend_from_slice(&[0x75,0x00]);
        p.extend_from_slice(&[0xC7,0x05,0x00,0x60,0x00,0x00,0x01,0x00,0x00,0x00]); // mov [0x6000],1
        p.extend_from_slice(&[0x31,0xC0,0xC2,0x10,0x00]);        // xor eax,eax; ret 16
        let after_create = p.len();
        p[jne1 + 1] = (after_create as i32 - (jne1 as i32 + 2)) as i8 as u8;
        p.extend_from_slice(&[0x83,0xF8,0x0F]);                  // cmp eax,0x0F
        let jne2 = p.len(); p.extend_from_slice(&[0x75,0x00]);
        p.extend_from_slice(&[0xFF,0x05,0x04,0x60,0x00,0x00]);   // inc [0x6004]
        p.extend_from_slice(&[0x31,0xC0,0xC2,0x10,0x00]);
        let after_paint = p.len();
        p[jne2 + 1] = (after_paint as i32 - (jne2 as i32 + 2)) as i8 as u8;
        p.extend_from_slice(&[0x83,0xF8,0x02]);                  // cmp eax,2 (WM_DESTROY)
        let jne3 = p.len(); p.extend_from_slice(&[0x75,0x00]);
        push(&mut p, 0); call_at(&mut p, TH_POSTQUITMESSAGE, 0x2000);
        p.extend_from_slice(&[0x31,0xC0,0xC2,0x10,0x00]);
        let after_destroy = p.len();
        p[jne3 + 1] = (after_destroy as i32 - (jne3 as i32 + 2)) as i8 as u8;
        p.extend_from_slice(&[0x31,0xC0,0xC2,0x10,0x00]);        // default: return 0
        c.mem.write(0x2000, &p);
        // Destroy the window after the loop posts quit? WM_DESTROY comes from
        // DestroyWindow; here we call it explicitly before the pump drains:
        // simpler — post WM_DESTROY via PostMessage so the pump delivers it.
        // (ShowWindow already queued WM_PAINT.)
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x6000), 1, "WM_CREATE not delivered");
        assert!(c.mem.r32(0x6004) >= 1, "WM_PAINT not delivered");
        assert_eq!(c.exit_code, Some(c.mem.r32(0x6004)));
    }

    #[test]
    fn post_peek_message_roundtrip_and_client_rect() {
        let mut code = Vec::new();
        // Register + create a 320x240 window (class setup done by host).
        push(&mut code, 0x4000); call(&mut code, TH_REGISTERCLASSEXA);
        push(&mut code, 0); push(&mut code, 0x40_0000); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 240); push(&mut code, 320); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0); push(&mut code, 0x4110); push(&mut code, 0x4100); push(&mut code, 0);
        call(&mut code, TH_CREATEWINDOWEXA);
        code.extend_from_slice(&[0xA3, 0x00, 0x70, 0x00, 0x00]); // hwnd -> [0x7000]
        // PostMessageA(hwnd, 0x400, 0x11, 0x22)
        push(&mut code, 0x22); push(&mut code, 0x11); push(&mut code, 0x400);
        code.extend_from_slice(&[0xFF, 0x35, 0x00, 0x70, 0x00, 0x00]);
        call(&mut code, TH_POSTMESSAGEA);
        // PeekMessageA(&msg@0x7100, 0,0,0, PM_REMOVE)
        push(&mut code, 1); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0x7100);
        call(&mut code, TH_PEEKMESSAGEA);
        code.extend_from_slice(&[0xA3, 0x04, 0x50, 0x00, 0x00]); // result -> [0x5004]
        // GetClientRect(hwnd, &rect@0x7200)
        push(&mut code, 0x7200);
        code.extend_from_slice(&[0xFF, 0x35, 0x00, 0x70, 0x00, 0x00]);
        call(&mut code, TH_GETCLIENTRECT);
        push(&mut code, 0); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        for k in 0..12u64 { c.mem.w32(0x4000 + k * 4, 0); }
        c.mem.w32(0x4000, 48); c.mem.w32(0x4008, 0); c.mem.w32(0x4028, 0x4100);
        c.mem.write(0x4100, b"SIM\0"); c.mem.write(0x4110, b"T\0");
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5004), 1);            // message found
        assert_eq!(c.mem.r32(0x7104), 0x400);        // msg id
        assert_eq!(c.mem.r32(0x7108), 0x11);         // wparam
        assert_eq!(c.mem.r32(0x710C), 0x22);         // lparam
        assert_eq!(c.mem.r32(0x7208), 320);          // rect.right
        assert_eq!(c.mem.r32(0x720C), 240);          // rect.bottom
    }
}
