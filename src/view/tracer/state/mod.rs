//! TracerState: pure data skeleton for the Tracer tab.
//!
//! The sum type `TracerMode` drives which sub-view is rendered and which
//! key bindings are active. All fields are mutated exclusively on the UI
//! task via `apply_payload`.

use std::time::SystemTime;

use tokio::task::AbortHandle;

use crate::app::navigation::ListNavigation;
use crate::client::{AttributeTriple, ContentRender, ContentSide};
use crate::widget::text::offset_u16;

use crate::event::TracerPayload;

mod entry_types;
mod lineage_types;

pub use entry_types::*;
pub use lineage_types::*;

// ── Top-level state ──────────────────────────────────────────────────────────

/// Full mutable state for the Tracer tab.
#[derive(Debug)]
pub struct TracerState {
    /// Which sub-view is currently active.
    pub mode: TracerMode,
    /// Last error message from any async operation in this tab.
    pub last_error: Option<String>,
    /// Open content viewer modal, if any.
    pub content_modal: Option<ContentModalState>,
}

impl TracerState {
    /// Creates a fresh `TracerState` starting in the UUID entry screen.
    pub fn new() -> Self {
        Self {
            mode: TracerMode::Entry(EntryState::default()),
            last_error: None,
            content_modal: None,
        }
    }

    /// Returns the component ID that currently has focus in Tracer, or `None`
    /// when no component is selected. In `Lineage` mode it is the component
    /// of the selected event.
    pub fn selected_component_id(&self) -> Option<String> {
        match &self.mode {
            TracerMode::Lineage(v) => v
                .snapshot
                .events
                .get(v.selected_event)
                .map(|e| e.component_id.clone()),
            _ => None,
        }
    }

    /// Returns the component UUID of the currently-focused tracer event,
    /// if any. Returns `None` when:
    /// * the tracer is not in a mode that has a focused event
    ///   (`Entry` / `LineageRunning`),
    /// * `Lineage` mode has no events in its snapshot, or
    /// * the focused event's `component_id` is the empty string.
    ///
    /// Used by `TracerVerb::Watch` (the `w` cross-link to the Events
    /// watch sub-mode) for both its enabled-predicate gating and its
    /// dispatch arm. Mirrors `BrowserState::selected_component_id`'s
    /// non-empty contract, empty IDs cannot identify a component, so
    /// the chord is suppressed and the dispatch is a no-op.
    pub fn selected_event_component_id(&self) -> Option<String> {
        let id = self.selected_component_id()?;
        if id.is_empty() { None } else { Some(id) }
    }

    /// Returns the speaking component name for the currently-focused
    /// component in Tracer, or `None` when nothing is selected.
    /// Parallel to [`Self::selected_component_id`]:
    /// * `Lineage` → the selected event's `component_name`
    /// * other modes → `None`
    pub fn selected_component_label(&self) -> Option<String> {
        match &self.mode {
            TracerMode::Lineage(v) => v
                .snapshot
                .events
                .get(v.selected_event)
                .map(|e| e.component_name.clone()),
            _ => None,
        }
    }
}

impl Default for TracerState {
    fn default() -> Self {
        Self::new()
    }
}

// ── Mode enum ────────────────────────────────────────────────────────────────

/// Discriminated union of the Tracer sub-views.
#[derive(Debug)]
pub enum TracerMode {
    /// UUID entry field: user pastes or types a flowfile UUID.
    Entry(EntryState),
    /// Lineage query is being submitted / polled.
    LineageRunning(LineageRunningState),
    /// Lineage query finished; showing the event timeline.
    Lineage(Box<LineageView>),
}

// ── Reducer ───────────────────────────────────────────────────────────────────

/// Moves the selection down by one row in Lineage mode, wrapping at the end.
///
/// Resets `event_detail` to [`EventDetail::NotLoaded`] and focus to
/// [`LineageFocus::Timeline`] on any selection change.
pub fn lineage_move_down(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let prev = view.selected_event;
        ListNavigation::move_down(view.as_mut());
        if view.selected_event != prev {
            view.event_detail = EventDetail::NotLoaded;
            view.focus = LineageFocus::Timeline;
            view.active_detail_tab = DetailTab::default();
        }
    }
}

/// Moves the selection up by one row in Lineage mode, wrapping at the start.
///
/// Resets `event_detail` to [`EventDetail::NotLoaded`] and focus to
/// [`LineageFocus::Timeline`] on any selection change.
pub fn lineage_move_up(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let prev = view.selected_event;
        ListNavigation::move_up(view.as_mut());
        if view.selected_event != prev {
            view.event_detail = EventDetail::NotLoaded;
            view.focus = LineageFocus::Timeline;
            view.active_detail_tab = DetailTab::default();
        }
    }
}

/// Sets `event_detail` to [`EventDetail::Loading`] in Lineage mode.
///
/// Also resets focus to [`LineageFocus::Timeline`]. The attribute
/// table doesn't exist yet.
pub fn lineage_mark_detail_loading(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        view.event_detail = EventDetail::Loading;
    }
}

/// Returns the attributes currently visible in the detail pane, after
/// applying [`AttributeDiffMode`] filtering. Returns an empty vec when
/// the event detail hasn't loaded yet.
pub fn lineage_visible_attributes(view: &LineageView) -> Vec<&AttributeTriple> {
    match &view.event_detail {
        EventDetail::Loaded { event, .. } => event
            .attributes
            .iter()
            .filter(|a| view.diff_mode.matches(a))
            .collect(),
        _ => Vec::new(),
    }
}

/// Returns keyboard focus to the timeline. Idempotent.
pub fn lineage_focus_timeline(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        view.focus = LineageFocus::Timeline;
    }
}

/// Moves the attribute-table row cursor down, wrapping at the end.
/// No-op unless focus is [`LineageFocus::Attributes`].
pub fn lineage_attr_move_down(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode
        && let LineageFocus::Attributes { row } = view.focus
    {
        let visible = lineage_visible_attributes(view).len();
        if visible == 0 {
            view.focus = LineageFocus::Timeline;
            return;
        }
        view.focus = LineageFocus::Attributes {
            row: (row + 1) % visible,
        };
    }
}

/// Moves the attribute-table row cursor up, wrapping at the start.
/// No-op unless focus is [`LineageFocus::Attributes`].
pub fn lineage_attr_move_up(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode
        && let LineageFocus::Attributes { row } = view.focus
    {
        let visible = lineage_visible_attributes(view).len();
        if visible == 0 {
            view.focus = LineageFocus::Timeline;
            return;
        }
        let new_row = if row == 0 { visible - 1 } else { row - 1 };
        view.focus = LineageFocus::Attributes { row: new_row };
    }
}

/// Returns the focused attribute's current value, for clipboard copy.
/// When the current value is absent (deleted rows), returns the previous
/// value so `c` still yields something useful. Returns `None` unless the
/// focus is on a valid attribute row.
pub fn lineage_focused_attribute_value(state: &TracerState) -> Option<String> {
    if let TracerMode::Lineage(ref view) = state.mode
        && let LineageFocus::Attributes { row } = view.focus
    {
        let visible = lineage_visible_attributes(view);
        if let Some(attr) = visible.get(row) {
            return attr
                .current
                .clone()
                .or_else(|| attr.previous.clone())
                .or_else(|| Some(String::new()));
        }
    }
    None
}

/// Returns the number of rendered lines for the currently shown content
/// pane in the detail view, or 0 when nothing is displayable.
pub fn lineage_content_line_count(view: &LineageView) -> usize {
    if let EventDetail::Loaded {
        content: ContentPane::Shown { render, .. },
        ..
    } = &view.event_detail
    {
        match render {
            ContentRender::Text { text, .. } => text.lines().count().max(1),
            ContentRender::Hex { first_4k } => first_4k.lines().count().max(1),
            ContentRender::Empty => 1,
            ContentRender::Tabular {
                schema_summary,
                body,
                ..
            } => (schema_summary.lines().count() + 1 + body.lines().count()).max(1),
        }
    } else {
        0
    }
}

/// Scrolls the focused content pane down by `by` lines, clamped at the
/// last visible line. No-op unless focus is [`LineageFocus::Content`].
pub fn lineage_content_scroll_down(state: &mut TracerState, by: u16) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let max = offset_u16(lineage_content_line_count(view).saturating_sub(1));
        if let LineageFocus::Content { ref mut scroll } = view.focus {
            *scroll = scroll.saturating_add(by).min(max);
        }
    }
}

/// Scrolls the focused content pane up by `by` lines, saturating at 0.
/// No-op unless focus is [`LineageFocus::Content`].
pub fn lineage_content_scroll_up(state: &mut TracerState, by: u16) {
    if let TracerMode::Lineage(ref mut view) = state.mode
        && let LineageFocus::Content { ref mut scroll } = view.focus
    {
        *scroll = scroll.saturating_sub(by);
    }
}

/// Sets the content-pane scroll to the first line (`Home`).
pub fn lineage_content_scroll_home(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode
        && let LineageFocus::Content { ref mut scroll } = view.focus
    {
        *scroll = 0;
    }
}

/// Sets the content-pane scroll to the last line (`End`).
pub fn lineage_content_scroll_end(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let max = offset_u16(lineage_content_line_count(view).saturating_sub(1));
        if let LineageFocus::Content { ref mut scroll } = view.focus {
            *scroll = max;
        }
    }
}

/// Returns `(has_input, has_output)` for the currently loaded event, or
/// `(false, false)` when the detail is not loaded.
pub fn lineage_content_availability(view: &LineageView) -> (bool, bool) {
    if let EventDetail::Loaded { ref event, .. } = view.event_detail {
        (event.input_available, event.output_available)
    } else {
        (false, false)
    }
}

/// Cycles `active_detail_tab` to the right, skipping disabled tabs.
/// Also adjusts `focus` to match the new tab.
pub fn lineage_cycle_detail_tab_right(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let (has_input, has_output) = lineage_content_availability(view);
        let new_tab = view.active_detail_tab.cycle_right(has_input, has_output);
        view.active_detail_tab = new_tab;
        view.focus = match new_tab {
            DetailTab::Attributes => LineageFocus::Attributes { row: 0 },
            DetailTab::Input | DetailTab::Output => LineageFocus::Content { scroll: 0 },
        };
    }
}

/// Cycles `active_detail_tab` to the left, skipping disabled tabs.
/// Also adjusts `focus` to match the new tab.
pub fn lineage_cycle_detail_tab_left(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        let (has_input, has_output) = lineage_content_availability(view);
        let new_tab = view.active_detail_tab.cycle_left(has_input, has_output);
        view.active_detail_tab = new_tab;
        view.focus = match new_tab {
            DetailTab::Attributes => LineageFocus::Attributes { row: 0 },
            DetailTab::Input | DetailTab::Output => LineageFocus::Content { scroll: 0 },
        };
    }
}

/// Transitions the content pane to the appropriate loading state in Lineage mode.
///
/// Only acts when `event_detail` is [`EventDetail::Loaded`]. Sets `content` to
/// [`ContentPane::LoadingInput`] or [`ContentPane::LoadingOutput`] depending on `side`.
pub fn lineage_mark_content_loading(state: &mut TracerState, side: ContentSide) {
    if let TracerMode::Lineage(ref mut view) = state.mode
        && let EventDetail::Loaded {
            ref mut content, ..
        } = view.event_detail
    {
        *content = match side {
            ContentSide::Input => ContentPane::LoadingInput,
            ContentSide::Output => ContentPane::LoadingOutput,
        };
    }
}

/// Toggles the attribute diff mode between [`AttributeDiffMode::All`] and
/// [`AttributeDiffMode::Changed`] in Lineage mode.
pub fn lineage_toggle_diff_mode(state: &mut TracerState) {
    if let TracerMode::Lineage(ref mut view) = state.mode {
        view.diff_mode = view.diff_mode.toggle();
    }
}

/// The selected event in Lineage mode. `None` in other modes, or when the list is empty.
pub fn lineage_selected_event(
    state: &TracerState,
) -> Option<&crate::client::ProvenanceEventSummary> {
    match state.mode {
        TracerMode::Lineage(ref view) => view.snapshot.events.get(view.selected_event),
        _ => None,
    }
}

/// Transitions from Entry to LineageRunning.
pub fn start_lineage(state: &mut TracerState, uuid: String, abort: Option<AbortHandle>) {
    state.mode = TracerMode::LineageRunning(LineageRunningState {
        uuid,
        percent: 0,
        started_at: SystemTime::now(),
        abort,
    });
    state.last_error = None;
}

/// Cancels a running lineage query, returning to Entry mode. The worker deletes
/// its queries on the server when it is aborted.
pub fn cancel_lineage(state: &mut TracerState) {
    if let TracerMode::LineageRunning(running) = &mut state.mode
        && let Some(handle) = running.abort.take()
    {
        handle.abort();
    }
    state.mode = TracerMode::Entry(EntryState::default());
}

/// True while the lineage of `uuid` is loading. Answers for another flowfile are
/// late and get dropped.
fn is_loading_lineage(state: &TracerState, uuid: &str) -> bool {
    matches!(&state.mode, TracerMode::LineageRunning(running) if running.uuid == uuid)
}

/// Folds a [`TracerPayload`] into `state`.
pub fn apply_payload(state: &mut TracerState, payload: TracerPayload) {
    match payload {
        TracerPayload::LineagePartial { uuid, percent } => {
            if let TracerMode::LineageRunning(ref mut running) = state.mode
                && running.uuid == uuid
            {
                running.percent = percent;
            }
        }
        TracerPayload::LineageDone {
            uuid,
            snapshot,
            fetched_at,
        } => {
            if is_loading_lineage(state, &uuid) {
                state.mode = TracerMode::Lineage(Box::new(LineageView {
                    uuid,
                    snapshot,
                    selected_event: 0,
                    event_detail: EventDetail::default(),
                    loaded_details: std::collections::HashMap::new(),
                    diff_mode: AttributeDiffMode::default(),
                    fetched_at,
                    focus: LineageFocus::default(),
                    active_detail_tab: DetailTab::default(),
                }));
            }
        }
        TracerPayload::LineageFailed { uuid, error } => {
            if is_loading_lineage(state, &uuid) {
                state.last_error = Some(error);
                state.mode = TracerMode::Entry(EntryState::default());
            }
        }
        TracerPayload::EventDetail { detail, .. } => {
            if let TracerMode::Lineage(ref mut view) = state.mode {
                // Always cache, to enrich all timeline rows with
                // attribute-change and content indicators as the user scrolls.
                let key = (
                    detail.summary.event_id,
                    detail.summary.cluster_node_id.clone(),
                );
                view.loaded_details.insert(key, (*detail).clone());

                if view
                    .snapshot
                    .events
                    .get(view.selected_event)
                    .is_some_and(|e| e.is_same_event(&detail.summary))
                {
                    view.event_detail = EventDetail::Loaded {
                        event: detail,
                        content: ContentPane::default(),
                    };
                }
            }
        }
        TracerPayload::EventDetailFailed { event_id, error } => {
            if let TracerMode::Lineage(ref mut view) = state.mode {
                let selected_id = view
                    .snapshot
                    .events
                    .get(view.selected_event)
                    .map(|e| e.event_id);
                if selected_id == Some(event_id) {
                    view.event_detail = EventDetail::Failed(error);
                    view.focus = LineageFocus::Timeline;
                }
            }
        }
        TracerPayload::Content(snap) => {
            if let TracerMode::Lineage(ref mut view) = state.mode
                && let EventDetail::Loaded {
                    ref event,
                    ref mut content,
                } = view.event_detail
                && event.summary.event_id == snap.event_id
            {
                *content = ContentPane::Shown {
                    side: snap.side,
                    render: snap.render,
                    bytes_fetched: snap.bytes_fetched,
                    truncated: snap.truncated,
                };
                // Reset scroll if the user was already focused on the
                // content pane. The new payload replaces the old.
                if let LineageFocus::Content { ref mut scroll } = view.focus {
                    *scroll = 0;
                }
            }
        }
        TracerPayload::ContentFailed {
            event_id,
            side: _,
            error,
        } => {
            if let TracerMode::Lineage(ref mut view) = state.mode
                && let EventDetail::Loaded {
                    ref event,
                    ref mut content,
                } = view.event_detail
                && event.summary.event_id == event_id
            {
                *content = ContentPane::Failed(error);
            }
        }
        TracerPayload::ContentSaved { .. } => {}
        TracerPayload::ContentSaveFailed { .. } => {}
        TracerPayload::ModalChunk { .. } => {}
        TracerPayload::ModalChunkFailed { .. } => {}
        // Handled upstream in state/mod.rs before reaching apply_payload.
        TracerPayload::ContentDecoded { .. } => {}
        TracerPayload::JsonPrettyPrinted { .. } => {}
        TracerPayload::DiffCacheBuilt { .. } => {}
    }
}

// ── Entry-mode helpers ────────────────────────────────────────────────────────

/// Appends `ch` to the UUID input field when in Entry mode.
pub fn handle_entry_char(state: &mut TracerState, ch: char) {
    if let TracerMode::Entry(EntryState { input }) = &mut state.mode {
        state.last_error = None;
        input.push(ch);
    }
}

/// Removes the last character from the UUID input field when in Entry mode.
pub fn handle_entry_backspace(state: &mut TracerState) {
    if let TracerMode::Entry(EntryState { input }) = &mut state.mode {
        state.last_error = None;
        input.pop();
    }
}

/// Clears the UUID input field when in Entry mode.
pub fn handle_entry_clear(state: &mut TracerState) {
    if let TracerMode::Entry(EntryState { input }) = &mut state.mode {
        state.last_error = None;
        input.clear();
    }
}

/// Returns the current UUID input field value, or an empty string when not
/// in Entry mode.
pub fn entry_value(state: &TracerState) -> &str {
    if let TracerMode::Entry(EntryState { input }) = &state.mode {
        input.as_str()
    } else {
        ""
    }
}

/// Validates the current input as a UUID.
///
/// Returns `Some(uuid_string)` on success (normalised to lowercase hyphenated
/// form), or `None` after setting `state.last_error` when the input is not a
/// valid UUID. Returns `None` immediately when not in Entry mode.
pub fn entry_submit(state: &mut TracerState) -> Option<String> {
    let TracerMode::Entry(EntryState { input }) = &state.mode else {
        return None;
    };
    let trimmed = input.trim();
    match uuid::Uuid::parse_str(trimmed) {
        Ok(u) => {
            state.last_error = None;
            Some(u.to_string())
        }
        Err(_) => {
            state.last_error = Some("invalid UUID: expected 8-4-4-4-12 hex".to_string());
            None
        }
    }
}

// Modal types, constants, and reducers live in `modal_state`. Re-exported
// here so existing `crate::view::tracer::state::*` import paths still work.
pub use crate::view::tracer::modal_state::*;

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
