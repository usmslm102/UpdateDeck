//! Global JavaScript packages: npm (per Node install), pnpm and Bun.
//!
//! * **npm**: every Node install found in the usual places (Homebrew, the
//!   system, nvm, fnm, the Windows installer) is asked with its own npm:
//!   `npm ls -g --json --long` for the inventory and `npm outdated -g --json`
//!   for newer versions. npm reads your registry settings (`.npmrc`), so a
//!   private registry is respected. Installs that share a global folder are
//!   listed once.
//! * **pnpm**: `pnpm ls -g --json` and `pnpm outdated -g --format json`.
//! * **Bun**: Bun's global `package.json` and installed versions, compared
//!   with the npm registry's `latest` tag.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;

use crate::net::Http;
use crate::util::{DEV_OFFLINE, NAMES_OFF, dev_observation, find_program, home_dir, registry_check, tool_path};

// ------------------------------------------------------------------ npm

/// One Node installation with its bundled npm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInstall {
    /// "Node 24.1.0 (nvm)".
    pub label: String,
    pub node: PathBuf,
    pub npm_cli: PathBuf,
    /// Directory to put first on PATH while npm runs.
    pub bin_dir: PathBuf,
    /// How to make this install active for the update command, if needed.
    pub activate_hint: Option<String>,
}

fn install_at(prefix: &Path, label: String, activate_hint: Option<String>) -> Option<NodeInstall> {
    // A relative prefix (say, from `NVM_DIR`) would resolve against the
    // working directory: never run a `node` found that way.
    if !prefix.is_absolute() {
        return None;
    }
    let (node, mut npm_cli, bin_dir) = if cfg!(windows) {
        (
            prefix.join("node.exe"),
            prefix.join("node_modules/npm/bin/npm-cli.js"),
            prefix.to_path_buf(),
        )
    } else {
        (
            prefix.join("bin/node"),
            prefix.join("lib/node_modules/npm/bin/npm-cli.js"),
            prefix.join("bin"),
        )
    };
    // Debian/Ubuntu package npm separately under /usr/share/nodejs.
    let debian = prefix.join("share/nodejs/npm/bin/npm-cli.js");
    if !npm_cli.is_file() && debian.is_file() {
        npm_cli = debian;
    }
    (node.is_file() && npm_cli.is_file()).then_some(NodeInstall {
        label,
        node,
        npm_cli,
        bin_dir,
        activate_hint,
    })
}

/// Node installs in well-known places. No PATH crawling beyond these.
pub fn node_installs() -> Vec<NodeInstall> {
    let mut v = Vec::new();
    // Homebrew's node lives in its Cellar; resolve the `opt` link.
    for (prefix, label) in [
        ("/opt/homebrew/opt/node", "Homebrew"),
        ("/usr/local/opt/node", "Homebrew"),
        ("/usr/local", "system"),
        ("/usr", "system"),
        (r"C:\Program Files\nodejs", "installer"),
    ] {
        let p = PathBuf::from(prefix);
        // Each platform's paths are relative on the others.
        if !p.is_absolute() {
            continue;
        }
        if let Ok(real) = std::fs::canonicalize(&p)
            && let Some(i) = install_at(&real, format!("Node ({label})"), None)
        {
            v.push(i);
        }
    }
    if let Some(home) = home_dir() {
        let nvm = std::env::var_os("NVM_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".nvm"));
        for (root, manager) in [
            (nvm.join("versions/node"), "nvm"),
            (home.join(".fnm/node-versions"), "fnm"),
            (home.join("Library/Application Support/fnm/node-versions"), "fnm"),
            (home.join(".local/share/fnm/node-versions"), "fnm"),
        ] {
            let Ok(entries) = std::fs::read_dir(&root) else { continue };
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            dirs.sort();
            for d in dirs {
                let ver = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let prefix = if manager == "fnm" { d.join("installation") } else { d.clone() };
                // The version comes from a folder name: only a plain word
                // goes into a suggested command.
                let plain = ver.trim_start_matches('v');
                let hint = updatedeck_core::model::is_shell_safe_word(plain).then(|| format!("{manager} use {plain}"));
                if let Some(i) = install_at(&prefix, format!("Node {} ({manager})", ver.trim_start_matches('v')), hint) {
                    v.push(i);
                }
            }
        }
    }
    // Same node binary reached twice (e.g. /usr/local and Homebrew on Intel).
    let mut seen = HashSet::new();
    v.retain(|i| seen.insert(std::fs::canonicalize(&i.node).unwrap_or_else(|_| i.node.clone())));
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalPackage {
    pub name: String,
    pub version: Option<String>,
    /// Installed from git, a tarball URL or a local folder: no registry
    /// version to compare with.
    pub non_registry: Option<String>,
}

/// `npm ls -g --depth=0 --json --long` → (global folder, packages).
pub fn parse_npm_ls(json: &str) -> Result<(Option<String>, Vec<GlobalPackage>), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("unexpected npm output ({e})"))?;
    let path = v.get("path").and_then(Value::as_str).map(str::to_string);
    let mut out = Vec::new();
    if let Some(deps) = v.get("dependencies").and_then(Value::as_object) {
        for (name, d) in deps {
            let resolved = d.get("resolved").and_then(Value::as_str).unwrap_or("");
            let real_name = d.get("name").and_then(Value::as_str);
            let non_registry = if d.get("link").and_then(Value::as_bool) == Some(true) || resolved.starts_with("file:") {
                Some("linked from a local folder".to_string())
            } else if let Some(real) = real_name.filter(|r| *r != name) {
                // `npm i -g alias@npm:real`: looking up the alias name would
                // check an unrelated package.
                Some(format!("installed under the alias {name} for {real}"))
            } else if resolved.starts_with("git") || resolved.contains("github.com") && !resolved.contains("registry") {
                Some(format!("installed from {}", crate::util::redact_url(resolved)))
            } else {
                None
            };
            out.push(GlobalPackage {
                name: name.clone(),
                version: d.get("version").and_then(Value::as_str).map(str::to_string),
                non_registry,
            });
        }
    }
    Ok((path, out))
}

/// Packages `outdated` listed: name → newest version (`None` when the entry
/// had no usable version). [`package_observations`] reads a package missing
/// from the map as up to date, so the map must only be complete evidence:
/// pnpm reports registry failures as errors, but npm silently skips them,
/// so npm's map is completed with `npm view` first (see [`NpmGlobal`]).
pub type Outdated = BTreeMap<String, Option<String>>;

/// `npm outdated -g --json` / `pnpm outdated -g --format json` → name → latest.
/// An `error` object (offline, registry failure) is an error, and so is
/// anything that isn't a JSON object: a check that didn't finish must not
/// read as "nothing is outdated".
pub fn parse_outdated(json: &str) -> Result<Outdated, String> {
    let trimmed = json.trim();
    let v: Value = serde_json::from_str(trimmed).map_err(|e| format!("unexpected output ({e})"))?;
    if let Some(err) = v.get("error") {
        let summary = err
            .get("summary")
            .and_then(Value::as_str)
            .or_else(|| err.get("message").and_then(Value::as_str))
            .unwrap_or("the registry couldn't be reached");
        return Err(updatedeck_core::redact::text(summary.lines().next().unwrap_or("")));
    }
    let map = v.as_object().ok_or("unexpected output (not a JSON object)")?;
    let mut out = Outdated::new();
    for (name, d) in map {
        // Every entry must look like a package record: an object with at
        // least one of the version fields both tools write. Anything else
        // (`"code": "E401"`, a message string) is a diagnostic, not data.
        let Some(rec) = d.as_object() else {
            return Err(format!("unexpected output (\"{name}\" isn't a package record)"));
        };
        if !["current", "wanted", "latest"].iter().any(|k| rec.contains_key(*k)) {
            return Err(format!("unexpected output (\"{name}\" has no version fields)"));
        }
        let latest = rec.get("latest").and_then(Value::as_str).filter(|l| !l.trim().is_empty());
        out.insert(name.clone(), latest.map(str::to_string));
    }
    Ok(out)
}

/// `npm view <name>@latest version --json`: the version as a JSON string,
/// or an error object.
pub fn parse_npm_view(stdout: &str, code: Option<i32>) -> Result<String, String> {
    let v: Value = serde_json::from_str(stdout.trim()).map_err(|_| match code {
        Some(0) => "unexpected output".to_string(),
        _ => "the registry didn't answer".to_string(),
    })?;
    if let Some(err) = v.get("error") {
        let summary = err
            .get("summary")
            .and_then(Value::as_str)
            .or_else(|| err.get("code").and_then(Value::as_str))
            .unwrap_or("the registry didn't answer");
        return Err(updatedeck_core::redact::text(summary.lines().next().unwrap_or("")));
    }
    match (code, v.as_str().map(str::trim)) {
        (Some(0), Some(ver)) if !ver.is_empty() => Ok(ver.to_string()),
        _ => Err("the registry's answer had no version".into()),
    }
}

/// An error line from npm or pnpm on stderr (`npm ERR!`, `npm error`,
/// `ERR_PNPM_…`), as opposed to warnings and notices.
fn reports_error(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("npm ERR!") || l.starts_with("npm error") || l.contains("ERR_PNPM_") || l.starts_with("ERROR"))
}

/// The whole `outdated` run: exit code 0 means nothing is outdated, 1 means
/// some packages are (both npm and pnpm); anything else, or no output where
/// some was due, is a failed check.
pub fn outdated_from_run(stdout: &str, stderr: &str, code: Option<i32>) -> Result<Outdated, String> {
    let last_err = || {
        let line = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("no output")
            .trim();
        updatedeck_core::redact::text(line)
    };
    if let Some(e) = reports_error(stderr) {
        return Err(e.to_string());
    }
    match code {
        Some(0) if stdout.trim().is_empty() && stderr.trim().is_empty() => Ok(Outdated::new()),
        // Exit 1 means "some packages are outdated": it must list some.
        Some(1) => match parse_outdated(stdout) {
            Ok(o) if o.is_empty() => Err(format!("it reported a problem but listed nothing ({})", last_err())),
            other => other,
        },
        Some(0) if !stdout.trim().is_empty() => parse_outdated(stdout),
        Some(0) => Err(last_err()),
        Some(c) => match parse_outdated(stdout) {
            Err(e) if !stdout.trim().is_empty() => Err(e),
            _ => Err(format!("exit code {c}: {}", last_err())),
        },
        None => Err("it was stopped".into()),
    }
}

/// Turn inventory plus outdated info into observations.
pub fn package_observations(
    source: SourceId,
    scope: &str,
    packages: &[GlobalPackage],
    outdated: Result<&Outdated, &str>,
    upgrade: &dyn Fn(&str) -> String,
    kind: &str,
    registry_page: bool,
) -> Vec<Observation> {
    packages
        .iter()
        .map(|p| {
            let mut o = dev_observation(source, format!("{scope}:{}", p.name), &p.name, p.version.clone(), kind);
            o.notes.push(format!("Global package of {scope}."));
            if registry_page && p.non_registry.is_none() {
                o.links
                    .push(Link::new("npm page", format!("https://www.npmjs.com/package/{}", p.name)));
            }
            o.check = if let Some(why) = &p.non_registry {
                CheckResult::Unknown {
                    reason: format!("Not from the package registry ({why}), so there's no published version to compare with."),
                }
            } else {
                match outdated {
                    Err(reason) => CheckResult::Unknown {
                        reason: reason.to_string(),
                    },
                    Ok(map) => match (map.get(&p.name), &p.version) {
                        (Some(Some(latest)), _) => registry_check(VersionScheme::SemVer, p.version.as_deref(), latest),
                        (Some(None), _) => CheckResult::Unknown {
                            reason: format!("{scope} listed it as outdated but didn't say which version is newest."),
                        },
                        // Not listed as outdated after a successful check.
                        (None, Some(v)) => CheckResult::Current {
                            available: Some(v.clone()),
                        },
                        (None, None) => CheckResult::Unknown {
                            reason: format!("{scope} didn't report which version is installed."),
                        },
                    },
                }
            };
            o.action = Some(match &o.check {
                CheckResult::Outdated { .. } => NextAction::new(ActionKind::PackageManager, "Update the global package")
                    .safe_command(&[&p.name], upgrade(&p.name)),
                CheckResult::Current { .. } => NextAction::none(),
                _ => NextAction::new(ActionKind::Manual, "Reinstall it from where it came from to update"),
            });
            o
        })
        .collect()
}

pub struct NpmGlobal {
    pub online: bool,
}

impl SourceAdapter for NpmGlobal {
    fn id(&self) -> SourceId {
        SourceId::NpmGlobal
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let installs = node_installs();
        if installs.is_empty() {
            return Err(AdapterError::Unavailable("no Node.js install found".into()));
        }
        let mut observations = Vec::new();
        let mut notes = Vec::new();
        let mut seen_prefixes = HashSet::new();
        for inst in &installs {
            ctx.check_cancelled()?;
            ctx.progress(format!("Reading global packages of {}…", inst.label));
            let path = tool_path(std::slice::from_ref(&inst.bin_dir)).to_string_lossy().to_string();
            let npm = |args: &[&str], deadline: Instant| {
                Cmd::new(inst.node.to_string_lossy())
                    .arg(inst.npm_cli.to_string_lossy())
                    .args(args.iter().copied())
                    .env("PATH", path.as_str())
                    .env("NO_COLOR", "1")
                    .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
                    .env("NPM_CONFIG_FUND", "false")
                    .allow_nonzero()
                    .run(&ctx.cancel, deadline)
            };
            let deadline = (Instant::now() + Duration::from_secs(20)).min(ctx.deadline);
            let ls = npm(&["ls", "-g", "--depth=0", "--json", "--long"], deadline)?;
            let (prefix, packages) = match parse_npm_ls(&ls.stdout) {
                Ok(x) => x,
                Err(e) => {
                    notes.push(format!("{}: {e}", inst.label));
                    continue;
                }
            };
            if let Some(p) = &prefix
                && !seen_prefixes.insert(p.clone())
            {
                continue; // Same global folder as an install already listed.
            }
            let mut outdated = if !self.online {
                Err(DEV_OFFLINE.to_string())
            } else {
                let deadline = (Instant::now() + Duration::from_secs(30)).min(ctx.deadline);
                let out = npm(&["outdated", "-g", "--json"], deadline)?;
                outdated_from_run(&out.stdout, &out.stderr, out.code).map_err(|e| format!("npm couldn't check the registry: {e}"))
            };
            // `npm outdated` silently skips packages the registry answers
            // 404, 403 or ETARGET for, so "not listed" isn't evidence of
            // "up to date". Each package it left out is asked for directly.
            let mut failed: BTreeMap<String, String> = BTreeMap::new();
            if let Ok(map) = &mut outdated {
                let unlisted: Vec<&GlobalPackage> = packages
                    .iter()
                    .filter(|p| p.non_registry.is_none() && p.version.is_some() && !map.contains_key(&p.name))
                    .collect();
                if !unlisted.is_empty() {
                    ctx.progress(format!("Confirming {} packages with the registry…", unlisted.len()));
                }
                let answers = crate::net::map_parallel(&unlisted, 4, ctx, |p| {
                    if !is_npm_name(&p.name) {
                        return Err("its name isn't a valid npm package name, so it wasn't looked up".to_string());
                    }
                    let deadline = (Instant::now() + Duration::from_secs(20)).min(ctx.deadline);
                    let spec = format!("{}@latest", p.name);
                    let out = npm(&["view", &spec, "version", "--json"], deadline).map_err(|e| e.to_string())?;
                    parse_npm_view(&out.stdout, out.code)
                });
                for (p, answer) in unlisted.iter().zip(answers) {
                    match answer {
                        Some(Ok(latest)) => {
                            map.insert(p.name.clone(), Some(latest));
                        }
                        Some(Err(e)) => {
                            failed.insert(p.name.clone(), format!("npm couldn't look it up in the registry: {e}"));
                        }
                        None => {
                            failed.insert(p.name.clone(), "Not checked before the scan stopped.".into());
                        }
                    }
                }
            }
            let hint = inst.activate_hint.clone();
            let upgrade = |name: &str| match &hint {
                Some(h) => format!("{h} && npm install -g {name}@latest"),
                None => format!("npm install -g {name}@latest"),
            };
            let (checked, unchecked): (Vec<GlobalPackage>, Vec<GlobalPackage>) =
                packages.into_iter().partition(|p| !failed.contains_key(&p.name));
            observations.extend(package_observations(
                SourceId::NpmGlobal,
                &inst.label,
                &checked,
                outdated.as_ref().map_err(String::as_str),
                &upgrade,
                "npm package",
                true,
            ));
            for p in &unchecked {
                observations.extend(package_observations(
                    SourceId::NpmGlobal,
                    &inst.label,
                    std::slice::from_ref(p),
                    Err(failed[&p.name].as_str()),
                    &upgrade,
                    "npm package",
                    true,
                ));
            }
        }
        notes.insert(
            0,
            format!(
                "Node installs: {}.",
                installs.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(", ")
            ),
        );
        Ok(SourceOutput {
            observations,
            freshness: Some(if self.online {
                Freshness::Fresh {
                    refreshed_at: Some(now_unix()),
                }
            } else {
                Freshness::NotApplicable
            }),
            tool_version: None,
            notes,
        })
    }
}

// ------------------------------------------------------------------ pnpm

fn pnpm_program() -> Option<PathBuf> {
    let mut known: Vec<String> = Vec::new();
    if let Some(h) = std::env::var_os("PNPM_HOME") {
        known.push(PathBuf::from(h).join("pnpm").to_string_lossy().to_string());
    }
    if let Some(home) = home_dir() {
        for d in [
            "Library/pnpm",
            ".local/share/pnpm",
            "Library/pnpm/bin",
            ".local/share/pnpm/bin",
        ] {
            known.push(home.join(d).join("pnpm").to_string_lossy().to_string());
        }
    }
    known.push("/opt/homebrew/bin/pnpm".into());
    known.push("/usr/local/bin/pnpm".into());
    let refs: Vec<&str> = known.iter().map(String::as_str).collect();
    find_program("pnpm", &refs)
}

/// `pnpm ls -g --depth=0 --json`: a list of projects (one per global dir).
pub fn parse_pnpm_ls(json: &str) -> Result<Vec<GlobalPackage>, String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("unexpected pnpm output ({e})"))?;
    let projects = v.as_array().cloned().unwrap_or_else(|| vec![v.clone()]);
    let mut out = Vec::new();
    for p in projects {
        for key in ["dependencies", "devDependencies"] {
            if let Some(deps) = p.get(key).and_then(Value::as_object) {
                for (name, d) in deps {
                    let version = d.get("version").and_then(Value::as_str).map(str::to_string);
                    let non_registry = version
                        .as_deref()
                        .filter(|v| v.starts_with("link:") || v.starts_with("file:") || v.contains("://"))
                        .map(|v| format!("installed from {}", crate::util::redact_url(v)));
                    out.push(GlobalPackage {
                        name: name.clone(),
                        version: version.filter(|_| non_registry.is_none()),
                        non_registry,
                    });
                }
            }
        }
    }
    Ok(out)
}

pub struct PnpmGlobal {
    pub online: bool,
}

impl SourceAdapter for PnpmGlobal {
    fn id(&self) -> SourceId {
        SourceId::PnpmGlobal
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let pnpm = pnpm_program().ok_or_else(|| AdapterError::Unavailable("pnpm is not installed".into()))?;
        let path = tool_path(&node_installs().iter().map(|i| i.bin_dir.clone()).take(1).collect::<Vec<_>>())
            .to_string_lossy()
            .to_string();
        let run = |args: &[&str], secs: u64| {
            Cmd::new(pnpm.to_string_lossy())
                .args(args.iter().copied())
                .env("PATH", path.as_str())
                .env("NO_COLOR", "1")
                .env("PNPM_DISABLE_SELF_UPDATE_CHECK", "true")
                .allow_nonzero()
                .run(&ctx.cancel, (Instant::now() + Duration::from_secs(secs)).min(ctx.deadline))
        };
        ctx.progress("Reading pnpm global packages…");
        let ls = run(&["ls", "-g", "--depth=0", "--json"], 20)?;
        let packages = parse_pnpm_ls(&ls.stdout).map_err(AdapterError::Failed)?;
        let outdated = if !self.online {
            Err(DEV_OFFLINE.to_string())
        } else if packages.is_empty() {
            Ok(Outdated::new())
        } else {
            ctx.progress("Asking the registry for newer versions…");
            let out = run(&["outdated", "-g", "--format", "json"], 30)?;
            outdated_from_run(&out.stdout, &out.stderr, out.code).map_err(|e| format!("pnpm couldn't check the registry: {e}"))
        };
        let observations = package_observations(
            SourceId::PnpmGlobal,
            "pnpm",
            &packages,
            outdated.as_ref().map_err(String::as_str),
            &|name| format!("pnpm add -g {name}@latest"),
            "pnpm package",
            true,
        );
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![format!("Using {}.", pnpm.display())],
        })
    }
}

// ------------------------------------------------------------------ Bun

#[derive(Debug, Deserialize)]
struct PackageJson {
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default)]
    version: Option<String>,
}

fn bun_global_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("BUN_INSTALL_GLOBAL_DIR") {
        return Some(PathBuf::from(d));
    }
    let base = std::env::var_os("BUN_INSTALL")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".bun")))?;
    Some(base.join("install/global"))
}

/// Bun's global folder → packages with their installed versions.
/// Whether `name` is a plausible npm package name (`name` or
/// `@scope/name`): URL-safe ASCII, no path tricks. Names that fail are
/// neither looked up nor used as paths.
pub fn is_npm_name(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['.', '_', '-'])
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
    };
    name.len() <= 214
        && match name.strip_prefix('@') {
            Some(scoped) => scoped.split_once('/').is_some_and(|(s, n)| part(s) && part(n)),
            None => part(name),
        }
}

/// Whether a `package.json` dependency spec asks the registry for a
/// version: a range or a dist-tag (`^1.2.3`, `>=2 <3`, `1.x`, `latest`).
/// Anything else (`owner/repo`, `./dir`, `file:`, `git+https:`, a tarball,
/// `npm:` aliases) installs something the package's name doesn't identify.
pub fn is_registry_range(spec: &str) -> bool {
    let s = spec.trim();
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with(".tgz")
        && !s.ends_with(".tar.gz")
        && !s.ends_with(".tar")
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '^' | '~' | '<' | '>' | '=' | '|' | '*' | '-' | '+' | '_')
        })
}

pub fn bun_packages(global: &Path) -> Option<Vec<GlobalPackage>> {
    let manifest: PackageJson =
        serde_json::from_slice(&crate::util::read_small_bytes(&global.join("package.json"), 4 * 1024 * 1024).ok()?).ok()?;
    Some(
        manifest
            .dependencies
            .iter()
            .map(|(name, spec)| {
                if !is_npm_name(name) {
                    return GlobalPackage {
                        name: name.clone(),
                        version: None,
                        non_registry: Some("its name isn't a valid npm package name".into()),
                    };
                }
                let installed =
                    crate::util::read_small_bytes(&global.join("node_modules").join(name).join("package.json"), 4 * 1024 * 1024)
                        .ok()
                        .and_then(|b| serde_json::from_slice::<PackageJson>(&b).ok())
                        .and_then(|p| p.version);
                // An `npm:` alias installs another package under this name:
                // looking up this name would check an unrelated package.
                let non_registry = if let Some(real) = spec.strip_prefix("npm:") {
                    Some(format!(
                        "installed under the alias {name} for {}",
                        crate::util::redact_url(real)
                    ))
                } else {
                    (!is_registry_range(spec)).then(|| format!("installed from {}", crate::util::redact_url(spec)))
                };
                GlobalPackage {
                    name: name.clone(),
                    version: installed,
                    non_registry,
                }
            })
            .collect(),
    )
}

/// Where Bun is told to install from, when that isn't the public npm
/// registry: for every package (`None` scope) or for one `@scope`. Read from
/// the environment, `.npmrc` and `bunfig.toml` in the home folder.
pub fn bun_custom_registries() -> Vec<(Option<String>, String)> {
    let mut found = Vec::new();
    // BUN_CONFIG_REGISTRY, NPM_CONFIG_REGISTRY, npm_config_@corp:registry…
    for (var, v) in std::env::vars_os() {
        let name = var.to_string_lossy().to_ascii_lowercase();
        if (name.starts_with("npm_config_") || name.starts_with("bun_config_"))
            && name.ends_with("registry")
            && !v.is_empty()
            && !only_npmjs(&v.to_string_lossy())
        {
            found.push((None, format!("the {} environment variable", var.to_string_lossy())));
        }
    }
    let Some(home) = home_dir() else { return found };
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    for f in [home.join(".npmrc"), home.join(".bunfig.toml"), config.join(".bunfig.toml")] {
        match crate::util::read_small(&f, 1024 * 1024) {
            Ok(text) => {
                let toml = f.extension().is_some_and(|e| e == "toml");
                for scope in custom_registry_scopes(&text, toml) {
                    found.push((scope, f.display().to_string()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Exists but can't be read: what it sets is unknown.
            Err(_) => found.push((None, format!("{} (which couldn't be read)", f.display()))),
        }
    }
    found
}

/// Whether every address in a setting's value is the public npm registry
/// (by exact host). A value with no address (an inline table without a URL,
/// say) isn't.
pub fn only_npmjs(value: &str) -> bool {
    let urls: Vec<&str> = value
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '{' | '}' | ',' | '='))
        .filter(|t| t.contains("://"))
        .collect();
    !urls.is_empty()
        && urls
            .iter()
            .all(|u| crate::util::url_host(u).is_some_and(|h| h == "registry.npmjs.org"))
}

/// Registry settings in an `.npmrc` (`toml == false`) or `bunfig.toml` that
/// aren't the public npm registry: `None` for the default registry,
/// `Some("@scope")` for one scope. A `bunfig.toml` that isn't valid TOML
/// counts as setting the default registry: what it sets is unknown.
pub fn custom_registry_scopes(text: &str, toml: bool) -> Vec<Option<String>> {
    if toml {
        return bunfig_custom_scopes(text);
    }
    let mut out = Vec::new();
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with(['#', ';']) {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else { continue };
        let (k, v) = (k.trim().trim_matches(['"', '\'']), v.trim());
        if only_npmjs(v) {
            continue;
        }
        if k == "registry" {
            out.push(None);
        } else if let Some(scope) = k.strip_suffix(":registry").filter(|s| s.starts_with('@')) {
            out.push(Some(scope.to_string()));
        }
    }
    out
}

/// `bunfig.toml`, parsed as TOML, so dotted keys (`install.registry = …`)
/// and inline tables read the same as sections.
fn bunfig_custom_scopes(text: &str) -> Vec<Option<String>> {
    let Ok(root) = toml::from_str::<toml::Table>(text) else {
        return vec![None];
    };
    fn urls(v: &toml::Value, out: &mut Vec<String>) {
        match v {
            toml::Value::String(s) => out.push(s.clone()),
            toml::Value::Array(a) => a.iter().for_each(|x| urls(x, out)),
            toml::Value::Table(t) => t.values().for_each(|x| urls(x, out)),
            _ => {}
        }
    }
    let public = |v: &toml::Value| {
        let mut all = Vec::new();
        urls(v, &mut all);
        let addrs: Vec<&String> = all.iter().filter(|s| s.contains("://")).collect();
        !addrs.is_empty() && addrs.iter().all(|u| only_npmjs(u))
    };
    let mut out = Vec::new();
    let Some(install) = root.get("install") else { return out };
    let Some(install) = install.as_table() else {
        return vec![None];
    };
    if let Some(r) = install.get("registry")
        && !public(r)
    {
        out.push(None);
    }
    if let Some(scopes) = install.get("scopes") {
        match scopes.as_table() {
            Some(t) => {
                for (k, v) in t {
                    if !public(v) {
                        let k = k.trim_matches('"');
                        out.push(Some(if k.starts_with('@') { k.to_string() } else { format!("@{k}") }));
                    }
                }
            }
            None => out.push(None),
        }
    }
    out
}

/// npm registry document URL for a package's `latest` tag.
pub fn npm_latest_url(name: &str) -> String {
    format!("https://registry.npmjs.org/{}/latest", name.replace('/', "%2F"))
}

pub struct BunGlobal {
    pub online: bool,
    /// Package names may be sent to the npm registry
    /// ([`OnlineChecks::package_names`](updatedeck_core::settings::OnlineChecks::package_names)).
    pub send_names: bool,
}

impl SourceAdapter for BunGlobal {
    fn id(&self) -> SourceId {
        SourceId::BunGlobal
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let dir = bun_global_dir().filter(|d| d.join("package.json").is_file());
        let Some(dir) = dir else {
            return Err(AdapterError::Unavailable("Bun has no global packages here".into()));
        };
        let mut packages =
            bun_packages(&dir).ok_or_else(|| AdapterError::Failed("couldn't read Bun's global package.json".into()))?;
        // Packages Bun may have taken from a private registry aren't looked
        // up on the public one: their names stay on this computer.
        let custom = bun_custom_registries();
        for p in packages.iter_mut().filter(|p| p.non_registry.is_none()) {
            let scope = p
                .name
                .split('/')
                .next()
                .filter(|s| s.starts_with('@') && p.name.contains('/'));
            if let Some((_, file)) = custom.iter().find(|(s, _)| s.is_none() || s.as_deref() == scope) {
                p.non_registry = Some(format!(
                    "another registry is set in {file}; UpdateDeck only checks the public npm registry, so it didn't send this name anywhere"
                ));
            }
        }
        let latest: BTreeMap<String, Result<String, String>> = if self.online && !self.send_names {
            packages
                .iter()
                .filter(|p| p.non_registry.is_none())
                .map(|p| (p.name.clone(), Err(NAMES_OFF.to_string())))
                .collect()
        } else if self.online {
            ctx.progress(format!("Checking {} Bun packages with the npm registry…", packages.len()));
            let http = Http::new(Duration::from_secs(15));
            let names: Vec<&GlobalPackage> = packages.iter().filter(|p| p.non_registry.is_none()).collect();
            let res = crate::net::map_parallel(&names, 6, ctx, |p| {
                http.get_text(&npm_latest_url(&p.name), 2 * 1024 * 1024)
                    .map_err(|e| format!("The npm registry couldn't be reached: {e}."))
                    .and_then(|f| {
                        serde_json::from_str::<PackageJson>(&f.body)
                            .ok()
                            .and_then(|p| p.version)
                            .ok_or_else(|| "The npm registry's answer had no version.".to_string())
                    })
            });
            ctx.check_cancelled()?;
            names
                .iter()
                .zip(res)
                .filter_map(|(p, r)| r.map(|r| (p.name.clone(), r)))
                .collect()
        } else {
            BTreeMap::new()
        };
        let observations = packages
            .iter()
            .map(|p| {
                let single: Outdated = match latest.get(&p.name) {
                    Some(Ok(v)) => BTreeMap::from([(p.name.clone(), Some(v.clone()))]),
                    _ => BTreeMap::new(),
                };
                let err = match latest.get(&p.name) {
                    Some(Err(e)) => Some(e.clone()),
                    None if self.online => Some("Not checked before the scan stopped.".into()),
                    None => Some(DEV_OFFLINE.into()),
                    _ => None,
                };
                let outdated = match &err {
                    Some(e) => Err(e.as_str()),
                    None => Ok(&single),
                };
                package_observations(
                    SourceId::BunGlobal,
                    "Bun",
                    std::slice::from_ref(p),
                    outdated,
                    &|name| format!("bun add -g {name}@latest"),
                    "Bun package",
                    true,
                )
                .remove(0)
            })
            .collect();
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![format!("Bun global folder: {}.", dir.display())],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NPM_LS: &str = include_str!("../tests/fixtures/npm_ls_global.json");
    const NPM_OUTDATED: &str = include_str!("../tests/fixtures/npm_outdated_global.json");
    const PNPM_LS: &str = include_str!("../tests/fixtures/pnpm_ls_global.json");

    #[test]
    fn npm_inventory_and_outdated() {
        let (path, pkgs) = parse_npm_ls(NPM_LS).unwrap();
        assert_eq!(path.as_deref(), Some("/home/u/.nvm/versions/node/v24.22.1/lib"));
        assert_eq!(pkgs.len(), 4);
        let linked = pkgs.iter().find(|p| p.name == "my-cli").unwrap();
        assert!(linked.non_registry.is_some());
        let outdated = parse_outdated(NPM_OUTDATED).unwrap();
        assert_eq!(outdated.get("npm").cloned().flatten().as_deref(), Some("12.2.3"));

        let obs = package_observations(
            SourceId::NpmGlobal,
            "Node 24.22.1 (nvm)",
            &pkgs,
            Ok(&outdated),
            &|n| format!("nvm use 24.22.1 && npm install -g {n}@latest"),
            "npm package",
            true,
        );
        let by = |n: &str| obs.iter().find(|o| o.name == n).unwrap();
        assert_eq!(
            by("npm").check,
            CheckResult::Outdated {
                available: "12.2.3".into(),
                security: None
            }
        );
        assert_eq!(
            by("npm").action.as_ref().unwrap().command.as_deref(),
            Some("nvm use 24.22.1 && npm install -g npm@latest")
        );
        assert!(matches!(by("typescript").check, CheckResult::Current { .. }));
        assert!(matches!(by("my-cli").check, CheckResult::Unknown { .. }));
        assert!(obs.iter().all(|o| o.area == Area::Developer));
    }

    #[test]
    fn registry_failure_is_unknown_never_current() {
        let err = parse_outdated(r#"{"error":{"code":"ENOTFOUND","summary":"request to https://registry.npmjs.org failed"}}"#);
        let reason = err.unwrap_err();
        let (_, pkgs) = parse_npm_ls(NPM_LS).unwrap();
        let obs = package_observations(
            SourceId::NpmGlobal,
            "n",
            &pkgs,
            Err(&reason),
            &|n| n.into(),
            "npm package",
            true,
        );
        assert!(obs.iter().all(|o| matches!(o.check, CheckResult::Unknown { .. })));
    }

    #[test]
    fn empty_outdated_means_nothing_outdated() {
        assert!(parse_outdated("{}\n").unwrap().is_empty());
        assert!(outdated_from_run("{}\n", "", Some(0)).unwrap().is_empty());
        assert!(outdated_from_run("", "", Some(0)).unwrap().is_empty());
    }

    #[test]
    fn failed_outdated_runs_are_errors_not_up_to_date() {
        // Authentication failure: exit 1, nothing on stdout.
        assert!(outdated_from_run("", "npm ERR! code E401\nnpm ERR! Unable to authenticate", Some(1)).is_err());
        // Exit 0 with only an error message.
        assert!(outdated_from_run("", "ERR_PNPM_FETCH_401", Some(0)).is_err());
        // Other exit codes, even with an object.
        assert!(outdated_from_run("{}", "", Some(2)).is_err());
        assert!(outdated_from_run("", "", None).is_err());
        // Exit 1 with an empty object, or an error on stderr, isn't success.
        assert!(outdated_from_run("{}", "npm error code E401", Some(1)).is_err());
        assert!(outdated_from_run("{}", "", Some(1)).is_err());
        assert!(outdated_from_run(r#"{"x":{"current":"1","latest":"2"}}"#, "npm ERR! network", Some(1)).is_err());
        assert!(outdated_from_run(r#"{"x":{"current":"1","latest":"2"}}"#, "npm warn config\n", Some(1)).is_ok());
        // A diagnostic envelope isn't package data.
        assert!(parse_outdated(r#"{"code":"E401","message":"Unable to authenticate"}"#).is_err());
        assert!(parse_outdated(r#"{"x":{"summary":"failed"}}"#).is_err());
        // `npm view` answers.
        assert_eq!(parse_npm_view("\"1.2.3\"\n", Some(0)), Ok("1.2.3".into()));
        let e = parse_npm_view(
            r#"{"error":{"code":"E404","summary":"Not Found - GET https://u:t0k@registry.example.com/x - Not found"}}"#,
            Some(1),
        )
        .unwrap_err();
        assert!(e.contains("Not Found") && !e.contains("t0k"), "{e}");
        assert!(parse_npm_view("", Some(1)).is_err());
        assert!(parse_npm_view("\"\"", Some(0)).is_err());
        assert!(parse_npm_view("\"1.0.0\"", Some(1)).is_err());
        assert!(parse_npm_view("[\"1.0.0\"]", Some(0)).is_err());
        // Unexpected shapes.
        assert!(parse_outdated("[]").is_err());
        assert!(parse_outdated("not json").is_err());
        // A record with no `latest` is unknown, not dropped.
        let o = parse_outdated(r#"{"left-pad":{"current":"1.0.0"}}"#).unwrap();
        assert_eq!(o.get("left-pad"), Some(&None));
        let (_, pkgs) = parse_npm_ls(NPM_LS).unwrap();
        let mut odd = Outdated::new();
        odd.insert("typescript".into(), None);
        let obs = package_observations(SourceId::NpmGlobal, "n", &pkgs, Ok(&odd), &|n| n.into(), "npm package", true);
        let ts = obs.iter().find(|o| o.name == "typescript").unwrap();
        assert!(matches!(ts.check, CheckResult::Unknown { .. }));
    }

    #[test]
    fn registry_settings() {
        assert_eq!(
            custom_registry_scopes("registry=https://npm.example.com/\n", false),
            vec![None]
        );
        assert_eq!(
            custom_registry_scopes(
                "@corp:registry=https://npm.example.com/\nregistry=https://registry.npmjs.org/\n",
                false
            ),
            vec![Some("@corp".to_string())]
        );
        assert_eq!(
            custom_registry_scopes(
                "[install]\nregistry = \"https://npm.example.com/\"\n[install.scopes]\ncorp = \"https://npm.example.com/\"\n",
                true
            ),
            vec![None, Some("@corp".to_string())]
        );
        assert!(custom_registry_scopes("save-exact=true\n", false).is_empty());
        assert_eq!(
            custom_registry_scopes("registry=https://registry.npmjs.org.evil.example/\n", false),
            vec![None],
            "exact host, not a substring"
        );
        assert_eq!(
            custom_registry_scopes(
                "[install]\nregistry = { url = \"https://npm.example.com/\", token = \"x\" }\n",
                true
            ),
            vec![None]
        );
        // Dotted keys and inline tables are the same settings.
        assert_eq!(
            custom_registry_scopes("install.registry = \"https://npm.example.com/\"\n", true),
            vec![None]
        );
        assert_eq!(
            custom_registry_scopes(
                "install = { scopes = { corp = { url = \"https://npm.example.com/\" } } }\n",
                true
            ),
            vec![Some("@corp".to_string())]
        );
        assert_eq!(
            custom_registry_scopes("[install\nregistry = 1\n", true),
            vec![None],
            "unparseable"
        );
        assert!(custom_registry_scopes("[install]\nregistry = \"https://registry.npmjs.org/\"\n", true).is_empty());
        assert!(custom_registry_scopes("telemetry = false\n", true).is_empty());
        assert!(only_npmjs("\"https://registry.npmjs.org/\""));
        // An alias installed with `npm i -g prettier@npm:@corp/fmt` is never
        // looked up under the alias name.
        let (_, aliased) = parse_npm_ls(
            r#"{"path":"/g","dependencies":{"prettier":{"name":"@corp/fmt","version":"4.0.0"},"typescript":{"name":"typescript","version":"5.0.0"}}}"#,
        )
        .unwrap();
        assert!(aliased[0].non_registry.as_deref().is_some_and(|w| w.contains("alias")));
        assert!(aliased[1].non_registry.is_none());
        let dir = std::env::temp_dir().join(format!("updatedeck-bun-alias-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"dependencies":{"prettier":"npm:@corp/fmt@4.0.0","typescript":"^5.0.0"}}"#,
        )
        .unwrap();
        let bun = bun_packages(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let p = bun.iter().find(|p| p.name == "prettier").unwrap();
        assert!(p.non_registry.as_deref().is_some_and(|w| w.contains("alias")));
        assert!(bun.iter().find(|p| p.name == "typescript").unwrap().non_registry.is_none());
        for ok in ["^5.0.0", "1.x", ">=2 <3 || 4.1.0-beta.2", "latest", "*", "~1.2"] {
            assert!(is_registry_range(ok), "{ok}");
        }
        for bad in [
            "corp/private-fork",
            "./fork",
            "../fork",
            "~/fork",
            "file:../x",
            "link:x",
            "git+https://g.example/x.git",
            "github:o/r",
            "fork.tgz",
            "npm:@corp/fmt@4",
            "",
        ] {
            assert!(!is_registry_range(bad), "{bad}");
        }
        for ok in ["typescript", "@pnpm/exe", "lodash.merge", "JSONStream"] {
            assert!(is_npm_name(ok), "{ok}");
        }
        for bad in ["", "../x", "@scope", "@/x", "@s/../x", ".hidden", "a/b", "-x", "a b", "é"] {
            assert!(!is_npm_name(bad), "{bad}");
        }
    }

    #[test]
    fn pnpm_inventory() {
        let pkgs = parse_pnpm_ls(PNPM_LS).unwrap();
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].name, "@pnpm/exe");
        assert_eq!(pkgs[0].version.as_deref(), Some("12.26.0"));
        assert!(pkgs[1].non_registry.is_some(), "link: is not from the registry");
        let outdated = parse_outdated(r#"{"@pnpm/exe":{"current":"12.26.0","latest":"12.29.0","wanted":"12.26.0"}}"#).unwrap();
        assert_eq!(outdated["@pnpm/exe"].as_deref(), Some("12.29.0"));
    }

    #[test]
    fn bun_global_folder() {
        let dir = std::env::temp_dir().join(format!("updatedeck-bun-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules/@scope/cli")).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"dependencies":{"@scope/cli":"^2.5.1","local":"file:../x"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("node_modules/@scope/cli/package.json"), r#"{"version":"2.5.1"}"#).unwrap();
        let pkgs = bun_packages(&dir).unwrap();
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].version.as_deref(), Some("2.5.1"));
        assert!(pkgs[1].non_registry.is_some());
        assert_eq!(npm_latest_url("@scope/cli"), "https://registry.npmjs.org/@scope%2Fcli/latest");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
