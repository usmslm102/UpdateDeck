//! macOS app bundles: inventory of /Applications and ~/Applications.
//!
//! Reads each bundle's Info.plist (no full-disk crawl: two directory levels).
//! Records provenance evidence that matters for guidance:
//! * `Contents/_MASReceipt/receipt` → installed from the Mac App Store;
//! * a Sparkle feed (`SUFeedURL`) or Sparkle/Squirrel framework → the app
//!   updates itself.
//!
//! This adapter never decides whether an app is current. Apple's own apps are
//! updated with macOS and are pointed at Software Update.

use std::path::{Path, PathBuf};
use std::time::Duration;

use updatedeck_core::engine::{AdapterError, ScanContext, SourceAdapter};
use updatedeck_core::model::*;

use crate::util::normalize_path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleInfo {
    pub bundle_id: Option<String>,
    pub short_version: Option<String>,
    pub build_version: Option<String>,
    pub display_name: Option<String>,
    pub sparkle_feed: Option<String>,
    pub has_sparkle: bool,
    pub has_squirrel: bool,
    /// Google Software Update (Keystone) product id.
    pub keystone_id: Option<String>,
    pub mas_receipt: bool,
}

impl BundleInfo {
    /// The version a person sees in the app's About window.
    pub fn version(&self) -> Option<&str> {
        self.short_version
            .as_deref()
            .or(self.build_version.as_deref())
            .filter(|v| !v.trim().is_empty())
    }
}

/// Parse Info.plist bytes (XML or binary).
pub fn parse_info_plist(bytes: &[u8]) -> Option<BundleInfo> {
    let value = plist::Value::from_reader(std::io::Cursor::new(bytes)).ok()?;
    let dict = value.as_dictionary()?;
    let s = |k: &str| {
        dict.get(k)
            .and_then(|v| v.as_string())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Some(BundleInfo {
        bundle_id: s("CFBundleIdentifier"),
        short_version: s("CFBundleShortVersionString"),
        build_version: s("CFBundleVersion"),
        display_name: s("CFBundleDisplayName").or_else(|| s("CFBundleName")),
        sparkle_feed: s("SUFeedURL"),
        keystone_id: s("KSProductID"),
        ..Default::default()
    })
}

/// Read an app bundle from disk.
pub fn read_bundle(app: &Path) -> Option<BundleInfo> {
    let contents = app.join("Contents");
    // Size-limited: a bundle is untrusted input.
    let bytes = crate::util::read_small_bytes(&contents.join("Info.plist"), 8 * 1024 * 1024).ok()?;
    let mut info = parse_info_plist(&bytes)?;
    info.mas_receipt = contents.join("_MASReceipt").join("receipt").is_file();
    let fw = contents.join("Frameworks");
    info.has_sparkle = fw.join("Sparkle.framework").exists();
    info.has_squirrel = fw.join("Squirrel.framework").exists();
    Some(info)
}

/// Turn one bundle into an inventory observation.
pub fn bundle_observation(path: &Path, info: &BundleInfo) -> Observation {
    let path_str = path.to_string_lossy().to_string();
    let file_name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let mut o = Observation::new(SourceId::MacAppBundles, path_str.clone(), file_name.clone());
    o.kind = "App".into();
    o.installed_version = info.version().map(str::to_string);
    o.location = Some(path_str.clone());
    o.identity.push(IdentityKey::InstallPath(normalize_path(&path_str)));
    if let Some(id) = &info.bundle_id {
        o.identity.push(IdentityKey::BundleId(id.to_lowercase()));
    }
    if let (Some(short), Some(build)) = (&info.short_version, &info.build_version)
        && short != build
    {
        o.notes.push(format!("Bundle version {short} (build {build})."));
    }

    let apple = info.bundle_id.as_deref().is_some_and(|id| id.starts_with("com.apple."));
    let web_app = info.bundle_id.as_deref().is_some_and(crate::catalog::is_browser_web_app);
    if web_app {
        // A browser's "Install app" shortcut: it opens the live website, and
        // the browser maintains the shortcut itself.
        o.kind = "Web app".into();
        o.installed_version = None;
        o.notes.push(
            "Web app shortcut made by your browser. It opens the website, which is always the current version, so there is nothing to update here."
                .into(),
        );
        o.check = CheckResult::Current { available: None };
        o.action = Some(NextAction::none());
    } else if info.mas_receipt {
        o.provenance = Some(Provenance::MacAppStoreReceipt);
        o.notes
            .push("Installed from the Mac App Store (App Store receipt found in the app).".into());
        o.action = Some(
            NextAction::new(ActionKind::OfficialUpdater, "Update it from the App Store")
                .url(Link::new("Open App Store updates", "macappstore://showUpdatesPage")),
        );
    } else if apple {
        o.notes.push("Apple app: updated together with macOS.".into());
        o.action = Some(
            NextAction::new(ActionKind::OfficialUpdater, "Updated with macOS: open Software Update").url(Link::new(
                "Open Software Update",
                "x-apple.systempreferences:com.apple.Software-Update-Settings.extension",
            )),
        );
    } else if info.sparkle_feed.is_some() || info.has_sparkle || info.has_squirrel || info.keystone_id.is_some() {
        let how = if info.keystone_id.is_some() {
            "Google Software Update"
        } else if info.has_squirrel {
            "Squirrel"
        } else {
            "Sparkle"
        };
        o.provenance = Some(Provenance::BuiltInUpdater(how.into()));
        o.notes.push(format!("Has a built-in updater ({how})."));
        if let Some(feed) = &info.sparkle_feed {
            o.notes.push(format!(
                "Update feed declared by the app: {}",
                updatedeck_core::redact::url(feed)
            ));
        }
        o.action = Some(NextAction::new(
            ActionKind::BuiltInUpdater,
            format!("Open {file_name} and use its built-in “Check for Updates”"),
        ));
    }
    o
}

/// Where to look. Two levels deep: `/Applications/X.app` and
/// `/Applications/Vendor/X.app`. /System/Applications is part of macOS and is
/// left to Software Update.
pub fn default_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Applications"));
    }
    roots
}

pub fn list_bundles(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            // Hidden folders are updater staging areas (e.g. ".App-update-1.2").
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            // Finder aliases and symlinks to elsewhere are skipped: is_dir on
            // a Finder alias (a file) is false.
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            if is_app(&p) {
                out.push(p);
            } else if let Ok(sub) = std::fs::read_dir(&p) {
                for s in sub.flatten() {
                    let sp = s.path();
                    if s.file_type().map(|t| t.is_dir()).unwrap_or(false) && is_app(&sp) {
                        out.push(sp);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

fn is_app(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

#[derive(Default)]
pub struct MacApps {
    /// Override roots (tests). Empty = [`default_roots`].
    pub roots: Vec<PathBuf>,
}

impl SourceAdapter for MacApps {
    fn id(&self) -> SourceId {
        SourceId::MacAppBundles
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
        let roots = if self.roots.is_empty() {
            default_roots()
        } else {
            self.roots.clone()
        };
        ctx.progress("Reading the Applications folder…");
        let bundles = list_bundles(&roots);
        let mut observations = Vec::with_capacity(bundles.len());
        let mut unreadable = 0;
        for (i, path) in bundles.iter().enumerate() {
            if i % 32 == 0 {
                ctx.check_cancelled()?;
            }
            match read_bundle(path) {
                Some(info) => observations.push(bundle_observation(path, &info)),
                None => unreadable += 1,
            }
        }
        let mut notes = vec![format!(
            "Looked in {}.",
            roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(" and ")
        )];
        if unreadable > 0 {
            notes.push(format!(
                "{unreadable} app bundle(s) had no readable Info.plist and were skipped."
            ));
        }
        Ok(SourceOutput {
            observations,
            freshness: Some(Freshness::NotApplicable),
            tool_version: None,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.example.Notes</string>
  <key>CFBundleName</key><string>Notes Pro</string>
  <key>CFBundleShortVersionString</key><string>2.4.1</string>
  <key>CFBundleVersion</key><string>2041</string>
  <key>SUFeedURL</key><string>https://example.com/appcast.xml</string>
</dict></plist>"#;

    #[test]
    fn parses_xml_plist() {
        let info = parse_info_plist(XML.as_bytes()).unwrap();
        assert_eq!(info.bundle_id.as_deref(), Some("com.example.Notes"));
        assert_eq!(info.version(), Some("2.4.1"));
        assert_eq!(info.sparkle_feed.as_deref(), Some("https://example.com/appcast.xml"));
    }

    #[test]
    fn sparkle_app_gets_builtin_guidance() {
        let info = parse_info_plist(XML.as_bytes()).unwrap();
        let o = bundle_observation(Path::new("/Applications/Notes Pro.app"), &info);
        assert_eq!(o.name, "Notes Pro");
        assert_eq!(o.check, CheckResult::NotChecked, "inventory never claims a check");
        assert_eq!(o.action.as_ref().unwrap().kind, ActionKind::BuiltInUpdater);
        assert!(
            o.identity
                .contains(&IdentityKey::InstallPath("/applications/notes pro.app".into()))
        );
        assert!(o.identity.contains(&IdentityKey::BundleId("com.example.notes".into())));
    }

    #[test]
    fn mas_receipt_points_to_app_store() {
        let info = BundleInfo {
            bundle_id: Some("com.vendor.x".into()),
            short_version: Some("1".into()),
            mas_receipt: true,
            ..Default::default()
        };
        let o = bundle_observation(Path::new("/Applications/X.app"), &info);
        assert_eq!(o.provenance, Some(Provenance::MacAppStoreReceipt));
        assert_eq!(o.action.unwrap().url.unwrap().url, "macappstore://showUpdatesPage");
    }

    #[test]
    fn walks_two_levels_and_skips_files() {
        let dir = std::env::temp_dir().join(format!("updatedeck-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("A.app/Contents")).unwrap();
        std::fs::write(dir.join("A.app/Contents/Info.plist"), XML).unwrap();
        std::fs::create_dir_all(dir.join("Vendor/B.app/Contents")).unwrap();
        std::fs::create_dir_all(dir.join("Vendor/Deep/C.app")).unwrap();
        std::fs::write(dir.join("Alias.app alias"), b"").unwrap();
        std::fs::create_dir_all(dir.join(".A-update-2/A.app/Contents")).unwrap();
        let found = list_bundles(std::slice::from_ref(&dir));
        let names: Vec<_> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["A.app", "B.app"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
