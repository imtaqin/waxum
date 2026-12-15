# Receiving live calls

Use a linked WhatsApp Web session. Leave AUTO_REJECT_INCOMING_CALLS disabled.
Keep the authenticated subscription open before calling the linked number.

```http
GET /api/v1/sessions/{session_id}/calls/events
Accept: text/event-stream
Authorization: Bearer <session token>
```

A token must have access to the session in the path. Keep the bearer on a
trusted backend. The session's GET webhooks response advertises
`x-waxum-lab: sse` without changing any registration. No webhook or other
service is required. Pass the stream through reverse proxies without buffering.

Each SSE data line is JSON. Example with illustrative timestamps

```json
{"event":"incoming_call","session_id":"lab","timestamp":1797307200,"data":{"action":"Offer","call_id":"abc123","from":"18095550100@s.whatsapp.net","offline":false,"timestamp":1797307200}}
```

- Ring once per session and call ID for a live Offer. Expire it after 30 seconds.
- Stop ringing on Accept, Reject, Terminate or Timeout for that call.
  A terminal signal alone never starts a call.
- POST the received `from` and `call_id` as JSON to the session's
  `calls/accept` or `calls/reject` route. Use the original JID, including
  its domain. A stale offer can already have left the registry.
- Only after successful acceptance, attach once to
  `calls/media/ws?call_id={call_id}&kind=audio`. Omit `to` to avoid dialing.
  Closing the media socket ends the call. Closing the event stream does not.
- Reconnect the subscription on disconnect. No historical signals are replayed.
  A slow subscriber that falls behind the bounded channel must reconnect.

## Verification

Run `cargo test --test calls` and `cargo test signals_are_live_scoped_and_minimal`.
Use two linked sessions and verify a test call only rings on the target session.
Test rejection, cancellation by the caller, acceptance and two-way audio.
Confirm the original outbound WebSocket still dials exactly once.
