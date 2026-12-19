use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    POWERBROADCAST_SETTING,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    RegisterClassW, TranslateMessage, CW_USEDEFAULT, MSG, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, REGISTER_NOTIFICATION_FLAGS,
    WM_DESTROY, WM_POWERBROADCAST, WNDCLASSW,
};

use super::logger::log_info;

const WM_APP_QUIT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 42;

pub struct PowerMonitor {
    is_display_on: Arc<AtomicBool>,
    is_awake: Arc<AtomicBool>,
    resume_epoch: Arc<AtomicU64>,
    hwnd_raw: Arc<AtomicIsize>,
    worker: Option<JoinHandle<()>>,
}

impl PowerMonitor {
    pub fn start() -> Self {
        let is_display_on = Arc::new(AtomicBool::new(true));
        let is_awake = Arc::new(AtomicBool::new(true));
        let resume_epoch = Arc::new(AtomicU64::new(0));
        let hwnd_raw = Arc::new(AtomicIsize::new(0));

        let disp_bg = Arc::clone(&is_display_on);
        let awake_bg = Arc::clone(&is_awake);
        let resume_bg = Arc::clone(&resume_epoch);
        let hwnd_bg = Arc::clone(&hwnd_raw);

        let worker = thread::Builder::new()
            .name("power-monitor".to_string())
            .spawn(move || {
                run_message_loop(disp_bg, awake_bg, resume_bg, hwnd_bg);
            })
            .expect("failed to spawn power-monitor thread");

        Self {
            is_display_on,
            is_awake,
            resume_epoch,
            hwnd_raw,
            worker: Some(worker),
        }
    }

    pub fn should_screen_be_on(&self) -> bool {
        self.is_display_on.load(Ordering::Relaxed) && self.is_awake.load(Ordering::Relaxed)
    }

    pub fn resume_epoch(&self) -> u64 {
        self.resume_epoch.load(Ordering::Acquire)
    }

    pub fn stop(&mut self) {
        let raw = self.hwnd_raw.load(Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(HWND(raw as *mut _), WM_APP_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

struct WindowState {
    is_display_on: Arc<AtomicBool>,
    is_awake: Arc<AtomicBool>,
    resume_epoch: Arc<AtomicU64>,
}

static GLOBAL_POWER_STATE: parking_lot::Mutex<Option<WindowState>> = parking_lot::Mutex::new(None);

fn run_message_loop(
    is_display_on: Arc<AtomicBool>,
    is_awake: Arc<AtomicBool>,
    resume_epoch: Arc<AtomicU64>,
    hwnd_raw: Arc<AtomicIsize>,
) {
    {
        *GLOBAL_POWER_STATE.lock() = Some(WindowState {
            is_display_on,
            is_awake,
            resume_epoch,
        });
    }

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("RigCorePowerWnd");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(power_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            class_name,
            w!("RigCorePowerMonitor"),
            Default::default(),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        ) else {
            return;
        };

        hwnd_raw.store(hwnd.0 as isize, Ordering::SeqCst);

        let notify: HPOWERNOTIFY = RegisterPowerSettingNotification(
            windows::Win32::Foundation::HANDLE(hwnd.0),
            &GUID_CONSOLE_DISPLAY_STATE,
            REGISTER_NOTIFICATION_FLAGS(0),
        )
        .unwrap_or_default();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !notify.is_invalid() {
            let _ = UnregisterPowerSettingNotification(notify);
        }
        let _ = DestroyWindow(hwnd);
        hwnd_raw.store(0, Ordering::SeqCst);
    }
}

unsafe extern "system" fn power_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_QUIT => {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let wp = wparam.0 as u32;
            if let Some(ref state) = *GLOBAL_POWER_STATE.lock() {
                if wp == PBT_APMSUSPEND {
                    state.is_awake.store(false, Ordering::SeqCst);
                    log_info("Sự kiện nguồn Windows: PBT_APMSUSPEND (PC đang vào Sleep)");
                } else if wp == PBT_APMRESUMEAUTOMATIC || wp == PBT_APMRESUMESUSPEND {
                    state.is_awake.store(true, Ordering::SeqCst);
                    state.is_display_on.store(true, Ordering::SeqCst);
                    state.resume_epoch.fetch_add(1, Ordering::SeqCst);
                    log_info("Sự kiện nguồn Windows: Resume từ Sleep, khôi phục tín hiệu LCD");
                } else if wp == PBT_POWERSETTINGCHANGE && lparam.0 != 0 {
                    let setting = &*(lparam.0 as *const POWERBROADCAST_SETTING);
                    if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && setting.DataLength >= 4
                    {
                        let val = std::ptr::read_unaligned(setting.Data.as_ptr() as *const u32);
                        // 0 = Off, 1 = On, 2 = Dimmed
                        let prev = state.is_display_on.swap(val != 0, Ordering::SeqCst);
                        if prev != (val != 0) {
                            log_info(format!(
                                "Sự kiện màn hình chính Windows: GUID_CONSOLE_DISPLAY_STATE = {} ({})",
                                val,
                                if val == 0 { "Tắt" } else { "Bật" }
                            ));
                        }
                    }
                }
            }
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
