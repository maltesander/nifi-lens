//! Tracer tab one-shot worker functions.
//!
//! All workers use `tokio::spawn` on the multi-thread runtime; futures
//! returned by the `NifiClient` wrapper are `Send` (asserted by
//! `tests/send_regression.rs`).
//!
//! Unlike the Bulletins / Browser workers (which are owned by `WorkerRegistry`
//! and loop forever), Tracer workers are one-shot: they perform a single
//! async operation and push the result back via `AppEvent::Data(ViewPayload::Tracer(...))`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::{Stream, StreamExt};
use tokio::io::AsyncWriteExt;
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinHandle;

use crate::client::{ContentSide, LineagePoll, LineageSnapshot, NifiClient};
use crate::error::NifiLensError;
use crate::event::{AppEvent, TracerPayload, ViewPayload};

/// RAII guard for a server-side lineage query: when dropped, fires a
/// best-effort `DELETE /provenance-events/lineage/{id}` via `app::cleanup::spawn_cleanup`.
/// Owned by `spawn_lineage`'s async closure so cleanup happens whether
/// the closure returns normally, encounters an error, or panics.
///
/// Holds the client that created the query, so the `DELETE` goes to the same
/// cluster after a context switch.
struct LineageQueryGuard {
    client: NifiClient,
    query_id: String,
    cluster_node_id: Option<String>,
}

impl Drop for LineageQueryGuard {
    fn drop(&mut self) {
        let client = self.client.clone();
        let query_id = std::mem::take(&mut self.query_id);
        let cluster_node_id = self.cluster_node_id.take();
        crate::app::cleanup::spawn_cleanup(async move {
            if let Err(err) = client
                .delete_lineage(&query_id, cluster_node_id.as_deref())
                .await
            {
                tracing::warn!(
                    query_id = %query_id,
                    error = %err,
                    "tracer: lineage query Drop-cleanup failed",
                );
            }
        });
    }
}

/// Loads the lineage of a flowfile and emits [`TracerPayload::LineagePartial`]
/// for the progress, then [`TracerPayload::LineageDone`] or
/// [`TracerPayload::LineageFailed`].
///
/// Every cluster node only knows its own events, so this asks all of them and
/// merges the answers. It fails only when no node answers.
pub fn spawn_lineage(
    client: Arc<RwLock<NifiClient>>,
    tx: mpsc::Sender<AppEvent>,
    uuid: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = client.read().await.clone();
        let mut nodes: Vec<Option<String>> = client
            .connected_node_ids()
            .await
            .into_iter()
            .map(Some)
            .collect();
        if nodes.is_empty() {
            nodes.push(None);
        }

        let progress = Arc::new(LineageProgress {
            tx: tx.clone(),
            uuid: uuid.clone(),
            percents: std::sync::Mutex::new(vec![0; nodes.len()]),
        });
        let queries = nodes
            .into_iter()
            .enumerate()
            .map(|(index, node)| node_lineage(client.clone(), index, node, progress.clone()));

        let mut events = Vec::new();
        let mut answered = false;
        let mut last_error = None;
        for result in futures::future::join_all(queries).await {
            match result {
                Ok(snapshot) => {
                    answered = true;
                    events.extend(snapshot.events);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "tracer: lineage query of a node failed");
                    last_error = Some(err);
                }
            }
        }
        // Stable, so events of one node with the same time keep their order.
        events.sort_by_cached_key(|e| crate::timestamp::parse_nifi_timestamp(&e.event_time_iso));

        let payload = match last_error {
            Some(err) if !answered => TracerPayload::LineageFailed {
                uuid,
                error: err.to_string(),
            },
            _ => TracerPayload::LineageDone {
                uuid,
                snapshot: LineageSnapshot {
                    events,
                    percent_completed: 100,
                    finished: true,
                },
                fetched_at: SystemTime::now(),
            },
        };
        let _ = tx.send(AppEvent::Data(ViewPayload::Tracer(payload))).await;
    })
}

/// Combines the progress of the queries of one lineage.
struct LineageProgress {
    tx: mpsc::Sender<AppEvent>,
    uuid: String,
    percents: std::sync::Mutex<Vec<u8>>,
}

impl LineageProgress {
    /// Stores the progress of one node and reports that of the slowest one.
    async fn report(&self, index: usize, percent: u8) {
        let slowest = {
            let mut percents = match self.percents.lock() {
                Ok(percents) => percents,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(slot) = percents.get_mut(index) {
                *slot = percent;
            }
            percents.iter().copied().min().unwrap_or(0)
        };
        let _ = self
            .tx
            .send(AppEvent::Data(ViewPayload::Tracer(
                TracerPayload::LineagePartial {
                    uuid: self.uuid.clone(),
                    percent: slowest,
                },
            )))
            .await;
    }
}

/// Runs the lineage query on one node. The query is deleted on every way out.
async fn node_lineage(
    client: NifiClient,
    index: usize,
    node: Option<String>,
    progress: Arc<LineageProgress>,
) -> Result<LineageSnapshot, NifiLensError> {
    let (query_id, cluster_node_id) = client
        .submit_lineage(&progress.uuid, node.as_deref())
        .await?;
    let query = LineageQueryGuard {
        client: client.clone(),
        query_id,
        cluster_node_id,
    };
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        match client
            .poll_lineage(&query.query_id, query.cluster_node_id.as_deref())
            .await?
        {
            LineagePoll::Running { percent } => progress.report(index, percent).await,
            LineagePoll::Finished(snapshot) => {
                progress.report(index, 100).await;
                return Ok(snapshot);
            }
        }
    }
}

/// Fetches the full detail of a single provenance event and emits
/// [`TracerPayload::EventDetail`] or [`TracerPayload::EventDetailFailed`].
pub fn spawn_event_detail(
    client: Arc<RwLock<NifiClient>>,
    tx: mpsc::Sender<AppEvent>,
    event_id: i64,
    cluster_node_id: Option<String>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = client.read().await.clone();
        match client
            .get_provenance_event(event_id, cluster_node_id.as_deref())
            .await
        {
            Ok(detail) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(
                        TracerPayload::EventDetail {
                            event_id,
                            detail: Box::new(detail),
                        },
                    )))
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(
                        TracerPayload::EventDetailFailed {
                            event_id,
                            error: err.to_string(),
                        },
                    )))
                    .await;
            }
        }
    })
}

/// Fetches the raw content for a provenance event (input or output side) and
/// emits [`TracerPayload::Content`] or [`TracerPayload::ContentFailed`].
pub fn spawn_content(
    client: Arc<RwLock<NifiClient>>,
    tx: mpsc::Sender<AppEvent>,
    event_id: i64,
    cluster_node_id: Option<String>,
    side: ContentSide,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = client.read().await.clone();
        match client
            .provenance_content(
                event_id,
                cluster_node_id.as_deref(),
                side,
                Some(crate::client::tracer::INLINE_PREVIEW_BYTES),
            )
            .await
        {
            Ok(snap) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(TracerPayload::Content(
                        snap,
                    ))))
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(
                        TracerPayload::ContentFailed {
                            event_id,
                            side,
                            error: err.to_string(),
                        },
                    )))
                    .await;
            }
        }
    })
}

/// Streams the content bytes for `(event_id, side)` to a new file at `path`
/// without holding the full body in memory. Emits
/// `TracerPayload::ContentSaved`, or `TracerPayload::ContentSaveFailed` when
/// the fetch or the write fails.
pub fn spawn_save(
    client: Arc<RwLock<NifiClient>>,
    tx: mpsc::Sender<AppEvent>,
    path: PathBuf,
    event_id: i64,
    cluster_node_id: Option<String>,
    side: ContentSide,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let stream = {
            let client = client.read().await.clone();
            match client
                .provenance_content_stream(event_id, cluster_node_id.as_deref(), side)
                .await
            {
                Ok(s) => s,
                Err(err) => {
                    let _ = tx
                        .send(AppEvent::Data(ViewPayload::Tracer(
                            TracerPayload::ContentSaveFailed {
                                path,
                                error: err.to_string(),
                            },
                        )))
                        .await;
                    return;
                }
            }
        };

        let write_result = write_new_file(&path, stream).await;
        let payload = match write_result {
            Ok(()) => TracerPayload::ContentSaved { path },
            Err(error) => TracerPayload::ContentSaveFailed { path, error },
        };
        let _ = tx.send(AppEvent::Data(ViewPayload::Tracer(payload))).await;
    })
}

/// Write `stream` to a new file at `path`. An existing file is left alone and
/// reported as an error. On Unix only the owner can read the file, because
/// flowfile content can be sensitive. If the stream or a write fails, the
/// partial file is removed.
async fn write_new_file<S, B, E>(path: &Path, stream: S) -> Result<(), String>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            "file already exists, choose another name".to_string()
        } else {
            err.to_string()
        }
    })?;

    let result = write_chunks(&mut file, stream).await;
    if result.is_err() {
        drop(file);
        if let Err(err) = tokio::fs::remove_file(path).await {
            tracing::warn!(error = %err, "could not remove a partly saved file");
        }
    }
    result
}

async fn write_chunks<S, B, E>(file: &mut tokio::fs::File, mut stream: S) -> Result<(), String>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        file.write_all(chunk.as_ref())
            .await
            .map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())
}

/// Fetches `len` bytes starting at `offset` for `(event_id, side)` and
/// emits [`TracerPayload::ModalChunk`] on success or
/// [`TracerPayload::ModalChunkFailed`] on error.
///
/// One-shot worker. Handle is not retained. Stale deliveries (e.g.,
/// the user closed the modal before the chunk arrived) are filtered
/// by `event_id` in the reducer.
pub fn spawn_modal_chunk(
    client: Arc<RwLock<NifiClient>>,
    tx: mpsc::Sender<AppEvent>,
    event_id: i64,
    cluster_node_id: Option<String>,
    side: ContentSide,
    offset: usize,
    len: usize,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = client.read().await.clone();
        match client
            .provenance_content_range(event_id, cluster_node_id.as_deref(), side, offset, len)
            .await
        {
            Ok(snap) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(
                        TracerPayload::ModalChunk {
                            event_id: snap.event_id,
                            side: snap.side,
                            offset: snap.offset,
                            bytes: snap.bytes,
                            eof: snap.eof,
                            requested_len: len,
                        },
                    )))
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(AppEvent::Data(ViewPayload::Tracer(
                        TracerPayload::ModalChunkFailed {
                            event_id,
                            side,
                            offset,
                            error: err.to_string(),
                        },
                    )))
                    .await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(
        items: Vec<Result<&'static [u8], &'static str>>,
    ) -> impl Stream<Item = Result<&'static [u8], &'static str>> + Unpin {
        futures::stream::iter(items)
    }

    #[tokio::test]
    async fn save_writes_all_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        write_new_file(&path, chunks(vec![Ok(b"ab"), Ok(b"cd")]))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abcd");
    }

    #[tokio::test]
    async fn save_refuses_to_replace_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        std::fs::write(&path, b"keep me").unwrap();
        let err = write_new_file(&path, chunks(vec![Ok(b"new")])).await;
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        assert!(err.unwrap_err().contains("already exists"));
    }

    #[tokio::test]
    async fn save_removes_the_partial_file_when_the_stream_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        let err = write_new_file(&path, chunks(vec![Ok(b"ab"), Err("connection reset")])).await;
        assert!(err.unwrap_err().contains("connection reset"));
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn saved_content_is_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.bin");
        write_new_file(&path, chunks(vec![Ok(b"ab")]))
            .await
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A flowfile can leave events on several nodes, and one node that does not
    /// answer must not hide the others.
    #[tokio::test]
    async fn lineage_merges_the_events_of_all_nodes_by_time() {
        use serde_json::json;
        use wiremock::matchers::{body_partial_json, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let get = |at: &str, body: serde_json::Value| {
            Mock::given(method("GET"))
                .and(path(format!("/nifi-api{at}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
        };
        get(
            "/flow/about",
            json!({"about": {"version": "2.6.0", "title": "NiFi"}}),
        )
        .mount(&server)
        .await;
        let node = |id: &str, status: &str| json!({"nodeId": id, "status": status});
        get(
            "/controller/cluster",
            json!({"cluster": {"nodes": [
                node("n1", "CONNECTED"), node("n2", "CONNECTED"),
                node("n3", "CONNECTED"), node("n4", "DISCONNECTED"),
            ]}}),
        )
        .mount(&server)
        .await;
        // n3 answers the submit with 404, because nothing is mounted for it.
        for (id, time) in [
            ("n1", "12/30/2026 10:00:02.000 UTC"),
            ("n2", "12/30/2026 10:00:01.000 UTC"),
        ] {
            Mock::given(method("POST"))
                .and(path("/nifi-api/provenance/lineage"))
                .and(body_partial_json(
                    json!({"lineage": {"request": {"clusterNodeId": id}}}),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    json!({"lineage": {"id": format!("q-{id}"), "request": {"clusterNodeId": id}}}),
                ))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/nifi-api/provenance/lineage/q-{id}")))
                .and(query_param("clusterNodeId", id))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"lineage": {
                    "id": format!("q-{id}"), "finished": true, "percentCompleted": 100,
                    "results": {"nodes": [{"id": "145", "type": "EVENT", "timestamp": time}]},
                }})))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path(format!("/nifi-api/provenance/lineage/q-{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
                .expect(1)
                .mount(&server)
                .await;
        }

        let inner = nifi_rust_client::NifiClientBuilder::new(&server.uri())
            .unwrap()
            .build()
            .unwrap();
        let version = inner.server_version().await.unwrap();
        let client = NifiClient::from_parts(inner, "test", version);
        let (tx, mut rx) = mpsc::channel(8);
        spawn_lineage(Arc::new(RwLock::new(client)), tx, "u".into())
            .await
            .unwrap();
        let snapshot = loop {
            match rx.recv().await {
                Some(AppEvent::Data(ViewPayload::Tracer(TracerPayload::LineageDone {
                    snapshot,
                    ..
                }))) => break snapshot,
                Some(AppEvent::Data(ViewPayload::Tracer(TracerPayload::LineagePartial {
                    ..
                }))) => {}
                _ => panic!("expected LineageDone"),
            }
        };
        let nodes: Vec<_> = snapshot
            .events
            .iter()
            .map(|e| (e.event_id, e.cluster_node_id.as_deref()))
            .collect();
        assert_eq!(nodes, [(145, Some("n2")), (145, Some("n1"))]);
        tokio::time::sleep(Duration::from_millis(200)).await; // the DELETEs
    }
}
