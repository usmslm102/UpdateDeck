//! Global JavaScript packages: npm (per Node install), pnpm and Bun.
//!
//! Inventory locally, then check only verified public npm packages by name.
//! Bulk outdated commands may transmit names of linked or private tools.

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
            out.push(registry_package(name, d, "name"));
        }
    }
    Ok((path, out))
}

fn valid_version(v: &str) -> bool {
    updatedeck_core::version::compare(VersionScheme::SemVer, v, v).is_some()
}

fn public_tarball(name: &str, version: &str, url: &str) -> bool {
    let leaf = name.rsplit('/').next().unwrap_or_default();
    url == format!("https://registry.npmjs.org/{name}/-/{leaf}-{version}.tgz")
}

fn registry_package(name: &str, d: &Value, identity: &str) -> GlobalPackage {
    let version = d["version"].as_str();
    let reason = if d[identity].as_str() != Some(name)
        || ["name", "from"]
            .iter()
            .any(|k| d.get(k).is_some_and(|v| v.as_str() != Some(name)))
    {
        Some("alias or missing package identity")
    } else if !is_npm_name(name)
        || d.get("link").is_some_and(|v| v != false)
        || d["private"] == true
        || !version.is_some_and(|v| valid_version(v) && d["resolved"].as_str().is_some_and(|url| public_tarball(name, v, url)))
    {
        Some("the install record doesn't confirm a public npm package")
    } else {
        None
    };
    GlobalPackage {
        name: name.into(),
        version: version.map(str::to_owned),
        non_registry: reason.map(str::to_owned),
    }
}

fn public_config(config: &Value, name: &str) -> bool {
    let scope = name.split_once('/').map(|(scope, _)| format!("{scope}:registry"));
    let public = |v: &Value| matches!(v.as_str(), Some("https://registry.npmjs.org/" | "https://registry.npmjs.org"));
    public(&config["registry"])
        && config.as_object().is_some_and(|obj| {
            obj.iter().all(|(k, v)| {
                let key = k.to_ascii_lowercase();
                !(key == "registry" || scope.as_ref().is_some_and(|s| s.eq_ignore_ascii_case(k))) || public(v)
            })
        })
}

fn apply_registry_config(packages: &mut [GlobalPackage], config: Option<&str>) {
    let config = config.and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default();
    for p in packages.iter_mut().filter(|p| p.non_registry.is_none()) {
        if !public_config(&config, &p.name) {
            p.non_registry = Some("your registry settings don't confirm public npm".into());
        }
    }
}

fn registry_answer(name: &str, body: &str) -> Result<String, String> {
    let answer = serde_json::from_str::<PackageJson>(body)
        .ok()
        .filter(|a| a.name.as_deref() == Some(name));
    answer
        .and_then(|a| a.version)
        .filter(|v| valid_version(v))
        .ok_or_else(|| "The registry didn't confirm this package's latest version.".to_string())
}

fn check_packages(
    ctx: &ScanContext,
    source: SourceId,
    scope: &str,
    packages: &[GlobalPackage],
    online: Result<(), &str>,
    upgrade: impl Fn(&str) -> String,
) -> Vec<Observation> {
    let http = Http::new(Duration::from_secs(15));
    let checks = crate::net::map_parallel(packages, 4, ctx, |p| {
        if let Some(reason) = &p.non_registry {
            return Err(format!("Couldn't verify the source of this package ({reason})."));
        }
        online.map_err(str::to_owned)?;
        let response = http
            .get_text(&npm_latest_url(&p.name), 2 * 1024 * 1024)
            .map_err(|e| format!("The npm registry couldn't be reached: {e}."))?;
        registry_answer(&p.name, &response.body)
    });
    let kind = match source {
        SourceId::NpmGlobal => "npm package",
        SourceId::PnpmGlobal => "pnpm package",
        _ => "Bun package",
    };
    packages
        .iter()
        .zip(checks)
        .map(|(p, check)| {
            let mut o = dev_observation(source, format!("{scope}:{}", p.name), &p.name, p.version.clone(), kind);
            o.notes.push(format!("Global package of {scope}."));
            o.check = match check {
                Some(Ok(latest)) => {
                    o.links
                        .push(Link::new("npm page", format!("https://www.npmjs.com/package/{}", p.name)));
                    registry_check(VersionScheme::SemVer, p.version.as_deref(), &latest)
                }
                Some(Err(reason)) => CheckResult::Unknown { reason },
                None => CheckResult::Unknown {
                    reason: "Not checked before the scan stopped.".into(),
                },
            };
            o.action = Some(match &o.check {
                CheckResult::Outdated { .. } => NextAction::new(ActionKind::PackageManager, "Update the global package")
                    .safe_command(&[&p.name], upgrade(&p.name)),
                CheckResult::Current { .. } => NextAction::none(),
                _ => NextAction::new(ActionKind::Manual, "Check with the original package provider"),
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
            let (prefix, mut packages) = match parse_npm_ls(&ls.stdout) {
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
            if self.online && packages.iter().any(|p| p.non_registry.is_none()) {
                let config = npm(&["config", "list", "--json"], ctx.deadline)?;
                apply_registry_config(
                    &mut packages,
                    (ls.code == Some(0) && config.code == Some(0)).then_some(config.stdout.as_str()),
                );
            }
            let hint = inst.activate_hint.clone();
            let upgrade = |name: &str| match &hint {
                Some(h) => format!("{h} && npm install -g {name}@latest"),
                None => format!("npm install -g {name}@latest"),
            };
            observations.extend(check_packages(
                ctx,
                SourceId::NpmGlobal,
                &inst.label,
                &packages,
                self.online.then_some(()).ok_or(DEV_OFFLINE),
                upgrade,
            ));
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
                    out.push(registry_package(name, d, "from"));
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
        let mut packages = parse_pnpm_ls(&ls.stdout).map_err(AdapterError::Failed)?;
        if self.online && packages.iter().any(|p| p.non_registry.is_none()) {
            let config = run(&["config", "list", "--json"], 15)?;
            apply_registry_config(
                &mut packages,
                (ls.code == Some(0) && config.code == Some(0)).then_some(config.stdout.as_str()),
            );
        }
        let observations = check_packages(
            ctx,
            SourceId::PnpmGlobal,
            "pnpm",
            &packages,
            self.online.then_some(()).ok_or(DEV_OFFLINE),
            |name| format!("pnpm add -g {name}@latest"),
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
    name: Option<String>,
    private: Option<bool>,
    #[serde(rename = "_resolved")]
    resolved: Option<String>,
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
    let lock = crate::util::read_small_bytes(&global.join("bun.lock"), 16 * 1024 * 1024)
        .ok()
        .and_then(|b| serde_json_lenient::from_slice::<Value>(&b).ok());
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
                let dir = global.join("node_modules").join(name);
                let meta = crate::util::read_small_bytes(&dir.join("package.json"), 4 * 1024 * 1024)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<PackageJson>(&b).ok());
                let installed = meta.as_ref().and_then(|m| m.version.clone());
                let verified = meta.is_some_and(|m| {
                    m.name.as_deref() == Some(name)
                        && m.private != Some(true)
                        && !dir.is_symlink()
                        && installed.as_deref().is_some_and(|v| {
                            valid_version(v)
                                && m.resolved.as_deref().is_none_or(|u| public_tarball(name, v, u))
                                && lock.as_ref().is_some_and(|l| {
                                    let record = &l["packages"][name];
                                    l["lockfileVersion"] == 1
                                        && l["workspaces"][""]["dependencies"][name] == *spec
                                        && record[0] == format!("{name}@{v}")
                                        && (record[1] == "" || record[1].as_str().is_some_and(|u| public_tarball(name, v, u)))
                                })
                        })
                });
                // An `npm:` alias installs another package under this name:
                // looking up this name would check an unrelated package.
                let non_registry = if let Some(real) = spec.strip_prefix("npm:") {
                    Some(format!(
                        "installed under the alias {name} for {}",
                        crate::util::redact_url(real)
                    ))
                } else {
                    (!verified || !is_registry_range(spec))
                        .then(|| "Bun’s manifest, lockfile and installed package do not confirm a public registry install".into())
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
        let online = if !self.online {
            Err(DEV_OFFLINE)
        } else if !self.send_names {
            Err(NAMES_OFF)
        } else {
            Ok(())
        };
        let observations = check_packages(ctx, SourceId::BunGlobal, "Bun", &packages, online, |name| {
            format!("bun add -g {name}@latest")
        });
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
    const PNPM_LS: &str = include_str!("../tests/fixtures/pnpm_ls_global.json");

    #[test]
    fn registry_answers_require_identity_and_version() {
        for body in [
            "{}",
            "null",
            "not json",
            r#"{"name":"other","version":"2.0.0"}"#,
            r#"{"name":"cli","version":"latest"}"#,
        ] {
            assert!(registry_answer("cli", body).is_err());
        }
        assert_eq!(
            registry_answer("cli", r#"{"name":"cli","version":"2.0.0"}"#).unwrap(),
            "2.0.0"
        );
    }

    #[test]
    fn registry_provenance() {
        let (_, pkgs) = parse_npm_ls(NPM_LS).unwrap();
        assert_eq!(pkgs.len(), 4);
        assert!(pkgs.iter().all(|p| p.non_registry.is_some()));
        let mut d = serde_json::json!({"name":"cli","from":"cli","version":"1.0.0","resolved":"https://registry.npmjs.org/cli/-/cli-1.0.0.tgz"});
        for key in ["name", "from"] {
            assert!(registry_package("cli", &d, key).non_registry.is_none());
            assert!(registry_package("alias", &d, key).non_registry.is_some());
        }
        for url in [
            "https://github.com/registry/cli.tgz",
            "https://private.example/cli.tgz",
            "https://registry.npmjs.org/other/-/cli-1.0.0.tgz",
            "",
        ] {
            d["resolved"] = url.into();
            assert!(registry_package("cli", &d, "name").non_registry.is_some());
        }
        let config = serde_json::json!({"registry":"https://registry.npmjs.org/", "@corp:registry":"https://private.example"});
        assert!(!public_config(&config, "@corp/cli"));
        assert!(public_config(&config, "cli"));
        assert!(!public_config(&Value::Null, "cli"));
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
        assert!(aliased[1].non_registry.is_some());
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
        assert!(bun.iter().find(|p| p.name == "typescript").unwrap().non_registry.is_some());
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
        assert!(pkgs[0].non_registry.is_some());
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
        std::fs::write(
            dir.join("node_modules/@scope/cli/package.json"),
            r#"{"name":"@scope/cli","version":"2.5.1"}"#,
        )
        .unwrap();
        assert!(bun_packages(&dir).unwrap()[0].non_registry.is_some());
        std::fs::write(dir.join("bun.lock"),r#"{"lockfileVersion":1,"workspaces":{"":{"dependencies":{"@scope/cli":"^2.5.1"}}},"packages":{"@scope/cli":["@scope/cli@2.5.1","",{}, "sha512-test"],}}"#).unwrap();
        let pkgs = bun_packages(&dir).unwrap();
        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].version.as_deref(), Some("2.5.1"));
        assert!(pkgs[0].non_registry.is_none());
        assert!(pkgs[1].non_registry.is_some());
        for body in [
            r#"{"name":"other","version":"2.5.1"}"#,
            r#"{"name":"@scope/cli","version":"invalid"}"#,
            r#"{"name":"@scope/cli","version":"2.5.1","_resolved":"https://private.example/tool"}"#,
        ] {
            std::fs::write(dir.join("node_modules/@scope/cli/package.json"), body).unwrap();
            assert!(bun_packages(&dir).unwrap()[0].non_registry.is_some());
        }
        assert_eq!(npm_latest_url("@scope/cli"), "https://registry.npmjs.org/@scope%2Fcli/latest");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
