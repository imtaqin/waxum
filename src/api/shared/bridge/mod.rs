//! Messaging bridge over a WebSocket, for agents whose WhatsApp channel
//! dials a `bridge_url` and exchanges small JSON frames (PicoClaw and other
//! claws). See [`handlers`] for the frame format.

pub mod handlers;
pub mod models;
pub mod routes;
