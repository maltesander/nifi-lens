//! WorkerRegistry: owns the workers that live as long as their tab is
//! visible, and the cluster-endpoint subscriptions of the visible tab.
//!
//! Browser has a detail worker and Events a watch worker. The other tabs
//! have none: Overview and Bulletins read the cluster store, and Tracer
//! starts a task per request.

use std::sync::Arc;

use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinHandle;

use crate::app::state::ViewId;
use crate::client::NifiClient;
use crate::error::NifiLensError;
use crate::event::{AppEvent, ViewPayload};
use crate::view::events::state::{EventsState, TailCursor, WatchSession, WatchStatus};

/// Ship a poll result to the UI task: success becomes `AppEvent::Data`,
/// error is logged at `warn!` and forwarded as `AppEvent::IntentOutcome`.
/// `label` identifies the worker in log output.
pub(crate) async fn send_poll_result(
    tx: &mpsc::Sender<AppEvent>,
    label: &'static str,
    result: Result<ViewPayload, NifiLensError>,
) {
    match result {
        Ok(payload) => {
            if tx.send(AppEvent::Data(payload)).await.is_err() {
                tracing::debug!(worker = label, "channel closed during data send");
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, worker = label, "poll failed");
            if tx.send(AppEvent::IntentOutcome(Err(err))).await.is_err() {
                tracing::debug!(worker = label, "channel closed during error send");
            }
        }
    }
}

/// Newtype around a `tokio::task::JoinHandle<()>` whose `Drop` impl
/// calls `abort()`. Replaces the explicit `if let Some(h) = handle.take()
/// { h.abort(); }` pattern across `BrowserState`'s view-local worker
/// handles so abort happens automatically when the field is replaced
/// or the parent struct is dropped.
///
/// `JoinHandle::abort()` is idempotent and safe to call after the task
/// has finished; this wrapper inherits those semantics.
#[derive(Debug)]
pub struct AbortOnDrop(JoinHandle<()>);

impl AbortOnDrop {
    /// Wrap a freshly-spawned handle so it aborts when this struct drops.
    pub fn new(handle: JoinHandle<()>) -> Self {
        Self(handle)
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Tracks which view is currently "active" (i.e. the owner of the
/// subscription set and any spawned worker handle).
///
/// "Active view" is tracked apart from the handles because most views have
/// no worker, yet every view takes part in the subscribe and unsubscribe
/// bookkeeping.
#[derive(Default)]
pub struct WorkerRegistry {
    /// The view that currently "owns" the subscribe state.
    active: Option<ViewId>,
    /// Browser's detail worker, while Browser is active.
    handle: Option<JoinHandle<()>>,
    /// Tab-scoped Events watch worker handle. Aborted when the user
    /// leaves the Events tab and respawned on re-entry as long as a
    /// `WatchSession` is still active on `EventsState`.
    pub events_watch_handle: Option<JoinHandle<()>>,
    /// True while a watch is paused only because the Events tab is hidden.
    watch_suspended: bool,
}

impl WorkerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensure `view` is the active view. On transition, the outgoing
    /// view's subscriptions are released and any spawned handle is
    /// aborted; then the incoming view's subscriptions are taken and
    /// (for Browser) a worker is spawned.
    ///
    /// `cluster` is the central `ClusterStore`. The registry calls
    /// `subscribe` on entry into a view and `unsubscribe` on exit so
    /// `ClusterStore` can gate expensive endpoints to only the views
    /// that need them.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure(
        &mut self,
        view: ViewId,
        client: &Arc<RwLock<NifiClient>>,
        tx: &mpsc::Sender<AppEvent>,
        browser: &mut crate::view::browser::state::BrowserState,
        events: &mut EventsState,
        cluster: &mut crate::cluster::ClusterStore,
        config: &crate::config::Config,
    ) {
        if self.active == Some(view) {
            return;
        }

        // Outgoing view: release subscriptions and drop per-view state
        // BEFORE touching the incoming side. This runs unconditionally
        // on every transition, regardless of whether the outgoing view
        // owned a worker handle.
        if let Some(existing_view) = self.active.take() {
            tracing::debug!(
                from = ?existing_view,
                to = ?view,
                "worker registry: swapping view"
            );
            if let Some(handle) = self.handle.take() {
                handle.abort();
            }
            // The watch worker runs only while the Events tab is visible.
            if existing_view == ViewId::Events {
                if let Some(h) = self.events_watch_handle.take() {
                    h.abort();
                }
                self.suspend_watch(events);
            }
            Self::transition_out(existing_view, cluster, browser);
        }

        // Incoming view: subscribe, then spawn the worker handle (if any).
        Self::transition_in_subscribe(view, cluster);
        self.handle = match view {
            ViewId::Browser => {
                tracing::debug!(?view, "worker registry: spawning browser worker");
                let (detail_tx, detail_rx) = mpsc::unbounded_channel();
                browser.detail_tx = Some(detail_tx);
                Some(crate::view::browser::worker::spawn(
                    client.clone(),
                    tx.clone(),
                    detail_rx,
                ))
            }
            ViewId::Overview => {
                tracing::debug!(?view, "worker registry: overview is store-only");
                None
            }
            ViewId::Bulletins => {
                tracing::debug!(
                    ?view,
                    "worker registry: subscribing bulletins to shared ring"
                );
                None
            }
            ViewId::Events => {
                tracing::debug!(?view, "worker registry: no main worker for events");
                self.wake_watch(events);
                self.start_watch(client, tx, events, config);
                None
            }
            ViewId::Tracer => {
                tracing::debug!(?view, "worker registry: no worker for this view");
                None
            }
        };
        self.active = Some(view);
    }

    /// Unsubscribe the outgoing view from every endpoint it holds and
    /// drop any per-view channels on `AppState`. Pure state-machine
    /// logic; no I/O, no client access, exercised directly by the
    /// transition tests.
    fn transition_out(
        existing_view: ViewId,
        cluster: &mut crate::cluster::ClusterStore,
        browser: &mut crate::view::browser::state::BrowserState,
    ) {
        use crate::cluster::ClusterEndpoint;
        match existing_view {
            ViewId::Overview => {
                cluster.unsubscribe(ClusterEndpoint::RootPgStatus, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::ControllerServices, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::ControllerStatus, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::SystemDiagnostics, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::About, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::Bulletins, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::ClusterNodes, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::TlsCerts, ViewId::Overview);
                cluster.unsubscribe(ClusterEndpoint::ReportingTasks, ViewId::Overview);
            }
            ViewId::Bulletins => {
                cluster.unsubscribe(ClusterEndpoint::Bulletins, ViewId::Bulletins);
            }
            ViewId::Browser => {
                browser.detail_tx = None;
                // Abort any in-flight parameter-context modal worker so
                // it can't deliver stale data after the user has left
                // the Browser tab.
                browser.parameter_modal_handle = None;
                // Tear down the sparkline strip's worker + state so a
                // stale series doesn't render briefly on Browser
                // re-entry before the next periodic tick repopulates.
                browser.close_sparkline();
                // The five cluster endpoints that feed the Browser
                // arena are all released here. While Browser is
                // inactive the store gates the connections fan-out so
                // inactive tabs don't drive per-PG requests.
                cluster.unsubscribe(ClusterEndpoint::RootPgStatus, ViewId::Browser);
                cluster.unsubscribe(ClusterEndpoint::ControllerServices, ViewId::Browser);
                cluster.unsubscribe(ClusterEndpoint::ConnectionsByPg, ViewId::Browser);
                cluster.unsubscribe(ClusterEndpoint::VersionControl, ViewId::Browser);
                cluster.unsubscribe(ClusterEndpoint::ParameterContextBindings, ViewId::Browser);
            }
            ViewId::Events | ViewId::Tracer => {}
        }
    }

    /// Subscribe the incoming view to every endpoint it reads. Pure
    /// state-machine logic; no I/O, no client access, exercised
    /// directly by the transition tests.
    fn transition_in_subscribe(view: ViewId, cluster: &mut crate::cluster::ClusterStore) {
        use crate::cluster::ClusterEndpoint;
        match view {
            ViewId::Overview => {
                // Overview has no per-view worker; it subscribes to
                // nine cluster-wide endpoints and projects each into
                // `OverviewState` via the `redraw_*` reducers.
                cluster.subscribe(ClusterEndpoint::RootPgStatus, ViewId::Overview);
                cluster.subscribe(ClusterEndpoint::ControllerServices, ViewId::Overview);
                cluster.subscribe(ClusterEndpoint::ControllerStatus, ViewId::Overview);
                cluster.subscribe(ClusterEndpoint::SystemDiagnostics, ViewId::Overview);
                cluster.subscribe(ClusterEndpoint::About, ViewId::Overview);
                // Overview's sparkline + noisy-components panel reads
                // from the shared bulletins ring.
                cluster.subscribe(ClusterEndpoint::Bulletins, ViewId::Overview);
                // ClusterNodes feeds the per-node membership join in the
                // Nodes panel (`NodeHealthRow.cluster`).
                cluster.subscribe(ClusterEndpoint::ClusterNodes, ViewId::Overview);
                // TlsCerts probes run per-node; joined into NodeHealthRow.tls_cert.
                cluster.subscribe(ClusterEndpoint::TlsCerts, ViewId::Overview);
                // ReportingTasks feeds the Components-panel row + modal.
                cluster.subscribe(ClusterEndpoint::ReportingTasks, ViewId::Overview);
            }
            ViewId::Bulletins => {
                // Bulletins mirrors the shared `BulletinRing` into its
                // own view state.
                cluster.subscribe(ClusterEndpoint::Bulletins, ViewId::Bulletins);
            }
            ViewId::Browser => {
                // Browser's arena is rebuilt from the cluster snapshot.
                // Subscribe to every endpoint it reads, RootPgStatus
                // provides the PG/processor/connection/port skeleton,
                // ControllerServices attaches CS rows, ConnectionsByPg
                // backfills endpoint ids, VersionControl populates
                // per-PG drift state for tree-row chips and the modal,
                // and ParameterContextBindings stamps parameter context
                // references onto PGs for the parameter context modal.
                cluster.subscribe(ClusterEndpoint::RootPgStatus, ViewId::Browser);
                cluster.subscribe(ClusterEndpoint::ControllerServices, ViewId::Browser);
                cluster.subscribe(ClusterEndpoint::ConnectionsByPg, ViewId::Browser);
                cluster.subscribe(ClusterEndpoint::VersionControl, ViewId::Browser);
                cluster.subscribe(ClusterEndpoint::ParameterContextBindings, ViewId::Browser);
            }
            ViewId::Events | ViewId::Tracer => {}
        }
    }

    /// Returns the currently-active view, if any. Exposed so the app
    /// loop can detect outgoing-tab identity before calling `ensure`.
    pub fn active_view(&self) -> Option<ViewId> {
        self.active
    }

    /// Stop the watch worker and start a new one from the session on
    /// `events`. The worker holds copies of the query, predicate and cursor,
    /// so this is how an edited predicate, a pause and a resume take effect.
    /// A paused session gets no new worker.
    ///
    /// No-op while the Events tab is hidden: `ensure` starts the worker on
    /// the next entry.
    pub fn restart_events_watch(
        &mut self,
        client: &Arc<RwLock<NifiClient>>,
        tx: &mpsc::Sender<AppEvent>,
        events: &mut EventsState,
        config: &crate::config::Config,
    ) {
        if self.active != Some(ViewId::Events) {
            return;
        }
        if let Some(handle) = self.events_watch_handle.take() {
            handle.abort();
        }
        self.start_watch(client, tx, events, config);
    }

    /// Start the watch worker if the session on `events` calls for one.
    fn start_watch(
        &mut self,
        client: &Arc<RwLock<NifiClient>>,
        tx: &mpsc::Sender<AppEvent>,
        events: &mut EventsState,
        config: &crate::config::Config,
    ) {
        let Some(args) = prepare_watch(events) else {
            return;
        };
        tracing::debug!("worker registry: starting events watch worker");
        self.events_watch_handle = Some(crate::view::events::worker::spawn_watch(
            client.clone(),
            tx.clone(),
            args.narrow,
            args.predicate,
            args.cursor,
            crate::view::events::worker::WatchOptions {
                cadence: config.polling.cluster.events_tail,
                detail_concurrency: config.polling.cluster.batch_concurrency,
                retry_max: config.events.watch_retry_max,
            },
        ));
    }

    /// Pause a running watch because its tab is being hidden, and remember
    /// that it was not the user who paused it.
    fn suspend_watch(&mut self, events: &mut EventsState) {
        self.watch_suspended = events
            .watch()
            .is_some_and(|w| !matches!(w.status, WatchStatus::Paused));
        if self.watch_suspended {
            crate::view::events::pause_watch(events);
        }
    }

    /// Undo `suspend_watch` when the tab becomes visible again. A watch the
    /// user paused stays paused.
    fn wake_watch(&mut self, events: &mut EventsState) {
        if std::mem::take(&mut self.watch_suspended) {
            crate::view::events::resume_watch(events);
        }
    }

    /// Abort the current worker so the next `ensure()` call spawns a
    /// fresh one. Used after context switch. The view tab hasn't changed
    /// but the backing client has. Subscribers are managed by the caller
    /// via `state.cluster` (see `pending_worker_restart` handling).
    pub fn invalidate(&mut self) {
        self.watch_suspended = false;
        if let Some(handle) = self.handle.take() {
            tracing::debug!(
                active = ?self.active,
                "worker registry: invalidating for context switch"
            );
            handle.abort();
        }
        // The watch worker is bound to the prior client; tear it down
        // alongside the main view worker. The `WatchSession` itself
        // survives on `EventsState`, caller decides whether to keep
        // it across the context switch.
        if let Some(handle) = self.events_watch_handle.take() {
            handle.abort();
        }
        self.active = None;
    }

    /// Abort the currently-running view worker, if any. Called on app
    /// shutdown. The registry only ever holds one active worker, so this
    /// aborts exactly one handle or none.
    pub fn shutdown(&mut self) {
        tracing::debug!("worker registry: shutting down");
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        if let Some(handle) = self.events_watch_handle.take() {
            handle.abort();
        }
        self.active = None;
    }
}

/// What the watch worker is started with, taken from the session.
struct WatchArgs {
    narrow: crate::client::ProvenanceQuery,
    predicate: crate::client::Predicate,
    cursor: Option<TailCursor>,
}

/// Decide whether the current watch session gets a worker, and with what.
/// Returns `None` when there is no session, when it is paused, or when its
/// query is not narrow enough to poll (the status then says so).
fn prepare_watch(events: &mut EventsState) -> Option<WatchArgs> {
    let session = events.watch_mut()?;
    if matches!(session.status, WatchStatus::Paused) {
        return None;
    }
    if !WatchSession::can_start(&session.narrow) {
        session.status = WatchStatus::NarrowRequired;
        return None;
    }
    session.status = WatchStatus::Waiting;
    Some(WatchArgs {
        narrow: session.narrow.clone(),
        predicate: session.predicate.clone(),
        cursor: session.cursor,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::cluster::{ClusterEndpoint, ClusterStore, config::ClusterPollingConfig};
    use crate::event::EventsPayload;
    use crate::view::browser::state::BrowserState;

    #[tokio::test]
    async fn send_poll_result_ok_yields_data_event() {
        let (tx, mut rx) = mpsc::channel(4);
        // Any ViewPayload works for this smoke test; pick Events to
        // avoid depending on the Bulletins ring fixture.
        let payload = ViewPayload::Events(EventsPayload::QueryFailed {
            query_id: None,
            error: "smoke".into(),
        });
        send_poll_result(&tx, "test", Ok(payload)).await;
        let ev = rx.recv().await.expect("event");
        assert!(
            matches!(ev, AppEvent::Data(ViewPayload::Events(_))),
            "expected Data(Events)"
        );
    }

    #[tokio::test]
    async fn send_poll_result_err_yields_intent_outcome() {
        let (tx, mut rx) = mpsc::channel(4);
        let err = NifiLensError::ConfigMissing {
            path: PathBuf::from("/nonexistent"),
        };
        send_poll_result(&tx, "test", Err(err)).await;
        let ev = rx.recv().await.expect("event");
        assert!(
            matches!(ev, AppEvent::IntentOutcome(Err(_))),
            "expected IntentOutcome(Err)"
        );
    }

    /// Simulates the subscription-state-machine half of `ensure`
    /// without constructing a real `NifiClient` / `mpsc::Sender`.
    /// Mirrors the transition logic in `ensure`: early-return when
    /// the view is unchanged, else run `transition_out` + clear any
    /// handle slot + run `transition_in_subscribe` + update `active`.
    ///
    /// Browser normally spawns a real worker handle; the test helper
    /// cannot, so the `handle` slot stays `None` for Browser entries.
    /// The subscribe/unsubscribe bookkeeping is identical to production.
    fn ensure_subscriptions_only(
        registry: &mut WorkerRegistry,
        view: ViewId,
        browser: &mut BrowserState,
        cluster: &mut ClusterStore,
    ) {
        if registry.active == Some(view) {
            return;
        }
        if let Some(existing_view) = registry.active.take() {
            if let Some(handle) = registry.handle.take() {
                handle.abort();
            }
            WorkerRegistry::transition_out(existing_view, cluster, browser);
        }
        WorkerRegistry::transition_in_subscribe(view, cluster);
        registry.active = Some(view);
    }

    /// Count how many of `endpoints` have `view` registered as a
    /// subscriber. Introspects the canonical per-endpoint sets via
    /// `debug_snapshot`, which is the only view-aware accessor the
    /// registry exposes.
    fn count_view_subscriptions(
        store: &ClusterStore,
        view: ViewId,
        endpoints: &[ClusterEndpoint],
    ) -> usize {
        let snap = store.subscribers.debug_snapshot();
        endpoints
            .iter()
            .filter(|ep| {
                snap.iter()
                    .any(|(snap_ep, subs)| snap_ep == *ep && subs.iter().any(|s| s.0 == view))
            })
            .count()
    }

    fn overview_subscriber_total(store: &ClusterStore) -> usize {
        count_view_subscriptions(
            store,
            ViewId::Overview,
            &[
                ClusterEndpoint::RootPgStatus,
                ClusterEndpoint::ControllerServices,
                ClusterEndpoint::ControllerStatus,
                ClusterEndpoint::SystemDiagnostics,
                ClusterEndpoint::About,
                ClusterEndpoint::Bulletins,
                ClusterEndpoint::ClusterNodes,
                ClusterEndpoint::TlsCerts,
                ClusterEndpoint::ReportingTasks,
            ],
        )
    }

    fn browser_subscriber_total(store: &ClusterStore) -> usize {
        count_view_subscriptions(
            store,
            ViewId::Browser,
            &[
                ClusterEndpoint::RootPgStatus,
                ClusterEndpoint::ControllerServices,
                ClusterEndpoint::ConnectionsByPg,
                ClusterEndpoint::VersionControl,
                ClusterEndpoint::ParameterContextBindings,
            ],
        )
    }

    #[test]
    fn ensure_transitions_release_and_acquire_subscribers() {
        // Regression for the pre-fix subscription leak: transitions
        // between handle-less views (Overview → Events, Events → Tracer,
        // Tracer → Bulletins, …) must still fire the outgoing view's
        // unsubscribe path.
        let mut store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        let mut browser = BrowserState::default();
        let mut registry = WorkerRegistry::new();

        // Enter Overview: all nine Overview endpoints are subscribed.
        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(
            overview_subscriber_total(&store),
            9,
            "Overview entry should add nine subscribers"
        );
        assert_eq!(browser_subscriber_total(&store), 0);
        assert_eq!(registry.active, Some(ViewId::Overview));

        // Overview → Events (handle-less transition). Pre-fix, this
        // was the broken path: Overview's nine subscribers leaked for
        // the rest of the session.
        ensure_subscriptions_only(&mut registry, ViewId::Events, &mut browser, &mut store);
        assert_eq!(
            overview_subscriber_total(&store),
            0,
            "Overview → Events must drop all Overview subscribers"
        );
        assert_eq!(registry.active, Some(ViewId::Events));

        // Events → Browser: Browser subscribes to its five endpoints.
        ensure_subscriptions_only(&mut registry, ViewId::Browser, &mut browser, &mut store);
        assert_eq!(
            browser_subscriber_total(&store),
            5,
            "Browser entry should add five subscribers"
        );
        assert_eq!(overview_subscriber_total(&store), 0);

        // Browser → Tracer (handle-less transition out of a handle-
        // owning view). Browser's five subscribers must be released.
        ensure_subscriptions_only(&mut registry, ViewId::Tracer, &mut browser, &mut store);
        assert_eq!(
            browser_subscriber_total(&store),
            0,
            "Browser → Tracer must drop all Browser subscribers"
        );
        assert_eq!(registry.active, Some(ViewId::Tracer));

        // Tracer → Bulletins (handle-less → handle-less). Bulletins
        // alone subscribes to the Bulletins endpoint.
        ensure_subscriptions_only(&mut registry, ViewId::Bulletins, &mut browser, &mut store);
        assert_eq!(store.subscribers.count(ClusterEndpoint::Bulletins), 1);

        // Bulletins → Overview: second Overview entry must re-subscribe
        // all nine endpoints. Bulletins's single subscriber is released
        // before Overview re-adds its own Bulletins subscriber, so the
        // final Bulletins count is 1 (from Overview, not the original).
        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(
            overview_subscriber_total(&store),
            9,
            "Second Overview entry should re-subscribe all nine endpoints"
        );
        assert_eq!(store.subscribers.count(ClusterEndpoint::Bulletins), 1);
    }

    #[test]
    fn ensure_same_view_is_noop() {
        // Calling ensure with the already-active view must not
        // double-count subscribers nor touch the registry.
        let mut store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        let mut browser = BrowserState::default();
        let mut registry = WorkerRegistry::new();

        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(overview_subscriber_total(&store), 9);

        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(
            overview_subscriber_total(&store),
            9,
            "Re-entering the same view must not double-subscribe"
        );
    }

    #[test]
    fn invalidate_clears_active_view() {
        // After `invalidate()` the registry has no active view, so the
        // next `ensure` treats the transition as a fresh entry. This
        // keeps context-switch semantics correct: the caller rebuilds
        // the cluster store, and the next `ensure` subscribes to the
        // fresh store without tripping the "same view, no-op" branch.
        let mut store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        let mut browser = BrowserState::default();
        let mut registry = WorkerRegistry::new();

        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(registry.active, Some(ViewId::Overview));

        registry.invalidate();
        assert_eq!(registry.active, None);
        assert!(registry.handle.is_none());

        // A fresh store (as produced by `spawn_fetchers` after a
        // context switch) starts with zero subscribers; the next
        // `ensure` repopulates them.
        let mut fresh_store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        ensure_subscriptions_only(
            &mut registry,
            ViewId::Overview,
            &mut browser,
            &mut fresh_store,
        );
        assert_eq!(overview_subscriber_total(&fresh_store), 9);
    }

    #[test]
    fn browser_entry_subscribes_to_version_control() {
        let mut store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        let mut browser = BrowserState::default();
        let mut registry = WorkerRegistry::new();

        ensure_subscriptions_only(&mut registry, ViewId::Browser, &mut browser, &mut store);
        assert_eq!(
            store.subscribers.count(ClusterEndpoint::VersionControl),
            1,
            "Browser entry must subscribe to VersionControl"
        );

        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(
            store.subscribers.count(ClusterEndpoint::VersionControl),
            0,
            "Browser → Overview must release the VersionControl subscription"
        );
    }

    #[test]
    fn browser_entry_subscribes_to_parameter_context_bindings() {
        let mut store = ClusterStore::new(
            ClusterPollingConfig::default(),
            100,
            "https://nifi.test:8443".into(),
        );
        let mut browser = BrowserState::default();
        let mut registry = WorkerRegistry::new();

        ensure_subscriptions_only(&mut registry, ViewId::Browser, &mut browser, &mut store);
        assert_eq!(
            store
                .subscribers
                .count(ClusterEndpoint::ParameterContextBindings),
            1,
            "Browser entry must subscribe to ParameterContextBindings"
        );

        ensure_subscriptions_only(&mut registry, ViewId::Overview, &mut browser, &mut store);
        assert_eq!(
            store
                .subscribers
                .count(ClusterEndpoint::ParameterContextBindings),
            0,
            "Browser → Overview must release the ParameterContextBindings subscription"
        );
    }

    // ---- Events watch worker ----

    fn watching() -> crate::view::events::state::EventsState {
        use crate::view::events::state::{EventsState, WatchSession};
        let mut events = EventsState::new();
        events.enter_watch_mode(WatchSession::new_for_component(
            "comp".into(),
            &crate::test_support::tiny_config(),
        ));
        events
    }

    #[test]
    fn a_paused_watch_gets_no_worker() {
        let mut events = watching();
        crate::view::events::pause_watch(&mut events);
        assert!(prepare_watch(&mut events).is_none());
        assert!(matches!(
            events.watch().unwrap().status,
            WatchStatus::Paused
        ));
    }

    #[test]
    fn an_unbounded_watch_gets_no_worker() {
        let mut events = watching();
        events.watch_mut().unwrap().narrow = Default::default();
        assert!(prepare_watch(&mut events).is_none());
        assert!(matches!(
            events.watch().unwrap().status,
            WatchStatus::NarrowRequired
        ));
    }

    #[test]
    fn a_watch_resumes_from_its_cursor() {
        use crate::view::events::state::TailCursor;
        let mut events = watching();
        events.watch_mut().unwrap().cursor = Some(TailCursor {
            last_event_time: std::time::SystemTime::UNIX_EPOCH,
        });
        let args = prepare_watch(&mut events).expect("worker must start");
        assert_eq!(
            args.cursor.map(|c| c.last_event_time),
            Some(std::time::SystemTime::UNIX_EPOCH)
        );
    }

    #[test]
    fn leaving_the_tab_keeps_a_user_pause() {
        let mut reg = WorkerRegistry::new();

        // Paused by the user: still paused after a round trip.
        let mut events = watching();
        crate::view::events::pause_watch(&mut events);
        reg.suspend_watch(&mut events);
        reg.wake_watch(&mut events);
        assert!(prepare_watch(&mut events).is_none());

        // Running: paused only while the tab is hidden.
        let mut events = watching();
        reg.suspend_watch(&mut events);
        assert!(matches!(
            events.watch().unwrap().status,
            WatchStatus::Paused
        ));
        reg.wake_watch(&mut events);
        assert!(prepare_watch(&mut events).is_some());
    }
}
