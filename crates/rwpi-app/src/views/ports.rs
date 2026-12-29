//! Network › Ports. Keep the raw sockets, including ones with no live owner.
mod filters;
mod menus;
mod names;

use super::applications::{AppIcon, Selection};
use filters::{Field, Filter, Preset, Search};
use names::Names;
use rwpi_data::collectors::power::{self, ClockTime};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::process_map::ProcessId;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::Arc;

use gpui::{div, prelude::*, px, rgb, AnyElement, App, Context, Entity, Pixels, Window};
use gpui_component::{
    checkbox::Checkbox,
    input::{InputEvent, InputState},
    table::TableState,
    Sizable as _,
};
use rwpi_data::model::network::{OwnedSocket, Socket, TcpState};

use crate::{
    assets,
    components::{
        table::{self, ListColumn, ListTable},
        tooltip,
        widgets::{muted, Figure},
    },
    i18n as tr,
    provider::{
        apps::{AppPart, Ports},
        worker::Demand,
        AppsData, DataProvider, Schedule,
    },
    settings::Settings,
    theme,
};

#[derive(Clone)]
pub enum Navigate {
    Owner(Selection),
    Expand(Selection),
}
impl gpui::EventEmitter<Navigate> for PortsView {}

fn address(socket: SocketAddr) -> String {
    match socket {
        SocketAddr::V6(addr) if addr.scope_id() != 0 => {
            format!("{}%{}", addr.ip(), addr.scope_id())
        }
        _ => socket.ip().to_string(),
    }
}

fn remote(socket: Socket) -> Option<SocketAddr> {
    match socket {
        Socket::Tcp {
            state: TcpState::Listen,
            ..
        }
        | Socket::Udp { .. } => None,
        Socket::Tcp { remote, .. } => Some(remote),
    }
}

fn search_hint() -> String {
    format!("IP / {}", tr::local_port())
}

struct Owner {
    key: String,
    id: ProcessId,
    application: String,
    kind: AppKind,
    application_path: Option<String>,
    process: String,
    path: Option<String>,
    command: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    socket: OwnedSocket,
    created: Option<u64>,
}

#[derive(Clone)]
struct Row {
    hostname: Option<String>,
    key: Key,
    owner: Option<Arc<Owner>>,
}

fn rows(snapshot: &Ports) -> Vec<Row> {
    let cpu = &snapshot.cpu;
    let mut running = HashMap::new();
    for app in &cpu.apps {
        for &index in &app.processes {
            let process = &cpu.processes[index];
            if process.pid != 0 && process.exit.is_none() {
                running.insert(process.pid, (app, process));
            }
        }
    }
    let mut owners = HashMap::new();
    snapshot
        .sockets
        .iter()
        .map(|&socket| {
            let process = running.get(&socket.pid);
            let created = process.map(|(_, p)| p.create_time);
            let owner = process.map(|(app, p)| {
                owners
                    .entry(socket.pid)
                    .or_insert_with(|| {
                        Arc::new(Owner {
                            key: app.key.clone(),
                            id: ProcessId {
                                pid: p.pid,
                                create_time: p.create_time,
                            },
                            application: app.name.clone(),
                            kind: app.kind,
                            application_path: app.path.clone(),
                            process: p.name.clone(),
                            path: p.path.clone(),
                            command: p.command_line.clone(),
                        })
                    })
                    .clone()
            });
            Row {
                hostname: None,
                key: Key { socket, created },
                owner,
            }
        })
        .collect()
}

impl Row {
    fn local(&self) -> SocketAddr {
        self.key.socket.socket.local()
    }

    fn remote(&self) -> Option<SocketAddr> {
        remote(self.key.socket.socket)
    }

    fn field(&self, field: Field) -> &'static str {
        field.value(self.key.socket.socket).label()
    }

    fn belongs_to(&self, target: &Selection) -> bool {
        self.owner.as_ref().is_some_and(|owner| match target {
            Selection::App(key) => &owner.key == key,
            Selection::Process(id) => owner.id == *id,
        })
    }

    fn process(&self) -> &str {
        match &self.owner {
            Some(owner) => &owner.process,
            None if self.key.socket.pid == 0 => tr::no_owner(),
            None => tr::unknown(),
        }
    }

    fn application(&self) -> &str {
        self.owner.as_ref().map_or("–", |owner| &owner.application)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    LocalPort,
    Local,
    Protocol,
    Version,
    Scope,
    State,
    Remote,
    RemotePort,
    Hostname,
    Process,
    Pid,
    Application,
    Path,
}

const COLUMNS: [Col; 13] = [
    Col::LocalPort,
    Col::Local,
    Col::Protocol,
    Col::Version,
    Col::State,
    Col::Scope,
    Col::Remote,
    Col::RemotePort,
    Col::Hostname,
    Col::Process,
    Col::Pid,
    Col::Application,
    Col::Path,
];

impl Col {
    fn default_columns(compact: bool) -> Vec<Self> {
        COLUMNS
            .into_iter()
            .filter(|col| {
                !matches!(col, Self::Path | Self::Hostname)
                    && !(compact
                        && matches!(
                            col,
                            Self::Application | Self::Scope | Self::Version | Self::Process
                        ))
            })
            .collect()
    }

    fn text(self, row: &Row) -> String {
        match self {
            Self::Local => address(row.local()),
            Self::LocalPort => row.local().port().to_string(),
            Self::Protocol => row.field(Field::Protocol).into(),
            Self::Version => row.field(Field::Version).into(),
            Self::Scope => row.field(Field::Scope).into(),
            Self::State => row.field(Field::State).into(),
            Self::Remote => row.remote().map(address).unwrap_or_else(|| "–".into()),
            Self::RemotePort => row
                .remote()
                .map(|r| r.port().to_string())
                .unwrap_or_else(|| "–".into()),
            Self::Hostname => row.hostname.as_deref().unwrap_or("–").to_string(),
            Self::Path => row
                .owner
                .as_ref()
                .and_then(|o| o.path.as_deref())
                .unwrap_or("–")
                .to_string(),
            Self::Process => row.process().to_string(),
            Self::Pid if row.key.socket.pid == 0 => "–".into(),
            Self::Pid => row.key.socket.pid.to_string(),
            Self::Application => row.application().to_string(),
        }
    }
}

impl ListColumn for Col {
    type Row = Row;
    type Filter = Filter;

    fn matches(row: &Row, filter: &Filter) -> bool {
        filter.matches(row.key.socket.socket)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Local => tr::local_address(),
            Self::LocalPort => tr::local_port(),
            Self::Protocol => tr::protocol(),
            Self::Version => "IP",
            Self::Scope => tr::scope(),
            Self::State => tr::state(),
            Self::Remote => tr::remote_address(),
            Self::RemotePort => tr::remote_port(),
            Self::Hostname => tr::remote_hostname(),
            Self::Process => tr::process(),
            Self::Pid => "PID",
            Self::Application => tr::app_kind(),
            Self::Path => tr::path(),
        }
    }

    fn text(self, row: &Row) -> String {
        self.text(row)
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Local | Self::Remote | Self::Hostname => assets::ADDRESS_ICON,
            Self::Process => assets::PROCESSES_ICON,
            Self::Pid => assets::PID_ICON,
            Self::Application => assets::APPLICATIONS_ICON,
            Self::Path => assets::FOLDER_ICON,
            _ => assets::NETWORK_ICON,
        }
    }

    fn width(self) -> f32 {
        match self {
            Self::Local | Self::Remote => 148.,
            Self::LocalPort => 162.,
            Self::RemotePort => 106.,
            Self::Protocol => 80.,
            Self::Version => 62.,
            Self::Scope => 124.,
            Self::State => 112.,
            Self::Process | Self::Application => 144.,
            Self::Pid => 70.,
            Self::Hostname => 190.,
            Self::Path => 300.,
        }
    }

    fn leading_width(self) -> f32 {
        if self == Self::Application {
            30.
        } else {
            0.
        }
    }

    fn right(self) -> bool {
        matches!(self, Self::Pid | Self::LocalPort | Self::RemotePort)
    }

    fn compare(self, a: &Row, b: &Row) -> Ordering {
        let field = |field| a.field(field).cmp(b.field(field));
        match self {
            Self::LocalPort => a.local().port().cmp(&b.local().port()),
            Self::Local => a.local().ip().cmp(&b.local().ip()),
            Self::Remote => a.remote().map(|r| r.ip()).cmp(&b.remote().map(|r| r.ip())),
            Self::RemotePort => a
                .remote()
                .map(|r| r.port())
                .cmp(&b.remote().map(|r| r.port())),
            Self::Protocol => field(Field::Protocol),
            Self::Version => field(Field::Version),
            Self::State => field(Field::State),
            Self::Scope => field(Field::Scope),
            Self::Pid => a.key.socket.pid.cmp(&b.key.socket.pid),
            Self::Hostname => a.hostname.cmp(&b.hostname),
            Self::Process | Self::Application | Self::Path => self
                .text(a)
                .to_lowercase()
                .cmp(&self.text(b).to_lowercase()),
        }
        .then_with(|| field(Field::Protocol))
        .then_with(|| a.local().cmp(&b.local()))
        .then_with(|| a.key.socket.pid.cmp(&b.key.socket.pid))
        .then_with(|| a.remote().cmp(&b.remote()))
    }

    fn cell(
        self,
        row: &Row,
        filter: &Filter,
        id: usize,
        cx: &Context<TableState<ListTable<Self>>>,
    ) -> AnyElement {
        self.render_cell(row, id, cx, &filter.search)
    }
}

impl Col {
    fn highlights(self, row: &Row, search: &Search, text: &str) -> Vec<Range<usize>> {
        if matches!(search, Search::Any | Search::Invalid) {
            return Vec::new();
        }
        match self {
            Self::LocalPort if search.matches_port(row.local().port()) => {
                std::iter::once(0..text.len()).collect()
            }
            Self::Local => search.address_highlights(row.local(), text),
            Self::Remote => row
                .remote()
                .map_or_else(Vec::new, |ip| search.address_highlights(ip, text)),
            _ => Vec::new(),
        }
    }

    fn render_cell(
        self,
        row: &Row,
        id: usize,
        cx: &Context<TableState<ListTable<Self>>>,
        search: &Search,
    ) -> AnyElement {
        let text = self.text(row);
        let table = cx.weak_entity();
        let tip = tooltip::text(text.clone());
        let cell = if let Some(owner) = row.owner.as_ref().filter(|_| self == Self::Application) {
            div()
                .size_full()
                .min_w(px(0.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .child(AppIcon::new(owner.kind, owner.application_path.as_deref()))
                .child(div().min_w(px(0.)).truncate().child(text))
        } else {
            let ranges = self.highlights(row, search, &text);
            table::cell_content(table::highlight::marked(text, ranges), self.right())
        };
        cell.id(("port-cell", id))
            .tooltip(move |window, cx| {
                if table
                    .upgrade()
                    .is_some_and(|table| table.read(cx).delegate().menu_open(window))
                {
                    return cx.new(|_| gpui::EmptyView).into();
                }
                tip(window, cx)
            })
            .into_any_element()
    }
}

fn totals(list: &ListTable<Col>) -> Vec<Figure<Col>> {
    let count = list.listed().count();
    let mut applications = HashSet::new();
    let mut processes = HashSet::new();
    for owner in list.listed().filter_map(|r| r.owner.as_ref()) {
        applications.insert(&owner.key);
        processes.insert(owner.id);
    }
    vec![
        Figure::new(Col::LocalPort, tr::sockets(), count.to_string())
            .of((count != list.all().len()).then(|| tr::of_all(list.all().len()))),
        Figure::new(Col::Process, tr::processes(), processes.len().to_string()),
        Figure::new(
            Col::Application,
            tr::applications(),
            applications.len().to_string(),
        ),
    ]
}

pub struct PortsView {
    compact: bool,
    owner: Option<Selection>,
    picker: table::Picker<Self>,
    updated_at: Option<ClockTime>,
    names: Names,
    data: Entity<AppsData>,
    demand: Option<Demand>,
    seen: u64,
    error: Option<String>,
    input: Entity<InputState>,
    filter: Filter,
    table: Entity<TableState<ListTable<Col>>>,
    table_width: Pixels,
    controls_width: Pixels,
    toolbar_widths: menus::ToolbarWidths,
    selected: Option<Key>,
}

impl PortsView {
    pub fn new(compact: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).apps.clone();
        let view = cx.entity().downgrade();
        let filter = Filter::new(if compact {
            Preset::All
        } else {
            Preset::Listening
        });
        let mut list = ListTable::<Col>::new(
            (Col::LocalPort, false),
            Some((Col::Application, 144.)),
            tr::no_matching_sockets,
        );
        list.set_filter(filter.clone());
        let menu_view = view.clone();
        list.row_menu(move |menu, row, cx| menus::row_menu(menu, row, &menu_view, cx));
        list.decorate_rows(move |row, item, cx| {
            if let Some(remote) = item.remote().filter(|r| !r.ip().is_unspecified()) {
                Self::visible_remote(&view, remote, cx);
            }
            let key = item.key;
            let view = view.clone();
            let selected = view
                .upgrade()
                .is_some_and(|view| view.read(cx).selected == Some(key));
            row.cursor_pointer()
                .when(selected, |d| d.bg(rgb(theme::selected())))
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.selected = (this.selected != Some(key)).then_some(key);
                        this.table.update(cx, |_, cx| cx.notify());
                        cx.notify();
                    });
                })
        });
        list.set_rows(Arc::default(), COLUMNS.to_vec());
        let defaults = Col::default_columns(compact);
        for col in COLUMNS {
            if !defaults.contains(&col) {
                list.show_column(col, false);
            }
        }
        let table = table::list(list, window, cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(search_hint()));
        cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.filter.search = Search::parse(&input.read(cx).value());
                this.apply_filter(cx);
            }
        })
        .detach();
        cx.observe(&data, |this, _, cx| this.receive(cx)).detach();
        cx.observe_global::<Settings>(|this, cx| {
            if let Some(demand) = &this.demand {
                demand.set_schedule(Self::schedule(cx));
            }
        })
        .detach();
        Self {
            compact,
            owner: None,
            picker: table::Picker::new(window, cx, |view| &mut view.picker),
            updated_at: None,
            names: Names::default(),
            data,
            demand: None,
            seen: 0,
            error: None,
            input,
            filter,
            table,
            table_width: px(0.),
            controls_width: px(0.),
            toolbar_widths: Default::default(),
            selected: None,
        }
    }

    fn schedule(cx: &App) -> Schedule {
        Schedule::Every(cx.global::<Settings>().network_update.interval())
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.demand.is_some() {
            return;
        }
        if !active {
            self.names.cancel();
        }
        self.demand = active.then(|| {
            let demand = self
                .data
                .read(cx)
                .demand(AppPart::Ports, Self::schedule(cx));
            demand.refresh();
            demand
        });
        cx.notify();
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.language_changed(window, cx);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(search_hint(), window, cx)
        });
        self.apply_filter(cx);
        self.table.update(cx, |table, cx| table.refresh(cx));
    }

    /// The compact view uses the Network reading already requested by Applications.
    pub fn set_owner(&mut self, owner: Option<Selection>, cx: &mut Context<Self>) {
        if self.owner == owner {
            return;
        }
        self.names.cancel();
        self.owner = owner;
        self.selected = None;
        // Never leave a previous owner's sockets on screen after switching owners.
        self.table.update(cx, |table, cx| {
            if table
                .delegate_mut()
                .set_rows(Arc::default(), COLUMNS.to_vec())
            {
                table.refresh(cx);
            }
            cx.notify();
        });
        self.seen = 0;
        self.receive(cx);
        cx.notify();
    }

    pub fn expand(&mut self, owner: Selection, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.filter = Filter::new(Preset::All);
        self.set_owner(Some(owner), cx);
        self.apply_filter(cx);
    }

    fn receive(&mut self, cx: &mut Context<Self>) {
        let Some(part) = &self.data.read(cx).ports else {
            return;
        };
        let inactive = if self.compact {
            self.owner.is_none()
        } else {
            self.demand.is_none()
        };
        if inactive || part.seq <= self.seen {
            return;
        }
        self.seen = part.seq;
        match part.value.as_ref() {
            Ok(snapshot) => {
                self.error = None;
                let mut all = rows(snapshot);
                if let Some(target) = &self.owner {
                    all.retain(|row| row.belongs_to(target));
                }
                for row in &mut all {
                    row.hostname = row.remote().and_then(|ip| self.names.display(ip));
                }
                self.updated_at = Some(power::local_time());
                self.table.update(cx, |table, cx| {
                    if table
                        .delegate_mut()
                        .set_rows(Arc::new(all), COLUMNS.to_vec())
                    {
                        table.refresh(cx);
                    }
                    cx.notify();
                });
                self.check_selection(cx);
            }
            Err(error) => self.error = Some(error.clone()),
        }
        cx.notify();
    }

    fn show_column(&mut self, col: Col, visible: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().show_column(col, visible) {
                if !visible && col == Col::Hostname {
                    self.names.automatic = false;
                    self.names.cancel();
                }
                table.refresh(cx);
            }
        });
        cx.notify();
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        // Both selection and language changes can alter the button labels.
        self.toolbar_widths = Default::default();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_filter(self.filter.clone());
            cx.notify();
        });
        self.check_selection(cx);
        cx.notify();
    }

    fn check_selection(&mut self, cx: &App) {
        if let Some(key) = self.selected {
            if !self
                .table
                .read(cx)
                .delegate()
                .listed()
                .any(|r| r.key == key)
            {
                self.selected = None;
            }
        }
    }
}

impl crate::views::MinSize for PortsView {
    fn min_size(&self, _: &App) -> gpui::Size<Pixels> {
        gpui::size(px(520.), px(320.))
    }
}

fn detail(id: &'static str, label: &'static str, value: &str) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .gap_2()
        .text_sm()
        .child(muted(label))
        .child(div().flex_1().truncate().child(value.to_string()))
        .tooltip(tooltip::text(value.to_string()))
}

impl Render for PortsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.table_width;
        self.table.update(cx, |table, cx| {
            if !self.compact {
                let figures = totals(table.delegate());
                table.delegate_mut().set_totals(figures);
            }
            if table.delegate_mut().set_width(width) {
                table.refresh(cx);
            }
        });
        let controls = self.controls(window, cx);
        let resolve = Checkbox::new("resolve-hostnames")
            .small()
            .label(tr::resolve_hostnames_automatically())
            .checked(self.names.automatic)
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.names.automatic = *checked;
                this.show_column(Col::Hostname, *checked, cx);
            }));
        let panel = self
            .picker
            .panel(&self.table, Some(resolve), Self::show_column, cx);
        let table = self.table.read(cx).delegate();
        let owner = self
            .selected
            .and_then(|key| table.listed().find(|r| r.key == key))
            .and_then(|row| row.owner.as_ref())
            .filter(|_| !self.compact);
        let footer = div()
            .flex_none()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(rgb(theme::border()))
            .flex()
            .flex_col()
            .gap_1()
            .when(self.compact, |d| {
                d.child(muted(format!(
                    "{} · {} {}",
                    tr::sockets(),
                    table.listed().count(),
                    tr::of_all(table.all().len())
                )))
            })
            .when_some(owner, |d, owner| {
                d.child(detail(
                    "ports-path",
                    tr::path(),
                    owner.path.as_deref().unwrap_or("–"),
                ))
                .when_some(owner.command.as_deref(), |d, command| {
                    d.child(detail("ports-command", tr::command_lines(), command))
                })
            });
        let body = if self.filter.search == Search::Invalid {
            table::empty(format!("{} (0–65535)", search_hint()))
        } else if self.seen == 0 {
            table::empty(tr::listing_connections())
        } else if self.error.is_some() && table.all().is_empty() {
            div().flex_1()
        } else {
            div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .relative()
                .child(table::measure(
                    cx.entity().downgrade(),
                    |view: &mut Self| &mut view.table_width,
                ))
                .child(
                    table::table(&self.table)
                        .when(!self.compact, |t| t.header_row_height(table::TOTALS_HEIGHT)),
                )
        };
        let frame = if self.compact {
            table::frame()
        } else {
            div().size_full().flex().flex_col()
        };
        frame
            .child(controls)
            .when_some(self.error.as_ref(), |d, error| {
                d.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_sm()
                        .text_color(rgb(theme::warning()))
                        .child(tr::update_failed(error)),
                )
            })
            .child(table::body(body, panel))
            .when(self.compact || owner.is_some(), |d| d.child(footer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::app_cpu::{AppCpu, AppsCpu, ExitInfo, ProcessCpu};

    fn tcp(local: &str, state: TcpState) -> Socket {
        Socket::Tcp {
            local: local.parse().unwrap(),
            remote: "127.0.0.1:80".parse().unwrap(),
            state,
        }
    }

    fn connection(local: &str, remote: &str) -> Row {
        Row {
            key: Key {
                socket: OwnedSocket {
                    pid: 42,
                    socket: Socket::Tcp {
                        local: local.parse().unwrap(),
                        remote: remote.parse().unwrap(),
                        state: TcpState::Established,
                    },
                },
                created: None,
            },
            owner: None,
            hostname: None,
        }
    }

    fn highlighted(row: &Row, col: Col, query: &str) -> Vec<String> {
        let text = col.text(row);
        col.highlights(row, &Search::parse(query), &text)
            .into_iter()
            .map(|range| text[range].to_owned())
            .collect()
    }

    #[test]
    fn highlights_only_matching_addresses_and_exact_local_ports() {
        let row = connection("192.168.192.1:192", "192.0.2.5:192");
        assert_eq!(highlighted(&row, Col::Local, "192"), ["192", "192"]);
        assert_eq!(highlighted(&row, Col::Remote, "192"), ["192"]);
        assert_eq!(highlighted(&row, Col::LocalPort, "0192"), ["192"]);
        assert!(highlighted(&row, Col::RemotePort, "192").is_empty());
        assert!(highlighted(&row, Col::LocalPort, "19").is_empty());
        assert!(highlighted(&row, Col::Local, "0.2").is_empty());
        assert!(highlighted(&row, Col::Local, "").is_empty());
    }

    #[test]
    fn highlights_ipv6_fragments_and_equivalent_addresses() {
        let row = connection("[2001:db8::1]:80", "[fe80::2%4]:443");
        assert_eq!(highlighted(&row, Col::Local, "DB8"), ["db8"]);
        assert_eq!(
            highlighted(&row, Col::Local, "2001:0db8:0:0:0:0:0:1"),
            ["2001:db8::1"]
        );
        assert_eq!(highlighted(&row, Col::Remote, "fe80::2%4"), ["fe80::2%4"]);
        assert!(highlighted(&row, Col::Remote, "4").is_empty());
    }

    #[test]
    fn remote_ip_search_survives_hostname_updates_and_sorting() {
        let mut table =
            ListTable::<Col>::new((Col::Hostname, false), None, tr::no_matching_sockets);
        table.set_rows(
            Arc::new(vec![
                connection("192.0.2.2:5000", "[2001:db8::1]:443"),
                connection("192.0.2.2:5001", "[2001:db8::2]:443"),
            ]),
            COLUMNS.to_vec(),
        );
        let mut filter = Filter::new(Preset::All);
        filter.search = Search::parse("DB8::1");
        table.set_filter(filter);

        for name in [None, Some("…"), Some(tr::unknown()), Some("host.example")] {
            table.update_items(Col::Hostname, |row| row.hostname = name.map(str::to_owned));
            let mut listed = table.listed();
            let row = listed.next().unwrap();
            assert_eq!(Col::Remote.text(row), "2001:db8::1");
            assert_eq!(Col::Hostname.text(row), name.unwrap_or("–"));
            assert!(listed.next().is_none());
        }
    }

    #[test]
    fn ports_sort_numerically_and_independently_of_addresses() {
        let a = connection("192.0.2.2:5000", "[2001:db8::1]:443");
        let b = connection("192.0.2.10:90", "[2001:db8::2]:80");
        assert!(Col::Local.compare(&a, &b).is_lt());
        assert!(Col::LocalPort.compare(&a, &b).is_gt());
        assert!(Col::Remote.compare(&a, &b).is_lt());
        assert!(Col::RemotePort.compare(&a, &b).is_gt());
        assert_eq!(Col::Remote.text(&a), "2001:db8::1");
        assert_eq!(Col::RemotePort.text(&a), "443");
        assert_eq!(address("[fe80::1%4]:90".parse().unwrap()), "fe80::1%4");
    }

    #[test]
    fn sorting_keeps_shared_ports_and_matches_only_live_instances() {
        let mut cpu = AppsCpu {
            processes: vec![
                ProcessCpu {
                    pid: 42,
                    name: "server.exe".into(),
                    create_time: 2,
                    path: Some("server-path".into()),
                    command_line: Some("server --dev".into()),
                    ..Default::default()
                },
                ProcessCpu {
                    pid: 42,
                    name: "old.exe".into(),
                    create_time: 1,
                    exit: Some(ExitInfo::default()),
                    ..Default::default()
                },
            ],
            apps: vec![AppCpu {
                name: "Server".into(),
                processes: vec![0, 1],
                ..Default::default()
            }],
            ..Default::default()
        };
        let listener = tcp("127.0.0.1:80", TcpState::Listen);
        let mut sockets: Vec<_> = (1000..1040)
            .map(|port| OwnedSocket {
                pid: 42,
                socket: tcp(&format!("127.0.0.1:{port}"), TcpState::Established),
            })
            .collect();
        sockets.extend([
            OwnedSocket {
                pid: 99,
                socket: listener,
            },
            OwnedSocket {
                pid: 42,
                socket: listener,
            },
            OwnedSocket {
                pid: 0,
                socket: tcp("127.0.0.1:90", TcpState::TimeWait),
            },
        ]);
        let mut table =
            ListTable::<Col>::new((Col::LocalPort, false), None, tr::no_matching_sockets);
        table.set_rows(
            Arc::new(rows(&Ports {
                sockets,
                cpu: Arc::new(cpu.clone()),
            })),
            COLUMNS.to_vec(),
        );
        let sorted: Vec<_> = table.listed().collect();
        assert_eq!(sorted.len(), 43);
        let first = sorted[0];
        assert_eq!(first.local().port(), 80);
        assert_eq!(first.process(), "server.exe");
        assert_eq!(first.application(), "Server");
        let owner = first.owner.as_ref().unwrap();
        assert_eq!(owner.path.as_deref(), Some("server-path"));
        assert_eq!(owner.command.as_deref(), Some("server --dev"));
        assert_eq!(first.remote(), None);
        assert_eq!(sorted[1].process(), tr::unknown());
        assert_eq!(sorted[1].key.socket.pid, 99);
        assert_eq!(sorted[2].process(), tr::no_owner());
        assert_eq!(sorted[3].remote().unwrap().port(), 80);
        cpu.processes[0].create_time = 3;
        let refreshed = rows(&Ports {
            sockets: vec![first.key.socket],
            cpu: Arc::new(cpu),
        });
        assert!(first.key != refreshed[0].key);
        let target = Selection::Process(owner.id);
        assert!(first.belongs_to(&target));
        assert!(!refreshed[0].belongs_to(&target));
        assert!(!sorted[1].belongs_to(&target));
        assert!(first.belongs_to(&Selection::App(owner.key.clone())));

        let mut filter = Filter::new(Preset::All);
        filter.search = Search::parse("80");
        table.set_filter(filter);
        let figures = totals(&table);
        let value = |col| {
            figures
                .iter()
                .find(|f| f.column == col)
                .unwrap()
                .value
                .as_str()
        };
        assert_eq!(value(Col::LocalPort), "2");
        assert_eq!(figures[0].of.as_deref(), Some("of 43"));
        assert_eq!(value(Col::Process), "1");
        assert_eq!(value(Col::Application), "1");
    }
}
