//! Turn source reports into dashboard rows.
//!
//! Rules:
//!
//! 1. Observations from different sources are merged only when they share an
//!    [`IdentityKey`] (same bundle path, bundle id, registry key, dpkg package…).
//!    A key that appears twice *within one source* is ambiguous and never used,
//!    and two groups that each hold a record from the same source are never
//!    joined (that would make one row out of two installs).
//! 2. Similar or equal-looking names never merge rows. They are listed as
//!    "similar names" on each row so a person can judge.
//! 3. "Up to date" requires a verified, fresh answer from an update source.
//!    Unknown, stale, failed or pending checks land in "Couldn't check".
//! 4. "Security update" requires [`SecurityEvidence`] from the source that
//!    checked the installed version on its update channel.

use std::collections::HashMap;

use crate::model::*;
use crate::timefmt;

/// Snapshot of a scan in progress or finished.
pub struct ReconcileInput<'a> {
    pub reports: &'a [SourceReport],
    /// Update-checking sources that have not reported yet.
    pub pending: &'a [SourceId],
    pub now: UnixTime,
}

pub fn reconcile(input: &ReconcileInput<'_>) -> Vec<AppRow> {
    let mut obs: Vec<(&Observation, &SourceReport)> = Vec::new();
    for r in input.reports {
        for o in &r.observations {
            obs.push((o, r));
        }
    }
    // A fixed order before anything else, so indices, unions and every
    // tie-break below are the same whatever order reports arrived in.
    obs.sort_by(|(a, _), (b, _)| {
        (a.source, &a.native_id, &a.name, &a.installed_version, &a.location).cmp(&(
            b.source,
            &b.native_id,
            &b.name,
            &b.installed_version,
            &b.location,
        ))
    });

    // --- 1. Confirmed matching via shared identity keys (union-find).
    let mut uf = UnionFind::new(obs.iter().map(|(o, _)| o.source).collect());
    let mut by_key: HashMap<&IdentityKey, Vec<usize>> = HashMap::new();
    for (i, (o, _)) in obs.iter().enumerate() {
        for k in &o.identity {
            by_key.entry(k).or_default().push(i);
        }
    }
    // Keys in a fixed order, so the result never depends on hashing.
    let mut keys: Vec<(&IdentityKey, &Vec<usize>)> = by_key.iter().map(|(k, v)| (*k, v)).collect();
    keys.sort();
    let mut merge_reason: HashMap<usize, Vec<String>> = HashMap::new();
    for (key, idxs) in keys {
        if idxs.len() < 2 {
            continue;
        }
        // Ambiguous if one source reports the key more than once.
        let mut per_source: HashMap<SourceId, usize> = HashMap::new();
        for &i in idxs {
            *per_source.entry(obs[i].0.source).or_default() += 1;
        }
        if per_source.values().any(|&n| n > 1) || per_source.len() < 2 {
            continue;
        }
        let mut joined = false;
        for &i in &idxs[1..] {
            joined |= uf.union(idxs[0], i);
        }
        if joined {
            merge_reason.entry(idxs[0]).or_default().push(describe_key(key));
        }
    }

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..obs.len() {
        groups.entry(uf.find(i)).or_default().push(i);
    }
    // Members in a fixed order (not report arrival), so publisher, links and
    // notes come out the same every time.
    for m in groups.values_mut() {
        m.sort_by(|&a, &b| (obs[a].0.source, &obs[a].0.native_id, a).cmp(&(obs[b].0.source, &obs[b].0.native_id, b)));
    }
    let mut reasons_by_root: HashMap<usize, Vec<String>> = HashMap::new();
    for (i, rs) in merge_reason {
        reasons_by_root.entry(uf.find(i)).or_default().extend(rs);
    }
    for rs in reasons_by_root.values_mut() {
        rs.sort();
        rs.dedup();
    }

    let failed_checkers: Vec<&SourceReport> = input
        .reports
        .iter()
        .filter(|r| r.source.checks_updates() && !matches!(r.status, SourceStatus::Ok | SourceStatus::Unavailable { .. }))
        .collect();

    // --- 2. Build rows.
    let mut rows: Vec<AppRow> = Vec::with_capacity(groups.len());
    let mut roots: Vec<usize> = groups.keys().copied().collect();
    roots.sort_unstable();
    for root in roots {
        let members = &groups[&root];
        let row = build_row(&obs, members, reasons_by_root.get(&root), &failed_checkers, input);
        rows.push(row);
    }

    // --- 3. Similar names: listed, never merged.
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let n = normalize_name(&r.name);
        if !n.is_empty() {
            by_name.entry(n).or_default().push(i);
        }
    }
    // At most this many similar names are listed per row, so a name shared
    // by thousands of rows stays cheap.
    const MAX_SIMILAR: usize = 10;
    for idxs in by_name.values().filter(|v| v.len() > 1) {
        let mut labels: Vec<(String, usize)> = idxs.iter().map(|&i| (row_label(&rows[i]), i)).collect();
        labels.sort();
        for &i in idxs {
            rows[i].similar_names = labels
                .iter()
                .filter(|(_, j)| *j != i)
                .take(MAX_SIMILAR)
                .map(|(l, _)| l.clone())
                .collect();
        }
    }

    rows.sort_by(|a, b| {
        a.group()
            .cmp(&b.group())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
    rows
}

fn row_label(r: &AppRow) -> String {
    let by = r.seen_by.first().map(|(s, _)| s.label()).unwrap_or("unknown source");
    match &r.installed_version {
        Some(v) => format!("{} {} ({})", r.name, v, by),
        None => format!("{} ({})", r.name, by),
    }
}

fn describe_key(k: &IdentityKey) -> String {
    match k {
        IdentityKey::InstallPath(p) => format!("same install location {p}"),
        IdentityKey::BundleId(b) => format!("same bundle identifier {b}"),
        IdentityKey::ArpKey(k) => format!("same Windows uninstall entry {k}"),
        IdentityKey::ArpNameVersion(n, v) => format!("same Windows Installed-apps entry \"{n}\" {v}"),
        IdentityKey::DpkgPackage(p) => format!("same package {p}"),
    }
}

fn check_rank(c: &CheckResult) -> u8 {
    match c {
        CheckResult::Outdated { security: Some(_), .. } => 0,
        CheckResult::Outdated { .. } => 1,
        CheckResult::Current { .. } => 2,
        CheckResult::Unknown { .. } => 3,
        CheckResult::NotChecked => 4,
    }
}

fn build_row(
    obs: &[(&Observation, &SourceReport)],
    members: &[usize],
    reasons: Option<&Vec<String>>,
    failed_checkers: &[&SourceReport],
    input: &ReconcileInput<'_>,
) -> AppRow {
    // Deciding observation: a definite answer (update / current) beats
    // "couldn't tell"; among definite answers the more authoritative source
    // wins (the app's own feed over a catalog), then the more informative
    // check; inventory last.
    // An app on a channel only its own updater knows can't be answered by
    // third-party knowledge of stable releases.
    let own_channel_only = members.iter().any(|&i| obs[i].0.own_channel_only);
    let deciding = *members
        .iter()
        .min_by_key(|&&i| {
            let (o, report) = obs[i];
            // "Up to date" from a catalog of unknown or old age isn't an
            // answer, so it can't outrank another source's.
            let stale = matches!(report.freshness, Freshness::Stale { .. });
            let third_party = o.source.authority().max(u8::from(o.secondary)) > 0;
            let excluded = own_channel_only && third_party;
            let definite = !excluded
                && (matches!(o.check, CheckResult::Outdated { .. })
                    || (matches!(o.check, CheckResult::Current { .. }) && !stale));
            (
                excluded,
                !definite,
                if definite {
                    o.source.authority().max(u8::from(o.secondary))
                } else {
                    0
                },
                check_rank(&o.check),
                !o.source.checks_updates(),
                // Then a fixed order, not the order reports arrived in, so
                // the same evidence always shows the same answer.
                o.source,
                o.native_id.as_str(),
                i,
            )
        })
        .expect("group has members");
    let (o, report) = obs[deciding];

    let seen_by: Vec<(SourceId, String)> = members
        .iter()
        .map(|&i| (obs[i].0.source, obs[i].0.native_id.clone()))
        .collect();
    let pick = |f: &dyn Fn(&Observation) -> Option<String>| -> Option<String> {
        f(o).or_else(|| members.iter().find_map(|&i| f(obs[i].0)))
    };
    let publisher = pick(&|x| x.publisher.clone());
    let location = pick(&|x| x.location.clone());
    let provenance = o
        .provenance
        .clone()
        .or_else(|| members.iter().find_map(|&i| obs[i].0.provenance.clone()));

    let mut links = Vec::new();
    let mut notes = Vec::new();
    for &i in members {
        for l in &obs[i].0.links {
            if !links.contains(l) {
                links.push(l.clone());
            }
        }
        for n in &obs[i].0.notes {
            if !notes.contains(n) {
                notes.push(n.clone());
            }
        }
    }

    let match_note = if members.len() > 1 {
        let names: Vec<&str> = members.iter().map(|&i| obs[i].0.source.label()).collect();
        let why = reasons.map(|r| r.join("; ")).unwrap_or_default();
        Some(format!("Combined records from {} ({why}).", names.join(" and ")))
    } else {
        None
    };

    let checked_by_source = o.source.checks_updates() && o.check != CheckResult::NotChecked;
    let mut security = None;
    let mut available = None;
    let (status, evidence, action) = match &o.check {
        CheckResult::Outdated {
            available: a,
            security: sec,
        } => {
            available = Some(a.clone());
            security = sec.clone();
            let status = if sec.is_some() {
                RowStatus::SecurityUpdate
            } else {
                RowStatus::UpdateAvailable
            };
            (
                status,
                Evidence::Verified,
                o.action
                    .clone()
                    .unwrap_or_else(|| NextAction::new(ActionKind::Manual, "Update from the vendor")),
            )
        }
        CheckResult::Current { available: a } => {
            available = a.clone();
            match &report.freshness {
                Freshness::Stale {
                    refreshed_at,
                    refresh_hint,
                } => (
                    RowStatus::CouldntCheck {
                        reason: if *refreshed_at == 0 {
                            format!(
                                "UpdateDeck couldn't tell when {}'s catalog was last refreshed, so \"no update\" can't be trusted.",
                                o.source.label()
                            )
                        } else {
                            format!(
                                "{}'s catalog was last refreshed {}, so \"no update\" can't be trusted.",
                                o.source.label(),
                                timefmt::relative(*refreshed_at, input.now)
                            )
                        },
                    },
                    Evidence::Matched,
                    NextAction::new(
                        ActionKind::FixScan,
                        format!("Refresh {}'s catalog, then check again", o.source.label()),
                    )
                    .command(refresh_hint.clone()),
                ),
                _ => (
                    RowStatus::UpToDate,
                    Evidence::Verified,
                    o.action.clone().unwrap_or_else(NextAction::none),
                ),
            }
        }
        CheckResult::Unknown { reason } => (
            RowStatus::CouldntCheck { reason: reason.clone() },
            Evidence::Matched,
            o.action.clone().unwrap_or_else(|| manual_action(publisher.as_deref())),
        ),
        CheckResult::NotChecked => {
            let waiting: Vec<&str> = input
                .pending
                .iter()
                .filter(|s| s.areas().contains(&o.area))
                .map(|s| s.label())
                .collect();
            if !waiting.is_empty() {
                let names = waiting;
                (
                    RowStatus::Checking,
                    Evidence::Detected,
                    NextAction::new(ActionKind::None, format!("Waiting for {}", names.join(", "))),
                )
            } else {
                let mut reason =
                    String::from("No supported update source tracks this app, so UpdateDeck can't tell whether it is current.");
                let relevant: Vec<&&SourceReport> = failed_checkers
                    .iter()
                    .filter(|r| r.source.areas().contains(&o.area))
                    .collect();
                if !relevant.is_empty() {
                    let f: Vec<String> = relevant
                        .iter()
                        .map(|r| format!("{} ({})", r.source.label(), r.status.describe()))
                        .collect();
                    reason.push_str(&format!(" Some sources didn't finish: {}.", f.join(", ")));
                }
                let action = o.action.clone().unwrap_or_else(|| manual_action(publisher.as_deref()));
                (RowStatus::CouldntCheck { reason }, Evidence::Detected, action)
            }
        }
    };

    AppRow {
        key: format!("{:?}:{}", o.source, o.native_id),
        name: o.name.clone(),
        installed_version: o
            .installed_version
            .clone()
            .or_else(|| members.iter().find_map(|&i| obs[i].0.installed_version.clone())),
        available_version: available,
        source: checked_by_source.then_some(o.source),
        source_package_id: checked_by_source.then(|| o.native_id.clone()),
        kind: o.kind.clone(),
        area: o.area,
        status,
        evidence,
        action,
        security,
        links,
        seen_by,
        provenance,
        match_note,
        similar_names: Vec::new(),
        notes,
        publisher,
        location,
        checked_at: report.started_at,
    }
}

fn manual_action(publisher: Option<&str>) -> NextAction {
    match publisher {
        Some(p) if !p.trim().is_empty() => NextAction::new(
            ActionKind::Manual,
            format!("Check {p}'s website or the app's own update menu"),
        ),
        _ => NextAction::new(ActionKind::Manual, "Check the app's own update menu or the vendor's website"),
    }
}

/// Lowercase alphanumerics only, without a trailing ".app".
pub fn normalize_name(name: &str) -> String {
    let n = name.trim();
    let n = n.strip_suffix(".app").unwrap_or(n);
    n.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Union-find that keeps, per group, the sources it holds records from.
struct UnionFind {
    parent: Vec<usize>,
    sources: Vec<Vec<SourceId>>,
}

impl UnionFind {
    fn new(sources: Vec<SourceId>) -> Self {
        Self {
            parent: (0..sources.len()).collect(),
            sources: sources.into_iter().map(|s| vec![s]).collect(),
        }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    /// Join two groups, unless both already hold a record from the same
    /// source. Returns whether they were joined.
    fn union(&mut self, a: usize, b: usize) -> bool {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return false;
        }
        if self.sources[ra].iter().any(|s| self.sources[rb].contains(s)) {
            return false;
        }
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        self.parent[hi] = lo;
        let moved = std::mem::take(&mut self.sources[hi]);
        self.sources[lo].extend(moved);
        true
    }
}

/// Count rows per group.
pub fn group_counts(rows: &[AppRow]) -> [usize; 4] {
    let mut c = [0; 4];
    for r in rows {
        c[r.group() as usize] += 1;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(source: SourceId, observations: Vec<Observation>, freshness: Freshness) -> SourceReport {
        SourceReport {
            source,
            status: SourceStatus::Ok,
            observations,
            freshness,
            tool_version: None,
            notes: vec![],
            started_at: 1_000,
            duration_ms: 5,
        }
    }

    fn fresh() -> Freshness {
        Freshness::Fresh {
            refreshed_at: Some(1_000),
        }
    }

    fn bundle(path: &str, name: &str, ver: &str) -> Observation {
        let mut o = Observation::new(SourceId::MacAppBundles, path, name);
        o.installed_version = Some(ver.into());
        o.identity.push(IdentityKey::InstallPath(path.into()));
        o
    }

    fn cask(token: &str, path: &str, name: &str, check: CheckResult) -> Observation {
        let mut o = Observation::new(SourceId::Homebrew, token, name);
        o.installed_version = Some("1.0".into());
        o.identity.push(IdentityKey::InstallPath(path.into()));
        o.check = check;
        o
    }

    fn run(reports: &[SourceReport], pending: &[SourceId]) -> Vec<AppRow> {
        reconcile(&ReconcileInput {
            reports,
            pending,
            now: 2_000,
        })
    }

    #[test]
    fn confirmed_match_is_deduplicated() {
        let rows = run(
            &[
                report(
                    SourceId::MacAppBundles,
                    vec![bundle("/Applications/Hex.app", "Hex", "3.7.0")],
                    Freshness::NotApplicable,
                ),
                report(
                    SourceId::Homebrew,
                    vec![cask(
                        "hex",
                        "/Applications/Hex.app",
                        "Hex",
                        CheckResult::Outdated {
                            available: "3.8.1".into(),
                            security: None,
                        },
                    )],
                    fresh(),
                ),
            ],
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, RowStatus::UpdateAvailable);
        assert_eq!(rows[0].source, Some(SourceId::Homebrew));
        assert_eq!(rows[0].seen_by.len(), 2);
        assert!(rows[0].match_note.as_deref().unwrap().contains("/Applications/Hex.app"));
    }

    #[test]
    fn similar_names_are_not_merged() {
        let rows = run(
            &[
                report(
                    SourceId::MacAppBundles,
                    vec![bundle("/Applications/Visual Studio Code.app", "Visual Studio Code", "1.90")],
                    Freshness::NotApplicable,
                ),
                report(
                    SourceId::Homebrew,
                    vec![cask(
                        "visual-studio-code",
                        "/Users/me/Applications/Visual Studio Code.app",
                        "Visual Studio Code",
                        CheckResult::Current {
                            available: Some("1.90".into()),
                        },
                    )],
                    fresh(),
                ),
            ],
            &[],
        );
        assert_eq!(rows.len(), 2, "same name, different paths: keep apart");
        assert!(rows.iter().all(|r| r.similar_names.len() == 1));
        let unmatched = rows.iter().find(|r| r.source.is_none()).unwrap();
        assert_eq!(unmatched.evidence, Evidence::Detected);
        assert!(matches!(unmatched.status, RowStatus::CouldntCheck { .. }));
    }

    #[test]
    fn ambiguous_key_within_one_source_does_not_merge() {
        let mut a = Observation::new(SourceId::WindowsInstalledApps, "k1", "Tool");
        a.identity.push(IdentityKey::ArpNameVersion("Tool".into(), "1.0".into()));
        let mut b = Observation::new(SourceId::WindowsInstalledApps, "k2", "Tool");
        b.identity.push(IdentityKey::ArpNameVersion("Tool".into(), "1.0".into()));
        let mut w = Observation::new(SourceId::WinGet, "Vendor.Tool", "Tool");
        w.identity.push(IdentityKey::ArpNameVersion("Tool".into(), "1.0".into()));
        w.check = CheckResult::Current { available: None };
        let rows = run(
            &[
                report(SourceId::WindowsInstalledApps, vec![a, b], Freshness::NotApplicable),
                report(SourceId::WinGet, vec![w], fresh()),
            ],
            &[],
        );
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn stale_catalog_never_counts_as_up_to_date() {
        let o = cask(
            "x",
            "/Applications/X.app",
            "X",
            CheckResult::Current {
                available: Some("1.0".into()),
            },
        );
        let rows = run(
            &[report(
                SourceId::Homebrew,
                vec![o],
                Freshness::Stale {
                    refreshed_at: 0,
                    refresh_hint: "brew update".into(),
                },
            )],
            &[],
        );
        assert!(matches!(rows[0].status, RowStatus::CouldntCheck { .. }));
        assert_eq!(rows[0].evidence, Evidence::Matched);
        assert_eq!(rows[0].action.command.as_deref(), Some("brew update"));
    }

    #[test]
    fn unknown_check_is_couldnt_check() {
        let o = cask(
            "x",
            "/Applications/X.app",
            "X",
            CheckResult::Unknown {
                reason: "unversioned".into(),
            },
        );
        let rows = run(&[report(SourceId::Homebrew, vec![o], fresh())], &[]);
        assert_eq!(rows[0].group(), Group::CouldntCheck);
    }

    #[test]
    fn pending_sources_mark_inventory_as_checking() {
        let rows = run(
            &[report(
                SourceId::MacAppBundles,
                vec![bundle("/Applications/A.app", "A", "1")],
                Freshness::NotApplicable,
            )],
            &[SourceId::Homebrew],
        );
        assert_eq!(rows[0].status, RowStatus::Checking);
        assert_eq!(rows[0].group(), Group::CouldntCheck);
    }

    #[test]
    fn security_needs_evidence() {
        let mut o = Observation::new(SourceId::Apt, "openssl:amd64", "openssl");
        o.check = CheckResult::Outdated {
            available: "3.0.13-0ubuntu3.5".into(),
            security: Some(SecurityEvidence {
                reason: "noble-security".into(),
                advisories: vec![],
            }),
        };
        let mut p = Observation::new(SourceId::Apt, "vim:amd64", "vim");
        p.check = CheckResult::Outdated {
            available: "2".into(),
            security: None,
        };
        let rows = run(&[report(SourceId::Apt, vec![o, p], fresh())], &[]);
        assert_eq!(rows[0].status, RowStatus::SecurityUpdate);
        assert_eq!(rows[1].status, RowStatus::UpdateAvailable);
        assert_eq!(group_counts(&rows), [1, 1, 0, 0]);
    }

    #[test]
    fn failed_source_is_explained_on_unmatched_apps() {
        let failed = SourceReport::failed(SourceId::Homebrew, SourceStatus::TimedOut { after_secs: 60 }, 0, 60_000);
        let rows = run(
            &[
                report(
                    SourceId::MacAppBundles,
                    vec![bundle("/Applications/A.app", "A", "1")],
                    Freshness::NotApplicable,
                ),
                failed,
            ],
            &[],
        );
        match &rows[0].status {
            RowStatus::CouldntCheck { reason } => assert!(reason.contains("Homebrew"), "{reason}"),
            s => panic!("unexpected {s:?}"),
        }
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_name("Visual Studio Code.app"), "visualstudiocode");
        assert_eq!(normalize_name("  Hex "), "hex");
    }

    #[test]
    fn own_feed_outranks_catalog_but_catalog_beats_unknown() {
        let obs = |source: SourceId, check: CheckResult| {
            let mut o = Observation::new(source, "/Applications/P.app", "P");
            o.identity.push(IdentityKey::InstallPath("/applications/p.app".into()));
            o.check = check;
            o
        };
        let catalog = || {
            report(
                SourceId::HomebrewCatalog,
                vec![obs(
                    SourceId::HomebrewCatalog,
                    CheckResult::Outdated {
                        available: "3.0".into(),
                        security: None,
                    },
                )],
                fresh(),
            )
        };
        // The app's own feed says it's current: the catalog doesn't override it.
        let rows = run(
            &[
                report(
                    SourceId::VendorFeeds,
                    vec![obs(SourceId::VendorFeeds, CheckResult::Current { available: None })],
                    fresh(),
                ),
                catalog(),
            ],
            &[],
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, RowStatus::UpToDate);
        assert_eq!(rows[0].source, Some(SourceId::VendorFeeds));
        // The feed couldn't tell: the catalog's definite answer decides.
        let rows = run(
            &[
                report(
                    SourceId::VendorFeeds,
                    vec![obs(SourceId::VendorFeeds, CheckResult::Unknown { reason: "x".into() })],
                    fresh(),
                ),
                catalog(),
            ],
            &[],
        );
        assert_eq!(rows[0].status, RowStatus::UpdateAvailable);
        assert_eq!(rows[0].source, Some(SourceId::HomebrewCatalog));
    }

    #[test]
    fn two_installs_are_never_joined_through_a_third_record() {
        // Two app bundles (same source) linked indirectly through a catalog
        // record carrying both of their keys: they stay separate rows.
        let mut a = Observation::new(SourceId::MacAppBundles, "/Applications/A.app", "A");
        a.identity.push(IdentityKey::InstallPath("/applications/a.app".into()));
        let mut b = Observation::new(SourceId::MacAppBundles, "/Applications/B.app", "B");
        b.identity.push(IdentityKey::BundleId("com.example.b".into()));
        let mut c = Observation::new(SourceId::HomebrewCatalog, "x", "X");
        c.identity.push(IdentityKey::InstallPath("/applications/a.app".into()));
        c.identity.push(IdentityKey::BundleId("com.example.b".into()));
        let rows = run(
            &[
                report(SourceId::MacAppBundles, vec![a, b], fresh()),
                report(SourceId::HomebrewCatalog, vec![c], fresh()),
            ],
            &[],
        );
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn ambiguous_joins_come_out_the_same_in_every_report_order() {
        let ob = |source: SourceId, id: &str, keys: &[&str]| {
            let mut o = Observation::new(source, id, id);
            for k in keys {
                o.identity.push(IdentityKey::BundleId((*k).into()));
            }
            o.check = CheckResult::Current { available: None };
            o
        };
        // {X1, Y} and {X2, Z} can't join (both hold an app bundle); W shares
        // a key with Y and Z, so it could join either group.
        let reports = [
            report(
                SourceId::MacAppBundles,
                vec![
                    ob(SourceId::MacAppBundles, "x1", &["k1"]),
                    ob(SourceId::MacAppBundles, "x2", &["k2"]),
                ],
                fresh(),
            ),
            report(SourceId::Homebrew, vec![ob(SourceId::Homebrew, "y", &["k1", "k3"])], fresh()),
            report(
                SourceId::HomebrewCatalog,
                vec![ob(SourceId::HomebrewCatalog, "z", &["k2", "k3"])],
                fresh(),
            ),
            report(SourceId::VendorFeeds, vec![ob(SourceId::VendorFeeds, "w", &["k3"])], fresh()),
        ];
        let first = format!("{:?}", run(&reports, &[]));
        // All 24 orders.
        for n in 0..256usize {
            let order = [n & 3, (n >> 2) & 3, (n >> 4) & 3, (n >> 6) & 3];
            if (0..4).all(|i| order.contains(&i)) {
                let shuffled: Vec<SourceReport> = order.iter().map(|&i| reports[i].clone()).collect();
                assert_eq!(format!("{:?}", run(&shuffled, &[])), first, "{order:?}");
            }
        }
    }

    #[test]
    fn catalog_never_decides_an_app_on_its_own_channel() {
        let mut feed = Observation::new(SourceId::VendorFeeds, "/Applications/P.app", "P");
        feed.identity.push(IdentityKey::InstallPath("/applications/p.app".into()));
        feed.check = CheckResult::Unknown {
            reason: "beta channel".into(),
        };
        feed.own_channel_only = true;
        let mut cat = Observation::new(SourceId::HomebrewCatalog, "/Applications/P.app", "P");
        cat.identity.push(IdentityKey::InstallPath("/applications/p.app".into()));
        cat.check = CheckResult::Current { available: None };
        let rows = run(
            &[
                report(SourceId::VendorFeeds, vec![feed], fresh()),
                report(SourceId::HomebrewCatalog, vec![cat], fresh()),
            ],
            &[],
        );
        assert!(
            matches!(rows[0].status, RowStatus::CouldntCheck { .. }),
            "{:?}",
            rows[0].status
        );
    }

    #[test]
    fn answer_does_not_depend_on_arrival_order_or_stale_catalogs() {
        let obs = |source: SourceId, available: &str| {
            let mut o = Observation::new(source, "/Applications/P.app", "P");
            o.identity.push(IdentityKey::InstallPath("/applications/p.app".into()));
            o.check = CheckResult::Outdated {
                available: available.into(),
                security: None,
            };
            o
        };
        let a = report(SourceId::Homebrew, vec![obs(SourceId::Homebrew, "2.0")], fresh());
        let b = report(SourceId::VendorFeeds, vec![obs(SourceId::VendorFeeds, "2.1")], fresh());
        let one = run(&[a.clone(), b.clone()], &[]);
        let two = run(&[b, a], &[]);
        assert_eq!(one[0].source, two[0].source);
        assert_eq!(one[0].available_version, two[0].available_version);

        // A stale "up to date" doesn't beat another source's answer.
        let mut cur = Observation::new(SourceId::Homebrew, "p", "P");
        cur.identity.push(IdentityKey::InstallPath("/applications/p.app".into()));
        cur.check = CheckResult::Current { available: None };
        let stale = report(
            SourceId::Homebrew,
            vec![cur],
            Freshness::Stale {
                refreshed_at: 0,
                refresh_hint: "brew update".into(),
            },
        );
        let catalog = report(
            SourceId::HomebrewCatalog,
            vec![obs(SourceId::HomebrewCatalog, "3.0")],
            fresh(),
        );
        let rows = run(&[stale, catalog], &[]);
        assert_eq!(rows[0].status, RowStatus::UpdateAvailable);
    }
}
