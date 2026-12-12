//! Mac App Store: current store versions for apps installed from the App Store.
//!
//! Apps with an App Store receipt are looked up by bundle id with Apple's
//! public lookup service (one request for all of them, in the store country
//! of this Mac's region). Only Mac listings (`mac-software`) are compared: a
//! listing shared with iPhone/iPad carries the iOS version, which isn't proof
//! about the Mac app, so it is shown but never trusted.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;
use updatedeck_core::version;

use crate::mac_apps::{BundleInfo, default_roots, list_bundles, read_bundle};
use crate::net::{Http, MAX_BODY};
use crate::util::{normalize_path, same_magnitude};

const LOOKUP: &str = "https://itunes.apple.com/lookup";

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub track_name: Option<String>,
    #[serde(default)]
    pub track_view_url: Option<String>,
    #[serde(default)]
    pub release_notes: Option<String>,
    #[serde(default)]
    pub current_version_release_date: Option<String>,
    #[serde(default)]
    pub minimum_os_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LookupResponse {
    #[serde(default)]
    results: Vec<Listing>,
}

pub fn parse_lookup(json: &str) -> Result<Vec<Listing>, String> {
    serde_json::from_str::<LookupResponse>(json)
        .map(|r| r.results)
        .map_err(|e| format!("unexpected answer from the App Store ({e})"))
}

/// Store country from a locale like "en_IN" or "de-DE_u_…" → "in" / "de".
pub fn country_from_locale(locale: &str) -> Option<String> {
    let region = locale
        .split(['_', '-', '@'])
        .skip(1)
        .find(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()))?;
    Some(region.to_ascii_lowercase())
}

fn mac_country() -> Option<String> {
    let path = dirs::home_dir()?.join("Library/Preferences/.GlobalPreferences.plist");
    let v = plist::Value::from_file(path).ok()?;
    let locale = v.as_dictionary()?.get("AppleLocale")?.as_string()?.to_string();
    country_from_locale(&locale)
}

pub fn lookup_url(bundle_ids: &[&str], country: Option<&str>) -> String {
    let ids: Vec<String> = bundle_ids
        .iter()
        .map(|id| {
            id.chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                .collect()
        })
        .collect();
    let mut url = format!("{LOOKUP}?bundleId={}", ids.join(","));
    if let Some(c) = country {
        url.push_str("&country=");
        url.push_str(c);
    }
    url
}

pub fn store_observation(path: &str, info: &BundleInfo, listing: Option<&Listing>) -> Observation {
    let name = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    let mut o = Observation::new(SourceId::MacAppStore, path, name);
    o.kind = "App".into();
    o.installed_version = info.version().map(str::to_string);
    o.location = Some(path.to_string());
    o.identity.push(IdentityKey::InstallPath(normalize_path(path)));
    if let Some(id) = &info.bundle_id {
        o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
    }
    o.provenance = Some(Provenance::MacAppStoreReceipt);
    let store_action = NextAction::new(ActionKind::OfficialUpdater, "Update it from the App Store")
        .url(Link::new("Open App Store updates", "macappstore://showUpdatesPage"));

    let Some(l) = listing else {
        o.check = CheckResult::Unknown {
            reason:
                "The App Store didn't return a listing for this app in this region (it may be region-specific or no longer sold)."
                    .into(),
        };
        o.action = Some(store_action);
        return o;
    };
    if let Some(url) = l.track_view_url.as_deref().filter(|u| u.starts_with("https://")) {
        o.links.push(Link::new("App Store page", url));
    }
    if let Some(date) = &l.current_version_release_date {
        o.notes.push(format!(
            "App Store version {} published {}.",
            l.version,
            date.get(..10).unwrap_or(date)
        ));
    }
    if let Some(notes) = l.release_notes.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let short: String = notes.chars().take(400).collect();
        let more = if notes.chars().count() > 400 { "…" } else { "" };
        o.notes.push(format!("What's new: {short}{more}"));
    }
    let installed = info.short_version.as_deref();
    o.check = if l.kind != "mac-software" {
        CheckResult::Unknown {
            reason: format!(
                "The App Store listing for this app is shared with iPhone/iPad and shows version {}, which may not be the Mac version. Open the App Store to check.",
                l.version
            ),
        }
    } else {
        match installed {
            None => CheckResult::Unknown {
                reason: "The installed app doesn't report a version.".into(),
            },
            Some(v) if !same_magnitude(v, &l.version) => CheckResult::Unknown {
                reason: format!(
                    "The App Store's version ({}) is numbered differently from the installed one ({v}).",
                    l.version
                ),
            },
            Some(v) => match version::compare(VersionScheme::Generic, v, &l.version) {
                Some(std::cmp::Ordering::Less) => CheckResult::Outdated {
                    available: l.version.clone(),
                    security: None,
                },
                Some(_) => CheckResult::Current {
                    available: Some(l.version.clone()),
                },
                None => CheckResult::Unknown {
                    reason: format!("Couldn't compare {v} with the App Store's {}.", l.version),
                },
            },
        }
    };
    o.action = Some(match o.check {
        CheckResult::Current { .. } => NextAction::none(),
        _ => store_action,
    });
    o
}

pub struct MacAppStore {
    pub enabled: bool,
    pub roots: Vec<PathBuf>,
}

impl MacAppStore {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            roots: Vec::new(),
        }
    }
}

impl SourceAdapter for MacAppStore {
    fn id(&self) -> SourceId {
        SourceId::MacAppStore
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        if !cfg!(target_os = "macos") {
            return Err(AdapterError::Unavailable("the Mac App Store only exists on macOS".into()));
        }
        if !self.enabled {
            return Err(AdapterError::Unavailable(
                "online App Store checks are turned off in Settings".into(),
            ));
        }
        let roots = if self.roots.is_empty() {
            default_roots()
        } else {
            self.roots.clone()
        };
        let apps: Vec<(String, BundleInfo)> = list_bundles(&roots)
            .into_iter()
            .filter_map(|p| {
                let info = read_bundle(&p)?;
                (info.mas_receipt && info.bundle_id.is_some()).then(|| (p.to_string_lossy().to_string(), info))
            })
            .collect();
        if apps.is_empty() {
            return Ok(SourceOutput {
                notes: vec!["No apps from the Mac App Store were found.".into()],
                freshness: Some(Freshness::NotApplicable),
                ..Default::default()
            });
        }
        ctx.progress(format!("Looking up {} App Store apps…", apps.len()));
        let country = mac_country();
        let http = Http::new(Duration::from_secs(15));
        let mut listings: Vec<Listing> = Vec::new();
        for chunk in apps.chunks(40) {
            ctx.check_cancelled()?;
            let ids: Vec<&str> = chunk.iter().filter_map(|(_, i)| i.bundle_id.as_deref()).collect();
            let fetched = http
                .get_text(&lookup_url(&ids, country.as_deref()), MAX_BODY)
                .map_err(|e| AdapterError::Failed(format!("App Store lookup failed: {e}")))?;
            listings.extend(parse_lookup(&fetched.body).map_err(AdapterError::Failed)?);
        }
        let observations = apps
            .iter()
            .map(|(path, info)| {
                let id = info.bundle_id.as_deref().unwrap_or_default();
                // Prefer the Mac listing when both kinds come back.
                let listing = listings
                    .iter()
                    .filter(|l| l.bundle_id.eq_ignore_ascii_case(id))
                    .max_by_key(|l| l.kind == "mac-software");
                store_observation(path, info, listing)
            })
            .collect();
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::Fresh {
                refreshed_at: Some(now_unix()),
            }),
            tool_version: None,
            notes: vec![format!(
                "Looked up in the {} App Store.",
                country
                    .as_deref()
                    .map(str::to_uppercase)
                    .unwrap_or_else(|| "default (US)".into())
            )],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOKUP_JSON: &str = include_str!("../tests/fixtures/mas_lookup.json");

    fn info(id: &str, v: &str) -> BundleInfo {
        BundleInfo {
            bundle_id: Some(id.into()),
            short_version: Some(v.into()),
            mas_receipt: true,
            ..Default::default()
        }
    }

    #[test]
    fn parses_and_compares_mac_listings() {
        let l = parse_lookup(LOOKUP_JSON).unwrap();
        assert_eq!(l.len(), 3);
        let bar = l.iter().find(|x| x.bundle_id == "com.example.menubar").unwrap();
        let o = store_observation("/Applications/Bar.app", &info("com.example.menubar", "1.13.0"), Some(bar));
        assert_eq!(
            o.check,
            CheckResult::Outdated {
                available: "1.13.1".into(),
                security: None
            }
        );
        assert_eq!(o.action.unwrap().url.unwrap().url, "macappstore://showUpdatesPage");
        assert!(o.notes.iter().any(|n| n.starts_with("What's new")));
        let o = store_observation("/Applications/Bar.app", &info("com.example.menubar", "1.13.1"), Some(bar));
        assert!(matches!(o.check, CheckResult::Current { .. }));
    }

    #[test]
    fn shared_iphone_listing_is_not_trusted() {
        let l = parse_lookup(LOOKUP_JSON).unwrap();
        let chat = l.iter().find(|x| x.bundle_id == "com.example.chat").unwrap();
        let o = store_observation("/Applications/Chat.app", &info("com.example.chat", "26.47.73"), Some(chat));
        assert!(matches!(&o.check, CheckResult::Unknown { reason } if reason.contains("iPhone")));
    }

    #[test]
    fn missing_listing_is_unknown() {
        let o = store_observation("/Applications/Gone.app", &info("com.example.gone", "1.0"), None);
        assert!(matches!(o.check, CheckResult::Unknown { .. }));
    }

    #[test]
    fn country_and_url() {
        assert_eq!(country_from_locale("en_IN").as_deref(), Some("in"));
        assert_eq!(country_from_locale("de-DE").as_deref(), Some("de"));
        assert_eq!(country_from_locale("en_US@rg=gbzzzz").as_deref(), Some("us"));
        assert_eq!(country_from_locale("en"), None);
        assert_eq!(
            lookup_url(&["com.a.b", "x&y=z"], Some("in")),
            "https://itunes.apple.com/lookup?bundleId=com.a.b,xyz&country=in"
        );
    }
}
