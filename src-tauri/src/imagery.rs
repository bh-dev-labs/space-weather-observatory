//! Real solar imagery (spec §13A).
//!
//! Source: the Helioviewer API (<https://api.helioviewer.org/>), which serves
//! NASA SDO/AIA imagery together with each frame's **actual acquisition time**.
//! That timestamp is carried through and displayed; the application never
//! presents a current image as historical or vice versa, and never animates
//! different wavelengths as successive moments.

use base64::Engine;
use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::providers::{FetchError, Fetcher};

pub const API_BASE: &str = "https://api.helioviewer.org/v2";
pub const CREDIT: &str =
    "NASA/SDO and the AIA, EVE, and HMI science teams, via the Helioviewer Project";

/// A supported AIA passband. False-colour is stated explicitly: these are
/// extreme-ultraviolet images rendered in a conventional colour table, not
/// photographs of visible light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Passband {
    Aia193,
    Aia304,
}

impl Passband {
    pub const ALL: [Passband; 2] = [Passband::Aia193, Passband::Aia304];

    /// Helioviewer source id for the SDO/AIA channel.
    pub fn source_id(self) -> u32 {
        match self {
            Passband::Aia193 => 11,
            Passband::Aia304 => 13,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Passband::Aia193 => "SDO/AIA 193 Å",
            Passband::Aia304 => "SDO/AIA 304 Å",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Passband::Aia193 => {
                "Extreme ultraviolet at 193 Å, false colour. Shows the hot corona and coronal holes."
            }
            Passband::Aia304 => {
                "Extreme ultraviolet at 304 Å, false colour. Shows the chromosphere and transition region."
            }
        }
    }

    /// Provider-appropriate refresh: SDO/AIA frames appear at roughly this rate
    /// in the Helioviewer archive.
    pub fn refresh_seconds(self) -> i64 {
        600
    }
}

/// Metadata for one image, as reported by the provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SunImage {
    pub passband: Passband,
    pub label: String,
    pub description: String,
    /// The frame's own acquisition time, from the provider.
    pub acquired_at: DateTime<Utc>,
    /// When this application retrieved it.
    pub retrieved_at: DateTime<Utc>,
    pub provider_image_id: String,
    pub credit: String,
    pub source_url: String,
    /// `data:` URI of the rendered image. Kept out of the network layer so the
    /// webview never fetches a remote host itself.
    pub data_uri: String,
    /// False colour is always stated.
    pub false_colour: bool,
}

impl SunImage {
    pub fn age(&self, now: DateTime<Utc>) -> Duration {
        now - self.acquired_at
    }
}

#[derive(Debug, Deserialize)]
struct ClosestImage {
    id: String,
    date: String,
}

fn parse_provider_date(raw: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|n| Utc.from_utc_datetime(&n))
}

/// Longest provider image id accepted. Helioviewer ids are decimal integers
/// (currently nine digits); u64 needs at most twenty.
const MAX_IMAGE_ID_LEN: usize = 20;

/// Helioviewer image ids are decimal integers. The id is interpolated into the
/// download URL, so anything else — path separators, `&`, `#`, an `@` — is
/// refused rather than encoded, since no legitimate id ever contains it.
fn validate_image_id(id: &str) -> Result<&str, FetchError> {
    let ok =
        !id.is_empty() && id.len() <= MAX_IMAGE_ID_LEN && id.bytes().all(|b| b.is_ascii_digit());
    if ok {
        Ok(id)
    } else {
        Err(FetchError::Transport(format!(
            "unexpected Helioviewer image id {id:?}"
        )))
    }
}

/// Fetch the frame closest to `at` for one passband.
///
/// `at` is an explicit request time. Callers pass the wall clock for live
/// imagery and a replay instant for historical imagery, so a clock change can
/// never silently relabel an image.
pub async fn fetch_image(
    fetcher: &Fetcher,
    passband: Passband,
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<SunImage, FetchError> {
    let meta_url = format!(
        "{API_BASE}/getClosestImage/?date={}&sourceId={}",
        at.format("%Y-%m-%dT%H:%M:%SZ"),
        passband.source_id()
    );
    let body = fetcher.fetch_text(&meta_url).await?;
    let meta: ClosestImage = serde_json::from_str(&body)
        .map_err(|e| FetchError::Transport(format!("unexpected Helioviewer metadata: {e}")))?;
    let acquired_at = parse_provider_date(&meta.date).ok_or_else(|| {
        FetchError::Transport(format!("unparseable acquisition time {:?}", meta.date))
    })?;

    let image_url = format!(
        "{API_BASE}/downloadImage/?id={}&scale=8&x0=0&y0=0&width=768&height=768&display=true&watermark=true",
        validate_image_id(&meta.id)?
    );
    let bytes = fetcher.fetch_bytes(&image_url).await?;
    let mime = if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else {
        "image/png"
    };

    Ok(SunImage {
        passband,
        label: passband.label().to_string(),
        description: passband.description().to_string(),
        acquired_at,
        retrieved_at: now,
        provider_image_id: meta.id,
        credit: CREDIT.to_string(),
        source_url: image_url,
        data_uri: format!("data:{mime};base64,{}", base64_encode(&bytes)),
        false_colour: true,
    })
}

/// Bounds for a requested image sequence: enough to show real change over a
/// few hours without hammering the provider with a long backward scan.
pub const MIN_SEQUENCE_FRAMES: u32 = 2;
pub const MAX_SEQUENCE_FRAMES: u32 = 12;
pub const MIN_SEQUENCE_STEP_MINUTES: i64 = 10;
/// One day between frames is the widest spacing that still shows a sequence
/// rather than unrelated snapshots; it also keeps the arithmetic far from
/// overflow for any `end` the UI can request.
pub const MAX_SEQUENCE_STEP_MINUTES: i64 = 1440;

/// The explicit instants a sequence request resolves to, oldest first ending
/// at `end`. Kept separate from the network call so the spacing rule is
/// testable without a fetcher.
///
/// `frames` and `step_minutes` come from the webview and are clamped, not
/// trusted. Every subtraction is checked: an instant that cannot be
/// represented is skipped rather than allowed to panic the command.
pub fn sequence_instants(end: DateTime<Utc>, frames: u32, step_minutes: i64) -> Vec<DateTime<Utc>> {
    let frames = frames.clamp(MIN_SEQUENCE_FRAMES, MAX_SEQUENCE_FRAMES);
    let step_minutes = step_minutes.clamp(MIN_SEQUENCE_STEP_MINUTES, MAX_SEQUENCE_STEP_MINUTES);
    (0..frames)
        .rev()
        .filter_map(|i| {
            let minutes = step_minutes.checked_mul(i64::from(i))?;
            let offset = Duration::try_minutes(minutes)?;
            end.checked_sub_signed(offset)
        })
        .collect()
}

/// Standard (padded) base64, for the `data:` URI handed to the webview.
fn base64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passbands_have_distinct_source_ids_and_labels() {
        let ids: Vec<u32> = Passband::ALL.iter().map(|p| p.source_id()).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(Passband::Aia193.label().contains("193"));
        assert!(Passband::Aia304.label().contains("304"));
    }

    #[test]
    fn every_passband_states_that_the_colour_is_false_colour() {
        for p in Passband::ALL {
            assert!(p.description().contains("false colour"), "{:?}", p);
        }
    }

    #[test]
    fn provider_acquisition_times_parse_as_utc() {
        let t = parse_provider_date("2026-09-06 17:00:05").unwrap();
        assert_eq!(t.to_rfc3339(), "2026-09-06T17:00:05+00:00");
        assert!(parse_provider_date("not a date").is_none());
    }

    #[test]
    fn data_uri_encoding_is_standard_padded_base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFF, 0xD8, 0xFF]), "/9j/");
    }

    #[test]
    fn provider_image_ids_must_be_plain_decimal_integers() {
        assert_eq!(validate_image_id("123456789").unwrap(), "123456789");
        for bad in [
            "",
            "123&scale=1",
            "../other",
            "12#frag",
            "1 2",
            "١٢٣", // non-ASCII digits
            "123456789012345678901",
        ] {
            assert!(validate_image_id(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn image_age_is_measured_from_the_acquisition_time_not_the_download() {
        let acquired = Utc::now() - Duration::hours(2);
        let img = SunImage {
            passband: Passband::Aia193,
            label: "x".into(),
            description: "x".into(),
            acquired_at: acquired,
            retrieved_at: Utc::now(),
            provider_image_id: "1".into(),
            credit: CREDIT.into(),
            source_url: "https://api.helioviewer.org/".into(),
            data_uri: String::new(),
            false_colour: true,
        };
        let now = Utc::now();
        assert!(img.age(now) >= Duration::hours(2) - Duration::seconds(5));
    }

    #[test]
    fn imagery_hosts_are_on_the_allow_list() {
        crate::providers::check_host(API_BASE).unwrap();
    }

    #[test]
    fn sequence_instants_are_evenly_spaced_ending_exactly_at_the_requested_time() {
        let end = Utc::now();
        let instants = sequence_instants(end, 6, 30);
        assert_eq!(instants.len(), 6);
        assert_eq!(*instants.last().unwrap(), end);
        for pair in instants.windows(2) {
            assert_eq!(pair[1] - pair[0], Duration::minutes(30));
        }
    }

    #[test]
    fn sequence_frame_count_and_step_are_clamped_not_silently_ignored() {
        let end = Utc::now();
        assert_eq!(
            sequence_instants(end, 0, 30).len(),
            MIN_SEQUENCE_FRAMES as usize
        );
        assert_eq!(
            sequence_instants(end, 999, 30).len(),
            MAX_SEQUENCE_FRAMES as usize
        );
        let instants = sequence_instants(end, 2, 1);
        assert_eq!(
            instants[1] - instants[0],
            Duration::minutes(MIN_SEQUENCE_STEP_MINUTES)
        );
        let instants = sequence_instants(end, 2, 1_000_000);
        assert_eq!(
            instants[1] - instants[0],
            Duration::minutes(MAX_SEQUENCE_STEP_MINUTES)
        );
    }

    #[test]
    fn hostile_step_values_cannot_panic_the_sequence() {
        let end = Utc::now();
        for step in [i64::MIN, -1, 0, i64::MAX] {
            let instants = sequence_instants(end, MAX_SEQUENCE_FRAMES, step);
            assert_eq!(instants.len(), MAX_SEQUENCE_FRAMES as usize);
            assert_eq!(*instants.last().unwrap(), end);
            assert!(instants.windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn instants_before_the_representable_range_are_skipped_not_panicked() {
        // An `end` so early that stepping back falls off chrono's range: the
        // unrepresentable frames are dropped, the rest (including `end`) kept.
        let end = DateTime::<Utc>::MIN_UTC + Duration::minutes(MAX_SEQUENCE_STEP_MINUTES);
        let instants = sequence_instants(end, MAX_SEQUENCE_FRAMES, MAX_SEQUENCE_STEP_MINUTES);
        assert_eq!(instants.len(), 2);
        assert_eq!(*instants.last().unwrap(), end);
    }
}
