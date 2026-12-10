//! Per-application network use: every process's sockets (unelevated too) and,
//! when running as administrator, the bytes each process sent and received,
//! counted from `Microsoft-Windows-Kernel-Network` events in a trace session.
//! Windows has no per-process byte counters an unelevated program can read.
//!
//! Traffic is also added up over a period (since the app started, or since the
//! user cleared). Windows keeps no running total to take a difference of, as it
//! does for processor time, so the period has only what the session counted:
//! with [`set_always`](AppNetworkCollector::set_always) the session runs as long
//! as the collector, otherwise only while traffic is demanded.

#[cfg(windows)]
pub use imp::AppNetworkCollector;
#[cfg(not(windows))]
pub use stub::AppNetworkCollector;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::network::{apps_network, instance_of_pid, AppsNetwork, NetworkPeriod, Traffic};
    use rwpi_core::process_map::ProcessId;

    use crate::elevation;
    use crate::etw::NetworkEvents;
    use crate::network::sockets;

    /// Rates over less time than this are mostly noise; the first sample after
    /// the trace starts waits until it has run this long.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    pub struct AppNetworkCollector {
        /// The trace session, while counting (elevated only).
        events: Option<NetworkEvents>,
        /// Since when the session's counts run: its start or the latest drain.
        since: Instant,
        /// Starting the session failed; not tried again until paused.
        failed: bool,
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
                events: None,
                since: Instant::now(),
                failed: false,
                always: false,
                period: NetworkPeriod::default(),
                processes: Vec::new(),
            }
        }

        /// Starts counting traffic (elevated), so the next sample has it; call it
        /// before the CPU sample the network sample is grouped by.
        pub fn prepare(&mut self) {
            if self.events.is_some() || self.failed || !elevation::is_elevated() {
                return;
            }
            let started = Instant::now();
            match NetworkEvents::start() {
                Ok(events) => {
                    tracing::debug!("network trace started in {:?}", started.elapsed());
                    self.events = Some(events);
                    self.since = Instant::now();
                }
                Err(e) => {
                    tracing::warn!("per-application traffic unavailable: {e:#}");
                    self.failed = true;
                }
            }
        }

        /// With `always`, the session keeps running while paused (and starts
        /// now), so the period counts all traffic; otherwise it runs only while
        /// sampled.
        pub fn set_always(&mut self, always: bool) {
            self.always = always;
            if always {
                self.prepare();
            }
        }

        /// Takes the traffic counted since the previous drain, adds it to the
        /// period resolved by `processes`, and returns it with the time it
        /// covers; `None` without a session.
        fn drain(
            &mut self,
            processes: &[(ProcessId, bool)],
        ) -> Option<(HashMap<u32, Traffic>, Duration)> {
            let events = self.events.as_ref()?;
            events.flush();
            let now = Instant::now();
            let (traffic, count) = events.take();
            let span = now - self.since;
            self.since = now;
            tracing::trace!("{count} network events over {span:?}");
            self.period.add(instance_of_pid(processes), &traffic, span);
            Some((traffic, span))
        }

        /// Sockets and (elevated) traffic since the previous sample of every
        /// process, keyed by the instances in `cpu`, the CPU sample of the same
        /// pass.
        pub fn sample(&mut self, cpu: &AppsCpu) -> anyhow::Result<AppsNetwork> {
            self.prepare();
            let sockets = sockets()?;
            if self.events.is_some() {
                let ran = self.since.elapsed();
                if ran < MIN_RATE_SPAN {
                    std::thread::sleep(MIN_RATE_SPAN - ran);
                }
            }
            self.processes = instances(cpu);
            let processes = std::mem::take(&mut self.processes);
            let drained = self.drain(&processes);
            let network = apps_network(
                instance_of_pid(&processes),
                &sockets,
                drained.as_ref().map(|(traffic, _)| traffic),
                drained.as_ref().map_or(Duration::ZERO, |(_, span)| *span),
            );
            self.processes = processes;
            Ok(network)
        }

        /// The traffic over the period up to now, resolved by `span`, the CPU
        /// period (its processes include those that exited during it); `None`
        /// when traffic is not counted (not elevated, or the session failed).
        pub fn period(&mut self, span: &AppsCpu) -> Option<NetworkPeriod> {
            self.prepare();
            self.events.as_ref()?;
            self.processes = instances(span);
            let processes = std::mem::take(&mut self.processes);
            self.drain(&processes);
            self.processes = processes;
            Some(self.period.clone())
        }

        /// Starts the period afresh: what was counted so far is dropped.
        pub fn reset_period(&mut self) {
            if let Some(events) = &self.events {
                events.flush();
                events.take();
                self.since = Instant::now();
            }
            self.period = NetworkPeriod::default();
        }

        /// Stops the trace session until the next sample, unless it runs always;
        /// what it counted until now stays in the period.
        pub fn pause(&mut self) {
            if self.always {
                return;
            }
            let processes = std::mem::take(&mut self.processes);
            self.drain(&processes);
            self.processes = processes;
            self.events = None;
            self.failed = false;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::app_cpu::AppCpuCollector;
        use rwpi_core::process_map::ProcessMap;
        use std::io::{Read, Write};

        const BYTES: usize = 300_000;

        /// Sends `BYTES` to itself over loopback TCP: this process both sends
        /// and receives them.
        fn loopback_traffic() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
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

        /// The period counts traffic while paused only when the trace runs
        /// always, and resets on Clear. Needs administrator rights; without them
        /// it checks only that no period is reported.
        #[test]
        fn period_counts_traffic_while_paused_only_when_always() {
            let mut cpu = AppCpuCollector::new().expect("cpu");
            let mut map = ProcessMap::new();
            let mut net = AppNetworkCollector::new();
            let reading = cpu.sample(None, &mut map).expect("sample");
            net.sample(&reading).expect("network sample");
            if !elevation::is_elevated() {
                assert_eq!(net.period(&reading), None);
                eprintln!("not elevated: no traffic over a period, as expected");
                return;
            }
            for always in [true, false] {
                net.set_always(always);
                net.reset_period();
                net.pause();
                loopback_traffic();
                let wanted = if always { BYTES as u64 } else { 0 };
                let counted = wait_for_counted(&mut cpu, &mut map, &mut net, wanted);
                if always {
                    assert!(counted.sent >= BYTES as u64, "{counted:?}");
                    assert!(counted.received >= BYTES as u64, "{counted:?}");
                } else {
                    assert!(counted.sent < BYTES as u64, "{counted:?}");
                }
                // Counted while running again, after the pause.
                loopback_traffic();
                let counted = wait_for_counted(&mut cpu, &mut map, &mut net, BYTES as u64);
                assert!(counted.sent >= BYTES as u64, "{counted:?}");
            }
            net.reset_period();
            let reading = cpu.sample(None, &mut map).expect("sample");
            let period = net.period(&reading).expect("period");
            assert!(own(&period).sent < BYTES as u64, "cleared");
        }

        /// This process's traffic over the period, read until at least `wanted`
        /// was counted both ways or 5 s passed: ETW hands flushed buffers to the
        /// consumer thread asynchronously, so bytes may come with a later reading.
        fn wait_for_counted(
            cpu: &mut AppCpuCollector,
            map: &mut ProcessMap,
            net: &mut AppNetworkCollector,
            wanted: u64,
        ) -> Traffic {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                // Grouped by a CPU sample that knows this process.
                let reading = cpu.sample(None, map).expect("sample");
                let counted = own(&net.period(&reading).expect("period"));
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
    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::network::{AppsNetwork, NetworkPeriod};

    #[derive(Default)]
    pub struct AppNetworkCollector;

    impl AppNetworkCollector {
        pub fn new() -> Self {
            Self
        }

        pub fn prepare(&mut self) {}

        pub fn set_always(&mut self, _always: bool) {}

        pub fn sample(&mut self, _cpu: &AppsCpu) -> anyhow::Result<AppsNetwork> {
            anyhow::bail!("per-application network use is only available on Windows")
        }

        pub fn period(&mut self, _span: &AppsCpu) -> Option<NetworkPeriod> {
            None
        }

        pub fn reset_period(&mut self) {}

        pub fn pause(&mut self) {}
    }
}
