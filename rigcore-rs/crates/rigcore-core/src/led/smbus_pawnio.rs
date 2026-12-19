use std::sync::Arc;

use crate::system::pawnio::{NamedBusMutex, PawnIoError, PawnIoSession};

use super::LedError;

pub const SMBUS_PIIX4_MODULE: &str = "SmbusPIIX4.bin";
pub const SMBUS_MUTEX_TIMEOUT_MS: u32 = 1000;
pub const SMBUS_BLOCK_MAX: usize = 32;

const I2C_SMBUS_WRITE: u64 = 0;
const I2C_SMBUS_READ: u64 = 1;

const I2C_SMBUS_BYTE: u64 = 1;
const I2C_SMBUS_BYTE_DATA: u64 = 2;
const I2C_SMBUS_WORD_DATA: u64 = 3;
const I2C_SMBUS_BLOCK_DATA: u64 = 5;

const SLEEP_MODE_ALWAYS_SLEEP: u64 = 2;
const PIIX4_SIGNATURE_BYTES: &[u8; 5] = b"PIIX4";

pub fn is_spd_address(addr: u8) -> bool {
    (0x50..=0x57).contains(&addr)
}

pub fn ensure_not_spd_write(addr: u8) -> Result<(), LedError> {
    if is_spd_address(addr) {
        return Err(LedError::Protocol(
            "Từ chối ghi vào vùng SPD/EEPROM 0x50..0x57".to_string(),
        ));
    }
    Ok(())
}

/// Pack a 1..=32 byte SMBus block write payload into 5 little-endian `u64` words:
/// byte 0 = length, bytes `1..=len` = payload, remainder zero-padded.
pub fn pack_block_write_words(data: &[u8]) -> Result<[u64; 5], LedError> {
    if data.is_empty() || data.len() > SMBUS_BLOCK_MAX {
        return Err(LedError::Protocol(format!(
            "Độ dài SMBus block write không hợp lệ: {} (cho phép 1..={SMBUS_BLOCK_MAX})",
            data.len()
        )));
    }
    let mut raw = [0u8; 40];
    raw[0] = data.len() as u8;
    raw[1..1 + data.len()].copy_from_slice(data);
    let mut words = [0u64; 5];
    for (i, chunk) in raw.chunks_exact(8).enumerate() {
        let arr: [u8; 8] = chunk.try_into().expect("chunk length is 8");
        words[i] = u64::from_le_bytes(arr);
    }
    Ok(words)
}

pub trait SmbusTransport: Send {
    fn read_byte(&mut self, addr: u8) -> Result<u8, LedError>;
    fn read_byte_data(&mut self, addr: u8, cmd: u8) -> Result<u8, LedError>;
    fn write_byte_data(&mut self, addr: u8, cmd: u8, value: u8) -> Result<(), LedError>;
    fn write_word_data(&mut self, addr: u8, cmd: u8, value: u16) -> Result<(), LedError>;
    fn write_block_data(&mut self, addr: u8, cmd: u8, data: &[u8]) -> Result<(), LedError>;
    fn port_index(&self) -> u8;
}

/// Safe PawnIO wrapper around signed `SmbusPIIX4.bin` for AMD PIIX4 SMBus ports
/// (`0` = primary `0x0B00`, `1` = auxiliary `0x0B20`).
pub struct PawnIoSmbusTransport {
    session: PawnIoSession,
    port: u8,
    bus_mutex: Option<Arc<NamedBusMutex>>,
}

impl PawnIoSmbusTransport {
    pub fn open_default(port: u8) -> Result<Self, LedError> {
        let mutex = NamedBusMutex::open_smbus();
        Self::open_with_mutex(port, mutex)
    }

    pub fn open_with_mutex(
        port: u8,
        bus_mutex: Option<Arc<NamedBusMutex>>,
    ) -> Result<Self, LedError> {
        if port > 1 {
            return Err(LedError::Protocol(format!(
                "Cổng SMBus PIIX4 không được hỗ trợ: {port} (chỉ dùng 0 hoặc 1)"
            )));
        }

        let mut session = PawnIoSession::open_default(SMBUS_PIIX4_MODULE)?;

        let mut id_out = [0u64; 3];
        session.execute(c"ioctl_identity", &[], &mut id_out)?;
        let sig_bytes = id_out[0].to_le_bytes();
        if !sig_bytes.starts_with(PIIX4_SIGNATURE_BYTES) {
            let sig_str = String::from_utf8_lossy(&sig_bytes)
                .trim_end_matches('\0')
                .to_string();
            return Err(LedError::Protocol(format!(
                "Chữ ký SMBus không phải PIIX4 (nhận '{sig_str}')"
            )));
        }

        session.execute(c"ioctl_set_sleep_mode", &[SLEEP_MODE_ALWAYS_SLEEP], &mut [])?;

        Ok(Self {
            session,
            port,
            bus_mutex,
        })
    }

    pub fn version(&self) -> u32 {
        self.session.version()
    }

    fn execute_xfer(&mut self, in_buf: &[u64], out_buf: &mut [u64]) -> Result<usize, LedError> {
        let _guard = match self.bus_mutex {
            Some(ref m) => Some(m.lock(SMBUS_MUTEX_TIMEOUT_MS)?),
            None => None,
        };
        let mut old_port = [0u64; 1];
        self.session
            .execute(c"ioctl_piix4_port_sel", &[self.port as u64], &mut old_port)?;
        let returned = self
            .session
            .execute(c"ioctl_smbus_xfer", in_buf, out_buf)
            .map_err(|e: PawnIoError| LedError::from(e))?;
        Ok(returned)
    }
}

impl SmbusTransport for PawnIoSmbusTransport {
    fn read_byte(&mut self, addr: u8) -> Result<u8, LedError> {
        let in_buf = [addr as u64, I2C_SMBUS_READ, 0, I2C_SMBUS_BYTE];
        let mut out_buf = [0u64; 5];
        self.execute_xfer(&in_buf, &mut out_buf)?;
        Ok((out_buf[0] & 0xFF) as u8)
    }

    fn read_byte_data(&mut self, addr: u8, cmd: u8) -> Result<u8, LedError> {
        let in_buf = [addr as u64, I2C_SMBUS_READ, cmd as u64, I2C_SMBUS_BYTE_DATA];
        let mut out_buf = [0u64; 5];
        self.execute_xfer(&in_buf, &mut out_buf)?;
        Ok((out_buf[0] & 0xFF) as u8)
    }

    fn write_byte_data(&mut self, addr: u8, cmd: u8, value: u8) -> Result<(), LedError> {
        ensure_not_spd_write(addr)?;
        let in_buf = [
            addr as u64,
            I2C_SMBUS_WRITE,
            cmd as u64,
            I2C_SMBUS_BYTE_DATA,
            value as u64,
        ];
        self.execute_xfer(&in_buf, &mut [])?;
        Ok(())
    }

    fn write_word_data(&mut self, addr: u8, cmd: u8, value: u16) -> Result<(), LedError> {
        ensure_not_spd_write(addr)?;
        let in_buf = [
            addr as u64,
            I2C_SMBUS_WRITE,
            cmd as u64,
            I2C_SMBUS_WORD_DATA,
            value as u64,
        ];
        self.execute_xfer(&in_buf, &mut [])?;
        Ok(())
    }

    fn write_block_data(&mut self, addr: u8, cmd: u8, data: &[u8]) -> Result<(), LedError> {
        ensure_not_spd_write(addr)?;
        let packed = pack_block_write_words(data)?;
        let in_buf = [
            addr as u64,
            I2C_SMBUS_WRITE,
            cmd as u64,
            I2C_SMBUS_BLOCK_DATA,
            packed[0],
            packed[1],
            packed[2],
            packed[3],
            packed[4],
        ];
        self.execute_xfer(&in_buf, &mut [])?;
        Ok(())
    }

    fn port_index(&self) -> u8 {
        self.port
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spd_addresses_are_blocked_from_writes() {
        for addr in 0x50..=0x57u8 {
            assert!(is_spd_address(addr));
            let err = ensure_not_spd_write(addr).expect_err("must refuse SPD write");
            assert!(err.to_string().contains("0x50..0x57"));
        }
        assert!(ensure_not_spd_write(0x4F).is_ok());
        assert!(ensure_not_spd_write(0x58).is_ok());
        assert!(ensure_not_spd_write(0x70).is_ok());
    }

    #[test]
    fn pack_block_write_words_encodes_le_length_prefixed_payload() {
        assert!(pack_block_write_words(&[]).is_err());
        assert!(pack_block_write_words(&[0u8; 33]).is_err());

        let words = pack_block_write_words(&[0xE6, 0x00, 0x78]).unwrap();
        let mut unpacked = [0u8; 40];
        for (i, w) in words.iter().enumerate() {
            unpacked[i * 8..(i + 1) * 8].copy_from_slice(&w.to_le_bytes());
        }
        assert_eq!(&unpacked[0..4], &[3, 0xE6, 0x00, 0x78]);
        assert!(unpacked[4..].iter().all(|&b| b == 0));

        let max_payload: Vec<u8> = (1..=32u8).collect();
        let max_words = pack_block_write_words(&max_payload).unwrap();
        let mut max_unpacked = [0u8; 40];
        for (i, w) in max_words.iter().enumerate() {
            max_unpacked[i * 8..(i + 1) * 8].copy_from_slice(&w.to_le_bytes());
        }
        assert_eq!(max_unpacked[0], 32);
        assert_eq!(&max_unpacked[1..33], max_payload.as_slice());
        assert!(max_unpacked[33..].iter().all(|&b| b == 0));
    }
}
