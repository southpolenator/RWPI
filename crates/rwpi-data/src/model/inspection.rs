//! One process instance, over a single recording. Clock ticks are 100 ns.
//! Stack counts and off-CPU time are independent of the process CPU counters.

#[cfg(any(windows, test))]
use std::collections::HashMap;

#[cfg(any(windows, test))]
use super::app_cpu::{ProcessCounters, ThreadCounters};

#[derive(Default, Debug)]
pub struct Report {
    pub seconds: f64,
    pub kernel: u64,
    pub user: u64,
    pub switches: u64,
    pub faults: u32,
    pub hard_faults: u32,
    pub reads: u64,
    pub writes: u64,
    pub other: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub threads: Vec<(u32, u64)>,
    pub exited: bool,
    pub profile: Option<Profile>,
}

#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct Recording {
    pub report: Report,
    threads: HashMap<(u32, u64), u64>,
}

#[cfg(any(windows, test))]
impl Recording {
    pub fn update(
        &mut self,
        first: &ProcessCounters,
        last: &ProcessCounters,
        previous: &[ThreadCounters],
        current: &[ThreadCounters],
        seconds: f64,
    ) {
        let r = &mut self.report;
        r.seconds = seconds;
        r.kernel = last.kernel_time.saturating_sub(first.kernel_time);
        r.user = last.user_time.saturating_sub(first.user_time);
        r.faults = last.page_faults.wrapping_sub(first.page_faults);
        r.hard_faults = last.hard_faults.wrapping_sub(first.hard_faults);
        r.reads = last.read_operations.saturating_sub(first.read_operations);
        r.writes = last.write_operations.saturating_sub(first.write_operations);
        r.other = last.other_operations.saturating_sub(first.other_operations);
        r.read_bytes = last.read_bytes.saturating_sub(first.read_bytes);
        r.write_bytes = last.write_bytes.saturating_sub(first.write_bytes);

        let key = |t: &ThreadCounters| (t.tid, t.create_time);
        let old: HashMap<_, _> = previous.iter().map(|t| (key(t), t)).collect();
        for t in current {
            let before = old.get(&key(t));
            r.switches += u64::from(
                t.context_switches
                    .wrapping_sub(before.map_or(0, |t| t.context_switches)),
            );
            let kernel = t
                .kernel_time
                .saturating_sub(before.map_or(0, |t| t.kernel_time));
            if kernel > 0 {
                *self.threads.entry(key(t)).or_default() += kernel;
            }
        }
    }

    pub fn finish(mut self) -> Report {
        let threads = &mut self.report.threads;
        threads.extend(
            self.threads
                .into_iter()
                .map(|((tid, _), ticks)| (tid, ticks)),
        );
        threads.sort_unstable_by_key(|&(tid, ticks)| (std::cmp::Reverse(ticks), tid));
        threads.truncate(5);
        self.report
    }
}

#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Profile {
    /// Only kernel modules and routine names. Never serialize sampled addresses.
    pub stacks: Vec<(Vec<String>, u64)>,
    pub omitted: u64,
    pub incomplete: bool,
    pub migrations: u64,
    pub ready: u64,
    pub waits: Vec<(u8, u64)>,
    pub wakeups: u64,
    pub wakers: Vec<(u32, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Activity {
    Pipe,
    Graphics,
    Network,
    Files,
    Memory,
    Sync,
    Io,
    Other,
}

impl Activity {
    /// Prefer a specific driver over generic I/O entry points on the same stack.
    pub fn classify(path: &[String]) -> Self {
        let mut kind = Self::Other;
        for frame in path {
            let lower = frame.to_ascii_lowercase();
            kind = kind.min(match lower.as_str() {
                "npfs.sys" => Self::Pipe,
                "dxgkrnl.sys" | "dxgmms2.sys" | "nvlddmkm.sys" | "amdkmdag.sys"
                | "igdkmd64.sys" | "igdkmdn64.sys" => Self::Graphics,
                "tcpip.sys" | "netio.sys" | "ndis.sys" | "afd.sys" | "fwpkclnt.sys" => {
                    Self::Network
                }
                "ntfs.sys" | "refs.sys" | "fastfat.sys" | "exfat.sys" => Self::Files,
                "mmaccessfault"
                | "ntallocatevirtualmemory"
                | "ntfreevirtualmemory"
                | "ntmapviewofsection"
                | "ntunmapviewofsection"
                | "ntprotectvirtualmemory" => Self::Memory,
                "ntwaitforsingleobject"
                | "obwaitformultipleobjects"
                | "obwaitforsingleobject"
                | "ntwaitformultipleobjects"
                | "ntsetevent"
                | "ntreleasekeyedevent"
                | "ntreleasesemaphore"
                | "kewaitforsingleobject"
                | "kewaitformultipleobjects" => Self::Sync,
                "ntreadfile"
                | "fltmgr.sys"
                | "ntwritefile"
                | "ntdeviceiocontrolfile"
                | "ntfscontrolfile"
                | "ntcreatefile"
                | "iofcalldriver" => Self::Io,
                _ => Self::Other,
            });
        }
        kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_wrap_and_reused_threads_start_at_zero() {
        let a = ThreadCounters {
            tid: 2,
            kernel_time: 100,
            context_switches: u32::MAX,
            ..Default::default()
        };
        let b = ThreadCounters {
            kernel_time: 110,
            context_switches: 1,
            ..a
        };
        let c = ThreadCounters {
            create_time: 1,
            kernel_time: 5,
            context_switches: 3,
            ..a
        };
        let first = ProcessCounters {
            page_faults: u32::MAX,
            ..Default::default()
        };
        let last = ProcessCounters {
            page_faults: 2,
            kernel_time: 15,
            write_bytes: 2048,
            write_operations: 2,
            ..Default::default()
        };
        let mut r = Recording::default();
        r.update(&first, &last, &[a], &[b], 1.);
        r.update(&first, &last, &[b], &[c], 2.);
        let r = r.finish();
        assert_eq!(r.switches, 5);
        assert_eq!(r.threads, [(2, 10), (2, 5)]);
        assert_eq!(
            (r.kernel, r.faults, r.writes, r.write_bytes),
            (15, 3, 2, 2048)
        );
    }

    #[test]
    fn stack_evidence_beats_generic_io() {
        assert_eq!(
            Activity::classify(&["NtWriteFile".into(), "Npfs.SYS".into()]),
            Activity::Pipe
        );
        assert_eq!(
            Activity::classify(&["ntoskrnl.exe".into()]),
            Activity::Other
        );
        assert_eq!(
            Activity::classify(&["MmAccessFault".into()]),
            Activity::Memory
        );
    }
}
