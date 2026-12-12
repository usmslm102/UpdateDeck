//! Homebrew's public cask catalog as an update source for apps that declare
//! no feed of their own.
//!
//! Homebrew maintains version information for ~8,000 Mac apps
//! (`https://formulae.brew.sh/api/cask.json`), whether or not Homebrew
//! installed them. UpdateDeck downloads that one file (about 2 MB
//! compressed), keeps a compact index next to its cache, and revalidates it
//! with an ETag, so an unchanged catalog costs one small request. Nothing
//! about the installed apps is sent anywhere: matching happens locally.
//!
//! Matching is deliberately strict. An app matches a cask only when **both**
//! the `.app` file name is one the cask installs **and** the app's bundle
//! identifier appears in the cask's uninstall/zap records. A cask that only
//! shares the name (a different app called "Orca") is ignored. When the
//! plain cask and its `@beta`/`@nightly` variants all match, the plain one is
//! used.
//!
//! The catalog is a third-party record: an app's own feed, its store, or the
//! package manager that installed it outrank it (see
//! [`SourceId::authority`]).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::version;

use crate::mac_apps::{BundleInfo, default_roots, list_bundles, read_bundle};
use crate::net::{Conditional, Http};
use crate::util::{normalize_path, same_magnitude};

pub const CATALOG_URL: &str = "https://formulae.brew.sh/api/cask.json";
/// The uncompressed catalog is ~20 MB today.
const MAX_CATALOG_BYTES: u64 = 96 * 1024 * 1024;
/// Revalidate a cached index older than this. The catalog changes many times
/// a day; for a fallback source a few hours of lag is fine, and it spares a
/// 2 MB download on most checks.
const REVALIDATE_AFTER_SECS: u64 = 3 * 60 * 60;
/// When the catalog can't be reached, a cached index is still used for this
/// long; after that its "no update" answers aren't trusted.
const USABLE_OFFLINE_SECS: u64 = 3 * 24 * 60 * 60;
const INDEX_FORMAT: u32 = 3;
const INDEX_FILE: &str = "homebrew-cask-index.json";

// ---------------------------------------------------------------- Index

/// One cask, reduced to what matching and comparison need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaskEntry {
    pub token: String,
    /// Display name, e.g. "Zed".
    pub name: Option<String>,
    /// Version for this Mac (variations applied), e.g. `1.2.3` or `1.2.3,456`.
    pub version: String,
    /// `.app` file names the cask installs, lowercased.
    pub app_names: Vec<String>,
    /// Bundle identifiers named in uninstall/zap records, lowercased.
    pub ids: Vec<String>,
    /// Bundle identifiers of the apps the cask asks to quit before
    /// uninstalling (`uninstall.quit`), lowercased: exactly the cask's apps.
    #[serde(default)]
    pub quit_ids: Vec<String>,
    /// Minimum macOS version, e.g. "13".
    pub min_macos: Option<String>,
    pub deprecated: bool,
    pub auto_updates: bool,
    pub homepage: Option<String>,
    /// `owner/repo` when the cask downloads from that repository's GitHub
    /// releases.
    #[serde(default)]
    pub github_repo: Option<String>,
}

impl CaskEntry {
    /// The part of the version people see: `1.2.3,456` → `1.2.3`.
    pub fn marketing_version(&self) -> &str {
        self.version.split([',', ':']).next().unwrap_or(&self.version).trim()
    }
    /// The build part, when the cask records one: `1.2.3,456` → `456`.
    pub fn build_version(&self) -> Option<&str> {
        let b = self.version.split(',').nth(1)?;
        let b = b.split(':').next().unwrap_or(b).trim();
        (!b.is_empty()).then_some(b)
    }
}

/// Which `variations` entry applies to this Mac: `arm64_tahoe`, `sequoia`
/// (Intel), … The catalog's top-level fields describe Apple silicon on the
/// newest macOS; variations list only what differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub arm64: bool,
    /// macOS version, e.g. "26.7.3".
    pub macos: Option<String>,
}

impl Platform {
    pub fn current() -> Self {
        Self {
            arm64: std::env::consts::ARCH == "aarch64",
            macos: crate::feeds::macos_version(),
        }
    }

    fn codename(&self) -> Option<&'static str> {
        let major: u32 = self.macos.as_deref()?.split('.').next()?.parse().ok()?;
        Some(match major {
            11 => "big_sur",
            12 => "monterey",
            13 => "ventura",
            14 => "sonoma",
            15 => "sequoia",
            26 => "tahoe",
            27 => "golden_gate",
            _ => return None,
        })
    }

    pub fn variation_key(&self) -> Option<String> {
        let c = self.codename()?;
        Some(if self.arm64 { format!("arm64_{c}") } else { c.to_string() })
    }

    /// Stored with the index: a different Mac (or macOS) needs a fresh one.
    fn tag(&self) -> String {
        format!(
            "{}:{}",
            if self.arm64 { "arm64" } else { "x86_64" },
            self.codename().unwrap_or("other")
        )
    }
}

#[derive(Deserialize)]
struct RawCask {
    token: String,
    #[serde(default)]
    name: Vec<String>,
    version: Option<String>,
    #[serde(default)]
    artifacts: Vec<Value>,
    #[serde(default)]
    depends_on: Value,
    #[serde(default)]
    deprecated: bool,
    #[serde(default)]
    disabled: bool,
    auto_updates: Option<bool>,
    homepage: Option<String>,
    url: Option<String>,
    #[serde(default)]
    variations: Option<HashMap<String, Value>>,
}

/// `owner/repo` from a GitHub release download URL.
pub fn github_release_repo(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    (parts.next()? == "releases" && parts.next()? == "download")
        .then(|| crate::github::parse_repo(&format!("{owner}/{repo}")))
        .flatten()
}

fn strings(v: &Value) -> Vec<&str> {
    match v {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().flat_map(strings).collect(),
        _ => vec![],
    }
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// App names, bundle identifiers and quit identifiers from a cask's artifacts.
fn artifact_keys(artifacts: &[Value]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut ids = Vec::new();
    let mut quit_ids = Vec::new();
    let mut add_name = |n: &str| {
        let n = file_name(n).to_lowercase();
        if n.ends_with(".app") && !names.contains(&n) {
            names.push(n);
        }
    };
    for a in artifacts {
        let Some(obj) = a.as_object() else { continue };
        if let Some(app) = obj.get("app") {
            // `{"app": ["X.app"], "target": "/Applications/Y.app"}` installs
            // Y.app; the older form puts `{"target": …}` inside the list.
            if let Some(t) = obj.get("target").and_then(Value::as_str) {
                add_name(t);
            } else if let Value::Array(items) = app {
                for item in items {
                    match item {
                        Value::String(s) => add_name(s),
                        Value::Object(o) => {
                            if let Some(t) = o.get("target").and_then(Value::as_str) {
                                add_name(t);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for key in ["uninstall", "zap"] {
            let Some(Value::Array(directives)) = obj.get(key) else {
                continue;
            };
            for d in directives.iter().filter_map(Value::as_object) {
                for (k, v) in d {
                    match k.as_str() {
                        // Bundle identifiers of running apps, packages, jobs.
                        "quit" | "pkgutil" | "launchctl" | "signal" | "login_item" => {
                            for s in strings(v) {
                                if s.contains('.') && !s.contains('/') {
                                    ids.push(s.to_lowercase());
                                    if key == "uninstall" && k == "quit" && !s.contains('*') {
                                        quit_ids.push(s.to_lowercase());
                                    }
                                }
                            }
                        }
                        // Paths: app bundles to delete, and preference or
                        // support files named after the bundle identifier.
                        "delete" | "trash" | "rmdir" => {
                            for p in strings(v) {
                                if key == "uninstall" && k == "delete" {
                                    add_name(p);
                                }
                                let base = file_name(p).trim_end_matches('*');
                                if base.contains('.') {
                                    ids.push(base.to_lowercase());
                                    if let Some((stem, _)) = base.rsplit_once('.') {
                                        ids.push(stem.to_lowercase());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    quit_ids.sort();
    quit_ids.dedup();
    (names, ids, quit_ids)
}

fn min_macos(depends_on: &Value) -> Option<String> {
    let v = depends_on.get("macos")?.get(">=")?;
    strings(v).first().map(|s| s.trim_start_matches(':').to_string())
}

/// Parse the catalog JSON into entries for `platform`. Disabled casks and
/// unversioned (`latest`) ones are left out: they can't answer "is there a
/// newer version".
pub fn parse_catalog(json: &str, platform: &Platform) -> Result<Vec<CaskEntry>, String> {
    parse_catalog_reader(json.as_bytes(), platform)
}

/// [`parse_catalog`] from a stream (the HTTP response).
pub fn parse_catalog_reader(reader: impl std::io::Read, platform: &Platform) -> Result<Vec<CaskEntry>, String> {
    use serde::de::{Deserializer as _, SeqAccess, Visitor};
    // Streamed one cask at a time: the whole catalog as JSON values would
    // take a few hundred MB, which the allocator then keeps.
    struct Casks {
        key: Option<String>,
    }
    impl<'de> Visitor<'de> for Casks {
        type Value = Vec<CaskEntry>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list of casks")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(c) = seq.next_element::<RawCask>()? {
                if let Some(e) = entry_from(c, self.key.as_deref()) {
                    out.push(e);
                }
            }
            Ok(out)
        }
    }
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::with_capacity(256 * 1024, reader));
    let out = de
        .deserialize_seq(Casks {
            key: platform.variation_key(),
        })
        .map_err(|e| format!("the catalog isn't the expected JSON ({e})"))?;
    if out.is_empty() {
        return Err("the catalog had no usable entries".into());
    }
    Ok(out)
}

fn entry_from(c: RawCask, key: Option<&str>) -> Option<CaskEntry> {
    {
        if c.disabled {
            return None;
        }
        let variation = key.and_then(|k| c.variations.as_ref()?.get(k)).and_then(Value::as_object);
        let version = variation
            .and_then(|v| v.get("version"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(c.version);
        let version = version.filter(|v| !v.trim().is_empty() && !v.eq_ignore_ascii_case("latest"))?;
        let artifacts = variation
            .and_then(|v| v.get("artifacts"))
            .and_then(Value::as_array)
            .unwrap_or(&c.artifacts);
        let (app_names, ids, quit_ids) = artifact_keys(artifacts);
        // Casks that install apps through a .pkg often name no .app; their
        // `quit` identifiers still say exactly which apps they install.
        if app_names.is_empty() && quit_ids.is_empty() {
            return None;
        }
        let depends_on = variation.and_then(|v| v.get("depends_on")).unwrap_or(&c.depends_on);
        Some(CaskEntry {
            token: c.token,
            name: c.name.into_iter().next(),
            version,
            app_names,
            ids,
            quit_ids,
            min_macos: min_macos(depends_on),
            deprecated: c.deprecated,
            auto_updates: c.auto_updates.unwrap_or(false),
            homepage: c.homepage,
            github_repo: variation
                .and_then(|v| v.get("url"))
                .and_then(Value::as_str)
                .or(c.url.as_deref())
                .and_then(github_release_repo),
        })
    }
}

/// Lookup by `.app` file name, and by bundle identifier for casks that
/// install through a .pkg and name no app.
pub struct Catalog {
    entries: Vec<CaskEntry>,
    by_name: HashMap<String, Vec<usize>>,
    pkg_by_quit_id: HashMap<String, Vec<usize>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CatalogMatch<'a> {
    One(&'a CaskEntry),
    /// No cask installs an app with this name.
    None,
    /// Casks install an app with this name, but none names this app's bundle
    /// identifier: probably a different app.
    DifferentApp,
    /// Several unrelated casks match equally well.
    Ambiguous(Vec<String>),
}

impl Catalog {
    pub fn new(entries: Vec<CaskEntry>) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut pkg_by_quit_id: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            for n in &e.app_names {
                by_name.entry(n.clone()).or_default().push(i);
            }
            if e.app_names.is_empty() {
                for q in &e.quit_ids {
                    pkg_by_quit_id.entry(q.clone()).or_default().push(i);
                }
            }
        }
        Self {
            entries,
            by_name,
            pkg_by_quit_id,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn find(&self, app_file_name: &str, bundle_id: Option<&str>) -> CatalogMatch<'_> {
        let bid = bundle_id.map(str::to_lowercase);
        let strong: Vec<&CaskEntry> = match self.by_name.get(&app_file_name.to_lowercase()) {
            Some(idxs) => {
                let Some(bid) = &bid else {
                    return CatalogMatch::DifferentApp;
                };
                let strong: Vec<&CaskEntry> = idxs
                    .iter()
                    .map(|&i| &self.entries[i])
                    .filter(|e| e.ids.contains(bid))
                    .collect();
                if strong.is_empty() {
                    return CatalogMatch::DifferentApp;
                }
                strong
            }
            // A .pkg cask that names no app: its `quit` list must name this
            // exact bundle identifier.
            None => match bid.as_ref().and_then(|b| self.pkg_by_quit_id.get(b)) {
                Some(idxs) => idxs.iter().map(|&i| &self.entries[i]).collect(),
                None => return CatalogMatch::None,
            },
        };
        if strong.len() == 1 {
            return CatalogMatch::One(strong[0]);
        }
        // `ghostty` and `ghostty@tip` both match: the plain cask is the
        // stable release.
        let plain: Vec<&CaskEntry> = strong.iter().copied().filter(|e| !e.token.contains('@')).collect();
        if plain.len() == 1 {
            return CatalogMatch::One(plain[0]);
        }
        // `zoom` and `zoom-for-it-admins` ship the same app at the same
        // version: either answers the question.
        let pool = if plain.is_empty() { &strong } else { &plain };
        if pool.iter().all(|e| e.version == pool[0].version) {
            return CatalogMatch::One(pool[0]);
        }
        CatalogMatch::Ambiguous(strong.iter().map(|e| e.token.clone()).collect())
    }
}

// ---------------------------------------------------------------- Verdict

/// Compare an installed bundle with its cask.
pub fn catalog_verdict(info: &BundleInfo, e: &CaskEntry, macos: Option<&str>) -> (CheckResult, Vec<String>) {
    use VersionScheme::Generic;
    let marketing = e.marketing_version().to_string();
    let mut notes = vec![format!(
        "Homebrew's cask catalog lists {marketing} for “{}” (cask `{}`), matched to this app by its name and bundle identifier. The catalog is kept up to date by Homebrew's maintainers and can trail a release by a day or so.",
        e.name.as_deref().unwrap_or(&e.token),
        e.token
    )];
    if let (Some(min), Some(os)) = (e.min_macos.as_deref(), macos)
        && version::compare(Generic, os, min) == Some(Ordering::Less)
    {
        return (
            CheckResult::Unknown {
                reason: format!("The newest version in Homebrew's catalog ({marketing}) needs macOS {min} or later."),
            },
            notes,
        );
    }
    let short = info.short_version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let build = info.build_version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut ord = None;
    if let Some(s) = short
        && same_magnitude(s, &marketing)
    {
        ord = version::compare(Generic, s, &marketing);
    }
    // Some apps number their About-window version differently from the
    // catalog (Brave: "158.1.100.62" vs "1.101.63.0") but share the build.
    if ord.is_none()
        && let (Some(b), Some(cb)) = (build, e.build_version())
        && same_magnitude(b, cb)
        && let Some(o) = version::compare(Generic, b, cb)
    {
        ord = Some(o);
        notes.push(format!(
            "Compared by build number: this copy is build {b}; the catalog's is {cb}."
        ));
    }
    let installed = short.or(build).unwrap_or("unknown");
    // When only the builds were comparable, show the build too, so the
    // available version doesn't look older than the installed one.
    let by_build = short.is_none_or(|s| !same_magnitude(s, &marketing));
    let shown = match e.build_version() {
        Some(cb) if by_build && ord.is_some() => format!("{marketing} (build {cb})"),
        _ => marketing.clone(),
    };
    let check = match ord {
        Some(Ordering::Less) => CheckResult::Outdated {
            available: shown,
            security: None,
        },
        Some(Ordering::Greater) if version::looks_prerelease(installed) => {
            crate::util::prerelease_ahead(installed, &marketing)
        }
        Some(_) if e.deprecated => CheckResult::Unknown {
            reason: "Homebrew has deprecated this app's catalog entry, so it may no longer follow new releases and “no update” can't be trusted.".into(),
        },
        Some(o) => {
            if o == Ordering::Greater {
                notes.push("This copy is newer than the catalog lists; the catalog hasn't caught up yet.".into());
            }
            CheckResult::Current { available: Some(shown) }
        }
        None => CheckResult::Unknown {
            reason: format!(
                "This app numbers its versions differently from Homebrew's catalog ({installed} here, {marketing} in the catalog), so they can't be compared."
            ),
        },
    };
    (check, notes)
}

fn catalog_observation(path: &Path, info: &BundleInfo, e: &CaskEntry, macos: Option<&str>) -> Observation {
    let path_str = path.to_string_lossy().to_string();
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let mut o = Observation::new(SourceId::HomebrewCatalog, path_str.clone(), name.clone());
    o.kind = "App".into();
    o.installed_version = info.version().map(str::to_string);
    o.location = Some(path_str.clone());
    o.identity.push(IdentityKey::InstallPath(normalize_path(&path_str)));
    if let Some(id) = &info.bundle_id {
        o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
    }
    let (check, notes) = catalog_verdict(info, e, macos);
    o.check = check;
    o.notes = notes;
    if let Some(h) = &e.homepage {
        o.links.push(Link::new("Vendor website", h.clone()));
    }
    if let Some(r) = &e.github_repo {
        o.links
            .push(Link::new("Releases on GitHub", format!("https://github.com/{r}/releases")));
    }
    o.links.push(Link::new(
        "Homebrew catalog entry",
        format!("https://formulae.brew.sh/cask/{}", e.token),
    ));
    o.action = Some(match &o.check {
        CheckResult::Current { .. } => NextAction::none(),
        _ if e.auto_updates || info.has_sparkle || info.has_squirrel => NextAction::new(
            ActionKind::BuiltInUpdater,
            format!("Open {name} and use its “Check for Updates”"),
        ),
        _ => {
            let a = NextAction::new(ActionKind::Manual, "Download the new version from the vendor's website");
            match &e.homepage {
                Some(h) => a.url(Link::new("Vendor website", h.clone())),
                None => a,
            }
        }
    });
    o
}

/// Bundle ids of web-app shortcuts that browsers create (Chrome "Install
/// app", Edge, Brave). They load the live website and have nothing to update.
pub fn is_browser_web_app(bundle_id: &str) -> bool {
    const PREFIXES: [&str; 4] = [
        "com.google.chrome.app.",
        "com.microsoft.edgemac.app.",
        "com.brave.browser.app.",
        "com.google.chrome.canary.app.",
    ];
    let b = bundle_id.to_lowercase();
    PREFIXES.iter().any(|p| b.starts_with(p))
}

// ---------------------------------------------------------------- Storage

#[derive(Serialize, Deserialize)]
struct StoredIndex {
    format: u32,
    platform: String,
    fetched_at: UnixTime,
    etag: Option<String>,
    last_modified: Option<String>,
    entries: Vec<CaskEntry>,
}

fn load_index(path: &Path, platform: &Platform) -> Option<StoredIndex> {
    let bytes = updatedeck_core::files::read_limited(path, 64 * 1024 * 1024).ok()?;
    let idx: StoredIndex = serde_json::from_slice(&bytes).ok()?;
    (idx.format == INDEX_FORMAT && idx.platform == platform.tag() && !idx.entries.is_empty()).then_some(idx)
}

fn save_index(path: &Path, idx: &StoredIndex) {
    if let Ok(bytes) = serde_json::to_vec(idx) {
        let _ = updatedeck_core::files::write_private(path, &bytes);
    }
}

/// How the index was obtained, for the source's notes.
enum Origin {
    Cached,
    Revalidated,
    Downloaded,
    /// Couldn't reach the catalog; using an older copy.
    Offline(String),
}

fn obtain_index(cache_dir: Option<&Path>, platform: &Platform, ctx: &ScanContext) -> Result<(StoredIndex, Origin), AdapterError> {
    let path = cache_dir.map(|d| d.join(INDEX_FILE));
    let cached = path.as_deref().and_then(|p| load_index(p, platform));
    let now = now_unix();
    if let Some(c) = cached.as_ref()
        && now.saturating_sub(c.fetched_at) < REVALIDATE_AFTER_SECS
    {
        return Ok((cached.unwrap(), Origin::Cached));
    }
    ctx.progress("Downloading Homebrew's app catalog…");
    let http = Http::new(Duration::from_secs(45));
    let (etag, modified) = cached
        .as_ref()
        .map(|c| (c.etag.as_deref(), c.last_modified.as_deref()))
        .unwrap_or((None, None));
    let parse = |r: &mut dyn std::io::Read| parse_catalog_reader(r, platform);
    match http.get_conditional(CATALOG_URL, MAX_CATALOG_BYTES, etag, modified, parse) {
        Ok(Conditional::NotModified) if cached.is_some() => {
            let mut c = cached.unwrap();
            c.fetched_at = now;
            if let Some(p) = &path {
                save_index(p, &c);
            }
            Ok((c, Origin::Revalidated))
        }
        Ok(Conditional::NotModified) => Err(AdapterError::Failed(
            "the catalog server said nothing changed, but there is no saved copy".into(),
        )),
        Ok(Conditional::Fetched {
            body: entries,
            etag,
            last_modified,
        }) => {
            ctx.check_cancelled()?;
            let idx = StoredIndex {
                format: INDEX_FORMAT,
                platform: platform.tag(),
                fetched_at: now,
                etag,
                last_modified,
                entries,
            };
            if let Some(p) = &path {
                save_index(p, &idx);
            }
            Ok((idx, Origin::Downloaded))
        }
        Err(e) => match cached {
            Some(c) if now.saturating_sub(c.fetched_at) < USABLE_OFFLINE_SECS => Ok((c, Origin::Offline(e.to_string()))),
            _ => Err(AdapterError::Failed(format!("couldn't download Homebrew's app catalog: {e}"))),
        },
    }
}

// ---------------------------------------------------------------- Adapter

pub struct HomebrewCatalog {
    /// Online catalog checks are allowed (Settings).
    pub enabled: bool,
    /// Where the compact index is kept between scans. `None` = don't keep it.
    pub cache_dir: Option<PathBuf>,
    /// Override roots (tests). Empty = [`default_roots`].
    pub roots: Vec<PathBuf>,
}

impl HomebrewCatalog {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            cache_dir: updatedeck_core::cache::default_path().and_then(|p| p.parent().map(Path::to_path_buf)),
            roots: Vec::new(),
        }
    }
}

impl SourceAdapter for HomebrewCatalog {
    fn id(&self) -> SourceId {
        SourceId::HomebrewCatalog
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        if !cfg!(target_os = "macos") {
            return Err(AdapterError::Unavailable(
                "Homebrew's app catalog is only used on macOS".into(),
            ));
        }
        if !self.enabled {
            return Err(AdapterError::Unavailable(
                "online catalog checks are turned off in Settings".into(),
            ));
        }
        let platform = Platform::current();
        let (idx, origin) = obtain_index(self.cache_dir.as_deref(), &platform, ctx)?;
        ctx.check_cancelled()?;
        let fetched_at = idx.fetched_at;
        let catalog = Catalog::new(idx.entries);
        let roots = if self.roots.is_empty() {
            default_roots()
        } else {
            self.roots.clone()
        };
        let mut observations = Vec::new();
        let (mut considered, mut different, mut ambiguous) = (0, 0, 0);
        for path in list_bundles(&roots) {
            let Some(info) = read_bundle(&path) else { continue };
            let bid = info.bundle_id.as_deref().unwrap_or("");
            // App Store apps update through the store; Apple's with macOS;
            // browser web-app shortcuts have nothing to update.
            if info.mas_receipt || bid.starts_with("com.apple.") || is_browser_web_app(bid) {
                continue;
            }
            considered += 1;
            let file = path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            match catalog.find(&file, info.bundle_id.as_deref()) {
                CatalogMatch::One(e) => observations.push(catalog_observation(&path, &info, e, platform.macos.as_deref())),
                CatalogMatch::DifferentApp => different += 1,
                CatalogMatch::Ambiguous(_) => ambiguous += 1,
                CatalogMatch::None => {}
            }
        }
        let mut notes = vec![format!(
            "Matched {} of {considered} apps to Homebrew's catalog of {} apps, by app name and bundle identifier.",
            observations.len(),
            catalog.len()
        )];
        if different > 0 {
            notes.push(format!(
                "{different} apps share a name with a catalog entry but have a different bundle identifier, so they weren't matched."
            ));
        }
        if ambiguous > 0 {
            notes.push(format!(
                "{ambiguous} apps matched several catalog entries and were left alone."
            ));
        }
        notes.push(match origin {
            Origin::Cached => "Used the catalog downloaded in the last 3 hours.".into(),
            Origin::Revalidated => "The catalog hadn't changed since the last download.".into(),
            Origin::Downloaded => "Downloaded the current catalog.".into(),
            Origin::Offline(e) => format!("Couldn't refresh the catalog ({e}); used the copy from an earlier scan."),
        });
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(fetched_at),
            }),
            tool_version: None,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/cask_catalog.json");

    fn arm_tahoe() -> Platform {
        Platform {
            arm64: true,
            macos: Some("26.7.3".into()),
        }
    }

    fn bundle(id: &str, short: &str, build: &str) -> BundleInfo {
        BundleInfo {
            bundle_id: Some(id.into()),
            short_version: Some(short.into()),
            build_version: Some(build.into()),
            ..Default::default()
        }
    }

    #[test]
    fn parses_names_ids_and_skips_unusable_casks() {
        let entries = parse_catalog(FIXTURE, &arm_tahoe()).unwrap();
        let tokens: Vec<&str> = entries.iter().map(|e| e.token.as_str()).collect();
        // Disabled ("orca", "1kc-razer") and unversioned casks are left out.
        assert!(!tokens.contains(&"orca") && !tokens.contains(&"1kc-razer") && !tokens.contains(&"1password@nightly"));
        let zoom = entries.iter().find(|e| e.token == "zoom").unwrap();
        // A pkg-installed app: the name comes from the uninstall record, the
        // bundle id from `signal`.
        assert_eq!(zoom.app_names, vec!["zoom.us.app"]);
        assert!(zoom.ids.contains(&"us.zoom.xos".to_string()));
        let zed = entries.iter().find(|e| e.token == "zed").unwrap();
        assert_eq!(zed.app_names, vec!["zed.app"]);
        assert!(zed.ids.contains(&"dev.zed.zed".to_string()));
        assert_eq!(zed.min_macos.as_deref(), Some("12"));
        assert_eq!(zed.github_repo.as_deref(), Some("zed-industries/zed"));
        assert_eq!(zoom.github_repo, None);
    }

    #[test]
    fn variations_follow_the_mac() {
        let sequoia_intel = Platform {
            arm64: false,
            macos: Some("15.6".into()),
        };
        let a = parse_catalog(FIXTURE, &sequoia_intel).unwrap();
        let aerial = a.iter().find(|e| e.token == "aerial").unwrap();
        assert_eq!(aerial.version, "4.0.16");
        let b = parse_catalog(FIXTURE, &arm_tahoe()).unwrap();
        assert_eq!(b.iter().find(|e| e.token == "aerial").unwrap().version, "4.2.0");
    }

    #[test]
    fn strict_matching() {
        let cat = Catalog::new(parse_catalog(FIXTURE, &arm_tahoe()).unwrap());
        // Name and bundle id both match; the plain cask wins over @tip.
        match cat.find("Ghostty.app", Some("com.mitchellh.ghostty")) {
            CatalogMatch::One(e) => assert_eq!(e.token, "ghostty"),
            other => panic!("{other:?}"),
        }
        // Same name, different app.
        assert_eq!(cat.find("Zed.app", Some("com.example.zed")), CatalogMatch::DifferentApp);
        assert_eq!(cat.find("Zed.app", None), CatalogMatch::DifferentApp);
        assert_eq!(cat.find("Nope.app", Some("dev.zed.Zed")), CatalogMatch::None);
        // zoom and zoom-for-it-admins: same app, same version.
        assert!(matches!(cat.find("zoom.us.app", Some("us.zoom.xos")), CatalogMatch::One(e) if e.version == "7.2.5.90525"));
        // A .pkg cask that names no app matches by its exact `quit` id only.
        match cat.find("Tailscale.app", Some("io.tailscale.ipn.macsys")) {
            CatalogMatch::One(e) => assert_eq!(e.token, "tailscale-app"),
            other => panic!("{other:?}"),
        }
        assert_eq!(cat.find("Tailscale.app", Some("io.tailscale.other")), CatalogMatch::None);
        assert!(matches!(cat.find("zed.app", Some("dev.zed.Zed")), CatalogMatch::One(_)));
    }

    #[test]
    fn verdicts() {
        let entries = parse_catalog(FIXTURE, &arm_tahoe()).unwrap();
        let get = |t: &str| entries.iter().find(|e| e.token == t).unwrap().clone();
        let os = Some("26.7.3");
        let zed = get("zed");
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "1.26.2", "20261028.143738"), &zed, os);
        assert_eq!(
            c,
            CheckResult::Outdated {
                available: "1.32.0".into(),
                security: None
            }
        );
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "1.32.0", "1"), &zed, os);
        assert!(matches!(c, CheckResult::Current { .. }));
        // Newer than the catalog (it lags): current, with a note.
        let (c, notes) = catalog_verdict(&bundle("dev.zed.Zed", "1.33.0", "1"), &zed, os);
        assert!(matches!(c, CheckResult::Current { .. }) && notes.iter().any(|n| n.contains("newer than the catalog")));
        // Brave: marketing versions differ in scheme; the build decides.
        let brave = get("brave-browser");
        let (c, notes) = catalog_verdict(&bundle("com.brave.Browser", "158.1.100.62", "200.62"), &brave, os);
        assert!(matches!(c, CheckResult::Outdated { .. }), "{c:?}");
        assert!(notes.iter().any(|n| n.contains("build number")));
        // Zoom's "6.6.10 (69071)" is older than 7.2.5.90525.
        let (c, _) = catalog_verdict(&bundle("us.zoom.xos", "6.6.10 (69071)", "6.6.10.69071"), &get("zoom"), os);
        assert!(matches!(c, CheckResult::Outdated { .. }), "{c:?}");
        // Incomparable numbering is unknown, never current.
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "2026.1", "x"), &zed, os);
        assert!(matches!(c, CheckResult::Unknown { .. }));
        // Too old a macOS for the newest version.
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "1.26.2", "1"), &zed, Some("11.7"));
        assert!(matches!(c, CheckResult::Unknown { reason } if reason.contains("needs macOS 12")));
    }

    #[test]
    fn deprecated_current_is_not_trusted() {
        let mut e = parse_catalog(FIXTURE, &arm_tahoe())
            .unwrap()
            .into_iter()
            .find(|e| e.token == "zed")
            .unwrap();
        e.deprecated = true;
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "1.32.0", "1"), &e, None);
        assert!(matches!(c, CheckResult::Unknown { .. }));
        let (c, _) = catalog_verdict(&bundle("dev.zed.Zed", "1.0", "1"), &e, None);
        assert!(matches!(c, CheckResult::Outdated { .. }));
    }

    #[test]
    fn web_app_shortcuts() {
        assert!(is_browser_web_app("com.google.Chrome.app.dnfpoenibinnbbckgbhendmlljoobcfg"));
        assert!(!is_browser_web_app("com.google.Chrome"));
    }
}
