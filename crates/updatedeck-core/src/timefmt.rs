//! Small time formatting helpers (no timezone database needed).

use crate::model::UnixTime;

/// "just now", "5 minutes ago", "3 hours ago", "2 days ago".
pub fn relative(then: UnixTime, now: UnixTime) -> String {
    if then == 0 {
        return "never".into();
    }
    if then > now {
        return "just now".into();
    }
    let d = now - then;
    let plural = |n: u64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match d {
        0..=59 => "just now".into(),
        60..=3599 => plural(d / 60, "minute"),
        3600..=86_399 => plural(d / 3600, "hour"),
        _ => plural(d / 86_400, "day"),
    }
}

/// `2026-12-12 08:15 UTC`.
pub fn utc(t: UnixTime) -> String {
    let days = (t / 86_400) as i64;
    let secs = t % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", secs / 3600, (secs % 3600) / 60)
}

// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(relative(100, 130), "just now");
        assert_eq!(relative(0, 130), "never");
        assert_eq!(relative(100, 100 + 120), "2 minutes ago");
        assert_eq!(relative(100, 100 + 3600), "1 hour ago");
        assert_eq!(relative(100, 100 + 86_400 * 3), "3 days ago");
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_796_684_970), "2026-12-07 23:09 UTC");
    }
}
