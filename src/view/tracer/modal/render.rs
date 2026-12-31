//! Rendering helpers for the Tracer content viewer modal. The entry point
//! is `render` in the parent module.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::bytes::{KIB, format_bytes};
use crate::client::tracer::ContentRender;
use crate::theme;
use crate::view::tracer::state::{
    ContentModalState, ContentModalTab, DiffLine, Diffable, LineKind, NotDiffableReason, SideBuffer,
};
use crate::widget::search::SearchState;
use crate::widget::text::visible_spans;

pub(super) fn render_header(frame: &mut Frame, area: Rect, modal: &ContentModalState) {
    let h = &modal.header;
    let at = format!(
        "at    {}   pg {}",
        short_iso(&h.event_timestamp_iso),
        h.pg_path,
    );
    let mut sizes = format!(
        "sizes in {} → out {}  ({})",
        size_ui(h.input_size),
        size_ui(h.output_size),
        delta_ui(h.input_size, h.output_size),
    );
    if let Some(cache) = modal.diff_cache.as_ref() {
        let n = cache.change_stops.len();
        if n > 0 {
            sizes.push_str(&format!(
                "  ·  {n} {}",
                if n == 1 { "change" } else { "changes" },
            ));
        }
    }
    let mime = format!(
        "mime  in {} · out {}  {}",
        h.input_mime.clone().unwrap_or_else(|| "—".into()),
        h.output_mime.clone().unwrap_or_else(|| "—".into()),
        diffable_verdict(&modal.diffable),
    );
    let lines = vec![
        Line::from(Span::styled(at, theme::muted())),
        Line::from(Span::styled(sizes, theme::muted())),
        Line::from(Span::styled(mime, theme::muted())),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

pub(super) fn render_tab_strip(frame: &mut Frame, area: Rect, modal: &ContentModalState) {
    let diff_enabled = matches!(modal.diffable, Diffable::Ok);
    let diff_label = match &modal.diffable {
        Diffable::Ok | Diffable::Pending => "Diff".to_string(),
        Diffable::NotAvailable(reason) => format!("Diff · {}", reason_chip(*reason)),
    };
    let spans: Vec<Span<'static>> = vec![
        Span::raw("  "),
        tab_span("Input", modal.active_tab == ContentModalTab::Input, true),
        Span::raw("   "),
        tab_span("Output", modal.active_tab == ContentModalTab::Output, true),
        Span::raw("   "),
        tab_span(
            &diff_label,
            modal.active_tab == ContentModalTab::Diff,
            diff_enabled,
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// One drawn row: a fixed gutter, and the part of the text that scrolls
/// sideways, already cut to the visible columns.
struct BodyRow {
    gutter: Vec<Span<'static>>,
    body: Vec<Span<'static>>,
}

/// The visible part of the active tab.
struct Window<'a> {
    offset: usize,
    height: usize,
    skip_cols: usize,
    width: usize,
    search: Option<&'a SearchState>,
}

impl Window<'_> {
    /// Cut `text` to the columns next to a gutter of `gutter_width`, and
    /// highlight the search matches of line `line_idx`.
    fn text_spans(
        &self,
        text: &str,
        line_idx: usize,
        gutter_width: usize,
        style_at: impl Fn(usize) -> Style,
    ) -> Vec<Span<'static>> {
        let width = self.width.saturating_sub(gutter_width);
        visible_spans(text, self.skip_cols, width, |byte| {
            let base = style_at(byte);
            self.search
                .and_then(|s| s.style_at(line_idx, byte))
                .map_or(base, |hit| base.patch(hit))
        })
    }
}

pub(super) fn render_body(frame: &mut Frame, area: Rect, modal: &ContentModalState) {
    let window = Window {
        offset: modal.scroll.vertical.offset,
        height: area.height as usize,
        skip_cols: modal.scroll.horizontal_offset,
        width: area.width as usize,
        search: modal.search.as_ref().filter(|s| s.committed),
    };
    let rows = match modal.active_tab {
        ContentModalTab::Input => side_rows(&modal.input, &window),
        ContentModalTab::Output => side_rows(&modal.output, &window),
        ContentModalTab::Diff => diff_rows(modal, &window),
    };
    let lines: Vec<Line<'static>> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|row| Line::from([row.gutter, row.body].concat()))
            .collect(),
        Err(message) => vec![Line::from(Span::styled(message, theme::muted()))],
    };
    frame.render_widget(Paragraph::new(lines), area);
}

/// Visible rows of the Input or Output tab, or a message when there is no
/// text to show.
fn side_rows(side: &SideBuffer, window: &Window<'_>) -> Result<Vec<BodyRow>, String> {
    if matches!(side.decoded, ContentRender::Empty) {
        let message = if side.in_flight_decode {
            "decoding…"
        } else if side.in_flight {
            "loading content…"
        } else {
            "<empty>"
        };
        return Err(message.to_string());
    }
    let numbered = !matches!(side.decoded, ContentRender::Tabular { .. });
    let digits = line_number_width(side.line_count());
    let rows = (window.offset..)
        .take(window.height)
        .map_while(|idx| side.line(idx).map(|line| (idx, line)))
        .map(|(idx, (kind, text))| {
            let base = match kind {
                LineKind::Schema => theme::muted(),
                LineKind::Separator => theme::muted().add_modifier(Modifier::BOLD),
                LineKind::Body => Style::default(),
            };
            let (gutter, gutter_cols) = if numbered {
                (
                    vec![gutter_span(Some(idx + 1), digits)],
                    gutter_width(digits),
                )
            } else {
                (Vec::new(), 0)
            };
            BodyRow {
                gutter,
                body: window.text_spans(text, idx, gutter_cols, |_| base),
            }
        })
        .collect();
    Ok(rows)
}

/// Width (in characters) of a right-aligned line-number column big
/// enough to hold `total_lines`. Minimum 3 so short content still
/// gets a tidy gutter.
fn line_number_width(total_lines: usize) -> usize {
    let digits = if total_lines == 0 {
        1
    } else {
        let mut n = total_lines;
        let mut d = 0usize;
        while n > 0 {
            n /= 10;
            d += 1;
        }
        d
    };
    digits.max(3)
}

/// Columns `gutter_span` takes: the number, `│`, and three spaces.
fn gutter_width(digits: usize) -> usize {
    digits + 4
}

/// Single-column line-number gutter: right-aligned number, separator
/// `│`, and surrounding spaces. `None` produces a blank gutter of the
/// same width for diff rows where one side doesn't apply. Always
/// rendered in `theme::muted()`.
fn gutter_span(n: Option<usize>, width: usize) -> Span<'static> {
    let text = match n {
        Some(v) => format!(" {:>width$} │ ", v, width = width),
        None => format!(" {:>width$} │ ", "", width = width),
    };
    Span::styled(text, theme::muted())
}

/// Visible rows of the Diff tab, or a message when there is no diff.
fn diff_rows(modal: &ContentModalState, window: &Window<'_>) -> Result<Vec<BodyRow>, String> {
    let Some(cache) = modal.diff_cache.as_ref() else {
        let working = modal.diff_inflight_gen.is_some()
            || modal.input.is_converting()
            || modal.output.is_converting();
        return Err(match &modal.diffable {
            Diffable::Pending => "computing diff…".to_string(),
            Diffable::Ok if working => "computing diff…".to_string(),
            Diffable::Ok => "no diff cached".to_string(),
            Diffable::NotAvailable(r) => format!("diff unavailable: {}", reason_chip(*r)),
        });
    };

    // Line numbers only grow, so the last one on each side is the widest.
    let last_in = cache.lines.iter().rev().find_map(|l| l.input_line);
    let last_out = cache.lines.iter().rev().find_map(|l| l.output_line);
    let in_digits = line_number_width(last_in.unwrap_or(0) as usize);
    let out_digits = line_number_width(last_out.unwrap_or(0) as usize);
    let gutter = |input: Option<u32>, output: Option<u32>| {
        vec![
            gutter_span(input.map(|n| n as usize), in_digits),
            gutter_span(output.map(|n| n as usize), out_digits),
        ]
    };
    let gutter_cols = gutter_width(in_digits) + gutter_width(out_digits);

    let mut rows = Vec::with_capacity(window.height + 1);
    let first_hunk = cache
        .hunks
        .partition_point(|h| (h.line_idx as usize) < window.offset);
    let mut hunks = cache.hunks.iter().skip(first_hunk).peekable();
    let visible = cache.lines.iter().enumerate().skip(window.offset);
    for (idx, line) in visible.take(window.height) {
        // A header sits above the first line of its hunk.
        if let Some(h) = hunks.next_if(|h| h.line_idx as usize == idx) {
            let header = format!("@@ input L{} · output L{} @@", h.input_line, h.output_line);
            let width = window.width.saturating_sub(gutter_cols);
            rows.push(BodyRow {
                gutter: gutter(None, None),
                body: visible_spans(&header, window.skip_cols, width, |_| theme::hunk_header()),
            });
        }
        rows.push(BodyRow {
            gutter: gutter(line.input_line, line.output_line),
            body: diff_line_spans(line, idx, gutter_cols, window),
        });
    }
    rows.truncate(window.height);
    Ok(rows)
}

/// The `+`/`-` sign and the text of one diff line. Parts that are equal on
/// both sides are muted when the line has a character-level diff.
fn diff_line_spans(
    line: &DiffLine,
    idx: usize,
    gutter_cols: usize,
    window: &Window<'_>,
) -> Vec<Span<'static>> {
    let (sign, color) = match line.tag {
        similar::ChangeTag::Insert => ("+ ", theme::diff_add()),
        similar::ChangeTag::Delete => ("- ", theme::diff_del()),
        similar::ChangeTag::Equal => ("  ", Style::default()),
    };
    let segments = line.inline_diff.as_deref().unwrap_or_default();
    let style_at = |byte: usize| {
        let i = segments.partition_point(|s| s.range.end <= byte);
        match segments.get(i) {
            Some(s) if !s.differs => theme::muted(),
            _ => color,
        }
    };
    // The sign scrolls sideways with the text.
    let sign = sign.get(window.skip_cols..).unwrap_or_default();
    let text_window = Window {
        skip_cols: window.skip_cols.saturating_sub(2),
        ..*window
    };
    let mut spans = vec![Span::styled(sign, color)];
    spans.extend(text_window.text_spans(&line.text, idx, gutter_cols + sign.len(), style_at));
    spans
}

pub(super) fn render_stream_status(
    frame: &mut Frame,
    area: Rect,
    modal: &ContentModalState,
    cfg: &crate::config::TracerCeilingConfig,
) {
    let buf = match modal.active_tab {
        ContentModalTab::Input => Some(&modal.input),
        ContentModalTab::Output => Some(&modal.output),
        ContentModalTab::Diff => None,
    };
    let text = match buf {
        None => String::new(),
        Some(b) if b.last_error.is_some() => format!(
            "loaded {} · fetch failed: {}",
            crate::bytes::format_bytes(b.loaded.len() as u64),
            b.last_error.clone().unwrap_or_default(),
        ),
        Some(b) if matches!(b.decoded, ContentRender::Tabular { .. }) => {
            super::footer_chip_text(b, cfg)
        }
        Some(b) if b.in_flight_decode => format!(
            "loaded {} · decoding…",
            crate::bytes::format_bytes(b.loaded.len() as u64)
        ),
        Some(b) if b.in_flight_pretty => format!(
            "loaded {} · formatting JSON…",
            crate::bytes::format_bytes(b.loaded.len() as u64)
        ),
        Some(b) if b.ceiling_hit => super::ceiling_hit_chip(b, cfg),
        Some(b) if b.fully_loaded => format!(
            "loaded {} (complete)",
            crate::bytes::format_bytes(b.loaded.len() as u64)
        ),
        Some(b) if b.in_flight => format!(
            "loaded {} · fetching…",
            crate::bytes::format_bytes(b.loaded.len() as u64)
        ),
        Some(b) => format!(
            "loaded {}",
            crate::bytes::format_bytes(b.loaded.len() as u64)
        ),
    };
    let style = match buf {
        Some(b) if b.last_error.is_some() => theme::error(),
        _ => theme::muted(),
    };
    frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), area);
}

fn tab_span(label: &str, active: bool, enabled: bool) -> Span<'static> {
    let style = if !enabled {
        theme::muted()
    } else if active {
        theme::accent()
    } else {
        theme::bold()
    };
    Span::styled(format!(" {} ", label), style)
}

fn reason_chip(r: NotDiffableReason) -> &'static str {
    match r {
        NotDiffableReason::InputUnavailable => "input unavailable",
        NotDiffableReason::OutputUnavailable => "output unavailable",
        NotDiffableReason::MimeMismatch => "mime mismatch",
        NotDiffableReason::SizeExceedsDiffCap => "too large to diff",
        NotDiffableReason::NoDifferences => "no differences",
    }
}

fn diffable_verdict(d: &Diffable) -> String {
    match d {
        Diffable::Ok => "✓ diffable".to_string(),
        Diffable::Pending => "⋯".to_string(),
        Diffable::NotAvailable(r) => format!("⊘ {}", reason_chip(*r)),
    }
}

fn short_iso(iso: &str) -> String {
    iso.trim_end_matches('Z').to_string()
}

fn size_ui(n: Option<u64>) -> String {
    match n {
        Some(n) => format_bytes(n),
        None => "—".into(),
    }
}

fn delta_ui(i: Option<u64>, o: Option<u64>) -> String {
    match (i, o) {
        (Some(i), Some(o)) => {
            let d = o as i128 - i as i128;
            let sign = if d >= 0 { "+" } else { "-" };
            let abs = d.unsigned_abs();
            if abs >= u128::from(KIB) {
                format!("{}{:.1} KiB", sign, abs as f64 / KIB as f64)
            } else {
                format!("{}{} B", sign, abs)
            }
        }
        _ => "—".into(),
    }
}

pub(super) fn render_search_strip(frame: &mut Frame, area: Rect, modal: &ContentModalState) {
    let Some(s) = modal.search.as_ref() else {
        return;
    };
    crate::widget::search::render_search_strip(frame, area, s);
}

/// Build the footer hint via the shared `render_verb_hint_strip_with`
/// helper. The enabled-predicate keeps Tracer-specific gates in one
/// place: only show `JumpDiff` when the two sides are diffable, only
/// show `n`/`N` after a search is committed, and only show hunk-prev /
/// hunk-next when the Diff tab is active and has hunks.
pub(super) fn render_footer_hint(frame: &mut Frame, area: Rect, modal: &ContentModalState) {
    use crate::input::Verb;
    use crate::input::verb::{CommonVerb, ContentModalVerb};

    let enabled = |v: ContentModalVerb| -> bool {
        match v {
            ContentModalVerb::JumpDiff => {
                matches!(modal.diffable, crate::view::tracer::state::Diffable::Ok)
            }
            ContentModalVerb::Common(CommonVerb::SearchNext)
            | ContentModalVerb::Common(CommonVerb::SearchPrev) => {
                modal.search.as_ref().map(|s| s.committed).unwrap_or(false)
            }
            ContentModalVerb::HunkNext | ContentModalVerb::HunkPrev => {
                modal.active_tab == crate::view::tracer::state::ContentModalTab::Diff
                    && modal
                        .diff_cache
                        .as_ref()
                        .map(|d| !d.hunks.is_empty())
                        .unwrap_or(false)
            }
            _ => true,
        }
    };

    crate::widget::modal::render_verb_hint_strip_with(
        frame,
        area,
        ContentModalVerb::all(),
        enabled,
    );
}
