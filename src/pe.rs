//! PE (Windows .exe/.dll) parser and loader — from scratch, no Wine.
//!
//! Reads the DOS/COFF/optional headers, section table, import directory and
//! relocations, then maps the image into guest memory. Architecture is detected
//! from the COFF machine field (x86 / x64 / ARM64 / ARM64EC).

use crate::error::{Error, Result};
use crate::memory::GuestMemory;

pub const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
pub const IMAGE_FILE_MACHINE_ARM64: u16 = 0xaa64;
pub const IMAGE_FILE_MACHINE_ARMNT: u16 = 0x01c4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch { X86, X64, Arm64, Arm32, Unknown(u16) }

impl Arch {
    pub fn from_machine(m: u16) -> Arch {
        match m {
            IMAGE_FILE_MACHINE_I386 => Arch::X86,
            IMAGE_FILE_MACHINE_AMD64 => Arch::X64,
            IMAGE_FILE_MACHINE_ARM64 => Arch::Arm64,
            IMAGE_FILE_MACHINE_ARMNT => Arch::Arm32,
            other => Arch::Unknown(other),
        }
    }
    pub fn bits(&self) -> u8 {
        match self { Arch::X86 | Arch::Arm32 => 32, Arch::X64 | Arch::Arm64 => 64, _ => 0 }
    }
    pub fn name(&self) -> String {
        match self {
            Arch::X86 => "x86".into(), Arch::X64 => "x64".into(),
            Arch::Arm64 => "arm64".into(), Arch::Arm32 => "arm32".into(),
            Arch::Unknown(m) => format!("machine-0x{m:04x}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_ptr: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub dll: String,
    pub functions: Vec<String>,
    /// RVA of the Import Address Table (FirstThunk) for this DLL.
    pub iat_rva: u32,
}

/// Delay-load import (directory 13): resolved eagerly by the loader (stage 9).
#[derive(Debug, Clone)]
pub struct DelayImport {
    pub dll: String,
    pub functions: Vec<String>,
    pub iat_rva: u32,
    pub hmod_rva: u32,
}

/// Bound import (directory 11): pre-bound module reference (stage 12). The IAT
/// is already filled by normal import resolution, so binding is a validation
/// pass; we expose the descriptors for diagnostics and loader completeness.
#[derive(Debug, Clone)]
pub struct BoundImport {
    pub module: String,
    pub timestamp: u32,
}

#[derive(Debug, Clone)]
pub struct Export {
    /// Empty for ordinal-only exports.
    pub name: String,
    pub ordinal: u16,
    /// RVA of the function (or forwarder string RVA if `forwarder` is set).
    pub rva: u32,
    /// Some("OTHERDLL.Func") when this export forwards to another module.
    pub forwarder: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PeFile {
    pub arch: Arch,
    pub machine: u16,
    pub arm64ec: bool,
    pub subsystem: u16,
    pub image_base: u64,
    pub entry_rva: u32,
    pub size_of_image: u32,
    pub sections: Vec<Section>,
    pub imports: Vec<Import>,
    /// Export table (for DLLs): named/ordinal functions + forwarders.
    pub exports: Vec<Export>,
    /// True when the COFF header marks this image as a DLL (IMAGE_FILE_DLL).
    pub is_dll: bool,
    /// Base-relocation directory (RVA + size); applied when the image is not
    /// loaded at its preferred `image_base` (DLLs, ASLR).
    pub reloc_rva: u32,
    pub reloc_size: u32,
    /// True when the DLL can be relocated (IMAGE_FILE_DLL / DYNAMIC_BASE).
    pub has_relocs: bool,
    /// Exception directory (.pdata): (BeginAddress, EndAddress, UnwindInfo) RVAs.
    pub runtime_functions: Vec<(u32, u32, u32)>,
    /// TLS directory: raw-data RVA range, index RVA, callback VAs (stage 9).
    pub tls_data_rva: u32,
    pub tls_data_size: u32,
    pub tls_index_rva: u32,
    pub tls_zero_fill: u32,
    pub tls_callbacks: Vec<u64>,
    /// Resource directory (.rsrc) RVA + size (stage 9).
    pub rsrc_rva: u32,
    pub rsrc_size: u32,
    /// Delay-load imports (stage 9).
    pub delay_imports: Vec<DelayImport>,
    /// Bound imports (directory 11, stage 12).
    pub bound_imports: Vec<BoundImport>,
    pub raw: Vec<u8>,
}

fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3], b[o+4], b[o+5], b[o+6], b[o+7]])
}

impl PeFile {
    pub fn parse(raw: Vec<u8>) -> Result<PeFile> {
        if raw.len() < 64 || &raw[0..2] != b"MZ" {
            return Err(Error::BadPe("missing MZ signature".into()));
        }
        let e_lfanew = rd32(&raw, 0x3c) as usize;
        if e_lfanew + 24 > raw.len() || &raw[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
            return Err(Error::BadPe("missing PE signature".into()));
        }
        let coff = e_lfanew + 4;
        let machine = rd16(&raw, coff);
        let characteristics = rd16(&raw, coff + 18);
        let is_dll = characteristics & 0x2000 != 0; // IMAGE_FILE_DLL
        let nsections = rd16(&raw, coff + 2) as usize;
        let opt_size = rd16(&raw, coff + 16) as usize;
        let opt = coff + 20;
        if opt + opt_size > raw.len() {
            return Err(Error::BadPe("truncated optional header".into()));
        }
        let magic = rd16(&raw, opt);
        let pe32plus = magic == 0x20b;
        let arch = Arch::from_machine(machine);
        let entry_rva = rd32(&raw, opt + 16);
        let image_base = if pe32plus { rd64(&raw, opt + 24) } else { rd32(&raw, opt + 28) as u64 };
        let size_of_image = rd32(&raw, opt + 56);
        let subsystem = rd16(&raw, opt + 68);

        // data directories start at opt+96 (PE32) / opt+112 (PE32+)
        let dd = opt + if pe32plus { 112 } else { 96 };
        let import_rva = rd32(&raw, dd + 8);      // directory[1] = import
        let import_size = rd32(&raw, dd + 12);
        let reloc_rva = rd32(&raw, dd + 5 * 8);   // directory[5] = base reloc
        let reloc_size = rd32(&raw, dd + 5 * 8 + 4);
        let has_relocs = reloc_rva != 0 && reloc_size != 0;
        let pdata_rva = rd32(&raw, dd + 3 * 8);   // directory[3] = exception
        let pdata_size = rd32(&raw, dd + 3 * 8 + 4);
        let rsrc_rva = rd32(&raw, dd + 2 * 8);    // directory[2] = resource
        let rsrc_size = rd32(&raw, dd + 2 * 8 + 4);
        let tls_rva = rd32(&raw, dd + 9 * 8);     // directory[9] = TLS
        let did_rva = rd32(&raw, dd + 13 * 8);    // directory[13] = delay import

        // section table
        let sec_start = opt + opt_size;
        let mut sections = Vec::new();
        for i in 0..nsections {
            let s = sec_start + i * 40;
            if s + 40 > raw.len() { break; }
            let name_bytes = &raw[s..s + 8];
            let name = String::from_utf8_lossy(
                &name_bytes[..name_bytes.iter().position(|&c| c == 0).unwrap_or(8)]
            ).to_string();
            sections.push(Section {
                name,
                virtual_size: rd32(&raw, s + 8),
                virtual_address: rd32(&raw, s + 12),
                raw_size: rd32(&raw, s + 16),
                raw_ptr: rd32(&raw, s + 20),
                characteristics: rd32(&raw, s + 36),
            });
        }

        let rva_to_off = |rva: u32| -> Option<usize> {
            for sec in &sections {
                if rva >= sec.virtual_address && rva < sec.virtual_address + sec.raw_size.max(sec.virtual_size) {
                    return Some((sec.raw_ptr + (rva - sec.virtual_address)) as usize);
                }
            }
            None
        };

        // .pdata RUNTIME_FUNCTION array (x64 table SEH).
        let mut runtime_functions = Vec::new();
        if pdata_rva != 0 && pdata_size >= 12 {
            if let Some(mut off) = rva_to_off(pdata_rva) {
                let n = (pdata_size / 12) as usize;
                for _ in 0..n.min(65536) {
                    if off + 12 > raw.len() { break; }
                    let b = rd32(&raw, off);
                    let e = rd32(&raw, off + 4);
                    let u = rd32(&raw, off + 8);
                    if b == 0 && e == 0 { break; }
                    runtime_functions.push((b, e, u));
                    off += 12;
                }
            }
        }

        // TLS directory (fields are VAs, not RVAs).
        let mut tls_data_rva = 0u32;
        let mut tls_data_size = 0u32;
        let mut tls_index_rva = 0u32;
        let mut tls_zero_fill = 0u32;
        let mut tls_callbacks = Vec::new();
        if tls_rva != 0 {
            if let Some(toff) = rva_to_off(tls_rva) {
                let stride = if pe32plus { 8usize } else { 4 };
                let rdva = |o: usize| -> u64 { if pe32plus { rd64(&raw, o) } else { rd32(&raw, o) as u64 } };
                if toff + stride * 5 <= raw.len() {
                    let start = rdva(toff);
                    let end = rdva(toff + stride);
                    let index_va = rdva(toff + stride * 2);
                    let cb_va = rdva(toff + stride * 3);
                    tls_zero_fill = rd32(&raw, toff + stride * 4);
                    if start >= image_base && end >= start {
                        tls_data_rva = (start - image_base) as u32;
                        tls_data_size = (end - start) as u32;
                    }
                    if index_va >= image_base { tls_index_rva = (index_va - image_base) as u32; }
                    if cb_va >= image_base {
                        if let Some(mut coff) = rva_to_off((cb_va - image_base) as u32) {
                            for _ in 0..256 {
                                if coff + stride > raw.len() { break; }
                                let cb = rdva(coff);
                                if cb == 0 { break; }
                                tls_callbacks.push(cb);
                                coff += stride;
                            }
                        }
                    }
                }
            }
        }

        // Delay-import descriptors (ImgDelayDescr, 32 bytes each).
        let mut delay_imports = Vec::new();
        if did_rva != 0 {
            if let Some(mut off) = rva_to_off(did_rva) {
                for _ in 0..4096 {
                    if off + 32 > raw.len() { break; }
                    let attrs = rd32(&raw, off);
                    let name_r = rd32(&raw, off + 4);
                    let hmod_r = rd32(&raw, off + 8);
                    let iat_r = rd32(&raw, off + 12);
                    let int_r = rd32(&raw, off + 16);
                    if name_r == 0 && iat_r == 0 { break; }
                    // attrs bit0 = 1: addresses are RVAs; old format: VAs.
                    let to_rva = |v: u32| -> u32 {
                        if attrs & 1 != 0 { v } else { v.wrapping_sub(image_base as u32) }
                    };
                    let dll = read_cstr(&raw, rva_to_off(to_rva(name_r)));
                    let mut functions = Vec::new();
                    let thunk_rva = if int_r != 0 { to_rva(int_r) } else { to_rva(iat_r) };
                    if let Some(mut toff) = rva_to_off(thunk_rva) {
                        loop {
                            let entry = if pe32plus { rd64(&raw, toff) } else { rd32(&raw, toff) as u64 };
                            if entry == 0 { break; }
                            let ordinal_flag = if pe32plus { 1u64 << 63 } else { 1u64 << 31 };
                            if entry & ordinal_flag != 0 {
                                functions.push(format!("#{}", entry & 0xffff));
                            } else if let Some(h) = rva_to_off((entry & 0x7fff_ffff) as u32) {
                                functions.push(read_cstr(&raw, Some(h + 2)));
                            }
                            toff += if pe32plus { 8 } else { 4 };
                            if toff + 8 > raw.len() { break; }
                        }
                    }
                    delay_imports.push(DelayImport {
                        dll, functions, iat_rva: to_rva(iat_r), hmod_rva: to_rva(hmod_r),
                    });
                    off += 32;
                }
            }
        }

        // bound imports (directory 11)
        let bound_rva = rd32(&raw, dd + 11 * 8);
        let mut bound_imports = Vec::new();
        if bound_rva != 0 {
            if let Some(base_off) = rva_to_off(bound_rva) {
                let mut off = base_off;
                for _ in 0..4096 {
                    if off + 8 > raw.len() { break; }
                    let ts = rd32(&raw, off);
                    let name_off = rd16(&raw, off + 4) as usize;
                    let nrefs = rd16(&raw, off + 6) as usize;
                    if ts == 0 && name_off == 0 && nrefs == 0 { break; }
                    let module = read_cstr(&raw, Some(base_off + name_off));
                    bound_imports.push(BoundImport { module, timestamp: ts });
                    off += 8 + nrefs * 8; // skip IMAGE_BOUND_FORWARDER_REFs
                }
            }
        }

        // imports
        let mut imports = Vec::new();
        if import_rva != 0 && import_size != 0 {
            if let Some(mut off) = rva_to_off(import_rva) {
                loop {
                    if off + 20 > raw.len() { break; }
                    let orig_first_thunk = rd32(&raw, off);
                    let name_rva = rd32(&raw, off + 12);
                    let first_thunk = rd32(&raw, off + 16);
                    if name_rva == 0 && first_thunk == 0 { break; }
                    let dll = read_cstr(&raw, rva_to_off(name_rva));
                    let mut functions = Vec::new();
                    let thunk_rva = if orig_first_thunk != 0 { orig_first_thunk } else { first_thunk };
                    if let Some(mut toff) = rva_to_off(thunk_rva) {
                        loop {
                            let entry = if pe32plus { rd64(&raw, toff) } else { rd32(&raw, toff) as u64 };
                            if entry == 0 { break; }
                            let ordinal_flag = if pe32plus { 1u64 << 63 } else { 1u64 << 31 };
                            if entry & ordinal_flag != 0 {
                                functions.push(format!("#{}", entry & 0xffff));
                            } else {
                                let hint_name = rva_to_off((entry & 0x7fff_ffff) as u32);
                                if let Some(h) = hint_name {
                                    functions.push(read_cstr(&raw, Some(h + 2)));
                                }
                            }
                            toff += if pe32plus { 8 } else { 4 };
                            if toff + 8 > raw.len() { break; }
                        }
                    }
                    imports.push(Import { dll, functions, iat_rva: first_thunk });
                    off += 20;
                }
            }
        }

        // exports (directory[0]) — the DLL's public functions.
        let export_rva = rd32(&raw, dd);
        let export_size = rd32(&raw, dd + 4);
        let mut exports = Vec::new();
        if export_rva != 0 && export_size != 0 {
            if let Some(eoff) = rva_to_off(export_rva) {
                if eoff + 40 <= raw.len() {
                    let ord_base = rd32(&raw, eoff + 16);
                    let nfuncs = rd32(&raw, eoff + 20) as usize;
                    let nnames = rd32(&raw, eoff + 24) as usize;
                    let eat = rd32(&raw, eoff + 28);
                    let names = rd32(&raw, eoff + 32);
                    let ords = rd32(&raw, eoff + 36);
                    // One entry per function; names filled in below.
                    for i in 0..nfuncs.min(65536) {
                        let frva = match rva_to_off(eat + i as u32 * 4) {
                            Some(o) if o + 4 <= raw.len() => rd32(&raw, o),
                            _ => 0,
                        };
                        if frva == 0 { continue; }
                        // Forwarder: the RVA points inside the export directory.
                        let forwarder = if frva >= export_rva && frva < export_rva + export_size {
                            Some(read_cstr(&raw, rva_to_off(frva)))
                        } else { None };
                        exports.push(Export {
                            name: String::new(),
                            ordinal: (ord_base + i as u32) as u16,
                            rva: frva,
                            forwarder,
                        });
                    }
                    // Map names -> function index via the ordinal table.
                    for j in 0..nnames.min(65536) {
                        let np = match rva_to_off(names + j as u32 * 4) {
                            Some(o) if o + 4 <= raw.len() => rd32(&raw, o),
                            _ => continue,
                        };
                        let oi = match rva_to_off(ords + j as u32 * 2) {
                            Some(o) if o + 2 <= raw.len() => rd16(&raw, o) as usize,
                            _ => continue,
                        };
                        let nm = read_cstr(&raw, rva_to_off(np));
                        if let Some(e) = exports.get_mut(oi) { e.name = nm; }
                    }
                }
            }
        }

        // ARM64EC: AMD64 machine with a CHPE load-config pointer.
        let arm64ec = machine == IMAGE_FILE_MACHINE_AMD64 && detect_chpe(&raw, opt, pe32plus, &sections);

        Ok(PeFile {
            arch, machine, arm64ec, subsystem, image_base, entry_rva,
            size_of_image, sections, imports, exports, is_dll,
            reloc_rva, reloc_size, has_relocs,
            runtime_functions, tls_data_rva, tls_data_size, tls_index_rva,
            tls_zero_fill, tls_callbacks, rsrc_rva, rsrc_size, delay_imports, bound_imports, raw,
        })
    }

    /// Identify a file's container format for friendly CLI diagnostics.
    pub fn sniff_format(raw: &[u8]) -> &'static str {
        if raw.len() >= 4 && &raw[0..4] == b"\x7fELF" { return "Linux ELF (not a Windows program)"; }
        if raw.len() >= 4 {
            let m = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            if m == 0xFEED_FACE || m == 0xFEED_FACF || m == 0xCEFA_EDFE || m == 0xCFFA_EDFE {
                return "macOS Mach-O (not a Windows program)";
            }
        }
        if raw.len() >= 2 && &raw[0..2] == b"#!" { return "shell script (not a Windows program)"; }
        if raw.len() >= 2 && &raw[0..2] == b"PK" { return "ZIP archive (not a Windows program)"; }
        if raw.len() >= 2 && &raw[0..2] == b"MZ" {
            if raw.len() >= 0x40 {
                let off = rd32(raw, 0x3c) as usize;
                if off + 4 <= raw.len() {
                    if &raw[off..off + 4] == b"PE\0\0" { return "Windows PE (PE32/PE32+)"; }
                    if &raw[off..off + 2] == b"NE" { return "16-bit Windows NE (not supported)"; }
                    if &raw[off..off + 2] == b"LE" { return "LE/LX executable (not supported)"; }
                }
            }
            return "DOS MZ executable (16-bit, not supported)";
        }
        "unknown format"
    }

    pub fn entry_address(&self) -> u64 { self.image_base + self.entry_rva as u64 }

    /// Map an RVA to a file offset in `raw` (None if outside every section).
    pub fn rva_to_off(&self, rva: u32) -> Option<usize> {
        for sec in &self.sections {
            if rva >= sec.virtual_address && rva < sec.virtual_address + sec.raw_size.max(sec.virtual_size) {
                return Some((sec.raw_ptr + (rva - sec.virtual_address)) as usize);
            }
        }
        None
    }

    /// Read a NUL-terminated ASCII string at an RVA.
    pub fn cstr_at(&self, rva: u32) -> String {
        match self.rva_to_off(rva) {
            Some(off) => {
                let mut out = Vec::new();
                for i in 0..4096 {
                    if off + i >= self.raw.len() { break; }
                    let c = self.raw[off + i];
                    if c == 0 { break; }
                    out.push(c);
                }
                String::from_utf8_lossy(&out).to_string()
            }
            None => String::new(),
        }
    }

    /// Map the image into guest memory at its preferred base. Returns entry VA.
    pub fn load_into(&self, mem: &mut GuestMemory) -> u64 {
        self.load_into_base(mem, self.image_base)
    }

    /// Map the image at an arbitrary `base` and apply base relocations when it
    /// differs from the preferred `image_base` (needed for DLLs and ASLR).
    /// Returns the entry-point VA at the chosen base.
    pub fn load_into_base(&self, mem: &mut GuestMemory, base: u64) -> u64 {
        // headers
        let hdr_len = self.sections.first().map(|s| s.virtual_address as usize).unwrap_or(0x1000);
        let hdr = &self.raw[..hdr_len.min(self.raw.len())];
        mem.write(base, hdr);
        for sec in &self.sections {
            let dst = base + sec.virtual_address as u64;
            let raw_off = sec.raw_ptr as usize;
            let raw_len = (sec.raw_size as usize).min(self.raw.len().saturating_sub(raw_off));
            if raw_len > 0 {
                mem.write(dst, &self.raw[raw_off..raw_off + raw_len]);
            }
            // zero-fill virtual tail
            if sec.virtual_size > sec.raw_size {
                let tail = (sec.virtual_size - sec.raw_size) as u64;
                mem.map(dst + sec.raw_size as u64, tail);
            }
        }
        let delta = base.wrapping_sub(self.image_base);
        if delta != 0 && self.has_relocs {
            self.apply_relocations(mem, base, delta);
        }
        base + self.entry_rva as u64
    }

    /// Walk the `.reloc` directory and fix up absolute addresses by `delta`.
    /// Handles HIGHLOW (32-bit), DIR64 (64-bit) and the 16-bit HIGH/LOW/HIGHADJ
    /// forms; ABSOLUTE entries are padding and skipped.
    fn apply_relocations(&self, mem: &mut GuestMemory, base: u64, delta: u64) {
        let dir = base + self.reloc_rva as u64;
        let mut pos: u64 = 0;
        let end = self.reloc_size as u64;
        let mut guard = 0;
        while pos + 8 <= end && guard < 1_000_000 {
            guard += 1;
            let page_rva = mem.load32(dir + pos) as u64;
            let block_size = mem.load32(dir + pos + 4) as u64;
            if block_size < 8 || pos + block_size > end { break; }
            let n = (block_size - 8) / 2;
            let mut i: u64 = 0;
            while i < n {
                let entry = mem.load16(dir + pos + 8 + i * 2);
                let ty = entry >> 12;
                let off = (entry & 0x0FFF) as u64;
                let target = base + page_rva + off;
                i += 1;
                match ty {
                    0 => {} // IMAGE_REL_BASED_ABSOLUTE — padding
                    3 => {  // IMAGE_REL_BASED_HIGHLOW (32-bit)
                        let v = mem.load32(target) as u32;
                        mem.store32(target, v.wrapping_add(delta as u32));
                    }
                    10 => { // IMAGE_REL_BASED_DIR64 (64-bit)
                        let v = mem.load64(target);
                        mem.store64(target, v.wrapping_add(delta));
                    }
                    1 => {  // IMAGE_REL_BASED_HIGH (high 16 of a 32-bit value)
                        let v = mem.load32(target);
                        let hi = ((v >> 16) as u16).wrapping_add((delta >> 16) as u16);
                        mem.store32(target, (v & 0xFFFF) | ((hi as u32) << 16));
                    }
                    2 => {  // IMAGE_REL_BASED_LOW (low 16 of a 32-bit value)
                        let v = mem.load32(target);
                        let lo = (v as u16).wrapping_add(delta as u16);
                        mem.store32(target, (v & 0xFFFF_0000) | lo as u32);
                    }
                    4 => {  // IMAGE_REL_BASED_HIGHADJ (high 16, next entry is low)
                        // The following entry holds the low 16 bits; consume it
                        // so it is not re-parsed as a standalone relocation.
                        if i < n {
                            let next = mem.load16(dir + pos + 8 + i * 2) as u32;
                            i += 1;
                            let v = mem.load32(target);
                            let full = (((v >> 16) as u32) << 16) | next;
                            let adjusted = full.wrapping_add(delta as u32);
                            mem.store32(target, (v & 0xFFFF) | (adjusted & 0xFFFF_0000));
                        }
                    }
                    _ => {} // unknown type — ignore (forward-compatible)
                }
            }
            pos += block_size;
        }
    }
}

fn read_cstr(raw: &[u8], off: Option<usize>) -> String {
    let Some(mut o) = off else { return String::new(); };
    let mut out = Vec::new();
    while o < raw.len() && raw[o] != 0 {
        out.push(raw[o]);
        o += 1;
        if out.len() > 512 { break; }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn detect_chpe(raw: &[u8], opt: usize, pe32plus: bool, sections: &[Section]) -> bool {
    let dd = opt + if pe32plus { 112 } else { 96 };
    if dd + 11 * 8 > raw.len() { return false; }
    let lc_rva = rd32(raw, dd + 10 * 8);
    if lc_rva == 0 { return false; }
    // find file offset of load config
    let mut off = None;
    for sec in sections {
        if lc_rva >= sec.virtual_address {
            off = Some((sec.raw_ptr + (lc_rva - sec.virtual_address)) as usize);
        }
    }
    let Some(o) = off else { return false; };
    // IMAGE_LOAD_CONFIG_DIRECTORY64.HybridMetadataPointer (CHPE) at +0xC8
    if o + 0xD0 > raw.len() { return false; }
    rd64(raw, o + 0xC8) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pe(machine: u16, magic: u16) -> Vec<u8> {
        let mut dos = vec![0u8; 0x80];
        dos[0..2].copy_from_slice(b"MZ");
        dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        let opt_size = 240u16;
        let mut coff = Vec::new();
        coff.extend_from_slice(b"PE\0\0");
        coff.extend_from_slice(&machine.to_le_bytes());
        coff.extend_from_slice(&0u16.to_le_bytes()); // nsections
        coff.extend_from_slice(&[0u8; 12]);
        coff.extend_from_slice(&opt_size.to_le_bytes());
        coff.extend_from_slice(&0x22u16.to_le_bytes());
        let mut opt = vec![0u8; opt_size as usize];
        opt[0..2].copy_from_slice(&magic.to_le_bytes());
        opt[68..70].copy_from_slice(&2u16.to_le_bytes()); // subsystem GUI
        let mut out = dos;
        out.extend(coff);
        out.extend(opt);
        out
    }

    #[test]
    fn bound_import_directory_parsed_and_runs() {
        // xor ecx,ecx ; call [rip+IAT.ExitProcess] ; hlt
        let mut code = vec![0x31, 0xC9];
        let callpos = code.len();
        code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]);
        code.push(0xF4);
        // msg blob: a bound import descriptor + module name + zero terminator.
        let mut msg = Vec::new();
        let bound_off = msg.len();
        // Descriptors are contiguous (terminated by a zero entry); strings follow.
        msg.extend_from_slice(&0x1234_5678u32.to_le_bytes()); // TimeDateStamp
        msg.extend_from_slice(&16u16.to_le_bytes());          // OffsetModuleName -> string area
        msg.extend_from_slice(&0u16.to_le_bytes());           // NumberOfModuleForwarderRefs
        msg.extend_from_slice(&[0u8; 8]);                     // terminator descriptor
        msg.extend_from_slice(b"kernel32.dll\0");
        let imports: &[(&str, &[&str])] = &[("kernel32.dll", &["ExitProcess"])];
        let (raw0, sec_rva, msg_off) = crate::selftest::build_pe(&code, &msg, imports);
        let pe0 = PeFile::parse(raw0).unwrap();
        let iat = pe0.image_base + pe0.imports[0].iat_rva as u64;
        let rip = pe0.image_base + sec_rva as u64 + callpos as u64 + 6;
        code[callpos + 2..callpos + 6].copy_from_slice(&((iat as i64 - rip as i64) as i32 as u32).to_le_bytes());
        let (mut raw, sec_rva, msg_off) = crate::selftest::build_pe(&code, &msg, imports);
        // Patch data directory[11] (bound import): opt @ 0x98, dd = opt+112.
        let dd = 0x98usize + 112;
        let bound_rva = sec_rva + msg_off as u32 + bound_off as u32;
        raw[dd + 88..dd + 92].copy_from_slice(&bound_rva.to_le_bytes());
        raw[dd + 92..dd + 96].copy_from_slice(&16u32.to_le_bytes());
        let pe = PeFile::parse(raw.clone()).unwrap();
        assert_eq!(pe.bound_imports.len(), 1);
        assert_eq!(pe.bound_imports[0].module, "kernel32.dll");
        assert_eq!(pe.bound_imports[0].timestamp, 0x1234_5678);
        // The image still loads and runs (IAT bound via the normal import dir).
        let rep = crate::run_pe_bytes_opts(raw, false, 1_000_000, true).unwrap();
        assert_eq!(rep.exit_code, Some(0));
    }

    #[test]
    fn detect_x64() {
        let pe = PeFile::parse(make_pe(IMAGE_FILE_MACHINE_AMD64, 0x20b)).unwrap();
        assert_eq!(pe.arch, Arch::X64);
        assert_eq!(pe.arch.bits(), 64);
        assert_eq!(pe.subsystem, 2);
    }

    #[test]
    fn detect_x86() {
        let pe = PeFile::parse(make_pe(IMAGE_FILE_MACHINE_I386, 0x10b)).unwrap();
        assert_eq!(pe.arch, Arch::X86);
        assert_eq!(pe.arch.bits(), 32);
    }

    #[test]
    fn detect_arm64() {
        let pe = PeFile::parse(make_pe(IMAGE_FILE_MACHINE_ARM64, 0x20b)).unwrap();
        assert_eq!(pe.arch, Arch::Arm64);
    }

    #[test]
    fn reject_non_pe() {
        assert!(PeFile::parse(b"not a pe file at all".to_vec()).is_err());
    }

    #[test]
    fn load_maps_entry() {
        let mut raw = make_pe(IMAGE_FILE_MACHINE_AMD64, 0x20b);
        // image base 0x140000000 at opt+24 ; opt starts at 0x80+4+20=0x9c
        let opt = 0x80 + 4 + 20;
        raw[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        raw[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // entry rva
        let pe = PeFile::parse(raw).unwrap();
        let mut mem = GuestMemory::new();
        let entry = pe.load_into(&mut mem);
        assert_eq!(entry, 0x1_4000_1000);
    }

    /// Build a PE32+ with one section holding a DIR64 pointer, a HIGHLOW dword,
    /// and a `.reloc` directory that fixes both up.
    fn make_pe_with_reloc() -> Vec<u8> {
        // section data (RVA 0x1000, file offset 0x400)
        let mut sec = vec![0u8; 28];
        sec[0..8].copy_from_slice(&0x1_4000_2000u64.to_le_bytes()); // DIR64 target @rva 0x1000
        sec[8..12].copy_from_slice(&0x0000_3000u32.to_le_bytes());  // HIGHLOW target @rva 0x1008
        sec[16..20].copy_from_slice(&0x1000u32.to_le_bytes());      // reloc block PageRVA
        sec[20..24].copy_from_slice(&12u32.to_le_bytes());          // BlockSize (8 + 2*2)
        sec[24..26].copy_from_slice(&0xA000u16.to_le_bytes());      // DIR64, offset 0
        sec[26..28].copy_from_slice(&0x3008u16.to_le_bytes());      // HIGHLOW, offset 8
        make_pe_reloc_sec(sec)
    }

    /// Wrap a section blob (data @0x1000, reloc block @0x1010) into a PE64.
    fn make_pe_reloc_sec(sec: Vec<u8>) -> Vec<u8> {
        let image_base = 0x1_4000_0000u64;
        let sec_len = sec.len() as u32;
        let mut dos = vec![0u8; 0x80];
        dos[0..2].copy_from_slice(b"MZ");
        dos[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        let mut coff = Vec::new();
        coff.extend_from_slice(b"PE\0\0");
        coff.extend_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes());
        coff.extend_from_slice(&1u16.to_le_bytes());   // nsections
        coff.extend_from_slice(&[0u8; 12]);
        coff.extend_from_slice(&240u16.to_le_bytes()); // opt size
        coff.extend_from_slice(&0x22u16.to_le_bytes());
        let mut opt = vec![0u8; 240];
        opt[0..2].copy_from_slice(&0x20bu16.to_le_bytes());
        opt[16..20].copy_from_slice(&0x1000u32.to_le_bytes());      // entry rva
        opt[24..32].copy_from_slice(&image_base.to_le_bytes());
        opt[56..60].copy_from_slice(&0x2000u32.to_le_bytes());      // size of image
        opt[68..70].copy_from_slice(&3u16.to_le_bytes());           // console
        let dd = 112;
        opt[dd + 5 * 8..dd + 5 * 8 + 4].copy_from_slice(&0x1010u32.to_le_bytes()); // reloc rva
        let reloc_size = sec_len - 16;
        opt[dd + 5 * 8 + 4..dd + 5 * 8 + 8].copy_from_slice(&reloc_size.to_le_bytes()); // reloc size
        let mut sh = vec![0u8; 40];
        sh[0..5].copy_from_slice(b".text");
        sh[8..12].copy_from_slice(&sec_len.to_le_bytes()); // virtual size
        sh[12..16].copy_from_slice(&0x1000u32.to_le_bytes());
        sh[16..20].copy_from_slice(&sec_len.to_le_bytes()); // raw size
        sh[20..24].copy_from_slice(&0x400u32.to_le_bytes());
        sh[36..40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        let mut raw = dos;
        raw.extend(coff); raw.extend(opt); raw.extend(sh);
        while raw.len() < 0x400 { raw.push(0); }
        raw.extend(sec);
        raw
    }

    #[test]
    fn reloc_dir64_and_highlow() {
        let pe = PeFile::parse(make_pe_with_reloc()).unwrap();
        assert!(pe.has_relocs);
        assert_eq!(pe.reloc_rva, 0x1010);
        // Load at a non-preferred base: delta = 0x40000000.
        let mut mem = GuestMemory::new();
        let new_base = 0x1_8000_0000u64;
        let entry = pe.load_into_base(&mut mem, new_base);
        assert_eq!(entry, new_base + 0x1000);
        // DIR64 pointer 0x140002000 + 0x40000000 = 0x180002000
        assert_eq!(mem.load64(new_base + 0x1000), 0x1_8000_2000);
        // HIGHLOW dword 0x3000 + 0x40000000 = 0x40003000
        assert_eq!(mem.load32(new_base + 0x1008), 0x4000_3000);
    }

    #[test]
    fn reloc_preferred_base_is_noop() {
        let pe = PeFile::parse(make_pe_with_reloc()).unwrap();
        let mut mem = GuestMemory::new();
        let entry = pe.load_into(&mut mem); // preferred base, delta = 0
        assert_eq!(entry, 0x1_4000_1000);
        assert_eq!(mem.load64(0x1_4000_1000), 0x1_4000_2000); // unchanged
        assert_eq!(mem.load32(0x1_4000_1008), 0x3000);
    }

    #[test]
    fn reloc_highadj_consumes_low_entry() {
        // HIGHADJ at offset 0, its low-word companion, then a HIGHLOW at
        // offset 8. The companion 0x3000 is HIGHLOW-shaped: if the loader
        // fails to consume it, it re-applies delta to offset 0 and corrupts
        // the high word — so this test proves the skip, not just the math.
        let mut sec = vec![0u8; 32];
        // target dword @rva 0x1000: high=0x1234, low stored in image=0x0000
        sec[0..4].copy_from_slice(&0x1234_0000u32.to_le_bytes());
        sec[8..12].copy_from_slice(&0x0000_5000u32.to_le_bytes()); // HIGHLOW target
        sec[16..20].copy_from_slice(&0x1000u32.to_le_bytes());     // PageRVA
        sec[20..24].copy_from_slice(&14u32.to_le_bytes());         // 8 + 3*2
        sec[24..26].copy_from_slice(&0x4000u16.to_le_bytes());     // HIGHADJ off 0
        sec[26..28].copy_from_slice(&0x3000u16.to_le_bytes());     // companion low
        sec[28..30].copy_from_slice(&0x3008u16.to_le_bytes());     // HIGHLOW off 8
        let pe = PeFile::parse(make_pe_reloc_sec(sec)).unwrap();
        let mut mem = GuestMemory::new();
        let new_base = 0x1_4001_0000u64; // delta = 0x10000
        pe.load_into_base(&mut mem, new_base);
        // full = 0x12343000 + 0x10000 = 0x12353000 → high 0x1235 written back
        assert_eq!(mem.load32(new_base + 0x1000) >> 16, 0x1235);
        // trailing HIGHLOW still applied: 0x5000 + 0x10000
        assert_eq!(mem.load32(new_base + 0x1008), 0x0001_5000);
    }
}
