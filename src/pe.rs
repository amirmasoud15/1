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
        let _ = reloc_rva;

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

        // ARM64EC: AMD64 machine with a CHPE load-config pointer.
        let arm64ec = machine == IMAGE_FILE_MACHINE_AMD64 && detect_chpe(&raw, opt, pe32plus, &sections);

        Ok(PeFile {
            arch, machine, arm64ec, subsystem, image_base, entry_rva,
            size_of_image, sections, imports, raw,
        })
    }

    pub fn entry_address(&self) -> u64 { self.image_base + self.entry_rva as u64 }

    /// Map the image into guest memory at its preferred base. Returns entry VA.
    pub fn load_into(&self, mem: &mut GuestMemory) -> u64 {
        let base = self.image_base;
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
        self.entry_address()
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
}
