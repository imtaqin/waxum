//! SHORTCAKE_PASSKEY linking: some accounts make WhatsApp ask for a WebAuthn
//! assertion, signed by a passkey already registered to the account, before
//! a new device may link. whatsapp-rust runs the protocol; waxum parks the
//! server's request in the session runtime and exposes the two steps the
//! client has to supply.
//!
//! 1. `PairPasskeyRequest` sets the status to `passkey_required`.
//!    `GET .../passkey` returns the verbatim request options.
//! 2. The client signs them with `navigator.credentials.get` on an origin
//!    that may assert for the relying party (`web.whatsapp.com`), and posts
//!    the `PublicKeyCredential` JSON to `POST .../passkey`.
//! 3. `PairPasskeyConfirmation` sets `passkey_confirmation_required` with a
//!    pairing code. `POST .../passkey/confirm` finishes the link. When the
//!    server marks the link as a proven re-link (`skip_handoff_ux`), waxum
//!    confirms on its own.
//!
//! The state lives in memory only and is cleared on `Connected`, logout,
//! disconnect and unlink. A failure leaves `failed` with the error until
//! the server sends a new request.
//!
//! A step never waits forever. The handshake lives on the socket that
//! started it, so a dropped socket fails the step. An assertion WhatsApp
//! does not answer within `PASSKEY_VERIFY_TIMEOUT_SECS` (default 30, `0`
//! disables) fails it too and pairing restarts with a new QR code: the
//! phone gave up on that scan, and the library keeps the unanswered
//! handshake open, which would refuse every later assertion on the same
//! socket.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use base64::Engine;
use whatsapp_rust::passkey::{Assertion, PasskeyError};

use crate::api::common::SuccessResponse;
use crate::api::shared::sessions::models::{
    PasskeyAssertionRequest, PasskeyStage, PasskeyStateResponse, SessionStatus,
};
use crate::error::ApiError;
use crate::state::{AppState, SessionState};
use std::sync::Arc;
use std::time::Duration;

use super::*;

/// How long a sent assertion may stay unanswered. Read once from
/// `PASSKEY_VERIFY_TIMEOUT_SECS` (default 30); `0` disables the check.
fn verify_timeout() -> Duration {
    static TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        Duration::from_secs(parse_verify_timeout_secs(
            std::env::var("PASSKEY_VERIFY_TIMEOUT_SECS").ok().as_deref(),
        ))
    })
}

fn parse_verify_timeout_secs(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse().ok()).unwrap_or(30)
}

/// The library refuses a new assertion while an earlier handshake on the
/// same socket is still parked, waiting for an answer that never came.
fn is_stale_handshake(error: &PasskeyError) -> bool {
    matches!(
        error,
        PasskeyError::Flow(msg) if msg.contains("passkey link is already in progress")
    )
}

/// Fails the pending step with `error` and rebuilds the client, so the
/// session comes back with a new QR code and a clean handshake.
async fn restart_pairing(
    state: &AppState,
    session_id: &str,
    runtime: &Arc<SessionState>,
    client: &Arc<whatsapp_rust::Client>,
    error: &str,
    forced_by: &str,
) {
    if !runtime.fail_pending_passkey(error) {
        return;
    }
    tracing::warn!(
        session_id = %session_id,
        error = %error,
        "passkey step abandoned, restarting pairing"
    );
    runtime.update_pair_state(|ps| {
        ps.last_error = Some(format!("passkey: {error}"));
    });
    force_rebuild(state, session_id, runtime, client, forced_by).await;
}

async fn require_web_session(state: &AppState, session_id: &str, op: &str) -> Result<(), ApiError> {
    let session = state
        .session_manager()
        .get_session(session_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or_else(|| ApiError::SessionNotFound(session_id.to_owned()))?;
    reject_cloud_session(&session, op)
}

/// Decodes a base64url credential id, with or without padding.
fn decode_credential_id(raw_id: &str) -> Result<Vec<u8>, ApiError> {
    let trimmed = raw_id.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|e| ApiError::BadRequest(format!("rawId is not base64url: {e}")))
}

fn map_passkey_error(e: PasskeyError) -> ApiError {
    match e {
        PasskeyError::Flow(msg) => ApiError::Conflict(msg),
        PasskeyError::InvalidOptions(msg) => ApiError::BadRequest(msg),
        other => ApiError::Internal(other.to_string()),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/sessions/{session_id}/passkey",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(
        ("session_id" = String, Path, description = "Session ID")
    ),
    responses(
        (status = 200, description = "Pending passkey step", body = PasskeyStateResponse),
        (status = 404, description = "Session not found")
    )
)]
pub async fn get_passkey(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<PasskeyStateResponse>, ApiError> {
    require_web_session(&state, &session_id, "passkey").await?;
    Ok(Json(
        state
            .get_session(&session_id)
            .map(|runtime| runtime.get_passkey())
            .unwrap_or_else(PasskeyStateResponse::none),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/sessions/{session_id}/passkey",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(
        ("session_id" = String, Path, description = "Session ID")
    ),
    request_body = PasskeyAssertionRequest,
    responses(
        (status = 202, description = "Assertion sent; watch for passkey_confirmation_required", body = SuccessResponse),
        (status = 400, description = "Malformed assertion"),
        (status = 404, description = "Session not found"),
        (status = 409, description = "No passkey request pending, or one is already being verified"),
        (status = 503, description = "Not connected")
    )
)]
pub async fn submit_passkey(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(body): Json<PasskeyAssertionRequest>,
) -> Result<(StatusCode, Json<SuccessResponse>), ApiError> {
    require_web_session(&state, &session_id, "passkey").await?;
    if body.credential_type != "public-key" {
        return Err(ApiError::BadRequest(format!(
            "type must be public-key, got {}",
            body.credential_type
        )));
    }
    let credential_id = decode_credential_id(&body.raw_id)?;
    if credential_id.is_empty() {
        return Err(ApiError::BadRequest("rawId is empty".into()));
    }

    let runtime = state
        .get_session(&session_id)
        .ok_or(ApiError::NotConnected)?;
    let client = runtime.get_client().ok_or(ApiError::NotConnected)?;

    let mut pending = runtime.get_passkey();
    if pending.status != PasskeyStage::AwaitingResponse {
        return Err(ApiError::Conflict(format!(
            "no passkey assertion is awaited (stage {:?})",
            pending.status
        )));
    }

    let assertion_json =
        serde_json::to_vec(&body).map_err(|e| ApiError::Internal(e.to_string()))?;
    if let Err(e) = client
        .send_passkey_response(Assertion::new(
            whatsapp_rust::passkey::PasskeyAssertionJson::from_vec(assertion_json),
            credential_id.into(),
        ))
        .await
    {
        if is_stale_handshake(&e) {
            restart_pairing(
                &state,
                &session_id,
                &runtime,
                &client,
                "an earlier passkey attempt on this connection never finished; pairing was restarted, scan the new QR code",
                "passkey_stale_handshake",
            )
            .await;
        }
        return Err(map_passkey_error(e));
    }

    if runtime.get_passkey().status == PasskeyStage::AwaitingResponse {
        pending.status = PasskeyStage::Verifying;
        runtime.set_passkey(pending);
    }

    let timeout = verify_timeout();
    if !timeout.is_zero() {
        let state = state.clone();
        let session_id = session_id.clone();
        let runtime = runtime.clone();
        let client = client.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            if runtime.get_passkey().status != PasskeyStage::Verifying
                || !is_current_client(runtime.get_client(), &client)
            {
                return;
            }
            let error = format!(
                "WhatsApp did not answer the passkey within {}s; scan the new QR code and send the passkey result right away",
                timeout.as_secs()
            );
            restart_pairing(
                &state,
                &session_id,
                &runtime,
                &client,
                &error,
                "passkey_verify_timeout",
            )
            .await;
        });
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(SuccessResponse::with_message("Passkey assertion sent")),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/sessions/{session_id}/passkey/confirm",
    tag = "sessions",
    security(("bearer_auth" = [])),
    params(
        ("session_id" = String, Path, description = "Session ID")
    ),
    responses(
        (status = 200, description = "Link confirmed; the session connects next", body = SuccessResponse),
        (status = 404, description = "Session not found"),
        (status = 409, description = "No pairing code is waiting for confirmation"),
        (status = 503, description = "Not connected")
    )
)]
pub async fn confirm_passkey(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SuccessResponse>, ApiError> {
    require_web_session(&state, &session_id, "passkey").await?;
    let runtime = state
        .get_session(&session_id)
        .ok_or(ApiError::NotConnected)?;
    let client = runtime.get_client().ok_or(ApiError::NotConnected)?;

    if runtime.get_status() != SessionStatus::PasskeyConfirmationRequired
        && runtime.get_passkey().status != PasskeyStage::AwaitingConfirmation
    {
        return Err(ApiError::Conflict(
            "no pairing code is waiting for confirmation".into(),
        ));
    }

    client
        .send_passkey_confirmation()
        .await
        .map_err(map_passkey_error)?;

    Ok(Json(SuccessResponse::with_message(
        "Passkey link confirmed",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_id_accepts_padded_and_unpadded_base64url() {
        assert_eq!(decode_credential_id("AQID").unwrap(), vec![1, 2, 3]);
        assert_eq!(decode_credential_id("AQI=").unwrap(), vec![1, 2]);
        assert_eq!(decode_credential_id("-_8").unwrap(), vec![0xfb, 0xff]);
        assert!(decode_credential_id("not base64!").is_err());
    }

    #[test]
    fn awaiting_response_reads_rp_id_from_options() {
        let state = PasskeyStateResponse::awaiting_response(
            r#"{"challenge":"YWJj","rpId":"web.whatsapp.com"}"#,
        );
        assert_eq!(state.status, PasskeyStage::AwaitingResponse);
        assert_eq!(state.rp_id.as_deref(), Some("web.whatsapp.com"));
        assert!(state.request_options_json.unwrap().contains("YWJj"));

        let no_rp = PasskeyStateResponse::awaiting_response("not json");
        assert_eq!(no_rp.rp_id, None);
    }

    #[test]
    fn pending_stages_are_the_ones_a_client_waits_on() {
        let awaiting = PasskeyStateResponse::awaiting_response(r#"{"rpId":"web.whatsapp.com"}"#);
        assert!(awaiting.is_pending());
        let mut verifying = awaiting.clone();
        verifying.status = PasskeyStage::Verifying;
        assert!(verifying.is_pending());
        assert!(PasskeyStateResponse::awaiting_confirmation(None, "ABCD-EFGH", false).is_pending());
        assert!(!PasskeyStateResponse::none().is_pending());
        assert!(!PasskeyStateResponse::failed(None, "x", false).is_pending());
    }

    #[test]
    fn an_interrupted_step_fails_and_keeps_the_relying_party() {
        let awaiting = PasskeyStateResponse::awaiting_response(r#"{"rpId":"web.whatsapp.com"}"#);
        let failed = awaiting.interrupted("socket dropped");
        assert_eq!(failed.status, PasskeyStage::Failed);
        assert_eq!(failed.rp_id.as_deref(), Some("web.whatsapp.com"));
        assert_eq!(failed.error.as_deref(), Some("socket dropped"));
        assert_eq!(failed.continuation, Some(false));
        assert_eq!(failed.request_options_json, None);

        let mut verifying = awaiting;
        verifying.status = PasskeyStage::Verifying;
        assert_eq!(verifying.interrupted("x").continuation, Some(true));
    }

    #[test]
    fn verify_timeout_defaults_to_30s_and_zero_disables() {
        assert_eq!(parse_verify_timeout_secs(None), 30);
        assert_eq!(parse_verify_timeout_secs(Some("nope")), 30);
        assert_eq!(parse_verify_timeout_secs(Some(" 45 ")), 45);
        assert_eq!(parse_verify_timeout_secs(Some("0")), 0);
    }

    #[test]
    fn only_a_parked_handshake_counts_as_stale() {
        assert!(is_stale_handshake(&PasskeyError::Flow(
            "a passkey link is already in progress".into()
        )));
        assert!(!is_stale_handshake(&PasskeyError::Flow(
            "a passkey open is already in progress".into()
        )));
        assert!(!is_stale_handshake(&PasskeyError::InvalidOptions(
            "x".into()
        )));
    }

    #[test]
    fn assertion_round_trips_in_webauthn_json_shape() {
        let body: PasskeyAssertionRequest = serde_json::from_value(serde_json::json!({
            "id": "abc",
            "rawId": "AQID",
            "type": "public-key",
            "response": {
                "clientDataJSON": "e30",
                "authenticatorData": "AA",
                "signature": "AQ",
                "userHandle": null
            }
        }))
        .unwrap();
        let out = serde_json::to_value(&body).unwrap();
        assert_eq!(out["rawId"], "AQID");
        assert_eq!(out["type"], "public-key");
        assert_eq!(out["response"]["clientDataJSON"], "e30");
        assert_eq!(out["response"]["authenticatorData"], "AA");
    }
}
