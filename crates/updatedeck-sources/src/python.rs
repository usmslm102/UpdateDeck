//! Python command-line tools: uv tools and pipx.
//!
//! * **uv tools**: `uv tool list` for installed versions plus each tool's
//!   `uv-receipt.toml` to tell PyPI installs from git/URL/path installs.
//! * **pipx**: `pipx list --json`.
//!
//! PyPI-installed tools are compared with PyPI's JSON API (`info.version`,
//! the latest release). Tools installed from git, a URL or a local folder
//! can't be checked and say so.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;

use crate::net::Http;
use crate::util::{DEV_OFFLINE, dev_observation, find_program, home_dir, registry_check, tool_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyTool {
    pub name: String,
    pub version: Option<String>,
    /// Installed from git, a URL or a path.
    pub non_index: Option<String>,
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

/// Why a uv tool can't be checked against PyPI, from its receipt.
pub fn uv_receipt_source(receipt: &str, tool: &str) -> Option<String> {
    let v: toml::Table = toml::from_str(receipt).ok()?;
    let reqs = v.get("tool")?.get("requirements")?.as_array()?;
    let req = reqs.iter().find(|r| {
        r.get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|n| pypi_name(n) == pypi_name(tool))
    })?;
    for key in ["git", "url", "path", "directory", "editable"] {
        if let Some(src) = req.get(key).and_then(|s| s.as_str()) {
            return Some(format!("installed from {src}"));
        }
    }
    None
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
    ctx: &ScanContext,
    upgrade: &dyn Fn(&str) -> String,
    kind: &str,
) -> Result<Vec<Observation>, AdapterError> {
    let latest: Vec<Option<Result<String, String>>> = if online {
        ctx.progress(format!("Checking {} tools with PyPI…", tools.len()));
        let http = Http::new(Duration::from_secs(15));
        crate::net::map_parallel(tools, 6, ctx, |t| {
            if t.non_index.is_some() {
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
            } else {
                o.links.push(Link::new(
                    "PyPI page",
                    format!("https://pypi.org/project/{}/", pypi_name(&t.name)),
                ));
                match l {
                    Some(Ok(v)) => registry_check(t.version.as_deref(), &v),
                    Some(Err(e)) => CheckResult::Unknown { reason: e },
                    None => CheckResult::Unknown {
                        reason: "Not checked before the scan stopped.".into(),
                    },
                }
            };
            o.action = Some(match o.check {
                CheckResult::Outdated { .. } => {
                    NextAction::new(ActionKind::PackageManager, "Upgrade the tool").command(upgrade(&t.name))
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
        let tools: Vec<PyTool> = listed
            .into_iter()
            .map(|(name, version)| {
                let non_index = dir
                    .as_ref()
                    .and_then(|d| std::fs::read_to_string(d.join(&name).join("uv-receipt.toml")).ok())
                    .and_then(|r| uv_receipt_source(&r, &name));
                PyTool {
                    name,
                    version,
                    non_index,
                }
            })
            .collect();
        let observations = check_tools(
            SourceId::UvTools,
            &tools,
            self.online,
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

/// Whether a pip requirement points somewhere other than the package index:
/// a URL, VCS, local path or `name @ url`. A plain name with a version pin
/// (`black==24.1.0`, `ruff>=0.5`) is a PyPI install.
pub fn spec_is_non_index(spec: &str) -> bool {
    let s = spec.trim();
    s.contains("://")
        || s.contains(" @ ")
        || ["git+", "hg+", "svn+", "bzr+", "file:", "/", "./", "../", "~"]
            .iter()
            .any(|p| s.starts_with(p))
        || s.ends_with(".whl")
        || s.ends_with(".tar.gz")
        || s.ends_with(".zip")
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
            let spec = get("package_or_url").unwrap_or_else(|| package.clone());
            let non_index = spec_is_non_index(&spec).then(|| format!("installed from {spec}"));
            out.push(PyTool {
                name: package,
                version: get("package_version"),
                non_index,
            });
        }
    }
    Ok(out)
}

pub struct Pipx {
    pub online: bool,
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
        let tools = parse_pipx(&run_tool(&pipx, &["list", "--json"], ctx)?).map_err(AdapterError::Failed)?;
        let observations = check_tools(
            SourceId::Pipx,
            &tools,
            self.online,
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
        assert!(uv_receipt_source(git, "specify-cli").unwrap().contains("github.com"));
        let pypi = "[tool]\nrequirements = [{ name = \"osxphotos\" }]\npython = \"3.12\"\n";
        assert_eq!(uv_receipt_source(pypi, "osxphotos"), None);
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
    }
}
