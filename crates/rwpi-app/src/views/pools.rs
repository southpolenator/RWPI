//! RAM › Pools: the kernel's pools by tag, with each tag's owner as far as it
//! can be told (`model::kernel`), and, elevated, how much of each tag's large
//! paged allocations is in RAM and what the kernel's other pages are.

use crate::i18n as tr;
use std::cmp::Ordering;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Context, Div, Entity, Pixels, SharedString,
    Stateful, Window,
};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    table::TableState,
    Icon, Sizable as _,
};
use rwpi_data::model::kernel::{KernelMemory, Owner, PoolTag, USE_PAGED_POOL, USE_SYSTEM_PTE};
use rwpi_data::model::memory::{format_bytes, MemoryCounters};

use super::kernel_feed::KernelFeed;
use crate::{
    assets::{self, SEARCH_ICON},
    components::{
        choice,
        table::{self, ListColumn, ListTable},
        tooltip,
        widgets::Figure,
    },
    theme,
};

const MIN_WIDTH: f32 = 520.;
const MIN_HEIGHT: f32 = 320.;
const DESCRIPTION_MIN: f32 = 200.;

/// Which tags are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Show {
    #[default]
    All,
    /// Owned by a driver not Microsoft's, or by one company's drivers.
    ThirdParty,
    /// Not charged to a single driver: in several files or in none.
    Unclear,
}

/// A column of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Tag,
    Owner,
    Total,
    NonPaged,
    Paged,
    PagedInRam,
    Allocations,
    Description,
}

/// A tag with its owner.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    tag: PoolTag,
    name: String,
    owner: String,
    /// The owner's files, one per line, for its tooltip.
    owner_detail: String,
    /// Charged to a single driver.
    single: bool,
    /// Found in several drivers' files, all of one company's, or only as
    /// bytes in one driver's: a likely owner, not charged.
    company: bool,
    /// A Microsoft driver's, or of drivers that are all Microsoft's.
    microsoft: bool,
    description: Option<&'static str>,
    /// Large paged allocations' pages in RAM, and their size (elevated).
    paged_resident: Option<u64>,
    paged_big: Option<u64>,
}

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Tag => tr::tag(),
            Col::Owner => tr::owner(),
            Col::Total => tr::allocated(),
            Col::NonPaged => tr::non_paged(),
            Col::Paged => tr::paged(),
            Col::PagedInRam => tr::paged_in_ram(),
            Col::Allocations => tr::allocations(),
            Col::Description => tr::description(),
        }
    }

    fn tooltip(self) -> Option<&'static str> {
        Some(match self {
            Col::Owner => tr::tag_owner_tip(),
            Col::Total => tr::tag_total_tip(),
            Col::NonPaged => tr::tag_nonpaged_tip(),
            Col::Paged => tr::tag_paged_tip(),
            Col::PagedInRam => tr::tag_resident_tip(),
            Col::Allocations => tr::allocations_not_freed_yet(),
            Col::Description => tr::tag_description_tip(),
            Col::Tag => tr::pools_tip(),
        })
    }

    fn width(self) -> f32 {
        match self {
            Col::Tag => 138.,
            Col::Owner => 240.,
            Col::Description => DESCRIPTION_MIN,
            Col::PagedInRam => 120.,
            Col::Total | Col::NonPaged | Col::Paged | Col::Allocations => 100.,
        }
    }

    fn right(self) -> bool {
        matches!(
            self,
            Col::Total | Col::NonPaged | Col::Paged | Col::PagedInRam | Col::Allocations
        )
    }

    fn compare(self, a: &Row, b: &Row) -> Ordering {
        match self {
            Col::Tag => a.name.cmp(&b.name),
            Col::Owner => a.owner.to_lowercase().cmp(&b.owner.to_lowercase()),
            Col::Total => a.tag.total().cmp(&b.tag.total()),
            Col::NonPaged => a.tag.nonpaged.cmp(&b.tag.nonpaged),
            Col::Paged => a.tag.paged.cmp(&b.tag.paged),
            Col::PagedInRam => a.paged_resident.cmp(&b.paged_resident),
            Col::Allocations => a.tag.allocations().cmp(&b.tag.allocations()),
            Col::Description => match (a.description, b.description) {
                (Some(a), Some(b)) => a.cmp(b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
        }
    }

    fn text(self, r: &Row) -> String {
        let bytes = |b: u64| {
            if b == 0 {
                String::new()
            } else {
                format_bytes(b)
            }
        };
        match self {
            Col::Tag => r.name.clone(),
            Col::Owner => r.owner.clone(),
            Col::Total => bytes(r.tag.total()),
            Col::NonPaged => bytes(r.tag.nonpaged),
            Col::Paged => bytes(r.tag.paged),
            Col::PagedInRam => r.paged_resident.map(bytes).unwrap_or_default(),
            Col::Allocations => r.tag.allocations().to_string(),
            Col::Description => r.description.unwrap_or_default().to_string(),
        }
    }
}

/// Every tag of `memory` with its owner.
fn rows(memory: &KernelMemory) -> Vec<Row> {
    memory
        .tag_rows()
        .into_iter()
        .map(|r| {
            let (single, microsoft, detail) = match &r.owner {
                Owner::Driver(d) if r.in_code => {
                    (true, d.is_microsoft(), tr::tag_instruction(&d.path))
                }
                Owner::Driver(d) => (true, d.is_microsoft(), tr::the_kernels_object_type(&d.path)),
                Owner::Likely(d) => (false, d.is_microsoft(), tr::tag_bytes(&d.name)),
                Owner::Company { drivers, .. } => (
                    false,
                    false,
                    drivers
                        .iter()
                        .map(|d| d.name.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Owner::Several(drivers) => (
                    false,
                    drivers.iter().all(|d| d.is_microsoft()),
                    drivers
                        .iter()
                        .map(|d| d.name.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Owner::NotFound => (false, false, tr::tag_not_found().into()),
                Owner::Unknown => (false, false, tr::drivers_unreadable().into()),
            };
            Row {
                tag: *r.tag,
                name: r.tag.name(),
                owner: tr::owner_label(&r.owner),
                owner_detail: detail,
                single,
                company: matches!(r.owner, Owner::Company { .. } | Owner::Likely(_)),
                microsoft,
                description: r.description,
                paged_resident: r.big.map(|b| b.paged_resident),
                paged_big: r.big.map(|b| b.paged_allocated),
            }
        })
        .collect()
}

impl ListColumn for Col {
    type Row = Row;
    type Filter = Filter;

    fn matches(r: &Row, Filter { query, show }: &Filter) -> bool {
        let shown = match show {
            Show::All => true,
            Show::ThirdParty => !r.microsoft && (r.single || r.company),
            Show::Unclear => !r.single,
        };
        shown
            && (query.is_empty()
                || r.name.to_lowercase().contains(query)
                || r.owner.to_lowercase().contains(query)
                || r.description
                    .is_some_and(|d| d.to_lowercase().contains(query)))
    }

    fn label(self) -> &'static str {
        Col::label(self)
    }

    fn text(self, row: &Row) -> String {
        self.text(row)
    }

    fn icon(self) -> &'static str {
        match self {
            Col::Tag => assets::TAG_ICON,
            Col::Owner => assets::KIND_KERNEL_ICON,
            Col::Total => assets::LAYERS_ICON,
            Col::NonPaged => assets::NON_PAGED_ICON,
            Col::Paged => assets::PAGED_ICON,
            Col::PagedInRam => assets::RESIDENT_ICON,
            Col::Allocations => assets::ALLOCATIONS_ICON,
            Col::Description => assets::DESCRIPTION_ICON,
        }
    }

    fn width(self) -> f32 {
        Col::width(self)
    }

    fn right(self) -> bool {
        Col::right(self)
    }

    fn tooltip(self) -> Option<&'static str> {
        Col::tooltip(self)
    }

    fn compare(self, a: &Row, b: &Row) -> Ordering {
        Col::compare(self, a, b)
    }

    fn cell(
        self,
        r: &Row,
        filter: &Filter,
        id: usize,
        _: &Context<TableState<ListTable<Self>>>,
    ) -> AnyElement {
        let text = self.text(r);
        let cell = if matches!(self, Self::Tag | Self::Owner | Self::Description) {
            table::cell_content(table::highlight::text(text, &filter.query), self.right())
        } else {
            table::cell(text, self.right())
        }
        .id(("pool-cell", id))
        .when(
            matches!(self, Col::Allocations | Col::Description)
                || (self == Col::Owner && !r.single),
            |d| d.text_color(rgb(theme::text_muted())),
        )
        .when(self == Col::Tag, |d| d.font_family("Consolas"));
        match self {
            Col::Owner if !r.owner_detail.is_empty() => cell
                .tooltip(tooltip::text(r.owner_detail.clone()))
                .into_any_element(),
            Col::Paged => {
                let unknown = r.tag.paged.saturating_sub(r.paged_big.unwrap_or(0));
                if unknown > 0 && r.paged_big.is_some() {
                    cell.tooltip(tooltip::text(tr::tag_small_allocations(format_bytes(
                        unknown,
                    ))))
                    .into_any_element()
                } else {
                    cell.into_any_element()
                }
            }
            _ => cell.into_any_element(),
        }
    }
}

type PoolsTable = ListTable<Col>;

/// Most allocated first; the description takes the width the others leave.
fn new_table() -> PoolsTable {
    ListTable::new(
        (Col::Total, true),
        Some((Col::Description, DESCRIPTION_MIN)),
        tr::no_tag_matches_the_filters,
    )
}

/// The columns: `elevated`, the physical pages were read.
fn columns(elevated: bool) -> Vec<Col> {
    let mut columns = vec![Col::Tag, Col::Owner, Col::Total, Col::NonPaged, Col::Paged];
    if elevated {
        columns.push(Col::PagedInRam);
    }
    columns.extend([Col::Allocations, Col::Description]);
    columns
}

#[derive(Default)]
struct Filter {
    query: String,
    show: Show,
}

fn filter(query: &str, show: Show) -> Filter {
    Filter {
        query: query.trim().to_lowercase(),
        show,
    }
}

/// The listed tags' sums, against the System view's Kernel & drivers figures
/// (`ram`: a snapshot taken with the reading).
fn summary(
    table: &PoolsTable,
    memory: &KernelMemory,
    ram: Option<&MemoryCounters>,
) -> Vec<Figure<Col>> {
    let listed: Vec<&Row> = table.listed().collect();
    let sum = |f: fn(&Row) -> u64| listed.iter().map(|r| f(r)).sum::<u64>();
    let of = |bytes: Option<u64>, what: &str| bytes.map(|b| tr::of_what(what, format_bytes(b)));
    let all = table.all().len();
    let paged_in_ram = match &memory.pages {
        Some(_) => Figure::new(
            Col::PagedInRam,
            tr::paged_pool_in_ram(),
            format_bytes(sum(|r| r.paged_resident.unwrap_or(0))),
        )
        .tip(tr::tags_resident_tip()),
        None => {
            Figure::new(Col::PagedInRam, tr::paged_pool_in_ram(), "–").tip(tr::tags_system_tip(
                memory
                    .pages_missing
                    .as_deref()
                    .unwrap_or(tr::not_read_lower()),
            ))
        }
    };
    vec![
        Figure::new(Col::Tag, tr::tags(), listed.len().to_string())
            .of((listed.len() != all).then(|| tr::of_all(all))),
        Figure::new(
            Col::Total,
            tr::allocated(),
            format_bytes(sum(|r| r.tag.total())),
        ),
        Figure::new(
            Col::NonPaged,
            tr::non_paged_pool(),
            format_bytes(sum(|r| r.tag.nonpaged)),
        )
        .of(of(ram.map(|c| c.pool_nonpaged), ""))
        .tip(tr::tags_nonpaged_tip()),
        Figure::new(
            Col::Paged,
            tr::paged_pool(),
            format_bytes(sum(|r| r.tag.paged)),
        )
        .of(of(Some(memory.paged_total), tr::committed_suffix()))
        .tip(tr::tags_paged_tip()),
        paged_in_ram.of(of(ram.map(|c| c.pool_paged_resident), "")),
        Figure::new(
            Col::Allocations,
            tr::allocations(),
            sum(|r| r.tag.allocations()).to_string(),
        )
        .tip(tr::tags_allocations_tip()),
    ]
}

pub struct PoolsView {
    feed: KernelFeed,
    picker: table::Picker<Self>,
    table: Entity<TableState<PoolsTable>>,
    query_input: Entity<InputState>,
    query: String,
    show: Show,
    /// The table's width, as laid out: the description takes what the others
    /// leave.
    table_width: Pixels,
}

impl PoolsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = table::list(new_table(), window, cx);
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter()));
        cx.subscribe(&query_input, |view, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                view.query = input.read(cx).value().to_string();
                view.apply_filter(cx);
            }
        })
        .detach();
        let feed = KernelFeed::new(cx, |view: &mut Self, cx| view.update(cx));
        let mut view = Self {
            feed,
            picker: table::Picker::new(window, cx, |view| &mut view.picker),
            table,
            query_input,
            query: String::new(),
            show: Show::All,
            table_width: px(0.),
        };
        view.show_reading(cx);
        view
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.feed.set_active(active, cx);
        cx.notify();
    }

    fn update(&mut self, cx: &mut Context<Self>) {
        if self.feed.take(cx) {
            self.show_reading(cx);
        }
        cx.notify();
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.language_changed(window, cx);
        self.query_input.update(cx, |input, cx| {
            input.set_placeholder(tr::filter(), window, cx);
        });
        // Rebuild translated owner labels from the last sample.
        self.show_reading(cx);
        self.table.update(cx, |table, cx| table.refresh(cx));
        cx.notify();
    }

    fn show_reading(&mut self, cx: &mut Context<Self>) {
        let Some(memory) = self.feed.kernel() else {
            return;
        };
        let elevated = memory.pages.is_some();
        let all = Arc::new(rows(memory));
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().set_rows(all, columns(elevated)) {
                table.refresh(cx);
            }
            cx.notify();
        });
    }

    fn set_show(&mut self, show: Show, cx: &mut Context<Self>) {
        self.show = show;
        self.apply_filter(cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let keep = filter(&self.query, self.show);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_filter(keep);
            cx.notify();
        });
        cx.notify();
    }

    pub fn refresh_button(&self, cx: &mut Context<Self>) -> Div {
        self.feed
            .refresh_button("pools-refresh", cx, |view: &mut Self| &mut view.feed)
    }

    fn show_column(&mut self, col: Col, visible: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().show_column(col, visible) {
                table.refresh(cx);
            }
        });
        cx.notify();
    }

    fn footer(&self, memory: &KernelMemory) -> Stateful<Div> {
        let pages = match &memory.pages {
            Some(p) => {
                let big_alloc: u64 = p.big_pool.iter().map(|b| b.paged_allocated).sum();
                let big_ram: u64 = p.big_pool.iter().map(|b| b.paged_resident).sum();
                tr::paged_pool_breakdown(
                    format_bytes(p.active(USE_PAGED_POOL)),
                    format_bytes(big_ram),
                    format_bytes(big_alloc),
                )
            }
            None => tr::paged_per_tag(
                memory
                    .pages_missing
                    .as_deref()
                    .unwrap_or(tr::not_read_lower()),
            ),
        };
        let kernel = memory.pages.as_ref().map(|p| {
            let parts: Vec<String> = p
                .uses
                .iter()
                .filter(|u| u.active > 0 && ![0, 1, 2].contains(&u.page_use))
                .map(|u| {
                    let extra = if u.page_use == USE_SYSTEM_PTE {
                        tr::driver_images(format_bytes(p.images_resident()))
                    } else {
                        String::new()
                    };
                    format!("{} {}{extra}", tr::page_use(u), format_bytes(u.active))
                })
                .collect();
            tr::kernel_pages(p.took_ms, parts.join(", "))
        });
        let line = |id: &'static str, text: String| {
            div()
                .id(id)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(text)
        };
        let unreadable = memory.unreadable_names();
        let unreadable =
            (!unreadable.is_empty()).then(|| tr::unreadable_files(unreadable.join(", ")));
        div()
            .id("pools-footer")
            .flex_none()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(rgb(theme::border()))
            .flex()
            .flex_col()
            .gap_1()
            .text_xs()
            .text_color(rgb(theme::text_muted()))
            .child(line("pools-pages", pages))
            .when_some(kernel, |d, kernel| {
                d.child(
                    line("pools-kernel", kernel.clone())
                        .tooltip(tooltip::text(tr::kernel_summary(&kernel))),
                )
            })
            .when_some(unreadable, |d, text| {
                d.child(line("pools-unreadable", text.clone()).tooltip(tooltip::text(text)))
            })
    }
}

impl crate::views::MinSize for PoolsView {
    fn min_size(&self, _cx: &App) -> gpui::Size<gpui::Pixels> {
        gpui::size(px(MIN_WIDTH), px(MIN_HEIGHT))
    }
}

impl Render for PoolsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show = self.show;
        let width = self.table_width;
        let ram = self.feed.ram(cx);
        self.table.update(cx, |table, cx| {
            if let Some(memory) = self.feed.kernel() {
                let figures = summary(
                    table.delegate(),
                    memory,
                    ram.as_deref().map(|s| &s.counters),
                );
                table.delegate_mut().set_totals(figures);
            }
            if table.delegate_mut().set_width(width) {
                table.refresh(cx);
            }
        });
        let controls = div()
            .flex_none()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div().flex_1().min_w(px(120.)).max_w(px(260.)).child(
                    Input::new(&self.query_input)
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::empty()
                                .path(SEARCH_ICON)
                                .text_color(rgb(theme::text_muted())),
                        ),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(rgb(theme::text_muted()))
                    .child(tr::show())
                    .child(choice::buttons(
                        "pools-show",
                        [
                            (Show::All, tr::all()),
                            (Show::ThirdParty, tr::not_microsoft()),
                            (Show::Unclear, tr::owner_unclear()),
                        ],
                        show,
                        cx,
                        |view, show, cx| view.set_show(show, cx),
                    )),
            )
            .child(div().flex_1())
            .when(self.feed.kernel().is_some(), |d| {
                d.child(self.picker.button(width < px(700.), cx))
            });
        let message = |text: String| {
            div()
                .p_4()
                .text_sm()
                .text_color(rgb(theme::text_muted()))
                .child(SharedString::from(text))
                .into_any_element()
        };
        let (body, footer) = match (self.feed.kernel(), self.feed.error()) {
            (Some(memory), _) => (
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .relative()
                    .child(table::measure(cx.entity().downgrade(), |v: &mut Self| {
                        &mut v.table_width
                    }))
                    .child(table::table(&self.table).header_row_height(table::TOTALS_HEIGHT))
                    .into_any_element(),
                Some(self.footer(memory)),
            ),
            (None, Some(error)) => (message(tr::pools_error(error)), None),
            (None, None) => (message(tr::reading_pool_tags_and_drivers().into()), None),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(controls)
            .child(table::body(
                body,
                self.picker.panel(&self.table, None, Self::show_column, cx),
            ))
            .children(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::drivers::{Driver, DriverList};

    fn driver(name: &str, load_order: u16, company: &str) -> Driver {
        Driver {
            name: name.into(),
            path: format!(r"C:\{name}"),
            image_size: 4096,
            load_order,
            base: None,
            description: None,
            company: Some(company.into()),
            version: None,
        }
    }

    fn memory() -> KernelMemory {
        let tag = |t: &[u8; 4], paged, nonpaged| PoolTag {
            tag: *t,
            paged,
            nonpaged,
            ..Default::default()
        };
        KernelMemory {
            drivers: DriverList {
                drivers: vec![
                    driver("ntoskrnl.exe", 0, "Microsoft Corporation"),
                    driver("csagent.sys", 1, "CrowdStrike, Inc."),
                    driver("csx.sys", 2, "CrowdStrike, Inc."),
                ],
            },
            tags: vec![
                tag(b"Thre", 0, 30),
                tag(b"ST00", 100, 0),
                tag(b"CS01", 5, 5),
                tag(b"Nope", 1, 0),
            ],
            found_in: vec![
                Some(vec![0, 1]),
                Some(vec![1]),
                Some(vec![1, 2]),
                Some(vec![]),
            ],
            found_in_code: vec![false, true, true, false],
            ..Default::default()
        }
    }

    fn table() -> PoolsTable {
        let mut table = new_table();
        table.set_rows(Arc::new(rows(&memory())), columns(false));
        table
    }

    fn names(table: &PoolsTable) -> Vec<&str> {
        table.listed().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn largest_first_and_filters() {
        let mut table = table();
        assert_eq!(names(&table), ["ST00", "Thre", "CS01", "Nope"]);
        table.set_filter(filter("", Show::ThirdParty));
        assert_eq!(names(&table), ["ST00", "CS01"]);
        table.set_filter(filter("", Show::Unclear));
        assert_eq!(names(&table), ["CS01", "Nope"]);
        table.set_filter(filter("thread", Show::All));
        assert_eq!(names(&table), ["Thre"]);
        table.set_filter(filter("csagent", Show::All));
        assert_eq!(names(&table), ["ST00"]);
    }

    #[test]
    fn a_company_s_tag_lists_its_files() {
        let table = table();
        let cs = table.all().iter().find(|r| r.name == "CS01").unwrap();
        assert_eq!(cs.owner, "CrowdStrike, Inc. (2 drivers)");
        assert_eq!(cs.owner_detail, "csagent.sys\ncsx.sys");
        assert!(!cs.single && !cs.microsoft);
    }

    #[test]
    fn paged_in_ram_only_with_the_page_database() {
        let mut table = table();
        assert!(!table.columns().contains(&Col::PagedInRam));
        let all = Arc::new(table.all().to_vec());
        assert!(table.set_rows(all, columns(true)));
        assert!(table.columns().contains(&Col::PagedInRam));
    }

    #[test]
    fn visibility_survives_refresh_and_the_sort_always_has_a_visible_column() {
        let mut table = table();
        assert!(table.show_column(Col::Total, false));
        assert_eq!(table.sort(), (Col::Tag, false));
        let rows = Arc::new(rows(&memory()));
        assert!(!table.set_rows(rows.clone(), columns(false)));
        assert!(!table.columns().contains(&Col::Total));
        assert!(table.set_rows(rows.clone(), columns(true)));
        for col in columns(false) {
            table.show_column(col, false);
        }
        assert_eq!(table.columns(), &[Col::PagedInRam]);
        assert!(!table.show_column(Col::PagedInRam, false));
        assert!(table.set_rows(rows, columns(false)));
        assert_eq!(table.columns(), &[Col::Tag]);
        assert_eq!(table.sort(), (Col::Tag, false));
    }

    #[test]
    fn header_clicks_sort_largest_first_then_reversed() {
        let mut table = table();
        let tag = table.columns().iter().position(|&c| c == Col::Tag).unwrap();
        table.sort_clicked(tag);
        assert_eq!(names(&table), ["CS01", "Nope", "ST00", "Thre"]);
        table.sort_clicked(tag);
        assert_eq!(table.sort(), (Col::Tag, true));
    }

    #[test]
    fn the_summary_adds_up_the_listed_tags_against_windows_figures() {
        let memory = memory();
        let ram = MemoryCounters {
            pool_nonpaged: 2048,
            pool_paged_resident: 4096,
            ..Default::default()
        };
        let value = |figures: &[Figure<Col>], label: &str| {
            let f = figures.iter().find(|f| f.label == label).unwrap();
            (f.value.clone(), f.of.clone())
        };
        let mut table = table();
        let all = summary(&table, &memory, Some(&ram));
        assert_eq!(value(&all, "Tags"), ("4".into(), None));
        assert_eq!(
            value(&all, "Non-paged pool"),
            (format_bytes(35), Some(format!("of {}", format_bytes(2048))))
        );
        assert_eq!(value(&all, "Paged pool").0, format_bytes(106));
        assert_eq!(value(&all, "Allocated").0, format_bytes(141));
        // Not elevated: no paged pool in RAM per tag, but Windows' figure.
        assert_eq!(
            value(&all, "Paged pool in RAM"),
            ("–".into(), Some(format!("of {}", format_bytes(4096))))
        );
        table.set_filter(filter("", Show::ThirdParty));
        let listed = summary(&table, &memory, Some(&ram));
        assert_eq!(value(&listed, "Tags"), ("2".into(), Some("of 4".into())));
        assert_eq!(value(&listed, "Non-paged pool").0, format_bytes(5));
        assert_eq!(value(&listed, "Paged pool").0, format_bytes(105));
    }
}
