use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebhookConfig {
    pub url: String,

    pub events: Vec<WebhookEvent>,

    pub secret: Option<String>,

    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WebhookEvent {
    All,

    Message,

    Receipt,

    Presence,

    ChatPresence,

    GroupUpdate,

    JoinedGroup,

    QrCode,

    PairCode,

    Connected,

    Disconnected,

    LoggedOut,

    /// Server-side account lock (WA Web 403 / REASON_LOCKED). Emitted
    /// instead of `logged_out` when the logout reason is a lock; the
    /// payload carries the applied cooldown so operators can surface
    /// "account locked, cool down" instead of a generic offline state.
    AccountLocked,

    PictureUpdate,

    UserAboutUpdate,

    PushNameUpdate,

    ContactUpdate,

    DeviceListUpdate,

    PinUpdate,

    MuteUpdate,

    ArchiveUpdate,

    MarkChatAsRead,

    UndecryptableMessage,

    ClientOutdated,

    OfflineSyncPreview,

    OfflineSyncCompleted,

    ScheduledSent,

    ScheduledFailed,

    BlastProgress,

    BlastCompleted,

    /// A call-history record synced from the primary device
    /// (upstream `Event::CallLogSync`).
    CallLogSync,

    /// A server-side stream error stanza (e.g. a 429 rate limit), surfaced
    /// as upstream `Event::StreamError`.
    StreamError,

    /// An inbound `<enc>` payload that produced no plaintext, with the
    /// reason. Upstream only emits this while the gateway holds the
    /// enc-decrypt-failed forwarding lease, which it acquires for every
    /// connected client.
    EncDecryptFailed,

    /// The session's proxy stopped working. The session keeps retrying
    /// through it and does not connect directly.
    ProxyDown,

    /// A proxy that was down carries the WhatsApp connection again.
    ProxyUp,
}

impl WebhookEvent {
    pub fn matches(&self, event: &str) -> bool {
        match self {
            WebhookEvent::All => true,
            WebhookEvent::Message => event == "message",
            WebhookEvent::Receipt => event == "receipt",
            WebhookEvent::Presence => event == "presence",
            WebhookEvent::ChatPresence => event == "chat_presence",
            WebhookEvent::GroupUpdate => event == "group_update",
            WebhookEvent::JoinedGroup => event == "joined_group",
            WebhookEvent::QrCode => event == "qr_code",
            WebhookEvent::PairCode => event == "pair_code",
            WebhookEvent::Connected => event == "connected",
            WebhookEvent::Disconnected => event == "disconnected",
            WebhookEvent::LoggedOut => event == "logged_out",
            WebhookEvent::AccountLocked => event == "account_locked",
            WebhookEvent::PictureUpdate => event == "picture_update",
            WebhookEvent::UserAboutUpdate => event == "user_about_update",
            WebhookEvent::PushNameUpdate => event == "push_name_update",
            WebhookEvent::ContactUpdate => event == "contact_update",
            WebhookEvent::DeviceListUpdate => event == "device_list_update",
            WebhookEvent::PinUpdate => event == "pin_update",
            WebhookEvent::MuteUpdate => event == "mute_update",
            WebhookEvent::ArchiveUpdate => event == "archive_update",
            WebhookEvent::MarkChatAsRead => event == "mark_chat_as_read",
            WebhookEvent::UndecryptableMessage => event == "undecryptable_message",
            WebhookEvent::ClientOutdated => event == "client_outdated",
            WebhookEvent::OfflineSyncPreview => event == "offline_sync_preview",
            WebhookEvent::OfflineSyncCompleted => event == "offline_sync_completed",
            WebhookEvent::ScheduledSent => event == "scheduled_sent",
            WebhookEvent::ScheduledFailed => event == "scheduled_failed",
            WebhookEvent::BlastProgress => event == "blast_progress",
            WebhookEvent::BlastCompleted => event == "blast_completed",
            WebhookEvent::CallLogSync => event == "call_log_sync",
            WebhookEvent::StreamError => event == "stream_error",
            WebhookEvent::EncDecryptFailed => event == "enc_decrypt_failed",
            WebhookEvent::ProxyDown => event == "proxy_down",
            WebhookEvent::ProxyUp => event == "proxy_up",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            WebhookEvent::All => "all",
            WebhookEvent::Message => "message",
            WebhookEvent::Receipt => "receipt",
            WebhookEvent::Presence => "presence",
            WebhookEvent::ChatPresence => "chat_presence",
            WebhookEvent::GroupUpdate => "group_update",
            WebhookEvent::JoinedGroup => "joined_group",
            WebhookEvent::QrCode => "qr_code",
            WebhookEvent::PairCode => "pair_code",
            WebhookEvent::Connected => "connected",
            WebhookEvent::Disconnected => "disconnected",
            WebhookEvent::LoggedOut => "logged_out",
            WebhookEvent::AccountLocked => "account_locked",
            WebhookEvent::PictureUpdate => "picture_update",
            WebhookEvent::UserAboutUpdate => "user_about_update",
            WebhookEvent::PushNameUpdate => "push_name_update",
            WebhookEvent::ContactUpdate => "contact_update",
            WebhookEvent::DeviceListUpdate => "device_list_update",
            WebhookEvent::PinUpdate => "pin_update",
            WebhookEvent::MuteUpdate => "mute_update",
            WebhookEvent::ArchiveUpdate => "archive_update",
            WebhookEvent::MarkChatAsRead => "mark_chat_as_read",
            WebhookEvent::UndecryptableMessage => "undecryptable_message",
            WebhookEvent::ClientOutdated => "client_outdated",
            WebhookEvent::OfflineSyncPreview => "offline_sync_preview",
            WebhookEvent::OfflineSyncCompleted => "offline_sync_completed",
            WebhookEvent::ScheduledSent => "scheduled_sent",
            WebhookEvent::ScheduledFailed => "scheduled_failed",
            WebhookEvent::BlastProgress => "blast_progress",
            WebhookEvent::BlastCompleted => "blast_completed",
            WebhookEvent::CallLogSync => "call_log_sync",
            WebhookEvent::StreamError => "stream_error",
            WebhookEvent::EncDecryptFailed => "enc_decrypt_failed",
            WebhookEvent::ProxyDown => "proxy_down",
            WebhookEvent::ProxyUp => "proxy_up",
        }
    }

    /// Parse from string
    #[allow(dead_code)]
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "all" => Some(WebhookEvent::All),
            "message" => Some(WebhookEvent::Message),
            "receipt" => Some(WebhookEvent::Receipt),
            "presence" => Some(WebhookEvent::Presence),
            "chat_presence" => Some(WebhookEvent::ChatPresence),
            "group_update" => Some(WebhookEvent::GroupUpdate),
            "joined_group" => Some(WebhookEvent::JoinedGroup),
            "qr_code" => Some(WebhookEvent::QrCode),
            "pair_code" => Some(WebhookEvent::PairCode),
            "connected" => Some(WebhookEvent::Connected),
            "disconnected" => Some(WebhookEvent::Disconnected),
            "logged_out" => Some(WebhookEvent::LoggedOut),
            "account_locked" => Some(WebhookEvent::AccountLocked),
            "picture_update" => Some(WebhookEvent::PictureUpdate),
            "user_about_update" => Some(WebhookEvent::UserAboutUpdate),
            "push_name_update" => Some(WebhookEvent::PushNameUpdate),
            "contact_update" => Some(WebhookEvent::ContactUpdate),
            "device_list_update" => Some(WebhookEvent::DeviceListUpdate),
            "pin_update" => Some(WebhookEvent::PinUpdate),
            "mute_update" => Some(WebhookEvent::MuteUpdate),
            "archive_update" => Some(WebhookEvent::ArchiveUpdate),
            "mark_chat_as_read" => Some(WebhookEvent::MarkChatAsRead),
            "undecryptable_message" => Some(WebhookEvent::UndecryptableMessage),
            "client_outdated" => Some(WebhookEvent::ClientOutdated),
            "offline_sync_preview" => Some(WebhookEvent::OfflineSyncPreview),
            "offline_sync_completed" => Some(WebhookEvent::OfflineSyncCompleted),
            "scheduled_sent" => Some(WebhookEvent::ScheduledSent),
            "scheduled_failed" => Some(WebhookEvent::ScheduledFailed),
            "blast_progress" => Some(WebhookEvent::BlastProgress),
            "blast_completed" => Some(WebhookEvent::BlastCompleted),
            "call_log_sync" => Some(WebhookEvent::CallLogSync),
            "stream_error" => Some(WebhookEvent::StreamError),
            "enc_decrypt_failed" => Some(WebhookEvent::EncDecryptFailed),
            "proxy_down" => Some(WebhookEvent::ProxyDown),
            "proxy_up" => Some(WebhookEvent::ProxyUp),
            _ => None,
        }
    }
}

/// Request to register a webhook
#[derive(Debug, Deserialize, ToSchema)]
pub struct RegisterWebhookRequest {
    /// Webhook URL
    #[schema(example = "https://example.com/webhook")]
    pub url: String,
    /// Events to subscribe to
    pub events: Vec<WebhookEvent>,
    /// Optional secret for signature verification
    pub secret: Option<String>,
}

/// Webhook configuration for session creation
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct WebhookRequest {
    /// Webhook URL
    #[schema(example = "https://example.com/webhook")]
    pub url: String,
    /// Events to subscribe to (defaults to all if not provided)
    #[serde(default = "default_events")]
    pub events: Vec<WebhookEvent>,
    /// Optional secret for HMAC signature verification
    pub secret: Option<String>,
}

fn default_events() -> Vec<WebhookEvent> {
    vec![WebhookEvent::All]
}

/// A webhook config bundled with its runtime ID so clients can call the
/// `DELETE /webhooks/{webhook_id}` endpoint.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookConfigWithId {
    pub id: String,
    pub url: String,
    pub events: Vec<WebhookEvent>,
    pub secret: Option<String>,
    pub enabled: bool,
}

impl From<(String, WebhookConfig)> for WebhookConfigWithId {
    fn from((id, cfg): (String, WebhookConfig)) -> Self {
        Self {
            id,
            url: cfg.url,
            events: cfg.events,
            secret: cfg.secret,
            enabled: cfg.enabled,
        }
    }
}

/// Response with list of webhooks
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookListResponse {
    /// List of webhooks, each with its ID so clients can DELETE by ID.
    pub webhooks: Vec<WebhookConfigWithId>,
    /// Total count
    pub count: usize,
}

/// A webhook delivery that exhausted every retry attempt and was parked
/// for manual replay. Lives in a bounded per-session in-memory ring (see
/// `WEBHOOK_DLQ_CAPACITY`) — the queue is lost on restart.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookDlqEntry {
    /// DLQ entry ID, used by the replay endpoint.
    pub id: String,
    pub session_id: String,
    pub webhook_url: String,
    /// Event name that was being delivered (e.g. `message`).
    pub event: String,
    /// Raw JSON body, stored verbatim so replay re-delivers (and
    /// re-signs) exactly what the consumer missed.
    pub payload: String,
    /// HMAC secret captured at failure time so replay signs identically
    /// even if the webhook was re-registered with a different secret in
    /// the meantime. Never leaves the process — skipped on serialize.
    #[serde(skip)]
    pub secret: Option<String>,
    /// Error of the final attempt (HTTP status or transport error).
    pub last_error: String,
    /// How many delivery attempts were made before giving up.
    pub attempts: usize,
    /// Unix timestamp of the final failed attempt.
    pub failed_at: i64,
}

/// Response with the session's dead-lettered webhook deliveries
/// (newest first).
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDlqListResponse {
    pub entries: Vec<WebhookDlqEntry>,
    /// Total count
    pub count: usize,
}
