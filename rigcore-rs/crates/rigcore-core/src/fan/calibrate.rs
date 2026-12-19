use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::curve::{CalibrationPoint, ControlVerificationStatus, FanChannelConfig};
use super::superio::{superio_fan_sensor_id, DiscoveredFanSensor, FanSensorSource, SuperIoFanController};

const DEEP_SWEEP_LEVELS: [f32; 8] = [100.0, 80.0, 60.0, 40.0, 30.0, 20.0, 10.0, 0.0];
const RAMP_UP_LEVELS: [f32; 10] = [5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationRequest {
    QuickScanAndPair,
    DeepCurveAll,
    DeepCurveChannel(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct CalibrationTimings {
    pub prepare_ms: u64,
    pub high_ms: u64,
    pub low_ms: u64,
    pub restore_ms: u64,
    pub deep_step_ms: u64,
    pub thermal_limit_c: f32,
}

impl Default for CalibrationTimings {
    fn default() -> Self {
        Self {
            prepare_ms: 1000,
            high_ms: 3000,
            low_ms: 3500,
            restore_ms: 500,
            deep_step_ms: 2500,
            thermal_limit_c: 85.0,
        }
    }
}

impl CalibrationTimings {
    pub fn fast_for_test() -> Self {
        Self {
            prepare_ms: 0,
            high_ms: 0,
            low_ms: 0,
            restore_ms: 0,
            deep_step_ms: 0,
            thermal_limit_c: 85.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CalibrationProgress {
    pub active: bool,
    pub mode_label: String,
    pub current_channel: usize,
    pub total_channels: usize,
    pub step_description: String,
    pub progress: f32,
    pub cpu_temp_c: Option<f32>,
    pub last_summary: Option<String>,
    pub aborted_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CalibrationChannelResult {
    pub channel_index: usize,
    pub verification_status: ControlVerificationStatus,
    pub paired_sensor_id: Option<String>,
    pub detected_min_rpm: Option<f32>,
    pub detected_max_rpm: Option<f32>,
    pub start_percent: Option<f32>,
    pub stop_percent: Option<f32>,
    pub calibration_points: Vec<CalibrationPoint>,
}

#[derive(Debug, Clone)]
pub struct CalibrationOutcome {
    pub request: CalibrationRequest,
    pub chip_name: String,
    pub chip_slug: String,
    pub control_count: usize,
    pub channel_results: Vec<CalibrationChannelResult>,
    pub summary: String,
}

#[derive(Debug, Clone)]
enum Phase {
    Idle,
    Preparing {
        started: Instant,
        baseline_samples: HashMap<String, Vec<f32>>,
    },
    QuickStepHigh {
        channel: usize,
        started: Instant,
        samples: HashMap<String, Vec<f32>>,
    },
    QuickStepLow {
        channel: usize,
        started: Instant,
        samples: HashMap<String, Vec<f32>>,
    },
    QuickRestoreChannel {
        channel: usize,
        started: Instant,
    },
    DeepSweepDown {
        queue_idx: usize,
        level_idx: usize,
        started: Instant,
        samples: Vec<f32>,
        collected_points: Vec<CalibrationPoint>,
    },
    DeepRampUp {
        queue_idx: usize,
        level_idx: usize,
        started: Instant,
        samples: Vec<f32>,
        collected_points: Vec<CalibrationPoint>,
        stop_percent: Option<f32>,
    },
}

#[derive(Debug, Clone)]
struct DeepSweepTarget {
    channel_index: usize,
    paired_sensor_id: String,
    initial_status: ControlVerificationStatus,
}

pub struct FanCalibrationEngine {
    timings: CalibrationTimings,
    progress: CalibrationProgress,
    phase: Phase,
    request: Option<CalibrationRequest>,
    chip_name: String,
    chip_slug: String,
    control_count: usize,
    baseline_rpm: HashMap<String, f32>,
    quick_high_rpm: Vec<HashMap<String, f32>>,
    quick_low_rpm: Vec<HashMap<String, f32>>,
    channel_results: HashMap<usize, CalibrationChannelResult>,
    deep_queue: Vec<DeepSweepTarget>,
    ran_quick_scan: bool,
}

impl Default for FanCalibrationEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FanCalibrationEngine {
    pub fn new() -> Self {
        Self::with_timings(CalibrationTimings::default())
    }

    pub fn with_timings(timings: CalibrationTimings) -> Self {
        Self {
            timings,
            progress: CalibrationProgress::default(),
            phase: Phase::Idle,
            request: None,
            chip_name: String::new(),
            chip_slug: String::new(),
            control_count: 0,
            baseline_rpm: HashMap::new(),
            quick_high_rpm: Vec::new(),
            quick_low_rpm: Vec::new(),
            channel_results: HashMap::new(),
            deep_queue: Vec::new(),
            ran_quick_scan: false,
        }
    }

    pub fn is_active(&self) -> bool {
        self.progress.active
    }

    pub fn progress(&self) -> CalibrationProgress {
        self.progress.clone()
    }

    pub fn start(
        &mut self,
        req: CalibrationRequest,
        drv: &mut dyn SuperIoFanController,
        existing_channels: &[FanChannelConfig],
        now: Instant,
    ) {
        let control_count = drv.control_count();
        self.request = Some(req);
        self.chip_name = drv.chip_name().to_string();
        self.chip_slug = drv.chip_slug().to_string();
        self.control_count = control_count;
        self.baseline_rpm.clear();
        self.quick_high_rpm = vec![HashMap::new(); control_count];
        self.quick_low_rpm = vec![HashMap::new(); control_count];
        self.channel_results.clear();
        self.deep_queue.clear();
        self.ran_quick_scan = false;

        for idx in 0..control_count {
            if let Some(ch) = existing_channels.iter().find(|c| c.channel_index == idx) {
                self.channel_results.insert(
                    idx,
                    CalibrationChannelResult {
                        channel_index: idx,
                        verification_status: ch.verification_status,
                        paired_sensor_id: ch.paired_sensor_id.clone(),
                        detected_min_rpm: ch.detected_min_rpm,
                        detected_max_rpm: ch.detected_max_rpm,
                        start_percent: ch.start_percent,
                        stop_percent: ch.stop_percent,
                        calibration_points: ch.calibration_points.clone(),
                    },
                );
            }
        }

        let mode_label = match req {
            CalibrationRequest::QuickScanAndPair => "Quét nhanh & Ghép cặp".to_string(),
            CalibrationRequest::DeepCurveAll => "Đo đường cong tất cả kênh".to_string(),
            CalibrationRequest::DeepCurveChannel(ch) => {
                format!("Đo đường cong kênh #{}", ch + 1)
            }
        };

        self.progress = CalibrationProgress {
            active: true,
            mode_label,
            current_channel: 0,
            total_channels: control_count,
            step_description: "Đang chuẩn bị & trả quạt về BIOS Auto...".to_string(),
            progress: 0.0,
            cpu_temp_c: None,
            last_summary: None,
            aborted_reason: None,
        };

        if control_count == 0 {
            self.cancel(Some(drv), "Phần cứng không có kênh điều khiển PWM nào");
            return;
        }

        match req {
            CalibrationRequest::QuickScanAndPair => {
                self.begin_preparing(drv, now);
            }
            CalibrationRequest::DeepCurveAll => {
                let targets: Vec<DeepSweepTarget> = (0..control_count)
                    .filter_map(|idx| {
                        let ch = existing_channels.iter().find(|c| c.channel_index == idx)?;
                        if ch.verification_status == ControlVerificationStatus::Controllable {
                            let sensor_id = ch.paired_sensor_id.as_ref()?.clone();
                            Some(DeepSweepTarget {
                                channel_index: idx,
                                paired_sensor_id: sensor_id,
                                initial_status: ch.verification_status,
                            })
                        } else {
                            None
                        }
                    })
                    .collect();

                if targets.is_empty() {
                    self.begin_preparing(drv, now);
                } else {
                    self.deep_queue = targets;
                    self.progress.total_channels = self.deep_queue.len();
                    self.begin_deep_sweep_channel(drv, 0, now);
                }
            }
            CalibrationRequest::DeepCurveChannel(target_ch) => {
                if target_ch >= control_count {
                    self.cancel(
                        Some(drv),
                        format!("Kênh #{} vượt quá số kênh phần cứng ({})", target_ch + 1, control_count),
                    );
                    return;
                }
                let existing = existing_channels.iter().find(|c| c.channel_index == target_ch);
                let sensor_id = existing
                    .and_then(|c| c.paired_sensor_id.clone())
                    .unwrap_or_else(|| superio_fan_sensor_id(&self.chip_slug, target_ch));
                let initial_status = existing
                    .map(|c| c.verification_status)
                    .unwrap_or(ControlVerificationStatus::Unknown);

                self.deep_queue = vec![DeepSweepTarget {
                    channel_index: target_ch,
                    paired_sensor_id: sensor_id,
                    initial_status,
                }];
                self.progress.total_channels = 1;
                self.begin_deep_sweep_channel(drv, 0, now);
            }
        }
    }

    pub fn cancel(
        &mut self,
        drv: Option<&mut dyn SuperIoFanController>,
        reason: impl Into<String>,
    ) {
        if let Some(d) = drv {
            d.restore_all_bios();
        }
        let reason_str = reason.into();
        self.phase = Phase::Idle;
        self.request = None;
        self.deep_queue.clear();
        self.progress.active = false;
        self.progress.aborted_reason = Some(reason_str.clone());
        self.progress.step_description = reason_str;
    }

    pub fn step(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        all_sensors: &[DiscoveredFanSensor],
        cpu_temp: f32,
        cpuid_ok: bool,
        now: Instant,
    ) -> Option<CalibrationOutcome> {
        if !self.progress.active {
            return None;
        }

        // Thermal failsafe check at the start of every tick.
        if cpuid_ok && cpu_temp >= self.timings.thermal_limit_c {
            let reason = format!(
                "Tự động hủy Calibrate do nhiệt độ CPU đạt {:.1}°C (≥ {:.0}°C) — đã trả toàn bộ quạt về BIOS Auto",
                cpu_temp, self.timings.thermal_limit_c
            );
            self.progress.cpu_temp_c = Some(cpu_temp);
            self.cancel(Some(drv), reason);
            return None;
        }
        self.progress.cpu_temp_c = cpuid_ok.then_some(cpu_temp);

        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        match phase {
            Phase::Idle => {
                self.progress.active = false;
                None
            }
            Phase::Preparing {
                started,
                mut baseline_samples,
            } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.prepare_ms);
                if elapsed >= target / 2 {
                    collect_all_sensor_samples(&mut baseline_samples, all_sensors);
                }
                if elapsed >= target {
                    if baseline_samples.is_empty() {
                        collect_all_sensor_samples(&mut baseline_samples, all_sensors);
                    }
                    self.baseline_rpm = average_sensor_samples(&baseline_samples);
                    self.ran_quick_scan = true;
                    self.begin_quick_high(drv, 0, now);
                } else {
                    self.phase = Phase::Preparing {
                        started,
                        baseline_samples,
                    };
                }
                None
            }
            Phase::QuickStepHigh {
                channel,
                started,
                mut samples,
            } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.high_ms);
                if elapsed >= target / 2 {
                    collect_all_sensor_samples(&mut samples, all_sensors);
                }
                if elapsed >= target {
                    if samples.is_empty() {
                        collect_all_sensor_samples(&mut samples, all_sensors);
                    }
                    if channel < self.quick_high_rpm.len() {
                        self.quick_high_rpm[channel] = average_sensor_samples(&samples);
                    }
                    self.begin_quick_low(drv, channel, now);
                } else {
                    self.phase = Phase::QuickStepHigh {
                        channel,
                        started,
                        samples,
                    };
                }
                None
            }
            Phase::QuickStepLow {
                channel,
                started,
                mut samples,
            } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.low_ms);
                if elapsed >= target / 2 {
                    collect_all_sensor_samples(&mut samples, all_sensors);
                }
                if elapsed >= target {
                    if samples.is_empty() {
                        collect_all_sensor_samples(&mut samples, all_sensors);
                    }
                    if channel < self.quick_low_rpm.len() {
                        self.quick_low_rpm[channel] = average_sensor_samples(&samples);
                    }
                    self.begin_quick_restore(drv, channel, now);
                } else {
                    self.phase = Phase::QuickStepLow {
                        channel,
                        started,
                        samples,
                    };
                }
                None
            }
            Phase::QuickRestoreChannel { channel, started } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.restore_ms);
                if elapsed >= target {
                    let next_ch = channel + 1;
                    if next_ch < self.control_count {
                        self.begin_quick_high(drv, next_ch, now);
                        None
                    } else {
                        self.finalize_quick_scan(drv, all_sensors, now)
                    }
                } else {
                    self.phase = Phase::QuickRestoreChannel { channel, started };
                    None
                }
            }
            Phase::DeepSweepDown {
                queue_idx,
                level_idx,
                started,
                mut samples,
                mut collected_points,
            } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.deep_step_ms);
                let sensor_id = self.deep_queue[queue_idx].paired_sensor_id.clone();

                if elapsed >= target / 2 {
                    if let Some(rpm) = lookup_sensor_rpm(all_sensors, &sensor_id) {
                        samples.push(rpm);
                    }
                }

                if elapsed >= target {
                    if samples.is_empty() {
                        if let Some(rpm) = lookup_sensor_rpm(all_sensors, &sensor_id) {
                            samples.push(rpm);
                        }
                    }
                    let avg_rpm = if samples.is_empty() {
                        0.0
                    } else {
                        samples.iter().sum::<f32>() / samples.len() as f32
                    };
                    let pwm_percent = DEEP_SWEEP_LEVELS[level_idx];
                    collected_points.push(CalibrationPoint {
                        pwm_percent,
                        rpm: avg_rpm,
                    });

                    let next_level = level_idx + 1;
                    if next_level < DEEP_SWEEP_LEVELS.len() {
                        self.begin_deep_down_level(
                            drv,
                            queue_idx,
                            next_level,
                            collected_points,
                            now,
                        );
                        None
                    } else {
                        // Finished downward sweep: find stop_percent (highest % in descending sweep with rpm < 50)
                        let stop_percent = collected_points
                            .iter()
                            .filter(|pt| pt.rpm < 50.0)
                            .map(|pt| pt.pwm_percent)
                            .max_by(|a, b| a.total_cmp(b));

                        let rpm_at_zero = collected_points
                            .iter()
                            .find(|pt| (pt.pwm_percent - 0.0).abs() < f32::EPSILON)
                            .map(|pt| pt.rpm)
                            .unwrap_or(avg_rpm);

                        if rpm_at_zero < 50.0 {
                            self.begin_deep_ramp_up(
                                drv,
                                queue_idx,
                                0,
                                collected_points,
                                stop_percent,
                                now,
                            );
                            None
                        } else {
                            self.finish_deep_channel(
                                drv,
                                queue_idx,
                                collected_points,
                                stop_percent,
                                None,
                                now,
                            )
                        }
                    }
                } else {
                    self.phase = Phase::DeepSweepDown {
                        queue_idx,
                        level_idx,
                        started,
                        samples,
                        collected_points,
                    };
                    None
                }
            }
            Phase::DeepRampUp {
                queue_idx,
                level_idx,
                started,
                mut samples,
                collected_points,
                stop_percent,
            } => {
                let elapsed = now.saturating_duration_since(started);
                let target = Duration::from_millis(self.timings.deep_step_ms);
                let sensor_id = self.deep_queue[queue_idx].paired_sensor_id.clone();

                if elapsed >= target / 2 {
                    if let Some(rpm) = lookup_sensor_rpm(all_sensors, &sensor_id) {
                        samples.push(rpm);
                    }
                }

                if elapsed >= target {
                    if samples.is_empty() {
                        if let Some(rpm) = lookup_sensor_rpm(all_sensors, &sensor_id) {
                            samples.push(rpm);
                        }
                    }
                    let avg_rpm = if samples.is_empty() {
                        0.0
                    } else {
                        samples.iter().sum::<f32>() / samples.len() as f32
                    };
                    let pwm_percent = RAMP_UP_LEVELS[level_idx];
                    if avg_rpm >= 150.0 {
                        self.finish_deep_channel(
                            drv,
                            queue_idx,
                            collected_points,
                            stop_percent,
                            Some(pwm_percent),
                            now,
                        )
                    } else if level_idx + 1 < RAMP_UP_LEVELS.len() {
                        self.begin_deep_ramp_up(
                            drv,
                            queue_idx,
                            level_idx + 1,
                            collected_points,
                            stop_percent,
                            now,
                        );
                        None
                    } else {
                        self.finish_deep_channel(
                            drv,
                            queue_idx,
                            collected_points,
                            stop_percent,
                            None,
                            now,
                        )
                    }
                } else {
                    self.phase = Phase::DeepRampUp {
                        queue_idx,
                        level_idx,
                        started,
                        samples,
                        collected_points,
                        stop_percent,
                    };
                    None
                }
            }
        }
    }

    fn begin_preparing(&mut self, drv: &mut dyn SuperIoFanController, now: Instant) {
        drv.restore_all_bios();
        self.progress.current_channel = 0;
        self.progress.total_channels = self.control_count;
        self.progress.step_description = "Đang chuẩn bị & đọc tốc độ nền BIOS...".to_string();
        self.progress.progress = 0.02;
        self.phase = Phase::Preparing {
            started: now,
            baseline_samples: HashMap::new(),
        };
    }

    fn quick_progress_weight(&self) -> f32 {
        if self.request == Some(CalibrationRequest::DeepCurveAll) {
            0.35
        } else {
            1.0
        }
    }

    fn begin_quick_high(&mut self, drv: &mut dyn SuperIoFanController, channel: usize, now: Instant) {
        if let Err(e) = drv.set_channel_pwm_percent(channel, 100.0, true) {
            self.cancel(Some(drv), format!("Lỗi ghi PWM 100% kênh #{}: {e}", channel + 1));
            return;
        }
        let steps_per_ch = 3.0;
        let total_steps = (self.control_count as f32 * steps_per_ch).max(1.0);
        let done_steps = channel as f32 * steps_per_ch;
        self.progress.current_channel = channel;
        self.progress.total_channels = self.control_count;
        self.progress.step_description = format!(
            "Kênh #{}/{}: Đang chạy thử 100% PWM...",
            channel + 1,
            self.control_count
        );
        self.progress.progress = (done_steps / total_steps) * self.quick_progress_weight();
        self.phase = Phase::QuickStepHigh {
            channel,
            started: now,
            samples: HashMap::new(),
        };
    }

    fn begin_quick_low(&mut self, drv: &mut dyn SuperIoFanController, channel: usize, now: Instant) {
        if let Err(e) = drv.set_channel_pwm_percent(channel, 20.0, true) {
            self.cancel(Some(drv), format!("Lỗi ghi PWM 20% kênh #{}: {e}", channel + 1));
            return;
        }
        let steps_per_ch = 3.0;
        let total_steps = (self.control_count as f32 * steps_per_ch).max(1.0);
        let done_steps = channel as f32 * steps_per_ch + 1.0;
        self.progress.current_channel = channel;
        self.progress.step_description = format!(
            "Kênh #{}/{}: Đang hạ xuống 20% PWM...",
            channel + 1,
            self.control_count
        );
        self.progress.progress = (done_steps / total_steps) * self.quick_progress_weight();
        self.phase = Phase::QuickStepLow {
            channel,
            started: now,
            samples: HashMap::new(),
        };
    }

    fn begin_quick_restore(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        channel: usize,
        now: Instant,
    ) {
        if let Err(e) = drv.restore_channel_bios(channel) {
            self.cancel(
                Some(drv),
                format!("Lỗi trả BIOS Auto kênh #{}: {e}", channel + 1),
            );
            return;
        }
        let steps_per_ch = 3.0;
        let total_steps = (self.control_count as f32 * steps_per_ch).max(1.0);
        let done_steps = channel as f32 * steps_per_ch + 2.0;
        self.progress.current_channel = channel;
        self.progress.step_description = format!(
            "Kênh #{}/{}: Đang trả về BIOS Auto...",
            channel + 1,
            self.control_count
        );
        self.progress.progress = (done_steps / total_steps) * self.quick_progress_weight();
        self.phase = Phase::QuickRestoreChannel {
            channel,
            started: now,
        };
    }

    fn finalize_quick_scan(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        all_sensors: &[DiscoveredFanSensor],
        now: Instant,
    ) -> Option<CalibrationOutcome> {
        let mut superio_ids: HashSet<String> = HashSet::new();
        for s in all_sensors {
            if matches!(s.source, FanSensorSource::SuperIo { .. }) {
                superio_ids.insert(s.id.clone());
            }
        }

        #[derive(Clone)]
        struct Candidate {
            channel: usize,
            sensor_id: String,
            is_superio: bool,
            delta: f32,
            high: f32,
            low: f32,
        }

        let mut candidates = Vec::new();
        for c in 0..self.control_count {
            let high_map = &self.quick_high_rpm[c];
            let low_map = &self.quick_low_rpm[c];
            for (sensor_id, &high) in high_map {
                let Some(&low) = low_map.get(sensor_id) else {
                    continue;
                };
                let delta = high - low;
                if high >= 150.0 && delta >= 120.0 && (delta / high.max(1.0)) >= 0.08 {
                    candidates.push(Candidate {
                        channel: c,
                        sensor_id: sensor_id.clone(),
                        is_superio: superio_ids.contains(sensor_id),
                        delta,
                        high,
                        low,
                    });
                }
            }
        }

        candidates.sort_by(|a, b| {
            b.delta
                .total_cmp(&a.delta)
                .then_with(|| b.is_superio.cmp(&a.is_superio))
                .then_with(|| a.channel.cmp(&b.channel))
                .then_with(|| a.sensor_id.cmp(&b.sensor_id))
        });

        let mut paired_channels: HashMap<usize, Candidate> = HashMap::new();
        let mut claimed_sensors: HashSet<String> = HashSet::new();
        for cand in candidates {
            if paired_channels.contains_key(&cand.channel)
                || claimed_sensors.contains(&cand.sensor_id)
            {
                continue;
            }
            claimed_sensors.insert(cand.sensor_id.clone());
            paired_channels.insert(cand.channel, cand);
        }

        for c in 0..self.control_count {
            let res = if let Some(cand) = paired_channels.get(&c) {
                CalibrationChannelResult {
                    channel_index: c,
                    verification_status: ControlVerificationStatus::Controllable,
                    paired_sensor_id: Some(cand.sensor_id.clone()),
                    detected_min_rpm: Some(cand.low),
                    detected_max_rpm: Some(cand.high),
                    start_percent: None,
                    stop_percent: None,
                    calibration_points: vec![
                        CalibrationPoint {
                            pwm_percent: 20.0,
                            rpm: cand.low,
                        },
                        CalibrationPoint {
                            pwm_percent: 100.0,
                            rpm: cand.high,
                        },
                    ],
                }
            } else {
                let own_sensor_id = superio_fan_sensor_id(&self.chip_slug, c);
                let base_rpm = self.baseline_rpm.get(&own_sensor_id).copied();
                let hi_rpm = self.quick_high_rpm[c].get(&own_sensor_id).copied();
                let lo_rpm = self.quick_low_rpm[c].get(&own_sensor_id).copied();
                let has_signal = hi_rpm.is_some_and(|v| v >= 100.0)
                    || base_rpm.is_some_and(|v| v >= 100.0);

                if !claimed_sensors.contains(&own_sensor_id) && has_signal {
                    claimed_sensors.insert(own_sensor_id.clone());
                    let hi = hi_rpm.or(base_rpm).unwrap_or(0.0);
                    let lo = lo_rpm.or(base_rpm).unwrap_or(hi);
                    CalibrationChannelResult {
                        channel_index: c,
                        verification_status: ControlVerificationStatus::Unresponsive,
                        paired_sensor_id: Some(own_sensor_id),
                        detected_min_rpm: Some(lo.min(hi)),
                        detected_max_rpm: Some(hi.max(lo)),
                        start_percent: None,
                        stop_percent: None,
                        calibration_points: Vec::new(),
                    }
                } else {
                    CalibrationChannelResult {
                        channel_index: c,
                        verification_status: ControlVerificationStatus::NotDetected,
                        paired_sensor_id: None,
                        detected_min_rpm: None,
                        detected_max_rpm: None,
                        start_percent: None,
                        stop_percent: None,
                        calibration_points: Vec::new(),
                    }
                }
            };
            self.channel_results.insert(c, res);
        }

        if self.request == Some(CalibrationRequest::DeepCurveAll) {
            let targets: Vec<DeepSweepTarget> = (0..self.control_count)
                .filter_map(|idx| {
                    let r = self.channel_results.get(&idx)?;
                    if r.verification_status == ControlVerificationStatus::Controllable {
                        Some(DeepSweepTarget {
                            channel_index: idx,
                            paired_sensor_id: r.paired_sensor_id.as_ref()?.clone(),
                            initial_status: ControlVerificationStatus::Controllable,
                        })
                    } else {
                        None
                    }
                })
                .collect();

            if !targets.is_empty() {
                self.deep_queue = targets;
                self.progress.total_channels = self.deep_queue.len();
                self.begin_deep_sweep_channel(drv, 0, now);
                return None;
            }
        }

        let results: Vec<CalibrationChannelResult> = (0..self.control_count)
            .filter_map(|idx| self.channel_results.get(&idx).cloned())
            .collect();
        Some(self.complete_with_results(results))
    }

    fn begin_deep_sweep_channel(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        queue_idx: usize,
        now: Instant,
    ) {
        self.begin_deep_down_level(drv, queue_idx, 0, Vec::new(), now);
    }

    fn deep_progress_base_and_span(&self) -> (f32, f32) {
        if self.ran_quick_scan {
            (0.35, 0.65)
        } else {
            (0.0, 1.0)
        }
    }

    fn begin_deep_down_level(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        queue_idx: usize,
        level_idx: usize,
        collected_points: Vec<CalibrationPoint>,
        now: Instant,
    ) {
        let ch = self.deep_queue[queue_idx].channel_index;
        let pct = DEEP_SWEEP_LEVELS[level_idx];
        if let Err(e) = drv.set_channel_pwm_percent(ch, pct, true) {
            self.cancel(
                Some(drv),
                format!("Lỗi ghi PWM {:.0}% kênh #{}: {e}", pct, ch + 1),
            );
            return;
        }
        let total_q = self.deep_queue.len().max(1) as f32;
        let frac_in_ch = level_idx as f32 / (DEEP_SWEEP_LEVELS.len() as f32 + 2.0);
        let (base, span) = self.deep_progress_base_and_span();
        self.progress.current_channel = ch;
        self.progress.total_channels = self.deep_queue.len();
        self.progress.step_description = format!(
            "Kênh #{} ({}/{}): Đang đo {:.0}% PWM...",
            ch + 1,
            queue_idx + 1,
            self.deep_queue.len(),
            pct
        );
        self.progress.progress = base + span * ((queue_idx as f32 + frac_in_ch) / total_q);
        self.phase = Phase::DeepSweepDown {
            queue_idx,
            level_idx,
            started: now,
            samples: Vec::new(),
            collected_points,
        };
    }

    fn begin_deep_ramp_up(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        queue_idx: usize,
        level_idx: usize,
        collected_points: Vec<CalibrationPoint>,
        stop_percent: Option<f32>,
        now: Instant,
    ) {
        let ch = self.deep_queue[queue_idx].channel_index;
        let pct = RAMP_UP_LEVELS[level_idx];
        if let Err(e) = drv.set_channel_pwm_percent(ch, pct, true) {
            self.cancel(
                Some(drv),
                format!("Lỗi ghi PWM ramp-up {:.0}% kênh #{}: {e}", pct, ch + 1),
            );
            return;
        }
        let total_q = self.deep_queue.len().max(1) as f32;
        let frac_in_ch = (DEEP_SWEEP_LEVELS.len() as f32 + (level_idx as f32 / RAMP_UP_LEVELS.len() as f32) * 2.0)
            / (DEEP_SWEEP_LEVELS.len() as f32 + 2.0);
        let (base, span) = self.deep_progress_base_and_span();
        self.progress.current_channel = ch;
        self.progress.total_channels = self.deep_queue.len();
        self.progress.step_description = format!(
            "Kênh #{} ({}/{}): Đang tìm điểm khởi động {:.0}% PWM...",
            ch + 1,
            queue_idx + 1,
            self.deep_queue.len(),
            pct
        );
        self.progress.progress = base + span * ((queue_idx as f32 + frac_in_ch) / total_q);
        self.phase = Phase::DeepRampUp {
            queue_idx,
            level_idx,
            started: now,
            samples: Vec::new(),
            collected_points,
            stop_percent,
        };
    }

    fn finish_deep_channel(
        &mut self,
        drv: &mut dyn SuperIoFanController,
        queue_idx: usize,
        mut collected_points: Vec<CalibrationPoint>,
        stop_percent: Option<f32>,
        start_percent: Option<f32>,
        now: Instant,
    ) -> Option<CalibrationOutcome> {
        let target = self.deep_queue[queue_idx].clone();
        let ch = target.channel_index;
        if let Err(e) = drv.restore_channel_bios(ch) {
            self.cancel(
                Some(drv),
                format!("Lỗi trả BIOS Auto kênh #{} sau Deep Sweep: {e}", ch + 1),
            );
            return None;
        }

        collected_points.sort_by(|a, b| a.pwm_percent.total_cmp(&b.pwm_percent));
        let min_rpm = collected_points
            .iter()
            .map(|p| p.rpm)
            .min_by(|a, b| a.total_cmp(b));
        let max_rpm = collected_points
            .iter()
            .map(|p| p.rpm)
            .max_by(|a, b| a.total_cmp(b));

        let verification_status = match target.initial_status {
            ControlVerificationStatus::Controllable => ControlVerificationStatus::Controllable,
            _ => match (min_rpm, max_rpm) {
                (Some(lo), Some(hi)) => {
                    let delta = hi - lo;
                    if hi >= 150.0 && delta >= 120.0 && (delta / hi.max(1.0)) >= 0.08 {
                        ControlVerificationStatus::Controllable
                    } else if hi >= 100.0 {
                        ControlVerificationStatus::Unresponsive
                    } else {
                        ControlVerificationStatus::NotDetected
                    }
                }
                _ => ControlVerificationStatus::NotDetected,
            },
        };

        self.channel_results.insert(
            ch,
            CalibrationChannelResult {
                channel_index: ch,
                verification_status,
                paired_sensor_id: Some(target.paired_sensor_id),
                detected_min_rpm: min_rpm,
                detected_max_rpm: max_rpm,
                start_percent,
                stop_percent,
                calibration_points: collected_points,
            },
        );

        let next_q = queue_idx + 1;
        if next_q < self.deep_queue.len() {
            self.begin_deep_sweep_channel(drv, next_q, now);
            None
        } else {
            let results: Vec<CalibrationChannelResult> = if self.ran_quick_scan
                || self.request == Some(CalibrationRequest::DeepCurveAll)
            {
                (0..self.control_count)
                    .filter_map(|idx| self.channel_results.get(&idx).cloned())
                    .collect()
            } else {
                self.deep_queue
                    .iter()
                    .filter_map(|t| self.channel_results.get(&t.channel_index).cloned())
                    .collect()
            };
            Some(self.complete_with_results(results))
        }
    }

    fn complete_with_results(
        &mut self,
        channel_results: Vec<CalibrationChannelResult>,
    ) -> CalibrationOutcome {
        let req = self.request.unwrap_or(CalibrationRequest::QuickScanAndPair);
        let controllable = channel_results
            .iter()
            .filter(|r| r.verification_status == ControlVerificationStatus::Controllable)
            .count();
        let unresponsive = channel_results
            .iter()
            .filter(|r| r.verification_status == ControlVerificationStatus::Unresponsive)
            .count();
        let not_detected = channel_results
            .iter()
            .filter(|r| r.verification_status == ControlVerificationStatus::NotDetected)
            .count();

        let summary = match req {
            CalibrationRequest::QuickScanAndPair => format!(
                "Quét nhanh {} xong: {} kênh nghe lệnh, {} cố định (Pump/DC), {} trống",
                self.chip_name, controllable, unresponsive, not_detected
            ),
            CalibrationRequest::DeepCurveAll => format!(
                "Đo đường cong {} xong: {} kênh có thể điều khiển ({} điểm PWM)",
                self.chip_name,
                controllable,
                DEEP_SWEEP_LEVELS.len()
            ),
            CalibrationRequest::DeepCurveChannel(ch) => {
                if let Some(res) = channel_results.iter().find(|r| r.channel_index == ch) {
                    format!(
                        "Đo đường cong kênh #{} xong ({:.0}–{:.0} RPM, start={:?}%, stop={:?}%)",
                        ch + 1,
                        res.detected_min_rpm.unwrap_or(0.0),
                        res.detected_max_rpm.unwrap_or(0.0),
                        res.start_percent,
                        res.stop_percent
                    )
                } else {
                    format!("Đo đường cong kênh #{} xong", ch + 1)
                }
            }
        };

        self.phase = Phase::Idle;
        self.request = None;
        self.deep_queue.clear();
        self.progress.active = false;
        self.progress.progress = 1.0;
        self.progress.step_description = summary.clone();
        self.progress.last_summary = Some(summary.clone());
        self.progress.aborted_reason = None;

        CalibrationOutcome {
            request: req,
            chip_name: self.chip_name.clone(),
            chip_slug: self.chip_slug.clone(),
            control_count: self.control_count,
            channel_results,
            summary,
        }
    }
}

fn collect_all_sensor_samples(
    dest: &mut HashMap<String, Vec<f32>>,
    all_sensors: &[DiscoveredFanSensor],
) {
    for s in all_sensors {
        if let Some(rpm) = s.rpm {
            if rpm.is_finite() && rpm >= 0.0 {
                dest.entry(s.id.clone()).or_default().push(rpm);
            }
        }
    }
}

fn average_sensor_samples(samples: &HashMap<String, Vec<f32>>) -> HashMap<String, f32> {
    samples
        .iter()
        .filter_map(|(k, vals)| {
            if vals.is_empty() {
                None
            } else {
                Some((k.clone(), vals.iter().sum::<f32>() / vals.len() as f32))
            }
        })
        .collect()
}

fn lookup_sensor_rpm(all_sensors: &[DiscoveredFanSensor], sensor_id: &str) -> Option<f32> {
    all_sensors
        .iter()
        .find(|s| s.id == sensor_id)
        .and_then(|s| s.rpm)
        .filter(|rpm| rpm.is_finite() && *rpm >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fan::superio::{SuperIoHardwareSnapshot, SuperIoVendor};
    use crate::fan::FanError;

    struct MockSuperIoController {
        chip_name: &'static str,
        chip_slug: &'static str,
        control_count: usize,
        tach_count: usize,
        pwm_percent: Vec<f32>,
        controlled: Vec<bool>,
        rpm_fn: Box<dyn Fn(&[f32], &[bool]) -> Vec<Option<f32>> + Send>,
    }

    impl MockSuperIoController {
        fn new(
            control_count: usize,
            tach_count: usize,
            rpm_fn: impl Fn(&[f32], &[bool]) -> Vec<Option<f32>> + Send + 'static,
        ) -> Self {
            Self {
                chip_name: "NCT6799D",
                chip_slug: "nct6799d",
                control_count,
                tach_count,
                pwm_percent: vec![50.0; control_count],
                controlled: vec![false; control_count],
                rpm_fn: Box::new(rpm_fn),
            }
        }
    }

    impl SuperIoFanController for MockSuperIoController {
        fn vendor(&self) -> SuperIoVendor {
            SuperIoVendor::Nuvoton
        }

        fn chip_name(&self) -> &'static str {
            self.chip_name
        }

        fn chip_slug(&self) -> &'static str {
            self.chip_slug
        }

        fn revision(&self) -> u8 {
            0x02
        }

        fn register_port(&self) -> u16 {
            0x002E
        }

        fn hwm_base(&self) -> u16 {
            0x0290
        }

        fn control_count(&self) -> usize {
            self.control_count
        }

        fn tach_count(&self) -> usize {
            self.tach_count
        }

        fn is_channel_controlled(&self, index: usize) -> bool {
            self.controlled.get(index).copied().unwrap_or(false)
        }

        fn controlled_channel_count(&self) -> usize {
            self.controlled.iter().filter(|&&c| c).count()
        }

        fn read_hardware_snapshot(&mut self) -> Result<SuperIoHardwareSnapshot, FanError> {
            let tach_rpm = (self.rpm_fn)(&self.pwm_percent, &self.controlled);
            Ok(SuperIoHardwareSnapshot {
                control_pwm_percent: self.pwm_percent.clone(),
                tach_rpm,
            })
        }

        fn set_channel_pwm_percent(
            &mut self,
            index: usize,
            pct: f32,
            _force: bool,
        ) -> Result<u8, FanError> {
            if index >= self.control_count {
                return Err(FanError::InvalidChannel(index));
            }
            self.controlled[index] = true;
            self.pwm_percent[index] = pct.clamp(0.0, 100.0);
            Ok((self.pwm_percent[index] * 2.55).round() as u8)
        }

        fn restore_channel_bios(&mut self, index: usize) -> Result<bool, FanError> {
            if index >= self.control_count {
                return Err(FanError::InvalidChannel(index));
            }
            let was = self.controlled[index];
            self.controlled[index] = false;
            self.pwm_percent[index] = 50.0;
            Ok(was)
        }

        fn restore_all_bios(&mut self) -> usize {
            let mut restored = 0;
            for i in 0..self.control_count {
                if self.controlled[i] {
                    self.controlled[i] = false;
                    self.pwm_percent[i] = 50.0;
                    restored += 1;
                }
            }
            restored
        }
    }

    fn build_sensors(drv: &mut MockSuperIoController) -> Vec<DiscoveredFanSensor> {
        let snap = drv.read_hardware_snapshot().unwrap();
        (0..drv.tach_count())
            .map(|i| DiscoveredFanSensor {
                id: superio_fan_sensor_id(drv.chip_slug(), i),
                source: FanSensorSource::SuperIo { index: i },
                name: format!("{} Fan #{}", drv.chip_name(), i + 1),
                rpm: snap.tach_rpm.get(i).copied().flatten(),
                paired_control_index: None,
            })
            .collect()
    }

    #[test]
    fn quick_calibrate_pairs_cross_wired_and_classifies_pump_and_empty() {
        // control/0 drives fan/1 (cross-wired: 400..1800 RPM)
        // control/1 drives fan/0 (cross-wired: 500..1600 RPM)
        // control/2 has fixed Pump on fan/2 (2625 RPM regardless of PWM)
        // control/3 is empty on fan/3 (0 RPM)
        let mut drv = MockSuperIoController::new(4, 4, |pwm, _ctrl| {
            let fan0 = 500.0 + (pwm[1] / 100.0) * 1100.0;
            let fan1 = 400.0 + (pwm[0] / 100.0) * 1400.0;
            let fan2 = 2625.0;
            let fan3 = 0.0;
            vec![Some(fan0), Some(fan1), Some(fan2), Some(fan3)]
        });

        let mut engine = FanCalibrationEngine::with_timings(CalibrationTimings::fast_for_test());
        let now = Instant::now();
        engine.start(CalibrationRequest::QuickScanAndPair, &mut drv, &[], now);

        let mut outcome = None;
        for _ in 0..30 {
            let sensors = build_sensors(&mut drv);
            if let Some(res) = engine.step(&mut drv, &sensors, 45.0, true, Instant::now()) {
                outcome = Some(res);
                break;
            }
        }
        let outcome = outcome.expect("QuickScanAndPair should finish");
        assert!(!engine.is_active());
        assert_eq!(drv.controlled_channel_count(), 0);
        assert_eq!(outcome.channel_results.len(), 4);

        let ch0 = &outcome.channel_results[0];
        assert_eq!(ch0.verification_status, ControlVerificationStatus::Controllable);
        assert_eq!(ch0.paired_sensor_id.as_deref(), Some("/lpc/nct6799d/fan/1"));
        assert!((ch0.detected_max_rpm.unwrap() - 1800.0).abs() < 1.0);
        assert!((ch0.detected_min_rpm.unwrap() - 680.0).abs() < 1.0);

        let ch1 = &outcome.channel_results[1];
        assert_eq!(ch1.verification_status, ControlVerificationStatus::Controllable);
        assert_eq!(ch1.paired_sensor_id.as_deref(), Some("/lpc/nct6799d/fan/0"));
        assert!((ch1.detected_max_rpm.unwrap() - 1600.0).abs() < 1.0);
        assert!((ch1.detected_min_rpm.unwrap() - 720.0).abs() < 1.0);

        let ch2 = &outcome.channel_results[2];
        assert_eq!(ch2.verification_status, ControlVerificationStatus::Unresponsive);
        assert_eq!(ch2.paired_sensor_id.as_deref(), Some("/lpc/nct6799d/fan/2"));
        assert!((ch2.detected_max_rpm.unwrap() - 2625.0).abs() < 1.0);

        let ch3 = &outcome.channel_results[3];
        assert_eq!(ch3.verification_status, ControlVerificationStatus::NotDetected);
        assert!(ch3.paired_sensor_id.is_none());
    }

    #[test]
    fn deep_calibrate_detects_zero_rpm_start_and_stop_percent() {
        // Fan stops during ramp-down at <= 10% PWM, and only starts spinning during ramp-up at >= 20% PWM.
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let spinning = Arc::new(AtomicBool::new(true));
        let spinning_clone = Arc::clone(&spinning);

        let mut drv = MockSuperIoController::new(1, 1, move |pwm, _ctrl| {
            let p = pwm[0];
            let was_spinning = spinning_clone.load(Ordering::Relaxed);
            let now_spinning = if was_spinning {
                if p <= 10.0 {
                    false
                } else {
                    true
                }
            } else if p >= 20.0 {
                true
            } else {
                false
            };
            spinning_clone.store(now_spinning, Ordering::Relaxed);

            let rpm = if now_spinning { p * 18.0 } else { 0.0 };
            vec![Some(rpm)]
        });

        let mut existing = FanChannelConfig::default_for_index(0);
        existing.verification_status = ControlVerificationStatus::Controllable;
        existing.paired_sensor_id = Some("/lpc/nct6799d/fan/0".to_string());

        let mut engine = FanCalibrationEngine::with_timings(CalibrationTimings::fast_for_test());
        engine.start(
            CalibrationRequest::DeepCurveChannel(0),
            &mut drv,
            &[existing],
            Instant::now(),
        );

        let mut outcome = None;
        for _ in 0..40 {
            let sensors = build_sensors(&mut drv);
            if let Some(res) = engine.step(&mut drv, &sensors, 48.0, true, Instant::now()) {
                outcome = Some(res);
                break;
            }
        }

        let outcome = outcome.expect("DeepCurveChannel should finish");
        assert!(!engine.is_active());
        assert_eq!(drv.controlled_channel_count(), 0);
        assert_eq!(outcome.channel_results.len(), 1);

        let ch0 = &outcome.channel_results[0];
        assert_eq!(ch0.stop_percent, Some(10.0));
        assert_eq!(ch0.start_percent, Some(20.0));
        assert_eq!(ch0.calibration_points.len(), 8);
        assert_eq!(ch0.calibration_points.first().unwrap().pwm_percent, 0.0);
        assert_eq!(ch0.calibration_points.last().unwrap().pwm_percent, 100.0);
        assert!((ch0.detected_min_rpm.unwrap() - 0.0).abs() < 0.01);
        assert!((ch0.detected_max_rpm.unwrap() - 1800.0).abs() < 0.01);
    }

    #[test]
    fn thermal_failsafe_aborts_immediately_and_restores_bios() {
        let mut drv = MockSuperIoController::new(2, 2, |pwm, _ctrl| {
            vec![Some(pwm[0] * 15.0), Some(pwm[1] * 15.0)]
        });

        let mut engine = FanCalibrationEngine::with_timings(CalibrationTimings::fast_for_test());
        engine.start(
            CalibrationRequest::QuickScanAndPair,
            &mut drv,
            &[],
            Instant::now(),
        );

        // Step once to move into QuickStepHigh(0), which overrides channel 0
        let sensors = build_sensors(&mut drv);
        assert!(engine
            .step(&mut drv, &sensors, 55.0, true, Instant::now())
            .is_none());
        assert_eq!(drv.controlled_channel_count(), 1);

        // Next step hits 86.5°C >= 85.0°C -> must abort and restore BIOS Auto immediately
        let sensors = build_sensors(&mut drv);
        let out = engine.step(&mut drv, &sensors, 86.5, true, Instant::now());
        assert!(out.is_none());
        assert!(!engine.is_active());
        assert_eq!(drv.controlled_channel_count(), 0);
        let prog = engine.progress();
        assert!(prog
            .aborted_reason
            .as_deref()
            .is_some_and(|s| s.contains("86.5°C") && s.contains("BIOS Auto")));
    }

    #[test]
    fn user_cancel_aborts_cleanly_and_restores_bios() {
        let mut drv = MockSuperIoController::new(2, 2, |pwm, _ctrl| {
            vec![Some(pwm[0] * 15.0), Some(pwm[1] * 15.0)]
        });

        let mut engine = FanCalibrationEngine::with_timings(CalibrationTimings::fast_for_test());
        engine.start(
            CalibrationRequest::QuickScanAndPair,
            &mut drv,
            &[],
            Instant::now(),
        );

        let sensors = build_sensors(&mut drv);
        assert!(engine
            .step(&mut drv, &sensors, 45.0, true, Instant::now())
            .is_none());
        assert_eq!(drv.controlled_channel_count(), 1);

        engine.cancel(Some(&mut drv), "Người dùng đã hủy Auto Calibrate");
        assert!(!engine.is_active());
        assert_eq!(drv.controlled_channel_count(), 0);
        assert_eq!(
            engine.progress().aborted_reason.as_deref(),
            Some("Người dùng đã hủy Auto Calibrate")
        );
    }

    #[test]
    fn deep_calibrate_all_auto_runs_quick_scan_first() {
        // control/0 -> fan/2 (Controllable, stops <= 10%, starts >= 15%)
        // control/1 -> fan/1 (Fixed Pump 2000 RPM)
        // control/2 -> fan/0 (Empty 0 RPM)
        let mut drv = MockSuperIoController::new(3, 3, |pwm, _ctrl| {
            let fan0 = 0.0;
            let fan1 = 2000.0;
            let fan2 = if pwm[0] <= 10.0 {
                0.0
            } else {
                300.0 + pwm[0] * 15.0
            };
            vec![Some(fan0), Some(fan1), Some(fan2)]
        });

        let mut engine = FanCalibrationEngine::with_timings(CalibrationTimings::fast_for_test());
        engine.start(
            CalibrationRequest::DeepCurveAll,
            &mut drv,
            &[],
            Instant::now(),
        );

        let mut outcome = None;
        for _ in 0..80 {
            let sensors = build_sensors(&mut drv);
            if let Some(res) = engine.step(&mut drv, &sensors, 44.0, true, Instant::now()) {
                outcome = Some(res);
                break;
            }
        }

        let outcome = outcome.expect("DeepCurveAll should finish");
        assert!(!engine.is_active());
        assert_eq!(drv.controlled_channel_count(), 0);
        assert_eq!(outcome.channel_results.len(), 3);

        let ch0 = &outcome.channel_results[0];
        assert_eq!(ch0.verification_status, ControlVerificationStatus::Controllable);
        assert_eq!(ch0.paired_sensor_id.as_deref(), Some("/lpc/nct6799d/fan/2"));
        assert_eq!(ch0.calibration_points.len(), 8);
        assert_eq!(ch0.stop_percent, Some(10.0));
        assert_eq!(ch0.start_percent, Some(15.0));

        let ch1 = &outcome.channel_results[1];
        assert_eq!(ch1.verification_status, ControlVerificationStatus::Unresponsive);
        assert_eq!(ch1.paired_sensor_id.as_deref(), Some("/lpc/nct6799d/fan/1"));

        let ch2 = &outcome.channel_results[2];
        assert_eq!(ch2.verification_status, ControlVerificationStatus::NotDetected);
        assert!(ch2.paired_sensor_id.is_none());
    }
}
