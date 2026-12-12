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

/// First run of digits in a version string ("v1.2" → 1).
pub fn leading_number(v: &str) -> Option<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
}

/// Whether two versions plausibly use the same numbering: their leading
/// numbers are equal or of the same magnitude (162 vs 163, 3 vs 4), unlike
/// "158.1.100.62" vs "1.101.63" or a build number vs a marketing version.
pub fn same_magnitude(a: &str, b: &str) -> bool {
    match (leading_number(a), leading_number(b)) {
        (Some(x), Some(y)) => x == y || x.max(y) <= 2 * x.min(y) + 1,
        _ => false,
    }
}

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// PATH for developer tools: the inherited PATH plus the usual per-user and
/// package-manager bin directories, because an app opened from the Dock or
/// Start menu doesn't get the shell's PATH (npm and pnpm launch `node`/`sh`
/// through it).
pub fn tool_path(extra_first: &[PathBuf]) -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = extra_first.to_vec();
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        dirs.push(PathBuf::from(d));
    }
    if let Some(h) = home_dir() {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".cargo/bin"));
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    std::env::join_paths(dirs).unwrap_or_default()
}

/// An installed developer package as one source saw it.
pub fn dev_observation(
    source: updatedeck_core::model::SourceId,
    native_id: impl Into<String>,
    name: impl Into<String>,
    installed: Option<String>,
    kind: &str,
) -> updatedeck_core::model::Observation {
    let mut o = updatedeck_core::model::Observation::new(source, native_id, name);
    o.installed_version = installed;
    o.kind = kind.into();
    o.area = updatedeck_core::model::Area::Developer;
    o
}

/// Compare an installed version with the registry's latest (semver-like).
pub fn registry_check(installed: Option<&str>, latest: &str) -> updatedeck_core::model::CheckResult {
    use updatedeck_core::model::{CheckResult, VersionScheme};
    let Some(installed) = installed else {
        return CheckResult::Unknown {
            reason: "The installed version isn't known.".into(),
        };
    };
    match updatedeck_core::version::compare(VersionScheme::Generic, installed, latest) {
        Some(std::cmp::Ordering::Less) => CheckResult::Outdated {
            available: latest.to_string(),
            security: None,
        },
        Some(_) => CheckResult::Current {
            available: Some(latest.to_string()),
        },
        None => CheckResult::Unknown {
            reason: format!("Couldn't compare {installed} with {latest}."),
        },
    }
}

/// Reason shown when developer-registry checks are turned off.
pub const DEV_OFFLINE: &str = "Online checks for developer packages are turned off in Settings.";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn magnitudes() {
        assert!(same_magnitude("162.0.1", "163.0"));
        assert!(same_magnitude("3.6", "4.0"));
        assert!(!same_magnitude("158.1.100.62", "1.101.63"));
        assert!(!same_magnitude("184", "1.5.2"));
        assert!(!same_magnitude("", "1.0"));
    }

    #[test]
    fn paths_normalize() {
        assert_eq!(normalize_path("/Applications/Hex.app/"), "/applications/hex.app");
        assert_eq!(normalize_path(r"C:\Program Files\Tool\"), "c:/program files/tool");
    }
}
