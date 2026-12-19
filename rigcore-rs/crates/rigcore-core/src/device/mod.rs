pub mod aio_hid;
pub mod coolmoon_hub;
pub mod dls_serial;
pub mod manager;
pub mod ms9132;
pub mod turbojpeg;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceNameEnum {
    DN395,
    DN339,
    DN916,
    DN112,
    DN1188,
    DN667,
    DN1036,
    DN145,
    DNNone,
}

impl DeviceNameEnum {
    pub fn display_label(&self) -> &'static str {
        match self {
            DeviceNameEnum::DN395 => "3.95\" (480×480)",
            DeviceNameEnum::DN339 => "3.39\" DS339 (360×960)",
            DeviceNameEnum::DN916 => "9.16\" DS916 (1920×462)",
            DeviceNameEnum::DN112 => "11.2\" Skyline (1920×140)",
            DeviceNameEnum::DN1188 => "11.88\" (1480×320)",
            DeviceNameEnum::DN667 => "6.67\" FHD+ (1080×2400)",
            DeviceNameEnum::DN1036 => "10.36\" (1600×720)",
            DeviceNameEnum::DN145 => "14.5\" (2560×720)",
            DeviceNameEnum::DNNone => "Custom / Legacy",
        }
    }
}

/// Match panel dimensions `(w, h)` or `(h, w)` to `DeviceNameEnum` (`qsbTools.GetDeviceNameBySize`).
pub fn get_device_name_by_size(w: u32, h: u32) -> DeviceNameEnum {
    let pair = (w.min(h), w.max(h));
    match pair {
        (480, 480) => DeviceNameEnum::DN395,
        (376, 960) | (360, 960) => DeviceNameEnum::DN339,
        (462, 1920) => DeviceNameEnum::DN916,
        (140, 1920) => DeviceNameEnum::DN112,
        (320, 1480) => DeviceNameEnum::DN1188,
        (1080, 2400) => DeviceNameEnum::DN667,
        (720, 1600) => DeviceNameEnum::DN1036,
        (720, 2560) => DeviceNameEnum::DN145,
        _ => DeviceNameEnum::DNNone,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    SerialCdc,
    Ms9132,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrientationRule {
    pub swap_canvas: bool,
    pub default_rotation_deg: u16,
}

/// Compute canvas W/H swap (`DisplayContentSetting`) and hardware rotation (`GetDisplayRa`)
/// directly from `SNCode` prefix and transport backend.
pub fn compute_orientation_rule(sn_code: &str, transport: TransportKind) -> OrientationRule {
    let upper = sn_code.to_ascii_uppercase();
    let is_a = upper.contains("VMAXA");
    let is_b = upper.contains("VMAXB");
    let is_c = upper.contains("VMAXC");
    let is_d = upper.contains("VMAXD");

    match transport {
        TransportKind::SerialCdc => {
            let swap_canvas = !is_d;
            let default_rotation_deg = if is_a {
                180
            } else if is_b {
                270
            } else if is_c {
                0
            } else if is_d {
                90
            } else {
                0
            };
            OrientationRule {
                swap_canvas,
                default_rotation_deg,
            }
        }
        TransportKind::Ms9132 => {
            let swap_canvas = !is_b && !is_d;
            let default_rotation_deg = if is_a {
                0
            } else if is_b {
                90
            } else if is_c {
                180
            } else if is_d {
                270
            } else {
                0
            };
            OrientationRule {
                swap_canvas,
                default_rotation_deg,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DisplayDeviceInfo {
    pub id: String,
    pub port_or_handle: String,
    pub sn_code: String,
    pub model: DeviceNameEnum,
    pub transport: TransportKind,
    pub panel_width: u32,
    pub panel_height: u32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub default_rotation_deg: u16,
    pub can_switch_model: bool,
}

impl DisplayDeviceInfo {
    pub fn canvas_dimensions(&self) -> (u32, u32) {
        (self.canvas_width, self.canvas_height)
    }
}

/// Unified backend trait ready for any future Jonsbo display transport.
pub trait DisplayBackend: Send {
    fn is_connected(&self) -> bool;
    fn reconnect(&mut self) -> Result<(), String>;
    fn set_brightness(&mut self, brightness: u8) -> Result<(), String>;
    fn set_power(&mut self, on: bool, restore_brightness: u8) -> Result<(), String>;
    fn send_panel_bgra(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        jpeg_quality: u8,
    ) -> Result<usize, String>;
    fn send_panel_bgra_with_hb(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        jpeg_quality: u8,
        _hb: Option<&std::sync::Arc<crate::system::WorkerHeartbeat>>,
    ) -> Result<usize, String> {
        self.send_panel_bgra(panel_bgra, width, height, jpeg_quality)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_mapping_covers_all_models() {
        assert_eq!(get_device_name_by_size(462, 1920), DeviceNameEnum::DN916);
        assert_eq!(get_device_name_by_size(1920, 462), DeviceNameEnum::DN916);
        assert_eq!(get_device_name_by_size(360, 960), DeviceNameEnum::DN339);
        assert_eq!(get_device_name_by_size(376, 960), DeviceNameEnum::DN339);
        assert_eq!(get_device_name_by_size(480, 480), DeviceNameEnum::DN395);
        assert_eq!(get_device_name_by_size(1920, 140), DeviceNameEnum::DN112);
        assert_eq!(get_device_name_by_size(1480, 320), DeviceNameEnum::DN1188);
        assert_eq!(get_device_name_by_size(1080, 2400), DeviceNameEnum::DN667);
        assert_eq!(get_device_name_by_size(1600, 720), DeviceNameEnum::DN1036);
        assert_eq!(get_device_name_by_size(2560, 720), DeviceNameEnum::DN145);
    }

    #[test]
    fn orientation_matrix_matches_spec() {
        assert_eq!(
            compute_orientation_rule("VMAXA123", TransportKind::SerialCdc),
            OrientationRule { swap_canvas: true, default_rotation_deg: 180 }
        );
        assert_eq!(
            compute_orientation_rule("VMAXB160462*1920S", TransportKind::SerialCdc),
            OrientationRule { swap_canvas: true, default_rotation_deg: 270 }
        );
        assert_eq!(
            compute_orientation_rule("VMAXC123", TransportKind::SerialCdc),
            OrientationRule { swap_canvas: true, default_rotation_deg: 0 }
        );
        assert_eq!(
            compute_orientation_rule("VMAXD123", TransportKind::SerialCdc),
            OrientationRule { swap_canvas: false, default_rotation_deg: 90 }
        );
        assert_eq!(
            compute_orientation_rule("VMAXB05", TransportKind::Ms9132),
            OrientationRule { swap_canvas: false, default_rotation_deg: 90 }
        );
    }
}
