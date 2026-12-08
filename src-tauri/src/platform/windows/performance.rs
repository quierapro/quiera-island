//! On-demand system counters. A new session discards all previous rate baselines.
#[path = "performance_gpu.rs"]
mod gpu;

use crate::performance::{ProcessReading, Snapshot};
use crate::settings::PerformanceMetric as Metric;
use std::collections::HashMap;
use std::os::windows::ffi::OsStringExt;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::NetworkManagement::{
    IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TYPE_LOOPBACK},
    Ndis::IfOperStatusUp,
};
use windows::Win32::System::{
    Diagnostics::ToolHelp::*,
    ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
    SystemInformation::{
        GROUP_AFFINITY, GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    },
    Threading::{
        GetActiveProcessorGroupCount, GetCurrentThread, GetProcessTimes, GetSystemTimes,
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, SetThreadGroupAffinity,
    },
};

type Counters = HashMap<u64, (u64, u64)>;
type ProcessTimes = HashMap<(u32, u64), u64>;

#[derive(Default)]
struct Sampler {
    session: String,
    last: Option<Instant>,
    cpu: Option<(u64, u64)>, // total, idle (100 ns)
    network: Option<(Instant, Counters)>,
    processes: ProcessTimes,
    gpu: gpu::GpuSampler,
}

pub(crate) fn sample_performance(session: String, metric: Metric, panel: bool) -> Snapshot {
    static SAMPLER: LazyLock<Mutex<Sampler>> = LazyLock::new(|| Mutex::new(Sampler::default()));
    let mut sampler = SAMPLER.lock().unwrap_or_else(|error| error.into_inner());
    let now = Instant::now();
    if sampler.session != session
        || sampler
            .last
            .is_some_and(|last| now.saturating_duration_since(last) > Duration::from_secs(5))
    {
        *sampler = Sampler {
            session,
            ..Default::default()
        };
    }
    sampler.last = Some(now);
    let mut snapshot = Snapshot::default();
    let mut capacity = None;
    if panel || metric == Metric::Cpu {
        let times = system_times();
        if let (Some(current), Some(previous)) = (times, sampler.cpu)
            && let Some((delta, used)) = cpu_delta(previous, current)
        {
            capacity = Some(delta);
            snapshot.cpu = Some(used);
        }
        sampler.cpu = times;
    }
    if panel || metric == Metric::Memory {
        (snapshot.memory_used, snapshot.memory_total) = memory().unzip();
    }
    if panel || metric == Metric::Network {
        let current = network_counters();
        if let (Some(current), Some((previous_time, previous))) = (&current, &sampler.network) {
            (snapshot.received, snapshot.sent) =
                rates(previous, current, now.saturating_duration_since(*previous_time)).unzip();
        }
        sampler.network = current.map(|counts| (now, counts));
    }
    if panel || metric == Metric::Gpu {
        (snapshot.gpu, snapshot.adapter) = sampler.gpu.sample().unzip();
    }
    if panel && matches!(metric, Metric::Cpu | Metric::Memory) {
        snapshot.processes = process_readings(metric, capacity, &mut sampler.processes);
    } else {
        sampler.processes.clear();
    }
    snapshot
}

fn percent(used: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (100.0 * used as f64 / total as f64).min(100.0))
}

fn cpu_delta(previous: (u64, u64), current: (u64, u64)) -> Option<(u64, f64)> {
    let (total, idle) = current;
    let (previous_total, previous_idle) = previous;
    let capacity = total.checked_sub(previous_total).filter(|delta| *delta > 0)?;
    let busy = capacity.checked_sub(idle.checked_sub(previous_idle)?)?;
    Some((capacity, percent(busy, capacity)?))
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn group_times() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = Default::default();
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    Some((ticks(kernel) + ticks(user), ticks(idle)))
}

fn system_times() -> Option<(u64, u64)> {
    let groups = unsafe { GetActiveProcessorGroupCount() };
    if groups <= 1 {
        return group_times();
    }
    // GetSystemTimes covers the calling thread's primary processor group. Use a
    // short-lived thread so no runtime worker inherits a restricted affinity.
    std::thread::Builder::new()
        .spawn(move || {
            let mut sum = (0, 0);
            for group in 0..groups {
                let affinity = GROUP_AFFINITY {
                    Mask: 1,
                    Group: group,
                    ..Default::default()
                };
                unsafe { SetThreadGroupAffinity(GetCurrentThread(), &affinity, None) }
                    .ok()
                    .ok()?;
                let (total, idle) = group_times()?;
                sum.0 += total;
                sum.1 += idle;
            }
            Some(sum)
        })
        .ok()?
        .join()
        .ok()?
}

fn memory() -> Option<(u64, u64)> {
    let mut state = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut state) }.ok()?;
    Some((
        state.ullTotalPhys.checked_sub(state.ullAvailPhys)?,
        state.ullTotalPhys,
    ))
}

fn network_counters() -> Option<Counters> {
    let mut table = std::ptr::null_mut();
    // GetIfTable2 supplies a variable-length array, valid until FreeMibTable.
    unsafe {
        GetIfTable2(&mut table).ok().ok()?;
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let counters = rows
            .iter()
            .filter(|row| {
                // HardwareInterface (bit 0) set and FilterInterface (bit 1) clear
                // excludes loopback, tunnel, and NDIS filter duplicates.
                row.OperStatus == IfOperStatusUp
                    && row.Type != MIB_IF_TYPE_LOOPBACK
                    && row.InterfaceAndOperStatusFlags._bitfield & 0b11 == 1
            })
            .map(|row| (row.InterfaceLuid.Value, (row.InOctets, row.OutOctets)))
            .collect();
        FreeMibTable(table.cast());
        Some(counters)
    }
}

fn rates(previous: &Counters, current: &Counters, elapsed: Duration) -> Option<(f64, f64)> {
    if elapsed.is_zero() || current.len() != previous.len() {
        return None;
    }
    let (mut received, mut sent) = (0.0, 0.0);
    for (id, &(rx, tx)) in current {
        let &(last_rx, last_tx) = previous.get(id)?;
        received += rx.checked_sub(last_rx)? as f64;
        sent += tx.checked_sub(last_tx)? as f64;
    }
    Some((
        received / elapsed.as_secs_f64(),
        sent / elapsed.as_secs_f64(),
    ))
}

fn process_readings(
    metric: Metric,
    capacity: Option<u64>,
    previous: &mut ProcessTimes,
) -> Vec<ProcessReading> {
    let mut readings = Vec::new();
    let mut current = ProcessTimes::new();
    // Every snapshot and every accessible process handle is closed in this call.
    unsafe {
        if let Ok(table) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut next = Process32FirstW(table, &mut entry);
            while next.is_ok() {
                let pid = entry.th32ProcessID;
                if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let value = if metric == Metric::Cpu {
                        process_times(handle).and_then(|(created, time)| {
                            current.insert((pid, created), time);
                            process_percent(previous, pid, created, time, capacity)
                        })
                    } else {
                        working_set(handle).map(|bytes| bytes as f64)
                    };
                    let _ = CloseHandle(handle);
                    if let Some(value) = value {
                        let end = entry
                            .szExeFile
                            .iter()
                            .position(|c| *c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        readings.push(ProcessReading {
                            pid,
                            name: String::from_utf16_lossy(&entry.szExeFile[..end]),
                            value,
                        });
                    }
                }
                next = Process32NextW(table, &mut entry);
            }
            let _ = CloseHandle(table);
        }
    }
    *previous = current;
    top_three(readings)
}

fn top_three(mut readings: Vec<ProcessReading>) -> Vec<ProcessReading> {
    readings.sort_unstable_by(|left, right| {
        right
            .value
            .total_cmp(&left.value)
            .then(left.pid.cmp(&right.pid))
    });
    readings.truncate(3);
    readings
}

fn process_percent(
    previous: &ProcessTimes,
    pid: u32,
    created: u64,
    time: u64,
    capacity: Option<u64>,
) -> Option<f64> {
    percent(
        time.checked_sub(*previous.get(&(pid, created))?)?,
        capacity?,
    )
}

fn process_times(handle: HANDLE) -> Option<(u64, u64)> {
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some((ticks(created), ticks(kernel) + ticks(user)))
}

fn working_set(handle: HANDLE) -> Option<usize> {
    let mut info = PROCESS_MEMORY_COUNTERS::default();
    unsafe {
        K32GetProcessMemoryInfo(
            handle,
            &mut info,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    }
    .ok()
    .ok()?;
    Some(info.WorkingSetSize)
}

pub(crate) fn launch_task_manager() -> Result<(), String> {
    let mut dir = [0; 32768];
    let len = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
    if len == 0 || len >= dir.len() {
        return Err("Windows system directory is unavailable".into());
    }
    let path =
        std::path::PathBuf::from(std::ffi::OsString::from_wide(&dir[..len])).join("Taskmgr.exe");
    std::process::Command::new(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_require_matching_interfaces_and_monotonic_counters() {
        let first = Counters::from([(1, (100, 200)), (2, (50, 80))]);
        let second = Counters::from([(1, (200, 250)), (2, (80, 90))]);
        let elapsed = Duration::from_secs(2);
        assert_eq!(rates(&first, &second, elapsed), Some((65.0, 30.0)));
        assert_eq!(rates(&second, &first, elapsed), None);
        assert_eq!(rates(&Counters::new(), &first, elapsed), None);
        let swapped = Counters::from([(1, (200, 250)), (3, (80, 90))]);
        assert_eq!(rates(&first, &swapped, elapsed), None);
    }

    #[test]
    fn cpu_ranking_requires_same_process_lifetime_and_machine_capacity() {
        let prior = ProcessTimes::from([((42, 100), 90)]);
        assert_eq!(process_percent(&prior, 42, 100, 100, Some(100)), Some(10.0));
        assert_eq!(process_percent(&prior, 42, 200, 100, Some(100)), None);
        assert_eq!(process_percent(&prior, 43, 100, 100, Some(100)), None);
        assert_eq!(process_percent(&prior, 42, 100, 10, Some(100)), None);
        assert_eq!(process_percent(&prior, 42, 100, 100, None), None);
    }

    #[test]
    fn cpu_delta_handles_load_idle_and_counter_resets() {
        assert_eq!(cpu_delta((100, 80), (200, 155)), Some((100, 25.0)));
        assert_eq!(cpu_delta((100, 80), (200, 180)), Some((100, 0.0)));
        assert_eq!(cpu_delta((100, 80), (200, 80)), Some((100, 100.0)));
        assert_eq!(cpu_delta((100, 80), (100, 80)), None);
        assert_eq!(cpu_delta((200, 80), (100, 80)), None);
        assert_eq!(cpu_delta((100, 90), (200, 80)), None);
        assert_eq!(cpu_delta((100, 80), (200, 200)), None);
    }

    #[test]
    fn ties_in_top_three_have_stable_pid_order() {
        let readings =
            [(4, 1.0), (2, 2.0), (1, 2.0), (3, 3.0)].map(|(pid, value)| ProcessReading {
                pid,
                value,
                name: String::new(),
            });
        let pids: Vec<_> = top_three(readings.into()).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [3, 1, 2]);
    }

    #[test]
    #[ignore = "reads live Windows performance counters"]
    fn live_windows_snapshot_reports_coherent_readings() {
        let session = "live-check".to_string();
        let first = sample_performance(session.clone(), Metric::Cpu, true);
        assert!(first.cpu.is_none());
        assert!(first.memory_total.unwrap_or(0) > 0);
        assert!(first.memory_used.unwrap_or(0) <= first.memory_total.unwrap_or(0));

        std::thread::sleep(Duration::from_secs(1));
        let second = sample_performance(session.clone(), Metric::Cpu, true);
        let third = sample_performance(session, Metric::Memory, true);

        println!(
            "CPU={:?}% RAM={:?}/{:?} GPU={:?}% ({:?}) NET rx={:?} tx={:?}",
            second.cpu,
            second.memory_used,
            second.memory_total,
            second.gpu,
            second.adapter,
            second.received,
            second.sent,
        );
        println!(
            "Top CPU: {:?}",
            second
                .processes
                .iter()
                .map(|p| (&p.name, p.pid, p.value))
                .collect::<Vec<_>>()
        );
        println!(
            "Top MEM: {:?}",
            third
                .processes
                .iter()
                .map(|p| (&p.name, p.pid, p.value))
                .collect::<Vec<_>>()
        );

        assert!(second.cpu.is_some_and(|v| (0.0..=100.0).contains(&v)));
        assert!(second.received.is_some_and(|v| v >= 0.0));
        assert!(second.sent.is_some_and(|v| v >= 0.0));
        assert!(!third.processes.is_empty());
    }
}
