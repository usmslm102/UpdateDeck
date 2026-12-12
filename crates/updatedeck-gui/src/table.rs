//! The app table: one virtualized, sortable DataTable over the dashboard rows.
//!
//! The delegate keeps every row (`all`) and the indices currently visible
//! (`visible`, after the group tab, search and sort). Selection is reconciled
//! by row key, never by display index, when rows change.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, h_flex,
    table::{Column, ColumnSort, TableDelegate, TableSelection, TableState},
    tag::Tag,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use updatedeck_core::model::{AppRow, Area, Group, RowStatus};

/// Which rows a tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Group(Group),
    All,
}

impl Filter {
    pub const TABS: [Filter; 5] = [
        Filter::Group(Group::Security),
        Filter::Group(Group::Other),
        Filter::Group(Group::UpToDate),
        Filter::Group(Group::CouldntCheck),
        Filter::All,
    ];
    pub fn label(self, area: Area) -> &'static str {
        match (self, area) {
            (Filter::Group(g), _) => g.label(),
            (Filter::All, Area::Apps) => "All apps",
            (Filter::All, Area::Developer) => "All packages",
        }
    }
    fn admits(self, row: &AppRow) -> bool {
        match self {
            Filter::All => true,
            Filter::Group(g) => row.group() == g,
        }
    }
}

const COLUMNS: [(&str, &str, f32); 6] = [
    ("name", "App", 230.),
    ("status", "Status", 160.),
    ("installed", "Installed", 115.),
    ("available", "Available", 115.),
    ("source", "Source", 120.),
    ("action", "Next step", 340.),
];

pub struct AppTable {
    all: Arc<Vec<AppRow>>,
    visible: Vec<usize>,
    /// Apps or developer packages; the table shows one area at a time.
    area: Area,
    filter: Filter,
    query: String,
    sort: Option<(usize, ColumnSort)>,
    columns: Vec<Column>,
    /// Lowercased names, parallel to `all` (sorting and search without allocating).
    names_lc: Vec<String>,
    /// Time spent in the last filter+sort pass, and how many passes ran
    /// (for the smoke test).
    pub last_refilter: Duration,
    pub rebuilds: u64,
}

impl AppTable {
    pub fn new() -> Self {
        let columns = COLUMNS
            .iter()
            .enumerate()
            .map(|(i, (key, name, w))| {
                let c = Column::new(*key, *name).width(px(*w)).min_width(px(80.));
                let c = if i == 0 { c.fixed_left() } else { c };
                if *key == "action" { c } else { c.sortable() }
            })
            .collect();
        Self {
            all: Arc::new(Vec::new()),
            visible: Vec::new(),
            area: Area::Apps,
            filter: Filter::All,
            query: String::new(),
            sort: None,
            columns,
            names_lc: Vec::new(),
            last_refilter: Duration::ZERO,
            rebuilds: 0,
        }
    }

    pub fn rows(&self) -> &Arc<Vec<AppRow>> {
        &self.all
    }
    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }
    pub fn row_at(&self, display_ix: usize) -> Option<&AppRow> {
        self.visible.get(display_ix).and_then(|&i| self.all.get(i))
    }
    pub fn position_of(&self, key: &str) -> Option<usize> {
        self.visible.iter().position(|&i| self.all[i].key == key)
    }

    fn rebuild(&mut self) {
        let t0 = Instant::now();
        let q = self.query.trim().to_lowercase();
        let terms: Vec<&str> = q.split_whitespace().collect();
        self.visible = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, r)| r.area == self.area && self.filter.admits(r))
            .filter(|(i, r)| terms.is_empty() || terms.iter().all(|t| self.names_lc[*i].contains(t) || haystack_contains(r, t)))
            .map(|(i, _)| i)
            .collect();
        if let Some((col, dir)) = self.sort
            && dir != ColumnSort::Default
        {
            let key = COLUMNS[col].0;
            let all = &self.all;
            let names = &self.names_lc;
            self.visible.sort_by(|&a, &b| {
                let o = compare_by(key, &all[a], &all[b]).then_with(|| names[a].cmp(&names[b]));
                if dir == ColumnSort::Descending { o.reverse() } else { o }
            });
        }
        self.last_refilter = t0.elapsed();
        self.rebuilds += 1;
    }

    /// Apply a change to rows/filter/query/sort and keep the selection on the
    /// same app (by key) if it is still visible.
    pub fn update(table: &mut TableState<Self>, change: impl FnOnce(&mut Self), cx: &mut Context<TableState<Self>>) {
        let selected_key = match table.selection() {
            TableSelection::Row(r) | TableSelection::Cell(r, _) => table.delegate().row_at(r).map(|row| row.key.clone()),
            _ => None,
        };
        let d = table.delegate_mut();
        change(d);
        d.rebuild();
        match selected_key.and_then(|k| table.delegate().position_of(&k)) {
            Some(new_ix) => {
                if table.selected_row() != Some(new_ix) {
                    table.set_selected_row(new_ix, cx);
                }
            }
            None => {
                if table.selection() != TableSelection::None {
                    table.clear_selection(cx);
                }
            }
        }
        cx.notify();
    }

    pub fn set_rows(&mut self, rows: Arc<Vec<AppRow>>) {
        self.names_lc = rows.iter().map(|r| r.name.to_lowercase()).collect();
        self.all = rows;
    }
    pub fn set_filter(&mut self, f: Filter) {
        self.filter = f;
    }
    pub fn set_area(&mut self, a: Area) {
        self.area = a;
    }
    pub fn set_query(&mut self, q: String) {
        self.query = q;
    }
    pub fn set_sort(&mut self, col: usize, sort: ColumnSort) {
        self.sort = Some((col, sort));
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize) -> String {
        let Some(r) = self.row_at(row_ix) else { return String::new() };
        match COLUMNS[col_ix].0 {
            "name" => r.name.clone(),
            "status" => r.status.label().to_string(),
            "installed" => r.installed_version.clone().unwrap_or_else(|| "Unknown".into()),
            "available" => r.available_version.clone().unwrap_or_else(|| "—".into()),
            "source" => r.source.map(|s| s.label().to_string()).unwrap_or_else(|| "None".into()),
            "action" => r.action.label.clone(),
            _ => String::new(),
        }
    }
}

fn haystack_contains(r: &AppRow, term: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(term);
    has(&r.name)
        || r.source_package_id.as_deref().is_some_and(has)
        || r.publisher.as_deref().is_some_and(has)
        || r.source.is_some_and(|s| has(s.label()))
        || has(r.status.label())
}

fn status_rank(s: &RowStatus) -> u8 {
    match s {
        RowStatus::SecurityUpdate => 0,
        RowStatus::UpdateAvailable => 1,
        RowStatus::Checking => 2,
        RowStatus::CouldntCheck { .. } => 3,
        RowStatus::UpToDate => 4,
    }
}

fn compare_by(key: &str, a: &AppRow, b: &AppRow) -> Ordering {
    let opt = |x: &Option<String>, y: &Option<String>| match (x, y) {
        (Some(x), Some(y)) => updatedeck_core::version::compare(Default::default(), x, y).unwrap_or_else(|| x.cmp(y)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    match key {
        "status" => status_rank(&a.status).cmp(&status_rank(&b.status)),
        "installed" => opt(&a.installed_version, &b.installed_version),
        "available" => opt(&a.available_version, &b.available_version),
        "source" => a
            .source
            .map(|s| s.label())
            .unwrap_or("~")
            .cmp(b.source.map(|s| s.label()).unwrap_or("~")),
        // "name" and anything else: the caller's lowercase-name tie-break.
        _ => Ordering::Equal,
    }
}

/// A status label that never relies on color alone: a symbol plus text, in
/// the theme's foreground color (readable in light and dark) on a tint.
pub fn status_tag(status: &RowStatus, cx: &App) -> Tag {
    let t = cx.theme();
    let color = match status {
        RowStatus::SecurityUpdate => t.danger,
        RowStatus::UpdateAvailable => t.warning,
        RowStatus::UpToDate => t.success,
        RowStatus::CouldntCheck { .. } => t.muted_foreground,
        RowStatus::Checking => t.info,
    };
    let text = match status {
        RowStatus::SecurityUpdate => "⚠ Security update",
        RowStatus::UpdateAvailable => "↑ Update available",
        RowStatus::UpToDate => "✓ Up to date",
        RowStatus::CouldntCheck { .. } => "? Couldn't check",
        RowStatus::Checking => "… Checking",
    };
    Tag::custom(color.opacity(0.18), t.foreground, color.opacity(0.7))
        .small()
        .child(text)
}

impl TableDelegate for AppTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.visible.len()
    }
    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.sort = Some((col_ix, sort));
        self.rebuild();
        cx.notify();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(r) = self.row_at(row_ix) else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        match COLUMNS[col_ix].0 {
            "status" => status_tag(&r.status, cx).into_any_element(),
            "name" => h_flex()
                .gap_2()
                .overflow_hidden()
                .child(div().truncate().child(r.name.clone()))
                .when(!r.kind.is_empty(), |el| {
                    el.child(div().text_xs().text_color(muted).child(r.kind.clone()))
                })
                .into_any_element(),
            "available" => {
                let text = self.cell_text(row_ix, col_ix);
                let newer = matches!(r.status, RowStatus::SecurityUpdate | RowStatus::UpdateAvailable);
                div()
                    .truncate()
                    .when(newer, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .when(!newer, |d| d.text_color(muted))
                    .child(text)
                    .into_any_element()
            }
            "source" if r.source.is_none() => div().text_color(muted).child("No update source").into_any_element(),
            _ => div().truncate().child(self.cell_text(row_ix, col_ix)).into_any_element(),
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.cell_text(row_ix, col_ix).into())
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let msg = if !self.query.trim().is_empty() {
            "No apps match your search."
        } else if self.all.is_empty() {
            "No results yet. Press “Check now” to scan this computer."
        } else {
            match self.filter {
                Filter::Group(Group::Security) => "No security updates found.",
                Filter::Group(Group::Other) => "No other updates found.",
                Filter::Group(Group::UpToDate) => "Nothing confirmed up to date yet.",
                Filter::Group(Group::CouldntCheck) => "Every app was checked.",
                Filter::All => "No apps found.",
            }
        };
        h_flex()
            .size_full()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` exports GPUI's `test` attribute; use the standard one.
    use core::prelude::v1::test;
    use updatedeck_core::fixture;

    #[test]
    fn filter_search_and_sort_on_5000_rows() {
        let mut t = AppTable::new();
        t.set_rows(Arc::new(fixture::rows(5000, 1)));
        t.rebuild();
        assert_eq!(t.visible_len(), 5000);
        t.set_filter(Filter::Group(Group::Security));
        t.rebuild();
        assert!(t.visible_len() > 0 && t.visible_len() < 5000);
        assert!((0..t.visible_len()).all(|i| t.row_at(i).unwrap().status == RowStatus::SecurityUpdate));
        t.set_filter(Filter::All);
        t.set_query("atlas studio".into());
        t.rebuild();
        assert!((0..t.visible_len()).all(|i| {
            let n = t.row_at(i).unwrap().name.to_lowercase();
            n.contains("atlas") && n.contains("studio")
        }));
        t.set_query(String::new());
        t.set_sort(0, ColumnSort::Descending);
        t.rebuild();
        let names: Vec<String> = (0..t.visible_len())
            .map(|i| t.row_at(i).unwrap().name.to_lowercase())
            .collect();
        assert!(names.windows(2).all(|w| w[0] >= w[1]));
        assert!(
            t.last_refilter < Duration::from_millis(200),
            "filter+sort took {:?}",
            t.last_refilter
        );
    }
}
