//! The one dashboard: Check now, last scan time, per-source progress, four
//! groups as tabs, a searchable sortable table and a details panel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, Theme, ThemeMode, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, h_resizable,
    input::{Input, InputEvent, InputState},
    resizable_panel,
    scroll::ScrollableElement as _,
    switch::Switch,
    tab::{Tab, TabBar},
    table::{ColumnSort, DataTable, TableEvent, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use updatedeck_core::cache::{self, Snapshot, SourceSummary};
use updatedeck_core::engine::{ScanEvent, start_scan};
use updatedeck_core::matrix::{self, Support};
use updatedeck_core::model::*;
use updatedeck_core::process::CancelToken;
use updatedeck_core::reconcile::{ReconcileInput, reconcile};
use updatedeck_core::session::{ScanSession, SourceState};
use updatedeck_core::settings::{self, Settings};
use updatedeck_core::{fixture, timefmt};

use crate::details;
use crate::metrics::Metrics;
use crate::table::{AppTable, Filter};

actions!(
    updatedeck,
    [
        CheckNow,
        CancelScan,
        FocusSearch,
        ToggleTheme,
        NextTab,
        PrevTab,
        ShowSources,
        ShowApps,
        ShowDeveloper,
        OpenSettings
    ]
);

/// `cmd-` on macOS, `ctrl-` elsewhere.
macro_rules! primary_mod {
    ($k:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $k)
        } else {
            concat!("ctrl-", $k)
        }
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(primary_mod!("r"), CheckNow, Some("Dashboard")),
        KeyBinding::new(primary_mod!("."), CancelScan, Some("Dashboard")),
        KeyBinding::new(primary_mod!("f"), FocusSearch, Some("Dashboard")),
        KeyBinding::new(primary_mod!("shift-l"), ToggleTheme, Some("Dashboard")),
        KeyBinding::new("ctrl-tab", NextTab, Some("Dashboard")),
        KeyBinding::new("ctrl-shift-tab", PrevTab, Some("Dashboard")),
        KeyBinding::new(primary_mod!("i"), ShowSources, Some("Dashboard")),
        KeyBinding::new(primary_mod!("1"), ShowApps, Some("Dashboard")),
        KeyBinding::new(primary_mod!("2"), ShowDeveloper, Some("Dashboard")),
        KeyBinding::new(primary_mod!(","), OpenSettings, Some("Dashboard")),
    ]);
}

#[derive(Clone, Debug, PartialEq)]
enum DataOrigin {
    Empty,
    Cached { scanned_at: UnixTime, complete: bool },
    Live,
    Fixture(usize),
}

pub struct Options {
    pub fixture_rows: Option<usize>,
    pub smoke_test: bool,
    pub use_cache: bool,
    pub auto_scan: bool,
    /// Development: render screenshots to this directory, then quit.
    pub screenshots: Option<std::path::PathBuf>,
}

pub struct Dashboard {
    focus: FocusHandle,
    table: Entity<TableState<AppTable>>,
    search: Entity<InputState>,
    filter: Filter,
    user_picked_tab: bool,
    /// Apps or developer packages.
    area: Area,
    user_picked_area: bool,
    /// Group counts and totals per area.
    area_counts: [[usize; 4]; 2],
    area_totals: [usize; 2],
    settings: Settings,
    settings_path: Option<std::path::PathBuf>,
    selected: Option<AppRow>,
    origin: DataOrigin,
    sources: Vec<SourceSummary>,
    session: Option<ScanSession>,
    cancel: Option<CancelToken>,
    scan_task: Option<Task<()>>,
    cache_path: Option<std::path::PathBuf>,
    user_theme: bool,
    screenshots: Option<std::path::PathBuf>,
    screenshots_pending: bool,
    pub metrics: Metrics,
    _subscriptions: Vec<Subscription>,
}

impl Dashboard {
    pub fn new(opts: Options, mut metrics: Metrics, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let table = cx.new(|cx| TableState::new(AppTable::new(), window, cx).col_movable(false));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search apps, packages or publishers"));

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&search, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let _ = input;
                this.apply_query(cx);
            }
        }));
        subs.push(cx.subscribe(&table, |this, table, event, cx| match event {
            TableEvent::SelectRow(ix) | TableEvent::DoubleClickedRow(ix) | TableEvent::SelectCell(ix, _) => {
                this.selected = table.read(cx).delegate().row_at(*ix).cloned();
                cx.notify();
            }
            TableEvent::ClearSelection => {
                this.selected = None;
                cx.notify();
            }
            _ => {}
        }));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            if !this.user_theme {
                Theme::sync_system_appearance(Some(window), cx);
            }
        }));

        let cache_path = if opts.use_cache && opts.fixture_rows.is_none() {
            cache::default_path()
        } else {
            None
        };
        // Fixture and smoke-test runs never read or write the user's settings.
        let settings_path = if opts.fixture_rows.is_none() && !opts.smoke_test {
            settings::default_path()
        } else {
            None
        };
        let settings = match &settings_path {
            Some(p) => settings::load(p),
            None => Settings {
                online_notice_seen: true,
                ..Default::default()
            },
        };
        let mut this = Self {
            focus,
            table,
            search,
            filter: Filter::All,
            user_picked_tab: false,
            area: Area::Apps,
            user_picked_area: false,
            area_counts: [[0; 4]; 2],
            area_totals: [0; 2],
            settings,
            settings_path,
            selected: None,
            origin: DataOrigin::Empty,
            sources: Vec::new(),
            session: None,
            cancel: None,
            scan_task: None,
            cache_path,
            user_theme: false,
            screenshots: opts.screenshots.clone(),
            screenshots_pending: false,
            metrics: Metrics::default(),
            _subscriptions: subs,
        };

        this.metrics = std::mem::take(&mut metrics);
        // Last known inventory first: no package manager or network involved.
        if let Some(n) = opts.fixture_rows {
            // The smoke test keeps all 5,000 rows in one view.
            let rows = if opts.smoke_test {
                fixture::rows(n, now_unix())
            } else {
                fixture::rows_mixed(n, now_unix())
            };
            this.metrics.fixture_rows = Some(n);
            this.origin = DataOrigin::Fixture(n);
            this.set_rows(rows, cx);
        } else if let Some(path) = &this.cache_path {
            let t0 = Instant::now();
            if let Some(snap) = cache::load(path) {
                this.metrics.cache_load = Some(t0.elapsed());
                this.metrics.cached_rows = snap.rows.len();
                this.origin = DataOrigin::Cached {
                    scanned_at: snap.scanned_at,
                    complete: snap.complete,
                };
                this.sources = snap.sources;
                this.set_rows(snap.rows, cx);
            }
        }
        this.focus.focus(window, cx);

        let stale_cache = match this.origin {
            DataOrigin::Cached { scanned_at, complete } => !complete || now_unix().saturating_sub(scanned_at) > 6 * 3600,
            DataOrigin::Empty => true,
            _ => false,
        };
        if opts.auto_scan && stale_cache {
            // Start after the first frame so the window paints first.
            cx.on_next_frame(window, |this, window, cx| this.start_scan(window, cx));
        } else if !opts.smoke_test {
            // No scan on launch: report startup metrics once idle.
            this.after_scan_done(cx);
        }
        if this.screenshots.is_some() && !opts.auto_scan {
            cx.on_next_frame(window, |this, window, cx| this.run_screenshots(window, cx));
        }
        if opts.smoke_test {
            cx.on_next_frame(window, |this, window, cx| this.run_smoke_test(window, cx));
        }
        this
    }

    // ----------------------------------------------------------------- data

    fn counts(&self) -> [usize; 4] {
        self.area_counts[self.area as usize]
    }
    fn total(&self) -> usize {
        self.area_totals[self.area as usize]
    }

    /// The tab to open on: the most important non-empty group.
    fn auto_filter(&self) -> Filter {
        let c = self.counts();
        if c[0] > 0 {
            Filter::Group(Group::Security)
        } else if c[1] > 0 {
            Filter::Group(Group::Other)
        } else {
            Filter::All
        }
    }

    fn set_rows(&mut self, rows: Vec<AppRow>, cx: &mut Context<Self>) {
        for area in Area::ALL {
            let in_area: Vec<&AppRow> = rows.iter().filter(|r| r.area == area).collect();
            let mut c = [0usize; 4];
            for r in &in_area {
                c[r.group() as usize] += 1;
            }
            self.area_counts[area as usize] = c;
            self.area_totals[area as usize] = in_area.len();
        }
        self.metrics.rows = rows.len();
        if !self.user_picked_area {
            // Open on whichever view has something; prefer Apps.
            let apps = self.area_totals[Area::Apps as usize];
            let dev = self.area_totals[Area::Developer as usize];
            self.area = if apps == 0 && dev > 0 { Area::Developer } else { Area::Apps };
        }
        if !self.user_picked_tab {
            self.filter = self.auto_filter();
        }
        let filter = self.filter;
        let area = self.area;
        let rows = Arc::new(rows);
        self.table.update(cx, |t, cx| {
            AppTable::update(
                t,
                |d| {
                    d.set_rows(rows);
                    d.set_area(area);
                    d.set_filter(filter);
                },
                cx,
            )
        });
        self.sync_selection(cx);
        cx.notify();
    }

    /// Filter the table by the search box's current text.
    fn apply_query(&mut self, cx: &mut Context<Self>) {
        let q = self.search.read(cx).value().to_string();
        self.table.update(cx, |t, cx| AppTable::update(t, |d| d.set_query(q), cx));
        self.sync_selection(cx);
    }

    /// Keep the details panel on the same app (by key) after rows change.
    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = &self.selected {
            let fresh = self
                .table
                .read(cx)
                .delegate()
                .rows()
                .iter()
                .find(|r| r.key == sel.key)
                .cloned();
            self.selected = fresh;
        }
    }

    fn set_area(&mut self, area: Area, cx: &mut Context<Self>) {
        self.area = area;
        self.user_picked_area = true;
        // Each view opens on its own most important group.
        self.user_picked_tab = false;
        self.filter = self.auto_filter();
        let filter = self.filter;
        self.table.update(cx, |t, cx| {
            AppTable::update(
                t,
                |d| {
                    d.set_area(area);
                    d.set_filter(filter);
                },
                cx,
            )
        });
        self.sync_selection(cx);
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.settings_path.clone() {
            let s = self.settings;
            cx.background_spawn(async move {
                if let Err(e) = settings::save(&path, &s) {
                    eprintln!("could not save settings: {e}");
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.table
            .update(cx, |t, cx| AppTable::update(t, |d| d.set_filter(filter), cx));
        cx.notify();
    }

    // ----------------------------------------------------------------- scan

    pub fn scanning(&self) -> bool {
        self.scan_task.is_some()
    }

    fn start_scan(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.scanning() {
            return;
        }
        let adapters = updatedeck_sources::default_adapters(&self.settings);
        if adapters.is_empty() {
            return;
        }
        let ids: Vec<SourceId> = adapters.iter().map(|a| a.id()).collect();
        let (rx, cancel) = start_scan(adapters, 6).into_parts();
        self.session = Some(ScanSession::new(&ids));
        self.cancel = Some(cancel);
        self.metrics.scan_started = Some(Instant::now());
        self.metrics.first_result = None;
        cx.notify();

        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let mut rx = rx;
            loop {
                // Block on the channel on a background thread, never the UI.
                let (batch, back) = cx
                    .background_spawn(async move {
                        let mut v = Vec::new();
                        if let Ok(e) = rx.recv() {
                            v.push(e);
                            std::thread::sleep(Duration::from_millis(16));
                            while let Ok(e) = rx.try_recv() {
                                v.push(e);
                            }
                        }
                        (v, rx)
                    })
                    .await;
                rx = back;
                if batch.is_empty() {
                    break;
                }
                let done = batch.iter().any(|e| matches!(e, ScanEvent::AllDone { .. }));
                // Fold events on the UI thread (cheap), reconcile off it.
                let Ok(input) = this.update(cx, |this, cx| this.apply_events(batch, cx)) else {
                    break;
                };
                if let Some((reports, pending)) = input {
                    let rows = cx
                        .background_spawn(async move {
                            reconcile(&ReconcileInput {
                                reports: &reports,
                                pending: &pending,
                                now: now_unix(),
                            })
                        })
                        .await;
                    if this.update(cx, |this, cx| this.on_rows(rows, done, cx)).is_err() {
                        break;
                    }
                }
                if done {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.scan_task = None;
                this.cancel = None;
                cx.notify();
            });
        }));
    }

    /// Returns reconcile input when rows must be recomputed.
    fn apply_events(&mut self, batch: Vec<ScanEvent>, cx: &mut Context<Self>) -> Option<(Vec<SourceReport>, Vec<SourceId>)> {
        let session = self.session.as_mut()?;
        let mut changed = false;
        for ev in batch {
            if let ScanEvent::Finished(r) = &ev {
                if self.metrics.first_result.is_none() {
                    self.metrics.first_result = self.metrics.scan_started.map(|t| t.elapsed());
                }
                self.metrics.per_source.push(serde_json::json!({
                    "source": r.source.label(),
                    "ms": r.duration_ms,
                    "status": r.status.describe(),
                    "items": r.observations.len(),
                }));
            }
            if let ScanEvent::AllDone { elapsed, .. } = &ev {
                self.metrics.full_scan = Some(*elapsed);
            }
            changed |= session.apply(ev);
        }
        cx.notify();
        if !changed || !session.has_results() {
            return None;
        }
        let pending: Vec<SourceId> = if session.finished.is_some() {
            Vec::new()
        } else {
            session
                .sources
                .iter()
                .filter(|(s, st)| s.checks_updates() && !matches!(st, SourceState::Done(_)))
                .map(|(s, _)| *s)
                .collect()
        };
        Some((session.reports().to_vec(), pending))
    }

    fn on_rows(&mut self, rows: Vec<AppRow>, done: bool, cx: &mut Context<Self>) {
        self.origin = DataOrigin::Live;
        if done && let Some(session) = &self.session {
            let snap: Snapshot = session.snapshot(rows.clone());
            self.sources = snap.sources.clone();
            if let Some(path) = self.cache_path.clone() {
                cx.background_spawn(async move {
                    if let Err(e) = cache::save(&path, &snap) {
                        eprintln!("could not save last scan: {e}");
                    }
                })
                .detach();
            }
        }
        self.set_rows(rows, cx);
        if done {
            self.after_scan_done(cx);
            if self.screenshots.is_some() {
                self.screenshots_pending = true;
                cx.notify();
            }
        }
    }

    fn after_scan_done(&mut self, cx: &mut Context<Self>) {
        // Idle memory: sample once things have settled.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |this, _| {
                this.metrics.sample_memory();
                this.metrics.report();
            });
        })
        .detach();
    }

    fn cancel_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &self.cancel {
            c.cancel();
            cx.notify();
        }
    }

    // ----------------------------------------------------------------- smoke test

    /// Exercise the same table with the 5,000-row fixture: filter by tab,
    /// search, sort, scroll to the end and select; time each step including
    /// the next frame, then quit.
    fn run_smoke_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            type Step = Box<dyn Fn(&mut Dashboard, &mut Window, &mut Context<Dashboard>)>;
            let steps: Vec<(&str, Step)> = vec![
                (
                    "tab: Security updates",
                    Box::new(|d, _, cx| d.set_filter(Filter::Group(Group::Security), cx)),
                ),
                ("tab: All apps", Box::new(|d, _, cx| d.set_filter(Filter::All, cx))),
                (
                    "search: \"atlas\"",
                    Box::new(|d, w, cx| {
                        d.search.update(cx, |s, cx| s.set_value("atlas", w, cx));
                        d.apply_query(cx)
                    }),
                ),
                (
                    "search: \"atlas studio 4\"",
                    Box::new(|d, w, cx| {
                        d.search.update(cx, |s, cx| s.set_value("atlas studio 4", w, cx));
                        d.apply_query(cx)
                    }),
                ),
                (
                    "clear search",
                    Box::new(|d, w, cx| {
                        d.search.update(cx, |s, cx| s.set_value("", w, cx));
                        d.apply_query(cx)
                    }),
                ),
                (
                    "sort: App descending",
                    Box::new(|d, _, cx| {
                        d.table
                            .update(cx, |t, cx| AppTable::update(t, |a| a.set_sort(0, ColumnSort::Descending), cx))
                    }),
                ),
                (
                    "sort: Status ascending",
                    Box::new(|d, _, cx| {
                        d.table
                            .update(cx, |t, cx| AppTable::update(t, |a| a.set_sort(1, ColumnSort::Ascending), cx))
                    }),
                ),
                (
                    "sort: Installed ascending",
                    Box::new(|d, _, cx| {
                        d.table
                            .update(cx, |t, cx| AppTable::update(t, |a| a.set_sort(2, ColumnSort::Ascending), cx))
                    }),
                ),
                (
                    "scroll to last row + select",
                    Box::new(|d, _, cx| {
                        d.table.update(cx, |t, cx| {
                            let last = t.delegate().visible_len().saturating_sub(1);
                            t.scroll_to_row(last, cx);
                            t.set_selected_row(last, cx);
                        })
                    }),
                ),
                (
                    "scroll to top",
                    Box::new(|d, _, cx| d.table.update(cx, |t, cx| t.scroll_to_row(0, cx))),
                ),
            ];
            cx.background_executor().timer(Duration::from_millis(300)).await;
            for (name, step) in steps {
                let (tx, rx) = std::sync::mpsc::channel::<Duration>();
                let mut before = 0;
                let _ = this.update_in(cx, |this, window, cx| {
                    before = this.table.read(cx).delegate().rebuilds;
                    let t0 = Instant::now();
                    step(this, window, cx);
                    window.on_next_frame(move |_, _| {
                        let _ = tx.send(t0.elapsed());
                    });
                    window.refresh();
                });
                let mut waited = Duration::ZERO;
                let frame = loop {
                    if let Ok(d) = rx.try_recv() {
                        break Some(d);
                    }
                    if waited > Duration::from_secs(5) {
                        break None;
                    }
                    cx.background_executor().timer(Duration::from_millis(1)).await;
                    waited += Duration::from_millis(1);
                };
                let _ = this.update(cx, |this, cx| {
                    let d = this.table.read(cx).delegate();
                    let compute = (d.rebuilds > before).then_some(d.last_refilter.as_secs_f64() * 1000.0);
                    this.metrics
                        .smoke
                        .push((name.to_string(), frame.map(|d| d.as_secs_f64() * 1000.0), compute));
                });
                cx.background_executor().timer(Duration::from_millis(150)).await;
            }
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                this.metrics.sample_memory();
                this.metrics.report();
                cx.quit();
            });
        })
        .detach();
    }

    /// Development aid: render a fixed tour of the UI to PNG files.
    fn run_screenshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.screenshots.clone() else { return };
        let _ = std::fs::create_dir_all(&dir);
        cx.spawn_in(window, async move |this, cx| {
            type Step = Box<dyn Fn(&mut Dashboard, &mut Window, &mut Context<Dashboard>)>;
            let select_first: fn(&mut Dashboard, &mut Window, &mut Context<Dashboard>) = |d, _, cx| {
                d.table.update(cx, |t, cx| {
                    if t.delegate().visible_len() > 0 {
                        t.set_selected_row(0, cx);
                    }
                });
                d.selected = d.table.read(cx).delegate().row_at(0).cloned();
            };
            let steps: Vec<(&str, Step)> = vec![
                ("01-overview", Box::new(|_, _, _| {})),
                ("02-details", Box::new(select_first)),
                (
                    "03-couldnt-check",
                    Box::new(move |d, w, cx| {
                        d.user_picked_tab = true;
                        d.set_filter(Filter::Group(Group::CouldntCheck), cx);
                        select_first(d, w, cx);
                    }),
                ),
                (
                    "04-developer",
                    Box::new(move |d, w, cx| {
                        d.set_area(Area::Developer, cx);
                        select_first(d, w, cx);
                    }),
                ),
                (
                    "05-theme-toggled",
                    Box::new(|d, w, cx| {
                        d.set_area(Area::Apps, cx);
                        d.user_picked_tab = true;
                        d.set_filter(Filter::Group(Group::Other), cx);
                        d.toggle_theme(w, cx);
                    }),
                ),
                ("06-sources", Box::new(|d, w, cx| d.open_sources_dialog(w, cx))),
                (
                    "07-settings",
                    Box::new(|d, w, cx| {
                        w.close_all_dialogs(cx);
                        d.open_settings_dialog(w, cx);
                    }),
                ),
            ];
            for (name, step) in steps {
                let _ = this.update_in(cx, |this, window, cx| {
                    step(this, window, cx);
                    window.refresh();
                    cx.notify();
                });
                // A background window isn't redrawn on its own, so pump frames
                // over time to let animations (tab underline, dialogs) finish.
                for _ in 0..10 {
                    cx.background_executor().timer(Duration::from_millis(80)).await;
                    #[cfg(feature = "screenshots")]
                    let _ = cx.update(|window, cx| {
                        window.refresh();
                        window.draw(cx).clear(cx);
                    });
                }
                let dir = dir.clone();
                let _ = cx.update(move |window, _cx| {
                    // A background window may not be redrawn between steps, so draw explicitly.
                    // Twice: some elements (tab underline, dialog layer) settle a frame later.
                    #[cfg(feature = "screenshots")]
                    for _ in 0..2 {
                        window.refresh();
                        window.draw(_cx).clear(_cx);
                    }
                    #[cfg(feature = "screenshots")]
                    match window.render_to_image() {
                        Ok(img) => {
                            let path = dir.join(format!("{name}.png"));
                            if let Err(e) = img.save(&path) {
                                eprintln!("screenshot {}: {e}", path.display());
                            } else {
                                eprintln!("wrote {}", path.display());
                            }
                        }
                        Err(e) => eprintln!("screenshot failed: {e}"),
                    }
                    #[cfg(not(feature = "screenshots"))]
                    {
                        let _ = (window, &dir, name);
                        eprintln!("build with --features screenshots to capture {name}");
                    }
                });
            }
            let _ = this.update(cx, |_, cx| cx.quit());
        })
        .detach();
    }

    // ----------------------------------------------------------------- dialogs

    fn open_sources_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sources = self.source_lines();
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let border = cx.theme().border;
            let mut body = v_flex().gap_4();
            body = body.child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("This computer"));
            if sources.is_empty() {
                body = body.child(div().text_sm().text_color(muted).child("No scan has run yet."));
            }
            for (label, status, notes) in &sources {
                let mut b = v_flex().gap_1().child(h_flex().gap_2().child(div().font_weight(FontWeight::MEDIUM).child(label.clone())).child(div().text_sm().child(status.clone())));
                for n in notes {
                    b = b.child(div().text_sm().text_color(muted).child(format!("• {n}")));
                }
                body = body.child(b);
            }
            body = body.child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Coverage matrix"));
            body = body.child(div().text_sm().text_color(muted).child(
                "Detect = can list installed apps. Check = can verify updates. Guide = can point to the right updater. Apply = installs updates (never in v0.1: UpdateDeck is read-only).",
            ));
            let cell = |t: String, w: f32| div().w(px(w)).flex_none().text_sm().child(t);
            let mut grid = v_flex().border_1().border_color(border).rounded_md();
            grid = grid.child(
                h_flex()
                    .px_2()
                    .py_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(cell("Source".into(), 170.))
                    .child(cell("Platform".into(), 160.))
                    .child(cell("Detect".into(), 70.))
                    .child(cell("Check".into(), 70.))
                    .child(cell("Guide".into(), 70.))
                    .child(cell("Apply".into(), 60.))
                    .child(cell("Status".into(), 110.)),
            );
            for c in matrix::MATRIX {
                let s = |x: Support| x.label().to_string();
                grid = grid.child(
                    v_flex()
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .child(cell(c.source.label().into(), 170.))
                                .child(cell(c.platform.into(), 160.))
                                .child(cell(s(c.detect), 70.))
                                .child(cell(s(c.check), 70.))
                                .child(cell(s(c.guide), 70.))
                                .child(cell(s(c.apply), 60.))
                                .child(cell(if c.implemented { "Available".into() } else { "Roadmap".into() }, 90.)),
                        )
                        .when(!c.note.is_empty(), |el| el.child(div().text_xs().text_color(muted).child(c.note))),
                );
            }
            body = body.child(grid);
            dialog.title("Sources and coverage").w(px(840.)).child(div().id("sources-body").max_h(px(560.)).overflow_y_scrollbar().child(body))
        });
    }

    fn source_lines(&self) -> Vec<(String, String, Vec<String>)> {
        if let Some(session) = &self.session {
            session
                .sources
                .iter()
                .map(|(s, st)| match st {
                    SourceState::Waiting => (s.label().to_string(), "Waiting".into(), vec![]),
                    SourceState::Running { step } => (s.label().to_string(), "Checking…".into(), vec![step.clone()]),
                    SourceState::Done(sum) => summary_line(sum),
                })
                .collect()
        } else {
            self.sources.iter().map(summary_line).collect()
        }
    }

    // ----------------------------------------------------------------- render pieces

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let scanning = self.scanning();
        let now = now_unix();
        let last = match &self.origin {
            DataOrigin::Empty => "Not checked yet".to_string(),
            DataOrigin::Cached { scanned_at, complete } => format!(
                "Last checked {}{}",
                timefmt::relative(*scanned_at, now),
                if *complete { "" } else { " (incomplete)" }
            ),
            DataOrigin::Live => match &self.session {
                Some(s) if s.finished.is_none() => "Checking now…".into(),
                Some(s) => format!("Last checked {}", timefmt::relative(s.started_at, now)),
                None => "Checked".into(),
            },
            DataOrigin::Fixture(n) => format!("Fixture data: {n} synthetic rows"),
        };
        let dark = theme.is_dark();
        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("UpdateDeck"))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(last)),
            )
            .child(
                Button::new("sources")
                    .ghost()
                    .icon(IconName::Info)
                    .label("Sources")
                    .tooltip("Source status and coverage matrix (⌘/Ctrl+I)")
                    .on_click(cx.listener(|this, _, window, cx| this.open_sources_dialog(window, cx))),
            )
            .child(
                Button::new("settings")
                    .ghost()
                    .icon(IconName::Settings)
                    .tooltip("Online checks and other settings (⌘/Ctrl+,)")
                    .accessibility_label("Settings")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings_dialog(window, cx))),
            )
            .child(
                Button::new("theme")
                    .ghost()
                    .icon(if dark { IconName::Sun } else { IconName::Moon })
                    .tooltip(if dark {
                        "Switch to light theme"
                    } else {
                        "Switch to dark theme"
                    })
                    .accessibility_label(if dark {
                        "Switch to light theme"
                    } else {
                        "Switch to dark theme"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_theme(window, cx))),
            )
            .when(scanning, |el| {
                el.child(
                    Button::new("cancel")
                        .outline()
                        .label("Cancel")
                        .tooltip("Stop checking (⌘/Ctrl+.)")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_scan(cx))),
                )
            })
            .child(
                Button::new("check-now")
                    .primary()
                    .icon(IconName::RefreshCw)
                    .label(if scanning { "Checking…" } else { "Check now" })
                    .loading(scanning)
                    .disabled(scanning)
                    .tooltip("Scan this computer for updates (⌘/Ctrl+R)")
                    .on_click(cx.listener(|this, _, window, cx| this.start_scan(window, cx))),
            )
    }

    fn render_sources_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut chips: Vec<AnyElement> = Vec::new();
        let mk = |ix: usize, label: String, tooltip: String, icon: Option<IconName>, loading: bool, cx: &mut Context<Self>| {
            Button::new(("source", ix))
                .small()
                .outline()
                .when_some(icon, |b, i| b.icon(i))
                .loading(loading)
                .label(label)
                .tooltip(tooltip)
                .on_click(cx.listener(|this, _, window, cx| this.open_sources_dialog(window, cx)))
                .into_any_element()
        };
        // Sources that don't apply here (tool not installed) share one chip.
        let mut not_here: Vec<String> = Vec::new();
        let is_not_here =
            |sum: &SourceSummary| matches!(&sum.status, SourceStatus::Unavailable { reason } if !reason.contains("Settings"));
        if let Some(session) = &self.session {
            for (ix, (s, st)) in session.sources.iter().enumerate() {
                let (label, tip, icon, loading) = match st {
                    SourceState::Waiting => (format!("{}: waiting", s.label()), "Not started yet".to_string(), None, false),
                    SourceState::Running { step } => (format!("{}: checking", s.label()), step.clone(), None, true),
                    SourceState::Done(sum) if is_not_here(sum) => {
                        not_here.push(format!("{}: {}", s.label(), sum.status.describe()));
                        continue;
                    }
                    SourceState::Done(sum) => done_chip(sum),
                };
                chips.push(mk(ix, label, tip, icon, loading, cx));
            }
        } else {
            for (ix, sum) in self.sources.iter().enumerate() {
                if is_not_here(sum) {
                    not_here.push(format!("{}: {}", sum.source.label(), sum.status.describe()));
                    continue;
                }
                let (label, tip, icon, loading) = done_chip(sum);
                chips.push(mk(ix, label, tip, icon, loading, cx));
            }
        }
        if !not_here.is_empty() {
            let n = not_here.len();
            chips.push(mk(
                999,
                format!("{n} not used on this computer"),
                not_here.join("\n"),
                Some(IconName::Ban),
                false,
                cx,
            ));
        }
        if chips.is_empty() && self.session.is_none() && self.sources.is_empty() && self.total() == 0 {
            chips.push(
                div()
                    .text_sm()
                    .child("No update source is available for this operating system yet.")
                    .into_any_element(),
            );
        }
        h_flex().px_4().py_2().gap_2().flex_wrap().children(chips)
    }

    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (text, warn) = match &self.origin {
            DataOrigin::Fixture(n) => (
                format!("Fixture data: {n} synthetic rows for testing. This is not a scan of your computer."),
                true,
            ),
            DataOrigin::Cached { scanned_at, .. } if !self.scanning() => (
                format!(
                    "Showing results from your last check ({}). Press Check now for fresh results.",
                    timefmt::relative(*scanned_at, now_unix())
                ),
                false,
            ),
            DataOrigin::Cached { .. } => ("Showing your last results while checking again…".into(), false),
            DataOrigin::Empty if self.scanning() => (
                "Checking this computer for the first time. Results appear as each source finishes.".into(),
                false,
            ),
            _ => return None,
        };
        Some(
            div()
                .mx_4()
                .mb_2()
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .bg(if warn {
                    theme.warning.opacity(0.15)
                } else {
                    theme.info.opacity(0.12)
                })
                .border_1()
                .border_color(if warn { theme.warning } else { theme.info })
                .child(text)
                .into_any_element(),
        )
    }

    fn render_summary(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let [sec, other, ok, cant] = self.counts();
        let mut parts = Vec::new();
        if sec > 0 {
            parts.push(format!("{sec} security update{}", if sec == 1 { "" } else { "s" }));
        }
        if other > 0 {
            parts.push(format!("{other} other update{}", if other == 1 { "" } else { "s" }));
        }
        let headline = if self.total() == 0 {
            match self.area {
                Area::Apps => "No apps found yet.".to_string(),
                Area::Developer => "No developer packages found yet.".to_string(),
            }
        } else if parts.is_empty() {
            "No updates found.".to_string()
        } else {
            format!("{} available.", parts.join(" and "))
        };
        let detail = format!("{ok} confirmed up to date · {cant} couldn't be checked (see why in the details)");
        v_flex()
            .px_4()
            .pb_2()
            .child(div().text_base().font_weight(FontWeight::MEDIUM).child(headline))
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(detail))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = Filter::TABS.iter().position(|f| *f == self.filter).unwrap_or(4);
        let tabs = Filter::TABS.iter().map(|f| {
            let n = match f {
                Filter::Group(g) => self.counts()[*g as usize],
                Filter::All => self.total(),
            };
            Tab::new().label(format!("{} ({n})", f.label(self.area)))
        });
        TabBar::new("groups")
            .underline()
            .px_4()
            .selected_index(selected)
            .children(tabs)
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.user_picked_tab = true;
                this.set_filter(Filter::TABS[*ix], cx);
            }))
    }

    /// Apps | Developer switch, with the number of updates in each.
    fn render_area_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = Area::ALL.iter().map(|a| {
            let c = self.area_counts[*a as usize];
            let updates = c[0] + c[1];
            let total = self.area_totals[*a as usize];
            let label = if updates > 0 {
                format!("{} · {total} · {updates} to update", a.label())
            } else {
                format!("{} · {total}", a.label())
            };
            Tab::new().label(label)
        });
        h_flex().px_4().pb_2().child(
            TabBar::new("areas")
                .segmented()
                .selected_index(self.area as usize)
                .children(tabs)
                .on_click(cx.listener(|this, ix: &usize, _, cx| this.set_area(Area::ALL[*ix], cx))),
        )
    }

    /// One-time notice about online checks.
    fn render_online_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.settings.online_notice_seen {
            return None;
        }
        let theme = cx.theme();
        Some(
            h_flex()
                .mx_4()
                .mb_2()
                .px_3()
                .py_2()
                .gap_3()
                .rounded_md()
                .text_sm()
                .bg(theme.info.opacity(0.12))
                .border_1()
                .border_color(theme.info)
                .child(div().flex_1().child(
                    "UpdateDeck also checks online now: the update feeds your apps declare, App Store listings, and developer package registries (npm, PyPI, crates.io, Rust). Each request asks only for version information from the place that publishes that app or package. Nothing is ever downloaded or installed.",
                ))
                .child(
                    Button::new("notice-settings")
                        .small()
                        .outline()
                        .label("Settings…")
                        .on_click(cx.listener(|this, _, window, cx| this.open_settings_dialog(window, cx))),
                )
                .child(
                    Button::new("notice-ok")
                        .small()
                        .primary()
                        .label("Got it")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings.online_notice_seen = true;
                            this.save_settings(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        // Opening Settings counts as having seen the notice.
        if !self.settings.online_notice_seen {
            self.settings.online_notice_seen = true;
            self.save_settings(cx);
        }
        window.open_dialog(cx, move |dialog, _, cx| {
            let current = me.read(cx).settings.online;
            let muted = cx.theme().muted_foreground;
            type Setter = fn(&mut settings::OnlineChecks, bool);
            let row = |id: &'static str, label: &'static str, desc: &'static str, on: bool, set: Setter| {
                let me = me.clone();
                v_flex()
                    .gap_1()
                    .child(
                        Switch::new(id)
                            .checked(on)
                            .label(label)
                            .on_click(move |v: &bool, _, cx| {
                                let v = *v;
                                me.update(cx, |this, cx| {
                                    set(&mut this.settings.online, v);
                                    this.save_settings(cx);
                                });
                            }),
                    )
                    .child(div().pl(px(44.)).text_sm().text_color(muted).child(desc))
            };
            let body = v_flex()
                .gap_4()
                .child(div().text_sm().child(
                    "UpdateDeck is read-only: it never downloads or installs anything. These checks only ask for version information. Turn one off and the apps it covers show as \"Couldn't check\" with the reason.",
                ))
                .child(row(
                    "set-feeds",
                    "App update feeds",
                    "Reads the update feed an app declares itself (Sparkle appcasts, Electron update files on GitHub or the vendor's server), the same feed the app's own updater uses.",
                    current.app_feeds,
                    |o, v| o.app_feeds = v,
                ))
                .child(row(
                    "set-store",
                    "Mac App Store",
                    "Looks up the current App Store version of apps installed from the App Store (Apple's public lookup, by app identifier).",
                    current.app_store,
                    |o, v| o.app_store = v,
                ))
                .child(row(
                    "set-dev",
                    "Developer packages",
                    "Asks npm, pnpm, PyPI, crates.io and the Rust release servers for the newest versions of your global packages and toolchains. npm and pnpm use your own registry settings.",
                    current.dev_registries,
                    |o, v| o.dev_registries = v,
                ))
                .child(div().text_sm().text_color(muted).child("Changes apply the next time you check."));
            dialog.title("Settings").w(px(560.)).child(body)
        });
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let os_update: Option<(&str, &str)> = if cfg!(target_os = "macos") {
            Some((
                "Open Software Update",
                "x-apple.systempreferences:com.apple.Software-Update-Settings.extension",
            ))
        } else if cfg!(windows) {
            Some(("Open Windows Update", "ms-settings:windowsupdate"))
        } else {
            None
        };
        h_flex()
            .px_4()
            .py_2()
            .gap_3()
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().child(
                "Read-only: UpdateDeck never installs or changes anything. Operating-system and firmware updates are handled by your OS updater.",
            ))
            .when_some(os_update, |el, (label, url)| {
                el.child(Button::new("os-update").xsmall().ghost().icon(IconName::ExternalLink).label(label).on_click(move |_, _, cx| cx.open_url(url)))
            })
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_theme = true;
        let mode = if cx.theme().is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Theme::change(mode, Some(window), cx);
        cx.notify();
    }

    fn cycle_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = Filter::TABS.len() as isize;
        let cur = Filter::TABS.iter().position(|f| *f == self.filter).unwrap_or(0) as isize;
        self.user_picked_tab = true;
        self.set_filter(Filter::TABS[((cur + delta).rem_euclid(n)) as usize], cx);
    }
}

fn summary_line(sum: &SourceSummary) -> (String, String, Vec<String>) {
    let status = match &sum.status {
        SourceStatus::Ok => format!("Finished in {:.1} s · {} items", sum.duration_ms as f64 / 1000.0, sum.items),
        other => other.describe(),
    };
    (sum.source.label().to_string(), status, sum.notes.clone())
}

fn done_chip(sum: &SourceSummary) -> (String, String, Option<IconName>, bool) {
    let secs = sum.duration_ms as f64 / 1000.0;
    match &sum.status {
        SourceStatus::Ok => (
            format!("{}: done · {} items · {secs:.1} s", sum.source.label(), sum.items),
            sum.notes.join("\n"),
            Some(IconName::CircleCheck),
            false,
        ),
        SourceStatus::Unavailable { reason } => (
            format!("{}: not available", sum.source.label()),
            reason.clone(),
            Some(IconName::Ban),
            false,
        ),
        SourceStatus::Failed { reason } => (
            format!("{}: failed", sum.source.label()),
            reason.clone(),
            Some(IconName::CircleX),
            false,
        ),
        SourceStatus::TimedOut { after_secs } => (
            format!("{}: timed out", sum.source.label()),
            format!("No answer within {after_secs} s; results from this source are missing."),
            Some(IconName::TriangleAlert),
            false,
        ),
        SourceStatus::Cancelled => (
            format!("{}: cancelled", sum.source.label()),
            "You cancelled the check.".into(),
            Some(IconName::CircleX),
            false,
        ),
    }
}

impl Focusable for Dashboard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.metrics.first_render.is_none() {
            self.metrics.first_render = Some(self.metrics.since_start());
            if self.metrics.enabled {
                eprintln!(
                    "[updatedeck] first render after {:?} ({} rows)",
                    self.metrics.first_render.unwrap(),
                    self.area_totals.iter().sum::<usize>()
                );
            }
        }
        if self.screenshots_pending {
            self.screenshots_pending = false;
            cx.on_next_frame(window, |this, window, cx| this.run_screenshots(window, cx));
        }
        let theme = cx.theme();
        let details = match &self.selected {
            Some(row) => details::render_details(row, now_unix(), cx),
            None => details::render_placeholder(cx),
        };
        let visible = self.table.read(cx).delegate().visible_len();

        v_flex()
            .id("dashboard")
            .key_context("Dashboard")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CheckNow, window, cx| this.start_scan(window, cx)))
            .on_action(cx.listener(|this, _: &CancelScan, _, cx| this.cancel_scan(cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| this.search.read(cx).focus_handle(cx).focus(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| this.toggle_theme(window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_tab(1, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| this.cycle_tab(-1, cx)))
            .on_action(cx.listener(|this, _: &ShowSources, window, cx| this.open_sources_dialog(window, cx)))
            .on_action(cx.listener(|this, _: &ShowApps, _, cx| this.set_area(Area::Apps, cx)))
            .on_action(cx.listener(|this, _: &ShowDeveloper, _, cx| this.set_area(Area::Developer, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings_dialog(window, cx)))
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.render_header(cx))
            .child(self.render_sources_strip(cx))
            .children(self.render_online_notice(cx))
            .children(self.render_banner(cx))
            .child(self.render_area_switch(cx))
            .child(self.render_summary(cx))
            .child(self.render_tabs(cx))
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .child(
                        div().w(px(360.)).child(
                            Input::new(&self.search)
                                .small()
                                .cleanable(true)
                                .prefix(IconName::Search)
                                .aria_label("Search apps"),
                        ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{visible} shown")),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("main-split")
                        .child(
                            div()
                                .size_full()
                                .pl_4()
                                .pb_2()
                                .child(
                                    DataTable::new(&self.table)
                                        .stripe(true)
                                        .bordered(true)
                                        .accessibility_label("Apps"),
                                )
                                .into_any_element(),
                        )
                        .child(
                            resizable_panel()
                                .size(px(380.))
                                .child(div().id("details").size_full().overflow_y_scrollbar().child(details)),
                        ),
                ),
            )
            .child(self.render_footer(cx))
    }
}
