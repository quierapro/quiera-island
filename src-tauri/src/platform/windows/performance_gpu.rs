use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::w;

#[derive(Default)]
pub(super) struct GpuSampler {
    query: Option<Query>,
    retry_after: Option<Instant>,
    names: HashMap<u64, String>,
}

impl GpuSampler {
    pub(super) fn sample(&mut self) -> Option<(f64, String)> {
        if self.query.is_none() {
            if self.retry_after.is_some_and(|time| Instant::now() < time) {
                return None;
            }
            self.query = Query::open();
            self.retry_after = Some(Instant::now() + Duration::from_secs(30));
            // Utilization is a rate. Opening the query collects its first observation.
            return None;
        }
        let query = self.query.as_ref()?;
        if unsafe { PdhCollectQueryData(query.handle) } != 0 {
            self.query = None;
            return None;
        }
        let (luid, value) = query.busiest()?;
        let name = self
            .names
            .entry(luid)
            .or_insert_with(|| adapter_name(luid).unwrap_or_else(|| format!("GPU {luid:016X}")));
        Some((value, name.clone()))
    }
}

struct Query {
    handle: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

// PDH query handles are process-wide. The sampler owns both handles and
// serializes collection through its exclusive sample() receiver.
unsafe impl Send for Query {}

impl Drop for Query {
    fn drop(&mut self) {
        // Closing a query also releases its counters.
        unsafe { PdhCloseQuery(self.handle) };
    }
}

impl Query {
    fn open() -> Option<Self> {
        unsafe {
            let mut handle = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut handle) != 0 {
                return None;
            }
            let mut query = Self {
                handle,
                counter: PDH_HCOUNTER::default(),
            };
            if PdhAddEnglishCounterW(
                handle,
                w!(r"\GPU Engine(*)\Utilization Percentage"),
                0,
                &mut query.counter,
            ) != 0
                || PdhCollectQueryData(handle) != 0
            {
                return None;
            }
            Some(query)
        }
    }

    fn busiest(&self) -> Option<(u64, f64)> {
        unsafe {
            let mut bytes = 0;
            let mut count = 0;
            let mut status = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                None,
            );
            let mut buffer = Vec::new();
            for _ in 0..3 {
                if status != PDH_MORE_DATA || bytes == 0 {
                    return None;
                }
                // PDH writes an aligned array followed by its UTF-16 instance names.
                let capacity = (bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
                buffer.resize(capacity, PDH_FMT_COUNTERVALUE_ITEM_W::default());
                status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    Some(buffer.as_mut_ptr()),
                );
                if status == 0 {
                    break;
                }
            }
            if status != 0 {
                return None;
            }
            let readings = buffer.get(..count as usize)?.iter().filter_map(|item| {
                if !matches!(
                    item.FmtValue.CStatus,
                    PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
                ) || item.szName.is_null()
                {
                    return None;
                }
                Some((
                    item.szName.to_string().ok()?,
                    item.FmtValue.Anonymous.doubleValue,
                ))
            });
            busiest_engine(readings)
        }
    }
}

fn engine_id(instance: &str) -> Option<(u64, u32, u32)> {
    // pid_123_luid_0x00000000_0x0000ABCD_phys_0_eng_1_engtype_Copy
    let (_, suffix) = instance.split_once("_luid_")?;
    let (high, suffix) = suffix.split_once('_')?;
    let (low, suffix) = suffix.split_once("_phys_")?;
    let (physical, suffix) = suffix.split_once("_eng_")?;
    let (engine, _) = suffix.split_once("_engtype_")?;
    let hex = |value: &str| u32::from_str_radix(value.strip_prefix("0x")?, 16).ok();
    let luid = (u64::from(hex(high)?) << 32) | u64::from(hex(low)?);
    Some((luid, physical.parse().ok()?, engine.parse().ok()?))
}

fn busiest_engine<S: AsRef<str>>(
    readings: impl IntoIterator<Item = (S, f64)>,
) -> Option<(u64, f64)> {
    let mut engines = BTreeMap::new();
    for (name, value) in readings {
        if value.is_finite()
            && value >= 0.0
            && let Some(key) = engine_id(name.as_ref())
        {
            *engines.entry(key).or_insert(0.0) += value;
        }
    }
    engines
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|((luid, _, _), value)| (luid, value.min(100.0)))
}

fn adapter_name(id: u64) -> Option<String> {
    let luid = LUID {
        HighPart: (id >> 32) as i32,
        LowPart: id as u32,
    };
    let desc = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid).ok()?;
        adapter.GetDesc1().ok()?
    };
    let end = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    Some(String::from_utf16_lossy(&desc.Description[..end])).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_processes_only_on_the_same_physical_engine() {
        assert_eq!(
            busiest_engine([
                ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 35.0),
                ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 40.0),
                ("pid_3_luid_0xA_0x1_phys_0_eng_0_engtype_3D", 71.0),
                ("pid_4_luid_0xA_0x1_phys_0_eng_1_engtype_Copy", 10.0),
                ("pid_5_luid_0xA_0x1_phys_1_eng_0_engtype_3D", 10.0),
            ]),
            Some((1, 75.0))
        );
    }

    #[test]
    fn skips_invalid_readings_and_bounds_utilization() {
        let name = "pid_1_luid_0x1_0x42_phys_0_eng_0_engtype_Copy";
        assert_eq!(
            busiest_engine([("unknown", 82.0), (name, f64::NAN), (name, -1.0)]),
            None
        );
        assert_eq!(busiest_engine([(name, 105.0)]), Some((0x1_00000042, 100.0)));
        assert_eq!(busiest_engine([(name, 0.0)]), Some((0x1_00000042, 0.0)));
    }
}
