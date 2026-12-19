use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::device::aio_hid::AioCoolerConfig;
use crate::device::coolmoon_hub::CoolmoonHubConfig;
use crate::fan::curve::FanControlConfig;
use crate::led::LedControlConfig;
use crate::telemetry::cpuid::SensorClass;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryConfig {
    #[serde(default = "default_poll_ms")]
    pub poll_interval_ms: u64,
    #[serde(default = "default_true")]
    pub enable_temperature: bool,
    #[serde(default)]
    pub enable_utilization: bool,
    #[serde(default)]
    pub enable_clock: bool,
    #[serde(default)]
    pub enable_power: bool,
    #[serde(default)]
    pub enable_voltage: bool,
    #[serde(default)]
    pub enable_fan: bool,
    #[serde(default)]
    pub enable_windows_metrics: bool,
}

fn default_poll_ms() -> u64 {
    1000
}

fn default_true() -> bool {
    true
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 1000,
            enable_temperature: true,
            enable_utilization: false,
            enable_clock: false,
            enable_power: false,
            enable_voltage: false,
            enable_fan: false,
            enable_windows_metrics: false,
        }
    }
}

impl TelemetryConfig {
    pub fn enabled_sensor_classes(&self) -> Vec<SensorClass> {
        let mut classes = Vec::with_capacity(6);
        if self.enable_temperature {
            classes.push(SensorClass::Temperature);
        }
        if self.enable_utilization {
            classes.push(SensorClass::Utilization);
        }
        if self.enable_clock {
            classes.push(SensorClass::ClockSpeed);
        }
        if self.enable_power {
            classes.push(SensorClass::Power);
        }
        if self.enable_voltage {
            classes.push(SensorClass::Voltage);
        }
        if self.enable_fan {
            classes.push(SensorClass::Fan);
        }
        classes
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSettings {
    pub theme_path: Option<String>,
    pub brightness: u8,
    pub fps: u32,
    pub jpeg_quality: u8,
    /// `None` = Auto from SNCode prefix (`VMAXA/B/C/D`), `Some(deg)` = manual override (0/90/180/270)
    pub rotation_override: Option<u16>,
    pub paused: bool,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            theme_path: None,
            brightness: 100,
            fps: 24,
            jpeg_quality: 80,
            rotation_override: None,
            paused: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default = "default_true")]
    pub pause_on_display_off: bool,
    #[serde(default)]
    pub telemetry: TelemetryConfig,
    #[serde(default)]
    pub aio_cooler: AioCoolerConfig,
    #[serde(default)]
    pub coolmoon_hub: CoolmoonHubConfig,
    #[serde(default)]
    pub active_fan_profile: Option<String>,
    #[serde(default)]
    pub fan_control: FanControlConfig,
    #[serde(default)]
    pub led_control: LedControlConfig,
    #[serde(default)]
    pub devices: HashMap<String, DeviceSettings>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            start_minimized: false,
            pause_on_display_off: true,
            telemetry: TelemetryConfig::default(),
            aio_cooler: AioCoolerConfig::default(),
            coolmoon_hub: CoolmoonHubConfig::default(),
            active_fan_profile: None,
            fan_control: FanControlConfig::default(),
            led_control: LedControlConfig::default(),
            devices: HashMap::new(),
        }
    }
}

impl AppConfig {
    pub const APP_DATA_DIR_NAME: &'static str = "RigCore";
    pub const LEGACY_DATA_DIR_NAME: &'static str = "JonsboUnifiedRS";

    pub fn data_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join(Self::APP_DATA_DIR_NAME)
    }

    pub fn legacy_data_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join(Self::LEGACY_DATA_DIR_NAME)
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn themes_dir() -> PathBuf {
        Self::data_dir().join("themes")
    }

    pub fn fan_profiles_dir() -> PathBuf {
        Self::data_dir().join("fan_profiles")
    }

    pub fn load_or_default() -> Self {
        let _ = migrate_legacy_data_dir();
        let p = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(cfg) = serde_json::from_str::<Self>(raw.trim_start_matches('\u{feff}')) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn load_with_fan_profile() -> (Self, Option<String>) {
        let _ = migrate_legacy_data_dir();
        Self::load_with_fan_profile_from(&Self::config_path(), &Self::fan_profiles_dir())
    }

    pub fn load_with_fan_profile_from(
        config_path: &Path,
        profiles_dir: &Path,
    ) -> (Self, Option<String>) {
        let mut cfg = fs::read_to_string(config_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(raw.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default();

        if let Some(ref fname) = cfg.active_fan_profile.clone() {
            match crate::fan::profile::load_profile_from_dir(profiles_dir, fname) {
                Ok(prof) => {
                    cfg.fan_control = prof.fan_control;
                    return (cfg, None);
                }
                Err(e) => {
                    cfg.fan_control.enabled = false;
                    return (
                        cfg,
                        Some(format!(
                            "Không thể nạp profile quạt '{fname}': {e}. Vui lòng chọn profile khác hoặc bấm Quét / Auto Calibrate lại."
                        )),
                    );
                }
            }
        }

        if !cfg.fan_control.channels.is_empty() {
            let has_valid_profile = crate::fan::profile::list_profiles_in_dir(profiles_dir)
                .into_iter()
                .any(|p| p.valid);
            if !has_valid_profile {
                let mut profile = crate::fan::profile::FanProfileFile {
                    schema_version: 1,
                    name: "default".to_string(),
                    chip_name: None,
                    chip_slug: None,
                    control_count: Some(cfg.fan_control.channels.len()),
                    created_at: None,
                    updated_at: None,
                    fan_control: cfg.fan_control.clone(),
                };
                if let Ok(fname) = crate::fan::profile::create_unique_profile_in_dir(
                    profiles_dir,
                    "default",
                    &mut profile,
                ) {
                    cfg.active_fan_profile = Some(fname);
                    let _ = cfg.save_to(config_path);
                }
            }
        }

        (cfg, None)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), std::io::Error> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, raw)
    }

    pub fn save(&self) -> Result<(), std::io::Error> {
        self.save_to(&Self::config_path())
    }

    pub fn get_or_default_device(&mut self, sn_key: &str) -> DeviceSettings {
        self.devices
            .entry(sn_key.to_string())
            .or_default()
            .clone()
    }
}

/// One-time, idempotent migration from `%LOCALAPPDATA%\JonsboUnifiedRS` to
/// `%LOCALAPPDATA%\RigCore`. Copies `config.json`, `themes\`, and `fan_profiles\`
/// without deleting the legacy backup directory and skips `logs\` / transient files.
/// Returns `Ok(true)` if any legacy file or directory was copied.
pub fn migrate_legacy_data_dir() -> Result<bool, std::io::Error> {
    migrate_legacy_data_dir_between(&AppConfig::legacy_data_dir(), &AppConfig::data_dir())
}

pub fn migrate_legacy_data_dir_between(src: &Path, dst: &Path) -> Result<bool, std::io::Error> {
    if dst.join("config.json").exists() || !src.is_dir() {
        return Ok(false);
    }

    let mut migrated = false;

    let src_cfg = src.join("config.json");
    if src_cfg.is_file() {
        fs::create_dir_all(dst)?;
        fs::copy(&src_cfg, dst.join("config.json"))?;
        migrated = true;
    }

    for subdir in ["themes", "fan_profiles"] {
        let src_sub = src.join(subdir);
        if src_sub.is_dir() {
            let dst_sub = dst.join(subdir);
            if copy_dir_recursive_missing(&src_sub, &dst_sub)? {
                migrated = true;
            }
        }
    }

    Ok(migrated)
}

fn copy_dir_recursive_missing(src: &Path, dst: &Path) -> Result<bool, std::io::Error> {
    fs::create_dir_all(dst)?;
    let mut copied_any = false;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            if copy_dir_recursive_missing(&src_path, &dst_path)? {
                copied_any = true;
            }
        } else if file_type.is_file() && !dst_path.exists() {
            fs::copy(&src_path, &dst_path)?;
            copied_any = true;
        }
    }
    Ok(copied_any)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fan::curve::FanChannelConfig;
    use crate::fan::profile::{create_unique_profile_in_dir, FanProfileFile};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        fn new(prefix: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("jonsbo_cfg_test_{prefix}_{pid}_{seq}"));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn load_with_fan_profile_valid_profile() {
        let tmp = TempTestDir::new("valid");
        let cfg_path = tmp.path().join("config.json");
        let profiles_dir = tmp.path().join("fan_profiles");

        let mut ch0 = FanChannelConfig::default_for_index(0);
        ch0.nickname = "Top Profile Fan".to_string();
        ch0.enabled = true;
        let mut prof = FanProfileFile {
            schema_version: 1,
            name: "Gaming".to_string(),
            chip_name: Some("NCT6799D".to_string()),
            chip_slug: Some("nct6799d".to_string()),
            control_count: Some(1),
            created_at: None,
            updated_at: None,
            fan_control: FanControlConfig {
                enabled: true,
                restore_bios_on_sensor_loss: true,
                channels: vec![ch0],
                curves: FanControlConfig::default().curves,
            },
        };
        let fname = create_unique_profile_in_dir(&profiles_dir, "Gaming", &mut prof).unwrap();

        let mut app_cfg = AppConfig::default();
        app_cfg.active_fan_profile = Some(fname);
        app_cfg.fan_control.enabled = false;
        app_cfg.save_to(&cfg_path).unwrap();

        let (loaded, err) = AppConfig::load_with_fan_profile_from(&cfg_path, &profiles_dir);
        assert!(err.is_none(), "expected no error, got {err:?}");
        assert!(loaded.fan_control.enabled);
        assert_eq!(loaded.fan_control.channels.len(), 1);
        assert_eq!(loaded.fan_control.channels[0].nickname, "Top Profile Fan");
    }

    #[test]
    fn load_with_fan_profile_missing_or_corrupt_disables_fan_control() {
        let tmp = TempTestDir::new("broken");
        let cfg_path = tmp.path().join("config.json");
        let profiles_dir = tmp.path().join("fan_profiles");
        fs::create_dir_all(&profiles_dir).unwrap();

        // Case 1: missing profile file
        let mut app_cfg = AppConfig::default();
        app_cfg.active_fan_profile = Some("missing.json".to_string());
        app_cfg.fan_control.enabled = true;
        app_cfg.save_to(&cfg_path).unwrap();

        let (loaded_missing, err_missing) =
            AppConfig::load_with_fan_profile_from(&cfg_path, &profiles_dir);
        assert!(!loaded_missing.fan_control.enabled);
        assert!(err_missing
            .as_deref()
            .is_some_and(|m| m.contains("missing.json")));

        // Case 2: corrupted profile file
        fs::write(profiles_dir.join("broken.json"), "{ invalid json").unwrap();
        app_cfg.active_fan_profile = Some("broken.json".to_string());
        app_cfg.fan_control.enabled = true;
        app_cfg.save_to(&cfg_path).unwrap();

        let (loaded_corrupt, err_corrupt) =
            AppConfig::load_with_fan_profile_from(&cfg_path, &profiles_dir);
        assert!(!loaded_corrupt.fan_control.enabled);
        assert!(err_corrupt
            .as_deref()
            .is_some_and(|m| m.contains("broken.json")));
    }

    #[test]
    fn load_with_fan_profile_auto_migrates_legacy_config() {
        let tmp = TempTestDir::new("migrate");
        let cfg_path = tmp.path().join("config.json");
        let profiles_dir = tmp.path().join("fan_profiles");

        let mut legacy_ch = FanChannelConfig::default_for_index(0);
        legacy_ch.nickname = "Legacy Migrated".to_string();
        legacy_ch.enabled = true;

        let mut legacy_cfg = AppConfig::default();
        legacy_cfg.active_fan_profile = None;
        legacy_cfg.fan_control.enabled = true;
        legacy_cfg.fan_control.channels = vec![legacy_ch];
        legacy_cfg.save_to(&cfg_path).unwrap();

        let (loaded, err) = AppConfig::load_with_fan_profile_from(&cfg_path, &profiles_dir);
        assert!(err.is_none());
        assert_eq!(loaded.active_fan_profile.as_deref(), Some("default.json"));
        assert!(profiles_dir.join("default.json").is_file());

        // Verify persisted config.json was updated with active_fan_profile
        let raw = fs::read_to_string(&cfg_path).unwrap();
        let on_disk: AppConfig = serde_json::from_str(&raw).unwrap();
        assert_eq!(on_disk.active_fan_profile.as_deref(), Some("default.json"));
    }

    #[test]
    fn migrate_legacy_data_dir_copies_expected_items_and_is_idempotent() {
        let tmp = TempTestDir::new("legacy_rebrand");
        let legacy = tmp.path().join("JonsboUnifiedRS");
        let rigcore = tmp.path().join("RigCore");

        // Missing legacy dir -> no-op
        assert!(!migrate_legacy_data_dir_between(&legacy, &rigcore).unwrap());
        assert!(!rigcore.exists());

        // Populate legacy dir with config, nested theme, fan profile, logs, and transient file
        fs::create_dir_all(legacy.join("themes").join("pack1")).unwrap();
        fs::create_dir_all(legacy.join("fan_profiles")).unwrap();
        fs::create_dir_all(legacy.join("logs")).unwrap();
        fs::write(legacy.join("config.json"), r#"{"start_minimized":true}"#).unwrap();
        fs::write(legacy.join("themes").join("pack1").join("t.json"), "{}").unwrap();
        fs::write(legacy.join("fan_profiles").join("quiet.json"), "{}").unwrap();
        fs::write(legacy.join("logs").join("jonsbo-unified.log"), "old log").unwrap();
        fs::write(legacy.join("temp.lock"), "transient").unwrap();

        assert!(migrate_legacy_data_dir_between(&legacy, &rigcore).unwrap());
        assert_eq!(
            fs::read_to_string(rigcore.join("config.json")).unwrap(),
            r#"{"start_minimized":true}"#
        );
        assert!(rigcore.join("themes").join("pack1").join("t.json").is_file());
        assert!(rigcore.join("fan_profiles").join("quiet.json").is_file());
        assert!(!rigcore.join("logs").exists());
        assert!(!rigcore.join("temp.lock").exists());
        // Legacy backup folder remains untouched
        assert!(legacy.join("config.json").is_file());
        assert!(legacy.join("logs").join("jonsbo-unified.log").is_file());

        // Idempotency: modifying destination config must not be overwritten
        fs::write(rigcore.join("config.json"), r#"{"start_minimized":false}"#).unwrap();
        assert!(!migrate_legacy_data_dir_between(&legacy, &rigcore).unwrap());
        assert_eq!(
            fs::read_to_string(rigcore.join("config.json")).unwrap(),
            r#"{"start_minimized":false}"#
        );
    }
}
