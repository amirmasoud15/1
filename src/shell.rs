//! Shell32 — stage 8 of the 10-stage plan.
//!
//! SHGetFolderPath / SHGetSpecialFolderPath / SHGetKnownFolderPath map the
//! CSIDL / KNOWNFOLDERID constants to a sandboxed per-user profile under the
//! working directory (created on demand), returning Windows-style paths that
//! `map_guest_path` resolves back to the same host folders. PathFileExists and
//! a few shell helpers round out the set. No external crates.

use crate::cpu::Cpu;
use crate::win32::{arg, map_guest_path, read_guest_str, TH_SHGETFOLDERPATHA,
    TH_SHGETFOLDERPATHW, TH_SHGETSPECIALFOLDERPATHA, TH_SHGETSPECIALFOLDERPATHW,
    TH_SHGETKNOWNFOLDERPATH, TH_PATHFILEEXISTSA, TH_PATHFILEEXISTSW};

pub const S_OK: u64 = 0;
pub const E_FAIL: u64 = 0x8000_4005;
pub const E_INVALIDARG: u64 = 0x8007_0057;

const PROFILE: &str = "C:\\users\\simorgh";

fn csidl_path(csidl: u32) -> Option<String> {
    let c = csidl & 0xFFFF; // strip CSIDL_FLAG_CREATE etc.
    let p = match c {
        0x00 => format!("{PROFILE}\\Desktop"),
        0x02 => format!("{PROFILE}\\Start Menu\\Programs"),
        0x05 => format!("{PROFILE}\\Documents"),
        0x0b => format!("{PROFILE}\\Start Menu"),
        0x14 => "C:\\windows\\Fonts".to_string(),
        0x15 => format!("{PROFILE}\\Templates"),
        0x1a => format!("{PROFILE}\\Application Data"),
        0x1c => format!("{PROFILE}\\Local Settings\\Application Data"),
        0x20 => format!("{PROFILE}\\Local Settings\\Temporary Internet Files"),
        0x23 => "C:\\ProgramData".to_string(),
        0x24 => "C:\\windows".to_string(),
        0x25 => "C:\\windows\\system32".to_string(),
        0x26 => "C:\\Program Files".to_string(),
        0x27 => format!("{PROFILE}\\Pictures"),
        0x28 => PROFILE.to_string(),
        0x29 => "C:\\windows\\system32".to_string(),
        0x2a => "C:\\Program Files (x86)".to_string(),
        _ => return None,
    };
    Some(p)
}

fn knownfolder_path(data1: u32) -> Option<String> {
    let p = match data1 {
        0xb4bf_cc3a => format!("{PROFILE}\\Desktop"),       // Desktop
        0xfdd3_9ad0 => format!("{PROFILE}\\Documents"),     // Documents
        0xf1b3_2785 => format!("{PROFILE}\\Local Settings\\Application Data"), // LocalAppData
        0x5e6c_858f => PROFILE.to_string(),                 // Profile
        0x905e_63b6 => "C:\\Program Files".to_string(),     // ProgramFiles
        0x3eb6_85db => format!("{PROFILE}\\Application Data"), // RoamingAppData
        0x1ac1_4e77 => "C:\\windows\\system32".to_string(), // System
        0xf38b_f404 => "C:\\windows".to_string(),           // Windows
        _ => return None,
    };
    Some(p)
}

fn ensure_dir(path: &str) {
    let host = map_guest_path(path);
    let _ = std::fs::create_dir_all(&host);
}

fn write_path(cpu: &mut Cpu, ptr: u64, path: &str, wide: bool) {
    if ptr == 0 { return; }
    if wide {
        let mut off = 0u64;
        for u in path.encode_utf16() { cpu.mem.w16(ptr + off, u); off += 2; }
        cpu.mem.w16(ptr + off, 0);
    } else {
        cpu.mem.write(ptr, path.as_bytes());
        cpu.mem.w8(ptr + path.len() as u64, 0);
    }
}

fn get_folder(cpu: &mut Cpu, wide: bool) -> u64 {
    // SHGetFolderPathA(hwnd, csidl, token, flags, pszPath)
    let csidl = arg(cpu, 1) as u32;
    let out = arg(cpu, 4);
    match csidl_path(csidl) {
        Some(p) => { ensure_dir(&p); write_path(cpu, out, &p, wide); S_OK }
        None => E_INVALIDARG,
    }
}

fn get_special(cpu: &mut Cpu, wide: bool) -> u64 {
    // SHGetSpecialFolderPathA(hwnd, pszPath, csidl, create)
    let out = arg(cpu, 1);
    let csidl = arg(cpu, 2) as u32;
    match csidl_path(csidl) {
        Some(p) => { ensure_dir(&p); write_path(cpu, out, &p, wide); 1 }
        None => 0,
    }
}

fn get_known(cpu: &mut Cpu) -> u64 {
    // SHGetKnownFolderPath(rfid, flags, token, ppszPath)
    let rfid = arg(cpu, 0);
    let out = arg(cpu, 3);
    let data1 = if rfid != 0 { cpu.mem.r32(rfid) } else { 0 };
    match knownfolder_path(data1) {
        Some(p) => {
            ensure_dir(&p);
            let units: Vec<u16> = p.encode_utf16().chain(std::iter::once(0)).collect();
            let mem = crate::com::taskmem_alloc(cpu, units.len() as u64 * 2);
            for (i, &u) in units.iter().enumerate() { cpu.mem.w16(mem + i as u64 * 2, u); }
            crate::ddraw::wptr(cpu, out, mem);
            S_OK
        }
        None => E_INVALIDARG,
    }
}

pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_SHGETFOLDERPATHA => get_folder(cpu, false),
        TH_SHGETFOLDERPATHW => get_folder(cpu, true),
        TH_SHGETSPECIALFOLDERPATHA => get_special(cpu, false),
        TH_SHGETSPECIALFOLDERPATHW => get_special(cpu, true),
        TH_SHGETKNOWNFOLDERPATH => get_known(cpu),
        TH_PATHFILEEXISTSA | TH_PATHFILEEXISTSW => {
            let wide = id == TH_PATHFILEEXISTSW;
            let p = read_guest_str(cpu, arg(cpu, 0), wide);
            let host = map_guest_path(&p);
            if std::path::Path::new(&host).exists() { 1 } else { 0 }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RSP};
    use crate::memory::GuestMemory;

    fn tcpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32; c.r[RSP] = 0x80000;
        crate::win32::register_builtins(&mut c);
        c
    }
    fn call(c: &mut Cpu, id: u32, args: &[u64]) -> u64 {
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + i as u64 * 4, v as u32); }
        crate::win32::dispatch_thunk(c, id)
    }

    #[test]
    fn shgetfolderpath_documents() {
        let mut c = tcpu();
        let r = call(&mut c, TH_SHGETFOLDERPATHA, &[0, 0x05, 0, 0, 0x3000]);
        assert_eq!(r, S_OK);
        let p = read_guest_str(&c, 0x3000, false);
        assert!(p.ends_with("Documents"), "got {p}");
        // host dir created
        let host = map_guest_path(&p);
        assert!(std::path::Path::new(&host).is_dir());
    }

    #[test]
    fn shgetknownfolder_wide() {
        let mut c = tcpu();
        c.mem.w32(0x2000, 0xfdd3_9ad0); // FOLDERID_Documents
        let r = call(&mut c, TH_SHGETKNOWNFOLDERPATH, &[0x2000, 0, 0, 0x3000]);
        assert_eq!(r, S_OK);
        let mem = c.mem.r32(0x3000) as u64;
        assert!(mem != 0);
        let p = read_guest_str(&c, mem, true);
        assert!(p.ends_with("Documents"));
        assert!(c.taskmem.contains_key(&mem));
    }

    #[test]
    fn pathfileexists() {
        let mut c = tcpu();
        // create a temp file via host, then query through the guest path
        let dir = map_guest_path(&format!("{PROFILE}\\Documents"));
        let _ = std::fs::create_dir_all(&dir);
        let f = format!("{dir}/simorgh_shell_test.txt");
        std::fs::write(&f, b"hi").unwrap();
        let gp = format!("{PROFILE}\\Documents\\simorgh_shell_test.txt");
        c.mem.write(0x2000, gp.as_bytes()); c.mem.w8(0x2000 + gp.len() as u64, 0);
        assert_eq!(call(&mut c, TH_PATHFILEEXISTSA, &[0x2000]), 1);
        let missing = format!("{PROFILE}\\Documents\\nope_missing.txt");
        c.mem.write(0x2100, missing.as_bytes()); c.mem.w8(0x2100 + missing.len() as u64, 0);
        assert_eq!(call(&mut c, TH_PATHFILEEXISTSA, &[0x2100]), 0);
        let _ = std::fs::remove_file(&f);
    }
}
