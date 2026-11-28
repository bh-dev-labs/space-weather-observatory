//! Local settings. No account, no cloud, no telemetry: a single JSON file in
//! the platform's per-user configuration directory.

use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use swo_core::alert::AlertSettings;

/// Accepted range for `cache_limit_mb`. The lower bound keeps room for one
/// snapshot per product; the upper bound keeps `cache_limit_mb * 1024 * 1024`
/// far from overflowing and the cache far from filling a disk.
pub const CACHE_LIMIT_MB_RANGE: RangeInclusive<u64> = 16..=10_240;
/// Accepted range for `snapshot_retention`. Zero would delete every snapshot,
/// including last-known-good.
pub const SNAPSHOT_RETENTION_RANGE: RangeInclusive<u32> = 1..=10_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    /// IANA time zone name, or `UTC`. "Tonight" wording requires a known zone.
    pub display_time_zone: String,
    pub alert: AlertSettings,
    /// Upper bound on the local cache, enforced on startup and after refresh.
    pub cache_limit_mb: u64,
    /// How many snapshots to retain for replay.
    pub snapshot_retention: u32,
    /// Honour the OS reduced-motion preference; may also be forced on here.
    pub force_reduced_motion: bool,
    /// Remembered window bounds, validated against current monitors on load.
    pub window_bounds: Option<WindowBounds>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: swo_core::SCHEMA_VERSION,
            display_time_zone: "UTC".into(),
            alert: AlertSettings::default(),
            cache_limit_mb: 256,
            snapshot_retention: 48,
            force_reduced_motion: false,
            window_bounds: None,
        }
    }
}

impl Settings {
    pub fn path(config_dir: &Path) -> PathBuf {
        config_dir.join("settings.json")
    }

    /// Load settings, falling back to defaults when the file is absent or
    /// corrupt. A corrupt file is preserved as `.corrupt` rather than deleted.
    pub fn load(config_dir: &Path) -> Self {
        let path = Self::path(config_dir);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Settings>(&raw) {
            Ok(mut s) => {
                if s.alert.validate().is_err() {
                    s.alert = AlertSettings::default();
                }
                s.clamp_limits();
                if !is_plausible_time_zone(&s.display_time_zone) {
                    eprintln!(
                        "settings: display_time_zone {:?} is not a zone name, using UTC",
                        s.display_time_zone
                    );
                    s.display_time_zone = Self::default().display_time_zone;
                }
                s
            }
            Err(_) => {
                let _ = std::fs::rename(&path, path.with_extension("json.corrupt"));
                Self::default()
            }
        }
    }

    /// Check the cache bounds. Returns a plain-language explanation on failure,
    /// so the UI can reject the value rather than silently coerce it.
    pub fn validate_limits(&self) -> Result<(), String> {
        if !CACHE_LIMIT_MB_RANGE.contains(&self.cache_limit_mb) {
            return Err(format!(
                "Cache limit must be between {} and {} MB.",
                CACHE_LIMIT_MB_RANGE.start(),
                CACHE_LIMIT_MB_RANGE.end()
            ));
        }
        if !SNAPSHOT_RETENTION_RANGE.contains(&self.snapshot_retention) {
            return Err(format!(
                "Snapshot retention must be between {} and {}.",
                SNAPSHOT_RETENTION_RANGE.start(),
                SNAPSHOT_RETENTION_RANGE.end()
            ));
        }
        Ok(())
    }

    /// Check the display time zone's shape. The name is handed to the
    /// webview's `Intl` formatter, which is what knows the zone database; this
    /// only keeps a value that could not be a zone name out of the settings
    /// file and out of export metadata.
    pub fn validate_time_zone(&self) -> Result<(), String> {
        if is_plausible_time_zone(&self.display_time_zone) {
            Ok(())
        } else {
            Err("Time zone must be UTC or an IANA zone name such as Europe/Helsinki.".into())
        }
    }

    /// Replace out-of-range cache bounds read from disk with the defaults.
    /// Used on load, where there is no user to report an error to. Returns
    /// whether anything was changed.
    pub fn clamp_limits(&mut self) -> bool {
        let defaults = Self::default();
        let mut changed = false;
        if !CACHE_LIMIT_MB_RANGE.contains(&self.cache_limit_mb) {
            eprintln!(
                "settings: cache_limit_mb {} out of range, using {}",
                self.cache_limit_mb, defaults.cache_limit_mb
            );
            self.cache_limit_mb = defaults.cache_limit_mb;
            changed = true;
        }
        if !SNAPSHOT_RETENTION_RANGE.contains(&self.snapshot_retention) {
            eprintln!(
                "settings: snapshot_retention {} out of range, using {}",
                self.snapshot_retention, defaults.snapshot_retention
            );
            self.snapshot_retention = defaults.snapshot_retention;
            changed = true;
        }
        changed
    }

    /// The cache limit in bytes, without any possibility of overflow.
    pub fn cache_limit_bytes(&self) -> u64 {
        self.cache_limit_mb.saturating_mul(1024 * 1024)
    }

    pub fn save(&self, config_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(config_dir)?;
        let path = Self::path(config_dir);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        // Atomic replace so a crash mid-write cannot corrupt settings.
        std::fs::rename(tmp, path)
    }
}

/// Whether `zone` has the shape of an IANA zone name: 1–64 characters drawn
/// from letters, digits and `_ + - /`. Shape only; see
/// [`Settings::validate_time_zone`].
pub fn is_plausible_time_zone(zone: &str) -> bool {
    (1..=64).contains(&zone.len())
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_zone_names_are_checked_for_shape() {
        for ok in [
            "UTC",
            "Europe/Helsinki",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
        ] {
            assert!(is_plausible_time_zone(ok), "{ok}");
        }
        let too_long = "A".repeat(65);
        for bad in [
            "",
            "Europe/Hel sinki",
            "<script>",
            "UTC\n",
            too_long.as_str(),
        ] {
            assert!(!is_plausible_time_zone(bad), "{bad:?}");
        }
        let mut s = Settings::default();
        assert!(s.validate_time_zone().is_ok());
        s.display_time_zone = "not a zone!".into();
        assert!(s.validate_time_zone().unwrap_err().contains("IANA"));
    }

    #[test]
    fn an_impossible_stored_time_zone_falls_back_to_utc() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            Settings::path(dir.path()),
            r#"{"display_time_zone":"<b>nope</b>","region_label":"kept readable"}"#,
        )
        .unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s.display_time_zone, "UTC");
        assert!(
            !dir.path().join("settings.json.corrupt").exists(),
            "a file written by an older version, with a field since removed, still loads"
        );
    }

    #[test]
    fn defaults_round_trip_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings::default();
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()), s);
    }

    #[test]
    fn a_corrupt_file_falls_back_to_defaults_and_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Settings::path(dir.path()), "{ not json").unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s, Settings::default());
        assert!(dir.path().join("settings.json.corrupt").exists());
    }

    #[test]
    fn invalid_stored_alert_settings_are_replaced_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.alert.entry_threshold_km_s = 5.0; // out of range
        std::fs::write(
            Settings::path(dir.path()),
            serde_json::to_string(&s).unwrap(),
        )
        .unwrap();
        let loaded = Settings::load(dir.path());
        assert_eq!(loaded.alert, AlertSettings::default());
    }

    #[test]
    fn out_of_range_cache_bounds_on_disk_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            Settings::path(dir.path()),
            format!(
                r#"{{"cache_limit_mb":{},"snapshot_retention":0}}"#,
                u64::MAX
            ),
        )
        .unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s.cache_limit_mb, Settings::default().cache_limit_mb);
        assert_eq!(s.snapshot_retention, Settings::default().snapshot_retention);
        assert_eq!(s.cache_limit_bytes(), 256 * 1024 * 1024);
    }

    #[test]
    fn cache_bounds_are_validated_in_plain_language() {
        let mut s = Settings::default();
        assert!(s.validate_limits().is_ok());
        s.cache_limit_mb = 0;
        assert!(s.validate_limits().unwrap_err().contains("Cache limit"));
        s.cache_limit_mb = 10_241;
        assert!(s.validate_limits().is_err());
        s.cache_limit_mb = 16;
        s.snapshot_retention = 0;
        assert!(s.validate_limits().unwrap_err().contains("retention"));
        s.snapshot_retention = 10_001;
        assert!(s.validate_limits().is_err());
        s.snapshot_retention = 10_000;
        assert!(s.validate_limits().is_ok());
        let mut huge = Settings {
            cache_limit_mb: u64::MAX,
            ..Settings::default()
        };
        assert_eq!(
            huge.cache_limit_bytes(),
            u64::MAX,
            "saturates, never panics"
        );
        assert!(huge.clamp_limits());
        assert!(!huge.clamp_limits(), "already in range");
    }

    #[test]
    fn missing_fields_take_defaults_rather_than_failing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            Settings::path(dir.path()),
            r#"{"display_time_zone":"Europe/Helsinki"}"#,
        )
        .unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s.display_time_zone, "Europe/Helsinki");
        assert_eq!(s.alert, AlertSettings::default());
    }
}
