use std::collections::HashMap;
use std::fs;
use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::telemetry::TelemetrySnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanTempSource {
    CpuTemp,
    GpuTemp,
    GpuHotspot,
    RamTemp,
    VrmTemp,
    DiskTemp,
}

impl FanTempSource {
    pub const ALL: &'static [Self] = &[
        Self::CpuTemp,
        Self::GpuTemp,
        Self::GpuHotspot,
        Self::RamTemp,
        Self::VrmTemp,
        Self::DiskTemp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::CpuTemp => "Nhiệt độ CPU (°C)",
            Self::GpuTemp => "Nhiệt độ GPU (°C)",
            Self::GpuHotspot => "GPU Hotspot (°C)",
            Self::RamTemp => "Nhiệt độ RAM (°C)",
            Self::VrmTemp => "Nhiệt độ VRM (°C)",
            Self::DiskTemp => "Nhiệt độ Ổ cứng (°C)",
        }
    }

    pub fn read_from(self, snap: &TelemetrySnapshot) -> Option<f32> {
        if !snap.cpuid_ok {
            return None;
        }
        let val = match self {
            Self::CpuTemp => (snap.cpu_temp > 0.0).then_some(snap.cpu_temp),
            Self::GpuTemp => (snap.gpu_temp > 0.0).then_some(snap.gpu_temp),
            Self::GpuHotspot => snap.gpu_hotspot_temp,
            Self::RamTemp => snap.ram_temp,
            Self::VrmTemp => snap.vrm_temp,
            Self::DiskTemp => (snap.disk_temp > 0.0).then_some(snap.disk_temp),
        }?;
        (val.is_finite() && val > -50.0 && val < 150.0).then_some(val)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub temp_c: f32,
    pub percent: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HysteresisConfig {
    #[serde(default = "default_hyst")]
    pub hysteresis_up: f32,
    #[serde(default = "default_hyst")]
    pub hysteresis_down: f32,
    #[serde(default = "default_response_sec")]
    pub response_time_up_sec: f32,
    #[serde(default = "default_response_sec")]
    pub response_time_down_sec: f32,
    #[serde(default)]
    pub ignore_hysteresis_at_limits: bool,
}

fn default_hyst() -> f32 {
    2.0
}

fn default_response_sec() -> f32 {
    8.0
}

impl Default for HysteresisConfig {
    fn default() -> Self {
        Self {
            hysteresis_up: 2.0,
            hysteresis_down: 2.0,
            response_time_up_sec: 8.0,
            response_time_down_sec: 8.0,
            ignore_hysteresis_at_limits: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphCurveConfig {
    pub name: String,
    pub temp_source: FanTempSource,
    pub points: Vec<CurvePoint>,
    #[serde(default)]
    pub hysteresis: HysteresisConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MixFunction {
    Max,
    Min,
    Average,
    Sum,
}

impl MixFunction {
    pub const ALL: &'static [Self] = &[Self::Max, Self::Min, Self::Average, Self::Sum];

    pub fn label(self) -> &'static str {
        match self {
            Self::Max => "Max (Lớn nhất)",
            Self::Min => "Min (Nhỏ nhất)",
            Self::Average => "Average (Trung bình)",
            Self::Sum => "Sum (Cộng gộp)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MixCurveConfig {
    pub name: String,
    pub mix_function: MixFunction,
    pub curve_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum FanCurveDef {
    Graph(GraphCurveConfig),
    Mix(MixCurveConfig),
}

impl FanCurveDef {
    pub fn name(&self) -> &str {
        match self {
            Self::Graph(g) => &g.name,
            Self::Mix(m) => &m.name,
        }
    }

    pub fn set_name(&mut self, new_name: String) {
        match self {
            Self::Graph(g) => g.name = new_name,
            Self::Mix(m) => m.name = new_name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ControlVerificationStatus {
    #[default]
    Unknown,
    Controllable,
    Unresponsive,
    NotDetected,
}

impl ControlVerificationStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Chưa kiểm tra",
            Self::Controllable => "Nghe lệnh Main",
            Self::Unresponsive => "Cố định (Pump/DC)",
            Self::NotDetected => "Không có quạt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CalibrationPoint {
    pub pwm_percent: f32,
    pub rpm: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanChannelConfig {
    pub channel_index: usize,
    pub nickname: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub manual_mode: bool,
    #[serde(default = "default_manual_pct")]
    pub manual_percent: f32,
    #[serde(default)]
    pub curve_name: Option<String>,
    #[serde(default)]
    pub offset_percent: f32,
    #[serde(default)]
    pub min_percent: f32,
    #[serde(default = "default_step")]
    pub step_up_per_sec: f32,
    #[serde(default = "default_step")]
    pub step_down_per_sec: f32,
    #[serde(default)]
    pub paired_sensor_id: Option<String>,
    #[serde(default)]
    pub verification_status: ControlVerificationStatus,
    #[serde(default)]
    pub detected_min_rpm: Option<f32>,
    #[serde(default)]
    pub detected_max_rpm: Option<f32>,
    #[serde(default)]
    pub start_percent: Option<f32>,
    #[serde(default)]
    pub stop_percent: Option<f32>,
    #[serde(default)]
    pub calibration_points: Vec<CalibrationPoint>,
}

fn default_manual_pct() -> f32 {
    50.0
}

fn default_step() -> f32 {
    8.0
}

impl FanChannelConfig {
    pub fn default_for_index(idx: usize) -> Self {
        Self {
            channel_index: idx,
            nickname: format!("Fan #{}", idx + 1),
            enabled: false,
            hidden: false,
            manual_mode: false,
            manual_percent: 50.0,
            curve_name: None,
            offset_percent: 0.0,
            min_percent: 0.0,
            step_up_per_sec: 8.0,
            step_down_per_sec: 8.0,
            paired_sensor_id: None,
            verification_status: ControlVerificationStatus::Unknown,
            detected_min_rpm: None,
            detected_max_rpm: None,
            start_percent: None,
            stop_percent: None,
            calibration_points: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanControlConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub restore_bios_on_sensor_loss: bool,
    #[serde(default = "default_channels")]
    pub channels: Vec<FanChannelConfig>,
    #[serde(default = "default_curves")]
    pub curves: Vec<FanCurveDef>,
}

fn default_true() -> bool {
    true
}

fn default_channels() -> Vec<FanChannelConfig> {
    Vec::new()
}

fn default_curves() -> Vec<FanCurveDef> {
    vec![
        FanCurveDef::Graph(GraphCurveConfig {
            name: "CPU".to_string(),
            temp_source: FanTempSource::CpuTemp,
            points: vec![
                CurvePoint { temp_c: 40.0, percent: 25.0 },
                CurvePoint { temp_c: 55.0, percent: 45.0 },
                CurvePoint { temp_c: 70.0, percent: 65.0 },
                CurvePoint { temp_c: 85.0, percent: 95.0 },
                CurvePoint { temp_c: 90.0, percent: 100.0 },
            ],
            hysteresis: HysteresisConfig::default(),
        }),
        FanCurveDef::Graph(GraphCurveConfig {
            name: "GPU".to_string(),
            temp_source: FanTempSource::GpuTemp,
            points: vec![
                CurvePoint { temp_c: 40.0, percent: 40.0 },
                CurvePoint { temp_c: 50.0, percent: 60.0 },
                CurvePoint { temp_c: 62.0, percent: 82.0 },
                CurvePoint { temp_c: 72.0, percent: 100.0 },
            ],
            hysteresis: HysteresisConfig::default(),
        }),
        FanCurveDef::Mix(MixCurveConfig {
            name: "CPU GPU".to_string(),
            mix_function: MixFunction::Max,
            curve_names: vec!["GPU".to_string(), "CPU".to_string()],
        }),
    ]
}

impl Default for FanControlConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            restore_bios_on_sensor_loss: true,
            channels: default_channels(),
            curves: default_curves(),
        }
    }
}

impl FanControlConfig {
    pub fn sync_channel_count(&mut self, control_count: usize) {
        for idx in 0..control_count {
            if !self.channels.iter().any(|c| c.channel_index == idx) {
                self.channels.push(FanChannelConfig::default_for_index(idx));
            }
        }
        self.channels.sort_by_key(|c| c.channel_index);
    }
}

/// Pure piecewise-linear interpolation with clamping on sorted `(temp_c, percent)` points.
pub fn interpolate_curve_points(points: &[CurvePoint], temp_c: f32) -> f32 {
    if points.is_empty() {
        return 50.0;
    }
    if points.len() == 1 {
        return points[0].percent.clamp(0.0, 100.0);
    }

    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));

    if temp_c <= sorted[0].temp_c {
        return sorted[0].percent.clamp(0.0, 100.0);
    }
    let last = sorted.len() - 1;
    if temp_c >= sorted[last].temp_c {
        return sorted[last].percent.clamp(0.0, 100.0);
    }

    for pair in sorted.windows(2) {
        let p0 = pair[0];
        let p1 = pair[1];
        if temp_c >= p0.temp_c && temp_c <= p1.temp_c {
            let span = p1.temp_c - p0.temp_c;
            if span.abs() <= f32::EPSILON {
                return p1.percent.clamp(0.0, 100.0);
            }
            let t = (temp_c - p0.temp_c) / span;
            return (p0.percent + t * (p1.percent - p0.percent)).clamp(0.0, 100.0);
        }
    }

    sorted[last].percent.clamp(0.0, 100.0)
}

#[derive(Debug, Clone, Default)]
struct HysteresisState {
    effective_temp: Option<f32>,
    pending_up_since: Option<f64>,
    pending_down_since: Option<f64>,
}

impl HysteresisState {
    fn update(
        &mut self,
        raw_temp: f32,
        cfg: &HysteresisConfig,
        min_limit_temp: Option<f32>,
        max_limit_temp: Option<f32>,
        now_sec: f64,
    ) -> f32 {
        let Some(eff) = self.effective_temp else {
            self.effective_temp = Some(raw_temp);
            self.pending_up_since = None;
            self.pending_down_since = None;
            return raw_temp;
        };

        if cfg.ignore_hysteresis_at_limits {
            let at_min = min_limit_temp.is_some_and(|m| raw_temp <= m);
            let at_max = max_limit_temp.is_some_and(|m| raw_temp >= m);
            if at_min || at_max {
                self.effective_temp = Some(raw_temp);
                self.pending_up_since = None;
                self.pending_down_since = None;
                return raw_temp;
            }
        }

        if raw_temp > eff {
            self.pending_down_since = None;
            let threshold = cfg.hysteresis_up.max(0.0);
            if raw_temp - eff >= threshold {
                let wait = cfg.response_time_up_sec.max(0.0) as f64;
                if wait <= 0.0 {
                    self.effective_temp = Some(raw_temp);
                    self.pending_up_since = None;
                    return raw_temp;
                }
                let since = *self.pending_up_since.get_or_insert(now_sec);
                if now_sec - since >= wait {
                    self.effective_temp = Some(raw_temp);
                    self.pending_up_since = None;
                    return raw_temp;
                }
            } else {
                self.pending_up_since = None;
            }
        } else if raw_temp < eff {
            self.pending_up_since = None;
            let threshold = cfg.hysteresis_down.max(0.0);
            if eff - raw_temp >= threshold {
                let wait = cfg.response_time_down_sec.max(0.0) as f64;
                if wait <= 0.0 {
                    self.effective_temp = Some(raw_temp);
                    self.pending_down_since = None;
                    return raw_temp;
                }
                let since = *self.pending_down_since.get_or_insert(now_sec);
                if now_sec - since >= wait {
                    self.effective_temp = Some(raw_temp);
                    self.pending_down_since = None;
                    return raw_temp;
                }
            } else {
                self.pending_down_since = None;
            }
        } else {
            self.pending_up_since = None;
            self.pending_down_since = None;
        }

        self.effective_temp.unwrap_or(raw_temp)
    }
}

#[derive(Debug, Default)]
pub struct FanCurveEngine {
    hysteresis_states: HashMap<String, HysteresisState>,
    channel_slew: HashMap<usize, f32>,
}

impl FanCurveEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_all(&mut self) {
        self.hysteresis_states.clear();
        self.channel_slew.clear();
    }

    pub fn reset_channel(&mut self, channel_index: usize) {
        self.channel_slew.remove(&channel_index);
    }

    /// Evaluate all curves in `config` once for the current tick (`now_sec`).
    pub fn evaluate_all_curves(
        &mut self,
        curves: &[FanCurveDef],
        snap: &TelemetrySnapshot,
        now_sec: f64,
    ) -> HashMap<String, f32> {
        let mut graph_outputs: HashMap<String, f32> = HashMap::new();
        for c in curves {
            if let FanCurveDef::Graph(g) = c {
                if let Some(raw_temp) = g.temp_source.read_from(snap) {
                    let min_t = g
                        .points
                        .iter()
                        .map(|p| p.temp_c)
                        .min_by(|a, b| a.total_cmp(b));
                    let max_t = g
                        .points
                        .iter()
                        .map(|p| p.temp_c)
                        .max_by(|a, b| a.total_cmp(b));
                    let state = self.hysteresis_states.entry(g.name.clone()).or_default();
                    let eff_temp = state.update(raw_temp, &g.hysteresis, min_t, max_t, now_sec);
                    let pct = interpolate_curve_points(&g.points, eff_temp);
                    graph_outputs.insert(g.name.clone(), pct);
                }
            }
        }

        let curve_map: HashMap<&str, &FanCurveDef> =
            curves.iter().map(|c| (c.name(), c)).collect();
        let mut results = graph_outputs.clone();
        for c in curves {
            if let FanCurveDef::Mix(m) = c {
                if let Some(val) = Self::eval_mix_recursive(m, &curve_map, &graph_outputs, 0) {
                    results.insert(m.name.clone(), val);
                }
            }
        }
        results
    }

    fn eval_mix_recursive(
        mix: &MixCurveConfig,
        curve_map: &HashMap<&str, &FanCurveDef>,
        graph_outputs: &HashMap<String, f32>,
        depth: usize,
    ) -> Option<f32> {
        if depth > 4 {
            return None;
        }
        let mut vals = Vec::with_capacity(mix.curve_names.len());
        for member_name in &mix.curve_names {
            if let Some(&v) = graph_outputs.get(member_name) {
                vals.push(v);
            } else if let Some(FanCurveDef::Mix(sub)) = curve_map.get(member_name.as_str()) {
                if let Some(v) = Self::eval_mix_recursive(sub, curve_map, graph_outputs, depth + 1) {
                    vals.push(v);
                }
            }
        }
        if vals.is_empty() {
            return None;
        }

        let combined = match mix.mix_function {
            MixFunction::Max => vals.into_iter().reduce(f32::max).unwrap_or(0.0),
            MixFunction::Min => vals.into_iter().reduce(f32::min).unwrap_or(0.0),
            MixFunction::Average => {
                let len = vals.len() as f32;
                vals.into_iter().sum::<f32>() / len
            }
            MixFunction::Sum => vals.into_iter().sum(),
        };
        Some(combined.clamp(0.0, 100.0))
    }

    /// Compute the slewed target percentage for a single enabled channel.
    /// Returns `(raw_target_pct, slewed_applied_pct)`.
    pub fn step_channel(
        &mut self,
        ch: &FanChannelConfig,
        curve_outputs: &HashMap<String, f32>,
        initial_hw_pct: Option<f32>,
        dt_sec: f32,
    ) -> Option<(f32, f32)> {
        let raw_target = if ch.manual_mode {
            ch.manual_percent.clamp(0.0, 100.0)
        } else {
            let name = ch.curve_name.as_deref()?;
            let curve_val = *curve_outputs.get(name)?;
            (curve_val + ch.offset_percent)
                .max(ch.min_percent)
                .clamp(0.0, 100.0)
        };

        let applied = match self.channel_slew.get(&ch.channel_index).copied() {
            None => {
                if let Some(hw) = initial_hw_pct {
                    slew_toward(hw.clamp(0.0, 100.0), raw_target, ch, dt_sec)
                } else {
                    raw_target
                }
            }
            Some(prev) => slew_toward(prev, raw_target, ch, dt_sec),
        };

        self.channel_slew.insert(ch.channel_index, applied);
        Some((raw_target, applied))
    }
}

fn slew_toward(prev: f32, target: f32, ch: &FanChannelConfig, dt_sec: f32) -> f32 {
    let dt = dt_sec.max(0.0);
    if dt <= 0.0 {
        return prev.clamp(0.0, 100.0);
    }
    let next = if target > prev {
        if ch.step_up_per_sec > 0.0 {
            prev + (target - prev).min(ch.step_up_per_sec * dt)
        } else {
            target
        }
    } else if target < prev {
        if ch.step_down_per_sec > 0.0 {
            prev - (prev - target).min(ch.step_down_per_sec * dt)
        } else {
            target
        }
    } else {
        target
    };
    next.clamp(0.0, 100.0)
}

#[derive(Debug, Clone)]
pub struct FanControlImportResult {
    pub channels: Vec<FanChannelConfig>,
    pub curves: Vec<FanCurveDef>,
    pub skipped_controls: Vec<String>,
    pub summary: String,
    pub detected_chip_slug: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFanControlFile {
    fan_control: Option<RawFanControlSection>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFanControlSection {
    #[serde(default)]
    controls: Vec<RawControl>,
    #[serde(default)]
    fan_curves: Vec<RawFanCurve>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawNamedRef {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawIdRef {
    identifier: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawControl {
    #[serde(default)]
    nick_name: String,
    #[serde(default)]
    identifier: String,
    #[serde(default)]
    is_hidden: bool,
    #[serde(default)]
    enable: bool,
    selected_fan_curve: Option<RawNamedRef>,
    #[serde(default)]
    selected_offset: f32,
    #[serde(default)]
    minimum_percent: f32,
    #[serde(default = "default_step")]
    selected_command_step_up: f32,
    #[serde(default = "default_step")]
    selected_command_step_down: f32,
    #[serde(default = "default_manual_pct")]
    manual_control_value: f32,
    #[serde(default)]
    manual_control: bool,
    paired_fan_sensor: Option<RawIdRef>,
    selected_start: Option<f32>,
    selected_stop: Option<f32>,
    #[serde(default)]
    calibration: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawHysteresis {
    #[serde(default = "default_response_sec")]
    response_time_up: f32,
    #[serde(default = "default_response_sec")]
    response_time_down: f32,
    #[serde(default = "default_hyst")]
    hysteresis_value_up: f32,
    #[serde(default = "default_hyst")]
    hysteresis_value_down: f32,
    #[serde(default)]
    ignore_hysteresis_at_limits: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawFanCurve {
    #[serde(default)]
    name: String,
    selected_temp_source: Option<RawIdRef>,
    #[serde(default)]
    points: Vec<String>,
    hysteresis_config: Option<RawHysteresis>,
    #[serde(default)]
    selected_fan_curves: Vec<RawNamedRef>,
    selected_mix_function: Option<i32>,
}

/// Map FanControl temperature source identifiers to CPUID `FanTempSource` channels.
fn map_fancontrol_temp_source(identifier: &str) -> FanTempSource {
    let lower = identifier.to_ascii_lowercase();
    if lower.contains("hotspot") || lower.contains("junction") {
        FanTempSource::GpuHotspot
    } else if lower.contains("adlx") || lower.contains("nvapi") || lower.contains("gpu") {
        FanTempSource::GpuTemp
    } else if lower.contains("vrm") {
        FanTempSource::VrmTemp
    } else if lower.contains("dimm") || lower.contains("ddr") || lower.contains("ram") || lower.contains("memory") {
        FanTempSource::RamTemp
    } else if lower.contains("nvme") || lower.contains("hdd") || lower.contains("ssd") || lower.contains("storage") {
        FanTempSource::DiskTemp
    } else {
        FanTempSource::CpuTemp
    }
}

/// Import FanControl `userConfig.json` (v200+) into Nuvoton NCT6799D channels and curves.
pub fn import_fancontrol_config(path: &Path) -> Result<FanControlImportResult, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Không đọc được file '{}': {e}", path.display()))?;
    import_fancontrol_json_str(&raw)
}

fn parse_calibration_points(raw: &[serde_json::Value]) -> Vec<CalibrationPoint> {
    let mut pts = Vec::new();
    for item in raw {
        if let Some(arr) = item.as_array() {
            if arr.len() >= 2 {
                if let (Some(pwm), Some(rpm)) = (arr[0].as_f64(), arr[1].as_f64()) {
                    if pwm.is_finite() && rpm.is_finite() {
                        pts.push(CalibrationPoint {
                            pwm_percent: (pwm as f32).clamp(0.0, 100.0),
                            rpm: (rpm as f32).max(0.0),
                        });
                    }
                }
            }
        }
    }
    pts
}

fn infer_verification_from_calibration(
    points: &[CalibrationPoint],
) -> (ControlVerificationStatus, Option<f32>, Option<f32>) {
    if points.is_empty() {
        return (ControlVerificationStatus::Unknown, None, None);
    }
    let mut min_rpm = f32::INFINITY;
    let mut max_rpm = f32::NEG_INFINITY;
    for pt in points {
        if pt.rpm < min_rpm {
            min_rpm = pt.rpm;
        }
        if pt.rpm > max_rpm {
            max_rpm = pt.rpm;
        }
    }
    let status = if max_rpm < 50.0 {
        ControlVerificationStatus::NotDetected
    } else {
        let diff = max_rpm - min_rpm;
        if diff >= 120.0 && (diff / max_rpm.max(1.0)) >= 0.08 {
            ControlVerificationStatus::Controllable
        } else {
            ControlVerificationStatus::Unresponsive
        }
    };
    (status, Some(min_rpm), Some(max_rpm))
}

pub fn import_fancontrol_json_str(raw: &str) -> Result<FanControlImportResult, String> {
    let clean = raw.trim_start_matches('\u{feff}');
    let parsed: RawFanControlFile =
        serde_json::from_str(clean).map_err(|e| format!("JSON FanControl không hợp lệ: {e}"))?;
    let fc = parsed
        .fan_control
        .ok_or_else(|| "File JSON không chứa khóa 'FanControl'".to_string())?;

    let lpc_re = Regex::new(r"(?i)^/lpc/(nct67\w+|it8\w+)/control/(\d+)$").expect("valid regex");
    let mut channel_map: HashMap<usize, FanChannelConfig> = HashMap::new();
    let mut skipped_controls = Vec::new();
    let mut imported_lpc_count = 0usize;
    let mut max_idx = 0usize;
    let mut detected_chip_slug: Option<String> = None;

    for ctrl in fc.controls {
        if let Some(caps) = lpc_re.captures(ctrl.identifier.trim()) {
            let slug = caps[1].to_ascii_lowercase();
            let idx: usize = caps[2]
                .parse()
                .map_err(|_| format!("Kênh không hợp lệ: {}", ctrl.identifier))?;
            if detected_chip_slug.is_none() {
                detected_chip_slug = Some(slug);
            }
            imported_lpc_count += 1;
            max_idx = max_idx.max(idx);

            let calibration_points = parse_calibration_points(&ctrl.calibration);
            let (verification_status, detected_min_rpm, detected_max_rpm) =
                infer_verification_from_calibration(&calibration_points);
            let paired_sensor_id = ctrl
                .paired_fan_sensor
                .map(|s| s.identifier)
                .filter(|s| !s.trim().is_empty());
            let start_percent = ctrl
                .selected_start
                .filter(|&v| v.is_finite() && v > 0.0);
            let stop_percent = ctrl
                .selected_stop
                .filter(|&v| v.is_finite() && v > 0.0);

            channel_map.insert(
                idx,
                FanChannelConfig {
                    channel_index: idx,
                    nickname: if ctrl.nick_name.trim().is_empty() {
                        format!("Fan #{}", idx + 1)
                    } else {
                        ctrl.nick_name
                    },
                    enabled: ctrl.enable,
                    hidden: ctrl.is_hidden,
                    manual_mode: ctrl.manual_control,
                    manual_percent: ctrl.manual_control_value.clamp(0.0, 100.0),
                    curve_name: ctrl.selected_fan_curve.map(|c| c.name),
                    offset_percent: ctrl.selected_offset,
                    min_percent: ctrl.minimum_percent.clamp(0.0, 100.0),
                    step_up_per_sec: ctrl.selected_command_step_up.max(0.0),
                    step_down_per_sec: ctrl.selected_command_step_down.max(0.0),
                    paired_sensor_id,
                    verification_status,
                    detected_min_rpm,
                    detected_max_rpm,
                    start_percent,
                    stop_percent,
                    calibration_points,
                },
            );
            continue;
        }
        let label = if ctrl.nick_name.trim().is_empty() {
            ctrl.identifier.clone()
        } else {
            format!("{} ({})", ctrl.nick_name, ctrl.identifier)
        };
        skipped_controls.push(label);
    }

    if imported_lpc_count == 0 {
        return Err("File FanControl không chứa kênh điều khiển SuperIO hợp lệ nào".to_string());
    }

    let channel_count = max_idx + 1;
    let mut channels = Vec::with_capacity(channel_count);
    for idx in 0..channel_count {
        channels.push(
            channel_map
                .remove(&idx)
                .unwrap_or_else(|| FanChannelConfig::default_for_index(idx)),
        );
    }

    let mut curves = Vec::new();
    for c in fc.fan_curves {
        if c.selected_mix_function.is_some() || !c.selected_fan_curves.is_empty() {
            let mix_fn = match c.selected_mix_function.unwrap_or(0) {
                1 => MixFunction::Min,
                2 => MixFunction::Average,
                3 => MixFunction::Sum,
                _ => MixFunction::Max,
            };
            curves.push(FanCurveDef::Mix(MixCurveConfig {
                name: c.name,
                mix_function: mix_fn,
                curve_names: c.selected_fan_curves.into_iter().map(|r| r.name).collect(),
            }));
        } else {
            let mut pts = Vec::new();
            for p_str in &c.points {
                if let Some((t_str, pct_str)) = p_str.split_once(',') {
                    if let (Ok(temp_c), Ok(percent)) =
                        (t_str.trim().parse::<f32>(), pct_str.trim().parse::<f32>())
                    {
                        pts.push(CurvePoint {
                            temp_c,
                            percent: percent.clamp(0.0, 100.0),
                        });
                    }
                }
            }
            pts.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
            let hyst = c
                .hysteresis_config
                .map(|h| HysteresisConfig {
                    hysteresis_up: h.hysteresis_value_up,
                    hysteresis_down: h.hysteresis_value_down,
                    response_time_up_sec: h.response_time_up,
                    response_time_down_sec: h.response_time_down,
                    ignore_hysteresis_at_limits: h.ignore_hysteresis_at_limits,
                })
                .unwrap_or_default();
            let temp_source = c
                .selected_temp_source
                .as_ref()
                .map(|s| map_fancontrol_temp_source(&s.identifier))
                .unwrap_or(FanTempSource::CpuTemp);
            curves.push(FanCurveDef::Graph(GraphCurveConfig {
                name: c.name,
                temp_source,
                points: pts,
                hysteresis: hyst,
            }));
        }
    }

    let enabled_count = channels.iter().filter(|c| c.enabled).count();
    let chip_label = detected_chip_slug
        .as_deref()
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "SuperIO".to_string());
    let summary = format!(
        "Đã import {imported_lpc_count} kênh {chip_label} ({enabled_count} bật) & {} đường cong; bỏ qua {} kênh ngoài SuperIO",
        curves.len(),
        skipped_controls.len()
    );

    Ok(FanControlImportResult {
        channels,
        curves,
        skipped_controls,
        summary,
        detected_chip_slug,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_snap(cpu_temp: f32, gpu_temp: f32) -> TelemetrySnapshot {
        TelemetrySnapshot {
            cpuid_ok: true,
            cpu_temp,
            gpu_temp,
            ..Default::default()
        }
    }

    #[test]
    fn interpolate_piecewise_linear_and_clamping() {
        let pts = vec![
            CurvePoint { temp_c: 70.0, percent: 100.0 },
            CurvePoint { temp_c: 40.0, percent: 20.0 },
            CurvePoint { temp_c: 55.0, percent: 60.0 },
        ];
        assert!((interpolate_curve_points(&pts, 30.0) - 20.0).abs() < 0.01);
        assert!((interpolate_curve_points(&pts, 40.0) - 20.0).abs() < 0.01);
        assert!((interpolate_curve_points(&pts, 47.5) - 40.0).abs() < 0.01);
        assert!((interpolate_curve_points(&pts, 62.5) - 80.0).abs() < 0.01);
        assert!((interpolate_curve_points(&pts, 90.0) - 100.0).abs() < 0.01);
    }

    #[test]
    fn hysteresis_and_response_time_up_down() {
        let mut engine = FanCurveEngine::new();
        let curves = vec![FanCurveDef::Graph(GraphCurveConfig {
            name: "CPU".to_string(),
            temp_source: FanTempSource::CpuTemp,
            points: vec![
                CurvePoint { temp_c: 40.0, percent: 20.0 },
                CurvePoint { temp_c: 80.0, percent: 100.0 },
            ],
            hysteresis: HysteresisConfig {
                hysteresis_up: 3.0,
                hysteresis_down: 4.0,
                response_time_up_sec: 5.0,
                response_time_down_sec: 6.0,
                ignore_hysteresis_at_limits: false,
            },
        })];

        // t=0: initializes effective temp at 50°C -> 40%
        let r0 = engine.evaluate_all_curves(&curves, &mk_snap(50.0, 40.0), 0.0);
        assert!((r0["CPU"] - 40.0).abs() < 0.01);

        // t=1: +2°C (< hysteresis_up 3°C) -> holds at 40%
        let r1 = engine.evaluate_all_curves(&curves, &mk_snap(52.0, 40.0), 1.0);
        assert!((r1["CPU"] - 40.0).abs() < 0.01);

        // t=2: jumps to 60°C (>= hysteresis_up) -> starts 5s timer, still 40%
        let r2 = engine.evaluate_all_curves(&curves, &mk_snap(60.0, 40.0), 2.0);
        assert!((r2["CPU"] - 40.0).abs() < 0.01);

        // t=6.5 (< 2 + 5 = 7.0) -> still 40%
        let r3 = engine.evaluate_all_curves(&curves, &mk_snap(60.0, 40.0), 6.5);
        assert!((r3["CPU"] - 40.0).abs() < 0.01);

        // t=7.0 (>= 5s elapsed) -> updates eff to 60°C -> 60%
        let r4 = engine.evaluate_all_curves(&curves, &mk_snap(60.0, 40.0), 7.0);
        assert!((r4["CPU"] - 60.0).abs() < 0.01);

        // t=8.0: drops to 50°C (>= hysteresis_down 4°C) -> starts 6s down timer, holds 60%
        let r5 = engine.evaluate_all_curves(&curves, &mk_snap(50.0, 40.0), 8.0);
        assert!((r5["CPU"] - 60.0).abs() < 0.01);

        // t=14.0 (>= 8 + 6) -> drops to 50°C -> 40%
        let r6 = engine.evaluate_all_curves(&curves, &mk_snap(50.0, 40.0), 14.0);
        assert!((r6["CPU"] - 40.0).abs() < 0.01);
    }

    #[test]
    fn mix_curve_max_min_avg_and_cycle_guard() {
        let mut engine = FanCurveEngine::new();
        let curves = vec![
            FanCurveDef::Graph(GraphCurveConfig {
                name: "A".to_string(),
                temp_source: FanTempSource::CpuTemp,
                points: vec![CurvePoint { temp_c: 40.0, percent: 30.0 }],
                hysteresis: HysteresisConfig::default(),
            }),
            FanCurveDef::Graph(GraphCurveConfig {
                name: "B".to_string(),
                temp_source: FanTempSource::GpuTemp,
                points: vec![CurvePoint { temp_c: 40.0, percent: 70.0 }],
                hysteresis: HysteresisConfig::default(),
            }),
            FanCurveDef::Mix(MixCurveConfig {
                name: "MaxAB".to_string(),
                mix_function: MixFunction::Max,
                curve_names: vec!["A".into(), "B".into()],
            }),
            FanCurveDef::Mix(MixCurveConfig {
                name: "MinAB".to_string(),
                mix_function: MixFunction::Min,
                curve_names: vec!["A".into(), "B".into()],
            }),
            FanCurveDef::Mix(MixCurveConfig {
                name: "AvgAB".to_string(),
                mix_function: MixFunction::Average,
                curve_names: vec!["A".into(), "B".into()],
            }),
            FanCurveDef::Mix(MixCurveConfig {
                name: "Cycle1".to_string(),
                mix_function: MixFunction::Max,
                curve_names: vec!["Cycle2".into()],
            }),
            FanCurveDef::Mix(MixCurveConfig {
                name: "Cycle2".to_string(),
                mix_function: MixFunction::Max,
                curve_names: vec!["Cycle1".into()],
            }),
        ];

        let out = engine.evaluate_all_curves(&curves, &mk_snap(50.0, 50.0), 0.0);
        assert!((out["MaxAB"] - 70.0).abs() < 0.01);
        assert!((out["MinAB"] - 30.0).abs() < 0.01);
        assert!((out["AvgAB"] - 50.0).abs() < 0.01);
        assert!(!out.contains_key("Cycle1"));
    }

    #[test]
    fn channel_slew_rate_limiter_step_up_and_down() {
        let mut engine = FanCurveEngine::new();
        let ch = FanChannelConfig {
            channel_index: 0,
            nickname: "Top".into(),
            enabled: true,
            hidden: false,
            manual_mode: false,
            manual_percent: 50.0,
            curve_name: Some("GPU".into()),
            offset_percent: 0.0,
            min_percent: 20.0,
            step_up_per_sec: 8.0,
            step_down_per_sec: 5.0,
            paired_sensor_id: None,
            verification_status: ControlVerificationStatus::Unknown,
            detected_min_rpm: None,
            detected_max_rpm: None,
            start_percent: None,
            stop_percent: None,
            calibration_points: Vec::new(),
        };

        let mut curves = HashMap::new();
        curves.insert("GPU".to_string(), 80.0);
        // Seed from current hardware PWM = 40%, dt = 1s -> rises by at most 8% to 48%
        let (target1, applied1) = engine.step_channel(&ch, &curves, Some(40.0), 1.0).unwrap();
        assert!((target1 - 80.0).abs() < 0.01);
        assert!((applied1 - 48.0).abs() < 0.01);

        // Target drops to 10% (clamped to min_percent = 20%), dt = 2s -> falls by 10% from 48% to 38%
        curves.insert("GPU".to_string(), 10.0);
        let (target2, applied2) = engine.step_channel(&ch, &curves, None, 2.0).unwrap();
        assert!((target2 - 20.0).abs() < 0.01);
        assert!((applied2 - 38.0).abs() < 0.01);
    }

    #[test]
    fn import_real_user_config_json() {
        let legacy_path = Path::new(r"D:\legacy\userConfig.json");
        if !legacy_path.is_file() {
            println!("Bỏ qua import_real_user_config_json vì không có D:\\legacy\\userConfig.json");
            return;
        }
        let res = import_fancontrol_config(legacy_path).expect("import D:\\legacy\\userConfig.json");
        assert_eq!(res.detected_chip_slug.as_deref(), Some("nct6799d"));
        assert_eq!(res.channels.len(), 7);
        assert_eq!(res.channels[0].nickname, "Top exhaused");
        assert!(res.channels[0].enabled);
        assert_eq!(res.channels[0].curve_name.as_deref(), Some("GPU"));
        assert_eq!(res.channels[0].step_up_per_sec, 8.0);
        assert_eq!(res.channels[0].step_down_per_sec, 8.0);
        assert_eq!(
            res.channels[0].paired_sensor_id.as_deref(),
            Some("/lpc/nct6799d/fan/0")
        );
        assert!(!res.channels[0].calibration_points.is_empty());
        assert_eq!(
            res.channels[0].verification_status,
            ControlVerificationStatus::Controllable
        );

        assert_eq!(res.channels[1].nickname, "AIO");
        assert!(res.channels[1].enabled);
        assert_eq!(res.channels[1].curve_name.as_deref(), Some("CPU GPU"));

        assert_eq!(res.channels[2].nickname, "Bottom Intake");
        assert!(res.channels[2].enabled);
        assert_eq!(res.channels[2].curve_name.as_deref(), Some("GPU"));

        assert_eq!(res.channels[3].nickname, "Intake");
        assert!(res.channels[3].hidden);
        assert!(res.channels[3].enabled);
        assert!(res.channels[3].manual_mode);
        assert!((res.channels[3].manual_percent - 0.0).abs() < 0.01);
        assert_eq!(
            res.channels[3].paired_sensor_id.as_deref(),
            Some("/lpc/nct6799d/fan/3")
        );
        assert!(!res.channels[3].calibration_points.is_empty());
        assert_eq!(
            res.channels[3].verification_status,
            ControlVerificationStatus::NotDetected
        );

        assert_eq!(res.channels[5].nickname, "Bottom intake fans");
        assert!(res.channels[5].hidden);
        assert!(res.channels[5].manual_mode);
        assert!((res.channels[5].manual_percent - 100.0).abs() < 0.01);

        assert_eq!(res.channels[6].nickname, "CPU_Pump");
        assert!(!res.channels[6].enabled);
        assert_eq!(
            res.channels[6].paired_sensor_id.as_deref(),
            Some("/lpc/nct6799d/fan/6")
        );
        assert!(!res.channels[6].calibration_points.is_empty());
        assert_eq!(
            res.channels[6].verification_status,
            ControlVerificationStatus::Unresponsive
        );

        assert_eq!(res.curves.len(), 3);
        match &res.curves[0] {
            FanCurveDef::Graph(g) => {
                assert_eq!(g.name, "CPU");
                assert_eq!(g.temp_source, FanTempSource::CpuTemp);
                assert_eq!(g.points.len(), 6);
            }
            _ => panic!("expected Graph curve CPU"),
        }
        match &res.curves[1] {
            FanCurveDef::Graph(g) => {
                assert_eq!(g.name, "GPU");
                assert_eq!(g.temp_source, FanTempSource::GpuTemp);
                assert_eq!(g.points.len(), 4);
            }
            _ => panic!("expected Graph curve GPU"),
        }
        match &res.curves[2] {
            FanCurveDef::Mix(m) => {
                assert_eq!(m.name, "CPU GPU");
                assert_eq!(m.mix_function, MixFunction::Max);
                assert_eq!(m.curve_names, vec!["GPU", "CPU"]);
            }
            _ => panic!("expected Mix curve CPU GPU"),
        }
        assert!(
            res.skipped_controls
                .iter()
                .any(|s| s.contains("AMD Radeon RX 9070 XT")),
            "expected GPU control in skipped_controls, got: {:?}",
            res.skipped_controls
        );
    }

    #[test]
    fn legacy_fan_config_deserializes_with_defaults() {
        let legacy_json = r#"{
            "enabled": true,
            "channels": [
                {
                    "channel_index": 0,
                    "nickname": "Legacy Fan",
                    "enabled": true,
                    "curve_name": "CPU"
                }
            ]
        }"#;
        let mut cfg: FanControlConfig =
            serde_json::from_str(legacy_json).expect("deserialize legacy FanControlConfig");
        assert!(cfg.enabled);
        assert!(cfg.restore_bios_on_sensor_loss);
        assert_eq!(cfg.channels.len(), 1);
        let ch = &cfg.channels[0];
        assert_eq!(ch.nickname, "Legacy Fan");
        assert_eq!(ch.paired_sensor_id, None);
        assert_eq!(ch.verification_status, ControlVerificationStatus::Unknown);
        assert_eq!(ch.detected_min_rpm, None);
        assert_eq!(ch.detected_max_rpm, None);
        assert_eq!(ch.start_percent, None);
        assert_eq!(ch.stop_percent, None);
        assert!(ch.calibration_points.is_empty());

        cfg.sync_channel_count(3);
        assert_eq!(cfg.channels.len(), 3);
        assert_eq!(cfg.channels[0].nickname, "Legacy Fan");
        assert_eq!(cfg.channels[1].channel_index, 1);
        assert_eq!(cfg.channels[2].channel_index, 2);
    }
}
