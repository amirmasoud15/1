//! Software audio subsystem (stages 6 + 11): DirectSound8, XAudio2 (2.7), winmm
//! waveOut/PlaySound and WASAPI (IMMDeviceEnumerator/IAudioClient/render+capture),
//! all mixed by a host-side software mixer into 16-bit stereo PCM at 44.1 kHz.
//! The mixer reads 8/16/24/32-bit integer and 32-bit float guest samples.
//!
//! Guest PCM lives in guest memory (a DirectSound buffer is a real guest
//! allocation that `Lock` exposes; XAudio2/waveOut reference guest buffers),
//! so the mixer reads exactly what the guest wrote. The mixed stream is pushed
//! to the live display (`/audio`, `/audio.wav`) for browser playback and can be
//! dumped to a WAV file via `SIMORGH_AUDIO_DUMP=path.wav` for offline proof.
//!
//! COM thunk ids use a separate range (`COMA_BASE`, stride 100); `ComObj.kind`
//! stores `20 + kindA` to stay clear of DirectDraw (1..5) and D3D9 (9..15).
//! Vtable order and per-method argument counts are extracted from Wine's
//! `dsound.h` / `xaudio2.idl` / `mmsystem.h`.
//!
//! Honest limits: XAudio2 effects/submix routing and DirectSound3D are accepted
//! but not processed (dry mix); ADPCM/WMA codecs are not decoded (PCM/float only).
//! WASAPI exclusive mode and event-driven pacing are modeled as shared-mode;
//! ReleaseBuffer drives the software engine by the released period.

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, wptr};
use crate::gdi::galloc;
use crate::memory::GuestMemory;
use std::collections::HashMap;
use std::time::Instant;

pub const COMA_BASE: u32 = 5000;
pub const COMA_STRIDE: u32 = 100;
/// WASAPI uses a dedicated thunk-id window (kinds 7..13 would overflow the
/// 700-wide COMA window into the input/COM ranges). Local kind = kind - 7.
pub const COMW_BASE: u32 = 6400;
pub const K_DS8: u32 = 0;
pub const K_DSB: u32 = 1;
pub const K_NOTIFY: u32 = 2;
pub const K_XA2: u32 = 3;
pub const K_XSRC: u32 = 4;
pub const K_XMASTER: u32 = 5;
pub const K_XSUBMIX: u32 = 6;
// WASAPI (stage 11)
pub const K_MMENUM: u32 = 7;    // IMMDeviceEnumerator
pub const K_MMDEV: u32 = 8;     // IMMDevice
pub const K_ACL: u32 = 9;       // IAudioClient
pub const K_RENDER: u32 = 10;   // IAudioRenderClient
pub const K_CAPTURE: u32 = 11;  // IAudioCaptureClient
pub const K_ACLOCK: u32 = 12;   // IAudioClock
pub const K_MMCOLL: u32 = 13;   // IMMDeviceCollection
const KindsA: u32 = 14;

/// Map an audio COM kind to a ComObj.kind that never collides with the other
/// subsystems (DirectDraw 1..5, D3D9 9..15, input 30..31, IMalloc 40).
fn coma_obj_kind(kind: u32) -> u32 { if kind <= 6 { 20 + kind } else { 50 + (kind - 7) } }

pub const DS_OK: u64 = 0;
pub const DSERR_INVALIDCALL: u64 = 0x8876_0032;
pub const DSERR_BADFORMAT: u64 = 0x8876_0064;
pub const DSERR_OUTOFMEMORY: u64 = 0x8007_000E;
pub const E_NOTIMPL: u64 = 0x8000_4001;
pub const XAUDIO2_E_INVALID_CALL: u64 = 0x8896_0001;
pub const AUDCLNT_E_NOT_INITIALIZED: u64 = 0x8889_0001;
pub const AUDCLNT_E_ALREADY_INITIALIZED: u64 = 0x8889_0002;
pub const AUDCLNT_E_DEVICE_INVALIDATED: u64 = 0x8889_0004;
pub const E_NOINTERFACE: u64 = 0x8000_4002;
// WASAPI interface GUID Data1 fields (unique across the set we route).
pub const IID_MMDEVENUM: u32 = 0xA956_64D2;
pub const IID_MMDEV: u32 = 0xD666_063F;
pub const IID_AUDIOCLIENT: u32 = 0x1CB9_AD4C;
pub const IID_RENDERCLIENT: u32 = 0xF294_ACFC;
pub const IID_CAPTURECLIENT: u32 = 0xC8AD_BD64;
pub const IID_AUDIOCLOCK: u32 = 0xCD63_314F;
pub const CLSID_MMDEVENUM: u32 = 0xBCDE_0395;

pub const MASTER_RATE: u32 = 44100;
const DSBPLAY_LOOPING: u32 = 1;
const DSBSTATUS_PLAYING: u32 = 1;
const DSBSTATUS_LOOPING: u32 = 4;
const DSBCAPS_PRIMARYBUFFER: u32 = 1;
const WAVE_FORMAT_PCM: u32 = 1;
const XAUDIO2_END_OF_STREAM: u32 = 0x0040;
const WHDR_DONE: u32 = 1;
const WHDR_PREPARED: u32 = 2;

fn ca(cpu: &Cpu, n: usize) -> u64 { crate::win32::arg(cpu, (n + 1) as u64) }

// ---- mixer state ----
#[derive(Clone, Copy)]
pub struct Seg { pub addr: u64, pub bytes: u32, pub looping: bool, pub loop_count: u32 }

#[derive(Clone)]
pub struct Voice {
    pub segs: Vec<Seg>,
    pub cur: usize,
    pub channels: u32,
    pub rate: u32,
    pub bits: u32,
    pub pos: f64,
    pub playing: bool,
    pub vol: f32,
    pub pan: f32,
    pub ratio: f64,
    pub played: u64,
    pub loops_done: u32,
    pub kind: u32, // 0 DS, 1 XA, 2 waveOut, 3 WASAPI
    pub float: bool, // 32-bit IEEE float samples (WASAPI shared mode)
}

impl Voice {
    fn new(addr: u64, bytes: u32, channels: u32, rate: u32, bits: u32, kind: u32) -> Voice {
        Voice {
            segs: vec![Seg { addr, bytes, looping: false, loop_count: 0 }],
            cur: 0, channels: channels.max(1), rate: rate.max(1), bits,
            pos: 0.0, playing: false, vol: 1.0, pan: 0.0, ratio: 1.0,
            played: 0, loops_done: 0, kind, float: false,
        }
    }
    fn block_align(&self) -> u64 { (self.channels * (self.bits / 8)) as u64 }
    fn frames(&self) -> u64 {
        let ba = self.block_align();
        if ba == 0 || self.segs.is_empty() { 0 } else { self.segs[self.cur].bytes as u64 / ba }
    }
}

/// Per-IAudioClient WASAPI stream state (stage 11).
#[derive(Clone)]
pub struct WasapiClient {
    pub channels: u32,
    pub rate: u32,
    pub bits: u32,
    pub float: bool,
    pub block_align: u32,
    pub buffer_frames: u32,
    pub scratch: u64,
    pub voice: u64,
    pub written: u64,
    pub started: bool,
    pub capture: bool,
    pub period_100ns: u64,
}

pub struct Audio {
    pub voices: HashMap<u64, Voice>,
    pub wasapi: HashMap<u64, WasapiClient>,
    pub rate: u32,
    pub clock: u64,
    pub last: Option<Instant>,
    pub dump: Vec<i16>,
    pub dump_enabled: bool,
    pub dump_path: String,
    pub engine_started: bool,
    pub master_vol: f32,
    pub next_handle: u64,
}

impl Audio {
    pub fn new() -> Audio {
        let path = std::env::var("SIMORGH_AUDIO_DUMP").unwrap_or_default();
        Audio {
            voices: HashMap::new(), wasapi: HashMap::new(), rate: MASTER_RATE, clock: 0, last: None,
            dump: Vec::new(), dump_enabled: !path.is_empty(), dump_path: path,
            engine_started: false, master_vol: 1.0, next_handle: 0x0A00_0001,
        }
    }
    pub fn active_count(&self) -> u32 {
        let mut n = 0u32;
        for v in self.voices.values() { if v.playing { n += 1; } }
        n
    }
    /// Write the accumulated mix to a WAV file if SIMORGH_AUDIO_DUMP was set.
    pub fn finish(&self) {
        if self.dump_enabled && !self.dump.is_empty() {
            let wav = encode_wav(&self.dump, self.rate);
            let _ = std::fs::write(&self.dump_path, wav);
        }
    }
}

fn sample_at(mem: &GuestMemory, off: u64, bits: u32, float: bool) -> f32 {
    match bits {
        16 => mem.load16(off) as i16 as f32,
        24 => {
            let b0 = mem.load8(off) as i32;
            let b1 = mem.load8(off + 1) as i32;
            let b2 = mem.load8(off + 2) as i32;
            let mut x = b0 | (b1 << 8) | (b2 << 16);
            if x & 0x80_0000 != 0 { x |= !0xFF_FFFF; } // sign-extend 24->32
            (x >> 8) as f32 // scale to 16-bit range
        }
        32 => {
            if float { f32::from_bits(mem.load32(off)) * 32767.0 }
            else { (mem.load32(off) as i32 >> 16) as f32 }
        }
        _ => (mem.load8(off) as f32 - 128.0) * 256.0,
    }
}

fn read_frame(mem: &GuestMemory, seg: &Seg, v: &Voice, frame: u64) -> (f32, f32) {
    let ba = v.block_align();
    let off = seg.addr + frame * ba;
    let l = sample_at(mem, off, v.bits, v.float);
    let r = if v.channels >= 2 { sample_at(mem, off + (v.bits / 8) as u64, v.bits, v.float) } else { l };
    (l, r)
}

/// Mix `n` master frames from all playing voices into `out` (stereo i16).
fn mix_into(a: &mut Audio, mem: &GuestMemory, n: u64, out: &mut Vec<i16>) {
    let master = a.rate as f64;
    let mv = a.master_vol;
    for _ in 0..n {
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        for v in a.voices.values_mut() {
            if !v.playing || v.segs.is_empty() { continue; }
            let seg = v.segs[v.cur];
            let nframes = v.frames();
            if nframes == 0 { v.playing = false; continue; }
            let step = v.ratio * (v.rate as f64 / master);
            let i0 = (v.pos as u64).min(nframes - 1);
            let frac = (v.pos - i0 as f64) as f32;
            let (l0, r0) = read_frame(mem, &seg, v, i0);
            let (l1, r1) = read_frame(mem, &seg, v, (i0 + 1).min(nframes - 1));
            let sl = l0 + (l1 - l0) * frac;
            let sr = r0 + (r1 - r0) * frac;
            let gl = v.vol * mv * (1.0 - v.pan.max(0.0));
            let gr = v.vol * mv * (1.0 + v.pan.min(0.0));
            l += sl * gl;
            r += sr * gr;
            v.pos += step;
            v.played += 1;
            if v.pos >= nframes as f64 {
                if seg.looping && (seg.loop_count == 255 || v.loops_done < seg.loop_count) {
                    v.pos -= nframes as f64;
                    v.loops_done += 1;
                } else {
                    v.cur += 1;
                    v.pos = 0.0;
                    v.loops_done = 0;
                    if v.cur >= v.segs.len() { v.playing = false; }
                }
            }
        }
        out.push(l.max(-32768.0).min(32767.0) as i16);
        out.push(r.max(-32768.0).min(32767.0) as i16);
    }
    a.clock += n;
}

/// Render exactly `n` frames and route them to the WAV dump + live display.
pub fn render(cpu: &mut Cpu, n: u64) {
    if n == 0 { return; }
    let mut out: Vec<i16> = Vec::new();
    mix_into(&mut cpu.audio, &cpu.mem, n, &mut out);
    if cpu.audio.dump_enabled {
        let cap = (cpu.audio.rate as usize) * 2 * 60;
        if cpu.audio.dump.len() < cap { cpu.audio.dump.extend_from_slice(&out); }
    }
    if let Some(d) = &cpu.display {
        let mut s = d.lock().unwrap();
        s.audio_rate = cpu.audio.rate;
        s.audio_clock = cpu.audio.clock;
        s.audio_voices = cpu.audio.active_count();
        s.pcm.extend_from_slice(&out);
        let keep = (cpu.audio.rate as usize) * 2 * 8;
        if s.pcm.len() > keep {
            let drop = s.pcm.len() - keep;
            s.pcm.drain(0..drop);
            s.audio_base += (drop / 2) as u64;
        }
    }
}

/// Advance the mixer by wall-clock elapsed time (called from audio APIs and
/// the present loop). Capped at one second per call to avoid huge catch-ups.
pub fn tick(cpu: &mut Cpu) {
    let now = Instant::now();
    let last = match cpu.audio.last { Some(t) => t, None => { cpu.audio.last = Some(now); return; } };
    let secs = now.duration_since(last).as_secs_f64();
    cpu.audio.last = Some(now);
    let mut n = (secs * cpu.audio.rate as f64) as u64;
    if n > cpu.audio.rate as u64 { n = cpu.audio.rate as u64; }
    render(cpu, n);
}

// ---- WAV encode / decode ----
pub fn encode_wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());          // PCM
    w.extend_from_slice(&2u16.to_le_bytes());          // stereo
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 4).to_le_bytes());    // byte rate
    w.extend_from_slice(&4u16.to_le_bytes());          // block align
    w.extend_from_slice(&16u16.to_le_bytes());         // bits
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for s in samples { w.extend_from_slice(&s.to_le_bytes()); }
    w
}

/// Parse a RIFF/WAVE image in guest memory → (channels, rate, bits, data addr, data bytes).
fn parse_wav(mem: &GuestMemory, base: u64) -> Option<(u32, u32, u32, u64, u32)> {
    if mem.load32(base) != 0x4646_4952 { return None; } // "RIFF"
    if mem.load32(base + 8) != 0x4556_4157 { return None; } // "WAVE"
    let mut p = base + 12;
    let mut fmt = (1u32, 22050u32, 16u32);
    let mut data = (0u64, 0u32);
    for _ in 0..32 {
        let id = mem.load32(p);
        let sz = mem.load32(p + 4);
        if id == 0x2074_6D66 { // "fmt "
            fmt = (mem.load16(p + 10) as u32, mem.load32(p + 12), mem.load16(p + 22) as u32);
        } else if id == 0x6174_6164 { // "data"
            data = (p + 8, sz);
            break;
        }
        p += 8 + sz as u64 + (sz as u64 & 1);
    }
    if data.1 == 0 { return None; }
    Some((fmt.0.max(1), fmt.1.max(1), fmt.2, data.0, data.1))
}

// ---- COM plumbing ----
fn method_count_a(kind: u32) -> u32 {
    match kind { K_DS8 => 12, K_DSB => 24, K_NOTIFY => 4, K_XA2 => 16,
        K_XSRC => 32, K_XMASTER => 22, K_XSUBMIX => 22,
        K_MMENUM => 8, K_MMDEV => 7, K_ACL => 15, K_RENDER => 5,
        K_CAPTURE => 6, K_ACLOCK => 6, K_MMCOLL => 5, _ => 3 }
}

pub fn register_coma_thunks(cpu: &mut Cpu) {
    if cpu.gfx.coma_ready { return; }
    for kind in 0..7u32 {
        for m in 0..method_count_a(kind) {
            let id = COMA_BASE + kind * COMA_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.coma_ready = true;
}

/// Register the WASAPI thunk window (local kinds 0..6 -> audio kinds 7..13).
pub fn register_comw_thunks(cpu: &mut Cpu) {
    if cpu.gfx.comw_ready { return; }
    for lk in 0..7u32 {
        let kind = 7 + lk;
        for m in 0..method_count_a(kind) {
            let id = COMW_BASE + lk * COMA_STRIDE + m;
            cpu.thunks.insert(crate::win32::THUNK_BASE + id as u64 * crate::win32::THUNK_STRIDE, id);
            cpu.thunks.insert(crate::win32::THUNK_BASE32 + id as u64 * crate::win32::THUNK_STRIDE, id);
        }
    }
    cpu.gfx.comw_ready = true;
}

/// Translate a WASAPI thunk id to the equivalent COMA id and reuse dispatch_coma
/// (QI/AddRef/Release + kind routing). The translated id is never an address.
pub fn dispatch_comw(cpu: &mut Cpu, id: u32) -> u64 {
    let lk = (id - COMW_BASE) / COMA_STRIDE;
    let m = (id - COMW_BASE) % COMA_STRIDE;
    dispatch_coma(cpu, COMA_BASE + (7 + lk) * COMA_STRIDE + m)
}

pub fn comw_nargs(id: u32) -> u64 {
    let lk = (id - COMW_BASE) / COMA_STRIDE;
    let m = (id - COMW_BASE) % COMA_STRIDE;
    coma_nargs(COMA_BASE + (7 + lk) * COMA_STRIDE + m)
}

pub fn make_coma(cpu: &mut Cpu, kind: u32, aux: u64) -> u64 {
    register_coma_thunks(cpu);
    register_comw_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count_a(kind) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    let id_base = if kind <= 6 { COMA_BASE + kind * COMA_STRIDE } else { COMW_BASE + (kind - 7) * COMA_STRIDE };
    for m in 0..n {
        let id = id_base + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: coma_obj_kind(kind), refs: 1, aux });
    obj
}

pub fn coma_nargs(id: u32) -> u64 {
    let kind = (id - COMA_BASE) / COMA_STRIDE;
    let m = ((id - COMA_BASE) % COMA_STRIDE) as usize;
    const DS8: [u64; 12] = [2,0,0,4,2,3,3,1,2,2,2,2];
    const DSB: [u64; 24] = [2,0,0,2,3,4,2,2,2,2,3,8,4,2,2,2,2,2,1,5,1,4,4,5];
    const NOTIFY: [u64; 4] = [2,0,0,3];
    const XA2: [u64; 16] = [2,0,0,1,2,2,1,1,7,7,6,0,0,1,1,2];
    const XSRC: [u64; 32] = [2,0,0,1,1,1,2,2,2,4,4,2,2,3,3,2,1,3,3,4,4,0,2,2,2,0,0,1,2,2,1,1];
    const XVOICE: [u64; 22] = [2,0,0,1,1,1,2,2,2,4,4,2,2,3,3,2,1,3,3,4,4,0];
    const MMENUM: [u64; 8] = [2,0,0,3,3,2,1,1];
    const MMDEV: [u64; 7] = [2,0,0,4,2,1,1];
    const ACL: [u64; 15] = [2,0,0,8,1,1,1,3,1,2,0,0,0,1,2];
    const RENDER: [u64; 5] = [2,0,0,2,2];
    const CAPTURE: [u64; 6] = [2,0,0,5,1,1];
    const ACLOCK: [u64; 6] = [2,0,0,1,2,1];
    const MMCOLL: [u64; 5] = [2,0,0,1,2];
    let n = match kind {
        K_DS8 => DS8.get(m).copied().unwrap_or(0),
        K_DSB => DSB.get(m).copied().unwrap_or(0),
        K_NOTIFY => NOTIFY.get(m).copied().unwrap_or(0),
        K_XA2 => XA2.get(m).copied().unwrap_or(0),
        K_XSRC => XSRC.get(m).copied().unwrap_or(0),
        K_XMASTER | K_XSUBMIX => XVOICE.get(m).copied().unwrap_or(0),
        K_MMENUM => MMENUM.get(m).copied().unwrap_or(0),
        K_MMDEV => MMDEV.get(m).copied().unwrap_or(0),
        K_ACL => ACL.get(m).copied().unwrap_or(0),
        K_RENDER => RENDER.get(m).copied().unwrap_or(0),
        K_CAPTURE => CAPTURE.get(m).copied().unwrap_or(0),
        K_ACLOCK => ACLOCK.get(m).copied().unwrap_or(0),
        K_MMCOLL => MMCOLL.get(m).copied().unwrap_or(0),
        _ => 0,
    };
    1 + n
}

pub fn dispatch_coma(cpu: &mut Cpu, id: u32) -> u64 {
    let kind = (id - COMA_BASE) / COMA_STRIDE;
    let m = (id - COMA_BASE) % COMA_STRIDE;
    let this = crate::win32::arg(cpu, 0);
    let obj = match cpu.gfx.com.get(&this) { Some(o) => o.clone(), None => return DSERR_INVALIDCALL };
    match m {
        0 => {
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs += 1; }
            wptr(cpu, ca(cpu, 1), this);
            return DS_OK;
        }
        1 => { let r = obj.refs + 1; if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; } return r as u64; }
        2 => {
            let r = obj.refs.saturating_sub(1);
            if let Some(o) = cpu.gfx.com.get_mut(&this) { o.refs = r; }
            if r == 0 { release_a(cpu, this, kind); }
            return r as u64;
        }
        _ => {}
    }
    match kind {
        K_DS8 => dsound_method(cpu, this, m),
        K_DSB => dsbuffer_method(cpu, this, m),
        K_NOTIFY => DS_OK,
        K_XA2 => xa2_method(cpu, this, m),
        K_XSRC => xsrc_method(cpu, this, m),
        K_XMASTER | K_XSUBMIX => xvoice_method(cpu, this, m),
        K_MMENUM => mmenum_method(cpu, this, m),
        K_MMDEV => mmdev_method(cpu, this, m),
        K_ACL => audioclient_method(cpu, this, m),
        K_RENDER => render_method(cpu, this, m),
        K_CAPTURE => capture_method(cpu, this, m),
        K_ACLOCK => aclock_method(cpu, this, m),
        K_MMCOLL => mmcoll_method(cpu, this, m),
        _ => DS_OK,
    }
}

fn release_a(cpu: &mut Cpu, this: u64, kind: u32) {
    if kind == K_DSB || kind == K_XSRC { cpu.audio.voices.remove(&this); }
    if kind == K_ACL {
        if let Some(st) = cpu.audio.wasapi.remove(&this) {
            if st.voice != 0 { cpu.audio.voices.remove(&st.voice); }
        }
    }
    cpu.gfx.com.remove(&this);
}

// ---- WAVEFORMATEX reader (guest ptr) ----
fn read_wfx(cpu: &Cpu, p: u64) -> (u32, u32, u32, u32) {
    // returns (tag, channels, rate, bits)
    if p == 0 { return (WAVE_FORMAT_PCM, 2, 22050, 16); }
    let tag = cpu.mem.load16(p) as u32;
    let ch = cpu.mem.load16(p + 2) as u32;
    let rate = cpu.mem.load32(p + 4);
    let bits = cpu.mem.load16(p + 14) as u32;
    (tag, ch.max(1), rate.max(1), if bits == 0 { 16 } else { bits })
}

// ---- DirectSound8 ----
pub fn create_dsound8(cpu: &mut Cpu) -> u64 { make_coma(cpu, K_DS8, 0) }

fn dsound_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        3 => { // CreateSoundBuffer(desc, out, unk)
            let desc = ca(cpu, 0);
            let out = ca(cpu, 1);
            let flags = cpu.mem.load32(desc + 4);
            let bytes = cpu.mem.load32(desc + 8);
            let wfx = if cpu.mode == 32 { cpu.mem.load32(desc + 16) as u64 } else { cpu.mem.load64(desc + 16) };
            let buf = make_coma(cpu, K_DSB, 0);
            if flags & DSBCAPS_PRIMARYBUFFER != 0 {
                // primary buffer: no guest data, controls master format
                cpu.audio.voices.insert(buf, Voice::new(0, 0, 2, MASTER_RATE, 16, 0));
            } else {
                let (tag, ch, rate, bits) = read_wfx(cpu, wfx);
                if tag != WAVE_FORMAT_PCM { return DSERR_BADFORMAT; }
                let addr = galloc(cpu, bytes.max(1) as u64);
                cpu.audio.voices.insert(buf, Voice::new(addr, bytes, ch, rate, bits, 0));
            }
            wptr(cpu, out, buf);
            DS_OK
        }
        4 => { // GetCaps
            let p = ca(cpu, 0);
            if p != 0 {
                cpu.mem.w32(p, 20);            // dwSize
                cpu.mem.w32(p + 4, 0x0F);      // flags
                cpu.mem.w32(p + 8, 0);         // free hw bytes
            }
            DS_OK
        }
        6 => DS_OK,                            // SetCooperativeLevel
        8 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 4); } DS_OK } // GetSpeakerConfig (stereo)
        9 => DS_OK,                            // SetSpeakerConfig
        10 => DS_OK,                           // Initialize
        11 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 0); } DS_OK } // VerifyCertification
        _ => DS_OK,
    }
}

fn dsbuffer_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    tick(cpu);
    match m {
        3 => { // GetCaps
            let p = ca(cpu, 0);
            if p != 0 {
                let bytes = cpu.audio.voices.get(&this).map(|v| v.segs[0].bytes).unwrap_or(0);
                cpu.mem.w32(p, 20);
                cpu.mem.w32(p + 4, 0xE0);
                cpu.mem.w32(p + 8, bytes);
            }
            DS_OK
        }
        4 => { // GetCurrentPosition(play, write)
            let pp = ca(cpu, 0); let pw = ca(cpu, 1);
            let (play, total) = match cpu.audio.voices.get(&this) {
                Some(v) => {
                    let ba = v.block_align();
                    let bytes = if v.segs.is_empty() { 0 } else { v.segs[0].bytes as u64 };
                    let cur = if bytes > 0 { (v.pos as u64 * ba) % bytes } else { 0 };
                    (cur as u32, bytes as u32)
                }
                None => (0, 0),
            };
            if pp != 0 { cpu.mem.w32(pp, play); }
            if pw != 0 { cpu.mem.w32(pw, (play + total / 2) % total.max(1)); }
            DS_OK
        }
        5 => { // GetFormat(wfx, size, written)
            let p = ca(cpu, 0); let written = ca(cpu, 2);
            if let Some(v) = cpu.audio.voices.get(&this) {
                if p != 0 {
                    cpu.mem.w32(p, WAVE_FORMAT_PCM | (v.channels << 16));
                    cpu.mem.w32(p + 4, v.rate);
                    cpu.mem.w32(p + 8, v.rate * v.channels * (v.bits / 8));
                    cpu.mem.w32(p + 12, ((v.bits as u32) << 16) | (v.channels * (v.bits / 8)) as u32);
                }
                if written != 0 { cpu.mem.w32(written, 18); }
            }
            DS_OK
        }
        6 => { let p = ca(cpu, 0); if p != 0 { let db = vol_to_db(cpu.audio.voices.get(&this).map(|v| v.vol).unwrap_or(1.0)); cpu.mem.w32(p, db as u32); } DS_OK }
        7 => { let p = ca(cpu, 0); if p != 0 { let pan = cpu.audio.voices.get(&this).map(|v| v.pan).unwrap_or(0.0); cpu.mem.w32(p, (pan * 10000.0) as i32 as u32); } DS_OK }
        8 => { let p = ca(cpu, 0); if p != 0 { let r = cpu.audio.voices.get(&this).map(|v| v.rate).unwrap_or(22050); cpu.mem.w32(p, r); } DS_OK }
        9 => { // GetStatus
            let p = ca(cpu, 0);
            let st = match cpu.audio.voices.get(&this) {
                Some(v) => {
                    let mut s = 0u32;
                    if v.playing { s |= DSBSTATUS_PLAYING; }
                    if !v.segs.is_empty() && v.segs[0].looping { s |= DSBSTATUS_LOOPING; }
                    s
                }
                None => 0,
            };
            if p != 0 { cpu.mem.w32(p, st); }
            DS_OK
        }
        11 => { // Lock(offset, bytes, ptr1, len1, ptr2, len2, flags)
            let offset = ca(cpu, 0) as u32;
            let bytes = ca(cpu, 1) as u32;
            let p1 = ca(cpu, 2); let l1 = ca(cpu, 3);
            let p2 = ca(cpu, 4); let l2 = ca(cpu, 5);
            let v = match cpu.audio.voices.get(&this) { Some(v) => v.clone(), None => return DSERR_INVALIDCALL };
            if v.segs.is_empty() || v.segs[0].bytes == 0 { return DSERR_INVALIDCALL; }
            let total = v.segs[0].bytes;
            let base = v.segs[0].addr;
            let off = offset % total.max(1);
            let first = bytes.min(total - off);
            wptr(cpu, p1, base + off as u64);
            if l1 != 0 { cpu.mem.w32(l1, first); }
            let rest = bytes - first;
            if rest > 0 {
                wptr(cpu, p2, base);
                if l2 != 0 { cpu.mem.w32(l2, rest); }
            } else {
                wptr(cpu, p2, 0);
                if l2 != 0 { cpu.mem.w32(l2, 0); }
            }
            DS_OK
        }
        12 => { // Play(reserved, priority, flags)
            let flags = ca(cpu, 2) as u32;
            if let Some(v) = cpu.audio.voices.get_mut(&this) {
                v.playing = true;
                if !v.segs.is_empty() {
                    v.segs[0].looping = flags & DSBPLAY_LOOPING != 0;
                    v.segs[0].loop_count = 255;
                }
                if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); }
            }
            DS_OK
        }
        13 => { let pos = ca(cpu, 0) as u32; if let Some(v) = cpu.audio.voices.get_mut(&this) { let ba = v.block_align(); if ba > 0 { v.pos = (pos as u64 / ba) as f64; } } DS_OK }
        15 => { // SetVolume (hundredths of dB)
            let db = ca(cpu, 0) as i32;
            if let Some(v) = cpu.audio.voices.get_mut(&this) { v.vol = db_to_vol(db); }
            DS_OK
        }
        16 => { // SetPan
            let pan = ca(cpu, 0) as i32;
            if let Some(v) = cpu.audio.voices.get_mut(&this) { v.pan = (pan as f32 / 10000.0).max(-1.0).min(1.0); }
            DS_OK
        }
        17 => { // SetFrequency
            let f = ca(cpu, 0) as u32;
            if let Some(v) = cpu.audio.voices.get_mut(&this) { if f > 0 { v.ratio = f as f64 / v.rate as f64; } }
            DS_OK
        }
        18 => { if let Some(v) = cpu.audio.voices.get_mut(&this) { v.playing = false; v.pos = 0.0; v.cur = 0; } DS_OK } // Stop
        19 => DS_OK, // Unlock
        20 => { if let Some(v) = cpu.audio.voices.get_mut(&this) { v.playing = false; } DS_OK } // Restore
        _ => DS_OK,
    }
}

fn db_to_vol(db: i32) -> f32 {
    if db <= -10000 { 0.0 } else if db >= 0 { 1.0 } else { pow10(db as f32 / 2000.0) }
}
fn vol_to_db(v: f32) -> i32 {
    if v <= 0.0001 { -10000 } else { (2000.0 * log10(v)) as i32 }
}
fn pow10(x: f32) -> f32 { powf(10.0, x) }
fn powf(b: f32, e: f32) -> f32 { (e * ln(b)).exp() }
fn ln(x: f32) -> f32 {
    // natural log via f32::ln (std)
    x.ln()
}
fn log10(x: f32) -> f32 { x.ln() / 2.302585093 }

// ---- XAudio2 (2.7) ----
pub fn xaudio2_create(cpu: &mut Cpu) -> u64 {
    let out = crate::win32::arg(cpu, 0);
    let xa = make_coma(cpu, K_XA2, 0);
    wptr(cpu, out, xa);
    0
}

fn xa2_method(cpu: &mut Cpu, _this: u64, m: u32) -> u64 {
    match m {
        3 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 1); } 0 } // GetDeviceCount
        5 => { cpu.audio.engine_started = true; 0 } // Initialize
        8 => { // CreateSourceVoice(out, fmt, flags, maxratio, cb, sends, fx)
            let out = ca(cpu, 0);
            let fmt = ca(cpu, 1);
            let (tag, ch, rate, bits) = read_wfx(cpu, fmt);
            if tag != WAVE_FORMAT_PCM { return XAUDIO2_E_INVALID_CALL; }
            let v = make_coma(cpu, K_XSRC, 0);
            let mut voice = Voice::new(0, 0, ch, rate, bits, 1);
            voice.segs.clear();
            cpu.audio.voices.insert(v, voice);
            wptr(cpu, out, v);
            0
        }
        9 => { // CreateSubmixVoice
            let out = ca(cpu, 0);
            let v = make_coma(cpu, K_XSUBMIX, 0);
            wptr(cpu, out, v);
            0
        }
        10 => { // CreateMasteringVoice
            let out = ca(cpu, 0);
            let v = make_coma(cpu, K_XMASTER, 0);
            wptr(cpu, out, v);
            cpu.audio.engine_started = true;
            0
        }
        11 => { cpu.audio.engine_started = true; if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); } 0 } // StartEngine
        12 => { cpu.audio.engine_started = false; 0 } // StopEngine
        13 => 0, // CommitChanges
        14 => { // GetPerformanceData
            let p = ca(cpu, 0);
            if p != 0 {
                cpu.mem.w64(p, 0);
                cpu.mem.w64(p + 8, cpu.audio.clock);
                cpu.mem.w32(p + 40, cpu.audio.active_count());
            }
            0
        }
        _ => 0,
    }
}

fn xsrc_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    tick(cpu);
    match m {
        3 => { // GetVoiceDetails
            let p = ca(cpu, 0);
            if let Some(v) = cpu.audio.voices.get(&this) {
                if p != 0 { cpu.mem.w32(p, 0); cpu.mem.w32(p + 4, v.channels); cpu.mem.w32(p + 8, v.rate); }
            }
            0
        }
        15 => { // SetVolume(vol, opset)
            let vol = f32::from_bits(ca(cpu, 0) as u32);
            if let Some(v) = cpu.audio.voices.get_mut(&this) { v.vol = vol.max(0.0).min(8.0); }
            0
        }
        16 => { let p = ca(cpu, 0); if p != 0 { let vol = cpu.audio.voices.get(&this).map(|v| v.vol).unwrap_or(1.0); cpu.mem.w32(p, vol.to_bits()); } 0 }
        21 => { cpu.audio.voices.remove(&this); 0 } // DestroyVoice
        22 => { // Start(flags, opset)
            if let Some(v) = cpu.audio.voices.get_mut(&this) { v.playing = true; }
            if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); }
            0
        }
        23 => { // Stop(flags, opset)
            let flags = ca(cpu, 0) as u32;
            if let Some(v) = cpu.audio.voices.get_mut(&this) {
                v.playing = false;
                if flags & 1 != 0 { v.segs.clear(); v.cur = 0; v.pos = 0.0; } // XAUDIO2_STOP_ENGINE_WAVE? flush
            }
            0
        }
        24 => { // SubmitSourceBuffer(buffer, wma)
            let b = ca(cpu, 0);
            let flags = cpu.mem.load32(b);
            let bytes = cpu.mem.load32(b + 4);
            let data = if cpu.mode == 32 { cpu.mem.load32(b + 8) as u64 } else { cpu.mem.load64(b + 8) };
            let loop_count = cpu.mem.load32(if cpu.mode == 32 { b + 28 } else { b + 32 });
            if let Some(v) = cpu.audio.voices.get_mut(&this) {
                let looping = loop_count > 0;
                v.segs.push(Seg { addr: data, bytes, looping, loop_count });
                if flags & XAUDIO2_END_OF_STREAM != 0 { /* last */ }
            }
            0
        }
        25 => { if let Some(v) = cpu.audio.voices.get_mut(&this) { v.segs.clear(); v.cur = 0; v.pos = 0.0; v.playing = false; } 0 } // Flush
        27 => { if let Some(v) = cpu.audio.voices.get_mut(&this) { if !v.segs.is_empty() { v.segs[v.cur].looping = false; } } 0 } // ExitLoop
        28 => { // GetState
            let p = ca(cpu, 0);
            if let Some(v) = cpu.audio.voices.get(&this) {
                if p != 0 {
                    let queued = if v.playing { (v.segs.len() - v.cur) as u32 } else { 0 };
                    if cpu.mode == 32 {
                        cpu.mem.w32(p, 0);
                        cpu.mem.w32(p + 4, queued);
                        cpu.mem.w64(p + 8, v.played);
                    } else {
                        cpu.mem.w64(p, 0);
                        cpu.mem.w32(p + 8, queued);
                        cpu.mem.w64(p + 16, v.played);
                    }
                }
            }
            0
        }
        29 => { // SetFrequencyRatio(ratio, opset)
            let ratio = f32::from_bits(ca(cpu, 0) as u32);
            if let Some(v) = cpu.audio.voices.get_mut(&this) { v.ratio = (ratio as f64).max(0.01).min(16.0); }
            0
        }
        30 => { let p = ca(cpu, 0); if p != 0 { let r = cpu.audio.voices.get(&this).map(|v| v.ratio as f32).unwrap_or(1.0); cpu.mem.w32(p, r.to_bits()); } 0 }
        _ => 0,
    }
}

fn xvoice_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        15 => { let vol = f32::from_bits(ca(cpu, 0) as u32); cpu.audio.master_vol = vol.max(0.0).min(8.0); 0 }
        16 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, cpu.audio.master_vol.to_bits()); } 0 }
        21 => { let _ = this; 0 } // DestroyVoice
        _ => 0,
    }
}

// ---- WASAPI (stage 11) ----
fn rptr(cpu: &Cpu, addr: u64) -> u64 {
    if addr == 0 { return 0; }
    if cpu.mode == 32 { cpu.mem.load32(addr) as u64 } else { cpu.mem.load64(addr) }
}

/// Read a WAVEFORMATEX / WAVEFORMATEXTENSIBLE: (tag, ch, rate, bits, align, float).
fn read_wfx_full(cpu: &Cpu, p: u64) -> (u32, u32, u32, u32, u32, bool) {
    if p == 0 { return (WAVE_FORMAT_PCM, 2, MASTER_RATE, 16, 4, false); }
    let tag = cpu.mem.load16(p) as u32;
    let ch = (cpu.mem.load16(p + 2) as u32).max(1);
    let rate = (cpu.mem.load32(p + 4)).max(1);
    let mut bits = cpu.mem.load16(p + 14) as u32;
    if bits == 0 { bits = 16; }
    let mut align = cpu.mem.load16(p + 12) as u32;
    if align == 0 { align = ch * (bits / 8); }
    let real = if tag == 0xFFFE { cpu.mem.load16(p + 24) as u32 } else { tag };
    (real, ch, rate, bits, align, real == 3)
}

/// CoCreateInstance(CLSID_MMDeviceEnumerator) entry point.
pub fn wasapi_enumerator(cpu: &mut Cpu) -> u64 { make_coma(cpu, K_MMENUM, 0) }

fn mmenum_method(cpu: &mut Cpu, _this: u64, m: u32) -> u64 {
    match m {
        3 => { // EnumAudioEndpoints(dataFlow, stateMask, ppDevices)
            let coll = make_coma(cpu, K_MMCOLL, 0);
            wptr(cpu, ca(cpu, 2), coll);
            DS_OK
        }
        4 => { // GetDefaultAudioEndpoint(dataFlow, role, ppDevice)
            let flow = ca(cpu, 0);
            let dev = make_coma(cpu, K_MMDEV, flow);
            wptr(cpu, ca(cpu, 2), dev);
            DS_OK
        }
        5 => { // GetDevice(id, ppDevice)
            let dev = make_coma(cpu, K_MMDEV, 0);
            wptr(cpu, ca(cpu, 1), dev);
            DS_OK
        }
        6 | 7 => DS_OK, // Register/UnregisterEndpointNotificationCallback
        _ => DS_OK,
    }
}

fn mmdev_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let flow = cpu.gfx.com.get(&this).map(|o| o.aux).unwrap_or(0);
    match m {
        3 => { // Activate(riid, clsctx, params, ppv)
            let riid = ca(cpu, 0);
            let out = ca(cpu, 3);
            let data1 = if riid != 0 { cpu.mem.load32(riid) } else { 0 };
            if data1 == IID_AUDIOCLIENT {
                let client = make_coma(cpu, K_ACL, 0);
                let st = WasapiClient {
                    channels: 2, rate: MASTER_RATE, bits: 16, float: false, block_align: 4,
                    buffer_frames: 0, scratch: 0, voice: 0, written: 0, started: false,
                    capture: flow == 1, period_100ns: 100_000,
                };
                cpu.audio.wasapi.insert(client, st);
                wptr(cpu, out, client);
                DS_OK
            } else {
                if out != 0 { wptr(cpu, out, 0); }
                E_NOINTERFACE
            }
        }
        4 => E_NOTIMPL, // OpenPropertyStore
        5 => { // GetId(ppstrId) -> CoTaskMemAlloc'd wide string
            let id = "{0.0.0.00000000}.{simorgh-wasapi}\0";
            let mut bytes = Vec::new();
            for u in id.encode_utf16() { bytes.extend_from_slice(&u.to_le_bytes()); }
            let p = galloc(cpu, bytes.len() as u64);
            cpu.mem.write(p, &bytes);
            wptr(cpu, ca(cpu, 0), p);
            DS_OK
        }
        6 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 1); } DS_OK } // GetState ACTIVE
        _ => DS_OK,
    }
}

fn audioclient_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    match m {
        3 => { // Initialize(share, flags, hnsBufferDur, hnsPeriod, pFormat, sessionGuid)
            let (fmt, duration) = if cpu.mode == 32 {
                (ca(cpu, 6), ca(cpu, 2) | (ca(cpu, 3) << 32))
            } else {
                (ca(cpu, 4), ca(cpu, 2))
            };
            let (tag, ch, rate, bits, align, float) = read_wfx_full(cpu, fmt);
            if tag != WAVE_FORMAT_PCM && tag != 3 { return AUDCLNT_E_DEVICE_INVALIDATED; }
            let mut frames = ((duration as f64) * (rate as f64) / 1e7) as u32;
            if frames == 0 { frames = rate / 10; } // default 100 ms
            if frames < 16 { frames = 16; }
            let scratch = galloc(cpu, (frames as u64) * (align as u64));
            let voice = make_coma(cpu, K_XSRC, 0); // reuse a mixer voice object id space
            let mut v = Voice::new(0, 0, ch, rate, bits, 3);
            v.segs.clear();
            v.float = float;
            cpu.audio.voices.insert(voice, v);
            // store the voice handle on the client (not a COM ref the guest sees)
            if let Some(st) = cpu.audio.wasapi.get_mut(&this) {
                st.channels = ch; st.rate = rate; st.bits = bits; st.float = float;
                st.block_align = align; st.buffer_frames = frames; st.scratch = scratch;
                st.voice = voice; st.period_100ns = (frames as u64) * 10_000_000 / (rate as u64);
            }
            DS_OK
        }
        4 => { // GetBufferSize(pNumFrames)
            let p = ca(cpu, 0);
            if p != 0 { let n = cpu.audio.wasapi.get(&this).map(|s| s.buffer_frames).unwrap_or(0); cpu.mem.w32(p, n); }
            DS_OK
        }
        5 => { // GetStreamLatency(phns)
            let p = ca(cpu, 0);
            if p != 0 { let t = cpu.audio.wasapi.get(&this).map(|s| s.period_100ns).unwrap_or(100_000); cpu.mem.w64(p, t); }
            DS_OK
        }
        6 => { // GetCurrentPadding(pNumPadding)
            let p = ca(cpu, 0);
            if p != 0 {
                let pad = cpu.audio.wasapi.get(&this).map(|st| {
                    let queued: u64 = cpu.audio.voices.get(&st.voice).map(|v| {
                        let mut q = 0u64;
                        for i in v.cur..v.segs.len() { q += v.segs[i].bytes as u64 / (st.block_align.max(1) as u64); }
                        q.saturating_sub((v.pos as u64))
                    }).unwrap_or(0);
                    (queued as u32).min(st.buffer_frames)
                }).unwrap_or(0);
                cpu.mem.w32(p, pad);
            }
            DS_OK
        }
        7 => { // IsFormatSupported(share, pFormat, ppClosestMatch)
            let closest = ca(cpu, 2);
            if closest != 0 { wptr(cpu, closest, 0); }
            DS_OK
        }
        8 => { // GetMixFormat(ppFormat) -> PCM 16-bit stereo 44.1 kHz WAVEFORMATEX
            let p = galloc(cpu, 18);
            cpu.mem.w16(p, WAVE_FORMAT_PCM as u16);
            cpu.mem.w16(p + 2, 2);
            cpu.mem.w32(p + 4, MASTER_RATE);
            cpu.mem.w32(p + 8, MASTER_RATE * 4);
            cpu.mem.w16(p + 12, 4);
            cpu.mem.w16(p + 14, 16);
            cpu.mem.w16(p + 16, 0);
            wptr(cpu, ca(cpu, 0), p);
            DS_OK
        }
        9 => { // GetDevicePeriod(phnsDefault, phnsMin)
            let d = ca(cpu, 0); let mn = ca(cpu, 1);
            if d != 0 { cpu.mem.w64(d, 100_000); }
            if mn != 0 { cpu.mem.w64(mn, 30_000); }
            DS_OK
        }
        10 => { // Start
            if let Some(st) = cpu.audio.wasapi.get_mut(&this) {
                st.started = true;
                if let Some(v) = cpu.audio.voices.get_mut(&st.voice) { v.playing = true; }
            }
            if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); }
            DS_OK
        }
        11 => { // Stop
            if let Some(st) = cpu.audio.wasapi.get_mut(&this) {
                st.started = false;
                if let Some(v) = cpu.audio.voices.get_mut(&st.voice) { v.playing = false; }
            }
            DS_OK
        }
        12 => { // Reset
            if let Some(st) = cpu.audio.wasapi.get_mut(&this) {
                st.written = 0;
                if let Some(v) = cpu.audio.voices.get_mut(&st.voice) { v.segs.clear(); v.cur = 0; v.pos = 0.0; v.played = 0; }
            }
            DS_OK
        }
        13 => DS_OK, // SetEventHandle
        14 => { // GetService(riid, ppv)
            let riid = ca(cpu, 0); let out = ca(cpu, 1);
            let data1 = if riid != 0 { cpu.mem.load32(riid) } else { 0 };
            let (kind, ok) = match data1 {
                IID_RENDERCLIENT => (K_RENDER, true),
                IID_CAPTURECLIENT => (K_CAPTURE, true),
                IID_AUDIOCLOCK => (K_ACLOCK, true),
                _ => (0, false),
            };
            if !ok { if out != 0 { wptr(cpu, out, 0); } return E_NOINTERFACE; }
            let obj = make_coma(cpu, kind, this); // aux links back to the client
            wptr(cpu, out, obj);
            DS_OK
        }
        _ => DS_OK,
    }
}

fn render_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let client = cpu.gfx.com.get(&this).map(|o| o.aux).unwrap_or(0);
    match m {
        3 => { // GetBuffer(numFramesRequested, ppData)
            let scratch = cpu.audio.wasapi.get(&client).map(|s| s.scratch).unwrap_or(0);
            wptr(cpu, ca(cpu, 1), scratch);
            DS_OK
        }
        4 => { // ReleaseBuffer(numFramesWritten, flags)
            let frames = ca(cpu, 0) as u32;
            let st = match cpu.audio.wasapi.get(&client) { Some(s) => s.clone(), None => return AUDCLNT_E_NOT_INITIALIZED };
            if frames == 0 { return DS_OK; }
            let bytes = (frames as u64) * (st.block_align as u64);
            // Copy the scratch into a stable guest allocation the mixer can read.
            let copy = galloc(cpu, bytes);
            let data = cpu.mem.read(st.scratch, bytes as usize);
            cpu.mem.write(copy, &data);
            let started = st.started;
            if let Some(v) = cpu.audio.voices.get_mut(&st.voice) {
                v.segs.push(Seg { addr: copy, bytes: bytes as u32, looping: false, loop_count: 0 });
                if started { v.playing = true; }
            }
            if let Some(s) = cpu.audio.wasapi.get_mut(&client) { s.written += frames as u64; }
            // Drive the software engine by the released period. This is faithful to
            // an event-driven WASAPI client and makes the mix deterministic/offline-
            // provable (the wall-clock tick is not needed for a fast console run).
            if started { render(cpu, frames as u64); }
            DS_OK
        }
        _ => DS_OK,
    }
}

fn capture_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let client = cpu.gfx.com.get(&this).map(|o| o.aux).unwrap_or(0);
    match m {
        3 => { // GetBuffer(ppData, pNumFrames, pdwFlags, pu64DevPos, pu64QPCPos)
            let (scratch, frames, align) = match cpu.audio.wasapi.get(&client) {
                Some(s) => (s.scratch, s.buffer_frames.min(s.rate / 100), s.block_align),
                None => (0, 0, 0),
            };
            // Provide silence (zeroed scratch) flagged as silent.
            if scratch != 0 && frames > 0 {
                let bytes = (frames as u64) * (align as u64);
                let z = vec![0u8; bytes as usize];
                cpu.mem.write(scratch, &z);
            }
            wptr(cpu, ca(cpu, 0), scratch);
            let pn = ca(cpu, 1); if pn != 0 { cpu.mem.w32(pn, frames); }
            let pf = ca(cpu, 2); if pf != 0 { cpu.mem.w32(pf, 2); } // AUDCLNT_BUFFERFLAGS_SILENT
            let pd = ca(cpu, 3); if pd != 0 { cpu.mem.w64(pd, 0); }
            let pq = ca(cpu, 4); if pq != 0 { cpu.mem.w64(pq, 0); }
            DS_OK
        }
        4 => DS_OK, // ReleaseBuffer
        5 => { // GetNextPacketSize(pNumFrames)
            let p = ca(cpu, 0);
            if p != 0 { let n = cpu.audio.wasapi.get(&client).map(|s| s.buffer_frames.min(s.rate / 100)).unwrap_or(0); cpu.mem.w32(p, n); }
            DS_OK
        }
        _ => DS_OK,
    }
}

fn aclock_method(cpu: &mut Cpu, this: u64, m: u32) -> u64 {
    let client = cpu.gfx.com.get(&this).map(|o| o.aux).unwrap_or(0);
    match m {
        3 => { let p = ca(cpu, 0); if p != 0 { let r = cpu.audio.wasapi.get(&client).map(|s| s.rate as u64).unwrap_or(MASTER_RATE as u64); cpu.mem.w64(p, r); } DS_OK }
        4 => { // GetPosition(pu64Position, pu64QPCPosition)
            let played = cpu.audio.wasapi.get(&client).and_then(|s| cpu.audio.voices.get(&s.voice)).map(|v| v.played).unwrap_or(0);
            let p = ca(cpu, 0); if p != 0 { cpu.mem.w64(p, played); }
            let q = ca(cpu, 1); if q != 0 { cpu.mem.w64(q, 0); }
            DS_OK
        }
        5 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 0); } DS_OK }
        _ => DS_OK,
    }
}

fn mmcoll_method(cpu: &mut Cpu, _this: u64, m: u32) -> u64 {
    match m {
        3 => { let p = ca(cpu, 0); if p != 0 { cpu.mem.w32(p, 1); } DS_OK } // GetCount
        4 => { let dev = make_coma(cpu, K_MMDEV, 0); wptr(cpu, ca(cpu, 1), dev); DS_OK } // Item
        _ => DS_OK,
    }
}

// ---- winmm waveOut ----
pub fn waveout_open(cpu: &mut Cpu) -> u64 {
    let phwo = crate::win32::arg(cpu, 0);
    let fmt = crate::win32::arg(cpu, 2);
    let (_tag, ch, rate, bits) = read_wfx(cpu, fmt);
    let h = cpu.audio.next_handle;
    cpu.audio.next_handle += 1;
    let mut v = Voice::new(0, 0, ch, rate, bits, 2);
    v.segs.clear();
    cpu.audio.voices.insert(h, v);
    wptr(cpu, phwo, h);
    0
}
pub fn waveout_write(cpu: &mut Cpu) -> u64 {
    let h = crate::win32::arg(cpu, 0);
    let hdr = crate::win32::arg(cpu, 1);
    let data = if cpu.mode == 32 { cpu.mem.load32(hdr) as u64 } else { cpu.mem.load64(hdr) };
    let bytes = cpu.mem.load32(hdr + if cpu.mode == 32 { 4 } else { 8 });
    let loops = cpu.mem.load32(hdr + if cpu.mode == 32 { 20 } else { 28 });
    if let Some(v) = cpu.audio.voices.get_mut(&h) {
        v.segs.push(Seg { addr: data, bytes, looping: loops > 1, loop_count: loops });
        v.playing = true;
    }
    // mark WHDR_PREPARED|WHDR_DONE lazily; set DONE so the guest can reuse
    let flags_off = if cpu.mode == 32 { 16 } else { 24 };
    let f = cpu.mem.load32(hdr + flags_off);
    cpu.mem.w32(hdr + flags_off, f | WHDR_PREPARED | WHDR_DONE);
    if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); }
    tick(cpu);
    0
}
pub fn waveout_close(cpu: &mut Cpu) -> u64 {
    let h = crate::win32::arg(cpu, 0);
    cpu.audio.voices.remove(&h);
    0
}
pub fn waveout_reset(cpu: &mut Cpu) -> u64 {
    let h = crate::win32::arg(cpu, 0);
    if let Some(v) = cpu.audio.voices.get_mut(&h) { v.playing = false; v.segs.clear(); v.cur = 0; v.pos = 0.0; }
    0
}
pub fn waveout_prepare(cpu: &mut Cpu) -> u64 {
    let hdr = crate::win32::arg(cpu, 1);
    let flags_off = if cpu.mode == 32 { 16 } else { 24 };
    let f = cpu.mem.load32(hdr + flags_off);
    cpu.mem.w32(hdr + flags_off, f | WHDR_PREPARED);
    0
}
pub fn waveout_unprepare(cpu: &mut Cpu) -> u64 {
    let hdr = crate::win32::arg(cpu, 1);
    let flags_off = if cpu.mode == 32 { 16 } else { 24 };
    let f = cpu.mem.load32(hdr + flags_off);
    cpu.mem.w32(hdr + flags_off, f & !WHDR_PREPARED);
    0
}
pub fn waveout_getposition(cpu: &mut Cpu) -> u64 {
    let h = crate::win32::arg(cpu, 0);
    let p = crate::win32::arg(cpu, 1);
    tick(cpu);
    let samples = cpu.audio.voices.get(&h).map(|v| v.played).unwrap_or(0);
    if p != 0 {
        cpu.mem.w32(p, 0); // wType = TIME_SAMPLES? use TIME_BYTES=4? set samples type 3
        cpu.mem.w32(p, 3); // MMTIME.wType = TIME_SAMPLES
        cpu.mem.w32(p + 4, samples as u32);
    }
    0
}
pub fn waveout_getnumdevs(_cpu: &mut Cpu) -> u64 { 1 }
pub fn waveout_setvolume(cpu: &mut Cpu) -> u64 {
    let vol = crate::win32::arg(cpu, 1) as u32;
    let l = (vol & 0xFFFF) as f32 / 65535.0;
    let r = ((vol >> 16) & 0xFFFF) as f32 / 65535.0;
    cpu.audio.master_vol = (l + r) * 0.5;
    0
}

/// PlaySoundA: SND_MEMORY parses a RIFF image; otherwise a no-op success.
pub fn playsound(cpu: &mut Cpu) -> u64 {
    let ptr = crate::win32::arg(cpu, 0);
    let flags = crate::win32::arg(cpu, 2) as u32;
    const SND_MEMORY: u32 = 4;
    const SND_LOOP: u32 = 8;
    if ptr != 0 && flags & SND_MEMORY != 0 {
        if let Some((ch, rate, bits, data, bytes)) = parse_wav(&cpu.mem, ptr) {
            let h = cpu.audio.next_handle;
            cpu.audio.next_handle += 1;
            let mut v = Voice::new(data, bytes, ch, rate, bits, 2);
            v.playing = true;
            if flags & SND_LOOP != 0 { v.segs[0].looping = true; v.segs[0].loop_count = 255; }
            cpu.audio.voices.insert(h, v);
            if cpu.audio.last.is_none() { cpu.audio.last = Some(Instant::now()); }
        }
    }
    1
}

pub fn timegettime(cpu: &mut Cpu) -> u64 {
    (cpu.start.elapsed().as_millis() as u32) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::Cpu;
    use crate::memory::GuestMemory;

    fn tcpu() -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        crate::win32::register_builtins(&mut c);
        c
    }
    fn coma(c: &mut Cpu, kind: u32, m: u32, this: u64, args: &[u64]) -> u64 {
        // stdcall frame: [RSP]=ret, [RSP+4]=this, [RSP+8..]=args (arg(n)=RSP+4+n*4)
        let sp = 0x6000;
        c.mem.map(sp, 0x1000);
        c.r[crate::cpu::RSP] = sp;
        c.mem.w32(sp + 4, this as u32);
        for (i, a) in args.iter().enumerate() { c.mem.w32(sp + 8 + i as u64 * 4, *a as u32); }
        let id = COMA_BASE + kind * COMA_STRIDE + m;
        dispatch_coma(c, id)
    }
    fn comw(c: &mut Cpu, local_kind: u32, m: u32, this: u64, args: &[u64]) -> u64 {
        let sp = 0x6000;
        c.mem.map(sp, 0x1000);
        c.r[crate::cpu::RSP] = sp;
        c.mem.w32(sp + 4, this as u32);
        for (i, a) in args.iter().enumerate() { c.mem.w32(sp + 8 + i as u64 * 4, *a as u32); }
        dispatch_comw(c, COMW_BASE + local_kind * COMA_STRIDE + m)
    }
    fn guid(c: &mut Cpu, data1: u32) -> u64 {
        let p = galloc(c, 16);
        c.mem.w32(p, data1);
        p
    }

    #[test]
    fn dsound_create_and_qi() {
        let mut c = tcpu();
        let ds = create_dsound8(&mut c);
        assert!(ds != 0);
        let r = coma(&mut c, K_DS8, 0, ds, &[0, 0x5500]);
        assert_eq!(r, DS_OK);
        assert_eq!(c.mem.load32(0x5500) as u64, ds);
        assert_eq!(c.gfx.com.get(&ds).unwrap().refs, 2);
    }

    #[test]
    fn mixer_sine_exact_samples() {
        let mut c = tcpu();
        // 16-bit mono 44100 buffer of 4 frames: 1000,2000,3000,4000
        let addr = galloc(&mut c, 8);
        for i in 0..4u16 { c.mem.w32(addr + i as u64 * 2, 0); }
        c.mem.w32(addr, 1000 | (2000 << 16));
        c.mem.w32(addr + 4, 3000 | (4000 << 16));
        let mut v = Voice::new(addr, 8, 1, MASTER_RATE, 16, 0);
        v.playing = true;
        c.audio.voices.insert(0xAA, v);
        let mut out = Vec::new();
        mix_into(&mut c.audio, &c.mem, 4, &mut out);
        assert_eq!(out, vec![1000, 1000, 2000, 2000, 3000, 3000, 4000, 4000]);
    }

    #[test]
    fn dsbuffer_lock_play_position() {
        let mut c = tcpu();
        let ds = create_dsound8(&mut c);
        // WAVEFORMATEX: PCM mono 44100 16-bit
        let wfx = galloc(&mut c, 18);
        c.mem.w32(wfx, 1 | (1 << 16));
        c.mem.w32(wfx + 4, MASTER_RATE);
        c.mem.w32(wfx + 12, (16 << 16) | 2);
        // DSBUFFERDESC
        let desc = galloc(&mut c, 36);
        c.mem.w32(desc + 4, 0xE0);
        c.mem.w32(desc + 8, 8);
        c.mem.w32(desc + 16, wfx as u32);
        c.mem.map(0x5600, 0x1000);
        let r = coma(&mut c, K_DS8, 3, ds, &[desc, 0x5600, 0]);
        assert_eq!(r, DS_OK);
        let buf = c.mem.load32(0x5600) as u64;
        // Lock the whole buffer, write a ramp
        c.mem.map(0x5700, 0x1000);
        let r = coma(&mut c, K_DSB, 11, buf, &[0, 8, 0x5700, 0x5704, 0x5708, 0x570C, 0]);
        assert_eq!(r, DS_OK);
        let p1 = c.mem.load32(0x5700) as u64;
        let l1 = c.mem.load32(0x5704);
        assert_eq!(l1, 8);
        c.mem.w32(p1, 100 | (200 << 16));
        c.mem.w32(p1 + 4, 300 | (400 << 16));
        // Play looping
        let r = coma(&mut c, K_DSB, 12, buf, &[0, 0, DSBPLAY_LOOPING as u64]);
        assert_eq!(r, DS_OK);
        assert!(c.audio.voices.get(&buf).unwrap().playing);
        // render 2 frames, position advances
        render(&mut c, 2);
        c.mem.map(0x5800, 0x1000);
        coma(&mut c, K_DSB, 4, buf, &[0x5800, 0x5804]);
        let play = c.mem.load32(0x5800);
        assert_eq!(play, 4); // 2 frames * 2 bytes
        // GetStatus = PLAYING|LOOPING
        coma(&mut c, K_DSB, 9, buf, &[0x5808]);
        assert_eq!(c.mem.load32(0x5808), DSBSTATUS_PLAYING | DSBSTATUS_LOOPING);
    }

    #[test]
    fn volume_pan_math() {
        assert_eq!(db_to_vol(0), 1.0);
        assert_eq!(db_to_vol(-10000), 0.0);
        let half = db_to_vol(-602); // ~ -6.02 dB = 0.5
        assert!((half - 0.5).abs() < 0.01);
        assert_eq!(vol_to_db(1.0), 0);
    }

    #[test]
    fn xaudio2_submit_start_state() {
        let mut c = tcpu();
        c.mem.map(0x5000, 0x2000);
        c.mem.map(0x6000, 0x1000);
        c.r[crate::cpu::RSP] = 0x6000;
        c.mem.w32(0x6004, 0x5000); // arg0 = out pointer
        let hr = xaudio2_create(&mut c);
        assert_eq!(hr, 0);
        let xa = c.mem.load32(0x5000) as u64;
        assert!(xa != 0);
        // CreateSourceVoice with PCM mono 22050
        let wfx = galloc(&mut c, 18);
        c.mem.w32(wfx, 1 | (1 << 16));
        c.mem.w32(wfx + 4, 22050);
        c.mem.w32(wfx + 12, (16 << 16) | 2);
        let r = coma(&mut c, K_XA2, 8, xa, &[0x5000, wfx, 0, 0x3F80_0000, 0, 0, 0]);
        assert_eq!(r, 0);
        let src = c.mem.load32(0x5000) as u64;
        // PCM data
        let data = galloc(&mut c, 8);
        c.mem.w32(data, 500 | (600 << 16));
        c.mem.w32(data + 4, 700 | (800 << 16));
        // XAUDIO2_BUFFER
        let b = galloc(&mut c, 36);
        c.mem.w32(b, XAUDIO2_END_OF_STREAM);
        c.mem.w32(b + 4, 8);
        c.mem.w32(b + 8, data as u32);
        let r = coma(&mut c, K_XSRC, 24, src, &[b, 0]);
        assert_eq!(r, 0);
        coma(&mut c, K_XSRC, 22, src, &[0, 0]); // Start
        assert!(c.audio.voices.get(&src).unwrap().playing);
        render(&mut c, 4);
        coma(&mut c, K_XSRC, 28, src, &[0x5100]); // GetState
        let queued = c.mem.load32(0x5104);
        assert_eq!(queued, 1);
        let played = c.mem.load64(0x5108);
        assert_eq!(played, 4);
    }

    #[test]
    fn wav_roundtrip_and_encode() {
        let samples = vec![100i16, -100, 200, -200];
        let wav = encode_wav(&samples, 44100);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        // parse it back through guest memory
        let mut c = tcpu();
        let base = galloc(&mut c, wav.len() as u64);
        let mut i = 0;
        while i + 4 <= wav.len() {
            let w = u32::from_le_bytes([wav[i], wav[i+1], wav[i+2], wav[i+3]]);
            c.mem.w32(base + i as u64, w);
            i += 4;
        }
        let parsed = parse_wav(&c.mem, base).unwrap();
        assert_eq!(parsed.0, 2);
        assert_eq!(parsed.1, 44100);
        assert_eq!(parsed.2, 16);
        assert_eq!(parsed.4, 8);
    }

    #[test]
    fn wasapi_full_render_path_pcm16() {
        let mut c = tcpu();
        let en = wasapi_enumerator(&mut c);
        assert!(en != 0);
        // GetDefaultAudioEndpoint(eRender=0, eConsole=0, &dev)
        let dev_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 0, 4, en, &[0, 0, dev_out]), DS_OK);
        let dev = c.mem.load32(dev_out) as u64;
        assert!(dev != 0);
        // Activate(IID_IAudioClient, CLSCTX=1, 0, &client)
        let iid_acl = guid(&mut c, IID_AUDIOCLIENT);
        let cli_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 1, 3, dev, &[iid_acl, 1, 0, cli_out]), DS_OK);
        let client = c.mem.load32(cli_out) as u64;
        assert!(client != 0);
        // WAVEFORMATEX: PCM stereo 44100 16-bit, align 4
        let fmt = galloc(&mut c, 18);
        c.mem.w16(fmt, 1); c.mem.w16(fmt + 2, 2); c.mem.w32(fmt + 4, MASTER_RATE);
        c.mem.w32(fmt + 8, MASTER_RATE * 4); c.mem.w16(fmt + 12, 4); c.mem.w16(fmt + 14, 16);
        // Initialize(0,0, dur=1_000_000 (100ms), 0, fmt, 0) -> 8 dword args in 32-bit
        let r = comw(&mut c, 2, 3, client, &[0, 0, 1_000_000, 0, 0, 0, fmt, 0]);
        assert_eq!(r, DS_OK);
        // GetBufferSize
        let n_out = galloc(&mut c, 4);
        comw(&mut c, 2, 4, client, &[n_out]);
        let bufsz = c.mem.load32(n_out);
        assert_eq!(bufsz, 4410);
        // GetService(IID_IAudioRenderClient, &render)
        let iid_rc = guid(&mut c, IID_RENDERCLIENT);
        let rc_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 2, 14, client, &[iid_rc, rc_out]), DS_OK);
        let render = c.mem.load32(rc_out) as u64;
        assert!(render != 0);
        // Start
        assert_eq!(comw(&mut c, 2, 10, client, &[]), DS_OK);
        // GetBuffer(441, &data)
        let data_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 3, 3, render, &[441, data_out]), DS_OK);
        let data = c.mem.load32(data_out) as u64;
        assert!(data != 0);
        // fill a 440 Hz sine, stereo 16-bit
        let frames = 441u64;
        for i in 0..frames {
            let s = ((2.0 * std::f64::consts::PI * 440.0 * (i as f64) / (MASTER_RATE as f64)).sin() * 12000.0) as i16;
            let u = s as u16 as u32;
            c.mem.w32(data + i * 4, u | (u << 16));
        }
        // ReleaseBuffer(441, 0) drives the engine; capture the mix via the dump.
        c.audio.dump_enabled = true;
        assert_eq!(comw(&mut c, 3, 4, render, &[441, 0]), DS_OK);
        let out = c.audio.dump.clone();
        assert_eq!(out.len(), (frames * 2) as usize);
        let nonzero = out.iter().filter(|&&x| x != 0).count();
        assert!(nonzero > 100, "expected audio, got {} nonzero", nonzero);
        let pos = out.iter().filter(|&&x| x > 1000).count();
        let neg = out.iter().filter(|&&x| x < -1000).count();
        assert!(pos > 10 && neg > 10, "expected AC waveform: pos={} neg={}", pos, neg);
        // Stop
        assert_eq!(comw(&mut c, 2, 11, client, &[]), DS_OK);
        assert!(!c.audio.wasapi.get(&client).unwrap().started);
    }

    #[test]
    fn wasapi_getmixformat_and_clock() {
        let mut c = tcpu();
        let en = wasapi_enumerator(&mut c);
        let dev_out = galloc(&mut c, 4);
        comw(&mut c, 0, 4, en, &[0, 0, dev_out]);
        let dev = c.mem.load32(dev_out) as u64;
        let iid_acl = guid(&mut c, IID_AUDIOCLIENT);
        let cli_out = galloc(&mut c, 4);
        comw(&mut c, 1, 3, dev, &[iid_acl, 1, 0, cli_out]);
        let client = c.mem.load32(cli_out) as u64;
        // GetMixFormat
        let fmt_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 2, 8, client, &[fmt_out]), DS_OK);
        let fmt = c.mem.load32(fmt_out) as u64;
        assert_eq!(c.mem.load16(fmt), 1); // PCM
        assert_eq!(c.mem.load16(fmt + 2), 2); // stereo
        assert_eq!(c.mem.load32(fmt + 4), MASTER_RATE);
        // GetDevicePeriod
        let d = galloc(&mut c, 8); let mn = galloc(&mut c, 8);
        comw(&mut c, 2, 9, client, &[d, mn]);
        assert_eq!(c.mem.load64(d), 100_000);
        assert_eq!(c.mem.load64(mn), 30_000);
        // GetService(IAudioClock) + GetFrequency
        let iid_clk = guid(&mut c, IID_AUDIOCLOCK);
        let clk_out = galloc(&mut c, 4);
        assert_eq!(comw(&mut c, 2, 14, client, &[iid_clk, clk_out]), DS_OK);
        let clk = c.mem.load32(clk_out) as u64;
        let freq = galloc(&mut c, 8);
        comw(&mut c, 5, 3, clk, &[freq]);
        assert_eq!(c.mem.load64(freq), MASTER_RATE as u64);
    }

    #[test]
    fn wasapi_float_and_24bit_samples() {
        let mut c = tcpu();
        // 32-bit float stereo, 2 frames: +0.5 / -0.5
        let addr = galloc(&mut c, 16);
        c.mem.w32(addr, (0.5f32).to_bits());
        c.mem.w32(addr + 4, (-0.5f32).to_bits());
        c.mem.w32(addr + 8, (0.25f32).to_bits());
        c.mem.w32(addr + 12, (-0.25f32).to_bits());
        let mut v = Voice::new(addr, 16, 2, MASTER_RATE, 32, 3);
        v.float = true; v.playing = true;
        c.audio.voices.insert(0xF1, v);
        let mut out = Vec::new();
        mix_into(&mut c.audio, &c.mem, 2, &mut out);
        // +0.5*32767 ~ 16383, -0.5 ~ -16383
        assert!((out[0] as i32 - 16383).abs() <= 2, "float L: {}", out[0]);
        assert!((out[1] as i32 + 16383).abs() <= 2, "float R: {}", out[1]);
        // 24-bit mono, 2 frames: +0x400000 / -0x400000 (sign-extended, >>8)
        let a24 = galloc(&mut c, 6);
        c.mem.write(a24, &[0x00, 0x00, 0x40, 0x00, 0x00, 0xC0]);
        let mut v24 = Voice::new(a24, 6, 1, MASTER_RATE, 24, 3);
        v24.playing = true;
        c.audio.voices.insert(0xF2, v24);
        let mut out24 = Vec::new();
        mix_into(&mut c.audio, &c.mem, 2, &mut out24);
        assert_eq!(out24[0], 0x4000); // 0x400000 >> 8
        assert_eq!(out24[2], -0x4000); // -0x400000 >> 8
    }

    #[test]
    fn wasapi_capture_silence_and_enumeration() {
        let mut c = tcpu();
        let en = wasapi_enumerator(&mut c);
        // EnumAudioEndpoints -> collection with GetCount=1, Item -> device
        let coll_out = galloc(&mut c, 4);
        comw(&mut c, 0, 3, en, &[0, 1, coll_out]);
        let coll = c.mem.load32(coll_out) as u64;
        let cnt = galloc(&mut c, 4);
        comw(&mut c, 6, 3, coll, &[cnt]);
        assert_eq!(c.mem.load32(cnt), 1);
        let item_out = galloc(&mut c, 4);
        comw(&mut c, 6, 4, coll, &[0, item_out]);
        assert!(c.mem.load32(item_out) != 0);
        // capture endpoint: GetDefaultAudioEndpoint(eCapture=1)
        let dev_out = galloc(&mut c, 4);
        comw(&mut c, 0, 4, en, &[1, 0, dev_out]);
        let dev = c.mem.load32(dev_out) as u64;
        let iid_acl = guid(&mut c, IID_AUDIOCLIENT);
        let cli_out = galloc(&mut c, 4);
        comw(&mut c, 1, 3, dev, &[iid_acl, 1, 0, cli_out]);
        let client = c.mem.load32(cli_out) as u64;
        assert!(c.audio.wasapi.get(&client).unwrap().capture);
        let fmt = galloc(&mut c, 18);
        c.mem.w16(fmt, 1); c.mem.w16(fmt + 2, 1); c.mem.w32(fmt + 4, MASTER_RATE);
        c.mem.w16(fmt + 12, 2); c.mem.w16(fmt + 14, 16);
        comw(&mut c, 2, 3, client, &[0, 0, 1_000_000, 0, 0, 0, fmt, 0]);
        let iid_cap = guid(&mut c, IID_CAPTURECLIENT);
        let cap_out = galloc(&mut c, 4);
        comw(&mut c, 2, 14, client, &[iid_cap, cap_out]);
        let cap = c.mem.load32(cap_out) as u64;
        let data_out = galloc(&mut c, 4); let n_out = galloc(&mut c, 4); let flags = galloc(&mut c, 4);
        comw(&mut c, 4, 3, cap, &[data_out, n_out, flags, 0, 0]);
        assert!(c.mem.load32(data_out) != 0);
        assert!(c.mem.load32(n_out) > 0);
        assert_eq!(c.mem.load32(flags), 2); // SILENT
    }
}
