//! The RWPI service: makes the [`Privileged`](crate::collectors::privileged::Privileged)
//! calls for UIs that run without administrator rights.
//!
//! - [`server`]: the service's side ([`server::serve`]).
//! - [`client`]: the UI's side ([`client::ServiceClient`], a `Privileged`).
//! - [`source`]: the UI's choice between the service and this process.
//! - [`protocol`]: the messages, rkyv-encoded: requests over the pipe,
//!   answers through a shared section per client.

pub mod client;
pub mod history;
mod open_files;
pub mod protocol;
pub mod server;
pub mod source;

pub use crate::collectors::pipe::PIPE_NAME;

#[cfg(all(test, windows))]
mod tests {
    use super::client::ServiceClient;
    use super::history::{Background, BackgroundSpeed, HistoryKeeper};
    use super::server::{serve, Access};
    use crate::collectors::pipe::{current_user, Listener};
    use crate::collectors::privileged::{Host, Privileged, ScanRequest, ThreadQuery};
    use crate::model::process_map::ProcessId;
    use std::sync::Arc;

    fn pipe_name(test: &str) -> String {
        format!(r"\\.\pipe\RWPI-test-service-{test}-{}", std::process::id())
    }

    fn start(test: &str, access: Access) -> String {
        start_with_history(test, access, Arc::new(HistoryKeeper::new()))
    }

    fn start_with_history(test: &str, access: Access, history: Arc<HistoryKeeper>) -> String {
        let name = pipe_name(test);
        let listener = Listener::create(&name).expect("create the pipe");
        std::thread::spawn(move || serve(listener, access, Host::new(), history));
        name
    }

    fn this_process() -> ProcessId {
        let reading = crate::collectors::process::ProcessLister::default()
            .entries()
            .expect("process list");
        let me = reading
            .iter()
            .find(|e| e.memory.pid == std::process::id())
            .expect("this process is listed");
        ProcessId {
            pid: me.memory.pid,
            create_time: me.create_time,
        }
    }

    #[test]
    fn open_files_through_the_service() {
        use super::source::{connect_installed, TEST_THROUGH_SERVICE_VARIABLE};
        use std::time::Instant;

        let installed = std::env::var_os(TEST_THROUGH_SERVICE_VARIABLE).is_some();
        let client = if installed {
            let client = connect_installed(false).unwrap().expect("running service");
            assert!(client.elevated());
            assert!(!client.other_build());
            client
        } else {
            let name = start("open-files", Access::User(current_user().unwrap()));
            ServiceClient::connect(&name, Some(std::process::id()))
                .unwrap()
                .unwrap()
        };
        let me = this_process();
        let _file = std::fs::File::open("Cargo.toml").unwrap();
        let start = Instant::now();
        let snapshot = client.open_files(&|| false).unwrap();
        let elapsed = start.elapsed();
        let answer = super::protocol::Answer::OpenFiles(Some(snapshot));
        let transfer = Instant::now();
        let bytes = super::protocol::encode(&answer).unwrap();
        let super::protocol::Answer::OpenFiles(Some(snapshot)) =
            super::protocol::decode::<super::protocol::Answer>(&bytes).unwrap()
        else {
            panic!("expected an open files reply");
        };
        eprintln!(
            "service: {} rows, {} incomplete, truncated={}, {elapsed:?}, {} bytes, encode + decode {:?}",
            snapshot.rows.len(), snapshot.unreadable, snapshot.truncated, bytes.len(), transfer.elapsed()
        );
        let own = |suffix: &str| {
            snapshot
                .rows
                .iter()
                .find(|r| r.owner == me && r.path.to_lowercase().ends_with(suffix))
                .unwrap()
        };
        assert!(own(r"\rwpi-data\cargo.toml").uses.handles > 0);
        assert!(own(r"\ntdll.dll").uses.mappings > 0);

        if installed {
            let start = Instant::now();
            let local = crate::collectors::open_files::scan(|| false).unwrap();
            eprintln!(
                "local: {} rows, {} incomplete, truncated={}, {:?}",
                local.rows.len(),
                local.unreadable,
                local.truncated,
                start.elapsed()
            );
        }
    }

    #[test]
    #[ignore = "needs administrator rights and idle hardware counters"]
    fn cache_warning_retries_through_service() {
        use crate::collectors::etw::pmc::{profile_sources, CacheEvents};
        use crate::collectors::privileged::{Trace, TraceUse};
        use crate::model::attribution::CacheIssue;

        let sources = profile_sources().expect("profile sources");
        let other = CacheEvents::experiment(&[sources["LLCMisses"]]).expect("first recorder");
        let name = start("cache", Access::User(current_user().expect("user")));
        let mut client = ServiceClient::connect(&name, Some(std::process::id()))
            .expect("connect")
            .expect("the service is listening");
        let me = this_process();
        let mut trace = TraceUse::new(Trace::Cache);
        for _ in 0..2 {
            trace.start(&mut client);
            let Some(CacheIssue::Busy(sessions)) = trace.cache_issue() else {
                panic!("expected a busy warning, got {:?}", trace.cache_issue());
            };
            assert!(sessions.iter().any(|s| s.controller == Some(me)
                && s.name
                    .as_deref()
                    .is_some_and(|n| n.starts_with("RWPI-Cache-"))));
        }
        drop(other);
        trace.start(&mut client);
        assert!(trace.counting());
        assert!(trace.cache_issue().is_none());
        trace.stop(&mut client);
    }

    #[test]
    fn calls_are_answered_through_the_service() {
        let name = start("calls", Access::User(current_user().expect("user")));
        let mut client = ServiceClient::connect(&name, Some(std::process::id()))
            .expect("connect")
            .expect("the service is listening");
        assert!(!client.other_build(), "built from the same code");
        let me = this_process();
        assert_eq!(client.open_processes(&[me]).expect("open"), vec![true]);
        let stale = ProcessId {
            create_time: me.create_time + 1,
            ..me
        };
        let accounts = client.process_accounts(&[me, stale]).expect("accounts");
        assert_eq!(accounts[0].sid, Some(current_user().expect("user")));
        assert_eq!(
            accounts[0].elevated,
            Some(crate::collectors::elevation::is_elevated())
        );
        assert_eq!(accounts[1].sid, None);
        assert_eq!(
            client.process_ends(&[me]).expect("ends"),
            vec![None],
            "running"
        );
        client.close_processes(&[me]).expect("close");
        let lines = client.command_lines(&[me]).expect("command lines");
        if crate::collectors::elevation::is_elevated()
            || crate::collectors::service_control::command_lines_unelevated()
        {
            assert!(lines[0].as_deref().is_some_and(|l| !l.is_empty()));
        } else {
            assert_eq!(lines, [None], "withheld from a client that is not elevated");
        }
        // SAFETY: GetCurrentThreadId has no preconditions.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let details = client
            .thread_details(&[ThreadQuery { pid: me.pid, tid }])
            .expect("thread details");
        assert_eq!(details.len(), 1);
        // A whole scan: larger than the first section, so it grows.
        let attribution = client
            .scan(&ScanRequest {
                processes: Vec::new(),
                recheck: None,
                match_contents: true,
                classify_private: true,
            })
            .expect("scan");
        let own = attribution
            .processes
            .iter()
            .find(|p| p.pid == me.pid && p.create_time == me.create_time)
            .expect("test process in the scan");
        assert!(own.path.as_deref().is_some_and(|path| !path.is_empty()));
        // The request supplied no identities. A scan must not independently
        // disclose arguments, even when the service could read them.
        assert!(attribution
            .processes
            .iter()
            .all(|p| p.command_line.is_none()));
        // The kernel's memory, read in the service as it would be here.
        let start = std::time::Instant::now();
        let kernel = client.kernel_memory().expect("kernel memory");
        let first_took = start.elapsed();
        assert!(kernel.tags.len() > 100 && kernel.drivers.drivers.len() > 50);
        assert_eq!(kernel.found_in.len(), kernel.tags.len());
        // Where drivers are loaded never leaves the service.
        assert!(kernel.drivers.addresses_hidden());
        // Another client at the same time.
        let mut second = ServiceClient::connect(&name, None)
            .expect("connect")
            .expect("a second client is served");
        assert_eq!(second.open_processes(&[me]).expect("open"), vec![true]);
        // It gets the owners the first client's reading searched for, from
        // what the service kept.
        let start = std::time::Instant::now();
        let again = second.kernel_memory().expect("kernel memory");
        let took = start.elapsed();
        // Searching the files is most of a first reading.
        assert!(
            took < first_took / 3,
            "kept, not searched again: {took:?} after {first_took:?}"
        );
        let owners = |k: &crate::model::kernel::KernelMemory| {
            k.tags
                .iter()
                .zip(&k.found_in)
                .map(|(t, f)| (t.tag, f.clone()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let (first, second) = (owners(&kernel), owners(&again));
        assert!(first
            .iter()
            .filter(|(tag, _)| second.contains_key(*tag))
            .all(|(tag, found)| second[tag] == *found));
    }

    #[test]
    fn the_service_keeps_chart_history_at_the_speeds_set() {
        let keeper = Arc::new(HistoryKeeper::new());
        let name = start_with_history(
            "history",
            Access::User(current_user().expect("user")),
            keeper.clone(),
        );
        let mut client = ServiceClient::connect(&name, None)
            .expect("connect")
            .expect("the service is listening");
        // The test's service starts without the recorded speeds.
        assert_eq!(client.background().expect("settings"), Background::OFF);
        assert!(client.chart_history().expect("history").cpu.is_empty());
        let high = Background {
            processes: true,
            process_window: crate::model::process_history::Window::Five,
            process_battery: BackgroundSpeed::High,
            plugged: BackgroundSpeed::High,
            battery: BackgroundSpeed::High,
            ..Background::OFF
        };
        if crate::collectors::elevation::is_elevated() {
            client.set_background(high).expect("switch on");
        } else {
            let denied = client.set_background(high).expect_err("requires elevation");
            assert!(denied.is::<super::client::CallFailed>());
            assert_eq!(
                client.background().expect("still connected"),
                Background::OFF
            );
            keeper.set(high).expect("switch on");
        }
        assert_eq!(client.background().expect("settings"), high);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let history = loop {
            let history = client.chart_history().expect("history");
            if history.cpu.len() >= 2 || std::time::Instant::now() > deadline {
                break history;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        };
        assert!(history.cpu.len() >= 2, "sampled every second");
        assert!(history.cpu[0].age > history.cpu[1].age, "oldest first");
        if !crate::collectors::elevation::is_elevated() {
            client
                .set_background(Background::OFF)
                .expect_err("cannot clear history");
            assert_eq!(client.background().expect("settings"), high);
            assert!(client.chart_history().expect("history preserved").cpu.len() >= 2);
        }
        let frame = crate::collectors::process_history::ProcessHistoryCollector::default()
            .sample(std::time::Duration::from_secs(1))
            .unwrap();
        let id = frame
            .instances()
            .find(|p| p.pid == std::process::id())
            .unwrap();
        let window = crate::model::process_history::Window::Five;
        let points = loop {
            let points = client.process_history(&[id, id], None, window).unwrap();
            if points.len() >= 2 || std::time::Instant::now() >= deadline {
                break points;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        assert!(
            points.len() >= 2 && points[1].usage.private > 0 && points[1].usage.rates.is_some()
        );
        let active = frame.active.as_ref().unwrap();
        let run = active.members[&id];
        let key = active
            .keys
            .iter()
            .find(|(_, value)| **value == run)
            .unwrap()
            .0
            .as_str();
        assert!(client
            .process_history(&[id], Some("wrong-key"), window)
            .unwrap()
            .is_empty());
        let apps = client.process_history(&[id], Some(key), window).unwrap();
        assert!(apps.len() >= 2 && apps[0].usage.private >= points[0].usage.private);
        keeper
            .set(Background {
                processes: false,
                ..high
            })
            .unwrap();
        assert!(client
            .process_history(&[id], Some(key), window)
            .unwrap()
            .is_empty());
        assert!(!client.chart_history().unwrap().cpu.is_empty());
        keeper
            .set(Background {
                processes: true,
                process_battery: BackgroundSpeed::High,
                ..Background::OFF
            })
            .unwrap();
        assert!(client.chart_history().unwrap().cpu.is_empty());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while client
            .process_history(&[id], Some(key), window)
            .unwrap()
            .is_empty()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "independent process recording"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        keeper.set(Background::OFF).expect("switch off");
        assert!(client.chart_history().expect("history").cpu.is_empty());
    }

    #[test]
    fn users_not_admitted_and_impostors_are_refused() {
        let name = start("refused", Access::User("S-1-5-21-0-0-0-1001".into()));
        let refused = ServiceClient::connect(&name, None).err().expect("refused");
        assert!(
            format!("{refused:#}").contains("may not use"),
            "{refused:#}"
        );
        // The server is not the process the client expects.
        let wrong = ServiceClient::connect(&name, Some(std::process::id() + 1))
            .err()
            .expect("wrong server");
        assert!(
            format!("{wrong:#}").contains("not by the RWPI service"),
            "{wrong:#}"
        );
    }

    /// A process gets its connections up to the limit and no more; one
    /// closed makes room again.
    #[test]
    fn a_process_gets_a_limited_number_of_connections() {
        use super::server::MAX_CONNECTIONS_PER_PROCESS;
        let name = start("connections", Access::User(current_user().expect("user")));
        let connect = || ServiceClient::connect(&name, None);
        let mut held: Vec<ServiceClient> = (0..MAX_CONNECTIONS_PER_PROCESS)
            .map(|_| connect().expect("connect").expect("within the limit"))
            .collect();
        let refused = connect().err().expect("one too many");
        assert!(
            format!("{refused:#}").contains("connections already"),
            "{refused:#}"
        );
        held.pop();
        // The service notices the closed connection on its own thread.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let again = loop {
            match connect() {
                Ok(client) => break client,
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50))
                }
                Err(e) => panic!("no room after closing one: {e:#}"),
            }
        };
        assert!(again.is_some());
    }

    #[test]
    fn a_service_of_another_version_is_told_apart() {
        use super::client::OtherVersion;
        use super::protocol::{other_version, read_hello, VERSION};
        // A newer service answers in the fixed handshake; one from before it
        // could not read the hello and hangs up.
        for (test, reply) in [("newer", Some(VERSION + 1)), ("older", None)] {
            let name = pipe_name(test);
            let mut listener = Listener::create(&name).expect("create the pipe");
            let server = std::thread::spawn(move || {
                let mut connection = listener.accept().expect("accept").expect("a client");
                let hello = connection.reader.read().expect("read").expect("hello");
                assert_eq!(read_hello(hello), Some(VERSION));
                if let Some(version) = reply {
                    connection
                        .writer
                        .write(&other_version(version))
                        .expect("reply");
                }
            });
            let error = ServiceClient::connect(&name, None).err().expect("refused");
            assert_eq!(
                error.downcast_ref::<OtherVersion>(),
                Some(&OtherVersion { service: reply }),
                "{error:#}"
            );
            server.join().expect("server");
        }
        // And the real service tells a UI of another version its own.
        let name = start("version", Access::User(current_user().expect("user")));
        let (mut reader, mut writer, _) = crate::collectors::pipe::connect(&name)
            .expect("connect")
            .expect("served");
        writer
            .write(&super::protocol::hello(VERSION + 1))
            .expect("hello");
        let reply = reader.read().expect("read").expect("a reply");
        assert_eq!(super::protocol::read_other_version(reply), Some(VERSION));
    }

    #[test]
    fn a_service_built_from_other_code_is_used_and_told_apart() {
        use super::protocol::{encode, read_hello, Reply, BUILD, VERSION};
        use crate::collectors::shm;
        let name = pipe_name("build");
        let mut listener = Listener::create(&name).expect("create the pipe");
        // Speaks this protocol, but reports another build.
        let server = std::thread::spawn(move || {
            let mut connection = listener.accept().expect("accept").expect("a client");
            let hello = connection.reader.read().expect("read").expect("hello");
            assert_eq!(read_hello(hello), Some(VERSION));
            let section = shm::Writer::create(1 << 16).expect("section");
            let welcome = Reply::Welcome {
                elevated: false,
                build: format!("not {BUILD}"),
                section: section.share_with(connection.pid).expect("share"),
                capacity: section.capacity() as u64,
            };
            connection
                .writer
                .write(&encode(&welcome).expect("encode"))
                .expect("welcome");
            // Until the client hangs up.
            while connection.reader.read().ok().flatten().is_some() {}
        });
        let client = ServiceClient::connect(&name, None)
            .expect("connected, the protocol being the same")
            .expect("served");
        assert!(client.other_build());
        drop(client);
        server.join().expect("server");
    }

    #[test]
    fn the_build_identifies_the_code() {
        let build = super::protocol::BUILD;
        assert_eq!(build.len(), 16, "{build}");
        assert!(build.chars().all(|c| c.is_ascii_hexdigit()), "{build}");
    }

    /// Fuzzing over the pipe: damaged requests and hellos end only their own
    /// connection, requests that still decode (any values) are answered, and
    /// the service goes on serving. Test only.
    #[test]
    fn damaged_requests_end_only_their_connection() {
        use super::protocol::{decode, encode, hello, Call, Reply, VERSION};
        use crate::collectors::pipe;
        let name = start("fuzz", Access::User(current_user().expect("user")));
        let me = this_process();
        let seeds: Vec<Vec<u8>> = [
            Call::OpenProcesses(vec![me; 3]),
            Call::ProcessAccounts(vec![me; 2]),
            Call::ProcessEnds(vec![me]),
            Call::CloseProcesses(vec![me]),
            Call::CommandLines(vec![me; 2]),
            Call::ThreadDetails(vec![ThreadQuery {
                pid: me.pid,
                tid: 1,
            }]),
            Call::ProcessEvents,
            Call::Settings,
        ]
        .iter()
        .map(|call| encode(call).expect("encode").to_vec())
        .collect();
        let mut state = 0x0bad_5eed_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let connect = || {
            let (mut reader, mut writer, _) = pipe::connect(&name)
                .expect("connect")
                .expect("the service is listening");
            writer.write(&hello(VERSION)).expect("hello");
            let welcome = reader.read().expect("read").expect("welcome");
            assert!(matches!(
                decode::<Reply>(welcome).expect("decode"),
                Reply::Welcome { .. }
            ));
            (reader, writer)
        };
        let (mut reader, mut writer) = connect();
        let (mut answered, mut dropped) = (0, 0);
        for round in 0..400u64 {
            if round % 50 == 0 {
                // A damaged hello: refused, and the next client is served.
                let (mut r, mut w, _) = pipe::connect(&name).expect("connect").expect("listening");
                let mut bad = hello(VERSION);
                bad[(next() % 8) as usize] ^= 1 << (next() % 8);
                w.write(&bad).expect("write");
                let _ = r.read();
            }
            let mut message = seeds[(next() % seeds.len() as u64) as usize].clone();
            for _ in 0..=next() % 6 {
                let at = (next() % message.len() as u64) as usize;
                message[at] = next() as u8;
            }
            writer.write(&message).expect("write");
            match reader.read() {
                Ok(Some(reply)) => {
                    assert!(matches!(
                        decode::<Reply>(reply).expect("a reply the client can read"),
                        Reply::Answer { .. } | Reply::Failed { .. }
                    ));
                    answered += 1;
                }
                Ok(None) | Err(_) => {
                    dropped += 1;
                    (reader, writer) = connect();
                }
            }
        }
        eprintln!("{answered} damaged requests answered, {dropped} connections ended");
        assert!(dropped > 0 && answered > 0);
        drop((reader, writer));
        // Served as before.
        let mut client = ServiceClient::connect(&name, Some(std::process::id()))
            .expect("connect")
            .expect("served");
        assert_eq!(client.open_processes(&[me]).expect("open"), vec![true]);
    }
}
