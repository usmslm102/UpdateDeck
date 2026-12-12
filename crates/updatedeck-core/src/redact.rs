//! Keeps secrets that can ride along in URLs (a token in a registry URL's
//! user part, a signed query string) out of what UpdateDeck shows and saves.
//! Adapters redact the URLs they quote; [`SourceReport::redact`] runs over
//! every report the engine produces as a second line of defence, so a
//! message from a tool or a network error can't carry a credential into the
//! dashboard or the cache.

use crate::model::{CheckResult, Observation, SourceReport, SourceStatus};

/// `url` without its user part, query and fragment:
/// `https://user:token@host/path?sig=x` → `https://host/path`.
pub fn url(url: &str) -> String {
    let Some(i) = url.find("://") else {
        return url.to_string();
    };
    let (scheme, rest) = (&url[..i + 3], &url[i + 3..]);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}{authority}{path}")
}

/// Whether `url` carries a user part or a query, either of which can hold a
/// credential.
pub fn url_has_secrets(url: &str) -> bool {
    let Some(i) = url.find("://") else {
        return false;
    };
    let rest = &url[i + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.contains('@') || rest.contains('?')
}

/// Free text with every `scheme://…` URL in it passed through [`url`].
///
/// A URL is taken to run to the next whitespace (or `"`, `<`, `>`, a
/// backtick), which can only make it longer than the real one, never
/// shorter, so nothing after a `?` survives. Trailing punctuation (`)`,
/// `.`, `,` and the like) is kept after the redacted URL so sentences still
/// read.
pub fn text(s: &str) -> String {
    if !s.contains("://") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        // The scheme: letters, digits, `+ . -` just before `://`.
        let start = rest[..i]
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
            .last()
            .map_or(i, |(j, _)| j);
        let end = rest[i..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`'))
            .map_or(rest.len(), |j| i + j);
        let token = &rest[start..end];
        let body = token.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'']);
        out.push_str(&rest[..start]);
        out.push_str(&urls_in_token(body));
        out.push_str(&token[body.len()..]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// [`url`] for each URL in a token with no whitespace, which can hold
/// several (`https://a/x,https://user:pw@b/y`): it is split where each
/// `scheme://` starts, so every authority loses its user part.
fn urls_in_token(token: &str) -> String {
    let mut starts: Vec<usize> = Vec::new();
    let mut from = 0;
    while let Some(i) = token[from..].find("://").map(|i| from + i) {
        let start = token[..i]
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
            .last()
            .map_or(i, |(j, _)| j);
        starts.push(start.max(starts.last().copied().unwrap_or(0)));
        from = i + 3;
    }
    if starts.len() <= 1 {
        return url(token);
    }
    let mut out = token[..starts[0]].to_string();
    for (n, &s) in starts.iter().enumerate() {
        let e = starts.get(n + 1).copied().unwrap_or(token.len());
        let part = &token[s..e];
        out.push_str(&url(part));
        // Once a URL's query or fragment has begun, everything after it in
        // the token belongs to it (`?next=https://…&token=…`): dropped.
        let after_scheme = part.find("://").map_or(part, |i| &part[i + 3..]);
        if after_scheme.contains(['?', '#']) {
            break;
        }
    }
    out
}

/// Hosts whose links UpdateDeck builds itself, with harmless queries
/// (`?uo=4`, `?package=…`). Any other link loses its query.
const QUERY_LINK_HOSTS: &[&str] = &["apps.apple.com", "ubuntu.com"];

/// A link's URL as it may be shown and saved: `None` when it carries a user
/// part, without its query unless it is one of [`QUERY_LINK_HOSTS`].
fn link_url(u: &str) -> Option<String> {
    let i = u.find("://")?;
    let rest = &u[i + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return None;
    }
    if !rest.contains(['?', '#']) {
        return Some(u.to_string());
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    Some(if QUERY_LINK_HOSTS.contains(&host.as_str()) {
        u.to_string()
    } else {
        url(u)
    })
}

fn clean_links(links: &mut Vec<crate::model::Link>) {
    links.retain_mut(|l| match link_url(&l.url) {
        Some(u) => {
            l.url = u;
            true
        }
        // Links without `://` (system settings panes) are kept as they are.
        None => !l.url.contains("://"),
    });
}

fn in_place(s: &mut String) {
    if s.contains("://") {
        *s = text(s);
    }
}

impl Observation {
    /// Redacts URLs in this observation's text, drops links that carry a
    /// user part and removes link queries (except on the few hosts whose
    /// links UpdateDeck builds itself).
    pub fn redact(&mut self) {
        match &mut self.check {
            CheckResult::Unknown { reason } => in_place(reason),
            CheckResult::Outdated { security: Some(sec), .. } => {
                in_place(&mut sec.reason);
                clean_links(&mut sec.advisories);
            }
            _ => {}
        }
        self.notes.iter_mut().for_each(in_place);
        clean_links(&mut self.links);
        if let Some(a) = &mut self.action {
            in_place(&mut a.label);
            if let Some(l) = &mut a.url {
                match link_url(&l.url) {
                    Some(u) => l.url = u,
                    None if !l.url.contains("://") => {}
                    None => a.url = None,
                }
            }
        }
    }
}

impl SourceReport {
    /// [`Observation::redact`] for every observation, and URLs in the
    /// report's own notes and status.
    pub fn redact(&mut self) {
        self.observations.iter_mut().for_each(Observation::redact);
        self.notes.iter_mut().for_each(in_place);
        match &mut self.status {
            SourceStatus::Unavailable { reason } | SourceStatus::Failed { reason } => in_place(reason),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Link, SourceId};

    #[test]
    fn urls_in_text() {
        assert_eq!(
            text("npm error 401 GET https://user:tok3n@npm.example.com/pkg?auth=abc: Unauthorized"),
            "npm error 401 GET https://npm.example.com/pkg: Unauthorized"
        );
        assert_eq!(
            text("from git+https://x:y@git.example.com/a.git#egg=a and (https://e.com/f?sig=1)."),
            "from git+https://git.example.com/a.git and (https://e.com/f)."
        );
        // Punctuation inside a URL doesn't end it early.
        assert_eq!(
            text("feed https://[2001:db8::1]:8443/f.xml?token=s3cret!"),
            "feed https://[2001:db8::1]:8443/f.xml!"
        );
        assert_eq!(text("at https://h/a(1)/feed?key=s3cret)"), "at https://h/a(1)/feed)");
        assert_eq!(text("at https://h/it's?key=s3cret"), "at https://h/it's");
        assert_eq!(text("at 'https://u:p@h/x?k=s3cret'"), "at 'https://h/x'");
        // Several URLs in one token.
        assert_eq!(
            text("tried https://first.example/a,https://user:s3cret@second.example/b and gave up"),
            "tried https://first.example/a,https://second.example/b and gave up"
        );
        assert_eq!(text("https://h/x?next=https://u:s3cret@evil.example/y"), "https://h/x");
        assert_eq!(text("https://h/x?next=https://mirror.example/y&token=s3cret"), "https://h/x");
        assert_eq!(text("see https://h/x#a=https://m/y&k=s3cret."), "see https://h/x.");
        assert!(!text("a,https://u:s3cret@x/,git+ssh://v:s3cret@y/z").contains("s3cret"));
        assert_eq!(text("no urls here: a@b c?d"), "no urls here: a@b c?d");
        assert_eq!(text("ends with ://"), "ends with ://");
        assert_eq!(text("://x@y?z"), "://y");
        assert!(url_has_secrets("https://h/feed.xml?token=1"));
        assert!(url_has_secrets("https://u:p@h/feed.xml"));
        assert!(!url_has_secrets("https://h/a@b/feed.xml"));
    }

    #[test]
    fn reports_carry_no_credentials() {
        let mut o = Observation::new(SourceId::NpmGlobal, "x", "x");
        o.check = CheckResult::Unknown {
            reason: "The registry https://me:s3cret@registry.example.com/ said no.".into(),
        };
        o.notes.push("Feed https://h/f.xml?key=s3cret".into());
        o.links.push(Link::new("Feed", "https://me:s3cret@h/f.xml"));
        o.links.push(Link::new("Store", "https://apps.apple.com/app/id1?uo=4"));
        o.links.push(Link::new(
            "Release notes",
            "https://cdn.example.com/notes.html?X-Amz-Signature=s3cret",
        ));
        o.links.push(Link::new(
            "Settings",
            "x-apple.systempreferences:com.apple.Software-Update-Settings.extension",
        ));
        let mut r = SourceReport::failed(
            SourceId::NpmGlobal,
            SourceStatus::Failed {
                reason:
                    "GET https://h/a,https://user:s3cret@mirror.example/b failed, then https://h/x?next=https://m/y&token=s3cret"
                        .into(),
            },
            0,
            0,
        );
        r.observations.push(o);
        r.redact();
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
        let links: Vec<&str> = r.observations[0].links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(
            links,
            [
                "https://apps.apple.com/app/id1?uo=4",
                "https://cdn.example.com/notes.html",
                "x-apple.systempreferences:com.apple.Software-Update-Settings.extension"
            ]
        );
    }
}
