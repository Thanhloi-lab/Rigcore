use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::system::{log_info, log_warn};

use super::nct6799d::{ChannelHardwareReadout, LpcIoTransport};
use super::pawnio::{IsaBusGuard, IsaBusMutex};
use super::superio::{SuperIoFanController, SuperIoHardwareSnapshot, SuperIoVendor};
use super::FanError;

const ITE_SUPERIO_SLOTS: [(u8, u16, [u8; 4]); 2] = [
    (0, 0x002E, [0x87, 0x01, 0x55, 0x55]),
    (1, 0x004E, [0x87, 0x01, 0x55, 0xAA]),
];

const SIO_EXIT_REG: u8 = 0x02;
const SIO_EXIT_VAL: u8 = 0x02;
const SIO_DEV_SELECT_REG: u8 = 0x07;
const SIO_CHIP_ID_HI_REG: u8 = 0x20;
const SIO_CHIP_ID_LO_REG: u8 = 0x21;
const SIO_CHIP_REV_REG: u8 = 0x22;
const SIO_HWM_LDN: u8 = 0x04;
const SIO_BASE_ADDR_REG: u8 = 0x60;

const EC_ADDR_OFFSET: u16 = 5;
const EC_DATA_OFFSET: u16 = 6;
const EC_VENDOR_ID_REG: u8 = 0x58;
const ITE_VENDOR_ID: u8 = 0x90;

pub const FAN_PWM_CTRL_REG: [u8; 6] = [0x15, 0x16, 0x17, 0x7F, 0xA7, 0xAF];
pub const FAN_PWM_CTRL_EXT_REG: [u8; 6] = [0x63, 0x6B, 0x73, 0x7B, 0xA3, 0xAB];
pub const FAN_TACH_REG: [u8; 6] = [0x0D, 0x0E, 0x0F, 0x80, 0x82, 0x4C];
pub const FAN_TACH_EXT_REG: [u8; 6] = [0x18, 0x19, 0x1A, 0x81, 0x83, 0x4D];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IteChip {
    It8686E,
    It8688E,
    It8689E,
    It8665E,
    It8655E,
    It8628E,
    It8620E,
    It8728F,
    It8792E,
}

impl IteChip {
    pub fn from_chip_id(id: u16) -> Option<Self> {
        match id {
            0x8686 => Some(Self::It8686E),
            0x8688 => Some(Self::It8688E),
            0x8689 => Some(Self::It8689E),
            0x8665 => Some(Self::It8665E),
            0x8655 => Some(Self::It8655E),
            0x8628 => Some(Self::It8628E),
            0x8620 => Some(Self::It8620E),
            0x8728 => Some(Self::It8728F),
            0x8733 => Some(Self::It8792E),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::It8686E => "IT8686E",
            Self::It8688E => "IT8688E",
            Self::It8689E => "IT8689E",
            Self::It8665E => "IT8665E",
            Self::It8655E => "IT8655E",
            Self::It8628E => "IT8628E",
            Self::It8620E => "IT8620E",
            Self::It8728F => "IT8728F",
            Self::It8792E => "IT8792E",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::It8686E => "it8686e",
            Self::It8688E => "it8688e",
            Self::It8689E => "it8689e",
            Self::It8665E => "it8665e",
            Self::It8655E => "it8655e",
            Self::It8628E => "it8628e",
            Self::It8620E => "it8620e",
            Self::It8728F => "it8728f",
            Self::It8792E => "it8792e",
        }
    }

    pub fn channel_count(self) -> usize {
        match self {
            Self::It8686E
            | Self::It8688E
            | Self::It8689E
            | Self::It8665E
            | Self::It8628E
            | Self::It8620E => 6,
            Self::It8655E | Self::It8728F | Self::It8792E => 3,
        }
    }
}

pub fn decode_ite_16bit_rpm(lo: u8, ext: u8) -> Option<f32> {
    let count = ((ext as u16) << 8) | (lo as u16);
    if count == 0 || count >= 0xFFFF {
        Some(0.0)
    } else if count > 0x3F {
        Some(1_350_000.0 / (2.0 * count as f32))
    } else {
        None
    }
}

fn is_invalid_runtime_base(addr: u16) -> bool {
    addr < 0x0100 || (addr & 0xF007) != 0
}

fn read_ec_byte_io<T: LpcIoTransport>(
    transport: &mut T,
    hwm_base: u16,
    reg: u8,
) -> Result<u8, FanError> {
    transport.write_io_port(hwm_base + EC_ADDR_OFFSET, reg)?;
    transport.read_io_port(hwm_base + EC_DATA_OFFSET)
}

fn write_ec_byte_io<T: LpcIoTransport>(
    transport: &mut T,
    hwm_base: u16,
    reg: u8,
    value: u8,
) -> Result<(), FanError> {
    transport.write_io_port(hwm_base + EC_ADDR_OFFSET, reg)?;
    transport.write_io_port(hwm_base + EC_DATA_OFFSET, value)
}

pub struct IteDriver<T: LpcIoTransport> {
    transport: T,
    isa_mutex: Option<Arc<IsaBusMutex>>,
    chip: IteChip,
    revision: u8,
    register_port: u16,
    hwm_base: u16,
    saved_bios: Vec<Option<(u8, u8)>>,
    last_written_raw: Vec<Option<u8>>,
}

impl<T: LpcIoTransport> IteDriver<T> {
    /// Probe SuperIO slots (`0x2E` and `0x4E`) for supported ITE EC/HWM chips and verify `0x90` vendor ID.
    pub fn detect_with_transport(
        mut transport: T,
        isa_mutex: Option<Arc<IsaBusMutex>>,
    ) -> Result<Self, FanError> {
        let _guard = lock_isa(&isa_mutex, 100)?;
        let mut last_chip_err: Option<FanError> = None;

        for &(slot, reg_port, enter_seq) in &ITE_SUPERIO_SLOTS {
            transport.select_slot(slot)?;
            for &key in &enter_seq {
                transport.write_io_port(reg_port, key)?;
            }

            let id_hi = transport.read_sio_byte(SIO_CHIP_ID_HI_REG)?;
            let id_lo = transport.read_sio_byte(SIO_CHIP_ID_LO_REG)?;
            let chip_id = ((id_hi as u16) << 8) | (id_lo as u16);
            let rev = transport.read_sio_byte(SIO_CHIP_REV_REG)? & 0x0F;

            let Some(chip) = IteChip::from_chip_id(chip_id) else {
                if chip_id != 0x0000 && chip_id != 0xFFFF {
                    let _ = transport.write_sio_byte(SIO_EXIT_REG, SIO_EXIT_VAL);
                    last_chip_err = Some(FanError::UnsupportedChip(format!(
                        "ITE id=0x{chip_id:04X}, rev=0x{rev:02X} tại cổng 0x{reg_port:02X}"
                    )));
                }
                continue;
            };

            // Must call `find_bars()` while still in SuperIO extended mode.
            transport.find_bars()?;
            transport.write_sio_byte(SIO_DEV_SELECT_REG, SIO_HWM_LDN)?;

            let addr1 = transport.read_sio_word(SIO_BASE_ADDR_REG)?;
            thread::sleep(Duration::from_millis(1));
            let addr2 = transport.read_sio_word(SIO_BASE_ADDR_REG)?;

            transport.write_sio_byte(SIO_EXIT_REG, SIO_EXIT_VAL)?;

            if addr1 != addr2 {
                last_chip_err = Some(FanError::InvalidBaseAddress(addr1));
                continue;
            }

            let mut hwm_base = addr1;
            if (hwm_base & 0x07) == 0x05 {
                hwm_base &= 0xFFF8;
            }
            if is_invalid_runtime_base(hwm_base) {
                last_chip_err = Some(FanError::InvalidBaseAddress(hwm_base));
                continue;
            }

            let vendor_id = read_ec_byte_io(&mut transport, hwm_base, EC_VENDOR_ID_REG)?;
            if vendor_id != ITE_VENDOR_ID {
                last_chip_err = Some(FanError::UnsupportedChip(format!(
                    "Sai Vendor ID ITE tại 0x{hwm_base:04X} (nhận 0x{vendor_id:02X}, cần 0x{ITE_VENDOR_ID:02X})"
                )));
                continue;
            }

            let ch_count = chip.channel_count();
            return Ok(Self {
                transport,
                isa_mutex,
                chip,
                revision: rev,
                register_port: reg_port,
                hwm_base,
                saved_bios: vec![None; ch_count],
                last_written_raw: vec![None; ch_count],
            });
        }

        Err(last_chip_err.unwrap_or_else(|| {
            FanError::UnsupportedChip("Không phát hiện chip ITE IT86xx/IT87xx trên cổng 0x2E/0x4E".into())
        }))
    }

    pub fn chip(&self) -> IteChip {
        self.chip
    }

    pub fn revision(&self) -> u8 {
        self.revision
    }

    pub fn register_port(&self) -> u16 {
        self.register_port
    }

    pub fn hwm_base(&self) -> u16 {
        self.hwm_base
    }

    pub fn channel_count(&self) -> usize {
        self.chip.channel_count()
    }

    pub fn is_channel_controlled(&self, index: usize) -> bool {
        index < self.saved_bios.len() && self.saved_bios[index].is_some()
    }

    pub fn controlled_channel_count(&self) -> usize {
        self.saved_bios.iter().filter(|s| s.is_some()).count()
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    fn read_ec_byte(&mut self, reg: u8) -> Result<u8, FanError> {
        read_ec_byte_io(&mut self.transport, self.hwm_base, reg)
    }

    fn write_ec_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError> {
        write_ec_byte_io(&mut self.transport, self.hwm_base, reg, value)
    }

    /// Read current hardware PWM % and 16-bit fan RPM for all channels supported by this chip.
    pub fn read_channel_telemetry(&mut self) -> Result<Vec<ChannelHardwareReadout>, FanError> {
        let _guard = lock_isa(&self.isa_mutex, 20)?;
        let count = self.channel_count();
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let pwm_raw = self.read_ec_byte(FAN_PWM_CTRL_EXT_REG[i])?;
            // Reading low tach register first latches the extended high byte in ITE ECs.
            let tach_lo = self.read_ec_byte(FAN_TACH_REG[i])?;
            let tach_ext = self.read_ec_byte(FAN_TACH_EXT_REG[i])?;
            out.push(ChannelHardwareReadout {
                pwm_percent: (pwm_raw as f32 / 2.55).clamp(0.0, 100.0),
                rpm: decode_ite_16bit_rpm(tach_lo, tach_ext),
            });
        }
        Ok(out)
    }

    /// Save original `(FAN_PWM_CTRL_REG, FAN_PWM_CTRL_EXT_REG)` on first manual override,
    /// clear bit 7 of `FAN_PWM_CTRL_REG` to switch to Software/Manual mode, and write raw PWM (`0..=255`)
    /// to `FAN_PWM_CTRL_EXT_REG`. Skips I/O if `raw` matches last write unless `force` is true.
    pub fn set_channel_pwm_percent(
        &mut self,
        index: usize,
        pct: f32,
        force: bool,
    ) -> Result<u8, FanError> {
        if index >= self.channel_count() {
            return Err(FanError::InvalidChannel(index));
        }

        let raw = (pct.clamp(0.0, 100.0) * 2.55).round().clamp(0.0, 255.0) as u8;
        if !force && self.saved_bios[index].is_some() && self.last_written_raw[index] == Some(raw) {
            return Ok(raw);
        }

        let _guard = lock_isa(&self.isa_mutex, 20)?;

        let orig_ctrl = if let Some((ctrl, _)) = self.saved_bios[index] {
            ctrl
        } else {
            let ctrl = self.read_ec_byte(FAN_PWM_CTRL_REG[index])?;
            let ext = self.read_ec_byte(FAN_PWM_CTRL_EXT_REG[index])?;
            self.saved_bios[index] = Some((ctrl, ext));
            log_info(format!(
                "Quạt {} #{}: đã lưu trạng thái BIOS gốc (ctrl=0x{:02X}, ext=0x{:02X}) trước khi chuyển sang Manual",
                self.chip.name(),
                index + 1,
                ctrl,
                ext
            ));
            ctrl
        };

        self.write_ec_byte(FAN_PWM_CTRL_REG[index], orig_ctrl & 0x7F)?;
        self.write_ec_byte(FAN_PWM_CTRL_EXT_REG[index], raw)?;
        self.last_written_raw[index] = Some(raw);
        Ok(raw)
    }

    /// Restore original BIOS `FAN_PWM_CTRL_REG` and `FAN_PWM_CTRL_EXT_REG` for one channel.
    pub fn restore_channel_bios(&mut self, index: usize) -> Result<bool, FanError> {
        if index >= self.channel_count() {
            return Err(FanError::InvalidChannel(index));
        }
        let Some((orig_ctrl, orig_ext)) = self.saved_bios[index] else {
            return Ok(false);
        };

        let _guard = lock_isa(&self.isa_mutex, 100)?;
        self.write_ec_byte(FAN_PWM_CTRL_REG[index], orig_ctrl)?;
        self.write_ec_byte(FAN_PWM_CTRL_EXT_REG[index], orig_ext)?;
        self.saved_bios[index] = None;
        self.last_written_raw[index] = None;
        log_info(format!(
            "Quạt {} #{}: đã trả về BIOS Auto (ctrl=0x{:02X}, ext=0x{:02X})",
            self.chip.name(),
            index + 1,
            orig_ctrl,
            orig_ext
        ));
        Ok(true)
    }

    /// Restore all channels whose BIOS state was saved. Returns the count restored.
    pub fn restore_all_bios(&mut self) -> usize {
        let mut restored = 0usize;
        for idx in 0..self.channel_count() {
            if self.saved_bios[idx].is_some() {
                match self.restore_channel_bios(idx) {
                    Ok(true) => restored += 1,
                    Ok(false) => {}
                    Err(e) => {
                        log_warn(format!(
                            "Lỗi khi trả kênh quạt {} #{} về BIOS Auto: {e}",
                            self.chip.name(),
                            idx + 1
                        ));
                    }
                }
            }
        }
        restored
    }
}

impl<T: LpcIoTransport> Drop for IteDriver<T> {
    fn drop(&mut self) {
        let restored = self.restore_all_bios();
        if restored > 0 {
            log_info(format!(
                "Drop IteDriver ({}): đã trả {restored} kênh quạt về BIOS Auto an toàn",
                self.chip.name()
            ));
        }
    }
}

impl<T: LpcIoTransport + Send> SuperIoFanController for IteDriver<T> {
    fn vendor(&self) -> SuperIoVendor {
        SuperIoVendor::Ite
    }

    fn chip_name(&self) -> &'static str {
        self.chip.name()
    }

    fn chip_slug(&self) -> &'static str {
        self.chip.slug()
    }

    fn revision(&self) -> u8 {
        self.revision
    }

    fn register_port(&self) -> u16 {
        self.register_port
    }

    fn hwm_base(&self) -> u16 {
        self.hwm_base
    }

    fn control_count(&self) -> usize {
        self.channel_count()
    }

    fn tach_count(&self) -> usize {
        self.channel_count()
    }

    fn is_channel_controlled(&self, index: usize) -> bool {
        self.is_channel_controlled(index)
    }

    fn controlled_channel_count(&self) -> usize {
        self.controlled_channel_count()
    }

    fn read_hardware_snapshot(&mut self) -> Result<SuperIoHardwareSnapshot, FanError> {
        let readouts = self.read_channel_telemetry()?;
        let mut control_pwm_percent = Vec::with_capacity(readouts.len());
        let mut tach_rpm = Vec::with_capacity(readouts.len());
        for r in readouts {
            control_pwm_percent.push(r.pwm_percent);
            tach_rpm.push(r.rpm);
        }
        Ok(SuperIoHardwareSnapshot {
            control_pwm_percent,
            tach_rpm,
        })
    }

    fn set_channel_pwm_percent(
        &mut self,
        index: usize,
        pct: f32,
        force: bool,
    ) -> Result<u8, FanError> {
        self.set_channel_pwm_percent(index, pct, force)
    }

    fn restore_channel_bios(&mut self, index: usize) -> Result<bool, FanError> {
        self.restore_channel_bios(index)
    }

    fn restore_all_bios(&mut self) -> usize {
        self.restore_all_bios()
    }
}

fn lock_isa(
    isa_mutex: &Option<Arc<IsaBusMutex>>,
    timeout_ms: u32,
) -> Result<Option<IsaBusGuard>, FanError> {
    match isa_mutex {
        Some(m) => Ok(Some(m.lock(timeout_ms)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MockIteTransport {
        selected_slot: u8,
        target_slot: u8,
        enter_seq_progress: usize,
        sio_active_slot: Option<u8>,
        found_bars: bool,
        ldn: u8,
        hwm_base: u16,
        chip_id: u16,
        chip_rev: u8,
        current_ec_reg: u8,
        ec_regs: HashMap<u8, u8>,
        write_log: Vec<(u8, u8)>,
    }

    impl MockIteTransport {
        fn new_it8688e(slot: u8, hwm_base: u16) -> Self {
            let mut m = Self {
                target_slot: slot,
                hwm_base,
                chip_id: 0x8688,
                chip_rev: 0x01,
                ..Default::default()
            };
            m.ec_regs.insert(EC_VENDOR_ID_REG, ITE_VENDOR_ID);
            // Default BIOS SmartGuardian mode (bit 7 = 1) & duty cycle
            m.ec_regs.insert(FAN_PWM_CTRL_REG[0], 0x80);
            m.ec_regs.insert(FAN_PWM_CTRL_EXT_REG[0], 0x66);
            m.ec_regs.insert(FAN_PWM_CTRL_REG[1], 0x82);
            m.ec_regs.insert(FAN_PWM_CTRL_EXT_REG[1], 0x80);
            m
        }
    }

    impl LpcIoTransport for MockIteTransport {
        fn select_slot(&mut self, slot: u8) -> Result<(), FanError> {
            self.selected_slot = slot;
            self.enter_seq_progress = 0;
            Ok(())
        }

        fn find_bars(&mut self) -> Result<(), FanError> {
            assert!(
                self.sio_active_slot.is_some(),
                "find_bars() must be called while inside SuperIO Extended Mode"
            );
            self.found_bars = true;
            Ok(())
        }

        fn read_io_port(&mut self, port: u16) -> Result<u8, FanError> {
            if port == self.hwm_base + EC_DATA_OFFSET {
                return Ok(*self.ec_regs.get(&self.current_ec_reg).unwrap_or(&0x00));
            }
            Ok(0xFF)
        }

        fn write_io_port(&mut self, port: u16, value: u8) -> Result<(), FanError> {
            let expected_port = if self.target_slot == 0 { 0x002E } else { 0x004E };
            if port == 0x002E || port == 0x004E {
                if port == expected_port {
                    let expected_seq = ITE_SUPERIO_SLOTS[self.target_slot as usize].2;
                    if self.enter_seq_progress < expected_seq.len()
                        && value == expected_seq[self.enter_seq_progress]
                    {
                        self.enter_seq_progress += 1;
                        if self.enter_seq_progress == expected_seq.len() {
                            self.sio_active_slot = Some(self.target_slot);
                        }
                    } else {
                        self.enter_seq_progress = 0;
                    }
                }
                return Ok(());
            }

            if port == self.hwm_base + EC_ADDR_OFFSET {
                self.current_ec_reg = value;
            } else if port == self.hwm_base + EC_DATA_OFFSET {
                self.ec_regs.insert(self.current_ec_reg, value);
                self.write_log.push((self.current_ec_reg, value));
            }
            Ok(())
        }

        fn read_sio_byte(&mut self, reg: u8) -> Result<u8, FanError> {
            if self.sio_active_slot != Some(self.target_slot) {
                return Ok(0xFF);
            }
            match reg {
                SIO_CHIP_ID_HI_REG => Ok((self.chip_id >> 8) as u8),
                SIO_CHIP_ID_LO_REG => Ok((self.chip_id & 0xFF) as u8),
                SIO_CHIP_REV_REG => Ok(self.chip_rev),
                _ => Ok(0x00),
            }
        }

        fn read_sio_word(&mut self, reg: u8) -> Result<u16, FanError> {
            if self.sio_active_slot == Some(self.target_slot)
                && reg == SIO_BASE_ADDR_REG
                && self.ldn == SIO_HWM_LDN
            {
                Ok(self.hwm_base | 5)
            } else {
                Ok(0xFFFF)
            }
        }

        fn write_sio_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError> {
            if reg == SIO_DEV_SELECT_REG {
                self.ldn = value;
            } else if reg == SIO_EXIT_REG && value == SIO_EXIT_VAL {
                self.sio_active_slot = None;
                self.enter_seq_progress = 0;
            }
            Ok(())
        }
    }

    #[test]
    fn mock_detect_it8688e_read_rpm_and_restore_bios_on_drop() {
        // Count = 500 -> 1_350_000 / (2 * 500) = 1350 RPM
        let rpm = decode_ite_16bit_rpm(0xF4, 0x01).unwrap();
        assert!((rpm - 1350.0).abs() < 0.01);
        assert_eq!(decode_ite_16bit_rpm(0x00, 0x00), Some(0.0));
        assert_eq!(decode_ite_16bit_rpm(0xFF, 0xFF), Some(0.0));
        assert_eq!(decode_ite_16bit_rpm(0x20, 0x00), None);

        let mut mock = MockIteTransport::new_it8688e(0, 0x0A30);
        // Channel 0 tach count = 500 (1350 RPM)
        mock.ec_regs.insert(FAN_TACH_REG[0], 0xF4);
        mock.ec_regs.insert(FAN_TACH_EXT_REG[0], 0x01);
        // Channel 2 tach count = 0xFFFF (0 RPM), PWM = 255 (100%)
        mock.ec_regs.insert(FAN_PWM_CTRL_EXT_REG[2], 255);
        mock.ec_regs.insert(FAN_TACH_REG[2], 0xFF);
        mock.ec_regs.insert(FAN_TACH_EXT_REG[2], 0xFF);

        let shared_log: Arc<parking_lot::Mutex<Vec<(u8, u8)>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));

        struct LogMock {
            inner: MockIteTransport,
            shared: Arc<parking_lot::Mutex<Vec<(u8, u8)>>>,
        }

        impl LpcIoTransport for LogMock {
            fn select_slot(&mut self, slot: u8) -> Result<(), FanError> {
                self.inner.select_slot(slot)
            }
            fn find_bars(&mut self) -> Result<(), FanError> {
                self.inner.find_bars()
            }
            fn read_io_port(&mut self, port: u16) -> Result<u8, FanError> {
                self.inner.read_io_port(port)
            }
            fn write_io_port(&mut self, port: u16, value: u8) -> Result<(), FanError> {
                let prev = self.inner.write_log.len();
                self.inner.write_io_port(port, value)?;
                if self.inner.write_log.len() > prev {
                    self.shared.lock().push(*self.inner.write_log.last().unwrap());
                }
                Ok(())
            }
            fn read_sio_byte(&mut self, reg: u8) -> Result<u8, FanError> {
                self.inner.read_sio_byte(reg)
            }
            fn read_sio_word(&mut self, reg: u8) -> Result<u16, FanError> {
                self.inner.read_sio_word(reg)
            }
            fn write_sio_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError> {
                self.inner.write_sio_byte(reg, value)
            }
        }

        let wrapped = LogMock {
            inner: mock,
            shared: Arc::clone(&shared_log),
        };

        {
            let mut drv = IteDriver::detect_with_transport(wrapped, None).expect("detect IT8688E");
            assert_eq!(drv.vendor(), SuperIoVendor::Ite);
            assert_eq!(drv.chip(), IteChip::It8688E);
            assert_eq!(drv.chip_name(), "IT8688E");
            assert_eq!(drv.chip_slug(), "it8688e");
            assert_eq!(drv.revision(), 0x01);
            assert_eq!(drv.register_port(), 0x002E);
            assert_eq!(drv.hwm_base(), 0x0A30);
            assert_eq!(drv.channel_count(), 6);
            assert!(drv.transport().inner.found_bars);
            assert!(drv.transport().inner.sio_active_slot.is_none());

            let snap = drv.read_hardware_snapshot().unwrap();
            assert_eq!(snap.control_pwm_percent.len(), 6);
            assert_eq!(snap.tach_rpm.len(), 6);
            assert!((snap.tach_rpm[0].unwrap() - 1350.0).abs() < 0.1);
            assert!((snap.control_pwm_percent[2] - 100.0).abs() < 0.01);
            assert_eq!(snap.tach_rpm[2], Some(0.0));

            let raw0 = drv.set_channel_pwm_percent(0, 50.0, false).unwrap();
            assert_eq!(raw0, 128);
            assert!(drv.is_channel_controlled(0));

            let writes_after_first = shared_log.lock().len();
            // Duplicate write without force must skip hardware I/O
            let raw0_dup = drv.set_channel_pwm_percent(0, 50.0, false).unwrap();
            assert_eq!(raw0_dup, 128);
            assert_eq!(shared_log.lock().len(), writes_after_first);

            let raw1 = drv.set_channel_pwm_percent(1, 80.0, false).unwrap();
            assert_eq!(raw1, 204);
            assert_eq!(drv.controlled_channel_count(), 2);
            // Drop restores ch0 (0x80, 0x66) and ch1 (0x82, 0x80)
        }

        let log = shared_log.lock();
        let n = log.len();
        assert!(n >= 8);
        assert_eq!(log[n - 4], (FAN_PWM_CTRL_REG[0], 0x80));
        assert_eq!(log[n - 3], (FAN_PWM_CTRL_EXT_REG[0], 0x66));
        assert_eq!(log[n - 2], (FAN_PWM_CTRL_REG[1], 0x82));
        assert_eq!(log[n - 1], (FAN_PWM_CTRL_EXT_REG[1], 0x80));
    }
}
