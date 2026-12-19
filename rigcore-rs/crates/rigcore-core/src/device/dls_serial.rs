use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use regex::Regex;
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use thiserror::Error;

use crate::system::{log_warn, WorkerHeartbeat, WorkerPhase};

use super::{compute_orientation_rule, get_device_name_by_size, DeviceNameEnum, OrientationRule, TransportKind};

/// USB Serial CDC Hardware IDs from `DLSDeviceMonitor.cs`
pub const JONSBO_SERIAL_VID: u16 = 0x33C3; // 13251
pub const JONSBO_SERIAL_PIDS: &[u16] = &[
    0x7788, // 30600
    0xF101, // 61697 (User's DS916)
    0x0E02, // 3586
    0xF102, // 61698
];

/// Wire commands from `DLSDevice.cs` and `DeviceDetailsViewModel.cs`
pub const CMD_SNID: [u8; 4] = [0xF0, 0xA5, 0x5A, 0x0F];

pub fn build_brightness_cmd(brightness: u8) -> [u8; 5] {
    [0xAA, 0xBB, brightness.min(100), 0xCC, 0xDD]
}

pub fn build_switch_model_cmd(on: bool) -> [u8; 5] {
    [0xCC, 0xDD, u8::from(on), 0xEE, 0xFF]
}

#[derive(Debug, Error)]
pub enum SerialDeviceError {
    #[error("Không mở được cổng {port}: {source}")]
    OpenFailed {
        port: String,
        #[source]
        source: serialport::Error,
    },
    #[error("Lỗi I/O cổng nối tiếp: {0}")]
    Io(#[from] std::io::Error),
    #[error("Thiết bị không trả về mã SN hợp lệ (phản hồi: {0:?})")]
    InvalidIdentity(String),
}

#[derive(Debug, Clone)]
pub struct DiscoveredSerialPort {
    pub port_name: String,
    pub vid: u16,
    pub pid: u16,
    pub pnp_id: String,
    pub rev: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSerialIdentity {
    pub sn_code: String,
    pub model_prefix: String,
    pub panel_width: u32,
    pub panel_height: u32,
    pub device_model: DeviceNameEnum,
    pub orientation: OrientationRule,
}

/// Scan Windows COM ports matching `VID_33C3` and known Jonsbo CDC PIDs.
pub fn scan_serial_ports() -> Vec<DiscoveredSerialPort> {
    let mut found = Vec::new();
    let Ok(ports) = serialport::available_ports() else {
        return found;
    };

    for p in ports {
        if let serialport::SerialPortType::UsbPort(info) = p.port_type {
            if info.vid == JONSBO_SERIAL_VID && JONSBO_SERIAL_PIDS.contains(&info.pid) {
                let pnp_id = info.serial_number.clone().unwrap_or_default();
                let rev = extract_rev(&pnp_id);
                found.push(DiscoveredSerialPort {
                    port_name: p.port_name,
                    vid: info.vid,
                    pid: info.pid,
                    pnp_id,
                    rev,
                });
            }
        }
    }
    found
}

fn extract_rev(pnp_or_serial: &str) -> Option<u32> {
    let re = Regex::new(r"(?i)REV_(\d+)").ok()?;
    re.captures(pnp_or_serial)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

/// Parse SN string returned by `F0 A5 5A 0F` (`DLSDevice.cs` `L3290-3460`).
/// Ignores responses containing `"Touch"`.
pub fn parse_serial_identity(raw: &str) -> Option<ParsedSerialIdentity> {
    let cleaned = raw.trim_matches(|c: char| c == '\0' || c == '\r' || c == '\n' || c.is_whitespace());
    if cleaned.is_empty() || cleaned.to_ascii_lowercase().contains("touch") {
        return None;
    }

    let sn_code: String = cleaned.chars().take(26).collect();
    // Format examples: `VMAXB160462*1920S000000000`, `VMAXA020480*0480S...`, `...0360*0960C...`
    let re = Regex::new(r"(\d{4})\*(\d+)[SC]").ok()?;
    let caps = re.captures(&sn_code)?;
    let panel_width = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let panel_height = caps.get(2)?.as_str().parse::<u32>().ok()?;
    if panel_width == 0 || panel_height == 0 {
        return None;
    }

    let model_prefix: String = sn_code.chars().take(7).collect::<String>().to_ascii_uppercase();
    let device_model = get_device_name_by_size(panel_width, panel_height);
    let orientation = compute_orientation_rule(&sn_code, TransportKind::SerialCdc);

    Some(ParsedSerialIdentity {
        sn_code,
        model_prefix,
        panel_width,
        panel_height,
        device_model,
        orientation,
    })
}

pub struct DlsSerialBackend {
    port_info: DiscoveredSerialPort,
    identity: ParsedSerialIdentity,
    port: Option<Box<dyn SerialPort>>,
    consecutive_errors: u32,
}

impl DlsSerialBackend {
    pub fn connect(port_info: DiscoveredSerialPort) -> Result<Self, SerialDeviceError> {
        let mut port = serialport::new(&port_info.port_name, 9600)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::One)
            .flow_control(FlowControl::None)
            .timeout(Duration::from_millis(500))
            .open()
            .map_err(|source| SerialDeviceError::OpenFailed {
                port: port_info.port_name.clone(),
                source,
            })?;

        // Essential for CDC MCU to recognize host connection (`DLSDevice.cs:5772`)
        let _ = port.write_data_terminal_ready(true);
        let _ = port.clear(serialport::ClearBuffer::All);

        let identity = query_identity(&mut *port)?;
        Ok(Self {
            port_info,
            identity,
            port: Some(port),
            consecutive_errors: 0,
        })
    }

    pub fn identity(&self) -> &ParsedSerialIdentity {
        &self.identity
    }

    pub fn port_info(&self) -> &DiscoveredSerialPort {
        &self.port_info
    }

    pub fn can_switch_model(&self) -> bool {
        self.port_info.pid == 0x0E02
    }

    pub fn is_connected(&self) -> bool {
        self.port.is_some()
    }

    pub fn disconnect(&mut self) {
        self.port = None;
    }

    pub fn reconnect(&mut self) -> Result<(), SerialDeviceError> {
        self.disconnect();
        let reopened = Self::connect(self.port_info.clone())?;
        self.port = reopened.port;
        self.identity = reopened.identity;
        self.consecutive_errors = 0;
        Ok(())
    }

    pub fn set_brightness(&mut self, brightness: u8) -> Result<(), SerialDeviceError> {
        let cmd = build_brightness_cmd(brightness);
        self.write_all_checked(&cmd, None)
    }

    pub fn set_power(&mut self, on: bool, restore_brightness: u8) -> Result<(), SerialDeviceError> {
        if self.can_switch_model() {
            let cmd = build_switch_model_cmd(on);
            self.write_all_checked(&cmd, None)?;
        }
        if on {
            self.set_brightness(restore_brightness)
        } else {
            self.set_brightness(0)
        }
    }

    /// Stream raw baseline JFIF JPEG bytes directly to CDC port (`DLSDevice.cs`).
    pub fn send_jpeg_frame(&mut self, jpeg_bytes: &[u8]) -> Result<(), SerialDeviceError> {
        self.write_all_checked(jpeg_bytes, None)
    }

    pub fn send_jpeg_frame_with_hb(
        &mut self,
        jpeg_bytes: &[u8],
        hb: Option<&Arc<WorkerHeartbeat>>,
    ) -> Result<(), SerialDeviceError> {
        self.write_all_checked(jpeg_bytes, hb)
    }

    fn write_all_checked(
        &mut self,
        bytes: &[u8],
        hb: Option<&Arc<WorkerHeartbeat>>,
    ) -> Result<(), SerialDeviceError> {
        let Some(ref mut port) = self.port else {
            return Err(SerialDeviceError::Io(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Serial port is closed",
            )));
        };

        let write_res = {
            let _g = hb.map(|h| h.enter_phase(WorkerPhase::SerialWrite));
            port.write_all(bytes)
        };

        let flush_res = match write_res {
            Ok(()) => {
                let _g = hb.map(|h| h.enter_phase(WorkerPhase::SerialFlush));
                port.flush()
            }
            Err(e) => Err(e),
        };

        match flush_res {
            Ok(()) => {
                self.consecutive_errors = 0;
                Ok(())
            }
            Err(e) => {
                self.consecutive_errors += 1;
                log_warn(format!(
                    "Lỗi ghi cổng {} (lần {}, kind={:?}): {}",
                    self.port_info.port_name,
                    self.consecutive_errors,
                    e.kind(),
                    e
                ));
                if self.consecutive_errors >= 3 || e.kind() != std::io::ErrorKind::TimedOut {
                    log_warn(format!(
                        "Đóng cổng {} để tự kết nối lại sau lỗi I/O",
                        self.port_info.port_name
                    ));
                    self.port = None;
                }
                Err(SerialDeviceError::Io(e))
            }
        }
    }
}

fn query_identity(port: &mut dyn SerialPort) -> Result<ParsedSerialIdentity, SerialDeviceError> {
    let mut last_raw = String::new();
    for _attempt in 0..3 {
        port.write_all(&CMD_SNID)?;
        port.flush()?;
        std::thread::sleep(Duration::from_millis(300));

        let mut buf = [0u8; 256];
        let mut collected = Vec::new();
        for _ in 0..4 {
            match port.read(&mut buf) {
                Ok(n) if n > 0 => {
                    collected.extend_from_slice(&buf[..n]);
                    if collected.len() >= 20 {
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
                Err(e) => return Err(SerialDeviceError::Io(e)),
            }
        }

        let raw = String::from_utf8_lossy(&collected).to_string();
        if let Some(id) = parse_serial_identity(&raw) {
            return Ok(id);
        }
        last_raw = raw;
    }

    Err(SerialDeviceError::InvalidIdentity(last_raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ds916_identity_vmaxb() {
        let id = parse_serial_identity("VMAXB160462*1920S000000000\0\r\n").unwrap();
        assert_eq!(id.sn_code, "VMAXB160462*1920S000000000");
        assert_eq!(id.model_prefix, "VMAXB16");
        assert_eq!(id.panel_width, 462);
        assert_eq!(id.panel_height, 1920);
        assert_eq!(id.device_model, DeviceNameEnum::DN916);
        assert!(id.orientation.swap_canvas);
        assert_eq!(id.orientation.default_rotation_deg, 270);
    }

    #[test]
    fn parse_ds339_and_square_identities() {
        let ds339 = parse_serial_identity("VMAXA230360*0960C001").unwrap();
        assert_eq!(ds339.panel_width, 360);
        assert_eq!(ds339.panel_height, 960);
        assert_eq!(ds339.device_model, DeviceNameEnum::DN339);
        assert!(ds339.orientation.swap_canvas);
        assert_eq!(ds339.orientation.default_rotation_deg, 180);

        let sq = parse_serial_identity("VMAXD050480*0480S999").unwrap();
        assert_eq!(sq.panel_width, 480);
        assert_eq!(sq.panel_height, 480);
        assert_eq!(sq.device_model, DeviceNameEnum::DN395);
        assert!(!sq.orientation.swap_canvas);
        assert_eq!(sq.orientation.default_rotation_deg, 90);
    }

    #[test]
    fn rejects_touch_noise_in_snid() {
        assert!(parse_serial_identity("Touch:123,456").is_none());
        assert!(parse_serial_identity("").is_none());
    }

    #[test]
    fn serial_wire_commands_exact_bytes() {
        assert_eq!(CMD_SNID, [0xF0, 0xA5, 0x5A, 0x0F]);
        assert_eq!(build_brightness_cmd(80), [0xAA, 0xBB, 0x50, 0xCC, 0xDD]);
        assert_eq!(build_brightness_cmd(150), [0xAA, 0xBB, 100, 0xCC, 0xDD]);
        assert_eq!(build_switch_model_cmd(true), [0xCC, 0xDD, 0x01, 0xEE, 0xFF]);
        assert_eq!(build_switch_model_cmd(false), [0xCC, 0xDD, 0x00, 0xEE, 0xFF]);
    }
}
