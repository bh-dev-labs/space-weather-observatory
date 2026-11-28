//! Assembly of a coherent dashboard snapshot from stored source payloads.
//!
//! A snapshot is the unit the UI reads and the unit an export is taken from,
//! so a partially refreshed view can never be exported as if it were coherent
//! (spec §12). One failing product degrades its own panel only (spec §10).

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use swo_core::interpret::{self, Basis, Statement};
use swo_core::model::*;
use swo_core::parse::{
    self, bulletins, forecast_text, goes, kp, ovation, rtsw, scales, solar_cycle,
};

use crate::providers::Product;
use crate::store::Snapshot as StoredSnapshot;

/// What the UI is currently showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Live provider data.
    Live,
    /// A stored snapshot being replayed. Never mixed with live state.
    Replay,
    /// The attributed frozen demonstration dataset.
    Demo,
}

/// Everything the dashboard renders, with provenance attached throughout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dashboard {
    pub mode: Mode,
    pub assembled_at: DateTime<Utc>,
    pub snapshot_id: String,
    pub app_version: String,
    pub schema_version: u32,
    /// Normalized series keyed by `SeriesId::key()`.
    pub series: BTreeMap<String, Series>,
    pub statuses: Vec<ProductStatus>,
    /// Spacecraft currently supplying each upstream stream, as the provider
    /// states it. `None` when the provider marks none active.
    pub wind_spacecraft: Option<String>,
    pub mag_spacecraft: Option<String>,
    pub xray_satellite: Option<String>,
    pub kp: Vec<kp::KpInterval>,
    pub scales: Vec<scales::ScaleDay>,
    pub bulletins: Vec<ForecastRecord>,
    pub three_day: Option<forecast_text::ThreeDayForecast>,
    pub three_day_geomag: Option<forecast_text::ThreeDayForecast>,
    /// Aurora product metadata; the grid itself is fetched separately because
    /// of its size.
    pub aurora: Option<AuroraMeta>,
    /// Plain-language statements, each traceable to its rule version + source.
    pub statements: Vec<Statement>,
    /// Solar Cycle 25 progression: observed monthly indices and the official
    /// consensus prediction panel, kept as two independent lists (each empty
    /// when its own product is unavailable) since one can be present without
    /// the other.
    pub solar_cycle_observed: Vec<solar_cycle::ObservedMonth>,
    pub solar_cycle_predicted: Vec<solar_cycle::PredictedMonth>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuroraMeta {
    pub observation_time: DateTime<Utc>,
    pub forecast_time: DateTime<Utc>,
    pub lead_time_minutes: i64,
    pub model: String,
    pub units: String,
    pub source_url: String,
    pub product_page: String,
}

/// Raw payloads keyed by product key, as stored.
pub type Payloads = BTreeMap<String, StoredSnapshot>;

/// The most recent refresh of a product that did not produce usable data: a
/// transport failure, a non-2xx status, or a body the product's parser
/// rejected. Cleared by the next successful refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchFailure {
    pub at: DateTime<Utc>,
    pub message: String,
}

/// Outstanding refresh failures keyed by product key.
pub type FetchFailures = BTreeMap<String, FetchFailure>;

/// A dashboard shared between the cache and its readers. Serializes exactly
/// like [`Dashboard`], so the webview sees no difference; it exists only so a
/// cached assembly can be handed out without cloning every series.
#[derive(Debug, Clone)]
pub struct SharedDashboard(pub std::sync::Arc<Dashboard>);

impl Serialize for SharedDashboard {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl std::ops::Deref for SharedDashboard {
    type Target = Dashboard;
    fn deref(&self) -> &Dashboard {
        &self.0
    }
}

impl From<Dashboard> for SharedDashboard {
    fn from(d: Dashboard) -> Self {
        Self(std::sync::Arc::new(d))
    }
}

/// Newest accepted sample time in a raw list.
///
/// Provider payloads are not guaranteed to be sorted — the RTSW products
/// interleave several spacecraft — so this takes a maximum rather than the last
/// element. Reading the last row instead would make a healthy feed look stale.
fn newest_sample(samples: &[Observation]) -> Option<DateTime<Utc>> {
    samples
        .iter()
        .filter(|o| o.accepted().is_some())
        .map(|o| o.time)
        .max()
}

#[allow(clippy::too_many_arguments)] // one call site per product; a struct here
// would only move the same fields around
fn series_of(
    product: &str,
    measurement: &str,
    label: &str,
    unit: &str,
    frame: Option<&str>,
    cadence: i64,
    samples: Vec<Observation>,
    stored: &StoredSnapshot,
    issued_at: Option<DateTime<Utc>>,
) -> Series {
    Series {
        id: SeriesId::new("noaa-swpc", product, measurement),
        label: label.to_string(),
        unit: unit.to_string(),
        frame: frame.map(str::to_string),
        nominal_cadence_seconds: cadence,
        aggregation: Aggregation::Raw,
        provenance: Provenance {
            source_url: stored.source_url.clone(),
            // Provenance names the fetch the bytes first arrived in; a later
            // fetch returning the same bytes adds nothing to where they came
            // from.
            retrieved_at: stored.retrieved_at,
            payload_sha256: Some(stored.sha256.clone()),
            issued_at,
        },
        samples: swo_core::timeline::normalize_samples(samples),
    }
}

fn status(
    product: Product,
    stored: Option<&StoredSnapshot>,
    last_sample: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    error: Option<String>,
    failures: &FetchFailures,
) -> ProductStatus {
    // The last time the provider answered with this payload. A repeat fetch
    // returning unchanged bytes counts: the feed is healthy, it simply has
    // nothing new to say.
    let last_seen = stored.map(|s| s.last_seen_at);
    // For event-driven products the retrieval time is what freshness means: the
    // newest bulletin can legitimately be days old on a perfectly healthy feed,
    // and calling that "stale" would be the same inference this application
    // refuses to make elsewhere. A sample-judged product with no usable sample
    // time falls back to the retrieval time as well.
    let freshness_time = if product.freshness_from_fetch() {
        last_seen
    } else {
        last_sample.or(last_seen)
    };
    let failure = failures.get(product.key());
    // A stored payload that cannot be parsed outranks a failed refresh: it
    // explains why the panel is empty, which the refresh failure does not.
    let message = error.clone().or_else(|| {
        failure.map(|f| {
            let at = f.at.format("%Y-%m-%d %H:%M UTC");
            match stored {
                Some(_) => format!(
                    "Last refresh failed at {at}: {}. Showing the data retrieved before that.",
                    f.message
                ),
                None => format!("Last refresh failed at {at}: {}.", f.message),
            }
        })
    });
    let state = match (stored, freshness_time) {
        (None, _) => FeedState::Unavailable,
        (Some(_), _) if error.is_some() || failure.is_some() => FeedState::Error,
        (Some(_), Some(t)) if (now - t) > Duration::seconds(product.stale_after_seconds()) => {
            FeedState::Stale
        }
        (Some(_), _) => FeedState::Ok,
    };
    ProductStatus {
        product: product.key().to_string(),
        state,
        last_success: last_seen,
        last_sample_time: last_sample,
        message,
    }
}

/// Whether a stored payload was confirmed by the provider recently enough to
/// be described in the present tense.
fn recently_seen(product: Product, stored: &StoredSnapshot, now: DateTime<Utc>) -> bool {
    (now - stored.last_seen_at) <= Duration::seconds(product.stale_after_seconds())
}

/// Newest interval of a Kp product that has actually begun. The provider may
/// already stamp the next interval as "estimated", and forecast intervals are
/// in the future by definition; neither says anything about freshness.
fn newest_begun_kp(intervals: &[kp::KpInterval], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    intervals
        .iter()
        .filter(|i| !i.kind.is_forecast() && i.observation.time <= now)
        .map(|i| i.observation.time)
        .max()
}

/// Build the dashboard. Parse failures are recorded per product; they never
/// abort assembly and never produce an empty-but-successful dataset.
pub fn assemble(
    mode: Mode,
    payloads: &Payloads,
    now: DateTime<Utc>,
    snapshot_id: String,
) -> Dashboard {
    assemble_with_failures(mode, payloads, &FetchFailures::new(), now, snapshot_id)
}

/// [`assemble`], also reporting refreshes that failed since the stored
/// payloads were retrieved. Replay and demo have none: nothing is being
/// fetched for them.
pub fn assemble_with_failures(
    mode: Mode,
    payloads: &Payloads,
    failures: &FetchFailures,
    now: DateTime<Utc>,
    snapshot_id: String,
) -> Dashboard {
    let mut series: BTreeMap<String, Series> = BTreeMap::new();
    let mut statuses: Vec<ProductStatus> = Vec::new();
    let mut statements: Vec<Statement> = Vec::new();

    let mut wind_spacecraft = None;
    let mut mag_spacecraft = None;
    let mut xray_satellite = None;

    // --- Upstream solar wind (plasma) -------------------------------------
    let mut wind_last = None;
    let mut wind_err = None;
    if let Some(stored) = payloads.get(Product::SolarWindPlasma.key()) {
        match rtsw::parse_wind(&stored.payload) {
            Ok(streams) => match rtsw::active_wind(&streams) {
                Some(active) => {
                    wind_spacecraft = Some(active.spacecraft.clone());
                    wind_last = newest_sample(&active.speed_km_s);
                    for (measurement, label, unit, samples) in [
                        (
                            "proton_speed",
                            "Solar-wind speed",
                            "km/s",
                            active.speed_km_s.clone(),
                        ),
                        (
                            "proton_density",
                            "Solar-wind proton density",
                            "particles/cm^3",
                            active.density_per_cm3.clone(),
                        ),
                    ] {
                        let s = series_of(
                            Product::SolarWindPlasma.key(),
                            measurement,
                            label,
                            unit,
                            None,
                            rtsw::CADENCE_SECONDS,
                            samples,
                            stored,
                            None,
                        );
                        series.insert(s.id.key(), s);
                    }
                }
                None => wind_err = Some("provider marks no solar-wind stream active".into()),
            },
            Err(e) => wind_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::SolarWindPlasma,
        payloads.get(Product::SolarWindPlasma.key()),
        wind_last,
        now,
        wind_err,
        failures,
    ));

    // --- Upstream solar wind (magnetic field) ------------------------------
    let mut mag_last = None;
    let mut mag_err = None;
    if let Some(stored) = payloads.get(Product::SolarWindMag.key()) {
        match rtsw::parse_mag(&stored.payload) {
            Ok(streams) => match rtsw::active_mag(&streams) {
                Some(active) => {
                    mag_spacecraft = Some(active.spacecraft.clone());
                    mag_last = newest_sample(&active.bt_nt);
                    for (measurement, label, frame, samples) in [
                        ("bt", "Total magnetic field |B|", None, active.bt_nt.clone()),
                        ("bz_gsm", "Bz", Some("GSM"), active.bz_gsm_nt.clone()),
                        ("bz_gse", "Bz", Some("GSE"), active.bz_gse_nt.clone()),
                    ] {
                        let s = series_of(
                            Product::SolarWindMag.key(),
                            measurement,
                            label,
                            "nT",
                            frame,
                            rtsw::CADENCE_SECONDS,
                            samples,
                            stored,
                            None,
                        );
                        series.insert(s.id.key(), s);
                    }
                }
                None => mag_err = Some("provider marks no magnetometer stream active".into()),
            },
            Err(e) => mag_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::SolarWindMag,
        payloads.get(Product::SolarWindMag.key()),
        mag_last,
        now,
        mag_err,
        failures,
    ));

    // --- GOES X-ray flux ---------------------------------------------------
    let mut xray_last = None;
    let mut xray_err = None;
    if let Some(stored) = payloads.get(Product::GoesXray.key()) {
        match goes::parse_xrays(&stored.payload) {
            Ok(mut channels) => {
                // On the day SWPC changes the primary satellite the product
                // can carry two satellites in the same band. They are one
                // series to the reader, so they are joined rather than letting
                // the second overwrite the first. Channels are ordered oldest
                // newest-sample first so that, where both report the same
                // minute, the satellite still reporting is the one kept.
                channels.sort_by_key(|c| newest_sample(&c.flux_w_m2));
                for (band, measurement) in [
                    (swo_core::flare::XrayBand::Long, "xray_flux_long"),
                    (swo_core::flare::XrayBand::Short, "xray_flux_short"),
                ] {
                    let of_band: Vec<&goes::XrayChannel> =
                        channels.iter().filter(|c| c.band == band).collect();
                    let samples: Vec<Observation> = of_band
                        .iter()
                        .flat_map(|c| c.flux_w_m2.iter().cloned())
                        .collect();
                    if samples.is_empty() {
                        continue;
                    }
                    xray_last = newest_sample(&samples).max(xray_last);
                    // The satellite named in the UI is the one behind the
                    // newest sample; the long band defines flare class, so it
                    // decides when both bands are present.
                    if xray_satellite.is_none() {
                        xray_satellite = of_band.last().map(|c| c.satellite.clone());
                    }
                    let s = series_of(
                        Product::GoesXray.key(),
                        measurement,
                        &format!("GOES X-ray flux {}", band.label()),
                        "W/m^2",
                        None,
                        goes::CADENCE_SECONDS,
                        samples,
                        stored,
                        None,
                    );
                    series.insert(s.id.key(), s);
                }
            }
            Err(e) => xray_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::GoesXray,
        payloads.get(Product::GoesXray.key()),
        xray_last,
        now,
        xray_err,
        failures,
    ));

    // --- GOES instrument assignment ----------------------------------------
    let mut assignment_time = None;
    let mut assignment_err = None;
    if let Some(stored) = payloads.get(Product::GoesInstrumentSources.key()) {
        match goes::parse_instrument_sources(&stored.payload) {
            Ok(assignment) => {
                assignment_time = Some(assignment.effective_from);
                // Only a fallback: the flux product names its own satellite on
                // every row, and that is the better evidence when it parsed.
                if xray_satellite.is_none() {
                    xray_satellite = Some(assignment.primary);
                }
            }
            Err(e) => assignment_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::GoesInstrumentSources,
        payloads.get(Product::GoesInstrumentSources.key()),
        assignment_time,
        now,
        assignment_err,
        failures,
    ));

    // --- Planetary Kp ------------------------------------------------------
    // Two products carry Kp. The combined one (observed, estimated and
    // predicted intervals) is preferred; the plain estimate is the fallback.
    // Each is parsed and reported on its own, and the series records which of
    // them actually supplied its values.
    let mut kp_forecast_err = None;
    let mut kp_forecast_intervals: Vec<kp::KpInterval> = Vec::new();
    if let Some(stored) = payloads.get(Product::PlanetaryKpForecast.key()) {
        match kp::parse_kp_forecast(&stored.payload) {
            Ok(v) => kp_forecast_intervals = v,
            Err(e) => kp_forecast_err = Some(e.to_string()),
        }
    }
    let mut kp_estimate_err = None;
    let mut kp_estimate_intervals: Vec<kp::KpInterval> = Vec::new();
    if let Some(stored) = payloads.get(Product::PlanetaryKp.key()) {
        match kp::parse_kp(&stored.payload) {
            Ok(v) => kp_estimate_intervals = v,
            Err(e) => kp_estimate_err = Some(e.to_string()),
        }
    }
    let kp_forecast_last = newest_begun_kp(&kp_forecast_intervals, now);
    let kp_estimate_last = newest_begun_kp(&kp_estimate_intervals, now);
    let (kp_source, kp_values) = if !kp_forecast_intervals.is_empty() {
        (Product::PlanetaryKpForecast, kp_forecast_intervals)
    } else {
        (Product::PlanetaryKp, kp_estimate_intervals)
    };
    // Estimated/observed intervals become a chartable series; forecast
    // intervals stay in `kp` so the UI can render them distinctly.
    if let Some(stored) = payloads.get(kp_source.key()) {
        let observed: Vec<Observation> = kp_values
            .iter()
            .filter(|i| !i.kind.is_forecast())
            .map(|i| i.observation.clone())
            .collect();
        if !observed.is_empty() {
            let s = series_of(
                kp_source.key(),
                "kp_estimated",
                "Planetary Kp (estimated / observed)",
                "Kp",
                None,
                kp::INTERVAL_SECONDS,
                observed,
                stored,
                None,
            );
            series.insert(s.id.key(), s);
        }
    }
    statuses.push(status(
        Product::PlanetaryKp,
        payloads.get(Product::PlanetaryKp.key()),
        kp_estimate_last,
        now,
        kp_estimate_err,
        failures,
    ));
    statuses.push(status(
        Product::PlanetaryKpForecast,
        payloads.get(Product::PlanetaryKpForecast.key()),
        kp_forecast_last,
        now,
        kp_forecast_err,
        failures,
    ));

    // --- NOAA scales -------------------------------------------------------
    let mut scale_days: Vec<scales::ScaleDay> = Vec::new();
    let mut scales_err = None;
    if let Some(stored) = payloads.get(Product::NoaaScales.key()) {
        match scales::parse(&stored.payload) {
            Ok(d) => scale_days = d,
            Err(e) => scales_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::NoaaScales,
        payloads.get(Product::NoaaScales.key()),
        // Day 0 is the current-status entry; later keys are forecast days and
        // would date the product in the future.
        scale_days
            .iter()
            .find(|d| d.day_offset == 0)
            .and_then(|d| d.time),
        now,
        scales_err,
        failures,
    ));

    // Statements for the current published status, per domain, kept separate.
    // They are written in the present tense, so they are made only from a
    // status the provider confirmed recently: an offline launch on a two-day
    // old cache must not announce that old status as the current one.
    let scales_current = payloads
        .get(Product::NoaaScales.key())
        .is_some_and(|stored| recently_seen(Product::NoaaScales, stored, now));
    if !scale_days.is_empty() && !scales_current {
        statements.push(interpret::unavailable("Current NOAA scale status"));
    } else if let Some(today) = scale_days.iter().find(|d| d.day_offset == 0) {
        if let Some(g) = today.g.scale {
            statements.extend(interpret::geomagnetic_effects(
                g,
                "noaa-scales:day0",
                Basis::ProviderObservation,
            ));
        }
        if let Some(r) = today.r.scale {
            statements.extend(interpret::radio_effects(
                r,
                "noaa-scales:day0",
                Basis::ProviderObservation,
            ));
        }
        if let Some(s) = today.s.scale {
            statements.extend(interpret::radiation_effects(
                s,
                "noaa-scales:day0",
                Basis::ProviderObservation,
            ));
        }
    } else {
        statements.push(interpret::unavailable("NOAA scale status"));
    }

    // --- Bulletins ---------------------------------------------------------
    let mut records: Vec<ForecastRecord> = Vec::new();
    let mut alerts_err = None;
    if let Some(stored) = payloads.get(Product::Alerts.key()) {
        match bulletins::parse(&stored.payload) {
            Ok(b) => records = bulletins::resolve_statuses(&b, now),
            Err(e) => {
                // A feed that cannot be read is a gap, exactly like a feed
                // that was never retrieved; it must not read as "no bulletins".
                statements.push(interpret::unavailable("Alerts, watches and warnings"));
                alerts_err = Some(e.to_string());
            }
        }
    } else {
        statements.push(interpret::unavailable("Alerts, watches and warnings"));
    }
    records.sort_by_key(|r| std::cmp::Reverse(r.issued_at));
    statuses.push(status(
        Product::Alerts,
        payloads.get(Product::Alerts.key()),
        records.first().map(|r| r.issued_at),
        now,
        alerts_err,
        failures,
    ));

    // --- Text outlooks -----------------------------------------------------
    let mut three_day = None;
    let mut three_day_err = None;
    if let Some(stored) = payloads.get(Product::ThreeDayForecast.key()) {
        match forecast_text::parse_three_day(&stored.payload) {
            Ok(f) => three_day = Some(f),
            Err(e) => {
                statements.push(interpret::unavailable("NOAA 3-day forecast"));
                three_day_err = Some(e.to_string());
            }
        }
    } else {
        statements.push(interpret::unavailable("NOAA 3-day forecast"));
    }
    statuses.push(status(
        Product::ThreeDayForecast,
        payloads.get(Product::ThreeDayForecast.key()),
        three_day.as_ref().map(|f| f.issued_at),
        now,
        three_day_err,
        failures,
    ));

    let mut three_day_geomag = None;
    let mut geomag_err = None;
    if let Some(stored) = payloads.get(Product::ThreeDayGeomagForecast.key()) {
        match forecast_text::parse_geomag(&stored.payload) {
            Ok(f) => three_day_geomag = Some(f),
            Err(e) => geomag_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::ThreeDayGeomagForecast,
        payloads.get(Product::ThreeDayGeomagForecast.key()),
        three_day_geomag.as_ref().map(|f| f.issued_at),
        now,
        geomag_err,
        failures,
    ));

    // --- Solar Cycle 25 progression -----------------------------------------
    let mut solar_cycle_observed = Vec::new();
    let mut observed_err = None;
    if let Some(stored) = payloads.get(Product::SolarCycleObserved.key()) {
        match solar_cycle::parse_observed(&stored.payload) {
            Ok(months) => solar_cycle_observed = months,
            Err(e) => observed_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::SolarCycleObserved,
        payloads.get(Product::SolarCycleObserved.key()),
        solar_cycle_observed
            .last()
            .map(|m| m.month.and_hms_opt(0, 0, 0).unwrap().and_utc()),
        now,
        observed_err,
        failures,
    ));

    let mut solar_cycle_predicted = Vec::new();
    let mut predicted_err = None;
    if let Some(stored) = payloads.get(Product::SolarCyclePredicted.key()) {
        match solar_cycle::parse_predicted(&stored.payload) {
            Ok(months) => solar_cycle_predicted = months,
            Err(e) => predicted_err = Some(e.to_string()),
        }
    }
    statuses.push(status(
        Product::SolarCyclePredicted,
        payloads.get(Product::SolarCyclePredicted.key()),
        // Every month in this product lies in the future; none of them is a
        // "last sample", and showing one would date the feed years ahead.
        None,
        now,
        predicted_err,
        failures,
    ));

    // --- Aurora metadata ---------------------------------------------------
    let mut aurora = None;
    let mut aurora_err = None;
    if let Some(stored) = payloads.get(Product::Aurora.key()) {
        match ovation::parse(&stored.payload) {
            Ok(grid) => {
                aurora = Some(AuroraMeta {
                    observation_time: grid.observation_time,
                    forecast_time: grid.forecast_time,
                    lead_time_minutes: grid.lead_time_minutes(),
                    model: "NOAA OVATION aurora model".into(),
                    units: "probability of visible aurora in the model grid cell (%)".into(),
                    source_url: ovation::URL.into(),
                    product_page: ovation::PAGE_URL.into(),
                })
            }
            Err(e) => aurora_err = Some(e.to_string()),
        }
    } else {
        statements.push(interpret::unavailable("Aurora forecast"));
    }
    statuses.push(status(
        Product::Aurora,
        payloads.get(Product::Aurora.key()),
        aurora.as_ref().map(|a| a.observation_time),
        now,
        aurora_err,
        failures,
    ));

    // --- Observation-based commentary --------------------------------------
    let speed_key =
        SeriesId::new("noaa-swpc", Product::SolarWindPlasma.key(), "proton_speed").key();
    let bz_key = SeriesId::new("noaa-swpc", Product::SolarWindMag.key(), "bz_gsm").key();
    if let Some(speed) = series.get(&speed_key).and_then(|s| s.last_accepted()) {
        // The note describes what is arriving now, so it is made only from a
        // reading young enough to be called current. Cached data shown after
        // an outage keeps its chart and its stale mark, without the sentence.
        let current =
            (now - speed.time) <= Duration::seconds(Product::SolarWindPlasma.stale_after_seconds());
        if current {
            // Bz is looked up with an explicit tolerance; a stale Bz is
            // reported as unavailable rather than paired with a fresh speed.
            let bz = series.get(&bz_key).and_then(|s| {
                s.last_accepted()
                    .filter(|o| {
                        (speed.time - o.time).abs() <= Duration::seconds(rtsw::CADENCE_SECONDS * 3)
                    })
                    .and_then(|o| o.value)
            });
            statements.push(interpret::solar_wind_speed_note(
                speed.value.unwrap_or_default(),
                bz,
                &speed_key,
            ));
        } else {
            statements.push(interpret::unavailable("Current solar-wind speed"));
        }
    }

    Dashboard {
        mode,
        assembled_at: now,
        snapshot_id,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        schema_version: swo_core::SCHEMA_VERSION,
        series,
        statuses,
        wind_spacecraft,
        mag_spacecraft,
        xray_satellite,
        kp: kp_values,
        scales: scale_days,
        bulletins: records,
        three_day,
        three_day_geomag,
        aurora,
        statements,
        solar_cycle_observed,
        solar_cycle_predicted,
    }
}

/// Parse the aurora grid from a stored payload, for the aurora view.
pub fn aurora_grid(payloads: &Payloads) -> Option<ovation::AuroraGrid> {
    payloads
        .get(Product::Aurora.key())
        .and_then(|s| parse::ovation::parse(&s.payload).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn stored(
        product: &str,
        url: &str,
        payload: &str,
        retrieved_at: DateTime<Utc>,
    ) -> StoredSnapshot {
        StoredSnapshot {
            id: 1,
            product: product.into(),
            source_url: url.into(),
            retrieved_at,
            last_seen_at: retrieved_at,
            sha256: crate::store::sha256_hex(payload),
            payload: payload.into(),
        }
    }

    fn fixture_payloads(now: DateTime<Utc>) -> Payloads {
        let mut p = Payloads::new();
        let files: [(Product, &str, &str); 10] = [
            (
                Product::SolarWindPlasma,
                "rtsw_wind_1m.json",
                rtsw::WIND_URL,
            ),
            (Product::SolarWindMag, "rtsw_mag_1m.json", rtsw::MAG_URL),
            (
                Product::GoesXray,
                "goes_primary_xrays_1day.json",
                goes::PRIMARY_XRAYS_1DAY_URL,
            ),
            (
                Product::PlanetaryKpForecast,
                "planetary_k_index_forecast.json",
                kp::KP_FORECAST_URL,
            ),
            (Product::NoaaScales, "noaa_scales.json", scales::URL),
            (Product::Alerts, "alerts.json", bulletins::URL),
            (Product::Aurora, "ovation_aurora_latest.json", ovation::URL),
            (
                Product::ThreeDayForecast,
                "3-day-forecast.txt",
                forecast_text::THREE_DAY_URL,
            ),
            (
                Product::SolarCycleObserved,
                "observed_solar_cycle_indices.json",
                solar_cycle::OBSERVED_URL,
            ),
            (
                Product::SolarCyclePredicted,
                "predicted_solar_cycle.json",
                solar_cycle::PREDICTED_URL,
            ),
        ];
        for (product, file, url) in files {
            let path = format!("{}/../fixtures/captured/{file}", env!("CARGO_MANIFEST_DIR"));
            let body = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
            p.insert(
                product.key().to_string(),
                stored(product.key(), url, &body, now),
            );
        }
        p
    }

    /// Slightly after the fixture capture time, so nothing reads as stale.
    fn capture_time() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 6, 18, 5, 0).unwrap()
    }

    #[test]
    fn a_full_fixture_set_assembles_every_required_series() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "test".into(),
        );
        for key in [
            "noaa-swpc:rtsw_wind_1m:proton_speed",
            "noaa-swpc:rtsw_wind_1m:proton_density",
            "noaa-swpc:rtsw_mag_1m:bt",
            "noaa-swpc:rtsw_mag_1m:bz_gsm",
            "noaa-swpc:goes_xrays_1day:xray_flux_long",
            "noaa-swpc:planetary_k_index_forecast:kp_estimated",
        ] {
            assert!(d.series.contains_key(key), "missing series {key}");
        }
        assert!(d.wind_spacecraft.is_some());
        assert!(d.xray_satellite.is_some());
        assert!(d.aurora.is_some());
        assert!(d.three_day.is_some());
        assert!(!d.bulletins.is_empty());
        assert!(!d.solar_cycle_observed.is_empty());
        assert!(!d.solar_cycle_predicted.is_empty());
    }

    #[test]
    fn solar_cycle_progression_assembles_with_status() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        assert!(d.solar_cycle_observed.len() > 1000);
        assert!(!d.solar_cycle_predicted.is_empty());
        let observed_status = d
            .statuses
            .iter()
            .find(|s| s.product == Product::SolarCycleObserved.key())
            .expect("observed status recorded");
        assert_eq!(observed_status.state, FeedState::Ok);
        let predicted_status = d
            .statuses
            .iter()
            .find(|s| s.product == Product::SolarCyclePredicted.key())
            .expect("predicted status recorded");
        assert_eq!(predicted_status.state, FeedState::Ok);
    }

    #[test]
    fn a_missing_solar_cycle_product_leaves_it_empty_not_the_dashboard_broken() {
        let mut payloads = fixture_payloads(capture_time());
        payloads.remove(Product::SolarCycleObserved.key());
        payloads.remove(Product::SolarCyclePredicted.key());
        let d = assemble(Mode::Live, &payloads, capture_time(), "t".into());
        assert!(d.solar_cycle_observed.is_empty());
        assert!(d.solar_cycle_predicted.is_empty());
        // The rest of the dashboard is unaffected by these two being absent.
        assert!(d.series.contains_key("noaa-swpc:rtsw_wind_1m:proton_speed"));
    }

    #[test]
    fn units_and_frames_are_attached_to_every_series() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        assert_eq!(d.series["noaa-swpc:rtsw_wind_1m:proton_speed"].unit, "km/s");
        assert_eq!(
            d.series["noaa-swpc:goes_xrays_1day:xray_flux_long"].unit,
            "W/m^2"
        );
        assert_eq!(
            d.series["noaa-swpc:rtsw_mag_1m:bz_gsm"].frame.as_deref(),
            Some("GSM")
        );
        assert_eq!(
            d.series["noaa-swpc:rtsw_mag_1m:bz_gse"].frame.as_deref(),
            Some("GSE")
        );
    }

    #[test]
    fn forecast_kp_stays_out_of_the_observed_series() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        let observed = &d.series["noaa-swpc:planetary_k_index_forecast:kp_estimated"];
        let latest_observed = observed.samples.iter().map(|o| o.time).max().unwrap();
        let first_forecast =
            d.kp.iter()
                .filter(|i| i.kind.is_forecast())
                .map(|i| i.observation.time)
                .min()
                .unwrap();
        assert!(
            first_forecast > latest_observed,
            "forecast values must never enter the observed series"
        );
        assert!(
            d.kp.iter().any(|i| i.kind.is_forecast()),
            "forecasts are still available separately"
        );
    }

    #[test]
    fn one_failing_product_does_not_disable_the_rest() {
        let mut payloads = fixture_payloads(capture_time());
        payloads.insert(
            Product::SolarWindPlasma.key().into(),
            stored(
                Product::SolarWindPlasma.key(),
                rtsw::WIND_URL,
                "{ broken",
                capture_time(),
            ),
        );
        let d = assemble(Mode::Live, &payloads, capture_time(), "t".into());
        assert!(!d.series.contains_key("noaa-swpc:rtsw_wind_1m:proton_speed"));
        assert!(
            d.series
                .contains_key("noaa-swpc:goes_xrays_1day:xray_flux_long"),
            "other panels still work"
        );
        let s = d
            .statuses
            .iter()
            .find(|s| s.product == "rtsw_wind_1m")
            .unwrap();
        assert_eq!(s.state, FeedState::Error);
        assert!(s.message.is_some(), "the failure is reported, not hidden");
    }

    #[test]
    fn a_missing_product_is_unavailable_and_never_reads_as_quiet() {
        let mut payloads = fixture_payloads(capture_time());
        payloads.remove(Product::Alerts.key());
        let d = assemble(Mode::Live, &payloads, capture_time(), "t".into());
        let s = d.statuses.iter().find(|s| s.product == "alerts").unwrap();
        assert_eq!(s.state, FeedState::Unavailable);
        assert!(
            d.statements
                .iter()
                .any(|st| st.headline.contains("unavailable"))
        );
        assert!(
            !d.statements
                .iter()
                .any(|st| st.headline.to_lowercase().contains("all quiet"))
        );
    }

    #[test]
    fn old_data_is_reported_stale_rather_than_current() {
        let much_later = capture_time() + Duration::hours(6);
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            much_later,
            "t".into(),
        );
        let s = d
            .statuses
            .iter()
            .find(|s| s.product == "rtsw_wind_1m")
            .unwrap();
        assert_eq!(s.state, FeedState::Stale);
        assert!(
            s.last_sample_time.is_some(),
            "the last real sample time is still shown"
        );
    }

    #[test]
    fn every_series_carries_its_source_url_and_payload_hash() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        for (key, s) in &d.series {
            assert!(s.provenance.source_url.starts_with("https://"), "{key}");
            assert_eq!(
                s.provenance.payload_sha256.as_ref().unwrap().len(),
                64,
                "{key}"
            );
        }
    }

    #[test]
    fn statements_are_generated_only_from_published_levels() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        assert!(!d.statements.is_empty());
        for st in &d.statements {
            assert_eq!(st.rule_version, interpret::RULE_VERSION);
        }
        assert!(
            d.statements
                .iter()
                .any(|s| s.basis == Basis::Interpretation),
            "observation commentary is present and labelled as interpretation"
        );
    }

    #[test]
    fn the_aurora_grid_is_available_from_the_same_payloads() {
        let g = aurora_grid(&fixture_payloads(capture_time())).unwrap();
        assert_eq!(g.lon_count, 360);
    }

    #[test]
    fn a_feed_a_few_minutes_behind_the_clock_is_fresh_not_stale() {
        // The fixture's newest wind sample is 17:59; capture was 18:04:33.
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        let s = d
            .statuses
            .iter()
            .find(|s| s.product == "rtsw_wind_1m")
            .unwrap();
        assert_eq!(s.state, FeedState::Ok);
        assert_eq!(
            s.last_sample_time.unwrap().to_rfc3339(),
            "2026-09-06T17:59:00+00:00",
            "the newest sample, not the last row of an interleaved payload"
        );
    }

    #[test]
    fn a_quiet_bulletin_feed_is_not_reported_stale() {
        // Newest bulletin in the fixture was issued hours before capture. A
        // healthy feed with nothing new to say is fresh, not stale.
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        let s = d.statuses.iter().find(|s| s.product == "alerts").unwrap();
        assert_eq!(s.state, FeedState::Ok);
    }

    fn status_of(d: &Dashboard, product: Product) -> &ProductStatus {
        d.statuses
            .iter()
            .find(|s| s.product == product.key())
            .unwrap_or_else(|| panic!("no status row for {}", product.key()))
    }

    #[test]
    fn every_polled_product_has_exactly_one_status_row() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        let mut got: Vec<&str> = d.statuses.iter().map(|s| s.product.as_str()).collect();
        let mut want: Vec<&str> = Product::ALL.iter().map(|p| p.key()).collect();
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(got, want);
        // Products with no payload in this fixture set are unavailable, not absent.
        assert_eq!(
            status_of(&d, Product::GoesInstrumentSources).state,
            FeedState::Unavailable
        );
    }

    #[test]
    fn an_unchanged_payload_seen_recently_is_fresh_however_old_its_first_retrieval() {
        let now = capture_time();
        let mut payloads = fixture_payloads(now);
        for product in [
            Product::Alerts,
            Product::ThreeDayForecast,
            Product::NoaaScales,
        ] {
            let s = payloads.get_mut(product.key()).unwrap();
            s.retrieved_at = now - Duration::days(3);
            s.last_seen_at = now - Duration::minutes(2);
        }
        let d = assemble(Mode::Live, &payloads, now, "t".into());
        for product in [
            Product::Alerts,
            Product::ThreeDayForecast,
            Product::NoaaScales,
        ] {
            let s = status_of(&d, product);
            assert_eq!(s.state, FeedState::Ok, "{}", product.key());
            assert_eq!(s.last_success, Some(now - Duration::minutes(2)));
        }
        assert_eq!(
            d.series["noaa-swpc:rtsw_wind_1m:proton_speed"]
                .provenance
                .retrieved_at,
            now,
            "provenance keeps the first retrieval"
        );
    }

    #[test]
    fn a_failed_refresh_is_an_error_with_a_message_and_keeps_the_data() {
        let now = capture_time();
        let payloads = fixture_payloads(now);
        let mut failures = FetchFailures::new();
        failures.insert(
            Product::SolarWindMag.key().into(),
            FetchFailure {
                at: now,
                message: "provider returned HTTP 503".into(),
            },
        );
        failures.insert(
            Product::GoesInstrumentSources.key().into(),
            FetchFailure {
                at: now,
                message: "request failed: offline".into(),
            },
        );
        let d = assemble_with_failures(Mode::Live, &payloads, &failures, now, "t".into());
        let mag = status_of(&d, Product::SolarWindMag);
        assert_eq!(mag.state, FeedState::Error);
        let message = mag.message.as_deref().unwrap();
        assert!(message.contains("HTTP 503"), "{message}");
        assert!(message.contains("2026-09-06 18:05 UTC"), "{message}");
        assert!(
            d.series.contains_key("noaa-swpc:rtsw_mag_1m:bz_gsm"),
            "last-known-good is still charted"
        );
        // Never retrieved and failing: unavailable, but the reason is given.
        let sources = status_of(&d, Product::GoesInstrumentSources);
        assert_eq!(sources.state, FeedState::Unavailable);
        assert!(sources.message.as_deref().unwrap().contains("offline"));
        // Products that did not fail are unaffected.
        assert_eq!(status_of(&d, Product::SolarWindPlasma).state, FeedState::Ok);
    }

    #[test]
    fn kp_from_the_fallback_product_carries_that_products_provenance() {
        let now = capture_time();
        let mut payloads = fixture_payloads(now);
        payloads.insert(
            Product::PlanetaryKpForecast.key().into(),
            stored(
                Product::PlanetaryKpForecast.key(),
                kp::KP_FORECAST_URL,
                "{ broken",
                now,
            ),
        );
        let path = format!(
            "{}/../fixtures/captured/planetary_k_index.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let body = std::fs::read_to_string(path).unwrap();
        payloads.insert(
            Product::PlanetaryKp.key().into(),
            stored(Product::PlanetaryKp.key(), kp::KP_URL, &body, now),
        );
        let d = assemble(Mode::Live, &payloads, now, "t".into());
        assert!(
            !d.series
                .contains_key("noaa-swpc:planetary_k_index_forecast:kp_estimated"),
            "nothing is attributed to the product that failed to parse"
        );
        let series = &d.series["noaa-swpc:planetary_k_index:kp_estimated"];
        assert_eq!(series.provenance.source_url, kp::KP_URL);
        assert_eq!(
            series.provenance.payload_sha256.as_deref(),
            Some(crate::store::sha256_hex(&body).as_str())
        );
        assert!(!d.kp.is_empty());
        assert_eq!(
            status_of(&d, Product::PlanetaryKpForecast).state,
            FeedState::Error
        );
        let plain = status_of(&d, Product::PlanetaryKp);
        assert_eq!(plain.state, FeedState::Ok);
        assert!(plain.last_sample_time.is_some());
    }

    #[test]
    fn both_kp_products_are_reported_when_both_are_healthy() {
        let now = capture_time();
        let mut payloads = fixture_payloads(now);
        let path = format!(
            "{}/../fixtures/captured/planetary_k_index.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let body = std::fs::read_to_string(path).unwrap();
        payloads.insert(
            Product::PlanetaryKp.key().into(),
            stored(Product::PlanetaryKp.key(), kp::KP_URL, &body, now),
        );
        let d = assemble(Mode::Live, &payloads, now, "t".into());
        assert!(
            d.series
                .contains_key("noaa-swpc:planetary_k_index_forecast:kp_estimated")
        );
        assert!(
            !d.series
                .contains_key("noaa-swpc:planetary_k_index:kp_estimated")
        );
        assert_eq!(status_of(&d, Product::PlanetaryKp).state, FeedState::Ok);
        assert_eq!(
            status_of(&d, Product::PlanetaryKpForecast).state,
            FeedState::Ok
        );
    }

    #[test]
    fn two_goes_satellites_in_one_band_become_one_series() {
        // A primary changeover: GOES-18 until 12:01, GOES-19 from 12:01 on,
        // both reporting the 12:01 minute.
        let row = |t: &str, sat: u8, energy: &str, flux: f64| {
            format!(
                r#"{{"time_tag":"{t}","satellite":{sat},"flux":{flux:e},"observed_flux":{flux:e},"electron_correction":0.0,"electron_contaminaton":false,"energy":"{energy}"}}"#
            )
        };
        let mut rows = Vec::new();
        for (t, sat, flux) in [
            ("2026-09-06T12:00:00Z", 18, 1.0e-6),
            ("2026-09-06T12:01:00Z", 18, 2.0e-6),
            ("2026-09-06T12:01:00Z", 19, 2.5e-6),
            ("2026-09-06T12:02:00Z", 19, 3.0e-6),
        ] {
            rows.push(row(t, sat, "0.1-0.8nm", flux));
            rows.push(row(t, sat, "0.05-0.4nm", flux / 10.0));
        }
        // GOES-19 rows first in the payload: order must not decide the outcome.
        rows.rotate_left(4);
        let body = format!("[{}]", rows.join(","));
        let now = Utc.with_ymd_and_hms(2026, 9, 6, 12, 3, 0).unwrap();
        let mut payloads = Payloads::new();
        payloads.insert(
            Product::GoesXray.key().into(),
            stored(
                Product::GoesXray.key(),
                goes::PRIMARY_XRAYS_1DAY_URL,
                &body,
                now,
            ),
        );
        let d = assemble(Mode::Live, &payloads, now, "t".into());
        for key in [
            "noaa-swpc:goes_xrays_1day:xray_flux_long",
            "noaa-swpc:goes_xrays_1day:xray_flux_short",
        ] {
            let times: Vec<String> = d.series[key]
                .samples
                .iter()
                .map(|o| o.time.format("%H:%M").to_string())
                .collect();
            assert_eq!(times, ["12:00", "12:01", "12:02"], "{key}");
        }
        let long = &d.series["noaa-swpc:goes_xrays_1day:xray_flux_long"];
        assert_eq!(
            long.samples[0].value,
            Some(1.0e-6),
            "the older satellite is kept"
        );
        assert_eq!(
            long.samples[1].value,
            Some(2.5e-6),
            "the shared minute comes from the satellite still reporting"
        );
        assert_eq!(d.xray_satellite.as_deref(), Some("GOES-19"));
    }

    #[test]
    fn the_instrument_assignment_names_the_satellite_only_when_the_flux_cannot() {
        let now = capture_time();
        let path = format!(
            "{}/../fixtures/captured/goes_instrument_sources.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let body = std::fs::read_to_string(path).unwrap();
        let assignment = goes::parse_instrument_sources(&body).unwrap();
        let mut payloads = fixture_payloads(now);
        payloads.insert(
            Product::GoesInstrumentSources.key().into(),
            stored(
                Product::GoesInstrumentSources.key(),
                goes::INSTRUMENT_SOURCES_URL,
                &body,
                now,
            ),
        );
        let with_flux = assemble(Mode::Live, &payloads, now, "t".into());
        assert_eq!(
            status_of(&with_flux, Product::GoesInstrumentSources).state,
            FeedState::Ok
        );
        assert!(with_flux.xray_satellite.is_some());

        payloads.remove(Product::GoesXray.key());
        let without = assemble(Mode::Live, &payloads, now, "t".into());
        assert_eq!(without.xray_satellite, Some(assignment.primary));
    }

    #[test]
    fn a_prediction_product_has_no_last_sample_in_the_future() {
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            capture_time(),
            "t".into(),
        );
        let s = status_of(&d, Product::SolarCyclePredicted);
        assert_eq!(s.last_sample_time, None);
        assert_eq!(s.last_success, Some(capture_time()));
        for status in &d.statuses {
            assert!(
                status.last_sample_time.is_none_or(|t| t <= capture_time()),
                "{} reports a sample from the future",
                status.product
            );
        }
    }

    #[test]
    fn a_stale_cache_makes_no_present_tense_statements() {
        // An offline launch two days after the last successful refresh.
        let two_days_on = capture_time() + Duration::days(2);
        let d = assemble(
            Mode::Live,
            &fixture_payloads(capture_time()),
            two_days_on,
            "t".into(),
        );
        assert!(
            !d.statements
                .iter()
                .any(|s| s.basis == Basis::ProviderObservation),
            "an old scale status must not be stated as the current one"
        );
        let speed_key = "noaa-swpc:rtsw_wind_1m:proton_speed";
        assert!(d.series.contains_key(speed_key), "the cached chart remains");
        let headlines: Vec<&str> = d.statements.iter().map(|s| s.headline.as_str()).collect();
        assert!(
            headlines.contains(&"Current solar-wind speed unavailable"),
            "{headlines:?}"
        );
        assert!(
            headlines.contains(&"Current NOAA scale status unavailable"),
            "{headlines:?}"
        );
    }

    #[test]
    fn an_unreadable_bulletin_or_outlook_is_a_stated_gap() {
        let now = capture_time();
        let mut payloads = fixture_payloads(now);
        payloads.insert(
            Product::Alerts.key().into(),
            stored(Product::Alerts.key(), bulletins::URL, "{ broken", now),
        );
        payloads.insert(
            Product::ThreeDayForecast.key().into(),
            stored(
                Product::ThreeDayForecast.key(),
                forecast_text::THREE_DAY_URL,
                "not a forecast",
                now,
            ),
        );
        let d = assemble(Mode::Live, &payloads, now, "t".into());
        let headlines: Vec<&str> = d.statements.iter().map(|s| s.headline.as_str()).collect();
        assert!(headlines.contains(&"Alerts, watches and warnings unavailable"));
        assert!(headlines.contains(&"NOAA 3-day forecast unavailable"));
    }

    #[test]
    fn a_shared_dashboard_serializes_exactly_like_the_dashboard() {
        let p = fixture_payloads(capture_time());
        let d = assemble(Mode::Live, &p, capture_time(), "t".into());
        let plain = serde_json::to_string(&d).unwrap();
        let shared = serde_json::to_string(&SharedDashboard::from(d)).unwrap();
        assert_eq!(plain, shared, "the IPC shape must not change");
    }

    #[test]
    fn assembly_is_deterministic_for_the_same_inputs() {
        let p = fixture_payloads(capture_time());
        let a = assemble(Mode::Live, &p, capture_time(), "t".into());
        let b = assemble(Mode::Live, &p, capture_time(), "t".into());
        assert_eq!(a, b);
    }
}
