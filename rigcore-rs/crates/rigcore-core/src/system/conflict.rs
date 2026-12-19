use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

const CONFLICT_PROCESSES: &[&str] = &["JONSBO-AIO.exe", "JONSBO PC Monitor.exe", "WinUSBDisplay.exe"];
const FAN_CONFLICT_PROCESSES: &[&str] = &["FanControl.exe", "FanControl.Service.exe"];
const RGB_CONFLICT_PROCESSES: &[&str] = &[
    "iGameCenter.Service.exe",
    "iGameCenter.exe",
    "OpenRGB.exe",
    "SignalRgb.exe",
    "LightingService.exe",
    "LEDKeeper2.exe",
    "RGBFusion.exe",
    "PolychromeSync.exe",
    "iCUE.exe",
];

fn detect_processes(targets: &[&str]) -> Vec<String> {
    let mut conflicts = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return conflicts;
        };

        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                for &target in targets {
                    if exe_name.eq_ignore_ascii_case(target)
                        && !conflicts.iter().any(|c: &String| c.eq_ignore_ascii_case(&exe_name))
                    {
                        conflicts.push(exe_name.clone());
                    }
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    conflicts
}

/// Detect running legacy Jonsbo software that locks COM/HID/CPUID handles. Never kills them.
pub fn detect_conflicting_processes() -> Vec<String> {
    detect_processes(CONFLICT_PROCESSES)
}

/// Detect running external fan control software that writes SuperIO PWM registers. Never kills them.
pub fn detect_fan_conflicts() -> Vec<String> {
    detect_processes(FAN_CONFLICT_PROCESSES)
}

/// Detect running RGB/lighting software that may contend over HID or SMBus LED registers. Never kills them.
pub fn detect_rgb_conflicts() -> Vec<String> {
    detect_processes(RGB_CONFLICT_PROCESSES)
}
