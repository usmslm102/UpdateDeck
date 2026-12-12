//! Python command-line tools: uv tools and pipx.
//!
//! * **uv tools**: `uv tool list` for installed versions plus each tool's
//!   `uv-receipt.toml` to tell PyPI installs from git/URL/path installs.
//! * **pipx**: `pipx list --json`.
//!
//! PyPI-installed tools are compared with PyPI's JSON API (`info.version`,
//! the latest release). Tools installed from git, a URL or a local folder
//! can't be checked and say so.
//!
//! A tool's name is only sent to PyPI when it plainly came from PyPI. When
//! uv or pip is set up with another package index (a company's private
//! index, say), or the install record can't be read, the name stays on this
//! computer: a private tool's name shouldn't reach a public server, and a
//! public package with the same name would be a different project.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;

use crate::net::Http;
use crate::util::{DEV_OFFLINE, NAMES_OFF, dev_observation, find_program, home_dir, registry_check, tool_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyTool {
    pub name: String,
    pub version: Option<String>,
    /// Installed from git, a URL or a path.
    pub non_index: Option<String>,
    /// Why it may not come from PyPI (another index is configured, or the
    /// install record is missing): not checked, and its name isn't sent.
    pub unsure_index: Option<String>,
}

/// Settings that point uv or pip at a package index other than PyPI, if any:
/// environment variables, then uv's and pip's config files (including
/// `UV_CONFIG_FILE` and `PIP_CONFIG_FILE`). A config file that exists but
/// can't be read counts too: its contents are unknown.
pub fn custom_index_setting() -> Option<String> {
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .collect();
    vars.sort();
    if let Some((var, _)) = vars.iter().find(|(k, v)| env_sets_custom_index(k, v)) {
        return Some(format!("the {var} environment variable"));
    }
    let home = home_dir();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let mut files: Vec<PathBuf> = Vec::new();
    for var in ["UV_CONFIG_FILE", "PIP_CONFIG_FILE"] {
        if let Some(f) = std::env::var_os(var).filter(|f| !f.is_empty()) {
            files.push(PathBuf::from(f));
        }
    }
    if let Some(c) = &config {
        files.push(c.join("uv/uv.toml"));
        files.push(c.join("pip/pip.conf"));
    }
    if let Some(h) = &home {
        files.push(h.join(".pip/pip.conf"));
        files.push(h.join("Library/Application Support/pip/pip.conf"));
    }
    if let Some(d) = dirs::config_dir() {
        files.push(d.join("uv/uv.toml"));
        files.push(d.join("pip/pip.ini"));
    }
    files.extend(["/etc/uv/uv.toml", "/etc/pip.conf", "/etc/xdg/pip/pip.conf"].map(PathBuf::from));
    for f in files {
        match crate::util::read_small(&f, 1024 * 1024) {
            Ok(text) if index_config_is_custom(&text) => return Some(f.display().to_string()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Some(format!("{} (which couldn't be read)", f.display())),
        }
    }
    None
}

/// Whether an environment variable points pip or uv away from PyPI:
/// `PIP_INDEX_URL`, `UV_DEFAULT_INDEX`, `UV_FIND_LINKS` and the like with a
/// value that isn't only PyPI, or `PIP_NO_INDEX` / `UV_NO_INDEX` set to
/// anything but an explicit "off".
pub fn env_sets_custom_index(name: &str, value: &str) -> bool {
    let n = name.to_ascii_uppercase();
    if !(n.starts_with("PIP_") || n.starts_with("UV_")) || value.trim().is_empty() {
        return false;
    }
    if n.ends_with("NO_INDEX") {
        return !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off");
    }
    let index_like = (n.contains("INDEX") && !n.ends_with("INDEX_STRATEGY")) || n.contains("FIND_LINKS");
    index_like && !only_pypi(value)
}

/// Whether every address in a setting's value is PyPI itself (by exact
/// host). Anything else, including values that aren't addresses, isn't.
pub fn only_pypi(value: &str) -> bool {
    let tokens: Vec<&str> = value
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '"' | '\'' | '[' | ']'))
        .filter(|t| !t.is_empty())
        .collect();
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|t| crate::util::url_host(t).is_some_and(|h| matches!(h.as_str(), "pypi.org" | "files.pythonhosted.org")))
}

/// Whether a uv.toml or pip.conf sets a package index other than PyPI.
/// Deliberately broad, so that it errs towards "custom": any section whose
/// name mentions an index, and any key that mentions `index` or
/// `find-links` (with `=` or `:`, dotted or not, `_` or `-`) whose value,
/// including indented continuation lines, isn't only PyPI.
pub fn index_config_is_custom(text: &str) -> bool {
    let mut in_index_value = false;
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        // A continuation of the previous value (pip) or of a TOML array.
        if in_index_value && (raw.starts_with([' ', '\t']) || l.starts_with(['"', '\'', ']', '{', '}'])) {
            if !l.trim_matches([',', ']', '[', '{', '}']).trim().is_empty() && !only_pypi(l.trim_end_matches(',')) {
                return true;
            }
            continue;
        }
        in_index_value = false;
        if l.starts_with('[') {
            if l.to_ascii_lowercase().contains("index") {
                return true;
            }
            continue;
        }
        let Some(sep) = l.find(['=', ':']) else { continue };
        let (k, v) = (&l[..sep], &l[sep + 1..]);
        let k = k.trim().trim_matches(['"', '\'']).to_ascii_lowercase().replace('_', "-");
        let index_like = (k.contains("index") && !k.ends_with("index-strategy")) || k.contains("find-links");
        if !index_like {
            continue;
        }
        let v = v.trim();
        if matches!(v, "[" | "") {
            // The value continues on the next lines.
            in_index_value = true;
            continue;
        }
        if !only_pypi(v) {
            return true;
        }
        in_index_value = true;
    }
    false
}

/// PyPI's normalized project name.
pub fn pypi_name(name: &str) -> String {
    let mut out = String::new();
    let mut sep = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            sep = true;
        } else {
            if sep && !out.is_empty() {
                out.push('-');
            }
            sep = false;
            out.extend(c.to_lowercase());
        }
    }
    out
}

pub fn pypi_url(name: &str) -> String {
    format!("https://pypi.org/pypi/{}/json", pypi_name(name))
}

pub fn parse_pypi_latest(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    v.get("info")?.get("version")?.as_str().map(str::to_string)
}

/// `uv tool list`: `name vX.Y.Z` lines, each followed by `- entrypoint` lines.
pub fn parse_uv_tool_list(text: &str) -> Vec<(String, Option<String>)> {
    text.lines()
        .filter(|l| !l.starts_with('-') && !l.starts_with(' ') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let name = parts.next()?.to_string();
            let ver = parts.next().map(|v| v.trim_start_matches('v').to_string());
            Some((name, ver))
        })
        .collect()
}

/// Where a uv tool came from, from its receipt: `Ok(None)` for a plain
/// package-index install, `Ok(Some(why))` for git/URL/path/index installs,
/// `Err(why)` when the receipt doesn't say (unreadable, unexpected shape,
/// or the tool isn't in it).
pub fn uv_receipt_source(receipt: &str, tool: &str) -> Result<Option<String>, String> {
    let unknown = || "uv's install record for it couldn't be read".to_string();
    let v: toml::Table = toml::from_str(receipt).map_err(|_| unknown())?;
    let reqs = v
        .get("tool")
        .and_then(|t| t.get("requirements"))
        .and_then(|r| r.as_array())
        .ok_or_else(unknown)?;
    let table = v.get("tool").and_then(toml::Value::as_table).ok_or_else(unknown)?;
    if v.len() != 1
        || table
            .keys()
            .any(|k| !matches!(k.as_str(), "requirements" | "python" | "entrypoints" | "version"))
    {
        return Err(unknown());
    }
    let mut matches = reqs.iter().filter(|r| {
        r.get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|n| pypi_name(n) == pypi_name(tool))
    });
    let req = matches.next().and_then(|r| r.as_table()).ok_or_else(unknown)?;
    if matches.next().is_some() {
        return Err(unknown());
    }
    for key in ["git", "url", "path", "directory", "editable", "index"] {
        if let Some(src) = req.get(key) {
            let shown = src.as_str().map(crate::util::redact_url).unwrap_or_else(|| key.to_string());
            return Ok(Some(format!("installed from {shown}")));
        }
    }
    // Keys a plain requirement has; anything else is a source we don't know.
    if let Some(k) = req
        .keys()
        .find(|k| !matches!(k.as_str(), "name" | "specifier" | "extras" | "marker" | "groups"))
    {
        return Err(format!("uv's install record has a \"{k}\" entry UpdateDeck doesn't know"));
    }
    Ok(None)
}

fn uv_tool_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("UV_TOOL_DIR") {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        return dirs::data_dir().map(|d| d.join("uv/tools"));
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".local/share")))?;
    Some(data.join("uv/tools"))
}

fn check_tools(
    source: SourceId,
    tools: &[PyTool],
    online: bool,
    send_names: bool,
    ctx: &ScanContext,
    upgrade: &dyn Fn(&str) -> String,
    kind: &str,
) -> Result<Vec<Observation>, AdapterError> {
    let latest: Vec<Option<Result<String, String>>> = if online && !send_names {
        tools.iter().map(|_| Some(Err(NAMES_OFF.to_string()))).collect()
    } else if online {
        ctx.progress(format!("Checking {} tools with PyPI…", tools.len()));
        let http = Http::new(Duration::from_secs(15));
        crate::net::map_parallel(tools, 6, ctx, |t| {
            if t.non_index.is_some() || t.unsure_index.is_some() {
                return Err(String::new());
            }
            http.get_text(&pypi_url(&t.name), 16 * 1024 * 1024)
                .map_err(|e| format!("PyPI couldn't be reached: {e}."))
                .and_then(|f| parse_pypi_latest(&f.body).ok_or_else(|| "PyPI's answer had no version.".into()))
        })
    } else {
        tools.iter().map(|_| Some(Err(DEV_OFFLINE.to_string()))).collect()
    };
    ctx.check_cancelled()?;
    Ok(tools
        .iter()
        .zip(latest)
        .map(|(t, l)| {
            let mut o = dev_observation(source, &t.name, &t.name, t.version.clone(), kind);
            o.check = if let Some(why) = &t.non_index {
                CheckResult::Unknown {
                    reason: format!("Not from PyPI ({why}), so there's no published version to compare with."),
                }
            } else if let Some(why) = &t.unsure_index {
                CheckResult::Unknown {
                    reason: format!(
                        "It may not come from PyPI ({why}). UpdateDeck only checks PyPI, so it didn't send this tool's name anywhere."
                    ),
                }
            } else {
                o.links.push(Link::new(
                    "PyPI page",
                    format!("https://pypi.org/project/{}/", pypi_name(&t.name)),
                ));
                match l {
                    Some(Ok(v)) => registry_check(VersionScheme::Pep440, t.version.as_deref(), &v),
                    Some(Err(e)) => CheckResult::Unknown { reason: e },
                    None => CheckResult::Unknown {
                        reason: "Not checked before the scan stopped.".into(),
                    },
                }
            };
            o.action = Some(match o.check {
                CheckResult::Outdated { .. } => {
                    NextAction::new(ActionKind::PackageManager, "Upgrade the tool")
                        .safe_command(&[&t.name], upgrade(&t.name))
                }
                CheckResult::Current { .. } => NextAction::none(),
                _ => NextAction::new(ActionKind::Manual, "Reinstall it from where it came from to update"),
            });
            o
        })
        .collect())
}

fn run_tool(program: &Path, args: &[&str], ctx: &ScanContext) -> Result<String, AdapterError> {
    let out = Cmd::new(program.to_string_lossy())
        .args(args.iter().copied())
        .env("PATH", tool_path(&[]).to_string_lossy().to_string())
        .env("NO_COLOR", "1")
        .run(&ctx.cancel, (Instant::now() + Duration::from_secs(20)).min(ctx.deadline))?;
    Ok(out.stdout)
}

pub struct UvTools {
    pub online: bool,
    /// Tool names may be sent to PyPI ([`OnlineChecks::package_names`](updatedeck_core::settings::OnlineChecks::package_names)).
    pub send_names: bool,
}

impl SourceAdapter for UvTools {
    fn id(&self) -> SourceId {
        SourceId::UvTools
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let home = home_dir().unwrap_or_default();
        let known: Vec<String> = [".local/bin/uv", ".cargo/bin/uv"]
            .iter()
            .map(|p| home.join(p).to_string_lossy().to_string())
            .chain(["/opt/homebrew/bin/uv".to_string(), "/usr/local/bin/uv".to_string()])
            .collect();
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        let uv = find_program("uv", &known).ok_or_else(|| AdapterError::Unavailable("uv is not installed".into()))?;
        let listed = parse_uv_tool_list(&run_tool(&uv, &["tool", "list"], ctx)?);
        let dir = uv_tool_dir();
        let custom = custom_index_setting();
        let tools: Vec<PyTool> = listed
            .into_iter()
            .map(|(name, version)| {
                let receipt = dir.as_ref().and_then(|d| {
                    // `name` comes from uv's output: keep it a single folder name.
                    let safe = !name.is_empty() && !name.contains(['/', '\\']) && name != "..";
                    safe.then(|| crate::util::read_small(&d.join(&name).join("uv-receipt.toml"), 1024 * 1024).ok())
                        .flatten()
                });
                let source = match &receipt {
                    Some(r) => uv_receipt_source(r, &name),
                    None => Err("uv's install record for it couldn't be read".to_string()),
                };
                let (non_index, mut unsure_index) = match source {
                    Ok(n) => (n, None),
                    Err(why) => (None, Some(why)),
                };
                if unsure_index.is_none()
                    && let Some(c) = &custom
                {
                    unsure_index = Some(format!("another package index is set in {c}"));
                }
                PyTool {
                    name,
                    version,
                    non_index,
                    unsure_index,
                }
            })
            .collect();
        let observations = check_tools(
            SourceId::UvTools,
            &tools,
            self.online,
            self.send_names,
            ctx,
            &|n| format!("uv tool upgrade {n}"),
            "Python tool (uv)",
        )?;
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![format!("Using {}.", uv.display())],
        })
    }
}

/// Whether a pip requirement points somewhere other than the package index.
fn requirement_name(s: &str) -> &str {
    s.trim()
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .next()
        .unwrap_or("")
}

/// Only a plainly named requirement counts as an index install: it starts
/// with a letter or digit and has no `/`, `\\`, `:` or `@` (so no URL, VCS
/// link, `name @ url`, relative, home, absolute or Windows path), and isn't
/// an archive. `black==24.1.0`, `ruff>=0.5` and `httpie[socks]` are index
/// installs; `../tool`, `projects/tool`, `C:\\src\\tool` and `.` aren't.
pub fn spec_is_non_index(spec: &str) -> bool {
    let s = spec.trim();
    let name = requirement_name(s);
    let suffix = s[name.len()..].trim_start();
    let named = (suffix.is_empty() || suffix.starts_with(['[', ';', '<', '>', '=', '!', '~']))
        && name.ends_with(|c: char| c.is_ascii_alphanumeric())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !s.contains(['/', '\\', ':', '@'])
        && ![
            ".whl",
            ".tar.gz",
            ".zip",
            ".tar.bz2",
            ".tgz",
            ".tar",
            ".tar.xz",
            ".txz",
            ".tbz",
            ".tbz2",
            ".tlz",
            ".tar.lz",
            ".tar.lzma",
            ".tar.z",
            ".tar.zst",
            ".gz",
            ".bz2",
            ".xz",
        ]
        .iter()
        .any(|ext| name.to_ascii_lowercase().ends_with(ext));
    !named
}

/// `pipx list --json`.
pub fn parse_pipx(json: &str) -> Result<Vec<PyTool>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("unexpected pipx output ({e})"))?;
    let mut out = Vec::new();
    if let Some(venvs) = v.get("venvs").and_then(Value::as_object) {
        for (name, venv) in venvs {
            let main = venv.get("metadata").and_then(|m| m.get("main_package"));
            let get = |k: &str| main.and_then(|m| m.get(k)).and_then(Value::as_str).map(str::to_string);
            let package = get("package").unwrap_or_else(|| name.clone());
            // Without pipx's record of what was installed, where it came
            // from is unknown.
            let Some(spec) = get("package_or_url").filter(|s| {
                let s = s.trim();
                !s.is_empty() && !s.starts_with('-') && !s.contains(" -")
            }) else {
                out.push(PyTool {
                    name: package,
                    version: get("package_version"),
                    non_index: None,
                    unsure_index: Some("pipx's record of how it was installed is missing or unusual".into()),
                });
                continue;
            };
            let non_index = (get("package").is_none()
                || spec_is_non_index(&spec)
                || pypi_name(requirement_name(&spec)) != pypi_name(&package))
            .then(|| format!("installed from {}", crate::util::redact_url(&spec)));
            // Absent is fine; present but not a list of strings is a record
            // UpdateDeck doesn't understand, so the name isn't sent.
            let raw_args = main.and_then(|m| m.get("pip_args"));
            let pip_args: Option<Vec<String>> = match raw_args {
                None => Some(Vec::new()),
                Some(v) => v
                    .as_array()
                    .and_then(|a| a.iter().map(|x| x.as_str().map(str::to_string)).collect()),
            };
            let Some(pip_args) = pip_args else {
                out.push(PyTool {
                    name: package,
                    version: get("package_version"),
                    non_index: None,
                    unsure_index: Some("pipx's record of how it was installed is missing or unusual".into()),
                });
                continue;
            };
            let unsure_index = pip_args
                .iter()
                .any(|a| !matches!(a.as_str(), "--quiet" | "-q" | "--verbose" | "-v" | "--no-cache-dir"))
                .then(|| "its pip options may change where it came from".to_string());
            out.push(PyTool {
                name: package,
                version: get("package_version"),
                non_index,
                unsure_index,
            });
        }
    }
    Ok(out)
}

pub struct Pipx {
    pub online: bool,
    /// Tool names may be sent to PyPI ([`OnlineChecks::package_names`](updatedeck_core::settings::OnlineChecks::package_names)).
    pub send_names: bool,
}

impl SourceAdapter for Pipx {
    fn id(&self) -> SourceId {
        SourceId::Pipx
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let home = home_dir().unwrap_or_default();
        let local = home.join(".local/bin/pipx").to_string_lossy().to_string();
        let pipx = find_program(
            "pipx",
            &[
                "/opt/homebrew/bin/pipx",
                "/usr/local/bin/pipx",
                local.as_str(),
                "/usr/bin/pipx",
            ],
        )
        .ok_or_else(|| AdapterError::Unavailable("pipx is not installed".into()))?;
        let mut tools = parse_pipx(&run_tool(&pipx, &["list", "--json"], ctx)?).map_err(AdapterError::Failed)?;
        if let Some(c) = custom_index_setting() {
            for t in tools.iter_mut().filter(|t| t.unsure_index.is_none()) {
                t.unsure_index = Some(format!("another package index is set in {c}"));
            }
        }
        let observations = check_tools(
            SourceId::Pipx,
            &tools,
            self.online,
            self.send_names,
            ctx,
            &|n| format!("pipx upgrade {n}"),
            "Python tool (pipx)",
        )?;
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert_eq!(pypi_name("Specify_CLI"), "specify-cli");
        assert_eq!(pypi_name("zope.interface"), "zope-interface");
        assert_eq!(pypi_url("osxphotos"), "https://pypi.org/pypi/osxphotos/json");
        assert_eq!(
            parse_pypi_latest(r#"{"info":{"version":"0.78.3","name":"osxphotos"},"releases":{}}"#).as_deref(),
            Some("0.78.3")
        );
    }

    #[test]
    fn uv_list_and_receipts() {
        let l = parse_uv_tool_list("osxphotos v0.76.1\n- osxphotos\nspecify-cli v0.0.19\n- specify\n");
        assert_eq!(
            l,
            vec![
                ("osxphotos".into(), Some("0.76.1".into())),
                ("specify-cli".into(), Some("0.0.19".into()))
            ]
        );
        let git = "[tool]\nrequirements = [{ name = \"specify-cli\", git = \"https://github.com/example/spec-kit.git\" }]\n";
        assert!(uv_receipt_source(git, "specify-cli").unwrap().unwrap().contains("github.com"));
        let pypi = "[tool]\nrequirements = [{ name = \"osxphotos\" }]\npython = \"3.12\"\n";
        assert!(uv_receipt_source("[tool]\nrequirements=[{name='x'},{name='X',index='corp'}]", "x").is_err());
        assert!(uv_receipt_source(&format!("{pypi}\n[tool.options]\nindex='private'"), "osxphotos").is_err());
        assert_eq!(uv_receipt_source(pypi, "osxphotos"), Ok(None));
        // Anything the record doesn't plainly say is unknown, not "PyPI".
        assert!(uv_receipt_source("not toml [", "osxphotos").is_err());
        assert!(uv_receipt_source(pypi, "other-tool").is_err());
        assert!(uv_receipt_source("[tool]\n", "osxphotos").is_err());
        let odd = "[tool]\nrequirements = [{ name = \"x\", source = \"somewhere\" }]\n";
        assert!(uv_receipt_source(odd, "x").is_err());
        let table = "[tool]\nrequirements = [{ name = \"x\", git = { url = \"https://g.example/x\" } }]\n";
        assert!(
            uv_receipt_source(table, "x").unwrap().is_some(),
            "non-string source values count"
        );
    }

    #[test]
    fn pipx_json() {
        let json = r#"{"pipx_spec_version":"0.1","venvs":{
          "black":{"metadata":{"main_package":{"package":"black","package_or_url":"black==24.1.0","package_version":"24.1.0"}}},
          "tool":{"metadata":{"main_package":{"package":"tool","package_or_url":"git+https://github.com/x/tool","package_version":"0.1"}}}}}"#;
        let t = parse_pipx(json).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].version.as_deref(), Some("24.1.0"));
        assert!(t[0].non_index.is_none());
        assert!(t[1].non_index.is_some());
        assert!(!spec_is_non_index("ruff>=0.5"));
        assert!(!spec_is_non_index("httpie"));
        assert!(spec_is_non_index("mytool @ https://example.com/mytool.whl"));
        assert!(spec_is_non_index("./local/project"));
        for path in [
            "../internal-tool",
            "projects/internal-tool",
            r"C:\src\tool",
            r"src\tool",
            ".",
            "..",
            "~/tool",
            "/opt/tool",
            "tool-1.0.tar.gz",
            "tool-1.0.tar.xz",
            "tool-1.0.tar",
            "Tool-1.0-py3-none-any.WHL",
            "git+https://g.example/t.git",
            "t @ file:///x",
        ] {
            assert!(spec_is_non_index(path), "{path}");
        }
        for named in [
            "black==24.1.0",
            "httpie[socks]",
            "ruff >=0.5, <1",
            "pkg; python_version >= '3.9'",
        ] {
            assert!(!spec_is_non_index(named), "{named}");
        }
        let private = r#"{"venvs":{"inhouse":{"metadata":{"main_package":{"package":"inhouse","package_or_url":"inhouse","package_version":"1.0","pip_args":["--index-url","https://pkgs.example.com/simple"]}}}}}"#;
        assert!(parse_pipx(private).unwrap()[0].unsure_index.is_some());
    }

    #[test]
    fn custom_index_configs() {
        assert!(index_config_is_custom(
            "[global]\nindex-url = https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "[[index]]\nname = \"corp\"\nurl = \"https://pkgs.example.com\"\n"
        ));
        assert!(index_config_is_custom("index-url = \"https://pkgs.example.com/simple\"\n"));
        assert!(!index_config_is_custom(
            "[global]\nindex-url = https://pypi.org/simple\ntimeout = 60\n"
        ));
        assert!(!index_config_is_custom("python-preference = \"managed\"\n"));
        let indexed = "[tool]\nrequirements = [{ name = \"inhouse\", index = \"https://pkgs.example.com/simple\" }]\n";
        assert!(uv_receipt_source(indexed, "inhouse").unwrap().is_some());
        // Exact hosts, not substrings.
        assert!(index_config_is_custom("index-url = https://pypi.org.evil.example/simple\n"));
        assert!(index_config_is_custom("index-url = https://mirror.example/pypi.org/simple\n"));
        assert!(only_pypi("https://pypi.org/simple https://files.pythonhosted.org/x"));
        assert!(only_pypi("https://pypi.org/simple"));
        // Other spellings pip and uv accept.
        assert!(index_config_is_custom(
            "[global]\nindex-url: https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "[global]\nINDEX_URL = https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "global.extra-index-url = https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "[global]\nextra-index-url =\n    https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "[global]\nindex-url = https://pypi.org/simple\n    https://pkgs.example.com/simple\n"
        ));
        assert!(index_config_is_custom(
            "extra-index-url = [\n  \"https://pkgs.example.com/simple\",\n]\n"
        ));
        assert!(index_config_is_custom(
            "index = [{ name = \"corp\", url = \"https://pkgs.example.com\" }]\n"
        ));
        assert!(index_config_is_custom("[global]\nno-index = true\n"));
        assert!(!index_config_is_custom("index-strategy = \"first-index\"\ntimeout = 60\n"));
        assert!(!index_config_is_custom(
            "[global]\nindex-url = https://pypi.org/simple\n# extra-index-url = https://pkgs.example.com\n"
        ));
    }

    #[test]
    fn index_environment_variables() {
        assert!(env_sets_custom_index("PIP_NO_INDEX", "1"));
        assert!(env_sets_custom_index("UV_NO_INDEX", "true"));
        assert!(env_sets_custom_index("PIP_NO_INDEX", "yes please"));
        assert!(!env_sets_custom_index("PIP_NO_INDEX", "0"));
        assert!(!env_sets_custom_index("UV_NO_INDEX", "false"));
        assert!(env_sets_custom_index("PIP_INDEX_URL", "https://pkgs.example.com/simple"));
        assert!(env_sets_custom_index("UV_INDEX", "corp=https://pkgs.example.com/simple"));
        assert!(!env_sets_custom_index("PIP_INDEX_URL", "https://pypi.org/simple"));
        assert!(!env_sets_custom_index("UV_INDEX_STRATEGY", "unsafe-best-match"));
        assert!(!env_sets_custom_index("PIP_TIMEOUT", "60"));
        assert!(!env_sets_custom_index("PATH", "https://pkgs.example.com"));
    }

    #[test]
    fn pipx_index_options() {
        let rec = |args: &str, spec: &str| {
            format!(
                r#"{{"venvs":{{"t":{{"metadata":{{"main_package":{{"package":"t","package_or_url":{spec},"package_version":"1.0","pip_args":{args}}}}}}}}}}}"#
            )
        };
        for args in [
            r#"["-ihttps://p.example/simple"]"#,
            r#"["--index-url=https://p.example"]"#,
            r#"["--no-index"]"#,
            r#"["-r","internal.txt"]"#,
            r#"["-f","./wheels"]"#,
            r#""--index-url https://p.example""#,
            r#"["--quiet", 7]"#,
            "null",
        ] {
            assert!(parse_pipx(&rec(args, r#""t""#)).unwrap()[0].unsure_index.is_some(), "{args}");
        }
        for spec in [r#""""#, r#""  ""#, r#""t --index-url https://p.example""#] {
            assert!(parse_pipx(&rec("[]", spec)).unwrap()[0].unsure_index.is_some(), "{spec}");
        }
        assert!(parse_pipx(&rec("[]", r#""different==1""#)).unwrap()[0].non_index.is_some());
        let plain = &parse_pipx(&rec("[]", r#""t""#)).unwrap()[0];
        assert!(plain.unsure_index.is_none() && plain.non_index.is_none());
    }
}
