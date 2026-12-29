//! User settings, kept as a GPUI global and saved as `key = value` lines in
//! `%APPDATA%\RWPI\settings.txt`.

use crate::i18n as tr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context as _;
use gpui::Global;
use rwpi_data::collectors::power::PowerSource;
use rwpi_data::collectors::working_set::ScanDetail;
use rwpi_data::model::attribution::Noticeable;

use crate::provider::Schedule;
use crate::theme::Mode;

const MIB: f64 = (1u64 << 20) as f64;

const MARKS_KEY: &str = "uncertainty_marks";
const PERCENT_KEY: &str = "uncertainty_min_percent";
const MIB_KEY: &str = "uncertainty_min_mib";
const REFRESH_KEY: &str = "applications_refresh";
const ON_BATTERY_KEY: &str = "applications_on_battery";
const RECHECK_KEY: &str = "applications_recheck";
const MATCHING_KEY: &str = "applications_shared_matching";
const BREAKDOWN_KEY: &str = "applications_content_breakdown";
const TRACES_KEY: &str = "applications_traces";
/// What `TRACES_KEY` was called when it covered network traffic only.
const OLD_TRACES_KEY: &str = "applications_network_trace";
const SYSTEM_UPDATE_KEY: &str = "system_update";
const CPU_UPDATE_KEY: &str = "cpu_update";
const NETWORK_UPDATE_KEY: &str = "network_update";
const DISK_UPDATE_KEY: &str = "disk_update";
const FILE_PERIOD_KEY: &str = "file_activity_period";
const FILE_GROUP_KEY: &str = "file_activity_group_by_path";
const GPU_UPDATE_KEY: &str = "gpu_update";
const NPU_UPDATE_KEY: &str = "npu_update";
const BLUETOOTH_UPDATE_KEY: &str = "bluetooth_update";
const POWER_UPDATE_KEY: &str = "power_update";
const TOOLBAR_POSITION_KEY: &str = "toolbar_position";
const TOOLBAR_BUTTONS_KEY: &str = "toolbar_buttons";
const TOOLBAR_USAGE_KEY: &str = "toolbar_usage";
const METER_COLOR_KEY: &str = "toolbar_meter_color";
const OUTLINE_KEY: &str = "toolbar_figure_outline";
const LANGUAGE_KEY: &str = "language";
const THEME_KEY: &str = "theme";
const PROCESSES_TAB_KEY: &str = "processes_tab";
const TYPE_COLUMN_KEY: &str = "applications_type_column";
const EXITED_ANCESTORS_KEY: &str = "applications_exited_ancestors";
const USER_COLUMN_KEY: &str = "applications_user_column";
const CACHE_MISSES_KEY: &str = "applications_cache_misses";
const HISTORY_KEY: &str = "applications_history";
const TOTALS_KEY: &str = "applications_totals";
const SHADING_KEY: &str = "applications_shading";
const DETAIL_KEY: &str = "applications_detail_percent";

/// A setting with a fixed set of values, saved by key and shown by label.
pub trait Choice: Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    fn key(self) -> &'static str;
    fn label(self) -> &'static str;

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.key() == key)
    }
}

pub use rwpi_data::model::process_history::Window as HistoryWindow;

impl Choice for HistoryWindow {
    const ALL: &'static [Self] = &[Self::Five, Self::Fifteen, Self::Thirty, Self::Hour];

    fn key(self) -> &'static str {
        match self {
            Self::Five => "5min",
            Self::Fifteen => "15min",
            Self::Thirty => "30min",
            Self::Hour => "60min",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Five => "5 min",
            Self::Fifteen => "15 min",
            Self::Thirty => "30 min",
            Self::Hour => "60 min",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePeriod {
    LastRefresh,
    Minute,
    SinceClear,
}

impl Choice for FilePeriod {
    const ALL: &'static [Self] = &[Self::LastRefresh, Self::Minute, Self::SinceClear];

    fn key(self) -> &'static str {
        match self {
            Self::LastRefresh => "last_refresh",
            Self::Minute => "60s",
            Self::SinceClear => "since_clear",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::LastRefresh => tr::last_refresh(),
            Self::Minute => tr::last_minute(),
            Self::SinceClear => tr::since_clear(),
        }
    }
}

/// How often the Applications view scans by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshInterval {
    Seconds5,
    Seconds15,
    Minute,
    Manual,
}

impl Choice for RefreshInterval {
    const ALL: &'static [Self] = &[Self::Seconds5, Self::Seconds15, Self::Minute, Self::Manual];

    fn key(self) -> &'static str {
        match self {
            Self::Seconds5 => "5s",
            Self::Seconds15 => "15s",
            Self::Minute => "1min",
            Self::Manual => "manual",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Seconds5 => "5 s",
            Self::Seconds15 => "15 s",
            Self::Minute => "1 min",
            Self::Manual => tr::manual(),
        }
    }
}

impl RefreshInterval {
    pub fn schedule(self) -> Schedule {
        match self {
            Self::Seconds5 => Schedule::Every(Duration::from_secs(5)),
            Self::Seconds15 => Schedule::Every(Duration::from_secs(15)),
            Self::Minute => Schedule::Every(Duration::from_secs(60)),
            Self::Manual => Schedule::Manual,
        }
    }
}

/// How often the System, CPU and Network views sample, as Task Manager's update
/// speeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateSpeed {
    High,
    Normal,
    Low,
}

impl Choice for UpdateSpeed {
    const ALL: &'static [Self] = &[Self::High, Self::Normal, Self::Low];

    fn key(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::High => tr::high_speed(),
            Self::Normal => tr::normal_speed(),
            Self::Low => tr::low_speed(),
        }
    }
}

impl UpdateSpeed {
    /// The shortest interval of any speed: one pixel of the System view's chart.
    pub const FASTEST: Duration = Duration::from_millis(500);

    pub fn interval(self) -> Duration {
        match self {
            Self::High => Self::FASTEST,
            Self::Normal => Duration::from_secs(1),
            Self::Low => Duration::from_secs(4),
        }
    }
}

/// Whether the Applications view still refreshes by itself on battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBattery {
    AsPluggedIn,
    ManualOnly,
}

impl Choice for OnBattery {
    const ALL: &'static [Self] = &[Self::AsPluggedIn, Self::ManualOnly];

    fn key(self) -> &'static str {
        match self {
            Self::AsPluggedIn => "same",
            Self::ManualOnly => "manual",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AsPluggedIn => tr::same_as_plugged_in(),
            Self::ManualOnly => tr::manual_only(),
        }
    }
}

/// How often every process is classified afresh, including the unchanged ones whose
/// classification a scan otherwise reuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    Never,
    TenMinutes,
    Minute,
}

impl Choice for Recheck {
    const ALL: &'static [Self] = &[Self::Never, Self::TenMinutes, Self::Minute];

    fn key(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::TenMinutes => "10min",
            Self::Minute => "1min",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Never => tr::never(),
            Self::TenMinutes => tr::every_10_min(),
            Self::Minute => tr::every_minute(),
        }
    }
}

impl Recheck {
    pub fn every(self) -> Option<Duration> {
        match self {
            Self::Never => None,
            Self::TenMinutes => Some(Duration::from_secs(600)),
            Self::Minute => Some(Duration::from_secs(60)),
        }
    }
}

/// How views of shared memory without a file are matched across applications;
/// see `ScanDetail::match_contents`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedMatching {
    Contents,
    SizeOnly,
}

impl Choice for SharedMatching {
    const ALL: &'static [Self] = &[Self::Contents, Self::SizeOnly];

    fn key(self) -> &'static str {
        match self {
            Self::Contents => "contents",
            Self::SizeOnly => "size",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Contents => tr::size_and_contents(),
            Self::SizeOnly => tr::size_only_faster(),
        }
    }
}

/// Whether private pages are classified by content; see
/// `ScanDetail::classify_private`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentBreakdown {
    On,
    Off,
}

impl Choice for ContentBreakdown {
    const ALL: &'static [Self] = &[Self::On, Self::Off];

    fn key(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::On => tr::on(),
            Self::Off => tr::off_faster(),
        }
    }
}

/// When the network and disk traces (elevated) count traffic and disk I/O per
/// process: as long as the app runs, so "since clear" misses nothing, or only
/// while a page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Traces {
    Always,
    WhileShown,
}

impl Choice for Traces {
    const ALL: &'static [Self] = &[Self::Always, Self::WhileShown];

    fn key(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::WhileShown => "shown",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Always => tr::always(),
            Self::WhileShown => tr::only_while_shown(),
        }
    }
}

/// Which window edge the toolbar is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarPosition {
    Top,
    Left,
    Right,
    Bottom,
}

impl Choice for ToolbarPosition {
    const ALL: &'static [Self] = &[Self::Top, Self::Left, Self::Right, Self::Bottom];

    fn key(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Left => "left",
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Top => tr::top(),
            Self::Left => tr::left(),
            Self::Right => tr::right(),
            Self::Bottom => tr::bottom(),
        }
    }
}

impl ToolbarPosition {
    /// Left and right toolbars stack their buttons in a column.
    pub fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// How the toolbar's buttons (area tabs, the administrator indicator) show
/// what they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarButtons {
    Text,
    ShortText,
    TextBelow,
    IconOnly,
}

impl Choice for ToolbarButtons {
    const ALL: &'static [Self] = &[Self::Text, Self::ShortText, Self::TextBelow, Self::IconOnly];

    fn key(self) -> &'static str {
        match self {
            Self::Text => "icon-text",
            Self::ShortText => "icon-short-text",
            Self::TextBelow => "icon-text-below",
            Self::IconOnly => "icon",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Text => tr::icon_text(),
            Self::ShortText => tr::icon_short(),
            Self::TextBelow => tr::under_icon(),
            Self::IconOnly => tr::icon_only(),
        }
    }
}

/// How an area tab shows its live figure (the CPU tab's load, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarUsage {
    /// After the label, over a meter rising from the tab's edge.
    SameLine,
    /// On a line of its own under the label, over a meter filling from the left.
    NextLine,
    /// Only as a meter filling the tab's background; the figure is in the
    /// tab's tooltip.
    Background,
    Off,
}

impl Choice for ToolbarUsage {
    const ALL: &'static [Self] = &[Self::SameLine, Self::NextLine, Self::Background, Self::Off];

    fn key(self) -> &'static str {
        match self {
            Self::SameLine => "same-line",
            Self::NextLine => "next-line",
            Self::Background => "background",
            Self::Off => "off",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SameLine => tr::same_line(),
            Self::NextLine => tr::next_line(),
            Self::Background => tr::background(),
            Self::Off => tr::off(),
        }
    }
}

/// What colour a tab's meter fills with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterColor {
    /// The theme's blue, whatever the figure.
    Accent,
    /// From green through yellow and orange to red as the meter fills
    /// (`theme::meter_color`); the whole fill takes one colour.
    Usage,
}

impl Choice for MeterColor {
    const ALL: &'static [Self] = &[Self::Accent, Self::Usage];

    fn key(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Usage => "usage",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Accent => tr::blue(),
            Self::Usage => tr::by_usage(),
        }
    }
}

/// Whether a tab's figure is outlined, to stand out on any meter colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FigureOutline {
    Off,
    On,
}

impl Choice for FigureOutline {
    const ALL: &'static [Self] = &[Self::Off, Self::On];

    fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => tr::off(),
            Self::On => tr::on(),
        }
    }
}

/// A setting that is on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Off,
    On,
}

impl Switch {
    pub fn is_on(self) -> bool {
        self == Self::On
    }
}

impl Choice for Switch {
    const ALL: &'static [Self] = &[Self::Off, Self::On];

    fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => tr::off(),
            Self::On => tr::on(),
        }
    }
}

/// Which palette the app is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Follows Windows' app mode (Settings › Personalization › Colors).
    System,
    Dark,
    Light,
}

impl Choice for ThemeChoice {
    const ALL: &'static [Self] = &[Self::System, Self::Dark, Self::Light];

    fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::System => tr::as_system(),
            Self::Dark => tr::dark(),
            Self::Light => tr::light(),
        }
    }
}

impl ThemeChoice {
    /// The palette to draw with while Windows' apps are in `system` mode.
    pub fn mode(self, system: Mode) -> Mode {
        match self {
            Self::System => system,
            Self::Dark => Mode::Dark,
            Self::Light => Mode::Light,
        }
    }
}

impl Settings {
    /// What working-set scans collect.
    pub fn scan_detail(&self) -> ScanDetail {
        ScanDetail {
            match_contents: self.shared_matching == SharedMatching::Contents,
            classify_private: self.content_breakdown == ContentBreakdown::On,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// When values with inferred sharers are marked "*"; `None` never marks them.
    pub uncertainty_marks: Option<Noticeable>,
    pub refresh: RefreshInterval,
    pub history_window: HistoryWindow,
    pub on_battery: OnBattery,
    pub recheck: Recheck,
    pub shared_matching: SharedMatching,
    pub content_breakdown: ContentBreakdown,
    pub traces: Traces,
    pub system_update: UpdateSpeed,
    pub cpu_update: UpdateSpeed,
    pub network_update: UpdateSpeed,
    pub disk_update: UpdateSpeed,
    pub file_period: FilePeriod,
    pub file_group_by_path: Switch,
    pub gpu_update: UpdateSpeed,
    pub npu_update: UpdateSpeed,
    pub bluetooth_update: UpdateSpeed,
    pub power_update: UpdateSpeed,
    pub toolbar_position: ToolbarPosition,
    pub toolbar_buttons: ToolbarButtons,
    pub toolbar_usage: ToolbarUsage,
    pub meter_color: MeterColor,
    pub figure_outline: FigureOutline,
    pub theme: ThemeChoice,
    pub language: tr::Language,
    /// Show the Type column in Applications and Processes.
    pub type_column: Switch,
    pub user_column: Switch,
    pub exited_ancestors: Switch,
    pub cache_misses: Switch,
    /// Totals in the headers of Applications and Processes tables.
    pub totals: Switch,
    /// Show Processes on the toolbar instead of inside Applications.
    pub processes_tab: Switch,
    /// Applications › Summary's figures shaded by their share of the column's largest.
    pub shading: Switch,
    /// The Applications detail panel's width as a share of the page's, as
    /// last dragged; `None` until it is (its usual width in pixels).
    pub detail_share: Option<f32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            uncertainty_marks: Some(Noticeable::default()),
            // Memory use changes slowly; seconds-old figures are fine and every scan
            // costs CPU time, which matters most on battery.
            refresh: RefreshInterval::Seconds15,
            history_window: HistoryWindow::Fifteen,
            on_battery: OnBattery::ManualOnly,
            recheck: Recheck::Never,
            shared_matching: SharedMatching::Contents,
            content_breakdown: ContentBreakdown::On,
            // Measured at most 32 ms of CPU per second under a flood of 194,000
            // datagrams per second, ~0 with ordinary traffic; see PROJECT.md.
            traces: Traces::Always,
            system_update: UpdateSpeed::Normal,
            cpu_update: UpdateSpeed::Normal,
            network_update: UpdateSpeed::Normal,
            disk_update: UpdateSpeed::Normal,
            file_period: FilePeriod::Minute,
            file_group_by_path: Switch::Off,
            gpu_update: UpdateSpeed::Normal,
            npu_update: UpdateSpeed::Normal,
            bluetooth_update: UpdateSpeed::Normal,
            power_update: UpdateSpeed::Normal,
            toolbar_position: ToolbarPosition::Top,
            toolbar_buttons: ToolbarButtons::ShortText,
            toolbar_usage: ToolbarUsage::NextLine,
            meter_color: MeterColor::Usage,
            figure_outline: FigureOutline::Off,
            theme: ThemeChoice::System,
            language: tr::Language::default(),
            processes_tab: Switch::Off,
            type_column: Switch::On,
            user_column: Switch::On,
            exited_ancestors: Switch::Off,
            cache_misses: Switch::Off,
            totals: Switch::On,
            shading: Switch::On,
            detail_share: None,
        }
    }
}

impl Global for Settings {}

impl Settings {
    /// The saved settings, or the defaults when there are none or they cannot be
    /// read.
    pub fn load() -> Self {
        let Some(path) = file_path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = file_path().context("APPDATA is not set")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        std::fs::write(&path, self.format())
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// When the Applications view scans by itself, given the power source.
    pub fn applications_schedule(&self, power: PowerSource) -> Schedule {
        match (power, self.on_battery) {
            (PowerSource::Battery, OnBattery::ManualOnly) => Schedule::Manual,
            _ => self.refresh.schedule(),
        }
    }

    /// Unknown keys and malformed values are ignored, keeping the defaults.
    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        let mut marks_on = true;
        let mut marks = Noticeable::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let number = value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.);
            match (key.trim(), number) {
                (MARKS_KEY, _) => marks_on = value != "off",
                (PERCENT_KEY, Some(percent)) => marks.fraction = percent / 100.,
                (MIB_KEY, Some(mib)) => marks.min_bytes = (mib * MIB) as u64,
                (REFRESH_KEY, _) => parse_into(&mut settings.refresh, value),
                (ON_BATTERY_KEY, _) => parse_into(&mut settings.on_battery, value),
                (RECHECK_KEY, _) => parse_into(&mut settings.recheck, value),
                (MATCHING_KEY, _) => parse_into(&mut settings.shared_matching, value),
                (BREAKDOWN_KEY, _) => parse_into(&mut settings.content_breakdown, value),
                (TRACES_KEY | OLD_TRACES_KEY, _) => parse_into(&mut settings.traces, value),
                (SYSTEM_UPDATE_KEY, _) => parse_into(&mut settings.system_update, value),
                (CPU_UPDATE_KEY, _) => parse_into(&mut settings.cpu_update, value),
                (NETWORK_UPDATE_KEY, _) => parse_into(&mut settings.network_update, value),
                (DISK_UPDATE_KEY, _) => parse_into(&mut settings.disk_update, value),
                (FILE_PERIOD_KEY, _) => parse_into(&mut settings.file_period, value),
                (FILE_GROUP_KEY, _) => parse_into(&mut settings.file_group_by_path, value),
                (GPU_UPDATE_KEY, _) => parse_into(&mut settings.gpu_update, value),
                (NPU_UPDATE_KEY, _) => parse_into(&mut settings.npu_update, value),
                (BLUETOOTH_UPDATE_KEY, _) => parse_into(&mut settings.bluetooth_update, value),
                (POWER_UPDATE_KEY, _) => parse_into(&mut settings.power_update, value),
                (TOOLBAR_POSITION_KEY, _) => parse_into(&mut settings.toolbar_position, value),
                (TOOLBAR_BUTTONS_KEY, _) => parse_into(&mut settings.toolbar_buttons, value),
                (TOOLBAR_USAGE_KEY, _) => parse_into(&mut settings.toolbar_usage, value),
                (METER_COLOR_KEY, _) => parse_into(&mut settings.meter_color, value),
                (OUTLINE_KEY, _) => parse_into(&mut settings.figure_outline, value),
                (LANGUAGE_KEY, _) => settings.language = tr::Language::parse(value),
                (THEME_KEY, _) => parse_into(&mut settings.theme, value),
                (PROCESSES_TAB_KEY, _) => parse_into(&mut settings.processes_tab, value),
                (TYPE_COLUMN_KEY, _) => parse_into(&mut settings.type_column, value),
                (EXITED_ANCESTORS_KEY, _) => parse_into(&mut settings.exited_ancestors, value),
                (USER_COLUMN_KEY, _) => parse_into(&mut settings.user_column, value),
                (CACHE_MISSES_KEY, _) => parse_into(&mut settings.cache_misses, value),
                (HISTORY_KEY, _) => parse_into(&mut settings.history_window, value),
                (TOTALS_KEY, _) => parse_into(&mut settings.totals, value),
                (SHADING_KEY, _) => parse_into(&mut settings.shading, value),
                (DETAIL_KEY, Some(percent)) if percent > 0. && percent < 100. => {
                    settings.detail_share = Some((percent / 100.) as f32);
                }
                _ => {}
            }
        }
        settings.uncertainty_marks = marks_on.then_some(marks);
        settings
    }

    fn format(&self) -> String {
        // Thresholds are kept when marks are off, so turning them on restores them.
        let marks = self.uncertainty_marks.unwrap_or_default();
        format!(
            "# RWPI settings\n\
             {MARKS_KEY} = {}\n\
             {PERCENT_KEY} = {}\n\
             {MIB_KEY} = {}\n\
             {REFRESH_KEY} = {}\n\
             {HISTORY_KEY} = {}\n\
             {ON_BATTERY_KEY} = {}\n\
             {RECHECK_KEY} = {}\n\
             {MATCHING_KEY} = {}\n\
             {BREAKDOWN_KEY} = {}\n\
             {TRACES_KEY} = {}\n\
             {SYSTEM_UPDATE_KEY} = {}\n\
             {CPU_UPDATE_KEY} = {}\n\
             {NETWORK_UPDATE_KEY} = {}\n\
             {DISK_UPDATE_KEY} = {}\n\
             {FILE_PERIOD_KEY} = {}\n\
             {FILE_GROUP_KEY} = {}\n\
             {GPU_UPDATE_KEY} = {}\n\
             {NPU_UPDATE_KEY} = {}\n\
             {BLUETOOTH_UPDATE_KEY} = {}\n\
             {POWER_UPDATE_KEY} = {}\n\
             {TOOLBAR_POSITION_KEY} = {}\n\
             {TOOLBAR_BUTTONS_KEY} = {}\n\
             {TOOLBAR_USAGE_KEY} = {}\n\
             {METER_COLOR_KEY} = {}\n\
             {OUTLINE_KEY} = {}\n\
             {LANGUAGE_KEY} = {}\n\
             {THEME_KEY} = {}\n\
             {PROCESSES_TAB_KEY} = {}\n\
             {TYPE_COLUMN_KEY} = {}\n\
             {EXITED_ANCESTORS_KEY} = {}\n\
             {USER_COLUMN_KEY} = {}\n\
             {CACHE_MISSES_KEY} = {}\n\
             {TOTALS_KEY} = {}\n\
             {SHADING_KEY} = {}\n\
             {DETAIL_KEY} = {}\n",
            if self.uncertainty_marks.is_some() {
                "on"
            } else {
                "off"
            },
            marks.fraction * 100.,
            marks.min_bytes as f64 / MIB,
            self.refresh.key(),
            self.history_window.key(),
            self.on_battery.key(),
            self.recheck.key(),
            self.shared_matching.key(),
            self.content_breakdown.key(),
            self.traces.key(),
            self.system_update.key(),
            self.cpu_update.key(),
            self.network_update.key(),
            self.disk_update.key(),
            self.file_period.key(),
            self.file_group_by_path.key(),
            self.gpu_update.key(),
            self.npu_update.key(),
            self.bluetooth_update.key(),
            self.power_update.key(),
            self.toolbar_position.key(),
            self.toolbar_buttons.key(),
            self.toolbar_usage.key(),
            self.meter_color.key(),
            self.figure_outline.key(),
            self.language.key(),
            self.theme.key(),
            self.processes_tab.key(),
            self.type_column.key(),
            self.exited_ancestors.key(),
            self.user_column.key(),
            self.cache_misses.key(),
            self.totals.key(),
            self.shading.key(),
            self.detail_share
                .map_or_else(|| "default".to_string(), |s| (s * 100.).to_string()),
        )
    }
}

/// Sets `setting` from `key` if it names one of its values.
fn parse_into<C: Choice>(setting: &mut C, key: &str) {
    if let Some(value) = C::parse(key) {
        *setting = value;
    }
}

fn file_path() -> Option<PathBuf> {
    app_data_file("settings.txt")
}

/// A file of RWPI's in the user's roaming application data (`%APPDATA%\RWPI`).
pub fn app_data_file(name: &str) -> Option<PathBuf> {
    let app_data = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(app_data).join("RWPI").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let settings = Settings {
            uncertainty_marks: Some(Noticeable {
                fraction: 0.25,
                min_bytes: 4 << 20,
            }),
            refresh: RefreshInterval::Manual,
            history_window: HistoryWindow::Hour,
            on_battery: OnBattery::AsPluggedIn,
            recheck: Recheck::TenMinutes,
            shared_matching: SharedMatching::SizeOnly,
            content_breakdown: ContentBreakdown::Off,
            traces: Traces::WhileShown,
            system_update: UpdateSpeed::High,
            cpu_update: UpdateSpeed::Low,
            network_update: UpdateSpeed::High,
            disk_update: UpdateSpeed::Low,
            file_period: FilePeriod::SinceClear,
            file_group_by_path: Switch::On,
            gpu_update: UpdateSpeed::Low,
            npu_update: UpdateSpeed::High,
            bluetooth_update: UpdateSpeed::Low,
            power_update: UpdateSpeed::High,
            toolbar_position: ToolbarPosition::Right,
            toolbar_buttons: ToolbarButtons::TextBelow,
            toolbar_usage: ToolbarUsage::Background,
            meter_color: MeterColor::Accent,
            figure_outline: FigureOutline::On,
            theme: ThemeChoice::Light,
            language: tr::Language::parse("sr-Cyrl-RS"),
            processes_tab: Switch::On,
            type_column: Switch::Off,
            user_column: Switch::Off,
            exited_ancestors: Switch::On,
            cache_misses: Switch::On,
            totals: Switch::Off,
            shading: Switch::Off,
            detail_share: Some(0.375),
        };
        assert_eq!(Settings::parse(&settings.format()), settings);
        let off = Settings {
            uncertainty_marks: None,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&off.format()), off);
    }

    #[test]
    fn file_activity_defaults_to_one_minute_and_restores_each_period() {
        assert!(!Settings::parse(
            "file_activity_hide_system = on\nfile_activity_hide_paging = on\n"
        )
        .file_group_by_path
        .is_on());
        for text in [
            "",
            "disk_update = low\n",
            "file_activity_period = invalid\n",
        ] {
            assert_eq!(Settings::parse(text).file_period, FilePeriod::Minute);
        }
        for &file_period in FilePeriod::ALL {
            let settings = Settings {
                file_period,
                ..Settings::default()
            };
            assert_eq!(Settings::parse(&settings.format()).file_period, file_period);
        }
    }

    #[test]
    fn totals_default_to_on_and_respect_a_saved_opt_out() {
        assert!(Settings::parse("").totals.is_on());
        assert!(!Settings::parse("applications_totals = off\n")
            .totals
            .is_on());
    }

    #[test]
    fn reads_the_old_name_of_the_traces_setting() {
        let settings = Settings::parse("applications_network_trace = shown\n");
        assert_eq!(settings.traces, Traces::WhileShown);
    }

    #[test]
    fn keeps_defaults_for_missing_or_malformed_values() {
        assert_eq!(Settings::parse(""), Settings::default());
        let text = "uncertainty_min_percent = lots\nuncertainty_min_mib = -3\nnonsense\n\
                    applications_refresh = 7s\napplications_recheck = sometimes\n\
                    applications_shared_matching = maybe\n";
        assert_eq!(Settings::parse(text), Settings::default());
        // The detail panel's share: only between 0 and 100 %.
        for value in ["default", "0", "100", "150", "-20", "wide"] {
            let text = format!("applications_detail_percent = {value}\n");
            assert_eq!(Settings::parse(&text).detail_share, None, "{value}");
        }
        let text = "applications_detail_percent = 40\n";
        assert_eq!(Settings::parse(text).detail_share, Some(0.4));
    }

    #[test]
    fn every_choice_round_trips() {
        fn check<C: Choice + std::fmt::Debug>() {
            for &c in C::ALL {
                assert_eq!(C::parse(c.key()), Some(c));
            }
        }
        check::<RefreshInterval>();
        check::<HistoryWindow>();
        check::<FilePeriod>();
        check::<OnBattery>();
        check::<Recheck>();
        check::<SharedMatching>();
        check::<ContentBreakdown>();
        check::<Traces>();
        check::<UpdateSpeed>();
        check::<ToolbarPosition>();
        check::<ToolbarButtons>();
        check::<ToolbarUsage>();
        check::<ThemeChoice>();
        check::<MeterColor>();
        check::<FigureOutline>();
        check::<Switch>();
    }

    #[test]
    fn theme_follows_the_system_only_when_asked() {
        for system in [Mode::Dark, Mode::Light] {
            assert_eq!(ThemeChoice::System.mode(system), system);
            assert_eq!(ThemeChoice::Dark.mode(system), Mode::Dark);
            assert_eq!(ThemeChoice::Light.mode(system), Mode::Light);
        }
        assert_eq!(Settings::default().theme, ThemeChoice::System);
    }

    #[test]
    fn battery_can_switch_to_manual_refresh() {
        let mut s = Settings {
            refresh: RefreshInterval::Seconds5,
            on_battery: OnBattery::ManualOnly,
            ..Settings::default()
        };
        let every_5s = Schedule::Every(Duration::from_secs(5));
        assert_eq!(s.applications_schedule(PowerSource::Plugged), every_5s);
        assert_eq!(
            s.applications_schedule(PowerSource::Battery),
            Schedule::Manual
        );
        s.on_battery = OnBattery::AsPluggedIn;
        assert_eq!(s.applications_schedule(PowerSource::Battery), every_5s);
        s.refresh = RefreshInterval::Manual;
        assert_eq!(
            s.applications_schedule(PowerSource::Plugged),
            Schedule::Manual
        );
    }

    #[test]
    fn scan_detail_follows_the_settings() {
        let mut s = Settings::default();
        assert_eq!(s.scan_detail(), ScanDetail::default());
        s.shared_matching = SharedMatching::SizeOnly;
        s.content_breakdown = ContentBreakdown::Off;
        assert_eq!(
            s.scan_detail(),
            ScanDetail {
                match_contents: false,
                classify_private: false
            }
        );
    }
}
