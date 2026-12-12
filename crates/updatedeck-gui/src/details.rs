//! Details panel for the selected app: what to do, why, and how we know.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use updatedeck_core::model::*;
use updatedeck_core::timefmt;

use crate::table::status_tag;

fn section(title: &'static str, cx: &App) -> Div {
    v_flex().gap_1p5().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().muted_foreground)
            .child(title.to_uppercase()),
    )
}

fn kv(label: &'static str, value: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(110.))
                .flex_none()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().text_sm().child(value.into()))
}

/// A button that opens the link, or a disabled one (with the address in
/// its tooltip) when the link isn't a plain HTTPS address. See
/// [`Link::is_safe_to_open`].
fn link_button(id: impl Into<ElementId>, link: &Link) -> Button {
    let url = link.url.clone();
    let b = Button::new(id).small().outline().label(link.label.clone());
    if link.is_safe_to_open() {
        b.icon(IconName::ExternalLink)
            .tooltip(link.url.clone())
            .on_click(move |_, _, cx| cx.open_url(&url))
    } else {
        b.disabled(true).tooltip(format!(
            "Not opened: not an HTTPS address ({})",
            link.url.chars().take(200).collect::<String>()
        ))
    }
}

/// `extra` is shown right after "What to do" (e.g. the GitHub link section).
pub fn render_details(row: &AppRow, now: UnixTime, extra: Option<AnyElement>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;

    let explanation: String = match &row.status {
        RowStatus::SecurityUpdate => {
            "A newer version is available in the channel your system uses for security updates (see why below). Update this first.".into()
        }
        RowStatus::UpdateAvailable => match row.source {
            Some(SourceId::VendorFeeds) => "The app's own update feed offers a newer version.".into(),
            Some(SourceId::MacAppStore) => "The App Store has a newer version.".into(),
            Some(SourceId::HomebrewCatalog) => "Homebrew's app catalog lists a newer version of this app.".into(),
            Some(SourceId::GitHubReleases) => "The app's GitHub repository has a newer release.".into(),
            _ => "A newer version is available from the source that installed it.".into(),
        },
        RowStatus::UpToDate => match row.source {
            Some(SourceId::HomebrewCatalog) => "This is the newest version Homebrew's app catalog lists.".into(),
            Some(SourceId::GitHubReleases) => "This is the newest release in the app's GitHub repository.".into(),
            Some(s) => format!(
                "{} confirmed this is the newest version for your installed channel.",
                s.label()
            ),
            None => row.notes.first().cloned().unwrap_or_else(|| "Nothing to update.".into()),
        },
        RowStatus::CouldntCheck { reason } => reason.clone(),
        RowStatus::Checking => "A source that may know this app is still being checked.".into(),
    };

    // --- What to do
    let action = &row.action;
    let mut todo = section("What to do", cx).child(div().text_base().font_weight(FontWeight::MEDIUM).child(action.label.clone()));
    if let Some(cmd) = &action.command {
        todo = todo.child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("Or run this yourself in a terminal (UpdateDeck never runs it):"),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .bg(theme.muted)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(theme.mono_font_family.clone())
                                .text_sm()
                                .child(cmd.clone()),
                        )
                        .child(Clipboard::new("copy-command").value(cmd.clone()).tooltip("Copy command")),
                ),
        );
    }
    if let Some(link) = &action.url {
        todo = todo.child(h_flex().child(link_button("action-url", link).primary()));
    }

    // --- Versions
    let versions = section("Versions", cx)
        .child(kv(
            "Installed",
            row.installed_version.clone().unwrap_or_else(|| "Unknown".into()),
            cx,
        ))
        .child(kv(
            "Available",
            row.available_version.clone().unwrap_or_else(|| "—".into()),
            cx,
        ))
        .child(kv(
            "Update source",
            row.source
                .map(|s| s.label().to_string())
                .unwrap_or_else(|| "None found".into()),
            cx,
        ))
        .when_some(row.source_package_id.clone(), |el, id| el.child(kv("Package", id, cx)));

    // --- Security
    let security = row.security.as_ref().map(|sec| {
        let mut s = section("Why this is labelled a security update", cx).child(div().text_sm().child(sec.reason.clone()));
        for (i, l) in sec.advisories.iter().enumerate() {
            s = s.child(h_flex().child(link_button(("advisory", i), l)));
        }
        s
    });

    // --- Links (release notes, homepage)
    let links = (!row.links.is_empty()).then(|| {
        let mut s = section("Release notes and links", cx);
        for (i, l) in row.links.iter().enumerate() {
            s = s.child(h_flex().child(link_button(("link", i), l)));
        }
        s
    });

    // --- Scan details
    let mut scan = section("Scan details", cx)
        .child(kv("Evidence", row.evidence.label(), cx))
        .child(kv(
            "Checked",
            format!(
                "{} ({})",
                timefmt::relative(row.checked_at, now),
                timefmt::utc(row.checked_at)
            ),
            cx,
        ));
    let seen: Vec<String> = row.seen_by.iter().map(|(s, id)| format!("{}: {id}", s.label())).collect();
    scan = scan.child(kv("Seen by", seen.join("\n"), cx));
    if let Some(p) = &row.provenance {
        let text = match p {
            Provenance::PackageManager(s) => format!("Installed and tracked by {}", s.label()),
            Provenance::MacAppStoreReceipt => "Mac App Store (receipt in the app)".to_string(),
            Provenance::BuiltInUpdater(how) => format!("App updates itself ({how})"),
            Provenance::LocalPackage => "Installed from a local package file; no repository provides it".to_string(),
        };
        scan = scan.child(kv("Installed from", text, cx));
    } else if row.source.is_some() {
        scan = scan.child(kv(
            "Installed from",
            "Unknown: a catalog match doesn't prove where an app came from",
            cx,
        ));
    }
    if let Some(m) = &row.match_note {
        scan = scan.child(kv("Matching", m.clone(), cx));
    }
    if !row.similar_names.is_empty() {
        scan = scan.child(kv(
            "Similar names",
            format!("Not merged (no shared identifier): {}", row.similar_names.join("; ")),
            cx,
        ));
    }
    if let Some(p) = &row.publisher {
        scan = scan.child(kv("Publisher", p.clone(), cx));
    }
    if let Some(l) = &row.location {
        scan = scan.child(kv("Location", l.clone(), cx));
    }
    for n in &row.notes {
        scan = scan.child(div().text_sm().text_color(muted).child(format!("• {n}")));
    }

    v_flex()
        .gap_5()
        .p_4()
        .child(
            v_flex()
                .gap_2()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(row.name.clone()))
                .child(
                    h_flex()
                        .gap_2()
                        .child(status_tag(&row.status, cx))
                        .when(!row.kind.is_empty(), |el| {
                            el.child(div().text_sm().text_color(muted).child(row.kind.clone()))
                        }),
                )
                .child(div().text_sm().child(explanation)),
        )
        .child(todo)
        .children(extra)
        .children(security)
        .child(versions)
        .children(links)
        .child(scan)
        .into_any_element()
}

pub fn render_placeholder(cx: &App) -> AnyElement {
    v_flex()
        .p_4()
        .gap_2()
        .text_color(cx.theme().muted_foreground)
        .child(div().text_base().font_weight(FontWeight::MEDIUM).child("Select an app"))
        .child(
            div()
                .text_sm()
                .child("Pick a row to see what to do next, why UpdateDeck says so, release notes and scan details."),
        )
        .into_any_element()
}
