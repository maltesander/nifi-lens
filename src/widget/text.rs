//! Text helpers shared by every view: width-aware truncation, clock
//! times, tab expansion, horizontal clipping and wrapping.
//!
//! All widths are terminal columns, not bytes or chars.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::widget::scroll::VerticalScrollState;
use crate::widget::search::SearchState;

const TAB_STOP: usize = 4;

/// Columns `ch` takes when drawn at column `col`. Control characters
/// other than tab are not drawn and take none.
fn char_cols(ch: char, col: usize) -> usize {
    if ch == '\t' {
        TAB_STOP - col % TAB_STOP
    } else {
        ch.width().unwrap_or(0)
    }
}

/// Cut `s` to at most `max_cols` columns, ending in `…` when cut.
pub fn truncate_to_width(s: &str, max_cols: usize) -> String {
    if s.width() <= max_cols {
        return s.to_string();
    }
    if max_cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut cols = 0;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if cols + w > max_cols - 1 {
            break;
        }
        cols += w;
        out.push(ch);
    }
    out.push('…');
    out
}

/// Cut or pad `s` with trailing spaces so it takes exactly `cols` columns.
pub fn fit_to_width(s: &str, cols: usize) -> String {
    let mut out = truncate_to_width(s, cols);
    let pad = cols.saturating_sub(out.width());
    out.extend(std::iter::repeat_n(' ', pad));
    out
}

/// `s` without the characters in its first `cols` columns.
pub fn skip_cols(s: &str, cols: usize) -> String {
    if cols == 0 {
        return s.to_string();
    }
    let mut seen = 0;
    s.chars()
        .skip_while(|ch| {
            seen += ch.width().unwrap_or(0);
            seen <= cols
        })
        .collect()
}

/// Scroll offset for ratatui, which takes `u16`.
pub fn offset_u16(offset: usize) -> u16 {
    u16::try_from(offset).unwrap_or(u16::MAX)
}

/// Replace line breaks and tabs with spaces, for values shown in one row.
pub fn one_line(s: &str) -> String {
    s.replace("\r\n", " ").replace(['\n', '\r', '\t'], " ")
}

/// First 8 characters of an id, followed by `…` when there are more.
pub fn short_id(id: &str) -> String {
    match id.char_indices().nth(8) {
        Some((cut, _)) => format!("{}…", &id[..cut]),
        None => id.to_string(),
    }
}

/// `HH:MM:SS` out of the first timestamp that contains one, or `--:--:--`.
/// NiFi sends some timestamps as a bare time, so this looks for the clock
/// part and does not need a full date.
pub fn clock_time(iso: &str, human: &str) -> String {
    [iso, human]
        .into_iter()
        .find_map(find_clock)
        .unwrap_or("--:--:--")
        .to_string()
}

fn find_clock(s: &str) -> Option<&str> {
    let is_clock = |w: &[u8]| {
        w.iter().enumerate().all(|(i, b)| match i {
            2 | 5 => *b == b':',
            _ => b.is_ascii_digit(),
        })
    };
    let at = s.as_bytes().windows(8).position(is_clock)?;
    s.get(at..at + 8)
}

/// The part of `text` between columns `skip` and `skip + width`, as spans.
///
/// Only the characters up to the right edge are looked at, so the cost
/// depends on the screen and not on the length of the line. `style_at`
/// gets the byte offset of each visible character. Tabs become spaces.
pub fn visible_spans(
    text: &str,
    skip: usize,
    width: usize,
    style_at: impl Fn(usize) -> Style,
) -> Vec<Span<'static>> {
    let end = skip.saturating_add(width);
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_style = Style::default();
    let mut col = 0usize;
    for (byte, ch) in text.char_indices() {
        if col >= end {
            break;
        }
        let next = col + char_cols(ch, col);
        if next > skip {
            let style = style_at(byte);
            if style != run_style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            if ch == '\t' || col < skip || next > end {
                // A tab, or a wide character cut by the edge.
                run.extend(std::iter::repeat_n(' ', next.min(end) - col.max(skip)));
            } else {
                run.push(ch);
            }
        }
        col = next;
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, run_style));
    }
    spans
}

/// One screen row of a wrapped text.
struct WrappedRow {
    line: Line<'static>,
    /// Index of the line it came from.
    line_idx: usize,
    /// Byte offset in that line of the first character in this row.
    byte_start: usize,
}

struct Cell {
    byte: usize,
    ch: char,
    style: Style,
}

/// Wrap `lines` at word boundaries, or anywhere inside a word that is
/// longer than a row. Search matches are highlighted on the way.
fn wrap_lines(lines: &[Line<'_>], width: usize, search: Option<&SearchState>) -> Vec<WrappedRow> {
    let mut rows = Vec::with_capacity(lines.len());
    for (line_idx, line) in lines.iter().enumerate() {
        let cells = line_cells(line, line_idx, search);
        let mut start = 0;
        loop {
            let (end, next) = row_end(&cells, start, width);
            rows.push(WrappedRow {
                line: cells_to_line(&cells[start..end]),
                line_idx,
                byte_start: cells.get(start).map_or(0, |c| c.byte),
            });
            if next >= cells.len() {
                break;
            }
            start = next;
        }
    }
    rows
}

fn line_cells(line: &Line<'_>, line_idx: usize, search: Option<&SearchState>) -> Vec<Cell> {
    let mut cells = Vec::new();
    let mut byte = 0;
    let mut col = 0;
    for span in &line.spans {
        let base = line.style.patch(span.style);
        for ch in span.content.chars() {
            let cols = char_cols(ch, col);
            let style = search
                .and_then(|s| s.style_at(line_idx, byte))
                .map_or(base, |hit| base.patch(hit));
            if ch == '\t' {
                cells.extend((0..cols).map(|_| Cell {
                    byte,
                    ch: ' ',
                    style,
                }));
            } else if !ch.is_control() {
                cells.push(Cell { byte, ch, style });
            }
            col += cols;
            byte += ch.len_utf8();
        }
    }
    cells
}

/// End of the row that begins at `start`, and where the next row begins.
fn row_end(cells: &[Cell], start: usize, width: usize) -> (usize, usize) {
    let mut cols = 0;
    let mut after_space = None;
    for (i, cell) in cells.iter().enumerate().skip(start) {
        let w = cell.ch.width().unwrap_or(0);
        if cols + w > width && i > start {
            if cell.ch == ' ' {
                // Spaces that do not fit are dropped at the break.
                let next = cells[i..].iter().position(|c| c.ch != ' ');
                return (i, next.map_or(cells.len(), |n| i + n));
            }
            let end = after_space.unwrap_or(i);
            return (end, end);
        }
        cols += w;
        if cell.ch == ' ' {
            after_space = Some(i + 1);
        }
    }
    (cells.len(), cells.len())
}

fn cells_to_line(cells: &[Cell]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for run in cells.chunk_by(|a, b| a.style == b.style) {
        let text: String = run.iter().map(|c| c.ch).collect();
        spans.push(Span::styled(text, run[0].style));
    }
    Line::from(spans)
}

/// Draw `lines` wrapped into `area` and keep `scroll` in step with it: the
/// viewport height is recorded, the offset is clamped to the real number of
/// rows, and a newly selected search match is brought into view.
///
/// Returns the number of wrapped rows, for a scrollbar.
pub fn render_wrapped(
    frame: &mut Frame,
    area: Rect,
    lines: &[Line<'_>],
    scroll: &mut VerticalScrollState,
    search: Option<&mut SearchState>,
) -> usize {
    let rows = wrap_lines(lines, area.width as usize, search.as_deref());
    scroll.last_viewport_rows = area.height as usize;
    if let Some(m) = search.and_then(SearchState::take_reveal) {
        let row =
            rows.partition_point(|r| (r.line_idx, r.byte_start) <= (m.line_idx, m.byte_start));
        scroll.scroll_to_visible(row.saturating_sub(1));
    }
    scroll.clamp_to_content(rows.len());
    let total = rows.len();
    let visible: Vec<Line<'static>> = rows
        .into_iter()
        .skip(scroll.offset)
        .take(area.height as usize)
        .map(|r| r.line)
        .collect();
    frame.render_widget(Paragraph::new(visible), area);
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[Span<'_>]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn wrapped(text: &str, width: usize) -> Vec<String> {
        wrap_lines(&[Line::from(text.to_string())], width, None)
            .iter()
            .map(|r| plain(&r.line.spans))
            .collect()
    }

    #[test]
    fn truncate_counts_columns() {
        assert_eq!(truncate_to_width("abc", 3), "abc");
        assert_eq!(truncate_to_width("abcd", 3), "ab…");
        assert_eq!(truncate_to_width("日本語", 5), "日本…");
        assert_eq!(truncate_to_width("日本語", 4), "日…");
        assert_eq!(truncate_to_width("abc", 0), "");
    }

    #[test]
    fn fit_pads_and_cuts_to_the_same_width() {
        for s in ["", "ab", "abcdefgh", "日本語日本語"] {
            assert_eq!(fit_to_width(s, 5).width(), 5, "{s}");
        }
    }

    #[test]
    fn skip_cols_counts_columns() {
        assert_eq!(skip_cols("abcd", 0), "abcd");
        assert_eq!(skip_cols("abcd", 2), "cd");
        assert_eq!(skip_cols("日本語", 2), "本語");
        assert_eq!(skip_cols("ab", 5), "");
    }

    #[test]
    fn short_id_is_char_safe() {
        assert_eq!(short_id("12345678"), "12345678");
        assert_eq!(short_id("123456789"), "12345678…");
        assert_eq!(short_id("éééééééééé"), "éééééééé…");
    }

    #[test]
    fn clock_time_reads_every_nifi_shape() {
        assert_eq!(clock_time("2026-04-20T10:14:22Z", ""), "10:14:22");
        assert_eq!(clock_time("04/20/2026 10:14:22.123 UTC", ""), "10:14:22");
        assert_eq!(clock_time("", "10:14:22 UTC"), "10:14:22");
        assert_eq!(clock_time("ééééééé", "é1:23"), "--:--:--");
    }

    #[test]
    fn visible_spans_are_bounded_by_the_width() {
        let text = "x".repeat(2 * 1024 * 1024);
        assert_eq!(
            plain(&visible_spans(&text, 0, 80, |_| Style::default())).len(),
            80
        );
        assert_eq!(
            plain(&visible_spans(&text, 500, 80, |_| Style::default())).len(),
            80
        );
    }

    #[test]
    fn visible_spans_cut_wide_characters_and_tabs_at_the_edges() {
        let cut =
            |text, skip, width| plain(&visible_spans(text, skip, width, |_| Style::default()));
        assert_eq!(cut("a\tb", 0, 10), "a   b");
        assert_eq!(cut("a\tb", 2, 10), "  b");
        assert_eq!(cut("日本", 1, 2), "  ");
        assert_eq!(cut("abc", 5, 2), "");
    }

    #[test]
    fn wraps_at_words_and_inside_long_words() {
        assert_eq!(wrapped("hello big world", 9), ["hello big", "world"]);
        assert_eq!(wrapped("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrapped("ab cdefgh", 4), ["ab ", "cdef", "gh"]);
        assert_eq!(wrapped("", 4), [""]);
        assert_eq!(wrapped("abcd  ", 4), ["abcd"]);
        assert_eq!(wrapped("日本語", 1), ["日", "本", "語"]);
    }
}
