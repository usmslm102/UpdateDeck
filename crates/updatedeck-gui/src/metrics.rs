//! Startup and scan timings, idle memory, and the 5,000-row table smoke test.
//! Printed to stderr with `--metrics` and written as JSON with
//! `--metrics-out <path>`. Nothing is ever sent anywhere.

use std::time::{Duration, Instant};

use serde_json::json;

#[derive(Default)]
pub struct Metrics {
    pub enabled: bool,
    pub out_path: Option<String>,
    pub process_start: Option<Instant>,
    pub cache_load: Option<Duration>,
    pub cached_rows: usize,
    pub first_render: Option<Duration>,
    pub scan_started: Option<Instant>,
    pub first_result: Option<Duration>,
    pub full_scan: Option<Duration>,
    pub per_source: Vec<serde_json::Value>,
    pub rows: usize,
    pub idle_rss_bytes: Option<u64>,
    /// (step, ms until the next frame was presented, ms of filter+sort work if any)
    pub smoke: Vec<(String, Option<f64>, Option<f64>)>,
    pub fixture_rows: Option<usize>,
}

impl Metrics {
    pub fn since_start(&self) -> Duration {
        self.process_start.map(|t| t.elapsed()).unwrap_or_default()
    }

    pub fn sample_memory(&mut self) {
        self.idle_rss_bytes = memory_stats::memory_stats().map(|m| m.physical_mem as u64);
    }

    pub fn to_json(&self) -> serde_json::Value {
        let ms = |d: Option<Duration>| d.map(|d| (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0);
        json!({
            "machine": machine(),
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "cache_load_ms": ms(self.cache_load),
            "cached_rows": self.cached_rows,
            "startup_to_first_render_ms": ms(self.first_render),
            "time_to_first_scan_result_ms": ms(self.first_result),
            "full_scan_ms": ms(self.full_scan),
            "sources": self.per_source,
            "rows": self.rows,
            "fixture_rows": self.fixture_rows,
            "idle_memory_mb": self.idle_rss_bytes.map(|b| (b as f64 / 1_048_576.0 * 10.0).round() / 10.0),
            "smoke_test": self.smoke.iter().map(|(k, frame, work)| json!({
                "step": k,
                // null: no frame was drawn within 5 s (window hidden, or the screen locked).
                "to_next_frame_ms": frame.map(|f| (f * 100.0).round() / 100.0),
                "filter_sort_ms": work.map(|w| (w * 100.0).round() / 100.0),
            })).collect::<Vec<_>>(),
        })
    }

    pub fn report(&self) {
        if !self.enabled && self.out_path.is_none() {
            return;
        }
        let j = self.to_json();
        let text = serde_json::to_string_pretty(&j).unwrap_or_default();
        if self.enabled {
            eprintln!("[updatedeck metrics]\n{text}");
        }
        if let Some(p) = &self.out_path
            && let Err(e) = std::fs::write(p, &text)
        {
            eprintln!("could not write metrics to {p}: {e}");
        }
    }
}

fn machine() -> serde_json::Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
    })
}
