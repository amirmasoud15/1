//! IDirect3DDevice7 + a fixed-function software rasterizer.
//!
//! Stage 4 of the 10-stage plan. Transforms vertices (world/view/projection or
//! pre-transformed XYZRHW), does directional/point lighting, then rasterizes
//! triangles with a z-buffer, perspective-correct texture mapping, Gouraud
//! shading, alpha blending and culling into a DirectDraw surface (the render
//! target). All stored floats are kept as IEEE bit patterns (`u32`) to stay
//! clear of the toolchain's float constant-evaluation limits; math happens in
//! runtime `f32` locals.

use crate::cpu::Cpu;
use crate::ddraw::{Surface, DD_OK, E_FAIL, make_com, KIND_DEV};
use crate::gdi::{read_px, write_px};

// Render-state indices (D3DRENDERSTATETYPE).
const RS_ZENABLE: usize = 7;
const RS_FILLMODE: usize = 8;
const RS_SHADEMODE: usize = 9;
const RS_ZWRITEENABLE: usize = 14;
const RS_ALPHATESTENABLE: usize = 15;
const RS_SRCBLEND: usize = 19;
const RS_DESTBLEND: usize = 20;
const RS_CULLMODE: usize = 22;
const RS_ZFUNC: usize = 23;
const RS_ALPHAREF: usize = 24;
const RS_ALPHAFUNC: usize = 25;
const RS_ALPHABLENDENABLE: usize = 27;
const RS_LIGHTING: usize = 137;
const RS_AMBIENT: usize = 139;
const RS_COLORVERTEX: usize = 141;
// Texture-stage-state indices.
const TSS_COLOROP: usize = 1;
const TSS_COLORARG1: usize = 2;
const TSS_COLORARG2: usize = 3;
const TSS_ALPHAOP: usize = 4;
const TSS_ALPHAARG1: usize = 5;
const TSS_MAGFILTER: usize = 16;
const TSS_ADDRESSU: usize = 13;
const TSS_ADDRESSV: usize = 14;

const ONE: u32 = 0x3F80_0000; // 1.0f bits

#[derive(Clone)]
pub struct Device {
    pub target: u64,
    pub vp: [u32; 6],            // x,y,w,h (u32) + minz,maxz (f32 bits)
    pub world: [u32; 16],
    pub view: [u32; 16],
    pub proj: [u32; 16],
    pub rs: [u32; 256],
    pub tss: [[u32; 40]; 8],
    pub textures: [u64; 8],
    pub mat_diffuse: [u32; 4],
    pub mat_ambient: [u32; 4],
    pub mat_emissive: [u32; 4],
    pub lights: Vec<Light>,
    pub light_on: Vec<bool>,
    pub zbuf: Vec<f32>,
    pub zb_w: u32,
    pub zb_h: u32,
    pub in_scene: bool,
}

#[derive(Clone)]
pub struct Light {
    pub kind: u32,
    pub diffuse: [u32; 4],
    pub ambient: [u32; 4],
    pub pos: [u32; 3],
    pub dir: [u32; 3],
    pub atten0: u32, pub atten1: u32, pub atten2: u32,
}

pub(crate) fn fb(x: u32) -> f32 { f32::from_bits(x) }
pub(crate) fn tb(x: f32) -> u32 { x.to_bits() }

pub(crate) fn identity() -> [u32; 16] {
    let mut m = [0u32; 16];
    m[0] = ONE; m[5] = ONE; m[10] = ONE; m[15] = ONE;
    m
}

pub fn create_device(cpu: &mut Cpu, target: u64) -> u64 {
    let obj = make_com(cpu, KIND_DEV, target);
    let mut rs = [0u32; 256];
    rs[RS_ZENABLE] = 1; rs[RS_ZWRITEENABLE] = 1; rs[RS_ZFUNC] = 4; // LESSEQUAL
    rs[RS_CULLMODE] = 3; rs[RS_LIGHTING] = 1; rs[RS_SHADEMODE] = 2; // GOURAUD
    rs[RS_FILLMODE] = 3; rs[RS_SRCBLEND] = 2; rs[RS_DESTBLEND] = 1; // ONE/ZERO
    rs[RS_COLORVERTEX] = 1;
    let mut tss = [[0u32; 40]; 8];
    for s in 0..8 {
        tss[s][TSS_COLOROP] = if s == 0 { 4 } else { 1 }; // MODULATE / DISABLE
        tss[s][TSS_COLORARG1] = 2;  // TEXTURE
        tss[s][TSS_COLORARG2] = 0;  // DIFFUSE
        tss[s][TSS_ALPHAOP] = 2;    // SELECTARG1
        tss[s][TSS_ALPHAARG1] = 0;  // DIFFUSE
        tss[s][TSS_MAGFILTER] = 1;  // NEAREST (POINT)
        tss[s][TSS_ADDRESSU] = 1;   // WRAP
        tss[s][TSS_ADDRESSV] = 1;
    }
    let (w, h) = cpu.gfx.surfaces.get(&target).map(|s| (s.w, s.h)).unwrap_or((640, 480));
    let mut zb = Vec::new();
    zb.resize((w as usize) * (h as usize), fb(ONE));
    let dev = Device {
        target, vp: [0, 0, w, h, 0, ONE],
        world: identity(), view: identity(), proj: identity(),
        rs, tss, textures: [0; 8],
        mat_diffuse: [ONE, ONE, ONE, ONE], mat_ambient: [0, 0, 0, ONE],
        mat_emissive: [0, 0, 0, 0],
        lights: Vec::new(), light_on: Vec::new(),
        zbuf: zb, zb_w: w, zb_h: h, in_scene: false,
    };
    cpu.gfx.devices.insert(obj, dev);
    obj
}

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }

/// IDirect3DDevice7 method dispatch (m = vtable index).
pub fn device_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let mut dev = match cpu.gfx.devices.get(&this) { Some(d) => d.clone(), None => return E_FAIL };
    match m {
        5 => { dev.in_scene = true; cpu.gfx.devices.insert(this, dev); DD_OK } // BeginScene
        6 => { // EndScene
            dev.in_scene = false;
            cpu.gfx.devices.insert(this, dev);
            crate::ddraw::present_primary(cpu);
            DD_OK
        }
        8 => { // SetRenderTarget(surface, flags)
            let s = ca(cpu, 0);
            dev.target = s;
            let (w, h) = cpu.gfx.surfaces.get(&s).map(|x| (x.w, x.h)).unwrap_or((dev.zb_w, dev.zb_h));
            dev.vp[2] = w; dev.vp[3] = h;
            dev.zbuf.clear(); dev.zbuf.resize((w as usize) * (h as usize), fb(dev.vp[5]));
            dev.zb_w = w; dev.zb_h = h;
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        9 => { let out = ca(cpu, 1); if out != 0 { crate::ddraw::wptr(cpu, out, dev.target); } DD_OK } // GetRenderTarget
        10 => { // Clear(count, rects, flags, color, z, stencil)
            let count = ca(cpu, 0) as u32; let rects = ca(cpu, 1);
            let flags = ca(cpu, 2) as u32; let color = ca(cpu, 3) as u32;
            let z = fb(ca(cpu, 4) as u32);
            clear(cpu, &mut dev, count, rects, flags, color, z);
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        11 => { // SetTransform(type, matrix)
            let ty = ca(cpu, 0) as u32; let mp = ca(cpu, 1);
            let mut mat = [0u32; 16];
            for i in 0..16 { mat[i] = cpu.mem.load32(mp + (i as u64) * 4); }
            match ty { 1 => dev.world = mat, 2 => dev.view = mat, 3 => dev.proj = mat, _ => {} }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        12 => { // GetTransform(type, out)
            let ty = ca(cpu, 0) as u32; let out = ca(cpu, 1);
            let mat = match ty { 1 => dev.world, 2 => dev.view, 3 => dev.proj, _ => identity() };
            if out != 0 { for i in 0..16 { cpu.mem.w32(out + (i as u64) * 4, mat[i]); } }
            DD_OK
        }
        13 => { // SetViewport(vp)
            let p = ca(cpu, 0);
            for i in 0..6 { dev.vp[i] = cpu.mem.load32(p + (i as u64) * 4); }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        15 => { // GetViewport(out)
            let out = ca(cpu, 0);
            if out != 0 { for i in 0..6 { cpu.mem.w32(out + (i as u64) * 4, dev.vp[i]); } }
            DD_OK
        }
        16 => { // SetMaterial(mat)
            let p = ca(cpu, 0);
            for i in 0..4 { dev.mat_diffuse[i] = cpu.mem.load32(p + (i as u64) * 4); }
            for i in 0..4 { dev.mat_ambient[i] = cpu.mem.load32(p + 16 + (i as u64) * 4); }
            for i in 0..4 { dev.mat_emissive[i] = cpu.mem.load32(p + 48 + (i as u64) * 4); }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        18 => { // SetLight(index, light)
            let idx = ca(cpu, 0) as usize; let p = ca(cpu, 1);
            while dev.lights.len() <= idx { dev.lights.push(default_light()); dev.light_on.push(false); }
            let mut l = default_light();
            l.kind = cpu.mem.load32(p);
            for i in 0..4 { l.diffuse[i] = cpu.mem.load32(p + 4 + (i as u64) * 4); }
            for i in 0..4 { l.ambient[i] = cpu.mem.load32(p + 36 + (i as u64) * 4); }
            for i in 0..3 { l.pos[i] = cpu.mem.load32(p + 52 + (i as u64) * 4); }
            for i in 0..3 { l.dir[i] = cpu.mem.load32(p + 64 + (i as u64) * 4); }
            l.atten0 = cpu.mem.load32(p + 84); l.atten1 = cpu.mem.load32(p + 88); l.atten2 = cpu.mem.load32(p + 92);
            dev.lights[idx] = l;
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        20 => { // SetRenderState(state, value)
            let st = ca(cpu, 0) as usize; let v = ca(cpu, 1) as u32;
            if st < 256 { dev.rs[st] = v; }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        21 => { // GetRenderState(state, out)
            let st = ca(cpu, 0) as usize; let out = ca(cpu, 1);
            if out != 0 { cpu.mem.w32(out, if st < 256 { dev.rs[st] } else { 0 }); }
            DD_OK
        }
        25 => { // DrawPrimitive(type, fvf, vertices, count, flags)
            let pt = ca(cpu, 0) as u32; let fvf = ca(cpu, 1) as u32;
            let verts = ca(cpu, 2); let count = ca(cpu, 3) as u32;
            draw_primitive(cpu, &mut dev, pt, fvf, verts, count);
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        26 => { // DrawIndexedPrimitive(type, fvf, verts, vcount, indices, icount, flags)
            let pt = ca(cpu, 0) as u32; let fvf = ca(cpu, 1) as u32;
            let verts = ca(cpu, 2); let _vc = ca(cpu, 3) as u32;
            let indices = ca(cpu, 4); let ic = ca(cpu, 5) as u32;
            draw_indexed(cpu, &mut dev, pt, fvf, verts, indices, ic);
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        35 => { // SetTexture(stage, surface)
            let stage = ca(cpu, 0) as usize; let s = ca(cpu, 1);
            if stage < 8 { dev.textures[stage] = s; }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        34 => { // GetTexture(stage, out)
            let stage = ca(cpu, 0) as usize; let out = ca(cpu, 1);
            if out != 0 { crate::ddraw::wptr(cpu, out, if stage < 8 { dev.textures[stage] } else { 0 }); }
            DD_OK
        }
        37 => { // SetTextureStageState(stage, type, value)
            let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let v = ca(cpu, 2) as u32;
            if stage < 8 && ty < 40 { dev.tss[stage][ty] = v; }
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        36 => { // GetTextureStageState(stage, type, out)
            let stage = ca(cpu, 0) as usize; let ty = ca(cpu, 1) as usize; let out = ca(cpu, 2);
            if out != 0 { cpu.mem.w32(out, if stage < 8 && ty < 40 { dev.tss[stage][ty] } else { 0 }); }
            DD_OK
        }
        44 => { // LightEnable(index, enable)
            let idx = ca(cpu, 0) as usize; let en = ca(cpu, 1) != 0;
            while dev.light_on.len() <= idx { dev.lights.push(default_light()); dev.light_on.push(false); }
            dev.light_on[idx] = en;
            cpu.gfx.devices.insert(this, dev);
            DD_OK
        }
        3 => { // GetCaps(desc) — zero-fill, report a software HAL
            let p = ca(cpu, 0);
            if p != 0 { for i in 0..(0x1F8 / 4) { cpu.mem.w32(p + (i as u64) * 4, 0); } }
            DD_OK
        }
        38 => { let out = ca(cpu, 0); if out != 0 { cpu.mem.w32(out, 0); } DD_OK } // ValidateDevice (numPasses=0 ok)
        _ => DD_OK,
    }
}

pub(crate) fn default_light() -> Light {
    Light { kind: 3, diffuse: [ONE, ONE, ONE, ONE], ambient: [0, 0, 0, ONE],
        pos: [0, 0, 0], dir: [0, 0, ONE], atten0: ONE, atten1: 0, atten2: 0 }
}

// ---- matrix math (row-vector: v' = v * M) ----
pub(crate) fn matmul(a: &[u32; 16], b: &[u32; 16]) -> [u32; 16] {
    let mut c = [0u32; 16];
    for i in 0..4 {
        for j in 0..4 {
            let mut s = 0f32;
            for k in 0..4 { s += fb(a[i * 4 + k]) * fb(b[k * 4 + j]); }
            c[i * 4 + j] = tb(s);
        }
    }
    c
}

pub(crate) struct TV { pub(crate) x: f32, pub(crate) y: f32, pub(crate) z: f32, pub(crate) rhw: f32, pub(crate) r: f32, pub(crate) g: f32, pub(crate) b: f32, pub(crate) a: f32, pub(crate) u: f32, pub(crate) v: f32 }

/// FVF layout: (stride, has_normal, has_diffuse, has_specular, texcount, rhw).
pub(crate) fn fvf_layout(fvf: u32) -> (u32, bool, bool, bool, u32, bool) {
    let rhw = fvf & 0x4 != 0;
    let normal = fvf & 0x10 != 0;
    let diffuse = fvf & 0x40 != 0;
    let specular = fvf & 0x80 != 0;
    let texcount = (fvf & 0xF00) >> 8;
    let mut stride = if rhw { 16 } else { 12 };
    if normal { stride += 12; }
    if diffuse { stride += 4; }
    if specular { stride += 4; }
    stride += texcount * 8;
    (stride, normal, diffuse, specular, texcount, rhw)
}

/// Read + transform one vertex into screen space with shading.
pub(crate) fn fetch_vertex(cpu: &Cpu, dev: &Device, base: u64, fvf: u32) -> TV {
    let (stride, normal, diffuse, _spec, texcount, rhw) = fvf_layout(fvf);
    let _ = stride;
    let mut off = base;
    let x = fb(cpu.mem.load32(off)); let y = fb(cpu.mem.load32(off + 4)); let z = fb(cpu.mem.load32(off + 8));
    off += if rhw { 16 } else { 12 };
    let rhw_in = if rhw { fb(cpu.mem.load32(base + 12)) } else { 1.0 };
    let mut nx = 0f32; let mut ny = 0f32; let mut nz = 1f32;
    if normal { nx = fb(cpu.mem.load32(off)); ny = fb(cpu.mem.load32(off + 4)); nz = fb(cpu.mem.load32(off + 8)); off += 12; }
    let mut color = 0xFFFF_FFFFu32;
    if diffuse { color = cpu.mem.load32(off); off += 4; }
    if _spec { off += 4; }
    let mut u = 0f32; let mut v = 0f32;
    if texcount > 0 { u = fb(cpu.mem.load32(off)); v = fb(cpu.mem.load32(off + 4)); }

    let (sx, sy, sz, srhw) = if rhw {
        (x, y, z, rhw_in)
    } else {
        let wvp = matmul(&matmul(&dev.world, &dev.view), &dev.proj);
        let cx = x * fb(wvp[0]) + y * fb(wvp[4]) + z * fb(wvp[8]) + fb(wvp[12]);
        let cy = x * fb(wvp[1]) + y * fb(wvp[5]) + z * fb(wvp[9]) + fb(wvp[13]);
        let cz = x * fb(wvp[2]) + y * fb(wvp[6]) + z * fb(wvp[10]) + fb(wvp[14]);
        let cw = x * fb(wvp[3]) + y * fb(wvp[7]) + z * fb(wvp[11]) + fb(wvp[15]);
        let w = if cw.abs() < 1e-9 { 1e-9 } else { cw };
        let ndx = cx / w; let ndy = cy / w; let ndz = cz / w;
        let vpx = dev.vp[0] as f32; let vpy = dev.vp[1] as f32;
        let vpw = dev.vp[2] as f32; let vph = dev.vp[3] as f32;
        let minz = fb(dev.vp[4]); let maxz = fb(dev.vp[5]);
        (vpx + (ndx + 1.0) * 0.5 * vpw, vpy + (1.0 - ndy) * 0.5 * vph,
         minz + ndz * (maxz - minz), 1.0 / w)
    };

    // shading
    let (r, g, b, a) = if !rhw && normal && dev.rs[RS_LIGHTING] != 0 {
        let lit = light_vertex(dev, nx, ny, nz, x, y, z);
        lit
    } else if diffuse && dev.rs[RS_COLORVERTEX] != 0 {
        (((color >> 16) & 0xFF) as f32, ((color >> 8) & 0xFF) as f32, (color & 0xFF) as f32, ((color >> 24) & 0xFF) as f32)
    } else if !rhw && dev.rs[RS_LIGHTING] != 0 {
        // lit but no vertex color: use material diffuse
        (fb(dev.mat_diffuse[0]) * 255.0, fb(dev.mat_diffuse[1]) * 255.0, fb(dev.mat_diffuse[2]) * 255.0, fb(dev.mat_diffuse[3]) * 255.0)
    } else {
        (255.0, 255.0, 255.0, 255.0)
    };
    TV { x: sx, y: sy, z: sz, rhw: srhw, r, g, b, a, u, v }
}

pub(crate) fn light_vertex(dev: &Device, nx: f32, ny: f32, nz: f32, px: f32, py: f32, pz: f32) -> (f32, f32, f32, f32) {
    // transform normal by world rotation
    let w = &dev.world;
    let tx = nx * fb(w[0]) + ny * fb(w[4]) + nz * fb(w[8]);
    let ty = nx * fb(w[1]) + ny * fb(w[5]) + nz * fb(w[9]);
    let tz = nx * fb(w[2]) + ny * fb(w[6]) + nz * fb(w[10]);
    let len = (tx * tx + ty * ty + tz * tz).sqrt();
    let (nx, ny, nz) = if len > 1e-9 { (tx / len, ty / len, tz / len) } else { (0.0, 0.0, 1.0) };
    let amb = dev.rs[RS_AMBIENT];
    let mut r = ((amb >> 16) & 0xFF) as f32 * fb(dev.mat_ambient[0]);
    let mut g = ((amb >> 8) & 0xFF) as f32 * fb(dev.mat_ambient[1]);
    let mut b = (amb & 0xFF) as f32 * fb(dev.mat_ambient[2]);
    r += fb(dev.mat_emissive[0]) * 255.0; g += fb(dev.mat_emissive[1]) * 255.0; b += fb(dev.mat_emissive[2]) * 255.0;
    for (i, l) in dev.lights.iter().enumerate() {
        if i >= dev.light_on.len() || !dev.light_on[i] { continue; }
        let (lx, ly, lz) = (fb(l.dir[0]), fb(l.dir[1]), fb(l.dir[2]));
        let mut ndotl;
        let mut atten = 1f32;
        if l.kind == 3 { // directional: light dir points along propagation
            ndotl = -(nx * lx + ny * ly + nz * lz);
        } else { // point
            let dx = fb(l.pos[0]) - px; let dy = fb(l.pos[1]) - py; let dz = fb(l.pos[2]) - pz;
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            let inv = if dist > 1e-9 { 1.0 / dist } else { 0.0 };
            ndotl = nx * dx * inv + ny * dy * inv + nz * dz * inv;
            atten = 1.0 / (fb(l.atten0) + fb(l.atten1) * dist + fb(l.atten2) * dist * dist).max(1e-9);
        }
        if ndotl < 0.0 { ndotl = 0.0; }
        let md = ndotl * atten;
        r += fb(l.diffuse[0]) * 255.0 * fb(dev.mat_diffuse[0]) * md;
        g += fb(l.diffuse[1]) * 255.0 * fb(dev.mat_diffuse[1]) * md;
        b += fb(l.diffuse[2]) * 255.0 * fb(dev.mat_diffuse[2]) * md;
    }
    (r.min(255.0), g.min(255.0), b.min(255.0), fb(dev.mat_diffuse[3]) * 255.0)
}

pub(crate) fn clear(cpu: &mut Cpu, dev: &mut Device, count: u32, rects: u64, flags: u32, color: u32, z: f32) {
    let s = match cpu.gfx.surfaces.get(&dev.target) { Some(v) => v.clone(), None => return };
    let argb = 0xFF00_0000 | (color & 0x00FF_FFFF);
    let do_target = flags & 1 != 0;
    let do_z = flags & 2 != 0;
    let mut regions: Vec<(u32, u32, u32, u32)> = Vec::new();
    if count == 0 || rects == 0 {
        regions.push((0, 0, s.w, s.h));
    } else {
        for i in 0..count as u64 {
            let r = rects + i * 16;
            let l = cpu.mem.load32(r).max(0);
            let t = cpu.mem.load32(r + 4).max(0);
            let rr = cpu.mem.load32(r + 8).min(s.w);
            let bb = cpu.mem.load32(r + 12).min(s.h);
            if rr > l && bb > t { regions.push((l, t, rr - l, bb - t)); }
        }
    }
    for &(rx, ry, rw, rh) in &regions {
        if do_target {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    write_px(&mut cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, argb);
                }
            }
        }
        if do_z {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    let idx = (y * dev.zb_w + x) as usize;
                    if idx < dev.zbuf.len() { dev.zbuf[idx] = z; }
                }
            }
        }
    }
}

pub(crate) fn draw_primitive(cpu: &mut Cpu, dev: &mut Device, pt: u32, fvf: u32, verts: u64, count: u32) {
    let (stride, _, _, _, _, _) = fvf_layout(fvf);
    let mut tvs: Vec<TV> = Vec::new();
    for i in 0..count as u64 { tvs.push(fetch_vertex(cpu, dev, verts + i * stride as u64, fvf)); }
    emit_primitives(cpu, dev, pt, &tvs);
}

pub(crate) fn draw_indexed(cpu: &mut Cpu, dev: &mut Device, pt: u32, fvf: u32, verts: u64, indices: u64, ic: u32) {
    let (stride, _, _, _, _, _) = fvf_layout(fvf);
    // transform the referenced vertices lazily via a cache
    let mut cache: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    let mut tvs: Vec<TV> = Vec::new();
    let mut idxs: Vec<usize> = Vec::new();
    for i in 0..ic as u64 {
        let vi = cpu.mem.load16(indices + i * 2) as u32;
        let slot = match cache.get(&vi) { Some(&s) => s, None => {
            let s = tvs.len();
            tvs.push(fetch_vertex(cpu, dev, verts + vi as u64 * stride as u64, fvf));
            cache.insert(vi, s); s
        }};
        idxs.push(slot);
    }
    emit_indexed(cpu, dev, pt, &tvs, &idxs);
}

pub(crate) fn emit_primitives(cpu: &mut Cpu, dev: &mut Device, pt: u32, v: &[TV]) {
    match pt {
        4 => { let mut i = 0; while i + 2 < v.len() { tri(cpu, dev, &v[i], &v[i + 1], &v[i + 2]); i += 3; } }
        5 => { let mut i = 0; while i + 2 < v.len() {
            if i % 2 == 0 { tri(cpu, dev, &v[i], &v[i + 1], &v[i + 2]); }
            else { tri(cpu, dev, &v[i + 1], &v[i], &v[i + 2]); }
            i += 1; } }
        6 => { let mut i = 1; while i + 1 < v.len() { tri(cpu, dev, &v[0], &v[i], &v[i + 1]); i += 1; } }
        _ => {}
    }
}

pub(crate) fn emit_indexed(cpu: &mut Cpu, dev: &mut Device, pt: u32, v: &[TV], idx: &[usize]) {
    match pt {
        4 => { let mut i = 0; while i + 2 < idx.len() { tri(cpu, dev, &v[idx[i]], &v[idx[i + 1]], &v[idx[i + 2]]); i += 3; } }
        5 => { let mut i = 0; while i + 2 < idx.len() {
            if i % 2 == 0 { tri(cpu, dev, &v[idx[i]], &v[idx[i + 1]], &v[idx[i + 2]]); }
            else { tri(cpu, dev, &v[idx[i + 1]], &v[idx[i]], &v[idx[i + 2]]); }
            i += 1; } }
        6 => { let mut i = 1; while i + 1 < idx.len() { tri(cpu, dev, &v[idx[0]], &v[idx[i]], &v[idx[i + 1]]); i += 1; } }
        _ => {}
    }
}

pub(crate) fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

pub(crate) fn tri(cpu: &mut Cpu, dev: &mut Device, a: &TV, b: &TV, c: &TV) {
    let s = match cpu.gfx.surfaces.get(&dev.target) { Some(v) => v.clone(), None => return };
    let area = edge(a.x, a.y, b.x, b.y, c.x, c.y);
    if area.abs() < 1e-7 { return; }
    // cull: front face = clockwise in y-down screen (area > 0).
    let cull = dev.rs[RS_CULLMODE];
    if cull == 2 && area > 0.0 { return; }   // CULL_CW
    if cull == 3 && area < 0.0 { return; }   // CULL_CCW
    // near-clip: skip if any vertex behind the eye (XYZ path gives rhw<=0)
    if a.rhw <= 0.0 || b.rhw <= 0.0 || c.rhw <= 0.0 { return; }

    let minx = a.x.min(b.x).min(c.x).floor().max(0.0) as i32;
    let maxx = a.x.max(b.x).max(c.x).ceil().min(s.w as f32) as i32;
    let miny = a.y.min(b.y).min(c.y).floor().max(0.0) as i32;
    let maxy = a.y.max(b.y).max(c.y).ceil().min(s.h as f32) as i32;
    let tex = if dev.textures[0] != 0 { cpu.gfx.surfaces.get(&dev.textures[0]).cloned() } else { None };
    let flat = dev.rs[RS_SHADEMODE] == 1;
    let inv_area = 1.0 / area;

    for py in miny..maxy {
        for px in minx..maxx {
            let fx = px as f32 + 0.5; let fy = py as f32 + 0.5;
            let w0 = edge(b.x, b.y, c.x, c.y, fx, fy) * inv_area;
            let w1 = edge(c.x, c.y, a.x, a.y, fx, fy) * inv_area;
            let w2 = edge(a.x, a.y, b.x, b.y, fx, fy) * inv_area;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 { continue; }
            let z = w0 * a.z + w1 * b.z + w2 * c.z;
            let idx = (py as u32 * dev.zb_w + px as u32) as usize;
            if dev.rs[RS_ZENABLE] != 0 && idx < dev.zbuf.len() {
                if !depth_pass(dev.rs[RS_ZFUNC], z, dev.zbuf[idx]) { continue; }
            }
            // perspective-correct interpolation weights
            let p0 = w0 * a.rhw; let p1 = w1 * b.rhw; let p2 = w2 * c.rhw;
            let psum = p0 + p1 + p2;
            let inv = if psum.abs() > 1e-12 { 1.0 / psum } else { 0.0 };
            let (r, g, bl, al) = if flat {
                (a.r, a.g, a.b, a.a)
            } else {
                ((p0 * a.r + p1 * b.r + p2 * c.r) * inv,
                 (p0 * a.g + p1 * b.g + p2 * c.g) * inv,
                 (p0 * a.b + p1 * b.b + p2 * c.b) * inv,
                 (p0 * a.a + p1 * b.a + p2 * c.a) * inv)
            };
            let mut cr = r; let mut cg = g; let mut cb = bl; let mut ca = al;
            if let Some(t) = &tex {
                let u = (p0 * a.u + p1 * b.u + p2 * c.u) * inv;
                let v = (p0 * a.v + p1 * b.v + p2 * c.v) * inv;
                let tc = sample_tex(cpu, dev, t, u, v);
                let tr = ((tc >> 16) & 0xFF) as f32;
                let tg = ((tc >> 8) & 0xFF) as f32;
                let tb = (tc & 0xFF) as f32;
                let ta = ((tc >> 24) & 0xFF) as f32;
                let op = dev.tss[0][TSS_COLOROP];
                match op {
                    1 => {} // DISABLE: keep diffuse
                    2 => { // SELECTARG1
                        if dev.tss[0][TSS_COLORARG1] & 0xFF == 2 { cr = tr; cg = tg; cb = tb; }
                    }
                    3 => { // SELECTARG2
                        if dev.tss[0][TSS_COLORARG2] & 0xFF == 2 { cr = tr; cg = tg; cb = tb; }
                    }
                    4 => { cr = r * tr / 255.0; cg = g * tg / 255.0; cb = bl * tb / 255.0; } // MODULATE
                    5 => { cr = (r * tr / 255.0 * 2.0).min(255.0); cg = (g * tg / 255.0 * 2.0).min(255.0); cb = (bl * tb / 255.0 * 2.0).min(255.0); }
                    7 => { cr = (r + tr).min(255.0); cg = (g + tg).min(255.0); cb = (bl + tb).min(255.0); } // ADD
                    _ => { cr = r * tr / 255.0; cg = g * tg / 255.0; cb = bl * tb / 255.0; }
                }
                let aop = dev.tss[0][TSS_ALPHAOP];
                if aop == 4 { ca = al * ta / 255.0; }
                else if aop == 2 && dev.tss[0][TSS_ALPHAARG1] & 0xFF == 2 { ca = ta; }
            }
            // alpha test
            if dev.rs[RS_ALPHATESTENABLE] != 0 {
                if !depth_pass(dev.rs[RS_ALPHAFUNC], ca, dev.rs[RS_ALPHAREF] as f32) { continue; }
            }
            let mut out = ((ca as u32) << 24) | ((cr as u32) << 16) | ((cg as u32) << 8) | (cb as u32);
            if dev.rs[RS_ALPHABLENDENABLE] != 0 {
                let dst = read_px(&cpu.mem, s.addr, s.pitch, px as u32, py as u32, s.bpp, s.masks, s.palette);
                out = blend(dev, out, dst);
            }
            write_px(&mut cpu.mem, s.addr, s.pitch, px as u32, py as u32, s.bpp, s.masks, out);
            if dev.rs[RS_ZENABLE] != 0 && dev.rs[RS_ZWRITEENABLE] != 0 && idx < dev.zbuf.len() {
                dev.zbuf[idx] = z;
            }
        }
    }
}

pub(crate) fn depth_pass(func: u32, z: f32, refz: f32) -> bool {
    match func {
        1 => false, 2 => z < refz, 3 => z == refz, 4 => z <= refz,
        5 => z > refz, 6 => z != refz, 7 => z >= refz, 8 => true, _ => true,
    }
}

pub(crate) fn blend_factor(dev: &Device, mode: u32, src: u32, dst: u32, which: bool) -> (f32, f32, f32, f32) {
    let sa = ((src >> 24) & 0xFF) as f32 / 255.0;
    let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
    let sc = |sh: u32| ((src >> sh) & 0xFF) as f32 / 255.0;
    let dc = |sh: u32| ((dst >> sh) & 0xFF) as f32 / 255.0;
    let _ = which;
    match mode {
        1 => (0.0, 0.0, 0.0, 0.0),                 // ZERO
        2 => (1.0, 1.0, 1.0, 1.0),                 // ONE
        3 => (sc(16), sc(8), sc(0), sa),           // SRCCOLOR
        4 => (1.0 - sc(16), 1.0 - sc(8), 1.0 - sc(0), 1.0 - sa),
        5 => (sa, sa, sa, sa),                     // SRCALPHA
        6 => (1.0 - sa, 1.0 - sa, 1.0 - sa, 1.0 - sa),
        7 => (da, da, da, da),                     // DESTALPHA
        8 => (1.0 - da, 1.0 - da, 1.0 - da, 1.0 - da),
        9 => (dc(16), dc(8), dc(0), da),           // DESTCOLOR
        10 => (1.0 - dc(16), 1.0 - dc(8), 1.0 - dc(0), 1.0 - da),
        _ => (1.0, 1.0, 1.0, 1.0),
    }
}

pub(crate) fn blend(dev: &Device, src: u32, dst: u32) -> u32 {
    let (sr, sg, sb, sa) = blend_factor(dev, dev.rs[RS_SRCBLEND], src, dst, true);
    let (dr, dg, db, da) = blend_factor(dev, dev.rs[RS_DESTBLEND], src, dst, false);
    let f = |sh: u32, s: f32, d: f32| -> u32 {
        let sv = ((src >> sh) & 0xFF) as f32;
        let dv = ((dst >> sh) & 0xFF) as f32;
        ((sv * s + dv * d).min(255.0).max(0.0)) as u32
    };
    let r = f(16, sr, dr); let g = f(8, sg, dg); let b = f(0, sb, db);
    let a = (((((src >> 24) & 0xFF) as f32) * sa + (((dst >> 24) & 0xFF) as f32) * da).min(255.0)) as u32;
    (a << 24) | (r << 16) | (g << 8) | b
}

pub(crate) fn sample_tex(cpu: &Cpu, dev: &Device, t: &Surface, u: f32, v: f32) -> u32 {
    let tw = t.w as f32; let th = t.h as f32;
    let addr_u = dev.tss[0][TSS_ADDRESSU];
    let addr_v = dev.tss[0][TSS_ADDRESSV];
    let wrap = |x: f32, mode: u32| -> f32 {
        match mode {
            3 => x.max(0.0).min(1.0),                 // CLAMP
            2 => { let m = x.abs() % 2.0; if m > 1.0 { 2.0 - m } else { m } } // MIRROR
            _ => x - x.floor(),                        // WRAP
        }
    };
    let uu = wrap(u, addr_u) * tw;
    let vv = wrap(v, addr_v) * th;
    let x = (uu.floor() as i32).max(0).min(t.w as i32 - 1) as u32;
    let y = (vv.floor() as i32).max(0).min(t.h as i32 - 1) as u32;
    if dev.tss[0][TSS_MAGFILTER] == 2 {
        // bilinear
        let x1 = (x + 1).min(t.w - 1); let y1 = (y + 1).min(t.h - 1);
        let fx = uu - uu.floor(); let fy = vv - vv.floor();
        let c00 = read_px(&cpu.mem, t.addr, t.pitch, x, y, t.bpp, t.masks, t.palette);
        let c10 = read_px(&cpu.mem, t.addr, t.pitch, x1, y, t.bpp, t.masks, t.palette);
        let c01 = read_px(&cpu.mem, t.addr, t.pitch, x, y1, t.bpp, t.masks, t.palette);
        let c11 = read_px(&cpu.mem, t.addr, t.pitch, x1, y1, t.bpp, t.masks, t.palette);
        let lerp = |sh: u32| -> u32 {
            let a = ((c00 >> sh) & 0xFF) as f32 * (1.0 - fx) + ((c10 >> sh) & 0xFF) as f32 * fx;
            let b = ((c01 >> sh) & 0xFF) as f32 * (1.0 - fx) + ((c11 >> sh) & 0xFF) as f32 * fx;
            (a * (1.0 - fy) + b * fy) as u32
        };
        return 0xFF00_0000 | (lerp(16) << 16) | (lerp(8) << 8) | lerp(0);
    }
    read_px(&cpu.mem, t.addr, t.pitch, x, y, t.bpp, t.masks, t.palette)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Cpu, RSP};
    use crate::memory::GuestMemory;
    use crate::ddraw::{make_com, KIND_SURF, KIND_DEV, COM_BASE};
    use crate::gdi::{galloc, MASK_XRGB, read_px};

    // IEEE bit patterns (avoid toolchain float const-eval).
    const F0: u32 = 0; const F1: u32 = 0x3F80_0000;
    const F5: u32 = 0x40A0_0000; const F10: u32 = 0x4120_0000;
    const F35: u32 = 0x420C_0000; const F40: u32 = 0x4220_0000; const F50: u32 = 0x4248_0000;
    const F05: u32 = 0x3F00_0000; const FN05: u32 = 0xBF00_0000;
    const F02: u32 = 0x3E4C_CCCD; const F08: u32 = 0x3F4C_CCCD;

    fn tcpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32; c.r[RSP] = 0x80000;
        crate::win32::register_builtins(&mut c);
        c
    }
    fn call(c: &mut Cpu, id: u32, args: &[u64]) -> u64 {
        for (i, &v) in args.iter().enumerate() { c.mem.w32(c.r[RSP] + 4 + (i as u64) * 4, v as u32); }
        crate::win32::dispatch_thunk(c, id)
    }
    fn dm(c: &mut Cpu, dev: u64, m: u32, params: &[u64]) -> u64 {
        let mut args = vec![dev]; args.extend_from_slice(params);
        call(c, COM_BASE + KIND_DEV * 100 + m, &args)
    }
    fn make_surface(c: &mut Cpu, w: u32, h: u32) -> u64 {
        let obj = make_com(c, KIND_SURF, 0);
        let addr = galloc(c, (w * 4 * h) as u64);
        c.gfx.surfaces.insert(obj, Surface { w, h, bpp: 32, pitch: w * 4, addr,
            masks: MASK_XRGB, caps: 0x40, caps2: 0, palette: 0, palette_obj: 0,
            ck_src: 0, ck_dst: 0, has_ck_src: false, has_ck_dst: false,
            attached: Vec::new(), locked: false, is_primary: false });
        obj
    }
    fn setup(w: u32, h: u32) -> (Cpu, u64, u64) {
        let mut c = tcpu();
        let target = make_surface(&mut c, w, h);
        let dev = create_device(&mut c, target);
        (c, dev, target)
    }
    fn px(c: &Cpu, target: u64, x: u32, y: u32) -> u32 {
        let s = &c.gfx.surfaces[&target];
        read_px(&c.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, 0) & 0xFF_FFFF
    }
    fn rs(c: &mut Cpu, dev: u64, st: u32, v: u32) { dm(c, dev, 20, &[st as u64, v as u64]); }

    #[test]
    fn d3d_clear() {
        let (mut c, dev, target) = setup(32, 32);
        dm(&mut c, dev, 10, &[0, 0, 1, 0x0000_FF, F1 as u64, 0]); // Clear TARGET blue
        assert_eq!(px(&c, target, 0, 0), 0x0000FF);
        assert_eq!(px(&c, target, 31, 31), 0x0000FF);
    }

    #[test]
    fn d3d_rhw_triangle() {
        let (mut c, dev, target) = setup(64, 64);
        rs(&mut c, dev, 22, 1); // CULL_NONE
        rs(&mut c, dev, 137, 0); // LIGHTING off
        rs(&mut c, dev, 7, 0); // ZENABLE off
        dm(&mut c, dev, 10, &[0, 0, 1, 0, F1 as u64, 0]); // clear black
        // XYZRHW|DIFFUSE, stride 20
        let v = 0x8000;
        let tri = [[F10, F10, F0, F1], [F50, F10, F0, F1], [F10, F50, F0, F1]];
        for i in 0..3 {
            let b = v + (i as u64) * 20;
            for j in 0..4 { c.mem.w32(b + (j as u64) * 4, tri[i][j]); }
            c.mem.w32(b + 16, 0xFFFF_0000); // red
        }
        dm(&mut c, dev, 25, &[4, 0x44, v, 3, 0]); // DrawPrimitive TRIANGLELIST
        assert_eq!(px(&c, target, 20, 20), 0xFF0000, "triangle interior");
        assert_eq!(px(&c, target, 60, 60), 0x000000, "outside triangle");
    }

    #[test]
    fn d3d_zbuffer() {
        let (mut c, dev, target) = setup(64, 64);
        rs(&mut c, dev, 22, 1); rs(&mut c, dev, 137, 0);
        rs(&mut c, dev, 7, 1); rs(&mut c, dev, 14, 1); rs(&mut c, dev, 23, 4); // Z on, write, LESSEQUAL
        dm(&mut c, dev, 10, &[0, 0, 3, 0, F1 as u64, 0]); // clear target+z
        let v = 0x8000;
        // far blue triangle z=0.8 covering center
        let far = [[F10, F10, F08, F1], [F50, F10, F08, F1], [F10, F50, F08, F1]];
        for i in 0..3 { let b = v + (i as u64) * 20; for j in 0..4 { c.mem.w32(b + (j as u64) * 4, far[i][j]); } c.mem.w32(b + 16, 0xFF00_00FF); }
        dm(&mut c, dev, 25, &[4, 0x44, v, 3, 0]);
        // near red triangle z=0.2 same area
        let near = [[F10, F10, F02, F1], [F50, F10, F02, F1], [F10, F50, F02, F1]];
        for i in 0..3 { let b = v + (i as u64) * 20; for j in 0..4 { c.mem.w32(b + (j as u64) * 4, near[i][j]); } c.mem.w32(b + 16, 0xFFFF_0000); }
        dm(&mut c, dev, 25, &[4, 0x44, v, 3, 0]);
        assert_eq!(px(&c, target, 20, 20), 0xFF0000, "near triangle must win depth test");
    }

    #[test]
    fn d3d_textured_quad() {
        let (mut c, dev, target) = setup(64, 64);
        rs(&mut c, dev, 22, 1); rs(&mut c, dev, 137, 0); rs(&mut c, dev, 7, 0);
        dm(&mut c, dev, 10, &[0, 0, 1, 0, F1 as u64, 0]);
        // 2x2 texture: (0,0)=red (1,0)=green (0,1)=blue (1,1)=white
        let tex = make_surface(&mut c, 2, 2);
        let ta = c.gfx.surfaces[&tex].addr;
        c.mem.w32(ta, 0x00FF_0000); c.mem.w32(ta + 4, 0x0000_FF00);
        c.mem.w32(ta + 8, 0x0000_00FF); c.mem.w32(ta + 12, 0x00FF_FFFF);
        dm(&mut c, dev, 35, &[0, tex]); // SetTexture
        dm(&mut c, dev, 37, &[0, 1, 4]); // COLOROP=MODULATE
        dm(&mut c, dev, 37, &[0, 2, 2]); // COLORARG1=TEXTURE
        dm(&mut c, dev, 37, &[0, 3, 0]); // COLORARG2=DIFFUSE
        // XYZRHW|DIFFUSE|TEX1 = 0x4|0x40|0x100 = 0x144, stride 28
        let v = 0x8000;
        // quad (0,0)-(40,40), uv (0,0)-(1,1), white diffuse
        let verts = [
            [F0, F0, F0, F1, F0, F0], [F40, F0, F0, F1, F1, F0],
            [F0, F40, F0, F1, F0, F1], [F40, F40, F0, F1, F1, F1],
        ];
        for i in 0..4 {
            let b = v + (i as u64) * 28;
            for j in 0..4 { c.mem.w32(b + (j as u64) * 4, verts[i][j]); }
            c.mem.w32(b + 16, 0xFFFF_FFFF);
            c.mem.w32(b + 20, verts[i][4]); c.mem.w32(b + 24, verts[i][5]);
        }
        // two triangles: 0,1,2 and 1,3,2
        let idx: [u16; 6] = [0, 1, 2, 1, 3, 2];
        for i in 0..6 { c.mem.store16(0x8200 + (i as u64) * 2, idx[i]); }
        dm(&mut c, dev, 26, &[4, 0x144, v, 4, 0x8200, 6, 0]); // DrawIndexedPrimitive
        assert_eq!(px(&c, target, 5, 5), 0xFF0000, "top-left texel red");
        assert_eq!(px(&c, target, 35, 35), 0xFFFFFF, "bottom-right texel white");
    }

    #[test]
    fn d3d_transform_pipeline() {
        let (mut c, dev, target) = setup(64, 64);
        rs(&mut c, dev, 22, 1); rs(&mut c, dev, 137, 0); rs(&mut c, dev, 7, 0);
        dm(&mut c, dev, 10, &[0, 0, 1, 0, F1 as u64, 0]);
        // identity world/view/proj (defaults). XYZ|DIFFUSE = 0x42, stride 16.
        let v = 0x8000;
        let verts = [[FN05, FN05, F0], [F05, FN05, F0], [F0, F05, F0]];
        for i in 0..3 {
            let b = v + (i as u64) * 16;
            for j in 0..3 { c.mem.w32(b + (j as u64) * 4, verts[i][j]); }
            c.mem.w32(b + 12, 0xFF00_FF00); // green
        }
        dm(&mut c, dev, 25, &[4, 0x42, v, 3, 0]);
        // NDC (0,0) -> screen center (32,32); triangle covers it
        assert_eq!(px(&c, target, 32, 30), 0x00FF00, "transformed triangle at center");
    }
}
