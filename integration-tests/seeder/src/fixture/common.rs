//! Shared fixture helpers: PG / processor / port / connection creation
//! plus state-transition polling. Previously embedded inside healthy.rs;
//! extracted so non-healthy fixture modules don't have to depend on a
//! sibling fixture module that's slated for deletion.

use std::time::Duration;

use nifi_rust_client::{NifiClient, types};

use crate::entities::{make_connection, make_pg, make_port};
use crate::error::{Result, SeederError};
use crate::state::poll_until;

/// Kind of port used when starting it.
#[derive(Clone, Copy)]
pub(crate) enum PortKind {
    Input,
    Output,
}

pub(crate) async fn create_child_pg(
    client: &NifiClient,
    parent_pg_id: &str,
    name: &str,
) -> Result<String> {
    let body = make_pg(name);
    let created = client
        .processgroups()
        .create_process_group(parent_pg_id, None, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("create child PG {name}"),
            source: Box::new(e),
        })?;
    created
        .component
        .and_then(|c| c.id)
        .or(created.id)
        .ok_or_else(|| SeederError::Invariant {
            message: format!("child PG {name} has no id after create"),
        })
}

pub(crate) async fn create_processor(
    client: &NifiClient,
    pg_id: &str,
    body: types::ProcessorEntity,
    name: &str,
) -> Result<String> {
    let created = client
        .processgroups()
        .create_processor(pg_id, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("create processor {name}"),
            source: Box::new(e),
        })?;
    created
        .component
        .and_then(|c| c.id)
        .or(created.id)
        .ok_or_else(|| SeederError::Invariant {
            message: format!("processor {name} has no id after create"),
        })
}

pub(crate) async fn create_input_port(
    client: &NifiClient,
    pg_id: &str,
    name: &str,
) -> Result<String> {
    let body = make_port(name);
    let created = client
        .processgroups()
        .create_input_port(pg_id, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("create input port {name}"),
            source: Box::new(e),
        })?;
    created
        .component
        .and_then(|c| c.id)
        .or(created.id)
        .ok_or_else(|| SeederError::Invariant {
            message: format!("input port {name} has no id"),
        })
}

pub(crate) async fn create_output_port(
    client: &NifiClient,
    pg_id: &str,
    name: &str,
) -> Result<String> {
    let body = make_port(name);
    let created = client
        .processgroups()
        .create_output_port(pg_id, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("create output port {name}"),
            source: Box::new(e),
        })?;
    created
        .component
        .and_then(|c| c.id)
        .or(created.id)
        .ok_or_else(|| SeederError::Invariant {
            message: format!("output port {name} has no id"),
        })
}

/// Create a connection where source and destination live in the same PG
/// (the typical intra-PG case).
pub(crate) async fn create_connection_in_pg(
    client: &NifiClient,
    pg_id: &str,
    source_id: &str,
    source_type: &str,
    destination_id: &str,
    destination_type: &str,
    relationships: Vec<&str>,
) -> Result<String> {
    create_connection_between(
        client,
        pg_id,
        pg_id,
        source_id,
        source_type,
        pg_id,
        destination_id,
        destination_type,
        relationships,
    )
    .await
}

/// Create a connection where source and destination may live in different
/// child PGs (used for cross-PG connections via ports).
///
/// * `container_pg_id`: PG that owns the connection itself
/// * `source_group_id`: PG that contains the source component
/// * `destination_group_id`: PG that contains the destination component
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_connection_between(
    client: &NifiClient,
    container_pg_id: &str,
    source_group_id: &str,
    source_id: &str,
    source_type: &str,
    destination_group_id: &str,
    destination_id: &str,
    destination_type: &str,
    relationships: Vec<&str>,
) -> Result<String> {
    tracing::debug!(
        %container_pg_id,
        %source_group_id,
        %source_id,
        %source_type,
        %destination_group_id,
        %destination_id,
        %destination_type,
        "creating connection"
    );
    let body = make_connection(
        source_group_id,
        source_id,
        source_type,
        destination_group_id,
        destination_id,
        destination_type,
        relationships,
    );
    let created = client
        .processgroups()
        .create_connection(container_pg_id, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("create connection in pg {container_pg_id}"),
            source: Box::new(e),
        })?;
    created
        .component
        .and_then(|c| c.id)
        .or(created.id)
        .ok_or_else(|| SeederError::Invariant {
            message: format!("connection in pg {container_pg_id} has no id"),
        })
}

/// Poll until the processor has `component.state == "STOPPED"` and no
/// validation errors.
pub(crate) async fn wait_for_valid(
    client: &NifiClient,
    processor_id: &str,
    name: &str,
) -> Result<()> {
    let what = format!("processor {name}");
    let id = processor_id.to_string();
    poll_until(what, "VALID+STOPPED", Duration::from_secs(15), || {
        let id = id.clone();
        async move {
            let got =
                client
                    .processors()
                    .get_processor(&id)
                    .await
                    .map_err(|e| SeederError::Api {
                        message: format!("poll processor {id} validation"),
                        source: Box::new(e),
                    })?;
            let Some(component) = got.component else {
                return Ok(None);
            };
            let state = component
                .state
                .clone()
                .map(String::from)
                .unwrap_or_default();
            let errs = component.validation_errors.clone().unwrap_or_default();
            if state == "STOPPED" && errs.is_empty() {
                Ok(Some(()))
            } else {
                Ok(None)
            }
        }
    })
    .await
}

pub(crate) async fn start_processor(client: &NifiClient, id: &str) -> Result<()> {
    // NiFi uses optimistic concurrency. We must send the current revision,
    // not a hardcoded 0. Fetch it just before the PUT.
    let current = client
        .processors()
        .get_processor(id)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("fetch revision for processor {id}"),
            source: Box::new(e),
        })?;
    let revision = current.revision.ok_or_else(|| SeederError::Invariant {
        message: format!("processor {id} has no revision"),
    })?;

    let mut body = types::ProcessorRunStatusEntity::default();
    body.state = Some("RUNNING".into());
    body.revision = Some(revision);

    client
        .processors()
        .update_run_status(id, &body)
        .await
        .map_err(|e| SeederError::Api {
            message: format!("start processor {id}"),
            source: Box::new(e),
        })?;

    let id_owned = id.to_string();
    poll_until(
        format!("processor {id}"),
        "RUNNING",
        Duration::from_secs(30),
        || {
            let id = id_owned.clone();
            async move {
                let got =
                    client
                        .processors()
                        .get_processor(&id)
                        .await
                        .map_err(|e| SeederError::Api {
                            message: format!("poll processor {id} run"),
                            source: Box::new(e),
                        })?;
                let state = got
                    .component
                    .and_then(|c| c.state)
                    .map(String::from)
                    .unwrap_or_default();
                if state == "RUNNING" {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            }
        },
    )
    .await
}

pub(crate) async fn start_input_port(client: &NifiClient, id: &str) -> Result<()> {
    start_port(client, id, PortKind::Input).await
}

pub(crate) async fn start_output_port(client: &NifiClient, id: &str) -> Result<()> {
    start_port(client, id, PortKind::Output).await
}

async fn start_port(client: &NifiClient, id: &str, kind: PortKind) -> Result<()> {
    // Fetch current revision. NiFi rejects stale revisions on PUT.
    let revision = match kind {
        PortKind::Input => {
            let current =
                client
                    .inputports()
                    .get_input_port(id)
                    .await
                    .map_err(|e| SeederError::Api {
                        message: format!("fetch revision for input port {id}"),
                        source: Box::new(e),
                    })?;
            current.revision.ok_or_else(|| SeederError::Invariant {
                message: format!("input port {id} has no revision"),
            })?
        }
        PortKind::Output => {
            let current = client
                .outputports()
                .get_output_port(id)
                .await
                .map_err(|e| SeederError::Api {
                    message: format!("fetch revision for output port {id}"),
                    source: Box::new(e),
                })?;
            current.revision.ok_or_else(|| SeederError::Invariant {
                message: format!("output port {id} has no revision"),
            })?
        }
    };

    let mut body = types::PortRunStatusEntity::default();
    body.state = Some("RUNNING".into());
    body.revision = Some(revision);

    match kind {
        PortKind::Input => {
            client
                .inputports()
                .update_run_status(id, &body)
                .await
                .map_err(|e| SeederError::Api {
                    message: format!("start input port {id}"),
                    source: Box::new(e),
                })?;
        }
        PortKind::Output => {
            client
                .outputports()
                .update_run_status(id, &body)
                .await
                .map_err(|e| SeederError::Api {
                    message: format!("start output port {id}"),
                    source: Box::new(e),
                })?;
        }
    }

    let id_owned = id.to_string();
    poll_until(
        format!("port {id}"),
        "RUNNING",
        Duration::from_secs(30),
        || {
            let id = id_owned.clone();
            async move {
                let state = match kind {
                    PortKind::Input => client
                        .inputports()
                        .get_input_port(&id)
                        .await
                        .map_err(|e| SeederError::Api {
                            message: format!("poll input port {id}"),
                            source: Box::new(e),
                        })?
                        .component
                        .and_then(|c| c.state)
                        .map(String::from)
                        .unwrap_or_default(),
                    PortKind::Output => client
                        .outputports()
                        .get_output_port(&id)
                        .await
                        .map_err(|e| SeederError::Api {
                            message: format!("poll output port {id}"),
                            source: Box::new(e),
                        })?
                        .component
                        .and_then(|c| c.state)
                        .map(String::from)
                        .unwrap_or_default(),
                };
                if state == "RUNNING" {
                    Ok(Some(()))
                } else {
                    Ok(None)
                }
            }
        },
    )
    .await
}
