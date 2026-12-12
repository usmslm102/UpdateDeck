//! Rust: crates installed with `cargo install`, and rustup toolchains.
//!
//! * **cargo install**: `$CARGO_HOME/.crates2.json` (cargo's own record), each
//!   crates.io crate compared with the crates.io sparse index, skipping yanked
//!   and pre-release versions. Git and path installs can't be checked.
//! * **rustup**: `rustup check`, which compares every channel toolchain and
//!   rustup itself with the Rust release servers.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Deserialize;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;
use updatedeck_core::version;

use crate::net::Http;
use crate::util::{DEV_OFFLINE, dev_observation, find_program, home_dir, registry_check, tool_path};

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cargo")))
}

// ------------------------------------------------------------ cargo install

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrateSource {
    CratesIo,
    Git(String),
    Path(String),
    OtherRegistry(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledCrate {
    pub name: String,
    pub version: String,
    pub source: CrateSource,
    pub bins: Vec<String>,
}

#[derive(Deserialize)]
struct Crates2 {
    #[serde(default)]
    installs: std::collections::BTreeMap<String, Crates2Entry>,
}

#[derive(Deserialize)]
struct Crates2Entry {
    #[serde(default)]
    bins: Vec<String>,
}

/// Parse `.crates2.json`. Keys look like
/// `ripgrep 14.1.0 (registry+https://github.com/rust-lang/crates.io-index)`.
pub fn parse_crates2(json: &str) -> Result<Vec<InstalledCrate>, String> {
    let c: Crates2 = serde_json::from_str(json).map_err(|e| format!("unexpected .crates2.json ({e})"))?;
    let mut out = Vec::new();
    for (key, entry) in c.installs {
        let mut parts = key.splitn(3, ' ');
        let (Some(name), Some(ver), Some(src)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let src = src.trim_start_matches('(').trim_end_matches(')');
        let source = if src == "registry+https://github.com/rust-lang/crates.io-index" || src == "sparse+https://index.crates.io/"
        {
            CrateSource::CratesIo
        } else if let Some(g) = src.strip_prefix("git+") {
            CrateSource::Git(g.to_string())
        } else if let Some(p) = src.strip_prefix("path+") {
            CrateSource::Path(p.trim_start_matches("file://").to_string())
        } else {
            CrateSource::OtherRegistry(src.to_string())
        };
        out.push(InstalledCrate {
            name: name.to_string(),
            version: ver.to_string(),
            source,
            bins: entry.bins,
        });
    }
    Ok(out)
}

/// Whether `name` is a valid crates.io crate name: ASCII letters, digits,
/// `-` and `_`, starting with a letter, at most 64 characters.
pub fn is_crate_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// crates.io sparse index path for a crate name. Only for names that pass
/// [`is_crate_name`].
pub fn sparse_index_url(name: &str) -> String {
    debug_assert!(is_crate_name(name));
    let n = name.to_ascii_lowercase();
    let prefix = match n.len() {
        1 => "1".to_string(),
        2 => "2".to_string(),
        3 => format!("3/{}", &n[..1]),
        _ => format!("{}/{}", &n[..2], &n[2..4]),
    };
    format!("https://index.crates.io/{prefix}/{n}")
}

#[derive(Deserialize)]
struct IndexLine {
    vers: String,
    #[serde(default)]
    yanked: bool,
}

/// Newest non-yanked version in a sparse index file. Pre-releases count only
/// when the installed version is itself a pre-release.
pub fn newest_in_index(index: &str, include_prerelease: bool) -> Option<String> {
    index
        .lines()
        .filter_map(|l| serde_json::from_str::<IndexLine>(l).ok())
        .filter(|l| !l.yanked && (include_prerelease || !version::is_prerelease(VersionScheme::SemVer, &l.vers)))
        .map(|l| l.vers)
        // Cargo versions are SemVer; ones that don't parse are skipped.
        .filter(|v| version::compare(VersionScheme::SemVer, v, v).is_some())
        .max_by(|a, b| version::compare(VersionScheme::SemVer, a, b).unwrap_or(std::cmp::Ordering::Equal))
}

pub fn crate_observation(c: &InstalledCrate, latest: Result<Option<String>, String>) -> Observation {
    let mut o = dev_observation(
        SourceId::CargoInstall,
        &c.name,
        &c.name,
        Some(c.version.clone()),
        "Rust crate",
    );
    if !c.bins.is_empty() {
        o.notes.push(format!("Installs: {}.", c.bins.join(", ")));
    }
    o.check = match &c.source {
        CrateSource::Git(url) => CheckResult::Unknown {
            reason: format!(
                "Installed from git ({}), which has no published versions to compare with.",
                crate::util::redact_url(url)
            ),
        },
        CrateSource::Path(p) => CheckResult::Unknown {
            reason: format!("Installed from a local folder ({p})."),
        },
        CrateSource::OtherRegistry(r) => CheckResult::Unknown {
            reason: format!(
                "Installed from another registry ({}), which UpdateDeck doesn't read.",
                crate::util::redact_url(r)
            ),
        },
        CrateSource::CratesIo => {
            o.links
                .push(Link::new("crates.io page", format!("https://crates.io/crates/{}", c.name)));
            match latest {
                Ok(Some(v)) => registry_check(VersionScheme::SemVer, Some(&c.version), &v),
                Ok(None) => CheckResult::Unknown {
                    reason: "crates.io lists no usable (non-yanked) version.".into(),
                },
                Err(e) => CheckResult::Unknown { reason: e },
            }
        }
    };
    o.action = Some(match o.check {
        CheckResult::Outdated { .. } => NextAction::new(ActionKind::PackageManager, "Reinstall the newer version with cargo")
            .safe_command(&[&c.name], format!("cargo install {}", c.name)),
        CheckResult::Current { .. } => NextAction::none(),
        _ => NextAction::new(ActionKind::Manual, "Reinstall it from where it came from to update"),
    });
    o
}

pub struct CargoInstall {
    pub online: bool,
}

impl SourceAdapter for CargoInstall {
    fn id(&self) -> SourceId {
        SourceId::CargoInstall
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let path = cargo_home()
            .map(|h| h.join(".crates2.json"))
            .filter(|p| p.is_file())
            .ok_or_else(|| AdapterError::Unavailable("no crates installed with cargo install".into()))?;
        let text = crate::util::read_small(&path, 16 * 1024 * 1024).map_err(|e| AdapterError::Failed(e.to_string()))?;
        if text.trim().is_empty() {
            return Err(AdapterError::Unavailable("no crates installed with cargo install".into()));
        }
        let crates = parse_crates2(&text).map_err(AdapterError::Failed)?;
        let latest: Vec<Option<Result<Option<String>, String>>> = if self.online {
            ctx.progress(format!("Checking {} crates with crates.io…", crates.len()));
            let http = Http::new(Duration::from_secs(15));
            crate::net::map_parallel(&crates, 6, ctx, |c| {
                if c.source != CrateSource::CratesIo {
                    return Ok(None);
                }
                if !is_crate_name(&c.name) {
                    return Err("Its name in cargo's install record isn't a valid crate name, so it wasn't looked up.".into());
                }
                http.get_text(&sparse_index_url(&c.name), 16 * 1024 * 1024)
                    .map(|f| newest_in_index(&f.body, version::is_prerelease(VersionScheme::SemVer, &c.version)))
                    .map_err(|e| format!("crates.io couldn't be reached: {e}."))
            })
        } else {
            crates.iter().map(|_| Some(Err(DEV_OFFLINE.to_string()))).collect()
        };
        ctx.check_cancelled()?;
        let observations = crates
            .iter()
            .zip(latest)
            .map(|(c, l)| crate_observation(c, l.unwrap_or_else(|| Err("Not checked before the scan stopped.".into()))))
            .collect();
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![format!("Read {}.", path.display())],
        })
    }
}

// ------------------------------------------------------------------ rustup

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustupLine {
    /// Toolchain name ("stable-aarch64-apple-darwin") or "rustup".
    pub name: String,
    pub installed: Option<String>,
    /// `Some` when an update is available.
    pub available: Option<String>,
    /// rustup said "update available" (even if the new version is missing).
    pub update: bool,
}

/// Parse `rustup check`. Both casings rustup has used are accepted:
/// `stable-x - update available: 1.99.0 (abc 2026-09-28) -> 1.100.1 (def 2026-11-25)`
/// `rustup - Up to date : 1.29.3`
pub fn parse_rustup_check(text: &str) -> Vec<RustupLine> {
    let first_version = |s: &str| s.split_whitespace().next().map(str::to_string);
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(" - ")?;
            let (status, versions) = rest.split_once(':')?;
            let status = status.trim().to_lowercase();
            if status.starts_with("update available") {
                let (from, to) = versions.split_once("->")?;
                Some(RustupLine {
                    name: name.trim().to_string(),
                    installed: first_version(from),
                    available: first_version(to),
                    update: true,
                })
            } else if status.starts_with("up to date") {
                Some(RustupLine {
                    name: name.trim().to_string(),
                    installed: first_version(versions),
                    available: None,
                    update: false,
                })
            } else {
                None
            }
        })
        .collect()
}

pub fn rustup_observation(l: &RustupLine) -> Observation {
    let is_self = l.name == "rustup";
    let mut o = dev_observation(
        SourceId::Rustup,
        &l.name,
        if is_self {
            "rustup".to_string()
        } else {
            format!("Rust {}", l.name)
        },
        l.installed.clone(),
        if is_self { "Toolchain manager" } else { "Rust toolchain" },
    );
    let channel = l.name.split('-').next().unwrap_or(&l.name).to_string();
    o.check = match (&l.available, l.update) {
        (Some(v), _) => CheckResult::Outdated {
            available: v.clone(),
            security: None,
        },
        (None, true) => CheckResult::Unknown {
            reason: "rustup said an update is available but didn't say which version.".into(),
        },
        (None, false) => CheckResult::Current {
            available: l.installed.clone(),
        },
    };
    o.action = Some(match (&l.available, is_self) {
        (Some(_), true) => NextAction::new(ActionKind::PackageManager, "Update rustup").command("rustup self update"),
        (Some(_), false) => NextAction::new(ActionKind::PackageManager, "Update the toolchain")
            .safe_command(&[&channel], format!("rustup update {channel}")),
        (None, _) if l.update => NextAction::new(ActionKind::Manual, "Run `rustup check` to see what's new"),
        (None, _) => NextAction::none(),
    });
    if !is_self {
        o.links.push(Link::new("Rust release notes", "https://releases.rs/"));
    }
    o
}

pub struct Rustup {
    pub online: bool,
}

impl SourceAdapter for Rustup {
    fn id(&self) -> SourceId {
        SourceId::Rustup
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let known = cargo_home().map(|h| h.join("bin/rustup").to_string_lossy().to_string());
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        let rustup = find_program("rustup", &known).ok_or_else(|| AdapterError::Unavailable("rustup is not installed".into()))?;
        let path = tool_path(&[]).to_string_lossy().to_string();
        let run = |args: &[&str], secs: u64| {
            Cmd::new(rustup.to_string_lossy())
                .args(args.iter().copied())
                .env("PATH", path.as_str())
                .allow_nonzero()
                .run(&ctx.cancel, (Instant::now() + Duration::from_secs(secs)).min(ctx.deadline))
        };
        if !self.online {
            let out = run(&["toolchain", "list"], 10)?;
            let observations = out
                .stdout
                .lines()
                .filter_map(|l| l.split_whitespace().next())
                .map(|name| {
                    let mut o = dev_observation(SourceId::Rustup, name, format!("Rust {name}"), None, "Rust toolchain");
                    o.check = CheckResult::Unknown {
                        reason: DEV_OFFLINE.into(),
                    };
                    o
                })
                .collect();
            return Ok(SourceOutput {
                observations,
                freshness: Some(Freshness::NotApplicable),
                ..Default::default()
            });
        }
        ctx.progress("Asking the Rust release servers…");
        let out = run(&["check"], 40)?;
        let lines = parse_rustup_check(&out.stdout);
        if lines.is_empty() {
            let why = out
                .stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("no output")
                .trim();
            return Err(AdapterError::Failed(format!("rustup check failed: {why}")));
        }
        Ok(SourceOutput {
            observations: lines.iter().map(rustup_observation).collect(),
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: lines.iter().find(|l| l.name == "rustup").and_then(|l| l.installed.clone()),
            notes: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crates2_sources() {
        let json = include_str!("../tests/fixtures/crates2.json");
        let c = parse_crates2(json).unwrap();
        assert_eq!(c.len(), 4);
        let by = |n: &str| c.iter().find(|x| x.name == n).unwrap();
        assert_eq!(by("ripgrep").source, CrateSource::CratesIo);
        assert_eq!(by("ripgrep").bins, vec!["rg"]);
        assert_eq!(by("cargo-sparse").source, CrateSource::CratesIo);
        assert!(matches!(by("mytool").source, CrateSource::Git(_)));
        assert!(matches!(by("localtool").source, CrateSource::Path(_)));
        let o = crate_observation(by("mytool"), Ok(None));
        assert!(matches!(o.check, CheckResult::Unknown { .. }));
    }

    #[test]
    fn sparse_index() {
        assert_eq!(sparse_index_url("a"), "https://index.crates.io/1/a");
        assert_eq!(sparse_index_url("ab"), "https://index.crates.io/2/ab");
        assert_eq!(sparse_index_url("abc"), "https://index.crates.io/3/a/abc");
        assert_eq!(sparse_index_url("RipGrep"), "https://index.crates.io/ri/pg/ripgrep");
        let index = include_str!("../tests/fixtures/crates_index_ripgrep.txt");
        assert_eq!(
            newest_in_index(index, false).as_deref(),
            Some("15.1.0"),
            "yanked 16.0.0 and the rc skipped"
        );
        assert_eq!(newest_in_index(index, true).as_deref(), Some("15.2.0-rc.1"));
        let c = InstalledCrate {
            name: "ripgrep".into(),
            version: "14.1.0".into(),
            source: CrateSource::CratesIo,
            bins: vec![],
        };
        let o = crate_observation(&c, Ok(newest_in_index(index, false)));
        assert_eq!(
            o.check,
            CheckResult::Outdated {
                available: "15.1.0".into(),
                security: None
            }
        );
        assert_eq!(o.action.unwrap().command.as_deref(), Some("cargo install ripgrep"));
        assert_eq!(o.area, Area::Developer);
        // Build metadata with a hyphen is still a stable release.
        let built = "{\"vers\":\"1.0.0\"}\n{\"vers\":\"1.1.0+build-4\"}\n{\"vers\":\"1.2.0-beta.1\"}\n";
        assert_eq!(newest_in_index(built, false).as_deref(), Some("1.1.0+build-4"));
        for bad in ["", "é", "1abc", "a/b", "a..b", "-x"] {
            assert!(!is_crate_name(bad), "{bad}");
        }
        assert!(is_crate_name("serde_json") && is_crate_name("cargo-audit"));
    }

    #[test]
    fn rustup_update_without_a_version_is_not_current() {
        let l = parse_rustup_check("stable-aarch64-apple-darwin - update available: 1.99.0 (abc) -> \n");
        assert_eq!(l.len(), 1);
        assert!(matches!(rustup_observation(&l[0]).check, CheckResult::Unknown { .. }));
    }

    #[test]
    fn rustup_check_both_formats() {
        let text = "stable-aarch64-apple-darwin - update available: 1.99.0 (b940084d7 2026-09-28) -> 1.100.1 (20ddd0171 2026-11-25)\n\
                    nightly-x86_64-unknown-linux-gnu - Up to date : 1.101.0-nightly (abc 2026-12-11)\n\
                    rustup - up to date : 1.29.3\n\
                    info: syncing channel updates\n";
        let l = parse_rustup_check(text);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].installed.as_deref(), Some("1.99.0"));
        assert_eq!(l[0].available.as_deref(), Some("1.100.1"));
        assert_eq!(l[1].available, None);
        let o = rustup_observation(&l[0]);
        assert_eq!(o.action.unwrap().command.as_deref(), Some("rustup update stable"));
        assert_eq!(
            rustup_observation(&l[2]).check,
            CheckResult::Current {
                available: Some("1.29.3".into())
            }
        );
    }
}
