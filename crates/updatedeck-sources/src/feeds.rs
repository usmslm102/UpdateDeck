//! App update feeds: the feeds installed apps declare themselves.
//!
//! * **Sparkle** (`SUFeedURL` in Info.plist): the appcast the app's own
//!   updater reads. Compared the way Sparkle does: the newest item on the
//!   default channel that supports this macOS version, by `sparkle:version`
//!   (the build number, `CFBundleVersion`), not the marketing version.
//! * **Electron** (`Contents/Resources/app-update.yml`, written by
//!   electron-builder): the `latest-mac.yml` file the app's updater reads, on
//!   GitHub releases or the vendor's own server.
//!
//! Only metadata is fetched (see [`crate::net`]); installers are never
//! downloaded. An app with no feed is left to the Applications-folder
//! inventory ("Couldn't check").

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::version;

use crate::mac_apps::{BundleInfo, default_roots, list_bundles, read_bundle};
use crate::net::{Http, MAX_BODY, NetError};
use crate::util::{normalize_path, same_magnitude};

const SPARKLE_NS: &str = "http://www.andymatuschak.org/xml-namespaces/sparkle";

// ---------------------------------------------------------------- Sparkle

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppcastItem {
    pub title: Option<String>,
    /// `sparkle:version`: the build number Sparkle compares.
    pub version: String,
    /// `sparkle:shortVersionString`: the version people see.
    pub short_version: Option<String>,
    /// Non-default channel (e.g. "beta"); `None` = default channel.
    pub channel: Option<String>,
    pub minimum_os: Option<String>,
    pub maximum_os: Option<String>,
    pub release_notes: Option<String>,
    pub critical: bool,
    pub pub_date: Option<String>,
}

impl AppcastItem {
    pub fn display_version(&self) -> &str {
        self.short_version.as_deref().unwrap_or(&self.version)
    }
}

/// Parse a Sparkle appcast (RSS). Items without a version are skipped, as are
/// delta updates and items for another OS (`sparkle:os`).
pub fn parse_appcast(xml: &str) -> Result<Vec<AppcastItem>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("the feed isn't valid XML ({e})"))?;
    let mut items = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let mut it = AppcastItem::default();
        let mut version = None;
        let mut skip = false;
        for child in item.children().filter(|c| c.is_element()) {
            let text = || child.text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
            let tag = child.tag_name();
            if tag.namespace() == Some(SPARKLE_NS) {
                match tag.name() {
                    "version" => version = text(),
                    "shortVersionString" => it.short_version = text(),
                    "channel" => it.channel = text(),
                    "minimumSystemVersion" => it.minimum_os = text(),
                    "maximumSystemVersion" => it.maximum_os = text(),
                    "releaseNotesLink" | "fullReleaseNotesLink" => {
                        let lang = child.attribute(("http://www.w3.org/XML/1998/namespace", "lang"));
                        if it.release_notes.is_none() || lang.is_none_or(|l| l.starts_with("en")) {
                            it.release_notes = text().or(it.release_notes.take());
                        }
                    }
                    "criticalUpdate" => it.critical = true,
                    _ => {}
                }
            } else {
                match tag.name() {
                    "title" => it.title = text(),
                    "pubDate" => it.pub_date = text(),
                    "enclosure" => {
                        if let Some(os) = child.attribute((SPARKLE_NS, "os"))
                            && !os.eq_ignore_ascii_case("macos")
                        {
                            skip = true;
                        }
                        if version.is_none() {
                            version = child.attribute((SPARKLE_NS, "version")).map(|v| v.trim().to_string());
                        }
                        if it.short_version.is_none() {
                            it.short_version = child
                                .attribute((SPARKLE_NS, "shortVersionString"))
                                .map(|v| v.trim().to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        if skip {
            continue;
        }
        if let Some(v) = version.filter(|v| !v.is_empty()) {
            it.version = v;
            items.push(it);
        }
    }
    Ok(items)
}

/// The update Sparkle would offer: newest default-channel item this macOS
/// version can run. Items aren't always listed newest-first.
pub fn best_item<'a>(items: &'a [AppcastItem], os_version: Option<&str>) -> Option<&'a AppcastItem> {
    let fits = |it: &&AppcastItem| {
        let Some(os) = os_version else { return true };
        let min_ok = it
            .minimum_os
            .as_deref()
            .is_none_or(|m| version::compare(VersionScheme::Generic, os, m) != Some(Ordering::Less));
        let max_ok = it
            .maximum_os
            .as_deref()
            .is_none_or(|m| version::compare(VersionScheme::Generic, os, m) != Some(Ordering::Greater));
        min_ok && max_ok
    };
    items
        .iter()
        .filter(|it| it.channel.is_none())
        .filter(fits)
        .max_by(|a, b| version::compare(VersionScheme::Generic, &a.version, &b.version).unwrap_or(Ordering::Equal))
}

/// Result of checking one app against its feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedVerdict {
    pub check: CheckResult,
    pub notes: Vec<String>,
    pub links: Vec<Link>,
}

/// Compare an installed bundle with a parsed appcast.
pub fn sparkle_verdict(info: &BundleInfo, items: &[AppcastItem], os_version: Option<&str>) -> FeedVerdict {
    let mut notes = Vec::new();
    let mut links = Vec::new();
    let Some(best) = best_item(items, os_version) else {
        let reason = if items.is_empty() {
            "The app's update feed lists no versions.".to_string()
        } else {
            "The app's update feed has no release for this macOS version on the default channel.".to_string()
        };
        return FeedVerdict {
            check: CheckResult::Unknown { reason },
            notes,
            links,
        };
    };
    if let Some(rn) = &best.release_notes
        && rn.starts_with("https://")
    {
        links.push(Link::new("Release notes", rn.clone()));
    }
    // Sparkle compares CFBundleVersion with sparkle:version.
    let installed_build = info.build_version.as_deref().or(info.short_version.as_deref());
    let Some(installed) = installed_build else {
        return FeedVerdict {
            check: CheckResult::Unknown {
                reason: "The installed app doesn't report a version.".into(),
            },
            notes,
            links,
        };
    };
    if !same_magnitude(installed, &best.version) {
        return FeedVerdict {
            check: CheckResult::Unknown {
                reason: format!(
                    "The feed's newest version ({}, build {}) is numbered differently from the installed build ({installed}), so they can't be compared reliably.",
                    best.display_version(),
                    best.version
                ),
            },
            notes,
            links,
        };
    }
    let available = best.display_version().to_string();
    let check = match version::compare(VersionScheme::Generic, installed, &best.version) {
        Some(Ordering::Less) => {
            if best.critical {
                notes.push("The developer marks this update as critical.".into());
            }
            CheckResult::Outdated {
                available,
                security: None,
            }
        }
        Some(_) => CheckResult::Current {
            available: Some(available),
        },
        None => CheckResult::Unknown {
            reason: format!("Couldn't compare build {installed} with the feed's {}.", best.version),
        },
    };
    FeedVerdict { check, notes, links }
}

// ---------------------------------------------------------------- Electron

/// Top-level `key: value` scalars of a simple YAML document (the format
/// electron-builder writes). Nested lists and maps are ignored.
pub fn yaml_scalars(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t', '-', '#']) {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        if v.is_empty() || v.starts_with('|') || v.starts_with('>') {
            continue;
        }
        let v = v
            .strip_prefix('\'')
            .and_then(|x| x.strip_suffix('\''))
            .or_else(|| v.strip_prefix('"').and_then(|x| x.strip_suffix('"')))
            .unwrap_or(v);
        out.insert(k.trim().to_string(), v.to_string());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElectronFeed {
    GitHub { owner: String, repo: String },
    Generic { url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElectronConfig {
    pub feed: Result<ElectronFeed, String>,
    pub channel: Option<String>,
}

// Only the unambiguous flat subset emitted by electron-builder. Never
// substitute public GitHub for an unknown, private or authenticated source.
fn public_github_config(text: &str) -> bool {
    let mut seen = std::collections::HashSet::new();
    for line in text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
    {
        let Some((key, raw)) = line.split_once(':') else {
            return false;
        };
        let value = raw.trim();
        if !seen.insert(key)
            || value.is_empty()
            || !value.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.'\"".contains(&c))
            || !match key {
                "provider" | "owner" | "repo" | "channel" | "releaseType" | "updaterCacheDirName" | "vPrefixedTagName" => true,
                "host" => value == "github.com",
                "private" => value == "false",
                "protocol" => value == "https",
                _ => false,
            }
        {
            return false;
        }
    }
    true
}

/// Parse `app-update.yml`.
pub fn parse_app_update_yml(text: &str) -> ElectronConfig {
    let y = yaml_scalars(text);
    let get = |k: &str| y.get(k).cloned().filter(|v| !v.is_empty());
    let provider = get("provider").unwrap_or_default();
    let feed = match provider.as_str() {
        "github" => match (get("owner"), get("repo")) {
            _ if !public_github_config(text) => {
                Err("The app’s settings don’t confirm a public GitHub feed. Use its built-in updater.".into())
            }
            (Some(owner), Some(repo))
                if crate::github::parse_repo(&format!("{owner}/{repo}")) == Some(format!("{owner}/{repo}")) =>
            {
                Ok(ElectronFeed::GitHub { owner, repo })
            }
            _ => Err("The app's GitHub update settings are incomplete.".into()),
        },
        "generic" => match get("url") {
            Some(url) => Ok(ElectronFeed::Generic { url }),
            None => Err("The app's update settings have no server address.".into()),
        },
        "" => Err("The app's update settings name no provider.".into()),
        other => Err(format!(
            "The app updates through \"{other}\", which UpdateDeck can't read yet."
        )),
    };
    ElectronConfig {
        feed,
        // `releaseType` is a publishing setting; electron-updater ignores it.
        channel: get("channel"),
    }
}

/// The update file electron-updater reads on this platform.
pub fn electron_file_name(channel: Option<&str>) -> String {
    let ch = channel.unwrap_or("latest");
    if cfg!(target_os = "windows") {
        format!("{ch}.yml")
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "aarch64") {
            format!("{ch}-linux-arm64.yml")
        } else {
            format!("{ch}-linux.yml")
        }
    } else {
        format!("{ch}-mac.yml")
    }
}

/// Where the latest release's update file lives. GitHub's `releases/latest`
/// is the newest non-prerelease, as electron-updater uses.
pub fn electron_feed_url(feed: &ElectronFeed, channel: Option<&str>) -> String {
    let file = electron_file_name(channel);
    match feed {
        ElectronFeed::GitHub { owner, repo } => {
            format!("https://github.com/{owner}/{repo}/releases/latest/download/{file}")
        }
        ElectronFeed::Generic { url } => format!("{}/{file}", url.trim_end_matches('/')),
    }
}

pub fn electron_verdict(installed: Option<&str>, latest_yml: &str) -> FeedVerdict {
    let y = yaml_scalars(latest_yml);
    let unknown = |reason: String| FeedVerdict {
        check: CheckResult::Unknown { reason },
        notes: vec![],
        links: vec![],
    };
    let Some(latest) = y.get("version").filter(|v| !v.is_empty()) else {
        return unknown("The app's update file has no version.".into());
    };
    let Some(installed) = installed else {
        return unknown("The installed app doesn't report a version.".into());
    };
    let mut notes = Vec::new();
    if let Some(date) = y.get("releaseDate") {
        notes.push(format!("Latest release published {}.", date.get(..10).unwrap_or(date)));
    }
    let check = match version::compare(VersionScheme::Generic, installed, latest) {
        Some(Ordering::Less) => CheckResult::Outdated {
            available: latest.clone(),
            security: None,
        },
        Some(_) => CheckResult::Current {
            available: Some(latest.clone()),
        },
        None => return unknown(format!("Couldn't compare {installed} with {latest}.")),
    };
    FeedVerdict {
        check,
        notes,
        links: vec![],
    }
}

// ---------------------------------------------------------------- Adapter

#[derive(Debug, Clone)]
enum FeedKind {
    Sparkle(String),
    Electron(ElectronConfig),
}

#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    info: BundleInfo,
    feed: FeedKind,
}

fn discover(roots: &[PathBuf]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for path in list_bundles(roots) {
        let Some(info) = read_bundle(&path) else { continue };
        // App Store apps update through the App Store; Apple apps with macOS.
        if info.mas_receipt || info.bundle_id.as_deref().is_some_and(|b| b.starts_with("com.apple.")) {
            continue;
        }
        let feed = if let Some(url) = info.sparkle_feed.clone() {
            FeedKind::Sparkle(url)
        } else if let Ok(text) = crate::util::read_small(&path.join("Contents/Resources/app-update.yml"), 1024 * 1024) {
            FeedKind::Electron(parse_app_update_yml(&text))
        } else {
            continue;
        };
        out.push(Candidate { path, info, feed });
    }
    out
}

fn base_observation(c: &Candidate) -> Observation {
    let path_str = c.path.to_string_lossy().to_string();
    let name = c
        .path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let mut o = Observation::new(SourceId::VendorFeeds, path_str.clone(), name);
    o.kind = "App".into();
    o.installed_version = c.info.version().map(str::to_string);
    o.location = Some(path_str.clone());
    o.identity.push(IdentityKey::InstallPath(normalize_path(&path_str)));
    if let Some(id) = &c.info.bundle_id {
        o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
    }
    // Set whether or not the feed can be read: a stable catalog must never
    // decide for an app that follows its own beta or non-default channel,
    // even when feed checks are off or the feed's provider isn't supported.
    if let FeedKind::Electron(cfg) = &c.feed {
        o.own_channel_only =
            electron_on_prerelease(c.info.short_version.as_deref()) || electron_other_channel(cfg.channel.as_deref());
    }
    o
}

/// electron-updater follows pre-releases only when the running version is
/// itself a pre-release.
fn electron_on_prerelease(installed: Option<&str>) -> bool {
    installed.is_some_and(|v| v.contains('-'))
}

/// A channel other than the default one (`latest`, or `stable`).
fn electron_other_channel(channel: Option<&str>) -> bool {
    channel.is_some_and(|ch| !matches!(ch.to_ascii_lowercase().as_str(), "latest" | "stable"))
}

fn check_candidate(c: &Candidate, http: &Http, os_version: Option<&str>) -> Observation {
    let mut o = base_observation(c);
    let app = o.name.clone();
    let updater_action = |how: &str| {
        NextAction::new(
            ActionKind::BuiltInUpdater,
            format!("Open {app} and use its {how}“Check for Updates”"),
        )
    };
    let fetch_failed = |e: NetError, what: &str| CheckResult::Unknown {
        reason: updatedeck_core::redact::text(&format!(
            "Couldn't read the app's update feed ({}): {e}.",
            updatedeck_core::redact::url(what)
        )),
    };
    match &c.feed {
        FeedKind::Sparkle(url) => {
            o.provenance = Some(Provenance::BuiltInUpdater("Sparkle".into()));
            // A feed URL with a user part or query may carry a licence key
            // or token: it isn't shown or saved.
            if !updatedeck_core::redact::url_has_secrets(url) {
                o.links.push(Link::new("Update feed (Sparkle appcast)", url.clone()));
            }
            o.notes
                .push("Checked against the update feed the app declares (Sparkle), the same feed its own updater reads.".into());
            o.check = match http.get_text(url, MAX_BODY) {
                Err(e) => fetch_failed(e, url),
                Ok(f) => match parse_appcast(&f.body) {
                    Err(e) => CheckResult::Unknown {
                        reason: format!("The app's update feed couldn't be read: {e}."),
                    },
                    Ok(items) => {
                        let v = sparkle_verdict(&c.info, &items, os_version);
                        o.notes.extend(v.notes);
                        o.links.extend(v.links);
                        v.check
                    }
                },
            };
            o.action = Some(updater_action(""));
        }
        FeedKind::Electron(cfg) => {
            o.provenance = Some(Provenance::BuiltInUpdater("Electron updater".into()));
            o.action = Some(updater_action(""));
            let installed = c.info.short_version.as_deref();
            match &cfg.feed {
                Err(reason) => o.check = CheckResult::Unknown { reason: reason.clone() },
                Ok(feed) => {
                    if let ElectronFeed::GitHub { owner, repo } = feed {
                        o.links.push(Link::new(
                            "Releases on GitHub",
                            format!("https://github.com/{owner}/{repo}/releases"),
                        ));
                    }
                    if electron_on_prerelease(installed) {
                        o.check = CheckResult::Unknown {
                            reason: "This copy follows a pre-release channel; UpdateDeck only checks stable releases so far."
                                .into(),
                        };
                    } else {
                        let url = electron_feed_url(feed, cfg.channel.as_deref());
                        o.notes
                            .push("Checked against the update file the app's own updater reads (electron-updater).".into());
                        o.check = match http.get_text(&url, 1024 * 1024) {
                            Err(NetError::Status(404)) if matches!(feed, ElectronFeed::GitHub { .. }) => CheckResult::Unknown {
                                reason: "The newest release in the app's GitHub repository has no update file for this app (the repository may publish several products, or this release wasn't made for the app).".into(),
                            },
                            Err(e) => fetch_failed(e, &url),
                            Ok(f) => {
                                let v = electron_verdict(installed, &f.body);
                                o.notes.extend(v.notes);
                                if let ElectronFeed::GitHub { .. } = feed
                                    && let Some(tag_url) = release_page(&f.final_url)
                                {
                                    o.links.push(Link::new("Release notes", tag_url));
                                }
                                v.check
                            }
                        };
                    }
                }
            }
        }
    }
    if matches!(o.check, CheckResult::Current { .. }) {
        o.action = Some(NextAction::none());
    }
    o
}

/// `…/releases/download/v1.2.3/latest-mac.yml` → `…/releases/tag/v1.2.3`.
fn release_page(final_url: &str) -> Option<String> {
    let (base, rest) = final_url.split_once("/releases/download/")?;
    let tag = rest.split('/').next()?;
    (!tag.is_empty() && base.starts_with("https://github.com/")).then(|| format!("{base}/releases/tag/{tag}"))
}

/// The running macOS version, read from the system's version file.
pub fn macos_version() -> Option<String> {
    let v = plist::Value::from_file("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    v.as_dictionary()?.get("ProductVersion")?.as_string().map(str::to_string)
}

pub struct AppFeeds {
    /// Online checks for app feeds are allowed (Settings).
    pub enabled: bool,
    /// Override roots (tests). Empty = [`default_roots`].
    pub roots: Vec<PathBuf>,
}

impl AppFeeds {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            roots: Vec::new(),
        }
    }
}

impl SourceAdapter for AppFeeds {
    fn id(&self) -> SourceId {
        SourceId::VendorFeeds
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(45)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        if !cfg!(target_os = "macos") {
            return Err(AdapterError::Unavailable("app feeds are only read on macOS so far".into()));
        }
        let roots = if self.roots.is_empty() {
            default_roots()
        } else {
            self.roots.clone()
        };
        ctx.progress("Finding apps with their own update feed…");
        let candidates = discover(&roots);
        if !self.enabled {
            let observations = candidates
                .iter()
                .map(|c| {
                    let mut o = base_observation(c);
                    o.check = CheckResult::Unknown {
                        reason: "This app has its own update feed, but online checks for app feeds are turned off in Settings."
                            .into(),
                    };
                    o
                })
                .collect();
            return Ok(SourceOutput {
                observations,
                freshness: Some(Freshness::NotApplicable),
                tool_version: None,
                notes: vec!["Online checks for app feeds are turned off in Settings.".into()],
            });
        }
        ctx.progress(format!("Checking {} update feeds…", candidates.len()));
        let http = Http::new(Duration::from_secs(15));
        let os = macos_version();
        let results = crate::net::map_parallel(&candidates, 6, ctx, |c| check_candidate(c, &http, os.as_deref()));
        ctx.check_cancelled()?;
        let observations: Vec<Observation> = results.into_iter().flatten().collect();
        let failed = observations
            .iter()
            .filter(|o| matches!(&o.check, CheckResult::Unknown { reason } if reason.starts_with("Couldn't read")))
            .count();
        let mut notes = vec![format!(
            "{} apps declare an update feed (Sparkle or Electron); {} feeds couldn't be read.",
            candidates.len(),
            failed
        )];
        if let Some(os) = &os {
            notes.push(format!("Releases are matched to macOS {os}."));
        }
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITERM: &str = include_str!("../tests/fixtures/appcast_enclosure_versions.xml");
    const IINA: &str = include_str!("../tests/fixtures/appcast_elements.xml");

    fn bundle(short: &str, build: &str) -> BundleInfo {
        BundleInfo {
            short_version: Some(short.into()),
            build_version: Some(build.into()),
            ..Default::default()
        }
    }

    #[test]
    fn picks_newest_not_first_item() {
        let items = parse_appcast(ITERM).unwrap();
        assert_eq!(items.len(), 3, "beta-channel item is parsed but kept apart");
        let best = best_item(&items, Some("26.1")).unwrap();
        assert_eq!(best.version, "3.7.10");
        // On an older macOS the newest item that still runs is offered.
        assert_eq!(best_item(&items, Some("12.6")).unwrap().version, "3.6.11");
        // Nothing runs on macOS 11.
        assert!(best_item(&items, Some("11.7")).is_none());
    }

    #[test]
    fn compares_build_numbers_and_ignores_deltas() {
        let items = parse_appcast(IINA).unwrap();
        assert_eq!(items.len(), 2, "delta enclosures aren't items");
        let v = sparkle_verdict(&bundle("1.5.1", "183"), &items, Some("26.1"));
        assert_eq!(
            v.check,
            CheckResult::Outdated {
                available: "1.5.2".into(),
                security: None
            }
        );
        assert_eq!(v.links[0].url, "https://notes.example.com/release-note/1.5.2.html");
        let v = sparkle_verdict(&bundle("1.5.2", "184"), &items, Some("26.1"));
        assert_eq!(
            v.check,
            CheckResult::Current {
                available: Some("1.5.2".into())
            }
        );
    }

    #[test]
    fn mismatched_numbering_is_unknown_not_current() {
        let items = parse_appcast(IINA).unwrap();
        // Build "1.5.2" vs sparkle:version "184": not the same numbering.
        let v = sparkle_verdict(&bundle("1.5.2", "1.5.2"), &items, Some("26.1"));
        assert!(matches!(v.check, CheckResult::Unknown { .. }), "{v:?}");
    }

    #[test]
    fn critical_flag_and_other_os_items() {
        let xml = r#"<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel>
          <item><sparkle:version>20</sparkle:version><sparkle:criticalUpdate/>
            <enclosure url="https://x/a.zip" sparkle:os="macos"/></item>
          <item><sparkle:version>30</sparkle:version><enclosure url="https://x/a.exe" sparkle:os="windows"/></item>
        </channel></rss>"#;
        let items = parse_appcast(xml).unwrap();
        assert_eq!(items.len(), 1);
        let v = sparkle_verdict(&bundle("1.9", "19"), &items, None);
        assert!(matches!(v.check, CheckResult::Outdated { .. }));
        assert!(v.notes[0].contains("critical"));
    }

    #[test]
    fn invalid_xml_is_an_error() {
        assert!(parse_appcast("<rss><channel>").is_err());
    }

    #[test]
    fn electron_github_config() {
        for extra in [
            "private: true # internal",
            "host: github.corp",
            "token: abc",
            "owner: other",
            "  private: true",
            "'private': true",
        ] {
            assert!(
                parse_app_update_yml(&format!("provider: github\nowner: team\nrepo: app\n{extra}"))
                    .feed
                    .is_err()
            );
        }
        let cfg = parse_app_update_yml(
            "owner: pingdotgg\nrepo: t3code\nprovider: github\nreleaseType: release\nupdaterCacheDirName: t3code-updater\n",
        );
        let feed = cfg.feed.clone().unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(
                electron_feed_url(&feed, None),
                "https://github.com/pingdotgg/t3code/releases/latest/download/latest-mac.yml"
            );
        }
    }

    #[test]
    fn electron_generic_and_unsupported() {
        let cfg = parse_app_update_yml("provider: generic\nurl: https://updates.example.com/manifest/\nchannel: stable\n");
        let feed = cfg.feed.unwrap();
        assert_eq!(
            electron_feed_url(&feed, cfg.channel.as_deref()),
            format!("https://updates.example.com/manifest/{}", electron_file_name(Some("stable")))
        );
        assert!(parse_app_update_yml("provider: s3\nbucket: x\n").feed.is_err());
        assert!(
            parse_app_update_yml("provider: github\nowner: a\nrepo: b\nprivate: true\n")
                .feed
                .is_err()
        );
    }

    #[test]
    fn channel_protection_does_not_need_a_readable_feed() {
        let candidate = |yml: &str, short: &str| Candidate {
            path: PathBuf::from("/Applications/Example.app"),
            info: bundle(short, "1"),
            feed: FeedKind::Electron(parse_app_update_yml(yml)),
        };
        // Unsupported provider, beta channel.
        assert!(base_observation(&candidate("provider: s3\nbucket: x\nchannel: beta\n", "1.0.0")).own_channel_only);
        // Private GitHub repository, pre-release installed.
        assert!(
            base_observation(&candidate(
                "provider: github\nowner: a\nrepo: b\nprivate: true\n",
                "2.0.0-beta.3"
            ))
            .own_channel_only
        );
        // The default channel, stable version.
        assert!(!base_observation(&candidate("provider: github\nowner: a\nrepo: b\n", "2.0.0")).own_channel_only);
    }

    #[test]
    fn electron_latest_yml() {
        let yml = include_str!("../tests/fixtures/electron_latest_mac.yml");
        assert_eq!(
            electron_verdict(Some("0.1.14"), yml).check,
            CheckResult::Outdated {
                available: "0.1.15".into(),
                security: None
            }
        );
        assert_eq!(
            electron_verdict(Some("0.1.15"), yml).check,
            CheckResult::Current {
                available: Some("0.1.15".into())
            }
        );
        assert!(matches!(
            electron_verdict(Some("0.1.15"), "files: []\n").check,
            CheckResult::Unknown { .. }
        ));
    }

    #[test]
    fn release_page_from_redirect() {
        assert_eq!(
            release_page("https://github.com/o/r/releases/download/v1.2/latest-mac.yml").as_deref(),
            Some("https://github.com/o/r/releases/tag/v1.2")
        );
        assert_eq!(release_page("https://cdn.example.com/latest-mac.yml"), None);
    }

    #[test]
    fn discovers_feeds_and_skips_store_apps() {
        let dir = std::env::temp_dir().join(format!("updatedeck-feeds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let plist = |id: &str, extra: &str| {
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict>
                <key>CFBundleIdentifier</key><string>{id}</string>
                <key>CFBundleShortVersionString</key><string>1.0</string>{extra}</dict></plist>"#
            )
        };
        let mk = |name: &str, body: String| {
            std::fs::create_dir_all(dir.join(format!("{name}.app/Contents/Resources"))).unwrap();
            std::fs::write(dir.join(format!("{name}.app/Contents/Info.plist")), body).unwrap();
        };
        mk(
            "Sparkly",
            plist(
                "com.example.sparkly",
                "<key>SUFeedURL</key><string>https://example.com/appcast.xml</string>",
            ),
        );
        mk("Electro", plist("com.example.electro", ""));
        std::fs::write(
            dir.join("Electro.app/Contents/Resources/app-update.yml"),
            "provider: github\nowner: o\nrepo: r\n",
        )
        .unwrap();
        mk("Plain", plist("com.example.plain", ""));
        mk(
            "Store",
            plist(
                "com.example.store",
                "<key>SUFeedURL</key><string>https://example.com/s.xml</string>",
            ),
        );
        std::fs::create_dir_all(dir.join("Store.app/Contents/_MASReceipt")).unwrap();
        std::fs::write(dir.join("Store.app/Contents/_MASReceipt/receipt"), b"x").unwrap();

        let found = discover(std::slice::from_ref(&dir));
        let names: Vec<String> = found
            .iter()
            .map(|c| c.path.file_stem().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["Electro", "Sparkly"]);

        // Turned off in Settings: listed with the reason, never "current".
        let adapter = AppFeeds {
            enabled: false,
            roots: vec![dir.clone()],
        };
        if cfg!(target_os = "macos") {
            let (ctx, _rx) = ScanContext::standalone(SourceId::VendorFeeds, Duration::from_secs(5));
            let out = adapter.scan(&ctx).unwrap();
            assert_eq!(out.observations.len(), 2);
            assert!(
                out.observations
                    .iter()
                    .all(|o| matches!(&o.check, CheckResult::Unknown { reason } if reason.contains("turned off")))
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
