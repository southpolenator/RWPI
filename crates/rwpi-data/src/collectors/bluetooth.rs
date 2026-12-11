//! Bluetooth radios, connected devices and their traffic. Everything works
//! unelevated.
//!
//! Traffic comes from the PDH `Bluetooth Device(*)` and `Bluetooth Radio(*)`
//! counters: bytes read and written per second over Classic ACL, LE ACL and SCO
//! links, per paired device and per radio, with each device's LE connection
//! parameters and each radio's connections and scan duty cycles. A dual-mode
//! device (LE Audio headphones) has two instances of one name, which are added
//! up. PDH lists paired devices whether connected or not, and keeps the last LE
//! connection's parameters, so only devices whose Classic or LE device node is
//! connected are listed, with LE parameters only while LE is connected
//! (configuration manager: read again when the radios' connection counts
//! change, at least every minute; nothing of the devices is read while the
//! radios have no connection). The radios are listed once with the Bluetooth API
//! (`BluetoothFindFirstRadio`); Classic devices (with their Class of Device) are
//! listed again whenever the set of connected devices changes
//! (`BluetoothFindFirstDevice`, from the system's list, without an inquiry).

#[cfg(windows)]
pub use imp::{radios, BluetoothCollector};
#[cfg(not(windows))]
pub use stub::{radios, BluetoothCollector};

#[cfg(windows)]
mod imp {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::model::bluetooth::{
        connected_links, manufacturer, parse_instance, strip_duplicate_suffix, BluetoothUsage,
        ClassicDevice, Connections, DeviceUse, LeConnection, LinkTraffic, RadioInfo, RadioUse,
        RemoteRadio,
    };
    use crate::model::network::Throughput;
    use tracing::debug;
    use windows::core::{w, GUID, PCWSTR};
    use windows::Win32::Devices::Bluetooth::{
        BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindFirstRadio,
        BluetoothFindNextDevice, BluetoothFindNextRadio, BluetoothFindRadioClose,
        BluetoothGetRadioInfo, BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS,
        BLUETOOTH_FIND_RADIO_PARAMS, BLUETOOTH_RADIO_INFO,
    };
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
        CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
        CM_LOCATE_DEVNODE_NORMAL, CR_BUFFER_SMALL, CR_SUCCESS,
    };
    use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN};
    use windows::Win32::Foundation::DEVPROPKEY;
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};
    use windows::Win32::System::IO::DeviceIoControl;

    use crate::collectors::pdh::{self, read_array};

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speeds (the
    /// UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);
    /// The device nodes' connections are read again at least this often
    /// while devices are connected, even when the radios' counts are unchanged.
    const NODES_RECHECK: Duration = Duration::from_secs(60);

    /// Bytes read and written per second over each kind of link, as the device
    /// and radio objects both name them.
    const LINK_COUNTERS: [&str; 6] = [
        "Classic ACL bytes read/sec",
        "Classic ACL bytes written/sec",
        "LE ACL bytes read/sec",
        "LE ACL bytes written/sec",
        "SCO bytes read/sec",
        "SCO bytes written/sec",
    ];

    const LE_INTERVAL: PCWSTR = w!(r"\Bluetooth Device(*)\LE Connection Interval");
    const LE_LATENCY: PCWSTR = w!(r"\Bluetooth Device(*)\LE Peripheral Latency");
    const LE_TIMEOUT: PCWSTR = w!(r"\Bluetooth Device(*)\LE Connection Supervision Timeout");
    const LE_SUBRATE: PCWSTR = w!(r"\Bluetooth Device(*)\LE Subrate Factor");
    const DEVICE_CIS: PCWSTR = w!(r"\Bluetooth Device(*)\Established LE CIS Count");

    const CLASSIC_CONNECTIONS: PCWSTR = w!(r"\Bluetooth Radio(*)\Classic ACL Connections");
    const LE_CONNECTIONS: PCWSTR = w!(r"\Bluetooth Radio(*)\LE ACL Connections");
    const SCO_CONNECTIONS: PCWSTR = w!(r"\Bluetooth Radio(*)\SCO Connections");
    const RADIO_CIS: PCWSTR = w!(r"\Bluetooth Radio(*)\Established LE CIS Count");
    const A2DP_OFFLOAD: PCWSTR = w!(r"\Bluetooth Radio(*)\A2dp Offload Connections");
    const PAGE_SCAN: PCWSTR = w!(r"\Bluetooth Radio(*)\Page Scan Duty Cycle (%)");
    const INQUIRY_SCAN: PCWSTR = w!(r"\Bluetooth Radio(*)\Inquiry Scan Duty Cycle (%)");
    const LE_SCAN: PCWSTR = w!(r"\Bluetooth Radio(*)\LE Scan Duty Cycle (%) - Uncoded 1M Phy");
    const LE_SCAN_CODED: PCWSTR = w!(r"\Bluetooth Radio(*)\LE Scan Duty Cycle (%) - Coded Phy");

    struct Counters {
        /// [`LINK_COUNTERS`] of the devices and of the radios.
        device_links: [PDH_HCOUNTER; 6],
        radio_links: [PDH_HCOUNTER; 6],
        le_interval: PDH_HCOUNTER,
        le_latency: PDH_HCOUNTER,
        le_timeout: PDH_HCOUNTER,
        le_subrate: PDH_HCOUNTER,
        device_cis: PDH_HCOUNTER,
        classic_connections: PDH_HCOUNTER,
        le_connections: PDH_HCOUNTER,
        sco_connections: PDH_HCOUNTER,
        radio_cis: PDH_HCOUNTER,
        a2dp_offload: PDH_HCOUNTER,
        page_scan: PDH_HCOUNTER,
        inquiry_scan: PDH_HCOUNTER,
        le_scan: PDH_HCOUNTER,
        le_scan_coded: PDH_HCOUNTER,
    }

    pub struct BluetoothCollector {
        query: pdh::Query,
        counters: Counters,
        collected: Option<Instant>,
        /// Connected devices the Classic devices and `versions` were last listed
        /// for.
        listed_for: Option<Vec<Arc<str>>>,
        relisted: Option<Vec<ClassicDevice>>,
        /// Each connected device's radio, by address: what it reported when it
        /// connected, so asked again only when the connected devices change.
        versions: HashMap<u64, Option<RemoteRadio>>,
        /// Names handed out before, so every reading shares them.
        names: BTreeMap<String, (Arc<str>, Arc<str>)>,
        /// The device nodes' connections and when they were read (`None`
        /// inside: unreadable). Reading them is most of a reading's cost
        /// (~1.8 of ~2 ms), so they are read again only when the radios'
        /// connection counts no longer match them, or after [`NODES_RECHECK`].
        nodes: Option<(Instant, Option<Connections>)>,
    }

    impl BluetoothCollector {
        pub fn new() -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let links = |object: &str| -> anyhow::Result<[PDH_HCOUNTER; 6]> {
                let mut counters = [PDH_HCOUNTER::default(); 6];
                for (counter, name) in counters.iter_mut().zip(LINK_COUNTERS) {
                    let path: Vec<u16> = format!(r"\{object}(*)\{name}")
                        .encode_utf16()
                        .chain([0])
                        .collect();
                    *counter = query.add(PCWSTR(path.as_ptr()))?;
                }
                Ok(counters)
            };
            let counters = Counters {
                device_links: links("Bluetooth Device")?,
                radio_links: links("Bluetooth Radio")?,
                le_interval: query.add(LE_INTERVAL)?,
                le_latency: query.add(LE_LATENCY)?,
                le_timeout: query.add(LE_TIMEOUT)?,
                le_subrate: query.add(LE_SUBRATE)?,
                device_cis: query.add(DEVICE_CIS)?,
                classic_connections: query.add(CLASSIC_CONNECTIONS)?,
                le_connections: query.add(LE_CONNECTIONS)?,
                sco_connections: query.add(SCO_CONNECTIONS)?,
                radio_cis: query.add(RADIO_CIS)?,
                a2dp_offload: query.add(A2DP_OFFLOAD)?,
                page_scan: query.add(PAGE_SCAN)?,
                inquiry_scan: query.add(INQUIRY_SCAN)?,
                le_scan: query.add(LE_SCAN)?,
                le_scan_coded: query.add(LE_SCAN_CODED)?,
            };
            Ok(Self {
                query,
                counters,
                collected: None,
                listed_for: None,
                relisted: None,
                versions: HashMap::new(),
                names: BTreeMap::new(),
                nodes: None,
            })
        }

        /// Traffic since the previous reading (over a fresh 200 ms span the first
        /// time, or after a pause). Lists the Classic devices again, and asks
        /// the connected devices' versions, when the connected devices changed
        /// ([`take_relisted`](Self::take_relisted)).
        pub fn usage(&mut self) -> anyhow::Result<BluetoothUsage> {
            let mut usage = match self.try_usage() {
                Err(e) if pdh::is_rate_glitch(&e) => {
                    debug!("Bluetooth rates not computable, measuring afresh: {e:#}");
                    self.collected = None;
                    self.try_usage()
                }
                result => result,
            }?;
            let connected: Vec<Arc<str>> = usage.devices.iter().map(|d| d.id.clone()).collect();
            if self.listed_for.as_ref() != Some(&connected) {
                let started = Instant::now();
                let devices = classic_devices();
                debug!(
                    "listed {} Classic Bluetooth devices in {:?}",
                    devices.len(),
                    started.elapsed()
                );
                self.relisted = Some(devices);
                self.listed_for = Some(connected);
                // A device that reconnected (gone from a reading in between) is
                // asked again too.
                let started = Instant::now();
                self.versions = usage
                    .devices
                    .iter()
                    .filter_map(|d| d.address)
                    .map(|a| (a, remote_radio(a)))
                    .collect();
                debug!(
                    "asked {} Bluetooth devices' versions in {:?}",
                    self.versions.len(),
                    started.elapsed()
                );
            }
            for d in &mut usage.devices {
                d.radio = d
                    .address
                    .and_then(|a| self.versions.get(&a).copied().flatten());
            }
            Ok(usage)
        }

        fn try_usage(&mut self) -> anyhow::Result<BluetoothUsage> {
            let start = match self.collected.filter(|t| t.elapsed() <= MAX_RATE_SPAN) {
                Some(start) => start,
                None => {
                    self.query.collect()?;
                    Instant::now()
                }
            };
            if let Some(left) = MIN_RATE_SPAN.checked_sub(start.elapsed()) {
                std::thread::sleep(left);
            }
            self.query.collect()?;
            self.collected = Some(Instant::now());

            let c = &self.counters;
            let radios = by_instance(c.radio_links[0])?
                .into_keys()
                .map(|name| name.into())
                .collect::<Vec<Arc<str>>>();
            let radio_links = links(&c.radio_links)?;
            let [classic, le, sco, cis, offload] = [
                c.classic_connections,
                c.le_connections,
                c.sco_connections,
                c.radio_cis,
                c.a2dp_offload,
            ]
            .map(by_instance);
            let (classic, le, sco, cis, offload) = (classic?, le?, sco?, cis?, offload?);
            let [page, inquiry, le_scan, le_coded] =
                [c.page_scan, c.inquiry_scan, c.le_scan, c.le_scan_coded].map(by_instance);
            let (page, inquiry, le_scan, le_coded) = (page?, inquiry?, le_scan?, le_coded?);
            let radios = radios
                .into_iter()
                .map(|name| {
                    let count = |m: &BTreeMap<String, f64>| get(m, &name).round() as u32;
                    let share = |m: &BTreeMap<String, f64>| get(m, &name) as f32;
                    RadioUse {
                        traffic: radio_links.get(&*name).copied().unwrap_or_default(),
                        classic_connections: count(&classic),
                        le_connections: count(&le),
                        sco_connections: count(&sco),
                        audio_streams: count(&cis),
                        a2dp_offload: count(&offload),
                        page_scan: share(&page),
                        inquiry_scan: share(&inquiry),
                        le_scan: share(&le_scan),
                        le_scan_coded: share(&le_coded),
                        name,
                    }
                })
                .collect::<Vec<_>>();
            let connected = |count: fn(&RadioUse) -> u32| -> usize {
                radios.iter().map(|r| count(r) as usize).sum()
            };
            let devices = self.devices(
                connected(|r| r.classic_connections),
                connected(|r| r.le_connections),
            )?;
            Ok(BluetoothUsage { radios, devices })
        }

        /// Every connected device, by name, given how many Classic and LE
        /// connections the radios have.
        fn devices(&mut self, classic: usize, le: usize) -> anyhow::Result<Vec<DeviceUse>> {
            if classic == 0 && le == 0 {
                // Nothing to list: no device counters or device nodes to read.
                self.nodes = None;
                return Ok(Vec::new());
            }
            // PDH lists every paired device, connected or not.
            let connections = self.connections(classic, le);
            if connections.is_none() {
                debug!("Bluetooth device nodes unreadable; telling connections by traffic");
            }
            let c = &self.counters;
            let traffic = links(&c.device_links)?;
            let [interval, latency, timeout, subrate, cis] = [
                c.le_interval,
                c.le_latency,
                c.le_timeout,
                c.le_subrate,
                c.device_cis,
            ]
            .map(by_instance_max);
            let (interval, latency, timeout, subrate, cis) =
                (interval?, latency?, timeout?, subrate?, cis?);
            let mut devices = Vec::with_capacity(traffic.len());
            for (instance, traffic) in traffic {
                let at = |m: &BTreeMap<String, f64>| get(m, &instance);
                let address = parse_instance(&instance).1;
                let le =
                    LeConnection::from_raw(at(&interval), at(&latency), at(&timeout), at(&subrate));
                let Some((classic, le_connected)) =
                    connected_links(address, &traffic, le.is_some(), connections.as_ref())
                else {
                    continue;
                };
                let (id, name) = self
                    .names
                    .entry(instance.clone())
                    .or_insert_with(|| {
                        let (name, _) = parse_instance(&instance);
                        (instance.as_str().into(), name.into())
                    })
                    .clone();
                devices.push(DeviceUse {
                    address,
                    traffic,
                    classic,
                    // The last LE connection's parameters stay after it ends.
                    le: le.filter(|_| le_connected),
                    audio_streams: if le_connected {
                        at(&cis).round() as u32
                    } else {
                        0
                    },
                    // Filled in by `usage` from what the devices reported.
                    radio: None,
                    id,
                    name,
                });
            }
            devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
            // Names of devices gone a while ago need not be kept.
            if self.names.len() > 4 * devices.len() + 16 {
                self.names
                    .retain(|instance, _| devices.iter().any(|d| &*d.id == instance));
            }
            Ok(devices)
        }
    }

    impl BluetoothCollector {
        /// The device nodes' connections, read again only when they no longer
        /// match the radios' `classic` and `le` connection counts (a device
        /// connected or disconnected), were unreadable, or are older than
        /// [`NODES_RECHECK`] (one device replaced by another between two
        /// readings leaves the counts unchanged).
        fn connections(&mut self, classic: usize, le: usize) -> Option<Connections> {
            if let Some((read, Some(known))) = &self.nodes {
                if known.classic.len() == classic
                    && known.le.len() == le
                    && read.elapsed() < NODES_RECHECK
                {
                    return Some(known.clone());
                }
            }
            let fresh = connections();
            self.nodes = Some((Instant::now(), fresh.clone()));
            fresh
        }

        /// The Classic devices, when they were listed again since the last call.
        pub fn take_relisted(&mut self) -> Option<Vec<ClassicDevice>> {
            self.relisted.take()
        }
    }

    /// "Connected" of a device node: `{83DA6326-97A6-4088-9453-A1923F573B29}, 15`
    /// (a boolean). Not in the `windows` crate or documented; measured on
    /// Bluetooth device nodes, it is true exactly for the links the radio
    /// counts as connections (headphones' Classic node true and LE node false,
    /// with one Classic and no LE connection reported by the radio; a paired,
    /// disconnected keyboard false).
    const DEVPKEY_DEVICE_CONNECTED: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
        pid: 15,
    };

    /// Which devices are connected over Classic (`BTHENUM\DEV_<address>\…`
    /// device nodes) and LE (`BTHLE\DEV_<address>\…`); `None` when the device
    /// nodes cannot be listed.
    fn connections() -> Option<Connections> {
        let mut connections = Connections::default();
        for (enumerator, connected) in [
            (w!("BTHENUM"), &mut connections.classic),
            (w!("BTHLE"), &mut connections.le),
        ] {
            for id in device_ids(enumerator)? {
                if let Some(address) = device_address(&id) {
                    if is_connected(&id) {
                        connected.insert(address);
                    }
                }
            }
        }
        Some(connections)
    }

    /// Present device nodes of `enumerator`, by instance ID.
    fn device_ids(enumerator: PCWSTR) -> Option<Vec<String>> {
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        // Devices can appear between the calls; then ask again.
        for _ in 0..3 {
            let mut length = 0u32;
            // SAFETY: `length` is a valid out-pointer; `enumerator` is a
            // NUL-terminated string.
            if unsafe { CM_Get_Device_ID_List_SizeW(&mut length, enumerator, flags) } != CR_SUCCESS
            {
                return None;
            }
            let mut list = vec![0u16; length as usize];
            // SAFETY: the buffer is writable for its length.
            match unsafe { CM_Get_Device_ID_ListW(enumerator, &mut list, flags) } {
                CR_SUCCESS => {
                    return Some(
                        list.split(|&u| u == 0)
                            .filter(|id| !id.is_empty())
                            .map(String::from_utf16_lossy)
                            .collect(),
                    )
                }
                CR_BUFFER_SMALL => continue,
                _ => return None,
            }
        }
        None
    }

    /// The address in a device node's instance ID, `BTHLE\Dev_cb60a1cec97f\…`
    /// (the configuration manager's spelling; PowerShell shows `DEV_` and
    /// capitals); `None` for other nodes (a device's services).
    fn device_address(id: &str) -> Option<u64> {
        let node = id.split('\\').nth(1)?;
        let (prefix, hex) = node.split_at_checked(4)?;
        if !prefix.eq_ignore_ascii_case("dev_") {
            return None;
        }
        (hex.len() == 12)
            .then(|| u64::from_str_radix(hex, 16).ok())
            .flatten()
    }

    fn is_connected(id: &str) -> bool {
        let id: Vec<u16> = id.encode_utf16().chain([0]).collect();
        let mut node = 0u32;
        // SAFETY: `node` is a valid out-pointer; `id` is NUL-terminated.
        if unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) }
            != CR_SUCCESS
        {
            return false;
        }
        let mut kind = DEVPROPTYPE::default();
        let mut value = 0u8;
        let mut size = 1u32;
        // SAFETY: the key and out-pointers are valid; the buffer holds `size`
        // bytes, a boolean's size.
        let status = unsafe {
            CM_Get_DevNode_PropertyW(
                node,
                &DEVPKEY_DEVICE_CONNECTED,
                &mut kind,
                Some(&mut value),
                &mut size,
                0,
            )
        };
        status == CR_SUCCESS && kind == DEVPROP_TYPE_BOOLEAN && value != 0
    }

    fn get(values: &BTreeMap<String, f64>, instance: &str) -> f64 {
        values.get(instance).copied().unwrap_or(0.)
    }

    /// A counter's value per instance, duplicates of one name added up.
    fn by_instance(counter: PDH_HCOUNTER) -> anyhow::Result<BTreeMap<String, f64>> {
        let mut values = BTreeMap::new();
        for (instance, value) in read_array(counter, PDH_FMT(0))? {
            *values
                .entry(strip_duplicate_suffix(&instance).to_owned())
                .or_insert(0.) += value;
        }
        Ok(values)
    }

    /// As [`by_instance`], keeping the highest of duplicates: a dual-mode device's
    /// LE parameters are those of its LE instance, the other's are 0.
    fn by_instance_max(counter: PDH_HCOUNTER) -> anyhow::Result<BTreeMap<String, f64>> {
        let mut values = BTreeMap::new();
        for (instance, value) in read_array(counter, PDH_FMT(0))? {
            let entry = values
                .entry(strip_duplicate_suffix(&instance).to_owned())
                .or_insert(value);
            *entry = entry.max(value);
        }
        Ok(values)
    }

    /// The traffic of every instance of the six [`LINK_COUNTERS`].
    fn links(counters: &[PDH_HCOUNTER; 6]) -> anyhow::Result<BTreeMap<String, LinkTraffic>> {
        let mut traffic: BTreeMap<String, LinkTraffic> = BTreeMap::new();
        for (i, &counter) in counters.iter().enumerate() {
            for (instance, value) in by_instance(counter)? {
                let link = traffic.entry(instance).or_default();
                let throughput: &mut Throughput = match i / 2 {
                    0 => &mut link.classic,
                    1 => &mut link.le,
                    _ => &mut link.sco,
                };
                if i % 2 == 0 {
                    throughput.received = value;
                } else {
                    throughput.sent = value;
                }
            }
        }
        Ok(traffic)
    }

    fn from_wide(units: &[u16]) -> String {
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }

    /// An open radio handle, closed on drop.
    struct Radio(HANDLE);

    impl Drop for Radio {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by the find functions and is closed
            // once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    impl Radio {
        /// Every radio of the machine.
        fn all() -> Vec<Radio> {
            let mut radios = Vec::new();
            let params = BLUETOOTH_FIND_RADIO_PARAMS {
                dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
            };
            let mut radio = HANDLE::default();
            // SAFETY: `params` is initialized with its size; `radio` is a valid
            // out-pointer.
            let Ok(find) = (unsafe { BluetoothFindFirstRadio(&params, &mut radio) }) else {
                return radios;
            };
            loop {
                radios.push(Radio(radio));
                // SAFETY: `find` is open; `radio` is a valid out-pointer.
                if unsafe { BluetoothFindNextRadio(find, &mut radio) }.is_err() {
                    break;
                }
            }
            // SAFETY: opened by BluetoothFindFirstRadio, closed once.
            let _ = unsafe { BluetoothFindRadioClose(find) };
            radios
        }

        /// `DeviceIoControl` with `input`, into a buffer of `size` bytes; the
        /// bytes returned.
        fn control(&self, code: u32, input: Option<&[u8]>, size: usize) -> Option<Vec<u8>> {
            let mut out = vec![0u8; size];
            let mut returned = 0u32;
            // SAFETY: the handle is open; the input (if any) and output buffers
            // are valid for their lengths.
            unsafe {
                DeviceIoControl(
                    self.0,
                    code,
                    input.map(|i| i.as_ptr().cast::<c_void>()),
                    input.map_or(0, |i| i.len() as u32),
                    Some(out.as_mut_ptr().cast()),
                    out.len() as u32,
                    Some(&mut returned),
                    None,
                )
            }
            .ok()?;
            out.truncate(returned as usize);
            Some(out)
        }

        /// The LMP version of the radio itself.
        fn lmp_version(&self) -> Option<u8> {
            let out = self.control(IOCTL_BTH_GET_LOCAL_INFO, None, LOCAL_RADIO_INFO_SIZE)?;
            parse_radio_info(out.get(LOCAL_RADIO_INFO_OFFSET..)?).map(|r| r.lmp_version)
        }

        /// What the device at `address` told the radio when they connected;
        /// `None` when it is not connected to this radio.
        fn remote(&self, address: u64) -> Option<RemoteRadio> {
            let out = self.control(
                IOCTL_BTH_GET_RADIO_INFO,
                Some(&address.to_le_bytes()),
                RADIO_INFO_SIZE,
            )?;
            parse_radio_info(&out)
        }
    }

    /// `IOCTL_BTH_GET_LOCAL_INFO` and `IOCTL_BTH_GET_RADIO_INFO` (bthioctl.h,
    /// not in the `windows` crate): `CTL_CODE(FILE_DEVICE_BLUETOOTH, 0 / 1,
    /// METHOD_BUFFERED, FILE_ANY_ACCESS)`. The second takes a remote address and
    /// returns that device's `BTH_RADIO_INFO`.
    const IOCTL_BTH_GET_LOCAL_INFO: u32 = 0x0041_0000;
    const IOCTL_BTH_GET_RADIO_INFO: u32 = 0x0041_0004;
    /// `BTH_RADIO_INFO` is packed: supported features (8 bytes), manufacturer,
    /// LMP subversion (2 each), LMP version (1).
    const RADIO_INFO_SIZE: usize = 13;
    /// `BTH_LOCAL_RADIO_INFO`: a `BTH_DEVICE_INFO` (272 bytes), flags (4), HCI
    /// revision (2), HCI version (1), then the packed `BTH_RADIO_INFO`; measured,
    /// the call returns these 292 bytes.
    const LOCAL_RADIO_INFO_OFFSET: usize = 279;
    const LOCAL_RADIO_INFO_SIZE: usize = LOCAL_RADIO_INFO_OFFSET + RADIO_INFO_SIZE;

    fn parse_radio_info(bytes: &[u8]) -> Option<RemoteRadio> {
        let bytes = bytes.get(..RADIO_INFO_SIZE)?;
        let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        Some(RemoteRadio {
            manufacturer_id: u16_at(8),
            lmp_subversion: u16_at(10),
            lmp_version: bytes[12],
        })
    }

    /// The radio and maker of the device at `address`, from whichever radio it
    /// is connected to.
    fn remote_radio(address: u64) -> Option<RemoteRadio> {
        Radio::all().iter().find_map(|r| r.remote(address))
    }

    /// The machine's Bluetooth radios; none when it has none or they are off.
    pub fn radios() -> Vec<RadioInfo> {
        Radio::all()
            .iter()
            .filter_map(|radio| {
                let mut info = BLUETOOTH_RADIO_INFO {
                    dwSize: size_of::<BLUETOOTH_RADIO_INFO>() as u32,
                    ..Default::default()
                };
                // SAFETY: `radio` is an open radio handle; `info` has its size set.
                (unsafe { BluetoothGetRadioInfo(radio.0, &mut info) } == ERROR_SUCCESS.0).then(
                    || RadioInfo {
                        // SAFETY: both union fields are plain integers; the upper
                        // two bytes of `ullLong` are zero.
                        address: unsafe { info.address.Anonymous.ullLong } & 0xffff_ffff_ffff,
                        manufacturer: manufacturer(info.manufacturer),
                        manufacturer_id: info.manufacturer,
                        lmp_subversion: info.lmpSubversion,
                        lmp_version: radio.lmp_version(),
                    },
                )
            })
            .collect()
    }

    /// The Classic devices the system knows (paired, remembered or connected),
    /// from its list: no inquiry, so no radio time.
    fn classic_devices() -> Vec<ClassicDevice> {
        let mut devices = Vec::new();
        let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
            dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
            fReturnAuthenticated: true.into(),
            fReturnRemembered: true.into(),
            fReturnUnknown: false.into(),
            fReturnConnected: true.into(),
            fIssueInquiry: false.into(),
            cTimeoutMultiplier: 0,
            // Every radio.
            hRadio: HANDLE::default(),
        };
        let mut info = BLUETOOTH_DEVICE_INFO {
            dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `params` and `info` are initialized with their sizes.
        let Ok(find) = (unsafe { BluetoothFindFirstDevice(&params, &mut info) }) else {
            return devices;
        };
        loop {
            devices.push(ClassicDevice {
                // SAFETY: both union fields are plain integers.
                address: unsafe { info.Address.Anonymous.ullLong } & 0xffff_ffff_ffff,
                name: from_wide(&info.szName),
                class: info.ulClassofDevice,
                connected: info.fConnected.as_bool(),
                paired: info.fAuthenticated.as_bool(),
            });
            // SAFETY: `find` is open; `info` keeps its size set.
            if unsafe { BluetoothFindNextDevice(find, &mut info) }.is_err() {
                break;
            }
        }
        // SAFETY: opened by BluetoothFindFirstDevice, closed once.
        let _ = unsafe { BluetoothFindDeviceClose(find) };
        devices
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The bytes measured: headphones' (Qualcomm, 5.4) and the local
        /// radio's tail (Intel, 5.4).
        #[test]
        fn parses_packed_radio_info() {
            let remote = [
                0xff, 0xfe, 0x0f, 0xfe, 0xd8, 0x3f, 0x5b, 0x87, 0x1d, 0x00, 0xd8, 0x5b, 0x0d,
            ];
            assert_eq!(
                parse_radio_info(&remote),
                Some(RemoteRadio {
                    lmp_version: 13,
                    lmp_subversion: 23512,
                    manufacturer_id: 29,
                })
            );
            let mut local = vec![0u8; LOCAL_RADIO_INFO_OFFSET];
            local.extend([
                0xbf, 0xfe, 0x0f, 0xfe, 0xdb, 0xff, 0x7b, 0x87, 0x02, 0x00, 0x7e, 0x49, 0x0d,
            ]);
            assert_eq!(local.len(), 292);
            let info = parse_radio_info(&local[LOCAL_RADIO_INFO_OFFSET..]).expect("info");
            assert_eq!((info.manufacturer_id, info.lmp_subversion), (2, 18814));
            assert_eq!(info.lmp_version, 13);
            assert_eq!(parse_radio_info(&remote[..12]), None);
        }

        #[test]
        fn reads_addresses_from_device_node_ids() {
            assert_eq!(
                device_address(r"BTHLE\DEV_CB60A1CEC97F\7&F86B2F9&0&CB60A1CEC97F"),
                Some(0xcb60_a1ce_c97f)
            );
            assert_eq!(
                device_address(
                    r"BTHENUM\Dev_BC87FA252FB5\7&346c3398&0&BluetoothDevice_BC87FA252FB5"
                ),
                Some(0xbc87_fa25_2fb5)
            );
            assert_eq!(
                device_address(r"BTHLE\Dev_cb60a1cec97f\7&f86b2f9&0&cb60a1cec97f"),
                Some(0xcb60_a1ce_c97f)
            );
            // A device's service node.
            assert_eq!(
                device_address(r"BTHENUM\{0000110B-0000-1000-8000-00805F9B34FB}_VID&0001009E\8&1"),
                None
            );
        }

        /// Lists what this machine has; with a radio, its counters must read, and
        /// a connected device's traffic must be in the radios' total.
        #[test]
        fn reads_radios_and_connected_devices() {
            let started = Instant::now();
            let radios = radios();
            eprintln!("radios {:?}: {radios:?}", started.elapsed());
            if radios.is_empty() {
                eprintln!("no Bluetooth radio; skipped");
                return;
            }
            let started = Instant::now();
            let mut collector = BluetoothCollector::new().expect("collector");
            eprintln!("opened in {:?}", started.elapsed());
            let started = Instant::now();
            let first = collector.usage().expect("usage");
            eprintln!("first reading {:?}", started.elapsed());
            let classic = collector.take_relisted().expect("listed at first");
            eprintln!("classic devices: {classic:#?}");
            let mut times = Vec::new();
            let mut last = first;
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(500));
                let started = Instant::now();
                last = collector.usage().expect("usage");
                times.push(started.elapsed());
            }
            eprintln!("readings {times:?}");
            eprintln!("{last:#?}");
            let started = Instant::now();
            let connections = connections().expect("device nodes");
            eprintln!("connections {:?}: {connections:x?}", started.elapsed());
            assert!(!last.radios.is_empty(), "the radio has counters");
            for d in &last.devices {
                let address = d.address.expect("instance names carry addresses");
                assert_eq!(d.classic, connections.classic.contains(&address));
                assert_eq!(d.le.is_some(), connections.le.contains(&address));
                assert!(d.classic || d.le.is_some(), "{} is connected", d.name);
                // Measured: a connected Classic device's radio answers.
                if d.classic {
                    assert!(d.radio.is_some(), "{}'s version", d.name);
                }
            }
            // The radio counts the same connections.
            let radio = &last.radios[0];
            if last.radios.len() == 1 {
                assert_eq!(
                    radio.classic_connections as usize,
                    connections.classic.len()
                );
                assert_eq!(radio.le_connections as usize, connections.le.len());
            }
            let devices: f64 = last.devices.iter().map(|d| d.traffic.total().total()).sum();
            let radios = last.total().total();
            assert!(
                (devices - radios).abs() <= radios.max(devices) * 0.05 + 1.,
                "the devices' traffic ({devices}) adds up to the radios' ({radios})"
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::bluetooth::{BluetoothUsage, ClassicDevice, RadioInfo};

    pub fn radios() -> Vec<RadioInfo> {
        Vec::new()
    }

    pub struct BluetoothCollector;

    impl BluetoothCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("the Bluetooth collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<BluetoothUsage> {
            anyhow::bail!("the Bluetooth collector is only available on Windows")
        }

        pub fn take_relisted(&mut self) -> Option<Vec<ClassicDevice>> {
            None
        }
    }
}
