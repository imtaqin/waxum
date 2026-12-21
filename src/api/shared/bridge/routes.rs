//! Routes for the messaging bridge.

use super::handlers;
use crate::state::AppState;
use axum::routing::get;
use axum::Router;

pub fn session_routes() -> Router<AppState> {
    Router::new().route("/{session_id}/bridge/ws", get(handlers::bridge_ws))
}
