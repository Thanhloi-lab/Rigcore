use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};

use libloading::Library;
use thiserror::Error;

/// CPUID SDK sensor class constants matching `CPUIDSDK.cs`
pub const SENSOR_CLASS_VOLTAGE: i32 = 4096; // 0x1000
pub const SENSOR_CLASS_TEMPERATURE: i32 = 8192; // 0x2000
pub const SENSOR_CLASS_FAN: i32 = 12288; // 0x3000
pub const SENSOR_CLASS_POWER: i32 = 20480; // 0x5000
pub const SENSOR_CLASS_UTILIZATION: i32 = 57344; // 0xE000
pub const SENSOR_CLASS_CLOCK_SPEED: i32 = 61440; // 0xF000

const CONFIG_FLAG_ALL: u32 = 0x7FFF_FFFF;

// Exact `QueryInterface` IDs for CPUID SDK x64
const PTR_CREATE_INSTANCE: u32 = 1418504473;
const PTR_DESTROY_INSTANCE: u32 = 341059752;
const PTR_INIT2: u32 = 1961421265;
const PTR_CLOSE: u32 = 3614551779;
const PTR_REFRESH_INFORMATION: u32 = 2113600501;
const PTR_GET_PROCESSOR_CORE_COUNT: u32 = 706630716;
const PTR_GET_PROCESSOR_THREAD_COUNT: u32 = 2092235113;
const PTR_GET_PROCESSOR_SPECIFICATION: u32 = 2969788934;
const PTR_GET_MEMORY_SIZE: u32 = 590628456;
const PTR_GET_DISPLAY_ADAPTER_MEMORY_SIZE: u32 = 2661760334;
const PTR_GET_NUMBER_OF_DEVICES: u32 = 2300383802;
const PTR_GET_DEVICE_NAME: u32 = 1460973097;
const PTR_GET_NUMBER_OF_SENSORS: u32 = 3890991063;
const PTR_GET_SENSOR_INFOS: u32 = 3371930103;
const PTR_GET_SENSOR_EXTENDED_INFOS: u32 = 3627659379;

#[link(name = "oleaut32")]
extern "system" {
    fn SysFreeString(bstr_string: *const c_void);
}

type QueryInterfaceFn = unsafe extern "system" fn(u32) -> *const c_void;
type CreateInstanceFn = unsafe extern "system" fn() -> *mut c_void;
type DestroyInstanceFn = unsafe extern "system" fn(*mut c_void);
type Init2Fn = unsafe extern "system" fn(*mut c_void, u32, *mut i32, *mut i32) -> i32;
type CloseFn = unsafe extern "system" fn(*mut c_void);
type RefreshInformationFn = unsafe extern "system" fn(*mut c_void);
type GetProcessorSpecFn = unsafe extern "system" fn(*mut c_void, i32) -> *const c_char;
type GetProcessorCountFn = unsafe extern "system" fn(*mut c_void, i32, i32) -> i32;
type GetMemorySizeFn = unsafe extern "system" fn(*mut c_void) -> i32;
type GetDisplayAdapterMemFn = unsafe extern "system" fn(*mut c_void, i32, *mut i32) -> i32;
type GetNumberOfDevicesFn = unsafe extern "system" fn(*mut c_void) -> i32;
type GetDeviceNameFn = unsafe extern "system" fn(*mut c_void, i32) -> *const c_char;
type GetNumberOfSensorsFn = unsafe extern "system" fn(*mut c_void, i32, i32) -> i32;
type GetSensorInfosFn = unsafe extern "system" fn(
    *mut c_void,
    i32,
    i32,
    i32,
    *mut i32,
    *mut *const c_char,
    *mut i32,
    *mut f32,
    *mut f32,
    *mut f32,
) -> i32;
type GetSensorExtendedInfosFn =
    unsafe extern "system" fn(*mut c_void, i32, i32, i32, *mut *const c_char, *mut i32) -> i32;

#[derive(Debug, Error)]
pub enum CpuidError {
    #[error("Không tìm thấy cpuidsdk.dll ở các thư mục chuẩn")]
    DllNotFound,
    #[error("Không thể nạp cpuidsdk.dll: {0}")]
    LoadFailed(#[from] libloading::Error),
    #[error("QueryInterface trả về null cho ID {0}")]
    MissingProc(u32),
    #[error("CreateInstance trả về null")]
    CreateInstanceFailed,
    #[error("CPUID Init2 thất bại (error_code={error_code}, ext={ext_error_code}): {message}")]
    InitFailed {
        error_code: i32,
        ext_error_code: i32,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SensorClass {
    Voltage,
    Temperature,
    Fan,
    Power,
    Utilization,
    ClockSpeed,
}

impl SensorClass {
    pub fn as_code(&self) -> i32 {
        match self {
            SensorClass::Voltage => SENSOR_CLASS_VOLTAGE,
            SensorClass::Temperature => SENSOR_CLASS_TEMPERATURE,
            SensorClass::Fan => SENSOR_CLASS_FAN,
            SensorClass::Power => SENSOR_CLASS_POWER,
            SensorClass::Utilization => SENSOR_CLASS_UTILIZATION,
            SensorClass::ClockSpeed => SENSOR_CLASS_CLOCK_SPEED,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            SensorClass::Voltage => "Voltage",
            SensorClass::Temperature => "Temperature",
            SensorClass::Fan => "Fan",
            SensorClass::Power => "Power",
            SensorClass::Utilization => "Utilization",
            SensorClass::ClockSpeed => "Clock",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawSensor {
    pub device_name: String,
    pub class: SensorClass,
    pub sensor_id: i32,
    pub name: String,
    pub unit: String,
    pub value: f32,
    pub min_value: f32,
    pub max_value: f32,
}

#[derive(Debug, Clone, Default)]
pub struct StaticHardwareInfo {
    pub cpu_name: String,
    pub cpu_cores: i32,
    pub cpu_threads: i32,
    pub ram_total_mb: i32,
    pub vram_mb: i32,
}

pub struct CpuIdSdk {
    _lib: Library,
    dll_path: PathBuf,
    obj: *mut c_void,
    fn_destroy: DestroyInstanceFn,
    fn_close: CloseFn,
    fn_refresh: RefreshInformationFn,
    fn_num_devices: GetNumberOfDevicesFn,
    fn_device_name: GetDeviceNameFn,
    fn_num_sensors: GetNumberOfSensorsFn,
    fn_sensor_infos: GetSensorInfosFn,
    fn_sensor_ext_infos: Option<GetSensorExtendedInfosFn>,
    fn_proc_spec: Option<GetProcessorSpecFn>,
    fn_proc_cores: Option<GetProcessorCountFn>,
    fn_proc_threads: Option<GetProcessorCountFn>,
    fn_mem_size: Option<GetMemorySizeFn>,
    fn_vram_size: Option<GetDisplayAdapterMemFn>,
}

// `CpuIdSdk` owns an opaque handle and is driven exclusively from one polling thread.
unsafe impl Send for CpuIdSdk {}

impl CpuIdSdk {
    /// Locate `cpuidsdk.dll` in standard relative & installation paths.
    pub fn find_dll() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("dll").join("cpuidsdk.dll"));
                candidates.push(dir.join("dll").join("x64").join("cpuidsdk.dll"));
                candidates.push(dir.join("cpuidsdk.dll"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("dll").join("cpuidsdk.dll"));
            candidates.push(cwd.join("dist").join("dll").join("cpuidsdk.dll"));
            candidates.push(cwd.join("..").join("dist").join("dll").join("cpuidsdk.dll"));
            candidates.push(
                cwd.join("..")
                    .join("..")
                    .join("dist")
                    .join("dll")
                    .join("cpuidsdk.dll"),
            );
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local_app_data)
                    .join("RigCore")
                    .join("dll")
                    .join("cpuidsdk.dll"),
            );
            candidates.push(
                PathBuf::from(local_app_data)
                    .join("JONSBO-AIO")
                    .join("bin")
                    .join("Release")
                    .join("dll")
                    .join("x64")
                    .join("cpuidsdk.dll"),
            );
        }

        candidates.into_iter().find(|p| p.is_file())
    }

    pub fn open_default() -> Result<Self, CpuidError> {
        let path = Self::find_dll().ok_or(CpuidError::DllNotFound)?;
        Self::open_from_path(&path)
    }

    pub fn open_from_path(path: &Path) -> Result<Self, CpuidError> {
        unsafe {
            let lib = Library::new(path)?;
            let query: libloading::Symbol<QueryInterfaceFn> = lib.get(b"QueryInterface\0")?;
            let query_fn: QueryInterfaceFn = *query;

            let resolve = |id: u32| -> Result<*const c_void, CpuidError> {
                let p = query_fn(id);
                if p.is_null() {
                    Err(CpuidError::MissingProc(id))
                } else {
                    Ok(p)
                }
            };

            let fn_create: CreateInstanceFn = std::mem::transmute(resolve(PTR_CREATE_INSTANCE)?);
            let fn_destroy: DestroyInstanceFn = std::mem::transmute(resolve(PTR_DESTROY_INSTANCE)?);
            let fn_init2: Init2Fn = std::mem::transmute(resolve(PTR_INIT2)?);
            let fn_close: CloseFn = std::mem::transmute(resolve(PTR_CLOSE)?);
            let fn_refresh: RefreshInformationFn =
                std::mem::transmute(resolve(PTR_REFRESH_INFORMATION)?);
            let fn_num_devices: GetNumberOfDevicesFn =
                std::mem::transmute(resolve(PTR_GET_NUMBER_OF_DEVICES)?);
            let fn_device_name: GetDeviceNameFn =
                std::mem::transmute(resolve(PTR_GET_DEVICE_NAME)?);
            let fn_num_sensors: GetNumberOfSensorsFn =
                std::mem::transmute(resolve(PTR_GET_NUMBER_OF_SENSORS)?);
            let fn_sensor_infos: GetSensorInfosFn =
                std::mem::transmute(resolve(PTR_GET_SENSOR_INFOS)?);

            let opt_resolve = |id: u32| -> *const c_void { query_fn(id) };
            let fn_sensor_ext_infos = {
                let p = opt_resolve(PTR_GET_SENSOR_EXTENDED_INFOS);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };
            let fn_proc_spec = {
                let p = opt_resolve(PTR_GET_PROCESSOR_SPECIFICATION);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };
            let fn_proc_cores = {
                let p = opt_resolve(PTR_GET_PROCESSOR_CORE_COUNT);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };
            let fn_proc_threads = {
                let p = opt_resolve(PTR_GET_PROCESSOR_THREAD_COUNT);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };
            let fn_mem_size = {
                let p = opt_resolve(PTR_GET_MEMORY_SIZE);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };
            let fn_vram_size = {
                let p = opt_resolve(PTR_GET_DISPLAY_ADAPTER_MEMORY_SIZE);
                if p.is_null() { None } else { Some(std::mem::transmute(p)) }
            };

            let obj = fn_create();
            if obj.is_null() {
                return Err(CpuidError::CreateInstanceFailed);
            }

            let mut error_code = 0i32;
            let mut ext_error_code = 0i32;
            let ok = fn_init2(obj, CONFIG_FLAG_ALL, &mut error_code, &mut ext_error_code);
            if ok != 1 {
                fn_close(obj);
                fn_destroy(obj);
                return Err(CpuidError::InitFailed {
                    error_code,
                    ext_error_code,
                    message: describe_init_error(error_code).to_string(),
                });
            }

            Ok(Self {
                _lib: lib,
                dll_path: path.to_path_buf(),
                obj,
                fn_destroy,
                fn_close,
                fn_refresh,
                fn_num_devices,
                fn_device_name,
                fn_num_sensors,
                fn_sensor_infos,
                fn_sensor_ext_infos,
                fn_proc_spec,
                fn_proc_cores,
                fn_proc_threads,
                fn_mem_size,
                fn_vram_size,
            })
        }
    }

    pub fn dll_path(&self) -> &Path {
        &self.dll_path
    }

    pub fn read_static_info(&self) -> StaticHardwareInfo {
        unsafe {
            let cpu_name = self
                .fn_proc_spec
                .map(|f| read_cstr_no_free(f(self.obj, 0)))
                .unwrap_or_default();
            let cpu_cores = self.fn_proc_cores.map(|f| f(self.obj, 0, -1)).unwrap_or(0);
            let cpu_threads = self.fn_proc_threads.map(|f| f(self.obj, 0, -1)).unwrap_or(0);
            let ram_total_mb = self.fn_mem_size.map(|f| f(self.obj)).unwrap_or(0);
            let mut vram_mb = 0i32;
            if let Some(f) = self.fn_vram_size {
                let _ = f(self.obj, 0, &mut vram_mb);
            }
            StaticHardwareInfo {
                cpu_name,
                cpu_cores,
                cpu_threads,
                ram_total_mb,
                vram_mb,
            }
        }
    }

    pub fn refresh_and_collect(&self, enabled_classes: &[SensorClass]) -> Vec<RawSensor> {
        unsafe {
            (self.fn_refresh)(self.obj);
            if enabled_classes.is_empty() {
                return Vec::new();
            }
            let num_devices = (self.fn_num_devices)(self.obj).max(0);
            let mut out = Vec::with_capacity(64);

            for dev_idx in 0..num_devices {
                let dev_name_ptr = (self.fn_device_name)(self.obj, dev_idx);
                let dev_name = read_bstr_ansi_and_free(dev_name_ptr);
                if dev_name.is_empty() {
                    continue;
                }

                for cls in enabled_classes {
                    let count = (self.fn_num_sensors)(self.obj, dev_idx, cls.as_code()).max(0);
                    for s_idx in 0..count {
                        let mut sensor_id = 0i32;
                        let mut name_ptr: *const c_char = std::ptr::null();
                        let mut raw_val = 0i32;
                        let mut val = -1.0f32;
                        let mut min_val = 0.0f32;
                        let mut max_val = 0.0f32;

                        let ok = (self.fn_sensor_infos)(
                            self.obj,
                            dev_idx,
                            s_idx,
                            cls.as_code(),
                            &mut sensor_id,
                            &mut name_ptr,
                            &mut raw_val,
                            &mut val,
                            &mut min_val,
                            &mut max_val,
                        );
                        let sensor_name = read_bstr_ansi_and_free(name_ptr);
                        if ok != 1 || !is_sensor_value_valid(cls, val) {
                            continue;
                        }

                        let mut unit = default_unit_for_class(cls).to_string();
                        if *cls != SensorClass::Temperature {
                            if let Some(ext_fn) = self.fn_sensor_ext_infos {
                                let mut unit_ptr: *const c_char = std::ptr::null();
                                let mut flag = 0i32;
                                let ext_ok = ext_fn(
                                    self.obj,
                                    dev_idx,
                                    s_idx,
                                    cls.as_code(),
                                    &mut unit_ptr,
                                    &mut flag,
                                );
                                let ext_unit = read_bstr_ansi_and_free(unit_ptr);
                                if ext_ok == 1 && !ext_unit.is_empty() {
                                    unit = ext_unit;
                                }
                            }
                        }

                        out.push(RawSensor {
                            device_name: dev_name.clone(),
                            class: cls.clone(),
                            sensor_id,
                            name: sensor_name,
                            unit,
                            value: val,
                            min_value: min_val,
                            max_value: max_val,
                        });
                    }
                }
            }
            out
        }
    }
}

impl Drop for CpuIdSdk {
    fn drop(&mut self) {
        if !self.obj.is_null() {
            unsafe {
                (self.fn_close)(self.obj);
                (self.fn_destroy)(self.obj);
            }
            self.obj = std::ptr::null_mut();
        }
    }
}

fn describe_init_error(code: i32) -> &'static str {
    match code {
        1 => "Eval version error",
        2 => "Trial version (cần chạy kèm CPU-Z)",
        3 => "SDK mutex locked (hãy tắt JONSBO-AIO.exe hoặc phần mềm CPUID khác đang chạy)",
        4 => "Phát hiện máy ảo",
        16 => "Lỗi tham số/khởi tạo nội bộ (thiếu quyền Administrator?)",
        _ => "Không khởi tạo được driver CPUID (hãy chạy với quyền Administrator)",
    }
}

fn is_sensor_value_valid(cls: &SensorClass, val: f32) -> bool {
    if !val.is_finite() || val.abs() > 1.0e12 {
        return false;
    }
    match cls {
        SensorClass::Temperature => val.round() >= 0.0 && val < 250.0,
        SensorClass::Fan | SensorClass::Utilization => val >= 0.0,
        SensorClass::Voltage | SensorClass::Power | SensorClass::ClockSpeed => val > -1.0e9,
    }
}

fn default_unit_for_class(cls: &SensorClass) -> &'static str {
    match cls {
        SensorClass::Voltage => "V",
        SensorClass::Temperature => "°C",
        SensorClass::Fan => "RPM",
        SensorClass::Power => "W",
        SensorClass::Utilization => "%",
        SensorClass::ClockSpeed => "MHz",
    }
}

unsafe fn read_cstr_no_free(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().trim().to_string()
}

unsafe fn read_bstr_ansi_and_free(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = CStr::from_ptr(ptr).to_string_lossy().trim().to_string();
    SysFreeString(ptr as *const c_void);
    s
}
