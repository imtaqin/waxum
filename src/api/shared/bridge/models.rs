//! Frames of the messaging bridge.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A frame the bridge client sends to deliver a text message.
#[derive(Debug, Deserialize, ToSchema)]
pub struct BridgeOutboundFrame {
    /// Only `message` is acted on; any other type is ignored.
    pub r#type: String,
    /// Recipient: a phone number or a JID (`...@s.whatsapp.net`, `...@g.us`).
    #[serde(default)]
    pub to: String,
    /// The text to send.
    #[serde(default)]
    pub content: String,
}

/// A frame the bridge sends for each message the session receives.
#[derive(Debug, Serialize, PartialEq, ToSchema)]
pub struct BridgeInboundFrame {
    /// Always `message`.
    pub r#type: &'static str,
    /// Who wrote it. Equal to `chat` in a direct chat.
    pub from: String,
    /// The chat it arrived in; differs from `from` only for a group.
    pub chat: String,
    /// The text, or the caption of a media message.
    pub content: String,
    /// WhatsApp message id.
    pub id: String,
    /// The sender's display name, when WhatsApp sent one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
}

/// A frame the bridge sends when an outbound frame could not be delivered.
#[derive(Debug, Serialize, ToSchema)]
pub struct BridgeErrorFrame {
    /// Always `error`.
    pub r#type: &'static str,
    /// The recipient of the frame that failed.
    pub to: String,
    /// Why it failed.
    pub error: String,
}
