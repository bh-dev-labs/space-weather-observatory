//! Parsers for the machine-readable products resolved in `docs/sources.md`.
//!
//! Each parser is written against a captured original in `fixtures/captured/`
//! and is tested against it. Parsers never guess: an unexpected schema is an
//! error, not an empty scientific dataset (spec §4).

pub mod bulletins;
pub mod forecast_text;
pub mod goes;
pub mod kp;
pub mod ovation;
pub mod rtsw;
pub mod scales;
pub mod solar_cycle;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Utc};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("payload is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected schema for {product}: {detail}")]
    Schema {
        product: &'static str,
        detail: String,
    },
    #[error("unparseable timestamp {0:?}")]
    Timestamp(String),
    #[error("empty payload for {0}")]
    Empty(&'static str),
}

/// SWPC emits several timestamp shapes. All are UTC; some omit the marker.
/// Nothing here guesses a local time zone.
pub fn parse_swpc_time(raw: &str) -> Result<DateTime<Utc>, ParseError> {
    let s = raw.trim();
    // "2026-09-06T17:57:00Z" / with fractional seconds / with offset
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f", // 2026-09-06T17:57:00
        "%Y-%m-%d %H:%M:%S%.f", // 2026-09-06 12:12:15.890
        "%Y-%m-%d %H:%M:%S",
        "%Y %b %d %H%M", // 2026 Sep 06 1212  (bulletin bodies)
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(Utc.from_utc_datetime(&naive));
        }
    }
    Err(ParseError::Timestamp(raw.to_string()))
}

/// SWPC uses -9999 (and variants) as a "no data" sentinel in several products.
pub fn is_sentinel(v: f64) -> bool {
    !v.is_finite() || v <= -9998.0
}

/// Month number for the three-letter English abbreviation SWPC prints
/// (`Sep`), case-insensitively.
pub(crate) fn month_number(m: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .iter()
        .position(|x| x.eq_ignore_ascii_case(m))
        .map(|i| i as u32 + 1)
}

/// Resolve a printed month/day that carries no year (`Sep 06` in a forecast
/// table, a watch's per-day line, an Ap line) against the product's issue
/// date.
///
/// These products only ever name days within a few days of issuance, so the
/// year is the issue year except across New Year: a product issued in
/// December naming a January day means next January, and one issued in
/// January naming a December day (yesterday's observed value) means the
/// December just gone. Returns `None` for a day that does not exist rather
/// than clamping it to one that does.
pub(crate) fn date_near_issue(month: u32, day: u32, issued: NaiveDate) -> Option<NaiveDate> {
    let year = match (issued.month(), month) {
        (12, 1) => issued.year() + 1,
        (1, 12) => issued.year() - 1,
        _ => issued.year(),
    };
    NaiveDate::from_ymd_opt(year, month, day)
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn a_yearless_day_takes_its_year_from_the_issue_date_across_new_year() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(date_near_issue(9, 6, d(2026, 9, 5)), Some(d(2026, 9, 6)));
        assert_eq!(
            date_near_issue(1, 1, d(2026, 12, 30)),
            Some(d(2027, 1, 1)),
            "a December product naming January means the coming January"
        );
        assert_eq!(
            date_near_issue(12, 31, d(2027, 1, 1)),
            Some(d(2026, 12, 31)),
            "a January product naming December means the December just gone"
        );
        assert_eq!(
            date_near_issue(2, 30, d(2026, 2, 27)),
            None,
            "a day that does not exist is not clamped to one that does"
        );
        assert_eq!(month_number("sep"), Some(9));
        assert_eq!(month_number("Sept"), None);
    }

    #[test]
    fn all_observed_swpc_timestamp_shapes_parse_as_utc() {
        let cases = [
            "2026-09-06T17:55:00Z",
            "2026-09-06T17:57:00",
            "2026-09-06 12:12:15.890",
            "2026 Sep 06 1212",
        ];
        for c in cases {
            let t = parse_swpc_time(c).unwrap_or_else(|e| panic!("{c}: {e}"));
            assert_eq!(t.timezone(), Utc);
        }
    }

    #[test]
    fn a_naive_timestamp_is_read_as_utc_not_local() {
        let t = parse_swpc_time("2026-09-06T17:57:00").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-09-06T17:57:00+00:00");
    }

    #[test]
    fn unparseable_timestamps_are_errors_not_defaults() {
        assert!(parse_swpc_time("yesterday").is_err());
        assert!(parse_swpc_time("").is_err());
    }

    #[test]
    fn sentinels_are_recognized() {
        assert!(is_sentinel(-9999.0));
        assert!(is_sentinel(f64::NAN));
        assert!(!is_sentinel(0.0));
        assert!(!is_sentinel(346.8));
    }
}
