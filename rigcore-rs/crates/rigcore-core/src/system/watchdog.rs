use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::RwLock;

use super::conflict::detect_conflicting_processes;
use super::logger::{log_info, log_stall};
use super::power::PowerMonitor;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerPhase {
    Idle = 0,
    CpuidOpen = 1,
    CpuidRefresh = 2,
    SystemMetricsPoll = 3,
    PowerPaused = 4,
    MediaDecode = 5,
    Composite = 6,
    Rotate = 7,
    JpegEncode = 8,
    SerialWrite = 9,
    SerialFlush = 10,
    SerialReconnect = 11,
    Ms9132Send = 12,
    HidConnect = 13,
    HidWrite = 14,
    ScanDevices = 15,
    FanControlWrite = 16,
    FanCalibration = 17,
    LedProbe = 18,
    LedWrite = 19,
}

impl WorkerPhase {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CpuidOpen,
            2 => Self::CpuidRefresh,
            3 => Self::SystemMetricsPoll,
            4 => Self::PowerPaused,
            5 => Self::MediaDecode,
            6 => Self::Composite,
            7 => Self::Rotate,
            8 => Self::JpegEncode,
            9 => Self::SerialWrite,
            10 => Self::SerialFlush,
            11 => Self::SerialReconnect,
            12 => Self::Ms9132Send,
            13 => Self::HidConnect,
            14 => Self::HidWrite,
            15 => Self::ScanDevices,
            16 => Self::FanControlWrite,
            17 => Self::FanCalibration,
            18 => Self::LedProbe,
            19 => Self::LedWrite,
            _ => Self::Idle,
        }
    }
}

pub struct WorkerHeartbeat {
    pub name: String,
    pub threshold_ms: u64,
    epoch: Instant,
    phase: AtomicU8,
    phase_enter_ms: AtomicU64,
    stall_active: AtomicBool,
    active: AtomicBool,
}

impl WorkerHeartbeat {
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub fn set_phase(&self, phase: WorkerPhase) {
        self.phase.store(phase as u8, Ordering::SeqCst);
        self.phase_enter_ms.store(self.now_ms(), Ordering::SeqCst);
    }

    pub fn enter_phase(self: &Arc<Self>, phase: WorkerPhase) -> PhaseGuard {
        let enter_ms = self.now_ms();
        self.phase_enter_ms.store(enter_ms, Ordering::SeqCst);
        self.phase.store(phase as u8, Ordering::SeqCst);
        PhaseGuard {
            hb: Arc::clone(self),
            phase,
            enter_ms,
        }
    }

    pub fn mark_inactive(&self) {
        self.active.store(false, Ordering::SeqCst);
        self.phase.store(WorkerPhase::Idle as u8, Ordering::SeqCst);
    }
}

pub struct PhaseGuard {
    hb: Arc<WorkerHeartbeat>,
    phase: WorkerPhase,
    enter_ms: u64,
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        let elapsed = self.hb.now_ms().saturating_sub(self.enter_ms);
        self.hb.phase.store(WorkerPhase::Idle as u8, Ordering::SeqCst);
        if self.hb.stall_active.swap(false, Ordering::SeqCst) {
            log_info(format!(
                "[RECOVERED] Luồng '{}' thoát kẹt pha {:?} sau {} ms",
                self.hb.name, self.phase, elapsed
            ));
        }
    }
}

pub struct Watchdog {
    epoch: Instant,
    workers: Arc<RwLock<Vec<Arc<WorkerHeartbeat>>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Watchdog {
    pub fn start(power: Arc<PowerMonitor>) -> Self {
        Self::start_with_poll(power, Duration::from_millis(500))
    }

    pub fn start_with_poll(power: Arc<PowerMonitor>, poll_interval: Duration) -> Self {
        let epoch = Instant::now();
        let workers: Arc<RwLock<Vec<Arc<WorkerHeartbeat>>>> = Arc::new(RwLock::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let workers_bg = Arc::clone(&workers);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("watchdog-monitor".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    check_workers(&workers_bg, &power, epoch);
                    thread::sleep(poll_interval);
                }
            })
            .expect("failed to spawn watchdog-monitor");

        Self {
            epoch,
            workers,
            stop,
            handle: Some(handle),
        }
    }

    pub fn register(&self, name: impl Into<String>, threshold_ms: u64) -> Arc<WorkerHeartbeat> {
        let hb = Arc::new(WorkerHeartbeat {
            name: name.into(),
            threshold_ms,
            epoch: self.epoch,
            phase: AtomicU8::new(WorkerPhase::Idle as u8),
            phase_enter_ms: AtomicU64::new(self.epoch.elapsed().as_millis() as u64),
            stall_active: AtomicBool::new(false),
            active: AtomicBool::new(true),
        });
        let mut w = self.workers.write();
        w.retain(|existing| existing.active.load(Ordering::Relaxed));
        w.push(Arc::clone(&hb));
        hb
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop();
    }
}

fn check_workers(
    workers: &Arc<RwLock<Vec<Arc<WorkerHeartbeat>>>>,
    power: &PowerMonitor,
    epoch: Instant,
) {
    let now_ms = epoch.elapsed().as_millis() as u64;
    let list = workers.read();
    for hb in list.iter() {
        if !hb.active.load(Ordering::Relaxed) {
            continue;
        }
        let phase = WorkerPhase::from_u8(hb.phase.load(Ordering::SeqCst));
        if phase == WorkerPhase::Idle || phase == WorkerPhase::PowerPaused {
            continue;
        }
        let enter_ms = hb.phase_enter_ms.load(Ordering::SeqCst);
        let elapsed_ms = now_ms.saturating_sub(enter_ms);
        if elapsed_ms > hb.threshold_ms && !hb.stall_active.swap(true, Ordering::SeqCst) {
            let conflicts = detect_conflicting_processes();
            log_stall(format!(
                "Phát hiện treo luồng '{}' tại pha {:?} ({} ms > ngưỡng {} ms) | Màn hình nguồn={} | Xung đột={:?}",
                hb.name,
                phase,
                elapsed_ms,
                hb.threshold_ms,
                power.should_screen_be_on(),
                conflicts
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::logger::recent_logs;

    #[test]
    fn watchdog_detects_and_logs_stalled_worker() {
        let power = PowerMonitor::start();
        let power_arc = Arc::new(power);
        let mut wd = Watchdog::start_with_poll(Arc::clone(&power_arc), Duration::from_millis(20));
        let hb = wd.register("test-lcd-COM3", 40);

        {
            let _guard = hb.enter_phase(WorkerPhase::SerialWrite);
            thread::sleep(Duration::from_millis(120));
        }
        thread::sleep(Duration::from_millis(30));

        let logs = recent_logs();
        let has_stall = logs
            .iter()
            .any(|l| l.contains("[STALL]") && l.contains("test-lcd-COM3") && l.contains("SerialWrite"));
        let has_recovered = logs
            .iter()
            .any(|l| l.contains("[RECOVERED]") && l.contains("test-lcd-COM3"));
        assert!(has_stall, "Expected [STALL] log entry, got: {logs:?}");
        assert!(has_recovered, "Expected [RECOVERED] log entry, got: {logs:?}");

        wd.stop();
        // Wait for Drop / clean stop
        drop(wd);
        if let Ok(mut p) = Arc::try_unwrap(power_arc) {
            p.stop();
        }
    }

    #[test]
    fn worker_phase_round_trips_led_phases() {
        assert_eq!(WorkerPhase::from_u8(18), WorkerPhase::LedProbe);
        assert_eq!(WorkerPhase::from_u8(19), WorkerPhase::LedWrite);
        assert_eq!(WorkerPhase::LedProbe as u8, 18);
        assert_eq!(WorkerPhase::LedWrite as u8, 19);
    }
}
