pub mod colorful_hid;
pub mod config;
pub mod effect;
pub mod ene_dram;
pub mod smbus_pawnio;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hidapi::HidApi;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::system::pawnio::{format_pawnio_version, NamedBusMutex, PawnIoError};
use crate::system::{
    detect_rgb_conflicts, log_info, log_warn, AppConfig, PowerMonitor, Watchdog, WorkerPhase,
};

pub use self::config::{LedColor, LedControlConfig, LedDeviceConfig, LedEffectMode};
use self::colorful_hid::ColorfulMboardBackend;
use self::ene_dram::{probe_ene_dram, EneDramBackend};
use self::smbus_pawnio::{PawnIoSmbusTransport, SmbusTransport};

const WAKE_SETTLE_DELAY: Duration = Duration::from_millis(1500);
const CONFLICT_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Error)]
pub enum LedError {
    #[error("Lỗi PawnIO: {0}")]
    PawnIo(#[from] PawnIoError),
    #[error("Lỗi USB HID LED: {0}")]
    Hid(String),
    #[error("Lỗi giao thức LED: {0}")]
    Protocol(String),
    #[error("Không tìm thấy thiết bị LED: {0}")]
    DeviceNotFound(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedDeviceRole {
    Motherboard,
    Ram,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedTransportKind {
    UsbHid,
    Smbus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedDeviceInfo {
    pub id: String,
    pub name: String,
    pub role: LedDeviceRole,
    pub transport: LedTransportKind,
    pub led_count: u16,
    pub firmware: Option<String>,
    pub supported_modes: Vec<LedEffectMode>,
}

pub trait LedBackend: Send {
    fn info(&self) -> &LedDeviceInfo;
    fn apply_static(&mut self, color: LedColor, brightness: u8) -> Result<(), LedError>;
    fn apply_frame(&mut self, colors: &[LedColor]) -> Result<(), LedError>;
    fn set_power(&mut self, on: bool) -> Result<(), LedError>;
}

#[derive(Debug, Clone)]
pub struct LedDeviceLiveStatus {
    pub info: LedDeviceInfo,
    pub connected: bool,
    pub effective_config: LedDeviceConfig,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LedLiveStatus {
    pub probing: bool,
    pub pawnio_version: Option<String>,
    pub smbus_available: bool,
    pub smbus_error: Option<String>,
    pub hid_error: Option<String>,
    pub conflict_warning: Option<String>,
    pub last_error: Option<String>,
    pub devices: Vec<LedDeviceLiveStatus>,
    pub apply_count: u64,
}

#[derive(Clone)]
pub struct LedControlHandle {
    status: Arc<RwLock<LedLiveStatus>>,
    config_dirty: Arc<AtomicBool>,
    apply_requested: Arc<AtomicBool>,
    probe_requested: Arc<AtomicBool>,
}

impl LedControlHandle {
    pub fn new() -> Self {
        Self {
            status: Arc::new(RwLock::new(LedLiveStatus::default())),
            config_dirty: Arc::new(AtomicBool::new(false)),
            apply_requested: Arc::new(AtomicBool::new(false)),
            probe_requested: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn status(&self) -> LedLiveStatus {
        self.status.read().clone()
    }

    pub fn notify_config_changed(&self) {
        self.config_dirty.store(true, Ordering::SeqCst);
    }

    pub fn request_apply(&self) {
        self.apply_requested.store(true, Ordering::SeqCst);
    }

    pub fn request_probe(&self) {
        self.probe_requested.store(true, Ordering::SeqCst);
    }
}

impl Default for LedControlHandle {
    fn default() -> Self {
        Self::new()
    }
}

pub struct LedManager {
    handle: LedControlHandle,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl LedManager {
    pub fn start(
        config: Arc<RwLock<AppConfig>>,
        power: Arc<PowerMonitor>,
        watchdog: Arc<Watchdog>,
    ) -> Self {
        let handle = LedControlHandle::new();
        let stop_flag = Arc::new(AtomicBool::new(false));

        let handle_bg = handle.clone();
        let stop_bg = Arc::clone(&stop_flag);
        let hb = watchdog.register("led-controller", 6000);

        let worker = thread::Builder::new()
            .name("led-controller".to_string())
            .spawn(move || {
                run_led_worker(config, power, hb, handle_bg, stop_bg);
            })
            .expect("failed to spawn led-controller");

        Self {
            handle,
            stop_flag,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn handle(&self) -> LedControlHandle {
        self.handle.clone()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
    }
}

impl Drop for LedManager {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ProbeOutcome {
    backends: Vec<Box<dyn LedBackend>>,
    pawnio_version: Option<String>,
    smbus_available: bool,
    smbus_error: Option<String>,
    hid_error: Option<String>,
}

fn format_conflict_warning(conflicts: &[String]) -> Option<String> {
    if conflicts.is_empty() {
        None
    } else {
        Some(format!(
            "Phát hiện phần mềm RGB khác đang chạy ({}). Có thể gây xung đột hoặc nháy đèn — hãy tắt trước khi áp dụng.",
            conflicts.join(", ")
        ))
    }
}

fn probe_all_backends() -> ProbeOutcome {
    let mut backends: Vec<Box<dyn LedBackend>> = Vec::new();
    let mut hid_error = None;

    match HidApi::new() {
        Ok(api) => {
            if let Some(mboard) = ColorfulMboardBackend::probe(&api) {
                log_info(format!(
                    "Phát hiện thiết bị LED HID: {} ({})",
                    mboard.info().name,
                    mboard.info().id
                ));
                backends.push(Box::new(mboard));
            }
        }
        Err(e) => {
            let msg = format!("Không khởi tạo được HID API cho LED mainboard: {e}");
            log_warn(&msg);
            hid_error = Some(msg);
        }
    }

    let mut pawnio_version = None;
    let mut smbus_available = false;
    let mut smbus_errors = Vec::new();
    let mut dram_idx = 0usize;
    let shared_smbus_mutex = NamedBusMutex::open_smbus();

    for port in [0u8, 1u8] {
        match PawnIoSmbusTransport::open_with_mutex(port, shared_smbus_mutex.clone()) {
            Ok(mut transport) => {
                smbus_available = true;
                if pawnio_version.is_none() {
                    pawnio_version = Some(format_pawnio_version(transport.version()));
                }
                let descriptors = probe_ene_dram(&mut transport);
                if !descriptors.is_empty() {
                    let shared_bus: Arc<Mutex<Box<dyn SmbusTransport>>> =
                        Arc::new(Mutex::new(Box::new(transport)));
                    for desc in descriptors {
                        let backend = EneDramBackend::new(Arc::clone(&shared_bus), dram_idx, desc);
                        log_info(format!(
                            "Phát hiện thiết bị LED SMBus: {} ({})",
                            backend.info().name,
                            backend.info().id
                        ));
                        backends.push(Box::new(backend));
                        dram_idx += 1;
                    }
                }
            }
            Err(e) => {
                smbus_errors.push(format!("port {port}: {e}"));
            }
        }
    }

    let smbus_error = if smbus_available {
        None
    } else if smbus_errors.is_empty() {
        Some("Không mở được SMBus PawnIO".to_string())
    } else {
        Some(smbus_errors.join(" | "))
    };

    if let Some(ref err) = smbus_error {
        log_warn(format!("LED SMBus không khả dụng (vẫn tiếp tục HID nếu có): {err}"));
    }

    ProbeOutcome {
        backends,
        pawnio_version,
        smbus_available,
        smbus_error,
        hid_error,
    }
}

fn sleep_interruptible(duration: Duration, stop_flag: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < duration {
        if stop_flag.load(Ordering::Relaxed) {
            return false;
        }
        let remaining = duration.saturating_sub(start.elapsed());
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    true
}

fn refresh_device_status(
    handle: &LedControlHandle,
    backends: &[Box<dyn LedBackend>],
    cfg: &LedControlConfig,
    device_errors: &[Option<String>],
) {
    let mut devices = Vec::with_capacity(backends.len());
    for (idx, backend) in backends.iter().enumerate() {
        let info = backend.info().clone();
        let eff = cfg.effective_config_for(&info);
        let err = device_errors.get(idx).cloned().flatten();
        devices.push(LedDeviceLiveStatus {
            info,
            connected: err.is_none(),
            effective_config: eff,
            last_error: err,
        });
    }
    handle.status.write().devices = devices;
}

fn apply_all_backends(
    backends: &mut [Box<dyn LedBackend>],
    cfg: &LedControlConfig,
    device_errors: &mut Vec<Option<String>>,
) -> (usize, Option<String>) {
    device_errors.resize(backends.len(), None);
    let mut ok_count = 0usize;
    let mut first_err = None;

    for (idx, backend) in backends.iter_mut().enumerate() {
        let info = backend.info().clone();
        let eff = cfg.effective_config_for(&info);
        let res = if !eff.on {
            backend.set_power(false)
        } else {
            let led_count = eff.led_count.unwrap_or(info.led_count).max(1) as usize;
            let frame = effect::render_frame(
                eff.mode,
                eff.color,
                eff.brightness,
                eff.speed,
                led_count,
                0.0,
            );
            backend.apply_frame(&frame)
        };

        match res {
            Ok(()) => {
                device_errors[idx] = None;
                ok_count += 1;
            }
            Err(e) => {
                let msg = e.to_string();
                log_warn(format!("Lỗi áp dụng LED '{}' ({}): {msg}", info.name, info.id));
                if first_err.is_none() {
                    first_err = Some(msg.clone());
                }
                device_errors[idx] = Some(msg);
            }
        }
    }

    (ok_count, first_err)
}

fn run_led_worker(
    config: Arc<RwLock<AppConfig>>,
    power: Arc<PowerMonitor>,
    hb: Arc<crate::system::WorkerHeartbeat>,
    handle: LedControlHandle,
    stop_flag: Arc<AtomicBool>,
) {
    let mut backends: Vec<Box<dyn LedBackend>> = Vec::new();
    let mut device_errors: Vec<Option<String>> = Vec::new();
    let mut last_resume_epoch = power.resume_epoch();
    let mut last_conflict_poll = Instant::now() - CONFLICT_POLL_INTERVAL;
    let mut last_conflict_logged: Option<String> = None;
    let mut startup_handled = false;

    while !stop_flag.load(Ordering::Relaxed) {
        if last_conflict_poll.elapsed() >= CONFLICT_POLL_INTERVAL {
            last_conflict_poll = Instant::now();
            let conflicts = detect_rgb_conflicts();
            let warning = format_conflict_warning(&conflicts);
            if warning != last_conflict_logged {
                if let Some(ref w) = warning {
                    log_warn(w);
                }
                last_conflict_logged = warning.clone();
            }
            handle.status.write().conflict_warning = warning;
        }

        let cfg = config.read().led_control.clone();
        let mut need_probe = handle.probe_requested.swap(false, Ordering::SeqCst);
        let cfg_dirty = handle.config_dirty.swap(false, Ordering::SeqCst);
        let apply_req = handle.apply_requested.swap(false, Ordering::SeqCst);
        let mut need_apply = false;

        if !startup_handled {
            startup_handled = true;
            if cfg.enabled {
                need_probe = true;
                need_apply = cfg.apply_on_startup;
            }
        }

        let cur_resume_epoch = power.resume_epoch();
        if cur_resume_epoch != last_resume_epoch {
            last_resume_epoch = cur_resume_epoch;
            if cfg.enabled && cfg.apply_on_wake {
                log_info("Phát hiện resume từ Sleep -> chờ 1.5s rồi quét & áp dụng lại LED");
                if !sleep_interruptible(WAKE_SETTLE_DELAY, &stop_flag) {
                    break;
                }
                need_probe = true;
                need_apply = true;
            }
        }

        if cfg_dirty {
            if cfg.enabled {
                if backends.is_empty() {
                    need_probe = true;
                }
                need_apply = true;
            } else {
                refresh_device_status(&handle, &backends, &cfg, &device_errors);
            }
        }

        if apply_req {
            if backends.is_empty() {
                need_probe = true;
            }
            need_apply = true;
        }

        if need_probe {
            handle.status.write().probing = true;
            let outcome = {
                let _g = hb.enter_phase(WorkerPhase::LedProbe);
                probe_all_backends()
            };
            backends = outcome.backends;
            device_errors = vec![None; backends.len()];
            {
                let mut st = handle.status.write();
                st.probing = false;
                st.pawnio_version = outcome.pawnio_version;
                st.smbus_available = outcome.smbus_available;
                st.smbus_error = outcome.smbus_error;
                st.hid_error = outcome.hid_error;
            }
            refresh_device_status(&handle, &backends, &cfg, &device_errors);
        }

        if need_apply {
            let conflicts = detect_rgb_conflicts();
            handle.status.write().conflict_warning = format_conflict_warning(&conflicts);

            let (ok_count, first_err) = {
                let _g = hb.enter_phase(WorkerPhase::LedWrite);
                apply_all_backends(&mut backends, &cfg, &mut device_errors)
            };
            {
                let mut st = handle.status.write();
                st.last_error = first_err;
                if ok_count > 0 {
                    st.apply_count += 1;
                }
            }
            refresh_device_status(&handle, &backends, &cfg, &device_errors);
        }

        if !sleep_interruptible(Duration::from_millis(100), &stop_flag) {
            break;
        }
    }

    hb.mark_inactive();
}
