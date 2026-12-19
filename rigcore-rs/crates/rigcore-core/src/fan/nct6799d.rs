use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::system::{log_info, log_warn};

use super::pawnio::{IsaBusGuard, IsaBusMutex};
use super::superio::{SuperIoFanController, SuperIoHardwareSnapshot, SuperIoVendor};
use super::FanError;

/// Abstract SuperIO + ISA I/O port transport implemented by `PawnIoLpcTransport` in production
/// and by `MockLpcTransport` in unit tests (so tests never touch real hardware).
pub trait LpcIoTransport {
    fn select_slot(&mut self, slot: u8) -> Result<(), FanError>;
    fn find_bars(&mut self) -> Result<(), FanError>;
    fn read_io_port(&mut self, port: u16) -> Result<u8, FanError>;
    fn write_io_port(&mut self, port: u16, value: u8) -> Result<(), FanError>;
    fn read_sio_byte(&mut self, reg: u8) -> Result<u8, FanError>;
    fn read_sio_word(&mut self, reg: u8) -> Result<u16, FanError>;
    fn write_sio_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError>;
}

const SUPERIO_SLOTS: [(u8, u16, u16); 2] = [(0, 0x002E, 0x002F), (1, 0x004E, 0x004F)];
const ENTER_KEY_WINBOND_NUVOTON: u8 = 0x87;
const EXIT_KEY_WINBOND_NUVOTON: u8 = 0xAA;

const SIO_CHIP_ID_REG: u8 = 0x20;
const SIO_CHIP_REV_REG: u8 = 0x21;
const SIO_DEV_SELECT_REG: u8 = 0x07;
const SIO_HWM_LDN: u8 = 0x0B;
const SIO_BASE_ADDR_REG: u8 = 0x60;
const SIO_IO_SPACE_LOCK_REG: u8 = 0x28;

const HWM_ADDR_OFFSET: u16 = 5;
const HWM_DATA_OFFSET: u16 = 6;
const HWM_BANK_SELECT_REG: u8 = 0x4E;

const VENDOR_ID_HIGH_REG: u16 = 0x804F;
const VENDOR_ID_LOW_REG: u16 = 0x004F;
const NUVOTON_VENDOR_ID: u16 = 0x5CA3;

pub const FAN_PWM_OUT_REG_EXTENDED: [u16; 7] =
    [0x0001, 0x0003, 0x0011, 0x0013, 0x0015, 0x0A09, 0x0B09];
pub const FAN_PWM_OUT_REG_LEGACY: [u16; 7] =
    [0x0001, 0x0003, 0x0011, 0x0013, 0x0015, 0x0017, 0x0029];
pub const FAN_PWM_COMMAND_REG: [u16; 7] =
    [0x0109, 0x0209, 0x0309, 0x0809, 0x0909, 0x0A09, 0x0B09];
pub const FAN_CONTROL_MODE_REG: [u16; 7] =
    [0x0102, 0x0202, 0x0302, 0x0802, 0x0902, 0x0A02, 0x0B02];
pub const FAN_COUNT_REG: [u16; 7] =
    [0x04B0, 0x04B2, 0x04B4, 0x04B6, 0x04B8, 0x04BA, 0x04CC];
pub const FAN_RPM_REG_6779D: [u16; 5] = [0x04C0, 0x04C2, 0x04C4, 0x04C6, 0x04C8];

const MAX_FAN_COUNT: u16 = 8191;
const MIN_FAN_COUNT: u16 = 21;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NuvotonChip {
    Nct6799D,
    Nct6798D,
    Nct6797D,
    Nct6796D,
    Nct6796DR,
    Nct6795D,
    Nct6793D,
    Nct6792D,
    Nct6792DA,
    Nct6791D,
    Nct6779D,
}

impl NuvotonChip {
    pub fn from_id_rev(id: u8, rev: u8) -> Option<Self> {
        match (id, rev) {
            (0xD8, 0x02) => Some(Self::Nct6799D),
            (0xD4, 0x2B) => Some(Self::Nct6798D),
            (0xD4, 0x51) => Some(Self::Nct6797D),
            (0xD4, 0x2A) => Some(Self::Nct6796DR),
            (0xD4, 0x23) => Some(Self::Nct6796D),
            (0xD3, 0x52) => Some(Self::Nct6795D),
            (0xD1, 0x21) => Some(Self::Nct6793D),
            (0xC9, 0x11) => Some(Self::Nct6792D),
            (0xC9, 0x13) => Some(Self::Nct6792DA),
            (0xC8, 0x03) => Some(Self::Nct6791D),
            (0xC5, r) if (r & 0xF0) == 0x60 => Some(Self::Nct6779D),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Nct6799D => "NCT6799D",
            Self::Nct6798D => "NCT6798D",
            Self::Nct6797D => "NCT6797D",
            Self::Nct6796D => "NCT6796D",
            Self::Nct6796DR => "NCT6796DR",
            Self::Nct6795D => "NCT6795D",
            Self::Nct6793D => "NCT6793D",
            Self::Nct6792D => "NCT6792D",
            Self::Nct6792DA => "NCT6792DA",
            Self::Nct6791D => "NCT6791D",
            Self::Nct6779D => "NCT6779D",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Nct6799D => "nct6799d",
            Self::Nct6798D => "nct6798d",
            Self::Nct6797D => "nct6797d",
            Self::Nct6796DR => "nct6796dr",
            Self::Nct6796D => "nct6796d",
            Self::Nct6795D => "nct6795d",
            Self::Nct6793D => "nct6793d",
            Self::Nct6792D => "nct6792d",
            Self::Nct6792DA => "nct6792da",
            Self::Nct6791D => "nct6791d",
            Self::Nct6779D => "nct6779d",
        }
    }

    pub fn channel_count(self) -> usize {
        match self {
            Self::Nct6799D | Self::Nct6798D | Self::Nct6797D | Self::Nct6796DR => 7,
            Self::Nct6796D | Self::Nct6795D | Self::Nct6793D | Self::Nct6792D | Self::Nct6792DA | Self::Nct6791D => 6,
            Self::Nct6779D => 5,
        }
    }

    pub fn uses_extended_pwm_out(self) -> bool {
        matches!(self, Self::Nct6799D | Self::Nct6798D | Self::Nct6797D)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChannelHardwareReadout {
    pub pwm_percent: f32,
    pub rpm: Option<f32>,
}

pub fn decode_13bit_fan_rpm(high: u8, low: u8) -> Option<f32> {
    let count = ((high as u16) << 5) | ((low as u16) & 0x1F);
    if count >= MAX_FAN_COUNT {
        Some(0.0)
    } else if count >= MIN_FAN_COUNT {
        Some(1_350_000.0 / count as f32)
    } else {
        None
    }
}

pub fn decode_16bit_direct_rpm(high: u8, low: u8) -> Option<f32> {
    let raw = ((high as u16) << 8) | (low as u16);
    if raw == 0 || raw == 0xFFFF {
        Some(0.0)
    } else {
        Some(raw as f32)
    }
}

fn is_invalid_runtime_base(addr: u16) -> bool {
    addr < 0x0100 || (addr & 0xF007) != 0
}

fn read_hwm_byte_io<T: LpcIoTransport>(
    transport: &mut T,
    hwm_base: u16,
    address: u16,
) -> Result<u8, FanError> {
    let bank = (address >> 8) as u8;
    let reg = (address & 0xFF) as u8;
    let addr_port = hwm_base + HWM_ADDR_OFFSET;
    let data_port = hwm_base + HWM_DATA_OFFSET;
    transport.write_io_port(addr_port, HWM_BANK_SELECT_REG)?;
    transport.write_io_port(data_port, bank)?;
    transport.write_io_port(addr_port, reg)?;
    transport.read_io_port(data_port)
}

fn write_hwm_byte_io<T: LpcIoTransport>(
    transport: &mut T,
    hwm_base: u16,
    address: u16,
    value: u8,
) -> Result<(), FanError> {
    let bank = (address >> 8) as u8;
    let reg = (address & 0xFF) as u8;
    let addr_port = hwm_base + HWM_ADDR_OFFSET;
    let data_port = hwm_base + HWM_DATA_OFFSET;
    transport.write_io_port(addr_port, HWM_BANK_SELECT_REG)?;
    transport.write_io_port(data_port, bank)?;
    transport.write_io_port(addr_port, reg)?;
    transport.write_io_port(data_port, value)
}

fn read_vendor_id_io<T: LpcIoTransport>(
    transport: &mut T,
    hwm_base: u16,
) -> Result<u16, FanError> {
    let hi = read_hwm_byte_io(transport, hwm_base, VENDOR_ID_HIGH_REG)?;
    let lo = read_hwm_byte_io(transport, hwm_base, VENDOR_ID_LOW_REG)?;
    Ok(((hi as u16) << 8) | (lo as u16))
}

fn unlock_io_space_io<T: LpcIoTransport>(
    transport: &mut T,
    register_port: u16,
) -> Result<(), FanError> {
    let slot = if register_port == 0x002E { 0 } else { 1 };
    transport.select_slot(slot)?;
    transport.write_io_port(register_port, ENTER_KEY_WINBOND_NUVOTON)?;
    transport.write_io_port(register_port, ENTER_KEY_WINBOND_NUVOTON)?;
    let lock_val = transport.read_sio_byte(SIO_IO_SPACE_LOCK_REG)?;
    if (lock_val & 0x10) != 0 {
        transport.write_sio_byte(SIO_IO_SPACE_LOCK_REG, lock_val & !0x10)?;
    }
    transport.write_io_port(register_port, EXIT_KEY_WINBOND_NUVOTON)
}

pub struct Nct6799dDriver<T: LpcIoTransport> {
    transport: T,
    isa_mutex: Option<Arc<IsaBusMutex>>,
    chip: NuvotonChip,
    revision: u8,
    register_port: u16,
    hwm_base: u16,
    saved_bios: Vec<Option<(u8, u8)>>,
    last_written_raw: Vec<Option<u8>>,
}

impl<T: LpcIoTransport> Nct6799dDriver<T> {
    /// Probe SuperIO slots (`0x2E` and `0x4E`), unlock Nuvoton IO space, verify `0x5CA3` vendor ID.
    /// Returns the `transport` inside `Err((transport, err))` when detection fails so callers
    /// can continue probing other SuperIO vendors (e.g. ITE).
    pub fn try_detect_with_transport(
        mut transport: T,
        isa_mutex: Option<Arc<IsaBusMutex>>,
    ) -> Result<Self, (T, FanError)> {
        let _guard = match lock_isa(&isa_mutex, 100) {
            Ok(g) => g,
            Err(e) => return Err((transport, e)),
        };
        let mut last_chip_err: Option<FanError> = None;

        for &(slot, reg_port, _val_port) in &SUPERIO_SLOTS {
            if let Err(e) = transport.select_slot(slot) {
                return Err((transport, e));
            }
            if let Err(e) = transport.write_io_port(reg_port, ENTER_KEY_WINBOND_NUVOTON) {
                return Err((transport, e));
            }
            if let Err(e) = transport.write_io_port(reg_port, ENTER_KEY_WINBOND_NUVOTON) {
                return Err((transport, e));
            }

            let chip_id = match transport.read_sio_byte(SIO_CHIP_ID_REG) {
                Ok(v) => v,
                Err(e) => {
                    let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                    return Err((transport, e));
                }
            };
            let chip_rev = match transport.read_sio_byte(SIO_CHIP_REV_REG) {
                Ok(v) => v,
                Err(e) => {
                    let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                    return Err((transport, e));
                }
            };

            let Some(chip) = NuvotonChip::from_id_rev(chip_id, chip_rev) else {
                let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                if chip_id != 0x00 && chip_id != 0xFF {
                    last_chip_err = Some(FanError::UnsupportedChip(format!(
                        "id=0x{chip_id:02X}, rev=0x{chip_rev:02X} tại cổng 0x{reg_port:02X}"
                    )));
                }
                continue;
            };

            // Must call `find_bars()` while still in SuperIO extended function mode.
            if let Err(e) = transport.find_bars() {
                let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                return Err((transport, e));
            }
            if let Err(e) = transport.write_sio_byte(SIO_DEV_SELECT_REG, SIO_HWM_LDN) {
                let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                return Err((transport, e));
            }

            let addr1 = match transport.read_sio_word(SIO_BASE_ADDR_REG) {
                Ok(v) => v,
                Err(e) => {
                    let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                    return Err((transport, e));
                }
            };
            thread::sleep(Duration::from_millis(1));
            let addr2 = match transport.read_sio_word(SIO_BASE_ADDR_REG) {
                Ok(v) => v,
                Err(e) => {
                    let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                    return Err((transport, e));
                }
            };

            if addr1 == addr2 {
                let lock_val = match transport.read_sio_byte(SIO_IO_SPACE_LOCK_REG) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                        return Err((transport, e));
                    }
                };
                if (lock_val & 0x10) != 0 {
                    if let Err(e) =
                        transport.write_sio_byte(SIO_IO_SPACE_LOCK_REG, lock_val & !0x10)
                    {
                        let _ = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON);
                        return Err((transport, e));
                    }
                }
            }
            if let Err(e) = transport.write_io_port(reg_port, EXIT_KEY_WINBOND_NUVOTON) {
                return Err((transport, e));
            }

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

            let mut vendor = match read_vendor_id_io(&mut transport, hwm_base) {
                Ok(v) => v,
                Err(e) => return Err((transport, e)),
            };
            if vendor != NUVOTON_VENDOR_ID {
                if let Err(e) = unlock_io_space_io(&mut transport, reg_port) {
                    return Err((transport, e));
                }
                vendor = match read_vendor_id_io(&mut transport, hwm_base) {
                    Ok(v) => v,
                    Err(e) => return Err((transport, e)),
                };
            }
            if vendor != NUVOTON_VENDOR_ID {
                return Err((transport, FanError::VendorIdMismatch { got: vendor }));
            }

            let ch_count = chip.channel_count();
            return Ok(Self {
                transport,
                isa_mutex,
                chip,
                revision: chip_rev,
                register_port: reg_port,
                hwm_base,
                saved_bios: vec![None; ch_count],
                last_written_raw: vec![None; ch_count],
            });
        }

        Err((
            transport,
            last_chip_err.unwrap_or_else(|| {
                FanError::UnsupportedChip(
                    "Không phát hiện chip Nuvoton NCT67xxD trên cổng 0x2E/0x4E".into(),
                )
            }),
        ))
    }

    /// Probe SuperIO slots (`0x2E` and `0x4E`), unlock Nuvoton IO space, verify `0x5CA3` vendor ID.
    pub fn detect_with_transport(
        transport: T,
        isa_mutex: Option<Arc<IsaBusMutex>>,
    ) -> Result<Self, FanError> {
        Self::try_detect_with_transport(transport, isa_mutex).map_err(|(_t, err)| err)
    }

    pub fn chip(&self) -> NuvotonChip {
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

    fn read_hwm_byte(&mut self, address: u16) -> Result<u8, FanError> {
        read_hwm_byte_io(&mut self.transport, self.hwm_base, address)
    }

    fn write_hwm_byte(&mut self, address: u16, value: u8) -> Result<(), FanError> {
        write_hwm_byte_io(&mut self.transport, self.hwm_base, address, value)
    }

    fn read_vendor_id(&mut self) -> Result<u16, FanError> {
        read_vendor_id_io(&mut self.transport, self.hwm_base)
    }

    fn unlock_io_space(&mut self) -> Result<(), FanError> {
        unlock_io_space_io(&mut self.transport, self.register_port)
    }

    fn ensure_vendor_and_unlocked(&mut self) -> Result<(), FanError> {
        let vendor = self.read_vendor_id()?;
        if vendor == NUVOTON_VENDOR_ID {
            return Ok(());
        }
        self.unlock_io_space()?;
        let retry = self.read_vendor_id()?;
        if retry == NUVOTON_VENDOR_ID {
            Ok(())
        } else {
            Err(FanError::VendorIdMismatch { got: retry })
        }
    }

    /// Read current hardware PWM % and fan RPM for all channels supported by this chip.
    pub fn read_channel_telemetry(&mut self) -> Result<Vec<ChannelHardwareReadout>, FanError> {
        let _guard = lock_isa(&self.isa_mutex, 20)?;
        self.ensure_vendor_and_unlocked()?;

        let count = self.channel_count();
        let pwm_out_regs = if self.chip.uses_extended_pwm_out() {
            &FAN_PWM_OUT_REG_EXTENDED
        } else {
            &FAN_PWM_OUT_REG_LEGACY
        };

        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let pwm_raw = self.read_hwm_byte(pwm_out_regs[i])?;
            let rpm = if self.chip == NuvotonChip::Nct6779D {
                let rpm_hi = self.read_hwm_byte(FAN_RPM_REG_6779D[i])?;
                let rpm_lo = self.read_hwm_byte(FAN_RPM_REG_6779D[i] + 1)?;
                decode_16bit_direct_rpm(rpm_hi, rpm_lo)
            } else {
                let rpm_hi = self.read_hwm_byte(FAN_COUNT_REG[i])?;
                let rpm_lo = self.read_hwm_byte(FAN_COUNT_REG[i] + 1)?;
                decode_13bit_fan_rpm(rpm_hi, rpm_lo)
            };
            out.push(ChannelHardwareReadout {
                pwm_percent: (pwm_raw as f32 / 2.55).clamp(0.0, 100.0),
                rpm,
            });
        }
        Ok(out)
    }

    /// Save BIOS control registers on first manual override, switch channel to Manual (`0x00`),
    /// and write raw PWM (`0..=255`). Skips I/O if `raw` matches last write unless `force` is true.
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
        self.ensure_vendor_and_unlocked()?;

        if self.saved_bios[index].is_none() {
            let orig_mode = self.read_hwm_byte(FAN_CONTROL_MODE_REG[index])?;
            let orig_cmd = self.read_hwm_byte(FAN_PWM_COMMAND_REG[index])?;
            self.saved_bios[index] = Some((orig_mode, orig_cmd));
            log_info(format!(
                "Quạt NCT6799D #{}: đã lưu trạng thái BIOS gốc (mode=0x{:02X}, cmd=0x{:02X}) trước khi chuyển sang Manual",
                index + 1,
                orig_mode,
                orig_cmd
            ));
        }

        self.write_hwm_byte(FAN_CONTROL_MODE_REG[index], 0x00)?;
        self.write_hwm_byte(FAN_PWM_COMMAND_REG[index], raw)?;
        self.last_written_raw[index] = Some(raw);
        Ok(raw)
    }

    /// Restore original BIOS `FAN_CONTROL_MODE_REG` and `FAN_PWM_COMMAND_REG` for one channel.
    pub fn restore_channel_bios(&mut self, index: usize) -> Result<bool, FanError> {
        if index >= self.channel_count() {
            return Err(FanError::InvalidChannel(index));
        }
        let Some((orig_mode, orig_cmd)) = self.saved_bios[index] else {
            return Ok(false);
        };

        let _guard = lock_isa(&self.isa_mutex, 100)?;
        self.ensure_vendor_and_unlocked()?;
        self.write_hwm_byte(FAN_CONTROL_MODE_REG[index], orig_mode)?;
        self.write_hwm_byte(FAN_PWM_COMMAND_REG[index], orig_cmd)?;
        self.saved_bios[index] = None;
        self.last_written_raw[index] = None;
        log_info(format!(
            "Quạt NCT6799D #{}: đã trả về BIOS Auto (mode=0x{:02X}, cmd=0x{:02X})",
            index + 1,
            orig_mode,
            orig_cmd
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
                            "Lỗi khi trả kênh quạt #{} về BIOS Auto: {e}",
                            idx + 1
                        ));
                    }
                }
            }
        }
        restored
    }
}

impl<T: LpcIoTransport> Drop for Nct6799dDriver<T> {
    fn drop(&mut self) {
        let restored = self.restore_all_bios();
        if restored > 0 {
            log_info(format!(
                "Drop Nct6799dDriver: đã trả {restored} kênh quạt về BIOS Auto an toàn"
            ));
        }
    }
}

impl<T: LpcIoTransport + Send> SuperIoFanController for Nct6799dDriver<T> {
    fn vendor(&self) -> SuperIoVendor {
        SuperIoVendor::Nuvoton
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
    struct MockLpcTransport {
        selected_slot: u8,
        sio_active_slot: Option<u8>,
        enter_count: [u8; 2],
        found_bars: bool,
        io_space_locked: bool,
        ldn: u8,
        hwm_base: u16,
        chip_id: u8,
        chip_rev: u8,
        current_bank: u8,
        current_reg: u8,
        hwm_regs: HashMap<u16, u8>,
        write_log: Vec<(u16, u8)>,
    }

    impl MockLpcTransport {
        fn new_chip(slot: u8, hwm_base: u16, chip_id: u8, chip_rev: u8) -> Self {
            let mut m = Self {
                hwm_base,
                chip_id,
                chip_rev,
                io_space_locked: true,
                ..Default::default()
            };
            m.hwm_regs.insert(VENDOR_ID_HIGH_REG, 0x5C);
            m.hwm_regs.insert(VENDOR_ID_LOW_REG, 0xA3);
            // Default BIOS fan control modes & commands for ch 0..2
            m.hwm_regs.insert(FAN_CONTROL_MODE_REG[0], 0x05);
            m.hwm_regs.insert(FAN_PWM_COMMAND_REG[0], 0x66);
            m.hwm_regs.insert(FAN_CONTROL_MODE_REG[1], 0x02);
            m.hwm_regs.insert(FAN_PWM_COMMAND_REG[1], 0x80);
            m.hwm_regs.insert(FAN_CONTROL_MODE_REG[2], 0x04);
            m.hwm_regs.insert(FAN_PWM_COMMAND_REG[2], 0x99);
            // Slot hint used inside read/write handlers below
            if slot == 0 {
                m.enter_count = [0, 0];
            }
            m
        }

        fn new_nct6799d(slot: u8, hwm_base: u16) -> Self {
            Self::new_chip(slot, hwm_base, 0xD8, 0x02)
        }

        fn new_nct6779d(slot: u8, hwm_base: u16) -> Self {
            Self::new_chip(slot, hwm_base, 0xC5, 0x60)
        }
    }

    impl LpcIoTransport for MockLpcTransport {
        fn select_slot(&mut self, slot: u8) -> Result<(), FanError> {
            self.selected_slot = slot;
            Ok(())
        }

        fn find_bars(&mut self) -> Result<(), FanError> {
            self.found_bars = true;
            Ok(())
        }

        fn read_io_port(&mut self, port: u16) -> Result<u8, FanError> {
            let data_port = self.hwm_base + HWM_DATA_OFFSET;
            if port == data_port {
                if self.io_space_locked {
                    return Ok(0xFF);
                }
                let full_addr = ((self.current_bank as u16) << 8) | (self.current_reg as u16);
                return Ok(*self.hwm_regs.get(&full_addr).unwrap_or(&0x00));
            }
            Ok(0xFF)
        }

        fn write_io_port(&mut self, port: u16, value: u8) -> Result<(), FanError> {
            if port == 0x002E || port == 0x004E {
                let slot = if port == 0x002E { 0usize } else { 1usize };
                if value == ENTER_KEY_WINBOND_NUVOTON {
                    self.enter_count[slot] = self.enter_count[slot].saturating_add(1);
                    if self.enter_count[slot] >= 2 {
                        self.sio_active_slot = Some(slot as u8);
                    }
                } else if value == EXIT_KEY_WINBOND_NUVOTON {
                    self.enter_count[slot] = 0;
                    self.sio_active_slot = None;
                }
                return Ok(());
            }

            let addr_port = self.hwm_base + HWM_ADDR_OFFSET;
            let data_port = self.hwm_base + HWM_DATA_OFFSET;
            if port == addr_port {
                self.current_reg = value;
            } else if port == data_port {
                if self.current_reg == HWM_BANK_SELECT_REG {
                    self.current_bank = value;
                } else {
                    let full_addr = ((self.current_bank as u16) << 8) | (self.current_reg as u16);
                    self.hwm_regs.insert(full_addr, value);
                    self.write_log.push((full_addr, value));
                }
            }
            Ok(())
        }

        fn read_sio_byte(&mut self, reg: u8) -> Result<u8, FanError> {
            if self.sio_active_slot != Some(0) {
                return Ok(0xFF);
            }
            match reg {
                SIO_CHIP_ID_REG => Ok(self.chip_id),
                SIO_CHIP_REV_REG => Ok(self.chip_rev),
                SIO_IO_SPACE_LOCK_REG => Ok(if self.io_space_locked { 0x10 } else { 0x00 }),
                _ => Ok(0x00),
            }
        }

        fn read_sio_word(&mut self, reg: u8) -> Result<u16, FanError> {
            if self.sio_active_slot == Some(0) && reg == SIO_BASE_ADDR_REG && self.ldn == SIO_HWM_LDN
            {
                // Mimic BIOS reporting base + 5 to exercise masking (`&= 0xFFF8`)
                Ok(self.hwm_base | 5)
            } else {
                Ok(0xFFFF)
            }
        }

        fn write_sio_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError> {
            if reg == SIO_DEV_SELECT_REG {
                self.ldn = value;
            } else if reg == SIO_IO_SPACE_LOCK_REG {
                self.io_space_locked = (value & 0x10) != 0;
            }
            Ok(())
        }
    }

    #[test]
    fn mock_detect_nct6799d_unlocks_io_space_and_verifies_vendor_id() {
        let mock = MockLpcTransport::new_nct6799d(0, 0x0290);
        let drv = Nct6799dDriver::detect_with_transport(mock, None).expect("detect NCT6799D");
        assert_eq!(drv.chip(), NuvotonChip::Nct6799D);
        assert_eq!(drv.revision(), 0x02);
        assert_eq!(drv.hwm_base(), 0x0290);
        assert_eq!(drv.channel_count(), 7);
        assert!(drv.transport().found_bars);
        assert!(!drv.transport().io_space_locked);
        assert!(drv.transport().sio_active_slot.is_none());
    }

    #[test]
    fn mock_save_write_manual_and_restore_bios_on_drop() {
        let mut mock = MockLpcTransport::new_nct6799d(0, 0x0290);
        // Set initial PWM outputs so we don't care
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_EXTENDED[0], 102);

        let shared_log: std::sync::Arc<parking_lot::Mutex<Vec<(u16, u8)>>> =
            std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));

        struct LogMock {
            inner: MockLpcTransport,
            shared: std::sync::Arc<parking_lot::Mutex<Vec<(u16, u8)>>>,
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
                let prev_len = self.inner.write_log.len();
                self.inner.write_io_port(port, value)?;
                if self.inner.write_log.len() > prev_len {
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
            shared: std::sync::Arc::clone(&shared_log),
        };
        {
            let mut drv = Nct6799dDriver::detect_with_transport(wrapped, None).unwrap();
            let raw1 = drv.set_channel_pwm_percent(0, 50.0, false).unwrap();
            assert_eq!(raw1, 128);
            assert!(drv.is_channel_controlled(0));

            let writes_after_first = shared_log.lock().len();
            // Duplicate target must skip hardware writes completely
            let raw_dup = drv.set_channel_pwm_percent(0, 50.0, false).unwrap();
            assert_eq!(raw_dup, 128);
            assert_eq!(shared_log.lock().len(), writes_after_first);

            // Channel 1 too
            let raw2 = drv.set_channel_pwm_percent(1, 80.0, false).unwrap();
            assert_eq!(raw2, 204);
            assert_eq!(drv.controlled_channel_count(), 2);
            // Drop happens right here -> must restore both ch0 and ch1!
        }

        let log = shared_log.lock();
        // Verify ch0 restored to (0x05, 0x66) and ch1 restored to (0x02, 0x80) at the tail
        let n = log.len();
        assert!(n >= 8);
        assert_eq!(log[n - 4], (FAN_CONTROL_MODE_REG[0], 0x05));
        assert_eq!(log[n - 3], (FAN_PWM_COMMAND_REG[0], 0x66));
        assert_eq!(log[n - 2], (FAN_CONTROL_MODE_REG[1], 0x02));
        assert_eq!(log[n - 1], (FAN_PWM_COMMAND_REG[1], 0x80));
    }

    #[test]
    fn mock_13bit_rpm_and_pwm_out_decoding() {
        // Count = 1000 -> 1,350,000 / 1000 = 1350 RPM
        // 1000 = (31 << 5) | 8 => hi = 31, lo = 8
        let rpm = decode_13bit_fan_rpm(31, 8).unwrap();
        assert!((rpm - 1350.0).abs() < 0.01);
        assert_eq!(decode_13bit_fan_rpm(0xFF, 0x1F), Some(0.0));
        assert_eq!(decode_13bit_fan_rpm(0, 10), None);

        let mut mock = MockLpcTransport::new_nct6799d(0, 0x0290);
        // Channel 0: PWM out = 128 (~50.2%), count = 1000 (1350 RPM)
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_EXTENDED[0], 128);
        mock.hwm_regs.insert(FAN_COUNT_REG[0], 31);
        mock.hwm_regs.insert(FAN_COUNT_REG[0] + 1, 8);
        // Channel 5: extended PWM out register = 0x0A09, val = 255 (100%)
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_EXTENDED[5], 255);
        mock.hwm_regs.insert(FAN_COUNT_REG[5], 0xFF);
        mock.hwm_regs.insert(FAN_COUNT_REG[5] + 1, 0x1F);

        let mut drv = Nct6799dDriver::detect_with_transport(mock, None).unwrap();
        let telemetry = drv.read_channel_telemetry().unwrap();
        assert_eq!(telemetry.len(), 7);
        assert!((telemetry[0].pwm_percent - 50.196).abs() < 0.1);
        assert!((telemetry[0].rpm.unwrap() - 1350.0).abs() < 0.1);
        assert!((telemetry[5].pwm_percent - 100.0).abs() < 0.01);
        assert_eq!(telemetry[5].rpm, Some(0.0));
    }

    #[test]
    fn mock_detect_nct6779d_5_channels() {
        let mut mock = MockLpcTransport::new_nct6779d(0, 0x0290);
        // Channel 0: PWM = 128 (~50.2%), 16-bit direct RPM = 1350 (0x0546)
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_LEGACY[0], 128);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[0], 0x05);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[0] + 1, 0x46);
        // Channel 1: RPM = 0x0000 -> 0.0
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_LEGACY[1], 0);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[1], 0x00);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[1] + 1, 0x00);
        // Channel 4: PWM = 255 (100%), RPM = 0xFFFF -> 0.0
        mock.hwm_regs.insert(FAN_PWM_OUT_REG_LEGACY[4], 255);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[4], 0xFF);
        mock.hwm_regs.insert(FAN_RPM_REG_6779D[4] + 1, 0xFF);

        let mut drv = Nct6799dDriver::detect_with_transport(mock, None).expect("detect NCT6779D");
        assert_eq!(drv.chip(), NuvotonChip::Nct6779D);
        assert_eq!(drv.chip_name(), "NCT6779D");
        assert_eq!(drv.chip_slug(), "nct6779d");
        assert_eq!(drv.channel_count(), 5);
        assert_eq!(drv.control_count(), 5);
        assert_eq!(drv.tach_count(), 5);
        assert!(!drv.chip().uses_extended_pwm_out());

        let snap = drv.read_hardware_snapshot().unwrap();
        assert_eq!(snap.control_pwm_percent.len(), 5);
        assert_eq!(snap.tach_rpm.len(), 5);
        assert!((snap.control_pwm_percent[0] - 50.196).abs() < 0.1);
        assert_eq!(snap.tach_rpm[0], Some(1350.0));
        assert_eq!(snap.tach_rpm[1], Some(0.0));
        assert!((snap.control_pwm_percent[4] - 100.0).abs() < 0.01);
        assert_eq!(snap.tach_rpm[4], Some(0.0));
    }
}
