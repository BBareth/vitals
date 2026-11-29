//! Vendor-neutral GPU telemetry through WDDM, the Windows display driver
//! model. This is the interface Task Manager reads, so it works for any GPU
//! with a WDDM 2.4 or newer driver: AMD, Intel and NVIDIA alike.
//!
//! - Adapters, their names and memory sizes come from DXGI.
//! - Load comes from the running time of each engine ("node"), which the
//!   kernel keeps per adapter. The busiest engine is the headline number, as
//!   in Task Manager, so a game (3D engine) and a video export (encode engine)
//!   both read as load.
//! - Memory in use is the sum of resident bytes over the adapter's memory
//!   segments: dedicated ones on a discrete card, shared ones on an iGPU.
//! - Temperature, fan speed, power and engine clock come from the adapter's
//!   performance data, which the driver fills in where it supports it. A
//!   driver that does not report one leaves it at zero and the panel shows
//!   nothing for it.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTER_PERFDATA, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS,
    D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE, D3DKMT_QUERYSTATISTICS_SEGMENT,
    D3DKMT_QUERYSTATISTICS_TYPE, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo, D3DKMTQueryStatistics,
    KMTQAITYPE_ADAPTERPERFDATA,
};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};

use super::helper::{Out, trim_working_set};
use super::{EXIT_DEVICE_LOST, GpuStats, MAX_DEVICE_FAILURES};

/// Microsoft's own adapters (Basic Render Driver, Hyper-V video) are not GPUs
/// anyone wants on a hardware panel.
const MICROSOFT: u32 = 0x1414;

/// Below this much dedicated memory the adapter is an integrated GPU, whose
/// working memory is the shared system memory it borrows.
const INTEGRATED_BELOW: u64 = 512 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    pub name: String,
    pub vendor_id: u32,
    pub luid: LUID,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
}

/// Hardware adapters in DXGI order, which puts the one driving the primary
/// display first.
pub fn adapters() -> Vec<Adapter> {
    let mut list = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return list;
    };
    for i in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == MICROSOFT {
            continue;
        }
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
        // The same physical adapter can be listed once per output it drives.
        if list.iter().any(|a: &Adapter| a.luid == desc.AdapterLuid) {
            continue;
        }
        list.push(Adapter {
            name,
            vendor_id: desc.VendorId,
            luid: desc.AdapterLuid,
            dedicated_bytes: desc.DedicatedVideoMemory as u64,
            shared_bytes: desc.SharedSystemMemory as u64,
        });
    }
    list
}

fn query_stats(luid: LUID, ty: D3DKMT_QUERYSTATISTICS_TYPE, id: u32) -> Option<D3DKMT_QUERYSTATISTICS> {
    let mut q = D3DKMT_QUERYSTATISTICS { Type: ty, AdapterLuid: luid, ..Default::default() };
    // Segment and node queries name their target in the same leading u32 of
    // the union; adapter queries ignore it.
    q.Anonymous.QuerySegment.SegmentId = id;
    // The prototype says const, but the kernel writes the answer into
    // QueryResult, so the pointer has to come from a mutable borrow.
    let st = unsafe { D3DKMTQueryStatistics(std::ptr::addr_of_mut!(q).cast_const()) };
    st.is_ok().then_some(q)
}

struct Counts {
    nodes: u32,
    segments: u32,
}

fn counts(luid: LUID) -> Option<Counts> {
    let q = query_stats(luid, D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?;
    let info = unsafe { q.QueryResult.AdapterInformation };
    Some(Counts { nodes: info.NodeCount.min(64), segments: info.NbSegments.min(64) })
}

/// Running time per engine in 100 ns units, plus the first engine's clock.
fn nodes(luid: LUID, n: u32) -> (Vec<Option<i64>>, Option<u32>) {
    let mut times = Vec::with_capacity(n as usize);
    let mut clock = None;
    for i in 0..n {
        match query_stats(luid, D3DKMT_QUERYSTATISTICS_NODE, i) {
            Some(q) => {
                let info = unsafe { q.QueryResult.NodeInformation };
                times.push(Some(info.GlobalInformation.RunningTime));
                let hz = info.NodePerfData.Frequency;
                if clock.is_none() && hz > 0 {
                    clock = u32::try_from(hz / 1_000_000).ok().filter(|m| *m > 0);
                }
            }
            None => times.push(None),
        }
    }
    (times, clock)
}

/// Resident bytes in dedicated (non-aperture) and shared (aperture) segments.
fn memory(luid: LUID, n: u32) -> (u64, u64) {
    let (mut dedicated, mut shared) = (0u64, 0u64);
    for i in 0..n {
        if let Some(q) = query_stats(luid, D3DKMT_QUERYSTATISTICS_SEGMENT, i) {
            let s = unsafe { q.QueryResult.SegmentInformation };
            if s.Aperture != 0 {
                shared += s.BytesResident;
            } else {
                dedicated += s.BytesResident;
            }
        }
    }
    (dedicated, shared)
}

struct Perf {
    temp_c: Option<f32>,
    fan_rpm: Option<u32>,
    power_percent: Option<f32>,
}

fn perf(adapter: Option<u32>) -> Perf {
    let none = Perf { temp_c: None, fan_rpm: None, power_percent: None };
    let Some(h) = adapter else { return none };
    let mut data = D3DKMT_ADAPTER_PERFDATA::default();
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: h,
        Type: KMTQAITYPE_ADAPTERPERFDATA,
        pPrivateDriverData: &mut data as *mut _ as *mut c_void,
        PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
    };
    if unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_err() {
        return none;
    }
    perf_from(&data)
}

/// Temperature arrives in tenths of a degree and power in tenths of a percent
/// of the limit. Zero means the driver does not report it.
fn perf_from(d: &D3DKMT_ADAPTER_PERFDATA) -> Perf {
    let temp = d.Temperature as f32 / 10.0;
    let power = d.Power as f32 / 10.0;
    Perf {
        temp_c: (temp > 1.0 && temp < 150.0).then_some(temp),
        fan_rpm: (d.FanRPM > 0 && d.FanRPM < 20_000).then_some(d.FanRPM),
        power_percent: (power > 0.0 && power <= 250.0).then_some(power),
    }
}

/// The busiest engine's share of the elapsed time, as a percentage.
fn utilization(prev: &[Option<i64>], now: &[Option<i64>], elapsed_100ns: f64) -> f32 {
    if elapsed_100ns <= 0.0 {
        return 0.0;
    }
    prev.iter()
        .zip(now)
        .filter_map(|(a, b)| Some((b.as_ref()? - a.as_ref()?) as f64))
        .map(|busy| (busy / elapsed_100ns * 100.0).clamp(0.0, 100.0))
        .fold(0.0, f64::max) as f32
}

fn open(luid: LUID) -> Option<u32> {
    let mut o = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
    unsafe { D3DKMTOpenAdapterFromLuid(&mut o) }.is_ok().then_some(o.hAdapter)
}

/// Streams samples for one adapter. Returns only if the adapter cannot be read
/// at all, with the reason.
pub fn run(a: &Adapter, interval: Duration, out: &mut Out) -> String {
    let Some(c) = counts(a.luid) else {
        return "GPU statistics unavailable".into();
    };
    if c.nodes == 0 {
        return "GPU reports no engines".into();
    }
    // Only needed for the performance data; load and memory work without it.
    let handle = open(a.luid);
    out.info("wddm", a.vendor_id, &a.name);

    let integrated = a.dedicated_bytes < INTEGRATED_BELOW;
    let total = if integrated { a.shared_bytes } else { a.dedicated_bytes };

    // A first reading to measure the next one against, taken a moment before
    // it so the panel gets a number on its first frame.
    let mut prev = (Instant::now(), nodes(a.luid, c.nodes).0);
    std::thread::sleep(interval.min(Duration::from_millis(250)));

    let mut failures = 0u32;
    let mut ticks = 0u64;
    loop {
        let t0 = Instant::now();
        ticks += 1;
        trim_working_set(ticks);

        let (times, clock) = nodes(a.luid, c.nodes);
        if times.iter().all(Option::is_none) {
            failures += 1;
            out.error("GPU not responding");
            if failures >= MAX_DEVICE_FAILURES {
                std::process::exit(EXIT_DEVICE_LOST);
            }
        } else {
            failures = 0;
            let elapsed = t0.duration_since(prev.0).as_nanos() as f64 / 100.0;
            let util = utilization(&prev.1, &times, elapsed);
            let (dedicated, shared) = memory(a.luid, c.segments);
            let used = if integrated { shared } else { dedicated };
            let p = perf(handle);
            out.sample(&GpuStats {
                util_percent: util,
                temp_c: p.temp_c,
                mem_used_bytes: used,
                mem_total_bytes: total,
                mem_percent: 0.0,
                power_w: None,
                power_limit_w: None,
                power_percent: p.power_percent,
                core_clock_mhz: clock,
                fan_percent: None,
                fan_rpm: p.fan_rpm,
            });
            prev = (t0, times);
        }

        std::thread::sleep(interval.saturating_sub(t0.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_is_the_busiest_engine() {
        // One second elapsed; the 3D engine ran 400 ms, the copy engine 100 ms.
        let prev = [Some(0), Some(0), None];
        let now = [Some(4_000_000), Some(1_000_000), Some(5)];
        assert!((utilization(&prev, &now, 10_000_000.0) - 40.0).abs() < 0.01);
    }

    #[test]
    fn load_is_clamped_and_survives_odd_input() {
        assert_eq!(utilization(&[Some(0)], &[Some(50_000_000)], 10_000_000.0), 100.0);
        // A counter that went backwards (engine reset) reads as idle.
        assert_eq!(utilization(&[Some(100)], &[Some(0)], 10_000_000.0), 0.0);
        assert_eq!(utilization(&[Some(0)], &[Some(1)], 0.0), 0.0);
        assert_eq!(utilization(&[], &[], 10.0), 0.0);
    }

    #[test]
    fn perf_data_units_and_missing_values() {
        let d = D3DKMT_ADAPTER_PERFDATA { Temperature: 615, Power: 234, FanRPM: 1450, ..Default::default() };
        let p = perf_from(&d);
        assert_eq!(p.temp_c, Some(61.5));
        assert_eq!(p.power_percent, Some(23.4));
        assert_eq!(p.fan_rpm, Some(1450));

        let p = perf_from(&D3DKMT_ADAPTER_PERFDATA::default());
        assert_eq!((p.temp_c, p.power_percent, p.fan_rpm), (None, None, None));
    }
}
