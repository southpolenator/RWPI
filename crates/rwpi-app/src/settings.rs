//! User settings, kept as a GPUI global and saved as `key = value` lines in
//! `%APPDATA%\RWPI\settings.txt`.

use std::path::PathBuf;

use anyhow::Context as _;
use gpui::Global;
use rwpi_core::attribution::Noticeable;

const MIB: f64 = (1u64 << 20) as f64;

const MARKS_KEY: &str = "uncertainty_marks";
const PERCENT_KEY: &str = "uncertainty_min_percent";
const MIB_KEY: &str = "uncertainty_min_mib";

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// When values with inferred sharers are marked "*"; `None` never marks them.
    pub uncertainty_marks: Option<Noticeable>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            uncertainty_marks: Some(Noticeable::default()),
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

    /// Unknown keys and malformed values are ignored, keeping the defaults.
    fn parse(text: &str) -> Self {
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
                _ => {}
            }
        }
        Self {
            uncertainty_marks: marks_on.then_some(marks),
        }
    }

    fn format(&self) -> String {
        // Thresholds are kept when marks are off, so turning them on restores them.
        let marks = self.uncertainty_marks.unwrap_or_default();
        format!(
            "# RWPI settings\n\
             {MARKS_KEY} = {}\n\
             {PERCENT_KEY} = {}\n\
             {MIB_KEY} = {}\n",
            if self.uncertainty_marks.is_some() {
                "on"
            } else {
                "off"
            },
            marks.fraction * 100.,
            marks.min_bytes as f64 / MIB,
        )
    }
}

fn file_path() -> Option<PathBuf> {
    let app_data = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(app_data).join("RWPI").join("settings.txt"))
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
        };
        assert_eq!(Settings::parse(&settings.format()), settings);
        let off = Settings {
            uncertainty_marks: None,
        };
        assert_eq!(Settings::parse(&off.format()), off);
    }

    #[test]
    fn keeps_defaults_for_missing_or_malformed_values() {
        assert_eq!(Settings::parse(""), Settings::default());
        let text = "uncertainty_min_percent = lots\nuncertainty_min_mib = -3\nnonsense\n";
        assert_eq!(Settings::parse(text), Settings::default());
    }
}
