//! The `--gpu-helper` process: the only code in vitals that touches a GPU
//! driver. It picks an adapter, picks a backend for it, and prints one line
//! per sample until the overlay goes away or the device does.

use std::io::Write;
use std::time::{Duration, Instant};

use super::wddm::{self, Adapter};
use super::{EXIT_DEVICE_LOST, EXIT_INIT_FAILED, GpuStats, MAX_DEVICE_FAILURES, format_sample};

const NVIDIA: u32 = 0x10DE;

/// The pipe to the overlay. A failed write means the overlay is gone, so the
/// helper should be too.
pub(super) struct Out(std::io::StdoutLock<'static>);

impl Out {
    pub(super) fn line(&mut self, s: &str) {
        if writeln!(self.0, "{s}").and_then(|_| self.0.flush()).is_err() {
            std::process::exit(0);
        }
    }

    pub(super) fn error(&mut self, msg: &str) {
        self.line(&format!("E {msg}"));
    }

    pub(super) fn info(&mut self, backend: &str, vendor_id: u32, name: &str) {
        self.line(&format!("N {backend} {} {name}", vendor_name(vendor_id)));
    }

    pub(super) fn sample(&mut self, s: &GpuStats) {
        self.line(&format!("G {}", format_sample(s)));
    }
}

pub fn vendor_name(id: u32) -> &'static str {
    match id {
        NVIDIA => "nvidia",
        0x1002 | 0x1022 => "amd",
        0x8086 => "intel",
        0x5143 => "qualcomm",
        _ => "other",
    }
}

/// Entry point for `vitals.exe --gpu-helper <interval_ms> <source> <adapter>`.
/// Never returns.
pub fn helper_main(args: &[String]) -> ! {
    // A crash here is expected to be rare but survivable: keep the Event Log
    // entry and any LocalDumps dump as evidence, but never show a dialog.
    unsafe {
        let _ = windows::Win32::System::ErrorReporting::WerSetFlags(
            windows::Win32::System::ErrorReporting::WER_FAULT_REPORTING(
                windows::Win32::System::ErrorReporting::WER_FAULT_REPORTING_NO_UI,
            ),
        );
    }

    let interval = args.first().and_then(|s| s.parse::<u64>().ok()).unwrap_or(1000).max(200);
    let interval = Duration::from_millis(interval);
    let source = args.get(1).map(String::as_str).unwrap_or("auto");
    let filter = args.get(2).map(String::as_str).unwrap_or("").trim();

    let mut out = Out(std::io::stdout().lock());

    let adapters = wddm::adapters();
    let chosen = pick_adapter(&adapters, filter);
    if !filter.is_empty() && chosen.is_none() {
        out.error(&format!("no GPU matches \"{filter}\""));
        std::process::exit(EXIT_INIT_FAILED);
    }

    // NVML knows more about an NVIDIA card than the generic path (watts and
    // the board limit rather than a percentage), so it wins whenever the card
    // is an NVIDIA one. When the adapter list is empty, which should not
    // happen, NVML still gets a chance before giving up.
    let nvml_first = match source {
        "nvml" => true,
        "wddm" => false,
        _ => chosen.is_none_or(|a| a.vendor_id == NVIDIA),
    };
    if nvml_first {
        let name = chosen.map(|a| a.name.as_str()).unwrap_or(filter);
        let reason = nvml::run(name, interval, &mut out);
        if source == "nvml" || chosen.is_none() {
            out.error(&reason);
            std::process::exit(EXIT_INIT_FAILED);
        }
    }

    let Some(adapter) = chosen else {
        out.error("no GPU found");
        std::process::exit(EXIT_INIT_FAILED);
    };
    let reason = wddm::run(adapter, interval, &mut out);
    out.error(&reason);
    std::process::exit(EXIT_INIT_FAILED);
}

/// With no filter: the adapter with the most dedicated memory, so a discrete
/// card beats the integrated one beside it. Otherwise a 1-based position in
/// the adapter list, or part of the adapter's name.
pub(super) fn pick_adapter<'a>(list: &'a [Adapter], filter: &str) -> Option<&'a Adapter> {
    if filter.is_empty() {
        return list.iter().fold(None, |best: Option<&Adapter>, a| match best {
            Some(b) if b.dedicated_bytes >= a.dedicated_bytes => Some(b),
            _ => Some(a),
        });
    }
    if let Ok(n) = filter.parse::<usize>() {
        return n.checked_sub(1).and_then(|i| list.get(i));
    }
    let f = filter.to_lowercase();
    list.iter().find(|a| a.name.to_lowercase().contains(&f))
}

/// Shared by both backends: hand memory back once startup is over, and then
/// occasionally, as the panel does.
pub(super) fn trim_working_set(ticks: u64) {
    if ticks == 3 || ticks.is_multiple_of(600) {
        unsafe {
            let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(
                windows::Win32::System::Threading::GetCurrentProcess(),
            );
        }
    }
}

mod nvml {
    use super::*;
    use nvml_wrapper::Nvml;
    use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
    use nvml_wrapper::error::NvmlError;

    fn short(e: &NvmlError) -> String {
        match e {
            NvmlError::LibloadingError(_) | NvmlError::LibraryNotFound => "NVML not found".into(),
            NvmlError::DriverNotLoaded => "driver not loaded".into(),
            NvmlError::NoPermission => "no permission".into(),
            NvmlError::GpuLost => "GPU lost".into(),
            NvmlError::NotFound | NvmlError::InvalidArg => "no NVIDIA GPU".into(),
            other => other.to_string(),
        }
    }

    /// Streams NVML samples. Returns only if NVML cannot start, with the
    /// reason, so the caller can fall back to the generic backend.
    pub fn run(want_name: &str, interval: Duration, out: &mut Out) -> String {
        let nvml = match Nvml::init() {
            Ok(n) => n,
            Err(e) => return short(&e),
        };
        let count = nvml.device_count().unwrap_or(0);
        if count == 0 {
            return "no NVIDIA GPU".into();
        }
        // Match the adapter Windows picked by name, so a machine with two
        // NVIDIA cards reads the one the config asks for.
        let want = want_name.to_lowercase();
        let index = (0..count)
            .find(|&i| {
                nvml.device_by_index(i).and_then(|d| d.name()).is_ok_and(|n| {
                    let n = n.to_lowercase();
                    !want.is_empty() && (n.contains(&want) || want.contains(&n))
                })
            })
            .unwrap_or(0);
        let name = nvml.device_by_index(index).and_then(|d| d.name()).unwrap_or_else(|_| "NVIDIA GPU".into());
        out.info("nvml", NVIDIA, &name);

        #[cfg(feature = "crash-test")]
        let crash_after: u32 = std::env::var("VITALS_GPU_CRASH_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
        #[cfg(feature = "crash-test")]
        let mut samples: u32 = 0;

        let mut failures = 0u32;
        let mut ticks = 0u64;
        loop {
            let t0 = Instant::now();
            ticks += 1;
            trim_working_set(ticks);

            #[cfg(feature = "crash-test")]
            {
                samples += 1;
                if samples > crash_after {
                    // A genuine access violation, the same kind nvml.dll raises.
                    unsafe { std::ptr::read_volatile(0x10usize as *const u64) };
                }
            }

            match nvml.device_by_index(index) {
                Ok(dev) => match dev.utilization_rates() {
                    Ok(u) => {
                        failures = 0;
                        let (used, total) = dev.memory_info().map(|m| (m.used, m.total)).unwrap_or((0, 0));
                        out.sample(&GpuStats {
                            util_percent: u.gpu as f32,
                            temp_c: dev.temperature(TemperatureSensor::Gpu).ok().map(|t| t as f32),
                            mem_used_bytes: used,
                            mem_total_bytes: total,
                            mem_percent: 0.0,
                            power_w: dev.power_usage().ok().map(|mw| mw as f32 / 1000.0),
                            // enforced_power_limit reflects any active cap; fall
                            // back to the management limit when there is none.
                            power_limit_w: dev
                                .enforced_power_limit()
                                .or_else(|_| dev.power_management_limit())
                                .ok()
                                .map(|mw| mw as f32 / 1000.0),
                            power_percent: None,
                            core_clock_mhz: dev.clock_info(Clock::Graphics).ok(),
                            fan_percent: dev.fan_speed(0).ok().map(|f| f as f32),
                            fan_rpm: None,
                        });
                    }
                    Err(e) => {
                        failures += 1;
                        out.error(&short(&e));
                    }
                },
                Err(e) => {
                    failures += 1;
                    out.error(&short(&e));
                }
            }
            if failures >= MAX_DEVICE_FAILURES {
                // A stale handle after a GPU reset stays stale; a new process
                // re-initialises NVML against whatever driver is loaded now.
                std::process::exit(EXIT_DEVICE_LOST);
            }

            std::thread::sleep(interval.saturating_sub(t0.elapsed()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(name: &str, gib: u64) -> Adapter {
        Adapter {
            name: name.into(),
            vendor_id: 0,
            luid: Default::default(),
            dedicated_bytes: gib << 30,
            shared_bytes: 16 << 30,
        }
    }

    #[test]
    fn the_discrete_card_wins_by_default() {
        let list = [a("Intel(R) UHD Graphics 770", 0), a("AMD Radeon RX 7800 XT", 16)];
        assert_eq!(pick_adapter(&list, "").unwrap().name, "AMD Radeon RX 7800 XT");
    }

    #[test]
    fn a_filter_picks_by_name_or_position() {
        let list = [a("Intel(R) UHD Graphics 770", 0), a("AMD Radeon RX 7800 XT", 16)];
        assert_eq!(pick_adapter(&list, "intel").unwrap().name, "Intel(R) UHD Graphics 770");
        assert_eq!(pick_adapter(&list, "1").unwrap().name, "Intel(R) UHD Graphics 770");
        assert_eq!(pick_adapter(&list, "2").unwrap().name, "AMD Radeon RX 7800 XT");
        assert!(pick_adapter(&list, "3").is_none());
        assert!(pick_adapter(&list, "0").is_none());
        assert!(pick_adapter(&list, "arc").is_none());
    }

    #[test]
    fn an_empty_list_picks_nothing() {
        assert!(pick_adapter(&[], "").is_none());
    }

    #[test]
    fn names_vendors() {
        assert_eq!(vendor_name(0x10DE), "nvidia");
        assert_eq!(vendor_name(0x1002), "amd");
        assert_eq!(vendor_name(0x8086), "intel");
        assert_eq!(vendor_name(0x1414), "other");
    }
}
