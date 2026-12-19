use hidapi::{HidApi, HidDevice};

use super::config::{LedColor, LedEffectMode};
use super::{LedBackend, LedDeviceInfo, LedDeviceRole, LedError, LedTransportKind};

pub const COLORFUL_VID: u16 = 0x2F4C;
pub const COLORFUL_PID: u16 = 0x1018;
pub const TARGET_USAGE_PAGE: u16 = 0xFF01;
pub const TARGET_INTERFACE: i32 = 2;
pub const MAX_LEDS: usize = 200;
pub const LEDS_PER_PACKET: usize = 20;
pub const WINDOW_COUNT: usize = MAX_LEDS / LEDS_PER_PACKET;
pub const REPORT_LEN: usize = 65;
pub const COLORFUL_DEVICE_ID: &str = "hid:colorful:2f4c:1018";

/// Build one 65-byte Colorful ARGB data packet for window `window_idx` (`0..10`),
/// encoding up to 20 LEDs in **`R, G, B`** channel order.
pub fn build_data_packet(window_idx: u8, leds: &[LedColor]) -> [u8; REPORT_LEN] {
    let mut pkt = [0u8; REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x01;
    pkt[2] = 0x00;
    pkt[3] = 0x88;
    pkt[4] = window_idx;
    for (i, color) in leds.iter().take(LEDS_PER_PACKET).enumerate() {
        let base = 5 + i * 3;
        pkt[base] = color.r;
        pkt[base + 1] = color.g;
        pkt[base + 2] = color.b;
    }
    pkt
}

/// Build the 65-byte end-of-frame packet.
pub fn build_end_packet() -> [u8; REPORT_LEN] {
    let mut pkt = [0u8; REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x01;
    pkt[2] = 0x00;
    pkt[3] = 0x88;
    pkt[4] = 0xFF;
    pkt
}

/// Build the 65-byte commit packet to latch the frame on the motherboard controller.
pub fn build_commit_packet() -> [u8; REPORT_LEN] {
    let mut pkt = [0u8; REPORT_LEN];
    pkt[0] = 0x00;
    pkt[1] = 0x01;
    pkt[2] = 0x00;
    pkt[3] = 0xAA;
    pkt[4] = 0x00;
    pkt
}

/// Build the full 12-packet sequence (10 data windows + end + commit), padding remaining LEDs to black.
pub fn build_full_frame_packets(colors: &[LedColor]) -> Vec<[u8; REPORT_LEN]> {
    let mut packets = Vec::with_capacity(WINDOW_COUNT + 2);
    for window in 0..WINDOW_COUNT {
        let start = window * LEDS_PER_PACKET;
        let slice = if start < colors.len() {
            let end = (start + LEDS_PER_PACKET).min(colors.len());
            &colors[start..end]
        } else {
            &[]
        };
        packets.push(build_data_packet(window as u8, slice));
    }
    packets.push(build_end_packet());
    packets.push(build_commit_packet());
    packets
}

pub struct ColorfulMboardBackend {
    info: LedDeviceInfo,
    device: Option<HidDevice>,
}

impl ColorfulMboardBackend {
    pub fn device_info() -> LedDeviceInfo {
        LedDeviceInfo {
            id: COLORFUL_DEVICE_ID.to_string(),
            name: "Mainboard 5V ARGB (Colorful 2F4C:1018)".to_string(),
            role: LedDeviceRole::Motherboard,
            transport: LedTransportKind::UsbHid,
            led_count: MAX_LEDS as u16,
            firmware: None,
            supported_modes: vec![LedEffectMode::Static],
        }
    }

    fn open_matching(api: &HidApi) -> Result<Option<HidDevice>, LedError> {
        let mut fallback = None;
        let mut preferred = None;
        for info in api.device_list() {
            if info.vendor_id() != COLORFUL_VID || info.product_id() != COLORFUL_PID {
                continue;
            }
            if info.usage_page() == TARGET_USAGE_PAGE {
                preferred = Some(info);
                break;
            }
            if info.interface_number() == TARGET_INTERFACE && fallback.is_none() {
                fallback = Some(info);
            }
        }
        let Some(chosen) = preferred.or(fallback) else {
            return Ok(None);
        };
        let dev = chosen
            .open_device(api)
            .map_err(|e| LedError::Hid(e.to_string()))?;
        Ok(Some(dev))
    }

    pub fn probe(api: &HidApi) -> Option<Self> {
        match Self::open_matching(api) {
            Ok(Some(dev)) => Some(Self {
                info: Self::device_info(),
                device: Some(dev),
            }),
            _ => None,
        }
    }

    fn reopen(&mut self) -> Result<(), LedError> {
        self.device = None;
        let api = HidApi::new().map_err(|e| LedError::Hid(e.to_string()))?;
        let dev = Self::open_matching(&api)?
            .ok_or_else(|| LedError::DeviceNotFound(self.info.id.clone()))?;
        self.device = Some(dev);
        Ok(())
    }

    fn write_packets(&mut self, packets: &[[u8; REPORT_LEN]]) -> Result<(), LedError> {
        let dev = self
            .device
            .as_ref()
            .ok_or_else(|| LedError::DeviceNotFound(self.info.id.clone()))?;
        for pkt in packets {
            dev.write(pkt).map_err(|e| LedError::Hid(e.to_string()))?;
        }
        Ok(())
    }
}

impl LedBackend for ColorfulMboardBackend {
    fn info(&self) -> &LedDeviceInfo {
        &self.info
    }

    fn apply_static(&mut self, color: LedColor, brightness: u8) -> Result<(), LedError> {
        let scaled = color.scale_brightness(brightness);
        let frame = vec![scaled; MAX_LEDS];
        self.apply_frame(&frame)
    }

    fn apply_frame(&mut self, colors: &[LedColor]) -> Result<(), LedError> {
        let packets = build_full_frame_packets(colors);
        if self.device.is_none() {
            self.reopen()?;
        }
        match self.write_packets(&packets) {
            Ok(()) => Ok(()),
            Err(_first_err) => {
                self.reopen()?;
                self.write_packets(&packets)
            }
        }
    }

    fn set_power(&mut self, on: bool) -> Result<(), LedError> {
        if on {
            Ok(())
        } else {
            self.apply_frame(&[])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::led::effect;

    #[test]
    fn data_end_commit_packets_match_colorful_rgb_protocol() {
        let leds = [
            LedColor::new(0x11, 0x22, 0x33),
            LedColor::new(0xAA, 0xBB, 0xCC),
        ];
        let data = build_data_packet(3, &leds);
        assert_eq!(data.len(), 65);
        assert_eq!(&data[0..5], &[0x00, 0x01, 0x00, 0x88, 0x03]);
        // Channel order MUST be R, G, B
        assert_eq!(&data[5..8], &[0x11, 0x22, 0x33]);
        assert_eq!(&data[8..11], &[0xAA, 0xBB, 0xCC]);
        assert!(data[11..].iter().all(|&b| b == 0));

        let end = build_end_packet();
        assert_eq!(&end[0..5], &[0x00, 0x01, 0x00, 0x88, 0xFF]);
        assert!(end[5..].iter().all(|&b| b == 0));

        let commit = build_commit_packet();
        assert_eq!(&commit[0..5], &[0x00, 0x01, 0x00, 0xAA, 0x00]);
        assert!(commit[5..].iter().all(|&b| b == 0));
    }

    #[test]
    fn full_frame_windows_brightness_scaling_and_off_frame() {
        let frame = effect::render_frame(
            LedEffectMode::Static,
            LedColor::new(230, 70, 0),
            20,
            50,
            25,
            0.0,
        );
        let packets = build_full_frame_packets(&frame);
        assert_eq!(packets.len(), 12);

        // Windows 0..9 in order
        for win in 0..10u8 {
            assert_eq!(&packets[win as usize][0..4], &[0x00, 0x01, 0x00, 0x88]);
            assert_eq!(packets[win as usize][4], win);
        }
        // Scaled color = (46, 14, 0) in RGB order
        assert_eq!(&packets[0][5..8], &[46, 14, 0]);
        assert_eq!(&packets[0][62..65], &[46, 14, 0]); // LED #19
        assert_eq!(&packets[1][5..8], &[46, 14, 0]); // LED #20
        assert_eq!(&packets[1][17..20], &[46, 14, 0]); // LED #24
        assert_eq!(&packets[1][20..23], &[0, 0, 0]); // LED #25 padded to black
        assert!(packets[2][5..].iter().all(|&b| b == 0));
        assert_eq!(&packets[10][0..5], &[0x00, 0x01, 0x00, 0x88, 0xFF]);
        assert_eq!(&packets[11][0..5], &[0x00, 0x01, 0x00, 0xAA, 0x00]);

        // Off frame sends 10 all-black data packets + end + commit
        let off = build_full_frame_packets(&[]);
        assert_eq!(off.len(), 12);
        for win in 0..10 {
            assert_eq!(off[win][4], win as u8);
            assert!(off[win][5..].iter().all(|&b| b == 0));
        }
        assert_eq!(off[10][4], 0xFF);
        assert_eq!(off[11][3], 0xAA);
    }
}
