//! RAM › Drivers: the loaded kernel drivers and the RAM each holds, as far as
//! Windows lets it be known (`model::kernel`):
//!
//! - non-paged pool of the tags found in the driver's file alone (in RAM);
//! - paged pool of those tags (allocated; only large allocations' residency
//!   is known, elevated);
//! - elevated, the driver's image in RAM.
//!
//! Pool in tags found in several drivers' files, or in none, is charged to no
//! driver: the footer says how much, and RAM › Pools lists it.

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
use rwpi_data::model::drivers::Driver;
use rwpi_data::model::kernel::{KernelMemory, Unattributed};
use rwpi_data::model::memory::{format_bytes, MemoryCounters};

use super::kernel_feed::KernelFeed;
use crate::{
    assets::SEARCH_ICON,
    components::{
        choice,
        table::{self, ListColumn, ListTable},
        tooltip,
        widgets::{figures, muted, Figure},
    },
    theme,
};

const MIN_WIDTH: f32 = 520.;
const MIN_HEIGHT: f32 = 320.;
/// The name column's least width.
const NAME_MIN: f32 = 180.;

/// Which drivers are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    All,
    /// Not Microsoft's: hardware vendors', security software's, …
    ThirdParty,
}

/// A column of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    InRam,
    Image,
    NonPaged,
    Paged,
    PagedInRam,
    Tags,
    Size,
    Description,
    Company,
    Version,
    Address,
    Path,
}

/// A driver with what it holds.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    driver: Driver,
    image_resident: Option<u64>,
    nonpaged: u64,
    paged: u64,
    paged_resident: Option<u64>,
    paged_unknown: u64,
    in_ram: u64,
    tags: usize,
}

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::InRam => "In RAM",
            Col::Image => "Image in RAM",
            Col::NonPaged => "Non-paged pool",
            Col::Paged => "Paged pool",
            Col::PagedInRam => "Paged in RAM",
            Col::Tags => "Tags",
            Col::Size => "Image size",
            Col::Description => "Description",
            Col::Company => "Company",
            Col::Version => "Version",
            Col::Address => "Address",
            Col::Path => "Path",
        }
    }

    fn tooltip(self) -> Option<&'static str> {
        Some(match self {
            Col::InRam => {
                "RAM the driver certainly holds: its non-paged pool, and as \
                 administrator its image and the pages of its large paged-pool \
                 allocations that are in RAM. Small paged allocations share pages \
                 with others, so whether they are in RAM is not known."
            }
            Col::Image => {
                "Pages of the driver's code and data (its image as loaded) in RAM, \
                 from the physical page database. Needs administrator rights."
            }
            Col::NonPaged => {
                "Non-paged pool allocated with the tags found only in this driver's \
                 file. Non-paged pool is always in RAM."
            }
            Col::Paged => {
                "Paged pool allocated with the tags found only in this driver's \
                 file. Paged pool can be written to the page file: allocated, not \
                 necessarily in RAM."
            }
            Col::PagedInRam => {
                "Of the paged pool, the pages of its large allocations (a page or \
                 more) that are in RAM. Small allocations share pages and are not \
                 counted. Needs administrator rights."
            }
            Col::Tags => "Pool tags found only in this driver's file.",
            Col::Size => {
                "The image's size as loaded (virtual): code and data, whether in RAM \
                 or not."
            }
            _ => return None,
        })
    }

    fn width(self) -> f32 {
        match self {
            Col::Name => 180.,
            Col::Description => 280.,
            Col::Company => 200.,
            Col::Version => 130.,
            Col::Address => 160.,
            Col::Path => 460.,
            Col::Tags => 70.,
            Col::NonPaged | Col::PagedInRam | Col::Image => 120.,
            Col::InRam | Col::Paged | Col::Size => 100.,
        }
    }

    fn right(self) -> bool {
        matches!(
            self,
            Col::InRam
                | Col::Image
                | Col::NonPaged
                | Col::Paged
                | Col::PagedInRam
                | Col::Tags
                | Col::Size
                | Col::Address
        )
    }

    /// The order of two rows by this column, ascending; missing values last.
    fn compare(self, a: &Row, b: &Row) -> Ordering {
        fn text(a: &Option<String>, b: &Option<String>) -> Ordering {
            match (a, b) {
                (Some(a), Some(b)) => a.to_lowercase().cmp(&b.to_lowercase()),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        let (da, db) = (&a.driver, &b.driver);
        match self {
            Col::Name => da.name.to_lowercase().cmp(&db.name.to_lowercase()),
            Col::InRam => a.in_ram.cmp(&b.in_ram),
            Col::Image => a.image_resident.cmp(&b.image_resident),
            Col::NonPaged => a.nonpaged.cmp(&b.nonpaged),
            Col::Paged => a.paged.cmp(&b.paged),
            Col::PagedInRam => a.paged_resident.cmp(&b.paged_resident),
            Col::Tags => a.tags.cmp(&b.tags),
            Col::Size => da.image_size.cmp(&db.image_size),
            Col::Description => text(&da.description, &db.description),
            Col::Company => text(&da.company, &db.company),
            Col::Version => text(&da.version, &db.version),
            Col::Address => da.base.cmp(&db.base),
            Col::Path => da.path.to_lowercase().cmp(&db.path.to_lowercase()),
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
        let d = &r.driver;
        match self {
            Col::Name => d.name.clone(),
            Col::InRam => bytes(r.in_ram),
            Col::Image => r.image_resident.map(bytes).unwrap_or_default(),
            Col::NonPaged => bytes(r.nonpaged),
            Col::Paged => bytes(r.paged),
            Col::PagedInRam => r.paged_resident.map(bytes).unwrap_or_default(),
            Col::Tags => {
                if r.tags == 0 {
                    String::new()
                } else {
                    r.tags.to_string()
                }
            }
            Col::Size => format_bytes(d.image_size),
            Col::Description => d.description.clone().unwrap_or_default(),
            Col::Company => d.company.clone().unwrap_or_default(),
            Col::Version => d.version.clone().unwrap_or_default(),
            Col::Address => d.base.map(|b| format!("{b:#018x}")).unwrap_or_default(),
            Col::Path => d.path.clone(),
        }
    }
}

impl ListColumn for Col {
    type Row = Row;

    fn label(self) -> &'static str {
        Col::label(self)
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

    fn cell(self, r: &Row, id: usize) -> AnyElement {
        let cell = table::cell(self.text(r), self.right())
            .id(("driver-cell", id))
            .when(
                matches!(self, Col::Address | Col::Version | Col::Size | Col::Tags),
                |d| d.text_color(rgb(theme::text_muted())),
            );
        match self {
            // Paths are long and the name's tooltip says where the file is.
            Col::Name | Col::Path => cell
                .tooltip(tooltip::text(r.driver.path.clone()))
                .into_any_element(),
            Col::Paged if r.paged_unknown > 0 => cell
                .tooltip(tooltip::text(format!(
                    "{} in small allocations or not known to be in RAM",
                    format_bytes(r.paged_unknown)
                )))
                .into_any_element(),
            _ => cell.into_any_element(),
        }
    }
}

type DriversTable = ListTable<Col>;

/// The listed drivers' sums, against the System view's Kernel & drivers
/// figures (`ram`: a snapshot taken with the reading).
fn summary(
    table: &DriversTable,
    memory: &KernelMemory,
    ram: Option<&MemoryCounters>,
) -> Vec<Figure> {
    let listed: Vec<&Row> = table.listed().collect();
    let sum = |f: fn(&Row) -> u64| listed.iter().map(|r| f(r)).sum::<u64>();
    let of = |bytes: Option<u64>| bytes.map(|b| format!("of {}", format_bytes(b)));
    let all = table.all().len();
    let elevated = memory.pages.is_some();
    let needs = || {
        format!(
            "{}. The System view's figure is after \"of\".",
            memory.pages_missing.as_deref().unwrap_or("Not read")
        )
    };
    let images = if elevated {
        Figure::new(
            "Images in RAM",
            format_bytes(sum(|r| r.image_resident.unwrap_or(0))),
        )
        .tip(
            "Pages of the listed drivers' images in RAM, from the physical page \
             database, against the System view's Drivers and Kernel code together \
             (the kernel's own image is counted as Kernel code there).",
        )
    } else {
        Figure::new("Images in RAM", "–").tip(needs())
    };
    let paged_in_ram = if elevated {
        Figure::new(
            "Paged pool in RAM",
            format_bytes(sum(|r| r.paged_resident.unwrap_or(0))),
        )
        .tip(
            "Pages in RAM of the listed drivers' large paged allocations (a page or \
             more), against the System view's Paged pool (resident). Small \
             allocations share pages, so whose are in RAM is not known.",
        )
    } else {
        Figure::new("Paged pool in RAM", "–").tip(needs())
    };
    vec![
        Figure::new("Drivers", listed.len().to_string())
            .of((listed.len() != all).then(|| format!("of {all}"))),
        Figure::new("In RAM", format_bytes(sum(|r| r.in_ram))).tip(
            "What the listed drivers certainly hold in RAM: their non-paged pool and, \
             with administrator rights, their images' pages and their large paged \
             allocations' pages in RAM.",
        ),
        images.of(of(ram.map(|c| c.driver_resident + c.system_code_resident))),
        Figure::new("Non-paged pool", format_bytes(sum(|r| r.nonpaged)))
            .of(of(ram.map(|c| c.pool_nonpaged)))
            .tip(
                "Non-paged pool of the tags charged to the listed drivers, against the \
                 System view's Non-paged pool. The rest is in tags not charged to one \
                 driver (below) and the allocator's own structures.",
            ),
        Figure::new("Paged pool", format_bytes(sum(|r| r.paged))).tip(
            "Paged pool allocated with the tags charged to the listed drivers, in RAM \
             or in the page file.",
        ),
        paged_in_ram.of(of(ram.map(|c| c.pool_paged_resident))),
    ]
}

/// Most RAM first; the name takes the width the other columns leave.
fn new_table() -> DriversTable {
    ListTable::new(
        (Col::InRam, true),
        Some((Col::Name, NAME_MIN)),
        ("Nothing to list.", "No driver matches the filters."),
    )
}

/// The columns: `elevated`, the physical pages were read (image and paged
/// pool residency); `addresses`, Windows reported them (administrators only).
fn columns(elevated: bool, addresses: bool) -> Vec<Col> {
    let mut columns = vec![Col::Name, Col::InRam];
    if elevated {
        columns.push(Col::Image);
    }
    columns.extend([Col::NonPaged, Col::Paged]);
    if elevated {
        columns.push(Col::PagedInRam);
    }
    columns.extend([
        Col::Tags,
        Col::Size,
        Col::Description,
        Col::Company,
        Col::Version,
    ]);
    if addresses {
        columns.push(Col::Address);
    }
    columns.push(Col::Path);
    columns
}

/// Which rows the name filter `query` and `show` keep.
fn filter(query: &str, show: Show) -> impl Fn(&Row) -> bool + 'static {
    let query = query.trim().to_lowercase();
    move |r| r.driver.matches(&query) && (show == Show::All || !r.driver.is_microsoft())
}

/// The drivers of `memory` with what they hold, in load order, and the pool
/// charged to none of them.
fn rows(memory: &KernelMemory) -> (Vec<Row>, Unattributed) {
    let (rows, rest) = memory.driver_rows();
    let rows = rows
        .into_iter()
        .map(|r| Row {
            driver: r.driver.clone(),
            image_resident: r.image_resident,
            nonpaged: r.nonpaged,
            paged: r.paged,
            paged_resident: r.paged_resident,
            paged_unknown: r.paged_unknown(),
            in_ram: r.in_ram(),
            tags: r.tags,
        })
        .collect();
    (rows, rest)
}

pub struct DriversView {
    feed: KernelFeed,
    table: Entity<TableState<DriversTable>>,
    query_input: Entity<InputState>,
    query: String,
    show: Show,
    /// The table's width, as laid out: the name column takes what the others
    /// leave.
    table_width: Pixels,
    /// Pool charged to no single driver, in the shown reading.
    rest: Unattributed,
}

impl DriversView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| table::state(TableState::new(new_table(), window, cx)));
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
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
            table,
            query_input,
            query: String::new(),
            show: Show::All,
            table_width: px(0.),
            rest: Unattributed::default(),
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

    fn show_reading(&mut self, cx: &mut Context<Self>) {
        let Some(memory) = self.feed.kernel() else {
            return;
        };
        let elevated = memory.pages.is_some();
        let (all, rest) = rows(memory);
        self.rest = rest;
        self.table.update(cx, |table, cx| {
            let addresses = all.iter().any(|r| r.driver.base.is_some());
            if table
                .delegate_mut()
                .set_rows(Arc::new(all), columns(elevated, addresses))
            {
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

    /// What the figures are, under the table.
    /// What the table shows, and the listed drivers' sums against the System
    /// view's figures.
    fn header(&self, memory: &KernelMemory, cx: &App) -> Div {
        let ram = self.feed.ram(cx);
        let table = self.table.read(cx).delegate();
        div()
            .flex_none()
            .px_4()
            .pb_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(muted(
                "The loaded drivers with the RAM each certainly holds: its pool \
                 allocations and, with administrator rights, its image's pages. Sums of \
                 the drivers listed, of the System view's Kernel & drivers figures.",
            ))
            .child(figures(
                "drivers-summary",
                summary(table, memory, ram.as_deref().map(|s| &s.counters)),
            ))
    }

    fn footer(&self, memory: &KernelMemory) -> Stateful<Div> {
        let rest = format!(
            "Not charged to one driver: {} non-paged, {} paged pool in {} tags found in \
             several drivers' files, only as bytes, or in none (see Pools)",
            format_bytes(self.rest.nonpaged),
            format_bytes(self.rest.paged),
            self.rest.tags
        );
        let how = "A pool tag is charged to a driver when its file is the only loaded \
                   driver file that contains the tag's four bytes (as Microsoft suggests \
                   finding a tag's owner), or, for kernel object types (Thread, Token, \
                   …), to the kernel. A driver's own tag that also appears by chance in \
                   another file is not charged to it.";
        let line = |id: &'static str, text: String| {
            div()
                .id(id)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(text)
        };
        let unreadable = memory.unreadable_names();
        let unreadable = (!unreadable.is_empty()).then(|| {
            format!(
                "Driver files that could not be read, so their tags are not found in them: {}",
                unreadable.join(", ")
            )
        });
        div()
            .id("drivers-footer")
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
            .child(line("drivers-rest", rest).tooltip(tooltip::text(how)))
            .when_some(memory.pages_missing.as_deref(), |d, why| {
                d.child(line(
                    "drivers-unelevated",
                    format!(
                        "Images in RAM, paged pool in RAM and addresses: {why}. \
                         Paged pool is allocated, not necessarily in RAM."
                    ),
                ))
            })
            .when_some(unreadable, |d, text| {
                d.child(line("drivers-unreadable", text.clone()).tooltip(tooltip::text(text)))
            })
    }
}

impl crate::views::MinSize for DriversView {
    fn min_size(&self, _cx: &App) -> gpui::Size<gpui::Pixels> {
        gpui::size(px(MIN_WIDTH), px(MIN_HEIGHT))
    }
}

impl Render for DriversView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show = self.show;
        let width = self.table_width;
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().set_width(width) {
                table.refresh(cx);
            }
        });
        let controls = div()
            .flex_none()
            .px_4()
            .py_3()
            .flex()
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
                    .child("Show")
                    .child(choice::buttons(
                        "drivers-show",
                        [(Show::All, "All"), (Show::ThirdParty, "Not Microsoft")],
                        show,
                        cx,
                        |view, show, cx| view.set_show(show, cx),
                    )),
            )
            .child(div().flex_1())
            .child(
                self.feed
                    .refresh_button("drivers-refresh", cx, |view: &mut Self| &mut view.feed),
            );
        let message = |text: String| {
            div()
                .p_4()
                .text_sm()
                .text_color(rgb(theme::text_muted()))
                .child(SharedString::from(text))
                .into_any_element()
        };
        let (body, footer, header) = match (self.feed.kernel(), self.feed.error()) {
            (Some(memory), _) => (
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .border_t_1()
                    .border_color(rgb(theme::border()))
                    .relative()
                    .child(table::measure(cx.entity().downgrade(), |v: &mut Self| {
                        &mut v.table_width
                    }))
                    .child(table::table(&self.table))
                    .into_any_element(),
                Some(self.footer(memory)),
                Some(self.header(memory, cx)),
            ),
            (None, Some(error)) => (
                message(format!("Cannot read the drivers: {error}")),
                None,
                None,
            ),
            (None, None) => (message("Reading drivers and pool tags…".into()), None, None),
        };
        let frame = div()
            .size_full()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgb(theme::border()))
            .bg(rgb(theme::panel()))
            .overflow_hidden()
            .child(controls)
            .children(header)
            .child(body)
            .children(footer);
        div().size_full().p_4().pt_0().child(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, in_ram: u64, company: &str, load_order: u16) -> Row {
        Row {
            driver: Driver {
                name: name.into(),
                path: format!(r"C:\Windows\System32\drivers\{name}"),
                image_size: 4096,
                load_order,
                base: None,
                description: None,
                company: Some(company.into()),
                version: None,
            },
            image_resident: None,
            nonpaged: in_ram,
            paged: 0,
            paged_resident: None,
            paged_unknown: 0,
            in_ram,
            tags: 1,
        }
    }

    fn table() -> DriversTable {
        let mut table = new_table();
        table.set_rows(
            Arc::new(vec![
                row("ntoskrnl.exe", 20, "Microsoft Corporation", 0),
                row("b.sys", 5, "Intel Corporation", 1),
                row("a.sys", 10, "Microsoft Corporation", 2),
            ]),
            columns(false, false),
        );
        table
    }

    fn names(table: &DriversTable) -> Vec<&str> {
        table.listed().map(|r| r.driver.name.as_str()).collect()
    }

    fn position(table: &DriversTable, col: Col) -> usize {
        table.columns().iter().position(|&c| c == col).unwrap()
    }

    #[test]
    fn header_clicks_sort_naturally_then_reversed() {
        let mut table = table();
        // Most RAM first when the page opens.
        assert_eq!(names(&table), ["ntoskrnl.exe", "a.sys", "b.sys"]);
        table.sort_clicked(position(&table, Col::Name));
        assert_eq!(names(&table), ["a.sys", "b.sys", "ntoskrnl.exe"]);
        table.sort_clicked(position(&table, Col::Name));
        assert_eq!(names(&table), ["ntoskrnl.exe", "b.sys", "a.sys"]);
        table.sort_clicked(position(&table, Col::InRam));
        assert_eq!(table.sort(), (Col::InRam, true));
    }

    #[test]
    fn filters_by_text_and_by_maker() {
        let mut table = table();
        table.set_filter(filter("", Show::ThirdParty));
        assert_eq!(names(&table), ["b.sys"]);
        table.set_filter(filter(" A.SYS ", Show::All));
        assert_eq!(names(&table), ["a.sys"]);
    }

    #[test]
    fn elevated_columns_are_there_only_with_the_page_database() {
        let plain = columns(false, false);
        for col in [Col::Image, Col::PagedInRam, Col::Address] {
            assert!(!plain.contains(&col));
        }
        let elevated = columns(true, true);
        for col in [Col::Image, Col::PagedInRam, Col::Address] {
            assert!(elevated.contains(&col));
        }
        let mut table = table();
        let all = Arc::new(table.all().to_vec());
        assert!(table.set_rows(all, elevated));
    }

    #[test]
    fn the_name_takes_the_width_the_others_leave() {
        let mut table = table();
        let others: f32 = table.columns()[1..].iter().map(|c| c.width()).sum();
        assert!(table.set_width(px(others + 503.)));
        assert_eq!(table.width_of(Col::Name), 500.);
        table.set_width(px(100.));
        assert_eq!(table.width_of(Col::Name), NAME_MIN);
    }

    #[test]
    fn the_summary_adds_up_the_listed_drivers_against_windows_figures() {
        let ram = MemoryCounters {
            pool_nonpaged: 100,
            driver_resident: 40,
            system_code_resident: 2,
            ..Default::default()
        };
        let mut table = table();
        let memory = KernelMemory::default();
        let figures = summary(&table, &memory, Some(&ram));
        let value = |label: &str| {
            let f = figures.iter().find(|f| f.label == label).unwrap();
            (f.value.clone(), f.of.clone())
        };
        assert_eq!(value("In RAM").0, format_bytes(35));
        assert_eq!(
            value("Non-paged pool"),
            (format_bytes(35), Some(format!("of {}", format_bytes(100))))
        );
        // Images: Drivers and Kernel code together, nothing per driver
        // unelevated.
        assert_eq!(
            value("Images in RAM"),
            ("–".into(), Some(format!("of {}", format_bytes(42))))
        );
        table.set_filter(filter("", Show::ThirdParty));
        let listed = summary(&table, &memory, None);
        let f = listed.iter().find(|f| f.label == "Drivers").unwrap();
        assert_eq!((f.value.as_str(), f.of.as_deref()), ("1", Some("of 3")));
        let f = listed.iter().find(|f| f.label == "Non-paged pool").unwrap();
        assert_eq!((f.value.clone(), f.of.clone()), (format_bytes(5), None));
    }
}
