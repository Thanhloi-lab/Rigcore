use serde::{Deserialize, Serialize};

use super::{LedDeviceInfo, LedDeviceRole};

pub const MAX_CUSTOM_PRESETS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LedColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl LedColor {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const DEFAULT_MBOARD: Self = Self { r: 230, g: 70, b: 0 };
    pub const DEFAULT_RAM: Self = Self { r: 230, g: 120, b: 0 };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Scale RGB channels by `brightness_pct` (clamped to `0..=100`) with rounded integer math.
    pub fn scale_brightness(self, brightness_pct: u8) -> Self {
        let pct = brightness_pct.min(100) as u16;
        Self {
            r: ((self.r as u16 * pct + 50) / 100) as u8,
            g: ((self.g as u16 * pct + 50) / 100) as u8,
            b: ((self.b as u16 * pct + 50) / 100) as u8,
        }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn from_hex(input: &str) -> Option<Self> {
        let s = input.trim();
        let hex = s.strip_prefix('#').unwrap_or(s);
        if hex.len() != 6 || !hex.is_ascii() {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LedEffectMode {
    #[default]
    Static,
}

impl LedEffectMode {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Static => "Static",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_brightness_100() -> u8 {
    100
}

fn default_speed_50() -> u8 {
    50
}

fn default_global_color() -> LedColor {
    LedColor::DEFAULT_RAM
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedDeviceConfig {
    pub id: String,
    #[serde(default = "default_true")]
    pub on: bool,
    #[serde(default)]
    pub mode: LedEffectMode,
    #[serde(default = "default_global_color")]
    pub color: LedColor,
    #[serde(default = "default_brightness_100")]
    pub brightness: u8,
    #[serde(default = "default_speed_50")]
    pub speed: u8,
    #[serde(default)]
    pub led_count: Option<u16>,
}

impl LedDeviceConfig {
    pub fn default_for(dev: &LedDeviceInfo) -> Self {
        let id_lower = dev.id.to_ascii_lowercase();
        if dev.role == LedDeviceRole::Motherboard
            || id_lower.contains("mboard")
            || id_lower.contains("colorful")
        {
            Self {
                id: dev.id.clone(),
                on: true,
                mode: LedEffectMode::Static,
                color: LedColor::DEFAULT_MBOARD,
                brightness: 20,
                speed: 50,
                led_count: Some(200),
            }
        } else if dev.role == LedDeviceRole::Ram || id_lower.contains("dram") || id_lower.contains("smbus:") {
            Self {
                id: dev.id.clone(),
                on: true,
                mode: LedEffectMode::Static,
                color: LedColor::DEFAULT_RAM,
                brightness: 100,
                speed: 50,
                led_count: Some(dev.led_count),
            }
        } else {
            Self {
                id: dev.id.clone(),
                on: true,
                mode: LedEffectMode::Static,
                color: LedColor::DEFAULT_RAM,
                brightness: 100,
                speed: 50,
                led_count: Some(dev.led_count),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedControlConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub apply_on_startup: bool,
    #[serde(default = "default_true")]
    pub apply_on_wake: bool,
    #[serde(default)]
    pub sync_all: bool,
    #[serde(default = "default_true")]
    pub global_on: bool,
    #[serde(default = "default_global_color")]
    pub global_color: LedColor,
    #[serde(default = "default_brightness_100")]
    pub global_brightness: u8,
    #[serde(default)]
    pub global_mode: LedEffectMode,
    #[serde(default)]
    pub devices: Vec<LedDeviceConfig>,
    #[serde(default)]
    pub custom_presets: Vec<LedColor>,
}

impl Default for LedControlConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            apply_on_startup: true,
            apply_on_wake: true,
            sync_all: false,
            global_on: true,
            global_color: LedColor::DEFAULT_RAM,
            global_brightness: 100,
            global_mode: LedEffectMode::Static,
            devices: Vec::new(),
            custom_presets: Vec::new(),
        }
    }
}

impl LedControlConfig {
    /// Resolve the effective configuration for a discovered device, respecting `sync_all`,
    /// persisted per-device settings, and role-aware defaults (`MBoard`: R230/G70/B0 @ 20%,
    /// `RAM`: R230/G120/B0 @ 100%).
    pub fn effective_config_for(&self, dev: &LedDeviceInfo) -> LedDeviceConfig {
        let base = self
            .devices
            .iter()
            .find(|d| d.id == dev.id)
            .cloned()
            .unwrap_or_else(|| LedDeviceConfig::default_for(dev));

        if self.sync_all {
            LedDeviceConfig {
                id: dev.id.clone(),
                on: self.global_on,
                mode: self.global_mode,
                color: self.global_color,
                brightness: self.global_brightness.min(100),
                speed: base.speed.min(100),
                led_count: base.led_count.or(Some(dev.led_count)),
            }
        } else {
            LedDeviceConfig {
                brightness: base.brightness.min(100),
                speed: base.speed.min(100),
                led_count: base.led_count.or(Some(dev.led_count)),
                ..base
            }
        }
    }

    /// Insert or update a per-device configuration entry.
    pub fn upsert_device(&mut self, cfg: LedDeviceConfig) {
        if let Some(existing) = self.devices.iter_mut().find(|d| d.id == cfg.id) {
            *existing = cfg;
        } else {
            self.devices.push(cfg);
        }
    }

    /// Save a custom preset color (deduplicated, capped at `MAX_CUSTOM_PRESETS`).
    /// Returns `true` if the preset list changed.
    pub fn add_custom_preset(&mut self, color: LedColor) -> bool {
        if self.custom_presets.contains(&color) {
            return false;
        }
        if self.custom_presets.len() >= MAX_CUSTOM_PRESETS {
            let excess = self.custom_presets.len() - MAX_CUSTOM_PRESETS + 1;
            self.custom_presets.drain(0..excess);
        }
        self.custom_presets.push(color);
        true
    }

    /// Remove a saved custom preset color. Returns `true` if at least one entry was removed.
    pub fn remove_custom_preset(&mut self, color: LedColor) -> bool {
        let before = self.custom_presets.len();
        self.custom_presets.retain(|&c| c != color);
        self.custom_presets.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::led::{LedDeviceInfo, LedDeviceRole, LedTransportKind};
    use crate::system::AppConfig;

    #[test]
    fn led_color_scale_brightness_and_hex() {
        let base = LedColor::new(230, 70, 0);
        assert_eq!(base.scale_brightness(100), LedColor::new(230, 70, 0));
        assert_eq!(base.scale_brightness(150), LedColor::new(230, 70, 0));
        assert_eq!(base.scale_brightness(0), LedColor::BLACK);
        assert_eq!(base.scale_brightness(20), LedColor::new(46, 14, 0));
        assert_eq!(LedColor::new(255, 1, 100).scale_brightness(50), LedColor::new(128, 1, 50));

        assert_eq!(base.to_hex(), "#E64600");
        assert_eq!(LedColor::from_hex("#e64600"), Some(base));
        assert_eq!(LedColor::from_hex("  E67800 "), Some(LedColor::new(230, 120, 0)));
        assert_eq!(LedColor::from_hex("#12345"), None);
        assert_eq!(LedColor::from_hex("#GGGGGG"), None);
        assert_eq!(LedColor::from_hex(""), None);
    }

    #[test]
    fn led_control_defaults_and_effective_configs() {
        let cfg = LedControlConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.apply_on_startup);
        assert!(cfg.apply_on_wake);
        assert!(!cfg.sync_all);
        assert!(cfg.global_on);
        assert_eq!(cfg.global_color, LedColor::new(230, 120, 0));
        assert_eq!(cfg.global_brightness, 100);
        assert_eq!(cfg.global_mode, LedEffectMode::Static);

        let mboard = LedDeviceInfo {
            id: "hid:colorful:2f4c:1018".to_string(),
            name: "Mainboard".to_string(),
            role: LedDeviceRole::Motherboard,
            transport: LedTransportKind::UsbHid,
            led_count: 200,
            firmware: None,
            supported_modes: vec![LedEffectMode::Static],
        };
        let ram = LedDeviceInfo {
            id: "smbus:p0:0x70".to_string(),
            name: "RAM #1".to_string(),
            role: LedDeviceRole::Ram,
            transport: LedTransportKind::Smbus,
            led_count: 8,
            firmware: Some("AUMA0-E6K5-0106".to_string()),
            supported_modes: vec![LedEffectMode::Static],
        };

        let mb_eff = cfg.effective_config_for(&mboard);
        assert_eq!(mb_eff.color, LedColor::new(230, 70, 0));
        assert_eq!(mb_eff.brightness, 20);
        assert_eq!(mb_eff.led_count, Some(200));
        assert!(mb_eff.on);

        let ram_eff = cfg.effective_config_for(&ram);
        assert_eq!(ram_eff.color, LedColor::new(230, 120, 0));
        assert_eq!(ram_eff.brightness, 100);
        assert_eq!(ram_eff.led_count, Some(8));

        let mut synced = cfg.clone();
        synced.sync_all = true;
        synced.global_on = false;
        synced.global_color = LedColor::new(10, 20, 30);
        synced.global_brightness = 55;
        let mb_synced = synced.effective_config_for(&mboard);
        assert!(!mb_synced.on);
        assert_eq!(mb_synced.color, LedColor::new(10, 20, 30));
        assert_eq!(mb_synced.brightness, 55);
        assert_eq!(mb_synced.led_count, Some(200));
    }

    #[test]
    fn app_config_deserializes_legacy_json_without_led_control() {
        let legacy_json = r#"{
            "start_minimized": true,
            "pause_on_display_off": false
        }"#;
        let cfg: AppConfig = serde_json::from_str(legacy_json).expect("legacy AppConfig parses");
        assert!(cfg.start_minimized);
        assert!(!cfg.pause_on_display_off);
        assert!(!cfg.led_control.enabled);
        assert_eq!(cfg.led_control.global_color, LedColor::new(230, 120, 0));
        assert_eq!(cfg.led_control.global_brightness, 100);
    }

    #[test]
    fn led_effect_mode_serde_tag() {
        let json = serde_json::to_string(&LedEffectMode::Static).unwrap();
        assert_eq!(json, r#"{"kind":"static"}"#);
        let parsed: LedEffectMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, LedEffectMode::Static);
    }

    #[test]
    fn custom_presets_serde_default_dedup_cap_and_remove() {
        // Legacy JSON without `custom_presets` deserializes to empty Vec.
        let legacy = r#"{"enabled":true}"#;
        let parsed: LedControlConfig = serde_json::from_str(legacy).unwrap();
        assert!(parsed.enabled);
        assert!(parsed.custom_presets.is_empty());

        let mut cfg = LedControlConfig::default();
        let c1 = LedColor::new(230, 90, 0);
        let c2 = LedColor::new(10, 200, 150);
        assert!(cfg.add_custom_preset(c1));
        assert!(!cfg.add_custom_preset(c1), "duplicate must be ignored");
        assert!(cfg.add_custom_preset(c2));
        assert_eq!(cfg.custom_presets, vec![c1, c2]);

        // Round-trip through JSON.
        let json = serde_json::to_string(&cfg).unwrap();
        let reloaded: LedControlConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(reloaded.custom_presets, vec![c1, c2]);

        // Cap at MAX_CUSTOM_PRESETS by evicting oldest entries.
        for i in 2..=MAX_CUSTOM_PRESETS + 2 {
            assert!(cfg.add_custom_preset(LedColor::new(i as u8, 50, 100)));
        }
        assert_eq!(cfg.custom_presets.len(), MAX_CUSTOM_PRESETS);
        assert!(!cfg.custom_presets.contains(&c1));
        assert!(!cfg.custom_presets.contains(&c2));
        assert!(cfg
            .custom_presets
            .contains(&LedColor::new((MAX_CUSTOM_PRESETS + 2) as u8, 50, 100)));

        // Remove existing and missing entries.
        let target = cfg.custom_presets[0];
        assert!(cfg.remove_custom_preset(target));
        assert!(!cfg.remove_custom_preset(target));
        assert_eq!(cfg.custom_presets.len(), MAX_CUSTOM_PRESETS - 1);
    }
}
