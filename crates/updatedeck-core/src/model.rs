//! Data produced by a scan.
//!
//! Three levels of evidence are kept apart on purpose:
//!
//! * **Detected**: the app or package exists on this machine
//!   ([`Observation`] from an inventory source, [`CheckResult::NotChecked`]).
//! * **Matched**: an update source knows this app (an observation with a check
//!   result), but the check could not prove anything (failed, unknown, stale).
//! * **Verified**: the update source answered for this exact installed version
//!   with fresh data: an update is available, or the app is current.
//!
//! Only a verified, fresh answer can make an app "Up to date".

use serde::{Deserialize, Serialize};

/// Seconds since the Unix epoch.
pub type UnixTime = u64;

pub fn now_unix() -> UnixTime {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every adapter UpdateDeck knows about, including the roadmap ones that are
/// only listed in the coverage matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SourceId {
    /// WinGet (Windows Package Manager): checks updates.
    WinGet,
    /// Windows "Installed apps" (Uninstall registry keys): inventory only.
    WindowsInstalledApps,
    /// Homebrew formulae and casks: checks updates.
    Homebrew,
    /// macOS app bundles in /Applications and ~/Applications: inventory only.
    MacAppBundles,
    /// APT/dpkg on Ubuntu: inventory and update check.
    Apt,
    /// Update feeds that apps declare themselves (Sparkle appcasts, Electron
    /// `app-update.yml`): checks updates online.
    VendorFeeds,
    /// Mac App Store listing for apps with an App Store receipt.
    MacAppStore,
    /// Homebrew's public cask catalog, matched to app bundles that Homebrew
    /// did not install (by app name *and* bundle identifier).
    HomebrewCatalog,
    /// Releases of a GitHub repository the person linked to an app.
    GitHubReleases,
    /// Developer packages.
    NpmGlobal,
    PnpmGlobal,
    BunGlobal,
    CargoInstall,
    Rustup,
    UvTools,
    Pipx,
    // Roadmap adapters (coverage matrix only for now).
    MicrosoftStore,
    Scoop,
    Chocolatey,
    MacPorts,
    Flatpak,
    Snap,
    Dnf,
    Pacman,
    AppImage,
}

impl SourceId {
    pub fn label(self) -> &'static str {
        match self {
            SourceId::WinGet => "WinGet",
            SourceId::WindowsInstalledApps => "Windows installed apps",
            SourceId::Homebrew => "Homebrew",
            SourceId::MacAppBundles => "Applications folder",
            SourceId::Apt => "APT (Ubuntu)",
            SourceId::MicrosoftStore => "Microsoft Store",
            SourceId::Scoop => "Scoop",
            SourceId::Chocolatey => "Chocolatey",
            SourceId::MacAppStore => "Mac App Store",
            SourceId::NpmGlobal => "npm (global)",
            SourceId::PnpmGlobal => "pnpm (global)",
            SourceId::BunGlobal => "Bun (global)",
            SourceId::CargoInstall => "cargo install",
            SourceId::Rustup => "rustup",
            SourceId::UvTools => "uv tools",
            SourceId::Pipx => "pipx",
            SourceId::MacPorts => "MacPorts",
            SourceId::Flatpak => "Flatpak",
            SourceId::Snap => "Snap",
            SourceId::Dnf => "DNF",
            SourceId::Pacman => "Pacman",
            SourceId::AppImage => "AppImage",
            SourceId::VendorFeeds => "App update feeds",
            SourceId::HomebrewCatalog => "Homebrew catalog",
            SourceId::GitHubReleases => "GitHub releases",
        }
    }

    /// Whether this source can say "an update is available" (as opposed to
    /// only listing what is installed).
    pub fn checks_updates(self) -> bool {
        matches!(
            self,
            SourceId::WinGet
                | SourceId::Homebrew
                | SourceId::Apt
                | SourceId::VendorFeeds
                | SourceId::MacAppStore
                | SourceId::HomebrewCatalog
                | SourceId::GitHubReleases
                | SourceId::NpmGlobal
                | SourceId::PnpmGlobal
                | SourceId::BunGlobal
                | SourceId::CargoInstall
                | SourceId::Rustup
                | SourceId::UvTools
                | SourceId::Pipx
        )
    }

    /// Which dashboard areas this source can produce rows for. A row only
    /// waits ("Checking…") for pending sources that cover its area.
    pub fn areas(self) -> &'static [Area] {
        match self {
            SourceId::Homebrew => &[Area::Apps, Area::Developer],
            SourceId::NpmGlobal
            | SourceId::PnpmGlobal
            | SourceId::BunGlobal
            | SourceId::CargoInstall
            | SourceId::Rustup
            | SourceId::UvTools
            | SourceId::Pipx => &[Area::Developer],
            _ => &[Area::Apps],
        }
    }

    /// How much a verdict from this source counts when several sources
    /// checked the same app. Lower wins. An app's own feed, its store or the
    /// package manager that installed it outrank a third-party catalog.
    pub fn authority(self) -> u8 {
        match self {
            SourceId::HomebrewCatalog => 1,
            _ => 0,
        }
    }

    /// Whether checking this source contacts the network directly (vendor
    /// feeds, store lookups, package registries). Shown in Settings.
    pub fn uses_network(self) -> bool {
        matches!(
            self,
            SourceId::VendorFeeds
                | SourceId::MacAppStore
                | SourceId::HomebrewCatalog
                | SourceId::GitHubReleases
                | SourceId::WinGet
                | SourceId::NpmGlobal
                | SourceId::PnpmGlobal
                | SourceId::BunGlobal
                | SourceId::CargoInstall
                | SourceId::Rustup
                | SourceId::UvTools
                | SourceId::Pipx
        )
    }
}

/// Top-level split of the dashboard: apps people use, and developer packages
/// (package-manager formulae, global npm packages, cargo installs, toolchains…).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Area {
    #[default]
    Apps,
    Developer,
}

impl Area {
    pub const ALL: [Area; 2] = [Area::Apps, Area::Developer];
    pub fn label(self) -> &'static str {
        match self {
            Area::Apps => "Apps",
            Area::Developer => "Developer",
        }
    }
}

/// How two version strings from this source must be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VersionScheme {
    /// Dotted numbers with optional pre-release words (most apps).
    #[default]
    Generic,
    /// dpkg rules: epoch, upstream, revision, `~` sorts before everything.
    Debian,
    /// Homebrew formula `pkg_version`: version plus optional `_N` revision.
    HomebrewFormula,
    /// Homebrew cask: `version,build` with an optional `:` extra; `latest`
    /// means unversioned.
    HomebrewCask,
    /// WinGet: generic, but `Unknown` and `< x` ranges are not comparable.
    WinGet,
    /// Semantic Versioning 2.0 (npm, Cargo): pre-releases per the spec,
    /// build metadata ignored. Anything that isn't SemVer can't be compared.
    SemVer,
    /// Python's PEP 440 (`1.0.dev1 < 1.0a1 < 1.0rc1 < 1.0 < 1.0.post1`).
    /// Anything that isn't PEP 440 can't be compared.
    Pep440,
}

/// A stable fact that identifies the same installed thing across sources.
/// Two observations from different sources that share one of these are the
/// same app ("confirmed match"). Similar-looking names are never a key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IdentityKey {
    /// Absolute path of an app bundle or install directory, normalized.
    InstallPath(String),
    /// macOS CFBundleIdentifier.
    BundleId(String),
    /// Windows Uninstall registry key name (ARP product code).
    ArpKey(String),
    /// Exact DisplayName + DisplayVersion of a Windows Installed-apps entry.
    /// WinGet builds its installed list from these same entries, so an exact
    /// pair is the same record, not a lookalike.
    ArpNameVersion(String, String),
    /// dpkg package name with architecture.
    DpkgPackage(String),
}

/// Where the installed copy came from, when there is proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provenance {
    /// Installed and tracked by the package manager that checked it.
    PackageManager(SourceId),
    /// The bundle carries a Mac App Store receipt.
    MacAppStoreReceipt,
    /// The app embeds a self-updater (Sparkle feed, Squirrel, etc.).
    BuiltInUpdater(String),
    /// A package with no repository behind it (e.g. a locally installed .deb).
    LocalPackage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub label: String,
    pub url: String,
}

impl Link {
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }

    /// Whether the link may be handed to the operating system to open.
    ///
    /// Links come from untrusted data (an app's Info.plist, feeds, catalogs,
    /// a cache file), and the OS hands custom schemes and `file:` URLs to
    /// whatever program registered them. So only plain `https://` links
    /// with a host and no credentials open, plus the fixed system pages
    /// UpdateDeck itself points to.
    pub fn is_safe_to_open(&self) -> bool {
        is_safe_url(&self.url)
    }
}

/// Whether `s` can stand in a suggested shell command as one plain word:
/// letters, digits and `. _ + @ / : -`, not starting with `-` (which would
/// read as an option). Package names, ids and versions from package
/// managers and catalogs pass; spaces, quotes, `$`, `;`, `|`, `&`, `~`,
/// globs and line breaks don't, in any shell.
pub fn is_shell_safe_word(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '@' | '/' | ':' | '-'))
}

/// System pages UpdateDeck links to (store and OS update screens).
pub const SYSTEM_LINKS: [&str; 4] = [
    "macappstore://showUpdatesPage",
    "x-apple.systempreferences:com.apple.Software-Update-Settings.extension",
    "ms-windows-store://downloadsandupdates",
    "ms-settings:windowsupdate",
];

/// See [`Link::is_safe_to_open`].
pub fn is_safe_url(url: &str) -> bool {
    if SYSTEM_LINKS.contains(&url) {
        return true;
    }
    if url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return false;
    }
    let Some(rest) = url.get(..8).filter(|p| p.eq_ignore_ascii_case("https://")).map(|_| &url[8..]) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            authority
        }
    });
    !host.is_empty() && !authority.contains('@') && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

/// Why an update is security-related. Only set from a trusted source that
/// matched the installed version and its update channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityEvidence {
    /// Plain-language reason, e.g. "Published in Ubuntu's noble-security pocket".
    pub reason: String,
    pub advisories: Vec<Link>,
}

/// What an update source said about one installed item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckResult {
    /// Inventory only; no update source looked at it.
    NotChecked,
    /// The source's newest version for this channel is the installed one.
    Current { available: Option<String> },
    /// The source has a newer version for this channel.
    Outdated {
        available: String,
        security: Option<SecurityEvidence>,
    },
    /// The source knows the item but cannot compare (e.g. "Unknown" version,
    /// unversioned cask, package not in any configured repository).
    Unknown { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionKind {
    /// Nothing to do.
    None,
    /// Use the package manager that owns the app.
    PackageManager,
    /// The app updates itself.
    BuiltInUpdater,
    /// The OS or store updater (Software Updater, App Store, Microsoft Store).
    OfficialUpdater,
    /// Visit the vendor; UpdateDeck has nothing verified.
    Manual,
    /// Fix the scan first (install or refresh a tool).
    FixScan,
}

/// The one plain-language next step for an app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextAction {
    pub kind: ActionKind,
    /// Short sentence for the table, e.g. "Update with Homebrew".
    pub label: String,
    /// Exact command to copy, when there is one. Never run by UpdateDeck.
    pub command: Option<String>,
    /// Official page or URL scheme that opens the right updater.
    pub url: Option<Link>,
}

impl NextAction {
    pub fn none() -> Self {
        Self {
            kind: ActionKind::None,
            label: "No action needed".into(),
            command: None,
            url: None,
        }
    }
    pub fn new(kind: ActionKind, label: impl Into<String>) -> Self {
        Self {
            kind,
            label: label.into(),
            command: None,
            url: None,
        }
    }
    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }
    /// [`NextAction::command`], but only when every value pasted into it
    /// (`words`: package names, ids, versions) is a plain word. Otherwise the
    /// step has no command to copy, rather than one that does something else.
    pub fn safe_command(self, words: &[&str], command: impl Into<String>) -> Self {
        if words.iter().all(|w| is_shell_safe_word(w)) {
            self.command(command)
        } else {
            self
        }
    }
    pub fn url(mut self, link: Link) -> Self {
        self.url = Some(link);
        self
    }
}

/// One installed item as one source saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub source: SourceId,
    /// Identifier inside that source: brew token, WinGet Id, registry key,
    /// bundle path, dpkg `name:arch`.
    pub native_id: String,
    pub name: String,
    pub installed_version: Option<String>,
    pub version_scheme: VersionScheme,
    pub check: CheckResult,
    pub identity: Vec<IdentityKey>,
    pub provenance: Option<Provenance>,
    /// The source's recommended next step if this observation decides the row.
    pub action: Option<NextAction>,
    pub links: Vec<Link>,
    pub notes: Vec<String>,
    pub publisher: Option<String>,
    pub location: Option<String>,
    /// Kind label for display ("Formula", "Cask", "App bundle", "Package").
    pub kind: String,
    /// Apps or developer packages.
    #[serde(default)]
    pub area: Area,
    /// Third-party knowledge (a built-in list) rather than the app's own
    /// record: ranks like a catalog when sources disagree.
    #[serde(default)]
    pub secondary: bool,
    /// The app follows a release channel only its own updater knows (a beta
    /// channel, a pre-release build). Catalogs and lists of stable releases
    /// can't answer for it, so they never decide its row.
    #[serde(default)]
    pub own_channel_only: bool,
}

impl Observation {
    pub fn new(source: SourceId, native_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            source,
            native_id: native_id.into(),
            name: name.into(),
            installed_version: None,
            version_scheme: VersionScheme::Generic,
            check: CheckResult::NotChecked,
            identity: Vec::new(),
            provenance: None,
            action: None,
            links: Vec::new(),
            notes: Vec::new(),
            publisher: None,
            location: None,
            kind: String::new(),
            area: source.areas()[0],
            secondary: false,
            own_channel_only: false,
        }
    }
}

/// How old the source's catalog is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Freshness {
    /// Catalog refreshed at this time (or the source refreshes on every query).
    Fresh { refreshed_at: Option<UnixTime> },
    /// Catalog older than the staleness limit; "current" answers can't be trusted.
    Stale { refreshed_at: UnixTime, refresh_hint: String },
    /// Not applicable (inventory sources).
    NotApplicable,
}

/// Outcome of running one adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceStatus {
    Ok,
    /// The tool is not installed or this source does not apply here.
    Unavailable {
        reason: String,
    },
    Failed {
        reason: String,
    },
    TimedOut {
        after_secs: u64,
    },
    Cancelled,
}

impl SourceStatus {
    pub fn is_ok(&self) -> bool {
        matches!(self, SourceStatus::Ok)
    }
    pub fn describe(&self) -> String {
        match self {
            SourceStatus::Ok => "Finished".into(),
            SourceStatus::Unavailable { reason } => format!("Not available: {reason}"),
            SourceStatus::Failed { reason } => format!("Failed: {reason}"),
            SourceStatus::TimedOut { after_secs } => format!("Timed out after {after_secs} s"),
            SourceStatus::Cancelled => "Cancelled".into(),
        }
    }
}

/// What an adapter returns on success.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceOutput {
    pub observations: Vec<Observation>,
    pub freshness: Option<Freshness>,
    pub tool_version: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReport {
    pub source: SourceId,
    pub status: SourceStatus,
    pub observations: Vec<Observation>,
    pub freshness: Freshness,
    pub tool_version: Option<String>,
    pub notes: Vec<String>,
    pub started_at: UnixTime,
    pub duration_ms: u64,
}

impl SourceReport {
    pub fn failed(source: SourceId, status: SourceStatus, started_at: UnixTime, duration_ms: u64) -> Self {
        Self {
            source,
            status,
            observations: Vec::new(),
            freshness: Freshness::NotApplicable,
            tool_version: None,
            notes: Vec::new(),
            started_at,
            duration_ms,
        }
    }
}

/// Dashboard group. Ordered as shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Group {
    Security,
    Other,
    UpToDate,
    CouldntCheck,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Security, Group::Other, Group::UpToDate, Group::CouldntCheck];
    pub fn label(self) -> &'static str {
        match self {
            Group::Security => "Security updates",
            Group::Other => "Other updates",
            Group::UpToDate => "Up to date",
            Group::CouldntCheck => "Couldn't check",
        }
    }
}

/// How much UpdateDeck knows about a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Evidence {
    /// Found on this machine; no update source knows it.
    Detected,
    /// An update source knows it, but could not give a trustworthy answer.
    Matched,
    /// The update source answered for this installed version with fresh data.
    Verified,
}

impl Evidence {
    pub fn label(self) -> &'static str {
        match self {
            Evidence::Detected => "Detected",
            Evidence::Matched => "Matched to an update source",
            Evidence::Verified => "Verified by update source",
        }
    }
}

/// Row status. Always shown as text, never only as a color.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RowStatus {
    SecurityUpdate,
    UpdateAvailable,
    UpToDate,
    CouldntCheck {
        reason: String,
    },
    /// A source that might know this app is still running.
    Checking,
}

impl RowStatus {
    pub fn group(&self) -> Group {
        match self {
            RowStatus::SecurityUpdate => Group::Security,
            RowStatus::UpdateAvailable => Group::Other,
            RowStatus::UpToDate => Group::UpToDate,
            RowStatus::CouldntCheck { .. } | RowStatus::Checking => Group::CouldntCheck,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            RowStatus::SecurityUpdate => "Security update",
            RowStatus::UpdateAvailable => "Update available",
            RowStatus::UpToDate => "Up to date",
            RowStatus::CouldntCheck { .. } => "Couldn't check",
            RowStatus::Checking => "Checking…",
        }
    }
}

/// One line of the dashboard: one app, after matching and deduplication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRow {
    /// Stable identity across scans (derived from the deciding observation).
    pub key: String,
    pub name: String,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    /// Update source that checked it, if any.
    pub source: Option<SourceId>,
    pub source_package_id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub area: Area,
    pub status: RowStatus,
    pub evidence: Evidence,
    pub action: NextAction,
    pub security: Option<SecurityEvidence>,
    pub links: Vec<Link>,
    /// Every source that saw this app, with its native id.
    pub seen_by: Vec<(SourceId, String)>,
    pub provenance: Option<Provenance>,
    /// Why observations were merged, or why they were kept apart.
    pub match_note: Option<String>,
    /// Other rows with a similar name that were *not* merged.
    pub similar_names: Vec<String>,
    pub notes: Vec<String>,
    pub publisher: Option<String>,
    pub location: Option<String>,
    pub checked_at: UnixTime,
}

impl AppRow {
    pub fn group(&self) -> Group {
        self.status.group()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_sources() {
        // WinGet refreshes its catalogs from the network when listing.
        assert!(SourceId::WinGet.uses_network());
        assert!(SourceId::HomebrewCatalog.uses_network() && SourceId::Pipx.uses_network());
        assert!(!SourceId::Homebrew.uses_network() && !SourceId::MacAppBundles.uses_network());
    }

    #[test]
    fn shell_words() {
        for ok in [
            "libssl3t64:amd64",
            "g++",
            "@scope/cli",
            "user/tap/tool",
            "Mozilla.Firefox",
            "1.80.0",
            "node@22",
        ] {
            assert!(is_shell_safe_word(ok), "{ok}");
        }
        for bad in [
            "", "-rf", "a b", "a;b", "$(x)", "`x`", "a|b", "a&&b", "~", "*", "a\nb", "'a'", "a>b",
        ] {
            assert!(!is_shell_safe_word(bad), "{bad:?}");
        }
        let a = NextAction::new(ActionKind::PackageManager, "x").safe_command(&["ok", "x;y"], "tool ok x;y");
        assert_eq!(a.command, None);
    }

    #[test]
    fn only_https_and_fixed_system_links_open() {
        for ok in [
            "https://example.com",
            "https://example.com:8443/a?b=c#d",
            "HTTPS://Example.com/x",
            "macappstore://showUpdatesPage",
        ] {
            assert!(is_safe_url(ok), "{ok}");
        }
        for bad in [
            "http://example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-apple.systempreferences:com.apple.preference.security",
            "macappstore://showUpdatesPage?x",
            "someapp://do-something",
            "https://",
            "https://user:pass@example.com/",
            "https://example.com/a b",
            "https://exa_mple.com/",
            "https://example.com\\@evil.com",
            "https:/example.com",
        ] {
            assert!(!is_safe_url(bad), "{bad}");
        }
    }
}
