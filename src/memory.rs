//! Guest physical memory: sparse, page-based (4 KiB pages).
//!
//! A Windows process sees a flat 64-bit address space. We back it with a map of
//! pages so arbitrary image bases (e.g. 0x1_4000_0000) and stacks work without
//! allocating gigabytes. This is the single memory model shared by the CPU,
//! the PE loader and the Win32 layer — one unified abstraction.
//!
//! Performance (three layered optimizations, all allocation-free on the hot
//! path):
//!   1. Pages live in a `Vec` with stable indices (no pointer chasing).
//!   2. A fast Fx-style hasher replaces SipHash for the base→index map.
//!   3. A direct-mapped page cache (64 slots, `Cell`-based so reads can fill it)
//!      turns the overwhelmingly common same-page access into a single array
//!      index — no hashing at all for instruction fetch and stack traffic.

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub const PAGE: u64 = 4096;
pub const MASK64: u64 = u64::MAX;
const PAGE_USIZE: usize = PAGE as usize;
const CACHE_SIZE: usize = 64;

/// Fx-style fast hasher for integer page-base keys (not cryptographic).
#[derive(Default)]
pub struct FastHasher(u64);
impl Hasher for FastHasher {
    #[inline] fn finish(&self) -> u64 { self.0 }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5).wrapping_mul(0x517c_c1b7_2722_0a95)) ^ (b as u64);
        }
    }
    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5).wrapping_mul(0x517c_c1b7_2722_0a95)) ^ v;
    }
}
type FastMap = HashMap<u64, usize, BuildHasherDefault<FastHasher>>;

#[derive(Clone, Copy)]
struct CacheEntry { base: u64, idx: usize }
const EMPTY: CacheEntry = CacheEntry { base: u64::MAX, idx: 0 };

pub struct GuestMemory {
    pages: Vec<Box<[u8; PAGE_USIZE]>>,
    map: FastMap,
    cache: [Cell<CacheEntry>; CACHE_SIZE],
}

impl Default for GuestMemory {
    fn default() -> Self { Self::new() }
}

impl GuestMemory {
    pub fn new() -> Self {
        Self { pages: Vec::new(), map: FastMap::default(), cache: [Cell::new(EMPTY); CACHE_SIZE] }
    }

    #[inline]
    fn slot(base: u64) -> usize { ((base >> 12) & (CACHE_SIZE as u64 - 1)) as usize }

    /// Read-side page lookup: cache first, then hash map (fills cache).
    #[inline]
    fn page_idx(&self, base: u64) -> Option<usize> {
        let slot = Self::slot(base);
        let e = self.cache[slot].get();
        if e.base == base { return Some(e.idx); }
        match self.map.get(&base) {
            Some(&i) => { self.cache[slot].set(CacheEntry { base, idx: i }); Some(i) }
            None => None,
        }
    }

    /// Write-side page lookup: allocate the page if it does not exist yet.
    #[inline]
    fn page_idx_mut(&mut self, base: u64) -> usize {
        let slot = Self::slot(base);
        let e = self.cache[slot].get();
        if e.base == base { return e.idx; }
        if let Some(&i) = self.map.get(&base) {
            self.cache[slot].set(CacheEntry { base, idx: i });
            return i;
        }
        let i = self.pages.len();
        self.pages.push(Box::new([0u8; PAGE_USIZE]));
        self.map.insert(base, i);
        self.cache[slot].set(CacheEntry { base, idx: i });
        i
    }

    // ---- fast, allocation-free single-page loads ----
    #[inline]
    pub fn load8(&self, addr: u64) -> u8 {
        let base = addr & !(PAGE - 1);
        match self.page_idx(base) {
            Some(i) => self.pages[i][(addr & (PAGE - 1)) as usize],
            None => 0,
        }
    }
    #[inline]
    pub fn load16(&self, addr: u64) -> u16 {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 2 <= PAGE_USIZE {
            let base = addr & !(PAGE - 1);
            match self.page_idx(base) {
                Some(i) => { let p = &self.pages[i]; u16::from_le_bytes([p[off], p[off+1]]) }
                None => 0,
            }
        } else { self.r16_slow(addr) }
    }
    #[inline]
    pub fn load32(&self, addr: u64) -> u32 {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 4 <= PAGE_USIZE {
            let base = addr & !(PAGE - 1);
            match self.page_idx(base) {
                Some(i) => { let p = &self.pages[i]; u32::from_le_bytes([p[off], p[off+1], p[off+2], p[off+3]]) }
                None => 0,
            }
        } else { self.r32_slow(addr) }
    }
    #[inline]
    pub fn load64(&self, addr: u64) -> u64 {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 8 <= PAGE_USIZE {
            let base = addr & !(PAGE - 1);
            match self.page_idx(base) {
                Some(i) => { let p = &self.pages[i];
                    u64::from_le_bytes([p[off], p[off+1], p[off+2], p[off+3], p[off+4], p[off+5], p[off+6], p[off+7]]) }
                None => 0,
            }
        } else { self.r64_slow(addr) }
    }

    // ---- fast, allocation-free single-page stores ----
    #[inline]
    pub fn store8(&mut self, addr: u64, v: u8) {
        let base = addr & !(PAGE - 1);
        let i = self.page_idx_mut(base);
        self.pages[i][(addr & (PAGE - 1)) as usize] = v;
    }
    #[inline]
    pub fn store16(&mut self, addr: u64, v: u16) {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 2 <= PAGE_USIZE {
            let i = self.page_idx_mut(addr & !(PAGE - 1));
            let b = v.to_le_bytes(); let p = &mut self.pages[i];
            p[off] = b[0]; p[off+1] = b[1];
        } else { self.w16_slow(addr, v); }
    }
    #[inline]
    pub fn store32(&mut self, addr: u64, v: u32) {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 4 <= PAGE_USIZE {
            let i = self.page_idx_mut(addr & !(PAGE - 1));
            let b = v.to_le_bytes(); let p = &mut self.pages[i];
            p[off] = b[0]; p[off+1] = b[1]; p[off+2] = b[2]; p[off+3] = b[3];
        } else { self.w32_slow(addr, v); }
    }
    #[inline]
    pub fn store64(&mut self, addr: u64, v: u64) {
        let off = (addr & (PAGE - 1)) as usize;
        if off + 8 <= PAGE_USIZE {
            let i = self.page_idx_mut(addr & !(PAGE - 1));
            let b = v.to_le_bytes(); let p = &mut self.pages[i];
            p[off] = b[0]; p[off+1] = b[1]; p[off+2] = b[2]; p[off+3] = b[3];
            p[off+4] = b[4]; p[off+5] = b[5]; p[off+6] = b[6]; p[off+7] = b[7];
        } else { self.w64_slow(addr, v); }
    }

    /// 128-bit load (SSE): two 64-bit loads, still allocation-free.
    #[inline]
    pub fn load128(&self, addr: u64) -> u128 {
        (self.load64(addr) as u128) | ((self.load64(addr.wrapping_add(8)) as u128) << 64)
    }
    #[inline]
    pub fn store128(&mut self, addr: u64, v: u128) {
        self.store64(addr, v as u64);
        self.store64(addr.wrapping_add(8), (v >> 64) as u64);
    }

    // ---- cross-page fallbacks (rare) ----
    fn r16_slow(&self, a: u64) -> u16 { let b = self.read(a, 2); u16::from_le_bytes([b[0], b[1]]) }
    fn r32_slow(&self, a: u64) -> u32 { let b = self.read(a, 4); u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }
    fn r64_slow(&self, a: u64) -> u64 {
        let b = self.read(a, 8);
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }
    fn w16_slow(&mut self, a: u64, v: u16) { self.write(a, &v.to_le_bytes()); }
    fn w32_slow(&mut self, a: u64, v: u32) { self.write(a, &v.to_le_bytes()); }
    fn w64_slow(&mut self, a: u64, v: u64) { self.write(a, &v.to_le_bytes()); }

    // ---- bulk (used by the Win32 layer / loader) ----
    pub fn read(&self, addr: u64, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut addr = addr;
        let mut left = n;
        while left > 0 {
            let off = (addr & (PAGE - 1)) as usize;
            let take = left.min(PAGE_USIZE - off);
            match self.page_idx(addr & !(PAGE - 1)) {
                Some(i) => out.extend_from_slice(&self.pages[i][off..off + take]),
                None => out.extend(std::iter::repeat(0u8).take(take)),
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
            let take = (data.len() - i).min(PAGE_USIZE - off);
            let pi = self.page_idx_mut(addr & !(PAGE - 1));
            self.pages[pi][off..off + take].copy_from_slice(&data[i..i + take]);
            addr = addr.wrapping_add(take as u64);
            i += take;
        }
    }

    #[inline] pub fn r8(&self, a: u64) -> u8 { self.load8(a) }
    #[inline] pub fn r16(&self, a: u64) -> u16 { self.load16(a) }
    /// Number of mapped 4 KiB pages (profiling / diagnostics).
    pub fn page_count(&self) -> usize { self.pages.len() }

    #[inline] pub fn r32(&self, a: u64) -> u32 { self.load32(a) }
    #[inline] pub fn r64(&self, a: u64) -> u64 { self.load64(a) }
    #[inline] pub fn w8(&mut self, a: u64, v: u8) { self.store8(a, v); }
    #[inline] pub fn w16(&mut self, a: u64, v: u16) { self.store16(a, v); }
    #[inline] pub fn w32(&mut self, a: u64, v: u32) { self.store32(a, v); }
    #[inline] pub fn w64(&mut self, a: u64, v: u64) { self.store64(a, v); }

    #[inline]
    pub fn read_sz(&self, a: u64, sz: u8) -> u64 {
        match sz { 1 => self.load8(a) as u64, 2 => self.load16(a) as u64, 4 => self.load32(a) as u64, _ => self.load64(a) }
    }
    #[inline]
    pub fn write_sz(&mut self, a: u64, sz: u8, v: u64) {
        match sz { 1 => self.store8(a, v as u8), 2 => self.store16(a, v as u16), 4 => self.store32(a, v as u32), _ => self.store64(a, v) }
    }

    /// Map a region (allocate pages) without writing content.
    pub fn map(&mut self, addr: u64, len: u64) {
        let end = addr.wrapping_add(len);
        let mut a = addr & !(PAGE - 1);
        while a < end {
            self.page_idx_mut(a);
            a += PAGE;
        }
    }

    pub fn mapped_pages(&self) -> usize { self.map.len() }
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
        m.w64(PAGE - 4, 0x1122_3344_5566_7788);
        assert_eq!(m.r64(PAGE - 4), 0x1122_3344_5566_7788);
        m.w32(PAGE - 2, 0xDEAD_BEEF);
        assert_eq!(m.r32(PAGE - 2), 0xDEAD_BEEF);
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

    #[test]
    fn fast_store_load_all_sizes() {
        let mut m = GuestMemory::new();
        m.store8(0x2000, 0xAB);
        m.store16(0x2001, 0xCDEF);
        m.store32(0x2003, 0x1234_5678);
        m.store64(0x2007, 0x9ABC_DEF0_1234_5678);
        assert_eq!(m.load8(0x2000), 0xAB);
        assert_eq!(m.load16(0x2001), 0xCDEF);
        assert_eq!(m.load32(0x2003), 0x1234_5678);
        assert_eq!(m.load64(0x2007), 0x9ABC_DEF0_1234_5678);
    }

    #[test]
    fn cache_eviction_correct() {
        // Hammer many pages that collide in the direct-mapped cache and verify
        // every value survives (cache must never return a stale page).
        let mut m = GuestMemory::new();
        for k in 0..200u64 {
            let addr = (k * 64) * PAGE; // same cache slot (64 pages apart)
            m.w64(addr, k.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
        for k in 0..200u64 {
            let addr = (k * 64) * PAGE;
            assert_eq!(m.r64(addr), k.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        }
    }
}
