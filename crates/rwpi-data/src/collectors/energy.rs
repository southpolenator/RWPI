//! Power use: the processor's energy meters (RAPL rails), batteries and thermal
//! zones. Everything works unelevated.
//!
//! - Energy meters: PDH `\Energy Meter(*)\Energy` (a running total in
//!   picowatt-hours) and `\Energy Meter(*)\Time` (the meter's own clock in
//!   milliseconds), so power is computed over the meter's time, exactly as PDH's
//!   `Power` counter does. The EMI devices behind them refuse unelevated opens.
//!   The `_Total` instance adds every rail up, although the package contains the
//!   cores and graphics, so it is left out.
//! - Batteries: `IOCTL_BATTERY_QUERY_*` on each battery device
//!   (`GUID_DEVICE_BATTERY`): capacities, cycles and names once, charge, rate and
//!   voltage every reading (~0.35 ms).
//! - Thermal zones: PDH `\Thermal Zone Information(*)` (tenths of a kelvin).

use crate::collectors::privileged::{Privileged, Trace, TraceUse};
use crate::model::power::{EnergyCycle, EnergyEstimate, EnergyEvent};

/// Windows' energy estimates (the Energy Estimation Engine, E3), through
/// [`Privileged`]: a trace session (administrator rights: elevated, or the RWPI
/// service) that receives an estimate per application and component about
/// once a minute, when E3 makes one.
pub struct EnergyEstimator {
    trace: TraceUse,
    latest: EnergyEstimate,
    /// A cycle arrived since the last [`sample`](Self::sample) handed one out.
    fresh: bool,
}

impl Default for EnergyEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl EnergyEstimator {
    pub fn new() -> Self {
        Self {
            trace: TraceUse::new(Trace::Energy),
            latest: EnergyEstimate::default(),
            fresh: false,
        }
    }

    /// Starts the trace if needed and takes what arrived; the latest estimate
    /// when a new cycle came, else `None` (none yet, not elevated, or nothing
    /// new since the last call).
    pub fn sample(&mut self, privileged: &mut dyn Privileged) -> Option<EnergyEstimate> {
        self.sample_cycles(privileged, |_| {})
    }

    /// A manual refresh can deliver several completed cycles together.
    pub(crate) fn sample_cycles(
        &mut self,
        privileged: &mut dyn Privileged,
        mut observe: impl FnMut(&EnergyCycle),
    ) -> Option<EnergyEstimate> {
        self.trace.start(privileged);
        if let Some((events, _)) = self
            .trace
            .take(privileged, |privileged| privileged.energy_events())
        {
            for event in events {
                match event {
                    EnergyEvent::Cycle(cycle) => {
                        observe(&cycle);
                        self.latest.cycle = cycle;
                        self.fresh = true;
                    }
                    EnergyEvent::Unknown(unknown) => self.latest.unknown = Some(unknown),
                }
            }
        }
        std::mem::take(&mut self.fresh).then(|| self.latest.clone())
    }

    /// The latest estimate received, handed out before or not.
    pub fn latest(&self) -> Option<&EnergyEstimate> {
        Some(&self.latest).filter(|e| !e.cycle.records.is_empty())
    }

    /// Stops the trace until the next sample.
    pub fn pause(&mut self, privileged: &mut dyn Privileged) {
        self.trace.stop(privileged);
    }
}

#[cfg(windows)]
pub use imp::{batteries, meters_present, PowerCollector};
#[cfg(not(windows))]
pub use stub::{batteries, meters_present, PowerCollector};

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context as _};
    use tracing::{debug, warn};
    use windows::core::{w, GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER, PDH_NO_DATA};
    use windows::Win32::System::Power::{
        BatteryDeviceName, BatteryInformation, BatteryManufactureName, BATTERY_CAPACITY_RELATIVE,
        BATTERY_CHARGING, BATTERY_CRITICAL, BATTERY_DISCHARGING, BATTERY_INFORMATION,
        BATTERY_POWER_ON_LINE, BATTERY_QUERY_INFORMATION, BATTERY_QUERY_INFORMATION_LEVEL,
        BATTERY_STATUS, BATTERY_UNKNOWN_CAPACITY, BATTERY_UNKNOWN_RATE, BATTERY_UNKNOWN_VOLTAGE,
        BATTERY_WAIT_STATUS, GUID_DEVICE_BATTERY, GUID_DEVICE_ENERGY_METER,
        IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS, IOCTL_BATTERY_QUERY_TAG,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    use crate::collectors::pdh::{read_array, read_raw_array, PdhError, Query};
    use crate::model::power::{
        watts_between, BatteryInfo, BatteryUse, PowerUsage, RailKind, RailUse, ThermalZone,
    };

    /// Power over less time than this is mostly noise (the meters' clocks count
    /// milliseconds).
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Power over more time than this (sampling was paused) would show an
    /// average of the past as current; longer than the slowest update speeds
    /// (the UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);

    const ENERGY: PCWSTR = w!(r"\Energy Meter(*)\Energy");
    const ENERGY_TIME: PCWSTR = w!(r"\Energy Meter(*)\Time");
    const ZONE_TEMPERATURE: PCWSTR = w!(r"\Thermal Zone Information(*)\High Precision Temperature");
    const ZONE_PASSIVE_LIMIT: PCWSTR = w!(r"\Thermal Zone Information(*)\% Passive Limit");
    const ZONE_THROTTLE: PCWSTR = w!(r"\Thermal Zone Information(*)\Throttle Reasons");

    const TOTAL: &str = "_Total";

    /// Device interface paths of `class` that are present.
    fn interfaces(class: &GUID) -> anyhow::Result<Vec<String>> {
        let mut len = 0u32;
        // SAFETY: `len` is a valid out-pointer and the GUID outlives the call.
        let cr = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                class,
                PCWSTR::null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if cr != CR_SUCCESS {
            bail!("CM_Get_Device_Interface_List_Size: {cr:?}");
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` has the length the previous call asked for.
        let cr = unsafe {
            CM_Get_Device_Interface_ListW(
                class,
                PCWSTR::null(),
                &mut buf,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if cr != CR_SUCCESS {
            bail!("CM_Get_Device_Interface_List: {cr:?}");
        }
        Ok(buf
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect())
    }

    /// Whether the machine has energy meters (RAPL rails): a cheap device
    /// listing, without opening PDH (~0.5 s).
    pub fn meters_present() -> bool {
        interfaces(&GUID_DEVICE_ENERGY_METER)
            .inspect_err(|e| debug!("cannot list energy meters: {e:#}"))
            .is_ok_and(|meters| !meters.is_empty())
    }

    /// An open device, closed on drop.
    struct Device(HANDLE);

    impl Device {
        fn open(path: &str) -> anyhow::Result<Self> {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }
            .with_context(|| format!("open {path}"))?;
            Ok(Self(handle))
        }

        /// A request with `input` that fills `output`; the bytes returned.
        fn ioctl<I, O>(&self, code: u32, input: &I, output: &mut O) -> anyhow::Result<usize> {
            let mut returned = 0u32;
            // SAFETY: `input` and `output` are valid for their sizes for the whole
            // synchronous call; callers pass plain-old-data types.
            unsafe {
                DeviceIoControl(
                    self.0,
                    code,
                    Some((input as *const I).cast()),
                    size_of::<I>() as u32,
                    Some((output as *mut O).cast()),
                    size_of::<O>() as u32,
                    Some(&mut returned),
                    None,
                )
            }
            .with_context(|| format!("DeviceIoControl({code:#x})"))?;
            Ok(returned as usize)
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// A battery device and the tag that identifies the battery in it.
    struct Battery {
        device: Device,
        tag: u32,
        info: BatteryInfo,
        /// Capacities and rate are relative, not in mWh and mW.
        relative: bool,
    }

    impl Battery {
        fn open(path: &str) -> anyhow::Result<Self> {
            let device = Device::open(path)?;
            let tag = query_tag(&device)?;
            let mut battery = Self {
                device,
                tag,
                info: BatteryInfo::default(),
                relative: false,
            };
            battery.describe()?;
            Ok(battery)
        }

        fn query<O>(
            &self,
            level: BATTERY_QUERY_INFORMATION_LEVEL,
            out: &mut O,
        ) -> anyhow::Result<usize> {
            let query = BATTERY_QUERY_INFORMATION {
                BatteryTag: self.tag,
                InformationLevel: level,
                AtRate: 0,
            };
            self.device
                .ioctl(IOCTL_BATTERY_QUERY_INFORMATION, &query, out)
        }

        fn text(&self, level: BATTERY_QUERY_INFORMATION_LEVEL) -> String {
            let mut buf = [0u16; 128];
            match self.query(level, &mut buf) {
                Ok(n) => String::from_utf16_lossy(&buf[..(n / 2).min(buf.len())])
                    .trim_end_matches('\0')
                    .trim()
                    .to_string(),
                Err(_) => String::new(),
            }
        }

        fn describe(&mut self) -> anyhow::Result<()> {
            let mut info = BATTERY_INFORMATION::default();
            self.query(BatteryInformation, &mut info)?;
            self.relative = info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0;
            let chemistry = String::from_utf8_lossy(&info.Chemistry)
                .trim_end_matches('\0')
                .trim()
                .to_string();
            self.info = BatteryInfo {
                name: self.text(BatteryDeviceName),
                manufacturer: self.text(BatteryManufactureName),
                chemistry,
                designed: if self.relative {
                    0
                } else {
                    info.DesignedCapacity
                },
                full: if self.relative {
                    0
                } else {
                    info.FullChargedCapacity
                },
                cycles: (info.CycleCount > 0).then_some(info.CycleCount),
            };
            Ok(())
        }

        fn status(&self) -> anyhow::Result<BatteryUse> {
            let wait = BATTERY_WAIT_STATUS {
                BatteryTag: self.tag,
                ..Default::default()
            };
            let mut status = BATTERY_STATUS::default();
            self.device
                .ioctl(IOCTL_BATTERY_QUERY_STATUS, &wait, &mut status)?;
            let state = status.PowerState;
            let known = |v: u32, unknown: u32| (v != unknown).then_some(v);
            Ok(BatteryUse {
                charge: known(status.Capacity, BATTERY_UNKNOWN_CAPACITY).filter(|_| !self.relative),
                full: self.info.full,
                rate: (status.Rate as u32 != BATTERY_UNKNOWN_RATE && !self.relative)
                    .then(|| f64::from(status.Rate) / 1000.),
                voltage: known(status.Voltage, BATTERY_UNKNOWN_VOLTAGE)
                    .map(|mv| f64::from(mv) / 1000.),
                power_online: state & BATTERY_POWER_ON_LINE != 0,
                charging: state & BATTERY_CHARGING != 0,
                discharging: state & BATTERY_DISCHARGING != 0,
                critical: state & BATTERY_CRITICAL != 0,
            })
        }
    }

    /// The tag of the battery in `device`; it changes when the battery does.
    fn query_tag(device: &Device) -> anyhow::Result<u32> {
        let wait = 0u32; // Do not wait for a battery to be inserted.
        let mut tag = 0u32;
        device.ioctl(IOCTL_BATTERY_QUERY_TAG, &wait, &mut tag)?;
        if tag == 0 {
            bail!("no battery in the slot");
        }
        Ok(tag)
    }

    fn open_batteries() -> Vec<(String, Battery)> {
        let paths = interfaces(&GUID_DEVICE_BATTERY)
            .inspect_err(|e| debug!("cannot list batteries: {e:#}"))
            .unwrap_or_default();
        paths
            .into_iter()
            .filter_map(|path| match Battery::open(&path) {
                Ok(battery) => Some((path, battery)),
                Err(e) => {
                    debug!("cannot read battery {path}: {e:#}");
                    None
                }
            })
            .collect()
    }

    /// The batteries in this machine as they describe themselves; a one-off
    /// query (~1 ms per battery).
    pub fn batteries() -> Vec<BatteryInfo> {
        open_batteries().into_iter().map(|(_, b)| b.info).collect()
    }

    /// Counters that may be missing on a machine (no meter, no thermal zone).
    fn add_optional(query: &Query, path: PCWSTR) -> Option<PDH_HCOUNTER> {
        query.add(path).inspect_err(|e| debug!("{e:#}")).ok()
    }

    /// Instance name → value, without `_Total`.
    fn by_name<T>(values: Vec<(String, T)>) -> impl Iterator<Item = (String, T)> {
        values.into_iter().filter(|(name, _)| name != TOTAL)
    }

    /// Rail name → (energy in picowatt-hours, meter time in milliseconds).
    type Rails = HashMap<String, (i64, i64)>;

    pub struct PowerCollector {
        query: Query,
        energy: Option<(PDH_HCOUNTER, PDH_HCOUNTER)>,
        zones: Option<(PDH_HCOUNTER, Option<PDH_HCOUNTER>, Option<PDH_HCOUNTER>)>,
        batteries: Vec<(String, Battery)>,
        /// The previous reading of each rail (energy, meter time), and when.
        previous: Option<(Instant, Rails)>,
    }

    impl PowerCollector {
        /// Opens the PDH query (~0.5 s) and the batteries.
        pub fn new() -> anyhow::Result<Self> {
            let query = Query::open()?;
            let energy = add_optional(&query, ENERGY).zip(add_optional(&query, ENERGY_TIME));
            let zones = add_optional(&query, ZONE_TEMPERATURE).map(|t| {
                (
                    t,
                    add_optional(&query, ZONE_PASSIVE_LIMIT),
                    add_optional(&query, ZONE_THROTTLE),
                )
            });
            Ok(Self {
                query,
                energy,
                zones,
                batteries: open_batteries(),
                previous: None,
            })
        }

        /// Each rail's energy and meter time now.
        fn rails_now(&self) -> anyhow::Result<Rails> {
            let Some((energy, time)) = self.energy else {
                return Ok(HashMap::new());
            };
            let times: HashMap<String, i64> = by_name(read_raw_array(time)?).collect();
            Ok(by_name(read_raw_array(energy)?)
                .filter_map(|(name, e)| {
                    let t = *times.get(&name)?;
                    Some((name, (e, t)))
                })
                .collect())
        }

        /// Rail power since the previous reading (over a fresh 200 ms span the
        /// first time, or after a pause), battery state and thermal zones.
        pub fn usage(&mut self) -> anyhow::Result<PowerUsage> {
            // A machine with neither meters nor zones can have an empty PDH
            // query. Battery status comes from device handles independently.
            let (rails, thermal) = match self.rail_power() {
                Ok(rails) => (rails, self.thermal()),
                Err(e) if e.downcast_ref::<PdhError>() == Some(&PdhError(PDH_NO_DATA)) => {
                    (Vec::new(), Vec::new())
                }
                Err(e) => return Err(e),
            };
            Ok(PowerUsage {
                rails,
                batteries: self.battery_status(),
                thermal,
            })
        }

        fn rail_power(&mut self) -> anyhow::Result<Vec<RailUse>> {
            let (start, before) = match self
                .previous
                .take()
                .filter(|(at, _)| at.elapsed() <= MAX_RATE_SPAN)
            {
                Some(previous) => previous,
                None => {
                    self.query.collect()?;
                    (Instant::now(), self.rails_now()?)
                }
            };
            if let Some(left) = MIN_RATE_SPAN.checked_sub(start.elapsed()) {
                std::thread::sleep(left);
            }
            self.query.collect()?;
            let now = self.rails_now()?;
            let mut rails: Vec<RailUse> = now
                .iter()
                .filter_map(|(name, &after)| {
                    let watts = watts_between(*before.get(name)?, after)?;
                    Some(RailUse {
                        name: name.clone(),
                        kind: RailKind::of(name),
                        watts,
                    })
                })
                .collect();
            rails.sort_by(|a, b| a.name.cmp(&b.name));
            self.previous = Some((Instant::now(), now));
            Ok(rails)
        }

        fn thermal(&self) -> Vec<ThermalZone> {
            let Some((temperature, passive, throttle)) = self.zones else {
                return Vec::new();
            };
            let read = |c: Option<PDH_HCOUNTER>| -> HashMap<String, f64> {
                c.and_then(|c| read_array(c, PDH_FMT(0)).ok())
                    .map(|v| by_name(v).collect())
                    .unwrap_or_default()
            };
            let passive = read(passive);
            let throttle = read(throttle);
            let mut zones: Vec<ThermalZone> = read(Some(temperature))
                .into_iter()
                .filter(|(_, tenths)| *tenths > 0.)
                .map(|(name, tenths)| ThermalZone {
                    passive_limit: passive.get(&name).copied(),
                    throttle_reasons: throttle.get(&name).map_or(0, |&r| r as u32),
                    ..ThermalZone::from_tenths_kelvin(name, tenths)
                })
                .collect();
            zones.sort_by(|a, b| a.name.cmp(&b.name));
            zones
        }

        /// Each battery's state; a battery that was swapped is described again.
        fn battery_status(&mut self) -> Vec<BatteryUse> {
            let mut out = Vec::with_capacity(self.batteries.len());
            for (path, battery) in &mut self.batteries {
                let status = battery.status().or_else(|_| {
                    battery.tag = query_tag(&battery.device)?;
                    battery.describe()?;
                    battery.status()
                });
                match status {
                    Ok(status) => out.push(status),
                    Err(e) => {
                        warn!("cannot read battery {path}: {e:#}");
                        out.push(BatteryUse::default());
                    }
                }
            }
            out
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn empty_power_query_needs_no_meters_or_zones() {
            let mut collector = PowerCollector {
                query: Query::open().expect("empty query"),
                energy: None,
                zones: None,
                batteries: Vec::new(),
                previous: None,
            };
            assert_eq!(collector.usage().expect("reading"), PowerUsage::default());
        }

        /// Live: rails give sensible power where the machine lists energy
        /// meters, every battery a status and thermal zones plausible temperatures.
        #[test]
        fn reads_rails_batteries_and_zones() {
            let infos = batteries();
            let mut collector = PowerCollector::new().expect("collector");
            let usage = collector.usage().expect("first reading");
            assert_eq!(usage.batteries.len(), infos.len());
            for b in &infos {
                assert!(b.full <= 2 * b.designed.max(b.full), "{b:?}");
            }
            if meters_present() {
                assert!(!usage.rails.is_empty(), "meters listed but no rails read");
                for rail in &usage.rails {
                    assert!((0. ..1000.).contains(&rail.watts), "{rail:?}");
                }
            }
            for zone in &usage.thermal {
                assert!((-40. ..150.).contains(&zone.celsius), "{zone:?}");
            }
            std::thread::sleep(Duration::from_millis(300));
            let again = collector.usage().expect("second reading");
            assert_eq!(again.rails.len(), usage.rails.len());
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::power::{BatteryInfo, PowerUsage};

    pub fn meters_present() -> bool {
        false
    }

    pub fn batteries() -> Vec<BatteryInfo> {
        Vec::new()
    }

    pub struct PowerCollector;

    impl PowerCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("the power collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<PowerUsage> {
            anyhow::bail!("the power collector is only available on Windows")
        }
    }
}
