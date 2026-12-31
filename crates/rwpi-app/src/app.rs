//! Application bootstrap: GPUI app and main window.

use crate::i18n as tr;
use gpui::{
    deferred, div, point, prelude::*, px, rgb, size, AnyElement, App, Bounds, Context, DisplayId,
    Entity, Focusable, Pixels, Size, TitlebarOptions, Window, WindowAppearance, WindowBounds,
    WindowOptions,
};
use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui_component::{
    tab::{Tab, TabBar},
    Root, Sizable as _,
};

use rwpi_data::collectors::elevation::{
    self, ElevatedProcess, OutputPipe, OutputRelay, Relaunch, Startup,
};
use rwpi_data::collectors::{launch, service_control};
use rwpi_data::model::network::format_bits_short;
use rwpi_data::model::power::format_watts_short;
use rwpi_data::service::source::Origin;

use crate::{
    assets::{
        Assets, APPLICATIONS_ICON, BLUETOOTH_ICON, CPU_ICON, DISK_ICON, GPU_ICON, MEMORY_ICON,
        NETWORK_ICON, NPU_ICON, OVERVIEW_ICON, POWER_ICON, SETTINGS_ICON,
    },
    components::toolbar::{
        admin_indicator, area_tab, controls, icon_button, spacer, tab_list, toolbar, AreaTab,
        Layout, TabFigure,
    },
    provider::{DataProvider, Present},
    restore::{Placement, Restore},
    saved_window::SavedWindow,
    settings::{Settings, ToolbarPosition},
    theme,
    views::{
        applications::{ApplicationsView, GroupingChanged, Page, RestartElevated, ShowPage},
        bluetooth::BluetoothView,
        cpu::CpuView,
        disk::DiskView,
        drivers::DriversView,
        files::{FilesView, OpenOwner},
        gpu::GpuView,
        memory::{MemoryView, OpenDrivers, OpenPools},
        network::NetworkView,
        npu::NpuView,
        open_files::OpenFilesView,
        overview::{Open, OverviewView, Target},
        pools::PoolsView,
        ports::{Navigate, PortsView},
        power::PowerView,
        service_update::ServiceUpdatePrompt,
        settings::{Dismissed, SettingsDialog},
        MinSize,
    },
    window_size::MinWindowSize,
};

const WINDOW_TITLE: &str = env!("RWPI_PRODUCT_NAME");

/// How long a restarting instance waits for the elevated copy's window before it
/// exits anyway.
const RESTART_SHOW_TIMEOUT: Duration = Duration::from_secs(30);

/// An elevated copy this instance handed over to. To whoever started RWPI, the
/// copy carries on as this process: this instance stays, without a window, relays
/// the copy's output and exits with its exit code.
pub struct Handoff {
    process: ElevatedProcess,
    relay: OutputRelay,
}

impl Handoff {
    /// Waits, holding as little memory as possible, until the copy has exited, and
    /// returns its exit code.
    pub fn finish(self) -> i32 {
        elevation::trim_memory();
        self.relay.finish();
        // Exit codes such as 0xC000013A (Ctrl+C) are passed on bit for bit.
        self.process.wait_for_exit() as i32
    }
}

type HandoffSlot = Rc<RefCell<Option<Handoff>>>;

/// Runs the application until it quits. Returns the elevated copy it handed over
/// to, if any, which the caller waits for once GPUI has shut down.
pub fn run(restore: Restore, new_window: bool) -> Option<Handoff> {
    let launch = if new_window || restore.is_restart() {
        None
    } else {
        let version = env!("RWPI_VERSION");
        Some(launch::start(WINDOW_TITLE, version, |running| {
            Settings::load().language.apply();
            launch::Prompt {
                heading: tr::already_running(running),
                focus: tr::focus_running(running),
                alongside: tr::open_alongside(version),
                replace: tr::close_and_open(running, version),
                rtl: tr::rtl(),
            }
        })?)
    };
    let handoff = HandoffSlot::default();
    let slot = handoff.clone();
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            // An elevated restart opens where the old window was; otherwise the
            // window opens where it was last closed.
            let saved = SavedWindow::load();
            let (window_bounds, display_id) = match restore.placement {
                Some(p) => {
                    let bounds =
                        Bounds::new(point(px(p.x), px(p.y)), size(px(p.width), px(p.height)));
                    let bounds = if p.maximized {
                        WindowBounds::Maximized(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    };
                    (bounds, None)
                }
                None => match saved.as_ref().and_then(|saved| saved_bounds(saved, cx)) {
                    Some((bounds, display)) => (bounds, Some(display)),
                    None => (
                        WindowBounds::Windowed(Bounds::centered(
                            None,
                            size(px(1280.0), px(860.0)),
                            cx,
                        )),
                        None,
                    ),
                },
            };
            gpui_component::init(cx);
            ApplicationsView::bind_keys(cx);
            let settings = Settings::load();
            settings.language.apply();
            cx.set_global(settings);
            // Before the window opens, so its first frame has the right colours.
            apply_theme(cx.window_appearance(), cx);
            DataProvider::init(cx);
            let screen = restore.screen.or_else(|| saved.and_then(|s| s.screen));
            let opening = cx.open_window(
                WindowOptions {
                    window_bounds: Some(window_bounds),
                    display_id,
                    titlebar: Some(TitlebarOptions {
                        title: Some(WINDOW_TITLE.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    let view = cx.new(|cx| RootView::new(screen.as_deref(), slot, window, cx));
                    // gpui-component's root hosts its pop-ups (menus, selects).
                    cx.new(|cx| Root::new(view, window, cx))
                },
            );
            cx.spawn(async move |cx| {
                if let Err(e) = opening.await {
                    tracing::error!("failed to open main window: {e:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
                // `App::activate` does nothing on Windows. An elevated restart
                // was started by the UAC service, so Windows does not raise its
                // window by itself; the previous instance allowed it to take the
                // foreground.
                elevation::bring_own_window_to_front();
                drop(launch);
                // GPUI drew the title bar as Windows' app mode is.
                cx.update(sync_title_bar);
            })
            .detach();
        });
    handoff.take()
}

/// Draws the app with the palette Settings › Display › Theme picks while
/// Windows' apps are drawn as `system`. Whether that changed the palette.
fn apply_theme(system: WindowAppearance, cx: &mut App) -> bool {
    let mode = cx.global::<Settings>().theme.mode(system.into());
    theme::apply(mode, cx)
}

/// Draws the main window's title bar as the app's palette, once GPUI is done
/// with the current event: it sets the title bar itself after notifying the app
/// of a change of Windows' app mode.
fn sync_title_bar(cx: &mut App) {
    let dark = theme::mode().is_dark();
    cx.spawn(async move |_| {
        if let Err(e) = rwpi_data::collectors::window::set_dark_title_bar(dark) {
            tracing::warn!("cannot set the title bar's colours: {e:#}");
        }
    })
    .detach();
}

/// The saved window's bounds on its display, or on the primary display when that
/// one is no longer connected.
fn saved_bounds(saved: &SavedWindow, cx: &App) -> Option<(WindowBounds, DisplayId)> {
    let display = cx
        .displays()
        .into_iter()
        .find(|d| d.uuid().ok().map(|u| u.to_string()) == saved.display)
        .or_else(|| cx.primary_display())?;
    let bounds = saved.bounds_in(display.visible_bounds());
    let bounds = if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    Some((bounds, display.id()))
}

/// Saves the active screen and window placement for the next start.
fn save_window(window: &Window, screen: String, cx: &App) {
    let Some(display) = window.display(cx) else {
        return;
    };
    let (maximized, bounds) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (false, b),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (true, b),
    };
    let saved = SavedWindow::of(
        bounds,
        maximized,
        display.visible_bounds(),
        display.uuid().ok().map(|u| u.to_string()),
        screen,
    );
    if let Err(e) = saved.save() {
        tracing::warn!("cannot save window state: {e:#}");
    }
}

/// A top-level area, shown as a toolbar tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    Overview,
    Cpu,
    Memory,
    Network,
    Disk,
    Gpu,
    Npu,
    Bluetooth,
    Power,
    Applications,
}

impl Area {
    const ALL: [Area; 10] = [
        Area::Overview,
        Area::Cpu,
        Area::Memory,
        Area::Network,
        Area::Disk,
        Area::Gpu,
        Area::Npu,
        Area::Bluetooth,
        Area::Power,
        Area::Applications,
    ];

    fn label(self) -> &'static str {
        match self {
            Area::Overview => tr::overview(),
            Area::Cpu => "CPU",
            Area::Memory => "RAM",
            Area::Network => tr::network(),
            Area::Disk => tr::disk(),
            Area::Gpu => "GPU",
            Area::Npu => "NPU",
            Area::Bluetooth => "Bluetooth",
            Area::Power => tr::power(),
            Area::Applications => tr::applications(),
        }
    }

    /// Compact toolbar label. Keep the full word when abbreviating saves no space.
    fn short_label(self, grouping: Option<bool>) -> &'static str {
        match self {
            Area::Overview => tr::home(),
            Area::Cpu => "CPU",
            Area::Memory => "RAM",
            Area::Network => tr::network_short(),
            Area::Disk => tr::disk(),
            Area::Gpu => "GPU",
            Area::Npu => "NPU",
            Area::Bluetooth => "BT",
            Area::Power => tr::power_short(),
            Area::Applications if grouping == Some(true) => tr::processes_short(),
            Area::Applications => tr::applications_short(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Area::Overview => OVERVIEW_ICON,
            Area::Cpu => CPU_ICON,
            Area::Memory => MEMORY_ICON,
            Area::Network => NETWORK_ICON,
            Area::Disk => DISK_ICON,
            Area::Gpu => GPU_ICON,
            Area::Npu => NPU_ICON,
            Area::Bluetooth => BLUETOOTH_ICON,
            Area::Power => POWER_ICON,
            Area::Applications => APPLICATIONS_ICON,
        }
    }

    /// Drill-down views; empty for areas that are a single page.
    fn screens(self) -> &'static [Screen] {
        match self {
            Area::Overview | Area::Cpu | Area::Gpu | Area::Npu | Area::Bluetooth | Area::Power => {
                &[]
            }
            Area::Network => &[Screen::Network, Screen::Ports],
            Area::Disk => &[Screen::Disk, Screen::Files, Screen::OpenFiles],
            Area::Memory => &[Screen::Memory, Screen::MemoryPools, Screen::MemoryDrivers],
            Area::Applications => &[
                Screen::ApplicationsSummary,
                Screen::ApplicationsCpu,
                Screen::ApplicationsMemory,
                Screen::ApplicationsNetwork,
                Screen::ApplicationsDisk,
                Screen::ApplicationsGpu,
                Screen::ApplicationsNpu,
                Screen::ApplicationsPower,
            ],
        }
    }

    fn of_target(target: Target) -> Self {
        match target {
            Target::Cpu => Area::Cpu,
            Target::Memory => Area::Memory,
            Target::Disk => Area::Disk,
            Target::Network => Area::Network,
            Target::Gpu => Area::Gpu,
            Target::Npu => Area::Npu,
            Target::Bluetooth => Area::Bluetooth,
            Target::Power => Area::Power,
        }
    }

    fn default_screen(self) -> Screen {
        match self {
            Area::Overview => Screen::Overview,
            Area::Cpu => Screen::Cpu,
            Area::Memory => Screen::Memory,
            Area::Network => Screen::Network,
            Area::Disk => Screen::Disk,
            Area::Gpu => Screen::Gpu,
            Area::Npu => Screen::Npu,
            Area::Bluetooth => Screen::Bluetooth,
            Area::Power => Screen::Power,
            Area::Applications => Screen::ApplicationsSummary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Overview,
    Cpu,
    Memory,
    MemoryPools,
    MemoryDrivers,
    Network,
    Ports,
    Disk,
    Files,
    OpenFiles,
    Gpu,
    Npu,
    Bluetooth,
    Power,
    ApplicationsSummary,
    ApplicationsCpu,
    ApplicationsMemory,
    ApplicationsNetwork,
    ApplicationsDisk,
    ApplicationsGpu,
    ApplicationsNpu,
    ApplicationsPower,
}

impl Screen {
    fn area(self) -> Area {
        match self {
            Screen::Overview => Area::Overview,
            Screen::Cpu => Area::Cpu,
            Screen::Memory | Screen::MemoryPools | Screen::MemoryDrivers => Area::Memory,
            Screen::Network | Screen::Ports => Area::Network,
            Screen::Disk | Screen::Files | Screen::OpenFiles => Area::Disk,
            Screen::Gpu => Area::Gpu,
            Screen::Npu => Area::Npu,
            Screen::Bluetooth => Area::Bluetooth,
            Screen::Power => Area::Power,
            Screen::ApplicationsSummary
            | Screen::ApplicationsCpu
            | Screen::ApplicationsMemory
            | Screen::ApplicationsNetwork
            | Screen::ApplicationsDisk
            | Screen::ApplicationsGpu
            | Screen::ApplicationsNpu
            | Screen::ApplicationsPower => Area::Applications,
        }
    }

    /// The Applications view's page this screen shows, if any.
    fn applications_page(self) -> Option<Page> {
        match self {
            Screen::ApplicationsSummary => Some(Page::Summary),
            Screen::ApplicationsCpu => Some(Page::Cpu),
            Screen::ApplicationsMemory => Some(Page::Memory),
            Screen::ApplicationsNetwork => Some(Page::Network),
            Screen::ApplicationsDisk => Some(Page::Disk),
            Screen::ApplicationsGpu => Some(Page::Gpu),
            Screen::ApplicationsNpu => Some(Page::Npu),
            Screen::ApplicationsPower => Some(Page::Power),
            Screen::Overview
            | Screen::Cpu
            | Screen::Memory
            | Screen::MemoryPools
            | Screen::MemoryDrivers
            | Screen::Network
            | Screen::Ports
            | Screen::Disk
            | Screen::Files
            | Screen::OpenFiles
            | Screen::Gpu
            | Screen::Npu
            | Screen::Bluetooth
            | Screen::Power => None,
        }
    }

    fn of_page(page: Page) -> Self {
        match page {
            Page::Summary => Screen::ApplicationsSummary,
            Page::Cpu => Screen::ApplicationsCpu,
            Page::Memory => Screen::ApplicationsMemory,
            Page::Network => Screen::ApplicationsNetwork,
            Page::Disk => Screen::ApplicationsDisk,
            Page::Gpu => Screen::ApplicationsGpu,
            Page::Npu => Screen::ApplicationsNpu,
            Page::Power => Screen::ApplicationsPower,
        }
    }

    const ALL: [Screen; 22] = [
        Screen::Overview,
        Screen::Cpu,
        Screen::Memory,
        Screen::MemoryPools,
        Screen::MemoryDrivers,
        Screen::Network,
        Screen::Ports,
        Screen::Disk,
        Screen::Files,
        Screen::OpenFiles,
        Screen::Gpu,
        Screen::Npu,
        Screen::Bluetooth,
        Screen::Power,
        Screen::ApplicationsSummary,
        Screen::ApplicationsCpu,
        Screen::ApplicationsMemory,
        Screen::ApplicationsNetwork,
        Screen::ApplicationsDisk,
        Screen::ApplicationsGpu,
        Screen::ApplicationsNpu,
        Screen::ApplicationsPower,
    ];

    /// Stable identifier in window.txt and on the command line of an elevated restart.
    fn id(self) -> &'static str {
        match self {
            Screen::Overview => "overview",
            Screen::Cpu => "cpu",
            Screen::Memory => "memory",
            Screen::MemoryPools => "memory-pools",
            Screen::MemoryDrivers => "memory-drivers",
            Screen::Network => "network",
            Screen::Ports => "network-ports",
            Screen::Disk => "disk",
            Screen::Files => "disk-files",
            Screen::OpenFiles => "disk-open-files",
            Screen::Gpu => "gpu",
            Screen::Npu => "npu",
            Screen::Bluetooth => "bluetooth",
            Screen::Power => "power",
            Screen::ApplicationsSummary => "applications-summary",
            Screen::ApplicationsCpu => "applications-cpu",
            Screen::ApplicationsMemory => "applications-memory",
            Screen::ApplicationsNetwork => "applications-network",
            Screen::ApplicationsDisk => "applications-disk",
            Screen::ApplicationsGpu => "applications-gpu",
            Screen::ApplicationsNpu => "applications-npu",
            Screen::ApplicationsPower => "applications-power",
        }
    }

    /// The label of its page tab, for a screen of an area with several pages
    /// that `RootView` draws the tabs of (Applications draws its own).
    fn page_label(self) -> Option<&'static str> {
        match self {
            Screen::Memory => Some(tr::system()),
            Screen::MemoryPools => Some(tr::pools()),
            Screen::MemoryDrivers => Some(tr::drivers()),
            Screen::Network => Some(tr::adapters()),
            Screen::Ports => Some(tr::ports()),
            Screen::Disk => Some(tr::disks()),
            Screen::Files => Some(tr::file_activity()),
            Screen::OpenFiles => Some(tr::open_files()),
            _ => None,
        }
    }

    fn restore_id(self, processes: bool) -> String {
        if processes && self.area() == Area::Applications {
            format!("processes-{}", self.id())
        } else {
            self.id().to_string()
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }

    /// Whether the screen exists on this machine: GPU screens only with a GPU,
    /// NPU screens only with an NPU, Bluetooth only with a Bluetooth radio.
    fn shown(self, present: Present) -> bool {
        match self {
            Screen::Gpu | Screen::ApplicationsGpu => present.gpu,
            Screen::Npu | Screen::ApplicationsNpu => present.npu,
            Screen::Bluetooth => present.bluetooth,
            Screen::Power => present.power,
            _ => true,
        }
    }
}

/// Window root: owns the toolbar and the currently shown view.
struct RootView {
    screen: Screen,
    /// Last screen shown in each area with drill-down views, opened when the
    /// area's tab is clicked.
    last_screens: Vec<Screen>,
    overview: Entity<OverviewView>,
    cpu: Entity<CpuView>,
    memory: Entity<MemoryView>,
    pools: Entity<PoolsView>,
    drivers: Entity<DriversView>,
    network: Entity<NetworkView>,
    ports: Entity<PortsView>,
    disk: Entity<DiskView>,
    files: Entity<FilesView>,
    open_files: Entity<OpenFilesView>,
    gpu: Entity<GpuView>,
    npu: Entity<NpuView>,
    bluetooth: Entity<BluetoothView>,
    power: Entity<PowerView>,
    /// Optional hardware: its tabs and Applications pages are shown only where
    /// it exists.
    present: Present,
    applications: Entity<ApplicationsView>,
    elevated: bool,
    /// A UAC prompt for the elevated restart is open.
    relaunching: bool,
    /// The Settings dialog, while open.
    settings: Option<Entity<SettingsDialog>>,
    /// The question whether to update the RWPI service, while open.
    service_update: Option<Entity<ServiceUpdatePrompt>>,
    /// Receives the elevated copy this instance hands over to; read by `run`.
    handoff: HandoffSlot,
    /// Measures the toolbar and keeps the window's minimum size.
    min_size: Rc<MinWindowSize>,
}

fn restored_screen(id: Option<&str>, present: Present) -> (Screen, bool) {
    let id = id.unwrap_or_default();
    let (id, processes) = match id.strip_prefix("processes-") {
        Some(page) => (page, true),
        None => (id, false),
    };
    match Screen::from_id(id) {
        Some(screen)
            if screen.shown(present) && (!processes || screen.area() == Area::Applications) =>
        {
            (screen, processes)
        }
        _ => (Screen::Overview, false),
    }
}

impl RootView {
    fn new(
        screen_id: Option<&str>,
        handoff: HandoffSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The CPU, RAM, Network, Disk, GPU, NPU and Bluetooth tabs show the total
        // load, memory in use, throughput, the busiest disk's active time, the
        // busiest GPU's and NPU's utilization and Bluetooth traffic from the
        // charts' samples.
        let cpu_data = DataProvider::global(cx).cpu.clone();
        cx.observe(&cpu_data, |_, _, cx| cx.notify()).detach();
        let memory_data = DataProvider::global(cx).memory.clone();
        cx.observe(&memory_data, |_, _, cx| cx.notify()).detach();
        let network_data = DataProvider::global(cx).network.clone();
        cx.observe(&network_data, |_, _, cx| cx.notify()).detach();
        let disk_data = DataProvider::global(cx).disk.clone();
        cx.observe(&disk_data, |_, _, cx| cx.notify()).detach();
        let gpu_data = DataProvider::global(cx).gpu.clone();
        cx.observe(&gpu_data, |_, _, cx| cx.notify()).detach();
        let npu_data = DataProvider::global(cx).npu.clone();
        cx.observe(&npu_data, |_, _, cx| cx.notify()).detach();
        let power_data = DataProvider::global(cx).power.clone();
        cx.observe(&power_data, |_, _, cx| cx.notify()).detach();
        let bluetooth_data = DataProvider::global(cx).bluetooth.clone();
        cx.observe(&bluetooth_data, |_, _, cx| cx.notify()).detach();
        let mut language = cx.global::<Settings>().language;
        cx.observe_global_in::<Settings>(window, move |this, window, cx| {
            let selected = cx.global::<Settings>().language;
            if selected != language {
                language = selected;
                if language.apply() {
                    // Most text is looked up during render. These views also
                    // keep translated text in inputs and table data.
                    this.applications
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    this.pools
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    this.ports
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    this.files
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    this.open_files
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    this.drivers
                        .update(cx, |view, cx| view.language_changed(window, cx));
                    cx.refresh_windows();
                }
            }
            if apply_theme(window.appearance(), cx) {
                sync_title_bar(cx);
            }
            cx.notify();
        })
        .detach();
        // "As system" follows Windows' app mode; GPUI also redraws the title bar
        // then, as that mode is.
        cx.observe_window_appearance(window, |_, window, cx| {
            apply_theme(window.appearance(), cx);
            sync_title_bar(cx);
        })
        .detach();
        let present = Present::of(cx);
        let (screen, processes) = restored_screen(screen_id, present);
        let overview = cx.new(OverviewView::new);
        cx.subscribe(&overview, |this, _, Open(target): &Open, cx| {
            this.open_area(Area::of_target(*target), cx)
        })
        .detach();
        let memory = cx.new(MemoryView::new);
        cx.subscribe(&memory, |this, _, _: &OpenDrivers, cx| {
            this.show(Screen::MemoryDrivers, cx)
        })
        .detach();
        cx.subscribe(&memory, |this, _, _: &OpenPools, cx| {
            this.show(Screen::MemoryPools, cx)
        })
        .detach();
        let cpu = cx.new(CpuView::new);
        let line_size = cpu.read(cx).last_level_line_size();
        let applications = cx.new(|cx| ApplicationsView::new(window, line_size, cx));
        let files = cx.new(|cx| FilesView::new(window, cx));
        let open_files = cx.new(|cx| OpenFilesView::new(window, cx));
        cx.subscribe(&files, Self::open_disk_owner).detach();
        cx.subscribe(&open_files, Self::open_disk_owner).detach();
        let ports = cx.new(|cx| PortsView::new(false, window, cx));
        let pools = cx.new(|cx| PoolsView::new(window, cx));
        let drivers = cx.new(|cx| DriversView::new(window, cx));
        // The table's refresh controls sit beside the area's tabs.
        cx.observe(&open_files, |this, _, cx| {
            if this.screen == Screen::OpenFiles {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&files, |this, _, cx| {
            if this.screen == Screen::Files {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&ports, |this, _, cx| {
            if this.screen == Screen::Ports {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&pools, |this, _, cx| {
            if this.screen == Screen::MemoryPools {
                cx.notify();
            }
        })
        .detach();
        cx.observe(&drivers, |this, _, cx| {
            if this.screen == Screen::MemoryDrivers {
                cx.notify();
            }
        })
        .detach();
        for source in [ports.clone(), applications.read(cx).sockets.clone()] {
            cx.subscribe_in(
                &source,
                window,
                |this, _, event: &Navigate, window, cx| match event {
                    Navigate::Owner(owner) => {
                        this.applications.update(cx, |view, cx| {
                            view.reveal_owner(owner.clone(), Page::Network, cx)
                        });
                        this.show(Screen::ApplicationsNetwork, cx);
                    }
                    Navigate::Expand(owner) => {
                        this.show(Screen::Ports, cx);
                        this.ports
                            .update(cx, |view, cx| view.expand(owner.clone(), window, cx));
                    }
                },
            )
            .detach();
        }
        let root = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            if let Some(root) = root.upgrade() {
                let view = root.read(cx);
                let applications = view.applications.clone();
                let screen = view.screen;
                let processes = applications.update(cx, |app, _| {
                    app.retry_table_save();
                    app.processes()
                });
                save_window(window, screen.restore_id(processes), cx);
            }
            true
        });
        if processes {
            applications.update(cx, |view, cx| view.set_processes(true, cx));
        }
        cx.subscribe(&applications, |_, _, _: &GroupingChanged, cx| cx.notify())
            .detach();
        cx.subscribe_in(
            &applications,
            window,
            |this, _, _: &RestartElevated, window, cx| this.restart_elevated(window, cx),
        )
        .detach();
        cx.subscribe(&applications, |this, _, ShowPage(page): &ShowPage, cx| {
            this.show(Screen::of_page(*page), cx)
        })
        .detach();
        // Asks once whether to update a service of another build, if this app
        // came with one to update it to.
        let service = DataProvider::global(cx).service.clone();
        cx.observe_in(&service, window, |this, service, window, cx| {
            if service.read(cx).other_build.is_none() {
                return;
            }
            let comes_with_service = std::env::current_exe()
                .is_ok_and(|exe| exe.with_file_name(service_control::PROGRAM).exists());
            if this.service_update.is_none() && comes_with_service {
                this.ask_service_update(window, cx);
            }
        })
        .detach();
        let mut this = Self {
            screen: Screen::Overview,
            last_screens: Vec::new(),
            overview,
            cpu,
            memory,
            pools,
            drivers,
            network: cx.new(NetworkView::new),
            ports,
            disk: cx.new(DiskView::new),
            files,
            open_files,
            gpu: cx.new(GpuView::new),
            npu: cx.new(NpuView::new),
            bluetooth: cx.new(BluetoothView::new),
            power: cx.new(PowerView::new),
            present,
            applications,
            elevated: elevation::is_elevated(),
            relaunching: false,
            settings: None,
            service_update: None,
            handoff,
            min_size: Rc::default(),
        };
        this.show(screen, cx);
        this
    }

    fn open_disk_owner<V: 'static>(
        &mut self,
        _: Entity<V>,
        event: &OpenOwner,
        cx: &mut Context<Self>,
    ) {
        self.applications.update(cx, |view, cx| {
            view.reveal_owner(event.0.clone(), Page::Disk, cx)
        });
        self.show(Screen::ApplicationsDisk, cx);
    }

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        if !screen.area().screens().is_empty() {
            self.last_screens.retain(|s| s.area() != screen.area());
            self.last_screens.push(screen);
        }
        // Sample only what is visible: the working-set scan is expensive, and any
        // periodic wake-up costs battery.
        self.applications
            .update(cx, |view, cx| view.show(screen.applications_page(), cx));
        self.overview.update(cx, |view, cx| {
            view.set_active(screen == Screen::Overview, cx)
        });
        self.memory
            .update(cx, |view, cx| view.set_active(screen == Screen::Memory, cx));
        self.pools.update(cx, |view, cx| {
            view.set_active(screen == Screen::MemoryPools, cx)
        });
        self.drivers.update(cx, |view, cx| {
            view.set_active(screen == Screen::MemoryDrivers, cx)
        });
        self.cpu
            .update(cx, |view, cx| view.set_active(screen == Screen::Cpu, cx));
        self.network.update(cx, |view, cx| {
            view.set_active(screen == Screen::Network, cx)
        });
        self.ports
            .update(cx, |view, cx| view.set_active(screen == Screen::Ports, cx));
        self.disk
            .update(cx, |view, cx| view.set_active(screen == Screen::Disk, cx));
        self.files
            .update(cx, |view, cx| view.set_active(screen == Screen::Files, cx));
        self.open_files.update(cx, |view, cx| {
            view.set_active(screen == Screen::OpenFiles, cx)
        });
        self.gpu
            .update(cx, |view, cx| view.set_active(screen == Screen::Gpu, cx));
        self.power
            .update(cx, |view, cx| view.set_active(screen == Screen::Power, cx));
        cx.notify();
    }

    fn open_area(&mut self, area: Area, cx: &mut Context<Self>) {
        let screen = self
            .last_screens
            .iter()
            .copied()
            .find(|s| s.area() == area)
            .unwrap_or_else(|| area.default_screen());
        self.show(screen, cx);
    }

    fn active_view(&self) -> AnyElement {
        match self.screen {
            Screen::Overview => self.overview.clone().into_any_element(),
            Screen::Cpu => self.cpu.clone().into_any_element(),
            Screen::Memory => self.memory.clone().into_any_element(),
            Screen::MemoryPools => self.pools.clone().into_any_element(),
            Screen::MemoryDrivers => self.drivers.clone().into_any_element(),
            Screen::Network => self.network.clone().into_any_element(),
            Screen::Ports => self.ports.clone().into_any_element(),
            Screen::Disk => self.disk.clone().into_any_element(),
            Screen::Files => self.files.clone().into_any_element(),
            Screen::OpenFiles => self.open_files.clone().into_any_element(),
            Screen::Gpu => self.gpu.clone().into_any_element(),
            Screen::Npu => self.npu.clone().into_any_element(),
            Screen::Bluetooth => self.bluetooth.clone().into_any_element(),
            Screen::Power => self.power.clone().into_any_element(),
            Screen::ApplicationsSummary
            | Screen::ApplicationsCpu
            | Screen::ApplicationsMemory
            | Screen::ApplicationsNetwork
            | Screen::ApplicationsDisk
            | Screen::ApplicationsGpu
            | Screen::ApplicationsNpu
            | Screen::ApplicationsPower => self.applications.clone().into_any_element(),
        }
    }

    /// The active view, under its area's page tabs when the area has several
    /// pages and leaves the tabs to `RootView` (RAM and Network).
    fn active_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.active_view();
        let screens: Vec<Screen> = self
            .screen
            .area()
            .screens()
            .iter()
            .copied()
            .filter(|s| s.page_label().is_some() && s.shown(self.present))
            .collect();
        if screens.is_empty() {
            return view;
        }
        let selected = screens.iter().position(|&s| s == self.screen).unwrap_or(0);
        let tabs = TabBar::new("area-pages")
            .underline()
            .small()
            .selected_index(selected)
            .children(
                screens
                    .iter()
                    .map(|s| Tab::new().label(s.page_label().unwrap_or_default())),
            )
            .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                if let Some(&screen) = screens.get(*ix) {
                    this.show(screen, cx);
                }
            }));
        let refresh = match self.screen {
            Screen::MemoryPools => Some(self.pools.update(cx, |v, cx| v.refresh_button(cx))),
            Screen::MemoryDrivers => Some(self.drivers.update(cx, |v, cx| v.refresh_button(cx))),
            Screen::Ports => Some(self.ports.update(cx, |v, cx| v.refresh_button(cx))),
            Screen::Files => Some(self.files.update(cx, |v, cx| v.refresh_button(cx))),
            Screen::OpenFiles => Some(self.open_files.update(cx, |v, cx| v.refresh_button(cx))),
            _ => None,
        };
        if let Some(refresh) = refresh {
            let bar = div()
                .flex_none()
                .px_4()
                .pt_1()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w(px(0.)).child(tabs))
                .child(refresh);
            let frame = crate::components::table::frame()
                .child(bar)
                .child(div().flex_1().min_h(px(0.)).child(view));
            return div().size_full().p_4().child(frame).into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_none().px_5().pt_2().child(tabs))
            .child(div().flex_1().min_h(px(0.)).child(view))
            .into_any_element()
    }

    /// Asks for elevation (UAC). This instance hands over only once the elevated
    /// copy's window shows, which then takes over the foreground, window placement
    /// and screen; if the prompt is declined or the copy exits early, this instance
    /// keeps running unelevated. The prompt blocks, so it runs off the UI thread.
    ///
    /// If this instance's output is seen (started from a terminal or an IDE), it
    /// closes its window and stays to relay the copy's output ([`Handoff`]);
    /// otherwise it quits.
    fn restart_elevated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.relaunching {
            return;
        }
        self.relaunching = true;
        // The elevated copy starts before this window is removed, and
        // removing it bypasses the normal close callback.
        self.applications
            .update(cx, |app, _| app.retry_table_save());
        cx.notify();
        let (maximized, bounds) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (false, b),
            WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (true, b),
        };
        let restore = Restore {
            placement: Some(Placement {
                maximized,
                x: bounds.origin.x.into(),
                y: bounds.origin.y.into(),
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
            }),
            screen: Some(
                self.screen
                    .restore_id(self.applications.read(cx).processes()),
            ),
            output_pipe: None,
        };
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let pipe = if crate::console::has_output() {
                        OutputPipe::create()
                            .inspect_err(|e| tracing::warn!("cannot relay output: {e:#}"))
                            .ok()
                    } else {
                        None
                    };
                    let restore = Restore {
                        output_pipe: pipe.as_ref().map(|p| p.name().to_string()),
                        ..restore
                    };
                    let args = restore.args(crate::task_manager::app_args());
                    let process = match elevation::relaunch_elevated(args)? {
                        Relaunch::Started(process) => process,
                        Relaunch::Cancelled => return Ok(None),
                    };
                    // Relay from the start, so the copy never blocks on a full pipe.
                    let relay = match pipe
                        .map(|pipe| pipe.relay_to(std::io::stderr()))
                        .transpose()
                    {
                        Ok(relay) => relay,
                        Err(e) => {
                            tracing::warn!("cannot relay output: {e}");
                            None
                        }
                    };
                    let startup = process.wait_until_shown(RESTART_SHOW_TIMEOUT);
                    if startup == Startup::Exited {
                        if let Some(relay) = relay {
                            relay.abandon();
                        }
                        return Ok(Some((startup, None)));
                    }
                    anyhow::Ok(Some((
                        startup,
                        relay.map(|relay| Handoff { process, relay }),
                    )))
                })
                .await;
            match result {
                Ok(Some((Startup::Shown | Startup::TimedOut, handoff))) => {
                    if let Some(handoff) = handoff {
                        tracing::info!("restarted elevated; relaying its output until it exits");
                        let _ = this.update(cx, |this, cx| {
                            // Stop sampling; the views go with the window.
                            this.applications.update(cx, |view, cx| view.show(None, cx));
                            this.memory
                                .update(cx, |view, cx| view.set_active(false, cx));
                            this.disk.update(cx, |view, cx| view.set_active(false, cx));
                            this.cpu.update(cx, |view, cx| view.set_active(false, cx));
                            this.gpu.update(cx, |view, cx| view.set_active(false, cx));
                            this.network
                                .update(cx, |view, cx| view.set_active(false, cx));
                            this.disk.update(cx, |view, cx| view.set_active(false, cx));
                            this.power.update(cx, |view, cx| view.set_active(false, cx));
                            this.overview
                                .update(cx, |view, cx| view.set_active(false, cx));
                            this.handoff.borrow_mut().replace(handoff);
                        });
                        cx.update(|cx| {
                            let _ = window_handle.update(cx, |_, window, _| window.remove_window());
                        });
                    } else {
                        tracing::info!("restarted elevated; exiting");
                    }
                    cx.update(|cx| cx.quit());
                    return;
                }
                Ok(Some((Startup::Exited, _))) => {
                    tracing::warn!("the elevated copy exited before showing its window")
                }
                Ok(None) => tracing::info!("elevation declined; continuing"),
                Err(e) => tracing::warn!("cannot restart elevated: {e:#}"),
            }
            let _ = this.update(cx, |this, cx| {
                this.relaunching = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_service_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.new(ServiceUpdatePrompt::new);
        cx.subscribe(&prompt, |this, _, _: &Dismissed, cx| {
            this.service_update = None;
            cx.notify();
        })
        .detach();
        prompt.read(cx).focus_handle(cx).focus(window, cx);
        self.service_update = Some(prompt);
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        let dialog = cx.new(|cx| SettingsDialog::new(window, cx));
        cx.subscribe(&dialog, |this, _, _: &Dismissed, cx| {
            this.settings = None;
            cx.notify();
        })
        .detach();
        // Focused so that Escape reaches it.
        dialog.read(cx).focus_handle(cx).focus(window, cx);
        self.settings = Some(dialog);
        cx.notify();
    }

    /// A live figure shown on an area's tab: the CPU tab's total load, the RAM
    /// tab's memory in use, the Network tab's throughput (bits per second, over
    /// the busiest physical link's share of its speed), the Disk tab's busiest disk's
    /// active time, the GPU and NPU tabs' busiest GPU's and NPU's utilization,
    /// the Bluetooth tab's traffic (bits per second, over its share of
    /// Bluetooth's highest data rate), the Power tab's processor and memory power
    /// (over its share of the highest seen).
    fn figure(&self, area: Area, cx: &App) -> Option<TabFigure> {
        match area {
            Area::Cpu => {
                let load = DataProvider::global(cx).cpu.read(cx).total()?;
                Some(TabFigure {
                    text: format!("{:.0}%", load.usage),
                    meter: load.usage / 100.,
                })
            }
            Area::Memory => {
                let share = DataProvider::global(cx)
                    .memory
                    .read(cx)
                    .usage()?
                    .in_use_share();
                Some(TabFigure {
                    text: format!("{:.0}%", share * 100.),
                    meter: share as f32,
                })
            }
            Area::Network => {
                let usage = DataProvider::global(cx).network.read(cx).usage()?;
                Some(TabFigure {
                    text: format_bits_short(usage.total.total() * 8.),
                    meter: usage.utilization.unwrap_or(0.) as f32,
                })
            }
            Area::Disk => {
                let active = DataProvider::global(cx).disk.read(cx).usage()?.busiest()?;
                Some(TabFigure {
                    text: format!("{active:.0}%"),
                    meter: active / 100.,
                })
            }
            Area::Gpu => {
                let busiest = DataProvider::global(cx).gpu.read(cx).usage()?.busiest()?;
                Some(TabFigure {
                    text: format!("{busiest:.0}%"),
                    meter: busiest / 100.,
                })
            }
            Area::Npu => {
                let busiest = DataProvider::global(cx).npu.read(cx).usage()?.busiest()?;
                Some(TabFigure {
                    text: format!("{busiest:.0}%"),
                    meter: busiest / 100.,
                })
            }
            Area::Bluetooth => {
                let usage = DataProvider::global(cx).bluetooth.read(cx).usage()?;
                Some(TabFigure {
                    text: format_bits_short(usage.total().total() * 8.),
                    meter: usage.air_share() as f32,
                })
            }
            Area::Power => {
                let data = DataProvider::global(cx).power.read(cx);
                let usage = data.usage()?;
                // The processor's power over the highest seen; on a machine
                // without energy meters, the battery's discharge.
                let (watts, highest) = match usage.total() {
                    Some(total) => (total, data.highest_total()),
                    None => (usage.battery_draw()?.max(0.), 0.),
                };
                Some(TabFigure {
                    text: format_watts_short(watts),
                    meter: if highest > 0. {
                        (watts / highest) as f32
                    } else {
                        0.
                    },
                })
            }
            Area::Overview | Area::Applications => None,
        }
    }

    /// Area tab; an area with several views (Applications) shows them in its
    /// page.
    fn tab(
        &self,
        area: Area,
        grouping: Option<bool>,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let processes = grouping == Some(true);
        let tab = AreaTab {
            icon: if processes {
                crate::assets::PROCESSES_ICON
            } else {
                area.icon()
            },
            label: if processes {
                tr::processes()
            } else {
                area.label()
            },
            short_label: area.short_label(grouping),
            figure: self.figure(area, cx),
            selected: self.screen.area() == area
                && grouping.is_none_or(|mode| mode == self.applications.read(cx).processes()),
        };
        area_tab(tab.label, layout, tab)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(mode) = grouping {
                    this.applications
                        .update(cx, |view, cx| view.set_processes(mode, cx));
                }
                this.open_area(area, cx)
            }))
            .into_any_element()
    }

    /// The smallest page each screen shown on this machine can be drawn on.
    fn view_needs(&self, cx: &App) -> Vec<Size<Pixels>> {
        Screen::ALL
            .into_iter()
            .filter(|s| s.shown(self.present))
            .map(|screen| match screen {
                Screen::Overview => self.overview.read(cx).min_size(cx),
                Screen::Cpu => self.cpu.read(cx).min_size(cx),
                Screen::Memory => self.memory.read(cx).min_size(cx),
                Screen::MemoryPools => self.pools.read(cx).min_size(cx),
                Screen::MemoryDrivers => self.drivers.read(cx).min_size(cx),
                Screen::Network => self.network.read(cx).min_size(cx),
                Screen::Ports => self.ports.read(cx).min_size(cx),
                Screen::Disk => self.disk.read(cx).min_size(cx),
                Screen::Files => self.files.read(cx).min_size(cx),
                Screen::OpenFiles => self.open_files.read(cx).min_size(cx),
                Screen::Gpu => self.gpu.read(cx).min_size(cx),
                Screen::Npu => self.npu.read(cx).min_size(cx),
                Screen::Bluetooth => self.bluetooth.read(cx).min_size(cx),
                Screen::Power => self.power.read(cx).min_size(cx),
                Screen::ApplicationsSummary
                | Screen::ApplicationsCpu
                | Screen::ApplicationsMemory
                | Screen::ApplicationsNetwork
                | Screen::ApplicationsDisk
                | Screen::ApplicationsGpu
                | Screen::ApplicationsNpu
                | Screen::ApplicationsPower => self.applications.read(cx).min_size(cx),
            })
            .collect()
    }
}

/// Both toolbar entries open the same screen. Only the row grouping changes.
fn toolbar_areas(present: Present, separate: bool) -> Vec<(Area, Option<bool>)> {
    let mut tabs = Vec::with_capacity(Area::ALL.len() + 1);
    for area in Area::ALL {
        if !area.default_screen().shown(present) {
            continue;
        }
        if area == Area::Applications && separate {
            tabs.push((area, Some(false)));
            tabs.push((area, Some(true)));
        } else {
            tabs.push((area, None));
        }
    }
    tabs
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The minimum must already accommodate Applications before its first visit.
        self.applications
            .update(cx, |view, cx| view.measure_controls(window, cx));
        let service = match DataProvider::global(cx).apps.read(cx).origin() {
            Origin::Service {
                pid,
                elevated: true,
                ..
            } => Some(pid),
            _ => None,
        };
        let layout = Layout::of(cx.global::<Settings>());
        let admin = admin_indicator("administrator", self.elevated, service, self.relaunching)
            .when(
                !self.elevated && service.is_none() && !self.relaunching,
                |d| {
                    d.on_click(cx.listener(|this, _, window, cx| this.restart_elevated(window, cx)))
                },
            );
        let settings_button = icon_button(
            "settings",
            SETTINGS_ICON,
            tr::settings(),
            self.settings.is_some(),
        )
        .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)));
        let vertical = layout.vertical();
        // Keep the scroll origin at the left edge even for right-to-left tabs.
        let mut areas = toolbar_areas(self.present, cx.global::<Settings>().processes_tab.is_on());
        if tr::rtl() && !vertical {
            areas.reverse();
        }
        let tabs = tab_list(layout, self.min_size.on_tabs(vertical)).children(
            areas
                .into_iter()
                .map(|(area, mode)| self.tab(area, mode, layout, cx)),
        );
        // `MinWindowSize::on_toolbar` relies on this order of children.
        let bar = toolbar(layout)
            .on_children_prepainted(self.min_size.on_toolbar(vertical))
            .child(tabs)
            .child(spacer())
            .child(controls(layout).child(admin).child(settings_button));
        let page = div()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .map(|d| {
                if layout.vertical() {
                    d.h_full()
                } else {
                    d.w_full()
                }
            })
            .child(self.active_page(cx));
        // Toolbar and page in order from the toolbar's edge.
        let (bar, page) = (bar.into_any_element(), page.into_any_element());
        let (parts, toolbar_index) = match layout.position {
            ToolbarPosition::Top | ToolbarPosition::Left => ([bar, page], 0),
            ToolbarPosition::Bottom | ToolbarPosition::Right => ([page, bar], 1),
        };
        let on_root = self
            .min_size
            .on_root(vertical, toolbar_index, self.view_needs(cx));
        div()
            .on_children_prepainted(on_root)
            .size_full()
            .flex()
            .when(!layout.vertical(), |d| d.flex_col())
            .bg(rgb(theme::background()))
            .text_color(rgb(theme::text()))
            .relative()
            .children(parts)
            // Deferred, so they draw over the page.
            .children(
                self.settings
                    .clone()
                    .map(|dialog| deferred(dialog).with_priority(3)),
            )
            .children(
                self.service_update
                    .clone()
                    .map(|prompt| deferred(prompt).with_priority(4)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the toolbar and the Applications strip list with `present` hardware.
    fn listed(present: Present) -> (Vec<Area>, Vec<Screen>) {
        let areas = Area::ALL
            .into_iter()
            .filter(|area| area.default_screen().shown(present))
            .collect();
        let screens = Area::Applications
            .screens()
            .iter()
            .copied()
            .filter(|s| s.shown(present))
            .collect();
        (areas, screens)
    }

    #[test]
    fn processes_share_the_application_screen_in_both_toolbar_layouts() {
        let present = Present {
            gpu: false,
            npu: false,
            bluetooth: false,
            power: false,
        };
        let combined = toolbar_areas(present, false);
        let separate = toolbar_areas(present, true);
        assert_eq!(combined.last(), Some(&(Area::Applications, None)));
        assert_eq!(Area::Applications.short_label(None), "Apps");
        assert_eq!(Area::Applications.short_label(Some(false)), "Apps");
        assert_eq!(Area::Applications.short_label(Some(true)), "Procs");
        assert_eq!(separate.len(), combined.len() + 1);
        assert!(separate.ends_with(&[
            (Area::Applications, Some(false)),
            (Area::Applications, Some(true))
        ]));
    }

    #[test]
    fn restores_every_page_and_the_applications_or_processes_grouping() {
        let all = Present {
            gpu: true,
            npu: true,
            bluetooth: true,
            power: true,
        };
        for screen in Screen::ALL {
            let id = screen.restore_id(false);
            assert_eq!(restored_screen(Some(&id), all), (screen, false));
            let id = screen.restore_id(true);
            assert_eq!(
                restored_screen(Some(&id), all),
                (screen, screen.applications_page().is_some())
            );
        }
    }

    #[test]
    fn disk_opens_disks_and_restores_file_activity() {
        assert_eq!(
            Area::Disk.screens(),
            &[Screen::Disk, Screen::Files, Screen::OpenFiles]
        );
        assert_eq!(Screen::from_id("disk-open-files"), Some(Screen::OpenFiles));
        assert_eq!(Screen::OpenFiles.area(), Area::Disk);
        assert_eq!(Screen::OpenFiles.page_label(), Some("Open files"));
        assert_eq!(Area::Disk.default_screen(), Screen::Disk);
        assert_eq!(Screen::from_id("disk-files"), Some(Screen::Files));
        assert_eq!(Screen::Files.area(), Area::Disk);
        assert_eq!(Screen::Disk.page_label(), Some("Disks"));
        assert_eq!(Screen::Files.page_label(), Some("File activity"));
    }

    #[test]
    fn network_opens_adapters_and_restores_ports() {
        assert_eq!(Area::Network.screens(), &[Screen::Network, Screen::Ports]);
        assert_eq!(Area::Network.default_screen(), Screen::Network);
        assert_eq!(Screen::from_id("network"), Some(Screen::Network));
        assert_eq!(Screen::from_id(Screen::Ports.id()), Some(Screen::Ports));
        assert_eq!(Screen::Ports.area(), Area::Network);
        assert_eq!(Screen::Ports.page_label(), Some("Ports"));
    }

    #[test]
    fn ram_has_system_pools_and_drivers_pages() {
        let pages: Vec<_> = Area::Memory
            .screens()
            .iter()
            .map(|s| (s.page_label(), s.area()))
            .collect();
        assert_eq!(
            pages,
            [
                (Some("System"), Area::Memory),
                (Some("Pools"), Area::Memory),
                (Some("Drivers"), Area::Memory)
            ]
        );
        // The RAM tab opens System first; an elevated restart comes back to Drivers.
        assert_eq!(Area::Memory.default_screen(), Screen::Memory);
        assert_eq!(
            Screen::from_id(Screen::MemoryDrivers.id()),
            Some(Screen::MemoryDrivers)
        );
        // Applications draws its own page tabs.
        assert!(Area::Applications
            .screens()
            .iter()
            .all(|s| s.page_label().is_none()));
    }

    #[test]
    fn optional_hardware_screens_exist_only_with_the_hardware() {
        let none = Present {
            gpu: false,
            npu: false,
            bluetooth: false,
            power: false,
        };
        let (areas, screens) = listed(none);
        for (area, screen) in [
            (Area::Gpu, Screen::ApplicationsGpu),
            (Area::Npu, Screen::ApplicationsNpu),
        ] {
            assert!(!areas.contains(&area));
            assert!(!screens.contains(&screen));
        }
        assert!(!areas.contains(&Area::Bluetooth));
        assert!(!areas.contains(&Area::Power));
        assert_eq!(areas.len(), Area::ALL.len() - 4);
        for id in [
            None,
            Some("unknown"),
            Some("processes-cpu"),
            Some("gpu"),
            Some("npu"),
            Some("bluetooth"),
            Some("power"),
            Some("processes-applications-npu"),
        ] {
            assert_eq!(restored_screen(id, none), (Screen::Overview, false));
        }

        let gpu_only = Present { gpu: true, ..none };
        let (areas, screens) = listed(gpu_only);
        assert!(areas.contains(&Area::Gpu) && !areas.contains(&Area::Npu));
        assert!(screens.contains(&Screen::ApplicationsGpu));
        assert!(!screens.contains(&Screen::ApplicationsNpu));

        let bluetooth_only = Present {
            bluetooth: true,
            ..none
        };
        let (areas, screens) = listed(bluetooth_only);
        assert!(areas.contains(&Area::Bluetooth) && !areas.contains(&Area::Gpu));
        // Bluetooth has no Applications page: Windows counts its traffic per
        // device, not per process.
        assert_eq!(screens, listed(none).1);

        // Energy meters or a battery: the Power tab. Applications › Power is
        // Windows' software estimate, on every machine.
        let power_only = Present {
            power: true,
            ..none
        };
        let (areas, screens) = listed(power_only);
        assert!(areas.contains(&Area::Power) && !areas.contains(&Area::Bluetooth));
        assert_eq!(screens, listed(none).1);

        let all = Present {
            gpu: true,
            npu: true,
            bluetooth: true,
            power: true,
        };
        assert!(Screen::ALL.iter().all(|s| s.shown(all)));
    }
}
