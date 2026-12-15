//! Live call signaling, independent of the audio WebSocket.

use axum::{
    extract::{Path, State},
    response::sse::{Event, KeepAlive, Sse},
};
use futures::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use crate::error::ApiError;
use crate::state::{AppState, SessionState};

/// Only publish allowlisted signaling fields. Debug output from a call action
/// can contain sensitive transport information and is not a wire format.
pub(crate) fn publish(
    session: &SessionState,
    session_id: &str,
    from: &str,
    call_id: &str,
    action: &str,
    timestamp: Option<i64>,
) {
    if session.call_events.receiver_count() == 0 || call_id.is_empty() {
        return;
    }
    let now = chrono::Utc::now().timestamp();
    let timestamp = if action == "Offer" {
        let at = timestamp.unwrap_or(now);
        if now.saturating_sub(at) >= 30 || at > now + 5 {
            return;
        }
        at
    } else {
        now
    };
    let payload = serde_json::json!({
        "event": "incoming_call",
        "session_id": session_id,
        "timestamp": now,
        "data": {
            "from": from,
            "call_id": call_id,
            "action": action,
            "offline": false,
            "timestamp": timestamp,
        }
    });
    let _ = session.call_events.send(payload.to_string());
}

/// Subscribe before placing a test call. Offers are never replayed.
/// Accept with the supplied from and call_id, then attach using call_id only.
#[utoipa::path(
    get,
    security(("bearer_auth" = [])),
    path = "/api/v1/sessions/{session_id}/calls/events",
    tag = "calls",
    params(("session_id" = String, Path, description = "Linked session ID")),
    responses(
        (status = 200, description = "Live call signals", content_type = "text/event-stream", body = String),
        (status = 401, description = "Missing or invalid token"),
        (status = 403, description = "Session outside token scope"),
        (status = 503, description = "Not connected")
    )
)]
pub async fn call_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let session = state
        .get_session(&session_id)
        .ok_or(ApiError::NotConnected)?;
    if !session.is_alive() {
        return Err(ApiError::NotConnected);
    }
    let rx = session.call_events.subscribe();
    let stream = BroadcastStream::new(rx).map(|item| item.map(|s| Event::default().data(s)));
    let headers = [
        ("cache-control", "no-store, no-transform"),
        ("x-accel-buffering", "no"),
    ];
    Ok((headers, Sse::new(stream).keep_alive(KeepAlive::default())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_live_scoped_and_minimal() {
        let a = SessionState::new(String::new());
        let b = SessionState::new(String::new());
        let peer = "18095550100@s.whatsapp.net";
        publish(&a, "a", peer, "old", "Offer", None);
        let mut first = a.call_events.subscribe();
        let mut other = b.call_events.subscribe();
        publish(&a, "a", peer, "stale", "Offer", Some(1));
        publish(&a, "a", peer, "", "Offer", None);
        for action in ["Offer", "Accept", "Terminate", "Reject", "Timeout"] {
            publish(&a, "a", peer, "id", action, None);
            let raw = first.try_recv().unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["event"], "incoming_call");
            assert_eq!(v["session_id"], "a");
            assert_eq!(v["data"]["call_id"], "id");
            assert_eq!(v["data"]["from"], peer);
            assert_eq!(v["data"]["action"], action);
            assert_eq!(v["data"]["offline"], false);
            assert_eq!(v["data"].as_object().unwrap().len(), 5);
        }
        assert!(first.try_recv().is_err());
        assert!(other.try_recv().is_err());
    }
}
