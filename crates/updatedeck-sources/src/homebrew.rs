//! Homebrew formulae and casks.
//!
//! One read-only command: `brew info --json=v2 --installed`.
//!
//! * Formulae: Homebrew's own `outdated` verdict and `pkg_version` rules.
//! * Casks: Homebrew does not flag self-updating (`auto_updates`) casks as
//!   outdated, and its "installed" field is only what it installed, not what
//!   the app has since updated itself to. So for casks with an app artifact
//!   the real bundle version is read from the app and compared with the cask
//!   version, but only when both use the same numbering scheme.
//! * Freshness: Homebrew answers from its local catalog. If that catalog is
//!   older than [`STALE_AFTER_SECS`], "no update" is not trusted.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;
use updatedeck_core::version;

use crate::mac_apps::{BundleInfo, read_bundle};
use crate::util::{STALE_AFTER_SECS, find_program, newest_mtime, normalize_path};

#[derive(Debug, Deserialize)]
pub struct BrewInfo {
    #[serde(default)]
    pub formulae: Vec<Formula>,
    #[serde(default)]
    pub casks: Vec<Cask>,
}

#[derive(Debug, Deserialize)]
pub struct Formula {
    pub name: String,
    #[serde(default)]
    pub full_name: Option<String>,
    #[serde(default)]
    pub tap: Option<String>,
    #[serde(default)]
    pub desc: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub versions: FormulaVersions,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub installed: Vec<FormulaInstall>,
    /// Homebrew's verdict. Missing means Homebrew didn't say: the versions
    /// are compared instead, and "up to date" is never assumed.
    #[serde(default)]
    pub outdated: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct FormulaVersions {
    #[serde(default)]
    pub stable: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FormulaInstall {
    pub version: String,
    #[serde(default)]
    pub installed_on_request: bool,
}

#[derive(Debug, Deserialize)]
pub struct Cask {
    pub token: String,
    #[serde(default)]
    pub full_token: Option<String>,
    #[serde(default)]
    pub tap: Option<String>,
    #[serde(default)]
    pub name: Vec<String>,
    #[serde(default)]
    pub desc: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    pub version: String,
    #[serde(default)]
    pub installed: Option<String>,
    #[serde(default)]
    pub outdated: bool,
    #[serde(default)]
    pub auto_updates: Option<bool>,
    #[serde(default)]
    pub artifacts: Vec<serde_json::Value>,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub disabled: bool,
}

impl Cask {
    /// Install path of the first `app` artifact.
    pub fn app_target(&self, appdir: &Path) -> Option<PathBuf> {
        for a in &self.artifacts {
            let Some(app) = a.get("app") else { continue };
            // Current format: {"app": ["X.app"], "target": "/Applications/X.app"}
            if let Some(t) = a.get("target").and_then(|t| t.as_str()) {
                return Some(PathBuf::from(t));
            }
            let list = app.as_array()?;
            // Older format: {"app": ["X.app", {"target": "Y.app"}]}
            let target = list.iter().find_map(|v| v.get("target").and_then(|t| t.as_str()));
            let source = list.iter().find_map(|v| v.as_str())?;
            let name = target.unwrap_or_else(|| source.rsplit('/').next().unwrap_or(source));
            return Some(if name.starts_with('/') {
                PathBuf::from(name)
            } else {
                appdir.join(name)
            });
        }
        None
    }
}

pub fn parse_info(json: &str) -> Result<BrewInfo, String> {
    serde_json::from_str(json).map_err(|e| format!("couldn't read Homebrew's JSON output: {e}"))
}

fn pkg_version(f: &Formula) -> Option<String> {
    let stable = f.versions.stable.clone()?;
    Some(if f.revision > 0 {
        format!("{stable}_{}", f.revision)
    } else {
        stable
    })
}

pub fn formula_observation(f: &Formula) -> Observation {
    let id = f.full_name.clone().unwrap_or_else(|| f.name.clone());
    let mut o = Observation::new(SourceId::Homebrew, format!("formula:{id}"), f.name.clone());
    o.kind = "Formula".into();
    o.area = Area::Developer;
    o.version_scheme = VersionScheme::HomebrewFormula;
    o.provenance = Some(Provenance::PackageManager(SourceId::Homebrew));
    o.installed_version = f.installed.last().map(|i| i.version.clone());
    if let Some(d) = &f.desc {
        o.notes.push(d.clone());
    }
    if !f.installed.iter().any(|i| i.installed_on_request) {
        o.notes
            .push("Installed automatically as a dependency of another formula.".into());
    }
    if f.tap.as_deref() == Some("homebrew/core") {
        o.links.push(Link::new(
            "Homebrew formula page",
            format!("https://formulae.brew.sh/formula/{}", f.name),
        ));
    }
    if let Some(h) = &f.homepage {
        o.links.push(Link::new("Project homepage", h.clone()));
    }
    if f.deprecated || f.disabled {
        o.notes
            .push("Homebrew has deprecated or disabled this formula; it may stop receiving updates.".into());
    }
    let available = pkg_version(f);
    o.check = match (&available, &o.installed_version) {
        (None, _) => CheckResult::Unknown {
            reason: "This formula has no stable version in Homebrew (HEAD-only), so it can't be compared.".into(),
        },
        (Some(_), None) => CheckResult::Unknown {
            reason: "Homebrew lists this formula but no installed version.".into(),
        },
        (Some(a), Some(i)) => {
            let outdated = f
                .outdated
                .or_else(|| version::compare(VersionScheme::HomebrewFormula, i, a).map(|o| o == std::cmp::Ordering::Less));
            match outdated {
                Some(true) => CheckResult::Outdated {
                    available: a.clone(),
                    security: None,
                },
                Some(false) => CheckResult::Current {
                    available: Some(a.clone()),
                },
                None => CheckResult::Unknown {
                    reason: format!("Homebrew didn't say whether {i} is outdated, and it can't be compared with {a}."),
                },
            }
        }
    };
    if matches!(o.check, CheckResult::Outdated { .. }) {
        o.action = Some(if f.pinned {
            o.notes
                .push("Pinned in Homebrew: `brew upgrade` skips it until you unpin it.".into());
            NextAction::new(ActionKind::PackageManager, "Pinned in Homebrew: unpin, then update")
                .safe_command(&[&id], format!("brew unpin {id} && brew upgrade {id}"))
        } else {
            NextAction::new(ActionKind::PackageManager, "Update with Homebrew").safe_command(&[&id], format!("brew upgrade {id}"))
        });
    }
    o
}

/// `bundle_reader` is injected so fixture tests don't touch the disk.
pub fn cask_observation(c: &Cask, appdir: &Path, bundle_reader: &dyn Fn(&Path) -> Option<BundleInfo>) -> Observation {
    let id = c.full_token.clone().unwrap_or_else(|| c.token.clone());
    let display = c.name.first().cloned().unwrap_or_else(|| c.token.clone());
    let mut o = Observation::new(SourceId::Homebrew, format!("cask:{id}"), display.clone());
    o.kind = "Cask".into();
    o.version_scheme = VersionScheme::HomebrewCask;
    o.provenance = Some(Provenance::PackageManager(SourceId::Homebrew));
    o.installed_version = c.installed.clone();
    if let Some(d) = &c.desc {
        o.notes.push(d.clone());
    }
    if c.tap.as_deref() == Some("homebrew/cask") {
        o.links.push(Link::new(
            "Homebrew cask page",
            format!("https://formulae.brew.sh/cask/{}", c.token),
        ));
    }
    if let Some(h) = &c.homepage {
        o.links.push(Link::new("Project homepage", h.clone()));
    }
    if c.deprecated || c.disabled {
        o.notes
            .push("Homebrew has deprecated or disabled this cask; it may stop receiving updates.".into());
    }

    let auto_updates = c.auto_updates.unwrap_or(false);
    let upgrade_cmd = format!("brew upgrade --cask {id}");
    let update_action = || {
        if auto_updates {
            NextAction::new(
                ActionKind::BuiltInUpdater,
                format!("Open {display} and use its built-in updater"),
            )
            .safe_command(&[&id], upgrade_cmd.clone())
        } else {
            NextAction::new(ActionKind::PackageManager, "Update with Homebrew").safe_command(&[&id], upgrade_cmd.clone())
        }
    };
    if auto_updates {
        o.notes
            .push("This app updates itself; Homebrew's record can lag behind the real version.".into());
    }

    let target = c.app_target(appdir);
    let bundle = target.as_deref().and_then(bundle_reader);
    if let Some(t) = &target {
        let ts = t.to_string_lossy().to_string();
        o.location = Some(ts.clone());
        o.identity.push(IdentityKey::InstallPath(normalize_path(&ts)));
        if let Some(id) = bundle.as_ref().and_then(|b| b.bundle_id.clone()) {
            o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
        }
    }

    if c.version.eq_ignore_ascii_case("latest") {
        o.check = CheckResult::Unknown {
            reason: "This cask is unversioned (\"latest\"), so Homebrew can't tell whether it is current.".into(),
        };
        o.action = Some(if auto_updates {
            NextAction::new(
                ActionKind::BuiltInUpdater,
                format!("Open {display} and use its built-in updater"),
            )
        } else {
            NextAction::new(ActionKind::PackageManager, "Reinstall the latest build with Homebrew")
                .safe_command(&[&id], format!("brew upgrade --cask --greedy {id}"))
        });
        return o;
    }
    let marketing = c.version.split([',', ':']).next().unwrap_or(&c.version).to_string();

    if let Some(t) = &target {
        let Some(info) = bundle else {
            o.check = CheckResult::Unknown {
                reason: format!(
                    "Homebrew lists this app, but it isn't at {} any more (moved or deleted outside Homebrew?).",
                    t.display()
                ),
            };
            // No command to copy: `brew uninstall` also runs the cask's
            // uninstall steps, which is the person's call to make.
            o.notes.push(if updatedeck_core::is_shell_safe_word(&id) {
                format!(
                    "If you moved the app, move it back. If you deleted it on purpose, `brew uninstall --cask {id}` clears Homebrew's record; it also runs the cask's uninstall steps."
                )
            } else {
                "If you moved the app, move it back. If you deleted it on purpose, uninstalling the cask with Homebrew clears its record; it also runs the cask's uninstall steps.".into()
            });
            o.action = Some(NextAction::new(
                ActionKind::FixScan,
                "Not found where Homebrew installed it: move it back, or see the notes",
            ));
            return o;
        };
        if let Some(real) = info.version() {
            o.installed_version = Some(real.to_string());
            if let Some(rec) = &c.installed
                && version::compare_bundle_to_cask(real, rec) != Some(Ordering::Equal)
            {
                o.notes
                    .push(format!("Homebrew's record says {rec}; the app itself reports {real}."));
            }
            if same_scheme(real, &c.version, c.installed.as_deref()) {
                match version::compare_bundle_to_cask(real, &c.version) {
                    Some(Ordering::Less) => {
                        o.check = CheckResult::Outdated {
                            available: marketing,
                            security: None,
                        };
                        o.action = Some(update_action());
                        return o;
                    }
                    Some(_) => {
                        o.check = CheckResult::Current {
                            available: Some(marketing),
                        };
                        return o;
                    }
                    None => {}
                }
            } else {
                o.check = CheckResult::Unknown {
                    reason: format!(
                        "The app reports version {real}, which uses different numbering from Homebrew's {}; they can't be compared safely.",
                        c.version
                    ),
                };
                o.action = Some(
                    NextAction::new(
                        if auto_updates {
                            ActionKind::BuiltInUpdater
                        } else {
                            ActionKind::PackageManager
                        },
                        format!("Check for updates inside {display}"),
                    )
                    .safe_command(&[&id], upgrade_cmd),
                );
                return o;
            }
        }
    }

    // No app bundle to read (CLI tools, fonts, pkg installers): rely on
    // Homebrew's record.
    let installed = c.installed.clone().unwrap_or_default();
    let cmp = version::compare(VersionScheme::HomebrewCask, &installed, &c.version);
    o.check = match cmp {
        Some(Ordering::Less) if c.outdated => CheckResult::Outdated {
            available: marketing,
            security: None,
        },
        Some(Ordering::Less) if auto_updates => CheckResult::Unknown {
            reason: format!(
                "This app updates itself. Homebrew recorded {installed} at install time and can't see the version it runs now."
            ),
        },
        Some(Ordering::Less) => CheckResult::Outdated {
            available: marketing,
            security: None,
        },
        Some(_) => CheckResult::Current {
            available: Some(marketing),
        },
        None if c.outdated => CheckResult::Outdated {
            available: marketing,
            security: None,
        },
        None => CheckResult::Unknown {
            reason: format!("Homebrew's versions ({installed} vs {}) can't be compared.", c.version),
        },
    };
    match o.check {
        CheckResult::Outdated { .. } => o.action = Some(update_action()),
        CheckResult::Unknown { .. } if auto_updates => {
            o.action = Some(
                NextAction::new(
                    ActionKind::BuiltInUpdater,
                    format!("Use {display}'s own update command, or reinstall with Homebrew"),
                )
                .safe_command(&[&id], upgrade_cmd.clone()),
            )
        }
        _ => {}
    }
    o
}

/// Bundle and cask versions are comparable when their leading numbers are of
/// the same magnitude (162 vs 163, 3 vs 4), or the bundle's leading number
/// matches what Homebrew recorded. Brave, for example, reports "158.1.100.62"
/// while its cask says "1.101.63.0": not comparable.
fn same_scheme(bundle: &str, cask: &str, recorded: Option<&str>) -> bool {
    use crate::util::{leading_number, same_magnitude};
    same_magnitude(bundle, cask)
        || (leading_number(bundle).is_some() && recorded.and_then(leading_number) == leading_number(bundle))
}

pub fn observations(info: &BrewInfo, appdir: &Path, bundle_reader: &dyn Fn(&Path) -> Option<BundleInfo>) -> Vec<Observation> {
    let mut v: Vec<Observation> = info.formulae.iter().map(formula_observation).collect();
    v.extend(info.casks.iter().map(|c| cask_observation(c, appdir, bundle_reader)));
    v
}

/// Homebrew's download cache, where the JSON API catalog lives.
fn cache_dir() -> Option<PathBuf> {
    if let Some(c) = std::env::var_os("HOMEBREW_CACHE") {
        return Some(PathBuf::from(c));
    }
    let home = dirs::home_dir()?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Caches/Homebrew")
    } else {
        home.join(".cache/Homebrew")
    })
}

/// When the catalog was last refreshed: newest API JSON, or the last git fetch
/// of Homebrew itself when the JSON API is disabled.
pub fn catalog_refreshed_at(brew: &Path) -> Option<UnixTime> {
    let api = cache_dir()
        .map(|c| c.join("api"))
        .and_then(|d| newest_mtime(&d, &|n| n.ends_with(".jws.json")));
    let prefix = brew.parent()?.parent()?;
    let git = crate::util::mtime(&prefix.join(".git/FETCH_HEAD"))
        .or_else(|| crate::util::mtime(&prefix.join("Homebrew/.git/FETCH_HEAD")));
    match (api, git) {
        (Some(a), Some(g)) => Some(a.max(g)),
        (a, g) => a.or(g),
    }
}

#[derive(Default)]
pub struct Homebrew {
    /// Override for tests; default looks in the standard prefixes and PATH.
    pub brew_path: Option<PathBuf>,
}

impl SourceAdapter for Homebrew {
    fn id(&self) -> SourceId {
        SourceId::Homebrew
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(90)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let brew = self
            .brew_path
            .clone()
            .or_else(|| {
                find_program(
                    "brew",
                    &[
                        "/opt/homebrew/bin/brew",
                        "/usr/local/bin/brew",
                        "/home/linuxbrew/.linuxbrew/bin/brew",
                    ],
                )
            })
            .ok_or_else(|| AdapterError::Unavailable("Homebrew is not installed (https://brew.sh)".into()))?;
        ctx.progress("Asking Homebrew for installed formulae and casks…");
        let out = Cmd::new(brew.to_string_lossy())
            .args(["info", "--json=v2", "--installed"])
            .env("HOMEBREW_NO_COLOR", "1")
            .env("HOMEBREW_NO_EMOJI", "1")
            .env("HOMEBREW_NO_ENV_HINTS", "1")
            .run(&ctx.cancel, ctx.deadline)?;
        ctx.check_cancelled()?;
        let info = parse_info(&out.stdout).map_err(AdapterError::Failed)?;
        ctx.progress(format!(
            "Comparing {} formulae and {} casks…",
            info.formulae.len(),
            info.casks.len()
        ));
        let appdir = PathBuf::from("/Applications");
        let observations = observations(&info, &appdir, &|p| read_bundle(p));

        let now = now_unix();
        let freshness = match catalog_refreshed_at(&brew) {
            Some(t) if now.saturating_sub(t) > STALE_AFTER_SECS => Freshness::Stale {
                refreshed_at: t,
                refresh_hint: "brew update".into(),
            },
            Some(t) => Freshness::Fresh { refreshed_at: Some(t) },
            // Unknown age is not proof of a current catalog.
            None => Freshness::Stale {
                refreshed_at: 0,
                refresh_hint: "brew update".into(),
            },
        };
        let mut notes = vec![format!("Ran `{} info --json=v2 --installed`.", brew.display())];
        if let Freshness::Fresh { refreshed_at: Some(t) } = &freshness {
            notes.push(format!(
                "Homebrew's catalog was refreshed {}.",
                updatedeck_core::timefmt::relative(*t, now)
            ));
        }
        Ok(SourceOutput {
            observations,
            freshness: Some(freshness),
            tool_version: None,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/brew_info_installed.json");

    fn reader(p: &Path) -> Option<BundleInfo> {
        let v = |s: &str| {
            Some(BundleInfo {
                short_version: Some(s.into()),
                bundle_id: Some(format!("com.test.{}", p.display())),
                ..Default::default()
            })
        };
        match p.to_str()? {
            "/Applications/Hex.app" => v("3.7.0"),
            "/Applications/Editor.app" => v("1.150.0"),
            "/Applications/Browser.app" => v("158.1.100.62"),
            "/Applications/SelfUpdater.app" => v("162.0.1"),
            _ => None,
        }
    }

    fn obs() -> Vec<Observation> {
        observations(&parse_info(FIXTURE).unwrap(), Path::new("/Applications"), &reader)
    }

    fn find<'a>(v: &'a [Observation], id: &str) -> &'a Observation {
        v.iter().find(|o| o.native_id == id).unwrap_or_else(|| panic!("{id} missing"))
    }

    #[test]
    fn formulae() {
        let v = obs();
        let gh = find(&v, "formula:gh");
        assert_eq!(
            gh.check,
            CheckResult::Outdated {
                available: "2.107.0".into(),
                security: None
            }
        );
        assert_eq!(gh.action.as_ref().unwrap().command.as_deref(), Some("brew upgrade gh"));
        let wrk = find(&v, "formula:wrk");
        assert_eq!(wrk.installed_version.as_deref(), Some("4.2.0_2"));
        assert_eq!(
            wrk.check,
            CheckResult::Current {
                available: Some("4.2.0_2".into())
            }
        );
        let pinned = find(&v, "formula:pinned-tool");
        assert!(
            pinned
                .action
                .as_ref()
                .unwrap()
                .command
                .as_deref()
                .unwrap()
                .starts_with("brew unpin")
        );
        let head = find(&v, "formula:someone/tap/head-only");
        assert!(matches!(head.check, CheckResult::Unknown { .. }));
        let dep = find(&v, "formula:libdep");
        assert!(dep.notes.iter().any(|n| n.contains("dependency")));
    }

    #[test]
    fn casks_use_real_bundle_versions() {
        let v = obs();
        // Outdated per bundle and per Homebrew.
        let hex = find(&v, "cask:hex");
        assert_eq!(
            hex.check,
            CheckResult::Outdated {
                available: "3.8.1".into(),
                security: None
            }
        );
        assert_eq!(hex.action.as_ref().unwrap().kind, ActionKind::BuiltInUpdater);
        assert!(
            hex.identity
                .contains(&IdentityKey::InstallPath("/applications/hex.app".into()))
        );
        // Homebrew recorded an older version but the app updated itself.
        let ed = find(&v, "cask:editor");
        assert_eq!(ed.installed_version.as_deref(), Some("1.150.0"));
        assert!(matches!(ed.check, CheckResult::Current { .. }));
        assert!(ed.notes.iter().any(|n| n.contains("Homebrew's record says 1.149.0")));
        // Brew says not outdated (auto_updates) but the bundle is older: outdated.
        let su = find(&v, "cask:selfupdater");
        assert_eq!(
            su.check,
            CheckResult::Outdated {
                available: "163.0".into(),
                security: None
            }
        );
        // Different numbering: not comparable.
        let br = find(&v, "cask:browser");
        assert!(matches!(&br.check, CheckResult::Unknown { reason } if reason.contains("different numbering")));
        // App deleted outside Homebrew.
        let gone = find(&v, "cask:gone");
        assert!(matches!(&gone.check, CheckResult::Unknown { reason } if reason.contains("isn't at")));
        // Unversioned cask.
        assert!(matches!(find(&v, "cask:nightly").check, CheckResult::Unknown { .. }));
        // CLI cask without app, self-updating, old record: unknown, not "up to date".
        assert!(matches!(find(&v, "cask:cli-tool").check, CheckResult::Unknown { .. }));
    }

    #[test]
    fn old_artifact_format() {
        let c: Cask =
            serde_json::from_str(r#"{"token":"x","version":"1","artifacts":[{"app":["X.app",{"target":"Renamed.app"}]}]}"#)
                .unwrap();
        assert_eq!(
            c.app_target(Path::new("/Applications")),
            Some(PathBuf::from("/Applications/Renamed.app"))
        );
    }

    #[test]
    fn a_missing_verdict_is_not_up_to_date() {
        let f = |extra: &str| -> Formula {
            serde_json::from_str(&format!(
                r#"{{"name":"x","full_name":"x","versions":{{"stable":"2.0"}},"installed":[{{"version":"1.0"}}]{extra}}}"#
            ))
            .unwrap()
        };
        assert!(matches!(formula_observation(&f("")).check, CheckResult::Outdated { .. }));
        assert!(matches!(
            formula_observation(&f(r#","outdated":false"#)).check,
            CheckResult::Current { .. }
        ));
        let same: Formula =
            serde_json::from_str(r#"{"name":"x","full_name":"x","versions":{"stable":"1.0"},"installed":[{"version":"1.0"}]}"#)
                .unwrap();
        assert!(matches!(formula_observation(&same).check, CheckResult::Current { .. }));
    }

    #[test]
    fn bad_json_is_a_failure_not_empty() {
        assert!(parse_info("Error: something").is_err());
    }
}
