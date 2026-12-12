//! Source-specific version comparison.
//!
//! [`compare`] returns `None` when two versions cannot be ordered with
//! confidence (empty, "Unknown", "latest", WinGet ranges such as "< 1.2").
//! Callers must treat `None` as "couldn't check", never as "equal".

use std::cmp::Ordering;

use crate::model::VersionScheme;

pub fn compare(scheme: VersionScheme, a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return None;
    }
    match scheme {
        VersionScheme::Generic => generic(a, b),
        VersionScheme::WinGet => winget(a, b),
        VersionScheme::Debian => debian(a, b),
        VersionScheme::HomebrewFormula => homebrew_formula(a, b),
        VersionScheme::HomebrewCask => homebrew_cask(a, b),
    }
}

/// Whether a version names a pre-release (`2.0b3`, `1.5.0-rc.1`,
/// `0.150.0-pre`, `3.1-canary`). A source that lists stable releases can't
/// say whether a newer pre-release exists, so it can't call one current.
pub fn looks_prerelease(v: &str) -> bool {
    tokenize(strip_v(v.trim()))
        .iter()
        .any(|t| matches!(t, Token::Word(w) if prerelease_rank(w).is_some()))
}

/// True only when `installed` is provably older than `available`.
pub fn is_newer(scheme: VersionScheme, installed: &str, available: &str) -> Option<bool> {
    compare(scheme, installed, available).map(|o| o == Ordering::Less)
}

// ---------------------------------------------------------------------------
// Generic

#[derive(Debug, PartialEq, Eq)]
enum Token<'a> {
    Num(&'a str),
    Word(&'a str),
}

fn tokenize(v: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let bytes = v.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Token::Num(&v[start..i]));
        } else if c.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            out.push(Token::Word(&v[start..i]));
        } else {
            i += 1;
        }
    }
    out
}

fn cmp_num(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Rank of a pre-release word; lower sorts earlier. `None` for other words.
fn prerelease_rank(word: &str) -> Option<u8> {
    match word.to_ascii_lowercase().as_str() {
        "dev" | "snapshot" | "nightly" | "canary" | "insiders" | "experimental" | "unstable" | "next" => Some(0),
        "a" | "alpha" => Some(1),
        "b" | "beta" => Some(2),
        "pre" | "preview" => Some(3),
        "rc" | "c" => Some(4),
        _ => None,
    }
}

/// Dotted-number comparison with pre-release awareness:
/// `1.2 == 1.2.0`, `1.2.0-beta1 < 1.2.0`, `1.10 > 1.9`.
fn generic(a: &str, b: &str) -> Option<Ordering> {
    let a = strip_v(a);
    let b = strip_v(b);
    let ta = tokenize(a);
    let tb = tokenize(b);
    if ta.is_empty() || tb.is_empty() {
        return if a == b { Some(Ordering::Equal) } else { None };
    }
    let mut i = 0;
    loop {
        match (ta.get(i), tb.get(i)) {
            (None, None) => return Some(Ordering::Equal),
            (Some(x), None) => return Some(tail_vs_end(x, &ta[i..])),
            (None, Some(y)) => return Some(tail_vs_end(y, &tb[i..]).reverse()),
            (Some(Token::Num(x)), Some(Token::Num(y))) => {
                let o = cmp_num(x, y);
                if o != Ordering::Equal {
                    return Some(o);
                }
            }
            (Some(Token::Word(x)), Some(Token::Word(y))) => {
                let o = match (prerelease_rank(x), prerelease_rank(y)) {
                    (Some(rx), Some(ry)) => rx.cmp(&ry),
                    _ => x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()),
                };
                if o != Ordering::Equal {
                    return Some(o);
                }
            }
            // A number beats a pre-release word (1.2.1 > 1.2.beta) and any
            // other word (1.2.1 > 1.2.a-build) at the same position.
            (Some(Token::Num(_)), Some(Token::Word(_))) => return Some(Ordering::Greater),
            (Some(Token::Word(_)), Some(Token::Num(_))) => return Some(Ordering::Less),
        }
        i += 1;
    }
}

/// How a longer version compares with the shorter one that ended.
fn tail_vs_end(first: &Token<'_>, rest: &[Token<'_>]) -> Ordering {
    match first {
        // Only zeros left: equal (1.2.0.0 == 1.2).
        Token::Num(_) => {
            if rest
                .iter()
                .all(|t| matches!(t, Token::Num(n) if n.trim_start_matches('0').is_empty()))
            {
                Ordering::Equal
            } else {
                Ordering::Greater
            }
        }
        // 1.2-beta < 1.2; 1.2-patch1 > 1.2.
        Token::Word(w) => {
            if prerelease_rank(w).is_some() {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    }
}

fn strip_v(v: &str) -> &str {
    match v.strip_prefix(['v', 'V']) {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => rest,
        _ => v,
    }
}

// ---------------------------------------------------------------------------
// WinGet

fn winget(a: &str, b: &str) -> Option<Ordering> {
    let bad = |v: &str| v.eq_ignore_ascii_case("unknown") || v.starts_with('<') || v.starts_with('>') || v.contains('…');
    if bad(a) || bad(b) {
        return None;
    }
    generic(a, b)
}

// ---------------------------------------------------------------------------
// Homebrew

/// `1.2.3_1`: version, then revision.
fn homebrew_formula(a: &str, b: &str) -> Option<Ordering> {
    let split = |v: &str| -> (String, u64) {
        if let Some((ver, rev)) = v.rsplit_once('_')
            && let Ok(r) = rev.parse::<u64>()
        {
            return (ver.to_string(), r);
        }
        (v.to_string(), 0)
    };
    let (va, ra) = split(a);
    let (vb, rb) = split(b);
    let o = generic(&va, &vb)?;
    Some(o.then(ra.cmp(&rb)))
}

/// Cask versions look like `1.2.3`, `1.2.3,4567`, `1.2.3,abc:def` or `latest`.
fn homebrew_cask(a: &str, b: &str) -> Option<Ordering> {
    if a.eq_ignore_ascii_case("latest") || b.eq_ignore_ascii_case("latest") {
        return None;
    }
    let a_parts: Vec<&str> = a.split([',', ':']).collect();
    let b_parts: Vec<&str> = b.split([',', ':']).collect();
    let o = generic(a_parts[0], b_parts[0])?;
    if o != Ordering::Equal {
        return Some(o);
    }
    // Same marketing version: compare build parts if both have them.
    match (a_parts.get(1), b_parts.get(1)) {
        (Some(x), Some(y)) => match generic(x, y) {
            Some(o) => Some(o),
            None if x == y => Some(Ordering::Equal),
            None => None,
        },
        _ => Some(Ordering::Equal),
    }
}

/// Compare an app bundle's own version (`CFBundleShortVersionString`) with a
/// cask version. Uses only the marketing part of the cask version.
pub fn compare_bundle_to_cask(bundle: &str, cask: &str) -> Option<Ordering> {
    if cask.eq_ignore_ascii_case("latest") {
        return None;
    }
    let marketing = cask.split([',', ':']).next().unwrap_or(cask);
    generic(bundle, marketing)
}

// ---------------------------------------------------------------------------
// Debian (dpkg)

/// `[epoch:]upstream[-revision]`, compared with dpkg's algorithm.
fn debian(a: &str, b: &str) -> Option<Ordering> {
    let pa = DebVersion::parse(a)?;
    let pb = DebVersion::parse(b)?;
    Some(
        pa.epoch
            .cmp(&pb.epoch)
            .then_with(|| deb_cmp_part(pa.upstream, pb.upstream))
            .then_with(|| deb_cmp_part(pa.revision, pb.revision)),
    )
}

struct DebVersion<'a> {
    epoch: u64,
    upstream: &'a str,
    revision: &'a str,
}

impl<'a> DebVersion<'a> {
    fn parse(v: &'a str) -> Option<Self> {
        let (epoch, rest) = match v.split_once(':') {
            Some((e, r)) => (e.parse::<u64>().ok()?, r),
            None => (0, v),
        };
        let (upstream, revision) = match rest.rsplit_once('-') {
            Some((u, r)) => (u, r),
            None => (rest, ""),
        };
        if upstream.is_empty() {
            return None;
        }
        Some(Self {
            epoch,
            upstream,
            revision,
        })
    }
}

fn deb_order(c: Option<u8>) -> i32 {
    match c {
        None => 0,
        Some(b'~') => -1,
        Some(c) if c.is_ascii_digit() => 0,
        Some(c) if c.is_ascii_alphabetic() => c as i32,
        Some(c) => c as i32 + 256,
    }
}

fn deb_cmp_part(a: &str, b: &str) -> Ordering {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        // Non-digit prefix.
        while (i < a.len() && !a[i].is_ascii_digit()) || (j < b.len() && !b[j].is_ascii_digit()) {
            let ac = if i < a.len() && !a[i].is_ascii_digit() {
                Some(a[i])
            } else {
                None
            };
            let bc = if j < b.len() && !b[j].is_ascii_digit() {
                Some(b[j])
            } else {
                None
            };
            let (oa, ob) = (deb_order(ac), deb_order(bc));
            if oa != ob {
                return oa.cmp(&ob);
            }
            if ac.is_some() {
                i += 1;
            }
            if bc.is_some() {
                j += 1;
            }
            if ac.is_none() && bc.is_none() {
                break;
            }
        }
        // Digit run.
        let si = i;
        while i < a.len() && a[i].is_ascii_digit() {
            i += 1;
        }
        let sj = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let na = std::str::from_utf8(&a[si..i]).unwrap_or("0");
        let nb = std::str::from_utf8(&b[sj..j]).unwrap_or("0");
        let o = cmp_num(if na.is_empty() { "0" } else { na }, if nb.is_empty() { "0" } else { nb });
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;
    use VersionScheme::*;

    fn c(s: VersionScheme, a: &str, b: &str) -> Option<Ordering> {
        compare(s, a, b)
    }

    #[test]
    fn prerelease_detection() {
        for v in ["2.0b3", "1.5.0-rc.1", "0.150.0-pre", "3.1-canary", "v1.0.0-beta"] {
            assert!(looks_prerelease(v), "{v}");
        }
        for v in ["1.2.3", "2024.10", "1.2.3+456", "v4"] {
            assert!(!looks_prerelease(v), "{v}");
        }
        assert_eq!(c(Generic, "3.1-canary", "3.1"), Some(Less), "canary is a pre-release");
    }

    #[test]
    fn generic_basics() {
        assert_eq!(c(Generic, "1.2.3", "1.2.4"), Some(Less));
        assert_eq!(c(Generic, "1.10", "1.9"), Some(Greater));
        assert_eq!(c(Generic, "1.2", "1.2.0"), Some(Equal));
        assert_eq!(c(Generic, "1.2.0.0", "1.2"), Some(Equal));
        assert_eq!(c(Generic, "v2.0", "2.0"), Some(Equal));
        assert_eq!(c(Generic, "2.0.0-beta.1", "2.0.0"), Some(Less));
        assert_eq!(c(Generic, "2.0.0-rc1", "2.0.0-beta3"), Some(Greater));
        assert_eq!(c(Generic, "2.0.1", "2.0.0-rc1"), Some(Greater));
        assert_eq!(c(Generic, "001.02", "1.2"), Some(Equal));
        assert_eq!(c(Generic, "", "1.0"), None);
        assert_eq!(c(Generic, "2024.10.01", "2024.9.30"), Some(Greater));
        assert_eq!(c(Generic, "1.2.3p1", "1.2.3"), Some(Greater));
    }

    #[test]
    fn winget_rules() {
        assert_eq!(c(WinGet, "Unknown", "1.0"), None);
        assert_eq!(c(WinGet, "< 2.0", "2.1"), None);
        assert_eq!(c(WinGet, "124.0.6367.91", "124.0.6367.119"), Some(Less));
    }

    #[test]
    fn homebrew_formula_revisions() {
        assert_eq!(c(HomebrewFormula, "1.5.7_1", "1.5.7"), Some(Greater));
        assert_eq!(c(HomebrewFormula, "1.5.7", "1.5.7_2"), Some(Less));
        assert_eq!(c(HomebrewFormula, "2026-08-13", "2026-09-01"), Some(Less));
    }

    #[test]
    fn homebrew_cask_versions() {
        assert_eq!(c(HomebrewCask, "latest", "latest"), None);
        assert_eq!(c(HomebrewCask, "3.7.0", "3.8.1"), Some(Less));
        assert_eq!(c(HomebrewCask, "1.2.3,100", "1.2.3,101"), Some(Less));
        assert_eq!(c(HomebrewCask, "1.2.3,100", "1.2.3"), Some(Equal));
        assert_eq!(compare_bundle_to_cask("3.8.1", "3.8.1,30801"), Some(Equal));
        assert_eq!(compare_bundle_to_cask("3.9", "3.8.1,30801"), Some(Greater));
    }

    #[test]
    fn debian_dpkg_algorithm() {
        assert_eq!(c(Debian, "1.0", "1.0"), Some(Equal));
        assert_eq!(c(Debian, "1.0~rc1", "1.0"), Some(Less));
        assert_eq!(c(Debian, "1.0~~", "1.0~"), Some(Less));
        assert_eq!(c(Debian, "1:0.9", "2.0"), Some(Greater));
        assert_eq!(c(Debian, "3.0.13-0ubuntu3.4", "3.0.13-0ubuntu3.5"), Some(Less));
        assert_eq!(c(Debian, "2.39.2-1ubuntu1.1", "2.39.2-1ubuntu1"), Some(Greater));
        assert_eq!(c(Debian, "1.0a", "1.0"), Some(Greater));
        assert_eq!(c(Debian, "1.0+dfsg", "1.0"), Some(Greater));
        assert_eq!(c(Debian, "1.0-1", "1.0+dfsg-1"), Some(Less));
        assert_eq!(c(Debian, "7.81.0-1ubuntu1.16", "7.81.0-1ubuntu1.15"), Some(Greater));
        assert_eq!(c(Debian, "x:1.0", "1.0"), None);
    }
}
