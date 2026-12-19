use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uchar, c_uint, CStr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use libloading::Library;
use parking_lot::Mutex;
use thiserror::Error;

pub const MS9132_VID: u16 = 0x345F;
pub const MS9132_PID: u16 = 0x9132;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MSDisplayResolution {
    pub width: c_int,
    pub height: c_int,
    pub refresh: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MSDisplayPicture {
    pub width: c_int,
    pub height: c_int,
    pub data: *const c_uchar,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MSDisplayTiming {
    pub vic: c_uint,
    pub polarity: c_uint,
    pub h_total: c_uint,
    pub v_total: c_uint,
    pub h_active: c_uint,
    pub v_active: c_uint,
    pub pix_clk: c_uint,
    pub v_freq: c_uint,
    pub h_offset: c_uint,
    pub v_offset: c_uint,
    pub h_sync_width: c_uint,
    pub v_sync_width: c_uint,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MSDisplayEdid {
    pub mode: c_int,
    pub edid_replace: [c_char; 128],
    pub append_count: c_int,
    pub timing_append: [MSDisplayTiming; 16],
}

impl Default for MSDisplayEdid {
    fn default() -> Self {
        Self {
            mode: 0,
            edid_replace: [0; 128],
            append_count: 0,
            timing_append: [MSDisplayTiming::default(); 16],
        }
    }
}

type AttachProc = unsafe extern "C" fn(handle: c_uint, res: *const MSDisplayResolution, count: c_int);
type DetachProc = unsafe extern "C" fn(handle: c_uint);

type FnStart = unsafe extern "C" fn(c_int, *const MSDisplayEdid) -> c_int;
type FnStop = unsafe extern "C" fn() -> c_int;
type FnRegisterCallback = unsafe extern "C" fn(AttachProc, DetachProc);
type FnEnableScreenProcessor = unsafe extern "C" fn(bool) -> c_int;
type FnReadSN = unsafe extern "C" fn(c_uint, *mut c_uchar) -> c_int;
type FnSetVideoParam = unsafe extern "C" fn(c_uint, *const MSDisplayResolution) -> c_int;
type FnSendPicture = unsafe extern "C" fn(c_uint, *const MSDisplayPicture, bool) -> c_int;
type FnReadXdata = unsafe extern "C" fn(c_uint, c_uint, c_int, *mut c_uchar) -> c_int;
type FnPauseResume = unsafe extern "C" fn() -> c_int;

#[derive(Debug, Error)]
pub enum Ms9132Error {
    #[error("Không tìm thấy MSDISPLAYSDKWRRAPER.dll")]
    DllNotFound,
    #[error("Không nạp được MSDISPLAYSDKWRRAPER.dll: {0}")]
    LoadFailed(#[from] libloading::Error),
    #[error("MSDisplayStart trả về lỗi ({0})")]
    StartFailed(c_int),
    #[error("Xác thực XDATA chip MS9132 thất bại")]
    InvalidChip,
    #[error("MSDisplaySetVideoParam thất bại (ST={0})")]
    SetVideoParamFailed(c_int),
    #[error("MSDisplaySendPicture thất bại ({0})")]
    SendPictureFailed(c_int),
}

pub fn quick_model_to_vic() -> &'static HashMap<&'static str, u32> {
    static MAP: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    MAP.get_or_init(|| {
        HashMap::from([
            ("VMAXA02", 143), ("VMAXA05", 143), ("VMAXA12", 143), ("VMAXA19", 143),
            ("VMAXA22", 143), ("VMAXC05", 143), ("VMAXD05", 143), ("VMAXB05", 143),
            ("VMAXA03", 148), ("VMAXA21", 148),
            ("VMAXA18", 147), ("VMAXC21", 147), ("VMAXB18", 147), ("VMAXB21", 147),
            ("VMAXD21", 147), ("VMAXA08", 147), ("VMAXA09", 147), ("VMAXA20", 147),
            ("VMAXA04", 156),
            ("VMAXA07", 159), ("VMAXC07", 159),
            ("VMAXA23", 160), ("VMAXB23", 160), ("VMAXC23", 160), ("VMAXD23", 160),
            ("VMAXA01", 171), ("VMAXB01", 171), ("VMAXC01", 171), ("VMAXD01", 171),
            ("VMAXB31", 171), ("VMAXD31", 171),
            ("VMAXA66", 172),
            ("VMAXA13", 177),
            ("VMAXA47", 178), ("VMAXB47", 178),
            ("VMAXA43", 179),
            ("MCVKA01", 143), ("MCVKA05", 143), ("MCVKA12", 143),
            ("MCVKA02", 148), ("MCVKA08", 148), ("MCVKA09", 148), ("MCVKA03", 148),
            ("MCVKA04", 156),
            ("MCVKA06", 64),
            ("MCVKA07", 159),
            ("MCVKC03", 160),
        ])
    })
}

pub fn quick_vic_timings() -> &'static [MSDisplayTiming; 14] {
    static TIMINGS: [MSDisplayTiming; 14] = [
        MSDisplayTiming { vic: 64, polarity: 7, h_total: 1056, v_total: 628, h_active: 800, v_active: 480, pix_clk: 3970, v_freq: 6000, h_offset: 46, v_offset: 23, h_sync_width: 210, v_sync_width: 22 },
        MSDisplayTiming { vic: 143, polarity: 7, h_total: 600, v_total: 490, h_active: 480, v_active: 480, pix_clk: 1764, v_freq: 6000, h_offset: 100, v_offset: 8, h_sync_width: 50, v_sync_width: 4 },
        MSDisplayTiming { vic: 147, polarity: 7, h_total: 452, v_total: 568, h_active: 240, v_active: 320, pix_clk: 1540, v_freq: 6000, h_offset: 190, v_offset: 206, h_sync_width: 5, v_sync_width: 20 },
        MSDisplayTiming { vic: 148, polarity: 7, h_total: 568, v_total: 452, h_active: 320, v_active: 240, pix_clk: 1540, v_freq: 6000, h_offset: 206, v_offset: 190, h_sync_width: 20, v_sync_width: 5 },
        MSDisplayTiming { vic: 150, polarity: 7, h_total: 1344, v_total: 635, h_active: 1024, v_active: 600, pix_clk: 5120, v_freq: 6000, h_offset: 160, v_offset: 23, h_sync_width: 24, v_sync_width: 2 },
        MSDisplayTiming { vic: 154, polarity: 7, h_total: 510, v_total: 1008, h_active: 400, v_active: 960, pix_clk: 3300, v_freq: 6400, h_offset: 70, v_offset: 28, h_sync_width: 10, v_sync_width: 8 },
        MSDisplayTiming { vic: 156, polarity: 7, h_total: 640, v_total: 352, h_active: 240, v_active: 240, pix_clk: 1350, v_freq: 6000, h_offset: 190, v_offset: 51, h_sync_width: 10, v_sync_width: 10 },
        MSDisplayTiming { vic: 159, polarity: 7, h_total: 600, v_total: 375, h_active: 480, v_active: 272, pix_clk: 1350, v_freq: 6000, h_offset: 100, v_offset: 90, h_sync_width: 50, v_sync_width: 5 },
        MSDisplayTiming { vic: 160, polarity: 7, h_total: 472, v_total: 996, h_active: 360, v_active: 960, pix_clk: 2820, v_freq: 6000, h_offset: 88, v_offset: 33, h_sync_width: 32, v_sync_width: 10 },
        MSDisplayTiming { vic: 171, polarity: 7, h_total: 488, v_total: 996, h_active: 376, v_active: 960, pix_clk: 2916, v_freq: 6000, h_offset: 312, v_offset: 66, h_sync_width: 112, v_sync_width: 10 },
        MSDisplayTiming { vic: 172, polarity: 7, h_total: 842, v_total: 749, h_active: 640, v_active: 640, pix_clk: 3784, v_freq: 6000, h_offset: 102, v_offset: 97, h_sync_width: 2, v_sync_width: 2 },
        MSDisplayTiming { vic: 177, polarity: 7, h_total: 672, v_total: 1684, h_active: 600, v_active: 1600, pix_clk: 5658, v_freq: 5000, h_offset: 32, v_offset: 44, h_sync_width: 2, v_sync_width: 4 },
        MSDisplayTiming { vic: 178, polarity: 7, h_total: 480, v_total: 988, h_active: 320, v_active: 960, pix_clk: 2874, v_freq: 6000, h_offset: 112, v_offset: 25, h_sync_width: 32, v_sync_width: 10 },
        MSDisplayTiming { vic: 179, polarity: 7, h_total: 640, v_total: 988, h_active: 480, v_active: 960, pix_clk: 3794, v_freq: 6000, h_offset: 112, v_offset: 25, h_sync_width: 32, v_sync_width: 10 },
    ];
    &TIMINGS
}

pub fn resolve_ms9132_resolution(sn: &str) -> (u32, u32) {
    let model: String = sn.chars().take(7).collect::<String>().to_ascii_uppercase();
    if let Some(&vic) = quick_model_to_vic().get(model.as_str()) {
        if let Some(t) = quick_vic_timings().iter().find(|t| t.vic == vic) {
            return (t.h_active, t.v_active);
        }
    }
    if sn.len() >= 16 {
        let sub = &sn[7..16];
        if let Some((w_str, h_str)) = sub.split_once('*') {
            if let (Ok(w), Ok(h)) = (w_str.trim().parse::<u32>(), h_str.trim().parse::<u32>()) {
                if w > 0 && h > 0 {
                    return (w, h);
                }
            }
        }
    }
    (604, 480)
}

#[derive(Debug, Clone)]
pub struct Ms9132AttachedDevice {
    pub handle: u32,
    pub sn_code: String,
    pub panel_width: u32,
    pub panel_height: u32,
    pub resolutions: Vec<MSDisplayResolution>,
}

static ATTACHED_EVENTS: OnceLock<Mutex<Vec<(u32, Vec<MSDisplayResolution>)>>> = OnceLock::new();
static DETACHED_EVENTS: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();

unsafe extern "C" fn on_attach_cb(handle: c_uint, res: *const MSDisplayResolution, count: c_int) {
    let mut list = Vec::new();
    if !res.is_null() && count > 0 {
        let slice = std::slice::from_raw_parts(res, count as usize);
        list.extend_from_slice(slice);
    }
    ATTACHED_EVENTS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .push((handle, list));
}

unsafe extern "C" fn on_detach_cb(handle: c_uint) {
    DETACHED_EVENTS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .push(handle);
}

pub struct Ms9132Runtime {
    _lib: Library,
    dll_path: PathBuf,
    fn_stop: FnStop,
    fn_read_sn: FnReadSN,
    fn_set_video_param: FnSetVideoParam,
    fn_send_picture: FnSendPicture,
    fn_read_xdata: FnReadXdata,
    fn_pause: Option<FnPauseResume>,
    fn_resume: Option<FnPauseResume>,
}

unsafe impl Send for Ms9132Runtime {}
unsafe impl Sync for Ms9132Runtime {}

impl Ms9132Runtime {
    pub fn find_dll() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("dll").join("MSDISPLAYSDKWRRAPER.dll"));
                candidates.push(dir.join("dll").join("x64").join("MSDISPLAYSDKWRRAPER.dll"));
                candidates.push(dir.join("MSDISPLAYSDKWRRAPER.dll"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("dll").join("MSDISPLAYSDKWRRAPER.dll"));
            candidates.push(cwd.join("dist").join("dll").join("MSDISPLAYSDKWRRAPER.dll"));
            candidates.push(cwd.join("..").join("dist").join("dll").join("MSDISPLAYSDKWRRAPER.dll"));
            candidates.push(
                cwd.join("..")
                    .join("..")
                    .join("dist")
                    .join("dll")
                    .join("MSDISPLAYSDKWRRAPER.dll"),
            );
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data).join("RigCore").join("dll");
            candidates.push(base.join("MSDISPLAYSDKWRRAPER.dll"));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn start_default() -> Result<Arc<Self>, Ms9132Error> {
        let path = Self::find_dll().ok_or(Ms9132Error::DllNotFound)?;
        unsafe {
            let lib = Library::new(&path)?;
            let fn_start: FnStart = *lib.get::<FnStart>(b"Wrraper_MSDisplayStart\0")?;
            let fn_stop: FnStop = *lib.get::<FnStop>(b"Wrraper_MSDisplayStop\0")?;
            let fn_reg: FnRegisterCallback =
                *lib.get::<FnRegisterCallback>(b"Wrraper_MSDisplayRegisterCallback\0")?;
            let fn_enable: FnEnableScreenProcessor =
                *lib.get::<FnEnableScreenProcessor>(b"Wrraper_MSDisplayEnableSDKScreenProcessor\0")?;
            let fn_read_sn: FnReadSN = *lib.get::<FnReadSN>(b"Wrraper_MSDisplayReadSN\0")?;
            let fn_set_video_param: FnSetVideoParam =
                *lib.get::<FnSetVideoParam>(b"Wrraper_MSDisplaySetVideoParam\0")?;
            let fn_send_picture: FnSendPicture =
                *lib.get::<FnSendPicture>(b"Wrraper_MSDisplaySendPicture\0")?;
            let fn_read_xdata: FnReadXdata =
                *lib.get::<FnReadXdata>(b"Wrraper_MSDisplayReadXdata\0")?;

            // Bugfix from original app: use exact `Wrraper_` prefix!
            let fn_pause = lib
                .get::<FnPauseResume>(b"Wrraper_MSDisplayPause\0")
                .ok()
                .map(|s| *s);
            let fn_resume = lib
                .get::<FnPauseResume>(b"Wrraper_MSDisplayResume\0")
                .ok()
                .map(|s| *s);

            fn_reg(on_attach_cb, on_detach_cb);

            let mut edid = MSDisplayEdid::default();
            edid.mode = 2;
            edid.append_count = 14;
            let timings = quick_vic_timings();
            edid.timing_append[..14].copy_from_slice(timings);

            let rc = fn_start(1, &edid);
            if rc != 0 && rc != 1 {
                // Note: SDK returns 0 or non-negative on success depending on version; log if < 0
                if rc < 0 {
                    return Err(Ms9132Error::StartFailed(rc));
                }
            }
            let _ = fn_enable(true);

            Ok(Arc::new(Self {
                _lib: lib,
                dll_path: path,
                fn_stop,
                fn_read_sn,
                fn_set_video_param,
                fn_send_picture,
                fn_read_xdata,
                fn_pause,
                fn_resume,
            }))
        }
    }

    pub fn dll_path(&self) -> &Path {
        &self.dll_path
    }

    pub fn poll_events(&self) -> (Vec<Ms9132AttachedDevice>, Vec<u32>) {
        let attached_raw: Vec<(u32, Vec<MSDisplayResolution>)> = ATTACHED_EVENTS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .drain(..)
            .collect();
        let detached: Vec<u32> = DETACHED_EVENTS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .drain(..)
            .collect();

        let mut attached = Vec::new();
        for (handle, resolutions) in attached_raw {
            if let Ok(dev) = self.initialize_device(handle, resolutions) {
                attached.push(dev);
            }
        }
        (attached, detached)
    }

    fn initialize_device(
        &self,
        handle: u32,
        resolutions: Vec<MSDisplayResolution>,
    ) -> Result<Ms9132AttachedDevice, Ms9132Error> {
        let mut sn_buf = [0u8; 27];
        unsafe {
            let _ = (self.fn_read_sn)(handle, sn_buf.as_mut_ptr());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));

        let sn_code = CStr::from_bytes_until_nul(&sn_buf)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|_| {
                String::from_utf8_lossy(&sn_buf[..26])
                    .trim_matches('\0')
                    .to_string()
            });

        // Verify authentic chip via XDATA `0xF439` and `0xF507`
        if !self.verify_xdata(handle) {
            return Err(Ms9132Error::InvalidChip);
        }

        let (mut w, mut h) = resolve_ms9132_resolution(&sn_code);
        let target_res = resolutions
            .iter()
            .find(|r| r.width == w as i32 && r.height == h as i32)
            .copied()
            .or_else(|| resolutions.first().copied())
            .unwrap_or(MSDisplayResolution {
                width: w as i32,
                height: h as i32,
                refresh: 60,
            });
        w = target_res.width.max(1) as u32;
        h = target_res.height.max(1) as u32;

        let st = unsafe { (self.fn_set_video_param)(handle, &target_res) };
        if st != 5 && st < 0 {
            return Err(Ms9132Error::SetVideoParamFailed(st));
        }

        Ok(Ms9132AttachedDevice {
            handle,
            sn_code,
            panel_width: w,
            panel_height: h,
            resolutions,
        })
    }

    fn verify_xdata(&self, handle: u32) -> bool {
        let mut buf1 = [0u8; 1];
        let mut buf2 = [0u8; 2];
        unsafe {
            let _ = (self.fn_read_xdata)(handle, 0xF439, 1, buf1.as_mut_ptr());
            let _ = (self.fn_read_xdata)(handle, 0xF507, 2, buf2.as_mut_ptr());
        }
        (buf1[0] & 0x01) == 0 && (buf2[1] & 0x02) == 0
    }

    pub fn send_picture(
        &self,
        handle: u32,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Result<(), Ms9132Error> {
        let pic = MSDisplayPicture {
            width: width as c_int,
            height: height as c_int,
            data: bgra.as_ptr(),
        };
        let rc = unsafe { (self.fn_send_picture)(handle, &pic, false) };
        if rc < 0 {
            Err(Ms9132Error::SendPictureFailed(rc))
        } else {
            Ok(())
        }
    }

    pub fn pause(&self) {
        if let Some(f) = self.fn_pause {
            unsafe {
                let _ = f();
            }
        }
    }

    pub fn resume(&self) {
        if let Some(f) = self.fn_resume {
            unsafe {
                let _ = f();
            }
        }
    }
}

impl Drop for Ms9132Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.fn_stop)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_struct_sizes_match_x64_abi() {
        assert_eq!(std::mem::size_of::<MSDisplayResolution>(), 12);
        assert_eq!(std::mem::size_of::<MSDisplayPicture>(), 16);
        assert_eq!(std::mem::size_of::<MSDisplayTiming>(), 48);
        assert_eq!(std::mem::size_of::<MSDisplayEdid>(), 4 + 128 + 4 + 16 * 48);
    }

    #[test]
    fn model_table_and_resolution_lookup() {
        assert_eq!(quick_model_to_vic().len(), 47);
        assert_eq!(resolve_ms9132_resolution("VMAXA011234"), (376, 960));
        assert_eq!(resolve_ms9132_resolution("VMAXA021234"), (480, 480));
        assert_eq!(resolve_ms9132_resolution("MCVKA060001"), (800, 480));
        assert_eq!(resolve_ms9132_resolution("UNKNOWN0480*0272X"), (480, 272));
        assert_eq!(resolve_ms9132_resolution("INVALID"), (604, 480));
    }
}
