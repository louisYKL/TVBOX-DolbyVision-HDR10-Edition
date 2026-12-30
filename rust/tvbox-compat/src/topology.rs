//! Hardware-aware concurrency topology supporting 1..=128 logical threads
//! across both 32-bit (`armeabi-v7a`) and 64-bit (`arm64-v8a`) devices.
//!
//! Computes concurrency ceilings and compact per-thread stack sizes. These are
//! admission limits, NOT proof of 128-core throughput or a measured RSS budget;
//! busy CPU workloads, runtime counts and I/O must be validated separately.

use std::thread;

/// Maximum logical threads automatically supported and utilized by TVBox.
pub const MAX_SUPPORTED_THREADS: usize = 128;

/// Compact worker stack size on 32-bit targets (256 KiB) to conserve VA space.
pub const STACK_SIZE_32BIT: usize = 256 * 1024;
/// Compact worker stack size on 64-bit targets (512 KiB) to minimize RSS overhead.
pub const STACK_SIZE_64BIT: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceTopology {
    /// Detected (or injected) logical CPU count clamped to `1..=128`.
    pub logical_cores: usize,
    /// True on 64-bit architectures (`arm64-v8a`, `x86_64`), false on 32-bit (`armeabi-v7a`).
    pub is_64bit: bool,
    /// Compact stack size for worker threads.
    pub worker_stack_bytes: usize,
    /// Multi-core CPU worker pool size (parsing, DOM, regex, crypto, hashing).
    pub cpu_workers: usize,
    /// Multi-threaded network I/O worker count for parallel cross-source fetching.
    pub network_workers: usize,
    /// Bounded script scheduler worker count.
    pub compat_workers: usize,
    /// QuickJS isolated runtime concurrency cap (each runtime capped at 16 MiB).
    pub quickjs_workers: usize,
    /// Python/Pyramid isolated subprocess concurrency cap.
    pub python_workers: usize,
    /// Local 9978 management / Range proxy HTTP server worker count.
    pub local_server_workers: usize,
}

impl DeviceTopology {
    /// Detect the current device's logical CPU count (clamped to `1..=128`) and
    /// architecture pointer width.
    pub fn detect() -> Self {
        let cores = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self::for_arch(cores, cfg!(target_pointer_width = "64"))
    }

    /// Compute a deterministic topology for a given core count and pointer width.
    pub fn for_arch(cores: usize, is_64bit: bool) -> Self {
        let logical_cores = cores.clamp(1, MAX_SUPPORTED_THREADS);
        let worker_stack_bytes = if is_64bit {
            STACK_SIZE_64BIT
        } else {
            STACK_SIZE_32BIT
        };

        // Reserve 1 core for UI/video render on multi-core devices; single-core runs
        // foreground work inline without spawning background workers.
        let usable = logical_cores.saturating_sub(1);

        let (
            cpu_workers,
            network_workers,
            compat_workers,
            quickjs_workers,
            python_workers,
            local_server_workers,
        ) = if is_64bit {
            // Network requests are I/O bound. Keep a small bounded fanout so a
            // high core count does not create dozens of 512 KiB stacks for one search.
            // Cap native workers to avoid retaining one large stack per logical
            // core on high-end hosts while still saturating common TV SoCs.
            let cpu = usable.min(16);
            let net = (logical_cores.saturating_mul(2)).clamp(2, 16);
            // Script engines retain their memory/process ceilings even on a
            // 128-core device; native parsing/crypto work scales in the CPU pool.
            let compat = usable.min(3);
            let qjs = usable.min(3);
            let py = usable.min(2);
            let local = logical_cores.clamp(2, 16);
            (cpu, net, compat, qjs, py, local)
        } else {
            // 32-bit (armeabi-v7a): protect 3–4 GiB VA space and ~160 MiB RSS target,
            // while still utilizing all cores of 4/8/16+ core ARMv7 hardware.
            let cpu = usable.min(16);
            // ARM32 has a tighter virtual address budget and uses fewer I/O workers.
            let net = (logical_cores.saturating_mul(2)).clamp(2, 8);
            let compat = usable.min(3);
            // Keep QuickJS <= 3 (<= 48 MiB) and Python <= 2 on 32-bit.
            let qjs = usable.min(3);
            let py = usable.min(2);
            let local = logical_cores.clamp(2, 8);
            (cpu, net, compat, qjs, py, local)
        };

        Self {
            logical_cores,
            is_64bit,
            worker_stack_bytes,
            cpu_workers,
            network_workers,
            compat_workers,
            quickjs_workers,
            python_workers,
            local_server_workers,
        }
    }

    /// Build a `std::thread::Builder` preconfigured with this topology's compact stack size.
    pub fn thread_builder(&self, name: String) -> thread::Builder {
        thread::Builder::new()
            .name(name)
            .stack_size(self.worker_stack_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_across_1_to_128_threads_on_64bit_and_clamps_above_128() {
        let single = DeviceTopology::for_arch(1, true);
        assert_eq!(single.logical_cores, 1);
        assert_eq!(single.cpu_workers, 0);
        assert_eq!(single.compat_workers, 0);
        assert_eq!(single.network_workers, 2);

        let quad = DeviceTopology::for_arch(4, true);
        assert_eq!(quad.cpu_workers, 3);
        assert_eq!(quad.network_workers, 8);
        assert_eq!(quad.quickjs_workers, 3);
        assert_eq!(quad.python_workers, 2);

        let many = DeviceTopology::for_arch(128, true);
        assert_eq!(many.logical_cores, 128);
        assert_eq!(many.cpu_workers, 16);
        assert_eq!(many.compat_workers, 3);
        assert_eq!(many.network_workers, 16);
        assert_eq!(many.quickjs_workers, 3);
        assert_eq!(many.python_workers, 2);
        assert_eq!(many.worker_stack_bytes, STACK_SIZE_64BIT);

        let over = DeviceTopology::for_arch(256, true);
        assert_eq!(over.logical_cores, MAX_SUPPORTED_THREADS);
        assert_eq!(over.network_workers, 16);
    }

    #[test]
    fn script_limits_match_runtime_caps_on_every_supported_topology() {
        for cores in 0..=256 {
            for wide in [false, true] {
                let topology = DeviceTopology::for_arch(cores, wide);
                let limits = crate::SchedulerLimits::from_topology(topology);
                assert!(limits.quickjs_workers <= 3);
                assert!(limits.python_workers <= crate::MAX_PYTHON_WORKERS);
                assert!(limits.worker_count <= 3);
                assert!(topology.cpu_workers <= 16);
                assert!(topology.network_workers <= MAX_SUPPORTED_THREADS);
            }
        }
    }

    #[test]
    fn stays_memory_safe_on_32bit_across_all_core_counts() {
        let octa32 = DeviceTopology::for_arch(8, false);
        assert_eq!(octa32.cpu_workers, 7);
        assert_eq!(octa32.network_workers, 8);
        assert_eq!(octa32.quickjs_workers, 3);
        assert_eq!(octa32.python_workers, 2);
        assert_eq!(octa32.worker_stack_bytes, STACK_SIZE_32BIT);

        let many32 = DeviceTopology::for_arch(128, false);
        assert_eq!(many32.logical_cores, 128);
        assert_eq!(many32.cpu_workers, 16);
        assert_eq!(many32.network_workers, 8);
        assert_eq!(many32.quickjs_workers, 3);
        assert_eq!(many32.python_workers, 2);
    }
}
