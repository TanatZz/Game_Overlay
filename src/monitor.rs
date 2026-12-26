use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
pub const MONITOR_POLL_NORMAL_SECS: u64 = 1;
pub const MONITOR_POLL_ECO_SECS: u64 = 3;
pub const MONITOR_POLL_AFK_SECS: u64 = 5;
const POLL_SLEEP_SLICE: Duration = Duration::from_millis(250);

/// Snapshot of system hardware metrics shared between the background thread and UI.
#[derive(Debug, Clone, Default)]
pub struct SystemStats {
    pub cpu_usage: f32,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    /// `None` when NVIDIA GPU / NVML driver is unavailable.
    pub gpu_usage: Option<u32>,
    /// `None` when NVIDIA GPU / NVML driver is unavailable.
    pub gpu_temp: Option<u32>,
}

/// Spawns a lightweight background thread that polls CPU, RAM, and NVIDIA GPU metrics.
///
/// Running hardware queries off the UI thread ensures zero frame stutter in games.
/// Poll interval is read dynamically from `poll_interval_secs` (1s normal, 3s Game Boost,
/// 5s AFK), sleeping in 250ms slices so switching back to a faster mode responds promptly.
/// If NVML fails to initialize (e.g., AMD/Intel GPU or missing driver), GPU metrics
/// gracefully fall back to `None` so the UI displays `"N/A"` without crashing.
pub fn spawn_monitor(poll_interval_secs: Arc<AtomicU64>) -> Arc<Mutex<SystemStats>> {
    let shared_stats = Arc::new(Mutex::new(SystemStats::default()));
    let worker_stats = Arc::clone(&shared_stats);

    let spawn_result = thread::Builder::new()
        .name("hw-monitor".to_owned())
        .spawn(move || {
            // Only track CPU usage and RAM to keep OS polling overhead minimal.
            let refresh_kind = RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram());

            let mut sys = match System::new_with_specifics(refresh_kind) {
                Ok(system) => system,
                Err(err) => {
                    eprintln!("Failed to initialize sysinfo monitor: {err}");
                    return;
                }
            };

            // Safe NVIDIA fallback: stay `None` if nvml.dll cannot be loaded or no NVIDIA GPU exists.
            let nvml = Nvml::init().ok();

            // Establish an initial baseline for CPU delta calculation before the 1 Hz loop.
            sys.refresh_cpu_usage();
            thread::sleep(Duration::from_millis(200));

            loop {
                sys.refresh_cpu_usage();
                sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());

                let cpu_usage = sys.global_cpu_usage();
                let ram_used_gb = sys.used_memory() as f64 / BYTES_PER_GIB;
                let ram_total_gb = sys.total_memory() as f64 / BYTES_PER_GIB;

                let (gpu_usage, gpu_temp) = match nvml.as_ref().and_then(|n| n.device_by_index(0).ok()) {
                    Some(device) => {
                        let usage = device.utilization_rates().ok().map(|u| u.gpu);
                        let temp = device.temperature(TemperatureSensor::Gpu).ok();
                        (usage, temp)
                    }
                    None => (None, None),
                };

                if let Ok(mut guard) = worker_stats.lock() {
                    guard.cpu_usage = cpu_usage;
                    guard.ram_used_gb = ram_used_gb;
                    guard.ram_total_gb = ram_total_gb;
                    guard.gpu_usage = gpu_usage;
                    guard.gpu_temp = gpu_temp;
                }

                // Sleep in short slices so switching back to a faster mode responds promptly.
                let mut elapsed = Duration::ZERO;
                loop {
                    let secs = poll_interval_secs.load(Ordering::Relaxed).clamp(1, 30);
                    let target = Duration::from_secs(secs);
                    if elapsed >= target {
                        break;
                    }
                    let sleep_for = target.saturating_sub(elapsed).min(POLL_SLEEP_SLICE);
                    thread::sleep(sleep_for);
                    elapsed += sleep_for;
                }
            }
        });

    if let Err(err) = spawn_result {
        eprintln!("Failed to spawn hardware monitor thread: {err}");
    }

    shared_stats
}
