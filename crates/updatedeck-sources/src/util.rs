//! Helpers shared by adapters.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use updatedeck_core::model::UnixTime;

/// Catalogs older than this make "no update available" untrustworthy.
pub const STALE_AFTER_SECS: u64 = 7 * 86_400;

/// Find a program. GUI apps launched from Finder or a desktop launcher do not
/// inherit the shell's PATH, so well-known install locations are tried first.
///
/// Only absolute locations count: a relative well-known path (such as a
/// Windows path on Unix) or an empty or relative PATH entry would resolve
/// against the current directory, which could hold anything.
pub fn find_program(name: &str, well_known: &[&str]) -> Option<PathBuf> {
    for p in well_known {
        let p = PathBuf::from(p);
        if p.is_absolute() && p.is_file() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
        for candidate in [dir.join(name), dir.join(format!("{name}.exe"))] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Read a small regular file (config, plist, receipt), refusing anything
/// larger than `max` bytes so a damaged or hostile file can't exhaust memory.
pub fn read_small(path: &Path, max: u64) -> std::io::Result<String> {
    let bytes = read_small_bytes(path, max)?;
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// [`read_small`] for binary files.
pub fn read_small_bytes(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    // Checked before opening: opening a FIFO would wait for a writer.
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if meta.len() > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "file is too large"));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "file is too large"));
    }
    Ok(buf)
}

/// A URL or install spec fit to show and store: no `user:password@`, no
/// query string or fragment (which can hold tokens or signatures).
pub fn redact_url(s: &str) -> String {
    if s.contains("://") {
        updatedeck_core::redact::url(s)
    } else {
        s.split(['?', '#']).next().unwrap_or(s).to_string()
    }
}

/// The lowercased host of an `http(s)://` URL, or `None` if it isn't one.
pub fn url_host(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = ["https://", "http://"].iter().find_map(|p| {
        url.get(..p.len())
            .filter(|s| s.eq_ignore_ascii_case(p))
            .map(|_| &url[p.len()..])
    })?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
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
        (Some(x), Some(y)) => x == y || x.max(y) <= x.min(y).saturating_mul(2).saturating_add(1),
        _ => false,
    }
}

pub fn home_dir() -> Option<PathBuf> {
    // A relative HOME would point programs and files at the working
    // directory.
    dirs::home_dir().filter(|h| h.is_absolute())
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
    // Relative entries would resolve against the tool's working directory.
    dirs.retain(|d| d.is_absolute() && seen.insert(d.clone()));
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
    {
        use updatedeck_core::model::{SourceId::*, VersionScheme};
        o.version_scheme = match source {
            NpmGlobal | PnpmGlobal | BunGlobal | CargoInstall => VersionScheme::SemVer,
            UvTools | Pipx => VersionScheme::Pep440,
            _ => VersionScheme::Generic,
        };
    }
    o
}

/// Compare an installed version with the registry's latest.
///
/// `scheme` is the registry's own version rules (SemVer for npm and Cargo,
/// PEP 440 for PyPI). Versions that don't follow them can't be compared.
pub fn registry_check(
    scheme: updatedeck_core::model::VersionScheme,
    installed: Option<&str>,
    latest: &str,
) -> updatedeck_core::model::CheckResult {
    use updatedeck_core::model::CheckResult;
    let Some(installed) = installed else {
        return CheckResult::Unknown {
            reason: "The installed version isn't known.".into(),
        };
    };
    match updatedeck_core::version::compare(scheme, installed, latest) {
        Some(std::cmp::Ordering::Less) => CheckResult::Outdated {
            available: latest.to_string(),
            security: None,
        },
        Some(std::cmp::Ordering::Greater) if updatedeck_core::version::is_prerelease(scheme, installed) => {
            prerelease_ahead(installed, latest)
        }
        Some(_) => CheckResult::Current {
            available: Some(latest.to_string()),
        },
        None => CheckResult::Unknown {
            reason: format!("Couldn't compare {installed} with {latest}."),
        },
    }
}

/// The installed pre-release is ahead of the newest listed (stable) version:
/// whether a newer pre-release exists is unknown.
pub fn prerelease_ahead(installed: &str, listed: &str) -> updatedeck_core::model::CheckResult {
    updatedeck_core::model::CheckResult::Unknown {
        reason: format!(
            "This is a pre-release ({installed}), ahead of the newest listed version ({listed}). Newer pre-releases aren't listed there, so UpdateDeck can't tell whether one exists."
        ),
    }
}

/// Reason shown when developer-registry checks are turned off.
pub const DEV_OFFLINE: &str = "Online checks for developer packages are turned off in Settings.";

/// Why a Python tool or Bun package wasn't looked up by name.
pub const NAMES_OFF: &str = "Not checked: looking this up sends its name to a public registry, which is off until you turn on \"Python tools and Bun packages\" in Settings.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prerelease_ahead_of_stable_is_not_current() {
        use updatedeck_core::model::CheckResult;
        use updatedeck_core::model::VersionScheme::{Pep440, SemVer};
        assert!(matches!(
            registry_check(SemVer, Some("5.0.0-beta.1"), "4.9.0"),
            CheckResult::Unknown { .. }
        ));
        assert!(matches!(
            registry_check(SemVer, Some("5.0.0"), "4.9.0"),
            CheckResult::Current { .. }
        ));
        assert!(matches!(
            registry_check(SemVer, Some("1.0.0-20260101"), "1.0.0"),
            CheckResult::Outdated { .. }
        ));
        assert!(matches!(
            registry_check(Pep440, Some("1.0.dev1"), "1.0"),
            CheckResult::Outdated { .. }
        ));
        assert!(matches!(
            registry_check(Pep440, Some("1.0-foo"), "1.0"),
            CheckResult::Unknown { .. }
        ));
        assert!(same_magnitude("18446744073709551615", "9223372036854775808"), "no overflow");
    }

    #[test]
    fn redacts_credentials_and_queries() {
        assert_eq!(
            redact_url("git+https://user:token@git.example.com/org/tool.git?ref=main#egg=tool"),
            "git+https://git.example.com/org/tool.git"
        );
        assert_eq!(
            redact_url("https://example.com/a.whl?X-Amz-Signature=abc"),
            "https://example.com/a.whl"
        );
        assert_eq!(redact_url("./local/project"), "./local/project");
        assert_eq!(redact_url("git@github.com:org/repo.git"), "git@github.com:org/repo.git");
    }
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
