//! Per-application profiles (stage 10): a tiny `key = value` file next to the
//! executable (`<exe>.simorgh`) that `simorgh run` / `simorgh game` load
//! automatically, so a title can ship its own tuning without CLI flags.
//! Command-line flags always override the profile. Zero deps.
//!
//! Example `game.exe.simorgh`:
//! ```text
//! # Simorgh per-app profile
//! max_steps = 2000000000
//! jit       = true
//! port      = 8080
//! width     = 1024
//! height    = 768
//! threads   = 4
//! echo      = false
//! ```

#[derive(Clone, Default)]
pub struct AppProfile {
    pub max_steps: Option<u64>,
    pub jit: Option<bool>,
    pub port: Option<u16>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub threads: Option<usize>,
    pub echo: Option<bool>,
    /// Path the profile was loaded from (for diagnostics).
    pub source: String,
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Parse profile text (unknown keys are ignored; `#` starts a comment).
pub fn parse(text: &str) -> AppProfile {
    let mut p = AppProfile::default();
    for line in text.lines() {
        let line = match line.find('#') { Some(i) => &line[..i], None => line };
        let line = line.trim();
        if line.is_empty() { continue; }
        let eq = match line.find('=') { Some(i) => i, None => continue };
        let key = line[..eq].trim().to_lowercase();
        let val = line[eq + 1..].trim();
        match key.as_str() {
            "max_steps" | "max-steps" | "steps" => p.max_steps = val.parse().ok(),
            "jit" => p.jit = parse_bool(val),
            "port" => p.port = val.parse().ok(),
            "width" | "w" => p.width = val.parse().ok(),
            "height" | "h" => p.height = val.parse().ok(),
            "threads" | "workers" => p.threads = val.parse().ok(),
            "echo" => p.echo = parse_bool(val),
            _ => {}
        }
    }
    p
}

/// Load `<exe_path>.simorgh` if it exists.
pub fn load(exe_path: &str) -> Option<AppProfile> {
    let path = format!("{exe_path}.simorgh");
    let text = std::fs::read_to_string(&path).ok()?;
    let mut p = parse(&text);
    p.source = path;
    Some(p)
}

/// Serialize a profile back to text (for `simorgh profile --write`).
pub fn render(p: &AppProfile) -> String {
    let mut s = String::from("# Simorgh per-app profile\n");
    if let Some(v) = p.max_steps { s.push_str(&format!("max_steps = {v}\n")); }
    if let Some(v) = p.jit { s.push_str(&format!("jit = {v}\n")); }
    if let Some(v) = p.port { s.push_str(&format!("port = {v}\n")); }
    if let Some(v) = p.width { s.push_str(&format!("width = {v}\n")); }
    if let Some(v) = p.height { s.push_str(&format!("height = {v}\n")); }
    if let Some(v) = p.threads { s.push_str(&format!("threads = {v}\n")); }
    if let Some(v) = p.echo { s.push_str(&format!("echo = {v}\n")); }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keys_comments_and_aliases() {
        let p = parse("# comment\nmax-steps = 5000\njit = off\nport=9090\nwidth = 800\nheight=600\nthreads = 2\necho=yes\nbogus = 1\n");
        assert_eq!(p.max_steps, Some(5000));
        assert_eq!(p.jit, Some(false));
        assert_eq!(p.port, Some(9090));
        assert_eq!(p.width, Some(800));
        assert_eq!(p.height, Some(600));
        assert_eq!(p.threads, Some(2));
        assert_eq!(p.echo, Some(true));
    }

    #[test]
    fn render_roundtrip() {
        let p = parse("max_steps = 42\njit = true\nport = 8081\n");
        let text = render(&p);
        let q = parse(&text);
        assert_eq!(q.max_steps, Some(42));
        assert_eq!(q.jit, Some(true));
        assert_eq!(q.port, Some(8081));
    }

    #[test]
    fn inline_comment_and_blank() {
        let p = parse("\n  port = 7070 # the port\n\n");
        assert_eq!(p.port, Some(7070));
        assert_eq!(p.max_steps, None);
    }
}
