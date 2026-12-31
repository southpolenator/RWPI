//! Messages between the UI and the RWPI service, encoded with rkyv. Requests
//! and short replies go over the pipe; answers, which can be large (a memory
//! scan), are written to the client's shared section and announced by a reply.
//! Both ends must speak the same protocol: the handshake compares [`VERSION`],
//! and the welcome tells the UI the service's [`BUILD`], so a service built from
//! other code is noticed too (and offered an update) though the UI can use it.
//! The handshake itself is not rkyv but a fixed 8-byte message
//! ([`hello`], [`other_version`]) that never changes, so builds that speak
//! different versions can always tell each other theirs (the UI then offers to
//! update the service).
//!
//! Every message is validated when decoded (rkyv's `bytecheck`): what the
//! other end sends cannot make this one read out of bounds, whoever it is.

use std::collections::HashMap;

use super::history::{Background, ChartHistory};
use crate::collectors::privileged::{
    ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail, ThreadQuery, Trace,
};
use crate::collectors::process_control::ProcessAccount;
use crate::model::attribution::Attribution;
use crate::model::disk::DiskBytes;
use crate::model::gpu::GpuAllocation;
use crate::model::kernel::KernelMemory;
use crate::model::network::Traffic;
use crate::model::power::EnergyEvent;
use crate::model::process_history::{Usage, Window};
use crate::model::process_map::ProcessId;

/// Bump on any change to these messages or to a type they carry.
pub const VERSION: u32 = 29;

/// Identity of the code the service runs: a hash of this crate's and the
/// service's sources and the dependencies' versions (`build.rs`). The same in a
/// UI and a service built from the same sources.
pub const BUILD: &str = env!("RWPI_BUILD");

/// First message of a connection, from the UI: "RWPI" and its version.
const HELLO: [u8; 4] = *b"RWPI";
/// The service's reply to a hello of another version: "RWPV" and its own.
const OTHER_VERSION: [u8; 4] = *b"RWPV";

fn tagged(tag: [u8; 4], version: u32) -> [u8; 8] {
    let mut message = [0; 8];
    message[..4].copy_from_slice(&tag);
    message[4..].copy_from_slice(&version.to_le_bytes());
    message
}

fn untag(tag: [u8; 4], message: &[u8]) -> Option<u32> {
    let (head, version) = message.split_first_chunk::<4>()?;
    let version: [u8; 4] = version.try_into().ok()?;
    (*head == tag).then(|| u32::from_le_bytes(version))
}

/// The UI's first message, saying which version it speaks.
pub fn hello(version: u32) -> [u8; 8] {
    tagged(HELLO, version)
}

/// The version a hello speaks; `None` if `message` is not a hello.
pub fn read_hello(message: &[u8]) -> Option<u32> {
    untag(HELLO, message)
}

/// The service's reply to a hello of another version than its own.
pub fn other_version(version: u32) -> [u8; 8] {
    tagged(OTHER_VERSION, version)
}

/// The service's version, if `message` says it speaks another one.
pub fn read_other_version(message: &[u8]) -> Option<u32> {
    untag(OTHER_VERSION, message)
}

/// A [`Privileged`](crate::collectors::privileged::Privileged) call, from the
/// UI to the service over the pipe, after the handshake.
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum Call {
    OpenProcesses(Vec<ProcessId>),
    ProcessAccounts(Vec<ProcessId>),
    ProcessEnds(Vec<ProcessId>),
    CloseProcesses(Vec<ProcessId>),
    SetTrace(Trace, bool),
    ProcessEvents,
    NetworkTraffic,
    DiskIo,
    FileIo,
    /// Start or continue the one snapshot on this connection.
    OpenFiles,
    CacheMisses,
    EnergyEvents,
    GpuAllocations,
    KernelMemory,
    BeginProfile(ProcessId),
    EndProfile,
    ThreadDetails(Vec<ThreadQuery>),
    CommandLines(Vec<ProcessId>),
    Scan(ScanRequest),
    /// The charts' history the service keeps (empty while it keeps none).
    ChartHistory,
    ProcessHistory(Vec<ProcessId>, Option<String>, Window),
    /// Elevated clients only. Sets how often the service samples the charts in the background, on
    /// mains power and on battery (off at both: it forgets their history).
    SetBackground(Background),
    /// The service's own settings.
    Settings,
}

/// From the service to the UI, over the pipe.
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum Reply {
    /// Answer to a [`hello`] of this version: the client's shared section (a handle
    /// value in the client process) and its size.
    Welcome {
        elevated: bool,
        /// The service's [`BUILD`].
        build: String,
        section: u64,
        capacity: u64,
    },
    /// The connection is refused, and why.
    Refused { reason: String },
    /// The answer to the last call is in the shared section, `len` bytes from
    /// its start; with `section`, in a new, larger one (handle, size) that
    /// replaces the old.
    Answer {
        len: u64,
        section: Option<(u64, u64)>,
    },
    /// The call failed.
    Failed { message: String },
}

/// What a call returns, in the shared section.
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum Answer {
    Opened(Vec<bool>),
    ProcessAccounts(Vec<ProcessAccount>),
    Ends(Vec<Option<ProcessEnd>>),
    Done,
    Trace(crate::collectors::privileged::TraceStatus),
    Events(Vec<ProcessEvent>),
    Traffic(HashMap<u32, Traffic>),
    Disk(HashMap<u32, DiskBytes>),
    Files(Box<crate::model::disk::FileIo>),
    /// None while the worker is scanning. Closing the connection cancels it.
    OpenFiles(Option<crate::model::open_files::Snapshot>),
    CacheMisses(crate::collectors::privileged::CacheCounts),
    Energy(Vec<EnergyEvent>),
    Allocations(Vec<GpuAllocation>),
    KernelMemory(Box<KernelMemory>),
    Profile(Box<crate::model::inspection::Profile>),
    Threads(Vec<ThreadDetail>),
    CommandLines(Vec<Option<String>>),
    Scan(Box<Attribution>),
    History(Box<ChartHistory>),
    ProcessHistory(Vec<super::history::Recorded<Usage>>),
    Settings {
        background: Background,
    },
}

/// Encodes a message.
pub fn encode<T>(message: &T) -> anyhow::Result<rkyv::util::AlignedVec>
where
    T: for<'a> rkyv::Serialize<
        rkyv::api::high::HighSerializer<
            rkyv::util::AlignedVec,
            rkyv::ser::allocator::ArenaHandle<'a>,
            rkyv::rancor::Error,
        >,
    >,
{
    Ok(rkyv::to_bytes::<rkyv::rancor::Error>(message)?)
}

/// Validates and decodes a message. `bytes` need no particular alignment (a
/// pipe message is read into a plain buffer): they are copied into an aligned
/// one when they are not aligned for rkyv.
pub fn decode<T>(bytes: &[u8]) -> anyhow::Result<T>
where
    T: rkyv::Archive,
    T::Archived: for<'a> rkyv::bytecheck::CheckBytes<rkyv::api::high::HighValidator<'a, rkyv::rancor::Error>>
        + rkyv::Deserialize<T, rkyv::api::high::HighDeserializer<rkyv::rancor::Error>>,
{
    const ALIGN: usize = 16;
    if (bytes.as_ptr() as usize).is_multiple_of(ALIGN) {
        return Ok(rkyv::from_bytes::<T, rkyv::rancor::Error>(bytes)?);
    }
    let mut aligned = rkyv::util::AlignedVec::<ALIGN>::with_capacity(bytes.len());
    aligned.extend_from_slice(bytes);
    Ok(rkyv::from_bytes::<T, rkyv::rancor::Error>(&aligned)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_round_trip_and_damage_is_caught() {
        let call = Call::OpenProcesses(vec![ProcessId {
            pid: 7,
            create_time: 42,
        }]);
        let bytes = encode(&call).expect("encode");
        match decode::<Call>(&bytes).expect("decode") {
            Call::OpenProcesses(ids) => assert_eq!(ids[0].pid, 7),
            other => panic!("decoded {other:?}"),
        }
        // Unaligned, as a pipe message may be.
        let mut shifted = vec![0u8];
        shifted.extend_from_slice(&bytes);
        assert!(decode::<Call>(&shifted[1..]).is_ok());
        // Garbage is refused, not trusted.
        assert!(decode::<Call>(&[0xff; 64]).is_err());
        assert!(decode::<Call>(&bytes[..bytes.len() - 4]).is_err());
    }

    #[test]
    fn profile_round_trip_preserves_stacks_and_scheduler_totals() {
        let profile = crate::model::inspection::Profile {
            stacks: vec![(vec!["npfs.sys".into(), "NtWriteFile".into()], 19)],
            waits: vec![(28, 500)],
            ready: 72,
            ..Default::default()
        };
        let bytes = encode(&Answer::Profile(Box::new(profile))).unwrap();
        let Answer::Profile(decoded) = decode::<Answer>(&bytes).unwrap() else {
            panic!("profile reply");
        };
        assert_eq!(decoded.stacks[0].0, ["npfs.sys", "NtWriteFile"]);
        assert_eq!(decoded.waits, [(28, 500)]);
        assert_eq!(decoded.ready, 72);
    }

    #[test]
    fn energy_cycle_times_survive_a_service_round_trip() {
        use crate::model::power::EnergyCycle;
        let cycles = [123_456_789, 456_789_012].map(|ended_at| {
            EnergyEvent::Cycle(EnergyCycle {
                ended_at,
                duration_ms: 30_000,
                ..Default::default()
            })
        });
        let bytes = encode(&Answer::Energy(cycles.to_vec())).unwrap();
        let Answer::Energy(decoded) = decode::<Answer>(&bytes).unwrap() else {
            panic!("energy reply");
        };
        assert_eq!(decoded, cycles);
    }

    #[test]
    fn open_files_preserves_owner_paths_counts_and_partial_results() {
        use crate::model::open_files::{OpenFile, Snapshot, Uses};
        let owner = ProcessId {
            pid: 17,
            create_time: 123456789,
        };
        let path = r"C:\test\文.txt";
        let snapshot = Snapshot {
            rows: vec![OpenFile {
                owner,
                process: "test.exe".into(),
                path: path.into(),
                uses: Uses {
                    handles: 2,
                    mappings: 3,
                },
            }],
            unreadable: 4,
            truncated: true,
        };
        let bytes = encode(&Answer::OpenFiles(Some(snapshot))).unwrap();
        let Answer::OpenFiles(Some(result)) = decode::<Answer>(&bytes).unwrap() else {
            panic!("expected a completed snapshot")
        };
        assert!(result.truncated);
        assert_eq!(result.unreadable, 4);
        let file = &result.rows[0];
        assert_eq!(file.owner, owner);
        assert_eq!(&*file.process, "test.exe");
        assert_eq!(file.path, path);
        assert_eq!((file.uses.handles, file.uses.mappings), (2, 3));
    }

    #[test]
    fn file_activity_keeps_pids_paths_and_unknown_requests_separate() {
        let mut counts = crate::model::disk::FileIo::default();
        let path = r"C:\test\文.txt";
        use crate::model::disk::{FileRequest, FileStats};
        let read = FileStats {
            bytes: DiskBytes {
                read: 11,
                written: 0,
            },
            ordinary: DiskBytes {
                read: 11,
                written: 0,
            },
            ..Default::default()
        };
        let write = FileStats {
            bytes: DiskBytes {
                read: 0,
                written: 19,
            },
            paging: DiskBytes {
                read: 0,
                written: 19,
            },
            non_cached: DiskBytes {
                read: 0,
                written: 19,
            },
            flushes: 3,
            writes: 1,
            last: Some(FileRequest {
                stamp: 5,
                tid: Some(23),
                offset: Some(1 << 40),
            }),
            ..Default::default()
        };
        counts.record(12, path, read);
        counts.record(12, path, write);
        counts.record(12, "", read);
        counts.record(34, path, write);
        counts.defer(34, 7, read);
        counts.resolved.insert(8, path.to_owned());
        counts.lost_buffers = 2;
        let physical = FileStats {
            disk: Some(3),
            reads: 1,
            timed: 1,
            response_ns: 50_000,
            priority: Some(3),
            ..read
        };
        counts.record(12, path, physical);
        let bytes = encode(&Answer::Files(Box::new(counts))).unwrap();
        let Answer::Files(decoded) = decode::<Answer>(&bytes).unwrap() else {
            panic!("file reply")
        };
        assert_eq!(decoded.pending[&(34, 7, None)], read);
        assert_eq!(decoded.resolved[&8], path);
        assert_eq!(decoded.physical[&(12, 3)][path], physical);
        assert!(decoded.incomplete());
        let mut both = read;
        both.add(write);
        assert_eq!(decoded.processes[&12][path], both);
        assert_eq!(both.bytes.total(), 30);
        assert_eq!(decoded.processes[&12][""], read);
        assert_eq!(decoded.processes[&34][path], write);
        assert!(!decoded.truncated);
    }

    #[test]
    fn cache_counts_survive_a_service_round_trip() {
        let mut counts = crate::collectors::privileged::CacheCounts::default();
        counts.record(12, 1234, 5678);
        let bytes = encode(&Answer::CacheMisses(counts)).expect("encode");
        let Answer::CacheMisses(counts) = decode::<Answer>(&bytes).expect("decode") else {
            panic!("cache reply")
        };
        assert_eq!(counts.0[&12], (1234, 5678));
    }

    #[test]
    fn the_handshake_reads_back_and_is_not_mistaken() {
        assert_eq!(read_hello(&hello(3)), Some(3));
        assert_eq!(read_other_version(&other_version(1)), Some(1));
        assert_eq!(read_hello(&other_version(3)), None);
        assert_eq!(read_hello(b"RWPI"), None, "too short");
        assert_eq!(
            read_hello(&[hello(3).as_slice(), &[0]].concat()),
            None,
            "too long"
        );
    }

    /// A small, seeded generator, so a failure repeats.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    /// Requests as a UI sends them, to damage.
    fn valid_calls() -> Vec<rkyv::util::AlignedVec> {
        use crate::collectors::privileged::{ScanRequest, ThreadQuery, Trace};
        use crate::model::apps::ProcessInfo;
        let id = |pid| ProcessId {
            pid,
            create_time: u64::from(pid) * 1000,
        };
        let info = ProcessInfo {
            pid: 7,
            name: "firefox.exe".into(),
            parent_pid: 1,
            create_time: 42,
            path: Some(r"C:\Program Files\Mozilla Firefox\firefox.exe".into()),
            description: Some("Firefox".into()),
            windows_component: false,
            services: Some(Vec::new()),
            has_window: true,
            window_titles: vec!["A page".into()],
            command_line: Some("firefox.exe -contentproc".into()),
        };
        [
            Call::OpenProcesses((1..40).map(id).collect()),
            Call::ProcessAccounts(vec![id(7)]),
            Call::ProcessEnds(vec![id(5)]),
            Call::CloseProcesses(Vec::new()),
            Call::SetTrace(Trace::Network, true),
            Call::SetTrace(Trace::Files, true),
            Call::FileIo,
            Call::OpenFiles,
            Call::SetTrace(Trace::Cache, true),
            Call::CacheMisses,
            Call::NetworkTraffic,
            Call::KernelMemory,
            Call::ThreadDetails(vec![ThreadQuery { pid: 4, tid: 8 }; 5]),
            Call::CommandLines((1..10).map(id).collect()),
            Call::Scan(ScanRequest {
                processes: vec![info.clone(), info],
                recheck: Some(std::time::Duration::from_secs(60)),
                match_contents: true,
                classify_private: false,
            }),
            Call::SetBackground(Background::OFF),
            Call::Settings,
        ]
        .iter()
        .map(|call| encode(call).expect("encode"))
        .collect()
    }

    /// Fuzzing the service's input: random messages and damaged requests are
    /// refused or decoded, never a panic (the service runs as SYSTEM and
    /// decodes what any administrator's program sends). Test only: nothing of
    /// it is built into the programs.
    #[test]
    fn random_and_damaged_requests_never_panic() {
        let seeds = valid_calls();
        for seed in &seeds {
            assert!(decode::<Call>(seed).is_ok(), "the seeds decode");
        }
        let mut rng = XorShift(0x5eed_1234_abcd_0001);
        let mut decoded = 0;
        for round in 0..50_000 {
            let mut message: Vec<u8> = match round % 4 {
                // Random bytes of any length.
                0 => (0..rng.below(600)).map(|_| rng.next() as u8).collect(),
                // A request with bytes changed.
                1 | 2 => {
                    let mut m = seeds[rng.below(seeds.len())].to_vec();
                    for _ in 0..=rng.below(8) {
                        let at = rng.below(m.len());
                        m[at] = match rng.below(4) {
                            0 => 0,
                            1 => 0xff,
                            2 => m[at] ^ (1 << rng.below(8)),
                            _ => rng.next() as u8,
                        };
                    }
                    m
                }
                // A request cut short or with bytes added.
                _ => {
                    let mut m = seeds[rng.below(seeds.len())].to_vec();
                    if rng.below(2) == 0 {
                        m.truncate(rng.below(m.len()));
                    } else {
                        m.extend((0..rng.below(64)).map(|_| rng.next() as u8));
                    }
                    m
                }
            };
            if decode::<Call>(&message).is_ok() {
                decoded += 1;
            }
            // Unaligned too, as a pipe message may be.
            message.insert(0, 0);
            let _ = decode::<Call>(&message[1..]);
            let _ = read_hello(&message[1..]);
        }
        eprintln!("{decoded} of 50000 damaged or random messages still decoded");
    }
}
