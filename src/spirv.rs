//! SPIR-V subset interpreter (stage 17) — the shader half of the Vulkan path.
//!
//! Vulkan pipelines consume SPIR-V, so a Vulkan implementation that cannot run
//! a shader cannot draw anything. This module parses a SPIR-V module (types,
//! constants, decorations, structured control flow) and interprets the vertex
//! and fragment entry points: SSA arithmetic, composite/vector construction,
//! access chains into uniform buffers, matrix multiplies, texture sampling,
//! `OpPhi` with real predecessor tracking, branches, loops and `OpKill`.
//!
//! Values are flat word vectors tagged with their type id, which is how SPIR-V
//! itself models them; pointers are `(variable, byte offset)` pairs so the same
//! access-chain code serves both function-local storage and guest uniform
//! buffers decorated with explicit offsets.
//!
//! Compute entry points (stage 18) run with the same machinery: `LocalSize`
//! and the compute builtins are parsed, storage-buffer stores are buffered in
//! a per-invocation write log that the dispatcher flushes, and the integer
//! atomics (`OpAtomicIAdd` & co.) operate on that log. Invocations execute
//! sequentially to completion, so barriers are no-ops.
//!
//! Honest limits: 32-bit scalars only (no 64-bit or 16-bit types),
//! no images with write access, no subgroup ops, no function pointers, and
//! `OpExtInst` covers the common GLSL.std.450 math set. Anything unrecognised
//! leaves the destination undefined rather than guessing.

use crate::cpu::Cpu;
use crate::dxbc::{sample_surface, TexBind};
use std::collections::HashMap;

pub const SPV_MAGIC: u32 = 0x0723_0203;

// storage classes
const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const SC_OUTPUT: u32 = 3;
const SC_PRIVATE: u32 = 6;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;

// decorations
const DEC_BLOCK: u32 = 2;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
const DEC_BUILTIN: u32 = 11;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESC_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;

// builtins we understand
pub const BI_POSITION: u32 = 0;
pub const BI_POINT_SIZE: u32 = 1;
pub const BI_VERTEX_INDEX: u32 = 42;
pub const BI_INSTANCE_INDEX: u32 = 43;
pub const BI_FRAG_COORD: u32 = 15;
pub const BI_FRONT_FACING: u32 = 17;
pub const BI_NUM_WORKGROUPS: u32 = 24;
pub const BI_WORKGROUP_ID: u32 = 26;
pub const BI_LOCAL_INVOCATION_ID: u32 = 27;
pub const BI_GLOBAL_INVOCATION_ID: u32 = 28;
pub const BI_LOCAL_INVOCATION_INDEX: u32 = 29;

#[derive(Clone)]
pub struct Ty {
    pub op: u32,
    pub base: u32,
    pub count: u32,
    pub members: Vec<u32>,
    pub storage: u32,
    pub signed: bool,
}

#[derive(Clone)]
pub struct Val {
    pub ty: u32,
    pub w: Vec<u32>,
}

#[derive(Clone)]
pub struct Ins {
    pub op: u32,
    pub w: Vec<u32>,
}

#[derive(Clone)]
pub struct Func {
    pub id: u32,
    pub ret: u32,
    pub params: Vec<u32>,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone)]
pub struct Spv {
    pub types: HashMap<u32, Ty>,
    pub consts: HashMap<u32, Val>,
    pub ins: Vec<Ins>,
    pub labels: HashMap<u32, usize>,
    pub funcs: HashMap<u32, Func>,
    pub entry: u32,
    pub exec_model: u32,
    /// ExecutionMode LocalSize (compute group dimensions)
    pub local_size: [u32; 3],
    /// global variables: id -> (type id, storage class)
    pub vars: HashMap<u32, (u32, u32)>,
    pub loc: HashMap<u32, u32>,
    pub builtin: HashMap<u32, u32>,
    pub binding: HashMap<u32, u32>,
    pub desc_set: HashMap<u32, u32>,
    pub offsets: HashMap<(u32, u32), u32>,
    pub strides: HashMap<u32, u32>,
    pub mat_strides: HashMap<u32, u32>,
    pub block: HashMap<u32, bool>,
    pub ext_inst: HashMap<u32, bool>, // id -> is GLSL.std.450
    pub names: HashMap<u32, String>,
}

fn f(x: u32) -> f32 { f32::from_bits(x) }
fn b(x: f32) -> u32 { x.to_bits() }

impl Spv {
    pub fn parse(words: &[u32]) -> Option<Spv> {
        if words.len() < 5 || words[0] != SPV_MAGIC { return None; }
        let mut s = Spv {
            types: HashMap::new(), consts: HashMap::new(), ins: Vec::new(),
            labels: HashMap::new(), funcs: HashMap::new(), vars: HashMap::new(),
            entry: 0, exec_model: 0, local_size: [1, 1, 1],
            loc: HashMap::new(), builtin: HashMap::new(), binding: HashMap::new(),
            desc_set: HashMap::new(), offsets: HashMap::new(), strides: HashMap::new(),
            mat_strides: HashMap::new(), block: HashMap::new(), ext_inst: HashMap::new(),
            names: HashMap::new(),
        };
        let mut i = 5usize;
        let mut cur_func: Option<Func> = None;
        while i < words.len() {
            let wc = (words[i] >> 16) as usize;
            let op = words[i] & 0xFFFF;
            if wc == 0 || i + wc > words.len() { break; }
            let w: Vec<u32> = words[i + 1..i + wc].to_vec();
            match op {
                SPV_TYPEVOID | SPV_TYPEBOOL | SPV_TYPEINT | SPV_TYPEFLOAT | SPV_TYPEVECTOR
                | SPV_TYPEMATRIX | SPV_TYPEIMAGE | SPV_TYPESAMPLER | SPV_TYPESAMPLEDIMAGE
                | SPV_TYPEARRAY | SPV_TYPERUNTIMEARRAY | SPV_TYPESTRUCT | SPV_TYPEPOINTER
                | SPV_TYPEFUNCTION => {
                    let id = w[0];
                    let mut t = Ty { op, base: 0, count: 0, members: Vec::new(), storage: 0, signed: false };
                    match op {
                        SPV_TYPEINT => { t.count = if w.len() > 1 { w[1] } else { 32 }; t.signed = w.get(2).copied().unwrap_or(0) != 0; }
                        SPV_TYPEFLOAT => { t.count = if w.len() > 1 { w[1] } else { 32 }; }
                        SPV_TYPEVECTOR => { t.base = w[1]; t.count = w[2]; }
                        SPV_TYPEMATRIX => { t.base = w[1]; t.count = w[2]; }
                        SPV_TYPEARRAY => { t.base = w[1]; t.count = s.consts.get(&w[2]).and_then(|v| v.w.first().copied()).unwrap_or(0); }
                        SPV_TYPERUNTIMEARRAY => { t.base = w[1]; t.count = 0; }
                        SPV_TYPESTRUCT => { t.members = w[1..].to_vec(); }
                        SPV_TYPEPOINTER => { t.storage = w[1]; t.base = w[2]; }
                        SPV_TYPESAMPLEDIMAGE => { t.base = w[1]; }
                        SPV_TYPEFUNCTION => { t.base = w[1]; t.members = w[2..].to_vec(); }
                        _ => {}
                    }
                    s.types.insert(id, t);
                }
                SPV_CONSTANT | SPV_CONSTANTTRUE | SPV_CONSTANTFALSE | SPV_CONSTANTNULL => {
                    let ty = w[0]; let id = w[1];
                    let v = match op {
                        SPV_CONSTANT => Val { ty, w: w[2..].to_vec() },
                        SPV_CONSTANTTRUE => Val { ty, w: vec![1] },
                        SPV_CONSTANTFALSE => Val { ty, w: vec![0] },
                        _ => Val { ty, w: vec![0] },
                    };
                    s.consts.insert(id, v);
                }
                SPV_CONSTANTCOMPOSITE => {
                    let ty = w[0]; let id = w[1];
                    let mut v = Vec::new();
                    for &cid in &w[2..] {
                        if let Some(c) = s.consts.get(&cid) { v.extend_from_slice(&c.w); }
                        else { v.push(0); }
                    }
                    s.consts.insert(id, Val { ty, w: v });
                }
                SPV_ENTRYPOINT => {
                    s.exec_model = w[0];
                    s.entry = w[1];
                }
                SPV_EXECUTIONMODE => {
                    // 17 = LocalSize(x, y, z)
                    if w.get(1) == Some(&17) {
                        for k in 0..3usize {
                            if let Some(&v) = w.get(2 + k) { s.local_size[k] = v.max(1); }
                        }
                    }
                }
                SPV_VARIABLE => {
                    // only global variables appear outside a function body
                    if cur_func.is_none() { s.vars.insert(w[1], (w[0], w[2])); }
                }
                SPV_DECORATE => {
                    let target = w[0]; let dec = w[1];
                    match dec {
                        DEC_LOCATION => { if let Some(&v) = w.get(2) { s.loc.insert(target, v); } }
                        DEC_BUILTIN => { if let Some(&v) = w.get(2) { s.builtin.insert(target, v); } }
                        DEC_BINDING => { if let Some(&v) = w.get(2) { s.binding.insert(target, v); } }
                        DEC_DESC_SET => { if let Some(&v) = w.get(2) { s.desc_set.insert(target, v); } }
                        DEC_ARRAY_STRIDE => { if let Some(&v) = w.get(2) { s.strides.insert(target, v); } }
                        DEC_MATRIX_STRIDE => { if let Some(&v) = w.get(2) { s.mat_strides.insert(target, v); } }
                        DEC_BLOCK => { s.block.insert(target, true); }
                        _ => {}
                    }
                }
                SPV_MEMBERDECORATE => {
                    let ty = w[0]; let member = w[1]; let dec = w[2];
                    if dec == DEC_OFFSET { if let Some(&v) = w.get(3) { s.offsets.insert((ty, member), v); } }
                    else if dec == DEC_MATRIX_STRIDE { if let Some(&v) = w.get(3) { s.mat_strides.insert(ty, v); } }
                }
                SPV_EXTINSTIMPORT => {
                    let id = w[0];
                    let mut name = Vec::new();
                    for &word in &w[1..] {
                        for k in 0..4 { let c = ((word >> (k * 8)) & 0xFF) as u8; if c == 0 { break; } name.push(c); }
                    }
                    let nm = String::from_utf8_lossy(&name).into_owned();
                    s.ext_inst.insert(id, nm.starts_with("GLSL.std.450"));
                }
                SPV_NAME => {
                    let id = w[0];
                    let mut name = Vec::new();
                    for &word in &w[1..] {
                        for k in 0..4 { let c = ((word >> (k * 8)) & 0xFF) as u8; if c == 0 { break; } name.push(c); }
                    }
                    s.names.insert(id, String::from_utf8_lossy(&name).into_owned());
                }
                _ => {}
            }
            let idx = s.ins.len();
            if op == SPV_LABEL { s.labels.insert(w[0], idx); }
            if op == SPV_FUNCTION {
                cur_func = Some(Func { id: w[1], ret: w[0], params: Vec::new(), start: idx, end: idx });
            } else if op == SPV_FUNCTIONPARAMETER {
                if let Some(ff) = cur_func.as_mut() { ff.params.push(w[1]); }
            } else if op == SPV_FUNCTIONEND {
                if let Some(mut ff) = cur_func.take() { ff.end = idx; s.funcs.insert(ff.id, ff); }
            }
            s.ins.push(Ins { op, w });
            i += wc;
        }
        if s.entry == 0 || !s.funcs.contains_key(&s.entry) { return None; }
        // array lengths may reference constants emitted after the type
        let ids: Vec<u32> = s.types.keys().copied().collect();
        for id in ids {
            let (op, base, cnt) = match s.types.get(&id) { Some(t) => (t.op, t.base, t.count), None => continue };
            let _ = base;
            if op == SPV_TYPEARRAY && cnt == 0 {
                for ins in &s.ins {
                    if ins.op == SPV_TYPEARRAY && ins.w.first().copied() == Some(id) {
                        if let Some(&cid) = ins.w.get(2) {
                            if let Some(cv) = s.consts.get(&cid) {
                                if let Some(&n) = cv.w.first() {
                                    if let Some(t) = s.types.get_mut(&id) { t.count = n; }
                                }
                            }
                        }
                    }
                }
            }
        }
        Some(s)
    }

    /// Size of a type in 32-bit words.
    pub fn words_of(&self, ty: u32) -> u32 {
        match self.types.get(&ty) {
            None => 1,
            Some(t) => match t.op {
                SPV_TYPEVECTOR => t.count.max(1),
                SPV_TYPEMATRIX => {
                    let col = self.words_of(t.base).max(1);
                    col * t.count.max(1)
                }
                SPV_TYPEARRAY | SPV_TYPERUNTIMEARRAY => {
                    let stride = self.strides.get(&ty).copied().unwrap_or(self.words_of(t.base) * 4);
                    let n = if t.count == 0 { 1 } else { t.count };
                    (stride / 4).max(1) * n
                }
                SPV_TYPESTRUCT => {
                    let mut end = 0u32;
                    for (i, &m) in t.members.iter().enumerate() {
                        let off = self.offsets.get(&(ty, i as u32)).copied().unwrap_or(end);
                        let sz = self.words_of(m) * 4;
                        if off + sz > end { end = off + sz; }
                    }
                    (end + 3) / 4
                }
                SPV_TYPEPOINTER => 2,
                _ => 1,
            },
        }
    }

    fn byte_size(&self, ty: u32) -> u32 { self.words_of(ty) * 4 }

    /// Byte offset of one access-chain step inside `ty`.
    fn step_offset(&self, ty: u32, index: u32) -> (u32, u32) {
        match self.types.get(&ty) {
            None => (index * 4, 0),
            Some(t) => match t.op {
                SPV_TYPESTRUCT => {
                    let mi = index as usize;
                    let m = t.members.get(mi).copied().unwrap_or(0);
                    let mut packed = 0u32;
                    for k in 0..mi { packed += self.byte_size(t.members.get(k).copied().unwrap_or(0)); }
                    let off = self.offsets.get(&(ty, index)).copied().unwrap_or(packed);
                    (off, m)
                }
                SPV_TYPEARRAY | SPV_TYPERUNTIMEARRAY => {
                    let stride = self.strides.get(&ty).copied().unwrap_or(self.byte_size(t.base));
                    (index * stride.max(4), t.base)
                }
                SPV_TYPEMATRIX => {
                    let stride = self.mat_strides.get(&ty).copied().unwrap_or(self.byte_size(t.base));
                    (index * stride.max(4), t.base)
                }
                SPV_TYPEVECTOR => (index * 4, t.base),
                _ => (index * 4, t.base),
            },
        }
    }
}

/// Resource bindings for one draw, keyed by (descriptor set, binding).
pub struct SpvBindings<'a> {
    pub buffers: &'a [((u32, u32), u64)],
    pub images: &'a [((u32, u32), Option<TexBind>)],
    pub push: u64,
}

/// Shader inputs: vertex attributes / interpolated varyings by Location, plus
/// system values by BuiltIn id.
pub struct SpvInputs {
    pub loc: Vec<(u32, [u32; 4])>,
    pub builtin: Vec<(u32, [u32; 4])>,
    pub vertex_id: u32,
    pub instance_id: u32,
}

pub struct SpvOutputs {
    pub loc: Vec<(u32, Vec<u32>)>,
    pub position: Option<[f32; 4]>,
    pub point_size: f32,
    pub killed: bool,
}

pub struct SpvVm<'a> {
    pub cpu: &'a Cpu,
    pub spv: &'a Spv,
    vals: HashMap<u32, Val>,
    store: HashMap<u32, Vec<u32>>,
    ext: HashMap<u32, u64>,
    steps: u64,
    pub killed: bool,
    budget_hit: bool,
    /// writes aimed at read-only external storage (uniform / push constant)
    pub dropped_writes: u64,
    /// compute mode: storage-buffer stores are buffered here and flushed by
    /// the dispatcher after the invocation finishes
    pub compute: bool,
    pub writes: Vec<(u64, u32)>,
}

impl<'a> SpvVm<'a> {
    pub fn new(cpu: &'a Cpu, spv: &'a Spv, bd: &SpvBindings, inp: &SpvInputs) -> SpvVm<'a> {
        let mut vm = SpvVm { cpu, spv, vals: HashMap::new(), store: HashMap::new(),
                             ext: HashMap::new(), steps: 0, killed: false,
                             budget_hit: false, dropped_writes: 0,
                             compute: false, writes: Vec::new() };
        for (id, v) in &spv.consts { vm.vals.insert(*id, v.clone()); }
        for (&id, &(ty, sc)) in &spv.vars {
            let n = spv.words_of(spv.types.get(&ty).map(|t| t.base).unwrap_or(ty)).max(1) as usize;
            let n = n.min(65536);
            match sc {
                SC_INPUT => {
                    let mut data = vec![0u32; n];
                    if let Some(&bi) = spv.builtin.get(&id) {
                        let v = match bi {
                            BI_VERTEX_INDEX => [inp.vertex_id, 0, 0, 0],
                            BI_INSTANCE_INDEX => [inp.instance_id, 0, 0, 0],
                            _ => {
                                let mut a = [0u32; 4];
                                for &(k, val) in &inp.builtin { if k == bi { a = val; } }
                                a
                            }
                        };
                        for k in 0..n.min(4) { data[k] = v[k]; }
                    } else if let Some(&l) = spv.loc.get(&id) {
                        for &(k, val) in &inp.loc {
                            if k == l { for j in 0..n.min(4) { data[j] = val[j]; } }
                        }
                    }
                    vm.store.insert(id, data);
                }
                SC_UNIFORM | SC_UNIFORM_CONSTANT | SC_STORAGE_BUFFER => {
                    let set = spv.desc_set.get(&id).copied().unwrap_or(0);
                    let bin = spv.binding.get(&id).copied().unwrap_or(0);
                    let mut addr = 0u64;
                    for &((s2, b2), a) in bd.buffers { if s2 == set && b2 == bin { addr = a; } }
                    if addr != 0 { vm.ext.insert(id, addr); }
                    vm.store.insert(id, vec![0u32; n]);
                }
                SC_PUSH_CONSTANT => {
                    if bd.push != 0 { vm.ext.insert(id, bd.push); }
                    vm.store.insert(id, vec![0u32; n]);
                }
                _ => { vm.store.insert(id, vec![0u32; n]); }
            }
            // a global variable's SSA value is the pointer itself
            vm.vals.insert(id, Val { ty, w: vec![id, 0] });
        }
        vm
    }

    fn val(&self, id: u32) -> Val {
        self.vals.get(&id).cloned().unwrap_or(Val { ty: 0, w: vec![0] })
    }

    fn word(&self, id: u32) -> u32 { self.val(id).w.first().copied().unwrap_or(0) }

    fn ptr(&self, id: u32) -> (u32, u32) {
        let v = self.val(id);
        (v.w.first().copied().unwrap_or(0), v.w.get(1).copied().unwrap_or(0))
    }

    fn read_words(&self, var: u32, off: u32, n: usize) -> Vec<u32> {
        if let Some(&base) = self.ext.get(&var) {
            (0..n).map(|k| {
                let a = base + off as u64 + (k as u64) * 4;
                if self.compute {
                    for &(wa, wv) in self.writes.iter().rev() { if wa == a { return wv; } }
                }
                self.cpu.mem.r32(a)
            }).collect()
        } else {
            let s = self.store.get(&var);
            (0..n).map(|k| s.and_then(|v| v.get((off / 4) as usize + k)).copied().unwrap_or(0)).collect()
        }
    }

    fn write_words(&mut self, var: u32, off: u32, data: &[u32]) {
        if let Some(&base) = self.ext.get(&var) {
            if self.compute {
                // storage buffers are writable: buffer the stores so the
                // dispatcher can flush them through &mut guest memory
                for (k, &v) in data.iter().enumerate() {
                    if self.writes.len() >= 262_144 { self.dropped_writes += 1; continue; }
                    self.writes.push((base + off as u64 + (k as u64) * 4, v));
                }
                return;
            }
            // Uniform and push-constant blocks are read-only in this subset;
            // a shader store to one is counted and dropped rather than
            // silently corrupting guest memory through a shared reference.
            self.dropped_writes += data.len() as u64;
            return;
        }
        let n = (off / 4) as usize + data.len();
        let s = self.store.entry(var).or_insert_with(Vec::new);
        if s.len() < n { s.resize(n, 0); }
        for (k, &v) in data.iter().enumerate() { s[(off / 4) as usize + k] = v; }
    }

    fn load(&self, ptr_id: u32, ty: u32) -> Val {
        let (var, off) = self.ptr(ptr_id);
        let n = self.spv.words_of(ty).max(1) as usize;
        Val { ty, w: self.read_words(var, off, n.min(4096)) }
    }

    /// One SPIR-V atomic on a (variable, offset) pointer. The read-modify-write
    /// goes through the same buffered log as ordinary stores, so sequential
    /// invocations observe each other's results after the dispatcher flushes.
    fn atomic_op(&mut self, op: u32, w: &[u32]) {
        // (pointer index, value index, result-id index, result-type index);
        // 99 marks "absent"
        let (pi, vi, ii, ti) = match op {
            SPV_ATOMICSTORE => (0usize, 3usize, 99usize, 99usize),
            SPV_ATOMICLOAD | SPV_ATOMICIINCREMENT | SPV_ATOMICIDECREMENT => (2, 99, 1, 0),
            SPV_ATOMICCOMPAREEXCHANGE | SPV_ATOMICCOMPAREEXCHANGEWEAK => (2, 6, 1, 0),
            _ => (2, 5, 1, 0),
        };
        let p = match w.get(pi) { Some(&p) => p, None => return };
        let (var, off) = self.ptr(p);
        let old = self.read_words(var, off, 1).first().copied().unwrap_or(0);
        let val = if vi != 99 { self.word(w.get(vi).copied().unwrap_or(0)) } else { 0 };
        let new = match op {
            SPV_ATOMICLOAD => old,
            SPV_ATOMICSTORE | SPV_ATOMICEXCHANGE => val,
            SPV_ATOMICIINCREMENT => (old as i32).wrapping_add(1) as u32,
            SPV_ATOMICIDECREMENT => (old as i32).wrapping_sub(1) as u32,
            SPV_ATOMICIADD => (old as i32).wrapping_add(val as i32) as u32,
            SPV_ATOMICISUB => (old as i32).wrapping_sub(val as i32) as u32,
            SPV_ATOMICS_MIN => (old as i32).min(val as i32) as u32,
            SPV_ATOMICU_MIN => old.min(val),
            SPV_ATOMICS_MAX => (old as i32).max(val as i32) as u32,
            SPV_ATOMICU_MAX => old.max(val),
            SPV_ATOMICAND => old & val,
            SPV_ATOMICOR => old | val,
            SPV_ATOMICXOR => old ^ val,
            SPV_ATOMICCOMPAREEXCHANGE | SPV_ATOMICCOMPAREEXCHANGEWEAK => {
                let cmp = self.word(w.get(7).copied().unwrap_or(0));
                if old == cmp { val } else { old }
            }
            _ => old,
        };
        if op != SPV_ATOMICLOAD { self.write_words(var, off, &[new]); }
        if ii != 99 {
            let ty = w.get(ti).copied().unwrap_or(0);
            let id = w.get(ii).copied().unwrap_or(0);
            self.vals.insert(id, Val { ty, w: vec![old] });
        }
    }

    /// Run the entry point. Returns false when the step budget was exhausted.
    pub fn run(&mut self, bd: &SpvBindings) -> bool {
        let entry = self.spv.entry;
        self.exec_fn(entry, &[], bd);
        !self.budget_hit
    }

    pub fn outputs(&self) -> SpvOutputs {
        let mut out = SpvOutputs { loc: Vec::new(), position: None, point_size: 1.0, killed: self.killed };
        for (&id, &(ty, sc)) in &self.spv.vars {
            if sc != SC_OUTPUT { continue; }
            let base = self.spv.types.get(&ty).map(|t| t.base).unwrap_or(ty);
            let n = self.spv.words_of(base).max(1) as usize;
            let data = self.read_words(id, 0, n.min(16));
            if let Some(&bi) = self.spv.builtin.get(&id) {
                if bi == BI_POSITION {
                    let mut p = [0f32; 4];
                    for k in 0..4 { p[k] = f(data.get(k).copied().unwrap_or(0)); }
                    out.position = Some(p);
                } else if bi == BI_POINT_SIZE {
                    out.point_size = f(data.first().copied().unwrap_or(0));
                }
                continue;
            }
            if let Some(&l) = self.spv.loc.get(&id) { out.loc.push((l, data)); }
        }
        out.loc.sort_by_key(|&(l, _)| l);
        out
    }

    fn exec_fn(&mut self, fid: u32, args: &[Val], bd: &SpvBindings) -> Option<Val> {
        let fnc = match self.spv.funcs.get(&fid) { Some(f) => f.clone(), None => return None };
        for (i, p) in fnc.params.iter().enumerate() {
            if let Some(a) = args.get(i) { self.vals.insert(*p, a.clone()); }
        }
        let mut pc = fnc.start + 1;
        let mut prev_label = 0u32;
        let mut cur_label = 0u32;
        let mut ret: Option<Val> = None;
        while pc < self.spv.ins.len() && pc <= fnc.end {
            self.steps += 1;
            if self.steps > 400_000 { self.budget_hit = true; return ret; }
            let ins = self.spv.ins[pc].clone();
            let w = &ins.w;
            match ins.op {
                SPV_FUNCTION | SPV_FUNCTIONPARAMETER | SPV_FUNCTIONEND => {
                    if ins.op == SPV_FUNCTIONEND { break; }
                    pc += 1; continue;
                }
                SPV_LABEL => { prev_label = cur_label; cur_label = w[0]; pc += 1; continue; }
                SPV_VARIABLE => {
                    let ty = w[0]; let id = w[1];
                    let base = self.spv.types.get(&ty).map(|t| t.base).unwrap_or(0);
                    let n = self.spv.words_of(base).max(1) as usize;
                    if !self.store.contains_key(&id) { self.store.insert(id, vec![0u32; n.min(65536)]); }
                    // initializer
                    if let Some(&init) = w.get(3) {
                        let v = self.val(init);
                        self.write_words(id, 0, &v.w);
                    }
                    self.vals.insert(id, Val { ty, w: vec![id, 0] });
                    pc += 1; continue;
                }
                SPV_LOAD => {
                    let ty = w[0]; let id = w[1]; let p = w[2];
                    let v = self.load(p, ty);
                    self.vals.insert(id, v);
                    pc += 1; continue;
                }
                SPV_STORE => {
                    let p = w[0]; let src = w[1];
                    let (var, off) = self.ptr(p);
                    let v = self.val(src);
                    self.write_words(var, off, &v.w);
                    pc += 1; continue;
                }
                SPV_CONTROLBARRIER | SPV_MEMORYBARRIER => { pc += 1; continue; }
                SPV_ATOMICLOAD | SPV_ATOMICSTORE | SPV_ATOMICEXCHANGE
                | SPV_ATOMICCOMPAREEXCHANGE | SPV_ATOMICCOMPAREEXCHANGEWEAK
                | SPV_ATOMICIINCREMENT | SPV_ATOMICIDECREMENT
                | SPV_ATOMICIADD | SPV_ATOMICISUB | SPV_ATOMICS_MIN | SPV_ATOMICU_MIN
                | SPV_ATOMICS_MAX | SPV_ATOMICU_MAX | SPV_ATOMICAND | SPV_ATOMICOR
                | SPV_ATOMICXOR => {
                    self.atomic_op(ins.op, w);
                    pc += 1; continue;
                }
                SPV_COPYMEMORY => {
                    let (dv, doff) = self.ptr(w[0]);
                    let (sv, soff) = self.ptr(w[1]);
                    let sty = self.val(w[1]).ty;
                    let base = self.spv.types.get(&sty).map(|t| t.base).unwrap_or(0);
                    let n = self.spv.words_of(base).max(1) as usize;
                    let data = self.read_words(sv, soff, n.min(4096));
                    self.write_words(dv, doff, &data);
                    pc += 1; continue;
                }
                SPV_ACCESSCHAIN | SPV_INBOUNDSACCESSCHAIN => {
                    let ty = w[0]; let id = w[1]; let base_ptr = w[2];
                    let (var, mut off) = self.ptr(base_ptr);
                    let mut cur_ty = self.val(base_ptr).ty;
                    cur_ty = self.spv.types.get(&cur_ty).map(|t| t.base).unwrap_or(cur_ty);
                    for &ix in &w[3..] {
                        let idx = self.word(ix);
                        let (delta, next) = self.spv.step_offset(cur_ty, idx);
                        off += delta;
                        cur_ty = next;
                    }
                    self.vals.insert(id, Val { ty, w: vec![var, off] });
                    pc += 1; continue;
                }
                SPV_COMPOSITECONSTRUCT => {
                    let ty = w[0]; let id = w[1];
                    let mut v = Vec::new();
                    for &cid in &w[2..] { v.extend_from_slice(&self.val(cid).w); }
                    self.vals.insert(id, Val { ty, w: v });
                    pc += 1; continue;
                }
                SPV_COMPOSITEEXTRACT => {
                    let ty = w[0]; let id = w[1]; let src = w[2];
                    let mut cur = self.val(src);
                    let mut cur_ty = cur.ty;
                    for &ix in &w[3..] {
                        let t = self.spv.types.get(&cur_ty).cloned();
                        match t {
                            Some(t) if t.op == SPV_TYPEMATRIX => {
                                let col = self.spv.words_of(t.base).max(1) as usize;
                                let start = (ix as usize) * col;
                                cur = Val { ty: t.base, w: cur.w.get(start..start + col).map(|s| s.to_vec()).unwrap_or_else(|| vec![0; col]) };
                                cur_ty = t.base;
                            }
                            Some(t) if t.op == SPV_TYPESTRUCT => {
                                let mi = ix as usize;
                                let m = t.members.get(mi).copied().unwrap_or(0);
                                let mut start = 0usize;
                                for k in 0..mi { start += self.spv.words_of(t.members.get(k).copied().unwrap_or(0)) as usize; }
                                let n = self.spv.words_of(m).max(1) as usize;
                                cur = Val { ty: m, w: cur.w.get(start..start + n).map(|s| s.to_vec()).unwrap_or_else(|| vec![0; n]) };
                                cur_ty = m;
                            }
                            Some(t) if t.op == SPV_TYPEARRAY => {
                                let n = self.spv.words_of(t.base).max(1) as usize;
                                let start = (ix as usize) * n;
                                cur = Val { ty: t.base, w: cur.w.get(start..start + n).map(|s| s.to_vec()).unwrap_or_else(|| vec![0; n]) };
                                cur_ty = t.base;
                            }
                            _ => {
                                cur = Val { ty: cur_ty, w: vec![cur.w.get(ix as usize).copied().unwrap_or(0)] };
                            }
                        }
                    }
                    self.vals.insert(id, Val { ty, w: cur.w });
                    pc += 1; continue;
                }
                SPV_COMPOSITEINSERT => {
                    let ty = w[0]; let id = w[1]; let obj = w[2]; let comp = w[3];
                    let mut v = self.val(comp);
                    let o = self.val(obj);
                    let mut idx = 0usize;
                    for &ix in &w[4..] { idx = idx * 4 + ix as usize; }
                    if v.w.len() <= idx { v.w.resize(idx + o.w.len(), 0); }
                    for (k, &x) in o.w.iter().enumerate() { if idx + k < v.w.len() { v.w[idx + k] = x; } }
                    self.vals.insert(id, Val { ty, w: v.w });
                    pc += 1; continue;
                }
                SPV_VECTORSHUFFLE => {
                    let ty = w[0]; let id = w[1];
                    let v1 = self.val(w[2]); let v2 = self.val(w[3]);
                    let mut out = Vec::new();
                    for &sel in &w[4..] {
                        let s = sel as usize;
                        let x = if s < v1.w.len() { v1.w[s] }
                                else if s >= 0xFFFF_FFFF { 0 }
                                else { v2.w.get(s - v1.w.len()).copied().unwrap_or(0) };
                        out.push(x);
                    }
                    self.vals.insert(id, Val { ty, w: out });
                    pc += 1; continue;
                }
                SPV_COPYOBJECT => { let v = self.val(w[2]); self.vals.insert(w[1], Val { ty: w[0], w: v.w }); pc += 1; continue; }
                SPV_TRANSPOSE => {
                    let ty = w[0]; let id = w[1]; let m = self.val(w[2]);
                    let mt = self.spv.types.get(&m.ty).cloned();
                    let mut out = Vec::new();
                    if let Some(t) = mt {
                        let cols = t.count as usize;
                        let rows = self.spv.words_of(t.base) as usize;
                        for r in 0..rows { for c in 0..cols { out.push(m.w.get(c * rows + r).copied().unwrap_or(0)); } }
                    }
                    self.vals.insert(id, Val { ty, w: out });
                    pc += 1; continue;
                }
                SPV_PHI => {
                    let ty = w[0]; let id = w[1];
                    let mut chosen = Val { ty, w: vec![0] };
                    let mut k = 2usize;
                    while k + 1 < w.len() {
                        if w[k + 1] == prev_label { chosen = self.val(w[k]); break; }
                        k += 2;
                    }
                    self.vals.insert(id, Val { ty, w: chosen.w });
                    pc += 1; continue;
                }
                SPV_BRANCH => {
                    if let Some(&t) = self.spv.labels.get(&w[0]) { pc = t; } else { pc += 1; }
                    continue;
                }
                SPV_BRANCHCONDITIONAL => {
                    let c = self.word(w[0]) != 0;
                    let target = if c { w[1] } else { w[2] };
                    if let Some(&t) = self.spv.labels.get(&target) { pc = t; } else { pc += 1; }
                    continue;
                }
                SPV_SWITCH => {
                    let v = self.word(w[0]);
                    let mut target = w[1];
                    let mut k = 2usize;
                    while k + 1 < w.len() { if w[k] == v { target = w[k + 1]; break; } k += 2; }
                    if let Some(&t) = self.spv.labels.get(&target) { pc = t; } else { pc += 1; }
                    continue;
                }
                SPV_SELECTIONMERGE | SPV_LOOPMERGE | SPV_LINE | SPV_NOP => { pc += 1; continue; }
                SPV_KILL => { self.killed = true; return ret; }
                SPV_RETURN => { return ret; }
                SPV_RETURNVALUE => { return Some(self.val(w[0])); }
                SPV_UNREACHABLE => { return ret; }
                SPV_FUNCTIONCALL => {
                    let ty = w[0]; let id = w[1]; let callee = w[2];
                    let mut args = Vec::new();
                    for &a in &w[3..] { args.push(self.val(a)); }
                    let saved_steps = self.steps;
                    let r = self.exec_fn(callee, &args, bd);
                    self.steps = saved_steps + 1;
                    self.vals.insert(id, r.unwrap_or(Val { ty, w: vec![0] }));
                    pc += 1; continue;
                }
                SPV_SAMPLEDIMAGE => {
                    let ty = w[0]; let id = w[1];
                    let img = self.ptr(w[2]).0;
                    let smp = self.ptr(w[3]).0;
                    self.vals.insert(id, Val { ty, w: vec![img, smp] });
                    pc += 1; continue;
                }
                SPV_IMAGESAMPLEIMPLICITLOD | SPV_IMAGESAMPLEEXPLICITLOD | SPV_IMAGEFETCH => {
                    let ty = w[0]; let id = w[1];
                    let si = self.val(w[2]);
                    let img = si.w.first().copied().unwrap_or(0);
                    let coord = self.val(w[3]);
                    let set = self.spv.desc_set.get(&img).copied().unwrap_or(0);
                    let bin = self.spv.binding.get(&img).copied().unwrap_or(0);
                    let mut res = vec![0u32, 0, 0, b(1.0)];
                    for entry in bd.images {
                        let ((s2, b2), tb) = entry;
                        if *s2 != set || *b2 != bin { continue; }
                        if let Some(t) = tb {
                            let u = f(coord.w.first().copied().unwrap_or(0));
                            let v = f(coord.w.get(1).copied().unwrap_or(0));
                            let px = if ins.op == SPV_IMAGEFETCH {
                                let x = (u as i32).max(0).min(t.surf.w as i32 - 1) as u32;
                                let y = (v as i32).max(0).min(t.surf.h as i32 - 1) as u32;
                                crate::gdi::read_px(&self.cpu.mem, t.surf.addr, t.surf.pitch, x, y,
                                                    t.surf.bpp, t.surf.masks, t.surf.palette)
                            } else {
                                sample_surface(self.cpu, &t.surf, u, v, t.filter, t.addr_u, t.addr_v, 0.0)
                            };
                            res = vec![b(((px >> 16) & 0xFF) as f32 / 255.0), b(((px >> 8) & 0xFF) as f32 / 255.0),
                                       b((px & 0xFF) as f32 / 255.0), b(((px >> 24) & 0xFF) as f32 / 255.0)];
                        }
                    }
                    self.vals.insert(id, Val { ty, w: res });
                    pc += 1; continue;
                }
                SPV_EXTINST => {
                    let ty = w[0]; let id = w[1]; let set = w[2]; let op = w[3];
                    let is_glsl = self.spv.ext_inst.get(&set).copied().unwrap_or(false);
                    let a = if w.len() > 4 { self.val(w[4]) } else { Val { ty, w: vec![0] } };
                    let bb = if w.len() > 5 { self.val(w[5]) } else { Val { ty, w: vec![0] } };
                    let cc = if w.len() > 6 { self.val(w[6]) } else { Val { ty, w: vec![0] } };
                    let mut out = a.w.clone();
                    if is_glsl {
                        let n = out.len();
                        match op {
                            1 => for k in 0..n { out[k] = b(f(a.w[k]).round()); },
                            3 => for k in 0..n { out[k] = b(f(a.w[k]).trunc()); },
                            4 => for k in 0..n { out[k] = b(f(a.w[k]).abs()); },
                            5 => for k in 0..n { out[k] = (a.w[k] as i32).wrapping_abs() as u32; },
                            6 => for k in 0..n { out[k] = b(f(a.w[k]).signum()); },
                            8 => for k in 0..n { out[k] = b(f(a.w[k]).floor()); },
                            9 => for k in 0..n { out[k] = b(f(a.w[k]).ceil()); },
                            10 => for k in 0..n { let x = f(a.w[k]); out[k] = b(x - x.floor()); },
                            11 => for k in 0..n { out[k] = b(f(a.w[k]) * 0.017453292); },
                            12 => for k in 0..n { out[k] = b(f(a.w[k]) * 57.29578); },
                            13 => for k in 0..n { out[k] = b(f(a.w[k]).sin()); },
                            14 => for k in 0..n { out[k] = b(f(a.w[k]).cos()); },
                            15 => for k in 0..n { out[k] = b(f(a.w[k]).tan()); },
                            16 => for k in 0..n { out[k] = b(f(a.w[k]).asin()); },
                            17 => for k in 0..n { out[k] = b(f(a.w[k]).acos()); },
                            18 => for k in 0..n { out[k] = b(f(a.w[k]).atan()); },
                            25 => for k in 0..n { out[k] = b(f(a.w[k]).atan2(f(bb.w.get(k).copied().unwrap_or(0)))); },
                            26 => for k in 0..n { out[k] = b(f(a.w[k]).powf(f(bb.w.get(k).copied().unwrap_or(0)))); },
                            27 => for k in 0..n { out[k] = b(f(a.w[k]).exp()); },
                            28 => for k in 0..n { out[k] = b(f(a.w[k]).ln()); },
                            29 => for k in 0..n { out[k] = b(2f32.powf(f(a.w[k]))); },
                            30 => for k in 0..n { out[k] = b(f(a.w[k]).log2()); },
                            31 => for k in 0..n { out[k] = b(f(a.w[k]).sqrt()); },
                            32 => for k in 0..n { out[k] = b(1.0 / f(a.w[k]).sqrt()); },
                            37 => for k in 0..n { let x = f(a.w[k]); let y = f(bb.w.get(k).copied().unwrap_or(0)); out[k] = b(if x < y { x } else { y }); },
                            38 => for k in 0..n { out[k] = a.w[k].min(bb.w.get(k).copied().unwrap_or(0)); },
                            39 => for k in 0..n { out[k] = (a.w[k] as i32).min(bb.w.get(k).copied().unwrap_or(0) as i32) as u32; },
                            40 => for k in 0..n { let x = f(a.w[k]); let y = f(bb.w.get(k).copied().unwrap_or(0)); out[k] = b(if x > y { x } else { y }); },
                            41 => for k in 0..n { out[k] = a.w[k].max(bb.w.get(k).copied().unwrap_or(0)); },
                            42 => for k in 0..n { out[k] = (a.w[k] as i32).max(bb.w.get(k).copied().unwrap_or(0) as i32) as u32; },
                            43 => for k in 0..n {
                                let x = f(a.w[k]); let lo = f(bb.w.get(k).copied().unwrap_or(0));
                                let hi = f(cc.w.get(k).copied().unwrap_or(0));
                                out[k] = b(if x < lo { lo } else if x > hi { hi } else { x });
                            }
                            46 => for k in 0..n {
                                let x = f(a.w[k]); let y = f(bb.w.get(k).copied().unwrap_or(0));
                                let t = f(cc.w.get(k).copied().unwrap_or(0));
                                out[k] = b(x + (y - x) * t);
                            }
                            48 => for k in 0..n { out[k] = b(if f(bb.w.get(k).copied().unwrap_or(0)) < f(a.w[k]) { 1.0 } else { 0.0 }); },
                            66 => { let mut s = 0f32; for k in 0..n { let x = f(a.w[k]); s += x * x; } out = vec![b(s.sqrt())]; }
                            67 => { let mut s = 0f32; for k in 0..n { let x = f(a.w[k]) - f(bb.w.get(k).copied().unwrap_or(0)); s += x * x; } out = vec![b(s.sqrt())]; }
                            68 => {
                                let x = [f(a.w[0]), f(*a.w.get(1).unwrap_or(&0)), f(*a.w.get(2).unwrap_or(&0))];
                                let y = [f(*bb.w.get(0).unwrap_or(&0)), f(*bb.w.get(1).unwrap_or(&0)), f(*bb.w.get(2).unwrap_or(&0))];
                                out = vec![b(x[1] * y[2] - x[2] * y[1]), b(x[2] * y[0] - x[0] * y[2]), b(x[0] * y[1] - x[1] * y[0])];
                            }
                            69 => {
                                let mut s = 0f32; for k in 0..n { let x = f(a.w[k]); s += x * x; }
                                let inv = if s > 0.0 { 1.0 / s.sqrt() } else { 0.0 };
                                for k in 0..n { out[k] = b(f(a.w[k]) * inv); }
                            }
                            71 => {
                                let mut d = 0f32; for k in 0..n { d += f(a.w[k]) * f(bb.w.get(k).copied().unwrap_or(0)); }
                                for k in 0..n { out[k] = b(f(a.w[k]) - 2.0 * d * f(bb.w.get(k).copied().unwrap_or(0))); }
                            }
                            _ => {}
                        }
                    }
                    self.vals.insert(id, Val { ty, w: out });
                    pc += 1; continue;
                }
                _ => {
                    // arithmetic / comparison / conversion group: result type,
                    // result id, then operands
                    if w.len() >= 2 && ins.op >= SPV_CONVERTFTOU && ins.op <= SPV_NOT {
                        let ty = w[0]; let id = w[1];
                        let a = if w.len() > 2 { self.val(w[2]) } else { Val { ty, w: vec![0] } };
                        let bb = if w.len() > 3 { self.val(w[3]) } else { Val { ty, w: vec![0] } };
                        let n = a.w.len().max(1);
                        let mut out = vec![0u32; n];
                        let signed = self.spv.types.get(&ty).map(|t| t.signed).unwrap_or(false);
                        let get = |v: &Val, k: usize| v.w.get(k).copied().unwrap_or(0);
                        match ins.op {
                            SPV_FNEGATE => for k in 0..n { out[k] = a.w[k] ^ 0x8000_0000; },
                            SPV_SNEGATE => for k in 0..n { out[k] = (a.w[k] as i32).wrapping_neg() as u32; },
                            SPV_FADD => for k in 0..n { out[k] = b(f(a.w[k]) + f(get(&bb, k))); },
                            SPV_FSUB => for k in 0..n { out[k] = b(f(a.w[k]) - f(get(&bb, k))); },
                            SPV_FMUL => for k in 0..n { out[k] = b(f(a.w[k]) * f(get(&bb, k))); },
                            SPV_FDIV => for k in 0..n { out[k] = b(f(a.w[k]) / f(get(&bb, k))); },
                            SPV_FMOD => for k in 0..n { out[k] = b(f(a.w[k]) % f(get(&bb, k))); },
                            SPV_IADD => for k in 0..n { out[k] = a.w[k].wrapping_add(get(&bb, k)); },
                            SPV_ISUB => for k in 0..n { out[k] = a.w[k].wrapping_sub(get(&bb, k)); },
                            SPV_IMUL => for k in 0..n { out[k] = a.w[k].wrapping_mul(get(&bb, k)); },
                            SPV_UDIV => for k in 0..n { let d = get(&bb, k); out[k] = if d == 0 { 0 } else { a.w[k] / d }; },
                            SPV_SDIV => for k in 0..n { let d = get(&bb, k) as i32; out[k] = if d == 0 { 0 } else { ((a.w[k] as i32) / d) as u32 }; },
                            SPV_UMOD => for k in 0..n { let d = get(&bb, k); out[k] = if d == 0 { 0 } else { a.w[k] % d }; },
                            SPV_SMOD => for k in 0..n { let d = get(&bb, k) as i32; out[k] = if d == 0 { 0 } else { ((a.w[k] as i32) % d) as u32 }; },
                            SPV_VECTORTIMESSCALAR => { let s = f(get(&bb, 0)); for k in 0..n { out[k] = b(f(a.w[k]) * s); } }
                            SPV_MATRIXTIMESSCALAR => { let s = f(get(&bb, 0)); for k in 0..n { out[k] = b(f(a.w[k]) * s); } }
                            SPV_MATRIXTIMESVECTOR => {
                                // matrix (column-major) times column vector
                                let mt = self.spv.types.get(&a.ty).cloned();
                                if let Some(t) = mt {
                                    let rows = self.spv.words_of(t.base) as usize;
                                    let cols = t.count as usize;
                                    let mut r = vec![0u32; rows];
                                    for i in 0..rows {
                                        let mut s = 0f32;
                                        for j in 0..cols { s += f(get(&a, j * rows + i)) * f(get(&bb, j)); }
                                        r[i] = b(s);
                                    }
                                    out = r;
                                }
                            }
                            SPV_VECTORTIMESMATRIX => {
                                let mt = self.spv.types.get(&bb.ty).cloned();
                                if let Some(t) = mt {
                                    let rows = self.spv.words_of(t.base) as usize;
                                    let cols = t.count as usize;
                                    let mut r = vec![0u32; cols];
                                    for j in 0..cols {
                                        let mut s = 0f32;
                                        for i in 0..rows { s += f(get(&a, i)) * f(get(&bb, j * rows + i)); }
                                        r[j] = b(s);
                                    }
                                    out = r;
                                }
                            }
                            SPV_DOT => { let mut s = 0f32; for k in 0..n { s += f(a.w[k]) * f(get(&bb, k)); } out = vec![b(s)]; }
                            SPV_CONVERTFTOU => for k in 0..n { out[k] = f(a.w[k]) as u32; },
                            SPV_CONVERTFTOS => for k in 0..n { out[k] = f(a.w[k]) as i32 as u32; },
                            SPV_CONVERTSTOF => for k in 0..n { out[k] = b(a.w[k] as i32 as f32); },
                            SPV_CONVERTUTOF => for k in 0..n { out[k] = b(a.w[k] as f32); },
                            SPV_BITCAST | SPV_UCONVERT | SPV_SCONVERT | SPV_FCONVERT => out = a.w.clone(),
                            SPV_SELECT => {
                                let cond = self.word(w[2]);
                                let x = self.val(w[3]); let y = self.val(w[4]);
                                out = if cond != 0 { x.w } else { y.w };
                            }
                            SPV_LOGICALNOT | SPV_NOT => for k in 0..n { out[k] = if ins.op == SPV_NOT { !a.w[k] } else if a.w[k] == 0 { 1 } else { 0 }; },
                            SPV_LOGICALAND => for k in 0..n { out[k] = if a.w[k] != 0 && get(&bb, k) != 0 { 1 } else { 0 }; },
                            SPV_LOGICALOR => for k in 0..n { out[k] = if a.w[k] != 0 || get(&bb, k) != 0 { 1 } else { 0 }; },
                            SPV_LOGICALEQUAL => for k in 0..n { out[k] = if (a.w[k] != 0) == (get(&bb, k) != 0) { 1 } else { 0 }; },
                            SPV_LOGICALNOTEQUAL => for k in 0..n { out[k] = if (a.w[k] != 0) != (get(&bb, k) != 0) { 1 } else { 0 }; },
                            SPV_ANY => out = vec![if a.w.iter().any(|&x| x != 0) { 1 } else { 0 }],
                            SPV_ALL => out = vec![if a.w.iter().all(|&x| x != 0) { 1 } else { 0 }],
                            SPV_ISNAN => for k in 0..n { out[k] = if f(a.w[k]).is_nan() { 1 } else { 0 }; },
                            SPV_ISINF => for k in 0..n { out[k] = if f(a.w[k]).is_infinite() { 1 } else { 0 }; },
                            SPV_SHIFTRIGHTLOGICAL => for k in 0..n { out[k] = a.w[k].wrapping_shr(get(&bb, k) & 31); },
                            SPV_SHIFTRIGHTARITHMETIC => for k in 0..n { out[k] = ((a.w[k] as i32).wrapping_shr(get(&bb, k) & 31)) as u32; },
                            SPV_SHIFTLEFTLOGICAL => for k in 0..n { out[k] = a.w[k].wrapping_shl(get(&bb, k) & 31); },
                            SPV_BITWISEOR => for k in 0..n { out[k] = a.w[k] | get(&bb, k); },
                            SPV_BITWISEXOR => for k in 0..n { out[k] = a.w[k] ^ get(&bb, k); },
                            SPV_BITWISEAND => for k in 0..n { out[k] = a.w[k] & get(&bb, k); },
                            SPV_IEQUAL => for k in 0..n { out[k] = if a.w[k] == get(&bb, k) { 1 } else { 0 }; },
                            SPV_INOTEQUAL => for k in 0..n { out[k] = if a.w[k] != get(&bb, k) { 1 } else { 0 }; },
                            SPV_UGREATERTHAN => for k in 0..n { out[k] = if a.w[k] > get(&bb, k) { 1 } else { 0 }; },
                            SPV_SGREATERTHAN => for k in 0..n { out[k] = if (a.w[k] as i32) > get(&bb, k) as i32 { 1 } else { 0 }; },
                            SPV_UGREATERTHANEQUAL => for k in 0..n { out[k] = if a.w[k] >= get(&bb, k) { 1 } else { 0 }; },
                            SPV_SGREATERTHANEQUAL => for k in 0..n { out[k] = if (a.w[k] as i32) >= get(&bb, k) as i32 { 1 } else { 0 }; },
                            SPV_ULESSTHAN => for k in 0..n { out[k] = if a.w[k] < get(&bb, k) { 1 } else { 0 }; },
                            SPV_SLESSTHAN => for k in 0..n { out[k] = if (a.w[k] as i32) < (get(&bb, k) as i32) { 1 } else { 0 }; },
                            SPV_ULESSTHANEQUAL => for k in 0..n { out[k] = if a.w[k] <= get(&bb, k) { 1 } else { 0 }; },
                            SPV_SLESSTHANEQUAL => for k in 0..n { out[k] = if (a.w[k] as i32) <= get(&bb, k) as i32 { 1 } else { 0 }; },
                            SPV_FORDEQUAL | SPV_FUNORDEQUAL => for k in 0..n { out[k] = if f(a.w[k]) == f(get(&bb, k)) { 1 } else { 0 }; },
                            SPV_FORDNOTEQUAL => for k in 0..n { out[k] = if f(a.w[k]) != f(get(&bb, k)) { 1 } else { 0 }; },
                            SPV_FORDLESSTHAN => for k in 0..n { out[k] = if f(a.w[k]) < f(get(&bb, k)) { 1 } else { 0 }; },
                            SPV_FORDGREATERTHAN => for k in 0..n { out[k] = if f(a.w[k]) > f(get(&bb, k)) { 1 } else { 0 }; },
                            SPV_FORDLESSTHANEQUAL => for k in 0..n { out[k] = if f(a.w[k]) <= f(get(&bb, k)) { 1 } else { 0 }; },
                            SPV_FORDGREATERTHANEQUAL => for k in 0..n { out[k] = if f(a.w[k]) >= f(get(&bb, k)) { 1 } else { 0 }; },
                            _ => { let _ = signed; out = a.w.clone(); }
                        }
                        self.vals.insert(id, Val { ty, w: out });
                        pc += 1; continue;
                    }
                    pc += 1; continue;
                }
            }
        }
        ret
    }
}

include!("spirv_opcodes.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    /// Assemble a module from (opcode, words) pairs.
    fn module(ins: &[(u32, Vec<u32>)]) -> Vec<u32> {
        let mut v = vec![SPV_MAGIC, 0x0001_0000, 0, 64, 0];
        for (op, w) in ins {
            v.push(((w.len() as u32 + 1) << 16) | op);
            v.extend_from_slice(w);
        }
        v
    }

    /// A minimal vertex shader: gl_Position = vec4(in_pos.xy, 0, 1) * ubo.scale
    fn vs_module() -> Vec<u32> {
        module(&[
            (SPV_CAPABILITY, vec![1]),
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![0, 1, 0x6E69616D]), // "main"
            (SPV_DECORATE, vec![10, DEC_BUILTIN, BI_POSITION]),
            (SPV_DECORATE, vec![20, DEC_LOCATION, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEFLOAT, vec![4, 32]),
            (SPV_TYPEVECTOR, vec![5, 4, 4]),
            (SPV_TYPEPOINTER, vec![6, SC_OUTPUT, 5]),
            (SPV_TYPEPOINTER, vec![7, SC_INPUT, 5]),
            (SPV_CONSTANT, vec![4, 8, 0]),               // 0.0
            (SPV_CONSTANT, vec![4, 9, 0x3F80_0000]),     // 1.0
            (SPV_CONSTANT, vec![4, 11, 0x4000_0000]),    // 2.0
            (SPV_VARIABLE, vec![6, 10, SC_OUTPUT]),
            (SPV_VARIABLE, vec![7, 20, SC_INPUT]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![30]),
            (SPV_LOAD, vec![5, 21, 20]),
            (SPV_COMPOSITEEXTRACT, vec![4, 22, 21, 0]),
            (SPV_FMUL, vec![4, 23, 22, 11]),             // x * 2
            (SPV_COMPOSITEEXTRACT, vec![4, 24, 21, 1]),
            (SPV_COMPOSITECONSTRUCT, vec![5, 25, 23, 24, 8, 9]),
            (SPV_STORE, vec![10, 25]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ])
    }

    #[test]
    fn spirv_parse_types_and_entry() {
        let words = vs_module();
        let s = Spv::parse(&words).expect("parse");
        assert_eq!(s.entry, 1);
        assert_eq!(s.exec_model, 0); // vertex
        assert_eq!(s.words_of(5), 4);
        assert_eq!(s.builtin.get(&10).copied(), Some(BI_POSITION));
        assert_eq!(s.loc.get(&20).copied(), Some(0));
        assert!(s.funcs.contains_key(&1));
    }

    #[test]
    fn spirv_vertex_transform_runs() {
        let words = vs_module();
        let s = Spv::parse(&words).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let bufs: Vec<((u32, u32), u64)> = Vec::new();
        let imgs: Vec<((u32, u32), Option<TexBind>)> = Vec::new();
        let bd = SpvBindings { buffers: &bufs, images: &imgs, push: 0 };
        let inp = SpvInputs {
            loc: vec![(0, [b(0.5), b(-0.25), b(0.0), b(1.0)])],
            builtin: Vec::new(), vertex_id: 3, instance_id: 0,
        };
        let mut vm = SpvVm::new(&cpu, &s, &bd, &inp);
        assert!(vm.run(&bd));
        let o = vm.outputs();
        let p = o.position.expect("position written");
        assert_eq!(p[0], 1.0);      // 0.5 * 2
        assert_eq!(p[1], -0.25);
        assert_eq!(p[2], 0.0);
        assert_eq!(p[3], 1.0);
    }

    #[test]
    fn spirv_uniform_buffer_access_chain() {
        // struct U { vec4 color; };  gl_out = ubo.color * 2
        let words = module(&[
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![4, 1, 0x6E69616D]),
            (SPV_DECORATE, vec![10, DEC_LOCATION, 0]),
            (SPV_DECORATE, vec![30, DEC_BLOCK]),
            (SPV_DECORATE, vec![40, DEC_BINDING, 0]),
            (SPV_DECORATE, vec![40, DEC_DESC_SET, 0]),
            (SPV_MEMBERDECORATE, vec![30, 0, DEC_OFFSET, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEFLOAT, vec![4, 32]),
            (SPV_TYPEVECTOR, vec![5, 4, 4]),
            (SPV_TYPESTRUCT, vec![30, 5]),
            (SPV_TYPEPOINTER, vec![31, SC_UNIFORM, 30]),
            (SPV_TYPEPOINTER, vec![32, SC_UNIFORM, 5]),
            (SPV_TYPEPOINTER, vec![6, SC_OUTPUT, 5]),
            (SPV_CONSTANT, vec![4, 9, 0x4000_0000]),
            (SPV_CONSTANT, vec![4, 12, 0]),
            (SPV_VARIABLE, vec![31, 40, SC_UNIFORM]),
            (SPV_VARIABLE, vec![6, 10, SC_OUTPUT]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![50]),
            (SPV_ACCESSCHAIN, vec![32, 41, 40, 12, 12]),
            (SPV_LOAD, vec![5, 42, 41]),
            (SPV_VECTORTIMESSCALAR, vec![5, 43, 42, 9]),
            (SPV_STORE, vec![10, 43]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ]);
        let s = Spv::parse(&words).expect("parse");
        let mut cpu = Cpu::new(GuestMemory::new());
        let ub = crate::gdi::galloc(&mut cpu, 64);
        cpu.mem.w32(ub, b(0.25)); cpu.mem.w32(ub + 4, b(0.5));
        cpu.mem.w32(ub + 8, b(1.0)); cpu.mem.w32(ub + 12, b(1.0));
        let bufs = vec![((0u32, 0u32), ub)];
        let imgs: Vec<((u32, u32), Option<TexBind>)> = Vec::new();
        let bd = SpvBindings { buffers: &bufs, images: &imgs, push: 0 };
        let inp = SpvInputs { loc: Vec::new(), builtin: Vec::new(), vertex_id: 0, instance_id: 0 };
        let mut vm = SpvVm::new(&cpu, &s, &bd, &inp);
        assert!(vm.run(&bd));
        let o = vm.outputs();
        assert_eq!(o.loc.len(), 1);
        assert_eq!(f(o.loc[0].1[0]), 0.5);
        assert_eq!(f(o.loc[0].1[1]), 1.0);
    }

    #[test]
    fn spirv_branch_and_phi() {
        // if (in.x > 0) out = 1 else out = 3   (via OpPhi)
        let words = module(&[
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![4, 1, 0x6E69616D]),
            (SPV_DECORATE, vec![10, DEC_LOCATION, 0]),
            (SPV_DECORATE, vec![20, DEC_LOCATION, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEFLOAT, vec![4, 32]),
            (SPV_TYPEBOOL, vec![5]),
            (SPV_TYPEVECTOR, vec![6, 4, 4]),
            (SPV_TYPEPOINTER, vec![7, SC_OUTPUT, 6]),
            (SPV_TYPEPOINTER, vec![8, SC_INPUT, 6]),
            (SPV_CONSTANT, vec![4, 9, 0x3F80_0000]),   // 1.0
            (SPV_CONSTANT, vec![4, 11, 0x4040_0000]),  // 3.0
            (SPV_CONSTANT, vec![4, 12, 0]),
            (SPV_VARIABLE, vec![7, 10, SC_OUTPUT]),
            (SPV_VARIABLE, vec![8, 20, SC_INPUT]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![30]),
            (SPV_LOAD, vec![6, 21, 20]),
            (SPV_COMPOSITEEXTRACT, vec![4, 22, 21, 0]),
            (SPV_FORDGREATERTHAN, vec![5, 23, 22, 12]),
            (SPV_SELECTIONMERGE, vec![40, 0]),
            (SPV_BRANCHCONDITIONAL, vec![23, 31, 32]),
            (SPV_LABEL, vec![31]),
            (SPV_BRANCH, vec![40]),
            (SPV_LABEL, vec![32]),
            (SPV_BRANCH, vec![40]),
            (SPV_LABEL, vec![40]),
            (SPV_PHI, vec![4, 24, 9, 31, 11, 32]),
            (SPV_COMPOSITECONSTRUCT, vec![6, 25, 24, 12, 12, 9]),
            (SPV_STORE, vec![10, 25]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ]);
        let s = Spv::parse(&words).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let bufs: Vec<((u32, u32), u64)> = Vec::new();
        let imgs: Vec<((u32, u32), Option<TexBind>)> = Vec::new();
        let bd = SpvBindings { buffers: &bufs, images: &imgs, push: 0 };
        let pos = SpvInputs { loc: vec![(0, [b(1.0), b(0.0), b(0.0), b(1.0)])],
                              builtin: Vec::new(), vertex_id: 0, instance_id: 0 };
        let mut vm = SpvVm::new(&cpu, &s, &bd, &pos);
        assert!(vm.run(&bd));
        assert_eq!(f(vm.outputs().loc[0].1[0]), 1.0);
        let neg = SpvInputs { loc: vec![(0, [b(-1.0), b(0.0), b(0.0), b(1.0)])],
                              builtin: Vec::new(), vertex_id: 0, instance_id: 0 };
        let mut vm2 = SpvVm::new(&cpu, &s, &bd, &neg);
        assert!(vm2.run(&bd));
        assert_eq!(f(vm2.outputs().loc[0].1[0]), 3.0);
    }

    #[test]
    fn spirv_matrix_times_vector() {
        let words = module(&[
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![0, 1, 0x6E69616D]),
            (SPV_DECORATE, vec![10, DEC_BUILTIN, BI_POSITION]),
            (SPV_DECORATE, vec![20, DEC_LOCATION, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEFLOAT, vec![4, 32]),
            (SPV_TYPEVECTOR, vec![5, 4, 4]),
            (SPV_TYPEMATRIX, vec![6, 5, 4]),
            (SPV_TYPEPOINTER, vec![7, SC_OUTPUT, 5]),
            (SPV_TYPEPOINTER, vec![8, SC_INPUT, 5]),
            // identity-ish scale matrix: diag(2,3,4,1), column-major
            (SPV_CONSTANT, vec![4, 9, 0x4000_0000]),
            (SPV_CONSTANT, vec![4, 11, 0x4040_0000]),
            (SPV_CONSTANT, vec![4, 12, 0x4080_0000]),
            (SPV_CONSTANT, vec![4, 13, 0x3F80_0000]),
            (SPV_CONSTANT, vec![4, 14, 0]),
            (SPV_CONSTANTCOMPOSITE, vec![5, 15, 9, 14, 14, 14]),
            (SPV_CONSTANTCOMPOSITE, vec![5, 16, 14, 11, 14, 14]),
            (SPV_CONSTANTCOMPOSITE, vec![5, 17, 14, 14, 12, 14]),
            (SPV_CONSTANTCOMPOSITE, vec![5, 18, 14, 14, 14, 13]),
            (SPV_CONSTANTCOMPOSITE, vec![6, 19, 15, 16, 17, 18]),
            (SPV_VARIABLE, vec![7, 10, SC_OUTPUT]),
            (SPV_VARIABLE, vec![8, 20, SC_INPUT]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![30]),
            (SPV_LOAD, vec![5, 21, 20]),
            (SPV_MATRIXTIMESVECTOR, vec![5, 22, 19, 21]),
            (SPV_STORE, vec![10, 22]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ]);
        let s = Spv::parse(&words).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let bufs: Vec<((u32, u32), u64)> = Vec::new();
        let imgs: Vec<((u32, u32), Option<TexBind>)> = Vec::new();
        let bd = SpvBindings { buffers: &bufs, images: &imgs, push: 0 };
        let inp = SpvInputs { loc: vec![(0, [b(1.0), b(1.0), b(1.0), b(1.0)])],
                              builtin: Vec::new(), vertex_id: 0, instance_id: 0 };
        let mut vm = SpvVm::new(&cpu, &s, &bd, &inp);
        assert!(vm.run(&bd));
        let p = vm.outputs().position.expect("pos");
        assert_eq!(p, [2.0, 3.0, 4.0, 1.0]);
    }

    // ---- stage 18: compute ----

    /// layout(local_size_x=4) in; buffer Buf { uint data[]; };
    /// data[gid.x] = gid.x * 2; atomicAdd(data[64], 1);
    fn cs_module() -> Vec<u32> {
        module(&[
            (SPV_CAPABILITY, vec![1]),
            (SPV_MEMORYMODEL, vec![0, 1]),
            (SPV_ENTRYPOINT, vec![5, 1, 0x6E69616D, 15]),
            (SPV_EXECUTIONMODE, vec![1, 17, 4, 1, 1]),
            (SPV_DECORATE, vec![15, DEC_BUILTIN, BI_GLOBAL_INVOCATION_ID]),
            (SPV_DECORATE, vec![16, DEC_DESC_SET, 0]),
            (SPV_DECORATE, vec![16, DEC_BINDING, 0]),
            (SPV_DECORATE, vec![8, DEC_BLOCK]),
            (SPV_DECORATE, vec![7, DEC_ARRAY_STRIDE, 4]),
            (SPV_MEMBERDECORATE, vec![8, 0, DEC_OFFSET, 0]),
            (SPV_TYPEVOID, vec![2]),
            (SPV_TYPEFUNCTION, vec![3, 2]),
            (SPV_TYPEINT, vec![4, 32, 0]),
            (SPV_TYPEVECTOR, vec![5, 4, 3]),
            (SPV_TYPEPOINTER, vec![6, SC_INPUT, 5]),
            (SPV_TYPERUNTIMEARRAY, vec![7, 4]),
            (SPV_TYPESTRUCT, vec![8, 7]),
            (SPV_TYPEPOINTER, vec![9, SC_STORAGE_BUFFER, 8]),
            (SPV_TYPEPOINTER, vec![10, SC_STORAGE_BUFFER, 4]),
            (SPV_CONSTANT, vec![4, 11, 0]),
            (SPV_CONSTANT, vec![4, 12, 1]),
            (SPV_CONSTANT, vec![4, 13, 2]),
            (SPV_CONSTANT, vec![4, 14, 64]),
            (SPV_VARIABLE, vec![6, 15, SC_INPUT]),
            (SPV_VARIABLE, vec![9, 16, SC_STORAGE_BUFFER]),
            (SPV_FUNCTION, vec![2, 1, 0, 3]),
            (SPV_LABEL, vec![20]),
            (SPV_LOAD, vec![5, 21, 15]),
            (SPV_COMPOSITEEXTRACT, vec![4, 22, 21, 0]),
            (SPV_IMUL, vec![4, 23, 22, 13]),
            (SPV_ACCESSCHAIN, vec![10, 24, 16, 11, 22]),
            (SPV_STORE, vec![24, 23]),
            (SPV_ACCESSCHAIN, vec![10, 25, 16, 11, 14]),
            (SPV_ATOMICIADD, vec![4, 26, 25, 12, 11, 12]),
            (SPV_CONTROLBARRIER, vec![12, 12, 12]),
            (SPV_RETURN, vec![]),
            (SPV_FUNCTIONEND, vec![]),
        ])
    }

    #[test]
    fn spirv_compute_storage_and_atomic() {
        let words = cs_module();
        let s = Spv::parse(&words).expect("parse cs");
        assert_eq!(s.exec_model, 5); // GLCompute
        assert_eq!(s.local_size, [4, 1, 1]);
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.map(0x30_0000, 0x1000);
        let buffers = vec![((0u32, 0u32), 0x30_0000u64)];
        let images: Vec<((u32, u32), Option<TexBind>)> = Vec::new();
        let bd = SpvBindings { buffers: &buffers, images: &images, push: 0 };
        for t in 0..4u32 {
            let inp = SpvInputs {
                loc: Vec::new(),
                builtin: vec![(BI_GLOBAL_INVOCATION_ID, [t, 0, 0, 0])],
                vertex_id: 0, instance_id: 0,
            };
            let mut vm = SpvVm::new(&cpu, &s, &bd, &inp);
            vm.compute = true;
            assert!(vm.run(&bd));
            let writes = std::mem::replace(&mut vm.writes, Vec::new());
            assert_eq!(vm.dropped_writes, 0);
            drop(vm);
            for &(a, v) in &writes { cpu.mem.w32(a, v); }
        }
        for t in 0..4u32 {
            assert_eq!(cpu.mem.r32(0x30_0000 + (t as u64) * 4), t * 2);
        }
        assert_eq!(cpu.mem.r32(0x30_0000 + 64 * 4), 4); // four atomic adds
    }
}
