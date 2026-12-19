use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hidapi::{HidApi, HidDevice};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::system::{log_info, log_warn, AppConfig, PowerMonitor};

pub const COOLMOON_HUB_VID: u16 = 0x1A86;
pub const COOLMOON_HUB_PIDS: &[u16] = &[0xFE04, 0xFE05, 0xFE06, 0xFE07, 0xFE08, 0xFE09, 0xFE0A];

const STARTUP_SETTLE_DELAY: Duration = Duration::from_millis(1500);
const WAKE_SETTLE_DELAY: Duration = Duration::from_secs(4);
const RETRY_DELAY: Duration = Duration::from_secs(1);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
const STARTUP_RETRIES: u32 = 5;
const WAKE_RETRIES: u32 = 5;
const MANUAL_RETRIES: u32 = 2;

const CMD_FAN_MODE: u8 = 8;
const CMD_ARGB_SYNC: u8 = 253;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoolmoonHubConfig {
    pub enabled: bool,
    /// `true` = Mainboard PWM Sync (`fan_mode = 0`), `false` = Manual/Software (`fan_mode = 1`)
    pub sync_fan_mb: bool,
    /// `true` = send Motherboard ARGB light sync packet (`cmd = 253, val = 1`)
    pub sync_light_mb: bool,
    pub apply_on_startup: bool,
    pub apply_on_wake: bool,
}

impl Default for CoolmoonHubConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sync_fan_mb: true,
            sync_light_mb: true,
            apply_on_startup: true,
            apply_on_wake: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoolmoonHubDeviceInfo {
    pub pid: u16,
    pub product_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CoolmoonHubStatus {
    pub detected: bool,
    pub product_name: Option<String>,
    pub pid: Option<u16>,
    pub last_sync_ok: bool,
    pub sync_count: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Error)]
pub enum CoolmoonHubError {
    #[error("Không tìm thấy Hub Coolmoon / USBFAN (VID_1A86)")]
    NotFound,
    #[error("Lỗi HID API: {0}")]
    Hid(#[from] hidapi::HidError),
}

/// Match a USB HID device against known Coolmoon / Robobloq fan hub IDs or `"FAN"` product name.
pub fn is_coolmoon_hub_device(vid: u16, pid: u16, product_string: Option<&str>) -> bool {
    vid == COOLMOON_HUB_VID
        && (COOLMOON_HUB_PIDS.contains(&pid)
            || product_string.is_some_and(|s| s.to_ascii_uppercase().contains("FAN")))
}

fn build_packet(cmd: u8, value: u8) -> [u8; 8] {
    let mut pkt = [0x00, 82, 66, 7, 0, cmd, value, 0x00];
    let sum: u32 = pkt[..7].iter().map(|&b| u32::from(b)).sum();
    pkt[7] = (sum % 256) as u8;
    pkt
}

/// Build 8-byte Fan Speed Authority packet.
/// `sync_mb = true` -> mode `0` (Mainboard PWM Sync), `false` -> mode `1` (Manual/Software).
pub fn build_fan_mode_packet(sync_mb: bool) -> [u8; 8] {
    let fan_mode = u8::from(!sync_mb);
    build_packet(CMD_FAN_MODE, fan_mode)
}

/// Build 8-byte Motherboard ARGB Light Sync packet.
pub fn build_argb_sync_packet() -> [u8; 8] {
    build_packet(CMD_ARGB_SYNC, 1)
}

/// Non-destructive read-only HID probe for diagnostic reports and UI status.
pub fn is_present_on_bus() -> bool {
    let Ok(api) = HidApi::new() else {
        return false;
    };
    CoolmoonHubDriver::find_device(&api).is_some()
}

/// Stateless HID session helper structured so future manual fan/ARGB commands can reuse it.
pub struct CoolmoonHubDriver {
    device: HidDevice,
    pub info: CoolmoonHubDeviceInfo,
}

impl CoolmoonHubDriver {
    pub fn find_device(api: &HidApi) -> Option<CoolmoonHubDeviceInfo> {
        for dev in api.device_list() {
            let vid = dev.vendor_id();
            let pid = dev.product_id();
            let product = dev.product_string();
            if is_coolmoon_hub_device(vid, pid, product) {
                return Some(CoolmoonHubDeviceInfo {
                    pid,
                    product_name: product.map(str::to_string),
                });
            }
        }
        None
    }

    pub fn open_first(api: &HidApi) -> Result<Self, CoolmoonHubError> {
        for dev_info in api.device_list() {
            let vid = dev_info.vendor_id();
            let pid = dev_info.product_id();
            let product = dev_info.product_string();
            if is_coolmoon_hub_device(vid, pid, product) {
                let device = dev_info.open_device(api)?;
                return Ok(Self {
                    device,
                    info: CoolmoonHubDeviceInfo {
                        pid,
                        product_name: product.map(str::to_string),
                    },
                });
            }
        }
        Err(CoolmoonHubError::NotFound)
    }

    pub fn write_packet(&self, packet: &[u8; 8]) -> Result<usize, CoolmoonHubError> {
        Ok(self.device.write(packet)?)
    }

    pub fn set_fan_sync_mode(&self, sync_mb: bool) -> Result<usize, CoolmoonHubError> {
        let pkt = build_fan_mode_packet(sync_mb);
        self.write_packet(&pkt)
    }

    pub fn set_argb_sync_mb(&self) -> Result<usize, CoolmoonHubError> {
        let pkt = build_argb_sync_packet();
        self.write_packet(&pkt)
    }

    pub fn apply_sync(&self, cfg: &CoolmoonHubConfig) -> Result<(), CoolmoonHubError> {
        self.set_fan_sync_mode(cfg.sync_fan_mb)?;
        if cfg.sync_light_mb {
            self.set_argb_sync_mb()?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct CoolmoonHubHandle {
    status: Arc<RwLock<CoolmoonHubStatus>>,
    sync_requested: Arc<AtomicBool>,
    config_dirty: Arc<AtomicBool>,
}

impl CoolmoonHubHandle {
    fn new() -> Self {
        Self {
            status: Arc::new(RwLock::new(CoolmoonHubStatus::default())),
            sync_requested: Arc::new(AtomicBool::new(false)),
            config_dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn status(&self) -> CoolmoonHubStatus {
        self.status.read().clone()
    }

    pub fn request_sync(&self) {
        self.sync_requested.store(true, Ordering::SeqCst);
    }

    pub fn notify_config_changed(&self) {
        self.config_dirty.store(true, Ordering::SeqCst);
    }
}

pub struct CoolmoonHubManager {
    handle: CoolmoonHubHandle,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl CoolmoonHubManager {
    pub fn start(config: Arc<RwLock<AppConfig>>, power: Arc<PowerMonitor>) -> Self {
        let handle = CoolmoonHubHandle::new();
        let stop_flag = Arc::new(AtomicBool::new(false));

        let handle_bg = handle.clone();
        let stop_bg = Arc::clone(&stop_flag);

        let worker = thread::Builder::new()
            .name("coolmoon-hub".to_string())
            .spawn(move || {
                run_coolmoon_worker(config, power, handle_bg, stop_bg);
            })
            .expect("failed to spawn coolmoon-hub");

        Self {
            handle,
            stop_flag,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn handle(&self) -> CoolmoonHubHandle {
        self.handle.clone()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.lock().take() {
            let _ = h.join();
        }
    }
}

impl Drop for CoolmoonHubManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_interruptible(duration: Duration, stop_flag: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < duration {
        if stop_flag.load(Ordering::Relaxed) {
            return false;
        }
        let remaining = duration.saturating_sub(start.elapsed());
        thread::sleep(remaining.min(IDLE_POLL_INTERVAL));
    }
    true
}

fn probe_status_only(handle: &CoolmoonHubHandle) {
    let Ok(api) = HidApi::new() else {
        return;
    };
    let found = CoolmoonHubDriver::find_device(&api);
    let mut st = handle.status.write();
    match found {
        Some(info) => {
            st.detected = true;
            st.pid = Some(info.pid);
            st.product_name = info.product_name;
        }
        None => {
            st.detected = false;
            st.pid = None;
            st.product_name = None;
        }
    }
}

fn execute_sync_with_retries(
    cfg: &CoolmoonHubConfig,
    retries: u32,
    reason: &str,
    handle: &CoolmoonHubHandle,
    stop_flag: &AtomicBool,
) {
    let max_attempts = retries.max(1);
    let mut saw_device = false;
    let mut last_info: Option<CoolmoonHubDeviceInfo> = None;
    let mut last_err: Option<String> = None;

    for attempt in 1..=max_attempts {
        if stop_flag.load(Ordering::Relaxed) {
            return;
        }

        let api = match HidApi::new() {
            Ok(a) => a,
            Err(e) => {
                last_err = Some(format!("Không khởi tạo được HID API: {e}"));
                if attempt < max_attempts && !sleep_interruptible(RETRY_DELAY, stop_flag) {
                    return;
                }
                continue;
            }
        };

        match CoolmoonHubDriver::open_first(&api) {
            Ok(driver) => {
                saw_device = true;
                let info = driver.info.clone();
                last_info = Some(info.clone());

                match driver.apply_sync(cfg) {
                    Ok(()) => {
                        let mode_label = if cfg.sync_fan_mb {
                            "Mainboard PWM Sync"
                        } else {
                            "Manual / Software"
                        };
                        let argb_label = if cfg.sync_light_mb { "BẬT" } else { "TẮT" };
                        let prod = info.product_name.as_deref().unwrap_or("USBFAN");
                        log_info(format!(
                            "Đồng bộ Hub Coolmoon thành công ({reason}): {prod} (PID 0x{:04X}) | Quạt={mode_label} | ARGB Sync={argb_label}",
                            info.pid
                        ));
                        let mut st = handle.status.write();
                        st.detected = true;
                        st.pid = Some(info.pid);
                        st.product_name = info.product_name;
                        st.last_sync_ok = true;
                        st.sync_count = st.sync_count.saturating_add(1);
                        st.last_error = None;
                        return;
                    }
                    Err(e) => {
                        last_err = Some(e.to_string());
                    }
                }
            }
            Err(CoolmoonHubError::NotFound) => {
                last_err = None;
            }
            Err(e) => {
                saw_device = true;
                last_err = Some(e.to_string());
            }
        }

        if attempt < max_attempts && !sleep_interruptible(RETRY_DELAY, stop_flag) {
            return;
        }
    }

    if saw_device {
        if let Some(ref err) = last_err {
            log_warn(format!(
                "Đồng bộ Hub Coolmoon thất bại sau {max_attempts} lần ({reason}): {err}"
            ));
        }
        let mut st = handle.status.write();
        st.detected = true;
        if let Some(info) = last_info {
            st.pid = Some(info.pid);
            st.product_name = info.product_name;
        }
        st.last_sync_ok = false;
        st.last_error = last_err;
    } else {
        let mut st = handle.status.write();
        st.detected = false;
        st.pid = None;
        st.product_name = None;
        st.last_sync_ok = false;
        st.last_error = None;
    }
}

fn run_coolmoon_worker(
    config: Arc<RwLock<AppConfig>>,
    power: Arc<PowerMonitor>,
    handle: CoolmoonHubHandle,
    stop_flag: Arc<AtomicBool>,
) {
    let mut last_resume_epoch = power.resume_epoch();
    let mut startup_handled = false;

    while !stop_flag.load(Ordering::Relaxed) {
        if !startup_handled {
            startup_handled = true;
            let cfg = config.read().coolmoon_hub.clone();
            if cfg.enabled && cfg.apply_on_startup {
                if !sleep_interruptible(STARTUP_SETTLE_DELAY, &stop_flag) {
                    break;
                }
                let latest_cfg = config.read().coolmoon_hub.clone();
                if latest_cfg.enabled && latest_cfg.apply_on_startup {
                    handle.sync_requested.store(false, Ordering::SeqCst);
                    handle.config_dirty.store(false, Ordering::SeqCst);
                    execute_sync_with_retries(
                        &latest_cfg,
                        STARTUP_RETRIES,
                        "khởi động",
                        &handle,
                        &stop_flag,
                    );
                } else {
                    probe_status_only(&handle);
                }
            } else {
                probe_status_only(&handle);
            }
            continue;
        }

        let cur_resume_epoch = power.resume_epoch();
        if cur_resume_epoch != last_resume_epoch {
            last_resume_epoch = cur_resume_epoch;
            let cfg = config.read().coolmoon_hub.clone();
            if cfg.enabled && cfg.apply_on_wake {
                log_info(
                    "Phát hiện resume từ Sleep -> chờ 4s để Hub Coolmoon kết nối lại rồi đồng bộ",
                );
                if !sleep_interruptible(WAKE_SETTLE_DELAY, &stop_flag) {
                    break;
                }
                let latest_cfg = config.read().coolmoon_hub.clone();
                if latest_cfg.enabled && latest_cfg.apply_on_wake {
                    handle.sync_requested.store(false, Ordering::SeqCst);
                    handle.config_dirty.store(false, Ordering::SeqCst);
                    execute_sync_with_retries(
                        &latest_cfg,
                        WAKE_RETRIES,
                        "resume từ Sleep",
                        &handle,
                        &stop_flag,
                    );
                }
            }
            continue;
        }

        let sync_req = handle.sync_requested.swap(false, Ordering::SeqCst);
        let cfg_dirty = handle.config_dirty.swap(false, Ordering::SeqCst);
        if sync_req || cfg_dirty {
            let cfg = config.read().coolmoon_hub.clone();
            if sync_req || cfg.enabled {
                let reason = if sync_req {
                    "đồng bộ thủ công"
                } else {
                    "cập nhật cấu hình"
                };
                execute_sync_with_retries(&cfg, MANUAL_RETRIES, reason, &handle, &stop_flag);
            } else {
                probe_status_only(&handle);
            }
            continue;
        }

        if !sleep_interruptible(IDLE_POLL_INTERVAL, &stop_flag) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_match_verified_protocol_bytes_and_checksums() {
        assert_eq!(build_fan_mode_packet(true), [0, 82, 66, 7, 0, 8, 0, 163]);
        assert_eq!(build_fan_mode_packet(true), [0x00, 0x52, 0x42, 0x07, 0x00, 0x08, 0x00, 0xA3]);
        assert_eq!(build_fan_mode_packet(false), [0, 82, 66, 7, 0, 8, 1, 164]);
        assert_eq!(build_argb_sync_packet(), [0, 82, 66, 7, 0, 253, 1, 153]);
        assert_eq!(build_argb_sync_packet(), [0x00, 0x52, 0x42, 0x07, 0x00, 0xFD, 0x01, 0x99]);
    }

    #[test]
    fn device_matcher_checks_vid_pid_and_product_string() {
        for &pid in COOLMOON_HUB_PIDS {
            assert!(is_coolmoon_hub_device(0x1A86, pid, None));
            assert!(is_coolmoon_hub_device(0x1A86, pid, Some("Generic")));
        }
        assert!(is_coolmoon_hub_device(0x1A86, 0xFE99, Some("USBFAN")));
        assert!(is_coolmoon_hub_device(0x1A86, 0xFE99, Some("coolmoon fan hub")));
        assert!(!is_coolmoon_hub_device(0x1A86, 0xFE99, Some("USB Keyboard")));
        assert!(!is_coolmoon_hub_device(0x1A86, 0xFE99, None));
        assert!(!is_coolmoon_hub_device(0x5131, 0xFE05, Some("USBFAN")));
    }

    #[test]
    fn config_defaults_and_serde_backward_compatibility() {
        let def = CoolmoonHubConfig::default();
        assert!(def.enabled);
        assert!(def.sync_fan_mb);
        assert!(def.sync_light_mb);
        assert!(def.apply_on_startup);
        assert!(def.apply_on_wake);

        let from_empty: CoolmoonHubConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, def);

        let partial: CoolmoonHubConfig =
            serde_json::from_str(r#"{"sync_light_mb": false, "apply_on_wake": false}"#).unwrap();
        assert!(partial.enabled);
        assert!(partial.sync_fan_mb);
        assert!(!partial.sync_light_mb);
        assert!(partial.apply_on_startup);
        assert!(!partial.apply_on_wake);

        let app_cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(app_cfg.coolmoon_hub, def);
    }
}
