//! Is a newer UpdateDeck out? Reads the public releases feed of UpdateDeck's
//! own GitHub repository (Atom, no API token or rate limit) and compares
//! release tags with the running version by SemVer rules.
//!
//! * A stable build only hears about stable releases. A pre-release build
//!   (`0.2.0-beta.1`) also hears about newer pre-releases.
//! * Only tags that are plain SemVer (`v1.2.3`, `v1.2.3-beta.1`) count, and
//!   the release link is built from the tag, so the URL UpdateDeck opens is
//!   always on github.com under this repository.
//! * Nothing about the computer or its apps is sent. UpdateDeck never
//!   downloads or installs the update; the person does.

use std::time::Duration;

use updatedeck_core::model::VersionScheme;
use updatedeck_core::version;

use crate::net::Http;

/// The repository releases are published to.
pub const REPOSITORY: &str = "usmslm102/UpdateDeck";

/// The running version (from Cargo.toml).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppUpdate {
    /// `1.2.3` or `1.2.3-beta.1` (no `v`).
    pub version: String,
    /// The release page on github.com.
    pub url: String,
}

pub fn releases_feed_url() -> String {
    format!("https://github.com/{REPOSITORY}/releases.atom")
}

pub fn release_url(version: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/v{version}")
}

/// Whether `v` is a SemVer version made only of characters that are safe in
/// a URL path (`1.2.3`, `1.2.3-rc.1`, `1.2.3+build.5`).
fn plain_semver(v: &str) -> bool {
    v.len() <= 64
        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        && v.split(['-', '+']).next().is_some_and(|core| {
            core.split('.').count() == 3
                && core
                    .split('.')
                    .all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
        && version::compare(VersionScheme::SemVer, v, v).is_some()
}

/// The newest release in a releases feed that is newer than `current`, if
/// any. Release tags come from the feed's `…/releases/tag/<tag>` links.
pub fn newest_release(atom: &str, current: &str) -> Option<AppUpdate> {
    let marker = format!("github.com/{REPOSITORY}/releases/tag/");
    let marker = marker.to_ascii_lowercase();
    let lower = atom.to_ascii_lowercase();
    let wants_prereleases = version::is_prerelease(VersionScheme::SemVer, current);
    let mut best: Option<String> = None;
    let mut from = 0;
    while let Some(i) = lower[from..].find(&marker).map(|i| from + i) {
        let start = i + marker.len();
        let end = atom[start..]
            .find(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '&' | '?' | '#') || c.is_whitespace())
            .map_or(atom.len(), |j| start + j);
        from = end;
        let Some(v) = atom[start..end].strip_prefix(['v', 'V']) else {
            continue;
        };
        if !plain_semver(v) || (!wants_prereleases && version::is_prerelease(VersionScheme::SemVer, v)) {
            continue;
        }
        let newer_than = |a: &str, b: &str| version::compare(VersionScheme::SemVer, a, b) == Some(std::cmp::Ordering::Greater);
        if newer_than(v, current) && best.as_deref().is_none_or(|b| newer_than(v, b)) {
            best = Some(v.to_string());
        }
    }
    best.map(|version| AppUpdate {
        url: release_url(&version),
        version,
    })
}

/// Reads the releases feed and returns a newer release, if there is one.
pub fn check(current: &str) -> Result<Option<AppUpdate>, String> {
    let feed = Http::new(Duration::from_secs(15))
        .get_text(&releases_feed_url(), 2 * 1024 * 1024)
        .map_err(|e| format!("GitHub couldn't be reached: {e}"))?;
    Ok(newest_release(&feed.body, current))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(tags: &[&str]) -> String {
        let entries: String = tags
            .iter()
            .map(|t| {
                format!(
                    "<entry><id>tag:github.com,2008:Repository/1/{t}</id>\
                     <link rel=\"alternate\" type=\"text/html\" href=\"https://github.com/{REPOSITORY}/releases/tag/{t}\"/>\
                     <title>UpdateDeck {t}</title></entry>"
                )
            })
            .collect();
        format!("<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\">{entries}</feed>")
    }

    #[test]
    fn stable_builds_hear_about_stable_releases() {
        let f = feed(&["v0.3.0-beta.1", "v0.2.1", "v0.2.0", "v0.1.0"]);
        let u = newest_release(&f, "0.2.0").unwrap();
        assert_eq!(u.version, "0.2.1");
        assert_eq!(u.url, format!("https://github.com/{REPOSITORY}/releases/tag/v0.2.1"));
        assert_eq!(newest_release(&f, "0.2.1"), None, "up to date");
        assert_eq!(newest_release(&f, "0.9.0"), None, "running a newer build");
    }

    #[test]
    fn prerelease_builds_also_hear_about_prereleases() {
        let f = feed(&["v0.1.0-alpha.2", "v0.1.0-alpha.1"]);
        assert_eq!(newest_release(&f, "0.1.0-alpha.1").unwrap().version, "0.1.0-alpha.2");
        // The final release beats any of its pre-releases.
        let f = feed(&["v0.1.0", "v0.1.0-rc.1"]);
        assert_eq!(newest_release(&f, "0.1.0-alpha.2").unwrap().version, "0.1.0");
        assert_eq!(newest_release(&feed(&["v0.1.0-alpha.2"]), "0.1.0"), None);
    }

    #[test]
    fn odd_tags_and_other_repositories_are_ignored() {
        let f = format!(
            "{}<link href=\"https://github.com/someone/else/releases/tag/v9.0.0\"/>",
            feed(&["nightly", "v1.0", "v2.0.0;rm", "v2.0.0%2F", "v3.0.0/evil", "v0.0.9"])
        );
        assert_eq!(newest_release(&f, "0.1.0"), None, "{f}");
        assert_eq!(newest_release("not a feed", "0.1.0"), None);
        assert_eq!(newest_release(&feed(&["v1.0.0"]), "garbage"), None);
    }
}
