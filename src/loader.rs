//! Dynamic module loader — Stage 1 of the 10-stage plan.
//!
//! Loads guest DLLs (PE images with exports), resolves their imports against
//! both built-in thunks and other loaded guest modules, applies base
//! relocations, and calls DllMain. `LoadLibrary/GetProcAddress/FreeLibrary/
//! GetModuleHandle` operate on this module table. Built-in system DLLs
//! (kernel32/user32/…) are *not* real files: they map to the thunk layer, so
//! GetProcAddress on them returns the corresponding thunk address.

use crate::cpu::Cpu;
use crate::error::{Error, Result};
use crate::pe::PeFile;
use crate::win32::{THUNK_BASE, THUNK_BASE32, THUNK_STRIDE};
use std::collections::HashMap;

/// Reserved handle range for built-in (thunk-backed) system DLLs.
pub const BUILTIN_MOD_BASE: u64 = 0x6800_0000;

/// System DLLs we implement via thunks rather than real guest files.
const BUILTIN_DLLS: &[&str] = &[
    "kernel32.dll", "kernelbase.dll", "user32.dll", "gdi32.dll", "ntdll.dll",
    "advapi32.dll", "shell32.dll", "shlwapi.dll", "ole32.dll", "oleaut32.dll",
    "vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "ucrtbase.dll",
    "msvcrt.dll", "msvcr70.dll", "msvcr71.dll", "msvcr80.dll", "msvcr90.dll",
    "msvcr100.dll", "msvcr110.dll", "msvcr120.dll", "msvcp100.dll", "msvcp110.dll",
    "winmm.dll", "ws2_32.dll", "wsock32.dll", "ddraw.dll", "dinput.dll",
    "dinput8.dll", "dsound.dll", "d3d8.dll", "d3d9.dll", "d3dx9_43.dll",
    "d3dx9_42.dll", "d3dx9_36.dll", "dxgi.dll", "d3d11.dll", "xinput1_3.dll",
    "xinput1_4.dll", "xinput9_1_0.dll", "steam_api.dll", "steam_api64.dll",
    "simorgh.dll", "version.dll", "comctl32.dll", "comdlg32.dll", "psapi.dll",
    "dbghelp.dll", "wininet.dll", "urlmon.dll", "secur32.dll", "crypt32.dll",
    "bcrypt.dll", "setupapi.dll", "imm32.dll", "uxtheme.dll", "dwmapi.dll",
    "opengl32.dll", "glu32.dll", "mss32.dll", "binkw32.dll", "userenv.dll",
    "netapi32.dll", "iphlpapi.dll", "dnsapi.dll", "rasapi32.dll", "wintrust.dll",
    "vulkan-1.dll", "d3dcompiler_47.dll", "d3dcompiler_46.dll", "d3dcompiler_43.dll",
    "d3d10core.dll", "d3d10.dll", "d3d10_1.dll", "dxcore.dll",
];

#[derive(Clone)]
pub struct LoadedModule {
    pub name: String,       // lowercase base name
    pub base: u64,
    pub size: u64,
    pub entry: u64,         // DllMain VA (0 = none)
    pub is_dll: bool,
    pub refcount: u32,
    pub attached: bool,
    pub exports: HashMap<String, u64>,
    pub ordinals: HashMap<u16, u64>,
    /// Resource directory location (stage 9), 0 = none.
    pub rsrc_rva: u32,
    pub rsrc_size: u32,
}

pub fn is_builtin_dll(name: &str) -> bool {
    let l = name.to_lowercase();
    BUILTIN_DLLS.iter().any(|&d| d == l)
}

fn base_name(name: &str) -> String {
    let l = name.to_lowercase();
    match l.rfind(|c| c == '/' || c == '\\') {
        Some(p) => l[p + 1..].to_string(),
        None => l,
    }
}

impl Cpu {
    pub fn find_module(&self, name: &str) -> Option<usize> {
        let n = base_name(name);
        self.modules.iter().position(|m| m.name == n)
    }

    pub fn module_by_base(&self, base: u64) -> Option<usize> {
        self.modules.iter().position(|m| m.base == base)
    }

    /// Register the main EXE as module #0 so GetModuleHandle/GetProcAddress work.
    pub fn register_exe_module(&mut self, name: &str, base: u64, size: u64, pe: &PeFile) {
        let mut exports = HashMap::new();
        let mut ordinals = HashMap::new();
        for e in &pe.exports {
            let va = base + e.rva as u64;
            if !e.name.is_empty() { exports.insert(e.name.clone(), va); }
            ordinals.insert(e.ordinal, va);
        }
        self.modules.push(LoadedModule {
            name: base_name(name), base, size, entry: 0, is_dll: false,
            refcount: 1, attached: true, exports, ordinals,
            rsrc_rva: pe.rsrc_rva, rsrc_size: pe.rsrc_size,
        });
        // x64 unwind tables + PEB.Ldr refresh (stage 9).
        crate::unwind::register_table(self, base, &pe.runtime_functions);
        crate::ldr::sync(self);
    }

    /// Pick a load base: the preferred image_base if it does not overlap an
    /// existing module, otherwise a fresh 64-KiB-aligned bump allocation.
    fn choose_dll_base(&self, pe: &PeFile) -> u64 {
        let pref = pe.image_base;
        let size = pe.size_of_image as u64;
        let overlaps = self.modules.iter().any(|m| {
            pref < m.base.wrapping_add(m.size) && m.base < pref.wrapping_add(size)
        });
        if !overlaps && pref != 0 { return pref; }
        let align = 0x1_0000u64;
        let base = (self.alloc_brk + align - 1) & !(align - 1);
        base
    }

    /// Load a DLL from raw PE bytes: map, relocate, register exports, resolve
    /// imports (loading dependencies from disk), and call DllMain(ATTACH).
    pub fn load_dll_bytes(&mut self, name: &str, raw: Vec<u8>) -> Result<u64> {
        let lname = base_name(name);
        if let Some(idx) = self.find_module(&lname) {
            self.modules[idx].refcount += 1;
            return Ok(self.modules[idx].base);
        }
        let pe = PeFile::parse(raw)?;
        let base = self.choose_dll_base(&pe);
        // Reserve the bump region if we allocated a non-preferred base.
        if base >= self.alloc_brk {
            self.mem.map(base, pe.size_of_image as u64);
            self.alloc_brk = base.wrapping_add(pe.size_of_image as u64);
        }
        pe.load_into_base(&mut self.mem, base);
        let mut exports = HashMap::new();
        let mut ordinals = HashMap::new();
        for e in &pe.exports {
            let va = base + e.rva as u64;
            if !e.name.is_empty() { exports.insert(e.name.clone(), va); }
            ordinals.insert(e.ordinal, va);
        }
        let entry = if pe.entry_rva != 0 { base + pe.entry_rva as u64 } else { 0 };
        let idx = self.modules.len();
        self.modules.push(LoadedModule {
            name: lname, base, size: pe.size_of_image as u64, entry,
            is_dll: pe.is_dll, refcount: 1, attached: false, exports, ordinals,
            rsrc_rva: pe.rsrc_rva, rsrc_size: pe.rsrc_size,
        });
        crate::unwind::register_table(self, base, &pe.runtime_functions);
        // Load dependencies from disk first (best effort; cycles are guarded
        // by the already-loaded check above).
        let deps: Vec<String> = pe.imports.iter().map(|i| i.dll.clone()).collect();
        for dep in deps {
            let dl = base_name(&dep);
            if self.find_module(&dl).is_none() && !is_builtin_dll(&dl) {
                let _ = self.load_library_from_disk(&dl);
            }
        }
        // Resolve this module's IAT against builtins + loaded guest exports.
        let _ = crate::win32::resolve_imports_at(self, &pe, base);
        // TLS directory + callbacks, then DllMain(ATTACH) (stage 9 ordering:
        // TLS callbacks run before DllMain, as the real loader does).
        self.init_tls_module(&pe, base);
        crate::ldr::sync(self);
        if entry != 0 && pe.is_dll {
            let _ = self.call_guest(entry, &[base, 1, 0]);
            self.modules[idx].attached = true;
        }
        Ok(base)
    }

    fn load_library_from_disk(&mut self, name: &str) -> Result<u64> {
        let path = crate::win32::map_guest_path(name);
        let raw = std::fs::read(&path)
            .map_err(|_| Error::Fault(format!("module not found: {name}")))?;
        self.load_dll_bytes(name, raw)
    }

    pub(crate) fn builtin_handle(&mut self, name: &str) -> u64 {
        let n = base_name(name);
        if let Some(&h) = self.builtin_modules.get(&n) { return h; }
        let h = BUILTIN_MOD_BASE + self.builtin_modules.len() as u64 * 0x1000;
        self.builtin_modules.insert(n, h);
        crate::ldr::sync(self);
        h
    }

    /// LoadLibraryA/W/Ex: already-loaded -> refcount++; builtin -> fake handle;
    /// otherwise read the DLL from disk and load it.
    pub fn load_library(&mut self, name: &str) -> u64 {
        let n = base_name(name);
        if let Some(idx) = self.find_module(&n) {
            self.modules[idx].refcount += 1;
            return self.modules[idx].base;
        }
        if is_builtin_dll(&n) { return self.builtin_handle(&n); }
        match self.load_library_from_disk(name) {
            Ok(base) => base,
            Err(_) => { self.last_error = 126; 0 } // ERROR_MOD_NOT_FOUND
        }
    }

    /// GetProcAddress by name or "#ordinal". Built-in handles resolve to thunks.
    pub fn get_proc_address(&mut self, hmod: u64, proc: &str) -> u64 {
        let thunk_base = if self.mode == 32 { THUNK_BASE32 } else { THUNK_BASE };
        if hmod >= BUILTIN_MOD_BASE && hmod < BUILTIN_MOD_BASE + 0x10_0000 {
            if let Some(id) = crate::win32::builtin_id(proc) {
                return thunk_base + id as u64 * THUNK_STRIDE;
            }
            self.last_error = 127; // ERROR_PROC_NOT_FOUND
            return 0;
        }
        if let Some(idx) = self.module_by_base(hmod) {
            let m = &self.modules[idx];
            if let Some(ord) = proc.strip_prefix('#') {
                if let Ok(o) = ord.parse::<u16>() {
                    if let Some(&va) = m.ordinals.get(&o) { return va; }
                }
            } else if let Some(&va) = m.exports.get(proc) {
                return va;
            }
        }
        self.last_error = 127; // ERROR_PROC_NOT_FOUND
        0
    }

    /// GetModuleHandle: NULL -> exe base; loaded/builtin name -> handle; else 0.
    pub fn get_module_handle(&mut self, name: &str) -> u64 {
        if name.is_empty() { return self.image_base; }
        let n = base_name(name);
        if let Some(idx) = self.find_module(&n) { return self.modules[idx].base; }
        if is_builtin_dll(&n) { return self.builtin_handle(&n); }
        0
    }

    /// FreeLibrary: decrement refcount; at zero call DllMain(DETACH).
    pub fn free_library(&mut self, hmod: u64) -> bool {
        if hmod >= BUILTIN_MOD_BASE && hmod < BUILTIN_MOD_BASE + 0x10_0000 { return true; }
        if let Some(idx) = self.module_by_base(hmod) {
            if self.modules[idx].refcount > 0 { self.modules[idx].refcount -= 1; }
            if self.modules[idx].refcount == 0 && self.modules[idx].attached {
                let entry = self.modules[idx].entry;
                let base = self.modules[idx].base;
                self.tls_callbacks(base, 0 /*DLL_PROCESS_DETACH*/);
                if entry != 0 { let _ = self.call_guest(entry, &[base, 0 /*DETACH*/, 0]); }
                self.modules[idx].attached = false;
                crate::ldr::sync(self);
            }
            return true;
        }
        self.last_error = 126;
        false
    }

    /// Resolve an import "dll!func" to a concrete address: a loaded guest
    /// export first, then a built-in thunk. None -> caller makes a stub.
    pub fn resolve_import_addr(&mut self, dll: &str, func: &str) -> Option<u64> {
        if let Some(idx) = self.find_module(dll) {
            let m = &self.modules[idx];
            if let Some(&va) = m.exports.get(func) { return Some(va); }
            if let Some(ord) = func.strip_prefix('#') {
                if let Ok(o) = ord.parse::<u16>() {
                    if let Some(&va) = m.ordinals.get(&o) { return Some(va); }
                }
            }
            return None;
        }
        if let Some(id) = crate::win32::builtin_id(func) {
            let base = if self.mode == 32 { THUNK_BASE32 } else { THUNK_BASE };
            return Some(base + id as u64 * THUNK_STRIDE);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Cpu;
    use crate::memory::GuestMemory;
    use crate::selftest::{build_dll32, dll32_fixture};

    fn test_cpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        crate::win32::register_builtins(&mut c);
        c.init_process(0x40_0000);
        c
    }

    #[test]
    fn dll_exports_call_and_dllmain_attach() {
        let mut c = test_cpu();
        let base = c.load_dll_bytes("MyDll.dll", dll32_fixture()).unwrap();
        assert_eq!(base, 0x1000_0000); // preferred base, no conflict
        assert_eq!(c.mem.r32(0x6000), 0xA7); // DllMain(PROCESS_ATTACH) ran
        let va = c.get_proc_address(base, "Add42");
        assert_eq!(va, base + 0x1000);
        assert_eq!(c.get_proc_address(base, "#1"), va); // by ordinal
        assert_eq!(c.call_guest(va, &[5]).unwrap(), 47);
        assert!(c.find_module("MYDLL.DLL").is_some()); // case-insensitive
        assert_eq!(c.get_proc_address(base, "Nope"), 0);
    }

    #[test]
    fn dll_relocates_when_base_taken() {
        let mut c = test_cpu();
        let b1 = c.load_dll_bytes("first.dll", dll32_fixture()).unwrap();
        // Second DLL prefers the same base; `GetBase` returns an absolute
        // pointer into its own image (mov eax,imm32 + HIGHLOW reloc).
        let code: Vec<u8> = vec![0xB8, 0x00, 0x10, 0x00, 0x10, 0xC3];
        let raw = build_dll32(&code, &[("GetBase", 0)], u32::MAX, &[1], 0x1000_0000);
        let b2 = c.load_dll_bytes("second.dll", raw).unwrap();
        assert_eq!(b1, 0x1000_0000);
        assert_ne!(b2, b1); // relocated
        let va = c.get_proc_address(b2, "GetBase");
        assert_eq!(c.call_guest(va, &[]).unwrap(), b2 + 0x1000); // reloc applied
    }

    #[test]
    fn builtin_modules_and_proc_address() {
        let mut c = test_cpu();
        assert_eq!(c.get_module_handle(""), 0x40_0000); // NULL -> exe
        let h = c.load_library("KERNEL32.dll");
        assert!(h >= BUILTIN_MOD_BASE);
        assert_eq!(c.load_library("kernel32.dll"), h); // same synthetic handle
        assert_eq!(c.get_module_handle("kernel32.dll"), h);
        let expect = THUNK_BASE32 + crate::win32::TH_EXITPROCESS as u64 * THUNK_STRIDE;
        assert_eq!(c.get_proc_address(h, "ExitProcess"), expect);
        assert_eq!(c.get_proc_address(h, "DefinitelyNotReal"), 0);
        assert!(c.free_library(h));
        assert_eq!(c.load_library("no_such_dll_anywhere.dll"), 0); // not on disk
        assert_eq!(c.last_error, 126);
    }

    #[test]
    fn dll_refcount_and_detach() {
        let mut c = test_cpu();
        let base = c.load_dll_bytes("mydll.dll", dll32_fixture()).unwrap();
        let idx = c.find_module("mydll.dll").unwrap();
        assert_eq!(c.modules[idx].refcount, 1);
        assert_eq!(c.load_library("mydll.dll"), base); // refcount++
        assert_eq!(c.modules[idx].refcount, 2);
        assert!(c.free_library(base));
        assert_eq!(c.mem.r32(0x6000), 0xA7); // still attached
        assert!(c.free_library(base));      // drops to 0 -> DETACH
        assert_eq!(c.modules[idx].refcount, 0);
        assert_eq!(c.mem.r32(0x6000), 0xD7); // DllMain(PROCESS_DETACH) ran
    }
}
