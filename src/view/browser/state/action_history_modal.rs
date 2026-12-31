//! State for the Browser tab's action-history modal.
//!
//! Mirrors `version_control_modal` and `parameter_context_modal` in
//! shape: per-open struct on `BrowserState.action_history_modal`,
//! populated by the reducer from worker-emitted `ActionHistoryPage`
//! payloads. Uses the shared `widget::scroll::CursoredScrollState`
//! and `widget::search::SearchState` primitives.

use std::sync::Arc;

use nifi_rust_client::types::ActionEntity;
use tokio::sync::Notify;

use crate::widget::scroll::CursoredScrollState;
use crate::widget::search::SearchState;
use crate::widget::text::one_line;

/// Auto-load the next page when the viewport bottom is within this many
/// rows of the loaded tail.
pub const AUTOLOAD_LOOKAHEAD_ROWS: usize = 10;

#[derive(Debug, Clone)]
pub struct ActionHistoryModalState {
    /// Component the modal was opened on. Stays fixed for the modal
    /// session; reducer guards stale `ActionHistoryPage` emits with
    /// this value.
    pub source_id: String,
    /// Pre-resolved component name shown in the modal title.
    pub component_label: String,
    /// Already-fetched actions, in fetch order (newest first per NiFi
    /// default sort). Deduplicated by `ActionEntity` `id` field.
    pub actions: Vec<ActionEntity>,
    /// Total reported by the paginator. `None` until the first page
    /// arrives.
    pub total: Option<u32>,
    /// True while a page fetch is in flight. The render module shows
    /// a `loading…` chip when set.
    pub loading: bool,
    /// Optional failure message; presence stops auto-loading.
    pub error: Option<String>,
    /// Index into `actions` of the row whose details are inline-
    /// expanded. `None` when no row is expanded.
    pub expanded_index: Option<usize>,
    /// Selected action and viewport offset. The offset counts drawn rows,
    /// including the extra row of an expanded action, so the renderer
    /// brings the cursor into view.
    pub cursor: CursoredScrollState,
    /// Optional search overlay; same lifecycle as the bulletins
    /// detail modal (`None` = inactive, `Some` with `input_active` =
    /// typing, `Some` with `committed` = n/N cycles matches).
    pub search: Option<SearchState>,
    /// Worker wakes on this to fetch the next page. Reducer fires
    /// `notify_one()` when scroll position is near the loaded tail
    /// AND `actions.len() < total`.
    pub fetch_signal: Arc<Notify>,
}

impl ActionHistoryModalState {
    pub fn pending(source_id: String, component_label: String) -> Self {
        Self {
            source_id,
            component_label,
            actions: Vec::new(),
            total: None,
            loading: true,
            error: None,
            expanded_index: None,
            cursor: CursoredScrollState::default(),
            search: None,
            fetch_signal: Arc::new(Notify::new()),
        }
    }

    /// Append a fetched page, dedup-by-id, and clear `loading`.
    /// Stale pages whose `source_id` doesn't match are ignored
    /// (caller must check before invoking, but defensive equality
    /// here avoids drift).
    pub fn apply_page(&mut self, source_id: &str, actions: Vec<ActionEntity>, total: Option<u32>) {
        if source_id != self.source_id {
            return;
        }
        let mut seen: std::collections::HashSet<i32> =
            self.actions.iter().filter_map(|a| a.id).collect();
        for a in actions {
            if let Some(id) = a.id
                && !seen.insert(id)
            {
                continue;
            }
            self.actions.push(a);
        }
        if total.is_some() {
            self.total = total;
        }
        self.loading = false;
        let body = self.searchable_body();
        if let Some(search) = self.search.as_mut() {
            let matches = crate::widget::search::compute_matches(&body, &search.query);
            search.refresh_matches(matches);
        }
    }

    /// Move the cursor to the action of the current search match.
    pub fn follow_match(&mut self) {
        let hit = self.search.as_ref().filter(|s| s.committed);
        if let Some(m) = hit.and_then(SearchState::current_match) {
            self.cursor.selected = m.line_idx;
        }
    }

    /// Reset to a fresh-load state for `r` refresh. Caller is
    /// responsible for re-spawning the worker.
    pub fn reset_for_refresh(&mut self) {
        self.actions.clear();
        self.total = None;
        self.loading = true;
        self.error = None;
        self.expanded_index = None;
        self.cursor = CursoredScrollState::default();
        // Keep `search` and `source_id` / `component_label` intact.
    }

    /// Move selection up by 1, clamping to 0. Auto-scrolls the
    /// viewport to keep the cursor visible.
    pub fn move_selection_up(&mut self) {
        self.cursor.move_up();
    }

    /// Move selection down by 1, clamping to `len - 1`. Auto-scrolls
    /// the viewport to keep the cursor visible.
    pub fn move_selection_down(&mut self) {
        self.cursor.move_down(self.actions.len());
    }

    /// Selected row index, or 0 if no rows.
    pub fn selected_row(&self) -> usize {
        self.cursor.selected
    }

    /// Toggle inline expansion of the row currently selected by
    /// `cursor.selected`. Pass the current selected row from the
    /// reducer.
    pub fn toggle_expanded(&mut self, selected: usize) {
        self.expanded_index = match self.expanded_index {
            Some(i) if i == selected => None,
            _ => Some(selected),
        };
    }

    /// Flat searchable body for `/`-search. One line per action.
    /// Columns mirror what the renderer shows so search-match line
    /// indices align with rendered rows.
    pub fn searchable_body(&self) -> String {
        let mut out = String::new();
        for a in &self.actions {
            let inner = a.action.as_ref();
            let timestamp = a.timestamp.as_deref().unwrap_or("");
            let user = inner
                .and_then(|ad| ad.user_identity.as_deref())
                .unwrap_or("");
            let op = inner.and_then(|ad| ad.operation.as_deref()).unwrap_or("");
            let stype = inner.and_then(|ad| ad.source_type.as_deref()).unwrap_or("");
            let sname = inner.and_then(|ad| ad.source_name.as_deref()).unwrap_or("");
            let line = format!("{timestamp} {user} {op} {stype} {sname}");
            out.push_str(&one_line(&line));
            out.push('\n');
        }
        out
    }

    /// Whether scrolling within `n` rows of the loaded tail should
    /// signal the worker to fetch the next page.
    pub fn should_signal_next_page(&self, viewport_bottom: usize, threshold: usize) -> bool {
        let Some(total) = self.total else {
            return false; // first page hasn't landed yet
        };
        if (self.actions.len() as u32) >= total {
            return false;
        }
        if self.error.is_some() || self.loading {
            return false;
        }
        viewport_bottom + threshold >= self.actions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nifi_rust_client::types::ActionEntity;

    fn entity(id: i32) -> ActionEntity {
        let mut e = ActionEntity::default();
        e.id = Some(id);
        e
    }

    #[test]
    fn pending_initial_state_is_loading() {
        let s = ActionHistoryModalState::pending("proc-1".into(), "FetchKafka".into());
        assert!(s.actions.is_empty());
        assert_eq!(s.total, None);
        assert!(s.loading);
        assert!(s.error.is_none());
        assert!(s.expanded_index.is_none());
    }

    #[test]
    fn apply_page_appends_and_clears_loading() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("proc-1", vec![entity(1), entity(2)], Some(5));
        assert_eq!(s.actions.len(), 2);
        assert_eq!(s.total, Some(5));
        assert!(!s.loading);
    }

    #[test]
    fn apply_page_dedups_by_id() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("proc-1", vec![entity(1), entity(2)], Some(3));
        s.apply_page("proc-1", vec![entity(2), entity(3)], Some(3));
        assert_eq!(
            s.actions.iter().map(|a| a.id.unwrap()).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn apply_page_drops_stale_source_id() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("other", vec![entity(99)], Some(1));
        assert!(s.actions.is_empty());
        assert!(s.loading, "stale page must not clear loading");
    }

    #[test]
    fn reset_for_refresh_restores_loading() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("proc-1", vec![entity(1)], Some(1));
        s.reset_for_refresh();
        assert!(s.actions.is_empty());
        assert_eq!(s.total, None);
        assert!(s.loading);
    }

    #[test]
    fn toggle_expanded_collapses_when_same_row() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.toggle_expanded(2);
        assert_eq!(s.expanded_index, Some(2));
        s.toggle_expanded(2);
        assert_eq!(s.expanded_index, None);
        s.toggle_expanded(2);
        s.toggle_expanded(5);
        assert_eq!(s.expanded_index, Some(5));
    }

    #[test]
    fn should_signal_next_page_within_threshold() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("proc-1", (0..10).map(entity).collect(), Some(50));
        // Viewport bottom at row 5, threshold 10 → 5 + 10 >= 10 → true.
        assert!(s.should_signal_next_page(5, 10));
        // Bottom at 0, threshold 5 → 0 + 5 < 10 → false.
        assert!(!s.should_signal_next_page(0, 5));
    }

    #[test]
    fn should_signal_next_page_false_when_exhausted() {
        let mut s = ActionHistoryModalState::pending("proc-1".into(), "X".into());
        s.apply_page("proc-1", (0..5).map(entity).collect(), Some(5));
        assert!(!s.should_signal_next_page(4, 100));
    }

    #[test]
    fn searchable_body_one_line_per_action() {
        let mut s = ActionHistoryModalState::pending("p".into(), "X".into());
        let mut a1 = ActionEntity::default();
        a1.id = Some(1);
        a1.timestamp = Some("2026-04-27T10:00:00Z".into());
        let mut inner = nifi_rust_client::types::ActionDto::default();
        inner.user_identity = Some("alice".into());
        inner.operation = Some("Configure".into());
        a1.action = Some(inner);
        s.apply_page("p", vec![a1], Some(1));
        let body = s.searchable_body();
        assert!(body.contains("2026-04-27T10:00:00Z"));
        assert!(body.contains("alice"));
        assert!(body.contains("Configure"));
        assert_eq!(body.matches('\n').count(), 1, "one line per action");
    }

    #[test]
    fn move_selection_clamps_to_bounds() {
        let mut s = ActionHistoryModalState::pending("p".into(), "X".into());
        // No actions: both moves are no-ops.
        s.move_selection_down();
        assert_eq!(s.cursor.selected, 0);
        s.move_selection_up();
        assert_eq!(s.cursor.selected, 0);
        // Add 3 actions, navigate.
        s.apply_page("p", (0..3).map(entity).collect(), Some(3));
        s.move_selection_down();
        s.move_selection_down();
        assert_eq!(s.cursor.selected, 2);
        s.move_selection_down(); // clamps at len-1
        assert_eq!(s.cursor.selected, 2);
        s.move_selection_up();
        assert_eq!(s.cursor.selected, 1);
    }
}
