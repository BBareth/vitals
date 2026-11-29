//! GPU telemetry for any vendor.
//!
//! Two backends feed the same panel:
//!
//! - **NVML** (`nvml.dll`, ships with the NVIDIA driver): load, temperature,
//!   VRAM, clock, power in watts against the board limit, and fan.
//! - **WDDM** (the Windows display driver model, the same kernel interface Task
//!   Manager reads): load, VRAM, and wherever the driver reports them,
//!   temperature, clock, power as a share of the limit, and fan speed. It works
//!   for AMD, Intel and NVIDIA alike and needs nothing installed.
//!
//! Neither runs inside the overlay. A driver install or update swaps the
//! driver underneath any process that has it loaded, and NVML then faults with
//! c0000005 inside `nvml.dll` on its next call: a fault in a foreign DLL that no
//! process survives. So `vitals.exe --gpu-helper` owns the GPU and streams one
//! text line per sample over a pipe. If the helper dies, hangs or loses the
//! device, the supervisor here shows the GPU as restarting and starts a fresh
//! helper, which loads whatever driver is installed by then. WDDM queries go
//! to the kernel rather than a vendor DLL, but they run in the helper too, so
//! both backends share one tested path.

mod helper;
mod wddm;

use std::io::{BufRead, BufReader};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::diag;

pub use helper::helper_main;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuStats {
    pub util_percent: f32,
    pub temp_c: Option<f32>,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub mem_percent: f32,
    /// Board power in watts (NVML).
    pub power_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    /// Power as a share of the limit, for drivers that report no watts (WDDM).
    pub power_percent: Option<f32>,
    pub core_clock_mhz: Option<u32>,
    pub fan_percent: Option<f32>,
    pub fan_rpm: Option<u32>,
}

/// Which GPU the helper is reading and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuInfo {
    /// `nvml` or `wddm`.
    pub backend: String,
    /// `nvidia`, `amd`, `intel` or `other`.
    pub vendor: String,
    pub name: String,
}

/// What the helper should read. Changing any of it restarts the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuSettings {
    /// False when the GPU section is switched off: no helper runs at all.
    pub enabled: bool,
    /// `auto`, `nvml`, `wddm` or `none`.
    pub source: String,
    /// Empty for automatic, a 1-based number, or part of the adapter's name.
    pub adapter: String,
    pub interval_ms: u64,
}

/// Command-line switch that turns vitals.exe into the GPU helper.
pub const HELPER_ARG: &str = "--gpu-helper";

/// Helper exit codes, so the supervisor can tell a missing GPU from a crash.
const EXIT_INIT_FAILED: i32 = 2;
const EXIT_DEVICE_LOST: i32 = 3;

/// Consecutive failed device reads before the helper gives up and exits, so the
/// next one re-initialises from scratch.
const MAX_DEVICE_FAILURES: u32 = 3;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// Overlay side
// ---------------------------------------------------------------------------

struct Shared {
    stats: Option<GpuStats>,
    info: Option<GpuInfo>,
    /// When the last sample arrived.
    sample_at: Option<Instant>,
    /// Last sign of life from the current helper (spawn or any line).
    alive_at: Instant,
    /// Why there are no stats, shown in the panel.
    status: Option<String>,
    child: Option<Child>,
    /// Earliest time the supervisor may start the next helper.
    next_spawn: Instant,
    backoff: Duration,
    settings: GpuSettings,
    /// Bumped by `restart`. A helper started under an older generation is
    /// killed, and its exit is logged as requested rather than as a failure.
    restart_gen: u64,
}

impl Shared {
    fn active(&self) -> bool {
        self.settings.enabled && self.settings.source != "none"
    }
}

pub struct GpuReader {
    shared: Arc<Mutex<Shared>>,
}

impl GpuReader {
    pub fn new(mut settings: GpuSettings) -> Self {
        settings.interval_ms = settings.interval_ms.max(200);
        let now = Instant::now();
        let shared = Arc::new(Mutex::new(Shared {
            stats: None,
            info: None,
            sample_at: None,
            alive_at: now,
            status: Some("starting".into()),
            child: None,
            next_spawn: now,
            backoff: Duration::from_secs(1),
            settings,
            restart_gen: 0,
        }));
        let job = KillOnCloseJob::new();
        let sup = Arc::clone(&shared);
        let spawned = std::thread::Builder::new().name("vitals-gpu".into()).spawn(move || supervise(sup, job));
        if let Err(e) = spawned
            && let Ok(mut g) = shared.lock()
        {
            g.status = Some(format!("no GPU thread: {e}"));
        }

        // Wait briefly for the first sample, so the first frame shows real GPU
        // numbers instead of a "starting" placeholder.
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            let ready = shared
                .lock()
                .map(|g| !g.active() || g.sample_at.is_some() || g.status.as_deref() != Some("starting"))
                .unwrap_or(true);
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        Self { shared }
    }

    pub fn read(&self) -> Option<GpuStats> {
        let mut g = self.shared.lock().ok()?;
        let interval = Duration::from_millis(g.settings.interval_ms);
        let stale_after = (interval * 3).max(Duration::from_secs(3));
        let hung_after = (interval * 5).max(Duration::from_secs(10));

        // A driver call that blocks forever (seen when the driver is half
        // installed) would leave the panel frozen; kill the helper instead.
        if g.child.is_some() && g.alive_at.elapsed() > hung_after {
            diag::log(&format!("GPU helper silent for {}s; killing it", g.alive_at.elapsed().as_secs()));
            if let Some(c) = g.child.as_mut() {
                let _ = c.kill();
            }
            g.alive_at = Instant::now();
        }

        match g.sample_at {
            Some(t) if t.elapsed() <= stale_after => g.stats.clone(),
            _ => None,
        }
    }

    /// The adapter being read, once the helper has said.
    pub fn info(&self) -> Option<GpuInfo> {
        self.shared.lock().ok()?.info.clone()
    }

    /// Why the GPU panel is empty, when it is.
    pub fn status(&self) -> Option<String> {
        let g = self.shared.lock().ok()?;
        if !g.active() {
            return Some("off".into());
        }
        if g.sample_at.is_some_and(|t| t.elapsed() <= Duration::from_secs(3)) {
            return None;
        }
        Some(g.status.clone().unwrap_or_else(|| "restarting".into()))
    }

    /// Called when a display adapter appears or disappears, which is what a
    /// driver install looks like from user mode. The running helper still has
    /// the old driver mapped, so it is stopped before its next poll and a new
    /// one starts once the new driver has had a moment to come up.
    pub fn restart(&self, reason: &str) {
        if let Ok(mut g) = self.shared.lock() {
            if !g.active() {
                return;
            }
            diag::log(&format!("GPU helper restart: {reason}"));
            restart_locked(&mut g, Duration::from_secs(3));
        }
    }

    /// Applies new settings from the config file. Anything that changes what
    /// the helper reads restarts it straight away.
    pub fn configure(&self, mut settings: GpuSettings) {
        settings.interval_ms = settings.interval_ms.max(200);
        let Ok(mut g) = self.shared.lock() else { return };
        if g.settings == settings {
            return;
        }
        g.settings = settings;
        if g.active() {
            diag::log("GPU helper restart: settings changed");
            restart_locked(&mut g, Duration::ZERO);
        } else {
            g.restart_gen += 1;
            if let Some(c) = g.child.as_mut() {
                let _ = c.kill();
            }
            g.stats = None;
            g.sample_at = None;
        }
    }
}

fn restart_locked(g: &mut Shared, delay: Duration) {
    g.restart_gen += 1;
    if let Some(c) = g.child.as_mut() {
        let _ = c.kill();
    }
    g.stats = None;
    g.sample_at = None;
    g.status = Some("restarting".into());
    g.backoff = Duration::from_secs(1);
    g.next_spawn = Instant::now() + delay;
}

impl Drop for GpuReader {
    fn drop(&mut self) {
        if let Ok(mut g) = self.shared.lock()
            && let Some(c) = g.child.as_mut()
        {
            let _ = c.kill();
        }
    }
}

fn supervise(shared: Arc<Mutex<Shared>>, job: KillOnCloseJob) {
    let exe = std::env::current_exe().ok();
    let mut last_logged: Option<String> = None;

    loop {
        // Wait until the next helper is due and one is wanted at all. Both
        // `restart` and `configure` can change this, so it is re-read each step.
        let (settings, spawn_gen) = loop {
            let Ok(g) = shared.lock() else { return };
            let now = Instant::now();
            if g.active() && now >= g.next_spawn {
                break (g.settings.clone(), g.restart_gen);
            }
            let wait = g
                .next_spawn
                .saturating_duration_since(now)
                .clamp(Duration::from_millis(50), Duration::from_millis(250));
            drop(g);
            std::thread::sleep(wait);
        };

        let Some(exe) = exe.as_ref() else {
            set_status(&shared, "cannot locate vitals.exe");
            return;
        };

        let spawned = Command::new(exe)
            .arg(HELPER_ARG)
            .arg(settings.interval_ms.to_string())
            .arg(&settings.source)
            .arg(&settings.adapter)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("cannot start GPU helper: {e}");
                if last_logged.as_deref() != Some(msg.as_str()) {
                    diag::log(&msg);
                    last_logged = Some(msg.clone());
                }
                if let Ok(mut g) = shared.lock() {
                    g.status = Some("helper failed".into());
                    g.next_spawn = Instant::now() + g.backoff;
                    g.backoff = (g.backoff * 2).min(Duration::from_secs(60));
                }
                continue;
            }
        };
        job.assign(&child);
        let pid = child.id();
        let stdout = child.stdout.take();
        let started = Instant::now();
        if let Ok(mut g) = shared.lock() {
            g.alive_at = started;
            // A restart that landed while this one was starting.
            if g.restart_gen != spawn_gen {
                let _ = child.kill();
            }
            g.child = Some(child);
        }

        // The last error line the helper printed explains a non-crash exit.
        let mut last_error: Option<String> = None;
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let Ok(mut g) = shared.lock() else { break };
                g.alive_at = Instant::now();
                if let Some(rest) = line.strip_prefix("G ") {
                    if let Some(s) = parse_sample(rest) {
                        g.stats = Some(s);
                        g.sample_at = Some(Instant::now());
                        g.status = None;
                    }
                } else if let Some(rest) = line.strip_prefix("N ") {
                    if let Some(info) = parse_info(rest) {
                        if g.info.as_ref() != Some(&info) {
                            diag::log(&format!("GPU: {} via {}", info.name, info.backend));
                        }
                        g.info = Some(info);
                    }
                } else if let Some(msg) = line.strip_prefix("E ") {
                    g.status = Some(msg.to_string());
                    last_error = Some(msg.to_string());
                }
            }
        }

        // Pipe closed: the helper exited, crashed or was killed.
        let child = shared.lock().ok().and_then(|mut g| g.child.take());
        let code = child.and_then(|mut c| c.wait().ok()).and_then(|s| s.code());
        let ran = started.elapsed();

        let Ok(mut g) = shared.lock() else { return };
        let expected = g.restart_gen != spawn_gen;
        if ran > Duration::from_secs(60) {
            g.backoff = Duration::from_secs(1);
        }
        g.stats = None;
        g.sample_at = None;
        g.status = Some(match code {
            Some(EXIT_INIT_FAILED) => last_error.clone().unwrap_or_else(|| "GPU unavailable".into()),
            _ => "restarting".into(),
        });
        // `restart` already set the time the new driver gets to come up.
        if !expected {
            g.next_spawn = Instant::now() + g.backoff;
        }
        let wait = g.next_spawn.saturating_duration_since(Instant::now());
        g.backoff = (g.backoff * 2).min(Duration::from_secs(60));
        drop(g);

        let what = match code {
            Some(EXIT_INIT_FAILED) => {
                format!("could not read a GPU ({})", last_error.as_deref().unwrap_or("no reason given"))
            }
            Some(EXIT_DEVICE_LOST) => format!("lost the GPU ({})", last_error.as_deref().unwrap_or("no reason given")),
            Some(c) => format!("exited with {}", describe_code(c)),
            None => "exited".into(),
        };
        let msg = format!(
            "GPU helper pid {pid} {what} after {}{}; next start in {}s",
            fmt_duration(ran),
            if expected { " (requested)" } else { "" },
            (wait.as_millis() as u64).div_ceil(1000)
        );
        // A PC without a usable GPU retries every minute; log that once, not
        // 1440 times a day.
        let key = format!("{what}{expected}");
        if code != Some(EXIT_INIT_FAILED) || last_logged.as_deref() != Some(key.as_str()) {
            diag::log(&msg);
        }
        last_logged = Some(key);
    }
}

fn set_status(shared: &Arc<Mutex<Shared>>, s: &str) {
    if let Ok(mut g) = shared.lock() {
        g.status = Some(s.into());
    }
}

fn describe_code(code: i32) -> String {
    let u = code as u32;
    let name = match u {
        0xC000_0005 => " access violation",
        0xC000_0409 => " stack buffer overrun",
        0xC000_00FD => " stack overflow",
        0xC000_001D => " illegal instruction",
        0xC000_0374 => " heap corruption",
        0xC000_0135 => " DLL not found",
        0xFFFF_FFFF | 1 => " killed",
        _ => "",
    };
    if u >= 0x8000_0000 { format!("0x{u:08X}{name}") } else { format!("{code}{name}") }
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 86_400 {
        format!("{}d{}h", s / 86_400, s % 86_400 / 3600)
    } else if s >= 3600 {
        format!("{}h{}m", s / 3600, s % 3600 / 60)
    } else if s >= 60 {
        format!("{}m{}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

/// Sample line:
/// `util temp used total power_w limit_w power_pct core_mhz fan_pct fan_rpm`,
/// with `-` for a value the GPU or its backend does not report.
fn format_sample(s: &GpuStats) -> String {
    fn o<T: std::fmt::Display>(v: Option<T>) -> String {
        v.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
    }
    let f1 = |v: Option<f32>| o(v.map(|w| format!("{w:.1}")));
    format!(
        "{} {} {} {} {} {} {} {} {} {}",
        s.util_percent.round() as u32,
        f1(s.temp_c),
        s.mem_used_bytes,
        s.mem_total_bytes,
        f1(s.power_w),
        f1(s.power_limit_w),
        f1(s.power_percent),
        o(s.core_clock_mhz),
        f1(s.fan_percent),
        o(s.fan_rpm),
    )
}

fn parse_sample(rest: &str) -> Option<GpuStats> {
    let f: Vec<&str> = rest.split(' ').collect();
    if f.len() != 10 {
        return None;
    }
    fn opt<T: std::str::FromStr>(s: &str) -> Option<T> {
        if s == "-" { None } else { s.parse().ok() }
    }
    let mut g = GpuStats {
        util_percent: f[0].parse().ok()?,
        temp_c: opt(f[1]),
        mem_used_bytes: f[2].parse().ok()?,
        mem_total_bytes: f[3].parse().ok()?,
        mem_percent: 0.0,
        power_w: opt(f[4]),
        power_limit_w: opt(f[5]),
        power_percent: opt(f[6]),
        core_clock_mhz: opt(f[7]),
        fan_percent: opt(f[8]),
        fan_rpm: opt(f[9]),
    };
    if g.mem_total_bytes > 0 {
        g.mem_percent = (g.mem_used_bytes as f64 / g.mem_total_bytes as f64 * 100.0) as f32;
    }
    Some(g)
}

/// Info line: `backend vendor name with spaces`.
fn parse_info(rest: &str) -> Option<GpuInfo> {
    let mut it = rest.splitn(3, ' ');
    let backend = it.next()?.to_string();
    let vendor = it.next()?.to_string();
    let name = it.next().unwrap_or("").trim().to_string();
    if backend.is_empty() || vendor.is_empty() {
        return None;
    }
    Some(GpuInfo { backend, vendor, name })
}

/// A job object that kills the helper when the overlay exits for any reason,
/// including its own crash, so no orphan keeps a driver DLL loaded.
struct KillOnCloseJob(Option<isize>);

impl KillOnCloseJob {
    fn new() -> Self {
        use windows::Win32::System::JobObjects::*;
        unsafe {
            let Ok(job) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else {
                return Self(None);
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok.is_err() {
                let _ = windows::Win32::Foundation::CloseHandle(job);
                return Self(None);
            }
            // Deliberately never closed: the handle dies with the process,
            // which is what triggers the kill.
            Self(Some(job.0 as isize))
        }
    }

    fn assign(&self, child: &Child) {
        let Some(job) = self.0 else { return };
        let job = windows::Win32::Foundation::HANDLE(job as *mut core::ffi::c_void);
        let proc = windows::Win32::Foundation::HANDLE(child.as_raw_handle());
        unsafe {
            let _ = windows::Win32::System::JobObjects::AssignProcessToJobObject(job, proc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_sample() {
        let g = parse_sample("40 49.0 2684354560 17094934528 69.5 300.0 - 2865 30.0 -").unwrap();
        assert_eq!(g.util_percent, 40.0);
        assert_eq!(g.temp_c, Some(49.0));
        assert_eq!(g.mem_used_bytes, 2_684_354_560);
        assert!((g.mem_percent - 15.7).abs() < 0.1);
        assert_eq!(g.power_w, Some(69.5));
        assert_eq!(g.power_limit_w, Some(300.0));
        assert_eq!(g.power_percent, None);
        assert_eq!(g.core_clock_mhz, Some(2865));
        assert_eq!(g.fan_percent, Some(30.0));
        assert_eq!(g.fan_rpm, None);
    }

    #[test]
    fn a_wddm_sample_carries_percent_power_and_rpm() {
        let g = parse_sample("12 55.5 100 200 - - 23.4 2100 - 1450").unwrap();
        assert_eq!(g.power_w, None);
        assert_eq!(g.power_percent, Some(23.4));
        assert_eq!(g.fan_rpm, Some(1450));
        assert_eq!(g.mem_percent, 50.0);
    }

    #[test]
    fn samples_round_trip() {
        let s = GpuStats {
            util_percent: 58.0,
            temp_c: Some(61.0),
            mem_used_bytes: 6_000_000_000,
            mem_total_bytes: 16_000_000_000,
            mem_percent: 37.5,
            power_w: Some(212.4),
            power_limit_w: Some(320.0),
            power_percent: None,
            core_clock_mhz: Some(2610),
            fan_percent: Some(42.0),
            fan_rpm: None,
        };
        assert_eq!(parse_sample(&format_sample(&s)), Some(s));
    }

    #[test]
    fn rejects_malformed_samples() {
        assert!(parse_sample("").is_none());
        assert!(parse_sample("1 2 3").is_none());
        assert!(parse_sample("x 49 1 2 - - - - - -").is_none());
        // The 8-field format of 0.1.x.
        assert!(parse_sample("40 49 1 2 - - - -").is_none());
    }

    #[test]
    fn parses_the_adapter_line() {
        let i = parse_info("wddm amd AMD Radeon RX 7800 XT").unwrap();
        assert_eq!(i.backend, "wddm");
        assert_eq!(i.vendor, "amd");
        assert_eq!(i.name, "AMD Radeon RX 7800 XT");
        assert!(parse_info("nvml").is_none());
    }

    #[test]
    fn names_crash_codes() {
        assert_eq!(describe_code(0xC000_0005u32 as i32), "0xC0000005 access violation");
        assert_eq!(describe_code(-1), "0xFFFFFFFF killed");
        assert_eq!(describe_code(EXIT_DEVICE_LOST), "3");
    }
}
