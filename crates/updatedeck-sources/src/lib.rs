//! Source adapters. Each adapter has two halves:
//!
//! * a pure parser (`parse_*`) that turns a tool's structured output into
//!   [`Observation`]s; these are covered by fixture tests on every platform;
//! * a thin runner that invokes the tool with [`updatedeck_core::process::Cmd`]
//!   (deadline + cancellation) and reports freshness.
//!
//! Adapters never install, upgrade or modify anything, and never need
//! administrator rights.

use std::sync::Arc;

use updatedeck_core::engine::SourceAdapter;
#[allow(unused_imports)]
use updatedeck_core::model::{Observation, SourceId};
use updatedeck_core::settings::Settings;

pub mod apt;
pub mod catalog;
pub mod feeds;
pub mod github;
pub mod homebrew;
pub mod mac_apps;
pub mod mas;
pub mod net;
pub mod node;
pub mod python;
pub mod rust;
pub mod self_update;
pub mod util;
pub mod windows_apps;
pub mod winget;

/// The adapters for the platform this binary was built for. Online checks
/// follow `settings`: an adapter whose network check is turned off still
/// lists what is installed and says why it couldn't check.
pub fn default_adapters(settings: &Settings) -> Vec<Arc<dyn SourceAdapter>> {
    let online = settings.online;
    let mut v: Vec<Arc<dyn SourceAdapter>> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        v.push(Arc::new(homebrew::Homebrew::default()));
        v.push(Arc::new(mac_apps::MacApps::default()));
        v.push(Arc::new(feeds::AppFeeds::new(online.app_feeds)));
        v.push(Arc::new(mas::MacAppStore::new(online.app_store)));
        v.push(Arc::new(catalog::HomebrewCatalog::new(online.app_catalog)));
        v.push(Arc::new(github::GitHubReleases {
            enabled: online.app_feeds,
            repos: settings.github_repos.clone(),
            roots: Vec::new(),
        }));
    }
    #[cfg(windows)]
    {
        v.push(Arc::new(winget::WinGet { online: online.winget }));
        v.push(Arc::new(windows_apps::WindowsApps));
    }
    #[cfg(target_os = "linux")]
    {
        v.push(Arc::new(apt::Apt));
    }
    // Developer packages: every platform.
    let dev = online.dev_registries;
    v.push(Arc::new(node::NpmGlobal { online: dev }));
    v.push(Arc::new(node::PnpmGlobal { online: dev }));
    let names = dev && online.package_names;
    v.push(Arc::new(node::BunGlobal {
        online: dev,
        send_names: names,
    }));
    v.push(Arc::new(rust::CargoInstall { online: dev }));
    v.push(Arc::new(rust::Rustup { online: dev }));
    v.push(Arc::new(python::UvTools {
        online: dev,
        send_names: names,
    }));
    v.push(Arc::new(python::Pipx {
        online: dev,
        send_names: names,
    }));
    v
}

/// Update-checking source ids among the given adapters.
pub fn checking_sources(adapters: &[Arc<dyn SourceAdapter>]) -> Vec<SourceId> {
    adapters.iter().map(|a| a.id()).filter(|s| s.checks_updates()).collect()
}
