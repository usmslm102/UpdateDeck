//! Coverage matrix: what each adapter can do. Shown in the app and the README.
//! An app can be detectable even when no trustworthy update feed exists.

use crate::model::SourceId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Yes,
    Partial,
    No,
    Planned,
}

impl Support {
    pub fn label(self) -> &'static str {
        match self {
            Support::Yes => "Yes",
            Support::Partial => "Partial",
            Support::No => "No",
            Support::Planned => "Planned",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Coverage {
    pub source: SourceId,
    pub platform: &'static str,
    pub detect: Support,
    pub check: Support,
    pub guide: Support,
    /// Apply = install updates. Always `No` in v0.1 (read-only).
    pub apply: Support,
    pub implemented: bool,
    pub note: &'static str,
}

use Support::*;

pub const MATRIX: &[Coverage] = &[
    Coverage {
        source: SourceId::WinGet,
        platform: "Windows",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`winget list`: installed packages WinGet can correlate, with available versions. Version \"Unknown\" can't be compared.",
    },
    Coverage {
        source: SourceId::WindowsInstalledApps,
        platform: "Windows",
        detect: Yes,
        check: No,
        guide: Partial,
        apply: No,
        implemented: true,
        note: "Uninstall registry keys (HKLM 64/32-bit, HKCU). Inventory only; matched to WinGet by exact registry name and version.",
    },
    Coverage {
        source: SourceId::Homebrew,
        platform: "macOS",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`brew info --json=v2 --installed`: formulae and casks. Auto-updating casks are compared against the app bundle's real version.",
    },
    Coverage {
        source: SourceId::MacAppBundles,
        platform: "macOS",
        detect: Yes,
        check: No,
        guide: Partial,
        apply: No,
        implemented: true,
        note: "Info.plist of apps in /Applications and ~/Applications. Detects Mac App Store receipts and Sparkle updaters for guidance.",
    },
    Coverage {
        source: SourceId::Apt,
        platform: "Ubuntu",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`apt list --installed` and `--upgradable` against local package lists. Security = candidate published in the <release>-security pocket.",
    },
    Coverage {
        source: SourceId::MicrosoftStore,
        platform: "Windows",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Scoop,
        platform: "Windows",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Chocolatey,
        platform: "Windows",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::MacAppStore,
        platform: "macOS",
        detect: Partial,
        check: Planned,
        guide: Yes,
        apply: No,
        implemented: false,
        note: "Receipts are detected today by the Applications-folder adapter; update checks are planned.",
    },
    Coverage {
        source: SourceId::MacPorts,
        platform: "macOS",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Flatpak,
        platform: "Linux",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Snap,
        platform: "Linux",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Dnf,
        platform: "Fedora/RHEL",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::Pacman,
        platform: "Arch",
        detect: Planned,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "",
    },
    Coverage {
        source: SourceId::AppImage,
        platform: "Linux",
        detect: Planned,
        check: No,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "Most AppImages carry no trustworthy update feed; detection only.",
    },
    Coverage {
        source: SourceId::VendorFeeds,
        platform: "All",
        detect: No,
        check: Planned,
        guide: Planned,
        apply: No,
        implemented: false,
        note: "Official vendor feeds (e.g. Sparkle appcasts) for apps no package manager tracks.",
    },
];
