//! Top-level screens.
pub mod applications;
pub mod bluetooth;
pub mod cpu;
pub mod disk;
pub mod drivers;
pub mod files;
pub mod gpu;
pub mod kernel_feed;
pub mod memory;
pub mod network;
pub mod npu;
pub mod open_files;
pub mod overview;
pub mod pools;
pub mod ports;
pub mod power;
mod resource;
pub mod service_update;
pub mod settings;

use gpui::{App, Pixels, Size};

/// The smallest page a view can be drawn on. The window's minimum size is made
/// of every view's and the toolbar's (`crate::window_size`), so a view whose
/// look depends on settings returns the size for the current ones.
pub trait MinSize {
    fn min_size(&self, cx: &App) -> Size<Pixels>;
}
