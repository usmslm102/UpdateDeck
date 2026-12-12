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
        source: SourceId::VendorFeeds,
        platform: "macOS",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "Online. Feeds the app declares itself: Sparkle appcasts (`SUFeedURL`, compared on the build number like Sparkle does) and Electron `app-update.yml` (GitHub releases or the vendor's server). Never downloads installers.",
    },
    Coverage {
        source: SourceId::MacAppStore,
        platform: "macOS",
        detect: Yes,
        check: Partial,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "Online. Apple's public lookup by bundle id for apps with an App Store receipt. Only Mac listings are compared; a shared iPhone/Mac listing is shown but not trusted.",
    },
    Coverage {
        source: SourceId::HomebrewCatalog,
        platform: "macOS",
        detect: No,
        check: Partial,
        guide: Partial,
        apply: No,
        implemented: true,
        note: "Online. Homebrew's public catalog of ~8,000 Mac apps, downloaded as one file and matched locally to apps Homebrew didn't install: same app name and same bundle identifier, or no match. The app's own feed or store outranks it.",
    },
    Coverage {
        source: SourceId::GitHubReleases,
        platform: "macOS",
        detect: No,
        check: Partial,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "Online. For an app you link to its GitHub repository (UpdateDeck suggests one when the app names it), or a popular app on the built-in list that has no feed of its own, compares the newest published release with the installed version. Tags that name another product are not trusted.",
    },
    Coverage {
        source: SourceId::NpmGlobal,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Partial,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "Lists global packages for each Node installation. Checks each package individually only when its download URL and registry settings confirm public npm.",
    },
    Coverage {
        source: SourceId::PnpmGlobal,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Partial,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "Lists global pnpm packages. Checks each package individually only when its download URL and registry settings confirm public npm.",
    },
    Coverage {
        source: SourceId::BunGlobal,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Partial,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "With your permission, checks individual packages on public npm when the Bun manifest, text lockfile and installed package agree and no custom registry applies.",
    },
    Coverage {
        source: SourceId::CargoInstall,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`~/.cargo/.crates2.json`, compared with the crates.io index (yanked and pre-release versions skipped). Git and path installs can't be checked.",
    },
    Coverage {
        source: SourceId::Rustup,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`rustup check`: channel toolchains and rustup itself.",
    },
    Coverage {
        source: SourceId::UvTools,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "uv tool receipts, compared with PyPI. Tools installed from git, a URL or a path can't be checked.",
    },
    Coverage {
        source: SourceId::Pipx,
        platform: "macOS, Linux, Windows",
        detect: Yes,
        check: Yes,
        guide: Yes,
        apply: No,
        implemented: true,
        note: "`pipx list --json`, compared with PyPI.",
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
];

#[cfg(test)]
mod tests {
    #[test]
    fn every_checking_source_is_listed_once() {
        use crate::model::SourceId;
        let all = [
            SourceId::WinGet,
            SourceId::Homebrew,
            SourceId::Apt,
            SourceId::VendorFeeds,
            SourceId::MacAppStore,
            SourceId::HomebrewCatalog,
            SourceId::GitHubReleases,
            SourceId::NpmGlobal,
            SourceId::PnpmGlobal,
            SourceId::BunGlobal,
            SourceId::CargoInstall,
            SourceId::Rustup,
            SourceId::UvTools,
            SourceId::Pipx,
        ];
        for s in all {
            assert!(s.checks_updates());
            assert_eq!(super::MATRIX.iter().filter(|c| c.source == s).count(), 1, "{s:?}");
        }
    }
}
