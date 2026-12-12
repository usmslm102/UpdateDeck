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

pub mod apt;
pub mod homebrew;
pub mod mac_apps;
pub mod util;
pub mod windows_apps;
pub mod winget;

/// The adapters for the platform this binary was built for.
pub fn default_adapters() -> Vec<Arc<dyn SourceAdapter>> {
    let mut v: Vec<Arc<dyn SourceAdapter>> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        v.push(Arc::new(homebrew::Homebrew::default()));
        v.push(Arc::new(mac_apps::MacApps::default()));
    }
    #[cfg(windows)]
    {
        v.push(Arc::new(winget::WinGet::default()));
        v.push(Arc::new(windows_apps::WindowsApps));
    }
    #[cfg(target_os = "linux")]
    {
        v.push(Arc::new(apt::Apt::default()));
    }
    v
}

/// Update-checking source ids among the given adapters.
pub fn checking_sources(adapters: &[Arc<dyn SourceAdapter>]) -> Vec<SourceId> {
    adapters.iter().map(|a| a.id()).filter(|s| s.checks_updates()).collect()
}
