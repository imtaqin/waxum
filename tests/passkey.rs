//! Contract tests for `/api/v1/sessions/{id}/passkey*` (SHORTCAKE_PASSKEY
//! linking). No WhatsApp client runs here, so these cover the pending-state
//! read, the stage guards and request validation, not a real link.
mod common;

use axum::http::{Method, StatusCode};
use common::{call, req_get, req_json, Harness, TEST_TOKEN};
use serde_json::{json, Value};
use waxum::api::shared::sessions::models::{PasskeyStateResponse, SessionStatus};

async fn create_session(h: &Harness, id: &str) {
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions",
            Some(TEST_TOKEN),
            json!({ "id": id }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

fn assertion() -> Value {
    json!({
        "id": "Y3JlZA",
        "rawId": "Y3JlZA",
        "type": "public-key",
        "response": {
            "clientDataJSON": "e30",
            "authenticatorData": "AA",
            "signature": "AQ",
            "userHandle": null
        }
    })
}

#[tokio::test]
async fn passkey_state_is_none_before_any_request() {
    let h = Harness::new().await;
    create_session(&h, "pk-none").await;
    let (status, body) = call(
        &h.app,
        req_get("/api/v1/sessions/pk-none/passkey", Some(TEST_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "none");
    assert!(body["request_options_json"].is_null());
}

#[tokio::test]
async fn passkey_routes_404_on_unknown_session() {
    let h = Harness::new().await;
    let (status, _) = call(
        &h.app,
        req_get("/api/v1/sessions/missing/passkey", Some(TEST_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/missing/passkey",
            Some(TEST_TOKEN),
            assertion(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pending_request_is_served_verbatim_with_status() {
    let h = Harness::new().await;
    create_session(&h, "pk-req").await;
    let options = r#"{"challenge":"YWJj","rpId":"web.whatsapp.com","userVerification":"required"}"#;
    let runtime = h.state.get_or_create_session("pk-req", "/tmp/pk-req");
    runtime.set_passkey(PasskeyStateResponse::awaiting_response(options));
    runtime.set_status(SessionStatus::PasskeyRequired);

    let (status, body) = call(
        &h.app,
        req_get("/api/v1/sessions/pk-req/passkey", Some(TEST_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "awaiting_response");
    assert_eq!(body["rp_id"], "web.whatsapp.com");
    assert_eq!(body["request_options_json"], options);

    let (status, body) = call(
        &h.app,
        req_get("/api/v1/sessions/pk-req/status", Some(TEST_TOKEN)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "passkey_required");
}

#[tokio::test]
async fn submit_rejects_malformed_assertions() {
    let h = Harness::new().await;
    create_session(&h, "pk-bad").await;

    let mut wrong_type = assertion();
    wrong_type["type"] = json!("password");
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/pk-bad/passkey",
            Some(TEST_TOKEN),
            wrong_type,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut bad_id = assertion();
    bad_id["rawId"] = json!("not base64!");
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/pk-bad/passkey",
            Some(TEST_TOKEN),
            bad_id,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn submit_and_confirm_need_a_live_client() {
    let h = Harness::new().await;
    create_session(&h, "pk-idle").await;
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/pk-idle/passkey",
            Some(TEST_TOKEN),
            assertion(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(
        &h.app,
        req_json(
            Method::POST,
            "/api/v1/sessions/pk-idle/passkey/confirm",
            Some(TEST_TOKEN),
            json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}
