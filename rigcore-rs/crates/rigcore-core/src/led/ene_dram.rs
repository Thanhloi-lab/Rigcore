use std::sync::Arc;
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;

use crate::system::log_warn;

use super::config::{LedColor, LedEffectMode};
use super::smbus_pawnio::{ensure_not_spd_write, SmbusTransport};
use super::{LedBackend, LedDeviceInfo, LedDeviceRole, LedError, LedTransportKind};

/// Allowed ENE DRAM SMBus 7-bit addresses (strictly excludes `0x50..=0x57` SPD/EEPROM/PMIC).
pub const ENE_ALLOWED_ADDRS: &[u8] = &[
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x4F, 0x66, 0x67, 0x39, 0x3A, 0x3B, 0x3C, 0x3D,
];

pub const ENE_DEFAULT_REMAP_ADDR: u8 = 0x77;

pub const ENE_REG_DEVICE_NAME: u16 = 0x1000;
pub const ENE_REG_MICRON_CHECK: u16 = 0x1030;
pub const ENE_REG_LED_COUNT: u16 = 0x1C02;

pub const ENE_V1_DIRECT_COLORS: u16 = 0x8000;
pub const ENE_V1_EFFECT_COLORS: u16 = 0x8010;
pub const ENE_V2_DIRECT_COLORS: u16 = 0x8100;
pub const ENE_V2_EFFECT_COLORS: u16 = 0x8160;

pub const ENE_REG_DIRECT: u16 = 0x8020;
pub const ENE_REG_MODE: u16 = 0x8021;
pub const ENE_REG_SPEED: u16 = 0x8022;
pub const ENE_REG_DIRECTION: u16 = 0x8023;
pub const ENE_REG_APPLY: u16 = 0x80A0;
pub const ENE_REG_SLOT_INDEX: u16 = 0x80F8;
pub const ENE_REG_I2C_ADDRESS: u16 = 0x80F9;

pub const ENE_MODE_OFF: u8 = 0x00;
pub const ENE_MODE_STATIC: u8 = 0x01;
pub const ENE_SPEED_NORMAL: u8 = 0x02;
pub const ENE_DIR_FORWARD: u8 = 0x00;
/// Apply changes immediately to RAM volatile registers (NEVER use `0xAA` NVRAM save!).
pub const ENE_APPLY_NOW: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EneVersion {
    V1,
    V2,
}

impl EneVersion {
    pub fn direct_reg(self) -> u16 {
        match self {
            Self::V1 => ENE_V1_DIRECT_COLORS,
            Self::V2 => ENE_V2_DIRECT_COLORS,
        }
    }

    pub fn effect_reg(self) -> u16 {
        match self {
            Self::V1 => ENE_V1_EFFECT_COLORS,
            Self::V2 => ENE_V2_EFFECT_COLORS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EneDramDescriptor {
    pub port: u8,
    pub addr: u8,
    pub version: EneVersion,
    pub firmware: String,
    pub led_count: u16,
}

/// Classify an ENE firmware identifier read from `0x1000..=0x100F`.
/// Unknown firmware strings return `None` so probing never writes to unrecognized chips.
pub fn classify_ene_firmware(raw_fw: &str) -> Option<EneVersion> {
    let fw = raw_fw.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    match fw {
        "DIMM_LED-0102" | "DIMM_LED-0103" | "LED-0116" | "AUMA0-E8K4-0101" => Some(EneVersion::V1),
        "AUDA0-E6K5-0101" | "AUMA0-E6K5-0104" | "AUMA0-E6K5-0105" | "AUMA0-E6K5-0106"
        | "AUMA0-E6K5-0107" | "AUMA0-E6K5-1107" | "AUMA0-E6K5-1110" | "AUMA0-E6K5-1111"
        | "AUMA0-E6K5-1113" | "AUMA0-E6K5-1114" | "AUMA0-E6K5-0008" => Some(EneVersion::V2),
        _ if fw.starts_with("AUMA0-E6K5-") || fw.starts_with("AUDA0-E6K5-") => Some(EneVersion::V2),
        _ => None,
    }
}

pub fn ene_reg_read<B: SmbusTransport + ?Sized>(
    bus: &mut B,
    addr: u8,
    reg: u16,
) -> Result<u8, LedError> {
    bus.write_word_data(addr, 0x00, reg.swap_bytes())?;
    bus.read_byte_data(addr, 0x81)
}

pub fn ene_reg_write<B: SmbusTransport + ?Sized>(
    bus: &mut B,
    addr: u8,
    reg: u16,
    val: u8,
) -> Result<(), LedError> {
    ensure_not_spd_write(addr)?;
    bus.write_word_data(addr, 0x00, reg.swap_bytes())?;
    bus.write_byte_data(addr, 0x01, val)
}

/// Write bytes to consecutive ENE registers in chunks of at most 3 bytes via block write (`0x03`),
/// falling back to per-byte writes (`0x01`) if the SMBus controller rejects block write.
pub fn ene_reg_write_block<B: SmbusTransport + ?Sized>(
    bus: &mut B,
    addr: u8,
    reg: u16,
    data: &[u8],
) -> Result<(), LedError> {
    ensure_not_spd_write(addr)?;
    for (chunk_idx, chunk) in data.chunks(3).enumerate() {
        let cur_reg = reg.wrapping_add((chunk_idx * 3) as u16);
        bus.write_word_data(addr, 0x00, cur_reg.swap_bytes())?;
        if bus.write_block_data(addr, 0x03, chunk).is_err() {
            for (byte_idx, &b) in chunk.iter().enumerate() {
                ene_reg_write(bus, addr, cur_reg.wrapping_add(byte_idx as u16), b)?;
            }
        }
    }
    Ok(())
}

fn read_ene_ascii(bus: &mut (impl SmbusTransport + ?Sized), addr: u8, base: u16) -> Result<String, LedError> {
    let mut bytes = [0u8; 16];
    for i in 0..16u16 {
        bytes[i as usize] = ene_reg_read(bus, addr, base + i)?;
    }
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(String::from_utf8_lossy(&bytes[..end]).trim().to_string())
}

fn verify_ene_a0_af(bus: &mut (impl SmbusTransport + ?Sized), addr: u8) -> bool {
    for i in 0u8..16 {
        if !matches!(bus.read_byte_data(addr, 0xA0 + i), Ok(v) if v == i) {
            return false;
        }
    }
    true
}

fn try_remap_default_addr(bus: &mut (impl SmbusTransport + ?Sized)) {
    if bus.read_byte(ENE_DEFAULT_REMAP_ADDR).is_err() {
        return;
    }
    if !verify_ene_a0_af(bus, ENE_DEFAULT_REMAP_ADDR) {
        return;
    }

    let mut free_addrs = Vec::new();
    for &candidate in ENE_ALLOWED_ADDRS {
        if candidate == ENE_DEFAULT_REMAP_ADDR {
            continue;
        }
        if bus.read_byte(candidate).is_err() {
            free_addrs.push(candidate);
        }
    }

    let mut free_iter = free_addrs.into_iter();
    for slot in 0u8..8 {
        let Some(free_addr) = free_iter.next() else {
            break;
        };
        if ene_reg_write(bus, ENE_DEFAULT_REMAP_ADDR, ENE_REG_SLOT_INDEX, slot).is_err() {
            break;
        }
        if ene_reg_write(
            bus,
            ENE_DEFAULT_REMAP_ADDR,
            ENE_REG_I2C_ADDRESS,
            free_addr << 1,
        )
        .is_err()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        if bus.read_byte(ENE_DEFAULT_REMAP_ADDR).is_err() {
            break;
        }
    }
}

/// Safely probe an SMBus port for ENE DDR4/DDR5 RGB DIMMs.
/// Never accesses `0x50..=0x57` (SPD/EEPROM/PMIC), skips Micron modules, and skips unknown firmware.
pub fn probe_ene_dram<B: SmbusTransport + ?Sized>(bus: &mut B) -> Vec<EneDramDescriptor> {
    try_remap_default_addr(bus);

    let port = bus.port_index();
    let mut found = Vec::new();

    for &addr in ENE_ALLOWED_ADDRS {
        if bus.read_byte(addr).is_err() && bus.read_byte_data(addr, 0x00).is_err() {
            continue;
        }
        if !verify_ene_a0_af(bus, addr) {
            continue;
        }

        let micron_str = match read_ene_ascii(bus, addr, ENE_REG_MICRON_CHECK) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if micron_str.eq_ignore_ascii_case("Micron") {
            continue;
        }

        let fw_name = match read_ene_ascii(bus, addr, ENE_REG_DEVICE_NAME) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let Some(version) = classify_ene_firmware(&fw_name) else {
            log_warn(format!(
                "Phát hiện RAM ENE chưa hỗ trợ firmware '{fw_name}' tại SMBus port {port} addr 0x{addr:02X} — bỏ qua để an toàn"
            ));
            continue;
        };

        let led_count = match ene_reg_read(bus, addr, ENE_REG_LED_COUNT) {
            Ok(c) if c > 0 && c <= 32 => c as u16,
            _ => continue,
        };

        found.push(EneDramDescriptor {
            port,
            addr,
            version,
            firmware: fw_name,
            led_count,
        });
    }

    found
}

pub struct EneDramBackend {
    bus: Arc<Mutex<Box<dyn SmbusTransport>>>,
    addr: u8,
    version: EneVersion,
    info: LedDeviceInfo,
}

impl EneDramBackend {
    pub fn new(
        bus: Arc<Mutex<Box<dyn SmbusTransport>>>,
        idx: usize,
        desc: EneDramDescriptor,
    ) -> Self {
        let id = format!("smbus:p{}:0x{:02x}", desc.port, desc.addr);
        let name = format!(
            "RAM ENE #{} (0x{:02X} · {})",
            idx + 1,
            desc.addr,
            desc.firmware
        );
        let info = LedDeviceInfo {
            id,
            name,
            role: LedDeviceRole::Ram,
            transport: LedTransportKind::Smbus,
            led_count: desc.led_count,
            firmware: Some(desc.firmware),
            supported_modes: vec![LedEffectMode::Static],
        };
        Self {
            bus,
            addr: desc.addr,
            version: desc.version,
            info,
        }
    }

    /// Write per-LED colors directly to the ENE volatile direct buffer (`0x8000` V1 / `0x8100` V2)
    /// in **`[R, B, G]`** byte order. Ready for future dynamic software effects.
    pub fn apply_direct_frame(&mut self, colors: &[LedColor]) -> Result<(), LedError> {
        let mut guard = self.bus.lock();
        let bus = guard.as_mut();
        ene_reg_write(bus, self.addr, ENE_REG_DIRECT, 0x01)?;
        ene_reg_write(bus, self.addr, ENE_REG_APPLY, ENE_APPLY_NOW)?;
        let base = self.version.direct_reg();
        for i in 0..self.info.led_count as usize {
            let c = colors.get(i).copied().unwrap_or(LedColor::BLACK);
            let rbg = [c.r, c.b, c.g];
            ene_reg_write_block(bus, self.addr, base + (i * 3) as u16, &rbg)?;
        }
        Ok(())
    }
}

impl LedBackend for EneDramBackend {
    fn info(&self) -> &LedDeviceInfo {
        &self.info
    }

    fn apply_static(&mut self, color: LedColor, brightness: u8) -> Result<(), LedError> {
        let scaled = color.scale_brightness(brightness);
        let colors = vec![scaled; self.info.led_count as usize];
        self.apply_frame(&colors)
    }

    fn apply_frame(&mut self, colors: &[LedColor]) -> Result<(), LedError> {
        let mut guard = self.bus.lock();
        let bus = guard.as_mut();
        let base = self.version.effect_reg();
        for i in 0..self.info.led_count as usize {
            let c = colors.get(i).copied().unwrap_or(LedColor::BLACK);
            // ENE hardware channel order is strictly R, B, G!
            let rbg = [c.r, c.b, c.g];
            ene_reg_write_block(bus, self.addr, base + (i * 3) as u16, &rbg)?;
        }
        ene_reg_write(bus, self.addr, ENE_REG_MODE, ENE_MODE_STATIC)?;
        ene_reg_write(bus, self.addr, ENE_REG_SPEED, ENE_SPEED_NORMAL)?;
        ene_reg_write(bus, self.addr, ENE_REG_DIRECTION, ENE_DIR_FORWARD)?;
        ene_reg_write(bus, self.addr, ENE_REG_DIRECT, 0x00)?;
        ene_reg_write(bus, self.addr, ENE_REG_APPLY, ENE_APPLY_NOW)?;
        Ok(())
    }

    fn set_power(&mut self, on: bool) -> Result<(), LedError> {
        let mut guard = self.bus.lock();
        let bus = guard.as_mut();
        let mode = if on { ENE_MODE_STATIC } else { ENE_MODE_OFF };
        ene_reg_write(bus, self.addr, ENE_REG_MODE, mode)?;
        ene_reg_write(bus, self.addr, ENE_REG_DIRECT, 0x00)?;
        ene_reg_write(bus, self.addr, ENE_REG_APPLY, ENE_APPLY_NOW)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum BusOp {
        WriteWord { addr: u8, cmd: u8, val: u16 },
        WriteByte { addr: u8, cmd: u8, val: u8 },
        WriteBlock { addr: u8, cmd: u8, data: Vec<u8> },
    }

    struct MockEneDevice {
        a0_ok: bool,
        a0_override: Option<(u8, u8)>,
        regs: BTreeMap<u16, u8>,
    }

    impl MockEneDevice {
        fn new(fw: &str, micron: Option<&str>, led_count: u8) -> Self {
            let mut regs = BTreeMap::new();
            for (i, b) in fw.as_bytes().iter().enumerate().take(16) {
                regs.insert(ENE_REG_DEVICE_NAME + i as u16, *b);
            }
            if let Some(m) = micron {
                for (i, b) in m.as_bytes().iter().enumerate().take(16) {
                    regs.insert(ENE_REG_MICRON_CHECK + i as u16, *b);
                }
            }
            regs.insert(ENE_REG_LED_COUNT, led_count);
            Self {
                a0_ok: true,
                a0_override: None,
                regs,
            }
        }
    }

    struct MockSmbus {
        port: u8,
        devices: BTreeMap<u8, MockEneDevice>,
        active_reg: BTreeMap<u8, u16>,
        fail_block_write: bool,
        ops: Vec<BusOp>,
        reg_writes: Vec<(u8, u16, u8)>,
    }

    impl MockSmbus {
        fn new(port: u8) -> Self {
            Self {
                port,
                devices: BTreeMap::new(),
                active_reg: BTreeMap::new(),
                fail_block_write: false,
                ops: Vec::new(),
                reg_writes: Vec::new(),
            }
        }
    }

    impl SmbusTransport for MockSmbus {
        fn read_byte(&mut self, addr: u8) -> Result<u8, LedError> {
            if self.devices.contains_key(&addr) {
                Ok(0)
            } else {
                Err(LedError::DeviceNotFound(format!("0x{addr:02X}")))
            }
        }

        fn read_byte_data(&mut self, addr: u8, cmd: u8) -> Result<u8, LedError> {
            let dev = self
                .devices
                .get(&addr)
                .ok_or_else(|| LedError::DeviceNotFound(format!("0x{addr:02X}")))?;
            if (0xA0..=0xAF).contains(&cmd) {
                if !dev.a0_ok {
                    return Ok(0xFF);
                }
                if let Some((bad_cmd, bad_val)) = dev.a0_override {
                    if cmd == bad_cmd {
                        return Ok(bad_val);
                    }
                }
                return Ok(cmd - 0xA0);
            }
            if cmd == 0x81 {
                let reg = self.active_reg.get(&addr).copied().unwrap_or(0);
                return Ok(dev.regs.get(&reg).copied().unwrap_or(0));
            }
            Ok(0)
        }

        fn write_byte_data(&mut self, addr: u8, cmd: u8, value: u8) -> Result<(), LedError> {
            ensure_not_spd_write(addr)?;
            self.ops.push(BusOp::WriteByte {
                addr,
                cmd,
                val: value,
            });
            if cmd == 0x01 {
                let reg = self.active_reg.get(&addr).copied().unwrap_or(0);
                self.reg_writes.push((addr, reg, value));
                if let Some(dev) = self.devices.get_mut(&addr) {
                    dev.regs.insert(reg, value);
                }
            }
            Ok(())
        }

        fn write_word_data(&mut self, addr: u8, cmd: u8, value: u16) -> Result<(), LedError> {
            ensure_not_spd_write(addr)?;
            self.ops.push(BusOp::WriteWord {
                addr,
                cmd,
                val: value,
            });
            if cmd == 0x00 {
                self.active_reg.insert(addr, value.swap_bytes());
            }
            Ok(())
        }

        fn write_block_data(&mut self, addr: u8, cmd: u8, data: &[u8]) -> Result<(), LedError> {
            ensure_not_spd_write(addr)?;
            if self.fail_block_write {
                return Err(LedError::Protocol("mock block write unsupported".to_string()));
            }
            self.ops.push(BusOp::WriteBlock {
                addr,
                cmd,
                data: data.to_vec(),
            });
            if cmd == 0x03 {
                let base = self.active_reg.get(&addr).copied().unwrap_or(0);
                for (i, &b) in data.iter().enumerate() {
                    let reg = base + i as u16;
                    self.reg_writes.push((addr, reg, b));
                    if let Some(dev) = self.devices.get_mut(&addr) {
                        dev.regs.insert(reg, b);
                    }
                }
            }
            Ok(())
        }

        fn port_index(&self) -> u8 {
            self.port
        }
    }

    #[test]
    fn firmware_classification_v1_v2_and_unknown() {
        assert_eq!(classify_ene_firmware("DIMM_LED-0102"), Some(EneVersion::V1));
        assert_eq!(classify_ene_firmware("DIMM_LED-0103\0\0"), Some(EneVersion::V1));
        assert_eq!(classify_ene_firmware("LED-0116"), Some(EneVersion::V1));
        assert_eq!(classify_ene_firmware("AUMA0-E8K4-0101"), Some(EneVersion::V1));

        assert_eq!(classify_ene_firmware("AUDA0-E6K5-0101"), Some(EneVersion::V2));
        assert_eq!(classify_ene_firmware("AUMA0-E6K5-0106"), Some(EneVersion::V2));
        assert_eq!(classify_ene_firmware("AUMA0-E6K5-1114"), Some(EneVersion::V2));
        assert_eq!(classify_ene_firmware("AUMA0-E6K5-0008"), Some(EneVersion::V2));
        assert_eq!(classify_ene_firmware("AUMA0-E6K5-9999"), Some(EneVersion::V2));

        assert_eq!(classify_ene_firmware("MYSTERY-FW-01"), None);
        assert_eq!(classify_ene_firmware(""), None);
    }

    #[test]
    fn ene_register_helpers_swap_bytes_and_refuse_spd_writes() {
        let mut bus = MockSmbus::new(0);
        bus.devices
            .insert(0x70, MockEneDevice::new("AUMA0-E6K5-0106", None, 4));

        assert_eq!(ene_reg_read(&mut bus, 0x70, 0x1C02).unwrap(), 4);
        assert_eq!(
            bus.ops[0],
            BusOp::WriteWord {
                addr: 0x70,
                cmd: 0x00,
                val: 0x021C, // 0x1C02.swap_bytes()
            }
        );

        assert!(ene_reg_write(&mut bus, 0x50, 0x8020, 1).is_err());
        assert!(ene_reg_write(&mut bus, 0x57, 0x8020, 1).is_err());
        assert!(ene_reg_write_block(&mut bus, 0x52, 0x8160, &[1, 2, 3]).is_err());
    }

    #[test]
    fn probe_verifies_a0_af_skips_micron_and_unknown_and_never_touches_spd() {
        let mut bus = MockSmbus::new(0);
        // Valid V1
        bus.devices
            .insert(0x70, MockEneDevice::new("AUMA0-E8K4-0101", None, 5));
        // Valid V2
        bus.devices
            .insert(0x71, MockEneDevice::new("AUMA0-E6K5-0106", None, 8));
        // Fails 0xA0..0xAF
        let mut bad_sig = MockEneDevice::new("AUMA0-E6K5-0106", None, 8);
        bad_sig.a0_override = Some((0xA7, 0x99));
        bus.devices.insert(0x72, bad_sig);
        // Micron -> must skip
        bus.devices
            .insert(0x73, MockEneDevice::new("AUMA0-E6K5-0106", Some("Micron"), 8));
        // Unknown firmware -> must skip
        bus.devices
            .insert(0x74, MockEneDevice::new("UNKNOWN-RAM-99", None, 8));
        // Invalid LED count (0) -> must skip
        bus.devices
            .insert(0x75, MockEneDevice::new("AUMA0-E6K5-0106", None, 0));
        // SPD address -> must never be touched
        bus.devices
            .insert(0x50, MockEneDevice::new("AUMA0-E6K5-0106", None, 8));

        let found = probe_ene_dram(&mut bus);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].addr, 0x70);
        assert_eq!(found[0].version, EneVersion::V1);
        assert_eq!(found[0].led_count, 5);
        assert_eq!(found[1].addr, 0x71);
        assert_eq!(found[1].version, EneVersion::V2);
        assert_eq!(found[1].led_count, 8);

        assert!(bus.ops.iter().all(|op| match op {
            BusOp::WriteWord { addr, .. }
            | BusOp::WriteByte { addr, .. }
            | BusOp::WriteBlock { addr, .. } => !(0x50..=0x57).contains(addr),
        }));
    }

    #[test]
    fn v1_and_v2_static_and_off_use_rbg_order_and_never_write_nvram_aa() {
        #[derive(Clone)]
        struct SharedMockBus(Arc<Mutex<MockSmbus>>);

        impl SmbusTransport for SharedMockBus {
            fn read_byte(&mut self, addr: u8) -> Result<u8, LedError> {
                self.0.lock().read_byte(addr)
            }
            fn read_byte_data(&mut self, addr: u8, cmd: u8) -> Result<u8, LedError> {
                self.0.lock().read_byte_data(addr, cmd)
            }
            fn write_byte_data(&mut self, addr: u8, cmd: u8, value: u8) -> Result<(), LedError> {
                self.0.lock().write_byte_data(addr, cmd, value)
            }
            fn write_word_data(&mut self, addr: u8, cmd: u8, value: u16) -> Result<(), LedError> {
                self.0.lock().write_word_data(addr, cmd, value)
            }
            fn write_block_data(&mut self, addr: u8, cmd: u8, data: &[u8]) -> Result<(), LedError> {
                self.0.lock().write_block_data(addr, cmd, data)
            }
            fn port_index(&self) -> u8 {
                self.0.lock().port_index()
            }
        }

        let mut raw_bus = MockSmbus::new(1);
        raw_bus
            .devices
            .insert(0x70, MockEneDevice::new("DIMM_LED-0102", None, 2));
        raw_bus
            .devices
            .insert(0x71, MockEneDevice::new("AUMA0-E6K5-0106", None, 2));
        let descs = probe_ene_dram(&mut raw_bus);
        assert_eq!(descs.len(), 2);

        let spy = Arc::new(Mutex::new(raw_bus));
        let shared: Arc<Mutex<Box<dyn SmbusTransport>>> =
            Arc::new(Mutex::new(Box::new(SharedMockBus(Arc::clone(&spy)))));
        let mut v1 = EneDramBackend::new(Arc::clone(&shared), 0, descs[0].clone());
        let mut v2 = EneDramBackend::new(Arc::clone(&shared), 1, descs[1].clone());

        assert_eq!(v1.info().id, "smbus:p1:0x70");
        assert_eq!(v2.info().id, "smbus:p1:0x71");

        v1.apply_static(LedColor::new(230, 120, 40), 100).unwrap();
        v2.apply_static(LedColor::new(230, 120, 40), 50).unwrap();
        v2.set_power(false).unwrap();

        let bus_ref = spy.lock();

        // V1 writes [R, B, G] to 0x8010 and 0x8013
        let d70 = &bus_ref.devices[&0x70].regs;
        assert_eq!(
            (d70[&0x8010], d70[&0x8011], d70[&0x8012]),
            (230, 40, 120),
            "V1 LED0 must be R, B, G"
        );
        assert_eq!(
            (d70[&0x8013], d70[&0x8014], d70[&0x8015]),
            (230, 40, 120),
            "V1 LED1 must be R, B, G"
        );
        assert_eq!(d70[&0x8021], ENE_MODE_STATIC);
        assert_eq!(d70[&0x8022], ENE_SPEED_NORMAL);
        assert_eq!(d70[&0x8023], ENE_DIR_FORWARD);
        assert_eq!(d70[&0x8020], 0x00);
        assert_eq!(d70[&0x80A0], ENE_APPLY_NOW);

        // V2 writes scaled [R, B, G] = (115, 20, 60) to 0x8160 and 0x8163, then set_power(false) sets mode=0
        let d71 = &bus_ref.devices[&0x71].regs;
        assert_eq!((d71[&0x8160], d71[&0x8161], d71[&0x8162]), (115, 20, 60));
        assert_eq!((d71[&0x8163], d71[&0x8164], d71[&0x8165]), (115, 20, 60));
        assert_eq!(d71[&0x8021], ENE_MODE_OFF);
        assert_eq!(d71[&0x8020], 0x00);
        assert_eq!(d71[&0x80A0], ENE_APPLY_NOW);

        // Verify 0xAA is NEVER written to 0x80A0 (NVRAM save)
        assert!(
            bus_ref
                .reg_writes
                .iter()
                .all(|&(_, reg, val)| !(reg == ENE_REG_APPLY && val == 0xAA)),
            "0x80A0 must never receive 0xAA"
        );
    }

    #[test]
    fn block_write_falls_back_to_byte_writes_on_error() {
        let mut bus = MockSmbus::new(0);
        bus.fail_block_write = true;
        bus.devices
            .insert(0x70, MockEneDevice::new("AUMA0-E6K5-0106", None, 2));

        ene_reg_write_block(&mut bus, 0x70, 0x8160, &[200, 10, 100]).unwrap();
        let regs = &bus.devices[&0x70].regs;
        assert_eq!((regs[&0x8160], regs[&0x8161], regs[&0x8162]), (200, 10, 100));
    }

    #[test]
    fn remap_runs_only_when_0x77_passes_a0_af() {
        let mut bus = MockSmbus::new(0);
        bus.devices
            .insert(0x77, MockEneDevice::new("AUMA0-E6K5-0106", None, 4));
        try_remap_default_addr(&mut bus);

        assert!(
            bus.reg_writes
                .iter()
                .any(|&(addr, reg, val)| addr == 0x77 && reg == ENE_REG_SLOT_INDEX && val == 0)
        );
        assert!(
            bus.reg_writes.iter().any(|&(addr, reg, val)| addr == 0x77
                && reg == ENE_REG_I2C_ADDRESS
                && val == (0x70 << 1))
        );
        assert!(bus
            .reg_writes
            .iter()
            .all(|&(addr, _, _)| !(0x50..=0x57).contains(&addr)));
    }
}
