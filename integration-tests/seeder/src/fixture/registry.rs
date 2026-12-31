//! Registry-client + bucket setup. Idempotent: safe to re-run on a
//! pre-seeded fixture (`--skip-if-seeded` short-circuits before this
//! anyway, but the underlying operations are idempotent regardless).

use std::collections::HashMap;

use nifi_rust_client::NifiClient;

use crate::error::{Result, SeederError};

/// In-Docker URL for NiFi → Registry. Service-to-service via Docker DNS.
const REGISTRY_URL_FOR_NIFI: &str = "http://nifi-registry:18080";

/// Host-side URL for the seeder → Registry. Port-mapped from the Docker container.
const REGISTRY_URL_FOR_SEEDER: &str = "http://localhost:18080";

const REGISTRY_CLIENT_NAME: &str = "local-registry";
/// Every NiFi version gets its own bucket. The seeder wipes the bucket first,
/// which would otherwise delete the flows of the version seeded before.
fn bucket_name(version: &semver::Version) -> String {
    format!("nifilens-fixture-{version}")
}

/// Result of registry setup: caller uses these ids when committing
/// flows to the registry.
pub struct RegistryIds {
    pub client_id: String,
    pub bucket_id: String,
}

/// Idempotent registry setup: ensure a NiFi-side registry-client points at
/// `http://nifi-registry:18080`, and the bucket of this NiFi version exists in
/// the registry. Returns the registry-client id and bucket id so callers
/// can commit flows.
pub async fn seed(client: &NifiClient, version: &semver::Version) -> Result<RegistryIds> {
    tracing::info!("ensuring NiFi-side registry-client");
    let client_id = ensure_registry_client(client).await?;
    tracing::info!("ensuring NiFi-Registry-side bucket");
    let bucket_id = ensure_bucket(&bucket_name(version)).await?;
    tracing::info!(%bucket_id, "wiping bucket flows for fresh seed");
    wipe_bucket(&bucket_id).await?;
    Ok(RegistryIds {
        client_id,
        bucket_id,
    })
}

async fn wipe_bucket(bucket_id: &str) -> Result<()> {
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| SeederError::Api {
            message: "build registry HTTP client".into(),
            source: Box::new(e),
        })?;

    let list_url = format!(
        "{}/nifi-registry-api/buckets/{}/flows",
        REGISTRY_URL_FOR_SEEDER, bucket_id
    );
    let response = http
        .get(&list_url)
        .send()
        .await
        .map_err(|e| SeederError::Api {
            message: format!("GET {list_url}"),
            source: Box::new(e),
        })?;
    response
        .error_for_status_ref()
        .map_err(|e| SeederError::Api {
            message: format!("GET {list_url} failed"),
            source: Box::new(e),
        })?;
    let flows: Vec<serde_json::Value> = response.json().await.map_err(|e| SeederError::Api {
        message: format!("parse JSON from {list_url}"),
        source: Box::new(e),
    })?;
    if flows.is_empty() {
        tracing::info!(%bucket_id, "bucket already empty");
        return Ok(());
    }
    for flow in &flows {
        let Some(flow_id) = flow.get("identifier").and_then(|s| s.as_str()) else {
            tracing::warn!(?flow, "skipping bucket entry without identifier");
            continue;
        };
        let flow_name = flow.get("name").and_then(|s| s.as_str()).unwrap_or("?");
        let delete_url = format!(
            "{}/nifi-registry-api/buckets/{}/flows/{}",
            REGISTRY_URL_FOR_SEEDER, bucket_id, flow_id
        );
        let response = http
            .delete(&delete_url)
            .send()
            .await
            .map_err(|e| SeederError::Api {
                message: format!("DELETE {delete_url}"),
                source: Box::new(e),
            })?;
        // 404 means the flow was already gone: accept it. Anything else
        // non-2xx is a real failure.
        if !response.status().is_success() && response.status() != reqwest::StatusCode::NOT_FOUND {
            return Err(SeederError::Api {
                message: format!(
                    "DELETE {delete_url} failed ({}): flow={flow_name}",
                    response.status()
                ),
                source: response
                    .error_for_status()
                    .err()
                    .map(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
                    .unwrap_or_else(|| Box::<dyn std::error::Error + Send + Sync>::from("unknown")),
            });
        }
        tracing::info!(%flow_id, %flow_name, "deleted flow from bucket");
    }
    Ok(())
}

async fn ensure_registry_client(client: &NifiClient) -> Result<String> {
    let existing = client
        .controller()
        .get_flow_registry_clients()
        .await
        .map_err(|e| SeederError::Api {
            message: "list flow registry clients".into(),
            source: Box::new(e),
        })?;
    if let Some(found) = existing.registries.as_ref().and_then(|list| {
        list.iter().find(|entity| {
            entity
                .component
                .as_ref()
                .and_then(|c| c.name.as_ref())
                .map(|n| n == REGISTRY_CLIENT_NAME)
                .unwrap_or(false)
        })
    }) {
        let id = found.id.clone().ok_or_else(|| SeederError::Invariant {
            message: "registry-client found by name but has no id".into(),
        })?;
        tracing::info!(%id, "registry-client already present");
        return Ok(id);
    }

    // Discover the NifiRegistryFlowRegistryClient bundle so we don't
    // hardcode a NAR version.
    let types = client
        .controller()
        .get_registry_client_types()
        .await
        .map_err(|e| SeederError::Api {
            message: "list registry client types".into(),
            source: Box::new(e),
        })?;
    let entry = types
        .flow_registry_client_types
        .as_ref()
        .and_then(|list| {
            list.iter().find(|t| {
                t.r#type
                    .as_ref()
                    .map(|s| s.contains("NifiRegistryFlowRegistryClient"))
                    .unwrap_or(false)
            })
        })
        .ok_or_else(|| SeederError::Invariant {
            message: "no NifiRegistryFlowRegistryClient type advertised".into(),
        })?;

    let mut props = HashMap::new();
    props.insert("url".to_string(), Some(REGISTRY_URL_FOR_NIFI.to_string()));

    let mut dto = nifi_rust_client::types::FlowRegistryClientDto::default();
    dto.name = Some(REGISTRY_CLIENT_NAME.to_string());
    dto.r#type = entry.r#type.clone();
    dto.bundle = entry.bundle.clone();
    dto.properties = Some(props);

    let mut revision = nifi_rust_client::types::RevisionDto::default();
    revision.client_id = Some("nifilens-fixture-seeder".to_string());
    revision.version = Some(0);

    let mut body = nifi_rust_client::types::FlowRegistryClientEntity::default();
    body.component = Some(dto);
    body.revision = Some(revision);

    let created = client
        .controller()
        .create_flow_registry_client(&body)
        .await
        .map_err(|e| SeederError::Api {
            message: "create flow registry client".into(),
            source: Box::new(e),
        })?;
    let id = created.id.clone().ok_or_else(|| SeederError::Invariant {
        message: "created registry-client has no id".into(),
    })?;
    tracing::info!(%id, name = %REGISTRY_CLIENT_NAME, "created registry-client");
    Ok(id)
}

async fn ensure_bucket(bucket_name: &str) -> Result<String> {
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| SeederError::Api {
            message: "build registry HTTP client".into(),
            source: Box::new(e),
        })?;

    let list_url = format!("{REGISTRY_URL_FOR_SEEDER}/nifi-registry-api/buckets");
    let response = http
        .get(&list_url)
        .send()
        .await
        .map_err(|e| SeederError::Api {
            message: format!("GET {list_url}"),
            source: Box::new(e),
        })?;
    response
        .error_for_status_ref()
        .map_err(|e| SeederError::Api {
            message: format!("GET {list_url} failed"),
            source: Box::new(e),
        })?;
    let buckets: Vec<serde_json::Value> = response.json().await.map_err(|e| SeederError::Api {
        message: format!("parse JSON from {list_url}"),
        source: Box::new(e),
    })?;
    if let Some(existing) = buckets
        .iter()
        .find(|b| b.get("name").and_then(|n| n.as_str()) == Some(bucket_name))
    {
        let id = existing
            .get("identifier")
            .and_then(|s| s.as_str())
            .ok_or_else(|| SeederError::Invariant {
                message: "bucket found but has no identifier".into(),
            })?
            .to_string();
        tracing::info!(%id, name = %bucket_name, "bucket already present");
        return Ok(id);
    }

    let create_url = format!("{REGISTRY_URL_FOR_SEEDER}/nifi-registry-api/buckets");
    let body = serde_json::json!({"name": bucket_name});
    let response = http
        .post(&create_url)
        .json(&body)
        .send()
        .await
        .map_err(|e| SeederError::Api {
            message: format!("POST {create_url}"),
            source: Box::new(e),
        })?;
    response
        .error_for_status_ref()
        .map_err(|e| SeederError::Api {
            message: format!("POST {create_url} failed"),
            source: Box::new(e),
        })?;
    let created: serde_json::Value = response.json().await.map_err(|e| SeederError::Api {
        message: format!("parse JSON from {create_url}"),
        source: Box::new(e),
    })?;
    let id = created
        .get("identifier")
        .and_then(|s| s.as_str())
        .ok_or_else(|| SeederError::Invariant {
            message: "created bucket has no identifier".into(),
        })?
        .to_string();
    tracing::info!(%id, name = %bucket_name, "created bucket");
    Ok(id)
}
