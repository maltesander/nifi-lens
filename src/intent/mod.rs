//! Intent pipeline: enum + dispatcher.

use std::sync::Arc;

use tokio::sync::{RwLock, mpsc};

use crate::app::state::ViewId;
use crate::client::NifiClient;
use crate::config::Config;
use crate::error::NifiLensError;
use crate::event::{AppEvent, IntentOutcome};

#[derive(Debug, Clone)]
pub enum Intent {
    SwitchContext(String),
    Quit,

    TraceFlowfile(String),
    FetchEventContent {
        event_id: i64,
        cluster_node_id: Option<String>,
        side: ContentSide,
    },
    Goto(CrossLink),

    // Tracer intents.
    LoadEventDetail {
        event_id: i64,
        cluster_node_id: Option<String>,
    },
    RefreshLineage {
        uuid: String,
    },

    // Events intent.
    RunProvenanceQuery {
        query: crate::client::ProvenanceQuery,
    },

    // Write intents. The dispatcher always refuses them.
    StartProcessor(String),
    StopProcessor(String),
    EnableControllerService(String),
    DisableControllerService(String),
    EmptyQueue(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentSide {
    Input,
    Output,
}

#[derive(Debug, Clone)]
pub enum CrossLink {
    /// Open Browser on a component, for example from Bulletins with `Enter`.
    OpenInBrowser {
        component_id: String,
        group_id: String,
    },
    /// Open Events with a query for a component's last 15 minutes.
    GotoEvents { component_id: String },
    /// Open Tracer and trace the lineage of a flowfile.
    TraceByUuid { uuid: String },
    /// From Browser `p` on a PG row, or from a `#{name}` cross-link
    /// annotation: open the parameter-context modal scoped to the given
    /// PG, optionally pre-selecting a parameter name.
    OpenParameterContextModal {
        pg_id: String,
        preselect: Option<String>,
    },
    /// From Browser or Tracer `w`: open Events in watch mode for a component.
    OpenWatch { component_id: String },
    /// From Overview reporting-tasks modal: switch to Bulletins tab and
    /// pre-filter by the reporting task's source id.
    OpenBulletins { source_id: String },
}

impl Intent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::SwitchContext(_) => "SwitchContext",
            Self::Quit => "Quit",
            Self::TraceFlowfile(_) => "TraceFlowfile",
            Self::FetchEventContent { .. } => "FetchEventContent",
            Self::Goto(CrossLink::OpenInBrowser { .. }) => "goto Browser",
            Self::Goto(CrossLink::GotoEvents { .. }) => "goto Events",
            Self::Goto(CrossLink::TraceByUuid { .. }) => "trace by uuid",
            Self::Goto(CrossLink::OpenParameterContextModal { .. }) => "open parameter context",
            Self::Goto(CrossLink::OpenWatch { .. }) => "open watch",
            Self::Goto(CrossLink::OpenBulletins { .. }) => "goto Bulletins",
            Self::LoadEventDetail { .. } => "LoadEventDetail",
            Self::RefreshLineage { .. } => "RefreshLineage",
            Self::RunProvenanceQuery { .. } => "run provenance query",
            Self::StartProcessor(_) => "StartProcessor",
            Self::StopProcessor(_) => "StopProcessor",
            Self::EnableControllerService(_) => "EnableControllerService",
            Self::DisableControllerService(_) => "DisableControllerService",
            Self::EmptyQueue(_) => "EmptyQueue",
        }
    }

    pub fn is_write(&self) -> bool {
        matches!(
            self,
            Self::StartProcessor(_)
                | Self::StopProcessor(_)
                | Self::EnableControllerService(_)
                | Self::DisableControllerService(_)
                | Self::EmptyQueue(_)
        )
    }
}

pub struct IntentDispatcher {
    pub client: Arc<RwLock<NifiClient>>,
    pub config: Arc<Config>,
    pub tx: mpsc::Sender<AppEvent>,
}

impl IntentDispatcher {
    /// Intent arms that don't touch the client. Factored out so tests
    /// can exercise them without building a dispatcher (which would
    /// otherwise require a live NifiClient). Returns `None` for any
    /// intent that needs the client.
    fn handle_pure(intent: &Intent) -> Option<Result<IntentOutcome, NifiLensError>> {
        if intent.is_write() {
            return Some(Err(NifiLensError::WriteIntentRefused {
                intent_name: intent.name(),
            }));
        }
        match intent {
            Intent::Quit => Some(Ok(IntentOutcome::Quitting)),
            Intent::Goto(CrossLink::OpenInBrowser { component_id, .. }) => {
                Some(Ok(IntentOutcome::OpenInBrowserTarget {
                    component_id: component_id.clone(),
                }))
            }
            Intent::Goto(CrossLink::GotoEvents { component_id }) => {
                Some(Ok(IntentOutcome::EventsLandingOn {
                    component_id: component_id.clone(),
                }))
            }
            // TraceByUuid spawns the lineage worker; not pure.
            Intent::Goto(CrossLink::TraceByUuid { .. }) => None,
            Intent::Goto(CrossLink::OpenParameterContextModal { pg_id, preselect }) => {
                Some(Ok(IntentOutcome::OpenParameterContextModalTarget {
                    pg_id: pg_id.clone(),
                    preselect: preselect.clone(),
                }))
            }
            // `WorkerRegistry::ensure` starts the watch worker after the tab
            // change.
            Intent::Goto(CrossLink::OpenWatch { component_id }) => {
                Some(Ok(IntentOutcome::EventsWatchLandingOn {
                    component_id: component_id.clone(),
                }))
            }
            Intent::Goto(CrossLink::OpenBulletins { source_id }) => {
                Some(Ok(IntentOutcome::BulletinsLandingOn {
                    source_id: source_id.clone(),
                }))
            }
            _ => None,
        }
    }

    pub async fn dispatch(&self, intent: Intent) -> Result<IntentOutcome, NifiLensError> {
        tracing::debug!(intent = intent.name(), "dispatching");

        if let Some(outcome) = Self::handle_pure(&intent) {
            return outcome;
        }

        match intent {
            Intent::SwitchContext(name) => self.switch_context(name).await,

            // --- Tracer intents ---
            Intent::Goto(CrossLink::TraceByUuid { uuid }) => {
                let handle = crate::view::tracer::worker::spawn_lineage(
                    self.client.clone(),
                    self.tx.clone(),
                    uuid.clone(),
                );
                Ok(IntentOutcome::TracerLineageStarted {
                    uuid,
                    abort: handle.abort_handle(),
                })
            }
            Intent::TraceFlowfile(uuid) => {
                let handle = crate::view::tracer::worker::spawn_lineage(
                    self.client.clone(),
                    self.tx.clone(),
                    uuid.clone(),
                );
                Ok(IntentOutcome::TracerLineageStarted {
                    uuid,
                    abort: handle.abort_handle(),
                })
            }
            Intent::RefreshLineage { uuid } => {
                let handle = crate::view::tracer::worker::spawn_lineage(
                    self.client.clone(),
                    self.tx.clone(),
                    uuid.clone(),
                );
                Ok(IntentOutcome::TracerLineageStarted {
                    uuid,
                    abort: handle.abort_handle(),
                })
            }
            Intent::LoadEventDetail {
                event_id,
                cluster_node_id,
            } => {
                crate::view::tracer::worker::spawn_event_detail(
                    self.client.clone(),
                    self.tx.clone(),
                    event_id,
                    cluster_node_id,
                );
                Ok(IntentOutcome::ViewRefreshed {
                    view: ViewId::Tracer,
                })
            }
            Intent::FetchEventContent {
                event_id,
                cluster_node_id,
                side,
            } => {
                let client_side = match side {
                    ContentSide::Input => crate::client::ContentSide::Input,
                    ContentSide::Output => crate::client::ContentSide::Output,
                };
                crate::view::tracer::worker::spawn_content(
                    self.client.clone(),
                    self.tx.clone(),
                    event_id,
                    cluster_node_id,
                    client_side,
                );
                Ok(IntentOutcome::ViewRefreshed {
                    view: ViewId::Tracer,
                })
            }
            Intent::RunProvenanceQuery { query } => {
                let _handle = crate::view::events::worker::spawn_query(
                    self.client.clone(),
                    self.tx.clone(),
                    query,
                );
                // Fire-and-forget; the worker emits its own payloads.
                Ok(IntentOutcome::ViewRefreshed {
                    view: ViewId::Events,
                })
            }

            other => Ok(IntentOutcome::NotImplemented {
                intent_name: other.name(),
            }),
        }
    }

    async fn switch_context(&self, name: String) -> Result<IntentOutcome, NifiLensError> {
        // Resolve the target context from our Arc<Config>. Env-var credentials
        // are resolved here, same as loader::load does on startup.
        let context = self
            .config
            .contexts
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| NifiLensError::UnknownContext {
                name: name.clone(),
                available: self
                    .config
                    .contexts
                    .iter()
                    .map(|c| c.name.clone())
                    .collect(),
            })?;

        let resolved = crate::config::loader::resolve_context(context)?;

        let new_context_name = resolved.name.clone();
        let new_base_url = resolved.url.clone();
        let new_client = NifiClient::connect(&resolved).await?;
        let new_version = new_client.detected_version().clone();
        *self.client.write().await = new_client;
        Ok(IntentOutcome::ContextSwitched {
            new_context_name,
            new_version,
            new_base_url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::event::IntentOutcome;

    #[test]
    fn cross_link_open_in_browser_returns_target_outcome() {
        let outcome = IntentDispatcher::handle_pure(&Intent::Goto(CrossLink::OpenInBrowser {
            component_id: "proc-1".into(),
            group_id: crate::client::ROOT_GROUP_ID.into(),
        }))
        .expect("JumpTo must be handled by handle_pure")
        .expect("JumpTo returns Ok(...)");
        match outcome {
            IntentOutcome::OpenInBrowserTarget { component_id } => {
                assert_eq!(component_id, "proc-1");
            }
            other => panic!("expected OpenInBrowserTarget, got {other:?}"),
        }
    }

    #[test]
    fn name_for_each_variant() {
        assert_eq!(Intent::Quit.name(), "Quit");
        assert_eq!(Intent::StartProcessor("x".into()).name(), "StartProcessor");
        assert_eq!(Intent::SwitchContext("dev".into()).name(), "SwitchContext");
        assert_eq!(Intent::TraceFlowfile("uuid".into()).name(), "TraceFlowfile");
        assert_eq!(
            Intent::FetchEventContent {
                event_id: 1,
                cluster_node_id: None,
                side: ContentSide::Input
            }
            .name(),
            "FetchEventContent"
        );
        assert_eq!(
            Intent::Goto(CrossLink::OpenInBrowser {
                component_id: "x".into(),
                group_id: crate::client::ROOT_GROUP_ID.into(),
            })
            .name(),
            "goto Browser"
        );
        assert_eq!(
            Intent::LoadEventDetail {
                event_id: 1,
                cluster_node_id: None
            }
            .name(),
            "LoadEventDetail"
        );
        assert_eq!(
            Intent::RefreshLineage { uuid: "u".into() }.name(),
            "RefreshLineage"
        );
        assert_eq!(Intent::StopProcessor("x".into()).name(), "StopProcessor");
        assert_eq!(
            Intent::EnableControllerService("x".into()).name(),
            "EnableControllerService"
        );
        assert_eq!(
            Intent::DisableControllerService("x".into()).name(),
            "DisableControllerService"
        );
        assert_eq!(Intent::EmptyQueue("x".into()).name(), "EmptyQueue");
    }

    #[test]
    fn handle_pure_returns_events_landing_on_for_goto_events() {
        let outcome = IntentDispatcher::handle_pure(&Intent::Goto(CrossLink::GotoEvents {
            component_id: "proc-42".into(),
        }))
        .expect("arm is pure")
        .expect("no error");
        match outcome {
            IntentOutcome::EventsLandingOn { component_id } => {
                assert_eq!(component_id, "proc-42");
            }
            other => panic!("expected EventsLandingOn, got {other:?}"),
        }
    }

    #[test]
    fn handle_pure_returns_none_for_trace_by_uuid() {
        // TraceByUuid requires the worker to spawn, so it's not pure.
        let outcome = IntentDispatcher::handle_pure(&Intent::Goto(CrossLink::TraceByUuid {
            uuid: "abc-123".into(),
        }));
        assert!(outcome.is_none(), "TraceByUuid is not pure; must dispatch");
    }

    #[test]
    fn open_watch_is_observe_only_not_write() {
        let intent = Intent::Goto(CrossLink::OpenWatch {
            component_id: "proc-watch-1".into(),
        });
        assert!(!intent.is_write());
        assert!(matches!(
            IntentDispatcher::handle_pure(&intent),
            Some(Ok(IntentOutcome::EventsWatchLandingOn { component_id }))
                if component_id == "proc-watch-1"
        ));
    }

    #[test]
    fn open_watch_name_label() {
        assert_eq!(
            Intent::Goto(CrossLink::OpenWatch {
                component_id: "x".into(),
            })
            .name(),
            "open watch"
        );
    }

    #[test]
    fn open_bulletins_cross_link_returns_bulletins_landing_on() {
        let outcome = IntentDispatcher::handle_pure(&Intent::Goto(CrossLink::OpenBulletins {
            source_id: "rt-abc-123".into(),
        }))
        .expect("OpenBulletins must be handled by handle_pure")
        .expect("OpenBulletins returns Ok(...)");
        match outcome {
            IntentOutcome::BulletinsLandingOn { source_id } => {
                assert_eq!(source_id, "rt-abc-123");
            }
            other => panic!("expected BulletinsLandingOn, got {other:?}"),
        }
    }

    #[test]
    fn open_bulletins_is_not_a_write_intent() {
        let intent = Intent::Goto(CrossLink::OpenBulletins {
            source_id: "rt-abc-123".into(),
        });
        assert!(
            !intent.is_write(),
            "OpenBulletins must not be a write intent"
        );
    }

    #[test]
    fn open_bulletins_name_label() {
        assert_eq!(
            Intent::Goto(CrossLink::OpenBulletins {
                source_id: "x".into(),
            })
            .name(),
            "goto Bulletins"
        );
    }

    #[test]
    fn is_write_detects_write_variants() {
        assert!(Intent::StartProcessor("x".into()).is_write());
        assert!(Intent::StopProcessor("x".into()).is_write());
        assert!(Intent::EnableControllerService("x".into()).is_write());
        assert!(Intent::DisableControllerService("x".into()).is_write());
        assert!(Intent::EmptyQueue("x".into()).is_write());
        assert!(!Intent::Quit.is_write());
        assert!(!Intent::SwitchContext("dev".into()).is_write());
        assert!(!Intent::TraceFlowfile("uuid".into()).is_write());
        assert!(
            !Intent::FetchEventContent {
                event_id: 1,
                cluster_node_id: None,
                side: ContentSide::Output
            }
            .is_write()
        );
        assert!(
            !Intent::Goto(CrossLink::OpenInBrowser {
                component_id: "x".into(),
                group_id: crate::client::ROOT_GROUP_ID.into(),
            })
            .is_write()
        );
        assert!(
            !Intent::LoadEventDetail {
                event_id: 1,
                cluster_node_id: None
            }
            .is_write()
        );
        assert!(!Intent::RefreshLineage { uuid: "u".into() }.is_write());
    }

    #[test]
    fn handle_pure_refuses_write_intents() {
        let cases = [
            (Intent::StartProcessor("p1".into()), "StartProcessor"),
            (Intent::StopProcessor("p1".into()), "StopProcessor"),
            (
                Intent::EnableControllerService("cs1".into()),
                "EnableControllerService",
            ),
            (
                Intent::DisableControllerService("cs1".into()),
                "DisableControllerService",
            ),
            (Intent::EmptyQueue("q1".into()), "EmptyQueue"),
        ];
        for (intent, expected_name) in cases {
            let result = IntentDispatcher::handle_pure(&intent)
                .expect("write intent must be handled by handle_pure");
            match result {
                Err(NifiLensError::WriteIntentRefused { intent_name }) => {
                    assert_eq!(intent_name, expected_name, "intent_name mismatch");
                }
                other => panic!("expected WriteIntentRefused for {expected_name}, got {other:?}"),
            }
        }
    }
}
