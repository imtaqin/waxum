//! WebSocket bridge between a session and an agent's WhatsApp channel.
//!
//! The client dials the socket and both sides exchange one JSON object per
//! text frame. The bridge pushes every inbound message that has text:
//!
//! ```json
//! {"type":"message","from":"628...@s.whatsapp.net","chat":"628...@s.whatsapp.net",
//!  "content":"hi","id":"3EB0...","from_name":"Budi"}
//! ```
//!
//! and sends whatever the client writes back:
//!
//! ```json
//! {"type":"message","to":"628...@s.whatsapp.net","content":"hello"}
//! ```
//!
//! Frames of another `type` are ignored in both directions, which is what
//! these clients do themselves. A send that fails is answered with an
//! `error` frame instead of closing the socket.
//!
//! Such clients cannot set an `Authorization` header, so this one route
//! also accepts the bearer token as a `token` query parameter (see
//! [`crate::middleware::jwt`]).

use axum::{
    extract::{
        ws::{Message as WsMessage, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    response::Response,
};
use futures::{sink::SinkExt, stream::StreamExt};
use tokio::sync::broadcast::error::RecvError;

use super::models::{BridgeErrorFrame, BridgeInboundFrame, BridgeOutboundFrame};
use crate::api::shared::messages::handlers::execute_text;
use crate::api::shared::messages::models::SendTextRequest;
use crate::error::ApiError;
use crate::state::AppState;

/// Messaging bridge for agents that speak the WhatsApp WebSocket bridge
/// protocol (PicoClaw `bridge_url` and compatible clients).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{session_id}/bridge/ws",
    tag = "bridge",
    params(
        ("session_id" = String, Path, description = "Session ID"),
        ("token" = Option<String>, Query, description = "Bearer token, for clients that cannot send an `Authorization` header")
    ),
    responses(
        (status = 101, description = "WebSocket upgraded; inbound messages arrive as `message` frames"),
        (status = 404, description = "Session not found")
    )
)]
pub async fn bridge_ws(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let runtime = state
        .get_session(&session_id)
        .ok_or_else(|| ApiError::SessionNotFound(session_id.clone()))?;
    let events = runtime.subscribe_events();
    Ok(ws.on_upgrade(move |socket| drive_bridge(state, session_id, events, socket)))
}

async fn drive_bridge(
    state: AppState,
    session_id: String,
    mut events: tokio::sync::broadcast::Receiver<String>,
    socket: WebSocket,
) {
    let (mut sink, mut stream) = socket.split();
    tracing::info!(session_id = %session_id, "bridge client connected");

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(payload) => {
                    let Some(frame) = inbound_frame(&payload) else { continue };
                    let Ok(text) = serde_json::to_string(&frame) else { continue };
                    if sink.send(WsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(session_id = %session_id, missed, "bridge client fell behind; events skipped");
                }
                Err(RecvError::Closed) => break,
            },
            incoming = stream.next() => match incoming {
                Some(Ok(WsMessage::Text(text))) => {
                    if let Some(error) = deliver(&state, &session_id, text.as_str()).await {
                        let Ok(text) = serde_json::to_string(&error) else { continue };
                        if sink.send(WsMessage::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    tracing::info!(session_id = %session_id, "bridge client disconnected");
}

/// Sends one outbound frame. `None` when it was sent or was not a frame to
/// act on; the error frame to return otherwise.
async fn deliver(state: &AppState, session_id: &str, raw: &str) -> Option<BridgeErrorFrame> {
    let frame: BridgeOutboundFrame = serde_json::from_str(raw).ok()?;
    if frame.r#type != "message" {
        return None;
    }
    let fail = |error: String| BridgeErrorFrame {
        r#type: "error",
        to: frame.to.clone(),
        error,
    };
    if frame.to.is_empty() || frame.content.is_empty() {
        return Some(fail("`to` and `content` are required".to_string()));
    }
    let request: SendTextRequest = match serde_json::from_value(
        serde_json::json!({ "to": frame.to, "text": frame.content }),
    ) {
        Ok(request) => request,
        Err(e) => return Some(fail(e.to_string())),
    };
    match execute_text(state, session_id, request).await {
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(session_id = %session_id, error = %e, "bridge send failed");
            Some(fail(e.to_string()))
        }
    }
}

/// Turns a session event payload into a bridge frame. Only messages from
/// someone else that carry text or a caption qualify; reactions, edits and
/// deletes are not chat turns and are left out.
fn inbound_frame(payload: &str) -> Option<BridgeInboundFrame> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    if value.get("event")?.as_str()? != "message" {
        return None;
    }
    let data = value.get("data")?;
    if data
        .get("is_from_me")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let kind = data
        .get("message_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if matches!(
        kind,
        "reaction" | "edit" | "revoke" | "poll_vote" | "unknown"
    ) {
        return None;
    }
    let field = |name: &str| {
        data.get(name)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let content = field("text").or_else(|| field("caption"))?;
    let chat = field("chat")?;
    let is_group = data
        .get("is_group")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let from = if is_group {
        field("from")?
    } else {
        chat.clone()
    };
    Some(BridgeInboundFrame {
        r#type: "message",
        from,
        chat,
        content,
        id: field("message_id").unwrap_or_default(),
        from_name: field("push_name"),
    })
}

#[cfg(test)]
mod tests {
    use super::inbound_frame;

    fn payload(data: serde_json::Value) -> String {
        serde_json::json!({ "event": "message", "data": data }).to_string()
    }

    #[test]
    fn a_direct_message_uses_the_chat_as_sender() {
        let frame = inbound_frame(&payload(serde_json::json!({
            "from": "628111:5@s.whatsapp.net",
            "chat": "628111@s.whatsapp.net",
            "message_id": "ABC",
            "message_type": "text",
            "text": "hi",
            "push_name": "Budi",
            "is_group": false,
            "is_from_me": false,
        })))
        .unwrap();
        assert_eq!(frame.from, frame.chat);
        assert_eq!(frame.content, "hi");
        assert_eq!(frame.id, "ABC");
        assert_eq!(frame.from_name.as_deref(), Some("Budi"));
    }

    #[test]
    fn a_group_message_keeps_sender_and_chat_apart() {
        let frame = inbound_frame(&payload(serde_json::json!({
            "from": "628111@s.whatsapp.net",
            "chat": "1203@g.us",
            "message_type": "image",
            "caption": "look",
            "is_group": true,
        })))
        .unwrap();
        assert_eq!(frame.from, "628111@s.whatsapp.net");
        assert_eq!(frame.chat, "1203@g.us");
        assert_eq!(frame.content, "look");
    }

    #[test]
    fn own_messages_and_non_chat_events_are_skipped() {
        assert!(inbound_frame(&payload(serde_json::json!({
            "chat": "628111@s.whatsapp.net", "message_type": "text", "text": "hi",
            "is_from_me": true,
        })))
        .is_none());
        assert!(inbound_frame(&payload(serde_json::json!({
            "chat": "628111@s.whatsapp.net", "message_type": "reaction", "text": "👍",
        })))
        .is_none());
        assert!(inbound_frame(&payload(serde_json::json!({
            "chat": "628111@s.whatsapp.net", "message_type": "sticker",
        })))
        .is_none());
        assert!(inbound_frame(r#"{"event":"receipt","data":{}}"#).is_none());
    }
}
