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

/// Application kinds (icon tiles in the Applications view). Applications, the
/// common case, stay neutral; the others use `SERIES` hues that stay apart under
/// colour-vision deficiencies.
pub const KIND_APP: u32 = TEXT;
pub const KIND_SERVICE: u32 = SERIES[2];
pub const KIND_WINDOWS: u32 = SERIES[0];
pub const KIND_KERNEL: u32 = SERIES[4];
/// Alpha of the tinted tile behind a kind icon.
pub const KIND_TILE_ALPHA: u32 = 0x33;
