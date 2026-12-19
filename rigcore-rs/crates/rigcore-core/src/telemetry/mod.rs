pub mod cpuid;
pub mod system;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Local;
use parking_lot::{Mutex, RwLock};

use crate::fan::{FanControlHandle, FanRuntime};
use crate::system::{log_error, log_info, log_warn, AppConfig, WorkerHeartbeat, WorkerPhase};

use self::cpuid::{CpuIdSdk, RawSensor, SensorClass, StaticHardwareInfo};
use self::system::SystemMetricsReader;

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub cpuid_ok: bool,
    pub cpuid_status: String,
    pub cpu_name: String,
    pub gpu_name: String,
    pub cpu_cores: i32,
    pub cpu_threads: i32,
    pub ram_total_mb: i32,
    pub vram_mb: i32,

    // Core CPU metrics
    pub cpu_temp: f32,
    pub cpu_load: f32,
    pub cpu_power_w: f32,
    pub cpu_clock_mhz: f32,
    pub cpu_voltage: f32,

    // Core GPU metrics
    pub gpu_temp: f32,
    pub gpu_hotspot_temp: Option<f32>,
    pub gpu_load: f32,
    pub gpu_mem_load: f32,
    pub gpu_power_w: f32,
    pub gpu_clock_mhz: f32,
    pub gpu_voltage: f32,

    // RAM / VRM / Disk / Fans
    pub ram_temp: Option<f32>,
    pub vrm_temp: Option<f32>,
    pub ram_usage_pct: f32,
    pub ram_usage_gb: f32,
    pub ram_clock_mhz: f32,
    pub disk_temp: f32,
    pub disk_temp2: f32,
    pub cpu_fan_rpm: f32,
    pub sys_fan_rpm: f32,

    // Native Windows system metrics
    pub net_up_kbps: f64,
    pub net_down_kbps: f64,
    pub volume_percent: i32,
    pub is_muted: bool,
    pub disk_c_used_pct: f64,
    pub disk_total_used_pct: f64,

    // Diagnostic list of all raw CPUID sensors
    pub raw_sensors: Vec<RawSensor>,
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            cpuid_ok: false,
            cpuid_status: "Đang khởi tạo...".to_string(),
            cpu_name: String::new(),
            gpu_name: String::new(),
            cpu_cores: 0,
            cpu_threads: 0,
            ram_total_mb: 0,
            vram_mb: 0,
            cpu_temp: 0.0,
            cpu_load: 0.0,
            cpu_power_w: 0.0,
            cpu_clock_mhz: 0.0,
            cpu_voltage: 0.0,
            gpu_temp: 0.0,
            gpu_hotspot_temp: None,
            gpu_load: 0.0,
            gpu_mem_load: 0.0,
            gpu_power_w: 0.0,
            gpu_clock_mhz: 0.0,
            gpu_voltage: 0.0,
            ram_temp: None,
            vrm_temp: None,
            ram_usage_pct: 0.0,
            ram_usage_gb: 0.0,
            ram_clock_mhz: 0.0,
            disk_temp: 0.0,
            disk_temp2: 0.0,
            cpu_fan_rpm: 0.0,
            sys_fan_rpm: 0.0,
            net_up_kbps: 0.0,
            net_down_kbps: 0.0,
            volume_percent: 0,
            is_muted: false,
            disk_c_used_pct: 0.0,
            disk_total_used_pct: 0.0,
            raw_sensors: Vec::new(),
        }
    }
}

impl TelemetrySnapshot {
    /// Map Jonsbo `SchemeConfig.DisplayTexts[].TextType` keys to formatted display values.
    pub fn format_key(&self, text_type: &str, brightness_pct: u8) -> Option<String> {
        let now = Local::now();
        match text_type {
            "" | "Custom" | "Text" => None,
            "CPUTemp" | "CPUT" => Some(format!("{}", self.cpu_temp.round() as i32)),
            "GPUTemp" | "GPUT" => Some(format!("{}", self.gpu_temp.round() as i32)),
            "GPUHotspot" => Some(
                self.gpu_hotspot_temp
                    .map(|v| format!("{}", v.round() as i32))
                    .unwrap_or_else(|| "--".to_string()),
            ),
            "MemoryTemp" | "RAMTemp" => Some(
                self.ram_temp
                    .map(|v| format!("{}", v.round() as i32))
                    .unwrap_or_else(|| "--".to_string()),
            ),
            "VRMTemp" => Some(
                self.vrm_temp
                    .map(|v| format!("{}", v.round() as i32))
                    .unwrap_or_else(|| "--".to_string()),
            ),
            "DiskTemp" => Some(format!("{}", self.disk_temp.round() as i32)),
            "DiskTemp2" => Some(format!("{}", self.disk_temp2.round() as i32)),
            "CPULoad" | "CpuUsage" | "CpuUse" => Some(format!("{}", self.cpu_load.round() as i32)),
            "GPULoad" | "GpuUsage" => Some(format!("{}", self.gpu_load.round() as i32)),
            "GPUMemoryLoad" => Some(format!("{}", self.gpu_mem_load.round() as i32)),
            "MemoryUsage" | "MemoryUseInt" => Some(format!("{}", self.ram_usage_pct.round() as i32)),
            "MemoryUsageSize" => Some(format!("{:.1}", self.ram_usage_gb)),
            "CpuFrequency" => Some(format!("{:.0}", self.cpu_clock_mhz)),
            "GpuFrequency" => Some(format!("{:.0}", self.gpu_clock_mhz)),
            "MemoryFrequency" | "RealMemoryFrequency" => Some(format!("{:.0}", self.ram_clock_mhz)),
            "CPUPower" => Some(format!("{}", self.cpu_power_w.round() as i32)),
            "GPUPower" => Some(format!("{}", self.gpu_power_w.round() as i32)),
            "CpuVoltage" => Some(format!("{:.2}", self.cpu_voltage)),
            "GpuVoltage" => Some(format!("{:.2}", self.gpu_voltage)),
            "CPUFan" => Some(format!("{}", self.cpu_fan_rpm.round() as i32)),
            "SYSFAN" | "CaseFan" => Some(format!("{}", self.sys_fan_rpm.round() as i32)),
            "UpNetSpeed" | "NetUp" => Some(format_net_speed(self.net_up_kbps)),
            "DownNetSpeed" | "NetDown" => Some(format_net_speed(self.net_down_kbps)),
            "Volume" => Some(format!("{}", self.volume_percent)),
            "IsMute" => Some(if self.is_muted { "Muted" } else { "On" }.to_string()),
            "DiskCUsed" => Some(format!("{:.0}", self.disk_c_used_pct)),
            "HardDiskUsed" => Some(format!("{:.0}", self.disk_total_used_pct)),
            "Brightness" => Some(format!("{}", brightness_pct)),
            "CPUName" => Some(self.cpu_name.clone()),
            "GPUName" => Some(self.gpu_name.clone()),
            "CurrentTime" => Some(now.format("%H:%M").to_string()),
            "CurrentTimeShut" => Some(now.format("%H:%M:%S").to_string()),
            "CurrentH" => Some(now.format("%H").to_string()),
            "CurrentM" => Some(now.format("%M").to_string()),
            "CurrentDate" | "CurrentDates" => Some(now.format("%Y-%m-%d").to_string()),
            "CurrentDatesMD" => Some(now.format("%m-%d").to_string()),
            "CurrentDatesY" => Some(now.format("%Y").to_string()),
            "CurrentDatesM" => Some(now.format("%m").to_string()),
            "CurrentDatesD" => Some(now.format("%d").to_string()),
            "WeekDays" | "CurrentWeek" => Some(now.format("%A").to_string()),
            "WeekDaysL3" => Some(now.format("%a").to_string()),
            _ => None,
        }
    }
}

fn format_net_speed(kbps: f64) -> String {
    if kbps >= 1024.0 {
        format!("{:.1} MB/s", kbps / 1024.0)
    } else {
        format!("{:.0} KB/s", kbps)
    }
}

/// Shared background telemetry hub (`cpuidsdk.dll` + optional Win32 system APIs + sequential `FanRuntime`).
pub struct TelemetryHub {
    snapshot: Arc<RwLock<TelemetrySnapshot>>,
    fan_handle: FanControlHandle,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TelemetryHub {
    pub fn start(config: Arc<RwLock<AppConfig>>, heartbeat: Option<Arc<WorkerHeartbeat>>) -> Self {
        Self::start_with_profile_error(config, heartbeat, None)
    }

    pub fn start_with_profile_error(
        config: Arc<RwLock<AppConfig>>,
        heartbeat: Option<Arc<WorkerHeartbeat>>,
        initial_profile_error: Option<String>,
    ) -> Self {
        let snapshot = Arc::new(RwLock::new(TelemetrySnapshot::default()));
        let fan_handle = FanControlHandle::new();
        if let Some(err) = initial_profile_error {
            fan_handle.set_profile_error(Some(err));
        }
        let stop_flag = Arc::new(AtomicBool::new(false));

        let snap_bg = Arc::clone(&snapshot);
        let fan_bg = fan_handle.clone();
        let stop_bg = Arc::clone(&stop_flag);

        let worker = thread::Builder::new()
            .name("telemetry-hub".to_string())
            .spawn(move || {
                run_telemetry_loop(snap_bg, config, fan_bg, heartbeat, stop_bg);
            })
            .expect("failed to spawn telemetry thread");

        Self {
            snapshot,
            fan_handle,
            stop_flag,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.snapshot.read().clone()
    }

    pub fn shared_snapshot(&self) -> Arc<RwLock<TelemetrySnapshot>> {
        Arc::clone(&self.snapshot)
    }

    pub fn fan_control(&self) -> FanControlHandle {
        self.fan_handle.clone()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TelemetryHub {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_telemetry_loop(
    snapshot: Arc<RwLock<TelemetrySnapshot>>,
    config: Arc<RwLock<AppConfig>>,
    fan_handle: FanControlHandle,
    heartbeat: Option<Arc<WorkerHeartbeat>>,
    stop: Arc<AtomicBool>,
) {
    let mut fan_rt = FanRuntime::new(fan_handle);
    let mut sdk = {
        let _g = heartbeat
            .as_ref()
            .map(|h| h.enter_phase(WorkerPhase::CpuidOpen));
        match CpuIdSdk::open_default() {
            Ok(sdk) => {
                log_info(format!("CPUID SDK sẵn sàng: {}", sdk.dll_path().display()));
                Some(sdk)
            }
            Err(err) => {
                log_error(format!("Không mở được CPUID SDK lúc khởi động: {err}"));
                let mut w = snapshot.write();
                w.cpuid_ok = false;
                w.cpuid_status = err.to_string();
                None
            }
        }
    };

    let mut static_info = sdk
        .as_ref()
        .map(|s| s.read_static_info())
        .unwrap_or_default();

    let mut sys_reader = SystemMetricsReader::new();

    while !stop.load(Ordering::Relaxed) {
        let tel_cfg = config.read().telemetry.clone();
        let mut enabled_classes = tel_cfg.enabled_sensor_classes();
        if fan_rt.is_calibrating() && !enabled_classes.contains(&SensorClass::Fan) {
            enabled_classes.push(SensorClass::Fan);
        }

        let sys = if tel_cfg.enable_windows_metrics {
            let _g = heartbeat
                .as_ref()
                .map(|h| h.enter_phase(WorkerPhase::SystemMetricsPoll));
            Some(sys_reader.poll())
        } else {
            None
        };

        let poll_start = Instant::now();
        let raw_sensors = if let Some(ref s) = sdk {
            let _g = heartbeat
                .as_ref()
                .map(|h| h.enter_phase(WorkerPhase::CpuidRefresh));
            s.refresh_and_collect(&enabled_classes)
        } else {
            let _g = heartbeat
                .as_ref()
                .map(|h| h.enter_phase(WorkerPhase::CpuidOpen));
            if let Ok(new_sdk) = CpuIdSdk::open_default() {
                log_info(format!(
                    "CPUID SDK khôi phục thành công: {}",
                    new_sdk.dll_path().display()
                ));
                static_info = new_sdk.read_static_info();
                let sensors = new_sdk.refresh_and_collect(&enabled_classes);
                sdk = Some(new_sdk);
                let mut w = snapshot.write();
                apply_static_info(&mut w, &static_info);
                w.cpuid_ok = true;
                w.cpuid_status = format!("OK ({})", sdk.as_ref().unwrap().dll_path().display());
                sensors
            } else {
                Vec::new()
            }
        };

        let elapsed = poll_start.elapsed();
        if elapsed > Duration::from_millis(1500) {
            log_warn(format!(
                "CPUID refresh_and_collect phản hồi chậm: {} ms ({} lớp)",
                elapsed.as_millis(),
                enabled_classes.len()
            ));
        }

        let latest_snap = {
            let mut w = snapshot.write();
            if sdk.is_some() {
                w.cpuid_ok = true;
                if w.cpu_name.is_empty() {
                    apply_static_info(&mut w, &static_info);
                }
                if let Some(ref s) = sdk {
                    w.cpuid_status = format!("OK ({})", s.dll_path().display());
                }
                classify_cpuid_sensors(&mut w, &raw_sensors);
                w.raw_sensors = raw_sensors;
            }
            if let Some(sys) = sys {
                w.net_up_kbps = sys.net_up_kbps;
                w.net_down_kbps = sys.net_down_kbps;
                w.volume_percent = sys.volume_percent;
                w.is_muted = sys.is_muted;
                w.disk_c_used_pct = sys.disk_c_used_pct;
                w.disk_total_used_pct = sys.disk_total_used_pct;
            }
            w.clone()
        };

        // Sequential bus access: run SuperIO PawnIO tick strictly AFTER `cpuidsdk.dll` completes.
        fan_rt.tick(&latest_snap, &config, heartbeat.as_ref());

        let wait_ms = tel_cfg.poll_interval_ms.clamp(250, 5000);
        let steps = (wait_ms / 50).max(1);
        for step_idx in 0..steps {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let cal_tick = fan_rt.is_calibrating() && step_idx > 0 && (step_idx % 5 == 0);
            if fan_rt.has_urgent_work() || cal_tick {
                let snap_now = snapshot.read().clone();
                fan_rt.handle_urgent(&snap_now, &config, heartbeat.as_ref());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    drop(fan_rt);
    if let Some(ref hb) = heartbeat {
        hb.mark_inactive();
    }
    // `sdk` drops here cleanly (`Close` + `DestroyInstance`) before thread exits.
}

fn apply_static_info(snap: &mut TelemetrySnapshot, info: &StaticHardwareInfo) {
    snap.cpu_name = info.cpu_name.clone();
    snap.cpu_cores = info.cpu_cores;
    snap.cpu_threads = info.cpu_threads;
    snap.ram_total_mb = info.ram_total_mb;
    snap.vram_mb = info.vram_mb;
}

/// Classify raw CPUID sensors into `TelemetrySnapshot` fields, prioritizing temperature channels
/// (`CPU`, `GPU`, `GPUHotspot`, `RAM`, `VRM`, `Disk`).
pub fn classify_cpuid_sensors(snap: &mut TelemetrySnapshot, sensors: &[RawSensor]) {
    let mut cpu_clk_sum = 0.0f32;
    let mut cpu_clk_count = 0u32;
    let mut fallback_cpu_clk = 0.0f32;
    let mut fallback_cpu_clk_count = 0u32;
    let mut found_disk1 = false;
    let mut found_gpu_name = String::new();

    snap.gpu_hotspot_temp = None;
    snap.ram_temp = None;
    snap.vrm_temp = None;

    for s in sensors {
        let dev_upper = s.device_name.to_uppercase();
        if dev_upper.contains("NVIDIA")
            || dev_upper.contains("RADEON")
            || dev_upper.contains("GEFORCE")
            || dev_upper.contains("RTX")
            || dev_upper.contains("GTX")
            || dev_upper.contains("RX ")
            || dev_upper.contains("ARC")
        {
            found_gpu_name = s.device_name.clone();
            break;
        }
    }
    if !found_gpu_name.is_empty() {
        snap.gpu_name = found_gpu_name.clone();
    }

    for s in sensors {
        let t = s.name.as_str();
        let t_upper = t.to_ascii_uppercase();
        let dev = s.device_name.as_str();
        let dev_upper = dev.to_ascii_uppercase();

        let is_gpu_dev = (!found_gpu_name.is_empty() && dev == found_gpu_name)
            || dev_upper.contains("GPU")
            || dev_upper.contains("NVIDIA")
            || dev_upper.contains("RADEON");

        let is_ram_dev = dev_upper.contains("DIMM")
            || dev_upper.contains("DDR")
            || dev_upper.contains("DRAM")
            || dev_upper.contains("SPD");

        match s.class {
            SensorClass::Temperature => {
                // 1. VRM sensors on motherboard / SuperIO
                if t_upper.contains("VRM")
                    || t_upper.contains("VR MOS")
                    || t_upper.contains("VRMOS")
                    || t_upper.contains("VR VCC")
                    || t_upper.contains("VR LOOP")
                    || t_upper.contains("VSOC")
                    || t_upper == "MOS"
                {
                    if snap.vrm_temp.is_none() || t_upper.contains("VRM") || t_upper.contains("MOS") {
                        snap.vrm_temp = Some(s.value);
                    }
                    continue;
                }

                // 2. RAM DIMM / DDR temperature sensors (non-GPU)
                if !is_gpu_dev
                    && (is_ram_dev
                        || t_upper.contains("DIMM")
                        || t_upper.contains("DDR")
                        || t_upper.contains("DRAM")
                        || (t_upper.contains("MEMORY") && !t_upper.contains("GPU")))
                {
                    if snap.ram_temp.is_none() {
                        snap.ram_temp = Some(s.value);
                    }
                    continue;
                }

                // 3. GPU Hotspot (optional)
                if is_gpu_dev
                    && (t_upper.contains("HOT SPOT")
                        || t_upper.contains("HOTSPOT")
                        || t_upper.contains("JUNCTION"))
                {
                    snap.gpu_hotspot_temp = Some(s.value);
                    continue;
                }

                // 4. GPU Core / Edge temperature
                if t == "GPU"
                    || (is_gpu_dev && (t.contains("Core") || t == "Edge" || t_upper == "GPU"))
                {
                    if t == "GPU" || t == "Edge" || snap.gpu_temp <= 0.0 {
                        snap.gpu_temp = s.value;
                    }
                    continue;
                }

                // 5. CPU Package / Tctl / Core temperature
                if t == "Package" || t.contains("Tctl") || t.contains("Tdie") {
                    snap.cpu_temp = s.value;
                } else if !is_gpu_dev && t == "Core" && snap.cpu_temp <= 0.0 {
                    snap.cpu_temp = s.value;
                } else if t == "Assembly" || t.contains("Assembly") || t == "Global" {
                    if !found_disk1 {
                        snap.disk_temp = s.value;
                        found_disk1 = true;
                    } else {
                        snap.disk_temp2 = s.value;
                    }
                }
            }
            SensorClass::Utilization => {
                if t.contains("Processor") {
                    snap.cpu_load = s.value.clamp(0.0, 100.0);
                } else if t == "GPU" || (is_gpu_dev && t == "GPU") {
                    snap.gpu_load = s.value.clamp(0.0, 100.0);
                } else if t == "Dedicated Memory" {
                    snap.gpu_mem_load = s.value.clamp(0.0, 100.0);
                } else if t == "Physical Memory Load" || t == "System Memory Load" || t == "Memory" {
                    if s.unit == "%" || s.value <= 100.0 {
                        snap.ram_usage_pct = s.value.clamp(0.0, 100.0);
                    } else {
                        snap.ram_usage_gb = s.value / 1024.0;
                    }
                }
            }
            SensorClass::ClockSpeed => {
                if t.contains("P-Core #") {
                    cpu_clk_sum += s.value;
                    cpu_clk_count += 1;
                } else if t.contains("Core #") && !t.contains("E-Core #") && !t.contains("P-Core #") {
                    fallback_cpu_clk += s.value;
                    fallback_cpu_clk_count += 1;
                } else if t.contains("Graphics") {
                    snap.gpu_clock_mhz = s.value;
                } else if t == "Memory" && is_gpu_dev {
                    // GPU VRAM clock; skip system RAM override
                } else if t == "Memory" {
                    snap.ram_clock_mhz = s.value;
                }
            }
            SensorClass::Voltage => {
                if t == "CPU VCORE" || t == "VCORE" || t == "CPU Core Input" {
                    snap.cpu_voltage = s.value;
                } else if t.contains("VID (Max)") && snap.cpu_voltage <= 0.0 {
                    snap.cpu_voltage = s.value;
                } else if t.contains("GPU") && !t.contains("CPU") {
                    snap.gpu_voltage = s.value;
                }
            }
            SensorClass::Power => {
                if t == "Package" || (t.contains("Package") && !is_gpu_dev) {
                    snap.cpu_power_w = s.value;
                } else if t == "GPU" || t.contains("Total Board") {
                    snap.gpu_power_w = s.value;
                }
            }
            SensorClass::Fan => {
                if t.contains("CPU") || t.contains("FANIN") {
                    if snap.cpu_fan_rpm <= 0.0 || t.contains("CPU") {
                        snap.cpu_fan_rpm = s.value;
                    }
                }
                if t.contains("System") || t.contains("SYSFANIN") || t.contains("Case") {
                    snap.sys_fan_rpm = s.value;
                }
            }
        }
    }

    if cpu_clk_count > 0 {
        snap.cpu_clock_mhz = cpu_clk_sum / cpu_clk_count as f32;
    } else if fallback_cpu_clk_count > 0 {
        snap.cpu_clock_mhz = fallback_cpu_clk / fallback_cpu_clk_count as f32;
    }

    if snap.ram_usage_pct <= 0.0 && snap.ram_total_mb > 0 && snap.ram_usage_gb > 0.0 {
        snap.ram_usage_pct =
            ((snap.ram_usage_gb * 1024.0) / snap.ram_total_mb as f32 * 100.0).clamp(0.0, 100.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_temp(dev: &str, name: &str, value: f32) -> RawSensor {
        RawSensor {
            device_name: dev.to_string(),
            class: SensorClass::Temperature,
            sensor_id: 0,
            name: name.to_string(),
            unit: "°C".to_string(),
            value,
            min_value: value,
            max_value: value,
        }
    }

    #[test]
    fn classify_temperature_channels_cpu_gpu_hotspot_ram_vrm() {
        let mut snap = TelemetrySnapshot::default();
        let sensors = vec![
            mk_temp("AMD Ryzen 7 9800X3D", "Package", 58.6),
            mk_temp("AMD Radeon RX 9070 XT", "GPU", 47.2),
            mk_temp("AMD Radeon RX 9070 XT", "GPU Hot Spot", 63.4),
            mk_temp("Nuvoton NCT6799D", "VR MOS", 44.0),
            mk_temp("Corsair DDR5 DIMM #0", "Temperature", 38.7),
            mk_temp("NVMe SSD", "Assembly", 35.1),
        ];

        classify_cpuid_sensors(&mut snap, &sensors);
        assert!((snap.cpu_temp - 58.6).abs() < 0.01);
        assert!((snap.gpu_temp - 47.2).abs() < 0.01);
        assert_eq!(snap.gpu_hotspot_temp, Some(63.4));
        assert_eq!(snap.vrm_temp, Some(44.0));
        assert_eq!(snap.ram_temp, Some(38.7));
        assert!((snap.disk_temp - 35.1).abs() < 0.01);

        assert_eq!(snap.format_key("GPUHotspot", 100).as_deref(), Some("63"));
        assert_eq!(snap.format_key("VRMTemp", 100).as_deref(), Some("44"));
        assert_eq!(snap.format_key("MemoryTemp", 100).as_deref(), Some("39"));
    }

    #[test]
    fn missing_hotspot_ram_vrm_formats_cleanly_as_dashes() {
        let mut snap = TelemetrySnapshot::default();
        let sensors = vec![
            mk_temp("Intel Core i7", "Package", 50.0),
            mk_temp("NVIDIA RTX 4080", "GPU", 41.0),
        ];
        classify_cpuid_sensors(&mut snap, &sensors);
        assert!(snap.gpu_hotspot_temp.is_none());
        assert!(snap.ram_temp.is_none());
        assert!(snap.vrm_temp.is_none());
        assert_eq!(snap.format_key("GPUHotspot", 100).as_deref(), Some("--"));
        assert_eq!(snap.format_key("VRMTemp", 100).as_deref(), Some("--"));
        assert_eq!(snap.format_key("MemoryTemp", 100).as_deref(), Some("--"));
    }
}
