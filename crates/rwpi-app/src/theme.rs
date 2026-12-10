//! Colors, spacing and typography constants.

pub const BACKGROUND: u32 = 0x1e1e2e;
/// Toolbar and inset controls (segmented toggles, notices).
pub const CHROME: u32 = 0x181825;
pub const PANEL: u32 = 0x252536;
pub const BORDER: u32 = 0x313244;
/// Background of the selected row.
pub const SELECTED: u32 = 0x2e3050;
/// Unfilled part of bars and meters.
pub const TRACK: u32 = 0x45475a;
pub const TEXT: u32 = 0xcdd6f4;
pub const TEXT_MUTED: u32 = 0x9399b2;
/// Marks the active tab.
pub const ACCENT: u32 = 0x338ced;
/// Meter behind a tab's live figure (the CPU tab's load). Opaque, so it looks the
/// same on every tab background, and dark enough that `TEXT` on it keeps ~5.4:1
/// contrast.
pub const TAB_METER: u32 = 0x2d5287;
/// Unfilled part of a tab's meter: lighter than every tab background (toolbar,
/// selected, hovered) so the empty share shows, darker and greyer than the fill,
/// `TEXT` on it ~8.6:1.
pub const TAB_METER_TRACK: u32 = 0x313244;
/// Status: something is in a good state (e.g. running elevated).
pub const GOOD: u32 = 0x40c463;
/// Status: something needs attention (e.g. not running elevated).
pub const BAD: u32 = 0xe5484d;

/// Categorical series colours, assigned in this order. Validated for colour-vision
/// deficiency separation and contrast against `BACKGROUND` and `PANEL`.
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

/// Application kinds (icon tiles in the Applications view). Applications, the
/// common case, stay neutral; the others use `SERIES` hues that stay apart under
/// colour-vision deficiencies.
pub const KIND_APP: u32 = TEXT;
pub const KIND_SERVICE: u32 = SERIES[2];
pub const KIND_WINDOWS: u32 = SERIES[0];
pub const KIND_KERNEL: u32 = SERIES[4];
/// Alpha of the tinted tile behind a kind icon.
pub const KIND_TILE_ALPHA: u32 = 0x33;

/// GPU and NPU memory in RAM: a deep purple, apart from its neighbours in the RAM
/// bar (orange, aqua) and the Applications memory bars (orange, blue; lavender
/// `SERIES[6]` is lighter and bluer), dark enough for `ON_SERIES` text.
pub const GRAPHICS_MEMORY: u32 = 0x7f3f98;
