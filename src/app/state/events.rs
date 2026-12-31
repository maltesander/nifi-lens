//! Events tab key handler.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{AppState, PendingIntent, UpdateResult, ViewKeyHandler};
use crate::input::FilterField as InputFilterField;
use crate::input::{CommonVerb, EventsVerb, EventsWatchVerb, FocusAction, GoTarget, ViewVerb};
use crate::view::events::state::FilterField;

/// Convert `crate::input::FilterField` to `crate::view::events::state::FilterField`.
/// The two enums are structurally identical; this bridges the input layer to state.
fn input_field_to_state(f: InputFilterField) -> FilterField {
    match f {
        InputFilterField::Time => FilterField::Time,
        InputFilterField::Types => FilterField::Types,
        InputFilterField::Source => FilterField::Source,
        InputFilterField::Uuid => FilterField::Uuid,
        InputFilterField::Attr => FilterField::Attr,
    }
}

/// Zero-sized dispatch struct for the Events tab.
pub(crate) struct EventsHandler;

impl ViewKeyHandler for EventsHandler {
    fn handle_verb(state: &mut AppState, verb: ViewVerb) -> Option<UpdateResult> {
        if state.events.exit_watch_pending {
            // The confirm modal is open: no verb is dispatched. The
            // text-input bypass routes y/N/Esc through
            // `handle_text_input::handle_exit_watch_confirm`.
            return Some(UpdateResult::default());
        }
        let ev = match verb {
            ViewVerb::Events(v) => v,
            ViewVerb::EventsWatch(v) => return handle_watch_verb(state, v),
            _ => return None,
        };

        match ev {
            EventsVerb::EditField(input_field) => {
                let field = input_field_to_state(input_field);
                // If in row-nav mode, exit it first and switch to filter edit.
                if state.events.selected_row.is_some() {
                    state.events.leave_row_nav();
                }
                state.events.enter_filter_edit(field);
            }
            EventsVerb::NewQuery => {
                // new_query() clears results and resets to Idle, no intent needed.
                // The user can press Enter (Descend) afterwards to actually run.
                state.events.new_query();
            }
            EventsVerb::Reset => {
                state.events.reset_filters();
            }
            EventsVerb::RaiseCap => {
                state.events.raise_cap();
            }
            EventsVerb::Common(CommonVerb::Refresh) => {
                if let Some(r) = submit_query(state) {
                    return Some(r);
                }
            }
            // OpenSearch / SearchNext / SearchPrev / Copy / Close are not
            // bound at the Events top-level (Esc is FocusAction::Ascend, copy
            // and search are not exposed). Keep the match exhaustive.
            EventsVerb::Common(
                CommonVerb::Copy
                | CommonVerb::OpenSearch
                | CommonVerb::SearchNext
                | CommonVerb::SearchPrev
                | CommonVerb::Close,
            ) => {}
        }
        Some(UpdateResult {
            redraw: true,
            intent: None,
            sparkline_followup: None,
            queue_listing_followup: None,
            tracer_diff_followup: None,
        })
    }

    fn handle_focus(state: &mut AppState, action: FocusAction) -> Option<UpdateResult> {
        if state.events.exit_watch_pending {
            // The confirm modal is open: no focus action either. The
            // text-input bypass owns Esc → cancel; everything else is
            // swallowed.
            return Some(UpdateResult::default());
        }
        // If a field is being edited, Descend commits and Ascend cancels.
        // This path is defensive, normally text-input bypass handles edits.
        if state.events.filter_edit.is_some() {
            return match action {
                FocusAction::Descend => {
                    state.events.commit_filter_edit();
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::Ascend => {
                    state.events.cancel_filter_edit();
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                _ => None,
            };
        }

        // Mode B: row selected.
        if state.events.selected_row.is_some() {
            return match action {
                FocusAction::Up => {
                    // At the top row (index 0), Up exits row-nav back to filter bar.
                    if state.events.selected_row == Some(0) {
                        state.events.leave_row_nav();
                    } else {
                        state.events.move_selection_up();
                    }
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::Down => {
                    state.events.move_selection_down();
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::Ascend => {
                    state.events.leave_row_nav();
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::PageUp => {
                    // Page up through results: go back 10 rows.
                    for _ in 0..10 {
                        if state.events.selected_row == Some(0) {
                            break;
                        }
                        state.events.move_selection_up();
                    }
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::PageDown => {
                    // Page down through results: go forward 10 rows.
                    for _ in 0..10 {
                        let max = state.events.current_row_count().saturating_sub(1);
                        if state.events.selected_row == Some(max) {
                            break;
                        }
                        state.events.move_selection_down();
                    }
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                // Descend on a row: no deeper structure, return None.
                FocusAction::Descend => None,
                // Tab/Shift+Tab from row list returns to filter bar.
                FocusAction::NextPane | FocusAction::PrevPane => {
                    state.events.leave_row_nav();
                    Some(UpdateResult {
                        redraw: true,
                        intent: None,
                        sparkline_followup: None,
                        queue_listing_followup: None,
                        tracer_diff_followup: None,
                    })
                }
                FocusAction::Left | FocusAction::Right | FocusAction::First | FocusAction::Last => {
                    None
                }
            };
        }

        // Mode A: filter bar, no row selected, no field edit.
        match action {
            FocusAction::Down => {
                // Descend into results list.
                state.events.enter_row_nav();
                Some(UpdateResult {
                    redraw: true,
                    intent: None,
                    sparkline_followup: None,
                    queue_listing_followup: None,
                    tracer_diff_followup: None,
                })
            }
            FocusAction::Left | FocusAction::Right => None,
            FocusAction::Descend => {
                // Enter on the filter bar submits a one-shot query, but
                // only when not in watch mode. Watch mode owns Enter via
                // EventsWatchVerb::CommitPredicate (when predicate is
                // focused, via text-input bypass) or as a no-op
                // otherwise.
                if state.events.watch().is_some() {
                    None
                } else {
                    submit_query(state)
                }
            }
            FocusAction::Ascend => {
                // Esc leaves watch mode. In a one-shot query it does nothing.
                state.events.watch()?;
                if !state.events.request_exit_watch() {
                    state.pending_events_watch_restart = true;
                }
                redraw()
            }
            // Tab from filter bar enters row-nav (selects first row).
            FocusAction::NextPane => {
                state.events.enter_row_nav();
                Some(UpdateResult {
                    redraw: true,
                    intent: None,
                    sparkline_followup: None,
                    queue_listing_followup: None,
                    tracer_diff_followup: None,
                })
            }
            // Shift+Tab at filter bar: already at top pane, nothing to do.
            FocusAction::PrevPane => None,
            FocusAction::Up
            | FocusAction::PageUp
            | FocusAction::PageDown
            | FocusAction::First
            | FocusAction::Last => None,
        }
    }

    /// Events always has a local descent target (at minimum: submit a query from
    /// the filter bar). Return `None` so Enter never triggers a cross-link goto.
    fn default_cross_link(_state: &AppState) -> Option<GoTarget> {
        None
    }

    fn is_text_input_focused(state: &AppState) -> bool {
        state.events.filter_edit.is_some()
            || state.events.predicate_input_focused()
            || state.events.exit_watch_pending
    }

    fn blocks_app_shortcuts(state: &AppState) -> bool {
        state.events.filter_edit.is_some()
            || state.events.predicate_input_focused()
            || state.events.exit_watch_pending
    }

    fn handle_text_input(state: &mut AppState, key: KeyEvent) -> Option<UpdateResult> {
        if !super::is_text_key(key) {
            return None;
        }
        // The exit-watch confirm modal shadows every other key handler
        // when armed. Only `y`/`n`/`Esc` resolve it.
        if state.events.exit_watch_pending {
            return handle_exit_watch_confirm(state, key);
        }
        if state.events.predicate_input_focused() {
            return handle_predicate_edit(state, key);
        }
        if state.events.filter_edit.is_some() {
            handle_filter_edit(state, key)
        } else {
            None
        }
    }
}

fn redraw() -> Option<UpdateResult> {
    Some(UpdateResult {
        redraw: true,
        intent: None,
        sparkline_followup: None,
        queue_listing_followup: None,
        tracer_diff_followup: None,
    })
}

/// Ask the app loop to restart the watch worker with a new predicate. The
/// cursor is dropped, so events that the old predicate rejected are looked at
/// again.
fn restart_watch_from_the_start(state: &mut AppState) {
    if let Some(w) = state.events.watch_mut() {
        w.cursor = None;
    }
    state.pending_events_watch_restart = true;
}

fn submit_query(state: &mut AppState) -> Option<UpdateResult> {
    // Transition to Running immediately so the UI shows "running …"
    // even before the worker's first payload arrives.
    state.events.status = crate::view::events::state::EventsQueryStatus::Running {
        query_id: None,
        submitted_at: std::time::SystemTime::now(),
        percent: 0,
    };
    state.events.events.clear();
    state.events.selected_row = None;
    let query = state.events.build_query();
    Some(UpdateResult {
        redraw: true,
        intent: Some(PendingIntent::RunProvenanceQuery { query }),
        sparkline_followup: None,
        queue_listing_followup: None,
        tracer_diff_followup: None,
    })
}

fn handle_filter_edit(state: &mut AppState, key: KeyEvent) -> Option<UpdateResult> {
    match key.code {
        KeyCode::Esc => {
            state.events.cancel_filter_edit();
            redraw()
        }
        KeyCode::Enter => {
            state.events.commit_filter_edit();
            redraw()
        }
        KeyCode::Backspace => {
            state.events.pop_filter_char();
            redraw()
        }
        KeyCode::Char('v') if key.modifiers == KeyModifiers::CONTROL => {
            super::paste_into(state, |s, ch| s.events.push_filter_char(ch));
            redraw()
        }
        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
            let text = state
                .events
                .current_filter_value()
                .unwrap_or_default()
                .to_owned();
            if super::cut_to_clipboard(state, text) {
                while state
                    .events
                    .current_filter_value()
                    .is_some_and(|v| !v.is_empty())
                {
                    state.events.pop_filter_char();
                }
            }
            redraw()
        }
        KeyCode::Char(ch) => {
            state.events.push_filter_char(ch);
            redraw()
        }
        _ => Some(UpdateResult::default()),
    }
}

/// Handle a raw `KeyEvent` while the watch-strip predicate input is
/// focused. Mirrors `handle_filter_edit` for the predicate buffer.
/// Esc unfocuses (returns to row nav); Enter commits the predicate
/// (parse error keeps focus).
fn handle_predicate_edit(state: &mut AppState, key: KeyEvent) -> Option<UpdateResult> {
    match key.code {
        KeyCode::Esc => {
            state.events.unfocus_predicate();
            redraw()
        }
        KeyCode::Enter => {
            match state.events.commit_predicate() {
                Ok(()) => {
                    state.events.unfocus_predicate();
                    restart_watch_from_the_start(state);
                }
                Err(_e) => {
                    // Parse error stays sticky on `WatchSession.last_parse_error`
                    // (set by `commit_predicate` itself); the watch strip
                    // renders it inline. Keep predicate-input focus so
                    // the user can fix and retry without re-pressing `w`.
                }
            }
            redraw()
        }
        KeyCode::Backspace => {
            state.events.pop_predicate_char();
            redraw()
        }
        KeyCode::Char('v') if key.modifiers == KeyModifiers::CONTROL => {
            super::paste_into(state, |s, ch| s.events.push_predicate_char(ch));
            redraw()
        }
        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
            let text = state
                .events
                .watch()
                .map(|w| w.predicate_input.clone())
                .unwrap_or_default();
            if super::cut_to_clipboard(state, text)
                && let Some(w) = state.events.watch_mut()
            {
                w.predicate_input.clear();
            }
            redraw()
        }
        KeyCode::Char(ch) => {
            state.events.push_predicate_char(ch);
            redraw()
        }
        _ => Some(UpdateResult::default()),
    }
}

/// Handle a raw `KeyEvent` while the discard-watch confirm modal is
/// armed. Only `y` / `Y` confirm; `n` / `N` / `Esc` cancel. Every
/// other key is swallowed (returns a redraw) so it can't leak into
/// the underlying view.
fn handle_exit_watch_confirm(state: &mut AppState, key: KeyEvent) -> Option<UpdateResult> {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            state.events.confirm_exit_watch();
            // Without a session the restart only stops the worker.
            state.pending_events_watch_restart = true;
            redraw()
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            state.events.cancel_exit_watch();
            redraw()
        }
        _ => Some(UpdateResult::default()),
    }
}

/// Dispatch an [`EventsWatchVerb`]. Called from `handle_verb` whenever
/// the keymap claims a watch chord (i.e., when the Events tab is in
/// watch sub-mode).
fn handle_watch_verb(state: &mut AppState, verb: EventsWatchVerb) -> Option<UpdateResult> {
    use crate::view::events::state::{WatchSession, WatchStatus};
    match verb {
        EventsWatchVerb::EditPredicate => {
            // First press of `w` on Events in one-shot mode:
            // transition into watch mode, seeding the narrow from
            // whatever the user already set in the filter bar.
            // `from_query` decides Waiting vs NarrowRequired status
            // based on `can_start`.
            if state.events.watch().is_none() {
                let narrow = state.events.build_query();
                let session =
                    WatchSession::from_query(narrow, state.events_config.watch_buffer_size);
                state.events.enter_watch_mode(session);
            }
            state.events.focus_predicate();
        }
        EventsWatchVerb::CommitPredicate => {
            // Normally `handle_predicate_edit` takes this key first.
            if state.events.predicate_input_focused() {
                match state.events.commit_predicate() {
                    Ok(()) => {
                        state.events.unfocus_predicate();
                        restart_watch_from_the_start(state);
                    }
                    Err(_e) => {
                        // Sticky error rendered by widget::watch_strip.
                    }
                }
            }
        }
        EventsWatchVerb::UnfocusPredicate => {
            // Normally `handle_predicate_edit` takes this key first.
            state.events.unfocus_predicate();
        }
        EventsWatchVerb::Pause => {
            if let Some(w) = state.events.watch_mut() {
                w.status = match &w.status {
                    WatchStatus::Tailing | WatchStatus::Waiting | WatchStatus::Failed { .. } => {
                        WatchStatus::Paused
                    }
                    WatchStatus::Paused => WatchStatus::Waiting,
                    WatchStatus::NarrowRequired => WatchStatus::NarrowRequired,
                };
                // The app loop stops the worker of a paused watch and starts
                // one for a resumed watch.
                state.pending_events_watch_restart = true;
            }
        }
        EventsWatchVerb::ClearBuffer => {
            if let Some(w) = state.events.watch_mut() {
                w.buffer.clear();
                w.stats.trimmed_total = 0;
            }
            // Drop any stale row selection, buffer indices are gone.
            state.events.selected_row = None;
        }
        EventsWatchVerb::Common(_) => {}
    }
    redraw()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fresh_state, key, tiny_config};
    use super::super::update;
    use crate::app::state::{PendingIntent, ViewId, ViewKeyHandler};
    use crate::client::ProvenanceEventSummary;
    use crate::event::{AppEvent, EventsPayload, ViewPayload};
    use crate::view::events::state::FilterField;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::time::SystemTime;

    fn make_event(id: i64) -> ProvenanceEventSummary {
        ProvenanceEventSummary {
            event_id: id,
            cluster_node_id: None,
            event_time_iso: "2026-04-13T10:00:00Z".into(),
            event_type: "DROP".into(),
            component_id: "p".into(),
            component_name: "P".into(),
            component_type: "PROCESSOR".into(),
            group_id: "g".into(),
            flow_file_uuid: format!("uuid-{id}"),
            relationship: None,
            details: None,
        }
    }

    fn seed_events_with_results(state: &mut crate::app::state::AppState, n: usize) {
        let c = tiny_config();
        let events: Vec<ProvenanceEventSummary> = (1..=(n as i64)).map(make_event).collect();
        update(
            state,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            state,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events,
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
    }

    #[test]
    fn shift_d_on_filter_bar_enters_time_edit() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        update(&mut s, key(KeyCode::Char('D'), KeyModifiers::SHIFT), &c);
        assert_eq!(
            s.events.filter_edit.as_ref().map(|(f, _)| *f),
            Some(FilterField::Time)
        );
    }

    #[test]
    fn capital_t_on_filter_bar_enters_types_edit() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        update(&mut s, key(KeyCode::Char('T'), KeyModifiers::SHIFT), &c);
        assert_eq!(
            s.events.filter_edit.as_ref().map(|(f, _)| *f),
            Some(FilterField::Types)
        );
    }

    #[test]
    fn filter_edit_esc_cancels_and_restores() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        s.events.filters.source = "old".into();
        update(&mut s, key(KeyCode::Char('S'), KeyModifiers::SHIFT), &c);
        update(&mut s, key(KeyCode::Char('X'), KeyModifiers::SHIFT), &c);
        assert_eq!(s.events.filters.source, "oldX");
        update(&mut s, key(KeyCode::Esc, KeyModifiers::NONE), &c);
        assert!(s.events.filter_edit.is_none());
        assert_eq!(s.events.filters.source, "old");
    }

    #[test]
    fn shift_r_on_filter_bar_resets_filters() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        s.events.filters.source = "proc-1".into();
        update(&mut s, key(KeyCode::Char('R'), KeyModifiers::SHIFT), &c);
        assert!(s.events.filters.source.is_empty());
    }

    #[test]
    fn capital_l_raises_cap() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        assert_eq!(s.events.cap, 500);
        update(&mut s, key(KeyCode::Char('L'), KeyModifiers::SHIFT), &c);
        assert_eq!(s.events.cap, 5000);
    }

    #[test]
    fn j_from_filter_bar_with_results_enters_row_nav() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = make_event(1);
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(0));
    }

    #[test]
    fn row_nav_esc_returns_to_filter_bar() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = make_event(1);
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        s.events.enter_row_nav();
        update(&mut s, key(KeyCode::Esc, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, None);
    }

    #[test]
    fn g_opens_goto_menu_then_down_enter_emits_trace_by_uuid_cross_link() {
        use crate::app::state::Modal;
        use crate::intent::CrossLink;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = ProvenanceEventSummary {
            event_id: 1,
            cluster_node_id: None,
            event_time_iso: "2026-04-13T10:00:00Z".into(),
            event_type: "DROP".into(),
            component_id: "p".into(),
            component_name: "P".into(),
            component_type: "PROCESSOR".into(),
            group_id: "g".into(),
            flow_file_uuid: "ffuuid-42".into(),
            relationship: None,
            details: None,
        };
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        s.events.enter_row_nav();
        // `g` opens the goto menu (Browser + Tracer are both available).
        let r_g = update(&mut s, key(KeyCode::Char('g'), KeyModifiers::NONE), &c);
        assert!(r_g.intent.is_none());
        assert!(matches!(s.modal, Some(Modal::GotoMenu(_))));
        // Down selects index 1 = Tracer (Browser is 0, Tracer is 1).
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        // Enter confirms the Tracer target.
        let r = update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);
        match r.intent {
            Some(crate::app::state::PendingIntent::Goto(CrossLink::TraceByUuid { uuid })) => {
                assert_eq!(uuid, "ffuuid-42");
            }
            other => panic!("expected TraceByUuid, got {other:?}"),
        }
    }

    #[test]
    fn shift_d_in_row_nav_enters_time_filter_edit_not_trace() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = make_event(1);
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        s.events.enter_row_nav();
        // `Shift+D` in row-nav mode must enter Time filter edit, not trace.
        let r = update(&mut s, key(KeyCode::Char('D'), KeyModifiers::SHIFT), &c);
        assert!(
            r.intent.is_none(),
            "Shift+D in row-nav must not emit a TraceByUuid intent"
        );
        assert_eq!(
            s.events.filter_edit.as_ref().map(|(f, _)| *f),
            Some(FilterField::Time),
            "Shift+D in row-nav must enter Time filter edit mode"
        );
        // Row-nav must be exited when entering filter edit.
        assert!(
            s.events.selected_row.is_none(),
            "row-nav must be exited when entering filter edit"
        );
    }

    #[test]
    fn events_row_nav_uses_arrows_only_no_jk() {
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let make_ev = |id: i64| make_event(id);
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![make_ev(1), make_ev(2)],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );

        // j does NOT enter row nav.
        update(&mut s, key(KeyCode::Char('j'), KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, None, "j does not enter row nav");

        // Down enters row nav.
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(0), "Down enters row nav");

        // From Mode B: Down moves selection forward.
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(1), "Down moves selection down");

        // Up at row 1 moves to row 0.
        update(&mut s, key(KeyCode::Up, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(0), "Up moves selection up");

        // Up at row 0 exits row nav back to filter bar.
        update(&mut s, key(KeyCode::Up, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, None, "Up at top row exits row nav");

        // Re-enter Mode B and confirm Up moves selection up after Down.
        s.events.enter_row_nav();
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(1));
        update(&mut s, key(KeyCode::Up, KeyModifiers::NONE), &c);
        assert_eq!(s.events.selected_row, Some(0), "Up moves selection up");
    }

    #[tokio::test]
    async fn goto_menu_tracer_then_outcome_switches_to_tracer_tab() {
        use crate::app::state::Modal;
        use crate::event::{IntentOutcome, ViewPayload};
        use crate::intent::CrossLink;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = ProvenanceEventSummary {
            event_id: 1,
            cluster_node_id: None,
            event_time_iso: "2026-04-13T10:00:00Z".into(),
            event_type: "DROP".into(),
            component_id: "p".into(),
            component_name: "P".into(),
            component_type: "PROCESSOR".into(),
            group_id: "g".into(),
            flow_file_uuid: "ffuuid-42".into(),
            relationship: None,
            details: None,
        };
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        s.events.enter_row_nav();

        // `g` opens the goto menu; Down selects Tracer (index 1); Enter confirms.
        update(&mut s, key(KeyCode::Char('g'), KeyModifiers::NONE), &c);
        assert!(matches!(s.modal, Some(Modal::GotoMenu(_))));
        update(&mut s, key(KeyCode::Down, KeyModifiers::NONE), &c);
        let r = update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);
        assert!(matches!(
            r.intent,
            Some(crate::app::state::PendingIntent::Goto(
                CrossLink::TraceByUuid { .. }
            ))
        ));
        assert_eq!(s.current_tab, ViewId::Events);

        let join = tokio::spawn(async {});
        let abort = join.abort_handle();
        let outcome = IntentOutcome::TracerLineageStarted {
            uuid: "ffuuid-42".to_string(),
            abort,
        };
        update(&mut s, AppEvent::IntentOutcome(Ok(outcome)), &c);
        assert_eq!(s.current_tab, ViewId::Tracer);
    }

    #[test]
    fn g_goto_menu_enter_emits_open_in_browser_cross_link() {
        use crate::app::state::Modal;
        use crate::intent::CrossLink;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        let e = ProvenanceEventSummary {
            event_id: 1,
            cluster_node_id: None,
            event_time_iso: "2026-04-13T10:00:00Z".into(),
            event_type: "DROP".into(),
            component_id: "proc-42".into(),
            component_name: "P".into(),
            component_type: "PROCESSOR".into(),
            group_id: "pg-9".into(),
            flow_file_uuid: "u".into(),
            relationship: None,
            details: None,
        };
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryStarted {
                query_id: "q".into(),
            })),
            &c,
        );
        update(
            &mut s,
            AppEvent::Data(ViewPayload::Events(EventsPayload::QueryDone {
                query_id: "q".into(),
                events: vec![e],
                fetched_at: SystemTime::now(),
                truncated: false,
            })),
            &c,
        );
        s.events.enter_row_nav();
        // `g` opens the goto menu; Enter selects index 0 = Browser.
        update(&mut s, key(KeyCode::Char('g'), KeyModifiers::NONE), &c);
        assert!(matches!(s.modal, Some(Modal::GotoMenu(_))));
        let r = update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);
        match r.intent {
            Some(crate::app::state::PendingIntent::Goto(CrossLink::OpenInBrowser {
                component_id,
                group_id,
            })) => {
                assert_eq!(component_id, "proc-42");
                assert_eq!(group_id, "pg-9");
            }
            other => panic!("expected OpenInBrowser, got {other:?}"),
        }
    }

    // ---- New tests for typed handle_verb / handle_focus ----

    #[test]
    fn filter_field_letters_still_enter_edit() {
        use crate::input::{EventsVerb, FilterField as InputFilterField, ViewVerb};
        use crate::view::events::state::FilterField as StateFilterField;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;

        let _ = super::EventsHandler::handle_verb(
            &mut s,
            ViewVerb::Events(EventsVerb::EditField(InputFilterField::Source)),
        );
        // After the verb, filter_edit should be set for Source.
        assert!(
            super::EventsHandler::is_text_input_focused(&s),
            "is_text_input_focused should be true after EditField verb"
        );
        assert_eq!(
            s.events.filter_edit.as_ref().map(|(f, _)| *f),
            Some(StateFilterField::Source)
        );
    }

    #[test]
    fn enter_on_filter_bar_submits_query() {
        use crate::input::FocusAction;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        // No field edit, no row selected, filter bar root.
        assert!(s.events.filter_edit.is_none());
        assert!(s.events.selected_row.is_none());

        let r = super::EventsHandler::handle_focus(&mut s, FocusAction::Descend)
            .expect("Descend consumed on filter bar");
        assert!(matches!(
            r.intent,
            Some(PendingIntent::RunProvenanceQuery { .. })
        ));
    }

    #[test]
    fn down_from_filter_bar_enters_results() {
        use crate::input::FocusAction;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        seed_events_with_results(&mut s, 3);
        super::EventsHandler::handle_focus(&mut s, FocusAction::Down);
        // After Down from filter bar with results present, selected_row should be Some.
        assert!(
            s.events.selected_row.is_some(),
            "selected_row should be Some after Down from filter bar"
        );
    }

    #[test]
    fn no_enter_fallback_for_events() {
        let s = fresh_state();
        assert!(super::EventsHandler::default_cross_link(&s).is_none());
    }

    #[test]
    fn next_pane_from_filter_bar_enters_row_nav() {
        use crate::input::FocusAction;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        seed_events_with_results(&mut s, 3);
        assert!(s.events.selected_row.is_none());
        let r = super::EventsHandler::handle_focus(&mut s, FocusAction::NextPane);
        assert!(r.unwrap().redraw);
        assert!(s.events.selected_row.is_some());
    }

    #[test]
    fn next_pane_from_event_list_returns_to_filter_bar() {
        use crate::input::FocusAction;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        seed_events_with_results(&mut s, 3);
        s.events.enter_row_nav();
        assert!(s.events.selected_row.is_some());
        super::EventsHandler::handle_focus(&mut s, FocusAction::NextPane);
        assert!(s.events.selected_row.is_none());
    }

    #[test]
    fn left_right_unmapped_in_filter_bar_mode() {
        use crate::input::FocusAction;
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        assert!(s.events.selected_row.is_none());
        assert!(super::EventsHandler::handle_focus(&mut s, FocusAction::Left).is_none());
        assert!(super::EventsHandler::handle_focus(&mut s, FocusAction::Right).is_none());
    }

    #[test]
    fn w_on_oneshot_events_enters_watch_mode_and_focuses_predicate() {
        use crate::view::events::state::{EventsMode, WatchStatus};
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        // Seed a narrow via the existing filter bar so the transition
        // produces a Waiting (not NarrowRequired) status.
        s.events.filters.source = "abc-component".into();

        update(&mut s, key(KeyCode::Char('w'), KeyModifiers::NONE), &c);

        // Mode flipped to Watch; predicate focused.
        assert!(matches!(s.events.mode, EventsMode::Watch(_)));
        assert!(s.events.predicate_input_focused());
        let watch = s.events.watch().expect("watch mode active");
        assert_eq!(watch.narrow.component_id.as_deref(), Some("abc-component"));
        assert!(matches!(watch.status, WatchStatus::Waiting));
    }

    #[test]
    fn w_with_default_filters_starts_waiting() {
        // The default "last 15m" window is narrow enough to poll.
        use crate::view::events::state::WatchStatus;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;

        update(&mut s, key(KeyCode::Char('w'), KeyModifiers::NONE), &c);

        let watch = s.events.watch().expect("watch mode active");
        assert!(matches!(watch.status, WatchStatus::Waiting));
        assert!(s.events.predicate_input_focused());
    }

    #[test]
    fn predicate_commit_sets_pending_events_watch_restart() {
        use crate::view::events::state::WatchSession;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        // Enter watch mode and focus the predicate input.
        s.events
            .enter_watch_mode(WatchSession::new_for_component("xyz".into(), &c));
        s.events.focus_predicate();
        // Type a valid predicate.
        for ch in "filename = ok".chars() {
            update(&mut s, key(KeyCode::Char(ch), KeyModifiers::NONE), &c);
        }
        assert!(
            !s.pending_events_watch_restart,
            "flag should still be false before Enter"
        );

        // Press Enter: the commit succeeds and sets the flag so the
        // main loop respawns the worker with the new predicate.
        update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);

        assert!(
            s.pending_events_watch_restart,
            "flag must be set on successful commit"
        );
        // And focus dropped, predicate now active.
        assert!(!s.events.predicate_input_focused());
        assert_eq!(s.events.watch().unwrap().predicate.clauses().len(), 1);
    }

    #[test]
    fn predicate_commit_failure_does_not_set_restart_flag() {
        use crate::view::events::state::WatchSession;
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        s.events
            .enter_watch_mode(WatchSession::new_for_component("xyz".into(), &c));
        s.events.focus_predicate();
        for ch in "filename matches /bad/".chars() {
            update(&mut s, key(KeyCode::Char(ch), KeyModifiers::NONE), &c);
        }
        update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);

        // Commit failed → no restart, focus retained, error stored.
        assert!(!s.pending_events_watch_restart);
        assert!(s.events.predicate_input_focused());
        assert!(s.events.watch().unwrap().last_parse_error.is_some());
    }

    #[test]
    fn w_on_already_watching_just_focuses_predicate() {
        use crate::view::events::state::{EventsMode, WatchSession, WatchStatus};
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        // Pre-seed an active watch session.
        let session = WatchSession::new_for_component("xyz".into(), &c);
        s.events.enter_watch_mode(session);
        let prior_buffer_cap = s.events.watch().unwrap().buffer_cap;

        update(&mut s, key(KeyCode::Char('w'), KeyModifiers::NONE), &c);

        // Still in watch mode (not re-entered), predicate focused, buffer_cap unchanged.
        assert!(matches!(s.events.mode, EventsMode::Watch(_)));
        assert!(s.events.predicate_input_focused());
        let watch = s.events.watch().unwrap();
        assert_eq!(watch.buffer_cap, prior_buffer_cap);
        assert_eq!(watch.narrow.component_id.as_deref(), Some("xyz"));
        // Status was Waiting after new_for_component; the second `w`
        // shouldn't have replaced the session.
        assert!(matches!(watch.status, WatchStatus::Waiting));
    }

    #[test]
    fn w_uses_the_configured_buffer_size() {
        let mut c = tiny_config();
        c.events.watch_buffer_size = 123;
        let mut s = crate::app::state::AppState::new(
            "dev".into(),
            semver::Version::new(2, 9, 0),
            &c,
            "https://nifi.test:8443".into(),
        );
        s.current_tab = ViewId::Events;
        update(&mut s, key(KeyCode::Char('w'), KeyModifiers::NONE), &c);
        assert_eq!(s.events.watch().unwrap().buffer_cap, 123);
    }

    #[test]
    fn p_asks_the_app_loop_to_stop_and_restart_the_watch_worker() {
        use crate::view::events::state::{WatchSession, WatchStatus};
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        s.events
            .enter_watch_mode(WatchSession::new_for_component("xyz".into(), &c));

        update(&mut s, key(KeyCode::Char('p'), KeyModifiers::NONE), &c);
        assert!(matches!(
            s.events.watch().unwrap().status,
            WatchStatus::Paused
        ));
        assert!(s.pending_events_watch_restart, "pause must stop the worker");

        s.pending_events_watch_restart = false;
        update(&mut s, key(KeyCode::Char('p'), KeyModifiers::NONE), &c);
        assert!(matches!(
            s.events.watch().unwrap().status,
            WatchStatus::Waiting
        ));
        assert!(s.pending_events_watch_restart, "resume must start it again");
    }

    #[test]
    fn a_new_predicate_scans_the_window_again() {
        use crate::view::events::state::{TailCursor, WatchSession};
        let mut s = fresh_state();
        let c = tiny_config();
        s.current_tab = ViewId::Events;
        s.events
            .enter_watch_mode(WatchSession::new_for_component("xyz".into(), &c));
        s.events.watch_mut().unwrap().cursor = Some(TailCursor {
            last_event_time: SystemTime::now(),
        });
        s.events.focus_predicate();
        for ch in "a = b".chars() {
            update(&mut s, key(KeyCode::Char(ch), KeyModifiers::NONE), &c);
        }
        update(&mut s, key(KeyCode::Enter, KeyModifiers::NONE), &c);
        assert!(s.events.watch().unwrap().cursor.is_none());
    }

    fn watching_with_one_match() -> crate::app::state::AppState {
        use crate::view::events::state::{MatchedEvent, WatchSession};
        let mut s = fresh_state();
        s.current_tab = ViewId::Events;
        let mut session = WatchSession::new_for_component("xyz".into(), &tiny_config());
        session.buffer.push_back(MatchedEvent {
            summary: make_event(1),
            attrs: vec![],
        });
        s.events.enter_watch_mode(session);
        s
    }

    #[test]
    fn esc_in_watch_mode_asks_before_discarding_matches() {
        let mut s = watching_with_one_match();
        let c = tiny_config();
        update(&mut s, key(KeyCode::Esc, KeyModifiers::NONE), &c);
        assert!(s.events.exit_watch_pending);
        assert!(!s.pending_events_watch_restart);

        update(&mut s, key(KeyCode::Char('n'), KeyModifiers::NONE), &c);
        assert!(s.events.watch().is_some());

        update(&mut s, key(KeyCode::Esc, KeyModifiers::NONE), &c);
        update(&mut s, key(KeyCode::Char('y'), KeyModifiers::NONE), &c);
        assert!(s.events.watch().is_none());
        assert!(
            s.pending_events_watch_restart,
            "the main loop must stop the watch worker"
        );
    }

    #[test]
    fn esc_in_watch_mode_with_no_matches_exits_directly() {
        let mut s = watching_with_one_match();
        s.events.watch_mut().unwrap().buffer.clear();
        update(
            &mut s,
            key(KeyCode::Esc, KeyModifiers::NONE),
            &tiny_config(),
        );
        assert!(s.events.watch().is_none());
        assert!(s.pending_events_watch_restart);
    }
}
