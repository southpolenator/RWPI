//! Power data model: the energy meters' rails (RAPL), batteries and thermal
//! zones, and the Power view's chart history.
//!
//! Windows exposes the processor's energy counters as running totals in
//! picowatt-hours with a millisecond timestamp, so power is the difference of
//! two readings over the meter's own time.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};

/// One picowatt-hour in joules.
const PICOWATT_HOUR: f64 = 3.6e-9;

/// What part of the machine an energy meter's rail measures, from its name
/// (Intel and AMD name RAPL domains alike: "RAPL_Package0_PKG").
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum RailKind {
    /// The processor package: cores, graphics and the rest of the chip.
    Package,
    /// The processor cores (RAPL PP0), part of the package.
    Cores,
    /// Integrated graphics (RAPL PP1), part of the package.
    Graphics,
    /// The memory (RAPL DRAM), outside the package.
    Memory,
    /// The whole platform (RAPL Psys), where reported.
    Platform,
    Other,
}

impl RailKind {
    /// The kind of a rail named `name`: by its last `_` part.
    pub fn of(name: &str) -> Self {
        let domain = name.rsplit('_').next().unwrap_or(name).to_ascii_uppercase();
        match domain.as_str() {
            "PKG" | "PACKAGE" => RailKind::Package,
            "PP0" | "CORE" | "CORES" => RailKind::Cores,
            "PP1" | "GFX" | "GRAPHICS" | "GPU" => RailKind::Graphics,
            "DRAM" | "MEMORY" => RailKind::Memory,
            "PSYS" | "PLATFORM" => RailKind::Platform,
            _ => RailKind::Other,
        }
    }
}

/// A rail's average power between two readings.
#[derive(
    Debug,
    Clone,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct RailUse {
    pub name: String,
    pub kind: RailKind,
    pub watts: f64,
}

/// Average power in watts of a meter that counted `energy` picowatt-hours in
/// total at `time` milliseconds: between two such readings. `None` when the
/// meter's time did not advance or its count went back (the meter was reset).
pub fn watts_between(before: (i64, i64), after: (i64, i64)) -> Option<f64> {
    let (energy0, time0) = before;
    let (energy1, time1) = after;
    let ms = time1.checked_sub(time0).filter(|&ms| ms > 0)?;
    let pwh = energy1.checked_sub(energy0).filter(|&e| e >= 0)?;
    Some(pwh as f64 * PICOWATT_HOUR / (ms as f64 / 1000.))
}

/// The processor's power split as the Power view's chart stacks it, in watts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Breakdown {
    pub cores: f64,
    pub graphics: f64,
    /// The package less cores and graphics: caches, memory controller, I/O,
    /// media and display engines, NPU.
    pub rest_of_package: f64,
    pub memory: f64,
}

impl Breakdown {
    pub fn total(&self) -> f64 {
        self.cores + self.graphics + self.rest_of_package + self.memory
    }
}

/// A battery's state at a reading.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct BatteryUse {
    /// Charge left (mWh), if reported.
    pub charge: Option<u32>,
    /// Charge when full (mWh), from the battery's description.
    pub full: u32,
    /// Watts flowing in (positive, charging) or out (negative), if reported.
    pub rate: Option<f64>,
    /// Volts, if reported.
    pub voltage: Option<f64>,
    pub power_online: bool,
    pub charging: bool,
    pub discharging: bool,
    pub critical: bool,
}

impl BatteryUse {
    /// Charge left as a share (0–1) of a full charge.
    pub fn level(&self) -> Option<f64> {
        let charge = self.charge?;
        (self.full > 0).then(|| (f64::from(charge) / f64::from(self.full)).min(1.))
    }

    /// Watts drawn from the battery, 0 when it is not discharging.
    pub fn discharge(&self) -> f64 {
        self.rate.map_or(0., |r| (-r).max(0.))
    }

    /// Watts going into the battery, 0 when it is not charging.
    pub fn charge_rate(&self) -> f64 {
        self.rate.map_or(0., |r| r.max(0.))
    }

    /// Time until empty at the current rate, while discharging.
    pub fn time_to_empty(&self) -> Option<Duration> {
        let watts = self.discharge();
        let charge = f64::from(self.charge?) / 1000.;
        (self.discharging && watts > 0.).then(|| Duration::from_secs_f64(charge / watts * 3600.))
    }

    /// Time until full at the current rate, while charging.
    pub fn time_to_full(&self) -> Option<Duration> {
        let watts = self.charge_rate();
        let missing = f64::from(self.full.saturating_sub(self.charge?)) / 1000.;
        (self.charging && watts > 0.).then(|| Duration::from_secs_f64(missing / watts * 3600.))
    }

    /// "Charging", "Discharging", "Plugged in, not charging", …
    pub fn state(&self) -> &'static str {
        if self.charging {
            "Charging"
        } else if self.discharging {
            "Discharging"
        } else if self.power_online {
            "Plugged in, not charging"
        } else {
            "Idle"
        }
    }
}

/// A battery as it describes itself; read once at startup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatteryInfo {
    pub name: String,
    pub manufacturer: String,
    /// "LiP", "LION", …
    pub chemistry: String,
    /// Charge when new (mWh).
    pub designed: u32,
    /// Charge when full now (mWh).
    pub full: u32,
    /// Charge cycles, if reported.
    pub cycles: Option<u32>,
}

impl BatteryInfo {
    /// Full charge as a share of the designed charge (wear), if both are known.
    pub fn health(&self) -> Option<f64> {
        (self.designed > 0 && self.full > 0)
            .then(|| f64::from(self.full) / f64::from(self.designed))
    }

    /// The chemistry's usual name: "Lithium polymer" for "LiP".
    pub fn chemistry_name(&self) -> String {
        match self.chemistry.to_ascii_uppercase().as_str() {
            "LIP" => "Lithium polymer".into(),
            "LION" | "LI-I" => "Lithium-ion".into(),
            "NIMH" => "Nickel-metal hydride".into(),
            "NICD" => "Nickel-cadmium".into(),
            "PBAC" => "Lead-acid".into(),
            "RAM" => "Rechargeable alkaline-manganese".into(),
            _ => self.chemistry.clone(),
        }
    }
}

/// An ACPI thermal zone at a reading.
#[derive(
    Debug,
    Clone,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ThermalZone {
    /// "\_TZ.THM0".
    pub name: String,
    pub celsius: f64,
    /// How far passive cooling lets the processors run, 0–100 % (100: no limit).
    pub passive_limit: Option<f64>,
    /// Nonzero while the zone throttles the processors.
    pub throttle_reasons: u32,
}

impl ThermalZone {
    /// From the counters: tenths of a kelvin.
    pub fn from_tenths_kelvin(name: String, tenths: f64) -> Self {
        Self {
            name,
            celsius: tenths / 10. - 273.15,
            passive_limit: None,
            throttle_reasons: 0,
        }
    }
}

/// Everything the Power view and the toolbar's tab show at one reading; cheap,
/// so it is sampled even while the view is hidden.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct PowerUsage {
    /// Average power of each energy meter rail since the previous reading.
    pub rails: Vec<RailUse>,
    /// One per battery, in the order of [`BatteryInfo`]s.
    pub batteries: Vec<BatteryUse>,
    pub thermal: Vec<ThermalZone>,
}

impl PowerUsage {
    /// Watts of all rails of `kind` (several packages add up); `None` without one.
    pub fn of(&self, kind: RailKind) -> Option<f64> {
        let mut rails = self.rails.iter().filter(|r| r.kind == kind).peekable();
        rails.peek()?;
        Some(rails.map(|r| r.watts).sum())
    }

    /// The processor's power by part, where a package rail is reported. Cores
    /// and graphics are part of the package; what the package used beyond them
    /// is the rest (clamped at 0: the rails are not read at the same instant).
    pub fn breakdown(&self) -> Option<Breakdown> {
        let package = self.of(RailKind::Package)?;
        let cores = self.of(RailKind::Cores).unwrap_or(0.);
        let graphics = self.of(RailKind::Graphics).unwrap_or(0.);
        Some(Breakdown {
            cores,
            graphics,
            rest_of_package: (package - cores - graphics).max(0.),
            memory: self.of(RailKind::Memory).unwrap_or(0.),
        })
    }

    /// The processor's and memory's power: the toolbar tab's figure. Without a
    /// package rail, the rails that are not part of another added up.
    pub fn total(&self) -> Option<f64> {
        if let Some(b) = self.breakdown() {
            return Some(b.total());
        }
        let mut parts = self
            .rails
            .iter()
            .filter(|r| matches!(r.kind, RailKind::Memory | RailKind::Other))
            .peekable();
        parts.peek()?;
        Some(parts.map(|r| r.watts).sum())
    }

    /// Watts all batteries deliver (positive) or take in (negative), where
    /// any reports a rate.
    pub fn battery_draw(&self) -> Option<f64> {
        let mut rates = self.batteries.iter().filter_map(|b| b.rate).peekable();
        rates.peek()?;
        Some(-rates.sum::<f64>())
    }
}

/// Power at one moment: a point of the Power view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct PowerUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: PowerUsage,
    /// The battery's draw split into what the energy meters see and the rest,
    /// where the history allows it ([`split_battery_draw`]).
    pub split: Option<BatterySplit>,
}

impl Timed for PowerUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type PowerHistory = History<PowerUsePoint>;

/// How far the battery's reported rate lags the power actually drawn.
/// Measured on battery: the rate took 36–49 s to
/// follow a step, and the difference to RAPL was steadiest with RAPL shifted
/// by 40 s (±0.56 W over 2-minute windows, against ±1.3 W unshifted).
pub const BATTERY_DELAY: Duration = Duration::from_secs(40);
/// Both sides of the split are averaged over this long: shorter windows leave
/// the battery's own noise (its rate moves by watts between readings).
pub const SPLIT_WINDOW: Duration = Duration::from_secs(120);

/// The battery's draw, averaged over [`SPLIT_WINDOW`], split into the
/// processor and memory (the energy meters, averaged over the same span
/// [`BATTERY_DELAY`] earlier) and the rest of the machine (display, voltage
/// regulator losses, storage, wireless, …).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatterySplit {
    pub battery: f64,
    pub processor: f64,
}

impl BatterySplit {
    /// What the energy meters do not see; 0 at least.
    pub fn rest(&self) -> f64 {
        (self.battery - self.processor).max(0.)
    }
}

/// The split at the newest of `run` (consecutive points, oldest first, without
/// gaps): `None` unless the run covers [`SPLIT_WINDOW`] + [`BATTERY_DELAY`],
/// the batteries discharged throughout the window and the meters were read
/// throughout theirs.
pub fn split_battery_draw(run: &[PowerUsePoint]) -> Option<BatterySplit> {
    let newest = run.last()?.at;
    let oldest = run.first()?.at;
    if newest.saturating_duration_since(oldest) < SPLIT_WINDOW + BATTERY_DELAY {
        return None;
    }
    let age = |p: &PowerUsePoint| newest.saturating_duration_since(p.at);
    let mean = |values: Vec<Option<f64>>| -> Option<f64> {
        let n = values.len();
        let sum = values.into_iter().sum::<Option<f64>>()?;
        (n > 0).then(|| sum / n as f64)
    };
    let battery = mean(
        run.iter()
            .filter(|p| age(p) < SPLIT_WINDOW)
            .map(|p| {
                let discharging = p.usage.batteries.iter().any(|b| b.discharging);
                p.usage.battery_draw().filter(|_| discharging)
            })
            .collect(),
    )?;
    let processor = mean(
        run.iter()
            .filter(|p| (BATTERY_DELAY..SPLIT_WINDOW + BATTERY_DELAY).contains(&age(p)))
            .map(|p| p.usage.total())
            .collect(),
    )?;
    Some(BatterySplit { battery, processor })
}

/// The top of a power chart in watts: 2, 4 or 8 × 10ⁿ at least `watts` and at
/// least 4 W, so the quarter lines fall on round values (5, 10, 15 W of 20)
/// and an idle machine does not magnify noise.
pub fn chart_scale(watts: f64) -> f64 {
    const MIN: f64 = 4.;
    let watts = watts.max(MIN);
    let mut decade = 10f64.powf(watts.log10().floor()) / 10.;
    loop {
        for step in [2., 4., 8.] {
            if step * decade >= watts {
                return step * decade;
            }
        }
        decade *= 10.;
    }
}

/// Power: "850 mW", "4.25 W", "12.3 W", "145 W".
pub fn format_watts(watts: f64) -> String {
    let w = watts.abs();
    if w < 1. {
        format!("{:.0} mW", watts * 1000.)
    } else if w < 10. {
        format!("{watts:.2} W")
    } else if w < 100. {
        format!("{watts:.1} W")
    } else {
        format!("{watts:.0} W")
    }
}

/// Power on the toolbar's tab, which has room for four characters: "0.8W",
/// "9.5W", "12W", "145W".
pub fn format_watts_short(watts: f64) -> String {
    if watts < 9.95 {
        format!("{watts:.1}W")
    } else {
        format!("{watts:.0}W")
    }
}

/// Energy in watt-hours: "80.0 Wh".
pub fn format_watt_hours(milliwatt_hours: u32) -> String {
    format!("{:.1} Wh", f64::from(milliwatt_hours) / 1000.)
}

/// A battery's time left: "45 min", "2 h 05 min".
pub fn format_time_left(time: Duration) -> String {
    let minutes = (time.as_secs() + 30) / 60;
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {:02} min", minutes / 60, minutes % 60)
    }
}

/// Gives every point of `history` the split [`split_battery_draw`] makes from
/// the points up to it, as if each had been computed when it arrived: for a
/// history with older points merged in front (the RWPI service's).
pub fn fill_splits(history: &mut PowerHistory) {
    let reach = SPLIT_WINDOW + BATTERY_DELAY;
    let mut splits = Vec::with_capacity(history.points().len());
    for run in history.runs() {
        for end in 0..run.len() {
            let newest = run[end].at;
            // Only the last `reach` matters, and the point just before it shows
            // that the run covers it.
            let first =
                run[..end].partition_point(|p| newest.saturating_duration_since(p.at) > reach);
            splits.push(split_battery_draw(&run[first.saturating_sub(1)..=end]));
        }
    }
    for (point, split) in history.points_mut().iter_mut().zip(splits) {
        point.split = split;
    }
}

/// One application's energy in one of Windows' energy estimates (the Energy
/// Estimation Engine, E3), by component. Energies are in millijoules
/// (checked: E3's record of the package rail over 42.7 s gave 7.77 W, as RAPL
/// read then).
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct EnergyRecord {
    /// An image path ("\Device\HarddiskVolume3\…\firefox.exe"), a package or
    /// service name, or an energy meter rail ("EMI_RAPL_Package0_PKG").
    pub app: String,
    pub cpu: u64,
    pub gpu: u64,
    /// A model (brightness and panel), charged to the application in front.
    pub display: u64,
    pub disk: u64,
    pub network: u64,
    /// Mobile broadband.
    pub mbb: u64,
    pub npu: u64,
    pub loss: u64,
    pub other: u64,
    /// What an energy meter rail measured (rail records only).
    pub emi: u64,
}

impl EnergyRecord {
    /// An energy meter rail's record, not an application's.
    pub fn is_rail(&self) -> bool {
        self.app.starts_with("EMI_")
    }

    /// The application's energy over every component (millijoules).
    pub fn total(&self) -> u64 {
        self.cpu
            + self.gpu
            + self.display
            + self.disk
            + self.network
            + self.mbb
            + self.npu
            + self.loss
            + self.other
    }

    fn add(&mut self, other: &EnergyRecord) {
        self.cpu += other.cpu;
        self.gpu += other.gpu;
        self.display += other.display;
        self.disk += other.disk;
        self.network += other.network;
        self.mbb += other.mbb;
        self.npu += other.npu;
        self.loss += other.loss;
        self.other += other.other;
        self.emi += other.emi;
    }

    /// A short name: the file name of an image path, a package name without
    /// its version and publisher, a rail without "EMI_".
    pub fn name(&self) -> &str {
        if let Some(rail) = self.app.strip_prefix("EMI_") {
            return rail;
        }
        let file = self.app.rsplit(['\\', '/']).next().unwrap_or(&self.app);
        if !self.app.contains('\\') {
            if let Some((package, _)) = file.split_once('_') {
                return package;
            }
        }
        file
    }
}

/// One estimate of E3: what every application used over its interval.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct EnergyCycle {
    /// FILETIME when Windows reported the cycle. Preserved on service replay.
    pub ended_at: u64,
    /// The interval the records cover (milliseconds).
    pub duration_ms: u64,
    pub records: Vec<EnergyRecord>,
}

/// E3 components in a common unit, W for a cycle or Wh for a period.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EnergyComponents {
    pub cpu: f64,
    pub gpu: f64,
    pub display: f64,
    pub disk: f64,
    pub network: f64,
    pub mbb: f64,
    pub npu: f64,
    pub loss: f64,
    pub other: f64,
}

impl EnergyComponents {
    /// Every component together.
    pub fn total(&self) -> f64 {
        self.cpu
            + self.gpu
            + self.display
            + self.disk
            + self.network
            + self.mbb
            + self.npu
            + self.loss
            + self.other
    }

    /// Mobile broadband, losses and other: what E3 reports beyond the
    /// components it names on their own.
    pub fn rest(&self) -> f64 {
        self.mbb + self.loss + self.other
    }

    /// Adds `share` of `other`.
    pub fn add_share(&mut self, other: &EnergyComponents, share: f64) {
        self.cpu += other.cpu * share;
        self.gpu += other.gpu * share;
        self.display += other.display * share;
        self.disk += other.disk * share;
        self.network += other.network * share;
        self.mbb += other.mbb * share;
        self.npu += other.npu * share;
        self.loss += other.loss * share;
        self.other += other.other * share;
    }
}

impl EnergyCycle {
    fn watts(&self, millijoules: u64) -> f64 {
        if self.duration_ms == 0 {
            0.
        } else {
            millijoules as f64 / self.duration_ms as f64
        }
    }

    /// Every application's energy by component, as average power.
    pub fn components(&self) -> EnergyComponents {
        let mut sum = EnergyRecord::default();
        for record in self.records.iter().filter(|r| !r.is_rail()) {
            sum.add(record);
        }
        self.power_of(&sum)
    }

    /// `record`'s energy by component, as average power over the interval.
    pub fn power_of(&self, sum: &EnergyRecord) -> EnergyComponents {
        EnergyComponents {
            cpu: self.watts(sum.cpu),
            gpu: self.watts(sum.gpu),
            display: self.watts(sum.display),
            disk: self.watts(sum.disk),
            network: self.watts(sum.network),
            mbb: self.watts(sum.mbb),
            npu: self.watts(sum.npu),
            loss: self.watts(sum.loss),
            other: self.watts(sum.other),
        }
    }

    /// Applications with their records added up (one may have several: per
    /// user, per interactivity state), as average power per component, the
    /// most power first.
    pub fn applications(&self) -> Vec<(EnergyRecord, f64)> {
        let mut by_app: HashMap<&str, EnergyRecord> = HashMap::new();
        for record in self.records.iter().filter(|r| !r.is_rail()) {
            by_app
                .entry(&record.app)
                .or_insert_with(|| EnergyRecord {
                    app: record.app.clone(),
                    ..EnergyRecord::default()
                })
                .add(record);
        }
        let mut apps: Vec<(EnergyRecord, f64)> = by_app
            .into_values()
            .map(|r| {
                let watts = self.watts(r.total());
                (r, watts)
            })
            .filter(|(_, watts)| *watts > 0.)
            .collect();
        apps.sort_by(|a, b| b.1.total_cmp(&a.1));
        apps
    }

    /// The energy meter rails E3 read over the interval, as average power.
    pub fn rails(&self) -> Vec<(&str, f64)> {
        self.records
            .iter()
            .filter(|r| r.is_rail())
            .map(|r| (r.name(), self.watts(r.emi)))
            .collect()
    }
}

/// E3's energy it could not attribute to any application or component (the
/// battery's drain beyond its estimates).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct UnknownEnergy {
    /// The interval it covers (100 ns units).
    pub duration: u64,
    /// In units of 1/`scale` millijoule.
    pub energy: u64,
    pub scale: u64,
}

impl UnknownEnergy {
    /// Average power over the interval. Units as read: one event of ~191 s
    /// gave ~7.6 W, what the battery delivered beyond RAPL and the display
    /// then (~8 W); not confirmed otherwise.
    pub fn watts(&self) -> Option<f64> {
        let secs = self.duration as f64 * 1e-7;
        (secs > 0. && self.scale > 0).then(|| self.energy as f64 / self.scale as f64 / 1000. / secs)
    }
}

/// What an E3 trace delivers.
#[derive(
    Debug,
    Clone,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum EnergyEvent {
    Cycle(EnergyCycle),
    Unknown(UnknownEnergy),
}

/// Windows' latest energy estimate: its newest cycle, and the latest energy
/// it could not attribute.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EnergyEstimate {
    pub cycle: EnergyCycle,
    pub unknown: Option<UnknownEnergy>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rail(name: &str, watts: f64) -> RailUse {
        RailUse {
            name: name.into(),
            kind: RailKind::of(name),
            watts,
        }
    }

    #[test]
    fn names_rails_by_their_domain() {
        assert_eq!(RailKind::of("RAPL_Package0_PKG"), RailKind::Package);
        assert_eq!(RailKind::of("RAPL_Package0_PP0"), RailKind::Cores);
        assert_eq!(RailKind::of("RAPL_Package0_PP1"), RailKind::Graphics);
        assert_eq!(RailKind::of("RAPL_Package0_DRAM"), RailKind::Memory);
        assert_eq!(RailKind::of("RAPL_Package0_PSYS"), RailKind::Platform);
        assert_eq!(RailKind::of("Something"), RailKind::Other);
    }

    #[test]
    fn power_from_two_readings_of_a_meter() {
        // Measured: 3,363,404,444 pWh over 1,016 ms is 11.92 W, as PDH's own
        // Power counter said (11,920 mW).
        let w = watts_between(
            (789_325_135_384_444, 750_848_947),
            (789_328_498_788_888, 750_849_963),
        )
        .expect("advanced");
        assert!((w - 11.917).abs() < 0.01, "{w}");
        assert_eq!(watts_between((10, 5), (20, 5)), None, "no time passed");
        assert_eq!(watts_between((20, 5), (10, 6)), None, "meter reset");
    }

    #[test]
    fn breakdown_splits_the_package_and_adds_memory() {
        let usage = PowerUsage {
            rails: vec![
                rail("RAPL_Package0_PKG", 10.),
                rail("RAPL_Package0_PP0", 6.),
                rail("RAPL_Package0_PP1", 1.),
                rail("RAPL_Package0_DRAM", 0.25),
            ],
            ..PowerUsage::default()
        };
        let b = usage.breakdown().expect("package");
        assert_eq!((b.cores, b.graphics, b.rest_of_package), (6., 1., 3.));
        assert_eq!(usage.total(), Some(10.25));
        // Rails read a moment apart can exceed the package: the rest is 0.
        let skewed = PowerUsage {
            rails: vec![rail("X_PKG", 5.), rail("X_PP0", 5.2)],
            ..PowerUsage::default()
        };
        assert_eq!(skewed.breakdown().map(|b| b.rest_of_package), Some(0.));
        // Without a package rail, rails that are not part of one add up.
        let other = PowerUsage {
            rails: vec![rail("A_CORE", 3.), rail("B_DRAM", 1.), rail("C_SOC", 2.)],
            ..PowerUsage::default()
        };
        assert_eq!(other.breakdown(), None);
        assert_eq!(other.total(), Some(3.));
        assert_eq!(PowerUsage::default().total(), None);
    }

    #[test]
    fn battery_times_follow_the_rate() {
        let discharging = BatteryUse {
            charge: Some(40_000),
            full: 80_000,
            rate: Some(-10.),
            discharging: true,
            ..BatteryUse::default()
        };
        assert_eq!(discharging.level(), Some(0.5));
        assert_eq!(discharging.discharge(), 10.);
        assert_eq!(
            discharging.time_to_empty(),
            Some(Duration::from_secs(4 * 3600))
        );
        assert_eq!(discharging.time_to_full(), None);
        let charging = BatteryUse {
            rate: Some(20.),
            charging: true,
            discharging: false,
            ..discharging
        };
        assert_eq!(charging.time_to_full(), Some(Duration::from_secs(2 * 3600)));
        let usage = PowerUsage {
            batteries: vec![discharging],
            ..PowerUsage::default()
        };
        assert_eq!(usage.battery_draw(), Some(10.));
    }

    /// A point `secs` after `start`: RAPL package `rapl` W, the battery
    /// delivering `battery` W (charging if negative).
    fn point(start: Instant, secs: u64, rapl: f64, battery: f64) -> PowerUsePoint {
        PowerUsePoint {
            at: start + Duration::from_secs(secs),
            interval: Duration::from_secs(1),
            usage: PowerUsage {
                rails: vec![rail("X_PKG", rapl)],
                batteries: vec![BatteryUse {
                    rate: Some(-battery),
                    discharging: battery > 0.,
                    charging: battery < 0.,
                    ..BatteryUse::default()
                }],
                ..PowerUsage::default()
            },
            split: None,
        }
    }

    #[test]
    fn splits_the_battery_draw_with_the_meters_read_earlier() {
        let start = Instant::now();
        // The processor steps from 5 to 10 W at 100 s; the battery's rate,
        // 8 W more, follows 40 s later.
        let run: Vec<_> = (0..=300)
            .map(|s| {
                let rapl = if s < 100 { 5. } else { 10. };
                let battery = if s < 140 { 13. } else { 18. };
                point(start, s, rapl, battery)
            })
            .collect();
        let split = split_battery_draw(&run).expect("long enough");
        assert!((split.processor - 10.).abs() < 1e-9, "{split:?}");
        assert!((split.rest() - 8.).abs() < 1e-9, "{split:?}");
        // Mid-step, aligned by the delay, the rest stays 8 W.
        let mid = split_battery_draw(&run[..=200]).expect("long enough");
        assert!((mid.rest() - 8.).abs() < 1e-9, "{mid:?}");
        // Too short a run, or the battery charging within the window: no split.
        assert_eq!(split_battery_draw(&run[..150]), None);
        let mut plugged = run.clone();
        plugged[280] = point(start, 280, 10., -5.);
        assert_eq!(split_battery_draw(&plugged), None);
    }

    #[test]
    fn filled_splits_equal_those_made_point_by_point() {
        let start = Instant::now();
        // Two runs (a gap at 400–500 s), the processor and battery varying.
        let points: Vec<_> = (0..400)
            .chain(500..900)
            .map(|s| {
                let rapl = 5. + (s % 37) as f64 / 10.;
                let battery = 12. + (s % 53) as f64 / 10.;
                point(start, s, rapl, battery)
            })
            .collect();
        let mut live = PowerHistory::new(Duration::from_secs(3600));
        for p in &points {
            live.push(p.clone());
            let split = live.runs().last().and_then(split_battery_draw);
            if let Some(newest) = live.points_mut().last_mut() {
                newest.split = split;
            }
        }
        let mut merged = PowerHistory::new(Duration::from_secs(3600));
        merged.merge_older(points);
        fill_splits(&mut merged);
        assert_eq!(merged.points(), live.points());
        let with_split = live.points().iter().filter(|p| p.split.is_some()).count();
        // Each run has a split from 160 s on.
        assert_eq!(with_split, 2 * (400 - 160));
    }

    #[test]
    fn energy_cycles_add_up_by_component_and_application() {
        let record = |app: &str, cpu, display, emi| EnergyRecord {
            app: app.into(),
            cpu,
            display,
            emi,
            ..EnergyRecord::default()
        };
        // From a recorded cycle: the package rail, 331,540 mJ over 42,669 ms.
        let cycle = EnergyCycle {
            ended_at: 0,
            duration_ms: 42_669,
            records: vec![
                record("EMI_RAPL_Package0_PKG", 0, 0, 331_540),
                record(r"\Device\HarddiskVolume3\Zed\Zed.exe", 40_000, 58_884, 0),
                record(r"\Device\HarddiskVolume3\Zed\Zed.exe", 2_669, 0, 0),
                record(
                    "MicrosoftWindows.Client.CBS_1000.26100_x64__cw5n",
                    4_267,
                    0,
                    0,
                ),
            ],
        };
        let rails = cycle.rails();
        assert_eq!(rails.len(), 1);
        assert_eq!(rails[0].0, "RAPL_Package0_PKG");
        assert!((rails[0].1 - 7.77).abs() < 0.01, "{rails:?}");
        let c = cycle.components();
        assert!((c.cpu - 1.1).abs() < 1e-4, "{c:?}");
        assert!((c.display - 1.38).abs() < 0.001, "{c:?}");
        let apps = cycle.applications();
        assert_eq!(apps.len(), 2, "rails are not applications; Zed once");
        assert_eq!(apps[0].0.name(), "Zed.exe");
        assert!((apps[0].1 - 2.38).abs() < 0.001, "{apps:?}");
        assert_eq!(apps[1].0.name(), "MicrosoftWindows.Client.CBS");
    }

    #[test]
    fn unknown_energy_as_power() {
        // The recorded event: ~191 s, ~7.6 W.
        let unknown = UnknownEnergy {
            duration: 1_911_580_070,
            energy: 1_460_824_000,
            scale: 1000,
        };
        let w = unknown.watts().expect("interval");
        assert!((w - 7.64).abs() < 0.01, "{w}");
        assert_eq!(UnknownEnergy::default().watts(), None);
    }

    #[test]
    fn chart_scale_is_two_four_or_eight_times_a_power_of_ten() {
        assert_eq!(chart_scale(0.), 4.);
        assert_eq!(chart_scale(4.1), 8.);
        assert_eq!(chart_scale(9.84), 20.);
        assert_eq!(chart_scale(12.), 20.);
        assert_eq!(chart_scale(27.), 40.);
        assert_eq!(chart_scale(40.), 40.);
        assert_eq!(chart_scale(41.), 80.);
        assert_eq!(chart_scale(95.), 200.);
    }

    #[test]
    fn formats_power() {
        assert_eq!(format_watts(0.234), "234 mW");
        assert_eq!(format_watts(4.251), "4.25 W");
        assert_eq!(format_watts(12.34), "12.3 W");
        assert_eq!(format_watts(145.2), "145 W");
        assert_eq!(format_watts_short(0.84), "0.8W");
        assert_eq!(format_watts_short(9.96), "10W");
        assert_eq!(format_watts_short(145.), "145W");
        assert_eq!(format_watt_hours(80_650), "80.7 Wh");
        assert_eq!(format_time_left(Duration::from_secs(45 * 60)), "45 min");
        assert_eq!(
            format_time_left(Duration::from_secs(125 * 60)),
            "2 h 05 min"
        );
    }

    #[test]
    fn battery_health_and_chemistry() {
        let b = BatteryInfo {
            chemistry: "LiP".into(),
            designed: 80_000,
            full: 72_000,
            ..BatteryInfo::default()
        };
        assert_eq!(b.health(), Some(0.9));
        assert_eq!(b.chemistry_name(), "Lithium polymer");
    }
}
