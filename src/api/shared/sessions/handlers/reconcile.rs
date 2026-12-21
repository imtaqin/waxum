//! Keeps the stored session status in step with the live client.
//!
//! The client hands events to a bounded mailbox that drops the newest event
//! when full, so `Event::Connected` can be lost in the burst right after
//! pairing and leave the row at `waiting_for_qr` for a session that works.
//! The client's own login state cannot be dropped that way, so it is checked
//! on a timer for as long as the client is the installed one (#199).

use crate::api::shared::sessions::models::{PasskeyStateResponse, SessionStatus};
use crate::state::{AppState, SessionState};
use std::sync::Arc;
use std::time::Duration;
use whatsapp_rust::Client;

use super::*;

/// How often the live client is compared against the stored status.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(10);

/// Records that `client` is logged in, in memory and in the database. Shared by
/// the `Connected` event handler and [`reconcile_loop`]; safe to repeat.
pub(super) async fn mark_logged_in(
    state: &AppState,
    session_id: &str,
    runtime: &SessionState,
    client: &Client,
) {
    runtime.set_passkey(PasskeyStateResponse::none());
    if runtime.reconnecting_for_secs().is_some() {
        crate::metrics::record_session_reconnect(session_id);
    }
    runtime.set_status(SessionStatus::LoggedIn);
    runtime.set_login_seen(true);
    runtime.set_qr_codes(vec![]);
    runtime.set_pair_code(None);
    runtime.clear_pair_state();
    runtime.clear_reconnecting();

    let push_name = Some(client.push_name()).filter(|name| !name.is_empty());
    let phone = client.pn().map(|j| j.user.clone());

    if let Err(e) = state
        .session_manager()
        .update_session_status(session_id, SessionStatus::LoggedIn, true)
        .await
    {
        tracing::warn!(session_id = %session_id, error = %e, "could not store logged_in status");
    }
    let _ = state
        .session_manager()
        .update_session_info(session_id, phone.as_deref(), push_name.as_deref())
        .await;
    let _ = state
        .session_manager()
        .update_last_connected(session_id)
        .await;
}

/// Whether a logged-in client's status disagrees with what is cached or stored.
fn has_drifted(cached: SessionStatus, stored: SessionStatus, stored_logged_in: bool) -> bool {
    cached != SessionStatus::LoggedIn || stored != SessionStatus::LoggedIn || !stored_logged_in
}

/// Repairs status drift for as long as `client` stays installed, and warns
/// whenever the client reports newly dropped events.
pub(super) async fn reconcile_loop(state: AppState, session_id: String, client: Arc<Client>) {
    let mut tick = tokio::time::interval(RECONCILE_INTERVAL);
    let mut seen_dropped = 0;

    loop {
        tick.tick().await;

        let Some(runtime) = state.get_session(&session_id) else {
            return;
        };
        if !is_current_client(runtime.get_client(), &client) {
            return;
        }

        let dropped = client.stats().events_dropped;
        if dropped > seen_dropped {
            tracing::warn!(
                session_id = %session_id,
                dropped_total = dropped,
                "client events were dropped; webhooks or status updates may be missing"
            );
            seen_dropped = dropped;
        }

        if !(client.is_socket_connected() && client.is_logged_in()) {
            continue;
        }
        let Ok(Some(stored)) = state.session_manager().get_session(&session_id).await else {
            continue;
        };
        if has_drifted(runtime.get_status(), stored.status, stored.is_logged_in) {
            tracing::warn!(
                session_id = %session_id,
                stored = %stored.status.as_str(),
                "session status had drifted from the logged-in client; repairing"
            );
            mark_logged_in(&state, &session_id, &runtime, &client).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{has_drifted, SessionStatus};

    #[test]
    fn a_lost_connected_event_counts_as_drift() {
        assert!(has_drifted(
            SessionStatus::WaitingForQr,
            SessionStatus::WaitingForQr,
            false
        ));
        assert!(has_drifted(
            SessionStatus::LoggedIn,
            SessionStatus::WaitingForQr,
            false
        ));
        assert!(has_drifted(
            SessionStatus::LoggedIn,
            SessionStatus::LoggedIn,
            false
        ));
    }

    #[test]
    fn a_session_that_agrees_is_left_alone() {
        assert!(!has_drifted(
            SessionStatus::LoggedIn,
            SessionStatus::LoggedIn,
            true
        ));
    }
}
