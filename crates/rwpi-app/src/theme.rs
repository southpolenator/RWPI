//! Colors, spacing and typography constants.
//!
//! The neutral colours (backgrounds, borders, text, status) come in a dark and a
//! light palette; the functions below return the current one's, so a render
//! picks up a switch (`apply`) without anything else changing. Series colours
//! are the same in both: they are mid-tones, legible on either background, and
//! carry `ON_SERIES` text.

use std::sync::atomic::{AtomicU8, Ordering};

/// Which palette the app is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

impl Mode {
    pub fn is_dark(self) -> bool {
        self == Self::Dark
    }
}

impl From<gpui::WindowAppearance> for Mode {
    fn from(appearance: gpui::WindowAppearance) -> Self {
        match appearance {
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => Self::Dark,
            gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => Self::Light,
        }
    }
}

struct Palette {
    background: u32,
    chrome: u32,
    panel: u32,
    border: u32,
    selected: u32,
    track: u32,
    text: u32,
    text_muted: u32,
    accent: u32,
    tab_meter: u32,
    tab_meter_track: u32,
    good: u32,
    bad: u32,
    warning: u32,
    /// Colours of a tab's meter by its fill (`meter_color`), at rising shares.
    meter_stops: [(f32, u32); 4],
    /// Outline around text on a meter: the opposite of `text`.
    outline: u32,
}

/// Task Manager's dark look (Windows 11): near-black neutral greys without a
/// tint, white text, light grey secondary text.
const DARK: Palette = Palette {
    background: 0x191919,
    chrome: 0x202020,
    panel: 0x242424,
    border: 0x363636,
    selected: 0x343434,
    track: 0x484848,
    text: 0xffffff,
    text_muted: 0xc5c5c5,
    accent: 0x338ced,
    // `text` on it ~9:1.
    tab_meter: 0x264a7a,
    // Lighter than every tab background (chrome, background, panel).
    tab_meter_track: 0x383838,
    good: 0x40c463,
    bad: 0xe5484d,
    warning: 0xe5a50a,
    // Deep enough for white `text` (>= 4.5:1) all the way.
    meter_stops: [
        (0.0, 0x217a3c),  // green
        (0.5, 0x8a6d00),  // amber
        (0.75, 0xb04a16), // orange
        (1.0, 0xb3262d),  // red
    ],
    outline: 0x000000,
};

/// Windows 11's light look: white panels on light grey, near-black text, the
/// status colours of WinUI's light theme (dark enough for text on white).
const LIGHT: Palette = Palette {
    background: 0xf3f3f3,
    chrome: 0xebebeb,
    panel: 0xfbfbfb,
    border: 0xdcdcdc,
    selected: 0xe3e3e3,
    track: 0xd0d0d0,
    text: 0x1a1a1a,
    text_muted: 0x5c5c5c,
    // `ON_SERIES` (white) on it ~5:1.
    accent: 0x0f6cbd,
    // `text` on it ~13:1, `text_muted` ~5:1.
    tab_meter: 0xc6ddf7,
    // Darker than every tab background (chrome, background, panel).
    tab_meter_track: 0xdedede,
    good: 0x0f7b0f,
    bad: 0xc42b1c,
    warning: 0x9d5d00,
    // Light enough for near-black `text` (>= 7:1) all the way.
    meter_stops: [
        (0.0, 0xa6e0b4),  // green
        (0.5, 0xf3d77a),  // yellow
        (0.75, 0xf7b27f), // orange
        (1.0, 0xf29a96),  // red
    ],
    outline: 0xffffff,
};

/// The applied mode: 0 none yet, else `Mode as u8 + 1`.
static CURRENT: AtomicU8 = AtomicU8::new(0);

fn current() -> Option<Mode> {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Some(Mode::Dark),
        2 => Some(Mode::Light),
        _ => None,
    }
}

fn palette() -> &'static Palette {
    match mode() {
        Mode::Dark => &DARK,
        Mode::Light => &LIGHT,
    }
}

pub fn background() -> u32 {
    palette().background
}
/// Toolbar and inset controls (segmented toggles, notices).
pub fn chrome() -> u32 {
    palette().chrome
}
pub fn panel() -> u32 {
    palette().panel
}
pub fn border() -> u32 {
    palette().border
}
/// Background of the selected row.
pub fn selected() -> u32 {
    palette().selected
}
/// Unfilled part of bars and meters.
pub fn track() -> u32 {
    palette().track
}
pub fn text() -> u32 {
    palette().text
}
pub fn text_muted() -> u32 {
    palette().text_muted
}
/// Marks the active tab.
pub fn accent() -> u32 {
    palette().accent
}
/// Meter behind a tab's live figure (the CPU tab's load). Opaque, so it looks the
/// same on every tab background, with `text` on it legible.
pub fn tab_meter() -> u32 {
    palette().tab_meter
}
/// Unfilled part of a tab's meter: set apart from every tab background (toolbar,
/// selected, hovered) so the empty share shows, greyer than the fill.
pub fn tab_meter_track() -> u32 {
    palette().tab_meter_track
}
/// Status: something is in a good state (e.g. running elevated).
pub fn good() -> u32 {
    palette().good
}
/// Status: something needs attention (e.g. not running elevated).
pub fn bad() -> u32 {
    palette().bad
}
/// Calls attention without alarm: running on battery, figures that are lower bounds.
pub fn warning() -> u32 {
    palette().warning
}

/// Colour of a tab's meter filled to `share` (0 to 1) when it is coloured by
/// usage: green when idle, through yellow and orange, red when full; between
/// two stops, mixed in proportion. The whole fill takes this one colour.
pub fn meter_color(share: f32) -> u32 {
    palette().meter_color(share)
}

impl Palette {
    fn meter_color(&self, share: f32) -> u32 {
        let stops = &self.meter_stops;
        let share = share.clamp(0., 1.);
        let upper = stops
            .iter()
            .position(|&(at, _)| at >= share)
            .unwrap_or(stops.len() - 1)
            .max(1);
        let ((from, a), (to, b)) = (stops[upper - 1], stops[upper]);
        mix(a, b, (share - from) / (to - from))
    }
}

/// Outline drawn around text on a meter, so it stands out on any fill.
pub fn text_outline() -> u32 {
    palette().outline
}

/// `a` and `b` mixed: `amount` 0 gives `a`, 1 gives `b`.
fn mix(a: u32, b: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((a + (b - a) * amount.clamp(0., 1.)).round() as u32).min(255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Draws the app with `mode`'s palette from the next frame on: dresses
/// gpui-component's controls to match and redraws every window. Does nothing
/// if `mode` is already applied. Whether it changed the palette.
pub fn apply(mode: Mode, cx: &mut gpui::App) -> bool {
    if current() == Some(mode) {
        return false;
    }
    CURRENT.store(mode as u8 + 1, Ordering::Relaxed);
    init_components(mode, cx);
    cx.refresh_windows();
    true
}

/// The palette the app is drawn with.
pub fn mode() -> Mode {
    current().unwrap_or(Mode::Dark)
}

/// Categorical series colours, assigned in this order. Validated for colour-vision
/// deficiency separation and contrast against the dark palette's `background` and `panel`.
pub const SERIES: [u32; 7] = [
    0x338ced, // blue
    0xe76624, // orange
    0x00a888, // aqua
    0xd28e05, // yellow
    0xe24d8b, // magenta
    0x0aac23, // green
    0x9887ef, // violet
];
/// Text on a `SERIES` colour.
pub const ON_SERIES: u32 = 0xffffff;

/// `color` mixed with white: `amount` 0 keeps it, 1 gives white. Secondary text on a
/// `SERIES` colour uses a tint of that colour.
pub fn tint(color: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let c = ((color >> shift) & 0xff) as f32;
        ((c + (255. - c) * amount).round() as u32).min(255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Whether `color` is light enough that `ON_SERIES` (white) text on it is hard
/// to read, so text on it takes the palette's dark text instead: the light
/// palette's neutral greys, not any `SERIES` colour.
pub fn is_light(color: u32) -> bool {
    luminance(color) > 0.5
}

/// Relative luminance (WCAG) of an sRGB colour, 0 (black) to 1 (white).
fn luminance(color: u32) -> f64 {
    let channel = |shift: u32| {
        let v = f64::from((color >> shift) & 0xff) / 255.;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// Application kinds (icon tiles in the Applications view). Applications, the
/// common case, stay neutral; the others use `SERIES` hues that stay apart under
/// colour-vision deficiencies.
pub fn kind_app() -> u32 {
    text()
}
pub const KIND_SERVICE: u32 = SERIES[2];
pub const KIND_WINDOWS: u32 = SERIES[0];
pub const KIND_KERNEL: u32 = SERIES[4];
/// Alpha of the tinted tile behind a kind icon.
pub const KIND_TILE_ALPHA: u32 = 0x33;

/// GPU and NPU memory in RAM: a deep purple, apart from its neighbours in the RAM
/// bar (orange, aqua) and the Applications memory bars (orange, blue; lavender
/// `SERIES[6]` is lighter and bluer), dark enough for `ON_SERIES` text.
pub const GRAPHICS_MEMORY: u32 = 0x7f3f98;

/// Dresses gpui-component's controls (inputs, menus, tabs, tables) in the current
/// colours, so they look like the rest of the app.
fn init_components(mode: Mode, cx: &mut gpui::App) {
    use gpui::{rgb, Hsla};
    use gpui_component::{Theme, ThemeMode};

    let c = |hex: u32| -> Hsla { rgb(hex).into() };
    let mode = match mode {
        Mode::Dark => ThemeMode::Dark,
        Mode::Light => ThemeMode::Light,
    };
    Theme::change(mode, None, cx);
    Theme::update(cx, |theme| {
        let t = &mut theme.colors;
        t.background = c(background());
        t.foreground = c(text());
        t.border = c(border());
        t.input = c(border());
        t.ring = c(accent());
        t.caret = c(text());
        t.selection = c(accent()).opacity(0.4);
        t.muted = c(chrome());
        t.muted_foreground = c(text_muted());
        t.accent = c(panel());
        t.accent_foreground = c(text());
        t.primary = c(accent());
        t.primary_hover = c(accent()).opacity(0.9);
        t.primary_active = c(accent()).opacity(0.8);
        t.primary_foreground = c(ON_SERIES);
        t.secondary = c(chrome());
        t.secondary_hover = c(panel());
        t.secondary_active = c(selected());
        t.secondary_foreground = c(text());
        t.popover = c(chrome());
        t.popover_foreground = c(text());
        t.list = c(chrome());
        t.list_hover = c(panel());
        t.list_active = c(selected());
        t.list_active_border = c(selected());
        t.tab_bar = c(panel());
        t.tab_bar_segmented = c(chrome());
        t.tab = c(panel());
        t.tab_active = c(panel());
        t.tab_foreground = c(text_muted());
        t.tab_active_foreground = c(text());
        t.table = c(panel());
        t.table_even = c(panel());
        t.table_head = c(panel());
        t.table_head_foreground = c(text_muted());
        t.table_hover = c(chrome());
        t.table_active = c(selected());
        t.table_active_border = c(selected());
        t.table_row_border = c(border());
        t.table_foot = c(chrome());
        t.table_foot_foreground = c(text_muted());
        t.scrollbar = gpui::transparent_black();
        t.scrollbar_thumb = c(track());
        t.scrollbar_thumb_hover = c(text_muted());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast ratio of two colours.
    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_legible_on_every_background_of_both_palettes() {
        for p in [&DARK, &LIGHT] {
            for bg in [p.background, p.chrome, p.panel, p.selected, p.tab_meter] {
                assert!(contrast(p.text, bg) >= 7., "text on {bg:06x}");
                assert!(contrast(p.text_muted, bg) >= 4.5, "muted on {bg:06x}");
            }
            assert!(contrast(p.text, p.tab_meter_track) >= 4.5);
            assert!(contrast(ON_SERIES, p.accent) >= 3.);
        }
    }

    #[test]
    fn only_neutral_light_greys_take_dark_text() {
        assert!(SERIES.iter().all(|&c| !is_light(c)));
        assert!(!is_light(GRAPHICS_MEMORY));
        for p in [&DARK, &LIGHT] {
            assert_eq!(is_light(p.track), std::ptr::eq(p, &LIGHT));
        }
    }

    #[test]
    fn usage_meter_runs_through_its_stops_with_legible_text() {
        for p in [&DARK, &LIGHT] {
            let min = if std::ptr::eq(p, &DARK) { 4.5 } else { 7. };
            for i in 0..=100 {
                let share = i as f32 / 100.;
                let c = p.meter_color(share);
                assert!(contrast(p.text, c) >= min, "text on {c:06x} at {share}");
            }
            assert!(contrast(p.outline, p.text) >= 15.);
        }
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(DARK.meter_color(-1.), DARK.meter_stops[0].1);
        assert_eq!(DARK.meter_color(0.5), DARK.meter_stops[1].1);
        assert_eq!(DARK.meter_color(2.), DARK.meter_stops[3].1);
    }

    #[test]
    fn tab_meter_track_stands_out_from_every_tab_background() {
        for p in [&DARK, &LIGHT] {
            for bg in [p.chrome, p.background, p.panel] {
                assert_ne!(p.tab_meter_track, bg);
            }
            // Dark: lighter than all of them; light: darker.
            let brighter = |a: u32, b: u32| (a & 0xff) > (b & 0xff);
            let dark = std::ptr::eq(p, &DARK);
            for bg in [p.chrome, p.background, p.panel] {
                assert_eq!(brighter(p.tab_meter_track, bg), dark);
            }
        }
    }
}
