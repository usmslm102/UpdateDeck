//! WinGet (Windows Package Manager).
//!
//! Preferred: structured output from the official `Microsoft.WinGet.Client`
//! PowerShell module (`Get-WinGetPackage`), when it is installed.
//! Fallback: `winget list`, whose output is a fixed-width text table. The
//! table is parsed by header column positions; names and ids that WinGet
//! shortened with "…" are flagged instead of being trusted.
//!
//! Entries whose Id is `ARP\…` or `MSIX\…` are installed apps that WinGet
//! could not correlate with a catalog: they are inventory, not checks.
//! WinGet refreshes its catalog on use, so freshness is not tracked unless a
//! source fails to update (then nothing it reports as current is trusted).

use std::time::Duration;

use serde::Deserialize;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;

use crate::util::find_program;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WinGetRow {
    pub name: String,
    pub id: String,
    pub version: String,
    pub available: Option<String>,
    /// Whether WinGet says an update exists: `None` when it didn't say.
    /// Kept apart from `available`, which WinGet may leave blank.
    pub update: Option<bool>,
    pub source: Option<String>,
}

/// Parse the `winget list` / `winget upgrade` text table.
pub fn parse_table(out: &str) -> Vec<WinGetRow> {
    // Progress spinners use carriage returns; keep only what follows the last one.
    let lines: Vec<String> = out.lines().map(|l| l.rsplit('\r').next().unwrap_or(l).to_string()).collect();
    let Some(dash_ix) = lines
        .iter()
        .position(|l| l.trim().len() > 10 && l.trim().chars().all(|c| c == '-'))
    else {
        return Vec::new();
    };
    let Some(header) = dash_ix.checked_sub(1).map(|i| lines[i].clone()) else {
        return Vec::new();
    };
    let hchars: Vec<char> = header.chars().collect();
    // Column starts: first char of each header word.
    let mut starts = Vec::new();
    let mut names = Vec::new();
    let mut i = 0;
    while i < hchars.len() {
        if hchars[i] != ' ' && (i == 0 || hchars[i - 1] == ' ') {
            starts.push(i);
            let end = hchars[i..]
                .iter()
                .position(|c| *c == ' ')
                .map(|p| i + p)
                .unwrap_or(hchars.len());
            names.push(hchars[i..end].iter().collect::<String>().to_lowercase());
            i = end;
        } else {
            i += 1;
        }
    }
    let col = |name: &str, fallback: Option<usize>| names.iter().position(|n| n == name).or(fallback);
    let n = starts.len();
    let (c_name, c_id, c_ver) = (0, col("id", Some(1)), col("version", Some(2)));
    let c_avail = col("available", if n >= 5 { Some(3) } else { None });
    let c_src = col("source", if n >= 4 { Some(n - 1) } else { None });

    let mut rows = Vec::new();
    for line in &lines[dash_ix + 1..] {
        if line.trim().is_empty() {
            break;
        }
        let chars: Vec<char> = line.chars().collect();
        let field = |c: Option<usize>| -> String {
            let Some(c) = c else { return String::new() };
            let Some(&s) = starts.get(c) else { return String::new() };
            let e = starts.get(c + 1).copied().unwrap_or(chars.len()).min(chars.len());
            if s >= chars.len() {
                return String::new();
            }
            chars[s..e].iter().collect::<String>().trim().to_string()
        };
        let id = field(c_id);
        if id.is_empty() {
            continue;
        }
        let nonempty = |s: String| (!s.is_empty()).then_some(s);
        let available = nonempty(field(c_avail));
        rows.push(WinGetRow {
            name: field(Some(c_name)),
            id,
            version: field(c_ver),
            // The table only has an Available column when some package has
            // an update, so a blank cell means "none".
            update: Some(available.is_some()),
            available,
            source: nonempty(field(c_src)),
        });
    }
    rows
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsPackage {
    name: Option<String>,
    id: String,
    installed_version: Option<String>,
    source: Option<String>,
    is_update_available: Option<bool>,
    available: Option<String>,
}

/// Parse `Get-WinGetPackage | … | ConvertTo-Json` (array, or one object).
pub fn parse_ps_json(out: &str) -> Result<Vec<WinGetRow>, String> {
    let t = out.trim_start_matches('\u{feff}').trim();
    if t.is_empty() {
        return Ok(Vec::new());
    }
    let pkgs: Vec<PsPackage> = if t.starts_with('[') {
        serde_json::from_str(t).map_err(|e| e.to_string())?
    } else {
        vec![serde_json::from_str(t).map_err(|e| e.to_string())?]
    };
    Ok(pkgs
        .into_iter()
        .map(|p| WinGetRow {
            name: p.name.unwrap_or_else(|| p.id.clone()),
            available: if p.is_update_available == Some(true) {
                p.available.filter(|a| !a.is_empty())
            } else {
                None
            },
            update: p.is_update_available,
            source: p.source.filter(|s| !s.is_empty()),
            version: p.installed_version.unwrap_or_default(),
            id: p.id,
        })
        .collect())
}

/// `ARP\Machine\X64\{key}` → `machine/x64/{key}` (lowercase).
pub fn arp_key_from_id(id: &str) -> Option<String> {
    let rest = id.strip_prefix("ARP\\")?;
    if rest.contains('…') {
        return None; // shortened by WinGet: not a reliable identifier
    }
    Some(rest.replace('\\', "/").to_lowercase())
}

pub fn observations(rows: &[WinGetRow], catalog_failed: bool) -> Vec<Observation> {
    rows.iter()
        .map(|r| {
            let truncated = r.id.contains('…') || r.name.contains('…');
            let mut o = Observation::new(SourceId::WinGet, r.id.clone(), r.name.trim_end_matches('…').to_string());
            o.kind = "Package".into();
            o.version_scheme = VersionScheme::WinGet;
            o.installed_version = (!r.version.is_empty()).then(|| r.version.clone());
            if let Some(k) = arp_key_from_id(&r.id) {
                // Installed app WinGet couldn't correlate with a catalog: inventory.
                o.identity.push(IdentityKey::ArpKey(k));
                o.notes
                    .push("WinGet lists this app but found no package for it in its catalogs.".into());
                return o;
            }
            if r.id.starts_with("MSIX\\") {
                o.notes.push(
                    "Windows app package (MSIX) not matched to a WinGet catalog. Store apps update through the Microsoft Store."
                        .into(),
                );
                o.action = Some(
                    NextAction::new(ActionKind::OfficialUpdater, "Check for updates in the Microsoft Store").url(Link::new(
                        "Open Microsoft Store updates",
                        "ms-windows-store://downloadsandupdates",
                    )),
                );
                return o;
            }
            let Some(source) = r.source.clone() else {
                o.notes.push("WinGet couldn't name a catalog source for this package.".into());
                return o;
            };
            if !truncated && !r.name.is_empty() && !r.version.is_empty() {
                o.identity
                    .push(IdentityKey::ArpNameVersion(r.name.to_lowercase(), r.version.to_lowercase()));
            }
            o.provenance = None; // A catalog match doesn't prove WinGet installed it.
            o.notes.push(format!("Matched to the WinGet \"{source}\" catalog."));
            let store = source.eq_ignore_ascii_case("msstore");
            let upgrade = if !truncated
                && (!updatedeck_core::model::is_shell_safe_word(&r.id) || !updatedeck_core::model::is_shell_safe_word(&source))
            {
                None
            } else if truncated {
                o.notes.push(
                    "WinGet shortened this name or ID in its output; run `winget list` in a wide terminal to see it in full."
                        .into(),
                );
                None
            } else {
                Some(format!("winget upgrade --id {} --exact --source {source}", r.id))
            };
            let incomparable = r.version.is_empty()
                || r.version.eq_ignore_ascii_case("unknown")
                || r.version.starts_with('<')
                || r.version.starts_with('>');
            o.check = if catalog_failed {
                CheckResult::Unknown {
                    reason: format!("WinGet couldn't reach its \"{source}\" catalog during this check."),
                }
            } else if r.update == Some(true) {
                CheckResult::Outdated {
                    available: r.available.clone().unwrap_or_else(|| "newer".into()),
                    security: None,
                }
            } else if r.update.is_none() {
                CheckResult::Unknown {
                    reason: "WinGet didn't say whether an update is available.".into(),
                }
            } else if incomparable {
                CheckResult::Unknown {
                    reason: format!(
                        "The installed version is reported as \"{}\", which WinGet can't compare.",
                        if r.version.is_empty() { "blank" } else { &r.version }
                    ),
                }
            } else {
                CheckResult::Current {
                    available: Some(r.version.clone()),
                }
            };
            if matches!(o.check, CheckResult::Outdated { .. }) {
                let mut a = if store {
                    NextAction::new(ActionKind::OfficialUpdater, "Update it in the Microsoft Store").url(Link::new(
                        "Open Microsoft Store updates",
                        "ms-windows-store://downloadsandupdates",
                    ))
                } else {
                    NextAction::new(ActionKind::PackageManager, "Update with WinGet (or the app's own updater)")
                };
                if let Some(cmd) = upgrade {
                    a = a.command(cmd);
                }
                o.action = Some(a);
            }
            if !truncated {
                o.links.push(Link::new(
                    "WinGet package page (winget.run)",
                    format!("https://winget.run/pkg/{}", r.id.replacen('.', "/", 1)),
                ));
            }
            o
        })
        .collect()
}

const PS_SCRIPT: &str = "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; \
Import-Module Microsoft.WinGet.Client; \
Get-WinGetPackage | ForEach-Object { [pscustomobject]@{ Name=$_.Name; Id=$_.Id; InstalledVersion=$_.InstalledVersion; \
Source=$_.Source; IsUpdateAvailable=$_.IsUpdateAvailable; Available=($_.AvailableVersions | Select-Object -First 1) } } | ConvertTo-Json -Compress";

/// WinGet. `online: false` skips it: `winget list` contacts WinGet's
/// catalogs, so it is an online check. Installed apps still appear through
/// the Windows installed-apps source.
pub struct WinGet {
    pub online: bool,
}

impl SourceAdapter for WinGet {
    fn id(&self) -> SourceId {
        SourceId::WinGet
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(120)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        if !self.online {
            return Err(AdapterError::Unavailable(
                "WinGet is turned off in Settings (it contacts WinGet's catalogs)".into(),
            ));
        }
        let mut notes = Vec::new();
        // 1. Structured output through the official PowerShell module.
        if let Some(ps) = find_program("powershell", &[r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"]) {
            ctx.progress("Asking WinGet (PowerShell module) for installed packages…");
            match Cmd::new(ps.to_string_lossy())
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    // Only for this process, which runs the fixed script
                    // above: Windows' default policy (Restricted) would
                    // otherwise refuse to load the module at all.
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    PS_SCRIPT,
                ])
                .run(&ctx.cancel, ctx.deadline)
            {
                Ok(out) => match parse_ps_json(&out.stdout) {
                    Ok(rows) if !rows.is_empty() => {
                        notes.push("Read structured data from the Microsoft.WinGet.Client PowerShell module.".into());
                        return Ok(SourceOutput {
                            observations: observations(&rows, false),
                            freshness: Some(Freshness::Fresh { refreshed_at: None }),
                            tool_version: None,
                            notes,
                        });
                    }
                    Ok(_) => notes.push("The WinGet PowerShell module returned no packages; fell back to `winget list`.".into()),
                    Err(e) => notes.push(format!(
                        "Couldn't read the WinGet PowerShell module output ({e}); fell back to `winget list`."
                    )),
                },
                Err(updatedeck_core::process::ProcessError::Cancelled) => return Err(AdapterError::Cancelled),
                Err(updatedeck_core::process::ProcessError::TimedOut) => return Err(AdapterError::TimedOut),
                Err(_) => notes.push(
                    "The Microsoft.WinGet.Client PowerShell module isn't installed; used `winget list` text output.".into(),
                ),
            }
        }
        ctx.check_cancelled()?;

        // 2. Text table fallback.
        let local = std::env::var("LOCALAPPDATA")
            .map(|l| format!(r"{l}\Microsoft\WindowsApps\winget.exe"))
            .unwrap_or_default();
        let winget = find_program("winget", &[local.as_str()]).ok_or_else(|| {
            AdapterError::Unavailable("WinGet (App Installer) is not installed; get it from the Microsoft Store".into())
        })?;
        ctx.progress("Asking WinGet for installed packages…");
        let out = Cmd::new(winget.to_string_lossy())
            // No `--accept-source-agreements`: accepting WinGet's terms is the
            // person's decision. Without it, WinGet fails until they have.
            .args(["list", "--disable-interactivity"])
            .allow_nonzero()
            .run(&ctx.cancel, ctx.deadline)?;
        let rows = parse_table(&out.stdout);
        if rows.is_empty() {
            let text = format!("{}\n{}", out.stdout, out.stderr).to_lowercase();
            if text.contains("agreement") {
                return Err(AdapterError::Unavailable(
                    "WinGet's source agreements haven't been accepted yet. Run `winget list` once in a terminal and accept them; UpdateDeck won't accept them for you.".into(),
                ));
            }
            return Err(AdapterError::Failed(format!(
                "couldn't read `winget list` output (exit code {:?}): {}",
                out.code,
                out.stdout
                    .lines()
                    .chain(out.stderr.lines())
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("no output")
            )));
        }
        // A failing exit code or a failed source means "no update" can't be
        // trusted, whatever language WinGet's messages are in.
        let failed = out.code != Some(0)
            || out.stdout.contains("Failed when searching source")
            || out.stderr.contains("Failed when searching source");
        if failed {
            notes.push(format!(
                "WinGet reported a problem (exit code {:?}); packages it lists as current are not trusted.",
                out.code
            ));
        }
        notes.push(format!("Ran `{} list`.", winget.display()));
        Ok(SourceOutput {
            observations: observations(&rows, failed),
            freshness: Some(Freshness::Fresh { refreshed_at: None }),
            tool_version: None,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = include_str!("../tests/fixtures/winget_list.txt");
    const PS: &str = include_str!("../tests/fixtures/winget_ps.json");

    #[test]
    fn parses_text_table() {
        let rows = parse_table(TABLE);
        assert_eq!(rows.len(), 7, "{rows:#?}");
        let edge = rows.iter().find(|r| r.id == "Microsoft.Edge").unwrap();
        assert_eq!(edge.version, "124.0.2478.80");
        assert_eq!(edge.available.as_deref(), Some("124.0.2478.97"));
        assert_eq!(edge.source.as_deref(), Some("winget"));
        let zip = rows.iter().find(|r| r.id == "7zip.7zip").unwrap();
        assert_eq!(zip.available, None);
        let arp = rows.iter().find(|r| r.id.starts_with("ARP")).unwrap();
        assert_eq!(arp.source, None);
    }

    #[test]
    fn text_observations() {
        let obs = observations(&parse_table(TABLE), false);
        let f = |id: &str| obs.iter().find(|o| o.native_id.starts_with(id)).unwrap();
        assert!(matches!(f("Microsoft.Edge").check, CheckResult::Outdated { .. }));
        assert_eq!(
            f("Microsoft.Edge").action.as_ref().unwrap().command.as_deref(),
            Some("winget upgrade --id Microsoft.Edge --exact --source winget")
        );
        assert!(matches!(f("7zip.7zip").check, CheckResult::Current { .. }));
        assert!(
            matches!(f("Vendor.LegacyTool").check, CheckResult::Unknown { .. }),
            "Unknown version is not current"
        );
        let arp = f("ARP");
        assert_eq!(arp.check, CheckResult::NotChecked);
        assert_eq!(
            arp.identity,
            vec![IdentityKey::ArpKey(
                "machine/x64/{8a69d345-d564-463c-aff1-a69d9e530f96}".into()
            )]
        );
        let trunc = f("Contoso.SuperLong");
        assert!(trunc.action.is_none() || trunc.action.as_ref().unwrap().command.is_none());
        assert!(trunc.notes.iter().any(|n| n.contains("shortened")));
        assert!(matches!(
            f("9WZDNCRFJ3TJ").action.as_ref().unwrap().kind,
            ActionKind::OfficialUpdater
        ));
    }

    #[test]
    fn catalog_failure_is_never_current() {
        let obs = observations(&parse_table(TABLE), true);
        assert!(obs.iter().all(|o| !matches!(o.check, CheckResult::Current { .. })));
    }

    #[test]
    fn parses_powershell_json() {
        let rows = parse_ps_json(PS).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].available.as_deref(), Some("2.45.1"));
        assert_eq!(rows[1].available, None, "no update → no available version");
        let one = parse_ps_json(
            r#"{"Name":"X","Id":"A.X","InstalledVersion":"1","Source":"winget","IsUpdateAvailable":false,"Available":"1"}"#,
        )
        .unwrap();
        assert_eq!(one.len(), 1);
    }

    #[test]
    fn update_flag_without_version_is_still_an_update() {
        let rows = parse_ps_json(
            r#"[{"Name":"A","Id":"A.A","InstalledVersion":"1.0","Source":"winget","IsUpdateAvailable":true,"Available":""},
                {"Name":"B","Id":"B.B","InstalledVersion":"1.0","Source":"winget"}]"#,
        )
        .unwrap();
        let obs = observations(&rows, false);
        assert!(matches!(&obs[0].check, CheckResult::Outdated { available, .. } if available == "newer"));
        assert!(
            matches!(obs[1].check, CheckResult::Unknown { .. }),
            "a missing update flag is not \"up to date\""
        );
    }
}
