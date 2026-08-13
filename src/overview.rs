//! `pomo overview`: plain-text summary of tracked time, aggregated per tag.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::export::Interval;

const BAR_WIDTH: u64 = 24;

pub struct Row {
    pub name: String,
    pub secs: u64,
    /// True if any of this tag's intervals is still being tracked.
    pub active: bool,
}

/// A top-level project: its own tracked time plus all `parent/child`
/// subprojects rolled up. `children` is empty for flat projects; when a
/// project has both children and direct time, the direct part appears as
/// an `(other)` child.
pub struct ProjectRow {
    pub name: String,
    pub secs: u64,
    pub active: bool,
    pub children: Vec<Row>,
}

/// Split `qrm/ps5` into (`qrm`, `ps5`). Names without a meaningful
/// separator (no slash, or an empty side) are flat projects.
fn split_subproject(name: &str) -> Option<(&str, &str)> {
    let (parent, child) = name.split_once('/')?;
    if parent.is_empty() || child.is_empty() {
        return None;
    }
    Some((parent, child))
}

/// Map a friendly period name to a timew range and a display title.
/// Anything unrecognized (a date, an explicit timew range) passes through.
pub fn period_range(period: &str) -> (&str, &str) {
    match period {
        "today" | "day" => (":day", "Today"),
        "yesterday" => (":yesterday", "Yesterday"),
        "week" => (":week", "This week"),
        "lastweek" | "last-week" => (":lastweek", "Last week"),
        "month" => (":month", "This month"),
        "lastmonth" | "last-month" => (":lastmonth", "Last month"),
        other => (other, other),
    }
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// True for intervals that are pomodoro breaks (the "break" tag, marker
/// aside). Breaks stay in timew but are left out of the overview.
pub fn is_break(interval: &Interval) -> bool {
    interval.display_tags() == ["break"]
}

#[derive(Default)]
struct Group {
    secs: u64,
    active: bool,
    children: Vec<Row>,
    direct_secs: u64,
    direct_active: bool,
}

/// Sum tracked seconds per project, rolling `parent/child` names up under
/// their parent. Open intervals count up to `now_epoch`.
pub fn aggregate(intervals: &[Interval], now_epoch: u64) -> Vec<ProjectRow> {
    let mut flat: BTreeMap<String, (u64, bool)> = BTreeMap::new();
    for interval in intervals {
        let Some(start) = parse_utc(&interval.start) else {
            continue;
        };
        let (end, active) = match &interval.end {
            Some(ts) => match parse_utc(ts) {
                Some(end) => (end, false),
                None => continue,
            },
            None => (now_epoch, true),
        };
        let display = interval.display_tags();
        let name = if display.is_empty() {
            "(untagged)".to_string()
        } else {
            display.join(" ")
        };
        let entry = flat.entry(name).or_insert((0, false));
        entry.0 += end.saturating_sub(start);
        entry.1 |= active;
    }

    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for (name, (secs, active)) in flat {
        let (parent, child) = match split_subproject(&name) {
            Some((parent, child)) => (parent.to_string(), Some(child.to_string())),
            None => (name, None),
        };
        let group = groups.entry(parent).or_default();
        group.secs += secs;
        group.active |= active;
        if let Some(child_name) = child {
            group.children.push(Row {
                name: child_name,
                secs,
                active,
            });
        } else {
            group.direct_secs += secs;
            group.direct_active |= active;
        }
    }

    let mut rows: Vec<ProjectRow> = groups
        .into_iter()
        .map(|(name, mut group)| {
            if !group.children.is_empty() && group.direct_secs > 0 {
                group.children.push(Row {
                    name: "(other)".to_string(),
                    secs: group.direct_secs,
                    active: group.direct_active,
                });
            }
            group
                .children
                .sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.name.cmp(&b.name)));
            ProjectRow {
                name,
                secs: group.secs,
                active: group.active,
                children: group.children,
            }
        })
        .collect();
    rows.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.name.cmp(&b.name)));
    rows
}

pub fn render_table(rows: &[ProjectRow], title: &str) -> String {
    use std::fmt::Write;

    let total: u64 = rows.iter().map(|r| r.secs).sum();
    let max = rows.iter().map(|r| r.secs).max().unwrap_or(0);
    let name_w = rows
        .iter()
        .flat_map(|r| {
            std::iter::once(r.name.chars().count())
                .chain(r.children.iter().map(|c| c.name.chars().count() + 2))
        })
        .max()
        .unwrap_or(0)
        .max("total".len());
    let bar_pad = usize::try_from(BAR_WIDTH).unwrap_or(0);

    let mut out = format!("{title}\n");
    let mut any_active = false;
    for row in rows {
        any_active |= row.active;
        let bar_len = (row.secs * BAR_WIDTH).checked_div(max).unwrap_or(0);
        let bar = "█".repeat(usize::try_from(bar_len).unwrap_or(0));
        let pct = (row.secs * 100).checked_div(total).unwrap_or(0);
        let marker = if row.active { "*" } else { " " };
        let _ = writeln!(
            out,
            "  {:<name_w$}{marker} {:>6}  {bar:<bar_pad$} {pct:>3}%",
            row.name,
            fmt_hm(row.secs),
        );
        for child in &row.children {
            let marker = if child.active { "*" } else { " " };
            let child_w = name_w - 2;
            let _ = writeln!(
                out,
                "    {:<child_w$}{marker} {:>6}",
                child.name,
                fmt_hm(child.secs),
            );
        }
    }
    let _ = writeln!(out, "  {:<name_w$}  {:>6}", "total", fmt_hm(total));
    if any_active {
        out.push_str("  * still running\n");
    }
    out
}

fn fmt_hm(secs: u64) -> String {
    format!("{}:{:02}", secs / 3600, (secs % 3600) / 60)
}

/// Parse timewarrior's UTC timestamps (`20260803T144255Z`) to Unix seconds.
/// Days-from-civil-date per Howard Hinnant's algorithm.
fn parse_utc(ts: &str) -> Option<u64> {
    let bytes = ts.as_bytes();
    if bytes.len() != 16 || bytes[8] != b'T' || bytes[15] != b'Z' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| ts.get(range)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
    let (h, mi, s) = (num(9..11)?, num(11..13)?, num(13..15)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + s).ok()
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_periods_and_passes_dates_through() {
        assert_eq!(period_range("today"), (":day", "Today"));
        assert_eq!(period_range("lastweek"), (":lastweek", "Last week"));
        assert_eq!(period_range("last-week"), (":lastweek", "Last week"));
        assert_eq!(period_range("month"), (":month", "This month"));
        assert_eq!(period_range("2026-07-15"), ("2026-07-15", "2026-07-15"));
    }

    #[test]
    fn parses_epoch_and_known_timestamps() {
        assert_eq!(parse_utc("19700101T000000Z"), Some(0));
        // Verified with `date -ju -f "%Y%m%d %H%M%S" "20260803 120000" +%s`.
        assert_eq!(parse_utc("20260803T120000Z"), Some(1_785_758_400));
        assert_eq!(parse_utc("20000229T000000Z"), Some(951_782_400));
    }

    #[test]
    fn break_detection_is_exact_and_marker_blind() {
        assert!(is_break(&interval("20260803T090000Z", None, "break")));
        assert!(!is_break(&interval("20260803T090000Z", None, "breakdance")));
        let tagged_break = Interval {
            start: "20260803T090000Z".into(),
            end: None,
            tags: vec!["pomo".into(), "break".into()],
        };
        assert!(is_break(&tagged_break));
        let multi = Interval {
            start: "20260803T090000Z".into(),
            end: None,
            tags: vec!["break".into(), "qrm".into()],
        };
        assert!(!is_break(&multi));
    }

    #[test]
    fn marker_tag_is_hidden_from_project_names() {
        let intervals = vec![Interval {
            start: "20260803T090000Z".into(),
            end: Some("20260803T100000Z".into()),
            tags: vec!["pomo".into(), "qrm/ps5".into()],
        }];
        let rows = aggregate(&intervals, 0);
        assert_eq!(rows[0].name, "qrm");
        assert_eq!(rows[0].children[0].name, "ps5");
    }

    #[test]
    fn rejects_malformed_timestamps() {
        assert_eq!(parse_utc("2026-08-03T12:00:00Z"), None);
        assert_eq!(parse_utc("20260803T120000"), None);
        assert_eq!(parse_utc("20261303T120000Z"), None);
        assert_eq!(parse_utc(""), None);
    }

    fn interval(start: &str, end: Option<&str>, tag: &str) -> Interval {
        Interval {
            start: start.into(),
            end: end.map(Into::into),
            tags: vec![tag.into()],
        }
    }

    #[test]
    fn aggregates_per_tag_with_open_interval_to_now() {
        let intervals = vec![
            interval("20260803T090000Z", Some("20260803T092500Z"), "thesis"),
            interval("20260803T093000Z", Some("20260803T095500Z"), "thesis"),
            interval("20260803T092500Z", Some("20260803T093000Z"), "break"),
            interval("20260803T100000Z", None, "paper"),
        ];
        let now = parse_utc("20260803T101000Z").unwrap();
        let rows = aggregate(&intervals, now);

        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].name.as_str(), rows[0].secs), ("thesis", 50 * 60));
        assert_eq!((rows[1].name.as_str(), rows[1].secs), ("paper", 10 * 60));
        assert_eq!((rows[2].name.as_str(), rows[2].secs), ("break", 5 * 60));
        assert!(rows[1].active);
        assert!(!rows[0].active);
    }

    #[test]
    fn subprojects_roll_up_under_parent() {
        let intervals = vec![
            interval("20260803T090000Z", Some("20260803T100000Z"), "qrm/ps5"),
            interval("20260803T100000Z", Some("20260803T101000Z"), "qrm"),
            interval("20260803T101000Z", Some("20260803T101500Z"), "qrm/ps7"),
            interval(
                "20260803T110000Z",
                Some("20260803T113000Z"),
                "culture-neurons",
            ),
        ];
        let rows = aggregate(&intervals, 0);

        assert_eq!(rows.len(), 2);
        let qrm = &rows[0];
        assert_eq!(qrm.name, "qrm");
        assert_eq!(qrm.secs, 75 * 60);
        let children: Vec<(&str, u64)> = qrm
            .children
            .iter()
            .map(|c| (c.name.as_str(), c.secs))
            .collect();
        assert_eq!(
            children,
            vec![("ps5", 60 * 60), ("(other)", 10 * 60), ("ps7", 5 * 60)]
        );

        // Hyphens never imply hierarchy; a flat project has no children.
        assert_eq!(rows[1].name, "culture-neurons");
        assert!(rows[1].children.is_empty());
    }

    #[test]
    fn bare_parent_without_children_stays_flat() {
        let intervals = vec![interval(
            "20260803T090000Z",
            Some("20260803T100000Z"),
            "qrm",
        )];
        let rows = aggregate(&intervals, 0);
        assert_eq!(rows[0].name, "qrm");
        assert!(rows[0].children.is_empty());
    }

    #[test]
    fn table_snapshot() {
        let rows = vec![
            ProjectRow {
                name: "qrm".into(),
                secs: 125 * 60,
                active: false,
                children: vec![
                    Row {
                        name: "ps5".into(),
                        secs: 96 * 60,
                        active: false,
                    },
                    Row {
                        name: "(other)".into(),
                        secs: 29 * 60,
                        active: false,
                    },
                ],
            },
            ProjectRow {
                name: "pomo-timer".into(),
                secs: 45 * 60,
                active: true,
                children: vec![],
            },
        ];
        insta::assert_snapshot!(render_table(&rows, "Today"));
    }
}
