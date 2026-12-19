use std::time::Instant;

use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

#[derive(Debug, Clone, Default)]
pub struct SystemMetrics {
    pub net_up_kbps: f64,
    pub net_down_kbps: f64,
    pub volume_percent: i32,
    pub is_muted: bool,
    pub disk_c_used_pct: f64,
    pub disk_total_used_pct: f64,
}

pub struct SystemMetricsReader {
    last_rx_bytes: u64,
    last_tx_bytes: u64,
    last_net_sample: Option<Instant>,
    com_initialized: bool,
}

impl SystemMetricsReader {
    pub fn new() -> Self {
        let com_initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self {
            last_rx_bytes: 0,
            last_tx_bytes: 0,
            last_net_sample: None,
            com_initialized,
        }
    }

    pub fn poll(&mut self) -> SystemMetrics {
        let (net_down_kbps, net_up_kbps) = self.read_network_kbps();
        let (volume_percent, is_muted) = read_audio_volume();
        let (disk_c_used_pct, disk_total_used_pct) = read_disk_usage();

        SystemMetrics {
            net_up_kbps,
            net_down_kbps,
            volume_percent,
            is_muted,
            disk_c_used_pct,
            disk_total_used_pct,
        }
    }

    fn read_network_kbps(&mut self) -> (f64, f64) {
        let mut rx_total: u64 = 0;
        let mut tx_total: u64 = 0;

        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            if GetIfTable2(&mut table).is_ok() && !table.is_null() {
                let count = (*table).NumEntries as usize;
                let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), count);
                for row in rows {
                    // Skip software loopback (IfType == 24) and disconnected interfaces.
                    if row.Type == 24 {
                        continue;
                    }
                    if row.OperStatus == IfOperStatusUp
                        && row.MediaConnectState == MediaConnectStateConnected
                    {
                        rx_total = rx_total.saturating_add(row.InOctets);
                        tx_total = tx_total.saturating_add(row.OutOctets);
                    }
                }
                FreeMibTable(table as *const _);
            }
        }

        let now = Instant::now();
        let (down_kbps, up_kbps) = match self.last_net_sample {
            Some(prev) => {
                let dt = now.duration_since(prev).as_secs_f64();
                if dt > 0.05 && rx_total >= self.last_rx_bytes && tx_total >= self.last_tx_bytes {
                    let down = (rx_total - self.last_rx_bytes) as f64 / (dt * 1024.0);
                    let up = (tx_total - self.last_tx_bytes) as f64 / (dt * 1024.0);
                    (down, up)
                } else {
                    (0.0, 0.0)
                }
            }
            None => (0.0, 0.0),
        };

        self.last_rx_bytes = rx_total;
        self.last_tx_bytes = tx_total;
        self.last_net_sample = Some(now);
        (down_kbps, up_kbps)
    }
}

impl Default for SystemMetricsReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SystemMetricsReader {
    fn drop(&mut self) {
        if self.com_initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn read_audio_volume() -> (i32, bool) {
    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return (0, false);
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) else {
            return (0, false);
        };
        let Ok(endpoint): windows::core::Result<IAudioEndpointVolume> =
            device.Activate(CLSCTX_ALL, None)
        else {
            return (0, false);
        };
        let level = endpoint.GetMasterVolumeLevelScalar().unwrap_or(0.0);
        let mute: BOOL = endpoint.GetMute().unwrap_or(BOOL(0));
        ((level * 100.0).round() as i32, mute.as_bool())
    }
}

fn read_disk_usage() -> (f64, f64) {
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut c_used = 0.0;
    let mut total_bytes: u64 = 0;
    let mut used_bytes: u64 = 0;

    for i in 0..26u32 {
        if (mask & (1 << i)) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root_w: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
        let dtype = unsafe { GetDriveTypeW(windows::core::PCWSTR(root_w.as_ptr())) };
        if dtype != DRIVE_FIXED {
            continue;
        }

        let mut free_avail = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                windows::core::PCWSTR(root_w.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total),
                Some(&mut total_free),
            )
            .is_ok()
        };
        if ok && total > 0 {
            let used = total.saturating_sub(total_free);
            total_bytes = total_bytes.saturating_add(total);
            used_bytes = used_bytes.saturating_add(used);
            if letter == 'C' {
                c_used = (used as f64 / total as f64) * 100.0;
            }
        }
    }

    let total_pct = if total_bytes > 0 {
        (used_bytes as f64 / total_bytes as f64) * 100.0
    } else {
        0.0
    };
    (c_used, total_pct)
}
