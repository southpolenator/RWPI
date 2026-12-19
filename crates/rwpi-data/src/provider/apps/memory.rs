//! High-water marks from the working-set scans already made for Memory and
//! Summary. Keep the composition of each peak total, not every scan.

use std::collections::HashMap;
use std::time::Duration;

use crate::collectors::power::filetime_now;
use crate::collectors::privileged::CacheCounts;
use crate::model::attribution::{Attribution, MemoryUse, Shared, SharedMode};
use crate::model::process_map::ProcessId;

#[derive(Clone, Default)]
pub struct MemoryPeaks {
    pub freed: u64,
    pub freed_uncertainty: u64,
    pub private: u64,
    pub shared: Option<Shared>,
    pub shared_uncertainty: u64,
    pub commit: u64,
    pub device: u64,
    pub misses: Option<u64>,
    /// An incomplete scan could have missed a higher value.
    pub limited: bool,
    fair: MemoryUse,
    full: MemoryUse,
}

impl MemoryPeaks {
    pub fn usage(&self, mode: SharedMode) -> &MemoryUse {
        match mode {
            SharedMode::Fair => &self.fair,
            SharedMode::Full => &self.full,
        }
    }

    fn observe(
        &mut self,
        usage: &MemoryUse,
        freed: u64,
        commit: u64,
        readable: bool,
        limited: bool,
    ) {
        self.limited |= limited;
        if freed >= self.freed {
            self.freed = freed;
            self.freed_uncertainty = usage.sharing_uncertainty();
        }
        self.private = self.private.max(usage.private_total());
        self.commit = self.commit.max(commit);
        self.device = self.device.max(usage.device);
        if readable {
            let shared = self.shared.get_or_insert_default();
            if usage.shared_total(SharedMode::Fair) >= shared.fair {
                shared.fair = usage.shared_total(SharedMode::Fair);
                self.shared_uncertainty = usage.fair_share_uncertainty();
            }
            shared.full = shared.full.max(usage.shared_total(SharedMode::Full));
        }
        for (mode, peak) in [
            (SharedMode::Fair, &mut self.fair),
            (SharedMode::Full, &mut self.full),
        ] {
            if usage.total(mode) >= peak.total(mode) {
                *peak = *usage;
            }
        }
    }

    fn add_misses(&mut self, count: u64) {
        self.misses = Some(self.misses.unwrap_or_default().saturating_add(count));
    }
}

#[derive(Clone)]
pub struct MemoryPeriod {
    pub since: u64,
    pub elapsed: Duration,
    pub covered: Duration,
    pub apps: HashMap<String, MemoryPeaks>,
    pub processes: HashMap<ProcessId, MemoryPeaks>,
    /// Simultaneous totals. Full charging differs between the two lists.
    pub grouped: MemoryPeaks,
    pub flat: MemoryPeaks,
}

impl MemoryPeriod {
    pub(super) fn new() -> Self {
        Self {
            since: filetime_now(),
            elapsed: Duration::ZERO,
            covered: Duration::ZERO,
            apps: HashMap::new(),
            processes: HashMap::new(),
            grouped: MemoryPeaks::default(),
            flat: MemoryPeaks::default(),
        }
    }

    pub(super) fn record(
        &mut self,
        scan: &mut Attribution,
        misses: Option<(CacheCounts, Duration)>,
    ) {
        self.elapsed = Duration::from_nanos(
            filetime_now()
                .saturating_sub(self.since)
                .saturating_mul(100),
        );
        if let Some((_, span)) = &misses {
            self.covered += *span;
        }
        let mut previous = std::mem::take(&mut self.processes);
        self.processes.reserve(scan.processes.len());
        let mut grouped = MemoryUse::default();
        let mut flat = MemoryUse::default();
        let mut commit = 0;
        for app in &scan.apps {
            let peaks = self.apps.entry(app.key.clone()).or_default();
            peaks.observe(
                &app.usage,
                app.freed_if_closed(),
                app.private_commit,
                app.inaccessible_processes < app.processes.len(),
                app.inaccessible_processes > 0,
            );
            grouped.add(&app.usage);
            commit += app.private_commit;
            for &i in &app.processes {
                let p = &mut scan.processes[i];
                let id = ProcessId {
                    pid: p.pid,
                    create_time: p.create_time,
                };
                let mut process = previous.remove(&id).unwrap_or_default();
                process.observe(
                    &p.usage,
                    p.freed_if_ended(),
                    p.private_commit,
                    p.accessible,
                    !p.accessible,
                );
                flat.add(&p.usage);
                if let Some((counts, span)) = &misses {
                    // Delayed events can cross Clear, just as they can cross PID reuse.
                    let start = p.create_time.max(self.since);
                    p.cache_misses_per_sec = counts.rate(p.pid, start, *span);
                    if let Some(count) = counts.count(p.pid, start) {
                        process.add_misses(count);
                        peaks.add_misses(count);
                    }
                }
                self.processes.insert(id, process);
            }
        }
        let readable = scan.inaccessible_processes < scan.processes.len();
        let limited = scan.inaccessible_processes != 0;
        self.grouped.observe(&grouped, 0, commit, readable, limited);
        self.flat.observe(&flat, 0, commit, readable, limited);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::attribution::{AppAttribution, ProcessAttribution};

    fn usage(private: u64, fair: u64, full: u64) -> MemoryUse {
        MemoryUse {
            private_unclassified: private,
            shared_with_other_apps: Shared { fair, full },
            ..Default::default()
        }
    }

    #[test]
    fn independent_maxima_keep_the_composition_of_the_actual_peak() {
        let mut peaks = MemoryPeaks::default();
        let high_private = usage(100, 10, 20);
        let high_full = MemoryUse {
            device: 40,
            ..usage(20, 50, 200)
        };
        peaks.observe(&high_private, 110, 120, true, false);
        peaks.observe(&high_full, 20, 240, true, false);
        peaks.observe(&usage(1, 1, 1), 1, 1, true, false);
        assert_eq!(peaks.freed, 110);
        assert_eq!(peaks.private, 100);
        assert_eq!(peaks.commit, 240);
        assert_eq!(peaks.device, 40);
        assert_eq!(
            peaks.shared,
            Some(Shared {
                fair: 50,
                full: 200
            })
        );
        assert_eq!(peaks.usage(SharedMode::Fair), &high_private);
        assert_eq!(peaks.usage(SharedMode::Full), &high_full);
        assert_eq!(peaks.usage(SharedMode::Fair).total(SharedMode::Fair), 110);
        assert_eq!(peaks.usage(SharedMode::Full).total(SharedMode::Full), 220);
    }

    fn scan(a: u64, b: u64, created: u64) -> Attribution {
        let mut scan = Attribution::default();
        for (pid, private) in [(1, a), (2, b)] {
            let usage = usage(private, 0, 0);
            scan.apps.push(AppAttribution {
                key: pid.to_string(),
                processes: vec![scan.processes.len()],
                usage,
                ..Default::default()
            });
            scan.processes.push(ProcessAttribution {
                pid,
                create_time: created,
                accessible: true,
                usage,
                ..Default::default()
            });
        }
        scan
    }

    #[test]
    fn period_counts_raw_events_and_simultaneous_totals_and_rejects_reused_pids() {
        let mut period = MemoryPeriod::new();
        period.since = 10;
        let observe = |period: &mut MemoryPeriod, mut scan: Attribution, stamp, n| {
            let mut batch = CacheCounts::default();
            batch.record(1, stamp, n);
            period.record(&mut scan, Some((batch, Duration::from_secs(3))));
            scan.processes[0].cache_misses_per_sec
        };
        assert_eq!(observe(&mut period, scan(100, 20, 1), 12, 4), Some(1));
        assert_eq!(observe(&mut period, scan(10, 90, 1), 15, 0), Some(0));
        assert_eq!(period.apps["1"].misses, Some(4));
        assert_eq!(period.apps["2"].misses, None);
        assert_eq!(period.grouped.private, 120);
        assert_eq!(period.flat.private, 120);
        assert_eq!(period.covered, Duration::from_secs(6));
        assert_eq!(observe(&mut period, scan(5, 5, 20), 19, 99), None);
        assert_eq!(observe(&mut period, scan(2, 1, 20), 25, 3), Some(1));
        assert_eq!(period.apps["1"].misses, Some(7));
        let new = &period.processes[&ProcessId {
            pid: 1,
            create_time: 20,
        }];
        assert_eq!(new.misses, Some(3));
        assert_eq!(new.private, 5);
        assert_eq!(period.processes.len(), 2);
        period = MemoryPeriod::new();
        period.since = 30;
        assert_eq!(observe(&mut period, scan(2, 1, 20), 28, 500), None);
        assert_eq!(period.apps["1"].misses, None);
        assert_eq!(period.grouped.private, 3);
    }

    #[test]
    fn group_peaks_use_the_group_scan_even_after_a_process_exits() {
        let mut period = MemoryPeriod::new();
        let mut first = scan(4, 6, 1);
        first.apps.truncate(1);
        first.apps[0].processes.push(1);
        first.apps[0].usage = usage(10, 8, 8);
        for p in &mut first.processes {
            p.usage.shared_with_other_apps = Shared { fair: 4, full: 8 };
        }
        let mut counts = CacheCounts::default();
        counts.record(2, period.since, 7);
        period.record(&mut first, Some((counts, Duration::from_secs(1))));
        first.apps[0].processes.pop();
        first.processes.pop();
        first.apps[0].usage = first.processes[0].usage;
        period.record(&mut first, None);
        assert_eq!(period.apps["1"].misses, Some(7));
        assert_eq!(period.apps["1"].shared.unwrap().full, 8);
        assert_eq!(period.grouped.shared.unwrap().full, 8);
        assert_eq!(period.flat.shared.unwrap().full, 16);
    }
}
