//! Network adapters and sockets. Everything works unelevated.
//!
//! Adapters and their counters come from `GetIfTable2`, one call for all of
//! them; rows of filter drivers (each physical adapter has several) and loopback
//! are skipped. IP configuration (addresses, gateways, DNS servers) comes from
//! `GetAdaptersAddresses`, read again only when Windows reports an address change
//! or an adapter connects, disconnects or appears. Sockets and their owning
//! processes come from `GetExtendedTcpTable` / `GetExtendedUdpTable`.

/// A blocking reverse lookup. The caller schedules this off the UI thread.
#[cfg(windows)]
pub fn hostname(endpoint: std::net::SocketAddr) -> Option<String> {
    use windows::Win32::Networking::WinSock::{
        GetNameInfoW, WSACleanup, WSAStartup, AF_INET, AF_INET6, NI_NAMEREQD, SOCKADDR,
        SOCKADDR_IN, SOCKADDR_IN6, WSADATA,
    };

    let mut v4 = SOCKADDR_IN::default();
    let mut v6 = SOCKADDR_IN6::default();
    let (address, length) = match endpoint {
        std::net::SocketAddr::V4(addr) => {
            v4.sin_family = AF_INET;
            v4.sin_addr.S_un.S_addr = u32::from_ne_bytes(addr.ip().octets());
            (
                std::ptr::from_ref(&v4).cast::<SOCKADDR>(),
                std::mem::size_of_val(&v4),
            )
        }
        std::net::SocketAddr::V6(addr) => {
            v6.sin6_family = AF_INET6;
            v6.sin6_addr.u.Byte = addr.ip().octets();
            v6.Anonymous.sin6_scope_id = addr.scope_id();
            (
                std::ptr::from_ref(&v6).cast::<SOCKADDR>(),
                std::mem::size_of_val(&v6),
            )
        }
    };
    let mut name = [0u16; 1025];
    // SAFETY: Both address buffers live through the call. Family and length
    // describe the initialized buffer, and the binding passes the output slice's
    // capacity. Each successful Winsock startup is balanced on this thread.
    let status = unsafe {
        if WSAStartup(0x0202, &mut WSADATA::default()) != 0 {
            return None;
        }
        let status = GetNameInfoW(
            address,
            windows::Win32::Networking::WinSock::socklen_t(length as i32),
            Some(&mut name),
            None,
            NI_NAMEREQD as i32,
        );
        let _ = WSACleanup();
        status
    };
    if status != 0 {
        return None;
    }
    let length = name.iter().position(|&c| c == 0)?;
    String::from_utf16(&name[..length])
        .ok()
        .filter(|s| !s.is_empty())
}

#[cfg(not(windows))]
pub fn hostname(_: std::net::SocketAddr) -> Option<String> {
    None
}

#[cfg(windows)]
pub use imp::{sockets, NetworkCollector};
#[cfg(not(windows))]
pub use stub::{sockets, NetworkCollector};

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::model::network::{
        network_sample, AdapterAddresses, AdapterCounters, AdapterInfo, AdapterKind,
        AdapterReading, NetworkSample, NetworkUsage, OwnedSocket, Socket, TcpState,
    };
    use anyhow::Context as _;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        ERROR_BUFFER_OVERFLOW, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, NO_ERROR,
        WIN32_ERROR,
    };
    use windows::Win32::NetworkManagement::IpHelper::{
        CancelMibChangeNotify2, FreeMibTable, GetAdaptersAddresses, GetExtendedTcpTable,
        GetExtendedUdpTable, GetIfEntry2, GetIfTable2, NotifyIpInterfaceChange,
        NotifyUnicastIpAddressChange, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
        IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IF_TYPE_WWANPP, IP_ADAPTER_ADDRESSES_LH,
        IP_ADAPTER_DHCP_ENABLED, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IPINTERFACE_ROW,
        MIB_NOTIFICATION_TYPE, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6ROW_OWNER_PID,
        MIB_UDPROW_OWNER_PID, MIB_UNICASTIPADDRESS_ROW, TCP_TABLE_OWNER_PID_ALL,
        UDP_TABLE_OWNER_PID,
    };
    use windows::Win32::NetworkManagement::Ndis::{
        IfOperStatusUp, MediaConnectStateConnected, NdisPhysicalMediumBluetooth, NET_LUID_LH,
    };
    use windows::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS,
    };

    /// `IF_TYPE_WWANPP2`: mobile broadband on CDMA networks.
    const IF_TYPE_WWANPP2: u32 = 244;
    /// Bits of `MIB_IF_ROW2::InterfaceAndOperStatusFlags`.
    const FLAG_HARDWARE: u8 = 1 << 0;
    const FLAG_FILTER: u8 = 1 << 1;
    /// Rates over less time than this are mostly noise; a first sample waits this
    /// long once.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speeds (the
    /// UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);

    /// Reads the adapters' counters and computes throughput between readings.
    ///
    /// Lists connected adapters that `GetAdaptersAddresses` reports, as `ipconfig`
    /// does: `GetIfTable2` also has hidden ones (WAN Miniports report themselves
    /// connected) and leftovers of removed devices. Listing costs ~35 ms
    /// (`GetAdaptersAddresses` most of it, `GetIfTable2` ~2 ms), so it is done again
    /// only when Windows reports an interface or address change; a sample reads
    /// just the listed adapters (`GetIfEntry2`, ~50–150 µs each).
    pub struct NetworkCollector {
        previous: Option<(Instant, Vec<AdapterReading>)>,
        /// The listed adapters, by LUID.
        listed: Vec<u64>,
        /// IP configuration by LUID, of every adapter `GetAdaptersAddresses`
        /// reports.
        addresses: HashMap<u64, AdapterAddresses>,
        /// Set by the notifications: the adapters are to be listed again.
        stale: Arc<AtomicBool>,
        /// Interface and address change notifications; without both, the
        /// adapters are listed for every sample.
        notifications: Vec<Notification>,
    }

    /// A change notification; cancelled when dropped.
    struct Notification {
        handle: HANDLE,
        /// The flag the callback sets, kept alive while it may be called.
        _flag: Arc<AtomicBool>,
    }

    // SAFETY: the handle is only passed to `CancelMibChangeNotify2`, which may be
    // called from any thread.
    unsafe impl Send for Notification {}

    impl Drop for Notification {
        fn drop(&mut self) {
            // SAFETY: the handle came from a Notify… call and is cancelled once;
            // the call waits for running callbacks, so the flag outlives them.
            let _ = unsafe { CancelMibChangeNotify2(self.handle) };
        }
    }

    /// Sets the `AtomicBool` passed as the context.
    ///
    /// # Safety
    /// `context` must point to an `AtomicBool` that outlives the notification.
    unsafe fn mark_stale(context: *const c_void) {
        // SAFETY: as the caller guarantees.
        let flag = unsafe { &*context.cast::<AtomicBool>() };
        flag.store(true, Ordering::Relaxed);
    }

    unsafe extern "system" fn on_address_change(
        context: *const c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        // SAFETY: the context is the flag the `Notification` keeps alive until it
        // is cancelled, which waits for this callback.
        unsafe { mark_stale(context) }
    }

    unsafe extern "system" fn on_interface_change(
        context: *const c_void,
        _row: *const MIB_IPINTERFACE_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        // SAFETY: as in `on_address_change`.
        unsafe { mark_stale(context) }
    }

    impl NetworkCollector {
        pub fn new() -> anyhow::Result<Self> {
            let stale = Arc::new(AtomicBool::new(true));
            let context = Some(Arc::as_ptr(&stale).cast::<c_void>());
            let register = |what: &str, status: WIN32_ERROR, handle: HANDLE| {
                if status == NO_ERROR {
                    Some(Notification {
                        handle,
                        _flag: stale.clone(),
                    })
                } else {
                    tracing::warn!("{what} change notifications unavailable: {status:?}");
                    None
                }
            };
            let (mut interfaces, mut addresses) = (HANDLE::default(), HANDLE::default());
            // SAFETY: the callbacks match the expected signatures; the context
            // stays valid until the notifications are cancelled (`Notification`).
            let (interface_status, address_status) = unsafe {
                (
                    NotifyIpInterfaceChange(
                        AF_UNSPEC,
                        Some(on_interface_change),
                        context,
                        false,
                        &mut interfaces,
                    ),
                    NotifyUnicastIpAddressChange(
                        AF_UNSPEC,
                        Some(on_address_change),
                        context,
                        false,
                        &mut addresses,
                    ),
                )
            };
            let notifications: Vec<Notification> = [
                register("interface", interface_status, interfaces),
                register("address", address_status, addresses),
            ]
            .into_iter()
            .flatten()
            .collect();
            Ok(Self {
                previous: None,
                listed: Vec::new(),
                addresses: HashMap::new(),
                stale,
                notifications,
            })
        }

        /// Throughput since the previous reading (over a fresh 200 ms span the
        /// first time, or after a pause), without the IP configuration.
        pub fn usage(&mut self) -> anyhow::Result<NetworkUsage> {
            Ok(self.measure()?.usage)
        }

        /// As [`usage`](Self::usage), with every listed adapter's details and IP
        /// configuration.
        pub fn sample(&mut self) -> anyhow::Result<NetworkSample> {
            let mut sample = self.measure()?;
            for adapter in &mut sample.adapters {
                adapter.addresses = self.addresses.get(&adapter.info.luid).cloned();
            }
            Ok(sample)
        }

        fn measure(&mut self) -> anyhow::Result<NetworkSample> {
            let span_ok = |at: &Instant| (MIN_RATE_SPAN..=MAX_RATE_SPAN).contains(&at.elapsed());
            if !self.previous.as_ref().is_some_and(|(at, _)| span_ok(at)) {
                self.previous = Some((Instant::now(), self.read()?));
                std::thread::sleep(MIN_RATE_SPAN);
            }
            let now = Instant::now();
            let readings = self.read()?;
            let Some((at, before)) = self.previous.replace((now, readings.clone())) else {
                unreachable!("a previous reading was just ensured");
            };
            Ok(network_sample(&before, &readings, now - at))
        }

        /// The listed adapters' counters, listing them again first if anything
        /// changed.
        fn read(&mut self) -> anyhow::Result<Vec<AdapterReading>> {
            let stale = self.stale.swap(false, Ordering::Relaxed);
            if stale || self.notifications.len() < 2 {
                return self.list();
            }
            let mut readings = Vec::with_capacity(self.listed.len());
            for &luid in &self.listed {
                match adapter(luid) {
                    Some(r) if r.info.connected => readings.push(r),
                    // Disconnected or gone; usually a notification says so too.
                    _ => return self.list(),
                }
            }
            Ok(readings)
        }

        /// Lists the connected adapters `GetAdaptersAddresses` reports.
        fn list(&mut self) -> anyhow::Result<Vec<AdapterReading>> {
            self.addresses = adapter_addresses()?;
            let mut readings = adapters()?;
            readings.retain(|r| r.info.connected && self.addresses.contains_key(&r.info.luid));
            self.listed = readings.iter().map(|r| r.info.luid).collect();
            Ok(readings)
        }
    }

    /// One adapter, by LUID; `None` if it is gone.
    fn adapter(luid: u64) -> Option<AdapterReading> {
        let mut row = MIB_IF_ROW2 {
            InterfaceLuid: NET_LUID_LH { Value: luid },
            ..Default::default()
        };
        // SAFETY: `row` is a valid MIB_IF_ROW2 with the LUID to look up.
        unsafe { GetIfEntry2(&mut row) }.ok().ok()?;
        Some(reading(&row))
    }

    /// Every adapter but filter drivers' rows and loopback.
    fn adapters() -> anyhow::Result<Vec<AdapterReading>> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: `table` is a valid out-pointer; freed below with FreeMibTable.
        unsafe { GetIfTable2(&mut table) }
            .ok()
            .context("GetIfTable2")?;
        // SAFETY: on success the table holds `NumEntries` rows after its header.
        let rows = unsafe {
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        let readings = rows
            .iter()
            .filter(|row| {
                row.InterfaceAndOperStatusFlags._bitfield & FLAG_FILTER == 0
                    && row.Type != IF_TYPE_SOFTWARE_LOOPBACK
            })
            .map(reading)
            .collect();
        // SAFETY: allocated by GetIfTable2, freed once; `rows` is not used after.
        unsafe { FreeMibTable(table.cast()) };
        Ok(readings)
    }

    fn reading(row: &MIB_IF_ROW2) -> AdapterReading {
        let hardware = row.InterfaceAndOperStatusFlags._bitfield & FLAG_HARDWARE != 0;
        let connected =
            row.OperStatus == IfOperStatusUp && row.MediaConnectState == MediaConnectStateConnected;
        let kind = match row.Type {
            _ if row.PhysicalMediumType == NdisPhysicalMediumBluetooth => AdapterKind::Bluetooth,
            IF_TYPE_ETHERNET_CSMACD => AdapterKind::Ethernet,
            IF_TYPE_IEEE80211 => AdapterKind::WiFi,
            IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => AdapterKind::Mobile,
            IF_TYPE_TUNNEL => AdapterKind::Tunnel,
            _ => AdapterKind::Other,
        };
        let mac_len = (row.PhysicalAddressLength as usize).min(row.PhysicalAddress.len());
        let mac = &row.PhysicalAddress[..mac_len];
        AdapterReading {
            info: AdapterInfo {
                // SAFETY: every bit pattern of the union is a valid u64.
                luid: unsafe { row.InterfaceLuid.Value },
                name: from_wide(&row.Alias),
                description: from_wide(&row.Description),
                kind: Some(kind),
                hardware,
                connected,
                receive_link: if connected { row.ReceiveLinkSpeed } else { 0 },
                transmit_link: if connected { row.TransmitLinkSpeed } else { 0 },
                mac: mac.iter().any(|&b| b != 0).then(|| {
                    mac.iter()
                        .map(|b| format!("{b:02X}"))
                        .collect::<Vec<_>>()
                        .join("-")
                }),
                mtu: row.Mtu,
            },
            counters: AdapterCounters {
                received: row.InOctets,
                sent: row.OutOctets,
                packets_received: row.InUcastPkts + row.InNUcastPkts,
                packets_sent: row.OutUcastPkts + row.OutNUcastPkts,
                receive_errors: row.InErrors,
                send_errors: row.OutErrors,
                receive_discards: row.InDiscards,
                send_discards: row.OutDiscards,
            },
        }
    }

    fn from_wide(units: &[u16]) -> String {
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }

    /// A NUL-terminated wide string from the system, or `None` when empty.
    fn pwstr(s: PWSTR) -> Option<String> {
        if s.is_null() {
            return None;
        }
        // SAFETY: the system hands out valid NUL-terminated strings.
        let text = unsafe { PCWSTR(s.0).to_string() }.ok()?;
        (!text.is_empty()).then_some(text)
    }

    /// The IP address of a `SOCKET_ADDRESS`.
    fn ip_of(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
        let sockaddr = address.lpSockaddr;
        if sockaddr.is_null() {
            return None;
        }
        // SAFETY: the system hands out a valid sockaddr of `iSockaddrLength`
        // bytes, whose family says which layout it has.
        unsafe {
            let family = (*sockaddr.cast::<SOCKADDR>()).sa_family;
            let length = address.iSockaddrLength as usize;
            if family == AF_INET && length >= size_of::<SOCKADDR_IN>() {
                let v4 = &*sockaddr.cast::<SOCKADDR_IN>();
                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                    v4.sin_addr.S_un.S_addr,
                ))))
            } else if family == AF_INET6 && length >= size_of::<SOCKADDR_IN6>() {
                let v6 = &*sockaddr.cast::<SOCKADDR_IN6>();
                Some(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.u.Byte)))
            } else {
                None
            }
        }
    }

    use std::mem::size_of;

    /// Collects the addresses of a linked list (`Next` pointers).
    macro_rules! addresses {
        ($first:expr) => {{
            let mut list = Vec::new();
            let mut node = $first;
            while !node.is_null() {
                // SAFETY: the list nodes live in the buffer GetAdaptersAddresses
                // filled, which outlives this loop.
                let n = unsafe { &*node };
                list.extend(ip_of(&n.Address));
                node = n.Next;
            }
            list
        }};
    }

    /// IP configuration of every adapter, by LUID.
    fn adapter_addresses() -> anyhow::Result<HashMap<u64, AdapterAddresses>> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_INCLUDE_GATEWAYS;
        // 15 KB is Microsoft's suggested start; u64 for the structures' alignment.
        let mut buffer: Vec<u64> = vec![0; 2048];
        let mut status = ERROR_BUFFER_OVERFLOW.0;
        for _ in 0..4 {
            let mut size = (buffer.len() * 8) as u32;
            // SAFETY: the buffer holds `size` bytes, aligned for the structures.
            status = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC.0),
                    flags,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    &mut size,
                )
            };
            if status != ERROR_BUFFER_OVERFLOW.0 {
                break;
            }
            buffer = vec![0; (size as usize).div_ceil(8) + 256];
        }
        if status != ERROR_SUCCESS.0 {
            return Err(windows::core::Error::from(WIN32_ERROR(status).to_hresult()))
                .context("GetAdaptersAddresses");
        }
        let mut result = HashMap::new();
        let mut node = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !node.is_null() {
            // SAFETY: the nodes live in `buffer`, which outlives this loop.
            let a = unsafe { &*node };
            let (ipv4, ipv6) = addresses!(a.FirstUnicastAddress)
                .into_iter()
                .partition(IpAddr::is_ipv4);
            result.insert(
                // SAFETY: every bit pattern of the union is a valid u64.
                unsafe { a.Luid.Value },
                AdapterAddresses {
                    ipv4,
                    ipv6,
                    gateways: addresses!(a.FirstGatewayAddress),
                    dns_servers: addresses!(a.FirstDnsServerAddress),
                    dns_suffix: pwstr(a.DnsSuffix),
                    // SAFETY: the flags are a plain u32.
                    dhcp: unsafe { a.Anonymous2.Flags } & IP_ADAPTER_DHCP_ENABLED != 0,
                },
            );
            node = a.Next;
        }
        Ok(result)
    }

    /// A table from `GetExtended…Table`, in a buffer grown until it fits.
    fn table(mut read: impl FnMut(*mut c_void, &mut u32) -> u32) -> anyhow::Result<Vec<u64>> {
        let mut size = 0u32;
        let mut buffer: Vec<u64> = Vec::new();
        for _ in 0..8 {
            let status = read(
                if buffer.is_empty() {
                    std::ptr::null_mut()
                } else {
                    buffer.as_mut_ptr().cast()
                },
                &mut size,
            );
            match WIN32_ERROR(status) {
                ERROR_SUCCESS if !buffer.is_empty() => return Ok(buffer),
                ERROR_SUCCESS | ERROR_INSUFFICIENT_BUFFER => {
                    // Room for connections opened meanwhile.
                    buffer = vec![0; (size as usize).div_ceil(8) + 512];
                    size = (buffer.len() * 8) as u32;
                }
                error => {
                    return Err(windows::core::Error::from(error.to_hresult()))
                        .context("reading a socket table")
                }
            }
        }
        anyhow::bail!("the socket table kept growing")
    }

    /// The rows of a table that starts with a `u32` count.
    fn rows<T>(buffer: &[u64]) -> &[T] {
        let count = buffer.first().map_or(0, |&first| first as u32) as usize;
        // Rows start after the count, at the rows' alignment (at most 4 bytes for
        // these tables).
        let offset = std::mem::align_of::<T>().max(4);
        let available = (buffer.len() * 8).saturating_sub(offset) / size_of::<T>();
        // SAFETY: the buffer holds the table the call filled: a count followed by
        // that many rows; the count is capped by the buffer's size.
        unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr().cast::<u8>().add(offset).cast::<T>(),
                count.min(available),
            )
        }
    }

    /// A port in network byte order, as the tables give it.
    fn port(raw: u32) -> u16 {
        u16::from_be(raw as u16)
    }

    fn v4(addr: u32, raw_port: u32) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::from(u32::from_be(addr)),
            port(raw_port),
        ))
    }

    fn v6(addr: [u8; 16], scope: u32, raw_port: u32) -> SocketAddr {
        SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::from(addr),
            port(raw_port),
            0,
            scope,
        ))
    }

    /// Every TCP and UDP socket of every process, IPv4 and IPv6.
    pub fn sockets() -> anyhow::Result<Vec<OwnedSocket>> {
        let tcp = |family: u16| {
            table(|buffer, size| {
                // SAFETY: `buffer` is null (size query) or holds `size` bytes.
                unsafe {
                    GetExtendedTcpTable(
                        (!buffer.is_null()).then_some(buffer),
                        size,
                        false,
                        u32::from(family),
                        TCP_TABLE_OWNER_PID_ALL,
                        0,
                    )
                }
            })
        };
        let udp = |family: u16| {
            table(|buffer, size| {
                // SAFETY: as above.
                unsafe {
                    GetExtendedUdpTable(
                        (!buffer.is_null()).then_some(buffer),
                        size,
                        false,
                        u32::from(family),
                        UDP_TABLE_OWNER_PID,
                        0,
                    )
                }
            })
        };
        let mut sockets = Vec::new();
        let state = |raw: u32| TcpState::from_mib(raw).unwrap_or(TcpState::Closed);
        for r in rows::<MIB_TCPROW_OWNER_PID>(&tcp(AF_INET.0)?) {
            sockets.push(OwnedSocket {
                pid: r.dwOwningPid,
                socket: Socket::Tcp {
                    local: v4(r.dwLocalAddr, r.dwLocalPort),
                    remote: v4(r.dwRemoteAddr, r.dwRemotePort),
                    state: state(r.dwState),
                },
            });
        }
        for r in rows::<MIB_TCP6ROW_OWNER_PID>(&tcp(AF_INET6.0)?) {
            sockets.push(OwnedSocket {
                pid: r.dwOwningPid,
                socket: Socket::Tcp {
                    local: v6(r.ucLocalAddr, r.dwLocalScopeId, r.dwLocalPort),
                    remote: v6(r.ucRemoteAddr, r.dwRemoteScopeId, r.dwRemotePort),
                    state: state(r.dwState),
                },
            });
        }
        for r in rows::<MIB_UDPROW_OWNER_PID>(&udp(AF_INET.0)?) {
            sockets.push(OwnedSocket {
                pid: r.dwOwningPid,
                socket: Socket::Udp {
                    local: v4(r.dwLocalAddr, r.dwLocalPort),
                },
            });
        }
        for r in rows::<MIB_UDP6ROW_OWNER_PID>(&udp(AF_INET6.0)?) {
            sockets.push(OwnedSocket {
                pid: r.dwOwningPid,
                socket: Socket::Udp {
                    local: v6(r.ucLocalAddr, r.dwLocalScopeId, r.dwLocalPort),
                },
            });
        }
        Ok(sockets)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::net::{TcpListener, TcpStream, UdpSocket};

        #[test]
        fn lists_adapters_with_rates_and_addresses() {
            let mut collector = NetworkCollector::new().expect("collector");
            let started = Instant::now();
            let first = collector.sample().expect("first sample");
            eprintln!("first sample took {:?}", started.elapsed());
            let mut took = Vec::new();
            let mut second = first.clone();
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(300));
                let started = Instant::now();
                second = collector
                    .usage()
                    .map(|_| ())
                    .and_then(|()| {
                        std::thread::sleep(Duration::from_millis(300));
                        collector.sample()
                    })
                    .expect("sample");
                took.push(started.elapsed() - Duration::from_millis(300));
            }
            let started = Instant::now();
            let addresses = adapter_addresses().expect("addresses");
            eprintln!(
                "usage + sample took {took:?}; GetAdaptersAddresses {:?} ({} adapters)",
                started.elapsed(),
                addresses.len()
            );
            for a in &second.adapters {
                eprintln!(
                    "{:>20} | {:<45} | {:?} hw={} up={} link={} rx={:.0} tx={:.0} B/s | {:?}",
                    a.info.name,
                    a.info.description,
                    a.info.kind,
                    a.info.hardware,
                    a.info.connected,
                    a.info.receive_link,
                    a.throughput.received,
                    a.throughput.sent,
                    a.addresses.as_ref().map(|x| &x.ipv4),
                );
            }
            assert_eq!(first.adapters.len(), second.adapters.len());
            assert!(second.adapters.iter().all(|a| a.info.connected));
            assert!(
                second.adapters.iter().all(|a| a.addresses.is_some()),
                "every listed adapter has its IP configuration"
            );
        }

        #[test]
        fn finds_own_sockets_with_their_owner() {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
            let local = listener.local_addr().expect("address");
            let client = TcpStream::connect(local).expect("connect");
            let (_server, _) = listener.accept().expect("accept");
            let udp = UdpSocket::bind("[::1]:0").expect("udp");
            let udp_local = udp.local_addr().expect("address");

            let started = Instant::now();
            let sockets = sockets().expect("sockets");
            eprintln!("{} sockets in {:?}", sockets.len(), started.elapsed());
            let pid = std::process::id();
            let own: Vec<_> = sockets.iter().filter(|s| s.pid == pid).collect();
            let has = |wanted: Socket| own.iter().any(|s| s.socket == wanted);
            assert!(has(Socket::Tcp {
                local,
                remote: SocketAddr::from(([0, 0, 0, 0], 0)),
                state: TcpState::Listen,
            }));
            assert!(has(Socket::Tcp {
                local: client.local_addr().expect("address"),
                remote: local,
                state: TcpState::Established,
            }));
            assert!(
                own.iter()
                    .any(|s| matches!(s.socket, Socket::Udp { local } if local.port() == udp_local.port())),
                "{own:?}"
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::network::{NetworkSample, NetworkUsage, OwnedSocket};

    pub struct NetworkCollector;

    impl NetworkCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("the network collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<NetworkUsage> {
            anyhow::bail!("the network collector is only available on Windows")
        }

        pub fn sample(&mut self) -> anyhow::Result<NetworkSample> {
            anyhow::bail!("the network collector is only available on Windows")
        }
    }

    pub fn sockets() -> anyhow::Result<Vec<OwnedSocket>> {
        anyhow::bail!("sockets are only listed on Windows")
    }
}
