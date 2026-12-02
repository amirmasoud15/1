//! Advapi32 registry — stage 8 of the 10-stage plan.
//!
//! An in-memory registry tree seeded with the keys real games probe at startup
//! (DirectX version, Windows NT current version, video BIOS, machine GUID).
//! Guests can open/create/query/set/delete/enumerate keys and values through
//! the real advapi32 ABI. HKEY handles are synthetic; the tree lives on `Cpu`.
//! No external crates.

use crate::cpu::Cpu;
use crate::win32::{arg, read_guest_str, TH_REGOPENKEYEXA, TH_REGOPENKEYEXW,
    TH_REGCREATEKEYEXA, TH_REGCREATEKEYEXW, TH_REGQUERYVALUEEXA, TH_REGQUERYVALUEEXW,
    TH_REGSETVALUEEXA, TH_REGSETVALUEEXW, TH_REGENUMKEYEXA, TH_REGENUMKEYEXW,
    TH_REGENUMVALUEA, TH_REGENUMVALUEW, TH_REGDELETEKEYA, TH_REGDELETEKEYW,
    TH_REGDELETEVALUEA, TH_REGDELETEVALUEW, TH_REGQUERYINFOKEYA, TH_REGQUERYINFOKEYW};
use std::collections::HashMap;

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_MORE_DATA: u32 = 234;
pub const ERROR_NO_MORE_ITEMS: u32 = 259;
pub const ERROR_INVALID_HANDLE: u32 = 6;

pub const HKEY_CLASSES_ROOT: u64 = 0x8000_0000;
pub const HKEY_CURRENT_USER: u64 = 0x8000_0001;
pub const HKEY_LOCAL_MACHINE: u64 = 0x8000_0002;
pub const HKEY_USERS: u64 = 0x8000_0003;
pub const HKEY_CURRENT_CONFIG: u64 = 0x8000_0005;

pub const REG_NONE: u32 = 0;
pub const REG_SZ: u32 = 1;
pub const REG_EXPAND_SZ: u32 = 2;
pub const REG_BINARY: u32 = 3;
pub const REG_DWORD: u32 = 4;
pub const REG_MULTI_SZ: u32 = 7;
pub const REG_QWORD: u32 = 11;

const REG_CREATED_NEW_KEY: u32 = 1;
const REG_OPENED_EXISTING_KEY: u32 = 2;

#[derive(Clone)]
pub struct RegValue {
    pub ty: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct RegNode {
    pub values: HashMap<String, RegValue>,
    pub subkeys: Vec<String>,
}

pub struct Registry {
    pub nodes: HashMap<String, RegNode>,
    /// open HKEY -> full path
    pub handles: HashMap<u64, String>,
    pub next_handle: u64,
}

fn root_name(h: u64) -> Option<&'static str> {
    match h {
        HKEY_CLASSES_ROOT => Some("HKCR"),
        HKEY_CURRENT_USER => Some("HKCU"),
        HKEY_LOCAL_MACHINE => Some("HKLM"),
        HKEY_USERS => Some("HKU"),
        HKEY_CURRENT_CONFIG => Some("HKCC"),
        _ => None,
    }
}

fn norm(s: &str) -> String {
    s.trim_matches('\\').to_lowercase()
}

impl Registry {
    pub fn new() -> Registry {
        let mut r = Registry { nodes: HashMap::new(), handles: HashMap::new(), next_handle: 0x1000 };
        r.seed();
        r
    }

    fn put_key(&mut self, path: &str) {
        let p = norm(path);
        self.nodes.entry(p.clone()).or_default();
        // register in parent's subkeys list
        if let Some(pos) = p.rfind('\\') {
            let parent = p[..pos].to_string();
            let child = p[pos + 1..].to_string();
            let par = self.nodes.entry(parent).or_default();
            if !par.subkeys.contains(&child) { par.subkeys.push(child); }
        }
    }

    fn put_sz(&mut self, path: &str, name: &str, val: &str) {
        self.put_key(path);
        let mut data: Vec<u8> = val.bytes().collect();
        data.push(0);
        let n = self.nodes.get_mut(&norm(path)).unwrap();
        n.values.insert(name.to_lowercase(), RegValue { ty: REG_SZ, data });
    }

    fn put_dw(&mut self, path: &str, name: &str, val: u32) {
        self.put_key(path);
        let n = self.nodes.get_mut(&norm(path)).unwrap();
        n.values.insert(name.to_lowercase(), RegValue { ty: REG_DWORD, data: val.to_le_bytes().to_vec() });
    }

    fn seed(&mut self) {
        for root in ["HKLM", "HKCU", "HKCR", "HKU", "HKCC"] { self.put_key(root); }
        let dx = "HKLM\\Software\\Microsoft\\DirectX";
        self.put_sz(dx, "Version", "4.09.00.0904");
        self.put_dw(dx, "InstalledVersion", 0x0009_0400);
        let nt = "HKLM\\Software\\Microsoft\\Windows NT\\CurrentVersion";
        self.put_sz(nt, "ProductName", "Windows 10 Pro");
        self.put_sz(nt, "CurrentVersion", "6.3");
        self.put_dw(nt, "CurrentBuildNumber", 19041);
        self.put_sz(nt, "CSDVersion", "Service Pack 1");
        self.put_sz("HKLM\\Software\\Microsoft\\Windows\\CurrentVersion", "ProgramFilesDir", "C:\\Program Files");
        self.put_sz("HKLM\\System\\CurrentControlSet\\Control\\Session Manager\\Environment", "NUMBER_OF_PROCESSORS", "4");
        self.put_sz("HKLM\\HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString", "Simorgh Virtual CPU");
        self.put_dw("HKLM\\HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "~MHz", 3000);
        self.put_sz("HKLM\\HARDWARE\\DEVICEMAP\\VIDEO", "\\Device\\Video0", "\\Registry\\Machine\\System\\CurrentControlSet\\Services\\simorgh\\Device0");
        self.put_sz("HKLM\\System\\CurrentControlSet\\Services\\simorgh\\Device0", "Device Description", "Simorgh Software Graphics");
        self.put_sz("HKLM\\Software\\Microsoft\\Cryptography", "MachineGuid", "5b3f2a1c-9d4e-4f6a-8b7c-1e2d3f4a5b6c");
        self.put_sz("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders", "Personal", "C:\\users\\simorgh\\Documents");
        self.put_sz("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders", "AppData", "C:\\users\\simorgh\\Application Data");
        self.put_key("HKCR\\.exe");
        self.put_sz("HKCR\\.exe", "", "exefile");
    }

    /// Resolve an (hkey, subkey) pair to a full normalized path, if it exists.
    pub fn resolve(&self, hkey: u64, sub: &str) -> Option<String> {
        let base = if let Some(r) = root_name(hkey) {
            r.to_lowercase()
        } else {
            self.handles.get(&hkey)?.clone()
        };
        let s = norm(sub);
        let full = if s.is_empty() { base } else { format!("{base}\\{s}") };
        if self.nodes.contains_key(&full) { Some(full) } else { None }
    }

    pub fn open(&mut self, hkey: u64, sub: &str) -> Option<u64> {
        let path = self.resolve(hkey, sub)?;
        let h = self.next_handle; self.next_handle += 1;
        self.handles.insert(h, path);
        Some(h)
    }
}

fn wstr(cpu: &mut Cpu, ptr: u64, s: &str, wide: bool) {
    if ptr == 0 { return; }
    if wide {
        let mut off = 0u64;
        for u in s.encode_utf16() { cpu.mem.w16(ptr + off, u); off += 2; }
        cpu.mem.w16(ptr + off, 0);
    } else {
        cpu.mem.write(ptr, s.as_bytes());
        cpu.mem.w8(ptr + s.len() as u64, 0);
    }
}

fn open_key(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let sub = read_guest_str(cpu, arg(cpu, 1), wide);
    let out = arg(cpu, 4);
    match cpu.registry.open(hkey, &sub) {
        Some(h) => { if out != 0 { crate::ddraw::wptr(cpu, out, h); } cpu.last_error = 0; ERROR_SUCCESS as u64 }
        None => { cpu.last_error = ERROR_FILE_NOT_FOUND; ERROR_FILE_NOT_FOUND as u64 }
    }
}

fn create_key(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let sub = read_guest_str(cpu, arg(cpu, 1), wide);
    let out = arg(cpu, 7);
    let disp = arg(cpu, 8);
    let base = if let Some(r) = root_name(hkey) { r.to_lowercase() }
               else { match cpu.registry.handles.get(&hkey) { Some(p) => p.clone(), None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; } } };
    let s = norm(&sub);
    let full = if s.is_empty() { base } else { format!("{base}\\{s}") };
    // create each missing component
    let mut existed = true;
    let parts: Vec<&str> = full.split('\\').collect();
    let mut acc = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 { acc.push('\\'); }
        acc.push_str(part);
        if !cpu.registry.nodes.contains_key(&acc) {
            existed = false;
            cpu.registry.put_key(&acc);
        }
    }
    let h = cpu.registry.next_handle; cpu.registry.next_handle += 1;
    cpu.registry.handles.insert(h, full);
    if out != 0 { crate::ddraw::wptr(cpu, out, h); }
    if disp != 0 { cpu.mem.w32(disp, if existed { REG_OPENED_EXISTING_KEY } else { REG_CREATED_NEW_KEY }); }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn query_value(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let name = read_guest_str(cpu, arg(cpu, 1), wide);
    let ty_out = arg(cpu, 3);
    let data = arg(cpu, 4);
    let size_ptr = arg(cpu, 5);
    let path = match if root_name(hkey).is_some() { Some(norm(root_name(hkey).unwrap())) }
                   else { cpu.registry.handles.get(&hkey).cloned() } {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    let node = match cpu.registry.nodes.get(&path) { Some(n) => n.clone(), None => { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; } };
    let val = match node.values.get(&name.to_lowercase()) { Some(v) => v.clone(), None => { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; } };
    let need = val.data.len() as u32;
    let cap = if size_ptr != 0 { cpu.mem.r32(size_ptr) } else { 0 };
    if ty_out != 0 { cpu.mem.w32(ty_out, val.ty); }
    if size_ptr != 0 { cpu.mem.w32(size_ptr, need); }
    if data == 0 { cpu.last_error = 0; return ERROR_SUCCESS as u64; }
    if cap < need { cpu.last_error = ERROR_MORE_DATA; return ERROR_MORE_DATA as u64; }
    cpu.mem.write(data, &val.data);
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn set_value(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let name = read_guest_str(cpu, arg(cpu, 1), wide);
    let ty = arg(cpu, 3) as u32;
    let data = arg(cpu, 4);
    let len = arg(cpu, 5) as usize;
    let path = match cpu.registry.handles.get(&hkey).cloned()
        .or_else(|| root_name(hkey).map(|r| norm(r))) {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    let bytes = if data != 0 && len > 0 { cpu.mem.read(data, len) } else { Vec::new() };
    let node = cpu.registry.nodes.entry(path).or_default();
    node.values.insert(name.to_lowercase(), RegValue { ty, data: bytes });
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn enum_key(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let idx = arg(cpu, 1) as usize;
    let name_buf = arg(cpu, 2);
    let name_len_ptr = arg(cpu, 3);
    let path = match cpu.registry.handles.get(&hkey).cloned()
        .or_else(|| root_name(hkey).map(|r| norm(r))) {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    let node = match cpu.registry.nodes.get(&path) { Some(n) => n.clone(), None => { cpu.last_error = ERROR_NO_MORE_ITEMS; return ERROR_NO_MORE_ITEMS as u64; } };
    if idx >= node.subkeys.len() { cpu.last_error = ERROR_NO_MORE_ITEMS; return ERROR_NO_MORE_ITEMS as u64; }
    let name = node.subkeys[idx].clone();
    let cap = if name_len_ptr != 0 { cpu.mem.r32(name_len_ptr) as usize } else { 0 };
    if name_buf != 0 && cap > name.len() {
        wstr(cpu, name_buf, &name, wide);
    }
    if name_len_ptr != 0 { cpu.mem.w32(name_len_ptr, name.len() as u32); }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn enum_value(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let idx = arg(cpu, 1) as usize;
    let name_buf = arg(cpu, 2);
    let name_len_ptr = arg(cpu, 3);
    let ty_out = arg(cpu, 5);
    let data = arg(cpu, 6);
    let size_ptr = arg(cpu, 7);
    let path = match cpu.registry.handles.get(&hkey).cloned()
        .or_else(|| root_name(hkey).map(|r| norm(r))) {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    let node = match cpu.registry.nodes.get(&path) { Some(n) => n.clone(), None => { cpu.last_error = ERROR_NO_MORE_ITEMS; return ERROR_NO_MORE_ITEMS as u64; } };
    let mut names: Vec<String> = node.values.keys().cloned().collect();
    names.sort();
    if idx >= names.len() { cpu.last_error = ERROR_NO_MORE_ITEMS; return ERROR_NO_MORE_ITEMS as u64; }
    let name = names[idx].clone();
    let val = node.values.get(&name).unwrap().clone();
    let cap = if name_len_ptr != 0 { cpu.mem.r32(name_len_ptr) as usize } else { 0 };
    if name_buf != 0 && cap > name.len() { wstr(cpu, name_buf, &name, wide); }
    if name_len_ptr != 0 { cpu.mem.w32(name_len_ptr, name.len() as u32); }
    if ty_out != 0 { cpu.mem.w32(ty_out, val.ty); }
    let need = val.data.len() as u32;
    let dcap = if size_ptr != 0 { cpu.mem.r32(size_ptr) } else { 0 };
    if size_ptr != 0 { cpu.mem.w32(size_ptr, need); }
    if data != 0 && dcap >= need { cpu.mem.write(data, &val.data); }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn delete_key(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let sub = read_guest_str(cpu, arg(cpu, 1), wide);
    let path = match cpu.registry.resolve(hkey, &sub) { Some(p) => p, None => { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; } };
    // remove from parent subkeys + drop node (and descendants)
    if let Some(pos) = path.rfind('\\') {
        let parent = path[..pos].to_string();
        let child = path[pos + 1..].to_string();
        if let Some(p) = cpu.registry.nodes.get_mut(&parent) { p.subkeys.retain(|s| s != &child); }
    }
    let prefix = format!("{path}\\");
    let drop: Vec<String> = cpu.registry.nodes.keys().filter(|k| k.as_str() == path.as_str() || k.starts_with(&prefix)).cloned().collect();
    for k in drop { cpu.registry.nodes.remove(&k); }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn delete_value(cpu: &mut Cpu, wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let name = read_guest_str(cpu, arg(cpu, 1), wide);
    let path = match cpu.registry.handles.get(&hkey).cloned()
        .or_else(|| root_name(hkey).map(|r| norm(r))) {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    match cpu.registry.nodes.get_mut(&path) {
        Some(n) => { if n.values.remove(&name.to_lowercase()).is_none() { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; } }
        None => { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; }
    }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

fn query_info(cpu: &mut Cpu, _wide: bool) -> u64 {
    let hkey = arg(cpu, 0);
    let nsub = arg(cpu, 2);
    let nval = arg(cpu, 4);
    let path = match cpu.registry.handles.get(&hkey).cloned()
        .or_else(|| root_name(hkey).map(|r| norm(r))) {
        Some(p) => p, None => { cpu.last_error = ERROR_INVALID_HANDLE; return ERROR_INVALID_HANDLE as u64; }
    };
    let node = match cpu.registry.nodes.get(&path) { Some(n) => n.clone(), None => { cpu.last_error = ERROR_FILE_NOT_FOUND; return ERROR_FILE_NOT_FOUND as u64; } };
    if nsub != 0 { cpu.mem.w32(nsub, node.subkeys.len() as u32); }
    if nval != 0 { cpu.mem.w32(nval, node.values.len() as u32); }
    cpu.last_error = 0;
    ERROR_SUCCESS as u64
}

pub fn dispatch(cpu: &mut Cpu, id: u32) -> u64 {
    match id {
        TH_REGOPENKEYEXA => open_key(cpu, false),
        TH_REGOPENKEYEXW => open_key(cpu, true),
        TH_REGCREATEKEYEXA => create_key(cpu, false),
        TH_REGCREATEKEYEXW => create_key(cpu, true),
        TH_REGQUERYVALUEEXA => query_value(cpu, false),
        TH_REGQUERYVALUEEXW => query_value(cpu, true),
        TH_REGSETVALUEEXA => set_value(cpu, false),
        TH_REGSETVALUEEXW => set_value(cpu, true),
        TH_REGENUMKEYEXA => enum_key(cpu, false),
        TH_REGENUMKEYEXW => enum_key(cpu, true),
        TH_REGENUMVALUEA => enum_value(cpu, false),
        TH_REGENUMVALUEW => enum_value(cpu, true),
        TH_REGDELETEKEYA => delete_key(cpu, false),
        TH_REGDELETEKEYW => delete_key(cpu, true),
        TH_REGDELETEVALUEA => delete_value(cpu, false),
        TH_REGDELETEVALUEW => delete_value(cpu, true),
        TH_REGQUERYINFOKEYA => query_info(cpu, false),
        TH_REGQUERYINFOKEYW => query_info(cpu, true),
        crate::win32::TH_REGCLOSEKEY => { cpu.registry.handles.remove(&arg(cpu, 0)); cpu.last_error = 0; ERROR_SUCCESS as u64 }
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
    fn putstr(c: &mut Cpu, a: u64, s: &str) { c.mem.write(a, s.as_bytes()); c.mem.w8(a + s.len() as u64, 0); }

    #[test]
    fn reg_open_query_seeded() {
        let mut c = tcpu();
        putstr(&mut c, 0x2000, "Software\\Microsoft\\DirectX");
        let r = call(&mut c, TH_REGOPENKEYEXA, &[HKEY_LOCAL_MACHINE, 0x2000, 0, 0x1F003F, 0x3000]);
        assert_eq!(r, 0);
        let hk = c.mem.r32(0x3000) as u64;
        putstr(&mut c, 0x2100, "Version");
        c.mem.w32(0x3100, 256);
        let r = call(&mut c, TH_REGQUERYVALUEEXA, &[hk, 0x2100, 0, 0x3200, 0x4000, 0x3100]);
        assert_eq!(r, 0);
        assert_eq!(c.mem.r32(0x3200), REG_SZ);
        let s = read_guest_str(&c, 0x4000, false);
        assert_eq!(s, "4.09.00.0904");
        assert_eq!(c.mem.r32(0x3100), 13); // len incl NUL
    }

    #[test]
    fn reg_create_set_query_roundtrip() {
        let mut c = tcpu();
        putstr(&mut c, 0x2000, "Software\\SimorghTest");
        let r = call(&mut c, TH_REGCREATEKEYEXA, &[HKEY_CURRENT_USER, 0x2000, 0, 0, 0, 0, 0, 0x3000, 0x3004]);
        assert_eq!(r, 0);
        assert_eq!(c.mem.r32(0x3004), REG_CREATED_NEW_KEY);
        let hk = c.mem.r32(0x3000) as u64;
        putstr(&mut c, 0x2100, "Level");
        c.mem.w32(0x2200, 42);
        let r = call(&mut c, TH_REGSETVALUEEXA, &[hk, 0x2100, 0, REG_DWORD as u64, 0x2200, 4]);
        assert_eq!(r, 0);
        c.mem.w32(0x3100, 4);
        let r = call(&mut c, TH_REGQUERYVALUEEXA, &[hk, 0x2100, 0, 0x3200, 0x4000, 0x3100]);
        assert_eq!(r, 0);
        assert_eq!(c.mem.r32(0x3200), REG_DWORD);
        assert_eq!(c.mem.r32(0x4000), 42);
        // reopen from root and read back
        let r = call(&mut c, TH_REGOPENKEYEXA, &[HKEY_CURRENT_USER, 0x2000, 0, 0x1F003F, 0x3008]);
        assert_eq!(r, 0);
        let hk2 = c.mem.r32(0x3008) as u64;
        c.mem.w32(0x3100, 4);
        let r = call(&mut c, TH_REGQUERYVALUEEXA, &[hk2, 0x2100, 0, 0x3200, 0x4100, 0x3100]);
        assert_eq!(r, 0);
        assert_eq!(c.mem.r32(0x4100), 42);
    }

    #[test]
    fn reg_enum_and_delete() {
        let mut c = tcpu();
        putstr(&mut c, 0x2000, "Software\\Microsoft\\DirectX");
        call(&mut c, TH_REGOPENKEYEXA, &[HKEY_LOCAL_MACHINE, 0x2000, 0, 0x1F003F, 0x3000]);
        let hk = c.mem.r32(0x3000) as u64;
        // enumerate values (Version, InstalledVersion)
        c.mem.w32(0x3100, 256);
        let r = call(&mut c, TH_REGENUMVALUEA, &[hk, 0, 0x4000, 0x3100, 0, 0x3200, 0x5000, 0x3104]);
        assert_eq!(r, 0);
        // delete one value then confirm gone
        putstr(&mut c, 0x2100, "Version");
        let r = call(&mut c, TH_REGDELETEVALUEA, &[hk, 0x2100]);
        assert_eq!(r, 0);
        c.mem.w32(0x3100, 16);
        let r = call(&mut c, TH_REGQUERYVALUEEXA, &[hk, 0x2100, 0, 0x3200, 0x5000, 0x3100]);
        assert_eq!(r, ERROR_FILE_NOT_FOUND as u64);
        // missing key open fails
        putstr(&mut c, 0x2300, "Software\\DoesNotExist");
        let r = call(&mut c, TH_REGOPENKEYEXA, &[HKEY_LOCAL_MACHINE, 0x2300, 0, 0x1F003F, 0x3000]);
        assert_eq!(r, ERROR_FILE_NOT_FOUND as u64);
    }

    #[test]
    fn reg_more_data_and_close() {
        let mut c = tcpu();
        putstr(&mut c, 0x2000, "Software\\Microsoft\\DirectX");
        call(&mut c, TH_REGOPENKEYEXA, &[HKEY_LOCAL_MACHINE, 0x2000, 0, 0x1F003F, 0x3000]);
        let hk = c.mem.r32(0x3000) as u64;
        putstr(&mut c, 0x2100, "Version");
        c.mem.w32(0x3100, 4); // too small
        let r = call(&mut c, TH_REGQUERYVALUEEXA, &[hk, 0x2100, 0, 0x3200, 0x4000, 0x3100]);
        assert_eq!(r, ERROR_MORE_DATA as u64);
        assert_eq!(c.mem.r32(0x3100), 13);
        let r = call(&mut c, crate::win32::TH_REGCLOSEKEY, &[hk]);
        assert_eq!(r, 0);
        assert!(!c.registry.handles.contains_key(&hk));
    }
}
