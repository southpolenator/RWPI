//! Application bootstrap: GPUI app and main window.

use gpui::{
    anchored, deferred, div, point, prelude::*, px, relative, rgb, size, Anchor, AnyElement, App,
    Bounds, Context, Div, Entity, Focusable, Stateful, TitlebarOptions, Window, WindowBounds,
    WindowOptions,
};
use std::time::Duration;

use rwpi_collectors::elevation::{self, Relaunch, Startup};

use crate::{
    assets::{Assets, MEMORY_ICON, OVERVIEW_ICON, SETTINGS_ICON},
    components::{
        toolbar::{
            admin_indicator, area_tab, icon_button, spacer, toolbar, view_strip, views_group,
            TAB_UNDERLINE,
        },
        widgets::segment,
    },
    restore::{Placement, Restore},
    settings::Settings,
    theme,
    views::{
        applications::{ApplicationsView, RestartElevated},
        memory::MemoryView,
        overview::OverviewView,
        settings::{Dismissed, SettingsDialog},
    },
};

const WINDOW_TITLE: &str = "Windows Performance Insights";
/// How long the views pop-up stays after the mouse leaves its tab and itself.
const MENU_CLOSE_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

/// How long a restarting instance waits for the elevated copy's window before it
/// exits anyway.
const RESTART_SHOW_TIMEOUT: Duration = Duration::from_secs(30);

pub fn run() {
    let restore = Restore::parse(std::env::args().skip(1));
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            let window_bounds = match restore.placement {
                Some(p) => {
                    let bounds =
                        Bounds::new(point(px(p.x), px(p.y)), size(px(p.width), px(p.height)));
                    if p.maximized {
                        WindowBounds::Maximized(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    }
                }
                None => {
                    WindowBounds::Windowed(Bounds::centered(None, size(px(1280.0), px(860.0)), cx))
                }
            };
            cx.set_global(Settings::load());
            let screen = restore.screen.as_deref().and_then(Screen::from_id);
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(window_bounds),
                    titlebar: Some(TitlebarOptions {
                        title: Some(WINDOW_TITLE.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| RootView::new(screen, window, cx)),
            );
            if let Err(e) = opened {
                tracing::error!("failed to open main window: {e:#}");
                cx.quit();
                return;
            }
            // `App::activate` does nothing on Windows. An elevated restart was
            // started by the UAC service, so Windows does not raise its window by
            // itself; the previous instance allowed it to take the foreground.
            elevation::bring_own_window_to_front();
        });
}

/// A top-level area, shown as a toolbar tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    Overview,
    Memory,
}

impl Area {
    const ALL: [Area; 2] = [Area::Overview, Area::Memory];

    fn label(self) -> &'static str {
        match self {
            Area::Overview => "Overview",
            Area::Memory => "Memory",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Area::Overview => OVERVIEW_ICON,
            Area::Memory => MEMORY_ICON,
        }
    }

    /// Drill-down views; empty for areas that are a single page.
    fn screens(self) -> &'static [Screen] {
        match self {
            Area::Overview => &[],
            Area::Memory => &[Screen::MemorySystem, Screen::MemoryApplications],
        }
    }

    fn default_screen(self) -> Screen {
        match self {
            Area::Overview => Screen::Overview,
            Area::Memory => Screen::MemorySystem,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Overview,
    MemorySystem,
    MemoryApplications,
}

impl Screen {
    fn area(self) -> Area {
        match self {
            Screen::Overview => Area::Overview,
            Screen::MemorySystem | Screen::MemoryApplications => Area::Memory,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Screen::Overview => "Overview",
            Screen::MemorySystem => "System",
            Screen::MemoryApplications => "Applications",
        }
    }

    const ALL: [Screen; 3] = [
        Screen::Overview,
        Screen::MemorySystem,
        Screen::MemoryApplications,
    ];

    /// Identifier on the command line of an elevated restart.
    fn id(self) -> &'static str {
        match self {
            Screen::Overview => "overview",
            Screen::MemorySystem => "memory-system",
            Screen::MemoryApplications => "memory-applications",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }
}

/// Window root: owns the toolbar and the currently shown view.
struct RootView {
    screen: Screen,
    /// Last screen shown per area, opened when the area's tab is clicked.
    last_memory_screen: Screen,
    /// Area tab under the mouse.
    hovered_area: Option<Area>,
    /// The area whose view menu is showing (or was last), and whether the mouse is
    /// over that menu. The menu stays open while the mouse is over the tab or menu.
    menu_area: Option<Area>,
    menu_hovered: bool,
    overview: Entity<OverviewView>,
    memory: Entity<MemoryView>,
    applications: Entity<ApplicationsView>,
    elevated: bool,
    /// A UAC prompt for the elevated restart is open.
    relaunching: bool,
    /// The Settings dialog, while open.
    settings: Option<Entity<SettingsDialog>>,
}

impl RootView {
    fn new(screen: Option<Screen>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let applications = cx.new(ApplicationsView::new);
        cx.subscribe_in(
            &applications,
            window,
            |this, _, _: &RestartElevated, window, cx| this.restart_elevated(window, cx),
        )
        .detach();
        let mut this = Self {
            screen: Screen::MemorySystem,
            last_memory_screen: Screen::MemorySystem,
            hovered_area: None,
            menu_area: None,
            menu_hovered: false,
            overview: cx.new(|_| OverviewView::new()),
            memory: cx.new(MemoryView::new),
            applications,
            elevated: elevation::is_elevated(),
            relaunching: false,
            settings: None,
        };
        if let Some(screen) = screen {
            this.show(screen, cx);
        }
        this
    }

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        if screen.area() == Area::Memory {
            self.last_memory_screen = screen;
        }
        self.close_menu();
        // The working-set scan is expensive; run it only while its view is visible.
        self.applications
            .read(cx)
            .set_active(screen == Screen::MemoryApplications);
        cx.notify();
    }

    fn open_area(&mut self, area: Area, cx: &mut Context<Self>) {
        let screen = match area {
            Area::Memory => self.last_memory_screen,
            _ => area.default_screen(),
        };
        self.show(screen, cx);
    }

    fn close_menu(&mut self) {
        self.menu_area = None;
        self.hovered_area = None;
        self.menu_hovered = false;
    }

    /// Area whose views pop-up is showing. It is closed by `schedule_menu_close`.
    fn open_menu(&self) -> Option<Area> {
        self.menu_area.filter(|&area| area != self.screen.area())
    }

    fn active_view(&self) -> AnyElement {
        match self.screen {
            Screen::Overview => self.overview.clone().into_any_element(),
            Screen::MemorySystem => self.memory.clone().into_any_element(),
            Screen::MemoryApplications => self.applications.clone().into_any_element(),
        }
    }

    /// Asks for elevation (UAC). This instance quits only once the elevated copy's
    /// window shows, which then takes over the foreground, window placement and
    /// screen; if the prompt is declined or the copy exits early, this instance
    /// keeps running unelevated. The prompt blocks, so it runs off the UI thread.
    fn restart_elevated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.relaunching {
            return;
        }
        self.relaunching = true;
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
            screen: Some(self.screen.id().to_string()),
        };
        let args = restore.args(std::env::args().skip(1));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let process = match elevation::relaunch_elevated(args)? {
                        Relaunch::Started(process) => process,
                        Relaunch::Cancelled => return Ok(None),
                    };
                    anyhow::Ok(Some(process.wait_until_shown(RESTART_SHOW_TIMEOUT)))
                })
                .await;
            match result {
                Ok(Some(Startup::Shown | Startup::TimedOut)) => {
                    tracing::info!("restarted elevated; exiting");
                    cx.update(|cx| cx.quit());
                    return;
                }
                Ok(Some(Startup::Exited)) => {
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

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        let dialog = cx.new(SettingsDialog::new);
        cx.subscribe(&dialog, |this, _, _: &Dismissed, cx| {
            this.settings = None;
            cx.notify();
        })
        .detach();
        // Focused so that Escape reaches it.
        dialog.read(cx).focus_handle(cx).focus(window, cx);
        self.settings = Some(dialog);
        self.close_menu();
        cx.notify();
    }

    /// Closes the pop-up shortly after the mouse left both the tab and the pop-up,
    /// so crossing the toolbar's border between them does not close it.
    fn schedule_menu_close(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MENU_CLOSE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if !this.menu_hovered && this.hovered_area != this.menu_area {
                    this.menu_area = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Area tab. Under the shown area's tab sit its views (the strip); hovering
    /// another area's tab pops up that area's views in the same place.
    fn tab(&self, area: Area, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.screen.area() == area;
        let open = self.open_menu() == Some(area);
        let views = if shown && !area.screens().is_empty() {
            Some(self.views_row(area, false, cx))
        } else if open {
            Some(self.views_row(area, true, cx))
        } else {
            None
        };
        area_tab(area.label(), area.icon(), area.label(), shown, open)
            .on_click(cx.listener(move |this, _, _, cx| this.open_area(area, cx)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered_area = Some(area);
                    // The shown area's views are already in the strip.
                    if !area.screens().is_empty() && area != this.screen.area() {
                        this.menu_area = Some(area);
                    }
                } else if this.hovered_area == Some(area) {
                    this.hovered_area = None;
                    this.schedule_menu_close(cx);
                }
                cx.notify();
            }))
            .when_some(views, |tab, views| {
                // Centred under the tab and starting on the toolbar's bottom border,
                // over the strip, snapped inside the window near its edges. Deferred
                // so the pop-up draws over the page; the pop-up above the strip.
                tab.child(
                    div().absolute().top_full().left(relative(0.5)).child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopCenter)
                                // Absolute positions exclude the tab's underline border.
                                .offset(point(px(0.), TAB_UNDERLINE))
                                .snap_to_window_with_margin(px(8.))
                                .child(views),
                        )
                        .with_priority(if open { 2 } else { 1 }),
                    ),
                )
            })
            .into_any_element()
    }

    /// `area`'s views as a row; `popup` adds the pop-up frame and hover tracking.
    fn views_row(&self, area: Area, popup: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        views_group(if popup { "views-popup" } else { "views" }, popup)
            .when(popup, |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.menu_hovered = *hovered;
                    if !*hovered {
                        this.schedule_menu_close(cx);
                    }
                    cx.notify();
                }))
            })
            .children(self.view_buttons(area, if popup { "popup-view" } else { "view" }, cx))
    }

    /// Buttons for `area`'s views, as shown in the strip and the hover pop-up.
    fn view_buttons(
        &self,
        area: Area,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement> {
        area.screens()
            .iter()
            .map(|&screen| {
                segment((id, screen as usize), screen.label(), screen == self.screen)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(screen, cx)))
            })
            .collect()
    }

    /// Space under the toolbar for the shown area's views (drawn by its tab);
    /// none for single-page areas.
    fn view_strip(&self) -> Option<Div> {
        (!self.screen.area().screens().is_empty()).then(view_strip)
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let admin = admin_indicator("administrator", self.elevated, self.relaunching)
            .when(!self.elevated && !self.relaunching, |d| {
                d.on_click(cx.listener(|this, _, window, cx| this.restart_elevated(window, cx)))
            });
        let settings_button = icon_button(
            "settings",
            SETTINGS_ICON,
            "Settings",
            self.settings.is_some(),
        )
        .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)));
        let tabs = div()
            .h_full()
            .flex()
            .gap_0p5()
            .children(Area::ALL.map(|area| self.tab(area, cx)));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .relative()
            .child(
                toolbar()
                    .child(tabs)
                    .child(spacer())
                    .child(admin)
                    .child(settings_button),
            )
            .children(self.view_strip())
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(self.active_view()),
            )
            .children(self.settings.clone())
    }
}
