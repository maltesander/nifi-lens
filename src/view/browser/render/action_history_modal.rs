//! Full-screen overlay for the Browser action-history modal.
//!
//! Layout: Title bar with component label + (showing N of M) progress.
//! Header row, then a scrollable rows list, then a hint strip.
//! Below `widget::modal::MIN_WIDTH × MIN_HEIGHT` degrades to a centered
//! "terminal too small" line via `widget::modal::render_too_small`.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::theme;
use crate::timestamp::{format_age_secs, parse_nifi_timestamp};
use crate::view::browser::state::action_history_modal::ActionHistoryModalState;
use crate::widget::panel::Panel;
use crate::widget::text::fit_to_width;

const AGE_WIDTH: usize = 8;
const MIN_USER_WIDTH: usize = 16;
const MIN_OP_WIDTH: usize = 15;
const MIN_TYPE_WIDTH: usize = 16;
const MAX_USER_WIDTH: usize = 32;
const MAX_OP_WIDTH: usize = 32;
const MAX_TYPE_WIDTH: usize = 24;

struct ColumnWidths {
    age: usize,
    user: usize,
    op: usize,
    stype: usize,
}

pub fn render(frame: &mut Frame, area: Rect, modal: &mut ActionHistoryModalState) {
    if crate::widget::modal::render_too_small(frame, area) {
        return;
    }

    frame.render_widget(Clear, area);

    let outer_title = Line::from(vec![
        Span::raw(" "),
        Span::styled("Action history", theme::muted()),
        Span::raw(" "),
        Span::styled("·", theme::muted()),
        Span::raw(" "),
        Span::styled(modal.component_label.as_str(), theme::accent()),
        Span::raw(" "),
        progress_chip(modal),
        Span::raw(" "),
    ]);
    let outer = Panel::new(outer_title).into_block();
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header row
            Constraint::Min(1),    // body
            Constraint::Length(1), // hint strip
        ])
        .split(inner);

    let widths = compute_column_widths(modal);
    render_header(frame, rows[0], &widths);
    let body_content_rows = render_body(frame, rows[1], modal, &widths);
    render_footer_status(frame, rows[2], modal);

    crate::widget::scroll::render_vertical_scrollbar(
        frame,
        area,
        modal.cursor.scroll.offset,
        rows[1].height as usize,
        body_content_rows,
    );
}

/// Column widths grow to fit the longest value seen in the data, capped
/// at per-column maxima so a single freakishly long entry can't crowd
/// out everything else. Minimums match the header label widths so the
/// table never visually narrows below the header.
fn compute_column_widths(modal: &ActionHistoryModalState) -> ColumnWidths {
    let mut user = MIN_USER_WIDTH;
    let mut op = MIN_OP_WIDTH;
    let mut stype = MIN_TYPE_WIDTH;
    for a in &modal.actions {
        let Some(inner) = a.action.as_ref() else {
            continue;
        };
        if let Some(u) = inner.user_identity.as_deref() {
            user = user.max(u.width());
        }
        if let Some(o) = inner.operation.as_deref() {
            op = op.max(o.width());
        }
        if let Some(t) = inner.source_type.as_deref() {
            stype = stype.max(t.width());
        }
    }
    ColumnWidths {
        age: AGE_WIDTH,
        user: user.min(MAX_USER_WIDTH),
        op: op.min(MAX_OP_WIDTH),
        stype: stype.min(MAX_TYPE_WIDTH),
    }
}

fn progress_chip(modal: &ActionHistoryModalState) -> Span<'_> {
    if modal.error.is_some() {
        return Span::styled("(error)", theme::error());
    }
    let chip = match modal.total {
        Some(t) => format!("(showing {} of {})", modal.actions.len(), t),
        None if modal.loading => "(loading…)".to_string(),
        None => String::new(),
    };
    Span::styled(chip, theme::muted())
}

fn render_header(frame: &mut Frame, area: Rect, widths: &ColumnWidths) {
    let header = format!(
        "  {} {} {} {} source",
        fit_to_width("age", widths.age),
        fit_to_width("user", widths.user),
        fit_to_width("op", widths.op),
        fit_to_width("type", widths.stype),
    );
    let line = Line::from(Span::styled(header, theme::muted()));
    frame.render_widget(Paragraph::new(line), area);
}

/// Returns the total content row count (sum of one row per action plus
/// one extra row per expanded action) so the caller can drive a
/// scrollbar against it.
fn render_body(
    frame: &mut Frame,
    area: Rect,
    modal: &mut ActionHistoryModalState,
    widths: &ColumnWidths,
) -> usize {
    if let Some(err) = &modal.error {
        let msg = format!(" error: {err}");
        frame.render_widget(Paragraph::new(Span::styled(msg, theme::error())), area);
        return 0;
    }
    if modal.actions.is_empty() {
        let placeholder = if modal.loading {
            " loading…"
        } else {
            " no actions recorded for this component"
        };
        frame.render_widget(
            Paragraph::new(Span::styled(placeholder, theme::muted())),
            area,
        );
        return 0;
    }

    let match_line_idx: Option<usize> = modal
        .search
        .as_ref()
        .filter(|s| s.committed && !s.matches.is_empty())
        .and_then(|s| s.current.map(|c| s.matches[c].line_idx));

    let now = time::OffsetDateTime::now_utc();
    let mut lines: Vec<Line> = Vec::with_capacity(modal.actions.len() * 2);
    for (i, a) in modal.actions.iter().enumerate() {
        let inner = a.action.as_ref();
        let timestamp = a.timestamp.as_deref().unwrap_or("—");
        let age = render_age(timestamp, now);
        let user = inner
            .and_then(|x| x.user_identity.as_deref())
            .unwrap_or("—");
        let op = inner.and_then(|x| x.operation.as_deref()).unwrap_or("—");
        let stype = inner.and_then(|x| x.source_type.as_deref()).unwrap_or("—");
        let sname = inner.and_then(|x| x.source_name.as_deref()).unwrap_or("—");
        let selected = i == modal.cursor.selected;
        let is_current_match = Some(i) == match_line_idx;
        let row_style = if selected {
            Style::default().add_modifier(Modifier::REVERSED)
        } else if is_current_match {
            theme::accent().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::from(vec![Span::styled(
            format!(
                "  {} {} {} {} {sname}",
                fit_to_width(&age, widths.age),
                fit_to_width(user, widths.user),
                fit_to_width(op, widths.op),
                fit_to_width(stype, widths.stype),
            ),
            row_style,
        )]));
        if modal.expanded_index == Some(i) {
            // The client has no fields for the action details, so this
            // shows the absolute timestamp only.
            lines.push(Line::from(vec![
                Span::raw("      "),
                Span::styled("at ", theme::muted()),
                Span::raw(timestamp.to_string()),
            ]));
        }
    }

    let content_rows = lines.len();
    let height = area.height as usize;
    let selected = modal.cursor.selected;
    let row = selected + usize::from(modal.expanded_index.is_some_and(|i| i < selected));
    let scroll = &mut modal.cursor.scroll;
    scroll.last_viewport_rows = height;
    if modal.expanded_index == Some(selected) {
        scroll.scroll_to_visible(row + 1);
    }
    scroll.scroll_to_visible(row);
    scroll.clamp_to_content(content_rows);
    let visible: Vec<Line> = lines.into_iter().skip(scroll.offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
    content_rows
}

/// Bottom strip: when the user is typing a search query, show the
/// `/ {query}_` prompt instead of the hint list.
fn render_footer_status(frame: &mut Frame, area: Rect, modal: &ActionHistoryModalState) {
    if let Some(s) = modal.search.as_ref()
        && s.input_active
    {
        crate::widget::search::render_search_input(frame, area, s);
        return;
    }
    render_footer_hint(frame, area);
}

/// Render an action's timestamp as a relative age (e.g. `12s`, `5m`,
/// `3h`) using the project's `format_age_secs` formatter. Falls back to
/// an em-dash when the timestamp is missing or unparseable. NiFi
/// timestamps come in two shapes (RFC-3339 / `MM/DD/YYYY HH:MM:SS UTC`);
/// `parse_nifi_timestamp` handles both.
fn render_age(timestamp: &str, now: time::OffsetDateTime) -> String {
    let Some(dt) = parse_nifi_timestamp(timestamp) else {
        return "\u{2014}".to_string();
    };
    let secs = (now - dt).whole_seconds().max(0) as u64;
    format_age_secs(secs)
}

fn render_footer_hint(frame: &mut Frame, area: Rect) {
    use crate::input::ActionHistoryModalVerb;
    use crate::input::Verb;
    crate::widget::modal::render_verb_hint_strip(frame, area, ActionHistoryModalVerb::all());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TEST_BACKEND_WIDTH, test_backend};
    use insta::assert_snapshot;
    use nifi_rust_client::types::{ActionDto, ActionEntity};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn make_modal_state(actions: usize, loading: bool) -> ActionHistoryModalState {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "FetchKafka".into());
        for i in 0..actions {
            let mut inner = ActionDto::default();
            inner.id = Some(i as i32);
            inner.operation = Some("Configure".into());
            inner.source_id = Some("proc-1".into());
            inner.source_name = Some("FetchKafka".into());
            inner.source_type = Some("Processor".into());
            inner.user_identity = Some(format!("user{i}"));
            inner.timestamp = Some("2026-04-27T10:00:00Z".into());
            let mut a = ActionEntity::default();
            a.id = Some(i as i32);
            a.source_id = Some("proc-1".into());
            a.timestamp = Some("2026-04-27T10:00:00Z".into());
            a.action = Some(inner);
            s.actions.push(a);
        }
        s.total = Some(actions as u32);
        s.loading = loading;
        s
    }

    #[test]
    fn snapshot_loading() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = ActionHistoryModalState::pending("proc-1".into(), "FetchKafka".into());
        // pending() leaves loading=true.
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        assert_snapshot!(format!("{}", term.backend()));
    }

    /// Insta filter that redacts the age column to a stable placeholder
    /// so snapshots are deterministic across runs. Action timestamps
    /// are fixed in test fixtures, but the rendered age depends on
    /// `OffsetDateTime::now_utc()` and would otherwise drift over
    /// time. The format `format_age_secs` produces is `<digits><s|m|h>`
    /// (e.g. `12s`, `3h`).
    ///
    /// **Width-stable redaction.** The age cell is rendered into a
    /// fixed [`AGE_WIDTH`] column + 1-char separator (11 chars total
    /// counted from the row's leading `"  "` indent). The regex
    /// captures that *entire* span, leading indent, the digit/unit
    /// value, and all trailing padding, and replaces with an 11-char
    /// `<AGE>` placeholder. Without this width-greedy match the
    /// replacement would shift downstream columns left or right by 1
    /// every time the digit count changes (e.g., as a fixture's age
    /// crosses from `9h` to `10h` after enough wall-clock time elapses).
    fn age_filter() -> Vec<(&'static str, &'static str)> {
        vec![(r"  \d+[smh] +", "  <AGE>    ")]
    }

    #[test]
    fn snapshot_loaded_5_actions() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(5, false);
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        insta::with_settings!({ filters => age_filter() }, {
            assert_snapshot!(format!("{}", term.backend()));
        });
    }

    #[test]
    fn snapshot_long_op_widens_column() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(2, false);
        // First row has the 21-char op that motivated this fix; ensure
        // the type/source columns still align cleanly to the right of it.
        if let Some(a) = modal.actions[0].action.as_mut() {
            a.operation = Some("Start Version Control".into());
        }
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        insta::with_settings!({ filters => age_filter() }, {
            assert_snapshot!(format!("{}", term.backend()));
        });
    }

    #[test]
    fn compute_column_widths_grows_to_fit() {
        let mut modal = make_modal_state(2, false);
        if let Some(a) = modal.actions[0].action.as_mut() {
            a.operation = Some("Start Version Control".into()); // 21 chars
        }
        let w = compute_column_widths(&modal);
        assert_eq!(w.op, 21);
        // Other columns stay at their minimums.
        assert_eq!(w.user, MIN_USER_WIDTH);
        assert_eq!(w.stype, MIN_TYPE_WIDTH);
    }

    #[test]
    fn compute_column_widths_caps_runaway_values() {
        let mut modal = make_modal_state(1, false);
        if let Some(a) = modal.actions[0].action.as_mut() {
            a.operation = Some("a".repeat(200));
        }
        let w = compute_column_widths(&modal);
        assert_eq!(w.op, MAX_OP_WIDTH);
    }

    #[test]
    fn snapshot_expanded_row() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(5, false);
        modal.expanded_index = Some(2);
        modal.cursor.selected = 2;
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        insta::with_settings!({ filters => age_filter() }, {
            assert_snapshot!(format!("{}", term.backend()));
        });
    }

    #[test]
    fn snapshot_below_min_size() {
        let backend = TestBackend::new(40, 10);
        let mut term = Terminal::new(backend).unwrap();
        let mut modal = make_modal_state(5, false);
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        // No age column rendered in the degraded path; no filter needed.
        assert_snapshot!(format!("{}", term.backend()));
    }

    #[test]
    fn snapshot_empty() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(0, false);
        modal.total = Some(0);
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        // Empty body: no rows mean no age column to redact.
        assert_snapshot!(format!("{}", term.backend()));
    }

    #[test]
    fn snapshot_search_input_active() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(5, false);
        modal.search = Some(crate::widget::search::SearchState {
            input_active: true,
            query: "user2".into(),
            ..Default::default()
        });
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        insta::with_settings!({ filters => age_filter() }, {
            assert_snapshot!(format!("{}", term.backend()));
        });
    }

    #[test]
    fn snapshot_search_committed_with_match() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(5, false);
        let body = modal.searchable_body();
        let matches = crate::widget::search::compute_matches(&body, "user3");
        let s = crate::widget::search::SearchState {
            query: "user3".into(),
            input_active: false,
            committed: true,
            current: if matches.is_empty() { None } else { Some(0) },
            matches,
            ..Default::default()
        };
        modal.search = Some(s);
        term.draw(|f| {
            render(f, f.area(), &mut modal);
        })
        .unwrap();
        insta::with_settings!({ filters => age_filter() }, {
            assert_snapshot!(format!("{}", term.backend()));
        });
    }

    #[test]
    fn render_age_returns_em_dash_for_unparseable() {
        let now = time::OffsetDateTime::now_utc();
        assert_eq!(render_age("not a timestamp", now), "\u{2014}");
        assert_eq!(render_age("—", now), "\u{2014}");
    }

    #[test]
    fn render_age_handles_rfc3339_and_nifi_format() {
        let now = time::macros::datetime!(2026-04-28 11:00:00 UTC);
        // 5 minutes ago in RFC-3339.
        assert_eq!(render_age("2026-04-28T10:55:00Z", now), "5m");
        // Same instant in NiFi human format.
        assert_eq!(render_age("04/28/2026 10:55:00 UTC", now), "5m");
        // 30 seconds ago.
        assert_eq!(render_age("2026-04-28T10:59:30Z", now), "30s");
        // 2 hours ago.
        assert_eq!(render_age("2026-04-28T09:00:00Z", now), "2h");
        // Future timestamp clamps to 0s (no negative ages).
        assert_eq!(render_age("2026-04-28T12:00:00Z", now), "0s");
    }

    // Verify TEST_BACKEND_WIDTH is used as the standard width.
    const _: () = assert!(TEST_BACKEND_WIDTH == 100);

    #[test]
    fn cursor_stays_visible_below_the_fold() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(60, false);
        term.draw(|f| render(f, f.area(), &mut modal)).unwrap();
        for _ in 0..40 {
            modal.move_selection_down();
        }
        term.draw(|f| render(f, f.area(), &mut modal)).unwrap();
        assert!(format!("{}", term.backend()).contains("user40"));
    }

    #[test]
    fn expanded_row_does_not_push_the_cursor_off_screen() {
        let mut term = Terminal::new(test_backend(20)).unwrap();
        let mut modal = make_modal_state(60, false);
        modal.expanded_index = Some(0);
        term.draw(|f| render(f, f.area(), &mut modal)).unwrap();
        for _ in 0..40 {
            modal.move_selection_down();
            term.draw(|f| render(f, f.area(), &mut modal)).unwrap();
        }
        assert!(format!("{}", term.backend()).contains("user40"));
    }

    #[test]
    fn the_cursor_follows_the_search_match() {
        let mut modal = make_modal_state(60, false);
        let body = modal.searchable_body();
        let mut search = crate::widget::search::SearchState {
            query: "user5".into(),
            committed: true,
            ..Default::default()
        };
        search.set_matches(crate::widget::search::compute_matches(&body, "user5"));
        modal.search = Some(search);
        modal.follow_match();
        assert_eq!(modal.cursor.selected, 5);
        modal.search.as_mut().unwrap().select_next();
        modal.follow_match();
        assert_eq!(modal.cursor.selected, 50);
    }

    #[test]
    fn a_new_page_is_searched_too() {
        let mut modal = make_modal_state(5, false);
        modal.search = Some(crate::widget::search::SearchState {
            query: "user7".into(),
            committed: true,
            ..Default::default()
        });
        let source_id = modal.source_id.clone();
        let more = make_modal_state(10, false).actions;
        modal.apply_page(&source_id, more, Some(10));
        assert_eq!(modal.actions.len(), 10);
        assert_eq!(modal.search.unwrap().matches.len(), 1);
    }
}
