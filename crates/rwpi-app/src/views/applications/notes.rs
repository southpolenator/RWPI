//! The footer's notes: what the figures cover, warnings and legends. Open, the
//! footer shows each in full; closed, one line of their short forms, each in
//! full in its tooltip, so the table keeps its height.

use gpui::{Div, SharedString};

use crate::components::widgets::muted;

/// What a note is, which decides where its short form goes on the closed
/// footer's line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoteKind {
    /// What the figures cover: "ⓘ" and its short form, on the left.
    Info,
    /// Something is missing or estimated, often with a link: a chip on the
    /// right that opens the footer.
    Warning,
    /// The bars' colours: as they are, at the end.
    Legend,
}

pub(super) struct Note {
    pub(super) kind: NoteKind,
    /// The note in full, for the open footer.
    pub(super) full: Div,
    /// The closed footer's text (not used for a legend).
    pub(super) short: SharedString,
    /// The note's text in full, for the short form's tooltip.
    pub(super) text: SharedString,
}

impl Note {
    /// A muted line of text.
    pub(super) fn info(text: impl Into<SharedString>, short: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self {
            kind: NoteKind::Info,
            full: muted(text.clone()),
            short: short.into(),
            text,
        }
    }

    /// A notice, drawn as `full` (it may hold a link), whose text is `text`.
    pub(super) fn warning(
        full: Div,
        text: impl Into<SharedString>,
        short: impl Into<SharedString>,
    ) -> Self {
        Self {
            kind: NoteKind::Warning,
            full,
            short: short.into(),
            text: text.into(),
        }
    }

    /// The bars' colours.
    pub(super) fn legend(items: &[(&'static str, u32)]) -> Self {
        Self {
            kind: NoteKind::Legend,
            full: super::legend(items),
            short: SharedString::default(),
            text: SharedString::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use rwpi_data::model::app_cpu::{AppsCpu, SystemCpu};

    use super::*;

    /// Closed, the processor line is its busy share; the rest is in the tooltip.
    #[test]
    fn the_processor_line_closes_to_how_busy_they_were() {
        let cpu = AppsCpu {
            system: SystemCpu {
                busy: 0.24,
                interrupt: 0.01,
                dpc: 0.02,
                unattributed: 0.0,
            },
            ..Default::default()
        };
        let note = super::super::cpu::system_line(&cpu);
        assert_eq!(note.kind, NoteKind::Info);
        assert_eq!(note.short, "Processors 24.0% busy");
        assert!(note.text.starts_with("Processors 24.0% busy: processes"));
        assert!(note.text.contains("DPCs 2.0%"), "{}", note.text);
    }

    #[test]
    fn notes_keep_their_text_for_the_tooltip() {
        let info = Note::info("The whole explanation.", "Short");
        assert_eq!(
            (info.kind, &*info.text, &*info.short),
            (NoteKind::Info, "The whole explanation.", "Short")
        );
        let warning = Note::warning(muted("drawn"), "Needs rights.", "Rights");
        assert_eq!(
            (warning.kind, &*warning.text),
            (NoteKind::Warning, "Needs rights.")
        );
        assert_eq!(Note::legend(&[("Read", 0)]).kind, NoteKind::Legend);
    }
}
