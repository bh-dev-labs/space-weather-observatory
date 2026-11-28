//! Fixture-only tests: a cache built from `fixtures/captured/`, a fixed clock,
//! no network. Mirrors the snapshot table in `src-tauri/src/store.rs`.

use chrono::{DateTime, Utc};
use rmcp::handler::server::wrapper::Parameters;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use swo_mcp::detail::{FlaresRequest, KpRequest};
use swo_mcp::{
    ExplainRequest, SaveReportRequest, SolarWindRequest, SwoServer, glossary, ollama, reports,
};

const CAPTURED_AT: &str = "2026-09-06T18:04:00Z";

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn fixture(name: &str) -> String {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/captured/");
    std::fs::read_to_string(format!("{dir}{name}")).unwrap()
}

/// The schema-1 tables: one row per distinct payload, stamped only with the
/// time it was first retrieved.
const SCHEMA_1: &str = "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE snapshots (
         id INTEGER PRIMARY KEY AUTOINCREMENT,
         product TEXT NOT NULL, source_url TEXT NOT NULL,
         retrieved_at TEXT NOT NULL, sha256 TEXT NOT NULL, payload TEXT NOT NULL,
         UNIQUE (product, sha256));
     INSERT INTO meta VALUES ('schema_version', '1');";

/// What the schema-2 migration adds: the most recent fetch that returned the
/// same bytes, backfilled from `retrieved_at`.
const SCHEMA_2_MIGRATION: &str = "ALTER TABLE snapshots ADD COLUMN last_seen_at TEXT;
     UPDATE snapshots SET last_seen_at = retrieved_at;
     UPDATE meta SET value = '2' WHERE key = 'schema_version';";

/// A cache as the app before `last_seen_at` wrote it, with the solar wind only.
fn schema_1_cache() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA_1).unwrap();
    insert_wind(&conn);
    conn
}

/// The current (schema 2) cache with the solar wind only.
fn cache() -> Connection {
    let conn = schema_1_cache();
    conn.execute_batch(SCHEMA_2_MIGRATION).unwrap();
    conn
}

/// Record that a later fetch of `product` returned the bytes it stored first.
fn seen_again(conn: &Connection, product: &str, at: &str) {
    let rows = conn
        .execute(
            "UPDATE snapshots SET last_seen_at = ?2
             WHERE id = (SELECT MIN(id) FROM snapshots WHERE product = ?1)",
            params![product, t(at).to_rfc3339()],
        )
        .unwrap();
    assert_eq!(rows, 1, "{product} has a snapshot to re-see");
}

fn sha256_hex(payload: &str) -> String {
    Sha256::digest(payload.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn insert_wind(conn: &Connection) {
    insert(
        conn,
        &[
            (
                "rtsw_wind_1m",
                "rtsw_wind_1m.json",
                swo_core::parse::rtsw::WIND_URL,
            ),
            (
                "rtsw_mag_1m",
                "rtsw_mag_1m.json",
                swo_core::parse::rtsw::MAG_URL,
            ),
        ],
    );
}

fn insert(conn: &Connection, products: &[(&str, &str, &str)]) {
    let has_last_seen = conn
        .prepare("SELECT last_seen_at FROM snapshots LIMIT 0")
        .is_ok();
    for &(product, file, url) in products {
        let payload = fixture(file);
        let sha = sha256_hex(&payload);
        conn.execute(
            "INSERT INTO snapshots (product, source_url, retrieved_at, sha256, payload)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            // Stored the way the desktop app writes it (`DateTime<Utc>::to_rfc3339`,
            // fixed "+00:00" offset) so string ordering in queries matches production.
            params![product, url, t(CAPTURED_AT).to_rfc3339(), sha, payload],
        )
        .unwrap();
        if has_last_seen {
            conn.execute(
                "UPDATE snapshots SET last_seen_at = retrieved_at WHERE last_seen_at IS NULL",
                [],
            )
            .unwrap();
        }
    }
}

/// Every product the app caches, as captured on 2026-09-06.
fn full_cache() -> Connection {
    use swo_core::parse::*;
    let conn = cache();
    insert(
        &conn,
        &[
            (
                "goes_xrays_1day",
                "goes_primary_xrays_1day.json",
                goes::PRIMARY_XRAYS_1DAY_URL,
            ),
            (
                "goes_instrument_sources",
                "goes_instrument_sources.json",
                goes::INSTRUMENT_SOURCES_URL,
            ),
            ("planetary_k_index", "planetary_k_index.json", kp::KP_URL),
            (
                "planetary_k_index_forecast",
                "planetary_k_index_forecast.json",
                kp::KP_FORECAST_URL,
            ),
            ("noaa_scales", "noaa_scales.json", scales::URL),
            ("alerts", "alerts.json", bulletins::URL),
            (
                "ovation_aurora_latest",
                "ovation_aurora_latest.json",
                ovation::URL,
            ),
            (
                "three_day_forecast",
                "3-day-forecast.txt",
                forecast_text::THREE_DAY_URL,
            ),
            (
                "three_day_geomag_forecast",
                "3-day-geomag-forecast.txt",
                forecast_text::GEOMAG_URL,
            ),
            (
                "solar_cycle_observed",
                "observed_solar_cycle_indices.json",
                solar_cycle::OBSERVED_URL,
            ),
            (
                "solar_cycle_predicted",
                "predicted_solar_cycle.json",
                solar_cycle::PREDICTED_URL,
            ),
        ],
    );
    conn
}

fn full_server() -> SwoServer {
    SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-06T18:30:00Z"))
}

/// A fresh, empty directory under Cargo's per-test temp dir.
fn reports_dir(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const REPORT_BODY: &str =
    "**Calm.** The solar wind is ordinary and no storms are in progress or forecast by NOAA.";

fn server() -> SwoServer {
    SwoServer::from_connection(cache())
        .unwrap()
        .with_fixed_now(t("2026-09-06T18:30:00Z"))
}

#[tokio::test]
async fn list_products_reports_availability_and_age() {
    let list = server().list_products().await.unwrap().0;
    let wind = list
        .products
        .iter()
        .find(|p| p.product == "rtsw_wind_1m")
        .unwrap();
    assert!(wind.available);
    assert_eq!(wind.age_minutes, Some(26));
    assert_eq!(wind.snapshot_count, 1);
    let kp = list
        .products
        .iter()
        .find(|p| p.product == "planetary_k_index")
        .unwrap();
    assert!(!kp.available, "absent products are reported, not invented");
}

#[tokio::test]
async fn solar_wind_carries_provenance_and_consistent_summary() {
    let req = SolarWindRequest {
        window_minutes: Some(60),
        at: None,
    };
    let r = server().get_solar_wind(Parameters(req)).await.unwrap().0;

    assert_eq!(r.sources.len(), 2);
    assert!(
        r.sources
            .iter()
            .all(|s| s.retrieved_at == "2026-09-06T18:04:00Z")
    );
    assert!(r.sources.iter().all(|s| s.payload_sha256.len() == 64));

    // Samples are oldest-first and inside the window.
    let times: Vec<&str> = r.speed_km_s.iter().map(|s| s.time.as_str()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]));
    assert!(
        times
            .iter()
            .all(|&x| x >= r.window_start.as_str() && x <= r.window_end.as_str())
    );

    // Summary agrees with the samples it summarises.
    let s = &r.summary.speed_km_s;
    let vals: Vec<f64> = r.speed_km_s.iter().filter_map(|x| x.value).collect();
    assert_eq!(s.max, vals.iter().copied().reduce(f64::max));
    assert_eq!(s.missing, r.speed_km_s.len() - vals.len());
    assert!(r.summary.bz_southward_minutes <= r.bz_gsm_nt.len());
}

#[tokio::test]
async fn replay_at_exactly_the_capture_instant_finds_the_snapshot() {
    let req = SolarWindRequest {
        window_minutes: Some(60),
        at: Some(CAPTURED_AT.into()),
    };
    let r = server().get_solar_wind(Parameters(req)).await.unwrap().0;
    assert_eq!(r.sources.len(), 2);
}

#[tokio::test]
async fn replay_before_first_snapshot_is_an_error_not_a_guess() {
    let req = SolarWindRequest {
        window_minutes: None,
        at: Some("2026-09-01T00:00:00Z".into()),
    };
    assert!(server().get_solar_wind(Parameters(req)).await.is_err());
}

#[tokio::test]
async fn rejects_an_unknown_schema() {
    let conn = cache();
    conn.execute(
        "UPDATE meta SET value = '99' WHERE key = 'schema_version'",
        [],
    )
    .unwrap();
    assert!(SwoServer::from_connection(conn).is_err());
}

// ---------------------------------------------------------------- first seen vs last seen

#[tokio::test]
async fn an_unchanged_feed_that_is_still_being_fetched_is_not_stale() {
    // Two days on, every product still returns the bytes captured on 2026-09-06,
    // and the app confirmed that four minutes ago.
    let conn = full_cache();
    for product in swo_mcp::PRODUCTS {
        seen_again(&conn, product, "2026-09-08T18:00:00Z");
    }
    let server = SwoServer::from_connection(conn)
        .unwrap()
        .with_fixed_now(t("2026-09-08T18:04:00Z"));

    let d = server.get_dashboard().await.unwrap().0;
    assert_eq!(d.oldest_retrieval_age_minutes, Some(4));
    assert_eq!(d.realtime_retrieval_age_minutes, Some(4));
    assert!(d.stale_data_warning.is_none(), "{:?}", d.stale_data_warning);
    // Provenance still says when these bytes first arrived.
    let alerts = d.bulletins.unwrap().source;
    assert_eq!(alerts.retrieved_at, CAPTURED_AT);
    assert_eq!(alerts.last_seen_at, "2026-09-08T18:00:00Z");
    assert_eq!(alerts.retrieved_age_minutes, 4);
    // Seeing the same bytes again is not a change of data.
    assert_eq!(
        d.data_fingerprint,
        full_server()
            .get_dashboard()
            .await
            .unwrap()
            .0
            .data_fingerprint
    );

    let list = server.list_products().await.unwrap().0;
    assert!(list.products.iter().all(|p| p.age_minutes == Some(4)));
    assert!(
        list.products
            .iter()
            .all(|p| p.retrieved_at.as_deref() == Some(CAPTURED_AT))
    );

    let kp = server
        .get_kp(Parameters(KpRequest::default()))
        .await
        .unwrap()
        .0;
    assert!(kp.sources.iter().all(|s| s.retrieved_age_minutes == 4));
}

#[tokio::test]
async fn a_schema_1_cache_is_read_with_first_seen_standing_in_for_last_seen() {
    let server = SwoServer::from_connection(schema_1_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-06T18:30:00Z"));

    let list = server.list_products().await.unwrap().0;
    let wind = list
        .products
        .iter()
        .find(|p| p.product == "rtsw_wind_1m")
        .unwrap();
    assert_eq!(wind.age_minutes, Some(26));
    assert_eq!(wind.retrieved_at.as_deref(), Some(CAPTURED_AT));
    assert_eq!(wind.last_seen_at, wind.retrieved_at);

    let d = server.get_dashboard().await.unwrap().0;
    assert_eq!(d.realtime_retrieval_age_minutes, Some(26));
    let sources = d.solar_wind.unwrap().sources;
    assert!(sources.iter().all(|s| s.last_seen_at == CAPTURED_AT));

    let req = SolarWindRequest {
        window_minutes: Some(60),
        at: Some(CAPTURED_AT.into()),
    };
    let replay = server.get_solar_wind(Parameters(req)).await.unwrap().0;
    assert_eq!(replay.sources.len(), 2);
}

#[tokio::test]
async fn a_row_not_yet_backfilled_counts_from_when_it_was_first_seen() {
    let conn = cache();
    conn.execute("UPDATE snapshots SET last_seen_at = NULL", [])
        .unwrap();
    let server = SwoServer::from_connection(conn)
        .unwrap()
        .with_fixed_now(t("2026-09-06T18:30:00Z"));
    let d = server.get_dashboard().await.unwrap().0;
    assert_eq!(d.realtime_retrieval_age_minutes, Some(26));
    let sources = d.solar_wind.unwrap().sources;
    assert!(sources.iter().all(|s| s.last_seen_at == CAPTURED_AT));
}

#[tokio::test]
async fn the_latest_snapshot_is_the_one_seen_most_recently_while_replay_goes_by_first_seen() {
    // 18:04 payload A arrives; 18:10 the provider serves B; 18:20 it serves A again.
    let conn = cache();
    let a = fixture("rtsw_wind_1m.json");
    let b = format!("{a}\n"); // same readings, different bytes
    conn.execute(
        "INSERT INTO snapshots (product, source_url, retrieved_at, last_seen_at, sha256, payload)
         VALUES ('rtsw_wind_1m', ?1, ?2, ?2, ?3, ?4)",
        params![
            swo_core::parse::rtsw::WIND_URL,
            t("2026-09-06T18:10:00Z").to_rfc3339(),
            sha256_hex(&b),
            b
        ],
    )
    .unwrap();
    seen_again(&conn, "rtsw_wind_1m", "2026-09-06T18:20:00Z");
    let server = SwoServer::from_connection(conn)
        .unwrap()
        .with_fixed_now(t("2026-09-06T18:30:00Z"));
    let wind_source = |at: Option<&str>| {
        let server = server.clone();
        let req = SolarWindRequest {
            window_minutes: Some(60),
            at: at.map(String::from),
        };
        async move {
            let r = server.get_solar_wind(Parameters(req)).await.unwrap().0;
            r.sources
                .into_iter()
                .find(|s| s.product == "rtsw_wind_1m")
                .unwrap()
        }
    };

    // Now: A is what the provider is serving, though B was stored later.
    let latest = wind_source(None).await;
    assert_eq!(latest.payload_sha256, sha256_hex(&a));
    assert_eq!(latest.retrieved_at, CAPTURED_AT);
    assert_eq!(latest.last_seen_at, "2026-09-06T18:20:00Z");
    let list = server.list_products().await.unwrap().0;
    let wind = list
        .products
        .iter()
        .find(|p| p.product == "rtsw_wind_1m")
        .unwrap();
    assert_eq!((wind.age_minutes, wind.snapshot_count), (Some(10), 2));

    // Replay at 18:15: B was the newest payload published by then.
    let then = wind_source(Some("2026-09-06T18:15:00Z")).await;
    assert_eq!(then.payload_sha256, sha256_hex(&b));
    assert_eq!(then.last_seen_at, "2026-09-06T18:10:00Z");

    // Replay at 18:05: A, and the replay does not know A will be seen at 18:20.
    let earlier = wind_source(Some("2026-09-06T18:05:00Z")).await;
    assert_eq!(earlier.payload_sha256, sha256_hex(&a));
    assert_eq!(earlier.last_seen_at, "2026-09-06T18:05:00Z");
}

// ---------------------------------------------------------------- dashboard

#[tokio::test]
async fn dashboard_covers_every_panel_from_the_captured_products() {
    let d = full_server().get_dashboard().await.unwrap().0;
    assert!(d.unavailable.is_empty(), "{:?}", d.unavailable);
    assert!(d.solar_wind.is_some() && d.xray_flux.is_some() && d.kp_index.is_some());
    assert!(d.noaa_scales.is_some() && d.bulletins.is_some() && d.three_day_forecast.is_some());
    assert!(d.aurora.is_some() && d.solar_cycle.is_some());
    assert!(!d.statements.is_empty());
    assert_eq!(d.oldest_retrieval_age_minutes, Some(26));
    assert!(
        d.stale_data_warning.is_none(),
        "26-minute-old data is not stale"
    );

    // The latest X-ray class is what the app's classifier says about the latest flux.
    let x = d.xray_flux.unwrap();
    let class =
        swo_core::flare::classify(x.latest_flux_w_m2.unwrap(), swo_core::flare::XrayBand::Long)
            .unwrap();
    assert_eq!(x.latest_class, Some(class.format()));
}

#[tokio::test]
async fn missing_products_are_reported_missing_never_quiet() {
    let d = server().get_dashboard().await.unwrap().0; // wind + mag only
    assert!(d.solar_wind.is_some());
    assert!(d.kp_index.is_none() && d.noaa_scales.is_none());
    assert!(d.unavailable.iter().any(|u| u.starts_with("noaa_scales")));
    assert!(
        d.statements
            .iter()
            .any(|s| s.headline == "NOAA scale status unavailable")
    );
}

#[tokio::test]
async fn old_data_carries_a_warning() {
    let server = SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-08T18:04:00Z"));
    let d = server.get_dashboard().await.unwrap().0;
    assert!(d.stale_data_warning.unwrap().contains("2 days"));
    // An interval only counts as "latest" if it had begun when the data was retrieved.
    let latest = d.kp_index.unwrap().latest.unwrap();
    assert!(latest.interval_start.as_str() <= CAPTURED_AT);
}

#[tokio::test]
async fn fingerprint_changes_only_when_the_data_changes() {
    let a = full_server()
        .get_dashboard()
        .await
        .unwrap()
        .0
        .data_fingerprint;
    let later = SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-06T19:30:00Z"));
    assert_eq!(
        a,
        later.get_dashboard().await.unwrap().0.data_fingerprint,
        "time alone does not change it"
    );
    assert_ne!(
        a,
        server().get_dashboard().await.unwrap().0.data_fingerprint
    );
}

// ---------------------------------------------------------------- detail tools

#[tokio::test]
async fn kp_kinds_are_never_merged() {
    let r = full_server()
        .get_kp(Parameters(KpRequest::default()))
        .await
        .unwrap()
        .0;
    assert!(r.observed.iter().all(|p| p.kind == "observed"));
    assert!(r.estimated.iter().all(|p| p.kind == "NOAA estimate"));
    assert!(r.forecast.iter().all(|p| p.kind == "forecast"));
    assert!(!r.forecast.is_empty() && !(r.observed.is_empty() && r.estimated.is_empty()));
    // Nothing labelled as measured begins after the retrieval.
    assert!(
        r.observed
            .iter()
            .chain(&r.estimated)
            .all(|p| p.interval_start.as_str() <= CAPTURED_AT)
    );
    assert!(
        r.estimated_not_yet_begun
            .iter()
            .all(|p| p.interval_start.as_str() > CAPTURED_AT)
    );
}

#[tokio::test]
async fn flare_events_agree_with_the_classifier_and_threshold() {
    let req = FlaresRequest {
        min_class: Some("b".into()),
        at: None,
    };
    let r = full_server()
        .get_xray_flares(Parameters(req))
        .await
        .unwrap()
        .0;
    assert_eq!(r.min_class, "B");
    assert!(r.peak_class.is_some() && r.background_class.is_some());
    for e in &r.events {
        assert!(e.peak_flux_w_m2 >= 1e-7, "event below the B floor");
        assert!(e.start <= e.peak_time);
        let class =
            swo_core::flare::classify(e.peak_flux_w_m2, swo_core::flare::XrayBand::Long).unwrap();
        assert_eq!(e.peak_class, class.format());
    }
    // An X threshold can only ever report X-class peaks.
    let x = FlaresRequest {
        min_class: Some("X".into()),
        at: None,
    };
    let r = full_server()
        .get_xray_flares(Parameters(x))
        .await
        .unwrap()
        .0;
    assert!(r.events.iter().all(|e| e.peak_class.starts_with('X')));

    let bad = FlaresRequest {
        min_class: Some("Z".into()),
        at: None,
    };
    assert!(
        full_server()
            .get_xray_flares(Parameters(bad))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn interpretation_comes_from_the_rule_layer() {
    let r = full_server().get_interpretation().await.unwrap().0;
    assert_eq!(r.rule_version, swo_core::interpret::RULE_VERSION);
    assert!(!r.statements.is_empty());
    assert!(
        r.statements
            .iter()
            .all(|s| s.rule_version == r.rule_version && !s.source_ref.is_empty())
    );
    assert!(
        r.statements.iter().any(|s| s.basis == "Interpretation"),
        "the solar-wind note is labelled as interpretation"
    );
}

// ---------------------------------------------------------------- explanations

#[tokio::test]
async fn every_reading_has_a_complete_explanation() {
    let all = full_server()
        .explain_reading(Parameters(ExplainRequest::default()))
        .await
        .unwrap()
        .0;
    assert_eq!(all.entries.len(), glossary::ids().len());
    for e in &all.entries {
        for text in [
            &e.what_it_is,
            &e.how_to_read_it,
            &e.why_it_matters,
            &e.caveats,
        ] {
            assert!(text.len() > 40, "{} has a thin explanation", e.id);
        }
    }
}

#[tokio::test]
async fn explain_reading_matches_loosely_and_attaches_the_current_value() {
    let server = full_server();
    for (query, id) in [
        ("bz", "bz"),
        ("Bz (GSM)", "bz"),
        ("solar wind density", "solar_wind_density"),
        ("the Kp number", "kp_index"),
        ("flare class", "xray_flux"),
        ("G scale", "noaa_scales"),
        ("northern lights", "aurora"),
    ] {
        let req = ExplainRequest {
            reading: Some(query.into()),
        };
        let r = server.explain_reading(Parameters(req)).await.unwrap().0;
        assert_eq!(r.entries[0].id, id, "query {query:?}");
        assert!(
            r.current.is_some(),
            "{id} has a current value in the full cache"
        );
    }
    let req = ExplainRequest {
        reading: Some("nonsense".into()),
    };
    let err = server.explain_reading(Parameters(req)).await.err().unwrap();
    assert!(
        err.contains("kp_index"),
        "the error lists valid ids so a model can correct itself"
    );
}

#[test]
fn every_glossary_field_exists_on_the_dashboard() {
    let conn = full_cache();
    let board =
        serde_json::to_value(swo_mcp::dashboard::build(&conn, t("2026-09-06T18:30:00Z"))).unwrap();
    for e in glossary::all()
        .iter()
        .filter(|e| !e.dashboard_field.starts_with(['(', '*']))
    {
        let found = e
            .dashboard_field
            .split('.')
            .try_fold(&board, |v, k| v.get(k));
        assert!(
            found.is_some_and(|v| !v.is_null()),
            "{} points at missing field {}",
            e.id,
            e.dashboard_field
        );
    }
}

// ---------------------------------------------------------------- reports

#[tokio::test]
async fn a_saved_report_is_framed_with_computed_numbers_and_stays_current() {
    let server = full_server().with_reports_dir(reports_dir("saved"));
    let before = server.get_report().await.unwrap().0;
    assert!(before.report.is_none() && !before.freshness.is_current);

    let req = SaveReportRequest {
        summary_markdown: REPORT_BODY.into(),
        model: "test-model".into(),
    };
    let saved = server.save_report(Parameters(req)).await.unwrap().0;
    assert!(
        saved.headline.starts_with("Calm. The solar wind"),
        "markdown markers are stripped: {}",
        saved.headline
    );
    let on_disk = std::fs::read_to_string(&saved.path).unwrap();

    let status = server.get_report().await.unwrap().0;
    assert!(
        status.freshness.is_current,
        "{:?}",
        status.freshness.reasons
    );
    let report = status.report.unwrap();
    assert_eq!(report.markdown, on_disk);
    assert!(report.markdown.contains(REPORT_BODY));
    assert!(report.markdown.contains("## Readings at a glance"));
    assert!(
        report.markdown.contains("test-model")
            && report.markdown.contains("not an official forecast")
    );
    // The speed in the table is the dashboard's, to the rounding a person would use.
    let speed = server
        .get_dashboard()
        .await
        .unwrap()
        .0
        .solar_wind
        .unwrap()
        .speed_km_s
        .latest
        .unwrap();
    assert!(
        report
            .markdown
            .contains(&format!("| Solar-wind speed | {speed:.0} km/s |"))
    );
}

#[tokio::test]
async fn a_report_goes_out_of_date_when_data_changes_or_time_passes() {
    let dir = reports_dir("stale");
    let req = || {
        Parameters(SaveReportRequest {
            summary_markdown: REPORT_BODY.into(),
            model: "m".into(),
        })
    };
    full_server()
        .with_reports_dir(&dir)
        .save_report(req())
        .await
        .unwrap();

    // Same data, seven hours later.
    let later = SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-07T01:31:00Z"))
        .with_reports_dir(&dir);
    let f = later.get_report().await.unwrap().0.freshness;
    assert!(
        !f.is_current && f.reasons.iter().any(|r| r.contains("hours old")),
        "{:?}",
        f.reasons
    );

    // Same time, different data.
    let other = server().with_reports_dir(&dir);
    let f = other.get_report().await.unwrap().0.freshness;
    assert!(
        !f.is_current && f.reasons.iter().any(|r| r.contains("data has changed")),
        "{:?}",
        f.reasons
    );
}

#[tokio::test]
async fn an_empty_report_is_rejected_and_old_data_is_flagged_in_the_frame() {
    let server = SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-08T18:04:00Z"))
        .with_reports_dir(reports_dir("frame"));
    let empty = SaveReportRequest {
        summary_markdown: "  ".into(),
        model: "m".into(),
    };
    assert!(server.save_report(Parameters(empty)).await.is_err());

    let (report, _) = server.store_report(REPORT_BODY, "m").unwrap();
    let warning = report.markdown.find("**Old data.**").expect("stale frame");
    assert!(
        warning < report.markdown.find(REPORT_BODY).unwrap(),
        "the warning precedes the prose"
    );
}

#[tokio::test]
async fn report_tools_need_a_reports_directory() {
    assert!(full_server().get_report().await.is_err());
}

#[test]
fn freshness_without_a_report_asks_for_one() {
    let conn = full_cache();
    let now = t("2026-09-06T18:30:00Z");
    let f = reports::freshness(None, &swo_mcp::dashboard::build(&conn, now), now);
    assert!(!f.is_current && f.report_age_minutes.is_none());
}

// ---------------------------------------------------------------- local-model driver

#[test]
fn thinking_blocks_are_removed_from_model_output() {
    assert_eq!(
        ollama::strip_thinking("<think>hmm\nok</think>\n\n**Calm.**"),
        "**Calm.**"
    );
    assert_eq!(ollama::strip_thinking("no tags"), "no tags");
    assert_eq!(
        ollama::strip_thinking("a <think>one</think>b <think>two</think>c"),
        "a b c"
    );
}

#[test]
fn a_stray_closing_tag_does_not_hide_a_later_thinking_block() {
    // The closing tag is searched for after the opening one, not from the start.
    assert_eq!(
        ollama::strip_thinking("</think> stray <think>hidden</think> **Calm.**"),
        "</think> stray  **Calm.**"
    );
}

#[test]
fn an_unclosed_thinking_block_is_dropped_to_the_end() {
    assert_eq!(
        ollama::strip_thinking("**Calm.**\n<think>and then the reply was cut off"),
        "**Calm.**"
    );
    assert_eq!(
        ollama::strip_thinking("</think> stray <think>"),
        "</think> stray"
    );
    assert_eq!(ollama::strip_thinking("<think>only thoughts"), "");
}

#[test]
fn only_loopback_endpoints_bypass_the_proxy() {
    for local in [
        "http://127.0.0.1:11434",
        "http://127.8.9.10:11434",
        "http://localhost:11434",
        "http://LOCALHOST",
        "http://[::1]:11434",
    ] {
        assert!(ollama::is_loopback_endpoint(local), "{local}");
    }
    for remote in [
        "http://192.168.1.20:11434",
        "http://ollama.example:11434",
        "http://localhost.example:11434",
        "http://127.0.0.1.example:11434",
        "http://[2001:db8::1]:11434",
        "not a url",
    ] {
        assert!(!ollama::is_loopback_endpoint(remote), "{remote}");
    }
}

/// Serves one HTTP reply on a loopback port, then closes.
fn serve_once(reply: String) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // The request is a bodiless GET, so its headers are all there is to read.
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        stream.write_all(reply.as_bytes()).unwrap();
    });
    (addr, handle)
}

#[tokio::test]
async fn a_redirect_from_the_model_endpoint_is_refused_not_followed() {
    // Where the redirect points. Nothing may ever connect to it.
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let target = format!("http://{}/api/tags", elsewhere.local_addr().unwrap());

    let (addr, served) = serve_once(format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    ));
    let mut llm = ollama::Ollama::with_host(&addr.to_string(), None).unwrap();
    let err = llm.model().await.unwrap_err();
    served.join().unwrap();

    assert!(err.contains("redirect") && err.contains(&target), "{err}");
    assert_eq!(
        elsewhere.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "the redirect target was never contacted"
    );
}

#[tokio::test]
async fn chat_tools_are_read_only_and_all_dispatchable() {
    let server = full_server().with_reports_dir(reports_dir("chat"));
    let tools = server.chat_tools();
    assert!(
        tools
            .iter()
            .all(|t| t.name != "save_report" && t.name != "get_solar_wind")
    );
    for tool in &tools {
        let result = server
            .call_tool_json(&tool.name, serde_json::Value::Null)
            .await;
        assert!(
            result.is_ok(),
            "{} failed with no arguments: {result:?}",
            tool.name
        );
    }
    // Arguments sent as a JSON string, as some small models do.
    let v = server
        .call_tool_json("explain_reading", serde_json::json!("{\"reading\":\"bz\"}"))
        .await
        .unwrap();
    assert_eq!(v["entries"][0]["id"], "bz");
    assert!(
        server
            .call_tool_json("save_report", serde_json::json!({}))
            .await
            .is_err()
    );
}

#[test]
fn the_footer_reports_the_age_of_real_time_data_not_of_monthly_products() {
    let now = t("2026-09-06T18:30:00Z");
    let mut d = swo_mcp::dashboard::build(&full_cache(), now);
    assert_eq!(d.realtime_retrieval_age_minutes, Some(26));
    // As in a live cache: solar wind just refreshed, the monthly solar cycle two days ago.
    d.realtime_retrieval_age_minutes = Some(2);
    d.oldest_retrieval_age_minutes = Some(2988);
    let md = reports::compose(&d, REPORT_BODY, "m", now).markdown;
    assert!(
        md.contains("real-time readings retrieved 2 minutes before this report"),
        "{md}"
    );
    assert!(md.contains("(slower-changing products up to 2 days before)"));
    assert!(!md.contains("the oldest was retrieved"));
}

// ---------------------------------------------------------------- client registration

#[test]
fn registering_merges_into_an_existing_config_and_is_idempotent() {
    use swo_mcp::register::{Change, SERVER_NAME, remove, upsert};
    let existing = r#"{ "mcpServers": { "other": { "command": "/bin/other", "args": ["x"] } }, "preferences": { "a": 1 } }"#;

    let (text, change) = upsert(Some(existing), "/usr/local/bin/swo-mcp").unwrap();
    assert_eq!(change, Change::Added);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["mcpServers"][SERVER_NAME]["command"],
        "/usr/local/bin/swo-mcp"
    );
    assert_eq!(
        v["mcpServers"]["other"]["args"][0], "x",
        "other servers are kept"
    );
    assert_eq!(v["preferences"]["a"], 1, "other settings are kept");

    assert_eq!(
        upsert(Some(&text), "/usr/local/bin/swo-mcp").unwrap().1,
        Change::AlreadyCurrent
    );
    assert_eq!(
        upsert(Some(&text), "/elsewhere/swo-mcp").unwrap().1,
        Change::Updated
    );

    let (text, change) = remove(Some(&text)).unwrap();
    assert_eq!(change, Change::Removed);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v["mcpServers"].get(SERVER_NAME).is_none() && v["mcpServers"].get("other").is_some());
    assert_eq!(remove(Some(&text)).unwrap().1, Change::NotPresent);

    // No file yet.
    let (text, change) = upsert(None, "/x").unwrap();
    assert_eq!(change, Change::Added);
    assert!(text.contains(SERVER_NAME));
}

#[test]
fn a_config_that_is_not_valid_json_is_refused_not_repaired() {
    use swo_mcp::register::upsert;
    assert!(upsert(Some("{ not json"), "/x").is_err());
    assert!(upsert(Some("[1, 2]"), "/x").is_err());
    assert!(upsert(Some(r#"{ "mcpServers": [] }"#), "/x").is_err());
}

#[test]
fn editing_a_config_file_backs_it_up_first_and_skips_no_op_writes() {
    use swo_mcp::register::{Change, edit_file, upsert};
    let path = reports_dir("register").join("claude_desktop_config.json");
    let original = r#"{"mcpServers":{"other":{"command":"/bin/other"}}}"#;
    std::fs::write(&path, original).unwrap();

    let (change, backup) = edit_file(&path, "STAMP", |c| upsert(c, "/x/swo-mcp")).unwrap();
    assert_eq!(change, Change::Added);
    assert_eq!(
        std::fs::read_to_string(backup.unwrap()).unwrap(),
        original,
        "the backup is the untouched original"
    );

    let (change, backup) = edit_file(&path, "STAMP2", |c| upsert(c, "/x/swo-mcp")).unwrap();
    assert_eq!(change, Change::AlreadyCurrent);
    assert!(
        backup.is_none(),
        "nothing changed, so nothing was written or backed up"
    );

    std::fs::write(&path, "{ broken").unwrap();
    assert!(edit_file(&path, "STAMP3", |c| upsert(c, "/x/swo-mcp")).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{ broken",
        "a broken file is left exactly as it was"
    );
}

#[tokio::test]
async fn a_server_started_before_the_cache_exists_explains_itself_then_recovers() {
    let db = reports_dir("lazy").join("observatory.sqlite3");
    let server = SwoServer::lazy(&db);
    let err = server.get_dashboard().await.err().unwrap();
    assert!(err.contains("Open the desktop app"), "{err}");
    // What a reading *is* needs no data; only the current value is missing.
    let req = ExplainRequest {
        reading: Some("kp".into()),
    };
    let explained = server.explain_reading(Parameters(req)).await.unwrap().0;
    assert!(explained.entries[0].id == "kp_index" && explained.current.is_none());

    // The desktop app runs for the first time; the same server picks the cache up.
    full_cache()
        .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
        .unwrap();
    assert!(server.get_dashboard().await.unwrap().0.solar_wind.is_some());
}

// ---------------------------------------------------------------- status rollup

#[test]
fn status_rolls_up_the_latest_readings_on_one_screen() {
    let d = full_server().dashboard().unwrap();
    let out = swo_mcp::status::render(&d);
    // Header with the clock and data age.
    assert!(out.contains("status at 2026-09-06 18:30 UTC"), "{out}");
    assert!(out.contains("data 26 minutes old"), "{out}");
    // The NOW line: scales, Kp, wind, Bz, X-ray, all from the fixture.
    assert!(out.contains("G0 / R0 / S0"), "{out}");
    assert!(out.contains("Kp 1.33 (NOAA estimate, quiet)"), "{out}");
    assert!(out.contains("Wind 346 km/s"), "{out}");
    assert!(out.contains("Bz -0.3 nT"), "{out}");
    assert!(out.contains("X-ray B3.7 (24 h peak C5.1)"), "{out}");
    // Outlook: NOAA's three days, with the scale where NOAA printed one.
    assert!(out.contains("2026-09-08 Kp 4.67 (G1)"), "{out}");
    // The app's own statements, with their basis.
    assert!(
        out.contains("NOAA forecasts G1 conditions are possible for 8 September"),
        "{out}"
    );
    assert!(out.contains("[NOAA SWPC forecast]"), "{out}");
    // Bulletins: count, status, scale, headline, issue time.
    assert!(out.contains("1 active, 3 issued in the last 24 h"), "{out}");
    assert!(
        out.contains("12:12  active  G1  WATCH: Geomagnetic Storm Category G1 Predicted"),
        "{out}"
    );
    assert!(
        out.contains("11:55  issued  S1  SUMMARY: Proton Event 10MeV"),
        "{out}"
    );
    assert!(!out.contains("STALE"), "{out}");
    assert!(out.contains("fingerprint ecfb7cf8b5b89bae"), "{out}");
}

#[test]
fn status_warns_loudly_when_the_cache_is_stale() {
    let server = SwoServer::from_connection(full_cache())
        .unwrap()
        .with_fixed_now(t("2026-09-08T18:04:00Z"));
    let out = swo_mcp::status::render(&server.dashboard().unwrap());
    assert!(out.contains("STALE DATA"), "{out}");
    assert!(out.contains("2 days"), "{out}");
}

#[test]
fn status_names_missing_panels_instead_of_implying_quiet() {
    // Only solar wind is cached: every other panel must be listed as unavailable.
    let out = swo_mcp::status::render(&server().dashboard().unwrap());
    assert!(out.contains("Wind 346 km/s"), "{out}");
    assert!(out.contains("UNAVAILABLE"), "{out}");
    assert!(
        out.contains("planetary_k_index: not in the cache yet"),
        "{out}"
    );
    assert!(!out.contains("G0 / R0 / S0"), "{out}");
}
