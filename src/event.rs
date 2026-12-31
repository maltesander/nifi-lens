//! Events that flow through the AppEvent channels.

use crate::error::NifiLensError;

/// Everything the UI task receives.
pub enum AppEvent {
    /// Terminal input forwarded by the crossterm task.
    Input(crossterm::event::Event),
    /// Periodic tick for time-based UI updates (status bar).
    Tick,
    /// Per-view data from a worker task.
    Data(ViewPayload),
    /// Result of an intent dispatch, folded back into AppState by the UI task.
    IntentOutcome(Result<IntentOutcome, NifiLensError>),
    /// Result of a context switch. Separate from `IntentOutcome` because it
    /// must arrive even when events of the old context are discarded, and
    /// because only its failure may close the context switcher.
    ContextSwitchFinished(Result<IntentOutcome, NifiLensError>),
    /// Result of a cluster fetcher. The main loop stores it in
    /// `AppState.cluster` and refreshes the views that show it.
    ClusterUpdate(crate::cluster::ClusterUpdate),
    /// Periodic sparkline series replace from the per-selection
    /// worker. The reducer drops it silently if `(kind, id)` no longer
    /// matches the active selection (defends against the brief window
    /// between worker abort and exit).
    SparklineUpdate {
        kind: crate::client::history::ComponentKind,
        id: String,
        series: crate::client::history::StatusHistorySeries,
    },
    /// 404 from NiFi for the status_history endpoint. Sticky per
    /// `(kind, id)` until selection change. The reducer sets
    /// `SparklineState::endpoint_missing = true`.
    SparklineEndpointMissing {
        kind: crate::client::history::ComponentKind,
        id: String,
    },
    /// Quit, sent when the terminal can no longer be read.
    Quit,
}

/// Data delivered from a view's worker task back into the UI loop.
///
/// Overview and Bulletins have no variant. They only show data from
/// `state.cluster.snapshot`.
#[derive(Debug, Clone)]
pub enum ViewPayload {
    Browser(BrowserPayload),
    Tracer(TracerPayload),
    Events(EventsPayload),
}

/// Results of the Browser workers: node details, modal contents and queue
/// listings. The tree itself is built from `AppState.cluster.snapshot`.
#[derive(Debug, Clone)]
pub enum BrowserPayload {
    Detail(Box<crate::view::browser::state::NodeDetailSnapshot>),
    /// Result of a successful version-control modal load: identity
    /// re-fetched from `/versions/process-groups/{id}` plus the
    /// flattened diff from `/process-groups/{id}/local-modifications`.
    VersionControlModalLoaded {
        pg_id: String,
        identity: Option<crate::cluster::snapshot::VersionControlSummary>,
        differences: crate::client::FlowComparisonGrouped,
    },
    /// Failure of either fetch in the modal load. The reducer renders
    /// `err` inside the modal and clears the worker handle.
    VersionControlModalFailed {
        pg_id: String,
        err: String,
    },
    /// Successful chain fetch for the parameter-context modal. The
    /// reducer installs the chain and clears the worker handle.
    ParameterContextModalLoaded {
        pg_id: String,
        chain: Vec<crate::client::parameter_context::ParameterContextNode>,
    },
    /// Failed chain fetch for the parameter-context modal. The reducer
    /// renders the error inside the modal and clears the worker handle.
    ParameterContextModalFailed {
        pg_id: String,
        err: String,
    },
    /// One page of action-history results for an open action-history
    /// modal. The reducer appends `actions` to the modal's buffer (de-
    /// duplicating by `ActionEntity::id`), updates `total`, and clears
    /// the loading flag.
    ActionHistoryPage {
        source_id: String,
        offset: u32,
        actions: Vec<nifi_rust_client::types::ActionEntity>,
        total: Option<u32>,
    },
    /// Action-history fetch failed. Reducer renders `err` inside the
    /// modal and stops auto-loading.
    ActionHistoryError {
        source_id: String,
        err: String,
    },
    /// Worker has POSTed a listing-request and received a request id from
    /// NiFi. The reducer records the id on `QueueListingState` so a later
    /// refresh chord can DELETE the right id without reaching into worker
    /// state.
    QueueListingRequestIdAssigned {
        queue_id: String,
        request_id: String,
    },
    /// One poll tick of an in-flight listing request, `percent` comes
    /// from NiFi's `percent_completed` field. The reducer updates the
    /// loading chip.
    QueueListingProgress {
        queue_id: String,
        percent: u8,
    },
    /// Terminal success: NiFi returned `state == FINISHED` with summaries.
    /// `total` is NiFi's `queue_size.object_count`; `truncated == true`
    /// when `total > rows.len()` (server caps listing at 100).
    QueueListingComplete {
        queue_id: String,
        rows: Vec<crate::view::browser::state::queue_listing::QueueListingRow>,
        total: u64,
        truncated: bool,
    },
    /// Terminal error: any HTTP failure during POST or polling, or NiFi
    /// reported `state == FAILED`. The reducer renders `err` in the panel
    /// header.
    QueueListingError {
        queue_id: String,
        err: String,
    },
    /// Terminal timeout: 30 s elapsed without `state == FINISHED`. The
    /// reducer renders the timeout chip; user retries via `r`.
    QueueListingTimeout {
        queue_id: String,
    },
    /// Successful per-flowfile peek fetch. Populates the modal's
    /// attribute table and content-claim metadata.
    FlowfilePeek {
        queue_id: String,
        uuid: String,
        attrs: std::collections::BTreeMap<String, String>,
        content_claim: Option<crate::view::browser::state::queue_listing::ContentClaimSummary>,
        mime_type: Option<String>,
    },
    /// Per-flowfile peek fetch failed. Reducer renders `err` inside the
    /// modal.
    FlowfilePeekError {
        queue_id: String,
        uuid: String,
        err: String,
    },
    /// 5-axis access fetch completed. Reducer applies it to
    /// `BrowserState.access_modal` and folds the new audit state into
    /// `ClusterStore.access_audit`.
    AccessModalLoaded {
        component_id: String,
        result: crate::client::access::AccessFetchResult,
        audit: crate::cluster::AccessAuditState,
    },
    /// Catastrophic worker failure (rare, per-axis errors land inside
    /// `result` above). Reducer renders `err` in the modal body.
    AccessModalFailed {
        component_id: String,
        err: String,
    },
    /// Identity drill-in fetch completed.
    IdentityModalLoaded {
        identity_id: String,
        result: crate::client::access::IdentityFetchResult,
    },
    /// Identity drill-in fetch failed.
    IdentityModalFailed {
        identity_id: String,
        err: String,
    },
}

/// Result of a successful intent dispatch.
#[derive(Debug)]
pub enum IntentOutcome {
    ContextSwitched {
        new_context_name: String,
        new_version: semver::Version,
        new_base_url: String,
    },
    ViewRefreshed {
        view: crate::app::state::ViewId,
    },
    Quitting,
    /// The intent is valid but its handler is not implemented yet.
    /// The banner shows `"{intent_name}: not yet implemented"`.
    NotImplemented {
        intent_name: &'static str,
    },
    /// The user asked to goto a component in Browser. The reducer
    /// switches tabs, expands ancestors, and sets selection.
    OpenInBrowserTarget {
        component_id: String,
    },
    /// A lineage query has been submitted; holds the abort handle.
    TracerLineageStarted {
        uuid: String,
        abort: tokio::task::AbortHandle,
    },
    /// Open Events and query a component's last 15 minutes.
    EventsLandingOn {
        component_id: String,
    },
    /// Open Events in watch mode for a component, with the predicate input
    /// focused.
    EventsWatchLandingOn {
        component_id: String,
    },
    /// Open the parameter-context modal of a process group in Browser,
    /// optionally with a parameter preselected.
    OpenParameterContextModalTarget {
        pg_id: String,
        preselect: Option<String>,
    },
    /// Cross-link from Overview reporting-tasks modal: switch to the
    /// Bulletins tab and pre-filter by the reporting task's source id.
    BulletinsLandingOn {
        source_id: String,
    },
}

/// Payload variants pushed from Tracer workers back into the UI loop.
#[derive(Debug, Clone)]
pub enum TracerPayload {
    LineagePartial {
        uuid: String,
        percent: u8,
    },
    LineageDone {
        uuid: String,
        snapshot: crate::client::LineageSnapshot,
        fetched_at: std::time::SystemTime,
    },
    LineageFailed {
        uuid: String,
        error: String,
    },
    EventDetail {
        event_id: i64,
        detail: Box<crate::client::ProvenanceEventDetail>,
    },
    EventDetailFailed {
        event_id: i64,
        error: String,
    },
    Content(crate::client::ContentSnapshot),
    ContentFailed {
        event_id: i64,
        side: crate::client::ContentSide,
        error: String,
    },
    ContentSaved {
        path: std::path::PathBuf,
    },
    ContentSaveFailed {
        path: std::path::PathBuf,
        error: String,
    },
    ModalChunk {
        event_id: i64,
        side: crate::client::ContentSide,
        offset: usize,
        bytes: Vec<u8>,
        eof: bool,
        /// The length the worker asked for; the reducer uses this to
        /// decide whether a short read triggers EOF independently of
        /// client-side classification.
        requested_len: usize,
    },
    ModalChunkFailed {
        event_id: i64,
        side: crate::client::ContentSide,
        offset: usize,
        error: String,
    },
    /// Result of an off-thread tabular decode (Parquet/Avro) spawned
    /// via `tokio::task::spawn_blocking`. The UI-task handler calls
    /// `apply_tabular_decode_result` to install the render.
    ContentDecoded {
        event_id: i64,
        side: crate::client::ContentSide,
        render: crate::client::tracer::ContentRender,
    },
    /// Result of an off-thread JSON pretty-print (`serde_transcode` +
    /// `Serializer::pretty`) spawned via `tokio::task::spawn_blocking`.
    /// `pretty` is `None` when the bytes did not parse as JSON. The
    /// UI-task handler calls `apply_json_pretty_result`.
    JsonPrettyPrinted {
        event_id: i64,
        side: crate::client::ContentSide,
        pretty: Option<String>,
    },
    /// Result of an off-thread Tracer diff cache compute spawned via
    /// `tokio::task::spawn_blocking`. `generation` is the token
    /// `take_pending_diff_compute` issued. The UI-task handler uses
    /// it to drop stale results when an invalidation arrived during
    /// the compute. The handler calls `apply_diff_cache_result`.
    DiffCacheBuilt {
        event_id: i64,
        generation: u64,
        render: crate::view::tracer::state::DiffRender,
    },
}

/// Payload variants pushed from the Events tab worker back into the UI loop.
///
/// The full lifecycle:
/// 1. User submits a query → worker emits `QueryStarted { query_id }`.
/// 2. Worker polls and emits `QueryProgress { percent }` until the server
///    reports `finished = true`.
/// 3. Worker emits `QueryDone { events, fetched_at, truncated }` on success.
/// 4. Worker emits `QueryFailed { error }` on any error during the above.
#[derive(Debug, Clone)]
pub enum EventsPayload {
    QueryStarted {
        query_id: String,
    },
    QueryProgress {
        query_id: String,
        percent: u8,
    },
    QueryDone {
        query_id: String,
        events: Vec<crate::client::ProvenanceEventSummary>,
        fetched_at: std::time::SystemTime,
        truncated: bool,
    },
    QueryFailed {
        query_id: Option<String>,
        error: String,
    },
    /// One event matched the active watch predicate. Carries the
    /// summary and the full attribute list (already fetched by the
    /// worker) so the reducer doesn't need to re-fetch for the
    /// detail pane.
    WatchMatch {
        summary: Box<crate::client::ProvenanceEventSummary>,
        attrs: Vec<crate::client::AttributeTriple>,
    },
    /// Periodic stats heartbeat from the watch worker, emitted at
    /// the end of each tail-loop iteration regardless of whether any
    /// events matched. The reducer updates `WatchStats` and the strip
    /// status.
    WatchTick {
        events_per_sec_ewma: f32,
        last_poll_latency_ms: u64,
        scanned: usize,
        matched: usize,
        detail_fetch_errors: u64,
    },
    /// How far the watch worker has scanned. Sent after each `WatchTick`,
    /// so a restarted worker continues from there.
    WatchCursor(crate::view::events::state::TailCursor),
    /// Watch worker hit a non-recoverable error (will retry with
    /// backoff). Reducer flips status to `Failed { error, retry_in }`.
    WatchFailed {
        error: String,
        retry_in_ms: u64,
    },
}
