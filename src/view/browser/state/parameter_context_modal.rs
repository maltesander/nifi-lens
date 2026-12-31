//! State for the Browser tab's parameter-context modal.
//! Mirrors `version_control_modal` in shape: per-open struct on
//! `BrowserState.parameter_modal: Option<...>`, populated by reducers
//! when the worker resolves the chain.

use crate::client::parameter_context::{ParameterContextNode, ParameterEntry};
use crate::widget::modal::LoadStatus;
use crate::widget::scroll::VerticalScrollState;
use crate::widget::search::SearchState;
use crate::widget::text::{fit_to_width, one_line};

/// Async load state for the Parameter context modal's chain payload.
pub type ParameterContextLoad = LoadStatus<Vec<ParameterContextNode>>;

/// Table column widths, shared with the renderer.
pub(crate) const FLAG_W: usize = 5;
pub(crate) const NAME_W: usize = 22;
pub(crate) const VALUE_W: usize = 22;
pub(crate) const FROM_W: usize = 18;

/// Which pane of the parameter-context modal has keyboard focus.
/// Default is `Sidebar`. The user starts on the chain list and
/// presses Enter to move focus to the Body (params table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParameterContextPane {
    #[default]
    Sidebar,
    Body,
}

#[derive(Debug, Clone)]
pub struct ParameterContextModalState {
    /// PG that triggered the open. Stays fixed for the modal session.
    pub originating_pg_id: String,
    pub originating_pg_path: String,
    /// Optional pre-selected param name from a `#{name}` cross-link.
    pub preselect: Option<String>,
    pub load: ParameterContextLoad,
    /// Which pane currently has keyboard focus. Default `Sidebar`.
    /// Reset to `Sidebar` each time the modal is opened.
    pub focused_pane: ParameterContextPane,
    /// Index into `chain` selecting which context the sidebar cursor
    /// is on. `0` is the bound (originating) context.
    pub sidebar_index: usize,
    /// Whether the right pane shows the resolved-flat view (false)
    /// or the per-context view scoped to `sidebar_index` (true).
    pub by_context_mode: bool,
    /// Whether shadowed rows are inlined under their winners.
    pub show_shadowed: bool,
    /// Whether the Used-by panel replaces the params table.
    pub show_used_by: bool,
    pub scroll: VerticalScrollState,
    pub search: Option<SearchState>,
}

impl ParameterContextModalState {
    /// Contexts in the loaded chain, or 0.
    pub fn chain_len(&self) -> usize {
        match &self.load {
            ParameterContextLoad::Loaded(chain) => chain.len(),
            _ => 0,
        }
    }

    /// Select a context in the sidebar, clamped to the chain.
    pub fn select_context(&mut self, index: usize) {
        let index = index.min(self.chain_len().saturating_sub(1));
        if index != self.sidebar_index {
            self.sidebar_index = index;
            if self.by_context_mode {
                self.reset_body();
            }
        }
    }

    /// Call when the body shows other lines than before: search matches
    /// and the scroll offset belong to the old ones.
    pub fn reset_body(&mut self) {
        self.search = None;
        self.scroll.jump_top();
    }

    pub fn pending(
        originating_pg_id: String,
        originating_pg_path: String,
        preselect: Option<String>,
    ) -> Self {
        Self {
            originating_pg_id,
            originating_pg_path,
            preselect,
            load: ParameterContextLoad::Loading,
            focused_pane: ParameterContextPane::Sidebar,
            sidebar_index: 0,
            by_context_mode: false,
            show_shadowed: false,
            show_used_by: false,
            scroll: VerticalScrollState::default(),
            search: None,
        }
    }

    /// The text the search runs on. Each line must match the line that
    /// `render_flat` or `render_by_context` draws, byte for byte, because
    /// match offsets are applied to the drawn line. The separator row is
    /// left empty here.
    pub fn searchable_body(&self) -> String {
        let ParameterContextLoad::Loaded(chain) = &self.load else {
            return String::new();
        };
        if self.show_used_by {
            return String::new();
        }
        let mut out = String::new();
        if self.by_context_mode {
            let Some(ctx) = chain.get(self.sidebar_index) else {
                return String::new();
            };
            out.push_str(&format!(
                "{:<FLAG_W$} {:<NAME_W$} {:<VALUE_W$}\n\n",
                "flags", "name", "value"
            ));
            for entry in &ctx.parameters {
                let flags = flag_chip(entry.sensitive, entry.provided, false, false);
                let name = fit_cell(&entry.name, NAME_W);
                let value = fit_cell(value_text(entry), VALUE_W);
                out.push_str(&format!("{flags} {name} {value}\n"));
            }
            return out;
        }
        out.push_str(&format!(
            "{:<FLAG_W$} {:<NAME_W$} {:<VALUE_W$} {:<FROM_W$}\n\n",
            "flags", "name", "value", "from"
        ));
        for row in &resolve(chain, self.preselect.as_deref()) {
            let flags = flag_chip(
                row.winner.sensitive,
                row.winner.provided,
                !row.shadowed.is_empty() && !row.unresolved,
                row.unresolved,
            );
            let name = fit_cell(&row.winner.name, NAME_W);
            let value = fit_cell(value_text(&row.winner), VALUE_W);
            let from = if row.unresolved {
                "—"
            } else {
                &row.winner_context
            };
            let from = fit_cell(from, FROM_W);
            out.push_str(&format!("{flags} {name} {value} {from}\n"));
            if self.show_shadowed {
                for (entry, ctx) in &row.shadowed {
                    let name = fit_cell(&entry.name, NAME_W - 2);
                    let value = fit_cell(value_text(entry), VALUE_W);
                    let from = fit_cell(ctx, FROM_W);
                    out.push_str(&format!("{:<FLAG_W$}   {name} {value} {from}\n", ""));
                }
            }
        }
        out
    }
}

/// Flag column text, for example `[SO]`, padded to `FLAG_W`.
fn flag_chip(sensitive: bool, provided: bool, overridden: bool, unresolved: bool) -> String {
    let letters: String = [
        (sensitive, 'S'),
        (provided, 'P'),
        (overridden, 'O'),
        (unresolved, '!'),
    ]
    .into_iter()
    .filter_map(|(on, letter)| on.then_some(letter))
    .collect();
    let chip = if letters.is_empty() {
        letters
    } else {
        format!("[{letters}]")
    };
    format!("{chip:<FLAG_W$}")
}

/// Fit a table cell to `cols` columns. The renderer uses it too, so match
/// offsets in `searchable_body` line up with the drawn text.
pub(crate) fn fit_cell(s: &str, cols: usize) -> String {
    fit_to_width(&one_line(s), cols)
}

/// Value cell text: hidden when sensitive, `—` when unset.
pub(crate) fn value_text(entry: &ParameterEntry) -> &str {
    if entry.sensitive {
        "(sensitive)"
    } else {
        entry.value.as_deref().unwrap_or("—")
    }
}

/// One row in the resolved-flat view. `shadowed` carries every
/// same-name param hidden by `winner` further down the chain.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedParameter {
    pub winner: ParameterEntry,
    pub winner_context: String,
    pub shadowed: Vec<(ParameterEntry, String)>,
    /// Set only when the modal was opened with a `preselect` and the
    /// preselected name does not appear anywhere in the chain.
    pub unresolved: bool,
}

/// Walk `chain` in resolution order (first-listed wins) and return
/// the resolved-flat list, sorted by name ascending. If
/// `preselect_unresolved` is `Some(name)`, prepend a synthetic
/// unresolved row for that name.
pub fn resolve(
    chain: &[ParameterContextNode],
    preselect_unresolved: Option<&str>,
) -> Vec<ResolvedParameter> {
    use std::collections::BTreeMap;

    let mut by_name: BTreeMap<String, ResolvedParameter> = BTreeMap::new();
    for node in chain {
        for entry in &node.parameters {
            match by_name.get_mut(&entry.name) {
                None => {
                    by_name.insert(
                        entry.name.clone(),
                        ResolvedParameter {
                            winner: entry.clone(),
                            winner_context: node.name.clone(),
                            shadowed: vec![],
                            unresolved: false,
                        },
                    );
                }
                Some(rp) => {
                    rp.shadowed.push((entry.clone(), node.name.clone()));
                }
            }
        }
    }

    let mut out: Vec<ResolvedParameter> = by_name.into_values().collect();

    if let Some(name) = preselect_unresolved
        && !out.iter().any(|r| r.winner.name == name)
    {
        out.insert(
            0,
            ResolvedParameter {
                winner: ParameterEntry {
                    name: name.into(),
                    value: None,
                    description: None,
                    sensitive: false,
                    provided: false,
                },
                winner_context: "—".into(),
                shadowed: vec![],
                unresolved: true,
            },
        );
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, value: &str) -> ParameterEntry {
        ParameterEntry {
            name: name.into(),
            value: Some(value.into()),
            description: None,
            sensitive: false,
            provided: false,
        }
    }

    fn node(id: &str, name: &str, params: Vec<ParameterEntry>) -> ParameterContextNode {
        ParameterContextNode {
            id: id.into(),
            name: name.into(),
            parameters: params,
            inherited_ids: vec![],
            fetch_error: None,
        }
    }

    #[test]
    fn resolve_first_listed_wins_and_records_shadowed() {
        let chain = vec![
            node(
                "ctx-prod",
                "prod",
                vec![entry("retry", "5"), entry("only_in_prod", "p")],
            ),
            node(
                "ctx-base",
                "base",
                vec![entry("retry", "3"), entry("only_in_base", "b")],
            ),
        ];
        let resolved = resolve(&chain, None);
        let retry = resolved.iter().find(|r| r.winner.name == "retry").unwrap();
        assert_eq!(retry.winner.value.as_deref(), Some("5"));
        assert_eq!(retry.winner_context, "prod");
        assert_eq!(retry.shadowed.len(), 1);
        assert_eq!(retry.shadowed[0].1, "base");
    }

    #[test]
    fn resolve_synthesises_unresolved_row() {
        let chain = vec![node("ctx", "ctx", vec![entry("foo", "1")])];
        let resolved = resolve(&chain, Some("missing"));
        assert!(resolved[0].unresolved);
        assert_eq!(resolved[0].winner.name, "missing");
        assert_eq!(resolved.iter().filter(|r| r.unresolved).count(), 1);
    }

    #[test]
    fn resolve_no_synthetic_when_preselect_resolves() {
        let chain = vec![node("ctx", "ctx", vec![entry("foo", "1")])];
        let resolved = resolve(&chain, Some("foo"));
        assert!(resolved.iter().all(|r| !r.unresolved));
    }
}
