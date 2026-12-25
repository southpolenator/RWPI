//! Per-application network use: every process's sockets (unelevated too) and,
//! when running as administrator, the bytes each process sent and received,
//! counted from `Microsoft-Windows-Kernel-Network` events in a trace session.
//! Windows has no per-process byte counters an unelevated program can read.
//!
//! Traffic is also added up over a period (since the app started, or since the
//! user cleared). Windows keeps no running total to take a difference of, as it
//! does for processor time, so the period has only what the session counted:
//! with [`set_always`](AppNetworkCollector::set_always) the session runs as long
//! as the collector, otherwise only while traffic is demanded. The session is
//! [`Privileged`](crate::collectors::privileged::Privileged): in this process,
//! or in the RWPI service.

#[cfg(windows)]
pub use imp::AppNetworkCollector;
#[cfg(not(windows))]
pub use stub::AppNetworkCollector;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::Duration;

    use crate::model::app_cpu::AppsCpu;
    use crate::model::network::{
        apps_network, instance_of_pid, AppsNetwork, NetworkPeriod, OwnedSocket, Traffic,
    };
    use crate::model::process_map::ProcessId;

    use crate::collectors::network::sockets;
    use crate::collectors::privileged::{Privileged, Trace, TraceUse};

    /// Rates over less time than this are mostly noise; the first sample after
    /// the trace starts waits until it has run this long.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    pub struct AppNetworkCollector {
        /// The network trace (elevated only), in this process or the service.
        trace: TraceUse,
        /// Keep the session running while paused, so the period misses nothing.
        always: bool,
        period: NetworkPeriod,
        /// The latest process instances seen, to resolve PIDs when draining
        /// without a new process list (on pause).
        processes: Vec<(ProcessId, bool)>,
    }

    impl Default for AppNetworkCollector {
        fn default() -> Self {
            Self::new()
        }
    }

    /// The instances of a CPU sample, and whether each is running.
    fn instances(cpu: &AppsCpu) -> Vec<(ProcessId, bool)> {
        cpu.processes
            .iter()
            .map(|p| {
                let id = ProcessId {
                    pid: p.pid,
                    create_time: p.create_time,
                };
                (id, p.exit.is_none())
            })
            .collect()
    }

    impl AppNetworkCollector {
        pub fn new() -> Self {
            Self {
                trace: TraceUse::new(Trace::Network),
                always: false,
                period: NetworkPeriod::default(),
                processes: Vec::new(),
            }
        }

        /// Starts counting traffic (elevated), so the next sample has it; call it
        /// before the CPU sample the network sample is grouped by.
        pub fn prepare(&mut self, privileged: &mut dyn Privileged) {
            self.trace.start(privileged);
        }

        /// With `always`, the session keeps running while paused (and starts
        /// now), so the period counts all traffic; otherwise it runs only while
        /// sampled.
        pub fn set_always(&mut self, always: bool, privileged: &mut dyn Privileged) {
            self.always = always;
            if always {
                self.prepare(privileged);
            }
        }

        /// Takes the traffic counted since the previous drain, adds it to the
        /// period resolved by `processes`, and returns it with the time it
        /// covers; `None` without a session.
        fn drain(
            &mut self,
            processes: &[(ProcessId, bool)],
            privileged: &mut dyn Privileged,
        ) -> Option<(HashMap<u32, Traffic>, Duration)> {
            let (traffic, span) = self
                .trace
                .take(privileged, |privileged| privileged.network_traffic())?;
            self.period.add(instance_of_pid(processes), &traffic, span);
            Some((traffic, span))
        }

        /// Sockets and (elevated) traffic since the previous sample of every
        /// process, keyed by the instances in `cpu`, the CPU sample of the same
        /// pass.
        pub fn sample(
            &mut self,
            cpu: &AppsCpu,
            privileged: &mut dyn Privileged,
        ) -> anyhow::Result<AppsNetwork> {
            self.prepare(privileged);
            Ok(self.sample_with_sockets(cpu, privileged, &sockets()?))
        }

        /// The Apps worker shares one enumeration with Network › Ports.
        pub(crate) fn sample_with_sockets(
            &mut self,
            cpu: &AppsCpu,
            privileged: &mut dyn Privileged,
            sockets: &[OwnedSocket],
        ) -> AppsNetwork {
            if self.trace.counting() {
                let ran = self.trace.since().elapsed();
                if ran < MIN_RATE_SPAN {
                    std::thread::sleep(MIN_RATE_SPAN - ran);
                }
            }
            self.processes = instances(cpu);
            let processes = std::mem::take(&mut self.processes);
            let drained = self.drain(&processes, privileged);
            let network = apps_network(
                instance_of_pid(&processes),
                sockets,
                drained.as_ref().map(|(traffic, _)| traffic),
                drained.as_ref().map_or(Duration::ZERO, |(_, span)| *span),
            );
            self.processes = processes;
            network
        }

        /// The traffic over the period up to now, resolved by `span`, the CPU
        /// period (its processes include those that exited during it); `None`
        /// when traffic is not counted (not elevated, or the session failed).
        pub fn period(
            &mut self,
            span: &AppsCpu,
            privileged: &mut dyn Privileged,
        ) -> Option<NetworkPeriod> {
            self.prepare(privileged);
            if !self.trace.counting() {
                return None;
            }
            self.processes = instances(span);
            let processes = std::mem::take(&mut self.processes);
            self.drain(&processes, privileged);
            self.processes = processes;
            Some(self.period.clone())
        }

        /// Starts the period afresh: what was counted so far is dropped.
        pub fn reset_period(&mut self, privileged: &mut dyn Privileged) {
            self.trace
                .take(privileged, |privileged| privileged.network_traffic());
            self.period = NetworkPeriod::default();
        }

        /// Stops the trace session until the next sample, unless it runs always;
        /// what it counted until now stays in the period.
        pub fn pause(&mut self, privileged: &mut dyn Privileged) {
            if self.always {
                return;
            }
            let processes = std::mem::take(&mut self.processes);
            self.drain(&processes, privileged);
            self.processes = processes;
            self.trace.stop(privileged);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::collectors::app_cpu::AppCpuCollector;
        use crate::model::process_map::ProcessMap;
        use crate::service::source::privileged_for_tests;
        use std::io::{Read, Write};
        use std::time::Instant;

        const BYTES: usize = 300_000;

        /// Sends `BYTES` to itself over loopback TCP: this process both sends
        /// and receives them.
        fn loopback_traffic(address: &str) {
            let listener = std::net::TcpListener::bind(address).expect("listen");
            let address = listener.local_addr().expect("address");
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = vec![0u8; BYTES];
                stream.read_exact(&mut buf).expect("read");
            });
            let mut client = std::net::TcpStream::connect(address).expect("connect");
            client.write_all(&vec![3u8; BYTES]).expect("write");
            server.join().expect("server");
        }

        fn own(period: &NetworkPeriod) -> Traffic {
            let pid = std::process::id();
            let mut sum = Traffic::default();
            for (id, t) in &period.processes {
                if id.pid == pid {
                    sum.add(*t);
                }
            }
            sum
        }

        /// Run alone so every byte charged to this test process is ours.
        #[test]
        #[ignore = "requires an elevated trace or RWPI_TEST_THROUGH_SERVICE=1"]
        fn loopback_is_counted_only_in_loopback_columns() {
            let mut p = privileged_for_tests().expect("privileged calls");
            assert!(p.elevated(), "network tracing needs administrator rights");
            let mut cpu = AppCpuCollector::new().expect("cpu");
            let mut map = ProcessMap::new();
            let mut net = AppNetworkCollector::new();
            let reading = cpu.sample(None, &mut map, p.as_mut()).expect("sample");
            let id = instances(&reading)
                .into_iter()
                .map(|(id, _)| id)
                .find(|id| id.pid == std::process::id())
                .expect("test process");
            net.sample(&reading, p.as_mut())
                .expect("start network trace");
            for address in ["127.0.0.1:0", "[::1]:0"] {
                net.reset_period(p.as_mut());
                loopback_traffic(address);
                {
                    let udp = std::net::UdpSocket::bind(address).expect("bind");
                    udp.set_read_timeout(Some(Duration::from_secs(2)))
                        .expect("timeout");
                    udp.send_to(&[1; 1000], udp.local_addr().expect("local address"))
                        .expect("send");
                    udp.recv(&mut [0; 1000]).expect("receive");
                }
                // ETW may deliver the final events after the sockets have closed.
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut counted = Traffic::default();
                let wanted = BYTES as u64 + 1000;
                while counted.sent < wanted || counted.received < wanted {
                    assert!(Instant::now() < deadline, "{address}: {counted:?}");
                    std::thread::sleep(Duration::from_millis(100));
                    let sample = net.sample(&reading, p.as_mut()).expect("network");
                    let row = sample.sum(&[id]);
                    assert_eq!(row.throughput.expect("measured").total(), 0., "{row:?}");
                    counted.add(row.traffic);
                }
                assert!(counted.loopback_sent >= wanted && counted.loopback_received >= wanted);
                let period = net.period(&reading, p.as_mut()).expect("period").sum(&[id]);
                assert_eq!(period, counted);
                assert_eq!(period.external_bytes(), 0);
            }
        }

        /// The period counts traffic while paused only when the trace runs
        /// always, and resets on Clear. Needs administrator rights; without them
        /// it checks only that no period is reported.
        #[test]
        fn period_counts_traffic_while_paused_only_when_always() {
            let mut p = privileged_for_tests().expect("privileged calls");
            let mut cpu = AppCpuCollector::new().expect("cpu");
            let mut map = ProcessMap::new();
            let mut net = AppNetworkCollector::new();
            let reading = cpu.sample(None, &mut map, p.as_mut()).expect("sample");
            net.sample(&reading, p.as_mut()).expect("network sample");
            if !p.elevated() {
                assert_eq!(net.period(&reading, p.as_mut()), None);
                eprintln!("not elevated: no traffic over a period, as expected");
                return;
            }
            for always in [true, false] {
                net.set_always(always, p.as_mut());
                net.reset_period(p.as_mut());
                net.pause(p.as_mut());
                loopback_traffic("127.0.0.1:0");
                let wanted = if always { BYTES as u64 } else { 0 };
                let counted = wait_for_counted(&mut cpu, &mut map, &mut net, p.as_mut(), wanted);
                if always {
                    assert!(counted.sent >= BYTES as u64, "{counted:?}");
                    assert!(counted.received >= BYTES as u64, "{counted:?}");
                } else {
                    assert!(counted.sent < BYTES as u64, "{counted:?}");
                }
                // Counted while running again, after the pause.
                loopback_traffic("127.0.0.1:0");
                let counted =
                    wait_for_counted(&mut cpu, &mut map, &mut net, p.as_mut(), BYTES as u64);
                assert!(counted.sent >= BYTES as u64, "{counted:?}");
            }
            net.reset_period(p.as_mut());
            let reading = cpu.sample(None, &mut map, p.as_mut()).expect("sample");
            let period = net.period(&reading, p.as_mut()).expect("period");
            assert!(own(&period).sent < BYTES as u64, "cleared");
        }

        /// This process's traffic over the period, read until at least `wanted`
        /// was counted both ways or 5 s passed: ETW hands flushed buffers to the
        /// consumer thread asynchronously, so bytes may come with a later reading.
        fn wait_for_counted(
            cpu: &mut AppCpuCollector,
            map: &mut ProcessMap,
            net: &mut AppNetworkCollector,
            p: &mut dyn Privileged,
            wanted: u64,
        ) -> Traffic {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                // Grouped by a CPU sample that knows this process.
                let reading = cpu.sample(None, map, p).expect("sample");
                let counted = own(&net.period(&reading, p).expect("period"));
                let done = counted.sent >= wanted && counted.received >= wanted;
                if done || Instant::now() > deadline {
                    return counted;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::collectors::privileged::Privileged;
    use crate::model::app_cpu::AppsCpu;
    use crate::model::network::{AppsNetwork, NetworkPeriod};

    #[derive(Default)]
    pub struct AppNetworkCollector;

    impl AppNetworkCollector {
        pub fn new() -> Self {
            Self
        }

        pub fn prepare(&mut self, _privileged: &mut dyn Privileged) {}

        pub fn set_always(&mut self, _always: bool, _privileged: &mut dyn Privileged) {}

        pub fn sample(
            &mut self,
            _cpu: &AppsCpu,
            _privileged: &mut dyn Privileged,
        ) -> anyhow::Result<AppsNetwork> {
            anyhow::bail!("per-application network use is only available on Windows")
        }

        pub fn period(
            &mut self,
            _span: &AppsCpu,
            _privileged: &mut dyn Privileged,
        ) -> Option<NetworkPeriod> {
            None
        }

        pub(crate) fn sample_with_sockets(
            &mut self,
            _cpu: &AppsCpu,
            _privileged: &mut dyn Privileged,
            _sockets: &[crate::model::network::OwnedSocket],
        ) -> AppsNetwork {
            AppsNetwork::default()
        }

        pub fn reset_period(&mut self, _privileged: &mut dyn Privileged) {}

        pub fn pause(&mut self, _privileged: &mut dyn Privileged) {}
    }
}
