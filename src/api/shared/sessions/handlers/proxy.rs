//! The per-session proxy: its setting, the network a client is built on,
//! and the `proxy_down` / `proxy_up` events. See [`crate::proxy`].

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    Extension, Json,
};
use whatsapp_rust_tokio_transport::TokioWebSocketTransportFactory;
use whatsapp_rust_ureq_http_client::UreqHttpClient;

use crate::api::shared::sessions::models::{
    ProxyState, SessionProxyResponse, SessionProxyStatus, SetSessionProxyRequest,
};
use crate::error::ApiError;
use crate::middleware::jwt::TokenScope;
use crate::proxy::{ProxyDialer, ProxyTransition, SessionProxy, TransitionHook};
use crate::state::AppState;

use super::*;

/// How a session's client reaches WhatsApp: directly, or through the
/// session's proxy for the socket and the HTTP calls alike.
pub(super) struct SessionNetwork {
    pub proxy: Option<SessionProxy>,
    pub transport_factory: TokioWebSocketTransportFactory,
    pub http_client: UreqHttpClient,
}

/// Reads the stored proxy. Any doubt is an error: a proxy that cannot be
/// read must not turn into a direct connection.
async fn stored_proxy(
    state: &AppState,
    session_id: &str,
) -> Result<Option<SessionProxy>, ApiError> {
    state
        .session_manager()
        .get_proxy_url(session_id)
        .await
        .map_err(|e| ApiError::Internal(format!("could not read the session proxy: {e}")))?
        .map(|url| SessionProxy::parse(&url))
        .transpose()
        .map_err(|e| ApiError::Internal(format!("stored session proxy: {e}")))
}

pub(super) async fn session_network(
    state: &AppState,
    session_id: &str,
) -> Result<SessionNetwork, ApiError> {
    let proxy = stored_proxy(state, session_id).await?;
    let health = match state.get_session(session_id) {
        Some(runtime) => runtime.install_proxy(proxy.clone()),
        None => proxy
            .clone()
            .map(|p| Arc::new(crate::proxy::ProxyHealth::new(p))),
    };
    let (transport_factory, http_client) = match health {
        Some(health) => {
            tracing::info!(
                session_id = %session_id,
                proxy = %health.proxy().endpoint(),
                "connecting through the session proxy"
            );
            let http_client = crate::net::build_proxied_http_client(health.proxy());
            let hook = announce_hook(state, session_id, &health);
            (
                TokioWebSocketTransportFactory::new().with_dialer(ProxyDialer::new(health, hook)),
                http_client,
            )
        }
        None => (
            TokioWebSocketTransportFactory::new(),
            crate::net::build_http_client(),
        ),
    };
    Ok(SessionNetwork {
        proxy,
        transport_factory,
        http_client,
    })
}

/// Whether the stored proxy still is the one a client was built with.
///
/// Asked once the client is installed and before it connects. A change
/// made while the client was being built finds no client to replace, so
/// without this the session would come up on its old network path.
pub(super) async fn still_uses_proxy(
    state: &AppState,
    session_id: &str,
    built_with: Option<&SessionProxy>,
) -> Result<bool, ApiError> {
    Ok(stored_proxy(state, session_id).await?.as_ref() == built_with)
}

/// Publishes `proxy_down` and `proxy_up` to the session's webhooks, NATS
/// and event streams.
fn announce_hook(
    state: &AppState,
    session_id: &str,
    health: &Arc<crate::proxy::ProxyHealth>,
) -> TransitionHook {
    let state = state.clone();
    let session_id = session_id.to_string();
    let health = Arc::downgrade(health);
    Arc::new(move |transition| {
        let Some(health) = health.upgrade() else {
            return;
        };
        let (event, down_secs) = match transition {
            ProxyTransition::Down => ("proxy_down", None),
            ProxyTransition::Up { down_secs } => ("proxy_up", Some(down_secs)),
        };
        let proxy = health.snapshot();
        let mut data = serde_json::json!({
            "url": proxy.url,
            "state": proxy.state,
            "consecutive_failures": proxy.consecutive_failures,
            "last_error": proxy.last_error,
            "down_since": proxy.down_since,
        });
        if let Some(secs) = down_secs {
            data["down_secs"] = secs.into();
        }
        let payload = serde_json::json!({
            "session_id": session_id,
            "event": event,
            "timestamp": chrono::Utc::now().timestamp(),
            "data": data,
        })
        .to_string();
        let state = state.clone();
        let session_id = session_id.clone();
        tokio::spawn(async move {
            state
                .broadcast_to_webhooks(&session_id, event, &payload)
                .await;
            state.publish_to_nats(&session_id, event, &payload).await;
            if let Some(runtime) = state.get_session(&session_id) {
                runtime.broadcast_event(payload);
            }
        });
    })
}

/// The session's proxy with its current health, `None` without a proxy.
pub(super) async fn proxy_status(
    state: &AppState,
    session_id: &str,
) -> Result<Option<SessionProxyStatus>, ApiError> {
    let Some(proxy) = stored_proxy(state, session_id).await? else {
        return Ok(None);
    };
    let live = state
        .get_session(session_id)
        .and_then(|runtime| runtime.proxy_health())
        .filter(|health| *health.proxy() == proxy)
        .map(|health| health.snapshot());
    Ok(Some(live.unwrap_or_else(|| SessionProxyStatus {
        url: proxy.redacted(),
        state: ProxyState::Unknown,
        consecutive_failures: 0,
        last_error: None,
        down_since: None,
    })))
}

/// Only the superadmin token may choose a proxy: it makes waxum open
/// connections to an address of the caller's choice, private ones
/// included.
pub(super) fn require_superadmin(scope: &Option<Extension<TokenScope>>) -> Result<(), ApiError> {
    if scope.is_some() {
        return Err(ApiError::Forbidden(
            "only the superadmin token can change a session's proxy".to_string(),
        ));
    }
    Ok(())
}

/// Stores the new proxy and moves a running client onto it. By the time
/// this returns the old connection has been closed, or was dropped after
/// failing to close in time.
async fn change_proxy(
    state: &AppState,
    session_id: &str,
    proxy: Option<&SessionProxy>,
) -> Result<Json<SessionProxyResponse>, ApiError> {
    let session = state
        .session_manager()
        .get_session(session_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or_else(|| ApiError::SessionNotFound(session_id.to_string()))?;
    reject_cloud_session(&session, "a proxy")?;

    let client = state.get_session(session_id).and_then(|r| r.get_client());
    if client.is_some_and(|c| c.is_paused()) {
        return Err(ApiError::Conflict(
            "the session is paused; resume or disconnect it before changing its proxy".to_string(),
        ));
    }

    state
        .session_manager()
        .set_proxy_url(session_id, proxy.map(SessionProxy::as_url))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    if let Some(runtime) = state.get_session(session_id) {
        if let Some(client) = runtime.get_client() {
            force_rebuild(state, session_id, &runtime, &client, "proxy_changed").await;
        }
    }
    Ok(Json(SessionProxyResponse {
        proxy: proxy_status(state, session_id).await?,
    }))
}

/// Read the session's proxy and whether it works. The password is masked.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{session_id}/settings/proxy",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(("session_id" = String, Path, description = "Session ID")),
    responses(
        (status = 200, description = "The proxy and its health, or `null` for a direct connection", body = SessionProxyResponse),
        (status = 404, description = "Session not found")
    )
)]
pub async fn get_session_proxy(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionProxyResponse>, ApiError> {
    state
        .session_manager()
        .get_session(&session_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or_else(|| ApiError::SessionNotFound(session_id.clone()))?;
    Ok(Json(SessionProxyResponse {
        proxy: proxy_status(&state, &session_id).await?,
    }))
}

/// Connect this session through its own HTTP CONNECT proxy.
///
/// Stored with the session and used for every connection from then on,
/// restarts included. The WhatsApp socket and the media calls go through
/// it. If it fails, the session retries through the same proxy with a
/// growing delay and never connects directly; after three failures in a
/// row `proxy_down` is sent, and `proxy_up` once it works again.
///
/// A connected session is reconnected at once. Setting the same URL again
/// also reconnects, which skips a long retry delay after a proxy outage.
///
/// Calls are refused while a proxy is set, because their media is UDP.
/// Superadmin token only.
#[utoipa::path(
    put,
    path = "/api/v1/sessions/{session_id}/settings/proxy",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(("session_id" = String, Path, description = "Session ID")),
    request_body = SetSessionProxyRequest,
    responses(
        (status = 200, description = "Proxy stored and applied", body = SessionProxyResponse),
        (status = 400, description = "Invalid proxy URL, or a whatsapp_cloud session"),
        (status = 403, description = "Not the superadmin token"),
        (status = 404, description = "Session not found"),
        (status = 409, description = "The session is paused")
    )
)]
pub async fn set_session_proxy(
    State(state): State<AppState>,
    scope: Option<Extension<TokenScope>>,
    Path(session_id): Path<String>,
    Json(request): Json<SetSessionProxyRequest>,
) -> Result<Json<SessionProxyResponse>, ApiError> {
    require_superadmin(&scope)?;
    let proxy = SessionProxy::parse(&request.url).map_err(ApiError::BadRequest)?;
    change_proxy(&state, &session_id, Some(&proxy)).await
}

/// Remove the session's proxy. A connected session reconnects directly,
/// from the server's own address. Superadmin token only.
#[utoipa::path(
    delete,
    path = "/api/v1/sessions/{session_id}/settings/proxy",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(("session_id" = String, Path, description = "Session ID")),
    responses(
        (status = 200, description = "Proxy removed", body = SessionProxyResponse),
        (status = 403, description = "Not the superadmin token"),
        (status = 404, description = "Session not found"),
        (status = 409, description = "The session is paused")
    )
)]
pub async fn clear_session_proxy(
    State(state): State<AppState>,
    scope: Option<Extension<TokenScope>>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionProxyResponse>, ApiError> {
    require_superadmin(&scope)?;
    change_proxy(&state, &session_id, None).await
}
