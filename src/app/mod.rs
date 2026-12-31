//! App run loop, terminal guard, and panic hook.

pub mod cleanup;
pub mod clipboard;
pub mod history;
pub(crate) mod navigation;
pub mod state;
pub mod ui;
pub mod worker;

use std::io::Stdout;
use std::sync::Arc;

use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::{RwLock, mpsc};

use crate::app::state::{AppState, PendingIntent, ViewId, update};
use crate::app::worker::WorkerRegistry;
use crate::client::NifiClient;
use crate::client::tracer::ContentRender;
use crate::cluster::ClusterEndpoint;
use crate::cluster::store::ClusterUpdate;
use crate::config::Config;
use crate::error::NifiLensError;
use crate::event::{AppEvent, TracerPayload, ViewPayload};
use crate::intent::{Intent, IntentDispatcher};
use crate::logging::StderrToggle;
use crate::view::tracer::state::{DiffLine, DiffRender, compute_diff_cache};

/// Slot count of each `AppEvent` channel. Large enough that a burst of
/// cluster updates does not hold up the fetchers.
const APP_EVENT_CHANNEL_CAPACITY: usize = 256;

/// The saturation watchdog warns while fewer than this many slots are free.
const APP_EVENT_CHANNEL_LOW_WATER: usize = 16;

pub async fn run(
    client: NifiClient,
    config: Config,
    stderr_toggle: StderrToggle,
) -> Result<(), NifiLensError> {
    let detected_version = client.detected_version().clone();
    let context_name = client.context_name().to_string();
    let base_url = client.base_url().to_string();
    let client = Arc::new(RwLock::new(client));
    let config = Arc::new(config);

    // Input, ticks, context switches and quitting outlive a NiFi context, so
    // they have their own channel. Everything else belongs to one context.
    let (ui_tx, mut ui_rx) = mpsc::channel::<AppEvent>(APP_EVENT_CHANNEL_CAPACITY);
    let mut context = ContextChannel::open();
    spawn_input_task(ui_tx.clone());
    spawn_tick_task(ui_tx.clone());

    stderr_toggle.suppress();
    let _terminal_guard = TerminalGuard::enter(stderr_toggle.clone())?;
    install_panic_hook(stderr_toggle.clone());
    let mut terminal = build_terminal()?;

    let mut state = AppState::new(context_name, detected_version, &config, base_url);
    state
        .cluster
        .spawn_fetchers(client.clone(), context.tx.clone());
    let mut workers = WorkerRegistry::new();
    workers.ensure(
        state.current_tab,
        &client,
        &context.tx,
        &mut state.browser,
        &mut state.events,
        &mut state.cluster,
        &config,
    );

    let new_dispatcher = |tx: &mpsc::Sender<AppEvent>| {
        Arc::new(IntentDispatcher {
            client: client.clone(),
            config: config.clone(),
            tx: tx.clone(),
        })
    };
    let mut dispatcher = new_dispatcher(&context.tx);

    terminal
        .draw(|f| ui::render(f, &mut state))
        .map_err(|source| NifiLensError::TerminalInit { source })?;

    loop {
        let event = tokio::select! {
            biased;
            Some(event) = ui_rx.recv() => event,
            Some(event) = context.rx.recv() => event,
            else => break,
        };
        let tx = &context.tx;

        if let AppEvent::ClusterUpdate(update) = event {
            if apply_cluster_update(&mut state, update) {
                terminal
                    .draw(|f| ui::render(f, &mut state))
                    .map_err(|source| NifiLensError::TerminalInit { source })?;
            }
            continue;
        }
        let result = update(&mut state, event, &config);

        if let Some(PendingIntent::SpawnSparklineFetchLoop { kind, id, cadence }) =
            result.sparkline_followup
        {
            start_sparkline(&mut state, &client, tx, kind, id, cadence);
        }

        if let Some(PendingIntent::SpawnQueueListingFetch { queue_id, .. }) =
            result.queue_listing_followup
        {
            start_queue_listing(&mut state, &client, tx, &config, queue_id);
        }

        // Separate from `intent`, so that one content chunk can start both a
        // decode and a diff.
        if let Some(PendingIntent::ComputeDiffCache {
            event_id,
            generation,
            input_text,
            output_text,
            cfg,
        }) = result.tracer_diff_followup
        {
            spawn_content_job(
                tx.clone(),
                move || TracerPayload::DiffCacheBuilt {
                    event_id,
                    generation,
                    render: compute_diff_cache(&input_text, &output_text, &cfg),
                },
                TracerPayload::DiffCacheBuilt {
                    event_id,
                    generation,
                    render: failed_diff(),
                },
            );
        }

        if let Some(pending) = result.intent {
            match pending {
                PendingIntent::SaveEventContent(save) => {
                    crate::view::tracer::worker::spawn_save(
                        client.clone(),
                        tx.clone(),
                        save.path,
                        save.event_id,
                        save.cluster_node_id,
                        save.side,
                    );
                }
                PendingIntent::SpawnModalChunks(requests) => {
                    for req in requests {
                        crate::view::tracer::worker::spawn_modal_chunk(
                            client.clone(),
                            tx.clone(),
                            req.event_id,
                            req.cluster_node_id,
                            req.side,
                            req.offset,
                            req.len,
                        );
                    }
                }
                PendingIntent::DecodeTabular {
                    event_id,
                    side,
                    bytes,
                } => spawn_content_job(
                    tx.clone(),
                    move || TracerPayload::ContentDecoded {
                        event_id,
                        side,
                        render: crate::client::tracer::classify_content(bytes),
                    },
                    TracerPayload::ContentDecoded {
                        event_id,
                        side,
                        render: ContentRender::Hex {
                            first_4k: "The content could not be decoded, see the log.".into(),
                        },
                    },
                ),
                PendingIntent::PrettyPrintJson {
                    event_id,
                    side,
                    bytes,
                } => spawn_content_job(
                    tx.clone(),
                    move || TracerPayload::JsonPrettyPrinted {
                        event_id,
                        side,
                        pretty: crate::client::tracer::pretty_print_json(&bytes),
                    },
                    TracerPayload::JsonPrettyPrinted {
                        event_id,
                        side,
                        pretty: None,
                    },
                ),
                PendingIntent::SpawnVersionControlModalFetch { pg_id } => {
                    let h = crate::view::browser::worker::spawn_version_control_modal_fetch(
                        client.clone(),
                        tx.clone(),
                        pg_id,
                    );
                    state.browser.version_modal_handle =
                        Some(crate::app::worker::AbortOnDrop::new(h));
                }
                PendingIntent::SpawnParameterContextModalFetch {
                    pg_id,
                    bound_context_id,
                } => {
                    let h = crate::view::browser::worker::spawn_parameter_context_modal_fetch(
                        client.clone(),
                        tx.clone(),
                        pg_id,
                        bound_context_id,
                    );
                    state.browser.parameter_modal_handle =
                        Some(crate::app::worker::AbortOnDrop::new(h));
                }
                PendingIntent::SpawnActionHistoryModalFetch {
                    source_id,
                    fetch_signal,
                } => {
                    let h = crate::view::browser::worker::spawn_action_history_modal_fetch(
                        client.clone(),
                        tx.clone(),
                        source_id,
                        fetch_signal,
                    );
                    state.browser.action_history_modal_handle =
                        Some(crate::app::worker::AbortOnDrop::new(h));
                }
                PendingIntent::SpawnAccessModalFetch {
                    component_id,
                    component_kind,
                } => {
                    let h = crate::view::browser::worker::spawn_access_modal_fetch(
                        client.clone(),
                        tx.clone(),
                        component_kind,
                        component_id,
                        state.cluster.access_audit,
                    );
                    state.browser.access_modal_handle =
                        Some(crate::app::worker::AbortOnDrop::new(h));
                }
                PendingIntent::SpawnIdentityModalFetch {
                    identity_id,
                    identity_kind,
                } => {
                    let h = crate::view::browser::worker::spawn_identity_modal_fetch(
                        client.clone(),
                        tx.clone(),
                        identity_kind,
                        identity_id,
                    );
                    state.browser.identity_modal_handle =
                        Some(crate::app::worker::AbortOnDrop::new(h));
                }
                PendingIntent::SpawnQueueListingRefresh { queue_id } => {
                    start_queue_listing(&mut state, &client, tx, &config, queue_id);
                }
                PendingIntent::SpawnFlowfilePeekFetch {
                    queue_id,
                    uuid,
                    cluster_node_id,
                } => {
                    let handle = crate::view::browser::worker::spawn_flowfile_peek_fetch(
                        client.clone(),
                        tx.clone(),
                        queue_id.clone(),
                        uuid.clone(),
                        cluster_node_id,
                    );
                    if let Some(listing) = state.browser.queue_listing.as_mut()
                        && listing.queue_id == queue_id
                        && let Some(peek) = listing.peek.as_mut()
                        && peek.uuid == uuid
                    {
                        peek.fetch_handle = Some(handle);
                    }
                }
                // These two outcomes must arrive even when a context switch
                // replaces the context channel in the meantime.
                PendingIntent::SwitchContext(name) => {
                    let dispatcher = dispatcher.clone();
                    let ui_tx = ui_tx.clone();
                    tokio::spawn(async move {
                        let outcome = dispatcher.dispatch(Intent::SwitchContext(name)).await;
                        let _ = ui_tx.send(AppEvent::ContextSwitchFinished(outcome)).await;
                    });
                }
                PendingIntent::Quit => dispatch(&dispatcher, &ui_tx, Intent::Quit),
                PendingIntent::Goto(link) => dispatch(&dispatcher, tx, Intent::Goto(link)),
                PendingIntent::Dispatch(intent) => dispatch(&dispatcher, tx, intent),
                PendingIntent::RunProvenanceQuery { query } => {
                    dispatch(&dispatcher, tx, Intent::RunProvenanceQuery { query });
                }
                // The reducers return these in the follow-up fields.
                PendingIntent::SpawnSparklineFetchLoop { .. }
                | PendingIntent::SpawnQueueListingFetch { .. }
                | PendingIntent::ComputeDiffCache { .. } => {
                    tracing::warn!("follow-up returned as an intent, ignored");
                }
            }
        }

        if state.should_quit {
            break;
        }

        if result.redraw {
            terminal
                .draw(|f| ui::render(f, &mut state))
                .map_err(|source| NifiLensError::TerminalInit { source })?;
        }

        if state.pending_worker_restart {
            workers.invalidate();
            state.pending_worker_restart = false;
            // Results of the previous context can no longer arrive.
            context = ContextChannel::open();
            dispatcher = new_dispatcher(&context.tx);
            state
                .cluster
                .spawn_fetchers(client.clone(), context.tx.clone());
        }
        let tx = &context.tx;
        if state.pending_events_watch_restart {
            workers.restart_events_watch(&client, tx, &mut state.events, &config);
            state.pending_events_watch_restart = false;
        }
        // Drop the content viewer modal when leaving the Tracer tab so
        // stale in-flight chunks don't update a modal that is no longer
        // visible, and so re-entry always starts from a clean state.
        if workers.active_view() == Some(ViewId::Tracer) && state.current_tab != ViewId::Tracer {
            state.tracer.content_modal = None;
        }
        workers.ensure(
            state.current_tab,
            &client,
            tx,
            &mut state.browser,
            &mut state.events,
            &mut state.cluster,
            &config,
        );

        // A cross-link into Browser asks for the detail before the worker
        // exists. Ask again now that `ensure` has started it.
        if state.browser.pending_detail_unsent && state.browser.detail_tx.is_some() {
            state.browser.emit_detail_request_for_current_selection();
        }

        // Both calls return nothing while the selection is unchanged.
        if state.current_tab == ViewId::Browser {
            if let Some(PendingIntent::SpawnSparklineFetchLoop { kind, id, cadence }) =
                state.refresh_sparkline_for_selection()
            {
                start_sparkline(&mut state, &client, tx, kind, id, cadence);
            }
            if let Some(PendingIntent::SpawnQueueListingFetch { queue_id, .. }) =
                state.refresh_queue_listing_for_selection()
            {
                start_queue_listing(&mut state, &client, tx, &config, queue_id);
            }
        }
    }

    workers.shutdown();
    Ok(())
}

/// The channel for everything that belongs to one NiFi context: fetchers,
/// workers and dispatched intents. A context switch opens a new one. Dropping
/// the old receiver discards what is queued and makes later sends of the old
/// tasks fail, so old data cannot reach the new context's state.
struct ContextChannel {
    tx: mpsc::Sender<AppEvent>,
    rx: mpsc::Receiver<AppEvent>,
}

impl ContextChannel {
    fn open() -> Self {
        let (tx, rx) = mpsc::channel(APP_EVENT_CHANNEL_CAPACITY);
        spawn_channel_saturation_watchdog(
            tx.clone(),
            APP_EVENT_CHANNEL_LOW_WATER,
            APP_EVENT_CHANNEL_CAPACITY,
        );
        Self { tx, rx }
    }
}

/// Run `intent` in the background and send its outcome to `tx`.
fn dispatch(dispatcher: &Arc<IntentDispatcher>, tx: &mpsc::Sender<AppEvent>, intent: Intent) {
    let dispatcher = dispatcher.clone();
    let tx = tx.clone();
    tokio::spawn(async move {
        let outcome = dispatcher.dispatch(intent).await;
        let _ = tx.send(AppEvent::IntentOutcome(outcome)).await;
    });
}

fn start_sparkline(
    state: &mut AppState,
    client: &Arc<RwLock<NifiClient>>,
    tx: &mpsc::Sender<AppEvent>,
    kind: crate::client::history::ComponentKind,
    id: String,
    cadence: std::time::Duration,
) {
    let handle = crate::view::browser::worker::spawn_sparkline_fetch_loop(
        client.clone(),
        tx.clone(),
        kind,
        id,
        cadence,
    );
    state.browser.sparkline_handle = Some(crate::app::worker::AbortOnDrop::new(handle));
}

/// Start listing `queue_id`. If another queue is selected by now, the handle
/// is dropped here, which cancels the listing.
fn start_queue_listing(
    state: &mut AppState,
    client: &Arc<RwLock<NifiClient>>,
    tx: &mpsc::Sender<AppEvent>,
    config: &Config,
    queue_id: String,
) {
    let handle = crate::view::browser::worker::spawn_queue_listing_fetch(
        client.clone(),
        tx.clone(),
        queue_id.clone(),
        config.browser.queue_listing_timeout,
    );
    if let Some(listing) = state.browser.queue_listing.as_mut()
        && listing.queue_id == queue_id
    {
        listing.handle = Some(handle);
    }
}

/// Run CPU-heavy content work on a blocking thread and send the result.
/// `on_panic` is sent instead if the job panics, so the viewer does not wait
/// forever.
fn spawn_content_job(
    tx: mpsc::Sender<AppEvent>,
    job: impl FnOnce() -> TracerPayload + Send + 'static,
    on_panic: TracerPayload,
) {
    tokio::task::spawn_blocking(move || {
        let payload =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).unwrap_or(on_panic);
        let _ = tx.blocking_send(AppEvent::Data(ViewPayload::Tracer(payload)));
    });
}

/// Shown in the Diff tab when computing the diff panicked.
fn failed_diff() -> DiffRender {
    DiffRender {
        lines: vec![DiffLine {
            tag: similar::ChangeTag::Equal,
            text: "The diff could not be computed, see the log.".into(),
            input_line: None,
            output_line: None,
            inline_diff: None,
        }],
        ..DiffRender::default()
    }
}

/// Store a fetch result and refresh the views that show it. Returns whether
/// the visible tab changed.
fn apply_cluster_update(state: &mut AppState, update: ClusterUpdate) -> bool {
    let endpoint = state.cluster.apply_update(update);
    // Some fetchers take their work list from another endpoint's result.
    match endpoint {
        ClusterEndpoint::RootPgStatus => state.cluster.publish_pg_ids(),
        ClusterEndpoint::ClusterNodes | ClusterEndpoint::SystemDiagnostics => {
            state.cluster.publish_node_addresses();
        }
        _ => {}
    }
    refresh_views(state, endpoint)
}

/// Re-derive the view state that depends on `endpoint`. Returns whether the
/// visible tab changed.
fn refresh_views(state: &mut AppState, endpoint: ClusterEndpoint) -> bool {
    use crate::view::{browser, bulletins, overview};

    let active = state.current_tab;
    match endpoint {
        ClusterEndpoint::RootPgStatus | ClusterEndpoint::ControllerServices => {
            overview::state::redraw_components(state);
            rebuild_browser_tree(state);
            matches!(active, ViewId::Overview | ViewId::Browser)
        }
        ClusterEndpoint::ConnectionsByPg => {
            rebuild_browser_tree(state);
            active == ViewId::Browser
        }
        ClusterEndpoint::ReportingTasks => {
            overview::state::redraw_components(state);
            active == ViewId::Overview
        }
        ClusterEndpoint::ControllerStatus => {
            overview::state::redraw_controller_status(state);
            // The process-groups row shows the version-control counts.
            overview::state::redraw_components(state);
            active == ViewId::Overview
        }
        ClusterEndpoint::SystemDiagnostics => {
            overview::state::redraw_sysdiag(state);
            active == ViewId::Overview
        }
        ClusterEndpoint::ClusterNodes | ClusterEndpoint::TlsCerts => {
            overview::state::redraw_cluster_nodes(state);
            active == ViewId::Overview
        }
        ClusterEndpoint::About => active == ViewId::Overview,
        ClusterEndpoint::Bulletins => {
            overview::state::redraw_bulletin_projections(state);
            bulletins::state::redraw_bulletins(state);
            matches!(active, ViewId::Overview | ViewId::Bulletins)
        }
        ClusterEndpoint::VersionControl => {
            // Only restamps the existing nodes, no tree rebuild.
            let snapshot = state.cluster.snapshot.clone();
            browser::state::redraw_version_control(state, &snapshot);
            active == ViewId::Browser
        }
        ClusterEndpoint::ParameterContextBindings => {
            let bindings = state
                .cluster
                .snapshot
                .parameter_context_bindings
                .latest()
                .cloned();
            if let Some(bindings) = bindings {
                state.browser.apply_parameter_context_bindings(&bindings);
            }
            active == ViewId::Browser
        }
    }
}

/// Rebuild the Browser tree, but only while Browser is visible: this copies
/// the snapshot, which is megabytes on a large cluster. Entering the tab
/// forces a fetch, so the tree is rebuilt then.
fn rebuild_browser_tree(state: &mut AppState) {
    if state.current_tab == ViewId::Browser {
        let snapshot = state.cluster.snapshot.clone();
        crate::view::browser::state::rebuild_arena_from_cluster(state, &snapshot);
    }
}

fn build_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>, NifiLensError> {
    let backend = CrosstermBackend::new(std::io::stdout());
    Terminal::new(backend).map_err(|source| NifiLensError::TerminalInit { source })
}

/// How often a failing terminal read is retried before the app quits.
const MAX_INPUT_ERRORS: u32 = 10;

/// Read terminal input on its own OS thread. `poll` blocks and never yields,
/// so on a tokio worker it would hold up runtime shutdown.
fn spawn_input_task(tx: mpsc::Sender<AppEvent>) {
    let wait = std::time::Duration::from_millis(100);
    std::thread::spawn(move || {
        forward_input(&tx, wait, || {
            if crossterm::event::poll(wait)? {
                crossterm::event::read().map(Some)
            } else {
                Ok(None)
            }
        });
    });
}

/// Send what `next` returns to `tx` until the channel closes. A lasting read
/// error means that the terminal is gone, so the app is asked to quit.
fn forward_input(
    tx: &mpsc::Sender<AppEvent>,
    retry_after: std::time::Duration,
    mut next: impl FnMut() -> std::io::Result<Option<crossterm::event::Event>>,
) {
    let mut errors = 0;
    loop {
        match next() {
            Ok(event) => {
                errors = 0;
                if let Some(event) = event
                    && tx.blocking_send(AppEvent::Input(event)).is_err()
                {
                    return;
                }
            }
            Err(err) => {
                errors += 1;
                if errors >= MAX_INPUT_ERRORS {
                    tracing::error!(error = %err, "cannot read terminal input, quitting");
                    let _ = tx.blocking_send(AppEvent::Quit);
                    return;
                }
                std::thread::sleep(retry_after);
            }
        }
    }
}

fn spawn_tick_task(tx: mpsc::Sender<AppEvent>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            interval.tick().await;
            if tx.send(AppEvent::Tick).await.is_err() {
                return;
            }
        }
    });
}

/// Warn once per second while fewer than `low_water` slots of the channel are
/// free. Ends when the receiver is dropped.
fn spawn_channel_saturation_watchdog(tx: mpsc::Sender<AppEvent>, low_water: usize, total: usize) {
    tokio::spawn(async move {
        let mut sleep = tokio::time::interval(std::time::Duration::from_secs(1));
        sleep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            sleep.tick().await;
            if tx.is_closed() {
                return;
            }
            // `capacity` is the number of free slots.
            let remaining = tx.capacity();
            if remaining < low_water {
                let in_flight = total.saturating_sub(remaining);
                tracing::warn!(
                    in_flight,
                    capacity = total,
                    "AppEvent channel near saturation, slow render or producer surge"
                );
            }
        }
    });
}

struct TerminalGuard {
    stderr_toggle: StderrToggle,
}

impl TerminalGuard {
    fn enter(stderr_toggle: StderrToggle) -> Result<Self, NifiLensError> {
        enable_raw_mode().map_err(|source| NifiLensError::TerminalInit { source })?;
        // Dropped on the error below, which leaves raw mode again.
        let guard = Self { stderr_toggle };
        execute!(std::io::stdout(), EnterAlternateScreen)
            .map_err(|source| NifiLensError::TerminalInit { source })?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(std::io::stdout(), LeaveAlternateScreen);
        self.stderr_toggle.restore();
    }
}

/// Leave the TUI when the calling (UI) thread panics, so that the message is
/// readable. A panic on another thread ends only that task: the TUI stays up,
/// so the panic goes to the log.
fn install_panic_hook(stderr_toggle: StderrToggle) {
    let ui_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() != ui_thread {
            tracing::error!(panic = %info, "background task panicked");
            return;
        }
        let _ = disable_raw_mode();
        let _ = execute!(std::io::stdout(), LeaveAlternateScreen);
        stderr_toggle.restore();
        previous(info);
    }));
}

#[cfg(test)]
mod channel_saturation_tests {
    use super::*;
    use tokio::sync::mpsc;
    use tracing_test::traced_test;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[traced_test]
    async fn warns_when_capacity_below_low_water() {
        let (tx, _rx) = mpsc::channel::<AppEvent>(20);
        // Fill 15 of 20 slots → only 5 remaining → below low_water of 16.
        for _ in 0..15 {
            tx.send(AppEvent::Tick).await.expect("channel open");
        }
        spawn_channel_saturation_watchdog(tx.clone(), 16, 20);

        // Advance virtual time past the first 1s tick.
        tokio::time::advance(std::time::Duration::from_millis(1100)).await;
        tokio::task::yield_now().await;

        logs_assert(|lines: &[&str]| {
            let any_warn = lines.iter().any(|l| l.contains("near saturation"));
            if any_warn {
                Ok(())
            } else {
                Err("expected near-saturation warn".into())
            }
        });
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    #[traced_test]
    async fn no_warn_when_capacity_healthy() {
        let (tx, _rx) = mpsc::channel::<AppEvent>(20);
        // Empty channel → 20 remaining → above low_water of 16.
        spawn_channel_saturation_watchdog(tx.clone(), 16, 20);

        tokio::time::advance(std::time::Duration::from_millis(1100)).await;
        tokio::task::yield_now().await;

        logs_assert(|lines: &[&str]| {
            let any_warn = lines.iter().any(|l| l.contains("near saturation"));
            if !any_warn {
                Ok(())
            } else {
                Err("unexpected near-saturation warn".into())
            }
        });
    }
}

#[cfg(test)]
mod run_loop_tests {
    use super::*;
    use crate::test_support::fresh_state;
    use std::time::Duration;

    fn json_done(event_id: i64) -> TracerPayload {
        TracerPayload::JsonPrettyPrinted {
            event_id,
            side: crate::client::ContentSide::Input,
            pretty: None,
        }
    }

    fn json_event_id(event: Option<AppEvent>) -> Option<i64> {
        match event {
            Some(AppEvent::Data(ViewPayload::Tracer(TracerPayload::JsonPrettyPrinted {
                event_id,
                ..
            }))) => Some(event_id),
            _ => None,
        }
    }

    #[tokio::test]
    async fn a_panicking_content_job_still_reports() {
        let (tx, mut rx) = mpsc::channel(4);
        spawn_content_job(tx, || panic!("decoder bug"), json_done(7));
        assert_eq!(json_event_id(rx.recv().await), Some(7));
    }

    #[tokio::test]
    async fn a_content_result_waits_for_a_full_channel() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(AppEvent::Tick).await.unwrap();
        spawn_content_job(tx, || json_done(1), json_done(2));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(matches!(rx.recv().await, Some(AppEvent::Tick)));
        assert_eq!(json_event_id(rx.recv().await), Some(1));
    }

    #[tokio::test]
    async fn a_new_context_channel_cuts_off_the_old_context() {
        let mut context = ContextChannel::open();
        let old = context.tx.clone();
        old.send(AppEvent::Tick).await.unwrap();

        context = ContextChannel::open();

        assert!(old.send(AppEvent::Tick).await.is_err());
        assert!(context.rx.try_recv().is_err(), "queued event is dropped");
        context.tx.send(AppEvent::Tick).await.unwrap();
        assert!(context.rx.recv().await.is_some());
    }

    #[test]
    fn a_cluster_update_reaches_the_views_directly() {
        let mut state = fresh_state();
        let update = |id| ClusterUpdate::BulletinsDelta {
            result: Ok(vec![crate::client::BulletinSnapshot {
                id,
                level: "ERROR".into(),
                message: "boom".into(),
                source_id: "s".into(),
                source_name: "S".into(),
                source_type: "PROCESSOR".into(),
                group_id: "g".into(),
                timestamp_iso: "2026-04-11T10:14:22Z".into(),
                timestamp_human: String::new(),
            }]),
            meta: crate::cluster::snapshot::FetchMeta {
                fetched_at: std::time::Instant::now(),
                fetch_duration: Duration::from_millis(1),
                next_interval: Duration::from_secs(5),
            },
        };
        state.current_tab = ViewId::Bulletins;
        assert!(apply_cluster_update(&mut state, update(1)));
        assert_eq!(state.bulletins.ring.len(), 1);

        state.current_tab = ViewId::Tracer;
        assert!(!apply_cluster_update(&mut state, update(2)));
        assert_eq!(state.bulletins.ring.len(), 2);
    }

    #[test]
    fn a_lost_terminal_quits_the_app() {
        let (tx, mut rx) = mpsc::channel(4);
        forward_input(&tx, Duration::ZERO, || {
            Err(std::io::Error::other("no terminal"))
        });
        assert!(matches!(rx.try_recv(), Ok(AppEvent::Quit)));
    }
}
