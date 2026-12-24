//! A column keeps the page and figure index that produce it. CPU, disk,
//! network and accelerators share row indices. Memory scans and accumulated
//! power have their own process lists, so join those by stable identity.
use super::*;
use table::Figure;

#[derive(Clone, Copy)]
pub(super) struct Field {
    pub page: Page,
    pub spec: ColumnSpec,
    index: usize,
}

#[derive(Default)]
pub(super) struct Plan {
    fields: Vec<Field>,
    pub anchor: Option<Page>,
    pub sort_page: Option<Page>,
    bar: Option<Page>,
    memory: Option<Join>,
    energy: Option<Join>,
}

struct Join {
    apps: Vec<Option<usize>>,
    processes: Vec<Option<usize>>,
    filtered: Vec<TableRow>,
}

impl Join {
    fn between(base: &dyn TableSource, other: &dyn TableSource) -> Self {
        let mut keys = HashMap::new();
        let mut ids = HashMap::new();
        for i in 0..other.app_count() {
            let app = other.app(i);
            keys.insert(app.key, i);
            for &p in app.processes {
                ids.insert(other.process(p).id(), (i, p));
            }
        }
        let mut processes = Vec::new();
        let mut apps = Vec::with_capacity(base.app_count());
        for i in 0..base.app_count() {
            let app = base.app(i);
            let mapped = keys.get(app.key).copied();
            apps.push(mapped);
            for &p in app.processes {
                if processes.len() <= p {
                    processes.resize(p + 1, None);
                }
                processes[p] = ids
                    .get(&base.process(p).id())
                    .filter(|(a, _)| Some(*a) == mapped)
                    .map(|(_, p)| *p);
            }
        }
        Self {
            apps,
            processes,
            filtered: Vec::new(),
        }
    }

    fn row(&self, row: TableRow) -> Option<TableRow> {
        Some(match row {
            TableRow::App(a) => TableRow::App((*self.apps.get(a)?)?),
            TableRow::Process { app, process } => TableRow::Process {
                app: (*self.apps.get(app)?)?,
                process: (*self.processes.get(process)?)?,
            },
            TableRow::Totals => TableRow::Totals,
            TableRow::Ancestor(_) | TableRow::Exited { .. } => return None,
        })
    }
}

// The selected sort supplies the comparator, never a different list of rows.
struct Joined<'a> {
    base: &'a dyn TableSource,
    source: &'a dyn TableSource,
    join: Option<&'a Join>,
    change: &'a RamChange,
}

impl Joined<'_> {
    fn compare(&self, a: usize, b: usize, column: Column, app: bool) -> Ordering {
        let index = |i| match self.join {
            Some(j) if app => j.apps.get(i).copied().flatten(),
            Some(j) => j.processes.get(i).copied().flatten(),
            None => Some(i),
        };
        match (index(a), index(b)) {
            (Some(a), Some(b)) if column == Column::RamChange => {
                let rates = if app {
                    &self.change.apps
                } else {
                    &self.change.processes
                };
                rates.get(a).cmp(&rates.get(b))
            }
            (Some(a), Some(b)) if app => self.source.compare_apps(a, b, column),
            (Some(a), Some(b)) => self.source.compare_processes(a, b, column),
            (a, b) => a.cmp(&b),
        }
    }
}
impl TableSource for Joined<'_> {
    fn app_count(&self) -> usize {
        self.base.app_count()
    }
    fn app(&self, i: usize) -> AppIdentity<'_> {
        self.base.app(i)
    }
    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        self.base.process(i)
    }
    fn compare_apps(&self, a: usize, b: usize, c: Column) -> Ordering {
        self.compare(a, b, c, true)
    }
    fn compare_processes(&self, a: usize, b: usize, c: Column) -> Ordering {
        self.compare(a, b, c, false)
    }
}

impl Plan {
    fn join(&self, page: Page) -> Option<&Join> {
        match page {
            Page::Memory => self.memory.as_ref(),
            Page::Power => self.energy.as_ref(),
            _ => None,
        }
    }
    fn map(&self, page: Page, row: TableRow) -> Option<TableRow> {
        match self.join(page) {
            Some(j) => j.row(row),
            None => Some(row),
        }
    }
    pub fn uses(&self, page: Page) -> bool {
        self.fields.iter().any(|f| f.page == page) || self.bar == Some(page)
    }
    pub fn filter(&mut self, rows: &[TableRow]) {
        for join in [&mut self.memory, &mut self.energy].into_iter().flatten() {
            join.filtered = rows.iter().filter_map(|&r| join.row(r)).collect();
        }
    }
}

#[derive(Default)]
pub(super) struct RamChange {
    taken: Option<std::time::Instant>,
    apps: Vec<Option<i64>>,
    processes: Vec<Option<i64>>,
}

fn rate(now: u64, before: u64, seconds: f64) -> Option<i64> {
    (seconds > 0.).then(|| ((now as f64 - before as f64) / seconds).round() as i64)
}
impl RamChange {
    pub fn sample(
        &mut self,
        taken: std::time::Instant,
        old: Option<&MemoryData>,
        new: &Attribution,
    ) {
        let last = self.taken.replace(taken);
        self.apps.clear();
        self.processes.clear();
        let Some((old, last)) = old.zip(last) else {
            return;
        };
        let dt = taken.saturating_duration_since(last).as_secs_f64();
        self.apps.extend(new.apps.iter().map(|a| {
            let before = old.app(&a.key)?;
            if a.inaccessible_processes > 0 || before.inaccessible_processes > 0 {
                return None;
            }
            rate(
                a.total(SharedMode::Fair),
                before.total(SharedMode::Fair),
                dt,
            )
        }));
        self.processes.extend(new.processes.iter().map(|p| {
            let before = old.process(ProcessIdentity::from(p).id())?;
            if !p.accessible || !before.accessible {
                return None;
            }
            rate(
                p.usage.total(SharedMode::Fair),
                before.usage.total(SharedMode::Fair),
                dt,
            )
        }));
    }
    fn value(&self, row: TableRow) -> Option<i64> {
        match row {
            TableRow::App(i) => *self.apps.get(i)?,
            TableRow::Process { process, .. } => *self.processes.get(process)?,
            _ => None,
        }
    }
    fn cell(&self, row: TableRow, filtered: &[TableRow], flat: bool) -> Figure {
        let value = if row == TableRow::Totals {
            filtered
                .iter()
                .filter(|r| {
                    matches!(r, TableRow::App(_)) && !flat
                        || matches!(r, TableRow::Process { .. }) && flat
                })
                .filter_map(|&r| self.value(r))
                .reduce(i64::saturating_add)
        } else {
            self.value(row)
        };
        cell(value.map_or_else(
            || "–".to_string(),
            |v| format!("{:+.2}", v as f64 / 1_000_000.),
        ))
    }
}

impl ApplicationsView {
    pub(super) fn visibility(&self) -> &layout::Visibility {
        self.preferences.current().visibility(self.since_clear())
    }

    pub(super) fn anchor(&self) -> Page {
        self.plan.anchor.unwrap_or(self.page)
    }
    pub(super) fn filtered_for(&self, page: Page) -> &[TableRow] {
        self.plan
            .join(page)
            .map_or_else(|| self.filtered_rows(), |j| j.filtered.as_slice())
    }
    pub(super) fn table_rows(&self, source: &impl TableSource) -> Rows {
        let join = self.plan.sort_page.and_then(|p| self.plan.join(p));
        let list = join.and_then(|_| self.cpu_source());
        let base = if join.is_some() {
            list.as_deref().unwrap_or(source)
        } else {
            source
        };
        self.ordered_rows(&Joined {
            base,
            source,
            join,
            change: &self.ram_change,
        })
    }
    pub(super) fn cpu_source(&self) -> Option<Box<dyn TableSource + '_>> {
        if self.since_clear() {
            Some(Box::new(period::Source {
                period: &self.period_data.as_ref()?.cpu,
            }))
        } else {
            Some(Box::new(cpu::Source {
                cpu: self.cpu.as_ref()?,
            }))
        }
    }
    fn page_rows(&self, page: Page) -> Option<Rows> {
        match (page, self.since_clear()) {
            (Page::Summary, false) => summary::rows(self),
            (Page::Summary, true) => summary_period::rows(self),
            (Page::Cpu, false) => cpu::rows(self),
            (Page::Cpu, true) => period::rows(self),
            (Page::Memory, false) => memory::rows(self),
            (Page::Memory, true) => memory::period::rows(self),
            (Page::Network, false) => network::rows(self),
            (Page::Network, true) => network_period::rows(self),
            (Page::Disk, false) => disk::rows(self),
            (Page::Disk, true) => disk_period::rows(self),
            (Page::Gpu, false) => gpu::rows(self),
            (Page::Gpu, true) => gpu_period::rows(self),
            (Page::Npu, false) => npu::rows(self),
            (Page::Npu, true) => npu_period::rows(self),
            (Page::Power, _) => energy::rows(self),
        }
    }
    pub(super) fn display_rows(&mut self) -> Option<Rows> {
        let anchor = self.anchor();
        if anchor == Page::Cpu
            && (self.plan.uses(Page::Memory) || self.since_clear() && self.plan.uses(Page::Power))
        {
            let (memory, energy) = {
                let base = self.cpu_source()?;
                let memory = if self.plan.uses(Page::Memory) {
                    self.memory.as_ref().map(|m| {
                        Join::between(
                            &*base,
                            &memory::Source {
                                a: &m.attribution,
                                mode: self.mode,
                            },
                        )
                    })
                } else {
                    None
                };
                let energy = if self.since_clear() && self.plan.uses(Page::Power) {
                    self.power_period
                        .as_ref()
                        .map(|p| Join::between(&*base, &cpu::Source { cpu: &p.cpu }))
                } else {
                    None
                };
                (memory, energy)
            };
            self.plan.memory = memory;
            self.plan.energy = energy;
        }
        let source = self
            .plan
            .fields
            .iter()
            .find(|f| f.spec.column == self.active_sort.column)
            .map_or(anchor, |f| f.page);
        self.plan.sort_page = Some(source);
        if let Some(rows) = self.page_rows(source) {
            return Some(rows);
        }
        if source == anchor {
            return None;
        }
        self.plan.sort_page = Some(anchor);
        self.active_sort = Sort {
            column: Column::Name,
            descending: false,
        };
        self.page_rows(anchor)
    }
    fn page_row(
        &self,
        page: Page,
        i: usize,
        row: TableRow,
        cx: &mut Context<Self>,
    ) -> Option<RowCells> {
        let row = self.plan.map(page, row)?;
        match (page, self.since_clear()) {
            (Page::Summary, false) => summary::row(self, i, row, cx),
            (Page::Summary, true) => summary_period::row(self, i, row, cx),
            (Page::Cpu, false) => cpu::row(self, i, row, cx),
            (Page::Cpu, true) => period::row(self, i, row, cx),
            (Page::Memory, false) => memory::row(self, i, row, cx),
            (Page::Memory, true) => memory::period::row(self, i, row, cx),
            (Page::Network, false) => network::row(self, i, row, cx),
            (Page::Network, true) => network_period::row(self, i, row, cx),
            (Page::Disk, false) => disk::row(self, i, row, cx),
            (Page::Disk, true) => disk_period::row(self, i, row, cx),
            (Page::Gpu, false) => gpu::row(self, i, row, cx),
            (Page::Gpu, true) => gpu_period::row(self, i, row, cx),
            (Page::Npu, false) => npu::row(self, i, row, cx),
            (Page::Npu, true) => npu_period::row(self, i, row, cx),
            (Page::Power, _) => energy::row(self, i, row, cx),
        }
    }
    pub(super) fn table_row(
        &self,
        i: usize,
        row: TableRow,
        cx: &mut Context<Self>,
    ) -> Option<RowCells> {
        let base = self.anchor();
        let mut cells = self.page_row(base, i, row, cx)?;
        if self
            .plan
            .fields
            .iter()
            .enumerate()
            .all(|(i, f)| f.page == base && f.index == i && f.spec.column != Column::RamChange)
            && cells.figures.len() == self.plan.fields.len() + usize::from(self.plan.bar.is_some())
        {
            return Some(cells);
        }
        let mut figures: [Option<Vec<Figure>>; Page::ALL.len()] = Default::default();
        figures[base as usize] = Some(std::mem::take(&mut cells.figures));
        let mut get = |page: Page| {
            figures[page as usize].get_or_insert_with(|| {
                self.page_row(page, i, row, cx)
                    .map(|r| r.figures)
                    .unwrap_or_default()
            });
        };
        for f in &self.plan.fields {
            get(f.page)
        }
        if let Some(page) = self.plan.bar {
            get(page)
        }
        for field in &self.plan.fields {
            let figure = if field.spec.column == Column::RamChange {
                self.plan.map(Page::Memory, row).map(|r| {
                    self.ram_change
                        .cell(r, self.filtered_for(Page::Memory), self.processes)
                })
            } else {
                figures[field.page as usize]
                    .as_ref()
                    .and_then(|v| v.get(field.index))
                    .cloned()
            };
            cells.figures.push(figure.unwrap_or_else(|| cell("–")));
        }
        if let Some(page) = self.plan.bar {
            cells.figures.push(
                figures[page as usize]
                    .as_ref()
                    .and_then(|v| v.last())
                    .filter(|f| matches!(f, Figure::Bar(..)))
                    .cloned()
                    .unwrap_or(Figure::Empty),
            );
        }
        Some(cells)
    }

    // The picker includes eligible metrics even before their first reading.
    pub(super) fn specs(&self, page: Page, preview: bool) -> (Vec<ColumnSpec>, bool) {
        let since = self.since_clear();
        let traffic = if preview {
            self.elevated
        } else {
            self.traffic()
        };
        let disk = if preview {
            self.elevated
        } else if since {
            self.period_data.as_ref().is_some_and(|p| p.disk.is_some())
        } else {
            self.disk.is_some()
        };
        match (page, since) {
            (Page::Summary, false) => (
                summary::columns(
                    self.values,
                    traffic,
                    disk,
                    self.gpu.is_some(),
                    self.npu.is_some(),
                    self.elevated,
                ),
                false,
            ),
            (Page::Summary, true) => (summary_period::columns(self), false),
            (Page::Cpu, false) => (cpu::columns(), true),
            (Page::Cpu, true) => (period::columns(), true),
            (Page::Memory, _) => {
                let mut specs =
                    memory::columns(self.mode, self.device_memory, self.show_cache_misses, since);
                if !since {
                    specs.push(
                        col(Column::RamChange, tr::ram_change(), 150.).tip(tr::ram_change_tip()),
                    )
                }
                (specs, true)
            }
            (Page::Network, false) => (network::columns(traffic), traffic),
            (Page::Network, true) => (network_period::columns(), true),
            (Page::Disk, false) => (disk::columns(disk), true),
            (Page::Disk, true) => (disk_period::columns(disk), true),
            (Page::Gpu, false) => (
                gpu::columns(
                    self.discrete_gpu,
                    if preview {
                        self.elevated
                    } else {
                        self.gpu_memory.is_some()
                    },
                ),
                true,
            ),
            (Page::Gpu, true) => (gpu_period::columns(), true),
            (Page::Npu, false) => (npu::columns(), false),
            (Page::Npu, true) => (npu_period::columns(), false),
            (Page::Power, _) => (energy::columns(self.present.npu, since), true),
        }
    }

    pub(super) fn allowed(&self, p: Page) -> bool {
        match p {
            Page::Gpu => self.present.gpu,
            Page::Npu => self.present.npu,
            Page::Power => self.elevated,
            Page::Network if self.since_clear() => self.elevated,
            _ => true,
        }
    }

    fn optional_column(c: Column) -> bool {
        matches!(
            c,
            Column::RamChange | Column::HardFaults | Column::MemoryTraffic
        )
    }

    pub(super) fn default_column(&self, c: Column) -> bool {
        let Some(base) = self.preferences.current().base else {
            return false;
        };
        if Self::optional_column(c) {
            return false;
        }
        if base == Page::Summary {
            return matches!(
                c,
                Column::Freed
                    | Column::Cpu
                    | Column::Network
                    | Column::Disk
                    | Column::Gpu
                    | Column::Npu
            ) || (c == Column::FileIo && !self.elevated)
                || (c == Column::Power && !self.since_clear());
        }
        self.specs(base, true).0.iter().any(|s| s.column == c)
    }

    pub(super) fn make_plan(&self) -> (Plan, Vec<ColumnSpec>, bool) {
        let visibility = self.visibility();
        let base = self.preferences.current().base;
        let mut plan = Plan::default();
        let mut columns = vec![if self.processes {
            col(Column::Pid, "PID", COL_PID)
        } else {
            col(Column::Processes, tr::proc(), COL_PROCESSES)
        }];
        for page in base.into_iter().chain(
            Page::ALL
                .into_iter()
                .filter(|&p| p != Page::Summary && Some(p) != base),
        ) {
            if !self.allowed(page) {
                continue;
            }
            let native = Some(page) == base;
            let (specs, bar) = self.specs(page, false);
            if native && bar && visibility.visible("Bar", true) {
                plan.bar = Some(page)
            }
            for (index, mut spec) in specs.into_iter().skip(1).enumerate() {
                let c = spec.column;
                if !visibility.visible(c.key(), native && !Self::optional_column(c))
                    || columns.iter().any(|s| s.column == c)
                {
                    continue;
                }
                if !native {
                    spec.label = match c {
                        Column::Network => tr::network(),
                        Column::Gpu if self.since_clear() => tr::avg_gpu(),
                        Column::Npu if self.since_clear() => tr::avg_npu(),
                        Column::Total => tr::ram_used(),
                        Column::GpuMemory => tr::gpu_memory(),
                        Column::PowerCpu if self.since_clear() => "CPU · Wh",
                        Column::PowerGpu if self.since_clear() => "GPU · Wh",
                        Column::PowerNpu if self.since_clear() => "NPU · Wh",
                        Column::PowerCpu => "CPU · W",
                        Column::PowerGpu => "GPU · W",
                        Column::PowerNpu => "NPU · W",
                        _ => spec.label,
                    };
                }
                plan.fields.push(Field { page, index, spec });
                columns.push(spec);
            }
        }
        let bar = plan.bar.is_some();
        if base.is_none()
            || !self.allowed(self.page)
            || plan.fields.iter().any(|f| f.page != self.page)
        {
            plan.anchor = Some(Page::Cpu);
        }
        (plan, columns, bar)
    }

    pub(super) fn required_parts(&self) -> Parts {
        if self.shown.is_none() {
            return Parts::default();
        }
        let base = self.preferences.current().base.filter(|p| self.allowed(*p));
        let mut parts = needs(
            base.or(Some(Page::Cpu)),
            self.period,
            self.elevated,
            self.present,
        );
        let extras: Vec<_> = self.visibility().extra().collect();
        if !extras.is_empty() {
            for page in Page::ALL.into_iter().skip(1).filter(|&p| self.allowed(p)) {
                if self
                    .specs(page, true)
                    .0
                    .into_iter()
                    .skip(1)
                    .any(|s| extras.contains(&s.column))
                {
                    let more = needs(Some(page), self.period, self.elevated, self.present);
                    parts.memory |= more.memory;
                    parts.network |= more.network;
                    parts.disk |= more.disk;
                    parts.gpu |= more.gpu;
                    parts.gpu_memory |= more.gpu_memory;
                    parts.npu |= more.npu;
                    parts.energy |= more.energy;
                    parts.power_period |= more.power_period;
                    parts.cpu |= !self.since_clear();
                    parts.period |= self.since_clear();
                }
            }
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn scan() -> Attribution {
        let processes = [(1, 10), (2, 20), (3, 30)]
            .into_iter()
            .map(|(pid, create_time)| ProcessAttribution {
                pid,
                create_time,
                accessible: true,
                ..Default::default()
            })
            .collect();
        let apps = [("a", vec![0, 1]), ("b", vec![2])]
            .into_iter()
            .map(|(key, processes)| AppAttribution {
                key: key.into(),
                processes,
                ..Default::default()
            })
            .collect();
        Attribution {
            apps,
            processes,
            ..Default::default()
        }
    }

    #[test]
    fn joining_columns_maps_sort_rows_and_totals_by_instance() {
        let base = scan();
        let mut other = scan();
        other.apps.swap(0, 1);
        other.apps[0].private_commit = 20;
        other.apps[1].private_commit = 10;
        other.processes.swap(0, 1);
        other.processes[1].private_commit = 99;
        other.processes[2].create_time += 1;
        let base = memory::Source {
            a: &base,
            mode: SharedMode::Fair,
        };
        let source = memory::Source {
            a: &other,
            mode: SharedMode::Fair,
        };
        let map = Join::between(&base, &source);
        let row = |app, process| TableRow::Process { app, process };
        assert_eq!(map.row(row(0, 0)), Some(row(1, 1)));
        assert_eq!(map.row(row(1, 2)), None);
        assert_eq!(map.row(TableRow::Exited { app: 1 }), None);
        let joined = Joined {
            base: &base,
            source: &source,
            join: Some(&map),
            change: &RamChange::default(),
        };
        assert_eq!(joined.compare_apps(0, 1, Column::Commit), Ordering::Less);
        assert_eq!(
            joined.compare_processes(0, 1, Column::Commit),
            Ordering::Greater
        );
        assert_eq!(joined.process(0).pid, 1);
        let mut plan = Plan {
            memory: Some(map),
            ..Default::default()
        };
        plan.filter(&[TableRow::App(0), row(0, 0), row(1, 2)]);
        assert_eq!(plan.memory.unwrap().filtered, [TableRow::App(1), row(1, 1)]);
    }

    #[test]
    fn ram_change_needs_two_accessible_readings_of_the_same_instance() {
        let mut a = scan();
        a.processes[0].usage.private_unclassified = 4_000_000;
        let mut change = RamChange::default();
        let now = Instant::now();
        change.sample(now, None, &a);
        assert!(change.apps.is_empty());
        let before = MemoryData::new(Arc::new(a));
        let mut after = scan();
        after.processes[1].create_time += 1;
        after.processes[2].accessible = false;
        after.apps[0].usage.private_unclassified = 6_000_000;
        change.sample(now + Duration::from_secs(2), Some(&before), &after);
        assert_eq!(change.processes, [Some(-2_000_000), None, None]);
        assert_eq!(change.apps[0], Some(3_000_000));
        assert_eq!(rate(1, 2, 0.), None);
    }
}
