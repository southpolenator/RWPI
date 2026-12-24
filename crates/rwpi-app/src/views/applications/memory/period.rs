//! Memory since Clear uses the live scan for row identities and independent
//! maxima for the figures. The bar represents a single observed Total.

use super::*;
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::provider::apps::{MemoryPeaks, MemoryPeriod};

struct Source<'a> {
    scan: &'a Attribution,
    period: &'a MemoryPeriod,
    mode: SharedMode,
}

impl<'a> Source<'a> {
    fn of(view: &'a ApplicationsView) -> Option<Self> {
        Some(Self {
            scan: &view.memory.as_ref()?.attribution,
            period: view.memory_period.as_deref()?,
            mode: view.mode,
        })
    }

    fn app_peaks(&self, i: usize) -> &'a MemoryPeaks {
        &self.period.apps[&self.scan.apps[i].key]
    }

    fn process_peaks(&self, i: usize) -> &'a MemoryPeaks {
        &self.period.processes[&self.process(i).id()]
    }

    fn amount(&self, p: &MemoryPeaks, column: Column) -> Option<u64> {
        Some(match column {
            Column::Freed => p.freed,
            Column::Private => p.private,
            Column::Shared => p.shared?.get(self.mode),
            Column::Commit => p.commit,
            Column::DeviceMemory => p.device,
            Column::CacheMisses | Column::MemoryTraffic => return p.misses,
            _ => p.usage(self.mode).total(self.mode),
        })
    }

    fn totals(&self, rows: &[TableRow], flat: bool, filtered: bool) -> Totals<'a> {
        let mut count = 0;
        let mut processes = 0;
        let mut misses = None;
        let mut peaks = None;
        for row in rows {
            let p = match *row {
                TableRow::App(i) if !flat => {
                    processes += self.scan.apps[i].processes.len();
                    self.app_peaks(i)
                }
                TableRow::Process { process, .. } if flat => {
                    processes += 1;
                    self.process_peaks(process)
                }
                _ => continue,
            };
            count += 1;
            peaks = Some(p);
            if let Some(n) = p.misses {
                misses = Some(n.saturating_add(misses.unwrap_or_default()));
            }
        }
        // A filtered subset's simultaneous high-water mark cannot be
        // reconstructed by summing the separate peaks of its members.
        if count > 1 {
            peaks = (!filtered).then_some(if flat {
                &self.period.flat
            } else {
                &self.period.grouped
            });
        }
        Totals {
            count,
            processes,
            peaks,
            misses,
        }
    }
}

struct Totals<'a> {
    count: usize,
    processes: usize,
    peaks: Option<&'a MemoryPeaks>,
    misses: Option<u64>,
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.scan.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.scan.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.scan.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        if column == Column::Processes {
            return self
                .app(a)
                .processes
                .len()
                .cmp(&self.app(b).processes.len());
        }
        self.amount(self.app_peaks(a), column)
            .cmp(&self.amount(self.app_peaks(b), column))
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        self.amount(self.process_peaks(a), column)
            .cmp(&self.amount(self.process_peaks(b), column))
    }
}

pub(in crate::views::applications) fn rows(view: &ApplicationsView) -> Option<Rows> {
    Some(view.table_rows(&Source::of(view)?))
}

pub(super) fn status(period: &MemoryPeriod, cache: bool) -> Note {
    let since = rwpi_data::collectors::power::clock_time_of(period.since)
        .map_or_else(|| tr::the_start().to_string(), |at| at.to_string());
    let short = format!(
        "{} · {}",
        tr::peak(),
        tr::period_since(&since, format_period(period.elapsed))
    );
    let mut text = format!("{short} · {}", tr::memory_peaks());
    if cache {
        text.push_str(&format!(
            " {}{}.",
            tr::cache_total(),
            tr::coverage_suffix(format_period(period.covered))
        ));
    }
    Note::info(text, short)
}

fn amount(p: &MemoryPeaks, column: Column, mode: SharedMode, marks: Option<Noticeable>) -> String {
    let usage = p.usage(mode);
    let (bytes, error) = match column {
        Column::Freed => (p.freed, p.freed_uncertainty),
        Column::Shared => {
            let Some(shared) = p.shared else {
                return "–".into();
            };
            (shared.get(mode), p.shared_uncertainty)
        }
        Column::Total => (usage.total(mode), usage.fair_share_uncertainty()),
        Column::Private => return format_bytes(p.private),
        Column::DeviceMemory => return format_bytes(p.device),
        Column::Commit => return format_bytes(p.commit),
        _ => return "–".into(),
    };
    let estimated = (column == Column::Freed || mode == SharedMode::Fair)
        && marks.is_some_and(|m| m.uncertain(error, bytes));
    uncertain(at_least(bytes, p.limited), estimated)
}

pub(in crate::views::applications) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let source = Source::of(view)?;
    let (header, peaks, misses, single) = match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let filtered = view.list.filter.is_some() || !view.list.query.trim().is_empty();
            let t = source.totals(
                view.filtered_for(super::super::Page::Memory),
                view.processes,
                filtered,
            );
            (
                view.totals_header(t.count, t.processes),
                t.peaks,
                t.misses,
                t.count == 1,
            )
        }
        TableRow::App(app) => {
            let p = source.app_peaks(app);
            (
                view.app_row(i, source.app(app), cx),
                Some(p),
                p.misses,
                true,
            )
        }
        TableRow::Process { app, process } => {
            let p = source.process_peaks(process);
            (
                view.process_row(i, source.process(process), source.app(app)),
                Some(p),
                p.misses,
                true,
            )
        }
        TableRow::Exited { .. } => return None,
    };
    let process = matches!(row, TableRow::Process { .. }) || view.processes;
    let marks = if process {
        None
    } else {
        cx.global::<Settings>().uncertainty_marks
    };
    let value = |column| {
        cell(
            peaks
                .filter(|_| single || column != Column::Freed)
                .map_or_else(|| "–".into(), |p| amount(p, column, view.mode, marks)),
        )
    };
    let bar = peaks
        .map(|p| parts(p.usage(view.mode), view.mode, view.breakdown))
        .unwrap_or_default();
    Some(
        header
            .child(value(Column::Freed).font_weight(FontWeight::SEMIBOLD))
            .child(value(Column::Private))
            .child(value(Column::Shared))
            .child(value(Column::Total))
            .when(view.device_memory.is_some(), |r| {
                r.child(value(Column::DeviceMemory))
            })
            .child(value(Column::Commit))
            .when(view.show_cache_misses, |r| {
                cache_cells(r, misses, view.cache_line_size)
            })
            .child(bar_cell(bar, px(if process { 6. } else { 8. }))),
    )
}

pub(in crate::views::applications) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let source = Source::of(view)?;
    let app = view.memory.as_ref()?.app(key)?;
    let p = source.period.apps.get(key)?;
    let marks = cx.global::<Settings>().uncertainty_marks;
    let mode = view.mode;
    let usage = p.usage(mode);
    let total = usage.total(mode);
    let mut ids = app.processes.clone();
    ids.sort_by_key(|&i| std::cmp::Reverse(source.process_peaks(i).usage(mode).total(mode)));
    let rows = ids.iter().take(DETAIL_PROCESSES).map(|&i| {
        let peaks = source.process_peaks(i);
        small_row(
            process_label(&source.process(i)),
            [Column::Private, Column::Shared, Column::Total]
                .map(|col| amount(peaks, col, mode, None)),
        )
    });
    Some(
        crate::components::widgets::panel()
            .child(app_header(
                &app.name,
                app.kind,
                app.processes.len(),
                app.path.as_deref(),
                &app.services,
            ))
            .child(muted(tr::memory_peaks()))
            .child(
                big_numbers()
                    .child(big_number(
                        tr::freed_if_closed(),
                        amount(p, Column::Freed, mode, marks),
                    ))
                    .child(big_number(
                        tr::total(),
                        amount(p, Column::Total, mode, marks),
                    )),
            )
            .child(kv(tr::private(), format_bytes(p.private)))
            .child(kv(tr::shared(), amount(p, Column::Shared, mode, marks)))
            .when_some(view.device_memory, |d, label| {
                d.child(kv(label, format_bytes(p.device)))
            })
            .child(kv(tr::private_commit(), format_bytes(p.commit)))
            .when(view.cache_column_visible(), |d| {
                cache_details(d, view, p.misses)
            })
            .child(heading(tr::by_sharing()))
            .child(segments_detail(
                &segments(usage, mode, Breakdown::Sharing),
                total,
            ))
            .child(heading(tr::by_content()))
            .child(segments_detail(
                &segments(usage, mode, Breakdown::Content),
                total,
            ))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [tr::private(), tr::shared(), tr::total()],
            ))
            .children(rows)
            .when(ids.len() > DETAIL_PROCESSES, |d| {
                d.child(muted(tr::more_processes(ids.len() - DETAIL_PROCESSES)))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn peaks_sort_and_filtered_counts_ignore_expanded_children() {
        let mut scan = Attribution::default();
        let mut period = MemoryPeriod {
            since: 0,
            elapsed: Duration::ZERO,
            covered: Duration::ZERO,
            apps: Default::default(),
            processes: Default::default(),
            grouped: MemoryPeaks::default(),
            flat: MemoryPeaks::default(),
        };
        for (pid, freed, misses) in [(1, 50, Some(10)), (2, 100, Some(0))] {
            let p = ProcessAttribution {
                pid,
                ..Default::default()
            };
            let mut peaks = MemoryPeaks::default();
            peaks.freed = freed;
            peaks.misses = misses;
            period
                .processes
                .insert(ProcessIdentity::from(&p).id(), peaks.clone());
            period.apps.insert(pid.to_string(), peaks);
            scan.apps.push(AppAttribution {
                key: pid.to_string(),
                processes: vec![scan.processes.len()],
                ..Default::default()
            });
            scan.processes.push(p);
        }
        let source = Source {
            scan: &scan,
            period: &period,
            mode: SharedMode::Fair,
        };
        assert_eq!(source.compare_apps(0, 1, Column::Freed), Ordering::Less);
        assert_eq!(
            source.compare_processes(0, 1, Column::CacheMisses),
            Ordering::Greater
        );
        assert_eq!(
            source.compare_processes(0, 1, Column::MemoryTraffic),
            Ordering::Greater
        );
        let rows = [
            TableRow::App(0),
            TableRow::Process { app: 0, process: 0 },
            TableRow::App(1),
        ];
        let all = source.totals(&rows, false, false);
        assert_eq!((all.count, all.processes, all.misses), (2, 2, Some(10)));
        assert!(std::ptr::eq(all.peaks.unwrap(), &period.grouped));
        let subset = source.totals(&rows, false, true);
        assert!(subset.peaks.is_none());
        assert_eq!(subset.misses, Some(10));
        let single = source.totals(&rows[..2], false, true);
        assert_eq!(single.peaks.unwrap().freed, 50);
        assert_eq!(source.totals(&rows[2..], false, true).misses, Some(0));
    }
}
