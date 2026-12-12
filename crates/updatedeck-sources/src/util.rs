//! Helpers shared by adapters.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use updatedeck_core::model::UnixTime;

/// Catalogs older than this make "no update available" untrustworthy.
pub const STALE_AFTER_SECS: u64 = 7 * 86_400;

/// Find a program. GUI apps launched from Finder or a desktop launcher do not
/// inherit the shell's PATH, so well-known install locations are tried first.
pub fn find_program(name: &str, well_known: &[&str]) -> Option<PathBuf> {
    for p in well_known {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in [dir.join(name), dir.join(format!("{name}.exe"))] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Lowercased, forward-slash path without a trailing slash: install paths on
/// macOS and Windows are case-insensitive by default.
pub fn normalize_path(p: &str) -> String {
    let mut s = p.replace('\\', "/").to_lowercase();
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

pub fn mtime(p: &Path) -> Option<UnixTime> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    m.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Newest modification time among files directly in `dir` (and one level of
/// subdirectories) whose name passes `filter`.
pub fn newest_mtime(dir: &Path, filter: &dyn Fn(&str) -> bool) -> Option<UnixTime> {
    let mut best: Option<UnixTime> = None;
    let mut visit = |p: &Path| {
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && filter(name)
            && let Some(t) = mtime(p)
        {
            best = Some(best.map_or(t, |b: UnixTime| b.max(t)));
        }
    };
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                for e in sub.flatten() {
                    visit(&e.path());
                }
            }
        } else {
            visit(&p);
        }
    }
    best
}

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_normalize() {
        assert_eq!(normalize_path("/Applications/Hex.app/"), "/applications/hex.app");
        assert_eq!(normalize_path(r"C:\Program Files\Tool\"), "c:/program files/tool");
    }
}
