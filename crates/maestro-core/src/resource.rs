use parking_lot::RwLock;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

/// Pressure level derived from resource snapshot.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PressureLevel {
    Green,
    Yellow,
    Red,
}

impl std::fmt::Display for PressureLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Green => f.write_str("green"),
            Self::Yellow => f.write_str("yellow"),
            Self::Red => f.write_str("red"),
        }
    }
}

/// A point-in-time snapshot of host resource state.
#[derive(Debug, Clone, Serialize)]
pub struct ResourceSnapshot {
    pub captured_at: String,
    pub mem_available_mb: u64,
    pub swap_used_mb: u64,
    pub swap_delta_mb: i64,
    pub pressure_level: PressureLevel,
}

impl Default for ResourceSnapshot {
    fn default() -> Self {
        Self {
            captured_at: chrono::Utc::now().to_rfc3339(),
            mem_available_mb: 0,
            swap_used_mb: 0,
            swap_delta_mb: 0,
            pressure_level: PressureLevel::Green,
        }
    }
}

/// Configuration thresholds for the resource monitor.
#[derive(Debug, Clone)]
pub struct ResourceThresholds {
    pub yellow_mem_available_mb: u64,
    pub red_mem_available_mb: u64,
    pub swap_rising_threshold_mb: i64,
}

impl Default for ResourceThresholds {
    fn default() -> Self {
        Self {
            yellow_mem_available_mb: 2048,
            red_mem_available_mb: 1024,
            swap_rising_threshold_mb: 100,
        }
    }
}

// ── Resource backend trait ──────────────────────────────────────────────

/// Abstraction over platform-specific memory queries.
///
/// Returns `(mem_available_mb, swap_used_mb)` or `None` when the
/// underlying API call fails.
pub trait ResourceBackend: Send + Sync {
    fn read_memory(&self) -> Option<(u64, u64)>;
}

// ── macOS backend ──────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::process::Command;

    pub struct MacosBackend;

    impl MacosBackend {
        fn page_size() -> u64 {
            let output = Command::new("sysctl")
                .args(["-n", "hw.pagesize"])
                .output()
                .ok();

            output
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(16384)
        }

        fn native_pressure() -> Option<PressureLevel> {
            let output = Command::new("memory_pressure").output().ok()?;
            let text = String::from_utf8_lossy(&output.stdout);

            if text.contains("The system has ") {
                if text.contains("normal") {
                    return Some(PressureLevel::Green);
                }
                if text.contains("warn") {
                    return Some(PressureLevel::Yellow);
                }
                if text.contains("critical") {
                    return Some(PressureLevel::Red);
                }
            }

            None
        }
    }

    impl ResourceBackend for MacosBackend {
        fn read_memory(&self) -> Option<(u64, u64)> {
            let page_size = Self::page_size();

            let vm_stat_output = Command::new("vm_stat").output().ok()?;
            let vm_stat = String::from_utf8_lossy(&vm_stat_output.stdout);

            let parse_pages = |label: &str| -> u64 {
                vm_stat
                    .lines()
                    .find(|l| l.contains(label))
                    .and_then(|l| {
                        l.split_whitespace()
                            .last()
                            .and_then(|v| v.trim_end_matches('.').parse::<u64>().ok())
                    })
                    .unwrap_or(0)
            };

            let free = parse_pages("Pages free");
            let inactive = parse_pages("Pages inactive");
            let speculative = parse_pages("Pages speculative");
            let available_mb = (free + inactive + speculative) * page_size / (1024 * 1024);

            let sysctl_output = Command::new("sysctl")
                .args(["-n", "vm.swapusage"])
                .output()
                .ok()?;
            let sysctl = String::from_utf8_lossy(&sysctl_output.stdout);

            let swap_used_mb = sysctl
                .split_whitespace()
                .zip(sysctl.split_whitespace().skip(1))
                .find(|(label, _)| label.contains("used"))
                .and_then(|(_, val)| {
                    let num_str = val.trim_end_matches('M').trim_end_matches('.');
                    num_str.parse::<f64>().ok()
                })
                .map(|v| v as u64)
                .unwrap_or(0);

            Some((available_mb, swap_used_mb))
        }
    }

    pub fn native_pressure_level() -> Option<PressureLevel> {
        MacosBackend::native_pressure()
    }
}

// ── Linux backend ──────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::fs;

    pub struct LinuxBackend;

    impl LinuxBackend {
        fn psi_pressure() -> Option<PressureLevel> {
            let content = fs::read_to_string("/proc/pressure/memory").ok()?;
            for line in content.lines() {
                if line.starts_with("some") {
                    let avg10 = line
                        .split_whitespace()
                        .find(|s| s.starts_with("avg10="))
                        .and_then(|s| s.strip_prefix("avg10="))
                        .and_then(|v| v.parse::<f64>().ok())?;

                    if avg10 > 50.0 {
                        return Some(PressureLevel::Red);
                    }
                    if avg10 > 10.0 {
                        return Some(PressureLevel::Yellow);
                    }
                    return Some(PressureLevel::Green);
                }
            }
            None
        }
    }

    impl ResourceBackend for LinuxBackend {
        fn read_memory(&self) -> Option<(u64, u64)> {
            let meminfo = fs::read_to_string("/proc/meminfo").ok()?;

            let parse_kb = |label: &str| -> u64 {
                meminfo
                    .lines()
                    .find(|l| l.starts_with(label))
                    .and_then(|l| {
                        l.split_whitespace()
                            .nth(1)
                            .and_then(|v| v.parse::<u64>().ok())
                    })
                    .unwrap_or(0)
            };

            let mem_available_kb = parse_kb("MemAvailable:");
            let swap_total_kb = parse_kb("SwapTotal:");
            let swap_free_kb = parse_kb("SwapFree:");

            let mem_available_mb = mem_available_kb / 1024;
            let swap_used_mb = swap_total_kb.saturating_sub(swap_free_kb) / 1024;

            Some((mem_available_mb, swap_used_mb))
        }
    }

    pub fn native_pressure_level() -> Option<PressureLevel> {
        LinuxBackend::psi_pressure()
    }
}

// ── Fallback backend ───────────────────────────────────────────────────

/// Conservative fallback for unsupported platforms.
pub struct FallbackBackend;

impl ResourceBackend for FallbackBackend {
    fn read_memory(&self) -> Option<(u64, u64)> {
        None
    }
}

// ── Platform selection ─────────────────────────────────────────────────

fn default_backend() -> Box<dyn ResourceBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacosBackend)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxBackend)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        warn!("no native resource backend for this platform, using conservative defaults");
        Box::new(FallbackBackend)
    }
}

#[allow(dead_code)]
fn native_pressure_level() -> Option<PressureLevel> {
    #[cfg(target_os = "macos")]
    {
        macos::native_pressure_level()
    }
    #[cfg(target_os = "linux")]
    {
        linux::native_pressure_level()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

// ── Resource monitor ───────────────────────────────────────────────────

/// Background resource monitor that periodically samples host state.
pub struct ResourceMonitor {
    snapshot: Arc<RwLock<ResourceSnapshot>>,
    thresholds: ResourceThresholds,
    backend: Box<dyn ResourceBackend>,
}

impl ResourceMonitor {
    pub fn new(thresholds: ResourceThresholds) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ResourceSnapshot::default())),
            thresholds,
            backend: default_backend(),
        }
    }

    /// Build with a custom backend (useful for testing).
    pub fn with_backend(thresholds: ResourceThresholds, backend: Box<dyn ResourceBackend>) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ResourceSnapshot::default())),
            thresholds,
            backend,
        }
    }

    /// Get a shared reference to the latest snapshot.
    pub fn snapshot_handle(&self) -> Arc<RwLock<ResourceSnapshot>> {
        self.snapshot.clone()
    }

    /// Take a single sample and update the snapshot.
    pub fn sample(&self) {
        let (mem_available_mb, swap_used_mb) = match self.backend.read_memory() {
            Some(v) => v,
            None => {
                warn!("resource backend returned no data, using conservative defaults");
                (8192, 0)
            }
        };

        let prev_swap = { self.snapshot.read().swap_used_mb };
        let swap_delta = swap_used_mb as i64 - prev_swap as i64;

        let pressure_level = self.compute_pressure(mem_available_mb, swap_delta);

        let mut snap = self.snapshot.write();
        snap.captured_at = chrono::Utc::now().to_rfc3339();
        snap.mem_available_mb = mem_available_mb;
        snap.swap_used_mb = swap_used_mb;
        snap.swap_delta_mb = swap_delta;
        snap.pressure_level = pressure_level;
    }

    fn compute_pressure(&self, mem_available_mb: u64, swap_delta_mb: i64) -> PressureLevel {
        if mem_available_mb < self.thresholds.red_mem_available_mb {
            return PressureLevel::Red;
        }
        if mem_available_mb < self.thresholds.yellow_mem_available_mb
            || swap_delta_mb > self.thresholds.swap_rising_threshold_mb
        {
            return PressureLevel::Yellow;
        }
        PressureLevel::Green
    }

    /// Spawn a background task that polls resource state at the given interval.
    pub fn spawn_polling(self: Arc<Self>, interval: Duration) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            loop {
                tick.tick().await;
                self.sample();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBackend {
        mem_available_mb: u64,
        swap_used_mb: u64,
    }

    impl ResourceBackend for MockBackend {
        fn read_memory(&self) -> Option<(u64, u64)> {
            Some((self.mem_available_mb, self.swap_used_mb))
        }
    }

    struct FailingBackend;

    impl ResourceBackend for FailingBackend {
        fn read_memory(&self) -> Option<(u64, u64)> {
            None
        }
    }

    #[test]
    fn pressure_green_when_plenty() {
        let mon = ResourceMonitor::new(ResourceThresholds::default());
        let level = mon.compute_pressure(8000, 0);
        assert_eq!(level, PressureLevel::Green);
    }

    #[test]
    fn pressure_yellow_on_low_mem() {
        let mon = ResourceMonitor::new(ResourceThresholds::default());
        let level = mon.compute_pressure(1500, 0);
        assert_eq!(level, PressureLevel::Yellow);
    }

    #[test]
    fn pressure_yellow_on_swap_rising() {
        let mon = ResourceMonitor::new(ResourceThresholds::default());
        let level = mon.compute_pressure(4000, 150);
        assert_eq!(level, PressureLevel::Yellow);
    }

    #[test]
    fn pressure_red_on_critical_mem() {
        let mon = ResourceMonitor::new(ResourceThresholds::default());
        let level = mon.compute_pressure(500, 0);
        assert_eq!(level, PressureLevel::Red);
    }

    #[test]
    fn mock_backend_sample() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 4000,
                swap_used_mb: 50,
            }),
        );
        mon.sample();

        let snap = mon.snapshot.read();
        assert_eq!(snap.mem_available_mb, 4000);
        assert_eq!(snap.swap_used_mb, 50);
        assert_eq!(snap.pressure_level, PressureLevel::Green);
    }

    #[test]
    fn failing_backend_uses_defaults() {
        let mon =
            ResourceMonitor::with_backend(ResourceThresholds::default(), Box::new(FailingBackend));
        mon.sample();

        let snap = mon.snapshot.read();
        assert_eq!(snap.mem_available_mb, 8192);
        assert_eq!(snap.swap_used_mb, 0);
        assert_eq!(snap.pressure_level, PressureLevel::Green);
    }

    #[test]
    fn swap_delta_tracked_across_samples() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 8000,
                swap_used_mb: 100,
            }),
        );
        mon.sample();
        assert_eq!(mon.snapshot.read().swap_delta_mb, 100);

        let mon2 = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 8000,
                swap_used_mb: 200,
            }),
        );
        {
            let mut snap = mon2.snapshot.write();
            snap.swap_used_mb = 100;
        }
        mon2.sample();
        assert_eq!(mon2.snapshot.read().swap_delta_mb, 100);
    }
}
