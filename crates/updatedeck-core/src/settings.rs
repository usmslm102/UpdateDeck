//! User settings, stored next to the scan cache. Small and forgiving: a
//! missing or unreadable file means defaults.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which checks may contact the network. Every request is metadata only
/// (feeds, store listings, registry versions) over HTTPS; UpdateDeck never
/// downloads an installer and sends no account or machine identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineChecks {
    /// Sparkle appcasts and Electron update files declared by installed apps.
    pub app_feeds: bool,
    /// Apple's public App Store lookup for apps with an App Store receipt.
    pub app_store: bool,
    /// Homebrew's public cask catalog (one file, downloaded whole), for apps
    /// that declare no feed. Nothing about installed apps is sent.
    pub app_catalog: bool,
    /// npm, PyPI, crates.io and toolchain servers for developer packages.
    pub dev_registries: bool,
}

impl Default for OnlineChecks {
    fn default() -> Self {
        Self {
            app_feeds: true,
            app_store: true,
            app_catalog: true,
            dev_registries: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub online: OnlineChecks,
    /// The one-time notice about online checks has been dismissed.
    pub online_notice_seen: bool,
    /// Apps the person linked to a GitHub repository: lowercased bundle
    /// identifier → `owner/repo`. Checked with the app-feed switch.
    pub github_repos: BTreeMap<String, String>,
}

/// `<data dir>/UpdateDeck/settings.json` (or under `UPDATEDECK_DATA_DIR`).
pub fn default_path() -> Option<PathBuf> {
    crate::cache::default_path().and_then(|p| p.parent().map(|d| d.join("settings.json")))
}

pub fn load(path: &Path) -> Settings {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_files() {
        assert!(Settings::default().online.app_feeds);
        let s: Settings = serde_json::from_str(r#"{"online":{"app_store":false}}"#).unwrap();
        assert!(s.online.app_feeds && !s.online.app_store && s.online.dev_registries);
        assert!(!s.online_notice_seen);
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("updatedeck-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.online.dev_registries = false;
        s.online_notice_seen = true;
        s.github_repos.insert("io.example.app".into(), "example/app".into());
        save(&path, &s).unwrap();
        assert_eq!(load(&path), s);
        assert_eq!(load(&dir.join("missing.json")), Settings::default());
        let _ = std::fs::remove_dir_all(dir);
    }
}
