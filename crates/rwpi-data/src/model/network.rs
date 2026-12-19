//! Network data model: adapters and their throughput, the Network view's chart
//! history, and per-application traffic and connections.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};
use crate::model::process_map::ProcessId;

/// What kind of link an adapter is.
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
pub enum AdapterKind {
    Ethernet,
    WiFi,
    /// Mobile broadband (cellular).
    Mobile,
    Bluetooth,
    /// A tunnel (VPN, IPv6 transition); its traffic also passes another adapter.
    Tunnel,
    Other,
}

impl AdapterKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ethernet => "Ethernet",
            Self::WiFi => "Wi-Fi",
            Self::Mobile => "Mobile broadband",
            Self::Bluetooth => "Bluetooth",
            Self::Tunnel => "Tunnel",
            Self::Other => "Other",
        }
    }
}

/// An adapter as Windows describes it; changes only when it connects,
/// disconnects or renegotiates its link.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AdapterInfo {
    /// Identifies the adapter while Windows runs (its `NET_LUID`).
    pub luid: u64,
    /// The name the user gave it ("Ethernet", "Wi-Fi 2").
    pub name: String,
    /// The driver's description ("Intel(R) Wi-Fi 6E AX211 160MHz").
    pub description: String,
    pub kind: Option<AdapterKind>,
    /// A physical adapter rather than a virtual one (Hyper-V switch, VPN, …).
    pub hardware: bool,
    pub connected: bool,
    /// Link speeds in bits per second; 0 when unknown or disconnected.
    pub receive_link: u64,
    pub transmit_link: u64,
    /// "3C-22-FB-…"; `None` for adapters without one (tunnels).
    pub mac: Option<String>,
    pub mtu: u32,
}

/// An adapter's counters since it started (usually since Windows started).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AdapterCounters {
    pub received: u64,
    pub sent: u64,
    pub packets_received: u64,
    pub packets_sent: u64,
    pub receive_errors: u64,
    pub send_errors: u64,
    pub receive_discards: u64,
    pub send_discards: u64,
}

/// The IP configuration of an adapter.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AdapterAddresses {
    pub ipv4: Vec<IpAddr>,
    pub ipv6: Vec<IpAddr>,
    pub gateways: Vec<IpAddr>,
    pub dns_servers: Vec<IpAddr>,
    pub dns_suffix: Option<String>,
    pub dhcp: bool,
}

/// One reading of an adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterReading {
    pub info: AdapterInfo,
    pub counters: AdapterCounters,
}

/// Bytes per second received and sent.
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
pub struct Throughput {
    pub received: f64,
    pub sent: f64,
}

impl Throughput {
    fn from_bytes(received: u64, sent: u64, interval: Duration) -> Self {
        let seconds = interval.as_secs_f64();
        if seconds > 0. {
            Self {
                received: received as f64 / seconds,
                sent: sent as f64 / seconds,
            }
        } else {
            Self::default()
        }
    }

    pub fn total(self) -> f64 {
        self.received + self.sent
    }

    pub fn add(&mut self, other: Throughput) {
        self.received += other.received;
        self.sent += other.sent;
    }

    /// The busier direction as a share of its link speed; `None` when the speeds
    /// are unknown.
    pub fn utilization(self, info: &AdapterInfo) -> Option<f64> {
        let share = |bytes: f64, link: u64| (link > 0).then(|| bytes * 8. / link as f64);
        let shares = [
            share(self.received, info.receive_link),
            share(self.sent, info.transmit_link),
        ];
        shares.into_iter().flatten().reduce(f64::max)
    }
}

/// Throughput between two readings of an adapter's counters, `span` apart. A
/// counter that went back (the adapter restarted) counts as 0.
pub fn throughput(before: &AdapterCounters, now: &AdapterCounters, span: Duration) -> Throughput {
    let seconds = span.as_secs_f64();
    if seconds <= 0. {
        return Throughput::default();
    }
    let rate = |was: u64, is: u64| is.saturating_sub(was) as f64 / seconds;
    Throughput {
        received: rate(before.received, now.received),
        sent: rate(before.sent, now.sent),
    }
}

/// An adapter's throughput in a chart point, by its LUID: adapters come and go.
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
pub struct AdapterUse {
    pub luid: u64,
    pub throughput: Throughput,
}

/// What the Network view's charts and the toolbar's tab need, all cheap to read,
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
pub struct NetworkUsage {
    /// Through the physical adapters, or all listed ones when none is physical:
    /// a virtual adapter's traffic (VPN, Hyper-V switch) also passes a physical
    /// one, so adding it would count it twice.
    pub total: Throughput,
    /// The listed adapters, in the order of the sample.
    pub adapters: Vec<AdapterUse>,
    /// The highest share of its link speed any physical adapter used.
    pub utilization: Option<f64>,
}

/// The listed adapters of a reading and what they did since the previous one.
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
pub struct NetworkSample {
    pub adapters: Vec<AdapterSample>,
    pub usage: NetworkUsage,
}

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
pub struct AdapterSample {
    pub info: AdapterInfo,
    pub counters: AdapterCounters,
    pub throughput: Throughput,
    /// `None` when not read (yet).
    pub addresses: Option<AdapterAddresses>,
}

/// Rates between two readings of the adapters, `span` apart: the adapters of
/// `now` (the collector picks which to list), physical ones first, then by name.
/// Adapters new in `now` count from zero throughput.
pub fn network_sample(
    before: &[AdapterReading],
    now: &[AdapterReading],
    span: Duration,
) -> NetworkSample {
    let previous: HashMap<u64, &AdapterCounters> =
        before.iter().map(|a| (a.info.luid, &a.counters)).collect();
    let mut adapters: Vec<AdapterSample> = now
        .iter()
        .map(|a| AdapterSample {
            info: a.info.clone(),
            counters: a.counters,
            throughput: previous
                .get(&a.info.luid)
                .map(|was| throughput(was, &a.counters, span))
                .unwrap_or_default(),
            addresses: None,
        })
        .collect();
    adapters.sort_by(|a, b| {
        b.info
            .hardware
            .cmp(&a.info.hardware)
            .then_with(|| a.info.name.to_lowercase().cmp(&b.info.name.to_lowercase()))
            .then(a.info.luid.cmp(&b.info.luid))
    });
    let any_physical = adapters.iter().any(|a| a.info.hardware);
    let mut total = Throughput::default();
    let mut utilization: Option<f64> = None;
    for a in adapters.iter().filter(|a| a.info.hardware || !any_physical) {
        total.add(a.throughput);
        if let Some(u) = a.throughput.utilization(&a.info) {
            utilization = Some(utilization.map_or(u, |was| was.max(u)));
        }
    }
    let usage = NetworkUsage {
        total,
        adapters: adapters
            .iter()
            .map(|a| AdapterUse {
                luid: a.info.luid,
                throughput: a.throughput,
            })
            .collect(),
        utilization,
    };
    NetworkSample { adapters, usage }
}

/// Network use at one moment: a point of the Network view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: NetworkUsage,
}

impl NetworkUsePoint {
    /// The throughput of adapter `luid` at this point; `None` if it was not listed.
    pub fn adapter(&self, luid: u64) -> Option<Throughput> {
        self.usage
            .adapters
            .iter()
            .find(|a| a.luid == luid)
            .map(|a| a.throughput)
    }
}

impl Timed for NetworkUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type NetworkHistory = History<NetworkUsePoint>;

/// The top of a throughput chart in bits per second: 1, 2 or 4 × 10ⁿ, so the
/// quarter lines fall on round numbers, at least `bits` and at least 100 Kbps,
/// so an idle link does not magnify noise.
pub fn chart_scale(bits: f64) -> u64 {
    const MIN: u64 = 100_000;
    if !bits.is_finite() || bits <= MIN as f64 {
        return MIN;
    }
    let mut decade = 1u64;
    loop {
        for step in [1, 2, 4] {
            let candidate = step * decade;
            if candidate as f64 >= bits {
                return candidate;
            }
        }
        match decade.checked_mul(10) {
            Some(next) => decade = next,
            None => return u64::MAX,
        }
    }
}

/// Bits per second with a decimal unit, as link speeds are given: "0 bps",
/// "840 Kbps", "12.4 Mbps", "1.20 Gbps".
pub fn format_bits(bits: f64) -> String {
    const UNITS: [&str; 4] = ["Kbps", "Mbps", "Gbps", "Tbps"];
    if bits < 1000. {
        return format!("{:.0} bps", bits.max(0.));
    }
    let mut value = bits / 1000.;
    let mut unit = 0;
    while value >= 1000. && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    if value >= 100. {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10. {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Bytes per second as bits per second ([`format_bits`]).
pub fn format_throughput(bytes: f64) -> String {
    format_bits(bytes * 8.)
}

/// Bits per second in at most four characters, for the toolbar's tab: "0",
/// "840K", "12M", "1.2G".
pub fn format_bits_short(bits: f64) -> String {
    if bits < 1. {
        return "0".into();
    }
    if bits < 1000. {
        return format!("{bits:.0}");
    }
    let mut value = bits / 1000.;
    for unit in ["K", "M", "G"] {
        if value < 1000. || unit == "G" {
            return if value < 10. && value.fract() >= 0.05 {
                format!("{value:.1}{unit}")
            } else {
                format!("{value:.0}{unit}")
            };
        }
        value /= 1000.;
    }
    unreachable!("the loop returns at the last unit")
}

/// A TCP connection's state, as `MIB_TCP_STATE` numbers them.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum TcpState {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    DeleteTcb,
}

impl TcpState {
    /// From `MIB_TCP_STATE`.
    pub fn from_mib(state: u32) -> Option<Self> {
        Some(match state {
            1 => Self::Closed,
            2 => Self::Listen,
            3 => Self::SynSent,
            4 => Self::SynReceived,
            5 => Self::Established,
            6 => Self::FinWait1,
            7 => Self::FinWait2,
            8 => Self::CloseWait,
            9 => Self::Closing,
            10 => Self::LastAck,
            11 => Self::TimeWait,
            12 => Self::DeleteTcb,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Closed => "Closed",
            Self::Listen => "Listening",
            Self::SynSent => "Connecting",
            Self::SynReceived => "Accepting",
            Self::Established => "Established",
            Self::FinWait1 | Self::FinWait2 | Self::Closing | Self::LastAck => "Closing",
            Self::CloseWait => "Closed by peer",
            Self::TimeWait => "Time wait",
            Self::DeleteTcb => "Deleted",
        }
    }
}

/// A socket: a TCP connection or listener, or a UDP endpoint.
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
pub enum Socket {
    Tcp {
        local: SocketAddr,
        remote: SocketAddr,
        state: TcpState,
    },
    Udp {
        local: SocketAddr,
    },
}

impl Socket {
    pub fn local(&self) -> SocketAddr {
        match *self {
            Self::Tcp { local, .. } | Self::Udp { local } => local,
        }
    }
}

/// A socket and the process that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OwnedSocket {
    pub pid: u32,
    pub socket: Socket,
}

/// Bytes a process received and sent between two readings.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Traffic {
    pub received: u64,
    pub sent: u64,
    /// Subsets of the totals above, counted before events are grouped by PID.
    pub loopback_received: u64,
    pub loopback_sent: u64,
}

impl Traffic {
    pub fn external_received(self) -> u64 {
        self.received.saturating_sub(self.loopback_received)
    }

    pub fn external_sent(self) -> u64 {
        self.sent.saturating_sub(self.loopback_sent)
    }

    pub fn external_bytes(self) -> u64 {
        self.external_received() + self.external_sent()
    }

    pub fn external_rate(self, interval: Duration) -> Throughput {
        Throughput::from_bytes(self.external_received(), self.external_sent(), interval)
    }

    pub fn loopback_rate(self, interval: Duration) -> Throughput {
        Throughput::from_bytes(self.loopback_received, self.loopback_sent, interval)
    }

    pub fn add(&mut self, other: Traffic) {
        self.received += other.received;
        self.sent += other.sent;
        self.loopback_received += other.loopback_received;
        self.loopback_sent += other.loopback_sent;
    }

    pub fn is_empty(self) -> bool {
        self.received == 0 && self.sent == 0
    }
}

/// Socket counts of a process or an application.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct SocketCounts {
    /// TCP connections in any state but listening.
    pub connections: u32,
    pub established: u32,
    pub listening: u32,
    pub udp: u32,
}

impl SocketCounts {
    pub fn count(&mut self, socket: &Socket) {
        match socket {
            Socket::Tcp {
                state: TcpState::Listen,
                ..
            } => self.listening += 1,
            Socket::Tcp { state, .. } => {
                self.connections += 1;
                if *state == TcpState::Established {
                    self.established += 1;
                }
            }
            Socket::Udp { .. } => self.udp += 1,
        }
    }

    pub fn add(&mut self, other: SocketCounts) {
        self.connections += other.connections;
        self.established += other.established;
        self.listening += other.listening;
        self.udp += other.udp;
    }
}

/// What a process did on the network between two readings.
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
pub struct ProcessNetwork {
    /// Non-loopback bytes per second, or `None` when traffic is not measured.
    pub throughput: Option<Throughput>,
    /// Raw interval counters, including the loopback subset.
    pub traffic: Traffic,
    pub counts: SocketCounts,
    pub sockets: Vec<Socket>,
}

/// Per-process network use at one moment, keyed by process instance; the
/// Applications view groups it by the CPU sample taken in the same pass.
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
pub struct AppsNetwork {
    pub processes: HashMap<ProcessId, ProcessNetwork>,
    /// Time the traffic covers.
    pub interval: Duration,
    /// Traffic per process is measured (an event trace, elevated).
    pub traffic: bool,
    /// Non-loopback bytes per second of processes that started and exited unseen.
    pub unattributed: Throughput,
    /// TCP connections owned by no process (closed ones waiting out `TIME_WAIT`).
    pub orphaned: u32,
}

impl AppsNetwork {
    /// The combined use of `processes`.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> ProcessNetwork {
        let mut sum = ProcessNetwork {
            throughput: self.traffic.then(Throughput::default),
            ..ProcessNetwork::default()
        };
        for id in processes {
            if let Some(p) = self.processes.get(id) {
                if let (Some(total), Some(t)) = (&mut sum.throughput, p.throughput) {
                    total.add(t);
                }
                sum.traffic.add(p.traffic);
                sum.counts.add(p.counts);
            }
        }
        sum
    }
}

/// Traffic added up per process instance over a period (since the app started,
/// or since the user cleared), from the trace's per-PID counts as they are read.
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
pub struct NetworkPeriod {
    pub processes: HashMap<ProcessId, Traffic>,
    /// Traffic of PIDs not in the process list it was resolved with (processes
    /// that started and exited unseen).
    pub unattributed: Traffic,
    /// How long traffic was counted during the period: the trace may have been
    /// stopped while no page needed it.
    pub covered: Duration,
}

impl NetworkPeriod {
    /// Adds traffic by PID, counted over `span`, resolving PIDs with `instance`
    /// (see [`instance_of_pid`]).
    pub fn add(
        &mut self,
        instance: impl Fn(u32) -> Option<ProcessId>,
        traffic: &HashMap<u32, Traffic>,
        span: Duration,
    ) {
        self.covered += span;
        for (&pid, &t) in traffic {
            match (pid != 0).then(|| instance(pid)).flatten() {
                Some(id) => self.processes.entry(id).or_default().add(t),
                None => self.unattributed.add(t),
            }
        }
    }

    /// The combined traffic of `processes`.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> Traffic {
        let mut sum = Traffic::default();
        for id in processes {
            if let Some(t) = self.processes.get(id) {
                sum.add(*t);
            }
        }
        sum
    }

    /// Everything counted, attributed or not.
    pub fn total(&self) -> Traffic {
        let mut total = self.unattributed;
        for t in self.processes.values() {
            total.add(*t);
        }
        total
    }
}

/// The process instance a PID stands for among `processes`: the running one, or
/// else the one that exited last (it may have sent data before exiting).
pub fn instance_of_pid(processes: &[(ProcessId, bool)]) -> impl Fn(u32) -> Option<ProcessId> + '_ {
    let mut by_pid: HashMap<u32, (ProcessId, bool)> = HashMap::new();
    for &(id, running) in processes {
        by_pid
            .entry(id.pid)
            .and_modify(|best| {
                let better = (running, id.create_time) > (best.1, best.0.create_time);
                if better {
                    *best = (id, running);
                }
            })
            .or_insert((id, running));
    }
    move |pid| by_pid.get(&pid).map(|&(id, _)| id)
}

/// Per-process network use from the sockets and, when measured, the traffic by
/// PID over `interval`; PIDs are resolved by `instance` (see
/// [`instance_of_pid`]).
pub fn apps_network(
    instance: impl Fn(u32) -> Option<ProcessId>,
    sockets: &[OwnedSocket],
    traffic: Option<&HashMap<u32, Traffic>>,
    interval: Duration,
) -> AppsNetwork {
    let mut network = AppsNetwork {
        interval,
        traffic: traffic.is_some(),
        ..AppsNetwork::default()
    };
    let new = |traffic: bool| ProcessNetwork {
        throughput: traffic.then(Throughput::default),
        ..ProcessNetwork::default()
    };
    for owned in sockets {
        // Closed connections waiting out TIME_WAIT belong to no process (PID 0).
        let Some(id) = (owned.pid != 0).then(|| instance(owned.pid)).flatten() else {
            network.orphaned += u32::from(matches!(owned.socket, Socket::Tcp { .. }));
            continue;
        };
        let p = network
            .processes
            .entry(id)
            .or_insert_with(|| new(traffic.is_some()));
        p.counts.count(&owned.socket);
        p.sockets.push(owned.socket);
    }
    for (&pid, &t) in traffic.into_iter().flatten() {
        match (pid != 0).then(|| instance(pid)).flatten() {
            Some(id) => {
                let p = network.processes.entry(id).or_insert_with(|| new(true));
                p.traffic.add(t);
                p.throughput = Some(p.traffic.external_rate(interval));
            }
            None => network.unattributed.add(t.external_rate(interval)),
        }
    }
    network
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(luid: u64, name: &str, hardware: bool, connected: bool) -> AdapterInfo {
        AdapterInfo {
            luid,
            name: name.into(),
            hardware,
            connected,
            receive_link: 1_000_000_000,
            transmit_link: 1_000_000_000,
            ..AdapterInfo::default()
        }
    }

    fn reading(info: AdapterInfo, received: u64, sent: u64) -> AdapterReading {
        AdapterReading {
            info,
            counters: AdapterCounters {
                received,
                sent,
                ..AdapterCounters::default()
            },
        }
    }

    #[test]
    fn throughput_is_bytes_per_second_and_survives_a_reset() {
        let was = AdapterCounters {
            received: 1000,
            sent: 500,
            ..Default::default()
        };
        let now = AdapterCounters {
            received: 3000,
            sent: 100,
            ..Default::default()
        };
        let t = throughput(&was, &now, Duration::from_secs(2));
        assert_eq!(
            t,
            Throughput {
                received: 1000.,
                sent: 0.
            }
        );
        assert_eq!(
            throughput(&was, &now, Duration::ZERO),
            Throughput::default()
        );
    }

    #[test]
    fn total_counts_physical_adapters_only() {
        let wifi = adapter(1, "Wi-Fi", true, true);
        let vpn = adapter(2, "VPN", false, true);
        let before = [reading(wifi.clone(), 0, 0), reading(vpn.clone(), 0, 0)];
        let now = [reading(vpn, 400, 40), reading(wifi, 1000, 100)];
        let s = network_sample(&before, &now, Duration::from_secs(1));
        let names: Vec<_> = s.adapters.iter().map(|a| a.info.name.as_str()).collect();
        assert_eq!(names, ["Wi-Fi", "VPN"]);
        assert_eq!(
            s.usage.total,
            Throughput {
                received: 1000.,
                sent: 100.
            }
        );
        // 1000 B/s of a 1 Gbps link.
        assert_eq!(s.usage.utilization, Some(8000. / 1e9));
        assert_eq!(s.usage.adapters.len(), 2);
    }

    #[test]
    fn without_physical_adapters_all_listed_ones_count() {
        let a = adapter(1, "vEthernet", false, true);
        let s = network_sample(
            &[reading(a.clone(), 0, 0)],
            &[reading(a, 10, 20)],
            Duration::from_secs(1),
        );
        assert_eq!(
            s.usage.total,
            Throughput {
                received: 10.,
                sent: 20.
            }
        );
    }

    #[test]
    fn a_new_adapter_starts_at_zero() {
        let a = adapter(1, "Ethernet", true, true);
        let s = network_sample(&[], &[reading(a, 5000, 5000)], Duration::from_secs(1));
        assert_eq!(s.usage.total, Throughput::default());
    }

    #[test]
    fn chart_scale_is_one_two_or_four_times_a_power_of_ten() {
        assert_eq!(chart_scale(0.), 100_000);
        assert_eq!(chart_scale(f64::NAN), 100_000);
        assert_eq!(chart_scale(100_001.), 200_000);
        assert_eq!(chart_scale(350_000.), 400_000);
        assert_eq!(chart_scale(400_001.), 1_000_000);
        assert_eq!(chart_scale(1.5e9), 2_000_000_000);
    }

    #[test]
    fn formats_bits() {
        assert_eq!(format_bits(0.), "0 bps");
        assert_eq!(format_bits(999.), "999 bps");
        assert_eq!(format_bits(840_000.), "840 Kbps");
        assert_eq!(format_bits(12_400_000.), "12.4 Mbps");
        assert_eq!(format_bits(1_200_000_000.), "1.20 Gbps");
        assert_eq!(format_throughput(1_000_000.), "8.00 Mbps");
        assert_eq!(format_bits_short(0.4), "0");
        assert_eq!(format_bits_short(800.), "800");
        assert_eq!(format_bits_short(840_000.), "840K");
        assert_eq!(format_bits_short(1_234_000.), "1.2M");
        assert_eq!(format_bits_short(1_000_000.), "1M");
        assert_eq!(format_bits_short(12_400_000.), "12M");
        assert_eq!(format_bits_short(999_400_000.), "999M");
        assert_eq!(format_bits_short(2.5e12), "2500G");
    }

    fn id(pid: u32, create_time: u64) -> ProcessId {
        ProcessId { pid, create_time }
    }

    #[test]
    fn a_pid_stands_for_its_running_instance_or_the_latest_exited_one() {
        let processes = [
            (id(7, 1), false),
            (id(7, 5), true),
            (id(7, 9), false),
            (id(8, 1), false),
            (id(8, 3), false),
        ];
        let instance = instance_of_pid(&processes);
        assert_eq!(instance(7), Some(id(7, 5)));
        assert_eq!(instance(8), Some(id(8, 3)));
        assert_eq!(instance(9), None);
    }

    #[test]
    fn groups_sockets_and_traffic_by_process() {
        let addr = |s: &str| s.parse::<SocketAddr>().expect("address");
        let tcp = |pid, state| OwnedSocket {
            pid,
            socket: Socket::Tcp {
                local: addr("10.0.0.2:50000"),
                remote: addr("1.1.1.1:443"),
                state,
            },
        };
        let sockets = [
            tcp(10, TcpState::Established),
            tcp(10, TcpState::Listen),
            tcp(10, TcpState::CloseWait),
            tcp(0, TcpState::TimeWait),
            OwnedSocket {
                pid: 11,
                socket: Socket::Udp {
                    local: addr("0.0.0.0:53"),
                },
            },
        ];
        let traffic: HashMap<u32, Traffic> = [
            (
                10,
                Traffic {
                    received: 4000,
                    sent: 200,
                    ..Traffic::default()
                },
            ),
            (
                12,
                Traffic {
                    received: 100,
                    sent: 0,
                    ..Traffic::default()
                },
            ),
        ]
        .into();
        let processes = [(id(10, 1), true), (id(11, 1), true)];
        let n = apps_network(
            instance_of_pid(&processes),
            &sockets,
            Some(&traffic),
            Duration::from_secs(2),
        );
        assert!(n.traffic);
        assert_eq!(n.orphaned, 1);
        assert_eq!(
            n.unattributed,
            Throughput {
                received: 50.,
                sent: 0.
            }
        );
        let p = &n.processes[&id(10, 1)];
        assert_eq!(
            p.counts,
            SocketCounts {
                connections: 2,
                established: 1,
                listening: 1,
                udp: 0
            }
        );
        assert_eq!(
            p.throughput,
            Some(Throughput {
                received: 2000.,
                sent: 100.
            })
        );
        let udp = &n.processes[&id(11, 1)];
        assert_eq!(udp.counts.udp, 1);
        assert_eq!(udp.throughput, Some(Throughput::default()));

        let both = n.sum(&[id(10, 1), id(11, 1), id(99, 1)]);
        assert_eq!(both.counts.connections, 2);
        assert_eq!(both.counts.udp, 1);
        assert_eq!(
            both.traffic,
            Traffic {
                received: 4000,
                sent: 200,
                ..Traffic::default()
            }
        );

        // Unmeasured traffic stays unknown rather than zero.
        let unmeasured = apps_network(
            instance_of_pid(&processes),
            &sockets,
            None,
            Duration::from_secs(2),
        );
        assert_eq!(unmeasured.processes[&id(10, 1)].throughput, None);
        assert_eq!(unmeasured.sum(&[id(10, 1)]).throughput, None);
    }

    #[test]
    fn loopback_is_a_subset_across_processes_and_intervals() {
        let a = id(7, 1);
        let b = id(8, 2);
        let processes = [(a, true), (b, true)];
        let local = Traffic {
            received: 300,
            sent: 200,
            loopback_received: 300,
            loopback_sent: 200,
        };
        let mixed = Traffic {
            received: 125,
            sent: 90,
            loopback_received: 25,
            loopback_sent: 40,
        };
        let batch = HashMap::from([(7, local), (8, mixed), (0, local)]);
        let span = Duration::from_secs(2);
        let live = apps_network(instance_of_pid(&processes), &[], Some(&batch), span);
        let row = live.sum(&[a, b]);
        assert_eq!(
            row.throughput,
            Some(Throughput {
                received: 50.,
                sent: 25.
            })
        );
        assert_eq!(live.unattributed, Throughput::default());
        assert_eq!(live.sum(&[a]).throughput, Some(Throughput::default()));
        assert_eq!(
            row.traffic.loopback_rate(span),
            Throughput {
                received: 162.5,
                sent: 120.
            }
        );
        assert_eq!(row.throughput.expect("measured").total(), 75.);
        assert_eq!(
            row.traffic.external_rate(Duration::ZERO),
            Throughput::default()
        );
        assert_eq!(live.sum(&[a]).traffic.external_bytes(), 0);
        let mut period = NetworkPeriod::default();
        for _ in 0..2 {
            period.add(instance_of_pid(&processes), &batch, span);
        }
        assert_eq!(period.sum(&[a, b]).external_bytes(), 300);
        assert_eq!(period.sum(&[a, b]).loopback_sent, 480);
        assert_eq!(period.unattributed.external_bytes(), 0);
    }

    #[test]
    fn a_period_adds_traffic_up_per_instance() {
        let traffic = |pairs: &[(u32, u64)]| -> HashMap<u32, Traffic> {
            pairs
                .iter()
                .map(|&(pid, bytes)| {
                    (
                        pid,
                        Traffic {
                            received: bytes,
                            sent: bytes / 2,
                            ..Traffic::default()
                        },
                    )
                })
                .collect()
        };
        let mut period = NetworkPeriod::default();
        // PID 7 runs as instance (7, 1) at first, and as (7, 9) after reuse.
        let first = [(id(7, 1), true), (id(8, 1), true)];
        period.add(
            instance_of_pid(&first),
            &traffic(&[(7, 100), (8, 10), (0, 5)]),
            Duration::from_secs(2),
        );
        let later = [(id(7, 1), false), (id(7, 9), true), (id(8, 1), true)];
        period.add(
            instance_of_pid(&later),
            &traffic(&[(7, 40), (8, 10), (99, 3)]),
            Duration::from_secs(3),
        );
        assert_eq!(period.covered, Duration::from_secs(5));
        assert_eq!(period.processes[&id(7, 1)].received, 100);
        assert_eq!(period.processes[&id(7, 9)].received, 40);
        assert_eq!(
            period.processes[&id(8, 1)],
            Traffic {
                received: 20,
                sent: 10,
                ..Traffic::default()
            }
        );
        // PID 0 (no owner) and unknown PIDs are counted, not attributed.
        assert_eq!(
            period.unattributed,
            Traffic {
                received: 8,
                sent: 3,
                ..Traffic::default()
            }
        );
        assert_eq!(period.sum(&[id(7, 1), id(7, 9)]).received, 140);
        assert_eq!(period.total().received, 168);
    }

    #[test]
    fn utilization_takes_the_busier_direction() {
        let info = AdapterInfo {
            receive_link: 100_000_000,
            transmit_link: 10_000_000,
            ..AdapterInfo::default()
        };
        let t = Throughput {
            received: 1_250_000.,
            sent: 625_000.,
        };
        assert_eq!(t.utilization(&info), Some(0.5));
        assert_eq!(t.utilization(&AdapterInfo::default()), None);
    }
}
