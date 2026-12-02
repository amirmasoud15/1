//! Filesystem helpers (stage 12): directory enumeration for FindFirstFile /
//! FindNextFile, a case-insensitive glob matcher, and FILETIME conversion.
//! Pure logic + host std::fs; no external crates. The same code runs on every
//! host architecture (x86/x64/ARM64) because it sits above the portable core.

/// One directory entry returned by a find handle.
#[derive(Clone)]
pub struct FindEntry {
    pub name: String,
    pub attrs: u32,
    pub size: u64,
    pub ft: u64, // last-write time as a Windows FILETIME
}

/// An open FindFirstFile handle: a snapshot of matching entries + a cursor.
#[derive(Clone)]
pub struct FindState {
    pub entries: Vec<FindEntry>,
    pub idx: usize,
}

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
pub const FILE_ATTRIBUTE_READONLY: u32 = 0x01;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x02;

/// Case-insensitive glob with `*` (any run) and `?` (one char). Iterative
/// backtracking matcher (no recursion, no regex dependency).
pub fn glob_match(pat: &str, name: &str) -> bool {
    // Windows treats "*.*" as "all files", including extension-less names.
    if pat == "*.*" { return true; }
    let p: Vec<char> = pat.chars().flat_map(|c| c.to_lowercase()).collect();
    let n: Vec<char> = name.chars().flat_map(|c| c.to_lowercase()).collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1; ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi; mark = ni; pi += 1;
        } else if star != usize::MAX {
            pi = star + 1; mark += 1; ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' { pi += 1; }
    pi == p.len()
}

/// Split a host search pattern into (parent directory, filename glob).
/// `dir/*.txt` -> ("dir", "*.txt"); `*` -> (".", "*").
pub fn split_pattern(pattern: &str) -> (String, String) {
    let norm = pattern.replace('\\', "/");
    match norm.rfind('/') {
        Some(i) => (norm[..i].to_string(), norm[i + 1..].to_string()),
        None => (".".to_string(), norm),
    }
}

/// Convert a host SystemTime to a Windows FILETIME (100 ns since 1601-01-01).
pub fn systemtime_to_ft(t: std::time::SystemTime) -> u64 {
    const EPOCH_DIFF: u64 = 11_644_473_600; // seconds between 1601 and 1970
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() + EPOCH_DIFF) * 10_000_000 + (d.subsec_nanos() as u64) / 100,
        Err(_) => EPOCH_DIFF * 10_000_000,
    }
}

fn entry_from(name: &str, md: &std::fs::Metadata) -> FindEntry {
    let mut attrs = if md.is_dir() { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    if md.permissions().readonly() { attrs |= FILE_ATTRIBUTE_READONLY; }
    let ft = md.modified().map(systemtime_to_ft).unwrap_or(0);
    FindEntry { name: name.to_string(), attrs, size: md.len(), ft }
}

/// Enumerate a host search pattern into a deterministic, sorted entry list.
/// `.` and `..` come first (as Windows does for directory searches).
pub fn enumerate(pattern: &str) -> Vec<FindEntry> {
    let (dir, glob) = split_pattern(pattern);
    let mut out: Vec<FindEntry> = Vec::new();
    let rd = match std::fs::read_dir(if dir.is_empty() { "." } else { &dir }) {
        Ok(r) => r,
        Err(_) => return out,
    };
    // Synthetic "." and ".." entries.
    let dot_ft = std::fs::metadata(if dir.is_empty() { "." } else { &dir })
        .ok().and_then(|m| m.modified().ok()).map(systemtime_to_ft).unwrap_or(0);
    if glob_match(&glob, ".") {
        out.push(FindEntry { name: ".".into(), attrs: FILE_ATTRIBUTE_DIRECTORY, size: 0, ft: dot_ft });
    }
    if glob_match(&glob, "..") {
        out.push(FindEntry { name: "..".into(), attrs: FILE_ATTRIBUTE_DIRECTORY, size: 0, ft: dot_ft });
    }
    let mut rest: Vec<FindEntry> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !glob_match(&glob, &name) { continue; }
        if let Ok(md) = e.metadata() {
            rest.push(entry_from(&name, &md));
        }
    }
    rest.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_basics() {
        assert!(glob_match("*.txt", "readme.TXT"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("file?.dat", "file1.dat"));
        assert!(!glob_match("file?.dat", "file12.dat"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
        assert!(glob_match("*.*", "noext")); // Windows *.* also matches extension-less
        assert!(glob_match("", ""));
    }

    #[test]
    fn split_pattern_forms() {
        assert_eq!(split_pattern("dir/*.txt"), ("dir".into(), "*.txt".into()));
        assert_eq!(split_pattern("dir\\sub\\*"), ("dir/sub".into(), "*".into()));
        assert_eq!(split_pattern("*"), (".".into(), "*".into()));
    }

    #[test]
    fn enumerate_real_dir_sorted_with_dotdot() {
        let dir = std::env::temp_dir().join(format!("simorgh_fs_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("beta.txt"), b"hello").unwrap();
        std::fs::write(dir.join("alpha.txt"), b"hi").unwrap();
        std::fs::write(dir.join("gamma.log"), b"x").unwrap();
        let pat = format!("{}/*.txt", dir.display());
        let entries = enumerate(&pat);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        // "*.txt" does not match "." / ".." (Windows behavior).
        assert_eq!(names, vec!["alpha.txt", "beta.txt"]);
        // "*" matches everything including "." and "..".
        let all = enumerate(&format!("{}/*", dir.display()));
        let allnames: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(allnames, vec![".", "..", "alpha.txt", "beta.txt", "gamma.log"]);
        let alpha = entries.iter().find(|e| e.name == "alpha.txt").unwrap();
        assert_eq!(alpha.size, 2);
        assert_eq!(alpha.attrs & FILE_ATTRIBUTE_DIRECTORY, 0);
        assert!(alpha.ft > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filetime_epoch_sane() {
        // 2020-01-01 UTC = 1577836800 unix seconds.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
        let ft = systemtime_to_ft(t);
        assert_eq!(ft, (1_577_836_800u64 + 11_644_473_600) * 10_000_000);
    }
}
