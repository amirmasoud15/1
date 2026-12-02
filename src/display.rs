//! Live software-framebuffer display — the "screen" for Simorgh games.
//!
//! A guest renders pixels into a framebuffer in guest memory and calls the
//! `SimorghPresent` thunk each frame. The host copies that framebuffer into a
//! shared buffer and serves it over a tiny std-only HTTP server: a browser
//! canvas polls `/fb` (raw RGBA) and draws it, while keyboard events are POSTed
//! back to `/key` and become guest input via `SimorghGetKeys`. This is a real,
//! measurable present loop — the host timestamps each frame to report FPS.
//!
//! No external crates: `std::net::TcpListener` + `std::thread` only.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Instant;

// Guest key bitmask (returned by SimorghGetKeys / GetAsyncKeyState mapping).
pub const KEY_LEFT: u32 = 1;
pub const KEY_RIGHT: u32 = 2;
pub const KEY_UP: u32 = 4;
pub const KEY_DOWN: u32 = 8;
pub const KEY_SPACE: u32 = 16;
pub const KEY_ESC: u32 = 32;

pub struct DisplayShared {
    pub width: u32,
    pub height: u32,
    pub fb: Vec<u8>,          // RGBA8, width*height*4
    pub frames: u64,
    pub keys: u32,
    pub running: bool,
    pub first_present: Option<Instant>,
    pub last_present: Instant,
    pub started: Instant,
    pub pcm: Vec<i16>,        // stereo interleaved mixed audio (bounded)
    pub audio_rate: u32,
    pub audio_clock: u64,     // total master frames produced
    pub audio_base: u64,      // clock value of pcm[0] (ring trim)
    pub audio_voices: u32,
}

impl DisplayShared {
    pub fn new() -> DisplayShared {
        DisplayShared {
            width: 0, height: 0, fb: Vec::new(), frames: 0, keys: 0,
            running: true, first_present: None, last_present: Instant::now(),
            started: Instant::now(),
            pcm: Vec::new(), audio_rate: 44100, audio_clock: 0, audio_base: 0, audio_voices: 0,
        }
    }
    pub fn init(&mut self, w: u32, h: u32) {
        self.width = w; self.height = h;
        self.fb = vec![0u8; (w as usize) * (h as usize) * 4];
    }
    pub fn present(&mut self, pixels: &[u8]) {
        let n = pixels.len().min(self.fb.len());
        self.fb[..n].copy_from_slice(&pixels[..n]);
        self.frames += 1;
        let now = Instant::now();
        if self.first_present.is_none() { self.first_present = Some(now); }
        self.last_present = now;
    }
    pub fn fps(&self) -> f64 {
        match self.first_present {
            Some(first) if self.frames > 1 => {
                let secs = self.last_present.duration_since(first).as_secs_f64();
                if secs > 0.0 { (self.frames - 1) as f64 / secs } else { 0.0 }
            }
            _ => 0.0,
        }
    }
}

pub type Shared = Arc<Mutex<DisplayShared>>;

pub fn new_shared() -> Shared { Arc::new(Mutex::new(DisplayShared::new())) }

const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8">
<title>Simorgh Display</title>
<style>
 body{background:#0b0e14;color:#cdd6f4;font-family:system-ui,monospace;margin:0;
      display:flex;flex-direction:column;align-items:center;gap:10px;padding:16px}
 h1{font-size:18px;margin:4px;color:#89b4fa}
 canvas{image-rendering:pixelated;border:2px solid #313244;background:#000;
        width:640px;height:480px;max-width:95vw}
 #hud{font-size:14px;color:#a6e3a1}
 .hint{font-size:12px;color:#6c7086}
</style></head><body>
<h1>سیمرغ — Simorgh Live Display</h1>
<canvas id="c" width="320" height="240"></canvas>
<div id="hud">connecting…</div>
<div class="hint">Arrow keys / WASD to move · Space · Esc</div>
<button id="snd" style="font-size:14px;padding:6px 14px;background:#313244;color:#cdd6f4;border:1px solid #45475a;border-radius:6px;cursor:pointer">🔊 enable sound</button>
<script>
const cv=document.getElementById('c'),ctx=cv.getContext('2d');
let W=320,H=240;
async function frame(){
 try{
  const r=await fetch('/fb');const b=new Uint8ClampedArray(await r.arrayBuffer());
  if(b.length===W*H*4){ctx.putImageData(new ImageData(b,W,H),0,0);}
 }catch(e){}
 requestAnimationFrame(frame);
}
async function stats(){
 try{
  const s=await (await fetch('/stats')).json();
  if(s.width&&s.width!==W){W=s.width;H=s.height;cv.width=W;cv.height=H;}
  document.getElementById('hud').textContent=
   `frames: ${s.frames} · guest FPS: ${s.fps.toFixed(1)} · ${s.width}×${s.height} · ${s.running?'running':'finished'}`;
 }catch(e){}
 setTimeout(stats,400);
}
const KEYMAP={ArrowLeft:1,ArrowRight:2,ArrowUp:4,ArrowDown:8,a:1,d:2,w:4,s:8,' ':16,Escape:32};
function send(code,down){fetch('/key',{method:'POST',body:code+','+(down?1:0)});}
addEventListener('keydown',e=>{const c=KEYMAP[e.key];if(c){send(c,1);e.preventDefault();}});
addEventListener('keyup',e=>{const c=KEYMAP[e.key];if(c){send(c,0);e.preventDefault();}});
let AC=null,sndCursor=0,nextT=0,sndOn=false;
document.getElementById('snd').addEventListener('click',async function(){
 if(sndOn)return; sndOn=true; this.textContent='🔊 sound on';
 AC=new (window.AudioContext||window.webkitAudioContext)();
 const st=await (await fetch('/stats')).json(); sndCursor=st.audio_clock||0; nextT=AC.currentTime+0.1;
 pollAudio();
});
async function pollAudio(){
 if(!sndOn)return;
 try{
  const r=await fetch('/audio?since='+sndCursor);
  const total=parseInt(r.headers.get('X-Audio-Total')||'0');
  const rate=parseInt(r.headers.get('X-Audio-Rate')||'44100');
  const buf=await r.arrayBuffer();
  if(buf.byteLength>=4){
   const i16=new Int16Array(buf); const frames=i16.length/2;
   const ab=AC.createBuffer(2,frames,rate);
   const L=ab.getChannelData(0),R=ab.getChannelData(1);
   for(let i=0;i<frames;i++){L[i]=i16[i*2]/32768;R[i]=i16[i*2+1]/32768;}
   const src=AC.createBufferSource(); src.buffer=ab; src.connect(AC.destination);
   const t=Math.max(nextT,AC.currentTime+0.02); src.start(t); nextT=t+ab.duration;
   sndCursor=total;
  }
 }catch(e){}
 setTimeout(pollAudio,120);
}
frame();stats();
</script></body></html>"#;

/// Minimal PNG encoder (uncompressed deflate "stored" blocks) for RGBA8 frames.
/// Used by the `/png` endpoint to grab a verifiable screenshot of the display.
pub fn rgba_to_png(fb: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut raw = Vec::new();
    let stride = (w as usize) * 4;
    for y in 0..h as usize {
        raw.push(0u8); // filter: none
        let o = y * stride;
        if o + stride <= fb.len() { raw.extend_from_slice(&fb[o..o + stride]); }
        else { raw.extend_from_slice(&vec![0u8; stride]); }
    }
    let mut z = vec![0x78u8, 0x01];
    let n = raw.len();
    let mut i = 0;
    while i < n {
        let left = n - i;
        let block = if left > 65535 { 65535 } else { left };
        let last = i + block >= n;
        z.push(if last { 1 } else { 0 });
        z.extend_from_slice(&(block as u16).to_le_bytes());
        z.extend_from_slice(&(!(block as u16)).to_le_bytes());
        z.extend_from_slice(&raw[i..i + block]);
        i += block;
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &z);
    push_chunk(&mut out, b"IEND", &[]);
    out
}
fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut c = Vec::new();
    c.extend_from_slice(kind);
    c.extend_from_slice(data);
    out.extend_from_slice(&c);
    out.extend_from_slice(&crc32(&c).to_be_bytes());
}
fn adler32(d: &[u8]) -> u32 {
    let mut a = 1u32; let mut b = 0u32;
    for i in 0..d.len() { a = (a + d[i] as u32) % 65521; b = (b + a) % 65521; }
    (b << 16) | a
}
fn crc32(d: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for i in 0..d.len() {
        crc ^= d[i] as u32;
        for _ in 0..8 { crc = (crc >> 1) ^ (0xEDB8_8320u32 & (((crc & 1) as u32).wrapping_neg())); }
    }
    crc ^ 0xFFFF_FFFF
}

fn handle(mut stream: TcpStream, shared: &Shared) {
    let mut buf = [0u8; 4096];
    let n = match stream.read(&mut buf) { Ok(n) => n, Err(_) => return };
    let req = String::from_utf8_lossy(&buf[..n]).to_string();
    let line = req.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");

    let (status, ctype, body): (&str, &str, Vec<u8>) = match (method, path) {
        ("GET", "/") => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        ("GET", "/fb") => {
            let s = shared.lock().unwrap();
            ("200 OK", "application/octet-stream", s.fb.clone())
        }
        ("GET", "/png") => {
            let s = shared.lock().unwrap();
            ("200 OK", "image/png", rgba_to_png(&s.fb, s.width, s.height))
        }
        ("GET", "/stats") => {
            let s = shared.lock().unwrap();
            let json = format!(
                "{{\"frames\":{},\"fps\":{:.2},\"width\":{},\"height\":{},\"running\":{},\"audio_clock\":{},\"audio_voices\":{},\"audio_rate\":{}}}",
                s.frames, s.fps(), s.width, s.height, s.running, s.audio_clock, s.audio_voices, s.audio_rate);
            ("200 OK", "application/json", json.into_bytes())
        }
        ("GET", p) if p.starts_with("/audio.wav") => {
            let s = shared.lock().unwrap();
            ("200 OK", "audio/wav", crate::audio::encode_wav(&s.pcm, s.audio_rate))
        }
        ("GET", p) if p.starts_with("/audio") => {
            // /audio?since=N -> raw PCM16 stereo from master-frame N onward
            let since: u64 = p.split("?since=").nth(1).and_then(|x| x.parse().ok()).unwrap_or(0);
            let s = shared.lock().unwrap();
            let start_frame = since.max(s.audio_base);
            let idx = ((start_frame - s.audio_base) as usize) * 2;
            let body: Vec<u8> = if idx < s.pcm.len() {
                s.pcm[idx..].iter().flat_map(|v| v.to_le_bytes().to_vec()).collect()
            } else { Vec::new() };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nX-Audio-Total: {}\r\nX-Audio-Base: {}\r\nX-Audio-Rate: {}\r\nConnection: close\r\n\r\n",
                body.len(), s.audio_clock, s.audio_base, s.audio_rate);
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
            return;
        }
        ("POST", "/key") => {
            // body: "code,down"
            if let Some(body) = req.split("\r\n\r\n").nth(1) {
                let mut it = body.trim().split(',');
                let code: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let down: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let mut s = shared.lock().unwrap();
                if down != 0 { s.keys |= code; } else { s.keys &= !code; }
            }
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        _ => ("404 Not Found", "text/plain", b"not found".to_vec()),
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status, ctype, body.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

/// Spawn the display HTTP server on 0.0.0.0:port. Returns the join handle.
pub fn serve(shared: Shared, port: u16) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let listener = match TcpListener::bind(("0.0.0.0", port)) {
            Ok(l) => l,
            Err(e) => { eprintln!("[display] cannot bind port {port}: {e}"); return; }
        };
        eprintln!("[display] serving on http://0.0.0.0:{port}");
        for stream in listener.incoming() {
            if let Ok(s) = stream {
                let sh = shared.clone();
                std::thread::spawn(move || handle(s, &sh));
            }
        }
    })
}
