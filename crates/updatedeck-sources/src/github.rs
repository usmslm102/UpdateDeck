//! GitHub releases: for apps the person linked to a repository, and for
//! popular apps on UpdateDeck's built-in list (`data/github-apps.json`).
//!
//! The person's own links come first. The built-in list is third-party
//! knowledge: it is only used for apps that declare no update feed of their
//! own, and it ranks like a catalog when sources disagree.
//!
//! Many small Mac apps are published only as GitHub release downloads, with
//! no update feed and no catalog entry. UpdateDeck can't know the repository
//! on its own (macOS doesn't keep the download address for most browsers), so
//! the person links the app once. UpdateDeck suggests a repository when the
//! app names one itself: a bundle id like `io.github.owner.repo`, or a
//! `github.com/owner/repo` address inside the app whose name resembles the
//! app's.
//!
//! The check asks `https://github.com/owner/repo/releases/latest` where it
//! redirects (the newest published, non-pre-release release) — the web page,
//! not the rate-limited API — and compares that tag with the installed
//! version. A tag that names another product (monorepos publish several) is
//! not trusted.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::version;

use crate::mac_apps::{BundleInfo, default_roots, list_bundles, read_bundle};
use crate::net::{Http, NetError};
use crate::util::{normalize_path, same_magnitude};

fn valid_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s != "."
        && s != ".."
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `owner/repo` from what a person types or pastes: `owner/repo`,
/// `github.com/owner/repo`, or any github.com URL inside the repository.
pub fn parse_repo(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let s = s.strip_prefix("www.").unwrap_or(s);
    if input.contains("://") && !s.starts_with("github.com/") {
        return None;
    }
    let path = s.strip_prefix("github.com/").unwrap_or(s);
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    // A bare `owner/repo` must not have more segments; a URL may.
    if !s.starts_with("github.com/") && parts.next().is_some() {
        return None;
    }
    // GitHub's own pages, not user or organization names.
    const RESERVED: [&str; 14] = [
        "apps",
        "orgs",
        "settings",
        "sponsors",
        "marketplace",
        "features",
        "topics",
        "login",
        "about",
        "enterprise",
        "users",
        "collections",
        "notifications",
        "site",
    ];
    if owner.contains('.') || RESERVED.contains(&owner.to_lowercase().as_str()) {
        return None;
    }
    (valid_part(owner) && valid_part(repo)).then(|| format!("{owner}/{repo}"))
}

fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

/// The version in a release tag, if the tag is plainly a version of this app:
/// `v1.2.3`, `1.2.3`, `release-1.2.3`, `AppName-v1.2.3`. `None` for tags that
/// name something else (`other-product-v0.4.1`) or no version (`nightly`).
pub fn version_from_tag(tag: &str, app_name: &str) -> Option<String> {
    let i = tag.find(|c: char| c.is_ascii_digit())?;
    let prefix = squash(&tag[..i]);
    let app = squash(app_name);
    let ok = matches!(prefix.as_str(), "" | "v" | "release" | "releasev" | "version" | "versionv")
        || (!app.is_empty() && (prefix == app || prefix == format!("{app}v")));
    if !ok {
        return None;
    }
    plain_version(&tag[i..])
}

/// The version part of a tag, if it is only a version: numbers, plus
/// pre-release words (`-beta.2`, `rc1`). A trailing `-stable`, `-release`
/// or `-final` is dropped (`4.3-stable` → `4.3`). Anything else
/// (`2.0.0-windows`, `1.4-cli`) names a variant or another product, so the
/// tag isn't trusted.
pub fn plain_version(v: &str) -> Option<String> {
    let mut v = v.trim();
    // Checked first: the suffix handling below slices by byte offsets.
    if !v.is_ascii() {
        return None;
    }
    for suffix in ["-stable", "-release", "-final", ".stable", ".final"] {
        if v.len() > suffix.len() && v[v.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
            v = &v[..v.len() - suffix.len()];
        }
    }
    if v.is_empty() || !v.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let only_versionish = v
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| !w.is_empty())
        .all(version::looks_prerelease);
    let allowed_chars = v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    (only_versionish && allowed_chars).then(|| v.to_string())
}

/// `desktop-v2025.1.0` → (`desktop-v`, `2025.1.0`): the text before the
/// first digit, and the rest.
pub fn split_tag(tag: &str) -> Option<(&str, &str)> {
    let i = tag.find(|c: char| c.is_ascii_digit())?;
    let v = tag[i..].trim();
    (!v.is_empty()).then(|| (&tag[..i], v))
}

/// The version in a tag. With `prefix` (from the built-in list, for
/// repositories that publish several products), the tag must start with it;
/// otherwise the rules of [`version_from_tag`] apply.
pub fn tag_version(tag: &str, app_name: &str, prefix: Option<&str>) -> Option<String> {
    match prefix {
        Some(p) => {
            let (pre, v) = split_tag(tag)?;
            if !pre.eq_ignore_ascii_case(p) {
                return None;
            }
            plain_version(v)
        }
        None => version_from_tag(tag, app_name),
    }
}

/// Where `/releases/latest` redirected: `Some(Some(tag))` for a release page,
/// `Some(None)` when the repository has no "latest" release (GitHub sends
/// you to the release list), `None` for anything else.
pub fn tag_from_final_url(final_url: &str, repo: &str) -> Option<Option<String>> {
    let base = format!("https://github.com/{repo}/releases");
    let rest = final_url.split(['?', '#']).next()?;
    let rest = rest.strip_prefix(&base).or_else(|| {
        // GitHub may answer with the repository's canonical capitalisation.
        rest.to_lowercase()
            .starts_with(&base.to_lowercase())
            .then(|| &rest[base.len()..])
    })?;
    if rest.is_empty() || rest == "/" {
        return Some(None);
    }
    let tag = rest.strip_prefix("/tag/")?;
    let tag = percent_decode(tag.trim_end_matches('/'));
    (!tag.is_empty()).then_some(Some(tag))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Compare the installed version with a release tag.
pub fn release_verdict(installed: Option<&str>, tag: &str, app_name: &str, prefix: Option<&str>) -> CheckResult {
    let Some(latest) = tag_version(tag, app_name, prefix) else {
        return CheckResult::Unknown {
            reason: format!(
                "The repository's newest release is tagged “{tag}”, which doesn't look like a version of this app (the repository may publish several products)."
            ),
        };
    };
    let Some(installed) = installed.map(str::trim).filter(|v| !v.is_empty()) else {
        return CheckResult::Unknown {
            reason: "The app doesn't say which version it is.".into(),
        };
    };
    if !same_magnitude(installed, &latest) {
        return CheckResult::Unknown {
            reason: format!(
                "The app's version ({installed}) and the release tag ({tag}) are numbered differently, so they can't be compared."
            ),
        };
    }
    match version::compare(VersionScheme::Generic, installed, &latest) {
        Some(Ordering::Less) => CheckResult::Outdated {
            available: latest,
            security: None,
        },
        Some(Ordering::Greater) if version::looks_prerelease(installed) => crate::util::prerelease_ahead(installed, &latest),
        Some(_) => CheckResult::Current { available: Some(latest) },
        None => CheckResult::Unknown {
            reason: format!("Couldn't compare {installed} with the release tag {tag}."),
        },
    }
}

// ---------------------------------------------------------------- Built-in list

/// One app on the built-in list: where a popular app publishes its releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownApp {
    pub name: String,
    /// `owner/repo`.
    pub repo: String,
    /// The `.app` file name, e.g. `Maccy.app`.
    pub app: String,
    /// Bundle identifiers of the app; one must match the installed app.
    pub bundle_ids: Vec<String>,
    /// Tag text before the version when it isn't `v` or nothing, for
    /// repositories that publish several products (e.g. `desktop-v`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_prefix: Option<String>,
    /// Where the entry comes from. `homebrew:<cask>` entries are refreshed by
    /// the `gen_github_apps` example; anything else is kept as written.
    pub source: String,
}

/// The file format of `data/github-apps.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownAppsFile {
    pub about: Vec<String>,
    pub updated: String,
    pub apps: Vec<KnownApp>,
}

pub const KNOWN_APPS_JSON: &str = include_str!("../data/github-apps.json");

/// The built-in list (empty if the embedded file doesn't parse; a test makes
/// sure it does).
pub fn known_apps() -> &'static [KnownApp] {
    static LIST: OnceLock<Vec<KnownApp>> = OnceLock::new();
    LIST.get_or_init(|| {
        serde_json::from_str::<KnownAppsFile>(KNOWN_APPS_JSON)
            .map(|f| f.apps)
            .unwrap_or_default()
    })
}

/// The built-in entry for an installed app: same `.app` name and one of the
/// entry's bundle identifiers, or nothing.
pub fn find_known<'a>(list: &'a [KnownApp], app_file_name: &str, bundle_id: Option<&str>) -> Option<&'a KnownApp> {
    let bid = bundle_id?;
    list.iter()
        .find(|k| k.app.eq_ignore_ascii_case(app_file_name) && k.bundle_ids.iter().any(|b| b.eq_ignore_ascii_case(bid)))
}

// ---------------------------------------------------------------- Suggestions

/// Repositories the app names itself, best first. Only suggestions: the
/// person confirms before anything is checked.
pub fn suggest_repos(app: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let name = app.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let plist = crate::util::read_small_bytes(&app.join("Contents/Info.plist"), 8 * 1024 * 1024)
        .ok()
        .and_then(|b| plist::Value::from_reader(std::io::Cursor::new(b)).ok());
    let dict = plist.as_ref().and_then(|p| p.as_dictionary());
    let get = |k: &str| dict.and_then(|d| d.get(k)).and_then(|v| v.as_string()).map(str::to_string);
    // 1. `io.github.owner.repo` (GitHub Pages naming).
    if let Some(bid) = get("CFBundleIdentifier") {
        let parts: Vec<&str> = bid.split('.').collect();
        if parts.len() >= 4
            && matches!(
                (parts[0].to_lowercase().as_str(), parts[1].to_lowercase().as_str()),
                ("io", "github") | ("com", "github")
            )
            && let Some(r) = parse_repo(&format!("{}/{}", parts[2], parts[3]))
        {
            out.push(r);
        }
    }
    // 2. github.com addresses inside the app's own executable whose repository
    //    name resembles the app's (libraries' addresses don't).
    // The executable must be a file name inside the app's own MacOS folder.
    let exe = get("CFBundleExecutable")
        .filter(|e| !e.is_empty() && e != "." && e != ".." && !e.contains(['/', '\\', '\0']))
        .map(|e| app.join("Contents/MacOS").join(e))
        .filter(|p| match (std::fs::canonicalize(p), std::fs::canonicalize(app)) {
            (Ok(real), Ok(root)) => real.starts_with(root),
            _ => false,
        });
    if let Some(exe) = exe {
        let app_sq = squash(&name);
        let mut found: Vec<(usize, String)> = Vec::new();
        scan_github_addresses(&exe, &mut |repo| {
            let r_sq = squash(repo.split('/').nth(1).unwrap_or(""));
            // Same name give or take a short word ("mac-", "-app"): strings
            // in a binary often run together, and libraries with a longer
            // name are someone else's code.
            let similar = app_sq.len() >= 3
                && r_sq.len() >= 3
                && r_sq.len().abs_diff(app_sq.len()) <= 4
                && (r_sq.contains(&app_sq) || app_sq.contains(&r_sq));
            // Bounded: a binary can name thousands of repositories.
            if similar && found.len() < 64 && !found.iter().any(|(_, f)| f.eq_ignore_ascii_case(&repo)) {
                // Closer names rank first.
                found.push((r_sq.len().abs_diff(app_sq.len()), repo));
            }
        });
        found.sort();
        for (_, r) in found {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&r)) {
                out.push(r);
            }
        }
    }
    out.truncate(3);
    out
}

/// The `owner/repo` at the start of `data` (the bytes after "github.com/"),
/// also for API addresses (`repos/owner/repo/…`).
fn repo_after(data: &[u8]) -> Option<String> {
    let tail: String = data
        .iter()
        .take(160)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
        .map(|&b| b as char)
        .collect();
    let mut segs = tail.split('/');
    let mut o = segs.next()?;
    if o == "repos" {
        o = segs.next()?;
    }
    parse_repo(&format!("{o}/{}", segs.next()?))
}

/// Call `f` with every `owner/repo` that follows "github.com/" in a file.
/// Read in chunks: app executables can be hundreds of megabytes.
fn scan_github_addresses(path: &Path, f: &mut dyn FnMut(String)) {
    const PAT: &[u8] = b"github.com/";
    const CHUNK: usize = 8 * 1024 * 1024;
    /// Bytes kept from one chunk to the next, so an address that straddles
    /// the boundary is seen whole.
    const OVERLAP: usize = 192;
    const MAX_BYTES: u64 = 1024 * 1024 * 1024;
    // Only a regular file: opening a FIFO would wait for a writer.
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return };
    let finder = memchr::memmem::Finder::new(PAT);
    let mut buf = vec![0u8; CHUNK + OVERLAP];
    let mut len = 0usize;
    let mut read_total = 0u64;
    loop {
        // A read error ends the scan like the end of the file does.
        let n: usize = file.read(&mut buf[len..]).unwrap_or_default();
        read_total += n as u64;
        len += n;
        let at_end = n == 0 || read_total >= MAX_BYTES;
        if !at_end && len < buf.len() {
            continue; // fill the buffer first
        }
        // Matches starting in the overlap are left for the next round,
        // unless this is the end of the file.
        let limit = if at_end { len } else { len - OVERLAP };
        for pos in finder.find_iter(&buf[..len]) {
            if pos >= limit {
                break;
            }
            if let Some(repo) = repo_after(&buf[pos + PAT.len()..len]) {
                f(repo);
            }
        }
        if at_end {
            break;
        }
        buf.copy_within(limit..len, 0);
        len -= limit;
    }
}

// ---------------------------------------------------------------- Adapter

pub struct GitHubReleases {
    /// Online checks for app feeds are allowed (Settings).
    pub enabled: bool,
    /// Lowercased bundle identifier → `owner/repo`.
    pub repos: BTreeMap<String, String>,
    /// Override roots (tests). Empty = [`default_roots`].
    pub roots: Vec<PathBuf>,
}

/// Why an app is checked against a repository.
#[derive(Debug, Clone)]
enum Origin {
    /// The person linked it.
    Linked(String),
    /// UpdateDeck's built-in list.
    Known(KnownApp),
}

impl Origin {
    fn repo(&self) -> &str {
        match self {
            Origin::Linked(r) => r,
            Origin::Known(k) => &k.repo,
        }
    }
}

fn check_app(path: &Path, info: &BundleInfo, origin: &Origin, http: &Http) -> Observation {
    let repo = origin.repo();
    let prefix = match origin {
        Origin::Known(k) => k.tag_prefix.as_deref(),
        Origin::Linked(_) => None,
    };
    let path_str = path.to_string_lossy().to_string();
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let mut o = Observation::new(SourceId::GitHubReleases, path_str.clone(), name.clone());
    o.kind = "App".into();
    o.installed_version = info.version().map(str::to_string);
    o.location = Some(path_str.clone());
    o.identity.push(IdentityKey::InstallPath(normalize_path(&path_str)));
    if let Some(id) = &info.bundle_id {
        o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
    }
    let repo_url = format!("https://github.com/{repo}");
    o.links.push(Link::new("Repository on GitHub", repo_url.clone()));
    match origin {
        Origin::Linked(_) => o.notes.push(format!(
            "You linked this app to github.com/{repo}. UpdateDeck compares it with the newest published release there."
        )),
        Origin::Known(k) => {
            o.secondary = true;
            o.notes.push(format!(
                "{} publishes its releases at github.com/{repo} (UpdateDeck's built-in list of popular apps; entry from {}). UpdateDeck compares this copy with the newest published release there. You can link a different repository in the details panel.",
                k.name, k.source
            ));
        }
    }
    let latest_url = format!("{repo_url}/releases/latest");
    o.check = match http.final_url(&latest_url) {
        Err(NetError::Status(404)) => CheckResult::Unknown {
            reason: format!("github.com/{repo} wasn't found (it may be private, renamed or deleted)."),
        },
        Err(NetError::Status(429)) => CheckResult::Unknown {
            reason: "GitHub asked UpdateDeck to slow down (HTTP 429); try again in a few minutes.".into(),
        },
        Err(e) => CheckResult::Unknown {
            reason: format!("Couldn't reach github.com/{repo}: {e}."),
        },
        Ok(final_url) => match tag_from_final_url(&final_url, repo) {
            Some(Some(tag)) => {
                o.links.push(Link::new(format!("Release {tag}"), final_url.clone()));
                release_verdict(info.short_version.as_deref(), &tag, &name, prefix)
            }
            Some(None) => CheckResult::Unknown {
                reason: format!("github.com/{repo} has no published release marked “latest”."),
            },
            None => CheckResult::Unknown {
                reason: format!("GitHub sent the release check to an unexpected page ({final_url})."),
            },
        },
    };
    o.action = Some(match &o.check {
        CheckResult::Current { .. } => NextAction::none(),
        CheckResult::Outdated { .. } if info.has_sparkle || info.has_squirrel => NextAction::new(
            ActionKind::BuiltInUpdater,
            format!("Open {name} and use its “Check for Updates”"),
        ),
        CheckResult::Outdated { available, .. } => NextAction::new(
            ActionKind::Manual,
            format!("Download {available} from the app's GitHub releases"),
        )
        .url(Link::new("Open the release", latest_url.clone())),
        _ => NextAction::new(ActionKind::Manual, "Check the app's GitHub releases")
            .url(Link::new("Open releases", format!("{repo_url}/releases"))),
    });
    o
}

impl SourceAdapter for GitHubReleases {
    fn id(&self) -> SourceId {
        SourceId::GitHubReleases
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(45)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        if !cfg!(target_os = "macos") {
            return Err(AdapterError::Unavailable(
                "GitHub releases are only checked on macOS so far".into(),
            ));
        }
        if !self.enabled {
            return Err(AdapterError::Unavailable(
                "online checks for app feeds are turned off in Settings".into(),
            ));
        }
        let roots = if self.roots.is_empty() {
            default_roots()
        } else {
            self.roots.clone()
        };
        let known = known_apps();
        let (mut linked, mut listed) = (0, 0);
        let apps: Vec<(PathBuf, BundleInfo, Origin)> = list_bundles(&roots)
            .into_iter()
            .filter_map(|p| {
                let info = read_bundle(&p)?;
                let bid = info.bundle_id.clone()?;
                if info.mas_receipt || bid.starts_with("com.apple.") {
                    return None;
                }
                // The person's own link wins.
                if let Some(repo) = self.repos.get(&bid.to_lowercase()) {
                    linked += 1;
                    return Some((p, info, Origin::Linked(repo.clone())));
                }
                // The built-in list only for apps without a feed of their
                // own: the app's feed is the authority when it has one.
                let has_feed = info.sparkle_feed.is_some() || p.join("Contents/Resources/app-update.yml").is_file();
                if has_feed {
                    return None;
                }
                let file = p.file_name()?.to_string_lossy().to_string();
                let k = find_known(known, &file, Some(&bid))?.clone();
                listed += 1;
                Some((p, info, Origin::Known(k)))
            })
            .collect();
        if apps.is_empty() {
            return Err(AdapterError::Unavailable(format!(
                "no installed app is linked to a GitHub repository or on the built-in list of {} apps",
                known.len()
            )));
        }
        ctx.progress(format!("Checking {} GitHub repositories…", apps.len()));
        let http = Http::new(Duration::from_secs(15));
        let results = crate::net::map_parallel(&apps, 4, ctx, |(p, info, origin)| check_app(p, info, origin, &http));
        ctx.check_cancelled()?;
        let observations: Vec<Observation> = results.into_iter().flatten().collect();
        let notes = vec![format!(
            "{linked} apps you linked, {listed} from the built-in list of {} popular apps.",
            known.len()
        )];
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

    #[test]
    fn repo_input() {
        assert_eq!(parse_repo("tobi/disktree").as_deref(), Some("tobi/disktree"));
        assert_eq!(
            parse_repo(" https://github.com/tobi/disktree/releases/tag/v1 ").as_deref(),
            Some("tobi/disktree")
        );
        assert_eq!(parse_repo("github.com/o/r.git").as_deref(), Some("o/r"));
        assert_eq!(parse_repo("o/r/extra"), None);
        assert_eq!(parse_repo("https://gitlab.com/o/r"), None);
        assert_eq!(parse_repo("o r/x"), None);
        assert_eq!(parse_repo("justone"), None);
        assert_eq!(parse_repo("https://gitlab.example/internal-tool"), None);
        assert_eq!(parse_repo("github.com/apps/claude"), None);
    }

    #[test]
    fn tags() {
        assert_eq!(version_from_tag("v0.11.0", "disktree").as_deref(), Some("0.11.0"));
        assert_eq!(version_from_tag("1.2", "X").as_deref(), Some("1.2"));
        assert_eq!(version_from_tag("release-2.0", "X").as_deref(), Some("2.0"));
        assert_eq!(version_from_tag("Mac-Setup-v6.1.0", "Mac Setup").as_deref(), Some("6.1.0"));
        assert_eq!(version_from_tag("cua-spaces-v0.41.71", "CuaDriver"), None);
        assert_eq!(version_from_tag("nightly", "X"), None);
        assert_eq!(version_from_tag("4.3-stable", "Godot").as_deref(), Some("4.3"));
        assert_eq!(version_from_tag("v1.5.0-rc.1", "X").as_deref(), Some("1.5.0-rc.1"));
        assert_eq!(version_from_tag("v2.0.0-windows", "X"), None, "a platform variant");
        assert_eq!(version_from_tag("v1.4-cli", "X"), None);
        assert_eq!(version_from_tag("v1.2-é", "X"), None, "no panic on non-ASCII");
        assert_eq!(version_from_tag("v1.2.3-ステーブル", "X"), None);
        assert_eq!(plain_version("é-stable"), None);
        assert_eq!(tag_version("desktop-v2025.1.0-linux", "X", Some("desktop-v")), None);
    }

    #[test]
    fn redirects() {
        let r = "tobi/disktree";
        assert_eq!(
            tag_from_final_url("https://github.com/tobi/disktree/releases/tag/v0.11.0", r),
            Some(Some("v0.11.0".into()))
        );
        assert_eq!(
            tag_from_final_url("https://github.com/Tobi/DiskTree/releases/tag/app%40v1.0", r),
            Some(Some("app@v1.0".into()))
        );
        assert_eq!(tag_from_final_url("https://github.com/tobi/disktree/releases", r), Some(None));
        assert_eq!(tag_from_final_url("https://github.com/login", r), None);
    }

    #[test]
    fn verdicts() {
        assert_eq!(
            release_verdict(Some("0.11.0"), "v0.12.1", "disktree", None),
            CheckResult::Outdated {
                available: "0.12.1".into(),
                security: None
            }
        );
        assert!(matches!(
            release_verdict(Some("0.11.0"), "v0.11.0", "disktree", None),
            CheckResult::Current { .. }
        ));
        assert!(matches!(
            release_verdict(Some("0.38.0"), "cua-spaces-v0.41.71", "CuaDriver", None),
            CheckResult::Unknown { .. }
        ));
        assert!(matches!(
            release_verdict(Some("2026.1"), "v1.2", "X", None),
            CheckResult::Unknown { .. }
        ));
        assert!(matches!(
            release_verdict(None, "v1.2", "X", None),
            CheckResult::Unknown { .. }
        ));
    }

    #[test]
    fn suggestions_from_bundle_id_and_binary() {
        let dir = std::env::temp_dir().join(format!("updatedeck-gh-{}", std::process::id()));
        let app = dir.join("Disk Tree.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.github.tobi.disktree</string>
<key>CFBundleExecutable</key><string>disktree</string></dict></plist>"#,
        )
        .unwrap();
        // A library address (ignored: unrelated name) and the app's own.
        std::fs::write(
            app.join("Contents/MacOS/disktree"),
            b"\x00https://github.com/serde-rs/json/issues\x00https://api.github.com/repos/someone/disk-tree/releases/latest\x00",
        )
        .unwrap();
        assert_eq!(
            suggest_repos(&app),
            vec!["tobi/disktree".to_string(), "someone/disk-tree".to_string()]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn built_in_list_parses_and_is_well_formed() {
        let list = known_apps();
        assert!(!list.is_empty(), "data/github-apps.json didn't parse");
        for k in list {
            assert_eq!(parse_repo(&k.repo).as_deref(), Some(k.repo.as_str()), "{k:?}");
            assert!(k.app.to_lowercase().ends_with(".app"), "{k:?}");
            assert!(!k.bundle_ids.is_empty(), "{k:?}");
            assert!(!k.source.is_empty(), "{k:?}");
        }
        // One entry per app.
        let mut seen = std::collections::HashSet::new();
        for k in list {
            assert!(seen.insert(k.app.to_lowercase()), "duplicate app {}", k.app);
        }
    }

    #[test]
    fn known_app_matching_and_prefixes() {
        let list = vec![KnownApp {
            name: "Bitwarden".into(),
            repo: "bitwarden/clients".into(),
            app: "Bitwarden.app".into(),
            bundle_ids: vec!["com.bitwarden.desktop".into()],
            tag_prefix: Some("desktop-v".into()),
            source: "test".into(),
        }];
        assert!(find_known(&list, "bitwarden.app", Some("com.bitwarden.desktop")).is_some());
        assert!(find_known(&list, "Bitwarden.app", Some("com.example.other")).is_none());
        assert!(find_known(&list, "Other.app", Some("com.bitwarden.desktop")).is_none());
        // The monorepo's latest release is for another product: not trusted.
        assert!(matches!(
            release_verdict(Some("2025.1.0"), "cli-v2025.2.0", "Bitwarden", Some("desktop-v")),
            CheckResult::Unknown { .. }
        ));
        assert!(matches!(
            release_verdict(Some("2025.1.0"), "desktop-v2025.2.0", "Bitwarden", Some("desktop-v")),
            CheckResult::Outdated { .. }
        ));
        assert_eq!(split_tag("v1.2"), Some(("v", "1.2")));
    }
}
