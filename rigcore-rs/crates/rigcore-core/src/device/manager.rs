use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::Serialize;

use crate::fan::pawnio::{find_lpcio_bin, find_pawnio_dll};
use crate::led::{LedControlHandle, LedManager};
use crate::render::{FrameCompositor, MediaSource};
use crate::system::pawnio::find_pawnio_module;
use crate::system::{
    detect_conflicting_processes, detect_fan_conflicts, detect_rgb_conflicts, log_error, log_info,
    log_warn, AppConfig, DeviceSettings, PowerMonitor, Watchdog, WorkerHeartbeat, WorkerPhase,
};
use crate::telemetry::cpuid::CpuIdSdk;
use crate::telemetry::TelemetrySnapshot;
use crate::theme::{load_theme, SchemeConfig};

use super::aio_hid::{AioCoolerConfig, AioHidDriver};
use super::coolmoon_hub::{is_present_on_bus as is_coolmoon_hub_present, CoolmoonHubHandle, CoolmoonHubManager};
use super::dls_serial::{scan_serial_ports, DiscoveredSerialPort, DlsSerialBackend};
use super::ms9132::Ms9132Runtime;
use super::turbojpeg::JpegFrameEncoder;
use super::{
    compute_orientation_rule, get_device_name_by_size, DisplayBackend, DisplayDeviceInfo,
    TransportKind,
};

#[derive(Debug, Clone)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct DeviceLiveStatus {
    pub info: DisplayDeviceInfo,
    pub connected: bool,
    pub actual_fps: f32,
    pub kbps: f32,
    pub last_error: Option<String>,
    pub settings: DeviceSettings,
    pub theme: Arc<SchemeConfig>,
    pub theme_unsaved: bool,
}

#[derive(Debug, Clone)]
pub struct AioLiveStatus {
    pub connected: bool,
    pub device_path: String,
    pub last_error: Option<String>,
    pub packets_sent: u64,
}

struct SerialBackendAdapter {
    inner: DlsSerialBackend,
    encoder: JpegFrameEncoder,
    jpeg_buf: Vec<u8>,
}

impl DisplayBackend for SerialBackendAdapter {
    fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }

    fn reconnect(&mut self) -> Result<(), String> {
        self.inner.reconnect().map_err(|e| e.to_string())
    }

    fn set_brightness(&mut self, brightness: u8) -> Result<(), String> {
        self.inner.set_brightness(brightness).map_err(|e| e.to_string())
    }

    fn set_power(&mut self, on: bool, restore_brightness: u8) -> Result<(), String> {
        self.inner
            .set_power(on, restore_brightness)
            .map_err(|e| e.to_string())
    }

    fn send_panel_bgra(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        jpeg_quality: u8,
    ) -> Result<usize, String> {
        self.send_panel_bgra_with_hb(panel_bgra, width, height, jpeg_quality, None)
    }

    fn send_panel_bgra_with_hb(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        jpeg_quality: u8,
        hb: Option<&Arc<WorkerHeartbeat>>,
    ) -> Result<usize, String> {
        {
            let _g = hb.map(|h| h.enter_phase(WorkerPhase::JpegEncode));
            self.encoder
                .encode_bgra(panel_bgra, width, height, jpeg_quality, &mut self.jpeg_buf)
                .map_err(|e| e.to_string())?;
        }
        self.inner
            .send_jpeg_frame_with_hb(&self.jpeg_buf, hb)
            .map_err(|e| e.to_string())?;
        Ok(self.jpeg_buf.len())
    }
}

struct Ms9132BackendAdapter {
    runtime: Arc<Ms9132Runtime>,
    handle: u32,
    connected: bool,
}

impl DisplayBackend for Ms9132BackendAdapter {
    fn is_connected(&self) -> bool {
        self.connected
    }

    fn reconnect(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn set_brightness(&mut self, _brightness: u8) -> Result<(), String> {
        Ok(())
    }

    fn set_power(&mut self, on: bool, _restore_brightness: u8) -> Result<(), String> {
        if on {
            self.runtime.resume();
        } else {
            self.runtime.pause();
        }
        Ok(())
    }

    fn send_panel_bgra(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        _jpeg_quality: u8,
    ) -> Result<usize, String> {
        self.runtime
            .send_picture(self.handle, width, height, panel_bgra)
            .map_err(|e| e.to_string())?;
        Ok(panel_bgra.len())
    }

    fn send_panel_bgra_with_hb(
        &mut self,
        panel_bgra: &[u8],
        width: u32,
        height: u32,
        _jpeg_quality: u8,
        hb: Option<&Arc<WorkerHeartbeat>>,
    ) -> Result<usize, String> {
        let _g = hb.map(|h| h.enter_phase(WorkerPhase::Ms9132Send));
        self.send_panel_bgra(panel_bgra, width, height, 0)
    }
}

struct ManagedLcdWorker {
    state: Arc<RwLock<DeviceLiveStatus>>,
    preview: Arc<RwLock<Option<PreviewImage>>>,
    preview_seq: Arc<AtomicU64>,
    preview_wanted: Arc<AtomicBool>,
    theme_dirty: Arc<AtomicBool>,
    brightness_dirty: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

pub struct DeviceManager {
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    power: Arc<PowerMonitor>,
    watchdog: Arc<Watchdog>,
    config: Arc<RwLock<AppConfig>>,
    lcd_workers: Arc<RwLock<HashMap<String, ManagedLcdWorker>>>,
    aio_status: Arc<RwLock<AioLiveStatus>>,
    coolmoon_hub: Arc<CoolmoonHubManager>,
    led_manager: Arc<LedManager>,
    conflicts: Arc<RwLock<Vec<String>>>,
    global_pause: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    scanner_thread: Mutex<Option<JoinHandle<()>>>,
    aio_thread: Mutex<Option<JoinHandle<()>>>,
}

impl DeviceManager {
    pub fn start(
        telemetry: Arc<RwLock<TelemetrySnapshot>>,
        power: Arc<PowerMonitor>,
        watchdog: Arc<Watchdog>,
        config: Arc<RwLock<AppConfig>>,
    ) -> Self {
        let lcd_workers = Arc::new(RwLock::new(HashMap::new()));
        let aio_status = Arc::new(RwLock::new(AioLiveStatus {
            connected: false,
            device_path: String::new(),
            last_error: None,
            packets_sent: 0,
        }));
        let conflicts = Arc::new(RwLock::new(detect_conflicting_processes()));
        let global_pause = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let coolmoon_hub = Arc::new(CoolmoonHubManager::start(
            Arc::clone(&config),
            Arc::clone(&power),
        ));
        let led_manager = Arc::new(LedManager::start(
            Arc::clone(&config),
            Arc::clone(&power),
            Arc::clone(&watchdog),
        ));

        let scanner_hb = watchdog.register("device-scanner", 4000);
        let aio_hb = watchdog.register("aio-cooler-hid", 3000);

        let scanner_thread = {
            let workers_bg = Arc::clone(&lcd_workers);
            let tel_bg = Arc::clone(&telemetry);
            let pwr_bg = Arc::clone(&power);
            let wd_bg = Arc::clone(&watchdog);
            let cfg_bg = Arc::clone(&config);
            let conf_bg = Arc::clone(&conflicts);
            let pause_bg = Arc::clone(&global_pause);
            let stop_bg = Arc::clone(&stop_flag);
            thread::Builder::new()
                .name("device-scanner".to_string())
                .spawn(move || {
                    run_device_scanner(
                        workers_bg, tel_bg, pwr_bg, wd_bg, scanner_hb, cfg_bg, conf_bg, pause_bg,
                        stop_bg,
                    );
                })
                .expect("failed to spawn device-scanner")
        };

        let aio_thread = {
            let tel_bg = Arc::clone(&telemetry);
            let cfg_bg = Arc::clone(&config);
            let st_bg = Arc::clone(&aio_status);
            let conf_bg = Arc::clone(&conflicts);
            let stop_bg = Arc::clone(&stop_flag);
            thread::Builder::new()
                .name("aio-cooler-hid".to_string())
                .spawn(move || {
                    run_aio_hid_worker(tel_bg, cfg_bg, st_bg, conf_bg, aio_hb, stop_bg);
                })
                .expect("failed to spawn aio-cooler-hid")
        };

        Self {
            telemetry,
            power,
            watchdog,
            config,
            lcd_workers,
            aio_status,
            coolmoon_hub,
            led_manager,
            conflicts,
            global_pause,
            stop_flag,
            scanner_thread: Mutex::new(Some(scanner_thread)),
            aio_thread: Mutex::new(Some(aio_thread)),
        }
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.conflicts.read().clone()
    }

    pub fn aio_status(&self) -> AioLiveStatus {
        self.aio_status.read().clone()
    }

    pub fn coolmoon_hub(&self) -> CoolmoonHubHandle {
        self.coolmoon_hub.handle()
    }

    pub fn led_control(&self) -> LedControlHandle {
        self.led_manager.handle()
    }

    pub fn is_globally_paused(&self) -> bool {
        self.global_pause.load(Ordering::Relaxed)
    }

    pub fn global_pause_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.global_pause)
    }

    pub fn toggle_global_pause(&self) -> bool {
        let prev = self.global_pause.fetch_xor(true, Ordering::SeqCst);
        let new_state = !prev;
        log_info(if new_state {
            "Người dùng tạm dừng toàn bộ màn hình LCD"
        } else {
            "Người dùng tiếp tục phát màn hình LCD"
        });
        new_state
    }

    pub fn list_lcds(&self) -> Vec<DeviceLiveStatus> {
        let map = self.lcd_workers.read();
        let mut out: Vec<DeviceLiveStatus> = map.values().map(|w| w.state.read().clone()).collect();
        out.sort_by(|a, b| a.info.id.cmp(&b.info.id));
        out
    }

    pub fn get_preview_if_newer(&self, device_id: &str, last_seq: u64) -> Option<(u64, PreviewImage)> {
        let map = self.lcd_workers.read();
        for (id, w) in map.iter() {
            w.preview_wanted.store(id == device_id, Ordering::Relaxed);
        }
        let worker = map.get(device_id)?;
        let seq = worker.preview_seq.load(Ordering::Acquire);
        if seq == 0 || seq == last_seq {
            return None;
        }
        let img = worker.preview.read().clone()?;
        Some((seq, img))
    }

    pub fn get_preview(&self, device_id: &str) -> Option<PreviewImage> {
        let map = self.lcd_workers.read();
        let worker = map.get(device_id)?;
        worker.preview_wanted.store(true, Ordering::Relaxed);
        let img = worker.preview.read().clone();
        img
    }

    pub fn set_preview_wanted(&self, device_id: &str, wanted: bool) {
        if let Some(worker) = self.lcd_workers.read().get(device_id) {
            worker.preview_wanted.store(wanted, Ordering::Relaxed);
        }
    }

    pub fn set_all_previews_wanted(&self, wanted: bool) {
        let map = self.lcd_workers.read();
        for worker in map.values() {
            worker.preview_wanted.store(wanted, Ordering::Relaxed);
        }
    }

    pub fn update_device_settings(&self, device_id: &str, settings: DeviceSettings) {
        let map = self.lcd_workers.read();
        if let Some(worker) = map.get(device_id) {
            let mut st = worker.state.write();
            let brightness_changed = st.settings.brightness != settings.brightness;
            let theme_changed = st.settings.theme_path != settings.theme_path;
            let sn = st.info.sn_code.clone();
            st.settings = settings.clone();
            drop(st);

            if brightness_changed {
                worker.brightness_dirty.store(true, Ordering::SeqCst);
            }
            if theme_changed {
                if let Some(ref path) = settings.theme_path {
                    if let Ok(loaded) = load_theme(Path::new(path), &AppConfig::themes_dir()) {
                        let mut st_w = worker.state.write();
                        st_w.theme = Arc::new(loaded.config);
                        st_w.theme_unsaved = false;
                    }
                }
                worker.theme_dirty.store(true, Ordering::SeqCst);
            }

            let mut cfg = self.config.write();
            cfg.devices.insert(sn, settings);
            let _ = cfg.save();
        }
    }

    pub fn update_device_theme(
        &self,
        device_id: &str,
        mut theme: SchemeConfig,
        theme_path: Option<String>,
    ) {
        round_theme_coordinates(&mut theme);
        let map = self.lcd_workers.read();
        if let Some(worker) = map.get(device_id) {
            let mut st = worker.state.write();
            let old_bg = st
                .theme
                .background_video_file
                .clone()
                .or_else(|| st.theme.background_image.clone());
            let new_bg = theme
                .background_video_file
                .clone()
                .or_else(|| theme.background_image.clone());
            st.theme = Arc::new(theme);
            if let Some(p) = theme_path {
                st.settings.theme_path = Some(p);
                st.theme_unsaved = false;
                let sn = st.info.sn_code.clone();
                let s_clone = st.settings.clone();
                let mut cfg = self.config.write();
                cfg.devices.insert(sn, s_clone);
                let _ = cfg.save();
            } else {
                st.theme_unsaved = true;
            }
            if old_bg != new_bg {
                worker.theme_dirty.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Persist the current device `SchemeConfig` (with integer-rounded coordinates) to disk
    /// and bind it as `theme_path` in `config.json`.
    pub fn save_device_theme(&self, device_id: &str) -> Result<PathBuf, String> {
        let map = self.lcd_workers.read();
        let worker = map
            .get(device_id)
            .ok_or_else(|| "Không tìm thấy thiết bị đang chọn".to_string())?;

        let (sn_code, mut theme, mut settings) = {
            let st = worker.state.read();
            (st.info.sn_code.clone(), (*st.theme).clone(), st.settings.clone())
        };

        let themes_dir = AppConfig::themes_dir();
        let save_path = save_theme_json_to_dir(&sn_code, &mut theme, &themes_dir)
            .map_err(|e| format!("Không thể ghi file theme: {e}"))?;

        let save_path_str = save_path.to_string_lossy().into_owned();
        settings.theme_path = Some(save_path_str);

        {
            let mut st = worker.state.write();
            st.theme = Arc::new(theme);
            st.settings = settings.clone();
            st.theme_unsaved = false;
        }

        {
            let mut cfg = self.config.write();
            cfg.devices.insert(sn_code.clone(), settings);
            cfg.save()
                .map_err(|e| format!("Đã lưu file theme nhưng lỗi ghi config.json: {e}"))?;
        }

        log_info(format!(
            "Đã lưu component/theme cho thiết bị {} tại {}",
            sn_code,
            save_path.display()
        ));
        Ok(save_path)
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.coolmoon_hub.stop();
        self.led_manager.stop();
        if let Some(h) = self.scanner_thread.lock().take() {
            let _ = h.join();
        }
        if let Some(h) = self.aio_thread.lock().take() {
            let _ = h.join();
        }
        let mut workers = self.lcd_workers.write();
        for (_, mut w) in workers.drain() {
            w.stop.store(true, Ordering::SeqCst);
            if let Some(h) = w.handle.take() {
                let _ = h.join();
            }
        }
        let _ = (&self.telemetry, &self.power, &self.watchdog);
    }
}

impl Drop for DeviceManager {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn round_theme_coordinates(theme: &mut SchemeConfig) {
    for t in &mut theme.display_texts {
        t.left = t.left.round();
        t.top = t.top.round();
    }
    for img in &mut theme.display_images {
        img.left = img.left.round();
        img.top = img.top.round();
    }
}

pub fn save_theme_json_to_dir(
    sn_code: &str,
    theme: &mut SchemeConfig,
    themes_dir: &Path,
) -> std::io::Result<PathBuf> {
    round_theme_coordinates(theme);
    fs::create_dir_all(themes_dir)?;
    let safe_sn: String = sn_code
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = if safe_sn.is_empty() {
        "default_saved.json".to_string()
    } else {
        format!("{safe_sn}_saved.json")
    };
    let out_path = themes_dir.join(filename);
    let json = theme
        .to_json_pretty()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(&out_path, json)?;
    Ok(out_path)
}

#[allow(clippy::too_many_arguments)]
fn run_device_scanner(
    workers: Arc<RwLock<HashMap<String, ManagedLcdWorker>>>,
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    power: Arc<PowerMonitor>,
    watchdog: Arc<Watchdog>,
    scanner_hb: Arc<WorkerHeartbeat>,
    config: Arc<RwLock<AppConfig>>,
    conflicts: Arc<RwLock<Vec<String>>>,
    global_pause: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let ms9132_rt = Ms9132Runtime::start_default().ok();

    while !stop.load(Ordering::Relaxed) {
        {
            let _scan_guard = scanner_hb.enter_phase(WorkerPhase::ScanDevices);
            let current_conflicts = detect_conflicting_processes();
            *conflicts.write() = current_conflicts.clone();

            let legacy_lcd_running = current_conflicts
                .iter()
                .any(|c| c.eq_ignore_ascii_case("JONSBO-AIO.exe"));

            if !legacy_lcd_running {
                let serial_ports = scan_serial_ports();
                for port_info in serial_ports {
                    let id = format!("serial:{}", port_info.port_name);
                    let already_active = workers.read().contains_key(&id);
                    if !already_active {
                        match spawn_serial_worker(
                            id.clone(),
                            port_info.clone(),
                            Arc::clone(&telemetry),
                            Arc::clone(&power),
                            Arc::clone(&watchdog),
                            Arc::clone(&config),
                            Arc::clone(&global_pause),
                        ) {
                            Ok(worker) => {
                                workers.write().insert(id, worker);
                            }
                            Err(e) => {
                                log_warn(format!(
                                    "Không thể kết nối LCD trên {}: {}",
                                    port_info.port_name, e
                                ));
                            }
                        }
                    }
                }

                if let Some(ref rt) = ms9132_rt {
                    let (attached, detached) = rt.poll_events();
                    for dev in attached {
                        let id = format!("ms9132:{}", dev.handle);
                        if !workers.read().contains_key(&id) {
                            let worker = spawn_ms9132_worker(
                                id.clone(),
                                Arc::clone(rt),
                                dev.handle,
                                dev.sn_code,
                                dev.panel_width,
                                dev.panel_height,
                                Arc::clone(&telemetry),
                                Arc::clone(&power),
                                Arc::clone(&watchdog),
                                Arc::clone(&config),
                                Arc::clone(&global_pause),
                            );
                            workers.write().insert(id, worker);
                        }
                    }
                    for handle in detached {
                        let id = format!("ms9132:{handle}");
                        if let Some(mut w) = workers.write().remove(&id) {
                            log_info(format!("Ngắt kết nối thiết bị MS9132 handle={handle}"));
                            w.stop.store(true, Ordering::SeqCst);
                            if let Some(jh) = w.handle.take() {
                                let _ = jh.join();
                            }
                        }
                    }
                }
            }

            let mut map = workers.write();
            let dead_keys: Vec<String> = map
                .iter()
                .filter(|(_, w)| w.stop.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
                .collect();
            for k in dead_keys {
                if let Some(mut w) = map.remove(&k) {
                    if let Some(jh) = w.handle.take() {
                        let _ = jh.join();
                    }
                }
            }
        }

        for _ in 0..15 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    scanner_hb.mark_inactive();
}

#[allow(clippy::too_many_arguments)]
fn spawn_serial_worker(
    id: String,
    port_info: DiscoveredSerialPort,
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    power: Arc<PowerMonitor>,
    watchdog: Arc<Watchdog>,
    config: Arc<RwLock<AppConfig>>,
    global_pause: Arc<AtomicBool>,
) -> Result<ManagedLcdWorker, String> {
    let backend = DlsSerialBackend::connect(port_info.clone()).map_err(|e| e.to_string())?;
    let ident = backend.identity().clone();
    let (canvas_width, canvas_height) = if ident.orientation.swap_canvas {
        (ident.panel_height, ident.panel_width)
    } else {
        (ident.panel_width, ident.panel_height)
    };

    log_info(format!(
        "Kết nối LCD Serial {} | SN={} | Model={:?} | Canvas={}x{} | Panel={}x{} | Rot={}°",
        port_info.port_name,
        ident.sn_code,
        ident.device_model,
        canvas_width,
        canvas_height,
        ident.panel_width,
        ident.panel_height,
        ident.orientation.default_rotation_deg
    ));

    let info = DisplayDeviceInfo {
        id: id.clone(),
        port_or_handle: port_info.port_name,
        sn_code: ident.sn_code.clone(),
        model: ident.device_model,
        transport: TransportKind::SerialCdc,
        panel_width: ident.panel_width,
        panel_height: ident.panel_height,
        canvas_width,
        canvas_height,
        default_rotation_deg: ident.orientation.default_rotation_deg,
        can_switch_model: backend.can_switch_model(),
    };

    let encoder = JpegFrameEncoder::new();
    if let Some(path) = encoder.using_turbojpeg() {
        log_info(format!("Sử dụng TurboJPEG: {}", path.display()));
    } else {
        log_warn("Không tìm thấy turbojpeg.dll, dùng bộ nén JPEG thuần Rust");
    }

    let adapter = SerialBackendAdapter {
        inner: backend,
        encoder,
        jpeg_buf: Vec::with_capacity(96 * 1024),
    };

    let hb = watchdog.register(format!("lcd-{}", info.port_or_handle), 2000);
    Ok(spawn_render_loop(
        info,
        Box::new(adapter),
        telemetry,
        power,
        hb,
        config,
        global_pause,
    ))
}

#[allow(clippy::too_many_arguments)]
fn spawn_ms9132_worker(
    id: String,
    runtime: Arc<Ms9132Runtime>,
    handle: u32,
    sn_code: String,
    panel_width: u32,
    panel_height: u32,
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    power: Arc<PowerMonitor>,
    watchdog: Arc<Watchdog>,
    config: Arc<RwLock<AppConfig>>,
    global_pause: Arc<AtomicBool>,
) -> ManagedLcdWorker {
    let orient = compute_orientation_rule(&sn_code, TransportKind::Ms9132);
    let (canvas_width, canvas_height) = if orient.swap_canvas {
        (panel_height, panel_width)
    } else {
        (panel_width, panel_height)
    };

    log_info(format!(
        "Kết nối LCD MS9132 handle={handle} | SN={sn_code} | Canvas={canvas_width}x{canvas_height}"
    ));

    let info = DisplayDeviceInfo {
        id,
        port_or_handle: format!("MS9132#{handle}"),
        sn_code,
        model: get_device_name_by_size(panel_width, panel_height),
        transport: TransportKind::Ms9132,
        panel_width,
        panel_height,
        canvas_width,
        canvas_height,
        default_rotation_deg: orient.default_rotation_deg,
        can_switch_model: false,
    };

    let adapter = Ms9132BackendAdapter {
        runtime,
        handle,
        connected: true,
    };

    let hb = watchdog.register(format!("lcd-{}", info.port_or_handle), 2000);
    spawn_render_loop(
        info,
        Box::new(adapter),
        telemetry,
        power,
        hb,
        config,
        global_pause,
    )
}

fn spawn_render_loop(
    info: DisplayDeviceInfo,
    mut backend: Box<dyn DisplayBackend>,
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    power: Arc<PowerMonitor>,
    hb: Arc<WorkerHeartbeat>,
    config: Arc<RwLock<AppConfig>>,
    global_pause: Arc<AtomicBool>,
) -> ManagedLcdWorker {
    let settings = {
        let mut cfg = config.write();
        cfg.get_or_default_device(&info.sn_code)
    };

    let mut theme = load_initial_theme(&info, &settings);
    if theme.width.is_none() || theme.height.is_none() {
        theme.width = Some(info.canvas_width as f64);
        theme.height = Some(info.canvas_height as f64);
    }

    let state = Arc::new(RwLock::new(DeviceLiveStatus {
        info: info.clone(),
        connected: true,
        actual_fps: 0.0,
        kbps: 0.0,
        last_error: None,
        settings,
        theme: Arc::new(theme),
        theme_unsaved: false,
    }));

    let preview = Arc::new(RwLock::new(None));
    let preview_seq = Arc::new(AtomicU64::new(0));
    let preview_wanted = Arc::new(AtomicBool::new(false));
    let theme_dirty = Arc::new(AtomicBool::new(true));
    let brightness_dirty = Arc::new(AtomicBool::new(true));
    let stop = Arc::new(AtomicBool::new(false));

    let st_bg = Arc::clone(&state);
    let prev_bg = Arc::clone(&preview);
    let prev_seq_bg = Arc::clone(&preview_seq);
    let prev_want_bg = Arc::clone(&preview_wanted);
    let tdirty_bg = Arc::clone(&theme_dirty);
    let bdirty_bg = Arc::clone(&brightness_dirty);
    let stop_bg = Arc::clone(&stop);

    let handle = thread::Builder::new()
        .name(format!("lcd-{}", info.port_or_handle))
        .spawn(move || {
            let mut compositor = FrameCompositor::new();
            let mut media_src: Option<MediaSource> = None;
            let mut decode_scratch = Vec::new();
            let mut screen_was_on = true;
            let mut last_reconnect = Instant::now() - Duration::from_secs(10);

            let mut stat_window = Instant::now();
            let mut frames_in_window = 0u32;
            let mut bytes_in_window = 0usize;
            let mut zero_fps_logged = false;
            let mut decode_err_streak = 0u32;
            let mut frame_counter = 0u64;

            while !stop_bg.load(Ordering::Relaxed) {
                let (settings_snap, theme_snap, canvas_w, canvas_h, def_rot, port_label) = {
                    let r = st_bg.read();
                    (
                        r.settings.clone(),
                        Arc::clone(&r.theme),
                        r.info.canvas_width,
                        r.info.canvas_height,
                        r.info.default_rotation_deg,
                        r.info.port_or_handle.clone(),
                    )
                };

                let pause_on_sleep = config.read().pause_on_display_off;
                let power_ok = !pause_on_sleep || power.should_screen_be_on();

                if !power_ok {
                    hb.set_phase(WorkerPhase::PowerPaused);
                    if screen_was_on {
                        log_info(format!("Màn hình chính tắt / Sleep -> tạm tắt LCD {port_label}"));
                        let _ = backend.set_power(false, settings_snap.brightness);
                        screen_was_on = false;
                    }
                    thread::sleep(Duration::from_millis(250));
                    continue;
                } else if !screen_was_on {
                    hb.set_phase(WorkerPhase::Idle);
                    log_info(format!("Màn hình chính bật lại -> khôi phục LCD {port_label}"));
                    let _ = backend.set_power(true, settings_snap.brightness);
                    screen_was_on = true;
                }

                if global_pause.load(Ordering::Relaxed) || settings_snap.paused {
                    hb.set_phase(WorkerPhase::Idle);
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }

                if !backend.is_connected() {
                    st_bg.write().connected = false;
                    if last_reconnect.elapsed() >= Duration::from_secs(2) {
                        last_reconnect = Instant::now();
                        let _g = hb.enter_phase(WorkerPhase::SerialReconnect);
                        match backend.reconnect() {
                            Ok(()) => {
                                log_info(format!("Đã kết nối lại LCD {port_label} thành công"));
                                let mut w = st_bg.write();
                                w.connected = true;
                                w.last_error = None;
                                bdirty_bg.store(true, Ordering::SeqCst);
                                zero_fps_logged = false;
                            }
                            Err(e) => {
                                log_warn(format!("Thử kết nối lại {port_label} thất bại: {e}"));
                                st_bg.write().last_error = Some(e);
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }

                if bdirty_bg.swap(false, Ordering::SeqCst) {
                    if let Err(e) = backend.set_brightness(settings_snap.brightness) {
                        log_warn(format!("Lỗi đặt độ sáng {port_label}: {e}"));
                        st_bg.write().last_error = Some(e);
                    }
                }

                if tdirty_bg.swap(false, Ordering::SeqCst) {
                    media_src = open_theme_media(&theme_snap);
                    decode_err_streak = 0;
                }

                let tick_start = Instant::now();
                frame_counter = frame_counter.wrapping_add(1);
                let mut direct_composited = false;
                let bg_dims = if let Some(ref mut src) = media_src {
                    let can_direct = src.native_dimensions() == Some((canvas_w, canvas_h))
                        && theme_snap.crop_area.width <= 0
                        && theme_snap.crop_area.height <= 0;
                    let _g = hb.enter_phase(WorkerPhase::MediaDecode);
                    let res = if can_direct {
                        src.next_frame(compositor.canvas_buf_mut())
                    } else {
                        src.next_frame(&mut decode_scratch)
                    };
                    match res {
                        Ok((mw, mh)) => {
                            decode_err_streak = 0;
                            if can_direct && mw == canvas_w && mh == canvas_h {
                                direct_composited = true;
                                None
                            } else {
                                if can_direct {
                                    // Safety fallback if decoded dimensions differed from metadata
                                    decode_scratch.clear();
                                    decode_scratch.extend_from_slice(compositor.canvas_slice());
                                }
                                Some((mw, mh))
                            }
                        }
                        Err(e) => {
                            decode_err_streak += 1;
                            if decode_err_streak == 1 || decode_err_streak % 24 == 0 {
                                log_error(format!(
                                    "Lỗi giải mã frame nền trên {port_label} (lần {decode_err_streak}): {e}"
                                ));
                            }
                            if decode_err_streak >= 10 {
                                log_warn(format!("Khởi tạo lại bộ giải mã media trên {port_label}"));
                                media_src = open_theme_media(&theme_snap);
                                decode_err_streak = 0;
                            }
                            None
                        }
                    }
                } else {
                    None
                };

                let tel = telemetry.read().clone();
                {
                    let _g = hb.enter_phase(WorkerPhase::Composite);
                    if direct_composited {
                        compositor.render_overlays_on_canvas(
                            &theme_snap,
                            canvas_w,
                            canvas_h,
                            &tel,
                            settings_snap.brightness,
                        );
                    } else {
                        let bg_frame = bg_dims.map(|(mw, mh)| (decode_scratch.as_slice(), mw, mh));
                        compositor.render_canvas(
                            bg_frame,
                            &theme_snap,
                            canvas_w,
                            canvas_h,
                            &tel,
                            settings_snap.brightness,
                        );
                    }
                }

                if prev_want_bg.load(Ordering::Relaxed)
                    && (prev_seq_bg.load(Ordering::Relaxed) == 0
                        || settings_snap.fps < 20
                        || frame_counter % 2 == 0)
                {
                    let (pw, ph, rgba) =
                        build_preview_rgba(compositor.canvas_slice(), canvas_w, canvas_h);
                    *prev_bg.write() = Some(PreviewImage {
                        width: pw,
                        height: ph,
                        rgba,
                    });
                    prev_seq_bg.fetch_add(1, Ordering::Release);
                }

                let rot = settings_snap.rotation_override.unwrap_or(def_rot);
                let (panel_bgra, pw, ph) = {
                    let _g = hb.enter_phase(WorkerPhase::Rotate);
                    compositor.rotate_canvas_to_panel(canvas_w, canvas_h, rot)
                };

                match backend.send_panel_bgra_with_hb(
                    panel_bgra,
                    pw,
                    ph,
                    settings_snap.jpeg_quality,
                    Some(&hb),
                ) {
                    Ok(sent_bytes) => {
                        frames_in_window += 1;
                        bytes_in_window += sent_bytes;
                        let mut w = st_bg.write();
                        w.connected = true;
                        w.last_error = None;
                    }
                    Err(e) => {
                        let mut w = st_bg.write();
                        w.connected = backend.is_connected();
                        w.last_error = Some(e);
                    }
                }

                let elapsed_stat = stat_window.elapsed();
                if elapsed_stat >= Duration::from_secs(1) {
                    let secs = elapsed_stat.as_secs_f32();
                    let fps_val = frames_in_window as f32 / secs;
                    if frames_in_window == 0 && !zero_fps_logged {
                        zero_fps_logged = true;
                        log_warn(format!(
                            "Tốc độ đẩy frame trên {port_label} giảm xuống 0 FPS (connected={})",
                            backend.is_connected()
                        ));
                    } else if frames_in_window > 0 && zero_fps_logged {
                        zero_fps_logged = false;
                        log_info(format!("LCD {port_label} phục hồi truyền {:.1} FPS", fps_val));
                    }
                    let mut w = st_bg.write();
                    w.actual_fps = fps_val;
                    w.kbps = (bytes_in_window as f32 / 1024.0) / secs;
                    frames_in_window = 0;
                    bytes_in_window = 0;
                    stat_window = Instant::now();
                }

                let fps = settings_snap.fps.clamp(1, 60);
                let frame_budget = Duration::from_secs_f64(1.0 / fps as f64);
                let spent = tick_start.elapsed();
                if spent < frame_budget {
                    thread::sleep(frame_budget - spent);
                }
            }
            hb.mark_inactive();
        })
        .expect("failed to spawn lcd worker");

    ManagedLcdWorker {
        state,
        preview,
        preview_seq,
        preview_wanted,
        theme_dirty,
        brightness_dirty,
        stop,
        handle: Some(handle),
    }
}

fn build_preview_rgba(canvas_bgra: &[u8], w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let expected = (w as usize) * (h as usize) * 4;
    if canvas_bgra.len() < expected || w == 0 || h == 0 {
        return (0, 0, Vec::new());
    }
    if w > 960 && h >= 2 {
        let pw = w / 2;
        let ph = h / 2;
        let mut rgba = Vec::with_capacity((pw as usize) * (ph as usize) * 4);
        let src_row_bytes = (w as usize) * 4;
        for py in 0..ph as usize {
            let row = (py * 2) * src_row_bytes;
            for px in 0..pw as usize {
                let s = row + (px * 2) * 4;
                rgba.push(canvas_bgra[s + 2]);
                rgba.push(canvas_bgra[s + 1]);
                rgba.push(canvas_bgra[s]);
                rgba.push(255);
            }
        }
        (pw, ph, rgba)
    } else {
        let mut rgba = Vec::with_capacity(expected);
        for px in canvas_bgra[..expected].chunks_exact(4) {
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(255);
        }
        (w, h, rgba)
    }
}

fn open_theme_media(theme: &SchemeConfig) -> Option<MediaSource> {
    if let Some(ref v) = theme.background_video_file {
        let p = Path::new(v);
        if p.is_file() {
            match MediaSource::open(p) {
                Ok(src) => return Some(src),
                Err(e) => log_error(format!("Không mở được video nền '{}': {e}", p.display())),
            }
        }
    }
    if let Some(ref i) = theme.background_image {
        let p = Path::new(i);
        if p.is_file() {
            match MediaSource::open(p) {
                Ok(src) => return Some(src),
                Err(e) => log_error(format!("Không mở được ảnh nền '{}': {e}", p.display())),
            }
        }
    }
    None
}

fn load_initial_theme(info: &DisplayDeviceInfo, settings: &DeviceSettings) -> SchemeConfig {
    if let Some(ref p) = settings.theme_path {
        match load_theme(Path::new(p), &AppConfig::themes_dir()) {
            Ok(loaded) => return loaded.config,
            Err(e) => log_warn(format!("Không nạp được theme đã lưu '{}': {e}", p)),
        }
    }

    let sample_mp4 = find_sample_video_for_device(info);
    let mut cfg = SchemeConfig::default();
    cfg.name = format!("Default {}", info.model.display_label());
    cfg.width = Some(info.canvas_width as f64);
    cfg.height = Some(info.canvas_height as f64);
    cfg.background_video_file = sample_mp4.map(|p| p.to_string_lossy().into_owned());
    cfg.display_texts.push(crate::theme::DisplayTextInfo {
        left: 60.0,
        top: 60.0,
        text_type: "CPUTemp".to_string(),
        text: "CPU: ".to_string(),
        font_size: 42.0,
        bold: true,
        color: "White".to_string(),
        ..Default::default()
    });
    cfg.display_texts.push(crate::theme::DisplayTextInfo {
        left: 60.0,
        top: 120.0,
        text_type: "GPUTemp".to_string(),
        text: "GPU: ".to_string(),
        font_size: 42.0,
        bold: true,
        color: "Cyan".to_string(),
        ..Default::default()
    });
    cfg
}

fn find_sample_video_for_device(_info: &DisplayDeviceInfo) -> Option<PathBuf> {
    None
}

fn run_aio_hid_worker(
    telemetry: Arc<RwLock<TelemetrySnapshot>>,
    config: Arc<RwLock<AppConfig>>,
    status: Arc<RwLock<AioLiveStatus>>,
    conflicts: Arc<RwLock<Vec<String>>>,
    hb: Arc<WorkerHeartbeat>,
    stop: Arc<AtomicBool>,
) {
    let mut driver = AioHidDriver::new();
    let mut last_attempt = Instant::now() - Duration::from_secs(5);
    let mut was_connected = false;

    while !stop.load(Ordering::Relaxed) {
        let (aio_cfg, shared_poll_ms): (AioCoolerConfig, u64) = {
            let r = config.read();
            (r.aio_cooler.clone(), r.telemetry.poll_interval_ms)
        };
        let legacy_aio_running = conflicts
            .read()
            .iter()
            .any(|c| c.eq_ignore_ascii_case("JONSBO PC Monitor.exe"));

        if !aio_cfg.enabled || legacy_aio_running {
            if driver.is_connected() {
                driver.disconnect();
                if was_connected {
                    log_info("Ngắt kết nối Block Tản AIO HID (bị tắt hoặc xung đột JONSBO PC Monitor)");
                    was_connected = false;
                }
            }
            {
                let mut w = status.write();
                w.connected = false;
                w.last_error = if legacy_aio_running {
                    Some("Đang phát hiện JONSBO PC Monitor.exe chạy nền".to_string())
                } else {
                    None
                };
            }
            thread::sleep(Duration::from_millis(500));
            continue;
        }

        if !driver.is_connected() && last_attempt.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        last_attempt = Instant::now();

        let snap = telemetry.read().clone();
        let send_res = {
            let phase = if driver.is_connected() {
                WorkerPhase::HidWrite
            } else {
                WorkerPhase::HidConnect
            };
            let _g = hb.enter_phase(phase);
            driver.send_metrics(&snap, &aio_cfg)
        };

        match send_res {
            Ok(()) => {
                if !was_connected {
                    was_connected = true;
                    log_info(format!("Kết nối Block Tản AIO HID: {}", driver.device_path()));
                }
                let mut w = status.write();
                w.connected = true;
                w.device_path = driver.device_path().to_string();
                w.last_error = None;
                w.packets_sent += 1;
            }
            Err(e) => {
                if was_connected {
                    was_connected = false;
                    log_warn(format!("Mất kết nối Block Tản AIO HID: {e}"));
                }
                let mut w = status.write();
                w.connected = false;
                w.last_error = Some(e.to_string());
            }
        }

        // Use shared telemetry sampling interval for unified AIO + LCD updates
        let wait_ms = shared_poll_ms.clamp(250, 5000);
        let steps = (wait_ms / 50).max(1);
        for _ in 0..steps {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    hb.mark_inactive();
}

#[derive(Debug, Serialize)]
pub struct DiagnosticReport {
    pub cpuid_dll: Option<String>,
    pub turbojpeg_dll: Option<String>,
    pub ms9132_dll: Option<String>,
    pub pawnio_dll: Option<String>,
    pub lpcio_bin: Option<String>,
    pub smbus_piix4_bin: Option<String>,
    pub conflicting_processes: Vec<String>,
    pub fan_conflicts: Vec<String>,
    pub rgb_conflicts: Vec<String>,
    pub serial_cdc_ports: Vec<String>,
    pub aio_hid_present: Option<String>,
    pub coolmoon_hub_present: bool,
}

/// Non-destructive read-only diagnostic probe (safe to run even if legacy Jonsbo apps are open).
pub fn run_diagnostics() -> DiagnosticReport {
    let serial_cdc_ports = scan_serial_ports()
        .into_iter()
        .map(|p| format!("{} (VID_{:04X}&PID_{:04X})", p.port_name, p.vid, p.pid))
        .collect();

    DiagnosticReport {
        cpuid_dll: CpuIdSdk::find_dll().map(|p| p.display().to_string()),
        turbojpeg_dll: JpegFrameEncoder::find_dll().map(|p| p.display().to_string()),
        ms9132_dll: Ms9132Runtime::find_dll().map(|p| p.display().to_string()),
        pawnio_dll: find_pawnio_dll().map(|p| p.display().to_string()),
        lpcio_bin: find_lpcio_bin().map(|p| p.display().to_string()),
        smbus_piix4_bin: find_pawnio_module("SmbusPIIX4.bin").map(|p| p.display().to_string()),
        conflicting_processes: detect_conflicting_processes(),
        fan_conflicts: detect_fan_conflicts(),
        rgb_conflicts: detect_rgb_conflicts(),
        serial_cdc_ports,
        aio_hid_present: AioHidDriver::is_present_on_bus(),
        coolmoon_hub_present: is_coolmoon_hub_present(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::DisplayTextInfo;

    #[test]
    fn diagnostics_probe_discovers_dlls_and_hardware_safely() {
        let report = run_diagnostics();
        let json = serde_json::to_string_pretty(&report).unwrap();
        println!("DIAGNOSTICS:\n{json}");
        assert!(report.cpuid_dll.is_some(), "expected cpuidsdk.dll to be discovered");
        assert!(
            report.ms9132_dll.is_some(),
            "expected MSDISPLAYSDKWRRAPER.dll to be discovered"
        );
    }

    #[test]
    fn save_theme_rounds_xy_and_persists_json() {
        let tmp = std::env::temp_dir().join("jonsbo_rs_save_theme_test");
        let _ = fs::remove_dir_all(&tmp);
        let mut cfg = SchemeConfig::default();
        cfg.display_texts.push(DisplayTextInfo {
            left: 123.6,
            top: 45.2,
            ..Default::default()
        });

        let saved_path = save_theme_json_to_dir("VMAXB160462*1920S", &mut cfg, &tmp).unwrap();
        assert!(saved_path.is_file());
        assert_eq!(cfg.display_texts[0].left, 124.0);
        assert_eq!(cfg.display_texts[0].top, 45.0);

        let raw = fs::read_to_string(&saved_path).unwrap();
        let reloaded = SchemeConfig::from_json_str(&raw).unwrap();
        assert_eq!(reloaded.display_texts[0].left, 124.0);
        assert_eq!(reloaded.display_texts[0].top, 45.0);

        let _ = fs::remove_dir_all(&tmp);
    }
}
