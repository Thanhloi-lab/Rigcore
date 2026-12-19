use std::sync::Arc;

use super::ite::IteDriver;
use super::nct6799d::{LpcIoTransport, Nct6799dDriver};
use super::pawnio::IsaBusMutex;
use super::FanError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuperIoVendor {
    Nuvoton,
    Ite,
}

#[derive(Debug, Clone, Default)]
pub struct SuperIoHardwareSnapshot {
    pub control_pwm_percent: Vec<f32>,
    pub tach_rpm: Vec<Option<f32>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FanSensorSource {
    SuperIo {
        index: usize,
    },
    Cpuid {
        device_name: String,
        sensor_name: String,
        sensor_id: i32,
    },
}

#[derive(Debug, Clone)]
pub struct DiscoveredFanSensor {
    pub id: String,
    pub source: FanSensorSource,
    pub name: String,
    pub rpm: Option<f32>,
    pub paired_control_index: Option<usize>,
}

pub fn superio_fan_sensor_id(chip_slug: &str, tach_index: usize) -> String {
    format!("/lpc/{chip_slug}/fan/{tach_index}")
}

pub fn superio_control_id(chip_slug: &str, control_index: usize) -> String {
    format!("/lpc/{chip_slug}/control/{control_index}")
}

pub trait SuperIoFanController: Send {
    fn vendor(&self) -> SuperIoVendor;
    fn chip_name(&self) -> &'static str;
    fn chip_slug(&self) -> &'static str;
    fn revision(&self) -> u8;
    fn register_port(&self) -> u16;
    fn hwm_base(&self) -> u16;
    fn control_count(&self) -> usize;
    fn tach_count(&self) -> usize;
    fn is_channel_controlled(&self, index: usize) -> bool;
    fn controlled_channel_count(&self) -> usize;
    fn read_hardware_snapshot(&mut self) -> Result<SuperIoHardwareSnapshot, FanError>;
    fn set_channel_pwm_percent(
        &mut self,
        index: usize,
        pct: f32,
        force: bool,
    ) -> Result<u8, FanError>;
    fn restore_channel_bios(&mut self, index: usize) -> Result<bool, FanError>;
    fn restore_all_bios(&mut self) -> usize;
}

/// Probe supported SuperIO fan controllers (`Nuvoton` first, then `ITE`).
pub fn detect_superio_controller<T: LpcIoTransport + Send + 'static>(
    transport: T,
    isa_mutex: Option<Arc<IsaBusMutex>>,
) -> Result<Box<dyn SuperIoFanController>, FanError> {
    match Nct6799dDriver::try_detect_with_transport(transport, isa_mutex.clone()) {
        Ok(nuv) => Ok(Box::new(nuv)),
        Err((transport, nuv_err)) => match IteDriver::detect_with_transport(transport, isa_mutex) {
            Ok(ite) => Ok(Box::new(ite)),
            Err(ite_err) => Err(FanError::UnsupportedChip(format!(
                "Không tìm thấy chip SuperIO được hỗ trợ (Nuvoton: {nuv_err}; ITE: {ite_err})"
            ))),
        },
    }
}
