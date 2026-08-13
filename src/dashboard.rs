//! `pomo dashboard`: a localhost web dashboard over the timew data.
//!
//! Serves exactly two things: the embedded page, and `/data` — per-bucket,
//! per-project seconds for a period. All calendar/bucketing logic lives
//! here in tested Rust; the page only renders. Binds 127.0.0.1 only.

use std::collections::BTreeMap;

use pomo_timer::dates::{
    civil_from_days, days_from_civil, iso_week, short_date, week_start, weekday_mon0, MONTHS_LONG,
    MONTHS_SHORT, SECS_PER_DAY, WEEKDAYS_SHORT,
};
use pomo_timer::effects::{Timew, Tracker};
use pomo_timer::export;
use pomo_timer::export::Interval;
use pomo_timer::overview::{is_break, now_epoch, parse_utc};

pub const DEFAULT_PORT: u16 = 5757;
const PAGE: &str = include_str!("dashboard.html");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Day,
    Week,
    Month,
    Year,
}

impl Period {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "year" => Some(Self::Year),
            _ => None,
        }
    }
}

/// One sub-period of the view: a local-day range `[from, to)` in epoch days.
struct Bucket {
    label: String,
    from_day: i64,
    to_day: i64,
}

/// The local-day span `[from, to)` of the period containing `anchor_day`,
/// plus its sub-period buckets (empty for Day).
fn period_buckets(period: Period, anchor_day: i64) -> (i64, i64, Vec<Bucket>) {
    let (y, m, _) = civil_from_days(anchor_day);
    match period {
        Period::Day => (anchor_day, anchor_day + 1, Vec::new()),
        Period::Week => {
            let start = week_start(anchor_day);
            let buckets = (0..7)
                .map(|i| {
                    let d = start + i;
                    let (_, _, dom) = civil_from_days(d);
                    let wd = WEEKDAYS_SHORT
                        .get(usize::try_from(weekday_mon0(d)).unwrap_or(0))
                        .unwrap_or(&"?");
                    let mo = MONTHS_SHORT
                        .get(usize::try_from(civil_from_days(d).1 - 1).unwrap_or(0))
                        .unwrap_or(&"?");
                    Bucket {
                        label: format!("{mo}-{dom} ({wd})"),
                        from_day: d,
                        to_day: d + 1,
                    }
                })
                .collect();
            (start, start + 7, buckets)
        }
        Period::Month => {
            let first = days_from_civil(y, m, 1);
            let next_first = if m == 12 {
                days_from_civil(y + 1, 1, 1)
            } else {
                days_from_civil(y, m + 1, 1)
            };
            // Monday-aligned weeks, clipped to the month so the buckets
            // sum to exactly the calendar month.
            let mut buckets = Vec::new();
            let mut start = week_start(first);
            while start < next_first {
                let from = start.max(first);
                let to = (start + 7).min(next_first);
                buckets.push(Bucket {
                    label: format!("{} – {}", short_date(from), short_date(to - 1)),
                    from_day: from,
                    to_day: to,
                });
                start += 7;
            }
            (first, next_first, buckets)
        }
        Period::Year => {
            let first = days_from_civil(y, 1, 1);
            let next = days_from_civil(y + 1, 1, 1);
            let buckets = (1..=12)
                .map(|mo| Bucket {
                    label: (*MONTHS_SHORT
                        .get(usize::try_from(mo - 1).unwrap_or(0))
                        .unwrap_or(&"?"))
                    .to_string(),
                    from_day: days_from_civil(y, mo, 1),
                    to_day: if mo == 12 {
                        next
                    } else {
                        days_from_civil(y, mo + 1, 1)
                    },
                })
                .collect();
            (first, next, buckets)
        }
    }
}

fn period_label(period: Period, anchor_day: i64) -> String {
    let (y, m, d) = civil_from_days(anchor_day);
    let month_long = MONTHS_LONG
        .get(usize::try_from(m - 1).unwrap_or(0))
        .unwrap_or(&"?");
    match period {
        Period::Day => {
            let wd = WEEKDAYS_SHORT
                .get(usize::try_from(weekday_mon0(anchor_day)).unwrap_or(0))
                .unwrap_or(&"?");
            format!("{month_long} {d}, {y} ({wd})")
        }
        Period::Week => {
            let start = week_start(anchor_day);
            format!(
                "{} – {} · W{}",
                short_date(start),
                short_date(start + 6),
                iso_week(anchor_day)
            )
        }
        Period::Month => format!("{month_long} {y}"),
        Period::Year => y.to_string(),
    }
}

/// Top-level project of a display name (`qrm/ps5` → `qrm`), matching the
/// overview's rollup rule: hyphens never split, empty sides don't count.
fn top_project(name: &str) -> &str {
    match name.split_once('/') {
        Some((parent, child)) if !parent.is_empty() && !child.is_empty() => parent,
        _ => name,
    }
}

/// Seconds each pomo work interval contributes to `[from_day, to_day)` in
/// local time, summed per full display name (`qrm/ps5` stays distinct).
/// `tz_min` follows JS `getTimezoneOffset` (utc − local, minutes); open
/// intervals run to `now`.
fn clip_sum_names(
    intervals: &[Interval],
    from_day: i64,
    to_day: i64,
    tz_min: i64,
    now_utc: u64,
) -> BTreeMap<String, u64> {
    let win_from = from_day * SECS_PER_DAY;
    let win_to = to_day * SECS_PER_DAY;
    let mut sums: BTreeMap<String, u64> = BTreeMap::new();
    for interval in intervals {
        if !interval.is_pomo() || is_break(interval) {
            continue;
        }
        let Some(start_utc) = parse_utc(&interval.start) else {
            continue;
        };
        let end_utc = match &interval.end {
            Some(ts) => match parse_utc(ts) {
                Some(end) => end,
                None => continue,
            },
            None => now_utc,
        };
        // UTC → local seconds, then clip to the window.
        let to_local = |utc: u64| i64::try_from(utc).unwrap_or(i64::MAX) - tz_min * 60;
        let start = to_local(start_utc).max(win_from);
        let end = to_local(end_utc).min(win_to);
        if end <= start {
            continue;
        }
        let display = interval.display_tags().join(" ");
        let name = if display.is_empty() {
            "(untagged)".to_string()
        } else {
            display
        };
        let secs = u64::try_from(end - start).unwrap_or(0);
        *sums.entry(name).or_insert(0) += secs;
    }
    sums
}

/// Roll full-name sums up to top-level project totals (for chart columns).
fn rolled(sums: &BTreeMap<String, u64>) -> BTreeMap<String, u64> {
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for (name, secs) in sums {
        *out.entry(top_project(name).to_string()).or_insert(0) += secs;
    }
    out
}

/// Full-name sums → `{parent: {secs, children: {child: secs}}}`, with the
/// overview's `(other)` rule: bare-parent time becomes an `(other)` child
/// only when real children exist.
fn nested(sums: &BTreeMap<String, u64>) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (parent, total) in rolled(sums) {
        let mut children: BTreeMap<String, u64> = BTreeMap::new();
        let mut bare: u64 = 0;
        for (name, secs) in sums {
            if top_project(name) != parent {
                continue;
            }
            match name.split_once('/') {
                Some((_, child)) if !child.is_empty() => {
                    *children.entry(child.to_string()).or_insert(0) += secs;
                }
                _ => bare += secs,
            }
        }
        if !children.is_empty() && bare > 0 {
            children.insert("(other)".to_string(), bare);
        }
        out.insert(
            parent,
            serde_json::json!({ "secs": total, "children": children }),
        );
    }
    serde_json::Value::Object(out)
}

/// The `/data` response, as a pure function of its inputs (testable).
fn build_data(
    intervals: &[Interval],
    period: Period,
    anchor_day: i64,
    tz_min: i64,
    now_utc: u64,
) -> serde_json::Value {
    let (from_day, to_day, buckets) = period_buckets(period, anchor_day);
    let current = (i64::try_from(now_utc).unwrap_or(0) - tz_min * 60).div_euclid(SECS_PER_DAY);

    let bucket_json: Vec<serde_json::Value> = buckets
        .iter()
        .map(|b| {
            serde_json::json!({
                "label": b.label,
                "date": date_string(b.from_day),
                "today": b.from_day <= current && current < b.to_day,
                "projects": rolled(&clip_sum_names(intervals, b.from_day, b.to_day, tz_min, now_utc)),
            })
        })
        .collect();

    serde_json::json!({
        "label": period_label(period, anchor_day),
        "buckets": bucket_json,
        "totals": nested(&clip_sum_names(intervals, from_day, to_day, tz_min, now_utc)),
    })
}

fn parse_query(url: &str) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    if let Some((_, query)) = url.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                params.insert(k.to_string(), v.to_string());
            }
        }
    }
    params
}

/// `YYYY-MM-DD` → epoch day.
fn parse_date(s: &str) -> Option<i64> {
    let mut parts = s.splitn(3, '-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

fn data_response(url: &str) -> Result<String, String> {
    let params = parse_query(url);
    let period = params
        .get("period")
        .and_then(|p| Period::parse(p))
        .ok_or("bad or missing period")?;
    let tz_min: i64 = params
        .get("tz")
        .and_then(|t| t.parse().ok())
        .ok_or("bad or missing tz")?;
    let now = now_epoch();
    let anchor_day = match params.get("date") {
        Some(d) => parse_date(d).ok_or("bad date")?,
        None => (i64::try_from(now).unwrap_or(0) - tz_min * 60).div_euclid(SECS_PER_DAY),
    };

    // Fetch generously around the period (local/UTC skew ≤ 1 day) and let
    // the precise clipping happen in build_data.
    let (from_day, to_day, _) = period_buckets(period, anchor_day);
    let range = format!(
        "{} - {}",
        date_string(from_day - 1),
        date_string(to_day + 1)
    );
    let json = Timew.export_range(&range).map_err(|e| e.to_string())?;
    let intervals = export::parse_intervals(&json).map_err(|e| e.to_string())?;
    Ok(build_data(&intervals, period, anchor_day, tz_min, now).to_string())
}

fn date_string(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn run(port: u16) -> Result<(), String> {
    let addr = format!("127.0.0.1:{port}");
    let server = tiny_http::Server::http(&addr)
        .map_err(|e| format!("cannot listen on {addr}: {e} (try --port <other>)"))?;
    let url = format!("http://{addr}");
    println!("pomo dashboard → {url}  (Ctrl-C to stop)");
    let _ = std::process::Command::new("open").arg(&url).spawn();

    for request in server.incoming_requests() {
        let path = request.url().to_string();
        let response = if path.starts_with("/data") {
            match data_response(&path) {
                Ok(body) => typed(body, "application/json", 200),
                Err(err) => typed(format!("{{\"error\":\"{err}\"}}"), "application/json", 400),
            }
        } else {
            typed(PAGE.to_string(), "text/html; charset=utf-8", 200)
        };
        let _ = request.respond(response);
    }
    Ok(())
}

fn typed(
    body: String,
    content_type: &str,
    status: u16,
) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let mut response = tiny_http::Response::from_string(body).with_status_code(status);
    if let Ok(header) = tiny_http::Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes())
    {
        response = response.with_header(header);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interval(start: &str, end: Option<&str>, tags: &[&str]) -> Interval {
        Interval {
            start: start.into(),
            end: end.map(Into::into),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
        }
    }

    const TZ_UTC: i64 = 0;
    const OSLO_SUMMER: i64 = -120; // UTC+2 → getTimezoneOffset() = -120

    #[test]
    fn week_buckets_are_monday_aligned_days() {
        let thu = days_from_civil(2026, 8, 13);
        let (from, to, buckets) = period_buckets(Period::Week, thu);
        assert_eq!(civil_from_days(from), (2026, 8, 10));
        assert_eq!(to - from, 7);
        assert_eq!(buckets.len(), 7);
        assert_eq!(buckets[0].label, "Aug-10 (Mon)");
        assert_eq!(buckets[6].label, "Aug-16 (Sun)");
    }

    #[test]
    fn month_weeks_are_clipped_to_the_month() {
        let (from, to, buckets) = period_buckets(Period::Month, days_from_civil(2026, 8, 13));
        assert_eq!(civil_from_days(from), (2026, 8, 1));
        assert_eq!(civil_from_days(to), (2026, 9, 1));
        // Aug 2026: 1st is a Saturday → first bucket is the Sat–Sun stub.
        assert_eq!(buckets[0].label, "Aug 1 – Aug 2");
        assert_eq!(buckets[1].label, "Aug 3 – Aug 9");
        // Buckets tile the month exactly: no gaps, no spillover.
        let covered: i64 = buckets.iter().map(|b| b.to_day - b.from_day).sum();
        assert_eq!(covered, 31);
        assert_eq!(buckets.last().map(|b| b.to_day), Some(to));
    }

    #[test]
    fn year_buckets_are_twelve_months() {
        let (_, _, buckets) = period_buckets(Period::Year, days_from_civil(2026, 8, 13));
        assert_eq!(buckets.len(), 12);
        assert_eq!(buckets[0].label, "Jan");
        assert_eq!(
            buckets[1].to_day - buckets[1].from_day,
            28 // Feb 2026
        );
    }

    #[test]
    fn labels_read_like_the_mockup() {
        let thu = days_from_civil(2026, 8, 13);
        assert_eq!(period_label(Period::Day, thu), "August 13, 2026 (Thu)");
        assert_eq!(period_label(Period::Week, thu), "Aug 10 – Aug 16 · W33");
        assert_eq!(period_label(Period::Month, thu), "August 2026");
        assert_eq!(period_label(Period::Year, thu), "2026");
    }

    #[test]
    fn clipping_splits_midnight_spanning_intervals_by_local_day() {
        // 23:00–01:00 local in Oslo summer = 21:00–23:00 UTC.
        let intervals = vec![interval(
            "20260810T210000Z",
            Some("20260810T230000Z"),
            &["pomo", "qrm"],
        )];
        let mon = days_from_civil(2026, 8, 10);
        let mon_sum = clip_sum_names(&intervals, mon, mon + 1, OSLO_SUMMER, 0);
        let tue_sum = clip_sum_names(&intervals, mon + 1, mon + 2, OSLO_SUMMER, 0);
        assert_eq!(mon_sum.get("qrm"), Some(&3600)); // 23:00–00:00
        assert_eq!(tue_sum.get("qrm"), Some(&3600)); // 00:00–01:00
                                                     // In UTC the same interval is entirely on Monday.
        let utc_mon = clip_sum_names(&intervals, mon, mon + 1, TZ_UTC, 0);
        assert_eq!(utc_mon.get("qrm"), Some(&7200));
    }

    #[test]
    fn breaks_foreign_and_subprojects_follow_the_rules() {
        let day = days_from_civil(2026, 8, 10);
        let intervals = vec![
            interval(
                "20260810T090000Z",
                Some("20260810T100000Z"),
                &["pomo", "qrm/ps5"],
            ),
            interval(
                "20260810T100000Z",
                Some("20260810T103000Z"),
                &["pomo", "qrm"],
            ),
            interval(
                "20260810T110000Z",
                Some("20260810T113000Z"),
                &["pomo", "break"],
            ),
            interval("20260810T120000Z", Some("20260810T130000Z"), &["gym"]),
        ];
        let sums = clip_sum_names(&intervals, day, day + 1, TZ_UTC, 0);
        // Full names stay distinct; break and non-pomo gym are excluded.
        assert_eq!(sums.get("qrm/ps5"), Some(&3600));
        assert_eq!(sums.get("qrm"), Some(&1800));
        assert_eq!(sums.len(), 2);
        // Chart columns get the rollup.
        assert_eq!(rolled(&sums).get("qrm"), Some(&5400));
    }

    #[test]
    fn nested_totals_expose_children_with_other() {
        let mut sums = BTreeMap::new();
        sums.insert("qrm/ps5".to_string(), 3600u64);
        sums.insert("qrm".to_string(), 1800u64);
        sums.insert("afds".to_string(), 900u64);
        let v = nested(&sums);
        assert_eq!(v["qrm"]["secs"], 5400);
        assert_eq!(v["qrm"]["children"]["ps5"], 3600);
        assert_eq!(v["qrm"]["children"]["(other)"], 1800);
        assert_eq!(v["afds"]["secs"], 900);
        // Flat project: no phantom children.
        assert_eq!(
            v["afds"]["children"].as_object().map(serde_json::Map::len),
            Some(0)
        );
    }

    #[test]
    fn open_interval_counts_up_to_now() {
        let day = days_from_civil(2026, 8, 10);
        let intervals = vec![interval("20260810T090000Z", None, &["pomo", "qrm"])];
        let now = u64::try_from(day * SECS_PER_DAY).unwrap_or(0) + 10 * 3600; // 10:00 UTC
        let sums = clip_sum_names(&intervals, day, day + 1, TZ_UTC, now);
        assert_eq!(sums.get("qrm"), Some(&3600));
    }

    #[test]
    fn data_json_has_the_contracted_shape() {
        let thu = days_from_civil(2026, 8, 13);
        let intervals = vec![interval(
            "20260813T090000Z",
            Some("20260813T100000Z"),
            &["pomo", "qrm/ps5"],
        )];
        let now = u64::try_from(thu * SECS_PER_DAY).unwrap_or(0) + 12 * 3600;
        let v = build_data(&intervals, Period::Week, thu, TZ_UTC, now);
        assert_eq!(v["label"], "Aug 10 – Aug 16 · W33");
        assert_eq!(v["buckets"].as_array().map(Vec::len), Some(7));
        assert_eq!(v["buckets"][3]["today"], true); // Thursday
        assert_eq!(v["buckets"][3]["date"], "2026-08-13"); // drill anchor
        assert_eq!(v["buckets"][3]["projects"]["qrm"], 3600); // rolled
        assert_eq!(v["totals"]["qrm"]["secs"], 3600);
        assert_eq!(v["totals"]["qrm"]["children"]["ps5"], 3600);
    }

    #[test]
    fn query_and_date_parsing() {
        let p = parse_query("/data?period=week&date=2026-08-13&tz=-120");
        assert_eq!(p.get("period").map(String::as_str), Some("week"));
        assert_eq!(parse_date("2026-08-13"), Some(days_from_civil(2026, 8, 13)));
        assert_eq!(parse_date("2026-13-01"), None);
        assert_eq!(parse_date("nope"), None);
    }
}
