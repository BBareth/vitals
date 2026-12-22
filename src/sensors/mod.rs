//! Sensor aggregation.
//!
//! Everything here works from an unprivileged process. The one exception is
//! CPU package temperature, which needs MSR access and therefore arrives via
//! the optional `bridge` module if the user runs HWiNFO or LibreHardwareMonitor.

pub mod bridge;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod mem;
pub mod net;
pub mod pdh;

use crate::config::Config;
use bridge::{Bridge, BridgeSource};
use cpu::{CoreKind, CpuReader, CpuStats};
use disk::{DiskReader, DiskStats, DriveInfo};
use gpu::{GpuInfo, GpuReader, GpuSettings, GpuStats};
use mem::MemStats;
use net::{NetReader, NetStats};

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cpu: CpuStats,
    pub mem: MemStats,
    pub gpu: Option<GpuStats>,
    /// The adapter the GPU numbers come from.
    pub gpu_info: Option<GpuInfo>,
    /// CPU model, e.g. "AMD Ryzen 7 7800X3D 8-Core Processor".
    pub cpu_name: String,
    pub disk: DiskStats,
    pub net: NetStats,
    pub bridge_source: BridgeSource,
    /// Which sensor the CPU temperature came from, e.g. "CPU Package".
    pub cpu_temp_label: Option<String>,
    pub board_temp_c: Option<f32>,
    /// Why the GPU panel is empty, when it is.
    pub gpu_error: Option<String>,
}

pub struct Sensors {
    cpu: CpuReader,
    pub gpu: GpuReader,
    disk: DiskReader,
    net: NetReader,
    bridge: Bridge,
    cpu_name: String,
    /// Drive health is slow to change and the IOCTL costs more than the other
    /// reads, so it is refreshed every Nth tick rather than every tick.
    disk_divider: u32,
    tick: u32,
    last_disk: DiskStats,
}

impl Sensors {
    pub fn new(cfg: &Config) -> Self {
        Self {
            cpu: CpuReader::new(),
            gpu: GpuReader::new(gpu_settings(cfg)),
            disk: DiskReader::new(),
            net: NetReader::new(),
            bridge: Bridge::start(&cfg.bridge),
            cpu_name: cpu::model_name().unwrap_or_default(),
            disk_divider: 5,
            tick: 0,
            last_disk: DiskStats::default(),
        }
    }

    /// Applies settings from a reloaded config to the workers that outlive a
    /// sample. GpuReader and Bridge both no-op when their own settings did
    /// not change.
    pub fn configure(&mut self, cfg: &Config) {
        self.gpu.configure(gpu_settings(cfg));
        self.bridge.configure(&cfg.bridge);
    }

    pub fn sample(&mut self) -> Snapshot {
        let mut cpu = self.cpu.read();
        let b = self.bridge.snapshot();
        cpu.temp_c = b.cpu_temp_c;

        let disk = if self.tick.is_multiple_of(self.disk_divider) {
            self.last_disk = self.disk.read();
            self.last_disk.clone()
        } else {
            // Throughput still needs a fresh PDH collection every tick; only
            // the per-drive SMART reads are throttled.
            let mut d = self.disk.read_throughput_only();
            d.drives = self.last_disk.drives.clone();
            d
        };
        self.tick = self.tick.wrapping_add(1);

        let mut gpu = self.gpu.read();
        // Some drivers keep their temperature to themselves; HWiNFO or
        // LibreHardwareMonitor usually have it.
        if let Some(g) = gpu.as_mut()
            && g.temp_c.is_none()
        {
            g.temp_c = b.gpu_temp_c;
        }
        Snapshot {
            cpu,
            mem: mem::read(),
            gpu_error: if gpu.is_none() { self.gpu.status() } else { None },
            gpu,
            gpu_info: self.gpu.info(),
            cpu_name: self.cpu_name.clone(),
            disk,
            net: self.net.read(),
            bridge_source: b.source,
            cpu_temp_label: b.cpu_temp_label.clone(),
            board_temp_c: b.mobo_temp_c,
        }
    }
}

/// What the GPU helper should read, from the config file.
pub fn gpu_settings(cfg: &Config) -> GpuSettings {
    GpuSettings {
        enabled: cfg.panels.gpu,
        source: cfg.gpu.source.trim().to_ascii_lowercase(),
        adapter: cfg.gpu.adapter.trim().to_string(),
        interval_ms: cfg.update.interval_ms,
    }
}

impl Snapshot {
    /// Fixed, plausible readings for `--preview`, so a theme can be judged
    /// without waiting for real load, and screenshots are reproducible.
    pub fn sample() -> Self {
        const GB: u64 = 1 << 30;
        let threads: Vec<f32> =
            [62.0, 18.0, 44.0, 9.0, 71.0, 25.0, 33.0, 12.0, 48.0, 6.0, 57.0, 21.0, 15.0, 39.0, 8.0, 27.0].to_vec();
        Snapshot {
            cpu: CpuStats {
                total: 37.0,
                thread_kind: vec![CoreKind::Performance; threads.len()],
                per_thread: threads,
                clock_mhz: 5040.0,
                temp_c: Some(64.0),
            },
            mem: mem::MemStats {
                used_bytes: 15 * GB + GB / 5,
                total_bytes: 32 * GB,
                percent: 47.0,
                commit_bytes: 0,
                commit_limit_bytes: 0,
            },
            gpu: Some(GpuStats {
                util_percent: 58.0,
                temp_c: Some(61.0),
                mem_used_bytes: 6 * GB + GB / 10,
                mem_total_bytes: 16 * GB,
                mem_percent: 38.1,
                power_w: Some(212.0),
                power_limit_w: Some(320.0),
                power_percent: None,
                core_clock_mhz: Some(2610),
                fan_percent: Some(42.0),
                fan_rpm: None,
            }),
            gpu_info: Some(GpuInfo {
                backend: "wddm".into(),
                vendor: "amd".into(),
                name: "AMD Radeon RX 7800 XT".into(),
            }),
            cpu_name: "AMD Ryzen 7 7800X3D 8-Core Processor".into(),
            disk: DiskStats {
                drives: vec![
                    DriveInfo { model: "Samsung SSD 990 PRO 2TB".into(), temp_c: Some(41.0), wear_percent: Some(1) },
                    DriveInfo { model: "WD_BLACK SN850X 2000GB".into(), temp_c: Some(38.0), wear_percent: Some(3) },
                ],
                read_bps: 0.0,
                write_bps: 0.0,
                busy_percent: 4.0,
            },
            net: NetStats { down_bps: 12_400_000.0, up_bps: 1_100_000.0 },
            bridge_source: BridgeSource::Lhm,
            cpu_temp_label: Some("Core (Tctl/Tdie)".into()),
            board_temp_c: Some(34.0),
            gpu_error: None,
        }
    }
}

/// Formats a byte count with a binary-prefix unit, e.g. "12.4 GB".
pub fn fmt_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.1} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.0} MB", b / (KB * KB))
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats a per-second rate. Network speeds read more naturally in decimal
/// units, matching how link speeds are quoted.
pub fn fmt_rate(bytes_per_sec: f64) -> String {
    let b = bytes_per_sec.max(0.0);
    if b >= 1_000_000_000.0 {
        format!("{:.2} GB/s", b / 1_000_000_000.0)
    } else if b >= 1_000_000.0 {
        format!("{:.1} MB/s", b / 1_000_000.0)
    } else if b >= 1_000.0 {
        format!("{:.0} KB/s", b / 1_000.0)
    } else {
        format!("{b:.0} B/s")
    }
}
