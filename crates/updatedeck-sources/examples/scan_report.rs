//! Developer diagnostic (not a product CLI): run the real platform scan
//! headless and print per-source timing and group counts.
//!
//! `cargo run -p updatedeck-sources --example scan_report [-- --rows]`

use std::time::Instant;

use updatedeck_core::engine::{ScanEvent, start_scan};
use updatedeck_core::model::*;
use updatedeck_core::reconcile::{ReconcileInput, group_counts, reconcile};

fn main() {
    let show_rows = std::env::args().any(|a| a == "--rows");
    let adapters = updatedeck_sources::default_adapters();
    let mut pending = updatedeck_sources::checking_sources(&adapters);
    let t0 = Instant::now();
    let handle = start_scan(adapters, 4);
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
    let c = group_counts(&rows);
    for g in Group::ALL {
        println!("  {:<18} {}", g.label(), c[g as usize]);
    }
    println!(
        "time to first source result: {} ms",
        first_result.map(|d| d.as_millis()).unwrap_or(0)
    );
    if show_rows {
        for r in &rows {
            println!(
                "{:<16} | {:<34} | {:<18} | {:<18} | {:<12} | {:<28} | {}",
                r.status.label(),
                r.name,
                r.installed_version.as_deref().unwrap_or("—"),
                r.available_version.as_deref().unwrap_or("—"),
                r.source.map(|s| s.label()).unwrap_or("—"),
                r.evidence.label(),
                r.action.label
            );
        }
    }
}
