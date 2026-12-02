//! PEB loader data (stage 9): a real PEB_LDR_DATA with the three module lists
//! (InLoadOrder / InMemoryOrder / InInitializationOrder) that modern programs
//! and CRTs walk to enumerate loaded images — e.g. GetModuleHandle by walking
//! Ldr, TLS index lookup, and anti-tamper module scans.
//!
//! Layouts follow the x64/x86 LDR_DATA_TABLE_ENTRY. The lists are rebuilt from
//! the module table whenever a module is loaded/freed; entries live in a bump
//! region so guest pointers stay valid for the lifetime of the process.

use crate::cpu::Cpu;

/// Guest path prefix for built-in system DLLs.
pub const SYS_DIR: &str = "C:\\windows\\system32\\";

fn write_unicode(cpu: &mut Cpu, us: u64, text: &str, wide_ptr: u64) {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = ((units.len() - 1) * 2) as u16;
    for (i, &c) in units.iter().enumerate() { cpu.mem.w16(wide_ptr + i as u64 * 2, c); }
    cpu.mem.w16(us, bytes);
    cpu.mem.w16(us + 2, bytes + 2);
    if cpu.mode == 32 { cpu.mem.w32(us + 4, wide_ptr as u32); }
    else { cpu.mem.w64(us + 8, wide_ptr); }
}

/// Rebuild PEB.Ldr from cpu.modules + builtin handles. Called by the loader
/// after every module-table mutation and once at process init.
pub fn sync(cpu: &mut Cpu) {
    if cpu.peb_base == 0 { return; }
    // Collect (base, size, entry, full_name, base_name) for every module.
    let mut mods: Vec<(u64, u64, u64, String, String)> = Vec::new();
    for m in &cpu.modules {
        let full = if !m.is_dll {
            if cpu.exe_path.contains('\\') || cpu.exe_path.contains('/') {
                cpu.exe_path.clone()
            } else { format!("C:\\{}", cpu.exe_path) }
        } else { format!("{}{}", SYS_DIR, m.name) };
        mods.push((m.base, m.size, m.entry, full, m.name.clone()));
    }
    let mut builtins: Vec<(String, u64)> = cpu.builtin_modules.iter()
        .map(|(k, &v)| (k.clone(), v)).collect();
    builtins.sort_by(|a, b| a.1.cmp(&b.1));
    for (name, h) in builtins {
        mods.push((h, 0x1000, 0, format!("{}{}", SYS_DIR, name), name));
    }
    if mods.is_empty() { return; }

    let x64 = cpu.mode != 32;
    let entry_size: u64 = if x64 { 0x100 } else { 0x60 };
    let str_region: u64 = 0x400; // wide strings per entry
    let total = 0x1000 + mods.len() as u64 * (entry_size + str_region);
    let region = cpu.alloc_brk;
    cpu.mem.map(region, total);
    cpu.alloc_brk = region + total;
    let ldr = region;
    cpu.ldr_base = ldr;

    // LIST_ENTRY heads at ldr+0x10 / +0x20 / +0x30 (x64) or +0x0C/+0x14/+0x1C.
    let (load_h, mem_h, init_h) = if x64 { (ldr + 0x10, ldr + 0x20, ldr + 0x30) }
        else { (ldr + 0x0C, ldr + 0x14, ldr + 0x1C) };
    cpu.mem.w32(ldr, 0x38); // Length
    cpu.mem.w32(ldr + 4, 1); // Initialized
    // Empty circular lists.
    for &h in &[load_h, mem_h, init_h] {
        if x64 { cpu.mem.w64(h, h); cpu.mem.w64(h + 8, h); }
        else { cpu.mem.w32(h, h as u32); cpu.mem.w32(h + 4, h as u32); }
    }
    let entries = region + 0x1000;
    let mut prev_load = load_h;
    let mut prev_mem = mem_h;
    let mut prev_init = init_h;
    for (i, &(base, size, entry, ref full, ref name)) in mods.iter().enumerate() {
        let e = entries + i as u64 * (entry_size + str_region);
        let strs = e + entry_size;
        let (load_l, mem_l, init_l, dll_base_off, ep_off, size_off, full_us, base_us) = if x64 {
            (e, e + 0x10, e + 0x20, e + 0x30, e + 0x38, e + 0x40, e + 0x48, e + 0x58)
        } else {
            (e, e + 8, e + 0x10, e + 0x18, e + 0x1C, e + 0x20, e + 0x24, e + 0x2C)
        };
        // Append to each circular list (insert before head = at tail).
        let link = |cpu: &mut Cpu, node: u64, prev: u64, head: u64| {
            if x64 {
                cpu.mem.w64(node, head);        // Flink = head
                cpu.mem.w64(node + 8, prev);    // Blink = prev
                cpu.mem.w64(prev, node);        // prev.Flink = node
                cpu.mem.w64(head + 8, node);    // head.Blink = node
            } else {
                cpu.mem.w32(node, head as u32);
                cpu.mem.w32(node + 4, prev as u32);
                cpu.mem.w32(prev, node as u32);
                cpu.mem.w32(head + 4, node as u32);
            }
        };
        link(cpu, load_l, prev_load, load_h);
        link(cpu, mem_l, prev_mem, mem_h);
        link(cpu, init_l, prev_init, init_h);
        prev_load = load_l; prev_mem = mem_l; prev_init = init_l;
        if x64 {
            cpu.mem.w64(dll_base_off, base);
            cpu.mem.w64(ep_off, entry);
            cpu.mem.w32(size_off, size as u32);
        } else {
            cpu.mem.w32(dll_base_off, base as u32);
            cpu.mem.w32(ep_off, entry as u32);
            cpu.mem.w32(size_off, size as u32);
        }
        write_unicode(cpu, full_us, full, strs);
        write_unicode(cpu, base_us, name, strs + 0x200);
    }
    // PEB.Ldr pointer.
    if x64 { cpu.mem.w64(cpu.peb_base + 0x18, ldr); }
    else { cpu.mem.w32(cpu.peb_base + 0x0C, ldr as u32); }
}

/// RtlPcToFileHeader: which module contains this address?
pub fn pc_to_module(cpu: &Cpu, pc: u64) -> u64 {
    for m in &cpu.modules {
        if pc >= m.base && pc < m.base.wrapping_add(m.size) { return m.base; }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;
    use crate::win32::register_builtins;

    fn cpu64() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 64;
        register_builtins(&mut c);
        c.init_process(0x1_4000_0000);
        c
    }

    #[test]
    fn peb_ldr_lists_contain_exe_and_dlls() {
        let mut c = cpu64();
        let pe = crate::pe::PeFile::parse(crate::selftest::build_pe(b"\xC3", b"", &[]).0).unwrap();
        c.register_exe_module("demo.exe", pe.image_base, pe.size_of_image as u64, &pe);
        let _ = c.load_library("kernel32.dll"); // builtin handle
        sync(&mut c);
        let ldr = c.mem.r64(c.peb_base + 0x18);
        assert_ne!(ldr, 0);
        assert_eq!(c.mem.r32(ldr + 4), 1); // Initialized
        // Walk InLoadOrderModuleList: head -> exe -> kernel32 -> head.
        let head = ldr + 0x10;
        let mut node = c.mem.r64(head);
        let mut bases = Vec::new();
        let mut guard = 0;
        while node != head && guard < 16 {
            guard += 1;
            bases.push(c.mem.r64(node + 0x30));
            // BaseDllName UNICODE_STRING at +0x58: read first chars.
            let len = c.mem.r16(node + 0x58);
            assert!(len > 0);
            node = c.mem.r64(node);
        }
        assert_eq!(bases, vec![0x1_4000_0000, c.get_module_handle("ntdll.dll"),
                               c.get_module_handle("kernel32.dll")]);
        // InMemoryOrder list points at entry+0x10; DllBase is then +0x20.
        let mhead = ldr + 0x20;
        let mnode = c.mem.r64(mhead);
        assert_eq!(c.mem.r64(mnode + 0x20), 0x1_4000_0000);
    }

    #[test]
    fn peb_ldr_x86_layout() {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        register_builtins(&mut c);
        c.init_process(0x40_0000);
        let pe = crate::pe::PeFile::parse(crate::selftest::build_pe32(b"\xC3", b"", &[]).0).unwrap();
        c.register_exe_module("app.exe", pe.image_base, pe.size_of_image as u64, &pe);
        sync(&mut c);
        let ldr = c.mem.r32(c.peb_base + 0x0C) as u64;
        assert_ne!(ldr, 0);
        let head = ldr + 0x0C;
        let node = c.mem.r32(head) as u64;
        assert_eq!(c.mem.r32(node + 0x18), 0x40_0000); // DllBase
        let len = c.mem.r16(node + 0x2C);             // BaseDllName "app.exe"
        assert_eq!(len, 14);
    }

    #[test]
    fn pc_to_module_finds_owner() {
        let mut c = cpu64();
        let pe = crate::pe::PeFile::parse(crate::selftest::build_pe(b"\xC3", b"", &[]).0).unwrap();
        c.register_exe_module("demo.exe", pe.image_base, pe.size_of_image as u64, &pe);
        assert_eq!(pc_to_module(&c, pe.image_base + 0x1000), pe.image_base);
        assert_eq!(pc_to_module(&c, 0x9999_0000), 0);
    }
}
