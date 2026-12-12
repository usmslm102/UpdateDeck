//! Deterministic synthetic rows for UI development and the table performance
//! smoke test. Fixture data is never presented as a real scan: the GUI labels
//! it "Fixture data" everywhere.

use crate::model::*;

const WORDS: &[&str] = &[
    "Atlas", "Beacon", "Cinder", "Delta", "Ember", "Fable", "Granite", "Harbor", "Iris", "Juniper", "Kestrel", "Lumen",
    "Meridian", "Nimbus", "Orbit", "Prism", "Quartz", "Raven", "Summit", "Tundra", "Umbra", "Vertex", "Willow", "Zephyr",
];
const SUFFIX: &[&str] = &[
    "Studio", "Notes", "Sync", "CLI", "Player", "Drive", "Mail", "Editor", "VPN", "Tools", "Lab", "Desk",
];

/// Simple xorshift so the fixture is identical on every platform.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub fn rows(count: usize, now: UnixTime) -> Vec<AppRow> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let sources = [SourceId::Homebrew, SourceId::WinGet, SourceId::Apt];
    (0..count)
        .map(|i| {
            let name = format!(
                "{} {} {}",
                WORDS[rng.below(WORDS.len() as u64) as usize],
                SUFFIX[rng.below(SUFFIX.len() as u64) as usize],
                i
            );
            let major = rng.below(20);
            let minor = rng.below(30);
            let installed = format!("{major}.{minor}.{}", rng.below(10));
            let roll = rng.below(100);
            let source = sources[rng.below(3) as usize];
            let (status, available, evidence, action, security) = match roll {
                0..=4 => (
                    RowStatus::SecurityUpdate,
                    Some(format!("{major}.{minor}.{}", 10 + rng.below(5))),
                    Evidence::Verified,
                    NextAction::new(ActionKind::PackageManager, "Install this security update")
                        .command(format!("fixture upgrade {i}")),
                    Some(SecurityEvidence {
                        reason: "Fixture: marked security for testing".into(),
                        advisories: vec![],
                    }),
                ),
                5..=29 => (
                    RowStatus::UpdateAvailable,
                    Some(format!("{major}.{}.0", minor + 1)),
                    Evidence::Verified,
                    NextAction::new(ActionKind::PackageManager, "Update with the package manager")
                        .command(format!("fixture upgrade {i}")),
                    None,
                ),
                30..=84 => (
                    RowStatus::UpToDate,
                    Some(installed.clone()),
                    Evidence::Verified,
                    NextAction::none(),
                    None,
                ),
                _ => (
                    RowStatus::CouldntCheck {
                        reason: "Fixture: no update source tracks this app".into(),
                    },
                    None,
                    Evidence::Detected,
                    NextAction::new(ActionKind::Manual, "Check the vendor's website"),
                    None,
                ),
            };
            let checked = evidence != Evidence::Detected;
            AppRow {
                key: format!("fixture:{i}"),
                name,
                installed_version: Some(installed),
                available_version: available,
                source: checked.then_some(source),
                source_package_id: checked.then(|| format!("fixture-pkg-{i}")),
                kind: "Fixture".into(),
                area: Area::Apps,
                status,
                evidence,
                action,
                security,
                links: vec![],
                seen_by: vec![(source, format!("fixture-pkg-{i}"))],
                provenance: None,
                match_note: None,
                similar_names: vec![],
                notes: vec!["Synthetic fixture row (not from a real scan).".into()],
                publisher: Some("Fixture Inc.".into()),
                location: None,
                checked_at: now,
            }
        })
        .collect()
}

/// Like [`rows`], with every fourth row a developer package (for the
/// Developer view in `--fixture` mode and screenshots).
pub fn rows_mixed(count: usize, now: UnixTime) -> Vec<AppRow> {
    let mut v = rows(count, now);
    for (i, r) in v.iter_mut().enumerate() {
        if i % 4 == 3 {
            r.area = Area::Developer;
            r.kind = "Fixture package".into();
        }
    }
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn deterministic_and_sized() {
        let a = super::rows(5000, 1);
        let b = super::rows(5000, 1);
        assert_eq!(a.len(), 5000);
        assert_eq!(a, b);
        let counts = crate::reconcile::group_counts(&a);
        assert!(counts.iter().all(|&c| c > 0));
    }
}
