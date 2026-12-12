//! Fold streamed [`ScanEvent`]s into dashboard state. GUI-independent so a
//! future CLI or read-only MCP server can reuse it.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::cache::{Snapshot, SourceSummary};
use crate::engine::ScanEvent;
use crate::model::*;
use crate::reconcile::{ReconcileInput, reconcile};

/// Live state of one source during a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceState {
    Waiting,
    Running { step: String },
    Done(SourceSummary),
}

pub struct ScanSession {
    pub started_at: UnixTime,
    pub sources: BTreeMap<SourceId, SourceState>,
    reports: Vec<SourceReport>,
    pending_checkers: Vec<SourceId>,
    pub finished: Option<(Duration, bool)>,
}

impl ScanSession {
    pub fn new(sources: &[SourceId]) -> Self {
        Self {
            started_at: now_unix(),
            sources: sources.iter().map(|s| (*s, SourceState::Waiting)).collect(),
            reports: Vec::new(),
            pending_checkers: sources.iter().copied().filter(|s| s.checks_updates()).collect(),
            finished: None,
        }
    }

    /// Returns true when rows need recomputing (a source finished).
    pub fn apply(&mut self, ev: ScanEvent) -> bool {
        match ev {
            ScanEvent::Started { source } => {
                self.sources.insert(
                    source,
                    SourceState::Running {
                        step: "Starting…".into(),
                    },
                );
                false
            }
            ScanEvent::Progress { source, message } => {
                self.sources.insert(source, SourceState::Running { step: message });
                false
            }
            ScanEvent::Finished(report) => {
                self.sources.insert(report.source, SourceState::Done(summary(&report)));
                self.pending_checkers.retain(|s| *s != report.source);
                self.reports.push(*report);
                true
            }
            ScanEvent::AllDone { elapsed, cancelled } => {
                self.finished = Some((elapsed, cancelled));
                // Anything still waiting never ran.
                self.pending_checkers.clear();
                true
            }
        }
    }

    pub fn reports(&self) -> &[SourceReport] {
        &self.reports
    }

    pub fn has_results(&self) -> bool {
        !self.reports.is_empty()
    }

    pub fn rows(&self) -> Vec<AppRow> {
        reconcile(&ReconcileInput {
            reports: &self.reports,
            pending: &self.pending_checkers,
            now: now_unix(),
        })
    }

    pub fn snapshot(&self, rows: Vec<AppRow>) -> Snapshot {
        let complete = matches!(self.finished, Some((_, false)));
        Snapshot::new(self.started_at, complete, self.reports.iter().map(summary).collect(), rows)
    }
}

pub fn summary(r: &SourceReport) -> SourceSummary {
    let mut notes = r.notes.clone();
    match &r.freshness {
        Freshness::Stale {
            refreshed_at,
            refresh_hint,
        } => notes.push(format!(
            "Catalog last refreshed {} (older than 7 days). Refresh it with `{refresh_hint}`.",
            crate::timefmt::relative(*refreshed_at, now_unix())
        )),
        Freshness::Fresh { refreshed_at: Some(t) } => {
            let line = format!("Catalog refreshed {}.", crate::timefmt::relative(*t, now_unix()));
            if !notes.iter().any(|n| n.contains("refreshed")) {
                notes.push(line);
            }
        }
        _ => {}
    }
    SourceSummary {
        source: r.source,
        status: r.status.clone(),
        items: r.observations.len(),
        duration_ms: r.duration_ms,
        tool_version: r.tool_version.clone(),
        notes,
    }
}
