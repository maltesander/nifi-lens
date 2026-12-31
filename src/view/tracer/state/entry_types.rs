//! Pure type defs for the entry portion of tracer state.
//!
//! Re-exported from `super` via `pub use entry_types::*;` so external
//! callers continue to see these under `crate::view::tracer::state::*`.

// ── Entry ────────────────────────────────────────────────────────────────────

/// State for the UUID entry sub-view.
#[derive(Debug, Default)]
pub struct EntryState {
    /// Current contents of the UUID input field.
    pub input: String,
}
