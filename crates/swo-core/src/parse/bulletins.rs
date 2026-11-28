//! SWPC alerts, watches and warnings.
//!
//! Source: <https://services.swpc.noaa.gov/products/alerts.json>, described at
//! <https://www.spaceweather.gov/products/alerts-watches-and-warnings>.
//!
//! Each entry carries a fixed-format text body. This module extracts the
//! structured fields SWPC actually prints and derives a status at a given
//! evaluation time. Rules enforced here (spec §13A):
//!
//! - A warning stops being active when its stated validity passes.
//! - A watch prints no `Valid To`; it covers the UTC days named on its
//!   `Highest Storm Level Predicted by Day` line and expires when the last of
//!   them ends.
//! - `CANCEL WARNING` / `CANCEL WATCH` and `EXTENDED WARNING` bodies reference
//!   the serial number they act on; that reference is honoured.
//! - `THIS SUPERSEDES ANY/ALL PRIOR WATCHES IN EFFECT` supersedes every
//!   earlier geomagnetic watch, whatever its level (`WATA20`, `WATA30`, ...).
//! - ALERT / SUMMARY bodies state no validity window and are recorded as
//!   point-in-time `Issued` records, never as conditions "in effect".
//! - A missing bulletin is never evidence of quiet conditions.

use super::{ParseError, date_near_issue, month_number, parse_swpc_time};
use crate::model::{ForecastRecord, ForecastStatus, NoaaScale, ScaleDomain};
use chrono::{DateTime, Days, NaiveTime, Utc};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

pub const URL: &str = "https://services.swpc.noaa.gov/products/alerts.json";
pub const PAGE_URL: &str = "https://www.spaceweather.gov/products/alerts-watches-and-warnings";

#[derive(Debug, Deserialize)]
struct RawAlert {
    product_id: String,
    issue_datetime: String,
    message: String,
}

/// Structured fields lifted out of a bulletin body.
#[derive(Debug, Clone, PartialEq)]
pub struct Bulletin {
    pub product_id: String,
    /// SWPC "Space Weather Message Code", e.g. `WATA20`.
    pub message_code: Option<String>,
    pub serial: Option<String>,
    pub issued_at: DateTime<Utc>,
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_to: Option<DateTime<Utc>>,
    pub headline: String,
    pub kind: BulletinKind,
    pub scale: Option<NoaaScale>,
    /// Serial number this bulletin cancels, if it is a cancellation.
    pub cancels_serial: Option<String>,
    /// Serial number this bulletin extends/replaces, if it is an extension.
    pub extends_serial: Option<String>,
    pub supersedes_prior: bool,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulletinKind {
    Watch,
    Warning,
    Alert,
    Summary,
    Cancellation,
    Other,
}

fn field<'a>(body: &'a str, prefix: &str) -> Option<&'a str> {
    body.lines()
        .find(|l| l.trim_start().starts_with(prefix))
        .map(|l| l.trim_start()[prefix.len()..].trim())
        .filter(|s| !s.is_empty())
}

fn scale_token(token: &str) -> Option<NoaaScale> {
    let mut chars = token.chars();
    let domain = match chars.next()? {
        'G' => ScaleDomain::G,
        'R' => ScaleDomain::R,
        'S' => ScaleDomain::S,
        _ => return None,
    };
    let level: u8 = chars.next()?.to_digit(10)? as u8;
    if level > 5 || chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(NoaaScale { domain, level })
}

/// Read the level SWPC itself prints. Two shapes occur, both provider
/// statements: an explicit `NOAA Scale: S1 - Minor` field, and the
/// `Category G1 Predicted` phrasing used in watch/warning headlines. Nothing
/// here derives a level from measurements.
fn parse_scale(body: &str) -> Option<NoaaScale> {
    if let Some(line) = body
        .lines()
        .map(|l| l.trim())
        .find(|l| l.to_ascii_lowercase().starts_with("noaa scale:"))
        && let Some(s) = line
            .split(':')
            .nth(1)
            .and_then(|v| v.split_whitespace().next())
            .and_then(scale_token)
    {
        return Some(s);
    }
    // "WATCH: Geomagnetic Storm Category G1 Predicted"
    let toks: Vec<&str> = body.split_whitespace().collect();
    for w in toks.windows(2) {
        if w[0].eq_ignore_ascii_case("category")
            && let Some(s) = scale_token(w[1])
        {
            return Some(s);
        }
    }
    None
}

/// Headline shown when a body has neither a recognised keyword line nor any
/// colon-free line to fall back on.
const PLACEHOLDER_HEADLINE: &str = "Space weather bulletin";

fn headline(body: &str) -> String {
    // The first line beginning with a recognised keyword is the human headline.
    // Compound keywords come before the bare word they end in, so that the
    // list still reads correctly if the match is ever loosened from "line
    // starts with" to "line contains".
    const KEYS: [&str; 11] = [
        "CANCEL WATCH:",
        "CANCEL WARNING:",
        "CANCEL ALERT:",
        "CANCEL SUMMARY:",
        "EXTENDED WARNING:",
        "EXTENDED ALERT:",
        "CONTINUED ALERT:",
        "WATCH:",
        "WARNING:",
        "ALERT:",
        "SUMMARY:",
    ];
    body.lines()
        .map(|l| l.trim())
        .find(|l| KEYS.iter().any(|k| l.starts_with(k)))
        .map(|l| l.to_string())
        .unwrap_or_else(|| {
            body.lines()
                .map(|l| l.trim())
                .find(|l| !l.is_empty() && !l.contains(':'))
                .unwrap_or(PLACEHOLDER_HEADLINE)
                .to_string()
        })
}

fn kind_of(headline: &str) -> BulletinKind {
    let h = headline.to_ascii_uppercase();
    if h.starts_with("CANCEL") {
        BulletinKind::Cancellation
    } else if h.starts_with("WATCH") {
        BulletinKind::Watch
    } else if h.contains("WARNING") {
        BulletinKind::Warning
    } else if h.starts_with("ALERT")
        || h.starts_with("CONTINUED ALERT")
        || h.starts_with("EXTENDED ALERT")
    {
        // A continued/extended alert restates an observed condition; like the
        // original it is a point-in-time record with no validity window.
        BulletinKind::Alert
    } else if h.starts_with("SUMMARY") {
        BulletinKind::Summary
    } else {
        BulletinKind::Other
    }
}

/// End of the period a watch covers.
///
/// A watch has no `Valid To` field. Its period is the UTC days named on the
/// line after `Highest Storm Level Predicted by Day:`, e.g.
/// `Sep 06:  None (Below G1)   Sep 07:  None (Below G1)   Sep 08:  G1 (Minor)`.
/// The watch stops being in effect when the last named day ends, so this is
/// 00:00 UTC of the following day. The days carry no year; it comes from the
/// issue time, rolling over New Year the same way the forecast tables do.
///
/// `None` when the line is absent or names no readable day: the period is
/// then unknown, and no end is invented for it.
fn watch_period_end(body: &str, issued_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut lines = body.lines().map(str::trim);
    lines.find(|l| l.starts_with("Highest Storm Level Predicted by Day:"))?;
    let days_line = lines.next()?;
    let toks: Vec<&str> = days_line.split_whitespace().collect();
    let last_day = toks
        .windows(2)
        .filter_map(|w| {
            // Only `Mon DD:` introduces a day; the colon keeps a level
            // description from ever being read as a date.
            let day = w[1].strip_suffix(':')?.parse::<u32>().ok()?;
            date_near_issue(month_number(w[0])?, day, issued_at.date_naive())
        })
        .max()?;
    let next_midnight = last_day.checked_add_days(Days::new(1))?;
    Some(next_midnight.and_time(NaiveTime::MIN).and_utc())
}

/// Parse one bulletin body plus its envelope timestamp.
pub fn parse_one(
    product_id: &str,
    issue_datetime: &str,
    message: &str,
) -> Result<Bulletin, ParseError> {
    // Bodies use CRLF; normalize so line prefixes match.
    let body = message.replace("\r\n", "\n").replace('\r', "\n");
    // Prefer the body's own "Issue Time" over the envelope when both exist:
    // the body is the provider's own statement of issuance.
    let issued_at = match field(&body, "Issue Time:") {
        Some(raw) => parse_swpc_time(raw.trim_end_matches(" UTC"))?,
        None => parse_swpc_time(issue_datetime)?,
    };
    let valid_from = field(&body, "Valid From:")
        .map(|s| parse_swpc_time(s.trim_end_matches(" UTC")))
        .transpose()?;
    let valid_to = field(&body, "Now Valid Until:")
        .or_else(|| field(&body, "Valid To:"))
        .or_else(|| field(&body, "Valid Until:"))
        .map(|s| parse_swpc_time(s.trim_end_matches(" UTC")))
        .transpose()?;

    let head = headline(&body);
    let kind = kind_of(&head);
    let valid_to = match kind {
        BulletinKind::Watch => valid_to.or_else(|| watch_period_end(&body, issued_at)),
        _ => valid_to,
    };
    Ok(Bulletin {
        product_id: product_id.to_string(),
        message_code: field(&body, "Space Weather Message Code:").map(str::to_string),
        serial: field(&body, "Serial Number:").map(str::to_string),
        issued_at,
        valid_from,
        valid_to,
        kind,
        headline: head,
        scale: parse_scale(&body),
        cancels_serial: field(&body, "Cancel Serial Number:").map(str::to_string),
        extends_serial: field(&body, "Extension to Serial Number:").map(str::to_string),
        supersedes_prior: body.to_ascii_uppercase().contains("THIS SUPERSEDES"),
        text: body,
    })
}

pub fn parse(payload: &str) -> Result<Vec<Bulletin>, ParseError> {
    let rows: Vec<RawAlert> = serde_json::from_str(payload)?;
    if rows.is_empty() {
        return Err(ParseError::Empty("alerts"));
    }
    rows.iter()
        .map(|r| parse_one(&r.product_id, &r.issue_datetime, &r.message))
        .collect()
}

/// Decide each bulletin's status at `now`, using the whole set so that
/// cancellations, extensions and supersessions can be honoured.
pub fn resolve_statuses(bulletins: &[Bulletin], now: DateTime<Utc>) -> Vec<ForecastRecord> {
    // Index the references once so each bulletin is a set lookup rather than
    // a scan of the whole list.
    let cancels: HashSet<(String, &str)> = bulletins
        .iter()
        .filter(|o| o.kind == BulletinKind::Cancellation)
        .filter_map(|o| Some((o.message_code_family(), o.cancels_serial.as_deref()?)))
        .collect();
    let extends: HashSet<(String, &str)> = bulletins
        .iter()
        .filter_map(|o| Some((o.message_code_family(), o.extends_serial.as_deref()?)))
        .collect();
    // Latest issue time of a superseding watch, per watch family.
    let mut superseding_watch: HashMap<String, DateTime<Utc>> = HashMap::new();
    for o in bulletins
        .iter()
        .filter(|o| o.kind == BulletinKind::Watch && o.supersedes_prior)
    {
        superseding_watch
            .entry(o.watch_family())
            .and_modify(|t| *t = (*t).max(o.issued_at))
            .or_insert(o.issued_at);
    }

    let mut out = Vec::with_capacity(bulletins.len());
    for b in bulletins {
        let family = b.message_code_family();
        let cancelled = b
            .serial
            .as_deref()
            .is_some_and(|serial| cancels.contains(&(family.clone(), serial)));
        let extended = b
            .serial
            .as_deref()
            .is_some_and(|serial| extends.contains(&(family.clone(), serial)));
        let superseded_by_later_watch = b.kind == BulletinKind::Watch
            && superseding_watch
                .get(&b.watch_family())
                .is_some_and(|latest| *latest > b.issued_at);

        let status = if cancelled {
            ForecastStatus::Cancelled
        } else if extended || superseded_by_later_watch {
            ForecastStatus::Superseded
        } else {
            match (b.valid_from, b.valid_to) {
                (_, Some(to)) if now > to => ForecastStatus::Expired,
                (Some(from), _) if now < from => ForecastStatus::Active, // issued ahead of its window
                (_, Some(_)) => ForecastStatus::Active,
                // No validity window stated: a point-in-time record, except
                // a watch whose covered days could not be read. That one is
                // still a watch in effect, ended only by a later watch or a
                // cancellation.
                (_, None) => match b.kind {
                    BulletinKind::Watch => ForecastStatus::Active,
                    _ => ForecastStatus::Issued,
                },
            }
        };

        out.push(ForecastRecord {
            provider: "NOAA SWPC".into(),
            product_id: b
                .message_code
                .clone()
                .unwrap_or_else(|| b.product_id.clone()),
            serial: b.serial.clone(),
            issued_at: b.issued_at,
            valid_from: b.valid_from,
            valid_to: b.valid_to,
            text: b.text.clone(),
            headline: b.headline.clone(),
            scale: b.scale,
            status,
            source_url: PAGE_URL.to_string(),
        });
    }
    out
}

impl Bulletin {
    /// Message codes share a family prefix across alert/warning/summary
    /// variants (e.g. `WARPX1` / `EXTPX1`). Cancellations and extensions apply
    /// within a family, so compare on the trailing product token.
    fn message_code_family(&self) -> String {
        match &self.message_code {
            // `get` rather than a byte slice: a non-ASCII code must not panic
            // on a char boundary.
            Some(code) => code
                .get(3..)
                .filter(|s| !s.is_empty())
                .unwrap_or(code)
                .to_string(),
            None => self.product_id.clone(),
        }
    }

    /// Scope of `THIS SUPERSEDES ANY/ALL PRIOR WATCHES IN EFFECT`.
    ///
    /// Geomagnetic watches are issued under one code per predicted level
    /// (`WATA20` for G1, `WATA30` for G2, ...), and the statement means all of
    /// them: a later G1 watch replaces an earlier G2 watch. So every `WATA*`
    /// code is one family here, unlike cancellations and extensions, which
    /// name a serial number that is only unique within a single code.
    fn watch_family(&self) -> String {
        match &self.message_code {
            Some(code) if code.starts_with("WATA") => "WATA".to_string(),
            _ => self.message_code_family(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const ALERTS: &str = include_str!("../../../../fixtures/captured/alerts.json");

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn captured_bulletins_all_parse() {
        let b = parse(ALERTS).unwrap();
        assert!(b.len() > 10);
        assert!(b.iter().all(|x| !x.headline.is_empty()));
        assert!(
            b.iter().all(|x| x.serial.is_some()),
            "every SWPC bulletin has a serial"
        );
    }

    #[test]
    fn watch_extracts_code_serial_and_supersede_marker() {
        let b = parse(ALERTS).unwrap();
        let watch = b
            .iter()
            .find(|x| x.kind == BulletinKind::Watch)
            .expect("fixture has a watch");
        assert!(watch.message_code.as_deref().unwrap().starts_with("WAT"));
        assert!(
            watch.supersedes_prior,
            "the fixture watch supersedes prior watches"
        );
        assert_eq!(
            watch.scale,
            Some(NoaaScale {
                domain: ScaleDomain::G,
                level: 1
            })
        );
    }

    #[test]
    fn extended_warning_records_its_validity_window_and_the_serial_it_extends() {
        let b = parse(ALERTS).unwrap();
        let ext = b
            .iter()
            .find(|x| x.extends_serial.is_some())
            .expect("fixture has an extended warning");
        assert!(ext.valid_from.is_some() && ext.valid_to.is_some());
        assert!(ext.valid_to.unwrap() > ext.valid_from.unwrap());
    }

    #[test]
    fn an_expired_warning_never_reads_as_current() {
        let b = parse(ALERTS).unwrap();
        // Evaluate far in the future: nothing with a validity window is active.
        let recs = resolve_statuses(&b, at(2030, 1, 1, 0, 0));
        assert!(
            recs.iter()
                .filter(|r| r.valid_to.is_some())
                .all(|r| r.status != ForecastStatus::Active),
            "a stated validity window must expire"
        );
    }

    #[test]
    fn a_cancelled_warning_is_marked_cancelled_not_active() {
        let b = parse(ALERTS).unwrap();
        let cancel = b
            .iter()
            .find(|x| x.kind == BulletinKind::Cancellation)
            .expect("fixture has a cancellation");
        let target = cancel.cancels_serial.clone().unwrap();
        let recs = resolve_statuses(&b, cancel.issued_at);
        let cancelled = recs
            .iter()
            .find(|r| r.serial.as_ref() == Some(&target) && r.product_id.starts_with("WAR"))
            .expect("the cancelled warning is present in the fixture");
        assert_eq!(cancelled.status, ForecastStatus::Cancelled);
    }

    fn watch_body(code: &str, serial: u32, issued: &str, days: &str, supersedes: bool) -> String {
        let supersede = if supersedes {
            "THIS SUPERSEDES ANY/ALL PRIOR WATCHES IN EFFECT\n"
        } else {
            ""
        };
        format!(
            "Space Weather Message Code: {code}\r\nSerial Number: {serial}\r\nIssue Time: {issued} UTC\r\n\r\n\
             WATCH: Geomagnetic Storm Category G1 Predicted \nHighest Storm Level Predicted by Day:\n\
             {days}\n{supersede}Comment: \r\n"
        )
    }

    fn watch(code: &str, serial: u32, issued: &str, days: &str, supersedes: bool) -> Bulletin {
        let body = watch_body(code, serial, issued, days, supersedes);
        parse_one("TEST", "2026-01-01 00:00:00.000", &body).unwrap()
    }

    #[test]
    fn no_captured_watch_is_active_after_its_last_covered_day() {
        let b = parse(ALERTS).unwrap();
        let now = at(2026, 9, 6, 18, 5);
        let recs = resolve_statuses(&b, now);
        let watches: Vec<_> = recs
            .iter()
            .filter(|r| r.headline.starts_with("WATCH:"))
            .collect();
        assert!(watches.len() >= 4, "fixture has several watches");
        for w in &watches {
            let to = w
                .valid_to
                .unwrap_or_else(|| panic!("watch {:?} has no covered period", w.serial));
            assert!(
                w.status != ForecastStatus::Active || now <= to,
                "watch {} {:?} covering up to {to} is still active at {now}",
                w.product_id,
                w.serial
            );
        }
        // The G2 watch for Aug 27-29 is the one that used to stay active.
        let g2 = watches
            .iter()
            .find(|w| w.product_id == "WATA30")
            .expect("fixture has the WATA30 watch");
        assert_eq!(g2.valid_to, Some(at(2026, 8, 30, 0, 0)));
        assert_ne!(g2.status, ForecastStatus::Active);
        // Only the watch issued that morning for Sep 06-08 is in effect.
        let active: Vec<_> = watches
            .iter()
            .filter(|w| w.status == ForecastStatus::Active)
            .map(|w| w.serial.as_deref())
            .collect();
        assert_eq!(active, [Some("1122")]);
    }

    #[test]
    fn a_watch_expires_when_its_last_named_utc_day_ends() {
        let days = "Aug 27:  G1 (Minor)   Aug 28:  G2 (Moderate)   Aug 29:  G2 (Moderate)   ";
        let w = watch("WATA30", 280, "2026 Aug 26 1636", days, true);
        assert_eq!(w.valid_from, None, "a watch states no start");
        assert_eq!(w.valid_to, Some(at(2026, 8, 30, 0, 0)));
        // Alone, so nothing but the covered period can end it.
        let set = vec![w];
        let status = |now| resolve_statuses(&set, now)[0].status;
        assert_eq!(status(at(2026, 8, 26, 17, 0)), ForecastStatus::Active);
        assert_eq!(status(at(2026, 8, 29, 23, 59)), ForecastStatus::Active);
        assert_eq!(status(at(2026, 8, 30, 0, 1)), ForecastStatus::Expired);
        assert_eq!(status(at(2026, 9, 6, 18, 5)), ForecastStatus::Expired);
    }

    #[test]
    fn a_watch_issued_in_december_for_january_days_ends_in_the_new_year() {
        let days = "Dec 31:  None (Below G1)   Jan 01:  G1 (Minor)   Jan 02:  G1 (Minor)   ";
        let w = watch("WATA20", 9, "2026 Dec 30 1200", days, false);
        assert_eq!(w.valid_to, Some(at(2027, 1, 3, 0, 0)));
    }

    #[test]
    fn a_watch_with_an_unreadable_day_line_gets_no_invented_period() {
        let w = watch("WATA20", 9, "2026 Sep 06 1212", "to be advised", false);
        assert_eq!(w.valid_to, None);
        let recs = resolve_statuses(&[w], at(2026, 9, 6, 18, 0));
        assert_eq!(recs[0].status, ForecastStatus::Active);

        // A level description is never mistaken for a date.
        let w = watch(
            "WATA20",
            9,
            "2026 Sep 06 1212",
            "May 40:  G1   Sep 31:  G1",
            false,
        );
        assert_eq!(w.valid_to, None);
    }

    #[test]
    fn a_later_watch_supersedes_prior_watches_of_every_geomagnetic_level() {
        let g2 = watch(
            "WATA30",
            280,
            "2026 Sep 05 1636",
            "Sep 06:  G1 (Minor)   Sep 07:  G2 (Moderate)   Sep 08:  G2 (Moderate)",
            true,
        );
        let g1 = watch(
            "WATA20",
            1122,
            "2026 Sep 06 1212",
            "Sep 06:  None (Below G1)   Sep 07:  None (Below G1)   Sep 08:  G1 (Minor)",
            true,
        );
        // Both still inside their covered days, so only supersession can
        // retire the G2 watch.
        let recs = resolve_statuses(&[g2, g1], at(2026, 9, 6, 18, 5));
        assert_eq!(recs[0].status, ForecastStatus::Superseded);
        assert_eq!(recs[1].status, ForecastStatus::Active);
    }

    #[test]
    fn a_cancelled_watch_is_marked_cancelled() {
        let b = parse(ALERTS).unwrap();
        let cancel = b
            .iter()
            .find(|x| x.headline.starts_with("CANCEL WATCH:"))
            .expect("fixture has a watch cancellation");
        assert_eq!(cancel.kind, BulletinKind::Cancellation);
        assert_eq!(cancel.cancels_serial.as_deref(), Some("1119"));
        assert_eq!(
            cancel.valid_to, None,
            "a cancellation covers no period of its own"
        );

        for now in [cancel.issued_at, at(2026, 9, 6, 18, 5)] {
            let recs = resolve_statuses(&b, now);
            let target = recs
                .iter()
                .find(|r| r.product_id == "WATA20" && r.serial.as_deref() == Some("1119"))
                .expect("the cancelled watch is present in the fixture");
            assert_eq!(target.status, ForecastStatus::Cancelled);
            let notice = recs
                .iter()
                .find(|r| r.serial.as_deref() == Some("1120"))
                .unwrap();
            assert_eq!(notice.status, ForecastStatus::Issued);
        }
    }

    #[test]
    fn a_cancellation_only_reaches_the_serial_of_its_own_message_code() {
        // Serial numbers are per code: cancelling WATA20 #7 leaves WATA30 #7 alone.
        let days = "Sep 06:  G1 (Minor)   Sep 07:  G1 (Minor)   Sep 08:  G1 (Minor)";
        let g1 = watch("WATA20", 7, "2026 Sep 05 1200", days, false);
        let g2 = watch("WATA30", 7, "2026 Sep 05 1300", days, false);
        let cancel = parse_one(
            "TEST",
            "2026-09-06 12:00:00.000",
            "Space Weather Message Code: WATA20\nSerial Number: 8\nIssue Time: 2026 Sep 06 1200 UTC\n\nCANCEL WATCH: Geomagnetic Storm Category G1 Predicted\nCancel Serial Number: 7\n",
        )
        .unwrap();
        let recs = resolve_statuses(&[g1, g2, cancel], at(2026, 9, 6, 13, 0));
        assert_eq!(recs[0].status, ForecastStatus::Cancelled);
        assert_eq!(recs[1].status, ForecastStatus::Active);
    }

    #[test]
    fn headlines_come_from_the_keyword_line_not_a_comment_or_the_placeholder() {
        let b = parse(ALERTS).unwrap();
        assert!(
            b.iter().all(|x| x.headline != "CME arrival 11AUG"),
            "a forecaster comment is not a headline"
        );
        assert!(b.iter().all(|x| x.headline != PLACEHOLDER_HEADLINE));
        assert!(
            b.iter().all(|x| x.kind != BulletinKind::Other),
            "every captured bulletin is of a recognised kind"
        );

        let continued: Vec<_> = b
            .iter()
            .filter(|x| x.text.contains("CONTINUED ALERT:"))
            .collect();
        assert!(!continued.is_empty(), "fixture has continued alerts");
        for c in continued {
            assert_eq!(
                c.headline,
                "CONTINUED ALERT: Electron 2MeV Integral Flux exceeded 1,000pfu"
            );
            assert_eq!(c.kind, BulletinKind::Alert);
        }
    }

    #[test]
    fn every_bulletin_keyword_maps_to_its_kind() {
        let cases = [
            ("WATCH: x", BulletinKind::Watch),
            ("WARNING: x", BulletinKind::Warning),
            ("EXTENDED WARNING: x", BulletinKind::Warning),
            ("ALERT: x", BulletinKind::Alert),
            ("CONTINUED ALERT: x", BulletinKind::Alert),
            ("EXTENDED ALERT: x", BulletinKind::Alert),
            ("SUMMARY: x", BulletinKind::Summary),
            ("CANCEL WATCH: x", BulletinKind::Cancellation),
            ("CANCEL WARNING: x", BulletinKind::Cancellation),
            ("CANCEL ALERT: x", BulletinKind::Cancellation),
            ("CANCEL SUMMARY: x", BulletinKind::Cancellation),
        ];
        for (line, kind) in cases {
            let body = format!(
                "Serial Number: 1\nIssue Time: 2026 Sep 06 1200 UTC\n\n{line}\nfree text comment\n"
            );
            let b = parse_one("TEST", "2026-09-06 12:00:00.000", &body).unwrap();
            assert_eq!(b.headline, line, "the whole keyword line is the headline");
            assert_eq!(b.kind, kind, "{line}");
        }
    }

    #[test]
    fn continued_alerts_are_point_in_time_records() {
        let b = parse(ALERTS).unwrap();
        let recs = resolve_statuses(&b, at(2026, 9, 6, 18, 5));
        assert!(
            recs.iter()
                .filter(|r| r.headline.starts_with("CONTINUED ALERT:"))
                .all(|r| r.status == ForecastStatus::Issued)
        );
    }

    #[test]
    fn point_in_time_alerts_are_issued_records_not_conditions_in_effect() {
        let b = parse(ALERTS).unwrap();
        let recs = resolve_statuses(&b, at(2026, 9, 6, 18, 0));
        let alert = recs
            .iter()
            .find(|r| r.headline.starts_with("ALERT:"))
            .expect("fixture has alerts");
        assert_eq!(alert.status, ForecastStatus::Issued);
    }

    #[test]
    fn scale_labels_come_only_from_the_bulletin_text() {
        let b = parse_one(
            "TEST",
            "2026-09-06 12:00:00.000",
            "Space Weather Message Code: WATA20\r\nSerial Number: 1\r\nIssue Time: 2026 Sep 06 1200 UTC\r\n\r\nWATCH: Geomagnetic Storm Category G2 Predicted\r\n",
        )
        .unwrap();
        assert_eq!(
            b.scale,
            Some(NoaaScale {
                domain: ScaleDomain::G,
                level: 2
            }),
            "SWPC's own `Category G2` phrasing is a provider statement"
        );

        // A level the application would have to infer is never produced.
        let derived = parse_one(
            "TEST",
            "2026-09-06 12:00:00.000",
            "Serial Number: 1\nIssue Time: 2026 Sep 06 1200 UTC\n\nALERT: Solar wind speed above 700 km/s\n",
        )
        .unwrap();
        assert_eq!(
            derived.scale, None,
            "no level is inferred from a measurement"
        );
    }

    #[test]
    fn a_body_issue_time_wins_over_the_envelope() {
        let b = parse_one(
            "TEST",
            "2026-09-06 23:59:59.000",
            "Space Weather Message Code: WARK04\nSerial Number: 5\nIssue Time: 2026 Sep 06 1200 UTC\n\nWARNING: Geomagnetic K-index of 4 expected\nValid From: 2026 Sep 06 1200 UTC\nNow Valid Until: 2026 Sep 06 1800 UTC\n",
        )
        .unwrap();
        assert_eq!(b.issued_at, at(2026, 9, 6, 12, 0));
        assert_eq!(b.valid_to, Some(at(2026, 9, 6, 18, 0)));
    }

    #[test]
    fn validity_boundaries_are_exact() {
        let b = parse_one(
            "TEST",
            "2026-09-06 12:00:00.000",
            "Serial Number: 5\nIssue Time: 2026 Sep 06 1200 UTC\n\nWARNING: test\nValid From: 2026 Sep 06 1200 UTC\nNow Valid Until: 2026 Sep 06 1800 UTC\n",
        )
        .unwrap();
        let set = vec![b];
        assert_eq!(
            resolve_statuses(&set, at(2026, 9, 6, 18, 0))[0].status,
            ForecastStatus::Active
        );
        assert_eq!(
            resolve_statuses(&set, at(2026, 9, 6, 18, 1))[0].status,
            ForecastStatus::Expired
        );
    }

    #[test]
    fn a_malformed_payload_is_an_error_not_silence() {
        assert!(parse("[]").is_err());
        assert!(parse("not json").is_err());
    }

    #[test]
    fn a_non_ascii_message_code_does_not_panic_when_resolving_statuses() {
        // Byte 3 of "WA\u{e9}20" falls inside the two-byte "\u{e9}"; a byte slice
        // at 3 would panic on a non-char-boundary. A cancellation referencing
        // the serial forces the family comparison to run.
        let warning = parse_one(
            "TEST",
            "2026-09-06 12:00:00.000",
            "Space Weather Message Code: WA\u{e9}20\nSerial Number: 7\nIssue Time: 2026 Sep 06 1200 UTC\n\nWARNING: test\nValid From: 2026 Sep 06 1200 UTC\nValid To: 2026 Sep 06 1800 UTC\n",
        )
        .unwrap();
        let cancel = parse_one(
            "TEST",
            "2026-09-06 13:00:00.000",
            "Space Weather Message Code: WA\u{e9}20\nSerial Number: 8\nIssue Time: 2026 Sep 06 1300 UTC\n\nCANCEL WARNING: test\nCancel Serial Number: 7\n",
        )
        .unwrap();
        assert_eq!(warning.message_code.as_deref(), Some("WA\u{e9}20"));
        let recs = resolve_statuses(&[warning, cancel], at(2026, 9, 6, 13, 0));
        assert_eq!(recs[0].status, ForecastStatus::Cancelled);
    }
}
