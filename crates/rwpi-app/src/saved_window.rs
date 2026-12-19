//! The active screen and placement of the main window when last closed.
//! Each close updates `%APPDATA%\RWPI\window.txt` independently of settings.
//!
//! The position is relative so that the window keeps its place when the
//! display's resolution or scale changed in between; it is then moved and, if
//! need be, shrunk to fit the work area.

use anyhow::Context;
use gpui::{point, px, size, Bounds, Pixels};

use crate::settings::app_data_file;

const FILE_NAME: &str = "window.txt";
const SCREEN_KEY: &str = "screen";
const DISPLAY_KEY: &str = "display";
const STATE_KEY: &str = "state";
const X_KEY: &str = "x_percent";
const Y_KEY: &str = "y_percent";
const WIDTH_KEY: &str = "width";
const HEIGHT_KEY: &str = "height";
/// Smaller saved sizes are ignored, as a hand-edited file could make the window
/// unusable (the restart's placement argument has the same limit).
const MIN_SIDE: f32 = 100.;

#[derive(Debug, Clone, PartialEq)]
pub struct SavedWindow {
    /// Same identifier as the elevated restart uses. Older files omit it.
    pub screen: Option<String>,
    /// The display's identifier (GPUI's display UUID), if known.
    pub display: Option<String>,
    pub maximized: bool,
    /// Top-left corner as a share of the work area's width and height, from its
    /// top-left corner; for a maximized window, that of the bounds it returns to.
    pub x: f32,
    pub y: f32,
    /// Size in logical pixels; for a maximized window, the restored size.
    pub width: f32,
    pub height: f32,
}

impl SavedWindow {
    /// A window at `bounds` on a display whose work area is `work`.
    pub fn of(
        bounds: Bounds<Pixels>,
        maximized: bool,
        work: Bounds<Pixels>,
        display: Option<String>,
        screen: String,
    ) -> Self {
        let share = |offset: Pixels, extent: Pixels| {
            if extent > px(0.) {
                f32::from(offset) / f32::from(extent)
            } else {
                0.
            }
        };
        Self {
            screen: Some(screen),
            display,
            maximized,
            x: share(bounds.origin.x - work.origin.x, work.size.width),
            y: share(bounds.origin.y - work.origin.y, work.size.height),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        }
    }

    /// The window's bounds on a display whose work area is `work`: at the same
    /// share of it, no larger than it and entirely inside it.
    pub fn bounds_in(&self, work: Bounds<Pixels>) -> Bounds<Pixels> {
        let width = px(self.width).min(work.size.width);
        let height = px(self.height).min(work.size.height);
        let place = |start: Pixels, extent: Pixels, share: f32, side: Pixels| {
            (start + extent * share)
                .min(start + extent - side)
                .max(start)
        };
        Bounds::new(
            point(
                place(work.origin.x, work.size.width, self.x, width),
                place(work.origin.y, work.size.height, self.y, height),
            ),
            size(width, height),
        )
    }

    /// The saved window, if there is one and it can be read.
    pub fn load() -> Option<Self> {
        let path = app_data_file(FILE_NAME)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", path.display());
                None
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = app_data_file(FILE_NAME).context("APPDATA is not set")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        std::fs::write(&path, self.format())
            .with_context(|| format!("cannot write {}", path.display()))
    }

    /// `None` unless the state, position and a usable size are all there.
    fn parse(text: &str) -> Option<Self> {
        let mut screen = None;
        let (mut display, mut maximized) = (None, None);
        let (mut x, mut y, mut width, mut height) = (None, None, None, None);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let number = value.parse::<f32>().ok().filter(|n| n.is_finite());
            match key.trim() {
                SCREEN_KEY if !value.is_empty() => screen = Some(value.to_string()),
                DISPLAY_KEY if !value.is_empty() => display = Some(value.to_string()),
                STATE_KEY => {
                    maximized = match value {
                        "maximized" => Some(true),
                        "windowed" => Some(false),
                        _ => None,
                    }
                }
                X_KEY => x = number.map(|n| n / 100.),
                Y_KEY => y = number.map(|n| n / 100.),
                WIDTH_KEY => width = number.filter(|n| *n >= MIN_SIDE),
                HEIGHT_KEY => height = number.filter(|n| *n >= MIN_SIDE),
                _ => {}
            }
        }
        Some(Self {
            screen,
            display,
            maximized: maximized?,
            x: x?,
            y: y?,
            width: width?,
            height: height?,
        })
    }

    fn format(&self) -> String {
        format!(
            "# RWPI main window when last closed\n\
             {SCREEN_KEY} = {}\n\
             {DISPLAY_KEY} = {}\n\
             {STATE_KEY} = {}\n\
             {X_KEY} = {}\n\
             {Y_KEY} = {}\n\
             {WIDTH_KEY} = {}\n\
             {HEIGHT_KEY} = {}\n",
            self.screen.as_deref().unwrap_or(""),
            self.display.as_deref().unwrap_or(""),
            if self.maximized {
                "maximized"
            } else {
                "windowed"
            },
            self.x * 100.,
            self.y * 100.,
            self.width,
            self.height,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn keeps_the_window_at_the_same_share_of_another_work_area() {
        // A secondary display to the left of the primary one.
        let work = bounds(-1920., 0., 1920., 1040.);
        let saved = SavedWindow::of(
            bounds(-1440., 260., 800., 600.),
            false,
            work,
            None,
            "cpu".into(),
        );
        assert_eq!((saved.x, saved.y), (0.25, 0.25));
        assert_eq!(saved.bounds_in(work), bounds(-1440., 260., 800., 600.));
        // The same display at a larger resolution: same share, same size.
        assert_eq!(
            saved.bounds_in(bounds(-2560., 0., 2560., 1400.)),
            bounds(-1920., 350., 800., 600.)
        );
    }

    #[test]
    fn fits_the_window_into_a_smaller_work_area() {
        let saved = SavedWindow {
            screen: None,
            display: None,
            maximized: false,
            x: 0.9,
            y: -0.1,
            width: 1600.,
            height: 900.,
        };
        // Moved back inside, and shrunk where it is larger than the area.
        assert_eq!(
            saved.bounds_in(bounds(0., 0., 1280., 1000.)),
            bounds(0., 0., 1280., 900.)
        );
        assert_eq!(
            saved.bounds_in(bounds(0., 0., 2000., 1000.)),
            bounds(400., 0., 1600., 900.)
        );
    }

    #[test]
    fn round_trips() {
        let saved = SavedWindow {
            screen: Some("processes-applications-cpu".into()),
            display: Some("a6f0c3e2-0000-5000-8000-1234567890ab".into()),
            maximized: true,
            x: 0.125,
            y: 0.5,
            width: 1280.,
            height: 860.,
        };
        assert_eq!(SavedWindow::parse(&saved.format()), Some(saved.clone()));
        let unknown_display = SavedWindow {
            display: None,
            ..saved
        };
        assert_eq!(
            SavedWindow::parse(&unknown_display.format()),
            Some(unknown_display)
        );
    }

    #[test]
    fn ignores_an_incomplete_or_unusable_file() {
        assert_eq!(SavedWindow::parse(""), None);
        let complete = "state = windowed\nx_percent = 10\ny_percent = 10\n";
        for text in [
            format!("{complete}width = 800\n"),
            format!("{complete}width = 800\nheight = 50\n"),
            format!("{complete}width = wide\nheight = 600\n"),
            "state = tiny\nx_percent = 1\ny_percent = 1\nwidth = 800\nheight = 600\n".into(),
        ] {
            assert_eq!(SavedWindow::parse(&text), None, "{text}");
        }
        let legacy = format!("{complete}width = 800\nheight = 600\n");
        let saved = SavedWindow::parse(&legacy).unwrap();
        assert_eq!(saved.screen, None);
        assert_eq!(
            SavedWindow::parse(&format!("{legacy}screen = \n")),
            Some(saved)
        );
    }
}
