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
//!
//! What crosses the bridge is configurable from the environment (see
//! [`BridgeConfig`]): messages sent by the session itself are off by
//! default, an optional prefix allow-list narrows them (`@bot ...`), and an
//! ignore list keeps the agent's own replies from looping back.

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
use crate::state::{AppState, BridgeConfig};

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
    let bridge = state.bridge().clone();
    tracing::info!(session_id = %session_id, "bridge client connected");

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(payload) => {
                    let Some(frame) = inbound_frame(&payload, &bridge) else { continue };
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

/// Case-insensitive prefix match after trimming leading whitespace.
fn starts_with_any(content: &str, prefixes: &[String]) -> bool {
    let content = content.trim_start();
    prefixes.iter().any(|prefix| {
        let prefix = prefix.trim();
        !prefix.is_empty()
            && content
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Drops the `:<device>` part of a user JID: `628111:5@s.whatsapp.net` ->
/// `628111@s.whatsapp.net`. The device identifies one of the account's
/// sessions, not the account, and changes from message to message.
fn bare_jid(jid: &str) -> String {
    match jid.split_once('@') {
        Some((user, server)) => match user.split_once(':') {
            Some((user, _device)) => format!("{user}@{server}"),
            None => jid.to_string(),
        },
        None => jid.to_string(),
    }
}

/// Turns a session event payload into a bridge frame. Only chat messages
/// that carry text or a caption qualify (see [`BridgeConfig`] for which
/// ones): reactions, edits and deletes are not chat turns and are left out.
fn inbound_frame(payload: &str, bridge: &BridgeConfig) -> Option<BridgeInboundFrame> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    if value.get("event")?.as_str()? != "message" {
        return None;
    }
    let data = value.get("data")?;
    let from_me = data
        .get("is_from_me")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if from_me && !bridge.include_own_messages {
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
    if from_me
        && !bridge.own_prefixes.is_empty()
        && !starts_with_any(&content, &bridge.own_prefixes)
    {
        return None;
    }
    if starts_with_any(&content, &bridge.ignore_prefixes) {
        return None;
    }
    let is_reply = data.get("quoted_message_id").is_some_and(|v| !v.is_null());
    if bridge.ignore_replies && is_reply {
        return None;
    }
    let chat = field("chat")?;
    let is_group = data
        .get("is_group")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let from = if is_group || from_me {
        let from = field("from")?;
        if bridge.strip_device {
            bare_jid(&from)
        } else {
            from
        }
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
    use crate::state::BridgeConfig;

    fn payload(data: serde_json::Value) -> String {
        serde_json::json!({ "event": "message", "data": data }).to_string()
    }

    fn own_message(text: &str) -> String {
        payload(serde_json::json!({
            "from": "628111@s.whatsapp.net",
            "chat": "628111@s.whatsapp.net",
            "message_type": "text",
            "text": text,
            "is_from_me": true,
        }))
    }

    fn bridge(include_own: bool, own: &[&str], ignore: &[&str]) -> BridgeConfig {
        BridgeConfig {
            include_own_messages: include_own,
            own_prefixes: own.iter().map(|s| s.to_string()).collect(),
            ignore_prefixes: ignore.iter().map(|s| s.to_string()).collect(),
            ignore_replies: false,
            strip_device: true,
        }
    }

    #[test]
    fn a_direct_message_uses_the_chat_as_sender() {
        let frame = inbound_frame(
            &payload(serde_json::json!({
                "from": "628111:5@s.whatsapp.net",
                "chat": "628111@s.whatsapp.net",
                "message_id": "ABC",
                "message_type": "text",
                "text": "hi",
                "push_name": "Budi",
                "is_group": false,
                "is_from_me": false,
            })),
            &BridgeConfig::default(),
        )
        .unwrap();
        assert_eq!(frame.from, frame.chat);
        assert_eq!(frame.content, "hi");
        assert_eq!(frame.id, "ABC");
        assert_eq!(frame.from_name.as_deref(), Some("Budi"));
    }

    #[test]
    fn a_group_message_keeps_sender_and_chat_apart() {
        let frame = inbound_frame(
            &payload(serde_json::json!({
                "from": "628111@s.whatsapp.net",
                "chat": "1203@g.us",
                "message_type": "image",
                "caption": "look",
                "is_group": true,
            })),
            &BridgeConfig::default(),
        )
        .unwrap();
        assert_eq!(frame.from, "628111@s.whatsapp.net");
        assert_eq!(frame.chat, "1203@g.us");
        assert_eq!(frame.content, "look");
    }

    #[test]
    fn own_messages_and_non_chat_events_are_skipped() {
        assert!(inbound_frame(&own_message("hi"), &BridgeConfig::default()).is_none());
        assert!(inbound_frame(
            &payload(serde_json::json!({
                "chat": "628111@s.whatsapp.net", "message_type": "reaction", "text": "👍",
            })),
            &BridgeConfig::default(),
        )
        .is_none());
        assert!(inbound_frame(
            &payload(serde_json::json!({
                "chat": "628111@s.whatsapp.net", "message_type": "sticker",
            })),
            &BridgeConfig::default(),
        )
        .is_none());
        assert!(
            inbound_frame(r#"{"event":"receipt","data":{}}"#, &BridgeConfig::default()).is_none()
        );
    }

    #[test]
    fn own_messages_are_forwarded_when_enabled() {
        let frame = inbound_frame(&own_message("hello"), &bridge(true, &[], &[])).unwrap();
        assert_eq!(frame.content, "hello");
    }

    #[test]
    fn own_prefixes_narrow_own_messages_only() {
        let cfg = bridge(true, &["@bot", "/bot"], &[]);
        assert!(inbound_frame(&own_message("just chatting"), &cfg).is_none());
        assert!(inbound_frame(&own_message("@bot please do it"), &cfg).is_some());
        assert!(inbound_frame(&own_message("  /BOT do it"), &cfg).is_some());
        assert!(inbound_frame(
            &payload(serde_json::json!({
                "chat": "628111@s.whatsapp.net", "message_type": "text", "text": "just chatting",
            })),
            &cfg,
        )
        .is_some());
    }

    #[test]
    fn ignore_prefixes_drop_any_message() {
        let cfg = bridge(true, &[], &["[bot]"]);
        assert!(inbound_frame(&own_message("[bot] working on it"), &cfg).is_none());
        assert!(inbound_frame(
            &payload(serde_json::json!({
                "chat": "628111@s.whatsapp.net", "message_type": "text", "text": "[bot] hi",
            })),
            &cfg,
        )
        .is_none());
    }

    #[test]
    fn the_sender_device_suffix_is_dropped() {
        let frame = inbound_frame(
            &payload(serde_json::json!({
                "from": "628111:31@lid",
                "chat": "1203@g.us",
                "message_type": "text",
                "text": "@bot hi",
                "is_group": true,
                "is_from_me": true,
            })),
            &bridge(true, &[], &[]),
        )
        .unwrap();
        assert_eq!(frame.from, "628111@lid");
    }

    #[test]
    fn the_sender_device_suffix_is_kept_when_stripping_is_disabled() {
        let cfg = BridgeConfig {
            strip_device: false,
            ..bridge(true, &[], &[])
        };
        let frame = inbound_frame(
            &payload(serde_json::json!({
                "from": "628111:31@lid",
                "chat": "1203@g.us",
                "message_type": "text",
                "text": "@bot hi",
                "is_group": true,
                "is_from_me": true,
            })),
            &cfg,
        )
        .unwrap();
        assert_eq!(frame.from, "628111:31@lid");
    }

    #[test]
    fn an_own_direct_message_keeps_its_sender() {
        let frame = inbound_frame(
            &payload(serde_json::json!({
                "from": "628111@lid",
                "chat": "628999@lid",
                "message_type": "text",
                "text": "@bot hi",
                "is_group": false,
                "is_from_me": true,
            })),
            &bridge(true, &[], &[]),
        )
        .unwrap();
        assert_eq!(frame.from, "628111@lid");
        assert_eq!(frame.chat, "628999@lid");
    }

    #[test]
    fn ignore_replies_drops_quoted_messages() {
        let reply = payload(serde_json::json!({
            "chat": "628111@s.whatsapp.net",
            "message_type": "text",
            "text": "sure",
            "quoted_message_id": "ABC",
        }));
        assert!(inbound_frame(&reply, &BridgeConfig::default()).is_some());
        let cfg = BridgeConfig {
            ignore_replies: true,
            ..BridgeConfig::default()
        };
        assert!(inbound_frame(&reply, &cfg).is_none());
    }
}
