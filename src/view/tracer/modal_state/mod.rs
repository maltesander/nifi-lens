//! Content viewer modal types, constants, and reducers.
//!
//! Split from `state.rs` to keep that file under a manageable size.
//! All items here are re-exported from `state.rs` via `pub use
//! modal_state::*;` so existing import paths continue to compile
//! unchanged.

use super::state::TracerState;
use crate::client::tracer::ContentRender;
use crate::widget::scroll::BidirectionalScrollState;
use crate::widget::search::{MatchSpan, compute_line_matches};

// ── Content viewer modal ──────────────────────────────────────────────────────

/// Immutable snapshot of modal header facts, captured once at open.
#[derive(Debug, Clone)]
pub struct ContentModalHeader {
    pub event_type: String,
    pub event_timestamp_iso: String,
    pub component_name: String,
    pub pg_path: String,
    pub input_size: Option<u64>,
    pub output_size: Option<u64>,
    pub input_mime: Option<String>,
    pub output_mime: Option<String>,
    pub input_available: bool,
    pub output_available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentModalTab {
    Input,
    Output,
    Diff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Diffable {
    /// First chunks not yet landed on both sides. Diff tab gray, no
    /// reason chip.
    Pending,
    /// Eligible.
    Ok,
    /// Ineligible with a specific reason.
    NotAvailable(NotDiffableReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotDiffableReason {
    InputUnavailable,
    OutputUnavailable,
    MimeMismatch,
    SizeExceedsDiffCap,
    NoDifferences,
}

#[derive(Debug, Clone, Default)]
pub struct SideBuffer {
    pub loaded: Vec<u8>,
    pub decoded: ContentRender,
    pub fully_loaded: bool,
    pub ceiling_hit: bool,
    pub in_flight: bool,
    pub last_error: Option<String>,
    /// `None` until the first chunk lands and the magic-byte sniff
    /// resolves which `[tracer.ceiling]` knob applies. After
    /// resolution, the inner `Option<usize>` follows the existing
    /// "Some = cap, None = unbounded" convention.
    pub effective_ceiling: Option<Option<usize>>,
    /// Set to `true` when a `spawn_blocking` tabular decode is in
    /// flight. Cleared when the `ContentDecoded` event lands.
    /// Guards against double-spawning if a second completion event
    /// races in (rare; only possible if the modal is reopened mid-
    /// stream).
    pub in_flight_decode: bool,
    /// Set to `true` when a `spawn_blocking` JSON pretty-print is in
    /// flight. Cleared when the `JsonPrettyPrinted` event lands.
    /// Mutually exclusive with `in_flight_decode` (tabular content
    /// has magic bytes; JSON pretty applies only to non-tabular
    /// UTF-8 content).
    pub in_flight_pretty: bool,
    /// Set when the tabular decode or JSON pretty-print of this side has
    /// finished, with or without success, so it never runs twice.
    pub converted: bool,
    /// Line offsets of `decoded`, built on first use. Change `decoded`
    /// through `set_decoded` so this cannot go stale.
    pub(crate) lines: std::cell::OnceCell<LineIndex>,
}

/// Line start offsets of a decoded body. The renderer looks up the rows on
/// screen with it and never walks the whole text.
#[derive(Debug, Clone, Default)]
pub(crate) struct LineIndex {
    schema: Vec<usize>,
    body: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Schema,
    Separator,
    Body,
}

const SCHEMA_SEPARATOR: &str = "-- schema --";

impl SideBuffer {
    fn set_decoded(&mut self, decoded: ContentRender) {
        self.decoded = decoded;
        self.lines = std::cell::OnceCell::new();
    }

    /// The decoded text as `(schema, body)`. Only tabular content has a
    /// schema.
    fn texts(&self) -> (Option<&str>, &str) {
        match &self.decoded {
            ContentRender::Text { text, .. } => (None, text),
            ContentRender::Hex { first_4k } => (None, first_4k),
            ContentRender::Empty => (None, ""),
            ContentRender::Tabular {
                schema_summary,
                body,
                ..
            } => (Some(schema_summary), body),
        }
    }

    fn line_index(&self) -> &LineIndex {
        self.lines.get_or_init(|| {
            let (schema, body) = self.texts();
            LineIndex {
                schema: line_starts(schema.unwrap_or_default()),
                body: line_starts(body),
            }
        })
    }

    /// Number of body lines, without the schema block.
    pub fn body_line_count(&self) -> usize {
        self.line_index().body.len()
    }

    /// Number of rows this side renders as, at least 1.
    pub fn line_count(&self) -> usize {
        let index = self.line_index();
        let schema = self.texts().0.map_or(0, |_| index.schema.len() + 1);
        (schema + index.body.len()).max(1)
    }

    /// The rendered row at `idx`: schema rows, a separator, then the body.
    pub fn line(&self, idx: usize) -> Option<(LineKind, &str)> {
        let index = self.line_index();
        let (schema, body) = self.texts();
        let Some(schema) = schema else {
            return Some((LineKind::Body, line_at(body, &index.body, idx)?));
        };
        match idx.checked_sub(index.schema.len()) {
            None => Some((LineKind::Schema, line_at(schema, &index.schema, idx)?)),
            Some(0) => Some((LineKind::Separator, SCHEMA_SEPARATOR)),
            Some(n) => Some((LineKind::Body, line_at(body, &index.body, n - 1)?)),
        }
    }

    /// Whether an off-thread job is still going to replace `decoded`.
    pub fn is_converting(&self) -> bool {
        self.in_flight_decode || self.in_flight_pretty
    }
}

/// Offsets at which the lines of `text` start, split like `str::lines`.
fn line_starts(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let after_breaks = text.match_indices('\n').map(|(i, _)| i + 1);
    std::iter::once(0)
        .chain(after_breaks.filter(|start| *start < text.len()))
        .collect()
}

fn line_at<'a>(text: &'a str, starts: &[usize], idx: usize) -> Option<&'a str> {
    let start = *starts.get(idx)?;
    let end = starts.get(idx + 1).copied().unwrap_or(text.len());
    let line = text.get(start..end)?;
    Some(
        line.strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line),
    )
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub tag: similar::ChangeTag,
    pub text: String,
    pub input_line: Option<u32>,
    pub output_line: Option<u32>,
    /// Byte-range segments marking which parts of `text` differ from
    /// the paired counterpart line. Populated for `Delete`/`Insert`
    /// rows produced from a Replace op where N:M pairing matched
    /// them 1:1, lets the renderer dim the shared prefix/suffix
    /// and emphasize only the actually-changed bytes (e.g. the
    /// `OK → ok` substring inside a 70-byte CSV row). `None` for
    /// Equal rows, hunk headers, and unpaired Delete/Insert rows.
    pub inline_diff: Option<Vec<InlineSegment>>,
}

/// Inline-diff byte range within a paired `DiffLine.text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineSegment {
    /// Byte range into the paired `DiffLine.text`.
    pub range: std::ops::Range<usize>,
    /// True iff this segment's bytes differ from the paired counterpart.
    pub differs: bool,
}

#[derive(Debug, Clone)]
pub struct HunkAnchor {
    /// Index into `DiffRender::lines`.
    pub line_idx: u32,
    pub input_line: u32,
    pub output_line: u32,
}

#[derive(Debug, Clone, Default)]
pub struct DiffRender {
    pub lines: Vec<DiffLine>,
    pub hunks: Vec<HunkAnchor>,
    /// Line indices at which Ctrl+↓ / Ctrl+↑ ("next change") should
    /// land. A stop is the first line of every contiguous run of
    /// non-Equal lines, plus the start of each new Delete in a
    /// Replace block's interleaved pairs, so a CSV body with N
    /// changed rows yields N stops instead of a single hunk anchor.
    pub change_stops: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct ContentModalState {
    pub event_id: i64,
    pub cluster_node_id: Option<String>,
    pub header: ContentModalHeader,
    pub active_tab: ContentModalTab,
    /// Last non-Diff tab the user was on. Used by Save on Diff tab to
    /// decide which side to save.
    pub last_nondiff_tab: ContentModalTab,
    pub diffable: Diffable,
    pub input: SideBuffer,
    pub output: SideBuffer,
    pub diff_cache: Option<DiffRender>,
    /// Monotonic counter bumped every time a state change invalidates
    /// the diff cache (chunk arrival, pretty-print result, tabular
    /// decode result). The off-thread `compute_diff_cache` job carries
    /// the generation it was spawned with; results whose generation
    /// doesn't match the current value are dropped as stale.
    pub diff_generation: u64,
    /// Generation an in-flight `compute_diff_cache` was spawned with,
    /// or `None` when none is in flight. `take_pending_diff_compute`
    /// only spawns when this is `None` *or* points at an older
    /// generation, preventing duplicate spawns per generation while
    /// still respawning when a fresh invalidation arrives mid-compute.
    pub diff_inflight_gen: Option<u64>,
    /// Combined vertical + horizontal scroll state. `scroll.vertical.offset`
    /// is the scroll row (in lines); `scroll.horizontal_offset` is the
    /// column shift right of the fixed line-number gutter (used by the
    /// renderer to shift wide rows sideways). `last_viewport_rows` and
    /// `last_viewport_body_cols` are written by the renderer each frame;
    /// reducers use them to size page-sized scrolls.
    pub scroll: BidirectionalScrollState,
    pub search: Option<crate::widget::search::SearchState>,
}

// ── Content viewer modal reducers ─────────────────────────────────────────────

/// Byte size of a single streaming fetch chunk.
///
/// 8 MiB: large enough that typical record-format flowfiles
/// (text / JSON / Parquet / Avro at the few-MiB scale produced by
/// the integration fixture) load in a single round-trip, so the
/// diff modal can decode and compare both sides without depending
/// on scroll-triggered follow-up fetches. The per-side ceilings
/// (`[tracer.ceiling]`) still bound total bytes loaded; this only
/// controls how those bytes are paged in.
pub const MODAL_CHUNK_BYTES: usize = 8 * crate::bytes::MIB as usize;

/// One pending fetch request: the reducer returns these instead of
/// spawning directly so `AppState` code can route through the
/// `tokio::spawn` wiring.
#[derive(Debug, Clone)]
pub struct ModalFetchRequest {
    pub event_id: i64,
    pub cluster_node_id: Option<String>,
    pub side: crate::client::ContentSide,
    pub offset: usize,
    pub len: usize,
}

/// Open the content viewer modal for `event_id` seeded from `detail`.
/// Lands on `active_tab`; fires the first chunk on the corresponding
/// side (Diff fires both). Returns the list of fetch requests the
/// caller must spawn.
pub fn open_content_modal(
    state: &mut TracerState,
    detail: &crate::client::tracer::ProvenanceEventDetail,
    active_tab: ContentModalTab,
    cfg: &crate::config::TracerCeilingConfig,
) -> Vec<ModalFetchRequest> {
    let (input_mime, output_mime) = mime_pair_from_attributes(&detail.attributes);
    let header = ContentModalHeader {
        event_type: detail.summary.event_type.clone(),
        event_timestamp_iso: detail.summary.event_time_iso.clone(),
        component_name: detail.summary.component_name.clone(),
        pg_path: detail.summary.group_id.clone(),
        input_size: detail.input_size,
        output_size: detail.output_size,
        input_mime,
        output_mime,
        input_available: detail.input_available,
        output_available: detail.output_available,
    };

    // last_nondiff_tab: the side used when Save is pressed on the Diff
    // tab, since Diff itself doesn't correspond to a single fetchable
    // side. Also used by Tab cycling to pick a sensible "previous"
    // non-Diff tab.
    let last_nondiff_tab = match active_tab {
        ContentModalTab::Diff => {
            if header.input_available {
                ContentModalTab::Input
            } else {
                ContentModalTab::Output
            }
        }
        other => other,
    };

    let mut modal = ContentModalState {
        event_id: detail.summary.event_id,
        cluster_node_id: detail.summary.cluster_node_id.clone(),
        header,
        active_tab,
        last_nondiff_tab,
        diffable: Diffable::Pending,
        input: SideBuffer::default(),
        output: SideBuffer::default(),
        diff_cache: None,
        diff_generation: 0,
        diff_inflight_gen: None,
        scroll: BidirectionalScrollState::default(),
        search: None,
    };

    let mut fired: Vec<ModalFetchRequest> = Vec::new();
    let event_id = modal.event_id;
    let initial_len = match provisional_ceiling(cfg) {
        Some(cap) => MODAL_CHUNK_BYTES.min(cap),
        None => MODAL_CHUNK_BYTES,
    };

    let mut fire = |side: crate::client::ContentSide, buf: &mut SideBuffer| {
        buf.in_flight = true;
        fired.push(ModalFetchRequest {
            event_id,
            cluster_node_id: modal.cluster_node_id.clone(),
            side,
            offset: 0,
            len: initial_len,
        });
    };

    match active_tab {
        ContentModalTab::Input if modal.header.input_available => {
            fire(crate::client::ContentSide::Input, &mut modal.input);
        }
        ContentModalTab::Output if modal.header.output_available => {
            fire(crate::client::ContentSide::Output, &mut modal.output);
        }
        ContentModalTab::Diff => {
            if modal.header.input_available {
                fire(crate::client::ContentSide::Input, &mut modal.input);
            }
            if modal.header.output_available {
                fire(crate::client::ContentSide::Output, &mut modal.output);
            }
        }
        _ => {}
    }

    state.content_modal = Some(modal);
    fired
}

fn mime_pair_from_attributes(
    attrs: &[crate::client::tracer::AttributeTriple],
) -> (Option<String>, Option<String>) {
    let row = attrs.iter().find(|a| a.key == "mime.type");
    match row {
        Some(a) => (a.previous.clone(), a.current.clone()),
        None => (None, None),
    }
}

/// Append a fetched chunk to the side buffer and refresh its text.
///
/// Chunks for another event, or at an offset other than the end of the
/// buffer, are late deliveries and are dropped.
pub fn apply_modal_chunk_with_ceiling(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
    offset: usize,
    bytes: Vec<u8>,
    eof: bool,
    cfg: &crate::config::TracerCeilingConfig,
) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    if modal.event_id != event_id {
        return;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    if offset != buf.loaded.len() {
        return;
    }
    buf.loaded.extend_from_slice(&bytes);
    buf.in_flight = false;
    buf.last_error = None;
    // Resolve the per-side ceiling on the first chunk (idempotent).
    apply_first_chunk_and_resolve_ceiling(buf, &bytes, cfg);
    // Enforce the now-resolved ceiling: truncate if we've exceeded it.
    let cap = match buf.effective_ceiling {
        Some(resolved) => resolved,
        None => provisional_ceiling(cfg),
    };
    if let Some(c) = cap {
        if buf.loaded.len() > c {
            buf.loaded.truncate(c);
            buf.ceiling_hit = true;
            buf.fully_loaded = true;
        } else if buf.loaded.len() == c {
            buf.ceiling_hit = true;
            buf.fully_loaded = true;
        }
    }
    // Tabular content is decoded off-thread once the side is complete, and
    // `decoded` stays empty until then. JSON shows as plain text until the
    // off-thread pretty-print lands.
    if crate::client::tracer::detect_tabular_format(&buf.loaded).is_none() {
        append_text(buf, offset);
    }
    if eof && !buf.fully_loaded {
        buf.fully_loaded = true;
    }
    on_content_changed(modal);
}

/// Bring `decoded` up to date after bytes were added at `old_len`.
/// Text only gets the new part checked and appended.
fn append_text(buf: &mut SideBuffer, old_len: usize) {
    let added = buf.loaded.get(old_len..).unwrap_or_default();
    if let ContentRender::Text {
        text,
        pretty_printed: false,
    } = &mut buf.decoded
        && text.len() == old_len
        && let Ok(added) = std::str::from_utf8(added)
    {
        text.push_str(added);
        buf.lines = std::cell::OnceCell::new();
        return;
    }
    let decoded = crate::client::tracer::classify_text_or_hex_no_pretty(buf.loaded.clone());
    buf.set_decoded(decoded);
}

/// Drop what was derived from the old text: the diff cache and the search
/// matches.
///
/// Bumping the generation tells `take_pending_diff_compute` to respawn
/// even if a previous compute is still in flight, and tells
/// `apply_diff_cache_result` to drop the stale result when it lands.
fn on_content_changed(modal: &mut ContentModalState) {
    modal.diff_cache = None;
    modal.diff_generation = modal.diff_generation.wrapping_add(1);
    refresh_search(modal);
}

/// Check whether the given side now needs an off-thread tabular decode.
///
/// Returns `Some((event_id, side, bytes))` when ALL of:
/// - the modal is open with a matching `event_id`
/// - the side buffer has tabular magic bytes
/// - the side is now fully loaded (EOF or ceiling hit)
/// - this side was not decoded before and no decode is in flight
///
/// Sets `in_flight_decode = true` on the buffer before returning so
/// the caller can unconditionally spawn without a second check.
pub fn take_pending_tabular_decode(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
) -> Option<(i64, crate::client::ContentSide, Vec<u8>)> {
    let modal = state.content_modal.as_mut()?;
    if modal.event_id != event_id {
        return None;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    if !buf.fully_loaded && !buf.ceiling_hit {
        return None;
    }
    if buf.in_flight_decode || buf.converted {
        return None;
    }
    crate::client::tracer::detect_tabular_format(&buf.loaded)?;
    buf.in_flight_decode = true;
    Some((event_id, side, buf.loaded.clone()))
}

/// Apply the result of an off-thread tabular decode back onto the modal.
///
/// Drops the result when:
/// - the modal is closed or belongs to a different `event_id` (stale)
/// - `in_flight_decode` is false (e.g., the modal was reset mid-decode)
pub fn apply_tabular_decode_result(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
    render: ContentRender,
) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    if modal.event_id != event_id {
        return;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    if !buf.in_flight_decode {
        return;
    }
    buf.in_flight_decode = false;
    buf.converted = true;
    buf.set_decoded(render);
    on_content_changed(modal);
}

/// Mirror of [`take_pending_tabular_decode`] for JSON pretty-print.
///
/// Returns `Some((event_id, side, bytes))` when ALL of:
/// - the modal is open with a matching `event_id`
/// - the side buffer is non-tabular UTF-8 text rendered without
///   pretty-printing yet (`Text { pretty_printed: false }`)
/// - the loaded bytes pass the cheap `looks_like_json` sniff
/// - the side is now fully loaded (EOF or ceiling hit)
/// - no pretty-print of this side has run or is in flight
///
/// Sets `in_flight_pretty = true` on the buffer before returning so
/// the caller can unconditionally spawn without a second check.
pub fn take_pending_json_pretty(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
) -> Option<(i64, crate::client::ContentSide, Vec<u8>)> {
    let modal = state.content_modal.as_mut()?;
    if modal.event_id != event_id {
        return None;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    if !buf.fully_loaded && !buf.ceiling_hit {
        return None;
    }
    if buf.in_flight_pretty || buf.converted {
        return None;
    }
    if !matches!(
        buf.decoded,
        ContentRender::Text {
            pretty_printed: false,
            ..
        }
    ) {
        return None;
    }
    if !crate::client::tracer::looks_like_json(&buf.loaded) {
        return None;
    }
    buf.in_flight_pretty = true;
    Some((event_id, side, buf.loaded.clone()))
}

/// Apply the result of an off-thread JSON pretty-print onto the modal.
///
/// `pretty` is `Some(text)` when the bytes round-tripped successfully
/// through `serde_transcode`, and `None` when the bytes did not parse
/// as a single JSON document (in which case the existing plain-text
/// render stays). Drops the result when the modal closed, switched
/// events, or the side is no longer expecting one.
pub fn apply_json_pretty_result(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
    pretty: Option<String>,
) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    if modal.event_id != event_id {
        return;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    if !buf.in_flight_pretty {
        return;
    }
    buf.in_flight_pretty = false;
    buf.converted = true;
    if let Some(text) = pretty {
        buf.set_decoded(ContentRender::Text {
            text,
            pretty_printed: true,
        });
        on_content_changed(modal);
    }
}

pub fn apply_modal_chunk_failed(
    state: &mut TracerState,
    event_id: i64,
    side: crate::client::ContentSide,
    _offset: usize,
    error: String,
) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    if modal.event_id != event_id {
        return;
    }
    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    buf.in_flight = false;
    buf.last_error = Some(error);
}

/// Distance in rendered lines from the viewport bottom to the tail at
/// which we fire the next fetch.
const STREAM_LOOKAHEAD_LINES: usize = 100;

/// Scroll to `new_offset` and return any fetch requests the scroll
/// implies (auto-stream).
pub fn content_modal_scroll_to(
    state: &mut TracerState,
    new_offset: usize,
    cfg: &crate::config::TracerCeilingConfig,
) -> Vec<ModalFetchRequest> {
    let Some(modal) = state.content_modal.as_mut() else {
        return Vec::new();
    };
    modal.scroll.vertical.offset = new_offset;

    let side = match modal.active_tab {
        ContentModalTab::Input => crate::client::ContentSide::Input,
        ContentModalTab::Output => crate::client::ContentSide::Output,
        // Diff is capped per `[tracer.ceiling] diff` (default 16 MiB);
        // both sides are loaded eagerly on modal open when Diff is the
        // landing tab. No auto-stream here, ever.
        ContentModalTab::Diff => return Vec::new(),
    };
    let buf = match side {
        crate::client::ContentSide::Input => &modal.input,
        crate::client::ContentSide::Output => &modal.output,
    };
    if buf.fully_loaded || buf.in_flight {
        return Vec::new();
    }

    // The cap limits both whether to fetch and how much.
    let cap = match buf.effective_ceiling {
        Some(resolved) => resolved,
        None => provisional_ceiling(cfg),
    };

    let line_count = buf.line_count();
    let viewport_bottom = modal
        .scroll
        .vertical
        .offset
        .saturating_add(modal.scroll.vertical.last_viewport_rows);
    let distance_to_tail = line_count.saturating_sub(viewport_bottom);

    if distance_to_tail > STREAM_LOOKAHEAD_LINES {
        return Vec::new();
    }

    let remaining = match cap {
        Some(c) => c.saturating_sub(buf.loaded.len()),
        None => MODAL_CHUNK_BYTES,
    };
    if remaining == 0 {
        return Vec::new();
    }
    let len = MODAL_CHUNK_BYTES.min(remaining);

    let buf = match side {
        crate::client::ContentSide::Input => &mut modal.input,
        crate::client::ContentSide::Output => &mut modal.output,
    };
    buf.in_flight = true;

    vec![ModalFetchRequest {
        event_id: modal.event_id,
        cluster_node_id: modal.cluster_node_id.clone(),
        side,
        offset: buf.loaded.len(),
        len,
    }]
}

/// Total scrollable line count for the currently active tab of the modal.
/// For Diff, counts `diff_cache.lines`; for Input/Output, counts the rows of that side.
/// Returns 0 when the modal is not open.
pub fn content_modal_line_count(state: &TracerState) -> usize {
    let Some(modal) = state.content_modal.as_ref() else {
        return 0;
    };
    match modal.active_tab {
        ContentModalTab::Diff => modal
            .diff_cache
            .as_ref()
            .map(|c| c.lines.len())
            .unwrap_or(0),
        ContentModalTab::Input => modal.input.line_count(),
        ContentModalTab::Output => modal.output.line_count(),
    }
}

/// Scroll the modal by `delta` lines (positive = down, negative = up) and
/// return any auto-stream fetch requests the new position implies.
/// Clamps offset to `[0, line_count.saturating_sub(1)]`.
pub fn content_modal_scroll_by(
    state: &mut TracerState,
    delta: isize,
    cfg: &crate::config::TracerCeilingConfig,
) -> Vec<ModalFetchRequest> {
    let line_count = content_modal_line_count(state);
    let current = state
        .content_modal
        .as_ref()
        .map(|m| m.scroll.vertical.offset)
        .unwrap_or(0);
    let new_offset = if delta >= 0 {
        current
            .saturating_add(delta as usize)
            .min(line_count.saturating_sub(1))
    } else {
        current.saturating_sub((-delta) as usize)
    };
    content_modal_scroll_to(state, new_offset, cfg)
}

/// Shift the horizontal-scroll offset by `delta` columns (positive =
/// right, negative = left). Clamps at 0 on the left; no hard upper
/// bound. The render layer clips whatever the terminal can show.
pub fn content_modal_scroll_horizontal_by(state: &mut TracerState, delta: isize) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    modal.scroll.horizontal_offset = if delta >= 0 {
        modal
            .scroll
            .horizontal_offset
            .saturating_add(delta as usize)
    } else {
        modal
            .scroll
            .horizontal_offset
            .saturating_sub((-delta) as usize)
    };
}

/// Set the horizontal-scroll offset to 0 (leftmost column). Used by
/// `Home` and on tab switch.
pub fn content_modal_scroll_horizontal_home(state: &mut TracerState) {
    if let Some(modal) = state.content_modal.as_mut() {
        modal.scroll.horizontal_offset = 0;
    }
}

/// Scroll the modal so that the current search match (if any) is visible.
/// Sets `scroll_offset = match.line_idx` when the match is outside the
/// viewport. Leaves the offset unchanged when the match is already visible
/// to avoid jitter. Returns any auto-stream requests the new position implies.
pub fn content_modal_scroll_to_match(
    state: &mut TracerState,
    cfg: &crate::config::TracerCeilingConfig,
) -> Vec<ModalFetchRequest> {
    let Some(modal) = state.content_modal.as_ref() else {
        return Vec::new();
    };
    let Some(search) = modal.search.as_ref() else {
        return Vec::new();
    };
    let Some(idx) = search.current else {
        return Vec::new();
    };
    let Some(span) = search.matches.get(idx) else {
        return Vec::new();
    };
    let line = span.line_idx;
    let offset = modal.scroll.vertical.offset;
    let rows = modal.scroll.vertical.last_viewport_rows.max(1);
    // Hunk headers take rows of their own on the Diff tab.
    let headers = match (modal.active_tab, modal.diff_cache.as_ref()) {
        (ContentModalTab::Diff, Some(cache)) => cache
            .hunks
            .iter()
            .filter(|h| (offset..=line).contains(&(h.line_idx as usize)))
            .count(),
        _ => 0,
    };
    if line < offset || line + headers >= offset + rows {
        content_modal_scroll_to(state, line, cfg)
    } else {
        Vec::new()
    }
}

// ── Diff eligibility ──────────────────────────────────────────────────────────

/// MIME allowlist helper. Returns true for a single MIME string that
/// belongs to the allowlist (literal or wildcard).
fn mime_is_diffable_single(mime: &str) -> bool {
    const LITERAL: &[&str] = &[
        "application/json",
        "application/xml",
        "application/x-ndjson",
        "application/yaml",
        "text/yaml",
        "text/csv",
        "text/tab-separated-values",
        "text/plain",
    ];
    if LITERAL.contains(&mime) {
        return true;
    }
    if mime.starts_with("text/") {
        return true;
    }
    if mime.starts_with("application/") && (mime.ends_with("+json") || mime.ends_with("+xml")) {
        return true;
    }
    false
}

/// Resolve [`Diffable`] given the modal header and both side buffers.
///
/// Evaluation order: availability → mime pair → size cap → byte-equal.
/// Returns `Pending` when MIME-less UTF-8 fallback cannot decide yet
/// (either side still loading).
pub fn resolve_diffable(
    header: &ContentModalHeader,
    input: &SideBuffer,
    output: &SideBuffer,
    cfg: &crate::config::TracerCeilingConfig,
) -> Diffable {
    if !header.input_available {
        return Diffable::NotAvailable(NotDiffableReason::InputUnavailable);
    }
    if !header.output_available {
        return Diffable::NotAvailable(NotDiffableReason::OutputUnavailable);
    }

    // Tabular sides bypass the mime allowlist. The format tag is authoritative.
    match (&input.decoded, &output.decoded) {
        (
            ContentRender::Tabular {
                format: a,
                decoded_bytes: a_bytes,
                ..
            },
            ContentRender::Tabular {
                format: b,
                decoded_bytes: b_bytes,
                ..
            },
        ) => {
            if a != b {
                return Diffable::NotAvailable(NotDiffableReason::MimeMismatch);
            }
            // Same format: gate on the diff cap (decoded_bytes is the JSON-Lines
            // byte length, the same quantity the existing size check uses).
            if let Some(cap) = cfg.diff
                && (*a_bytes > cap || *b_bytes > cap)
            {
                return Diffable::NotAvailable(NotDiffableReason::SizeExceedsDiffCap);
            }
            return Diffable::Ok;
        }
        (ContentRender::Tabular { .. }, ContentRender::Empty) if !output.fully_loaded => {
            return Diffable::Pending;
        }
        (ContentRender::Empty, ContentRender::Tabular { .. }) if !input.fully_loaded => {
            return Diffable::Pending;
        }
        (ContentRender::Tabular { .. }, _) | (_, ContentRender::Tabular { .. }) => {
            // One side tabular, the other not, mixed binary/text isn't diffable.
            return Diffable::NotAvailable(NotDiffableReason::MimeMismatch);
        }
        _ => {} // Fall through to existing mime/size checks for non-Tabular pairs.
    }

    let mime_ok = match (header.input_mime.as_deref(), header.output_mime.as_deref()) {
        (Some(i), Some(o)) if i == o && mime_is_diffable_single(i) => true,
        (Some(_), Some(_)) => false,
        (None, None) => match (&input.decoded, &output.decoded) {
            (ContentRender::Text { .. }, ContentRender::Text { .. }) => true,
            (ContentRender::Empty, _) | (_, ContentRender::Empty)
                if input.loaded.is_empty() || output.loaded.is_empty() =>
            {
                if !input.fully_loaded || !output.fully_loaded {
                    // At least one side is empty but not yet fully loaded,
                    // wait for the fetch to complete before deciding.
                    return Diffable::Pending;
                }
                // Both sides fully loaded and at least one is empty.
                // Fall through as diffable so the byte-equality check below
                // resolves to NoDifferences for two empty buffers.
                true
            }
            _ => false,
        },
        _ => false,
    };
    if !mime_ok {
        return Diffable::NotAvailable(NotDiffableReason::MimeMismatch);
    }

    let isize = header.input_size.unwrap_or(input.loaded.len() as u64);
    let osize = header.output_size.unwrap_or(output.loaded.len() as u64);
    let exceeds = match cfg.diff {
        Some(cap) => isize > cap as u64 || osize > cap as u64,
        None => false,
    };
    if exceeds {
        return Diffable::NotAvailable(NotDiffableReason::SizeExceedsDiffCap);
    }

    if input.fully_loaded && output.fully_loaded {
        if input.loaded == output.loaded {
            return Diffable::NotAvailable(NotDiffableReason::NoDifferences);
        }
        return Diffable::Ok;
    }
    Diffable::Pending
}

/// Number of context lines to surround each change group with.
const DIFF_CONTEXT_LINES: usize = 3;

/// Time limit for one diff. When it runs out, the rest is reported as
/// replaced, so the result is still complete but coarser.
const DIFF_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);

/// Longest line that gets a character-level diff. Its cost grows with the
/// square of the line length.
const MAX_INLINE_DIFF_BYTES: usize = 4 * crate::bytes::KIB as usize;

/// Compute the unified-diff cache for `(input, output)`. Line-based, and
/// limited to `DIFF_BUDGET`.
///
/// For `Replace` ops (block of N old lines becoming M new lines), the
/// `-` and `+` lines are **interleaved pairwise** so each changed
/// position reads as `-old / +new` adjacent, much easier to scan than
/// "all deletes followed by all inserts" when many or every line of a
/// CSV / table-like body has changed. When `N != M`, leftover lines
/// from the longer side are appended after the paired block.
pub fn compute_diff_cache(
    input: &str,
    output: &str,
    cfg: &crate::config::TracerCeilingConfig,
) -> DiffRender {
    compute_diff_within(input, output, cfg, DIFF_BUDGET)
}

fn compute_diff_within(
    input: &str,
    output: &str,
    cfg: &crate::config::TracerCeilingConfig,
    budget: std::time::Duration,
) -> DiffRender {
    // Defensive: honour the configured cap even if resolve_diffable was
    // bypassed or stale. Return an empty render for oversized input.
    if let Some(cap) = cfg.diff
        && (input.len() > cap || output.len() > cap)
    {
        return DiffRender::default();
    }
    let deadline = std::time::Instant::now() + budget;
    let diff = similar::TextDiff::configure()
        .deadline(deadline)
        .diff_lines(input, output);
    // Pre-split both bodies so we can index by line number for the
    // interleave path. `split_inclusive('\n')` keeps the trailing
    // newline, matching `iter_changes` text content; we strip it
    // when building each `DiffLine` so the renderer doesn't draw a
    // dangling empty line per row.
    let old_lines: Vec<&str> = input.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = output.split_inclusive('\n').collect();

    let mut lines: Vec<DiffLine> = Vec::new();
    let mut hunks: Vec<HunkAnchor> = Vec::new();

    for group in diff.grouped_ops(DIFF_CONTEXT_LINES) {
        let hunk_start = lines.len();
        let (input_line, output_line) = group
            .first()
            .map(|op| {
                (
                    op.old_range().start as u32 + 1,
                    op.new_range().start as u32 + 1,
                )
            })
            .unwrap_or((0, 0));
        hunks.push(HunkAnchor {
            line_idx: hunk_start as u32,
            input_line,
            output_line,
        });

        for op in group {
            match op.tag() {
                similar::DiffTag::Equal => {
                    let old_range = op.old_range();
                    let new_range = op.new_range();
                    for (oi, ni) in old_range.zip(new_range) {
                        if let Some(text) = old_lines.get(oi).copied() {
                            lines.push(make_diff_line(
                                similar::ChangeTag::Equal,
                                text,
                                Some((oi + 1) as u32),
                                Some((ni + 1) as u32),
                            ));
                        }
                    }
                }
                similar::DiffTag::Delete => {
                    for oi in op.old_range() {
                        if let Some(text) = old_lines.get(oi).copied() {
                            lines.push(make_diff_line(
                                similar::ChangeTag::Delete,
                                text,
                                Some((oi + 1) as u32),
                                None,
                            ));
                        }
                    }
                }
                similar::DiffTag::Insert => {
                    for ni in op.new_range() {
                        if let Some(text) = new_lines.get(ni).copied() {
                            lines.push(make_diff_line(
                                similar::ChangeTag::Insert,
                                text,
                                None,
                                Some((ni + 1) as u32),
                            ));
                        }
                    }
                }
                similar::DiffTag::Replace => {
                    let old_range = op.old_range();
                    let new_range = op.new_range();
                    let pair_count = old_range.len().min(new_range.len());

                    // Interleaved pairs: -old[k] +new[k] with a
                    // char-level inline diff between each pair so the
                    // renderer can dim unchanged prefix/suffix bytes
                    // and emphasize only the actually-differing
                    // substrings.
                    for k in 0..pair_count {
                        let oi = old_range.start + k;
                        let ni = new_range.start + k;
                        let old_text = old_lines.get(oi).copied();
                        let new_text = new_lines.get(ni).copied();
                        let (old_segments, new_segments) = match (old_text, new_text) {
                            (Some(o), Some(n)) => {
                                let trimmed_old = strip_trailing_newline(o);
                                let trimmed_new = strip_trailing_newline(n);
                                compute_inline_segments(trimmed_old, trimmed_new, deadline)
                            }
                            _ => (None, None),
                        };
                        if let Some(text) = old_text {
                            let mut line = make_diff_line(
                                similar::ChangeTag::Delete,
                                text,
                                Some((oi + 1) as u32),
                                None,
                            );
                            line.inline_diff = old_segments;
                            lines.push(line);
                        }
                        if let Some(text) = new_text {
                            let mut line = make_diff_line(
                                similar::ChangeTag::Insert,
                                text,
                                None,
                                Some((ni + 1) as u32),
                            );
                            line.inline_diff = new_segments;
                            lines.push(line);
                        }
                    }
                    // Trailing unmatched old lines (deletions only).
                    for k in pair_count..old_range.len() {
                        let oi = old_range.start + k;
                        if let Some(text) = old_lines.get(oi).copied() {
                            lines.push(make_diff_line(
                                similar::ChangeTag::Delete,
                                text,
                                Some((oi + 1) as u32),
                                None,
                            ));
                        }
                    }
                    // Trailing unmatched new lines (insertions only).
                    for k in pair_count..new_range.len() {
                        let ni = new_range.start + k;
                        if let Some(text) = new_lines.get(ni).copied() {
                            lines.push(make_diff_line(
                                similar::ChangeTag::Insert,
                                text,
                                None,
                                Some((ni + 1) as u32),
                            ));
                        }
                    }
                }
            }
        }
    }

    let change_stops = compute_change_stops(&lines);
    DiffRender {
        lines,
        hunks,
        change_stops,
    }
}

/// Walk `lines` once and collect the line indices where the user
/// expects Ctrl+↓ to land. See [`DiffRender::change_stops`] for the
/// rule. Run alone because `compute_diff_cache` emits lines in multiple
/// branches and a post-pass keeps the rule in one place.
fn compute_change_stops(lines: &[DiffLine]) -> Vec<u32> {
    let mut stops = Vec::new();
    let mut prev: Option<similar::ChangeTag> = None;
    for (idx, line) in lines.iter().enumerate() {
        let stop = match (prev, line.tag) {
            (_, similar::ChangeTag::Equal) => false,
            (None | Some(similar::ChangeTag::Equal), _) => true,
            (Some(similar::ChangeTag::Insert), similar::ChangeTag::Delete) => true,
            _ => false,
        };
        if stop {
            stops.push(idx as u32);
        }
        prev = Some(line.tag);
    }
    stops
}

/// Trim a single trailing `\n`. The counterpart to
/// `split_inclusive('\n')` for char-level inline diffs that should
/// not treat the newline itself as a differing byte.
fn strip_trailing_newline(s: &str) -> &str {
    s.strip_suffix('\n').unwrap_or(s)
}

/// Compute char-level inline-diff segments between two paired lines.
/// Returns `(old_segments, new_segments)` where each segment marks a
/// byte range into its side's text and whether those bytes differ
/// from the paired counterpart. Segments cover the full text (no
/// gaps) so the renderer can walk them without the original string.
///
/// Returns `(None, None)`, meaning the whole line is shown as changed,
/// when the lines are equal, longer than `MAX_INLINE_DIFF_BYTES`, or the
/// deadline has passed.
fn compute_inline_segments(
    old: &str,
    new: &str,
    deadline: std::time::Instant,
) -> (Option<Vec<InlineSegment>>, Option<Vec<InlineSegment>>) {
    if old == new
        || old.len().max(new.len()) > MAX_INLINE_DIFF_BYTES
        || std::time::Instant::now() >= deadline
    {
        return (None, None);
    }
    // Char-level diff. Byte offsets are derived via `char_indices()`
    // so the returned segments index into the original &str correctly
    // even for multi-byte UTF-8.
    let diff = similar::TextDiff::configure()
        .deadline(deadline)
        .diff_chars(old, new);
    let old_char_boundaries = char_byte_boundaries(old);
    let new_char_boundaries = char_byte_boundaries(new);

    let mut old_segments: Vec<InlineSegment> = Vec::new();
    let mut new_segments: Vec<InlineSegment> = Vec::new();

    for op in diff.ops() {
        match op.tag() {
            similar::DiffTag::Equal => {
                let old_r = op.old_range();
                let new_r = op.new_range();
                push_segment(
                    &mut old_segments,
                    old_char_boundaries[old_r.start],
                    old_char_boundaries[old_r.end],
                    false,
                );
                push_segment(
                    &mut new_segments,
                    new_char_boundaries[new_r.start],
                    new_char_boundaries[new_r.end],
                    false,
                );
            }
            similar::DiffTag::Delete => {
                let old_r = op.old_range();
                push_segment(
                    &mut old_segments,
                    old_char_boundaries[old_r.start],
                    old_char_boundaries[old_r.end],
                    true,
                );
            }
            similar::DiffTag::Insert => {
                let new_r = op.new_range();
                push_segment(
                    &mut new_segments,
                    new_char_boundaries[new_r.start],
                    new_char_boundaries[new_r.end],
                    true,
                );
            }
            similar::DiffTag::Replace => {
                let old_r = op.old_range();
                let new_r = op.new_range();
                push_segment(
                    &mut old_segments,
                    old_char_boundaries[old_r.start],
                    old_char_boundaries[old_r.end],
                    true,
                );
                push_segment(
                    &mut new_segments,
                    new_char_boundaries[new_r.start],
                    new_char_boundaries[new_r.end],
                    true,
                );
            }
        }
    }

    (Some(old_segments), Some(new_segments))
}

/// Byte offsets for each char boundary in `s`, with a trailing
/// sentinel = `s.len()` so `boundaries[char_idx..char_idx+count]`
/// resolves to the correct byte range for any char slice.
fn char_byte_boundaries(s: &str) -> Vec<usize> {
    let mut v: Vec<usize> = s.char_indices().map(|(b, _)| b).collect();
    v.push(s.len());
    v
}

fn push_segment(into: &mut Vec<InlineSegment>, start: usize, end: usize, differs: bool) {
    if start == end {
        return;
    }
    if let Some(last) = into.last_mut()
        && last.differs == differs
        && last.range.end == start
    {
        // Merge with previous when adjacent + same flag.
        last.range.end = end;
        return;
    }
    into.push(InlineSegment {
        range: start..end,
        differs,
    });
}

/// Strip the trailing newline retained by `split_inclusive` and wrap
/// the line into a `DiffLine` with no inline-diff segments. Callers
/// that want inline highlighting populate `inline_diff` afterwards
/// via [`compute_inline_segments`].
fn make_diff_line(
    tag: similar::ChangeTag,
    raw: &str,
    input_line: Option<u32>,
    output_line: Option<u32>,
) -> DiffLine {
    let mut text = raw.to_string();
    if text.ends_with('\n') {
        text.pop();
    }
    DiffLine {
        tag,
        text,
        input_line,
        output_line,
        inline_diff: None,
    }
}

/// Resolve diffability for the modal and, when a fresh diff cache is
/// needed, return the texts to compute it from. The caller spawns
/// `compute_diff_cache` off-thread (`tokio::task::spawn_blocking`) and
/// hands the result back via `apply_diff_cache_result`.
///
/// Returns `Some((generation, input, output))` when ALL of:
/// - `Diffable::Ok` (both sides loaded, mime-compatible, under the cap)
/// - `diff_cache` is `None` (was invalidated or never built)
/// - no compute is already in flight for the **current** generation
/// - no decode or pretty-print is pending, since its result would replace
///   the text and make the diff useless
///
/// The generation token lets stale results (from a compute that was
/// in flight when an invalidation arrived) be discarded by
/// `apply_diff_cache_result` without aborting the running job.
///
/// Designed to be called from any reducer that may have just mutated
/// `modal.input` or `modal.output` (chunk arrival, pretty-print
/// arrival, tabular decode arrival). Independent of `modal.active_tab`,
/// users typically open on Input/Output and switch to Diff *after*
/// both chunks have already loaded.
pub fn take_pending_diff_compute(
    modal: &mut ContentModalState,
    cfg: &crate::config::TracerCeilingConfig,
) -> Option<(u64, String, String)> {
    let converting = modal.input.is_converting() || modal.output.is_converting();
    modal.diffable = match resolve_diffable(&modal.header, &modal.input, &modal.output, cfg) {
        // The formats are only known after the decode.
        Diffable::NotAvailable(NotDiffableReason::MimeMismatch) if converting => Diffable::Pending,
        resolved => resolved,
    };
    if modal.diffable != Diffable::Ok || converting {
        return None;
    }
    if modal.diff_cache.is_some() {
        return None;
    }
    if modal.diff_inflight_gen == Some(modal.diff_generation) {
        return None;
    }
    let generation = modal.diff_generation;
    modal.diff_inflight_gen = Some(generation);
    let input_text = side_diff_text(&modal.input);
    let output_text = side_diff_text(&modal.output);
    Some((generation, input_text, output_text))
}

/// Apply the result of an off-thread `compute_diff_cache` onto the
/// modal. Drops the result when:
/// - the modal is closed or belongs to a different `event_id` (stale)
/// - the modal's `diff_generation` has moved past `generation` since
///   the compute was spawned (the inputs changed mid-compute, e.g. a
///   pretty-print arrival invalidated the cache); a fresh compute is
///   already pending for the new generation
pub fn apply_diff_cache_result(
    state: &mut TracerState,
    event_id: i64,
    generation: u64,
    cache: DiffRender,
) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    if modal.event_id != event_id {
        return;
    }
    if modal.diff_generation != generation {
        return;
    }
    modal.diff_inflight_gen = None;
    modal.diff_cache = Some(cache);
    if modal.active_tab == ContentModalTab::Diff {
        refresh_search(modal);
    }
}

/// Pick the text to feed into the line-based diff for a side. Prefers
/// the already-classified `ContentRender` variant over the raw bytes,
/// `Text` carries pretty-printed JSON (single-line diff would be
/// unreadable), and `Tabular` carries JSON-Lines rows (one record per
/// line, ideal for line-based diffing). `Hex` and `Empty` are never
/// reached in practice because diff eligibility is gated upstream on
/// text-typed or tabular-typed MIME pairs.
fn side_diff_text(buf: &SideBuffer) -> String {
    match &buf.decoded {
        ContentRender::Text { text, .. } => text.clone(),
        ContentRender::Tabular { body, .. } => body.clone(),
        ContentRender::Hex { first_4k } => first_4k.clone(),
        ContentRender::Empty => String::new(),
    }
}

pub fn close_content_modal(state: &mut TracerState) {
    state.content_modal = None;
}

pub fn switch_content_modal_tab(
    state: &mut TracerState,
    new_tab: ContentModalTab,
    cfg: &crate::config::TracerCeilingConfig,
) -> Vec<ModalFetchRequest> {
    let Some(modal) = state.content_modal.as_mut() else {
        return Vec::new();
    };
    if modal.active_tab == new_tab {
        return Vec::new();
    }

    modal.active_tab = new_tab;
    modal.scroll.reset();
    modal.search = None;
    if !matches!(new_tab, ContentModalTab::Diff) {
        modal.last_nondiff_tab = new_tab;
    }

    let event_id = modal.event_id;
    let initial_len = match provisional_ceiling(cfg) {
        Some(cap) => MODAL_CHUNK_BYTES.min(cap),
        None => MODAL_CHUNK_BYTES,
    };
    let mut fired: Vec<ModalFetchRequest> = Vec::new();
    let mut fire = |side: crate::client::ContentSide, buf: &mut SideBuffer| {
        if buf.in_flight || !buf.loaded.is_empty() || buf.fully_loaded {
            return;
        }
        buf.in_flight = true;
        fired.push(ModalFetchRequest {
            event_id,
            cluster_node_id: modal.cluster_node_id.clone(),
            side,
            offset: 0,
            len: initial_len,
        });
    };
    match new_tab {
        ContentModalTab::Input if modal.header.input_available => {
            fire(crate::client::ContentSide::Input, &mut modal.input);
        }
        ContentModalTab::Output if modal.header.output_available => {
            fire(crate::client::ContentSide::Output, &mut modal.output);
        }
        ContentModalTab::Diff => {
            if modal.header.input_available {
                fire(crate::client::ContentSide::Input, &mut modal.input);
            }
            if modal.header.output_available {
                fire(crate::client::ContentSide::Output, &mut modal.output);
            }
        }
        _ => {}
    }
    fired
}

pub fn hunk_next(state: &mut TracerState) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    let Some(cache) = modal.diff_cache.as_ref() else {
        return;
    };
    let current = modal.scroll.vertical.offset as u32;
    if let Some(&next) = cache.change_stops.iter().find(|&&i| i > current) {
        modal.scroll.vertical.offset = next as usize;
    }
}

pub fn hunk_prev(state: &mut TracerState) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    let Some(cache) = modal.diff_cache.as_ref() else {
        return;
    };
    let current = modal.scroll.vertical.offset as u32;
    if let Some(&prev) = cache.change_stops.iter().rev().find(|&&i| i < current) {
        modal.scroll.vertical.offset = prev as usize;
    }
}

/// Render the currently visible tab's contents as plain text for the
/// clipboard. Returns `None` when there is nothing to copy.
pub fn content_modal_copy_text(state: &TracerState) -> Option<String> {
    let modal = state.content_modal.as_ref()?;
    match modal.active_tab {
        ContentModalTab::Input => {
            if modal.input.loaded.is_empty() {
                return None;
            }
            Some(String::from_utf8_lossy(&modal.input.loaded).into_owned())
        }
        ContentModalTab::Output => {
            if modal.output.loaded.is_empty() {
                return None;
            }
            Some(String::from_utf8_lossy(&modal.output.loaded).into_owned())
        }
        ContentModalTab::Diff => {
            let cache = modal.diff_cache.as_ref()?;
            let mut buf = String::new();
            for line in &cache.lines {
                let prefix = match line.tag {
                    similar::ChangeTag::Insert => "+ ",
                    similar::ChangeTag::Delete => "- ",
                    similar::ChangeTag::Equal => "  ",
                };
                buf.push_str(prefix);
                buf.push_str(&line.text);
                buf.push('\n');
            }
            Some(buf)
        }
    }
}

// ── Content modal search helpers ──────────────────────────────────────────────

/// Matches for `query` in the active tab, with the line numbers the
/// renderer uses.
fn find_matches(modal: &ContentModalState, query: &str) -> Vec<MatchSpan> {
    let side = match modal.active_tab {
        ContentModalTab::Input => &modal.input,
        ContentModalTab::Output => &modal.output,
        ContentModalTab::Diff => {
            let lines = modal.diff_cache.iter().flat_map(|c| &c.lines);
            return compute_line_matches(lines.map(|l| l.text.as_str()), query);
        }
    };
    let lines = (0..side.line_count()).map_while(|i| side.line(i));
    compute_line_matches(lines.map(|(_, text)| text), query)
}

/// Search again after the text of the active tab changed.
fn refresh_search(modal: &mut ContentModalState) {
    if let Some(mut search) = modal.search.take() {
        search.refresh_matches(find_matches(modal, &search.query));
        modal.search = Some(search);
    }
}

/// Change the query while it is being typed and search again. No-op when
/// no search prompt is open.
fn edit_search(state: &mut TracerState, edit: impl FnOnce(&mut String)) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    let Some(mut search) = modal.search.take() else {
        return;
    };
    if search.input_active {
        edit(&mut search.query);
        search.set_matches(find_matches(modal, &search.query));
    }
    modal.search = Some(search);
}

/// Append a character to the search query.
pub fn content_modal_search_push(state: &mut TracerState, ch: char) {
    edit_search(state, |query| query.push(ch));
}

/// Remove the last character from the search query.
pub fn content_modal_search_pop(state: &mut TracerState) {
    edit_search(state, |query| {
        query.pop();
    });
}

/// Commit the current query. If the query is empty, closes search. Otherwise
/// flips `input_active` to false and `committed` to true.
pub fn content_modal_search_commit(state: &mut TracerState) {
    let Some(modal) = state.content_modal.as_mut() else {
        return;
    };
    let Some(search) = modal.search.as_mut() else {
        return;
    };
    if search.query.is_empty() {
        modal.search = None;
        return;
    }
    search.input_active = false;
    search.committed = true;
}

/// Cancel search and clear all search state from the modal.
pub fn content_modal_search_cancel(state: &mut TracerState) {
    if let Some(modal) = state.content_modal.as_mut() {
        modal.search = None;
    }
}

// ---------------------------------------------------------------------------
// Ceiling resolution helpers
// ---------------------------------------------------------------------------

/// Resolve the per-side ceiling once enough bytes have landed to
/// sniff the format. Idempotent, returns early if already resolved.
///
/// Called by the modal reducer after each chunk append; the first
/// call decides whether `cfg.text` or `cfg.tabular` applies, based
/// on the buffer's leading magic bytes.
pub fn apply_first_chunk_and_resolve_ceiling(
    side: &mut SideBuffer,
    chunk: &[u8],
    cfg: &crate::config::TracerCeilingConfig,
) {
    if side.effective_ceiling.is_some() {
        return;
    }
    let resolved = match crate::client::tracer::detect_tabular_format(chunk) {
        Some(_) => cfg.tabular,
        None => cfg.text,
    };
    side.effective_ceiling = Some(resolved);
}

/// Provisional ceiling = `max(text, tabular)`. Used for the first
/// chunk fetch before the format is known. If either knob is
/// unbounded (`None`), the provisional ceiling is also unbounded.
pub fn provisional_ceiling(cfg: &crate::config::TracerCeilingConfig) -> Option<usize> {
    match (cfg.text, cfg.tabular) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (None, _) | (_, None) => None,
    }
}

#[cfg(test)]
pub(crate) mod tests;
