//! Overview tab: cluster health dashboard.
//!
//! - `state` holds pure reducers (testable without a terminal).
//! - `render` draws the snapshot into a ratatui frame.
//!
//! Overview has no worker. Its projections (`root_pg`, `cs_counts`, `controller`, `nodes`,
//! `repositories_summary`, bulletin sparkline, noisy components,
//! unhealthy queues) are mirrored from `AppState.cluster.snapshot`
//! by the `redraw_*` reducers in [`state`], which the main loop invokes
//! for every endpoint Overview uses.

pub mod render;
pub mod reporting_tasks_modal;
pub mod state;

use ratatui::Frame;
use ratatui::layout::Rect;

pub use state::OverviewState;

pub fn render(frame: &mut Frame, area: Rect, state: &OverviewState) {
    render::render(frame, area, state);
}
