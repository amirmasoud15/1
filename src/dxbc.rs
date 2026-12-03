//! DXBC (Shader Model 4 / 5) bytecode interpreter — stage 17.
//!
//! Direct3D 10/11 have no fixed-function pipeline: every draw runs a vertex and
//! a pixel shader. Executing real `DXBC` bytecode is therefore the difference
//! between a D3D11 implementation that renders and one that only allocates
//! objects. This module parses the `DXBC` container and interprets the `SHDR`
//! (SM4) / `SHEX` (SM5) token stream.
//!
//! Token layouts follow the documented DXBC bitfields (opcode = bits 0..10,
//! instruction length = bits 24..30, extended flag = bit 31; operand register
//! file = bits 12..19, index representations = bits 22..30, swizzle/mask in the
//! low 12 bits). The opcode numbering below is the canonical `OpcodeType` order.
//!
//! Registers are untyped `[u32; 4]` vectors, exactly as the hardware models
//! them: each opcode decides whether to read a lane as float, int or uint.
//!
//! Honest limits: no geometry/hull/domain/compute stages, no UAVs, no
//! derivatives (they return 0), no dynamic flow-control divergence tracking
//! beyond a per-invocation mask, and `sample_c` compares against a fixed 0.5
//! reference unless the caller supplies one. See docs/PLAN.fa.md stage 29.

use crate::cpu::Cpu;
use crate::ddraw::Surface;
use crate::gdi::read_px;

// ---- register files (DXBC OperandType) ----
pub const T_TEMP: u32 = 0;
pub const T_INPUT: u32 = 1;
pub const T_OUTPUT: u32 = 2;
pub const T_INDEXABLE_TEMP: u32 = 3;
pub const T_IMM32: u32 = 4;
pub const T_IMM64: u32 = 5;
pub const T_SAMPLER: u32 = 6;
pub const T_RESOURCE: u32 = 7;
pub const T_CB: u32 = 8;
pub const T_ICB: u32 = 9;
pub const T_LABEL: u32 = 10;
pub const T_PRIMID: u32 = 11;
pub const T_OUT_DEPTH: u32 = 12;
pub const T_NULL: u32 = 13;
pub const T_RASTERIZER: u32 = 14;
pub const T_COVERAGE: u32 = 15;
pub const T_UAV: u32 = 30;
pub const T_TGSM: u32 = 31;
pub const T_THREAD_ID: u32 = 32;

// ---- operand modifiers ----
pub const MOD_NONE: u32 = 0;
pub const MOD_NEG: u32 = 1;
pub const MOD_ABS: u32 = 2;
pub const MOD_ABSNEG: u32 = 3;

// ---- selection modes ----
const SEL_MASK: u32 = 0;
const SEL_SWIZZLE: u32 = 1;
const SEL_ONE: u32 = 2;

// ---- index representations ----
const IX_IMM32: u32 = 0;
const IX_IMM64: u32 = 1;
const IX_REL: u32 = 2;
const IX_IMM32_REL: u32 = 3;
const IX_IMM64_REL: u32 = 4;

#[derive(Clone, Copy)]
pub struct Idx {
    pub imm: u32,
    pub rel: bool,
    pub rel_file: u32,
    pub rel_reg: u32,
    pub rel_comp: u32,
}

#[derive(Clone)]
pub struct Operand {
    pub file: u32,
    pub ndim: u32,
    pub idx: [Idx; 3],
    pub sel: u32,
    pub swz: [u32; 4],
    pub mask: u8,
    pub ncomp: u32,
    pub modifier: u32,
    pub imm: Vec<u32>,
}

#[derive(Clone)]
pub struct Instr {
    pub op: u32,
    pub sat: bool,
    pub ops: Vec<Operand>,
    /// non-operand payload words (declaration immediates, resource return type…)
    pub extra: Vec<u32>,
    /// resolved branch targets, filled in by `link`
    pub target: usize,
    pub target2: usize,
}

/// One element of the input or output signature (`ISGN` / `OSGN` chunk).
#[derive(Clone)]
pub struct SigElem {
    pub name: String,
    pub index: u32,
    pub sysval: u32,
    pub comp_type: u32,
    pub reg: u32,
    pub mask: u8,
    pub rw_mask: u8,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Stage { Vertex, Pixel, Compute, Other }

/// A declared thread-group-shared-memory register (`g#`).
#[derive(Clone, Copy)]
pub struct TgsmDecl {
    pub reg: u32,
    pub bytes: u32,
    /// structured stride in bytes; 0 means raw (dword indexed)
    pub stride: u32,
}

/// A declared unordered-access view (`u#`).
#[derive(Clone, Copy)]
pub struct UavDecl {
    pub reg: u32,
    /// 0 = typed, 1 = raw, 2 = structured
    pub kind: u32,
    pub stride: u32,
    pub flags: u32,
}

/// D3D11_BUFFER_UAV_FLAGS
pub const UAV_FLAG_RAW: u32 = 1;
pub const UAV_FLAG_APPEND: u32 = 2;
pub const UAV_FLAG_COUNTER: u32 = 4;

/// One bound unordered-access view, resolved by the compute dispatcher from
/// the guest's `ID3D11UnorderedAccessView`. `addr` is guest memory: the VM
/// buffers its stores and the dispatcher flushes them, so a dispatch never
/// needs a mutable borrow of the CPU while a shader is running.
#[derive(Clone)]
pub struct UavBind {
    pub addr: u64,
    /// total addressable bytes (bounds checks drop out-of-range accesses)
    pub size: u64,
    pub count: u32,
    /// structured stride in bytes (0 for raw/typed)
    pub stride: u32,
    pub fmt: u32,
    pub flags: u32,
    pub texture: bool,
    pub w: u32,
    pub h: u32,
    pub pitch: u32,
    pub bpp: u32,
    /// guest address of the hidden append/consume counter (0 = none)
    pub counter: u64,
}

impl UavBind {
    pub fn buffer(addr: u64, size: u64, stride: u32, fmt: u32, flags: u32) -> UavBind {
        let unit = if stride > 0 { stride as u64 } else { 4 };
        let count = (size / unit) as u32;
        UavBind { addr, size, count, stride, fmt, flags, texture: false,
                  w: 0, h: 0, pitch: 0, bpp: 32, counter: 0 }
    }
    pub fn empty() -> UavBind { UavBind::buffer(0, 0, 0, 0, 0) }
}

/// Byte size of one element of a typed view, from its DXGI format.
pub fn typed_elem_size(fmt: u32) -> u32 {
    match fmt {
        2 | 3 | 4 => 16,
        6 | 7 | 8 => 12,
        10 | 11 | 12 | 13 | 14 | 16 | 17 | 18 => 8,
        41 | 42 | 43 | 28 | 29 | 30 | 31 | 32 | 87 | 88 | 91 => 4,
        85 | 55 | 54 | 56 | 57 => 2,
        61 | 62 | 65 => 1,
        _ => 16,
    }
}

#[derive(Clone)]
pub struct Shader {
    pub stage: Stage,
    pub major: u32,
    pub minor: u32,
    pub code: Vec<Instr>,
    pub inputs: Vec<SigElem>,
    pub outputs: Vec<SigElem>,
    pub temps: u32,
    pub indexable: Vec<(u32, u32)>, // (register, count)
    pub cb_sizes: Vec<u32>,         // vec4 count per declared constant buffer
    pub resources: Vec<u32>,        // declared resource slots
    pub samplers: Vec<u32>,
    /// output register carrying SV_Position (vertex stage)
    pub pos_out: Option<u32>,
    pub pos_mask: u8,
    /// input register carrying SV_Position (pixel stage)
    pub pos_in: Option<u32>,
    pub uses_depth: bool,
    /// `dcl_thread_group x, y, z` (compute)
    pub group_size: [u32; 3],
    pub tgsm: Vec<TgsmDecl>,
    pub uavs: Vec<UavDecl>,
}

fn rd32(b: &[u8], o: usize) -> u32 {
    if o + 4 > b.len() { return 0; }
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn cstr(b: &[u8], mut o: usize) -> String {
    let mut v = Vec::new();
    while o < b.len() && b[o] != 0 { v.push(b[o]); o += 1; }
    String::from_utf8_lossy(&v).into_owned()
}

impl Shader {
    /// Parse a full DXBC container. Returns None if it is not DXBC or has no
    /// SM4/SM5 program chunk (DXIL / SM1-3 blobs are rejected, not guessed at).
    pub fn parse(blob: &[u8]) -> Option<Shader> {
        if blob.len() < 32 || &blob[0..4] != b"DXBC" { return None; }
        let nchunk = rd32(blob, 28) as usize;
        if nchunk == 0 || nchunk > 256 { return None; }
        let mut shdr: Option<(usize, usize)> = None;
        let mut isgn: Option<(usize, usize)> = None;
        let mut osgn: Option<(usize, usize)> = None;
        for i in 0..nchunk {
            let off = rd32(blob, 32 + i * 4) as usize;
            if off + 8 > blob.len() { continue; }
            let cc = &blob[off..off + 4];
            let sz = rd32(blob, off + 4) as usize;
            let data = off + 8;
            if data + sz > blob.len() { continue; }
            if cc == b"SHEX" || cc == b"SHDR" { shdr = Some((data, sz)); }
            else if cc == b"ISGN" || cc == b"ISG1" { isgn = Some((data, sz)); }
            else if cc == b"OSGN" || cc == b"OSG1" { osgn = Some((data, sz)); }
        }
        let (d, sz) = shdr?;
        let body = &blob[d..d + sz];
        if body.len() < 8 { return None; }
        let ver = rd32(body, 0);
        let major = (ver >> 4) & 0xF;
        let minor = ver & 0xF;
        if major < 4 { return None; }
        let ptype = (ver >> 16) & 0xFFFF;
        let stage = if ptype == 0xFFFE { Stage::Vertex }
                    else if ptype == 0xFFFF { Stage::Pixel }
                    else if ptype == 0x4353 { Stage::Compute }
                    else { Stage::Other };
        // token 1 is the program length in DWORDs; instructions follow it
        let ntok = rd32(body, 4) as usize;
        let toks_all: Vec<u32> = (0..body.len() / 4).map(|i| rd32(body, i * 4)).collect();
        let start = 2usize;
        let end = if ntok >= 2 && ntok <= toks_all.len() { ntok } else { toks_all.len() };
        let code = parse_stream(&toks_all[start..end])?;
        let mut sh = Shader {
            stage, major, minor, code,
            inputs: Vec::new(), outputs: Vec::new(),
            temps: 0, indexable: Vec::new(), cb_sizes: Vec::new(),
            resources: Vec::new(), samplers: Vec::new(),
            pos_out: None, pos_mask: 0, pos_in: None, uses_depth: false,
            group_size: [1, 1, 1], tgsm: Vec::new(), uavs: Vec::new(),
        };
        if let Some((d2, s2)) = isgn { sh.inputs = parse_sig(&blob[d2..d2 + s2]); }
        if let Some((d2, s2)) = osgn { sh.outputs = parse_sig(&blob[d2..d2 + s2]); }
        sh.collect_decls();
        sh.link();
        Some(sh)
    }

    /// Total thread-group-shared memory this shader declares, 16-byte aligned
    /// per register so the dispatcher can lay the registers out in one block.
    pub fn tgsm_bytes(&self) -> u64 {
        let mut n = 0u64;
        for d in &self.tgsm { n += ((d.bytes as u64) + 15) & !15; }
        n
    }

    fn collect_decls(&mut self) {
        for ins in &self.code {
            match ins.op {
                OP_DCL_TEMPS => { if !ins.extra.is_empty() { self.temps = ins.extra[0]; } }
                OP_DCL_INDEXABLE_TEMP => {
                    if ins.extra.len() >= 2 { self.indexable.push((ins.extra[0], ins.extra[1])); }
                }
                OP_DCL_CONSTANT_BUFFER => {
                    // operand 0 is cbN[size]; the size lives in the index when
                    // the declaration is indexed, else in extra[0]
                    if let Some(o) = ins.ops.get(0) {
                        let n = if o.idx[0].imm > 0 { o.idx[0].imm } else { 1 };
                        let slot = o.idx[1].imm as usize;
                        if self.cb_sizes.len() <= slot { self.cb_sizes.resize(slot + 1, 0); }
                        self.cb_sizes[slot] = n;
                    }
                }
                OP_DCL_RESOURCE => {
                    if let Some(o) = ins.ops.get(0) { self.resources.push(o.idx[0].imm); }
                }
                OP_DCL_SAMPLER => {
                    if let Some(o) = ins.ops.get(0) { self.samplers.push(o.idx[0].imm); }
                }
                OP_DCL_THREAD_GROUP => {
                    for k in 0..3usize {
                        self.group_size[k] = ins.extra.get(k).copied().unwrap_or(1).max(1);
                    }
                }
                OP_DCL_UNORDERED_ACCESS_VIEW_TYPED | OP_DCL_UNORDERED_ACCESS_VIEW_RAW
                | OP_DCL_UNORDERED_ACCESS_VIEW_STRUCTURED => {
                    if let Some(o) = ins.ops.get(0) {
                        let kind = if ins.op == OP_DCL_UNORDERED_ACCESS_VIEW_RAW { 1 }
                                   else if ins.op == OP_DCL_UNORDERED_ACCESS_VIEW_STRUCTURED { 2 }
                                   else { 0 };
                        // structured: extra[0] = stride, extra[1] = flags
                        // raw:        extra[0] = flags
                        let stride = if kind == 2 { ins.extra.get(0).copied().unwrap_or(0) } else { 0 };
                        let flags = if kind == 2 { ins.extra.get(1).copied().unwrap_or(0) }
                                    else { ins.extra.get(0).copied().unwrap_or(0) };
                        self.uavs.push(UavDecl { reg: o.idx[0].imm, kind, stride, flags });
                    }
                }
                OP_DCL_THREAD_GROUP_SHARED_MEMORY_RAW => {
                    if let Some(o) = ins.ops.get(0) {
                        let bytes = ins.extra.get(0).copied().unwrap_or(0);
                        self.tgsm.push(TgsmDecl { reg: o.idx[0].imm, bytes, stride: 0 });
                    }
                }
                OP_DCL_THREAD_GROUP_SHARED_MEMORY_STRUCTURED => {
                    if let Some(o) = ins.ops.get(0) {
                        let n = ins.extra.get(0).copied().unwrap_or(0);
                        let st = ins.extra.get(1).copied().unwrap_or(0);
                        self.tgsm.push(TgsmDecl { reg: o.idx[0].imm, bytes: n * st, stride: st });
                    }
                }
                _ => {}
            }
        }
        // signature is authoritative for SV_Position binding
        for e in &self.outputs {
            if e.name.eq_ignore_ascii_case("SV_Position") { self.pos_out = Some(e.reg); self.pos_mask = e.mask; }
        }
        for e in &self.inputs {
            if e.name.eq_ignore_ascii_case("SV_Position") { self.pos_in = Some(e.reg); }
        }
        for ins in &self.code {
            if ins.op == OP_DCL_OUTPUT_SIV {
                // extra[0] is the system-value name id; 1 == SV_Position
                if ins.extra.first().copied() == Some(1) {
                    if let Some(o) = ins.ops.get(0) { self.pos_out = Some(o.idx[0].imm); self.pos_mask = o.mask; }
                }
            }
            if ins.op == OP_DCL_OUTPUT && ins.ops.get(0).map(|o| o.file) == Some(T_OUT_DEPTH) {
                self.uses_depth = true;
            }
        }
        if self.temps == 0 {
            // some blobs omit dcl_temps; size from the highest temp referenced
            let mut hi = 0u32;
            for ins in &self.code {
                for o in &ins.ops { if o.file == T_TEMP && o.idx[0].imm + 1 > hi { hi = o.idx[0].imm + 1; } }
            }
            self.temps = hi;
        }
    }

    /// Resolve if/else/endif and loop/endloop/switch targets.
    fn link(&mut self) {
        let n = self.code.len();
        let mut stack: Vec<usize> = Vec::new();
        for i in 0..n {
            let op = self.code[i].op;
            if op == OP_IF || op == OP_LOOP || op == OP_SWITCH {
                stack.push(i);
                self.code[i].target = n; // fallthrough end if unmatched
            } else if op == OP_ELSE {
                if let Some(&s) = stack.last() {
                    self.code[s].target2 = i + 1;
                    // the else body ends at the endif token, which pops the frame
                    self.code[i].target = n;
                }
            } else if op == OP_ENDIF || op == OP_ENDLOOP || op == OP_ENDSWITCH {
                if let Some(s) = stack.pop() {
                    // `if` keeps the endif index so the run loop can tell an
                    // else-body jump from a jump straight past the block
                    self.code[s].target = if self.code[s].op == OP_IF { i } else { i + 1 };
                    self.code[i].target = s;
                    if self.code[s].target2 == 0 { self.code[s].target2 = i; }
                    for j in s..i {
                        if self.code[j].op == OP_ELSE { self.code[j].target = i; }
                    }
                }
            } else if op == OP_BREAK || op == OP_BREAKC || op == OP_CONTINUE || op == OP_CONTINUEC {
                let mut t = n;
                for k in (0..stack.len()).rev() {
                    let s = stack[k];
                    if self.code[s].op == OP_LOOP { t = s; break; }
                }
                self.code[i].target = t;
            }
        }
        // default targets for else without endif
        for i in 0..n {
            if self.code[i].op == OP_IF && self.code[i].target2 == 0 {
                self.code[i].target2 = self.code[i].target;
            }
            if self.code[i].op == OP_ELSE && self.code[i].target == n {
                self.code[i].target = n.saturating_sub(1);
            }
        }
    }

    pub fn is_pixel(&self) -> bool { self.stage == Stage::Pixel }
}

fn parse_sig(b: &[u8]) -> Vec<SigElem> {
    let mut v = Vec::new();
    if b.len() < 8 { return v; }
    let n = rd32(b, 0) as usize;
    if n > 64 { return v; }
    for i in 0..n {
        let o = 8 + i * 24;
        if o + 24 > b.len() { break; }
        let name_off = rd32(b, o) as usize;
        v.push(SigElem {
            name: cstr(b, name_off),
            index: rd32(b, o + 4),
            sysval: rd32(b, o + 8),
            comp_type: rd32(b, o + 12),
            reg: rd32(b, o + 16),
            mask: b[o + 20],
            rw_mask: b[o + 21],
        });
    }
    v
}

/// Number of raw (non-operand) DWORDs that precede an instruction's operands.
fn raw_lead(op: u32) -> usize {
    match op {
        OP_LOOP => 2,
        OP_LABEL | OP_CALL | OP_CALLC => 1,
        OP_CASE => 1,
        _ => 0,
    }
}

/// Instructions whose entire payload is raw immediates.
fn all_raw(op: u32) -> bool {
    matches!(op, OP_CUSTOMDATA | OP_DCL_TEMPS | OP_DCL_INDEXABLE_TEMP | OP_DCL_GLOBAL_FLAGS
        | OP_DCL_MAX_OUTPUT_VERTEX_COUNT | OP_DCL_INPUT_CONTROL_POINT_COUNT
        | OP_DCL_OUTPUT_CONTROL_POINT_COUNT | OP_DCL_GS_INPUT_PRIMITIVE
        | OP_DCL_GS_OUTPUT_PRIMITIVE_TOPOLOGY | OP_DCL_TESS_DOMAIN
        | OP_DCL_TESS_PARTITIONING | OP_DCL_TESS_OUTPUT_PRIMITIVE | OP_DCL_THREAD_GROUP
        | OP_HS_DECLS | OP_HS_CONTROL_POINT_PHASE | OP_HS_FORK_PHASE | OP_HS_JOIN_PHASE)
}

/// Declarations that take exactly one register operand (`u#`, `g#`, `t#`)
/// followed by a variable number of raw DWORDs. Parsing them positionally keeps
/// optional trailing fields (stride, flags, return types) out of the operand
/// list even when a producer omits them.
fn one_operand_decl(op: u32) -> bool {
    op >= OP_DCL_UNORDERED_ACCESS_VIEW_TYPED && op <= OP_DCL_RESOURCE_STRUCTURED
}

/// Raw DWORDs that follow the operands (declaration system-value ids, resource
/// return types).
fn raw_trail(op: u32) -> usize {
    match op {
        OP_DCL_INPUT_SGV | OP_DCL_INPUT_SIV | OP_DCL_INPUT_PS_SGV | OP_DCL_INPUT_PS_SIV
        | OP_DCL_OUTPUT_SGV | OP_DCL_OUTPUT_SIV | OP_DCL_INDEX_RANGE | OP_DCL_RESOURCE => 1,
        _ => 0,
    }
}

fn parse_stream(t: &[u32]) -> Option<Vec<Instr>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < t.len() {
        let tok = t[i];
        let op = tok & 0x7FF;
        let len = ((tok >> 24) & 0x7F) as usize;
        if len == 0 || i + len > t.len() { return None; }
        let sat = tok & 0x2000 != 0;
        let mut p = i + 1;
        let extended = tok & 0x8000_0000 != 0;
        let stop = i + len;
        let mut ops: Vec<Operand> = Vec::new();
        let mut extra: Vec<u32> = Vec::new();
        if extended {
            // extended opcode tokens; sample controls carry a texel offset
            while p < stop && t[p] & 0x8000_0000 != 0 { extra.push(t[p]); p += 1; }
            if p < stop { extra.push(t[p]); p += 1; }
        }
        // Some instructions carry raw immediates rather than operand tokens.
        // Consuming them positionally (instead of guessing from the register
        // field) is what keeps `loop`'s iteration counts out of the operand list.
        let lead = raw_lead(op);
        for _ in 0..lead { if p < stop { extra.push(t[p]); p += 1; } }
        if all_raw(op) {
            while p < stop { extra.push(t[p]); p += 1; }
        } else if one_operand_decl(op) {
            if p < stop {
                let (o, np) = parse_operand(t, p, stop)?;
                ops.push(o);
                p = np;
            }
            while p < stop { extra.push(t[p]); p += 1; }
        } else {
            let trail = raw_trail(op);
            let ostop = if stop >= p + trail { stop - trail } else { p };
            while p < ostop {
                let (o, np) = parse_operand(t, p, ostop)?;
                ops.push(o);
                p = np;
            }
            while p < stop { extra.push(t[p]); p += 1; }
        }
        out.push(Instr { op, sat, ops, extra, target: 0, target2: 0 });
        i = stop;
    }
    Some(out)
}

fn parse_operand(t: &[u32], p: usize, stop: usize) -> Option<(Operand, usize)> {
    let ot = t[p];
    let mut q = p + 1;
    let ncomp = ot & 3;
    let sel = (ot >> 2) & 3;
    let mut swz = [0u32, 1, 2, 3];
    let mut mask = 0xFu8;
    if sel == SEL_SWIZZLE {
        swz = [(ot >> 4) & 3, (ot >> 6) & 3, (ot >> 8) & 3, (ot >> 10) & 3];
        mask = 0xF;
    } else if sel == SEL_ONE {
        let c = (ot >> 4) & 3;
        swz = [c, c, c, c];
        mask = 0xF;
    } else if sel == SEL_MASK {
        mask = ((ot >> 4) & 0xF) as u8;
    }
    let file = (ot >> 12) & 0xFF;
    let ndim = (ot >> 20) & 3;
    let reps = [(ot >> 22) & 7, (ot >> 25) & 7, (ot >> 28) & 7];
    let mut modifier = MOD_NONE;
    if ot & 0x8000_0000 != 0 {
        if q < stop {
            let ex = t[q]; q += 1;
            if ex & 0x3F == 1 { modifier = (ex >> 6) & 0xFF; }
            while ex & 0x8000_0000 != 0 && q < stop { let e2 = t[q]; q += 1; if e2 & 0x8000_0000 == 0 { break; } }
        }
    }
    let mut idx = [Idx { imm: 0, rel: false, rel_file: 0, rel_reg: 0, rel_comp: 0 }; 3];
    let nd: usize = match file {
        T_CB => 2,
        T_INDEXABLE_TEMP => 2,
        T_IMM32 | T_IMM64 => 0,
        _ => if ndim == 0 { 1 } else { (ndim + 1) as usize },
    };
    let nd = nd.min(3);
    for k in 0..nd {
        let r = reps[k];
        if r == IX_IMM32 || r == IX_IMM64 {
            if q >= stop { return None; }
            idx[k].imm = t[q]; q += 1;
            if r == IX_IMM64 { q += 1; }
        } else if r == IX_REL || r == IX_IMM32_REL || r == IX_IMM64_REL {
            if q >= stop { return None; }
            let rt = t[q]; q += 1;
            let rfile = (rt >> 12) & 0xFF;
            let rreg;
            let rcomp = (rt >> 4) & 3;
            // relative indices are always a 2-component temp reference
            if q >= stop { return None; }
            rreg = t[q]; q += 1;
            idx[k].rel = true;
            idx[k].rel_file = rfile;
            idx[k].rel_reg = rreg;
            idx[k].rel_comp = rcomp;
            if r != IX_REL {
                if q >= stop { return None; }
                idx[k].imm = t[q]; q += 1;
                if r == IX_IMM64_REL { q += 1; }
            }
        }
    }
    let mut imm = Vec::new();
    if file == T_IMM32 {
        for _ in 0..4 { if q < stop { imm.push(t[q]); q += 1; } }
    } else if file == T_IMM64 {
        for _ in 0..8 { if q < stop { imm.push(t[q]); q += 1; } }
    }
    Some((Operand { file, ndim, idx, sel, swz, mask, ncomp, modifier, imm }, q))
}

// ---------------------------------------------------------------------------
// execution
// ---------------------------------------------------------------------------

/// A texture bound to a `t#` slot for one draw.
#[derive(Clone)]
pub struct TexBind {
    pub surf: Surface,
    pub filter: u32,
    pub addr_u: u32,
    pub addr_v: u32,
    pub max_lod: f32,
}

/// Everything the shader can read besides its own registers.
pub struct Bindings<'a> {
    /// guest addresses of the bound constant buffers (0 = unbound)
    pub cb: &'a [u64],
    pub tex: &'a [Option<TexBind>],
    /// comparison reference for sample_c
    pub cmp_ref: f32,
    /// bound unordered-access views, indexed by `u#` register
    pub uav: &'a [UavBind],
    /// guest base address of this group's shared memory (0 = none)
    pub tgsm: u64,
}

pub struct Vm<'a> {
    pub cpu: &'a Cpu,
    pub sh: &'a Shader,
    pub r: Vec<[u32; 4]>,
    pub x: Vec<Vec<[u32; 4]>>,
    pub v: Vec<[u32; 4]>,
    pub o: Vec<[u32; 4]>,
    pub icb: Vec<[u32; 4]>,
    pub discarded: bool,
    pub depth: Option<f32>,
    pub coverage: u32,
    /// per-invocation system values
    pub vertex_id: u32,
    pub instance_id: u32,
    pub prim_id: u32,
    /// compute system values (SV_DispatchThreadID / GroupID / GroupThreadID)
    pub thread_id: [u32; 3],
    pub group_id: [u32; 3],
    pub group_thread_id: [u32; 3],
    pub group_index: u32,
    /// guest base of this group's shared memory (set by the dispatcher)
    pub tgsm: u64,
    /// buffered 32-bit stores (guest address, value); the dispatcher flushes
    /// these after the invocation returns
    pub writes: Vec<(u64, u32)>,
    pub dropped_writes: u64,
    steps: u64,
}

fn f(x: u32) -> f32 { f32::from_bits(x) }
fn b(x: f32) -> u32 { x.to_bits() }
fn sat(x: f32) -> u32 { b(if x < 0.0 { 0.0 } else if x > 1.0 { 1.0 } else if x.is_nan() { 0.0 } else { x }) }
fn boolmask(v: bool) -> u32 { if v { 0xFFFF_FFFF } else { 0 } }

fn is_int_op(op: u32) -> bool {
    matches!(op, OP_IADD | OP_IMAD | OP_IMUL | OP_IMIN | OP_IMAX | OP_INEG | OP_ISHL
        | OP_ISHR | OP_USHR | OP_IEQ | OP_INE | OP_IGE | OP_ILT | OP_ULT | OP_UGE
        | OP_UMUL | OP_UMAD | OP_UMIN | OP_UMAX | OP_UDIV | OP_AND | OP_OR | OP_XOR
        | OP_NOT | OP_ITOF | OP_UTOF | OP_FTOI | OP_FTOU)
}

impl<'a> Vm<'a> {
    pub fn new(cpu: &'a Cpu, sh: &'a Shader, nin: usize) -> Vm<'a> {
        let nt = (sh.temps as usize).max(1).min(4096);
        let mut x = Vec::new();
        for &(_reg, cnt) in &sh.indexable {
            let n = (cnt as usize).max(1).min(4096);
            x.push(vec![[0u32; 4]; n]);
        }
        let no = 16usize;
        Vm {
            cpu, sh,
            r: vec![[0u32; 4]; nt],
            x,
            v: vec![[0u32; 4]; nin.max(32)],
            o: vec![[0u32; 4]; no],
            icb: Vec::new(),
            discarded: false, depth: None, coverage: 0xFFFF_FFFF,
            vertex_id: 0, instance_id: 0, prim_id: 0,
            thread_id: [0; 3], group_id: [0; 3], group_thread_id: [0; 3], group_index: 0,
            tgsm: 0, writes: Vec::new(), dropped_writes: 0,
            steps: 0,
        }
    }

    fn rel_val(&self, i: &Idx) -> u32 {
        if !i.rel { return 0; }
        let reg = i.rel_reg as usize;
        let c = i.rel_comp as usize;
        match i.rel_file {
            T_TEMP => self.r.get(reg).map(|v| v[c]).unwrap_or(0),
            T_INDEXABLE_TEMP => self.x.get(reg).and_then(|a| a.get(0)).map(|v| v[c]).unwrap_or(0),
            T_INPUT => self.v.get(reg).map(|v| v[c]).unwrap_or(0),
            T_CB => 0,
            _ => 0,
        }
    }

    fn index(&self, i: &Idx) -> usize {
        let base = i.imm;
        if i.rel { base.wrapping_add(self.rel_val(i)) as usize } else { base as usize }
    }

    /// Read a source operand into a 4-lane vector, applying swizzle + modifier.
    fn src(&self, o: &Operand, bd: &Bindings, int: bool) -> [u32; 4] {
        let raw: [u32; 4] = match o.file {
            T_TEMP => { let n = self.index(&o.idx[0]); self.r.get(n).copied().unwrap_or([0; 4]) }
            T_INPUT => { let n = self.index(&o.idx[0]); self.v.get(n).copied().unwrap_or([0; 4]) }
            T_OUTPUT => { let n = self.index(&o.idx[0]); self.o.get(n).copied().unwrap_or([0; 4]) }
            T_INDEXABLE_TEMP => {
                let a = self.index(&o.idx[0]);
                let n = self.index(&o.idx[1]);
                self.x.get(a).and_then(|v| v.get(n)).copied().unwrap_or([0; 4])
            }
            T_IMM32 => {
                let mut v = [0u32; 4];
                for k in 0..4 { v[k] = o.imm.get(k).copied().unwrap_or(0); }
                v
            }
            T_IMM64 => {
                let mut v = [0u32; 4];
                for k in 0..4 { v[k] = o.imm.get(k * 2).copied().unwrap_or(0); }
                v
            }
            T_CB => {
                let slot = self.index(&o.idx[0]);
                let row = self.index(&o.idx[1]);
                let base = bd.cb.get(slot).copied().unwrap_or(0);
                if base == 0 { [0; 4] }
                else {
                    let a = base + (row as u64) * 16;
                    [self.cpu.mem.load32(a), self.cpu.mem.load32(a + 4),
                     self.cpu.mem.load32(a + 8), self.cpu.mem.load32(a + 12)]
                }
            }
            T_ICB => {
                let n = self.index(&o.idx[0]);
                self.icb.get(n).copied().unwrap_or([0; 4])
            }
            T_PRIMID => [self.prim_id, 0, 0, 0],
            T_RASTERIZER => [0, 0, 0, 0],
            T_COVERAGE => [self.coverage, 0, 0, 0],
            T_THREAD_ID => [self.thread_id[0], self.thread_id[1], self.thread_id[2], 1],
            T_TGSM => {
                let reg = self.index(&o.idx[0]);
                let elem = self.index(&o.idx[1]);
                let a = self.tgsm_addr(bd, reg as u32, elem as u32, 0);
                if a == 0 { [0; 4] }
                else { [self.mem32(a), self.mem32(a + 4), self.mem32(a + 8), self.mem32(a + 12)] }
            }
            _ => [0; 4],
        };
        let mut out = [0u32; 4];
        for k in 0..4 { out[k] = raw[o.swz[k] as usize]; }
        if o.modifier != MOD_NONE {
            for k in 0..4 {
                let v = out[k];
                out[k] = match o.modifier {
                    MOD_NEG => if int { (v as i32).wrapping_neg() as u32 } else { v ^ 0x8000_0000 },
                    MOD_ABS => if int { (v as i32).wrapping_abs() as u32 } else { v & 0x7FFF_FFFF },
                    MOD_ABSNEG => if int { (v as i32).wrapping_abs().wrapping_neg() as u32 }
                                  else { (v & 0x7FFF_FFFF) | 0x8000_0000 },
                    _ => v,
                };
            }
        }
        out
    }

    fn dst_write(&mut self, o: &Operand, v: [u32; 4], saturate: bool) {
        let mut val = v;
        if saturate { for k in 0..4 { val[k] = sat(f(val[k])); } }
        match o.file {
            T_TEMP => {
                let n = self.index(&o.idx[0]);
                if n < self.r.len() {
                    for k in 0..4 { if o.mask & (1 << k) != 0 { self.r[n][k] = val[k]; } }
                }
            }
            T_OUTPUT => {
                let n = self.index(&o.idx[0]);
                if n < self.o.len() {
                    for k in 0..4 { if o.mask & (1 << k) != 0 { self.o[n][k] = val[k]; } }
                }
            }
            T_INDEXABLE_TEMP => {
                let a = self.index(&o.idx[0]);
                let n = self.index(&o.idx[1]);
                if a < self.x.len() && n < self.x[a].len() {
                    for k in 0..4 { if o.mask & (1 << k) != 0 { self.x[a][n][k] = val[k]; } }
                }
            }
            T_OUT_DEPTH => { self.depth = Some(f(val[0])); }
            T_COVERAGE => { self.coverage = val[0]; }
            T_TGSM => {
                let reg = self.index(&o.idx[0]);
                let elem = self.index(&o.idx[1]);
                let a = self.tgsm_base(reg as u32, elem as u32);
                if a != 0 {
                    for k in 0..4usize {
                        if o.mask & (1u8 << k) != 0 { self.store32(a + (k as u64) * 4, val[k]); }
                    }
                }
            }
            T_NULL => {}
            _ => {}
        }
    }

    /// `if`/`breakc`/`retc` predicate: every selected component must be nonzero.
    /// A 1-component operand (`ncomp == 0`) or a mask/select-1 operand tests a
    /// single lane; a full 4-component operand requires all four.
    fn nz(&self, o: &Operand, bd: &Bindings) -> bool {
        let v = self.src(o, bd, false);
        let lanes: u8 = if o.sel == SEL_MASK { o.mask }
                        else if o.sel == SEL_ONE { 1 }
                        else { match o.ncomp { 0 => 1, 1 => 3, 2 => 7, _ => 15 } };
        let lanes = if lanes == 0 { 1 } else { lanes };
        for k in 0..4 { if lanes & (1 << k) != 0 && v[k] == 0 { return false; } }
        true
    }

    fn sample(&self, res: &Operand, coord: [u32; 4], bd: &Bindings, lod: f32) -> [u32; 4] {
        let slot = self.index(&res.idx[0]);
        let tb = match bd.tex.get(slot) { Some(Some(t)) => t, _ => return [0, 0, 0, b(1.0)] };
        let s = &tb.surf;
        if s.w == 0 || s.h == 0 { return [0, 0, 0, b(1.0)]; }
        let u = f(coord[0]);
        let v = f(coord[1]);
        let px = sample_surface(self.cpu, s, u, v, tb.filter, tb.addr_u, tb.addr_v, lod);
        [b(((px >> 16) & 0xFF) as f32 / 255.0), b(((px >> 8) & 0xFF) as f32 / 255.0),
         b((px & 0xFF) as f32 / 255.0), b(((px >> 24) & 0xFF) as f32 / 255.0)]
    }

    /// Run the program. Returns false if the invocation hit the step budget.
    /// Read a dword, seeing this invocation's own buffered stores first so
    /// read-after-write inside one invocation behaves like real memory.
    fn mem32(&self, a: u64) -> u32 {
        for &(addr, v) in self.writes.iter().rev() {
            if addr == a { return v; }
        }
        self.cpu.mem.r32(a)
    }

    fn store32(&mut self, a: u64, v: u32) {
        if a == 0 { return; }
        if self.writes.len() >= 262_144 { self.dropped_writes += 1; return; }
        self.writes.push((a, v));
    }

    fn tgsm_at(&self, base: u64, reg: u32, elem: u32, byte: u32) -> u64 {
        if base == 0 { return 0; }
        let mut off = 0u64;
        for d in &self.sh.tgsm {
            if d.reg == reg {
                let st = if d.stride > 0 { d.stride } else { 4 };
                let a = base + off + (elem as u64) * (st as u64) + (byte as u64);
                if a + 4 > base + off + (d.bytes as u64) { return 0; }
                return a;
            }
            off += ((d.bytes as u64) + 15) & !15;
        }
        0
    }

    fn tgsm_base(&self, reg: u32, elem: u32) -> u64 { self.tgsm_at(self.tgsm, reg, elem, 0) }

    fn tgsm_addr(&self, bd: &Bindings, reg: u32, elem: u32, byte: u32) -> u64 {
        let base = if self.tgsm != 0 { self.tgsm } else { bd.tgsm };
        self.tgsm_at(base, reg, elem, byte)
    }

    fn uav_of(&self, bd: &Bindings, o: &Operand) -> UavBind {
        let slot = self.index(&o.idx[0]);
        match bd.uav.get(slot) { Some(u) => u.clone(), None => UavBind::empty() }
    }

    /// Byte address of one UAV element. Out-of-range accesses return 0, which
    /// makes reads yield zero and drops writes — the D3D11 rule.
    fn uav_addr(&self, u: &UavBind, index: u32, byte: u32) -> u64 {
        if u.addr == 0 || u.size == 0 { return 0; }
        let off = if u.flags & UAV_FLAG_RAW != 0 {
            (index as u64) + (byte as u64)
        } else {
            let st = if u.stride > 0 { u.stride } else { typed_elem_size(u.fmt) };
            if u.count > 0 && index >= u.count { return 0; }
            (index as u64) * (st as u64) + (byte as u64)
        };
        if off + 4 > u.size { return 0; }
        u.addr + off
    }

    /// Address of a typed texture UAV element from integer coordinates.
    fn uav_tex_addr(&self, u: &UavBind, x: i32, y: i32) -> u64 {
        if u.addr == 0 || !u.texture { return 0; }
        if x < 0 || y < 0 || x >= u.w as i32 || y >= u.h as i32 { return 0; }
        u.addr + (y as u64) * (u.pitch as u64) + (x as u64) * ((u.bpp / 8) as u64)
    }

    fn uav_load(&self, u: &UavBind, a: u64) -> [u32; 4] {
        if a == 0 { return [0; 4]; }
        match u.fmt {
            41 => [self.mem32(a), 0, 0, 0x3F80_0000],
            42 | 43 => [self.mem32(a), 0, 0, 1],
            28 | 87 | 88 => {
                let p = self.mem32(a);
                let (r, g, bl) = if u.fmt == 28 {
                    ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF)
                } else {
                    (p & 0xFF, (p >> 8) & 0xFF, (p >> 16) & 0xFF)
                };
                [b(r as f32 / 255.0), b(g as f32 / 255.0), b(bl as f32 / 255.0),
                 b(((p >> 24) & 0xFF) as f32 / 255.0)]
            }
            _ => [self.mem32(a), self.mem32(a + 4), self.mem32(a + 8), self.mem32(a + 12)],
        }
    }

    fn uav_store(&mut self, u: &UavBind, a: u64, v: [u32; 4], mask: u8) {
        if a == 0 { return; }
        match u.fmt {
            41 | 42 | 43 => { if mask & 1 != 0 { self.store32(a, v[0]); } }
            28 | 87 | 88 => {
                let q = |x: u32| -> u32 {
                    let t = f(x) * 255.0;
                    if t <= 0.0 { 0 } else if t >= 255.0 { 255 } else { t as u32 }
                };
                let mut p = self.mem32(a);
                let order = if u.fmt == 28 { [16u32, 8, 0, 24] } else { [0u32, 8, 16, 24] };
                for k in 0..4usize {
                    if mask & (1 << k) != 0 {
                        let sh = order[k];
                        p = (p & !(0xFFu32 << sh)) | (q(v[k]) << sh);
                    }
                }
                self.store32(a, p);
            }
            _ => {
                for k in 0..4usize {
                    if mask & (1 << k) != 0 { self.store32(a + (k as u64) * 4, v[k]); }
                }
            }
        }
    }

    /// One dword read-modify-write. Invocations run to completion in order, so
    /// the buffered store log gives every later invocation the updated value.
    fn atomic(&mut self, a: u64, op: u32, val: u32, cmp: u32) -> u32 {
        if a == 0 { return 0; }
        let old = self.mem32(a);
        let new = match op {
            OP_ATOMIC_AND | OP_IMM_ATOMIC_AND => old & val,
            OP_ATOMIC_OR | OP_IMM_ATOMIC_OR => old | val,
            OP_ATOMIC_XOR | OP_IMM_ATOMIC_XOR => old ^ val,
            OP_ATOMIC_IADD | OP_IMM_ATOMIC_IADD => (old as i32).wrapping_add(val as i32) as u32,
            OP_ATOMIC_IMAX | OP_IMM_ATOMIC_IMAX => (old as i32).max(val as i32) as u32,
            OP_ATOMIC_IMIN | OP_IMM_ATOMIC_IMIN => (old as i32).min(val as i32) as u32,
            OP_ATOMIC_UMAX | OP_IMM_ATOMIC_UMAX => old.max(val),
            OP_ATOMIC_UMIN | OP_IMM_ATOMIC_UMIN => old.min(val),
            OP_IMM_ATOMIC_EXCH => val,
            OP_ATOMIC_CMP_STORE | OP_IMM_ATOMIC_CMP_EXCH => { if old == cmp { val } else { old } }
            _ => old,
        };
        self.store32(a, new);
        old
    }

    fn imm_of(&self, o: &Operand, bd: &Bindings) -> u32 {
        if o.file == T_IMM32 { o.imm.get(0).copied().unwrap_or(0) } else { self.src(o, bd, true)[0] }
    }

    /// Execute one UAV / atomic / sync instruction (opcodes 163..=190).
    fn uav_op(&mut self, ins: &Instr, bd: &Bindings) {
        let op = ins.op;
        let ops = &ins.ops;
        // Threads run sequentially to completion, so group-shared memory is
        // already coherent at every barrier; nothing to synchronise.
        if op == OP_SYNC { return; }
        if ops.is_empty() { return; }
        let ui = match ops.iter().position(|o| o.file == T_UAV) { Some(i) => i, None => return };
        let u = self.uav_of(bd, &ops[ui]);
        let last = ops.len() - 1;

        // ---- append / consume: operate on the hidden counter ----
        if op == OP_IMM_ATOMIC_ALLOC || op == OP_IMM_ATOMIC_CONSUME {
            if u.counter == 0 { self.dst_write(&ops[0], [0; 4], false); return; }
            let old = self.mem32(u.counter);
            let (res, next) = if op == OP_IMM_ATOMIC_ALLOC {
                (old, old.wrapping_add(1))
            } else {
                (old.wrapping_sub(1), old.wrapping_sub(1))
            };
            self.store32(u.counter, next);
            self.dst_write(&ops[0], [res, 0, 0, 0], false);
            return;
        }

        // ---- loads ----
        if op == OP_LD_UAV_TYPED || op == OP_LD_RAW || op == OP_LD_STRUCTURED {
            if ops.len() < 3 { return; }
            let coord = self.src(&ops[1], bd, true);
            let a = if u.texture {
                self.uav_tex_addr(&u, coord[0] as i32, coord[1] as i32)
            } else {
                let byte = if ui >= 3 { self.imm_of(&ops[2], bd) }
                           else if u.stride > 0 { coord[1] } else { 0 };
                self.uav_addr(&u, coord[0], byte)
            };
            let v = self.uav_load(&u, a);
            self.dst_write(&ops[0], v, false);
            return;
        }

        // ---- stores ----
        if op == OP_STORE_UAV_TYPED || op == OP_STORE_RAW || op == OP_STORE_STRUCTURED {
            if ops.len() < 3 { return; }
            let coord = self.src(&ops[1], bd, true);
            let val = self.src(&ops[last], bd, false);
            let a = if u.texture {
                self.uav_tex_addr(&u, coord[0] as i32, coord[1] as i32)
            } else {
                let byte = if ops.len() >= 4 { self.imm_of(&ops[2], bd) }
                           else if u.stride > 0 { coord[1] } else { 0 };
                self.uav_addr(&u, coord[0], byte)
            };
            let mask = if ops[0].mask != 0 { ops[0].mask } else { 0xF };
            self.uav_store(&u, a, val, mask);
            return;
        }

        // ---- atomics ----
        if ops.len() <= ui + 1 { return; }
        let coord = self.src(&ops[ui + 1], bd, true);
        let vi = ui + 2;
        let byte = if u.stride > 0 { coord[1] } else { 0 };
        let a = if u.texture {
            self.uav_tex_addr(&u, coord[0] as i32, coord[1] as i32)
        } else {
            self.uav_addr(&u, coord[0], byte)
        };
        let is_cmp = op == OP_ATOMIC_CMP_STORE || op == OP_IMM_ATOMIC_CMP_EXCH;
        let (cmp, val) = if is_cmp && ops.len() >= 2 {
            let c = self.src(&ops[last - 1], bd, true);
            let v = self.src(&ops[last], bd, true);
            (c[0], v[0])
        } else if vi <= last {
            (0, self.src(&ops[vi], bd, true)[0])
        } else { (0, 0) };
        let old = self.atomic(a, op, val, cmp);
        // the imm_atomic_* forms return the previous value in operand 0
        if ui == 1 { self.dst_write(&ops[0], [old, 0, 0, 0], false); }
    }

    pub fn run(&mut self, bd: &Bindings) -> bool {
        let n = self.sh.code.len();
        let mut pc = 0usize;
        // (active, else-taken) per nesting level; loop frames carry counters
        let mut cond: Vec<bool> = Vec::new();
        let mut loops: Vec<(usize, u32, u32)> = Vec::new();
        let mut done = false;
        while pc < n && !done {
            self.steps += 1;
            if self.steps > 2_000_000 { return false; }
            let ins = &self.sh.code[pc];
            let op = ins.op;
            let int = is_int_op(op);
            let active = cond.iter().all(|&c| c);
            // flow control is evaluated even in inactive regions
            match op {
                OP_IF => {
                    let t = active && !ins.ops.is_empty() && self.nz(&ins.ops[0], bd);
                    cond.push(t);
                    if !t {
                        // entering an else body: that region runs when the
                        // enclosing region is active
                        if ins.target2 != ins.target {
                            if let Some(c) = cond.last_mut() { *c = active; }
                        }
                        pc = ins.target2; continue;
                    }
                    pc += 1; continue;
                }
                OP_ELSE => {
                    // the then-branch finished: deactivate and fall to endif
                    if let Some(c) = cond.last_mut() { *c = false; }
                    pc = ins.target; continue;
                }
                OP_ENDIF => { cond.pop(); pc += 1; continue; }
                OP_LOOP => {
                    let a = ins.extra.get(0).copied().unwrap_or(0);
                    let mx = ins.extra.get(1).copied().unwrap_or(64);
                    loops.push((pc, a, mx));
                    cond.push(active);
                    pc += 1; continue;
                }
                OP_ENDLOOP => {
                    cond.pop();
                    if let Some(&mut (start, ref mut it, mx)) = loops.last_mut() {
                        *it += 1;
                        if *it < mx.max(1) { pc = start + 1; continue; }
                    }
                    loops.pop();
                    pc += 1; continue;
                }
                OP_BREAK => {
                    let t = ins.target;
                    // unwind to the matching endloop
                    while let Some(&(start, _, _)) = loops.last() {
                        if start == t { break; }
                        loops.pop(); cond.pop();
                    }
                    if !loops.is_empty() { loops.pop(); cond.pop(); pc = self.sh.code[t].target; }
                    else { pc += 1; }
                    continue;
                }
                OP_BREAKC => {
                    let take = active && !ins.ops.is_empty() && self.nz(&ins.ops[0], bd);
                    if take {
                        let t = ins.target;
                        while let Some(&(start, _, _)) = loops.last() {
                            if start == t { break; }
                            loops.pop(); cond.pop();
                        }
                        if !loops.is_empty() { loops.pop(); cond.pop(); pc = self.sh.code[t].target; continue; }
                    }
                    pc += 1; continue;
                }
                OP_CONTINUE => {
                    if let Some(&(start, _, _)) = loops.last() { pc = self.sh.code[start].target; }
                    else { pc += 1; }
                    continue;
                }
                OP_CONTINUEC => {
                    let take = active && !ins.ops.is_empty() && self.nz(&ins.ops[0], bd);
                    if take {
                        if let Some(&(start, _, _)) = loops.last() { pc = self.sh.code[start].target; continue; }
                    }
                    pc += 1; continue;
                }
                OP_RET => { done = true; continue; }
                OP_RETC => {
                    if active && !ins.ops.is_empty() && self.nz(&ins.ops[0], bd) { done = true; }
                    pc += 1; continue;
                }
                OP_NOP | OP_LABEL | OP_DCL_GLOBAL_FLAGS => { pc += 1; continue; }
                OP_SWITCH => { cond.push(active); pc += 1; continue; }
                OP_ENDSWITCH => { cond.pop(); pc += 1; continue; }
                OP_CASE | OP_DEFAULT => { pc += 1; continue; }
                _ => {}
            }
            // UAV loads/stores, atomics and barriers are executable even though
            // their opcode numbers sit above the declaration block
            if op >= OP_LD_UAV_TYPED && op <= OP_SYNC {
                if active && !self.discarded { self.uav_op(ins, bd); }
                pc += 1; continue;
            }
            if op >= OP_DCL_RESOURCE {
                if op == OP_DCL_CONSTANT_BUFFER && !ins.ops.is_empty() {
                    // immediate constant buffer form: payload words follow
                }
                pc += 1; continue;
            }
            if !active || self.discarded { pc += 1; continue; }
            if ins.ops.is_empty() {
                if op == OP_DISCARD { self.discarded = true; }
                pc += 1; continue;
            }
            // operand 0 is the destination; sources start at operand 1
            let dst = &ins.ops[0];
            let a = if ins.ops.len() > 1 { self.src(&ins.ops[1], bd, int) } else { [0; 4] };
            let s1 = if ins.ops.len() > 2 { self.src(&ins.ops[2], bd, int) } else { [0; 4] };
            let s2 = if ins.ops.len() > 3 { self.src(&ins.ops[3], bd, int) } else { [0; 4] };
            let s3 = if ins.ops.len() > 4 { self.src(&ins.ops[4], bd, int) } else { [0; 4] };
            let mut res = [0u32; 4];
            let mut wrote = true;
            match op {
                OP_MOV => res = a,
                OP_ADD => for k in 0..4 { res[k] = b(f(a[k]) + f(s1[k])); },
                OP_MUL => for k in 0..4 { res[k] = b(f(a[k]) * f(s1[k])); },
                OP_MAD => for k in 0..4 { res[k] = b(f(a[k]) * f(s1[k]) + f(s2[k])); },
                OP_DIV => for k in 0..4 { res[k] = b(f(a[k]) / f(s1[k])); },
                OP_DP2 => { let d = f(a[0]) * f(s1[0]) + f(a[1]) * f(s1[1]); res = [b(d); 4]; }
                OP_DP3 => { let d = f(a[0]) * f(s1[0]) + f(a[1]) * f(s1[1]) + f(a[2]) * f(s1[2]); res = [b(d); 4]; }
                OP_DP4 => { let mut d = 0f32; for k in 0..4 { d += f(a[k]) * f(s1[k]); } res = [b(d); 4]; }
                OP_MIN => for k in 0..4 { let x = f(a[k]); let y = f(s1[k]); res[k] = b(if x < y { x } else { y }); },
                OP_MAX => for k in 0..4 { let x = f(a[k]); let y = f(s1[k]); res[k] = b(if x > y { x } else { y }); },
                OP_MOVC => for k in 0..4 { res[k] = if a[k] != 0 { s1[k] } else { s2[k] }; },
                OP_FRC => for k in 0..4 { let x = f(a[k]); res[k] = b(x - x.trunc()); },
                OP_EXP => for k in 0..4 { res[k] = b(2f32.powf(f(a[k]))); },
                OP_LOG => for k in 0..4 { res[k] = b(f(a[k]).abs().log2()); },
                OP_SQRT => for k in 0..4 { res[k] = b(f(a[k]).sqrt()); },
                OP_RSQ => for k in 0..4 { res[k] = b(1.0 / f(a[k]).sqrt()); },
                OP_ROUND_NE => for k in 0..4 { let x = f(a[k]); let r = x.round(); res[k] = b(if (x - x.trunc()).abs() == 0.5 { if r % 2.0 != 0.0 { r - x.signum() } else { r } } else { r }); },
                OP_ROUND_NI => for k in 0..4 { res[k] = b(f(a[k]).floor()); },
                OP_ROUND_PI => for k in 0..4 { res[k] = b(f(a[k]).ceil()); },
                OP_ROUND_Z => for k in 0..4 { res[k] = b(f(a[k]).trunc()); },
                OP_SINCOS => { res[0] = b(f(a[0]).sin()); res[1] = b(f(a[0]).cos()); }
                OP_LT => for k in 0..4 { res[k] = boolmask(f(a[k]) < f(s1[k])); },
                OP_GE => for k in 0..4 { res[k] = boolmask(f(a[k]) >= f(s1[k])); },
                OP_EQ => for k in 0..4 { res[k] = boolmask(f(a[k]) == f(s1[k])); },
                OP_NE => for k in 0..4 { res[k] = boolmask(f(a[k]) != f(s1[k])); },
                OP_DERIV_RTX | OP_DERIV_RTY => { res = [0; 4]; }
                OP_IADD => for k in 0..4 { res[k] = (a[k] as i32).wrapping_add(s1[k] as i32) as u32; },
                OP_IMAD => for k in 0..4 { res[k] = (a[k] as i32).wrapping_mul(s1[k] as i32).wrapping_add(s2[k] as i32) as u32; },
                OP_IMUL => {
                    let lo = (a[0] as i32 as i64).wrapping_mul(s1[0] as i32 as i64);
                    res[0] = lo as u32; res[1] = (lo >> 32) as u32;
                }
                OP_UMUL => {
                    let lo = (a[0] as u64).wrapping_mul(s1[0] as u64);
                    res[0] = lo as u32; res[1] = (lo >> 32) as u32;
                }
                OP_UMAD => {
                    let p = (a[0] as u64).wrapping_mul(s1[0] as u64).wrapping_add(s2[0] as u64);
                    res[0] = p as u32; res[1] = (p >> 32) as u32;
                }
                OP_IMIN => for k in 0..4 { res[k] = (a[k] as i32).min(s1[k] as i32) as u32; },
                OP_IMAX => for k in 0..4 { res[k] = (a[k] as i32).max(s1[k] as i32) as u32; },
                OP_UMIN => for k in 0..4 { res[k] = a[k].min(s1[k]); },
                OP_UMAX => for k in 0..4 { res[k] = a[k].max(s1[k]); },
                OP_INEG => for k in 0..4 { res[k] = (a[k] as i32).wrapping_neg() as u32; },
                OP_ISHL => for k in 0..4 { res[k] = a[k].wrapping_shl(s1[k] & 31); },
                OP_ISHR => for k in 0..4 { res[k] = ((a[k] as i32).wrapping_shr(s1[k] & 31)) as u32; },
                OP_USHR => for k in 0..4 { res[k] = a[k].wrapping_shr(s1[k] & 31); },
                OP_IEQ => for k in 0..4 { res[k] = boolmask(a[k] == s1[k]); },
                OP_INE => for k in 0..4 { res[k] = boolmask(a[k] != s1[k]); },
                OP_IGE => for k in 0..4 { res[k] = boolmask((a[k] as i32) >= (s1[k] as i32)); },
                OP_ILT => for k in 0..4 { res[k] = boolmask((a[k] as i32) < (s1[k] as i32)); },
                OP_ULT => for k in 0..4 { res[k] = boolmask(a[k] < s1[k]); },
                OP_UGE => for k in 0..4 { res[k] = boolmask(a[k] >= s1[k]); },
                OP_UDIV => { if s1[0] == 0 { res = [0xFFFF_FFFF; 4]; } else { res[0] = a[0] / s1[0]; res[1] = a[0] % s1[0]; } }
                OP_AND => for k in 0..4 { res[k] = a[k] & s1[k]; },
                OP_OR => for k in 0..4 { res[k] = a[k] | s1[k]; },
                OP_XOR => for k in 0..4 { res[k] = a[k] ^ s1[k]; },
                OP_NOT => for k in 0..4 { res[k] = !a[k]; },
                OP_ITOF => for k in 0..4 { res[k] = b(a[k] as i32 as f32); },
                OP_UTOF => for k in 0..4 { res[k] = b(a[k] as f32); },
                OP_FTOI => for k in 0..4 { res[k] = f(a[k]) as i32 as u32; },
                OP_FTOU => for k in 0..4 { res[k] = f(a[k]) as u32; },
                OP_SAMPLE | OP_SAMPLE_L | OP_SAMPLE_B | OP_SAMPLE_D | OP_SAMPLE_C | OP_SAMPLE_C_LZ => {
                    // operands: dst, coord, resource, sampler [, lod/deriv/cmp]
                    if ins.ops.len() < 4 { wrote = false; }
                    else {
                        let lod = if op == OP_SAMPLE_L { f(s3[0]) } else { 0.0 };
                        let mut c = a;
                        if op == OP_SAMPLE_C || op == OP_SAMPLE_C_LZ {
                            c[3] = s2[0];
                        }
                        res = self.sample(&ins.ops[2], c, bd, lod);
                        if op == OP_SAMPLE_C || op == OP_SAMPLE_C_LZ {
                            let pass = f(res[0]) >= bd.cmp_ref;
                            res = [b(if pass { 1.0 } else { 0.0 }); 4];
                        }
                        self.dst_write(dst, res, ins.sat);
                        wrote = false;
                    }
                }
                OP_LD => {
                    // dst, integer coord, resource [, sample index]
                    if ins.ops.len() < 3 { wrote = false; }
                    else {
                        let slot = self.index(&ins.ops[2].idx[0]);
                        match bd.tex.get(slot) { Some(Some(t)) => {
                            let s = &t.surf;
                            let x = (a[0] as i32).max(0).min(s.w as i32 - 1) as u32;
                            let y = (a[1] as i32).max(0).min(s.h as i32 - 1) as u32;
                            let px = read_px(&self.cpu.mem, s.addr, s.pitch, x, y, s.bpp, s.masks, s.palette);
                            res = [b(((px >> 16) & 0xFF) as f32 / 255.0), b(((px >> 8) & 0xFF) as f32 / 255.0),
                                   b((px & 0xFF) as f32 / 255.0), b(((px >> 24) & 0xFF) as f32 / 255.0)];
                        } _ => { res = [0, 0, 0, b(1.0)]; } }
                        self.dst_write(dst, res, ins.sat);
                        wrote = false;
                    }
                }
                OP_RESINFO => {
                    if ins.ops.len() >= 3 {
                        let slot = self.index(&ins.ops[2].idx[0]);
                        match bd.tex.get(slot) { Some(Some(t)) => {
                            res = [b(t.surf.w as f32), b(t.surf.h as f32), b(1.0), b(0.0)];
                        } _ => {} }
                    }
                }
                OP_SAMPLE_INFO => { res = [0, 0, 0, 0xFFFF_FFFF]; }
                OP_LOD => { res = [0; 4]; }
                OP_DISCARD => { self.discarded = true; wrote = false; }
                OP_EMIT | OP_CUT | OP_EMITTHENCUT => { wrote = false; }
                _ => { wrote = false; }
            }
            if wrote { self.dst_write(dst, res, ins.sat); }
            pc += 1;
        }
        true
    }
}

/// Address-mode wrap + point/bilinear fetch from a guest surface.
pub fn sample_surface(cpu: &Cpu, s: &Surface, u: f32, v: f32, filter: u32,
                      au: u32, av: u32, _lod: f32) -> u32 {
    fn wrap(t: f32, n: u32, mode: u32) -> f32 {
        let n = n as f32;
        match mode {
            2 => { let x = t - t.floor(); x * n }                       // WRAP
            3 => { let x = t - t.floor(); if ((t.floor() as i32) & 1) != 0 { (1.0 - x) * n } else { x * n } } // MIRROR
            4 => t.max(0.0).min(1.0) * n,                               // CLAMP
            5 => t.max(-1.0).min(1.0).abs() * n,                        // BORDER (black)
            _ => { let x = t - t.floor(); x * n }
        }
    }
    let fx = wrap(u, s.w, au) - 0.5;
    let fy = wrap(v, s.h, av) - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let tx = fx - x0;
    let ty = fy - y0;
    let get = |x: f32, y: f32| -> u32 {
        let xi = (x as i32).max(0).min(s.w as i32 - 1) as u32;
        let yi = (y as i32).max(0).min(s.h as i32 - 1) as u32;
        read_px(&cpu.mem, s.addr, s.pitch, xi, yi, s.bpp, s.masks, s.palette)
    };
    if filter <= 1 { return get(x0 + 0.5, y0 + 0.5); } // MIN_MAG_MIP_POINT
    let c00 = get(x0, y0); let c10 = get(x0 + 1.0, y0);
    let c01 = get(x0, y0 + 1.0); let c11 = get(x0 + 1.0, y0 + 1.0);
    let mut out = 0u32;
    for sh in [0u32, 8, 16, 24] {
        let a = ((c00 >> sh) & 0xFF) as f32;
        let bb = ((c10 >> sh) & 0xFF) as f32;
        let c = ((c01 >> sh) & 0xFF) as f32;
        let d = ((c11 >> sh) & 0xFF) as f32;
        let top = a + (bb - a) * tx;
        let bot = c + (d - c) * tx;
        let val = top + (bot - top) * ty;
        out |= (val.max(0.0).min(255.0) as u32) << sh;
    }
    out
}

/// Build a minimal DXBC container around a raw SM4/SM5 token stream. Used by the
/// demo generator and by the tests; real games supply blobs from D3DCompile.
pub fn wrap_dxbc(stage_pixel: bool, tokens: &[u32], isgn: &[u8], osgn: &[u8]) -> Vec<u8> {
    let ptype: u32 = if stage_pixel { 0xFFFF_0000 } else { 0xFFFE_0000 };
    wrap_dxbc_stage(ptype, 4, tokens, isgn, osgn)
}

/// Wrap a compute-shader (SM5) token stream. `isgn` carries the system-value
/// inputs (SV_DispatchThreadID / SV_GroupThreadID / SV_GroupID / SV_GroupIndex);
/// compute shaders have no output signature.
pub fn wrap_dxbc_cs(tokens: &[u32], isgn: &[u8]) -> Vec<u8> {
    wrap_dxbc_stage(0x4353_0000, 5, tokens, isgn, &[])
}

/// General DXBC container builder: `ptype` is the program-type halfword
/// (0xFFFE vertex, 0xFFFF pixel, 0x4353 compute) and `major` the shader model.
pub fn wrap_dxbc_stage(ptype: u32, major: u32, tokens: &[u32], isgn: &[u8], osgn: &[u8]) -> Vec<u8> {
    let mut shdr = Vec::new();
    let ver = ptype | ((major & 0xF) << 4);
    shdr.extend_from_slice(&ver.to_le_bytes());
    shdr.extend_from_slice(&((tokens.len() + 2) as u32).to_le_bytes());
    for t in tokens { shdr.extend_from_slice(&t.to_le_bytes()); }
    let mut chunks: Vec<(&[u8], Vec<u8>)> = Vec::new();
    if !isgn.is_empty() { chunks.push((b"ISGN", isgn.to_vec())); }
    if !osgn.is_empty() { chunks.push((b"OSGN", osgn.to_vec())); }
    // SM5 programs live in SHEX; SM4 in SHDR
    let cc: &[u8] = if major >= 5 { b"SHEX" } else { b"SHDR" };
    chunks.push((cc, shdr));
    let n = chunks.len();
    let mut out = Vec::new();
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0u8; 16]);       // digest (unused)
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // total size, patched below
    out.extend_from_slice(&(n as u32).to_le_bytes());
    let mut off = 32 + n * 4;
    let mut offs = Vec::new();
    for (_, d) in &chunks { offs.push(off as u32); off += 8 + d.len(); }
    for o in &offs { out.extend_from_slice(&o.to_le_bytes()); }
    for (cc, d) in &chunks {
        out.extend_from_slice(cc);
        out.extend_from_slice(&(d.len() as u32).to_le_bytes());
        out.extend_from_slice(d);
    }
    let total = out.len() as u32;
    out[24..28].copy_from_slice(&total.to_le_bytes());
    out
}

/// Encode one signature chunk from (name, index, register, mask) tuples.
pub fn build_sig(elems: &[(&str, u32, u32, u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(elems.len() as u32).to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    let mut names = Vec::new();
    let base = 8 + elems.len() * 24;
    let mut offs = Vec::new();
    for &(nm, _, _, _) in elems {
        offs.push((base + names.len()) as u32);
        names.extend_from_slice(nm.as_bytes());
        names.push(0);
    }
    for (i, &(_, idx, reg, mask)) in elems.iter().enumerate() {
        out.extend_from_slice(&offs[i].to_le_bytes());
        out.extend_from_slice(&idx.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());  // system value: undefined
        out.extend_from_slice(&1u32.to_le_bytes());  // component type: float32
        out.extend_from_slice(&reg.to_le_bytes());
        out.push(mask);
        out.push(0xFF);
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&names);
    out
}

// ---- opcode numbering (canonical DXBC OpcodeType order) ----
pub const OP_ADD: u32 = 0;
pub const OP_AND: u32 = 1;
pub const OP_BREAK: u32 = 2;
pub const OP_BREAKC: u32 = 3;
pub const OP_CALL: u32 = 4;
pub const OP_CALLC: u32 = 5;
pub const OP_CASE: u32 = 6;
pub const OP_CONTINUE: u32 = 7;
pub const OP_CONTINUEC: u32 = 8;
pub const OP_CUT: u32 = 9;
pub const OP_DEFAULT: u32 = 10;
pub const OP_DERIV_RTX: u32 = 11;
pub const OP_DERIV_RTY: u32 = 12;
pub const OP_DISCARD: u32 = 13;
pub const OP_DIV: u32 = 14;
pub const OP_DP2: u32 = 15;
pub const OP_DP3: u32 = 16;
pub const OP_DP4: u32 = 17;
pub const OP_ELSE: u32 = 18;
pub const OP_EMIT: u32 = 19;
pub const OP_EMITTHENCUT: u32 = 20;
pub const OP_ENDIF: u32 = 21;
pub const OP_ENDLOOP: u32 = 22;
pub const OP_ENDSWITCH: u32 = 23;
pub const OP_EQ: u32 = 24;
pub const OP_EXP: u32 = 25;
pub const OP_FRC: u32 = 26;
pub const OP_FTOI: u32 = 27;
pub const OP_FTOU: u32 = 28;
pub const OP_GE: u32 = 29;
pub const OP_IADD: u32 = 30;
pub const OP_IF: u32 = 31;
pub const OP_IEQ: u32 = 32;
pub const OP_IGE: u32 = 33;
pub const OP_ILT: u32 = 34;
pub const OP_IMAD: u32 = 35;
pub const OP_IMAX: u32 = 36;
pub const OP_IMIN: u32 = 37;
pub const OP_IMUL: u32 = 38;
pub const OP_INE: u32 = 39;
pub const OP_INEG: u32 = 40;
pub const OP_ISHL: u32 = 41;
pub const OP_ISHR: u32 = 42;
pub const OP_ITOF: u32 = 43;
pub const OP_LABEL: u32 = 44;
pub const OP_LD: u32 = 45;
pub const OP_LD_MS: u32 = 46;
pub const OP_LOG: u32 = 47;
pub const OP_LOOP: u32 = 48;
pub const OP_LT: u32 = 49;
pub const OP_MAD: u32 = 50;
pub const OP_MIN: u32 = 51;
pub const OP_MAX: u32 = 52;
pub const OP_CUSTOMDATA: u32 = 53;
pub const OP_MOV: u32 = 54;
pub const OP_MOVC: u32 = 55;
pub const OP_MUL: u32 = 56;
pub const OP_NE: u32 = 57;
pub const OP_NOP: u32 = 58;
pub const OP_NOT: u32 = 59;
pub const OP_OR: u32 = 60;
pub const OP_RESINFO: u32 = 61;
pub const OP_RET: u32 = 62;
pub const OP_RETC: u32 = 63;
pub const OP_ROUND_NE: u32 = 64;
pub const OP_ROUND_NI: u32 = 65;
pub const OP_ROUND_PI: u32 = 66;
pub const OP_ROUND_Z: u32 = 67;
pub const OP_RSQ: u32 = 68;
pub const OP_SAMPLE: u32 = 69;
pub const OP_SAMPLE_C: u32 = 70;
pub const OP_SAMPLE_C_LZ: u32 = 71;
pub const OP_SAMPLE_L: u32 = 72;
pub const OP_SAMPLE_D: u32 = 73;
pub const OP_SAMPLE_B: u32 = 74;
pub const OP_SQRT: u32 = 75;
pub const OP_SWITCH: u32 = 76;
pub const OP_SINCOS: u32 = 77;
pub const OP_UDIV: u32 = 78;
pub const OP_ULT: u32 = 79;
pub const OP_UGE: u32 = 80;
pub const OP_UMUL: u32 = 81;
pub const OP_UMAD: u32 = 82;
pub const OP_UMAX: u32 = 83;
pub const OP_UMIN: u32 = 84;
pub const OP_USHR: u32 = 85;
pub const OP_UTOF: u32 = 86;
pub const OP_XOR: u32 = 87;
pub const OP_DCL_RESOURCE: u32 = 88;
pub const OP_DCL_CONSTANT_BUFFER: u32 = 89;
pub const OP_DCL_SAMPLER: u32 = 90;
pub const OP_DCL_INDEX_RANGE: u32 = 91;
pub const OP_DCL_GS_OUTPUT_PRIMITIVE_TOPOLOGY: u32 = 92;
pub const OP_DCL_GS_INPUT_PRIMITIVE: u32 = 93;
pub const OP_DCL_MAX_OUTPUT_VERTEX_COUNT: u32 = 94;
pub const OP_DCL_INPUT: u32 = 95;
pub const OP_DCL_INPUT_SGV: u32 = 96;
pub const OP_DCL_INPUT_SIV: u32 = 97;
pub const OP_DCL_INPUT_PS: u32 = 98;
pub const OP_DCL_INPUT_PS_SGV: u32 = 99;
pub const OP_DCL_INPUT_PS_SIV: u32 = 100;
pub const OP_DCL_OUTPUT: u32 = 101;
pub const OP_DCL_OUTPUT_SGV: u32 = 102;
pub const OP_DCL_OUTPUT_SIV: u32 = 103;
pub const OP_DCL_TEMPS: u32 = 104;
pub const OP_DCL_INDEXABLE_TEMP: u32 = 105;
pub const OP_DCL_GLOBAL_FLAGS: u32 = 106;
pub const OP_RESERVED0: u32 = 107;
pub const OP_LOD: u32 = 108;
pub const OP_GATHER4: u32 = 109;
pub const OP_SAMPLE_POS: u32 = 110;
pub const OP_SAMPLE_INFO: u32 = 111;
pub const OP_RESERVED1: u32 = 112;
pub const OP_HS_DECLS: u32 = 113;
pub const OP_HS_CONTROL_POINT_PHASE: u32 = 114;
pub const OP_HS_FORK_PHASE: u32 = 115;
pub const OP_HS_JOIN_PHASE: u32 = 116;
pub const OP_EMIT_STREAM: u32 = 117;
pub const OP_CUT_STREAM: u32 = 118;
pub const OP_EMITTHENCUT_STREAM: u32 = 119;
pub const OP_INTERFACE_CALL: u32 = 120;
pub const OP_BUFINFO: u32 = 121;
pub const OP_DERIV_RTX_COARSE: u32 = 122;
pub const OP_DERIV_RTX_FINE: u32 = 123;
pub const OP_DERIV_RTY_COARSE: u32 = 124;
pub const OP_DERIV_RTY_FINE: u32 = 125;
pub const OP_GATHER4_C: u32 = 126;
pub const OP_GATHER4_PO: u32 = 127;
pub const OP_GATHER4_PO_C: u32 = 128;
pub const OP_RCP: u32 = 129;
pub const OP_F32TOF16: u32 = 130;
pub const OP_F16TOF32: u32 = 131;
pub const OP_UADDC: u32 = 132;
pub const OP_USUBB: u32 = 133;
pub const OP_COUNTBITS: u32 = 134;
pub const OP_FIRSTBIT_HI: u32 = 135;
pub const OP_FIRSTBIT_LO: u32 = 136;
pub const OP_FIRSTBIT_SHI: u32 = 137;
pub const OP_UBFE: u32 = 138;
pub const OP_IBFE: u32 = 139;
pub const OP_BFI: u32 = 140;
pub const OP_BFREV: u32 = 141;
pub const OP_SWAPC: u32 = 142;
pub const OP_DCL_STREAM: u32 = 143;
pub const OP_DCL_FUNCTION_BODY: u32 = 144;
pub const OP_DCL_FUNCTION_TABLE: u32 = 145;
pub const OP_DCL_INTERFACE: u32 = 146;
pub const OP_DCL_INPUT_CONTROL_POINT_COUNT: u32 = 147;
pub const OP_DCL_OUTPUT_CONTROL_POINT_COUNT: u32 = 148;
pub const OP_DCL_TESS_DOMAIN: u32 = 149;
pub const OP_DCL_TESS_PARTITIONING: u32 = 150;
pub const OP_DCL_TESS_OUTPUT_PRIMITIVE: u32 = 151;
pub const OP_DCL_HS_MAX_TESSFACTOR: u32 = 152;
pub const OP_DCL_HS_FORK_PHASE_INSTANCE_COUNT: u32 = 153;
pub const OP_DCL_HS_JOIN_PHASE_INSTANCE_COUNT: u32 = 154;
pub const OP_DCL_THREAD_GROUP: u32 = 155;
pub const OP_DCL_UNORDERED_ACCESS_VIEW_TYPED: u32 = 156;
pub const OP_DCL_UNORDERED_ACCESS_VIEW_RAW: u32 = 157;
pub const OP_DCL_UNORDERED_ACCESS_VIEW_STRUCTURED: u32 = 158;
pub const OP_DCL_THREAD_GROUP_SHARED_MEMORY_RAW: u32 = 159;
pub const OP_DCL_THREAD_GROUP_SHARED_MEMORY_STRUCTURED: u32 = 160;
pub const OP_DCL_RESOURCE_RAW: u32 = 161;
pub const OP_DCL_RESOURCE_STRUCTURED: u32 = 162;
pub const OP_LD_UAV_TYPED: u32 = 163;
pub const OP_STORE_UAV_TYPED: u32 = 164;
pub const OP_LD_RAW: u32 = 165;
pub const OP_STORE_RAW: u32 = 166;
pub const OP_LD_STRUCTURED: u32 = 167;
pub const OP_STORE_STRUCTURED: u32 = 168;
pub const OP_ATOMIC_AND: u32 = 169;
pub const OP_ATOMIC_OR: u32 = 170;
pub const OP_ATOMIC_XOR: u32 = 171;
pub const OP_ATOMIC_CMP_STORE: u32 = 172;
pub const OP_ATOMIC_IADD: u32 = 173;
pub const OP_ATOMIC_IMAX: u32 = 174;
pub const OP_ATOMIC_IMIN: u32 = 175;
pub const OP_ATOMIC_UMAX: u32 = 176;
pub const OP_ATOMIC_UMIN: u32 = 177;
pub const OP_IMM_ATOMIC_ALLOC: u32 = 178;
pub const OP_IMM_ATOMIC_CONSUME: u32 = 179;
pub const OP_IMM_ATOMIC_IADD: u32 = 180;
pub const OP_IMM_ATOMIC_AND: u32 = 181;
pub const OP_IMM_ATOMIC_OR: u32 = 182;
pub const OP_IMM_ATOMIC_XOR: u32 = 183;
pub const OP_IMM_ATOMIC_EXCH: u32 = 184;
pub const OP_IMM_ATOMIC_CMP_EXCH: u32 = 185;
pub const OP_IMM_ATOMIC_IMAX: u32 = 186;
pub const OP_IMM_ATOMIC_IMIN: u32 = 187;
pub const OP_IMM_ATOMIC_UMAX: u32 = 188;
pub const OP_IMM_ATOMIC_UMIN: u32 = 189;
pub const OP_SYNC: u32 = 190;
pub const OP_DADD: u32 = 191;
pub const OP_DMAX: u32 = 192;
pub const OP_DMIN: u32 = 193;
pub const OP_DMUL: u32 = 194;
pub const OP_DEQ: u32 = 195;
pub const OP_DGE: u32 = 196;
pub const OP_DLT: u32 = 197;
pub const OP_DNE: u32 = 198;
pub const OP_DMOV: u32 = 199;
pub const OP_DMOVC: u32 = 200;
pub const OP_DTOF: u32 = 201;
pub const OP_FTOD: u32 = 202;
pub const OP_EVAL_SNAPPED: u32 = 203;
pub const OP_EVAL_SAMPLE_INDEX: u32 = 204;
pub const OP_EVAL_CENTROID: u32 = 205;
pub const OP_DCL_GS_INSTANCE_COUNT: u32 = 206;
pub const OP_ABORT: u32 = 207;
pub const OP_DEBUGBREAK: u32 = 208;
pub const OP_RESERVED2: u32 = 209;
pub const OP_DDIV: u32 = 210;
pub const OP_DFMA: u32 = 211;
pub const OP_DRCP: u32 = 212;
pub const OP_MSAD: u32 = 213;
pub const OP_DTOI: u32 = 214;
pub const OP_DTOU: u32 = 215;
pub const OP_ITOD: u32 = 216;
pub const OP_UTOD: u32 = 217;
pub const OP_RESERVED3: u32 = 218;
pub const OP_GATHER4_FEEDBACK: u32 = 219;
pub const OP_GATHER4_C_FEEDBACK: u32 = 220;
pub const OP_GATHER4_PO_FEEDBACK: u32 = 221;
pub const OP_GATHER4_PO_C_FEEDBACK: u32 = 222;
pub const OP_LD_FEEDBACK: u32 = 223;
pub const OP_LD_MS_FEEDBACK: u32 = 224;
pub const OP_LD_UAV_TYPED_FEEDBACK: u32 = 225;
pub const OP_LD_RAW_FEEDBACK: u32 = 226;
pub const OP_LD_STRUCTURED_FEEDBACK: u32 = 227;
pub const OP_SAMPLE_L_FEEDBACK: u32 = 228;
pub const OP_SAMPLE_C_LZ_FEEDBACK: u32 = 229;
pub const OP_SAMPLE_CLAMP_FEEDBACK: u32 = 230;
pub const OP_SAMPLE_B_CLAMP_FEEDBACK: u32 = 231;
pub const OP_SAMPLE_D_CLAMP_FEEDBACK: u32 = 232;
pub const OP_SAMPLE_C_CLAMP_FEEDBACK: u32 = 233;
pub const OP_CHECK_ACCESS_FULLY_MAPPED: u32 = 234;
pub const OP_VENDOR_REMOVED: u32 = 236;
pub const OP_VENDOR_FIRST: u32 = 237;
pub const OP_AMD_READFIRSTLANE: u32 = 238;
pub const OP_AMD_READLANE: u32 = 239;
pub const OP_AMD_LANEID: u32 = 240;
pub const OP_AMD_SWIZZLE: u32 = 241;
pub const OP_AMD_BALLOT: u32 = 242;
pub const OP_AMD_MBCNT: u32 = 243;
pub const OP_AMD_MIN3U: u32 = 244;
pub const OP_AMD_MIN3F: u32 = 245;
pub const OP_AMD_MED3U: u32 = 246;
pub const OP_AMD_MED3F: u32 = 247;
pub const OP_AMD_MAX3U: u32 = 248;
pub const OP_AMD_MAX3F: u32 = 249;
pub const OP_AMD_BARYCOORD: u32 = 250;
pub const OP_AMD_VTXPARAM: u32 = 251;
pub const OP_AMD_GET_VIEWPORTINDEX: u32 = 252;
pub const OP_AMD_GET_RTARRAYSLICE: u32 = 253;
pub const OP_AMD_WAVE_REDUCE: u32 = 254;
pub const OP_AMD_WAVE_SCAN: u32 = 255;
pub const OP_AMD_LOADDWATADDR: u32 = 256;
pub const OP_AMD_GET_DRAWINDEX: u32 = 257;
pub const OP_AMD_U64_ATOMIC: u32 = 258;
pub const OP_AMD_GET_WAVESIZE: u32 = 259;
pub const OP_AMD_GET_BASEINSTANCE: u32 = 260;
pub const OP_AMD_GET_BASEVERTEX: u32 = 261;
pub const OP_NV_SHUFFLE: u32 = 262;
pub const OP_NV_SHUFFLE_UP: u32 = 263;
pub const OP_NV_SHUFFLE_DOWN: u32 = 264;
pub const OP_NV_SHUFFLE_XOR: u32 = 265;
pub const OP_NV_VOTE_ALL: u32 = 266;
pub const OP_NV_VOTE_ANY: u32 = 267;
pub const OP_NV_VOTE_BALLOT: u32 = 268;
pub const OP_NV_GET_LANEID: u32 = 269;
pub const OP_NV_FP16_ATOMIC: u32 = 270;
pub const OP_NV_FP32_ATOMIC: u32 = 271;
pub const OP_NV_GET_THREADLTMASK: u32 = 272;
pub const OP_NV_GET_FOOTPRINT_SINGLELOD: u32 = 273;
pub const OP_NV_U64_ATOMIC: u32 = 274;
pub const OP_NV_MATCH_ANY: u32 = 275;
pub const OP_NV_FOOTPRINT: u32 = 276;
pub const OP_NV_FOOTPRINT_BIAS: u32 = 277;
pub const OP_NV_GET_SHADING_RATE: u32 = 278;
pub const OP_NV_FOOTPRINT_LEVEL: u32 = 279;
pub const OP_NV_FOOTPRINT_GRAD: u32 = 280;
pub const OP_NV_SHUFFLE_GENERIC: u32 = 281;
pub const OP_NV_VPRS_EVAL_ATTRIB_SAMPLE: u32 = 282;
pub const OP_NV_VPRS_EVAL_ATTRIB_SNAPPED: u32 = 283;
pub const OP_DCL_IMMEDIATE_CONSTANT_BUFFER: u32 = 284;
pub const OP_OPAQUE_CUSTOMDATA: u32 = 285;
pub const OP_SHADER_MESSAGE: u32 = 286;


#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::GuestMemory;

    fn tok(op: u32, nops: usize, words: &[u32]) -> Vec<u32> {
        let len = 1 + words.len();
        let mut v = vec![op | ((len as u32) << 24)];
        v.extend_from_slice(words);
        let _ = nops;
        v
    }
    // operand token: temp register n, full xyzw swizzle
    fn temp(n: u32) -> u32 { 3 | (SEL_SWIZZLE << 2) | (0 << 4) | (1 << 6) | (2 << 8) | (3 << 10)
                              | (T_TEMP << 12) | (IX_IMM32 << 22) }
    fn tempw(n: u32) -> Vec<u32> { vec![temp(n) | (0xF << 4) | (SEL_MASK << 2), n] }
    fn imm4(x: u32, y: u32, z: u32, w: u32) -> Vec<u32> {
        let t = 3 | (SEL_SWIZZLE << 2) | (1 << 6) | (2 << 8) | (3 << 10) | (T_IMM32 << 12);
        vec![t, x, y, z, w]
    }

    #[test]
    fn dxbc_parse_roundtrip() {
        // mov o0, v0 ; ret
        let mut t = Vec::new();
        t.extend_from_slice(&tok(OP_MOV, 2, &[0x0000_00F2 | (T_OUTPUT << 12) | (IX_IMM32 << 22), 0,
                                             0x0000_00F3 | (T_INPUT << 12) | (IX_IMM32 << 22), 0]));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let isgn = build_sig(&[("TEXCOORD", 0, 0, 0xF)]);
        let osgn = build_sig(&[("SV_Target", 0, 0, 0xF)]);
        let blob = wrap_dxbc(true, &t, &isgn, &osgn);
        let sh = Shader::parse(&blob).expect("parse");
        assert_eq!(sh.stage, Stage::Pixel);
        assert_eq!(sh.major, 4);
        assert_eq!(sh.code.len(), 2);
        assert_eq!(sh.inputs.len(), 1);
        assert_eq!(sh.inputs[0].name, "TEXCOORD");
        assert_eq!(sh.outputs[0].name, "SV_Target");
    }

    #[test]
    fn dxbc_exec_mov_and_mad() {
        let mut t = Vec::new();
        // mov r0, v0
        let mut w = tempw(0);
        w.push(0x0000_00F3 | (T_INPUT << 12) | (IX_IMM32 << 22)); w.push(0);
        t.extend_from_slice(&tok(OP_MOV, 2, &w));
        // mad r0, r0, imm(2,2,2,2), imm(1,1,1,1)
        let mut w2 = tempw(0);
        w2.push(temp(0)); w2.push(0);
        let mut i2 = imm4(0x4000_0000, 0x4000_0000, 0x4000_0000, 0x4000_0000);
        let mut i3 = imm4(0x3F80_0000, 0x3F80_0000, 0x3F80_0000, 0x3F80_0000);
        w2.append(&mut i2); w2.append(&mut i3);
        t.extend_from_slice(&tok(OP_MAD, 3, &w2));
        // mov o0, r0 ; ret
        let mut w3 = vec![0x0000_00F2 | (T_OUTPUT << 12) | (IX_IMM32 << 22), 0];
        w3.push(temp(0)); w3.push(0);
        t.extend_from_slice(&tok(OP_MOV, 2, &w3));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc(true, &t, &build_sig(&[("TEXCOORD", 0, 0, 0xF)]),
                             &build_sig(&[("SV_Target", 0, 0, 0xF)]));
        let sh = Shader::parse(&blob).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &[], tgsm: 0 };
        let mut vm = Vm::new(&cpu, &sh, 4);
        vm.v[0] = [0x4000_0000, 0x4040_0000, 0x4080_0000, 0x3F80_0000]; // 2,3,4,1
        assert!(vm.run(&bd));
        // 2*2+1=5, 3*2+1=7, 4*2+1=9, 1*2+1=3
        assert_eq!(f(vm.o[0][0]), 5.0);
        assert_eq!(f(vm.o[0][1]), 7.0);
        assert_eq!(f(vm.o[0][2]), 9.0);
        assert_eq!(f(vm.o[0][3]), 3.0);
    }

    #[test]
    fn dxbc_dp4_and_saturate() {
        let mut t = Vec::new();
        // dp4_sat r0.x, v0, v1
        let mut w = vec![0x0000_0012 | (T_TEMP << 12) | (IX_IMM32 << 22), 0];
        w.push(0x0000_00F3 | (T_INPUT << 12) | (IX_IMM32 << 22)); w.push(0);
        w.push(0x0000_00F3 | (T_INPUT << 12) | (IX_IMM32 << 22)); w.push(1);
        let mut tk = tok(OP_DP4, 3, &w);
        tk[0] |= 0x2000; // saturate
        t.extend_from_slice(&tk);
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc(true, &t, &build_sig(&[("A", 0, 0, 0xF), ("B", 0, 1, 0xF)]),
                             &build_sig(&[("SV_Target", 0, 0, 0xF)]));
        let sh = Shader::parse(&blob).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &[], tgsm: 0 };
        let mut vm = Vm::new(&cpu, &sh, 4);
        vm.v[0] = [0x3F80_0000; 4];
        vm.v[1] = [0x4000_0000; 4]; // dot = 8 -> saturated to 1
        assert!(vm.run(&bd));
        assert_eq!(f(vm.r[0][0]), 1.0);
    }

    #[test]
    fn dxbc_if_else_and_loop() {
        // if v1.x  (nonzero) -> r0 = 7 else r0 = 9 ; then loop 3 times adding 1
        let mut t = Vec::new();
        t.extend_from_slice(&tok(OP_IF, 1, &[0x0000_0013 | (T_INPUT << 12) | (IX_IMM32 << 22), 1]));
        let mut wa = tempw(0);
        let mut ia = imm4(0x40E0_0000, 0, 0, 0); // 7.0
        wa.append(&mut ia);
        t.extend_from_slice(&tok(OP_MOV, 2, &wa));
        t.extend_from_slice(&tok(OP_ELSE, 0, &[]));
        let mut wb = tempw(0);
        let mut ib = imm4(0x4110_0000, 0, 0, 0); // 9.0
        wb.append(&mut ib);
        t.extend_from_slice(&tok(OP_MOV, 2, &wb));
        t.extend_from_slice(&tok(OP_ENDIF, 0, &[]));
        t.extend_from_slice(&tok(OP_LOOP, 0, &[0, 3]));
        let mut wc = tempw(0);
        wc.push(temp(0)); wc.push(0);
        let mut ic = imm4(0x3F80_0000, 0, 0, 0);
        wc.append(&mut ic);
        t.extend_from_slice(&tok(OP_ADD, 2, &wc));
        t.extend_from_slice(&tok(OP_ENDLOOP, 0, &[]));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc(true, &t, &build_sig(&[("A", 0, 0, 0xF), ("B", 0, 1, 0xF)]),
                             &build_sig(&[("SV_Target", 0, 0, 0xF)]));
        let sh = Shader::parse(&blob).expect("parse");
        let cpu = Cpu::new(GuestMemory::new());
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &[], tgsm: 0 };
        let mut vm = Vm::new(&cpu, &sh, 4);
        vm.v[1] = [0x3F80_0000, 0, 0, 0];
        assert!(vm.run(&bd));
        assert_eq!(f(vm.r[0][0]), 10.0); // 7 + 3
        let mut vm2 = Vm::new(&cpu, &sh, 4);
        vm2.v[1] = [0, 0, 0, 0];
        assert!(vm2.run(&bd));
        assert_eq!(f(vm2.r[0][0]), 12.0); // 9 + 3
    }

    // ---- stage 18: compute / UAV ----

    /// `u#` operand, full swizzle (so the write mask reads as 0xF)
    fn uavop(n: u32) -> Vec<u32> {
        vec![3 | (SEL_SWIZZLE << 2) | (1 << 6) | (2 << 8) | (3 << 10)
             | (T_UAV << 12) | (IX_IMM32 << 22), n]
    }
    /// `v0.x` — every lane reads component x
    fn vx() -> Vec<u32> {
        vec![3 | (SEL_SWIZZLE << 2) | (T_INPUT << 12) | (IX_IMM32 << 22), 0]
    }
    /// `rN` with a write mask
    fn tw(n: u32, mask: u32) -> Vec<u32> {
        vec![3 | (SEL_MASK << 2) | (mask << 4) | (T_TEMP << 12) | (IX_IMM32 << 22), n]
    }

    /// A compute shader that stores through a raw UAV and then atomically adds
    /// to the same dword, checking that the atomic sees the earlier store.
    #[test]
    fn dxbc_compute_raw_uav_store_and_atomic() {
        let mut t = Vec::new();
        t.extend_from_slice(&tok(OP_DCL_UNORDERED_ACCESS_VIEW_RAW, 0, &uavop(0)));
        t.extend_from_slice(&tok(OP_DCL_THREAD_GROUP, 0, &[4, 1, 1]));
        t.extend_from_slice(&tok(OP_DCL_TEMPS, 0, &[2]));
        // mov r0.x, v0.x ; iadd r0.x, r0.x, l(1)
        let mut w = tw(0, 1); w.extend_from_slice(&vx());
        t.extend_from_slice(&tok(OP_MOV, 0, &w));
        let mut w = tw(0, 1); w.extend_from_slice(&tw(0, 1)); w.extend_from_slice(&imm4(1, 1, 1, 1));
        t.extend_from_slice(&tok(OP_IADD, 0, &w));
        // store_raw u0, v0.x, r0.x
        let mut w = uavop(0); w.extend_from_slice(&vx()); w.extend_from_slice(&tw(0, 1));
        t.extend_from_slice(&tok(OP_STORE_RAW, 0, &w));
        // imm_atomic_iadd r1.x, u0, v0.x, l(2)
        let mut w = tw(1, 1); w.extend_from_slice(&uavop(0)); w.extend_from_slice(&vx());
        w.extend_from_slice(&imm4(2, 2, 2, 2));
        t.extend_from_slice(&tok(OP_IMM_ATOMIC_IADD, 0, &w));
        // store_raw u0, l(16), r1.x   (the value the atomic returned)
        let mut w = uavop(0); w.extend_from_slice(&imm4(16, 0, 0, 0)); w.extend_from_slice(&tw(1, 1));
        t.extend_from_slice(&tok(OP_STORE_RAW, 0, &w));
        t.extend_from_slice(&tok(OP_SYNC, 0, &[]));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));

        let isgn = build_sig(&[("SV_DispatchThreadID", 0, 0, 0x7)]);
        let blob = wrap_dxbc_cs(&t, &isgn);
        let sh = Shader::parse(&blob).expect("parse cs");
        assert_eq!(sh.stage, Stage::Compute);
        assert_eq!(sh.major, 5);
        assert_eq!(sh.group_size, [4, 1, 1]);
        assert_eq!(sh.uavs.len(), 1);
        assert_eq!(sh.uavs[0].kind, 1);

        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.map(0x20_0000, 0x1000);
        let uavs = vec![UavBind::buffer(0x20_0000, 256, 0, 0, UAV_FLAG_RAW)];
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &uavs, tgsm: 0 };
        let mut vm = Vm::new(&cpu, &sh, 4);
        vm.v[0] = [8, 0, 0, 1];
        assert!(vm.run(&bd));
        let writes = std::mem::replace(&mut vm.writes, Vec::new());
        assert_eq!(vm.dropped_writes, 0);
        drop(vm);
        for &(a, v) in &writes { cpu.mem.w32(a, v); }
        assert_eq!(cpu.mem.r32(0x20_0000 + 8), 11);  // 8+1 then +2
        assert_eq!(cpu.mem.r32(0x20_0000 + 16), 9);  // value the atomic returned
    }

    /// Structured UAV addressing uses the stride, and out-of-range stores are
    /// dropped rather than corrupting neighbouring memory.
    #[test]
    fn dxbc_compute_structured_stride_and_bounds() {
        let mut t = Vec::new();
        let mut d = uavop(0); d.push(16); d.push(0);   // stride 16, no flags
        t.extend_from_slice(&tok(OP_DCL_UNORDERED_ACCESS_VIEW_STRUCTURED, 0, &d));
        t.extend_from_slice(&tok(OP_DCL_THREAD_GROUP, 0, &[1, 1, 1]));
        // store_structured u0, v0.x, l(4), l(0xAABBCCDD)
        let mut w = uavop(0); w.extend_from_slice(&vx());
        w.extend_from_slice(&imm4(4, 0, 0, 0));
        w.extend_from_slice(&imm4(0xAABB_CCDD, 0, 0, 0));
        t.extend_from_slice(&tok(OP_STORE_STRUCTURED, 0, &w));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc_cs(&t, &build_sig(&[("SV_DispatchThreadID", 0, 0, 0x7)]));
        let sh = Shader::parse(&blob).expect("parse");
        assert_eq!(sh.uavs[0].kind, 2);
        assert_eq!(sh.uavs[0].stride, 16);

        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.map(0x20_0000, 0x1000);
        // two elements of 16 bytes
        let uavs = vec![UavBind::buffer(0x20_0000, 32, 16, 0, 0)];
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &uavs, tgsm: 0 };
        for (idx, expect) in [(1u32, true), (5u32, false)] {
            let mut vm = Vm::new(&cpu, &sh, 4);
            vm.v[0] = [idx, 0, 0, 1];
            assert!(vm.run(&bd));
            let writes = std::mem::replace(&mut vm.writes, Vec::new());
            drop(vm);
            for &(a, v) in &writes { cpu.mem.w32(a, v); }
            if expect {
                assert_eq!(cpu.mem.r32(0x20_0000 + 16 + 4), 0xAABB_CCDD);
            } else {
                assert_eq!(writes.len(), 0, "out-of-range store must be dropped");
            }
        }
    }

    /// Append/consume counters live in guest memory and move monotonically.
    #[test]
    fn dxbc_compute_append_consume_counter() {
        let mut t = Vec::new();
        t.extend_from_slice(&tok(OP_DCL_UNORDERED_ACCESS_VIEW_RAW, 0, &uavop(0)));
        t.extend_from_slice(&tok(OP_DCL_TEMPS, 0, &[1]));
        // imm_atomic_alloc r0.x, u0
        let mut w = tw(0, 1); w.extend_from_slice(&uavop(0));
        t.extend_from_slice(&tok(OP_IMM_ATOMIC_ALLOC, 0, &w));
        // store_raw u0, l(0), r0.x
        let mut w = uavop(0); w.extend_from_slice(&imm4(0, 0, 0, 0)); w.extend_from_slice(&tw(0, 1));
        t.extend_from_slice(&tok(OP_STORE_RAW, 0, &w));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc_cs(&t, &build_sig(&[("SV_DispatchThreadID", 0, 0, 0x7)]));
        let sh = Shader::parse(&blob).expect("parse");
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.map(0x20_0000, 0x1000);
        cpu.mem.w32(0x20_0100, 0);
        let mut u = UavBind::buffer(0x20_0000, 64, 0, 0, UAV_FLAG_RAW | UAV_FLAG_APPEND);
        u.counter = 0x20_0100;
        let uavs = vec![u];
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &uavs, tgsm: 0 };
        for i in 0..3u32 {
            let mut vm = Vm::new(&cpu, &sh, 4);
            assert!(vm.run(&bd));
            let writes = std::mem::replace(&mut vm.writes, Vec::new());
            drop(vm);
            for &(a, v) in &writes { cpu.mem.w32(a, v); }
            assert_eq!(cpu.mem.r32(0x20_0000), i);
        }
        assert_eq!(cpu.mem.r32(0x20_0100), 3);
    }

    /// Group-shared memory is addressed per register with its declared size.
    #[test]
    fn dxbc_compute_tgsm_layout() {
        let mut t = Vec::new();
        let mut g = vec![3 | (SEL_SWIZZLE << 2) | (1 << 6) | (2 << 8) | (3 << 10)
                         | (T_TGSM << 12) | (IX_IMM32 << 22), 0];
        g.push(64);                                    // 64 bytes of raw TGSM
        t.extend_from_slice(&tok(OP_DCL_THREAD_GROUP_SHARED_MEMORY_RAW, 0, &g));
        t.extend_from_slice(&tok(OP_DCL_TEMPS, 0, &[1]));
        // mov g0[1], l(7,7,7,7)
        let mut dstg = vec![3 | (SEL_MASK << 2) | (0xF << 4) | (T_TGSM << 12)
                            | (1 << 20) | (IX_IMM32 << 22) | (IX_IMM32 << 25), 0, 1];
        dstg.extend_from_slice(&imm4(7, 7, 7, 7));
        t.extend_from_slice(&tok(OP_MOV, 0, &dstg));
        t.extend_from_slice(&tok(OP_RET, 0, &[]));
        let blob = wrap_dxbc_cs(&t, &build_sig(&[("SV_GroupIndex", 0, 0, 0x1)]));
        let sh = Shader::parse(&blob).expect("parse");
        assert_eq!(sh.tgsm.len(), 1);
        assert_eq!(sh.tgsm[0].bytes, 64);
        assert_eq!(sh.tgsm_bytes(), 64);
        let mut cpu = Cpu::new(GuestMemory::new());
        cpu.mem.map(0x20_0000, 0x1000);
        let cb: Vec<u64> = Vec::new();
        let tex: Vec<Option<TexBind>> = Vec::new();
        let uavs: Vec<UavBind> = Vec::new();
        let bd = Bindings { cb: &cb, tex: &tex, cmp_ref: 0.5, uav: &uavs, tgsm: 0x20_0000 };
        let mut vm = Vm::new(&cpu, &sh, 4);
        vm.tgsm = 0x20_0000;
        assert!(vm.run(&bd));
        let writes = std::mem::replace(&mut vm.writes, Vec::new());
        drop(vm);
        for &(a, v) in &writes { cpu.mem.w32(a, v); }
        assert_eq!(cpu.mem.r32(0x20_0000 + 4), 7);
        assert_eq!(cpu.mem.r32(0x20_0000), 0);
    }
}
