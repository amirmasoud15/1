//! Profiling (stage 10): `simorgh profile <exe>` runs a program with hotspot
//! counters enabled and reports where the guest spends its calls — Win32
//! thunk frequencies, the hottest JIT blocks, timing, memory and modules.
//! Zero deps; also available as a library API for tooling (`--json`).

use crate::cpu::Cpu;
use crate::error::Result;
use crate::jit::Jit;
use crate::memory::GuestMemory;
use crate::pe::PeFile;
use crate::win32;

/// A finished profiling run.
pub struct ProfileReport {
    pub steps: u64,
    pub wall_ms: u64,
    pub exit_code: Option<u32>,
    pub mips: f64,
    /// (thunk name, call count), descending.
    pub thunks: Vec<(String, u64)>,
    pub jit_compiles: u64,
    pub jit_hits: u64,
    pub jit_fallbacks: u64,
    pub jit_evictions: u64,
    /// (rip, executions, guest instructions), descending.
    pub hot_blocks: Vec<(u64, u64, u64)>,
    /// (module name, base), load order.
    pub modules: Vec<(String, u64)>,
    pub mem_pages: usize,
    pub unresolved: Vec<String>,
}

impl ProfileReport {
    /// Human-readable report (top `top` thunks and blocks).
    pub fn render(&self, top: usize) -> String {
        let mut s = String::new();
        s.push_str(&format!("steps: {}   wall: {} ms   {:.1} MIPS   exit: {:?}\n",
            self.steps, self.wall_ms, self.mips, self.exit_code));
        s.push_str(&format!("JIT: {} compiles, {} hits, {} fallbacks, {} evictions\n",
            self.jit_compiles, self.jit_hits, self.jit_fallbacks, self.jit_evictions));
        s.push_str(&format!("guest memory: {} pages ({} KiB)\n",
            self.mem_pages, self.mem_pages * 4));
        s.push_str(&format!("modules ({}):\n", self.modules.len()));
        for (name, base) in &self.modules {
            s.push_str(&format!("  {:#010x}  {}\n", base, name));
        }
        let total: u64 = self.thunks.iter().map(|(_, c)| c).sum();
        s.push_str(&format!("Win32 thunk hotspots ({} calls total):\n", total));
        for (name, count) in self.thunks.iter().take(top) {
            let pct = if total > 0 { (*count as f64 / total as f64) * 100.0 } else { 0.0 };
            s.push_str(&format!("  {:>8}  {:5.1}%  {}\n", count, pct, name));
        }
        if !self.hot_blocks.is_empty() {
            s.push_str("hottest JIT blocks:\n");
            for (rip, exec, n) in self.hot_blocks.iter().take(top) {
                s.push_str(&format!("  {:#010x}  exec={:<8} insns={}\n", rip, exec, n));
            }
        }
        if !self.unresolved.is_empty() {
            s.push_str(&format!("unresolved imports: {}\n", self.unresolved.join(", ")));
        }
        s
    }

    /// Minimal JSON (no external serializer).
    pub fn to_json(&self) -> String {
        let mut s = String::from("{");
        s.push_str(&format!("\"steps\":{},\"wall_ms\":{},\"mips\":{:.2},", self.steps, self.wall_ms, self.mips));
        s.push_str(&format!("\"exit_code\":{},", match self.exit_code { Some(c) => c.to_string(), None => "null".into() }));
        s.push_str(&format!("\"jit\":{{\"compiles\":{},\"hits\":{},\"fallbacks\":{},\"evictions\":{}}},",
            self.jit_compiles, self.jit_hits, self.jit_fallbacks, self.jit_evictions));
        s.push_str(&format!("\"mem_pages\":{},", self.mem_pages));
        s.push_str("\"thunks\":[");
        for (i, (name, count)) in self.thunks.iter().enumerate() {
            if i > 0 { s.push(','); }
            s.push_str(&format!("{{\"name\":\"{}\",\"count\":{}}}", json_escape(name), count));
        }
        s.push_str("],\"hot_blocks\":[");
        for (i, (rip, exec, n)) in self.hot_blocks.iter().enumerate() {
            if i > 0 { s.push(','); }
            s.push_str(&format!("{{\"rip\":{},\"exec\":{},\"insns\":{}}}", rip, exec, n));
        }
        s.push_str("],\"modules\":[");
        for (i, (name, base)) in self.modules.iter().enumerate() {
            if i > 0 { s.push(','); }
            s.push_str(&format!("{{\"name\":\"{}\",\"base\":{}}}", json_escape(name), base));
        }
        s.push_str("]}");
        s
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Run raw PE bytes with profiling enabled and build a report.
pub fn run_profiled(raw: Vec<u8>, exe_name: &str, max_steps: u64, top: usize) -> Result<ProfileReport> {
    let pe = PeFile::parse(raw)?;
    let mode = match pe.arch {
        crate::pe::Arch::X64 => 64u8,
        crate::pe::Arch::X86 => 32u8,
        other => return Err(crate::error::Error::Unsupported(format!(
            "guest architecture '{}' is not executable yet", other.name()))),
    };
    let mut cpu = Cpu::new(GuestMemory::new());
    cpu.mode = mode;
    win32::register_builtins(&mut cpu);
    let entry = pe.load_into(&mut cpu.mem);
    cpu.image_base = pe.image_base;
    cpu.exe_path = exe_name.to_string();
    cpu.register_exe_module(exe_name, pe.image_base, pe.size_of_image as u64, &pe);
    let deps: Vec<String> = pe.imports.iter().map(|i| i.dll.to_lowercase()).collect();
    for dep in deps {
        if cpu.find_module(&dep).is_none() && !crate::loader::is_builtin_dll(&dep) {
            let _ = cpu.load_library(&dep);
        }
    }
    let unresolved = win32::resolve_imports(&mut cpu, &pe);
    cpu.mem.map(crate::STACK_TOP - 0x10_0000, 0x10_0000);
    cpu.r[crate::cpu::RSP] = crate::STACK_TOP;
    if mode == 64 { cpu.r[crate::cpu::RCX] = crate::PEB_ADDR; }
    cpu.rip = entry;
    cpu.max_steps = max_steps;
    cpu.profiling = true;
    cpu.init_process(pe.image_base);
    cpu.init_tls_module(&pe, pe.image_base);

    let started = std::time::Instant::now();
    let mut jit = Jit::new();
    let run = crate::jit::run_jit(&mut cpu, &mut jit);
    let wall_ms = started.elapsed().as_millis() as u64;
    // A step-limit fault still yields a useful partial profile.
    let steps = match run { Ok(s) => s, Err(_) => cpu.steps };
    let mips = if wall_ms > 0 { steps as f64 / (wall_ms as f64) / 1000.0 } else { 0.0 };

    let mut thunks: Vec<(String, u64)> = cpu.thunk_counts.iter()
        .map(|(&id, &c)| (win32::thunk_name(id), c)).collect();
    thunks.sort_by(|a, b| b.1.cmp(&a.1));
    let modules: Vec<(String, u64)> = cpu.modules.iter()
        .map(|m| (m.name.clone(), m.base)).collect();
    Ok(ProfileReport {
        steps, wall_ms, exit_code: cpu.exit_code, mips,
        thunks,
        jit_compiles: jit.compiles, jit_hits: jit.hits,
        jit_fallbacks: jit.fallbacks, jit_evictions: jit.evictions,
        hot_blocks: jit.hot_blocks(top),
        modules, mem_pages: cpu.mem.page_count(),
        unresolved,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_hello_iat_counts_thunks() {
        // Reuse the selftest hello-through-IAT image (WriteFile + ExitProcess).
        let msg = b"hi\n";
        let mut code = Vec::new();
        code.extend_from_slice(&[0x48, 0xC7, 0xC1, 0xF5, 0xFF, 0xFF, 0xFF]); // mov rcx,-11
        let lea = code.len(); code.extend_from_slice(&[0x48, 0x8D, 0x15, 0, 0, 0, 0]);
        code.push(0x49); code.push(0xB8); code.extend_from_slice(&(msg.len() as u64).to_le_bytes());
        let l9 = code.len(); code.extend_from_slice(&[0x4C, 0x8D, 0x0D, 0, 0, 0, 0]);
        let wp = code.len(); code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]);
        code.extend_from_slice(&[0x31, 0xC9]);
        let ep = code.len(); code.extend_from_slice(&[0xFF, 0x15, 0, 0, 0, 0]);
        code.push(0xF4);
        let imports: &[(&str, &[&str])] = &[("kernel32.dll", &["WriteFile", "ExitProcess"])];
        let written: u64 = 0x1_4010_0000;
        let (raw0, sec, msg_off) = crate::selftest::build_pe(&code, msg, imports);
        let pe0 = crate::pe::PeFile::parse(raw0).unwrap();
        let base = pe0.image_base;
        let iat = base + pe0.imports[0].iat_rva as u64;
        let rip = |pos: usize, len: usize| base + sec as u64 + pos as u64 + len as u64;
        let msg_addr = base + sec as u64 + msg_off as u64;
        code[lea + 3..lea + 7].copy_from_slice(&((msg_addr as i64 - rip(lea, 7) as i64) as i32 as u32).to_le_bytes());
        code[l9 + 3..l9 + 7].copy_from_slice(&((written as i64 - rip(l9, 7) as i64) as i32 as u32).to_le_bytes());
        code[wp + 2..wp + 6].copy_from_slice(&((iat as i64 - rip(wp, 6) as i64) as i32 as u32).to_le_bytes());
        code[ep + 2..ep + 6].copy_from_slice(&(((iat + 8) as i64 - rip(ep, 6) as i64) as i32 as u32).to_le_bytes());
        let (raw, _, _) = crate::selftest::build_pe(&code, msg, imports);
        let rep = super::run_profiled(raw, "hello.exe", 1_000_000, 8).unwrap();
        assert_eq!(rep.exit_code, Some(0));
        assert!(rep.thunks.iter().any(|(n, c)| n.contains("WriteFile") && *c >= 1));
        assert!(rep.thunks.iter().any(|(n, c)| n.contains("ExitProcess") && *c >= 1));
        assert!(rep.mem_pages > 0);
        let json = rep.to_json();
        assert!(json.contains("\"thunks\":["));
        assert!(json.contains("WriteFile"));
        let text = rep.render(8);
        assert!(text.contains("Win32 thunk hotspots"));
    }
}
