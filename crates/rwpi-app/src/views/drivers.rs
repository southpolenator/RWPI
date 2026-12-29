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
use rwpi_data::model::drivers::Driver;
use rwpi_data::model::kernel::{KernelMemory, Unattributed};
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
/// The name column's least width.
const NAME_MIN: f32 = 180.;

/// Which drivers are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Show {
    #[default]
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
            Col::Name => tr::name(),
            Col::InRam => tr::in_ram(),
            Col::Image => tr::image_in_ram(),
            Col::NonPaged => tr::non_paged_pool(),
            Col::Paged => tr::paged_pool(),
            Col::PagedInRam => tr::paged_in_ram(),
            Col::Tags => tr::tags(),
            Col::Size => tr::image_size(),
            Col::Description => tr::description(),
            Col::Company => tr::company(),
            Col::Version => tr::version(),
            Col::Address => tr::address(),
            Col::Path => tr::path(),
        }
    }

    fn tooltip(self) -> Option<&'static str> {
        Some(match self {
            Col::Name => tr::drivers_tip(),
            Col::InRam => tr::driver_ram_tip(),
            Col::Image => tr::driver_image_tip(),
            Col::NonPaged => tr::driver_nonpaged_tip(),
            Col::Paged => tr::driver_paged_tip(),
            Col::PagedInRam => tr::driver_resident_tip(),
            Col::Tags => tr::driver_tags_tip(),
            Col::Size => tr::image_size_tip(),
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
    type Filter = Filter;

    fn matches(r: &Row, Filter { query, show }: &Filter) -> bool {
        r.driver.matches(query) && (*show == Show::All || !r.driver.is_microsoft())
    }

    fn label(self) -> &'static str {
        Col::label(self)
    }

    fn text(self, row: &Row) -> String {
        self.text(row)
    }

    fn icon(self) -> &'static str {
        match self {
            Col::Name => assets::KIND_KERNEL_ICON,
            Col::InRam => assets::MEMORY_ICON,
            Col::Image => assets::DRIVER_IMAGE_ICON,
            Col::NonPaged => assets::NON_PAGED_ICON,
            Col::Paged => assets::PAGED_ICON,
            Col::PagedInRam => assets::RESIDENT_ICON,
            Col::Tags => assets::TAG_ICON,
            Col::Size => assets::SIZE_ICON,
            Col::Description => assets::DESCRIPTION_ICON,
            Col::Company => assets::COMPANY_ICON,
            Col::Version => assets::VERSION_ICON,
            Col::Address => assets::ADDRESS_ICON,
            Col::Path => assets::FOLDER_ICON,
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
        let cell = if matches!(
            self,
            Self::Name | Self::Path | Self::Description | Self::Company
        ) {
            table::cell_content(table::highlight::text(text, &filter.query), self.right())
        } else {
            table::cell(text, self.right())
        }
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
                .tooltip(tooltip::text(tr::driver_small_allocations(format_bytes(
                    r.paged_unknown,
                ))))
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
) -> Vec<Figure<Col>> {
    let listed: Vec<&Row> = table.listed().collect();
    let sum = |f: fn(&Row) -> u64| listed.iter().map(|r| f(r)).sum::<u64>();
    let of = |bytes: Option<u64>| bytes.map(|b| tr::of(format_bytes(b)));
    let all = table.all().len();
    let elevated = memory.pages.is_some();
    let needs = || tr::system_total_tip(memory.pages_missing.as_deref().unwrap_or(tr::not_read()));
    let images = if elevated {
        Figure::new(
            Col::Image,
            tr::images_in_ram(),
            format_bytes(sum(|r| r.image_resident.unwrap_or(0))),
        )
        .tip(tr::images_total_tip())
    } else {
        Figure::new(Col::Image, tr::images_in_ram(), "–").tip(needs())
    };
    let paged_in_ram = if elevated {
        Figure::new(
            Col::PagedInRam,
            tr::paged_pool_in_ram(),
            format_bytes(sum(|r| r.paged_resident.unwrap_or(0))),
        )
        .tip(tr::resident_total_tip())
    } else {
        Figure::new(Col::PagedInRam, tr::paged_pool_in_ram(), "–").tip(needs())
    };
    vec![
        Figure::new(Col::Name, tr::drivers(), listed.len().to_string())
            .of((listed.len() != all).then(|| tr::of_all(all))),
        Figure::new(Col::InRam, tr::in_ram(), format_bytes(sum(|r| r.in_ram)))
            .tip(tr::driver_ram_total_tip()),
        images.of(of(ram.map(|c| c.driver_resident + c.system_code_resident))),
        Figure::new(
            Col::NonPaged,
            tr::non_paged_pool(),
            format_bytes(sum(|r| r.nonpaged)),
        )
        .of(of(ram.map(|c| c.pool_nonpaged)))
        .tip(tr::driver_nonpaged_total_tip()),
        Figure::new(Col::Paged, tr::paged_pool(), format_bytes(sum(|r| r.paged)))
            .tip(tr::driver_paged_total_tip()),
        paged_in_ram.of(of(ram.map(|c| c.pool_paged_resident))),
    ]
}

/// Most RAM first; the name takes the width the other columns leave.
fn new_table() -> DriversTable {
    ListTable::new(
        (Col::InRam, true),
        Some((Col::Name, NAME_MIN)),
        tr::no_driver_matches_the_filters,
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
    picker: table::Picker<Self>,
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

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.language_changed(window, cx);
        self.query_input.update(cx, |input, cx| {
            input.set_placeholder(tr::filter(), window, cx);
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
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

    pub fn refresh_button(&self, cx: &mut Context<Self>) -> Div {
        self.feed
            .refresh_button("drivers-refresh", cx, |view: &mut Self| &mut view.feed)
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
        let rest = tr::unattributed_pool(
            format_bytes(self.rest.nonpaged),
            format_bytes(self.rest.paged),
            self.rest.tags,
        );
        let how = tr::tag_attribution_tip();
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
                d.child(line("drivers-unelevated", tr::driver_access_note(why)))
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
                        "drivers-show",
                        [
                            (Show::All, tr::all()),
                            (Show::ThirdParty, tr::not_microsoft()),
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
            (None, Some(error)) => (message(tr::drivers_error(error)), None),
            (None, None) => (message(tr::reading_drivers_and_pool_tags().into()), None),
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
