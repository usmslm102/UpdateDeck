//! UpdateDeck desktop app.
//!
//! Flags (for development and measurement; UpdateDeck has no CLI product):
//! * `--fixture <N>`       show N synthetic rows instead of scanning
//! * `--smoke-test`        5,000-row fixture, exercise the table, report, quit
//! * `--metrics`           print timings and idle memory to stderr
//! * `--metrics-out <p>`   also write them as JSON
//! * `--no-cache`          ignore the last saved scan
//! * `--no-auto-scan`      don't start a scan on launch
//! * `--screenshots <dir>` (feature `screenshots`) render a UI tour to PNGs, quit

// Release builds on Windows are GUI apps: no console window opens with them.
// (Development flags that print to stderr are for debug builds or
// `--metrics-out`.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod dashboard;
mod details;
mod metrics;
mod table;

use std::time::Instant;

use gpui_kit::component::Theme;
use gpui_kit::*;

use dashboard::{Dashboard, Options};
use metrics::Metrics;

fn main() {
    let process_start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();

    let smoke_test = flag("--smoke-test");
    let fixture_rows = if smoke_test {
        Some(5000)
    } else {
        value("--fixture").and_then(|v| v.parse().ok())
    };
    let mut metrics = Metrics {
        enabled: flag("--metrics") || smoke_test,
        out_path: value("--metrics-out"),
        process_start: Some(process_start),
        ..Default::default()
    };
    if fixture_rows.is_some() {
        metrics.fixture_rows = fixture_rows;
    }
    let opts = Options {
        fixture_rows,
        smoke_test,
        use_cache: !flag("--no-cache"),
        auto_scan: !flag("--no-auto-scan") && fixture_rows.is_none(),
        screenshots: value("--screenshots").map(Into::into),
    };

    let trace = metrics.enabled;
    let t = move |what: &str| {
        if trace {
            eprintln!("[updatedeck] {what}: {:?}", process_start.elapsed());
        }
    };
    t("main");
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        t("app running");
        gpui_kit::init(cx);
        t("kit init");
        dashboard::bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(900.), px(560.))),
            // Matches the Linux .desktop file, so the dock shows its icon.
            app_id: Some("updatedeck".into()),
            titlebar: Some(TitlebarOptions {
                title: Some("UpdateDeck".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            t("window created");
            Theme::sync_system_appearance(Some(window), cx);
            cx.new(|cx| Dashboard::new(opts, metrics, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
