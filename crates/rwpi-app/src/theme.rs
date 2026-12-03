//! Colors, spacing and typography constants.

pub const BACKGROUND: u32 = 0x1e1e2e;
pub const SIDEBAR: u32 = 0x181825;
pub const PANEL: u32 = 0x252536;
pub const BORDER: u32 = 0x313244;
/// Unfilled part of bars and meters.
pub const TRACK: u32 = 0x45475a;
pub const TEXT: u32 = 0xcdd6f4;
pub const TEXT_MUTED: u32 = 0x9399b2;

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
