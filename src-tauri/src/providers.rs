//! Network acquisition, centralized in the backend (spec §10).
//!
//! Rules implemented here:
//! - Outbound hosts are restricted to an allow-list; the UI cannot ask for an
//!   arbitrary URL. The same rule is applied to every redirect hop, and the
//!   client refuses plain HTTP everywhere, so a provider redirect cannot lead
//!   the application off the allow-list or downgrade the connection.
//! - Every request has a bounded timeout and a documented poll cadence, and
//!   response bodies are read under a size cap so a misbehaving provider cannot
//!   exhaust memory.
//! - Concurrent requests for the same product are coalesced.
//! - Failures preserve last-known-good data and back off; retries are not
//!   attempted aggressively while offline.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use swo_core::parse;
use tokio::sync::Mutex;

/// Hosts this application is allowed to contact. Anything else is refused
/// before a request is made.
pub const ALLOWED_HOSTS: [&str; 3] = [
    "services.swpc.noaa.gov",
    "api.helioviewer.org",
    "sdo.gsfc.nasa.gov",
];

/// Most redirect hops followed for one request. Providers occasionally move a
/// product once; a longer chain is not something this application expects.
pub const MAX_REDIRECTS: usize = 5;

/// Largest text/JSON product body accepted. The biggest real product (the
/// OVATION aurora grid) is a few megabytes; this leaves generous headroom.
pub const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;

/// Largest image body accepted. A 768×768 Helioviewer frame is well under 1 MiB.
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

pub const USER_AGENT: &str = concat!(
    "SpaceWeatherObservatory/",
    env!("CARGO_PKG_VERSION"),
    " (local desktop application; contact via repository)"
);

/// A product this application polls, with its documented cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Product {
    SolarWindPlasma,
    SolarWindMag,
    GoesXray,
    GoesInstrumentSources,
    PlanetaryKp,
    PlanetaryKpForecast,
    NoaaScales,
    Alerts,
    Aurora,
    ThreeDayForecast,
    ThreeDayGeomagForecast,
    SolarCycleObserved,
    SolarCyclePredicted,
}

impl Product {
    pub const ALL: [Product; 13] = [
        Product::SolarWindPlasma,
        Product::SolarWindMag,
        Product::GoesXray,
        Product::GoesInstrumentSources,
        Product::PlanetaryKp,
        Product::PlanetaryKpForecast,
        Product::NoaaScales,
        Product::Alerts,
        Product::Aurora,
        Product::ThreeDayForecast,
        Product::ThreeDayGeomagForecast,
        Product::SolarCycleObserved,
        Product::SolarCyclePredicted,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Product::SolarWindPlasma => "rtsw_wind_1m",
            Product::SolarWindMag => "rtsw_mag_1m",
            Product::GoesXray => "goes_xrays_1day",
            Product::GoesInstrumentSources => "goes_instrument_sources",
            Product::PlanetaryKp => "planetary_k_index",
            Product::PlanetaryKpForecast => "planetary_k_index_forecast",
            Product::NoaaScales => "noaa_scales",
            Product::Alerts => "alerts",
            Product::Aurora => "ovation_aurora_latest",
            Product::ThreeDayForecast => "three_day_forecast",
            Product::ThreeDayGeomagForecast => "three_day_geomag_forecast",
            Product::SolarCycleObserved => "solar_cycle_observed",
            Product::SolarCyclePredicted => "solar_cycle_predicted",
        }
    }

    pub fn url(self) -> &'static str {
        match self {
            Product::SolarWindPlasma => parse::rtsw::WIND_URL,
            Product::SolarWindMag => parse::rtsw::MAG_URL,
            Product::GoesXray => parse::goes::PRIMARY_XRAYS_1DAY_URL,
            Product::GoesInstrumentSources => parse::goes::INSTRUMENT_SOURCES_URL,
            Product::PlanetaryKp => parse::kp::KP_URL,
            Product::PlanetaryKpForecast => parse::kp::KP_FORECAST_URL,
            Product::NoaaScales => parse::scales::URL,
            Product::Alerts => parse::bulletins::URL,
            Product::Aurora => parse::ovation::URL,
            Product::ThreeDayForecast => parse::forecast_text::THREE_DAY_URL,
            Product::ThreeDayGeomagForecast => parse::forecast_text::GEOMAG_URL,
            Product::SolarCycleObserved => parse::solar_cycle::OBSERVED_URL,
            Product::SolarCyclePredicted => parse::solar_cycle::PREDICTED_URL,
        }
    }

    /// Poll cadence, chosen from each product's own update rate. Polling faster
    /// than the provider updates only wastes their capacity.
    pub fn poll_seconds(self) -> i64 {
        match self {
            // 1-minute products: poll at 1 minute.
            Product::SolarWindPlasma | Product::SolarWindMag | Product::GoesXray => 60,
            // OVATION issues a new grid roughly every 5 minutes.
            Product::Aurora => 300,
            // Kp intervals are 3-hourly but the estimate updates within them.
            Product::PlanetaryKp | Product::PlanetaryKpForecast => 900,
            // Bulletins and scales are event-driven; 5 minutes is responsive
            // without hammering the service.
            Product::NoaaScales | Product::Alerts => 300,
            // Text outlooks are issued a few times a day.
            Product::ThreeDayForecast | Product::ThreeDayGeomagForecast => 1800,
            // Instrument assignment changes rarely.
            Product::GoesInstrumentSources => 3600,
            // Monthly-granularity indices; revised occasionally, not hourly.
            Product::SolarCycleObserved | Product::SolarCyclePredicted => 21600,
        }
    }

    /// After this long without fresh data the product is shown as stale.
    /// Ten nominal cadences, with a ten-minute floor: SWPC's real-time streams
    /// routinely lag a few minutes behind the wall clock, and calling that
    /// "stale" would cry wolf on every panel.
    pub fn stale_after_seconds(self) -> i64 {
        match self {
            // The plain Kp estimate lists completed 3-hour intervals by their
            // start time, and an interval is published only after it ends, so
            // on a healthy feed the newest start is routinely three to six
            // hours old. (The combined product stamps the interval in progress
            // and is covered by the general rule.)
            Product::PlanetaryKp => 8 * 3600,
            _ => (self.poll_seconds() * 10).max(600),
        }
    }

    /// Whether freshness is judged by the newest item in the product or by the
    /// last successful fetch.
    ///
    /// Bulletins and outlooks are event-driven: SWPC issues them when there is
    /// something to say. Judging them by the age of the newest bulletin would
    /// report a healthy feed as stale simply because nothing had happened —
    /// exactly the inference this application must never make.
    /// Check that a response body is this product, by running the product's
    /// own parser over it. A provider can answer 200 with a maintenance page or
    /// a truncated body; such a response must not be stored over last-known-good.
    pub fn validate(self, body: &str) -> Result<(), parse::ParseError> {
        match self {
            Product::SolarWindPlasma => parse::rtsw::parse_wind(body).map(drop),
            Product::SolarWindMag => parse::rtsw::parse_mag(body).map(drop),
            Product::GoesXray => parse::goes::parse_xrays(body).map(drop),
            Product::GoesInstrumentSources => parse::goes::parse_instrument_sources(body).map(drop),
            Product::PlanetaryKp => parse::kp::parse_kp(body).map(drop),
            Product::PlanetaryKpForecast => parse::kp::parse_kp_forecast(body).map(drop),
            Product::NoaaScales => parse::scales::parse(body).map(drop),
            Product::Alerts => parse::bulletins::parse(body).map(drop),
            Product::Aurora => parse::ovation::parse(body).map(drop),
            Product::ThreeDayForecast => parse::forecast_text::parse_three_day(body).map(drop),
            Product::ThreeDayGeomagForecast => parse::forecast_text::parse_geomag(body).map(drop),
            Product::SolarCycleObserved => parse::solar_cycle::parse_observed(body).map(drop),
            Product::SolarCyclePredicted => parse::solar_cycle::parse_predicted(body).map(drop),
        }
    }

    pub fn freshness_from_fetch(self) -> bool {
        matches!(
            self,
            Product::Alerts
                | Product::NoaaScales
                | Product::ThreeDayForecast
                | Product::ThreeDayGeomagForecast
                | Product::GoesInstrumentSources
                | Product::SolarCycleObserved
                | Product::SolarCyclePredicted
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("host {0} is not on the allow-list")]
    HostNotAllowed(String),
    #[error("request failed: {0}")]
    Transport(String),
    #[error("provider returned HTTP {0}")]
    Status(u16),
    #[error("response was not valid UTF-8 text")]
    Encoding,
    #[error("response exceeded the {limit}-byte limit")]
    TooLarge { limit: usize },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FetchOutcome {
    pub product: String,
    pub retrieved_at: DateTime<Utc>,
    pub body: String,
}

/// Backoff state for one product.
#[derive(Debug, Clone, Copy, Default)]
struct Backoff {
    consecutive_failures: u32,
    next_attempt_at: Option<DateTime<Utc>>,
}

impl Backoff {
    /// Exponential with a ceiling, so an offline machine is not retried in a
    /// tight loop.
    fn record_failure(&mut self, now: DateTime<Utc>, base_seconds: i64) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let factor = 1i64 << self.consecutive_failures.min(6);
        let delay = (base_seconds * factor).min(30 * 60);
        self.next_attempt_at = Some(now + Duration::seconds(delay));
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.next_attempt_at = None;
    }

    fn may_attempt(&self, now: DateTime<Utc>) -> bool {
        self.next_attempt_at.is_none_or(|t| now >= t)
    }
}

pub struct Fetcher {
    client: reqwest::Client,
    /// One lock per product coalesces concurrent refreshes.
    locks: Mutex<HashMap<&'static str, Arc<Mutex<()>>>>,
    backoff: Mutex<HashMap<&'static str, Backoff>>,
}

impl Fetcher {
    pub fn new() -> Result<Self, FetchError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            // Bounded overall and connect timeouts: a hung provider must not
            // hold a refresh open indefinitely.
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            // Refuse plain HTTP outright, and apply the allow-list to every
            // redirect hop: the default policy would follow up to ten hops to
            // any host and any scheme.
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(redirect_policy))
            .build()
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        Ok(Self {
            client,
            locks: Mutex::new(HashMap::new()),
            backoff: Mutex::new(HashMap::new()),
        })
    }

    /// Whether a product may be attempted now (respecting backoff).
    pub async fn may_attempt(&self, product: Product, now: DateTime<Utc>) -> bool {
        self.backoff
            .lock()
            .await
            .get(product.key())
            .copied()
            .unwrap_or_default()
            .may_attempt(now)
    }

    /// Count a response that arrived but could not be used (it failed
    /// [`Product::validate`]) as a failure for backoff purposes. `fetch` has
    /// already recorded it as a success, because the transport succeeded.
    pub async fn record_unusable(&self, product: Product, now: DateTime<Utc>) {
        self.backoff
            .lock()
            .await
            .entry(product.key())
            .or_default()
            .record_failure(now, product.poll_seconds());
    }

    pub async fn fetch(
        &self,
        product: Product,
        now: DateTime<Utc>,
    ) -> Result<FetchOutcome, FetchError> {
        check_host(product.url())?;

        let lock = {
            let mut locks = self.locks.lock().await;
            locks.entry(product.key()).or_default().clone()
        };
        // Coalesce: a second caller waits for the in-flight request rather than
        // issuing its own.
        let _guard = lock.lock().await;

        let result = self.fetch_inner(product).await;
        let mut backoff = self.backoff.lock().await;
        let entry = backoff.entry(product.key()).or_default();
        match &result {
            Ok(_) => entry.record_success(),
            Err(_) => entry.record_failure(now, product.poll_seconds()),
        }
        result.map(|body| FetchOutcome {
            product: product.key().to_string(),
            retrieved_at: now,
            body,
        })
    }

    async fn fetch_inner(&self, product: Product) -> Result<String, FetchError> {
        let resp = self
            .client
            .get(product.url())
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(FetchError::Status(resp.status().as_u16()));
        }
        read_text(resp, MAX_TEXT_BYTES).await
    }

    /// Fetch an arbitrary allow-listed URL (used for imagery, whose URL is
    /// constructed from provider metadata rather than being a fixed product).
    /// The body is capped at [`MAX_IMAGE_BYTES`].
    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        check_host(url)?;
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(FetchError::Status(resp.status().as_u16()));
        }
        read_body(resp, MAX_IMAGE_BYTES).await
    }

    /// Fetch an allow-listed URL as UTF-8 text, capped at [`MAX_TEXT_BYTES`].
    pub async fn fetch_text(&self, url: &str) -> Result<String, FetchError> {
        check_host(url)?;
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(FetchError::Status(resp.status().as_u16()));
        }
        read_text(resp, MAX_TEXT_BYTES).await
    }
}

/// Decide whether one redirect hop may be followed. The next URL must be HTTPS
/// and on the allow-list, exactly as the original request had to be, and the
/// chain must stay short. Anything else fails the request rather than silently
/// returning the 3xx, so a bad redirect surfaces as a fetch error.
fn redirect_policy(attempt: reqwest::redirect::Attempt) -> reqwest::redirect::Action {
    // `previous()` includes the original URL, so its length is the number of
    // hops taken so far plus one.
    if attempt.previous().len() > MAX_REDIRECTS {
        return attempt.error(format!("more than {MAX_REDIRECTS} redirects"));
    }
    let next = attempt.url();
    if !redirect_target_allowed(next) {
        let reason = FetchError::HostNotAllowed(next.host_str().unwrap_or("").to_string());
        return attempt.error(format!("redirect refused: {reason}"));
    }
    attempt.follow()
}

/// The allow-list rule applied to an already-parsed URL (redirect targets).
/// Mirrors [`check_host`]: HTTPS only, no userinfo (no provider needs
/// credentials, and `evil.com@allowed.host` is a classic confusion), and the
/// host itself on the allow-list.
fn redirect_target_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(host_allowed)
}

/// Whether a bare host name (no port, no userinfo) is on the allow-list.
fn host_allowed(host: &str) -> bool {
    ALLOWED_HOSTS.contains(&host)
}

/// Read a response body into memory, refusing to exceed `limit` bytes. The
/// declared `Content-Length` is checked first so an oversized body is refused
/// before any of it is downloaded; chunked or lying responses are caught while
/// streaming.
async fn read_body(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, FetchError> {
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        return Err(FetchError::TooLarge { limit });
    }
    let capacity = resp.content_length().map_or(0, |n| n as usize);
    let mut buf = Vec::with_capacity(capacity.min(limit));
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FetchError::Transport(e.to_string()))?
    {
        push_within_limit(&mut buf, &chunk, limit)?;
    }
    Ok(buf)
}

async fn read_text(resp: reqwest::Response, limit: usize) -> Result<String, FetchError> {
    let bytes = read_body(resp, limit).await?;
    String::from_utf8(bytes).map_err(|_| FetchError::Encoding)
}

/// Append `chunk` to `buf` unless doing so would take the total past `limit`.
/// The arithmetic is done on lengths, not by growing first, so a huge chunk
/// never allocates before being refused.
fn push_within_limit(buf: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<(), FetchError> {
    match buf.len().checked_add(chunk.len()) {
        Some(total) if total <= limit => {
            buf.extend_from_slice(chunk);
            Ok(())
        }
        _ => Err(FetchError::TooLarge { limit }),
    }
}

/// Reject any URL outside the allow-list, and any non-HTTPS scheme.
pub fn check_host(url: &str) -> Result<(), FetchError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| FetchError::HostNotAllowed(url.to_string()))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Strip any userinfo/port so `evil.com@services.swpc.noaa.gov` style tricks
    // cannot slip through.
    if host.contains('@') {
        return Err(FetchError::HostNotAllowed(host.to_string()));
    }
    let bare = host.split(':').next().unwrap_or("");
    if host_allowed(bare) {
        Ok(())
    } else {
        Err(FetchError::HostNotAllowed(bare.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_product_url_is_https_and_on_the_allow_list() {
        for p in Product::ALL {
            assert!(p.url().starts_with("https://"), "{:?} must use https", p);
            check_host(p.url()).unwrap_or_else(|e| panic!("{:?}: {e}", p));
        }
    }

    #[test]
    fn product_keys_are_unique() {
        let mut keys: Vec<&str> = Product::ALL.iter().map(|p| p.key()).collect();
        keys.sort();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before);
    }

    #[test]
    fn arbitrary_hosts_are_refused_before_a_request_is_made() {
        assert!(check_host("https://example.com/data.json").is_err());
        assert!(
            check_host("http://services.swpc.noaa.gov/x").is_err(),
            "plain http is refused"
        );
        assert!(check_host("file:///etc/passwd").is_err());
        assert!(check_host("https://evil.com@services.swpc.noaa.gov/x").is_err());
        assert!(check_host("https://services.swpc.noaa.gov.evil.com/x").is_err());
    }

    #[test]
    fn allow_listed_hosts_pass() {
        assert!(check_host("https://services.swpc.noaa.gov/products/alerts.json").is_ok());
        assert!(check_host("https://api.helioviewer.org/v2/getClosestImage/?date=x").is_ok());
    }

    #[test]
    fn poll_cadences_are_never_faster_than_the_product_updates() {
        for p in Product::ALL {
            assert!(
                p.poll_seconds() >= 60,
                "{:?} would poll faster than any product updates",
                p
            );
            assert!(p.stale_after_seconds() > p.poll_seconds());
        }
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let now = Utc::now();
        let mut b = Backoff::default();
        assert!(b.may_attempt(now));
        b.record_failure(now, 60);
        let first = b.next_attempt_at.unwrap();
        assert!(
            !b.may_attempt(now),
            "a failed product is not retried immediately"
        );
        for _ in 0..20 {
            b.record_failure(now, 60);
        }
        let capped = b.next_attempt_at.unwrap();
        assert!(capped > first);
        assert!(
            capped <= now + Duration::minutes(30),
            "backoff must be capped"
        );
    }

    #[test]
    fn success_clears_backoff() {
        let now = Utc::now();
        let mut b = Backoff::default();
        b.record_failure(now, 60);
        b.record_success();
        assert!(b.may_attempt(now));
        assert_eq!(b.consecutive_failures, 0);
    }

    #[test]
    fn the_user_agent_identifies_the_application() {
        assert!(USER_AGENT.starts_with("SpaceWeatherObservatory/"));
    }

    #[test]
    fn redirect_targets_follow_the_same_rules_as_direct_requests() {
        let url = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(redirect_target_allowed(&url(
            "https://services.swpc.noaa.gov/products/alerts.json"
        )));
        assert!(redirect_target_allowed(&url(
            "https://sdo.gsfc.nasa.gov:443/assets/img/latest/x.jpg"
        )));
        assert!(
            !redirect_target_allowed(&url("http://services.swpc.noaa.gov/x")),
            "a redirect must not downgrade to plain http"
        );
        assert!(!redirect_target_allowed(&url("https://example.com/x")));
        assert!(!redirect_target_allowed(&url(
            "https://evil.com@services.swpc.noaa.gov/x"
        )));
        assert!(!redirect_target_allowed(&url(
            "https://services.swpc.noaa.gov.evil.com/x"
        )));
        assert!(!redirect_target_allowed(&url("file:///etc/passwd")));
    }

    #[test]
    fn body_limit_is_enforced_while_accumulating_chunks() {
        let limit = 10;
        let mut buf = Vec::new();
        push_within_limit(&mut buf, b"12345", limit).unwrap();
        push_within_limit(&mut buf, b"67890", limit).unwrap();
        assert_eq!(buf.len(), limit, "exactly the limit is accepted");
        let err = push_within_limit(&mut buf, b"x", limit).unwrap_err();
        assert!(matches!(err, FetchError::TooLarge { limit: 10 }));
        assert_eq!(buf.len(), limit, "a refused chunk is not appended");

        let mut fresh = Vec::new();
        assert!(
            matches!(
                push_within_limit(&mut fresh, &[0u8; 11], limit),
                Err(FetchError::TooLarge { .. })
            ),
            "a single oversized chunk is refused outright"
        );
        assert!(fresh.is_empty());
    }
}
