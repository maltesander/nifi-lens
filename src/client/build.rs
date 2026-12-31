//! NifiClient construction with TLS, proxy and auth options.

use std::time::Duration;

use nifi_rust_client::config::auth::{PasswordAuth, StaticTokenAuth};
use nifi_rust_client::{NifiClient, NifiClientBuilder};
use snafu::ResultExt as _;

use crate::client::classify_or_fallback;
use crate::config::{ResolvedAuth, ResolvedContext};
use crate::error::{CaCertReadFailedSnafu, NifiLensError};

/// How long to wait for a TCP connection. The library has no limit by default.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub fn build_client(ctx: &ResolvedContext) -> Result<NifiClient, NifiLensError> {
    let mut builder = NifiClientBuilder::new(&ctx.url).map_err(|err| {
        classify_or_fallback(&ctx.name, Box::new(err), |source| {
            NifiLensError::ClientBuildFailed {
                context: ctx.name.clone(),
                source,
            }
        })
    })?;

    builder = builder.connect_timeout(CONNECT_TIMEOUT);

    // TLS configuration.
    if ctx.insecure_tls {
        tracing::warn!(context = %ctx.name, "insecure TLS enabled; server certificate not verified");
        builder = builder.danger_accept_invalid_certs(true);
    } else if let Some(ca_path) = &ctx.ca_cert_path {
        let pem = std::fs::read(ca_path).context(CaCertReadFailedSnafu {
            path: ca_path.clone(),
        })?;
        builder = builder.add_root_certificate(&pem);
    }

    // mTLS client identity.
    if let ResolvedAuth::Mtls {
        ref client_identity_pem,
    } = ctx.auth
    {
        builder = builder
            .client_identity_pem(client_identity_pem)
            .map_err(|err| {
                classify_or_fallback(&ctx.name, Box::new(err), |source| {
                    NifiLensError::ClientBuildFailed {
                        context: ctx.name.clone(),
                        source,
                    }
                })
            })?;
    }

    // HTTP proxy routing.
    if let Some(raw) = &ctx.proxy_url {
        builder = builder.proxy(parse_proxy_url(ctx, "proxy_url", raw)?);
    }
    if let Some(raw) = &ctx.http_proxy_url {
        builder = builder.http_proxy(parse_proxy_url(ctx, "http_proxy_url", raw)?);
    }
    if let Some(raw) = &ctx.https_proxy_url {
        builder = builder.https_proxy(parse_proxy_url(ctx, "https_proxy_url", raw)?);
    }

    // Proxied entities chain.
    if let Some(ref chain) = ctx.proxied_entities_chain {
        builder = builder.proxied_entities_chain(chain).map_err(|err| {
            classify_or_fallback(&ctx.name, Box::new(err), |source| {
                NifiLensError::ClientBuildFailed {
                    context: ctx.name.clone(),
                    source,
                }
            })
        })?;
    }

    // Auth provider (password and token; mTLS authenticates via TLS handshake).
    match &ctx.auth {
        ResolvedAuth::Password { username, password } => {
            builder = builder.auth_provider(PasswordAuth::new(username, password));
        }
        ResolvedAuth::Token { token } => {
            builder = builder.auth_provider(StaticTokenAuth::new(token));
        }
        ResolvedAuth::Mtls { .. } => {
            // mTLS uses the client cert for auth, no auth provider needed.
        }
    }

    builder.build().map_err(|err| {
        classify_or_fallback(&ctx.name, Box::new(err), |source| {
            NifiLensError::ClientBuildFailed {
                context: ctx.name.clone(),
                source,
            }
        })
    })
}

/// Never falls back to a direct connection: that would send the credentials
/// around the proxy the user asked for.
fn parse_proxy_url(
    ctx: &ResolvedContext,
    field: &str,
    raw: &str,
) -> Result<url::Url, NifiLensError> {
    url::Url::parse(raw).map_err(|err| NifiLensError::ConfigInvalid {
        detail: format!("context {:?}: {field} is not a valid URL: {err}", ctx.name),
    })
}
