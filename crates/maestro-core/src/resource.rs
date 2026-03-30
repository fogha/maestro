use parking_lot::RwLock;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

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
    pub mem_total_mb: u64,
    pub swap_used_mb: u64,
    pub swap_delta_mb: i64,
    pub pressure_level: PressureLevel,
    /// OS-level pressure signal (macOS memory_pressure / Linux PSI).
    /// `None` when the platform doesn't expose one.
    pub native_pressure: Option<PressureLevel>,
    /// GPU VRAM available (Metal on macOS, nvidia-smi on Linux).
    /// `None` when not detected.
    pub gpu_available_mb: Option<u64>,
}

impl Default for ResourceSnapshot {
    fn default() -> Self {
        Self {
            captured_at: chrono::Utc::now().to_rfc3339(),
            mem_available_mb: 0,
            mem_total_mb: 0,
            swap_used_mb: 0,
            swap_delta_mb: 0,
            pressure_level: PressureLevel::Green,
            native_pressure: None,
            gpu_available_mb: None,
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

/// Raw memory reading from a platform backend.
pub struct MemoryReading {
    pub mem_available_mb: u64,
    pub mem_total_mb: u64,
    pub swap_used_mb: u64,
    pub native_pressure: Option<PressureLevel>,
    pub gpu_available_mb: Option<u64>,
}

/// Abstraction over platform-specific memory queries.
pub trait ResourceBackend: Send + Sync {
    fn read_memory(&self) -> Option<MemoryReading>;
}

// ── macOS backend (Mach API + sysctl FFI) ──────────────────────────────

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use libc::{CTL_HW, c_int, sysctl, vm_statistics64};
    use std::mem;
    use std::process::Command;

    const HW_MEMSIZE: c_int = 24;
    const HOST_VM_INFO64: c_int = 4;
    const HOST_VM_INFO64_COUNT: u32 =
        (mem::size_of::<vm_statistics64>() / mem::size_of::<libc::natural_t>()) as u32;
    const KERN_SUCCESS: i32 = 0;

    // Mach host API — not exposed by mach2 0.4, so we link directly.
    unsafe extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics64(host: u32, flavor: c_int, info: *mut i32, count: *mut u32) -> i32;
    }

    pub struct MacosBackend {
        page_size: u64,
        total_mem_mb: u64,
    }

    impl MacosBackend {
        pub fn new() -> Self {
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page_size = if page_size > 0 {
                page_size as u64
            } else {
                16384
            };

            let total_mem_mb = Self::hw_memsize().unwrap_or(0) / (1024 * 1024);

            info!(
                page_size,
                total_mem_mb, "macOS native resource backend initialised"
            );

            Self {
                page_size,
                total_mem_mb,
            }
        }

        /// Read total physical RAM via sysctl hw.memsize.
        fn hw_memsize() -> Option<u64> {
            let mut mib: [c_int; 2] = [CTL_HW, HW_MEMSIZE];
            let mut memsize: u64 = 0;
            let mut len = mem::size_of::<u64>();

            let ret = unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    2,
                    &mut memsize as *mut u64 as *mut libc::c_void,
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if ret == 0 { Some(memsize) } else { None }
        }

        /// Read vm_statistics64 via the Mach host_statistics64 API.
        fn vm_stats(&self) -> Option<(u64, u64, u64)> {
            unsafe {
                let host = mach_host_self();
                let mut stats: vm_statistics64 = mem::zeroed();
                let mut count = HOST_VM_INFO64_COUNT;

                let ret = host_statistics64(
                    host,
                    HOST_VM_INFO64,
                    &mut stats as *mut _ as *mut i32,
                    &mut count,
                );

                if ret != KERN_SUCCESS {
                    return None;
                }

                let free = stats.free_count as u64;
                let inactive = stats.inactive_count as u64;
                let speculative = stats.speculative_count as u64;
                let purgeable = stats.purgeable_count as u64;
                // "available" ≈ free + inactive + speculative + purgeable (external)
                let available_bytes = (free + inactive + speculative + purgeable) * self.page_size;
                let available_mb = available_bytes / (1024 * 1024);

                // Total pages for compressor/wired awareness
                let wired = stats.wire_count as u64;
                let compressor = stats.compressor_page_count as u64;
                let used_bytes = (wired + compressor) * self.page_size;
                let used_mb = used_bytes / (1024 * 1024);

                Some((available_mb, used_mb, self.total_mem_mb))
            }
        }

        /// Read swap usage via sysctl vm.swapusage (struct xsw_usage).
        fn swap_used_mb(&self) -> u64 {
            #[repr(C)]
            struct XswUsage {
                xsu_total: u64,
                xsu_avail: u64,
                xsu_used: u64,
                xsu_pagesize: u32,
                xsu_encrypted: bool,
            }

            let mut mib: [c_int; 2] = [libc::CTL_VM, 55]; // VM_SWAPUSAGE = 55
            let mut usage: XswUsage = unsafe { mem::zeroed() };
            let mut len = mem::size_of::<XswUsage>();

            let ret = unsafe {
                sysctl(
                    mib.as_mut_ptr(),
                    2,
                    &mut usage as *mut XswUsage as *mut libc::c_void,
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };

            if ret == 0 {
                usage.xsu_used / (1024 * 1024)
            } else {
                0
            }
        }

        /// Query macOS `memory_pressure` command for kernel-level pressure.
        fn native_pressure() -> Option<PressureLevel> {
            let output = Command::new("/usr/bin/memory_pressure")
                .arg("-Q")
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&output.stdout);
            let text_lower = text.to_lowercase();

            if text_lower.contains("normal") {
                Some(PressureLevel::Green)
            } else if text_lower.contains("warn") {
                Some(PressureLevel::Yellow)
            } else if text_lower.contains("critical") {
                Some(PressureLevel::Red)
            } else {
                None
            }
        }

        /// Query Metal for recommended max working set size.
        fn gpu_available_mb() -> Option<u64> {
            Self::metal_recommended_max_working_set()
        }

        fn metal_recommended_max_working_set() -> Option<u64> {
            use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};

            let device = MTLCreateSystemDefaultDevice()?;
            let bytes = device.recommendedMaxWorkingSetSize();
            Some(bytes / (1024 * 1024))
        }
    }

    impl ResourceBackend for MacosBackend {
        fn read_memory(&self) -> Option<MemoryReading> {
            let (available_mb, _used_mb, total_mb) = self.vm_stats()?;
            let swap_used_mb = self.swap_used_mb();
            let native = Self::native_pressure();
            let gpu = Self::gpu_available_mb();

            Some(MemoryReading {
                mem_available_mb: available_mb,
                mem_total_mb: total_mb,
                swap_used_mb,
                native_pressure: native,
                gpu_available_mb: gpu,
            })
        }
    }
}

// ── Linux backend ──────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::fs;

    pub struct LinuxBackend;

    impl LinuxBackend {
        pub fn new() -> Self {
            info!("linux native resource backend initialised");
            Self
        }

        fn parse_meminfo() -> Option<(u64, u64, u64, u64)> {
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

            let mem_total_kb = parse_kb("MemTotal:");
            let mem_available_kb = parse_kb("MemAvailable:");
            let swap_total_kb = parse_kb("SwapTotal:");
            let swap_free_kb = parse_kb("SwapFree:");

            Some((
                mem_available_kb / 1024,
                mem_total_kb / 1024,
                swap_total_kb.saturating_sub(swap_free_kb) / 1024,
                mem_total_kb / 1024,
            ))
        }

        /// Read PSI (Pressure Stall Information) from /proc/pressure/memory.
        /// Returns pressure level based on the "some" avg10 value.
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

        /// Try nvidia-smi for GPU memory.
        fn gpu_available_mb() -> Option<u64> {
            let output = std::process::Command::new("nvidia-smi")
                .args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
                .output()
                .ok()?;

            if !output.status.success() {
                return None;
            }

            String::from_utf8_lossy(&output.stdout)
                .trim()
                .lines()
                .next()
                .and_then(|v| v.trim().parse::<u64>().ok())
        }
    }

    impl ResourceBackend for LinuxBackend {
        fn read_memory(&self) -> Option<MemoryReading> {
            let (mem_available_mb, mem_total_mb, swap_used_mb, _) = Self::parse_meminfo()?;
            let native = Self::psi_pressure();
            let gpu = Self::gpu_available_mb();

            Some(MemoryReading {
                mem_available_mb,
                mem_total_mb,
                swap_used_mb,
                native_pressure: native,
                gpu_available_mb: gpu,
            })
        }
    }
}

// ── Fallback backend ───────────────────────────────────────────────────

/// Conservative fallback for unsupported platforms.
pub struct FallbackBackend;

impl ResourceBackend for FallbackBackend {
    fn read_memory(&self) -> Option<MemoryReading> {
        None
    }
}

// ── Platform selection ─────────────────────────────────────────────────

fn default_backend() -> Box<dyn ResourceBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacosBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxBackend::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        warn!("no native resource backend for this platform, using conservative defaults");
        Box::new(FallbackBackend)
    }
}

// ── Resource monitor ───────────────────────────────────────────────────

/// Number of consecutive samples the pressure must remain at a new level
/// before the transition is accepted. Prevents flapping between levels.
const HYSTERESIS_COUNT: u32 = 2;

/// Background resource monitor that periodically samples host state.
pub struct ResourceMonitor {
    snapshot: Arc<RwLock<ResourceSnapshot>>,
    thresholds: ResourceThresholds,
    backend: Box<dyn ResourceBackend>,
    pending_level: RwLock<Option<PressureLevel>>,
    pending_count: RwLock<u32>,
}

impl ResourceMonitor {
    pub fn new(thresholds: ResourceThresholds) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ResourceSnapshot::default())),
            thresholds,
            backend: default_backend(),
            pending_level: RwLock::new(None),
            pending_count: RwLock::new(0),
        }
    }

    /// Build with a custom backend (useful for testing).
    pub fn with_backend(thresholds: ResourceThresholds, backend: Box<dyn ResourceBackend>) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ResourceSnapshot::default())),
            thresholds,
            backend,
            pending_level: RwLock::new(None),
            pending_count: RwLock::new(0),
        }
    }

    /// Get a shared reference to the latest snapshot.
    pub fn snapshot_handle(&self) -> Arc<RwLock<ResourceSnapshot>> {
        self.snapshot.clone()
    }

    /// Take a single sample and update the snapshot.
    pub fn sample(&self) {
        let reading = match self.backend.read_memory() {
            Some(r) => r,
            None => {
                warn!("resource backend returned no data, using conservative defaults");
                MemoryReading {
                    mem_available_mb: 8192,
                    mem_total_mb: 16384,
                    swap_used_mb: 0,
                    native_pressure: None,
                    gpu_available_mb: None,
                }
            }
        };

        let prev_swap = { self.snapshot.read().swap_used_mb };
        let swap_delta = reading.swap_used_mb as i64 - prev_swap as i64;

        let raw_level = self.compute_pressure(
            reading.mem_available_mb,
            swap_delta,
            reading.native_pressure,
        );

        // Apply hysteresis: only change the pressure level after HYSTERESIS_COUNT
        // consecutive samples at the new level. Escalation (toward Red) is always
        // instant to protect the machine.
        let current_level = self.snapshot.read().pressure_level;
        let pressure_level = if raw_level != current_level {
            if raw_level as u8 > current_level as u8 {
                // Escalation is always instant
                *self.pending_level.write() = None;
                *self.pending_count.write() = 0;
                raw_level
            } else {
                // De-escalation requires hysteresis
                let mut pending = self.pending_level.write();
                let mut count = self.pending_count.write();
                if *pending == Some(raw_level) {
                    *count += 1;
                    if *count >= HYSTERESIS_COUNT {
                        *pending = None;
                        *count = 0;
                        raw_level
                    } else {
                        current_level
                    }
                } else {
                    *pending = Some(raw_level);
                    *count = 1;
                    current_level
                }
            }
        } else {
            *self.pending_level.write() = None;
            *self.pending_count.write() = 0;
            raw_level
        };

        let mut snap = self.snapshot.write();
        snap.captured_at = chrono::Utc::now().to_rfc3339();
        snap.mem_available_mb = reading.mem_available_mb;
        snap.mem_total_mb = reading.mem_total_mb;
        snap.swap_used_mb = reading.swap_used_mb;
        snap.swap_delta_mb = swap_delta;
        snap.pressure_level = pressure_level;
        snap.native_pressure = reading.native_pressure;
        snap.gpu_available_mb = reading.gpu_available_mb;
    }

    fn compute_pressure(
        &self,
        mem_available_mb: u64,
        swap_delta_mb: i64,
        native: Option<PressureLevel>,
    ) -> PressureLevel {
        // If the OS says Red, trust it immediately — macOS jetsam can kill
        // processes before our thresholds trigger.
        if native == Some(PressureLevel::Red) {
            return PressureLevel::Red;
        }

        if mem_available_mb < self.thresholds.red_mem_available_mb {
            return PressureLevel::Red;
        }

        // Native Yellow is authoritative — the OS has better visibility
        // into compressed memory, file cache reclaimability, etc.
        if native == Some(PressureLevel::Yellow) {
            return PressureLevel::Yellow;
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
        fn read_memory(&self) -> Option<MemoryReading> {
            Some(MemoryReading {
                mem_available_mb: self.mem_available_mb,
                mem_total_mb: 16384,
                swap_used_mb: self.swap_used_mb,
                native_pressure: None,
                gpu_available_mb: None,
            })
        }
    }

    struct FailingBackend;

    impl ResourceBackend for FailingBackend {
        fn read_memory(&self) -> Option<MemoryReading> {
            None
        }
    }

    struct NativePressureBackend {
        mem_available_mb: u64,
        swap_used_mb: u64,
        native: Option<PressureLevel>,
    }

    impl ResourceBackend for NativePressureBackend {
        fn read_memory(&self) -> Option<MemoryReading> {
            Some(MemoryReading {
                mem_available_mb: self.mem_available_mb,
                mem_total_mb: 16384,
                swap_used_mb: self.swap_used_mb,
                native_pressure: self.native,
                gpu_available_mb: None,
            })
        }
    }

    #[test]
    fn pressure_green_when_plenty() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(8000, 0, None);
        assert_eq!(level, PressureLevel::Green);
    }

    #[test]
    fn pressure_yellow_on_low_mem() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 1500,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(1500, 0, None);
        assert_eq!(level, PressureLevel::Yellow);
    }

    #[test]
    fn pressure_yellow_on_swap_rising() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 4000,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(4000, 150, None);
        assert_eq!(level, PressureLevel::Yellow);
    }

    #[test]
    fn pressure_red_on_critical_mem() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 500,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(500, 0, None);
        assert_eq!(level, PressureLevel::Red);
    }

    #[test]
    fn native_red_overrides_green_thresholds() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(8000, 0, Some(PressureLevel::Red));
        assert_eq!(level, PressureLevel::Red);
    }

    #[test]
    fn native_yellow_overrides_green_thresholds() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(8000, 0, Some(PressureLevel::Yellow));
        assert_eq!(level, PressureLevel::Yellow);
    }

    #[test]
    fn native_green_does_not_override_threshold_yellow() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(MockBackend {
                mem_available_mb: 1500,
                swap_used_mb: 0,
            }),
        );
        let level = mon.compute_pressure(1500, 0, Some(PressureLevel::Green));
        assert_eq!(level, PressureLevel::Yellow);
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

    #[test]
    fn hysteresis_prevents_deescalation_flapping() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(NativePressureBackend {
                mem_available_mb: 500,
                swap_used_mb: 0,
                native: Some(PressureLevel::Red),
            }),
        );

        // First sample: Green → Red (escalation is instant)
        mon.sample();
        assert_eq!(mon.snapshot.read().pressure_level, PressureLevel::Red);

        // Now switch backend to report Green
        let mon2 = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(NativePressureBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
                native: Some(PressureLevel::Green),
            }),
        );
        {
            let mut snap = mon2.snapshot.write();
            snap.pressure_level = PressureLevel::Red;
        }

        // First Green sample: still Red (hysteresis)
        mon2.sample();
        assert_eq!(mon2.snapshot.read().pressure_level, PressureLevel::Red);

        // Second Green sample: now transitions to Green
        mon2.sample();
        assert_eq!(mon2.snapshot.read().pressure_level, PressureLevel::Green);
    }

    #[test]
    fn escalation_is_always_instant() {
        let mon = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(NativePressureBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
                native: Some(PressureLevel::Green),
            }),
        );

        mon.sample();
        assert_eq!(mon.snapshot.read().pressure_level, PressureLevel::Green);

        // Switch to Red
        let mon2 = ResourceMonitor::with_backend(
            ResourceThresholds::default(),
            Box::new(NativePressureBackend {
                mem_available_mb: 8000,
                swap_used_mb: 0,
                native: Some(PressureLevel::Red),
            }),
        );

        // Green → Red: instant, no hysteresis
        mon2.sample();
        assert_eq!(mon2.snapshot.read().pressure_level, PressureLevel::Red);
    }

    #[test]
    fn snapshot_includes_gpu_and_native_fields() {
        let snap = ResourceSnapshot::default();
        assert!(snap.native_pressure.is_none());
        assert!(snap.gpu_available_mb.is_none());
        assert_eq!(snap.mem_total_mb, 0);
    }
}
