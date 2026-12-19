use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::Local;
use parking_lot::Mutex;

use super::config::AppConfig;

const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024; // 2 MB
const MAX_RECENT_LINES: usize = 200;

struct LoggerState {
    log_path: PathBuf,
    recent: VecDeque<String>,
}

static LOGGER: OnceLock<Mutex<LoggerState>> = OnceLock::new();

pub fn logs_dir() -> PathBuf {
    AppConfig::data_dir().join("logs")
}

fn state() -> &'static Mutex<LoggerState> {
    LOGGER.get_or_init(|| {
        let dir = logs_dir();
        let _ = fs::create_dir_all(&dir);
        let log_path = dir.join("rigcore.log");
        Mutex::new(LoggerState {
            log_path,
            recent: VecDeque::with_capacity(MAX_RECENT_LINES),
        })
    })
}

pub fn log_info(msg: impl AsRef<str>) {
    write_entry("INFO", msg.as_ref());
}

pub fn log_warn(msg: impl AsRef<str>) {
    write_entry("WARN", msg.as_ref());
}

pub fn log_error(msg: impl AsRef<str>) {
    write_entry("ERROR", msg.as_ref());
}

pub fn log_stall(msg: impl AsRef<str>) {
    write_entry("STALL", msg.as_ref());
}

pub fn recent_logs() -> Vec<String> {
    state().lock().recent.iter().cloned().collect()
}

pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        write_entry("PANIC", &format!("thread '{thread_name}' panicked: {info}"));
        prev(info);
    }));
}

fn write_entry(level: &str, msg: &str) {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("{ts} [{level}] {msg}");

    let mut guard = state().lock();
    if guard.recent.len() >= MAX_RECENT_LINES {
        guard.recent.pop_front();
    }
    guard.recent.push_back(line.clone());

    if let Some(parent) = guard.log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_if_needed(&guard.log_path);

    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&guard.log_path)
    {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

fn rotate_if_needed(path: &PathBuf) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() < MAX_LOG_FILE_BYTES {
        return;
    }
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let log1 = dir.join("rigcore.log.1");
    let log2 = dir.join("rigcore.log.2");
    let _ = fs::remove_file(&log2);
    if log1.exists() {
        let _ = fs::rename(&log1, &log2);
    }
    let _ = fs::rename(path, &log1);
    let _ = File::create(path);
}
