//! Developer diagnostic (not a product CLI): run the real platform scan
//! headless and print per-source timing and group counts.
//!
//! `cargo run -p updatedeck-sources --example scan_report [-- --rows] [--offline]`
//!
//! Uses the app's saved settings; `--offline` turns every online check off.
//! `--suggest-github` only lists the GitHub repositories apps name themselves.

use std::time::Instant;

use updatedeck_core::engine::{ScanEvent, start_scan};
use updatedeck_core::model::*;
use updatedeck_core::reconcile::{ReconcileInput, group_counts, reconcile};

fn main() {
    if std::env::args().any(|a| a == "--suggest-github") {
        let roots = updatedeck_sources::mac_apps::default_roots();
        for app in updatedeck_sources::mac_apps::list_bundles(&roots) {
            let s = updatedeck_sources::github::suggest_repos(&app);
            if !s.is_empty() {
                println!("{} -> {}", app.display(), s.join(", "));
            }
        }
        return;
    }
    let show_rows = std::env::args().any(|a| a == "--rows");
    let mut settings = updatedeck_core::settings::default_path()
        .map(|p| {
            let (s, problem) = updatedeck_core::settings::load(&p);
            if let Some(problem) = problem {
                eprintln!("{problem} Online checks are off.");
            }
            s
        })
        .unwrap_or_else(updatedeck_core::settings::fail_closed);
    if std::env::args().any(|a| a == "--offline") {
        settings.online = updatedeck_core::settings::OnlineChecks::none();
    }
    let adapters = updatedeck_sources::default_adapters(&settings);
    let mut pending = updatedeck_sources::checking_sources(&adapters);
    let t0 = Instant::now();
    let handle = start_scan(adapters, 6);
    let mut reports = Vec::new();
    let mut first_result = None;
    for ev in handle.events.iter() {
        match ev {
            ScanEvent::Started { source } => println!("[{:>6} ms] started  {}", t0.elapsed().as_millis(), source.label()),
            ScanEvent::Progress { source, message } => {
                println!("[{:>6} ms] {}: {message}", t0.elapsed().as_millis(), source.label())
            }
            ScanEvent::Finished(r) => {
                first_result.get_or_insert(t0.elapsed());
                println!(
                    "[{:>6} ms] finished {} in {} ms: {} ({} items, freshness {:?})",
                    t0.elapsed().as_millis(),
                    r.source.label(),
                    r.duration_ms,
                    r.status.describe(),
                    r.observations.len(),
                    r.freshness
                );
                for n in &r.notes {
                    println!("             note: {n}");
                }
                pending.retain(|s| *s != r.source);
                reports.push(*r);
            }
            ScanEvent::AllDone { elapsed, cancelled } => {
                println!("all done in {} ms (cancelled: {cancelled})", elapsed.as_millis());
                break;
            }
        }
    }
    let t1 = Instant::now();
    let rows = reconcile(&ReconcileInput {
        reports: &reports,
        pending: &pending,
        now: now_unix(),
    });
    println!("reconciled {} rows in {} µs", rows.len(), t1.elapsed().as_micros());
    for area in Area::ALL {
        let in_area: Vec<AppRow> = rows.iter().filter(|r| r.area == area).cloned().collect();
        let c = group_counts(&in_area);
        println!("{} ({} rows)", area.label(), in_area.len());
        for g in Group::ALL {
            println!("  {:<18} {}", g.label(), c[g as usize]);
        }
    }
    println!(
        "time to first source result: {} ms",
        first_result.map(|d| d.as_millis()).unwrap_or(0)
    );
    if show_rows {
        for r in &rows {
            println!(
                "{:<9} | {:<16} | {:<34} | {:<18} | {:<18} | {:<16} | {:<28} | {}",
                r.area.label(),
                r.status.label(),
                r.name,
                r.installed_version.as_deref().unwrap_or("—"),
                r.available_version.as_deref().unwrap_or("—"),
                r.source.map(|s| s.label()).unwrap_or("—"),
                r.evidence.label(),
                r.action.label
            );
            if let RowStatus::CouldntCheck { reason } = &r.status
                && std::env::args().any(|a| a == "--why")
            {
                println!("          why: {reason}");
            }
        }
    }
}
