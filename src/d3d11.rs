//! Direct3D 11 software implementation (stage 17).
//!
//! D3D11 has no fixed-function pipeline, so this module is built around the
//! DXBC interpreter in `crate::dxbc`: `Draw*` runs the bound vertex shader per
//! vertex, assembles primitives according to the input topology, rasterizes with
//! perspective-correct interpolation and a real depth buffer, then runs the pixel
//! shader per covered sample. Constant buffers, vertex/index buffers, texture
//! SRVs and sampler state are read straight out of guest memory.
//!
//! COM thunk ids use `COM11_BASE` (stride 200, `ID3D11DeviceContext` has 115
//! methods); `ComObj.kind = 70 + kind11`. Vtable order and argument counts are
//! taken from the published `d3d11.idl` interface definitions.
//!
//! Honest limits: one render target is rasterized (extra RTV bindings are kept
//! but not written), no MSAA resolve, no geometry/hull/domain/compute stages,
//! no stream output, no queries beyond a stub, and stencil is stored but only
//! depth is tested. See docs/PLAN.fa.md stage 29.

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, Surface, wptr, present_surface};
use crate::dxbc::{self, Bindings, Shader, TexBind, UavBind, Vm, UAV_FLAG_RAW, UAV_FLAG_APPEND, UAV_FLAG_COUNTER};
use crate::gdi::{galloc, read_px, write_px, MASK_ARGB, MASK_XRGB, MASK_565, MASK_555};

pub const COM11_BASE: u32 = 8000;
pub const COM11_STRIDE: u32 = 200;

pub const K_DEV: u32 = 0;
pub const K_CTX: u32 = 1;
pub const K_BUF: u32 = 2;
pub const K_TEX: u32 = 3;
pub const K_VS: u32 = 4;
pub const K_PS: u32 = 5;
pub const K_IL: u32 = 6;
pub const K_RTV: u32 = 7;
pub const K_DSV: u32 = 8;
pub const K_SRV: u32 = 9;
pub const K_SAMP: u32 = 10;
pub const K_RAST: u32 = 11;
pub const K_BLEND: u32 = 12;
pub const K_DS: u32 = 13;
pub const K_QUERY: u32 = 14;
pub const K_CS: u32 = 15;
pub const K_UAV: u32 = 16;
pub const K_COUNT: u32 = 17;

pub const S_OK: u64 = 0;
pub const S_FALSE: u64 = 1;
pub const E_INVALIDARG: u64 = 0x8007_0057;
pub const E_OUTOFMEMORY: u64 = 0x8007_000E;
pub const E_NOTIMPL: u64 = 0x8000_4001;
pub const DXGI_ERROR_NOT_FOUND: u64 = 0x887A_0002;
pub const DXGI_ERROR_INVALID_CALL: u64 = 0x887A_0001;

pub const FL_11_0: u32 = 0xB000;
pub const FL_10_1: u32 = 0xA100;
pub const FL_10_0: u32 = 0xA000;

fn fb(x: u32) -> f32 { f32::from_bits(x) }
fn tb(x: f32) -> u32 { x.to_bits() }
fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }
/// Plain export: parameter `n` is argument `n` (no `this`).
fn pa(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, n as u64) }
fn clamp01(x: f32) -> f32 { if x < 0.0 { 0.0 } else if x > 1.0 { 1.0 } else { x } }

// ---------------------------------------------------------------------------
// state
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Buffer11 {
    pub addr: u64,
    pub size: u32,
    pub bind: u32,
    pub usage: u32,
    pub stride: u32,
    pub cpu_flags: u32,
    /// D3D11_RESOURCE_MISC flags (RAW / APPEND / STRUCTURED / COUNTER)
    pub misc: u32,
}

/// D3D11_RESOURCE_MISC_BUFFER_* flags
pub const MISC_BUFFER_ALLOW_RAW: u32 = 0x20;
pub const MISC_BUFFER_STRUCTURED: u32 = 0x40;
pub const MISC_BUFFER_APPEND_CONSUME: u32 = 0x40000;
pub const MISC_BUFFER_RESOURCE_CLAMP: u32 = 0x80000;
pub const BIND_UNORDERED_ACCESS: u32 = 0x80;

/// One `ID3D11UnorderedAccessView`.
#[derive(Clone)]
pub struct Uav11 {
    pub res: u64,
    pub fmt: u32,
    /// D3D11_UAV_DIMENSION: 1 buffer, 2 tex1d, 4 tex2d, 6 tex3d
    pub dim: u32,
    pub first: u32,
    pub num: u32,
    pub flags: u32,
    pub mip: u32,
    /// guest address of the hidden append/consume counter (0 = none)
    pub counter: u64,
}

#[derive(Clone)]
pub struct Shader11 {
    pub pixel: bool,
    pub prog: Option<Shader>,
    pub words: u32,
}

#[derive(Clone)]
pub struct Elem11 {
    pub name: String,
    pub index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub per_instance: bool,
    pub step: u32,
}

#[derive(Clone)]
pub struct View11 {
    pub res: u64,
    pub fmt: u32,
    pub mip: u32,
}

#[derive(Clone)]
pub struct Sampler11 {
    pub filter: u32,
    pub addr_u: u32,
    pub addr_v: u32,
    pub addr_w: u32,
    pub border: [u32; 4],
    pub min_lod: f32,
    pub max_lod: f32,
    pub cmp: u32,
}

#[derive(Clone)]
pub struct Rast11 {
    pub fill: u32,
    pub cull: u32,
    pub ccw: bool,
    pub depth_clip: bool,
    pub scissor: bool,
}

#[derive(Clone)]
pub struct Blend11 {
    pub enable: bool,
    pub src: u32,
    pub dst: u32,
    pub op: u32,
    pub src_a: u32,
    pub dst_a: u32,
    pub op_a: u32,
    pub write_mask: u8,
    pub alpha_to_coverage: bool,
}

#[derive(Clone)]
pub struct DepthState11 {
    pub depth_enable: bool,
    pub depth_write: bool,
    pub func: u32,
    pub stencil_enable: bool,
}

#[derive(Clone)]
pub struct Device11 {
    pub ctx: u64,
    pub flags: u32,
    pub feature: u32,
    pub dxgi_device: u64,
}

#[derive(Clone)]
pub struct Context11 {
    pub dev: u64,
    pub vs: u64,
    pub ps: u64,
    pub il: u64,
    pub topology: u32,
    pub vb: [u64; 8],
    pub vb_stride: [u32; 8],
    pub vb_off: [u32; 8],
    pub ib: u64,
    pub ib_fmt: u32,
    pub ib_off: u32,
    pub vs_cb: [u64; 16],
    pub ps_cb: [u64; 16],
    pub vs_srv: [u64; 16],
    pub ps_srv: [u64; 16],
    pub ps_samp: [u64; 16],
    pub rtv: [u64; 8],
    pub nrtv: u32,
    pub dsv: u64,
    pub viewports: Vec<[u32; 6]>,
    pub scissors: Vec<[i32; 4]>,
    pub rast: u64,
    pub blend: u64,
    pub ds: u64,
    pub blend_factor: [u32; 4],
    pub stencil_ref: u32,
    pub zbuf: Vec<f32>,
    pub zb_w: u32,
    pub zb_h: u32,
    pub draws: u64,
    pub pixels: u64,
    pub vs_runs: u64,
    pub ps_runs: u64,
    /// compute stage
    pub cs: u64,
    pub cs_cb: [u64; 16],
    pub cs_srv: [u64; 16],
    pub cs_uav: [u64; 8],
    pub dispatches: u64,
    pub cs_runs: u64,
}

impl Context11 {
    pub fn new(dev: u64) -> Context11 {
        Context11 {
            dev, vs: 0, ps: 0, il: 0, topology: 0,
            vb: [0; 8], vb_stride: [0; 8], vb_off: [0; 8],
            ib: 0, ib_fmt: 42, ib_off: 0,
            vs_cb: [0; 16], ps_cb: [0; 16], vs_srv: [0; 16], ps_srv: [0; 16], ps_samp: [0; 16],
            rtv: [0; 8], nrtv: 0, dsv: 0,
            viewports: Vec::new(), scissors: Vec::new(),
            rast: 0, blend: 0, ds: 0,
            blend_factor: [0x3F80_0000; 4], stencil_ref: 0,
            zbuf: Vec::new(), zb_w: 0, zb_h: 0,
            draws: 0, pixels: 0, vs_runs: 0, ps_runs: 0,
            cs: 0, cs_cb: [0; 16], cs_srv: [0; 16], cs_uav: [0; 8],
            dispatches: 0, cs_runs: 0,
        }
    }
}

fn method_count11(k: u32) -> u32 {
    match k {
        K_DEV => 43, K_CTX => 115, K_BUF => 11, K_TEX => 11,
        K_VS | K_PS | K_IL => 7,
        K_RTV | K_DSV | K_SRV | K_QUERY => 9,
        K_SAMP | K_RAST | K_BLEND | K_DS => 8,
        _ => 3,
    }
}

pub fn register_com11_thunks(cpu: &mut Cpu) {
    if cpu.gfx.com11_ready { return; }
    for k in 0..K_COUNT {
        for m in 0..method_count11(k) {
            let id = COM11_BASE + k * COM11_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.com11_ready = true;
}

pub fn make_com11(cpu: &mut Cpu, k: u32, aux: u64) -> u64 {
    register_com11_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count11(k) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COM11_BASE + k * COM11_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 70 + k, refs: 1, aux });
    obj
}

pub fn com11_nargs(id: u32) -> u64 {
    let k = (id - COM11_BASE) / COM11_STRIDE;
    let m = ((id - COM11_BASE) % COM11_STRIDE) as usize;
    // IUnknown + ID3D11DeviceChild prefix shared by every object but the device
    const CHILD: [u64; 7] = [2, 0, 0, 1, 3, 3, 2];
    const DEV: [u64; 43] = [2,0,0,
        /*3 CreateBuffer*/3, /*4 CreateTexture1D*/3, /*5 CreateTexture2D*/3, /*6 CreateTexture3D*/3,
        /*7 CreateShaderResourceView*/3, /*8 CreateUnorderedAccessView*/3,
        /*9 CreateRenderTargetView*/3, /*10 CreateDepthStencilView*/3, /*11 CreateInputLayout*/5,
        /*12 CreateVertexShader*/4, /*13 CreateGeometryShader*/4,
        /*14 CreateGeometryShaderWithStreamOutput*/6, /*15 CreatePixelShader*/4,
        /*16 CreateHullShader*/4, /*17 CreateDomainShader*/4, /*18 CreateComputeShader*/4,
        /*19 CreateClassLinkage*/2, /*20 CreateBlendState*/2, /*21 CreateDepthStencilState*/2,
        /*22 CreateRasterizerState*/2, /*23 CreateSamplerState*/2, /*24 CreateQuery*/2,
        /*25 CreatePredicate*/2, /*26 CreateCounter*/2, /*27 CreateDeferredContext*/2,
        /*28 OpenSharedResource*/2, /*29 CheckFormatSupport*/2,
        /*30 CheckMultisampleQualityLevels*/3, /*31 CheckCounterInfo*/1, /*32 CheckCounter*/9,
        /*33 CheckFeatureSupport*/3, /*34 GetPrivateData*/3, /*35 SetPrivateData*/3,
        /*36 SetPrivateDataInterface*/2, /*37 GetFeatureLevel*/0, /*38 GetCreationFlags*/0,
        /*39 GetDeviceRemovedReason*/0, /*40 GetImmediateContext*/1, /*41 SetExceptionMode*/1,
        /*42 GetExceptionMode*/0];
    const CTX: [u64; 115] = [
        2,0,0, 1,3,3,2,
        /*7  VSSetConstantBuffers*/3, /*8 PSSetShaderResources*/3, /*9 PSSetShader*/3,
        /*10 PSSetSamplers*/3, /*11 VSSetShader*/3, /*12 DrawIndexed*/3, /*13 Draw*/2,
        /*14 Map*/5, /*15 Unmap*/2, /*16 PSSetConstantBuffers*/3, /*17 IASetInputLayout*/1,
        /*18 IASetVertexBuffers*/5, /*19 IASetIndexBuffer*/3, /*20 DrawIndexedInstanced*/5,
        /*21 DrawInstanced*/4, /*22 GSSetConstantBuffers*/3, /*23 GSSetShader*/3,
        /*24 IASetPrimitiveTopology*/1, /*25 VSSetShaderResources*/3, /*26 VSSetSamplers*/3,
        /*27 Begin*/1, /*28 End*/1, /*29 GetData*/4, /*30 SetPredication*/2,
        /*31 GSSetShaderResources*/3, /*32 GSSetSamplers*/3, /*33 OMSetRenderTargets*/3,
        /*34 OMSetRenderTargetsAndUnorderedAccessViews*/7, /*35 OMSetBlendState*/3,
        /*36 OMSetDepthStencilState*/2, /*37 SOSetTargets*/3, /*38 DrawAuto*/0,
        /*39 DrawIndexedInstancedIndirect*/2, /*40 DrawInstancedIndirect*/2,
        /*41 Dispatch*/3, /*42 DispatchIndirect*/2, /*43 RSSetState*/1, /*44 RSSetViewports*/2,
        /*45 RSSetScissorRects*/2, /*46 CopySubresourceRegion*/8, /*47 CopyResource*/2,
        /*48 UpdateSubresource*/6, /*49 CopyStructureCount*/3, /*50 ClearRenderTargetView*/2,
        /*51 ClearUnorderedAccessViewUint*/2, /*52 ClearUnorderedAccessViewFloat*/2,
        /*53 ClearDepthStencilView*/3, /*54 GenerateMips*/1, /*55 SetResourceMinLOD*/2,
        /*56 GetResourceMinLOD*/1, /*57 ResolveSubresource*/5, /*58 ExecuteCommandList*/2,
        /*59 HSSetShaderResources*/3, /*60 HSSetShader*/3, /*61 HSSetSamplers*/3,
        /*62 HSSetConstantBuffers*/3, /*63 DSSetShaderResources*/3, /*64 DSSetShader*/3,
        /*65 DSSetSamplers*/3, /*66 DSSetConstantBuffers*/3, /*67 CSSetShaderResources*/3,
        /*68 CSSetUnorderedAccessViews*/4, /*69 CSSetShader*/3, /*70 CSSetSamplers*/3,
        /*71 CSSetConstantBuffers*/3, /*72 VSGetConstantBuffers*/3, /*73 PSGetShaderResources*/3,
        /*74 PSGetShader*/2, /*75 PSGetSamplers*/3, /*76 VSGetShader*/2,
        /*77 PSGetConstantBuffers*/3, /*78 IAGetInputLayout*/1, /*79 IAGetVertexBuffers*/5,
        /*80 IAGetIndexBuffer*/3, /*81 GSGetConstantBuffers*/3, /*82 GSGetShader*/2,
        /*83 IAGetPrimitiveTopology*/1, /*84 VSGetShaderResources*/3, /*85 VSGetSamplers*/3,
        /*86 GetPredication*/2, /*87 GSGetShaderResources*/3, /*88 GSGetSamplers*/3,
        /*89 OMGetRenderTargets*/3, /*90 OMGetRenderTargetsAndUnorderedAccessViews*/6,
        /*91 OMGetBlendState*/3, /*92 OMGetDepthStencilState*/2, /*93 SOGetTargets*/2,
        /*94 RSGetState*/1, /*95 RSGetViewports*/2, /*96 RSGetScissorRects*/2,
        /*97 HSGetShaderResources*/3, /*98 HSGetShader*/2, /*99 HSGetSamplers*/3,
        /*100 HSGetConstantBuffers*/3, /*101 DSGetShaderResources*/3, /*102 DSGetShader*/2,
        /*103 DSGetSamplers*/3, /*104 DSGetConstantBuffers*/3, /*105 CSGetShaderResources*/3,
        /*106 CSGetUnorderedAccessViews*/4, /*107 CSGetShader*/2, /*108 CSGetSamplers*/3,
        /*109 CSGetConstantBuffers*/3, /*110 ClearState*/0, /*111 Flush*/0,
        /*112 GetType*/0, /*113 GetContextFlags*/0, /*114 FinishCommandList*/2];
    const RES: [u64; 11] = [2,0,0,1,3,3,2, 1,1,0,1];
    const VIEW: [u64; 9] = [2,0,0,1,3,3,2, 1,1];
    const STATE: [u64; 8] = [2,0,0,1,3,3,2, 1];
    let n = match k {
        K_DEV => DEV.get(m).copied().unwrap_or(0),
        K_CTX => CTX.get(m).copied().unwrap_or(0),
        K_BUF | K_TEX => RES.get(m).copied().unwrap_or(0),
        K_RTV | K_DSV | K_SRV | K_QUERY => VIEW.get(m).copied().unwrap_or(0),
        K_SAMP | K_RAST | K_BLEND | K_DS => STATE.get(m).copied().unwrap_or(0),
        K_VS | K_PS | K_IL | K_CS | K_UAV => CHILD.get(m).copied().unwrap_or(0),
        _ => 0,
    };
    1 + n
}

pub fn dispatch_com11(cpu: &mut Cpu, id: u32) -> u64 {
    let k = (id - COM11_BASE) / COM11_STRIDE;
    let m = (id - COM11_BASE) % COM11_STRIDE;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return E_INVALIDARG };
    match m {
        0 => {
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; }
            wptr(cpu, ca(cpu, 1), this);
            return S_OK;
        }
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } return r as u64; }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 { release11(cpu, this, k); }
            return r as u64;
        }
        _ => {}
    }
    // ID3D11DeviceChild::GetDevice (slot 3) for everything but the device itself
    if k != K_DEV && m == 3 {
        let dev = if k == K_CTX { cpu.gfx.ctx11.get(&this).map(|c| c.dev).unwrap_or(0) } else { obj.aux };
        if dev != 0 {
            if let Some(o) = cpu.gfx.com.get_mut(&dev) { o.refs += 1; }
            wptr(cpu, ca(cpu, 0), dev);
        }
        return S_OK;
    }
    if k != K_DEV && (m == 4 || m == 5 || m == 6) {
        // private data: nothing stored, report not-found like a fresh object
        return if m == 4 { DXGI_ERROR_NOT_FOUND } else { S_OK };
    }
    match k {
        K_DEV => device_method(cpu, this, m),
        K_CTX => context_method(cpu, this, m),
        K_BUF => buffer_method(cpu, this, m),
        K_TEX => texture_method(cpu, this, m),
        K_RTV | K_DSV | K_SRV => view_method(cpu, this, m, k),
        K_SAMP | K_RAST | K_BLEND | K_DS => state_method(cpu, this, m, k),
        _ => S_OK,
    }
}

fn release11(cpu: &mut Cpu, this: u64, k: u32) {
    match k {
        K_DEV => { cpu.gfx.devices11.remove(&this); }
        K_CTX => { cpu.gfx.ctx11.remove(&this); }
        K_BUF => { cpu.gfx.buffers11.remove(&this); }
        K_TEX => { cpu.gfx.surfaces.remove(&this); }
        K_VS | K_PS | K_CS => { cpu.gfx.shaders11.remove(&this); }
        K_UAV => { cpu.gfx.uavs11.remove(&this); }
        K_IL => { cpu.gfx.layouts11.remove(&this); }
        K_RTV | K_DSV | K_SRV => { cpu.gfx.views11.remove(&this); }
        K_SAMP => { cpu.gfx.samplers11.remove(&this); }
        K_RAST => { cpu.gfx.rasts11.remove(&this); }
        K_BLEND => { cpu.gfx.blends11.remove(&this); }
        K_DS => { cpu.gfx.dstates11.remove(&this); }
        _ => {}
    }
    cpu.gfx.com.remove(&this);
}

// ---------------------------------------------------------------------------
// DXGI formats
// ---------------------------------------------------------------------------

/// Bytes per pixel and channel masks for the renderable formats we support.
pub fn fmt_surface(fmt: u32) -> (u32, (u32, u32, u32, u32)) {
    const MASK_RGBA: (u32, u32, u32, u32) = (0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000);
    match fmt {
        28 | 29 | 30 | 31 | 32 | 27 => (32, MASK_RGBA),
        87 | 88 | 90 | 91 | 92 | 93 => (32, MASK_ARGB),
        2 | 3 | 4 | 1 => (32, MASK_XRGB),
        85 => (16, MASK_565),
        86 => (16, MASK_555),
        65 | 61 | 62 => (8, MASK_XRGB),
        55 | 40 | 45 | 44 | 20 => (32, MASK_XRGB),
        _ => (32, MASK_ARGB),
    }
}

fn is_depth_fmt(f: u32) -> bool { matches!(f, 40 | 55 | 45 | 20 | 39 | 53 | 44 | 19) }

fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1F) as u32;
    let man = (h & 0x3FF) as u32;
    let bits = if exp == 0 {
        if man == 0 { sign << 31 }
        else {
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 { m <<= 1; e -= 1; }
            (sign << 31) | (e << 23) | ((m & 0x3FF) << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xFF << 23) | (man << 13)
    } else {
        (sign << 31) | ((exp + 127 - 15) << 23) | (man << 13)
    };
    f32::from_bits(bits)
}

/// Decode one vertex attribute into 4 lanes. Float formats yield IEEE bits,
/// integer formats yield the raw integer, exactly as the IA stage delivers them.
pub fn read_attrib(cpu: &Cpu, a: u64, fmt: u32) -> [u32; 4] {
    let m = &cpu.mem;
    let u = |v: u32, n: u32| -> u32 { tb(v as f32 / ((1u64 << n) - 1) as f32) };
    match fmt {
        2 => [m.r32(a), m.r32(a + 4), m.r32(a + 8), m.r32(a + 12)],
        3 | 4 => [m.r32(a), m.r32(a + 4), m.r32(a + 8), m.r32(a + 12)],
        6 => [m.r32(a), m.r32(a + 4), m.r32(a + 8), tb(1.0)],
        7 | 8 => [m.r32(a), m.r32(a + 4), m.r32(a + 8), 1],
        16 => [m.r32(a), m.r32(a + 4), tb(0.0), tb(1.0)],
        17 | 18 => [m.r32(a), m.r32(a + 4), 0, 1],
        41 => [m.r32(a), tb(0.0), tb(0.0), tb(1.0)],
        42 | 43 => [m.r32(a), 0, 0, 1],
        10 => [tb(f16_to_f32(m.r16(a))), tb(f16_to_f32(m.r16(a + 2))),
               tb(f16_to_f32(m.r16(a + 4))), tb(f16_to_f32(m.r16(a + 6)))],
        11 => [u(m.r16(a) as u32, 16), u(m.r16(a + 2) as u32, 16),
               u(m.r16(a + 4) as u32, 16), u(m.r16(a + 6) as u32, 16)],
        12 | 14 => [m.r16(a) as u32, m.r16(a + 2) as u32, m.r16(a + 4) as u32, m.r16(a + 6) as u32],
        34 => [tb(f16_to_f32(m.r16(a))), tb(f16_to_f32(m.r16(a + 2))), tb(0.0), tb(1.0)],
        35 => [u(m.r16(a) as u32, 16), u(m.r16(a + 2) as u32, 16), tb(0.0), tb(1.0)],
        54 => [tb(f16_to_f32(m.r16(a))), tb(0.0), tb(0.0), tb(1.0)],
        56 => [u(m.r16(a) as u32, 16), tb(0.0), tb(0.0), tb(1.0)],
        28 | 29 => [u(m.r8(a) as u32, 8), u(m.r8(a + 1) as u32, 8), u(m.r8(a + 2) as u32, 8), u(m.r8(a + 3) as u32, 8)],
        30 | 32 => [m.r8(a) as u32, m.r8(a + 1) as u32, m.r8(a + 2) as u32, m.r8(a + 3) as u32],
        87 | 91 => [u(m.r8(a + 2) as u32, 8), u(m.r8(a + 1) as u32, 8), u(m.r8(a) as u32, 8), u(m.r8(a + 3) as u32, 8)],
        49 => [u(m.r8(a) as u32, 8), u(m.r8(a + 1) as u32, 8), tb(0.0), tb(1.0)],
        61 => [u(m.r8(a) as u32, 8), tb(0.0), tb(0.0), tb(1.0)],
        24 => {
            let v = m.r32(a);
            [u(v & 0x3FF, 10), u((v >> 10) & 0x3FF, 10), u((v >> 20) & 0x3FF, 10), u((v >> 30) & 3, 2)]
        }
        _ => [m.r32(a), tb(0.0), tb(0.0), tb(1.0)],
    }
}

fn attrib_size(fmt: u32) -> u32 {
    match fmt {
        2 | 3 | 4 | 1 => 16,
        6 | 7 | 8 => 12,
        10 | 11 | 12 | 13 | 14 => 8,
        16 | 17 | 18 | 41 | 42 | 43 | 24 | 26 => 4,
        28 | 29 | 30 | 31 | 32 | 87 | 91 => 4,
        34 | 35 | 36 | 37 | 38 | 49 | 50 => 4,
        54 | 56 | 57 => 2,
        61 | 62 | 65 => 1,
        _ => 4,
    }
}

// ---------------------------------------------------------------------------
// ID3D11Device
// ---------------------------------------------------------------------------

fn device_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        3 => { // CreateBuffer(desc, initial, out)
            let desc = ca(cpu, 0); let init = ca(cpu, 1); let out = ca(cpu, 2);
            if desc == 0 { return E_INVALIDARG; }
            let size = cpu.mem.r32(desc);
            let usage = cpu.mem.r32(desc + 4);
            let bind = cpu.mem.r32(desc + 8);
            let cpu_flags = cpu.mem.r32(desc + 12);
            let misc = cpu.mem.r32(desc + 16);
            let stride = cpu.mem.r32(desc + 20);
            let obj = create_buffer_misc(cpu, this, size, bind, usage, stride, cpu_flags, misc, init);
            wptr(cpu, out, obj);
            S_OK
        }
        5 => { // CreateTexture2D(desc, initial, out)
            let desc = ca(cpu, 0); let init = ca(cpu, 1); let out = ca(cpu, 2);
            if desc == 0 { return E_INVALIDARG; }
            let w = cpu.mem.r32(desc); let h = cpu.mem.r32(desc + 4);
            let mips = cpu.mem.r32(desc + 8); let array = cpu.mem.r32(desc + 12);
            let fmt = cpu.mem.r32(desc + 16);
            let usage = cpu.mem.r32(desc + 28);
            let bind = cpu.mem.r32(desc + 32);
            let obj = create_texture2d(cpu, this, w, h, fmt, bind, usage, mips.max(1), array.max(1), init);
            wptr(cpu, out, obj);
            S_OK
        }
        4 | 6 => { // Texture1D / Texture3D: 2D path with height 1 / depth ignored
            let desc = ca(cpu, 0); let init = ca(cpu, 1); let out = ca(cpu, 2);
            let w = if desc != 0 { cpu.mem.r32(desc) } else { 1 };
            let fmt = if desc != 0 { cpu.mem.r32(if m == 4 { desc + 8 } else { desc + 16 }) } else { 28 };
            let obj = create_texture2d(cpu, this, w.max(1), 1, fmt, 8, 0, 1, 1, init);
            wptr(cpu, out, obj);
            S_OK
        }
        7 => { // CreateShaderResourceView(res, desc, out)
            let res = ca(cpu, 0); let desc = ca(cpu, 1); let out = ca(cpu, 2);
            let fmt = if desc != 0 { cpu.mem.r32(desc) } else { 0 };
            let obj = make_com11(cpu, K_SRV, res);
            cpu.gfx.views11.insert(obj, View11 { res, fmt, mip: 0 });
            wptr(cpu, out, obj);
            S_OK
        }
        9 => { // CreateRenderTargetView
            let res = ca(cpu, 0); let desc = ca(cpu, 1); let out = ca(cpu, 2);
            let fmt = if desc != 0 { cpu.mem.r32(desc) } else { 0 };
            let mip = if desc != 0 { cpu.mem.r32(desc + 8) } else { 0 };
            let obj = make_com11(cpu, K_RTV, res);
            cpu.gfx.views11.insert(obj, View11 { res, fmt, mip });
            wptr(cpu, out, obj);
            S_OK
        }
        10 => { // CreateDepthStencilView
            let res = ca(cpu, 0); let desc = ca(cpu, 1); let out = ca(cpu, 2);
            let fmt = if desc != 0 { cpu.mem.r32(desc) } else { 40 };
            let obj = make_com11(cpu, K_DSV, res);
            cpu.gfx.views11.insert(obj, View11 { res, fmt, mip: 0 });
            wptr(cpu, out, obj);
            S_OK
        }
        8 => { // CreateUnorderedAccessView(res, desc, out)
            let res = ca(cpu, 0); let desc = ca(cpu, 1); let out = ca(cpu, 2);
            let obj = create_uav(cpu, this, res, desc);
            if obj == 0 { return E_INVALIDARG; }
            wptr(cpu, out, obj);
            S_OK
        }
        11 => { // CreateInputLayout(elems, count, blob, bloblen, out)
            let elems = ca(cpu, 0); let count = ca(cpu, 1) as u32;
            let blob = ca(cpu, 2); let blen = ca(cpu, 3) as usize; let out = ca(cpu, 4);
            let ptrsz: u64 = if cpu.mode == 32 { 4 } else { 8 };
            let stride = ptrsz + 24;
            let mut list = Vec::new();
            for i in 0..count.min(32) {
                let e = elems + (i as u64) * stride;
                let np = if ptrsz == 4 { cpu.mem.r32(e) as u64 } else { cpu.mem.r64(e) };
                let mut name = Vec::new();
                if np != 0 {
                    for k in 0..64u64 { let c = cpu.mem.r8(np + k); if c == 0 { break; } name.push(c); }
                }
                list.push(Elem11 {
                    name: String::from_utf8_lossy(&name).into_owned(),
                    index: cpu.mem.r32(e + ptrsz),
                    format: cpu.mem.r32(e + ptrsz + 4),
                    slot: cpu.mem.r32(e + ptrsz + 8),
                    offset: cpu.mem.r32(e + ptrsz + 12),
                    per_instance: cpu.mem.r32(e + ptrsz + 16) == 1,
                    step: cpu.mem.r32(e + ptrsz + 20),
                });
            }
            // validate the vertex shader blob so a bad layout fails like Windows
            if blob != 0 && blen >= 8 {
                let bytes = cpu.mem.read(blob, blen);
                if Shader::parse(&bytes).is_none() { return E_INVALIDARG; }
            }
            let obj = make_com11(cpu, K_IL, this);
            cpu.gfx.layouts11.insert(obj, list);
            wptr(cpu, out, obj);
            S_OK
        }
        12 | 15 | 18 => { // CreateVertexShader / CreatePixelShader / CreateComputeShader
            let blob = ca(cpu, 0); let len = ca(cpu, 1) as usize; let out = ca(cpu, 3);
            let bytes = if blob != 0 && len > 0 { cpu.mem.read(blob, len) } else { Vec::new() };
            let prog = Shader::parse(&bytes);
            if prog.is_none() { return E_INVALIDARG; }
            let pixel = m == 15;
            let kind = if pixel { K_PS } else if m == 18 { K_CS } else { K_VS };
            let obj = make_com11(cpu, kind, this);
            cpu.gfx.shaders11.insert(obj, Shader11 { pixel, prog, words: (len / 4) as u32 });
            wptr(cpu, out, obj);
            S_OK
        }
        13 | 14 | 16 | 17 | 19 | 25 | 26 => {
            // geometry / hull / domain / class linkage / predicate / counter:
            // object created so releases balance, but never executed
            crate::win32::log_unimplemented(cpu, "d3d11", "unsupported shader stage object");
            let out = ca(cpu, 3);
            let obj = make_com11(cpu, K_VS, this);
            wptr(cpu, out, obj);
            S_OK
        }
        20 => { // CreateBlendState
            let d = ca(cpu, 0); let out = ca(cpu, 1);
            let mut b = Blend11 { enable: false, src: 2, dst: 1, op: 1, src_a: 2, dst_a: 1,
                op_a: 1, write_mask: 0xF, alpha_to_coverage: false };
            if d != 0 {
                b.alpha_to_coverage = cpu.mem.r32(d) != 0;
                b.enable = cpu.mem.r32(d + 8) != 0;
                b.src = cpu.mem.r32(d + 12); b.dst = cpu.mem.r32(d + 16); b.op = cpu.mem.r32(d + 20);
                b.src_a = cpu.mem.r32(d + 24); b.dst_a = cpu.mem.r32(d + 28); b.op_a = cpu.mem.r32(d + 32);
                b.write_mask = cpu.mem.r8(d + 36);
            }
            let obj = make_com11(cpu, K_BLEND, this);
            cpu.gfx.blends11.insert(obj, b);
            wptr(cpu, out, obj);
            S_OK
        }
        21 => { // CreateDepthStencilState
            let d = ca(cpu, 0); let out = ca(cpu, 1);
            let mut s = DepthState11 { depth_enable: true, depth_write: true, func: 4, stencil_enable: false };
            if d != 0 {
                s.depth_enable = cpu.mem.r32(d) != 0;
                s.depth_write = cpu.mem.r32(d + 4) != 0;
                s.func = cpu.mem.r32(d + 8);
                s.stencil_enable = cpu.mem.r32(d + 12) != 0;
            }
            let obj = make_com11(cpu, K_DS, this);
            cpu.gfx.dstates11.insert(obj, s);
            wptr(cpu, out, obj);
            S_OK
        }
        22 => { // CreateRasterizerState
            let d = ca(cpu, 0); let out = ca(cpu, 1);
            let mut r = Rast11 { fill: 3, cull: 3, ccw: false, depth_clip: true, scissor: false };
            if d != 0 {
                r.fill = cpu.mem.r32(d); r.cull = cpu.mem.r32(d + 4);
                r.ccw = cpu.mem.r32(d + 8) != 0;
                r.depth_clip = cpu.mem.r32(d + 24) != 0;
                r.scissor = cpu.mem.r32(d + 28) != 0;
            }
            let obj = make_com11(cpu, K_RAST, this);
            cpu.gfx.rasts11.insert(obj, r);
            wptr(cpu, out, obj);
            S_OK
        }
        23 => { // CreateSamplerState
            let d = ca(cpu, 0); let out = ca(cpu, 1);
            let mut s = Sampler11 { filter: 21, addr_u: 1, addr_v: 1, addr_w: 1,
                border: [0; 4], min_lod: 0.0, max_lod: 3.4e38, cmp: 0 };
            if d != 0 {
                s.filter = cpu.mem.r32(d);
                s.addr_u = cpu.mem.r32(d + 4); s.addr_v = cpu.mem.r32(d + 8); s.addr_w = cpu.mem.r32(d + 12);
                s.cmp = cpu.mem.r32(d + 24);
                for k in 0..4 { s.border[k] = cpu.mem.r32(d + 28 + (k as u64) * 4); }
                s.min_lod = fb(cpu.mem.r32(d + 44));
                s.max_lod = fb(cpu.mem.r32(d + 48));
            }
            let obj = make_com11(cpu, K_SAMP, this);
            cpu.gfx.samplers11.insert(obj, s);
            wptr(cpu, out, obj);
            S_OK
        }
        24 => { // CreateQuery
            let out = ca(cpu, 1);
            let obj = make_com11(cpu, K_QUERY, this);
            wptr(cpu, out, obj);
            S_OK
        }
        27 => { // CreateDeferredContext: the immediate context is returned
            let out = ca(cpu, 1);
            let ctx = cpu.gfx.devices11.get(&this).map(|d| d.ctx).unwrap_or(0);
            if ctx != 0 { if let Some(o) = cpu.gfx.com.get_mut(&ctx) { o.refs += 1; } }
            wptr(cpu, out, ctx);
            S_OK
        }
        29 => { wptr(cpu, ca(cpu, 1), 0xFFFF_FFFF); S_OK } // CheckFormatSupport
        30 => { // CheckMultisampleQualityLevels(fmt, samples, out)
            let n = ca(cpu, 1) as u32;
            wptr(cpu, ca(cpu, 2), if n <= 1 { 1 } else { 0 });
            S_OK
        }
        33 => { // CheckFeatureSupport(feature, data, size)
            let feat = ca(cpu, 0) as u32; let data = ca(cpu, 1); let size = ca(cpu, 2) as u64;
            if data != 0 { for i in 0..(size / 4).min(64) { cpu.mem.w32(data + i * 4, 0); } }
            if feat == 0 && data != 0 && size >= 4 { cpu.mem.w32(data, 1); } // D3D11_FEATURE_THREADING
            S_OK
        }
        37 => cpu.gfx.devices11.get(&this).map(|d| d.feature as u64).unwrap_or(FL_11_0 as u64),
        38 => cpu.gfx.devices11.get(&this).map(|d| d.flags as u64).unwrap_or(0),
        39 => S_OK, // GetDeviceRemovedReason
        40 => { // GetImmediateContext
            let ctx = cpu.gfx.devices11.get(&this).map(|d| d.ctx).unwrap_or(0);
            if ctx != 0 { if let Some(o) = cpu.gfx.com.get_mut(&ctx) { o.refs += 1; } }
            wptr(cpu, ca(cpu, 0), ctx);
            S_OK
        }
        41 => S_OK,
        42 => 0,
        _ => S_OK,
    }
}

pub fn create_buffer(cpu: &mut Cpu, dev: u64, size: u32, bind: u32, usage: u32,
                     stride: u32, cpu_flags: u32, init: u64) -> u64 {
    create_buffer_misc(cpu, dev, size, bind, usage, stride, cpu_flags, 0, init)
}

/// CreateBuffer with explicit D3D11_RESOURCE_MISC flags (raw/structured/append).
pub fn create_buffer_misc(cpu: &mut Cpu, dev: u64, size: u32, bind: u32, usage: u32,
                          stride: u32, cpu_flags: u32, misc: u32, init: u64) -> u64 {
    let size = size.max(4).min(64 * 1024 * 1024);
    let addr = galloc(cpu, size as u64);
    if init != 0 {
        let ptrsz: u64 = if cpu.mode == 32 { 4 } else { 8 };
        let src = if ptrsz == 4 { cpu.mem.r32(init) as u64 } else { cpu.mem.r64(init) };
        if src != 0 {
            let data = cpu.mem.read(src, size as usize);
            cpu.mem.write(addr, &data);
        }
    }
    let obj = make_com11(cpu, K_BUF, dev);
    cpu.gfx.buffers11.insert(obj, Buffer11 { addr, size, bind, usage, stride, cpu_flags, misc });
    obj
}

pub fn create_texture2d(cpu: &mut Cpu, dev: u64, w: u32, h: u32, fmt: u32, bind: u32,
                        usage: u32, _mips: u32, _array: u32, init: u64) -> u64 {
    let w = w.max(1).min(8192);
    let h = h.max(1).min(8192);
    let (bpp, masks) = fmt_surface(fmt);
    let pitch = (w * bpp / 8 + 3) & !3;
    let addr = galloc(cpu, (pitch as u64) * (h as u64));
    if init != 0 {
        let ptrsz: u64 = if cpu.mode == 32 { 4 } else { 8 };
        let src = if ptrsz == 4 { cpu.mem.r32(init) as u64 } else { cpu.mem.r64(init) };
        let spitch = cpu.mem.r32(init + ptrsz);
        let spitch = if spitch == 0 { pitch } else { spitch };
        if src != 0 {
            for y in 0..h {
                let row = cpu.mem.read(src + (y as u64) * (spitch as u64), (w * bpp / 8) as usize);
                cpu.mem.write(addr + (y as u64) * (pitch as u64), &row);
            }
        }
    }
    let obj = make_com11(cpu, K_TEX, dev);
    let surf = Surface { w, h, bpp, pitch, addr, masks, caps: bind, caps2: usage,
        palette: 0, palette_obj: 0, ck_src: 0, ck_dst: 0, has_ck_src: false, has_ck_dst: false,
        attached: Vec::new(), locked: false, is_primary: false };
    cpu.gfx.surfaces.insert(obj, surf);
    obj
}

// ---------------------------------------------------------------------------
// ID3D11DeviceContext
// ---------------------------------------------------------------------------

fn set_slots(cpu: &mut Cpu, this: u64, start: u32, count: u32, arr: u64, which: u32) {
    for i in 0..count.min(16) {
        let v = if arr == 0 { 0 } else if cpu.mode == 32 { cpu.mem.r32(arr + (i as u64) * 4) as u64 }
                else { cpu.mem.r64(arr + (i as u64) * 8) };
        let idx = (start + i) as usize;
        if idx >= 16 { break; }
        if let Some(c) = cpu.gfx.ctx11.get_mut(&this) {
            match which {
                0 => c.vs_cb[idx] = v,
                1 => c.ps_cb[idx] = v,
                2 => c.vs_srv[idx] = v,
                3 => c.ps_srv[idx] = v,
                4 => c.ps_samp[idx] = v,
                5 => c.cs_srv[idx] = v,
                6 => c.cs_cb[idx] = v,
                _ => {}
            }
        }
    }
}

fn context_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        7 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 0); S_OK }
        16 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 1); S_OK }
        25 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 2); S_OK }
        8 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 3); S_OK }
        10 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 4); S_OK }
        9 => { let s = ca(cpu, 0); if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.ps = s; } S_OK }
        11 => { let s = ca(cpu, 0); if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.vs = s; } S_OK }
        17 => { let l = ca(cpu, 0); if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.il = l; } S_OK }
        24 => { let t = ca(cpu, 0) as u32; if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.topology = t; } S_OK }
        18 => { // IASetVertexBuffers(start, count, buffers, strides, offsets)
            let start = ca(cpu, 0) as u32; let n = ca(cpu, 1) as u32;
            let bufs = ca(cpu, 2); let strides = ca(cpu, 3); let offs = ca(cpu, 4);
            let ps: u64 = if cpu.mode == 32 { 4 } else { 8 };
            for i in 0..n.min(8) {
                let idx = (start + i) as usize;
                if idx >= 8 { break; }
                let b = if bufs == 0 { 0 } else if ps == 4 { cpu.mem.r32(bufs + (i as u64) * 4) as u64 } else { cpu.mem.r64(bufs + (i as u64) * 8) };
                let st = if strides == 0 { 0 } else { cpu.mem.r32(strides + (i as u64) * 4) };
                let of = if offs == 0 { 0 } else { cpu.mem.r32(offs + (i as u64) * 4) };
                if let Some(c) = cpu.gfx.ctx11.get_mut(&this) {
                    c.vb[idx] = b; c.vb_stride[idx] = st; c.vb_off[idx] = of;
                }
            }
            S_OK
        }
        19 => { // IASetIndexBuffer(buf, fmt, offset)
            let b = ca(cpu, 0); let f = ca(cpu, 1) as u32; let o = ca(cpu, 2) as u32;
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.ib = b; c.ib_fmt = f; c.ib_off = o; }
            S_OK
        }
        33 => { // OMSetRenderTargets(count, rtvs, dsv)
            let n = ca(cpu, 0) as u32; let arr = ca(cpu, 1); let dsv = ca(cpu, 2);
            let ps: u64 = if cpu.mode == 32 { 4 } else { 8 };
            let mut v = [0u64; 8];
            for i in 0..n.min(8) {
                v[i as usize] = if arr == 0 { 0 } else if ps == 4 { cpu.mem.r32(arr + (i as u64) * 4) as u64 } else { cpu.mem.r64(arr + (i as u64) * 8) };
            }
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.rtv = v; c.nrtv = n.min(8); c.dsv = dsv; }
            S_OK
        }
        35 => { let s = ca(cpu, 0); let bf = ca(cpu, 1);
            let mut f = [0x3F80_0000u32; 4];
            if bf != 0 { for k in 0..4 { f[k] = cpu.mem.r32(bf + (k as u64) * 4); } }
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.blend = s; c.blend_factor = f; }
            S_OK }
        36 => { let s = ca(cpu, 0); let r = ca(cpu, 1) as u32;
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.ds = s; c.stencil_ref = r; } S_OK }
        43 => { let s = ca(cpu, 0); if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.rast = s; } S_OK }
        44 => { // RSSetViewports(count, viewports)
            let n = ca(cpu, 0) as u32; let arr = ca(cpu, 1);
            let mut v = Vec::new();
            for i in 0..n.min(16) {
                let p = arr + (i as u64) * 24;
                let mut e = [0u32; 6];
                for k in 0..6 { e[k] = cpu.mem.r32(p + (k as u64) * 4); }
                v.push(e);
            }
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.viewports = v; }
            S_OK
        }
        45 => { // RSSetScissorRects
            let n = ca(cpu, 0) as u32; let arr = ca(cpu, 1);
            let mut v = Vec::new();
            for i in 0..n.min(16) {
                let p = arr + (i as u64) * 16;
                v.push([cpu.mem.r32(p) as i32, cpu.mem.r32(p + 4) as i32,
                        cpu.mem.r32(p + 8) as i32, cpu.mem.r32(p + 12) as i32]);
            }
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.scissors = v; }
            S_OK
        }
        12 => { // DrawIndexed(count, startIndex, baseVertex)
            let n = ca(cpu, 0) as u32; let s = ca(cpu, 1) as u32; let b = ca(cpu, 2) as i32;
            draw(cpu, this, n, s, b, 0, 1, true);
            S_OK
        }
        13 => { // Draw(count, start)
            let n = ca(cpu, 0) as u32; let s = ca(cpu, 1) as u32;
            draw(cpu, this, n, s, 0, 0, 1, false);
            S_OK
        }
        20 => { // DrawIndexedInstanced(count, idxStart, baseVertex, instCount, instStart)
            let n = ca(cpu, 0) as u32; let s = ca(cpu, 1) as u32; let b = ca(cpu, 2) as i32;
            let ic = ca(cpu, 3) as u32; let is = ca(cpu, 4) as u32;
            draw(cpu, this, n, s, b, is, ic.max(1), true);
            S_OK
        }
        21 => { // DrawInstanced(count, startVertex, instCount, startInst)
            let n = ca(cpu, 0) as u32; let s = ca(cpu, 1) as u32;
            let ic = ca(cpu, 2) as u32; let is = ca(cpu, 3) as u32;
            draw(cpu, this, n, s, 0, is, ic.max(1), false);
            S_OK
        }
        14 => { // Map(resource, sub, type, flags, out)
            let res = ca(cpu, 0); let typ = ca(cpu, 2) as u32; let out = ca(cpu, 4);
            let ptrsz: u64 = if cpu.mode == 32 { 4 } else { 8 };
            if let Some(b) = cpu.gfx.buffers11.get(&res).cloned() {
                wptr(cpu, out, b.addr);
                cpu.mem.w32(out + ptrsz, b.size);
                cpu.mem.w32(out + ptrsz + 4, b.size);
                return S_OK;
            }
            if let Some(s) = cpu.gfx.surfaces.get(&res).cloned() {
                wptr(cpu, out, s.addr);
                cpu.mem.w32(out + ptrsz, s.pitch);
                cpu.mem.w32(out + ptrsz + 4, s.pitch * s.h);
                let _ = typ;
                return S_OK;
            }
            E_INVALIDARG
        }
        15 => S_OK, // Unmap: guest memory is the storage, nothing to flush
        50 => { // ClearRenderTargetView(view, color[4])
            let v = ca(cpu, 0); let col = ca(cpu, 1);
            clear_rtv(cpu, v, col);
            S_OK
        }
        53 => { // ClearDepthStencilView(view, flags, depth, stencil)
            let v = ca(cpu, 0); let flags = ca(cpu, 1) as u32; let d = fb(cpu.mem.r32(ca(cpu, 2)));
            clear_dsv(cpu, this, v, flags, d);
            S_OK
        }
        48 => { // UpdateSubresource(dst, sub, box, src, rowpitch, depthpitch)
            let dst = ca(cpu, 0); let bx = ca(cpu, 2); let src = ca(cpu, 3);
            let rp = cpu.mem.r32(ca(cpu, 4));
            update_subresource(cpu, dst, bx, src, rp);
            S_OK
        }
        47 => { // CopyResource
            let dst = ca(cpu, 0); let src = ca(cpu, 1);
            copy_resource(cpu, dst, src);
            S_OK
        }
        46 => { // CopySubresourceRegion: whole-resource copy of the overlapping box
            let dst = ca(cpu, 0); let src = ca(cpu, 5);
            copy_resource(cpu, dst, src);
            S_OK
        }
        54 | 57 | 111 | 110 => S_OK, // GenerateMips / Resolve / Flush / ClearState
        58 => S_OK, // ExecuteCommandList (deferred contexts alias the immediate one)
        41 => { // Dispatch(x, y, z)
            let (x, y, z) = (ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2) as u32);
            dispatch_compute(cpu, this, x, y, z);
            S_OK
        }
        42 => { // DispatchIndirect(buffer, alignedByteOffset)
            let buf = ca(cpu, 0); let off = ca(cpu, 1);
            let base = cpu.gfx.buffers11.get(&buf).map(|b| b.addr).unwrap_or(0);
            if base == 0 { return S_OK; }
            let a = base + off;
            let (x, y, z) = (cpu.mem.r32(a), cpu.mem.r32(a + 4), cpu.mem.r32(a + 8));
            dispatch_compute(cpu, this, x, y, z);
            S_OK
        }
        67 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 5); S_OK }
        71 => { set_slots(cpu, this, ca(cpu, 0) as u32, ca(cpu, 1) as u32, ca(cpu, 2), 6); S_OK }
        69 => { // CSSetShader(shader, classInstances, numInstances)
            let s = ca(cpu, 0);
            if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.cs = s; }
            S_OK
        }
        68 => { // CSSetUnorderedAccessViews(start, count, views, initialCounts)
            let start = ca(cpu, 0) as u32; let n = ca(cpu, 1) as u32;
            let arr = ca(cpu, 2); let counts = ca(cpu, 3);
            let ps: u64 = if cpu.mode == 32 { 4 } else { 8 };
            for i in 0..n.min(8) {
                let idx = (start + i) as usize;
                if idx >= 8 { break; }
                let v = if arr == 0 { 0 } else if ps == 4 { cpu.mem.r32(arr + (i as u64) * 4) as u64 }
                        else { cpu.mem.r64(arr + (i as u64) * 8) };
                if let Some(c) = cpu.gfx.ctx11.get_mut(&this) { c.cs_uav[idx] = v; }
                // an explicit initial count overrides the append/consume counter
                if counts != 0 && v != 0 {
                    let ic = cpu.mem.r32(counts + (i as u64) * 4);
                    if ic != 0xFFFF_FFFF {
                        let ctr = cpu.gfx.uavs11.get(&v).map(|u| u.counter).unwrap_or(0);
                        if ctr != 0 { cpu.mem.w32(ctr, ic); }
                    }
                }
            }
            S_OK
        }
        49 => { // CopyStructureCount(dstBuffer, dstAlignedByteOffset, srcView)
            let dst = ca(cpu, 0); let off = ca(cpu, 1) as u32; let view = ca(cpu, 2);
            let base = cpu.gfx.buffers11.get(&dst).map(|b| b.addr).unwrap_or(0);
            let ctr = cpu.gfx.uavs11.get(&view).map(|u| u.counter).unwrap_or(0);
            if base != 0 {
                let v = if ctr != 0 { cpu.mem.r32(ctr) } else { 0 };
                cpu.mem.w32(base + off as u64, v);
            }
            S_OK
        }
        51 | 52 => { // ClearUnorderedAccessViewUint / Float(view, values[4])
            let view = ca(cpu, 0); let vals = ca(cpu, 1);
            let mut v = [0u32; 4];
            if vals != 0 { for k in 0..4u64 { v[k as usize] = cpu.mem.r32(vals + k * 4); } }
            clear_uav(cpu, view, v, m == 52);
            S_OK
        }
        107 => { // CSGetShader(out, instances, count)
            let out = ca(cpu, 0);
            let s = cpu.gfx.ctx11.get(&this).map(|c| c.cs).unwrap_or(0);
            wptr(cpu, out, s);
            S_OK
        }
        109 => { // CSGetConstantBuffers(start, count, out)
            let start = ca(cpu, 0) as u32; let n = ca(cpu, 1) as u32; let out = ca(cpu, 2);
            let ps: u64 = if cpu.mode == 32 { 4 } else { 8 };
            for i in 0..n.min(16) {
                let idx = (start + i) as usize;
                if idx >= 16 || out == 0 { break; }
                let v = cpu.gfx.ctx11.get(&this).map(|c| c.cs_cb[idx]).unwrap_or(0);
                if ps == 4 { cpu.mem.w32(out + (i as u64) * 4, v as u32); }
                else { cpu.mem.w64(out + (i as u64) * 8, v); }
            }
            S_OK
        }
        74 => { let p = cpu.gfx.ctx11.get(&this).map(|c| c.ps).unwrap_or(0); wptr(cpu, ca(cpu, 0), p); S_OK }
        76 => { let p = cpu.gfx.ctx11.get(&this).map(|c| c.vs).unwrap_or(0); wptr(cpu, ca(cpu, 0), p); S_OK }
        78 => { let p = cpu.gfx.ctx11.get(&this).map(|c| c.il).unwrap_or(0); wptr(cpu, ca(cpu, 0), p); S_OK }
        83 => { let t = cpu.gfx.ctx11.get(&this).map(|c| c.topology).unwrap_or(0); wptr(cpu, ca(cpu, 0), t as u64); S_OK }
        80 => { // IAGetIndexBuffer(buf, fmt, offset)
            let c = match cpu.gfx.ctx11.get(&this) { Some(c) => c.clone(), None => return S_OK };
            wptr(cpu, ca(cpu, 0), c.ib);
            if ca(cpu, 1) != 0 { cpu.mem.w32(ca(cpu, 1), c.ib_fmt); }
            if ca(cpu, 2) != 0 { cpu.mem.w32(ca(cpu, 2), c.ib_off); }
            S_OK
        }
        94 => { let p = cpu.gfx.ctx11.get(&this).map(|c| c.rast).unwrap_or(0); wptr(cpu, ca(cpu, 0), p); S_OK }
        95 => { // RSGetViewports(count inout, viewports)
            let cp = ca(cpu, 0); let arr = ca(cpu, 1);
            let c = match cpu.gfx.ctx11.get(&this) { Some(c) => c.clone(), None => return S_OK };
            let have = c.viewports.len() as u32;
            let want = if cp != 0 { cpu.mem.r32(cp) } else { 0 };
            if cp != 0 { cpu.mem.w32(cp, have); }
            if arr != 0 {
                for i in 0..want.min(have) {
                    for k in 0..6 { cpu.mem.w32(arr + (i as u64) * 24 + (k as u64) * 4, c.viewports[i as usize][k]); }
                }
            }
            S_OK
        }
        112 => 1, // D3D11_DEVICE_CONTEXT_IMMEDIATE
        113 => 0,
        29 => { // GetData: queries report complete with zeroed payload
            let out = ca(cpu, 1); let sz = ca(cpu, 2) as u64;
            if out != 0 { for i in 0..(sz / 4).min(256) { cpu.mem.w32(out + i * 4, 0); } }
            S_OK
        }
        _ => S_OK,
    }
}

pub fn clear_rtv(cpu: &mut Cpu, view: u64, col: u64) {
    let v = match cpu.gfx.views11.get(&view) { Some(v) => v.clone(), None => return };
    let s = match cpu.gfx.surfaces.get(&v.res) { Some(s) => s.clone(), None => return };
    let c = if col != 0 { [cpu.mem.r32(col), cpu.mem.r32(col + 4), cpu.mem.r32(col + 8), cpu.mem.r32(col + 12)] }
            else { [0; 4] };
    let argb = (((clamp01(fb(c[3])) * 255.0) as u32) << 24) | (((clamp01(fb(c[0])) * 255.0) as u32) << 16)
             | (((clamp01(fb(c[1])) * 255.0) as u32) << 8) | (clamp01(fb(c[2])) * 255.0) as u32;
    for y in 0..s.h {
        for x in 0..s.w {
            write_px(&mut cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, argb);
        }
    }
}

fn clear_dsv(cpu: &mut Cpu, ctx: u64, view: u64, flags: u32, depth: f32) {
    if flags & 1 == 0 { return; }
    let v = match cpu.gfx.views11.get(&view) { Some(v) => v.clone(), None => return };
    let s = match cpu.gfx.surfaces.get(&v.res) { Some(s) => s.clone(), None => return };
    let n = (s.w as usize) * (s.h as usize);
    if let Some(c) = cpu.gfx.ctx11.get_mut(&ctx) {
        if c.zbuf.len() != n { c.zbuf = vec![depth; n]; } else { for z in c.zbuf.iter_mut() { *z = depth; } }
        c.zb_w = s.w; c.zb_h = s.h;
    }
}

fn update_subresource(cpu: &mut Cpu, dst: u64, bx: u64, src: u64, rowpitch: u32) {
    if src == 0 { return; }
    if let Some(b) = cpu.gfx.buffers11.get(&dst).cloned() {
        let off = if bx != 0 { cpu.mem.r32(bx) } else { 0 };
        let n = (b.size.saturating_sub(off)) as usize;
        let data = cpu.mem.read(src, n);
        cpu.mem.write(b.addr + off as u64, &data);
        return;
    }
    if let Some(s) = cpu.gfx.surfaces.get(&dst).cloned() {
        let x0 = if bx != 0 { cpu.mem.r32(bx) } else { 0 };
        let y0 = if bx != 0 { cpu.mem.r32(bx + 4) } else { 0 };
        let x1 = if bx != 0 { cpu.mem.r32(bx + 12) } else { s.w };
        let y1 = if bx != 0 { cpu.mem.r32(bx + 16) } else { s.h };
        let x1 = if x1 == 0 { s.w } else { x1.min(s.w) };
        let y1 = if y1 == 0 { s.h } else { y1.min(s.h) };
        let rp = if rowpitch == 0 { (x1 - x0) * s.bpp / 8 } else { rowpitch };
        for y in y0..y1 {
            let row = cpu.mem.read(src + ((y - y0) as u64) * (rp as u64), ((x1 - x0) * s.bpp / 8) as usize);
            cpu.mem.write(s.addr + (y as u64) * (s.pitch as u64) + (x0 as u64) * (s.bpp as u64 / 8), &row);
        }
    }
}

fn copy_resource(cpu: &mut Cpu, dst: u64, src: u64) {
    if let (Some(d), Some(s)) = (cpu.gfx.surfaces.get(&dst).cloned(), cpu.gfx.surfaces.get(&src).cloned()) {
        let w = d.w.min(s.w); let h = d.h.min(s.h);
        for y in 0..h {
            for x in 0..w {
                let px = read_px(&cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, s.palette);
                write_px(&mut cpu.mem, d.addr, d.pitch, x, y, d.bpp, d.masks, px);
            }
        }
        return;
    }
    if let (Some(d), Some(s)) = (cpu.gfx.buffers11.get(&dst).cloned(), cpu.gfx.buffers11.get(&src).cloned()) {
        let n = d.size.min(s.size) as usize;
        let data = cpu.mem.read(s.addr, n);
        cpu.mem.write(d.addr, &data);
    }
}

// ---------------------------------------------------------------------------
// resource / view / state getters
// ---------------------------------------------------------------------------

fn buffer_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    if m == 10 { // GetDesc
        let out = ca(cpu, 0);
        if let Some(b) = cpu.gfx.buffers11.get(&this) {
            if out != 0 {
                cpu.mem.w32(out, b.size); cpu.mem.w32(out + 4, b.usage);
                cpu.mem.w32(out + 8, b.bind); cpu.mem.w32(out + 12, b.cpu_flags);
                cpu.mem.w32(out + 16, 0); cpu.mem.w32(out + 20, b.stride);
            }
        }
    }
    if m == 7 { return 1; } // D3D11_RESOURCE_DIMENSION_BUFFER
    if m == 9 { return 0x280; } // D3D11_RESOURCEN_PRIORITY_NORMAL
    S_OK
}

fn texture_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    if m == 10 {
        let out = ca(cpu, 0);
        if let Some(s) = cpu.gfx.surfaces.get(&this) {
            if out != 0 {
                cpu.mem.w32(out, s.w); cpu.mem.w32(out + 4, s.h);
                cpu.mem.w32(out + 8, 1); cpu.mem.w32(out + 12, 1);
                cpu.mem.w32(out + 16, 87); cpu.mem.w32(out + 20, 1); cpu.mem.w32(out + 24, 0);
                cpu.mem.w32(out + 28, s.caps2); cpu.mem.w32(out + 32, s.caps);
                cpu.mem.w32(out + 36, 0); cpu.mem.w32(out + 40, 0);
            }
        }
    }
    if m == 7 { return 3; } // D3D11_RESOURCE_DIMENSION_TEXTURE2D
    if m == 9 { return 0x280; }
    S_OK
}

fn view_method(cpu: &mut Cpu, this: u64, m: u32, k: u32) -> u64 {
    let v = match cpu.gfx.views11.get(&this) { Some(v) => v.clone(), None => return S_OK };
    match m {
        7 => { // GetResource
            if v.res != 0 { if let Some(o) = cpu.gfx.com.get_mut(&v.res) { o.refs += 1; } }
            wptr(cpu, ca(cpu, 0), v.res);
            S_OK
        }
        8 => { // GetDesc
            let out = ca(cpu, 0);
            if out != 0 {
                let fmt = if v.fmt != 0 { v.fmt } else { if k == K_DSV { 40 } else { 87 } };
                cpu.mem.w32(out, fmt);
                cpu.mem.w32(out + 4, if k == K_DSV { 3 } else { 4 });
                cpu.mem.w32(out + 8, v.mip);
                if k != K_RTV { cpu.mem.w32(out + 12, 1); cpu.mem.w32(out + 16, 1); }
            }
            S_OK
        }
        _ => S_OK,
    }
}

fn state_method(cpu: &mut Cpu, this: u64, m: u32, k: u32) -> u64 {
    if m != 7 { return S_OK; }
    let out = ca(cpu, 0);
    if out == 0 { return S_OK; }
    match k {
        K_SAMP => { if let Some(s) = cpu.gfx.samplers11.get(&this) {
            cpu.mem.w32(out, s.filter); cpu.mem.w32(out + 4, s.addr_u);
            cpu.mem.w32(out + 8, s.addr_v); cpu.mem.w32(out + 12, s.addr_w);
            cpu.mem.w32(out + 24, s.cmp);
            for i in 0..4 { cpu.mem.w32(out + 28 + (i as u64) * 4, s.border[i]); }
            cpu.mem.w32(out + 44, tb(s.min_lod)); cpu.mem.w32(out + 48, tb(s.max_lod));
        } }
        K_RAST => { if let Some(r) = cpu.gfx.rasts11.get(&this) {
            cpu.mem.w32(out, r.fill); cpu.mem.w32(out + 4, r.cull);
            cpu.mem.w32(out + 8, if r.ccw { 1 } else { 0 });
            cpu.mem.w32(out + 24, if r.depth_clip { 1 } else { 0 });
            cpu.mem.w32(out + 28, if r.scissor { 1 } else { 0 });
        } }
        K_BLEND => { if let Some(b) = cpu.gfx.blends11.get(&this) {
            cpu.mem.w32(out, if b.alpha_to_coverage { 1 } else { 0 });
            cpu.mem.w32(out + 4, 0);
            cpu.mem.w32(out + 8, if b.enable { 1 } else { 0 });
            cpu.mem.w32(out + 12, b.src); cpu.mem.w32(out + 16, b.dst); cpu.mem.w32(out + 20, b.op);
            cpu.mem.w32(out + 24, b.src_a); cpu.mem.w32(out + 28, b.dst_a); cpu.mem.w32(out + 32, b.op_a);
            cpu.mem.w8(out + 36, b.write_mask);
        } }
        K_DS => { if let Some(d) = cpu.gfx.dstates11.get(&this) {
            cpu.mem.w32(out, if d.depth_enable { 1 } else { 0 });
            cpu.mem.w32(out + 4, if d.depth_write { 1 } else { 0 });
            cpu.mem.w32(out + 8, d.func);
            cpu.mem.w32(out + 12, if d.stencil_enable { 1 } else { 0 });
        } }
        _ => {}
    }
    S_OK
}

// ---------------------------------------------------------------------------
// the draw pipeline
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct VtxOut {
    pos: [f32; 4],
    /// semantic-indexed attributes handed to the pixel shader
    attrs: Vec<(String, u32, [f32; 4])>,
}

fn semantic_of(sh: &Shader, reg: u32, inputs: bool) -> (String, u32) {
    let sig = if inputs { &sh.inputs } else { &sh.outputs };
    for e in sig {
        if e.reg == reg { return (e.name.clone(), e.index); }
    }
    (String::new(), 0)
}

/// Assemble the vertex list for one draw call.
fn gather_indices(cpu: &Cpu, c: &Context11, count: u32, start: u32, base: i32, indexed: bool) -> Vec<u32> {
    let mut v = Vec::new();
    if !indexed {
        for i in 0..count { v.push(start + i); }
        return v;
    }
    let b = match cpu.gfx.buffers11.get(&c.ib) { Some(b) => b.clone(), None => return v };
    let wide = c.ib_fmt == 42 || c.ib_fmt == 43; // R32_UINT
    let isz: u64 = if wide { 4 } else { 2 };
    for i in 0..count {
        let a = b.addr + c.ib_off as u64 + ((start + i) as u64) * isz;
        let raw = if wide { cpu.mem.r32(a) } else { cpu.mem.r16(a) as u32 };
        v.push((raw as i32 + base).max(0) as u32);
    }
    v
}

fn run_vertex(cpu: &Cpu, c: &Context11, vs: &Shader, layout: &[Elem11],
              vi: u32, inst: u32, cb: &[u64], tex: &[Option<TexBind>]) -> VtxOut {
    let mut vm = Vm::new(cpu, vs, 32);
    vm.vertex_id = vi;
    vm.instance_id = inst;
    // fill input registers from the input layout, matched by semantic
    for e in layout {
        let slot = e.slot as usize;
        if slot >= 8 { continue; }
        let buf = match cpu.gfx.buffers11.get(&c.vb[slot]) { Some(b) => b.clone(), None => continue };
        let stride = if c.vb_stride[slot] != 0 { c.vb_stride[slot] } else { buf.stride };
        if stride == 0 { continue; }
        let ivi = if e.per_instance { inst / e.step.max(1) } else { vi };
        let a = buf.addr + c.vb_off[slot] as u64 + (ivi as u64) * (stride as u64) + e.offset as u64;
        let val = read_attrib(cpu, a, e.format);
        for si in &vs.inputs {
            if si.name.eq_ignore_ascii_case(&e.name) && si.index == e.index {
                let r = si.reg as usize;
                if r < vm.v.len() {
                    for k in 0..4 { if si.mask & (1 << k) != 0 { vm.v[r][k] = val[k]; } }
                }
            }
        }
    }
    // system-value inputs
    for si in &vs.inputs {
        let n = si.name.to_ascii_uppercase();
        let r = si.reg as usize;
        if r >= vm.v.len() { continue; }
        if n == "SV_VERTEXID" { vm.v[r][0] = vi; }
        else if n == "SV_INSTANCEID" { vm.v[r][0] = inst; }
    }
    let bd = Bindings { cb, tex, cmp_ref: 0.5, uav: &[], tgsm: 0 };
    vm.run(&bd);
    let mut pos = [0f32; 4];
    if let Some(pr) = vs.pos_out {
        let r = pr as usize;
        if r < vm.o.len() { for k in 0..4 { pos[k] = fb(vm.o[r][k]); } }
    }
    let mut attrs = Vec::new();
    for e in &vs.outputs {
        if e.name.eq_ignore_ascii_case("SV_Position") { continue; }
        let r = e.reg as usize;
        if r >= vm.o.len() { continue; }
        let mut a = [0f32; 4];
        for k in 0..4 { a[k] = fb(vm.o[r][k]); }
        attrs.push((e.name.clone(), e.index, a));
    }
    VtxOut { pos, attrs }
}

fn blend_factor(kind: u32, sc: [f32; 4], dc: [f32; 4], bf: [f32; 4]) -> [f32; 4] {
    match kind {
        1 => [0.0; 4],
        2 => [1.0; 4],
        3 => sc,
        4 => [1.0 - sc[0], 1.0 - sc[1], 1.0 - sc[2], 1.0 - sc[3]],
        5 => [sc[3]; 4],
        6 => [1.0 - sc[3]; 4],
        7 => [dc[3]; 4],
        8 => [1.0 - dc[3]; 4],
        9 => dc,
        10 => [1.0 - dc[0], 1.0 - dc[1], 1.0 - dc[2], 1.0 - dc[3]],
        11 => [sc[3].min(1.0 - dc[3]); 4],
        14 => bf,
        15 => [1.0 - bf[0], 1.0 - bf[1], 1.0 - bf[2], 1.0 - bf[3]],
        _ => [1.0; 4],
    }
}

fn depth_pass(func: u32, z: f32, old: f32) -> bool {
    match func {
        1 => false,
        2 => z < old,
        3 => z == old,
        4 => z <= old,
        5 => z > old,
        6 => z != old,
        7 => z >= old,
        8 => true,
        _ => z <= old,
    }
}

/// One draw call: VS per vertex, primitive assembly, rasterization, PS per pixel.
// ---------------------------------------------------------------------------
// compute: unordered-access views and Dispatch
// ---------------------------------------------------------------------------

/// CreateUnorderedAccessView. `desc` is a D3D11_UNORDERED_ACCESS_VIEW_DESC:
/// Format, ViewDimension, then the per-dimension union (Buffer: FirstElement,
/// NumElements, Flags; Texture2D: MipSlice).
pub fn create_uav(cpu: &mut Cpu, dev: u64, res: u64, desc: u64) -> u64 {
    let (fmt, dim, first, num, flags, mip) = if desc == 0 {
        (0u32, 1u32, 0u32, 0xFFFF_FFFFu32, 0u32, 0u32)
    } else {
        let f = cpu.mem.r32(desc);
        let d = cpu.mem.r32(desc + 4);
        if d == 1 || d == 0 {
            (f, 1, cpu.mem.r32(desc + 8), cpu.mem.r32(desc + 12), cpu.mem.r32(desc + 16), 0)
        } else {
            (f, d, 0, 1, 0, cpu.mem.r32(desc + 8))
        }
    };
    let is_buf = cpu.gfx.buffers11.contains_key(&res);
    let is_tex = cpu.gfx.surfaces.contains_key(&res);
    if !is_buf && !is_tex { return 0; }
    let mut counter = 0u64;
    if let Some(b) = cpu.gfx.buffers11.get(&res) {
        if b.misc & MISC_BUFFER_APPEND_CONSUME != 0 || flags & 2 != 0 {
            counter = galloc(cpu, 16);
            cpu.mem.w32(counter, 0);
        }
    }
    let obj = make_com11(cpu, K_UAV, dev);
    cpu.gfx.uavs11.insert(obj, Uav11 { res, fmt, dim, first, num, flags, mip, counter });
    obj
}

/// Resolve a bound UAV into the addresses the shader VM works with.
pub fn uav_bind(cpu: &Cpu, view: u64) -> UavBind {
    let u = match cpu.gfx.uavs11.get(&view) { Some(u) => u.clone(), None => return UavBind::empty() };
    if u.dim != 1 {
        // texture view: integer coordinates address the surface directly
        let s = match cpu.gfx.surfaces.get(&u.res) { Some(s) => s.clone(), None => return UavBind::empty() };
        let mut b = UavBind::buffer(s.addr, (s.pitch as u64) * (s.h as u64), 0, u.fmt, 0);
        b.texture = true; b.w = s.w; b.h = s.h; b.pitch = s.pitch; b.bpp = s.bpp as u32;
        b.count = s.w * s.h;
        return b;
    }
    let buf = match cpu.gfx.buffers11.get(&u.res) { Some(b) => b.clone(), None => return UavBind::empty() };
    let raw = buf.misc & MISC_BUFFER_ALLOW_RAW != 0 || u.flags & 1 != 0;
    let structured = !raw && buf.misc & MISC_BUFFER_STRUCTURED != 0 && buf.stride > 0;
    let stride = if structured { buf.stride } else { 0 };
    let unit: u64 = if raw { 4 } else if structured { buf.stride as u64 }
                    else { dxbc::typed_elem_size(u.fmt) as u64 };
    let unit = unit.max(1);
    let skip = (u.first as u64) * unit;
    if skip >= buf.size as u64 { return UavBind::empty(); }
    let mut size = (buf.size as u64) - skip;
    if u.num != 0xFFFF_FFFF && u.num > 0 {
        let want = (u.num as u64) * unit;
        if want < size { size = want; }
    }
    let mut flags = 0u32;
    if raw { flags |= UAV_FLAG_RAW; }
    if buf.misc & MISC_BUFFER_APPEND_CONSUME != 0 || u.flags & 2 != 0 {
        flags |= UAV_FLAG_APPEND | UAV_FLAG_COUNTER;
    }
    let mut b = UavBind::buffer(buf.addr + skip, size, stride, u.fmt, flags);
    b.counter = u.counter;
    b
}

/// ClearUnorderedAccessView{Uint,Float}: fill the view with a four-component
/// value. Float values are quantised for UNORM formats, taken as bits for
/// integer/raw/structured views.
pub fn clear_uav(cpu: &mut Cpu, view: u64, v: [u32; 4], float: bool) {
    let b = uav_bind(cpu, view);
    if b.addr == 0 || b.size == 0 { return; }
    if b.texture {
        let q = |x: u32| -> u32 {
            let t = if float { fb(x) * 255.0 } else { x as f32 };
            if t <= 0.0 { 0 } else if t >= 255.0 { 255 } else { t as u32 }
        };
        let px = (q(v[3]) << 24) | (q(v[0]) << 16) | (q(v[1]) << 8) | q(v[2]);
        let res = cpu.gfx.uavs11.get(&view).map(|u| u.res).unwrap_or(0);
        let masks = match cpu.gfx.surfaces.get(&res) { Some(s) => s.masks.clone(), None => MASK_ARGB };
        for y in 0..b.h {
            for x in 0..b.w {
                write_px(&mut cpu.mem, b.addr, b.pitch, x, y, b.bpp, masks, px);
            }
        }
        return;
    }
    let words = (b.size / 4) as u64;
    if b.stride == 0 && b.fmt == 0 {
        // raw / byte-address: repeat the four dwords
        for i in 0..words { cpu.mem.w32(b.addr + i * 4, v[(i % 4) as usize]); }
        return;
    }
    let unit: u64 = if b.stride > 0 { b.stride as u64 } else { dxbc::typed_elem_size(b.fmt) as u64 };
    let unit = unit.max(4);
    let n = b.size / unit;
    for i in 0..n {
        let a = b.addr + i * unit;
        let per = (unit / 4).min(4) as usize;
        for k in 0..per { cpu.mem.w32(a + (k as u64) * 4, v[k]); }
    }
}

/// Run a compute shader over `gx * gy * gz` thread groups.
///
/// Invocations execute sequentially to completion, one group at a time, and
/// each invocation's buffered stores are flushed before the next one starts.
/// That makes UAV atomics, append/consume counters and group-shared memory
/// behave correctly without a real barrier scheduler; `sync` is therefore a
/// no-op. Divergent-barrier semantics are not modelled.
pub fn dispatch_compute(cpu: &mut Cpu, ctx: u64, gx: u32, gy: u32, gz: u32) {
    let c = match cpu.gfx.ctx11.get(&ctx) { Some(c) => c.clone(), None => return };
    let shobj = match cpu.gfx.shaders11.get(&c.cs) { Some(s) => s.clone(), None => {
        crate::win32::log_unimplemented(cpu, "d3d11", "Dispatch without a compute shader");
        return;
    } };
    let sh = match &shobj.prog { Some(p) => p.clone(), None => return };
    let (gx, gy, gz) = (gx.max(1), gy.max(1), gz.max(1));
    let gs = [sh.group_size[0].max(1), sh.group_size[1].max(1), sh.group_size[2].max(1)];
    let per_group = (gs[0] as u64) * (gs[1] as u64) * (gs[2] as u64);
    let groups = (gx as u64) * (gy as u64) * (gz as u64);
    if per_group > 1024 || groups > 65536 || groups * per_group > 1_000_000 {
        crate::win32::log_unimplemented(cpu, "d3d11", "Dispatch larger than the software budget");
        return;
    }
    let cb: Vec<u64> = c.cs_cb.iter()
        .map(|&h| cpu.gfx.buffers11.get(&h).map(|b| b.addr).unwrap_or(0)).collect();
    let uavs: Vec<UavBind> = c.cs_uav.iter().map(|&h| uav_bind(cpu, h)).collect();
    let mut tex: Vec<Option<TexBind>> = Vec::new();
    for i in 0..16 {
        let srv = c.cs_srv[i];
        let mut bind = None;
        if srv != 0 {
            if let Some(v) = cpu.gfx.views11.get(&srv) {
                if let Some(s) = cpu.gfx.surfaces.get(&v.res) {
                    bind = Some(TexBind { surf: s.clone(), filter: 0, addr_u: 4, addr_v: 4, max_lod: 1e30 });
                }
            }
        }
        tex.push(bind);
    }
    let tgsm_bytes = sh.tgsm_bytes();
    let tgsm = if tgsm_bytes > 0 { galloc(cpu, tgsm_bytes) } else { 0 };
    let mut runs = 0u64;
    let mut dropped = 0u64;
    for z in 0..gz {
        for y in 0..gy {
            for x in 0..gx {
                if tgsm != 0 {
                    for k in 0..(tgsm_bytes / 4) { cpu.mem.w32(tgsm + k * 4, 0); }
                }
                for tz in 0..gs[2] {
                    for ty in 0..gs[1] {
                        for tx in 0..gs[0] {
                            let tid = [x * gs[0] + tx, y * gs[1] + ty, z * gs[2] + tz];
                            let gtid = [tx, ty, tz];
                            let gid = [x, y, z];
                            let gindex = (tz * gs[1] + ty) * gs[0] + tx;
                            let mut vm = Vm::new(cpu, &sh, 32);
                            vm.tgsm = tgsm;
                            vm.thread_id = tid;
                            vm.group_thread_id = gtid;
                            vm.group_id = gid;
                            vm.group_index = gindex;
                            // compute system values arrive through the input
                            // signature, exactly like vertex attributes
                            for si in &sh.inputs {
                                let n = si.name.to_ascii_uppercase();
                                let r = si.reg as usize;
                                if r >= vm.v.len() { continue; }
                                let val: [u32; 4] = if n == "SV_DISPATCHTHREADID" { [tid[0], tid[1], tid[2], 1] }
                                    else if n == "SV_GROUPTHREADID" { [gtid[0], gtid[1], gtid[2], 1] }
                                    else if n == "SV_GROUPID" { [gid[0], gid[1], gid[2], 1] }
                                    else if n == "SV_GROUPINDEX" { [gindex, 0, 0, 0] }
                                    else { continue };
                                for k in 0..4usize {
                                    if si.mask & (1 << k) != 0 { vm.v[r][k] = val[k]; }
                                }
                            }
                            let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &uavs, tgsm };
                            vm.run(&bd);
                            let writes = std::mem::replace(&mut vm.writes, Vec::new());
                            dropped += vm.dropped_writes;
                            drop(vm);
                            for &(a, v) in &writes { cpu.mem.w32(a, v); }
                            runs += 1;
                        }
                    }
                }
            }
        }
    }
    if dropped > 0 {
        crate::win32::log_unimplemented(cpu, "d3d11", "compute invocation exceeded the store budget");
    }
    if let Some(slot) = cpu.gfx.ctx11.get_mut(&ctx) {
        slot.dispatches += 1;
        slot.cs_runs += runs;
    }
}

pub fn draw(cpu: &mut Cpu, ctx: u64, count: u32, start: u32, base: i32,
            inst_start: u32, inst_count: u32, indexed: bool) {
    let mut c = match cpu.gfx.ctx11.get(&ctx) { Some(c) => c.clone(), None => return };
    if count == 0 || count > 4_000_000 { return; }
    let vsobj = match cpu.gfx.shaders11.get(&c.vs) { Some(s) => s.clone(), None => return };
    let vs = match &vsobj.prog { Some(p) => p.clone(), None => return };
    let psobj = cpu.gfx.shaders11.get(&c.ps).cloned();
    let ps = psobj.as_ref().and_then(|s| s.prog.clone());
    let layout = cpu.gfx.layouts11.get(&c.il).cloned().unwrap_or_default();
    let rtv = match cpu.gfx.views11.get(&c.rtv[0]) { Some(v) => v.clone(), None => return };
    let target = match cpu.gfx.surfaces.get(&rtv.res) { Some(s) => s.clone(), None => return };
    let rast = cpu.gfx.rasts11.get(&c.rast).cloned()
        .unwrap_or(Rast11 { fill: 3, cull: 3, ccw: false, depth_clip: true, scissor: false });
    let blend = cpu.gfx.blends11.get(&c.blend).cloned()
        .unwrap_or(Blend11 { enable: false, src: 2, dst: 1, op: 1, src_a: 2, dst_a: 1, op_a: 1,
                             write_mask: 0xF, alpha_to_coverage: false });
    let ds = cpu.gfx.dstates11.get(&c.ds).cloned()
        .unwrap_or(DepthState11 { depth_enable: true, depth_write: true, func: 4, stencil_enable: false });

    // viewport (defaults to the full target)
    let vp = c.viewports.first().copied()
        .unwrap_or([0, 0, tb(target.w as f32), tb(target.h as f32), 0, 0x3F80_0000]);
    let vx = fb(vp[0]); let vy = fb(vp[1]);
    let vw = fb(vp[2]).max(1.0); let vh = fb(vp[3]).max(1.0);
    let minz = fb(vp[4]); let maxz = fb(vp[5]);

    // depth buffer sized to the target
    let n = (target.w as usize) * (target.h as usize);
    if c.zbuf.len() != n { c.zbuf = vec![1.0; n]; c.zb_w = target.w; c.zb_h = target.h; }

    // texture bindings for both stages
    let mut tex: Vec<Option<TexBind>> = Vec::new();
    for i in 0..16 {
        let srv = c.ps_srv[i];
        let mut bind = None;
        if srv != 0 {
            if let Some(v) = cpu.gfx.views11.get(&srv) {
                if let Some(s) = cpu.gfx.surfaces.get(&v.res) {
                    let sm = cpu.gfx.samplers11.get(&c.ps_samp[i]).cloned()
                        .unwrap_or(Sampler11 { filter: 21, addr_u: 1, addr_v: 1, addr_w: 1,
                                               border: [0; 4], min_lod: 0.0, max_lod: 1e30, cmp: 0 });
                    // D3D11 filter: bit 2 = min linear, bit 4 = mag linear
                    let linear = if sm.filter & 0x14 != 0 { 2 } else { 0 };
                    bind = Some(TexBind { surf: s.clone(), filter: linear,
                        addr_u: sm.addr_u, addr_v: sm.addr_v, max_lod: sm.max_lod });
                }
            }
        }
        tex.push(bind);
    }
    // The slots hold ID3D11Buffer handles; the shader VM wants guest data
    // addresses, so resolve each handle through its buffer description.
    let vcb: Vec<u64> = c.vs_cb.iter()
        .map(|&h| cpu.gfx.buffers11.get(&h).map(|b| b.addr).unwrap_or(0)).collect();
    let pcb: Vec<u64> = c.ps_cb.iter()
        .map(|&h| cpu.gfx.buffers11.get(&h).map(|b| b.addr).unwrap_or(0)).collect();

    let idx = gather_indices(cpu, &c, count, start, base, indexed);
    if idx.is_empty() { return; }
    let topo = c.topology;
    let mut tris: Vec<[usize; 3]> = Vec::new();
    match topo {
        5 => { // triangle strip
            for i in 0..idx.len().saturating_sub(2) {
                if i % 2 == 0 { tris.push([i, i + 1, i + 2]); } else { tris.push([i + 1, i, i + 2]); }
            }
        }
        2 | 3 | 1 => { // lines / points: rendered as degenerate triangles
            for i in 0..idx.len().saturating_sub(1) { tris.push([i, i + 1, i + 1]); }
            if topo == 1 { for i in 0..idx.len() { tris.push([i, i, i]); } }
        }
        _ => { // triangle list (4) and everything else
            let mut i = 0;
            while i + 2 < idx.len() { tris.push([i, i + 1, i + 2]); i += 3; }
        }
    }
    if tris.is_empty() { return; }

    let mut cache: Vec<Option<VtxOut>> = vec![None; idx.len()];
    let mut vs_runs = 0u64;
    for inst in 0..inst_count.min(4096) {
        let instance = inst_start + inst;
        for t in &tris {
            for &k in t {
                if cache[k].is_none() {
                    cache[k] = Some(run_vertex(cpu, &c, &vs, &layout, idx[k], instance, &vcb, &tex));
                    vs_runs += 1;
                }
            }
            let a = cache[t[0]].as_ref().unwrap();
            let b = cache[t[1]].as_ref().unwrap();
            let d = cache[t[2]].as_ref().unwrap();
            raster_tri(cpu, &mut c, &target, &ps, &tex, &pcb, &rast, &blend, &ds,
                       [vx, vy, vw, vh, minz, maxz], a, b, d);
        }
        if inst_count > 1 { for e in cache.iter_mut() { *e = None; } }
    }
    c.draws += 1;
    c.vs_runs += vs_runs;
    if let Some(slot) = cpu.gfx.ctx11.get_mut(&ctx) { *slot = c; }
}

struct Screen { x: f32, y: f32, z: f32, w: f32 }

fn to_screen(p: &[f32; 4], vp: &[f32; 6]) -> Screen {
    let w = if p[3].abs() < 1e-12 { 1e-12 } else { p[3] };
    let nx = p[0] / w; let ny = p[1] / w; let nz = p[2] / w;
    Screen {
        x: vp[0] + (nx * 0.5 + 0.5) * vp[2],
        y: vp[1] + (0.5 - ny * 0.5) * vp[3],
        z: vp[4] + nz * (vp[5] - vp[4]),
        w,
    }
}

fn raster_tri(cpu: &mut Cpu, c: &mut Context11, target: &Surface, ps: &Option<Shader>,
              tex: &[Option<TexBind>], pcb: &[u64], rast: &Rast11, blend: &Blend11,
              ds: &DepthState11, vp: [f32; 6], a: &VtxOut, b: &VtxOut, d: &VtxOut) {
    // clip: drop triangles entirely behind the eye or outside the depth range
    if a.pos[3] <= 0.0 || b.pos[3] <= 0.0 || d.pos[3] <= 0.0 { return; }
    let s0 = to_screen(&a.pos, &vp);
    let s1 = to_screen(&b.pos, &vp);
    let s2 = to_screen(&d.pos, &vp);
    let area = (s1.x - s0.x) * (s2.y - s0.y) - (s2.x - s0.x) * (s1.y - s0.y);
    if area.abs() < 1e-9 { return; }
    // screen-space winding is clockwise for front faces after the y flip
    let front = if rast.ccw { area < 0.0 } else { area > 0.0 };
    if rast.cull == 2 && front { return; }
    if rast.cull == 3 && !front { return; }

    let minx = s0.x.min(s1.x).min(s2.x).floor().max(0.0) as i32;
    let maxx = s0.x.max(s1.x).max(s2.x).ceil().min(target.w as f32) as i32;
    let miny = s0.y.min(s1.y).min(s2.y).floor().max(0.0) as i32;
    let maxy = s0.y.max(s1.y).max(s2.y).ceil().min(target.h as f32) as i32;
    if minx >= maxx || miny >= maxy { return; }
    let (sx0, sx1, sy0, sy1) = if rast.scissor && !c.scissors.is_empty() {
        let r = c.scissors[0];
        (minx.max(r[0]), maxx.min(r[2]), miny.max(r[1]), maxy.min(r[3]))
    } else { (minx, maxx, miny, maxy) };

    let inv = 1.0 / area;
    let iw0 = 1.0 / s0.w; let iw1 = 1.0 / s1.w; let iw2 = 1.0 / s2.w;
    let bf = [fb(c.blend_factor[0]), fb(c.blend_factor[1]), fb(c.blend_factor[2]), fb(c.blend_factor[3])];

    // pixel shader input registers, resolved once per draw from the signatures
    let mut ps_map: Vec<(usize, usize, usize)> = Vec::new(); // (ps reg, attr index, component base)
    let mut ps_pos: Option<usize> = None;
    if let Some(p) = ps {
        for si in &p.inputs {
            if si.name.eq_ignore_ascii_case("SV_Position") { ps_pos = Some(si.reg as usize); continue; }
            for (ai, (nm, ix, _)) in a.attrs.iter().enumerate() {
                if nm.eq_ignore_ascii_case(&si.name) && *ix == si.index {
                    ps_map.push((si.reg as usize, ai, si.mask as usize));
                }
            }
        }
    }

    for py in sy0..sy1 {
        for px in sx0..sx1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let w0 = ((s1.x - fx) * (s2.y - fy) - (s2.x - fx) * (s1.y - fy)) * inv;
            let w1 = ((s2.x - fx) * (s0.y - fy) - (s0.x - fx) * (s2.y - fy)) * inv;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 { continue; }
            let zi = w0 * s0.z + w1 * s1.z + w2 * s2.z;
            if zi < 0.0 || zi > 1.0 { if rast.depth_clip { continue; } }
            let di = (py as usize) * (target.w as usize) + (px as usize);
            if di >= c.zbuf.len() { continue; }
            let old = c.zbuf[di];
            if ds.depth_enable && !depth_pass(ds.func, zi, old) { continue; }
            // perspective-correct interpolation weights
            let pw = w0 * iw0 + w1 * iw1 + w2 * iw2;
            let ipw = if pw.abs() < 1e-20 { 0.0 } else { 1.0 / pw };
            let l0 = w0 * iw0 * ipw; let l1 = w1 * iw1 * ipw; let l2 = w2 * iw2 * ipw;

            let mut color = [1.0f32, 1.0, 1.0, 1.0];
            if let Some(p) = ps {
                let mut vm = Vm::new(cpu, p, 32);
                if let Some(r) = ps_pos {
                    if r < vm.v.len() {
                        vm.v[r] = [tb(fx), tb(fy), tb(zi), tb(1.0 / (w0 * iw0 + w1 * iw1 + w2 * iw2).max(1e-20))];
                    }
                }
                for &(reg, ai, mask) in &ps_map {
                    if reg >= vm.v.len() { continue; }
                    for k in 0..4 {
                        if mask & (1 << k) == 0 { continue; }
                        let v = l0 * a.attrs[ai].2[k] + l1 * b.attrs[ai].2[k] + l2 * d.attrs[ai].2[k];
                        vm.v[reg][k] = tb(v);
                    }
                }
                let bd = Bindings { cb: pcb, tex, cmp_ref: 0.5, uav: &[], tgsm: 0 };
                vm.run(&bd);
                c.ps_runs += 1;
                if vm.discarded { continue; }
                // SV_Target0 → o0 (signature register when present)
                let mut oreg = 0usize;
                for e in &p.outputs {
                    if e.name.eq_ignore_ascii_case("SV_Target") && e.index == 0 { oreg = e.reg as usize; }
                }
                if oreg < vm.o.len() { for k in 0..4 { color[k] = fb(vm.o[oreg][k]); } }
                if let Some(z) = vm.depth { if ds.depth_write { c.zbuf[di] = z; } }
            } else {
                // no pixel shader bound: interpolate the first colour attribute
                if !a.attrs.is_empty() {
                    for k in 0..4 {
                        color[k] = l0 * a.attrs[0].2[k] + l1 * b.attrs[0].2[k] + l2 * d.attrs[0].2[k];
                    }
                }
            }
            if ds.depth_write { c.zbuf[di] = zi; }
            let dst = read_px(&cpu.mem, target.addr, target.pitch, px as u32, py as u32,
                              target.bpp, target.masks, target.palette);
            let dc = [((dst >> 16) & 0xFF) as f32 / 255.0, ((dst >> 8) & 0xFF) as f32 / 255.0,
                      (dst & 0xFF) as f32 / 255.0, ((dst >> 24) & 0xFF) as f32 / 255.0];
            let mut out = color;
            if blend.enable {
                let sf = blend_factor(blend.src, color, dc, bf);
                let df = blend_factor(blend.dst, color, dc, bf);
                let sa = blend_factor(blend.src_a, color, dc, bf);
                let da = blend_factor(blend.dst_a, color, dc, bf);
                for k in 0..3 {
                    out[k] = match blend.op {
                        2 => color[k] * sf[k] - dc[k] * df[k],
                        3 => dc[k] * df[k] - color[k] * sf[k],
                        4 => color[k].min(dc[k]),
                        5 => color[k].max(dc[k]),
                        _ => color[k] * sf[k] + dc[k] * df[k],
                    };
                }
                out[3] = match blend.op_a {
                    2 => color[3] * sa[3] - dc[3] * da[3],
                    3 => dc[3] * da[3] - color[3] * sa[3],
                    4 => color[3].min(dc[3]),
                    5 => color[3].max(dc[3]),
                    _ => color[3] * sa[3] + dc[3] * da[3],
                };
            }
            let mut argb = (((clamp01(out[3]) * 255.0) as u32) << 24)
                         | (((clamp01(out[0]) * 255.0) as u32) << 16)
                         | (((clamp01(out[1]) * 255.0) as u32) << 8)
                         | (clamp01(out[2]) * 255.0) as u32;
            if blend.write_mask != 0xF {
                let mut keep = 0u32;
                let shifts = [16u32, 8, 0, 24];
                for k in 0..4usize {
                    if blend.write_mask & (1 << k) == 0 { keep |= dst & (0xFFu32 << shifts[k]); }
                }
                let wm = (((blend.write_mask & 1) as u32) << 16) | (((blend.write_mask & 2) as u32) << 7)
                       | (((blend.write_mask & 4) as u32) >> 2) | (((blend.write_mask & 8) as u32) << 21);
                let wm = wm * 0xFF;
                argb = (argb & wm) | keep;
            }
            write_px(&mut cpu.mem, target.addr, target.pitch, px as u32, py as u32,
                     target.bpp, target.masks, argb);
            c.pixels += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// exported entry points
// ---------------------------------------------------------------------------

/// `d3d11.dll!D3D11CreateDevice`
pub fn d3d11_create_device(cpu: &mut Cpu) -> u64 {
    let driver = pa(cpu, 1) as u32;
    let flags = pa(cpu, 3) as u32;
    let levels = pa(cpu, 4);
    let nlev = pa(cpu, 5) as u32;
    let out_dev = pa(cpu, 7);
    let out_fl = pa(cpu, 8);
    let out_ctx = pa(cpu, 9);
    let _ = driver;
    let mut fl = FL_11_0;
    if levels != 0 && nlev > 0 {
        for i in 0..nlev.min(16) {
            let v = cpu.mem.r32(levels + (i as u64) * 4);
            if v == FL_11_0 || v == FL_10_1 || v == FL_10_0 { fl = v; break; }
        }
    }
    let dev = create_device11(cpu, flags, fl);
    let ctx = cpu.gfx.devices11.get(&dev).map(|d| d.ctx).unwrap_or(0);
    if out_dev != 0 { wptr(cpu, out_dev, dev); }
    if out_fl != 0 { cpu.mem.w32(out_fl, fl); }
    if out_ctx != 0 {
        if let Some(o) = cpu.gfx.com.get_mut(&ctx) { o.refs += 1; }
        wptr(cpu, out_ctx, ctx);
    }
    S_OK
}

pub fn create_device11(cpu: &mut Cpu, flags: u32, feature: u32) -> u64 {
    let dev = make_com11(cpu, K_DEV, 0);
    let ctx = make_com11(cpu, K_CTX, dev);
    cpu.gfx.ctx11.insert(ctx, Context11::new(dev));
    let dxgi_dev = crate::dxgi::make_dxgi_device(cpu, dev);
    cpu.gfx.devices11.insert(dev, Device11 { ctx, flags, feature, dxgi_device: dxgi_dev });
    dev
}

/// `d3d11.dll!D3D11CreateDeviceAndSwapChain`
pub fn d3d11_create_device_and_swapchain(cpu: &mut Cpu) -> u64 {
    let flags = pa(cpu, 3) as u32;
    let levels = pa(cpu, 4);
    let nlev = pa(cpu, 5) as u32;
    let desc = pa(cpu, 7);
    let out_swap = pa(cpu, 8);
    let out_dev = pa(cpu, 9);
    let out_fl = pa(cpu, 10);
    let out_ctx = pa(cpu, 11);
    let mut fl = FL_11_0;
    if levels != 0 && nlev > 0 {
        for i in 0..nlev.min(16) {
            let v = cpu.mem.r32(levels + (i as u64) * 4);
            if v == FL_11_0 || v == FL_10_1 || v == FL_10_0 { fl = v; break; }
        }
    }
    let dev = create_device11(cpu, flags, fl);
    let ctx = cpu.gfx.devices11.get(&dev).map(|d| d.ctx).unwrap_or(0);
    let dxgi_dev = cpu.gfx.devices11.get(&dev).map(|d| d.dxgi_device).unwrap_or(0);
    let factory = crate::dxgi::create_factory(cpu);
    let swap = crate::dxgi::create_swapchain_from_desc(cpu, factory, dxgi_dev, desc);
    // bind the back buffer as render target 0 with the full-size viewport
    let bb = crate::dxgi::swapchain_buffer(cpu, swap, 0);
    if bb != 0 {
        let rtv = make_com11(cpu, K_RTV, bb);
        cpu.gfx.views11.insert(rtv, View11 { res: bb, fmt: 87, mip: 0 });
        let s = cpu.gfx.surfaces.get(&bb).cloned();
        if let Some(s) = s {
            if let Some(cc) = cpu.gfx.ctx11.get_mut(&ctx) {
                cc.rtv[0] = rtv; cc.nrtv = 1;
                cc.viewports = vec![[0, 0, tb(s.w as f32), tb(s.h as f32), 0, 0x3F80_0000]];
            }
        }
        cpu.gfx.swap_rtvs.insert(swap, rtv);
    }
    if out_swap != 0 { wptr(cpu, out_swap, swap); }
    if out_dev != 0 { wptr(cpu, out_dev, dev); }
    if out_fl != 0 { cpu.mem.w32(out_fl, fl); }
    if out_ctx != 0 {
        if let Some(o) = cpu.gfx.com.get_mut(&ctx) { o.refs += 1; }
        wptr(cpu, out_ctx, ctx);
    }
    S_OK
}

/// Present a swapchain's current back buffer to the live display.
pub fn present_swapchain(cpu: &mut Cpu, swap: u64) {
    let bb = crate::dxgi::swapchain_buffer(cpu, swap, 0);
    if bb != 0 { present_surface(cpu, bb); }
    crate::dxgi::rotate_swapchain(cpu, swap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    fn cpu() -> Cpu { Cpu::new(GuestMemory::new()) }


    #[test]
    fn d3d11_arg_counts_exports_vs_com() {
        // plain exports: parameter count only
        assert_eq!(crate::win32::stdcall_nargs(crate::win32::TH_D3D11CREATEDEVICE), 10);
        assert_eq!(crate::win32::stdcall_nargs(crate::win32::TH_D3D11CREATEDEVICEANDSWAPCHAIN), 12);
        assert_eq!(crate::win32::stdcall_nargs(crate::win32::TH_D3DCOMPILE), 11);
        assert_eq!(crate::win32::stdcall_nargs(crate::win32::TH_D3DPREPROCESS), 7);
        assert_eq!(crate::win32::stdcall_nargs(crate::win32::TH_D3D11ON12CREATEDEVICE), 10);
        // COM methods: `this` plus the declared parameters
        let ctx = COM11_BASE + K_CTX * COM11_STRIDE;
        assert_eq!(com11_nargs(ctx + 13), 3);  // Draw(count, start)
        assert_eq!(com11_nargs(ctx + 18), 6);  // IASetVertexBuffers(5)
        assert_eq!(com11_nargs(ctx + 46), 9);  // CopySubresourceRegion(8)
        assert_eq!(com11_nargs(ctx + 48), 7);  // UpdateSubresource(6)
        let dev = COM11_BASE + K_DEV * COM11_STRIDE;
        assert_eq!(com11_nargs(dev + 3), 4);   // CreateBuffer(3)
        assert_eq!(com11_nargs(dev + 40), 2);  // GetImmediateContext(1)
        // stage 18: compute + UAV methods
        assert_eq!(com11_nargs(dev + 8), 4);   // CreateUnorderedAccessView(3)
        assert_eq!(com11_nargs(dev + 18), 5);  // CreateComputeShader(4)
        assert_eq!(com11_nargs(ctx + 41), 4);  // Dispatch(3)
        assert_eq!(com11_nargs(ctx + 42), 3);  // DispatchIndirect(2)
        assert_eq!(com11_nargs(ctx + 49), 4);  // CopyStructureCount(3)
        assert_eq!(com11_nargs(ctx + 51), 3);  // ClearUnorderedAccessViewUint(2)
        assert_eq!(com11_nargs(ctx + 68), 5);  // CSSetUnorderedAccessViews(4)
        assert_eq!(com11_nargs(ctx + 69), 4);  // CSSetShader(3)
        assert_eq!(com11_nargs(ctx + 71), 4);  // CSSetConstantBuffers(3)
    }

    #[test]
    fn d3d11_device_and_context_created() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let d = c.gfx.devices11.get(&dev).unwrap().clone();
        assert!(d.ctx != 0);
        assert_eq!(c.gfx.com.get(&dev).unwrap().kind, 70 + K_DEV);
        assert_eq!(c.gfx.com.get(&d.ctx).unwrap().kind, 70 + K_CTX);
        // vtable slots must point at distinct thunks
        let vt = c.mem.r64(dev);
        let a0 = c.mem.r64(vt);
        let a40 = c.mem.r64(vt + 40 * 8);
        assert!(a0 != a40);
        assert!(c.thunks.contains_key(&a40));
    }

    #[test]
    fn d3d11_buffer_initial_data_and_map() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let src = galloc(&mut c, 64);
        for i in 0..16u32 { c.mem.w32(src + (i as u64) * 4, 0x1100_0000 + i); }
        let init = galloc(&mut c, 16);
        c.mem.w64(init, src);
        let buf = create_buffer(&mut c, dev, 64, 4, 0, 0, 0, init);
        let b = c.gfx.buffers11.get(&buf).unwrap().clone();
        assert_eq!(b.size, 64);
        assert_eq!(c.mem.r32(b.addr), 0x1100_0000);
        assert_eq!(c.mem.r32(b.addr + 60), 0x1100_000F);
    }

    #[test]
    fn d3d11_clear_rtv_writes_pixels() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let tex = create_texture2d(&mut c, dev, 8, 6, 87, 32, 0, 1, 1, 0);
        let rtv = make_com11(&mut c, K_RTV, tex);
        c.gfx.views11.insert(rtv, View11 { res: tex, fmt: 87, mip: 0 });
        let col = galloc(&mut c, 16);
        c.mem.w32(col, tb(0.25)); c.mem.w32(col + 4, tb(0.5));
        c.mem.w32(col + 8, tb(1.0)); c.mem.w32(col + 12, tb(1.0));
        clear_rtv(&mut c, rtv, col);
        let s = c.gfx.surfaces.get(&tex).unwrap().clone();
        let px = read_px(&c.mem, s.addr, s.pitch, 3, 4, s.bpp, s.masks, 0);
        assert_eq!(px & 0xFF, 255);          // blue
        assert_eq!((px >> 8) & 0xFF, 127);   // green ~0.5
        assert_eq!((px >> 16) & 0xFF, 63);   // red ~0.25
    }

    #[test]
    fn d3d11_attrib_decode_floats_and_unorm() {
        let mut c = cpu();
        let a = galloc(&mut c, 32);
        c.mem.w32(a, tb(1.5)); c.mem.w32(a + 4, tb(-2.0)); c.mem.w32(a + 8, tb(0.25));
        let v = read_attrib(&c, a, 6); // R32G32B32_FLOAT
        assert_eq!(fb(v[0]), 1.5);
        assert_eq!(fb(v[1]), -2.0);
        assert_eq!(fb(v[3]), 1.0);
        c.mem.w8(a, 255); c.mem.w8(a + 1, 0); c.mem.w8(a + 2, 128); c.mem.w8(a + 3, 255);
        let u = read_attrib(&c, a, 28); // R8G8B8A8_UNORM
        assert_eq!(fb(u[0]), 1.0);
        assert_eq!(fb(u[1]), 0.0);
        assert!(fb(u[2]) > 0.5 && fb(u[2]) < 0.51);
        // half float 1.0 = 0x3C00
        c.mem.w16(a, 0x3C00); c.mem.w16(a + 2, 0xC000); // -2.0
        let h = read_attrib(&c, a, 34);
        assert_eq!(fb(h[0]), 1.0);
        assert_eq!(fb(h[1]), -2.0);
        assert_eq!(attrib_size(2), 16);
        assert_eq!(attrib_size(41), 4);
    }

    #[test]
    fn d3d11_blend_factors_and_depth_func() {
        let s = [1.0, 0.0, 0.0, 0.5];
        let d = [0.0, 1.0, 0.0, 1.0];
        let bf = [0.0; 4];
        assert_eq!(blend_factor(5, s, d, bf)[0], 0.5);   // SRC_ALPHA
        assert_eq!(blend_factor(6, s, d, bf)[0], 0.5);   // INV_SRC_ALPHA
        assert_eq!(blend_factor(2, s, d, bf)[0], 1.0);   // ONE
        assert_eq!(blend_factor(1, s, d, bf)[0], 0.0);   // ZERO
        assert!(depth_pass(4, 0.5, 0.5));                // LESS_EQUAL
        assert!(!depth_pass(2, 0.5, 0.5));               // LESS
        assert!(depth_pass(8, 2.0, 0.0));                // ALWAYS
        assert!(!depth_pass(1, 0.0, 1.0));               // NEVER
    }

    // ---- stage 18: compute dispatch ----

    fn tokw(op: u32, words: &[u32]) -> Vec<u32> {
        let mut v = vec![op | (((words.len() + 1) as u32) << 24)];
        v.extend_from_slice(words);
        v
    }
    /// u# with a write mask
    fn uav_m(n: u32, mask: u32) -> Vec<u32> {
        vec![3 | (mask << 4) | (dxbc::T_UAV << 12), n]
    }
    /// v0.x replicated to every lane
    fn vx() -> Vec<u32> { vec![3 | (1 << 2) | (dxbc::T_INPUT << 12), 0] }
    /// rN with a write mask
    fn tw(n: u32, mask: u32) -> Vec<u32> { vec![3 | (mask << 4) | (dxbc::T_TEMP << 12), n] }
    /// r0.y replicated to every lane
    fn ry() -> Vec<u32> {
        vec![3 | (1 << 2) | (1 << 4) | (1 << 6) | (1 << 8) | (1 << 10) | (dxbc::T_TEMP << 12), 0]
    }
    fn imm4(x: u32, y: u32, z: u32, w: u32) -> Vec<u32> {
        vec![3 | (1 << 2) | (1 << 6) | (2 << 8) | (3 << 10) | (dxbc::T_IMM32 << 12), x, y, z, w]
    }

    #[test]
    fn d3d11_compute_dispatch_structured() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let ctx = c.gfx.devices11.get(&dev).unwrap().ctx;
        let buf = create_buffer_misc(&mut c, dev, 64, BIND_UNORDERED_ACCESS, 0, 16, 0,
                                     MISC_BUFFER_STRUCTURED, 0);
        let uav = create_uav(&mut c, dev, buf, 0);
        assert!(uav != 0);
        assert_eq!(c.gfx.com.get(&uav).unwrap().kind, 70 + K_UAV);

        // data[gid].x = gid.x ; data[gid].y = gid.x + 100
        let mut t = Vec::new();
        let mut d = vec![3 | (1 << 2) | (1 << 6) | (2 << 8) | (3 << 10) | (dxbc::T_UAV << 12), 0];
        d.push(16); d.push(0);
        t.extend_from_slice(&tokw(dxbc::OP_DCL_UNORDERED_ACCESS_VIEW_STRUCTURED, &d));
        t.extend_from_slice(&tokw(dxbc::OP_DCL_THREAD_GROUP, &[4, 1, 1]));
        t.extend_from_slice(&tokw(dxbc::OP_DCL_TEMPS, &[1]));
        let mut w = tw(0, 1); w.extend_from_slice(&vx());
        t.extend_from_slice(&tokw(dxbc::OP_MOV, &w));
        let mut w = uav_m(0, 1); w.extend_from_slice(&vx());
        w.extend_from_slice(&imm4(0, 0, 0, 0)); w.extend_from_slice(&tw(0, 1));
        t.extend_from_slice(&tokw(dxbc::OP_STORE_STRUCTURED, &w));
        let mut w = tw(0, 2); w.extend_from_slice(&vx()); w.extend_from_slice(&imm4(100, 100, 100, 100));
        t.extend_from_slice(&tokw(dxbc::OP_IADD, &w));
        let mut w = uav_m(0, 1); w.extend_from_slice(&vx());
        w.extend_from_slice(&imm4(4, 0, 0, 0)); w.extend_from_slice(&ry());
        t.extend_from_slice(&tokw(dxbc::OP_STORE_STRUCTURED, &w));
        t.extend_from_slice(&tokw(dxbc::OP_RET, &[]));
        let blob = dxbc::wrap_dxbc_cs(&t, &dxbc::build_sig(&[("SV_DispatchThreadID", 0, 0, 0x7)]));
        let cs = make_com11(&mut c, K_CS, dev);
        c.gfx.shaders11.insert(cs, Shader11 { pixel: false, prog: Shader::parse(&blob),
                                              words: (blob.len() / 4) as u32 });
        if let Some(x) = c.gfx.ctx11.get_mut(&ctx) { x.cs = cs; x.cs_uav[0] = uav; }

        dispatch_compute(&mut c, ctx, 1, 1, 1);

        let addr = c.gfx.buffers11.get(&buf).unwrap().addr;
        for i in 0..4u64 {
            assert_eq!(c.mem.r32(addr + i * 16), i as u32);
            assert_eq!(c.mem.r32(addr + i * 16 + 4), i as u32 + 100);
        }
        let x = c.gfx.ctx11.get(&ctx).unwrap();
        assert_eq!(x.dispatches, 1);
        assert_eq!(x.cs_runs, 4);
    }

    #[test]
    fn d3d11_uav_clear_raw_and_counter() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let buf = create_buffer_misc(&mut c, dev, 64, BIND_UNORDERED_ACCESS, 0, 0, 0,
                                     MISC_BUFFER_ALLOW_RAW | MISC_BUFFER_APPEND_CONSUME, 0);
        let uav = create_uav(&mut c, dev, buf, 0);
        let u = c.gfx.uavs11.get(&uav).unwrap().clone();
        assert!(u.counter != 0, "append/consume buffer must get a hidden counter");
        let b = uav_bind(&c, uav);
        assert_eq!(b.flags & UAV_FLAG_RAW, UAV_FLAG_RAW);
        assert_eq!(b.flags & UAV_FLAG_APPEND, UAV_FLAG_APPEND);
        assert_eq!(b.counter, u.counter);
        assert_eq!(c.mem.r32(u.counter), 0);

        clear_uav(&mut c, uav, [7, 8, 9, 10], false);
        let addr = c.gfx.buffers11.get(&buf).unwrap().addr;
        assert_eq!(c.mem.r32(addr), 7);
        assert_eq!(c.mem.r32(addr + 4), 8);
        assert_eq!(c.mem.r32(addr + 12), 10);
        assert_eq!(c.mem.r32(addr + 16), 7); // pattern repeats
    }

    #[test]
    fn d3d11_uav_view_window() {
        let mut c = cpu();
        let dev = create_device11(&mut c, 0, FL_11_0);
        let buf = create_buffer_misc(&mut c, dev, 64, BIND_UNORDERED_ACCESS, 0, 0, 0, 0, 0);
        let addr = c.gfx.buffers11.get(&buf).unwrap().addr;
        let desc = galloc(&mut c, 20);
        c.mem.w32(desc, 43);      // DXGI_FORMAT_R32_UINT
        c.mem.w32(desc + 4, 1);   // D3D11_UAV_DIMENSION_BUFFER
        c.mem.w32(desc + 8, 2);   // FirstElement
        c.mem.w32(desc + 12, 4);  // NumElements
        c.mem.w32(desc + 16, 0);  // Flags
        let uav = create_uav(&mut c, dev, buf, desc);
        let b = uav_bind(&c, uav);
        assert_eq!(b.addr, addr + 8);
        assert_eq!(b.size, 16);
        assert_eq!(b.count, 4);
        assert_eq!(b.fmt, 43);
    }
}
