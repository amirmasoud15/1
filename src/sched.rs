//! Guest threads + synchronization objects.
//!
//! Model: cooperative green threads inside ONE interpreter/JIT instance.
//! Each guest thread owns a register context (GPRs, RIP, flags, XMM, x87),
//! a stack, a TEB and TLS slots; guest memory is shared by construction.
//! A scheduler switches contexts at blocking Win32 calls (WaitFor*, Sleep,
//! EnterCriticalSection, GetMessage) and at a step-quantum for fairness.
//! This is deterministic, lock-free on the host, and faithful to Win32
//! *semantics* (auto-reset events, mutex ownership/recursion, semaphore
//! counts, critical-section recursion) without host parallelism.
//!
//! Blocking protocol: a thunk that must block sets the current thread's
//! `wait` + state=Blocked; the dispatcher then calls `schedule()`. When the
//! wait condition becomes true, `try_wake` writes the final result into the
//! saved RAX and marks the thread Ready — so the guest sees the correct
//! return value as if the call had simply taken a long time.

use crate::cpu::{Cpu, RAX, RSP, RCX, RDX};
use crate::win32::{THUNK_BASE, THUNK_BASE32, THUNK_STRIDE, TH_THREAD_EXIT};
use std::collections::HashMap;

pub const WAIT_OBJECT_0: u64 = 0;
pub const WAIT_ABANDONED: u64 = 0x80;
pub const WAIT_TIMEOUT: u64 = 0x102;
pub const WAIT_FAILED: u64 = 0xFFFF_FFFF;
pub const INFINITE: u32 = 0xFFFF_FFFF;
pub const STILL_ACTIVE: u32 = 259;

#[derive(Clone, Copy, PartialEq)]
pub enum ThreadState { Ready, Running, Blocked, Suspended, Dead }

#[derive(Clone)]
pub enum WaitKind {
    None,
    Sleep { deadline: u64 },
    Objects { handles: Vec<u64>, all: bool, deadline: u64 },
    CritSec { addr: u64 },
    Msg { ptr: u64, hwnd: u64, min: u32, max: u32 },
}

#[derive(Clone)]
pub enum SyncObj {
    Thread { tid: u32 },
    Event { manual: bool, signaled: bool },
    Mutex { owner: u32, count: u32 },
    Semaphore { count: i32, max: i32 },
}

#[derive(Clone)]
pub struct CritSec { pub owner: u32, pub recursion: u32 }

/// One image's TLS directory (stage 9): per-thread data blocks + callbacks.
#[derive(Clone)]
pub struct TlsModule {
    pub base: u64,
    pub data_rva: u32,
    pub data_size: u32,
    pub zero_fill: u32,
    pub index: u32,
    pub callbacks: Vec<u64>, // rebased VAs
}

#[derive(Clone)]
pub struct GuestThread {
    pub tid: u32,
    pub r: [u64; 16],
    pub rip: u64,
    pub flags: u64,
    pub xmm: [u128; 16],
    pub mxcsr: u32,
    pub fpu: crate::x87::X87,
    pub state: ThreadState,
    pub exit_code: u32,
    pub wait: WaitKind,
    pub tls: [u64; 64],
    pub teb: u64,
    pub stack_top: u64,
    pub last_error: u32,
}

/// Monotonic-ish wall clock in nanoseconds (matches QPC's time base).
pub fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos() as u64
}

fn thunk_addr(mode: u8, id: u32) -> u64 {
    let base = if mode == 32 { THUNK_BASE32 } else { THUNK_BASE };
    base + id as u64 * THUNK_STRIDE
}

impl Cpu {
    /// Create thread #0 from the live CPU state if no threads exist yet.
    pub fn ensure_main_thread(&mut self) {
        if !self.threads.is_empty() { return; }
        let teb = self.alloc_teb(1001, self.r[RSP], self.r[RSP].wrapping_sub(0x10_0000));
        let t = GuestThread {
            tid: 1001, r: self.r, rip: self.rip, flags: self.flags,
            xmm: self.xmm, mxcsr: self.mxcsr, fpu: self.fpu.clone(),
            state: ThreadState::Running, exit_code: 0, wait: WaitKind::None,
            tls: [0; 64], teb, stack_top: self.r[RSP], last_error: self.last_error,
        };
        self.threads.push(t);
        self.cur_thread = 0;
        self.set_seg_bases(teb);
    }

    fn set_seg_bases(&mut self, teb: u64) {
        if self.mode == 32 { self.fs_base = teb; } else { self.gs_base = teb; }
    }

    /// Allocate + initialize a TEB (and its TLS array) for a thread.
    fn alloc_teb(&mut self, tid: u32, stack_top: u64, stack_limit: u64) -> u64 {
        let teb = self.alloc_brk;
        self.mem.map(teb, 0x1000);
        // +0x800: TlsSlots mirror (TlsAlloc/SetValue). +0xA00: module TLS array
        // (ThreadLocalStoragePointer, __declspec(thread) via _tls_index).
        let tls = teb + 0xA00;
        self.alloc_brk = teb.wrapping_add(0x1000);
        let peb = self.peb_base;
        if self.mode == 32 {
            self.mem.w32(teb + 0x00, 0xFFFF_FFFF); // ExceptionList: empty chain
            self.mem.w32(teb + 0x04, stack_top as u32);
            self.mem.w32(teb + 0x08, stack_limit as u32);
            self.mem.w32(teb + 0x10, 0x1E00);      // FiberData / version
            self.mem.w32(teb + 0x18, teb as u32);  // Self
            self.mem.w32(teb + 0x20, 1000);        // UniqueProcess
            self.mem.w32(teb + 0x24, tid);         // UniqueThread
            self.mem.w32(teb + 0x2C, tls as u32);  // ThreadLocalStoragePointer
            self.mem.w32(teb + 0x30, peb as u32);  // ProcessEnvironmentBlock
            self.mem.w32(teb + 0x34, 0);           // LastErrorValue
        } else {
            self.mem.w64(teb + 0x00, 0);           // ExceptionList (x64: table SEH)
            self.mem.w64(teb + 0x08, stack_top);
            self.mem.w64(teb + 0x10, stack_limit);
            self.mem.w64(teb + 0x30, teb);         // Self
            self.mem.w64(teb + 0x40, 1000);
            self.mem.w64(teb + 0x48, tid as u64);
            self.mem.w64(teb + 0x58, tls);
            self.mem.w64(teb + 0x60, peb);
            self.mem.w32(teb + 0x68, 0);
        }
        teb
    }

    /// Initialize the PEB + main-thread TEB at process start.
    pub fn init_process(&mut self, image_base: u64) {
        let peb = 0x30_0000u64;
        self.mem.map(peb, 0x2000);
        self.peb_base = peb;
        self.image_base = image_base;
        // Command line as UTF-16, referenced by RTL_USER_PROCESS_PARAMETERS.
        let cmdline = self.alloc_brk;
        self.mem.map(cmdline, 0x1000);
        self.alloc_brk = cmdline.wrapping_add(0x1000);
        let text: Vec<u16> = "game.exe".encode_utf16().chain(std::iter::once(0)).collect();
        for (i, &c) in text.iter().enumerate() { self.mem.w16(cmdline + i as u64 * 2, c); }
        let bytes = (text.len() as u16 - 1) * 2;
        let params = peb + 0x1000;
        if self.mode == 32 {
            self.mem.w8(peb + 0x02, 0);            // BeingDebugged
            self.mem.w32(peb + 0x08, image_base as u32);
            self.mem.w32(peb + 0x10, params as u32); // ProcessParameters
            self.mem.w32(peb + 0x64, 4);           // NumberOfProcessors
            self.mem.w32(params + 0x08, 1);        // Flags
            // CommandLine UNICODE_STRING @ +0x48
            self.mem.w16(params + 0x48, bytes);
            self.mem.w16(params + 0x4A, bytes + 2);
            self.mem.w32(params + 0x4C, cmdline as u32);
            // ImagePathName UNICODE_STRING @ +0x40
            self.mem.w16(params + 0x40, bytes);
            self.mem.w16(params + 0x42, bytes + 2);
            self.mem.w32(params + 0x44, cmdline as u32);
        } else {
            self.mem.w8(peb + 0x02, 0);
            self.mem.w64(peb + 0x10, image_base);
            self.mem.w64(peb + 0x20, params);
            self.mem.w32(peb + 0xB8, 4);
            self.mem.w32(params + 0x08, 1);
            // CommandLine UNICODE_STRING @ +0x70
            self.mem.w16(params + 0x70, bytes);
            self.mem.w16(params + 0x72, bytes + 2);
            self.mem.w64(params + 0x78, cmdline);
            self.mem.w16(params + 0x60, bytes);
            self.mem.w16(params + 0x62, bytes + 2);
            self.mem.w64(params + 0x68, cmdline);
        }
        self.ensure_main_thread();
        // Every Windows process has ntdll + kernel32 mapped; seed their
        // handles so PEB.Ldr is never empty of system modules.
        let _ = self.builtin_handle("ntdll.dll");
        let _ = self.builtin_handle("kernel32.dll");
        crate::ldr::sync(self);
    }

    /// Spawn a guest thread. Returns (handle, tid).
    pub fn spawn_thread(&mut self, start: u64, param: u64, suspended: bool) -> (u64, u32) {
        self.ensure_main_thread();
        let tid = 1001 + self.threads.len() as u32;
        let stack_size: u64 = 0x10_0000; // 1 MiB
        let base = self.alloc_brk;
        self.mem.map(base, stack_size);
        let top = base.wrapping_add(stack_size);
        self.alloc_brk = top;
        let teb = self.alloc_teb(tid, top, base);
        // Per-thread TLS blocks for every image with a TLS directory, then
        // DLL_THREAD_ATTACH callbacks (run on the creating thread: our
        // scheduler starts the new thread directly at its entry point).
        let n = self.tls_modules.len();
        for k in 0..n { self.tls_alloc_block(teb, k); }
        for k in 0..n {
            let cbs = self.tls_modules[k].callbacks.clone();
            let mb = self.tls_modules[k].base;
            for cb in cbs { let _ = self.call_guest(cb, &[mb, 2, 0]); }
        }
        let sentinel = thunk_addr(self.mode, TH_THREAD_EXIT);
        let mut r = [0u64; 16];
        if self.mode == 32 {
            let sp = top.wrapping_sub(8) & 0xFFFF_FFFF;
            self.mem.w32(sp, sentinel as u32);     // return address -> ExitThread(RAX)
            self.mem.w32(sp.wrapping_add(4), param as u32); // stdcall arg
            r[RSP] = sp;
        } else {
            let sp = top.wrapping_sub(40);         // 8 ret + 32 shadow, 16-aligned entry
            self.mem.w64(sp, sentinel);
            r[RSP] = sp;
            r[RCX] = param;
            r[RDX] = 0;
        }
        let t = GuestThread {
            tid, r, rip: start, flags: 0x2, xmm: [0; 16], mxcsr: 0x1F80,
            fpu: crate::x87::X87::new(),
            state: if suspended { ThreadState::Suspended } else { ThreadState::Ready },
            exit_code: 0, wait: WaitKind::None, tls: [0; 64], teb,
            stack_top: top, last_error: 0,
        };
        self.threads.push(t);
        let h = self.next_handle;
        self.next_handle += 1;
        self.sync_objs.insert(h, SyncObj::Thread { tid });
        (h, tid)
    }

    pub fn save_cur(&mut self) {
        if self.threads.is_empty() { return; }
        let i = self.cur_thread;
        self.threads[i].r = self.r;
        self.threads[i].rip = self.rip;
        self.threads[i].flags = self.flags;
        self.threads[i].xmm = self.xmm;
        self.threads[i].mxcsr = self.mxcsr;
        self.threads[i].fpu = self.fpu.clone();
        self.threads[i].last_error = self.last_error;
    }

    pub fn load_cur(&mut self) {
        let i = self.cur_thread;
        let t = self.threads[i].clone();
        self.r = t.r; self.rip = t.rip; self.flags = t.flags;
        self.xmm = t.xmm; self.mxcsr = t.mxcsr; self.fpu = t.fpu;
        self.last_error = t.last_error;
        self.set_seg_bases(t.teb);
    }

    pub fn cur_tid(&mut self) -> u32 {
        self.ensure_main_thread();
        self.threads[self.cur_thread].tid
    }

    fn thread_idx_by_tid(&self, tid: u32) -> Option<usize> {
        self.threads.iter().position(|t| t.tid == tid)
    }

    /// Round-robin scheduler. Saves the current context, wakes any blocked
    /// thread whose condition holds, and resumes the next Ready thread.
    pub fn schedule(&mut self) -> bool {
        if self.threads.is_empty() || self.in_callback > 0 { return false; }
        let cur = self.cur_thread;
        self.save_cur();
        if self.threads[cur].state == ThreadState::Running {
            self.threads[cur].state = ThreadState::Ready;
        }
        let n = self.threads.len();
        for k in 0..n {
            let i = (cur + k) % n;
            if self.threads[i].state == ThreadState::Blocked { self.try_wake(i); }
        }
        let mut pick = usize::MAX;
        for k in 1..=n {
            let i = (cur + k) % n;
            if self.threads[i].state == ThreadState::Ready { pick = i; break; }
        }
        if pick == usize::MAX {
            // No runnable thread. If any wait is time-bounded (Sleep/timeout),
            // sleep the host until the nearest deadline and wake it — this
            // preserves single-threaded Sleep frame pacing.
            let mut guard = 0;
            // A GUI thread blocked in GetMessage with a live display is NOT a
            // deadlock: host keyboard/mouse/gamepad input can arrive at any
            // time. Poll for it periodically instead of terminating.
            let msg_poll = self.display.is_some()
                && self.threads.iter().any(|t| t.state == ThreadState::Blocked
                    && matches!(t.wait, WaitKind::Msg { .. }));
            while pick == usize::MAX && (guard < 10_000 || msg_poll) {
                guard += 1;
                let now = now_ns();
                let mut nearest = u64::MAX;
                for t in self.threads.iter() {
                    if t.state == ThreadState::Blocked {
                        let d = match t.wait.clone() {
                            WaitKind::Sleep { deadline } => deadline,
                            WaitKind::Objects { deadline, .. } => deadline,
                            WaitKind::Msg { .. } if self.display.is_some() => now + 16_000_000,
                            _ => u64::MAX,
                        };
                        if d < nearest { nearest = d; }
                    }
                }
                if nearest == u64::MAX { break; } // genuine deadlock
                let now = now_ns();
                if now < nearest {
                    let ms = ((nearest - now + 999_999) / 1_000_000).min(10).max(1);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                for k in 0..n {
                    let i = (cur + k) % n;
                    if self.threads[i].state == ThreadState::Blocked { self.try_wake(i); }
                }
                for k in 1..=n {
                    let i = (cur + k) % n;
                    if self.threads[i].state == ThreadState::Ready { pick = i; break; }
                }
            }
        }
        if pick == usize::MAX {
            let any_alive = self.threads.iter().any(|t| t.state != ThreadState::Dead);
            self.halted = true;
            if !any_alive {
                if self.exit_code.is_none() { self.exit_code = Some(self.threads[0].exit_code); }
            } else {
                self.exit_code = Some(0xC000_013A);
                self.warnings.push("all guest threads blocked (deadlock)".to_string());
            }
            return true;
        }
        if pick == cur {
            self.threads[cur].state = ThreadState::Running;
            return false;
        }
        self.cur_thread = pick;
        self.threads[pick].state = ThreadState::Running;
        self.load_cur();
        true
    }

    /// Called after a thunk dispatch: switch away if the thread blocked/died.
    pub fn maybe_schedule(&mut self) {
        if self.threads.is_empty() || self.in_callback > 0 { return; }
        if self.threads[self.cur_thread].state != ThreadState::Running {
            self.schedule();
        }
    }

    /// Preemption tick (every ~1024 steps / per JIT block). Cheap no-op when
    /// the process is single-threaded.
    pub fn sched_tick(&mut self) {
        if self.threads.len() <= 1 || self.in_callback > 0 { return; }
        if self.sched_quantum > 0 { self.sched_quantum -= 1; return; }
        self.sched_quantum = 4;
        self.schedule();
    }

    /// Try to satisfy a blocked thread's wait; on success mark it Ready and
    /// write the result into its saved RAX.
    fn try_wake(&mut self, i: usize) -> bool {
        let wait = self.threads[i].wait.clone();
        let tid = self.threads[i].tid;
        match wait {
            WaitKind::Sleep { deadline } => {
                if now_ns() >= deadline {
                    self.threads[i].r[RAX] = 0;
                    self.finish_wake(i); true
                } else { false }
            }
            WaitKind::Objects { handles, all, deadline } => {
                if let Some(res) = self.wait_try(&handles, all, tid) {
                    self.threads[i].r[RAX] = res;
                    self.finish_wake(i); true
                } else if deadline != u64::MAX && now_ns() >= deadline {
                    self.threads[i].r[RAX] = WAIT_TIMEOUT;
                    self.finish_wake(i); true
                } else { false }
            }
            WaitKind::CritSec { addr } => {
                if self.cs_try_acquire(addr, tid) { self.finish_wake(i); true } else { false }
            }
            WaitKind::Msg { ptr, hwnd, min, max } => {
                if let Some(res) = crate::window::msg_deliver(self, ptr, hwnd, min, max, true) {
                    self.threads[i].r[RAX] = res;
                    self.finish_wake(i); true
                } else { false }
            }
            WaitKind::None => false,
        }
    }

    fn finish_wake(&mut self, i: usize) {
        self.threads[i].wait = WaitKind::None;
        self.threads[i].state = ThreadState::Ready;
    }

    /// Public wrapper for PulseEvent-style immediate wake attempts.
    pub fn wake_thread_pub(&mut self, i: usize) -> bool { self.try_wake(i) }

    /// Synchronous wait satisfaction (also used for timeout=0 polls).
    /// Consumes the signaled object(s) exactly like the Windows kernel.
    pub fn wait_try(&mut self, handles: &[u64], all: bool, tid: u32) -> Option<u64> {
        if all {
            for &h in handles {
                if !self.sync_objs.contains_key(&h) { return Some(WAIT_FAILED); }
                if !self.obj_signaled(h) { return None; }
            }
            for &h in handles { self.obj_consume(h, tid); }
            Some(WAIT_OBJECT_0)
        } else {
            for (idx, &h) in handles.iter().enumerate() {
                if !self.sync_objs.contains_key(&h) { return Some(WAIT_FAILED); }
                if self.obj_signaled(h) {
                    self.obj_consume(h, tid);
                    return Some(idx as u64);
                }
            }
            None
        }
    }

    fn obj_signaled(&self, h: u64) -> bool {
        match self.sync_objs.get(&h) {
            Some(SyncObj::Event { signaled, .. }) => *signaled,
            Some(SyncObj::Mutex { owner, .. }) => {
                if *owner == 0 { true }
                else {
                    // Abandoned mutex: owner died holding it -> acquirable.
                    match self.thread_idx_by_tid(*owner) {
                        Some(i) => self.threads[i].state == ThreadState::Dead,
                        None => true,
                    }
                }
            }
            Some(SyncObj::Semaphore { count, .. }) => *count > 0,
            Some(SyncObj::Thread { tid }) => {
                match self.thread_idx_by_tid(*tid) {
                    Some(i) => self.threads[i].state == ThreadState::Dead,
                    None => true,
                }
            }
            None => false,
        }
    }

    fn obj_consume(&mut self, h: u64, tid: u32) {
        let obj = self.sync_objs.get_mut(&h);
        match obj {
            Some(SyncObj::Event { manual, signaled }) => { if !*manual { *signaled = false; } }
            Some(SyncObj::Mutex { owner, count }) => { *owner = tid; *count = 1; }
            Some(SyncObj::Semaphore { count, .. }) => { *count -= 1; }
            _ => {}
        }
    }

    /// Block the current thread on objects (called from WaitFor* thunks).
    pub fn block_on_objects(&mut self, handles: Vec<u64>, all: bool, timeout: u32) {
        let deadline = if timeout == INFINITE { u64::MAX }
                       else { now_ns().wrapping_add(timeout as u64 * 1_000_000) };
        self.ensure_main_thread();
        let i = self.cur_thread;
        self.threads[i].wait = WaitKind::Objects { handles, all, deadline };
        self.threads[i].state = ThreadState::Blocked;
    }

    pub fn cs_try_acquire(&mut self, addr: u64, tid: u32) -> bool {
        let cs = self.crit_secs.entry(addr).or_insert(CritSec { owner: 0, recursion: 0 });
        if cs.owner == 0 { cs.owner = tid; cs.recursion = 1; true }
        else if cs.owner == tid { cs.recursion += 1; true }
        else { false }
    }

    pub fn cs_release(&mut self, addr: u64, tid: u32) -> bool {
        if let Some(cs) = self.crit_secs.get_mut(&addr) {
            if cs.owner == tid && cs.recursion > 0 {
                cs.recursion -= 1;
                if cs.recursion == 0 { cs.owner = 0; }
                return true;
            }
        }
        false
    }

    /// Allocate one thread's TLS data block for tls_modules[k] and publish it
    /// in the thread's ThreadLocalStoragePointer array.
    fn tls_alloc_block(&mut self, teb: u64, k: usize) {
        let tm = self.tls_modules[k].clone();
        let size = (tm.data_size + tm.zero_fill) as u64;
        let block = if size > 0 {
            let p = self.alloc_brk;
            self.mem.map(p, (size + 0xFFF) & !0xFFF);
            self.alloc_brk = p + ((size + 0xFFF) & !0xFFF);
            let src = tm.base + tm.data_rva as u64;
            for i in 0..tm.data_size as u64 { self.mem.w8(p + i, self.mem.r8(src + i)); }
            p
        } else { 0 };
        let arr = teb + 0xA00;
        if self.mode == 32 { self.mem.w32(arr + tm.index as u64 * 4, block as u32); }
        else { self.mem.w64(arr + tm.index as u64 * 8, block); }
    }

    /// Register an image's TLS directory (stage 9): assign the module index,
    /// write it to the guest's _tls_index, allocate blocks for live threads,
    /// and run DLL_PROCESS_ATTACH callbacks.
    pub fn init_tls_module(&mut self, pe: &crate::pe::PeFile, base: u64) {
        if pe.tls_data_size == 0 && pe.tls_callbacks.is_empty() && pe.tls_index_rva == 0 {
            return;
        }
        self.ensure_main_thread();
        let index = self.next_tls_index;
        self.next_tls_index += 1;
        if pe.tls_index_rva != 0 { self.mem.w32(base + pe.tls_index_rva as u64, index); }
        let callbacks: Vec<u64> = pe.tls_callbacks.iter()
            .map(|&cb| base + cb.wrapping_sub(pe.image_base)).collect();
        self.tls_modules.push(TlsModule {
            base, data_rva: pe.tls_data_rva, data_size: pe.tls_data_size,
            zero_fill: pe.tls_zero_fill, index, callbacks: callbacks.clone(),
        });
        let tebs: Vec<u64> = self.threads.iter().map(|t| t.teb).collect();
        let k = self.tls_modules.len() - 1;
        for teb in tebs { self.tls_alloc_block(teb, k); }
        for cb in callbacks { let _ = self.call_guest(cb, &[base, 1 /*DLL_PROCESS_ATTACH*/, 0]); }
    }

    /// Run an image's TLS callbacks with the given reason (loader detach).
    pub fn tls_callbacks(&mut self, base: u64, reason: u64) {
        for tm in &self.tls_modules {
            if tm.base == base {
                for &cb in &tm.callbacks { let _ = self.call_guest(cb, &[base, reason, 0]); }
            }
        }
    }

    /// TLS mirror: keep the guest-visible array (FS:[0x2C] / GS:[0x58]) in sync.
    pub fn tls_set(&mut self, idx: u32, val: u64) {
        self.ensure_main_thread();
        let i = self.cur_thread;
        if idx >= 64 { return; }
        self.threads[i].tls[idx as usize] = val;
        let teb = self.threads[i].teb;
        let arr = teb + 0x800; // TlsSlots mirror
        if self.mode == 32 { self.mem.w32(arr + idx as u64 * 4, val as u32); }
        else { self.mem.w64(arr + idx as u64 * 8, val); }
    }

    pub fn tls_get(&mut self, idx: u32) -> u64 {
        self.ensure_main_thread();
        if idx >= 64 { return 0; }
        self.threads[self.cur_thread].tls[idx as usize]
    }

    pub fn thread_exit_code(&self, h: u64) -> Option<u32> {
        match self.sync_objs.get(&h) {
            Some(SyncObj::Thread { tid }) => {
                match self.thread_idx_by_tid(*tid) {
                    Some(i) => {
                        if self.threads[i].state == ThreadState::Dead { Some(self.threads[i].exit_code) }
                        else { Some(STILL_ACTIVE) }
                    }
                    None => Some(0),
                }
            }
            _ => None,
        }
    }

    pub fn resume_thread(&mut self, h: u64) -> bool {
        let tid = match self.sync_objs.get(&h) { Some(SyncObj::Thread { tid }) => *tid, _ => return false };
        match self.thread_idx_by_tid(tid) {
            Some(i) => {
                if self.threads[i].state == ThreadState::Suspended {
                    self.threads[i].state = ThreadState::Ready;
                }
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;
    use crate::win32::*;

    fn th(id: u32) -> u32 { (THUNK_BASE32 + id as u64 * THUNK_STRIDE) as u32 }

    /// x86 test CPU: code at 0x1000, stack top 0x9000, builtins registered.
    fn cpu32(code: &[u8]) -> Cpu {
        let mut c = Cpu::new(GuestMemory::new());
        c.mode = 32;
        register_builtins(&mut c);
        c.mem.write(0x1000, code);
        c.r[RSP] = 0x9000;
        c.rip = 0x1000;
        c.max_steps = 5_000_000;
        c
    }

    fn push(code: &mut Vec<u8>, v: u32) { code.push(0x68); code.extend_from_slice(&v.to_le_bytes()); }
    fn push_mem(code: &mut Vec<u8>, a: u32) { code.push(0xFF); code.push(0x35); code.extend_from_slice(&a.to_le_bytes()); }
    fn call(code: &mut Vec<u8>, id: u32) {
        let next = 0x1000 + code.len() as u32 + 5;
        let rel = th(id).wrapping_sub(next);
        code.push(0xE8); code.extend_from_slice(&rel.to_le_bytes());
    }
    fn mov_mem_imm(code: &mut Vec<u8>, a: u32, v: u32) {
        code.extend_from_slice(&[0xC7, 0x05]); code.extend_from_slice(&a.to_le_bytes());
        code.extend_from_slice(&v.to_le_bytes());
    }
    fn store_eax(code: &mut Vec<u8>, a: u32) { code.push(0xA3); code.extend_from_slice(&a.to_le_bytes()); }
    fn exit(code: &mut Vec<u8>) { push(code, 0); call(code, TH_EXITPROCESS); }

    #[test]
    fn create_thread_runs_and_wait_returns() {
        let mut code = Vec::new();
        push(&mut code, 0x7000);            // lpThreadId
        push(&mut code, 0);                 // flags
        push(&mut code, 0x1234);            // param
        push(&mut code, 0x2000);            // start
        push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);       // save handle
        push(&mut code, INFINITE);
        push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        store_eax(&mut code, 0x5004);       // wait result
        exit(&mut code);
        let mut c = cpu32(&code);
        // thread: eax = param*2 -> [0x5000]; return 7 via trampoline
        c.mem.write(0x2000, &[
            0x8B,0x44,0x24,0x04,             // mov eax,[esp+4]
            0x01,0xC0,                       // add eax,eax
            0xA3,0x00,0x50,0x00,0x00,        // mov [0x5000],eax
            0xB8,0x07,0x00,0x00,0x00,        // mov eax,7
            0xC3,                            // ret -> ExitThread(7)
        ]);
        c.run().unwrap();
        assert_eq!(c.exit_code, Some(0));
        assert_eq!(c.mem.r32(0x5000), 0x2468);
        assert_eq!(c.mem.r32(0x5004), WAIT_OBJECT_0 as u32);
        assert_eq!(c.mem.r32(0x7000), 1002);
        assert_eq!(c.thread_exit_code(c.mem.r32(0x7004) as u64), Some(7));
    }

    #[test]
    fn auto_event_wakes_blocked_thread() {
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATEEVENTA);   // auto-reset, unsignaled
        store_eax(&mut code, 0x7000);
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD); // let thread block
        push_mem(&mut code, 0x7000); call(&mut code, TH_SETEVENT);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        push_mem(&mut code, 0x5000); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        let mut t = Vec::new();
        push(&mut t, INFINITE); push_mem(&mut t, 0x7000);
        call_at(&mut t, TH_WAITFORSINGLEOBJECT, 0x2000);
        mov_mem_imm(&mut t, 0x5000, 0x42);
        t.extend_from_slice(&[0x31,0xC0,0xC3]); // xor eax,eax; ret
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.exit_code, Some(0x42));
    }

    /// call helper for code based at an arbitrary address.
    fn call_at(code: &mut Vec<u8>, id: u32, base: u32) {
        let next = base + code.len() as u32 + 5;
        let rel = th(id).wrapping_sub(next);
        code.push(0xE8); code.extend_from_slice(&rel.to_le_bytes());
    }

    #[test]
    fn critical_section_blocks_other_thread_until_leave() {
        let mut code = Vec::new();
        push(&mut code, 0x7100); call(&mut code, TH_INITCRITICALSECTION);
        push(&mut code, 0x7100); call(&mut code, TH_ENTERCRITICALSECTION);
        push(&mut code, 0x7100); call(&mut code, TH_ENTERCRITICALSECTION); // recursive
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD); // thread blocks on CS
        mov_mem_imm(&mut code, 0x5004, 0xAA); // marker: main released after switch
        push(&mut code, 0x7100); call(&mut code, TH_LEAVECRITICALSECTION);
        push(&mut code, 0x7100); call(&mut code, TH_LEAVECRITICALSECTION);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        exit(&mut code);
        let mut c = cpu32(&code);
        let mut t = Vec::new();
        push(&mut t, 0x7100); call_at(&mut t, TH_ENTERCRITICALSECTION, 0x2000);
        mov_mem_imm(&mut t, 0x5000, 0x43);
        push(&mut t, 0x7100); call_at(&mut t, TH_LEAVECRITICALSECTION, 0x2000);
        t.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 0x43);
        assert_eq!(c.mem.r32(0x5004), 0xAA);
        assert_eq!(c.exit_code, Some(0));
    }

    #[test]
    fn semaphore_limits_concurrency() {
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 1); push(&mut code, 1); push(&mut code, 0);
        call(&mut code, TH_CREATESEMAPHOREA); // initial 1, max 1
        store_eax(&mut code, 0x7000);
        // thread A @0x2000, thread B @0x2800
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0x700C); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2800); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7010);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7010);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        exit(&mut code);
        let mut c = cpu32(&code);
        // A: acquire, mark, release
        let mut a = Vec::new();
        push(&mut a, INFINITE); push_mem(&mut a, 0x7000);
        call_at(&mut a, TH_WAITFORSINGLEOBJECT, 0x2000);
        mov_mem_imm(&mut a, 0x5000, 1);
        push(&mut a, 0); push(&mut a, 1); push_mem(&mut a, 0x7000);
        call_at(&mut a, TH_RELEASESEMAPHORE, 0x2000);
        a.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &a);
        // B: acquire (must block until A releases), mark
        let mut b = Vec::new();
        push(&mut b, INFINITE); push_mem(&mut b, 0x7000);
        call_at(&mut b, TH_WAITFORSINGLEOBJECT, 0x2800);
        mov_mem_imm(&mut b, 0x5004, 1);
        b.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2800, &b);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 1);
        assert_eq!(c.mem.r32(0x5004), 1);
        assert_eq!(c.exit_code, Some(0));
    }

    #[test]
    fn tls_is_per_thread() {
        let mut code = Vec::new();
        call(&mut code, TH_TLSALLOC);
        store_eax(&mut code, 0x7000);       // idx
        push(&mut code, 111); push_mem(&mut code, 0x7000);
        call(&mut code, TH_TLSSETVALUE);
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        push_mem(&mut code, 0x7000); call(&mut code, TH_TLSGETVALUE);
        store_eax(&mut code, 0x5000);
        exit(&mut code);
        let mut c = cpu32(&code);
        let mut t = Vec::new();
        push(&mut t, 222); push_mem(&mut t, 0x7000);
        call_at(&mut t, TH_TLSSETVALUE, 0x2000);
        push_mem(&mut t, 0x7000); call_at(&mut t, TH_TLSGETVALUE, 0x2000);
        store_eax(&mut t, 0x5004);
        t.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 111);
        assert_eq!(c.mem.r32(0x5004), 222);
    }

    #[test]
    fn interlocked_increment_two_threads_exact() {
        let mut code = Vec::new();
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0x700C); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7010);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7010);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        push_mem(&mut code, 0x6000); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        // 500x InterlockedIncrement([0x6000])
        let mut t = Vec::new();
        t.extend_from_slice(&[0xB9,0xF4,0x01,0x00,0x00]); // mov ecx,500
        let loop_start = t.len();
        push(&mut t, 0x6000); call_at(&mut t, TH_INTERLOCKEDINCREMENT, 0x2000);
        t.extend_from_slice(&[0x49]);                    // dec ecx
        let jnz_pos = t.len();
        t.extend_from_slice(&[0x75, 0x00]);              // jnz loop_start (patched)
        let rel = (loop_start as i32 - (jnz_pos as i32 + 2)) as i8 as u8;
        t[jnz_pos + 1] = rel;
        t.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x6000), 1000);
        assert_eq!(c.exit_code, Some(1000));
    }

    #[test]
    fn suspended_thread_resumes() {
        let mut code = Vec::new();
        push(&mut code, 0x7008); push(&mut code, 4); push(&mut code, 0); // CREATE_SUSPENDED
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD);
        mov_mem_imm(&mut code, 0x5004, 0x99); // marker before resume
        push_mem(&mut code, 0x7004); call(&mut code, TH_RESUMETHREAD);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        exit(&mut code);
        let mut c = cpu32(&code);
        let mut t = Vec::new();
        mov_mem_imm(&mut t, 0x5000, 1);
        t.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 1);
        assert_eq!(c.mem.r32(0x5004), 0x99);
    }

    #[test]
    fn wait_timeout_zero_polls() {
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATEEVENTA);       // eax = event handle (unsignaled)
        push(&mut code, 0);                     // arg1: timeout = 0 (pushed first)
        code.push(0x50);                        // arg0: push eax (handle)
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        store_eax(&mut code, 0x5000);
        push(&mut code, 0); call(&mut code, TH_EXITPROCESS);
        let mut c = cpu32(&code);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), WAIT_TIMEOUT as u32);
    }

    #[test]
    fn wait_multiple_all_requires_every_object() {
        let mut code = Vec::new();
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 1); push(&mut code, 0);
        call(&mut code, TH_CREATEEVENTA);       // manual-reset e1
        store_eax(&mut code, 0x7200);
        push(&mut code, 0); push(&mut code, 0); push(&mut code, 1); push(&mut code, 0);
        call(&mut code, TH_CREATEEVENTA);       // manual-reset e2
        store_eax(&mut code, 0x7204);
        push(&mut code, 0x7008); push(&mut code, 0); push(&mut code, 0);
        push(&mut code, 0x2000); push(&mut code, 0); push(&mut code, 0);
        call(&mut code, TH_CREATETHREAD);
        store_eax(&mut code, 0x7004);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD); // thread blocks (neither set)
        push_mem(&mut code, 0x7200); call(&mut code, TH_SETEVENT);
        push(&mut code, 0); call(&mut code, TH_SWITCHTOTHREAD); // still blocked (e2 unset)
        mov_mem_imm(&mut code, 0x5004, 0xBB);
        push_mem(&mut code, 0x7204); call(&mut code, TH_SETEVENT);
        push(&mut code, INFINITE); push_mem(&mut code, 0x7004);
        call(&mut code, TH_WAITFORSINGLEOBJECT);
        exit(&mut code);
        let mut c = cpu32(&code);
        let mut t = Vec::new();
        push(&mut t, INFINITE);                 // timeout
        push(&mut t, 1);                        // bWaitAll
        push(&mut t, 0x7200);                   // lpHandles
        push(&mut t, 2);                        // nCount
        call_at(&mut t, TH_WAITFORMULTIPLEOBJECTS, 0x2000);
        mov_mem_imm(&mut t, 0x5000, 0x44);
        t.extend_from_slice(&[0x31,0xC0,0xC3]);
        c.mem.write(0x2000, &t);
        c.run().unwrap();
        assert_eq!(c.mem.r32(0x5000), 0x44);
        assert_eq!(c.mem.r32(0x5004), 0xBB);
    }
}
