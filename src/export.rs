//! Turn timewarrior's export JSON into an .ics calendar file.

use serde::Deserialize;

use crate::effects::POMO_TAG;

/// One tracked interval, as emitted by `timew export`. Timestamps arrive in
/// iCalendar's own UTC format (`20260803T144255Z`), so they pass through to
/// the .ics untouched.
#[derive(Debug, Deserialize)]
pub struct Interval {
    pub start: String,
    pub end: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Interval {
    /// Whether this interval was created by pomo (carries the marker tag).
    pub fn is_pomo(&self) -> bool {
        self.tags.iter().any(|t| t == POMO_TAG)
    }

    /// The interval's tags with the pomo marker hidden — what users see.
    pub fn display_tags(&self) -> Vec<&str> {
        self.tags
            .iter()
            .filter(|t| *t != POMO_TAG)
            .map(String::as_str)
            .collect()
    }
}

pub struct Ics {
    pub text: String,
    pub events: usize,
    /// Intervals without an end (still being tracked) that were left out.
    pub skipped_open: usize,
}

pub fn parse_intervals(json: &str) -> Result<Vec<Interval>, serde_json::Error> {
    serde_json::from_str(json)
}

pub fn to_ics(intervals: &[Interval]) -> Ics {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//pomo-timer//pomo//EN".to_string(),
    ];
    let mut events = 0;
    let mut skipped_open = 0;

    for (i, interval) in intervals.iter().enumerate() {
        let Some(end) = &interval.end else {
            skipped_open += 1;
            continue;
        };
        let display = interval.display_tags();
        let summary = if display.is_empty() {
            "pomo".to_string()
        } else {
            escape_text(&display.join(" "))
        };
        lines.push("BEGIN:VEVENT".to_string());
        lines.push(format!("UID:pomo-{}-{i}@pomo-timer", interval.start));
        // DTSTAMP is formally "creation time"; the interval's end is the
        // closest thing we have without pulling in a date library.
        lines.push(format!("DTSTAMP:{end}"));
        lines.push(format!("DTSTART:{}", interval.start));
        lines.push(format!("DTEND:{end}"));
        lines.push(format!("SUMMARY:{summary}"));
        lines.push("END:VEVENT".to_string());
        events += 1;
    }

    lines.push("END:VCALENDAR".to_string());
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    Ics {
        text,
        events,
        skipped_open,
    }
}

/// Escape iCalendar TEXT values (RFC 5545 §3.3.11).
fn escape_text(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[
        {"id": 3, "start": "20260803T090000Z", "end": "20260803T092500Z", "tags": ["thesis"]},
        {"id": 2, "start": "20260803T092500Z", "end": "20260803T093000Z", "tags": ["break"]},
        {"id": 1, "start": "20260803T093000Z", "tags": ["thesis"]}
    ]"#;

    #[test]
    fn maps_closed_intervals_to_events_and_skips_open_ones() {
        let intervals = parse_intervals(SAMPLE).unwrap();
        let ics = to_ics(&intervals);
        assert_eq!(ics.events, 2);
        assert_eq!(ics.skipped_open, 1);
        assert_eq!(ics.text.matches("BEGIN:VEVENT").count(), 2);
        assert!(ics.text.contains("DTSTART:20260803T090000Z"));
        assert!(ics.text.contains("DTEND:20260803T092500Z"));
        assert!(ics.text.contains("SUMMARY:thesis"));
        assert!(ics.text.contains("SUMMARY:break"));
        assert!(ics.text.starts_with("BEGIN:VCALENDAR\r\n"));
        assert!(ics.text.ends_with("END:VCALENDAR\r\n"));
    }

    #[test]
    fn empty_input_yields_empty_calendar() {
        let ics = to_ics(&[]);
        assert_eq!(ics.events, 0);
        assert_eq!(ics.text.matches("BEGIN:VEVENT").count(), 0);
    }

    #[test]
    fn pomo_marker_is_detected_and_hidden_from_summaries() {
        let interval = Interval {
            start: "20260803T090000Z".into(),
            end: Some("20260803T092500Z".into()),
            tags: vec!["pomo".into(), "qrm/ps5".into()],
        };
        assert!(interval.is_pomo());
        assert_eq!(interval.display_tags(), ["qrm/ps5"]);

        let ics = to_ics(&[interval]);
        assert!(ics.text.contains("SUMMARY:qrm/ps5"));
        assert!(!ics.text.contains("SUMMARY:pomo"));

        let foreign = Interval {
            start: "20260803T090000Z".into(),
            end: None,
            tags: vec!["gym".into()],
        };
        assert!(!foreign.is_pomo());
    }

    #[test]
    fn summary_text_is_escaped() {
        let intervals = vec![Interval {
            start: "20260803T090000Z".into(),
            end: Some("20260803T091000Z".into()),
            tags: vec!["a,b;c".into()],
        }];
        let ics = to_ics(&intervals);
        assert!(ics.text.contains("SUMMARY:a\\,b\\;c"));
    }
}
