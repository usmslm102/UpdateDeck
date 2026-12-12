//! Windows "Installed apps": the Uninstall registry keys (what Settings →
//! Apps and WinGet's own installed list are built from).
//!
//! Inventory only. Read with normal user rights from:
//! * HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall (64-bit view)
//! * the same key in the 32-bit view (WOW6432Node)
//! * HKCU\…\Uninstall (per-user installs)
//!
//! Hidden system components, updates/hotfixes and child entries are skipped,
//! as Settings does.

use std::time::Duration;

use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;

use crate::util::normalize_path;

/// Which registry view an entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    Machine64,
    Machine32,
    User,
}

impl Hive {
    fn label(self) -> &'static str {
        match self {
            Hive::Machine64 => "HKLM (64-bit)",
            Hive::Machine32 => "HKLM (32-bit)",
            Hive::User => "HKCU",
        }
    }
    /// Prefixes WinGet uses in `ARP\<scope>\<arch>\<key>` ids.
    fn winget_scopes(self) -> &'static [&'static str] {
        match self {
            Hive::Machine64 => &["machine/x64"],
            Hive::Machine32 => &["machine/x86"],
            Hive::User => &["user/x64", "user/x86"],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArpEntry {
    pub key_name: String,
    pub display_name: Option<String>,
    pub display_version: Option<String>,
    pub publisher: Option<String>,
    pub install_location: Option<String>,
    pub system_component: bool,
    pub parent_key_name: Option<String>,
    pub release_type: Option<String>,
    pub url_info_about: Option<String>,
    pub url_update_info: Option<String>,
}

pub fn arp_observation(hive: Hive, e: &ArpEntry) -> Option<Observation> {
    let name = e.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty())?;
    if e.system_component || e.parent_key_name.as_deref().is_some_and(|p| !p.is_empty()) {
        return None;
    }
    if e.release_type.as_deref().is_some_and(|r| {
        matches!(
            r.to_lowercase().as_str(),
            "update" | "hotfix" | "security update" | "service pack"
        )
    }) {
        return None;
    }
    let mut o = Observation::new(
        SourceId::WindowsInstalledApps,
        format!("{}\\{}", hive.label(), e.key_name),
        name.to_string(),
    );
    o.kind = "App".into();
    o.version_scheme = VersionScheme::Generic;
    o.installed_version = e.display_version.clone().filter(|v| !v.trim().is_empty());
    o.publisher = e.publisher.clone().filter(|p| !p.trim().is_empty());
    for scope in hive.winget_scopes() {
        o.identity
            .push(IdentityKey::ArpKey(format!("{scope}/{}", e.key_name.to_lowercase())));
    }
    if let Some(v) = &o.installed_version {
        o.identity
            .push(IdentityKey::ArpNameVersion(name.to_lowercase(), v.to_lowercase()));
    }
    if let Some(loc) = e.install_location.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
        o.location = Some(loc.to_string());
        o.identity.push(IdentityKey::InstallPath(normalize_path(loc)));
    }
    if let Some(u) = e.url_update_info.as_deref().filter(|u| u.starts_with("http")) {
        o.links.push(Link::new("Vendor update page", u));
    }
    if let Some(u) = e.url_info_about.as_deref().filter(|u| u.starts_with("http")) {
        o.links.push(Link::new("Vendor homepage", u));
    }
    o.notes.push(format!("Listed in Windows Installed apps ({}).", hive.label()));
    Some(o)
}

#[derive(Default)]
pub struct WindowsApps;

impl SourceAdapter for WindowsApps {
    fn id(&self) -> SourceId {
        SourceId::WindowsInstalledApps
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    #[cfg(windows)]
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        use winreg::RegKey;
        use winreg::enums::*;
        const PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
        ctx.progress("Reading Windows Installed apps…");
        let views = [
            (
                Hive::Machine64,
                RegKey::predef(HKEY_LOCAL_MACHINE),
                KEY_READ | KEY_WOW64_64KEY,
            ),
            (
                Hive::Machine32,
                RegKey::predef(HKEY_LOCAL_MACHINE),
                KEY_READ | KEY_WOW64_32KEY,
            ),
            (Hive::User, RegKey::predef(HKEY_CURRENT_USER), KEY_READ),
        ];
        let mut observations = Vec::new();
        let mut notes = Vec::new();
        for (hive, root, flags) in views {
            ctx.check_cancelled()?;
            let Ok(key) = root.open_subkey_with_flags(PATH, flags) else {
                notes.push(format!("{} uninstall key not readable.", hive.label()));
                continue;
            };
            for name in key.enum_keys().flatten() {
                let Ok(sub) = key.open_subkey_with_flags(&name, flags) else {
                    continue;
                };
                let s = |v: &str| sub.get_value::<String, _>(v).ok();
                let entry = ArpEntry {
                    key_name: name.clone(),
                    display_name: s("DisplayName"),
                    display_version: s("DisplayVersion"),
                    publisher: s("Publisher"),
                    install_location: s("InstallLocation"),
                    system_component: sub.get_value::<u32, _>("SystemComponent").map(|v| v == 1).unwrap_or(false),
                    parent_key_name: s("ParentKeyName"),
                    release_type: s("ReleaseType"),
                    url_info_about: s("URLInfoAbout"),
                    url_update_info: s("URLUpdateInfo"),
                };
                if let Some(o) = arp_observation(hive, &entry) {
                    observations.push(o);
                }
            }
        }
        notes.push("Read the Uninstall registry keys (64-bit, 32-bit and per-user).".into());
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::NotApplicable),
            tool_version: None,
            notes,
        })
    }
    #[cfg(not(windows))]
    fn scan(&self, _ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        Err(AdapterError::Unavailable(
            "Windows Installed apps exist only on Windows".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use updatedeck_core::reconcile::{ReconcileInput, reconcile};

    fn entry(key: &str, name: &str, ver: &str) -> ArpEntry {
        ArpEntry {
            key_name: key.into(),
            display_name: Some(name.into()),
            display_version: Some(ver.into()),
            ..Default::default()
        }
    }

    #[test]
    fn skips_hidden_and_updates() {
        let mut sys = entry("k", "Runtime", "1");
        sys.system_component = true;
        assert!(arp_observation(Hive::Machine64, &sys).is_none());
        let mut kb = entry("KB1", "Security Update for X", "1");
        kb.release_type = Some("Security Update".into());
        assert!(arp_observation(Hive::Machine64, &kb).is_none());
        let mut child = entry("c", "Plugin", "1");
        child.parent_key_name = Some("Parent".into());
        assert!(arp_observation(Hive::Machine64, &child).is_none());
        assert!(
            arp_observation(
                Hive::Machine64,
                &ArpEntry {
                    key_name: "x".into(),
                    ..Default::default()
                }
            )
            .is_none()
        );
    }

    fn report(source: SourceId, observations: Vec<Observation>) -> SourceReport {
        SourceReport {
            source,
            status: SourceStatus::Ok,
            observations,
            freshness: Freshness::Fresh { refreshed_at: None },
            tool_version: None,
            notes: vec![],
            started_at: 1,
            duration_ms: 1,
        }
    }

    /// Registry entries merge with WinGet rows only through shared,
    /// unambiguous identifiers; lookalike names stay separate.
    #[test]
    fn matches_winget_rows_by_identity() {
        let arp = vec![
            arp_observation(
                Hive::Machine64,
                &entry("{8A69D345-D564-463C-AFF1-A69D9E530F96}", "Old Driver Utility", "1.0.3"),
            )
            .unwrap(),
            arp_observation(Hive::Machine64, &entry("Git_is1", "Git", "2.44.0")).unwrap(),
            arp_observation(Hive::User, &entry("Notes", "Notes", "3.0")).unwrap(),
        ];
        let wg_rows = crate::winget::parse_ps_json(
            r#"[{"Name":"Git","Id":"Git.Git","InstalledVersion":"2.44.0","Source":"winget","IsUpdateAvailable":true,"Available":"2.45.1"},
                {"Name":"Notes Pro","Id":"Vendor.NotesPro","InstalledVersion":"3.0","Source":"winget","IsUpdateAvailable":false,"Available":"3.0"}]"#,
        )
        .unwrap();
        let mut wg = crate::winget::observations(&wg_rows, false);
        wg.extend(crate::winget::observations(
            &crate::winget::parse_table(include_str!("../tests/fixtures/winget_list.txt"))
                .into_iter()
                .filter(|r| r.id.starts_with("ARP"))
                .collect::<Vec<_>>(),
            false,
        ));
        let rows = reconcile(&ReconcileInput {
            reports: &[report(SourceId::WindowsInstalledApps, arp), report(SourceId::WinGet, wg)],
            pending: &[],
            now: 2,
        });
        let git = rows.iter().find(|r| r.name == "Git").unwrap();
        assert_eq!(git.seen_by.len(), 2, "exact registry name+version: same record");
        assert_eq!(git.status, RowStatus::UpdateAvailable);
        let drv = rows.iter().find(|r| r.name == "Old Driver Utility").unwrap();
        assert_eq!(drv.seen_by.len(), 2, "ARP key: same record");
        assert!(matches!(drv.status, RowStatus::CouldntCheck { .. }));
        // "Notes" vs "Notes Pro": different names, never merged.
        assert_eq!(rows.iter().filter(|r| r.name.starts_with("Notes")).count(), 2);
    }
}
