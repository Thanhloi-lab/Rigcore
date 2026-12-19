pub mod autostart;
pub mod config;
pub mod conflict;
pub mod logger;
pub mod pawnio;
pub mod power;
pub mod watchdog;

pub use autostart::{
    is_autostart_enabled, is_legacy_autostart_enabled, remove_legacy_autostart,
    set_autostart_enabled,
};
pub use config::{
    migrate_legacy_data_dir, migrate_legacy_data_dir_between, AppConfig, DeviceSettings,
    TelemetryConfig,
};
pub use conflict::{detect_conflicting_processes, detect_fan_conflicts, detect_rgb_conflicts};
pub use logger::{
    install_panic_hook, log_error, log_info, log_stall, log_warn, logs_dir, recent_logs,
};
pub use power::PowerMonitor;
pub use watchdog::{PhaseGuard, Watchdog, WorkerHeartbeat, WorkerPhase};
