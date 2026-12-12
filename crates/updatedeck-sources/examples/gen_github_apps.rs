//! Refresh UpdateDeck's built-in list of popular GitHub-hosted apps
//! (`data/github-apps.json`).
//!
//! `cargo run -p updatedeck-sources --example gen_github_apps [-- --min-installs 2000] [--write]`
//!
//! Candidates are Homebrew casks that download from a GitHub repository's
//! releases, install exactly one app, name its bundle identifier, and have at
//! least `--min-installs` installs in the last year (Homebrew's public
//! analytics). Each candidate is kept only if the repository's newest release
//! *today* is a version of that app: its tag parses and is the version
//! Homebrew lists, or newer. That filters out repositories whose latest
//! release is another product or has no Mac app.
//!
//! Entries whose `source` doesn't start with `homebrew:` were added by hand
//! and are kept unchanged. Without `--write` nothing is written.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::Duration;

use updatedeck_core::model::VersionScheme;
use updatedeck_core::version;
use updatedeck_sources::catalog::{self, CaskEntry, Platform};
use updatedeck_sources::github::{self, KnownApp, KnownAppsFile};
use updatedeck_sources::net::Http;
use updatedeck_sources::util::same_magnitude;

const ANALYTICS_URL: &str = "https://formulae.brew.sh/api/analytics/cask-install/homebrew-cask/365d.json";
const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data/github-apps.json");

fn bundle_ids(e: &CaskEntry) -> Vec<String> {
    if !e.quit_ids.is_empty() {
        return e.quit_ids.clone();
    }
    // The catalog's ids include file names from the cask's zap list
    // (`md.obsidian.plist`) next to their stems (`md.obsidian`); keep the
    // stems. Extra ids are harmless: an app must match its `.app` name too.
    const FILE_TYPES: [&str; 11] = [
        "plist",
        "savedstate",
        "sfl",
        "sfl2",
        "sfl3",
        "sfl4",
        "binarycookies",
        "json",
        "log",
        "db",
        "sqlite",
    ];
    e.ids
        .iter()
        .filter(|i| {
            let last = i.rsplit('.').next().unwrap_or("");
            i.contains('.') && !FILE_TYPES.contains(&last) && !i.starts_with("com.apple.") && !i.contains(['*', ' ', '/'])
        })
        .cloned()
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let write = args.iter().any(|a| a == "--write");
    let min: u64 = args
        .iter()
        .position(|a| a == "--min-installs")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);

    let existing: Option<KnownAppsFile> = std::fs::read_to_string(FILE).ok().and_then(|t| serde_json::from_str(&t).ok());
    let http = Http::new(Duration::from_secs(90));

    eprintln!("Downloading Homebrew's cask catalog and install analytics…");
    let body = http.get_text(catalog::CATALOG_URL, 128 * 1024 * 1024).expect("catalog").body;
    // The list is about Apple silicon on current macOS, like the catalog's
    // top-level fields.
    let platform = Platform {
        arm64: true,
        macos: Some("26.0".into()),
    };
    let entries = catalog::parse_catalog(&body, &platform).expect("catalog parse");
    drop(body);
    let analytics: serde_json::Value =
        serde_json::from_str(&http.get_text(ANALYTICS_URL, 32 * 1024 * 1024).expect("analytics").body).expect("analytics JSON");
    let mut installs: HashMap<String, u64> = HashMap::new();
    if let Some(map) = analytics.get("formulae").and_then(|v| v.as_object()) {
        for (token, rows) in map {
            let n: u64 = rows
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r.get("count")?.as_str()?.replace(',', "").parse::<u64>().ok())
                .sum();
            installs.insert(token.clone(), n);
        }
    }

    let mut candidates: Vec<(u64, CaskEntry, Vec<String>)> = entries
        .into_iter()
        .filter(|e| e.github_repo.is_some() && !e.token.contains('@') && !e.deprecated && e.app_names.len() == 1)
        .filter_map(|e| {
            let n = *installs.get(&e.token)?;
            let ids = bundle_ids(&e);
            (n >= min && !ids.is_empty()).then_some((n, e, ids))
        })
        .collect();
    candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
    eprintln!(
        "{} candidates with at least {min} installs a year; checking their latest releases…",
        candidates.len()
    );

    let next = AtomicUsize::new(0);
    let accepted: Mutex<Vec<KnownApp>> = Mutex::new(Vec::new());
    let rejected: Mutex<Vec<String>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, AtomicOrdering::Relaxed);
                    let Some((_, e, ids)) = candidates.get(i) else { break };
                    let repo = e.github_repo.clone().unwrap();
                    let name = e.name.clone().unwrap_or_else(|| e.token.clone());
                    let reject = |why: String| rejected.lock().unwrap().push(format!("{} ({repo}): {why}", e.token));
                    let url = format!("https://github.com/{repo}/releases/latest");
                    let tag = match http.final_url(&url).map(|u| github::tag_from_final_url(&u, &repo)) {
                        Ok(Some(Some(tag))) => tag,
                        Ok(_) => {
                            reject("no latest release".into());
                            continue;
                        }
                        Err(err) => {
                            reject(format!("{err}"));
                            continue;
                        }
                    };
                    let Some((pre, raw)) = github::split_tag(&tag) else {
                        reject(format!("tag {tag} has no version"));
                        continue;
                    };
                    // The same rule the check uses at run time.
                    let Some(v) = github::plain_version(raw) else {
                        reject(format!("tag {tag} isn't a plain version"));
                        continue;
                    };
                    let v = v.as_str();
                    let cask_v = e.marketing_version();
                    let ok = same_magnitude(v, cask_v)
                        && matches!(
                            version::compare(VersionScheme::Generic, v, cask_v),
                            Some(Ordering::Equal | Ordering::Greater)
                        );
                    if !ok {
                        reject(format!("latest tag {tag} isn't Homebrew's {cask_v} or newer"));
                        continue;
                    }
                    let tag_prefix = match github::version_from_tag(&tag, &name) {
                        Some(_) => None,
                        // A monorepo's "latest" may be another product's
                        // release (`web-v…`, `iOS-…`, `core@…`): keep a
                        // prefix only when it plainly names the Mac app.
                        None if desktop_prefix(pre, &name) => Some(pre.to_string()),
                        None => {
                            reject(format!("latest tag {tag} may be another product's"));
                            continue;
                        }
                    };
                    let file = &e.app_names[0];
                    let app = if file.eq_ignore_ascii_case(&format!("{name}.app")) {
                        format!("{name}.app")
                    } else {
                        file.clone()
                    };
                    accepted.lock().unwrap().push(KnownApp {
                        name,
                        repo,
                        app,
                        bundle_ids: ids.clone(),
                        tag_prefix,
                        source: format!("homebrew:{}", e.token),
                    });
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
        }
    });

    let mut accepted = accepted.into_inner().unwrap();
    let mut rejected = rejected.into_inner().unwrap();
    rejected.sort();
    // Keep hand-written entries; they win over generated ones for the same app.
    let manual: Vec<KnownApp> = existing
        .as_ref()
        .map(|f| {
            f.apps
                .iter()
                .filter(|a| !a.source.starts_with("homebrew:"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let manual_apps: HashSet<String> = manual.iter().map(|a| a.app.to_lowercase()).collect();
    accepted.retain(|a| !manual_apps.contains(&a.app.to_lowercase()));
    let mut seen = HashSet::new();
    accepted.retain(|a| seen.insert(a.app.to_lowercase()));
    let generated = accepted.len();
    accepted.extend(manual.iter().cloned());
    accepted.sort_by_key(|a| a.name.to_lowercase());

    for r in &rejected {
        eprintln!("  skipped {r}");
    }
    eprintln!(
        "{generated} verified from Homebrew + {} kept by hand = {} apps; {} skipped.",
        manual.len(),
        accepted.len(),
        rejected.len()
    );
    let file = KnownAppsFile {
        about: existing.map(|f| f.about).unwrap_or_default(),
        updated: updatedeck_core::timefmt::utc(updatedeck_core::model::now_unix())
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_string(),
        apps: accepted,
    };
    let text = serde_json::to_string_pretty(&file).expect("serialize") + "\n";
    if write {
        std::fs::write(FILE, text).expect("write");
        eprintln!("wrote {FILE}");
    } else {
        eprintln!("dry run: add --write to update {FILE}");
    }
}

/// Whether a tag prefix names the desktop app: `desktop-v`, `mac-`,
/// `production/`, `reader-desktop-v`; not `web-v`, `iOS-` or `core@`.
fn desktop_prefix(prefix: &str, app_name: &str) -> bool {
    let squash = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let mut rest = squash(prefix);
    let app = squash(app_name);
    if !app.is_empty() {
        rest = rest.replacen(&app, "", 1);
    }
    let rest = rest.strip_suffix('v').unwrap_or(&rest);
    matches!(
        rest,
        "desktop" | "mac" | "macos" | "osx" | "app" | "production" | "stable" | "release"
    ) || rest.ends_with("desktop")
        || rest.ends_with("macos")
}
