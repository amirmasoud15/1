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
    // ---- stage 7 input (browser-fed) ----
    pub vk: [u8; 256],        // async key state, high bit = pressed
    pub mouse_x: i32, pub mouse_y: i32,
    pub mouse_buttons: u32,   // 1 left, 2 right, 4 middle
    pub wheel: i32,           // accumulated wheel delta
    pub pad_buttons: u32, pub pad_lt: u32, pub pad_rt: u32,
    pub pad_lx: i32, pub pad_ly: i32, pub pad_rx: i32, pub pad_ry: i32,
    pub pad_connected: bool,
    pub input_seq: u64,       // bumped on every input event (edge detection)
}

impl DisplayShared {
    pub fn new() -> DisplayShared {
        DisplayShared {
            width: 0, height: 0, fb: Vec::new(), frames: 0, keys: 0,
            running: true, first_present: None, last_present: Instant::now(),
            started: Instant::now(),
            pcm: Vec::new(), audio_rate: 44100, audio_clock: 0, audio_base: 0, audio_voices: 0,
            vk: [0; 256], mouse_x: 0, mouse_y: 0, mouse_buttons: 0, wheel: 0,
            pad_buttons: 0, pad_lt: 0, pad_rt: 0, pad_lx: 0, pad_ly: 0, pad_rx: 0, pad_ry: 0,
            pad_connected: false, input_seq: 0,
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
<div class="hint">Keyboard · Mouse (move/click/wheel) · Gamepad — all live</div>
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
function sendVK(vk,down){fetch('/vk',{method:'POST',body:vk+','+(down?1:0)});}
addEventListener('keydown',e=>{sendVK(e.keyCode,1);if([32,37,38,39,40].indexOf(e.keyCode)>=0)e.preventDefault();});
addEventListener('keyup',e=>{sendVK(e.keyCode,0);});
function mpos(e){const r=cv.getBoundingClientRect();return[Math.round((e.clientX-r.left)/r.width*W),Math.round((e.clientY-r.top)/r.height*H)];}
let mbtn=0;
cv.addEventListener('mousemove',e=>{const p=mpos(e);fetch('/mouse',{method:'POST',body:p[0]+','+p[1]+','+mbtn});});
cv.addEventListener('mousedown',e=>{mbtn|=(1<<e.button);const p=mpos(e);fetch('/mouse',{method:'POST',body:p[0]+','+p[1]+','+mbtn});e.preventDefault();});
addEventListener('mouseup',e=>{mbtn&=~(1<<e.button);});
cv.addEventListener('wheel',e=>{fetch('/wheel',{method:'POST',body:(e.deltaY<0?120:-120)});e.preventDefault();},{passive:false});
cv.addEventListener('contextmenu',e=>e.preventDefault());
function pollPad(){const gps=navigator.getGamepads?navigator.getGamepads():[];for(const g of gps){if(!g)continue;
 let b=0;const M=[[0,0x1000],[1,0x2000],[2,0x4000],[3,0x8000],[4,0x100],[5,0x200],[8,0x20],[9,0x10],[10,0x40],[11,0x80],[12,1],[13,2],[14,4],[15,8]];
 for(const mm of M){if(g.buttons[mm[0]]&&g.buttons[mm[0]].pressed)b|=mm[1];}
 const lt=Math.round((g.buttons[6]?g.buttons[6].value:0)*255),rt=Math.round((g.buttons[7]?g.buttons[7].value:0)*255);
 const ax=i=>Math.round((g.axes[i]||0)*32767);
 fetch('/pad',{method:'POST',body:[b,lt,rt,ax(0),-ax(1),ax(2),-ax(3)].join(',')});break;}
 setTimeout(pollPad,100);}
pollPad();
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
        ("POST", "/vk") => {
            // body: "vk,down" — raw Windows virtual-key code
            if let Some(body) = req.split("\r\n\r\n").nth(1) {
                let mut it = body.trim().split(',');
                let vk: usize = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let down: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let mut s = shared.lock().unwrap();
                if vk < 256 {
                    if down != 0 { s.vk[vk] |= 0x80; } else { s.vk[vk] &= 0x7F; }
                    // keep the legacy 6-bit mask in sync for SimorghGetKeys/Pong
                    let bit = match vk { 0x25=>1,0x27=>2,0x26=>4,0x28=>8,0x20=>16,0x1B=>32,_=>0 };
                    if bit != 0 { if down != 0 { s.keys |= bit; } else { s.keys &= !bit; } }
                    s.input_seq += 1;
                }
            }
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        ("POST", "/mouse") => {
            // body: "x,y,buttons"
            if let Some(body) = req.split("\r\n\r\n").nth(1) {
                let mut it = body.trim().split(',');
                let x: i32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let y: i32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let b: u32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut s = shared.lock().unwrap();
                s.mouse_x = x; s.mouse_y = y; s.mouse_buttons = b; s.input_seq += 1;
            }
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        ("POST", "/wheel") => {
            if let Some(body) = req.split("\r\n\r\n").nth(1) {
                let d: i32 = body.trim().parse().unwrap_or(0);
                let mut s = shared.lock().unwrap();
                s.wheel += d; s.input_seq += 1;
            }
            ("200 OK", "text/plain", b"ok".to_vec())
        }
        ("POST", "/pad") => {
            // body: "buttons,lt,rt,lx,ly,rx,ry"
            if let Some(body) = req.split("\r\n\r\n").nth(1) {
                let v: Vec<i32> = body.trim().split(',').map(|x| x.parse().unwrap_or(0)).collect();
                if v.len() >= 7 {
                    let mut s = shared.lock().unwrap();
                    s.pad_buttons = v[0] as u32; s.pad_lt = v[1] as u32; s.pad_rt = v[2] as u32;
                    s.pad_lx = v[3]; s.pad_ly = v[4]; s.pad_rx = v[5]; s.pad_ry = v[6];
                    s.pad_connected = true; s.input_seq += 1;
                }
            }
            ("200 OK", "text/plain", b"ok".to_vec())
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
