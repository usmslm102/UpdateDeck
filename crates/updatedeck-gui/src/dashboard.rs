//! The one dashboard: Check now, last scan time, per-source progress, four
//! groups as tabs, a searchable sortable table and a details panel.

use std::path::PathBuf;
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
use updatedeck_sources::self_update::{self, AppUpdate};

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

/// An app bundle that can be linked to a GitHub repository.
#[derive(Clone)]
struct GithubTarget {
    bundle_id: String,
    path: PathBuf,
    name: String,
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
    /// Settings couldn't be read or saved: shown until a save succeeds.
    settings_problem: Option<String>,
    /// A newer UpdateDeck release, once the check has found one.
    app_update: Option<AppUpdate>,
    /// Whether this launch may look for a newer UpdateDeck (never for
    /// fixture, smoke-test or screenshot runs), and whether it already did.
    app_update_allowed: bool,
    app_update_checked: bool,
    selected: Option<AppRow>,
    /// The selected app's bundle, for linking it to GitHub (by row key).
    github_target: Option<(String, Option<GithubTarget>)>,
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
        let (settings, settings_problem) = match &settings_path {
            Some(p) => settings::load(p),
            None if opts.fixture_rows.is_some() || opts.smoke_test => (
                Settings {
                    online_notice_seen: true,
                    ..Default::default()
                },
                None,
            ),
            // No data folder could be found: choices can't be kept, so
            // nothing goes online unless the person turns it on now.
            None => (
                settings::fail_closed(),
                Some("UpdateDeck couldn't find a folder to keep its settings in.".to_string()),
            ),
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
            settings_problem: settings_problem.map(|p| format!("{p} Online checks are off until you change Settings.")),
            app_update: None,
            app_update_allowed: opts.fixture_rows.is_none() && !opts.smoke_test && opts.screenshots.is_none(),
            app_update_checked: false,
            selected: None,
            github_target: None,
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
        this.check_app_update(cx);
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
            let table = self.table.read(cx);
            let rows = table.delegate().rows();
            // The key names the deciding source, which can change between
            // scans (e.g. after linking an app to GitHub); the install
            // location doesn't.
            let fresh = rows.iter().find(|r| r.key == sel.key).or_else(|| {
                sel.location
                    .as_ref()
                    .and_then(|l| rows.iter().find(|r| r.location.as_ref() == Some(l)))
            });
            self.selected = fresh.cloned();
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

    /// Saved right away, in order: the file is a few hundred bytes, and a
    /// background save could finish after a later one and undo it.
    fn save_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = &self.settings_path {
            self.settings_problem = settings::save(path, &self.settings).err().map(|e| {
                format!(
                    "Couldn't save settings to {} ({e}). Your changes last until UpdateDeck quits.",
                    path.display()
                )
            });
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
        // Turned on in Settings since launch: look now, once.
        self.check_app_update(cx);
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

    /// Once per launch, when allowed and turned on: is a newer UpdateDeck
    /// out? A failed check is only logged; it never gets in the way.
    fn check_app_update(&mut self, cx: &mut Context<Self>) {
        if self.app_update_checked || !self.app_update_allowed || !self.settings.online.app_updates {
            return;
        }
        self.app_update_checked = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { self_update::check(self_update::CURRENT) })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(found) => {
                    this.app_update = found;
                    cx.notify();
                }
                Err(e) => eprintln!("[updatedeck] update check: {e}"),
            });
        })
        .detach();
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
                let frame_wait = Instant::now();
                let frame = loop {
                    if let Ok(d) = rx.try_recv() {
                        break Some(d);
                    }
                    if frame_wait.elapsed() >= Duration::from_secs(5) {
                        break None;
                    }
                    cx.background_executor().timer(Duration::from_millis(1)).await;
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
                // Only on a real scan: fixture rows aren't app bundles.
                (
                    "08-github-link",
                    Box::new(move |d, w, cx| {
                        w.close_all_dialogs(cx);
                        d.user_picked_tab = true;
                        d.set_filter(Filter::Group(Group::CouldntCheck), cx);
                        select_first(d, w, cx);
                        if let Some(t) = d.github_target() {
                            let s = updatedeck_sources::github::suggest_repos(&t.path);
                            d.show_github_dialog(t, s, w, cx);
                        }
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
                if name == "08-github-link"
                    && this
                        .update(cx, |d, _| d.github_target.as_ref().and_then(|(_, t)| t.as_ref()).is_none())
                        .unwrap_or(true)
                {
                    continue;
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

    /// One line of status for the header, plus the sources that had a
    /// problem (failed or timed out), if any.
    fn status_line(&self) -> (String, Vec<String>) {
        let now = now_unix();
        let mut problems = Vec::new();
        let mut note = |sum: &SourceSummary| {
            if matches!(sum.status, SourceStatus::Failed { .. } | SourceStatus::TimedOut { .. }) {
                problems.push(format!("{}: {}", sum.source.label(), sum.status.describe()));
            }
        };
        let text = match &self.session {
            Some(s) => {
                for st in s.sources.values() {
                    if let SourceState::Done(sum) = st {
                        note(sum);
                    }
                }
                if s.finished.is_none() {
                    let done = s.sources.iter().filter(|(_, st)| matches!(st, SourceState::Done(_))).count();
                    format!("Checking… {done} of {} sources done", s.sources.len())
                } else {
                    format!("Checked {}", timefmt::relative(s.started_at, now))
                }
            }
            None => {
                for sum in &self.sources {
                    note(sum);
                }
                match &self.origin {
                    DataOrigin::Empty => "Not checked yet".to_string(),
                    DataOrigin::Cached { scanned_at, complete } => format!(
                        "Last checked {}{}",
                        timefmt::relative(*scanned_at, now),
                        if *complete { "" } else { " (incomplete)" }
                    ),
                    DataOrigin::Live => "Checked".into(),
                    DataOrigin::Fixture(n) => format!("Fixture data · {n} synthetic rows"),
                }
            }
        };
        (text, problems)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let areas = self.render_area_switch(cx);
        let theme = cx.theme();
        let scanning = self.scanning();
        let dark = theme.is_dark();
        let (status, problems) = self.status_line();
        h_flex()
            .px_4()
            .py_2()
            .gap_4()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("UpdateDeck"))
            .child(areas)
            .child(
                h_flex()
                    .flex_1()
                    .justify_end()
                    .gap_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(status)
                    .when(!problems.is_empty(), |el| {
                        let n = problems.len();
                        el.child(
                            Button::new("problems")
                                .xsmall()
                                .ghost()
                                .icon(IconName::TriangleAlert)
                                .label(if n == 1 {
                                    "1 source had a problem".to_string()
                                } else {
                                    format!("{n} sources had a problem")
                                })
                                .tooltip(problems.join("\n"))
                                .on_click(cx.listener(|this, _, window, cx| this.open_sources_dialog(window, cx))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("sources")
                            .ghost()
                            .icon(IconName::Info)
                            .tooltip("Sources: what was checked, and the coverage matrix (⌘/Ctrl+I)")
                            .accessibility_label("Sources")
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
                    ),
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

    /// A one-line strip under the header. Only for things the header can't
    /// say: fixture data, the one-time online notice, an empty platform.
    fn render_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let strip = |warn: bool| {
            h_flex()
                .mx_4()
                .mt_2()
                .px_3()
                .py_1p5()
                .gap_3()
                .rounded_md()
                .text_sm()
                .bg(if warn {
                    theme.warning.opacity(0.15)
                } else {
                    theme.info.opacity(0.10)
                })
                .border_1()
                .border_color(if warn { theme.warning } else { theme.info.opacity(0.6) })
        };
        if let DataOrigin::Fixture(n) = &self.origin {
            return Some(
                strip(true)
                    .child(format!(
                        "Fixture data: {n} synthetic rows for testing. This is not a scan of your computer."
                    ))
                    .into_any_element(),
            );
        }
        if self.session.is_none() && self.sources.is_empty() && self.total() == 0 && !matches!(self.origin, DataOrigin::Empty) {
            return Some(
                strip(false)
                    .child("No update source is available for this operating system yet.")
                    .into_any_element(),
            );
        }
        if let Some(problem) = &self.settings_problem {
            return Some(
                strip(true)
                    .child(div().flex_1().child(problem.clone()))
                    .child(
                        Button::new("problem-settings")
                            .xsmall()
                            .ghost()
                            .label("Settings…")
                            .on_click(cx.listener(|this, _, window, cx| this.open_settings_dialog(window, cx))),
                    )
                    .into_any_element(),
            );
        }
        if let Some(update) = &self.app_update
            && self.settings.skipped_app_update.as_deref() != Some(update.version.as_str())
        {
            let link = Link::new("UpdateDeck release", update.url.clone());
            let version = update.version.clone();
            return Some(
                strip(false)
                    .child(div().flex_1().child(format!(
                        "UpdateDeck {} is available. You have {}.",
                        update.version,
                        self_update::CURRENT
                    )))
                    .when(link.is_safe_to_open(), |el| {
                        let url = link.url.clone();
                        el.child(
                            Button::new("app-update-open")
                                .xsmall()
                                .outline()
                                .icon(IconName::ExternalLink)
                                .label("Download")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .child(
                        Button::new("app-update-later")
                            .xsmall()
                            .ghost()
                            .label("Later")
                            .tooltip("Hide this until a newer version is out")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings.skipped_app_update = Some(version.clone());
                                this.save_settings(cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        if self.settings.online_notice_seen {
            return None;
        }
        Some(
            strip(false)
                .child(div().flex_1().child(
                    "UpdateDeck also checks online for newer versions: app feeds, the App Store, Homebrew's app catalog, package registries and UpdateDeck's own releases. It only asks for version numbers; it never downloads or installs anything.",
                ))
                .child(
                    Button::new("notice-settings")
                        .xsmall()
                        .ghost()
                        .label("Settings…")
                        .on_click(cx.listener(|this, _, window, cx| this.open_settings_dialog(window, cx))),
                )
                .child(
                    Button::new("notice-ok")
                        .xsmall()
                        .outline()
                        .label("Got it")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings.online_notice_seen = true;
                            this.save_settings(cx);
                        })),
                )
                .into_any_element(),
        )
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
    fn render_area_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let tabs: Vec<Tab> = Area::ALL
            .iter()
            .map(|a| {
                let c = self.area_counts[*a as usize];
                let updates = c[0] + c[1];
                let security = c[0] > 0;
                let total = self.area_totals[*a as usize];
                let tab = Tab::new()
                    .label(a.label())
                    .aria_label(format!("{}: {total} items, {updates} with updates", a.label()));
                if updates == 0 {
                    return tab;
                }
                tab.suffix(
                    h_flex()
                        .ml_1p5()
                        .h(px(18.))
                        .min_w(px(18.))
                        .px_1p5()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .text_xs()
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(if security { theme.danger } else { theme.primary })
                        .text_color(if security {
                            theme.danger_foreground
                        } else {
                            theme.primary_foreground
                        })
                        .child(updates.to_string()),
                )
            })
            .collect();
        TabBar::new("areas")
            .segmented()
            .selected_index(self.area as usize)
            .children(tabs)
            .on_click(cx.listener(|this, ix: &usize, _, cx| this.set_area(Area::ALL[*ix], cx)))
            .into_any_element()
    }

    /// The selected row's app bundle, if it is a Mac app that could be
    /// linked to GitHub. Cached per row: it reads the app's Info.plist.
    fn github_target(&mut self) -> Option<GithubTarget> {
        let row = self.selected.as_ref()?;
        if self.github_target.as_ref().map(|(k, _)| k) != Some(&row.key) {
            let target = (|| {
                if !cfg!(target_os = "macos") || row.area != Area::Apps {
                    return None;
                }
                let loc = row.location.as_deref()?;
                if !loc.ends_with(".app") {
                    return None;
                }
                let path = PathBuf::from(loc);
                let info = updatedeck_sources::mac_apps::read_bundle(&path)?;
                if info.mas_receipt {
                    return None;
                }
                Some(GithubTarget {
                    bundle_id: info.bundle_id?.to_lowercase(),
                    path,
                    name: row.name.clone(),
                })
            })();
            self.github_target = Some((row.key.clone(), target));
        }
        self.github_target.as_ref()?.1.clone()
    }

    /// "Link to GitHub" for apps UpdateDeck couldn't check; "linked to …"
    /// with Change / Unlink for apps already linked; the repository for apps
    /// checked through the built-in list, with a way to pick another.
    fn render_github_section(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = self.github_target()?;
        let row = self.selected.as_ref()?;
        let linked = self.settings.github_repos.get(&target.bundle_id).cloned();
        // Checked through UpdateDeck's built-in list (not the person's link).
        let built_in = if linked.is_none() && row.seen_by.iter().any(|(s, _)| *s == SourceId::GitHubReleases) {
            let file = target
                .path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            updatedeck_sources::github::find_known(updatedeck_sources::github::known_apps(), &file, Some(&target.bundle_id))
                .map(|k| k.repo.clone())
        } else {
            None
        };
        if linked.is_none() && built_in.is_none() && !matches!(row.status, RowStatus::CouldntCheck { .. }) {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let title = div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child("GITHUB RELEASES");
        let open = {
            let t = target.clone();
            cx.listener(move |this, _, window, cx| this.open_github_dialog(t.clone(), window, cx))
        };
        let section = match linked {
            Some(repo) => {
                let bid = target.bundle_id.clone();
                v_flex()
                    .gap_1p5()
                    .child(title)
                    .child(div().text_sm().child(format!(
                        "Checked against the newest release of github.com/{repo}."
                    )))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("gh-change").small().outline().label("Change…").on_click(open))
                            .child(Button::new("gh-unlink").small().ghost().label("Unlink").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.settings.github_repos.remove(&bid);
                                    this.save_settings(cx);
                                    this.start_scan(window, cx);
                                },
                            ))),
                    )
            }
            None if built_in.is_some() => v_flex()
                .gap_1p5()
                .child(title)
                .child(div().text_sm().child(format!(
                    "Checked against the newest release of github.com/{}, from UpdateDeck's list of popular apps.",
                    built_in.unwrap_or_default()
                )))
                .child(
                    h_flex().child(
                        Button::new("gh-change")
                            .small()
                            .outline()
                            .label("Use a different repository…")
                            .on_click(open),
                    ),
                ),
            None => v_flex()
                .gap_1p5()
                .child(title)
                .child(div().text_sm().child(
                    "Downloaded this app from GitHub? Link its repository and UpdateDeck will compare it with the newest release.",
                ))
                .child(
                    h_flex().child(
                        Button::new("gh-link")
                            .small()
                            .outline()
                            .icon(IconName::Github)
                            .label("Link a GitHub repository…")
                            .on_click(open),
                    ),
                ),
        };
        Some(section.into_any_element())
    }

    /// Looks for suggestions off the UI thread (it reads the app's
    /// executable, which can be large), then opens the dialog.
    fn open_github_dialog(&mut self, target: GithubTarget, window: &mut Window, cx: &mut Context<Self>) {
        let path = target.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let suggestions = cx
                .background_spawn(async move { updatedeck_sources::github::suggest_repos(&path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.show_github_dialog(target, suggestions, window, cx)
            });
        })
        .detach();
    }

    fn show_github_dialog(
        &mut self,
        target: GithubTarget,
        suggestions: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use updatedeck_sources::github;
        let current = self.settings.github_repos.get(&target.bundle_id).cloned();
        let initial = current.or_else(|| suggestions.first().cloned()).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("owner/repo, or a github.com link"));
        input.update(cx, |s, cx| s.set_value(initial, window, cx));
        let me = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let mut body = v_flex()
                .gap_3()
                .child(div().text_sm().child(format!(
                    "If you downloaded {} from GitHub, link its repository. UpdateDeck then compares the app with the newest published release there. It only asks GitHub which release is newest; nothing is downloaded.",
                    target.name
                )))
                .child(Input::new(&input));
            if suggestions.is_empty() {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("The app doesn't name a GitHub repository itself, so there's no suggestion."),
                );
            } else {
                let mut chips = h_flex().gap_2().flex_wrap();
                for (i, sg) in suggestions.iter().enumerate() {
                    let input = input.clone();
                    let v = sg.clone();
                    chips = chips.child(Button::new(("gh-sugg", i)).small().outline().label(sg.clone()).on_click(
                        move |_, window, cx| {
                            input.update(cx, |s, cx| s.set_value(v.clone(), window, cx));
                        },
                    ));
                }
                body = body
                    .child(div().text_sm().text_color(muted).child(
                        "Named by the app itself (check it's the right one before linking):",
                    ))
                    .child(chips);
            }
            let ok = {
                let input = input.clone();
                let me = me.clone();
                let bid = target.bundle_id.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let text = input.read(cx).value().to_string();
                    match github::parse_repo(&text) {
                        Some(repo) => {
                            window.close_dialog(cx);
                            me.update(cx, |this, cx| {
                                this.settings.github_repos.insert(bid.clone(), repo);
                                this.save_settings(cx);
                                this.start_scan(window, cx);
                            });
                        }
                        None => window.push_notification(
                            "That doesn't look like a GitHub repository. Use owner/repo or a github.com link.",
                            cx,
                        ),
                    }
                }
            };
            let footer = h_flex()
                .gap_2()
                .justify_end()
                .child(Button::new("gh-cancel").ghost().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("gh-ok").primary().label("Link and check").on_click(ok));
            dialog
                .title(format!("Link {} to GitHub", target.name))
                .w(px(540.))
                .child(body)
                .footer(footer)
        });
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
                    "UpdateDeck is read-only: it never downloads or installs anything. These checks only ask for version information. Turn one off and the apps it covers show as \"Couldn't check\" with the reason, unless another source can answer.",
                ))
                .child(row(
                    "set-feeds",
                    "App update feeds",
                    "Reads the update feed an app declares itself (Sparkle appcasts, Electron update files on GitHub or the vendor's server), the same feed the app's own updater uses. Also checks the newest GitHub release of apps you link to a repository, and of popular apps on UpdateDeck's built-in list that have no feed of their own.",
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
                    "set-catalog",
                    "Homebrew's app catalog",
                    "Compares apps against Homebrew's public catalog of about 8,000 Mac apps, whether or not you use Homebrew. An app's own feed, the App Store or the package manager that installed it takes precedence. The catalog is downloaded as one file and matched on this computer; nothing about your apps is sent.",
                    current.app_catalog,
                    |o, v| o.app_catalog = v,
                ))
                .child(row(
                    "set-dev",
                    "Developer packages",
                    "Checks global npm and pnpm packages only when their install records and registry settings point to public npm. Sends those names to npm and public crate names to crates.io. Also checks Rust toolchains.",
                    current.dev_registries,
                    |o, v| o.dev_registries = v,
                ))
                .child(row(
                    "set-names",
                    "Python tools and Bun packages",
                    "Also looks up uv and pipx tools on PyPI and Bun's global packages on the npm registry, by name. These tools can come from a private index UpdateDeck can't always detect, so a private package's name could reach a public registry. Tools UpdateDeck knows came from elsewhere are never sent. Needs Developer packages.",
                    current.package_names,
                    |o, v| o.package_names = v,
                ))
                .child(row(
                    "set-app-updates",
                    "UpdateDeck updates",
                    "Reads UpdateDeck's public releases feed on GitHub once per launch and tells you when a newer UpdateDeck is out. Nothing about your apps is sent, and UpdateDeck never updates itself: you download the new version.",
                    current.app_updates,
                    |o, v| o.app_updates = v,
                ))
                .when(cfg!(windows), |b| {
                    b.child(row(
                        "set-winget",
                        "WinGet",
                        "Runs `winget list`, which refreshes WinGet's package catalogs from the network. Turned off, installed apps are still listed from Windows' own records.",
                        current.winget,
                        |o, v| o.winget = v,
                    ))
                })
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
        let github = self.render_github_section(cx);
        let theme = cx.theme();
        let details = match &self.selected {
            Some(row) => details::render_details(row, now_unix(), github, cx),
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
            .children(self.render_notice(cx))
            .child(
                h_flex()
                    .pr_4()
                    .pt_1()
                    .gap_3()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(self.render_tabs(cx)))
                    .child(
                        div()
                            .pb_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{visible} shown")),
                    )
                    .child(
                        div().w(px(280.)).pb_1().child(
                            Input::new(&self.search)
                                .small()
                                .cleanable(true)
                                .prefix(IconName::Search)
                                .aria_label("Search apps"),
                        ),
                    ),
            )
            .child(div().h_2())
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
