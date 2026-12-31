//! Ratatui renderer for the Events tab.
//!
//! Layout (top to bottom):
//!
//! ```text
//! ┌─ Events ────────────────────── last 3s ago ┐
//! │  [filter bar row 0]                        │
//! │  [filter bar row 1, hint line]             │
//! ├────────────────────────────────────────────┤
//! │ time · type · component · uuid · attrs · … │
//! │ ...                                        │
//! ├────────────────────────────────────────────┤
//! │ [detail pane, 8 rows]                      │
//! └────────────────────────────────────────────┘
//! ```
//!
//! The middle region shows the empty-state help text when there are
//! no results and no active query.

use std::time::SystemTime;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use time;

use crate::client::events::EventType;
use crate::client::{AttributeTriple, ProvenanceEventSummary};
use crate::theme;
use crate::timestamp::format_age_secs;
use crate::view::events::state::{EventsMode, EventsQueryStatus, EventsState, FilterField};
use crate::widget::filter_bar::{FilterChip, build_chip_line};
use crate::widget::panel::Panel;

const FILTER_BAR_ROWS: u16 = 2;
const DETAIL_PANE_ROWS: u16 = 8;
/// Outer height (including borders) of the watch strip when slotted
/// between the filter bar and the results panel. Mirrors the snapshot
/// fixture in `widget::watch_strip::tests::snapshot_render`.
const WATCH_STRIP_ROWS: u16 = 4;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &EventsState,
    cfg: &crate::timestamp::TimestampConfig,
) {
    let age_label = match &state.status {
        EventsQueryStatus::Done { fetched_at, .. } => SystemTime::now()
            .duration_since(*fetched_at)
            .ok()
            .map(|d| format!(" last {} ago ", format_age_secs(d.as_secs())))
            .unwrap_or_else(|| "  ".to_string()),
        _ => "  ".to_string(),
    };

    let in_watch = matches!(state.mode, EventsMode::Watch(_));

    // Filters, events and detail. Watch mode adds a 4-row watch strip
    // between filters and events, and fills the detail panel with the
    // attributes of the selected match.
    let header_rows = FILTER_BAR_ROWS + 2; // +2 for panel border
    let footer_rows = DETAIL_PANE_ROWS + 2; // +2 for panel border
    let constraints: Vec<Constraint> = if in_watch {
        vec![
            Constraint::Length(header_rows),
            Constraint::Length(WATCH_STRIP_ROWS),
            Constraint::Min(0),
            Constraint::Length(footer_rows),
        ]
    } else {
        vec![
            Constraint::Length(header_rows),
            Constraint::Min(0),
            Constraint::Length(footer_rows),
        ]
    };
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    // Filters panel
    let filters_block = Panel::new(" Filters ").into_block();
    let filters_inner = filters_block.inner(rows[0]);
    frame.render_widget(filters_block, rows[0]);
    render_filter_bar(frame, filters_inner, state);

    let (events_area, detail_area) = if in_watch {
        crate::widget::watch_strip::render(frame, rows[1], state);
        (rows[2], rows[3])
    } else {
        (rows[1], rows[2])
    };

    let now = time::OffsetDateTime::now_utc();

    // Events list panel (with age label on the right)
    let list_block = Panel::new(" Events ")
        .right(Line::from(Span::styled(age_label, theme::muted())))
        .into_block();
    let list_inner = list_block.inner(events_area);
    frame.render_widget(list_block, events_area);
    render_body(frame, list_inner, state, now, cfg);

    // Detail panel
    let detail_block = Panel::new(" Detail ").into_block();
    let detail_inner = detail_block.inner(detail_area);
    frame.render_widget(detail_block, detail_area);
    render_detail_pane(frame, detail_inner, state, now, cfg);

    if state.exit_watch_pending {
        let n_events = state.watch().map(|w| w.buffer.len()).unwrap_or(0);
        render_exit_watch_confirm(frame, area, n_events);
    }
}

/// Centred [y/N] confirm modal shown when the user requests to leave
/// watch mode while the buffer contains matched events. Drawn as an
/// overlay over the entire Events area.
fn render_exit_watch_confirm(frame: &mut Frame, area: Rect, n_events: usize) {
    use ratatui::layout::Margin;
    use ratatui::style::{Modifier, Style};
    use ratatui::widgets::{Clear, Wrap};

    // 50x5 area, centred on the visible region.
    let modal_w = 50u16.min(area.width.saturating_sub(2));
    let modal_h = 5u16.min(area.height.saturating_sub(2));
    let modal_area = Rect::new(
        area.x + area.width.saturating_sub(modal_w) / 2,
        area.y + area.height.saturating_sub(modal_h) / 2,
        modal_w,
        modal_h,
    );

    frame.render_widget(Clear, modal_area);
    let block = crate::widget::panel::Panel::new(Line::from(Span::styled(
        " confirm ",
        Style::default().add_modifier(Modifier::BOLD),
    )))
    .into_block();
    let inner = block.inner(modal_area);
    frame.render_widget(block, modal_area);

    let suffix = if n_events == 1 { "" } else { "s" };
    let prompt = format!("discard {n_events} watched event{suffix}?");
    let body = Paragraph::new(vec![
        Line::from(prompt).alignment(Alignment::Center),
        Line::from(Span::styled("[y/N]", theme::muted())).alignment(Alignment::Center),
    ])
    .wrap(Wrap { trim: true });
    // Inner area already excludes borders; small horizontal margin keeps
    // the prompt off the edges.
    frame.render_widget(body, inner.inner(Margin::new(1, 0)));
}

fn render_filter_bar(frame: &mut Frame, area: Rect, state: &EventsState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    // Row 0: filter chips. Texts are computed first so &str lifetimes
    // match build_chip_line's signature.
    let chip_texts: [String; 5] = [
        field_chip("D time", FilterField::Time, state),
        field_chip("T type", FilterField::Types, state),
        field_chip("S source", FilterField::Source, state),
        field_chip("U uuid", FilterField::Uuid, state),
        field_chip("A attr", FilterField::Attr, state),
    ];
    let chips: Vec<FilterChip> = chip_texts
        .iter()
        .map(|t| FilterChip {
            text: t.as_str(),
            style: theme::accent(),
        })
        .collect();
    let row0 = build_chip_line(&chips, "   ");
    frame.render_widget(Paragraph::new(row0), chunks[0]);

    // Row 1: status + result count + hints.
    let status_span = match &state.status {
        EventsQueryStatus::Idle => Span::styled("status \u{25cb} idle".to_string(), theme::muted()),
        EventsQueryStatus::Running { percent, .. } => Span::styled(
            format!("status \u{25cf} running {percent}%"),
            theme::info().add_modifier(Modifier::BOLD),
        ),
        EventsQueryStatus::Done {
            truncated, took_ms, ..
        } => {
            let label = if *truncated {
                "done (truncated)"
            } else {
                "done"
            };
            Span::styled(
                format!("status \u{25cf} {label}   took {took_ms}ms"),
                theme::success(),
            )
        }
        EventsQueryStatus::Failed { .. } => Span::styled(
            "status \u{25cf} failed".to_string(),
            theme::error().add_modifier(Modifier::BOLD),
        ),
    };
    let results_span = Span::styled(
        format!("results {} / cap {}", state.events.len(), state.cap),
        theme::muted(),
    );
    let hint_span = if state.filter_edit.is_some() {
        Span::styled(
            "Enter commit \u{00b7} Esc cancel".to_string(),
            theme::muted(),
        )
    } else {
        Span::styled(
            "\u{2014} D/T/S/U/A edit \u{00b7} Enter run \u{00b7} N new \u{00b7} R reset \u{00b7} L raise cap \u{2014}"
                .to_string(),
            theme::muted(),
        )
    };
    let row1 = Line::from(vec![
        status_span,
        Span::raw("   "),
        results_span,
        Span::raw("   "),
        hint_span,
    ]);
    frame.render_widget(Paragraph::new(row1), chunks[1]);
}

fn field_chip(label_prefix: &'static str, field: FilterField, state: &EventsState) -> String {
    let value = state.filters.get(field);
    let editing = state
        .filter_edit
        .as_ref()
        .map(|(f, _)| *f)
        .is_some_and(|f| f == field);
    let shown = if value.is_empty() {
        "(any)".to_string()
    } else {
        value.to_string()
    };
    if editing {
        format!("{label_prefix} {shown}_")
    } else {
        format!("{label_prefix} {shown}")
    }
}

/// Returns the events to render in the results table, in display order
/// (top row first). In one-shot mode this is `state.events`; in watch
/// mode it's the rolling watch buffer reversed (newest at the top).
fn rows_for_render(state: &EventsState) -> Vec<&ProvenanceEventSummary> {
    if let Some(w) = state.watch() {
        w.buffer.iter().rev().map(|m| &m.summary).collect()
    } else {
        state.events.iter().collect()
    }
}

fn render_body(
    frame: &mut Frame,
    area: Rect,
    state: &EventsState,
    now: time::OffsetDateTime,
    cfg: &crate::timestamp::TimestampConfig,
) {
    let rows = rows_for_render(state);
    if matches!(state.status, EventsQueryStatus::Idle) && rows.is_empty() && state.watch().is_none()
    {
        render_empty_state(frame, area);
        return;
    }
    if let EventsQueryStatus::Running { percent, .. } = &state.status {
        let centered = Paragraph::new(Span::styled(
            format!("running query\u{2026} {percent}%"),
            theme::info(),
        ))
        .alignment(Alignment::Center);
        let mid = area.height.saturating_sub(1) / 2;
        let spot = Rect {
            x: area.x,
            y: area.y + mid,
            width: area.width,
            height: 1,
        };
        frame.render_widget(centered, spot);
        return;
    }
    // Otherwise (Done with events, or Failed, or Watch-mode tail),
    // render the real results list. On Failed the results list falls
    // through to its empty-state message; the global footer banner
    // is the single source of truth for the error.
    render_results_list(frame, area, state, &rows, now, cfg);
}

fn render_results_list(
    frame: &mut Frame,
    area: Rect,
    state: &EventsState,
    events: &[&ProvenanceEventSummary],
    now: time::OffsetDateTime,
    cfg: &crate::timestamp::TimestampConfig,
) {
    use ratatui::style::Style;
    use ratatui::widgets::{Cell, Row, Table};

    if events.is_empty() {
        let centered = Paragraph::new(Span::styled(
            "no events matched the query".to_string(),
            theme::muted(),
        ))
        .alignment(Alignment::Center);
        let mid = area.height.saturating_sub(1) / 2;
        let spot = Rect {
            x: area.x,
            y: area.y + mid,
            width: area.width,
            height: 1,
        };
        frame.render_widget(centered, spot);
        return;
    }

    let visible_rows = area.height.saturating_sub(1) as usize; // header row
    let selected = state.selected_row.unwrap_or(0);
    let scroll_offset = if visible_rows == 0 {
        0
    } else if selected >= visible_rows {
        selected + 1 - visible_rows
    } else {
        0
    };
    let end = events.len().min(scroll_offset + visible_rows);
    let window = &events[scroll_offset..end];

    let rows: Vec<Row> = window
        .iter()
        .enumerate()
        .map(|(idx, e)| {
            let abs_idx = scroll_offset + idx;
            let row_style = if Some(abs_idx) == state.selected_row {
                theme::cursor_row()
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(format_event_time(&e.event_time_iso, now, cfg)),
                Cell::from(e.event_type.clone()).style(EventType::from_wire(&e.event_type).style()),
                Cell::from(e.component_name.clone()),
                Cell::from(short_uuid(&e.flow_file_uuid)),
                Cell::from(
                    e.relationship
                        .as_deref()
                        .or(e.details.as_deref())
                        .unwrap_or_default()
                        .to_string(),
                ),
            ])
            .style(row_style)
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(15), // time (HH:MM:SS or Mon DD HH:MM:SS)
            Constraint::Length(22), // type (longest: ATTRIBUTES_MODIFIED = 20 chars)
            Constraint::Length(24), // component
            Constraint::Length(14), // file uuid
            Constraint::Fill(1),    // relationship (ROUTE) or event details
        ],
    )
    .header(
        Row::new(vec!["time", "type", "component", "uuid", "details"])
            .style(Style::default().add_modifier(Modifier::BOLD)),
    );
    frame.render_widget(table, area);
}

fn short_uuid(uuid: &str) -> String {
    let n = uuid.chars().count();
    if n <= 10 {
        uuid.to_string()
    } else {
        let head: String = uuid.chars().take(8).collect();
        let tail: String = uuid.chars().skip(n.saturating_sub(2)).collect();
        format!("{head}\u{2026}{tail}")
    }
}

fn format_event_time(
    iso: &str,
    now: time::OffsetDateTime,
    cfg: &crate::timestamp::TimestampConfig,
) -> String {
    match crate::timestamp::parse_nifi_timestamp(iso) {
        Some(dt) => crate::timestamp::format(dt, now, cfg, false),
        None => "--:--:--".to_string(),
    }
}

fn render_empty_state(frame: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "Events \u{2014} cluster-wide provenance search".to_string(),
            theme::accent().add_modifier(Modifier::BOLD),
        ))
        .alignment(Alignment::Center),
        Line::from(""),
        Line::from(Span::styled(
            "Set filters above, then press Enter to run.".to_string(),
            theme::muted(),
        ))
        .alignment(Alignment::Center),
        Line::from(""),
        Line::from(Span::styled("Typical queries:".to_string(), theme::muted()))
            .alignment(Alignment::Center),
        Line::from(Span::styled(
            "  t=last 15m  T=DROP,EXPIRE    \u{2192} what dropped recently?".to_string(),
            theme::muted(),
        ))
        .alignment(Alignment::Center),
        Line::from(Span::styled(
            "  t=last 1h   s=UpdateRecord   \u{2192} what has this processor touched?".to_string(),
            theme::muted(),
        ))
        .alignment(Alignment::Center),
        Line::from(Span::styled(
            "  u=8f2c\u{2026}                      \u{2192} goto Tracer instead".to_string(),
            theme::muted(),
        ))
        .alignment(Alignment::Center),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_detail_pane(
    frame: &mut Frame,
    area: Rect,
    state: &EventsState,
    now: time::OffsetDateTime,
    cfg: &crate::timestamp::TimestampConfig,
) {
    let inner = area;

    // In watch mode, resolve the focused event from the watch buffer
    // (newest-first display order). Attrs come from the same
    // `MatchedEvent` so the detail pane never needs to re-fetch.
    let watch_focus: Option<(&ProvenanceEventSummary, &[AttributeTriple])> =
        state.watch().and_then(|w| {
            let i = state.selected_row?;
            let len = w.buffer.len();
            let idx = len.checked_sub(i + 1)?;
            w.buffer.get(idx).map(|m| (&m.summary, m.attrs.as_slice()))
        });

    let (e, attrs): (&ProvenanceEventSummary, Option<&[AttributeTriple]>) = if let Some((s, a)) =
        watch_focus
    {
        (s, Some(a))
    } else if let Some(s) = state.selected_event() {
        // One-shot mode does not load attributes per event.
        (s, None)
    } else {
        let empty = state.watch().is_none_or(|w| w.buffer.is_empty()) && (state.events.is_empty());
        let hint = if empty {
            "".to_string()
        } else {
            "press ↑/↓ to select a row for detail".to_string()
        };
        let p = Paragraph::new(Span::styled(hint, theme::muted())).alignment(Alignment::Center);
        frame.render_widget(p, inner);
        return;
    };

    let type_style = EventType::from_wire(&e.event_type).style();
    let header = Line::from(vec![
        Span::styled(
            e.event_type.clone(),
            type_style.add_modifier(Modifier::BOLD),
        ),
        Span::raw(" \u{00b7} "),
        Span::styled(e.component_name.clone(), theme::accent()),
        Span::raw(" \u{00b7} "),
        Span::styled(
            format_event_time(&e.event_time_iso, now, cfg),
            theme::muted(),
        ),
        Span::raw(" \u{00b7} "),
        Span::styled(format!("flowfile {}", e.flow_file_uuid), theme::muted()),
    ]);

    let relationship_line = Line::from(vec![
        Span::styled("relationship".to_string(), theme::muted()),
        Span::raw("   "),
        Span::raw(
            e.relationship
                .clone()
                .unwrap_or_else(|| crate::theme::PLACEHOLDER_DASH.to_string()),
        ),
    ]);
    let component_line = Line::from(vec![
        Span::styled("component  ".to_string(), theme::muted()),
        Span::raw(e.component_name.clone()),
        Span::raw("   "),
        Span::styled("group  ".to_string(), theme::muted()),
        Span::raw(e.group_id.clone()),
    ]);
    let hints_line = Line::from(Span::styled(
        "g goto menu (Browser / Tracer) \u{00b7} Esc back \u{00b7} c copy uuid".to_string(),
        theme::muted(),
    ));

    let mut lines = vec![header, Line::from(""), relationship_line, component_line];
    if let Some(attrs) = attrs.filter(|a| !a.is_empty()) {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "attributes".to_string(),
            theme::muted(),
        )));
        for a in attrs {
            let value = a.current.as_deref().unwrap_or("(unset)");
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{}: ", a.key), theme::muted()),
                Span::raw(value.to_string()),
            ]));
        }
    }
    lines.push(Line::from(""));
    lines.push(hints_line);
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TEST_BACKEND_MEDIUM, test_backend};
    use insta::assert_snapshot;
    use ratatui::Terminal;

    fn render_to_string(state: &EventsState) -> String {
        let cfg = crate::timestamp::TimestampConfig::default();
        let backend = test_backend(TEST_BACKEND_MEDIUM);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, f.area(), state, &cfg)).unwrap();
        format!("{}", terminal.backend())
    }

    #[test]
    fn events_empty_state_renders() {
        let state = EventsState::new();
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_empty_state", render_to_string(&state));
        });
    }

    #[test]
    fn events_running_state_renders() {
        let mut state = EventsState::new();
        state.status = EventsQueryStatus::Running {
            query_id: Some("q-1".into()),
            submitted_at: SystemTime::UNIX_EPOCH,
            percent: 45,
        };
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_running_state", render_to_string(&state));
        });
    }

    #[test]
    fn events_failed_state_renders() {
        let mut state = EventsState::new();
        state.status = EventsQueryStatus::Failed {
            error: "connection refused".into(),
        };
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_failed_state", render_to_string(&state));
        });
    }

    #[test]
    fn events_done_with_results_renders() {
        use crate::client::ProvenanceEventSummary;
        let mut state = EventsState::new();
        state.status = EventsQueryStatus::Done {
            fetched_at: SystemTime::UNIX_EPOCH,
            truncated: false,
            took_ms: 842,
        };
        state.events = vec![
            ProvenanceEventSummary {
                event_id: 1,
                cluster_node_id: None,
                event_time_iso: "2026-04-13T08:12:15Z".into(),
                event_type: "DROP".into(),
                component_id: "proc-1".into(),
                component_name: "ControlRate".into(),
                component_type: "PROCESSOR".into(),
                group_id: "noisy-pipeline".into(),
                flow_file_uuid: "8f2ce90a-019d-1000-ffff-ffffe8c7c7a9".into(),
                relationship: Some("failure".into()),
                details: None,
            },
            ProvenanceEventSummary {
                event_id: 2,
                cluster_node_id: None,
                event_time_iso: "2026-04-13T08:12:16Z".into(),
                event_type: "ROUTE".into(),
                component_id: "proc-2".into(),
                component_name: "UpdateRecord".into(),
                component_type: "PROCESSOR".into(),
                group_id: "healthy-pipeline".into(),
                flow_file_uuid: "3b0e1234-019d-1000-ffff-ffffabcd1212".into(),
                relationship: Some("matched".into()),
                details: None,
            },
        ];
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_done_with_results", render_to_string(&state));
        });
    }

    #[test]
    fn events_detail_pane_with_selected_row_renders() {
        use crate::client::ProvenanceEventSummary;
        let mut state = EventsState::new();
        state.status = EventsQueryStatus::Done {
            fetched_at: SystemTime::UNIX_EPOCH,
            truncated: false,
            took_ms: 100,
        };
        state.events = vec![ProvenanceEventSummary {
            event_id: 1,
            cluster_node_id: None,
            event_time_iso: "2026-04-13T08:12:15Z".into(),
            event_type: "DROP".into(),
            component_id: "proc-1".into(),
            component_name: "ControlRate".into(),
            component_type: "PROCESSOR".into(),
            group_id: "noisy-pipeline".into(),
            flow_file_uuid: "8f2ce90a-019d-1000-ffff-ffffe8c7c7a9".into(),
            relationship: Some("failure".into()),
            details: None,
        }];
        state.selected_row = Some(0);
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!(
                "events_detail_pane_with_selected_row",
                render_to_string(&state)
            );
        });
    }

    fn watch_state_with_events() -> EventsState {
        use crate::client::{AttributeTriple, Predicate, ProvenanceEventSummary, ProvenanceQuery};
        use crate::view::events::state::{MatchedEvent, WatchSession, WatchStats, WatchStatus};
        use std::collections::VecDeque;

        let mut state = EventsState::new();
        let mut buffer = VecDeque::new();
        for id in 1..=3i64 {
            buffer.push_back(MatchedEvent {
                summary: ProvenanceEventSummary {
                    event_id: id,
                    cluster_node_id: None,
                    event_time_iso: "04/30/2026 10:42:08.000 UTC".into(),
                    event_type: "SEND".into(),
                    component_id: "abc".into(),
                    component_name: "UpdateRecord-fx-rate".into(),
                    component_type: "UpdateRecord".into(),
                    group_id: "g1".into(),
                    flow_file_uuid: format!("ff-aaaaaaaa-bbbb-cccc-dddd-{id:012}"),
                    relationship: None,
                    details: None,
                },
                attrs: vec![
                    AttributeTriple {
                        key: "filename".into(),
                        previous: None,
                        current: Some(format!("invoice-{id}.json")),
                    },
                    AttributeTriple {
                        key: "mime.type".into(),
                        previous: None,
                        current: Some("application/json".into()),
                    },
                ],
            });
        }
        state.enter_watch_mode(WatchSession {
            narrow: ProvenanceQuery {
                component_id: Some("abc".into()),
                ..Default::default()
            },
            predicate: Predicate::parse("filename =~ /^invoice-/").unwrap(),
            predicate_input: "filename =~ /^invoice-/".into(),
            buffer,
            buffer_cap: 2000,
            cursor: None,
            status: WatchStatus::Tailing,
            stats: WatchStats {
                events_per_sec_ewma: 12.5,
                last_poll_latency: Some(std::time::Duration::from_millis(250)),
                trimmed_total: 0,
                detail_fetch_errors: 0,
            },
            last_parse_error: None,
        });
        state.selected_row = Some(0);
        state
    }

    #[test]
    fn render_watch_mode_with_buffer() {
        use crate::client::{AttributeTriple, Predicate, ProvenanceEventSummary, ProvenanceQuery};
        use crate::view::events::state::{MatchedEvent, WatchSession, WatchStats, WatchStatus};
        use std::collections::VecDeque;

        let mut state = EventsState::new();
        let mut buffer = VecDeque::new();
        for id in 1..=3i64 {
            buffer.push_back(MatchedEvent {
                summary: ProvenanceEventSummary {
                    event_id: id,
                    cluster_node_id: None,
                    event_time_iso: "04/30/2026 10:42:08.000 UTC".into(),
                    event_type: "SEND".into(),
                    component_id: "abc".into(),
                    component_name: "UpdateRecord-fx-rate".into(),
                    component_type: "UpdateRecord".into(),
                    group_id: "g1".into(),
                    flow_file_uuid: format!("ff-aaaaaaaa-bbbb-cccc-dddd-{id:012}"),
                    relationship: None,
                    details: None,
                },
                attrs: vec![
                    AttributeTriple {
                        key: "filename".into(),
                        previous: None,
                        current: Some(format!("invoice-{id}.json")),
                    },
                    AttributeTriple {
                        key: "mime.type".into(),
                        previous: None,
                        current: Some("application/json".into()),
                    },
                ],
            });
        }
        state.enter_watch_mode(WatchSession {
            narrow: ProvenanceQuery {
                component_id: Some("abc".into()),
                ..Default::default()
            },
            predicate: Predicate::parse("filename =~ /^invoice-/").unwrap(),
            predicate_input: "filename =~ /^invoice-/".into(),
            buffer,
            buffer_cap: 2000,
            cursor: None,
            status: WatchStatus::Tailing,
            stats: WatchStats {
                events_per_sec_ewma: 12.5,
                last_poll_latency: Some(std::time::Duration::from_millis(250)),
                trimmed_total: 0,
                detail_fetch_errors: 0,
            },
            last_parse_error: None,
        });
        state.selected_row = Some(0);
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_watch_mode_with_buffer", render_to_string(&state));
        });
    }

    #[test]
    fn render_exit_watch_confirm_overlays_table() {
        let mut state = watch_state_with_events();
        let armed = state.request_exit_watch();
        assert!(armed, "buffered events should arm the confirm modal");
        insta::with_settings!({
            filters => vec![(r"last \d+[smhd] ago", "last __ ago")],
        }, {
            assert_snapshot!("events_exit_watch_confirm_overlay", render_to_string(&state));
        });
    }
}
