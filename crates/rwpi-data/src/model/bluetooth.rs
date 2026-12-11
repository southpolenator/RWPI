//! Bluetooth data model: radios, connected devices, their traffic, and the
//! Bluetooth view's chart history.
//!
//! Windows counts Bluetooth traffic per radio and per connected device, by kind
//! of link: Classic ACL (data and A2DP audio over BR/EDR), LE ACL (Bluetooth Low
//! Energy data: keyboards, mice, sensors) and SCO (two-way voice: headset calls).
//! It counts nothing per process: audio reaches a device through the audio
//! engine, input comes from it through drivers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};
use crate::model::network::Throughput;

/// Highest data rate of Classic Bluetooth (BR/EDR, 3 Mbps over the air), the
/// fastest kind of link Windows counts; the toolbar tab's meter is a share of
/// it. Protocol overhead keeps real throughput below about 2.1 Mbps.
pub const MAX_AIR_RATE: f64 = 3_000_000.;

/// A Bluetooth radio (adapter) as Windows describes it; fixed while the app
/// runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RadioInfo {
    /// Its address (48 bits).
    pub address: u64,
    /// The manufacturer of its chip, from the Bluetooth SIG's company
    /// identifiers; `None` for one not in [`manufacturer`]'s table.
    pub manufacturer: Option<&'static str>,
    /// Bluetooth SIG company identifier of the manufacturer.
    pub manufacturer_id: u16,
    /// Firmware version, as the manufacturer numbers it.
    pub lmp_subversion: u16,
    /// Bluetooth version of its link manager ([`bluetooth_version`]), when
    /// Windows reports it.
    pub lmp_version: Option<u8>,
}

/// What a connected device's radio told ours when they connected (the LMP
/// version exchange).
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
pub struct RemoteRadio {
    /// Bluetooth version of its link manager ([`bluetooth_version`]).
    pub lmp_version: u8,
    pub lmp_subversion: u16,
    /// Bluetooth SIG company identifier of its chip's maker ([`manufacturer`]).
    pub manufacturer_id: u16,
}

/// The Bluetooth Core Specification version an LMP version number stands for:
/// "5.4"; "LMP <n>" for a number newer than this table.
pub fn bluetooth_version(lmp: u8) -> String {
    const VERSIONS: [&str; 16] = [
        "1.0b",
        "1.1",
        "1.2",
        "2.0 + EDR",
        "2.1 + EDR",
        "3.0 + HS",
        "4.0",
        "4.1",
        "4.2",
        "5.0",
        "5.1",
        "5.2",
        "5.3",
        "5.4",
        "6.0",
        "6.1",
    ];
    VERSIONS
        .get(usize::from(lmp))
        .map_or_else(|| format!("LMP {lmp}"), |v| (*v).to_owned())
}

/// The version a connection runs at, with what each side supports: two sides
/// can use only what both support, so the lower of their versions. "5.4" when
/// both are known and equal, "5.0 (device 5.0, radio 5.4)" when they differ,
/// "5.4 (device)" without the radio's.
pub fn connection_version(device: u8, radio: Option<u8>) -> String {
    match radio {
        Some(radio) if radio == device => bluetooth_version(device),
        Some(radio) => format!(
            "{} (device {}, radio {})",
            bluetooth_version(device.min(radio)),
            bluetooth_version(device),
            bluetooth_version(radio)
        ),
        None => format!("{} (device)", bluetooth_version(device)),
    }
}

/// A Classic (BR/EDR) device the system knows, from its device list. LE-only
/// devices are not in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassicDevice {
    pub address: u64,
    pub name: String,
    /// Class of Device (24 bits): what the device says it is.
    pub class: u32,
    pub connected: bool,
    pub paired: bool,
}

/// Bytes per second of each kind of link; `received` is what the computer read
/// from the device, `sent` what it wrote to it.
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
pub struct LinkTraffic {
    /// Classic ACL: data and A2DP audio.
    pub classic: Throughput,
    /// LE ACL: Bluetooth Low Energy data.
    pub le: Throughput,
    /// SCO: voice (calls).
    pub sco: Throughput,
}

impl LinkTraffic {
    pub fn total(&self) -> Throughput {
        let mut total = self.classic;
        total.add(self.le);
        total.add(self.sco);
        total
    }

    pub fn add(&mut self, other: &LinkTraffic) {
        self.classic.add(other.classic);
        self.le.add(other.le);
        self.sco.add(other.sco);
    }
}

/// Parameters of a device's LE connection.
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
pub struct LeConnection {
    /// Time between connection events.
    pub interval: Duration,
    /// Connection events the device may skip when it has nothing to send.
    pub peripheral_latency: u32,
    /// Silence after which the connection counts as lost.
    pub supervision_timeout: Duration,
    /// Connection events per subrated event (1: not subrated).
    pub subrate_factor: u32,
}

impl LeConnection {
    /// From the raw counter values, which are the link layer's own units:
    /// 1.25 ms for the interval, 10 ms for the timeout. (Read as milliseconds,
    /// a keyboard measured with interval 18, latency 20 and timeout 210 would
    /// break the specification's rule that the timeout exceed
    /// `(1 + latency) × interval × 2`; in link-layer units it holds.)
    pub fn from_raw(interval: f64, latency: f64, timeout: f64, subrate: f64) -> Option<Self> {
        (interval > 0.).then(|| Self {
            interval: Duration::from_micros((interval * 1250.).round() as u64),
            peripheral_latency: latency.max(0.).round() as u32,
            supervision_timeout: Duration::from_millis((timeout.max(0.) * 10.).round() as u64),
            subrate_factor: subrate.max(1.).round() as u32,
        })
    }

    /// Longest time between connection events the device attends when idle.
    pub fn effective_interval(&self) -> Duration {
        self.interval * (1 + self.peripheral_latency) * self.subrate_factor.max(1)
    }
}

/// What a connected device did between two readings.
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
pub struct DeviceUse {
    /// Identifies the device: its PDH instance name, "MX Keys (cb60a1cec97f)".
    pub id: Arc<str>,
    /// "MX Keys".
    pub name: Arc<str>,
    /// Its address (48 bits), when the instance name carries it.
    pub address: Option<u64>,
    pub traffic: LinkTraffic,
    /// Connected over Classic (BR/EDR).
    pub classic: bool,
    /// Its LE connection, while it has one.
    pub le: Option<LeConnection>,
    /// LE Audio streams (connected isochronous streams) set up with it. Their
    /// audio is not ACL or SCO traffic, so it is not in `traffic`.
    pub audio_streams: u32,
    /// Its radio's version and maker, when Windows reports them.
    pub radio: Option<RemoteRadio>,
}

/// Addresses of the devices connected over each kind of link, as the system's
/// device nodes report them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Connections {
    pub classic: HashSet<u64>,
    pub le: HashSet<u64>,
}

/// Over which links a device with PDH counters is connected, as (Classic, LE);
/// `None` when it is not connected. Windows keeps counters for every paired
/// device, with the parameters of its last LE connection, so the counters alone
/// do not tell. Without `connections` (they could not be read), or for a device
/// whose address is not known, traffic shows a Classic link and the reported
/// parameters an LE one.
pub fn connected_links(
    address: Option<u64>,
    traffic: &LinkTraffic,
    le_reported: bool,
    connections: Option<&Connections>,
) -> Option<(bool, bool)> {
    let (classic, le) = match (address, connections) {
        (Some(address), Some(c)) => (c.classic.contains(&address), c.le.contains(&address)),
        _ => {
            let classic = traffic.classic.total() > 0. || traffic.sco.total() > 0.;
            let le = le_reported && (connections.is_none() || traffic.le.total() > 0.);
            (classic, le)
        }
    };
    (classic || le).then_some((classic, le))
}

/// What a radio did between two readings, and its connections.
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
pub struct RadioUse {
    /// "Intel(R) Wireless Bluetooth(R)".
    pub name: Arc<str>,
    pub traffic: LinkTraffic,
    pub classic_connections: u32,
    pub le_connections: u32,
    pub sco_connections: u32,
    /// LE Audio streams (connected isochronous streams).
    pub audio_streams: u32,
    /// A2DP audio streams encoded and sent by the radio itself rather than the
    /// computer.
    pub a2dp_offload: u32,
    /// Share of the time the radio listens, in percent: for Classic devices
    /// connecting to it (page scan), for Classic devices searching
    /// (inquiry scan), and for LE advertisements (1M and Coded PHY).
    pub page_scan: f32,
    pub inquiry_scan: f32,
    pub le_scan: f32,
    pub le_scan_coded: f32,
}

/// What the Bluetooth view's charts and the toolbar's tab need, all cheap to read
/// (PDH counters), so it is sampled even while the view is hidden.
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
pub struct BluetoothUsage {
    pub radios: Vec<RadioUse>,
    /// Connected devices, by name.
    pub devices: Vec<DeviceUse>,
}

impl BluetoothUsage {
    /// All traffic: the radios' (the devices' when no radio reported).
    pub fn total(&self) -> Throughput {
        let mut total = Throughput::default();
        if self.radios.is_empty() {
            for d in &self.devices {
                total.add(d.traffic.total());
            }
        } else {
            for r in &self.radios {
                total.add(r.traffic.total());
            }
        }
        total
    }

    /// The total as a share of [`MAX_AIR_RATE`], 0–1.
    pub fn air_share(&self) -> f64 {
        (self.total().total() * 8. / MAX_AIR_RATE).clamp(0., 1.)
    }

    pub fn device(&self, id: &str) -> Option<&DeviceUse> {
        self.devices.iter().find(|d| &*d.id == id)
    }
}

/// Bluetooth use at one moment: a point of the Bluetooth view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct BluetoothUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: BluetoothUsage,
}

impl Timed for BluetoothUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type BluetoothHistory = History<BluetoothUsePoint>;

/// Splits a `Bluetooth Device` instance name, "MX Keys (cb60a1cec97f)", into the
/// name and address. A duplicate instance's "#1" suffix is dropped. Names
/// without an address are kept whole.
pub fn parse_instance(instance: &str) -> (&str, Option<u64>) {
    let instance = strip_duplicate_suffix(instance);
    let parsed = instance
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once(" ("))
        .and_then(|(name, hex)| {
            (hex.len() == 12)
                .then(|| u64::from_str_radix(hex, 16).ok())
                .flatten()
                .map(|address| (name, address))
        });
    match parsed {
        Some((name, address)) => (name, Some(address)),
        None => (instance, None),
    }
}

/// PDH names a second instance of the same name "<name>#1".
pub fn strip_duplicate_suffix(instance: &str) -> &str {
    match instance.rsplit_once('#') {
        Some((name, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => instance,
    }
}

/// "BC:87:FA:25:2F:B5".
pub fn format_address(address: u64) -> String {
    (0..6)
        .rev()
        .map(|i| format!("{:02X}", (address >> (i * 8)) & 0xff))
        .collect::<Vec<_>>()
        .join(":")
}

/// A connection timing: "7.5 ms", "22.5 ms", "248 ms", "2.1 s".
pub fn format_timing(duration: Duration) -> String {
    let ms = duration.as_secs_f64() * 1000.;
    if ms < 100. {
        format!("{ms:.1} ms")
    } else if ms < 1000. {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.)
    }
}

/// What a Class of Device says the device is: "Headphones", "Keyboard", "Phone";
/// `None` when it says nothing more specific than its major class allows.
pub fn device_kind(class: u32) -> Option<&'static str> {
    let major = (class >> 8) & 0x1f;
    let minor = (class >> 2) & 0x3f;
    Some(match major {
        1 => "Computer",
        2 => "Phone",
        3 => "Network access point",
        4 => match minor {
            1 => "Headset",
            2 => "Hands-free",
            4 => "Microphone",
            5 => "Loudspeaker",
            6 => "Headphones",
            7 => "Portable audio",
            8 => "Car audio",
            10 => "Hi-Fi audio",
            _ => "Audio/video",
        },
        5 => match minor >> 4 {
            1 => "Keyboard",
            2 => "Pointing device",
            3 => "Keyboard and pointing device",
            _ => match minor & 0xf {
                1 => "Joystick",
                2 => "Gamepad",
                3 => "Remote control",
                _ => "Peripheral",
            },
        },
        6 => "Imaging",
        7 => "Wearable",
        8 => "Toy",
        9 => "Health",
        _ => return None,
    })
}

/// The chip makers most Bluetooth radios in PCs come from, by Bluetooth SIG
/// company identifier.
pub fn manufacturer(id: u16) -> Option<&'static str> {
    Some(match id {
        2 => "Intel",
        6 => "Microsoft",
        10 => "Qualcomm (CSR)",
        13 => "Texas Instruments",
        15 => "Broadcom",
        29 => "Qualcomm",
        70 => "MediaTek",
        93 => "Realtek",
        305 => "Cypress",
        _ => return None,
    })
}

/// How the computer is connected to a device: over Classic, LE or both (a
/// dual-mode device such as LE Audio headphones).
pub fn transports(device: &DeviceUse) -> &'static str {
    match (device.classic, device.le.is_some()) {
        (true, true) => "Classic + LE",
        (true, false) => "Classic",
        (false, true) => "LE",
        (false, false) => "Connected",
    }
}

/// Classic devices by address.
pub fn classic_by_address(devices: &[ClassicDevice]) -> HashMap<u64, &ClassicDevice> {
    devices.iter().map(|d| (d.address, d)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_instance_names() {
        assert_eq!(
            parse_instance("MX Keys (cb60a1cec97f)"),
            ("MX Keys", Some(0xcb60_a1ce_c97f))
        );
        assert_eq!(
            parse_instance("LE-Bose QC Ultra Headphones (bc87fa252fb5)#1"),
            ("LE-Bose QC Ultra Headphones", Some(0xbc87_fa25_2fb5))
        );
        assert_eq!(parse_instance("Speaker (left)"), ("Speaker (left)", None));
        assert_eq!(parse_instance("Odd"), ("Odd", None));
        assert_eq!(strip_duplicate_suffix("C# Device"), "C# Device");
    }

    #[test]
    fn formats_addresses() {
        assert_eq!(format_address(0xbc87_fa25_2fb5), "BC:87:FA:25:2F:B5");
        assert_eq!(format_address(1), "00:00:00:00:00:01");
        assert_eq!(format_timing(Duration::from_micros(7500)), "7.5 ms");
        assert_eq!(format_timing(Duration::from_micros(247_600)), "248 ms");
        assert_eq!(format_timing(Duration::from_millis(2100)), "2.1 s");
    }

    #[test]
    fn names_versions_and_the_one_a_connection_runs_at() {
        assert_eq!(bluetooth_version(13), "5.4");
        assert_eq!(bluetooth_version(3), "2.0 + EDR");
        assert_eq!(bluetooth_version(15), "6.1");
        assert_eq!(bluetooth_version(16), "LMP 16");
        // Measured: headphones and radio both 5.4.
        assert_eq!(connection_version(13, Some(13)), "5.4");
        assert_eq!(
            connection_version(9, Some(13)),
            "5.0 (device 5.0, radio 5.4)"
        );
        assert_eq!(
            connection_version(14, Some(13)),
            "5.4 (device 6.0, radio 5.4)"
        );
        assert_eq!(connection_version(13, None), "5.4 (device)");
    }

    #[test]
    fn names_device_classes() {
        // Headphones: major 4 (audio/video), minor 6.
        assert_eq!(device_kind(0x24_0418), Some("Headphones"));
        // Keyboard: major 5 (peripheral), minor 0x10.
        assert_eq!(device_kind(0x00_0540), Some("Keyboard"));
        assert_eq!(device_kind(0x00_0580), Some("Pointing device"));
        assert_eq!(device_kind(0x00_0508), Some("Gamepad"));
        assert_eq!(device_kind(0x5a_020c), Some("Phone"));
        assert_eq!(device_kind(0x1f00), None);
        assert_eq!(device_kind(0), None);
    }

    #[test]
    fn le_connections_are_read_in_link_layer_units() {
        let le = LeConnection::from_raw(18., 20., 210., 1.).expect("connected");
        assert_eq!(le.interval, Duration::from_micros(22_500));
        assert_eq!(le.supervision_timeout, Duration::from_millis(2100));
        assert_eq!(le.effective_interval(), Duration::from_micros(472_500));
        // The specification's rule holds.
        assert!(le.supervision_timeout > le.interval * (1 + le.peripheral_latency) * 2);
        assert_eq!(LeConnection::from_raw(0., 0., 0., 0.), None);
    }

    fn device(name: &str, classic_sent: f64, le: bool) -> DeviceUse {
        DeviceUse {
            id: name.into(),
            name: name.into(),
            traffic: LinkTraffic {
                classic: Throughput {
                    received: 0.,
                    sent: classic_sent,
                },
                ..LinkTraffic::default()
            },
            le: le.then(LeConnection::default),
            ..DeviceUse::default()
        }
    }

    #[test]
    fn totals_come_from_the_radios_when_they_report() {
        let mut usage = BluetoothUsage {
            radios: Vec::new(),
            devices: vec![device("a", 1000., false), device("b", 500., true)],
        };
        assert_eq!(usage.total().sent, 1500.);
        usage.radios.push(RadioUse {
            traffic: LinkTraffic {
                le: Throughput {
                    received: 10.,
                    sent: 1600.,
                },
                ..LinkTraffic::default()
            },
            ..RadioUse::default()
        });
        assert_eq!(usage.total().total(), 1610.);
        assert!(usage.device("b").is_some_and(|d| d.le.is_some()));
        // 375,000 bytes per second fill the meter.
        usage.radios[0].traffic.le.sent = 1e6;
        assert_eq!(usage.air_share(), 1.);
    }

    #[test]
    fn tells_transports_apart() {
        let classic = |mut d: DeviceUse| {
            d.classic = true;
            d
        };
        assert_eq!(transports(&classic(device("h", 0., true))), "Classic + LE");
        assert_eq!(transports(&classic(device("h", 4000., false))), "Classic");
        assert_eq!(transports(&device("k", 0., true)), "LE");
        assert_eq!(transports(&device("x", 0., false)), "Connected");
    }

    /// As measured: headphones connected over Classic only (their LE node is
    /// not connected, though PDH keeps LE parameters), a paired keyboard not
    /// connected at all (PDH still lists it, with its last LE parameters).
    #[test]
    fn only_connected_links_count() {
        const HEADPHONES: u64 = 0xbc87_fa25_2fb5;
        const KEYBOARD: u64 = 0xcb60_a1ce_c97f;
        let connections = Connections {
            classic: [HEADPHONES].into(),
            le: HashSet::new(),
        };
        let audio = device("h", 33_000., false).traffic;
        let idle = LinkTraffic::default();
        assert_eq!(
            connected_links(Some(HEADPHONES), &audio, true, Some(&connections)),
            Some((true, false))
        );
        assert_eq!(
            connected_links(Some(KEYBOARD), &idle, true, Some(&connections)),
            None
        );
        let typing = Connections {
            le: [KEYBOARD].into(),
            ..Connections::default()
        };
        assert_eq!(
            connected_links(Some(KEYBOARD), &idle, true, Some(&typing)),
            Some((false, true))
        );
        // Without an address: traffic shows the links; idle, it is left out.
        assert_eq!(
            connected_links(None, &audio, true, Some(&connections)),
            Some((true, false))
        );
        assert_eq!(connected_links(None, &idle, true, Some(&connections)), None);
        // Without the device nodes, the counters are all there is.
        assert_eq!(
            connected_links(Some(KEYBOARD), &idle, true, None),
            Some((false, true))
        );
        assert_eq!(connected_links(Some(KEYBOARD), &idle, false, None), None);
    }
}
