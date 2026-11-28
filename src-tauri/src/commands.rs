//! The command surface exposed to the webview.
//!
//! Every command is narrowly typed. Nothing here accepts a URL, a shell string
//! or an arbitrary path from the UI: acquisition targets come from the
//! `Product` enum, and export paths come from a native save dialog.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use swo_core::alert::{self, AlertMemory, AlertSettings, Evaluation, SettingsError};
use swo_core::export::{self, ExportMetadata, SeriesMetadata};
use swo_core::model::Series;
use swo_core::parse::ovation::AuroraGrid;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::AppState;
use crate::demo::{self, AlertScenario};
use crate::imagery::{self, Passband, SunImage};
use crate::providers::Product;
use crate::settings::Settings;
use crate::snapshot::{Mode, SharedDashboard};

type CmdResult<T> = Result<T, String>;

// --- Dashboard ---------------------------------------------------------------

#[tauri::command]
pub async fn get_dashboard(state: State<'_, AppState>) -> CmdResult<SharedDashboard> {
    Ok(state.dashboard().await)
}

/// Refresh one product, or all of them when `product` is `None`.
#[tauri::command]
pub async fn refresh(
    state: State<'_, AppState>,
    product: Option<String>,
) -> CmdResult<SharedDashboard> {
    match product {
        Some(key) => {
            let p = Product::ALL
                .into_iter()
                .find(|p| p.key() == key)
                .ok_or_else(|| format!("unknown product {key}"))?;
            refresh_product(&state, p).await;
        }
        None => refresh_all(&state).await,
    }
    Ok(state.dashboard().await)
}

/// Event telling the UI that live data changed and it should re-read the
/// dashboard. Without it the UI only learns of startup data on its next poll.
pub const DASHBOARD_UPDATED: &str = "dashboard-updated";

pub fn notify_dashboard_updated(handle: &AppHandle) {
    let _ = handle.emit(DASHBOARD_UPDATED, ());
}

/// Fetch one product and store it. Failures are recorded, never fatal: the
/// previous snapshot stays in place as last-known-good and the product's
/// status row says when and why the refresh failed. Returns whether the
/// dashboard may have changed, i.e. whether an attempt was actually made.
pub async fn refresh_product(state: &AppState, product: Product) -> bool {
    let now = Utc::now();
    if !state.fetcher.may_attempt(product, now).await {
        return false; // still backing off
    }
    let outcome = match state.fetcher.fetch(product, now).await {
        Ok(outcome) => outcome,
        Err(e) => {
            record_fetch_failure(state, product, now, e.to_string()).await;
            return true;
        }
    };
    ingest_response(state, product, outcome.retrieved_at, outcome.body).await;
    true
}

/// Take a response body the provider answered with: check it is the product,
/// store it, and clear or record the product's refresh failure accordingly.
pub async fn ingest_response(state: &AppState, product: Product, now: DateTime<Utc>, body: String) {
    // A 2xx answer is not yet a usable payload: a maintenance page or a
    // truncated body must not be stored and promoted over last-known-good.
    // Parsing megabytes of JSON is kept off the async runtime.
    let checked = tokio::task::spawn_blocking(move || {
        let verdict = product.validate(&body).map_err(|e| e.to_string());
        (body, verdict)
    })
    .await;
    let body = match checked {
        Ok((body, Ok(()))) => body,
        Ok((_, Err(detail))) => {
            state.fetcher.record_unusable(product, now).await;
            record_fetch_failure(
                state,
                product,
                now,
                format!("the provider's response could not be read ({detail})"),
            )
            .await;
            return;
        }
        Err(e) => {
            record_fetch_failure(
                state,
                product,
                now,
                format!("validation did not finish ({e})"),
            )
            .await;
            return;
        }
    };
    match store_outcome(state, product, now, body).await {
        Some(_) => {
            state.fetch_failures.write().await.remove(product.key());
        }
        None => {
            record_fetch_failure(
                state,
                product,
                now,
                "the response could not be written to the local cache".into(),
            )
            .await
        }
    }
}

async fn record_fetch_failure(
    state: &AppState,
    product: Product,
    at: DateTime<Utc>,
    message: String,
) {
    state.fetch_failures.write().await.insert(
        product.key().to_string(),
        crate::snapshot::FetchFailure { at, message },
    );
}

/// Persist a fetched body, promote it to the live set when it is not older
/// than what is there, and trim the cache if the database grew. Returns `None`
/// when the store rejected the write, otherwise whether a new row was added.
///
/// The SQLite work runs on a blocking thread: the store is a synchronous
/// connection and a retention pass can delete and compact many pages.
pub async fn store_outcome(
    state: &AppState,
    product: Product,
    retrieved_at: DateTime<Utc>,
    body: String,
) -> Option<bool> {
    let (snapshot, inserted) = {
        let store = state.store.clone().lock_owned().await;
        let key = product.key();
        let url = product.url();
        tokio::task::spawn_blocking(move || store.insert_snapshot(key, url, retrieved_at, &body))
            .await
            .ok()?
            .ok()?
    };
    {
        let mut live = state.live.write().await;
        if live
            .get(product.key())
            .is_none_or(|prior| prior.last_seen_at <= snapshot.last_seen_at)
        {
            live.insert(product.key().to_string(), snapshot);
        }
    }
    // Retention is only worth running when a row was actually added. A fetch
    // that returned identical bytes changes nothing in the database.
    if inserted {
        let (keep, limit) = {
            let settings = state.settings.read().await;
            (settings.snapshot_retention, settings.cache_limit_bytes())
        };
        let store = state.store.clone().lock_owned().await;
        let _ = tokio::task::spawn_blocking(move || store.enforce_limits(keep, limit)).await;
    }
    Some(inserted)
}

pub async fn refresh_all(state: &AppState) {
    // Each product trims the cache after it is stored; nothing is left to do.
    for product in Product::ALL {
        refresh_product(state, product).await;
    }
}

/// Background polling at each product's own documented cadence.
pub fn start_polling(handle: AppHandle) {
    for product in Product::ALL {
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            let period = std::time::Duration::from_secs(product.poll_seconds() as u64);
            loop {
                tokio::time::sleep(period).await;
                let state = handle.state::<AppState>();
                // Replay must not drive live acquisition, but live acquisition
                // continues so returning to now is immediate.
                if refresh_product(&state, product).await {
                    notify_dashboard_updated(&handle);
                }
            }
        });
    }
}

// --- Settings ----------------------------------------------------------------

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> CmdResult<Settings> {
    Ok(state.settings.read().await.clone())
}

fn describe(e: SettingsError) -> String {
    match e {
        SettingsError::ThresholdOutOfRange => "Threshold must be between 200 and 3000 km/s.".into(),
        SettingsError::PersistenceOutOfRange => {
            "Persistence must be between 1 and 720 minutes.".into()
        }
        SettingsError::HysteresisOutOfRange => {
            "Hysteresis must be between 0 and 200 km/s and below the threshold.".into()
        }
        SettingsError::ClearanceOutOfRange => "Clearance must be between 1 and 720 minutes.".into(),
        SettingsError::CadenceOutOfRange => "Cadence must be between 1 and 3600 seconds.".into(),
        SettingsError::StaleWindowOutOfRange => {
            "Stale window must be between 1 and 1440 minutes.".into()
        }
        SettingsError::NonFinite => "Values must be real numbers.".into(),
    }
}

/// Save settings. Invalid values are rejected with an explanation rather than
/// silently coerced (spec §13B).
#[tauri::command]
pub async fn save_settings(
    state: State<'_, AppState>,
    mut settings: Settings,
) -> CmdResult<Settings> {
    settings.alert.validate().map_err(describe)?;
    settings.validate_limits()?;
    settings.validate_time_zone()?;
    let previous = state.settings.read().await.clone();
    // A changed alert configuration bumps the version, which resets the pending
    // evaluation window and stamps future episodes with the new configuration.
    if previous.alert != settings.alert {
        settings.alert.settings_version = previous.alert.settings_version.saturating_add(1);
    }
    persist_settings(&state, &settings).await?;
    *state.settings.write().await = settings.clone();
    Ok(settings)
}

/// Write settings to disk off the async runtime.
async fn persist_settings(state: &AppState, settings: &Settings) -> CmdResult<()> {
    let (settings, dir) = (settings.clone(), state.config_dir.clone());
    tokio::task::spawn_blocking(move || settings.save(&dir))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn reset_alert_settings(state: State<'_, AppState>) -> CmdResult<Settings> {
    let mut settings = state.settings.read().await.clone();
    let version = settings.alert.settings_version.saturating_add(1);
    settings.alert = AlertSettings {
        settings_version: version,
        ..AlertSettings::default()
    };
    persist_settings(&state, &settings).await?;
    *state.settings.write().await = settings.clone();
    Ok(settings)
}

// --- Solar-wind alert --------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertView {
    pub evaluation: Evaluation,
    pub settings: AlertSettings,
    /// `live`, `replay` or `demo`. Replay and demo banners are labelled and
    /// never touch live history.
    pub context: Mode,
    /// Product and spacecraft the evaluated samples came from.
    pub source_product: String,
    pub source_spacecraft: Option<String>,
    /// Latest Bz with its own observation time, or `None` when unavailable.
    pub bz_gsm_nt: Option<f64>,
    pub bz_time: Option<DateTime<Utc>>,
    pub bz_stale: bool,
}

/// Evaluate the detector against the current dataset.
///
/// The chart crosshair never calls this: inspection time and live monitoring
/// time are separate, so inspecting an old reading cannot retarget the detector.
#[tauri::command]
pub async fn evaluate_alert(state: State<'_, AppState>) -> CmdResult<AlertView> {
    evaluate_alert_state(&state).await
}

async fn evaluate_alert_state(state: &AppState) -> CmdResult<AlertView> {
    let settings = state.settings.read().await.alert.clone();
    // Keep the session stable throughout evaluation, including its memory update.
    let mut replay = state.replay.write().await;
    let wall_now = Utc::now();
    // Live evaluation reads the cached dashboard the UI was just given, rather
    // than parsing every payload again; the detector runs at the wall clock.
    // Replay runs at the dataset's own time, which is what it was assembled at.
    let (dashboard, now) = match replay.as_ref() {
        Some(session) => {
            let d = AppState::replay_dashboard(session, wall_now);
            let at = d.assembled_at;
            (d, at)
        }
        None => (state.live_dashboard(wall_now).await, wall_now),
    };

    let speed_key = "noaa-swpc:rtsw_wind_1m:proton_speed";
    let samples: &[swo_core::model::Observation] = dashboard
        .series
        .get(speed_key)
        .map(|s| s.samples.as_slice())
        .unwrap_or(&[]);

    let source = alert::SourceIdentity {
        product: Product::SolarWindPlasma.key().into(),
        spacecraft: samples
            .iter()
            .rev()
            .find(|o| o.accepted().is_some())
            .and_then(|o| o.instrument.clone()),
    };

    let bz_series = dashboard.series.get("noaa-swpc:rtsw_mag_1m:bz_gsm");
    let bz_obs = bz_series.and_then(|s| s.last_accepted());
    let bz_stale = bz_obs
        .map(|o| (now - o.time) > Duration::minutes(settings.stale_after_minutes))
        .unwrap_or(true);

    let evaluation = if let Some(session) = replay.as_mut() {
        let e = alert::evaluate(samples, &settings, &session.memory, &source, now);
        if session.memory != e.memory {
            session.memory = e.memory.clone();
        }
        e
    } else {
        let mut memory = state.alert_memory.write().await;
        let e = alert::evaluate(samples, &settings, &memory, &source, now);
        // Persist only on change: a quiet feed evaluates to the same memory
        // every minute, and rewriting it would be a disk write per poll.
        if *memory != e.memory {
            *memory = e.memory.clone();
            let store = state.store.lock().await;
            let _ = store.save_alert_memory(&e.memory);
        }
        e
    };

    Ok(AlertView {
        evaluation,
        settings,
        context: dashboard.mode,
        source_product: source.product,
        source_spacecraft: source.spacecraft,
        bz_gsm_nt: if bz_stale {
            None
        } else {
            bz_obs.and_then(|o| o.value)
        },
        bz_time: bz_obs.map(|o| o.time),
        bz_stale,
    })
}

/// Dismiss an episode. Presentation only: it cannot clear a condition or
/// disable the detector.
#[tauri::command]
pub async fn acknowledge_episode(state: State<'_, AppState>, episode_id: String) -> CmdResult<()> {
    if let Some(session) = state.replay.write().await.as_mut() {
        alert::acknowledge(&mut session.memory, &episode_id);
        return Ok(());
    }
    let mut memory = state.alert_memory.write().await;
    alert::acknowledge(&mut memory, &episode_id);
    let store = state.store.lock().await;
    store.save_alert_memory(&memory).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_alert_scenarios() -> Vec<AlertScenario> {
    demo::alert_scenarios()
}

/// Run one labelled synthetic scenario through the real evaluator, stepping
/// through it the way the running application would. Used by the demonstration
/// view and by the release evidence.
#[tauri::command]
pub async fn evaluate_scenario(
    state: State<'_, AppState>,
    scenario_id: String,
) -> CmdResult<Vec<Evaluation>> {
    let settings = state.settings.read().await.alert.clone();
    let scenario = demo::alert_scenarios()
        .into_iter()
        .find(|s| s.id == scenario_id)
        .ok_or_else(|| format!("unknown scenario {scenario_id}"))?;
    let source = alert::SourceIdentity {
        product: "demo-scenario".into(),
        spacecraft: Some("SYNTHETIC".into()),
    };
    let mut memory = AlertMemory {
        settings_version: settings.settings_version,
        ..Default::default()
    };
    let mut steps = Vec::new();
    // Every fifth sample, and always the last one: a scenario whose length is
    // not a multiple of five must still be evaluated to its end.
    let len = scenario.samples.len();
    let ends = (5..=len).step_by(5).chain((len % 5 != 0).then_some(len));
    for i in ends {
        let window = &scenario.samples[..i];
        let at = window.last().expect("non-empty window").time;
        let e = alert::evaluate(window, &settings, &memory, &source, at);
        memory = e.memory.clone();
        steps.push(e);
    }
    Ok(steps)
}

// --- Aurora and imagery ------------------------------------------------------

#[tauri::command]
pub async fn get_aurora_grid(state: State<'_, AppState>) -> CmdResult<AuroraGrid> {
    // Parse under the read guard: cloning every live payload to read one of
    // them would copy several megabytes per aurora view.
    let grid = match state.replay.read().await.as_ref() {
        Some(session) => crate::snapshot::aurora_grid(&session.payloads),
        None => crate::snapshot::aurora_grid(&*state.live.read().await),
    };
    grid.ok_or_else(|| "aurora product unavailable".to_string())
}

/// Fetch current solar imagery. `at` selects the requested instant explicitly,
/// so replay imagery is never confused with live imagery.
#[tauri::command]
pub async fn get_sun_images(
    state: State<'_, AppState>,
    at: Option<DateTime<Utc>>,
) -> CmdResult<Vec<SunImage>> {
    let now = Utc::now();
    let requested = at.unwrap_or(now);
    let mut out = Vec::new();
    let mut errors = Vec::new();
    // The passbands are independent requests; fetch them together.
    let results = futures_util::future::join_all(
        Passband::ALL
            .iter()
            .map(|&p| imagery::fetch_image(&state.fetcher, p, requested, now)),
    )
    .await;
    for (passband, result) in Passband::ALL.iter().zip(results) {
        match result {
            Ok(img) => out.push(img),
            Err(e) => errors.push(format!("{}: {e}", passband.label())),
        }
    }
    if out.is_empty() {
        return Err(format!("solar imagery unavailable ({})", errors.join("; ")));
    }
    Ok(out)
}

/// How many sequence frames are requested from the imagery provider at once.
const SEQUENCE_FETCH_CONCURRENCY: usize = 4;

/// Fetch a short backward-looking sequence of frames for one passband, for
/// play/pause animation. Frames are fetched in small batches at explicit,
/// evenly-spaced instants ending at `at` (or now) — never the live-refreshing
/// "latest" frame mid-sequence, so playback cannot show two different moments
/// under the same requested instant. `frames` and `step_minutes` are clamped
/// to `imagery::MIN_SEQUENCE_FRAMES..=MAX_SEQUENCE_FRAMES` and a minimum step.
#[tauri::command]
pub async fn get_sun_image_sequence(
    state: State<'_, AppState>,
    passband: Passband,
    frames: u32,
    step_minutes: i64,
    at: Option<DateTime<Utc>>,
) -> CmdResult<Vec<SunImage>> {
    let now = Utc::now();
    let end = at.unwrap_or(now);
    let mut out = Vec::new();
    let mut errors = Vec::new();
    // Frames are independent, so fetch a few at a time (in order) rather than
    // one after another; the small batch keeps the load on the provider polite.
    let instants = imagery::sequence_instants(end, frames, step_minutes);
    for batch in instants.chunks(SEQUENCE_FETCH_CONCURRENCY) {
        let results = futures_util::future::join_all(
            batch
                .iter()
                .map(|&instant| imagery::fetch_image(&state.fetcher, passband, instant, now)),
        )
        .await;
        for (instant, result) in batch.iter().zip(results) {
            match result {
                Ok(img) => out.push(img),
                Err(e) => errors.push(format!("{instant}: {e}")),
            }
        }
    }
    // Helioviewer's nearest-frame lookup can resolve adjacent requested
    // instants to the same archived image; collapsing runs of the same
    // provider id avoids a "playback" that visibly repeats a frame.
    out.dedup_by(|a, b| a.provider_image_id == b.provider_image_id);
    if out.is_empty() {
        return Err(format!(
            "solar imagery sequence unavailable ({})",
            errors.join("; ")
        ));
    }
    Ok(out)
}

// --- Replay ------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub id: i64,
    pub product: String,
    pub retrieved_at: DateTime<Utc>,
}

/// Most snapshot references returned by one `list_snapshots` call.
const MAX_SNAPSHOT_LIST: u32 = 1_000;

#[tauri::command]
pub async fn list_snapshots(
    state: State<'_, AppState>,
    product: String,
    limit: Option<u32>,
) -> CmdResult<Vec<SnapshotRef>> {
    if !Product::ALL.iter().any(|p| p.key() == product) {
        return Err(format!("unknown product {product}"));
    }
    let limit = limit.unwrap_or(48).min(MAX_SNAPSHOT_LIST);
    let store = state.store.lock().await;
    let rows = store
        .snapshot_index(&product, limit)
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, retrieved_at)| SnapshotRef {
            id,
            product: product.clone(),
            retrieved_at,
        })
        .collect())
}

/// Enter replay for a stored snapshot set.
///
/// Replay reconstructs **what was published at that moment**, because that is
/// what the stored payloads contain. It does not reconstruct revised physical
/// event times, which would require provider version history.
#[tauri::command]
pub async fn enter_replay(
    state: State<'_, AppState>,
    snapshot_ids: Vec<i64>,
) -> CmdResult<SharedDashboard> {
    let store = state.store.clone().lock_owned().await;
    let payloads = tokio::task::spawn_blocking(move || replay_payloads(&store, &snapshot_ids))
        .await
        .map_err(|e| e.to_string())??;
    let label = payloads
        .values()
        .map(|s| s.retrieved_at)
        .max()
        .map(|t| format!("replay:{}", t.to_rfc3339()))
        .unwrap_or_else(|| "replay".into());
    *state.replay.write().await = Some(crate::ReplaySession {
        mode: Mode::Replay,
        payloads,
        memory: AlertMemory::default(),
        label,
    });
    Ok(state.dashboard().await)
}

/// Load the snapshots a replay was asked for. The request is honoured exactly
/// or refused: an id that is missing, unreadable or a second snapshot of the
/// same product is an error, because a replay silently assembled from fewer
/// products than were asked for would look complete while not being so.
fn replay_payloads(
    store: &crate::store::Store,
    snapshot_ids: &[i64],
) -> CmdResult<crate::snapshot::Payloads> {
    let mut payloads = crate::snapshot::Payloads::new();
    for &id in snapshot_ids {
        let snapshot = store
            .snapshot_by_id(id)
            .map_err(|e| format!("stored snapshot {id} could not be read: {e}"))?
            .ok_or_else(|| format!("stored snapshot {id} no longer exists"))?;
        let product = snapshot.product.clone();
        if payloads.insert(product.clone(), snapshot).is_some() {
            return Err(format!("replay names two snapshots of {product}"));
        }
    }
    // The replayed instant is the newest first-retrieval among the selection.
    // Anything the provider repeated after that moment is in the replay's
    // future, so "last seen" is capped there: the replay then judges freshness
    // as the running application would have at that instant.
    let Some(instant) = payloads.values().map(|s| s.retrieved_at).max() else {
        return Err("no stored snapshots matched the requested replay".into());
    };
    for snapshot in payloads.values_mut() {
        snapshot.last_seen_at = snapshot
            .last_seen_at
            .min(instant)
            .max(snapshot.retrieved_at);
    }
    Ok(payloads)
}

#[tauri::command]
pub async fn enter_demo(state: State<'_, AppState>) -> CmdResult<SharedDashboard> {
    *state.replay.write().await = Some(crate::ReplaySession {
        mode: Mode::Demo,
        payloads: demo::payloads(),
        memory: AlertMemory::default(),
        label: format!("demo:{}", demo::captured_at().to_rfc3339()),
    });
    Ok(state.dashboard().await)
}

#[tauri::command]
pub async fn exit_replay(state: State<'_, AppState>) -> CmdResult<SharedDashboard> {
    // Live episode history was never touched, so returning to now needs no
    // reconciliation beyond dropping the replay session.
    *state.replay.write().await = None;
    Ok(state.dashboard().await)
}

// --- Export ------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportPayload {
    pub csv: String,
    pub json: String,
    pub suggested_basename: String,
    pub metadata: ExportMetadata,
}

/// Build an export from the **current snapshot**, not from a live view that
/// might refresh mid-export.
#[tauri::command]
pub async fn export_series(
    state: State<'_, AppState>,
    series_keys: Vec<String>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
) -> CmdResult<ExportPayload> {
    let dashboard = state.dashboard().await;
    let display_time_zone = state.settings.read().await.display_time_zone.clone();
    build_export(&dashboard, display_time_zone, &series_keys, start, end)
}

/// Assemble an export from an already-taken dashboard snapshot.
fn build_export(
    dashboard: &crate::snapshot::Dashboard,
    display_time_zone: String,
    series_keys: &[String],
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
) -> CmdResult<ExportPayload> {
    if let (Some(from), Some(to)) = (start, end)
        && from > to
    {
        return Err("the export range ends before it starts".into());
    }
    let mut selected: Vec<Series> = Vec::new();
    for key in series_keys {
        let Some(series) = dashboard.series.get(key) else {
            return Err(format!("unknown series {key}"));
        };
        let mut s = series.clone();
        // Each bound applies on its own. The metadata below records whichever
        // bounds were given, so a bound that was given must have been applied.
        s.samples.retain(|o| {
            start.is_none_or(|from| o.time >= from) && end.is_none_or(|to| o.time <= to)
        });
        selected.push(s);
    }
    if selected.is_empty() {
        return Err("select at least one series to export".into());
    }

    let selection_start = start
        .or_else(|| {
            selected
                .iter()
                .filter_map(|s| s.samples.first().map(|o| o.time))
                .min()
        })
        .unwrap_or(dashboard.assembled_at);
    let selection_end = end
        .or_else(|| {
            selected
                .iter()
                .filter_map(|s| s.samples.last().map(|o| o.time))
                .max()
        })
        .unwrap_or(dashboard.assembled_at);

    let metadata = ExportMetadata {
        schema_version: export::EXPORT_SCHEMA_VERSION.into(),
        app_version: dashboard.app_version.clone(),
        series: selected.iter().map(SeriesMetadata::of).collect(),
        selection_start,
        selection_end,
        display_time_zone,
        snapshot_id: dashboard.snapshot_id.clone(),
        exported_at: Utc::now(),
    };

    Ok(ExportPayload {
        csv: export::to_csv(&selected),
        json: export::to_json(selected, metadata.clone()).map_err(|e| e.to_string())?,
        suggested_basename: format!("space-weather-{}", selection_end.format("%Y%m%dT%H%M%SZ")),
        metadata,
    })
}

/// Write export contents to a path the user chose in a native save dialog.
///
/// Why the path crosses IPC at all: the save dialog runs in the webview's
/// process via the dialog plugin, so the chosen path is only known to the
/// frontend, and the backend cannot tell a dialog result from a string the
/// page made up. The path is therefore treated as untrusted and validated
/// before use (see [`validated_export_path`]): it must be absolute, must not
/// contain a parent traversal, must carry an expected extension, must not
/// point into the application's own configuration or data directories, and
/// may only replace an existing regular file.
#[tauri::command]
pub async fn write_export(
    state: State<'_, AppState>,
    path: String,
    contents: String,
) -> CmdResult<String> {
    write_export_to(&protected_dirs(&state), path, contents).await
}

/// Write a binary export (PNG) supplied as base64, to a dialog-chosen path.
/// Same path validation as `write_export`.
#[tauri::command]
pub async fn write_export_binary(
    state: State<'_, AppState>,
    path: String,
    base64_contents: String,
) -> CmdResult<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_contents.as_bytes())
        .map_err(|e| format!("export payload was not valid base64: {e}"))?;
    write_export_bytes_to(&protected_dirs(&state), path, bytes, &["png", "svg"]).await
}

/// Directories an export must never be written into: the application's own
/// settings and cache. Writing there could replace `settings.json` or the
/// SQLite file with webview-supplied bytes.
fn protected_dirs(state: &AppState) -> Vec<PathBuf> {
    vec![state.config_dir.clone(), state.data_dir.clone()]
}

async fn write_export_to(
    protected: &[PathBuf],
    path: String,
    contents: String,
) -> CmdResult<String> {
    write_export_bytes_to(
        protected,
        path,
        contents.into_bytes(),
        &["csv", "json", "svg"],
    )
    .await
}

/// Validate, then write on a blocking thread so a slow disk (or a network
/// volume chosen in the dialog) never stalls the async runtime.
async fn write_export_bytes_to(
    protected: &[PathBuf],
    path: String,
    bytes: Vec<u8>,
    extensions: &[&str],
) -> CmdResult<String> {
    let path = validated_export_path(&path, extensions, protected)?;
    let written = path.clone();
    tokio::task::spawn_blocking(move || std::fs::write(&written, bytes))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

fn validated_export_path(
    path: &str,
    extensions: &[&str],
    protected: &[PathBuf],
) -> CmdResult<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err("export path must be absolute".into());
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("export path must not contain '..'".into());
    }
    let ok_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| extensions.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false);
    if !ok_ext {
        return Err(format!(
            "export must be saved as one of: {}",
            extensions.join(", ")
        ));
    }
    // Compare resolved paths so a symlink into a protected directory is caught
    // too. The file itself may not exist yet, so resolve its parent.
    let resolved_parent = path
        .parent()
        .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()))
        .unwrap_or_else(|| path.clone());
    for dir in protected {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if path.starts_with(&dir) || resolved_parent.starts_with(&dir) {
            return Err("exports cannot be written into the application's own folders".into());
        }
    }
    // Only ever create a file or replace a plain file. Never follow a symlink
    // and never try to replace a directory or device.
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Err("export path must be a regular file".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("export path cannot be used: {e}")),
    }
    Ok(path)
}

// --- Reference material ------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceEntry {
    pub product: String,
    pub url: String,
    pub page: Option<String>,
    pub cadence_seconds: i64,
    pub description: String,
}

#[tauri::command]
pub fn get_sources() -> Vec<SourceEntry> {
    Product::ALL
        .into_iter()
        .map(|p| SourceEntry {
            product: p.key().to_string(),
            url: p.url().to_string(),
            page: product_page(p),
            cadence_seconds: p.poll_seconds(),
            description: product_description(p).to_string(),
        })
        .collect()
}

fn product_page(p: Product) -> Option<String> {
    Some(
        match p {
            Product::SolarWindPlasma | Product::SolarWindMag => {
                "https://www.spaceweather.gov/products/solar-wind"
            }
            Product::GoesXray | Product::GoesInstrumentSources => {
                "https://www.spaceweather.gov/products/goes-x-ray-flux"
            }
            Product::PlanetaryKp | Product::PlanetaryKpForecast => {
                "https://www.spaceweather.gov/products/planetary-k-index"
            }
            Product::NoaaScales => "https://www.spaceweather.gov/noaa-scales-explanation",
            Product::Alerts => "https://www.spaceweather.gov/products/alerts-watches-and-warnings",
            Product::Aurora => "https://www.spaceweather.gov/products/aurora-30-minute-forecast",
            Product::ThreeDayForecast => "https://www.spaceweather.gov/products/3-day-forecast",
            Product::ThreeDayGeomagForecast => {
                "https://www.spaceweather.gov/products/3-day-geomagnetic-forecast"
            }
            Product::SolarCycleObserved | Product::SolarCyclePredicted => {
                "https://www.spaceweather.gov/products/solar-cycle-progression"
            }
        }
        .to_string(),
    )
}

fn product_description(p: Product) -> &'static str {
    match p {
        Product::SolarWindPlasma => {
            "Upstream solar-wind plasma: speed, density and temperature, 1-minute cadence, per spacecraft stream."
        }
        Product::SolarWindMag => {
            "Upstream interplanetary magnetic field: |B| and Bz in GSM and GSE, 1-minute cadence."
        }
        Product::GoesXray => "GOES X-ray flux in both documented passbands, 1-minute cadence.",
        Product::GoesInstrumentSources => {
            "Which GOES satellite is primary and secondary for each instrument."
        }
        Product::PlanetaryKp => "NOAA estimated planetary K-index, 3-hour intervals.",
        Product::PlanetaryKpForecast => {
            "Planetary Kp with observed, estimated and predicted intervals separated."
        }
        Product::NoaaScales => {
            "Current and forecast NOAA G, R and S scale status and published probabilities."
        }
        Product::Alerts => {
            "SWPC alerts, watches and warnings with issuance, validity, cancellation and supersession."
        }
        Product::Aurora => "OVATION aurora model grid with its own observation and forecast times.",
        Product::ThreeDayForecast => {
            "NOAA 3-day forecast: Kp breakdown, radio and radiation outlook."
        }
        Product::ThreeDayGeomagForecast => {
            "NOAA 3-day geomagnetic forecast: Ap, probabilities and Kp breakdown."
        }
        Product::SolarCycleObserved => {
            "Solar Cycle 25 observed monthly sunspot number and F10.7 radio flux."
        }
        Product::SolarCyclePredicted => {
            "Official consensus panel prediction for Solar Cycle 25, with its stated expected range."
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lesson {
    pub id: String,
    pub title: String,
    pub question: String,
    pub steps: Vec<LessonStep>,
    pub explanation: String,
    pub sources: Vec<String>,
    /// The dataset the lesson runs against.
    pub dataset: String,
    pub attribution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LessonStep {
    pub prompt: String,
    /// Series to focus, when the step focuses one.
    pub focus_series: Option<String>,
    /// Instant to select, when the step selects one.
    pub select_time: Option<DateTime<Utc>>,
    /// View to open: `observatory`, `aurora`, `sources`.
    pub view: String,
}

#[tauri::command]
pub fn get_lessons() -> Vec<Lesson> {
    crate::lessons::lessons()
}

// --- Window bounds -------------------------------------------------------------

/// Persist window bounds. Called by the shell on close; validated on restore.
pub async fn save_window_bounds(state: &AppState, bounds: crate::settings::WindowBounds) {
    let mut settings = state.settings.write().await;
    settings.window_bounds = Some(bounds);
    let _ = settings.save(&state.config_dir);
}

// --- Cache -------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStatus {
    pub size_bytes: u64,
    pub limit_bytes: u64,
    pub snapshot_count: i64,
    pub data_dir: String,
    pub config_dir: String,
}

#[tauri::command]
pub async fn cache_status(state: State<'_, AppState>) -> CmdResult<CacheStatus> {
    let settings = state.settings.read().await.clone();
    let store = state.store.lock().await;
    Ok(CacheStatus {
        size_bytes: store.size_bytes().map_err(|e| e.to_string())?,
        limit_bytes: settings.cache_limit_bytes(),
        snapshot_count: store.snapshot_count().map_err(|e| e.to_string())?,
        data_dir: state.data_dir.display().to_string(),
        config_dir: state.config_dir.display().to_string(),
    })
}

/// Explicit user-initiated cleanup: trims snapshots to the retention setting.
#[tauri::command]
pub async fn clear_cache(state: State<'_, AppState>) -> CmdResult<CacheStatus> {
    let store = state.store.clone().lock_owned().await;
    tokio::task::spawn_blocking(move || store.enforce_limits(1, 0))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    cache_status(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_alert_uses_dataset_clock_and_source_without_changing_live_memory() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let before = state.alert_memory.read().await.clone();
        *state.replay.write().await = Some(crate::ReplaySession {
            mode: Mode::Demo,
            payloads: demo::payloads(),
            memory: AlertMemory::default(),
            label: "demo".into(),
        });
        let view = evaluate_alert_state(&state).await.unwrap();
        assert_eq!(view.context, Mode::Demo);
        assert!(
            view.source_spacecraft.is_some(),
            "source must come from replay even with no live data"
        );
        assert!(
            !view.bz_stale,
            "frozen Bz must be evaluated against the dataset clock"
        );
        assert!(view.bz_gsm_nt.is_some());
        assert_eq!(*state.alert_memory.read().await, before);
    }

    #[tokio::test]
    async fn write_export_rejects_paths_the_ui_should_not_be_able_to_reach() {
        let none: Vec<PathBuf> = Vec::new();
        assert!(
            write_export_to(&none, "relative/file.csv".into(), "x".into())
                .await
                .is_err()
        );
        assert!(
            write_export_to(&none, "/tmp/../etc/passwd".into(), "x".into())
                .await
                .is_err()
        );
        assert!(
            write_export_to(&none, "/tmp/swo-test-export.sh".into(), "x".into())
                .await
                .is_err()
        );
        assert!(
            write_export_to(&none, "/tmp/swo-test-export".into(), "x".into())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn write_export_accepts_a_plausible_chosen_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("series.csv");
        let written = write_export_to(&[], path.display().to_string(), "a,b\n1,2\n".into())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(written).unwrap(), "a,b\n1,2\n");
    }

    #[tokio::test]
    async fn write_export_refuses_the_applications_own_folders_and_non_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(data.join("cache")).unwrap();
        let protected = vec![config.clone(), data.clone()];

        let into_config = config.join("settings.json");
        assert!(
            write_export_to(&protected, into_config.display().to_string(), "{}".into())
                .await
                .is_err(),
            "settings must not be replaceable through export"
        );
        let into_cache = data.join("cache").join("observatory.json");
        assert!(
            write_export_to(&protected, into_cache.display().to_string(), "{}".into())
                .await
                .is_err()
        );

        // A symlink that points into a protected folder is resolved and refused.
        // (Creating symlinks needs no privilege on Unix only; Windows CI skips it.)
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&config, &link).unwrap();
            let via_link = link.join("settings.json");
            assert!(
                write_export_to(&protected, via_link.display().to_string(), "{}".into())
                    .await
                    .is_err()
            );
        }

        // An existing directory or symlink at the target is never replaced.
        let as_dir = dir.path().join("taken.csv");
        std::fs::create_dir(&as_dir).unwrap();
        assert!(
            write_export_to(&protected, as_dir.display().to_string(), "x".into())
                .await
                .is_err()
        );
        #[cfg(unix)]
        {
            let target = dir.path().join("target.csv");
            std::fs::write(&target, "orig").unwrap();
            let file_link = dir.path().join("alias.csv");
            std::os::unix::fs::symlink(&target, &file_link).unwrap();
            assert!(
                write_export_to(&protected, file_link.display().to_string(), "x".into())
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "orig");
        }

        // An ordinary sibling path, new or existing regular file, still works.
        let fine = dir.path().join("export.csv");
        write_export_to(&protected, fine.display().to_string(), "a".into())
            .await
            .unwrap();
        write_export_to(&protected, fine.display().to_string(), "b".into())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&fine).unwrap(), "b");
    }

    #[tokio::test]
    async fn storing_identical_bytes_does_not_grow_the_cache_or_rerun_retention() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let t0 = Utc::now();
        let first = store_outcome(&state, Product::Alerts, t0, "[]".into()).await;
        assert_eq!(first, Some(true), "a new payload is inserted");
        let again = store_outcome(
            &state,
            Product::Alerts,
            t0 + Duration::minutes(5),
            "[]".into(),
        )
        .await;
        assert_eq!(
            again,
            Some(false),
            "identical bytes insert nothing, so retention is skipped"
        );
        let store = state.store.lock().await;
        assert_eq!(store.snapshot_count().unwrap(), 1);
        drop(store);
        assert!(state.live.read().await.contains_key(Product::Alerts.key()));
    }

    #[tokio::test]
    async fn the_live_dashboard_is_cached_until_the_payloads_change() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let now = Utc::now();
        store_outcome(&state, Product::Alerts, now, "[]".into()).await;
        let a = state.live_dashboard(now).await;
        let b = state.live_dashboard(now).await;
        assert!(
            std::sync::Arc::ptr_eq(&a.0, &b.0),
            "same payloads and clock bucket reuse the assembly"
        );
        store_outcome(&state, Product::Alerts, now, "[{}]".into()).await;
        let c = state.live_dashboard(now).await;
        assert!(
            !std::sync::Arc::ptr_eq(&a.0, &c.0),
            "a changed payload invalidates the cache"
        );
        let later = now + Duration::minutes(2);
        let d = state.live_dashboard(later).await;
        assert!(
            !std::sync::Arc::ptr_eq(&c.0, &d.0),
            "a new clock bucket re-evaluates staleness"
        );
        assert_eq!(d.assembled_at, later);
    }

    fn fixture(name: &str) -> String {
        let path = format!("{}/../fixtures/captured/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn status_of(
        d: &crate::snapshot::Dashboard,
        product: Product,
    ) -> swo_core::model::ProductStatus {
        d.statuses
            .iter()
            .find(|s| s.product == product.key())
            .cloned()
            .unwrap_or_else(|| panic!("no status row for {}", product.key()))
    }

    #[tokio::test]
    async fn an_unreadable_response_does_not_replace_last_known_good() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let t0 = Utc::now();
        let wind = Product::SolarWindPlasma;
        ingest_response(&state, wind, t0, fixture("rtsw_wind_1m.json")).await;
        assert!(state.fetch_failures.read().await.is_empty());

        // The provider answers 200 with a maintenance page.
        let t1 = t0 + Duration::minutes(1);
        ingest_response(&state, wind, t1, "<html>Service unavailable</html>".into()).await;

        let d = state.live_dashboard(t1).await;
        assert!(
            d.series.contains_key("noaa-swpc:rtsw_wind_1m:proton_speed"),
            "the last good series is still shown"
        );
        let s = status_of(&d, wind);
        assert_eq!(s.state, swo_core::model::FeedState::Error);
        let message = s.message.expect("the failure is explained");
        assert!(message.contains("could not be read"), "{message}");
        assert_eq!(s.last_success, Some(t0), "last success is the good fetch");
        let store = state.store.lock().await;
        assert_eq!(
            store.snapshot_count().unwrap(),
            1,
            "the bad body is not stored"
        );
        assert!(
            store
                .latest_snapshot(wind.key())
                .unwrap()
                .unwrap()
                .payload
                .starts_with('['),
            "a restart would still hydrate the good payload"
        );
        drop(store);
        assert!(
            !state.fetcher.may_attempt(wind, t1).await,
            "an unusable response backs off like any other failure"
        );

        // The next good response clears the failure.
        let t2 = t1 + Duration::minutes(5);
        ingest_response(&state, wind, t2, fixture("rtsw_wind_1m.json")).await;
        let d = state.live_dashboard(t2).await;
        let s = status_of(&d, wind);
        assert!(s.message.is_none());
        assert_eq!(s.last_success, Some(t2));
    }

    #[tokio::test]
    async fn a_failed_refresh_is_reported_on_the_cached_dashboard_too() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let now = Utc::now();
        ingest_response(
            &state,
            Product::NoaaScales,
            now,
            fixture("noaa_scales.json"),
        )
        .await;
        let before = state.live_dashboard(now).await;
        assert_eq!(
            status_of(&before, Product::NoaaScales).state,
            swo_core::model::FeedState::Ok
        );
        // Same payloads, same clock bucket: only the failure is new.
        record_fetch_failure(
            &state,
            Product::NoaaScales,
            now,
            "provider returned HTTP 503".into(),
        )
        .await;
        let after = state.live_dashboard(now).await;
        let s = status_of(&after, Product::NoaaScales);
        assert_eq!(s.state, swo_core::model::FeedState::Error);
        assert!(s.message.unwrap().contains("HTTP 503"));
        assert!(!after.scales.is_empty(), "previous data is retained");
    }

    #[tokio::test]
    async fn an_unchanged_payload_fetched_again_keeps_an_event_driven_feed_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config"), dir.path().join("data")).unwrap();
        let first = Utc::now() - Duration::hours(6);
        let again = first + Duration::hours(6);
        ingest_response(&state, Product::Alerts, first, fixture("alerts.json")).await;
        let stale = state.live_dashboard(again).await;
        assert_eq!(
            status_of(&stale, Product::Alerts).state,
            swo_core::model::FeedState::Stale,
            "six hours with no successful fetch is stale"
        );
        // The provider answers again with the very same bytes.
        ingest_response(&state, Product::Alerts, again, fixture("alerts.json")).await;
        let fresh = state.live_dashboard(again).await;
        let s = status_of(&fresh, Product::Alerts);
        assert_eq!(s.state, swo_core::model::FeedState::Ok);
        assert_eq!(s.last_success, Some(again));
        assert_eq!(state.store.lock().await.snapshot_count().unwrap(), 1);
    }

    #[test]
    fn every_product_rejects_a_body_that_is_not_the_product() {
        for product in Product::ALL {
            for bad in ["<html>maintenance</html>", "", "{\"truncated\": "] {
                assert!(
                    product.validate(bad).is_err(),
                    "{} accepted {bad:?}",
                    product.key()
                );
            }
        }
        assert!(Product::Alerts.validate(&fixture("alerts.json")).is_ok());
        assert!(
            Product::ThreeDayGeomagForecast
                .validate(&fixture("3-day-geomag-forecast.txt"))
                .is_ok()
        );
    }

    #[test]
    fn a_replay_is_loaded_exactly_as_asked_or_refused() {
        let store = crate::store::Store::open_in_memory().unwrap();
        let t0 = Utc::now() - Duration::hours(2);
        let wind_a = store
            .put_snapshot("rtsw_wind_1m", "https://x", t0, "[a]")
            .unwrap();
        let wind_b = store
            .put_snapshot(
                "rtsw_wind_1m",
                "https://x",
                t0 + Duration::minutes(1),
                "[b]",
            )
            .unwrap();
        let mag = store
            .put_snapshot("rtsw_mag_1m", "https://y", t0 + Duration::minutes(2), "[m]")
            .unwrap();
        // The wind payload was seen again long after the replayed instant.
        store
            .put_snapshot("rtsw_wind_1m", "https://x", t0 + Duration::hours(1), "[a]")
            .unwrap();

        let ok = replay_payloads(&store, &[wind_a.id, mag.id]).unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(
            ok["rtsw_wind_1m"].last_seen_at, mag.retrieved_at,
            "a replay never borrows a later sighting from its own future"
        );
        assert!(
            replay_payloads(&store, &[wind_a.id, 9_999])
                .unwrap_err()
                .contains("9999"),
            "a missing snapshot refuses the replay instead of shrinking it"
        );
        assert!(
            replay_payloads(&store, &[wind_a.id, wind_b.id])
                .unwrap_err()
                .contains("two snapshots")
        );
        assert!(replay_payloads(&store, &[]).is_err());
    }

    #[test]
    fn an_export_applies_each_bound_it_reports() {
        let now = demo::captured_at();
        let d = crate::snapshot::assemble(Mode::Demo, &demo::payloads(), now, "demo".into());
        let key = "noaa-swpc:rtsw_wind_1m:proton_speed".to_string();
        let all = build_export(&d, "UTC".into(), std::slice::from_ref(&key), None, None).unwrap();
        let cut = all.metadata.selection_start + Duration::hours(2);
        let count = |p: &ExportPayload| p.csv.lines().count();

        let from = build_export(
            &d,
            "UTC".into(),
            std::slice::from_ref(&key),
            Some(cut),
            None,
        )
        .unwrap();
        assert_eq!(from.metadata.selection_start, cut);
        assert!(count(&from) < count(&all), "a start bound alone is applied");

        let until = build_export(
            &d,
            "UTC".into(),
            std::slice::from_ref(&key),
            None,
            Some(cut),
        )
        .unwrap();
        assert_eq!(until.metadata.selection_end, cut);
        assert!(count(&until) < count(&all), "an end bound alone is applied");
        assert_eq!(
            count(&from) + count(&until) - count(&all),
            // The header line is in all three; a sample exactly on the cut is in two.
            1 + d.series[&key]
                .samples
                .iter()
                .filter(|o| o.time == cut)
                .count()
        );

        assert!(
            build_export(
                &d,
                "UTC".into(),
                std::slice::from_ref(&key),
                Some(cut),
                Some(cut - Duration::hours(1))
            )
            .unwrap_err()
            .contains("ends before it starts")
        );
    }

    #[test]
    fn every_product_has_a_page_reference_and_description() {
        for entry in get_sources() {
            assert!(entry.url.starts_with("https://"));
            assert!(entry.page.as_ref().unwrap().starts_with("https://"));
            assert!(entry.description.len() > 20, "{}", entry.product);
        }
    }

    #[test]
    fn settings_errors_are_explained_in_plain_language() {
        for e in [
            SettingsError::ThresholdOutOfRange,
            SettingsError::PersistenceOutOfRange,
            SettingsError::HysteresisOutOfRange,
            SettingsError::ClearanceOutOfRange,
            SettingsError::CadenceOutOfRange,
            SettingsError::StaleWindowOutOfRange,
            SettingsError::NonFinite,
        ] {
            let msg = describe(e.clone());
            assert!(msg.ends_with('.'), "{msg}");
            assert!(!msg.contains("OutOfRange"), "{msg}");
        }
    }
}
