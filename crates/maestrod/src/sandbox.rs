//! Resource sandbox — keeps the host system responsive during heavy inference.
//!
//! When a large model is running, the inference engine process can saturate
//! all available CPU, starving `maestrod`'s HTTP server and the TUI.
//! This module lowers the engine's OS scheduling priority (`nice` value) while
//! a request is in flight, then restores it when idle.
//!
//! The sandbox is **engine-agnostic**: it finds whichever process is listening
//! on the port derived from the configured `engine.base_url`, regardless of
//! whether that is Ollama, llama.cpp, or any other backend.
//!
//! ## Platform support
//! - **macOS / Linux**: `setpriority(PRIO_PROCESS, pid, nice)` via libc.
//! - Process discovery: `lsof -ti TCP:PORT` (primary), `/proc/net/tcp` (Linux fallback).
//!
//! All operations fail gracefully — if the engine process cannot be found or
//! reniced, Maestro continues normally.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tracing::{debug, warn};

// ── Public API ───────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct ResourceSandbox {
    inner: Arc<Inner>,
}

struct Inner {
    /// Port the configured engine backend is listening on.
    engine_port: u16,
    nice_active: i32,
    nice_idle: i32,
    /// Last-known PID of the engine process (0 = unknown / not yet resolved).
    cached_pid: AtomicU32,
}

impl ResourceSandbox {
    /// Create a sandbox for the engine at `base_url`.
    /// The port is parsed from the URL; `nice_active` is applied while requests
    /// are in flight and `nice_idle` when the engine goes back to idle.
    pub fn new(engine_base_url: &str, nice_active: i32, nice_idle: i32) -> Self {
        let engine_port = parse_port(engine_base_url).unwrap_or(8080);
        Self {
            inner: Arc::new(Inner {
                engine_port,
                nice_active,
                nice_idle,
                cached_pid: AtomicU32::new(0),
            }),
        }
    }

    /// Lower the engine's CPU scheduling priority.
    /// Call this when a request is admitted to the scheduler.
    pub fn throttle(&self) {
        if self.inner.nice_active == 0 {
            return;
        }
        if let Some(pid) = self.resolve_pid() {
            set_nice(pid, self.inner.nice_active);
            debug!(
                pid,
                nice = self.inner.nice_active,
                "sandbox: throttled inference engine"
            );
        }
    }

    /// Restore the engine's CPU scheduling priority.
    /// Call this when all in-flight requests have completed.
    pub fn restore(&self) {
        if self.inner.nice_idle == 0 {
            return;
        }
        if let Some(pid) = self.resolve_pid() {
            set_nice(pid, self.inner.nice_idle);
            debug!(
                pid,
                nice = self.inner.nice_idle,
                "sandbox: restored inference engine priority"
            );
        }
    }

    // ── Internal helpers ────────────────────────────────────────────────

    fn resolve_pid(&self) -> Option<u32> {
        let cached = self.inner.cached_pid.load(Ordering::Relaxed);
        if cached != 0 && pid_alive(cached) {
            return Some(cached);
        }
        // PID unknown or stale — re-discover from the listening port.
        let pid = find_pid_by_port(self.inner.engine_port)?;
        self.inner.cached_pid.store(pid, Ordering::Relaxed);
        Some(pid)
    }
}

// ── OS helpers ───────────────────────────────────────────────────────────

/// Parse the port number from a URL such as `http://127.0.0.1:8080`.
fn parse_port(url: &str) -> Option<u16> {
    url.split(':')
        .next_back()?
        .trim_end_matches('/')
        .parse()
        .ok()
}

/// Returns true if the process is still alive (best-effort, fails open).
fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // kill(pid, 0) succeeds (returns 0) if the process exists.
        let ret = unsafe { libc::kill(pid as libc::pid_t, 0) };
        ret == 0
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Find the PID of the process listening on `port`.
/// Uses `lsof -ti TCP:PORT` on macOS/Linux with a `/proc/net/tcp` fallback
/// on Linux.
fn find_pid_by_port(port: u16) -> Option<u32> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("lsof")
            .args(["-ti", &format!("TCP:{}", port)])
            .output()
            .ok()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(pid) = stdout
            .trim()
            .lines()
            .find_map(|l| l.trim().parse::<u32>().ok())
        {
            return Some(pid);
        }

        #[cfg(target_os = "linux")]
        if let Some(pid) = linux_find_pid_by_port(port) {
            return Some(pid);
        }

        None
    }
    #[cfg(not(unix))]
    {
        let _ = port;
        None
    }
}

/// Linux fallback: resolve port → inode via `/proc/net/tcp`, then
/// inode → PID by scanning `/proc/*/fd`.
#[cfg(target_os = "linux")]
fn linux_find_pid_by_port(port: u16) -> Option<u32> {
    use std::fs;
    let hex_port = format!("{:04X}", port);
    let tcp = fs::read_to_string("/proc/net/tcp").ok()?;
    let inode = tcp.lines().skip(1).find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            return None;
        }
        if cols[1].ends_with(&format!(":{}", hex_port)) {
            cols[9].parse::<u64>().ok()
        } else {
            None
        }
    })?;

    let procs = fs::read_dir("/proc").ok()?;
    for entry in procs.flatten() {
        let pid: u32 = entry.file_name().to_string_lossy().parse().ok()?;
        let fd_dir = format!("/proc/{}/fd", pid);
        if let Ok(fds) = fs::read_dir(&fd_dir) {
            for fd in fds.flatten() {
                if let Ok(target) = fs::read_link(fd.path()) {
                    if target
                        .to_string_lossy()
                        .contains(&format!("socket:[{}]", inode))
                    {
                        return Some(pid);
                    }
                }
            }
        }
    }
    None
}

/// Apply a `nice` value to `pid`.  Silently ignores permission errors — it is
/// normal for the engine to run as a different OS user (e.g. Ollama as a
/// system service), in which case we simply can't renice it.
/// macOS returns EACCES (13); Linux returns EPERM (1); both are suppressed.
fn set_nice(pid: u32, nice_value: i32) {
    #[cfg(unix)]
    {
        let ret = unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice_value) };
        if ret != 0 {
            let err = std::io::Error::last_os_error();
            let is_permission_err = matches!(
                err.raw_os_error(),
                Some(libc::EPERM) | Some(libc::EACCES)
            );
            if !is_permission_err {
                warn!(pid, nice_value, ?err, "sandbox: setpriority failed");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, nice_value);
    }
}
