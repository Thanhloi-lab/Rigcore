use std::ffi::{c_char, c_void, CStr};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use libloading::Library;
use thiserror::Error;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, ReleaseMutex, WaitForSingleObject, MUTEX_MODIFY_STATE,
    SYNCHRONIZATION_ACCESS_RIGHTS, SYNCHRONIZATION_SYNCHRONIZE,
};

pub const ISABUS_MUTEX_NAME: &str = "Global\\Access_ISABUS.HTP.Method";
pub const SMBUS_MUTEX_NAME: &str = "Global\\Access_SMBUS.HTP.Method";

type PawnIoVersionFn = unsafe extern "system" fn(version: *mut u32) -> i32;
type PawnIoOpenFn = unsafe extern "system" fn(handle: *mut *mut c_void) -> i32;
type PawnIoLoadFn =
    unsafe extern "system" fn(handle: *mut c_void, blob: *const u8, size: usize) -> i32;
type PawnIoExecuteFn = unsafe extern "system" fn(
    handle: *mut c_void,
    name: *const c_char,
    in_buf: *const u64,
    in_size: usize,
    out_buf: *mut u64,
    out_size: usize,
    return_size: *mut usize,
) -> i32;
type PawnIoCloseFn = unsafe extern "system" fn(handle: *mut c_void) -> i32;

#[derive(Debug, Error)]
pub enum PawnIoError {
    #[error("Không tìm thấy PawnIOLib.dll (hãy cài PawnIO tại C:\\Program Files\\PawnIO)")]
    DllNotFound,
    #[error("Không tìm thấy module {name} đã ký số của PawnIO")]
    ModuleNotFound { name: String },
    #[error("Không thể nạp PawnIOLib.dll: {0}")]
    DllLoad(String),
    #[error("Lỗi I/O đọc module PawnIO: {0}")]
    Io(#[from] std::io::Error),
    #[error("Lỗi PawnIO {op}: HRESULT 0x{hr:08X}")]
    HResult { op: &'static str, hr: i32 },
    #[error("Quá thời gian chờ khóa bus ({name})")]
    MutexTimeout { name: &'static str },
}

/// Locate `PawnIOLib.dll` on the host, preferring the installed PawnIO package that matches `PawnIO.sys`.
pub fn find_pawnio_dll() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from(r"C:\Program Files\PawnIO\PawnIOLib.dll")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("dll").join("PawnIOLib.dll"));
            candidates.push(dir.join("PawnIOLib.dll"));
        }
    }
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\PawnIO\PawnIOLib.dll",
    ));
    candidates.into_iter().find(|p| p.is_file())
}

/// Locate a signed PawnIO bytecode module (e.g. `LpcIO.bin`, `SmbusPIIX4.bin`).
pub fn find_pawnio_module(file_name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("dll").join(file_name));
            candidates.push(dir.join(file_name));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("dll").join(file_name));
        candidates.push(cwd.join("dist").join("dll").join(file_name));
        candidates.push(cwd.join("..").join("dist").join("dll").join(file_name));
        candidates.push(
            cwd.join("..")
                .join("..")
                .join("dist")
                .join("dll")
                .join(file_name),
        );
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        candidates.push(base.join("RigCore").join("dll").join(file_name));
        candidates.push(base.join("JonsboUnifiedRS").join("dll").join(file_name));
    }
    candidates.push(PathBuf::from(r"C:\Program Files\PawnIO").join(file_name));
    candidates.into_iter().find(|p| p.is_file())
}

pub fn format_pawnio_version(version: u32) -> String {
    let major = (version >> 16) & 0xFFFF;
    let minor = (version >> 8) & 0xFF;
    let patch = version & 0xFF;
    format!("{major}.{minor}.{patch}")
}

/// Safe FFI session around `PawnIOLib.dll` and a single loaded signed PawnIO module.
pub struct PawnIoSession {
    handle: *mut c_void,
    fn_execute: PawnIoExecuteFn,
    fn_close: PawnIoCloseFn,
    version: u32,
    dll_path: PathBuf,
    module_path: PathBuf,
    _lib: Library,
}

// `PawnIoSession` owns its kernel handle exclusively and is synchronized by its owner/bus mutex.
unsafe impl Send for PawnIoSession {}

impl PawnIoSession {
    pub fn open_default(module_file_name: &str) -> Result<Self, PawnIoError> {
        let dll_path = find_pawnio_dll().ok_or(PawnIoError::DllNotFound)?;
        let module_path =
            find_pawnio_module(module_file_name).ok_or_else(|| PawnIoError::ModuleNotFound {
                name: module_file_name.to_string(),
            })?;
        Self::open_from_paths(&dll_path, &module_path)
    }

    pub fn open_from_paths(dll_path: &Path, module_path: &Path) -> Result<Self, PawnIoError> {
        let blob = fs::read(module_path)?;
        if blob.is_empty() {
            let name = module_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| module_path.display().to_string());
            return Err(PawnIoError::ModuleNotFound { name });
        }

        unsafe {
            let lib = Library::new(dll_path).map_err(|e| PawnIoError::DllLoad(e.to_string()))?;

            let fn_version: PawnIoVersionFn = *lib
                .get::<PawnIoVersionFn>(b"pawnio_version\0")
                .map_err(|e| PawnIoError::DllLoad(e.to_string()))?;
            let fn_open: PawnIoOpenFn = *lib
                .get::<PawnIoOpenFn>(b"pawnio_open\0")
                .map_err(|e| PawnIoError::DllLoad(e.to_string()))?;
            let fn_load: PawnIoLoadFn = *lib
                .get::<PawnIoLoadFn>(b"pawnio_load\0")
                .map_err(|e| PawnIoError::DllLoad(e.to_string()))?;
            let fn_execute: PawnIoExecuteFn = *lib
                .get::<PawnIoExecuteFn>(b"pawnio_execute\0")
                .map_err(|e| PawnIoError::DllLoad(e.to_string()))?;
            let fn_close: PawnIoCloseFn = *lib
                .get::<PawnIoCloseFn>(b"pawnio_close\0")
                .map_err(|e| PawnIoError::DllLoad(e.to_string()))?;

            let mut version: u32 = 0;
            let hr_ver = fn_version(&mut version);
            if hr_ver < 0 {
                return Err(PawnIoError::HResult {
                    op: "pawnio_version",
                    hr: hr_ver,
                });
            }

            let mut handle: *mut c_void = ptr::null_mut();
            let hr_open = fn_open(&mut handle);
            if hr_open < 0 || handle.is_null() {
                return Err(PawnIoError::HResult {
                    op: "pawnio_open",
                    hr: hr_open,
                });
            }

            let hr_load = fn_load(handle, blob.as_ptr(), blob.len());
            if hr_load < 0 {
                let _ = fn_close(handle);
                return Err(PawnIoError::HResult {
                    op: "pawnio_load",
                    hr: hr_load,
                });
            }

            Ok(Self {
                handle,
                fn_execute,
                fn_close,
                version,
                dll_path: dll_path.to_path_buf(),
                module_path: module_path.to_path_buf(),
                _lib: lib,
            })
        }
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn dll_path(&self) -> &Path {
        &self.dll_path
    }

    pub fn module_path(&self) -> &Path {
        &self.module_path
    }

    pub fn execute(
        &mut self,
        name: &CStr,
        in_buf: &[u64],
        out_buf: &mut [u64],
    ) -> Result<usize, PawnIoError> {
        let mut returned: usize = 0;
        let in_ptr = if in_buf.is_empty() {
            ptr::null()
        } else {
            in_buf.as_ptr()
        };
        let out_ptr = if out_buf.is_empty() {
            ptr::null_mut()
        } else {
            out_buf.as_mut_ptr()
        };

        let hr = unsafe {
            (self.fn_execute)(
                self.handle,
                name.as_ptr(),
                in_ptr,
                in_buf.len(),
                out_ptr,
                out_buf.len(),
                &mut returned,
            )
        };
        if hr < 0 {
            return Err(PawnIoError::HResult {
                op: "pawnio_execute",
                hr,
            });
        }
        Ok(returned)
    }
}

impl Drop for PawnIoSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.fn_close)(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// Cross-process Windows named mutex used by hardware utilities (HWiNFO, LibreHardwareMonitor,
/// FanControl, OpenRGB, etc.) to serialize low-level bus access.
pub struct NamedBusMutex {
    handle: HANDLE,
    name: &'static str,
}

unsafe impl Send for NamedBusMutex {}
unsafe impl Sync for NamedBusMutex {}

impl NamedBusMutex {
    pub fn open_or_create(name: &'static str) -> Option<Arc<Self>> {
        let mutex_access =
            SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZATION_SYNCHRONIZE.0 | MUTEX_MODIFY_STATE.0);
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let pcwstr = windows::core::PCWSTR(wide.as_ptr());
        unsafe {
            if let Ok(h) = OpenMutexW(mutex_access, false, pcwstr) {
                return Some(Arc::new(Self { handle: h, name }));
            }
            if let Ok(h) = CreateMutexW(None, false, pcwstr) {
                return Some(Arc::new(Self { handle: h, name }));
            }
        }
        None
    }

    pub fn open_isabus() -> Option<Arc<Self>> {
        Self::open_or_create(ISABUS_MUTEX_NAME)
    }

    pub fn open_smbus() -> Option<Arc<Self>> {
        Self::open_or_create(SMBUS_MUTEX_NAME)
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn lock(self: &Arc<Self>, timeout_ms: u32) -> Result<NamedBusGuard, PawnIoError> {
        let wait = unsafe { WaitForSingleObject(self.handle, timeout_ms) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Ok(NamedBusGuard {
                mutex: Arc::clone(self),
            })
        } else if wait == WAIT_TIMEOUT {
            Err(PawnIoError::MutexTimeout { name: self.name })
        } else {
            Err(PawnIoError::MutexTimeout { name: self.name })
        }
    }
}

impl Drop for NamedBusMutex {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub struct NamedBusGuard {
    mutex: Arc<NamedBusMutex>,
}

impl Drop for NamedBusGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.mutex.handle);
        }
    }
}
