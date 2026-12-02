//! PE resources (.rsrc) — stage 9. Icons, menus, strings, version info.
//!
//! The resource directory is a 3-level tree (type -> name/ID -> language)
//! mapped into guest memory with the image. We walk it natively and expose
//! FindResource/LoadResource/LockResource/SizeofResource, LoadString,
//! LoadIcon/LoadImage/LoadBitmap, LoadMenu and the version.dll queries.
//! Handles are host-side ids (like real HRSRC, which is an opaque pointer).

use crate::cpu::Cpu;

pub const RT_CURSOR: u32 = 1;
pub const RT_BITMAP: u32 = 2;
pub const RT_ICON: u32 = 3;
pub const RT_MENU: u32 = 4;
pub const RT_DIALOG: u32 = 5;
pub const RT_STRING: u32 = 6;
pub const RT_GROUP_CURSOR: u32 = 12;
pub const RT_GROUP_ICON: u32 = 14;
pub const RT_VERSION: u32 = 16;
pub const RT_MANIFEST: u32 = 24;

/// A located resource: module base + data RVA + byte size.
#[derive(Clone, Copy)]
pub struct ResRef {
    pub module: u64,
    pub data_rva: u32,
    pub size: u32,
}

/// An icon created from RT_ICON bytes (kept as a 32-bit DIB for drawing).
#[derive(Clone)]
pub struct ResIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>, // ARGB, top-down
}

/// A resource name: numeric ID or case-insensitive string.
#[derive(Clone)]
pub enum ResName {
    Id(u32),
    Str(String),
}

impl ResName {
    /// Parse a Win32 name-or-ordinal parameter (low word < 0x10000 = ID).
    pub fn from_param(cpu: &Cpu, v: u64, wide: bool) -> ResName {
        if v >> 16 == 0 { ResName::Id((v & 0xFFFF) as u32) }
        else { ResName::Str(crate::win32::read_guest_str(cpu, v, wide).to_lowercase()) }
    }
}

fn module_rsrc(cpu: &Cpu, hmod: u64) -> Option<(u64, u32, u32)> {
    let base = if hmod == 0 { cpu.image_base } else { hmod };
    for m in &cpu.modules {
        if m.base == base && m.rsrc_rva != 0 {
            return Some((base, m.rsrc_rva, m.rsrc_size));
        }
    }
    None
}

/// Read one directory level; returns (named, id) entry offsets.
fn dir_entries(cpu: &Cpu, root: u64, dir_off: u32) -> Vec<(u32, u32)> {
    let a = root + dir_off as u64;
    let named = cpu.mem.r16(a + 12) as usize;
    let ids = cpu.mem.r16(a + 14) as usize;
    let mut out = Vec::new();
    for i in 0..(named + ids).min(4096) {
        let e = a + 16 + i as u64 * 8;
        out.push((cpu.mem.r32(e), cpu.mem.r32(e + 4)));
    }
    out
}

fn name_matches(cpu: &Cpu, root: u64, entry_name: u32, want: &ResName) -> bool {
    match want {
        ResName::Id(id) => entry_name & 0x8000_0000 == 0 && entry_name & 0xFFFF == *id,
        ResName::Str(s) => {
            if entry_name & 0x8000_0000 == 0 { return false; }
            let na = root + (entry_name & 0x7FFF_FFFF) as u64;
            let len = cpu.mem.r16(na) as usize;
            let mut units = Vec::new();
            for i in 0..len.min(512) { units.push(cpu.mem.r16(na + 2 + i as u64 * 2)); }
            let got = String::from_utf16_lossy(&units).to_lowercase();
            got == *s
        }
    }
}

/// Walk type -> name -> language. `lang` = 0 picks the first entry.
pub fn find(cpu: &Cpu, hmod: u64, ty: &ResName, name: &ResName, lang: u32) -> Option<ResRef> {
    let (base, rva, _size) = module_rsrc(cpu, hmod)?;
    let root = base + rva as u64;
    // Level 1: type.
    let mut type_off = None;
    for (n, off) in dir_entries(cpu, root, 0) {
        if off & 0x8000_0000 != 0 && name_matches(cpu, root, n, ty) {
            type_off = Some(off & 0x7FFF_FFFF);
            break;
        }
    }
    let type_off = type_off?;
    // Level 2: name/ID.
    let mut name_off = None;
    for (n, off) in dir_entries(cpu, root, type_off) {
        if off & 0x8000_0000 != 0 && name_matches(cpu, root, n, name) {
            name_off = Some(off & 0x7FFF_FFFF);
            break;
        }
    }
    let name_off = name_off?;
    // Level 3: language -> data entry.
    let langs = dir_entries(cpu, root, name_off);
    let pick = if lang == 0 { langs.first()? }
        else {
            langs.iter().find(|(n, _)| n & 0xFFFF == lang).or_else(|| langs.first())?
        };
    if pick.1 & 0x8000_0000 != 0 { return None; }
    let de = root + pick.1 as u64;
    let data_rva = cpu.mem.r32(de);
    let size = cpu.mem.r32(de + 4);
    Some(ResRef { module: base, data_rva, size })
}

/// FindResource: register a handle for the located resource.
pub fn find_handle(cpu: &mut Cpu, hmod: u64, ty: &ResName, name: &ResName, lang: u32) -> u64 {
    match find(cpu, hmod, ty, name, lang) {
        Some(r) => {
            let h = cpu.next_res;
            cpu.next_res += 0x10;
            cpu.resources.insert(h, r);
            h
        }
        None => { cpu.last_error = 1813; 0 } // ERROR_RESOURCE_TYPE_NOT_FOUND
    }
}

/// LockResource: map the resource bytes into guest memory (once) and return VA.
pub fn lock(cpu: &mut Cpu, hres: u64) -> u64 {
    if let Some(&va) = cpu.res_locks.get(&hres) { return va; }
    let r = match cpu.resources.get(&hres) { Some(r) => *r, None => return 0 };
    let size = (r.size as u64).max(1);
    let va = cpu.alloc_brk;
    cpu.mem.map(va, (size + 0xFFF) & !0xFFF);
    cpu.alloc_brk = va + ((size + 0xFFF) & !0xFFF);
    let src = r.module + r.data_rva as u64;
    for i in 0..size { cpu.mem.w8(va + i, cpu.mem.r8(src + i)); }
    cpu.res_locks.insert(hres, va);
    va
}

/// LoadString: RT_STRING block (id >> 4) + 1, slot id & 15. Returns UTF-16 units.
pub fn load_string(cpu: &Cpu, hmod: u64, id: u32) -> Option<Vec<u16>> {
    let block = (id >> 4) + 1;
    let slot = (id & 15) as usize;
    let r = find(cpu, hmod, &ResName::Id(RT_STRING), &ResName::Id(block), 0)?;
    let base = r.module + r.data_rva as u64;
    let mut a = base;
    let end = base + r.size as u64;
    for i in 0..16 {
        if a + 2 > end { return None; }
        let len = cpu.mem.r16(a) as usize;
        a += 2;
        if i == slot {
            if len == 0 { return None; }
            let mut units = Vec::with_capacity(len);
            for j in 0..len { units.push(cpu.mem.r16(a + j as u64 * 2)); }
            return Some(units);
        }
        a += len as u64 * 2;
    }
    None
}

/// Decode an RT_ICON DIB (BITMAPINFOHEADER + XOR mask + AND mask) into ARGB.
fn decode_icon(cpu: &Cpu, data: u64, size: u32) -> Option<ResIcon> {
    let hsize = cpu.mem.r32(data) as u64;
    if hsize < 40 || size < 40 { return None; }
    let w = cpu.mem.r32(data + 4);
    let h2 = cpu.mem.r32(data + 8); // double height (XOR + AND)
    let bpp = cpu.mem.r16(data + 14);
    let clr_used = cpu.mem.r32(data + 32) as usize;
    let h = h2 / 2;
    if w == 0 || h == 0 || w > 256 || h > 256 { return None; }
    let mut pixels = vec![0xFF00_0000u32; (w * h) as usize];
    let xor_off = data + hsize + (clr_used * 4) as u64;
    match bpp {
        32 => {
            for y in 0..h {
                for x in 0..w {
                    let p = xor_off + ((h - 1 - y) * w + x) as u64 * 4;
                    let b = cpu.mem.r8(p) as u32;
                    let g = cpu.mem.r8(p + 1) as u32;
                    let r = cpu.mem.r8(p + 2) as u32;
                    let a = cpu.mem.r8(p + 3) as u32;
                    pixels[(y * w + x) as usize] = (a << 24) | (r << 16) | (g << 8) | b;
                }
            }
        }
        24 => {
            let stride = ((w * 3 + 3) & !3) as u64;
            for y in 0..h {
                for x in 0..w {
                    let p = xor_off + (h - 1 - y) as u64 * stride + x as u64 * 3;
                    let b = cpu.mem.r8(p) as u32;
                    let g = cpu.mem.r8(p + 1) as u32;
                    let r = cpu.mem.r8(p + 2) as u32;
                    pixels[(y * w + x) as usize] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                }
            }
        }
        8 | 4 | 1 => {
            let ncolors = if clr_used != 0 { clr_used } else { 1usize << bpp };
            let pal = data + hsize;
            let stride = (((w * bpp as u32 + 31) / 32) * 4) as u64;
            let and_off = xor_off + stride * h as u64;
            let and_stride = (((w + 31) / 32) * 4) as u64;
            for y in 0..h {
                for x in 0..w {
                    let row = (h - 1 - y) as u64;
                    let bitpos = x as u64 * bpp as u64;
                    let byte = cpu.mem.r8(xor_off + row * stride + bitpos / 8) as u32;
                    let shift = 8 - bpp as u32 - (bitpos % 8) as u32;
                    let idx = ((byte >> shift) & ((1 << bpp) - 1)) as usize;
                    let pe = pal + (idx.min(ncolors.saturating_sub(1))) as u64 * 4;
                    let b = cpu.mem.r8(pe) as u32;
                    let g = cpu.mem.r8(pe + 1) as u32;
                    let r = cpu.mem.r8(pe + 2) as u32;
                    let abyte = cpu.mem.r8(and_off + row * and_stride + x as u64 / 8);
                    let transparent = (abyte >> (7 - (x % 8))) & 1 != 0;
                    let a = if transparent { 0u32 } else { 0xFF };
                    pixels[(y * w + x) as usize] = (a << 24) | (r << 16) | (g << 8) | b;
                }
            }
        }
        _ => return None,
    }
    Some(ResIcon { width: w, height: h, pixels })
}

/// LoadIcon / LoadImage(IMAGE_ICON): pick the best RT_GROUP_ICON entry, decode
/// its RT_ICON, register an HICON. Returns 0 when the module has no icon.
pub fn load_icon(cpu: &mut Cpu, hmod: u64, name: &ResName, want: u32) -> u64 {
    let grp = match find(cpu, hmod, &ResName::Id(RT_GROUP_ICON), name, 0) {
        Some(r) => r, None => return 0,
    };
    let ga = grp.module + grp.data_rva as u64;
    let count = cpu.mem.r16(ga + 4) as usize;
    if count == 0 || grp.size < 6 + count as u32 * 14 { return 0; }
    // GRPICONDIRENTRY: w,h,colors,reserved,planes(2),bitcount(2),bytes(4),id(2).
    let mut best = 0usize;
    let mut best_score = i64::MAX;
    for i in 0..count.min(256) {
        let e = ga + 6 + i as u64 * 14;
        let w = cpu.mem.r8(e) as i64;
        let w = if w == 0 { 256 } else { w };
        let score = (w - want as i64).abs();
        if score < best_score { best_score = score; best = i; }
    }
    let id = cpu.mem.r16(ga + 6 + best as u64 * 14 + 12) as u32;
    let icon = match find(cpu, hmod, &ResName::Id(RT_ICON), &ResName::Id(id), 0) {
        Some(r) => r, None => return 0,
    };
    let data = icon.module + icon.data_rva as u64;
    let ri = match decode_icon(cpu, data, icon.size) { Some(r) => r, None => return 0 };
    let h = cpu.next_icon;
    cpu.next_icon += 1;
    cpu.res_icons.insert(h, ri);
    h
}

/// LoadBitmap: RT_BITMAP is a DIB without the BITMAPFILEHEADER. Register it as
/// a GDI bitmap object (same path as CreateDIBSection) and return its handle.
pub fn load_bitmap(cpu: &mut Cpu, hmod: u64, name: &ResName) -> u64 {
    let r = match find(cpu, hmod, &ResName::Id(RT_BITMAP), name, 0) { Some(r) => r, None => return 0 };
    let va = cpu.alloc_brk;
    let size = (r.size as u64).max(40);
    cpu.mem.map(va, (size + 0xFFF) & !0xFFF);
    cpu.alloc_brk = va + ((size + 0xFFF) & !0xFFF);
    let src = r.module + r.data_rva as u64;
    for i in 0..size { cpu.mem.w8(va + i, cpu.mem.r8(src + i)); }
    // Register as a GDI bitmap: bits follow the header + palette.
    let hsize = cpu.mem.r32(va) as u64;
    let w = cpu.mem.r32(va + 4);
    let h = (cpu.mem.r32(va + 8) as i32).unsigned_abs();
    let bpp = cpu.mem.r16(va + 14) as u32;
    if w == 0 || h == 0 || w > 8192 || h > 8192 { return 0; }
    let clr = cpu.mem.r32(va + 32) as u64;
    let ncolors = if clr != 0 { clr } else if bpp <= 8 { 1u64 << bpp } else { 0 };
    let bits = va + hsize + ncolors * 4;
    let pitch = ((w * bpp + 31) / 32) * 4;
    let masks = match bpp { 16 => crate::gdi::MASK_565, _ => crate::gdi::MASK_XRGB };
    // 8bpp: convert the DIB's BGRX palette to PALETTEENTRY (RGBX) for the blitter.
    let palette = if bpp == 8 {
        let pa = cpu.alloc_brk;
        cpu.mem.map(pa, 0x400);
        cpu.alloc_brk = pa + 0x400;
        for i in 0..ncolors.min(256) {
            let pe = va + hsize + i * 4;
            let b = cpu.mem.r8(pe); let g = cpu.mem.r8(pe + 1); let r = cpu.mem.r8(pe + 2);
            cpu.mem.w8(pa + i * 4, r); cpu.mem.w8(pa + i * 4 + 1, g);
            cpu.mem.w8(pa + i * 4 + 2, b); cpu.mem.w8(pa + i * 4 + 3, 0);
        }
        pa
    } else { 0 };
    let hb = cpu.gfx.next_gdi;
    cpu.gfx.next_gdi += 1;
    cpu.gfx.bmps.insert(hb, crate::gdi::Bitmap { w, h, bpp, pitch, addr: bits, masks, palette });
    hb
}

/// VS_VERSIONINFO walk result for VerQueryValue.
pub enum VerValue {
    Ptr(u64, u32), // guest address + byte length
}

fn align4(a: u64, root: u64) -> u64 {
    let off = a - root;
    root + ((off + 3) & !3)
}

/// Read a VS_VERSIONINFO node header at `a`: (length, value_len, type, key, next).
fn ver_node(cpu: &Cpu, a: u64, root: u64) -> Option<(u32, u32, u16, String, u64)> {
    let len = cpu.mem.r16(a) as u32;
    if len == 0 { return None; }
    let vlen = cpu.mem.r16(a + 2) as u32;
    let ty = cpu.mem.r16(a + 4);
    let mut key = Vec::new();
    let mut k = a + 6;
    for _ in 0..256 {
        let c = cpu.mem.r16(k);
        k += 2;
        if c == 0 { break; }
        key.push(c);
    }
    let after_key = align4(k, root);
    Some((len, vlen, ty, String::from_utf16_lossy(&key), after_key))
}

/// GetFileVersionInfo: copy the raw RT_VERSION block into the caller buffer.
pub fn version_info(cpu: &mut Cpu, hmod: u64, buf: u64, buflen: u32) -> u32 {
    let r = match find(cpu, hmod, &ResName::Id(RT_VERSION), &ResName::Id(1), 0) {
        Some(r) => r, None => { cpu.last_error = 1813; return 0; }
    };
    let n = r.size.min(buflen);
    let src = r.module + r.data_rva as u64;
    for i in 0..n as u64 { cpu.mem.w8(buf + i, cpu.mem.r8(src + i)); }
    r.size
}

/// VerQueryValue: "\" -> VS_FIXEDFILEINFO; "\StringFileInfo\<lang>\<key>" ->
/// string value; "\VarFileInfo\Translation" -> translation array.
pub fn ver_query(cpu: &Cpu, block: u64, query: &str) -> Option<VerValue> {
    let root = block;
    let (len, vlen, _ty, key, after_key) = ver_node(cpu, root, root)?;
    if key != "VS_VERSION_INFO" { return None; }
    let q = query.trim_start_matches('\\');
    let value_a = after_key;
    if q.is_empty() {
        // VS_FIXEDFILEINFO (signature 0xFEEF04BD).
        if vlen >= 52 && cpu.mem.r32(value_a) == 0xFEEF_04BD {
            return Some(VerValue::Ptr(value_a, vlen));
        }
        return None;
    }
    let children_a = align4(value_a + vlen as u64, root);
    let end = root + len as u64;
    let parts: Vec<&str> = q.split('\\').collect();
    // Walk children (StringFileInfo / VarFileInfo).
    let mut a = children_a;
    while a + 6 <= end {
        let (clen, cvlen, _cty, ckey, cafter) = ver_node(cpu, a, root)?;
        if clen == 0 { break; }
        let cend = a + clen as u64;
        if parts[0].eq_ignore_ascii_case(&ckey) {
            if ckey.eq_ignore_ascii_case("VarFileInfo") {
                // Children: Translation (value = array of DWORDs).
                let mut t = cafter;
                while t + 6 <= cend {
                    let (tlen, tvlen, _tty, tkey, tafter) = ver_node(cpu, t, root)?;
                    if tlen == 0 { break; }
                    if tkey.eq_ignore_ascii_case("Translation") && parts.len() >= 2
                        && parts[1].eq_ignore_ascii_case("Translation") {
                        return Some(VerValue::Ptr(tafter, tvlen));
                    }
                    t = align4(t + tlen as u64, root);
                }
                return None;
            }
            // StringFileInfo -> StringTable (lang) -> String (key).
            if parts.len() >= 3 {
                let mut t = cafter;
                while t + 6 <= cend {
                    let (tlen, _tvlen, _tty, tkey, tafter) = ver_node(cpu, t, root)?;
                    if tlen == 0 { break; }
                    let tend = t + tlen as u64;
                    if tkey.eq_ignore_ascii_case(parts[1]) {
                        let mut k = tafter;
                        while k + 6 <= tend {
                            let (klen, kvlen, _kty, kkey, kafter) = ver_node(cpu, k, root)?;
                            if klen == 0 { break; }
                            if kkey.eq_ignore_ascii_case(parts[2]) {
                                // Value length is in UTF-16 characters for strings.
                                return Some(VerValue::Ptr(kafter, kvlen * 2));
                            }
                            k = align4(k + klen as u64, root);
                        }
                    }
                    t = align4(t + tlen as u64, root);
                }
            }
            return None;
        }
        a = align4(cend, root);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;
    use crate::win32::register_builtins;

    /// Build a tiny .rsrc tree in guest memory and register a fake module.
    fn cpu_with_rsrc() -> (Cpu, u64) {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 64;
        register_builtins(&mut c);
        c.init_process(0x1_4000_0000);
        let base = 0x1_4000_0000u64;
        c.mem.map(base, 0x10000);
        // Layout at rva 0x2000:
        //  root dir: 1 id entry (type 6 STRING) -> subdir @0x40
        //  type dir: 1 id entry (block 1)       -> subdir @0x80
        //  block dir: 1 lang entry (0x409)      -> data entry @0xC0
        //  data entry: rva 0x3000, size = string block bytes
        let root = base + 0x2000;
        let wdir = |c: &mut Cpu, a: u64, n: u32, off: u32| {
            c.mem.w16(a + 14, 1);
            c.mem.w32(a + 16, n);
            c.mem.w32(a + 20, off);
        };
        wdir(&mut c, root, RT_STRING, 0x8000_0040);
        wdir(&mut c, root + 0x40, 1, 0x8000_0080);
        wdir(&mut c, root + 0x80, 0x409, 0xC0);
        // String block: 16 length-prefixed strings; slot 3 = "Simorgh".
        let mut blk: Vec<u8> = Vec::new();
        for i in 0..16 {
            if i == 3 {
                let s: Vec<u16> = "Simorgh".encode_utf16().collect();
                blk.extend_from_slice(&(s.len() as u16).to_le_bytes());
                for u in &s { blk.extend_from_slice(&u.to_le_bytes()); }
            } else {
                blk.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        c.mem.w32(root + 0xC0, 0x3000);
        c.mem.w32(root + 0xC4, blk.len() as u32);
        c.mem.write(base + 0x3000, &blk);
        // Register module with rsrc fields.
        c.modules.push(crate::loader::LoadedModule {
            name: "demo.exe".into(), base, size: 0x10000, entry: 0, is_dll: false,
            refcount: 1, attached: true,
            exports: std::collections::HashMap::new(),
            ordinals: std::collections::HashMap::new(),
            rsrc_rva: 0x2000, rsrc_size: 0x1000,
        });
        (c, base)
    }

    #[test]
    fn find_lock_sizeof_resource() {
        let (mut c, base) = cpu_with_rsrc();
        let h = find_handle(&mut c, base, &ResName::Id(RT_STRING), &ResName::Id(1), 0);
        assert_ne!(h, 0);
        let r = c.resources[&h];
        assert!(r.size > 0);
        let va = lock(&mut c, h);
        assert_ne!(va, 0);
        assert_eq!(lock(&mut c, h), va); // cached
        // First string slot empty, slot 3 = "Simorgh".
        assert_eq!(c.mem.r16(va), 0);
        let missing = find_handle(&mut c, base, &ResName::Id(RT_ICON), &ResName::Id(1), 0);
        assert_eq!(missing, 0);
    }

    #[test]
    fn load_string_slot() {
        let (c, base) = cpu_with_rsrc();
        let s = load_string(&c, base, 3).unwrap();
        assert_eq!(String::from_utf16_lossy(&s), "Simorgh");
        assert!(load_string(&c, base, 4).is_none()); // empty slot
        assert!(load_string(&c, base, 99).is_none()); // no block 7
    }

    #[test]
    fn version_info_query() {
        let (mut c, base) = cpu_with_rsrc();
        // Build a VS_VERSIONINFO at rva 0x4000 with fixed info + one string.
        let root = base + 0x4000;
        let mut blob: Vec<u16> = Vec::new();
        let key: Vec<u16> = "VS_VERSION_INFO".encode_utf16().chain(std::iter::once(0)).collect();
        // placeholder length; value = VS_FIXEDFILEINFO (52 bytes = 26 units)
        blob.push(0); blob.push(52); blob.push(0); // len, vlen=52 bytes, type=binary
        blob.extend_from_slice(&key);
        while blob.len() % 2 != 0 { blob.push(0); } // align to 4 bytes
        let fixed: [u32; 13] = [0xFEEF04BD, 0x10000, 0x0002_0001, 0x0003_0004, 0x0002_0001, 0x0003_0004, 0x40004, 4, 0, 0, 0, 0, 0];
        for v in &fixed {
            blob.push(*v as u16); blob.push((*v >> 16) as u16);
        }
        // StringFileInfo child
        let sfi_start = blob.len();
        blob.push(0); blob.push(0); blob.push(1); // len, vlen=0, type=text
        let sfi_key: Vec<u16> = "StringFileInfo".encode_utf16().chain(std::iter::once(0)).collect();
        blob.extend_from_slice(&sfi_key);
        while blob.len() % 2 != 0 { blob.push(0); }
        // StringTable "040904b0"
        let st_start = blob.len();
        blob.push(0); blob.push(0); blob.push(1);
        let st_key: Vec<u16> = "040904b0".encode_utf16().chain(std::iter::once(0)).collect();
        blob.extend_from_slice(&st_key);
        while blob.len() % 2 != 0 { blob.push(0); }
        // String "ProductName" = "Simorgh"
        let str_start = blob.len();
        let val: Vec<u16> = "Simorgh".encode_utf16().chain(std::iter::once(0)).collect();
        blob.push(0); blob.push(val.len() as u16); blob.push(1);
        let sk: Vec<u16> = "ProductName".encode_utf16().chain(std::iter::once(0)).collect();
        blob.extend_from_slice(&sk);
        while blob.len() % 2 != 0 { blob.push(0); }
        blob.extend_from_slice(&val);
        let str_len = (blob.len() - str_start) as u16 * 2;
        blob[str_start] = str_len;
        let st_len = (blob.len() - st_start) as u16 * 2;
        blob[st_start] = st_len;
        let sfi_len = (blob.len() - sfi_start) as u16 * 2;
        blob[sfi_start] = sfi_len;
        blob[0] = (blob.len() as u16) * 2;
        let bytes: Vec<u8> = blob.iter().flat_map(|u| u.to_le_bytes()).collect();
        c.mem.write(root, &bytes);
        // Register as RT_VERSION resource: add a second type entry to root.
        let rroot = base + 0x2000;
        c.mem.w16(rroot + 14, 2);
        c.mem.w32(rroot + 24, RT_VERSION);
        c.mem.w32(rroot + 28, 0x8000_0100);
        c.mem.w16(rroot + 0x100 + 14, 1);
        c.mem.w32(rroot + 0x100 + 16, 1);
        c.mem.w32(rroot + 0x100 + 20, 0x8000_0140);
        c.mem.w16(rroot + 0x140 + 14, 1);
        c.mem.w32(rroot + 0x140 + 16, 0x409);
        c.mem.w32(rroot + 0x140 + 20, 0x180);
        c.mem.w32(rroot + 0x180, 0x4000);
        c.mem.w32(rroot + 0x184, bytes.len() as u32);
        // Query through a copied block (GetFileVersionInfo semantics).
        let buf = 0xC_0000u64;
        c.mem.map(buf, 0x1000);
        let n = version_info(&mut c, base, buf, 0x1000);
        assert_eq!(n as usize, bytes.len());
        match ver_query(&c, buf, "\\").unwrap() {
            VerValue::Ptr(a, len) => {
                assert_eq!(c.mem.r32(a), 0xFEEF_04BD);
                assert!(len >= 52);
                assert_eq!(c.mem.r32(a + 8), 0x0002_0001); //FileVersionMS 1.2
            }
        }
        match ver_query(&c, buf, "\\StringFileInfo\\040904b0\\ProductName").unwrap() {
            VerValue::Ptr(a, len) => {
                let mut units = Vec::new();
                for i in 0..(len / 2) as u64 {
                    let u = c.mem.r16(a + i * 2);
                    if u == 0 { break; }
                    units.push(u);
                }
                assert_eq!(String::from_utf16_lossy(&units), "Simorgh");
            }
        }
        assert!(ver_query(&c, buf, "\\StringFileInfo\\040904b0\\Missing").is_none());
    }

    #[test]
    fn icon_decode_32bpp() {
        let (mut c, base) = cpu_with_rsrc();
        // RT_GROUP_ICON id 1 -> RT_ICON id 5, 2x2 32bpp.
        let root = base + 0x2000;
        // extend root with two more type entries (total 3)
        c.mem.w16(root + 14, 3);
        c.mem.w32(root + 24, RT_GROUP_ICON); c.mem.w32(root + 28, 0x8000_0200);
        c.mem.w32(root + 32, RT_ICON); c.mem.w32(root + 36, 0x8000_0300);
        // group dir -> id 1 -> lang -> data @0x2C0
        c.mem.w16(root + 0x200 + 14, 1);
        c.mem.w32(root + 0x200 + 16, 1); c.mem.w32(root + 0x200 + 20, 0x8000_0240);
        c.mem.w16(root + 0x240 + 14, 1);
        c.mem.w32(root + 0x240 + 16, 0x409); c.mem.w32(root + 0x240 + 20, 0x2C0);
        // GRPICONDIR: reserved,type,count=1 + entry(w=2,h=2,...,id=5)
        let g = base + 0x5000;
        c.mem.w16(g, 0); c.mem.w16(g + 2, 1); c.mem.w16(g + 4, 1);
        c.mem.w8(g + 6, 2); c.mem.w8(g + 7, 2);
        c.mem.w16(g + 12, 32); // bitcount
        c.mem.w32(g + 14, 40 + 16 + 8); // bytes
        c.mem.w16(g + 18, 5); // id
        c.mem.w32(root + 0x2C0, 0x5000); c.mem.w32(root + 0x2C4, 20);
        // icon dir -> id 5 -> lang -> data @0x3C0
        c.mem.w16(root + 0x300 + 14, 1);
        c.mem.w32(root + 0x300 + 16, 5); c.mem.w32(root + 0x300 + 20, 0x8000_0340);
        c.mem.w16(root + 0x340 + 14, 1);
        c.mem.w32(root + 0x340 + 16, 0x409); c.mem.w32(root + 0x340 + 20, 0x3C0);
        // ICON DIB: header 40 + 2x2 BGRA (bottom-up) + AND mask 8 bytes
        let d = base + 0x5100;
        c.mem.w32(d, 40); c.mem.w32(d + 4, 2); c.mem.w32(d + 8, 4);
        c.mem.w16(d + 12, 1); c.mem.w16(d + 14, 32);
        // bottom row: red, green ; top row: blue, white
        c.mem.write(d + 40, &[0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255]);
        c.mem.write(d + 56, &[0, 0, 0, 0, 0, 0, 0, 0]);
        c.mem.w32(root + 0x3C0, 0x5100); c.mem.w32(root + 0x3C4, 64);
        let h = load_icon(&mut c, base, &ResName::Id(1), 32);
        assert_ne!(h, 0);
        let icon = &c.res_icons[&h];
        assert_eq!((icon.width, icon.height), (2, 2));
        assert_eq!(icon.pixels[0], 0xFF00_00FF); // top-left blue
        assert_eq!(icon.pixels[1], 0xFFFF_FFFF); // top-right white
        assert_eq!(icon.pixels[2], 0xFFFF_0000); // bottom-left red
        assert_eq!(icon.pixels[3], 0xFF00_FF00); // bottom-right green
    }
}
