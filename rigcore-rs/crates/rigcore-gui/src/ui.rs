use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rigcore_core::device::aio_hid::{AioDisplayMode, AioTarget};
use rigcore_core::device::coolmoon_hub::CoolmoonHubStatus;
use rigcore_core::device::manager::DeviceManager;
use rigcore_core::device::ms9132::Ms9132Runtime;
use rigcore_core::device::turbojpeg::JpegFrameEncoder;
use rigcore_core::fan::calibrate::CalibrationRequest;
use rigcore_core::fan::curve::{
    interpolate_curve_points, ControlVerificationStatus, CurvePoint, FanCurveDef, FanTempSource,
    GraphCurveConfig, HysteresisConfig, MixCurveConfig, MixFunction,
};
use rigcore_core::fan::pawnio::{find_lpcio_bin, find_pawnio_dll};
use rigcore_core::fan::profile::{
    create_unique_profile_in_dir, delete_profile_in_dir, import_profile_file_into_dir,
    list_profiles_in_dir, load_profile_from_dir, save_existing_profile_in_dir,
    validate_profile_against_hardware, FanProfileFile, FanProfileSummary,
};
use rigcore_core::fan::superio::FanSensorSource;
use rigcore_core::fan::FanLiveStatus;
use rigcore_core::led::{
    LedColor, LedControlHandle, LedDeviceConfig, LedDeviceRole, LedEffectMode, LedLiveStatus,
    LedTransportKind,
};
use rigcore_core::render::compositor::parse_color;
use rigcore_core::system::pawnio::find_pawnio_module;
use rigcore_core::system::{
    is_autostart_enabled, log_warn, logs_dir, recent_logs, set_autostart_enabled, AppConfig,
};
use rigcore_core::telemetry::cpuid::CpuIdSdk;
use rigcore_core::telemetry::{TelemetryHub, TelemetrySnapshot};
use rigcore_core::theme::{export_vmax, load_theme, DisplayTextInfo};
use parking_lot::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    LcdScreens,
    AioCooler,
    FanControl,
    LedRgb,
    SensorsAndSettings,
}

const LED_EFFECT_MODES: &[LedEffectMode] = &[LedEffectMode::Static];

const LED_PRESET_SWATCHES: &[(&str, [u8; 3])] = &[
    ("Cam Mainboard", [230, 70, 0]),
    ("Cam RAM", [230, 120, 0]),
    ("Trắng", [255, 255, 255]),
    ("Xanh dương", [0, 180, 255]),
    ("Tím", [160, 64, 255]),
    ("Đỏ", [255, 40, 40]),
    ("Xanh lá", [32, 216, 96]),
];

const LED_FLUSH_THROTTLE: Duration = Duration::from_millis(250);
const LED_HISTORY_LIMIT: usize = 10;
const LED_PICKER_SESSION_GAP: Duration = Duration::from_millis(1500);

const TEXT_TYPE_PRESETS: &[(&str, &str)] = &[
    ("CPUTemp", "Nhiệt độ CPU (°C)"),
    ("GPUTemp", "Nhiệt độ GPU (°C)"),
    ("GPUHotspot", "Nhiệt độ GPU Hotspot (°C)"),
    ("MemoryTemp", "Nhiệt độ RAM (°C)"),
    ("VRMTemp", "Nhiệt độ VRM (°C)"),
    ("DiskTemp", "Nhiệt độ Ổ cứng (°C)"),
    ("Custom", "Chữ tĩnh tùy chỉnh"),
    ("CPULoad", "Tải CPU (%)"),
    ("GPULoad", "Tải GPU (%)"),
    ("GPUMemoryLoad", "Tải VRAM (%)"),
    ("MemoryUsage", "Tải RAM (%)"),
    ("MemoryUsageSize", "RAM đã dùng (GB)"),
    ("CpuFrequency", "Xung nhịp CPU (MHz)"),
    ("GpuFrequency", "Xung nhịp GPU (MHz)"),
    ("CPUPower", "Công suất CPU (W)"),
    ("GPUPower", "Công suất GPU (W)"),
    ("CpuVoltage", "Điện áp CPU (V)"),
    ("CPUFan", "Quạt CPU (RPM)"),
    ("SYSFAN", "Quạt Case (RPM)"),
    ("UpNetSpeed", "Tốc độ Upload"),
    ("DownNetSpeed", "Tốc độ Download"),
    ("Volume", "Âm lượng (%)"),
    ("DiskCUsed", "Ổ C đã dùng (%)"),
    ("CurrentTime", "Giờ (HH:MM)"),
    ("CurrentTimeShut", "Giờ:Phút:Giây"),
    ("CurrentDate", "Ngày (YYYY-MM-DD)"),
];

const FONT_PRESETS: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Consolas",
    "Calibri",
    "Tahoma",
    "Verdana",
];

pub struct TrayBridge {
    pub main_thread_id: u32,
    pub hwnd_raw: Arc<AtomicIsize>,
    pub global_pause: Arc<AtomicBool>,
    pub pause_changed_toast: Arc<AtomicBool>,
    pub show_requested: Arc<AtomicBool>,
    pub quit_requested: Arc<AtomicBool>,
    pub egui_ctx: Arc<RwLock<Option<egui::Context>>>,
}

pub struct RigCoreApp {
    telemetry_hub: Arc<TelemetryHub>,
    device_manager: Arc<DeviceManager>,
    config: Arc<RwLock<AppConfig>>,
    tray_bridge: Arc<TrayBridge>,

    active_tab: ActiveTab,
    selected_device_id: Option<String>,
    selected_text_idx: Option<usize>,
    dragging_text_idx: Option<usize>,

    preview_texture: Option<egui::TextureHandle>,
    preview_seq: u64,
    sensor_filter: String,
    fan_show_hidden: bool,
    selected_curve_idx: Option<usize>,
    fan_profiles: Vec<FanProfileSummary>,
    fan_profiles_last_refresh: std::time::Instant,
    new_profile_name: String,
    last_calibration_active: bool,
    led_dirty_pending: bool,
    led_last_flush: std::time::Instant,
    led_color_history: HashMap<String, Vec<LedColor>>,
    led_picker_session: HashMap<String, std::time::Instant>,
    led_hex_buffers: HashMap<String, String>,
    autostart_cached: bool,
    status_toast: Option<(String, std::time::Instant)>,
}

impl RigCoreApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        telemetry_hub: Arc<TelemetryHub>,
        device_manager: Arc<DeviceManager>,
        config: Arc<RwLock<AppConfig>>,
        tray_bridge: Arc<TrayBridge>,
    ) -> Self {
        install_vietnamese_font(&cc.egui_ctx);
        *tray_bridge.egui_ctx.write() = Some(cc.egui_ctx.clone());

        if let Ok(wh) = cc.window_handle() {
            if let RawWindowHandle::Win32(h) = wh.as_raw() {
                tray_bridge.hwnd_raw.store(h.hwnd.get(), Ordering::SeqCst);
            }
        }
        if tray_bridge.hwnd_raw.load(Ordering::SeqCst) == 0 {
            unsafe {
                if let Ok(hwnd) = windows::Win32::UI::WindowsAndMessaging::FindWindowW(
                    None,
                    windows::core::w!("RigCore"),
                ) {
                    if !hwnd.0.is_null() {
                        tray_bridge.hwnd_raw.store(hwnd.0 as isize, Ordering::SeqCst);
                    }
                }
            }
        }

        let fan_profiles = list_profiles_in_dir(&AppConfig::fan_profiles_dir());

        Self {
            telemetry_hub,
            device_manager,
            config,
            tray_bridge,
            active_tab: ActiveTab::LcdScreens,
            selected_device_id: None,
            selected_text_idx: None,
            dragging_text_idx: None,
            preview_texture: None,
            preview_seq: 0,
            sensor_filter: String::new(),
            fan_show_hidden: false,
            selected_curve_idx: Some(0),
            fan_profiles,
            fan_profiles_last_refresh: std::time::Instant::now(),
            new_profile_name: String::new(),
            last_calibration_active: false,
            led_dirty_pending: false,
            led_last_flush: std::time::Instant::now(),
            led_color_history: HashMap::new(),
            led_picker_session: HashMap::new(),
            led_hex_buffers: HashMap::new(),
            autostart_cached: is_autostart_enabled(),
            status_toast: None,
        }
    }

    fn refresh_fan_profiles(&mut self) {
        self.fan_profiles = list_profiles_in_dir(&AppConfig::fan_profiles_dir());
        self.fan_profiles_last_refresh = std::time::Instant::now();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), std::time::Instant::now()));
    }

    /// Hide to Tray cleanly by destroying the `eframe` window (`run_and_return: true`),
    /// returning control to the 0%-CPU native Win32 `GetMessageW` daemon loop in `main()`.
    fn close_window_to_tray(&mut self, ctx: &egui::Context) {
        if self.led_dirty_pending {
            let led_handle = self.device_manager.led_control();
            self.flush_led_config(&led_handle);
        }
        self.device_manager.set_all_previews_wanted(false);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Returns `true` if a quit command is actively closing the window.
    fn handle_tray_events(&mut self, ctx: &egui::Context) -> bool {
        if self.tray_bridge.quit_requested.load(Ordering::SeqCst) {
            if self.led_dirty_pending {
                let led_handle = self.device_manager.led_control();
                self.flush_led_config(&led_handle);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return true;
        }

        if self.tray_bridge.show_requested.swap(false, Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        if self.tray_bridge.pause_changed_toast.swap(false, Ordering::SeqCst) {
            let paused = self.device_manager.is_globally_paused();
            self.set_toast(if paused {
                "Đã tạm dừng toàn bộ màn hình LCD"
            } else {
                "Đã tiếp tục phát màn hình LCD"
            });
        }

        false
    }
}

impl eframe::App for RigCoreApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.handle_tray_events(ctx) {
            return;
        }

        let tel = self.telemetry_hub.snapshot();
        let fan_handle = self.telemetry_hub.fan_control();
        let fan_status = fan_handle.status();
        let led_handle = self.device_manager.led_control();
        let led_status = led_handle.status();
        let led_enabled = self.config.read().led_control.enabled;

        if self.active_tab == ActiveTab::LcdScreens {
            ctx.request_repaint_after(Duration::from_millis(80));
        } else {
            self.device_manager.set_all_previews_wanted(false);
            if (self.active_tab == ActiveTab::FanControl && fan_status.calibration.active)
                || self.led_dirty_pending
                || (self.active_tab == ActiveTab::LedRgb && led_status.probing)
            {
                ctx.request_repaint_after(Duration::from_millis(120));
            } else {
                ctx.request_repaint_after(Duration::from_millis(400));
            }
        }

        if (self.last_calibration_active && !fan_status.calibration.active)
            || (self.active_tab == ActiveTab::FanControl
                && self.fan_profiles_last_refresh.elapsed() >= Duration::from_secs(2))
        {
            self.refresh_fan_profiles();
        }
        self.last_calibration_active = fan_status.calibration.active;

        if self.led_dirty_pending
            && (self.active_tab != ActiveTab::LedRgb
                || self.led_last_flush.elapsed() >= LED_FLUSH_THROTTLE)
        {
            self.flush_led_config(&led_handle);
        }

        let lcds = self.device_manager.list_lcds();
        let aio_status = self.device_manager.aio_status();
        let conflicts = self.device_manager.conflicts();

        if self.selected_device_id.is_none()
            || !lcds
                .iter()
                .any(|d| Some(&d.info.id) == self.selected_device_id.as_ref())
        {
            self.selected_device_id = lcds.first().map(|d| d.info.id.clone());
        }

        // Top Bar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.heading("RigCore");
                ui.small(concat!("v", env!("CARGO_PKG_VERSION")));
                ui.separator();

                let cpuid_color = if tel.cpuid_ok {
                    egui::Color32::from_rgb(80, 210, 120)
                } else {
                    egui::Color32::from_rgb(240, 90, 90)
                };
                ui.colored_label(
                    cpuid_color,
                    if tel.cpuid_ok {
                        format!("CPUID: {:.0}°C / GPU {:.0}°C", tel.cpu_temp, tel.gpu_temp)
                    } else {
                        "CPUID: Lỗi".to_string()
                    },
                );

                ui.separator();
                ui.label(format!("LCD: {} thiết bị", lcds.len()));

                ui.separator();
                let aio_color = if aio_status.connected {
                    egui::Color32::from_rgb(80, 210, 120)
                } else {
                    egui::Color32::GRAY
                };
                ui.colored_label(
                    aio_color,
                    if aio_status.connected {
                        format!("AIO Block: OK ({} gói)", aio_status.packets_sent)
                    } else {
                        "AIO Block: Chưa kết nối".to_string()
                    },
                );

                ui.separator();
                let (fan_color, fan_badge) = fan_badge_label(&fan_status);
                ui.colored_label(fan_color, fan_badge);

                ui.separator();
                let (led_color, led_badge) = led_badge_label(&led_status, led_enabled);
                ui.colored_label(led_color, led_badge);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Thoát hẳn").clicked() {
                        self.tray_bridge.quit_requested.store(true, Ordering::SeqCst);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("Ẩn xuống Tray").clicked() {
                        self.close_window_to_tray(ctx);
                    }
                    let g_paused = self.device_manager.is_globally_paused();
                    if ui
                        .button(if g_paused {
                            "▶ Tiếp tục LCD"
                        } else {
                            "⏸ Tạm dừng LCD"
                        })
                        .clicked()
                    {
                        self.device_manager.toggle_global_pause();
                    }
                });
            });

            if !conflicts.is_empty() {
                ui.add_space(4.0);
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(110, 35, 30))
                    .inner_margin(6.0)
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.colored_label(
                            egui::Color32::WHITE,
                            format!(
                                "⚠ Phát hiện phần mềm cũ đang chạy ({}). Hãy tắt app hãng để tránh tranh chấp cổng USB/COM và CPUID!",
                                conflicts.join(", ")
                            ),
                        );
                    });
            }

            if let Some(ref fan_warn) = fan_status.conflict_warning {
                ui.add_space(4.0);
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(130, 80, 20))
                    .inner_margin(6.0)
                    .corner_radius(4.0)
                    .show(ui, |ui| {
                        ui.colored_label(egui::Color32::WHITE, format!("⚠ {fan_warn}"));
                    });
            }

            if led_enabled && self.active_tab != ActiveTab::LedRgb {
                if let Some(ref led_warn) = led_status.conflict_warning {
                    ui.add_space(4.0);
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(130, 80, 20))
                        .inner_margin(6.0)
                        .corner_radius(4.0)
                        .show(ui, |ui| {
                            ui.colored_label(egui::Color32::WHITE, format!("⚠ {led_warn}"));
                        });
                }
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.active_tab, ActiveTab::LcdScreens, "🖥 Màn hình LCD");
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::AioCooler,
                    "❄ Block Tản AIO (HID)",
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::FanControl,
                    "🌀 Điều khiển Quạt",
                );
                ui.selectable_value(&mut self.active_tab, ActiveTab::LedRgb, "💡 LED / RGB");
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::SensorsAndSettings,
                    "📊 Cảm biến & Cài đặt",
                );

                if let Some((ref msg, ts)) = self.status_toast {
                    if ts.elapsed() < Duration::from_secs(6) {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.colored_label(egui::Color32::from_rgb(120, 210, 255), msg);
                        });
                    }
                }
            });
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.active_tab {
            ActiveTab::LcdScreens => self.render_lcd_tab(ui, ctx, &lcds),
            ActiveTab::AioCooler => self.render_aio_tab(ui, &tel, &aio_status),
            ActiveTab::FanControl => self.render_fan_tab(ui, &tel, &fan_status),
            ActiveTab::LedRgb => self.render_led_tab(ui, &led_handle, &led_status),
            ActiveTab::SensorsAndSettings => self.render_sensors_tab(ui, &tel),
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Window is closed to Tray cleanly; background threads stay alive until `quit_requested`.
        if self.led_dirty_pending {
            let led_handle = self.device_manager.led_control();
            self.flush_led_config(&led_handle);
        }
        self.device_manager.set_all_previews_wanted(false);
        self.tray_bridge.hwnd_raw.store(0, Ordering::SeqCst);
        *self.tray_bridge.egui_ctx.write() = None;
    }
}

impl RigCoreApp {
    fn render_lcd_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        lcds: &[rigcore_core::device::manager::DeviceLiveStatus],
    ) {
        if lcds.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.heading("Chưa phát hiện màn hình LCD Jonsbo nào.");
                ui.add_space(8.0);
                ui.label("Hỗ trợ tự động nhận diện USB Serial CDC (VID_33C3: DS916, DS339, 11.2\", 14.5\"...) và MacroSilicon MS9132 (VID_345F:9132).");
                ui.label("Nếu bạn đang mở JONSBO-AIO.exe của hãng, hãy thoát app hãng để bản Rust kết nối.");
            });
            return;
        }

        // Device selector bar
        ui.horizontal_wrapped(|ui| {
            ui.label("Thiết bị:");
            for d in lcds {
                let label = format!(
                    "{} · {} ({}×{}) [{:.1} FPS · {:.0} KB/s]",
                    d.info.port_or_handle,
                    d.info.model.display_label(),
                    d.info.canvas_width,
                    d.info.canvas_height,
                    d.actual_fps,
                    d.kbps
                );
                let selected = self.selected_device_id.as_deref() == Some(&d.info.id);
                if ui.selectable_label(selected, label).clicked() {
                    self.selected_device_id = Some(d.info.id.clone());
                    self.selected_text_idx = None;
                    self.dragging_text_idx = None;
                    self.preview_texture = None;
                    self.preview_seq = 0;
                }
            }
        });

        let Some(dev) = lcds
            .iter()
            .find(|d| Some(&d.info.id) == self.selected_device_id.as_ref())
            .cloned()
        else {
            return;
        };

        if let Some(ref err) = dev.last_error {
            ui.colored_label(
                egui::Color32::from_rgb(255, 130, 90),
                format!("Trạng thái cổng: {err}"),
            );
        }

        ui.separator();

        let mut settings = dev.settings.clone();
        let mut settings_dirty = false;
        let mut theme = (*dev.theme).clone();
        let mut theme_dirty = false;
        let mut new_theme_path: Option<String> = None;

        // Hardware & Theme toolbar
        ui.horizontal_wrapped(|ui| {
            if ui.button("📂 Nạp .vmax / .JONSBO / .json").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Jonsbo Theme", &["vmax", "JONSBO", "json"])
                    .pick_file()
                {
                    match load_theme(&path, &AppConfig::themes_dir()) {
                        Ok(loaded) => {
                            theme = loaded.config;
                            theme_dirty = true;
                            new_theme_path = Some(path.to_string_lossy().into_owned());
                            self.selected_text_idx = None;
                            self.set_toast(format!("Đã nạp theme: {}", theme.name));
                        }
                        Err(e) => self.set_toast(format!("Lỗi nạp theme: {e}")),
                    }
                }
            }

            if ui.button("📦 Xuất .vmax").clicked() {
                let default_name = format!(
                    "{}.vmax",
                    if theme.name.is_empty() {
                        "CustomTheme"
                    } else {
                        &theme.name
                    }
                );
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(&default_name)
                    .add_filter("Vmax Theme Package", &["vmax"])
                    .save_file()
                {
                    match export_vmax(&theme, &path) {
                        Ok(()) => self.set_toast(format!("Đã xuất file: {}", path.display())),
                        Err(e) => self.set_toast(format!("Lỗi xuất .vmax: {e}")),
                    }
                }
            }

            if ui.button("🎬 Chọn Video / Ảnh nền").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter(
                        "Video / Ảnh",
                        &["mp4", "wmv", "avi", "mov", "gif", "png", "jpg", "jpeg", "bmp", "webp"],
                    )
                    .pick_file()
                {
                    let p_str = path.to_string_lossy().into_owned();
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
                        theme.background_image = Some(p_str);
                        theme.background_video_file = None;
                    } else {
                        theme.background_video_file = Some(p_str);
                        theme.background_image = None;
                    }
                    theme_dirty = true;
                    self.set_toast("Đã cập nhật nền hiển thị (hãy bấm Lưu component để giữ lâu dài)");
                }
            }

            ui.separator();
            ui.label("Độ sáng:");
            if ui
                .add(egui::Slider::new(&mut settings.brightness, 0..=100).suffix("%"))
                .changed()
            {
                settings_dirty = true;
            }

            ui.label("FPS:");
            egui::ComboBox::from_id_salt("fps_combo")
                .selected_text(format!("{} FPS", settings.fps))
                .width(80.0)
                .show_ui(ui, |ui| {
                    for fps in [15u32, 24, 30] {
                        if ui
                            .selectable_value(&mut settings.fps, fps, format!("{fps} FPS"))
                            .changed()
                        {
                            settings_dirty = true;
                        }
                    }
                });

            ui.label("JPEG:");
            if ui
                .add(egui::Slider::new(&mut settings.jpeg_quality, 30..=100))
                .changed()
            {
                settings_dirty = true;
            }

            ui.label("Xoay:");
            let rot_text = match settings.rotation_override {
                None => format!("Tự động ({}°)", dev.info.default_rotation_deg),
                Some(r) => format!("{r}°"),
            };
            egui::ComboBox::from_id_salt("rot_combo")
                .selected_text(rot_text)
                .width(120.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(
                            &mut settings.rotation_override,
                            None,
                            format!("Tự động ({}°)", dev.info.default_rotation_deg),
                        )
                        .changed()
                    {
                        settings_dirty = true;
                    }
                    for deg in [0u16, 90, 180, 270] {
                        if ui
                            .selectable_value(
                                &mut settings.rotation_override,
                                Some(deg),
                                format!("{deg}°"),
                            )
                            .changed()
                        {
                            settings_dirty = true;
                        }
                    }
                });

            if ui.checkbox(&mut settings.paused, "Tạm dừng").changed() {
                settings_dirty = true;
            }
        });

        ui.add_space(6.0);

        // Live Interactive Canvas Preview (throttled & sequence-gated for minimal UI/GPU load)
        if let Some((new_seq, prev)) = self
            .device_manager
            .get_preview_if_newer(&dev.info.id, self.preview_seq)
        {
            self.preview_seq = new_seq;
            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                [prev.width as usize, prev.height as usize],
                &prev.rgba,
            );
            match &mut self.preview_texture {
                Some(tex) => tex.set(color_img, egui::TextureOptions::LINEAR),
                None => {
                    self.preview_texture = Some(ctx.load_texture(
                        "lcd_live_preview",
                        color_img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }

        if let Some(ref tex) = self.preview_texture {
            let cw = dev.info.canvas_width as f32;
            let ch = dev.info.canvas_height as f32;
            let max_w = ui.available_width().max(240.0);
            let max_h = 250.0f32;
            let scale = (max_w / cw).min(max_h / ch).min(1.0);
            let disp_size = egui::vec2(cw * scale, ch * scale);

            ui.horizontal(|ui| {
                ui.label(format!(
                    "Xem trước trực tiếp ({}×{} -> Panel {}×{}, SN: {}) — Kéo thả trực tiếp các nhãn chữ trên khung hình:",
                    dev.info.canvas_width,
                    dev.info.canvas_height,
                    dev.info.panel_width,
                    dev.info.panel_height,
                    dev.info.sn_code
                ));
            });

            let (rect, response) = ui.allocate_exact_size(disp_size, egui::Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            painter.image(
                tex.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            painter.rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0_f32, egui::Color32::GRAY),
                egui::StrokeKind::Outside,
            );

            for (idx, t) in theme.display_texts.iter().enumerate() {
                let px = rect.min.x + (t.left as f32) * scale;
                let py = rect.min.y + (t.top as f32) * scale;
                let handle_rect = egui::Rect::from_min_size(
                    egui::pos2(px, py),
                    egui::vec2(
                        (t.font_size as f32 * 3.5 * scale).max(36.0),
                        (t.font_size as f32 * 1.2 * scale).max(16.0),
                    ),
                );
                let is_sel = self.selected_text_idx == Some(idx);
                let stroke_col = if is_sel {
                    egui::Color32::from_rgb(80, 210, 255)
                } else {
                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, 80)
                };
                painter.rect_stroke(
                    handle_rect,
                    2.0,
                    egui::Stroke::new(if is_sel { 1.5_f32 } else { 0.8_f32 }, stroke_col),
                    egui::StrokeKind::Outside,
                );
            }

            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let canvas_x = ((pos.x - rect.min.x) / scale) as f64;
                    let canvas_y = ((pos.y - rect.min.y) / scale) as f64;
                    let mut best: Option<(usize, f64)> = None;
                    for (idx, t) in theme.display_texts.iter().enumerate() {
                        let dx = canvas_x - (t.left + t.font_size);
                        let dy = canvas_y - (t.top + t.font_size * 0.5);
                        let dist = (dx * dx + dy * dy).sqrt();
                        if dist < 120.0 && best.map_or(true, |(_, d)| dist < d) {
                            best = Some((idx, dist));
                        }
                    }
                    if let Some((idx, _)) = best {
                        self.selected_text_idx = Some(idx);
                        self.dragging_text_idx = Some(idx);
                    }
                }
            }

            if response.dragged() {
                if let Some(idx) = self.dragging_text_idx {
                    if let Some(t) = theme.display_texts.get_mut(idx) {
                        let delta = response.drag_delta();
                        t.left = (t.left + (delta.x / scale) as f64)
                            .round()
                            .clamp(0.0, cw as f64 - 20.0);
                        t.top = (t.top + (delta.y / scale) as f64)
                            .round()
                            .clamp(0.0, ch as f64 - 20.0);
                        theme_dirty = true;
                    }
                }
            }

            if response.drag_stopped() {
                self.dragging_text_idx = None;
            }
        }

        ui.add_space(6.0);
        ui.separator();

        // DisplayTexts Overlay Editor + Persistent Save Component button
        ui.horizontal_wrapped(|ui| {
            ui.heading("Các nhãn chữ & thông số trên màn hình");
            if ui.button("+ Thêm thông số").clicked() {
                theme.display_texts.push(DisplayTextInfo::default());
                self.selected_text_idx = Some(theme.display_texts.len() - 1);
                theme_dirty = true;
            }
            if let Some(idx) = self.selected_text_idx {
                if idx < theme.display_texts.len() && ui.button("🗑 Xóa mục đang chọn").clicked() {
                    theme.display_texts.remove(idx);
                    self.selected_text_idx = None;
                    theme_dirty = true;
                }
            }

            ui.separator();
            let save_btn = egui::Button::new("💾 Lưu component")
                .fill(if dev.theme_unsaved {
                    egui::Color32::from_rgb(35, 115, 190)
                } else {
                    egui::Color32::from_rgb(55, 65, 80)
                });
            if ui.add(save_btn).clicked() {
                // Flush pending edits first so saved JSON matches latest state
                if theme_dirty {
                    self.device_manager
                        .update_device_theme(&dev.info.id, theme.clone(), None);
                    theme_dirty = false;
                }
                match self.device_manager.save_device_theme(&dev.info.id) {
                    Ok(p) => self.set_toast(format!("Đã lưu component: {}", p.display())),
                    Err(e) => self.set_toast(format!("Lỗi lưu component: {e}")),
                }
            }
            if dev.theme_unsaved || theme_dirty {
                ui.colored_label(
                    egui::Color32::from_rgb(255, 195, 80),
                    "● Có thay đổi chưa lưu",
                );
            }
        });

        ui.columns(2, |cols| {
            egui::ScrollArea::vertical()
                .id_salt("text_list_scroll")
                .max_height(210.0)
                .show(&mut cols[0], |ui| {
                    for (idx, t) in theme.display_texts.iter().enumerate() {
                        let sel = self.selected_text_idx == Some(idx);
                        let label = format!(
                            "#{} [{}] \"{}\" ({:.0}, {:.0})",
                            idx + 1,
                            t.text_type,
                            t.text,
                            t.left.round(),
                            t.top.round()
                        );
                        if ui.selectable_label(sel, label).clicked() {
                            self.selected_text_idx = Some(idx);
                        }
                    }
                });

            if let Some(idx) = self.selected_text_idx {
                if let Some(t) = theme.display_texts.get_mut(idx) {
                    egui::Grid::new("text_inspector_grid")
                        .num_columns(2)
                        .spacing([12.0, 6.0])
                        .show(&mut cols[1], |ui| {
                            ui.label("Nguồn dữ liệu:");
                            let cur_label = TEXT_TYPE_PRESETS
                                .iter()
                                .find(|(k, _)| *k == t.text_type)
                                .map(|(_, v)| *v)
                                .unwrap_or(&t.text_type);
                            egui::ComboBox::from_id_salt("text_type_combo")
                                .selected_text(cur_label)
                                .show_ui(ui, |ui| {
                                    for (key, desc) in TEXT_TYPE_PRESETS {
                                        if ui
                                            .selectable_value(
                                                &mut t.text_type,
                                                (*key).to_string(),
                                                *desc,
                                            )
                                            .changed()
                                        {
                                            theme_dirty = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("Tiền tố / Chữ:");
                            ui.vertical(|ui| {
                                if ui.text_edit_singleline(&mut t.text).changed() {
                                    theme_dirty = true;
                                }
                                ui.small("Gợi ý: nhập \"CPU\", \"CPU: \", hoặc dùng {value} để chèn giá trị vào giữa.");
                            });
                            ui.end_row();

                            ui.label("Font chữ:");
                            egui::ComboBox::from_id_salt("font_combo")
                                .selected_text(&t.font_name)
                                .show_ui(ui, |ui| {
                                    for f in FONT_PRESETS {
                                        if ui
                                            .selectable_value(
                                                &mut t.font_name,
                                                (*f).to_string(),
                                                *f,
                                            )
                                            .changed()
                                        {
                                            theme_dirty = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("Cỡ chữ:");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut t.font_size)
                                        .range(10.0..=200.0)
                                        .speed(1.0)
                                        .fixed_decimals(0),
                                )
                                .changed()
                            {
                                t.font_size = t.font_size.round();
                                theme_dirty = true;
                            }
                            ui.end_row();

                            ui.label("Màu chữ:");
                            let rgba = parse_color(&t.color);
                            let mut c32 = egui::Color32::from_rgba_unmultiplied(
                                rgba[0], rgba[1], rgba[2], rgba[3],
                            );
                            if ui.color_edit_button_srgba(&mut c32).changed() {
                                t.color =
                                    format!("#{:02X}{:02X}{:02X}", c32.r(), c32.g(), c32.b());
                                theme_dirty = true;
                            }
                            ui.end_row();

                            ui.label("Kiểu & Hiển thị:");
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut t.bold, "In đậm").changed() {
                                    theme_dirty = true;
                                }
                                if ui.checkbox(&mut t.is_show_title, "Hiện tiền tố").changed() {
                                    theme_dirty = true;
                                }
                            });
                            ui.end_row();

                            ui.label("Tọa độ (X, Y):");
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut t.left)
                                            .prefix("X: ")
                                            .speed(1.0)
                                            .fixed_decimals(0),
                                    )
                                    .changed()
                                {
                                    t.left = t.left.round();
                                    theme_dirty = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut t.top)
                                            .prefix("Y: ")
                                            .speed(1.0)
                                            .fixed_decimals(0),
                                    )
                                    .changed()
                                {
                                    t.top = t.top.round();
                                    theme_dirty = true;
                                }
                            });
                            ui.end_row();
                        });
                }
            } else {
                cols[1].label("Chọn một nhãn chữ bên trái hoặc kéo thả trên khung xem trước để chỉnh sửa.");
            }
        });

        if settings_dirty {
            self.device_manager
                .update_device_settings(&dev.info.id, settings);
        }
        if theme_dirty {
            self.device_manager
                .update_device_theme(&dev.info.id, theme, new_theme_path);
        }
    }

    fn render_aio_tab(
        &mut self,
        ui: &mut egui::Ui,
        tel: &rigcore_core::telemetry::TelemetrySnapshot,
        aio_status: &rigcore_core::device::manager::AioLiveStatus,
    ) {
        ui.heading("Block Tản Nhiệt Nước AIO (USB HID VID_5131 & PID_2007)");
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let color = if aio_status.connected {
                egui::Color32::from_rgb(80, 210, 120)
            } else {
                egui::Color32::from_rgb(240, 150, 70)
            };
            ui.colored_label(
                color,
                if aio_status.connected {
                    format!("Trạng thái: Đang truyền dữ liệu ({} gói)", aio_status.packets_sent)
                } else {
                    "Trạng thái: Chưa kết nối".to_string()
                },
            );
        });
        if let Some(ref err) = aio_status.last_error {
            ui.label(format!("Ghi chú: {err}"));
        }

        ui.separator();

        let (mut aio_cfg, shared_poll_ms, util_enabled) = {
            let r = self.config.read();
            (
                r.aio_cooler.clone(),
                r.telemetry.poll_interval_ms,
                r.telemetry.enable_utilization,
            )
        };
        let mut changed = false;

        egui::Grid::new("aio_settings_grid")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Kích hoạt Block Tản AIO:");
                if ui
                    .checkbox(&mut aio_cfg.enabled, "Gửi gói 64-byte định kỳ")
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label("Đơn vị nhiệt độ:");
                ui.horizontal(|ui| {
                    if ui
                        .radio_value(&mut aio_cfg.fahrenheit, false, "°C (Celsius)")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .radio_value(&mut aio_cfg.fahrenheit, true, "°F (Fahrenheit)")
                        .changed()
                    {
                        changed = true;
                    }
                });
                ui.end_row();

                ui.label("Chế độ hiển thị:");
                ui.horizontal(|ui| {
                    if ui
                        .radio_value(&mut aio_cfg.mode, AioDisplayMode::Temperature, "Nhiệt độ")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .radio_value(&mut aio_cfg.mode, AioDisplayMode::Load, "Mức tải %")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .radio_value(&mut aio_cfg.mode, AioDisplayMode::AutoCycle, "Tự luân phiên")
                        .changed()
                    {
                        changed = true;
                    }
                });
                ui.end_row();

                ui.label("Mục tiêu ưu tiên:");
                ui.horizontal(|ui| {
                    if ui
                        .radio_value(&mut aio_cfg.target, AioTarget::Cpu, "CPU")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .radio_value(&mut aio_cfg.target, AioTarget::Gpu, "GPU")
                        .changed()
                    {
                        changed = true;
                    }
                });
                ui.end_row();

                ui.label("Chu kỳ đổi trang (giây):");
                if ui
                    .add(egui::Slider::new(&mut aio_cfg.cycle_interval_sec, 1..=30).suffix("s"))
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label("Chu kỳ cập nhật:");
                ui.label(format!(
                    "{shared_poll_ms} ms (đồng bộ dùng chung từ tab Cảm biến & Cài đặt)"
                ));
                ui.end_row();
            });

        if aio_cfg.mode != AioDisplayMode::Temperature && !util_enabled {
            ui.add_space(4.0);
            ui.colored_label(
                egui::Color32::from_rgb(255, 190, 80),
                "💡 Bạn đang chọn chế độ hiển thị Mức tải % — hãy tích bật nhóm 'Tải % (Utilization)' ở tab Cảm biến & Cài đặt.",
            );
        }

        if changed {
            let mut w = self.config.write();
            w.aio_cooler = aio_cfg;
            let _ = w.save();
        }

        ui.add_space(12.0);
        ui.separator();
        ui.heading("Dữ liệu thực tế đang cấp cho Block Tản (từ cpuidsdk.dll)");
        ui.add_space(6.0);
        egui::Grid::new("aio_live_metrics")
            .num_columns(4)
            .spacing([24.0, 6.0])
            .show(ui, |ui| {
                ui.label(format!("CPU Temp: {:.1}°C", tel.cpu_temp));
                ui.label(format!("GPU Temp: {:.1}°C", tel.gpu_temp));
                ui.label(format!(
                    "GPU Hotspot: {}",
                    tel.gpu_hotspot_temp
                        .map_or("--".to_string(), |v| format!("{v:.1}°C"))
                ));
                ui.label(format!(
                    "RAM Temp: {}",
                    tel.ram_temp
                        .map_or("--".to_string(), |v| format!("{v:.1}°C"))
                ));
                ui.end_row();

                ui.label(format!(
                    "VRM Temp: {}",
                    tel.vrm_temp
                        .map_or("--".to_string(), |v| format!("{v:.1}°C"))
                ));
                ui.label(format!("CPU Load: {:.0}%", tel.cpu_load));
                ui.label(format!("GPU Load: {:.0}%", tel.gpu_load));
                ui.label(format!("CPU Fan: {:.0} RPM", tel.cpu_fan_rpm));
                ui.end_row();
            });
    }

    fn render_fan_tab(
        &mut self,
        ui: &mut egui::Ui,
        tel: &TelemetrySnapshot,
        fan_status: &FanLiveStatus,
    ) {
        let fan_handle = self.telemetry_hub.fan_control();
        let (mut fan_cfg, mut active_profile) = {
            let r = self.config.read();
            (r.fan_control.clone(), r.active_fan_profile.clone())
        };
        let mut cfg_changed = false;
        let profiles_dir = AppConfig::fan_profiles_dir();
        let cal_busy = fan_status.calibration.active || fan_status.conflict_warning.is_some();

        egui::ScrollArea::vertical()
            .id_salt("fan_tab_outer_scroll")
            .show(ui, |ui| {
                self.render_coolmoon_hub_card(ui);
                ui.add_space(6.0);

                // (A) Thanh Quản lý Profile Quạt (`fan_profiles/`)
                ui.horizontal_wrapped(|ui| {
                    ui.label("Profile cấu hình:");
                    let selected_profile_text = active_profile
                        .as_deref()
                        .unwrap_or("(Chưa chọn profile)");
                    let profiles_snapshot = self.fan_profiles.clone();
                    let mut profile_to_load: Option<String> = None;

                    egui::ComboBox::from_id_salt("fan_profile_combo")
                        .selected_text(selected_profile_text)
                        .width(230.0)
                        .show_ui(ui, |ui| {
                            if profiles_snapshot.is_empty() {
                                ui.small("(Chưa có file profile nào trong fan_profiles/)");
                            }
                            for p in &profiles_snapshot {
                                let label = if !p.valid {
                                    format!(
                                        "⚠ {} ({}) - Lỗi: {}",
                                        p.name,
                                        p.file_name,
                                        p.error.as_deref().unwrap_or("Không hợp lệ")
                                    )
                                } else if let Some(ref chip) = p.chip_name {
                                    format!("{} ({}) [{}]", p.name, p.file_name, chip)
                                } else {
                                    format!("{} ({})", p.name, p.file_name)
                                };
                                let is_sel = active_profile.as_deref() == Some(&p.file_name);
                                if ui.selectable_label(is_sel, label).clicked() {
                                    profile_to_load = Some(p.file_name.clone());
                                }
                            }
                        });

                    if let Some(fname) = profile_to_load {
                        match load_profile_from_dir(&profiles_dir, &fname) {
                            Ok(prof) => {
                                let hw_check = if let (Some(slug), true) = (
                                    fan_status.chip_slug.as_deref(),
                                    fan_status.control_count > 0,
                                ) {
                                    validate_profile_against_hardware(
                                        &prof,
                                        slug,
                                        fan_status.chip_name.as_deref().unwrap_or(slug),
                                        fan_status.control_count,
                                    )
                                } else {
                                    Ok(())
                                };

                                match hw_check {
                                    Ok(()) => {
                                        {
                                            let mut w = self.config.write();
                                            w.active_fan_profile = Some(fname.clone());
                                            w.fan_control = prof.fan_control.clone();
                                            let _ = w.save();
                                        }
                                        active_profile = Some(fname.clone());
                                        fan_cfg = prof.fan_control;
                                        self.selected_curve_idx =
                                            (!fan_cfg.curves.is_empty()).then_some(0);
                                        fan_handle.set_profile_error(None);
                                        fan_handle.notify_config_changed();
                                        self.set_toast(format!(
                                            "Đã nạp profile: {} ({fname})",
                                            prof.name
                                        ));
                                    }
                                    Err(e) => {
                                        {
                                            let mut w = self.config.write();
                                            w.active_fan_profile = Some(fname.clone());
                                            w.fan_control.enabled = false;
                                            let _ = w.save();
                                        }
                                        active_profile = Some(fname.clone());
                                        fan_cfg.enabled = false;
                                        fan_handle.request_restore_all();
                                        fan_handle.set_profile_error(Some(format!(
                                            "Profile '{fname}' không tương thích phần cứng: {e}. Vui lòng chọn profile khác hoặc bấm Quét / Auto Calibrate lại."
                                        )));
                                        self.set_toast(format!(
                                            "Profile '{fname}' không khớp phần cứng: {e}"
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                {
                                    let mut w = self.config.write();
                                    w.active_fan_profile = Some(fname.clone());
                                    w.fan_control.enabled = false;
                                    let _ = w.save();
                                }
                                active_profile = Some(fname.clone());
                                fan_cfg.enabled = false;
                                fan_handle.request_restore_all();
                                fan_handle.set_profile_error(Some(format!(
                                    "Không đọc được thông số từ profile '{fname}': {e}. Vui lòng chọn profile khác hoặc bấm Quét / Auto Calibrate lại."
                                )));
                                self.set_toast(format!("Lỗi nạp profile '{fname}': {e}"));
                            }
                        }
                    }

                    if ui.button("📥 Nạp thêm Profile (.json)").clicked() {
                        let mut dlg = rfd::FileDialog::new()
                            .add_filter("Fan Profile / FanControl JSON", &["json"]);
                        let legacy_dir = Path::new(r"D:\legacy");
                        if legacy_dir.is_dir() {
                            dlg = dlg.set_directory(legacy_dir);
                        }
                        if let Some(path) = dlg.pick_file() {
                            match import_profile_file_into_dir(&profiles_dir, &path) {
                                Ok((new_fname, prof, summary)) => {
                                    self.refresh_fan_profiles();
                                    let hw_check = if let (Some(slug), true) = (
                                        fan_status.chip_slug.as_deref(),
                                        fan_status.control_count > 0,
                                    ) {
                                        validate_profile_against_hardware(
                                            &prof,
                                            slug,
                                            fan_status.chip_name.as_deref().unwrap_or(slug),
                                            fan_status.control_count,
                                        )
                                    } else {
                                        Ok(())
                                    };
                                    match hw_check {
                                        Ok(()) => {
                                            {
                                                let mut w = self.config.write();
                                                w.active_fan_profile = Some(new_fname.clone());
                                                w.fan_control = prof.fan_control.clone();
                                                let _ = w.save();
                                            }
                                            active_profile = Some(new_fname);
                                            fan_cfg = prof.fan_control;
                                            self.selected_curve_idx =
                                                (!fan_cfg.curves.is_empty()).then_some(0);
                                            fan_handle.set_profile_error(None);
                                            fan_handle.notify_config_changed();
                                            self.set_toast(summary);
                                        }
                                        Err(e) => {
                                            {
                                                let mut w = self.config.write();
                                                w.active_fan_profile = Some(new_fname.clone());
                                                w.fan_control.enabled = false;
                                                let _ = w.save();
                                            }
                                            active_profile = Some(new_fname.clone());
                                            fan_cfg.enabled = false;
                                            fan_handle.request_restore_all();
                                            fan_handle.set_profile_error(Some(format!(
                                                "Profile '{new_fname}' không tương thích phần cứng: {e}. Vui lòng chọn profile khác hoặc bấm Quét / Auto Calibrate lại."
                                            )));
                                            self.set_toast(format!(
                                                "Đã nhập '{new_fname}' nhưng không tương thích phần cứng: {e}"
                                            ));
                                        }
                                    }
                                }
                                Err(e) => {
                                    fan_handle.set_profile_error(Some(format!(
                                        "Nạp profile thất bại ({}): {e}. Vui lòng chọn profile hợp lệ khác hoặc bấm Quét / Auto Calibrate lại.",
                                        path.display()
                                    )));
                                    self.set_toast(format!("Nạp profile thất bại: {e}"));
                                }
                            }
                        }
                    }

                    ui.add_sized(
                        [140.0, 22.0],
                        egui::TextEdit::singleline(&mut self.new_profile_name)
                            .hint_text("Tên profile mới..."),
                    );
                    if ui.button("📄 Lưu thành Profile mới").clicked() {
                        let base_name = if self.new_profile_name.trim().is_empty() {
                            "profile".to_string()
                        } else {
                            self.new_profile_name.trim().to_string()
                        };
                        let mut prof = FanProfileFile {
                            schema_version: 1,
                            name: base_name.clone(),
                            chip_name: fan_status.chip_name.clone(),
                            chip_slug: fan_status.chip_slug.clone(),
                            control_count: (fan_status.control_count > 0)
                                .then_some(fan_status.control_count)
                                .or_else(|| {
                                    (!fan_cfg.channels.is_empty())
                                        .then_some(fan_cfg.channels.len())
                                }),
                            created_at: None,
                            updated_at: None,
                            fan_control: fan_cfg.clone(),
                        };
                        match create_unique_profile_in_dir(&profiles_dir, &base_name, &mut prof) {
                            Ok(fname) => {
                                {
                                    let mut w = self.config.write();
                                    w.active_fan_profile = Some(fname.clone());
                                    w.fan_control = fan_cfg.clone();
                                    let _ = w.save();
                                }
                                active_profile = Some(fname.clone());
                                self.new_profile_name.clear();
                                fan_handle.set_profile_error(None);
                                fan_handle.notify_config_changed();
                                self.refresh_fan_profiles();
                                self.set_toast(format!("Đã tạo profile mới: {fname}"));
                            }
                            Err(e) => {
                                self.set_toast(format!("Lỗi lưu profile mới: {e}"));
                            }
                        }
                    }

                    if ui.button("📂 Thư mục Profile").clicked() {
                        let _ = std::fs::create_dir_all(&profiles_dir);
                        let _ = Command::new("explorer").arg(&profiles_dir).spawn();
                    }

                    if ui
                        .add_enabled(
                            active_profile.is_some(),
                            egui::Button::new("🗑 Xóa Profile"),
                        )
                        .clicked()
                    {
                        if let Some(ref fname) = active_profile.clone() {
                            match delete_profile_in_dir(&profiles_dir, fname) {
                                Ok(()) => {
                                    {
                                        let mut w = self.config.write();
                                        if w.active_fan_profile.as_deref() == Some(fname) {
                                            w.active_fan_profile = None;
                                        }
                                        let _ = w.save();
                                    }
                                    active_profile = None;
                                    fan_handle.set_profile_error(None);
                                    self.refresh_fan_profiles();
                                    self.set_toast(format!("Đã xóa profile: {fname}"));
                                }
                                Err(e) => {
                                    self.set_toast(format!("Lỗi xóa profile '{fname}': {e}"));
                                }
                            }
                        }
                    }
                });

                // (B) Khung Cảnh báo Lỗi Profile
                if let Some(ref p_err) = fan_status.profile_error {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .fill(egui::Color32::from_rgb(65, 25, 25))
                        .show(ui, |ui| {
                            ui.colored_label(
                                egui::Color32::from_rgb(255, 130, 95),
                                format!("⚠ LỖI PROFILE QUẠT: {p_err}"),
                            );
                            ui.label("Quạt đang được giữ an toàn ở chế độ BIOS Auto. Bạn có thể chọn một Profile khác ở danh sách trên, hoặc bấm một trong hai nút dưới đây để quét lại thiết bị:");
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("🔍 Quét lại thiết bị quạt").clicked() {
                                    fan_handle.set_profile_error(None);
                                    fan_handle.request_probe();
                                    self.set_toast("Đang quét lại thiết bị quạt SuperIO...");
                                }
                                if ui
                                    .add_enabled(
                                        !cal_busy,
                                        egui::Button::new("🎯 Chạy Auto Calibrate lại"),
                                    )
                                    .clicked()
                                {
                                    fan_handle.set_profile_error(None);
                                    fan_handle.start_calibration(
                                        CalibrationRequest::QuickScanAndPair,
                                    );
                                    self.set_toast("Đang khởi chạy Auto Calibrate...");
                                }
                            });
                        });
                }

                ui.add_space(4.0);

                // (C) Thanh công cụ Quét & Auto Calibrate
                ui.horizontal_wrapped(|ui| {
                    ui.heading("Điều khiển Quạt Bo Mạch Chủ (SuperIO Nuvoton / ITE qua PawnIO)");
                    if ui.button("🔍 Quét thiết bị quạt").clicked() {
                        fan_handle.request_probe();
                        self.set_toast("Đang quét thiết bị quạt SuperIO qua PawnIO...");
                    }
                    let auto_cal_btn = egui::Button::new("🎯 Auto Calibrate (Scan & Ghép cặp)")
                        .fill(egui::Color32::from_rgb(35, 115, 190));
                    if ui.add_enabled(!cal_busy, auto_cal_btn).clicked() {
                        fan_handle.start_calibration(CalibrationRequest::QuickScanAndPair);
                        self.set_toast("Đang bắt đầu Auto Calibrate (Scan & Ghép cặp)...");
                    }
                    if ui
                        .add_enabled(
                            !cal_busy,
                            egui::Button::new("📊 Calibrate chi tiết (Start/Stop %)"),
                        )
                        .clicked()
                    {
                        fan_handle.start_calibration(CalibrationRequest::DeepCurveAll);
                        self.set_toast("Đang bắt đầu Calibrate chi tiết (Start/Stop %)...");
                    }
                    if ui.button("🔄 Trả toàn bộ về BIOS Auto").clicked() {
                        fan_cfg.enabled = false;
                        cfg_changed = true;
                        fan_handle.request_restore_all();
                        self.set_toast("Đã yêu cầu trả toàn bộ kênh quạt về BIOS Auto");
                    }
                });

                if fan_status.calibration.active {
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(format!(
                                "Đang Calibrate: {} (Kênh {}/{})",
                                fan_status.calibration.mode_label,
                                (fan_status.calibration.current_channel + 1)
                                    .min(fan_status.calibration.total_channels.max(1)),
                                fan_status.calibration.total_channels
                            ));
                            let cpu_t = fan_status
                                .calibration
                                .cpu_temp_c
                                .unwrap_or(tel.cpu_temp);
                            ui.label(format!("CPU: {cpu_t:.1}°C / Ngưỡng tự hủy 85°C"));
                            if ui
                                .add(
                                    egui::Button::new("⏹ Hủy ngay (Trả BIOS Auto)")
                                        .fill(egui::Color32::from_rgb(175, 45, 45)),
                                )
                                .clicked()
                            {
                                fan_handle.cancel_calibration();
                                self.set_toast("Đã gửi yêu cầu hủy Calibrate & trả BIOS Auto");
                            }
                        });
                        ui.add(
                            egui::ProgressBar::new(fan_status.calibration.progress)
                                .show_percentage()
                                .animate(true),
                        );
                        ui.label(&fan_status.calibration.step_description);
                    });
                } else if let Some(ref aborted) = fan_status.calibration.aborted_reason {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 165, 90),
                        format!("⚠ Calibrate đã dừng: {aborted}"),
                    );
                } else if let Some(ref summary) = fan_status.calibration.last_summary {
                    ui.colored_label(
                        egui::Color32::from_rgb(100, 215, 140),
                        format!("✅ {summary}"),
                    );
                }

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(
                            &mut fan_cfg.enabled,
                            "Kích hoạt Điều khiển Quạt (đọc nhiệt từ CPUID, ghi PWM tuần tự qua PawnIO)",
                        )
                        .changed()
                    {
                        cfg_changed = true;
                    }
                    if ui
                        .checkbox(
                            &mut fan_cfg.restore_bios_on_sensor_loss,
                            "Tự trả BIOS Auto nếu mất cảm biến CPUID (>5s)",
                        )
                        .changed()
                    {
                        cfg_changed = true;
                    }
                });

                // Hardware chip status strip
                ui.horizontal_wrapped(|ui| {
                    let chip_str = match (fan_status.chip_name.as_deref(), fan_status.hwm_base) {
                        (Some(name), Some(base)) => format!("Chip: {name} @ 0x{base:04X}"),
                        (Some(name), None) => format!("Chip: {name}"),
                        _ => "Chip: Chưa quét (chỉ kết nối khi bật điều khiển hoặc bấm Quét thiết bị quạt)".to_string(),
                    };
                    ui.label(chip_str);
                    if let Some(ref ver) = fan_status.pawnio_version {
                        ui.separator();
                        ui.label(format!("PawnIO v{ver}"));
                    }
                    if fan_status.sensor_failsafe_active {
                        ui.separator();
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 195, 80),
                            "⚠ Đang kích hoạt Failsafe BIOS Auto do mất cảm biến CPUID",
                        );
                    }
                });

                if let Some(ref err) = fan_status.last_error {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 110, 100),
                        format!("Trạng thái PawnIO/SuperIO: {err}"),
                    );
                }

                ui.separator();

                // (D) Bảng kênh điều khiển quạt động
                let controllable_cnt = fan_cfg
                    .channels
                    .iter()
                    .filter(|c| c.verification_status == ControlVerificationStatus::Controllable)
                    .count();
                let chip_display = fan_status
                    .chip_name
                    .as_deref()
                    .unwrap_or("Chưa quét chip");

                ui.horizontal_wrapped(|ui| {
                    ui.strong(format!(
                        "Danh sách kênh quạt ({chip_display} — {controllable_cnt}/{} kênh nghe lệnh Main):",
                        fan_cfg.channels.len()
                    ));
                    ui.checkbox(&mut self.fan_show_hidden, "Hiện kênh ẩn (IsHidden)");
                    ui.small("· Bỏ tích Bật sẽ trả ngay kênh đó về BIOS Auto gốc.");
                });

                let curve_names: Vec<String> = fan_cfg
                    .curves
                    .iter()
                    .map(|c| c.name().to_string())
                    .collect();

                if fan_cfg.channels.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(175, 195, 220),
                        "Chưa có kênh quạt nào. Hãy bấm 🔍 Quét thiết bị quạt hoặc 🎯 Auto Calibrate (Scan & Ghép cặp), hoặc chọn một Profile ở trên.",
                    );
                    ui.add_space(4.0);
                } else {
                    let mut single_cal_channel: Option<usize> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("fan_channels_scroll")
                        .max_height(215.0)
                        .show(ui, |ui| {
                            egui::Grid::new("fan_channels_grid")
                                .striped(true)
                                .num_columns(12)
                                .spacing([8.0, 5.0])
                                .show(ui, |ui| {
                                    ui.strong("#");
                                    ui.strong("Tên kênh");
                                    ui.strong("Trạng thái");
                                    ui.strong("Cảm biến RPM");
                                    ui.strong("Bật");
                                    ui.strong("Chế độ");
                                    ui.strong("Đường cong / % Thủ công");
                                    ui.strong("Min %");
                                    ui.strong("Step ↑/↓ (%/s)");
                                    ui.strong("Target / Thực");
                                    ui.strong("RPM");
                                    ui.strong("Đo");
                                    ui.end_row();

                                    for ch in &mut fan_cfg.channels {
                                        if ch.hidden && !self.fan_show_hidden {
                                            continue;
                                        }
                                        let idx = ch.channel_index;
                                        let live = fan_status
                                            .channels
                                            .iter()
                                            .find(|s| s.channel_index == idx);

                                        let idx_label = if ch.hidden {
                                            format!("#{} (ẩn)", idx + 1)
                                        } else {
                                            format!("#{}", idx + 1)
                                        };
                                        ui.label(idx_label);

                                        if ui
                                            .add_sized(
                                                [110.0, 20.0],
                                                egui::TextEdit::singleline(&mut ch.nickname),
                                            )
                                            .changed()
                                        {
                                            cfg_changed = true;
                                        }

                                        let (badge_color, badge_text) = match ch.verification_status {
                                            ControlVerificationStatus::Controllable => (
                                                egui::Color32::from_rgb(80, 210, 120),
                                                "🟢 Nghe lệnh",
                                            ),
                                            ControlVerificationStatus::Unresponsive => (
                                                egui::Color32::from_rgb(245, 200, 75),
                                                "🟡 Cố định",
                                            ),
                                            ControlVerificationStatus::NotDetected => (
                                                egui::Color32::from_rgb(145, 150, 160),
                                                "⚪ Trống",
                                            ),
                                            ControlVerificationStatus::Unknown => (
                                                egui::Color32::from_rgb(185, 190, 200),
                                                "⚫ Chưa test",
                                            ),
                                        };
                                        let mut hover_lines =
                                            vec![ch.verification_status.label().to_string()];
                                        if let (Some(min_r), Some(max_r)) =
                                            (ch.detected_min_rpm, ch.detected_max_rpm)
                                        {
                                            hover_lines.push(format!(
                                                "Dải RPM: {min_r:.0} .. {max_r:.0} RPM"
                                            ));
                                        }
                                        if let Some(sp) = ch.start_percent {
                                            hover_lines.push(format!("Start %: {sp:.0}%"));
                                        }
                                        if let Some(stp) = ch.stop_percent {
                                            hover_lines.push(format!("Stop %: {stp:.0}%"));
                                        }
                                        if !ch.calibration_points.is_empty() {
                                            let pts = ch
                                                .calibration_points
                                                .iter()
                                                .map(|pt| {
                                                    format!(
                                                        "{:.0}%→{:.0}RPM",
                                                        pt.pwm_percent, pt.rpm
                                                    )
                                                })
                                                .collect::<Vec<_>>()
                                                .join(", ");
                                            hover_lines.push(format!("Bảng đo: {pts}"));
                                        }
                                        ui.colored_label(badge_color, badge_text)
                                            .on_hover_text(hover_lines.join("\n"));

                                        let selected_sensor_text =
                                            match ch.paired_sensor_id.as_deref() {
                                                None => "(Không ghép)".to_string(),
                                                Some(id) => fan_status
                                                    .all_sensors
                                                    .iter()
                                                    .find(|s| s.id == id)
                                                    .map(|s| match s.rpm {
                                                        Some(r) => {
                                                            format!("{} ({:.0} RPM)", s.name, r)
                                                        }
                                                        None => s.name.clone(),
                                                    })
                                                    .unwrap_or_else(|| id.to_string()),
                                            };
                                        egui::ComboBox::from_id_salt(format!(
                                            "fan_ch_sensor_{idx}"
                                        ))
                                        .selected_text(selected_sensor_text)
                                        .width(150.0)
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(
                                                    &mut ch.paired_sensor_id,
                                                    None,
                                                    "(Không ghép)",
                                                )
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                            for s in &fan_status.all_sensors {
                                                let lbl = match s.rpm {
                                                    Some(r) => {
                                                        format!("{} ({:.0} RPM)", s.name, r)
                                                    }
                                                    None => s.name.clone(),
                                                };
                                                if ui
                                                    .selectable_value(
                                                        &mut ch.paired_sensor_id,
                                                        Some(s.id.clone()),
                                                        lbl,
                                                    )
                                                    .changed()
                                                {
                                                    cfg_changed = true;
                                                }
                                            }
                                        });

                                        if ui.checkbox(&mut ch.enabled, "").changed() {
                                            cfg_changed = true;
                                        }

                                        let mode_label = if ch.manual_mode {
                                            "Thủ công"
                                        } else {
                                            "Đường cong"
                                        };
                                        if ui.button(mode_label).clicked() {
                                            ch.manual_mode = !ch.manual_mode;
                                            cfg_changed = true;
                                        }

                                        if ch.manual_mode {
                                            if ui
                                                .add(
                                                    egui::Slider::new(
                                                        &mut ch.manual_percent,
                                                        0.0..=100.0,
                                                    )
                                                    .fixed_decimals(0)
                                                    .suffix("%"),
                                                )
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                        } else {
                                            let cur_name = ch
                                                .curve_name
                                                .clone()
                                                .unwrap_or_else(|| "(Chưa chọn)".to_string());
                                            egui::ComboBox::from_id_salt(format!(
                                                "fan_ch_curve_{idx}"
                                            ))
                                            .selected_text(cur_name)
                                            .width(115.0)
                                            .show_ui(ui, |ui| {
                                                for cname in &curve_names {
                                                    if ui
                                                        .selectable_value(
                                                            &mut ch.curve_name,
                                                            Some(cname.clone()),
                                                            cname,
                                                        )
                                                        .changed()
                                                    {
                                                        cfg_changed = true;
                                                    }
                                                }
                                            });
                                        }

                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut ch.min_percent)
                                                    .range(0.0..=100.0)
                                                    .speed(1.0)
                                                    .fixed_decimals(0)
                                                    .suffix("%"),
                                            )
                                            .changed()
                                        {
                                            cfg_changed = true;
                                        }

                                        ui.horizontal(|ui| {
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut ch.step_up_per_sec)
                                                        .range(0.0..=100.0)
                                                        .speed(1.0)
                                                        .fixed_decimals(0)
                                                        .prefix("↑"),
                                                )
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                            if ui
                                                .add(
                                                    egui::DragValue::new(
                                                        &mut ch.step_down_per_sec,
                                                    )
                                                    .range(0.0..=100.0)
                                                    .speed(1.0)
                                                    .fixed_decimals(0)
                                                    .prefix("↓"),
                                                )
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                        });

                                        let pwm_str = match live {
                                            Some(s) => {
                                                let t_s = s
                                                    .applied_percent
                                                    .map_or("--".to_string(), |v| {
                                                        format!("{v:.0}%")
                                                    });
                                                let hw_s = s
                                                    .hw_pwm_percent
                                                    .map_or("--".to_string(), |v| {
                                                        format!("{v:.0}%")
                                                    });
                                                if s.controlling_hw {
                                                    format!("{t_s} / {hw_s} [HW]")
                                                } else {
                                                    format!("BIOS / {hw_s}")
                                                }
                                            }
                                            None => "-- / --".to_string(),
                                        };
                                        ui.label(pwm_str);

                                        let rpm_str = live
                                            .and_then(|s| s.rpm)
                                            .map_or("--".to_string(), |r| format!("{r:.0} RPM"));
                                        ui.label(rpm_str);

                                        if ui
                                            .add_enabled(!cal_busy, egui::Button::new("📊").small())
                                            .on_hover_text("Đo chi tiết Start/Stop % & bảng PWM→RPM cho riêng kênh này")
                                            .clicked()
                                        {
                                            single_cal_channel = Some(idx);
                                        }

                                        ui.end_row();
                                    }
                                });
                        });

                    if let Some(ch_idx) = single_cal_channel {
                        fan_handle.start_calibration(CalibrationRequest::DeepCurveChannel(ch_idx));
                        self.set_toast(format!(
                            "Đang đo chi tiết Start/Stop % cho kênh #{}...",
                            ch_idx + 1
                        ));
                    }
                }

                ui.separator();

                // Curve & Mix Editor
                ui.horizontal_wrapped(|ui| {
                    ui.strong("Đường cong nhiệt & Mix Curve:");
                    if ui.button("+ Đường cong nhiệt").clicked() {
                        let n = fan_cfg.curves.len() + 1;
                        fan_cfg.curves.push(FanCurveDef::Graph(GraphCurveConfig {
                            name: format!("Curve #{n}"),
                            temp_source: FanTempSource::CpuTemp,
                            points: vec![
                                CurvePoint {
                                    temp_c: 40.0,
                                    percent: 30.0,
                                },
                                CurvePoint {
                                    temp_c: 65.0,
                                    percent: 65.0,
                                },
                                CurvePoint {
                                    temp_c: 85.0,
                                    percent: 100.0,
                                },
                            ],
                            hysteresis: HysteresisConfig::default(),
                        }));
                        self.selected_curve_idx = Some(fan_cfg.curves.len() - 1);
                        cfg_changed = true;
                    }
                    if ui.button("+ Mix Curve (Max/Min/Avg)").clicked() {
                        let n = fan_cfg.curves.len() + 1;
                        fan_cfg.curves.push(FanCurveDef::Mix(MixCurveConfig {
                            name: format!("Mix #{n}"),
                            mix_function: MixFunction::Max,
                            curve_names: Vec::new(),
                        }));
                        self.selected_curve_idx = Some(fan_cfg.curves.len() - 1);
                        cfg_changed = true;
                    }
                    if let Some(sel) = self.selected_curve_idx {
                        if sel < fan_cfg.curves.len()
                            && ui.button("🗑 Xóa đường cong đang chọn").clicked()
                        {
                            let removed_name = fan_cfg.curves.remove(sel).name().to_string();
                            for ch in &mut fan_cfg.channels {
                                if ch.curve_name.as_deref() == Some(&removed_name) {
                                    ch.curve_name = None;
                                }
                            }
                            self.selected_curve_idx = (!fan_cfg.curves.is_empty()).then_some(0);
                            cfg_changed = true;
                        }
                    }
                });

                let mut rename_pair: Option<(String, String)> = None;
                let graph_names_snapshot: Vec<String> = fan_cfg
                    .curves
                    .iter()
                    .filter_map(|c| match c {
                        FanCurveDef::Graph(g) => Some(g.name.clone()),
                        FanCurveDef::Mix(_) => None,
                    })
                    .collect();

                ui.columns(2, |cols| {
                    egui::ScrollArea::vertical()
                        .id_salt("fan_curve_list_scroll")
                        .max_height(220.0)
                        .show(&mut cols[0], |ui| {
                            for (idx, c) in fan_cfg.curves.iter().enumerate() {
                                let sel = self.selected_curve_idx == Some(idx);
                                let desc = match c {
                                    FanCurveDef::Graph(g) => format!(
                                        "📈 {} [{} · {} điểm]",
                                        g.name,
                                        g.temp_source.label(),
                                        g.points.len()
                                    ),
                                    FanCurveDef::Mix(m) => {
                                        format!(
                                            "🔀 {} [{:?}: {}]",
                                            m.name,
                                            m.mix_function,
                                            m.curve_names.join(" + ")
                                        )
                                    }
                                };
                                if ui.selectable_label(sel, desc).clicked() {
                                    self.selected_curve_idx = Some(idx);
                                }
                            }
                        });

                    let Some(sel) = self.selected_curve_idx else {
                        cols[1].label("Chọn một đường cong bên trái để chỉnh sửa.");
                        return;
                    };
                    let Some(curve) = fan_cfg.curves.get_mut(sel) else {
                        cols[1].label("Chọn một đường cong bên trái để chỉnh sửa.");
                        return;
                    };

                    match curve {
                        FanCurveDef::Graph(g) => {
                            let old_name = g.name.clone();
                            cols[1].horizontal_wrapped(|ui| {
                                ui.label("Tên:");
                                if ui
                                    .add_sized([120.0, 20.0], egui::TextEdit::singleline(&mut g.name))
                                    .changed()
                                {
                                    cfg_changed = true;
                                    if g.name != old_name && !g.name.is_empty() {
                                        rename_pair = Some((old_name.clone(), g.name.clone()));
                                    }
                                }

                                ui.label("Nguồn nhiệt:");
                                egui::ComboBox::from_id_salt("fan_curve_temp_src")
                                    .selected_text(g.temp_source.label())
                                    .width(150.0)
                                    .show_ui(ui, |ui| {
                                        for &src in FanTempSource::ALL {
                                            if ui
                                                .selectable_value(&mut g.temp_source, src, src.label())
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                        }
                                    });
                            });

                            cols[1].horizontal_wrapped(|ui| {
                                ui.label("Hysteresis:");
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut g.hysteresis.hysteresis_up)
                                            .range(0.0..=15.0)
                                            .speed(0.5)
                                            .prefix("↑")
                                            .suffix("°C"),
                                    )
                                    .changed()
                                {
                                    cfg_changed = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut g.hysteresis.hysteresis_down)
                                            .range(0.0..=15.0)
                                            .speed(0.5)
                                            .prefix("↓")
                                            .suffix("°C"),
                                    )
                                    .changed()
                                {
                                    cfg_changed = true;
                                }
                                ui.label("Độ trễ:");
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut g.hysteresis.response_time_up_sec)
                                            .range(0.0..=60.0)
                                            .speed(0.5)
                                            .prefix("↑")
                                            .suffix("s"),
                                    )
                                    .changed()
                                {
                                    cfg_changed = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(
                                            &mut g.hysteresis.response_time_down_sec,
                                        )
                                        .range(0.0..=60.0)
                                        .speed(0.5)
                                        .prefix("↓")
                                        .suffix("s"),
                                    )
                                    .changed()
                                {
                                    cfg_changed = true;
                                }
                            });

                            draw_fan_curve_plot(&mut cols[1], g, tel);

                            cols[1].horizontal(|ui| {
                                ui.strong("Các điểm (Nhiệt °C -> Quạt %):");
                                if ui.button("+ Điểm").clicked() {
                                    let last = g.points.last().copied().unwrap_or(CurvePoint {
                                        temp_c: 50.0,
                                        percent: 50.0,
                                    });
                                    g.points.push(CurvePoint {
                                        temp_c: (last.temp_c + 10.0).min(100.0),
                                        percent: (last.percent + 10.0).min(100.0),
                                    });
                                    cfg_changed = true;
                                }
                            });

                            let mut remove_pt: Option<usize> = None;
                            let can_remove = g.points.len() > 1;
                            egui::ScrollArea::vertical()
                                .id_salt("fan_points_scroll")
                                .max_height(80.0)
                                .show(&mut cols[1], |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for (p_idx, pt) in g.points.iter_mut().enumerate() {
                                            ui.group(|ui| {
                                                if ui
                                                    .add(
                                                        egui::DragValue::new(&mut pt.temp_c)
                                                            .range(20.0..=110.0)
                                                            .speed(0.5)
                                                            .fixed_decimals(1)
                                                            .suffix("°C"),
                                                    )
                                                    .changed()
                                                {
                                                    cfg_changed = true;
                                                }
                                                if ui
                                                    .add(
                                                        egui::DragValue::new(&mut pt.percent)
                                                            .range(0.0..=100.0)
                                                            .speed(1.0)
                                                            .fixed_decimals(0)
                                                            .suffix("%"),
                                                    )
                                                    .changed()
                                                {
                                                    cfg_changed = true;
                                                }
                                                if can_remove && ui.small_button("×").clicked() {
                                                    remove_pt = Some(p_idx);
                                                }
                                            });
                                        }
                                    });
                                });
                            if let Some(p_idx) = remove_pt {
                                g.points.remove(p_idx);
                                cfg_changed = true;
                            }
                        }
                        FanCurveDef::Mix(m) => {
                            let old_name = m.name.clone();
                            cols[1].horizontal_wrapped(|ui| {
                                ui.label("Tên Mix:");
                                if ui
                                    .add_sized([140.0, 20.0], egui::TextEdit::singleline(&mut m.name))
                                    .changed()
                                {
                                    cfg_changed = true;
                                    if m.name != old_name && !m.name.is_empty() {
                                        rename_pair = Some((old_name.clone(), m.name.clone()));
                                    }
                                }

                                ui.label("Hàm kết hợp:");
                                egui::ComboBox::from_id_salt("fan_mix_fn_combo")
                                    .selected_text(m.mix_function.label())
                                    .width(150.0)
                                    .show_ui(ui, |ui| {
                                        for &f in MixFunction::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut m.mix_function,
                                                    f,
                                                    f.label(),
                                                )
                                                .changed()
                                            {
                                                cfg_changed = true;
                                            }
                                        }
                                    });
                            });

                            cols[1].add_space(6.0);
                            cols[1].strong("Chọn các đường cong thành phần:");
                            cols[1].horizontal_wrapped(|ui| {
                                for gname in &graph_names_snapshot {
                                    let mut checked = m.curve_names.iter().any(|x| x == gname);
                                    if ui.checkbox(&mut checked, gname).changed() {
                                        if checked {
                                            if !m.curve_names.iter().any(|x| x == gname) {
                                                m.curve_names.push(gname.clone());
                                            }
                                        } else {
                                            m.curve_names.retain(|x| x != gname);
                                        }
                                        cfg_changed = true;
                                    }
                                }
                            });
                        }
                    }
                });

                if let Some((old_name, new_name)) = rename_pair {
                    for ch in &mut fan_cfg.channels {
                        if ch.curve_name.as_deref() == Some(&old_name) {
                            ch.curve_name = Some(new_name.clone());
                        }
                    }
                    for c in &mut fan_cfg.curves {
                        if let FanCurveDef::Mix(m) = c {
                            for member in &mut m.curve_names {
                                if *member == old_name {
                                    *member = new_name.clone();
                                }
                            }
                        }
                    }
                }

                ui.separator();

                // (E) Khung thu gọn `📡 Tất cả cảm biến RPM đã quét (SuperIO + CPUID)`
                egui::CollapsingHeader::new(format!(
                    "📡 Tất cả cảm biến RPM đã quét ({} cảm biến)",
                    fan_status.all_sensors.len()
                ))
                .show(ui, |ui| {
                    if fan_status.all_sensors.is_empty() {
                        ui.small("Chưa phát hiện cảm biến RPM nào.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("all_fan_sensors_scroll")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                egui::Grid::new("all_fan_sensors_grid")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([12.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.strong("Nguồn");
                                        ui.strong("Tên cảm biến");
                                        ui.strong("ID");
                                        ui.strong("Tốc độ RPM");
                                        ui.strong("Đang ghép với kênh");
                                        ui.end_row();

                                        for s in &fan_status.all_sensors {
                                            let src = match s.source {
                                                FanSensorSource::SuperIo { .. } => "SuperIO",
                                                FanSensorSource::Cpuid { .. } => "CPUID",
                                            };
                                            ui.label(src);
                                            ui.label(&s.name);
                                            ui.label(
                                                egui::RichText::new(&s.id).monospace().size(11.0),
                                            );
                                            ui.label(
                                                s.rpm.map_or("--".to_string(), |r| {
                                                    format!("{r:.0} RPM")
                                                }),
                                            );
                                            ui.label(s.paired_control_index.map_or_else(
                                                || "--".to_string(),
                                                |idx| format!("Kênh #{}", idx + 1),
                                            ));
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                });

                if cfg_changed {
                    {
                        let mut w = self.config.write();
                        w.fan_control = fan_cfg.clone();
                        let _ = w.save();
                    }
                    if fan_status.profile_error.is_none() {
                        if let Some(ref fname) = active_profile {
                            if let Ok(mut prof) = load_profile_from_dir(&profiles_dir, fname) {
                                prof.fan_control = fan_cfg;
                                if prof.chip_name.is_none() {
                                    prof.chip_name = fan_status.chip_name.clone();
                                }
                                if prof.chip_slug.is_none() {
                                    prof.chip_slug = fan_status.chip_slug.clone();
                                }
                                if prof.control_count.is_none() && fan_status.control_count > 0 {
                                    prof.control_count = Some(fan_status.control_count);
                                }
                                let _ = save_existing_profile_in_dir(
                                    &profiles_dir,
                                    fname,
                                    &mut prof,
                                );
                            }
                        }
                    }
                    fan_handle.notify_config_changed();
                }
            });
    }

    fn render_coolmoon_hub_card(&mut self, ui: &mut egui::Ui) {
        let coolmoon_handle = self.device_manager.coolmoon_hub();
        let status = coolmoon_handle.status();
        let mut cfg = self.config.read().coolmoon_hub.clone();
        let mut changed = false;

        egui::Frame::group(ui.style())
            .inner_margin(8.0)
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong("🔌 Hub Quạt Coolmoon / USBFAN");
                    let (pill_text, pill_bg) = coolmoon_status_pill(&status);
                    render_led_pill(ui, &pill_text, pill_bg, egui::Color32::WHITE);
                    if status.sync_count > 0 {
                        ui.small(format!("Đã đồng bộ: {} lần", status.sync_count));
                    }
                    ui.separator();
                    let sync_btn = egui::Button::new("🔄 Đồng bộ ngay")
                        .fill(egui::Color32::from_rgb(35, 115, 190));
                    if ui.add(sync_btn).clicked() {
                        coolmoon_handle.request_sync();
                        self.set_toast("Đã gửi yêu cầu đồng bộ Hub Coolmoon / USBFAN");
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut cfg.enabled, "Tự đồng bộ Hub Coolmoon")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .checkbox(
                            &mut cfg.sync_fan_mb,
                            "Đồng bộ tốc độ quạt theo Mainboard (PWM Sync)",
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .checkbox(&mut cfg.sync_light_mb, "Đồng bộ LED ARGB theo Mainboard")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .checkbox(&mut cfg.apply_on_startup, "Áp dụng khi mở máy")
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .checkbox(&mut cfg.apply_on_wake, "Áp dụng lại sau Sleep")
                        .changed()
                    {
                        changed = true;
                    }
                });

                if let Some(ref err) = status.last_error {
                    ui.add_space(2.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 130, 90),
                        format!("Trạng thái Hub Coolmoon: {err}"),
                    );
                }
            });

        if changed {
            {
                let mut w = self.config.write();
                w.coolmoon_hub = cfg.clone();
                let _ = w.save();
            }
            coolmoon_handle.notify_config_changed();
            self.set_toast(if cfg.enabled {
                if cfg.sync_fan_mb {
                    "Đã lưu cấu hình Hub Coolmoon (Quạt: Mainboard PWM Sync)"
                } else {
                    "Đã lưu cấu hình Hub Coolmoon (Quạt: Manual / Software)"
                }
            } else {
                "Đã tắt tự đồng bộ Hub Coolmoon"
            });
        }
    }

    fn flush_led_config(&mut self, led_handle: &LedControlHandle) {
        if let Err(e) = self.config.read().save() {
            log_warn(format!("Không thể lưu cấu hình LED vào config.json: {e}"));
        }
        led_handle.notify_config_changed();
        self.led_dirty_pending = false;
        self.led_last_flush = std::time::Instant::now();
    }

    fn render_led_tab(
        &mut self,
        ui: &mut egui::Ui,
        led_handle: &LedControlHandle,
        led_status: &LedLiveStatus,
    ) {
        let mut led_cfg = self.config.read().led_control.clone();
        let saved_presets_snapshot = led_cfg.custom_presets.clone();
        let mut preset_to_add: Option<LedColor> = None;
        let mut preset_to_remove: Option<LedColor> = None;
        let mut toast_msg: Option<String> = None;
        let mut mem_dirty = false;
        let mut commit_now = false;
        let mut edit_live = false;
        let mut released_edit = false;
        let mut trigger_probe = false;
        let mut trigger_apply = false;

        ui.heading("Điều khiển LED / RGB (Mainboard 5V ARGB & RAM SMBus)");
        ui.add_space(4.0);

        // Non-blocking conflict warning banner
        if let Some(ref warn) = led_status.conflict_warning {
            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(130, 80, 20))
                .inner_margin(8.0)
                .corner_radius(4.0)
                .show(ui, |ui| {
                    ui.colored_label(
                        egui::Color32::WHITE,
                        format!("⚠ {warn}"),
                    );
                });
            ui.add_space(6.0);
        }

        // Master Controls Card
        egui::Frame::group(ui.style())
            .inner_margin(10.0)
            .corner_radius(6.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let was_enabled = led_cfg.enabled;
                    if ui
                        .checkbox(&mut led_cfg.enabled, "Bật điều khiển LED / RGB")
                        .changed()
                    {
                        mem_dirty = true;
                        commit_now = true;
                        if led_cfg.enabled && !was_enabled {
                            trigger_probe = true;
                            self.set_toast(
                                "Đã bật LED / RGB — đang quét thiết bị và áp dụng...",
                            );
                        } else if !led_cfg.enabled && was_enabled {
                            self.set_toast("Đã tạm tắt tự động điều khiển LED / RGB");
                        }
                    }

                    ui.separator();

                    if ui
                        .checkbox(&mut led_cfg.apply_on_startup, "Áp dụng khi mở máy")
                        .changed()
                    {
                        mem_dirty = true;
                        commit_now = true;
                    }
                    if ui
                        .checkbox(&mut led_cfg.apply_on_wake, "Áp dụng lại sau Sleep")
                        .changed()
                    {
                        mem_dirty = true;
                        commit_now = true;
                    }
                    if ui
                        .checkbox(
                            &mut led_cfg.sync_all,
                            "Đồng bộ màu tất cả thiết bị",
                        )
                        .changed()
                    {
                        mem_dirty = true;
                        commit_now = true;
                    }
                });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("🔍 Quét thiết bị LED").clicked() {
                        trigger_probe = true;
                        self.set_toast("Đang quét thiết bị LED (USB HID & SMBus PawnIO)...");
                    }

                    let apply_btn = egui::Button::new("✅ Áp dụng ngay")
                        .fill(egui::Color32::from_rgb(35, 115, 190));
                    if ui.add(apply_btn).clicked() {
                        trigger_apply = true;
                        self.set_toast("Đã gửi yêu cầu áp dụng cấu hình LED / RGB");
                    }

                    ui.separator();
                    if led_status.probing {
                        ui.add(egui::Spinner::new());
                        ui.label("Đang quét thiết bị...");
                        ui.separator();
                    }

                    let pawnio_text = match led_status.pawnio_version.as_deref() {
                        Some(ver) => format!("PawnIO v{ver}"),
                        None if led_status.smbus_available => "PawnIO SMBus: Sẵn sàng".to_string(),
                        None => "PawnIO SMBus: Chưa kết nối".to_string(),
                    };
                    ui.label(pawnio_text);
                    ui.separator();
                    ui.label(format!("Thiết bị phát hiện: {}", led_status.devices.len()));
                    if led_status.apply_count > 0 {
                        ui.separator();
                        ui.small(format!("Đã áp dụng: {} lần", led_status.apply_count));
                    }
                });

                if let Some(ref err) = led_status.last_error {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(240, 90, 90),
                        format!("Lỗi áp dụng LED: {err}"),
                    );
                }
                if !led_status.devices.is_empty() {
                    if let Some(ref hid_err) = led_status.hid_error {
                        ui.add_space(2.0);
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 195, 80),
                            format!("USB HID: {hid_err}"),
                        );
                    }
                    if let Some(ref smbus_err) = led_status.smbus_error {
                        ui.add_space(2.0);
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 195, 80),
                            format!("SMBus RAM: {smbus_err}"),
                        );
                    }
                }
            });

        // Global Sync Card (shown when `sync_all` is ON)
        if led_cfg.sync_all {
            ui.add_space(8.0);
            egui::Frame::group(ui.style())
                .inner_margin(10.0)
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("🎨 Màu chung (Đồng bộ tất cả thiết bị)");
                        render_led_pill(
                            ui,
                            "Sync All",
                            egui::Color32::from_rgb(40, 90, 145),
                            egui::Color32::WHITE,
                        );
                    });
                    ui.add_space(6.0);
                    let target_key = "global".to_string();
                    let history = self
                        .led_color_history
                        .entry(target_key.clone())
                        .or_default();
                    let hex_buf = self
                        .led_hex_buffers
                        .entry(target_key.clone())
                        .or_insert_with(|| led_cfg.global_color.to_hex());
                    let picker_last = self.led_picker_session.get(&target_key).copied();
                    let ev = render_led_color_controls(
                        ui,
                        "led_global",
                        true,
                        &mut led_cfg.global_on,
                        &mut led_cfg.global_mode,
                        LED_EFFECT_MODES,
                        &mut led_cfg.global_color,
                        &mut led_cfg.global_brightness,
                        &saved_presets_snapshot,
                        history,
                        hex_buf,
                        picker_last,
                    );
                    if let Some(ts) = ev.new_picker_session {
                        self.led_picker_session.insert(target_key.clone(), ts);
                    } else if ev.clear_picker_session {
                        self.led_picker_session.remove(&target_key);
                    }
                    if let Some(c) = ev.add_custom_preset {
                        preset_to_add = Some(c);
                    }
                    if let Some(c) = ev.remove_custom_preset {
                        preset_to_remove = Some(c);
                    }
                    if ev.changed {
                        mem_dirty = true;
                    }
                    edit_live |= ev.edit_live;
                    commit_now |= ev.commit_now;
                    released_edit |= ev.released;
                });
        }

        ui.add_space(8.0);
        ui.strong(format!("Thiết bị LED ({})", led_status.devices.len()));
        ui.add_space(4.0);

        // Per-Device Cards inside ScrollArea
        egui::ScrollArea::vertical()
            .id_salt("led_devices_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if led_status.devices.is_empty() {
                    egui::Frame::group(ui.style())
                        .inner_margin(14.0)
                        .corner_radius(6.0)
                        .show(ui, |ui| {
                            ui.strong("Chưa phát hiện thiết bị LED / RGB nào");
                            ui.add_space(4.0);
                            if led_status.probing {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new());
                                    ui.label("Đang quét Mainboard USB HID và thanh RAM SMBus...");
                                });
                            } else {
                                ui.label("• Tích chọn \"Bật điều khiển LED / RGB\" hoặc bấm \"🔍 Quét thiết bị LED\" ở trên để tự động dò tìm thiết bị.");
                                ui.label("• Hỗ trợ Mainboard 5V ARGB qua USB HID và RAM RGB (ENE DRAM) qua SMBus PawnIO.");
                                ui.label("• Lưu ý: điều khiển RAM qua SMBus yêu cầu chạy ứng dụng với quyền Administrator, đã cài PawnIO và có module SmbusPIIX4.bin.");
                            }
                            if let Some(ref hid_err) = led_status.hid_error {
                                ui.add_space(4.0);
                                ui.colored_label(
                                    egui::Color32::from_rgb(255, 195, 80),
                                    format!("Ghi chú USB HID: {hid_err}"),
                                );
                            }
                            if let Some(ref smbus_err) = led_status.smbus_error {
                                ui.add_space(2.0);
                                ui.colored_label(
                                    egui::Color32::from_rgb(255, 195, 80),
                                    format!("Ghi chú SMBus PawnIO: {smbus_err}"),
                                );
                            }
                        });
                    return;
                }

                for dev_status in &led_status.devices {
                    let dev = &dev_status.info;
                    let mut stored_cfg = led_cfg
                        .devices
                        .iter()
                        .find(|d| d.id == dev.id)
                        .cloned()
                        .unwrap_or_else(|| LedDeviceConfig::default_for(dev));
                    let mut display_cfg = led_cfg.effective_config_for(dev);
                    let mut upsert_needed = false;

                    egui::Frame::group(ui.style())
                        .inner_margin(10.0)
                        .corner_radius(6.0)
                        .show(ui, |ui| {
                            // Header row with pills
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&dev.name);

                                let (role_bg, role_text) = match dev.role {
                                    LedDeviceRole::Motherboard => (
                                        egui::Color32::from_rgb(55, 80, 120),
                                        "Mainboard 5V ARGB",
                                    ),
                                    LedDeviceRole::Ram => (
                                        egui::Color32::from_rgb(80, 60, 115),
                                        "RAM",
                                    ),
                                    LedDeviceRole::Other => (
                                        egui::Color32::from_rgb(70, 75, 85),
                                        "Khác",
                                    ),
                                };
                                render_led_pill(ui, role_text, role_bg, egui::Color32::WHITE);

                                let (tr_bg, tr_text) = match dev.transport {
                                    LedTransportKind::UsbHid => (
                                        egui::Color32::from_rgb(40, 95, 95),
                                        "USB HID",
                                    ),
                                    LedTransportKind::Smbus => (
                                        egui::Color32::from_rgb(100, 75, 40),
                                        "SMBus PawnIO",
                                    ),
                                };
                                render_led_pill(ui, tr_text, tr_bg, egui::Color32::WHITE);

                                let shown_led_count =
                                    stored_cfg.led_count.unwrap_or(dev.led_count);
                                render_led_pill(
                                    ui,
                                    &format!("{shown_led_count} LED"),
                                    egui::Color32::from_rgb(55, 62, 74),
                                    egui::Color32::LIGHT_GRAY,
                                );

                                if let Some(ref fw) = dev.firmware {
                                    render_led_pill(
                                        ui,
                                        &format!("FW: {fw}"),
                                        egui::Color32::from_rgb(48, 56, 68),
                                        egui::Color32::from_rgb(190, 205, 225),
                                    );
                                }

                                if dev_status.last_error.is_some() {
                                    render_led_pill(
                                        ui,
                                        "Lỗi",
                                        egui::Color32::from_rgb(145, 42, 42),
                                        egui::Color32::WHITE,
                                    );
                                } else if dev_status.connected {
                                    render_led_pill(
                                        ui,
                                        "OK",
                                        egui::Color32::from_rgb(35, 110, 60),
                                        egui::Color32::WHITE,
                                    );
                                }

                                if led_cfg.sync_all {
                                    ui.small(
                                        egui::RichText::new("• Đang đồng bộ theo màu chung")
                                            .color(egui::Color32::from_rgb(130, 195, 255)),
                                    );
                                }
                            });

                            if let Some(ref err) = dev_status.last_error {
                                ui.add_space(2.0);
                                ui.colored_label(
                                    egui::Color32::from_rgb(240, 90, 90),
                                    format!("Lỗi thiết bị: {err}"),
                                );
                            }

                            ui.add_space(6.0);
                            let supported_modes = if dev.supported_modes.is_empty() {
                                LED_EFFECT_MODES
                            } else {
                                dev.supported_modes.as_slice()
                            };
                            let target_key = dev.id.clone();
                            let history = self
                                .led_color_history
                                .entry(target_key.clone())
                                .or_default();
                            let hex_buf = self
                                .led_hex_buffers
                                .entry(target_key.clone())
                                .or_insert_with(|| display_cfg.color.to_hex());
                            let picker_last = self.led_picker_session.get(&target_key).copied();
                            let ev = render_led_color_controls(
                                ui,
                                &format!("led_dev_{}", dev.id),
                                !led_cfg.sync_all,
                                &mut display_cfg.on,
                                &mut display_cfg.mode,
                                supported_modes,
                                &mut display_cfg.color,
                                &mut display_cfg.brightness,
                                &saved_presets_snapshot,
                                history,
                                hex_buf,
                                picker_last,
                            );
                            if !led_cfg.sync_all {
                                if let Some(ts) = ev.new_picker_session {
                                    self.led_picker_session.insert(target_key.clone(), ts);
                                } else if ev.clear_picker_session {
                                    self.led_picker_session.remove(&target_key);
                                }
                                if let Some(c) = ev.add_custom_preset {
                                    preset_to_add = Some(c);
                                }
                                if let Some(c) = ev.remove_custom_preset {
                                    preset_to_remove = Some(c);
                                }
                                if ev.changed {
                                    stored_cfg.on = display_cfg.on;
                                    stored_cfg.mode = display_cfg.mode;
                                    stored_cfg.color = display_cfg.color;
                                    stored_cfg.brightness = display_cfg.brightness;
                                    upsert_needed = true;
                                    mem_dirty = true;
                                }
                                edit_live |= ev.edit_live;
                                commit_now |= ev.commit_now;
                                released_edit |= ev.released;
                            }

                            if dev.role == LedDeviceRole::Motherboard {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label("Số bóng ARGB (1–200):");
                                    let mut count = stored_cfg
                                        .led_count
                                        .unwrap_or(dev.led_count)
                                        .clamp(1, 200);
                                    let count_resp = ui.add(
                                        egui::DragValue::new(&mut count)
                                            .range(1..=200)
                                            .speed(1.0)
                                            .suffix(" LED"),
                                    );
                                    if count_resp.changed() {
                                        stored_cfg.led_count = Some(count);
                                        upsert_needed = true;
                                        mem_dirty = true;
                                        edit_live = true;
                                    }
                                    if count_resp.drag_stopped() || count_resp.lost_focus() {
                                        released_edit = true;
                                    }
                                });
                            }

                            if upsert_needed {
                                led_cfg.upsert_device(stored_cfg);
                            }
                        });
                    ui.add_space(6.0);
                }
            });

        if let Some(color) = preset_to_add {
            if led_cfg.add_custom_preset(color) {
                mem_dirty = true;
                commit_now = true;
                toast_msg = Some(format!("Đã lưu màu {} vào danh sách Màu đã lưu", color.to_hex()));
            } else {
                toast_msg = Some(format!("Màu {} đã có trong danh sách Màu đã lưu", color.to_hex()));
            }
        }
        if let Some(color) = preset_to_remove {
            if led_cfg.remove_custom_preset(color) {
                mem_dirty = true;
                commit_now = true;
                toast_msg = Some(format!("Đã xóa màu {} khỏi Màu đã lưu", color.to_hex()));
            }
        }
        if let Some(msg) = toast_msg {
            self.set_toast(msg);
        }

        if mem_dirty {
            self.config.write().led_control = led_cfg;
        }
        if edit_live {
            self.led_dirty_pending = true;
        }
        if released_edit && (self.led_dirty_pending || edit_live) {
            commit_now = true;
        }

        let throttle_due =
            self.led_dirty_pending && self.led_last_flush.elapsed() >= LED_FLUSH_THROTTLE;
        if commit_now || throttle_due || (trigger_apply && self.led_dirty_pending) {
            self.flush_led_config(led_handle);
        }
        if trigger_probe {
            led_handle.request_probe();
        }
        if trigger_apply {
            led_handle.request_apply();
        }
    }

    fn render_sensors_tab(
        &mut self,
        ui: &mut egui::Ui,
        tel: &rigcore_core::telemetry::TelemetrySnapshot,
    ) {
        ui.heading("Cài đặt hệ thống & Lấy mẫu dùng chung (LCD + Block Tản AIO + Quạt)");
        ui.small(format!(
            "RigCore v{} — Thư mục dữ liệu: {}",
            env!("CARGO_PKG_VERSION"),
            AppConfig::data_dir().display()
        ));
        ui.add_space(4.0);

        let mut cfg = self.config.read().clone();
        let mut cfg_changed = false;

        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(
                    &mut self.autostart_cached,
                    "Tự khởi động cùng Windows (Task Scheduler - không hiện UAC)",
                )
                .changed()
            {
                match set_autostart_enabled(self.autostart_cached) {
                    Ok(()) => self.set_toast(if self.autostart_cached {
                        "Đã bật tự khởi động cùng Windows"
                    } else {
                        "Đã tắt tự khởi động cùng Windows"
                    }),
                    Err(e) => {
                        self.autostart_cached = is_autostart_enabled();
                        self.set_toast(format!("Lỗi Task Scheduler: {e}"));
                    }
                }
            }

            if ui
                .checkbox(&mut cfg.start_minimized, "Khởi động ẩn xuống Khay hệ thống")
                .changed()
            {
                cfg_changed = true;
            }

            if ui
                .checkbox(&mut cfg.pause_on_display_off, "Tự tắt LCD khi tắt màn hình / Sleep")
                .changed()
            {
                cfg_changed = true;
            }
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Tần số lấy mẫu chung (LCD, AIO & Quạt):");
            for ms in [250u64, 500, 1000, 2000] {
                if ui
                    .radio_value(&mut cfg.telemetry.poll_interval_ms, ms, format!("{ms} ms"))
                    .changed()
                {
                    cfg_changed = true;
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.strong("Nhóm cảm biến cần đọc:");
            if ui
                .checkbox(&mut cfg.telemetry.enable_temperature, "Nhiệt độ (CPU/GPU/Hotspot/RAM/VRM)")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(&mut cfg.telemetry.enable_utilization, "Tải %")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(&mut cfg.telemetry.enable_clock, "Xung nhịp")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(&mut cfg.telemetry.enable_power, "Công suất")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(&mut cfg.telemetry.enable_voltage, "Điện áp")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(&mut cfg.telemetry.enable_fan, "Quạt")
                .changed()
            {
                cfg_changed = true;
            }
            if ui
                .checkbox(
                    &mut cfg.telemetry.enable_windows_metrics,
                    "Windows (Mạng/Âm lượng/Ổ đĩa)",
                )
                .changed()
            {
                cfg_changed = true;
            }
        });

        if cfg_changed {
            let mut w = self.config.write();
            w.start_minimized = cfg.start_minimized;
            w.pause_on_display_off = cfg.pause_on_display_off;
            w.telemetry = cfg.telemetry;
            let _ = w.save();
        }

        ui.add_space(4.0);
        ui.label(format!(
            "Tóm tắt Nhiệt độ: CPU {:.1}°C | GPU {:.1}°C | GPU Hotspot {} | RAM {} | VRM {} | Disk {:.1}°C",
            tel.cpu_temp,
            tel.gpu_temp,
            tel.gpu_hotspot_temp
                .map_or("--".to_string(), |v| format!("{v:.1}°C")),
            tel.ram_temp
                .map_or("--".to_string(), |v| format!("{v:.1}°C")),
            tel.vrm_temp
                .map_or("--".to_string(), |v| format!("{v:.1}°C")),
            tel.disk_temp
        ));

        ui.label(format!("CPUID SDK: {}", tel.cpuid_status));
        ui.label(format!(
            "DLLs: cpuidsdk={} | turbojpeg={} | MS9132={} | PawnIO={} | LpcIO={} | SmbusPIIX4={}",
            CpuIdSdk::find_dll().map_or("Thiếu".into(), |p| p.display().to_string()),
            JpegFrameEncoder::find_dll()
                .map_or("Fallback thuần Rust".into(), |p| p.display().to_string()),
            Ms9132Runtime::find_dll().map_or("Không có".into(), |p| p.display().to_string()),
            find_pawnio_dll().map_or("Chưa cài".into(), |p| p.display().to_string()),
            find_lpcio_bin().map_or("Thiếu".into(), |p| p.display().to_string()),
            find_pawnio_module("SmbusPIIX4.bin")
                .map_or("Thiếu".into(), |p| p.display().to_string()),
        ));

        ui.separator();

        // Watchdog & Incident Log Viewer
        ui.horizontal(|ui| {
            ui.heading("Nhật ký sự cố & Watchdog chống treo tín hiệu");
            if ui.button("📂 Mở thư mục Log").clicked() {
                let dir = logs_dir();
                let _ = std::fs::create_dir_all(&dir);
                let _ = Command::new("explorer").arg(&dir).spawn();
            }
        });
        let logs = recent_logs();
        egui::ScrollArea::vertical()
            .id_salt("watchdog_log_scroll")
            .max_height(110.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if logs.is_empty() {
                    ui.small("Chưa có sự kiện nào.");
                } else {
                    for line in logs.iter().rev().take(40).rev() {
                        let color = if line.contains("[STALL]") || line.contains("[ERROR]") || line.contains("[PANIC]") {
                            egui::Color32::from_rgb(255, 110, 100)
                        } else if line.contains("[WARN]") {
                            egui::Color32::from_rgb(255, 195, 90)
                        } else {
                            egui::Color32::LIGHT_GRAY
                        };
                        ui.colored_label(color, egui::RichText::new(line).monospace().size(11.5));
                    }
                }
            });

        ui.separator();
        ui.horizontal(|ui| {
            ui.heading(format!("Cảm biến phần cứng ({} kênh)", tel.raw_sensors.len()));
            ui.separator();
            ui.label("Lọc:");
            ui.text_edit_singleline(&mut self.sensor_filter);
        });

        let filter_lower = self.sensor_filter.trim().to_ascii_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("sensors_table_scroll")
            .show(ui, |ui| {
                egui::Grid::new("sensors_table")
                    .striped(true)
                    .num_columns(5)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.strong("Thiết bị");
                        ui.strong("Loại");
                        ui.strong("Tên cảm biến");
                        ui.strong("Giá trị");
                        ui.strong("Min / Max");
                        ui.end_row();

                        for s in &tel.raw_sensors {
                            if !filter_lower.is_empty()
                                && !s.device_name.to_ascii_lowercase().contains(&filter_lower)
                                && !s.name.to_ascii_lowercase().contains(&filter_lower)
                                && !s.class.label().to_ascii_lowercase().contains(&filter_lower)
                            {
                                continue;
                            }
                            ui.label(&s.device_name);
                            ui.label(s.class.label());
                            ui.label(&s.name);
                            ui.label(format!("{:.2} {}", s.value, s.unit));
                            ui.label(format!("{:.1} / {:.1}", s.min_value, s.max_value));
                            ui.end_row();
                        }
                    });
            });
    }
}

fn install_vietnamese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "win_ui".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "win_ui".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("win_ui".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
}

fn fan_badge_label(st: &FanLiveStatus) -> (egui::Color32, String) {
    if st.calibration.active {
        (
            egui::Color32::from_rgb(80, 185, 255),
            format!("Quạt: Calibrate ({:.0}%)", st.calibration.progress * 100.0),
        )
    } else if st.profile_error.is_some() {
        (
            egui::Color32::from_rgb(245, 130, 75),
            "Quạt: Lỗi Profile (BIOS Auto)".to_string(),
        )
    } else if st.last_error.is_some() {
        (egui::Color32::from_rgb(240, 90, 90), "Quạt: Lỗi".to_string())
    } else if st.sensor_failsafe_active {
        (
            egui::Color32::from_rgb(255, 195, 80),
            "Quạt: Failsafe BIOS Auto".to_string(),
        )
    } else if st.active {
        let controlled = st.channels.iter().filter(|c| c.controlling_hw).count();
        (
            egui::Color32::from_rgb(80, 210, 120),
            format!(
                "Quạt: {} ({controlled} kênh)",
                st.chip_name.as_deref().unwrap_or("SuperIO")
            ),
        )
    } else {
        (
            egui::Color32::GRAY,
            format!(
                "Quạt: BIOS Auto ({})",
                st.chip_name.as_deref().unwrap_or("Sẵn sàng")
            ),
        )
    }
}

fn led_badge_label(st: &LedLiveStatus, enabled: bool) -> (egui::Color32, String) {
    if st.probing {
        return (
            egui::Color32::from_rgb(80, 185, 255),
            "LED: Đang quét...".to_string(),
        );
    }
    if !enabled {
        let text = if st.devices.is_empty() {
            "LED: Tắt".to_string()
        } else {
            format!("LED: Tắt ({})", st.devices.len())
        };
        return (egui::Color32::GRAY, text);
    }

    let total = st.devices.len();
    let err_count = st.devices.iter().filter(|d| d.last_error.is_some()).count();

    if st.last_error.is_some() && (total == 0 || err_count == total) {
        (egui::Color32::from_rgb(240, 90, 90), "LED: Lỗi".to_string())
    } else if err_count > 0 || st.last_error.is_some() {
        let ok = total.saturating_sub(err_count);
        (
            egui::Color32::from_rgb(255, 195, 80),
            format!("LED: Cảnh báo ({ok}/{total})"),
        )
    } else if st.conflict_warning.is_some() {
        (
            egui::Color32::from_rgb(255, 195, 80),
            if total > 0 {
                format!("LED: {total} thiết bị (xung đột)")
            } else {
                "LED: Xung đột phần mềm".to_string()
            },
        )
    } else if total == 0 {
        if st.hid_error.is_some() || st.smbus_error.is_some() {
            (
                egui::Color32::from_rgb(255, 195, 80),
                "LED: 0 thiết bị".to_string(),
            )
        } else {
            (egui::Color32::GRAY, "LED: Chưa có thiết bị".to_string())
        }
    } else {
        (
            egui::Color32::from_rgb(80, 210, 120),
            format!("LED: {total} thiết bị"),
        )
    }
}

fn coolmoon_status_pill(st: &CoolmoonHubStatus) -> (String, egui::Color32) {
    if st.detected {
        let name = st.product_name.as_deref().unwrap_or("USBFAN");
        let pid_str = st
            .pid
            .map(|p| format!("0x{p:04X}"))
            .unwrap_or_else(|| "----".to_string());
        if st.last_sync_ok {
            (
                format!("{name} ({pid_str}) · Sync OK"),
                egui::Color32::from_rgb(38, 125, 72),
            )
        } else if st.last_error.is_some() {
            (
                format!("{name} ({pid_str}) · Lỗi đồng bộ"),
                egui::Color32::from_rgb(165, 50, 45),
            )
        } else {
            (
                format!("{name} ({pid_str}) · Đang chờ đồng bộ"),
                egui::Color32::from_rgb(145, 100, 30),
            )
        }
    } else {
        (
            "Không tìm thấy thiết bị".to_string(),
            egui::Color32::from_rgb(75, 80, 92),
        )
    }
}

fn led_mode_label(mode: LedEffectMode) -> &'static str {
    match mode {
        LedEffectMode::Static => "Tĩnh (Static)",
    }
}

fn render_led_pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::NONE
        .fill(bg)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .corner_radius(4.0)
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.0));
        });
}

#[derive(Default)]
struct LedEditEvents {
    changed: bool,
    edit_live: bool,
    commit_now: bool,
    released: bool,
    add_custom_preset: Option<LedColor>,
    remove_custom_preset: Option<LedColor>,
    new_picker_session: Option<std::time::Instant>,
    clear_picker_session: bool,
}

fn push_led_history(history: &mut Vec<LedColor>, color: LedColor) {
    history.retain(|&c| c != color);
    history.push(color);
    if history.len() > LED_HISTORY_LIMIT {
        let excess = history.len() - LED_HISTORY_LIMIT;
        history.drain(0..excess);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_led_color_controls(
    ui: &mut egui::Ui,
    id_prefix: &str,
    enabled_ui: bool,
    on: &mut bool,
    mode: &mut LedEffectMode,
    supported_modes: &[LedEffectMode],
    color: &mut LedColor,
    brightness: &mut u8,
    custom_presets: &[LedColor],
    history: &mut Vec<LedColor>,
    hex_buf: &mut String,
    picker_session_last: Option<std::time::Instant>,
) -> LedEditEvents {
    let mut ev = LedEditEvents::default();
    let hex_id = ui.make_persistent_id(format!("{id_prefix}_hex"));

    ui.add_enabled_ui(enabled_ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(on, "Bật đèn").changed() {
                ev.changed = true;
                ev.commit_now = true;
            }

            ui.separator();
            ui.label("Chế độ:");
            egui::ComboBox::from_id_salt(format!("{id_prefix}_mode"))
                .selected_text(led_mode_label(*mode))
                .width(140.0)
                .show_ui(ui, |ui| {
                    for &m in supported_modes {
                        if ui
                            .selectable_value(mode, m, led_mode_label(m))
                            .changed()
                        {
                            ev.changed = true;
                            ev.commit_now = true;
                        }
                    }
                });

            ui.separator();
            ui.label("Màu:");
            let mut rgb = [color.r, color.g, color.b];
            let color_resp = ui.color_edit_button_srgb(&mut rgb);
            if color_resp.changed() {
                let next = LedColor::new(rgb[0], rgb[1], rgb[2]);
                if next != *color {
                    let now = std::time::Instant::now();
                    let in_active_session = picker_session_last
                        .is_some_and(|ts| now.duration_since(ts) <= LED_PICKER_SESSION_GAP);
                    if !in_active_session {
                        push_led_history(history, *color);
                    }
                    ev.new_picker_session = Some(now);
                    *color = next;
                    *hex_buf = color.to_hex();
                    ev.changed = true;
                    ev.edit_live = true;
                }
            }
            if color_resp.drag_stopped() || color_resp.lost_focus() {
                ev.released = true;
                ev.clear_picker_session = true;
            }

            let hex_resp = ui.add(
                egui::TextEdit::singleline(hex_buf)
                    .id(hex_id)
                    .desired_width(72.0)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("#RRGGBB"),
            );
            if hex_resp.has_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Some(parsed) = LedColor::from_hex(hex_buf) {
                        if parsed != *color {
                            push_led_history(history, *color);
                            *color = parsed;
                            ev.changed = true;
                            ev.commit_now = true;
                            ev.clear_picker_session = true;
                        }
                        *hex_buf = color.to_hex();
                    } else {
                        *hex_buf = color.to_hex();
                    }
                    hex_resp.surrender_focus();
                }
            } else if hex_resp.lost_focus() {
                if let Some(parsed) = LedColor::from_hex(hex_buf) {
                    if parsed != *color {
                        push_led_history(history, *color);
                        *color = parsed;
                        ev.changed = true;
                        ev.commit_now = true;
                        ev.clear_picker_session = true;
                    }
                }
                *hex_buf = color.to_hex();
            } else {
                let cur_hex = color.to_hex();
                if *hex_buf != cur_hex {
                    *hex_buf = cur_hex;
                }
            }

            if ui
                .button("+ Lưu màu")
                .on_hover_text(format!("Lưu màu {} vào danh sách Màu đã lưu", color.to_hex()))
                .clicked()
            {
                ev.add_custom_preset = Some(*color);
            }

            let can_undo = !history.is_empty();
            let undo_tip = match history.last() {
                Some(prev) => format!(
                    "Quay lại màu trước: {} (còn {} bước)",
                    prev.to_hex(),
                    history.len()
                ),
                None => "Chưa có màu trước đó".to_string(),
            };
            if ui
                .add_enabled(can_undo, egui::Button::new("↩ Quay lại"))
                .on_hover_text(undo_tip)
                .clicked()
            {
                if let Some(prev) = history.pop() {
                    *color = prev;
                    *hex_buf = prev.to_hex();
                    ev.changed = true;
                    ev.commit_now = true;
                    ev.clear_picker_session = true;
                }
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Màu nhanh:");
            for &(name, [r, g, b]) in LED_PRESET_SWATCHES {
                let target = LedColor::new(r, g, b);
                let is_selected = *color == target;
                let stroke = if is_selected {
                    egui::Stroke::new(2.0_f32, egui::Color32::WHITE)
                } else {
                    egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(95, 100, 115))
                };
                let swatch = egui::Button::new("")
                    .fill(egui::Color32::from_rgb(r, g, b))
                    .stroke(stroke)
                    .min_size(egui::vec2(22.0, 20.0));
                if ui
                    .add(swatch)
                    .on_hover_text(format!("{name} ({})", target.to_hex()))
                    .clicked()
                {
                    if target != *color {
                        push_led_history(history, *color);
                        *color = target;
                        *hex_buf = target.to_hex();
                        ev.changed = true;
                        ev.commit_now = true;
                        ev.clear_picker_session = true;
                    }
                }
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Màu đã lưu:");
            if custom_presets.is_empty() {
                ui.small(
                    egui::RichText::new("Chưa có — bấm \"+ Lưu màu\" để ghim màu hay dùng")
                        .color(egui::Color32::GRAY),
                );
            } else {
                for &saved in custom_presets {
                    let is_selected = *color == saved;
                    let stroke = if is_selected {
                        egui::Stroke::new(2.0_f32, egui::Color32::WHITE)
                    } else {
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(95, 100, 115))
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 1.0;
                        let swatch = egui::Button::new("")
                            .fill(egui::Color32::from_rgb(saved.r, saved.g, saved.b))
                            .stroke(stroke)
                            .min_size(egui::vec2(22.0, 20.0));
                        let resp = ui.add(swatch).on_hover_text(format!(
                            "Màu đã lưu {} (chuột trái: áp dụng, chuột phải: xóa)",
                            saved.to_hex()
                        ));
                        if resp.clicked() && saved != *color {
                            push_led_history(history, *color);
                            *color = saved;
                            *hex_buf = saved.to_hex();
                            ev.changed = true;
                            ev.commit_now = true;
                            ev.clear_picker_session = true;
                        }
                        if resp.secondary_clicked() {
                            ev.remove_custom_preset = Some(saved);
                        }
                        let del_btn = egui::Button::new(egui::RichText::new("×").size(11.0))
                            .min_size(egui::vec2(14.0, 20.0))
                            .frame(false);
                        if ui
                            .add(del_btn)
                            .on_hover_text(format!("Xóa màu đã lưu {}", saved.to_hex()))
                            .clicked()
                        {
                            ev.remove_custom_preset = Some(saved);
                        }
                    });
                }
            }
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Độ sáng:");
            let bright_resp = ui.add(egui::Slider::new(brightness, 0..=100).suffix("%"));
            if bright_resp.changed() {
                ev.changed = true;
                ev.edit_live = true;
            }
            if bright_resp.drag_stopped() || bright_resp.lost_focus() {
                ev.released = true;
            }
        });
    });

    ev
}

fn draw_fan_curve_plot(
    ui: &mut egui::Ui,
    curve: &GraphCurveConfig,
    tel: &TelemetrySnapshot,
) {
    let desired = egui::vec2(ui.available_width().max(260.0), 115.0);
    let (rect, _resp) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(20, 24, 34));
    painter.rect_stroke(
        rect,
        4.0,
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(55, 65, 85)),
        egui::StrokeKind::Outside,
    );

    let pad_l = 28.0;
    let pad_r = 10.0;
    let pad_t = 10.0;
    let pad_b = 18.0;
    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + pad_l, rect.min.y + pad_t),
        egui::pos2(rect.max.x - pad_r, rect.max.y - pad_b),
    );
    if plot.width() <= 10.0 || plot.height() <= 10.0 {
        return;
    }

    let min_t = 20.0f32;
    let max_t = 100.0f32;
    let to_screen = |t: f32, p: f32| -> egui::Pos2 {
        let nx = ((t - min_t) / (max_t - min_t)).clamp(0.0, 1.0);
        let ny = (p / 100.0).clamp(0.0, 1.0);
        egui::pos2(
            plot.min.x + nx * plot.width(),
            plot.max.y - ny * plot.height(),
        )
    };

    let grid_stroke = egui::Stroke::new(
        0.8_f32,
        egui::Color32::from_rgba_unmultiplied(120, 130, 150, 45),
    );
    for pct in [0u32, 50, 100] {
        let p0 = to_screen(min_t, pct as f32);
        let p1 = to_screen(max_t, pct as f32);
        painter.line_segment([p0, p1], grid_stroke);
        painter.text(
            egui::pos2(rect.min.x + 2.0, p0.y - 6.0),
            egui::Align2::LEFT_TOP,
            format!("{pct}%"),
            egui::FontId::proportional(9.5),
            egui::Color32::GRAY,
        );
    }
    for temp in [20u32, 40, 60, 80, 100] {
        let p0 = to_screen(temp as f32, 0.0);
        let p1 = to_screen(temp as f32, 100.0);
        painter.line_segment([p0, p1], grid_stroke);
        painter.text(
            egui::pos2(p0.x - 8.0, plot.max.y + 2.0),
            egui::Align2::LEFT_TOP,
            format!("{temp}°"),
            egui::FontId::proportional(9.5),
            egui::Color32::GRAY,
        );
    }

    let mut sorted = curve.points.clone();
    sorted.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
    if !sorted.is_empty() {
        let mut poly = Vec::with_capacity(sorted.len() + 2);
        poly.push(to_screen(min_t, sorted[0].percent));
        for pt in &sorted {
            poly.push(to_screen(pt.temp_c, pt.percent));
        }
        poly.push(to_screen(max_t, sorted[sorted.len() - 1].percent));

        let line_stroke = egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(80, 200, 255));
        for seg in poly.windows(2) {
            painter.line_segment([seg[0], seg[1]], line_stroke);
        }
        for pt in &sorted {
            painter.circle_filled(
                to_screen(pt.temp_c, pt.percent),
                3.2,
                egui::Color32::from_rgb(130, 225, 255),
            );
        }
    }

    if let Some(cur_t) = curve.temp_source.read_from(tel) {
        let cur_p = interpolate_curve_points(&curve.points, cur_t);
        let top = to_screen(cur_t, 100.0);
        let bot = to_screen(cur_t, 0.0);
        painter.line_segment(
            [top, bot],
            egui::Stroke::new(1.2_f32, egui::Color32::from_rgb(255, 190, 70)),
        );
        painter.circle_filled(
            to_screen(cur_t, cur_p),
            4.5,
            egui::Color32::from_rgb(255, 190, 70),
        );
        painter.text(
            egui::pos2(plot.min.x + 4.0, plot.min.y + 2.0),
            egui::Align2::LEFT_TOP,
            format!("{cur_t:.1}°C -> {cur_p:.0}%"),
            egui::FontId::proportional(10.5),
            egui::Color32::from_rgb(255, 210, 110),
        );
    }
}
