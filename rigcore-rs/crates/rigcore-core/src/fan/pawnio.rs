use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::system::pawnio::{find_pawnio_dll, format_pawnio_version};
use crate::system::pawnio::{find_pawnio_module, NamedBusGuard, NamedBusMutex, PawnIoError, PawnIoSession};

use super::nct6799d::LpcIoTransport;
use super::FanError;

fn map_pawnio_err(err: PawnIoError) -> FanError {
    match err {
        PawnIoError::DllNotFound => FanError::PawnIoDllNotFound,
        PawnIoError::ModuleNotFound { .. } => FanError::LpcIoModuleNotFound,
        PawnIoError::DllLoad(msg) => FanError::DllLoad(msg),
        PawnIoError::Io(e) => FanError::Io(e),
        PawnIoError::HResult { op, hr } => FanError::HResult { op, hr },
        PawnIoError::MutexTimeout { .. } => FanError::IsaBusMutexTimeout,
    }
}

/// Locate the signed PawnIO `LpcIO.bin` bytecode module.
pub fn find_lpcio_bin() -> Option<PathBuf> {
    find_pawnio_module("LpcIO.bin")
}

/// Safe FFI executor around `PawnIOLib.dll` + signed `LpcIO.bin`.
pub struct PawnIoLpcTransport {
    session: PawnIoSession,
}

impl PawnIoLpcTransport {
    pub fn open_default() -> Result<Self, FanError> {
        let session = PawnIoSession::open_default("LpcIO.bin").map_err(map_pawnio_err)?;
        Ok(Self { session })
    }

    pub fn open_from_paths(dll_path: &Path, module_path: &Path) -> Result<Self, FanError> {
        let session =
            PawnIoSession::open_from_paths(dll_path, module_path).map_err(map_pawnio_err)?;
        Ok(Self { session })
    }

    pub fn version(&self) -> u32 {
        self.session.version()
    }

    pub fn dll_path(&self) -> &Path {
        self.session.dll_path()
    }

    pub fn module_path(&self) -> &Path {
        self.session.module_path()
    }
}

impl LpcIoTransport for PawnIoLpcTransport {
    fn select_slot(&mut self, slot: u8) -> Result<(), FanError> {
        self.session
            .execute(c"ioctl_select_slot", &[slot as u64], &mut [])
            .map_err(map_pawnio_err)?;
        Ok(())
    }

    fn find_bars(&mut self) -> Result<(), FanError> {
        self.session
            .execute(c"ioctl_find_bars", &[], &mut [])
            .map_err(map_pawnio_err)?;
        Ok(())
    }

    fn read_io_port(&mut self, port: u16) -> Result<u8, FanError> {
        let mut out = [0u64; 1];
        self.session
            .execute(c"ioctl_pio_inb", &[port as u64], &mut out)
            .map_err(map_pawnio_err)?;
        Ok((out[0] & 0xFF) as u8)
    }

    fn write_io_port(&mut self, port: u16, value: u8) -> Result<(), FanError> {
        self.session
            .execute(c"ioctl_pio_outb", &[port as u64, value as u64], &mut [])
            .map_err(map_pawnio_err)?;
        Ok(())
    }

    fn read_sio_byte(&mut self, reg: u8) -> Result<u8, FanError> {
        let mut out = [0u64; 1];
        self.session
            .execute(c"ioctl_superio_inb", &[reg as u64], &mut out)
            .map_err(map_pawnio_err)?;
        Ok((out[0] & 0xFF) as u8)
    }

    fn read_sio_word(&mut self, reg: u8) -> Result<u16, FanError> {
        let mut out = [0u64; 1];
        self.session
            .execute(c"ioctl_superio_inw", &[reg as u64], &mut out)
            .map_err(map_pawnio_err)?;
        Ok((out[0] & 0xFFFF) as u16)
    }

    fn write_sio_byte(&mut self, reg: u8, value: u8) -> Result<(), FanError> {
        self.session
            .execute(c"ioctl_superio_outb", &[reg as u64, value as u64], &mut [])
            .map_err(map_pawnio_err)?;
        Ok(())
    }
}

/// Cross-process Windows named mutex (`Global\Access_ISABUS.HTP.Method`) used by
/// HWiNFO, LibreHardwareMonitor, and FanControl to serialize SuperIO LPC port access.
pub struct IsaBusMutex {
    inner: Arc<NamedBusMutex>,
}

impl IsaBusMutex {
    pub fn open_or_create() -> Option<Arc<Self>> {
        NamedBusMutex::open_isabus().map(|inner| Arc::new(Self { inner }))
    }

    pub fn lock(self: &Arc<Self>, timeout_ms: u32) -> Result<IsaBusGuard, FanError> {
        let guard = self.inner.lock(timeout_ms).map_err(map_pawnio_err)?;
        Ok(IsaBusGuard { _guard: guard })
    }
}

pub struct IsaBusGuard {
    _guard: NamedBusGuard,
}
