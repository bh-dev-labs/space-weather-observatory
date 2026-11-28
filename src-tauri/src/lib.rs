//! Space Weather Observatory desktop application.
//!
//! The backend owns all acquisition, storage and evaluation. The webview holds
//! no credentials, makes no network requests of its own, and reaches the
//! backend only through the narrowly typed commands in `commands`.

pub mod commands;
pub mod demo;
pub mod imagery;
pub mod lessons;
pub mod providers;
pub mod settings;
pub mod snapshot;
pub mod store;

use chrono::Utc;
use std::path::PathBuf;
use std::sync::Arc;
use swo_core::alert::AlertMemory;
use tokio::sync::RwLock;

use crate::providers::{Fetcher, Product};
use crate::settings::Settings;
use crate::snapshot::{FetchFailures, Mode, Payloads, SharedDashboard};
use crate::store::Store;

/// Width of the clock bucket a cached live dashboard is valid for. Staleness
/// and bulletin validity depend on `now`, so a cached assembly may be reused
/// only within the same bucket. The UI polls once a minute and asks for the
/// alert evaluation right after, so this collapses each poll to one assembly.
const DASHBOARD_CACHE_BUCKET_SECONDS: i64 = 60;

/// The last assembled live dashboard and the inputs it was built from.
struct CachedDashboard {
    /// Hash of every live payload hash, in product order.
    fingerprint: String,
    /// When each live payload was last confirmed by its provider. A repeat
    /// fetch of unchanged bytes moves this without changing the fingerprint,
    /// and it is what turns a stale status row fresh again.
    last_seen: Vec<chrono::DateTime<Utc>>,
    /// The outstanding refresh failures the assembly reported.
    failures: FetchFailures,
    /// `now`, bucketed to `DASHBOARD_CACHE_BUCKET_SECONDS`.
    bucket: i64,
    dashboard: SharedDashboard,
}

/// Everything the running application holds.
pub struct AppState {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub store: Arc<tokio::sync::Mutex<Store>>,
    pub fetcher: Arc<Fetcher>,
    pub settings: RwLock<Settings>,
    /// Live payloads, one per product.
    pub live: RwLock<Payloads>,
    /// Products whose most recent refresh failed, with when and why. An entry
    /// is removed by the product's next successful refresh.
    pub fetch_failures: RwLock<FetchFailures>,
    /// Live alert memory, persisted to the store on change.
    pub alert_memory: RwLock<AlertMemory>,
    /// Replay/demo state, kept strictly separate from live state so a replay
    /// can never overwrite live episode history (spec §13B).
    pub replay: RwLock<Option<ReplaySession>>,
    /// Assembled live dashboard, reused while the live payloads and the clock
    /// bucket are unchanged. Assembly parses several megabytes of provider
    /// JSON, and the UI reads the dashboard several times per poll.
    dashboard_cache: std::sync::Mutex<Option<CachedDashboard>>,
}

pub struct ReplaySession {
    pub mode: Mode,
    pub payloads: Payloads,
    /// Alert memory for the replay only; discarded when replay ends.
    pub memory: AlertMemory,
    pub label: String,
}

impl AppState {
    pub fn new(config_dir: PathBuf, data_dir: PathBuf) -> Result<Self, String> {
        let store = Store::open(&data_dir.join("cache").join("observatory.sqlite3"))
            .map_err(|e| format!("could not open local store: {e}"))?;
        let settings = Settings::load(&config_dir);
        let memory = store.load_alert_memory().unwrap_or_default();
        // Bound the cache on startup, before anything is added to it.
        let _ = store.enforce_limits(settings.snapshot_retention, settings.cache_limit_bytes());
        Ok(Self {
            config_dir,
            data_dir,
            store: Arc::new(tokio::sync::Mutex::new(store)),
            fetcher: Arc::new(Fetcher::new().map_err(|e| e.to_string())?),
            settings: RwLock::new(settings),
            live: RwLock::new(Payloads::new()),
            fetch_failures: RwLock::new(FetchFailures::new()),
            alert_memory: RwLock::new(memory),
            replay: RwLock::new(None),
            dashboard_cache: std::sync::Mutex::new(None),
        })
    }

    /// Load the newest stored payload for each product, so the application can
    /// launch and be useful with no network at all (spec §10).
    pub async fn hydrate_from_cache(&self) {
        let store = self.store.lock().await;
        let mut live = self.live.write().await;
        for product in Product::ALL {
            if let Ok(Some(snapshot)) = store.latest_snapshot(product.key()) {
                live.insert(product.key().to_string(), snapshot);
            }
        }
    }

    pub async fn dashboard(&self) -> SharedDashboard {
        let now = Utc::now();
        if let Some(session) = self.replay.read().await.as_ref() {
            return Self::replay_dashboard(session, now);
        }
        self.live_dashboard(now).await
    }

    /// Assemble a replay or demo session. Not cached: sessions are short-lived
    /// and a session's payloads never change while it is open.
    pub fn replay_dashboard(
        session: &ReplaySession,
        now: chrono::DateTime<Utc>,
    ) -> SharedDashboard {
        // Replay and demo are evaluated at the dataset's own time. Using the
        // wall clock would make every stored product read as hours stale and
        // would date a frozen snapshot against today. The dataset's time is the
        // last moment the provider was known to be saying any of this, which
        // `enter_replay` has already capped at the replayed instant.
        let dataset_now = session
            .payloads
            .values()
            .map(|s| s.last_seen_at)
            .max()
            .unwrap_or(now);
        snapshot::assemble(
            session.mode,
            &session.payloads,
            dataset_now,
            session.label.clone(),
        )
        .into()
    }

    /// The live dashboard, from the cache when the live payloads and clock
    /// bucket match. Does not touch `replay`, so callers holding that lock may
    /// use it.
    pub async fn live_dashboard(&self, now: chrono::DateTime<Utc>) -> SharedDashboard {
        let bucket = now.timestamp().div_euclid(DASHBOARD_CACHE_BUCKET_SECONDS);
        let live = self.live.read().await;
        let fingerprint = store::sha256_hex(
            &live
                .values()
                .map(|s| s.sha256.as_str())
                .collect::<Vec<_>>()
                .join(""),
        );
        // A refresh failure, or a repeat fetch of unchanged bytes, changes a
        // status row without changing any payload, so both are part of the
        // cache key alongside the payload fingerprint.
        let last_seen: Vec<_> = live.values().map(|s| s.last_seen_at).collect();
        let failures = self.fetch_failures.read().await.clone();
        if let Some(cached) = self.dashboard_cache.lock().unwrap().as_ref()
            && cached.fingerprint == fingerprint
            && cached.bucket == bucket
            && cached.last_seen == last_seen
            && cached.failures == failures
        {
            return cached.dashboard.clone();
        }
        let dashboard: SharedDashboard = snapshot::assemble_with_failures(
            Mode::Live,
            &live,
            &failures,
            now,
            fingerprint.clone(),
        )
        .into();
        drop(live);
        *self.dashboard_cache.lock().unwrap() = Some(CachedDashboard {
            fingerprint,
            last_seen,
            failures,
            bucket,
            dashboard: dashboard.clone(),
        });
        dashboard
    }
}

/// Resolve per-user directories. Local data never lives in the install folder.
fn app_dirs() -> Result<(PathBuf, PathBuf), String> {
    const QUALIFIER: &str = "SpaceWeatherObservatory";
    let config = dirs::config_dir()
        .ok_or("no per-user configuration directory available")?
        .join(QUALIFIER);
    let data = dirs::data_dir()
        .ok_or("no per-user application data directory available")?
        .join(QUALIFIER);
    std::fs::create_dir_all(&config).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    Ok((config, data))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let (config_dir, data_dir) = app_dirs().expect("per-user application directories");
    let state = AppState::new(config_dir, data_dir).expect("application state");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(state)
        .setup(|app| {
            restore_window_bounds(app);
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tauri::Manager;
                let state = handle.state::<AppState>();
                // Offline-first: show cached data immediately, then refresh.
                state.hydrate_from_cache().await;
                commands::notify_dashboard_updated(&handle);
                // Tell the UI as each product lands, so the first screen fills
                // in progressively instead of waiting for the UI's next poll.
                for product in providers::Product::ALL {
                    if commands::refresh_product(&state, product).await {
                        commands::notify_dashboard_updated(&handle);
                    }
                }
                commands::start_polling(handle.clone());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_dashboard,
            commands::refresh,
            commands::get_settings,
            commands::save_settings,
            commands::reset_alert_settings,
            commands::evaluate_alert,
            commands::acknowledge_episode,
            commands::get_aurora_grid,
            commands::get_sun_images,
            commands::get_sun_image_sequence,
            commands::list_snapshots,
            commands::enter_replay,
            commands::enter_demo,
            commands::exit_replay,
            commands::get_alert_scenarios,
            commands::evaluate_scenario,
            commands::export_series,
            commands::write_export,
            commands::write_export_binary,
            commands::get_sources,
            commands::get_lessons,
            commands::cache_status,
            commands::clear_cache,
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                remember_window_bounds(window);
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Space Weather Observatory");
}

/// Apply remembered bounds only if they still intersect a connected monitor;
/// otherwise keep the default centred window (spec §6: safe across monitors).
fn restore_window_bounds(app: &mut tauri::App) {
    use tauri::Manager;
    let state = app.state::<AppState>();
    let Some(bounds) = state.settings.blocking_read().window_bounds else {
        return;
    };
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let Ok(monitors) = window.available_monitors() else {
        return;
    };
    let visible = monitors.iter().any(|m| {
        let p = m.position();
        let s = m.size();
        // Bounds come from a settings file the user can edit, so the sums are
        // done in i64: `x + width` near `i32::MAX` must not overflow.
        let (mx0, my0) = (i64::from(p.x), i64::from(p.y));
        let (mx1, my1) = (mx0 + i64::from(s.width), my0 + i64::from(s.height));
        let (bx0, by0) = (i64::from(bounds.x), i64::from(bounds.y));
        let (bx1, by1) = (
            bx0 + i64::from(bounds.width),
            by0 + i64::from(bounds.height),
        );
        // Require a meaningful overlap, not just a corner pixel.
        let ox = bx1.min(mx1) - bx0.max(mx0);
        let oy = by1.min(my1) - by0.max(my0);
        ox > 200 && oy > 150
    });
    if !visible || bounds.width < 960 || bounds.height < 640 {
        return;
    }
    let _ = window.set_position(tauri::PhysicalPosition::new(bounds.x, bounds.y));
    let _ = window.set_size(tauri::PhysicalSize::new(bounds.width, bounds.height));
    if bounds.maximized {
        let _ = window.maximize();
    }
}

fn remember_window_bounds(window: &tauri::Window) {
    use tauri::Manager;
    let maximized = window.is_maximized().unwrap_or(false);
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    let bounds = settings::WindowBounds {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized,
    };
    let state = window.state::<AppState>();
    tauri::async_runtime::block_on(commands::save_window_bounds(&state, bounds));
}
