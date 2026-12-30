use serde::{Deserialize, Serialize};
use std::fmt;
use utoipa::ToSchema;

use crate::api::shared::webhooks::models::WebhookRequest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Disconnected,
    Connecting,
    WaitingForQr,
    WaitingForPairCode,
    /// The server asked for a WebAuthn passkey assertion before it will
    /// link this device. See `GET /sessions/{id}/passkey`.
    PasskeyRequired,
    /// The passkey was accepted and the pairing code is waiting for
    /// `POST /sessions/{id}/passkey/confirm`.
    PasskeyConfirmationRequired,
    Connected,
    LoggedIn,
}

impl fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionStatus::Disconnected => "disconnected",
            SessionStatus::Connecting => "connecting",
            SessionStatus::WaitingForQr => "waiting_for_qr",
            SessionStatus::WaitingForPairCode => "waiting_for_pair_code",
            SessionStatus::PasskeyRequired => "passkey_required",
            SessionStatus::PasskeyConfirmationRequired => "passkey_confirmation_required",
            SessionStatus::Connected => "connected",
            SessionStatus::LoggedIn => "logged_in",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "connecting" => SessionStatus::Connecting,
            "waiting_for_qr" => SessionStatus::WaitingForQr,
            "waiting_for_pair_code" => SessionStatus::WaitingForPairCode,
            "passkey_required" => SessionStatus::PasskeyRequired,
            "passkey_confirmation_required" => SessionStatus::PasskeyConfirmationRequired,
            "connected" => SessionStatus::Connected,
            "logged_in" => SessionStatus::LoggedIn,
            _ => SessionStatus::Disconnected,
        }
    }

    #[allow(dead_code)]
    pub fn is_connected(&self) -> bool {
        matches!(self, SessionStatus::LoggedIn | SessionStatus::Connected)
    }

    #[allow(dead_code)]
    pub fn is_connecting(&self) -> bool {
        matches!(
            self,
            SessionStatus::Connecting
                | SessionStatus::WaitingForQr
                | SessionStatus::WaitingForPairCode
                | SessionStatus::PasskeyRequired
                | SessionStatus::PasskeyConfirmationRequired
        )
    }

    #[allow(dead_code)]
    pub fn badge_class(&self) -> &'static str {
        match self {
            SessionStatus::LoggedIn | SessionStatus::Connected => "bg-success",
            SessionStatus::Connecting
            | SessionStatus::WaitingForQr
            | SessionStatus::WaitingForPairCode
            | SessionStatus::PasskeyRequired
            | SessionStatus::PasskeyConfirmationRequired => "bg-warning",
            SessionStatus::Disconnected => "bg-secondary",
        }
    }
}

/// Session information
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SessionInfo {
    /// Unique session ID
    pub id: String,
    /// Optional friendly name
    pub name: Option<String>,
    /// Phone number when logged in
    pub phone_number: Option<String>,
    /// WhatsApp display name
    pub push_name: Option<String>,
    /// Current status
    pub status: SessionStatus,
    /// Creation timestamp
    pub created_at: i64,
    /// Last update timestamp
    pub updated_at: i64,
    /// Last successful connection timestamp
    pub last_connected_at: Option<i64>,
    /// Whether session is authenticated
    pub is_logged_in: bool,
    /// `whatsapp_web` (default, unofficial multi-device protocol) or
    /// `whatsapp_cloud` (Meta's official Cloud API, set via
    /// `POST /sessions/{id}/cloud/connect`).
    #[serde(default = "default_provider")]
    pub provider: String,
    /// Cloud API WhatsApp Business Account ID, set only on `whatsapp_cloud`
    /// sessions.
    #[serde(default)]
    pub cloud_waba_id: Option<String>,
    /// Cloud API phone number ID, set only on `whatsapp_cloud` sessions.
    #[serde(default)]
    pub cloud_phone_number_id: Option<String>,
    /// Cloud API Meta Business ID, set only on `whatsapp_cloud` sessions.
    #[serde(default)]
    pub cloud_business_id: Option<String>,
    /// Cloud API app ID, set only on `whatsapp_cloud` sessions.
    #[serde(default)]
    pub cloud_app_id: Option<String>,
}

fn default_provider() -> String {
    "whatsapp_web".to_string()
}

/// Request to create a new session
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSessionRequest {
    /// Optional custom session ID (auto-generated if not provided)
    #[schema(example = "my-session-1")]
    pub id: Option<String>,
    /// Optional friendly name for the session
    #[schema(example = "Business Account")]
    pub name: Option<String>,
    /// When true and `id` already exists, re-scan the SAME session slot
    /// instead of failing with 409: the existing session keeps its ID,
    /// storage, webhooks, and DB row, and a fresh QR/pair connect is
    /// started on it (same behavior as `POST /sessions/{id}/connect`).
    /// This gives consumers a stable `session_id` across re-pairs
    /// instead of fragmenting state over newly minted IDs. Ignored
    /// webhook/name fields on reuse — update those via their own
    /// endpoints. Has no effect when the ID does not exist yet.
    #[serde(default)]
    pub reuse: Option<bool>,
    /// Optional webhook configuration (session will auto-connect after creation)
    pub webhook: Option<WebhookRequest>,
    /// Optional device props override applied to the auto-spawned QR connect.
    /// Only honored on the first pair — subsequent connects reuse persisted props.
    pub device: Option<DevicePropsRequest>,
    /// Optional HTTP CONNECT proxy for this session, stored before its
    /// first connection. Same format and rules as
    /// `PUT /sessions/{id}/settings/proxy`. With `reuse` it must match the
    /// proxy the session already has.
    #[schema(example = "http://user:password@203.0.113.10:8080")]
    pub proxy: Option<String>,
}

/// Body of `PUT /sessions/{id}/settings/proxy`.
#[derive(Deserialize, ToSchema)]
pub struct SetSessionProxyRequest {
    /// `http://[user:password@]host:port`. Credentials are sent as written;
    /// percent-encoding is not supported.
    #[schema(example = "http://user:password@203.0.113.10:8080")]
    pub url: String,
}

/// Whether a session's proxy is working, judged by its WhatsApp connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProxyState {
    /// Not enough connections yet to tell.
    #[default]
    Unknown,
    /// The last connection reached WhatsApp through the proxy.
    Up,
    /// Several connections in a row failed. The session keeps retrying
    /// through the same proxy and never connects without it.
    Down,
}

/// A session's proxy and its health. The password is never returned.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionProxyStatus {
    /// The proxy URL with the password masked.
    #[schema(example = "http://user:***@203.0.113.10:8080")]
    pub url: String,
    pub state: ProxyState,
    /// Failed connections since the last one that worked.
    pub consecutive_failures: u32,
    /// Error of the most recent failed connection.
    pub last_error: Option<String>,
    /// Unix seconds since when the proxy is considered down.
    pub down_since: Option<i64>,
}

/// Response of the `settings/proxy` endpoints.
#[derive(Debug, Serialize, ToSchema)]
pub struct SessionProxyResponse {
    /// `null` when the session connects directly (the default).
    pub proxy: Option<SessionProxyStatus>,
}

/// Response after creating a session
#[derive(Debug, Serialize, ToSchema)]
pub struct CreateSessionResponse {
    /// Session information
    pub session: SessionInfo,
}

/// Response with list of sessions
#[derive(Debug, Serialize, ToSchema)]
pub struct SessionListResponse {
    /// List of sessions
    pub sessions: Vec<SessionInfo>,
    /// Total count
    pub total: usize,
}

/// Optional per-session device identity override. Only honored on the
/// FIRST pair (connect/pair endpoints) — subsequent connects reuse the
/// props stored by whatsapp-rust at pairing time.
#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct DevicePropsRequest {
    /// OS string shown in WhatsApp Linked Devices (e.g. "Windows", "Mac OS X")
    #[schema(example = "Windows")]
    pub os: Option<String>,
    /// Platform: desktop, uwp, chrome, firefox, edge, safari, opera, ie,
    /// ipad, android_phone, android_tablet, ios_phone
    #[schema(example = "desktop")]
    pub platform: Option<String>,
    /// Dotted app version (e.g. "2.3000.1023902713"). Omit to use lib default.
    #[schema(example = "2.3000.1023902713")]
    pub version: Option<String>,
}

/// Request to start QR connect with optional device override
#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct ConnectRequest {
    /// Optional per-session device props override (first-pair only)
    pub device: Option<DevicePropsRequest>,
}

/// Request to connect with pair code
#[derive(Debug, Deserialize, ToSchema)]
pub struct PairCodeRequest {
    /// Phone number in international format
    #[schema(example = "+1-555-123-4567")]
    pub phone_number: String,
    /// Whether to show push notification on phone
    #[serde(default)]
    pub show_push_notification: bool,
    /// Optional per-session device props override (first-pair only)
    pub device: Option<DevicePropsRequest>,
}

/// Response with pair code
#[derive(Debug, Serialize, ToSchema)]
pub struct PairCodeResponse {
    /// 8-character pairing code
    pub code: String,
    /// Timeout in seconds
    pub timeout_seconds: u64,
}

/// QR code response
#[derive(Debug, Serialize, ToSchema)]
pub struct QrCodeResponse {
    /// QR code data (can be rendered as QR code image)
    pub qr_codes: Vec<String>,
    /// Timeout in seconds before QR code expires
    pub timeout_seconds: u64,
    /// Current session status
    pub status: SessionStatus,
}

/// Stage of a SHORTCAKE_PASSKEY link, as reported by
/// `GET /sessions/{id}/passkey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PasskeyStage {
    /// No passkey step is pending.
    None,
    /// Waiting for the WebAuthn assertion (`POST /sessions/{id}/passkey`).
    AwaitingResponse,
    /// The assertion was sent; waiting for the server to answer.
    Verifying,
    /// Waiting for `POST /sessions/{id}/passkey/confirm`.
    AwaitingConfirmation,
    /// The last passkey attempt failed; see `error`. A new server request
    /// moves the stage back to `awaiting_response`.
    Failed,
}

/// Pending passkey state of a session. Fields that do not apply to the
/// current `status` are `null`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PasskeyStateResponse {
    pub status: PasskeyStage,
    /// Relying-party id from the request options, e.g. `web.whatsapp.com`.
    pub rp_id: Option<String>,
    /// The server's `PublicKeyCredentialRequestOptions`, verbatim. Hand it
    /// to `navigator.credentials.get({ publicKey })` after decoding the
    /// base64url `challenge` and `allowCredentials[].id` fields. The call
    /// must run on an origin allowed for `rp_id` (a page on
    /// `https://web.whatsapp.com`), because browsers refuse an assertion
    /// for another site's relying party.
    pub request_options_json: Option<String>,
    /// Pairing code to compare with the phone, during
    /// `awaiting_confirmation`.
    pub code: Option<String>,
    /// `true` when continuity was already proven by a previous link, so
    /// the code need not be shown. waxum then confirms by itself.
    pub skip_handoff_ux: Option<bool>,
    /// Error of the last failed attempt, during `failed`.
    pub error: Option<String>,
    /// Whether that failure happened in the verification stage rather
    /// than on the initial request.
    pub continuation: Option<bool>,
}

impl PasskeyStateResponse {
    pub fn none() -> Self {
        Self {
            status: PasskeyStage::None,
            rp_id: None,
            request_options_json: None,
            code: None,
            skip_handoff_ux: None,
            error: None,
            continuation: None,
        }
    }

    /// State for a fresh `PairPasskeyRequest`. `rp_id` is read from the
    /// options and stays `null` when they omit it or fail to parse.
    pub fn awaiting_response(request_options_json: &str) -> Self {
        let rp_id = serde_json::from_str::<serde_json::Value>(request_options_json)
            .ok()
            .and_then(|v| v.get("rpId").and_then(|r| r.as_str()).map(str::to_owned));
        Self {
            status: PasskeyStage::AwaitingResponse,
            rp_id,
            request_options_json: Some(request_options_json.to_owned()),
            ..Self::none()
        }
    }

    pub fn awaiting_confirmation(rp_id: Option<String>, code: &str, skip_handoff_ux: bool) -> Self {
        Self {
            status: PasskeyStage::AwaitingConfirmation,
            rp_id,
            code: Some(code.to_owned()),
            skip_handoff_ux: Some(skip_handoff_ux),
            ..Self::none()
        }
    }

    pub fn failed(rp_id: Option<String>, error: &str, continuation: bool) -> Self {
        Self {
            status: PasskeyStage::Failed,
            rp_id,
            error: Some(error.to_owned()),
            continuation: Some(continuation),
            ..Self::none()
        }
    }

    /// Whether a step is in flight: an assertion is awaited or being
    /// verified, or a pairing code is waiting for confirmation.
    pub fn is_pending(&self) -> bool {
        matches!(
            self.status,
            PasskeyStage::AwaitingResponse
                | PasskeyStage::Verifying
                | PasskeyStage::AwaitingConfirmation
        )
    }

    /// The `failed` state for a step that was cut short, keeping the
    /// relying party. `continuation` is set once the assertion had been
    /// sent.
    pub fn interrupted(&self, error: &str) -> Self {
        Self::failed(
            self.rp_id.clone(),
            error,
            self.status != PasskeyStage::AwaitingResponse,
        )
    }
}

/// Inner `response` object of a WebAuthn `PublicKeyCredential` assertion.
/// Every binary field is base64url, as `PublicKeyCredential.toJSON()`
/// produces it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PasskeyAssertionResponse {
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    #[serde(rename = "authenticatorData")]
    pub authenticator_data: String,
    pub signature: String,
    #[serde(rename = "userHandle", default)]
    pub user_handle: Option<String>,
}

/// A WebAuthn assertion, in the JSON shape of
/// `PublicKeyCredential.toJSON()`. Forwarded to WhatsApp as-is.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PasskeyAssertionRequest {
    pub id: String,
    /// Credential id, base64url.
    #[serde(rename = "rawId")]
    pub raw_id: String,
    /// Always `public-key`.
    #[serde(rename = "type")]
    pub credential_type: String,
    pub response: PasskeyAssertionResponse,
}

/// Pair-flow telemetry — surfaced through /status so the backend can
/// render meaningful progress instead of polling /qr blindly.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct PairStatus {
    pub last_qr_at: Option<i64>,
    pub last_pair_code_at: Option<i64>,
    pub pair_code_expires_at: Option<i64>,
    pub last_error: Option<String>,
    pub attempts: u32,
}

/// Session status response
#[derive(Debug, Serialize, ToSchema)]
pub struct SessionStatusResponse {
    /// Current status
    pub status: SessionStatus,
    /// Whether logged in
    pub is_logged_in: bool,
    /// Whether the underlying socket is currently connected. Distinct
    /// from `is_logged_in`: a cached `logged_in` status can outlive a
    /// dead socket ("limbo"), and a live socket can precede login
    /// during QR/pair flows.
    pub socket_alive: bool,
    /// Whether the session is paused (`POST /sessions/{id}/pause`): the
    /// client deliberately keeps no connection open until resumed.
    /// `false` when there is no live client in this process.
    pub paused: bool,
    /// Phone number if available
    pub phone_number: Option<String>,
    /// Display name if available
    pub push_name: Option<String>,
    /// Pair flow telemetry (always present, fields may be null)
    pub pair: PairStatus,
    /// Finer-grained connection state from the underlying client's own
    /// `reachability()`, distinct from `status`/`socket_alive`: one of
    /// `reachable`, `reconnecting`, `paused`, `unsupervised` or `finished`.
    /// `null` when there is no live client in this process at all (the
    /// coarse `status`/`is_logged_in` above already cover that case).
    pub reachability: Option<String>,
    /// The session's proxy and whether it works; `null` without one. A
    /// session whose proxy is down keeps `status: connecting`.
    pub proxy: Option<SessionProxyStatus>,
    /// Where inbound traffic stops, for "connected but no webhooks"
    /// reports: compare `last_data_received_at` (the socket), the client's
    /// `messages_received` (decrypted), `messages_forwarded` (reached
    /// waxum's webhook fan-out) and each webhook's health.
    pub diagnostics: SessionDiagnostics,
}

/// Counters behind [`SessionStatusResponse::diagnostics`]. The `client_*`
/// fields come from the whatsapp-rust client and are `null` when no client
/// is running in this process; they reset whenever the client is rebuilt.
#[derive(Debug, Default, Serialize, ToSchema)]
pub struct SessionDiagnostics {
    /// Unix seconds when data last arrived on the socket.
    pub last_data_received_at: Option<i64>,
    /// Frames received on the socket.
    pub client_frames_received: Option<u64>,
    /// Messages the client decrypted and dispatched.
    pub client_messages_received: Option<u64>,
    /// Decrypted messages the client did not dispatch because the same
    /// message already had been.
    pub client_messages_suppressed_duplicate: Option<u64>,
    /// Events the client shed because a consumer could not keep up.
    pub client_events_dropped: Option<u64>,
    /// Reconnects started by the client's auto-reconnect loop.
    pub client_reconnects: Option<u64>,
    /// Consecutive failed reconnects (resets on success).
    pub client_reconnect_errors: Option<u32>,
    /// `message` events waxum handed to webhooks/NATS/SSE since this
    /// process started.
    pub messages_forwarded: u64,
    /// Unix seconds of the last `message` event handed to webhooks.
    pub last_message_forwarded_at: Option<i64>,
    /// Every webhook registered on this session.
    pub webhooks: Vec<WebhookHealth>,
    /// New outgoing chats started through waxum, by rolling window. See
    /// `GET .../settings/new-chat-limit` for the limit and past incidents.
    pub new_chats: crate::api::shared::new_chats::handlers::NewChatCounts,
}

/// Delivery health of one webhook, as seen by the fan-out.
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookHealth {
    pub id: String,
    pub url: String,
    /// `false` only when a caller disabled it. waxum never disables a
    /// webhook on its own (it did, permanently, up to 0.13.6).
    pub enabled: bool,
    /// Whether this webhook's event filter includes `message`.
    pub receives_messages: bool,
    /// `true` while deliveries to this URL are suspended after repeated
    /// failures. The webhook stays registered and is retried.
    pub circuit_open: bool,
    /// Consecutive failed deliveries to this URL.
    pub consecutive_failures: u32,
    /// Seconds until the next delivery attempt, while suspended.
    pub retry_in_seconds: Option<u64>,
    /// Error of the most recent failed delivery.
    pub last_error: Option<String>,
    /// Events not attempted while suspended. The most recent ones are in
    /// the dead-letter queue (`GET .../webhooks/dlq`) and can be replayed.
    pub skipped_while_suspended: u64,
}

/// Device information
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DeviceInfo {
    /// Device ID
    pub device_id: Option<u32>,
    /// Phone number JID
    pub phone_number: Option<String>,
    /// Linked ID
    pub lid: Option<String>,
    /// Push name
    pub push_name: Option<String>,
}
