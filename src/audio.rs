//! Software audio subsystem (stage 6): DirectSound8, XAudio2 (2.7) and winmm
//! waveOut/PlaySound, all mixed by a host-side software mixer into 16-bit
//! stereo PCM at 44.1 kHz.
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
//! but not processed (dry mix); ADPCM/WMA codecs are not decoded (PCM only).

use crate::cpu::Cpu;
use crate::ddraw::{ComObj, wptr};
use crate::gdi::galloc;
use crate::memory::GuestMemory;
use std::collections::HashMap;
use std::time::Instant;

pub const COMA_BASE: u32 = 5000;
pub const COMA_STRIDE: u32 = 100;
pub const K_DS8: u32 = 0;
pub const K_DSB: u32 = 1;
pub const K_NOTIFY: u32 = 2;
pub const K_XA2: u32 = 3;
pub const K_XSRC: u32 = 4;
pub const K_XMASTER: u32 = 5;
pub const K_XSUBMIX: u32 = 6;

pub const DS_OK: u64 = 0;
pub const DSERR_INVALIDCALL: u64 = 0x8876_0032;
pub const DSERR_BADFORMAT: u64 = 0x8876_0064;
pub const DSERR_OUTOFMEMORY: u64 = 0x8007_000E;
pub const E_NOTIMPL: u64 = 0x8000_4001;
pub const XAUDIO2_E_INVALID_CALL: u64 = 0x8896_0001;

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
    pub kind: u32, // 0 DS, 1 XA, 2 waveOut
}

impl Voice {
    fn new(addr: u64, bytes: u32, channels: u32, rate: u32, bits: u32, kind: u32) -> Voice {
        Voice {
            segs: vec![Seg { addr, bytes, looping: false, loop_count: 0 }],
            cur: 0, channels: channels.max(1), rate: rate.max(1), bits,
            pos: 0.0, playing: false, vol: 1.0, pan: 0.0, ratio: 1.0,
            played: 0, loops_done: 0, kind,
        }
    }
    fn block_align(&self) -> u64 { (self.channels * (self.bits / 8)) as u64 }
    fn frames(&self) -> u64 {
        let ba = self.block_align();
        if ba == 0 || self.segs.is_empty() { 0 } else { self.segs[self.cur].bytes as u64 / ba }
    }
}

pub struct Audio {
    pub voices: HashMap<u64, Voice>,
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
            voices: HashMap::new(), rate: MASTER_RATE, clock: 0, last: None,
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

fn read_frame(mem: &GuestMemory, seg: &Seg, v: &Voice, frame: u64) -> (f32, f32) {
    let ba = v.block_align();
    let off = seg.addr + frame * ba;
    if v.bits == 16 {
        let l = mem.load16(off) as i16 as f32;
        let r = if v.channels >= 2 { mem.load16(off + 2) as i16 as f32 } else { l };
        (l, r)
    } else {
        let l = (mem.load8(off) as f32 - 128.0) * 256.0;
        let r = if v.channels >= 2 { (mem.load8(off + 1) as f32 - 128.0) * 256.0 } else { l };
        (l, r)
    }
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
        K_XSRC => 32, K_XMASTER => 22, K_XSUBMIX => 22, _ => 3 }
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

pub fn make_coma(cpu: &mut Cpu, kind: u32, aux: u64) -> u64 {
    register_coma_thunks(cpu);
    let ps = if cpu.mode == 32 { 4u64 } else { 8 };
    let n = method_count_a(kind) as u64;
    let vt = galloc(cpu, n * ps);
    let base = if cpu.mode == 32 { crate::win32::THUNK_BASE32 } else { crate::win32::THUNK_BASE };
    for m in 0..n {
        let id = COMA_BASE + kind * COMA_STRIDE + m as u32;
        let addr = base + id as u64 * crate::win32::THUNK_STRIDE;
        if ps == 4 { cpu.mem.w32(vt + m * 4, addr as u32); } else { cpu.mem.w64(vt + m * 8, addr); }
    }
    let obj = galloc(cpu, ps + 16);
    if ps == 4 { cpu.mem.w32(obj, vt as u32); } else { cpu.mem.w64(obj, vt); }
    cpu.gfx.com.insert(obj, ComObj { kind: 20 + kind, refs: 1, aux });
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
    let n = match kind {
        K_DS8 => DS8.get(m).copied().unwrap_or(0),
        K_DSB => DSB.get(m).copied().unwrap_or(0),
        K_NOTIFY => NOTIFY.get(m).copied().unwrap_or(0),
        K_XA2 => XA2.get(m).copied().unwrap_or(0),
        K_XSRC => XSRC.get(m).copied().unwrap_or(0),
        K_XMASTER | K_XSUBMIX => XVOICE.get(m).copied().unwrap_or(0),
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
        _ => DS_OK,
    }
}

fn release_a(cpu: &mut Cpu, this: u64, kind: u32) {
    if kind == K_DSB || kind == K_XSRC { cpu.audio.voices.remove(&this); }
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
}
