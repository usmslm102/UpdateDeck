//! Scan orchestration.
//!
//! [`start_scan`] runs every adapter on a small pool of worker threads (bounded
//! concurrency), each with its own deadline, and streams [`ScanEvent`]s over a
//! channel as soon as each source finishes. A slow or missing source never
//! delays the others: when an adapter overruns its deadline the engine reports
//! it as timed out and moves on (the adapter's child process is killed by
//! [`crate::process::Cmd`] on the same deadline).

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::model::{Freshness, SourceId, SourceOutput, SourceReport, SourceStatus, now_unix};
use crate::process::{CancelToken, ProcessError};

/// Why an adapter could not produce a result.
#[derive(Debug)]
pub enum AdapterError {
    /// Tool missing or source not applicable on this machine.
    Unavailable(String),
    Failed(String),
    Cancelled,
    TimedOut,
}

impl From<ProcessError> for AdapterError {
    fn from(e: ProcessError) -> Self {
        match e {
            ProcessError::NotFound(p) => AdapterError::Unavailable(format!("{p} is not installed")),
            ProcessError::Cancelled => AdapterError::Cancelled,
            ProcessError::TimedOut => AdapterError::TimedOut,
            other => AdapterError::Failed(other.to_string()),
        }
    }
}

/// Passed to an adapter while it runs.
pub struct ScanContext {
    pub cancel: CancelToken,
    pub deadline: Instant,
    source: SourceId,
    events: Sender<ScanEvent>,
}

impl ScanContext {
    /// Report a human-readable progress step ("Reading installed packages…").
    pub fn progress(&self, message: impl Into<String>) {
        let _ = self.events.send(ScanEvent::Progress {
            source: self.source,
            message: message.into(),
        });
    }
    pub fn check_cancelled(&self) -> Result<(), AdapterError> {
        if self.cancel.is_cancelled() {
            Err(AdapterError::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(AdapterError::TimedOut)
        } else {
            Ok(())
        }
    }
    /// A context for calling an adapter directly (tests, diagnostics).
    pub fn standalone(source: SourceId, timeout: Duration) -> (Self, Receiver<ScanEvent>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                cancel: CancelToken::new(),
                deadline: Instant::now() + timeout,
                source,
                events: tx,
            },
            rx,
        )
    }
}

/// One source of installed apps and/or update information.
pub trait SourceAdapter: Send + Sync {
    fn id(&self) -> SourceId;
    /// Upper bound for one run.
    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError>;
}

#[derive(Debug, Clone)]
pub enum ScanEvent {
    Started { source: SourceId },
    Progress { source: SourceId, message: String },
    Finished(Box<SourceReport>),
    AllDone { elapsed: Duration, cancelled: bool },
}

pub struct ScanHandle {
    pub events: Receiver<ScanEvent>,
    cancel: CancelToken,
}

impl ScanHandle {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }
    /// Split into the event receiver and the cancel token.
    pub fn into_parts(self) -> (Receiver<ScanEvent>, CancelToken) {
        (self.events, self.cancel)
    }
}

/// Start a scan on background threads. Returns immediately.
pub fn start_scan(adapters: Vec<Arc<dyn SourceAdapter>>, max_parallel: usize) -> ScanHandle {
    let (tx, rx) = mpsc::channel();
    let cancel = CancelToken::new();
    let handle = ScanHandle {
        events: rx,
        cancel: cancel.clone(),
    };
    let started = Instant::now();
    let queue = Arc::new(Mutex::new(adapters.into_iter().collect::<VecDeque<_>>()));
    let workers = max_parallel.max(1).min(queue.lock().unwrap().len().max(1));

    let mut joins = Vec::new();
    for _ in 0..workers {
        let queue = queue.clone();
        let tx = tx.clone();
        let cancel = cancel.clone();
        joins.push(std::thread::spawn(move || {
            loop {
                let next = queue.lock().unwrap().pop_front();
                let Some(adapter) = next else { break };
                let mut report = run_one(adapter, &cancel, &tx);
                report.redact();
                let _ = tx.send(ScanEvent::Finished(Box::new(report)));
            }
        }));
    }
    std::thread::spawn(move || {
        for j in joins {
            let _ = j.join();
        }
        let _ = tx.send(ScanEvent::AllDone {
            elapsed: started.elapsed(),
            cancelled: cancel.is_cancelled(),
        });
    });
    handle
}

fn run_one(adapter: Arc<dyn SourceAdapter>, cancel: &CancelToken, tx: &Sender<ScanEvent>) -> SourceReport {
    let source = adapter.id();
    let started_at = now_unix();
    let t0 = Instant::now();
    if cancel.is_cancelled() {
        return SourceReport::failed(source, SourceStatus::Cancelled, started_at, 0);
    }
    let _ = tx.send(ScanEvent::Started { source });
    let timeout = adapter.timeout();
    let deadline = t0 + timeout;
    let ctx = ScanContext {
        cancel: cancel.clone(),
        deadline,
        source,
        events: tx.clone(),
    };

    // The adapter runs on its own thread so a stuck adapter can be abandoned
    // at the deadline without holding up this worker.
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| adapter.scan(&ctx)))
            .unwrap_or_else(|_| Err(AdapterError::Failed("the adapter crashed".into())));
        let _ = done_tx.send(result);
    });

    let grace = Duration::from_millis(500);
    let result = loop {
        match done_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(r) => break r,
            Err(RecvTimeoutError::Disconnected) => break Err(AdapterError::Failed("the adapter stopped unexpectedly".into())),
            Err(RecvTimeoutError::Timeout) => {
                if cancel.is_cancelled() {
                    // Give the adapter a moment to notice and clean up.
                    match done_rx.recv_timeout(grace) {
                        Ok(r) => break r,
                        Err(_) => break Err(AdapterError::Cancelled),
                    }
                }
                if Instant::now() >= deadline + grace {
                    break Err(AdapterError::TimedOut);
                }
            }
        }
    };
    let duration_ms = t0.elapsed().as_millis() as u64;
    match result {
        Ok(out) => SourceReport {
            source,
            status: SourceStatus::Ok,
            observations: out.observations,
            freshness: out.freshness.unwrap_or(Freshness::NotApplicable),
            tool_version: out.tool_version,
            notes: out.notes,
            started_at,
            duration_ms,
        },
        Err(e) => {
            let status = match e {
                AdapterError::Unavailable(reason) => SourceStatus::Unavailable { reason },
                AdapterError::Failed(reason) => SourceStatus::Failed { reason },
                AdapterError::Cancelled => SourceStatus::Cancelled,
                AdapterError::TimedOut => SourceStatus::TimedOut {
                    after_secs: timeout.as_secs(),
                },
            };
            SourceReport::failed(source, status, started_at, duration_ms)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Observation;

    struct Fake {
        id: SourceId,
        sleep: Duration,
        timeout: Duration,
        fail: bool,
    }

    impl SourceAdapter for Fake {
        fn id(&self) -> SourceId {
            self.id
        }
        fn timeout(&self) -> Duration {
            self.timeout
        }
        fn scan(&self, ctx: &ScanContext) -> Result<SourceOutput, AdapterError> {
            ctx.progress("working");
            let end = Instant::now() + self.sleep;
            while Instant::now() < end {
                ctx.check_cancelled()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.fail {
                return Err(AdapterError::Unavailable("tool missing".into()));
            }
            Ok(SourceOutput {
                observations: vec![Observation::new(self.id, "x", "X")],
                ..Default::default()
            })
        }
    }

    fn collect(h: ScanHandle) -> Vec<ScanEvent> {
        let mut v = Vec::new();
        while let Ok(e) = h.events.recv_timeout(Duration::from_secs(10)) {
            let done = matches!(e, ScanEvent::AllDone { .. });
            v.push(e);
            if done {
                break;
            }
        }
        v
    }

    fn finished(events: &[ScanEvent]) -> Vec<(SourceId, SourceStatus)> {
        events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Finished(r) => Some((r.source, r.status.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn slow_source_does_not_block_fast_one() {
        let adapters: Vec<Arc<dyn SourceAdapter>> = vec![
            Arc::new(Fake {
                id: SourceId::Homebrew,
                sleep: Duration::from_secs(5),
                timeout: Duration::from_millis(300),
                fail: false,
            }),
            Arc::new(Fake {
                id: SourceId::MacAppBundles,
                sleep: Duration::from_millis(10),
                timeout: Duration::from_secs(5),
                fail: false,
            }),
            Arc::new(Fake {
                id: SourceId::Apt,
                sleep: Duration::ZERO,
                timeout: Duration::from_secs(5),
                fail: true,
            }),
        ];
        let t0 = Instant::now();
        let events = collect(start_scan(adapters, 2));
        assert!(t0.elapsed() < Duration::from_secs(3), "timeout must cut the slow source");
        let f = finished(&events);
        assert_eq!(f.len(), 3);
        // The fast source finished first.
        assert_eq!(f[0].0, SourceId::MacAppBundles);
        assert!(
            f.iter()
                .any(|(s, st)| *s == SourceId::Homebrew && matches!(st, SourceStatus::TimedOut { .. }))
        );
        assert!(
            f.iter()
                .any(|(s, st)| *s == SourceId::Apt && matches!(st, SourceStatus::Unavailable { .. }))
        );
    }

    #[test]
    fn cancel_stops_everything() {
        let adapters: Vec<Arc<dyn SourceAdapter>> = vec![
            Arc::new(Fake {
                id: SourceId::Homebrew,
                sleep: Duration::from_secs(5),
                timeout: Duration::from_secs(10),
                fail: false,
            }),
            Arc::new(Fake {
                id: SourceId::WinGet,
                sleep: Duration::from_secs(5),
                timeout: Duration::from_secs(10),
                fail: false,
            }),
        ];
        let h = start_scan(adapters, 1);
        std::thread::sleep(Duration::from_millis(100));
        h.cancel();
        let t0 = Instant::now();
        let events = collect(h);
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert!(finished(&events).iter().all(|(_, s)| *s == SourceStatus::Cancelled));
        assert!(matches!(events.last(), Some(ScanEvent::AllDone { cancelled: true, .. })));
    }
}
