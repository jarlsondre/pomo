//! Pure calendar math on epoch days — no wall clock, no timezone lookup.
//! Timezones enter only as the browser-supplied minute offset (JS
//! `getTimezoneOffset` semantics: `utc - local` in minutes), applied by
//! callers before converting to epoch days.
//!
//! Day algorithms are Howard Hinnant's civil-date conversions.

pub const SECS_PER_DAY: i64 = 86_400;

/// Days since 1970-01-01 for a civil date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil (year, month, day) for days since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Weekday with Monday = 0 … Sunday = 6. (1970-01-01 was a Thursday.)
pub fn weekday_mon0(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

/// The Monday starting the week that contains `days`.
pub fn week_start(days: i64) -> i64 {
    days - weekday_mon0(days)
}

/// ISO-8601 week number (the week's Thursday decides the year and count).
pub fn iso_week(days: i64) -> u32 {
    let thursday = week_start(days) + 3;
    let (y, _, _) = civil_from_days(thursday);
    let jan1 = days_from_civil(y, 1, 1);
    let doy = thursday - jan1; // 0-based day of year of the Thursday
    u32::try_from(doy / 7 + 1).unwrap_or(1)
}

pub const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub const MONTHS_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
pub const WEEKDAYS_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// "Aug 13" for an epoch day.
pub fn short_date(days: i64) -> String {
    let (_, m, d) = civil_from_days(days);
    let month = MONTHS_SHORT
        .get(usize::try_from(m - 1).unwrap_or(0))
        .unwrap_or(&"?");
    format!("{month} {d}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrips_across_a_century() {
        // Every ~13 days from 1970 to 2070, both directions must agree.
        for days in (0..36_500).step_by(13) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "at ({y}-{m}-{d})");
        }
    }

    #[test]
    fn known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // Verified earlier against `date`: 2026-08-03.
        assert_eq!(days_from_civil(2026, 8, 3) * SECS_PER_DAY, 1_785_715_200);
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29)), (2000, 2, 29));
    }

    #[test]
    fn weekdays_and_week_starts() {
        assert_eq!(weekday_mon0(0), 3); // 1970-01-01: Thursday
        let thu = days_from_civil(2026, 8, 13);
        assert_eq!(weekday_mon0(thu), 3); // 2026-08-13: Thursday
        assert_eq!(civil_from_days(week_start(thu)), (2026, 8, 10)); // Monday
        let mon = days_from_civil(2026, 8, 10);
        assert_eq!(week_start(mon), mon); // Monday is its own week start
    }

    #[test]
    fn iso_week_numbers() {
        // 2026-01-01 is a Thursday → W1; 2026-08-13 → W33.
        assert_eq!(iso_week(days_from_civil(2026, 1, 1)), 1);
        assert_eq!(iso_week(days_from_civil(2026, 8, 13)), 33);
        // 2023-01-01 was a Sunday, belonging to 2022's W52.
        assert_eq!(iso_week(days_from_civil(2023, 1, 1)), 52);
    }

    #[test]
    fn short_dates_format() {
        assert_eq!(short_date(days_from_civil(2026, 8, 3)), "Aug 3");
    }
}
