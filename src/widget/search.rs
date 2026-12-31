//! Shared primitives for wrap-aware substring search inside scrollable
//! bodies. Extracted from the Bulletins detail modal so the Tracer
//! content viewer modal can reuse them verbatim.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme;

/// A substring match in a pre-wrap body. Byte offsets into the specific
/// line (split on `\n`); `line_idx` is the pre-wrap line index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchSpan {
    pub line_idx: usize,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Transient state of an in-progress or committed search.
#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub query: String,
    /// True while the user is still typing the query (`/` just pressed,
    /// `Enter` not yet). Consumes keystrokes as literal text.
    pub input_active: bool,
    /// True once the user pressed `Enter`. `n`/`N` only work in this
    /// state.
    pub committed: bool,
    /// Matches in pre-wrap coordinates, in text order. Recomputed on
    /// every query edit.
    pub matches: Vec<MatchSpan>,
    /// Index into `matches`; `None` when `matches` is empty.
    pub current: Option<usize>,
    /// Set when `current` changes. The renderer takes it once to bring
    /// the match into view, so the user can still scroll away from it.
    pub reveal: bool,
}

impl SearchState {
    /// Store new matches and select the first one.
    pub fn set_matches(&mut self, matches: Vec<MatchSpan>) {
        self.current = (!matches.is_empty()).then_some(0);
        self.matches = matches;
        self.reveal = true;
    }

    /// Store matches for a changed text and keep the selection index
    /// where possible.
    pub fn refresh_matches(&mut self, matches: Vec<MatchSpan>) {
        let last = matches.len().checked_sub(1);
        self.current = last.map(|last| self.current.unwrap_or(0).min(last));
        self.matches = matches;
    }

    /// Select the next match, wrapping around. Needs a committed search.
    pub fn select_next(&mut self) {
        self.step(1);
    }

    /// Select the previous match, wrapping around. Needs a committed search.
    pub fn select_prev(&mut self) {
        self.step(self.matches.len().saturating_sub(1));
    }

    fn step(&mut self, by: usize) {
        if self.committed && !self.matches.is_empty() {
            self.current = Some((self.current.unwrap_or(0) + by) % self.matches.len());
            self.reveal = true;
        }
    }

    /// The selected match.
    pub fn current_match(&self) -> Option<MatchSpan> {
        self.matches.get(self.current?).copied()
    }

    /// The selected match, once after every change of the selection.
    pub fn take_reveal(&mut self) -> Option<MatchSpan> {
        std::mem::take(&mut self.reveal)
            .then(|| self.current_match())
            .flatten()
    }

    /// Highlight for the character at `byte` in line `line_idx`, if a
    /// match covers it.
    pub fn style_at(&self, line_idx: usize, byte: usize) -> Option<Style> {
        let after = self
            .matches
            .partition_point(|m| (m.line_idx, m.byte_start) <= (line_idx, byte));
        let idx = after.checked_sub(1)?;
        let m = self.matches.get(idx)?;
        (m.line_idx == line_idx && byte < m.byte_end).then(|| {
            if self.current == Some(idx) {
                theme::search_match_active()
            } else {
                theme::search_match()
            }
        })
    }
}

/// Render the in-progress search input as `/ {query}_` on the given
/// row. Used by every modal whose footer collapses into a search bar
/// while [`SearchState::input_active`] is set.
pub fn render_search_input(frame: &mut Frame, area: Rect, search: &SearchState) {
    let line = Line::from(vec![
        Span::styled("/ ".to_string(), theme::accent()),
        Span::raw(search.query.clone()),
        Span::styled("_".to_string(), theme::search_cursor()),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// Render a persistent search strip showing `/ {query}_ (n/m)` while
/// the user is typing, and `/ {query} (n/m)` once committed. Returns
/// silently if both `input_active` and `committed` are false. Differs
/// from [`render_search_input`] in that it stays visible after Enter
/// and surfaces the match counter, useful for modals that keep the
/// search reference visible alongside `n`/`N` navigation.
pub fn render_search_strip(frame: &mut Frame, area: Rect, search: &SearchState) {
    if !search.input_active && !search.committed {
        return;
    }
    let match_info = match search.matches.len() {
        0 if search.committed => " (0 matches)".to_string(),
        0 => String::new(),
        n => {
            let more = if n == MAX_MATCHES { "+" } else { "" };
            let current = search.current.map_or(0, |i| i + 1);
            format!(" ({current}/{n}{more})")
        }
    };
    let line = Line::from(vec![
        Span::styled("/", theme::accent()),
        Span::raw(" "),
        Span::raw(search.query.clone()),
        Span::styled(if search.input_active { "_" } else { "" }, theme::accent()),
        Span::styled(match_info, theme::muted()),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// Most matches kept for one search. A short query on a large body can
/// hit on nearly every line, and nobody steps through that many.
pub const MAX_MATCHES: usize = 10_000;

/// Case-insensitive (ASCII), non-overlapping substring search. Returns
/// matches in pre-wrap coordinates. Input is split on `\n` and each line
/// is searched on its own. Empty `query` returns an empty vec.
pub fn compute_matches(body: &str, query: &str) -> Vec<MatchSpan> {
    compute_line_matches(body.split('\n'), query)
}

/// Like [`compute_matches`], for a body that is already split into lines.
/// Stops after [`MAX_MATCHES`].
pub fn compute_line_matches<'a>(
    lines: impl Iterator<Item = &'a str>,
    query: &str,
) -> Vec<MatchSpan> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    let query = query.to_ascii_lowercase();
    let mut lower = String::new();
    for (line_idx, line) in lines.enumerate() {
        lower.clear();
        lower.push_str(line);
        lower.make_ascii_lowercase();
        for (byte_start, hit) in lower.match_indices(&query) {
            out.push(MatchSpan {
                line_idx,
                byte_start,
                byte_end: byte_start + hit.len(),
            });
            if out.len() == MAX_MATCHES {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_returns_no_matches() {
        assert!(compute_matches("anything at all", "").is_empty());
    }

    #[test]
    fn single_line_single_match() {
        let matches = compute_matches("hello world", "world");
        assert_eq!(
            matches,
            vec![MatchSpan {
                line_idx: 0,
                byte_start: 6,
                byte_end: 11
            }]
        );
    }

    #[test]
    fn multiple_matches_across_lines() {
        let body = "foo bar\nbar baz\nqux";
        let matches = compute_matches(body, "bar");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].line_idx, 0);
        assert_eq!(matches[1].line_idx, 1);
    }

    #[test]
    fn overlapping_matches_advance_past_end() {
        // "aaa" search in "aaaa" should yield only one match at 0-3
        // (non-overlapping).
        let matches = compute_matches("aaaa", "aaa");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].byte_start, 0);
        assert_eq!(matches[0].byte_end, 3);
    }

    #[test]
    fn case_insensitive_match() {
        let body = "Error: connection refused\nRetrying ERROR\nerror happens";
        let m = compute_matches(body, "error");
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].line_idx, 0);
        assert_eq!(m[0].byte_start, 0);
        assert_eq!(m[1].line_idx, 1);
        assert_eq!(m[2].line_idx, 2);
    }

    #[test]
    fn non_overlapping_consecutive_matches() {
        // "aaaa" searching "aa" should return two non-overlapping matches.
        let m = compute_matches("aaaa", "aa");
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].byte_start, 0);
        assert_eq!(m[0].byte_end, 2);
        assert_eq!(m[1].byte_start, 2);
        assert_eq!(m[1].byte_end, 4);
    }

    #[test]
    fn matches_are_capped() {
        let m = compute_matches(&"a".repeat(3 * MAX_MATCHES), "a");
        assert_eq!(m.len(), MAX_MATCHES);
    }

    #[test]
    fn style_at_covers_exactly_the_match() {
        let s = SearchState {
            matches: compute_matches("x\nab ab", "ab"),
            current: Some(1),
            ..Default::default()
        };
        assert_eq!(s.style_at(0, 0), None);
        assert_eq!(s.style_at(1, 1), Some(theme::search_match()));
        assert_eq!(s.style_at(1, 2), None);
        assert_eq!(s.style_at(1, 3), Some(theme::search_match_active()));
        assert_eq!(s.style_at(2, 0), None);
    }
}
