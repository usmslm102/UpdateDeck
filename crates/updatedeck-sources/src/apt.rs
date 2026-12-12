//! APT / dpkg on Ubuntu.
//!
//! Read-only commands, no root needed:
//! * `dpkg-query -W` — every installed package (inventory) and its source package;
//! * `apt list --installed` — which installed versions come from a configured
//!   repository (`[installed,local]` means none does);
//! * `apt list --upgradable` — candidate versions and the suites (pockets)
//!   that publish them.
//!
//! Security: an update is labelled security-related only on Ubuntu, when
//! APT's candidate for the installed package is published in the security
//! pocket of this very release (`noble-security`, or `noble-infra-security`
//! / `noble-apps-security` for Ubuntu Pro). That is Ubuntu's own signal; the
//! label says where the version is published, not which vulnerabilities
//! affect the installed one (the linked CVE tracker has that). `apt list`
//! names suites, not who publishes them: a third-party repository the
//! person added could reuse a suite name, so the wording says what APT
//! reported rather than vouching for Ubuntu.
//!
//! Freshness: APT answers from local package lists, refreshed by
//! `apt update` (or automatically by Ubuntu's daily timer). Lists older than
//! [`STALE_AFTER_SECS`] make "up to date" untrustworthy.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::process::Cmd;

use crate::util::{STALE_AFTER_SECS, find_program, newest_mtime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpkgEntry {
    pub name: String,
    pub source: String,
    pub version: String,
    pub arch: String,
    /// Held with `apt-mark hold`: APT won't upgrade it.
    pub held: bool,
}

/// `dpkg-query -W -f='${Package}\t${source:Package}\t${Version}\t${Architecture}\t${db:Status-Abbrev}\n'`
pub fn parse_dpkg(out: &str) -> Vec<DpkgEntry> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            // Status abbreviation: desired state, then current state. Any
            // desired state (install, hold, …) with "installed" counts.
            let status: Vec<char> = f.get(4)?.chars().collect();
            if f.len() < 5 || status.get(1) != Some(&'i') {
                return None;
            }
            let name = f[0].trim().to_string();
            let source = if f[1].trim().is_empty() {
                name.clone()
            } else {
                f[1].trim().to_string()
            };
            Some(DpkgEntry {
                name,
                source,
                version: f[2].trim().to_string(),
                arch: f[3].trim().to_string(),
                held: status.first() == Some(&'h'),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AptLine {
    pub name: String,
    pub suites: Vec<String>,
    pub version: String,
    pub arch: String,
    pub flags: Vec<String>,
}

impl AptLine {
    pub fn key(&self) -> String {
        format!("{}:{}", self.name, self.arch)
    }
    pub fn flag_value(&self, prefix: &str) -> Option<&str> {
        self.flags.iter().find_map(|f| f.strip_prefix(prefix)).map(str::trim)
    }
}

/// `apt list` lines: `name/suite1,suite2 version arch [flag,flag: value]`.
pub fn parse_apt_list(out: &str) -> Vec<AptLine> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with("Listing") || l.starts_with("WARNING") {
                return None;
            }
            let (head, flags) = match l.split_once(" [") {
                Some((h, f)) => (h, f.trim_end_matches(']')),
                None => (l, ""),
            };
            let mut parts = head.split_whitespace();
            let name_suites = parts.next()?;
            let version = parts.next()?.to_string();
            let arch = parts.next()?.to_string();
            let (name, suites) = name_suites.split_once('/')?;
            Some(AptLine {
                name: name.to_string(),
                suites: suites.split(',').map(str::to_string).collect(),
                version,
                arch,
                flags: flags
                    .split(',')
                    .map(|f| f.trim().to_string())
                    .filter(|f| !f.is_empty())
                    .collect(),
            })
        })
        .collect()
}

/// The Ubuntu release codename, when this is Ubuntu: the only case where a
/// `-security` pocket is labelled as a security update.
pub fn observations(
    dpkg: &[DpkgEntry],
    installed: &[AptLine],
    upgradable: &[AptLine],
    ubuntu_codename: Option<&str>,
) -> Vec<Observation> {
    let security_pockets: Vec<String> = ubuntu_codename
        .map(|c| {
            ["security", "infra-security", "apps-security"]
                .map(|p| format!("{c}-{p}"))
                .to_vec()
        })
        .unwrap_or_default();
    let installed: HashMap<String, &AptLine> = installed.iter().map(|l| (l.key(), l)).collect();
    let upgradable: HashMap<String, &AptLine> = upgradable.iter().map(|l| (l.key(), l)).collect();
    dpkg.iter()
        .map(|d| {
            let key = format!("{}:{}", d.name, d.arch);
            let mut o = Observation::new(SourceId::Apt, key.clone(), d.name.clone());
            o.kind = "Package".into();
            o.version_scheme = VersionScheme::Debian;
            o.installed_version = Some(d.version.clone());
            o.identity.push(IdentityKey::DpkgPackage(key.clone()));
            o.links.push(Link::new("Ubuntu changelog", format!("https://launchpad.net/ubuntu/+source/{}/+changelog", d.source)));
            if d.source != d.name {
                o.notes.push(format!("Built from source package {}.", d.source));
            }
            let inst = installed.get(&key);
            if inst.is_some_and(|l| l.flags.iter().any(|f| f == "automatic")) {
                o.notes.push("Installed automatically as a dependency.".into());
            }
            let held = d.held;
            if held {
                o.notes.push("Held with `apt-mark hold`: APT won't upgrade it until the hold is removed.".into());
            }
            if let Some(up) = upgradable.get(&key) {
                let security_suite = up.suites.iter().find(|s| security_pockets.contains(s));
                let security = security_suite.map(|s| SecurityEvidence {
                    reason: format!(
                        "APT lists the new version {} in the {s} suite, the pocket Ubuntu uses for this release's security updates. See the CVE tracker for what it fixes.",
                        up.version
                    ),
                    advisories: vec![
                        Link::new(format!("Ubuntu CVE tracker: {}", d.source), format!("https://ubuntu.com/security/cves?package={}", d.source)),
                        Link::new("Ubuntu security notices", format!("https://ubuntu.com/security/notices?details={}", d.source)),
                    ],
                });
                o.notes.push(format!("New version is published in: {}.", up.suites.join(", ")));
                o.provenance = Some(Provenance::PackageManager(SourceId::Apt));
                let label = if security.is_some() { "Install this security update with Software Updater" } else { "Update with Software Updater" };
                // Architecture-qualified, so a multiarch package's other
                // architecture isn't the one upgraded.
                let target = if d.arch == "all" || d.arch.is_empty() { d.name.clone() } else { format!("{}:{}", d.name, d.arch) };
                o.action = Some(if held {
                    NextAction::new(ActionKind::Manual, "Held with apt-mark: remove the hold first if you want this update")
                } else {
                    NextAction::new(ActionKind::OfficialUpdater, label)
                        .safe_command(&[&target], format!("sudo apt install --only-upgrade {target}"))
                });
                o.check = CheckResult::Outdated { available: up.version.clone(), security };
            } else if let Some(i) = inst {
                if i.flags.iter().any(|f| f == "local") {
                    o.provenance = Some(Provenance::LocalPackage);
                    o.check = CheckResult::Unknown {
                        reason: "No configured repository provides this package (installed from a .deb file, or its repository was removed), so APT can't check it.".into(),
                    };
                    o.action = Some(NextAction::new(ActionKind::Manual, "Check the vendor's website for a newer .deb or an official repository"));
                } else {
                    o.provenance = Some(Provenance::PackageManager(SourceId::Apt));
                    o.check = CheckResult::Current { available: Some(i.version.clone()) };
                }
            } else {
                o.check = CheckResult::Unknown { reason: "dpkg lists this package but APT doesn't; it may be half-installed.".into() };
            }
            o
        })
        .collect()
}

/// `ID` and `VERSION_CODENAME` from os-release.
pub fn os_release(text: &str) -> (Option<String>, Option<String>) {
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .map(|v| v.trim_matches('"').to_string())
    };
    (get("ID"), get("VERSION_CODENAME"))
}

pub fn lists_refreshed_at() -> Option<UnixTime> {
    let stamp = crate::util::mtime(Path::new("/var/lib/apt/periodic/update-success-stamp"));
    let lists = newest_mtime(Path::new("/var/lib/apt/lists"), &|n| n.ends_with("Release"));
    match (stamp, lists) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

#[derive(Default)]
pub struct Apt;

impl SourceAdapter for Apt {
    fn id(&self) -> SourceId {
        SourceId::Apt
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let dpkg_query = find_program("dpkg-query", &["/usr/bin/dpkg-query"])
            .ok_or_else(|| AdapterError::Unavailable("dpkg is not installed (this isn't a Debian/Ubuntu system)".into()))?;
        let apt =
            find_program("apt", &["/usr/bin/apt"]).ok_or_else(|| AdapterError::Unavailable("apt is not installed".into()))?;
        let mut notes = Vec::new();
        let mut ubuntu_codename = None;
        if let Ok(text) = crate::util::read_small(Path::new("/etc/os-release"), 64 * 1024) {
            let (id, codename) = os_release(&text);
            if id.as_deref() == Some("ubuntu") {
                ubuntu_codename = codename.clone();
            } else {
                notes.push(format!(
                    "This system reports ID={}; the APT adapter is built and tested for Ubuntu. No update is labelled as a security update here.",
                    id.unwrap_or_else(|| "unknown".into())
                ));
            }
            if let Some(c) = codename {
                notes.push(format!("Release: {c}."));
            }
        }
        let env = |c: Cmd| c.env("LC_ALL", "C").env("LANG", "C");

        ctx.progress("Reading installed packages (dpkg)…");
        let fmt = "${Package}\t${source:Package}\t${Version}\t${Architecture}\t${db:Status-Abbrev}\n";
        let dpkg = env(Cmd::new(dpkg_query.to_string_lossy()).args(["-W", "-f", fmt])).run(&ctx.cancel, ctx.deadline)?;
        let dpkg = parse_dpkg(&dpkg.stdout);
        ctx.check_cancelled()?;

        ctx.progress(format!("Matching {} packages to repositories…", dpkg.len()));
        let installed = env(Cmd::new(apt.to_string_lossy()).args(["list", "--installed"])).run(&ctx.cancel, ctx.deadline)?;
        ctx.check_cancelled()?;
        ctx.progress("Looking for newer versions…");
        let upgradable = env(Cmd::new(apt.to_string_lossy()).args(["list", "--upgradable"])).run(&ctx.cancel, ctx.deadline)?;

        let observations = observations(
            &dpkg,
            &parse_apt_list(&installed.stdout),
            &parse_apt_list(&upgradable.stdout),
            ubuntu_codename.as_deref(),
        );
        let now = now_unix();
        let freshness = match lists_refreshed_at() {
            Some(t) if now.saturating_sub(t) > STALE_AFTER_SECS => Freshness::Stale {
                refreshed_at: t,
                refresh_hint: "sudo apt update".into(),
            },
            Some(t) => Freshness::Fresh { refreshed_at: Some(t) },
            None => Freshness::Stale {
                refreshed_at: 0,
                refresh_hint: "sudo apt update".into(),
            },
        };
        notes.push("Ran `dpkg-query -W`, `apt list --installed` and `apt list --upgradable`. Phased updates may be listed before Software Updater offers them.".into());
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

    const DPKG: &str = include_str!("../tests/fixtures/dpkg_query.txt");
    const INSTALLED: &str = include_str!("../tests/fixtures/apt_list_installed.txt");
    const UPGRADABLE: &str = include_str!("../tests/fixtures/apt_list_upgradable.txt");

    fn obs() -> Vec<Observation> {
        observations(
            &parse_dpkg(DPKG),
            &parse_apt_list(INSTALLED),
            &parse_apt_list(UPGRADABLE),
            Some("noble"),
        )
    }
    fn find<'a>(v: &'a [Observation], id: &str) -> &'a Observation {
        v.iter().find(|o| o.native_id == id).unwrap_or_else(|| panic!("{id}"))
    }

    #[test]
    fn parses_apt_lines() {
        let l = parse_apt_list(
            "Listing... Done\nopenssl/noble-updates,noble-security 3.0.13-0ubuntu3.5 amd64 [upgradable from: 3.0.13-0ubuntu3.4]\n",
        );
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].suites, vec!["noble-updates", "noble-security"]);
        assert_eq!(l[0].flag_value("upgradable from:"), Some("3.0.13-0ubuntu3.4"));
    }

    #[test]
    fn dpkg_skips_removed_packages() {
        let d = parse_dpkg(DPKG);
        assert!(
            d.iter().all(|e| e.name != "oldpkg"),
            "rc (config-files) packages are not installed"
        );
        assert_eq!(d.iter().find(|e| e.name == "libssl3t64").unwrap().source, "openssl");
    }

    #[test]
    fn security_only_from_security_pocket() {
        let v = obs();
        let ssl = find(&v, "libssl3t64:amd64");
        match &ssl.check {
            CheckResult::Outdated {
                available,
                security: Some(sec),
            } => {
                assert_eq!(available, "3.0.13-0ubuntu3.5");
                assert!(sec.reason.contains("noble-security"));
                assert!(sec.advisories[0].url.contains("package=openssl"));
            }
            other => panic!("{other:?}"),
        }
        let vim = find(&v, "vim:amd64");
        assert!(
            matches!(vim.check, CheckResult::Outdated { security: None, .. }),
            "updates-only pocket is not security"
        );
    }

    #[test]
    fn security_needs_ubuntu_and_this_release() {
        let other = observations(
            &parse_dpkg(DPKG),
            &parse_apt_list(INSTALLED),
            &parse_apt_list(UPGRADABLE),
            None,
        );
        assert!(
            other
                .iter()
                .all(|o| !matches!(o.check, CheckResult::Outdated { security: Some(_), .. })),
            "no security labels off Ubuntu"
        );
        let up = parse_apt_list("openssl/thirdparty-security 3.1 amd64 [upgradable from: 3.0]\n");
        let d = vec![DpkgEntry {
            name: "openssl".into(),
            source: "openssl".into(),
            version: "3.0".into(),
            arch: "amd64".into(),
            held: false,
        }];
        let o = observations(&d, &[], &up, Some("noble"));
        assert!(matches!(o[0].check, CheckResult::Outdated { security: None, .. }));
        assert_eq!(
            o[0].action.as_ref().unwrap().command.as_deref(),
            Some("sudo apt install --only-upgrade openssl:amd64")
        );
    }

    #[test]
    fn held_packages_are_listed_without_a_command() {
        let d = parse_dpkg("vim\tvim\t2:9.1\tamd64\thi \n");
        assert_eq!(d.len(), 1);
        assert!(d[0].held);
        let up = parse_apt_list("vim/noble-updates 2:9.2 amd64 [upgradable from: 2:9.1]\n");
        let o = observations(&d, &[], &up, Some("noble"));
        assert!(matches!(o[0].check, CheckResult::Outdated { .. }));
        assert_eq!(o[0].action.as_ref().unwrap().command, None);
    }

    #[test]
    fn local_packages_and_current_ones() {
        let v = obs();
        assert!(matches!(find(&v, "mytool:amd64").check, CheckResult::Unknown { .. }));
        assert_eq!(find(&v, "mytool:amd64").provenance, Some(Provenance::LocalPackage));
        assert!(matches!(find(&v, "bash:amd64").check, CheckResult::Current { .. }));
        assert!(matches!(find(&v, "tzdata:all").check, CheckResult::Current { .. }));
    }

    #[test]
    fn os_release_fields() {
        assert_eq!(
            os_release("NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_CODENAME=noble\n"),
            (Some("ubuntu".into()), Some("noble".into()))
        );
    }
}
