pub mod calibrate;
pub mod curve;
pub mod ite;
pub mod nct6799d;
pub mod pawnio;
pub mod profile;
pub mod superio;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use thiserror::Error;

use crate::system::{
    detect_fan_conflicts, log_info, log_warn, AppConfig, WorkerHeartbeat, WorkerPhase,
};
use crate::telemetry::cpuid::SensorClass;
use crate::telemetry::TelemetrySnapshot;

use self::calibrate::{CalibrationProgress, CalibrationRequest, FanCalibrationEngine};
use self::curve::{ControlVerificationStatus, FanChannelConfig, FanControlConfig, FanCurveEngine};
use self::pawnio::{format_pawnio_version, IsaBusMutex, PawnIoLpcTransport};
use self::superio::{
    detect_superio_controller, superio_fan_sensor_id, DiscoveredFanSensor, FanSensorSource,
    SuperIoFanController, SuperIoHardwareSnapshot,
};

#[derive(Debug, Error)]
pub enum FanError {
    #[error("Không tìm thấy PawnIOLib.dll (hãy cài PawnIO tại C:\\Program Files\\PawnIO)")]
    PawnIoDllNotFound,
    #[error("Không tìm thấy module LpcIO.bin đã ký số của PawnIO")]
    LpcIoModuleNotFound,
    #[error("Không thể nạp PawnIOLib.dll: {0}")]
    DllLoad(String),
    #[error("Lỗi I/O đọc LpcIO.bin: {0}")]
    Io(#[from] std::io::Error),
    #[error("Lỗi PawnIO {op}: HRESULT 0x{hr:08X}")]
    HResult { op: &'static str, hr: i32 },
    #[error("Quá thời gian chờ khóa bus ISA (Global\\Access_ISABUS.HTP.Method)")]
    IsaBusMutexTimeout,
    #[error("Chip SuperIO chưa được hỗ trợ: {0}")]
    UnsupportedChip(String),
    #[error("Sai Vendor ID Nuvoton (nhận 0x{got:04X}, cần 0x5CA3)")]
    VendorIdMismatch { got: u16 },
    #[error("Địa chỉ HWM SuperIO không hợp lệ: 0x{0:04X}")]
    InvalidBaseAddress(u16),
    #[error("Kênh quạt ngoài phạm vi cho phép: {0}")]
    InvalidChannel(usize),
}

#[derive(Debug, Clone)]
pub struct FanChannelLiveStatus {
    pub channel_index: usize,
    pub nickname: String,
    pub enabled: bool,
    pub controlling_hw: bool,
    pub target_percent: Option<f32>,
    pub applied_percent: Option<f32>,
    pub hw_pwm_percent: Option<f32>,
    pub rpm: Option<f32>,
    pub paired_sensor_id: Option<String>,
    pub paired_sensor_name: Option<String>,
    pub verification_status: ControlVerificationStatus,
    pub detected_min_rpm: Option<f32>,
    pub detected_max_rpm: Option<f32>,
    pub start_percent: Option<f32>,
    pub stop_percent: Option<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct FanLiveStatus {
    pub active: bool,
    pub pawnio_version: Option<String>,
    pub chip_name: Option<String>,
    pub chip_slug: Option<String>,
    pub hwm_base: Option<u16>,
    pub control_count: usize,
    pub tach_count: usize,
    pub last_error: Option<String>,
    pub conflict_warning: Option<String>,
    pub sensor_failsafe_active: bool,
    pub channels: Vec<FanChannelLiveStatus>,
    pub all_sensors: Vec<DiscoveredFanSensor>,
    pub calibration: CalibrationProgress,
    pub profile_error: Option<String>,
}

#[derive(Clone)]
pub struct FanControlHandle {
    status: Arc<RwLock<FanLiveStatus>>,
    probe_requested: Arc<AtomicBool>,
    restore_requested: Arc<AtomicBool>,
    config_dirty: Arc<AtomicBool>,
    calibration_request: Arc<Mutex<Option<CalibrationRequest>>>,
    cancel_calibration_requested: Arc<AtomicBool>,
    profile_error: Arc<RwLock<Option<String>>>,
}

impl FanControlHandle {
    pub fn new() -> Self {
        Self {
            status: Arc::new(RwLock::new(FanLiveStatus::default())),
            probe_requested: Arc::new(AtomicBool::new(false)),
            restore_requested: Arc::new(AtomicBool::new(false)),
            config_dirty: Arc::new(AtomicBool::new(false)),
            calibration_request: Arc::new(Mutex::new(None)),
            cancel_calibration_requested: Arc::new(AtomicBool::new(false)),
            profile_error: Arc::new(RwLock::new(None)),
        }
    }

    pub fn status(&self) -> FanLiveStatus {
        self.status.read().clone()
    }

    pub fn request_probe(&self) {
        self.probe_requested.store(true, Ordering::SeqCst);
    }

    pub fn request_restore_all(&self) {
        self.restore_requested.store(true, Ordering::SeqCst);
    }

    pub fn notify_config_changed(&self) {
        self.config_dirty.store(true, Ordering::SeqCst);
    }

    pub fn start_calibration(&self, req: CalibrationRequest) {
        self.cancel_calibration_requested
            .store(false, Ordering::SeqCst);
        *self.calibration_request.lock() = Some(req);
    }

    pub fn cancel_calibration(&self) {
        *self.calibration_request.lock() = None;
        self.cancel_calibration_requested
            .store(true, Ordering::SeqCst);
    }

    pub fn set_profile_error(&self, err: Option<String>) {
        *self.profile_error.write() = err.clone();
        self.status.write().profile_error = err;
    }

    pub fn profile_error(&self) -> Option<String> {
        self.profile_error.read().clone()
    }
}

impl Default for FanControlHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// Runtime owner for `dyn SuperIoFanController`, `FanCurveEngine`, and `FanCalibrationEngine`.
/// Lives exclusively on the `TelemetryHub` thread so LPC I/O never runs concurrently with `cpuidsdk.dll`.
pub struct FanRuntime {
    handle: FanControlHandle,
    driver: Option<Box<dyn SuperIoFanController>>,
    pawnio_version: Option<String>,
    engine: FanCurveEngine,
    calibration_engine: FanCalibrationEngine,
    last_hw_snapshot: SuperIoHardwareSnapshot,
    all_sensors: Vec<DiscoveredFanSensor>,
    sensor_loss_since: Option<Instant>,
    last_tick: Instant,
    start_instant: Instant,
    last_probe_attempt: Option<Instant>,
    last_conflict_logged: bool,
    last_failsafe_logged: bool,
    last_error_logged: Option<String>,
    validated_profile_name: Option<String>,
}

impl FanRuntime {
    pub fn new(handle: FanControlHandle) -> Self {
        let now = Instant::now();
        Self {
            handle,
            driver: None,
            pawnio_version: None,
            engine: FanCurveEngine::new(),
            calibration_engine: FanCalibrationEngine::new(),
            last_hw_snapshot: SuperIoHardwareSnapshot::default(),
            all_sensors: Vec::new(),
            sensor_loss_since: None,
            last_tick: now,
            start_instant: now,
            last_probe_attempt: None,
            last_conflict_logged: false,
            last_failsafe_logged: false,
            last_error_logged: None,
            validated_profile_name: None,
        }
    }

    pub fn is_calibrating(&self) -> bool {
        self.calibration_engine.is_active()
    }

    pub fn has_urgent_work(&self) -> bool {
        self.handle.restore_requested.load(Ordering::Relaxed)
            || self.handle.probe_requested.load(Ordering::Relaxed)
            || self.handle.config_dirty.load(Ordering::Relaxed)
            || self
                .handle
                .cancel_calibration_requested
                .load(Ordering::Relaxed)
            || self.handle.calibration_request.lock().is_some()
    }

    pub fn handle_urgent(
        &mut self,
        snap: &TelemetrySnapshot,
        config: &Arc<RwLock<AppConfig>>,
        heartbeat: Option<&Arc<WorkerHeartbeat>>,
    ) {
        self.tick(snap, config, heartbeat);
    }

    fn probe_hardware(&mut self, force: bool) -> bool {
        if self.driver.is_some() {
            return true;
        }
        if !force {
            if let Some(prev) = self.last_probe_attempt {
                if prev.elapsed() < Duration::from_secs(3) {
                    return false;
                }
            }
        }
        self.last_probe_attempt = Some(Instant::now());

        let transport = match PawnIoLpcTransport::open_default() {
            Ok(t) => t,
            Err(e) => {
                self.record_error(e.to_string());
                return false;
            }
        };
        let ver_str = format_pawnio_version(transport.version());
        let mutex = IsaBusMutex::open_or_create();
        match detect_superio_controller(transport, mutex) {
            Ok(mut drv) => {
                log_info(format!(
                    "Phát hiện chip quạt {} (rev 0x{:02X}) @ HWM 0x{:04X} | {} kênh PWM, {} cảm biến tach | PawnIO v{}",
                    drv.chip_name(),
                    drv.revision(),
                    drv.hwm_base(),
                    drv.control_count(),
                    drv.tach_count(),
                    ver_str
                ));
                if let Ok(snapshot) = drv.read_hardware_snapshot() {
                    self.last_hw_snapshot = snapshot;
                }
                self.pawnio_version = Some(ver_str);
                self.last_error_logged = None;
                self.driver = Some(drv);
                true
            }
            Err(e) => {
                self.record_error(e.to_string());
                false
            }
        }
    }

    fn record_error(&mut self, msg: String) {
        if self.last_error_logged.as_deref() != Some(&msg) {
            log_warn(format!("Điều khiển quạt SuperIO: {msg}"));
            self.last_error_logged = Some(msg.clone());
        }
        let mut st = self.handle.status.write();
        st.last_error = Some(msg);
    }

    fn rebuild_all_sensors(&mut self, snap: &TelemetrySnapshot) {
        let mut list = Vec::new();
        if let Some(ref drv) = self.driver {
            let slug = drv.chip_slug();
            let chip_name = drv.chip_name();
            let tach_cnt = drv.tach_count();
            for i in 0..tach_cnt {
                list.push(DiscoveredFanSensor {
                    id: superio_fan_sensor_id(slug, i),
                    source: FanSensorSource::SuperIo { index: i },
                    name: format!("{chip_name} Fan #{}", i + 1),
                    rpm: self.last_hw_snapshot.tach_rpm.get(i).copied().flatten(),
                    paired_control_index: None,
                });
            }
        }
        for s in &snap.raw_sensors {
            if s.class == SensorClass::Fan {
                list.push(DiscoveredFanSensor {
                    id: format!("cpuid:{}:{}:{}", s.device_name, s.name, s.sensor_id),
                    source: FanSensorSource::Cpuid {
                        device_name: s.device_name.clone(),
                        sensor_name: s.name.clone(),
                        sensor_id: s.sensor_id,
                    },
                    name: format!("{} - {}", s.device_name, s.name),
                    rpm: Some(s.value),
                    paired_control_index: None,
                });
            }
        }
        self.all_sensors = list;
    }

    pub fn tick(
        &mut self,
        snap: &TelemetrySnapshot,
        config: &Arc<RwLock<AppConfig>>,
        heartbeat: Option<&Arc<WorkerHeartbeat>>,
    ) {
        let restore_req = self.handle.restore_requested.swap(false, Ordering::SeqCst);
        let probe_req = self.handle.probe_requested.swap(false, Ordering::SeqCst);
        let cfg_dirty = self.handle.config_dirty.swap(false, Ordering::SeqCst);
        let cancel_cal_req = self
            .handle
            .cancel_calibration_requested
            .swap(false, Ordering::SeqCst);
        let start_cal_req = self.handle.calibration_request.lock().take();

        let phase = if self.calibration_engine.is_active() || start_cal_req.is_some() {
            WorkerPhase::FanCalibration
        } else {
            WorkerPhase::FanControlWrite
        };
        let _hb_guard = heartbeat.map(|h| h.enter_phase(phase));

        if restore_req {
            if self.calibration_engine.is_active() {
                cancel_calibration_with_driver(
                    &mut self.calibration_engine,
                    &mut self.driver,
                    "Người dùng yêu cầu trả toàn bộ quạt về BIOS Auto",
                );
            } else if let Some(ref mut drv) = self.driver {
                let count = drv.restore_all_bios();
                log_info(format!(
                    "Người dùng yêu cầu trả {count} kênh quạt về BIOS Auto"
                ));
                if let Ok(snapshot) = drv.read_hardware_snapshot() {
                    self.last_hw_snapshot = snapshot;
                }
            }
            self.engine.reset_all();
        }

        let (fan_cfg_initial, active_profile) = {
            let r = config.read();
            (r.fan_control.clone(), r.active_fan_profile.clone())
        };

        // Check FanControl.exe conflict
        let fan_conflicts = detect_fan_conflicts();
        let conflict_active = (fan_cfg_initial.enabled
            || self.calibration_engine.is_active()
            || start_cal_req.is_some())
            && !fan_conflicts.is_empty();
        let conflict_warning = if conflict_active {
            if self.calibration_engine.is_active() || start_cal_req.is_some() {
                cancel_calibration_with_driver(
                    &mut self.calibration_engine,
                    &mut self.driver,
                    format!(
                        "Phát hiện {} đang chạy — đã hủy Calibrate & trả quạt về BIOS Auto",
                        fan_conflicts.join(", ")
                    ),
                );
            }
            if let Some(ref mut drv) = self.driver {
                if drv.controlled_channel_count() > 0 {
                    drv.restore_all_bios();
                }
            }
            self.engine.reset_all();
            let msg = format!(
                "Phát hiện {} đang chạy — tạm nhường quyền điều khiển quạt về BIOS Auto",
                fan_conflicts.join(", ")
            );
            if !self.last_conflict_logged {
                log_warn(&msg);
                self.last_conflict_logged = true;
            }
            Some(msg)
        } else {
            self.last_conflict_logged = false;
            None
        };

        if conflict_warning.is_some() {
            if probe_req {
                let _ = self.probe_hardware(true);
            }
            self.rebuild_all_sensors(snap);
            self.publish_status(&fan_cfg_initial, false, conflict_warning, false, &[], None);
            return;
        }

        if cancel_cal_req && self.calibration_engine.is_active() {
            cancel_calibration_with_driver(
                &mut self.calibration_engine,
                &mut self.driver,
                "Người dùng đã hủy Auto Calibrate",
            );
        }

        let need_driver =
            probe_req || start_cal_req.is_some() || self.calibration_engine.is_active() || fan_cfg_initial.enabled;

        if self.driver.is_none() && need_driver {
            if !self.probe_hardware(probe_req || start_cal_req.is_some()) {
                if start_cal_req.is_some() {
                    let reason = self
                        .last_error_logged
                        .clone()
                        .unwrap_or_else(|| "Không mở được chip SuperIO để Calibrate".to_string());
                    self.calibration_engine.cancel(None, reason);
                }
                self.rebuild_all_sensors(snap);
                self.publish_status(
                    &fan_cfg_initial,
                    false,
                    None,
                    false,
                    &[],
                    self.last_error_logged.clone(),
                );
                return;
            }
        }

        let mut cycle_err: Option<String> = None;

        if self.driver.is_some() {
            if let Some(ref mut drv) = self.driver {
                match drv.read_hardware_snapshot() {
                    Ok(hw_snap) => {
                        self.last_hw_snapshot = hw_snap;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        log_warn(format!(
                            "Lỗi đọc thông số PWM/RPM {}: {msg}",
                            drv.chip_name()
                        ));
                        cycle_err = Some(msg);
                    }
                }
            }

            self.rebuild_all_sensors(snap);

            // Auto-initialize channels if empty and no profile_error
            if self.handle.profile_error().is_none() {
                let is_empty = config.read().fan_control.channels.is_empty();
                if is_empty {
                    if let Some(ref drv) = self.driver {
                        let ctrl_cnt = drv.control_count();
                        let tach_cnt = drv.tach_count();
                        let slug = drv.chip_slug();
                        let mut w = config.write();
                        if w.fan_control.channels.is_empty() {
                            w.fan_control.sync_channel_count(ctrl_cnt);
                            for ch in &mut w.fan_control.channels {
                                if ch.paired_sensor_id.is_none() && ch.channel_index < tach_cnt {
                                    ch.paired_sensor_id =
                                        Some(superio_fan_sensor_id(slug, ch.channel_index));
                                }
                            }
                        }
                    }
                }
            }

            // Validate active profile against detected hardware when not calibrating
            if active_profile.is_some()
                && !self.calibration_engine.is_active()
                && start_cal_req.is_none()
                && self.handle.profile_error().is_none()
            {
                let cfg_snap = config.read();
                let active_fname = cfg_snap.active_fan_profile.clone();
                let channels_snap = cfg_snap.fan_control.channels.clone();
                drop(cfg_snap);

                let mut mismatch_err: Option<String> = None;
                if let Some(ref drv) = self.driver {
                    let ctrl_cnt = drv.control_count();
                    for ch in &channels_snap {
                        if ch.enabled && ch.channel_index >= ctrl_cnt {
                            mismatch_err = Some(format!(
                                "Profile đang bật kênh #{} vượt quá số kênh phần cứng {} ({} kênh) — đã trả quạt về BIOS Auto",
                                ch.channel_index + 1,
                                drv.chip_name(),
                                ctrl_cnt
                            ));
                            break;
                        }
                    }

                    if mismatch_err.is_none() {
                        if let Some(ref fname) = active_fname {
                            if self.validated_profile_name.as_deref() != Some(fname) || cfg_dirty {
                                self.validated_profile_name = Some(fname.clone());
                                if let Ok(prof) = profile::load_profile_from_dir(
                                    &AppConfig::fan_profiles_dir(),
                                    fname,
                                ) {
                                    if let Some(ref slug) = prof.chip_slug {
                                        if !slug.trim().is_empty()
                                            && !slug.eq_ignore_ascii_case(drv.chip_slug())
                                        {
                                            mismatch_err = Some(format!(
                                                "Profile '{fname}' dành cho chip '{}', không khớp phần cứng '{}' — đã trả quạt về BIOS Auto",
                                                prof.chip_name.as_deref().unwrap_or(slug),
                                                drv.chip_name()
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(err) = mismatch_err {
                    log_warn(&err);
                    self.handle.set_profile_error(Some(err));
                    if let Some(ref mut drv) = self.driver {
                        drv.restore_all_bios();
                    }
                    self.engine.reset_all();
                }
            }
        } else {
            self.rebuild_all_sensors(snap);
        }

        // Handle start calibration request
        if let Some(req) = start_cal_req {
            self.handle.set_profile_error(None);
            self.validated_profile_name = None;
            let existing_channels = config.read().fan_control.channels.clone();
            if let Some(ref mut drv) = self.driver {
                self.calibration_engine.start(
                    req,
                    drv.as_mut(),
                    &existing_channels,
                    Instant::now(),
                );
            }
        }

        // Step active calibration state machine (skips FanCurveEngine while active)
        if self.calibration_engine.is_active() {
            let outcome = if let Some(ref mut drv) = self.driver {
                self.calibration_engine.step(
                    drv.as_mut(),
                    &self.all_sensors,
                    snap.cpu_temp,
                    snap.cpuid_ok,
                    Instant::now(),
                )
            } else {
                self.calibration_engine
                    .cancel(None, "Mất kết nối driver SuperIO khi đang Calibrate");
                None
            };

            if let Some(outcome) = outcome {
                self.apply_calibration_outcome(config, &outcome);
            }

            let fan_cfg_now = config.read().fan_control.clone();
            self.publish_status(&fan_cfg_now, false, None, false, &[], cycle_err);
            return;
        }

        let fan_cfg = config.read().fan_control.clone();

        // Disabled or profile_error path: restore controlled channels and publish live status
        if self.handle.profile_error().is_some() || !fan_cfg.enabled {
            if let Some(ref mut drv) = self.driver {
                if drv.controlled_channel_count() > 0 {
                    drv.restore_all_bios();
                    if let Ok(hw_snap) = drv.read_hardware_snapshot() {
                        self.last_hw_snapshot = hw_snap;
                    }
                    self.rebuild_all_sensors(snap);
                }
            }
            self.engine.reset_all();
            self.sensor_loss_since = None;
            self.last_failsafe_logged = false;
            self.publish_status(&fan_cfg, false, None, false, &[], cycle_err);
            return;
        }

        // Sensor loss fail-safe check (> 5s invalid CPUID reading -> restore BIOS)
        let sensors_valid = snap.cpuid_ok && (snap.cpu_temp > 0.0 || snap.gpu_temp > 0.0);
        if fan_cfg.restore_bios_on_sensor_loss && !sensors_valid {
            let since = *self.sensor_loss_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(5) {
                if let Some(ref mut drv) = self.driver {
                    if drv.controlled_channel_count() > 0 {
                        drv.restore_all_bios();
                    }
                    if let Ok(hw_snap) = drv.read_hardware_snapshot() {
                        self.last_hw_snapshot = hw_snap;
                    }
                }
                self.rebuild_all_sensors(snap);
                self.engine.reset_all();
                if !self.last_failsafe_logged {
                    log_warn("Mất tín hiệu nhiệt độ CPUID > 5 giây -> tự động trả toàn bộ quạt về BIOS Auto");
                    self.last_failsafe_logged = true;
                }
                self.publish_status(&fan_cfg, false, None, true, &[], cycle_err);
                return;
            }
        } else {
            self.sensor_loss_since = None;
            self.last_failsafe_logged = false;
        }

        let Some(ref mut drv) = self.driver else {
            self.publish_status(&fan_cfg, false, None, false, &[], cycle_err);
            return;
        };

        let now_sec = self.start_instant.elapsed().as_secs_f64();
        let dt_sec = self.last_tick.elapsed().as_secs_f32().clamp(0.05, 5.0);
        self.last_tick = Instant::now();

        let curve_outputs = self
            .engine
            .evaluate_all_curves(&fan_cfg.curves, snap, now_sec);

        let count = drv.control_count();
        let mut live_targets: Vec<Option<(f32, f32)>> = vec![None; count];

        for idx in 0..count {
            let ch = find_channel_cfg(&fan_cfg, idx);
            if !ch.enabled {
                if drv.is_channel_controlled(idx) {
                    if let Err(e) = drv.restore_channel_bios(idx) {
                        cycle_err = Some(e.to_string());
                    }
                }
                self.engine.reset_channel(idx);
                continue;
            }

            let initial_hw_pct = self.last_hw_snapshot.control_pwm_percent.get(idx).copied();
            if let Some((target_pct, applied_pct)) =
                self.engine
                    .step_channel(&ch, &curve_outputs, initial_hw_pct, dt_sec)
            {
                live_targets[idx] = Some((target_pct, applied_pct));
                if let Err(e) = drv.set_channel_pwm_percent(idx, applied_pct, false) {
                    let msg = e.to_string();
                    log_warn(format!("Lỗi ghi PWM kênh #{}: {msg}", idx + 1));
                    cycle_err = Some(msg);
                }
            } else if drv.is_channel_controlled(idx) {
                if let Err(e) = drv.restore_channel_bios(idx) {
                    cycle_err = Some(e.to_string());
                }
                self.engine.reset_channel(idx);
            }
        }

        self.publish_status(&fan_cfg, true, None, false, &live_targets, cycle_err);
    }

    fn apply_calibration_outcome(
        &mut self,
        config: &Arc<RwLock<AppConfig>>,
        outcome: &calibrate::CalibrationOutcome,
    ) {
        log_info(format!("Auto Calibrate hoàn tất: {}", outcome.summary));
        let is_quick = outcome.request == CalibrationRequest::QuickScanAndPair;
        let is_deep = !is_quick;

        let mut w = config.write();
        w.fan_control.sync_channel_count(outcome.control_count);
        let first_curve_name = w.fan_control.curves.first().map(|c| c.name().to_string());

        for res in &outcome.channel_results {
            if let Some(ch) = w
                .fan_control
                .channels
                .iter_mut()
                .find(|c| c.channel_index == res.channel_index)
            {
                ch.verification_status = res.verification_status;
                ch.paired_sensor_id = res.paired_sensor_id.clone();
                ch.detected_min_rpm = res.detected_min_rpm;
                ch.detected_max_rpm = res.detected_max_rpm;
                if is_deep || res.start_percent.is_some() {
                    ch.start_percent = res.start_percent;
                }
                if is_deep || res.stop_percent.is_some() {
                    ch.stop_percent = res.stop_percent;
                }
                if !res.calibration_points.is_empty() {
                    ch.calibration_points = res.calibration_points.clone();
                }

                if is_quick || outcome.request == CalibrationRequest::DeepCurveAll {
                    match res.verification_status {
                        ControlVerificationStatus::Controllable => {
                            ch.hidden = false;
                            if ch.curve_name.is_none() {
                                ch.curve_name = first_curve_name.clone();
                            }
                        }
                        ControlVerificationStatus::Unresponsive => {
                            ch.enabled = false;
                        }
                        ControlVerificationStatus::NotDetected => {
                            ch.enabled = false;
                            ch.hidden = true;
                        }
                        ControlVerificationStatus::Unknown => {}
                    }
                }
            }
        }

        let profiles_dir = AppConfig::fan_profiles_dir();
        let active_name = w.active_fan_profile.clone();
        let existing_prof = active_name
            .as_deref()
            .and_then(|fname| profile::load_profile_from_dir(&profiles_dir, fname).ok());

        if let (Some(fname), Some(mut prof_file)) = (active_name, existing_prof) {
            prof_file.chip_name = Some(outcome.chip_name.clone());
            prof_file.chip_slug = Some(outcome.chip_slug.clone());
            prof_file.control_count = Some(outcome.control_count);
            prof_file.fan_control = w.fan_control.clone();
            if let Err(e) =
                profile::save_existing_profile_in_dir(&profiles_dir, &fname, &mut prof_file)
            {
                log_warn(format!("Không thể lưu profile '{fname}' sau calibrate: {e}"));
            }
        } else {
            let mut prof_file = profile::FanProfileFile {
                schema_version: 1,
                name: format!("{} Calibrated", outcome.chip_name),
                chip_name: Some(outcome.chip_name.clone()),
                chip_slug: Some(outcome.chip_slug.clone()),
                control_count: Some(outcome.control_count),
                created_at: None,
                updated_at: None,
                fan_control: w.fan_control.clone(),
            };
            match profile::create_unique_profile_in_dir(
                &profiles_dir,
                &format!("{}_calibrated", outcome.chip_slug),
                &mut prof_file,
            ) {
                Ok(new_fname) => {
                    w.active_fan_profile = Some(new_fname.clone());
                    self.validated_profile_name = Some(new_fname);
                }
                Err(e) => {
                    log_warn(format!("Không thể tạo profile mới sau calibrate: {e}"));
                }
            }
        }

        if let Err(e) = w.save() {
            log_warn(format!("Không thể lưu config sau calibrate: {e}"));
        }
    }

    fn publish_status(
        &self,
        fan_cfg: &FanControlConfig,
        active: bool,
        conflict_warning: Option<String>,
        sensor_failsafe_active: bool,
        live_targets: &[Option<(f32, f32)>],
        last_error: Option<String>,
    ) {
        let count = self
            .driver
            .as_ref()
            .map_or_else(|| fan_cfg.channels.len(), |d| d.control_count());

        let mut sensors_with_pairing = self.all_sensors.clone();
        for idx in 0..count {
            let cfg = find_channel_cfg(fan_cfg, idx);
            if let Some(ref paired_id) = cfg.paired_sensor_id {
                if let Some(sensor) = sensors_with_pairing.iter_mut().find(|s| &s.id == paired_id)
                {
                    if sensor.paired_control_index.is_none() {
                        sensor.paired_control_index = Some(idx);
                    }
                }
            }
        }

        let mut channels = Vec::with_capacity(count);
        for idx in 0..count {
            let cfg = find_channel_cfg(fan_cfg, idx);
            let hw_pct = self.last_hw_snapshot.control_pwm_percent.get(idx).copied();

            let matched_sensor = cfg
                .paired_sensor_id
                .as_deref()
                .and_then(|id| sensors_with_pairing.iter().find(|s| s.id == id));

            let paired_sensor_name = matched_sensor.map(|s| s.name.clone());
            let rpm = if cfg.paired_sensor_id.is_some() {
                matched_sensor.and_then(|s| s.rpm)
            } else if cfg.verification_status != ControlVerificationStatus::NotDetected {
                self.last_hw_snapshot.tach_rpm.get(idx).copied().flatten()
            } else {
                None
            };

            let controlling_hw = self
                .driver
                .as_ref()
                .is_some_and(|d| d.is_channel_controlled(idx));
            let (target_percent, applied_percent) = live_targets
                .get(idx)
                .and_then(|&v| v)
                .map_or((None, None), |(t, a)| (Some(t), Some(a)));

            channels.push(FanChannelLiveStatus {
                channel_index: idx,
                nickname: cfg.nickname,
                enabled: cfg.enabled,
                controlling_hw,
                target_percent,
                applied_percent,
                hw_pwm_percent: hw_pct,
                rpm,
                paired_sensor_id: cfg.paired_sensor_id,
                paired_sensor_name,
                verification_status: cfg.verification_status,
                detected_min_rpm: cfg.detected_min_rpm,
                detected_max_rpm: cfg.detected_max_rpm,
                start_percent: cfg.start_percent,
                stop_percent: cfg.stop_percent,
            });
        }

        let mut st = self.handle.status.write();
        st.active = active;
        st.pawnio_version = self.pawnio_version.clone();
        st.chip_name = self.driver.as_ref().map(|d| d.chip_name().to_string());
        st.chip_slug = self.driver.as_ref().map(|d| d.chip_slug().to_string());
        st.hwm_base = self.driver.as_ref().map(|d| d.hwm_base());
        st.control_count = self.driver.as_ref().map_or(0, |d| d.control_count());
        st.tach_count = self.driver.as_ref().map_or(0, |d| d.tach_count());
        st.last_error = last_error;
        st.conflict_warning = conflict_warning;
        st.sensor_failsafe_active = sensor_failsafe_active;
        st.channels = channels;
        st.all_sensors = sensors_with_pairing;
        st.calibration = self.calibration_engine.progress();
        st.profile_error = self.handle.profile_error();
    }
}

impl Drop for FanRuntime {
    fn drop(&mut self) {
        if let Some(ref mut drv) = self.driver {
            let _ = drv.restore_all_bios();
        }
        log_info("Đã giải phóng FanRuntime & trả toàn bộ kênh quạt về BIOS Auto");
    }
}

fn cancel_calibration_with_driver(
    engine: &mut FanCalibrationEngine,
    driver: &mut Option<Box<dyn SuperIoFanController>>,
    reason: impl Into<String>,
) {
    match driver.as_mut() {
        Some(drv) => engine.cancel(Some(drv.as_mut()), reason),
        None => engine.cancel(None, reason),
    }
}

fn find_channel_cfg(fan_cfg: &FanControlConfig, idx: usize) -> FanChannelConfig {
    fan_cfg
        .channels
        .iter()
        .find(|c| c.channel_index == idx)
        .cloned()
        .unwrap_or_else(|| FanChannelConfig::default_for_index(idx))
}
