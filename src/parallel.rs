//! Host-side parallelism (stage 10): several host worker threads sharing
//! memory, used on the renderer's per-frame hot path.
//!
//! Guest threads stay cooperative (deterministic, race-free) — but the heavy
//! software-rasterizer work that runs *every frame* (converting a guest
//! surface into the RGBA framebuffer) is split across host cores with
//! `std::thread::scope` and disjoint `&mut` row bands. `GuestMemory` itself is
//! `!Sync` (its page cache uses `Cell`), so we first snapshot the surface bytes
//! into a plain `Vec<u8>` and let workers decode from that shared slice.
//!
//! `SIMORGH_THREADS=N` overrides the worker count (1 = serial). Zero deps.

/// Number of host workers: available parallelism, capped to a sane range.
pub fn workers() -> usize {
    if let Ok(v) = std::env::var("SIMORGH_THREADS") {
        if let Ok(n) = v.parse::<usize>() { return n.max(1).min(64); }
    }
    std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1).max(1).min(16)
}

fn mask_shift(m: u32) -> u32 {
    if m == 0 { return 0; }
    let mut s = 0u32; let mut v = m;
    while v & 1 == 0 { v >>= 1; s += 1; }
    s
}
fn mask_bits(m: u32) -> u32 {
    if m == 0 { return 0; }
    let mut n = 0u32; let mut v = m >> mask_shift(m);
    while v & 1 == 1 { v >>= 1; n += 1; }
    n
}

/// Precomputed mask decode: combined right-shift per channel (shift+bits-8),
/// computed once per surface instead of per pixel.
#[derive(Clone, Copy)]
struct MaskDec {
    masks: [u32; 4],
    sh: [i32; 4],
}

impl MaskDec {
    fn new(masks: (u32, u32, u32, u32)) -> MaskDec {
        let m = [masks.0, masks.1, masks.2, masks.3];
        let mut sh = [0i32; 4];
        for i in 0..4 {
            sh[i] = if m[i] != 0 { mask_shift(m[i]) as i32 + mask_bits(m[i]) as i32 - 8 } else { 0 };
        }
        MaskDec { masks: m, sh }
    }
}

/// Decode one pixel from a snapshot byte slice at byte offset `o`.
/// `pal` is a 256-entry RGBX palette snapshot (empty when bpp != 8).
fn px_at(snap: &[u8], o: usize, bpp: u32, md: &MaskDec, pal: &[u8]) -> u32 {
    // Offsets are valid by construction; direct indexing avoids Option overhead.
    let raw = match bpp {
        8 => snap[o] as u32,
        16 => snap[o] as u32 | ((snap[o + 1] as u32) << 8),
        24 => snap[o] as u32 | ((snap[o + 1] as u32) << 8) | ((snap[o + 2] as u32) << 16),
        _ => snap[o] as u32 | ((snap[o + 1] as u32) << 8)
            | ((snap[o + 2] as u32) << 16) | ((snap[o + 3] as u32) << 24),
    };
    if bpp == 8 {
        if !pal.is_empty() {
            let e = (raw as usize) * 4;
            return 0xFF00_0000 | ((pal[e] as u32) << 16) | ((pal[e + 1] as u32) << 8) | pal[e + 2] as u32;
        }
        return 0xFF00_0000 | (raw << 16) | (raw << 8) | raw;
    }
    let mut ch = [0u32; 4];
    for i in 0..4 {
        if md.masks[i] != 0 {
            let v = raw & md.masks[i];
            ch[i] = if md.sh[i] >= 0 { v >> md.sh[i] } else { v << (-md.sh[i]) };
        }
    }
    let a = if md.masks[3] != 0 { ch[3] } else { 255 };
    (a << 24) | (ch[0] << 16) | (ch[1] << 8) | ch[2]
}

/// Convert rows `[y0, y0+rows)` of a surface snapshot into RGBA `out`.
fn convert_rows(
    snap: &[u8], w: u32, pitch: u32, bpp: u32, md: &MaskDec,
    pal: &[u8], out: &mut [u8], y0: u32, rows: u32,
) {
    let bbytes = (bpp / 8) as usize;
    for yy in 0..rows {
        let y = y0 + yy;
        let src_row = (y as usize) * (pitch as usize);
        let dst_row = (yy as usize) * (w as usize) * 4;
        for x in 0..w as usize {
            let c = px_at(snap, src_row + x * bbytes, bpp, md, pal);
            let o = dst_row + x * 4;
            out[o] = ((c >> 16) & 0xFF) as u8;
            out[o + 1] = ((c >> 8) & 0xFF) as u8;
            out[o + 2] = (c & 0xFF) as u8;
            out[o + 3] = 255;
        }
    }
}

/// Convert a whole surface snapshot to RGBA, splitting row bands across host
/// workers when the surface is large enough to amortize thread spawn.
pub fn convert_to_rgba(
    snap: &[u8], w: u32, h: u32, pitch: u32, bpp: u32, masks: (u32, u32, u32, u32),
    pal: &[u8], out: &mut [u8],
) {
    let md = MaskDec::new(masks);
    let n = workers();
    let pixels = (w as usize) * (h as usize);
    if n <= 1 || pixels < 32_768 || h < n as u32 {
        convert_rows(snap, w, pitch, bpp, &md, pal, out, 0, h);
        return;
    }
    let band = (h + n as u32 - 1) / n as u32;
    let row_bytes = (w as usize) * 4;
    std::thread::scope(|scope| {
        let mut y = 0u32;
        for chunk in out.chunks_mut(band as usize * row_bytes) {
            let rows = band.min(h - y);
            let y0 = y;
            let md = md;
            scope.spawn(move || {
                convert_rows(snap, w, pitch, bpp, &md, pal, chunk, y0, rows);
            });
            y += rows;
            if y >= h { break; }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_is_sane() {
        let n = workers();
        assert!(n >= 1 && n <= 64);
    }

    #[test]
    fn parallel_matches_serial_32bpp() {
        let (w, h, pitch) = (256u32, 256u32, 1024u32);
        let mut snap = vec![0u8; (pitch * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = (y * pitch + x * 4) as usize;
                let c = 0xFF00_0000u32 | (x << 8) | y; // ARGB-ish
                snap[o..o + 4].copy_from_slice(&c.to_le_bytes());
            }
        }
        let masks = (0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000);
        let mut serial = vec![0u8; (w * h * 4) as usize];
        let md = MaskDec::new(masks);
        convert_rows(&snap, w, pitch, 32, &md, &[], &mut serial, 0, h);
        let mut par = vec![0u8; (w * h * 4) as usize];
        convert_to_rgba(&snap, w, h, pitch, 32, masks, &[], &mut par);
        assert_eq!(serial, par);
        // Pixel (x=1,y=2): green=x=1, blue=y=2, red=0.
        let o = (2 * w + 1) as usize * 4;
        assert_eq!((par[o], par[o + 1], par[o + 2]), (0, 1, 2));
    }

    #[test]
    fn parallel_matches_serial_8bpp_palette() {
        let (w, h, pitch) = (128u32, 128u32, 128u32);
        let mut snap = vec![0u8; (pitch * h) as usize];
        for i in 0..snap.len() { snap[i] = (i % 256) as u8; }
        let mut pal = vec![0u8; 256 * 4];
        for i in 0..256 { pal[i * 4] = i as u8; pal[i * 4 + 1] = (255 - i) as u8; pal[i * 4 + 2] = 128; }
        let mut serial = vec![0u8; (w * h * 4) as usize];
        let md = MaskDec::new((0, 0, 0, 0));
        convert_rows(&snap, w, pitch, 8, &md, &pal, &mut serial, 0, h);
        let mut par = vec![0u8; (w * h * 4) as usize];
        convert_to_rgba(&snap, w, h, pitch, 8, (0, 0, 0, 0), &pal, &mut par);
        assert_eq!(serial, par);
    }
}
