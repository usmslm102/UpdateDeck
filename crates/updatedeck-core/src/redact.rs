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
        // The URL runs to the next space, quote or bracket.
        let end = rest[i..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}'))
            .map_or(rest.len(), |j| i + j);
        out.push_str(&rest[..start]);
        out.push_str(&url(&rest[start..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn in_place(s: &mut String) {
    if s.contains("://") {
        *s = text(s);
    }
}

impl Observation {
    /// Redacts URLs in this observation's text, and drops links that carry a
    /// user part (a link with a query keeps it: store and release pages use
    /// harmless ones, and adapters leave out links whose query may be a
    /// credential).
    pub fn redact(&mut self) {
        if let CheckResult::Unknown { reason } = &mut self.check {
            in_place(reason);
        }
        self.notes.iter_mut().for_each(in_place);
        self.links.retain(|l| !has_user_part(&l.url));
        if let Some(a) = &mut self.action {
            in_place(&mut a.label);
            if a.url.as_ref().is_some_and(|l| has_user_part(&l.url)) {
                a.url = None;
            }
        }
    }
}

fn has_user_part(url: &str) -> bool {
    url.find("://")
        .and_then(|i| url[i + 3..].split(['/', '?', '#']).next())
        .is_some_and(|a| a.contains('@'))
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
            "npm error 401 GET https://npm.example.com/pkg Unauthorized"
        );
        assert_eq!(
            text("from git+https://x:y@git.example.com/a.git#egg=a and (https://e.com/f?sig=1)"),
            "from git+https://git.example.com/a.git and (https://e.com/f)"
        );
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
        let mut r = SourceReport::failed(
            SourceId::NpmGlobal,
            SourceStatus::Failed {
                reason: "GET https://h/?token=s3cret failed".into(),
            },
            0,
            0,
        );
        r.observations.push(o);
        r.redact();
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
        assert_eq!(r.observations[0].links.len(), 1);
    }
}
