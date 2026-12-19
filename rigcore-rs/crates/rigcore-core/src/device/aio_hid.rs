use chrono::{Datelike, Local, Timelike};
use hidapi::{HidApi, HidDevice};
use thiserror::Error;

use crate::telemetry::TelemetrySnapshot;

pub const AIO_HID_VID: u16 = 0x5131; // 20785
pub const AIO_HID_PID: u16 = 0x2007; // 8199

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AioDisplayMode {
    Temperature = 0,
    Load = 1,
    AutoCycle = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AioTarget {
    Cpu = 0,
    Gpu = 1,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AioCoolerConfig {
    pub enabled: bool,
    pub fahrenheit: bool,
    pub mode: AioDisplayMode,
    pub target: AioTarget,
    pub cycle_interval_sec: u8,
    pub poll_interval_ms: u64,
}

impl Default for AioCoolerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            fahrenheit: false,
            mode: AioDisplayMode::Temperature,
            target: AioTarget::Cpu,
            cycle_interval_sec: 5,
            poll_interval_ms: 500,
        }
    }
}

#[derive(Debug, Error)]
pub enum AioHidError {
    #[error("Không tìm thấy Block Tản AIO HID (VID_5131&PID_2007)")]
    NotFound,
    #[error("Lỗi HID API: {0}")]
    Hid(#[from] hidapi::HidError),
}

pub struct AioHidDriver {
    device: Option<HidDevice>,
    device_path: String,
}

impl AioHidDriver {
    pub fn new() -> Self {
        Self {
            device: None,
            device_path: String::new(),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.device.is_some()
    }

    pub fn device_path(&self) -> &str {
        &self.device_path
    }

    pub fn is_present_on_bus() -> Option<String> {
        let api = HidApi::new().ok()?;
        for info in api.device_list() {
            if info.vendor_id() == AIO_HID_VID && info.product_id() == AIO_HID_PID {
                return Some(info.path().to_string_lossy().into_owned());
            }
        }
        None
    }

    pub fn connect(&mut self) -> Result<(), AioHidError> {
        self.device = None;
        let api = HidApi::new()?;
        for info in api.device_list() {
            if info.vendor_id() == AIO_HID_VID && info.product_id() == AIO_HID_PID {
                let path = info.path().to_string_lossy().into_owned();
                let dev = info.open_device(&api)?;
                self.device_path = path;
                self.device = Some(dev);
                return Ok(());
            }
        }
        Err(AioHidError::NotFound)
    }

    pub fn disconnect(&mut self) {
        self.device = None;
    }

    pub fn send_metrics(
        &mut self,
        snap: &TelemetrySnapshot,
        cfg: &AioCoolerConfig,
    ) -> Result<(), AioHidError> {
        if self.device.is_none() {
            self.connect()?;
        }
        let now = Local::now();
        let report = build_64_byte_report_at(snap, cfg, now);
        let Some(ref dev) = self.device else {
            return Err(AioHidError::NotFound);
        };
        match dev.write(&report) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.device = None;
                Err(AioHidError::Hid(e))
            }
        }
    }
}

impl Default for AioHidDriver {
    fn default() -> Self {
        Self::new()
    }
}

pub fn build_64_byte_report(snap: &TelemetrySnapshot, cfg: &AioCoolerConfig) -> [u8; 64] {
    build_64_byte_report_at(snap, cfg, Local::now())
}

/// Build the exact 64-byte HID Output Report specified in `AIO_COOLER_GUIDE.md`.
pub fn build_64_byte_report_at(
    snap: &TelemetrySnapshot,
    cfg: &AioCoolerConfig,
    now: chrono::DateTime<Local>,
) -> [u8; 64] {
    let mut data = [0u8; 64];

    // 0..3: Fixed header
    data[0] = 0x01; // Report ID
    data[1] = 0x00;
    data[2] = 0x01;
    data[3] = 0x02;

    // CPU Temp with safety fallback 42.0°C (prevents firmware blanking/00 error)
    let raw_cpu_temp = if snap.cpu_temp <= 0.0 || !snap.cpu_temp.is_finite() {
        42.0
    } else {
        snap.cpu_temp
    };
    let cpu_temp = if cfg.fahrenheit {
        raw_cpu_temp * 9.0 / 5.0 + 32.0
    } else {
        raw_cpu_temp
    };
    let cpu_floor = cpu_temp.floor().clamp(0.0, 255.0) as i32;
    let cpu_int = if cfg.fahrenheit {
        ((cpu_floor + 128) & 0xFF) as u8
    } else {
        cpu_floor as u8
    };
    let cpu_dec = ((cpu_temp - cpu_temp.floor()) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;

    data[4] = cpu_int;
    data[5] = cpu_dec;
    data[6] = u8::from(cfg.fahrenheit);
    data[7] = snap.cpu_load.clamp(0.0, 100.0) as u8;

    // CPU Power
    let cpu_power_w = snap.cpu_power_w.clamp(0.0, 999.0);
    let cpu_power_int = cpu_power_w as i32;
    data[8] = (cpu_power_int % 100) as u8;
    data[9] = ((cpu_power_w - cpu_power_int as f32) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;

    // CPU Clock & VID
    let cpu_clk = snap.cpu_clock_mhz.clamp(0.0, 9999.0) as i32;
    data[10] = (cpu_clk / 100) as u8;
    data[11] = (cpu_clk % 100) as u8;

    let cpu_vid = (snap.cpu_voltage * 100.0).clamp(0.0, 9999.0) as i32;
    data[12] = (cpu_vid / 100) as u8;
    data[13] = (cpu_vid % 100) as u8;

    // GPU Temp (fallback 40.0°C)
    let raw_gpu_temp = if snap.gpu_temp <= 0.0 || !snap.gpu_temp.is_finite() {
        40.0
    } else {
        snap.gpu_temp
    };
    let gpu_temp = if cfg.fahrenheit {
        raw_gpu_temp * 9.0 / 5.0 + 32.0
    } else {
        raw_gpu_temp
    };
    let gpu_floor = gpu_temp.floor().clamp(0.0, 255.0) as i32;
    let gpu_int = if cfg.fahrenheit {
        ((gpu_floor + 128) & 0xFF) as u8
    } else {
        gpu_floor as u8
    };
    let gpu_dec = ((gpu_temp - gpu_temp.floor()) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;

    data[14] = gpu_int;
    data[15] = gpu_dec;
    data[16] = u8::from(cfg.fahrenheit);
    data[17] = snap.gpu_load.clamp(0.0, 100.0) as u8;

    let gpu_power_w = snap.gpu_power_w.clamp(0.0, 999.0);
    let gpu_power_int = gpu_power_w as i32;
    data[18] = (gpu_power_int % 100) as u8;
    data[19] = 0x00;

    let gpu_clk = snap.gpu_clock_mhz.clamp(0.0, 9999.0) as i32;
    data[20] = (gpu_clk / 100) as u8;
    data[21] = (gpu_clk % 100) as u8;

    // Fans
    let cpu_fan = snap.cpu_fan_rpm.clamp(0.0, 9999.0) as i32;
    data[22] = (cpu_fan / 100) as u8;
    data[23] = (cpu_fan % 100) as u8;

    let case_fan = snap.sys_fan_rpm.clamp(0.0, 9999.0) as i32;
    data[24] = (case_fan / 100) as u8;
    data[25] = (case_fan % 100) as u8;

    // System Date & Time
    let year = now.year();
    data[26] = (year / 100) as u8;
    data[27] = (year % 100) as u8;
    data[28] = now.month() as u8;
    data[29] = now.day() as u8;
    data[30] = now.hour() as u8;
    data[31] = now.minute() as u8;
    data[32] = now.second() as u8;
    data[33] = now.weekday().num_days_from_sunday() as u8;

    // RAM % & >100W overflow bytes
    data[34] = snap.ram_usage_pct.clamp(0.0, 100.0) as u8;
    data[35] = (cpu_power_int / 100) as u8;
    data[36] = (gpu_power_int / 100) as u8;

    // Mode flags
    let mode_u8 = cfg.mode as u8;
    data[37] = mode_u8;
    data[38] = cfg.cycle_interval_sec.max(1);
    data[39] = cfg.target as u8;
    data[40] = match cfg.mode {
        AioDisplayMode::Temperature => 1,
        AioDisplayMode::Load => 2,
        AioDisplayMode::AutoCycle => 15,
    };
    data[41] = mode_u8;
    data[42] = mode_u8;

    // Decimals for load percentages
    data[49] = ((snap.cpu_load - snap.cpu_load.floor()) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;
    data[50] = ((snap.gpu_load - snap.gpu_load.floor()) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;
    data[51] = ((snap.ram_usage_pct - snap.ram_usage_pct.floor()) * 100.0)
        .round()
        .clamp(0.0, 99.0) as u8;

    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn report_64_bytes_celsius_and_fallback() {
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 0.0; // triggers 42.0 safety fallback
        snap.cpu_load = 35.8;
        snap.cpu_power_w = 165.4;
        snap.cpu_clock_mhz = 4600.0;
        snap.cpu_voltage = 1.25;
        snap.gpu_temp = 55.5;
        snap.gpu_load = 20.25;
        snap.gpu_power_w = 280.0;
        snap.gpu_clock_mhz = 2100.0;
        snap.cpu_fan_rpm = 1850.0;
        snap.sys_fan_rpm = 1200.0;
        snap.ram_usage_pct = 52.0;

        let cfg = AioCoolerConfig {
            enabled: true,
            fahrenheit: false,
            mode: AioDisplayMode::AutoCycle,
            target: AioTarget::Cpu,
            cycle_interval_sec: 5,
            poll_interval_ms: 500,
        };

        let dt = Local.with_ymd_and_hms(2026, 11, 21, 16, 40, 15).unwrap();
        let r = build_64_byte_report_at(&snap, &cfg, dt);

        assert_eq!(&r[0..4], &[0x01, 0x00, 0x01, 0x02]);
        assert_eq!(r[4], 42); // fallback
        assert_eq!(r[5], 0);
        assert_eq!(r[6], 0);
        assert_eq!(r[7], 35);
        assert_eq!(r[8], 65); // 165 % 100
        assert_eq!(r[35], 1); // 165 / 100
        assert_eq!(r[10], 46);
        assert_eq!(r[11], 0);
        assert_eq!(r[12], 1);
        assert_eq!(r[13], 25);
        assert_eq!(r[14], 55);
        assert_eq!(r[15], 50);
        assert_eq!(r[18], 80); // 280 % 100
        assert_eq!(r[36], 2); // 280 / 100
        assert_eq!(r[22], 18);
        assert_eq!(r[23], 50);
        assert_eq!(r[24], 12);
        assert_eq!(r[25], 0);
        assert_eq!(&r[26..34], &[20, 26, 11, 21, 16, 40, 15, 6]); // Sat=6
        assert_eq!(r[34], 52);
        assert_eq!(r[37], 2);
        assert_eq!(r[38], 5);
        assert_eq!(r[40], 15); // DarkFlash mask for AutoCycle
        assert_eq!(r[49], 80);
    }

    #[test]
    fn report_64_bytes_fahrenheit_offset() {
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_temp = 50.0; // 122 F -> (122 + 128) & 0xFF = 250
        snap.gpu_temp = f32::NAN; // fallback 40C = 104F -> (104 + 128) & 0xFF = 232
        let cfg = AioCoolerConfig {
            fahrenheit: true,
            ..Default::default()
        };
        let dt = Local.with_ymd_and_hms(2026, 1, 4, 8, 0, 0).unwrap();
        let r = build_64_byte_report_at(&snap, &cfg, dt);
        assert_eq!(r[4], 250);
        assert_eq!(r[6], 1);
        assert_eq!(r[14], 232);
        assert_eq!(r[16], 1);
        assert_eq!(r[33], 0); // Sunday = 0
    }
}
