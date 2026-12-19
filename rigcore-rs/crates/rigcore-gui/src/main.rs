#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ui;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

use eframe::egui;
use rigcore_core::device::manager::{run_diagnostics, DeviceManager};
use rigcore_core::system::{
    install_panic_hook, log_error, log_info, log_warn, migrate_legacy_data_dir, AppConfig,
    PowerMonitor, Watchdog,
};
use rigcore_core::telemetry::TelemetryHub;
use parking_lot::RwLock;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostMessageW, PostThreadMessageW, SetForegroundWindow,
    ShowWindow, TranslateMessage, MSG, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_USER,
};

use ui::{RigCoreApp, TrayBridge};

const WM_APP_TRAY_WAKE: u32 = WM_USER + 100;
const APP_TITLE: &str = "RigCore";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/rigcore-icon-256.png");

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--diag") {
        unsafe {
            let _ = windows::Win32::System::Console::AttachConsole(
                windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
        let report = run_diagnostics();
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    install_panic_hook();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Enforce single instance (referenced by Inno Setup AppMutex=Global\RigCore_SingleInstance)
    let _mutex_guard = unsafe {
        let handle = CreateMutexW(None, true, w!("Global\\RigCore_SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return Ok(());
        }
        handle
    };

    let migration_result = migrate_legacy_data_dir();
    log_info(format!("=== Khởi động {APP_TITLE} v{APP_VERSION} ==="));
    match migration_result {
        Ok(true) => log_info(format!(
            "Đã di chuyển dữ liệu người dùng từ %LOCALAPPDATA%\\{} sang %LOCALAPPDATA%\\{}",
            AppConfig::LEGACY_DATA_DIR_NAME,
            AppConfig::APP_DATA_DIR_NAME
        )),
        Ok(false) => {}
        Err(e) => log_warn(format!("Không thể di chuyển dữ liệu cũ từ JonsboUnifiedRS: {e}")),
    }

    let (config_data, initial_profile_error) = AppConfig::load_with_fan_profile();
    if let Some(ref err) = initial_profile_error {
        log_warn(format!("Cảnh báo nạp profile quạt lúc khởi động: {err}"));
    }
    let start_minimized =
        args.iter().any(|a| a == "--minimized") || config_data.start_minimized;
    let config = Arc::new(RwLock::new(config_data));

    let power_monitor = Arc::new(PowerMonitor::start());
    let watchdog = Arc::new(Watchdog::start(Arc::clone(&power_monitor)));
    let telemetry_hub = Arc::new(TelemetryHub::start_with_profile_error(
        Arc::clone(&config),
        Some(watchdog.register("telemetry-hub", 5000)),
        initial_profile_error,
    ));
    let device_manager = Arc::new(DeviceManager::start(
        telemetry_hub.shared_snapshot(),
        Arc::clone(&power_monitor),
        Arc::clone(&watchdog),
        Arc::clone(&config),
    ));

    let main_thread_id = unsafe { GetCurrentThreadId() };
    let tray_bridge = Arc::new(TrayBridge {
        main_thread_id,
        hwnd_raw: Arc::new(AtomicIsize::new(0)),
        global_pause: device_manager.global_pause_flag(),
        pause_changed_toast: Arc::new(AtomicBool::new(false)),
        show_requested: Arc::new(AtomicBool::new(!start_minimized)),
        quit_requested: Arc::new(AtomicBool::new(false)),
        egui_ctx: Arc::new(RwLock::new(None)),
    });

    // Build System Tray menu & icon on the main Win32 thread
    let menu = Menu::new();
    let item_show = MenuItem::new("Mở giao diện", true, None);
    let item_pause = MenuItem::new("Tạm dừng / Tiếp tục LCD", true, None);
    let item_quit = MenuItem::new("Thoát", true, None);
    let id_show = item_show.id().clone();
    let id_pause = item_pause.id().clone();
    let id_quit = item_quit.id().clone();
    let _ = menu.append(&item_show);
    let _ = menu.append(&item_pause);
    let _ = menu.append(&item_quit);

    let (window_icon, tray_icon_img) = load_app_icons();

    let _tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(format!("{APP_TITLE} v{APP_VERSION}"))
        .with_icon(tray_icon_img)
        .build();

    {
        let bridge = Arc::clone(&tray_bridge);
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == id_show {
                request_show_window(&bridge);
            } else if event.id == id_pause {
                let prev = bridge.global_pause.fetch_xor(true, Ordering::SeqCst);
                log_info(if !prev {
                    "Người dùng tạm dừng toàn bộ màn hình LCD (Tray)"
                } else {
                    "Người dùng tiếp tục phát màn hình LCD (Tray)"
                });
                bridge.pause_changed_toast.store(true, Ordering::SeqCst);
                if let Some(ref ctx) = *bridge.egui_ctx.read() {
                    ctx.request_repaint();
                }
            } else if event.id == id_quit {
                request_quit_app(&bridge);
            }
        }));
    }

    {
        let bridge = Arc::clone(&tray_bridge);
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                request_show_window(&bridge);
            }
            _ => {}
        }));
    }

    // Background daemon loop: sleep in Win32 `GetMessageW` at 0% UI CPU when hidden in Tray,
    // and open the `eframe` window on demand via `run_and_return: true`.
    while !tray_bridge.quit_requested.load(Ordering::SeqCst) {
        if tray_bridge.show_requested.swap(false, Ordering::SeqCst) {
            let native_options = eframe::NativeOptions {
                run_and_return: true,
                viewport: egui::ViewportBuilder::default()
                    .with_title(APP_TITLE)
                    .with_icon(Arc::clone(&window_icon))
                    .with_inner_size([1080.0, 760.0])
                    .with_min_inner_size([840.0, 580.0]),
                ..Default::default()
            };
            let tel_bg = Arc::clone(&telemetry_hub);
            let dev_bg = Arc::clone(&device_manager);
            let cfg_bg = Arc::clone(&config);
            let bridge_bg = Arc::clone(&tray_bridge);

            if let Err(e) = eframe::run_native(
                APP_TITLE,
                native_options,
                Box::new(move |cc| {
                    Ok(Box::new(RigCoreApp::new(
                        cc,
                        tel_bg,
                        dev_bg,
                        cfg_bg,
                        bridge_bg,
                    )))
                }),
            ) {
                log_error(format!("Lỗi mở cửa sổ giao diện: {e}"));
            }

            device_manager.set_all_previews_wanted(false);
            tray_bridge.hwnd_raw.store(0, Ordering::SeqCst);
            *tray_bridge.egui_ctx.write() = None;
            continue;
        }

        unsafe {
            let mut msg = MSG::default();
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 <= 0 {
                tray_bridge.quit_requested.store(true, Ordering::SeqCst);
                break;
            }
            if msg.message == WM_APP_TRAY_WAKE {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    log_info(format!("=== Thoát {APP_TITLE} ==="));
    device_manager.stop();
    telemetry_hub.stop();

    Ok(())
}

fn request_show_window(bridge: &TrayBridge) {
    bridge.show_requested.store(true, Ordering::SeqCst);
    let raw = bridge.hwnd_raw.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let hwnd = HWND(raw as *mut _);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
    if let Some(ref ctx) = *bridge.egui_ctx.read() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }
    unsafe {
        let _ = PostThreadMessageW(bridge.main_thread_id, WM_APP_TRAY_WAKE, WPARAM(0), LPARAM(0));
    }
}

fn request_quit_app(bridge: &TrayBridge) {
    bridge.quit_requested.store(true, Ordering::SeqCst);
    if let Some(ref ctx) = *bridge.egui_ctx.read() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }
    let raw = bridge.hwnd_raw.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let hwnd = HWND(raw as *mut _);
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    unsafe {
        let _ = PostThreadMessageW(bridge.main_thread_id, WM_APP_TRAY_WAKE, WPARAM(0), LPARAM(0));
    }
}

fn load_app_icons() -> (Arc<egui::IconData>, Icon) {
    let rgba = image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png)
        .expect("valid embedded rigcore-icon-256.png")
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    let window_icon = Arc::new(egui::IconData {
        rgba: rgba.as_raw().clone(),
        width,
        height,
    });

    let tray_rgba = image::imageops::resize(&rgba, 32, 32, image::imageops::FilterType::Lanczos3);
    let tray_icon = Icon::from_rgba(tray_rgba.into_raw(), 32, 32).expect("valid 32x32 tray icon");

    (window_icon, tray_icon)
}
