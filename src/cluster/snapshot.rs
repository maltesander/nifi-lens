//! Cluster-wide snapshot owned by `ClusterStore` and mutated only on the
//! UI task.
//!
//! # Threading model
//!
//! - Fetcher tasks ([`crate::cluster::fetcher_tasks`]) are pure producers:
//!   they run on the multi-thread tokio runtime, fetch from NiFi, and emit
//!   `AppEvent::ClusterUpdate(ClusterUpdate::*)` on the central channel.
//! - The UI loop is the sole mutator: on receiving a `ClusterUpdate` it
//!   calls `ClusterStore::apply_update`, which routes to the matching
//!   `EndpointState::apply` on this snapshot.
//! - Views never mutate the snapshot. The main loop calls their `redraw_*`
//!   reducers, which derive their projections from `state.cluster.snapshot`.
//!
//! Because all mutation is on a single task, no locks or atomics guard
//! these fields. Any new fetcher MUST funnel through `ClusterUpdate`,
//! no shortcut writes from worker tasks.
//!
//! # Stale-data invariant
//!
//! Each `EndpointState<T>` field preserves the last successful value even
//! when the latest fetch failed (via `EndpointState::Failed::last_ok`),
//! so views render with a staleness chip rather than blanking out.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::client::overview::{ClusterNodesSnapshot, SystemDiagSnapshot};
use crate::client::tls_cert::TlsCertsSnapshot;
use crate::client::{
    AboutSnapshot, BulletinSnapshot, ConnectionEndpoints, ControllerServicesSnapshot,
    ControllerStatusSnapshot, ReportingTasksSnapshot, RootPgStatusSnapshot,
};
use crate::cluster::ClusterEndpoint;
use crate::error::NifiLensError;
use nifi_rust_client::types::VersionControlInformationDtoState;

/// Metadata about a single fetch: timing, measured duration, and the
/// adaptive-cadence result that informs the next tick. `next_interval`
/// is filled in by the adaptive-cadence helper.
#[derive(Debug, Clone, Copy)]
pub struct FetchMeta {
    pub fetched_at: Instant,
    pub fetch_duration: Duration,
    pub next_interval: Duration,
}

/// Per-endpoint state. `Loading` is the pre-first-fetch placeholder.
/// `Ready` carries the latest successful value. `Failed` carries the
/// error plus (if present) the last successful value and its meta: the
/// renderer uses `last_ok` to continue drawing stale data with a chip.
#[derive(Debug, Clone, Default)]
pub enum EndpointState<T> {
    #[default]
    Loading,
    Ready {
        data: T,
        meta: FetchMeta,
    },
    Failed {
        error: String,
        meta: FetchMeta,
        last_ok: Option<(T, FetchMeta)>,
    },
}

impl<T: Clone> EndpointState<T> {
    /// Returns the latest data regardless of whether the most recent
    /// fetch succeeded. Returns `None` only when the endpoint has never
    /// returned successfully.
    pub fn latest(&self) -> Option<&T> {
        match self {
            Self::Loading => None,
            Self::Ready { data, .. } => Some(data),
            Self::Failed {
                last_ok: Some((data, _)),
                ..
            } => Some(data),
            Self::Failed { last_ok: None, .. } => None,
        }
    }

    /// Apply a fresh fetch result, preserving `last_ok` on failure.
    pub fn apply(&mut self, result: Result<T, NifiLensError>, meta: FetchMeta) {
        match result {
            Ok(data) => *self = Self::Ready { data, meta },
            Err(err) => {
                let last_ok = match std::mem::replace(self, Self::Loading) {
                    Self::Ready {
                        data,
                        meta: last_meta,
                    } => Some((data, last_meta)),
                    Self::Failed { last_ok, .. } => last_ok,
                    Self::Loading => None,
                };
                *self = Self::Failed {
                    error: err.to_string(),
                    meta,
                    last_ok,
                };
            }
        }
    }
}

/// Rolling append-only ring of bulletins. Unlike the other cluster
/// endpoints (which use `EndpointState<T>`), bulletins merge each
/// successful fetch into a capacity-bounded `VecDeque` so the Overview
/// sparkline and the Bulletins tab can see history beyond the latest
/// batch.
#[derive(Debug, Default, Clone)]
pub struct BulletinRing {
    /// Bulletins in monotonic arrival order (front = oldest).
    pub buf: VecDeque<BulletinSnapshot>,
    /// Upper bound on `buf.len()`. Sourced from
    /// `config.bulletins.ring_size` at store construction.
    pub capacity: usize,
    /// Highest id in the ring so far. `None` until the first non-empty batch.
    pub last_id: Option<i64>,
    seen: HashSet<SeenBulletin>,
    seen_order: VecDeque<SeenBulletin>,
    /// Metadata from the most recent fetch (success or failure).
    /// `None` until the first fetch completes.
    pub meta: Option<FetchMeta>,
    /// Human-readable error string from the most recent *failing*
    /// fetch. Cleared on the next successful fetch.
    pub last_error: Option<String>,
}

impl BulletinRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            capacity,
            last_id: None,
            seen: HashSet::new(),
            seen_order: VecDeque::new(),
            meta: None,
            last_error: None,
        }
    }

    /// Merge the current bulletin board into the ring: append what is new, oldest
    /// first, and trim from the front when over `capacity`.
    ///
    /// Ids from NiFi are per node and start again after a restart. A bulletin
    /// whose id is not above `last_id` gets the next free one, so ids in the ring
    /// always increase and readers can use them as a cursor.
    pub fn merge(&mut self, batch: Vec<BulletinSnapshot>) {
        let mut new: Vec<BulletinSnapshot> = Vec::new();
        for b in batch {
            let key = SeenBulletin {
                id: b.id,
                timestamp: b.timestamp_human.clone(),
                source_id: b.source_id.clone(),
                message: b.message.clone(),
            };
            if self.seen.insert(key.clone()) {
                self.seen_order.push_back(key);
                new.push(b);
            }
        }
        new.sort_by(|a, b| (&a.timestamp_iso, a.id).cmp(&(&b.timestamp_iso, b.id)));
        for mut b in new {
            b.id = self.last_id.map_or(b.id, |last| b.id.max(last + 1));
            self.last_id = Some(b.id);
            self.buf.push_back(b);
        }
        while self.buf.len() > self.capacity {
            self.buf.pop_front();
        }
        // The board can hold bulletins that the ring already dropped.
        while self.seen_order.len() > self.capacity.max(MIN_SEEN_BULLETINS) {
            if let Some(old) = self.seen_order.pop_front() {
                self.seen.remove(&old);
            }
        }
    }
}

/// How many bulletins to remember at least. Twice what one poll returns.
const MIN_SEEN_BULLETINS: usize = 2000;

/// Identifies a bulletin as the server sent it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SeenBulletin {
    id: i64,
    timestamp: String,
    source_id: String,
    message: String,
}

/// Per-PG identity for a versioned process group, sourced from
/// `GET /versions/process-groups/{id}`. PGs not under version control are
/// absent from the map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionControlSummary {
    pub state: VersionControlInformationDtoState,
    pub registry_name: Option<String>,
    pub bucket_name: Option<String>,
    pub branch: Option<String>,
    pub flow_id: Option<String>,
    pub flow_name: Option<String>,
    pub version: Option<String>,
    pub state_explanation: Option<String>,
}

/// Cluster-wide map of versioned-PG identities keyed by PG id.
/// Stored as a single `EndpointState<VersionControlMap>` value: each
/// fetch cycle either succeeds and replaces the whole map, or fails and
/// preserves the previous map via `last_ok`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionControlMap {
    pub by_pg_id: BTreeMap<String, VersionControlSummary>,
}

/// Reference to a parameter context as bound to a process group:
/// id and display name only. The full context (parameters, inheritance
/// chain) is fetched on demand by the parameter-context modal worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterContextRef {
    pub id: String,
    pub name: String,
}

/// Cluster-wide map of PG-id → bound parameter context. PGs without a
/// bound context map to `None`. Stored as a single
/// `EndpointState<ParameterContextBindingsMap>` value: each fetch cycle
/// either succeeds and replaces the whole map, or fails and preserves
/// the previous map via `last_ok`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParameterContextBindingsMap {
    pub by_pg_id: BTreeMap<String, Option<ParameterContextRef>>,
}

/// The cluster snapshot. Holds the raw client-level snapshot types
/// (already normalized by `NifiClient`): views project from these.
///
/// **Mutation is main-task only.** See the module-level doc for the
/// threading model. Cloning the snapshot is fine (it's `Clone`), but
/// callers should prefer borrowing through `state.cluster.snapshot`
/// where possible. The snapshot can grow large on big clusters.
#[derive(Debug, Default, Clone)]
pub struct ClusterSnapshot {
    pub about: EndpointState<AboutSnapshot>,
    pub controller_status: EndpointState<ControllerStatusSnapshot>,
    pub root_pg_status: EndpointState<RootPgStatusSnapshot>,
    pub controller_services: EndpointState<ControllerServicesSnapshot>,
    pub cluster_nodes: EndpointState<ClusterNodesSnapshot>,
    pub tls_certs: EndpointState<TlsCertsSnapshot>,
    pub system_diagnostics: EndpointState<SystemDiagSnapshot>,
    pub connections_by_pg: HashMap<String, EndpointState<ConnectionEndpoints>>,
    pub bulletins: BulletinRing,
    pub version_control: EndpointState<VersionControlMap>,
    pub parameter_context_bindings: EndpointState<ParameterContextBindingsMap>,
    pub reporting_tasks: EndpointState<ReportingTasksSnapshot>,
}

impl ClusterSnapshot {
    /// Construct a fresh snapshot whose `BulletinRing` is sized for the
    /// configured `bulletins.ring_size`. Every other endpoint remains
    /// at its default (`Loading`).
    pub fn with_bulletins_capacity(bulletins_capacity: usize) -> Self {
        Self {
            bulletins: BulletinRing::new(bulletins_capacity),
            ..Self::default()
        }
    }

    /// Returns `(ready, total)` where `total` is the number of
    /// cluster fetchers owned by `ClusterStore` and `ready` counts
    /// those whose first fetch has completed: success or failure both
    /// count, since both produce a signal the user can act on. Used by
    /// the status-bar init chip to surface boot progress on slow
    /// clusters.
    ///
    /// `connections_by_pg` is a fan-out endpoint: it is counted ready
    /// once its map has been populated by the fetcher (any entry
    /// inserted, even `Loading` or `Failed`). On a fresh cluster with
    /// zero PGs the map stays empty until the first fetcher tick
    /// inserts placeholders, so the chip will linger briefly even
    /// when there are no PGs to fetch.
    ///
    /// `bulletins` uses `BulletinRing` rather than `EndpointState`; its
    /// readiness is signalled by `meta.is_some()` (set on the first
    /// fetch, success or fail).
    pub fn ready_count(&self) -> (usize, usize) {
        let simple = [
            !matches!(self.about, EndpointState::Loading),
            !matches!(self.controller_status, EndpointState::Loading),
            !matches!(self.root_pg_status, EndpointState::Loading),
            !matches!(self.controller_services, EndpointState::Loading),
            !matches!(self.cluster_nodes, EndpointState::Loading),
            !matches!(self.tls_certs, EndpointState::Loading),
            !matches!(self.system_diagnostics, EndpointState::Loading),
            !matches!(self.version_control, EndpointState::Loading),
            !matches!(self.parameter_context_bindings, EndpointState::Loading),
            !matches!(self.reporting_tasks, EndpointState::Loading),
        ];
        let mut ready = simple.iter().filter(|r| **r).count();
        if self.bulletins.meta.is_some() {
            ready += 1;
        }
        if !self.connections_by_pg.is_empty() {
            ready += 1;
        }
        (ready, ClusterEndpoint::COUNT)
    }

    /// Returns the `next_interval` from the latest `FetchMeta` for
    /// `endpoint`, or `None` if the endpoint has never been polled.
    /// Used by the F12 debug dump to surface the adaptive-cadence state.
    ///
    /// For the fan-out `ConnectionsByPg` endpoint this returns the
    /// maximum `next_interval` across all per-PG entries: useful as a
    /// worst-case indicator at a glance.
    pub fn next_interval_for(&self, endpoint: ClusterEndpoint) -> Option<Duration> {
        fn meta_of<T>(state: &EndpointState<T>) -> Option<&FetchMeta> {
            match state {
                EndpointState::Ready { meta, .. } | EndpointState::Failed { meta, .. } => {
                    Some(meta)
                }
                EndpointState::Loading => None,
            }
        }
        match endpoint {
            ClusterEndpoint::About => meta_of(&self.about).map(|m| m.next_interval),
            ClusterEndpoint::ControllerStatus => {
                meta_of(&self.controller_status).map(|m| m.next_interval)
            }
            ClusterEndpoint::RootPgStatus => meta_of(&self.root_pg_status).map(|m| m.next_interval),
            ClusterEndpoint::ControllerServices => {
                meta_of(&self.controller_services).map(|m| m.next_interval)
            }
            ClusterEndpoint::SystemDiagnostics => {
                meta_of(&self.system_diagnostics).map(|m| m.next_interval)
            }
            ClusterEndpoint::ConnectionsByPg => self
                .connections_by_pg
                .values()
                .filter_map(meta_of)
                .map(|m| m.next_interval)
                .max(),
            ClusterEndpoint::Bulletins => self.bulletins.meta.map(|m| m.next_interval),
            ClusterEndpoint::ClusterNodes => meta_of(&self.cluster_nodes).map(|m| m.next_interval),
            ClusterEndpoint::TlsCerts => meta_of(&self.tls_certs).map(|m| m.next_interval),
            ClusterEndpoint::VersionControl => {
                meta_of(&self.version_control).map(|m| m.next_interval)
            }
            ClusterEndpoint::ParameterContextBindings => {
                meta_of(&self.parameter_context_bindings).map(|m| m.next_interval)
            }
            ClusterEndpoint::ReportingTasks => {
                meta_of(&self.reporting_tasks).map(|m| m.next_interval)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_meta() -> FetchMeta {
        FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: Duration::from_millis(50),
            next_interval: Duration::from_secs(10),
        }
    }

    #[test]
    fn loading_apply_ok_becomes_ready() {
        let mut state: EndpointState<u32> = EndpointState::Loading;
        state.apply(Ok(42), fake_meta());
        assert!(matches!(state, EndpointState::Ready { data: 42, .. }));
        assert_eq!(state.latest(), Some(&42));
    }

    #[test]
    fn ready_apply_err_preserves_last_ok() {
        let mut state: EndpointState<u32> = EndpointState::Ready {
            data: 42,
            meta: fake_meta(),
        };
        state.apply(Err(NifiLensError::WritesNotImplemented), fake_meta());
        match &state {
            EndpointState::Failed {
                last_ok: Some((data, _)),
                ..
            } => assert_eq!(*data, 42),
            other => panic!("expected Failed with last_ok, got {:?}", other),
        }
        assert_eq!(state.latest(), Some(&42));
    }

    #[test]
    fn failed_apply_ok_clears_last_ok() {
        let mut state: EndpointState<u32> = EndpointState::Failed {
            error: "boom".into(),
            meta: fake_meta(),
            last_ok: Some((1, fake_meta())),
        };
        state.apply(Ok(99), fake_meta());
        assert!(matches!(state, EndpointState::Ready { data: 99, .. }));
        assert_eq!(state.latest(), Some(&99));
    }

    #[test]
    fn next_interval_for_returns_none_on_loading() {
        let snap = ClusterSnapshot::default();
        assert!(
            snap.next_interval_for(ClusterEndpoint::RootPgStatus)
                .is_none()
        );
    }

    #[test]
    fn next_interval_for_returns_meta_interval_on_ready() {
        let mut snap = ClusterSnapshot::default();
        let meta = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: Duration::from_millis(10),
            next_interval: Duration::from_secs(20),
        };
        snap.controller_status
            .apply(Ok(ControllerStatusSnapshot::default()), meta);
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::ControllerStatus),
            Some(Duration::from_secs(20)),
        );
    }

    #[test]
    fn next_interval_for_preserves_meta_on_failed() {
        let mut snap = ClusterSnapshot::default();
        let meta = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: crate::test_support::default_fetch_duration(),
            next_interval: Duration::from_secs(15),
        };
        snap.controller_status
            .apply(Err(NifiLensError::WritesNotImplemented), meta);
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::ControllerStatus),
            Some(Duration::from_secs(15)),
        );
    }

    #[test]
    fn next_interval_for_cluster_nodes() {
        use crate::client::overview::ClusterNodesSnapshot;
        let mut snap = ClusterSnapshot::default();
        let meta = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: crate::test_support::default_fetch_duration(),
            next_interval: Duration::from_secs(5),
        };
        snap.cluster_nodes.apply(
            Ok(ClusterNodesSnapshot {
                rows: vec![],
                fetched_at: Instant::now(),
                fetched_wall: time::OffsetDateTime::now_utc(),
            }),
            meta,
        );
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::ClusterNodes),
            Some(Duration::from_secs(5)),
        );
    }

    #[test]
    fn next_interval_for_tls_certs() {
        use crate::client::tls_cert::TlsCertsSnapshot;
        use std::collections::HashMap;
        let mut snap = ClusterSnapshot::default();
        let meta = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: Duration::from_millis(30),
            next_interval: Duration::from_secs(3600),
        };
        snap.tls_certs.apply(
            Ok(TlsCertsSnapshot {
                certs: HashMap::new(),
                fetched_at: Instant::now(),
                fetched_wall: time::OffsetDateTime::now_utc(),
            }),
            meta,
        );
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::TlsCerts),
            Some(Duration::from_secs(3600)),
        );
    }

    #[test]
    fn next_interval_for_connections_returns_max() {
        let mut snap = ClusterSnapshot::default();
        let meta_a = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: crate::test_support::default_fetch_duration(),
            next_interval: Duration::from_secs(10),
        };
        let meta_b = FetchMeta {
            fetched_at: Instant::now(),
            fetch_duration: crate::test_support::default_fetch_duration(),
            next_interval: Duration::from_secs(30),
        };
        snap.connections_by_pg
            .entry("pg_a".into())
            .or_default()
            .apply(Ok(ConnectionEndpoints::default()), meta_a);
        snap.connections_by_pg
            .entry("pg_b".into())
            .or_default()
            .apply(Ok(ConnectionEndpoints::default()), meta_b);
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::ConnectionsByPg),
            Some(Duration::from_secs(30)),
        );
    }

    #[test]
    fn version_control_map_apply_ok_becomes_ready() {
        use crate::cluster::snapshot::{VersionControlMap, VersionControlSummary};
        use nifi_rust_client::types::VersionControlInformationDtoState;
        let mut state: EndpointState<VersionControlMap> = EndpointState::Loading;
        let mut map = VersionControlMap::default();
        map.by_pg_id.insert(
            "pg-1".to_string(),
            VersionControlSummary {
                state: VersionControlInformationDtoState::Stale,
                registry_name: Some("ops".into()),
                bucket_name: Some("flows".into()),
                branch: None,
                flow_id: Some("flow-x".into()),
                flow_name: Some("ingest".into()),
                version: Some("3".into()),
                state_explanation: None,
            },
        );
        state.apply(Ok(map.clone()), fake_meta());
        assert!(matches!(state, EndpointState::Ready { .. }));
        assert_eq!(state.latest().unwrap().by_pg_id.len(), 1);
    }

    #[test]
    fn next_interval_for_version_control_returns_none_on_loading() {
        let snap = ClusterSnapshot::default();
        assert!(
            snap.next_interval_for(ClusterEndpoint::VersionControl)
                .is_none()
        );
    }

    #[test]
    fn parameter_context_bindings_endpoint_state_starts_loading() {
        let snap = ClusterSnapshot::default();
        assert!(matches!(
            snap.parameter_context_bindings,
            EndpointState::Loading
        ));
        assert_eq!(
            snap.next_interval_for(ClusterEndpoint::ParameterContextBindings),
            None
        );
    }

    #[test]
    fn ready_count_starts_at_zero_of_total() {
        let snap = ClusterSnapshot::default();
        assert_eq!(snap.ready_count(), (0, ClusterEndpoint::COUNT));
    }

    #[test]
    fn ready_count_counts_simple_ready_endpoint() {
        let mut snap = ClusterSnapshot::default();
        snap.about.apply(Ok(AboutSnapshot::default()), fake_meta());
        let (ready, total) = snap.ready_count();
        assert_eq!(total, ClusterEndpoint::COUNT);
        assert_eq!(ready, 1);
    }

    #[test]
    fn ready_count_failed_state_counts_as_ready() {
        let mut snap = ClusterSnapshot::default();
        snap.controller_status
            .apply(Err(NifiLensError::WritesNotImplemented), fake_meta());
        assert_eq!(snap.ready_count(), (1, ClusterEndpoint::COUNT));
    }

    #[test]
    fn ready_count_bulletins_ready_when_meta_set() {
        let mut snap = ClusterSnapshot::default();
        snap.bulletins.meta = Some(fake_meta());
        assert_eq!(snap.ready_count(), (1, ClusterEndpoint::COUNT));
    }

    #[test]
    fn ready_count_connections_ready_when_map_non_empty() {
        let mut snap = ClusterSnapshot::default();
        snap.connections_by_pg
            .insert("pg-x".into(), EndpointState::Loading);
        assert_eq!(snap.ready_count(), (1, ClusterEndpoint::COUNT));
    }

    #[test]
    fn ready_count_reaches_total_when_all_fetchers_reported() {
        let mut snap = ClusterSnapshot::default();
        snap.about.apply(Ok(AboutSnapshot::default()), fake_meta());
        snap.controller_status
            .apply(Ok(ControllerStatusSnapshot::default()), fake_meta());
        snap.root_pg_status
            .apply(Ok(RootPgStatusSnapshot::default()), fake_meta());
        snap.controller_services
            .apply(Ok(ControllerServicesSnapshot::default()), fake_meta());
        snap.cluster_nodes.apply(
            Ok(ClusterNodesSnapshot {
                rows: vec![],
                fetched_at: Instant::now(),
                fetched_wall: time::OffsetDateTime::now_utc(),
            }),
            fake_meta(),
        );
        snap.tls_certs.apply(
            Ok(TlsCertsSnapshot {
                certs: HashMap::new(),
                fetched_at: Instant::now(),
                fetched_wall: time::OffsetDateTime::now_utc(),
            }),
            fake_meta(),
        );
        snap.system_diagnostics.apply(
            Ok(SystemDiagSnapshot {
                aggregate: crate::client::overview::SystemDiagAggregate::default(),
                nodes: vec![],
                fetched_at: Instant::now(),
            }),
            fake_meta(),
        );
        snap.version_control
            .apply(Ok(VersionControlMap::default()), fake_meta());
        snap.parameter_context_bindings
            .apply(Ok(ParameterContextBindingsMap::default()), fake_meta());
        snap.reporting_tasks.apply(
            Ok(ReportingTasksSnapshot {
                tasks: vec![],
                fetched_at: Instant::now(),
            }),
            fake_meta(),
        );
        snap.bulletins.meta = Some(fake_meta());
        snap.connections_by_pg
            .insert("pg-x".into(), EndpointState::Loading);
        assert_eq!(
            snap.ready_count(),
            (ClusterEndpoint::COUNT, ClusterEndpoint::COUNT)
        );
    }
}
