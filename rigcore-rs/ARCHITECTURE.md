# Kiến trúc hệ thống & Bản đồ mã nguồn — RigCore (Rust)

Tài liệu mô tả cách thức hoạt động nội bộ, kiến trúc đa luồng, giao thức phần cứng và cấu trúc mã nguồn của **RigCore** (`RigCore.exe`, Rust workspace `1.0.0`, edition `2021`).

---

## 1. Tổng quan & Mục tiêu kiến trúc

**RigCore** là ứng dụng hợp nhất viết lại bằng Rust (clean-room rewrite) nhằm thay thế đồng thời các phần mềm gốc nặng tài nguyên (`JONSBO-AIO` / `JONSBO PC Monitor` ~500 MB RAM và `FanControl`) trên Windows x64:

1. **Một tiến trình duy nhất (`RigCore.exe`)** đảm nhiệm cả **4 nhóm phần cứng**:
   - Màn hình LCD USB Serial CDC (`DLSDevice` / `VID_33C3`: DS916, DS339, Skyline 11.2", 3.95", v.v.).
   - Màn hình LCD MacroSilicon MS9132 (`VID_345F:9132` qua `MSDISPLAYSDKWRRAPER.dll`).
   - Block tản nhiệt nước AIO HID (`VID_5131:2007`, gói Output Report 64-byte).
   - Bộ điều khiển quạt PWM bo mạch chủ SuperIO **Nuvoton** (`NCT6779D`, `NCT6791D..NCT6799D`) và **ITE** (`IT86xxE`/`IT87xxF`) thông qua driver hạt nhân đã ký số **PawnIO** (`PawnIOLib.dll` + `LpcIO.bin`), hỗ trợ **Auto Calibrate** và hệ thống **Profile Quạt** (`fan_profiles/`).
2. **Không tranh chấp bus phần cứng**: Dùng chung một nguồn cảm biến duy nhất (`cpuidsdk.dll`) và chạy **tuần tự** với `FanRuntime` trên cùng một luồng `telemetry-hub` — tuyệt đối không khởi chạy vòng poll LibreHardwareMonitor gây đụng độ bus LPC/EC.
3. **An toàn phần cứng & Tự phục hồi**:
   - Đọc và lưu thanh ghi BIOS gốc (`mode` & `cmd`) trước khi ghi Manual PWM.
   - Tự động trả về **BIOS Auto** khi tắt tính năng, thoát ứng dụng, `Drop`, phát hiện `FanControl.exe` đang chạy, mất dữ liệu CPUID quá 5 giây, hoặc thậm chí khi xảy ra panic (`panic = "unwind"`).
4. **Siêu nhẹ khi chạy nền (0% UI CPU trong System Tray)**:
   - Giao diện `eframe`/`egui` chạy theo cơ chế **mở theo nhu cầu (`run_and_return: true`)**. Khi đóng hoặc thu gọn xuống System Tray, cửa sổ OpenGL bị hủy hoàn toàn và luồng chính ngủ thụ động trên `GetMessageW`, tiêu tốn 0% CPU cho UI trong khi các luồng nền (LCD, AIO, Fan) vẫn hoạt động bình thường.

---

## 2. Cấu trúc thư mục & Bản đồ mã nguồn (Source Code Structure)

### 2.1. Cây thư mục dự án (`rigcore-rs/`)

```text
rigcore-rs/
├── Cargo.toml                                # Workspace root (version 1.0.0, release lto="thin", panic="unwind")
├── ARCHITECTURE.md                           # Tài liệu kiến trúc & bảo trì (file này)
├── dist/                                     # Thư mục portable & installer staging sẵn sàng phân phối
│   ├── RigCore/
│   │   ├── RigCore.exe                       # Binary chính (đã nhúng manifest requireAdministrator)
│   │   └── dll/                              # Runtime DLL/modules cho bản cài đặt & installer
│   └── dll/
│       ├── cpuidsdk.dll                      # CPUID SDK đọc cảm biến PC (nhiệt độ, tải, xung, nguồn, quạt)
│       ├── LpcIO.bin                         # Bytecode module đã ký số cho PawnIO truy cập cổng SuperIO/ISA
│       ├── SmbusPIIX4.bin                    # Bytecode module đã ký số cho PawnIO truy cập SMBus
│       ├── MSDISPLAYSDKWRRAPER.dll           # Wrapper C cho màn hình MacroSilicon MS9132
│       └── turbojpeg.dll                     # libjpeg-turbo SIMD nén khung hình BGRA -> Baseline JPEG
└── crates/
    ├── rigcore-core/                         # Thư viện lõi: phần cứng, telemetry, render, theme, hệ thống
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs                        # Re-export 6 module công khai: device, fan, render, system, telemetry, theme
    │       ├── telemetry/
    │       │   ├── mod.rs                    # TelemetryHub, TelemetrySnapshot, format_key, phân loại sensor & gọi FanRuntime
    │       │   ├── cpuid.rs                  # FFI cpuidsdk.dll (QueryInterface IDs, SysFreeString BSTR, SensorClass)
    │       │   └── system.rs                 # SystemMetricsReader (băng thông mạng IP Helper, âm lượng Audio COM, dung lượng ổ)
    │       ├── fan/
    │       │   ├── mod.rs                    # FanRuntime, FanControlHandle, FanLiveStatus, FanError, failsafe >5s & kiểm tra profile
    │       │   ├── superio.rs                # Trait SuperIoFanController, detect_superio_controller, DiscoveredFanSensor
    │       │   ├── pawnio.rs                 # FFI PawnIOLib.dll + LpcIO.bin IOCTLs & IsaBusMutex liên tiến trình
    │       │   ├── nct6799d.rs               # Trait LpcIoTransport, NuvotonChip (NCT6779D..NCT6799D), Nct6799dDriver<T>, 13-bit/16-bit RPM
    │       │   ├── ite.rs                    # IteChip (IT86xxE/IT87xxF), IteDriver<T>, giải mã RPM 16-bit EC & mock tests
    │       │   ├── calibrate.rs              # FanCalibrationEngine (state machine 250ms phi-blocking, Quick 100%↔20%, Deep 100%→0%, ≥85°C abort)
    │       │   ├── profile.rs                # FanProfileFile (schema v1), fan_profiles/, import không ghi đè, validate phần cứng
    │       │   └── curve.rs                  # FanControlConfig, FanCurveEngine (Graph, Hysteresis, Mix, Slew) & import userConfig.json
    │       ├── device/
    │       │   ├── mod.rs                    # DisplayNameEnum, TransportKind, OrientationRule, compute_orientation_rule
    │       │   ├── dls_serial.rs             # DlsSerialBackend (COM port VID_33C3, SNID F0 A5 5A 0F, brightness, raw JPEG)
    │       │   ├── aio_hid.rs                # AioHidDriver (VID_5131:2007, build_64_byte_report_at)
    │       │   ├── ms9132.rs                 # Ms9132Runtime FFI (MSDISPLAYSDKWRRAPER.dll, xác thực XDATA)
    │       │   ├── turbojpeg.rs              # JpegFrameEncoder (zero-copy TJPF_BGRX, TJFLAG_NOREALLOC, fallback jpeg-encoder)
    │       │   └── manager.rs                # DeviceManager (device-scanner, lcd-*, aio-cooler-hid, preview, save theme, diag)
    │       ├── render/
    │       │   ├── mod.rs                    # Re-export compositor và video_mf
    │       │   ├── video_mf.rs               # MediaSource (Ảnh tĩnh, GIF, MfVideoDecoder NV12->BGRA fast path + COM Drop)
    │       │   └── compositor.rs             # FrameCompositor (1:1 canvas_buf_mut, TextBitmapCache, 32x32 tiled rotate, benchmark)
    │       ├── theme/
    │       │   ├── mod.rs                    # Re-export schema và vmax_archive
    │       │   ├── schema.rs                 # SchemeConfig, DisplayTextInfo, DisplayImageInfo, TouchPoint, CropRect (BOM-safe)
    │       │   └── vmax_archive.rs           # load_theme, import_vmax, export_vmax (ZipCrypto mật khẩu "vmax2025")
    │       └── system/
    │           ├── mod.rs                    # Re-export 6 module hệ thống
    │           ├── config.rs                 # AppConfig, fan_profiles_dir(), load_with_fan_profile(), config.json
    │           ├── conflict.rs               # detect_conflicting_processes (Jonsbo gốc) & detect_fan_conflicts (FanControl)
    │           ├── power.rs                  # PowerMonitor (cửa sổ Win32 ẩn lắng nghe WM_POWERBROADCAST display off/sleep/resume)
    │           ├── autostart.rs              # Task Scheduler "RigCore" (ONLOGON, /RL HIGHEST, --minimized) + cleanup legacy "JonsboUnifiedRS"
    │           ├── logger.rs                 # Rotating logger (2 MB x 3 file), ring buffer 200 dòng, install_panic_hook
    │           └── watchdog.rs               # Watchdog & lock-free WorkerHeartbeat / WorkerPhase giám sát kẹt luồng
    └── rigcore-gui/                          # Ứng dụng Win32 Desktop GUI + Tray Daemon
        ├── Cargo.toml
        ├── build.rs                          # Biên dịch resource app.manifest qua winresource
        ├── app.manifest                      # requireAdministrator + PerMonitorV2 DPI awareness
        └── src/
            ├── main.rs                       # Single-instance mutex, --diag/--minimized, load_with_fan_profile, Tray Loop & eframe
            └── ui.rs                         # RigCoreApp (4 tab egui, Profile Quạt, Auto Calibrate, Overlay Editor, Curve Plot)
```

### 2.2. Vai trò các thành phần chính trong `rigcore-gui`

| Thành phần | Trách nhiệm cốt lõi |
| :--- | :--- |
| [main.rs](crates/rigcore-gui/src/main.rs) | Kiểm tra tham số `--diag` (in JSON chẩn đoán không xâm lấn) và `--minimized`; nạp cấu hình & profile quạt lúc khởi động qua `AppConfig::load_with_fan_profile()` và truyền lỗi khởi động (nếu có) vào `TelemetryHub::start_with_profile_error()`; khóa đơn thực thể `Global\RigCore_SingleInstance`; khởi tạo `PowerMonitor`, `Watchdog`, `TelemetryHub`, `DeviceManager`; tạo biểu tượng System Tray (`tray-icon`) với 3 lệnh (`Mở giao diện`, `Tạm dừng / Tiếp tục LCD`, `Thoát`) và vòng lặp `GetMessageW` <-> `eframe::run_native` (`run_and_return: true`). |
| [ui.rs](crates/rigcore-gui/src/ui.rs) | Render 4 tab (`ActiveTab`): `LcdScreens` (chọn màn hình, preview, trình chỉnh sửa kéo-thả component `💾 Lưu component`, nhập/xuất `.vmax`), `AioCooler` (cấu hình Block AIO HID), `FanControl` (quản lý Profile `fan_profiles/`, khung cảnh báo lỗi profile & phục hồi an toàn, scan động SuperIO Nuvoton/ITE, Auto Calibrate nhanh & chi tiết với thanh tiến trình `150ms` repaint, bảng kênh động + ghép cảm biến RPM + đồ thị `egui::Painter`, danh sách cảm biến SuperIO + CPUID), `SensorsAndSettings` (chọn lớp cảm biến CPUID, autostart, log real-time). Tự động điều chỉnh tần số vẽ lại (`80ms` ở tab LCD, `150ms` khi đang Calibrate quạt, `400ms` ở các trạng thái khác). |

---

## 3. Kiến trúc luồng & Vòng đời ứng dụng (Threading & Lifecycle)

### 3.1. Sơ đồ tổng thể các luồng vận hành

```mermaid
flowchart TD
    Main["Main Thread - Win32 GetMessageW Tray Daemon"] -->|"WM_APP_TRAY_WAKE"| Eframe["eframe::run_native (run_and_return: true) - 4 Tab UI"]
    Eframe -->|"Dong cua so -> Huy OpenGL UI"| Main
    Main -->|"Khoi tao & dung an toan"| TelHub["Luồng telemetry-hub"]
    Main -->|"Khoi tao & dung an toan"| DevMgr["DeviceManager"]
    Main --> PwrMon["Luồng power-monitor (WM_POWERBROADCAST)"]
    Main --> Wd["Luồng watchdog-monitor (500ms check)"]

    TelHub -->|"1. Poll tuan tu"| Cpuid["CpuIdSdk (cpuidsdk.dll)"]
    TelHub -->|"2. Tuy chon"| SysMet["SystemMetricsReader (Win32)"]
    TelHub -->|"3. Ngay sau CPUID"| FanRt["FanRuntime (PawnIO + SuperIO Nuvoton/ITE + Auto Calibrate)"]

    DevMgr --> Scanner["Luồng device-scanner (1.5s poll + hotplug)"]
    DevMgr --> AioWorker["Luồng aio-cooler-hid (HID 64-byte)"]
    Scanner -->|"Sinh/Huy theo thiet bi"| LcdWorker["Luồng lcd-{port_or_handle}"]

    LcdWorker -->|"Doc TelemetrySnapshot"| TelHub
    LcdWorker -->|"Kiem tra should_screen_be_on()"| PwrMon
    Wd -->|"Doc atomic WorkerHeartbeat"| TelHub
    Wd -->|"Doc atomic WorkerHeartbeat"| LcdWorker
    Wd -->|"Doc atomic WorkerHeartbeat"| AioWorker
```

### 3.2. Cơ chế System Tray Daemon & Triệt tiêu CPU khi ẩn (sửa ở v0.3.2)

- **Vấn đề trước v0.3.2**: Sử dụng `egui::ViewportCommand::Visible(false)` giữ cửa sổ `eframe 0.31` sống ở trạng thái ẩn (`SW_HIDE`). Khi có sự kiện mất tiêu điểm hoặc repaint, `eframe`/`winit` đặt `ControlFlow::Poll`; Windows không gửi `WM_PAINT` cho cửa sổ ẩn nên Thread 0 quay vòng 100% một nhân CPU (~8–10% tổng CPU) và đồng thời làm đơ tương tác menu Tray.
- **Giải pháp chuẩn v0.3.2** ([main.rs](crates/rigcore-gui/src/main.rs)):
  1. `TelemetryHub::stop(&self)` và `DeviceManager::stop(&self)` nhận `&self` (dùng `parking_lot::Mutex<Option<JoinHandle<()>>>`), nên `main()` giữ `Arc<TelemetryHub>` và `Arc<DeviceManager>` độc lập với vòng đời UI.
  2. `eframe::run_native` chạy với `NativeOptions { run_and_return: true, .. }`. Khi người dùng nhấn nút `X` hoặc "Thu gọn xuống Tray", cửa sổ OpenGL bị đóng và **hủy hoàn toàn** (gọi `device_manager.set_all_previews_wanted(false)`, reset `hwnd_raw = 0` và `egui_ctx = None`).
  3. Luồng chính quay về ngủ hoàn toàn trong `GetMessageW` (0% UI CPU).
  4. Khi click chuột trái vào Tray Icon hoặc chọn `"Mở giao diện"`, `TrayIconEvent` / `MenuEvent` gọi `request_show_window()`, bật `show_requested = true` và bắn `PostThreadMessageW(main_thread_id, WM_APP_TRAY_WAKE, ...)` để mở lại `eframe::run_native`.
  5. Chọn `"Tạm dừng / Tiếp tục LCD"` đảo trực tiếp cờ `AtomicBool` `global_pause` ngay trên luồng chính mà không cần mở cửa sổ.

---

## 4. Chi tiết kỹ thuật từng phân hệ (Subsystem Deep-Dive)

### 4.1. Telemetry (`cpuidsdk.dll` & Win32 System Metrics)

Triển khai tại [cpuid.rs](crates/rigcore-core/src/telemetry/cpuid.rs), [system.rs](crates/rigcore-core/src/telemetry/system.rs), [mod.rs](crates/rigcore-core/src/telemetry/mod.rs):

- **Khởi tạo & FFI**:
  - `CpuIdSdk::open_default()` tìm `cpuidsdk.dll` theo thứ tự: cạnh `exe\dll\`, `exe\`, thư mục hiện tại, `dist\dll\`, `%LOCALAPPDATA%\RigCore\dll\`, hoặc bản cài đặt cũ `%LOCALAPPDATA%\JONSBO-AIO\bin\Release\`.
  - Gọi hàm export `QueryInterface(u32)` với 15 hằng số ID cố định (ví dụ `PTR_CREATE_INSTANCE = 1418504473`, `PTR_INIT2 = 1961421265`, `PTR_REFRESH_INFORMATION = 2113600501`, `PTR_GET_SENSOR_INFOS = 3371930103`, v.v.) và flag `CONFIG_FLAG_ALL = 0x7FFF_FFFF`.
- **Quản lý bộ nhớ BSTR**:
  - Các hàm `GetDeviceName`, `GetSensorInfos`, `GetSensorExtendedInfos` của `cpuidsdk.dll` trả về chuỗi **ANSI `BSTR`** (không phải UTF-16 thuần). Rust đọc chuỗi qua `CStr::from_ptr(...)` rồi bắt buộc giải phóng qua `oleaut32!SysFreeString` để tránh rò rỉ bộ nhớ mỗi giây.
- **Chiến lược Temperature-first selective polling** ([config.rs](crates/rigcore-core/src/system/config.rs)):
  - Mặc định chỉ bật `enable_temperature = true` (`SENSOR_CLASS_TEMPERATURE = 8192`) và `poll_interval_ms = 1000` (giới hạn `250..5000 ms`). Các lớp nặng hơn (`Utilization = 57344`, `ClockSpeed = 61440`, `Power = 20480`, `Voltage = 4096`, `Fan = 12288`) và `enable_windows_metrics` (Win32 `GetIfTable2`, `IAudioEndpointVolume`, `GetDiskFreeSpaceExW`) chỉ poll khi người dùng tick bật trong Tab Cài đặt hoặc cần cho theme.
- **Thứ tự tuần tự với Điều khiển quạt**:
  - Trong vòng lặp `run_telemetry_loop()`, mỗi nhịp đều thực hiện `CpuIdSdk::refresh_and_collect()` xong rồi mới gọi `fan_rt.tick(&latest_snap, &cfg_clone, ...)`. Khi đang Auto Calibrate (`fan_rt.is_calibrating()`), hệ thống tự động bổ sung `SensorClass::Fan` vào danh sách poll CPUID mà không cần người dùng bật thủ công. Khi ngủ giữa các nhịp, vòng lặp chia nhỏ mỗi **50 ms** để kiểm tra `fan_rt.has_urgent_work()` (`restore_requested`, `probe_requested`, `config_dirty`, `calibration_request`, `cancel_calibration_requested`) và bước state machine Auto Calibrate mỗi **250 ms** (`step_idx % 5 == 0`), giúp phản hồi thay đổi đường cong và tiến trình calibrate mượt mà nhưng vẫn giữ khóa tuần tự trên cùng 1 luồng.

---

### 4.2. Pipeline Render & Stream màn hình LCD (Tối ưu v0.3.1)

Triển khai tại [video_mf.rs](crates/rigcore-core/src/render/video_mf.rs), [compositor.rs](crates/rigcore-core/src/render/compositor.rs), [turbojpeg.rs](crates/rigcore-core/src/device/turbojpeg.rs), [dls_serial.rs](crates/rigcore-core/src/device/dls_serial.rs), [ms9132.rs](crates/rigcore-core/src/device/ms9132.rs), và [manager.rs](crates/rigcore-core/src/device/manager.rs).

#### Luồng xử lý một khung hình (`lcd-<port_or_handle>`)

```mermaid
flowchart LR
    Src["MediaSource (Static / GIF / MfVideoDecoder NV12 sang BGRA)"] -->|"1:1 khong crop"| Buf["FrameCompositor::canvas_buf_mut() (zero-copy)"]
    Src -->|"Khac kich thuoc / co crop"| Scale["blit_scaled_bgra sang canvas_bgra"]
    Buf --> Ov["render_overlays_on_canvas() (DisplayImages + TextBitmapCache > 64 clear)"]
    Scale --> Ov
    Ov --> Rot["32x32 Tiled Rotation (rotate_bgra_into) sang panel_bgra"]
    Rot --> Enc["JpegFrameEncoder (TJPF_BGRX, TJSAMP_420, TJFLAG_FASTDCT | TJFLAG_NOREALLOC)"]
    Enc --> Tx["DlsSerialBackend (COM CDC) hoac Ms9132Runtime"]
    Ov -.->|"preview_wanted == true & nhip chan"| Prev["PreviewImage 1/2 do phan giai (preview_seq)"]
```

#### Các kỹ thuật tối ưu CPU/RAM đã áp dụng (v0.3.1)
1. **Windows Media Foundation NV12 Fast-Path** ([video_mf.rs](crates/rigcore-core/src/render/video_mf.rs)):
   - Ưu tiên định dạng giải mã `MFVideoFormat_NV12` (fallback sang `MFVideoFormat_RGB32`) và bật `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`. Điều này bỏ qua bộ chuyển màu CPU DSP chậm của Media Foundation.
   - Ưu tiên khóa mặt phẳng trực tiếp qua `IMF2DBuffer::Lock2D` (fallback `Lock`) và chuyển màu `nv12_to_bgra()` bằng **số nguyên thuần BT.601** (tính hệ số `U/V` 1 lần cho mỗi khối **2×2 pixel**, 0 phép tính dấu phẩy động).
2. **Đường đi 1:1 Zero-Copy & Text Bitmap Cache** ([compositor.rs](crates/rigcore-core/src/render/compositor.rs)):
   - Khi độ phân giải video khớp 1:1 với kích thước canvas (ví dụ `1920×462`) và không cắt (`crop_area <= 0`), frame được giải mã thẳng vào `compositor.canvas_buf_mut()`, bỏ qua một lần cấp phát/copy ~3.5 MB/frame.
   - `TextBitmapCache` (`(text, font_lowercase, bold, size_x10)`) cache sẵn alpha mask đã rasterize từ `ab_glyph` (tự xóa làm mới khi vượt `64` mục); các chuỗi số liệu không đổi trong 1 giây giữa 2 lần poll CPUID chỉ blit alpha trực tiếp thay vì rasterize lại font.
3. **Xoay ảnh theo khối L1/L2 Cache (`32×32` Tiled Rotation)**:
   - Xoay `90°` / `270°` dùng vòng lặp chia khối `TILE = 32` trong `rotate_bgra_into()` để tránh cache thrashing khi chuyển ma trận `1920×462` thành `462×1920`.
4. **Zero-Copy TurboJPEG (`turbojpeg.dll`)**:
   - Truyền thẳng buffer `BGRA` với pixel format `TJPF_BGRX` (`3`) và subsampling `TJSAMP_420` (`2`) — loại bỏ bước copy bỏ kênh alpha.
   - Bật đúng hằng số cờ `TJFLAG_FASTDCT = 2048` và `TJFLAG_NOREALLOC = 1024`, cấp phát sẵn 1 buffer qua `tjAlloc(tjBufSize(...))` và tái sử dụng suốt vòng đời kết nối; fallback an toàn sang crate `jpeg-encoder` nếu thiếu `turbojpeg.dll`.
   - Có sẵn micro-benchmark `benchmark_1920x462_frame_pipeline_budget` (đo thời gian trung bình 30 khung hình `1920×462` trọn chu trình decode -> overlay -> xoay 90° -> nén JPEG trong [compositor.rs](crates/rigcore-core/src/render/compositor.rs)).
5. **Preview UI theo nhu cầu & Chia sẻ `Arc<SchemeConfig>`**:
   - `DeviceLiveStatus.theme` là `Arc<SchemeConfig>` để tránh clone chuỗi Base64 thumbnail hàng trăm KB mỗi frame.
   - `preview_wanted` mặc định là `false`, chỉ bật khi người dùng mở Tab LCD; khi thu thập preview, nếu chiều rộng `> 960` sẽ downsample 2×2 (ví dụ `1920×462` -> `960×231`), làm mới cách nhịp (khi `fps >= 20`) và chỉ upload texture mới lên GPU khi `preview_seq` tăng.

#### Giao thức phần cứng LCD & Quy tắc xoay

- **USB Serial CDC (`DlsSerialBackend`, [dls_serial.rs](crates/rigcore-core/src/device/dls_serial.rs))**:
  - Hardware ID: `VID_33C3`, 4 PID hỗ trợ: `0x7788`, `0xF101` (DS916), `0x0E02` (hỗ trợ `SwitchModel`), `0xF102`.
  - Tham số COM: `9600 bps, 8N1`, bắt buộc bật **`DtrEnable = true`** để MCU nhận biết kết nối host.
  - Lệnh dây:
    - Hỏi danh tính (`CMD_SNID`): `[0xF0, 0xA5, 0x5A, 0x0F]` -> Trả về chuỗi chứa định dạng `<4-digit W>*<H>[S|C]...` (ví dụ `VMAXB160462*1920S...`; bỏ qua nếu phản hồi chứa `"touch"`).
    - Đặt độ sáng: `[0xAA, 0xBB, brightness.min(100), 0xCC, 0xDD]`.
    - Bật/tắt chế độ hiển thị (PID `0x0E02`): `[0xCC, 0xDD, 0|1, 0xEE, 0xFF]`.
    - Truyền hình ảnh: Đẩy thẳng luồng raw baseline JFIF JPEG (`TJSAMP_420`) qua cổng serial, có `WorkerHeartbeat` riêng cho pha `SerialWrite` và `SerialFlush`.
- **Ma trận `OrientationRule` (`compute_orientation_rule`, [mod.rs](crates/rigcore-core/src/device/mod.rs))**:
  - **SerialCDC**: `swap_canvas = !is_d`; góc xoay phần cứng mặc định: `VMAXA -> 180°`, `VMAXB -> 270°`, `VMAXC -> 0°`, `VMAXD -> 90°`.
  - **MS9132**: `swap_canvas = !is_b && !is_d`; góc xoay phần cứng mặc định: `VMAXA -> 0°`, `VMAXB -> 90°`, `VMAXC -> 180°`, `VMAXD -> 270°`.
- **MacroSilicon MS9132 (`Ms9132Runtime`, [ms9132.rs](crates/rigcore-core/src/device/ms9132.rs))**:
  - Nạp `MSDISPLAYSDKWRRAPER.dll`, xác thực chip qua `ReadXdata` tại `0xF439`/`0xF507`, cấu hình resolution qua `SetVideoParam` và truyền khung hình RGB/BGRA qua `SendPicture`.

---

### 4.3. Block Tản nhiệt AIO HID (`VID_5131:2007`)

Triển khai tại [aio_hid.rs](crates/rigcore-core/src/device/aio_hid.rs), chạy trên luồng riêng `aio-cooler-hid` trong `DeviceManager`:

- Mở thiết bị HID khớp `AIO_HID_VID = 0x5131`, `AIO_HID_PID = 0x2007`.
- Mỗi chu kỳ `poll_interval_ms` (mặc định 500 ms), hàm `build_64_byte_report_at()` dựng gói **64-byte Output Report**:
  - `data[0..4]`: Header cố định `[0x01, 0x00, 0x01, 0x02]` (`0x01` là Report ID).
  - `data[4..6]`: Nhiệt độ CPU (fallback `42.0°C` nếu `<= 0` để tránh firmware báo lỗi `00`); nếu chọn độ F (`fahrenheit = true`) thì phần nguyên cộng thêm bit cờ `128` (`(floor + 128) & 0xFF`); phần thập phân dùng `.round().clamp(0.0, 99.0)` để tránh lỗi cắt số thực `trunc`.
  - `data[6..14]`: Cờ đơn vị CPU, tải CPU %, công suất CPU (`% 100`, phần dư >100W đặt ở `data[35]`), xung nhịp CPU (chia `/ 100` và `% 100`), điện áp VID.
  - `data[14..22]`: Nhiệt độ GPU (fallback `40.0°C`, cùng quy tắc `+128` cho độ F), tải GPU %, công suất GPU (overflow >100W tại `data[36]`), xung nhịp GPU.
  - `data[22..26]`: Tốc độ quạt CPU & Case (RPM chia `/ 100`, `% 100`).
  - `data[26..35]`: Ngày giờ hệ thống (`year/100, year%100, month, day, hour, minute, second, weekday`) và `ram_usage_pct`.
  - `data[37..43]`: Chế độ hiển thị (`Temperature = 0`, `Load = 1`, `AutoCycle = 2`), chu kỳ luân phiên `cycle_interval_sec`, target (`Cpu = 0`, `Gpu = 1`), và cờ mode lặp.

---

### 4.4. Điều khiển Quạt bo mạch chủ (`PawnIO` + SuperIO `Nuvoton` / `ITE` + Auto Calibrate + Profile)

Triển khai trong `crates/rigcore-core/src/fan/`: [superio.rs](crates/rigcore-core/src/fan/superio.rs), [pawnio.rs](crates/rigcore-core/src/fan/pawnio.rs), [nct6799d.rs](crates/rigcore-core/src/fan/nct6799d.rs), [ite.rs](crates/rigcore-core/src/fan/ite.rs), [calibrate.rs](crates/rigcore-core/src/fan/calibrate.rs), [profile.rs](crates/rigcore-core/src/fan/profile.rs), [curve.rs](crates/rigcore-core/src/fan/curve.rs), [mod.rs](crates/rigcore-core/src/fan/mod.rs).

#### Kiến trúc PawnIO & Trừu tượng hóa `SuperIoFanController`
- Sử dụng `PawnIOLib.dll` (ưu tiên `C:\Program Files\PawnIO\PawnIOLib.dll` để khớp phiên bản driver `PawnIO.sys` đang nạp trong kernel) để mở handle và nạp bytecode module đã ký số **`LpcIO.bin`** (tìm trong `dist\dll\LpcIO.bin`).
- Các hàm IOCTL gọi qua `pawnio_execute` (tham số `in_size` / `out_size` tính bằng **số phần tử `u64`**, không phải byte):
  - `ioctl_select_slot`, `ioctl_find_bars`, `ioctl_pio_inb`, `ioctl_pio_outb`, `ioctl_superio_inb`, `ioctl_superio_inw`, `ioctl_superio_outb`.
- Mọi thao tác chạm cổng SuperIO/HWM đều giữ khóa **Mutex Windows liên tiến trình `Global\Access_ISABUS.HTP.Method`** (`IsaBusMutex`), giúp an toàn tuyệt đối khi cùng tồn tại với HWiNFO/CPUID SDK.
- **Trait `SuperIoFanController` ([superio.rs](crates/rigcore-core/src/fan/superio.rs))**: Trừu tượng hóa động số kênh điều khiển (`control_count()`) và số cảm biến tach (`tach_count()`). Hàm `detect_superio_controller()` tự động dò **Nuvoton** trước, sau đó fallback sang **ITE**, trả về `Box<dyn SuperIoFanController>` để `FanRuntime` hỗ trợ đa bo mạch chủ mà không cố định 7 kênh.
- **Hợp nhất cảm biến RPM (`DiscoveredFanSensor`)**: `FanRuntime` tổng hợp danh sách `all_sensors` gồm cả kênh tach SuperIO (`/lpc/<chip_slug>/fan/<idx>`) lẫn cảm biến quạt từ CPUID (`cpuid:<device>:<sensor>:<id>`), cho phép ghép cặp tự do hoặc tự động qua Auto Calibrate.

#### Quy trình dò chip Nuvoton (`NCT6779D`..`NCT6799D`) & ITE (`IT86xxE` / `IT87xxF`)
- **Nuvoton ([nct6799d.rs](crates/rigcore-core/src/fan/nct6799d.rs))**:
  1. Quét 2 cổng SuperIO tiêu chuẩn (`slot 0: 0x002E`, `slot 1: 0x004E`), gửi Enter Key `0x87` hai lần liên tiếp.
  2. Đọc `CHIP_ID` (`0x20`) và `CHIP_REV` (`0x21`), khớp bảng chip hỗ trợ động số kênh: **`NCT6779D`** (`5` kênh, `id=0xC5, rev=0x6x`, thanh ghi RPM riêng `FAN_RPM_REG_6779D`), `NCT6791D`/`NCT6792D`/`NCT6792DA`/`NCT6793D`/`NCT6795D`/`NCT6796D` (`6` kênh), và `NCT6796DR`/`NCT6797D`/`NCT6798D`/`NCT6799D` (`7` kênh).
  3. **Bắt buộc gọi `find_bars()` khi vẫn đang trong Extended Function Mode** trước khi gửi Exit Key `0xAA`.
  4. Chọn Logical Device `LDN = 0x0B` (Hardware Monitor), đọc 2 lần thanh ghi địa chỉ cơ sở `0x60` cách nhau `1 ms` để ổn định (`hwm_base`), mở khóa IO Space Lock `CR 0x28` (xóa bit `0x10`), kiểm tra Vendor ID **`0x5CA3`** (`0x804F` / `0x004F`).
  5. Truy cập banked HWM qua `hwm_base + 5` / `hwm_base + 6` và giải mã RPM 13-bit (`decode_13bit_fan_rpm`) hoặc 16-bit trực tiếp (`decode_16bit_direct_rpm`).
- **ITE ([ite.rs](crates/rigcore-core/src/fan/ite.rs))**:
  1. Dò 2 slot `0x002E` (chuỗi vào `[0x87, 0x01, 0x55, 0x55]`) và `0x004E` (`[0x87, 0x01, 0x55, 0xAA]`), thoát bằng `SIO_EXIT_REG = 0x02`, `SIO_EXIT_VAL = 0x02`.
  2. Hỗ trợ các dòng **`IT8686E`, `IT8688E`, `IT8689E`, `IT8665E`, `IT8628E`, `IT8620E`** (`6` kênh) và **`IT8655E`, `IT8728F`, `IT8792E`** (`3` kênh).
  3. Chọn `LDN = 0x04`, gọi `find_bars()`, đọc địa chỉ EC tại `0x60`, xác thực Vendor ID ITE **`0x90`** tại `EC_VENDOR_ID_REG = 0x58`.
  4. Điều khiển qua `FAN_PWM_CTRL_REG` / `FAN_PWM_CTRL_EXT_REG` và đọc RPM 16-bit (`decode_ite_16bit_rpm`).

**Bảng thanh ghi 7 kênh quạt tham chiếu trên `NCT6799D` (chỉ số kênh `0..=6`)**:

| Kênh | `FAN_CONTROL_MODE_REG` | `FAN_PWM_COMMAND_REG` (Ghi 0..255) | `FAN_PWM_OUT_REG_EXTENDED` (Đọc % thực) | `FAN_COUNT_REG` (13-bit RPM) |
| :--- | :--- | :--- | :--- | :--- |
| #1 (`0`) | `0x0102` | `0x0109` | `0x0001` | `0x04B0` |
| #2 (`1`) | `0x0202` | `0x0209` | `0x0003` | `0x04B2` |
| #3 (`2`) | `0x0302` | `0x0309` | `0x0011` | `0x04B4` |
| #4 (`3`) | `0x0802` | `0x0809` | `0x0013` | `0x04B6` |
| #5 (`4`) | `0x0902` | `0x0909` | `0x0015` | `0x04B8` |
| #6 (`5`) | `0x0A02` | `0x0A09` | `0x0A09` | `0x04BA` |
| #7 (`6`) | `0x0B02` | `0x0B09` | `0x0B09` | `0x04CC` |

#### Auto Calibrate (`FanCalibrationEngine` — State Machine 250ms phi-blocking)
Triển khai tại [calibrate.rs](crates/rigcore-core/src/fan/calibrate.rs), vận hành trực tiếp trên luồng `telemetry-hub` với chu kỳ bước **250 ms** (không khóa luồng UI hay luồng telemetry):
- **Quét nhanh & Ghép cặp (`CalibrationRequest::QuickScanAndPair`)**:
  1. Trả toàn bộ quạt về BIOS Auto để đọc tốc độ nền (`Preparing`, `1000 ms`).
  2. Lần lượt đẩy từng kênh lên **`100%` PWM** (`3000 ms`), hạ xuống **`20%` PWM** (`3500 ms`), rồi trả kênh đó về BIOS Auto (`500 ms`) trước khi qua kênh kế tiếp.
  3. So khớp độ biến thiên `ΔRPM = high - low` trên tất cả cảm biến (`SuperIO` + `CPUID`) và ghép cặp 1-1 theo độ biến thiên lớn nhất để gán trạng thái `ControlVerificationStatus` (`Controllable`, `Unresponsive`, `NotDetected`).
- **Calibrate chi tiết (`DeepCurveAll` / `DeepCurveChannel(idx)`)**:
  - Quét bậc thang giảm dần **`100% → 80% → 60% → 40% → 30% → 20% → 10% → 0%`** (`DEEP_SWEEP_LEVELS`, `2500 ms`/bước) để dựng bảng `calibration_points` (PWM → RPM) và xác định ngưỡng **`stop_percent`** (mức PWM cao nhất làm RPM < 50).
  - Nếu ở `0%` quạt dừng hẳn, chạy tiếp dốc tăng **`5% → 10% → ... → 50%`** (`RAMP_UP_LEVELS`) để xác định ngưỡng **`start_percent`** (mức PWM thấp nhất làm quạt quay ổn định ≥ 150 RPM).
- **Bảo vệ nhiệt độ phần cứng**: Ở đầu mỗi bước `step()`, nếu `cpuid_ok && cpu_temp >= 85.0°C` (`thermal_limit_c`), `FanCalibrationEngine` lập tức hủy quá trình, gọi `restore_all_bios()` và ghi `aborted_reason`.

#### Hệ thống Profile Quạt (`fan_profiles/`) & An toàn khởi động
Triển khai tại [profile.rs](crates/rigcore-core/src/fan/profile.rs) và [config.rs](crates/rigcore-core/src/system/config.rs):
- **Lưu trữ tập trung**: Các profile lưu thành file `.json` (`FanProfileFile`, `schema_version = 1`, kèm metadata `chip_name`, `chip_slug`, `control_count`, `created_at`, `updated_at`) tại `%LOCALAPPDATA%\RigCore\fan_profiles\`.
- **Nạp thêm & Tạo mới không bao giờ ghi đè**: `create_unique_profile_in_dir()` và `import_profile_file_into_dir()` tự động sinh tên file duy nhất (`<stem>.json`, `<stem>_2.json`, ...) qua `unique_profile_filename()`. Hỗ trợ import cả file `FanProfileFile` lẫn `userConfig.json` của FanControl.
- **Tự nạp khi khởi động & Fail-safe BIOS Auto**:
  - `AppConfig::load_with_fan_profile()` tự nạp file `active_fan_profile` (hoặc tự động di trú cấu hình legacy cũ sang `default.json`).
  - Nếu file profile bị thiếu, hỏng JSON, rỗng, hoặc không khớp chip/số kênh phần cứng (`validate_profile_against_hardware()` và kiểm tra runtime trong `FanRuntime`), hệ thống giữ `fan_control.enabled = false`, trả quạt về **BIOS Auto**, truyền thông báo qua `TelemetryHub::start_with_profile_error()` -> `FanControlHandle::set_profile_error()`, và hiển thị khung cảnh báo kèm nút **Quét lại thiết bị quạt** / **Chạy Auto Calibrate lại** ngay trên UI.

#### Đường cong quạt (`FanCurveEngine`) & Nhập cấu hình `FanControl`
- **Graph Curve**: Nội suy tuyến tính từng đoạn qua các `CurvePoint { temp_c, percent }` từ nguồn `FanTempSource` (`CpuTemp`, `GpuTemp`, `GpuHotspot`, `RamTemp`, `VrmTemp`, `DiskTemp`), đi qua bộ lọc **`HysteresisConfig`** (`hysteresis_up`, `hysteresis_down`, `response_time_up_sec`, `response_time_down_sec`, `ignore_hysteresis_at_limits`).
- **Mix Curve**: Tổ hợp kết quả từ nhiều curve con bằng `Max`, `Min`, `Average`, `Sum` (kèm giới hạn độ sâu đệ quy `depth > 4` để chống vòng lặp).
- **Slew Rate Limiter**: Giới hạn tốc độ tăng/giảm `%` mỗi giây (`step_up_per_sec`, `step_down_per_sec`) bắt đầu mượt từ `% PWM` phần cứng thực tế lúc mới nhận quyền điều khiển (`initial_hw_pct`), tránh nhảy cóc tốc độ quạt.
- **Trình nhập `import_fancontrol_json_str` / `import_fancontrol_config`**: Parse trực tiếp file `userConfig.json` của phần mềm `FanControl` (ánh xạ `/lpc/<chip>/control/X`, `IsHidden`, `PairedFanSensor`, `Calibration`, `Graph` points, `Hysteresis`, `Mix` curves, nguồn cảm biến `/amdcpu`, `/intelcpu`, `/gpu-nvidia`, `/gpu-amd`, v.v.).

#### Cơ chế an toàn 4 lớp (BIOS Failsafe)
1. **Save-before-write**: Lần đầu ghi Manual, driver (`Nct6799dDriver` / `IteDriver`) đọc và lưu thanh ghi BIOS gốc vào `saved_bios[index]`; đồng thời cache `last_written_raw` để bỏ qua ghi ISA I/O dư thừa nếu PWM không đổi.
2. **Xung đột, Lỗi Profile & Tắt tính năng**: Nếu phát hiện `FanControl.exe` / `FanControl.Service.exe`, `profile_error.is_some()`, hoặc `fan_control.enabled == false`, gọi `restore_all_bios()` ngay lập tức.
3. **Mất cảm biến (`restore_bios_on_sensor_loss`) & Quá nhiệt Calibrate**: Nếu CPUID mất tín hiệu hợp lệ liên tục **> 5 giây**, hoặc `CPU ≥ 85°C` khi đang Calibrate, tự trả tất cả kênh đang giữ về BIOS Auto để BIOS bo mạch chủ tự bảo vệ phần cứng.
4. **Rời phạm vi / Thoát / Panic**: `impl Drop` cho cả `Nct6799dDriver`, `IteDriver` và `FanRuntime` luôn gọi `restore_all_bios()`. Trong workspace `Cargo.toml`, profile release cấu hình **`panic = "unwind"`** (không dùng `abort`) để đảm bảo Stack Unwinding chạy được `Drop` kể cả trong tình huống lỗi nghiêm trọng.

---

### 4.5. Hệ thống, Giám sát nguồn, Watchdog & Dữ liệu Runtime

- **Watchdog ([watchdog.rs](crates/rigcore-core/src/system/watchdog.rs))**: Dùng `WorkerHeartbeat` không khóa (atomic `WorkerPhase` & `phase_enter_ms`). Nếu bất kỳ luồng nào (`telemetry-hub`, `device-scanner`, `aio-cooler-hid`, `lcd-*`) kẹt ở một pha lâu hơn `threshold_ms`, `watchdog-monitor` ghi `[STALL]` kèm trạng thái `PowerMonitor` và danh sách tiến trình xung đột; tự động miễn cảnh báo ở pha `Idle` và `PowerPaused`.
- **PowerMonitor ([power.rs](crates/rigcore-core/src/system/power.rs))**: Tạo cửa sổ ẩn `RigCorePowerWnd` đăng ký `GUID_CONSOLE_DISPLAY_STATE` để cập nhật `should_screen_be_on()`. Khi màn hình chính tắt hoặc PC Sleep (`PBT_APMSUSPEND`), các màn hình LCD tự tắt đèn/chuyển sang `PowerPaused` và tự bật lại khi đánh thức.
- **Autostart ([autostart.rs](crates/rigcore-core/src/system/autostart.rs))**: Tạo/xóa Scheduled Task tên **`RigCore`** chạy lúc đăng nhập (`/SC ONLOGON /RL HIGHEST`) với tham số `--minimized` để không vướng hộp thoại UAC lúc khởi động Windows (đồng thời dọn task legacy `JonsboUnifiedRS`).
- **Dữ liệu Runtime (`%LOCALAPPDATA%\RigCore\`)** (tự động di trú idempotent từ `%LOCALAPPDATA%\JonsboUnifiedRS\`):
  - `config.json`: Cấu hình toàn cục (`AppConfig`), cài đặt từng thiết bị theo `SNCode` (`DeviceSettings`), tên file profile quạt đang chọn (`active_fan_profile`), cấu hình `TelemetryConfig`, `AioCoolerConfig`, và `FanControlConfig`.
  - `fan_profiles\`: Thư mục lưu các file profile cấu hình quạt `.json` (`FanProfileFile`), không ghi đè file cũ khi tạo mới hoặc import.
  - `themes\`: Thư mục giải nén và lưu trữ theme đã nạp/chỉnh sửa (`SchemeConfig` + ảnh/video).
  - `logs\rigcore.log`: Nhật ký xoay vòng tối đa **2 MB × 3 file** (`rigcore.log`, `.1`, `.2`) + panic hook.
- **Điều kiện hệ thống cho bản Portable `dist\RigCore\`**:
  - Người dùng chỉ cần sao chép thư mục `dist\RigCore\` (`RigCore.exe` + 5 file trong `dist\RigCore\dll\`) và chạy với quyền Administrator; **chỉ duy nhất tính năng Fan Control** yêu cầu máy đã cài sẵn gói **PawnIO** (`C:\Program Files\PawnIO\PawnIOLib.dll` + driver `PawnIO.sys` đã ký số — thường đã có sẵn nếu từng cài FanControl/HWiNFO bản mới).

---

## 5. Hướng dẫn Build, Test, Đóng gói & Bẫy cần tránh khi bảo trì

### 5.1. Lệnh Build, Test & Đóng gói chuẩn (PowerShell)

> [!NOTE]
> Binary `RigCore.exe` gắn manifest `requireAdministrator` ([app.manifest](crates/rigcore-gui/app.manifest)). Khi chạy từ shell VS Code / terminal không nâng quyền Admin, lệnh `cargo test --workspace` sẽ gặp lỗi Win32 error `740` (requires elevation) ở bước chạy test binary của `rigcore-gui`. Luôn chạy kiểm tra và test theo bộ 3 lệnh chuẩn sau:

```powershell
# Thêm toolchain Cargo vào PATH nếu shell chưa nạp sẵn
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Set-Location "<repo>\rigcore-rs"

# 1. Kiểm tra biên dịch toàn bộ workspace (cả rigcore-core và rigcore-gui)
cargo check --workspace

# 2. Chạy toàn bộ unit test an toàn của rigcore-core (không chạm phần cứng thật)
cargo test -p rigcore-core -- --nocapture

# 3. (Tùy chọn) Chạy micro-benchmark pipeline render 1920x462 ở chế độ Release
cargo test -p rigcore-core --release benchmark_1920x462_frame_pipeline_budget -- --nocapture

# 4. Build bản Release tối ưu (opt-level=3, thin LTO, strip)
cargo build --release --workspace
```

**Đóng gói ra thư mục `dist\RigCore\` & installer**:
- Dùng `installer\build_installer.ps1` để stage `target\release\RigCore.exe` cùng 5 module trong `dist\dll\` sang `dist\RigCore\` và biên dịch `installer\RigCore.iss`.
- Chế độ chẩn đoán nhanh không mở GUI (hỗ trợ debug thực địa):
  ```powershell
  .\dist\RigCore\RigCore.exe --diag
  ```

---

### 5.2. Checklist các bất biến & Bẫy cần tránh khi bảo trì (Invariants & Pitfalls)

| Lĩnh vực | Bẫy đã từng gặp / Quy tắc bắt buộc | File liên quan |
| :--- | :--- | :--- |
| **COM & Media Foundation** | Phải `drop(self.reader.take())` (`IMFSourceReader`) **trước** khi gọi `MFShutdown()` và `CoUninitialize()`, nếu không sẽ sập ứng dụng (`0xc0000005` Access Violation). | [video_mf.rs](crates/rigcore-core/src/render/video_mf.rs) |
| **Bộ nhớ CPUID SDK** | Chuỗi trả về từ `GetDeviceName`, `GetSensorInfos`, `GetSensorExtendedInfos` là ANSI `BSTR`. Bắt buộc gọi `SysFreeString` sau khi chuyển sang `String`. | [cpuid.rs](crates/rigcore-core/src/telemetry/cpuid.rs) |
| **Tránh đụng độ Bus LPC** | Không bao giờ tạo luồng poll LHM song song hoặc gọi `PawnIoLpcTransport` ở luồng khác. `FanRuntime` phải chạy tuần tự ngay sau CPUID trên luồng `telemetry-hub` và giữ `Global\Access_ISABUS.HTP.Method`. | [mod.rs](crates/rigcore-core/src/telemetry/mod.rs), [pawnio.rs](crates/rigcore-core/src/fan/pawnio.rs) |
| **SuperIO `find_bars()`** | Khi dò chip Nuvoton hoặc ITE, bắt buộc gọi `ioctl_find_bars` trong lúc vẫn đang ở Extended/PnP Mode (trước khi thoát khỏi cổng cấu hình SuperIO). Tham số `in_size` / `out_size` của `pawnio_execute` là số phần tử `u64`, **không** nhân 8 ra byte. | [nct6799d.rs](crates/rigcore-core/src/fan/nct6799d.rs), [ite.rs](crates/rigcore-core/src/fan/ite.rs), [pawnio.rs](crates/rigcore-core/src/fan/pawnio.rs) |
| **An toàn trả BIOS Auto** | Giữ nguyên `panic = "unwind"` trong root [Cargo.toml](Cargo.toml). Đổi thành `abort` sẽ bỏ qua `Drop` của `Nct6799dDriver`, `IteDriver` và `FanRuntime`, làm quạt kẹt ở Manual PWM khi crash. | [Cargo.toml](Cargo.toml), [nct6799d.rs](crates/rigcore-core/src/fan/nct6799d.rs), [ite.rs](crates/rigcore-core/src/fan/ite.rs) |
| **Cờ TurboJPEG** | Hằng số đúng trong `turbojpeg.dll` là `TJFLAG_FASTDCT = 2048` và `TJFLAG_NOREALLOC = 1024`. Tuyệt đối không dùng giá trị sai `1` (vốn là `TJFLAG_BOTTOMUP`, làm lật ngược khung hình và mất tối ưu DCT). | [turbojpeg.rs](crates/rigcore-core/src/device/turbojpeg.rs) |
| **Ẩn xuống System Tray** | Tuyệt đối không chuyển về ẩn cửa sổ `eframe 0.31` bằng `ViewportCommand::Visible(false)` — cửa sổ ẩn kích hoạt `ControlFlow::Poll` làm quay 100% 1 nhân CPU và làm đơ menu Tray. Giữ nguyên vòng lặp `GetMessageW` + `run_and_return: true`. | [main.rs](crates/rigcore-gui/src/main.rs), [ui.rs](crates/rigcore-gui/src/ui.rs) |
| **Số lẻ trên AIO HID** | Phần thập phân nhiệt độ gửi lên AIO HID phải dùng `.round().clamp(0.0, 99.0) as u8`, tránh cast `as u8` trực tiếp khiến giá trị `99.6` bị cắt thành `99` hoặc tràn sai số. | [aio_hid.rs](crates/rigcore-core/src/device/aio_hid.rs) |
| **Serial CDC Handshake** | Bắt buộc bật `DtrEnable = true` (`write_data_terminal_ready(true)`) ngay khi mở cổng COM, nếu không firmware MCU màn hình sẽ từ chối trả `SNID` và không nhận frame JPEG. | [dls_serial.rs](crates/rigcore-core/src/device/dls_serial.rs) |
| **BOM & Mật khẩu Theme** | File JSON theme gốc từ Jonsbo thường dính UTF-8 BOM (`\u{feff}`); luôn nạp qua `SchemeConfig::from_json_str()`. Đóng gói `.vmax`/`.JONSBO` dùng ZipCrypto mật khẩu `"vmax2025"`. | [schema.rs](crates/rigcore-core/src/theme/schema.rs), [vmax_archive.rs](crates/rigcore-core/src/theme/vmax_archive.rs) |
| **Unit Test sạch phần cứng** | Mọi test điều khiển quạt đều phải dùng `MockLpcTransport` triển khai trait `LpcIoTransport` (không gọi `PawnIOLib.dll` hay chạm cổng I/O thật trong `cargo test`). | [nct6799d.rs](crates/rigcore-core/src/fan/nct6799d.rs) |
