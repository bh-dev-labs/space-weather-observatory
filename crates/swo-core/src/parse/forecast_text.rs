//! NOAA 3-Day Forecast and 3-Day Geomagnetic Forecast (fixed-format text).
//!
//! Sources, reached from <https://www.spaceweather.gov/products/3-day-forecast>
//! and <https://www.spaceweather.gov/products/3-day-geomagnetic-forecast>:
//! - `https://services.swpc.noaa.gov/text/3-day-forecast.txt`
//! - `https://services.swpc.noaa.gov/text/3-day-geomag-forecast.txt`
//!
//! These are the published outlooks for "tonight and the next three days"
//! (spec §13A). The issuance time and the forecast period are read from the
//! product; horizons the product does not cover are reported as unavailable
//! rather than extrapolated.

use super::{ParseError, date_near_issue, month_number};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};

pub const THREE_DAY_URL: &str = "https://services.swpc.noaa.gov/text/3-day-forecast.txt";
pub const GEOMAG_URL: &str = "https://services.swpc.noaa.gov/text/3-day-geomag-forecast.txt";
pub const THREE_DAY_PAGE: &str = "https://www.spaceweather.gov/products/3-day-forecast";

/// One forecast Kp value for one 3-hour UT interval of one day.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct KpForecastCell {
    pub interval_start: DateTime<Utc>,
    pub interval_seconds: i64,
    pub kp: f64,
    /// NOAA scale annotation printed alongside the value, e.g. `G1`.
    pub noaa_scale: Option<String>,
}

/// One daily planetary Ap value as the geomagnetic product prints it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ApValue {
    pub date: NaiveDate,
    pub ap: u32,
}

/// The `NOAA Ap Index Forecast` block: yesterday's observed value, today's
/// estimate and the predicted days. The provider's three labels are kept
/// apart because they are different kinds of statement.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ApForecast {
    pub observed: Option<ApValue>,
    pub estimated: Option<ApValue>,
    pub predicted: Vec<ApValue>,
}

/// One row of the activity-probability table.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActivityProbabilityRow {
    /// Provider label verbatim, e.g. `Minor storm`.
    pub level: String,
    /// One value per day, in the same order as [`ActivityProbabilities::days`].
    pub percent: Vec<u32>,
}

/// The `NOAA Geomagnetic Activity Probabilities` block. These are the
/// provider's published probabilities; nothing here is derived from Kp.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActivityProbabilities {
    pub days: Vec<NaiveDate>,
    pub rows: Vec<ActivityProbabilityRow>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ThreeDayForecast {
    pub issued_at: DateTime<Utc>,
    /// Days the product actually covers, in order.
    pub covered_days: Vec<NaiveDate>,
    pub kp: Vec<KpForecastCell>,
    /// Provider's own rationale paragraph, when present.
    pub rationale: Option<String>,
    pub source_url: String,
    /// Ap block of the geomagnetic product. `None` for the plain 3-day
    /// product, which does not print one, and when the block is unreadable.
    #[serde(default)]
    pub ap: Option<ApForecast>,
    /// Activity-probability table of the geomagnetic product. `None` for the
    /// plain 3-day product and when the table is unreadable.
    #[serde(default)]
    pub activity_probabilities: Option<ActivityProbabilities>,
}

impl ThreeDayForecast {
    /// End of the forecast period; anything later is not covered.
    pub fn valid_to(&self) -> Option<DateTime<Utc>> {
        self.kp
            .iter()
            .map(|c| c.interval_start + Duration::seconds(c.interval_seconds))
            .max()
    }

    /// Whether the product covers `t`. Used so unavailable horizons render as
    /// unavailable instead of being extrapolated.
    pub fn covers(&self, t: DateTime<Utc>) -> bool {
        match (
            self.kp.iter().map(|c| c.interval_start).min(),
            self.valid_to(),
        ) {
            (Some(from), Some(to)) => t >= from && t < to,
            _ => false,
        }
    }
}

fn parse_issue_line(line: &str) -> Result<DateTime<Utc>, ParseError> {
    // ":Issued: 2026 Sep 06 1230 UTC"
    let raw = line
        .split_once(':')
        .and_then(|(_, rest)| rest.split_once(':'))
        .map(|(_, v)| v.trim())
        .ok_or_else(|| ParseError::Schema {
            product: "3-day forecast",
            detail: line.into(),
        })?;
    super::parse_swpc_time(raw.trim_end_matches(" UTC"))
}

/// Parse the Kp breakdown table shared by both products.
///
/// The table header names the days (`Sep 06  Sep 07  Sep 08`) and each row is a
/// UT interval (`00-03UT`) followed by one value per day, optionally annotated
/// with a scale such as `(G1)`.
fn parse_kp_table(text: &str, issued: DateTime<Utc>) -> (Vec<NaiveDate>, Vec<KpForecastCell>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut days: Vec<NaiveDate> = Vec::new();
    let mut cells: Vec<KpForecastCell> = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        let l = line.trim();
        if !(l.contains("Kp index") && (l.contains("breakdown") || l.contains("forecast"))) {
            continue;
        }
        // Header row: the next non-empty line naming the days.
        let Some(header) = lines[i + 1..].iter().find(|l| !l.trim().is_empty()) else {
            continue;
        };
        let toks: Vec<&str> = header.split_whitespace().collect();
        let mut parsed_days = Vec::new();
        let mut k = 0;
        while k + 1 < toks.len() {
            if let (Some(mo), Ok(d)) = (month_number(toks[k]), toks[k + 1].parse::<u32>()) {
                // The year is not printed in the table; take it from the issue
                // time and roll forward if the table crosses a year boundary.
                if let Some(date) = date_near_issue(mo, d, issued.date_naive()) {
                    parsed_days.push(date);
                }
                k += 2;
            } else {
                k += 1;
            }
        }
        if parsed_days.is_empty() {
            continue;
        }
        days = parsed_days;

        for row in &lines[i + 2..] {
            let r = row.trim();
            if r.is_empty() {
                if !cells.is_empty() {
                    break;
                }
                continue;
            }
            let Some((slot, rest)) = r.split_once("UT") else {
                if !cells.is_empty() {
                    break;
                }
                continue;
            };
            let Some((start_h, _)) = slot.trim().split_once('-') else {
                continue;
            };
            let Ok(hour) = start_h.trim().parse::<u32>() else {
                continue;
            };

            // Values, with optional "(G1)" annotations attached to the previous value.
            let mut day_idx = 0usize;
            let mut pending: Option<usize> = None;
            for tok in rest.split_whitespace() {
                if let Some(scale) = tok.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                    if let Some(idx) = pending {
                        cells[idx].noaa_scale = Some(scale.to_string());
                    }
                    continue;
                }
                let Ok(kp) = tok.parse::<f64>() else { continue };
                if day_idx >= days.len() {
                    break;
                }
                if let Some(date) = days.get(day_idx)
                    && let Some(start) = date.and_hms_opt(hour, 0, 0)
                {
                    cells.push(KpForecastCell {
                        interval_start: Utc.from_utc_datetime(&start),
                        interval_seconds: 3 * 3600,
                        kp,
                        noaa_scale: None,
                    });
                    pending = Some(cells.len() - 1);
                }
                day_idx += 1;
            }
        }
        break;
    }
    (days, cells)
}

/// Longest day range accepted from an Ap or probability header. The product
/// covers three days; anything much longer is a misread, not a forecast.
const MAX_RANGE_DAYS: i64 = 7;

/// `04 Sep` -> a date, with the year resolved against the issue date.
fn parse_day_month(raw: &str, issued: NaiveDate) -> Option<NaiveDate> {
    let mut toks = raw.split_whitespace();
    let day = toks.next()?.parse::<u32>().ok()?;
    let month = month_number(toks.next()?)?;
    if toks.next().is_some() {
        return None;
    }
    date_near_issue(month, day, issued)
}

/// `06 Sep-08 Sep` -> every day from the first to the last, inclusive.
fn parse_day_range(raw: &str, issued: NaiveDate) -> Option<Vec<NaiveDate>> {
    let (from, to) = raw.split_once('-')?;
    let from = parse_day_month(from, issued)?;
    let to = parse_day_month(to, issued)?;
    let span = (to - from).num_days();
    if !(0..MAX_RANGE_DAYS).contains(&span) {
        return None;
    }
    Some(from.iter_days().take(span as usize + 1).collect())
}

/// Split `<date part> <value>` at the last whitespace: the value is always
/// the final token, the date part before it may contain spaces.
fn split_last_token(raw: &str) -> Option<(&str, &str)> {
    let raw = raw.trim();
    let (head, tail) = raw.rsplit_once(char::is_whitespace)?;
    Some((head.trim(), tail))
}

/// Parse the `NOAA Ap Index Forecast` block:
///
/// ```text
/// Observed Ap 04 Sep 004
/// Estimated Ap 05 Sep 008
/// Predicted Ap 06 Sep-08 Sep 005-015-010
/// ```
///
/// Each line stands alone: one that is missing or malformed leaves its own
/// field empty and never borrows a value or a date from another line. A
/// predicted line whose value count disagrees with its day range is dropped
/// whole, because there is no telling which day each value belongs to.
fn parse_ap(text: &str, issued: NaiveDate) -> Option<ApForecast> {
    let line = |prefix: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(prefix))
            .and_then(split_last_token)
    };
    let single = |prefix: &str| {
        let (date, value) = line(prefix)?;
        Some(ApValue {
            date: parse_day_month(date, issued)?,
            ap: value.parse().ok()?,
        })
    };
    let predicted = || {
        let (range, values) = line("Predicted Ap")?;
        let days = parse_day_range(range, issued)?;
        let values: Vec<u32> = values
            .split('-')
            .map(|v| v.parse().ok())
            .collect::<Option<_>>()?;
        if values.len() != days.len() {
            return None;
        }
        Some(
            days.into_iter()
                .zip(values)
                .map(|(date, ap)| ApValue { date, ap })
                .collect::<Vec<_>>(),
        )
    };

    let ap = ApForecast {
        observed: single("Observed Ap"),
        estimated: single("Estimated Ap"),
        predicted: predicted().unwrap_or_default(),
    };
    let has_content = ap.observed.is_some() || ap.estimated.is_some() || !ap.predicted.is_empty();
    has_content.then_some(ap)
}

/// Parse the activity-probability table:
///
/// ```text
/// NOAA Geomagnetic Activity Probabilities 06 Sep-08 Sep
/// Active                15/40/25
/// Strong-Extreme storm  01/01/01
/// ```
///
/// The header fixes the days; a row is kept only if it has exactly one
/// percentage (0-100) per day. A row that does not is left out rather than
/// padded or truncated, and an unreadable header or a table with no usable
/// row yields `None`.
fn parse_activity_probabilities(text: &str, issued: NaiveDate) -> Option<ActivityProbabilities> {
    const HEADER: &str = "NOAA Geomagnetic Activity Probabilities";
    let mut lines = text.lines().map(str::trim);
    let days = parse_day_range(lines.find_map(|l| l.strip_prefix(HEADER))?, issued)?;

    let rows: Vec<ActivityProbabilityRow> = lines
        // The table ends at the blank line (or the next section's header).
        .take_while(|l| !l.is_empty() && !l.starts_with("NOAA"))
        .filter_map(|l| {
            let (level, values) = split_last_token(l)?;
            let percent: Vec<u32> = values
                .split('/')
                .map(|v| v.parse().ok().filter(|p| *p <= 100))
                .collect::<Option<_>>()?;
            (percent.len() == days.len() && !level.is_empty()).then(|| ActivityProbabilityRow {
                level: level.to_string(),
                percent,
            })
        })
        .collect();
    (!rows.is_empty()).then_some(ActivityProbabilities { days, rows })
}

fn parse_common(text: &str, url: &str) -> Result<ThreeDayForecast, ParseError> {
    let issue_line = text
        .lines()
        .find(|l| l.trim_start().starts_with(":Issued:"))
        .ok_or(ParseError::Schema {
            product: "3-day forecast",
            detail: "missing :Issued: line".into(),
        })?;
    let issued_at = parse_issue_line(issue_line)?;
    let (covered_days, kp) = parse_kp_table(text, issued_at);
    if kp.is_empty() {
        return Err(ParseError::Schema {
            product: "3-day forecast",
            detail: "no Kp breakdown table found".into(),
        });
    }
    let rationale = text
        .lines()
        .position(|l| l.trim_start().starts_with("Rationale:"))
        .map(|i| {
            text.lines()
                .skip(i)
                .take_while(|l| !l.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .trim_start_matches("Rationale:")
                .trim()
                .to_string()
        });
    Ok(ThreeDayForecast {
        issued_at,
        covered_days,
        kp,
        rationale,
        source_url: url.to_string(),
        ap: None,
        activity_probabilities: None,
    })
}

pub fn parse_three_day(text: &str) -> Result<ThreeDayForecast, ParseError> {
    parse_common(text, THREE_DAY_URL)
}

/// Parse the 3-day geomagnetic forecast: the Kp table it shares with the
/// plain 3-day product, plus its own Ap and activity-probability blocks. The
/// Kp table is required; the two extra blocks are optional, so a change to
/// either one costs only that block and never the whole product.
pub fn parse_geomag(text: &str) -> Result<ThreeDayForecast, ParseError> {
    let mut forecast = parse_common(text, GEOMAG_URL)?;
    let issued = forecast.issued_at.date_naive();
    forecast.ap = parse_ap(text, issued);
    forecast.activity_probabilities = parse_activity_probabilities(text, issued);
    Ok(forecast)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREE_DAY: &str = include_str!("../../../../fixtures/captured/3-day-forecast.txt");
    const GEOMAG: &str = include_str!("../../../../fixtures/captured/3-day-geomag-forecast.txt");

    #[test]
    fn three_day_forecast_yields_three_days_of_eight_intervals() {
        let f = parse_three_day(THREE_DAY).unwrap();
        assert_eq!(f.covered_days.len(), 3);
        assert_eq!(f.kp.len(), 24, "3 days x 8 three-hour intervals");
    }

    #[test]
    fn intervals_are_contiguous_three_hour_ut_blocks() {
        let f = parse_three_day(THREE_DAY).unwrap();
        let mut times: Vec<_> = f.kp.iter().map(|c| c.interval_start).collect();
        times.sort();
        times.dedup();
        assert_eq!(times.len(), 24, "no duplicated or missing interval");
        for w in times.windows(2) {
            assert_eq!((w[1] - w[0]).num_seconds(), 10_800);
        }
    }

    #[test]
    fn issuance_time_is_read_from_the_product() {
        let f = parse_three_day(THREE_DAY).unwrap();
        assert_eq!(f.issued_at.to_rfc3339(), "2026-09-06T12:30:00+00:00");
        assert!(f.issued_at < f.kp.iter().map(|c| c.interval_start).max().unwrap());
    }

    #[test]
    fn published_scale_annotations_attach_to_the_right_interval() {
        let f = parse_three_day(THREE_DAY).unwrap();
        let flagged: Vec<_> = f.kp.iter().filter(|c| c.noaa_scale.is_some()).collect();
        assert!(!flagged.is_empty(), "the fixture prints G1 annotations");
        for c in flagged {
            assert!(
                c.kp >= 4.0,
                "a G-labelled interval carries an elevated Kp: {c:?}"
            );
            assert_eq!(c.noaa_scale.as_deref(), Some("G1"));
        }
    }

    #[test]
    fn coverage_is_bounded_and_horizons_beyond_it_are_not_covered() {
        let f = parse_three_day(THREE_DAY).unwrap();
        let to = f.valid_to().unwrap();
        assert!(f.covers(to - Duration::hours(1)));
        assert!(!f.covers(to), "the end of the period is exclusive");
        assert!(
            !f.covers(to + Duration::days(2)),
            "the product is never extended past its period"
        );
    }

    #[test]
    fn the_geomagnetic_product_parses_with_its_own_issue_time() {
        let g = parse_geomag(GEOMAG).unwrap();
        assert_eq!(g.kp.len(), 24);
        let f = parse_three_day(THREE_DAY).unwrap();
        assert_ne!(g.issued_at, f.issued_at, "two products, two issuance times");
    }

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn the_geomagnetic_product_yields_observed_estimated_and_predicted_ap() {
        let ap = parse_geomag(GEOMAG).unwrap().ap.expect("fixture has Ap");
        let v = |d, ap| ApValue {
            date: day(2026, 9, d),
            ap,
        };
        assert_eq!(ap.observed, Some(v(4, 4)));
        assert_eq!(ap.estimated, Some(v(5, 8)));
        assert_eq!(ap.predicted, vec![v(6, 5), v(7, 15), v(8, 10)]);
    }

    #[test]
    fn the_geomagnetic_product_yields_the_published_activity_probabilities() {
        let p = parse_geomag(GEOMAG)
            .unwrap()
            .activity_probabilities
            .expect("fixture has the probability table");
        assert_eq!(
            p.days,
            vec![day(2026, 9, 6), day(2026, 9, 7), day(2026, 9, 8)]
        );
        let levels: Vec<&str> = p.rows.iter().map(|r| r.level.as_str()).collect();
        assert_eq!(
            levels,
            [
                "Active",
                "Minor storm",
                "Moderate storm",
                "Strong-Extreme storm"
            ],
            "provider labels verbatim, in provider order"
        );
        assert_eq!(p.rows[0].percent, vec![15, 40, 25]);
        assert_eq!(p.rows[3].percent, vec![1, 1, 1]);
        assert!(p.rows.iter().all(|r| r.percent.len() == p.days.len()));
    }

    #[test]
    fn the_plain_three_day_product_has_no_ap_or_probability_sections() {
        let f = parse_three_day(THREE_DAY).unwrap();
        assert_eq!(f.ap, None);
        assert_eq!(f.activity_probabilities, None);
    }

    #[test]
    fn a_forecast_serialized_before_the_new_sections_existed_still_deserializes() {
        let mut json = serde_json::to_value(parse_three_day(THREE_DAY).unwrap()).unwrap();
        let obj = json.as_object_mut().unwrap();
        obj.remove("ap");
        obj.remove("activity_probabilities");
        let f: ThreeDayForecast = serde_json::from_value(json).unwrap();
        assert_eq!(f.ap, None);
        assert_eq!(f.activity_probabilities, None);
    }

    /// A geomagnetic product with a valid Kp table and the given lines in
    /// place of its Ap and probability blocks.
    fn geomag_with(issued: &str, blocks: &str) -> String {
        format!(
            ":Product: Geomagnetic Forecast\n:Issued: {issued}\n{blocks}\n\
             NOAA Kp index forecast 06 Sep - 08 Sep\n             Sep 06    Sep 07    Sep 08\n\
             00-03UT        1.67      3.33      2.33\n"
        )
    }

    #[test]
    fn absent_ap_and_probability_sections_are_none_and_the_kp_table_still_parses() {
        let g = parse_geomag(&geomag_with("2026 Sep 05 2205 UTC", "")).unwrap();
        assert_eq!(g.kp.len(), 3);
        assert_eq!(g.ap, None);
        assert_eq!(g.activity_probabilities, None);
    }

    #[test]
    fn a_malformed_ap_line_empties_only_its_own_field() {
        let g = parse_geomag(&geomag_with(
            "2026 Sep 05 2205 UTC",
            "NOAA Ap Index Forecast\nObserved Ap 04 Sep n/a\nEstimated Ap 05 Sep 008\n\
             Predicted Ap 06 Sep-08 Sep 005-015\n",
        ))
        .unwrap();
        let ap = g.ap.expect("the estimated line is still readable");
        assert_eq!(ap.observed, None, "an unreadable value is not zero");
        assert_eq!(ap.estimated.map(|v| v.ap), Some(8));
        assert!(
            ap.predicted.is_empty(),
            "two values for three days cannot be assigned to days"
        );

        let g = parse_geomag(&geomag_with(
            "2026 Sep 05 2205 UTC",
            "Observed Ap 31 Feb 004\nEstimated Ap\nPredicted Ap 08 Sep-06 Sep 005-015-010\n",
        ))
        .unwrap();
        assert_eq!(g.ap, None, "nothing readable means no Ap section at all");
    }

    #[test]
    fn a_malformed_probability_table_never_invents_values() {
        // One row short a day, one over 100 %, one non-numeric: only the
        // well-formed row survives.
        let g = parse_geomag(&geomag_with(
            "2026 Sep 05 2205 UTC",
            "NOAA Geomagnetic Activity Probabilities 06 Sep-08 Sep\n\
             Active                15/40\nMinor storm           01/250/10\n\
             Moderate storm        01/xx/01\nStrong-Extreme storm  01/01/01\n",
        ))
        .unwrap();
        let p = g.activity_probabilities.unwrap();
        assert_eq!(p.rows.len(), 1);
        assert_eq!(p.rows[0].level, "Strong-Extreme storm");

        // An unreadable header leaves no days to attach rows to.
        let g = parse_geomag(&geomag_with(
            "2026 Sep 05 2205 UTC",
            "NOAA Geomagnetic Activity Probabilities soon\nActive                15/40/25\n",
        ))
        .unwrap();
        assert_eq!(g.activity_probabilities, None);

        // A header with no usable rows is not an empty-but-present table.
        let g = parse_geomag(&geomag_with(
            "2026 Sep 05 2205 UTC",
            "NOAA Geomagnetic Activity Probabilities 06 Sep-08 Sep\n",
        ))
        .unwrap();
        assert_eq!(g.activity_probabilities, None);
    }

    #[test]
    fn ap_and_probability_dates_roll_over_the_year_boundary_in_both_directions() {
        let g = parse_geomag(&geomag_with(
            "2026 Dec 31 2205 UTC",
            "Observed Ap 30 Dec 004\nEstimated Ap 31 Dec 008\n\
             Predicted Ap 01 Jan-03 Jan 005-015-010\n\n\
             NOAA Geomagnetic Activity Probabilities 01 Jan-03 Jan\nActive                15/40/25\n",
        ))
        .unwrap();
        let ap = g.ap.unwrap();
        assert_eq!(ap.observed.unwrap().date, day(2026, 12, 30));
        assert_eq!(ap.predicted[0].date, day(2027, 1, 1));
        assert_eq!(ap.predicted[2].date, day(2027, 1, 3));
        assert_eq!(g.activity_probabilities.unwrap().days[0], day(2027, 1, 1));

        // Issued on New Year's Day: the observed day is last year's.
        let g = parse_geomag(&geomag_with(
            "2027 Jan 01 2205 UTC",
            "Observed Ap 31 Dec 004\nEstimated Ap 01 Jan 008\n\
             Predicted Ap 02 Jan-04 Jan 005-015-010\n",
        ))
        .unwrap();
        let ap = g.ap.unwrap();
        assert_eq!(ap.observed.unwrap().date, day(2026, 12, 31));
        assert_eq!(ap.estimated.unwrap().date, day(2027, 1, 1));

        // A range straddling the boundary is contiguous.
        let g = parse_geomag(&geomag_with(
            "2026 Dec 30 2205 UTC",
            "Predicted Ap 31 Dec-02 Jan 005-015-010\n",
        ))
        .unwrap();
        let dates: Vec<_> = g.ap.unwrap().predicted.iter().map(|v| v.date).collect();
        assert_eq!(dates, [day(2026, 12, 31), day(2027, 1, 1), day(2027, 1, 2)]);
    }

    #[test]
    fn rationale_text_is_preserved_verbatim() {
        let f = parse_three_day(THREE_DAY).unwrap();
        assert!(f.rationale.as_ref().unwrap().contains("G1"));
    }

    #[test]
    fn a_product_without_a_table_is_an_error() {
        assert!(
            parse_three_day(":Product: 3-Day Forecast\n:Issued: 2026 Sep 06 1230 UTC\n").is_err()
        );
        assert!(parse_three_day("garbage").is_err());
    }
}
