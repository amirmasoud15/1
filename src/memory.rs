//! Guest physical memory: sparse, page-based (4 KiB pages).
//!
//! A Windows process sees a flat 64-bit address space. We back it with a map of
//! pages so arbitrary image bases (e.g. 0x1_4000_0000) and stacks work without
//! allocating gigabytes. This is the single memory model shared by the CPU,
//! the PE loader and the Win32 layer — one unified abstraction.

use std::collections::HashMap;

pub const PAGE: u64 = 4096;
pub const MASK64: u64 = u64::MAX;

#[derive(Default)]
pub struct GuestMemory {
    pages: HashMap<u64, Box<[u8; PAGE as usize]>>,
}

impl GuestMemory {
    pub fn new() -> Self {
        Self { pages: HashMap::new() }
    }

    fn page_mut(&mut self, addr: u64) -> (&mut [u8; PAGE as usize], usize) {
        let base = addr & !(PAGE - 1);
        let off = (addr - base) as usize;
        let entry = self.pages.entry(base).or_insert_with(|| Box::new([0u8; PAGE as usize]));
        // Safety-free: return a mutable ref plus offset.
        (entry, off)
    }

    fn page_ref(&self, addr: u64) -> Option<(&[u8; PAGE as usize], usize)> {
        let base = addr & !(PAGE - 1);
        let off = (addr - base) as usize;
        self.pages.get(&base).map(|p| (p.as_ref(), off))
    }

    pub fn read(&self, addr: u64, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut addr = addr;
        let mut left = n;
        while left > 0 {
            let off = (addr & (PAGE - 1)) as usize;
            let take = left.min(PAGE as usize - off);
            match self.page_ref(addr) {
                Some((pg, o)) => out.extend_from_slice(&pg[o..o + take]),
                None => out.extend(std::iter::repeat(0u8).take(take)), // unmapped reads as 0
            }
            addr = addr.wrapping_add(take as u64);
            left -= take;
        }
        out
    }

    pub fn write(&mut self, addr: u64, data: &[u8]) {
        let mut addr = addr;
        let mut i = 0;
        while i < data.len() {
            let off = (addr & (PAGE - 1)) as usize;
            let take = (data.len() - i).min(PAGE as usize - off);
            {
                let (pg, o) = self.page_mut(addr);
                pg[o..o + take].copy_from_slice(&data[i..i + take]);
            }
            addr = addr.wrapping_add(take as u64);
            i += take;
        }
    }

    pub fn r8(&self, a: u64) -> u8 { self.read(a, 1)[0] }
    pub fn r16(&self, a: u64) -> u16 { let b = self.read(a, 2); u16::from_le_bytes([b[0], b[1]]) }
    pub fn r32(&self, a: u64) -> u32 { let b = self.read(a, 4); u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }
    pub fn r64(&self, a: u64) -> u64 {
        let b = self.read(a, 8);
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }
    pub fn w8(&mut self, a: u64, v: u8) { self.write(a, &[v]); }
    pub fn w16(&mut self, a: u64, v: u16) { self.write(a, &v.to_le_bytes()); }
    pub fn w32(&mut self, a: u64, v: u32) { self.write(a, &v.to_le_bytes()); }
    pub fn w64(&mut self, a: u64, v: u64) { self.write(a, &v.to_le_bytes()); }

    pub fn read_sz(&self, a: u64, sz: u8) -> u64 {
        match sz { 1 => self.r8(a) as u64, 2 => self.r16(a) as u64, 4 => self.r32(a) as u64, _ => self.r64(a) }
    }
    pub fn write_sz(&mut self, a: u64, sz: u8, v: u64) {
        match sz { 1 => self.w8(a, v as u8), 2 => self.w16(a, v as u16), 4 => self.w32(a, v as u32), _ => self.w64(a, v) }
    }

    /// Map a region (allocate pages) without writing content.
    pub fn map(&mut self, addr: u64, len: u64) {
        let end = addr.wrapping_add(len);
        let mut a = addr & !(PAGE - 1);
        while a < end {
            self.pages.entry(a).or_insert_with(|| Box::new([0u8; PAGE as usize]));
            a += PAGE;
        }
    }

    pub fn mapped_pages(&self) -> usize { self.pages.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_sizes() {
        let mut m = GuestMemory::new();
        m.w64(0x1000, 0x1122_3344_5566_7788);
        assert_eq!(m.r64(0x1000), 0x1122_3344_5566_7788);
        assert_eq!(m.r32(0x1000), 0x5566_7788);
        assert_eq!(m.r16(0x1000), 0x7788);
        assert_eq!(m.r8(0x1000), 0x88);
    }

    #[test]
    fn cross_page() {
        let mut m = GuestMemory::new();
        let data = [0xABu8; 16];
        m.write(PAGE - 8, &data);
        assert_eq!(m.read(PAGE - 8, 16), data.to_vec());
    }

    #[test]
    fn unmapped_reads_zero() {
        let m = GuestMemory::new();
        assert_eq!(m.r64(0x9999_0000), 0);
    }

    #[test]
    fn high_image_base() {
        let mut m = GuestMemory::new();
        m.w32(0x1_4000_0000, 0xDEAD_BEEF);
        assert_eq!(m.r32(0x1_4000_0000), 0xDEAD_BEEF);
    }
}
