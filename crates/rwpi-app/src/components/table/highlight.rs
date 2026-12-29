//! Search matches use byte ranges in the original text, as required by GPUI.
use std::ops::Range;

use gpui::{rgb, AnyElement, HighlightStyle, IntoElement, SharedString, StyledText};

use crate::theme;

/// The caller uses the same trimmed, lowercase query as the row filter.
pub fn ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower = text.to_lowercase();
    let mut hits: Vec<_> = lower
        .match_indices(query)
        .map(|(start, hit)| start..start + hit.len())
        .collect();
    if text.is_ascii() || hits.is_empty() {
        return hits;
    }

    // Lowercasing can expand a character (İ) or change its byte length (K).
    // Map both edges back to whole characters, even for a partial expansion.
    let mut source = Vec::with_capacity(lower.len());
    for (start, ch) in text.char_indices() {
        let len = ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        source.extend(std::iter::repeat_n(start..start + ch.len_utf8(), len));
    }
    for hit in &mut hits {
        *hit = source[hit.start].start..source[hit.end - 1].end;
    }
    hits
}

pub fn text(value: impl Into<SharedString>, query: &str) -> AnyElement {
    let value = value.into();
    let hits = ranges(&value, query);
    marked(value, hits)
}

/// A group can match through a child or a path that's absent from the name
/// column. Show a short excerpt from that field only when the name misses.
pub fn name<'a>(name: &str, query: &str, context: impl FnOnce() -> Option<&'a str>) -> AnyElement {
    let hits = ranges(name, query);
    if query.is_empty() || !hits.is_empty() {
        return marked(name.to_owned(), hits);
    }
    if let Some(excerpt) = context().and_then(|s| excerpt(s, query)) {
        return text(format!("{name} · {excerpt}"), query);
    }
    marked(name.to_owned(), hits)
}

fn excerpt(text: &str, query: &str) -> Option<String> {
    let hit = ranges(text, query).into_iter().next()?;
    let start = text[..hit.start]
        .char_indices()
        .rev()
        .nth(7)
        .map_or(0, |(i, _)| i);
    let end = text[hit.end..]
        .char_indices()
        .nth(12)
        .map_or(text.len(), |(i, _)| hit.end + i);
    let prefix = if start == 0 { "" } else { "…" };
    let suffix = if end == text.len() { "" } else { "…" };
    Some(format!("{prefix}{}{suffix}", &text[start..end]))
}

pub fn marked(value: impl Into<SharedString>, hits: Vec<Range<usize>>) -> AnyElement {
    let value = value.into();
    if hits.is_empty() {
        return value.into_any_element();
    }
    let style = HighlightStyle {
        background_color: Some(rgb(theme::warning()).into()),
        color: Some(rgb(theme::background()).into()),
        ..Default::default()
    };
    StyledText::new(value)
        .with_highlights(hits.into_iter().map(|range| (range, style)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matched<'a>(text: &'a str, query: &str) -> Vec<&'a str> {
        ranges(text, query).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn preserves_spelling_and_repeated_matches() {
        assert_eq!(matched(r"D:\Tools\tools.exe", "tools"), ["Tools", "tools"]);
        assert!(matched("Tools", "").is_empty());
        assert!(matched("Tools", "toolbox").is_empty());
    }

    #[test]
    fn hidden_match_context_keeps_original_text_around_the_hit() {
        assert_eq!(excerpt("Worker.exe", "work").as_deref(), Some("Worker.exe"));
        let path = r"C:\Users\Example\Tést\long file name.exe";
        let result = excerpt(path, "tést").unwrap();
        assert!(result.starts_with('…') && result.ends_with('…'));
        assert!(result.contains(r"\Tést\"));
        assert_eq!(excerpt(path, "absent"), None);
    }

    #[test]
    fn case_changes_keep_original_character_boundaries() {
        assert_eq!(
            matched("İmage Kernel KERNEL", "kernel"),
            ["Kernel", "KERNEL"]
        );
        assert_eq!(matched("İstanbul", "i"), ["İ"]);
        assert_eq!(matched("Δοκιμή ΤΕΣΤ", "τεστ"), ["ΤΕΣΤ"]);
        assert_eq!(matched("🗂 TéSt", "tést"), ["TéSt"]);
    }
}
