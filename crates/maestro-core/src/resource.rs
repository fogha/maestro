use parking_lot::RwLock;
use serde::Serialize;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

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

/// Read current memory stats on macOS via `vm_stat` and `sysctl`.
fn read_macos_memory() -> Option<(u64, u64)> {
    let vm_stat_output = Command::new("vm_stat").output().ok()?;
    let vm_stat = String::from_utf8_lossy(&vm_stat_output.stdout);

    let page_size: u64 = 16384; // Apple Silicon default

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
        .arg("-n")
        .arg("vm.swapusage")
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

/// Background resource monitor that periodically samples host state.
pub struct ResourceMonitor {
    snapshot: Arc<RwLock<ResourceSnapshot>>,
    thresholds: ResourceThresholds,
}

impl ResourceMonitor {
    pub fn new(thresholds: ResourceThresholds) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ResourceSnapshot::default())),
            thresholds,
        }
    }

    /// Get a shared reference to the latest snapshot.
    pub fn snapshot_handle(&self) -> Arc<RwLock<ResourceSnapshot>> {
        self.snapshot.clone()
    }

    /// Take a single sample and update the snapshot.
    pub fn sample(&self) {
        let (mem_available_mb, swap_used_mb) = read_macos_memory().unwrap_or((8192, 0));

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
}
